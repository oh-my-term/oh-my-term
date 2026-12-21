use anyhow::{anyhow, Context, Result};
use fs2::FileExt;
use std::fs::{File, OpenOptions};
use std::path::Path;
use std::time::{Duration, Instant};

/// Exclusive lock on `path`. Call `try_acquire_with_timeout` to block up to
/// `timeout`. Drop the returned handle to release.
///
/// Unix: after acquire, `FD_CLOEXEC` is explicitly CLEARED on the underlying
/// fd so the lock transfers across `CommandExt::exec()` to the worker (see
/// D11). Do not wrap this handle in a smart pointer that closes the fd on
/// drop before exec — that would release the lock early.
#[derive(Debug)]
pub struct LauncherLock {
    file: File,
}

impl LauncherLock {
    pub fn try_acquire_with_timeout(path: &Path, timeout: Duration) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).context("create launcher.lock parent dir")?;
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .context("open launcher.lock")?;

        let deadline = Instant::now() + timeout;
        loop {
            match file.try_lock_exclusive() {
                Ok(()) => break,
                Err(_) if Instant::now() >= deadline => {
                    return Err(anyhow!(
                        "timed out after {:?} waiting for launcher.lock",
                        timeout
                    ));
                }
                Err(_) => std::thread::sleep(Duration::from_millis(50)),
            }
        }

        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            let fd = file.as_raw_fd();
            // SAFETY: fd is owned by `file`; fcntl F_SETFD with arg 0 clears CLOEXEC.
            unsafe { libc::fcntl(fd, libc::F_SETFD, 0) };
        }

        Ok(Self { file })
    }

    #[cfg(unix)]
    pub fn raw_fd(&self) -> std::os::unix::io::RawFd {
        use std::os::unix::io::AsRawFd;
        self.file.as_raw_fd()
    }
}

impl Drop for LauncherLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

/// Whether the launcher lock is held RIGHT NOW — a launcher is inside the
/// publish sequence (copy, pre-write of `worker.pid`, spawn), or, on Unix,
/// the slot worker that inherited the lock across `exec` is alive (issue
/// #16, r14 review, finding 1).
///
/// A question, not an acquisition: a free lock is taken and released at
/// once. A missing file is "not held" (nothing can hold a lock on a name
/// that is not there, and the launcher creates it before it locks). Any
/// other error is returned: whether a launcher is publishing cannot be
/// told from an answer nobody got.
pub fn lock_is_held(path: &Path) -> Result<bool, String> {
    let file = match OpenOptions::new().read(true).write(true).open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => {
            return Err(format!(
                "the launcher lock {} cannot be opened ({error})",
                path.display()
            ))
        }
    };
    match file.try_lock_exclusive() {
        Ok(()) => {
            let _ = file.unlock();
            Ok(false)
        }
        Err(error) => {
            // fs2 reports the platform's "already locked" error; anything
            // else is not an answer to the question.
            let contended = fs2::lock_contended_error();
            if error.raw_os_error() == contended.raw_os_error() {
                Ok(true)
            } else {
                Err(format!(
                    "the launcher lock {} cannot be asked about ({error})",
                    path.display()
                ))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn acquire_and_drop_releases() {
        let d = tempdir().unwrap();
        let p = d.path().join("launcher.lock");
        let l1 = LauncherLock::try_acquire_with_timeout(&p, Duration::from_millis(100)).unwrap();
        drop(l1);
        let _l2 = LauncherLock::try_acquire_with_timeout(&p, Duration::from_millis(100)).unwrap();
    }

    #[test]
    fn second_acquire_times_out() {
        let d = tempdir().unwrap();
        let p = d.path().join("launcher.lock");
        let _held = LauncherLock::try_acquire_with_timeout(&p, Duration::from_millis(100)).unwrap();
        let err =
            LauncherLock::try_acquire_with_timeout(&p, Duration::from_millis(150)).unwrap_err();
        assert!(err.to_string().contains("timed out"), "{err}");
    }

    #[test]
    fn held_is_told_apart_from_free_and_missing() {
        let d = tempdir().unwrap();
        let p = d.path().join("launcher.lock");
        assert!(!lock_is_held(&p).unwrap(), "missing: nothing can hold it");
        let held = LauncherLock::try_acquire_with_timeout(&p, Duration::from_millis(100)).unwrap();
        assert!(lock_is_held(&p).unwrap(), "held by a live launcher");
        drop(held);
        assert!(!lock_is_held(&p).unwrap(), "released again");
    }

    #[cfg(unix)]
    #[test]
    fn unix_clears_cloexec() {
        let d = tempdir().unwrap();
        let p = d.path().join("launcher.lock");
        let l = LauncherLock::try_acquire_with_timeout(&p, Duration::from_millis(100)).unwrap();
        let fd = l.raw_fd();
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
        assert_eq!(
            flags & libc::FD_CLOEXEC,
            0,
            "FD_CLOEXEC must be cleared after acquire"
        );
    }
}
