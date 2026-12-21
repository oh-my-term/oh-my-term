#[cfg(target_os = "linux")]
use super::*;

/// What a bounded sweep established:
/// whether every possible old transport is CONFIRMED gone. The caller must
/// not start a fresh transport on anything else: a candidate that is still
/// a transport but is not one this build ends by, one whose command line
/// cannot be read, and one that survived the bounded death wait all leave
/// a possible old transport behind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SweepOutcome {
    /// No candidate that might be an old transport is left.
    Cleared,
    /// These candidates could not be confirmed gone; the string says why.
    /// Windows has no process listing, so its sweep never produces one.
    #[cfg_attr(windows, allow(dead_code))]
    Unconfirmed(Vec<(u32, String)>),
}

impl SweepOutcome {
    /// Whether a fresh start may run: only when the sweep is `Cleared`.
    pub(crate) fn is_cleared(&self) -> bool {
        matches!(self, SweepOutcome::Cleared)
    }

    /// The user-facing reason a start must stop, when it must.
    pub(crate) fn start_refusal(&self) -> Option<String> {
        if self.is_cleared() {
            return None;
        }
        match self {
            SweepOutcome::Cleared => None,
            SweepOutcome::Unconfirmed(left) => {
                let named: Vec<String> = left
                    .iter()
                    .map(|(pid, why)| format!("pid {pid} ({why})"))
                    .collect();
                Some(format!(
                    "could not confirm that every old transport has exited: {}. Nothing was \
                     started — a transport may still be running without your record. Run \
                     `omtc status` and decide from there",
                    named.join(", ")
                ))
            }
        }
    }
}

/// Kill exactly the assessed transport pids (issue #12 sweep arm) — a
/// BOUNDED set: each pid is re-verified (alive, this instance scope, the
/// EXACT transport line) immediately before its kill, and NO re-enumeration
/// happens, so a takeover that registers after the assessment can never
/// enter the kill set. Waits (bounded) for death before returning.
/// The answer says whether every POSSIBLE old transport is confirmed gone
///: a live candidate that only the
/// liberal reading admits is kept (its record too) and reported, never
/// started over; the same for one whose line cannot be read and one that
/// outlives the SIGKILL wait.
#[cfg(target_os = "linux")]
pub(crate) fn kill_transport_pids(pids: &[u32]) -> SweepOutcome {
    kill_transport_pids_with(
        pids,
        process_liveness,
        |pid| {
            std::fs::read(format!("/proc/{pid}/cmdline"))
                .map_err(|error| error.to_string())
        },
        |pid| {
            // SAFETY: a plain SIGKILL to a number; whether it landed is
            // reported to the caller.
            let sent = unsafe { libc::kill(pid as i32, libc::SIGKILL) };
            if sent == 0 {
                Ok(())
            } else {
                Err(std::io::Error::last_os_error())
            }
        },
        std::time::Duration::from_millis(200),
    )
}

/// [`kill_transport_pids`] with the kernel reads a test can stand in for.
/// Every step from the first liveness question to the death wait uses the
/// SAME three-state probe: a probe that
/// could not answer is never "dead", and a command line that was read but
/// is not the kernel's complete record is never "positively another
/// program" — both keep the candidate, which makes the sweep `Unconfirmed`
/// and stops the start.
#[cfg(target_os = "linux")]
pub(in crate::runtime) fn kill_transport_pids_with(
    pids: &[u32],
    mut liveness: impl FnMut(u32) -> ProcessLiveness,
    mut read_cmdline: impl FnMut(u32) -> Result<Vec<u8>, String>,
    mut signal: impl FnMut(u32) -> Result<(), std::io::Error>,
    poll_interval: std::time::Duration,
) -> SweepOutcome {
    let mut left: Vec<(u32, String)> = Vec::new();
    let Some(own_scope) = own_instance_scope() else {
        return SweepOutcome::Unconfirmed(
            pids.iter()
                .map(|pid| {
                    (
                        *pid,
                        "this instance's record directory cannot be read, so the candidate's \
                         scope cannot be judged"
                            .to_string(),
                    )
                })
                .collect(),
        );
    };
    for pid in pids {
        let pid = *pid;
        match liveness(pid) {
            ProcessLiveness::Dead => continue,
            ProcessLiveness::Unknown => {
                left.push((
                    pid,
                    "whether it is alive could not be told".to_string(),
                ));
                continue;
            }
            ProcessLiveness::Alive => {}
        }
        match instance_scope_of(pid) {
            None => {
                left.push((
                    pid,
                    "its record directory cannot be read, so it cannot be told apart from this \
                     instance's transport"
                        .to_string(),
                ));
                continue;
            }
            Some(scope) if scope != own_scope => {
                // Another instance's process: not this start's to end.
                tracing::info!("sweep: pid {pid} belongs to another instance scope — skipping");
                continue;
            }
            Some(_) => {}
        }
        let words = match read_cmdline(pid) {
            Err(why) => {
                // The read may have failed because the process is going.
                // Only a confirmed Dead removes it.
                if liveness(pid) == ProcessLiveness::Dead {
                    continue;
                }
                left.push((pid, format!("its command line cannot be read ({why})")));
                continue;
            }
            Ok(cmdline) => match command_line_words(&cmdline) {
                Some(words) => words,
                None => {
                    // Bytes were read, but they are not the kernel's record
                    // of a plain exec (no final NUL / empty). Neither
                    // matcher can answer about a line nobody has, and the
                    // old code read that as "positively not a transport".
                    if liveness(pid) == ProcessLiveness::Dead {
                        continue;
                    }
                    left.push((
                        pid,
                        "its command line is not a complete record, so its role cannot be \
                         judged"
                            .to_string(),
                    ));
                    continue;
                }
            },
        };
        let args: Vec<&str> = words.iter().map(String::as_str).collect();
        if !transport_args_are_exact(&args) {
            if transport_may_be_running_args(&args) {
                left.push((
                    pid,
                    "it is still a transport under arguments this omtc does not end by"
                        .to_string(),
                ));
            } else {
                // Positively not a transport any more: nothing of ours.
                tracing::info!("sweep: pid {pid} is no longer transport-shaped — skipping");
            }
            continue;
        }
        tracing::warn!("killing untracked transport (pid {pid})");
        match signal(pid) {
            Ok(()) => {}
            // The signal was refused with ESRCH: the process went between
            // the check and the signal. Only a confirmed Dead clears it.
            Err(error) if error.raw_os_error() == Some(libc::ESRCH) => {
                if liveness(pid) == ProcessLiveness::Dead {
                    continue;
                }
                left.push((
                    pid,
                    "the signal was refused as if it had exited, but whether it is gone could \
                     not be told"
                        .to_string(),
                ));
                continue;
            }
            Err(error) => {
                left.push((pid, format!("it could not be signalled ({error})")));
                continue;
            }
        }
        // Bounded death wait: a SIGKILL victim in uninterruptible sleep
        // (D-state IO) can outlive the signal, and a probe that stops
        // answering is not an exit. Only `Dead` clears the candidate.
        let mut dead = false;
        let mut unanswered = false;
        for attempt in 0..25 {
            match liveness(pid) {
                ProcessLiveness::Dead => {
                    dead = true;
                    break;
                }
                ProcessLiveness::Alive => {}
                ProcessLiveness::Unknown => unanswered = true,
            }
            if attempt + 1 < 25 && !poll_interval.is_zero() {
                std::thread::sleep(poll_interval);
            }
        }
        if !dead {
            left.push((
                pid,
                if unanswered {
                    "it did not stop within 5s of SIGKILL, and whether it is alive could not \
                     be told"
                        .to_string()
                } else {
                    "it did not stop within 5s of SIGKILL".to_string()
                },
            ));
        }
    }
    if left.is_empty() {
        SweepOutcome::Cleared
    } else {
        SweepOutcome::Unconfirmed(left)
    }
}

/// No command-line reader exists here, and the assessment never produces a
/// sweep set on this platform (its candidate scan needs `/proc`). If one
/// ever does, nothing can be confirmed and the start must not run.
#[cfg(all(unix, not(target_os = "linux")))]
pub(crate) fn kill_transport_pids(pids: &[u32]) -> SweepOutcome {
    if pids.is_empty() {
        return SweepOutcome::Cleared;
    }
    SweepOutcome::Unconfirmed(
        pids.iter()
            .map(|pid| {
                (
                    *pid,
                    "this platform cannot read another process's command line".to_string(),
                )
            })
            .collect(),
    )
}

#[cfg(windows)]
pub(crate) fn kill_transport_pids(_pids: &[u32]) -> SweepOutcome {
    // No reliable cross-process query on Windows (same fail-safe as the
    // orphan sweeps): the assessment never produces a sweep set.
    SweepOutcome::Cleared
}
