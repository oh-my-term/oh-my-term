//! `omtc ls` / `omtc attach` — list and attach to sessions held by the
//! LOCAL pty-holder, no omts in the path. A local attach and the web client
//! can watch the same session simultaneously: the holder broadcasts output
//! to every IPC connection, and both send input the same way.
//!
//! Detach is screen-style: Ctrl+A is the prefix, then `d` (or Ctrl+D —
//! screen accepts `C-a C-d` too) detaches, `a` (or Ctrl+A) sends a literal
//! Ctrl+A, `?` prints a one-line help, any other key passes both keys
//! through. See `EscapeMachine`.

use base64::{Engine, engine::general_purpose::STANDARD};
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use omt_common::reconcile::ExitRecord;
use omtc_lib::holder::{self, HolderMessage, SessionInfo};
use omtc_lib::uds_client;

use crate::runtime::ensure_holder_running;
use crate::term_raw::{self, RawGuard};

const CTRL_A: u8 = 0x01;
/// Screen parity: `C-a C-d` detaches just like `C-a d` — users commonly hold
/// Ctrl through both keys, and a forwarded 0x04 would EOF the session shell.
const CTRL_D: u8 = 0x04;

// ---------------------------------------------------------------------------
// omtc ls
// ---------------------------------------------------------------------------

pub(crate) async fn cmd_ls() {
    if let Err(e) = ensure_holder_running() {
        eprintln!("error starting pty holder: {e}");
        std::process::exit(1);
    }
    let sock = sock_path();
    match crate::runtime::list_holder_sessions(&sock, true).await {
        Ok((sessions, _recently_exited)) => {
            print_session_table(&sessions);
        }
        Err(e) => {
            eprintln!("error listing sessions: {e}");
            std::process::exit(1);
        }
    }
}

fn sock_path() -> String {
    holder::holder_socket_path().to_string_lossy().into_owned()
}

/// Column layout shared by `ls` output, the picker list, and the non-tty
/// fallback: ID(8) + CMD(≤24) + PREVIEW(last screen line, rest of width).
fn print_session_table(sessions: &[SessionInfo]) {
    if sessions.is_empty() {
        println!("no sessions (holder is running; sessions are created from the web UI)");
        return;
    }
    let width = term_raw::terminal_size()
        .map(|(cols, _)| cols as usize)
        .unwrap_or(80);
    let preview_width = width.saturating_sub(8 + 2 + 24 + 2).max(40);
    let header = format!("{:<8}  {:<24}  {}", "ID", "NAME", "LAST OUTPUT");
    println!("{}", header);
    for s in sorted_sessions(sessions) {
        let last = s.preview.lines().last().unwrap_or("");
        println!(
            "{:<8}  {:<24}  {}",
            id_prefix(&s.id),
            truncate_chars(display_label(s), 24),
            truncate_chars(last, preview_width)
        );
    }
    println!();
    println!("attach: omtc attach <id> · detach: Ctrl+A D or Ctrl+A Ctrl+D");
}

/// What the NAME column shows: the browser-set display name when the holder
/// knows one (HOLDER 1.4.0+), else the foreground cmdline, else the spawn
/// cmd. Device-name suffixes are an omta-side multi-device disambiguator and
/// are deliberately NOT added here.
fn display_label(s: &SessionInfo) -> &str {
    if !s.name.is_empty() {
        &s.name
    } else if !s.cmdline.is_empty() {
        &s.cmdline
    } else {
        &s.cmd
    }
}

/// First ≤8 chars of a session id, char-boundary safe (ids are ASCII UUIDs
/// in practice, but a hostile create must not panic the listing).
pub(crate) fn id_prefix(id: &str) -> String {
    id.chars().take(8).collect()
}

fn sorted_sessions(sessions: &[SessionInfo]) -> Vec<&SessionInfo> {
    let mut v: Vec<&SessionInfo> = sessions.iter().collect();
    v.sort_by(|a, b| a.id.cmp(&b.id));
    v
}

/// Single-line cell rendering: control chars (incl. newlines/tabs) become
/// spaces, then cap at `max` chars on a char boundary with an ellipsis.
/// Wide CJK glyphs are counted as one char — long wide-char cells may wrap;
/// accepted for a local listing.
pub(crate) fn truncate_chars(s: &str, max: usize) -> String {
    let cleaned: String = s
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    if cleaned.chars().count() <= max {
        return cleaned;
    }
    let mut out: String = cleaned.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

// ---------------------------------------------------------------------------
// omtc attach
// ---------------------------------------------------------------------------

/// Whether omtc's own stdin/stdout IS the session's terminal (same PTY
/// slave) — attaching then would relay the session's output back into
/// itself. Unix only: on Windows sessions live in a headless conhost and
/// the console omtc runs in can never be one of them.
fn is_current_terminal(info: &SessionInfo) -> bool {
    if info.tty.is_empty() {
        return false; // older holder (pre-1.2.1) — guard degrades off
    }
    #[cfg(unix)]
    for fd in [libc::STDIN_FILENO, libc::STDOUT_FILENO, libc::STDERR_FILENO] {
        if tty_name(fd).as_deref() == Some(info.tty.as_str()) {
            return true;
        }
    }
    false
}

/// `ttyname_r` for one fd; `None` when the fd is not a terminal (pipes,
/// files) or the path doesn't fit.
#[cfg(unix)]
fn tty_name(fd: libc::c_int) -> Option<String> {
    let mut buf = [0u8; 96];
    let ptr = buf.as_mut_ptr().cast();
    let rc = unsafe { libc::ttyname_r(fd, ptr, buf.len()) };
    if rc != 0 {
        return None;
    }
    Some(
        unsafe { std::ffi::CStr::from_ptr(ptr) }
            .to_string_lossy()
            .into_owned(),
    )
}

pub(crate) async fn cmd_attach(args: &[String]) {
    if args.len() > 1 {
        eprintln!("usage: omtc attach [<id>]");
        std::process::exit(1);
    }
    if let Err(e) = ensure_holder_running() {
        eprintln!("error starting pty holder: {e}");
        std::process::exit(1);
    }
    let sock = sock_path();
    let (sessions, recently_exited) = match crate::runtime::list_holder_sessions(&sock, true).await {
        Ok(v) => v,
        Err(e) => {
            eprintln!("error listing sessions: {e}");
            std::process::exit(1);
        }
    };

    let tty = term_raw::is_tty();
    let session_id = match args.first().map(String::as_str) {
        None => {
            // The picker ALWAYS shows for a no-arg tty run — even with a
            // single session, silently attaching (the pre-3.44.1 behaviour)
            // reads as "the command did something I didn't pick".
            if sessions.is_empty() {
                print_session_table(&sessions);
                std::process::exit(1);
            } else if tty {
                match run_picker(&sock, sessions.clone()).await {
                    Some(id) => id,
                    None => return, // user quit the picker
                }
            } else {
                print_session_table(&sessions);
                eprintln!("non-interactive terminal: run `omtc attach <id>`");
                std::process::exit(1);
            }
        }
        Some(arg) => match resolve_session_id(&sessions, &recently_exited, arg) {
            Ok(id) => id,
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(1);
            }
        },
    };

    let info = sessions.iter().find(|s| s.id == session_id);
    // Refuse to attach to the terminal omtc itself is running in: relaying
    // a session to itself loops its own output back through the relay.
    if let Some(info) = info
        && is_current_terminal(info)
    {
        eprintln!(
            "refusing: session {id} is the terminal you are already in (attach would feed its own output back into itself)",
            id = id_prefix(&session_id),
        );
        std::process::exit(1);
    }
    let fallback_cmd = "session".to_string();
    let display_cmd = info
        .map(|s| {
            if s.cmdline.is_empty() {
                &s.cmd
            } else {
                &s.cmdline
            }
        })
        .unwrap_or(&fallback_cmd);
    let id8 = id_prefix(&session_id);

    if tty {
        // Printed while the terminal is still cooked, before the snapshot's
        // clear-screen wipes the scrollback — the screen-style detach hint.
        // Notices go to stderr so headless (piped) stdout stays pure session
        // data; on a tty stderr displays identically to stdout.
        eprintln!(
            "[omtc] attaching to {cmd} ({id8}) — detach: Ctrl+A D (or Ctrl+A Ctrl+D) · literal Ctrl+A: Ctrl+A A · help: Ctrl+A ?",
            cmd = display_cmd,
        );
    }

    // Headless runs never touch terminal modes (stdin is a pipe — entering
    // raw mode there only produces a spurious warning).
    let _guard = if tty {
        RawGuard::enter()
    } else {
        Ok(RawGuard::disabled())
    };
    if let Err(e) = &_guard {
        // tty was detected but raw mode failed (fd revoked, race): say so —
        // a silently cooked attach misbehaves (echo, line buffering).
        eprintln!("[omtc] warning: raw mode unavailable ({e}); continuing degraded");
    } else if tty {
        term_raw::set_window_title(&format!("omt: {display_cmd} [{id8}]"));
    }

    let outcome = attach_session(&sock, &session_id, tty).await;

    drop(_guard);
    match outcome {
        Ok(AttachOutcome::Detached) => {
            eprintln!("[detached]");
            if tty {
                eprintln!("reattach: omtc attach {id8}");
            }
        }
        Ok(AttachOutcome::Exited(code)) => {
            eprintln!("[omtc] session exited (code {code})");
            std::process::exit(if (1..=255).contains(&code) {
                code
            } else if code == 0 {
                0
            } else {
                1
            });
        }
        Err(e) => {
            eprintln!("[omtc] {e}");
            std::process::exit(2);
        }
    }
}

/// Exact id, else unique id prefix. Ambiguity lists candidates; a miss
/// checks the recently-exited tombstones for a friendlier message.
fn resolve_session_id(
    sessions: &[SessionInfo],
    recently_exited: &[ExitRecord],
    arg: &str,
) -> Result<String, String> {
    if let Some(exact) = sessions.iter().find(|s| s.id == arg) {
        return Ok(exact.id.clone());
    }
    let matches: Vec<&SessionInfo> = sessions.iter().filter(|s| s.id.starts_with(arg)).collect();
    match matches.len() {
        0 => {
            if let Some(rec) = recently_exited
                .iter()
                .rev()
                .find(|r| r.id == arg || r.id.starts_with(arg))
            {
                return Err(format!(
                    "session {arg} exited recently (exit code {}); it is no longer attachable",
                    rec.exit_code
                ));
            }
            Err(format!(
                "no session matches {arg}; run `omtc ls` to list sessions"
            ))
        }
        1 => Ok(matches[0].id.clone()),
        _ => {
            let mut msg = format!("ambiguous session prefix {arg}; candidates:");
            for s in matches.iter().take(5) {
                msg.push_str(&format!("\n  {}", truncate_chars(&s.id, 40)));
            }
            Err(msg)
        }
    }
}

// ---------------------------------------------------------------------------
// escape state machine (screen-style Ctrl+A prefix)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EscapeAction {
    Forward(u8),
    ForwardBoth(u8, u8),
    Detach,
    ShowHelp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EscapeState {
    Normal,
    Prefix,
}

/// Byte-by-byte prefix detector. `feed` returns `None` when the byte is
/// consumed as part of the prefix itself. No timeout: like screen, the
/// prefix may be followed by any later key; unknown commands pass both
/// keys through so nothing is silently lost.
#[derive(Debug)]
pub(crate) struct EscapeMachine {
    state: EscapeState,
}

impl EscapeMachine {
    pub(crate) fn new() -> Self {
        Self {
            state: EscapeState::Normal,
        }
    }

    pub(crate) fn feed(&mut self, b: u8) -> Option<EscapeAction> {
        match self.state {
            EscapeState::Normal => {
                if b == CTRL_A {
                    self.state = EscapeState::Prefix;
                    None
                } else {
                    Some(EscapeAction::Forward(b))
                }
            }
            EscapeState::Prefix => {
                self.state = EscapeState::Normal;
                match b {
                    b'd' | b'D' | CTRL_D => Some(EscapeAction::Detach),
                    b'a' | b'A' | CTRL_A => Some(EscapeAction::Forward(CTRL_A)),
                    b'?' => Some(EscapeAction::ShowHelp),
                    other => Some(EscapeAction::ForwardBoth(CTRL_A, other)),
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// attach relay
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AttachOutcome {
    Detached,
    Exited(i32),
}

struct AttachState {
    session_id: String,
    snapshot_pending: AtomicBool,
    buffered: Mutex<Vec<u8>>,
    detach: AtomicBool,
    /// Fatal stdout failure (broken pipe) — ends the attach instead of
    /// spinning on a dead consumer (`omtc attach … | head`).
    write_failed: AtomicBool,
    /// Fatal holder-input failure — without it a dead stdin pump would
    /// strand a raw-mode attach with no way to detach.
    input_failed: AtomicBool,
    /// Set once the main loop has ended: the read pump stops writing so the
    /// [detached] notice can't interleave with in-flight session bytes.
    done: AtomicBool,
    exit_code: Mutex<Option<i32>>,
    notify: Arc<tokio::sync::Notify>,
}

/// stderr notice while the terminal is raw: OPOST is off, so a bare `\n`
/// staircases. Printed AFTER restore, plain `eprintln!` is fine.
pub(crate) fn raw_notice(msg: &str) {
    let mut err = std::io::stderr();
    let _ = write!(err, "\r\n[omtc] {msg}\r\n");
    let _ = err.flush();
}

impl AttachState {
    fn write_stdout(&self, raw: &[u8]) {
        if raw.is_empty() {
            return;
        }
        let mut out = std::io::stdout().lock();
        // A failed write is fatal (the consumer is gone), not something to
        // retry per message: flag it once and wake the main loop — the
        // message itself is printed after the terminal is restored.
        if out.write_all(raw).is_err() {
            self.write_failed.store(true, Ordering::Release);
            self.notify.notify_one();
        }
        let _ = out.flush();
    }

    fn mark_exit(&self, code: i32) {
        *self.exit_code.lock().unwrap() = Some(code);
        self.notify.notify_one();
    }
}

fn handle_holder_message(state: &AttachState, msg: &HolderMessage) {
    if state.done.load(Ordering::Acquire) {
        return; // main loop ended — stop painting
    }
    if msg.session_id != state.session_id {
        return; // holder broadcasts every session; keep only ours
    }
    match msg.msg_type.as_str() {
        "output" => {
            let Ok(raw) = STANDARD.decode(&msg.data) else {
                return;
            };
            // Take the buffered lock BEFORE deciding: the watchdog and the
            // snapshot handler clear `snapshot_pending` while holding it, so
            // buffer-vs-direct can never race across them.
            let mut buffered = state.buffered.lock().unwrap();
            if state.snapshot_pending.load(Ordering::Acquire) {
                buffered.extend_from_slice(&raw);
            } else {
                drop(buffered);
                state.write_stdout(&raw);
            }
        }
        "snapshot_result" => {
            // A late snapshot (watchdog already gave up) must not clear the
            // screen after live output resumed — drop it.
            if !state.snapshot_pending.swap(false, Ordering::AcqRel) {
                return;
            }
            // Flush buffered live output FIRST, then the snapshot bytes: the
            // snapshot opens with a full clear (ESC[3J 2J H) and repaints
            // everything, so pre-snapshot bytes are covered; writing them
            // after would double-render content already in the snapshot.
            // Mirror of the web path (cmd_terminal.rs snapshot_result).
            let buffered = std::mem::take(&mut *state.buffered.lock().unwrap());
            state.write_stdout(&buffered);
            if let Ok(raw) = STANDARD.decode(&msg.data) {
                state.write_stdout(&raw);
            }
        }
        "status" => {
            if matches!(msg.status.as_str(), "exited" | "error") {
                let buffered = std::mem::take(&mut *state.buffered.lock().unwrap());
                state.write_stdout(&buffered);
                state.mark_exit(msg.exit_code);
            }
        }
        "error" => {
            // List-then-attach race: the session exited between validation
            // and the snapshot request.
            raw_notice(&format!("holder error: {}", msg.message));
            state.mark_exit(-1);
        }
        _ => {}
    }
}

async fn attach_session(sock: &str, session_id: &str, tty: bool) -> Result<AttachOutcome, String> {
    let state = Arc::new(AttachState {
        session_id: session_id.to_string(),
        snapshot_pending: AtomicBool::new(true),
        buffered: Mutex::new(Vec::new()),
        detach: AtomicBool::new(false),
        write_failed: AtomicBool::new(false),
        input_failed: AtomicBool::new(false),
        done: AtomicBool::new(false),
        exit_code: Mutex::new(None),
        notify: Arc::new(tokio::sync::Notify::new()),
    });

    // Batch 3b §5.1: attach does NOT opt into holder output credits — it
    // has no replenisher, and a gated conn with no credits starves the
    // holder's PTY read loop for every session of that holder. Attach
    // keeps the legacy drop-on-overflow semantics (the gated browser
    // transport still back-pressures the real producer).
    // The holder's endpoint is read once; the trust is decided on that
    // same read (issue #16, codex round 6).
    let endpoint = uds_client::HolderEndpoint::read(sock)
        .map_err(|e| format!("connecting to pty holder: {e}"))?;
    let (sender, mut read_handle) = uds_client::connect_holder_with_trust(
        sock,
        &endpoint,
        {
            let state = state.clone();
            move |msg| handle_holder_message(&state, &msg)
        },
        false,
        &crate::runtime::holder_trust_at(&endpoint),
    )
    .await
    .map_err(|e| format!("connecting to pty holder: {e}"))?;

    // Human attach asserts local geometry (last-human-action-wins; the web
    // recover-size button already handles foreign resizes), then asks for a
    // snapshot so the first paint is the full screen, not a blank feed.
    if tty && let Some((cols, rows)) = term_raw::terminal_size() {
        let _ = sender.try_send(HolderMessage {
            msg_type: "resize".into(),
            session_id: session_id.to_string(),
            cols: i32::from(cols),
            rows: i32::from(rows),
            ..Default::default()
        });
    }
    sender
        .try_send(HolderMessage {
            msg_type: "snapshot".into(),
            session_id: session_id.to_string(),
            ..Default::default()
        })
        .map_err(|e| format!("requesting snapshot: {e}"))?;

    // Snapshot watchdog: the holder can drop a non-output message when its
    // per-connection channel is saturated (HolderConn::send drops on full),
    // which would otherwise freeze the first paint forever and grow
    // `buffered` without bound. After the grace period, give up on the
    // snapshot and drain live output directly. Pending is cleared while
    // holding the buffered lock so output appends can't race the decision.
    let watchdog_state = state.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(3)).await;
        if watchdog_state.done.load(Ordering::Acquire) {
            return;
        }
        let mut buffered = watchdog_state.buffered.lock().unwrap();
        if !watchdog_state
            .snapshot_pending
            .swap(false, Ordering::AcqRel)
        {
            return;
        }
        let drained = std::mem::take(&mut *buffered);
        drop(buffered);
        raw_notice("snapshot not received, continuing with live output");
        watchdog_state.write_stdout(&drained);
    });

    // stdin pump: raw bytes → escape machine → holder input messages.
    let stdin_sender = sender.clone();
    let stdin_state = state.clone();
    let stdin_sid = session_id.to_string();
    let stdin_task = tokio::spawn(async move {
        use tokio::io::AsyncReadExt;
        let mut stdin = tokio::io::stdin();
        let mut buf = vec![0u8; 4096];
        let mut machine = EscapeMachine::new();
        loop {
            match stdin.read(&mut buf).await {
                // EOF does not end the attach (follow-only mode, like
                // `kubectl logs -f`): the session or connection ending does.
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let mut to_send: Vec<u8> = Vec::with_capacity(n);
                    let mut detach = false;
                    for &b in &buf[..n] {
                        match machine.feed(b) {
                            Some(EscapeAction::Forward(x)) => to_send.push(x),
                            Some(EscapeAction::ForwardBoth(x, y)) => {
                                to_send.push(x);
                                to_send.push(y);
                            }
                            Some(EscapeAction::Detach) => detach = true,
                            Some(EscapeAction::ShowHelp) => {
                                // stderr: a headless stdout must stay pure
                                // session data.
                                eprint!(
                                    "\r\n[omtc] detach: Ctrl+A d (or Ctrl+A Ctrl+D) · literal Ctrl+A: Ctrl+A a\r\n"
                                );
                            }
                            None => {}
                        }
                    }
                    if !to_send.is_empty() {
                        // Same lossy-UTF8 path as the web client (lib.rs
                        // TypeInput): the holder JSON carries input as a
                        // string; non-UTF8 bytes are not representable.
                        // A persistent failure is fatal: a dead input pump
                        // would strand a raw-mode attach with no way to
                        // detach (typed Ctrl+A D never arrives).
                        if stdin_sender
                            .try_send(HolderMessage {
                                msg_type: "input".into(),
                                session_id: stdin_sid.clone(),
                                data: String::from_utf8_lossy(&to_send).into_owned(),
                                ..Default::default()
                            })
                            .is_err()
                        {
                            stdin_state.input_failed.store(true, Ordering::Release);
                            stdin_state.notify.notify_one();
                            break;
                        }
                    }
                    if detach {
                        stdin_state.detach.store(true, Ordering::Release);
                        stdin_state.notify.notify_one();
                        break;
                    }
                }
            }
        }
    });

    // Resize pump (tty only): SIGWINCH on unix, size polling on windows.
    // Self-guarding — terminal_size() is None when headless, so the pump
    // never fires there.
    let resize_sender = sender.clone();
    let resize_sid = session_id.to_string();
    let resize_task = tokio::spawn(async move {
        let mut last = term_raw::terminal_size();
        #[cfg(unix)]
        {
            let mut winch =
                match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::window_change())
                {
                    Ok(s) => s,
                    Err(_) => return,
                };
            loop {
                winch.recv().await;
                let Some((cols, rows)) = term_raw::terminal_size() else {
                    continue;
                };
                if last == Some((cols, rows)) {
                    continue; // SIGWINCH storm guard: only real changes
                }
                last = Some((cols, rows));
                let _ = resize_sender.try_send(HolderMessage {
                    msg_type: "resize".into(),
                    session_id: resize_sid.clone(),
                    cols: i32::from(cols),
                    rows: i32::from(rows),
                    ..Default::default()
                });
            }
        }
        #[cfg(not(unix))]
        {
            let mut ticker = tokio::time::interval(Duration::from_millis(500));
            loop {
                ticker.tick().await;
                let Some((cols, rows)) = term_raw::terminal_size() else {
                    continue;
                };
                if last == Some((cols, rows)) {
                    continue;
                }
                last = Some((cols, rows));
                let _ = resize_sender.try_send(HolderMessage {
                    msg_type: "resize".into(),
                    session_id: resize_sid.clone(),
                    cols: i32::from(cols),
                    rows: i32::from(rows),
                    ..Default::default()
                });
            }
        }
    });

    // Signal task — registered ONCE, before the loop: re-created futures
    // would miss a signal delivered between loop iterations. Externally
    // delivered SIGINT/SIGTERM/SIGHUP behave like detach so the terminal is
    // always restored (RawGuard Drop). A typed Ctrl+C never arrives here in
    // raw mode — it is the byte 0x03 and is forwarded to the session.
    let sig_state = state.clone();
    tokio::spawn(async move {
        #[cfg(unix)]
        {
            let sigterm = async {
                match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
                    Ok(mut s) => {
                        s.recv().await;
                    }
                    Err(_) => std::future::pending::<()>().await,
                }
            };
            let sighup = async {
                match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup()) {
                    Ok(mut s) => {
                        s.recv().await;
                    }
                    Err(_) => std::future::pending::<()>().await,
                }
            };
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {},
                _ = sigterm => {},
                _ = sighup => {},
            }
        }
        #[cfg(not(unix))]
        {
            let _ = tokio::signal::ctrl_c().await;
        }
        sig_state.detach.store(true, Ordering::Release);
        sig_state.notify.notify_one();
    });

    let outcome = loop {
        tokio::select! {
            _ = state.notify.notified() => {
                if state.write_failed.load(Ordering::Acquire) {
                    break Err("stdout write failed (consumer gone)".to_string());
                }
                if state.input_failed.load(Ordering::Acquire) {
                    break Err("sending input to pty holder failed".to_string());
                }
                if state.detach.load(Ordering::Acquire) {
                    break Ok(AttachOutcome::Detached);
                }
                if let Some(code) = *state.exit_code.lock().unwrap() {
                    break Ok(AttachOutcome::Exited(code));
                }
            }
            _ = &mut read_handle => {
                break Err("lost connection to pty holder".to_string());
            }
        }
    };

    // Stop the read pump before the caller prints notices so session bytes
    // can't interleave with them; the done flag also stops in-flight writes.
    state.done.store(true, Ordering::Release);
    read_handle.abort();
    stdin_task.abort();
    resize_task.abort();
    outcome
}

// ---------------------------------------------------------------------------
// TUI picker (`omtc attach` with no args on a tty)
// ---------------------------------------------------------------------------

/// Interactive session chooser. Returns the chosen session id, or None when
/// the user quits. Enters raw mode itself (byte keys, no echo) and restores
/// the terminal on every exit path via `PickerScreen`; redraws in place (no
/// alt-screen): title + list + a detail block with the selected session's
/// full preview + key hints.
async fn run_picker(sock: &str, initial: Vec<SessionInfo>) -> Option<String> {
    // Holder replies iterate a HashMap — sort so "down" means a stable order
    // (same order as `omtc ls`).
    let mut sessions = initial;
    sessions.sort_by(|a, b| a.id.cmp(&b.id));
    let mut selected = 0usize;
    let mut drawn_lines = 0usize;
    let _raw = match RawGuard::enter() {
        Ok(guard) => guard,
        Err(e) => {
            eprintln!("[omtc] raw mode unavailable ({e}); cannot show the picker");
            return None;
        }
    };
    let mut screen = PickerScreen::hide_cursor();
    loop {
        drawn_lines = render_picker(&sessions, selected, drawn_lines);
        screen.set_drawn(drawn_lines);
        match read_picker_key().await {
            PickerKey::Up => {
                selected = selected.saturating_sub(1);
            }
            PickerKey::Down => {
                if selected + 1 < sessions.len() {
                    selected += 1;
                }
            }
            PickerKey::Refresh => match crate::runtime::list_holder_sessions(sock, true).await {
                Ok((fresh, _)) => {
                    sessions = fresh;
                    sessions.sort_by(|a, b| a.id.cmp(&b.id));
                    selected = selected.min(sessions.len().saturating_sub(1));
                    if sessions.is_empty() {
                        raw_notice("no sessions left");
                        return None;
                    }
                }
                Err(e) => raw_notice(&format!("refresh failed: {e}")),
            },
            PickerKey::Enter => {
                let chosen = sessions.get(selected).map(|s| s.id.clone());
                return chosen; // PickerScreen Drop clears + shows cursor
            }
            PickerKey::Quit => {
                return None;
            }
        }
    }
}

/// Hides the cursor; `Drop` clears the picker frame and restores the cursor
/// (also on panic/early return, so a crashed picker never strands a hidden
/// cursor).
pub(crate) struct PickerScreen {
    drawn_lines: usize,
}

impl PickerScreen {
    pub(crate) fn hide_cursor() -> Self {
        let mut out = std::io::stdout();
        let _ = write!(out, "\x1b[?25l"); // hide cursor, no stray newline
        let _ = out.flush();
        Self { drawn_lines: 0 }
    }

    pub(crate) fn set_drawn(&mut self, lines: usize) {
        self.drawn_lines = lines;
    }
}

impl Drop for PickerScreen {
    fn drop(&mut self) {
        let mut out = std::io::stdout();
        if self.drawn_lines > 0 {
            let _ = write!(out, "\r\x1b[{}A\x1b[J", self.drawn_lines);
        }
        let _ = write!(out, "\x1b[?25h"); // show cursor
        let _ = out.flush();
    }
}

/// Redraw in place: move up to the first drawn line, clear to the end of
/// the screen, print the new frame. Returns how many lines were drawn.
fn render_picker(sessions: &[SessionInfo], selected: usize, drawn_lines: usize) -> usize {
    let mut out = String::new();
    let (cols, rows) = term_raw::terminal_size().unwrap_or((80, 24));
    let cols = cols as usize;
    let rows = rows as usize;

    const DETAIL_LINES: usize = 10;
    let overhead = 4 + 1 + DETAIL_LINES + 2 + 1; // title+header+blank / sep / detail / sep / footer
    let list_height = sessions
        .len()
        .clamp(1, rows.saturating_sub(overhead).max(1));
    let window_start = if sessions.len() <= list_height {
        0
    } else {
        let half = list_height / 2;
        selected
            .saturating_sub(half)
            .min(sessions.len() - list_height)
    };

    out.push_str(&format!(
        "omtc attach — {} session(s), select with ↑/↓, Enter to attach\r\n",
        sessions.len()
    ));
    out.push_str(&format!(
        "{:<8}  {:<24}  {}\r\n",
        "ID", "NAME", "LAST OUTPUT"
    ));
    for (i, s) in sessions
        .iter()
        .enumerate()
        .skip(window_start)
        .take(list_height)
    {
        let last = s.preview.lines().last().unwrap_or("");
        let row = format!(
            "{:<8}  {:<24}  {}",
            id_prefix(&s.id),
            truncate_chars(display_label(s), 24),
            truncate_chars(last, cols.saturating_sub(8 + 2 + 24 + 2))
        );
        if i == selected {
            out.push_str(&format!("\x1b[7m▸ {}\x1b[0m\r\n", row));
        } else {
            out.push_str(&format!("  {}\r\n", row));
        }
    }
    if window_start + list_height < sessions.len() {
        out.push_str(&format!(
            "  … {} more\r\n",
            sessions.len() - window_start - list_height
        ));
    }
    out.push_str("\r\n");
    // Detail block: the selected session's full preview (last ~10 lines).
    if let Some(s) = sessions.get(selected) {
        out.push_str(&format!(
            "  ── {} · output ──\r\n",
            truncate_chars(&s.id, 40)
        ));
        let preview_lines: Vec<&str> = s.preview.lines().collect();
        if preview_lines.is_empty() {
            out.push_str("  (no output yet)\r\n");
        } else {
            for line in preview_lines
                .iter()
                .rev()
                .take(DETAIL_LINES)
                .collect::<Vec<_>>()
                .iter()
                .rev()
            {
                out.push_str(&format!(
                    "  │ {}\r\n",
                    truncate_chars(line, cols.saturating_sub(4))
                ));
            }
        }
    }
    out.push_str("\r\n");
    out.push_str("  ↑/↓ or j/k select · Enter attach · r refresh · q quit\r\n");

    let mut stdout = std::io::stdout();
    let mut preamble = String::new();
    if drawn_lines > 0 {
        preamble.push_str(&format!("\r\x1b[{}A\x1b[J", drawn_lines));
    } else {
        preamble.push_str("\x1b[J");
    }
    let _ = stdout.write_all(preamble.as_bytes());
    let _ = stdout.write_all(out.as_bytes());
    let _ = stdout.flush();

    out.lines().count()
}

pub(crate) enum PickerKey {
    Up,
    Down,
    Enter,
    Refresh,
    Quit,
}

/// Read one logical key from raw stdin, byte-by-byte (a piped or pasted
/// chunk can glue several keys into one read — whole-chunk matching would
/// drop them all). Arrow keys are ESC [ A/B, possibly split across reads.
/// Anything unrecognized (Alt+key, F-keys, unknown CSI) is a no-op — only a
/// lone ESC (nothing follows within 50ms) quits.
pub(crate) async fn read_picker_key() -> PickerKey {
    use tokio::io::AsyncReadExt;
    let mut stdin = tokio::io::stdin();
    let mut chunk = [0u8; 32];
    'outer: loop {
        let n = match stdin.read(&mut chunk).await {
            Ok(0) | Err(_) => return PickerKey::Quit,
            Ok(n) => n,
        };
        let mut i = 0;
        while i < n {
            match chunk[i] {
                0x1b => {
                    // Sequence tail may already sit in this chunk.
                    if i + 2 < n && chunk[i + 1] == b'[' {
                        match chunk[i + 2] {
                            b'A' => return PickerKey::Up,
                            b'B' => return PickerKey::Down,
                            _ => {}
                        }
                        continue 'outer; // unknown CSI — drop the rest
                    }
                    if i + 1 < n {
                        // Non-CSI escape complete in this chunk (Alt+key) —
                        // unrecognized, treat as a no-op.
                        continue 'outer;
                    }
                    // ESC is the last byte of the chunk: wait briefly for a
                    // split sequence tail.
                    let mut rest = [0u8; 2];
                    match tokio::time::timeout(Duration::from_millis(50), stdin.read(&mut rest))
                        .await
                    {
                        Ok(Ok(2)) if rest[0] == b'[' => match rest[1] {
                            b'A' => return PickerKey::Up,
                            b'B' => return PickerKey::Down,
                            _ => continue 'outer, // unknown CSI — no-op
                        },
                        // Timed out with nothing: a lone Esc.
                        Err(_) => return PickerKey::Quit,
                        // Some bytes arrived (split sequence / Alt+key):
                        // unrecognized — treat as a no-op, never as Quit.
                        _ => continue 'outer,
                    }
                }
                b'j' => return PickerKey::Down,
                b'k' => return PickerKey::Up,
                b'\r' | b'\n' => return PickerKey::Enter,
                b'r' => return PickerKey::Refresh,
                b'q' | 0x03 => return PickerKey::Quit,
                _ => {}
            }
            i += 1;
        }
    }
}

// ---------------------------------------------------------------------------
// tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    // ── self-attach guard ────────────────────────────────────────────────

    fn guard_session(tty: &str) -> SessionInfo {
        SessionInfo {
            id: "sid".into(),
            cmd: "sh".into(),
            running: true,
            pid: 42,
            cmdline: String::new(),
            preview: String::new(),
            tty: tty.into(),
            name: String::new(),
        }
    }

    #[test]
    fn current_terminal_requires_tty_field() {
        // Older holders (pre-1.2.1) reply without `tty` — the guard must
        // silently degrade off, never refuse.
        assert!(!is_current_terminal(&guard_session("")));
    }

    // ── NAME column precedence ───────────────────────────────────────────

    #[test]
    fn display_label_prefers_name_then_cmdline_then_cmd() {
        let mut s = guard_session("/dev/pts/1");
        assert_eq!(display_label(&s), "sh", "falls back to cmd");
        s.cmdline = "htop".into();
        assert_eq!(display_label(&s), "htop", "cmdline wins when no name");
        s.name = "prod-db".into();
        assert_eq!(display_label(&s), "prod-db", "browser-set name wins");
        // The device suffix is an omta-side disambiguator: display_label must
        // never add one locally (the holder never stores one, but pin the
        // intent — no suffix concatenation happens in omtc).
        s.name = "prod-db [gpu]".into();
        assert_eq!(display_label(&s), "prod-db [gpu]", "stored value verbatim");
    }

    #[cfg(unix)]
    #[test]
    fn current_terminal_matches_own_terminal_and_rejects_others() {
        if let Some(ours) = tty_name(libc::STDIN_FILENO) {
            assert!(is_current_terminal(&guard_session(&ours)));
        }
        // A path that is nobody's terminal here — only the exact slave path
        // of the running process's own stdio may match.
        assert!(!is_current_terminal(&guard_session("/dev/pts/999999")));
    }

    #[cfg(unix)]
    #[test]
    fn tty_name_none_for_non_terminal_fd() {
        // A pipe is not a terminal.
        let mut pipe: [i32; 2] = [0; 2];
        unsafe {
            assert_eq!(libc::pipe(pipe.as_mut_ptr()), 0);
        }
        assert_eq!(tty_name(pipe[0]), None);
        unsafe {
            libc::close(pipe[0]);
            libc::close(pipe[1]);
        }
    }

    // ── EscapeMachine ─────────────────────────────────────────────────────

    fn run_feeds(machine: &mut EscapeMachine, bytes: &[u8]) -> Vec<EscapeAction> {
        bytes.iter().filter_map(|b| machine.feed(*b)).collect()
    }

    #[test]
    fn escape_normal_bytes_pass_through() {
        let mut m = EscapeMachine::new();
        // Multi-byte UTF-8 passes byte-by-byte, unchanged.
        assert_eq!(
            run_feeds(&mut m, "héllo→\x7f".as_bytes()),
            "héllo→\x7f"
                .as_bytes()
                .iter()
                .map(|b| EscapeAction::Forward(*b))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn escape_ctrl_a_d_detaches() {
        let mut m = EscapeMachine::new();
        assert_eq!(run_feeds(&mut m, &[CTRL_A]), vec![]);
        assert_eq!(run_feeds(&mut m, b"d"), vec![EscapeAction::Detach]);
        // Machine is back in Normal after a command.
        assert_eq!(run_feeds(&mut m, b"x"), vec![EscapeAction::Forward(b'x')]);
        let mut m = EscapeMachine::new();
        assert_eq!(
            run_feeds(&mut m, &[CTRL_A, b'D']),
            vec![EscapeAction::Detach]
        );
    }

    #[test]
    fn escape_ctrl_a_ctrl_d_detaches() {
        // Screen parity: C-a C-d detaches. Holding Ctrl through both keys is
        // the common muscle-memory spelling; a forwarded 0x04 would EOF the
        // session shell (mac report 2026-08-21).
        let mut m = EscapeMachine::new();
        assert_eq!(
            run_feeds(&mut m, &[CTRL_A, CTRL_D]),
            vec![EscapeAction::Detach]
        );
    }

    #[test]
    fn escape_bare_ctrl_d_still_forwards() {
        // Without the Ctrl+A prefix, Ctrl+D must reach the session untouched.
        let mut m = EscapeMachine::new();
        assert_eq!(
            run_feeds(&mut m, &[CTRL_D]),
            vec![EscapeAction::Forward(0x04)]
        );
    }

    #[test]
    fn escape_ctrl_a_a_sends_single_literal() {
        let mut m = EscapeMachine::new();
        assert_eq!(
            run_feeds(&mut m, &[CTRL_A, b'a']),
            vec![EscapeAction::Forward(CTRL_A)]
        );
        let mut m = EscapeMachine::new();
        assert_eq!(
            run_feeds(&mut m, &[CTRL_A, b'A']),
            vec![EscapeAction::Forward(CTRL_A)]
        );
        let mut m = EscapeMachine::new();
        assert_eq!(
            run_feeds(&mut m, &[CTRL_A, CTRL_A]),
            vec![EscapeAction::Forward(CTRL_A)]
        );
    }

    #[test]
    fn escape_question_shows_help() {
        let mut m = EscapeMachine::new();
        assert_eq!(
            run_feeds(&mut m, &[CTRL_A, b'?']),
            vec![EscapeAction::ShowHelp]
        );
    }

    #[test]
    fn escape_unknown_key_passes_both() {
        let mut m = EscapeMachine::new();
        assert_eq!(
            run_feeds(&mut m, &[CTRL_A, b'x']),
            vec![EscapeAction::ForwardBoth(CTRL_A, b'x')]
        );
    }

    #[test]
    fn escape_sequence_after_prefix_passes_through_split() {
        // An arrow key pressed after Ctrl+A arrives as ESC [ A — the machine
        // does not parse sequences: prefix + ESC, then [ and A forward.
        let mut m = EscapeMachine::new();
        assert_eq!(
            run_feeds(&mut m, &[CTRL_A, 0x1b]),
            vec![EscapeAction::ForwardBoth(CTRL_A, 0x1b)]
        );
        assert_eq!(
            run_feeds(&mut m, b"[A"),
            vec![EscapeAction::Forward(b'['), EscapeAction::Forward(b'A')]
        );
    }

    // ── resolve_session_id ────────────────────────────────────────────────

    fn session(id: &str) -> SessionInfo {
        SessionInfo {
            id: id.to_string(),
            cmd: "bash".to_string(),
            running: true,
            pid: 1,
            cmdline: String::new(),
            preview: String::new(),
            tty: String::new(),
            name: String::new(),
        }
    }

    fn exited(id: &str, code: i32) -> ExitRecord {
        serde_json::from_str(&format!(
            r#"{{"id":"{id}","exit_code":{code},"exited_at":"2026-08-21T00:00:00Z"}}"#
        ))
        .expect("deserialize ExitRecord fixture")
    }

    #[test]
    fn resolve_exact_id_wins() {
        let sessions = vec![session("aaaaaaaa-1111"), session("aaaaaaaa-2222")];
        assert_eq!(
            resolve_session_id(&sessions, &[], "aaaaaaaa-2222").unwrap(),
            "aaaaaaaa-2222"
        );
    }

    #[test]
    fn resolve_unique_prefix() {
        let sessions = vec![session("abcd1234-xx"), session("ffff0000-yy")];
        assert_eq!(
            resolve_session_id(&sessions, &[], "abc").unwrap(),
            "abcd1234-xx"
        );
    }

    #[test]
    fn resolve_ambiguous_prefix_lists_candidates() {
        let sessions = vec![session("aaaaaaaa-1"), session("aaaaaaaa-2")];
        let err = resolve_session_id(&sessions, &[], "aaaaaaaa").unwrap_err();
        assert!(err.contains("ambiguous"), "got: {err}");
        assert!(
            err.contains("aaaaaaaa-1") && err.contains("aaaaaaaa-2"),
            "got: {err}"
        );
    }

    #[test]
    fn resolve_recently_exited_hint() {
        let err = resolve_session_id(&[], &[exited("deadbeef-1", 7)], "dead").unwrap_err();
        assert!(err.contains("exit code 7"), "got: {err}");
    }

    #[test]
    fn resolve_no_match() {
        let err = resolve_session_id(&[session("aaaa-1")], &[], "zzz").unwrap_err();
        assert!(err.contains("no session matches zzz"), "got: {err}");
    }

    // ── truncate_chars ────────────────────────────────────────────────────

    #[test]
    fn truncate_keeps_char_boundaries() {
        assert_eq!(truncate_chars("hello", 10), "hello");
        assert_eq!(truncate_chars("hello", 4), "hel…");
        // Chinese chars are single chars (no panic, no split codepoint).
        assert_eq!(truncate_chars("你好世界", 3), "你好…");
    }

    #[test]
    fn truncate_cleans_control_chars() {
        assert_eq!(truncate_chars("a\tb\nc\x07", 10), "a b c ");
    }
}
