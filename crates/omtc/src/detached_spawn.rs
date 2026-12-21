#[cfg(unix)]
use std::process::Command;

// ---------------------------------------------------------------------------
// Detached child-process spawning
// ---------------------------------------------------------------------------

/// Spawn a detached child (own session on unix / no console + job breakaway on
/// windows) whose only inherited descriptors are its stdio redirects, and
/// return its pid. The child outlives the caller by design.
pub(crate) fn spawn_detached(exe: &str, args: &[&str]) -> Result<u32, String> {
    #[cfg(unix)]
    {
        let mut cmd = new_detached_cmd(exe, args);
        cmd.spawn().map(|c| c.id()).map_err(|e| e.to_string())
    }
    #[cfg(windows)]
    {
        windows_spawn_detached(exe, args)
    }
}

#[cfg(unix)]
pub(crate) fn new_detached_cmd(exe: &str, args: &[&str]) -> Command {
    new_detached_cmd_with_extra_fd(exe, args, None)
}

#[cfg(unix)]
pub(crate) fn new_detached_cmd_with_extra_fd(
    exe: &str,
    args: &[&str],
    extra_fd: Option<(std::os::fd::RawFd, std::os::fd::RawFd)>,
) -> Command {
    use std::os::unix::process::CommandExt;

    // Parent auto-reaps children so they don't become zombies. The child
    // resets SIGCHLD to SIG_DFL inside pre_exec so wait()-based helpers
    // (e.g. Command::output()) still work in the detached process.
    //
    // Not in the unit-test binary. The disposition belongs to the whole
    // process and every test of `omtc` shares one: set once — by this
    // function's own tests as much as by any test that reaches a production
    // spawn — it stays set, and from then on every child another test
    // spawned is reaped behind that test's back; its next `try_wait` /
    // `wait` answers ECHILD (issue #16: flakes in
    // `a_parked_child_exits_on_its_own_once_the_test_process_is_gone`, and
    // in tests that compile a stand-in with rustc). No test relies on the
    // auto-reap; the child's own reset below stays as it is.
    if !cfg!(test) {
        unsafe {
            libc::signal(libc::SIGCHLD, libc::SIG_IGN);
        }
    }

    let mut cmd = Command::new(exe);
    cmd.args(args);
    unsafe {
        cmd.pre_exec(move || {
            // Detach from controlling terminal + process group.
            libc::setsid();

            // Reset signal dispositions for the child.
            //   SIGPIPE = IGN: a supervisor exit that closes our pipe
            //                  read end must not kill us on the next write.
            //   SIGCHLD = DFL: parent set SIG_IGN for auto-reap; inheritance
            //                  would break wait()-based calls in the child.
            libc::signal(libc::SIGPIPE, libc::SIG_IGN);
            libc::signal(libc::SIGCHLD, libc::SIG_DFL);

            if let Some((src, dst)) = extra_fd {
                if libc::dup2(src, dst) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                // Clear FD_CLOEXEC so the fd survives exec().
                if libc::fcntl(dst, libc::F_SETFD, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
    if let Ok(log_file) = open_terminal_log_file() {
        match log_file.try_clone().or_else(|_| open_terminal_log_file()) {
            Ok(stderr_file) => {
                cmd.stdout(std::process::Stdio::from(log_file));
                cmd.stderr(std::process::Stdio::from(stderr_file));
            }
            Err(_) => {
                cmd.stdout(std::process::Stdio::from(log_file));
                cmd.stderr(std::process::Stdio::null());
            }
        }
    } else {
        cmd.stdout(std::process::Stdio::null());
        cmd.stderr(std::process::Stdio::null());
    }
    cmd.stdin(std::process::Stdio::null());
    cmd
}

#[cfg(unix)]
fn open_terminal_log_file() -> std::io::Result<std::fs::File> {
    let log_path = omt_common::paths::terminal_log_path();
    if let Some(parent) = log_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    omtc_launcher::log::open_truncate_if_large(&log_path)
}

/// Hand-rolled CreateProcessW with a scoped handle-inheritance list.
///
/// With bInheritHandles, a spawn that does NOT scope via
/// PROC_THREAD_ATTRIBUTE_HANDLE_LIST leaks every inheritable handle of the
/// caller into the child (std Command's default). A detached holder spawned
/// that way inherits e.g. a piped caller's stdout write end and keeps it open
/// forever — `omtc ls | grep` then hangs on an EOF that never arrives. std
/// gained `raw_attribute_list` in Rust 1.87, but we keep the hand-rolled
/// CreateProcessW: it mirrors the battle-tested block in cmd_takeover.rs and
/// pins the stdio-handles×attribute-list interaction explicitly.
#[cfg(windows)]
fn windows_spawn_detached(exe: &str, args: &[&str]) -> Result<u32, String> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{
        CloseHandle, HANDLE, HANDLE_FLAG_INHERIT, SetHandleInformation,
    };
    use windows_sys::Win32::System::Threading::{
        CREATE_BREAKAWAY_FROM_JOB, CreateProcessW, DETACHED_PROCESS, DeleteProcThreadAttributeList,
        EXTENDED_STARTUPINFO_PRESENT, InitializeProcThreadAttributeList,
        LPPROC_THREAD_ATTRIBUTE_LIST, PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROCESS_INFORMATION,
        STARTF_USESTDHANDLES, STARTUPINFOEXW, UpdateProcThreadAttribute,
    };

    // stdio redirect targets: <config dir>/<first arg>.log, else the NUL
    // device. Both children keep real handles so the attribute list below is
    // never empty (an empty list is not a documented value).
    let log_path = omtc_lib::config::ClientConfig::default_config_path()
        .parent()
        .unwrap_or(std::path::Path::new("."))
        .join(format!("{}.log", args.first().unwrap_or(&"detached")));
    let out_file = std::fs::File::create(&log_path)
        .or_else(|_| std::fs::File::create("NUL"))
        .map_err(|e| format!("open stdio log: {}", e))?;
    let err_file = out_file
        .try_clone()
        .or_else(|_| std::fs::File::create("NUL"))
        .map_err(|e| format!("clone stdio log: {}", e))?;

    // std opens files non-inheritable; the attribute list only re-scopes WHICH
    // handles may propagate, it does not set the per-handle flag — mark ours
    // inheritable first (std::process does the same when converting Stdio).
    let out_handle = out_file.as_raw_handle() as HANDLE;
    let err_handle = err_file.as_raw_handle() as HANDLE;
    for handle in [out_handle, err_handle] {
        if unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) } == 0 {
            return Err(format!(
                "SetHandleInformation: {}",
                std::io::Error::last_os_error()
            ));
        }
    }

    // lpCommandLine must be writable for CreateProcessW — Windows may modify
    // it in-place. Use as_mut_ptr (not as_ptr) to avoid latent UB.
    let mut cmdline: Vec<u16> = OsStr::new(&format!(
        "\"{}\"{}",
        exe,
        args.iter().map(|a| format!(" \"{a}\"")).collect::<String>()
    ))
    .encode_wide()
    .chain(std::iter::once(0))
    .collect();

    let handles = [out_handle, err_handle];

    // Initialize attribute list with 1 slot.
    let mut size: usize = 0;
    unsafe { InitializeProcThreadAttributeList(std::ptr::null_mut(), 1, 0, &mut size) };
    let mut attr_buf: Vec<u8> = vec![0; size];
    let attr_list = attr_buf.as_mut_ptr() as LPPROC_THREAD_ATTRIBUTE_LIST;
    if unsafe { InitializeProcThreadAttributeList(attr_list, 1, 0, &mut size) } == 0 {
        return Err(format!(
            "InitializeProcThreadAttributeList: {}",
            std::io::Error::last_os_error()
        ));
    }
    let ok = unsafe {
        UpdateProcThreadAttribute(
            attr_list,
            0,
            PROC_THREAD_ATTRIBUTE_HANDLE_LIST as _,
            handles.as_ptr() as _,
            std::mem::size_of::<HANDLE>() * handles.len(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        unsafe { DeleteProcThreadAttributeList(attr_list) };
        return Err("UpdateProcThreadAttribute".into());
    }

    let mut si: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
    si.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
    si.lpAttributeList = attr_list;
    si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    si.StartupInfo.hStdInput = std::ptr::null_mut();
    si.StartupInfo.hStdOutput = out_handle;
    si.StartupInfo.hStdError = err_handle;

    // DETACHED_PROCESS: no inherited console. Required for ConPTY to work —
    // CREATE_NEW_PROCESS_GROUP causes child STATUS_DLL_INIT_FAILED (0xC0000142)
    // due to inherited console conflicting with pseudo-console.
    // CREATE_BREAKAWAY_FROM_JOB: escape any KILL_ON_JOB_CLOSE job the parent
    // belongs to (notably OpenSSH Server's session job), so the long-lived
    // daemon survives the spawner's exit.
    let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    let flags = DETACHED_PROCESS | CREATE_BREAKAWAY_FROM_JOB | EXTENDED_STARTUPINFO_PRESENT;
    let ok = unsafe {
        CreateProcessW(
            std::ptr::null(),
            cmdline.as_mut_ptr() as _,
            std::ptr::null(),
            std::ptr::null(),
            1, /* bInheritHandles = TRUE, scoped by the attribute list */
            flags,
            std::ptr::null(), // inherit the caller's environment block
            std::ptr::null(),
            &si.StartupInfo,
            &mut pi,
        )
    };
    unsafe { DeleteProcThreadAttributeList(attr_list) };
    if ok == 0 {
        return Err(format!(
            "CreateProcessW: {}",
            std::io::Error::last_os_error()
        ));
    }
    let pid = pi.dwProcessId;
    unsafe {
        CloseHandle(pi.hThread);
        CloseHandle(pi.hProcess);
    }
    Ok(pid)
}

/// The windows spawn path must scope handle inheritance via
/// PROC_THREAD_ATTRIBUTE_HANDLE_LIST — an unscoped bInheritHandles spawn
/// leaks the caller's pipe handles into the detached child and hangs every
/// piped caller (`omtc ls | grep`). No windows CI exists, so guard the
/// structure here (same convention as the uds_client source tests).
#[cfg(test)]
mod windows_spawn_structure_tests {
    #[test]
    fn windows_detached_spawn_scopes_handle_inheritance() {
        let src = include_str!("detached_spawn.rs");
        assert!(
            src.contains("PROC_THREAD_ATTRIBUTE_HANDLE_LIST"),
            "windows_spawn_detached must scope handle inheritance"
        );
        assert!(
            src.contains("fn windows_spawn_detached"),
            "windows_spawn_detached must exist"
        );
        // Assembled at runtime so the forbidden identifier does not appear
        // verbatim in this file (the test reads its own source).
        let forbidden = ["new_", "detached_", "cmd_with_", "extra_", "handle"].concat();
        assert!(
            !src.contains(&forbidden),
            "the unscoped std::process::Command windows spawn must not come back"
        );
    }
}

#[cfg(all(test, unix))]
mod new_detached_cmd_tests {
    use super::*;
    use std::io::Read;
    use std::os::fd::AsRawFd;

    /// The unit-test build leaves the process-wide SIGCHLD disposition
    /// alone (the note in `new_detached_cmd_with_extra_fd` says why).
    #[test]
    fn building_a_detached_command_leaves_sigchld_alone_in_tests() {
        // Building the command opens the terminal log under OMT_DIR — the
        // two tests below keep that inside a temporary directory and take
        // the shared env lock for it; same here (issue #16, codex round 5:
        // a legitimate OMT_DIR from the shell must not be written to).
        let _guard = crate::runtime::TEST_ENV_LOCK.lock().unwrap();
        let mut before: libc::sigaction = unsafe { std::mem::zeroed() };
        assert_eq!(
            unsafe { libc::sigaction(libc::SIGCHLD, std::ptr::null(), &mut before) },
            0
        );
        let temp = tempfile::TempDir::new().unwrap();
        temp_env::with_var("OMT_DIR", Some(temp.path()), || {
            let _ = new_detached_cmd("true", &[]);
        });
        let mut current: libc::sigaction = unsafe { std::mem::zeroed() };
        assert_eq!(
            unsafe { libc::sigaction(libc::SIGCHLD, std::ptr::null(), &mut current) },
            0
        );
        assert_eq!(current.sa_sigaction, before.sa_sigaction);
        assert_ne!(current.sa_sigaction, libc::SIG_IGN);
    }

    #[test]
    fn extra_fd_is_inherited_and_not_cloexec() {
        // The detached child's stdio goes to the terminal log under OMT_DIR
        // — else under the user's real ~/.om (issue #16, codex round 5: this
        // test used to open that one). Same lock as the test above.
        let _guard = crate::runtime::TEST_ENV_LOCK.lock().unwrap();
        let temp = tempfile::TempDir::new().unwrap();
        temp_env::with_var("OMT_DIR", Some(temp.path()), || {
            // Create a pipe; spawn /bin/sh with extra fd = pipe write end at fd 3.
            // Have the shell write a known string to fd 3. Read it back.
            let p = crate::takeover_pipe::create_status_pipe().unwrap();
            let write_fd = p.write.as_raw_fd();
            let mut cmd = new_detached_cmd_with_extra_fd(
                "/bin/sh",
                &["-c", "printf HELLO_FROM_FD3 >&3"],
                Some((write_fd, 3)),
            );
            let mut child = cmd.spawn().expect("spawn");
            drop(p.write); // Parent closes its copy.
            let _ = child.wait();
            let mut s = String::new();
            let mut f = std::fs::File::from(p.read);
            f.read_to_string(&mut s).unwrap();
            assert_eq!(s, "HELLO_FROM_FD3");
        });
    }

    // The detachment contract under test: the child is reaped by init, never
    // waited on by this process.
    #[test]
    #[allow(clippy::zombie_processes)]
    fn detached_unix_commands_append_to_terminal_log() {
        // Shared with the orphan-sweep env readers (runtime::TEST_ENV_LOCK):
        // this transient OMT_DIR repoint would otherwise race the sweep's
        // own-scope derivation (OMT_DIR outranks HOME in instance_scope_from).
        let _guard = crate::runtime::TEST_ENV_LOCK.lock().unwrap();
        let temp = tempfile::TempDir::new().unwrap();
        temp_env::with_var("OMT_DIR", Some(temp.path()), || {
            let mut cmd = new_detached_cmd(
                "/bin/sh",
                &["-c", "printf 'stdout-line\\n'; printf 'stderr-line\\n' >&2"],
            );
            let _child = cmd.spawn().expect("spawn");

            let log_path
 = omt_common::paths::terminal_log_path();
            let mut log = String::new();
            for _ in 0..20 {
                if let Ok(data) = std::fs::read_to_string(&log_path) {
                    log = data;
                    if log.contains("stdout-line") && log.contains("stderr-line") {
                        break;
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            assert!(
                log_path.exists(),
                "terminal log missing at {}",
                log_path.display()
            );
            assert!(
                log.contains("stdout-line"),
                "stdout should be redirected into terminal.log: {log}"
            );
            assert!(
                log.contains("stderr-line"),
                "stderr should be redirected into terminal.log: {log}"
            );
        });
    }
}
