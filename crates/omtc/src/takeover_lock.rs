//! The open handle owns the takeover lock. Never unlink a contended lock:
//! another supervisor could then acquire a different file at the same path.

use fs2::FileExt;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::Path;

#[derive(Debug, thiserror::Error)]
pub enum LockError {
    #[error("takeover already in progress")]
    AlreadyHeld(Option<u32>),
    #[error("takeover lock io: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug)]
pub struct TakeoverLock {
    _file: File,
}

impl TakeoverLock {
    pub fn acquire(path: &Path) -> Result<Self, LockError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        if let Err(error) = file.try_lock_exclusive() {
            if error.raw_os_error() != fs2::lock_contended_error().raw_os_error() {
                return Err(error.into());
            }
            // Windows byte-range locks also prohibit reading the owner's PID.
            #[cfg(windows)]
            let pid = None;
            #[cfg(not(windows))]
            let pid = std::fs::read_to_string(path)
                .ok()
                .and_then(|s| s.trim().parse().ok());
            return Err(LockError::AlreadyHeld(pid));
        }
        file.set_len(0)?;
        writeln!(file, "{}", std::process::id())?;
        Ok(Self { _file: file })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn acquires_fresh_lock() {
        let d = tempdir().unwrap();
        let p = d.path().join("takeover.lock");
        let _held = TakeoverLock::acquire(&p).unwrap();
    }

    #[test]
    fn second_acquire_fails_with_alreadyheld() {
        let d = tempdir().unwrap();
        let p = d.path().join("takeover.lock");
        let _held = TakeoverLock::acquire(&p).unwrap();
        let err = TakeoverLock::acquire(&p).unwrap_err();
        match err {
            LockError::AlreadyHeld(pid) => {
                assert_eq!(pid, (!cfg!(windows)).then(std::process::id));
            }
            other => panic!("expected AlreadyHeld, got {other:?}"),
        }
    }

    #[test]
    fn contention_before_pid_write_does_not_replace_the_lock() {
        let d = tempdir().unwrap();
        let path = d.path().join("takeover.lock");
        let file = File::create(&path).unwrap();
        file.try_lock_exclusive().unwrap();
        for _ in 0..2 {
            assert!(matches!(
                TakeoverLock::acquire(&path),
                Err(LockError::AlreadyHeld(None))
            ));
        }
        drop(file);
        TakeoverLock::acquire(&path).unwrap();
    }

    #[test]
    fn release_on_drop_allows_reacquire() {
        let d = tempdir().unwrap();
        let p = d.path().join("takeover.lock");
        {
            let _held = TakeoverLock::acquire(&p).unwrap();
        }
        let _again = TakeoverLock::acquire(&p).unwrap();
    }

    #[test]
    fn stale_lockfile_with_dead_pid_is_reused() {
        let d = tempdir().unwrap();
        let p = d.path().join("takeover.lock");
        std::fs::write(&p, format!("{}\n", u32::MAX)).unwrap();
        let _reaped = TakeoverLock::acquire(&p).expect("stale lock should be reclaimed");
    }
}
