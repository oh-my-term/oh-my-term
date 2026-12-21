use super::*;

/// How long a pinned process gets for its SIGTERM before the SIGKILL (the
/// holder may tidy its children on the TERM).
#[cfg(any(target_os = "linux", target_os = "macos"))]
const RESTART_TERM_GRACE: std::time::Duration = std::time::Duration::from_secs(5);

/// How long to wait for a terminated process to exit.
#[cfg(windows)]
const RESTART_END_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// Whether the process a [`RestartTarget`] pinned is still running
///. The pin is bound to the very
/// process that was verified — whatever its number names now — so this is
/// the truth about THAT process, not about the record that may have named
/// it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(not(any(target_os = "linux", windows)), allow(dead_code))]
pub(crate) enum PinnedExit {
    /// The pinned process has ended.
    Exited,
    /// It is still running.
    Running,
    /// The question could not be answered — no evidence either way.
    Unknown(String),
}

/// How ending a pinned process went: a process that had already ended on its own is not "ended by this
/// restart", and the failure messages must not claim it was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(any(target_os = "linux", windows)), allow(dead_code))]
pub(crate) enum EndResult {
    /// This restart sent the signal(s) and saw it end.
    Ended,
    /// It had ended before this restart got to it.
    AlreadyGone,
    /// Still there, or that could not be told — nothing may be started
    /// over it.
    StillThere,
}

/// What one step of [`RestartTarget::end`] observed. The accounting is a function of this, not of the
/// step that happened to notice the exit: an exit seen BEFORE the first
/// signal is `AlreadyGone`; one seen after a TERM this restart delivered
/// is `Ended`, including when only the refused KILL made it visible.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::runtime) enum EndStep {
    /// The pin already reported the process gone, before any signal.
    AlreadyExited,
    /// The first SIGTERM was refused with ESRCH: gone before it landed.
    TermRefused,
    /// SIGTERM delivered, the process gone within the grace.
    TermEndedIt,
    /// SIGTERM delivered; the escalation's SIGKILL was refused with ESRCH,
    /// so it ended between the grace and the escalation.
    KillRefusedAfterTerm,
    /// SIGKILL delivered, the process gone.
    KillEndedIt,
    /// A signal or wait failed: no evidence either way.
    Unconfirmed,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(in crate::runtime) fn end_result_of(step: EndStep) -> EndResult {
    match step {
        EndStep::AlreadyExited | EndStep::TermRefused => EndResult::AlreadyGone,
        EndStep::TermEndedIt | EndStep::KillRefusedAfterTerm | EndStep::KillEndedIt => {
            EndResult::Ended
        }
        EndStep::Unconfirmed => EndResult::StillThere,
    }
}

/// How ending the pinned holder went. Only
/// `Exited` means the holder is gone. A replacement is started on nothing
/// less: a second holder next to one that is still running orphans every
/// session inside it, and takes its record.
#[cfg(any(test, target_os = "linux"))]
#[derive(Debug)]
pub(in crate::runtime) enum HolderExit {
    /// The holder exited.
    Exited,
    /// SIGKILL could not be sent through the pidfd. Whether the holder is
    /// still running is not known here: `ESRCH` means it was gone already,
    /// anything else that it most likely still is. Nothing is started and
    /// the record is kept either way.
    SendFailed(std::io::Error),
    /// SIGKILL was sent, but waiting for the exit failed: whether the holder
    /// is still running is not known.
    WaitFailed(std::io::Error),
    /// SIGKILL was sent and the wait ran out first: the holder is still
    /// running.
    StillAlive,
}

/// [`PinnedHolder::terminate`] on a raw pidfd, so that sending the signal
/// and waiting for the exit can each be exercised on their own.
#[cfg(target_os = "linux")]
pub(in crate::runtime) fn terminate_via(pidfd: std::os::fd::RawFd, limit: std::time::Duration) -> HolderExit {
    let sent = unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            pidfd,
            libc::SIGKILL,
            std::ptr::null::<libc::c_void>(),
            0 as libc::c_uint,
        )
    };
    if sent != 0 {
        // Nothing was sent, so there is no exit to wait for either: the
        // send error is reported as what it is.
        return HolderExit::SendFailed(std::io::Error::last_os_error());
    }
    match wait_pidfd_readable(pidfd, limit) {
        Ok(true) => HolderExit::Exited,
        Ok(false) => HolderExit::StillAlive,
        Err(error) => HolderExit::WaitFailed(error),
    }
}

/// Wait up to `limit` for the pidfd `fd` to report that its process exited:
/// the fd becomes readable once it has. `Ok(false)` when the limit passed
/// first; `Err` only when the wait itself could not be carried out. A wait
/// interrupted by a signal (`EINTR`) saw nothing either way and resumes with
/// what is left of the budget.
#[cfg(target_os = "linux")]
pub(in crate::runtime) fn wait_pidfd_readable(
    fd: std::os::fd::RawFd,
    limit: std::time::Duration,
) -> std::io::Result<bool> {
    let deadline = std::time::Instant::now() + limit;
    loop {
        let now = std::time::Instant::now();
        if now >= deadline {
            return Ok(false);
        }
        let mut poller = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // poll counts whole milliseconds: the rest of the budget is rounded
        // UP, so the wait is never cut short by the rounding.
        let rest = deadline - now;
        let timeout = rest
            .as_millis()
            .saturating_add(1)
            .min(libc::c_int::MAX as u128) as libc::c_int;
        let ready = unsafe { libc::poll(&mut poller, 1, timeout) };
        if ready < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        if ready == 0 {
            return Ok(false);
        }
        if poller.revents & (libc::POLLIN | libc::POLLHUP) != 0 {
            return Ok(true);
        }
        return Err(std::io::Error::other(format!(
            "poll on the holder's pidfd reported {}",
            poller.revents
        )));
    }
}

/// A process the restart ends, pinned where the kernel allows it. On Linux
/// the pidfd names the process itself: a signal through it reaches the
/// process that was snapshotted — never whatever the number points at by
/// the time it lands.
#[cfg(target_os = "linux")]
pub(crate) struct RestartTarget {
    snapshot: ProcessSnapshot,
    pin: std::os::fd::OwnedFd,
}

#[cfg(target_os = "linux")]
impl RestartTarget {
    /// Pin `snapshot` in the `role` it is to be ended as — on Linux open
    /// the pidfd FIRST (it stays bound to the process it was opened for,
    /// even past that process's exit), then confirm the instance is still
    /// the snapshotted one (a recycled number refuses here), then read the
    /// three pieces of evidence of the pinned process ([`evidence_against`])
    /// and its record. `Err` says
    /// which piece is missing; nothing is ended then.
    pub(crate) fn pinned(snapshot: &ProcessSnapshot, role: Role) -> Result<Self, String> {
        let Some(instance) = snapshot.instance else {
            return Err(format!(
                "the instance of pid {} could not be read, so it cannot be verified before \
                 anything is ended",
                snapshot.pid
            ));
        };
        let number = single_process_pid(snapshot.pid).ok_or_else(|| {
            format!("pid {} cannot name a process on this kernel", snapshot.pid)
        })?;
        use std::os::fd::FromRawFd;
        // SAFETY: `number` is a validated pid_t; the descriptor is owned
        // from here on.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, number, 0 as libc::c_uint) };
        if fd < 0 {
            return Err(format!(
                "the kernel would not pin pid {} (pidfd: {}); nothing was ended — re-run \
                 `omtc upgrade --restart-holder` to try again",
                snapshot.pid,
                std::io::Error::last_os_error()
            ));
        }
        // SAFETY: a fresh owned descriptor from pidfd_open.
        let pin = unsafe { std::os::fd::OwnedFd::from_raw_fd(fd as std::os::fd::RawFd) };
        if process_start_ticks(snapshot.pid) != Some(instance) {
            return Err(format!(
                "pid {} no longer names the process the restart snapshotted (its start time \
                 changed); nothing was ended",
                snapshot.pid
            ));
        }
        evidence_against(snapshot.pid, role).map_err(EvidenceError::into_reason)?;
        if read_pid_file(&role.record_path()) != Some(snapshot.pid) {
            return Err(format!(
                "the {}'s record no longer names pid {} — it changed hands; nothing was ended",
                role.name(),
                snapshot.pid
            ));
        }
        Ok(Self {
            snapshot: *snapshot,
            pin,
        })
    }

    /// The pid this target was snapshotted from.
    pub(crate) fn pid(&self) -> u32 {
        self.snapshot.pid
    }

    /// Whether the process behind the pin has ended — asked of the pidfd,
    /// never of the number: a record
    /// that no longer names this process no longer authorizes ending it,
    /// but the pin can still say whether it is gone.
    pub(crate) fn exit_state(&self) -> PinnedExit {
        use std::os::fd::AsRawFd;
        let fd = self.pin.as_raw_fd();
        let mut poller = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one pollfd, timeout 0 (a question, not a wait).
        let ready = unsafe { libc::poll(&mut poller, 1, 0) };
        if ready < 0 {
            let error = std::io::Error::last_os_error();
            return PinnedExit::Unknown(format!("the pinned worker's pidfd cannot be polled ({error})"));
        }
        if ready == 0 {
            return PinnedExit::Running;
        }
        if poller.revents & (libc::POLLIN | libc::POLLHUP) != 0 {
            return PinnedExit::Exited;
        }
        PinnedExit::Unknown(format!(
            "the pinned worker's pidfd reported {}",
            poller.revents
        ))
    }

    /// SIGKILL the pinned process and wait up to `limit` for it to exit,
    /// without a word of its own (the caller reports in its own words):
    /// the ordinary ensure's way with the holder that lost its listener.
    pub(in crate::runtime) fn kill_quietly(&self, limit: std::time::Duration) -> HolderExit {
        use std::os::fd::AsRawFd;
        terminate_via(self.pin.as_raw_fd(), limit)
    }

    /// Send `sig` to the pinned process.
    fn signal(&self, sig: libc::c_int) -> Result<(), std::io::Error> {
        use std::os::fd::AsRawFd;
        // SAFETY: plain pidfd_send_signal on the owned pin.
        let sent = unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                self.pin.as_raw_fd(),
                sig,
                std::ptr::null::<libc::c_void>(),
                0 as libc::c_uint,
            )
        };
        if sent != 0 {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    fn wait(&self, limit: std::time::Duration) -> std::io::Result<bool> {
        use std::os::fd::AsRawFd;
        wait_pidfd_readable(self.pin.as_raw_fd(), limit)
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl RestartTarget {
    /// End the process: SIGTERM first, SIGKILL after the grace — every
    /// signal through the pin where there is one, so a number handed to
    /// another process in the meantime is never hit. `StillThere`: still
    /// there — nothing may be started over it. `AlreadyGone` is said apart
    /// from `Ended`.
    pub(crate) fn end(&self, name: &str) -> EndResult {
        let pid = self.snapshot.pid;
        // Ask the pin BEFORE the first signal: a process that exited on its own but has not been
        // reaped yet accepts a SIGTERM (the zombie is still there), and the
        // pidfd is ready at once — the old code then reported "Ended",
        // claiming an exit this restart did not cause.
        match self.exit_state() {
            PinnedExit::Exited => {
                crate::cli_util::write_stdout_line(format_args!(
                    "{name} (pid {pid}) was already gone"
                ));
                return end_result_of(EndStep::AlreadyExited);
            }
            PinnedExit::Running | PinnedExit::Unknown(_) => {}
        }
        match self.signal(libc::SIGTERM) {
            Err(error) if error.raw_os_error() == Some(libc::ESRCH) => {
                crate::cli_util::write_stdout_line(format_args!(
                    "{name} (pid {pid}) was already gone"
                ));
                return end_result_of(EndStep::TermRefused);
            }
            Err(error) => {
                crate::cli_util::write_stderr_line(format_args!(
                    "could not signal {name} (pid {pid}) through its pin: {error}; \
                     nothing was started over it"
                ));
                return end_result_of(EndStep::Unconfirmed);
            }
            Ok(()) => {}
        }
        crate::cli_util::write_stdout_line(format_args!("Sent SIGTERM to {name} (pid {pid})"));
        match self.wait(RESTART_TERM_GRACE) {
            Ok(true) => {
                crate::cli_util::write_stdout_line(format_args!("{name} stopped"));
                return end_result_of(EndStep::TermEndedIt);
            }
            Ok(false) => {}
            Err(error) => {
                crate::cli_util::write_stderr_line(format_args!(
                    "could not wait for {name} (pid {pid}) after SIGTERM: {error}; \
                     nothing was started over it"
                ));
                return end_result_of(EndStep::Unconfirmed);
            }
        }
        crate::cli_util::write_stderr_line(format_args!(
            "{name} (pid {pid}) did not stop within {:?}, sending SIGKILL",
            RESTART_TERM_GRACE
        ));
        match self.signal(libc::SIGKILL) {
            // The TERM was DELIVERED to a process that was still there;
            // an ESRCH on the escalation means it ended since — this
            // restart's TERM may be exactly what ended it. That is not
            // "already gone", which is reserved for an exit observed
            // BEFORE the first signal.
            Err(error) if error.raw_os_error() == Some(libc::ESRCH) => {
                crate::cli_util::write_stdout_line(format_args!("{name} stopped"));
                return end_result_of(EndStep::KillRefusedAfterTerm);
            }
            Err(error) => {
                crate::cli_util::write_stderr_line(format_args!(
                    "could not SIGKILL {name} (pid {pid}) through its pin: {error}"
                ));
                return end_result_of(EndStep::Unconfirmed);
            }
            Ok(()) => {}
        }
        match self.wait(RESTART_TERM_GRACE) {
            Ok(true) => {
                crate::cli_util::write_stdout_line(format_args!("{name} killed"));
                end_result_of(EndStep::KillEndedIt)
            }
            Ok(false) => {
                crate::cli_util::write_stderr_line(format_args!(
                    "{name} (pid {pid}) did not stop after SIGKILL"
                ));
                end_result_of(EndStep::Unconfirmed)
            }
            Err(error) => {
                crate::cli_util::write_stderr_line(format_args!(
                    "could not wait for {name} (pid {pid}) after SIGKILL: {error}"
                ));
                end_result_of(EndStep::Unconfirmed)
            }
        }
    }
}

/// A process the restart ends, on Windows: through the ONE process handle
/// it was verified on. The creation time
/// used to be read through a handle that was closed again, and the process
/// re-opened BY NUMBER when its turn came — after the transport's wait,
/// seconds later — so a number that changed hands in between had an
/// unrelated process terminated. A handle stays bound to the process it
/// was opened for, whatever its number is used for afterwards: the
/// verification, the wait and the termination all go through this one.
#[cfg(windows)]
pub(crate) struct RestartTarget {
    snapshot: ProcessSnapshot,
    process: std::os::windows::io::OwnedHandle,
}

#[cfg(windows)]
impl RestartTarget {
    /// Open the process of `snapshot` with the rights the restart needs
    /// (`PROCESS_VM_READ` among them: its command line and environment are
    /// read through the handle), and verify it ON THAT HANDLE: still
    /// running, created when the snapshot says, and proven to be what its
    /// `role` needs in all three pieces ([`evidence_against_on_handle`])
    /// with its record still naming it. `Err` says why nothing may be ended.
    pub(crate) fn pinned(snapshot: &ProcessSnapshot, role: Role) -> Result<Self, String> {
        use std::os::windows::io::{FromRawHandle, OwnedHandle, RawHandle};
        use windows_sys::Win32::System::Threading::{
            OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
            PROCESS_TERMINATE, PROCESS_VM_READ,
        };
        let Some(instance) = snapshot.instance else {
            return Err(format!(
                "the instance of pid {} could not be read, so it cannot be verified before \
                 anything is ended",
                snapshot.pid
            ));
        };
        // SAFETY: plain Win32 call; the handle, if any, is owned from here
        // on and closed with the target.
        let process = unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION
                    | PROCESS_SYNCHRONIZE
                    | PROCESS_TERMINATE
                    | PROCESS_VM_READ,
                0,
                snapshot.pid,
            )
        };
        if process.is_null() {
            return Err(format!(
                "the process behind pid {} could not be opened ({}); nothing was ended — re-run \
                 `omtc upgrade --restart-holder` (or `omtc restart`) once you know what is \
                 running",
                snapshot.pid,
                std::io::Error::last_os_error()
            ));
        }
        // SAFETY: a fresh handle from OpenProcess.
        let process = unsafe { OwnedHandle::from_raw_handle(process as RawHandle) };
        let target = Self {
            snapshot: *snapshot,
            process,
        };
        let created = match target.created_if_running() {
            // The query itself failed: no evidence either way.
            Err(error) => {
                return Err(format!(
                    "pid {} could not be verified on the handle just opened ({}); nothing was \
                     ended",
                    snapshot.pid, error
                ))
            }
            Ok(None) => {
                return Err(format!(
                    "pid {} is no longer running; nothing was ended",
                    snapshot.pid
                ))
            }
            Ok(Some(created)) => created,
        };
        if created != instance {
            return Err(format!(
                "pid {} no longer names the process the restart snapshotted (its creation time \
                 changed); nothing was ended",
                snapshot.pid
            ));
        }
        // SAFETY: the handle is open and carries PROCESS_VM_READ.
        let process = target.handle();
        evidence_against_on_handle(process, snapshot.pid, role)
            .map_err(EvidenceError::into_reason)?;
        if read_pid_file(&role.record_path()) != Some(snapshot.pid) {
            return Err(format!(
                "the {}'s record no longer names pid {} — it changed hands; nothing was ended",
                role.name(),
                snapshot.pid
            ));
        }
        Ok(target)
    }

    /// The pid this target was snapshotted from.
    pub(crate) fn pid(&self) -> u32 {
        self.snapshot.pid
    }

    /// Whether the process behind the handle has ended — asked of the
    /// handle, never of the number.
    pub(crate) fn exit_state(&self) -> PinnedExit {
        match self.created_if_running() {
            Ok(None) => PinnedExit::Exited,
            Ok(Some(_)) => PinnedExit::Running,
            Err(error) => PinnedExit::Unknown(format!(
                "the pinned worker's exit state cannot be read ({error})"
            )),
        }
    }

    fn handle(&self) -> windows_sys::Win32::Foundation::HANDLE {
        use std::os::windows::io::AsRawHandle;
        self.process.as_raw_handle() as windows_sys::Win32::Foundation::HANDLE
    }

    /// The creation time of the process behind the handle, asked of the
    /// handle — the truth about the process that was pinned, whatever its
    /// number names now. `Ok(None)`: it has exited. `Err`: the question
    /// could not be answered, which is no evidence either way.
    fn created_if_running(&self) -> Result<Option<u64>, std::io::Error> {
        use windows_sys::Win32::Foundation::{FILETIME, STILL_ACTIVE};
        use windows_sys::Win32::System::Threading::{GetExitCodeProcess, GetProcessTimes};
        let mut exit_code = 0u32;
        // SAFETY: out-pointers to live locals; the handle is open.
        if unsafe { GetExitCodeProcess(self.handle(), &mut exit_code) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        if exit_code != STILL_ACTIVE as u32 {
            return Ok(None);
        }
        let zero = || FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let (mut created, mut exited, mut kernel, mut user) = (zero(), zero(), zero(), zero());
        // SAFETY: as above.
        if unsafe { GetProcessTimes(self.handle(), &mut created, &mut exited, &mut kernel, &mut user) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Some(
            (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime),
        ))
    }

    /// End the process through the same handle it was verified on: whether
    /// it is already gone, `TerminateProcess`, and the wait are all asked
    /// of it — never of the number. `StillThere`: still there, or that
    /// could not be told — nothing may be started over it. `AlreadyGone`
    /// is said apart from `Ended`.
    pub(crate) fn end(&self, name: &str) -> EndResult {
        use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
        use windows_sys::Win32::System::Threading::{TerminateProcess, WaitForSingleObject};
        let pid = self.snapshot.pid;
        match self.created_if_running() {
            Ok(None) => {
                println!("{name} (pid {pid}) was already gone");
                return EndResult::AlreadyGone;
            }
            Ok(Some(_)) => {}
            Err(error) => {
                eprintln!(
                    "could not tell whether {name} (pid {pid}) is still running: {error}; \
                     nothing was started over it"
                );
                return EndResult::StillThere;
            }
        }
        // SAFETY: the handle carries PROCESS_TERMINATE.
        if unsafe { TerminateProcess(self.handle(), 1) } == 0 {
            // Not terminated — it may have exited in the moment between.
            let error = std::io::Error::last_os_error();
            match self.created_if_running() {
                Ok(None) => return EndResult::AlreadyGone,
                _ => {
                    eprintln!(
                        "could not terminate {name} (pid {pid}): {error}; nothing was started \
                         over it"
                    );
                    return EndResult::StillThere;
                }
            }
        }
        println!("Terminated {name} (pid {pid})");
        // SAFETY: the handle carries PROCESS_SYNCHRONIZE.
        match unsafe { WaitForSingleObject(self.handle(), RESTART_END_WAIT.as_millis() as u32) } {
            WAIT_OBJECT_0 => {
                println!("{name} stopped");
                EndResult::Ended
            }
            _ => {
                eprintln!(
                    "{name} (pid {pid}) did not stop within {:?} of TerminateProcess",
                    RESTART_END_WAIT
                );
                EndResult::StillThere
            }
        }
    }
}

/// 无法在发信号时确认进程实例的平台拒绝构造目标。
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
pub(crate) struct RestartTarget {
    never: std::convert::Infallible,
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
impl RestartTarget {
    pub(crate) fn pinned(snapshot: &ProcessSnapshot, role: Role) -> Result<Self, String> {
        Err(format!(
            "cannot safely stop {} (pid {}) on this platform: no process identity can be \
             pinned. Verify and stop the process in the system process manager, then retry",
            role.name(),
            snapshot.pid
        ))
    }

    #[allow(dead_code)]
    pub(crate) fn pid(&self) -> u32 {
        match self.never {}
    }

    #[allow(dead_code)]
    pub(crate) fn exit_state(&self) -> PinnedExit {
        match self.never {}
    }

    pub(crate) fn end(&self, _name: &str) -> EndResult {
        match self.never {}
    }
}
