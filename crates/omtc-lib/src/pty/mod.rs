//! PTY backend — platform-specific pseudo-terminal I/O.
//!
//! Used by the PTY holder process (`omtc pty-holder`).

/// Parked output while the gate is shut (R02/R05/R07). `block` is the
/// wire-side debt (whole read blocks); `fed_head` is how much of it
/// already joined the ring/vt/tracker (the cuts' safe heads — the
/// ring-side debt is only the suffix). Platform-shared so the holder
/// compiles on Windows too (whose backend never parks anything).
#[derive(Default, Debug, Clone)]
pub(crate) struct HeldOutput {
    pub(crate) block: Vec<u8>,
    pub(crate) fed_head: usize,
    /// Suffix length of each parked READ block, in park order (r4 F13:
    /// the flush reconstructs the EXACT per-read frame boundaries from
    /// these instead of splitting the debt evenly — uneven splits broke
    /// byte-for-byte stream reconstruction, and a partial enqueue retry
    /// could not tell where to resume). An empty suffix (a Safe cut that
    /// consumed the whole block) records 0: its head already staged its
    /// own frame at cut time (r4 F04), so it owes NO frame here — the
    /// flush emits one frame per NON-ZERO entry. Credit conservation is
    /// PER READ, not per frame (R7-05): a split read's head frame is
    /// staged with credit_deferred=true and the SUFFIX frame returns the
    /// read's single credit; an empty suffix's head frame returns it
    /// itself. The old "each frame returns its own credit" model is what
    /// the R7-05 probe falsified (one read returning two).
    pub(crate) park_lens: Vec<usize>,
    /// Wire-side progress ACROSS flush attempts (r5 R08): debt bytes
    /// already staged by earlier (possibly interrupted) flushes of this
    /// SAME held buffer — the cursor survives the handoff from a failed
    /// worker flush to the reader's force-release, so a resumed flush
    /// continues instead of re-sending the prefix. Reset naturally when
    /// the buffer is taken.
    pub(crate) wire_sent: usize,
}

/// The read loop's staging decision for one output block against a
/// pending snapshot cut (F03, codex M3 review): what joins the ring NOW
/// versus what parks. Platform-agnostic so the holder's reader loop
/// compiles on Windows too (whose backend always answers `Open` — V2 is
/// not confirmed there this milestone).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(unix), allow(dead_code))] // the windows planner always answers Open
pub(crate) enum OutputCut {
    /// A cut is pending and unreleased — the WHOLE block parks in
    /// held_tail (nothing stages to viewers now).
    Park,
    /// No cut applies (no waiter, or the block ends still-open): the whole
    /// block joins the ring/vt/tracker.
    Open,
    /// Cut at `head`: `..head` joins the ring now, `head..` parks, and the
    /// waiting sampler is woken.
    Safe { head: usize },
}

/// The V2 BEGIN coordinate set (F15): what the transaction's S point is,
/// in the session's own stream ordinals. All fields advance under the
/// commit lock only. Windows has no V2 path this milestone and reports
/// the zero defaults.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SampleCoords {
    pub coverage_seq: u64,
    pub sample_offset: u64,
    pub baseline_gen: u64,
    pub baseline_offset: u64,
    pub geometry_seq: u64,
}

/// The typed V2 sample (gitea#8 M5, codex round-1 P0-2 + round-2 N4):
/// the payload carries its CONTENT ORIGIN. The emitter used to stamp
/// every payload `kind=NORMALIZED` regardless of which sampling branch
/// produced the bytes. Per wire-spec §4 the raw path carries an empty
/// prefix/continuation and its history order — a contract this batch
/// does not implement — so a raw fallback makes the V2 transaction FAIL
/// (the holder aborts; the legacy snapshot path covers those sessions)
/// instead of smuggling raw bytes under a NORMALIZED kind. The V2 mode
/// prefix is NOT part of the sample: it is generated from the tracker's
/// xterm-semantics mode end-state (r2 N1).
#[derive(Debug, Clone)]
pub struct SnapshotV2Sampled {
    /// The normalized screen paint WITHOUT the substrate mode prefix
    /// (attrs tail + cursor CUP included — the M4-viewer byte shape).
    pub body: Vec<u8>,
    pub body_truncated: bool,
    /// Normalized paint (full candidate) vs raw fallback (transaction
    /// aborts; nothing is delivered over V2).
    pub normalized: bool,
}

impl SnapshotV2Sampled {
    pub fn normalized(body: Vec<u8>, body_truncated: bool) -> Self {
        Self {
            body,
            body_truncated,
            normalized: true,
        }
    }

    pub fn raw_fallback() -> Self {
        Self {
            body: Vec::new(),
            body_truncated: false,
            normalized: false,
        }
    }
}

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub use unix::{PtySession, newest_session_cmdlines, start_pty};
#[cfg(target_os = "linux")]
pub(crate) mod linux_paths;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::{PtySession, start_pty};

/// Detect whether the child shell would inherit a non-UTF-8 LC_CTYPE, and
/// return a usable UTF-8 locale name to override it with.
///
/// A non-UTF-8 LC_CTYPE makes readline-based shells degrade to byte-at-a-time
/// input: multibyte keystrokes (CJK text) are shredded into BELs, dropouts
/// and torn escape sequences on the command line. Hosts frequently ship in
/// that state (minimal Debian/Ubuntu images default to `LANG=C` and often do
/// not generate the `*_UTF-8` locale a template references), and the breakage
/// is nearly impossible to attribute from the user's side — it looks like the
/// terminal or the client is broken.
///
/// The probe asks libc what the current environment actually resolves
/// LC_CTYPE to (`nl_langinfo(CODESET)`, not the env var text), so the "locale
/// referenced but never generated" trap is caught too. When the codeset is
/// not UTF-8, a built-in candidate (`C.UTF-8` ships with glibc) is probed via
/// `setlocale`, which also flips this process to it — the correct state for a
/// long-lived holder. Result is computed once per process.
#[cfg(unix)]
pub fn utf8_locale_override() -> Option<&'static str> {
    use std::sync::OnceLock;

    static OVERRIDE: OnceLock<Option<&'static str>> = OnceLock::new();
    *OVERRIDE.get_or_init(|| {
        const CANDIDATES: [&str; 2] = ["C.UTF-8", "C.utf8"];
        unsafe {
            let current = libc::setlocale(libc::LC_CTYPE, c"".as_ptr());
            if current.is_null() {
                return None;
            }
            let codeset = libc::nl_langinfo(libc::CODESET);
            let codeset = std::ffi::CStr::from_ptr(codeset)
                .to_string_lossy()
                .to_ascii_uppercase();
            if codeset.contains("UTF") {
                return None;
            }
            for candidate in CANDIDATES {
                let c_candidate =
                    std::ffi::CString::new(candidate).expect("locale name has no interior nul");
                let applied = libc::setlocale(libc::LC_CTYPE, c_candidate.as_ptr());
                if !applied.is_null() {
                    return Some(candidate);
                }
            }
            None
        }
    })
}

const VT_SCROLLBACK_ROWS: usize = 2000;
const ANSI_RESET: &[u8] = b"\x1b[0m";

/// Preview caps for `SessionInfo::preview` (holder → local CLI listings).
pub(crate) const PREVIEW_LINES: usize = 10;
pub(crate) const PREVIEW_MAX_BYTES: usize = 1024;

/// Last few non-empty plain-text rows of the visible screen, joined with
/// newlines and capped at [`PREVIEW_MAX_BYTES`] on a char boundary. Used by
/// the holder to fill `SessionInfo::preview`; never falls back to the raw
/// ring buffer (escape sequences would corrupt text listings).
pub(crate) fn screen_text_preview(screen: &vt100::Screen) -> String {
    let cols = screen.size().1;
    let mut lines: Vec<String> = screen
        .rows(0, cols)
        .filter(|row| !row.trim().is_empty())
        .collect();
    if lines.len() > PREVIEW_LINES {
        lines.drain(..lines.len() - PREVIEW_LINES);
    }
    let mut preview = lines.join("\n");
    if preview.len() > PREVIEW_MAX_BYTES {
        let mut cut = PREVIEW_MAX_BYTES;
        while cut > 0 && !preview.is_char_boundary(cut) {
            cut -= 1;
        }
        preview.truncate(cut);
    }
    preview
}

#[cfg(any(windows, test))]
fn windows_resize_was_applied(
    requested: (u16, u16),
    observed: Option<(u16, u16)>,
    _setup_results: [bool; 3],
    notification_sent: bool,
) -> bool {
    observed == Some(requested) && notification_sent
}

#[cfg(test)]
static SNAPSHOT_TEST_STATE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(all(test, unix))]
static LAST_SNAPSHOT_STYLE_MODE: std::sync::Mutex<Option<crate::config::SnapshotStyleMode>> =
    std::sync::Mutex::new(None);

/// A fixed-capacity ring buffer for PTY output history.
pub(crate) struct RingBuffer {
    data: Vec<u8>,
    capacity: usize,
    head: usize,
    len: usize,
}

impl RingBuffer {
    pub(crate) fn new(capacity: usize) -> Self {
        Self {
            data: vec![0u8; capacity],
            capacity,
            head: 0,
            len: 0,
        }
    }

    pub(crate) fn append(&mut self, input: &[u8]) {
        let n = input.len();
        if n >= self.capacity {
            self.data[..self.capacity].copy_from_slice(&input[n - self.capacity..]);
            self.head = 0;
            self.len = self.capacity;
            return;
        }
        let tail = self.capacity - self.head;
        if n <= tail {
            self.data[self.head..self.head + n].copy_from_slice(input);
        } else {
            self.data[self.head..].copy_from_slice(&input[..tail]);
            self.data[..n - tail].copy_from_slice(&input[tail..]);
        }
        self.head = (self.head + n) % self.capacity;
        self.len = (self.len + n).min(self.capacity);
    }

    pub(crate) fn snapshot(&self, max_bytes: usize) -> Vec<u8> {
        self.snapshot_with_truncation(max_bytes).0
    }

    /// [`RingBuffer::snapshot`] plus the TRUNCATION TRUTH (r3 N08): the
    /// budget tail-cut AND the ESC-boundary alignment both remove
    /// content — the V2 body_truncated must report both, never a final
    /// length guess (an aligned tail ends up far SHORTER than the cap).
    pub(crate) fn snapshot_with_truncation(&self, max_bytes: usize) -> (Vec<u8>, bool) {
        if self.len == 0 {
            return (Vec::new(), false);
        }
        let full_len = self.len;
        let mut snap = if self.len < self.capacity {
            self.data[..self.len].to_vec()
        } else {
            let mut v = Vec::with_capacity(self.capacity);
            v.extend_from_slice(&self.data[self.head..]);
            v.extend_from_slice(&self.data[..self.head]);
            v
        };
        let mut truncated = false;
        if max_bytes > 0 && snap.len() > max_bytes {
            snap = snap[snap.len() - max_bytes..].to_vec();
            truncated = true;
        }
        // Skip leading partial escape sequence at wrap/truncation boundary
        if self.len >= self.capacity || (max_bytes > 0 && full_len > max_bytes) {
            for i in 0..snap.len().min(4096) {
                if snap[i] == 0x1b {
                    let aligned = snap[i..].to_vec();
                    return (aligned, truncated || i > 0);
                }
            }
        }
        (snap, truncated)
    }
}

pub fn normalize_snapshot_bytes(raw: &[u8], rows: u16, cols: u16, max_bytes: usize) -> Vec<u8> {
    let mut parser = vt100::Parser::new(rows.max(1), cols.max(1), VT_SCROLLBACK_ROWS);
    parser.process(raw);
    normalized_vt_snapshot(
        parser.screen(),
        max_bytes,
        crate::config::SnapshotStyleMode::Visible,
    )
}

fn collect_scrollback_plain_rows(screen: &vt100::Screen) -> Vec<Vec<u8>> {
    let mut history_screen = screen.clone();
    history_screen.set_scrollback(usize::MAX);
    let scrollback_rows = history_screen.scrollback();
    let cols = history_screen.size().1;
    let mut rows = Vec::new();

    for offset in (1..=scrollback_rows).rev() {
        history_screen.set_scrollback(offset);
        if let Some(row) = history_screen.rows_with_hyperlinks(0, cols).next() {
            rows.push(row);
        }
    }

    rows
}

fn collect_scrollback_formatted_rows(screen: &vt100::Screen) -> Vec<Vec<u8>> {
    let mut history_screen = screen.clone();
    history_screen.set_scrollback(usize::MAX);
    let scrollback_rows = history_screen.scrollback();
    let cols = history_screen.size().1;
    let mut rows = Vec::new();

    for offset in (1..=scrollback_rows).rev() {
        history_screen.set_scrollback(offset);
        if let Some(row) = history_screen
            .rows_formatted_with_hyperlinks(0, cols)
            .next()
        {
            rows.push(row);
        }
    }

    rows
}

fn collect_visible_formatted_rows(
    screen: &vt100::Screen,
    trim_trailing_blanks: bool,
) -> Vec<Vec<u8>> {
    let mut current_screen = screen.clone();
    current_screen.set_scrollback(0);
    let cols = current_screen.size().1;
    let mut rows: Vec<Vec<u8>> = current_screen
        .rows_formatted_with_hyperlinks(0, cols)
        .collect();

    if trim_trailing_blanks {
        while rows.last().is_some_and(|row| row.is_empty()) {
            rows.pop();
        }
    }

    rows
}

fn push_plain_rows(out: &mut Vec<u8>, rows: impl IntoIterator<Item = Vec<u8>>) {
    for (idx, row) in rows.into_iter().enumerate() {
        if idx > 0 {
            out.extend_from_slice(b"\r\n");
        }
        out.extend_from_slice(&row);
    }
}

fn row_starts_with_sgr(row: &[u8]) -> bool {
    if !row.starts_with(b"\x1b[") {
        return false;
    }

    for &byte in &row[2..] {
        match byte {
            b'm' => return true,
            b'0'..=b'9' | b';' | b':' | b'?' => {}
            _ => return false,
        }
    }

    false
}

fn push_formatted_rows(out: &mut Vec<u8>, rows: impl IntoIterator<Item = Vec<u8>>) {
    let mut first = true;
    let mut previous_row_needs_reset = false;

    for row in rows {
        if !first {
            if previous_row_needs_reset && !row_starts_with_sgr(&row) {
                out.extend_from_slice(ANSI_RESET);
            }
            out.extend_from_slice(b"\r\n");
        }
        previous_row_needs_reset = retained_tail_needs_reset(&row);
        out.extend_from_slice(&row);
        first = false;
    }
}

fn find_row_truncation_boundary(body: &[u8], min_start: usize) -> Option<usize> {
    if min_start == 0 {
        return Some(0);
    }

    let mut idx = min_start.saturating_sub(2);
    while idx + 1 < body.len() {
        if body[idx] == b'\r' && body[idx + 1] == b'\n' && idx + 2 >= min_start {
            return Some(idx + 2);
        }
        idx += 1;
    }

    None
}

fn truncate_snapshot_on_row_boundary(body: &[u8], max_bytes: usize) -> Vec<u8> {
    if max_bytes == 0 {
        return Vec::new();
    }
    if body.len() <= max_bytes {
        return body.to_vec();
    }

    let min_start = body.len() - max_bytes;
    let Some(start) = find_row_truncation_boundary(body, min_start) else {
        return Vec::new();
    };
    body[start..].to_vec()
}

fn retained_tail_needs_reset(body: &[u8]) -> bool {
    let row_start = body
        .windows(2)
        .rposition(|window| window == b"\r\n")
        .map(|idx| idx + 2)
        .unwrap_or(0);
    let final_row = &body[row_start..];
    if final_row.is_empty() {
        return false;
    }

    let cols = final_row.len().clamp(1, u16::MAX as usize) as u16;
    let mut parser = vt100::Parser::new(1, cols, 0);
    parser.process(final_row);
    parser.screen().attributes_formatted() != b"\x1b[m"
}

fn skip_ansi_escape(bytes: &[u8], start: usize) -> usize {
    if start + 1 >= bytes.len() {
        return bytes.len();
    }
    match bytes[start + 1] {
        b'[' => {
            let mut idx = start + 2;
            while idx < bytes.len() {
                if (0x40..=0x7e).contains(&bytes[idx]) {
                    return idx + 1;
                }
                idx += 1;
            }
            bytes.len()
        }
        b']' => {
            let mut idx = start + 2;
            while idx < bytes.len() {
                if bytes[idx] == 0x07 {
                    return idx + 1;
                }
                if bytes[idx] == 0x1b && idx + 1 < bytes.len() && bytes[idx + 1] == b'\\' {
                    return idx + 2;
                }
                idx += 1;
            }
            bytes.len()
        }
        b'P' | b'^' | b'_' | b'X' => {
            let mut idx = start + 2;
            while idx + 1 < bytes.len() {
                if bytes[idx] == 0x1b && bytes[idx + 1] == b'\\' {
                    return idx + 2;
                }
                idx += 1;
            }
            bytes.len()
        }
        _ => (start + 2).min(bytes.len()),
    }
}

fn bytes_have_visible_text_outside_ansi(bytes: &[u8]) -> bool {
    let mut idx = 0;
    while idx < bytes.len() {
        match bytes[idx] {
            0x1b => idx = skip_ansi_escape(bytes, idx),
            b'\t' | b'\r' | b'\n' | 0x00..=0x1f | 0x7f | b' ' => idx += 1,
            _ => return true,
        }
    }
    false
}

fn csi_sequence_end(bytes: &[u8], start: usize) -> Option<usize> {
    if start + 1 >= bytes.len() || bytes[start] != 0x1b || bytes[start + 1] != b'[' {
        return None;
    }
    let mut idx = start + 2;
    while idx < bytes.len() {
        if (0x40..=0x7e).contains(&bytes[idx]) {
            return Some(idx + 1);
        }
        idx += 1;
    }
    None
}

fn csi_is_raw_replay_anchor(bytes: &[u8], start: usize, end: usize) -> bool {
    let final_byte = bytes[end - 1];
    let params = &bytes[start + 2..end - 1];
    match final_byte {
        b'J' => params == b"2" || params == b"3",
        b'h' => {
            let params = std::str::from_utf8(params).unwrap_or_default();
            params
                .split(';')
                .any(|param| matches!(param, "?47" | "?1047" | "?1049" | "?2026"))
        }
        _ => false,
    }
}

fn last_raw_replay_anchor_end(bytes: &[u8]) -> Option<usize> {
    let mut idx = 0;
    let mut last = None;
    while idx < bytes.len() {
        if bytes[idx] != 0x1b {
            idx += 1;
            continue;
        }
        if idx + 1 < bytes.len() && bytes[idx + 1] == b'c' {
            last = Some(idx + 2);
            idx += 2;
            continue;
        }
        if let Some(end) = csi_sequence_end(bytes, idx) {
            if csi_is_raw_replay_anchor(bytes, idx, end) {
                last = Some(end);
            }
            idx = end;
            continue;
        }
        idx = skip_ansi_escape(bytes, idx);
    }
    last
}

pub(crate) fn normalized_snapshot_is_structurally_blank(snapshot: &[u8]) -> bool {
    !bytes_have_visible_text_outside_ansi(snapshot)
}

pub(crate) fn raw_tail_has_visible_text_after_replay_anchor(raw: &[u8]) -> bool {
    let Some(start) = last_raw_replay_anchor_end(raw) else {
        return false;
    };
    bytes_have_visible_text_outside_ansi(&raw[start..])
}

/// The mode-switch prefix that restores a replayed snapshot's terminal
/// state (alternate buffer + input modes) before any cell content lands.
/// Empty when the terminal is in its default mode.
///
/// Browser snapshot replay resets xterm before applying the snapshot bytes.
/// A fullscreen TUI therefore needs its alternate buffer and input modes
/// serialized alongside the cells; otherwise attach looks correct but
/// wheel/mouse input stays disabled until the program redraws itself. This
/// prefix is derived from the resident parser's screen — the ONLY source
/// that still knows the modes once the raw ring buffer has overwritten the
/// original switch sequences (a busy agent session churns 256 KiB in
/// minutes).
pub(crate) fn snapshot_mode_prefix(screen: &vt100::Screen) -> Vec<u8> {
    let alternate_screen = screen.alternate_screen();
    let has_non_default_input_mode = alternate_screen
        || screen.application_keypad()
        || screen.application_cursor()
        || screen.bracketed_paste()
        || screen.mouse_protocol_mode() != vt100::MouseProtocolMode::None
        || screen.mouse_protocol_encoding() != vt100::MouseProtocolEncoding::Default;
    if !has_non_default_input_mode {
        return Vec::new();
    }
    let mut prefix = Vec::new();
    if alternate_screen {
        prefix.extend_from_slice(b"\x1b[?1049h");
    }
    prefix.extend_from_slice(&screen.input_mode_formatted());
    prefix
}

/// Prepend the mode prefix to a raw ring-buffer snapshot fallback. The raw
/// bytes no longer contain the original mode switches (the 256 KiB ring
/// overwrites them long before attach), so without this the replayed xterm
/// stays in the normal buffer and fullscreen TUI touch scrolling silently
/// breaks while PgUp/PgDn (pure keyboard path) keeps working.
pub(crate) fn attach_snapshot_mode_prefix(mut raw: Vec<u8>, mode_prefix: &[u8]) -> Vec<u8> {
    if mode_prefix.is_empty() || raw.is_empty() {
        return raw;
    }
    let mut out = mode_prefix.to_vec();
    out.append(&mut raw);
    out
}

pub(crate) fn normalized_vt_snapshot(
    screen: &vt100::Screen,
    max_bytes: usize,
    style_mode: crate::config::SnapshotStyleMode,
) -> Vec<u8> {
    normalized_vt_snapshot_with_truncation(screen, max_bytes, style_mode, true).0
}

/// [`normalized_vt_snapshot`] plus the TRUNCATION TRUTH (r2 R14): true
/// when the budget actually removed content — a body trimmed to whole
/// rows can end up SHORTER than the budget, so "filled the budget" was a
/// false negative. The V2 BEGIN's body_truncated must report what the
/// trimmer did, never a length guess.
/// `include_mode_prefix` (M5): the legacy path attaches vt100's
/// `snapshot_mode_prefix` to the front, as every pre-V2 consumer expects.
/// The V2 path passes false — the V2 prefix partition is generated from
/// the TRACKER's xterm-semantics mode end-state instead (codex M5 r2 N1:
/// vt100's mouse clearing and focus encoding diverge from xterm), and
/// the body must not re-carry the substrate prefix.
pub(crate) fn normalized_vt_snapshot_with_truncation(
    screen: &vt100::Screen,
    max_bytes: usize,
    style_mode: crate::config::SnapshotStyleMode,
    include_mode_prefix: bool,
) -> (Vec<u8>, bool) {
    #[cfg(all(test, unix))]
    {
        *LAST_SNAPSHOT_STYLE_MODE.lock().unwrap() = Some(style_mode);
    }
    #[cfg(not(all(test, unix)))]
    let _ = style_mode;

    let clear_prefix = b"\x1b[3J\x1b[2J\x1b[H";
    // The prefix carries the alternate-buffer switch AND the input modes.
    let mode_prefix = if include_mode_prefix {
        snapshot_mode_prefix(screen)
    } else {
        Vec::new()
    };
    let mut body = Vec::new();

    match style_mode {
        crate::config::SnapshotStyleMode::Visible => {
            let history_rows = collect_scrollback_plain_rows(screen);
            let visible_rows = collect_visible_formatted_rows(screen, history_rows.is_empty());

            push_plain_rows(&mut body, history_rows);
            if !body.is_empty() && !visible_rows.is_empty() {
                body.extend_from_slice(b"\r\n");
            }
            push_formatted_rows(&mut body, visible_rows);
        }
        crate::config::SnapshotStyleMode::Full => {
            let mut rows = collect_scrollback_formatted_rows(screen);
            let has_history = !rows.is_empty();
            rows.extend(collect_visible_formatted_rows(screen, !has_history));
            push_formatted_rows(&mut body, rows);
        }
    }

    let (cursor_row, cursor_col) = screen.cursor_position();
    let cup = format!("\x1b[{};{}H", cursor_row + 1, cursor_col + 1);

    // N10 (gitea#8): the tail must RE-ESTABLISH the parser's current pen
    // state, not flatten it to default — a styled session replayed with a
    // bare ESC[m tail renders subsequent live output unstyled (the same
    // state-loss family as the alternate-buffer mode bytes).
    // `attributes_formatted` emits reset-to-default + the diff to the
    // CURRENT attrs; when the pen is default that is exactly `ESC[m`,
    // byte-compatible with the old tail.
    let mut reset: Option<Vec<u8>> = None;
    let mut budget_truncated = false;
    let mut attrs_tail = screen.attributes_formatted();
    // OSC 8 is independent of SGR. Row paint closes its links; restore the
    // sample-time link pen so subsequent live label fragments keep their URI.
    attrs_tail.extend_from_slice(&screen.hyperlink_formatted());
    let attrs_tail_len = attrs_tail.len();
    // F20 (codex M3 review): the decision belongs to the SAMPLE-TIME pen,
    // not to whether the body happens to carry styling. `plain ESC[31m`
    // leaves the pen red with a plain body — a body-only check skipped
    // the tail and later unstyled live output rendered default. A default
    // pen formats as exactly `ESC[m` (the byte-compatible old tail), so
    // "not that" is the non-default test.
    let pen_non_default = attrs_tail.as_slice() != b"\x1b[m";
    let needs_pen_tail = |body: &[u8]| retained_tail_needs_reset(body) || pen_non_default;
    if max_bytes > 0 {
        let required = mode_prefix.len() + cup.len();
        if max_bytes < required {
            return (Vec::new(), false);
        }

        let before = body.len();
        body = truncate_snapshot_on_row_boundary(&body, max_bytes - required);
        budget_truncated |= body.len() < before;
        if needs_pen_tail(&body) {
            if max_bytes < required + attrs_tail_len {
                return (Vec::new(), true);
            }
            let before = body.len();
            body = truncate_snapshot_on_row_boundary(&body, max_bytes - required - attrs_tail_len);
            budget_truncated |= body.len() < before;
            if needs_pen_tail(&body) {
                reset = Some(attrs_tail.clone());
            }
        }
    } else if needs_pen_tail(&body) {
        reset = Some(attrs_tail.clone());
    }

    let mut out = Vec::new();
    out.extend_from_slice(&mode_prefix);
    if max_bytes == 0
        || mode_prefix.len()
            + clear_prefix.len()
            + body.len()
            + cup.len()
            + reset.as_deref().map_or(0, |seq| seq.len())
            <= max_bytes
    {
        out.extend_from_slice(clear_prefix);
    }
    out.extend_from_slice(&body);
    if let Some(reset) = &reset {
        out.extend_from_slice(reset);
    }
    out.extend_from_slice(cup.as_bytes());

    (out, budget_truncated)
}

#[cfg(test)]
pub(crate) fn lock_snapshot_test_state_for_test() -> std::sync::MutexGuard<'static, ()> {
    SNAPSHOT_TEST_STATE_LOCK.lock().unwrap()
}

#[cfg(all(test, unix))]
pub(crate) use unix::set_blank_snapshot_resize_heal_hook;

#[cfg(all(test, unix))]
pub(crate) fn take_last_snapshot_style_mode_for_test() -> Option<crate::config::SnapshotStyleMode> {
    LAST_SNAPSHOT_STYLE_MODE.lock().unwrap().take()
}

pub(crate) fn resolve_spawn_cwd<'a>(
    cwd: &'a str,
    home: &'a std::path::Path,
) -> &'a std::path::Path {
    if cwd.trim().is_empty() {
        home
    } else {
        std::path::Path::new(cwd)
    }
}

pub(crate) fn spawn_home_dir() -> Option<std::path::PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("USERPROFILE").map(std::path::PathBuf::from)
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("HOME").map(std::path::PathBuf::from)
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn build_windows_conhost_args(
    cmd: &str,
    args: &[String],
    cols: u16,
    rows: u16,
) -> Vec<String> {
    let mut conhost_args = vec![
        "--headless".to_string(),
        "--width".to_string(),
        cols.to_string(),
        "--height".to_string(),
        rows.to_string(),
        "--".to_string(),
        cmd.to_string(),
    ];
    conhost_args.extend(args.iter().cloned());
    conhost_args
}

// ── Stale mouse-report stripping (TUI exit residue, 2026-11-11) ─────────
// When a TUI that enabled mouse tracking exits, its restore sequence only
// tells the TERMINAL to stop REPORTING; reports already in flight on the
// input path (browser → omtc → PTY) still land in the PTY input queue with
// no reader left but the shell, which echoes them as garbage
// (`^[[<81;16;28M`, demo-server field report 2026-11-11). While the drop
// window is open (see `PtySession::stale_mouse_drop_open`, unix.rs) this
// filter removes byte runs that are exactly SGR mouse reports
// (`ESC [ < Cb ; Cx ; Cy (M|m)`) — the only mouse format a modern TUI
// negotiates (1006/1016) and the only one xterm.js emits for them. The
// X10 legacy format (`ESC M` + 3 raw bytes) is deliberately NOT stripped:
// it is byte-identical to real keyboard input (an ESC followed by M) and
// no common TUI uses it.

/// Length of a complete SGR mouse report following the `ESC [ <` prefix
/// (three `;`-separated digit fields, terminated by `M` press / `m`
/// release — xterm.js's exact emission shape). `None` when the bytes do
/// not form one.
#[cfg_attr(windows, allow(dead_code))]
fn sgr_report_len(tail: &[u8]) -> Option<usize> {
    let mut i = 0;
    for field in 0..3 {
        let start = i;
        while i < tail.len() && tail[i].is_ascii_digit() {
            i += 1;
        }
        if i == start {
            return None; // empty numeric field
        }
        if field < 2 {
            if i < tail.len() && tail[i] == b';' {
                i += 1;
            } else {
                return None;
            }
        }
    }
    if i < tail.len() && (tail[i] == b'M' || tail[i] == b'm') {
        Some(i + 1)
    } else {
        None
    }
}

/// Dangling `ESC [ <` parameter prefix that ran to the END of the buffer
/// and could still complete into a report (at most three non-empty numeric
/// fields, no terminator yet): inside the drop window that is a report
/// split across writes — the remainder of the buffer is dropped with it.
/// Anything that could NOT complete into the three-field shape (an empty
/// field, a fourth field, a non-parameter byte) is left verbatim.
#[cfg_attr(windows, allow(dead_code))]
fn is_dangling_sgr_params(tail: &[u8]) -> bool {
    let mut digits = 0;
    let mut seps = 0;
    let mut field_has_digit = false;
    for &b in tail {
        if b.is_ascii_digit() {
            digits += 1;
            field_has_digit = true;
        } else if b == b';' {
            if !field_has_digit {
                return false; // empty field — can never complete
            }
            seps += 1;
            if seps > 2 {
                return false; // a fourth field can never complete
            }
            field_has_digit = false;
        } else {
            return false;
        }
    }
    digits > 0 && field_has_digit
}

/// Remove SGR mouse reports from `buf`. Returns `None` when nothing
/// matched (the common case stays allocation-free), `Some(vec![])` when
/// the whole buffer was reports, otherwise the kept bytes.
// Windows: the legacy ConPTY path has no mode tracker to open the drop
// window, so the filter is wired on unix only (`PtySession::write_input`).
#[cfg_attr(windows, allow(dead_code))]
pub(crate) fn strip_stale_mouse_reports(buf: &[u8]) -> Option<Vec<u8>> {
    let mut i = 0;
    let mut out = Vec::new();
    let mut stripped = false;
    while i < buf.len() {
        // `ESC [ <` needs 3 bytes; shorter tails cannot start a report.
        if buf[i] == 0x1b && buf.len() - i > 3 && buf[i + 1] == b'[' && buf[i + 2] == b'<' {
            match sgr_report_len(&buf[i + 3..]) {
                Some(len) => {
                    i += 3 + len;
                    stripped = true;
                    continue;
                }
                None => {
                    if is_dangling_sgr_params(&buf[i + 3..]) {
                        // Split report: drop through to the end of the
                        // buffer and stop.
                        stripped = true;
                        break;
                    }
                }
            }
        }
        out.push(buf[i]);
        i += 1;
    }
    if stripped {
        Some(out)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::strip_stale_mouse_reports;

    #[test]
    fn strips_sgr_reports_and_keeps_surrounding_input() {
        let mut input: Vec<u8> = b"l".to_vec();
        input.extend_from_slice(b"\x1b[<81;16;28M");
        input.extend_from_slice(b"\x1b[<0;1;1m"); // press-release pair (release ends 'm')
        input.extend_from_slice(b"s\r");
        let out = strip_stale_mouse_reports(&input).expect("reports stripped");
        assert_eq!(out, b"ls\r");
    }

    #[test]
    fn whole_buffer_of_reports_strips_to_empty() {
        let input = b"\x1b[<81;16;28M\x1b[<81;16;29M";
        let out = strip_stale_mouse_reports(input).expect("stripped");
        assert!(out.is_empty());
    }

    #[test]
    fn plain_keyboard_input_is_untouched_and_allocation_free() {
        // No ESC at all.
        assert_eq!(strip_stale_mouse_reports(b"ls -la\r"), None);
        // ESC sequences that are not SGR reports stay byte-identical.
        let arrow = b"\x1b[A\x1b[B";
        assert_eq!(strip_stale_mouse_reports(arrow), None);
        // ESC M (X10 shape) is real keyboard input — never stripped.
        let esc_m = b"\x1bM";
        assert_eq!(strip_stale_mouse_reports(esc_m), None);
    }

    #[test]
    fn malformed_prefixes_are_kept_verbatim() {
        // `ESC[<` followed by non-parameter bytes is not a report.
        let odd = b"\x1b[<q";
        assert_eq!(strip_stale_mouse_reports(odd), None);
        // Two fields only — xterm.js never emits this; keep it.
        let two = b"\x1b[<32;10M";
        assert_eq!(strip_stale_mouse_reports(two), None);
        // Empty numeric field.
        let empty = b"\x1b[<;16;28M";
        assert_eq!(strip_stale_mouse_reports(empty), None);
    }

    #[test]
    fn dangling_prefix_must_still_be_able_to_complete() {
        // Could complete into a report: dropped (codex review P2 scope).
        let mut head: Vec<u8> = b"x".to_vec();
        head.extend_from_slice(b"\x1b[<81;16");
        assert_eq!(strip_stale_mouse_reports(&head).unwrap(), b"x");
        let mut head2: Vec<u8> = b"\x1b[<81".to_vec();
        head2.extend_from_slice(b";16;2");
        assert!(strip_stale_mouse_reports(&head2).unwrap().is_empty());
        // Can never complete: empty first field / a fourth field — kept.
        let bad_empty: Vec<u8> = b"\x1b[<;1".to_vec();
        assert_eq!(strip_stale_mouse_reports(&bad_empty), None);
        let bad_four: Vec<u8> = b"\x1b[<1;2;3;4".to_vec();
        assert_eq!(strip_stale_mouse_reports(&bad_four), None);
    }

    #[test]
    fn dangling_param_prefix_at_buffer_end_is_dropped() {
        // A report split at the write boundary: keep only what preceded it.
        // (xterm.js emits each report in one onData, so this is defensive;
        // the continuation fragment — which has no ESC prefix of its own —
        // is indistinguishable from input and kept, see test below.)
        let mut input: Vec<u8> = b"x".to_vec();
        input.extend_from_slice(b"\x1b[<81;16");
        let out = strip_stale_mouse_reports(&input).expect("dangling prefix dropped");
        assert_eq!(out, b"x");
        // The bare continuation (no ESC[< prefix) cannot be recognized.
        assert_eq!(strip_stale_mouse_reports(b";28M"), None);
    }

    #[test]
    fn normalized_snapshot_preserves_hyperlinks_in_both_style_modes_and_live_tail() {
        let _test_state_guard = lock_snapshot_test_state_for_test();
        for mode in [
            crate::config::SnapshotStyleMode::Visible,
            crate::config::SnapshotStyleMode::Full,
        ] {
            let mut p = vt100::Parser::new(3, 24, 20);
            p.process(b"\x1b[31m\x1b]8;;https://example.com/history\x07history\x1b]8;;\x07\x1b[m\r\nsecond\r\nthird\r\n");
            p.process(b"\x1b]8;;https://example.com/live\x1b\\label");
            let snapshot = normalized_vt_snapshot(p.screen(), 0, mode);
            let mut replay = vt100::Parser::new(3, 24, 20);
            replay.process(&snapshot);
            assert_eq!(
                replay.screen().hyperlink(2, 0),
                Some("https://example.com/live")
            );
            replay.process(b" more\x1b]8;;\x07 plain");
            assert_eq!(
                replay.screen().hyperlink(2, 9),
                Some("https://example.com/live")
            );
            assert_eq!(replay.screen().hyperlink(2, 11), None);
            replay.screen_mut().set_scrollback(usize::MAX);
            assert_eq!(
                replay.screen().hyperlink(0, 0),
                Some("https://example.com/history")
            );
            let expected_color = if matches!(mode, crate::config::SnapshotStyleMode::Full) {
                vt100::Color::Idx(1)
            } else {
                vt100::Color::Default
            };
            assert_eq!(
                replay.screen().cell(0, 0).unwrap().fgcolor(),
                expected_color
            );
        }
    }

    #[test]
    fn normalized_snapshot_hyperlinks_respect_budget_and_alternate_screen() {
        let _test_state_guard = lock_snapshot_test_state_for_test();
        let mut p = vt100::Parser::new(3, 24, 20);
        p.process(b"normal\x1b[?1049h\x1b]8;;https://example.com/alternate\x07label\x1b]8;;\x07");
        let snapshot =
            normalized_vt_snapshot(p.screen(), 0, crate::config::SnapshotStyleMode::Visible);
        let mut replay = vt100::Parser::new(3, 24, 20);
        replay.process(&snapshot);
        assert!(replay.screen().alternate_screen());
        assert_eq!(
            replay.screen().hyperlink(0, 0),
            Some("https://example.com/alternate")
        );
        assert!(replay.screen().hyperlink_formatted().is_empty());
        for budget in [1, 32, 64, 96, 128] {
            let bytes = normalized_vt_snapshot(
                p.screen(),
                budget,
                crate::config::SnapshotStyleMode::Visible,
            );
            assert!(bytes.len() <= budget);
            let mut replay = vt100::Parser::new(3, 24, 20);
            replay.process(&bytes);
            assert!(
                replay.screen().hyperlink_formatted().is_empty(),
                "closed targets stay closed after truncation"
            );
        }
        p.process(b"\x1b]8;;https://example.com/open\x07");
        let (row, col) = p.screen().cursor_position();
        let budget = super::snapshot_mode_prefix(p.screen()).len()
            + format!("\x1b[{};{}H", row + 1, col + 1).len()
            + 1;
        let (bytes, truncated) = normalized_vt_snapshot_with_truncation(
            p.screen(),
            budget,
            crate::config::SnapshotStyleMode::Visible,
            true,
        );
        assert!(
            bytes.is_empty() && truncated,
            "do not emit an unrecoverable open pen with an insufficient budget"
        );
    }

    /// F20 (codex M3 review): a plain body sampled while the pen is
    /// non-default must still re-establish the pen — the body-only check
    /// used to skip the tail and unstyled live output rendered default.
    #[test]
    fn n10_plain_body_with_non_default_pen_restores_the_pen() {
        let mut parser = vt100::Parser::new(24, 80, super::VT_SCROLLBACK_ROWS);
        parser.process(b"plain\x1b[31m"); // body plain, pen RED at sample time
        let snap = normalized_vt_snapshot(
            parser.screen(),
            0,
            crate::config::SnapshotStyleMode::Visible,
        );
        assert!(
            snap.windows(3).any(|w| w == b"lai"),
            "body kept: {:?}",
            String::from_utf8_lossy(&snap)
        );
        assert!(
            snap.windows(5).any(|w| w == b"\x1b[31m"),
            "the red pen is re-established in the tail: {:?}",
            String::from_utf8_lossy(&snap)
        );
        // And a fully default pen keeps the bare byte-compatible tail.
        let mut parser = vt100::Parser::new(24, 80, super::VT_SCROLLBACK_ROWS);
        parser.process(b"plain");
        let snap = normalized_vt_snapshot(
            parser.screen(),
            0,
            crate::config::SnapshotStyleMode::Visible,
        );
        assert!(!snap.windows(5).any(|w| w == b"\x1b[31m"));
    }

    use super::*;

    #[test]
    fn windows_resize_confirmation_uses_final_geometry_after_setup_failure() {
        assert!(windows_resize_was_applied(
            (80, 24),
            Some((80, 24)),
            [false, true, true],
            true,
        ));
    }

    #[test]
    fn windows_resize_confirmation_rejects_mismatched_final_geometry() {
        assert!(!windows_resize_was_applied(
            (80, 24),
            Some((120, 24)),
            [true, true, true],
            true,
        ));
    }

    #[test]
    fn resolve_spawn_cwd_empty_uses_home() {
        let home = std::path::Path::new("/Users/alice");
        assert_eq!(resolve_spawn_cwd("", home), home);
    }

    #[test]
    fn resolve_spawn_cwd_whitespace_uses_home() {
        let home = std::path::Path::new("/home/alice");
        assert_eq!(resolve_spawn_cwd("   ", home), home);
    }

    #[test]
    fn resolve_spawn_cwd_explicit_path_wins() {
        let home = std::path::Path::new("/home/alice");
        assert_eq!(
            resolve_spawn_cwd("/tmp/project", home),
            std::path::Path::new("/tmp/project")
        );
    }

    #[test]
    fn windows_conhost_args_keep_child_command_and_args_separate() {
        let args = vec!["/Q".to_string(), "/K".to_string()];

        let built = build_windows_conhost_args("cmd.exe", &args, 120, 40);

        assert_eq!(
            built,
            vec![
                "--headless".to_string(),
                "--width".to_string(),
                "120".to_string(),
                "--height".to_string(),
                "40".to_string(),
                "--".to_string(),
                "cmd.exe".to_string(),
                "/Q".to_string(),
                "/K".to_string(),
            ]
        );
    }

    #[test]
    fn normalized_vt_snapshot_keeps_history_and_current_screen() {
        let _test_state_guard = lock_snapshot_test_state_for_test();
        let mut parser = vt100::Parser::new(3, 20, 20);
        parser.process(b"first\r\nsecond\r\nthird\r\nfourth");

        let snapshot = normalized_vt_snapshot(
            parser.screen(),
            0,
            crate::config::SnapshotStyleMode::Visible,
        );
        let mut replay = vt100::Parser::new(3, 20, 20);
        replay.process(&snapshot);
        let mut screen = replay.screen().clone();
        screen.set_scrollback(usize::MAX);

        assert!(screen.contents().contains("first"));
        screen.set_scrollback(0);
        assert!(screen.contents().contains("fourth"));
    }

    #[test]
    fn attach_snapshot_mode_prefix_restores_lost_alt_state() {
        let _test_state_guard = lock_snapshot_test_state_for_test();
        // A resident parser that SAW the full sequence knows the modes...
        let mut resident = vt100::Parser::new(4, 20, 20);
        resident.process(b"\x1b[?1049h\x1b[?1002h\x1b[?1006h\x1b[?2004h");
        resident.process(b"fullscreen body");
        let prefix = snapshot_mode_prefix(resident.screen());
        assert!(!prefix.is_empty());

        // ...while the raw ring fallback bytes have long since overwritten
        // the switch sequences (only the drawn cells remain), so replaying
        // them alone parks the viewer in the normal buffer.
        let raw = b"fullscreen body".to_vec();
        let mut bare = vt100::Parser::new(4, 20, 20);
        bare.process(&raw);
        assert!(!bare.screen().alternate_screen());

        // The fallback path re-attaches the prefix, and the replay recovers
        // both the alternate buffer and the input modes.
        let seeded = attach_snapshot_mode_prefix(raw, &prefix);
        let mut replay = vt100::Parser::new(4, 20, 20);
        replay.process(&seeded);
        assert!(replay.screen().alternate_screen());
        assert_eq!(
            replay.screen().mouse_protocol_mode(),
            vt100::MouseProtocolMode::ButtonMotion
        );
        assert_eq!(
            replay.screen().mouse_protocol_encoding(),
            vt100::MouseProtocolEncoding::Sgr
        );
        assert!(replay.screen().bracketed_paste());
        assert!(replay.screen().contents().contains("fullscreen body"));

        // Default-mode terminals and empty raw bytes pass through untouched.
        let normal = vt100::Parser::new(4, 20, 20);
        assert!(snapshot_mode_prefix(normal.screen()).is_empty());
        assert_eq!(
            attach_snapshot_mode_prefix(b"plain".to_vec(), b""),
            b"plain".to_vec()
        );
        assert!(attach_snapshot_mode_prefix(Vec::new(), &prefix).is_empty());
    }

    #[test]
    fn normalized_vt_snapshot_restores_fullscreen_tui_input_modes() {
        let _test_state_guard = lock_snapshot_test_state_for_test();
        let mut parser = vt100::Parser::new(4, 20, 20);
        parser.process(b"\x1b[?1049h\x1b[?1h\x1b[?2004h\x1b[?1002h\x1b[?1006hfullscreen");

        let snapshot = normalized_vt_snapshot(
            parser.screen(),
            0,
            crate::config::SnapshotStyleMode::Visible,
        );
        let mut replay = vt100::Parser::new(4, 20, 20);
        replay.process(&snapshot);

        assert!(replay.screen().alternate_screen());
        assert!(replay.screen().application_cursor());
        assert!(replay.screen().bracketed_paste());
        assert_eq!(
            replay.screen().mouse_protocol_mode(),
            vt100::MouseProtocolMode::ButtonMotion
        );
        assert_eq!(
            replay.screen().mouse_protocol_encoding(),
            vt100::MouseProtocolEncoding::Sgr
        );
        assert!(replay.screen().contents().contains("fullscreen"));
    }

    #[test]
    fn normalized_vt_snapshot_collapses_cursor_redraw_into_one_screen() {
        let _test_state_guard = lock_snapshot_test_state_for_test();
        let mut parser = vt100::Parser::new(4, 20, 20);
        parser.process(b"prompt\r\nold line\r\n\x1b[1Anew line");

        let snapshot = normalized_vt_snapshot(
            parser.screen(),
            0,
            crate::config::SnapshotStyleMode::Visible,
        );
        let mut replay = vt100::Parser::new(4, 20, 20);
        replay.process(&snapshot);
        let contents = replay.screen().contents();

        assert!(contents.contains("new line"));
        assert!(!contents.contains("old line"));
    }

    #[test]
    fn normalized_vt_snapshot_trailing_blanks_do_not_scroll_visible_prompt() {
        let _test_state_guard = lock_snapshot_test_state_for_test();
        let mut parser = vt100::Parser::new(3, 20, 5);
        parser.process(b"prompt");

        let snapshot = normalized_vt_snapshot(
            parser.screen(),
            0,
            crate::config::SnapshotStyleMode::Visible,
        );
        assert!(
            !snapshot.ends_with(b"\r\n"),
            "snapshot must not serialize implicit trailing blank rows as CRLF output: {:?}",
            String::from_utf8_lossy(&snapshot)
        );

        let mut replay = vt100::Parser::new(3, 20, 5);
        replay.process(&snapshot);
        let mut screen = replay.screen().clone();
        screen.set_scrollback(0);

        assert!(
            screen.contents().contains("prompt"),
            "visible replayed screen lost the only non-empty row; snapshot={:?}",
            String::from_utf8_lossy(&snapshot)
        );
    }

    #[test]
    fn normalized_vt_snapshot_keeps_scrollback_out_of_visible_rows_after_prompt_repaint() {
        let _test_state_guard = lock_snapshot_test_state_for_test();
        let mut parser = vt100::Parser::new(5, 30, 20);
        parser.process(
            b"history-one\r\nhistory-two\r\nhistory-three\r\nhistory-four\r\nhistory-five\r\n\x1b[2J\x1b[Hprompt$ ",
        );
        let mut history_screen = parser.screen().clone();
        history_screen.set_scrollback(usize::MAX);
        assert!(
            history_screen.scrollback() > 0,
            "test setup must include scrollback history"
        );
        assert_eq!(parser.screen().cursor_position(), (0, 8));

        let snapshot = normalized_vt_snapshot(
            parser.screen(),
            0,
            crate::config::SnapshotStyleMode::Visible,
        );
        let mut replay = vt100::Parser::new(5, 30, 20);
        replay.process(&snapshot);
        replay.process(b"\r\x1b[Kprompt$ ");
        let mut screen = replay.screen().clone();
        screen.set_scrollback(0);
        let cols = screen.size().1;
        let visible_rows: Vec<String> = screen.rows(0, cols).collect();

        assert_eq!(visible_rows.first().map(String::as_str), Some("prompt$ "));
        assert!(
            visible_rows.iter().skip(1).all(|row| row.is_empty()),
            "snapshot replay must not leave stale content below a top-row prompt repaint; rows={visible_rows:?}, snapshot={:?}",
            String::from_utf8_lossy(&snapshot)
        );
        screen.set_scrollback(usize::MAX);
        let rows_with_history: Vec<String> = screen.rows(0, cols).collect();
        assert!(
            rows_with_history
                .iter()
                .any(|row| row.contains("history-one")),
            "scrollback history must remain available after replay; rows={rows_with_history:?}, snapshot={:?}",
            String::from_utf8_lossy(&snapshot)
        );
    }

    #[test]
    fn normalized_vt_snapshot_full_mode_keeps_scrollback_out_of_visible_rows_after_prompt_repaint()
    {
        let _test_state_guard = lock_snapshot_test_state_for_test();
        let mut parser = vt100::Parser::new(5, 30, 20);
        parser.process(
            b"\x1b[31mhistory-one\x1b[0m\r\nhistory-two\r\nhistory-three\r\nhistory-four\r\nhistory-five\r\n\x1b[2J\x1b[Hprompt$ ",
        );
        let mut history_screen = parser.screen().clone();
        history_screen.set_scrollback(usize::MAX);
        assert!(
            history_screen.scrollback() > 0,
            "test setup must include scrollback history"
        );
        assert_eq!(parser.screen().cursor_position(), (0, 8));

        let snapshot =
            normalized_vt_snapshot(parser.screen(), 0, crate::config::SnapshotStyleMode::Full);
        let mut replay = vt100::Parser::new(5, 30, 20);
        replay.process(&snapshot);
        replay.process(b"\r\x1b[Kprompt$ ");
        let mut screen = replay.screen().clone();
        screen.set_scrollback(0);
        let cols = screen.size().1;
        let visible_rows: Vec<String> = screen.rows(0, cols).collect();

        assert_eq!(visible_rows.first().map(String::as_str), Some("prompt$ "));
        assert!(
            visible_rows.iter().skip(1).all(|row| row.is_empty()),
            "full snapshot replay must not leave stale content below a top-row prompt repaint; rows={visible_rows:?}, snapshot={:?}",
            String::from_utf8_lossy(&snapshot)
        );
        screen.set_scrollback(usize::MAX);
        let rows_with_history: Vec<String> = screen.rows(0, cols).collect();
        assert!(
            rows_with_history
                .iter()
                .any(|row| row.contains("history-one")),
            "full snapshot scrollback history must remain available after replay; rows={rows_with_history:?}, snapshot={:?}",
            String::from_utf8_lossy(&snapshot)
        );
    }

    /// N10 (gitea#8): a styled pen at snapshot time must be RE-ESTABLISHED
    /// by the tail, not flattened — the tail carries the current SGR diff
    /// (and stays a bare reset when the pen is default, byte-compatible
    /// with the old behavior).
    #[test]
    fn normalized_vt_snapshot_tail_reestablishes_the_current_pen() {
        let _test_state_guard = lock_snapshot_test_state_for_test();
        let mut parser = vt100::Parser::new(3, 20, 5);
        parser.process(b"\x1b[31mred\x1b[1mbold text");

        let snapshot = normalized_vt_snapshot(
            parser.screen(),
            0,
            crate::config::SnapshotStyleMode::Visible,
        );
        let text = String::from_utf8_lossy(&snapshot);
        // The tail sits between the body and the final CUP: it must carry
        // red+bold, so a viewer replaying this snapshot continues live
        // output in the SAME pen instead of the default.
        let has_bold_red_tail = text.matches("\x1b[1;31m").count() >= 1
            || (text.contains("\x1b[31m") && text.contains("\x1b[1m"));
        assert!(
            has_bold_red_tail,
            "styled session tail must rebuild the pen: {:?}",
            text
        );

        // Default pen: the tail is the plain reset, unchanged.
        let mut plain = vt100::Parser::new(3, 20, 5);
        plain.process(b"plain text");
        let plain_snapshot =
            normalized_vt_snapshot(plain.screen(), 0, crate::config::SnapshotStyleMode::Visible);
        let plain_text = String::from_utf8_lossy(&plain_snapshot);
        assert!(
            !plain_text.contains("\x1b[31m") && !plain_text.contains("\x1b[1m"),
            "default pen keeps a reset-only tail: {:?}",
            plain_text
        );
    }

    #[test]
    fn normalized_vt_snapshot_preserves_cursor_line_trailing_space() {
        let _test_state_guard = lock_snapshot_test_state_for_test();
        let mut parser = vt100::Parser::new(3, 20, 5);
        parser.process(b"prompt$ ");

        let snapshot = normalized_vt_snapshot(
            parser.screen(),
            0,
            crate::config::SnapshotStyleMode::Visible,
        );
        let text = String::from_utf8_lossy(&snapshot);

        assert!(
            text.contains("prompt$ "),
            "snapshot must preserve a real trailing prompt space: {:?}",
            text
        );
        assert!(
            text.ends_with("\x1b[1;9H"),
            "snapshot must end with cursor CUP after the prompt: {:?}",
            text
        );
    }

    #[test]
    fn normalize_snapshot_bytes_parses_raw_tui_redraw() {
        let _test_state_guard = lock_snapshot_test_state_for_test();
        let snapshot = normalize_snapshot_bytes(b"prompt\r\nold line\r\n\x1b[1Anew line", 4, 20, 0);
        let mut replay = vt100::Parser::new(4, 20, 20);
        replay.process(&snapshot);
        let contents = replay.screen().contents();

        assert!(contents.contains("new line"));
        assert!(!contents.contains("old line"));
    }

    /// Verify the vt100 set_size cursor clamping behavior that the
    /// PtySession::resize() fixup compensates for.
    #[test]
    fn vt_set_size_shrink_grow_clamps_cursor() {
        let mut parser = vt100::Parser::new(24, 80, 100);
        // Move cursor to the bottom row (row 23, 0-indexed).
        parser.process(b"\x1b[24;1H");
        assert_eq!(parser.screen().cursor_position(), (23, 0));

        // Shrink: cursor clamped to new bottom (row 3).
        parser.screen_mut().set_size(4, 80);
        assert_eq!(parser.screen().cursor_position(), (3, 0));

        // Grow WITHOUT fixup: cursor stays at row 3 — this is the bug.
        parser.screen_mut().set_size(24, 80);
        assert_eq!(
            parser.screen().cursor_position().0,
            3,
            "vt100 crate leaves cursor stranded after grow"
        );
    }

    /// The fixup logic (same as PtySession::resize) should reposition the
    /// cursor to the new bottom when the old cursor was at old_rows - 1.
    #[test]
    fn resize_fixup_repositions_cursor_after_shrink_grow() {
        let mut parser = vt100::Parser::new(24, 80, 100);
        parser.process(b"\x1b[24;10H");
        assert_eq!(parser.screen().cursor_position(), (23, 9));

        // Simulate shrink to 4 rows (as PtySession::resize would do).
        let old_rows_1: u16 = 24;
        let (cur_row_1, _cur_col_1) = parser.screen().cursor_position();
        parser.screen_mut().set_size(4, 80);
        let new_rows_1: u16 = 4;
        if new_rows_1 > old_rows_1 && old_rows_1 > 0 && cur_row_1 == old_rows_1 - 1 {
            // Not triggered — shrink path.
            unreachable!();
        }

        // Simulate grow to 24 rows.
        let old_rows_2: u16 = 4;
        let (cur_row_2, cur_col_2) = parser.screen().cursor_position();
        parser.screen_mut().set_size(24, 80);
        let new_rows_2: u16 = 24;
        if new_rows_2 > old_rows_2 && old_rows_2 > 0 && cur_row_2 == old_rows_2 - 1 {
            let cup = format!("\x1b[{};{}H", new_rows_2, cur_col_2 + 1);
            parser.process(cup.as_bytes());
        }

        assert_eq!(
            parser.screen().cursor_position(),
            (23, 9),
            "cursor should be back at the bottom after fixup"
        );
    }

    #[test]
    fn resize_fixup_no_op_when_cursor_not_at_bottom() {
        let mut parser = vt100::Parser::new(24, 80, 100);
        // Put cursor at row 10 (not at the bottom).
        parser.process(b"\x1b[11;5H");
        assert_eq!(parser.screen().cursor_position(), (10, 4));

        // Grow to 30 rows — cursor should stay at row 10.
        let old_rows: u16 = 24;
        let (cur_row, cur_col) = parser.screen().cursor_position();
        parser.screen_mut().set_size(30, 80);
        let new_rows: u16 = 30;
        if new_rows > old_rows && old_rows > 0 && cur_row == old_rows - 1 {
            let cup = format!("\x1b[{};{}H", new_rows, cur_col + 1);
            parser.process(cup.as_bytes());
        }

        assert_eq!(
            parser.screen().cursor_position(),
            (10, 4),
            "cursor not at bottom should not be moved"
        );
    }

    #[test]
    fn normalized_vt_snapshot_sgr_color_operands_do_not_create_styles() {
        let _test_state_guard = lock_snapshot_test_state_for_test();
        let mut parser = vt100::Parser::new(2, 30, 20);
        parser.process(b"\x1b[58;2;4;42;102mplain\x1b[59m\r\nnext");
        let cell = parser.screen().cell(0, 0).unwrap();
        assert!(
            !cell.underline(),
            "underline color must not enable underline"
        );
        assert!(!cell.dim(), "RGB mode must not enable dim");
        assert_eq!(cell.bgcolor(), vt100::Color::Default);
        let snapshot =
            normalized_vt_snapshot(parser.screen(), 0, crate::config::SnapshotStyleMode::Full);
        let mut replay = vt100::Parser::new(2, 30, 0);
        replay.process(&snapshot);
        for row in 0..2 {
            for col in 0..30 {
                let cell = replay.screen().cell(row, col).unwrap();
                assert!(!cell.underline());
                assert!(!cell.dim());
                assert_eq!(cell.bgcolor(), vt100::Color::Default);
            }
        }
    }

    #[test]
    fn snapshot_v2_keyboard_protocol_does_not_style_scroll_redraw() {
        let _test_state_guard = lock_snapshot_test_state_for_test();
        for keyboard_command in [">4;2m", ">4m", "=4m", "<4m"] {
            // Claude configures keyboard input at startup, then its diff
            // renderer resets individual styles rather than sending SGR 0.
            let input = format!("\x1b[?1049h\x1b[>4;2m\x1b[22mfirst frame\x1b[{keyboard_command}");
            let mut source = vt100::Parser::new(3, 30, 0);
            source.process(input.as_bytes());
            let mut tracker = crate::snapshot_v2_tracker::ModeTracker::new();
            tracker.feed(input.as_bytes());
            let mut replay = vt100::Parser::new(3, 30, 0);
            replay.process(&tracker.state().0.v2_prefix_bytes());
            replay.process(
                &normalized_vt_snapshot_with_truncation(
                    source.screen(),
                    0,
                    crate::config::SnapshotStyleMode::Full,
                    false,
                )
                .0,
            );
            replay.process(&tracker.state().1.pen.continuation_bytes());
            assert_eq!(replay.screen().contents(), source.screen().contents());
            // The first frame looks normal even with the old bad continuation.
            // Scrolling paints fresh cells without resetting unrelated styles.
            for redraw in [
                b"\x1b[H\x1b[1molder\x1b[22m text\x1b[K".as_slice(),
                b"\x1b[H\x1b[38;2;87;105;247mlink\x1b[39m newer text\x1b[K",
                b"\x1b[H\x1b[3mrecap\x1b[23m plain\x1b[K",
            ] {
                source.process(redraw);
                replay.process(redraw);
                assert_eq!(replay.screen().contents(), source.screen().contents());
                for row in 0..3 {
                    for col in 0..30 {
                        let actual = replay.screen().cell(row, col).unwrap();
                        let expected = source.screen().cell(row, col).unwrap();
                        assert_eq!(
                            actual, expected,
                            "keyboard={keyboard_command} row={row} col={col}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn normalized_vt_snapshot_preserves_extended_sgr_history_and_live_pen() {
        let _test_state_guard = lock_snapshot_test_state_for_test();
        let mut samples = Vec::new();
        for params in [
            "1;2",
            "2;1",
            "4:0",
            "4:1",
            "4:2",
            "4:3",
            "4:4",
            "4:5",
            "21",
            "5",
            "8",
            "9",
            "53",
            "58;2;4;42;102",
            "58:2::4:42:102",
            "58;2::4:42:102",
            "58;5;4",
            "58:5:4",
            "38:2::4:42:102",
            "48:2::4:42:102",
            "4:3;58;2;4;42;102;1;2;3;5;7;8;9;53",
            "4:3;58;5;42m\x1b7\x1b[0m\x1b8\x1b[1",
            "4:3;58;5;42m\x1b7\x1b[4:5;58;5;7m\x1b8\x1b[1",
        ] {
            let input = format!(
                "\x1b[{params}mHISTORY\x1b[0m\r\nplain\r\n\x1b[{params}mA\x1b[0mB\r\n\x1b[{params}m"
            );
            let mut parser = vt100::Parser::new(3, 30, 20);
            parser.process(input.as_bytes());
            let snapshot =
                normalized_vt_snapshot(parser.screen(), 0, crate::config::SnapshotStyleMode::Full);
            let mut replay = vt100::Parser::new(3, 30, 20);
            replay.process(&snapshot);
            assert_eq!(
                replay.screen().contents(),
                parser.screen().contents(),
                "{params}"
            );
            assert_eq!(
                replay.screen().attributes_formatted(),
                parser.screen().attributes_formatted(),
                "{params}"
            );
            let mut tracker = crate::snapshot_v2_tracker::ModeTracker::new();
            tracker.feed(input.as_bytes());
            samples.push(serde_json::json!({
                "params": params, "input": input,
                "body": String::from_utf8(snapshot).unwrap(),
                "continuation": String::from_utf8(tracker.state().1.pen.continuation_bytes()).unwrap(),
            }));
        }
        // Optional diagnostic export lets the same real normalized snapshots
        // be checked against the locked xterm renderer without a live service.
        if let Some(path) = std::env::var_os("OMT_SGR_CAPTURE_PATH") {
            std::fs::write(path, serde_json::to_vec(&samples).unwrap()).unwrap();
        }
    }

    #[test]
    fn normalized_vt_snapshot_preserves_repeated_terminal_lines() {
        let _test_state_guard = lock_snapshot_test_state_for_test();
        let mut parser = vt100::Parser::new(6, 40, 20);
        parser.process(b"Repeated status:\r\nRepeated status:\r\nRepeated status:\r\nfinal prompt");

        let snapshot = normalized_vt_snapshot(
            parser.screen(),
            0,
            crate::config::SnapshotStyleMode::Visible,
        );
        let text = String::from_utf8_lossy(&snapshot);

        assert_eq!(text.matches("Repeated status:").count(), 3);
    }

    #[test]
    fn normalized_vt_snapshot_visible_mode_keeps_visible_sgr_but_plain_scrollback() {
        let _test_state_guard = lock_snapshot_test_state_for_test();
        let mut parser = vt100::Parser::new(3, 20, 20);
        parser.process(
            b"\x1b[31mred-history\x1b[0m\r\nplain\r\n\x1b[34mblue-visible\x1b[0m\r\n\x1b[32mgreen-visible\x1b[0m",
        );

        let snapshot = normalized_vt_snapshot(
            parser.screen(),
            0,
            crate::config::SnapshotStyleMode::Visible,
        );
        let text = String::from_utf8_lossy(&snapshot);

        assert!(text.contains("\x1b[34mblue-visible"));
        assert!(text.contains("\x1b[32mgreen-visible"));
        assert!(text.contains("red-history"));
        assert!(!text.contains("\x1b[31mred-history"));
    }

    #[test]
    fn normalized_vt_snapshot_full_mode_keeps_visible_rows_formatted() {
        let _test_state_guard = lock_snapshot_test_state_for_test();
        let mut parser = vt100::Parser::new(3, 20, 20);
        parser.process(
            b"\x1b[31mred-history\x1b[0m\r\nplain\r\n\x1b[34mblue-visible\x1b[0m\r\n\x1b[32mgreen-visible\x1b[0m",
        );

        let snapshot =
            normalized_vt_snapshot(parser.screen(), 0, crate::config::SnapshotStyleMode::Full);
        let text = String::from_utf8_lossy(&snapshot);

        assert!(text.contains("blue-visible"));
        assert!(text.contains("green-visible"));
        assert!(text.contains("\x1b[34mblue-visible"));
        assert!(text.contains("\x1b[32mgreen-visible"));
    }

    #[test]
    fn normalized_vt_snapshot_full_mode_keeps_scrollback_sgr() {
        let _test_state_guard = lock_snapshot_test_state_for_test();
        let mut parser = vt100::Parser::new(3, 20, 20);
        parser.process(b"\x1b[31mred-history\x1b[0m\r\nplain\r\n\x1b[32mgreen-visible\x1b[0m");

        let snapshot =
            normalized_vt_snapshot(parser.screen(), 0, crate::config::SnapshotStyleMode::Full);
        let text = String::from_utf8_lossy(&snapshot);

        assert!(text.contains("\x1b[31mred-history"));
        assert!(text.contains("\x1b[32mgreen-visible"));
    }

    #[test]
    fn normalized_vt_snapshot_full_mode_resets_between_formatted_rows() {
        let _test_state_guard = lock_snapshot_test_state_for_test();
        let mut parser = vt100::Parser::new(3, 20, 20);
        parser.process(b"\x1b[31mred\r\nplain\r\n\x1b[32mgreen\x1b[0m");

        let snapshot =
            normalized_vt_snapshot(parser.screen(), 0, crate::config::SnapshotStyleMode::Full);
        let text = String::from_utf8_lossy(&snapshot);
        let mut replay = vt100::Parser::new(3, 20, 20);
        replay.process(&snapshot);

        assert!(text.contains("\x1b[31mred"));
        assert!(text.contains("plain"));
        assert!(text.contains("\x1b[32mgreen"));
        assert_eq!(
            replay.screen().cell(1, 0).unwrap().fgcolor(),
            vt100::Color::Idx(1)
        );
        assert_eq!(
            replay.screen().cell(2, 0).unwrap().fgcolor(),
            vt100::Color::Idx(2)
        );
    }

    #[test]
    fn push_formatted_rows_resets_before_non_sgr_escape_prefixed_row() {
        let mut snapshot = Vec::new();
        push_formatted_rows(
            &mut snapshot,
            vec![b"\x1b[31mred".to_vec(), b"\x1b[5Gtext".to_vec()],
        );

        let mut replay = vt100::Parser::new(2, 20, 0);
        replay.process(&snapshot);

        assert_eq!(
            replay.screen().cell(1, 4).unwrap().fgcolor(),
            vt100::Color::Default
        );
    }

    #[test]
    fn normalized_vt_snapshot_truncates_formatted_output_at_escape_boundary() {
        let _test_state_guard = lock_snapshot_test_state_for_test();
        let mut parser = vt100::Parser::new(6, 40, 200);
        for row in 0..40 {
            let line = format!("\x1b[38;2;12;34;56mrow-{row:03}\x1b[0m\r\n");
            parser.process(line.as_bytes());
        }

        let (cursor_row, cursor_col) = parser.screen().cursor_position();
        let cup = format!("\x1b[{};{}H", cursor_row + 1, cursor_col + 1);
        let row_len = b"\x1b[38;2;12;34;56mrow-000\x1b[0m\r\n".len();
        let max_bytes = cup.len() + 4 + (row_len * 3).saturating_sub(20);

        let snapshot = normalized_vt_snapshot(
            parser.screen(),
            max_bytes,
            crate::config::SnapshotStyleMode::Full,
        );
        let text = String::from_utf8_lossy(&snapshot);

        assert!(snapshot.len() <= max_bytes);
        assert!(text.contains("\x1b[38;2;12;34;56mrow-"));
        assert!(text.contains("\x1b[0m"));
        assert!(!snapshot.starts_with(b"\n"));
        assert!(!snapshot.starts_with(b"[38;2;12;34;56m"));
        let mut replay = vt100::Parser::new(6, 40, 200);
        replay.process(&snapshot);

        let mut replay_screen = replay.screen().clone();
        replay_screen.set_scrollback(usize::MAX);
        let first_row = replay_screen
            .rows(0, replay_screen.size().1)
            .next()
            .unwrap_or_default();
        assert!(first_row.starts_with("row-"));
        assert_eq!(first_row.len(), "row-000".len());
    }

    #[test]
    fn normalized_vt_snapshot_small_cap_keeps_plain_tail_when_ansi_history_is_dropped() {
        let _test_state_guard = lock_snapshot_test_state_for_test();
        let mut parser = vt100::Parser::new(3, 20, 20);
        parser.process(b"\x1b[31mred-history\x1b[0m\r\nok");

        let snapshot =
            normalized_vt_snapshot(parser.screen(), 9, crate::config::SnapshotStyleMode::Full);
        let text = String::from_utf8_lossy(&snapshot);

        assert!(!snapshot.is_empty());
        assert_eq!(text, "ok\x1b[2;3H");
    }

    #[test]
    fn normalized_vt_snapshot_does_not_overtruncate_for_separator_resets_only() {
        let _test_state_guard = lock_snapshot_test_state_for_test();
        let mut parser = vt100::Parser::new(3, 20, 20);
        parser.process(b"one\r\ntwo\r\nthree");
        let expected = "one\r\ntwo\r\nthree\x1b[3;6H";

        for mode in [
            crate::config::SnapshotStyleMode::Visible,
            crate::config::SnapshotStyleMode::Full,
        ] {
            for max_bytes in 21..=28 {
                let snapshot = normalized_vt_snapshot(parser.screen(), max_bytes, mode);
                let text = String::from_utf8_lossy(&snapshot);

                assert_eq!(text, expected, "mode={mode:?} max_bytes={max_bytes}");
            }
        }
    }
}
