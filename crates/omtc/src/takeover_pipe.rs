//! Status pipe between the takeover supervisor and the detached worker.
//!
//! Protocol: line-oriented ASCII, newline-terminated. Only two terminal
//! lines are ever emitted — `READY` or `FAIL <reason>` — plus an implicit
//! EOF when the worker drops its write end.

#![allow(dead_code)]

use std::io::{BufRead, BufReader, Write};

#[cfg(all(unix, test))]
use std::os::fd::AsRawFd;
#[cfg(unix)]
use std::os::fd::OwnedFd;
#[cfg(windows)]
use std::os::windows::io::OwnedHandle;

#[derive(Debug, PartialEq, Eq)]
pub enum StatusLine {
    Ready,
    Fail(String),
    /// #28: the worker parked itself (server repeatedly denied the agent
    /// as inactive; stop marker written). Success-shaped: the supervisor
    /// reports the park and exits 0 — no crash, no rollback.
    Inactive,
    /// Received but unrecognized — logged, not terminal.
    Unknown(String),
}

impl StatusLine {
    pub fn parse(line: &str) -> Self {
        if line.trim() == "INACTIVE" {
            return Self::Inactive;
        }
        let line = line.trim_end_matches(['\r', '\n']);
        if line == "READY" {
            StatusLine::Ready
        } else if let Some(rest) = line.strip_prefix("FAIL ") {
            StatusLine::Fail(rest.to_string())
        } else if line == "FAIL" {
            StatusLine::Fail(String::from("(no reason)"))
        } else {
            StatusLine::Unknown(line.to_string())
        }
    }
}

#[cfg(unix)]
pub struct PipeEnds {
    pub read: OwnedFd,
    pub write: OwnedFd,
}

#[cfg(unix)]
pub fn create_status_pipe() -> std::io::Result<PipeEnds> {
    use std::os::fd::FromRawFd;
    let fds = create_cloexec_pipe()?;
    Ok(PipeEnds {
        read: unsafe { OwnedFd::from_raw_fd(fds[0]) },
        write: unsafe { OwnedFd::from_raw_fd(fds[1]) },
    })
}

#[cfg(all(unix, any(target_os = "linux", target_os = "android")))]
fn create_cloexec_pipe() -> std::io::Result<[i32; 2]> {
    let mut fds = [0i32; 2];
    let rc = unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(fds)
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
fn create_cloexec_pipe() -> std::io::Result<[i32; 2]> {
    let mut fds = [0i32; 2];
    let rc = unsafe { libc::pipe(fds.as_mut_ptr()) };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    for &fd in &fds {
        if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
            let err = std::io::Error::last_os_error();
            unsafe {
                libc::close(fds[0]);
                libc::close(fds[1]);
            }
            return Err(err);
        }
    }
    Ok(fds)
}

#[cfg(windows)]
pub struct PipeEnds {
    pub read: OwnedHandle,
    pub write: OwnedHandle,
}

#[cfg(windows)]
pub fn create_status_pipe() -> std::io::Result<PipeEnds> {
    use std::os::windows::io::FromRawHandle;
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
    use windows_sys::Win32::System::Pipes::CreatePipe;
    let mut sa = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: std::ptr::null_mut(),
        bInheritHandle: 1,
    };
    let mut read: HANDLE = std::ptr::null_mut();
    let mut write: HANDLE = std::ptr::null_mut();
    let ok = unsafe { CreatePipe(&mut read, &mut write, &mut sa, 0) };
    if ok == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(PipeEnds {
        read: unsafe { OwnedHandle::from_raw_handle(read as _) },
        write: unsafe { OwnedHandle::from_raw_handle(write as _) },
    })
}

/// Read `StatusLine`s from the read end until EOF or a terminal line is
/// seen. Returns the first terminal line, or `None` if EOF hit first.
#[cfg(unix)]
pub fn read_until_terminal<F>(
    read_end: OwnedFd,
    mut on_unknown: F,
) -> std::io::Result<Option<StatusLine>>
where
    F: FnMut(&str),
{
    let file = std::fs::File::from(read_end);
    let mut r = BufReader::new(file);
    let mut line = String::new();
    loop {
        line.clear();
        let n = r.read_line(&mut line)?;
        if n == 0 {
            return Ok(None);
        }
        match StatusLine::parse(&line) {
            s @ (StatusLine::Ready | StatusLine::Fail(_) | StatusLine::Inactive) => {
                return Ok(Some(s));
            }
            StatusLine::Unknown(s) => on_unknown(&s),
        }
    }
}

#[cfg(windows)]
pub fn read_until_terminal<F>(
    read_end: OwnedHandle,
    mut on_unknown: F,
) -> std::io::Result<Option<StatusLine>>
where
    F: FnMut(&str),
{
    let file = std::fs::File::from(read_end);
    let mut r = BufReader::new(file);
    let mut line = String::new();
    loop {
        line.clear();
        let n = r.read_line(&mut line)?;
        if n == 0 {
            return Ok(None);
        }
        match StatusLine::parse(&line) {
            s @ (StatusLine::Ready | StatusLine::Fail(_) | StatusLine::Inactive) => {
                return Ok(Some(s));
            }
            StatusLine::Unknown(s) => on_unknown(&s),
        }
    }
}

/// Worker-side writer. Owns the write end and emits exactly one terminal
/// line, then drops (which closes the fd/handle).
pub struct StatusWriter {
    #[cfg(unix)]
    fd: std::fs::File,
    #[cfg(windows)]
    handle: std::fs::File,
}

impl StatusWriter {
    /// # Safety
    ///
    /// `fd` must be a fresh, owned pipe write end (or equivalent writable
    /// file descriptor), not aliased by any other `File` or `OwnedFd` for
    /// the remainder of this `StatusWriter`'s lifetime.
    #[cfg(unix)]
    pub unsafe fn from_raw_fd(fd: i32) -> Self {
        use std::os::fd::FromRawFd;
        let f = unsafe { std::fs::File::from_raw_fd(fd) };
        Self { fd: f }
    }

    /// # Safety
    ///
    /// `h` must be a fresh, owned pipe write handle (or equivalent writable
    /// handle), not aliased by any other `File` or `OwnedHandle` for the
    /// remainder of this `StatusWriter`'s lifetime.
    #[cfg(windows)]
    pub unsafe fn from_raw_handle(h: isize) -> Self {
        use std::os::windows::io::FromRawHandle;
        let f = unsafe { std::fs::File::from_raw_handle(h as _) };
        Self { handle: f }
    }

    pub fn ready(mut self) -> std::io::Result<()> {
        let f: &mut std::fs::File = {
            #[cfg(unix)]
            {
                &mut self.fd
            }
            #[cfg(windows)]
            {
                &mut self.handle
            }
        };
        writeln!(f, "READY")
    }

    /// #28: the transport parked itself because the server repeatedly
    /// denied it as inactive (stop marker written). Distinct from FAIL —
    /// the supervisor must not crash-report or roll back.
    pub fn inactive(mut self) -> std::io::Result<()> {
        let f: &mut std::fs::File = {
            #[cfg(unix)]
            {
                &mut self.fd
            }
            #[cfg(windows)]
            {
                &mut self.handle
            }
        };
        writeln!(f, "INACTIVE")
    }

    pub fn fail(mut self, reason: &str) -> std::io::Result<()> {
        let sanitized: String = reason
            .chars()
            .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
            .collect();
        let f: &mut std::fs::File = {
            #[cfg(unix)]
            {
                &mut self.fd
            }
            #[cfg(windows)]
            {
                &mut self.handle
            }
        };
        writeln!(f, "FAIL {sanitized}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ready() {
        assert_eq!(StatusLine::parse("READY\n"), StatusLine::Ready);
        assert_eq!(StatusLine::parse("READY\r\n"), StatusLine::Ready);
    }

    #[test]
    fn parses_fail_with_reason() {
        assert_eq!(
            StatusLine::parse("FAIL auth rejected\n"),
            StatusLine::Fail("auth rejected".to_string())
        );
    }

    #[test]
    fn parses_fail_without_reason() {
        assert_eq!(
            StatusLine::parse("FAIL\n"),
            StatusLine::Fail("(no reason)".to_string())
        );
    }

    #[test]
    fn unknown_lines_are_tagged() {
        let s = StatusLine::parse("hello world\n");
        match s {
            StatusLine::Unknown(s) => assert_eq!(s, "hello world"),
            _ => panic!("expected Unknown"),
        }
    }

    #[cfg(unix)]
    #[test]
    fn round_trip_ready_through_pipe() {
        let p = create_status_pipe().unwrap();
        let write_fd = p.write.as_raw_fd();
        let w = unsafe { StatusWriter::from_raw_fd(libc::dup(write_fd)) };
        drop(p.write);
        w.ready().unwrap();
        let line = read_until_terminal(p.read, |_| {}).unwrap();
        assert_eq!(line, Some(StatusLine::Ready));
    }

    #[cfg(unix)]
    #[test]
    fn round_trip_fail_through_pipe() {
        let p = create_status_pipe().unwrap();
        let write_fd = p.write.as_raw_fd();
        let w = unsafe { StatusWriter::from_raw_fd(libc::dup(write_fd)) };
        drop(p.write);
        w.fail("auth rejected").unwrap();
        let line = read_until_terminal(p.read, |_| {}).unwrap();
        assert_eq!(line, Some(StatusLine::Fail("auth rejected".to_string())));
    }

    #[cfg(unix)]
    #[test]
    fn sanitizes_newlines_in_fail_reason() {
        let p = create_status_pipe().unwrap();
        let w = unsafe { StatusWriter::from_raw_fd(libc::dup(p.write.as_raw_fd())) };
        drop(p.write);
        w.fail("line1\nline2\rline3").unwrap();
        let line = read_until_terminal(p.read, |_| {}).unwrap();
        assert_eq!(
            line,
            Some(StatusLine::Fail("line1 line2 line3".to_string()))
        );
    }

    #[cfg(unix)]
    #[test]
    fn status_pipe_ends_are_close_on_exec() {
        let p = create_status_pipe().unwrap();
        for fd in [p.read.as_raw_fd(), p.write.as_raw_fd()] {
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
            assert!(
                flags >= 0,
                "F_GETFD failed: {}",
                std::io::Error::last_os_error()
            );
            assert_ne!(flags & libc::FD_CLOEXEC, 0, "fd {fd} is missing FD_CLOEXEC");
        }
    }
}
