#[cfg(target_os = "linux")]
pub(crate) fn is_process_running(pid: u32) -> bool {
    if unsafe { libc::kill(pid as i32, 0) } != 0 {
        return false;
    }
    // kill(pid, 0) succeeds for zombies too — check /proc state
    matches!(
        std::fs::read_to_string(format!("/proc/{}/stat", pid))
            .ok()
            .and_then(|s| s.split_whitespace().nth(2).map(String::from)),
        Some(ref state) if state != "Z"
    )
}

#[cfg(all(unix, not(target_os = "linux")))]
pub(crate) fn is_process_running(pid: u32) -> bool {
    unsafe { libc::kill(pid as i32, 0) == 0 }
}

#[cfg(windows)]
pub(crate) fn is_process_running(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::*;
    use windows_sys::Win32::System::Threading::*;
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return false;
        }
        let mut exit_code: u32 = 0;
        let r = GetExitCodeProcess(handle, &mut exit_code);
        CloseHandle(handle);
        r != 0 && exit_code == STILL_ACTIVE as u32
    }
}

/// What a "does this process exist" probe says about a pid (issue #16,
/// codex round 3). [`is_process_running`] answers the question the holder
/// and transport checks ask ("may I treat it as running?"); this one keeps
/// "certainly gone" apart from "could not tell" — which is what decides
/// whether a pid record may be replaced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProcessLiveness {
    /// There is a live process behind the number.
    Alive,
    /// Certainly no live process: the number is free, the process has
    /// exited and only waits to be reaped, or no process can ever have it.
    Dead,
    /// The question could not be answered.
    Unknown,
}

/// Pure half of [`process_liveness`] on Unix: what `kill(pid, 0)` answered.
/// `ESRCH` is "no such process"; `EPERM` means there IS one, only not ours
/// to signal.
#[cfg(unix)]
pub(in crate::runtime) fn liveness_from_signal_probe(
    exists: bool,
    exited: bool,
    error: Option<std::io::Error>,
) -> ProcessLiveness {
    match (
        exists,
        error
            .as_ref()
            .and_then(std::io::Error::raw_os_error),
    ) {
        (true, _) if exited => ProcessLiveness::Dead,
        (true, _) => ProcessLiveness::Alive,
        (false, Some(libc::ESRCH)) => ProcessLiveness::Dead,
        (false, Some(libc::EPERM)) => ProcessLiveness::Alive,
        (false, _) => ProcessLiveness::Unknown,
    }
}

/// The number a pid record names, as something to ask the kernel about: a
/// POSITIVE pid that fits a `pid_t`. Anything
/// else is no single process — `kill(2)` reads 0 as "the caller's process
/// group" and a negative number as a process-group selector, and a `u32`
/// above `i32::MAX` turns negative in the cast. Round 3 asked about the
/// selector, was told "success", and a bad record blocked every command.
#[cfg(unix)]
pub(in crate::runtime) fn single_process_pid(pid: u32) -> Option<libc::pid_t> {
    libc::pid_t::try_from(pid).ok().filter(|pid| *pid > 0)
}

/// `kill(pid, 0)` sends nothing — it only asks whether the process may be
/// signalled.
#[cfg(unix)]
fn signal_probe(pid: libc::pid_t) -> (bool, Option<std::io::Error>) {
    let probed = unsafe { libc::kill(pid, 0) };
    (
        probed == 0,
        (probed != 0).then(std::io::Error::last_os_error),
    )
}

#[cfg(target_os = "linux")]
pub(crate) fn process_liveness(pid: u32) -> ProcessLiveness {
    // No single process behind the number: nothing to ask the kernel.
    let Some(pid) = single_process_pid(pid) else {
        return ProcessLiveness::Dead;
    };
    let (exists, error) = signal_probe(pid);
    // The probe succeeds for a zombie too: that process has exited and only
    // waits to be reaped.
    let exited = exists
        && std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .ok()
            .and_then(|stat| {
                stat.rsplit_once(')')
                    .and_then(|(_, after)| after.trim_start().chars().next())
            })
            .is_some_and(|state| state == 'Z');
    liveness_from_signal_probe(exists, exited, error)
}

#[cfg(all(unix, not(target_os = "linux")))]
pub(crate) fn process_liveness(pid: u32) -> ProcessLiveness {
    // No single process behind the number: nothing to ask the kernel.
    let Some(pid) = single_process_pid(pid) else {
        return ProcessLiveness::Dead;
    };
    let (exists, error) = signal_probe(pid);
    liveness_from_signal_probe(exists, false, error)
}

/// `STILL_ACTIVE` and the two `OpenProcess` errors
/// [`liveness_from_exit_code_query`] reads — the Win32 values, named here so
/// the rule stays testable off Windows (the Windows build checks that they
/// agree with `windows_sys`).
#[cfg(any(test, windows))]
const WIN_STILL_ACTIVE: u32 = 259;
#[cfg(any(test, windows))]
const WIN_ERROR_ACCESS_DENIED: i32 = 5;
#[cfg(any(test, windows))]
const WIN_ERROR_INVALID_PARAMETER: i32 = 87;

/// Pure half of [`process_liveness`] on Windows:
/// what opening the process and asking for its exit code said.
/// `open_error`: why `OpenProcess` failed, as a raw Win32 error. `exit_code`:
/// what `GetExitCodeProcess` reported — `None` when that query itself
/// failed, which is no evidence either way. Round 3 filed a failed query as
/// `Dead`, and a pid that merely could not be asked was started over without
/// any judgement.
#[cfg(any(test, windows))]
pub(in crate::runtime) fn liveness_from_exit_code_query(
    open_error: Option<i32>,
    exit_code: Option<u32>,
) -> ProcessLiveness {
    match (open_error, exit_code) {
        // Opened, and the exit code read. Anything but STILL_ACTIVE means
        // the process exited. (One that exited WITH code 259 reads as alive:
        // the conservative side — it is judged, never replaced.)
        (None, Some(code)) if code == WIN_STILL_ACTIVE => ProcessLiveness::Alive,
        (None, Some(_)) => ProcessLiveness::Dead,
        (None, None) => ProcessLiveness::Unknown,
        // Not opened: "no such pid" (0 included), or one that is only not
        // ours to open — or no answer at all.
        (Some(error), _) if error == WIN_ERROR_INVALID_PARAMETER => ProcessLiveness::Dead,
        (Some(error), _) if error == WIN_ERROR_ACCESS_DENIED => ProcessLiveness::Alive,
        (Some(_), _) => ProcessLiveness::Unknown,
    }
}

#[cfg(windows)]
pub(crate) fn process_liveness(pid: u32) -> ProcessLiveness {
    use windows_sys::Win32::Foundation::*;
    use windows_sys::Win32::System::Threading::*;
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return liveness_from_exit_code_query(Some(GetLastError() as i32), None);
        }
        let mut exit_code: u32 = 0;
        let r = GetExitCodeProcess(handle, &mut exit_code);
        CloseHandle(handle);
        liveness_from_exit_code_query(None, (r != 0).then_some(exit_code))
    }
}

/// The three names above are the Win32 ones.
#[cfg(windows)]
const _: () = {
    assert!(windows_sys::Win32::Foundation::STILL_ACTIVE as i64 == WIN_STILL_ACTIVE as i64);
    assert!(windows_sys::Win32::Foundation::ERROR_ACCESS_DENIED as i32 == WIN_ERROR_ACCESS_DENIED);
    assert!(
        windows_sys::Win32::Foundation::ERROR_INVALID_PARAMETER as i32
            == WIN_ERROR_INVALID_PARAMETER
    );
};

/// Whether `pid` was started at least `min_age` ago. None/unparseable
/// /proc data excludes the candidate (fail-safe: a missed survivor is
/// re-examined by the next status/start; a mis-registered starter breaks
/// the claim protocol).
/// When the process behind `pid` started, in kernel ticks since boot
/// (`/proc/<pid>/stat` field 22). Together with the pid it names a process
/// INSTANCE: the number is recycled, this value never changes while the
/// process lives. `None` when it cannot be read (gone, or /proc unanswered).
#[cfg(target_os = "linux")]
pub(in crate::runtime) fn process_start_ticks(pid: u32) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // comm may contain spaces/parens — fields resume after the LAST ')'.
    let (_, after) = stat.rsplit_once(')')?;
    // starttime is field 22 overall; after the comm split, field 3 (state)
    // is index 0, so starttime sits at index 22 - 3 = 19.
    after.split_whitespace().nth(19)?.parse().ok()
}
