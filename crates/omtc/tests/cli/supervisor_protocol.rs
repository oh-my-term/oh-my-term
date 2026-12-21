//! Integration tests for the takeover supervisor's status-pipe plumbing.
//!
//! NOTE: end-to-end coverage — running the actual `omtc takeover`
//! binary and verifying the supervisor/worker split — lives in
//! `tests/test_takeover.sh` (TC6) on the E2E environment. We deliberately
//! do NOT invoke the omtc binary from these cargo tests because doing so
//! on a developer machine would touch `~/.omt/` and potentially interfere
//! with a real running transport.


use std::process::Command;

/// Exercises the fd-3 inheritance path using a scripted `/bin/sh` worker
/// that emits `READY` on fd 3. This mirrors what `new_detached_cmd_with_extra_fd`
/// wires up in production, but uses a shell as the child.
#[test]
fn scripted_worker_ready_reaches_parent() {
    use std::io::{BufRead, BufReader};
    use std::os::unix::process::CommandExt;

    let mut fds = [0i32; 2];
    let rc = unsafe { libc::pipe(fds.as_mut_ptr()) };
    assert_eq!(rc, 0);
    let (read_fd, write_fd) = (fds[0], fds[1]);
    assert!(unsafe { libc::fcntl(read_fd, libc::F_SETFD, libc::FD_CLOEXEC) } >= 0);
    assert!(unsafe { libc::fcntl(write_fd, libc::F_SETFD, libc::FD_CLOEXEC) } >= 0);

    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", "printf 'READY\\n' >&3"]);
    unsafe {
        cmd.pre_exec(move || {
            if libc::dup2(write_fd, 3) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::fcntl(3, libc::F_SETFD, 0) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());

    let mut child = cmd.spawn().unwrap();
    unsafe { libc::close(write_fd) };
    let _ = child.wait();

    use std::os::fd::FromRawFd;
    let f = unsafe { std::fs::File::from_raw_fd(read_fd) };
    let mut r = BufReader::new(f);
    let mut line = String::new();
    r.read_line(&mut line).unwrap();
    assert_eq!(line.trim_end(), "READY");
}
