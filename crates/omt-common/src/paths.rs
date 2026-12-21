//! Shared filesystem paths used by omtc + omtc-launcher.

use std::ffi::OsStr;
use std::path::PathBuf;

pub fn omt_dir() -> PathBuf {
    omt_dir_from(
        std::env::var("OMT_DIR").ok().as_deref().map(OsStr::new),
        std::env::var_os("HOME").as_deref(),
        std::env::var_os("USERPROFILE").as_deref(),
    )
}

/// [`omt_dir`] on explicit environment values — the ONE rule both the
/// writer and a verifier of another process's record directory use (issue
/// #16, codex round 11, finding 4: they used to drift on a set-but-empty
/// `OMT_DIR`, the writer honouring it and the verifier filtering it out).
///
/// `OMT_DIR` wins whenever it is SET, even empty: an empty value names the
/// process's working directory, which anchors nothing — a verifier must
/// treat the result as not absolute, never silently substitute the profile.
/// Only an absent `OMT_DIR` falls back to `<profile>/.omt` (`$HOME` on
/// Unix, `%USERPROFILE%` on Windows), as the launcher's own `omt_dir` does.
pub fn omt_dir_from(
    omt_dir: Option<&OsStr>,
    home: Option<&OsStr>,
    userprofile: Option<&OsStr>,
) -> PathBuf {
    if let Some(dir) = omt_dir {
        return PathBuf::from(dir);
    }
    profile_dir(home, userprofile).join(".omt")
}

/// The profile directory the launcher's fallback uses on this platform.
fn profile_dir(home: Option<&OsStr>, userprofile: Option<&OsStr>) -> PathBuf {
    #[cfg(unix)]
    {
        let _ = userprofile;
        home.map(PathBuf::from).unwrap_or_default()
    }
    #[cfg(windows)]
    {
        let _ = home;
        userprofile.map(PathBuf::from).unwrap_or_default()
    }
    #[cfg(not(any(unix, windows)))]
    {
        home.or(userprofile).map(PathBuf::from).unwrap_or_default()
    }
}

pub fn home_dir() -> Option<PathBuf> {
    #[cfg(unix)]
    {
        std::env::var_os("HOME").map(PathBuf::from)
    }
    #[cfg(windows)]
    {
        std::env::var_os("USERPROFILE").map(PathBuf::from)
    }
}

pub fn exe_suffix() -> &'static str {
    if cfg!(windows) { ".exe" } else { "" }
}

pub fn omtc_path() -> PathBuf {
    omt_dir().join(format!("omtc{}", exe_suffix()))
}

pub fn omtc_launcher_path() -> PathBuf {
    omt_dir().join(format!("omtc-launcher{}", exe_suffix()))
}

pub fn omtc_run_path() -> PathBuf {
    omt_dir().join(format!("omtc-run{}", exe_suffix()))
}

/// Where the launcher parks a slot exe it had to move aside because a live
/// worker still executed it (Windows denies overwriting a running exe but
/// allows renaming it). Uninstall removes the whole dir, so nothing else
/// needs to track this file.
pub fn omtc_run_stale_path() -> PathBuf {
    omt_dir().join(format!("omtc-run.stale{}", exe_suffix()))
}

pub fn launcher_lock_path() -> PathBuf {
    omt_dir().join("launcher.lock")
}

pub fn worker_pid_path() -> PathBuf {
    omt_dir().join("worker.pid")
}

pub fn autostart_log_path() -> PathBuf {
    omt_dir().join("autostart.log")
}

pub fn terminal_log_path() -> PathBuf {
    omt_dir().join("terminal.log")
}

pub fn terminal_crash_path() -> PathBuf {
    omt_dir().join("terminal-crash.json")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    static OMT_DIR_ENV_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn omt_dir_respects_override() {
        let _guard = OMT_DIR_ENV_LOCK.lock().unwrap();
        temp_env::with_var("OMT_DIR", Some("/tmp/omt-test"), || {
            assert_eq!(omt_dir(), PathBuf::from("/tmp/omt-test"));
        });
    }

    #[test]
    fn run_path_has_exe_suffix_on_windows() {
        let p = omtc_run_path();
        let name = p.file_name().unwrap().to_string_lossy().to_string();
        if cfg!(windows) {
            assert!(name.ends_with(".exe"), "got {name}");
        } else {
            assert_eq!(name, "omtc-run");
        }
    }

    #[test]
    fn all_paths_under_omt_dir() {
        let _guard = OMT_DIR_ENV_LOCK.lock().unwrap();
        temp_env::with_var("OMT_DIR", Some("/tmp/omt-xyz"), || {
            let d = omt_dir();
            for p in [
                omtc_path(),
                omtc_launcher_path(),
                omtc_run_path(),
                omtc_run_stale_path(),
                launcher_lock_path(),
                worker_pid_path(),
                autostart_log_path(),
                terminal_log_path(),
                terminal_crash_path(),
            ] {
                assert!(p.starts_with(&d), "{p:?} not under {d:?}");
            }
        });
    }

    #[test]
    fn terminal_paths_use_stable_file_names() {
        assert_eq!(
            terminal_log_path().file_name().unwrap().to_string_lossy(),
            "terminal.log"
        );
        assert_eq!(
            terminal_crash_path().file_name().unwrap().to_string_lossy(),
            "terminal-crash.json"
        );
    }
}
