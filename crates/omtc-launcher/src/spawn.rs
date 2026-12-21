use anyhow::{Context, Result};
use std::ffi::OsStr;
use std::path::Path;
#[cfg(unix)]
use std::process::Command;

/// Spawn the worker. Consumes platform-specific differences:
///
/// - Unix: replaces the current process image via `CommandExt::exec()`. The function
///   only returns if exec fails.
/// - Windows: spawns a detached child, returns the child PID. Caller then `ExitProcess(0)`.
pub enum SpawnOutcome {
    Replaced,        // unix — never observed because exec succeeded
    SpawnedPid(u32), // windows — detached child
}

pub fn spawn_worker<I, S>(
    exe: &Path,
    args: I,
    launcher_pid: u32,
    stdout_log: &Path,
) -> Result<SpawnOutcome>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    #[cfg(unix)]
    {
        let _ = stdout_log;
        let mut cmd = Command::new(exe);
        cmd.args(args);
        cmd.env("OMT_LAUNCHED_BY", launcher_pid.to_string());
        cmd.env(
            "OMT_LAUNCHER_CONTRACT",
            omt_common::version::LAUNCHER_CONTRACT,
        );
        use std::os::unix::process::CommandExt;
        let err = cmd.exec(); // only returns on failure
        Err(err).with_context(|| format!("exec {} failed", exe.display()))
    }
    #[cfg(windows)]
    {
        // The worker env markers ride along via the shared primitive below.
        let owned_args: Vec<String> = args
            .into_iter()
            .map(|a| a.as_ref().to_string_lossy().into_owned())
            .collect();
        let arg_refs: Vec<&str> = owned_args.iter().map(String::as_str).collect();
        let launched_by = launcher_pid.to_string();
        // Redirect child stdout/stderr to autostart.log, with handle
        // inheritance scoped to exactly those two files (gitea#29 codex
        // review P1-4): the bootstrap runs inside `omtc start`, whose
        // process may be an ssh/pipe session — an unscoped bInheritHandles
        // spawn would leak the caller's pipe handles into the long-lived
        // slot worker forever (`omtc start | grep` hangs on EOF).
        let log = std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(stdout_log)
            .context("open autostart.log for child stdio")?;
        let log2 = log.try_clone().context("clone log fd")?;
        let pid = crate::scoped_spawn::spawn_scoped_detached(
            &exe.to_string_lossy(),
            &arg_refs,
            &log,
            &log2,
            &[
                ("OMT_LAUNCHED_BY", launched_by.as_str()),
                (
                    "OMT_LAUNCHER_CONTRACT",
                    omt_common::version::LAUNCHER_CONTRACT,
                ),
            ],
        )
        .map_err(|e| anyhow::anyhow!("scoped spawn of the slot worker failed: {e}"))?;
        Ok(SpawnOutcome::SpawnedPid(pid))
    }
}

#[cfg(test)]
mod tests {
    /// gitea#29 codex review P1-4: the windows spawn must scope handle
    /// inheritance — without the attribute list a piped `omtc start` leaks
    /// its caller's pipe handles into the slot worker forever. No windows
    /// CI, so pin the structure at source level (same convention as
    /// omtc's detached_spawn windows_spawn_structure_tests).
    #[test]
    fn windows_spawn_scopes_handle_inheritance() {
        let src = include_str!("spawn.rs");
        let impl_part = src.split("#[cfg(test)]").next().unwrap_or(src);
        assert!(
            impl_part.contains("scoped_spawn::spawn_scoped_detached"),
            "windows worker spawn must go through the scoped-handle primitive"
        );
    }
}
