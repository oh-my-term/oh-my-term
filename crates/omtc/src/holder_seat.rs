//! The holder's seat (issue #16, codex round 9, findings 2 and 5).
//!
//! ONE OS lock stands for "a pty-holder of this installation is running":
//! an exclusive lock on `~/.omt/pty-holder.lock` — `flock` on Unix,
//! `LockFileEx` on Windows, on the same file. A holder of this build takes
//! it first thing at startup, before it writes a record or touches the
//! socket, and holds it until the process ends; the kernel releases it
//! then, however the holder ends (TERM, KILL, a crash). Whoever starts a
//! holder takes it first too — as a LEASE, given up as soon as the child is
//! spawned (the child takes the seat itself). Not getting it means a holder
//! is running, or another start is in progress: nothing is started.
//!
//! What the lock does NOT say: a holder of a build before this one never
//! takes it. "Nobody holds the seat" is therefore no proof that no holder
//! is running — the endpoint probe and the process listing stay. The seat
//! is only ever a reason NOT to act, or a confirmation for the process that
//! holds it itself (the holder's own exit cleanup, `cmd_pty_holder`).
//!
//! A lock that cannot be asked about (the directory is missing, the
//! filesystem has no locks) is reported as that ([`SeatError::Unavailable`])
//! and never read as "free" or "held". Since issue #16, codex round 10, a
//! start that cannot establish ownership treats it as a reason NOT to
//! publish: the endpoint and the records cannot replace the mutex the
//! moment before records exist (two starters both saw "no record" for
//! their whole decision window), so nothing is started and the holder
//! likewise writes nothing when it cannot take the seat.

use std::path::PathBuf;
use std::time::Duration;

use fs2::FileExt;
use omtc_lib::holder;

/// An exclusive hold on the seat. Dropped, the seat is free again; the file
/// stays (an empty file, nothing reads it).
#[derive(Debug)]
pub(crate) struct SeatLock {
    file: std::fs::File,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SeatError {
    /// Another process holds the seat: a pty-holder of this build that runs,
    /// or a start that is about to spawn one.
    Held,
    /// The seat could not be taken or asked about; the string says why.
    /// Whether a holder holds it cannot be told from this.
    Unavailable(String),
}

impl SeatLock {
    /// The seat's file: next to the holder's pid record, wherever that is
    /// (`$HOME/.omt` — `OMT_DIR` does not move it, see `holder_pid_path`).
    pub(crate) fn path() -> PathBuf {
        holder::holder_pid_path().with_file_name("pty-holder.lock")
    }

    /// Prepare the holder directory for commands that intend to start it.
    pub(crate) fn prepare() -> Result<(), String> {
        let path = Self::path();
        let dir = path.parent().expect("holder lock has a parent");
        std::fs::create_dir_all(dir)
            .map_err(|error| format!("prepare holder directory {}: {error}", dir.display()))
    }

    /// Take the seat if nobody holds it, without waiting.
    pub(crate) fn try_take() -> Result<SeatLock, SeatError> {
        let path = Self::path();
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(|error| SeatError::Unavailable(format!("{}: {error}", path.display())))?;
        SeatLock::judged(file.try_lock_exclusive()).map(|()| SeatLock { file })
    }

    /// [`SeatLock::try_take`], tried again while another process holds the
    /// seat, for at most `wait` — a starter gives its lease up the moment
    /// the child is spawned, so the child meets "held" only briefly.
    pub(crate) fn take_waiting(wait: Duration) -> Result<SeatLock, SeatError> {
        let deadline = std::time::Instant::now() + wait;
        loop {
            match Self::try_take() {
                Err(SeatError::Held) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                other => return other,
            }
        }
    }

    /// Pure half of [`SeatLock::try_take`]: what a lock attempt's result
    /// says about the seat.
    ///
    /// A CONTENDED lock is one answer on every platform, and
    /// `fs2::lock_contended_error` is the one place it is written down
    /// (issue #16, codex round 10, finding 1): `flock` reports
    /// `EWOULDBLOCK` on Unix, `LockFileEx` reports `ERROR_LOCK_VIOLATION`
    /// (33) on Windows, and the standard library maps that number to
    /// `Uncategorized` — so `ErrorKind::WouldBlock` alone read a HELD seat
    /// as one that cannot be asked about, and both starters went on.
    fn judged(result: std::io::Result<()>) -> Result<(), SeatError> {
        match result {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => Err(SeatError::Held),
            Err(error) if is_contended(&error) => Err(SeatError::Held),
            Err(error) => Err(SeatError::Unavailable(error.to_string())),
        }
    }
}

impl Drop for SeatLock {
    fn drop(&mut self) {
        // Closing the file releases the lock too; said here so the hand-over
        // is plain to read.
        let _ = self.file.unlock();
    }
}

/// Whether `error` is the platform's answer to a CONTENDED try-lock —
/// `EWOULDBLOCK` on Unix, `ERROR_LOCK_VIOLATION` on Windows (see
/// [`SeatLock::judged`]).
fn is_contended(error: &std::io::Error) -> bool {
    let Some(contended) = fs2::lock_contended_error().raw_os_error() else {
        return false;
    };
    error.raw_os_error() == Some(contended)
}

#[cfg(test)]
mod tests {
    use super::SeatError::{Held, Unavailable};
    use super::*;

    /// issue #16, codex round 9: the seat is held by exactly one process at
    /// a time — and a hold that is given up is free again. Two opens of the
    /// file in one process are two lock owners as far as the kernel is
    /// concerned (what two processes look like to each other).
    #[test]
    fn the_seat_admits_one_holder_and_is_free_again_once_released() {
        let _guard = crate::runtime::TEST_ENV_LOCK.lock().unwrap();
        let temp = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(temp.path().join(".omt")).unwrap();
        temp_env::with_vars(
            [
                ("HOME", Some(temp.path().to_str().unwrap())),
                ("OMT_DIR", None),
            ],
            || {
                assert_eq!(
                    SeatLock::path(),
                    temp.path().join(".omt").join("pty-holder.lock"),
                    "next to the holder's records"
                );
                let first = SeatLock::try_take().expect("nobody holds it");
                assert_eq!(SeatLock::try_take().unwrap_err(), Held, "held: a second taker is refused");
                let started = std::time::Instant::now();
                assert_eq!(
                    SeatLock::take_waiting(std::time::Duration::from_millis(300)).unwrap_err(),
                    Held,
                    "and waiting for a held seat ends with Held, not with the seat"
                );
                assert!(started.elapsed() >= std::time::Duration::from_millis(250));
                drop(first);
                let again = SeatLock::try_take().expect("released: free again");
                drop(again);
                let _ = std::fs::remove_file(SeatLock::path());
            },
        );
    }

    /// issue #16, codex round 9: a lock that cannot be asked about is
    /// neither "free" nor "held" — it is `Unavailable`, and the caller
    /// decides what that is worth. A missing directory is the ordinary case
    /// (a fresh installation before its first `omtc init`).
    #[cfg(target_os = "linux")]
    #[test]
    fn a_seat_that_cannot_be_asked_about_says_so() {
        let _guard = crate::runtime::TEST_ENV_LOCK.lock().unwrap();
        let temp = tempfile::TempDir::new().unwrap();
        temp_env::with_vars(
            [
                ("HOME", Some(temp.path().to_str().unwrap())),
                ("OMT_DIR", None),
            ],
            || {
                let error = SeatLock::try_take().unwrap_err();
                assert!(
                    matches!(&error, Unavailable(why) if why.contains("pty-holder.lock")),
                    "no directory, no seat: {error:?}"
                );
                assert_eq!(SeatLock::path(), temp.path().join(".omt").join("pty-holder.lock"));
                SeatLock::prepare().unwrap();
                assert!(SeatLock::try_take().is_ok(), "the directory there, the seat can be taken");
            },
        );
    }

    #[test]
    fn what_a_lock_attempt_says_about_the_seat() {
        use std::io::ErrorKind;
        assert_eq!(SeatLock::judged(Ok(())), Ok(()));
        assert_eq!(
            SeatLock::judged(Err(std::io::Error::from(ErrorKind::WouldBlock))),
            Err(Held)
        );
        let told = SeatLock::judged(Err(std::io::Error::other("no locks here")));
        assert!(matches!(told, Err(Unavailable(why)) if why.contains("no locks here")));
    }

    /// issue #16, codex round 10 (finding 1): the platform's OWN answer to
    /// a contended try-lock is "held", whatever `ErrorKind` the standard
    /// library maps it to. On Windows that is `ERROR_LOCK_VIOLATION` (33),
    /// which is `Uncategorized` — reading it as "the seat cannot be asked
    /// about" let two starters both publish.
    #[test]
    fn the_platform_s_contended_lock_reads_as_held() {
        assert!(is_contended(&fs2::lock_contended_error()));
        assert_eq!(
            SeatLock::judged(Err(fs2::lock_contended_error())),
            Err(Held),
            "a contended lock is a HELD seat on every platform"
        );
        assert!(!is_contended(&std::io::Error::other("no locks here")));
    }
}
