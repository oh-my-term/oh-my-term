//! Unix PTY backend — spawns child processes with pseudo-terminal I/O.
//!
//! Used by the PTY holder process (`omtc pty-holder`). Blocking std I/O.

use std::collections::HashMap;
use std::io;
use std::os::fd::{FromRawFd, RawFd};
use std::os::unix::process::CommandExt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

// macOS libSystem exports ptsname_r (its non-POSIX extension) but the libc
// crate only binds the MT-Unsafe `ptsname` there — declare the reentrant
// one ourselves so both unix targets share one code path.
#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn ptsname_r(fd: libc::c_int, buf: *mut libc::c_char, buflen: libc::size_t) -> libc::c_int;
}
#[cfg(all(unix, not(target_os = "macos")))]
use libc::ptsname_r;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use super::{
    HeldOutput, OutputCut, RingBuffer, SampleCoords, SnapshotV2Sampled, VT_SCROLLBACK_ROWS,
    normalized_snapshot_is_structurally_blank, raw_tail_has_visible_text_after_replay_anchor,
};

/// A running PTY session with ring buffer for output history.
pub struct PtySession {
    id: String,
    cmd_name: String,
    master_fd: RawFd,
    closed: AtomicBool,
    child: Mutex<Option<Child>>,
    child_pid: u32,
    running: Arc<AtomicBool>,
    buf: Mutex<RingBuffer>,
    vt: Mutex<Option<vt100::Parser>>,
    last_blank_snapshot_resize_heal: Mutex<Option<Instant>>,
    /// C1.1 commit lock (gitea#8 snapshot V2, M2): serializes every mutation
    /// or consistent-view read of the ring + vt pair — `append_output`,
    /// snapshot sampling, `resize`, geometry/cursor reads. The holder's
    /// output thread and its snapshot path queue on this ONE mutex, so a
    /// snapshot can never observe an append half-applied and a resize can
    /// never interleave with a sample (contract C1.1: ring/vt/geometry same
    /// order). Lock order is commit → buf/vt, never the reverse. The
    /// blank-snapshot resize-heal deliberately runs OUTSIDE this lock —
    /// its 300ms poll loop must not stall live output.
    commit: Mutex<()>,
    /// Snapshot V2 mode/boundary tracker (gitea#8, M3): fed the SAME bytes
    /// as `vt` inside the SAME commit, but owning its own state so a vt
    /// parser reset never drags tracker history (C2.2 "independent of the
    /// vt parser lifetime"). Lock order: commit → tracker.
    mode_tracker: Mutex<crate::snapshot_v2_tracker::ModeTracker>,
    /// Stale-mouse drop window (TUI exit residue, 2026-11-11): millis
    /// since UNIX EPOCH when the output-stream tracker last saw mouse
    /// tracking turn OFF after having been ON — a TUI's exit restore. The
    /// TUI only tells the terminal to stop reporting; mouse reports already
    /// in flight (browser → omtc → PTY) would land in the input queue with
    /// no reader but the shell, which echoes them as garbage
    /// (`^[[<81;16;28M`, demo-server field report). While this timestamp is
    /// within `STALE_MOUSE_DROP_WINDOW_MS`, `write_input` strips SGR mouse
    /// reports (see `pty::strip_stale_mouse_reports`). Re-entering a
    /// tracking mode (a new TUI starting) clears the window immediately.
    /// u64::MAX = no window (0 is a VALID monotonic timestamp at process
    /// start, so it cannot be the sentinel). Written by the output reader
    /// thread after every tracker feed, read by holder threads in
    /// `write_input` — atomic, no lock.
    mouse_off_at_ms: AtomicU64,
    /// Last mouse-protocol tracking state observed on the output stream
    /// (edge detection for `mouse_off_at_ms`; same threading as above).
    mouse_tracking_on: AtomicBool,
    /// `mouse_off_transitions` as last seen by `note_mouse_protocol_from_tracker`
    /// (the tracker counts EVERY tracking→Off edge, including ones inside a
    /// single feed block; same threading as above).
    mouse_transitions_seen: AtomicU64,
    /// Baseline lineage (gitea#8 M5): set the moment the resident vt
    /// parser is REBUILT from the residual ring (resize-with-no-parser /
    /// panic recovery). G1: a rebuilt parser must never re-certify the
    /// original baseline — `trusted_baseline` stays false for the
    /// session's remaining life (rolling a new baseline generation is
    /// for a FUTURE trusted-origin mechanism; RIS/rebuild also never
    /// clear history poison, DRAFT-CONT-3). A parser that has run
    /// continuously does NOT lose trust to ring eviction of offset B
    /// (decision-tables §2.1 :43) — only this explicit rebuild flag
    /// breaks the lineage. Read under the commit lock.
    parser_rebuilt: std::sync::atomic::AtomicBool,
    /// Safe-point request coordination (C2.1): the V2 sampler asks the
    /// output loop to stop at the FIRST safe boundary inside a block; the
    /// loop holds the post-cut bytes in `held_tail` until the sampler is
    /// done. One waiter at a time — the emitter's single task slot
    /// guarantees it. Lock order: commit → safe_point.
    safe_point: SafePointRequest,
    /// Post-cut/post-BEGIN output bytes (C0 same-point sampling + the
    /// r2 transaction order): the reader parks WHOLE blocks here while
    /// the output gate is shut; they rejoin the stream (ring side: the
    /// unfed suffix; wire side: the whole block, ONE frame per read —
    /// credit conservation) when the V2 worker flushes after END.
    held: Mutex<HeldOutput>,
    /// The output gate (codex r2 R02/R05/R07): while shut, the reader
    /// parks every block and stages NOTHING — no output frame can
    /// interleave with an open transaction's frames, and a cut point
    /// cannot be passed even when the parked tail is empty. Shut by the
    /// cut (apply Safe) and by the worker's sampling commit; opened by
    /// the flush (or the reader's forced release when no owner remains).
    gated: AtomicBool,
    /// When the CURRENT gate closed (r3 N02): the reader's force-release
    /// deadline derives from THIS, so a stale waiter cannot force-release
    /// a gate a new owner just shut.
    gate_since: std::sync::Mutex<std::time::Instant>,
    /// Gate ownership epoch (r4 F07): bumped on EVERY shut. A releaser
    /// captures the epoch when it decides to release and re-verifies it
    /// INSIDE the commit before opening — a stale worker's or a stale
    /// reader timer's decision can never open a gate a NEWER owner shut.
    gate_epoch: std::sync::atomic::AtomicU64,
    /// Stream coordinates for V2 BEGIN (F15, codex M3 review): every
    /// counter advances ONLY inside the commit lock, so a sample reads a
    /// set that describes exactly the bytes it saw.
    /// Logical commit ordinal at the latest append (coverage_seq).
    commit_seq: std::sync::atomic::AtomicU64,
    /// Cumulative bytes joined into the ring (sample_offset = the [0, S)
    /// boundary).
    fed_bytes: std::sync::atomic::AtomicU64,
    /// Resize ordinal (geometry_seq): incremented on every APPLIED resize.
    geometry_seq: std::sync::atomic::AtomicU64,
    /// Byte offset where the tracker's CURRENT baseline lineage rolled.
    /// Block-granular: the roll is detected after the block that carried
    /// it, so the anchor points at that block's END — byte-precise
    /// anchoring would need per-byte generation checks (M5, with real
    /// continuation).
    baseline_offset: std::sync::atomic::AtomicU64,
    /// The baseline_gen last observed (change detection for the above).
    last_baseline_gen: std::sync::atomic::AtomicU64,
    /// Last-page cache tracking (feature train 2026-10): mutation
    /// generation + dual-threshold dirt bookkeeping. Mutations are marked
    /// under the commit lock from `commit_bytes_tracker_skipped` (every
    /// byte path converges there) and `resize_under_commit`; the holder's
    /// flush worker and wait thread read it. See `last_page` module.
    pub(crate) last_page: crate::last_page::SessionTrack,
}

/// F19 (codex M3 review): a tracker born with the session's REAL geometry
/// (the old hard-coded 24 made `CSI 1;30r` pass as the default region on a
/// 40-row terminal, under-reporting the continuation axis).
fn tracker_with_geometry(rows: u16) -> crate::snapshot_v2_tracker::ModeTracker {
    let mut tracker = crate::snapshot_v2_tracker::ModeTracker::new();
    tracker.set_geometry(rows);
    tracker
}

/// Pure predicate of the stale-mouse drop window (unit-tested at its
/// edges; `at` uses the u64::MAX no-window sentinel).
fn mouse_drop_window_open(at: u64, now: u64, window_ms: u64) -> bool {
    at != u64::MAX && now.saturating_sub(at) < window_ms
}

/// Monotonic millis for the stale-mouse drop window (see
/// `PtySession::mouse_off_at_ms`): `Instant`-based so a wall-clock jump
/// (NTP step) can neither extend nor cut the window. The origin is
/// process-wide and lazy — only differences are ever read.
fn unix_now_millis() -> u64 {
    static ORIGIN: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    let origin = ORIGIN.get_or_init(std::time::Instant::now);
    std::time::Instant::now()
        .duration_since(*origin)
        .as_millis() as u64
}

/// Condvar coordination between the V2 sampler thread and the output read
/// loop. All transitions happen while holding the commit lock; the wait
/// itself happens with the commit lock RELEASED (C1.1: no waiting under
/// the lock).
#[derive(Default)]
struct SafePointRequest {
    state: Mutex<SafePointState>,
    cond: Condvar,
}

#[derive(Default)]
struct SafePointState {
    /// The sampler is waiting for a boundary inside upcoming output.
    waiting: bool,
    /// The output loop reached a safe point and parked the tail bytes.
    reached: bool,
}

impl PtySession {
    fn lock_commit(&self) -> std::sync::MutexGuard<'_, ()> {
        match self.commit.lock() {
            Ok(guard) => guard,
            // A panic in another commit-lock holder poisoned it — the
            // guarded invariants (append/snapshot/resize serialization)
            // are still safe to continue; a poisoned commit lock would
            // otherwise kill every output read for the session.
            Err(err) => {
                tracing::warn!("pty commit lock poisoned; continuing");
                err.into_inner()
            }
        }
    }

    /// Test-only probe: is the commit lock FREE right now? Used to pin that
    /// the blank resize-heal runs outside the commit lock (C1.1).
    #[cfg(test)]
    fn commit_lock_free_for_test(&self) -> bool {
        self.commit.try_lock().is_ok()
    }

    /// Test-only: acquire the commit lock directly (drives the append
    /// path exactly like the holder's read loop does).
    #[cfg(test)]
    fn lock_commit_for_test(&self) -> std::sync::MutexGuard<'_, ()> {
        self.lock_commit()
    }
}

const BLANK_SNAPSHOT_RESIZE_HEAL_COOLDOWN: Duration = Duration::from_millis(500);
const BLANK_SNAPSHOT_RESIZE_HEAL_WAIT: Duration = Duration::from_millis(300);
const BLANK_SNAPSHOT_RESIZE_HEAL_POLL: Duration = Duration::from_millis(25);

#[cfg(test)]
pub(crate) type BlankSnapshotResizeHealHook =
    fn(&PtySession, usize, crate::config::SnapshotStyleMode) -> Option<Vec<u8>>;

#[cfg(test)]
static BLANK_SNAPSHOT_RESIZE_HEAL_HOOK: Mutex<Option<BlankSnapshotResizeHealHook>> =
    Mutex::new(None);

/// The safe-point deadline elapsed without a safe boundary (C2.1: the
/// recovery FAILS — no unsafe partial may ship).
#[derive(Debug)]
pub struct SafePointDeadline;

/// Install/restore the global blank-heal hook (test only). Module-level so
/// holder.rs tests can exercise the REAL do_snapshot heal path (codex M2
/// review F11), not just the legacy `snapshot()` entry.
#[cfg(test)]
pub(crate) fn set_blank_snapshot_resize_heal_hook(
    hook: Option<BlankSnapshotResizeHealHook>,
) -> Option<BlankSnapshotResizeHealHook> {
    std::mem::replace(
        &mut *BLANK_SNAPSHOT_RESIZE_HEAL_HOOK
            .lock()
            .expect("lock blank snapshot resize heal hook"),
        hook,
    )
}

fn parser_from_raw(rows: u16, cols: u16, raw: &[u8], prefix: &[u8]) -> Option<vt100::Parser> {
    let rebuilt = catch_unwind(AssertUnwindSafe(|| {
        let mut parser = vt100::Parser::new(rows, cols, VT_SCROLLBACK_ROWS);
        parser.process(prefix);
        parser.process(raw);
        parser
    }));
    match rebuilt {
        Ok(parser) => Some(parser),
        Err(payload) => {
            let reason = payload
                .downcast_ref::<&str>()
                .map(|s| (*s).to_string())
                .or_else(|| payload.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "<non-string panic payload>".to_string());
            tracing::warn!("pty recovery: vt parser panicked during replay: {reason}");
            None
        }
    }
}

/// Best-effort foreground command per PTY session: for each wanted
/// session-leader pid, the cmdline of the most recently started process
/// still alive in that leader's session (`start_pty` makes the child a
/// session leader, so session == child_pid). Interactive shells run the
/// foreground job as the newest session member; a background job can shadow
/// it — this is a display hint, not a guarantee.
///
/// The kernel's TIOCGPGRP cannot be used from the holder: it only answers
/// for the caller's own controlling terminal. One /proc pass for ALL wanted
/// sessions — a per-session scan would be O(sessions × processes). Linux
/// only; other unixes return an empty map and callers fall back to the
/// initial command.
#[cfg(target_os = "linux")]
pub fn newest_session_cmdlines(wanted: &[u32]) -> HashMap<u32, String> {
    use std::collections::HashSet;
    let want: HashSet<i64> = wanted.iter().map(|p| i64::from(*p)).collect();
    if want.is_empty() {
        return HashMap::new();
    }
    // session → (starttime, pid of the newest member)
    let mut newest: HashMap<i64, (u64, u32)> = HashMap::new();
    let Ok(dir) = std::fs::read_dir("/proc") else {
        return HashMap::new();
    };
    for entry in dir.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|n| n.parse::<u32>().ok())
        else {
            continue;
        };
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
            continue;
        };
        // comm may contain spaces/parens — fields start after the last ')'.
        let Some(rest) = stat.rsplit_once(')') else {
            continue;
        };
        let fields: Vec<&str> = rest.1.split_whitespace().collect();
        // Fields after ')': 0=state 1=ppid 2=pgrp 3=session … 19=starttime
        let Some(session) = fields.get(3).and_then(|f| f.parse::<i64>().ok()) else {
            continue;
        };
        if !want.contains(&session) {
            continue;
        }
        let starttime = fields
            .get(19)
            .and_then(|f| f.parse::<u64>().ok())
            .unwrap_or(0);
        match newest.get(&session) {
            // Keep the existing entry only when it started strictly earlier.
            // /proc stat starttime has 10ms granularity — a shell and the
            // command it just launched share a tick, and /proc iterates in
            // pid order, so on ties the later (higher-pid, younger) process
            // must win or every listing would show the shell instead of the
            // foreground command.
            Some((t, _)) if *t > starttime => {}
            _ => {
                newest.insert(session, (starttime, pid));
            }
        }
    }
    let mut out: HashMap<u32, String> = HashMap::new();
    for (session, (_, pid)) in newest {
        let Ok(bytes) = std::fs::read(format!("/proc/{pid}/cmdline")) else {
            continue;
        };
        let joined = bytes
            .split(|&b| b == 0)
            .filter(|part| !part.is_empty())
            .map(|part| String::from_utf8_lossy(part).into_owned())
            .collect::<Vec<_>>()
            .join(" ");
        let joined = joined.trim();
        if !joined.is_empty() {
            // Cap at 80 chars on a char boundary.
            let capped = if joined.chars().count() <= 80 {
                joined.to_string()
            } else {
                joined.chars().take(80).collect()
            };
            out.insert(session as u32, capped);
        }
    }
    out
}

#[cfg(not(target_os = "linux"))]
pub fn newest_session_cmdlines(wanted: &[u32]) -> HashMap<u32, String> {
    let _ = wanted;
    HashMap::new()
}

// Safety: master_fd is only used via atomic read/write and libc calls which are thread-safe.
// All mutable state is behind Mutex/AtomicBool.
unsafe impl Send for PtySession {}
unsafe impl Sync for PtySession {}

impl Drop for PtySession {
    fn drop(&mut self) {
        if !self.closed.load(Ordering::Relaxed) {
            unsafe {
                libc::close(self.master_fd);
            }
        }
    }
}

/// Start a new PTY session with the given command.
pub fn start_pty(
    id: &str,
    cmd: &str,
    args: &[String],
    cwd: &str,
    env: &HashMap<String, String>,
    cols: u16,
    rows: u16,
) -> io::Result<PtySession> {
    let mut master_fd: libc::c_int = 0;
    let mut slave_fd: libc::c_int = 0;
    let ws = libc::winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };

    unsafe {
        if openpty_with_winsize(&mut master_fd, &mut slave_fd, ws) != 0 {
            return Err(io::Error::last_os_error());
        }
    }

    // fd-leak guard (found chasing a flaky exit-cleanup test, 2026-09-22):
    // without CLOEXEC, every fd opened here is inherited by ANY child this
    // process spawns while the fd exists — a concurrent session's command
    // could inherit THIS session's slave and hold it open past the child's
    // exit, delaying the master's EOF (the exit verdict, name cleanup and
    // the V2 read_done handshake all sat behind a totally unrelated
    // process). CLOEXEC on the dup'd stdio fds is safe: std's spawn
    // dup2()s them onto 0/1/2 in the child, and dup2 clears the flag on
    // the target (guarded to fd > 2 for the degenerate case where a dup
    // already landed on a standard number).
    unsafe fn cloexec(fd: libc::c_int) {
        if fd > 2 {
            unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
        }
    }
    // F_DUPFD_CLOEXEC closes the stdio duplication race ATOMICALLY
    // (r6 F05: a plain dup + later fcntl left a window where another
    // in-process spawn inherited the fresh fd). master/slave from
    // openpty have no atomic variant — the fcntl window remains for
    // callers spawning outside this module; the production holder is
    // safe because every session create runs under its create_lock (all
    // holder spawns serialize there). std's spawn dup2()s these onto
    // 0/1/2 in the child, and dup2 clears the flag on the target, so the
    // child's standard descriptors work exactly as before.
    unsafe { cloexec(master_fd) };
    unsafe { cloexec(slave_fd) };
    unsafe fn dup_cloexec(fd: libc::c_int) -> std::io::Result<libc::c_int> {
        let new = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 0) };
        if new < 0 {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(new)
        }
    }
    // r7 R7-04: every early exit from here on must close everything
    // already allocated — an EMFILE on a later dup used to leak the
    // master, the slave and the earlier stdio copies for the holder
    // process's lifetime (a failed create became permanent fd loss).
    let stdin_fd = match unsafe { dup_cloexec(slave_fd) } {
        Ok(fd) => fd,
        Err(e) => {
            unsafe { libc::close(master_fd) };
            unsafe { libc::close(slave_fd) };
            return Err(e);
        }
    };
    let stdout_fd = match unsafe { dup_cloexec(slave_fd) } {
        Ok(fd) => fd,
        Err(e) => {
            unsafe { libc::close(master_fd) };
            unsafe { libc::close(slave_fd) };
            unsafe { libc::close(stdin_fd) };
            return Err(e);
        }
    };
    let stderr_fd = match unsafe { dup_cloexec(slave_fd) } {
        Ok(fd) => fd,
        Err(e) => {
            unsafe { libc::close(master_fd) };
            unsafe { libc::close(slave_fd) };
            unsafe { libc::close(stdin_fd) };
            unsafe { libc::close(stdout_fd) };
            return Err(e);
        }
    };

    let mut command = Command::new(cmd);
    command.args(args);
    if let Some(home) = super::spawn_home_dir() {
        command.current_dir(super::resolve_spawn_cwd(cwd, &home));
    } else if !cwd.trim().is_empty() {
        command.current_dir(cwd);
    }
    command.env("TERM", "xterm-256color");
    command.env("COLORTERM", "truecolor");
    // Self-heal a broken host locale before the shell ever sees it: a
    // non-UTF-8 LC_CTYPE shreds multibyte (CJK) input inside readline. An
    // explicit LC_ALL from the session env still wins, and the session env
    // is applied afterwards, so user-provided LC_* keep priority.
    if let Some(locale) = super::utf8_locale_override() {
        if std::env::var_os("LC_ALL").is_none() {
            command.env("LANG", locale);
        }
        command.env_remove("LC_CTYPE");
        tracing::info!(
            "holder: host LC_CTYPE is not UTF-8; spawning PTY with LANG={}",
            locale
        );
    }
    for (k, v) in env {
        command.env(k, v);
    }

    unsafe {
        command.stdin(Stdio::from_raw_fd(stdin_fd));
        command.stdout(Stdio::from_raw_fd(stdout_fd));
        command.stderr(Stdio::from_raw_fd(stderr_fd));
    }

    unsafe {
        command.pre_exec(|| {
            libc::setsid();
            libc::ioctl(0, libc::TIOCSCTTY as _, 0);
            Ok(())
        });
    }

    let child = command.spawn()?;
    let child_pid = child.id();

    // Close slave in parent
    unsafe {
        libc::close(slave_fd);
    }

    Ok(PtySession {
        id: id.to_string(),
        cmd_name: cmd.to_string(),
        master_fd,
        closed: AtomicBool::new(false),
        child: Mutex::new(Some(child)),
        child_pid,
        running: Arc::new(AtomicBool::new(true)),
        buf: Mutex::new(RingBuffer::new(256 * 1024)),
        vt: Mutex::new(Some(vt100::Parser::new(rows, cols, VT_SCROLLBACK_ROWS))),
        last_blank_snapshot_resize_heal: Mutex::new(None),
        commit: Mutex::new(()),
        mode_tracker: Mutex::new(tracker_with_geometry(rows)),
        mouse_off_at_ms: AtomicU64::new(u64::MAX),
        mouse_tracking_on: AtomicBool::new(false),
        mouse_transitions_seen: AtomicU64::new(0),
        parser_rebuilt: std::sync::atomic::AtomicBool::new(false),
        safe_point: SafePointRequest::default(),
        held: Mutex::new(HeldOutput::default()),
        gated: AtomicBool::new(false),
        gate_since: std::sync::Mutex::new(std::time::Instant::now()),
        gate_epoch: std::sync::atomic::AtomicU64::new(0),
        commit_seq: std::sync::atomic::AtomicU64::new(0),
        fed_bytes: std::sync::atomic::AtomicU64::new(0),
        geometry_seq: std::sync::atomic::AtomicU64::new(0),
        baseline_offset: std::sync::atomic::AtomicU64::new(0),
        last_baseline_gen: std::sync::atomic::AtomicU64::new(0),
        last_page: Default::default(),
    })
}

#[cfg(target_vendor = "apple")]
unsafe fn openpty_with_winsize(
    master_fd: &mut libc::c_int,
    slave_fd: &mut libc::c_int,
    mut ws: libc::winsize,
) -> libc::c_int {
    unsafe {
        libc::openpty(
            master_fd,
            slave_fd,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut ws,
        )
    }
}

#[cfg(not(target_vendor = "apple"))]
unsafe fn openpty_with_winsize(
    master_fd: &mut libc::c_int,
    slave_fd: &mut libc::c_int,
    ws: libc::winsize,
) -> libc::c_int {
    unsafe {
        libc::openpty(
            master_fd,
            slave_fd,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &ws,
        )
    }
}

impl PtySession {
    fn shell_like_cmd(&self) -> bool {
        let basename = Path::new(&self.cmd_name)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(&self.cmd_name);
        matches!(basename, "bash" | "sh" | "zsh" | "fish")
    }

    fn current_size(&self) -> Option<(u16, u16)> {
        let mut ws = libc::winsize {
            ws_row: 0,
            ws_col: 0,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let rc = unsafe { libc::ioctl(self.master_fd, libc::TIOCGWINSZ as _, &mut ws) };
        if rc == 0 && ws.ws_col > 0 && ws.ws_row > 0 {
            Some((ws.ws_col, ws.ws_row))
        } else {
            None
        }
    }

    fn resize_heal_probe_size(cols: u16, rows: u16) -> Option<(u16, u16)> {
        if cols > 1 {
            Some((cols - 1, rows))
        } else if cols < u16::MAX {
            Some((cols + 1, rows))
        } else if rows > 1 {
            Some((cols, rows - 1))
        } else if rows < u16::MAX {
            Some((cols, rows + 1))
        } else {
            None
        }
    }

    /// PURE eligibility for the blank resize-heal (shell-like, running,
    /// outside the cooldown) — READS only, never consumes. In-commit
    /// decisions (do_snapshot's NeedsHeal check) must use this; consuming
    /// the cooldown twice made the real heal see its own gate shut and
    /// silently skip (codex M2 review F11).
    fn blank_snapshot_resize_heal_eligible(&self) -> bool {
        if self.child_pid == 0 || !self.is_running() || !self.shell_like_cmd() {
            return false;
        }
        let last_attempt = self
            .last_blank_snapshot_resize_heal
            .lock()
            .expect("lock blank snapshot heal");
        last_attempt.is_none_or(|at| at.elapsed() >= BLANK_SNAPSHOT_RESIZE_HEAL_COOLDOWN)
    }

    /// The CONSUMING admission (records the attempt, opening the cooldown).
    /// Runs exactly once per heal — inside the heal itself. Check AND write
    /// share one guard: two concurrent heals must not both pass the read
    /// and interleave their probe geometry (codex r3 F17).
    fn blank_snapshot_resize_heal_allowed(&self) -> bool {
        if self.child_pid == 0 || !self.is_running() || !self.shell_like_cmd() {
            return false;
        }
        let mut last_attempt = self
            .last_blank_snapshot_resize_heal
            .lock()
            .expect("lock blank snapshot heal");
        if last_attempt.is_some_and(|at| at.elapsed() < BLANK_SNAPSHOT_RESIZE_HEAL_COOLDOWN) {
            return false;
        }
        *last_attempt = Some(Instant::now());
        true
    }

    pub fn id(&self) -> &str {
        &self.id
    }
    pub fn cmd(&self) -> &str {
        &self.cmd_name
    }
    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::Relaxed)
    }

    pub fn pid(&self) -> u32 {
        self.child_pid
    }

    /// Read output from the PTY master (blocking).
    pub fn read(&self, buf: &mut [u8]) -> io::Result<usize> {
        let n = unsafe {
            libc::read(
                self.master_fd,
                buf.as_mut_ptr() as *mut libc::c_void,
                buf.len(),
            )
        };
        if n < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(n as usize)
        }
    }

    /// Write input to the PTY master.
    pub fn write_input(&self, data: &[u8]) -> io::Result<usize> {
        // TUI-exit residue guard (2026-11-11): while the drop window is
        // open, SGR mouse reports in the input never reach the PTY — see
        // the field docs on `mouse_off_at_ms` and `pty::strip_stale_mouse_reports`.
        if let Some(filtered) = self
            .stale_mouse_drop_open()
            .then(|| crate::pty::strip_stale_mouse_reports(data))
            .flatten()
        {
            if filtered.is_empty() {
                return Ok(0);
            }
            return self.write_input_raw(&filtered);
        }
        self.write_input_raw(data)
    }

    fn write_input_raw(&self, data: &[u8]) -> io::Result<usize> {
        let n = unsafe {
            libc::write(
                self.master_fd,
                data.as_ptr() as *const libc::c_void,
                data.len(),
            )
        };
        if n < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(n as usize)
        }
    }

    /// How long after a tracked mouse-mode OFF the input filter stays
    /// armed: one browser↔omtc round trip plus the user's hand still
    /// coasting on the trackpad/mouse. Generous by design — a report that
    /// arrives this late has no legitimate reader either way.
    const STALE_MOUSE_DROP_WINDOW_MS: u64 = 2000;

    fn stale_mouse_drop_open(&self) -> bool {
        mouse_drop_window_open(
            self.mouse_off_at_ms.load(Ordering::Acquire),
            unix_now_millis(),
            Self::STALE_MOUSE_DROP_WINDOW_MS,
        )
    }

    /// Latch mouse-protocol transitions from the tracker. Runs on the
    /// output reader path after EVERY `mode_tracker` feed (the output side
    /// sees the TUI's exit restore the instant it leaves the PTY — a full
    /// round trip BEFORE the browser's xterm stops sending).
    ///
    /// One feed block can carry a whole ON→OFF pair (the V2 released tail
    /// re-joins several reads), so the edge is detected via the tracker's
    /// `mouse_off_transitions` counter, not the end-state alone. A block
    /// that ends TRACKING (a new TUI already re-armed) still clears the
    /// window: the new reader consumes everything, stale or not.
    fn note_mouse_protocol_from_tracker(&self) {
        let (tracking, transitions) = {
            let tracker = match self.mode_tracker.lock() {
                Ok(guard) => guard,
                Err(err) => err.into_inner(),
            };
            let (modes, _, _) = tracker.state();
            (
                !matches!(
                    modes.mouse_protocol,
                    crate::snapshot_v2_tracker::MouseProtocol::Off
                ),
                tracker.mouse_off_transitions(),
            )
        };
        self.mouse_tracking_on.store(tracking, Ordering::Release);
        let last = self.mouse_transitions_seen.swap(transitions, Ordering::AcqRel);
        if tracking {
            self.mouse_off_at_ms.store(u64::MAX, Ordering::Release);
        } else if transitions > last {
            self.mouse_off_at_ms
                .store(unix_now_millis(), Ordering::Release);
        }
    }

    /// Resize the PTY.
    ///
    /// C1.1: ioctl + vt set_size + parser rebuild happen as ONE commit —
    /// a sample taken concurrently sees either the old or the new geometry,
    /// never a rebuilt parser mid-flight.
    pub fn resize(&self, cols: u16, rows: u16) -> io::Result<(u16, u16)> {
        let _commit = self.lock_commit();
        self.resize_under_commit(cols, rows)
    }

    /// The resize body for callers already inside `with_commit` — pairs
    /// the geometry change with its downstream confirm enqueue in ONE
    /// commit (codex r4 F14: two resizes whose confirms enqueue out of
    /// commit order could roll the viewer's geometry back).
    pub(crate) fn resize_under_commit(&self, cols: u16, rows: u16) -> io::Result<(u16, u16)> {
        if self.current_size() == Some((cols, rows)) {
            return Ok((cols, rows));
        }
        let ws = libc::winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let rc = unsafe { libc::ioctl(self.master_fd, libc::TIOCSWINSZ as _, &ws) };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        let (applied_cols, applied_rows) = self
            .current_size()
            .ok_or_else(|| io::Error::other("PTY did not report applied geometry"))?;
        // Last-page dirt: an APPLIED resize reflows the picture (same
        // commit as the geometry bookkeeping below).
        self.last_page.note_mutation_under_commit();
        // Same-commit geometry for the tracker's DECSTBM default-region
        // axis (C-05: geometry binds to the session state at S), and the
        // V2 BEGIN geometry ordinal (F15) — only APPLIED resizes count.
        self.mode_tracker.lock().unwrap().set_geometry(applied_rows);
        self.geometry_seq
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        // r2 R14: coverage_seq is the LOGICAL commit ordinal — synthetic
        // state commits (resize) advance it too, so two samples around a
        // resize differ on BOTH axes (wire-spec §2).
        self.commit_seq
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        // Recovery can restore only the bounded raw ring window; older virtual
        // scrollback from the failed live parser may no longer be available.
        let raw = match self.buf.lock() {
            Ok(buf) => buf.snapshot(0),
            Err(err) => {
                tracing::warn!("pty resize: ring mutex poisoned; rebuilding from retained bytes");
                err.into_inner().snapshot(0)
            }
        };
        let mut vt_guard = match self.vt.lock() {
            Ok(guard) => guard,
            Err(err) => {
                tracing::warn!("pty resize: vt mutex poisoned; rebuilding parser");
                err.into_inner()
            }
        };
        let resized = match vt_guard.as_mut() {
            Some(vt) => catch_unwind(AssertUnwindSafe(|| {
                let old_rows = vt.screen().size().0;
                let (cur_row, cur_col) = vt.screen().cursor_position();
                vt.screen_mut().set_size(applied_rows, applied_cols);
                // vt100 crate clamps cursor to old_rows-1 on shrink but leaves it
                // there on grow — a shrink→grow cycle strands the cursor near the
                // top. When the cursor is at the bottom of the old terminal,
                // reposition it to the bottom of the new one so the shell prompt
                // stays in the right place.
                if applied_rows > old_rows && old_rows > 0 && cur_row == old_rows - 1 {
                    let cup = format!("\x1b[{};{}H", applied_rows, cur_col + 1);
                    vt.process(cup.as_bytes());
                }
            })),
            None => {
                *vt_guard = self.rebuild_parser_from_raw(applied_rows, applied_cols, &raw);
                // M5: a rebuilt parser never re-certifies the original
                // baseline (G1) — the lineage flag is sticky from here on.
                self.parser_rebuilt.store(true, Ordering::Relaxed);
                return Ok((applied_cols, applied_rows));
            }
        };
        if resized.is_err() {
            tracing::warn!("pty resize: vt parser panicked; rebuilding from raw output");
            *vt_guard = self.rebuild_parser_from_raw(applied_rows, applied_cols, &raw);
            self.parser_rebuilt.store(true, Ordering::Relaxed);
        }
        Ok((applied_cols, applied_rows))
    }

    /// Send SIGTERM to the process group, then SIGKILL after 2s.
    pub fn kill(&self) {
        let pid = self.pid() as i32;
        if pid == 0 {
            return;
        }
        self.running.store(false, Ordering::Relaxed);
        unsafe {
            libc::kill(-pid, libc::SIGTERM);
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            std::thread::sleep(std::time::Duration::from_millis(50));
            if unsafe { libc::kill(pid, 0) } != 0 {
                return;
            }
            if std::time::Instant::now() >= deadline {
                break;
            }
        }
        unsafe {
            libc::kill(-pid, libc::SIGKILL);
        }
    }

    /// Wait for the child to exit; returns exit code.
    pub fn wait(&self) -> i32 {
        let mut guard = self.child.lock().unwrap();
        if let Some(ref mut child) = *guard {
            match child.wait() {
                Ok(status) => {
                    self.running.store(false, Ordering::Relaxed);
                    status.code().unwrap_or(-1)
                }
                Err(_) => -1,
            }
        } else {
            -1
        }
    }

    /// Close the PTY master fd.
    pub fn close(&self) {
        if !self.closed.swap(true, Ordering::Relaxed) {
            unsafe {
                libc::close(self.master_fd);
            }
        }
    }

    /// Run `f` while holding the C1.1 commit lock. Holder paths that must
    /// keep a mutation AND its downstream enqueue in ONE critical section
    /// use this: the output read loop (append + broadcast) and
    /// `do_snapshot` (final sample + geometry + result enqueue — codex M2
    /// review F1). `f` must not block on anything that itself waits for a
    /// commit (no heal loops, no long sends) — downstream sends under here
    /// are bounded try_sends.
    pub fn with_commit<R>(&self, f: impl FnOnce(&Self) -> R) -> R {
        let _commit = self.lock_commit();
        f(self)
    }

    /// Append data to the output ring buffer.
    ///
    /// C1.1: holds the commit lock across ring append + vt process so a
    /// concurrent snapshot never sees the ring updated but the vt not (or
    /// vice versa) — both structures move atomically under one commit.
    pub fn append_output(&self, data: &[u8]) {
        let _commit = self.lock_commit();
        self.append_output_under_commit(data);
    }

    /// How this block splits against the pending snapshot cut (F03, codex
    /// M3 review). PURE — a decision made on a clone of the tracker, so
    /// the holder's read loop can stage ONLY the bytes that will really
    /// join the ring BEFORE the append's side effects run (enqueue-first:
    /// an append whose frame never staged is silent loss, and a staged
    /// frame carrying parked bytes would put the post-cut tail AHEAD of
    /// the snapshot on the wire).
    pub(crate) fn output_cut_plan(&self, data: &[u8]) -> OutputCut {
        // The GATE parks everything while it is shut (R02/R05): an open
        // transaction owns the stream, and a reached cut point must not
        // be passed even when the parked tail is EMPTY (the old
        // held-non-empty test let the next block run past the boundary).
        if self.gated.load(Ordering::Acquire) {
            return OutputCut::Park;
        }
        let wants_cut = {
            let sp = self.safe_point.state.lock().unwrap();
            sp.waiting
        };
        if !wants_cut {
            return OutputCut::Open;
        }
        // Clone-probe (see the derive on ModeTracker): decide the cut
        // offset without advancing the real tracker — the read loop may
        // still fail its staging try_send and retry the WHOLE block, and
        // a side-effecting probe would double-feed on that retry (F05).
        let (boundary, k) = self
            .mode_tracker
            .lock()
            .unwrap()
            .clone()
            .feed_till_safe(data);
        match boundary {
            crate::snapshot_v2_tracker::Boundary::SafeAt(_) => OutputCut::Safe { head: k },
            // Whole block consumed, still open: everything joins the
            // picture; the sampler keeps waiting.
            crate::snapshot_v2_tracker::Boundary::NotYet => OutputCut::Open,
        }
    }

    /// Apply a cut plan decided by [`PtySession::output_cut_plan`] in the
    /// SAME commit (the plan reads state the apply mutates — deciding in
    /// one commit and applying in another could double-park or reorder).
    /// The real tracker replays exactly the head bytes the probe consumed
    /// (deterministic: same start state, same bytes), so it advances over
    /// each byte EXACTLY once (F05).
    pub(crate) fn apply_output_cut(&self, data: &[u8], plan: &OutputCut) {
        match plan {
            OutputCut::Park => {
                // The WHOLE block parks (wire-side debt: one future
                // frame); nothing joins the ring and nothing stages.
                let mut held = self.held.lock().unwrap();
                held.block.extend_from_slice(data);
                held.park_lens.push(data.len());
            }
            OutputCut::Open => {
                self.mode_tracker.lock().unwrap().feed(data);
                self.note_mouse_protocol_from_tracker();
                self.commit_bytes_tracker_skipped(data);
            }
            OutputCut::Safe { head } => {
                self.mode_tracker.lock().unwrap().feed(&data[..*head]);
                self.note_mouse_protocol_from_tracker();
                self.commit_bytes_tracker_skipped(&data[..*head]);
                {
                    let mut held = self.held.lock().unwrap();
                    held.block.extend_from_slice(data);
                    held.fed_head += *head;
                    held.park_lens.push(data.len() - head);
                }
                // The gate shuts HERE (not at flush): from this commit
                // until the flush, the reader stages no output frame at
                // all (R02) and cannot pass the cut (R05). The epoch bump
                // (r4 F07) makes every later release verify ownership.
                *self.gate_since.lock().unwrap() = std::time::Instant::now();
                self.gate_epoch.fetch_add(1, Ordering::AcqRel);
                self.gated.store(true, Ordering::Release);
                // The sampler's boundary is REACHED — wake it even when
                // the parked tail is empty (the block may have ended
                // exactly at the boundary).
                let mut sp = self.safe_point.state.lock().unwrap();
                sp.waiting = false;
                sp.reached = true;
                drop(sp);
                self.safe_point.cond.notify_all();
            }
        }
    }

    /// Append WITHOUT acquiring the commit lock — for callers already
    /// inside [`with_commit`] that enqueue downstream in the same critical
    /// section (the holder output read loop).
    ///
    /// Snapshot V2 (gitea#8, M3): when a sampler is waiting for a safe
    /// boundary, the block is CUT at the first safe offset `k` — bytes
    /// `..k` join the sampled picture, bytes `k..` park in `held_tail`
    /// (ordered after the snapshot) and the sampler is woken. The tracker
    /// consumes exactly what the ring/vt consume, never more.
    ///
    /// F06: parked post-cut bytes (held_tail) are released ONLY by the
    /// sampler that asked for the cut (release_held_tail), after its
    /// snapshot is ordered — nothing flushes them opportunistically (that
    /// raced the sampler and let later output overtake the snapshot).
    pub fn append_output_under_commit(&self, data: &[u8]) {
        let plan = self.output_cut_plan(data);
        self.apply_output_cut(data, &plan);
    }

    /// Take the parked output (caller holds the commit lock; the V2
    /// worker re-feeds the unfed suffix and broadcasts the whole block
    /// once its transaction is fully ordered).
    pub(crate) fn take_held_under_commit(&self) -> HeldOutput {
        std::mem::take(&mut *self.held.lock().unwrap())
    }

    /// Record wire-side flush progress (caller holds the commit lock) —
    /// r5 R08: the cursor lives WITH the held buffer so it survives a
    /// flush handoff.
    pub(crate) fn set_held_wire_sent_under_commit(&self, sent: usize) {
        self.held.lock().unwrap().wire_sent = sent;
    }

    /// Peek the parked output (caller holds the commit lock).
    pub(crate) fn held_under_commit(&self) -> HeldOutput {
        (*self.held.lock().unwrap()).clone()
    }

    /// Shut the output gate (caller holds the commit lock): the worker's
    /// sampling commit calls this alongside staging BEGIN, so the
    /// fast path (no cut happened) gets the same no-interleaving
    /// guarantee as the cut path (R02).
    pub(crate) fn shut_gate_under_commit(&self) {
        *self.gate_since.lock().unwrap() = std::time::Instant::now();
        self.gate_epoch.fetch_add(1, Ordering::AcqRel);
        self.gated.store(true, Ordering::Release);
    }

    /// Open the output gate (caller holds the commit lock) — the flush's
    /// last step, or the reader's forced release.
    pub(crate) fn open_gate_under_commit(&self) {
        self.gated.store(false, Ordering::Release);
    }

    /// Is the output gate shut right now? (Reader loop parking check.)
    pub fn output_gated(&self) -> bool {
        self.gated.load(Ordering::Acquire)
    }

    /// When the current gate closed (r3 N02).
    pub fn gate_since(&self) -> std::time::Instant {
        *self.gate_since.lock().unwrap()
    }

    /// The current gate's ownership epoch (r4 F07) — releasers capture it
    /// before deciding and re-verify under the commit.
    pub fn gate_epoch_now(&self) -> u64 {
        self.gate_epoch.load(Ordering::Acquire)
    }

    /// Advance the F15 stream coordinates for one ring append. Caller
    /// holds the commit lock (every append funnel passes through here).
    fn advance_stream_counters(&self, len: usize) {
        use std::sync::atomic::Ordering;
        let fed = self.fed_bytes.fetch_add(len as u64, Ordering::Relaxed) + len as u64;
        self.commit_seq.fetch_add(1, Ordering::Relaxed);
        // Baseline anchor: the tracker's lineage generation is checked
        // AFTER the block that may have rolled it (RIS/new_baseline) —
        // block-granular, see the field docs.
        let generation = self.mode_tracker.lock().unwrap().baseline_generation();
        let last = self.last_baseline_gen.swap(generation, Ordering::Relaxed);
        if generation != last {
            self.baseline_offset.store(fed, Ordering::Relaxed);
        }
    }

    /// The V2 BEGIN coordinates (F15) — caller holds the commit lock, so
    /// the set describes exactly the bytes a same-commit sample sees.
    pub fn snapshot_v2_coords_under_commit(&self) -> SampleCoords {
        use std::sync::atomic::Ordering;
        SampleCoords {
            coverage_seq: self.commit_seq.load(Ordering::Relaxed),
            sample_offset: self.fed_bytes.load(Ordering::Relaxed),
            baseline_gen: self.mode_tracker.lock().unwrap().baseline_generation(),
            baseline_offset: self.baseline_offset.load(Ordering::Relaxed),
            geometry_seq: self.geometry_seq.load(Ordering::Relaxed),
        }
    }

    /// Rejoin RELEASED post-cut bytes into ring/vt/tracker WITHOUT the cut
    /// logic (the V2 worker's release path, F06): the tail begins at a
    /// safe boundary by construction, so it commits whole — running it
    /// through `apply_output_cut` would re-park everything in front of a
    /// later waiter (Safe{head:0}) and wedge the stream behind a snapshot
    /// nobody is taking.
    pub(crate) fn commit_released_tail_under_commit(&self, tail: &[u8]) {
        if tail.is_empty() {
            return;
        }
        self.mode_tracker.lock().unwrap().feed(tail);
        self.note_mouse_protocol_from_tracker();
        self.commit_bytes_tracker_skipped(tail);
    }

    /// ring + vt advance for bytes the tracker ALREADY consumed (the
    /// pre-cut head of a safe-point cut).
    fn commit_bytes_tracker_skipped(&self, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        // Last-page dirt: caller holds the commit lock; every byte path
        // (normal output, mode escapes, the released V2 tail) converges
        // here, so this is the one mutation mark for output.
        self.last_page.note_mutation_under_commit();
        self.buf.lock().unwrap().append(data);
        self.advance_stream_counters(data.len());
        let mut vt_guard = match self.vt.lock() {
            Ok(guard) => guard,
            Err(err) => {
                tracing::warn!("pty append_output: vt mutex poisoned; disabling parser");
                err.into_inner()
            }
        };
        let processed = match vt_guard.as_mut() {
            Some(vt) => catch_unwind(AssertUnwindSafe(|| vt.process(data))),
            None => {
                // The parser is already dead (a prior panic): re-replaying
                // the whole ring on EVERY append would be quadratic while
                // the poison window sits in it — only nudge the
                // safe-boundary restart, which is O(1) until the boundary
                // arrives.
                drop(vt_guard);
                self.try_install_empty_parser_at_boundary_under_commit();
                return;
            }
        };
        if let Err(payload) = processed {
            // The panic itself breaks the lineage even when healing
            // succeeds — the flag is sticky (G1) and holder-side
            // trusted_baseline degrades through it.
            self.parser_rebuilt.store(true, std::sync::atomic::Ordering::Relaxed);
            *vt_guard = None;
            drop(vt_guard);
            // as_ref: `payload` is Box<dyn Any + Send> — `&payload` would
            // be &Box<..> and the downcast below would miss (&str payloads
            // would log as `<non-string panic payload>`).
            self.log_parser_panic_forensics(payload.as_ref(), "pty append_output");
            self.restart_parser_after_panic_under_commit();
        }
    }

    /// Panic forensics (field repro 2026-11-06): the panic payload plus a
    /// hex tail of the raw ring — enough to replay the poison window
    /// offline. Bounded to the last 4 KiB; hex keeps control bytes
    /// log-safe. One line per panic event (they are rare by construction).
    fn log_parser_panic_forensics(
        &self,
        payload: &(dyn std::any::Any + Send),
        where_: &str,
    ) {
        let reason = payload
            .downcast_ref::<&str>()
            .map(|s| (*s).to_string())
            .or_else(|| payload.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "<non-string panic payload>".to_string());
        let tail = match self.buf.lock() {
            Ok(buf) => buf.snapshot(0),
            Err(err) => err.into_inner().snapshot(0),
        };
        let tail = &tail[tail.len().saturating_sub(4096)..];
        let hex: String = tail.iter().map(|b| format!("{b:02x}")).collect();
        tracing::warn!("{where_}: vt parser panicked: {reason}; raw tail hex: {hex}");
    }

    /// Self-heal right at the panic point (field repro 2026-11-06: a dead
    /// parser blinded the session until the next RESIZE — every V2
    /// snapshot failed until then). Caller holds the commit lock. Order:
    /// 1. replay the retained raw ring into a fresh parser — the ring
    ///    already holds every byte the dead parser missed (append runs
    ///    before parse), so this restores state whenever the ring has
    ///    already scrolled the poison window out;
    /// 2. if the replay panics on the same bytes, fall through to the
    ///    safe-boundary empty parser (see below).
    fn restart_parser_after_panic_under_commit(&self) {
        let Some((cols, rows)) = self.current_size() else {
            return;
        };
        let raw = match self.buf.lock() {
            Ok(buf) => buf.snapshot(0),
            Err(err) => err.into_inner().snapshot(0),
        };
        let mut vt_guard = match self.vt.lock() {
            Ok(guard) => guard,
            Err(err) => err.into_inner(),
        };
        if vt_guard.is_some() {
            return; // a concurrent path already healed
        }
        if let Some(parser) = self.rebuild_parser_from_raw(rows, cols, &raw) {
            *vt_guard = Some(parser);
            self.parser_rebuilt.store(true, std::sync::atomic::Ordering::Relaxed);
            tracing::warn!(
                "pty self-heal: vt parser rebuilt from the raw ring ({} bytes)",
                raw.len()
            );
            return;
        }
        drop(vt_guard);
        self.try_install_empty_parser_at_boundary_under_commit();
    }

    /// The retained bytes may start inside a fullscreen application, after
    /// the escape that entered its alternate buffer has been evicted.
    fn rebuild_parser_from_raw(&self, rows: u16, cols: u16, raw: &[u8]) -> Option<vt100::Parser> {
        let parser = parser_from_raw(rows, cols, raw, &[])?;
        if parser.screen().alternate_screen() {
            return Some(parser);
        }
        let prefix = {
            let tracker = self.mode_tracker.lock().unwrap();
            let (modes, axes, _) = tracker.state();
            if !axes.trusted || !modes.alt_buffer {
                return Some(parser);
            }
            modes.v2_prefix_bytes()
        };
        // Replay into the alternate buffer from the start. Switching after
        // replay would put an empty screen over the recovered cells.
        parser_from_raw(rows, cols, raw, &prefix)
            .filter(|rebuilt| rebuilt.screen().alternate_screen())
            .or(Some(parser))
    }

    /// The empty-parser restart, usable on its own from the dead-parser
    /// append path: install a fresh parser seeded with the tracker's V2
    /// mode prefix, but ONLY at a mode-safe boundary (Ground state +
    /// complete UTF-8) — installing mid-escape-sequence would desync mode
    /// state. The boundary moves forward with every append, so a death
    /// mid-sequence self-heals on the first output after the sequence
    /// closes. The prefix bytes feed ONLY the new parser — never the
    /// ring, the tracker, or the stream counters.
    fn try_install_empty_parser_at_boundary_under_commit(&self) {
        let Some((cols, rows)) = self.current_size() else {
            return;
        };
        let (at_boundary, prefix) = {
            let tracker = self.mode_tracker.lock().unwrap();
            (tracker.at_safe_boundary(), tracker.state().0.v2_prefix_bytes())
        };
        if !at_boundary {
            return;
        }
        let mut vt_guard = match self.vt.lock() {
            Ok(guard) => guard,
            Err(err) => err.into_inner(),
        };
        if vt_guard.is_some() {
            return;
        }
        let mut parser = vt100::Parser::new(rows, cols, VT_SCROLLBACK_ROWS);
        if catch_unwind(AssertUnwindSafe(|| parser.process(&prefix))).is_err() {
            // Even seeding panicked: leave it dead, the next append
            // retries (never a permanent no-op while the stream moves).
            return;
        }
        *vt_guard = Some(parser);
        self.parser_rebuilt.store(true, std::sync::atomic::Ordering::Relaxed);
        tracing::warn!(
            "pty self-heal: vt parser restarted empty at a safe boundary ({} prefix bytes)",
            prefix.len()
        );
    }

    fn snapshot_without_resize_heal(
        &self,
        max_bytes: usize,
        style_mode: crate::config::SnapshotStyleMode,
    ) -> Vec<u8> {
        // C1.1: the sampling pass runs under the commit lock — one append /
        // one sample / one resize at a time, in arrival order. The blank
        // resize-heal this feeds runs OUTSIDE (see `snapshot`), so its poll
        // loop re-enters here per probe without ever holding the lock
        // across the wait.
        let _commit = self.lock_commit();
        self.sample_under_commit(max_bytes, style_mode)
    }

    /// The sampling body proper. Caller MUST already hold the commit lock
    /// (`with_commit` / `lock_commit`) — shared by the heal path, the
    /// public snapshot, and [`snapshot_with_size`].
    /// The sampling body proper, plus the TRUNCATION TRUTH (r2 R14):
    /// `(bytes, truncated)` — the legacy callers drop the flag, the V2
    /// BEGIN's body_truncated carries it.
    pub fn sample_under_commit_with_truncation(
        &self,
        max_bytes: usize,
        style_mode: crate::config::SnapshotStyleMode,
    ) -> (Vec<u8>, bool) {
        // M5: one sampling implementation, two projections. The legacy
        // projection keeps the historical byte shape (normalized bytes
        // carry vt100's mode prefix attached; raw fallbacks carry it
        // re-attached inline).
        let (bytes, truncated, _normalized) =
            self.sample_inner_under_commit(max_bytes, style_mode, false);
        (bytes, truncated)
    }

    /// The legacy single-value form (drops the truncation flag).
    pub(crate) fn sample_under_commit(
        &self,
        max_bytes: usize,
        style_mode: crate::config::SnapshotStyleMode,
    ) -> Vec<u8> {
        self.sample_under_commit_with_truncation(max_bytes, style_mode)
            .0
    }

    /// The typed V2 sample (gitea#8 M5, round-1 P0-2 + round-2 N4): the
    /// result carries its CONTENT ORIGIN. The legacy `(Vec<u8>, bool)`
    /// return could not say whether the bytes were the normalized screen
    /// paint or a raw-ring fallback — and the emitter stamped every
    /// payload `kind=NORMALIZED` regardless. Per wire-spec §4 the raw
    /// path needs an empty prefix/continuation and preserved history
    /// order, which this batch does not implement, so a raw fallback
    /// (blank normalized screen with visible raw tail, empty paint, or a
    /// missing/panicked parser) reports `normalized=false` and the V2
    /// transaction FAILS — the legacy snapshot path covers the session.
    /// The normalized body is built WITHOUT the substrate mode prefix
    /// (r2 N1): the V2 prefix partition comes from the tracker's
    /// xterm-semantics mode end-state.
    pub fn sample_v2_typed_under_commit(
        &self,
        max_bytes: usize,
        style_mode: crate::config::SnapshotStyleMode,
    ) -> SnapshotV2Sampled {
        let (bytes, truncated, normalized) =
            self.sample_inner_under_commit(max_bytes, style_mode, true);
        if normalized {
            SnapshotV2Sampled::normalized(bytes, truncated)
        } else {
            SnapshotV2Sampled::raw_fallback()
        }
    }

    /// The single sampling implementation (M5). `v2`: the normalized
    /// body is built WITHOUT the substrate mode prefix (the V2 prefix
    /// partition comes from the tracker instead, r2 N1) and raw
    /// fallbacks report their origin instead of attaching the prefix —
    /// the caller decides what a raw origin means.
    fn sample_inner_under_commit(
        &self,
        max_bytes: usize,
        style_mode: crate::config::SnapshotStyleMode,
        v2: bool,
    ) -> (Vec<u8>, bool, bool) {
        let mut vt_guard = match self.vt.lock() {
            Ok(guard) => guard,
            Err(err) => {
                tracing::warn!("pty snapshot: vt mutex poisoned; trying contained parser");
                err.into_inner()
            }
        };
        // The resident parser is the only witness of the CURRENT mode state
        // (alternate buffer, mouse tracking, bracketed paste): the raw ring
        // buffer overwrites the original switch sequences within minutes on
        // a chatty session, so the LEGACY raw fallback below MUST re-attach
        // this prefix or the replayed xterm sits in the normal buffer and
        // fullscreen TUI touch scrolling silently breaks (while PgUp/PgDn,
        // a pure keyboard path, keeps working).
        let mode_prefix = match vt_guard.as_ref() {
            Some(vt) => catch_unwind(AssertUnwindSafe(|| {
                super::snapshot_mode_prefix(vt.screen())
            }))
            .unwrap_or_default(),
            None => Vec::new(),
        };
        let snapshot = match vt_guard.as_ref() {
            Some(vt) => match catch_unwind(AssertUnwindSafe(|| {
                super::normalized_vt_snapshot_with_truncation(
                    vt.screen(),
                    max_bytes,
                    style_mode,
                    !v2,
                )
            })) {
                Ok(snapshot) => Some(snapshot),
                Err(_) => {
                    tracing::warn!("pty snapshot: vt parser panicked; falling back to ring buffer");
                    *vt_guard = None;
                    None
                }
            },
            None => None,
        };
        match snapshot {
            Some((snapshot, truncated)) if !snapshot.is_empty() => {
                if normalized_snapshot_is_structurally_blank(&snapshot) {
                    let (raw, raw_truncated) =
                        self.buf.lock().unwrap().snapshot_with_truncation(max_bytes);
                    if raw_tail_has_visible_text_after_replay_anchor(&raw) {
                        if v2 {
                            // Raw fallback: no V2 delivery (wire §4 raw
                            // contract — empty prefix/continuation with
                            // preserved history order — is not implemented
                            // this batch; the legacy path covers it).
                            return (Vec::new(), false, false);
                        }
                        return (
                            super::attach_snapshot_mode_prefix(raw, &mode_prefix),
                            truncated || raw_truncated,
                            false,
                        );
                    }
                }
                (snapshot, truncated, true)
            }
            Some(_) | None => {
                if v2 {
                    return (Vec::new(), false, false);
                }
                let (raw, raw_truncated) =
                    self.buf.lock().unwrap().snapshot_with_truncation(max_bytes);
                (
                    super::attach_snapshot_mode_prefix(raw, &mode_prefix),
                    raw_truncated,
                    false,
                )
            }
        }
    }

    /// Baseline-lineage truth for the V2 axes (M5): false once the
    /// resident parser was ever rebuilt. Read under the commit lock —
    /// same order as the axes/sample reads.
    pub fn parser_lineage_broken_under_commit(&self) -> bool {
        self.parser_rebuilt.load(Ordering::Relaxed)
    }

    /// Snapshot V2 (gitea#8, M3): block until the tracker reaches a safe
    /// boundary, then run `f` under the commit lock AT that boundary.
    ///
    /// Fast path: the tracker is already safe (quiet session, or the last
    /// block ended clean) — `f` runs immediately. Slow path: register the
    /// safe-point request and wait (commit lock RELEASED, C1.1) for the
    /// output loop to cut a block at its first safe offset; the parked
    /// post-cut bytes ship AFTER the snapshot via `held_tail`. On timeout
    /// the wait is withdrawn and `Err(deadline)` returns — the caller
    /// ABORTS the transaction (C2.1: an unsafe boundary is a FAILED
    /// recovery, never an unsafe partial).
    pub fn snapshot_v2_at_safe_point<R>(
        &self,
        deadline: Duration,
        f: impl FnOnce(&Self) -> R,
    ) -> Result<R, SafePointDeadline> {
        let end = Instant::now() + deadline;
        loop {
            // Absolute deadline at EVERY entry (F07: a stale `reached`
            // must not extend the budget or spin past it).
            if Instant::now() >= end {
                let _commit = self.lock_commit();
                let mut sp = self.safe_point.state.lock().unwrap();
                sp.waiting = false;
                sp.reached = false;
                return Err(SafePointDeadline);
            }
            {
                let _commit = self.lock_commit();
                if self.mode_tracker.lock().unwrap().at_safe_boundary() {
                    // Consume any stale cut marker so the next waiter
                    // starts clean.
                    let mut sp = self.safe_point.state.lock().unwrap();
                    sp.reached = false;
                    sp.waiting = false;
                    return Ok(f(self));
                }
                self.safe_point.state.lock().unwrap().waiting = true;
            }
            // Slow path: predicate wait with the commit RELEASED (C1.1).
            // Lock order note: drop the sp guard BEFORE re-acquiring the
            // commit lock — the output loop takes commit → sp.
            // R17 (codex r2): check the predicate UNDER the guard BEFORE
            // sleeping — a notify that fired between the registration
            // commit and this wait is not remembered by the condvar, but
            // the reached FLAG is; without this check the sampler slept
            // out its whole budget despite an available boundary.
            {
                let wait = end.saturating_duration_since(Instant::now());
                let sp = self.safe_point.state.lock().unwrap();
                if !sp.reached {
                    let _ = self.safe_point.cond.wait_timeout(sp, wait);
                }
            };
            let _commit = self.lock_commit();
            let mut sp = self.safe_point.state.lock().unwrap();
            if sp.reached && self.mode_tracker.lock().unwrap().at_safe_boundary() {
                sp.waiting = false;
                sp.reached = false;
                return Ok(f(self));
            }
            // Spurious wake, a consumed boundary, or the deadline: ALWAYS
            // consume the marker (a stale `reached` used to spin the loop
            // past the deadline), then re-check the budget at the top.
            sp.reached = false;
        }
    }

    /// Tracker state for the V2 encoder's BEGIN axes (caller holds the
    /// commit lock — same point as the sampled bytes).
    pub fn snapshot_v2_axes_under_commit(
        &self,
    ) -> (
        crate::snapshot_v2_tracker::ModeState,
        crate::snapshot_v2_tracker::TrackerAxes,
        u64,
    ) {
        let tracker = self.mode_tracker.lock().unwrap();
        let (modes, axes, baseline) = tracker.state();
        let mut axes = *axes;
        // M5 substrate truth — same commit (the caller holds the commit
        // lock, and the vt parser has processed everything up to the safe
        // cut): deferred-wrap and the BS-at-edge divergence flag come from
        // the holder's own parser state, never from byte-stream inference.
        // The OR on the divergence flag keeps the tracker's value sticky;
        // the vt flag is itself sticky for the parser's lifetime. A missing
        // parser (rebuilt/panicked) leaves the tracker view untouched — the
        // baseline-lineage invalidation covers the trust question there.
        if let Some(vt) = self.vt.lock().unwrap().as_ref() {
            let screen = vt.screen();
            axes.wrap_pending = screen.wrap_pending();
            axes.cursor_edge_divergence |= screen.cursor_edge_divergence();
        }
        (*modes, axes, baseline)
    }

    /// Release any parked output NOW and open the gate (abort path: the
    /// transaction failed, the parked bytes simply rejoin the stream).
    /// Returns the UNFED SUFFIX (the fed head already joined the ring —
    /// re-feeding it would duplicate bytes; the whole-block broadcast is
    /// the flush's job, not this shortcut's).
    pub fn release_held_tail(&self) -> Vec<u8> {
        let _commit = self.lock_commit();
        self.open_gate_under_commit();
        let held = self.take_held_under_commit();
        held.block[held.fed_head..].to_vec()
    }

    /// C1.1 sampling entry (gitea#8 snapshot V2, M2): snapshot bytes AND
    /// geometry from the SAME commit — a concurrent append lands entirely
    /// before or after this pair, so the geometry always describes the
    /// exact screen the bytes render. This is the entry the V2 emitter
    /// samples through; the legacy `snapshot()` keeps its blank-heal
    /// behavior and is untouched.
    pub fn snapshot_with_size(
        &self,
        max_bytes: usize,
        style_mode: crate::config::SnapshotStyleMode,
    ) -> (Vec<u8>, (u16, u16)) {
        let _commit = self.lock_commit();
        let data = self.sample_under_commit(max_bytes, style_mode);
        // Same commit, same geometry reader as every other size report —
        // one poison/panic policy instead of two (codex round-2 open
        // question 2: the duplicated inline read had no catch_unwind and a
        // different poison fallback).
        let (cols, rows) = self.size_under_commit();
        (data, (cols, rows))
    }

    /// Geometry read for callers already inside `with_commit` — pairs with
    /// [`sample_under_commit`] so a holder sample reports bytes and size
    /// from the SAME commit (do_snapshot, codex M2 review F1).
    pub(crate) fn size_under_commit(&self) -> (u16, u16) {
        let mut vt_guard = match self.vt.lock() {
            Ok(guard) => guard,
            Err(err) => {
                tracing::warn!("pty size: vt mutex poisoned; returning zero");
                err.into_inner()
            }
        };
        let size = match vt_guard.as_ref() {
            Some(vt) => catch_unwind(AssertUnwindSafe(|| vt.screen().size())),
            None => return (0, 0),
        };
        match size {
            Ok((rows, cols)) => (cols, rows),
            Err(_) => {
                tracing::warn!("pty size: vt parser panicked; returning zero");
                *vt_guard = None;
                (0, 0)
            }
        }
    }

    /// Terminal-mode end-state for the snapshot trailing confirmation
    /// (issue #8 fix). Sampled under the SAME commit as the snapshot bytes
    /// so the receiver can verify its post-replay buffer/mouse state —
    /// the tracker is fed every output byte, so it still knows the modes
    /// after the ring has overwritten the original switch sequences.
    /// Mixed sources, each semantically correct for its consumer:
    /// - MOUSE comes from the XTERM-SEMANTICS tracker — vt100 clears only
    ///   the matching mouse-protocol member on reset (`?1000h ?1002l`
    ///   leaves vt100 reporting VT200 while xterm holds NONE) and never
    ///   learned ?1016; reporting vt100's view would make the receiver
    ///   re-arm modes xterm dropped (codex round-1 P2).
    /// - ACTIVE BUFFER comes from vt100's screen — the same parser that
    ///   PAINTS the legacy snapshot and emits its mode prefix. The tracker
    ///   also honors the legacy ?1047 switch, vt100 does not: with
    ///   tracker-sourced alt a ?1047 TUI would paint into the normal
    ///   buffer while the confirmation says alternate, and the receiver's
    ///   post-drain ?1049h would flip to an EMPTY buffer (codex round-2
    ///   P1, verified against a real xterm). Reporting vt100's view keeps
    ///   the paint, the prefix and the report in one semantic world; the
    ///   V2 path (which owns its own paint/prefix partition) keeps using
    ///   the tracker end-to-end.
    pub(crate) fn snapshot_modes_under_commit(
        &self,
    ) -> Option<omt_common::message::SnapshotModesInfo> {
        let mouse = {
            let tracker = match self.mode_tracker.lock() {
                Ok(guard) => guard,
                Err(err) => {
                    tracing::warn!("pty modes: tracker mutex poisoned; reporting none");
                    err.into_inner()
                }
            };
            let (mode_state, _, _) = tracker.state();
            mode_state.mouse_wire_codes()
        };
        let active_buffer = {
            let mut vt_guard = match self.vt.lock() {
                Ok(guard) => guard,
                Err(err) => {
                    tracing::warn!("pty modes: vt mutex poisoned; reporting none");
                    err.into_inner()
                }
            };
            let painted = catch_unwind(AssertUnwindSafe(|| {
                vt_guard.as_ref().map(|vt| vt.screen().alternate_screen())
            }));
            match painted {
                Ok(Some(alt)) => {
                    if alt {
                        2
                    } else {
                        1
                    }
                }
                Ok(None) => return None,
                Err(_) => {
                    tracing::warn!("pty modes: vt parser panicked; reporting none");
                    *vt_guard = None;
                    return None;
                }
            }
        };
        Some(omt_common::message::SnapshotModesInfo {
            active_buffer,
            mouse_protocol: mouse.0,
            mouse_encoding: mouse.1,
        })
    }

    /// The blank-heal admission check for `do_snapshot`'s in-commit
    /// NeedsHeal decision — PURE (does not consume the cooldown). The heal
    /// itself consumes exactly once via
    /// [`PtySession::run_blank_heal_side_effects`] (codex M2 review F11:
    /// consuming here made the real heal always see the cooldown shut).
    pub(crate) fn blank_heal_allowed(&self) -> bool {
        self.blank_snapshot_resize_heal_eligible()
    }

    /// The blank-heal SIDE EFFECTS — probe resize + redraw poll — with no
    /// commit lock held (its 300ms poll must not stall the output loop).
    /// Consumes the cooldown admission exactly ONCE (the in-commit check
    /// that led here was pure). Returns `Some(bytes)` only when a test hook
    /// supplied the healed snapshot to ship verbatim; the REAL path returns
    /// `None` (redraw detected or not) and the caller re-samples under its
    /// own single commit either way.
    pub(crate) fn run_blank_heal_side_effects(
        &self,
        max_bytes: usize,
        style_mode: crate::config::SnapshotStyleMode,
    ) -> Option<Vec<u8>> {
        if !self.blank_snapshot_resize_heal_allowed() {
            return None;
        }
        #[cfg(test)]
        if let Some(hook) = *BLANK_SNAPSHOT_RESIZE_HEAL_HOOK
            .lock()
            .expect("lock blank snapshot resize heal hook")
        {
            return hook(self, max_bytes, style_mode);
        }
        let (cols, rows) = self.current_size()?;
        let (probe_cols, probe_rows) = Self::resize_heal_probe_size(cols, rows)?;
        if self.resize(probe_cols, probe_rows).is_err() || self.resize(cols, rows).is_err() {
            return None;
        }
        let deadline = Instant::now() + BLANK_SNAPSHOT_RESIZE_HEAL_WAIT;
        loop {
            std::thread::sleep(BLANK_SNAPSHOT_RESIZE_HEAL_POLL);
            let healed = self.snapshot_without_resize_heal(max_bytes, style_mode);
            if !healed.is_empty() && !normalized_snapshot_is_structurally_blank(&healed) {
                return None; // redrew — the caller's fresh commit samples it
            }
            if Instant::now() >= deadline {
                return None;
            }
        }
    }

    fn try_blank_snapshot_resize_heal(
        &self,
        max_bytes: usize,
        style_mode: crate::config::SnapshotStyleMode,
    ) -> Option<Vec<u8>> {
        if !self.blank_snapshot_resize_heal_allowed() {
            return None;
        }
        #[cfg(test)]
        if let Some(hook) = *BLANK_SNAPSHOT_RESIZE_HEAL_HOOK
            .lock()
            .expect("lock blank snapshot resize heal hook")
        {
            return hook(self, max_bytes, style_mode);
        }
        let (cols, rows) = self.current_size()?;
        let (probe_cols, probe_rows) = Self::resize_heal_probe_size(cols, rows)?;
        self.resize(probe_cols, probe_rows).ok()?;
        self.resize(cols, rows).ok()?;

        let deadline = Instant::now() + BLANK_SNAPSHOT_RESIZE_HEAL_WAIT;
        loop {
            std::thread::sleep(BLANK_SNAPSHOT_RESIZE_HEAL_POLL);
            let healed = self.snapshot_without_resize_heal(max_bytes, style_mode);
            if !healed.is_empty() && !normalized_snapshot_is_structurally_blank(&healed) {
                return Some(healed);
            }
            if Instant::now() >= deadline {
                return None;
            }
        }
    }

    /// Get a snapshot of the output buffer.
    pub fn snapshot(
        &self,
        max_bytes: usize,
        style_mode: crate::config::SnapshotStyleMode,
    ) -> Vec<u8> {
        let snapshot = self.snapshot_without_resize_heal(max_bytes, style_mode);
        if snapshot.is_empty() || !normalized_snapshot_is_structurally_blank(&snapshot) {
            return snapshot;
        }
        match self.try_blank_snapshot_resize_heal(max_bytes, style_mode) {
            Some(healed) => healed,
            None => snapshot,
        }
    }

    /// Get the current cursor position (0-indexed row, col) from the virtual terminal.
    pub fn cursor_position(&self) -> (u16, u16) {
        // C1.1: same commit order as sampling — the cursor a snapshot reports
        // and the cursor this returns must agree for the same commit.
        let _commit = self.lock_commit();
        let mut vt_guard = match self.vt.lock() {
            Ok(guard) => guard,
            Err(err) => {
                tracing::warn!("pty cursor_position: vt mutex poisoned; returning origin");
                err.into_inner()
            }
        };
        let position = match vt_guard.as_ref() {
            Some(vt) => catch_unwind(AssertUnwindSafe(|| vt.screen().cursor_position())),
            None => return (0, 0),
        };
        match position {
            Ok(position) => position,
            Err(_) => {
                tracing::warn!("pty cursor_position: vt parser panicked; returning origin");
                *vt_guard = None;
                (0, 0)
            }
        }
    }

    /// Current terminal geometry (cols, rows) from the virtual terminal —
    /// the same screen `snapshot()` renders from, so a snapshot and its
    /// reported geometry always agree. (0, 0) when the vt is unavailable;
    /// holders forward that as "no geometry" (see do_snapshot).
    pub fn size(&self) -> (u16, u16) {
        // C1.1: geometry read rides the commit order so a reported size
        // always matches the sample taken next to it.
        let _commit = self.lock_commit();
        self.size_under_commit()
    }

    /// Slave-side tty path of this PTY (e.g. `/dev/pts/7`), reported in
    /// detail listings so `omtc attach` can refuse attaching the terminal
    /// it is itself running in. Empty when ptsname fails (fd raced/closed).
    pub fn pty_name(&self) -> String {
        let mut buf = [0u8; 96];
        let ptr = buf.as_mut_ptr().cast();
        if unsafe { ptsname_r(self.master_fd, ptr, buf.len()) } != 0 {
            return String::new();
        }
        unsafe { std::ffi::CStr::from_ptr(ptr) }
            .to_string_lossy()
            .into_owned()
    }

    /// Plain-text preview of the visible screen for session listings.
    /// Empty when the vt parser is disabled (panicked) — never falls back to
    /// raw ring bytes. C1.1 (codex round-2 open question 1): runs under the
    /// commit lock — its panic branch sets the parser to None, and doing
    /// that outside the commit order could wedge a sample's bytes with a
    /// (0,0) geometry read taken in the same commit.
    pub fn text_preview(&self) -> String {
        self.with_commit(|s| s.text_preview_under_commit())
    }

    fn text_preview_under_commit(&self) -> String {
        let mut vt_guard = match self.vt.lock() {
            Ok(guard) => guard,
            Err(err) => {
                tracing::warn!("pty text_preview: vt mutex poisoned; returning empty");
                err.into_inner()
            }
        };
        match vt_guard.as_ref() {
            Some(vt) => {
                match catch_unwind(AssertUnwindSafe(|| super::screen_text_preview(vt.screen()))) {
                    Ok(preview) => preview,
                    Err(payload) => {
                        // Same self-heal as the append path (2026-11-06):
                        // forensics + restart instead of a permanent None.
                        self.parser_rebuilt
                            .store(true, std::sync::atomic::Ordering::Relaxed);
                        *vt_guard = None;
                        drop(vt_guard);
                        self.log_parser_panic_forensics(payload.as_ref(), "pty text_preview");
                        self.restart_parser_after_panic_under_commit();
                        String::new()
                    }
                }
            }
            None => String::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pty::normalized_vt_snapshot;
    use std::os::fd::{FromRawFd, IntoRawFd};

    /// Issue #8 fix: the snapshot trailing confirmation reports the
    /// tracker's mode end-state. A fullscreen TUI that armed alt-buffer +
    /// SGR drag-tracking must map onto the wire enums (2/3/1); a plain
    /// shell maps onto all-defaults (1/0/0).
    #[test]
    fn snapshot_modes_report_the_parser_end_state() {
        let s = make_test_session();
        assert_eq!(
            s.snapshot_modes_under_commit(),
            Some(omt_common::message::SnapshotModesInfo {
                active_buffer: 1,
                mouse_protocol: 0,
                mouse_encoding: 0,
            }),
            "a fresh shell is normal-buffer with no mouse reporting"
        );
        s.append_output(b"\x1b[?1049h\x1b[?1002h\x1b[?1006h");
        assert_eq!(
            s.snapshot_modes_under_commit(),
            Some(omt_common::message::SnapshotModesInfo {
                active_buffer: 2,
                mouse_protocol: 3,
                mouse_encoding: 1,
            }),
            "alt buffer + DRAG protocol + SGR encoding map onto 2/3/1"
        );
        s.append_output(b"\x1b[?1049l\x1b[?1002l");
        assert_eq!(
            s.snapshot_modes_under_commit().map(|m| (m.active_buffer, m.mouse_protocol)),
            Some((1, 0)),
            "leaving the TUI restores normal-buffer defaults"
        );
    }

    /// Codex review P2 (verified against a real xterm): `?1000h ?1002l`
    /// leaves vt100 reporting VT200 (it clears only the matching member)
    /// while xterm holds NONE — the report must follow the XTERM
    /// semantics, or the receiver's convergence would re-arm a mode
    /// xterm dropped.
    #[test]
    fn snapshot_modes_follow_xterm_family_reset_semantics() {
        let s = make_test_session();
        s.append_output(b"\x1b[?1000h");
        assert_eq!(
            s.snapshot_modes_under_commit().map(|m| m.mouse_protocol),
            Some(2),
            "?1000h alone arms VT200"
        );
        s.append_output(b"\x1b[?1002l");
        assert_eq!(
            s.snapshot_modes_under_commit().map(|m| m.mouse_protocol),
            Some(0),
            "a reset of ANY exclusive-family member clears the family in xterm (not just the matching one)"
        );
    }

    /// Codex round-2 P1 (verified against a real xterm): the legacy
    /// ?1047 alt-screen switch is painted by vt100 as the NORMAL buffer —
    /// the buffer report must follow the painter (vt100), or the
    /// receiver's post-drain ?1049h would flip to a buffer that was never
    /// painted. The mouse fields keep the tracker source.
    #[test]
    fn snapshot_modes_alt_buffer_follows_the_painter() {
        let s = make_test_session();
        s.append_output(b"\x1b[?1047h\x1b[?1002h");
        let modes = s.snapshot_modes_under_commit();
        assert_eq!(
            modes.as_ref().map(|m| (m.active_buffer, m.mouse_protocol)),
            Some((1, 3)),
            "?1047 paints into the normal buffer (vt100 semantics) while the mouse still arms DRAG (tracker semantics)"
        );
        s.append_output(b"\x1b[?1049h");
        assert_eq!(
            s.snapshot_modes_under_commit().map(|m| m.active_buffer),
            Some(2),
            "?1049 flips the painter to the alternate buffer"
        );
    }

    /// F05 (codex M3 review): a lone ESC appended through the plain path
    /// must leave the tracker mid-escape — the double-feed regression used
    /// to process it twice and report Ground (an unsafe cut point).
    #[test]
    fn f05_plain_append_feeds_the_tracker_exactly_once() {
        let s = make_test_session();
        s.append_output(b"\x1b");
        assert!(
            !s.mode_tracker.lock().unwrap().at_safe_boundary(),
            "a lone ESC must keep the tracker unsafe"
        );
    }

    /// F06 (codex M3 review): parked post-cut bytes stay parked until the
    /// SAMPLER releases them — the read loop's next append must not flush
    /// them (that raced the snapshot and let later output overtake it).
    #[test]
    fn f06_held_tail_waits_for_the_sampler() {
        let s = make_test_session();
        s.append_output(b"\x1b[31"); // open CSI
        // A waiting sampler cuts the next block after the closing 'm'.
        {
            let _commit = s.lock_commit_for_test();
            s.safe_point.state.lock().unwrap().waiting = true;
        }
        s.with_commit(|sess| sess.append_output_under_commit(b"mXY"));
        // XY is parked; the gate is shut, so a further ordinary append
        // parks too (r2: the reader stops staging while gated).
        s.append_output(b"Z");
        let ring = s.buf.lock().unwrap().snapshot(4096);
        assert!(
            ring.ends_with(b"m"),
            "tail stays parked: {:?}",
            String::from_utf8_lossy(&ring)
        );
        let held = s.held_under_commit();
        assert_eq!(
            held.block.as_slice(),
            b"mXYZ",
            "the cut block parks WHOLE (wire-side debt); later blocks append"
        );
        assert_eq!(held.fed_head, 1, "the 'm' head already joined the ring");
        // The gate is shut (R05): even with a NON-EMPTY-vs-empty check
        // gone, the next block cannot pass the cut.
        assert!(s.output_gated());
        // The sampler releases explicitly — the UNFED suffix (m already
        // fed; the flush owns the whole-block broadcast).
        let tail = s.release_held_tail();
        assert_eq!(tail, b"XYZ");
        assert!(!s.output_gated(), "release reopens the gate");
        s.append_output(&tail);
        let ring = s.buf.lock().unwrap().snapshot(4096);
        assert!(ring.ends_with(b"mXYZ"), "released tail rejoins in order");
    }

    /// F06 (codex M3 review): the RELEASE path commits the parked tail
    /// WHOLE even while another sampler waits — running it through the cut
    /// logic would re-park everything (Safe{head:0}) and wedge the stream
    /// behind a snapshot nobody is taking.
    #[test]
    fn f06_released_tail_commits_whole_even_with_a_new_waiter() {
        let s = make_test_session();
        s.append_output(b"\x1b[31"); // open CSI
        {
            let _commit = s.lock_commit_for_test();
            s.safe_point.state.lock().unwrap().waiting = true;
        }
        s.with_commit(|sess| sess.append_output_under_commit(b"mXY"));
        let held = s.held_under_commit();
        assert_eq!(held.block.as_slice(), b"mXY");
        assert_eq!(held.fed_head, 1);
        // A SECOND sampler registers a wait BEFORE the release lands.
        {
            let _commit = s.lock_commit_for_test();
            s.safe_point.state.lock().unwrap().waiting = true;
        }
        s.with_commit(|sess| {
            let held = sess.take_held_under_commit();
            sess.commit_released_tail_under_commit(&held.block[held.fed_head..]);
            sess.open_gate_under_commit();
        });
        let ring = s.buf.lock().unwrap().snapshot(4096);
        assert!(
            ring.ends_with(b"mXY"),
            "released tail joins the ring whole: {:?}",
            String::from_utf8_lossy(&ring)
        );
        assert!(s.held_under_commit().block.is_empty(), "no re-park");
    }

    /// F07 (codex M3 review): a stale `reached` marker must not spin the
    /// wait past the deadline. r2 R18: the stale marker is MANUFACTURED —
    /// a cut really happened (reached=true), then the boundary moved past
    /// before this sampler looked (the plain-timeout version tested
    /// nothing about staleness).
    #[test]
    fn f07_stale_reached_cannot_extend_the_deadline() {
        let s = make_test_session();
        s.append_output(b"\x1b[31"); // open CSI: not safe
        {
            let _commit = s.lock_commit_for_test();
            s.safe_point.state.lock().unwrap().waiting = true;
        }
        // The cut: 'm' closes the CSI, reached=true parks the (empty) tail,
        // and the gate shuts.
        s.with_commit(|sess| sess.append_output_under_commit(b"m"));
        // The boundary moves PAST the cut before the sampler wakes (r2:
        // bytes arriving under the gate park — so push the TRACKER the
        // way a post-release reopen would: a fresh open sequence).
        s.mode_tracker.lock().unwrap().feed(b"\x1b[");
        let started = std::time::Instant::now();
        let verdict = s.snapshot_v2_at_safe_point(Duration::from_millis(30), |_| ());
        assert!(verdict.is_err(), "the stale marker cannot satisfy the wait");
        // R17's predicate check: the reached flag is seen BEFORE sleeping,
        // so the failure is immediate — not even the 30ms budget burns.
        assert!(
            started.elapsed() < Duration::from_millis(50),
            "stale reached must fail fast, took {:?}",
            started.elapsed()
        );
    }

    /// C2.1 fast path: a quiet session (tracker already at a boundary)
    /// samples immediately in the same commit that checked.
    #[test]
    fn v2_safe_point_fast_path_samples_immediately() {
        let s = make_test_session();
        let ran = s.snapshot_v2_at_safe_point(Duration::from_millis(50), |_| 42);
        assert_eq!(ran.expect("quiet session is immediately safe"), 42);
    }

    /// C2.1 slow path: an open sequence holds the sampler until the
    /// closing bytes arrive; the block is CUT at the first safe offset —
    /// the head joins the picture, the tail parks in held_tail and only
    /// rejoins the ring afterwards (C0 same-point sampling).
    #[test]
    fn v2_safe_point_cuts_the_block_and_holds_the_tail() {
        let s = Arc::new(make_test_session());
        // An open CSI: the tracker is mid-sequence, not safe.
        s.append_output(b"\x1b[?1");
        // Sampler thread: waits for the boundary, then samples the ring.
        let sampler_session = Arc::clone(&s);
        let sampler = std::thread::spawn(move || {
            sampler_session.snapshot_v2_at_safe_point(Duration::from_secs(5), |sess| {
                sess.buf.lock().unwrap().snapshot(4096).len()
            })
        });
        // Give the sampler a moment to register the wait.
        std::thread::sleep(Duration::from_millis(50));
        // The output loop delivers the closing byte plus trailing text:
        // the read path cuts at the first safe offset (after 'h').
        s.with_commit(|sess| sess.append_output_under_commit(b"hXY"));
        let ring_at_cut = sampler
            .join()
            .expect("sampler thread")
            .expect("safe point reached");
        // The sampled picture saw "ESC[?1h" (5 bytes) but NOT "XY" — the
        // tail parked, and rejoins only afterwards.
        assert_eq!(ring_at_cut, 5, "head=the closed sequence, tail=XY parked");
        // Releasing the tail puts XY back into the stream (read loop's
        // next iteration).
        let tail = s.release_held_tail();
        assert_eq!(tail, b"XY");
        s.with_commit(|sess| sess.append_output_under_commit(&tail));
        assert_eq!(s.buf.lock().unwrap().snapshot(4096).len(), 7);
    }

    #[test]
    fn v2_safe_point_timeout_withdraws_and_tail_rejoins() {
        let s = make_test_session();
        s.append_output(b"\x1b["); // open escape, never closed
        let err = s.snapshot_v2_at_safe_point(Duration::from_millis(80), |_| ());
        assert!(err.is_err(), "no boundary within the deadline");
        // The wait is withdrawn: ordinary appends no longer cut.
        s.append_output(b"abc");
        assert_eq!(s.buf.lock().unwrap().snapshot(4096).len(), 5);
        assert!(s.held_under_commit().block.is_empty());
    }

    /// Equivalence: a block split by a cut and re-fed after the snapshot
    /// leaves the tracker in the SAME mode end-state as a one-shot feed.
    #[test]
    fn v2_cut_and_refeed_is_mode_equivalent_to_one_shot() {
        let seq: &[&[u8]] = &[
            b"\x1b[?1002h",
            b"hello ",
            b"\x1b[?1049h",
            b"\x1b]0;title\x07",
            b"\x1b[31;1m",
            b"red\x1b[0m",
            b"\r\n",
        ];
        // One-shot reference.
        let mut one_shot = crate::snapshot_v2_tracker::ModeTracker::new();
        for block in seq {
            one_shot.feed(block);
        }
        // Cut path (r2 R18: the REAL one — a waiter is registered before
        // each block, so the block is CUT and its tail parks; the release
        // rejoins it before the next block, exactly like the reader plus
        // the V2 worker's flush).
        let s = make_test_session();
        for block in seq {
            {
                let _commit = s.lock_commit_for_test();
                s.safe_point.state.lock().unwrap().waiting = true;
            }
            s.append_output(block);
            let held = s.release_held_tail();
            if !held.is_empty() {
                s.append_output(&held);
            }
        }
        let (modes_cut, axes_cut, _) = s.snapshot_v2_axes_under_commit();
        let (modes_ref, axes_ref, _) = one_shot.state();
        assert_eq!(modes_cut, *modes_ref);
        assert_eq!(axes_cut.screen_poisoned, axes_ref.screen_poisoned);
        assert_eq!(axes_cut.trusted, axes_ref.trusted);
    }

    /// r2 R14/R18: the F15 coordinates come from the session's REAL
    /// counters (a resize is a coverage commit; the byte offset counts
    /// what actually joined the ring) and the truncation flag from the
    /// REAL trimmer — a body trimmed to whole rows ends up SHORTER than
    /// the budget, the old length-guess called that untruncated.
    #[test]
    fn r14_coords_and_truncation_come_from_the_real_paths() {
        let (s, _slave) = make_pty_test_session(80, 24);
        s.append_output(b"first-line\r\nsecond-line\r\n");
        s.with_commit(|sess| sess.resize_under_commit(100, 30).expect("resize"));
        s.append_output(b"third\r\n");
        let coords = s.snapshot_v2_coords_under_commit();
        assert_eq!(coords.sample_offset, 32, "both blocks joined the ring");
        assert_eq!(coords.geometry_seq, 1, "one applied resize");
        assert_eq!(coords.coverage_seq, 3, "two appends + the resize commit");
        // Truncation truth: a multi-row body under a tight budget gets
        // rows trimmed (ending SHORTER than the budget) — still true.
        let (bytes, truncated) = s.with_commit(|sess| {
            sess.sample_under_commit_with_truncation(24, crate::config::SnapshotStyleMode::Visible)
        });
        assert!(
            truncated,
            "rows were dropped (len {} < budget)",
            bytes.len()
        );
        // No budget: never truncated.
        let (_, truncated) = s.with_commit(|sess| {
            sess.sample_under_commit_with_truncation(0, crate::config::SnapshotStyleMode::Visible)
        });
        assert!(!truncated);
    }

    #[test]
    fn v2_resize_updates_tracker_geometry() {
        let (s, _master) = make_pty_test_session(80, 24);
        s.with_commit(|sess| sess.resize_under_commit(100, 30).expect("resize"));
        let held = s.release_held_tail();
        let _ = held;
        // 1;30 is the default region at 30 rows — non-default axis stays
        // off; a region above 30 rows is non-default.
        s.append_output(b"\x1b[1;30r");
        let (modes, axes, _) = s.snapshot_v2_axes_under_commit();
        let _ = modes;
        assert!(
            !axes.non_default_scroll_region,
            "1;30 is default at 30 rows"
        );
    }

    #[test]
    fn utf8_locale_override_reports_a_usable_locale() {
        // On a healthy host this is None (LC_CTYPE already resolves to a
        // UTF-8 codeset); on a broken host it must be one of the built-in
        // candidates that setlocale actually accepted. Either way the value
        // is safe to hand to Command::env("LANG", ...).
        match super::super::utf8_locale_override() {
            None => {}
            Some(locale) => assert!(locale == "C.UTF-8" || locale == "C.utf8"),
        }
    }

    fn make_test_session() -> PtySession {
        let master_fd = std::fs::File::open("/dev/null")
            .expect("open /dev/null")
            .into_raw_fd();
        PtySession {
            id: "sid-test".into(),
            cmd_name: "test".into(),
            master_fd,
            closed: AtomicBool::new(false),
            child: Mutex::new(None),
            child_pid: 0,
            running: Arc::new(AtomicBool::new(true)),
            buf: Mutex::new(RingBuffer::new(1024)),
            vt: Mutex::new(Some(vt100::Parser::new(24, 80, VT_SCROLLBACK_ROWS))),
            last_blank_snapshot_resize_heal: Mutex::new(None),
            commit: Mutex::new(()),
            mode_tracker: Mutex::new(tracker_with_geometry(24)),
            mouse_off_at_ms: AtomicU64::new(u64::MAX),
            mouse_tracking_on: AtomicBool::new(false),
            mouse_transitions_seen: AtomicU64::new(0),
            parser_rebuilt: std::sync::atomic::AtomicBool::new(false),
            safe_point: Default::default(),
            held: Mutex::new(HeldOutput::default()),
            gated: AtomicBool::new(false),
            gate_since: std::sync::Mutex::new(std::time::Instant::now()),
            gate_epoch: std::sync::atomic::AtomicU64::new(0),
            commit_seq: std::sync::atomic::AtomicU64::new(0),
            fed_bytes: std::sync::atomic::AtomicU64::new(0),
            geometry_seq: std::sync::atomic::AtomicU64::new(0),
            baseline_offset: std::sync::atomic::AtomicU64::new(0),
            last_baseline_gen: std::sync::atomic::AtomicU64::new(0),
            last_page: Default::default(),
        }
    }

    /// M5 code-review P0-1: the codex counterexample — a 5-col session
    /// that prints to the edge then TABs. The substrate records the
    /// deferred-position divergence, the axes carry it, and the encoded
    /// BEGIN refuses full (a cursor-replay built from vt100's position
    /// would land the next glyph on a different row than a live xterm).
    #[test]
    fn m5_tab_from_deferred_edge_reaches_the_encoded_begin() {
        let (session, _slave) = make_pty_test_session(5, 4);
        session.append_output(b"ABCDE\t");
        let (_modes, axes, _) = session.snapshot_v2_axes_under_commit();
        assert!(
            axes.cursor_edge_divergence,
            "TAB from the deferred position recorded by the substrate"
        );
        // And the same truth flows into the encoded BEGIN's mirrored
        // poisoned axis (the receiver's contradiction check reads THAT).
        let identity = crate::snapshot_v2_emitter::demo_identity("s-tab");
        let sampled = session.with_commit(|s| {
            s.sample_v2_typed_under_commit(64 * 1024, crate::config::SnapshotStyleMode::Visible)
        });
        assert!(sampled.normalized, "the parser is alive — normalized");
        let encoded = crate::snapshot_v2_emitter::encode_partial_with_axes(
            identity,
            (sampled.body, (5, 4)),
            &crate::snapshot_v2_emitter::EncoderAxes {
                modes: Default::default(),
                tracker: axes,
                safe: true,
                coords: Default::default(),
                body_truncated: false,
                normalized: true,
                trusted_baseline: true,
            },
        )
        .expect("encodes");
        match &encoded.frames[0].payload {
            Some(omt_common::proto::v3::snapshot_frame_v2::Payload::Begin(b)) => {
                assert!(!b.full_eligible, "divergence history bars full");
                assert!(
                    b.screen_poisoned,
                    "the sticky history rides the wire's mirrored poisoned axis"
                );
                assert!(
                    b.partial_reason
                        .contains(&"cursor-edge-divergence".to_string())
                );
            }
            _ => panic!("begin frame"),
        }
    }

    /// M5 (r1 P0-2 + r2 N4): a missing/panicked parser makes the TYPED
    /// sample report a raw fallback — the V2 transaction fails on it —
    /// while the LEGACY projection keeps delivering ring bytes.
    #[test]
    fn m5_typed_sample_reports_raw_fallback_when_parser_is_gone() {
        let (session, _slave) = make_pty_test_session(20, 5);
        // append_output takes the commit lock itself — do NOT hold one.
        session.append_output(b"hello");
        *session.vt.lock().unwrap() = None;
        let _commit = session.lock_commit();
        let typed = session
            .sample_v2_typed_under_commit(64 * 1024, crate::config::SnapshotStyleMode::Visible);
        assert!(!typed.normalized, "no parser — raw fallback origin");
        let (legacy_bytes, _) = session.sample_under_commit_with_truncation(
            64 * 1024,
            crate::config::SnapshotStyleMode::Visible,
        );
        assert!(
            legacy_bytes.windows(5).any(|w| w == b"hello"),
            "legacy projection still replays the ring"
        );
    }

    /// M5 (r1 P1-6): rebuilding the parser from the residual ring breaks
    /// the baseline lineage for the session's remaining life; a
    /// continuously-running parser never flags (ring eviction alone is
    /// NOT a lineage break — decision-tables :43).
    #[test]
    fn m5_parser_rebuild_breaks_lineage_permanently() {
        let (session, _slave) = make_pty_test_session(20, 5);
        session.append_output(b"x");
        assert!(!session.parser_lineage_broken_under_commit());
        *session.vt.lock().unwrap() = None;
        // The resize path rebuilds from the residual ring (the same
        // production path a panic recovery takes).
        session.resize(30, 6).expect("resize rebuilds");
        assert!(
            session.parser_lineage_broken_under_commit(),
            "rebuild recorded"
        );
        // ... and it stays broken: more output, more time, still broken.
        session.append_output(b"y");
        assert!(session.parser_lineage_broken_under_commit());
    }

    /// 2026-11-06 self-heal (panic-at-the-append path): with a healthy
    /// retained ring, the restart helper replays it and restores the
    /// screen — the session no longer waits for the next resize.
    #[test]
    fn parser_self_heal_replays_the_ring_at_panic_time() {
        let (session, _slave) = make_pty_test_session(20, 5);
        session.append_output(b"hello world");
        // Simulate the panic aftermath with a poison-free ring.
        *session.vt.lock().unwrap() = None;
        session.with_commit(|s| s.restart_parser_after_panic_under_commit());
        assert!(
            session.vt.lock().unwrap().is_some(),
            "rebuilt from the raw ring"
        );
        let preview = session.with_commit(|s| s.text_preview_under_commit());
        assert!(preview.contains("hello world"), "screen restored: {preview:?}");
        assert!(session.parser_lineage_broken_under_commit());
    }

    #[test]
    fn parser_rebuild_keeps_fullscreen_cells_after_mode_switches_are_evicted() {
        for resize in [false, true] {
            let (session, _slave) = make_pty_test_session(40, 10);
            session.append_output(b"shell\x1b[?1049h\x1b[?1003h\x1b[?1006h");
            session.append_output(&[b' '; 1024]);
            session.append_output(b"\x1b[2J\x1b[HCodex transcript");
            *session.vt.lock().unwrap() = None;
            if resize {
                session.resize(41, 10).expect("resize rebuilds the parser");
            } else {
                session.with_commit(|s| s.restart_parser_after_panic_under_commit());
            }

            let (snapshot, modes) = session.with_commit(|s| {
                (
                    s.sample_under_commit(0, crate::config::SnapshotStyleMode::Visible),
                    s.snapshot_modes_under_commit().expect("restored modes"),
                )
            });
            assert_eq!(
                (
                    modes.active_buffer,
                    modes.mouse_protocol,
                    modes.mouse_encoding
                ),
                (2, 4, 1)
            );
            assert!(snapshot.starts_with(b"\x1b[?1049h"));
            assert!(String::from_utf8_lossy(&snapshot).contains("Codex transcript"));

            session.append_output(b"\x1b[?1003l\x1b[?1049l\x1b[Hshell prompt");
            let preview = session.with_commit(|s| s.text_preview_under_commit());
            assert!(preview.contains("shell prompt"));
            assert!(!preview.contains("Codex transcript"));
        }
    }

    /// 2026-11-06 self-heal (dead-parser append path): the next output at
    /// a mode-safe boundary installs an empty parser seeded with the
    /// tracked mode prefix — bytes from the boundary ON parse; the bytes
    /// already in the ring do not (that is the documented recovery
    /// boundary, not a bug).
    #[test]
    fn parser_self_heal_restarts_empty_at_safe_boundary_on_next_append() {
        let (session, _slave) = make_pty_test_session(20, 5);
        session.append_output(b"hello"); // tracker at Ground, complete UTF-8
        assert!(session.vt.lock().unwrap().is_some());
        *session.vt.lock().unwrap() = None; // simulate the panic aftermath
        assert!(!session.parser_lineage_broken_under_commit());
        // The None branch of the append path nudges the safe-boundary
        // restart; this append's own bytes stay unparsed by design.
        session.append_output(b" more");
        assert!(
            session.vt.lock().unwrap().is_some(),
            "self-healed at the safe boundary"
        );
        // The healed parser picks the stream up from the boundary: the
        // NEXT block parses through it.
        session.append_output(b"!");
        let preview = session.with_commit(|s| s.text_preview_under_commit());
        assert!(preview.contains('!'), "post-restart output parses: {preview:?}");
        assert!(!preview.contains("hello"), "pre-restart ring is not re-fed");
        assert!(session.parser_lineage_broken_under_commit());
    }

    // ── Stale-mouse drop window (TUI exit residue, 2026-11-11) ──────────

    /// Put the test PTY's slave side in raw mode so a `read` returns
    /// whatever bytes are queued without waiting for a line terminator
    /// (mouse reports contain none).
    fn set_slave_raw(slave: &std::fs::File) {
        use std::os::fd::AsRawFd;
        let fd = slave.as_raw_fd();
        let mut t: libc::termios = unsafe { std::mem::zeroed() };
        assert_eq!(unsafe { libc::tcgetattr(fd, &mut t) }, 0);
        t.c_lflag &= !(libc::ICANON | libc::ECHO);
        t.c_cc[libc::VMIN] = 0;
        t.c_cc[libc::VTIME] = 1; // 100ms reads
        assert_eq!(unsafe { libc::tcsetattr(fd, libc::TCSANOW, &t) }, 0);
    }

    fn drain_slave(slave: &mut std::fs::File) -> Vec<u8> {
        use std::io::Read;
        let mut out = Vec::new();
        let _ = slave.read_to_end(&mut out); // VTIME=1 bounds this
        out
    }

    #[test]
    fn tui_exit_opens_drop_window_for_inflight_mouse_reports() {
        let (session, mut slave) = make_pty_test_session(80, 24);
        set_slave_raw(&slave);

        // A TUI enables any-event tracking + SGR encoding.
        session.append_output(b"\x1b[?1003h\x1b[?1006h");
        assert!(session.mouse_tracking_on.load(Ordering::Acquire));
        assert_eq!(session.mouse_off_at_ms.load(Ordering::Acquire), u64::MAX);

        // While tracking is live, reports reach the PTY (the TUI reads them).
        session
            .write_input(b"\x1b[<81;16;28M")
            .expect("write while tracking");
        let seen = drain_slave(&mut slave);
        assert_eq!(seen, b"\x1b[<81;16;28M");

        // The TUI exits: restore sequence turns tracking OFF — the drop
        // window opens the instant those bytes leave the PTY.
        session.append_output(b"\x1b[?1006l\x1b[?1003l");
        assert!(!session.mouse_tracking_on.load(Ordering::Acquire));
        assert_ne!(session.mouse_off_at_ms.load(Ordering::Acquire), u64::MAX);

        // In-flight reports (sent before the browser saw the OFF) are
        // dropped; real keyboard input in the same window passes through.
        session
            .write_input(b"\x1b[<81;16;28M\x1b[<81;16;29M")
            .expect("write inside window");
        session.write_input(b"ls\r").expect("keyboard passes");
        let seen = drain_slave(&mut slave);
        // ICRNL: the line discipline hands the shell NL for our CR.
        assert_eq!(seen, b"ls\n", "only the keyboard bytes survive");
    }

    #[test]
    fn cleared_window_passes_reports_through() {
        let (session, mut slave) = make_pty_test_session(80, 24);
        set_slave_raw(&slave);
        session.append_output(b"\x1b[?1003h");
        session.append_output(b"\x1b[?1003l");
        assert_ne!(session.mouse_off_at_ms.load(Ordering::Acquire), u64::MAX);
        // Outside the window (cleared / long expired — the age edges are
        // pinned by `mouse_drop_window_edges`), reports reach the PTY.
        session.mouse_off_at_ms.store(u64::MAX, Ordering::Release);
        session.write_input(b"\x1b[<81;16;28M").expect("write outside window");
        let seen = drain_slave(&mut slave);
        assert_eq!(seen, b"\x1b[<81;16;28M");
    }

    #[test]
    fn reentering_tracking_clears_the_drop_window() {
        let (session, mut slave) = make_pty_test_session(80, 24);
        set_slave_raw(&slave);
        session.append_output(b"\x1b[?1002h");
        session.append_output(b"\x1b[?1002l");
        assert_ne!(session.mouse_off_at_ms.load(Ordering::Acquire), u64::MAX);
        // A new TUI starts and enables tracking: reports are legitimate
        // again immediately.
        session.append_output(b"\x1b[?1003h");
        assert_eq!(session.mouse_off_at_ms.load(Ordering::Acquire), u64::MAX);
        session.write_input(b"\x1b[<0;1;1M").expect("write after re-arm");
        let seen = drain_slave(&mut slave);
        assert_eq!(seen, b"\x1b[<0;1;1M");
    }

    /// One output block carrying the whole ON→OFF pair (the V2 released
    /// tail re-joins reads) still opens the window — the end-state alone
    /// would miss it (codex review P2).
    #[test]
    fn block_internal_on_off_pair_opens_the_drop_window() {
        let (session, mut slave) = make_pty_test_session(80, 24);
        set_slave_raw(&slave);
        session.append_output(b"\x1b[?1003h\x1b[?1006h(framework ui)\x1b[?1006l\x1b[?1003l");
        assert!(!session.mouse_tracking_on.load(Ordering::Acquire));
        assert_ne!(session.mouse_off_at_ms.load(Ordering::Acquire), u64::MAX);
        session.write_input(b"\x1b[<81;16;28M").expect("write inside window");
        assert!(drain_slave(&mut slave).is_empty());
    }

    /// ON→OFF→ON in one block: the edge counts, but the end-state is
    /// tracking (a new TUI re-armed) so the window stays shut.
    #[test]
    fn block_internal_exit_then_rearm_keeps_window_shut() {
        let (session, mut slave) = make_pty_test_session(80, 24);
        set_slave_raw(&slave);
        session.append_output(b"\x1b[?1002h");
        session.append_output(b"\x1b[?1002l\x1b[?1003h");
        assert!(session.mouse_tracking_on.load(Ordering::Acquire));
        assert_eq!(session.mouse_off_at_ms.load(Ordering::Acquire), u64::MAX);
        session.write_input(b"\x1b[<0;1;1M").expect("write while re-armed");
        let seen = drain_slave(&mut slave);
        assert_eq!(seen, b"\x1b[<0;1;1M");
    }

    /// Edge unit tests for the window predicate (the integration tests
    /// cannot fake the past: the process-wide monotonic clock starts near
    /// zero, so `now - delta` saturates).
    #[test]
    fn mouse_drop_window_edges() {
        assert!(!mouse_drop_window_open(u64::MAX, 0, 2_000), "sentinel");
        assert!(mouse_drop_window_open(0, 0, 2_000), "same instant");
        assert!(mouse_drop_window_open(0, 1_999, 2_000), "1999ms in");
        assert!(!mouse_drop_window_open(0, 2_000, 2_000), "2000ms closed");
        assert!(!mouse_drop_window_open(0, 9_000, 2_000), "long past");
        // A negative drift (clock read before `at`) saturates to 0: the
        // window stays open rather than misreading as ancient.
        assert!(mouse_drop_window_open(5, 4, 2_000), "drift saturates open");
    }

    /// A TUI exiting via RIS (`ESC c`) instead of per-mode resets.
    #[test]
    fn ris_exit_opens_the_drop_window() {
        let (session, mut slave) = make_pty_test_session(80, 24);
        set_slave_raw(&slave);
        session.append_output(b"\x1b[?1003h");
        session.append_output(b"\x1bc");
        assert!(!session.mouse_tracking_on.load(Ordering::Acquire));
        assert_ne!(session.mouse_off_at_ms.load(Ordering::Acquire), u64::MAX);
        session.write_input(b"\x1b[<81;16;28M").expect("write inside window");
        assert!(drain_slave(&mut slave).is_empty());
    }

    fn make_pty_test_session(cols: u16, rows: u16) -> (PtySession, std::fs::File) {
        let mut master_fd = 0;
        let mut slave_fd = 0;
        let ws = libc::winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let rc = unsafe { openpty_with_winsize(&mut master_fd, &mut slave_fd, ws) };
        assert_eq!(rc, 0, "open test PTY: {}", io::Error::last_os_error());
        let slave = unsafe { std::fs::File::from_raw_fd(slave_fd) };
        let session = PtySession {
            id: "sid-pty-test".into(),
            cmd_name: "test".into(),
            master_fd,
            closed: AtomicBool::new(false),
            child: Mutex::new(None),
            child_pid: 0,
            running: Arc::new(AtomicBool::new(true)),
            buf: Mutex::new(RingBuffer::new(1024)),
            vt: Mutex::new(Some(vt100::Parser::new(rows, cols, VT_SCROLLBACK_ROWS))),
            last_blank_snapshot_resize_heal: Mutex::new(None),
            commit: Mutex::new(()),
            mode_tracker: Mutex::new(tracker_with_geometry(rows)),
            mouse_off_at_ms: AtomicU64::new(u64::MAX),
            mouse_tracking_on: AtomicBool::new(false),
            mouse_transitions_seen: AtomicU64::new(0),
            parser_rebuilt: std::sync::atomic::AtomicBool::new(false),
            safe_point: Default::default(),
            held: Mutex::new(HeldOutput::default()),
            gated: AtomicBool::new(false),
            gate_since: std::sync::Mutex::new(std::time::Instant::now()),
            gate_epoch: std::sync::atomic::AtomicU64::new(0),
            commit_seq: std::sync::atomic::AtomicU64::new(0),
            fed_bytes: std::sync::atomic::AtomicU64::new(0),
            geometry_seq: std::sync::atomic::AtomicU64::new(0),
            baseline_offset: std::sync::atomic::AtomicU64::new(0),
            last_baseline_gen: std::sync::atomic::AtomicU64::new(0),
            last_page: Default::default(),
        };
        (session, slave)
    }

    /// C1.1 (gitea#8 M2): appends, samples and resizes all serialize on the
    /// commit lock — hammer all three concurrently and require every
    /// operation to complete without panicking or tearing (a lost lock
    /// invariant shows up as a poisoned/failed op, not a hang: the loops
    /// are strictly bounded).
    #[test]
    fn commit_lock_serializes_append_sample_resize() {
        let session = make_test_session();
        let stop = AtomicBool::new(false);
        std::thread::scope(|scope| {
            for t in 0..3u8 {
                let session = &session;
                let stop = &stop;
                scope.spawn(move || {
                    let filler = vec![b'a' + t; 256];
                    while !stop.load(Ordering::Relaxed) {
                        session.append_output(&filler);
                    }
                });
            }
            let session = &session;
            let stop = &stop;
            let sampler = scope.spawn(move || {
                let mut sampled = 0usize;
                while !stop.load(Ordering::Relaxed) {
                    let (bytes, size) =
                        session.snapshot_with_size(4096, crate::config::SnapshotStyleMode::Visible);
                    assert!(size.0 == 80 && size.1 == 24, "geometry stable: {size:?}");
                    if !bytes.is_empty() {
                        sampled += 1;
                    }
                }
                sampled
            });
            std::thread::sleep(Duration::from_millis(150));
            stop.store(true, Ordering::Relaxed);
            let sampled = sampler
                .join()
                .expect("no thread panicked under the commit lock");
            assert!(sampled > 0, "concurrent samples never observed output");
        });
    }

    /// Communication channel for the fn-pointer heal hook below (hooks are
    /// plain fn pointers — no captures).
    static HEAL_SAW_FREE_COMMIT_LOCK: AtomicBool = AtomicBool::new(false);

    /// C1.1: the blank resize-heal runs OUTSIDE the commit lock — its poll
    /// loop must never stall live output. The heal hook checks the lock is
    /// free while the heal is in flight.
    #[test]
    fn blank_snapshot_heal_runs_outside_commit_lock() {
        fn probe_hook(
            s: &PtySession,
            _max: usize,
            _style: crate::config::SnapshotStyleMode,
        ) -> Option<Vec<u8>> {
            HEAL_SAW_FREE_COMMIT_LOCK.store(s.commit_lock_free_for_test(), Ordering::SeqCst);
            Some(b"healed".to_vec())
        }
        // Serialize FIRST, then install the global hook (codex M2 review
        // F9): the hook is process-global, so flipping it while another
        // test is mid-snapshot (already holding this lock) would divert
        // THAT test's heal path into this probe.
        let _test_state_guard = crate::pty::lock_snapshot_test_state_for_test();
        let prev = set_blank_snapshot_resize_heal_hook(Some(probe_hook));
        let session = make_shell_blank_test_session();
        let snap = session.snapshot(0, crate::config::SnapshotStyleMode::Visible);
        set_blank_snapshot_resize_heal_hook(prev);
        assert_eq!(
            snap,
            b"healed".to_vec(),
            "hook must own the blank path here"
        );
        assert!(
            HEAL_SAW_FREE_COMMIT_LOCK.load(Ordering::SeqCst),
            "resize-heal held the commit lock — live output would stall 300ms"
        );
    }

    /// C1.1: `snapshot_with_size` samples bytes and geometry from the SAME
    /// commit, so they always agree with the sequential (single-threaded)
    /// view.
    #[test]
    fn snapshot_with_size_agrees_with_sequential_view() {
        let (session, _slave) = make_pty_test_session(80, 24);
        session.append_output(b"hello\r\n");
        let (bytes, size) =
            session.snapshot_with_size(0, crate::config::SnapshotStyleMode::Visible);
        assert_eq!(size, session.size(), "geometry from the same commit");
        assert_eq!(
            bytes,
            session.snapshot_without_resize_heal(0, crate::config::SnapshotStyleMode::Visible),
            "bytes from the same commit"
        );
        session.resize(100, 30).expect("resize");
        let (_, size2) = session.snapshot_with_size(0, crate::config::SnapshotStyleMode::Visible);
        assert_eq!(size2, (100, 30), "geometry follows the resize commit");
    }

    fn poison_vt(session: &PtySession) {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = session.vt.lock().expect("lock vt");
            panic!("poison vt mutex for test");
        }));
    }

    fn poison_buf(session: &PtySession) {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = session.buf.lock().expect("lock ring");
            panic!("poison ring mutex for test");
        }));
    }

    fn snapshot_without_resize_heal(
        session: &PtySession,
        max_bytes: usize,
        style_mode: crate::config::SnapshotStyleMode,
    ) -> Vec<u8> {
        let vt_guard = session.vt.lock().expect("lock vt");
        let snapshot = match vt_guard.as_ref() {
            Some(vt) => crate::pty::normalized_vt_snapshot(vt.screen(), max_bytes, style_mode),
            None => return session.buf.lock().expect("lock ring").snapshot(max_bytes),
        };
        if snapshot.is_empty() {
            return session.buf.lock().expect("lock ring").snapshot(max_bytes);
        }
        if normalized_snapshot_is_structurally_blank(&snapshot) {
            let raw = session.buf.lock().expect("lock ring").snapshot(max_bytes);
            if raw_tail_has_visible_text_after_replay_anchor(&raw) {
                return raw;
            }
        }
        snapshot
    }

    fn make_shell_blank_test_session() -> PtySession {
        let mut session = make_test_session();
        session.append_output(b"\x1b[2J\x1b[H");
        {
            let mut vt = session.vt.lock().expect("lock vt");
            vt.as_mut().expect("vt parser").process(b"\x1b[2J\x1b[H");
        }
        session.cmd_name = "/bin/bash".into();
        session.child_pid = 42;
        session
    }

    #[test]
    fn resize_does_not_panic_when_vt_mutex_is_poisoned() {
        let session = make_test_session();
        poison_vt(&session);

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = session.resize(120, 40);
        }));

        assert!(result.is_ok(), "resize should survive poisoned vt mutex");
    }

    #[test]
    fn resize_does_not_panic_when_ring_mutex_is_poisoned() {
        let (session, _slave) = make_pty_test_session(80, 24);
        poison_buf(&session);

        let result =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| session.resize(81, 25)));

        assert!(result.is_ok(), "resize should survive poisoned ring mutex");
        assert!(result.expect("contained resize").is_ok());
    }

    #[test]
    fn snapshot_and_cursor_position_do_not_panic_when_vt_mutex_is_poisoned() {
        let session = make_test_session();
        session.append_output(b"hello from ring buffer");
        poison_vt(&session);

        let snapshot = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            session.snapshot(0, crate::config::SnapshotStyleMode::Visible)
        }));
        assert!(
            snapshot.is_ok(),
            "snapshot should fall back instead of panicking on poisoned vt mutex"
        );

        let cursor =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| session.cursor_position()));
        assert!(
            cursor.is_ok(),
            "cursor_position should survive poisoned vt mutex"
        );
    }

    #[test]
    fn snapshot_falls_back_to_raw_tail_when_vt_snapshot_is_blank_but_raw_tail_has_text() {
        let session = make_test_session();
        session.append_output(b"\x1b[2J\x1b[Hqwen visible screen");
        {
            let mut vt = session.vt.lock().expect("lock vt");
            *vt = Some(vt100::Parser::new(24, 80, VT_SCROLLBACK_ROWS));
        }

        let snapshot = session.snapshot(0, crate::config::SnapshotStyleMode::Visible);
        let text = String::from_utf8_lossy(&snapshot);

        assert!(
            text.contains("qwen visible screen"),
            "blank normalized vt snapshot must not mask a visible raw PTY tail: {:?}",
            text
        );
    }

    #[test]
    fn snapshot_falls_back_to_raw_tail_when_sync_redraw_has_text_without_clear() {
        let session = make_test_session();
        session.append_output(b"\x1b[?2026hqwen synchronized redraw\x1b[?2026l");
        {
            let mut vt = session.vt.lock().expect("lock vt");
            *vt = Some(vt100::Parser::new(24, 80, VT_SCROLLBACK_ROWS));
        }

        let snapshot = session.snapshot(0, crate::config::SnapshotStyleMode::Visible);
        let text = String::from_utf8_lossy(&snapshot);

        assert!(
            text.contains("qwen synchronized redraw"),
            "blank normalized vt snapshot must not mask a visible synchronized redraw: {:?}",
            text
        );
    }

    #[test]
    fn snapshot_keeps_blank_vt_snapshot_when_raw_tail_after_reset_is_blank() {
        let session = make_test_session();
        session.append_output(b"\x1b[2J\x1b[Hqwen visible screen\x1b[2J\x1b[H");
        {
            let mut vt = session.vt.lock().expect("lock vt");
            *vt = Some(vt100::Parser::new(24, 80, VT_SCROLLBACK_ROWS));
        }

        let snapshot = session.snapshot(0, crate::config::SnapshotStyleMode::Visible);
        let text = String::from_utf8_lossy(&snapshot);

        assert!(
            !text.contains("qwen visible screen"),
            "a real blank screen after the last reset must stay blank: {:?}",
            text
        );
    }

    #[test]
    fn changed_resize_rebuilds_missing_parser_from_visible_raw_output() {
        let (session, _slave) = make_pty_test_session(80, 24);
        session.append_output(b"\x1b[2J\x1b[Hvisible after recovery");
        *session.vt.lock().expect("lock vt") = None;

        assert_eq!(session.resize(81, 25).expect("resize"), (81, 25));
        let parser_snapshot = {
            let vt = session.vt.lock().expect("lock vt");
            normalized_vt_snapshot(
                vt.as_ref().expect("rebuilt parser").screen(),
                0,
                crate::config::SnapshotStyleMode::Visible,
            )
        };
        assert!(
            String::from_utf8_lossy(&parser_snapshot).contains("visible after recovery"),
            "resize must rebuild parser state from retained raw output"
        );
        let snapshot = session.snapshot(0, crate::config::SnapshotStyleMode::Visible);
        let text = String::from_utf8_lossy(&snapshot);

        assert!(
            text.contains("visible after recovery"),
            "rebuilt parser must retain visible raw output: {text:?}"
        );
        assert_ne!(snapshot, b"\x1b[3J\x1b[2J\x1b[H\x1b[1;1H");
    }

    #[test]
    fn same_size_resize_does_not_mutate_or_recreate_parser() {
        let (session, _slave) = make_pty_test_session(80, 24);
        session.append_output(b"stable parser contents");
        let before =
            snapshot_without_resize_heal(&session, 0, crate::config::SnapshotStyleMode::Visible);

        assert_eq!(session.resize(80, 24).expect("same-size resize"), (80, 24));
        assert_eq!(
            snapshot_without_resize_heal(&session, 0, crate::config::SnapshotStyleMode::Visible,),
            before
        );

        *session.vt.lock().expect("lock vt") = None;
        assert_eq!(session.resize(80, 24).expect("same-size resize"), (80, 24));
        assert!(
            session.vt.lock().expect("lock vt").is_none(),
            "same-size confirmation must not install an empty parser"
        );
    }

    #[test]
    fn changed_resize_rebuild_preserves_latest_real_blank_screen() {
        let (session, _slave) = make_pty_test_session(80, 24);
        session.append_output(b"old visible content\x1b[2J\x1b[H");
        *session.vt.lock().expect("lock vt") = None;

        session.resize(81, 25).expect("resize");
        let snapshot = session.snapshot(0, crate::config::SnapshotStyleMode::Visible);
        let text = String::from_utf8_lossy(&snapshot);

        assert!(normalized_snapshot_is_structurally_blank(&snapshot));
        assert!(
            !text.contains("old visible content"),
            "rebuild must not resurrect content before the latest clear: {text:?}"
        );
    }

    #[test]
    fn parser_recovery_panic_keeps_raw_fallback_available() {
        assert!(
            parser_from_raw(0, 0, b"visible raw fallback", &[]).is_none(),
            "invalid geometry must be contained as a recovery failure"
        );

        let session = make_test_session();
        session.append_output(b"visible raw fallback");
        *session.vt.lock().expect("lock vt") = None;
        let snapshot = session.snapshot(0, crate::config::SnapshotStyleMode::Visible);
        assert!(String::from_utf8_lossy(&snapshot).contains("visible raw fallback"));
    }

    #[test]
    fn vendored_vt100_wraps_at_bottom_of_one_row_screen() {
        let mut parser = vt100::Parser::new(1, 1, 0);
        parser.process(b"ab");

        assert_eq!(parser.screen().size(), (1, 1));
        assert_eq!(parser.screen().cell(0, 0).expect("cell").contents(), "b");
    }

    #[test]
    fn snapshot_self_heals_shell_blank_screen_after_resize_heal_output() {
        let _test_state_guard = crate::pty::lock_snapshot_test_state_for_test();
        let session = make_shell_blank_test_session();
        let previous_hook =
            set_blank_snapshot_resize_heal_hook(Some(|session, max_bytes, style_mode| {
                session.append_output(b"\x1b[2J\x1b[Hresize redraw prompt$ ");
                Some(session.snapshot_without_resize_heal(max_bytes, style_mode))
            }));

        assert_eq!(
            snapshot_without_resize_heal(&session, 0, crate::config::SnapshotStyleMode::Visible),
            b"\x1b[3J\x1b[2J\x1b[H\x1b[1;1H"
        );

        let snapshot = session.snapshot(0, crate::config::SnapshotStyleMode::Visible);
        let text = String::from_utf8_lossy(&snapshot);
        let _ = set_blank_snapshot_resize_heal_hook(previous_hook);

        assert!(
            text.contains("resize redraw prompt$"),
            "blank shell snapshot should self-heal via resize-heal output: {:?}",
            text
        );
    }

    #[test]
    fn append_output_does_not_panic_when_vt_mutex_is_poisoned() {
        let session = make_test_session();
        poison_vt(&session);

        let append = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            session.append_output(b"still buffered after vt poison");
        }));
        assert!(
            append.is_ok(),
            "append_output should survive poisoned vt mutex"
        );

        let snapshot = session.snapshot(0, crate::config::SnapshotStyleMode::Visible);
        assert!(
            String::from_utf8_lossy(&snapshot).contains("still buffered after vt poison"),
            "ring buffer fallback should retain output when vt parser is disabled"
        );
    }

    #[test]
    fn text_preview_returns_last_non_empty_rows() {
        let session = make_test_session();
        session.append_output(b"\x1b[2J\x1b[Hfirst\r\nsecond\r\n\r\n\r\nthird");

        let preview = session.text_preview();
        let lines: Vec<&str> = preview.split('\n').collect();
        assert_eq!(
            lines,
            vec!["first", "second", "third"],
            "preview keeps non-empty rows in order, blank rows dropped"
        );
    }

    #[test]
    fn text_preview_caps_line_count_and_bytes() {
        let session = make_test_session();
        let mut feed = String::new();
        for i in 0..40 {
            feed.push_str(&format!("row-{i:02}\r\n"));
        }
        session.append_output(feed.as_bytes());

        let preview = session.text_preview();
        let lines: Vec<&str> = preview.split('\n').collect();
        assert_eq!(lines.len(), super::super::PREVIEW_LINES);
        assert_eq!(lines.first().copied(), Some("row-30"));
        assert_eq!(lines.last().copied(), Some("row-39"));
    }

    #[test]
    fn text_preview_empty_when_parser_disabled() {
        let session = make_test_session();
        session.append_output(b"some output");
        *session.vt.lock().expect("lock vt") = None;

        assert_eq!(session.text_preview(), "");
    }

    #[test]
    fn text_preview_does_not_panic_when_vt_mutex_is_poisoned() {
        let session = make_test_session();
        poison_vt(&session);

        let preview =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| session.text_preview()))
                .expect("text_preview should survive poisoned vt mutex");
        assert_eq!(preview, "");
    }

    #[test]
    fn newest_session_cmdlines_skips_unknown_sessions() {
        // No live process in that session (u32::MAX can't be a pid) → the
        // map has no entry and the caller falls back to the initial cmd.
        // (Session 1 would match systemd itself.)
        let out = newest_session_cmdlines(&[u32::MAX]);
        assert!(out.is_empty());
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn platforms_without_procfs_leave_the_initial_command_intact() {
        assert!(newest_session_cmdlines(&[std::process::id()]).is_empty());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn newest_session_cmdlines_reads_newest_session_process() {
        // Spawn a child in its own session running sleep — after it execs,
        // it is the only session member, so the scan must report it.
        let mut child = std::process::Command::new("sh");
        child
            .arg("-c")
            .arg("sleep 5")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        unsafe {
            child.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
        let mut child = child.spawn().expect("spawn test child");
        let leader = child.id();

        let mut hint = newest_session_cmdlines(&[leader])
            .get(&leader)
            .cloned()
            .unwrap_or_default();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while !hint.contains("sleep") && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(25));
            hint = newest_session_cmdlines(&[leader])
                .get(&leader)
                .cloned()
                .unwrap_or_default();
        }
        let _ = child.kill();
        let _ = child.wait();
        assert!(
            hint.contains("sleep"),
            "cmdline scan should read the newest session process, got: {hint}"
        );
    }
}
