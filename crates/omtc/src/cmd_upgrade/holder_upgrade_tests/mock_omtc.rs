fn tuple(v: &str) -> Option<(u64, u64, u64)> {
    let mut parts = v.trim().split('.').map(|p| p.parse::<u64>());
    let a = parts.next()?.ok()?;
    let b = parts.next()?.ok()?;
    let c = parts.next()?.ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((a, b, c))
}

/// `$HOME/.omt` — where this stand-in keeps the holder's records and its
/// endpoint, like the real holder does.
#[cfg(unix)]
fn omt_dir() -> std::path::PathBuf {
    std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".omt")
}

/// A holder-shaped process that neither records nor binds: it only lives
/// (`MOCK_HOLDER_SILENT`), for a test that needs a holder of this
/// installation's image somewhere else than behind the endpoint.
#[cfg(unix)]
fn sleep_a_minute() {
    std::thread::sleep(std::time::Duration::from_secs(60));
}

/// `MOCK_EXIT_AFTER_MS`: how long a holder or a transport of this stand-in
/// lives before it ends on its own (issue #16, codex round 9: the roles
/// used to be played by shell scripts, whose image is not this
/// installation's — a restart of this round checks that it is).
#[cfg(unix)]
fn exit_after_millis() -> Option<u64> {
    std::env::var("MOCK_EXIT_AFTER_MS")
        .ok()
        .and_then(|value| value.trim().parse().ok())
}

/// The holder's seat, as the real holder of this build takes it: an
/// exclusive `flock` on `pty-holder.lock` next to the records, held for
/// the life of the process. `None` when it is held or cannot be taken.
#[cfg(unix)]
fn seat(dir: &std::path::Path) -> Option<std::fs::File> {
    use std::os::unix::io::FromRawFd;
    extern "C" {
        fn open(path: *const std::os::raw::c_char, oflag: i32, ...) -> i32;
        fn flock(fd: i32, operation: i32) -> i32;
        fn close(fd: i32) -> i32;
    }
    let path = match std::ffi::CString::new(
        dir.join("pty-holder.lock").to_string_lossy().into_owned(),
    ) {
        Ok(path) => path,
        Err(_) => return None,
    };
    // O_RDWR | O_CREAT | O_CLOEXEC: the lock belongs to this process alone.
    let fd = unsafe { open(path.as_ptr(), 0x2 | 0x40 | 0x80000, 0o600) };
    if fd < 0 {
        return None;
    }
    // LOCK_EX | LOCK_NB, tried again while another process holds the seat
    // for a moment (a start's lease, given up as soon as its child exists)
    // — as the real holder waits (`SeatLock::take_waiting`). Held for good,
    // or no lock to be had: `None`.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        if unsafe { flock(fd, 0x2 | 0x4) } == 0 {
            return Some(unsafe { std::fs::File::from_raw_fd(fd) });
        }
        let code = std::io::Error::last_os_error().raw_os_error();
        let contended = matches!(code, Some(11) | Some(13)); // EAGAIN | EACCES
        if !contended || std::time::Instant::now() >= deadline {
            unsafe { close(fd) };
            return None;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// The stand-in pty-holder (`omtc pty-holder`): what the restart can see
/// of the real one (issue #16, codex round 8) — a holder that is running
/// already makes it exit; it writes its records before it binds; it
/// answers every probe with one `list_result`. `MOCK_HOLDER_FAIL`: exits
/// at once, a replacement that does not come up. `MOCK_HOLDER_RECORD`:
/// what it writes as its pid record instead of its own pid.
/// `MOCK_HOLDER_YIELD`: waits for another holder's endpoint to answer and
/// then exits, like a holder that found one running — a stand-in for the
/// replacement arriving after another omtc's holder.
#[cfg(unix)]
fn pty_holder() {
    use std::io::Write as _;
    write_record_on_term();
    if std::env::var_os("MOCK_HOLDER_SILENT").is_some() {
        sleep_a_minute();
    }
    let dir = omt_dir();
    let sock = dir.join("pty.sock");
    let record = dir.join("pty-holder.pid");
    if std::env::var_os("MOCK_HOLDER_YIELD").is_some() {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            if std::os::unix::net::UnixStream::connect(&sock).is_ok() {
                std::process::exit(1);
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
    let running = match std::fs::read_to_string(&record) {
        Ok(text) => match text.trim().parse::<u32>() {
            Ok(pid) => !ended(pid),
            Err(_) => false,
        },
        Err(_) => false,
    };
    if running {
        eprintln!("error: pty holder already running");
        std::process::exit(1);
    }
    if std::env::var_os("MOCK_HOLDER_FAIL").is_some() {
        std::process::exit(7);
    }
    // The seat first, as the real holder does; held to the end of this process.
    let _seat = if std::env::var_os("MOCK_HOLDER_NO_SEAT").is_some() {
        None
    } else {
        match seat(&dir) {
            Some(seat) => Some(seat),
            None => {
                eprintln!("mock holder: the seat is held; exiting");
                std::process::exit(1);
            }
        }
    };
    if std::env::var_os("MOCK_HOLDER_NO_RECORD").is_none() {
        let named = match std::env::var("MOCK_HOLDER_RECORD") {
            Ok(text) => text,
            Err(_) => std::process::id().to_string(),
        };
        let _ = std::fs::write(&record, format!("{named}\n"));
    }
    delete_record_on_term();
    let _ = std::fs::write(dir.join("pty-holder.version"), "9.9.9");
    if std::env::var_os("MOCK_HOLDER_NO_LISTEN").is_some() {
        sleep_a_minute();
    }
    let _ = std::fs::remove_file(&sock);
    let listener = match std::os::unix::net::UnixListener::bind(&sock) {
        Ok(listener) => listener,
        Err(error) => {
            eprintln!("mock holder: cannot bind: {error}");
            std::process::exit(1);
        }
    };
    if let Some(millis) = exit_after_millis() {
        std::thread::sleep(std::time::Duration::from_millis(millis));
        return;
    }
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        let mut reader = std::io::BufReader::new(stream.try_clone().expect("clone"));
        let mut writer = stream;
        let mut line = String::new();
        let _ = std::io::BufRead::read_line(&mut reader, &mut line);
        let _ = writer.write_all(b"{\"type\":\"list_result\",\"sessions\":[]}\n");
    }
}

#[cfg(unix)]
static MOCK_TERM_SEEN: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[cfg(unix)]
extern "C" fn mock_term_handler(_signal: i32) {
    MOCK_TERM_SEEN.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// `MOCK_WRITE_ON_TERM=<path>:<pid>`: when this stand-in is asked to end,
/// write `<pid>` to the record at `<path>` before it goes — a successor
/// that is already registered when the old record is settled (issue #16,
/// r13 review, `holder 接任与退出码`).
#[cfg(unix)]
fn write_record_on_term() {
    let Ok(spec) = std::env::var("MOCK_WRITE_ON_TERM") else {
        return;
    };
    let Some((path, pid)) = spec.rsplit_once(':') else {
        return;
    };
    let path = path.to_string();
    let pid = pid.to_string();
    extern "C" {
        fn signal(signum: i32, handler: usize) -> usize;
    }
    // SAFETY: a handler that only stores into an atomic; SIGTERM is 15.
    unsafe {
        signal(15, mock_term_handler as usize);
    }
    std::thread::spawn(move || {
        while !MOCK_TERM_SEEN.load(std::sync::atomic::Ordering::SeqCst) {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let _ = std::fs::write(&path, format!("{pid}\n"));
        std::process::exit(0);
    });
}

/// `MOCK_DELETE_ON_TERM=<path>` / `MOCK_DIR_ON_TERM=<path>`: when this
/// stand-in is asked to end, remove the record at `path` — or replace it
/// with a directory, a record that cannot be read — before it goes (issue
/// #16, codex round 12, findings 1 and 6).
#[cfg(unix)]
fn delete_record_on_term() {
    let (path, becomes_a_directory) = match (
        std::env::var("MOCK_DELETE_ON_TERM"),
        std::env::var("MOCK_DIR_ON_TERM"),
    ) {
        (Ok(path), _) => (path, false),
        (_, Ok(path)) => (path, true),
        _ => return,
    };
    extern "C" {
        fn signal(signum: i32, handler: usize) -> usize;
    }
    // SAFETY: a handler that only stores into an atomic; SIGTERM is 15.
    unsafe {
        signal(15, mock_term_handler as usize);
    }
    std::thread::spawn(move || {
        while !MOCK_TERM_SEEN.load(std::sync::atomic::Ordering::SeqCst) {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let _ = std::fs::remove_file(&path);
        if becomes_a_directory {
            let _ = std::fs::create_dir(&path);
        }
        std::process::exit(0);
    });
}

#[cfg(unix)]
/// The stand-in transport (`omtc start`): records itself, stamps the
/// runtime version (`MOCK_STAMP` — what the upgrader compares its own
/// CLIENT with), and brings a holder up unless one answers: what the
/// restart's readiness wait reads.
fn start_transport() {
    // `MOCK_WORKER_ONLY`: a worker the launcher started, before it became a
    // transport — alive, at the slot, with the slot's command line, and
    // nothing written (issue #16, codex round 9, finding 4).
    if std::env::var_os("MOCK_WORKER_ONLY").is_some() {
        sleep_a_minute();
    }
    delete_record_on_term();
    let dir = omt_dir();
    let _ = std::fs::write(dir.join("terminal.pid"), format!("{}\n", std::process::id()));
    let _ = std::fs::write(
        dir.join("terminal.version"),
        std::env::var("MOCK_STAMP").unwrap_or_default(),
    );
    if let Some(millis) = exit_after_millis() {
        std::thread::sleep(std::time::Duration::from_millis(millis));
        return;
    }
    if std::os::unix::net::UnixStream::connect(dir.join("pty.sock")).is_err() {
        let _ = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["pty-holder"])
            .spawn();
    }
    sleep_a_minute();
}

/// A descendant of this process that inherits its stdout and keeps it
/// open (`MOCK_HOLD_PIPE=<file>` gets its pid) — the child this process
/// is to the upgrader exits while THAT holds the output open.
fn hold_output_with_a_descendant() {
    if let Ok(file) = std::env::var("MOCK_HOLD_PIPE") {
        if let Ok(child) = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["internal", "hold-pipe", "30"])
            .stdout(std::process::Stdio::inherit())
            .stderr(std::process::Stdio::null())
            .spawn()
        {
            let _ = std::fs::write(file, child.id().to_string());
        }
    }
}

/// A stand-in takeover supervisor, doing what its environment says (see
/// the knobs at the top of this file).
fn takeover_supervisor() {
    use std::io::Write as _;
    if let Ok(file) = std::env::var("MOCK_TAKEOVER_ARGV") {
        let _ = std::fs::write(
            file,
            std::env::args()
                .skip(1)
                .collect::<Vec<_>>()
                .join("\n"),
        );
    }
    hold_output_with_a_descendant();
    if let Ok(file) = std::env::var("MOCK_TAKEOVER_PIDFILE") {
        let _ = std::fs::write(file, std::process::id().to_string());
    }
    if let Some(secs) = std::env::var("MOCK_TAKEOVER_SLEEP")
        .ok()
        .and_then(|secs| secs.parse::<u64>().ok())
    {
        std::thread::sleep(std::time::Duration::from_secs(secs));
    }
    for line in std::env::var("MOCK_TAKEOVER_OUT").unwrap_or_default().split('\n') {
        if !line.is_empty() {
            println!("{line}");
        }
    }
    let _ = std::io::stdout().flush();
    for line in std::env::var("MOCK_TAKEOVER_ERR").unwrap_or_default().split('\n') {
        if !line.is_empty() {
            eprintln!("{line}");
        }
    }
    let code = std::env::var("MOCK_TAKEOVER_EXIT")
        .ok()
        .and_then(|code| code.parse::<i32>().ok())
        .unwrap_or(0);
    std::process::exit(code);
}

#[cfg(unix)]
/// Whether the process `pid` has ended: gone, or exited and only waiting to
/// be reaped (`/proc/<pid>/stat` says `Z`) — a stand-in that is another
/// process's child stays visible as a zombie until that parent looks.
fn ended(pid: u32) -> bool {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Err(_) => true,
        Ok(stat) => match stat.rsplit_once(')') {
            Some((_, after)) => after.trim_start().starts_with('Z'),
            None => true,
        },
    }
}

/// Another omtc's holder, coming up while the restart is busy
/// (`omtc internal successor <old-pid>`): waits until the holder it
/// succeeds is gone, then is a holder.
#[cfg(unix)]
fn successor(old_pid: u32) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while (!ended(old_pid) && std::time::Instant::now() < deadline) {
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    std::env::remove_var("MOCK_HOLDER_YIELD");
    // The same process, now with a holder's command line.
    use std::os::unix::process::CommandExt as _;
    let error = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["pty-holder"])
        .exec();
    eprintln!("mock successor: cannot become a holder: {error}");
    std::process::exit(1);
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("version") {
        if let Ok(version) = std::env::var("MOCK_VERSION") {
            println!("{version}");
            return;
        }
        std::process::exit(7);
    }
    #[cfg(unix)]
    if matches!(args.first().map(String::as_str), Some("pty-holder" | "omtc-holder")) {
        pty_holder();
        return;
    }
    if args.first().map(String::as_str) == Some("internal")
        && args.get(1).map(String::as_str) == Some("hold-pipe")
    {
        // A descendant of the queried binary that keeps the output open
        // for as many seconds as it is told, writing nothing.
        std::thread::sleep(std::time::Duration::from_secs(
            args.get(2).and_then(|secs| secs.parse::<u64>().ok()).unwrap_or(30),
        ));
        return;
    }
    if args.first().map(String::as_str) == Some("takeover") {
        takeover_supervisor();
        return;
    }
    #[cfg(unix)]
    if args.first().map(String::as_str) == Some("start") {
        start_transport();
        return;
    }
    #[cfg(unix)]
    if args.first().map(String::as_str) == Some("internal")
        && args.get(1).map(String::as_str) == Some("successor")
    {
        successor(args.get(2).and_then(|pid| pid.parse::<u32>().ok()).unwrap_or(0));
        return;
    }
    if std::env::var_os("MOCK_FAIL").is_some()
        || args.first().map(String::as_str) != Some("internal")
        || args.get(1).map(String::as_str) != Some("holder-upgrade")
    {
        std::process::exit(7);
    }
    if std::env::var_os("MOCK_GARBAGE").is_some() {
        println!("holder-upgrade: not supported");
        return;
    }
    if std::env::var_os("MOCK_HANG").is_some() {
        // A wedged installed binary: the query has to give up on its own.
        std::thread::sleep(std::time::Duration::from_secs(60));
    }
    if std::env::var_os("MOCK_FLOOD").is_some() {
        // More than an answer may weigh (64 KiB): a stream, not a plan.
        use std::io::Write as _;
        let mut out = std::io::stdout();
        for _ in 0..8192 {
            let _ = out.write_all(b"0123456789");
        }
        let _ = out.flush();
        return;
    }
    if let Some(rewrite) = std::env::var("MOCK_REWRITE").ok().filter(|s| !s.is_empty()) {
        // "<pid-file>:<pid>": the holder's record changes hands WHILE the
        // parent waits for this very answer (issue #16, codex round 7).
        let (file, pid) = rewrite.rsplit_once(':').unwrap_or(("", ""));
        let _ = std::fs::write(file, format!("{pid}\n"));
    }
    if let Some(delay) = std::env::var("MOCK_DELAY_MS")
        .ok()
        .and_then(|ms| ms.parse::<u64>().ok())
    {
        std::thread::sleep(std::time::Duration::from_millis(delay));
    }
    if let Ok(old) = std::env::var("MOCK_SUCCESSOR") {
        // Detached, and with none of this process's pipes: it outlives
        // this answer, and does not hold the parent's pipes open.
        let _ = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["internal", "successor", old.as_str()])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    }
    if std::env::var("MOCK_HOLD_PIPE").is_ok() {
        // This one answers nothing and exits at once.
        hold_output_with_a_descendant();
        std::process::exit(0);
    }
    let target = std::env::var("MOCK_TARGET").unwrap_or_default();
    let floor = std::env::var("MOCK_FLOOR").unwrap_or_default();
    let mut running = false;
    let mut restart = false;
    let mut recorded = None::<String>;
    for arg in &args[2..] {
        if arg == "--holder-running" {
            running = true;
        } else if arg == "--restart-holder" {
            restart = true;
        } else if let Some(version) = arg.strip_prefix("--recorded=") {
            recorded = Some(version.to_string());
        } else {
            eprintln!("unknown argument");
            std::process::exit(2);
        }
    }
    let restart = restart || std::env::var_os("MOCK_ALWAYS_RESTART").is_some();
    // 2 = current, 1 = usable, 0 = too old or nothing readable
    let class = match recorded.as_deref().and_then(tuple) {
        _ if !running => 2,
        Some(r) if r >= tuple(&target).unwrap() => 2,
        Some(r) if r >= tuple(&floor).unwrap() => 1,
        _ => 0,
    };
    let decision = match (class, restart) {
        (2, _) => "nothing",
        (_, true) => "restart",
        (1, false) => "keep",
        _ => "keep-and-leave-transport",
    };
    let notice = match std::env::var("MOCK_NOTICE") {
        Ok(text) => format!("\"{text}\""),
        Err(_) if decision.starts_with("keep") => {
            format!("\"mock: the installed omtc (HOLDER {target}, floor {floor}) keeps the holder\"")
        }
        Err(_) => "null".to_string(),
    };
    println!(
        "{{\"decision\":\"{decision}\",\"target_holder\":\"{target}\",\"notice\":{notice}}}"
    );
}
