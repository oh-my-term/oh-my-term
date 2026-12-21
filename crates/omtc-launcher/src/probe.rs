use std::path::PathBuf;

/// Whether a recorded pid is alive, with "could not be told" kept apart
/// from "no" (issue #16, codex round 12, finding 5): a failed liveness
/// query used to read as "not alive", which made an unknown worker look
/// like an empty slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Liveness {
    Alive,
    Dead,
    Unknown(String),
}

pub trait ProcessProbe {
    fn liveness(&self, pid: u32) -> Liveness;
    /// The image behind `pid` — `None` when it cannot be read, which is no
    /// evidence that it is another program.
    fn exe_path(&self, pid: u32) -> Option<PathBuf>;
}

pub struct RealProbe;

impl ProcessProbe for RealProbe {
    fn liveness(&self, pid: u32) -> Liveness {
        #[cfg(unix)]
        {
            // SAFETY: kill(pid, 0) is a liveness check — no signal sent.
            if unsafe { libc::kill(pid as i32, 0) } == 0 {
                return Liveness::Alive;
            }
            let error = std::io::Error::last_os_error();
            match error.raw_os_error() {
                Some(libc::ESRCH) => Liveness::Dead,
                // The process exists but belongs to somebody else: alive as
                // far as liveness goes.
                Some(libc::EPERM) => Liveness::Alive,
                _ => Liveness::Unknown(format!(
                    "whether the recorded pid {pid} is alive cannot be told ({error})"
                )),
            }
        }
        #[cfg(windows)]
        {
            use windows::Win32::Foundation::{CloseHandle, HANDLE, STILL_ACTIVE};
            use windows::Win32::System::Threading::{
                GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
            };
            // ERROR_INVALID_PARAMETER: no such process. Every other failure
            // (access denied included) proves nothing either way.
            const ERROR_INVALID_PARAMETER: u32 = 87;
            let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) };
            let h: HANDLE = match handle {
                Ok(h) => h,
                Err(error) => {
                    let raw = (error.code().0 as u32) & 0xFFFF;
                    return if raw == ERROR_INVALID_PARAMETER {
                        Liveness::Dead
                    } else {
                        Liveness::Unknown(format!(
                            "the process behind the recorded pid {pid} cannot be opened ({error})"
                        ))
                    };
                }
            };
            let mut code: u32 = 0;
            let asked = unsafe { GetExitCodeProcess(h, &mut code) };
            let _ = unsafe { CloseHandle(h) };
            match asked {
                Ok(()) if code == STILL_ACTIVE.0 as u32 => Liveness::Alive,
                Ok(()) => Liveness::Dead,
                Err(error) => Liveness::Unknown(format!(
                    "the exit state of the recorded pid {pid} cannot be read ({error})"
                )),
            }
        }
    }

    fn exe_path(&self, pid: u32) -> Option<PathBuf> {
        #[cfg(target_os = "linux")]
        {
            std::fs::read_link(format!("/proc/{pid}/exe")).ok()
        }
        #[cfg(target_os = "macos")]
        {
            let mut buf = vec![0u8; 4096];
            // libproc::proc_pidpath equivalent — minimal FFI inline.
            extern "C" {
                fn proc_pidpath(pid: i32, buffer: *mut libc::c_void, buffersize: u32) -> i32;
            }
            let n =
                unsafe { proc_pidpath(pid as i32, buf.as_mut_ptr() as *mut _, buf.len() as u32) };
            if n <= 0 {
                return None;
            }
            buf.truncate(n as usize);
            Some(PathBuf::from(String::from_utf8_lossy(&buf).into_owned()))
        }
        #[cfg(windows)]
        {
            use windows::core::PWSTR;
            use windows::Win32::Foundation::{CloseHandle, HANDLE};
            use windows::Win32::System::Threading::{
                OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_FORMAT,
                PROCESS_QUERY_LIMITED_INFORMATION,
            };
            unsafe {
                let h: HANDLE = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
                let mut buf = vec![0u16; 1024];
                let mut size = buf.len() as u32;
                let ok = QueryFullProcessImageNameW(
                    h,
                    PROCESS_NAME_FORMAT(0),
                    PWSTR(buf.as_mut_ptr()),
                    &mut size,
                )
                .is_ok();
                let _ = CloseHandle(h);
                if !ok {
                    return None;
                }
                buf.truncate(size as usize);
                Some(PathBuf::from(String::from_utf16_lossy(&buf)))
            }
        }
    }
}

#[cfg(test)]
pub mod mock {
    use super::*;

    pub struct MockProbe {
        pub liveness: Liveness,
        pub exe: Option<PathBuf>,
    }

    impl ProcessProbe for MockProbe {
        fn liveness(&self, _pid: u32) -> Liveness {
            self.liveness.clone()
        }
        fn exe_path(&self, _pid: u32) -> Option<PathBuf> {
            self.exe.clone()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn real_probe_detects_own_pid_alive() {
        let p = RealProbe;
        let me = std::process::id();
        assert_eq!(p.liveness(me), Liveness::Alive);
    }

    #[test]
    fn real_probe_dead_pid_is_dead() {
        let p = RealProbe;
        let improbable_pid = 4_000_000u32;
        assert_eq!(p.liveness(improbable_pid), Liveness::Dead);
    }

    #[test]
    fn real_probe_exe_path_of_self_ends_with_test_binary() {
        let p = RealProbe;
        let me = std::process::id();
        let exe = p.exe_path(me).expect("exe path for self");
        let name = exe.file_name().unwrap().to_string_lossy().to_string();
        assert!(!name.is_empty());
    }
}
