use crate::cli_util::original_exe_path;
use crate::cmd_terminal::run_terminal_foreground_with_status;

// ---------------------------------------------------------------------------
// `omtc takeover` (supervisor + detached worker)
// ---------------------------------------------------------------------------

/// `omtc takeover --keep-holder`: the session-preserving takeover that
/// `omtc upgrade` starts after telling the user the holder's sessions stay
/// (issue #16, codex round 6). The supervisor hands it on to the worker,
/// whose transport then never ends a holder — at its start or on a
/// reconnect (see `runtime::HolderPolicy::Preserve`).
pub(crate) const KEEP_HOLDER_FLAG: &str = "--keep-holder";

/// The command line the supervisor starts the worker with.
fn worker_args(keep_holder: bool) -> Vec<&'static str> {
    if keep_holder {
        vec!["takeover", KEEP_HOLDER_FLAG]
    } else {
        vec!["takeover"]
    }
}

/// `keep_holder` from the arguments after `takeover` — the worker's own
/// reading of what the upgrade (or the user) handed it.
pub(crate) fn keep_holder_requested(args: &[String]) -> bool {

    args.iter().any(|arg| arg == KEEP_HOLDER_FLAG)
}

pub(crate) async fn cmd_terminal_takeover(args: &[String]) {
    let keep_holder = keep_holder_requested(args);
    #[cfg(unix)]
    let worker_fd = std::env::var("OMT_TAKEOVER_WORKER_FD")
        .ok()
        .and_then(|s| s.parse::<i32>().ok());
    #[cfg(windows)]
    let worker_handle = std::env::var("OMT_TAKEOVER_WORKER_HANDLE")
        .ok()
        .and_then(|s| s.parse::<isize>().ok());

    #[cfg(unix)]
    let is_worker = worker_fd.is_some();
    #[cfg(windows)]
    let is_worker = worker_handle.is_some();

    if is_worker {
        // Unset immediately so children (pty-holder, etc.) do not inherit.
        // SAFETY: no other code in omtc reads these env vars.
        unsafe {
            #[cfg(unix)]
            std::env::remove_var("OMT_TAKEOVER_WORKER_FD");
            #[cfg(windows)]
            std::env::remove_var("OMT_TAKEOVER_WORKER_HANDLE");
        }

        // Build the StatusWriter from the raw fd/handle the supervisor
        // inherited into us. The caller (supervisor) guarantees the
        // freshness/ownership invariant.
        #[cfg(unix)]
        let status = unsafe { crate::takeover_pipe::StatusWriter::from_raw_fd(worker_fd.unwrap()) };
        #[cfg(windows)]
        let status =
            unsafe { crate::takeover_pipe::StatusWriter::from_raw_handle(worker_handle.unwrap()) };

        run_terminal_foreground_with_status(true, Some(status), keep_holder).await;
        return;
    }

    // Supervisor mode.
    run_takeover_supervisor(keep_holder).await;
}

async fn run_takeover_supervisor(keep_holder: bool) {
    eprintln!("Taking over transport...");

    // Use the shared path helper so Windows (USERPROFILE) works and test
    // overrides (OMT_DIR) are honoured.
    let lock_path = omt_common::paths::omt_dir().join("takeover.lock");
    let _lock = match crate::takeover_lock::TakeoverLock::acquire(&lock_path) {
        Ok(l) => l,
        Err(crate::takeover_lock::LockError::AlreadyHeld(pid)) => {
            let owner = pid.map(|id| format!(" (pid {id})")).unwrap_or_default();
            eprintln!("takeover already in progress{owner}; wait or run 'omtc status'");
            std::process::exit(1);
        }
        Err(e) => {
            eprintln!("takeover failed: {e}");
            std::process::exit(1);
        }
    };

    #[cfg(target_os = "macos")]
    if let Ok(exe) = original_exe_path() {
        let timeout_secs: u64 = std::env::var("OMT_TAKEOVER_SUPERVISOR_TIMEOUT")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(25);
        match crate::autostart::try_takeover_via_user_launch_agent(
            &exe,
            std::time::Duration::from_secs(timeout_secs),
        ) {
            crate::autostart::LaunchAgentTakeover::Completed(pid) => {
                eprintln!("LaunchAgent restarted transport (pid {pid})");
                println!("takeover complete");
                std::process::exit(0);
            }
            crate::autostart::LaunchAgentTakeover::Failed(reason) => {
                eprintln!("takeover failed: {reason}");
                std::process::exit(1);
            }
            crate::autostart::LaunchAgentTakeover::NotApplicable => {}
        }
    }

    let pipe = match crate::takeover_pipe::create_status_pipe() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("takeover failed: pipe: {e}");
            std::process::exit(1);
        }
    };

    #[cfg(unix)]
    let child_id = {
        use std::os::fd::AsRawFd;
        let write_fd = pipe.write.as_raw_fd();
        let exe = match original_exe_path() {
            Ok(p) => p,
            Err(e) => {
                eprintln!("takeover failed: {e}");
                std::process::exit(1);
            }
        };
        let mut cmd = crate::detached_spawn::new_detached_cmd_with_extra_fd(
            &exe.to_string_lossy(),
            &worker_args(keep_holder),
            Some((write_fd, 3)),
        );
        cmd.env("OMT_TAKEOVER_WORKER_FD", "3");
        match cmd.spawn() {
            Ok(c) => c.id(),
            Err(e) => {
                eprintln!("takeover failed: spawn: {e}");
                std::process::exit(1);
            }
        }
    };

    #[cfg(windows)]
    let child_id: u32 = {
        use std::ffi::OsStr;
        use std::os::windows::ffi::OsStrExt;
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::HANDLE;
        use windows_sys::Win32::System::Threading::{
            CREATE_BREAKAWAY_FROM_JOB, CREATE_UNICODE_ENVIRONMENT, CreateProcessW,
            DETACHED_PROCESS, DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT,
            InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST,
            PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROCESS_INFORMATION, STARTUPINFOEXW,
            UpdateProcThreadAttribute,
        };

        let write_handle = pipe.write.as_raw_handle();

        let exe = match original_exe_path() {
            Ok(p) => p,
            Err(e) => {
                eprintln!("takeover failed: {e}");
                std::process::exit(1);
            }
        };

        // Build the command line, quoting the exe and joining the worker's
        // arguments (`takeover`, plus `--keep-holder` when the upgrade asked
        // for the session-preserving takeover).
        // lpCommandLine must be writable for CreateProcessW — Windows may modify
        // it in-place. Use as_mut_ptr (not as_ptr) to avoid latent UB.
        let line = std::iter::once(format!("\"{}\"", exe.display()))
            .chain(worker_args(keep_holder).into_iter().map(str::to_string))
            .collect::<Vec<_>>()
            .join(" ");
        let mut cmdline: Vec<u16> = OsStr::new(&line).encode_wide().chain(std::iter::once(0)).collect();

        // Build env block: inherit current env + OMT_TAKEOVER_WORKER_HANDLE.
        let handle_int = write_handle as isize;
        let mut env_pairs: Vec<(std::ffi::OsString, std::ffi::OsString)> =
            std::env::vars_os().collect();
        env_pairs.push((
            "OMT_TAKEOVER_WORKER_HANDLE".into(),
            format!("{handle_int}").into(),
        ));
        let mut env_block: Vec<u16> = Vec::new();
        for (k, v) in &env_pairs {
            env_block.extend(k.encode_wide());
            env_block.push('=' as u16);
            env_block.extend(v.encode_wide());
            env_block.push(0);
        }
        env_block.push(0);

        // Initialize attribute list with 1 slot.
        let mut size: usize = 0;
        unsafe { InitializeProcThreadAttributeList(std::ptr::null_mut(), 1, 0, &mut size) };
        let mut attr_buf: Vec<u8> = vec![0; size];
        let attr_list = attr_buf.as_mut_ptr() as LPPROC_THREAD_ATTRIBUTE_LIST;
        let ok = unsafe { InitializeProcThreadAttributeList(attr_list, 1, 0, &mut size) };
        if ok == 0 {
            eprintln!(
                "takeover failed: InitializeProcThreadAttributeList: {}",
                std::io::Error::last_os_error()
            );
            std::process::exit(1);
        }
        let handles: [HANDLE; 1] = [write_handle as HANDLE];
        let ok = unsafe {
            UpdateProcThreadAttribute(
                attr_list,
                0,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST as _,
                handles.as_ptr() as _,
                std::mem::size_of::<HANDLE>(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            unsafe { DeleteProcThreadAttributeList(attr_list) };
            eprintln!("takeover failed: UpdateProcThreadAttribute");
            std::process::exit(1);
        }

        let mut si: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
        si.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
        si.lpAttributeList = attr_list;

        let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };

        let flags = DETACHED_PROCESS
            | CREATE_BREAKAWAY_FROM_JOB
            | EXTENDED_STARTUPINFO_PRESENT
            | CREATE_UNICODE_ENVIRONMENT;

        let ok = unsafe {
            CreateProcessW(
                std::ptr::null(),
                cmdline.as_mut_ptr() as _,
                std::ptr::null(),
                std::ptr::null(),
                1, /* bInheritHandles = TRUE, scoped by attribute list */
                flags,
                env_block.as_ptr() as _,
                std::ptr::null(),
                &mut si.StartupInfo,
                &mut pi,
            )
        };
        unsafe { DeleteProcThreadAttributeList(attr_list) };
        if ok == 0 {
            eprintln!("takeover failed: CreateProcessW");
            std::process::exit(1);
        }
        let pid = pi.dwProcessId;
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(pi.hThread);
            windows_sys::Win32::Foundation::CloseHandle(pi.hProcess);
        }
        pid
    };

    // Parent drops its copy of the write end so EOF can propagate on worker exit.
    drop(pipe.write);
    tracing::debug!("spawned worker pid {}", child_id);

    let timeout_secs: u64 = std::env::var("OMT_TAKEOVER_SUPERVISOR_TIMEOUT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(25);
    let handshake_secs: u64 = std::env::var("OMT_TAKEOVER_HANDSHAKE_DEADLINE")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(20);
    if timeout_secs < handshake_secs {
        eprintln!(
            "warning: OMT_TAKEOVER_SUPERVISOR_TIMEOUT ({}) < OMT_TAKEOVER_HANDSHAKE_DEADLINE ({}); worker FAILs may time out before reaching the supervisor",
            timeout_secs, handshake_secs
        );
    }
    let timeout = std::time::Duration::from_secs(timeout_secs);

    // Read on a blocking thread so we can use tokio::time::timeout to bound it.
    let (tx, rx) = tokio::sync::oneshot::channel();
    let read_end = pipe.read;
    std::thread::spawn(move || {
        let result = crate::takeover_pipe::read_until_terminal(read_end, |unk| {
            tracing::debug!("supervisor saw unknown line: {unk}");
        });
        let _ = tx.send(result);
    });

    // NOTE: every outcome below calls std::process::exit, so the TakeoverLock
    // Drop never runs. That's fine: the OS releases the flock on process
    // termination, and the next acquirer stale-reaps any orphan lockfile.
    let outcome = tokio::time::timeout(timeout, rx).await;
    match outcome {
        Ok(Ok(Ok(Some(crate::takeover_pipe::StatusLine::Ready)))) => {
            println!("takeover complete");
            std::process::exit(0);
        }
        Ok(Ok(Ok(Some(crate::takeover_pipe::StatusLine::Inactive)))) => {
            println!(
                "takeover parked: the server denied this agent as inactive. \
                 After the account is reactivated, run `omtc resume`."
            );
            std::process::exit(0);
        }
        Ok(Ok(Ok(Some(crate::takeover_pipe::StatusLine::Fail(reason))))) => {
            eprintln!("takeover failed: {reason}");
            std::process::exit(1);
        }
        Ok(Ok(Ok(Some(crate::takeover_pipe::StatusLine::Unknown(s))))) => {
            eprintln!("takeover failed: worker emitted unknown status: {s}");
            std::process::exit(1);
        }
        Ok(Ok(Ok(None))) => {
            eprintln!("takeover failed: worker exited without status");
            std::process::exit(1);
        }
        Ok(Ok(Err(e))) => {
            eprintln!("takeover failed: pipe read: {e}");
            std::process::exit(1);
        }
        Ok(Err(_recv_err)) => {
            eprintln!("takeover failed: reader thread crashed");
            std::process::exit(1);
        }
        Err(_timeout) => {
            println!("takeover still in progress; detaching — check 'omtc status'");
            std::process::exit(0);
        }
    }
}

#[cfg(all(test, unix))]
mod cmd_terminal_takeover_tests {
    #[test]
    fn env_var_gates_worker_mode() {
        // The predicate in cmd_terminal_takeover — mirror it directly.
        // (We can't easily invoke the real function without spawning, so
        // this test only covers the env-parsing expectation.)
        temp_env::with_var("OMT_TAKEOVER_WORKER_FD_TEST_ONLY_KEY", Some("3"), || {
            let v = std::env::var("OMT_TAKEOVER_WORKER_FD_TEST_ONLY_KEY")
                .ok()
                .and_then(|s| s.parse::<i32>().ok());
            assert_eq!(v, Some(3));
        });
        // Guard dropped → var restored to unset, mirroring the worker removing it.
        let v2 = std::env::var("OMT_TAKEOVER_WORKER_FD_TEST_ONLY_KEY")
            .ok()
            .and_then(|s| s.parse::<i32>().ok());
        assert_eq!(v2, None);
    }

    fn argv(xs: &[&str]) -> Vec<String> {
        xs.iter().map(|s| s.to_string()).collect()
    }

    /// issue #16, codex round 6: `omtc takeover --keep-holder` — the
    /// session-preserving takeover `omtc upgrade` starts — reaches the
    /// worker. The supervisor spawns it with the flag on its command line
    /// (the only channel it has), and the worker reads it back off its own.
    #[test]
    fn the_keep_holder_flag_is_read_and_handed_on_to_the_worker() {
        assert!(!super::keep_holder_requested(&argv(&[])), "a plain takeover");
        assert!(!super::keep_holder_requested(&argv(&["--force"])));
        assert!(super::keep_holder_requested(&argv(&["--keep-holder"])));
        assert!(super::keep_holder_requested(&argv(&["x", "--keep-holder", "y"])));
        assert_eq!(super::worker_args(false), vec!["takeover"]);
        assert_eq!(
            super::worker_args(true),
            vec!["takeover", "--keep-holder"],
            "the worker's argv is the supervisor's plus the flag"
        );
    }

    /// Both spawn paths build the worker's arguments from the one function.
    #[test]
    fn both_platforms_spawn_the_worker_with_worker_args() {
        let src = include_str!("cmd_takeover.rs");
        let production = src.split("#[cfg(all(test, unix))]").next().expect("tests module");
        let spawns = production.matches("worker_args(keep_holder)").count();
        assert_eq!(spawns, 2, "the Unix spawn and the Windows command line: {spawns}");
        assert!(
            !production.contains("&[\"takeover\"],"),
            "no platform spells the worker's argv by hand any more"
        );
        assert!(
            production.contains("run_terminal_foreground_with_status(true, Some(status), keep_holder)"),
            "the worker runs its transport with the flag it was given"
        );
    }
}
