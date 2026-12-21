//! Snapshot V2 mode/boundary tracker (gitea#8, M3).
//!
//! Authority: release/docs/contracts/remote-terminal.md C2 (safe sampling,
//! mode semantics matrix) and release/docs/plans/touch-scroll-snapshot-v2/
//! decision-tables.md §4 (B-01..B-08 boundary counterexamples, P-01..P-04
//! poison counterexamples).
//!
//! The tracker is fed the SAME output bytes the vt parser consumes, inside
//! the same C1.1 commit — but it owns its own state machine so a vt parser
//! reset never drags tracker history with it (the "independent of the vt
//! parser lifetime" rule). It answers two questions per commit:
//!
//! 1. **Boundary safety** — is the parse state at offset `k` of this block
//!    a point where BOTH the holder-side parse and the target xterm 5.5.0
//!    have no open context (no half UTF-8 codepoint, no pending ESC/CSI/
//!    OSC/DCS)? [`ModeTracker::feed_till_safe`] walks a block and reports
//!    the FIRST safe offset, so the sampler can cut mid-block at `k`:
//!    bytes before `k` are part of the sampled picture, bytes after `k`
//!    stay ordered AFTER the snapshot (contract C0 same-point sampling).
//! 2. **Mode semantics** — the terminal mode end-state (alt buffer, mouse
//!    protocol/encoding, focus, appCursor, keypad, paste) mirrored per the
//!    C2.2 matrix, plus the eligibility axes (tracker trusted, screen
//!    poisoned, attrs expressible, wrap pending, continuation flags) that
//!    feed `fullEligible`.
//!
//! ## Why not reuse the `vte` state machine
//!
//! Three of the blocking counterexamples need semantics `vte` does not
//! give us: `C2 9B` must enter CSI the way xterm's TextDecoder-then-parser
//! pipeline does (B-02: the tracker sees UTF-8 FIRST, then reinterprets
//! the decoded U+009B as a C1 introducer); CSI parameter bytes must be
//! accumulated RAW with no 32-byte truncation (B-07: a 48-byte parameter
//! still resolves to 1002 or the tracker degrades, never silently keeps a
//! stale mode); and OSC-internal ESC successors must restart escape
//! processing for the NEXT byte (B-03: `OSC … ESC [` lands in CSI-param,
//! unsafe until terminated). A ~400-line dedicated machine is cheaper
//! than patching those behaviors onto `vte` and re-proving its untouched
//! transitions.
//!
//! ## Poison stickiness (DRAFT-CONT-3)
//!
//! `screen_poisoned` is sticky for the whole baseline lineage: it is set
//! by confirmed screen-semantic divergence events (P-01 repeated `?1049h`,
//! P-03 compound `?1047;25h`, DECSTR, C1-via-UTF-8, unsupported SGR
//! history...) and NOTHING in this milestone clears it — not RIS, not a
//! parser rebuild, not a resize. [`ModeTracker::new_baseline`] rolls the
//! generation WITHOUT touching poison.

use omt_common::snapshot_v2::REQ_ID_LEN; // re-exported sizing only

/// Parse states the boundary walker cares about. `Ground` with no pending
/// half-codepoint is the ONLY safe-to-sample state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ParseState {
    Ground,
    Escape,
    CsiParam,
    CsiIntermediate,
    OscString,
    /// OSC saw ESC; the NEXT byte decides (B-05: not back to Ground yet).
    OscEscape,
    DcsPassthrough,
    /// DCS saw ESC; only `ESC \` (ST) closes it.
    DcsEscape,
    /// ESC ( / ESC ) charset designation: an intermediate is pending, the
    /// final byte (0x30..=0x7E) has not arrived (F08).
    EscapeIntermediate,
    /// SOS/PM/APC string (ESC X/^/_ or C1 U+0098/U+009E/U+009F): terminated
    /// by ST only — BEL does NOT close it (F08).
    SosPmApcString,
    /// A CSI went malformed after its intermediates (e.g. `CSI ! 1`): xterm
    /// ignores everything until the final byte (F08) — unsafe until then.
    CsiIgnore,
    /// Collecting UTF-8 continuation bytes of a partial codepoint (B-08).
    /// Entered from ANY state (xterm decodes before parsing), including
    /// invalid lead bytes (need==0: the next byte resolves them to U+FFFD).
    Utf8Collect,
}

/// How many raw parameter bytes a CSI may accumulate before the tracker
/// gives up on it. B-07's 48-byte parameter must resolve; a runaway
/// parameter stream (megabytes of digits) instead degrades trust than
/// truncates into a stale mode (decision-tables §4.2 B-07: "增量解析并得到
/// 参数 1002，或 tracker.trusted=false 并降 partial").
const CSI_PARAM_LIMIT: usize = 4096;

/// Result of walking one output block for a safe boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Boundary {
    /// Offset `k` (byte index within the block, exclusive end of the safe
    /// prefix) where the state is Ground with no open context. Bytes
    /// `..k` belong to the sampled picture; `k..` stay after the snapshot.
    SafeAt(usize),
    /// The block ended with an open context — keep waiting for the next
    /// block; the end-to-end deadline turns this into a failed recovery
    /// (never an unsafe partial).
    NotYet,
}

/// Mouse reporting protocol end-state (C2.2 row 9/1000/1002/1003 — the
/// family is mutually exclusive and any `l` clears ALL of them).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MouseProtocol {
    #[default]
    Off,
    Click,       // ?9h
    VirtualKeys, // ?1000h (cell motion tracking)
    Button,      // ?1002h (button-event tracking)
    Any,         // ?1003h (any-event tracking)
}

/// Mouse encoding end-state (C2.2 row 1005/1006/1016: xterm ignores 1005;
/// 1006/1016 overwrite; any `l` returns to the default encoding).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MouseEncoding {
    #[default]
    Default, // X10 legacy bytes
    SgrCells,  // 1006: SGR extended, cell coordinates
    SgrPixels, // 1016: SGR extended, pixel coordinates
}

/// Terminal mode end-state mirrored per the C2.2 matrix. Modes are
/// restorable when every field has a DEFINITE value traced to parsed
/// sequences — never guessed from "the screen looks default".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ModeState {
    pub alt_buffer: bool,
    pub mouse_protocol: MouseProtocol,
    pub mouse_encoding: MouseEncoding,
    pub focus_report: bool,    // ?1004
    pub app_cursor: bool,      // ?1 / ESC =
    pub app_keypad: bool,      // ?66 / ESC =
    pub bracketed_paste: bool, // ?2004
}

impl ModeState {
    /// Wire enum values for the mouse mode pair — the `SnapshotModesV2`
    /// `mouse_protocol` / `mouse_encoding` fields (the proto comments are
    /// authoritative). Both consumers, the legacy confirmation in
    /// `pty::unix` and the V2 emitter, want only these two values; keeping
    /// the mapping on the state machine lets the PTY avoid depending on the
    /// emitter's message builder.
    pub(crate) fn mouse_wire_codes(&self) -> (u32, u32) {
        let protocol = match self.mouse_protocol {
            MouseProtocol::Off => 0,         // NONE
            MouseProtocol::Click => 1,       // X10
            MouseProtocol::VirtualKeys => 2, // VT200
            MouseProtocol::Button => 3,      // DRAG
            MouseProtocol::Any => 4,         // ANY
        };
        let encoding = match self.mouse_encoding {
            MouseEncoding::Default => 0,   // DEFAULT
            MouseEncoding::SgrCells => 1,  // SGR
            MouseEncoding::SgrPixels => 2, // SGR_PIXELS
        };
        (protocol, encoding)
    }

    /// The V2 snapshot PREFIX bytes (M5): restore the declared modes from
    /// the TRACKER's xterm-semantics end-state. Deliberately NOT vt100's
    /// `snapshot_mode_prefix` — that one reads the vt100 screen, whose
    /// mouse clearing only removes MATCHING members (`?1000h ?1002l`
    /// leaves 1000 alive there while xterm clears the family) and whose
    /// encoder has no focus reporting (codex M5 round-2 N1). Byte-mirrors
    /// the viewer's `modeTailBytes` so both ends converge on ONE mode set;
    /// all-default state renders an EMPTY prefix (wire-spec §5 example),
    /// which also keeps the legacy viewer's client-side injection active.
    pub fn v2_prefix_bytes(&self) -> Vec<u8> {
        let default_state = *self == ModeState::default();
        if default_state {
            return Vec::new();
        }
        let mut p = Vec::new();
        if self.alt_buffer {
            p.extend_from_slice(b"\x1b[?1049h");
        }
        // Mouse protocol family: clear ALL four, then set the active one —
        // the xterm mutual-exclusion shape (C2.2 row 9/1000/1002/1003).
        p.extend_from_slice(b"\x1b[?9l\x1b[?1000l\x1b[?1002l\x1b[?1003l");
        let proto = match self.mouse_protocol {
            MouseProtocol::Off => None,
            MouseProtocol::Click => Some(b"\x1b[?9h".as_slice()),
            MouseProtocol::VirtualKeys => Some(b"\x1b[?1000h".as_slice()),
            MouseProtocol::Button => Some(b"\x1b[?1002h".as_slice()),
            MouseProtocol::Any => Some(b"\x1b[?1003h".as_slice()),
        };
        if let Some(bytes) = proto {
            p.extend_from_slice(bytes);
        }
        // Encoding family: 1006/1016 overwrite, any `l` back to default.
        p.extend_from_slice(b"\x1b[?1006l\x1b[?1016l");
        match self.mouse_encoding {
            MouseEncoding::SgrCells => p.extend_from_slice(b"\x1b[?1006h"),
            MouseEncoding::SgrPixels => p.extend_from_slice(b"\x1b[?1016h"),
            MouseEncoding::Default => {}
        }
        p.extend_from_slice(if self.focus_report {
            b"\x1b[?1004h"
        } else {
            b"\x1b[?1004l"
        });
        p.extend_from_slice(if self.app_cursor {
            b"\x1b[?1h"
        } else {
            b"\x1b[?1l"
        });
        // ?66, NOT 667 (round-1 F02 probe: xterm ignores ?667).
        p.extend_from_slice(if self.app_keypad {
            b"\x1b[?66h"
        } else {
            b"\x1b[?66l"
        });
        p.extend_from_slice(if self.bracketed_paste {
            b"\x1b[?2004h"
        } else {
            b"\x1b[?2004l"
        });
        p
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PenColor {
    Palette(u8),
    Indexed(u8),
    Rgb(u8, u8, u8),
}

impl PenColor {
    fn sgr(self, foreground: bool) -> String {
        match self {
            Self::Palette(slot) => palette_code(
                slot,
                if foreground { 30 } else { 40 },
                if foreground { 90 } else { 100 },
            )
            .to_string(),
            Self::Indexed(index) => format!("{};5;{index}", if foreground { 38 } else { 48 }),
            Self::Rgb(r, g, b) => format!("{};2;{r};{g};{b}", if foreground { 38 } else { 48 }),
        }
    }
}

/// The SGR pen state at the sample point — the source for the M5
/// continuation partition. Extended decorations and colors are also restored
/// on partial snapshots; full eligibility remains deliberately conservative.
/// Color components are never standalone SGR commands.
/// Bright codes (90-107) are stored as
/// their own palette slots 8-15 — the continuation re-emits them directly,
/// no `1;3x` synthesis. Reset entries (xterm semantics): SGR 0 clears
/// everything; **RIS (`ESC c`) resets the pen**; DECSTR does NOT touch
/// video attributes (VT510 soft-reset list has no SGR entry — the pen
/// must survive it or the continuation would repaint default over a
/// colored session that merely soft-reset its margins).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PenState {
    pub bold: bool,
    pub dim: bool,
    pub italic: bool,
    pub underline: bool,
    pub underline_style: u8,
    pub underline_color: Option<PenColor>,
    pub blink: bool,
    pub invisible: bool,
    pub strike: bool,
    pub overline: bool,
    pub reverse: bool,
    /// Foreground color; None = default.
    pub fg: Option<PenColor>,
    /// Background color; None = default.
    pub bg: Option<PenColor>,
}

impl PenState {
    /// Fold one SGR parameter into the pen. Order-sensitive by contract —
    /// callers iterate the parsed parameter list in sequence order
    /// (r2 R15: `CSI 1;0m` leaves the pen at default).
    pub fn apply_sgr_param(&mut self, p: u16) {
        match p {
            0 => *self = PenState::default(),
            1 => self.bold = true,
            2 => self.dim = true,
            3 => self.italic = true,
            4 => self.set_underline_style(1),
            5 => self.blink = true,
            7 => self.reverse = true,
            8 => self.invisible = true,
            9 => self.strike = true,
            21 => self.set_underline_style(2),
            22 => {
                self.bold = false;
                self.dim = false;
            }
            23 => self.italic = false,
            24 => self.set_underline_style(0),
            25 => self.blink = false,
            27 => self.reverse = false,
            28 => self.invisible = false,
            29 => self.strike = false,
            53 => self.overline = true,
            55 => self.overline = false,
            59 => self.underline_color = None,
            39 => self.fg = None,
            49 => self.bg = None,
            30..=37 => self.fg = Some(PenColor::Palette((p - 30) as u8)),
            90..=97 => self.fg = Some(PenColor::Palette((p - 90 + 8) as u8)),
            40..=47 => self.bg = Some(PenColor::Palette((p - 40) as u8)),
            100..=107 => self.bg = Some(PenColor::Palette((p - 100 + 8) as u8)),
            // Unknown attributes remain outside the tracked pen.
            _ => {}
        }
    }

    fn set_underline_style(&mut self, style: u16) {
        self.underline_style = if style <= 5 { style as u8 } else { 1 };
        self.underline = self.underline_style != 0;
    }

    /// The continuation bytes restoring this pen AFTER the body. Always
    /// leads with a reset: the body's per-cell SGR runs leave the pen at
    /// the LAST cell's attributes, which is whatever the screen happened
    /// to end with — not the live pen at S. Canonical order: reset, flag
    /// params, fg, bg — one CSI, in-order semantics make the leading 0
    /// explicit.
    pub fn continuation_bytes(&self) -> Vec<u8> {
        let mut params: Vec<String> = vec!["0".to_string()];
        if self.bold {
            params.push("1".to_string());
        }
        if self.dim {
            params.push("2".to_string());
        }
        if self.italic {
            params.push("3".to_string());
        }
        if self.underline {
            params.push(if self.underline_style <= 1 {
                "4".to_string()
            } else {
                format!("4:{}", self.underline_style)
            });
        }
        if self.reverse {
            params.push("7".to_string());
        }
        for (enabled, code) in [
            (self.blink, 5),
            (self.invisible, 8),
            (self.strike, 9),
            (self.overline, 53),
        ] {
            if enabled {
                params.push(code.to_string());
            }
        }
        if let Some(color) = self.underline_color {
            params.push(match color {
                PenColor::Rgb(r, g, b) => format!("58;2;{r};{g};{b}"),
                PenColor::Palette(index) | PenColor::Indexed(index) => format!("58;5;{index}"),
            });
        }
        if let Some(fg) = self.fg {
            params.push(fg.sgr(true));
        }
        if let Some(bg) = self.bg {
            params.push(bg.sgr(false));
        }
        format!("\x1b[{}m", params.join(";")).into_bytes()
    }
}

/// Palette slot → SGR code: slots 0-7 use `base`, 8-15 use `bright_base`.
fn palette_code(slot: u8, base: u16, bright_base: u16) -> u16 {
    if slot < 8 {
        base + u16::from(slot)
    } else {
        bright_base + u16::from(slot - 8)
    }
}

/// The eligibility axes the tracker owns. Other `fullEligible` axes
/// (safeBoundary itself, geometry, body truncation, decoder equivalence)
/// come from the sampler/negotiation, not from here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TrackerAxes {
    /// Parameters and mode state fully parsed; no runaway sequence forced
    /// the tracker to drop information (B-07 degradation path).
    pub trusted: bool,
    /// A confirmed screen-semantic divergence happened in this baseline
    /// lineage — sticky, no clear entry this milestone (DRAFT-CONT-3).
    pub screen_poisoned: bool,
    /// Every SGR seen is inside the expressible subset (attributes the
    /// replay prefix can carry); history stays poisoned separately.
    pub attrs_expressible: bool,
    /// A wrap is pending at the current cursor column (last cell written,
    /// cursor logically past the edge): recoverable only if the sampler
    /// records it — the flag tells the encoder it must.
    pub wrap_pending: bool,
    /// DRAFT-CONT-1/2 sticky flags.
    pub seen_saved_cursor_since_baseline: bool,
    pub seen_non_active_buffer_since_baseline: bool,
    /// Scroll region is non-default right now (evaluated at sample time;
    /// a non-default region at S forces continuation-incomplete partial).
    pub non_default_scroll_region: bool,
    /// The expressible-subset SGR pen at the sample point (M5
    /// continuation source). Updated on every SGR dispatch and on RIS.
    pub pen: PenState,
    /// A cursor-addressing C0/C1 op executed while the cursor sat in the
    /// deferred-wrap position diverges between the holder's vt100 and
    /// xterm (BS: xterm restrict-then-decrement vs vt100 decrement —
    /// codex M5 round-1 P0-3). Sticky, substrate-injected at sample time;
    /// a hit bars full (the replay CUP would land the viewer on a
    /// different column than a continuously-live xterm would show).
    pub cursor_edge_divergence: bool,
    /// A character-set designation (SCS, e.g. `ESC ( 0` DEC line drawing)
    /// completed in this lineage. The vendored vt100 does NOT implement
    /// charset switching (perform.rs ignores designations), so neither
    /// the body nor any prefix/continuation can restore it — but the
    /// receiver's xterm WOULD apply it to subsequent bytes. Sticky
    /// (decision-tables :51: an un-provided state the sample depends on
    /// forces a downgrade). Found by the M5 code review (P0-2).
    pub charset_designated: bool,
}

/// The terminal-mode tracker + boundary walker. One instance per session,
/// fed inside every C1.1 commit that appends output.
/// Clone: the reader loop's cut decision runs on a THROWAWAY copy first
/// (F03, codex M3 review) — the staging enqueue must carry only the bytes
/// that will really join the ring, but the enqueue has to happen BEFORE
/// the append's side effects (an append without its staged frame is
/// silent loss). The probe decides `k` on the clone; the real tracker
/// then deterministically replays `..k`.
#[derive(Debug, Clone)]
pub struct ModeTracker {
    state: ParseState,

    // --- UTF-8 collection (B-02/B-08) ---
    utf8_need: u8,      // continuation bytes still expected
    utf8_len: u8,       // bytes collected so far (lead included)
    utf8_seen: [u8; 4], // partial codepoint (decoded once complete)

    // --- CSI accumulation (B-07: raw bytes, bounded, no 32-byte cut) ---
    /// The intermediate byte of the in-flight ESC sequence (0x20..=0x2F),
    /// if any — the final byte's MEANING depends on the family: the SCS
    /// designations (0x28..=0x2F: `( ) * + - . /`) are the family vt100
    /// never implements, while e.g. `ESC % G` (0x25, encoding select) is
    /// a no-op in both (codex r2 P2 — must NOT mark the charset axis).
    esc_intermediate: Option<u8>,
    csi_params: Vec<u8>,
    csi_intermediates: [u8; 2],
    csi_intermediates_len: usize,

    // --- SGR pen-combination tracking (F16) ---
    seen_bold_since_reset: bool,
    seen_dim_since_reset: bool,

    // --- mode end-state + axes ---
    modes: ModeState,
    axes: TrackerAxes,
    /// ESC 7's saved pen (code review P1-7): both vt100's restore_cursor
    /// and xterm's DECRC restore the saved basic attributes. Extended
    /// underline style/color stay at their current xterm values.
    saved_pen: PenState,
    /// r3 N05: the parser state the current UTF-8 candidate STARTED
    /// from — the decoder layer collects the bytes; what the DECODED
    /// character does to the parser depends on where it was.
    utf8_origin: ParseState,
    /// r7 R7-01/02/03: a faithful model of the HOLDER's own parser —
    /// vte 0.15 (via the vt100 crate), a BYTE-LEVEL VT state machine.
    /// xterm decodes UTF-8 BEFORE parsing; vte parses raw bytes, so the
    /// two diverge on essentially every multibyte sequence outside Ground
    /// (vte's Escape/CSI/DCS handlers let high bytes pass as content or
    /// ignore them, and its DCS passthrough even terminates on a RAW
    /// 0x9C). The contract (C2.1) demands BOTH parsers sit at a boundary,
    /// so this model advances on every PHYSICAL byte (in walk, never in
    /// the decoded-replay path) and at_safe_boundary requires its Ground.
    vte: VteState,
    baseline_gen: u64,
    /// Current terminal rows — DECSTBM's default region is `1..rows`, so
    /// the axis needs the geometry from the same session state.
    rows: u16,
    /// Monotonic count of tracking→Off mouse-protocol transitions seen on
    /// the output stream (TUI exit residue, 2026-11-11): one feed block can
    /// carry a whole ON→OFF pair (e.g. the V2 released tail re-joins
    /// several reads), so the END-state alone would miss the transition —
    /// `PtySession::note_mouse_protocol_from_tracker` diffs this counter
    /// and opens the stale-mouse drop window whenever it advanced.
    mouse_off_transitions: u64,
}

impl Default for ModeTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl ModeTracker {
    pub fn new() -> Self {
        Self {
            state: ParseState::Ground,
            seen_bold_since_reset: false,
            seen_dim_since_reset: false,
            utf8_need: 0,
            utf8_len: 0,
            utf8_seen: [0; 4],
            esc_intermediate: None,
            csi_params: Vec::new(),
            csi_intermediates: [0; 2],
            csi_intermediates_len: 0,
            modes: ModeState::default(),
            // A fresh tracker trusts its parse; poison only comes from
            // divergence events. attrs start expressible until an SGR
            // outside the subset appears.
            axes: TrackerAxes {
                trusted: true,
                screen_poisoned: false,
                attrs_expressible: true,
                wrap_pending: false,
                seen_saved_cursor_since_baseline: false,
                seen_non_active_buffer_since_baseline: false,
                non_default_scroll_region: false,
                pen: PenState::default(),
                cursor_edge_divergence: false,
                charset_designated: false,
            },
            saved_pen: PenState::default(),
            utf8_origin: ParseState::Ground,
            vte: VteState::Ground,
            baseline_gen: 0,
            rows: 24,
            mouse_off_transitions: 0,
        }
    }

    /// Update the geometry the tracker uses for default-region decisions
    /// (called from the same commit as the resize itself).
    pub fn set_geometry(&mut self, rows: u16) {
        self.rows = rows.max(1);
    }

    /// Total tracking→Off mouse-protocol transitions ever seen on the
    /// output stream (see the field docs — the stale-mouse drop window
    /// diffs this across feeds).
    pub fn mouse_off_transitions(&self) -> u64 {
        self.mouse_off_transitions
    }

    /// Set the mouse-protocol end-state, counting tracking→Off
    /// transitions.
    fn set_mouse_protocol(&mut self, proto: MouseProtocol) {
        if !matches!(self.modes.mouse_protocol, MouseProtocol::Off)
            && matches!(proto, MouseProtocol::Off)
        {
            self.mouse_off_transitions += 1;
        }
        self.modes.mouse_protocol = proto;
    }

    /// Roll the baseline generation (new trusted parse lineage) WITHOUT
    /// clearing poison or the continuation sticky flags — poison is a
    /// property of the session's HISTORY, not of the parser instance
    /// (DRAFT-CONT-3: RIS/rebuild do not clear it either).
    pub fn new_baseline(&mut self) {
        self.baseline_gen += 1;
    }

    /// Current mode end-state + axes (sample-time snapshot).
    pub fn state(&self) -> (&ModeState, &TrackerAxes, u64) {
        (&self.modes, &self.axes, self.baseline_gen)
    }

    /// The current baseline lineage generation (F15's baseline_gen).
    pub fn baseline_generation(&self) -> u64 {
        self.baseline_gen
    }

    /// True when the tracker sits at a safe sampling point right now
    /// (Ground, no open context, no half codepoint).
    pub fn at_safe_boundary(&self) -> bool {
        self.state == ParseState::Ground
            && self.utf8_need == 0
            // r6 F02 + r7: the holder-side parser (vte model) must be at
            // a boundary too — C2.1's intersection.
            && self.vte == VteState::Ground
    }

    /// Feed one output block that arrives in a commit the sampler is NOT
    /// waiting on (ordinary output): advances the machine, records mode
    /// transitions, and reports whether the block ENDS safe (so a request
    /// that became ready during this block can sample right after it).
    pub fn feed(&mut self, bytes: &[u8]) -> Boundary {
        self.walk(bytes, false)
    }

    /// Feed one output block while a snapshot request is waiting: stops at
    /// the FIRST offset where the state is safe and reports it, leaving
    /// the remaining bytes UNCONSUMED (the caller re-feeds them in the
    /// next commit, ordered after the snapshot).
    pub fn feed_till_safe(&mut self, bytes: &[u8]) -> (Boundary, usize) {
        match self.walk(bytes, true) {
            Boundary::SafeAt(k) => (Boundary::SafeAt(k), k),
            // Whole block consumed, still open: keep everything.
            Boundary::NotYet => (Boundary::NotYet, bytes.len()),
        }
    }

    /// Shared walker. `stop_at_safe` = return the offset of the first
    /// safe point instead of consuming the block (the sampler's cut).
    fn walk(&mut self, bytes: &[u8], stop_at_safe: bool) -> Boundary {
        // A block consumed from an already-safe state starts safe at 0
        // only when the sampler asks for a cut — plain feed must still
        // process the bytes (they carry mode transitions).
        let mut i = 0usize;
        while i < bytes.len() {
            if stop_at_safe && self.at_safe_boundary() {
                return Boundary::SafeAt(i);
            }
            let b = bytes[i];
            i += 1;
            // The vte model advances on the PHYSICAL byte only — the
            // xterm machine's decoded-replay (inside step) must not
            // double-advance it.
            self.vte = vte_step(self.vte, b);
            self.step(b);
        }
        if self.at_safe_boundary() {
            Boundary::SafeAt(bytes.len())
        } else {
            Boundary::NotYet
        }
    }

    /// One byte through the machine. Mode/poison bookkeeping rides the
    /// transitions.
    fn step(&mut self, b: u8) {
        match self.state {
            ParseState::Ground => self.step_ground(b),
            ParseState::Escape => self.step_escape(b),
            ParseState::CsiParam => self.step_csi(b),
            ParseState::CsiIntermediate => self.step_csi_intermediate(b),
            ParseState::OscString => self.step_osc(b),
            ParseState::OscEscape => self.step_osc_escape(b),
            ParseState::DcsPassthrough => self.step_dcs(b),
            ParseState::DcsEscape => self.step_dcs_escape(b),
            ParseState::EscapeIntermediate => self.step_escape_intermediate(b),
            ParseState::SosPmApcString => self.step_sos_pm_apc(b),
            ParseState::CsiIgnore => self.step_csi_ignore(b),
            ParseState::Utf8Collect => self.step_utf8(b),
        }
    }

    fn step_ground(&mut self, b: u8) {
        match b {
            0x1B => self.state = ParseState::Escape,
            // ASCII printable + space: ordinary text. Wrap pending tracks
            // the "last column written, wrap deferred" state.
            0x20..=0x7E => {
                self.axes.wrap_pending = false;
            }
            // C0 controls (0x1B matched above) and DEL execute and stay
            // in Ground.
            0x00..=0x1A | 0x1C..=0x1F | 0x7F => {
                if b == b'\r' || b == b'\n' {
                    self.axes.wrap_pending = false;
                }
            }
            // UTF-8 high bytes ALL funnel through enter_utf8 (r5 R03):
            // it parks candidates, drops bare continuations and F8..FF,
            // and — critically — RECORDS THE ORIGIN (Ground). The old
            // inline parking left a STALE origin behind: a candidate
            // started in Ground then completed with the previous OSC's
            // origin, resurrecting the closed string (`OSC é BEL 中`
            // landed back in OSC_STRING instead of Ground).
            0x80..=0xFF => self.enter_utf8(b),
        }
    }

    fn step_escape(&mut self, b: u8) {
        match b {
            // CAN/SUB abort the sequence entirely.
            0x18 | 0x1A => self.state = ParseState::Ground,
            // A second ESC restarts the escape (F08: xterm stays in the
            // escape state — never a safe point).
            0x1B => {}
            // Other C0 controls execute WITHOUT leaving Escape (B-01:
            // `ESC BEL` is still mid-sequence for xterm — no safe point).
            0x00..=0x17 | 0x19 | 0x1C..=0x1F => {}
            // r5 R01: DEL is IGNORED in the escape family (xterm's
            // table) — it used to fall into the final-byte catch-all and
            // close the sequence, a FALSE safe point after an invalid
            // UTF-8 interruption (`ESC E4 DEL` sits in ESCAPE for xterm).
            0x7F => {}
            // Charset designation (ESC ( …): intermediate then final.
            0x20..=0x2F => {
                self.esc_intermediate = Some(b);
                self.state = ParseState::EscapeIntermediate;
            }
            // SOS / PM / APC strings (ST-terminated, BEL does not close).
            b'X' | b'^' | b'_' => self.state = ParseState::SosPmApcString,
            b'[' => {
                self.state = ParseState::CsiParam;
                self.csi_params.clear();
                self.csi_intermediates_len = 0;
            }
            b']' => self.state = ParseState::OscString,
            b'P' => self.state = ParseState::DcsPassthrough,
            // ESC 7 / ESC 8: save/restore cursor (DRAFT-CONT-2 set). The
            // saved slot carries the PEN too — vt100's restore_cursor
            // restores saved attrs (screen.rs) and so does xterm, so a
            // plain `ESC 8` after an `ESC[31m ESC 7 ESC[0m` re-reds the
            // pen; the continuation must reflect THAT (code review P1-7).
            b'7' => {
                self.saved_pen = self.axes.pen;
                self.axes.seen_saved_cursor_since_baseline = true;
                self.state = ParseState::Ground;
            }
            b'8' => {
                let underline_style = self.axes.pen.underline_style;
                let underline_color = self.axes.pen.underline_color;
                self.axes.pen = self.saved_pen;
                self.axes
                    .pen
                    .set_underline_style(if self.saved_pen.underline {
                        u16::from(underline_style)
                    } else {
                        0
                    });
                self.axes.pen.underline_color = underline_color;
                self.axes.seen_saved_cursor_since_baseline = true;
                self.state = ParseState::Ground;
            }
            // ESC = / ESC >: keypad ONLY (F18 — xterm's DECKPAM/PNM does
            // not touch DECCKM/appCursor; that is ?1's job).
            b'=' => {
                self.modes.app_keypad = true;
                self.state = ParseState::Ground;
            }
            b'>' => {
                self.modes.app_keypad = false;
                self.state = ParseState::Ground;
            }
            // ESC c: RIS — full reset of DECLARED state; poison stays.
            b'c' => {
                self.reset_declared_state();
                self.state = ParseState::Ground;
            }
            // r3 N05: bytes >=0x80 go to the DECODER layer (collector,
            // origin recorded) — what the decoded character DOES depends
            // on the completion dispatch below; while parked this is
            // never a safe point.
            0x80..=0xFF => self.enter_utf8(b),
            // Any other final byte closes the sequence.
            _ => self.state = ParseState::Ground,
        }
    }

    fn step_escape_intermediate(&mut self, b: u8) {
        match b {
            // r2 R08: ESC restarts the escape from ANY parser state
            // (probed: `ESC ( ESC` sits in Escape, not Ground).
            0x18 | 0x1A => self.state = ParseState::Ground,
            0x1B => self.state = ParseState::Escape,
            0x00..=0x17 | 0x19 | 0x1C..=0x1F => {}
            0x7F => {}        // r5 R01: DEL is ignored here too (xterm table)
            0x20..=0x2F => {} // further intermediates
            0x80..=0xFF => self.enter_utf8(b), // decoder layer: collect (r3 N05)
            // The final byte completes an ESC-with-intermediates sequence.
            // Only the SCS family (intermediate 0x28..=0x2F: `( ) * + -
            // . /`) marks the charset axis — the vt100 substrate never
            // implemented designations, so no partition can restore them
            // while the receiver's xterm keeps applying them (P0-2).
            // Other families (`ESC % …` encoding select, `ESC SP …`
            // control mode) are no-ops in BOTH — marking them would
            // needlessly un-full (codex r2 P2).
            _ => {
                if self
                    .esc_intermediate
                    .is_some_and(|i| (0x28..=0x2F).contains(&i))
                {
                    self.axes.charset_designated = true;
                }
                self.esc_intermediate = None;
                self.state = ParseState::Ground;
            }
        }
    }

    fn step_sos_pm_apc(&mut self, b: u8) {
        match b {
            0x1B => self.state = ParseState::OscEscape,
            0x18 | 0x1A => self.state = ParseState::Ground,
            // r4 F05: the decoder runs before the parser in EVERY state.
            0x80..=0xFF => self.enter_utf8(b),
            _ => {}
        }
    }

    fn step_csi(&mut self, b: u8) {
        match b {
            0x18 | 0x1A => self.state = ParseState::Ground,
            0x1B => self.state = ParseState::Escape,
            0x00..=0x17 | 0x19 | 0x1C..=0x1F | 0x7F => {}
            // Keep prefix bytes too: CSI > 4;2 m configures keyboard input,
            // while CSI 4;2 m selects underline and dim.
            b'?' | b'>' | b'=' | b'<' | b';' | b'0'..=b'9' => {
                if self.csi_params.len() >= CSI_PARAM_LIMIT {
                    // Runaway parameter stream: degrade trust, never
                    // truncate into a stale mode (B-07 rule).
                    self.axes.trusted = false;
                    return;
                }
                self.csi_params.push(b);
            }
            // r4 F05: high bytes go through the DECODER, not the
            // parameter accumulator — a decoded U+009D opens an OSC
            // (`CSI C2 9D m` then hangs in OSC_STRING, unsafe), and a
            // decoded printable is not a parameter byte either.
            0x80..=0xFF => self.enter_utf8(b),
            // Intermediates (e.g. the '!' of DECSTR `CSI ! p`).
            0x20..=0x2F => {
                if self.csi_intermediates_len < self.csi_intermediates.len() {
                    self.csi_intermediates[self.csi_intermediates_len] = b;
                    self.csi_intermediates_len += 1;
                }
                self.state = ParseState::CsiIntermediate;
            }
            // Final byte: dispatch the whole sequence.
            0x40..=0x7E => {
                self.dispatch_csi(b);
                self.state = ParseState::Ground;
            }
            _ => {
                // 0x3A ':' and anything else unexpected: keep collecting
                // (subparameters are legal in modern xterm).
                if self.csi_params.len() >= CSI_PARAM_LIMIT {
                    self.axes.trusted = false;
                    return;
                }
                self.csi_params.push(b);
            }
        }
    }

    fn step_csi_intermediate(&mut self, b: u8) {
        match b {
            0x18 | 0x1A => self.state = ParseState::Ground,
            0x1B => self.state = ParseState::Escape,
            0x00..=0x17 | 0x19 | 0x1C..=0x1F | 0x7F => {}
            0x20..=0x2F => {
                if self.csi_intermediates_len < self.csi_intermediates.len() {
                    self.csi_intermediates[self.csi_intermediates_len] = b;
                    self.csi_intermediates_len += 1;
                }
            }
            0x40..=0x7E => {
                self.dispatch_csi(b);
                self.state = ParseState::Ground;
            }
            0x30..=0x3F => {
                // Malformed after the intermediates: xterm IGNORES the
                // rest until the final byte (F08) — not poison, but NOT
                // a safe point either.
                self.state = ParseState::CsiIgnore;
            }
            0x80..=0xFF => self.enter_utf8(b), // decoder layer: collect (r3 N05)
        }
    }

    fn step_csi_ignore(&mut self, b: u8) {
        match b {
            0x18 | 0x1A => self.state = ParseState::Ground,
            // r2 R08: ESC restarts the escape (probed: `CSI ! 1 ESC`
            // sits in Escape — the old Ground transition called that a
            // safe point).
            0x1B => self.state = ParseState::Escape,
            0x00..=0x17 | 0x19 | 0x1C..=0x1F | 0x20..=0x3F | 0x7F => {}
            // The final byte swallows the ignored sequence.
            0x40..=0x7E => self.state = ParseState::Ground,
            0x80..=0xFF => self.enter_utf8(b), // decoder layer: collect (r3 N05)
        }
    }

    fn step_osc(&mut self, b: u8) {
        match b {
            // BEL terminates an OSC (xterm accepts it) — safe again.
            0x07 => self.state = ParseState::Ground,
            // ESC inside OSC: B-05 — the sequence is NOT over; the next
            // byte decides (ST, or a fresh escape successor per B-03).
            0x1B => self.state = ParseState::OscEscape,
            0x18 | 0x1A => self.state = ParseState::Ground,
            // r4 F05: high bytes go through the DECODER like everywhere
            // else — a decoded U+009B/U+0090 ends the OSC and opens CSI/
            // DCS (xterm probe), it is NOT inert content. Collecting it
            // as content made `OSC … C2 9B BEL` a FALSE safe point.
            0x80..=0xFF => self.enter_utf8(b),
            _ => {}
        }
    }

    /// Any non-Ground state's multi-byte lead parks in the collector; the
    /// decoded codepoint prints, which ends the pending sequence (F08 —
    /// xterm's TextDecoder runs BEFORE the parser, in every state).
    fn enter_utf8(&mut self, b: u8) {
        // r3 N05: remember where the candidate started — the completion
        // dispatch needs the parser context, not just the bytes.
        self.utf8_origin = self.state;
        match b {
            // C0/C1 park as two-byte candidates exactly like C2-DF (the
            // decoder only rejects them AT COMPLETION — overlong; r2 R08
            // probe: a lone C0 at a block end sits in the interim). The
            // completion dispatch's `None` branch keeps the origin state.
            0xC0..=0xDF => {
                self.utf8_need = 1;
                self.utf8_len = 1;
                self.utf8_seen[0] = b;
                self.state = ParseState::Utf8Collect;
            }
            0xE0..=0xEF => {
                self.utf8_need = 2;
                self.utf8_len = 1;
                self.utf8_seen[0] = b;
                self.state = ParseState::Utf8Collect;
            }
            0xF0..=0xF7 => {
                // F5..F7 are out of the valid codepoint range but the
                // decoder still collects the FOUR-byte candidate before
                // rejecting it (r2 R08 probe: `F5 80` sits in the interim).
                self.utf8_need = 3;
                self.utf8_len = 1;
                self.utf8_seen[0] = b;
                self.state = ParseState::Utf8Collect;
            }
            // F8..=FF: the decoder DROPS these outright (r3 N05 probe:
            // a lone FF returns to Ground with an empty interim) — no
            // candidate, no state change (the origin stands).
            0xF8..=0xFF => {}
            // r4 F06: a BARE continuation (no lead pending) is dropped
            // by the decoder the moment it arrives — parking it used to
            // park the PARSER context too, and the next plain byte then
            // resolved from Ground, wiping an open Escape (a FALSE safe
            // point: `ESC 80 BEL` is still mid-escape for xterm).
            _ => {}
        }
    }

    fn step_osc_escape(&mut self, b: u8) {
        if b == b'\\' {
            // ST: the OSC closed cleanly.
            self.state = ParseState::Ground;
        } else {
            // B-03: the OSC ended at the ESC, and this byte starts a NEW
            // escape successor (`ESC [` from inside an OSC lands in CSI —
            // the parameter section is open and unsafe until terminated).
            self.state = ParseState::Escape;
            self.step_escape(b);
        }
    }

    fn step_dcs(&mut self, b: u8) {
        match b {
            // B-04: BEL closes OSC but NOT DCS passthrough.
            0x07 => {}
            0x1B => self.state = ParseState::DcsEscape,
            0x18 | 0x1A => self.state = ParseState::Ground,
            // r4 F05: decoder-first here too — a decoded U+009C (ST)
            // CLOSES the DCS (a safe point), a decoded introducer
            // restarts the context.
            0x80..=0xFF => self.enter_utf8(b),
            _ => {}
        }
    }

    fn step_dcs_escape(&mut self, b: u8) {
        if b == b'\\' {
            self.state = ParseState::Ground;
        } else if b == 0x18 || b == 0x1A {
            // CAN/SUB cancel the sequence outright (F08: xterm returns to
            // Ground instead of resuming the passthrough).
            self.state = ParseState::Ground;
        } else if (0x80..=0xFF).contains(&b) {
            // r4 F05: decoder-first — a decoded ST closes, an introducer
            // restarts the context.
            self.enter_utf8(b);
        } else {
            // r6 F03: the DCS ended at the ESC and the successor drives a
            // FRESH escape, exactly like OSC's B-03 rule — xterm's
            // DCS_UNHOOK transitions to Escape on ESC and the next byte
            // is then an escape successor (`DCS q ESC [ ?1h` OPENS a CSI
            // and applies ?1; the old "keep passthrough" reading swallowed
            // it and reported app_cursor=false while the real terminal
            // had flipped it).
            self.state = ParseState::Escape;
            self.step_escape(b);
        }
    }

    fn step_utf8(&mut self, b: u8) {
        if (0x80..=0xBF).contains(&b) {
            self.utf8_need -= 1;
            if (self.utf8_len as usize) < self.utf8_seen.len() {
                self.utf8_seen[self.utf8_len as usize] = b;
            }
            self.utf8_len += 1;
            if self.utf8_need == 0 {
                // Codepoint complete. B-02: if the collected bytes decode
                // to a C1 control (U+0080..=U+009F), xterm's parser
                // treats it as the corresponding 7-bit control — CSI
                // (U+009B) OPENS a CSI context, OSC (U+009D) an OSC, ST
                // (U+009C) terminates whatever string is open. The full
                // C1 map matters for safety; mirror the introducers.
                let cp = decode_codepoint(self.utf8_seen, self.utf8_len as usize);
                let origin = self.utf8_origin;
                if let Some(c) = cp
                    && (0x80..=0x9F).contains(&c)
                {
                    // The vte model (advanced per physical byte in walk)
                    // already reflects what the holder's parser did with
                    // these bytes — no divergence bookkeeping here.
                    self.enter_c1(c as u16);
                    // C1 via UTF-8 is ALSO a divergence event for screens
                    // built by parsers without this reinterpretation.
                    self.axes.screen_poisoned = true;
                } else {
                    // The decoded character drives the parser FORWARD
                    // from where the candidate started (probed against
                    // the patched xterm, r3 N05 + r4 F06):
                    //   - an INVALID encoding (overlong / surrogate /
                    //     beyond U+10FFFF) is consumed with NO character
                    //     reaching the parser — the state stands (xterm
                    //     keeps `ESC E0 80 80` mid-escape);
                    //   - a BOM is DROPPED by the decoder (no character
                    //     reaches the parser — the state stands);
                    //   - a PRINTABLE character is a FINAL for an open
                    //     escape (`ESC 中` / `ESC 😀` close the sequence)
                    //     and mere CONTENT inside string/CSI states;
                    //   - a decoded C1 is handled above.
                    self.state = match cp {
                        None => origin,         // invalid encoding: consumed, stands
                        Some(0xFEFF) => origin, // BOM: dropped, stands
                        // A decoded PRINTABLE is content inside the raw
                        // string contexts (OSC/DCS passthrough keep
                        // collecting) AND inside CSI_IGNORE (r6 F01: the
                        // xterm table routes NON_ASCII_PRINTABLE there to
                        // IGNORE+stay — `CSI ! 1 中` stays ignored, never
                        // safe); everywhere else it TERMINATES the pending
                        // context (r5 R02 probes: `CSI … 中 ?1h` prints
                        // the rest as text — the CSI never applies ?1).
                        Some(_)
                            if matches!(
                                origin,
                                ParseState::OscString
                                    | ParseState::DcsPassthrough
                                    | ParseState::CsiIgnore
                            ) =>
                        {
                            origin
                        }
                        Some(_) => ParseState::Ground,
                    };
                }
            }
        } else {
            // Invalid continuation: abandon the codepoint (xterm renders
            // U+FFFD); reprocess the interrupting byte from the state the
            // candidate STARTED in (r4 F06 — from Ground it used to wipe
            // an open Escape: `ESC E4 BEL` stayed mid-escape for xterm,
            // the tracker called it a safe point).
            self.utf8_need = 0;
            self.utf8_len = 0;
            self.state = self.utf8_origin;
            self.step(b);
        }
    }

    /// Map a decoded C1 control to its 7-bit introducer semantics. The
    /// introducers RESTART the parser context from ANY origin (r4 F05:
    /// xterm's table routes them the same inside OSC/DCS/CSI — a decoded
    /// U+009B inside an OSC string ends the OSC and opens CSI).
    fn enter_c1(&mut self, c1: u16) {
        match c1 {
            0x9B => {
                // CSI: open a parameter context (B-02).
                self.state = ParseState::CsiParam;
                self.csi_params.clear();
                self.csi_intermediates_len = 0;
            }
            0x9D => self.state = ParseState::OscString,
            0x90 => self.state = ParseState::DcsPassthrough,
            0x98 | 0x9E | 0x9F => self.state = ParseState::SosPmApcString,
            0x9C => self.state = ParseState::Ground, // ST terminates any string
            _ => {
                // Other C1 controls (NEL, RI, HTS…) EXECUTE — and an
                // executing control ends whatever context it interrupted
                // (r5 R02 probes: `OSC … C2 85`, `DCS … C2 85` and
                // `CSI … C2 85 ?1h` all land in GROUND for the real
                // xterm, the pending string/sequence is dead).
                self.state = ParseState::Ground;
            }
        }
    }

    /// A complete CSI sequence: raw params, private marker, intermediates,
    /// final byte. Mode matrix per contract C2.2.
    fn dispatch_csi(&mut self, final_byte: u8) {
        let params = std::mem::take(&mut self.csi_params);
        let inter = self.csi_intermediates;
        let inter_len = self.csi_intermediates_len;
        self.csi_intermediates_len = 0;

        // A CSI prefix is part of the command identifier, not a numeric
        // operand. Only plain CSI and a single leading '?' have handlers
        // here; other prefixes and misplaced/repeated markers are ignored
        // by xterm for these commands. In particular, modifyOtherKeys
        // (CSI > 4;2 m / CSI > 4 m) must never alter the SGR pen.
        let prefix = params
            .first()
            .copied()
            .filter(|b| (0x3C..=0x3F).contains(b));
        if prefix.is_some_and(|b| b != b'?')
            || params
                .iter()
                .skip(usize::from(prefix.is_some()))
                .any(|b| (0x3C..=0x3F).contains(b))
        {
            return;
        }
        let private = prefix == Some(b'?');

        // DECSTR (`CSI ! p`): soft reset — declared state reset EXCEPT alt
        // buffer and mouse protocol/encoding; the screen itself diverges
        // between implementations → poison (C2.2 row DECSTR).
        if !private && inter_len == 1 && inter[0] == b'!' && final_byte == b'p' {
            self.reset_declared_state_soft();
            self.axes.screen_poisoned = true;
            return;
        }

        // CSI s / CSI u (ANSI save/restore cursor): DRAFT-CONT-2 routes.
        if !private && inter_len == 0 && (final_byte == b's' || final_byte == b'u') {
            self.axes.seen_saved_cursor_since_baseline = true;
            return;
        }

        // Scroll region (DECSTBM `CSI r` / `CSI ; r`): default is the full
        // screen; anything else is a continuation liability at sample time.
        if !private && final_byte == b'r' && inter_len == 0 {
            // xterm DECSTBM rules: omitted or zero parameters take the
            // defaults (top=1, bottom=rows) — `CSI r`, `CSI ;r` and
            // `CSI 0;0r` all restore the full screen (F19, codex M3
            // review).
            let parsed = parse_params(&params);
            let top = parsed
                .first()
                .and_then(|p| *p)
                .filter(|v| *v != 0)
                .unwrap_or(1);
            let bot = parsed
                .get(1)
                .and_then(|p| *p)
                .filter(|v| *v != 0)
                .unwrap_or(self.rows);
            // r2 R16 + r3 N11: xterm CLAMPS bottom to the screen height
            // FIRST, then ignores the invalid region (probed: `CSI 40;50r`
            // on a 40-row terminal clamps 50→40 and ignores; the old
            // unclamped compare flagged a non-default region that never
            // happened).
            let bot = bot.min(self.rows);
            if bot <= top {
                return;
            }
            let default_region = top == 1 && bot >= self.rows;
            self.axes.non_default_scroll_region = !default_region;
            return;
        }

        if private && (final_byte == b'h' || final_byte == b'l') {
            let set = final_byte == b'h';
            for mode in parse_params(&params).into_iter().flatten() {
                self.apply_dec_mode(mode as u32, set);
            }
            return;
        }

        // SGR (`CSI ... m`): compound params are the norm (P-04). Every
        // parameter must be inside the expressible subset or attrs
        // degrade; history poison rides separately.
        if !private && final_byte == b'm' && inter_len == 0 {
            let parsed: Vec<Vec<Option<u16>>> = params
                .split(|&b| b == b';')
                .map(|group| {
                    group
                        .split(|&b| b == b':')
                        .map(|part| parse_params(part).first().copied().flatten())
                        .collect()
                })
                .collect();
            let mut index = 0;
            while index < parsed.len() {
                let p = parsed[index][0].unwrap_or(0);
                if matches!(p, 38 | 48 | 58) {
                    // RGB/index operands belong to this color instruction.
                    // Folding them as SGR would turn gray 42/102 into a
                    // green background, then leak it through continuation.
                    let (color, consumed) = extended_sgr_color(&parsed[index..]);
                    self.axes.attrs_expressible = false;
                    if let Some(color) = color {
                        match p {
                            38 => self.axes.pen.fg = Some(color),
                            48 => self.axes.pen.bg = Some(color),
                            _ => self.axes.pen.underline_color = Some(color),
                        }
                    }
                    index += consumed;
                    continue;
                }
                if parsed[index].len() > 1 {
                    self.axes.attrs_expressible = false;
                }
                if p == 4 {
                    let style = parsed[index].get(1).copied().flatten().unwrap_or(1);
                    self.axes.pen.set_underline_style(style);
                    index += 1;
                    continue;
                }
                index += 1;
                if !sgr_expressible(p) {
                    self.axes.attrs_expressible = false;
                }
                self.axes.pen.apply_sgr_param(p);
                match p {
                    0 => {
                        // Reset: clears the bold/dim combination tracking.
                        self.seen_bold_since_reset = false;
                        self.seen_dim_since_reset = false;
                    }
                    1 => self.seen_bold_since_reset = true,
                    2 => self.seen_dim_since_reset = true,
                    22 => {
                        self.seen_bold_since_reset = false;
                        self.seen_dim_since_reset = false;
                    }
                    _ => {}
                }
            }
            if self.seen_bold_since_reset && self.seen_dim_since_reset {
                self.axes.attrs_expressible = false;
            }
            return;
        }

        // Cursor-addressing finals clear wrap-pending.
        if matches!(
            final_byte,
            b'A' | b'B' | b'C' | b'D' | b'H' | b'f' | b'd' | b'G'
        ) {
            self.axes.wrap_pending = false;
        }
        let _ = params;
    }

    /// DEC private mode transitions (C2.2 matrix rows).
    fn apply_dec_mode(&mut self, mode: u32, set: bool) {
        match mode {
            // --- alt buffer family: 47/1047/1049 share activation; 1049
            // also saves/restores the cursor; every variant's semantics
            // diverge between vt100 and xterm in some corner → poison.
            47 | 1047 | 1049 => {
                if set {
                    if mode == 1049 && self.modes.alt_buffer {
                        // P-01: repeated 1049h. xterm keeps the alternate
                        // contents; vt100-style parsers clear — divergence.
                        self.axes.screen_poisoned = true;
                    }
                    self.modes.alt_buffer = true;
                } else {
                    self.modes.alt_buffer = false;
                }
                self.axes.seen_non_active_buffer_since_baseline = true;
                if mode == 1049 || mode == 1048 {
                    self.axes.seen_saved_cursor_since_baseline = true;
                }
                // F25 (codex M3 review): only the 47/1047 divergence set
                // and the REPEATED 1049h enter history poison — a plain
                // first 1049h/l degrades via the continuation sticky
                // flags, NOT as a confirmed screen divergence.
                if mode == 47 || mode == 1047 {
                    self.axes.screen_poisoned = true;
                }
            }
            1048 => {
                self.axes.seen_saved_cursor_since_baseline = true;
                self.axes.screen_poisoned = true;
            }
            // --- mouse protocol: mutually exclusive, any l clears ALL.
            9 => self.set_mouse_protocol(if set {
                MouseProtocol::Click
            } else {
                MouseProtocol::Off
            }),
            1000 => self.set_mouse_protocol(if set {
                MouseProtocol::VirtualKeys
            } else {
                MouseProtocol::Off
            }),
            1002 => self.set_mouse_protocol(if set {
                MouseProtocol::Button
            } else {
                MouseProtocol::Off
            }),
            1003 => self.set_mouse_protocol(if set {
                MouseProtocol::Any
            } else {
                MouseProtocol::Off
            }),
            // --- mouse encoding: 1005 ignored by xterm; 1006/1016
            // overwrite; any l back to default. Input-encoding only —
            // NEVER screen poison (C2.2 row 3).
            1005 => {}
            1006 => {
                self.modes.mouse_encoding = if set {
                    MouseEncoding::SgrCells
                } else {
                    MouseEncoding::Default
                }
            }
            1016 => {
                self.modes.mouse_encoding = if set {
                    MouseEncoding::SgrPixels
                } else {
                    MouseEncoding::Default
                }
            }
            1004 => self.modes.focus_report = set,
            1 => self.modes.app_cursor = set,
            66 => self.modes.app_keypad = set,
            2004 => self.modes.bracketed_paste = set,
            _ => {}
        }
    }

    /// RIS (`ESC c`): full reset of declared state. Screen poison and the
    /// continuation sticky flags are HISTORY — they stay (DRAFT-CONT-3).
    fn reset_declared_state(&mut self) {
        // r2 R15: a full/soft reset also ends any bold/dim
        // combination lineage.
        self.seen_bold_since_reset = false;
        self.seen_dim_since_reset = false;
        // RIS clears the mouse protocol too (TUI exit via `ESC c`): count
        // the tracking→Off transition like a DECSET `l` would.
        self.set_mouse_protocol(MouseProtocol::Off);
        self.modes = ModeState::default();
        self.axes.non_default_scroll_region = false;
        self.axes.wrap_pending = false;
        // RIS also restores the default charsets AND clears the screen,
        // so the un-restorable SCS lineage ends here too (code-review
        // P0-2): nothing drawn under a designation survives the reset.
        self.axes.charset_designated = false;
        // RIS resets video attributes (xterm semantics) — the pen is
        // declared state here, and so is the SAVED pen slot (xterm's
        // reset wipes the saved cursor wholesale; codex r2 P1).
        self.axes.pen = PenState::default();
        self.saved_pen = PenState::default();
    }

    /// DECSTR (`CSI ! p`): like RIS but alt buffer and mouse protocol/
    // encoding survive (C2.2 row DECSTR).
    fn reset_declared_state_soft(&mut self) {
        // r2 R15: a full/soft reset also ends any bold/dim
        // combination lineage.
        self.seen_bold_since_reset = false;
        self.seen_dim_since_reset = false;
        let alt = self.modes.alt_buffer;
        let mouse_p = self.modes.mouse_protocol;
        let mouse_e = self.modes.mouse_encoding;
        self.modes = ModeState::default();
        self.modes.alt_buffer = alt;
        self.modes.mouse_protocol = mouse_p;
        self.modes.mouse_encoding = mouse_e;
        self.axes.non_default_scroll_region = false;
        self.axes.wrap_pending = false;
        // DECSTR resets the pen: the VT510 soft-reset list has no SGR
        // entry, but the TARGET is xterm 5.5.0 and its softReset does
        // `_curAttrData = DEFAULT_ATTR_DATA.clone()` (measured via the
        // shipped bundle — code review P1-7). Follow the target — for
        // the saved slot too (InputHandler softReset resets the saved
        // attributes; codex r2 P1).
        self.axes.pen = PenState::default();
        self.saved_pen = PenState::default();
    }
}

/// SGR parameters the replay prefix can faithfully express. P-04: `9`
/// (strike-through) and the other extended decorations (5 blink, 8
/// conceal, 21 doubly-underlined...) are NOT in the subset — seeing one
/// degrades full eligibility even though partial replay retains them.
const fn sgr_expressible(v: u16) -> bool {
    matches!(v,
        0..=4      // reset, bold, dim, italic, underline
        | 7        // reverse
        | 22 | 23 | 24 | 27          // bold/dim/italic/underline off
        | 39 | 49  // default fg/bg
        | 30..=37 | 90..=97          // foreground palette
        | 40..=47 | 100..=107        // background palette
    )
}

/// Match xterm 5.5's color operand consumption, including colon subparameters,
/// mixed separators, missing components (zero), and unsupported color modes.
/// The returned count includes the 38/48/58 selector.
fn extended_sgr_color(params: &[Vec<Option<u16>>]) -> (Option<PenColor>, usize) {
    let normalized: Vec<Vec<u16>> = params
        .iter()
        .map(|group| group.iter().map(|value| value.unwrap_or(0)).collect())
        .collect();
    let groups: Vec<&[u16]> = normalized.iter().map(Vec::as_slice).collect();
    let (color, consumed) = vt100::sgr::extended_color(&groups);
    let color = color.map(|color| match color {
        vt100::Color::Idx(index) => PenColor::Indexed(index),
        vt100::Color::Rgb(r, g, b) => PenColor::Rgb(r, g, b),
        vt100::Color::Default => unreachable!("extended color never selects default"),
    });
    (color, consumed)
}

/// Parse raw CSI parameter bytes into an ordered list of optional values
/// (None = empty subparameter position). P-03: `1047;25` yields
/// [Some(1047), Some(25)] — never a string match on the whole sequence.
fn parse_params(raw: &[u8]) -> Vec<Option<u16>> {
    let mut out = Vec::new();
    let mut current: Option<u64> = None;
    for &b in raw {
        match b {
            b';' => {
                out.push(current.map(|v| v.min(u16::MAX as u64) as u16));
                current = None;
            }
            b'0'..=b'9' => {
                let d = u64::from(b - b'0');
                current = Some(current.unwrap_or(0).saturating_mul(10).saturating_add(d));
            }
            // Private markers were consumed by the caller; subparameter
            // separators (':') end the position conservatively.
            _ => {}
        }
    }
    out.push(current.map(|v| v.min(u16::MAX as u64) as u16));
    out
}

/// The holder-side parser's state — vte 0.15 (the vt100 crate's engine),
/// modeled byte-for-byte from its source. Only TRANSITIONS matter here
/// (actions are irrelevant to boundary safety). Divergences from the
/// xterm model that this machine captures (r7 probes):
/// - Ground processes text in bulk (multibyte chars never leave Ground);
/// - Escape/CSI-family handlers IGNORE high bytes (the context stands);
/// - OSC ends at its ESC immediately (state -> Escape, no osc-escape
///   intermediate), and DCS passthrough terminates on a RAW 0x9C.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum VteState {
    #[default]
    Ground,
    Escape,
    EscapeIntermediate,
    CsiEntry,
    CsiParam,
    CsiIntermediate,
    CsiIgnore,
    DcsEntry,
    DcsParam,
    DcsIntermediate,
    DcsIgnore,
    DcsPassthrough,
    OscString,
    SosPmApcString,
}

/// One physical byte through the vte model. Mirrors vte 0.15's
/// `change_state`/`anywhere` dispatch exactly (state transitions only).
fn vte_step(state: VteState, b: u8) -> VteState {
    use VteState::*;
    // vte's `anywhere`: CAN/SUB execute to Ground; ESC enters Escape.
    // (Applied per-state below where vte calls it; the states vte routes
    // through `anywhere` unconditionally are DcsIgnore/SosPmApc.)
    let anywhere = |s: VteState, b: u8| -> VteState {
        match b {
            0x18 | 0x1A => Ground,
            0x1B => Escape,
            _ => s,
        }
    };
    match state {
        Ground => match b {
            0x1B => Escape,
            _ => Ground, // bulk print/execute path never leaves Ground
        },
        Escape => match b {
            0x00..=0x17 | 0x19 | 0x1C..=0x1F => Escape, // execute
            0x20..=0x2F => EscapeIntermediate,
            0x50 => DcsEntry, // ESC P
            0x58 | 0x5E | 0x5F => SosPmApcString,
            0x5B => CsiEntry,  // ESC [
            0x5D => OscString, // ESC ]
            0x18 | 0x1A => Ground,
            0x1B => Escape,
            0x30..=0x4F | 0x51..=0x57 | 0x59 | 0x5A | 0x5C | 0x60..=0x7E => Ground,
            _ => Escape, // 0x7F and ALL high bytes: ignored, context stands
        },
        EscapeIntermediate => match b {
            0x00..=0x17 | 0x19 | 0x1C..=0x1F => EscapeIntermediate,
            0x20..=0x2F => EscapeIntermediate,
            0x30..=0x7E => Ground,
            _ => anywhere(EscapeIntermediate, b),
        },
        CsiEntry => match b {
            0x00..=0x17 | 0x19 | 0x1C..=0x1F => CsiEntry,
            0x20..=0x2F => CsiIntermediate,
            0x30..=0x3F => CsiParam,
            0x40..=0x7E => Ground,
            _ => anywhere(CsiEntry, b),
        },
        CsiParam => match b {
            0x00..=0x17 | 0x19 | 0x1C..=0x1F => CsiParam,
            0x20..=0x2F => CsiIntermediate,
            0x30..=0x3B => CsiParam,
            0x3C..=0x3F => CsiIgnore,
            0x40..=0x7E => Ground,
            0x7F => CsiParam,
            _ => anywhere(CsiParam, b),
        },
        CsiIntermediate => match b {
            0x00..=0x17 | 0x19 | 0x1C..=0x1F => CsiIntermediate,
            0x20..=0x2F => CsiIntermediate,
            0x30..=0x3F => CsiIgnore,
            0x40..=0x7E => Ground,
            0x7F => CsiIntermediate,
            _ => anywhere(CsiIntermediate, b),
        },
        CsiIgnore => match b {
            0x00..=0x17 | 0x19 | 0x1C..=0x1F => CsiIgnore,
            0x20..=0x3F => CsiIgnore,
            0x40..=0x7E => Ground,
            0x7F => CsiIgnore,
            _ => anywhere(CsiIgnore, b),
        },
        DcsEntry => match b {
            0x00..=0x17 | 0x19 | 0x1C..=0x1F => DcsEntry,
            0x20..=0x2F => DcsIntermediate,
            0x30..=0x3F => DcsParam,
            0x40..=0x7E => DcsPassthrough, // hook
            0x7F => DcsEntry,
            _ => anywhere(DcsEntry, b),
        },
        DcsParam => match b {
            0x00..=0x17 | 0x19 | 0x1C..=0x1F => DcsParam,
            0x20..=0x2F => DcsIntermediate,
            0x30..=0x3B => DcsParam,
            0x3C..=0x3F => DcsIgnore,
            0x40..=0x7E => DcsPassthrough,
            0x7F => DcsParam,
            _ => anywhere(DcsParam, b),
        },
        DcsIntermediate => match b {
            0x00..=0x17 | 0x19 | 0x1C..=0x1F => DcsIntermediate,
            0x20..=0x2F => DcsIntermediate,
            0x30..=0x3F => DcsIgnore,
            0x40..=0x7E => DcsPassthrough,
            0x7F => DcsIntermediate,
            _ => anywhere(DcsIntermediate, b),
        },
        DcsIgnore => anywhere(DcsIgnore, b),
        DcsPassthrough => match b {
            0x18 | 0x1A => Ground,
            0x1B => Escape,      // unhook, escape successor drives a fresh sequence
            0x9C => Ground,      // RAW ST terminates the passthrough (r7 R7-03)
            _ => DcsPassthrough, // put/ignore: content, context stands
        },
        OscString => match b {
            0x07 => Ground, // BEL
            0x18 | 0x1A => Ground,
            0x1B => Escape, // the OSC ends HERE for vte (r7 R7-02)
            _ => OscString, // put: content, context stands
        },
        SosPmApcString => anywhere(SosPmApcString, b),
    }
}

/// Decode a completed UTF-8 collection to its codepoint. `None` = the
/// byte sequence is an INVALID encoding (overlong, surrogate, or beyond
/// U+10FFFF): the decoder consumes it and emits U+FFFD internally, and
/// NO character reaches the parser (r4 F06 — xterm keeps an open escape
/// open across `E0 80 80` / `ED A0 80`).
fn decode_codepoint(bytes: [u8; 4], len: usize) -> Option<u32> {
    let cp = match bytes[0] {
        0xC2..=0xDF => u32::from(bytes[0] & 0x1F) << 6 | u32::from(bytes[1] & 0x3F),
        0xE0..=0xEF => {
            // Overlong guard: E0 must be followed by A0..BF.
            if bytes[0] == 0xE0 && bytes[1] < 0xA0 {
                return None;
            }
            // Surrogate guard: ED above 9F would land in U+D800..U+DFFF.
            if bytes[0] == 0xED && bytes[1] > 0x9F {
                return None;
            }
            u32::from(bytes[0] & 0x0F) << 12
                | u32::from(bytes[1] & 0x3F) << 6
                | u32::from(bytes[2] & 0x3F)
        }
        0xF0..=0xF4 => {
            debug_assert_eq!(len, 4);
            // Overlong guard: F0 must be followed by 90..BF.
            if bytes[0] == 0xF0 && bytes[1] < 0x90 {
                return None;
            }
            // Beyond U+10FFFF: F4 above 8F overflows the plane.
            if bytes[0] == 0xF4 && bytes[1] > 0x8F {
                return None;
            }
            u32::from(bytes[0] & 0x07) << 18
                | u32::from(bytes[1] & 0x3F) << 12
                | u32::from(bytes[2] & 0x3F) << 6
                | u32::from(bytes[3] & 0x3F)
        }
        // F5..=0xF7 are collected as four-byte candidates (r2 R08) but
        // can never decode below U+10FFFF — invalid, consumed.
        _ => return None,
    };
    if (0xD800..=0xDFFF).contains(&cp) {
        return None;
    }
    Some(cp)
}

// The REQ_ID_LEN import is a placeholder for module sizing symmetry with
// the emitter; drop once identity construction lands here.
const _: [u8; REQ_ID_LEN] = [0; REQ_ID_LEN];

#[cfg(test)]
mod tests {
    use super::*;

    /// r7 R7-01/02/03: the dual-parser intersection, driven by the full
    /// vte model. All rows probed against the real vte 0.15 + the patched
    /// xterm 5.5.0 by the reviewer.
    #[test]
    fn r7_dual_parser_intersection_matches_vte_and_xterm() {
        // R7-01: xterm's printable-final does NOT settle vte's context —
        // every one of these used to be a single-side FALSE SAFE.
        for (name, input) in [
            ("ESC + CJK", b"\x1b\xe4\xb8\xad".as_slice()),
            ("CSI + CJK", b"\x1b[\xe4\xb8\xad".as_slice()),
            ("DCS q ESC + CJK", b"\x1bPq\x1b\xe4\xb8\xad".as_slice()),
            ("OSC x ESC + CJK", b"\x1b]0;x\x1b\xe4\xb8\xad".as_slice()),
        ] {
            let mut t = ModeTracker::new();
            assert_eq!(
                t.feed(input),
                Boundary::NotYet,
                "{name}: vte's context is still open"
            );
        }
        // R7-02: the overlay used to keep a stale OSC tag across a real
        // ESC context switch — the full model follows vte into the DCS
        // and only its own terminators settle it.
        let mut t = ModeTracker::new();
        t.feed(b"\x1b]0;x\xc2\x85\x1bPq\xc2\x85");
        assert!(
            !t.at_safe_boundary(),
            "the BEL below must NOT clear a vte DCS (the old stale-OSC tag did)"
        );
        assert_eq!(
            t.feed(b"\x07"),
            Boundary::NotYet,
            "BEL does not close vte's DCS"
        );
        assert_eq!(
            t.feed(b"\x1b\\"),
            Boundary::SafeAt(2),
            "vte's ST settles it"
        );
        // ...and the ESC-followed CAN/SUB family settles cleanly now.
        let mut t = ModeTracker::new();
        t.feed(b"\x1b]0;x\xc2\x85");
        assert_eq!(
            t.feed(b"\x1b\x18"),
            Boundary::SafeAt(2),
            "ESC CAN settles both"
        );
        // R7-03: vte terminates its DCS passthrough on the RAW 0x9C.
        let mut t = ModeTracker::new();
        assert_eq!(t.feed(b"\x1bPq\xc2\x9c"), Boundary::SafeAt(5));
    }

    /// r6 F03: the DCS ends at its ESC — the successor byte drives a
    /// FRESH escape (xterm DCS_UNHOOK → Escape). Both the pure-ASCII
    /// successor and the invalid-UTF-8-interrupted variant must open the
    /// CSI and APPLY it (`?1h` used to be swallowed as passthrough and
    /// the tracker reported app_cursor=false while the real terminal had
    /// flipped it).
    #[test]
    fn r6_f03_dcs_escape_successor_drives_a_fresh_escape() {
        // `DCS q ESC [ ?1h` — pure ASCII successor.
        let mut t = ModeTracker::new();
        assert_eq!(t.feed(b"\x1bPq\x1b[?1h"), Boundary::SafeAt(8));
        assert!(t.state().0.app_cursor, "the CSI opened and applied");
        // `DCS q ESC E4 [ ?1h NEL` — the E4 candidate is interrupted by
        // the '[', which replays from the DcsEscape origin.
        let mut t = ModeTracker::new();
        assert_eq!(t.feed(b"\x1bPq\x1b\xe4[?1h\xc2\x85"), Boundary::SafeAt(11));
        assert!(t.state().0.app_cursor, "the replayed successor applied too");
    }

    /// r5 R01: DEL after an invalid-UTF-8 interruption is IGNORED in the
    /// escape family — both rows sat in ESCAPE/ESCAPE_INTERMEDIATE for
    /// the real xterm while the tracker closed them (false safe).
    #[test]
    fn r5_r01_del_after_invalid_utf8_stays_mid_escape() {
        let mut t = ModeTracker::new();
        assert_eq!(t.feed(&[0x1B, 0xE4, 0x7F]), Boundary::NotYet, "ESC E4 DEL");
        let mut t = ModeTracker::new();
        assert_eq!(
            t.feed(&[0x1B, b'(', 0xF5, 0x7F]),
            Boundary::NotYet,
            "ESC ( F5 DEL (intermediate)"
        );
    }

    /// r5 R02: the completion dispatch table (origin × char class) —
    /// executing C1 ends any context, a decoded printable terminates
    /// CSI-family and SOS/PM/APC (only OSC/DCS strings keep it as
    /// content). All rows probed against the release-patched xterm.
    #[test]
    fn r5_r02_decoded_chars_terminate_or_stay_per_state() {
        // Executing C1 (NEL) from OSC / DCS: xterm lands in Ground — but
        // vte keeps the decoded byte as string content (r6 F02), so the
        // point stays unsafe until vte closes the string itself (BEL for
        // OSC, ST for DCS).
        let mut t = ModeTracker::new();
        assert_eq!(
            t.feed(b"\x1b]0;x\xc2\x85"),
            Boundary::NotYet,
            "xterm is Ground, the holder's vte is mid-OSC"
        );
        assert_eq!(t.feed(b"\x07"), Boundary::SafeAt(1), "BEL closes vte's OSC");
        let mut t = ModeTracker::new();
        assert_eq!(t.feed(b"\x1bPq\xc2\x85"), Boundary::NotYet);
        assert_eq!(
            t.feed(b"\x1b\\"),
            Boundary::SafeAt(2),
            "ST closes vte's DCS"
        );
        // CSI + NEL / CSI + printable CJK then `?1h`: the xterm side
        // died at the decoded char (?1h prints, app_cursor untouched —
        // the tracker's report is what the REAL viewer sees), while vte
        // ignored the high bytes and DISPATCHED ?1h — both parsers end at
        // Ground, so the point is genuinely SAFE (the r7 R7-01 false-safe
        // was the SAME input WITHOUT a trailing dispatch: vte stays
        // mid-CSI there and the intersection must refuse).
        let mut t = ModeTracker::new();
        t.feed(b"\x1b[\xc2\x85?1h");
        assert!(
            !t.state().0.app_cursor,
            "the CSI after NEL never applied for xterm"
        );
        assert!(t.at_safe_boundary(), "both parsers dispatched and settled");
        let mut probe = ModeTracker::new();
        probe.feed(b"\x1b[\xc2\x85");
        assert!(
            !probe.at_safe_boundary(),
            "without the trailing dispatch, vte stays mid-CSI — unsafe"
        );
        let mut t = ModeTracker::new();
        t.feed(b"\x1b[\xe4\xb8\xad?1h");
        assert!(!t.state().0.app_cursor);
        assert!(t.at_safe_boundary(), "both parsers dispatched and settled");
        // SOS/PM/APC + printable: xterm Ground, vte's string stands.
        let mut t = ModeTracker::new();
        assert_eq!(
            t.feed(b"\x1bX\xe4\xb8\xad"),
            Boundary::NotYet,
            "vte's SOS/PM/APC string is still open"
        );
        // OSC / DCS passthrough still COLLECT decoded printables (content).
        let mut t = ModeTracker::new();
        assert_eq!(
            t.feed(b"\x1b]0;\xe4\xb8\xad"),
            Boundary::NotYet,
            "OSC keeps collecting"
        );
        let mut t = ModeTracker::new();
        assert_eq!(
            t.feed(b"\x1bPq\xe4\xb8\xad"),
            Boundary::NotYet,
            "DCS keeps collecting"
        );
    }

    /// r5 R03: a candidate started in GROUND must complete with the
    /// GROUND origin — the stale origin used to resurrect a closed OSC
    /// (`OSC é BEL 中` went back to OSC_STRING) or replay an interrupt
    /// as an Escape final (`ESC ¡ = ` set app_keypad).
    #[test]
    fn r5_r03_ground_candidates_carry_the_ground_origin() {
        // OSC é BEL, then 中 from Ground: prints, stays Ground (safe).
        let mut t = ModeTracker::new();
        assert_eq!(
            t.feed(b"\x1b]0;\xc2\xa9\x07\xe4\xb8\xad"),
            Boundary::SafeAt(10),
            "the Ground-origin candidate must not resurrect the OSC"
        );
        // ESC ¡ = : ¡ terminates the escape; the = prints (no keypad).
        let mut t = ModeTracker::new();
        t.feed(&[0x1B, 0xC2, 0xA1, 0xE4, 0x3D]);
        assert!(!t.state().0.app_keypad, "= prints, DECKPAM never ran");
    }

    /// r4 F05 (probed against the release-patched xterm 5.5.0): a decoded
    /// C1 is NOT inert content inside OSC/DCS/CSI — the introducers
    /// restart the parser context and ST terminates strings. Each row
    /// mirrors the reviewer's probe table exactly.
    #[test]
    fn r4_f05_decoded_c1_drives_osc_dcs_csi_states() {
        // `ESC ] 0;x C2 9B BEL`: U+009B ends the OSC and opens CSI; the
        // trailing BEL executes inside CSI — still unsafe.
        let mut t = ModeTracker::new();
        assert_eq!(t.feed(b"\x1b]0;x\xc2\x9b\x07"), Boundary::NotYet);
        assert!(!t.at_safe_boundary(), "OSC + decoded CSI must not be safe");

        // `ESC ] 0;x C2 90 q BEL`: U+0090 opens DCS passthrough; BEL does
        // NOT close DCS (B-04) — unsafe.
        let mut t = ModeTracker::new();
        assert_eq!(t.feed(b"\x1b]0;x\xc2\x90q\x07"), Boundary::NotYet);
        assert!(!t.at_safe_boundary(), "OSC + decoded DCS must not be safe");

        // `ESC [ C2 9D m`: U+009D opens an OSC from CSI-param; 'm' is OSC
        // content, unterminated — unsafe.
        let mut t = ModeTracker::new();
        assert_eq!(t.feed(b"\x1b[\xc2\x9dm"), Boundary::NotYet);
        assert!(!t.at_safe_boundary(), "CSI + decoded OSC must not be safe");

        // `ESC P q C2 9C`: U+009C (ST) closes the DCS for XTERM, and the
        // holder's vte terminates its passthrough on the RAW 0x9C byte —
        // both parsers settle, a genuine safe point (r7 R7-03: the r6
        // overlay wrongly kept it pending).
        let mut t = ModeTracker::new();
        assert_eq!(t.feed(b"\x1bPq\xc2\x9c"), Boundary::SafeAt(5));

        // `ESC P q C2 9B ?1h`: U+009B restarts as CSI for xterm; ?1h
        // applies DECCKM — but vte is still inside the DCS, so the point
        // is unsafe until vte's own terminator (BEL does NOT close a DCS).
        let mut t = ModeTracker::new();
        t.feed(b"\x1bPq\xc2\x9b?1h");
        assert!(
            t.state().0.app_cursor,
            "the CSI after the decoded introducer dispatched"
        );
        assert!(!t.at_safe_boundary(), "vte's DCS is still open");
        t.feed(b"\x07");
        assert!(!t.at_safe_boundary(), "BEL does not close vte's DCS either");
        t.feed(b"\x1b\\");
        assert!(t.at_safe_boundary(), "vte's ST settles both parsers");
    }

    /// r4 F06: an invalid UTF-8 sequence never wipes the parser context —
    /// the interrupting byte reprocesses from where the candidate STARTED
    /// (all five rows probed unsafe/still-escape in real xterm).
    #[test]
    fn r4_f06_invalid_utf8_keeps_the_parser_context() {
        for case in [
            (&b"\x1b\xe4\x07"[..], "ESC E4 BEL"),
            (&b"\x1b\x80\x07"[..], "ESC 80 BEL"),
            (&b"\x1b\xc0\x07"[..], "ESC C0 BEL"),
            (&b"\x1b\xe0\x80\x80"[..], "ESC E0 80 80 (overlong)"),
            (&b"\x1b\xed\xa0\x80"[..], "ESC ED A0 80 (surrogate)"),
        ] {
            let mut t = ModeTracker::new();
            assert_eq!(
                t.feed(case.0),
                Boundary::NotYet,
                "{} must stay mid-escape (no false safe)",
                case.1
            );
        }
        // The xterm side completes these escapes (printable final) — but
        // the holder's vte ignores high bytes in the escape family, so
        // the intersection stays unsafe until an ASCII byte resolves it
        // (r7 R7-01).
        let mut t = ModeTracker::new();
        assert_eq!(
            t.feed(b"\x1b\xf0\x9f\x98\x80"),
            Boundary::NotYet,
            "ESC + emoji: vte still mid-escape"
        );
        let mut t = ModeTracker::new();
        assert_eq!(
            t.feed(b"\x1b(\xe4\xb8\xad"),
            Boundary::NotYet,
            "ESC ( + CJK: vte still mid-intermediate"
        );
        // A decoded NEL (U+0085) from Ground executes — safe.
        let mut t = ModeTracker::new();
        assert_eq!(t.feed(&[0xC2, 0x85]), Boundary::SafeAt(2));
    }

    /// B-01: `ESC BEL` — BEL executes inside Escape; still unsafe.
    #[test]
    fn b01_esc_bel_is_not_a_safe_point() {
        let mut t = ModeTracker::new();
        assert_eq!(t.feed(&[0x1B]), Boundary::NotYet);
        assert_eq!(t.feed(&[0x07]), Boundary::NotYet);
        assert!(!t.at_safe_boundary());
        // A following final byte closes it.
        assert_eq!(t.feed(b"A"), Boundary::SafeAt(1));
    }

    /// B-02: `C2 9B` decodes to U+009B = CSI introducer for xterm; the
    /// tracker must sit in an open CSI context (and poison the screen for
    /// non-reinterpreting parsers).
    #[test]
    fn b02_utf8_c1_csi_opens_a_csi_context() {
        let mut t = ModeTracker::new();
        assert_eq!(t.feed(&[0xC2]), Boundary::NotYet);
        assert_eq!(t.feed(&[0x9B]), Boundary::NotYet);
        assert!(!t.at_safe_boundary(), "U+009B left the parser in CSI");
        // Parameter then final byte closes it.
        assert_eq!(t.feed(b"0m"), Boundary::SafeAt(2));
        assert!(t.state().1.screen_poisoned, "C1-via-UTF-8 is a divergence");
    }

    /// B-03: `OSC … ESC [ 1` — the ESC ends the OSC and `[` starts a CSI;
    /// the trailing parameter leaves it unsafe.
    #[test]
    fn b03_osc_esc_bracket_lands_in_open_csi() {
        let mut t = ModeTracker::new();
        let seq = [0x1B, b']', b'0', b';', b'x', 0x1B, b'[', b'1'];
        assert_eq!(t.feed(&seq), Boundary::NotYet);
        assert!(!t.at_safe_boundary());
        // Terminating the CSI makes it safe again.
        assert_eq!(t.feed(b"m"), Boundary::SafeAt(1));
    }

    /// B-04: BEL inside DCS passthrough does NOT close the DCS.
    #[test]
    fn b04_bel_does_not_close_dcs() {
        let mut t = ModeTracker::new();
        assert_eq!(t.feed(&[0x1B, b'P', b'q', 0x07]), Boundary::NotYet);
        assert!(!t.at_safe_boundary());
        assert_eq!(t.feed(&[0x1B, b'\\']), Boundary::SafeAt(2));
    }

    /// B-05: OSC/DCS + bare ESC stays in an escape-pending state (never
    /// straight back to Ground).
    #[test]
    fn b05_bare_esc_in_string_states_is_unsafe() {
        let mut t = ModeTracker::new();
        assert_eq!(
            t.feed(&[0x1B, b']', b'0', b';', b'x', 0x1B]),
            Boundary::NotYet
        );
        assert!(!t.at_safe_boundary());
        let mut t2 = ModeTracker::new();
        assert_eq!(t2.feed(&[0x1B, b'P', b'q', 0x1B]), Boundary::NotYet);
        assert!(!t2.at_safe_boundary());
    }

    /// B-06: a CSI cut across the sampling point is unsafe until the
    /// final byte arrives; the cut waits for it.
    #[test]
    fn b06_half_csi_across_the_cut_waits_for_the_final_byte() {
        let mut t = ModeTracker::new();
        // The open prefix arrives in an ordinary commit; the request
        // becomes ready while the CSI is unfinished.
        assert_eq!(
            t.feed(&[0x1B, b'[', b'?', b'1', b'0', b'4']),
            Boundary::NotYet
        );
        // The cut waits for the sequence to finish inside the next block.
        let (boundary, consumed) = t.feed_till_safe(b"9h");
        assert_eq!(boundary, Boundary::SafeAt(2));
        assert_eq!(consumed, 2, "both closing bytes joined the sampled picture");
        // A request already safe BEFORE a block samples at offset 0 — the
        // whole block stays ordered after the snapshot (earliest cut wins).
        let (boundary, consumed) = t.feed_till_safe(b"xy");
        assert_eq!((boundary, consumed), (Boundary::SafeAt(0), 0));
    }

    /// B-07: a 48-byte parameter resolves to 1002 — no 32-byte truncation,
    /// no stale mode.
    #[test]
    fn b07_long_parameter_resolves_without_truncation() {
        let mut t = ModeTracker::new();
        let mut seq = vec![0x1B, b'[', b'?'];
        seq.extend(std::iter::repeat_n(b'0', 40));
        seq.extend(b"1002h");
        assert_eq!(seq.len(), 3 + 40 + 5);
        assert_eq!(t.feed(&seq), Boundary::SafeAt(seq.len()));
        let (modes, axes, _) = t.state();
        assert_eq!(modes.mouse_protocol, MouseProtocol::Button);
        assert!(axes.trusted, "48 bytes is far below the degradation limit");
    }

    /// B-08: a half UTF-8 codepoint at the cut is unsafe; the full
    /// character makes it safe.
    #[test]
    fn b08_half_utf8_codepoint_is_unsafe() {
        let mut t = ModeTracker::new();
        assert_eq!(t.feed(&[0xE4, 0xB8]), Boundary::NotYet);
        assert!(!t.at_safe_boundary());
        let (b, consumed) = t.feed_till_safe(&[0xAD]);
        assert_eq!(b, Boundary::SafeAt(1));
        assert_eq!(consumed, 1);
        // 4-byte emoji cut after 3 bytes: same rule.
        let mut t2 = ModeTracker::new();
        assert_eq!(t2.feed(&[0xF0, 0x9F, 0x98]), Boundary::NotYet);
        assert_eq!(t2.feed(&[0x80]), Boundary::SafeAt(1));
    }

    /// The sampler's mid-block cut: state safe at k, remaining bytes held
    /// back for the commit ordered AFTER the snapshot.
    #[test]
    fn feed_till_safe_returns_the_first_safe_offset() {
        let mut t = ModeTracker::new();
        // An escape left open by the previous commit: the request waits
        // mid-sequence.
        assert_eq!(t.feed(&[b'x', b'y', 0x1B]), Boundary::NotYet);
        // This block closes the escape at offset 0 ('A') and then opens a
        // 1049h; the FIRST safe offset is 1 — before the CSI starts. The
        // rest (`ESC[?1049hz`) is held back for the commit AFTER the
        // snapshot.
        let block = [b'A', 0x1B, b'[', b'?', b'1', b'0', b'4', b'9', b'h', b'z'];
        let (boundary, consumed) = t.feed_till_safe(&block);
        assert_eq!(boundary, Boundary::SafeAt(1));
        assert_eq!(consumed, 1, "only the closing byte joined the picture");
        // The held-back tail re-feeds in the next commit and ends safe.
        assert_eq!(t.feed(&block[1..]), Boundary::SafeAt(9));
    }

    /// P-01: repeated `?1049h` poisons the screen (xterm keeps the
    /// alternate contents; vt100-style parsers clear them).
    #[test]
    fn p01_repeated_1049h_poisons() {
        let mut t = ModeTracker::new();
        t.feed(b"\x1b[?1049h");
        t.feed(b"\x1b[?1049h");
        let (modes, axes, _) = t.state();
        assert!(modes.alt_buffer);
        assert!(axes.screen_poisoned);
    }

    /// P-03: compound private parameter `?1047;25h` still activates 1047
    /// (parameter-list parsing, not whole-string matching) and poisons.
    #[test]
    fn p03_compound_private_params_parse_per_parameter() {
        let mut t = ModeTracker::new();
        t.feed(b"\x1b[?1047;25h");
        let (modes, axes, _) = t.state();
        assert!(modes.alt_buffer, "1047 activated inside the compound list");
        assert!(axes.screen_poisoned, "47-family divergence entered history");
    }

    /// P-04: compound SGR `31;9` — 9 (strike) is outside the expressible
    /// subset, so attrs degrade (and stay degraded for this baseline).
    #[test]
    fn p04_compound_sgr_with_unsupported_attr_degrades() {
        let mut t = ModeTracker::new();
        t.feed(b"\x1b[31;9m");
        let (_, axes, _) = t.state();
        assert!(!axes.attrs_expressible);
        assert!(axes.trusted);
    }

    /// C2.2 row 9/1000/1002/1003: protocols are mutually exclusive and
    /// ANY l clears the whole family (mirror xterm, don't clear only the
    /// matching one).
    #[test]
    fn mouse_protocol_family_is_exclusive_and_l_clears_all() {
        let mut t = ModeTracker::new();
        t.feed(b"\x1b[?1002h");
        assert_eq!(t.state().0.mouse_protocol, MouseProtocol::Button);
        // Switch to 1003 without an l: overwrite.
        t.feed(b"\x1b[?1003h");
        assert_eq!(t.state().0.mouse_protocol, MouseProtocol::Any);
        // 9h: downgrade overwrite.
        t.feed(b"\x1b[?9h");
        assert_eq!(t.state().0.mouse_protocol, MouseProtocol::Click);
        // ANY l clears the family.
        t.feed(b"\x1b[?1000l");
        assert_eq!(t.state().0.mouse_protocol, MouseProtocol::Off);
    }

    /// Stale-mouse drop window edge counting (TUI exit residue): the
    /// counter must catch a tracking→Off transition even when the ON and
    /// the OFF ride in ONE feed block (the V2 released tail re-joins
    /// several reads), and RIS (`ESC c`) counts as an exit too.
    #[test]
    fn mouse_off_transitions_count_block_internal_edges_and_ris() {
        let mut t = ModeTracker::new();
        assert_eq!(t.mouse_off_transitions(), 0);
        // Off→On→Off inside a single feed.
        t.feed(b"\x1b[?1003h\x1b[?1006h...\x1b[?1006l\x1b[?1003l");
        assert_eq!(t.mouse_off_transitions(), 1);
        assert_eq!(t.state().0.mouse_protocol, MouseProtocol::Off);
        // Re-arm, then ON→OFF→ON in one block: the edge still counts (the
        // first TUI's in-flight reports are stale), end-state is tracking.
        t.feed(b"\x1b[?1002h");
        t.feed(b"\x1b[?1002l\x1b[?1003h");
        assert_eq!(t.mouse_off_transitions(), 2);
        assert_eq!(t.state().0.mouse_protocol, MouseProtocol::Any);
        // Repeated OFF while already off: no extra edge.
        t.feed(b"\x1b[?1003l");
        t.feed(b"\x1b[?1000l");
        assert_eq!(t.mouse_off_transitions(), 3);
        // RIS exit path: re-arm, then `ESC c` — counts like an l.
        t.feed(b"\x1b[?1003h");
        t.feed(b"\x1bc");
        assert_eq!(t.mouse_off_transitions(), 4);
        assert_eq!(t.state().0.mouse_protocol, MouseProtocol::Off);
    }

    /// C2.2 row 1005/1006/1016: 1005 ignored, 1006/1016 overwrite, any l
    /// back to default — and NONE of it is screen poison.
    #[test]
    fn mouse_encoding_never_poisons_the_screen() {
        let mut t = ModeTracker::new();
        t.feed(b"\x1b[?1005h");
        assert_eq!(
            t.state().0.mouse_encoding,
            MouseEncoding::Default,
            "1005 ignored"
        );
        // F18: 1016 (pixels) and 1006 (cells) are DISTINCT encodings;
        // the later set overwrites, and any l returns to default.
        t.feed(b"\x1b[?1016h");
        assert_eq!(t.state().0.mouse_encoding, MouseEncoding::SgrPixels);
        t.feed(b"\x1b[?1006h");
        assert_eq!(t.state().0.mouse_encoding, MouseEncoding::SgrCells);
        t.feed(b"\x1b[?1016h");
        assert_eq!(t.state().0.mouse_encoding, MouseEncoding::SgrPixels);
        t.feed(b"\x1b[?1006l");
        assert_eq!(t.state().0.mouse_encoding, MouseEncoding::Default);
        assert!(!t.state().1.screen_poisoned);
    }

    /// C2.2 row 1004/1/66/2004 + `ESC =` / `ESC >`: plain end-state
    /// mirroring.
    #[test]
    fn simple_modes_mirror_their_end_state() {
        let mut t = ModeTracker::new();
        t.feed(b"\x1b[?1004h\x1b[?1h\x1b[?66h\x1b[?2004h");
        let (modes, _, _) = t.state();
        assert!(
            modes.focus_report && modes.app_cursor && modes.app_keypad && modes.bracketed_paste
        );
        t.feed(b"\x1b>");
        let (modes, _, _) = t.state();
        // F18: ESC > is keypad-only; appCursor (?1) survives it.
        assert!(modes.app_cursor, "ESC > must not clear DECCKM");
        assert!(!modes.app_keypad);
    }

    /// C2.2 row DECSTR: soft reset keeps alt + mouse, resets the rest,
    /// and poisons the screen.
    #[test]
    fn decstr_keeps_alt_and_mouse_but_poisons() {
        let mut t = ModeTracker::new();
        t.feed(b"\x1b[?1049h\x1b[?1002h\x1b[?1h\x1b[?2004h");
        t.feed(b"\x1b[!p");
        let (modes, axes, _) = t.state();
        assert!(modes.alt_buffer, "DECSTR keeps the alt buffer");
        assert_eq!(
            modes.mouse_protocol,
            MouseProtocol::Button,
            "DECSTR keeps the mouse protocol"
        );
        assert!(!modes.app_cursor, "DECSTR resets appCursor");
        assert!(!modes.bracketed_paste, "DECSTR resets paste");
        assert!(axes.screen_poisoned, "DECSTR's screen divergence poisons");
    }

    /// C2.2 row RIS: full declared reset — but poison and the
    /// continuation sticky flags survive it (DRAFT-CONT-3).
    #[test]
    fn ris_resets_declared_state_but_not_history() {
        let mut t = ModeTracker::new();
        // F25: a PLAIN 1049h no longer poisons — use the 47 divergence
        // set for the sticky-poison assertion.
        t.feed(b"\x1b[?47h\x1b[?1002h\x1b7");
        assert!(t.state().1.screen_poisoned);
        t.feed(b"\x1bc");
        let (modes, axes, _) = t.state();
        assert!(!modes.alt_buffer, "RIS resets the alt buffer");
        assert_eq!(modes.mouse_protocol, MouseProtocol::Off);
        assert!(axes.screen_poisoned, "poison survives RIS");
        assert!(
            axes.seen_saved_cursor_since_baseline,
            "sticky flag survives RIS"
        );
    }

    /// DRAFT-CONT-2: every documented save/restore route raises the
    /// sticky flag (1048/1049, ESC 7/8, CSI s/u).
    #[test]
    fn saved_cursor_routes_all_raise_the_sticky_flag() {
        for seq in [
            &b"\x1b[?1048h"[..],
            b"\x1b[?1049h",
            b"\x1b7",
            b"\x1b8",
            b"\x1b[s",
            b"\x1b[u",
        ] {
            let mut t = ModeTracker::new();
            t.feed(seq);
            assert!(
                t.state().1.seen_saved_cursor_since_baseline,
                "{seq:?} must raise the sticky flag"
            );
        }
    }

    /// DECSTBM with a non-default region marks the continuation axis; the
    /// default region (`CSI r` bare or `1;<rows> r`) does not.
    #[test]
    fn scroll_region_axis_tracks_decstbm() {
        let mut t = ModeTracker::new();
        t.feed(b"\x1b[5;20r");
        assert!(t.state().1.non_default_scroll_region);
        t.feed(b"\x1b[r");
        assert!(
            !t.state().1.non_default_scroll_region,
            "bare CSI r restores the default"
        );
        t.feed(b"\x1b[1;24r");
        assert!(
            !t.state().1.non_default_scroll_region,
            "1;rows is the default region"
        );
    }

    /// Poison is sticky across baselines: a new trusted lineage never
    /// launders history (DRAFT-CONT-3).
    #[test]
    fn poison_survives_baseline_rolls() {
        let mut t = ModeTracker::new();
        t.feed(b"\x1b[?1049h\x1b[?1049h");
        assert!(t.state().1.screen_poisoned);
        t.new_baseline();
        let (_, axes, baseline) = t.state();
        assert_eq!(baseline, 1);
        assert!(axes.screen_poisoned);
    }

    /// C-01/C-02/C-03: no redraw, resize, or silence can clear poison —
    /// the API has no clear entry at all this milestone, so the guarantee
    /// is structural. This test pins it against accidental additions: the
    /// only public mutators are feed*/set_geometry/new_baseline, and none
    /// of them touches an already-set poison flag through ordinary bytes.
    #[test]
    fn c01_c03_no_redraw_or_silence_clears_poison() {
        let mut t = ModeTracker::new();
        t.feed(b"\x1b[?1049h\x1b[?1049h"); // P-01 divergence
        assert!(t.state().1.screen_poisoned);
        // Same-bytes full repaint (C-01)...
        t.feed(b"\x1b[2J\x1b[HNEW");
        // ...resize with geometry (C-02)...
        t.set_geometry(40);
        // ...and a long silent idle (C-03 — nothing feeds) all leave the
        // poison set; only a future protocol-level proof may clear it.
        assert!(
            t.state().1.screen_poisoned,
            "C-01: repaint does not clear poison"
        );
        // Repaint bytes themselves still parse and the state stays safe.
        assert!(t.at_safe_boundary());
    }

    /// F08 (codex M3 review, verified against the patched xterm): every
    /// one of these stop positions leaves the REAL parser mid-context —
    /// the tracker must never call them safe.
    #[test]
    fn f08_uncovered_stop_positions_stay_unsafe() {
        let cases: &[(&str, &[u8])] = &[
            ("ESC ESC", &[0x1B, 0x1B]),
            ("ESC ( charset", &[0x1B, b'(']),
            ("SOS", &[0x1B, b'X']),
            ("C1 SOS via UTF-8", &[0xC2, 0x98]),
            ("CSI ! 1 (ignore)", &[0x1B, b'[', b'!', b'1']),
            ("invalid lead C0 parks", &[0xC0]),
            ("invalid lead F5 parks", &[0xF5]),
            ("ESC + UTF-8 lead", &[0x1B, 0xE4]),
            // r2 R08 (probed against the patched xterm): the parser state
            // owns the byte classes below — the decoder's multibyte
            // interim does NOT close a parser context.
            ("ESC ( ESC stays Escape", &[0x1B, b'(', 0x1B]),
            ("CSI ! 1 ESC stays Escape", &[0x1B, b'[', b'!', b'1', 0x1B]),
            (
                "CSI ignore swallows CJK",
                &[0x1B, b'[', b'!', b'1', 0xE4, 0xB8, 0xAD],
            ),
            ("ESC + BOM stays Escape", &[0x1B, 0xEF, 0xBB, 0xBF]),
            ("F5 80 four-byte candidate waits", &[0xF5, 0x80]),
        ];
        for (name, input) in cases {
            let mut t = ModeTracker::new();
            assert_eq!(
                t.feed(input),
                Boundary::NotYet,
                "{name} must stay unsafe at the stop position"
            );
        }
        // Each resolves to safety through its real continuation:
        let mut t = ModeTracker::new();
        t.feed(&[0x1B, 0x1B]);
        assert_eq!(t.feed(b"["), Boundary::NotYet, "still CSI");
        assert_eq!(t.feed(b"m"), Boundary::SafeAt(1));
        let mut t = ModeTracker::new();
        t.feed(&[0x1B, b'(']);
        assert_eq!(t.feed(b"B"), Boundary::SafeAt(1), "charset final closes");
        let mut t = ModeTracker::new();
        t.feed(&[0x1B, b'X']);
        assert_eq!(t.feed(b"abc"), Boundary::NotYet, "SOS body");
        assert_eq!(t.feed(&[0x1B, b'\\']), Boundary::SafeAt(2), "ST closes SOS");
        let mut t = ModeTracker::new();
        t.feed(&[0x1B, b'[', b'!', b'1']);
        assert_eq!(t.feed(b"p"), Boundary::SafeAt(1), "ignore ends at final");
        let mut t = ModeTracker::new();
        t.feed(&[0xC0]);
        // A continuation is swallowed with the invalid lead (U+FFFD).
        assert_eq!(t.feed(&[0x80]), Boundary::SafeAt(1));
        let mut t = ModeTracker::new();
        t.feed(&[0xC0]);
        // A printable is reprocessed: 'A' prints.
        assert_eq!(t.feed(b"A"), Boundary::SafeAt(1));
        let mut t = ModeTracker::new();
        t.feed(&[0x1B, 0xE4]);
        // r3 N05 (probed): the decoded PRINTABLE character is a FINAL for
        // the open escape on the XTERM side — but the holder's vte parses
        // raw bytes and its Escape handler IGNORES high bytes, so the
        // intersection stays unsafe until an ASCII byte resolves it (r7
        // R7-01: this used to be a single-side SafeAt — a false safe).
        assert_eq!(
            t.feed(&[0xB8, 0xAD]),
            Boundary::NotYet,
            "xterm closed it; vte is still mid-escape"
        );
        assert_eq!(
            t.feed(b"m"),
            Boundary::SafeAt(1),
            "the ASCII final settles both"
        );
        // A BARE continuation is dropped — Ground is immediately safe
        // again (the old one-beat park needlessly waited).
        let mut t = ModeTracker::new();
        assert_eq!(
            t.feed(&[0x80]),
            Boundary::SafeAt(1),
            "stray continuation drops"
        );
        // The F5-family candidate resolves: three continuations complete
        // the (invalid) four-byte candidate and Ground is safe again.
        let mut t = ModeTracker::new();
        assert_eq!(t.feed(&[0xF5, 0x80]), Boundary::NotYet);
        assert_eq!(
            t.feed(&[0x80, 0x80]),
            Boundary::SafeAt(2),
            "candidate resolves"
        );
        // F8..FF drop outright (r3 N05 probe: lone FF → Ground, interim
        // empty) — no candidate, immediately safe.
        let mut t = ModeTracker::new();
        assert_eq!(t.feed(&[0xFF]), Boundary::SafeAt(1), "F8..FF drops");
        // r3 N05 (probed): a decoded C1 control EXECUTES from a non-Ground
        // origin — ESC + U+009D (OSC) opens an OSC context, unsafe.
        let mut t = ModeTracker::new();
        t.feed(&[0x1B, 0xC2]);
        assert_eq!(
            t.feed(&[0x9D]),
            Boundary::NotYet,
            "ESC + C1-OSC via UTF-8 opens an OSC context"
        );
        // The BEL closes the XTERM-side OSC — but vte never left Escape
        // (its handler ignored the C2/9D high bytes); only an ASCII final
        // settles BOTH parsers (r7 dual-parser semantics).
        assert_eq!(
            t.feed(&[0x07]),
            Boundary::NotYet,
            "BEL closed the xterm side only; vte is still mid-escape"
        );
        assert_eq!(
            t.feed(b"m"),
            Boundary::SafeAt(1),
            "the ASCII final settles both"
        );
    }

    /// r2 R15: SGR parameters execute IN ORDER — an embedded 0 resets
    /// what came before it in the same list (`CSI 1;0 m` leaves dim
    /// expressible, not a bold+dim divergence).
    #[test]
    fn r15_sgr_embedded_reset_executes_in_order() {
        let mut t = ModeTracker::new();
        t.feed(b"\x1b[1;0m\x1b[2m");
        let (_, axes, _) = t.state();
        let attrs_expressible = axes.attrs_expressible;
        assert!(
            attrs_expressible,
            "bold was reset by the embedded 0; dim alone is expressible"
        );
        // And the plain combination still degrades (F16 pin).
        let mut t = ModeTracker::new();
        t.feed(b"\x1b[1;2m");
        let (_, axes, _) = t.state();
        assert!(!axes.attrs_expressible, "bold+dim still degrades");
        // RIS ends the combination lineage: bold, RIS, then dim does NOT
        // read as a live combination (the pre-RIS bold lineage is gone).
        let mut t = ModeTracker::new();
        t.feed(b"\x1b[1m");
        t.feed(b"\x1bc");
        t.feed(b"\x1b[2m");
        let (_, axes, _) = t.state();
        assert!(
            axes.attrs_expressible,
            "RIS cleared the bold flag; the later dim alone is expressible"
        );
    }

    /// r3 N11: bottom clamps to the screen height BEFORE the validity
    /// check — `CSI 40;50r` on a 40-row terminal is ignored (the old
    /// unclamped compare flagged a non-default region that never was).
    #[test]
    fn r11_decstbm_bottom_clamps_before_validity() {
        let mut t = ModeTracker::new();
        t.set_geometry(40);
        t.feed(b"\x1b[40;50r"); // bottom 50 clamps to 40 → bot <= top → ignored
        let (_, axes, _) = t.state();
        assert!(
            !axes.non_default_scroll_region,
            "the clamped-then-ignored setting never happened"
        );
        // A below-screen bottom stays non-default (1;30 on 40 rows).
        t.feed(b"\x1b[1;30r");
        let (_, axes, _) = t.state();
        assert!(axes.non_default_scroll_region);
    }

    /// r2 R16: an invalid DECSTBM (bottom <= top) is IGNORED — the
    /// previous region stands.
    #[test]
    fn r16_invalid_decstbm_keeps_the_previous_region() {
        let mut t = ModeTracker::new();
        t.set_geometry(40);
        t.feed(b"\x1b[5;3r"); // bottom < top: xterm ignores it
        let (_, axes, _) = t.state();
        assert!(
            !axes.non_default_scroll_region,
            "the invalid setting never happened"
        );
        // A valid non-default region still flags.
        t.feed(b"\x1b[1;30r");
        let (_, axes, _) = t.state();
        assert!(axes.non_default_scroll_region);
    }

    /// F08: DCS ESC CAN cancels to Ground (the old code resumed the
    /// passthrough — a needless wait until timeout).
    #[test]
    fn f08_dcs_esc_can_cancels() {
        let mut t = ModeTracker::new();
        t.feed(&[0x1B, b'P', b'q']);
        assert_eq!(
            t.feed(&[0x1B, 0x18]),
            Boundary::SafeAt(2),
            "ESC CAN cancels DCS"
        );
    }

    /// Keep the existing conservative full-eligibility rules for bold+dim
    /// and extended underline styles; partial replay now preserves both.
    #[test]
    fn f16_bold_dim_combination_and_subparams_degrade() {
        let mut t = ModeTracker::new();
        t.feed(b"\x1b[1;2m");
        assert!(
            !t.state().1.attrs_expressible,
            "bold+dim remains outside full eligibility"
        );
        t.feed(b"\x1b[0m");
        // The flags clear on reset; expressibility stays degraded for the
        // baseline (history poison rides separately) — but a FRESH
        // tracker proves the combination alone flips it.
        let mut fresh = ModeTracker::new();
        fresh.feed(b"\x1b[1m\x1b[2m");
        assert!(!fresh.state().1.attrs_expressible, "across sequences too");
        let mut colon = ModeTracker::new();
        colon.feed(b"\x1b[4:3m");
        assert!(!colon.state().1.attrs_expressible, "4:3 is not expressible");
    }

    /// F25: a plain FIRST 1049h degrades via the continuation flags, not
    /// as a confirmed screen divergence; the 47 family and REPEATED 1049h
    /// do poison.
    #[test]
    fn f25_plain_first_1049h_does_not_poison() {
        let mut t = ModeTracker::new();
        t.feed(b"\x1b[?1049h");
        let (modes, axes, _) = t.state();
        assert!(modes.alt_buffer);
        assert!(!axes.screen_poisoned, "no confirmed divergence yet");
        assert!(
            axes.seen_non_active_buffer_since_baseline,
            "continuation flag set"
        );
        assert!(axes.seen_saved_cursor_since_baseline);
        t.feed(b"\x1b[?1049l");
        assert!(!t.state().1.screen_poisoned, "plain 1049l neither");
        // The 47 divergence set poisons on first use.
        let mut forty_seven = ModeTracker::new();
        forty_seven.feed(b"\x1b[?47h");
        assert!(forty_seven.state().1.screen_poisoned);
    }

    /// Plain text with the ordinary control characters is safe at block
    /// end — the common case must not regress.
    #[test]
    fn ordinary_text_blocks_end_safe() {
        let mut t = ModeTracker::new();
        assert_eq!(t.feed(b"hello world\r\n"), Boundary::SafeAt(13));
        assert!(t.at_safe_boundary());
    }

    // ---- M5: pen state machine + continuation bytes ----

    /// Compound params fold in order (r2 R15 semantics carry to the pen):
    /// an embedded 0 resets what came before it in the SAME list.
    #[test]
    fn m5_pen_compound_params_execute_in_order() {
        let mut t = ModeTracker::new();
        t.feed(b"\x1b[1;31m");
        let pen = t.state().1.pen;
        assert!(pen.bold);
        assert_eq!(pen.fg, Some(PenColor::Palette(1)));
        t.feed(b"\x1b[0;44m");
        let pen = t.state().1.pen;
        assert!(!pen.bold, "embedded 0 reset the earlier 1");
        assert_eq!(pen.fg, None);
        assert_eq!(pen.bg, Some(PenColor::Palette(4)));
        // Clear-side params: 22/23/24/27 and 39/49.
        t.feed(b"\x1b[1;2;3;4;7;93m");
        t.feed(b"\x1b[23;27;49m");
        let pen = t.state().1.pen;
        assert!(pen.bold && pen.dim);
        assert!(!pen.italic && !pen.reverse);
        assert_eq!(pen.bg, None);
        assert_eq!(
            pen.fg,
            Some(PenColor::Palette(11)),
            "93 = bright yellow (slot 11)"
        );
    }

    #[test]
    fn csi_prefixes_do_not_become_sgr_or_dec_commands() {
        for command in [
            ">4;2m",
            ">4m",
            ">0m",
            ">1;3;7;8;9;53;48;5;42m",
            "=4m",
            "<4m",
            "?4m",
            ">1003h",
            "=1049h",
            "<2004h",
            ">r",
            ">s",
            ">u",
            ">!p",
            "?!p",
            "??1003h",
            "1?1003h",
            ">?1003h",
            "?1?m",
            "4>m",
        ] {
            let input = format!("\x1b[{command}");
            for split in 0..=input.len() {
                let mut tracker = ModeTracker::new();
                tracker.feed(b"\x1b[1;3;31;44m");
                let before = (*tracker.state().0, *tracker.state().1);
                tracker.feed(&input.as_bytes()[..split]);
                tracker.feed(&input.as_bytes()[split..]);
                assert_eq!(
                    (*tracker.state().0, *tracker.state().1),
                    before,
                    "command={command} split={split}"
                );
            }
        }
        let mut tracker = ModeTracker::new();
        tracker.feed(b"\x1b[?1003;1006h\x1b[4;2m");
        let (modes, axes, _) = tracker.state();
        assert_eq!(modes.mouse_protocol, MouseProtocol::Any);
        assert_eq!(modes.mouse_encoding, MouseEncoding::SgrCells);
        assert!(
            axes.pen.underline && axes.pen.dim,
            "plain SGR still applies"
        );
    }

    /// RIS resets the pen (xterm resets video attributes); DECSTR does
    /// NOT (no SGR entry in the VT510 soft-reset list) — a soft-reset
    /// must not repaint default over a colored session.
    #[test]
    fn m5_pen_ris_and_decstr_both_reset() {
        let mut ris = ModeTracker::new();
        ris.feed(b"\x1b[31m\x1bc");
        assert_eq!(ris.state().1.pen.fg, None, "RIS cleared the pen");

        // The TARGET is xterm 5.5.0, and its softReset resets
        // _curAttrData to the default (measured on the shipped bundle —
        // code review P1-7): follow the target, not the VT510 paper list.
        let mut decstr = ModeTracker::new();
        decstr.feed(b"\x1b[31m\x1b[!p");
        assert_eq!(
            decstr.state().1.pen.fg,
            None,
            "DECSTR resets the pen (xterm semantics)"
        );
    }

    /// ESC 7 / ESC 8 carry the pen (code review P1-7): vt100's
    /// restore_cursor restores saved attrs and so does xterm's DECRC.
    #[test]
    fn m5_pen_save_restore_roundtrip() {
        let mut t = ModeTracker::new();
        t.feed(b"\x1b[31m\x1b7\x1b[0m");
        assert_eq!(t.state().1.pen.fg, None, "SGR 0 cleared the pen");
        t.feed(b"\x1b8");
        assert_eq!(
            t.state().1.pen.fg,
            Some(PenColor::Palette(1)),
            "DECRC re-applied the saved red pen"
        );
    }

    /// SCS designation (code review P0-2): `ESC ( 0` marks the sticky
    /// charset axis; RIS clears it (the screen dies with the reset, so
    /// nothing survives that a designation would misrender).
    #[test]
    fn m5_charset_designation_marks_and_ris_clears() {
        let mut t = ModeTracker::new();
        t.feed(b"\x1b(0");
        assert!(t.state().1.charset_designated, "SCS seen");
        t.feed(b"q");
        assert!(t.state().1.charset_designated, "sticky under printing");
        t.feed(b"\x1bc");
        assert!(
            !t.state().1.charset_designated,
            "RIS clears with the screen"
        );
    }

    /// Continuation bytes: always lead with the reset (the body's
    /// per-cell runs leave the pen at the LAST cell's attrs), then the
    /// non-default params in canonical order.
    #[test]
    fn m5_pen_continuation_bytes_canonical() {
        let mut t = ModeTracker::new();
        assert_eq!(t.state().1.pen.continuation_bytes(), b"\x1b[0m".to_vec());

        t.feed(b"\x1b[1;31;104m");
        assert_eq!(
            t.state().1.pen.continuation_bytes(),
            b"\x1b[0;1;31;104m".to_vec(),
            "flags, then fg, then bg — bright bg re-emits 104 directly"
        );

        t.feed(b"\x1b[0;97m");
        assert_eq!(t.state().1.pen.continuation_bytes(), b"\x1b[0;97m".to_vec());
    }

    /// Extended decorations restore on partial snapshots while the existing
    /// expressibility axis still bars full eligibility.
    #[test]
    fn m5_pen_unsupported_param_degrades_but_does_not_panic() {
        let mut t = ModeTracker::new();
        t.feed(b"\x1b[31;9m");
        assert!(!t.state().1.attrs_expressible);
        assert_eq!(
            t.state().1.pen.fg,
            Some(PenColor::Palette(1)),
            "expressible part still tracked"
        );
    }
    #[test]
    fn extended_styles_restore_the_pen_at_every_stream_split() {
        for input in [
            "\x1b[1;2;3;4:3;58;2;4;42;102;5;7;8;9;53m",
            "\x1b[21;58:5:42m",
            "\x1b[4:5;58:2::1:2:3m",
            "\x1b[4:3;58;5;4m\x1b[24m",
            "\x1b[4:2;58;5;4m\x1b[59m",
            "\x1b[1;2;3;4:3;58;5;42;5;7;8;9;53m\x1b[22;23;24;25;27;28;29;55;59m",
            "\x1b[9;53m\x1b[0m",
            "\x1b[4:3;58;5;42;9;53m\x1b7\x1b[0m\x1b8",
            "\x1b[1:2;31:1m",
        ] {
            for split in 0..=input.len() {
                let mut tracker = ModeTracker::new();
                tracker.feed(&input.as_bytes()[..split]);
                tracker.feed(&input.as_bytes()[split..]);
                let mut source = vt100::Parser::new(2, 30, 0);
                source.process(input.as_bytes());
                let mut replay = vt100::Parser::new(2, 30, 0);
                replay.process(&tracker.state().1.pen.continuation_bytes());
                assert_eq!(
                    replay.screen().attributes_formatted(),
                    source.screen().attributes_formatted(),
                    "input={input:?} split={split}"
                );
            }
        }
    }

    #[test]
    fn extended_color_components_are_not_sgr_commands() {
        for level in [0, 1, 2, 4, 7, 31, 42, 49, 102, 255] {
            let mut t = ModeTracker::new();
            t.feed(format!("\x1b[1;38;2;{level};{level};{level}m").as_bytes());
            let pen = t.state().1.pen;
            assert_eq!(
                pen.fg,
                Some(PenColor::Rgb(level as u8, level as u8, level as u8))
            );
            assert_eq!(pen.bg, None, "RGB components must not set a background");
            assert!(pen.bold, "RGB zero components must not reset bold");
            assert!(!pen.dim && !pen.italic && !pen.underline && !pen.reverse);
            assert!(
                !t.state().1.attrs_expressible,
                "full eligibility remains conservative"
            );
        }
    }

    #[test]
    fn extended_colors_restore_the_actual_pen_after_snapshot() {
        for input in [
            b"\x1b[38;2;42;42;42m".as_slice(),
            b"\x1b[38;2;102;102;102m",
            b"\x1b[1;48;2;0;42;102;38;5;42m",
            b"\x1b[48;5;42;38;2;87;105;247m",
            b"\x1b[38;5;42;49m",
        ] {
            for split in 0..=input.len() {
                let mut t = ModeTracker::new();
                t.feed(&input[..split]);
                t.feed(&input[split..]);
                let mut source = vt100::Parser::new(2, 30, 0);
                source.process(input);
                let mut replay = vt100::Parser::new(2, 30, 0);
                replay.process(&t.state().1.pen.continuation_bytes());
                // Scrolling clears under the restored pen before the TUI
                // writes its default-colored text. The untouched blank cells
                // must keep the source background, never a color operand.
                let redraw = b"\x1b[2J\x1b[H\x1b[0m  - first\r\n  - second";
                source.process(redraw);
                replay.process(redraw);
                for row in 0..2 {
                    for col in 0..30 {
                        assert_eq!(
                            replay.screen().cell(row, col).unwrap().bgcolor(),
                            source.screen().cell(row, col).unwrap().bgcolor(),
                            "input={input:?} split={split} row={row} col={col}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn color_groups_consume_operands_and_allow_following_attributes() {
        for (input, fg) in [
            ("38;2;42;42;42", PenColor::Rgb(42, 42, 42)),
            ("38:2::42:42:42", PenColor::Rgb(42, 42, 42)),
            ("38;2::42:42:42", PenColor::Rgb(42, 42, 42)),
            ("38:5:42", PenColor::Indexed(42)),
            ("38;5;42", PenColor::Indexed(42)),
            ("38;2;42", PenColor::Rgb(42, 0, 0)),
        ] {
            let mut t = ModeTracker::new();
            t.feed(format!("\x1b[{input}m\x1b[1;31m").as_bytes());
            assert!(t.state().1.pen.bold);
            assert_eq!(t.state().1.pen.fg, Some(PenColor::Palette(1)));
            let mut t = ModeTracker::new();
            t.feed(format!("\x1b[{input}m").as_bytes());
            assert_eq!(t.state().1.pen.fg, Some(fg));
            assert_eq!(t.state().1.pen.bg, None);
        }
        let mut t = ModeTracker::new();
        t.feed(b"\x1b[58;2;42;42;42;1;31m");
        assert_eq!(t.state().1.pen.bg, None);
        assert_eq!(t.state().1.pen.fg, Some(PenColor::Palette(1)));
        assert!(t.state().1.pen.bold && !t.state().1.pen.dim);
        t.feed(b"\x1b[38:2::42:42:42;0m");
        assert_eq!(
            t.state().1.pen,
            PenState::default(),
            "reset after colon color executes"
        );
    }
}
