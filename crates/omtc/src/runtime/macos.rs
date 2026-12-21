use std::cell::Cell;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::{ffi::OsStrExt, net::UnixStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use omtc_lib::uds_client::process_audit_token;

use super::{
    EvidenceError, HolderProbe, PidRecordRead, PinnedExit, ProcessLiveness, ProcessSnapshot, Role,
    RoleReading, holder, installation_binary_paths, probe_unix_stream, process_liveness,
    read_pid_file, read_pid_record, record_directory_verdict, role_args_match,
    role_record_directory_from_env, single_process_pid,
};

type AuditToken = [u32; 8];
type Signal = unsafe extern "C" fn(*mut AuditToken, libc::c_int) -> libc::c_int;

struct Invocation {
    args: Vec<String>,
    environment: Vec<u8>,
}

// ps 会把路径和参数里的空格混为分隔符。内核按 argc 和 NUL 保存原始边界。
fn invocation(pid: u32) -> Option<Invocation> {
    let mut mib = [
        libc::CTL_KERN,
        libc::KERN_PROCARGS2,
        single_process_pid(pid)?,
    ];
    let mut size = usize::try_from(unsafe { libc::sysconf(libc::_SC_ARG_MAX) }).ok()?;
    let mut data = vec![0u8; size];
    let status = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            mib.len() as u32,
            data.as_mut_ptr().cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if status != 0 || size > data.len() {
        return None;
    }
    data.truncate(size);
    let argc = usize::try_from(i32::from_ne_bytes(data.get(..4)?.try_into().ok()?)).ok()?;
    let mut at = 4 + data.get(4..)?.iter().position(|&b| b == 0)?;
    at += data[at..].iter().position(|&b| b != 0)?;
    let mut args = Vec::new();
    for _ in 0..argc {
        let end = at + data.get(at..)?.iter().position(|&b| b == 0)?;
        args.push(std::str::from_utf8(&data[at..end]).ok()?.to_owned());
        at = end + 1;
    }
    if args.is_empty() {
        return None;
    }
    data.drain(..at);
    Some(Invocation {
        args,
        environment: data,
    })
}

pub(super) fn command_line_of(pid: u32) -> Option<Vec<String>> {
    Some(invocation(pid)?.args)
}

fn process_image(pid: u32) -> Option<PathBuf> {
    let mut path = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    let n = unsafe {
        libc::proc_pidpath(
            single_process_pid(pid)?,
            path.as_mut_ptr().cast(),
            path.len() as u32,
        )
    };
    let path = path.get(..usize::try_from(n).ok()?)?;
    let path = Path::new(std::ffi::OsStr::from_bytes(
        path.strip_suffix(&[0]).unwrap_or(path),
    ));
    path.is_absolute().then(|| path.to_owned())
}

fn evidence(pid: u32, role: Role) -> Result<(), EvidenceError> {
    use EvidenceError::{NotThisRole, Unknown};
    let image =
        process_image(pid).ok_or_else(|| Unknown(format!("无法读取进程 {pid} 的程序路径")))?;
    let ours = match role {
        Role::SlotWorker => {
            std::fs::canonicalize(omt_common::paths::omtc_run_path())
                .ok()
                .as_ref()
                == Some(&image)
        }
        Role::Holder | Role::Transport => {
            std::env::current_exe().as_ref().ok() == Some(&image)
                || installation_binary_paths().contains(&image)
        }
    };
    if !ours {
        return Err(NotThisRole(format!("进程 {pid} 的程序路径与本次安装不符")));
    }
    let Invocation { args, environment } =
        invocation(pid).ok_or_else(|| Unknown(format!("无法读取进程 {pid} 的启动参数和目录")))?;
    let exact = role_args_match(&args, role, true);
    if !exact && !(role == Role::SlotWorker && role_args_match(&args, Role::Transport, false)) {
        return Err(NotThisRole(format!(
            "进程 {pid} 的启动参数与 {} 不符",
            role.name()
        )));
    }
    // 启动器可在多个 HOME 间共用一个 OMT_DIR，两个目录都必须属于本次安装。
    for writer in [Role::Transport, Role::SlotWorker] {
        record_directory_verdict(
            pid,
            writer,
            role_record_directory_from_env(&environment, writer),
        )?;
    }
    if !exact {
        return Err(Unknown(format!(
            "进程 {pid} 的参数可以启动 transport，但无法确认可按 worker 停止"
        )));
    }
    Ok(())
}

fn verify_transport(token: AuditToken) -> Result<(), String> {
    let pid = token[5];
    if token[1] != unsafe { libc::geteuid() } || process_audit_token(pid) != Some(token) {
        return Err(format!("transport {pid} 的实例或所属用户已变化"));
    }
    evidence(pid, Role::Transport).map_err(EvidenceError::into_reason)?;
    if process_audit_token(pid) != Some(token) {
        return Err(format!("transport {pid} 的实例已变化"));
    }
    Ok(())
}

pub(super) fn slot_worker_role_reading(pid: u32) -> RoleReading {
    match evidence(pid, Role::SlotWorker) {
        Ok(()) => RoleReading::IsRole,
        Err(EvidenceError::Unknown(why)) => RoleReading::Unknown(why),
        Err(EvidenceError::NotThisRole(_)) => RoleReading::NotRole,
    }
}

pub(super) fn holder_is_this_installations(pid: u32) -> bool {
    evidence(pid, Role::Holder).is_ok()
}

fn check_endpoint(expected: AuditToken) -> Result<(), String> {
    let stream = UnixStream::connect(holder::holder_socket_path())
        .map_err(|e| format!("无法连接 pty-holder 套接字 ({e})"))?;
    let mut peer = [0u32; 8];
    let mut len = size_of_val(&peer) as libc::socklen_t;
    let status = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_LOCAL,
            libc::LOCAL_PEERTOKEN,
            peer.as_mut_ptr().cast(),
            &mut len,
        )
    };
    if status != 0 {
        return Err(format!(
            "无法确认 pty-holder 套接字的对端 ({})",
            io::Error::last_os_error()
        ));
    }
    if len as usize != size_of_val(&peer) || peer != expected {
        return Err("pty-holder 套接字的对端与记录的进程不符".into());
    }
    if probe_unix_stream(stream) != HolderProbe::Ready {
        return Err("pty-holder 未响应协议探测".into());
    }
    Ok(())
}

pub(super) fn endpoint_is_held_by(pid: u32) -> Result<(), String> {
    check_endpoint(process_audit_token(pid).ok_or_else(|| format!("无法确认进程 {pid} 的身份"))?)
}

pub(crate) struct RestartTarget {
    pub(super) snapshot: ProcessSnapshot,
    role: Role,
    token: AuditToken,
    replacement: Option<AuditToken>,
    send: Signal,
    watch: OwnedFd,
    exited: Cell<bool>,
}

impl RestartTarget {
    pub(crate) fn pinned(snapshot: &ProcessSnapshot, role: Role) -> Result<Self, String> {
        let pid = snapshot.pid;
        // 旧系统可能没有这个入口，延迟查找避免影响其他命令。
        let address =
            unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"proc_signal_with_audittoken".as_ptr()) };
        if address.is_null() {
            return Err(format!(
                "此版本的 macOS 无法按进程身份安全停止 {}，请手动停止后重试",
                role.name()
            ));
        }
        let send = unsafe { std::mem::transmute::<*mut libc::c_void, Signal>(address) };
        let token =
            process_audit_token(pid).ok_or_else(|| format!("无法读取进程 {pid} 的内核标识"))?;
        if Some(u64::from(token[7])) != snapshot.instance || token[1] != unsafe { libc::geteuid() }
        {
            return Err(format!("进程 {pid} 的实例或所属用户已变化，已取消停止"));
        }

        // 注册退出事件只能用 PID，所以必须在注册前后核对同一份内核标识。
        let watch = watch_exit(pid).map_err(|e| format!("无法监听进程 {pid} 的退出事件 ({e})"))?;
        evidence(pid, role).map_err(EvidenceError::into_reason)?;
        if matches!(role, Role::Holder) {
            check_endpoint(token)?;
        }
        if read_pid_file(&role.record_path()) != Some(pid)
            || process_audit_token(pid) != Some(token)
        {
            return Err(format!("进程 {pid} 或其记录已经变化，已取消停止"));
        }
        Ok(Self {
            snapshot: *snapshot,
            role,
            token,
            replacement: None,
            send,
            watch,
            exited: Cell::new(false),
        })
    }

    pub(crate) fn pid(&self) -> u32 {
        self.snapshot.pid
    }

    pub(crate) fn publish_takeover_record(&mut self) -> Result<(), String> {
        let pid = std::process::id();
        let replacement =
            process_audit_token(pid).ok_or_else(|| format!("无法读取新 transport {pid} 的身份"))?;
        self.publish_takeover_record_for(replacement)
    }

    fn publish_takeover_record_for(&mut self, replacement: AuditToken) -> Result<(), String> {
        if self.role != Role::Transport || replacement[5] == self.pid() {
            return Err("只有新的 transport 可以接手进程记录".into());
        }
        verify_transport(replacement)?;

        let record = self.role.record_path();
        match read_pid_record(&record) {
            PidRecordRead::Pid(old_pid) if old_pid == self.pid() => match self.exit_state() {
                PinnedExit::Running => verify_transport(self.token)?,
                PinnedExit::Exited
                    if process_liveness(old_pid) == ProcessLiveness::Dead
                        || process_audit_token(old_pid) == Some(self.token) => {}
                PinnedExit::Exited => return Err("原 transport 的进程号已无法确认".into()),
                PinnedExit::Unknown(why) => return Err(why),
            },
            PidRecordRead::Missing if self.exit_state() == PinnedExit::Exited => {}
            _ => return Err("原 transport 的进程记录已变化，已取消接管".into()),
        }
        std::fs::write(record, replacement[5].to_string())
            .map_err(|e| format!("无法写入新 transport 的进程记录 ({e})"))?;
        self.replacement = Some(replacement);
        Ok(())
    }

    pub(crate) fn restore_takeover_record(&self) -> bool {
        self.replacement.is_some()
            && self.exit_state() == PinnedExit::Running
            && verify_transport(self.token).is_ok()
            && self.check_takeover_record().is_ok()
            && std::fs::write(self.role.record_path(), self.pid().to_string()).is_ok()
    }

    fn check_takeover_record(&self) -> Result<(), String> {
        if let Some(replacement) = self.replacement {
            verify_transport(replacement)?;
            if read_pid_file(&self.role.record_path()) != Some(replacement[5]) {
                return Err("新 transport 的进程记录已变化，已取消接管".into());
            }
        }
        Ok(())
    }

    pub(crate) fn recheck_for_takeover(&self) -> Result<(), String> {
        self.check_takeover_record()?;
        match self.exit_state() {
            PinnedExit::Running => match verify_transport(self.token) {
                Err(_) if self.exit_state() == PinnedExit::Exited => Ok(()),
                result => result,
            },
            PinnedExit::Exited => Ok(()),
            PinnedExit::Unknown(why) => Err(why),
        }
    }

    pub(crate) fn exit_state(&self) -> PinnedExit {
        match self.wait(Duration::ZERO) {
            Ok(true) => PinnedExit::Exited,
            Ok(false) => PinnedExit::Running,
            Err(e) => PinnedExit::Unknown(e.to_string()),
        }
    }

    pub(super) fn signal(&self, sig: libc::c_int) -> io::Result<()> {
        if let Some(replacement) = self.replacement {
            verify_transport(replacement).map_err(io::Error::other)?;
            if let Err(error) = verify_transport(self.token) {
                if self.wait(Duration::ZERO)? {
                    return Err(io::Error::from_raw_os_error(libc::ESRCH));
                }
                return Err(io::Error::other(error));
            }
        }
        let registered_pid = self.replacement.map_or(self.pid(), |token| token[5]);
        if read_pid_file(&self.role.record_path()) != Some(registered_pid) {
            return Err(io::Error::other("进程记录已变化，已取消发送信号"));
        }
        let mut token = self.token;
        // 由内核在发信号时匹配 pidversion，避免查完身份后进程号被复用。
        let status = unsafe { (self.send)(&mut token, sig) };
        match status {
            0 => Ok(()),
            libc::ESRCH if !self.wait(Duration::ZERO)? => {
                Err(io::Error::other("无法确认原进程已退出"))
            }
            error => Err(io::Error::from_raw_os_error(error)),
        }
    }

    pub(super) fn wait(&self, limit: Duration) -> io::Result<bool> {
        if self.exited.get() {
            return Ok(true);
        }
        let deadline = Instant::now() + limit;
        let mut event = std::mem::MaybeUninit::<libc::kevent>::uninit();
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let timeout = libc::timespec {
                tv_sec: left.as_secs() as libc::time_t,
                tv_nsec: left.subsec_nanos() as libc::c_long,
            };
            let ready = unsafe {
                libc::kevent(
                    self.watch.as_raw_fd(),
                    std::ptr::null(),
                    0,
                    event.as_mut_ptr(),
                    1,
                    &timeout,
                )
            };
            if ready == 0 {
                return Ok(false);
            }
            if ready < 0 {
                let e = io::Error::last_os_error();
                if e.kind() == io::ErrorKind::Interrupted && Instant::now() < deadline {
                    continue;
                }
                return Err(e);
            }
            let event = unsafe { event.assume_init() };
            if event.flags & libc::EV_ERROR != 0
                || event.fflags & libc::NOTE_EXIT == 0
                || event.filter != libc::EVFILT_PROC
                || event.ident != self.pid() as usize
            {
                return Err(io::Error::other("收到的事件无法确认原进程已退出"));
            }
            self.exited.set(true);
            return Ok(true);
        }
    }
}

fn watch_exit(pid: u32) -> io::Result<OwnedFd> {
    let fd = unsafe { libc::kqueue() };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let watch = unsafe { OwnedFd::from_raw_fd(fd) };
    let event = libc::kevent {
        ident: pid as usize,
        filter: libc::EVFILT_PROC,
        flags: libc::EV_ADD | libc::EV_ONESHOT,
        fflags: libc::NOTE_EXIT,
        data: 0,
        udata: std::ptr::null_mut(),
    };
    if unsafe { libc::kevent(fd, &event, 1, std::ptr::null_mut(), 0, std::ptr::null()) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(watch)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::process::{Child, Command, Stdio};
    use std::thread;

    use super::*;
    use crate::runtime::{EndResult, SnapshotLook, daemon_termination_look, pid_file_path};

    struct Process(Child);

    impl Process {
        fn start(program: &Path, args: &[&str]) -> Self {
            Self(
                Command::new(program)
                    .args(args)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .spawn()
                    .unwrap(),
            )
        }

        fn wait_for(&mut self, ready: impl Fn() -> bool) {
            let deadline = Instant::now() + Duration::from_secs(12);
            while !ready() {
                assert!(self.0.try_wait().unwrap().is_none(), "进程提前退出");
                assert!(Instant::now() < deadline, "等待真实进程就绪超时");
                thread::sleep(Duration::from_millis(20));
            }
        }
    }

    impl Drop for Process {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[test]
    #[ignore = "需要 OMTC_MACOS_TEST_BIN 指向本次构建的 omtc"]
    fn checked_takeover_record() {
        const CHILD: &str = "OMTC_MACOS_TAKEOVER_TEST_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let home = tempfile::Builder::new().prefix("omt ").tempdir().unwrap();
            let state = home.path().join(".omt");
            fs::create_dir(&state).unwrap();
            fs::copy(
                std::env::var_os("OMTC_MACOS_TEST_BIN").expect("请提供本次构建的 omtc 路径"),
                state.join("omtc"),
            )
            .unwrap();
            let output = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "runtime::macos::tests::checked_takeover_record",
                    "--ignored",
                    "--nocapture",
                ])
                .env_clear()
                .env(CHILD, "1")
                .env("HOME", home.path())
                .env("OMT_DIR", &state)
                .env("TMPDIR", home.path())
                .env("PATH", &state)
                .env("OMT_DISABLE_DEFAULT_DERP", "1")
                .current_dir(home.path())
                .output()
                .unwrap();
            assert!(
                output.status.success()
                    && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }

        let program = omt_common::paths::omtc_path();
        let record = pid_file_path();
        let socket = holder::holder_socket_path();
        let mut holder = Process::start(&program, &["pty-holder"]);
        holder.wait_for(|| socket.exists());
        let address = || {
            std::net::TcpListener::bind("127.0.0.1:0")
                .unwrap()
                .local_addr()
                .unwrap()
                .to_string()
        };
        let previous_address = address();
        let mut previous = Process::start(
            &program,
            &["start", "--direct", "--listen", &previous_address],
        );
        let previous_pid = previous.0.id();
        previous.wait_for(|| {
            read_pid_file(&record) == Some(previous_pid)
                && record.with_file_name("terminal.version").exists()
        });

        let SnapshotLook::Running(snapshot) = daemon_termination_look() else {
            panic!("无法读到已启动的 transport");
        };
        let mut takeover = RestartTarget::pinned(&snapshot, Role::Transport).unwrap();
        let ordinary = RestartTarget::pinned(&snapshot, Role::Transport).unwrap();
        fs::remove_file(&record).unwrap();
        fs::remove_file(record.with_file_name("terminal.version")).unwrap();
        let replacement_address = address();
        let mut replacement = Process::start(
            &program,
            &["start", "--direct", "--listen", &replacement_address],
        );
        let replacement_pid = replacement.0.id();
        replacement.wait_for(|| {
            read_pid_file(&record) == Some(replacement_pid)
                && record.with_file_name("terminal.version").exists()
        });
        let replacement_token = process_audit_token(replacement_pid).unwrap();

        assert!(
            takeover
                .publish_takeover_record_for(replacement_token)
                .is_err()
        );
        assert_eq!(read_pid_file(&record), Some(replacement_pid));
        fs::write(&record, previous_pid.to_string()).unwrap();
        takeover
            .publish_takeover_record_for(replacement_token)
            .unwrap();
        assert_eq!(read_pid_file(&record), Some(replacement_pid));
        assert_eq!(ordinary.end("transport"), EndResult::StillThere);

        let holder_pid = holder.0.id();
        let holder_token = process_audit_token(holder_pid).unwrap();
        fs::write(&record, holder_pid.to_string()).unwrap();
        assert!(takeover.recheck_for_takeover().is_err());
        assert_eq!(takeover.end("transport"), EndResult::StillThere);
        assert_eq!(takeover.exit_state(), PinnedExit::Running);
        assert_eq!(read_pid_file(&record), Some(holder_pid));
        assert_eq!(process_audit_token(holder_pid), Some(holder_token));
        assert!(!takeover.restore_takeover_record());

        fs::write(&record, replacement_pid.to_string()).unwrap();
        assert!(takeover.restore_takeover_record());
        assert_eq!(read_pid_file(&record), Some(previous_pid));
        takeover
            .publish_takeover_record_for(replacement_token)
            .unwrap();
        takeover.recheck_for_takeover().unwrap();
        assert_eq!(takeover.end("transport"), EndResult::Ended);
        assert!(previous.0.wait().unwrap().success());
        assert_eq!(read_pid_file(&record), Some(replacement_pid));
        assert_eq!(
            process_audit_token(replacement_pid),
            Some(replacement_token)
        );
    }
}
