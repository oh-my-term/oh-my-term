use anyhow::{Context, Result};
use std::path::Path;
use std::thread::sleep;
use std::time::Duration;

pub const MAX_RETRIES: u32 = 3;
pub const RETRY_DELAY: Duration = Duration::from_millis(200);

/// Copy `src` over the slot at `dst`, recovering a slot that a live worker
/// keeps locked. Returns whether a locked-slot recovery was performed.
///
/// On Windows a running exe's image section is mapped with no write sharing,
/// so the slot copy fails with ERROR_SHARING_VIOLATION (32) whenever ANY
/// process still executes from `dst` — a transport that outlived its pid
/// file, an orphaned holder, anything. The launcher's failure is invisible to
/// its caller (restart only sees the launcher pid and a ready timeout; win
/// incident 2026-09-14), so instead of failing: rename the busy slot aside
/// (Windows allows renaming a running exe — the same trick the upgrade flow
/// uses for `omtc.exe` → `omtc.old.exe`) and copy a fresh one.
pub fn copy_with_recovery(src: &Path, dst: &Path, stale_dst: &Path) -> Result<bool> {
    match copy_with_retry(src, dst) {
        Ok(()) => Ok(false),
        Err(e) if slot_locked(&e) => {
            recover_locked_slot(dst, stale_dst).with_context(|| {
                format!(
                    "slot {} is locked by a live worker; rename-aside failed",
                    dst.display()
                )
            })?;
            copy_with_retry(src, dst).map(|_| true)
        }
        Err(e) => Err(e),
    }
}

/// Move a busy slot aside so a fresh copy can take its place. Best-effort on
/// the stale leftover: a `stale_dst` we fail to remove only makes the rename
/// fail, which surfaces to the caller.
pub fn recover_locked_slot(dst: &Path, stale_dst: &Path) -> std::io::Result<()> {
    if dst.exists() {
        let _ = std::fs::remove_file(stale_dst);
        std::fs::rename(dst, stale_dst)?;
    }
    Ok(())
}

/// Whether this copy error means "dst is mapped by a running process".
#[cfg(windows)]
fn slot_locked(e: &anyhow::Error) -> bool {
    e.downcast_ref::<std::io::Error>()
        .is_some_and(|io| io.raw_os_error() == Some(32))
}

#[cfg(not(windows))]
fn slot_locked(_e: &anyhow::Error) -> bool {
    false
}

pub fn copy_with_retry(src: &Path, dst: &Path) -> Result<()> {
    let mut last_err = None;
    for attempt in 0..MAX_RETRIES {
        match std::fs::copy(src, dst) {
            Ok(_) => return Ok(()),
            Err(e) => {
                if !is_retryable(&e) {
                    return Err(e).with_context(|| {
                        format!(
                            "copy {} -> {} (non-retryable)",
                            src.display(),
                            dst.display()
                        )
                    });
                }
                last_err = Some(e);
                if attempt + 1 < MAX_RETRIES {
                    sleep(RETRY_DELAY);
                }
            }
        }
    }
    Err(last_err.unwrap()).context("copy retries exhausted")
}

#[cfg(windows)]
fn is_retryable(e: &std::io::Error) -> bool {
    // ERROR_SHARING_VIOLATION = 32.
    e.raw_os_error() == Some(32)
}

#[cfg(unix)]
fn is_retryable(_e: &std::io::Error) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn copy_succeeds_first_try() {
        let d = tempdir().unwrap();
        let src = d.path().join("src.bin");
        let dst = d.path().join("dst.bin");
        std::fs::write(&src, b"data").unwrap();
        copy_with_retry(&src, &dst).unwrap();
        assert_eq!(std::fs::read(&dst).unwrap(), b"data");
    }

    #[cfg(unix)]
    #[test]
    fn unix_non_retryable_error_fails_fast() {
        let d = tempdir().unwrap();
        let src = d.path().join("nope.bin");
        let dst = d.path().join("dst.bin");
        let err = copy_with_retry(&src, &dst).unwrap_err();
        assert!(err.to_string().contains("non-retryable"), "{err}");
    }

    #[test]
    fn recover_locked_slot_moves_busy_slot_aside() {
        let d = tempdir().unwrap();
        let dst = d.path().join("omtc-run.exe");
        let stale = d.path().join("omtc-run.stale.exe");
        std::fs::write(&dst, b"old-slot-bytes").unwrap();

        recover_locked_slot(&dst, &stale).unwrap();

        assert!(!dst.exists(), "busy slot must be moved aside");
        assert_eq!(
            std::fs::read(&stale).unwrap(),
            b"old-slot-bytes",
            "the running image must stay intact under the stale name"
        );
        // Idempotent: a leftover stale file is replaced, then the rename works.
        recover_locked_slot(&dst, &stale).unwrap();
    }

    #[test]
    fn recover_locked_slot_is_noop_when_slot_missing() {
        let d = tempdir().unwrap();
        let dst = d.path().join("omtc-run.exe");
        let stale = d.path().join("omtc-run.stale.exe");
        recover_locked_slot(&dst, &stale).unwrap();
        assert!(!stale.exists());
    }

    /// Regression lock for the win incident: the slot copy must go through
    /// copy_with_recovery so a locked slot is renamed aside instead of
    /// failing the whole launcher invisibly (os error 32, restart timeout).
    #[test]
    fn sequence_uses_copy_with_recovery() {
        let src = include_str!("sequence.rs");
        assert!(
            src.contains("copy_with_recovery"),
            "sequence must copy the slot via copy_with_recovery"
        );
    }
}
