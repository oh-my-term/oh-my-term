//! Validates that the current process was launched from the omtc-run slot.
//! If not, runs the slot-bootstrap sequence in-process: copy `omtc` to the
//! `omtc-run` slot and hand off to it (the standalone omtc-launcher binary
//! this used to re-exec was retired by the gitea#29 merge — the sequence now
//! lives in the omtc-launcher library and runs inside `omtc start`).
//!
//! See design spec D10 + D11 and (archived specs, see git history) §4.3.

use omt_common::paths;
use std::path::Path;

/// Returns Ok(()) if this process was launched via the slot handoff from
/// the expected slot path. Returns Err(reason) if either the env var or the
/// current_exe path does not match — caller should then bootstrap the slot.
pub fn validate_launched() -> Result<(), &'static str> {
    if std::env::var("OMT_LAUNCHED_BY").is_err() {
        return Err("OMT_LAUNCHED_BY not set");
    }
    let me = std::env::current_exe().map_err(|_| "current_exe failed")?;
    let expected = paths::omtc_run_path();
    if !canon_eq(&me, &expected) {
        return Err("current_exe does not match omtc-run slot");
    }
    Ok(())
}

/// The slot-bootstrap handoff (Windows `omtc start`): when this process is
/// NOT the slot worker, run the launcher sequence — pidfile gate, launcher
/// lock, copy `omtc` to the omtc-run slot, then spawn the slot worker
/// detached (Unix exec / Windows CreateProcessW with a scoped handle list,
/// see omtc_launcher::spawn). The spawned worker re-enters `omtc start` as
/// the slot process, `validate_launched` passes, and this never recurses.
///
/// This process exits with the sequence's code; the worker carries on.
pub fn ensure_launched(args: &[String]) {
    if let Err(reason) = validate_launched() {
        tracing::info!(
            reason,
            "omtc start not slot-launched, bootstrapping the omtc-run slot"
        );
        let mut argv: Vec<String> = Vec::with_capacity(args.len() + 2);
        argv.push("omtc".to_string());
        argv.push("start".to_string());
        argv.extend_from_slice(args);
        std::process::exit(omtc_launcher::sequence::run(argv));
    }
}

fn canon_eq(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    // Both tests mutate the process-wide OMT_LAUNCHED_BY env var. Serialise
    // them with a shared mutex so cargo's default parallel runner can't race.
    static ENV_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn missing_env_is_rejected() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        temp_env::with_var_unset("OMT_LAUNCHED_BY", || {
            assert!(validate_launched().is_err());
        });
    }

    #[test]
    fn env_present_but_wrong_exe_rejected() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // current_exe() in tests points at the test binary, not ~/.omt/omtc-run.
        temp_env::with_var("OMT_LAUNCHED_BY", Some("999"), || {
            assert!(validate_launched().is_err());
        });
    }
}
