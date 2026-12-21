//! Windows PTY backend using conhost.exe --headless (OpenSSH approach).
//!
//! Launches conhost.exe in headless mode with piped stdin/stdout using
//! Rust's std::process::Command for reliable process creation.

use std::collections::HashMap;
use std::io::{self, Read as _, Write as _};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use super::{
    RingBuffer, VT_SCROLLBACK_ROWS, build_windows_conhost_args,
    normalized_snapshot_is_structurally_blank, normalized_vt_snapshot,
    raw_tail_has_visible_text_after_replay_anchor,
};

/// Global mutex for AttachConsole/FreeConsole calls.
/// A process can only be attached to one console at a time, so concurrent
/// resize calls from different session threads must be serialized.
static CONSOLE_LOCK: Mutex<()> = Mutex::new(());

/// A running PTY session backed by conhost.exe --headless.
pub struct PtySession {
    id: String,
    cmd_name: String,
    child: Mutex<Option<std::process::Child>>,
    child_pid: u32,
    /// Stdout reader (conhost output → parent reads).
    reader: Mutex<Option<std::process::ChildStdout>>,
    /// Stdin writer (parent writes → conhost input).
    writer: Mutex<Option<std::process::ChildStdin>>,
    closed: AtomicBool,
    running: Arc<AtomicBool>,
    buf: Mutex<RingBuffer>,
    vt: Mutex<vt100::Parser>,
    /// Last-page cache tracking (feature train 2026-10) — same role as
    /// the unix field; Windows marks from `append_output` (the single
    /// convergence point here) and `resize`.
    pub(crate) last_page: crate::last_page::SessionTrack,
}

unsafe impl Send for PtySession {}
unsafe impl Sync for PtySession {}

impl Drop for PtySession {
    fn drop(&mut self) {
        self.close();
    }
}

/// Start a new PTY session using conhost.exe --headless.
pub fn start_pty(
    id: &str,
    cmd: &str,
    args: &[String],
    cwd: &str,
    env: &HashMap<String, String>,
    cols: u16,
    rows: u16,
) -> io::Result<PtySession> {
    tracing::info!(
        "start_pty: id={} cmd={} args={:?} cols={} rows={}",
        id,
        cmd,
        args,
        cols,
        rows
    );

    // Get system directory for conhost.exe
    let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".to_string());
    let conhost = format!("{}\\System32\\conhost.exe", system_root);

    let conhost_args = build_windows_conhost_args(cmd, args, cols, rows);

    tracing::info!("start_pty: {} {:?}", conhost, conhost_args);

    let mut command = Command::new(&conhost);
    command.args(&conhost_args);
    command.stdin(Stdio::piped());
    command.stdout(Stdio::piped());
    command.stderr(Stdio::piped());

    // Set working directory
    if let Some(home) = super::spawn_home_dir() {
        command.current_dir(super::resolve_spawn_cwd(cwd, &home));
    } else if !cwd.trim().is_empty() {
        command.current_dir(cwd);
    }

    // Set environment variables (Command inherits parent env by default)
    for (k, v) in env {
        command.env(k, v);
    }

    // CREATE_NO_WINDOW to prevent visible console
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }

    let mut child = command.spawn()?;
    let child_pid = child.id();
    let reader = child.stdout.take();
    let writer = child.stdin.take();

    tracing::info!("start_pty: conhost started pid={}", child_pid);

    Ok(PtySession {
        id: id.to_string(),
        cmd_name: cmd.to_string(),
        child: Mutex::new(Some(child)),
        child_pid,
        reader: Mutex::new(reader),
        writer: Mutex::new(writer),
        closed: AtomicBool::new(false),
        running: Arc::new(AtomicBool::new(true)),
        buf: Mutex::new(RingBuffer::new(256 * 1024)),
        vt: Mutex::new(vt100::Parser::new(rows, cols, VT_SCROLLBACK_ROWS)),
        last_page: Default::default(),
    })
}

impl PtySession {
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

    /// Blocking read from conhost stdout pipe.
    pub fn read(&self, buf: &mut [u8]) -> io::Result<usize> {
        if let Some(ref mut reader) = *self.reader.lock().unwrap() {
            reader.read(buf)
        } else {
            Ok(0)
        }
    }

    /// Write input to conhost stdin pipe.
    pub fn write_input(&self, data: &[u8]) -> io::Result<usize> {
        if let Some(ref mut writer) = *self.writer.lock().unwrap() {
            writer.write(data)?;
            writer.flush()?;
            Ok(data.len())
        } else {
            Ok(0)
        }
    }

    /// Resize the console via Windows Console API.
    ///
    /// Attaches to the conhost's console, resizes the buffer and window,
    /// sends a WINDOW_BUFFER_SIZE_EVENT so the shell notices the change,
    /// then detaches. A global mutex serializes since a process can only
    /// be attached to one console at a time.
    pub fn resize(&self, cols: u16, rows: u16) -> io::Result<(u16, u16)> {
        if cols == 0
            || rows == 0
            || cols > i16::MAX as u16
            || u32::from(rows) + 300 > i16::MAX as u32
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("unsupported console geometry {cols}x{rows}"),
            ));
        }
        if !self.is_running() {
            return Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "console process is not running",
            ));
        }

        // Keep snapshot parsing aligned with the browser even on the deployed
        // headless-conhost path where AttachConsole is unavailable. Hold this
        // lock through WINDOW_BUFFER_SIZE_EVENT so a child redraw cannot be
        // parsed using the old geometry before resize() returns.
        let mut vt = self.vt.lock().unwrap();
        let old_rows = vt.screen().size().0;
        let (cur_row, cur_col) = vt.screen().cursor_position();
        vt.screen_mut().set_size(rows, cols);
        if rows > old_rows && old_rows > 0 && cur_row == old_rows - 1 {
            let cup = format!("\x1b[{};{}H", rows, cur_col + 1);
            vt.process(cup.as_bytes());
        }

        let _guard = CONSOLE_LOCK.lock().unwrap();
        unsafe {
            use windows_sys::Win32::Storage::FileSystem::{
                CreateFileW, FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_SHARE_WRITE, OPEN_EXISTING,
            };
            use windows_sys::Win32::System::Console::*;

            if AttachConsole(self.child_pid) == 0 {
                return Err(io::Error::last_os_error());
            }

            // Open the console's actual buffer handles via special device names.
            // GetStdHandle returns the PEB handles which point to the log file
            // (pty-holder was started with redirected stdio), not the console.
            let conout: Vec<u16> = "CONOUT$\0".encode_utf16().collect();
            let conin: Vec<u16> = "CONIN$\0".encode_utf16().collect();

            let h_out = CreateFileW(
                conout.as_ptr(),
                FILE_GENERIC_READ | FILE_GENERIC_WRITE,
                FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            );
            let h_in = CreateFileW(
                conin.as_ptr(),
                FILE_GENERIC_READ | FILE_GENERIC_WRITE,
                FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            );

            if h_out as isize == -1 || h_in as isize == -1 {
                let error = io::Error::last_os_error();
                if h_out as isize != -1 {
                    windows_sys::Win32::Foundation::CloseHandle(h_out);
                }
                if h_in as isize != -1 {
                    windows_sys::Win32::Foundation::CloseHandle(h_in);
                }
                FreeConsole();
                return Err(error);
            }

            // Step 1: expand buffer so window can grow.
            let big_buf = COORD {
                X: cols as i16,
                Y: 9999,
            };
            let r1 = SetConsoleScreenBufferSize(h_out, big_buf);

            // Step 2: set window (visible area).
            let rect = SMALL_RECT {
                Left: 0,
                Top: 0,
                Right: cols as i16 - 1,
                Bottom: rows as i16 - 1,
            };
            let r2 = SetConsoleWindowInfo(h_out, 1, &rect);

            // Step 3: shrink buffer to match window + scrollback.
            let final_buf = COORD {
                X: cols as i16,
                Y: (rows + 300) as i16,
            };
            let r3 = SetConsoleScreenBufferSize(h_out, final_buf);

            // A width-shrink can make the preparatory buffer expansion fail
            // while the following window+buffer steps still apply the exact
            // requested geometry. Treat the queried final window as the source
            // of truth instead of requiring every preparatory call to succeed.
            let mut screen_info: CONSOLE_SCREEN_BUFFER_INFO = std::mem::zeroed();
            let r5 = GetConsoleScreenBufferInfo(h_out, &mut screen_info);
            let observed = if r5 != 0 {
                let observed_cols = i32::from(screen_info.srWindow.Right)
                    - i32::from(screen_info.srWindow.Left)
                    + 1;
                let observed_rows = i32::from(screen_info.srWindow.Bottom)
                    - i32::from(screen_info.srWindow.Top)
                    + 1;
                match (u16::try_from(observed_cols), u16::try_from(observed_rows)) {
                    (Ok(observed_cols), Ok(observed_rows)) => Some((observed_cols, observed_rows)),
                    _ => None,
                }
            } else {
                None
            };

            // Step 4: notify the shell via WINDOW_BUFFER_SIZE_EVENT.
            let mut record: INPUT_RECORD = std::mem::zeroed();
            record.EventType = WINDOW_BUFFER_SIZE_EVENT as u16;
            record.Event.WindowBufferSizeEvent = WINDOW_BUFFER_SIZE_RECORD {
                dwSize: COORD {
                    X: cols as i16,
                    Y: rows as i16,
                },
            };
            let mut written: u32 = 0;
            let r4 = WriteConsoleInputW(h_in, &record, 1, &mut written);

            tracing::info!(
                "resize: pid={} {}x{} results=[{},{},{},{},{}] observed={:?}",
                self.child_pid,
                cols,
                rows,
                r1,
                r2,
                r3,
                r4,
                r5,
                observed,
            );

            // Close our handles (not the console itself)
            windows_sys::Win32::Foundation::CloseHandle(h_out);
            windows_sys::Win32::Foundation::CloseHandle(h_in);

            FreeConsole();

            if !super::windows_resize_was_applied(
                (cols, rows),
                observed,
                [r1 != 0, r2 != 0, r3 != 0],
                r4 != 0 && written == 1,
            ) {
                return Err(io::Error::other(format!(
                    "console resize failed: results=[{r1},{r2},{r3},{r4},{r5}] \
                     observed={observed:?} written={written}"
                )));
            }
        }

        // Last-page dirt: the console geometry was applied and the vt
        // already reflowed above.
        self.last_page.note_mutation_under_commit();
        Ok((cols, rows))
    }

    /// Terminate the child process.
    pub fn kill(&self) {
        self.running.store(false, Ordering::Relaxed);
        if let Some(ref mut child) = *self.child.lock().unwrap() {
            let _ = child.kill();
        }
    }

    /// Wait for conhost to exit; returns exit code.
    pub fn wait(&self) -> i32 {
        tracing::info!("wait: pid={} waiting...", self.child_pid);
        let code = if let Some(ref mut child) = *self.child.lock().unwrap() {
            match child.wait() {
                Ok(status) => status.code().unwrap_or(-1),
                Err(_) => -1,
            }
        } else {
            -1
        };
        self.running.store(false, Ordering::Relaxed);
        tracing::info!(
            "wait: pid={} exit_code={} (0x{:08X})",
            self.child_pid,
            code,
            code as u32
        );
        code
    }

    /// Close all resources.
    pub fn close(&self) {
        if self.closed.swap(true, Ordering::Relaxed) {
            return;
        }
        // Drop stdin writer to signal EOF to child
        *self.writer.lock().unwrap() = None;
        // Drop stdout reader
        *self.reader.lock().unwrap() = None;
    }

    pub fn append_output(&self, data: &[u8]) {
        self.last_page.note_mutation_under_commit();
        self.buf.lock().unwrap().append(data);
        self.vt.lock().unwrap().process(data);
    }

    // C1.1 API-surface parity (gitea#8 M2): the holder's snapshot/output
    // loops call these platform-agnostic entry points. Windows keeps its
    // legacy two-lock behavior this batch (no V2 negotiation is ever
    // confirmed here) — the names exist so holder.rs compiles unchanged
    // across targets, and the heal pair is inert (Windows has no
    // blank-snapshot resize-heal).
    pub fn with_commit<R>(&self, f: impl FnOnce(&Self) -> R) -> R {
        f(self)
    }

    pub fn append_output_under_commit(&self, data: &[u8]) {
        self.append_output(data);
    }

    /// API parity with the unix backend (F03/F06/F15): Windows keeps the
    /// legacy stream this milestone — no cut is ever pending (V2 requests
    /// are refused before reaching a sampler), so the plan is always
    /// `Open` and the held-tail hooks are inert stubs.
    pub(crate) fn output_cut_plan(&self, _data: &[u8]) -> super::OutputCut {
        super::OutputCut::Open
    }

    pub(crate) fn apply_output_cut(&self, data: &[u8], plan: &super::OutputCut) {
        match plan {
            super::OutputCut::Open => self.append_output(data),
            super::OutputCut::Park | super::OutputCut::Safe { .. } => {
                self.append_output(data); // unreachable: the plan is always Open
            }
        }
    }

    pub(crate) fn held_under_commit(&self) -> super::HeldOutput {
        super::HeldOutput::default()
    }

    #[allow(dead_code)] // platform-shared call sites; the stub parks nothing
    pub(crate) fn set_held_wire_sent_under_commit(&self, _sent: usize) {}

    pub(crate) fn take_held_under_commit(&self) -> super::HeldOutput {
        super::HeldOutput::default()
    }

    pub(crate) fn commit_released_tail_under_commit(&self, _tail: &[u8]) {}

    #[allow(dead_code)] // platform-shared call sites; the stub answers zeros
    pub(crate) fn snapshot_v2_coords_under_commit(&self) -> super::SampleCoords {
        super::SampleCoords::default()
    }

    /// The output gate never shuts on Windows this milestone (no V2
    /// sampling path exists); parity stubs so the holder's reader loop
    /// compiles unchanged.
    pub fn output_gated(&self) -> bool {
        false
    }

    pub fn gate_epoch_now(&self) -> u64 {
        0 // the gate never shuts on this backend (V2 not confirmed)
    }

    pub fn gate_since(&self) -> std::time::Instant {
        std::time::Instant::now()
    }

    pub(crate) fn open_gate_under_commit(&self) {}

    /// API parity with the unix backend (see there). Windows keeps its
    /// legacy locking this milestone — `with_commit` is transparent.
    pub(crate) fn resize_under_commit(&self, cols: u16, rows: u16) -> std::io::Result<(u16, u16)> {
        self.resize(cols, rows)
    }

    pub(crate) fn sample_under_commit(
        &self,
        max_bytes: usize,
        style_mode: crate::config::SnapshotStyleMode,
    ) -> Vec<u8> {
        self.snapshot(max_bytes, style_mode)
    }

    pub(crate) fn size_under_commit(&self) -> (u16, u16) {
        self.size()
    }

    /// API parity with the unix backend (issue #8 fix). Windows' snapshot
    /// path has no mode tracker yet — report no modes; the receiver then
    /// simply keeps the byte-chain behavior (never worse than before the
    /// field existed).
    pub(crate) fn snapshot_modes_under_commit(
        &self,
    ) -> Option<omt_common::message::SnapshotModesInfo> {
        None
    }

    pub(crate) fn blank_heal_allowed(&self) -> bool {
        false
    }

    pub(crate) fn run_blank_heal_side_effects(
        &self,
        _max_bytes: usize,
        _style_mode: crate::config::SnapshotStyleMode,
    ) -> Option<Vec<u8>> {
        None
    }

    pub fn snapshot(
        &self,
        max_bytes: usize,
        style_mode: crate::config::SnapshotStyleMode,
    ) -> Vec<u8> {
        let vt = self.vt.lock().unwrap();
        let snapshot = normalized_vt_snapshot(vt.screen(), max_bytes, style_mode);
        // Raw ring-buffer fallbacks MUST re-attach the mode prefix: the ring
        // overwrites the original ?1049h / mouse-mode switches within
        // minutes on a chatty session, and a replay without them parks the
        // viewer's xterm in the normal buffer (fullscreen TUI touch
        // scrolling breaks; see super::snapshot_mode_prefix).
        let mode_prefix = super::snapshot_mode_prefix(vt.screen());
        if snapshot.is_empty() {
            let raw = self.buf.lock().unwrap().snapshot(max_bytes);
            super::attach_snapshot_mode_prefix(raw, &mode_prefix)
        } else if normalized_snapshot_is_structurally_blank(&snapshot) {
            let raw = self.buf.lock().unwrap().snapshot(max_bytes);
            if raw_tail_has_visible_text_after_replay_anchor(&raw) {
                super::attach_snapshot_mode_prefix(raw, &mode_prefix)
            } else {
                snapshot
            }
        } else {
            snapshot
        }
    }

    pub fn cursor_position(&self) -> (u16, u16) {
        self.vt.lock().unwrap().screen().cursor_position()
    }

    /// Current terminal geometry (cols, rows) from the virtual terminal —
    /// the same screen `snapshot()` renders from, so a snapshot and its
    /// reported geometry always agree. Unlike the unix backend this has no
    /// poison/panic containment (matching `snapshot()` here, which unwraps
    /// the same lock first — a poisoned vt would already have failed there).
    pub fn size(&self) -> (u16, u16) {
        let (rows, cols) = self.vt.lock().unwrap().screen().size();
        (cols, rows)
    }

    /// Plain-text preview of the visible screen for session listings.
    /// Mirrors the unix backend (poison/panic containment included — this
    /// runs on the holder's dispatch thread); there is no foreground-cmdline
    /// probe here — the holder falls back to the initial command on Windows.
    /// Runs under with_commit for API parity (a no-op here — Windows keeps
    /// its legacy two-lock behavior this milestone).
    pub fn text_preview(&self) -> String {
        self.with_commit(|s| s.text_preview_under_commit())
    }

    fn text_preview_under_commit(&self) -> String {
        let vt_guard = match self.vt.lock() {
            Ok(guard) => guard,
            Err(err) => {
                tracing::warn!("pty text_preview: vt mutex poisoned; returning empty");
                err.into_inner()
            }
        };
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            super::screen_text_preview(vt_guard.screen())
        })) {
            Ok(preview) => preview,
            Err(_) => {
                tracing::warn!("pty text_preview: vt parser panicked; returning empty");
                String::new()
            }
        }
    }
}
