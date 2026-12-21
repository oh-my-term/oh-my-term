//! Windows-only scoped-handle detached spawn, shared by the slot bootstrap
//! (`spawn::spawn_worker`) and omtc's `detached_spawn` module. Extracted
//! verbatim from omtc's battle-tested `windows_spawn_detached` (gitea#29
//! codex review P1-4: the in-process bootstrap must scope handle
//! inheritance exactly like the old standalone launcher never did — an
//! unscoped bInheritHandles spawn leaks the caller's pipe handles into the
//! long-lived slot worker and hangs piped callers).

use std::ffi::OsStr;
use std::fs::File;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::AsRawHandle;

/// Hand-rolled CreateProcessW with a scoped handle-inheritance list.
///
/// With bInheritHandles, a spawn that does NOT scope via
/// PROC_THREAD_ATTRIBUTE_HANDLE_LIST leaks every inheritable handle of the
/// caller into the child (std Command's default). A detached worker spawned
/// that way inherits e.g. a piped caller's stdout write end and keeps it
/// open forever — `omtc start | grep` then hangs on an EOF that never
/// arrives. The child's stdio is exactly the two passed files; its
/// environment is the caller's plus `extra_env` (same-name entries
/// replaced).
pub fn spawn_scoped_detached(
    exe: &str,
    args: &[&str],
    out_file: &File,
    err_file: &File,
    extra_env: &[(&str, &str)],
) -> Result<u32, String> {
    use windows_sys::Win32::Foundation::{
        CloseHandle, SetHandleInformation, HANDLE, HANDLE_FLAG_INHERIT,
    };
    use windows_sys::Win32::System::Threading::{
        CreateProcessW, DeleteProcThreadAttributeList, InitializeProcThreadAttributeList,
        UpdateProcThreadAttribute, CREATE_BREAKAWAY_FROM_JOB, CREATE_UNICODE_ENVIRONMENT,
        DETACHED_PROCESS, EXTENDED_STARTUPINFO_PRESENT, LPPROC_THREAD_ATTRIBUTE_LIST,
        PROCESS_INFORMATION, PROC_THREAD_ATTRIBUTE_HANDLE_LIST, STARTF_USESTDHANDLES,
        STARTUPINFOEXW,
    };

    // std opens files non-inheritable; the attribute list only re-scopes
    // WHICH handles may propagate, it does not set the per-handle flag —
    // mark ours inheritable first (std::process does the same when
    // converting Stdio).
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

    // lpCommandLine must be writable for CreateProcessW — Windows may
    // modify it in-place. Use as_mut_ptr (not as_ptr) to avoid latent UB.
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
    // CREATE_NEW_PROCESS_GROUP causes child STATUS_DLL_INIT_FAILED
    // (0xC0000142) due to inherited console conflicting with pseudo-console.
    // CREATE_BREAKAWAY_FROM_JOB: escape any KILL_ON_JOB_CLOSE job the
    // parent belongs to (notably OpenSSH Server's session job), so the
    // long-lived worker survives the spawner's exit.
    let env_block = environment_block_with(extra_env)?;
    let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    // CREATE_UNICODE_ENVIRONMENT: lpEnvironment is a UTF-16 block — without
    // this flag CreateProcessW reads it as ANSI and every variable
    // (OMT_LAUNCHED_BY included) arrives garbled, so the slot worker's
    // validate_launched() would never pass (codex review round 2 P0).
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
            1, /* bInheritHandles = TRUE, scoped by the attribute list */
            flags,
            env_block.as_ptr() as _, // caller env + extra_env (null = plain inherit)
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

/// UTF-16 environment block ("NAME=VALUE\0…\0\0") = the caller's variables
/// with `extra_env` applied (same-name entries replaced, case-insensitively
/// as Windows treats them). Fails closed: if the caller's environment
/// cannot be read, returns Err rather than silently dropping it (the child
/// would run with a fraction of its expected configuration).
fn environment_block_with(extra_env: &[(&str, &str)]) -> Result<Vec<u16>, String> {
    use windows_sys::Win32::System::Environment::{
        FreeEnvironmentStringsW, GetEnvironmentStringsW,
    };

    struct EnvStrings(*mut u16);
    impl Drop for EnvStrings {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { FreeEnvironmentStringsW(self.0) };
            }
        }
    }

    let owned = EnvStrings(unsafe { GetEnvironmentStringsW() });
    if owned.0.is_null() {
        return Err(
            "GetEnvironmentStringsW returned NULL: cannot build the child environment".into(),
        );
    }

    let mut block: Vec<u16> = Vec::new();
    let extra_names: Vec<String> = extra_env
        .iter()
        .map(|(k, _)| k.to_ascii_uppercase())
        .collect();

    let mut cursor = owned.0;
    unsafe {
        while *cursor != 0 {
            // Copy one "NAME=VALUE\0" entry unless an extra overrides it.
            let mut entry: Vec<u16> = Vec::new();
            let mut scan = cursor;
            while *scan != 0 {
                entry.push(*scan);
                scan = scan.add(1);
            }
            let as_string = String::from_utf16_lossy(&entry);
            let name = as_string
                .split_once('=')
                .map(|(k, _)| k.to_ascii_uppercase())
                .unwrap_or_default();
            if !name.is_empty() && !extra_names.contains(&name) {
                block.extend_from_slice(&entry);
                block.push(0);
            }
            cursor = scan.add(1);
        }
    }
    for (key, value) in extra_env {
        let entry = format!("{key}={value}");
        block.extend(entry.encode_utf16());
        block.push(0);
    }
    block.push(0); // terminating double-NUL
    Ok(block)
}

// Contract tests live in tests/scoped_spawn_contract.rs: this module is
// #[cfg(windows)], so an in-module #[test] never runs on the Linux dev
// box — the integration test compiles everywhere and pins usage shapes
// rather than bare identifiers (codex reviews round 2 + round 4).
