//! Native clipboard mechanisms for omta — image read (omtn-linux) and text
//! write (omtn-mac). Policy — when to read, upload, inject, or show copy
//! feedback — stays in omta. The shell asks for permission before reading
//! image bytes from the Linux system clipboard.
//!
//! `clipboard_write_text` exists because WKWebView (macOS) does not
//! reliably settle `navigator.clipboard.writeText` promises: they can hang
//! forever, which silently strands the terminal selection-copy menu (no
//! "copied"/"copy failed" feedback). omta's shell bridge invokes this
//! command FIRST on desktop shells; older omtn builds without it reject the
//! unknown command immediately and omta keeps its web-only path there —
//! no OMTN_CONTRACT gate needed (same reasoning as `open_external_url`).
//!
//! The page's paste report limits requests to the paste flow. Only the
//! native confirmation authorizes a read, once for each request.

use serde::Serialize;
#[cfg(target_os = "linux")]
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// An image read from the system clipboard: raw bytes plus mime type,
/// base64-encoded for the JSON IPC boundary.
#[derive(Serialize)]
pub struct ClipboardImage {
    pub mime: String,
    pub data_base64: String,
}

/// How long one PAGE-REPORTED paste registration stays consumable. The
/// deadline is checked when the read command ARRIVES (before any clipboard
/// access) — the read itself is not bounded by this window, so a slow read
/// cannot "fall through" it. The length trades off how long a head start a
/// compromised page buys itself with one report against how quickly a
/// stale registration dies — an owner decision; do not tune silently.
pub const PASTE_ARM_WINDOW_MS: u64 = 10_000;

/// Refusal of a `clipboard_read_image` call whose window has no live
/// keystroke registration to spend (none registered, a different window,
/// an expired one, a replayed one, or one revoked by destroy/navigation).
/// The wording is page-facing and deliberately generic: the native side
/// cannot tell a real keystroke from a page's own report.
pub const CLIPBOARD_READ_REFUSED: &str = "clipboard_read_image: paste gesture required";

/// One paste authorization: the label of the window whose page REPORTED a
/// Ctrl/Cmd+V, and the monotonic deadline that report buys.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PasteAuthorization {
    window: String,
    deadline: Instant,
}

/// The native paste gate (issue #16 W5-11, r2 rework). The FIRST revision
/// handed a 256-bit ticket into the page's JS world — through the script
/// source, `webview.eval` top-ups, a rotation timer, and a re-issue after a
/// failed check — so anything running in a webview (including the remote
/// OAuth window, which shares nothing else with the terminal) could touch a
/// still-valid read credential, and the check and the consume were two
/// separate steps with the read in between.
///
/// This revision keeps NO secret in any page. The injected script only
/// REPORTS a trusted Ctrl/Cmd+V ([`clipboard_note_paste_key`], no payload);
/// the gate records ONE authorization slot — window label + monotonic
/// deadline — and [`clipboard_read_image`] verifies caller == authorized
/// window and takes the authorization away in a single locked step BEFORE
/// the clipboard is touched. Refusals, read errors, `Ok(None)` and a second
/// concurrent call all find nothing left to use, and no response ever
/// carries anything a later call could redeem.
///
/// The report is scheduling input. Linux asks the user in a native dialog
/// and discards outstanding requests when the caller's document changes.
#[derive(Debug)]
pub struct ClipboardReadGate {
    authorization: Mutex<Option<PasteAuthorization>>,
    #[cfg(target_os = "linux")]
    active_read: Mutex<Option<(String, Arc<AtomicBool>)>>,
}

impl Default for ClipboardReadGate {
    fn default() -> Self {
        Self::new()
    }
}

impl ClipboardReadGate {
    pub fn new() -> Self {
        Self {
            authorization: Mutex::new(None),
            #[cfg(target_os = "linux")]
            active_read: Mutex::new(None),
        }
    }

    /// Record `window_label`'s report of a paste keystroke. Only the shell
    /// (the command, after its own window-label check) calls this. The
    /// native side does NOT observe the key itself — see the module's
    /// trust-boundary note.
    fn note_paste_key_within(&self, window_label: &str, window: Duration) {
        let authorization = PasteAuthorization {
            window: window_label.to_string(),
            deadline: Instant::now() + window,
        };
        *self
            .authorization
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(authorization);
    }

    /// Record a keystroke for the production arm window.
    pub fn note_paste_key(&self, window_label: &str) {
        self.note_paste_key_within(window_label, Duration::from_millis(PASTE_ARM_WINDOW_MS));
    }

    /// Drop an UNCONSUMED authorization that belongs to `window_label` —
    /// called when that window is destroyed or navigates/reloads (r3,
    /// review omtn-p3d): the slot only knows the LABEL, and a label is
    /// reusable by the next window or the next document, so a stale
    /// authorization must not survive either. An authorization of a
    /// DIFFERENT window is left alone.
    pub fn revoke_window_authorization(&self, window_label: &str) {
        #[cfg(target_os = "linux")]
        let active_read = self
            .active_read
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let mut slot = self
            .authorization
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if slot.as_ref().is_some_and(|a| a.window == window_label) {
            *slot = None;
        }
        #[cfg(target_os = "linux")]
        if let Some((_, revoked)) = active_read.as_ref().filter(|(label, _)| label == window_label) {
            revoked.store(true, Ordering::Release);
        }
    }

    /// The one judge: `window_label` must be the window whose page reported
    /// the keystroke, the deadline must not have passed — and the
    /// authorization is CONSUMED here, before any clipboard access. Whatever
    /// the caller does afterwards (read error, empty clipboard, another
    /// call), nothing is left to reuse. A caller from a DIFFERENT window is
    /// refused without spending the authorization: it cannot use it either
    /// way, and burning it would only let that caller spoil the pasting
    /// window's read.
    pub fn consume_authorized(&self, window_label: &str) -> Result<(), String> {
        let mut slot = self
            .authorization
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let usable = matches!(
            slot.as_ref(),
            Some(authorization)
                if authorization.window == window_label
                    && Instant::now() < authorization.deadline
        );
        if usable {
            *slot = None;
            return Ok(());
        }
        // Housekeeping: an expired slot has no value for anyone — drop it.
        if slot.as_ref().is_some_and(|a| Instant::now() >= a.deadline) {
            *slot = None;
        }
        Err(CLIPBOARD_READ_REFUSED.to_string())
    }

    #[cfg(target_os = "linux")]
    fn begin_read(&self, window_label: &str) -> Result<ClipboardRead<'_>, String> {
        let mut active = self
            .active_read
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        self.consume_authorized(window_label)?;
        if active.is_some() {
            return Err("clipboard image confirmation already in progress".to_string());
        }
        let revoked = Arc::new(AtomicBool::new(false));
        *active = Some((window_label.to_owned(), revoked.clone()));
        Ok(ClipboardRead { gate: self, revoked })
    }
}

#[cfg(target_os = "linux")]
struct ClipboardRead<'a> {
    gate: &'a ClipboardReadGate,
    revoked: Arc<AtomicBool>,
}

#[cfg(target_os = "linux")]
impl Drop for ClipboardRead<'_> {
    fn drop(&mut self) {
        *self
            .gate
            .active_read
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = None;
    }
}

/// The process-wide gate behind the two commands and the injected script.
pub(crate) fn paste_gate() -> &'static ClipboardReadGate {
    static GATE: OnceLock<ClipboardReadGate> = OnceLock::new();
    GATE.get_or_init(ClipboardReadGate::new)
}

/// issue #16 W5-11 (r3-f, review omtn-p3d-r3 清单 1): the DESTROY wiring.
/// `main`'s `on_window_event` closure calls this for every window event;
/// only `Destroyed` revokes the window's unconsumed paste registration.
/// Extracted from the closure so a test can drive the exact function
/// production calls (with a local gate) instead of manually invoking
/// `revoke_window_authorization` and calling that "wiring".
pub fn revoke_paste_authorization_on_window_event(
    gate: &ClipboardReadGate,
    window_label: &str,
    event: &tauri::WindowEvent,
) {
    if let tauri::WindowEvent::Destroyed = event {
        gate.revoke_window_authorization(window_label);
    }
}

/// issue #16 W5-11 (r3-f, review omtn-p3d-r3 清单 1): the NAVIGATION
/// wiring. `main`'s `on_page_load` closure calls this for every page-load
/// event; the revocation fires at `Started` (the old document is being
/// left), never at `Finished`. Same testability rationale as
/// [`revoke_paste_authorization_on_window_event`].
pub fn revoke_paste_authorization_on_page_load(
    gate: &ClipboardReadGate,
    webview_label: &str,
    event: tauri::webview::PageLoadEvent,
) {
    if matches!(event, tauri::webview::PageLoadEvent::Started) {
        gate.revoke_window_authorization(webview_label);
    }
}

/// The script `main.rs` appends to the desktop init script: reports trusted
/// paste keystrokes to the shell and exposes `window.__omtReadClipboardImage`
/// to the page. It carries NO secret — no ticket, no token, nothing a
/// compromised page or a hooked IPC transport could redeem later.
///
/// The omta loader (`crates/omtn-loader.html`) rewrites the document with
/// `document.open(); document.write(); document.close();`. WebKitGTK 4.1
/// keeps the `window` object (globals, this script's read-only reader) but
/// clears EVERY listener on `window` and `document`, and re-runs
/// initialization scripts for the rewritten document — WITHOUT a second
/// native load event (measured: WebKitGTK emits `[started, committed,
/// finished]` once for the whole load, though the scripts ran twice). The
/// destroy/navigation hooks therefore never fire for a swap, so the swap
/// needs its own invalidation point: the FIRST thing this script does on
/// every document start is revoke the window's still-unconsumed paste
/// registration ([`clipboard_document_start`], payload-free). r3-g: if the
/// bridge is not installed yet at that moment, the revocation is deferred
/// and completed before the document registers a key or reads the
/// clipboard; the bridge itself is resolved at use time, never captured at
/// injection. The second
/// pass must then RE-REGISTER the keydown listener (r2's early return kept
/// the reader but stranded the listener: the second Ctrl+V reported nothing
/// and its read failed with "empty gate"; measured in the review's xvfb rig
/// with real trusted keys). The reader stays define-once: it is
/// non-writable and non-configurable, so a second `defineProperty` would
/// throw. Registration is once-per-document by construction (initialization
/// scripts run once per document start); the per-EVENT marker keeps even a
/// hypothetical double registration from double-reporting one keystroke.
pub fn paste_gate_init_script() -> &'static str {
    r#"
;(function() {
    // r3-g (review omtn-p3d-r4 [P2]): look the bridge up WHEN IT IS USED,
    // never once at injection. Initialization scripts can run before the
    // shell installs `window.__TAURI__` (measured: the `late-bridge` rig —
    // the old script captured null and every later Ctrl+V in that document
    // reported NOTHING while the reader still worked).
    function bridgeInvoke() {
        var tauri = window.__TAURI__;
        return (tauri && tauri.core && typeof tauri.core.invoke === 'function')
            ? tauri.core.invoke : null;
    }
    // r3-f: document start = invalidation point — every injected document
    // revokes THIS window's unconsumed paste registration (payload-free; a
    // forged call only invalidates the forger's own window). This is what
    // retires the previous document's registration across the loader's
    // listener-clearing rewrite, which fires no native load event.
    // r3-g: if the bridge is not ready yet, the invalidation is DEFERRED,
    // and both the key report and the reader complete it first — a new
    // document must not register or read before the old registration is
    // known to be gone. One shared promise keeps the order stable when a
    // key and a read arrive back to back.
    // r3-h (review omtn-p3d-r5 [P1]): the reader is defined ONCE and
    // survives the rewrite, but the invalidation state belongs to the
    // CURRENT document. A per-injection closure captured by the first
    // definition meant the reader consulted the first document's promise:
    // after a normal paste in the new document, the reader still had no
    // resolved invalidation there (a late bridge left it null), sent the
    // OLD document's document-start, and revoked the registration it was
    // about to consume — the read was refused. `window` is the only object
    // that survives the rewrite, so every document publishes its own
    // ensure function into a shared cell and the reader, the listener and
    // the injection itself resolve it AT USE TIME. The cell carries no
    // secret (the native gate is authoritative) and tampering can only
    // affect the page's own window.
    var state = window.__omtPasteGateState;
    if (!state) {
        state = { ensure: null, report: null };
        Object.defineProperty(window, '__omtPasteGateState', {
            value: state, writable: false, configurable: false
        });
    }
    function currentEnsure() {
        return (typeof state.ensure === 'function')
            ? state.ensure()
            : Promise.reject(new Error('paste gate not initialized'));
    }
    var documentStart = null;
    function ensureDocumentStart() {
        if (documentStart) return documentStart;
        var invoke = bridgeInvoke();
        if (!invoke) return Promise.reject(new Error('native bridge unavailable'));
        var pending = invoke('clipboard_document_start');
        documentStart = pending;
        // Clear only THIS document's promise; a later document may already
        // have published its own state by the time an old one rejects.
        pending.catch(function() { if (documentStart === pending) documentStart = null; });
        return pending;
    }
    state.ensure = ensureDocumentStart;
    state.report = null;
    ensureDocumentStart().catch(function() {});
    // Report the paste attempt. The native dialog authorizes the image read.
    if (!('__omtReadClipboardImage' in window)) {
        // Fixed once and non-writable, so page JS cannot put its own
        // function in this place. It carries no secret: a call without a
        // live keystroke registration is refused by the shell (paste
        // gesture required).
        Object.defineProperty(window, '__omtReadClipboardImage', {
            value: function() {
                var invoke = bridgeInvoke();
                if (!invoke) return Promise.reject(new Error('native bridge unavailable'));
                // r3-h: the CURRENT document's registration must be known
                // dead before this reader touches the clipboard — resolve
                // the shared cell here, not the first document's closure.
                var ensure = state.ensure;
                var report = state.report;
                return currentEnsure().then(function() { return report; }).then(function() {
                    if (state.ensure !== ensure) throw new Error('clipboard document changed');
                    return invoke('clipboard_read_image');
                });
            },
            writable: false,
            configurable: false
        });
    }
    // The loader's document rewrite clears every listener on window and
    // document while this window object survives — the registration below
    // is deliberate on EVERY injection (initialization scripts run once per
    // document; the per-event marker keeps one keystroke = one report even
    // if a future shell ever injects twice on the same document).
    function notePaste(event) {
        if (event.__omtPasteKeyReported) return;
        try { Object.defineProperty(event, '__omtPasteKeyReported', { value: true }); } catch (_) {}
        var invoke = bridgeInvoke();
        if (!invoke) return;
        // Deferred invalidation first (a late bridge), then the report. No
        // payload: the shell derives the calling window itself. r3-h: the
        // CURRENT document's invalidation (shared cell), same as the reader.
        var ensure = state.ensure;
        var report = currentEnsure().then(function() {
            if (state.ensure === ensure) return invoke('clipboard_note_paste_key');
        });
        state.report = report;
        report.catch(function() {});
    }
    window.addEventListener('keydown', function(event) {
        if (!event.isTrusted) return;
        if (!(event.ctrlKey || event.metaKey) || event.altKey) return;
        if (String(event.key || '').toLowerCase() !== 'v') return;
        notePaste(event);
    }, true);
    window.addEventListener('paste', function(event) {
        if (!event.isTrusted) return;
        notePaste(event);
    }, true);
})();
"#
}

/// #[tauri::command] — the INTENDED path is the injected listener reporting
/// one trusted paste keystroke, but the command itself cannot verify that
/// any keystroke happened: page JS can invoke it directly (no payload to
/// forge), and an approved local terminal page may register repeatedly —
/// each registration buys one read within its own window. No secret moves
/// in either direction. The calling window comes from the Tauri-injected
/// parameter — never from anything the page says — and only local terminal
/// windows may arm the gate: the remote OAuth popup has no clipboard-read
/// business and no command permission at all; the admin window shares the
/// init script but its reports are refused here (r3-f wording fix: the
/// script IS installed on admin too — the refusal, not the injection, is
/// what keeps it out).
#[tauri::command]
pub fn clipboard_note_paste_key(webview: tauri::Webview) -> Result<(), String> {
    let label = webview.label();
    if !crate::is_terminal_window(label) {
        // Refuse WITHOUT registering anything.
        return Err(CLIPBOARD_READ_REFUSED.to_string());
    }
    paste_gate().note_paste_key(label);
    Ok(())
}

/// #[tauri::command] — the FIRST thing every injected document does (r3-f,
/// review omtn-p3d-r3 [P2]): revoke THIS window's still-unconsumed paste
/// registration. The loader swaps documents with `document.open/write/
/// close`, which re-runs the initialization scripts but fires NO second
/// native load event — so the destroy/navigation hooks never run for a
/// swap, and a same-label registration from the previous document would
/// stay consumable in the new one until its deadline. Each document start
/// is its own invalidation point: the command carries no payload and
/// revokes only the CALLER's window, so a forged call can only invalidate
/// the forger's own authorization — the safe direction.
#[tauri::command]
pub fn clipboard_document_start(webview: tauri::Webview) -> Result<(), String> {
    let label = webview.label();
    paste_gate().revoke_window_authorization(label);
    Ok(())
}

/// Read text for the keyboard's clipboard panel after native consent.
#[tauri::command]
pub async fn clipboard_read_text(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
) -> Result<Option<String>, String> {
    let can_read = |window: &tauri::WebviewWindow| {
        crate::is_terminal_window(window.label())
            && window.is_focused().unwrap_or(false)
            && window
                .url()
                .is_ok_and(|url| crate::clipboard_access::local_terminal_entry(&url))
    };
    if !can_read(&window) {
        return Ok(None);
    }
    let consent = crate::clipboard_access::allow_clipboard_history(&app).await?;
    if !consent.allowed {
        return Ok(None);
    }
    if consent.just_prompted {
        let _ = window.set_focus();
        for _ in 0..20 {
            if window.is_focused().unwrap_or(false) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(40)).await;
        }
    }
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.run_on_main_thread(move || {
        let allowed_now = crate::is_terminal_window(window.label())
            && window
                .url()
                .is_ok_and(|url| crate::clipboard_access::local_terminal_entry(&url))
            && window.is_focused().unwrap_or(false);
        let text = allowed_now.then(read_clipboard_text).flatten();
        let _ = tx.send(text.filter(|value| value.len() <= MAX_CLIPBOARD_TEXT_BYTES));
    })
    .map_err(|e| e.to_string())?;
    rx.await.map_err(|e| e.to_string())
}

#[cfg(target_os = "linux")]
fn read_clipboard_text() -> Option<String> {
    gtk::Clipboard::get(&gtk::gdk::SELECTION_CLIPBOARD)
        .wait_for_text()
        .map(|text| text.to_string())
}

#[cfg(target_os = "macos")]
fn read_clipboard_text() -> Option<String> {
    use objc2_app_kit::NSPasteboard;
    use objc2_foundation::NSString;
    NSPasteboard::generalPasteboard()
        .stringForType(&NSString::from_str("public.utf8-plain-text"))
        .map(|text| text.to_string())
}

#[cfg(windows)]
fn read_clipboard_text() -> Option<String> {
    use windows_sys::Win32::System::{
        DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard},
        Memory::{GlobalLock, GlobalSize, GlobalUnlock},
    };
    // Win32's CF_UNICODETEXT format is a NUL-terminated UTF-16 string.
    const CF_UNICODETEXT: u32 = 13;
    struct OpenedClipboard;
    impl Drop for OpenedClipboard {
        fn drop(&mut self) {
            unsafe { CloseClipboard() };
        }
    }
    unsafe {
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return None;
        }
        let _clipboard = OpenedClipboard;
        let handle = GetClipboardData(CF_UNICODETEXT);
        if handle.is_null() {
            return None;
        }
        let capacity = GlobalSize(handle) / size_of::<u16>();
        if capacity == 0 || capacity > MAX_CLIPBOARD_TEXT_BYTES + 1 {
            return None;
        }
        let data = GlobalLock(handle);
        if data.is_null() {
            return None;
        }
        // Clipboard memory stays locked until all UTF-16 units have been copied.
        let units = std::slice::from_raw_parts(data.cast::<u16>(), capacity);
        let text = units
            .iter()
            .position(|&unit| unit == 0)
            .and_then(|len| String::from_utf16(&units[..len]).ok());
        GlobalUnlock(handle);
        text
    }
}

/// Reads one clipboard image after the user approves the request.
#[tauri::command]
pub async fn clipboard_read_image(
    app: tauri::AppHandle,
    webview: tauri::Webview,
) -> Result<Option<ClipboardImage>, String> {
    #[cfg(not(target_os = "linux"))]
    {
        let _ = app;
        paste_gate().consume_authorized(webview.label())?;
        Ok(None)
    }
    #[cfg(target_os = "linux")]
    {
        use crate::confirm_dialog::{DialogConfirm, confirm, system_prefers_chinese};
        if !crate::is_terminal_window(webview.label())
            || !webview.window().is_focused().unwrap_or(false)
        {
            return Err(CLIPBOARD_READ_REFUSED.to_string());
        }
        let request = paste_gate().begin_read(webview.label())?;
        if !with_system_clipboard(&app, |clipboard| clipboard.wait_is_image_available()).await?
            || request.revoked.load(Ordering::Acquire)
        {
            return Ok(None);
        }
        let dialog = if system_prefers_chinese() {
            DialogConfirm::zh("读取剪贴板图片", "允许当前终端读取剪贴板中的图片？".to_string())
        } else {
            DialogConfirm::en(
                "Read clipboard image",
                "Allow the terminal to read the image on the clipboard?".to_string(),
            )
        };
        if !confirm(&app, dialog).await? || request.revoked.load(Ordering::Acquire) {
            return Ok(None);
        }
        let revoked = request.revoked.clone();
        let image = with_system_clipboard(&app, move |clipboard| {
            if revoked.load(Ordering::Acquire) {
                return None;
            }
            read_image(clipboard)
        })
        .await?;
        Ok(image.filter(|_| !request.revoked.load(Ordering::Acquire)))
    }
}

#[cfg(target_os = "linux")]
async fn with_system_clipboard<T: Send + 'static>(
    app: &tauri::AppHandle,
    read: impl FnOnce(gtk::Clipboard) -> T + Send + 'static,
) -> Result<T, String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.run_on_main_thread(move || {
        let clipboard = gtk::Clipboard::get(&gtk::gdk::SELECTION_CLIPBOARD);
        let _ = tx.send(read(clipboard));
    })
    .map_err(|e| format!("main thread unavailable: {e}"))?;
    rx.await.map_err(|e| format!("clipboard read failed: {e}"))
}

#[cfg(target_os = "linux")]
fn read_image(clipboard: gtk::Clipboard) -> Option<ClipboardImage> {
    use base64::Engine as _;
    let pixbuf = clipboard.wait_for_image()?;
    let png = pixbuf.save_to_bufferv("png", &[]).ok()?;
    Some(ClipboardImage {
        mime: "image/png".to_string(),
        data_base64: base64::engine::general_purpose::STANDARD.encode(png),
    })
}

/// Upper bound mirroring the omtn-android command: selections are bounded by
/// the visible terminal buffer; 1 MiB is far beyond any sane copy.
pub const MAX_CLIPBOARD_TEXT_BYTES: usize = 1 << 20;

/// Validate the text before it reaches the platform pasteboard, mirroring
/// the `validate_clipboard_text` pattern in omtn-android so the bound stays
/// pinned by unit tests.
pub fn validate_clipboard_text(text: &str) -> Result<(), String> {
    if text.len() > MAX_CLIPBOARD_TEXT_BYTES {
        return Err(format!(
            "clipboard text exceeds {MAX_CLIPBOARD_TEXT_BYTES} bytes"
        ));
    }
    Ok(())
}

/// Places `text` on the system clipboard. `Ok(true)` — written natively;
/// `Ok(false)` — this platform has no native writer, omta keeps its web
/// Clipboard path there. Never reads or stores the payload.
#[tauri::command]
pub fn clipboard_write_text(app: tauri::AppHandle, text: String) -> Result<bool, String> {
    validate_clipboard_text(&text)?;
    clipboard_write_text_impl(app, &text)
}

#[cfg(target_os = "macos")]
fn clipboard_write_text_impl(app: tauri::AppHandle, text: &str) -> Result<bool, String> {
    // Sync tauri commands already run on the main thread, in which case
    // run_on_main_thread executes the closure inline (tauri-runtime-wry
    // handles Task messages on the current thread) and rx.recv() completes
    // immediately — no self-deadlock. The dispatch keeps this correct if the
    // command is ever registered async (workers must not touch NSPasteboard).
    let text = text.to_string();
    let (tx, rx) = std::sync::mpsc::channel();
    app.run_on_main_thread(move || {
        let _ = tx.send(set_via_pasteboard(&text));
    })
    .map_err(|e| format!("main thread unavailable: {e}"))?;
    rx.recv()
        .map_err(|e| format!("clipboard write failed: {e}"))??;
    Ok(true)
}

#[cfg(target_os = "macos")]
fn set_via_pasteboard(text: &str) -> Result<(), String> {
    use objc2_app_kit::NSPasteboard;
    use objc2_foundation::NSString;
    let pb = NSPasteboard::generalPasteboard();
    pb.clearContents();
    let s = NSString::from_str(text);
    // NSPasteboardType is a plain NSString alias — plain UTF-8 text.
    let ty = NSString::from_str("public.utf8-plain-text");
    if !pb.setString_forType(&s, &ty) {
        return Err("pasteboard rejected the write".to_string());
    }
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn clipboard_write_text_impl(_app: tauri::AppHandle, _text: &str) -> Result<bool, String> {
    // WebView2 (Windows) and WebKitGTK (Linux) honor the web Clipboard API
    // today; omta keeps its web path there and its desktop native-first
    // probe treats Ok(false) exactly like "no native writer".
    Ok(false)
}

pub const MAX_CLIPBOARD_IMAGE_BYTES: usize = 20 << 20;
const PNG_MAGIC: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

pub fn validate_clipboard_png(png_b64: &str) -> Result<Vec<u8>, String> {
    use base64::Engine as _;
    let max_b64 = (MAX_CLIPBOARD_IMAGE_BYTES / 3 + 2) * 4;
    if png_b64.len() > max_b64 {
        return Err(format!(
            "clipboard image exceeds {MAX_CLIPBOARD_IMAGE_BYTES} bytes"
        ));
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(png_b64.trim().as_bytes())
        .map_err(|e| format!("invalid clipboard image base64: {e}"))?;
    if bytes.len() > MAX_CLIPBOARD_IMAGE_BYTES {
        return Err(format!(
            "clipboard image exceeds {MAX_CLIPBOARD_IMAGE_BYTES} bytes"
        ));
    }
    if bytes.len() < PNG_MAGIC.len() || &bytes[..8] != PNG_MAGIC {
        return Err("clipboard image must be PNG".to_string());
    }
    Ok(bytes)
}

/// Places a PNG image onto the system clipboard. `Ok(true)` means written
/// natively; `Ok(false)` lets omta use the Web Clipboard API.
#[tauri::command]
pub async fn clipboard_write_image(
    app: tauri::AppHandle,
    png_b64: String,
) -> Result<bool, String> {
    let bytes = validate_clipboard_png(&png_b64)?;
    clipboard_write_image_impl(app, bytes).await
}

#[cfg(target_os = "macos")]
async fn clipboard_write_image_impl(app: tauri::AppHandle, bytes: Vec<u8>) -> Result<bool, String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.run_on_main_thread(move || {
        let _ = tx.send(set_png_via_pasteboard(&bytes));
    })
    .map_err(|e| format!("main thread unavailable: {e}"))?;
    rx.await
        .map_err(|e| format!("clipboard image write failed: {e}"))??;
    Ok(true)
}

#[cfg(target_os = "macos")]
fn set_png_via_pasteboard(bytes: &[u8]) -> Result<(), String> {
    use objc2_app_kit::NSPasteboard;
    use objc2_foundation::{NSData, NSString};
    let pb = NSPasteboard::generalPasteboard();
    pb.clearContents();
    let data = NSData::with_bytes(bytes);
    let ty = NSString::from_str("public.png");
    if !pb.setData_forType(Some(&data), &ty) {
        return Err("pasteboard rejected the image write".to_string());
    }
    Ok(())
}

#[cfg(target_os = "linux")]
async fn clipboard_write_image_impl(app: tauri::AppHandle, bytes: Vec<u8>) -> Result<bool, String> {
    use gtk::gdk_pixbuf::prelude::PixbufLoaderExt as _;
    with_system_clipboard(&app, move |clipboard| -> Result<(), String> {
        let loader = gtk::gdk_pixbuf::PixbufLoader::with_type("png")
            .map_err(|e| format!("png loader unavailable: {e}"))?;
        loader
            .write(&bytes)
            .map_err(|e| format!("decode png failed: {e}"))?;
        loader
            .close()
            .map_err(|e| format!("finalize png failed: {e}"))?;
        let pixbuf = loader
            .pixbuf()
            .ok_or_else(|| "decoded png produced no image".to_string())?;
        clipboard.set_image(&pixbuf);
        clipboard.store();
        Ok(())
    })
    .await??;
    Ok(true)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
async fn clipboard_write_image_impl(
    _app: tauri::AppHandle,
    _bytes: Vec<u8>,
) -> Result<bool, String> {
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_text_within_the_bound() {
        assert!(validate_clipboard_text("hello").is_ok());
    }

    #[test]
    fn validates_png_clipboard_payloads() {
        use base64::Engine as _;
        let png = [PNG_MAGIC.as_slice(), &[0, 0, 0, 0]].concat();
        let b64 = base64::engine::general_purpose::STANDARD.encode(&png);
        assert_eq!(validate_clipboard_png(&b64).unwrap(), png);
        let bad = base64::engine::general_purpose::STANDARD.encode(b"not-a-png-file");
        assert!(validate_clipboard_png(&bad).is_err());
    }

    #[test]
    fn rejects_text_beyond_the_bound() {
        let big = "x".repeat(MAX_CLIPBOARD_TEXT_BYTES + 1);
        assert!(validate_clipboard_text(&big).is_err());
    }

    #[test]
    fn accepts_exactly_the_bound() {
        let exact = "x".repeat(MAX_CLIPBOARD_TEXT_BYTES);
        assert!(validate_clipboard_text(&exact).is_ok());
    }

    #[test]
    fn counts_bytes_not_chars() {
        // 2 bytes per char: 16 chars = 32 bytes, over a 31-byte bound probe.
        let multibyte = "é".repeat((MAX_CLIPBOARD_TEXT_BYTES / 2) + 1);
        assert!(validate_clipboard_text(&multibyte).is_err());
        let fitting = "é".repeat(MAX_CLIPBOARD_TEXT_BYTES / 2);
        assert!(validate_clipboard_text(&fitting).is_ok());
    }

    // ─── paste-gesture gate (issue #16 W5-11, r2: native, no secret) ──────

    /// One authorization, one read: the first consume wins, and every later
    /// one — a replay, a second concurrent call, a read that failed or came
    /// back empty — is refused with nothing left to use.
    #[test]
    fn one_authorization_is_consumed_by_one_read() {
        let gate = ClipboardReadGate::new();
        assert_eq!(
            gate.consume_authorized("main"),
            Err(CLIPBOARD_READ_REFUSED.to_string()),
            "nothing is usable before a real keystroke is registered"
        );
        gate.note_paste_key("main");
        assert_eq!(gate.consume_authorized("main"), Ok(()));
        assert_eq!(
            gate.consume_authorized("main"),
            Err(CLIPBOARD_READ_REFUSED.to_string()),
            "a second read on the SAME authorization must be refused"
        );
        // Registering again is the only way back — and it buys exactly one.
        gate.note_paste_key("main");
        assert_eq!(gate.consume_authorized("main"), Ok(()));
        assert!(gate.consume_authorized("main").is_err());
    }

    /// The authorization is bound to the window that saw the keystroke: a
    /// different window label cannot read with someone else's paste.
    #[test]
    fn another_window_cannot_consume_someone_elses_authorization() {
        let gate = ClipboardReadGate::new();
        gate.note_paste_key("main");
        assert_eq!(
            gate.consume_authorized("terminal-2"),
            Err(CLIPBOARD_READ_REFUSED.to_string()),
            "another window label must be refused"
        );
        // …and the attempt must NOT have spent it: the authorized window
        // still gets its one read.
        assert_eq!(gate.consume_authorized("main"), Ok(()));
    }

    /// The deadline is real: an expired authorization is refused even for
    /// the right window.
    #[test]
    fn an_expired_authorization_is_refused() {
        let gate = ClipboardReadGate::new();
        gate.note_paste_key_within("main", Duration::from_millis(0));
        std::thread::sleep(Duration::from_millis(5));
        assert_eq!(
            gate.consume_authorized("main"),
            Err(CLIPBOARD_READ_REFUSED.to_string()),
            "the authorization must expire"
        );
        // And the expired slot is gone, not re-armed by the refusal.
        assert!(gate.consume_authorized("main").is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_outstanding_clipboard_confirmation_belongs_to_one_document() {
        let gate = ClipboardReadGate::new();
        gate.note_paste_key("main");
        let first = gate.begin_read("main").unwrap();
        gate.note_paste_key("terminal-2");
        assert!(gate.begin_read("terminal-2").is_err());
        gate.revoke_window_authorization("terminal-2");
        assert!(!first.revoked.load(Ordering::Acquire));
        gate.revoke_window_authorization("main");
        assert!(first.revoked.load(Ordering::Acquire));
        drop(first);
        assert!(gate.begin_read("main").is_err());
        gate.note_paste_key("main");
        assert!(!gate.begin_read("main").unwrap().revoked.load(Ordering::Acquire));
    }

    /// r3 (review omtn-p3d): a navigation/reload or a window destroy
    /// revokes the unconsumed registration of THAT window — the slot only
    /// knows the label, the label is reusable by the next window or the
    /// next document, and a stale authorization must not carry over.
    #[test]
    fn navigation_or_destroy_revokes_the_unconsumed_registration() {
        let gate = ClipboardReadGate::new();
        gate.note_paste_key("main");
        gate.revoke_window_authorization("main");
        assert_eq!(
            gate.consume_authorized("main"),
            Err(CLIPBOARD_READ_REFUSED.to_string()),
            "a revoked registration must not be consumable (reload / destroy / label reuse)"
        );
        // And it stays revoked: nothing was resurrected by the refusal.
        assert!(gate.consume_authorized("main").is_err());
    }

    /// r3-f (review omtn-p3d-r3 清单 1): the DESTROY and NAVIGATION
    /// revocation driven through the PRODUCTION wiring helpers — the same
    /// functions `main`'s `on_window_event` / `on_page_load` closures call
    /// — not by invoking `revoke_window_authorization` directly. Proves
    /// the event discrimination too: `Focused` and `Finished` must NOT
    /// burn a live registration; `Destroyed` and `Started` must.
    #[test]
    fn production_wiring_revokes_the_authorization_on_destroy_and_navigation_start() {
        let gate = ClipboardReadGate::new();

        // Window destroy: Destroyed revokes …
        gate.note_paste_key("terminal-1");
        revoke_paste_authorization_on_window_event(
            &gate,
            "terminal-1",
            &tauri::WindowEvent::Destroyed,
        );
        assert!(
            gate.consume_authorized("terminal-1").is_err(),
            "the destroy wiring must revoke the window's unconsumed registration"
        );
        // … but an unrelated window event (focus loss) must not.
        gate.note_paste_key("terminal-1");
        revoke_paste_authorization_on_window_event(
            &gate,
            "terminal-1",
            &tauri::WindowEvent::Focused(false),
        );
        assert!(
            gate.consume_authorized("terminal-1").is_ok(),
            "losing focus is not destroy: the reported paste must still work"
        );

        // Navigation: Started revokes (the old document is being left) …
        gate.note_paste_key("terminal-1");
        revoke_paste_authorization_on_page_load(
            &gate,
            "terminal-1",
            tauri::webview::PageLoadEvent::Started,
        );
        assert!(
            gate.consume_authorized("terminal-1").is_err(),
            "the navigation-start wiring must revoke the old document's registration"
        );
        // … while Finished must not (the new document's gesture is still live).
        gate.note_paste_key("terminal-1");
        revoke_paste_authorization_on_page_load(
            &gate,
            "terminal-1",
            tauri::webview::PageLoadEvent::Finished,
        );
        assert!(
            gate.consume_authorized("terminal-1").is_ok(),
            "navigation FINISH must not revoke a registration made in the new document"
        );

        // Both helpers are label-scoped: another window's destroy/navigation
        // must leave this window's registration alone.
        gate.note_paste_key("terminal-1");
        revoke_paste_authorization_on_window_event(
            &gate,
            "terminal-2",
            &tauri::WindowEvent::Destroyed,
        );
        revoke_paste_authorization_on_page_load(
            &gate,
            "terminal-2",
            tauri::webview::PageLoadEvent::Started,
        );
        assert!(
            gate.consume_authorized("terminal-1").is_ok(),
            "another window's destroy/navigation must not burn this window's paste"
        );
    }

    /// Revoking one window's authorization leaves another window's alive —
    /// the destroy/navigation hook of a third window (or of the admin
    /// popup) must not burn the terminal's fresh paste.
    #[test]
    fn revoking_one_window_leaves_another_windows_authorization_alone() {
        let gate = ClipboardReadGate::new();
        gate.note_paste_key("main");
        gate.revoke_window_authorization("terminal-2");
        assert!(gate.consume_authorized("main").is_ok());
    }

    /// r3-e (review omtn-p3d 合并前清单 1): ONE registration consumed by
    /// TWO threads at the same instant yields EXACTLY ONE success — the
    /// consume is a single locked test-and-clear, so a race can double-
    /// neither: no double read, and no both-refused.
    #[test]
    fn one_registration_consumed_concurrently_is_spent_exactly_once() {
        for round in 0..30 {
            let gate = ClipboardReadGate::new();
            gate.note_paste_key("main");
            let successes = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
            std::thread::scope(|scope| {
                let mut handles = Vec::new();
                for _ in 0..2 {
                    let gate = &gate;
                    let successes = &successes;
                    handles.push(scope.spawn(move || {
                        if gate.consume_authorized("main").is_ok() {
                            successes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        }
                    }));
                }
                for handle in handles {
                    handle.join().unwrap();
                }
            });
            assert_eq!(
                successes.load(std::sync::atomic::Ordering::SeqCst),
                1,
                "round {round}: exactly one of the two racing consumers must win"
            );
            // And the slot is spent: a third consumer finds nothing.
            assert!(gate.consume_authorized("main").is_err());
        }
    }

    /// r3-e: label reuse across a destroy cycle. Window "main" registers,
    /// is destroyed (the shell revokes), a NEW window reuses the label and
    /// registers fresh: the new window can consume ONCE, and a further
    /// consume is refused — the reused label never inherits the old
    /// registration nor a free pass after its own single read.
    #[test]
    fn a_reused_label_needs_a_fresh_registration_and_reads_once() {
        let gate = ClipboardReadGate::new();
        // First window's registration.
        gate.note_paste_key("main");
        // …is destroyed: unconsumed registration revoked.
        gate.revoke_window_authorization("main");
        assert!(
            gate.consume_authorized("main").is_err(),
            "the destroyed window's registration must not survive"
        );
        // The label is reused by a NEW window, which registers its own
        // paste (an old registration would have satisfied this — the
        // revoke above must have been the thing that made it required).
        gate.note_paste_key("main");
        assert!(gate.consume_authorized("main").is_ok(), "the new window's fresh registration works");
        // One read per registration: nothing left for a second call.
        assert!(gate.consume_authorized("main").is_err());
    }

    /// r3-f (review omtn-p3d-r3 [P2]): an EMPTY read (Ok(None)) and a FAILED
    /// read both run AFTER the authorization was consumed, so neither can
    /// leave anything to retry — the next read needs a fresh registration.
    /// (The read outcome itself is platform code; what is pinned here is the
    /// gate state the command leaves behind in both cases.)
    #[test]
    fn an_empty_or_failed_read_leaves_nothing_to_retry() {
        let gate = ClipboardReadGate::new();
        // Empty clipboard: the consume succeeded, the read returned None.
        gate.note_paste_key("main");
        assert_eq!(gate.consume_authorized("main"), Ok(()));
        assert!(
            gate.consume_authorized("main").is_err(),
            "an empty read must not leave the authorization usable"
        );
        // Read failure: same gate state — nothing resurrected.
        gate.note_paste_key("main");
        assert_eq!(gate.consume_authorized("main"), Ok(()));
        assert!(gate.consume_authorized("main").is_err());
        // And a foreign window's refused attempt (an unauthorized origin
        // probing) neither spent nor armed anything.
        gate.note_paste_key("main");
        assert!(gate.consume_authorized("terminal-9").is_err());
        assert!(gate.consume_authorized("main").is_ok(), "the window's own read still works");
        assert!(gate.consume_authorized("main").is_err());
    }

    /// r3-f (review omtn-p3d-r3 [P2]): the loader's document.open/write/
    /// close swap re-runs the injection but fires NO second native load
    /// event, so the destroy/navigation hooks never run for a swap. The
    /// invalidation point is each document START: the production command
    /// (`clipboard_document_start`) revokes the CALLER's window only, so a
    /// forged call invalidates the forger's own window — the safe direction
    /// — and the previous document's registration never serves the next one.
    #[test]
    fn a_document_start_revokes_the_previous_documents_registration() {
        let gate = ClipboardReadGate::new();
        // Document 1: a paste is registered (trusted keystroke or a
        // compromised page's self-report — the gate cannot tell), left
        // UNCONSUMED.
        gate.note_paste_key("terminal-1");
        // The loader swaps the document; the injected second document runs
        // clipboard_document_start first — the same revoke the command body
        // performs for its caller's label.
        gate.revoke_window_authorization("terminal-1");
        assert!(
            gate.consume_authorized("terminal-1").is_err(),
            "the first document's unconsumed registration must be dead in the second document"
        );
        assert!(
            gate.consume_authorized("terminal-1").is_err(),
            "and it stays dead: the refusal must not resurrect it"
        );
        // The second document must see its own gesture: a fresh registration
        // (and ONLY that) works again.
        gate.note_paste_key("terminal-1");
        assert!(gate.consume_authorized("terminal-1").is_ok());
        // A document start of ANOTHER window (its own injection) must not
        // burn this window's fresh registration.
        gate.note_paste_key("terminal-2");
        gate.revoke_window_authorization("terminal-2");
        assert!(gate.consume_authorized("terminal-1").is_err(), "terminal-1's was spent above");
        gate.note_paste_key("terminal-1");
        gate.revoke_window_authorization("terminal-2");
        assert!(
            gate.consume_authorized("terminal-1").is_ok(),
            "another window's document start must leave this window alone"
        );
    }

    /// The production command body, by shape: it derives the window from the
    /// Tauri-injected parameter (never from anything the page says), revokes
    /// exactly that label, carries no payload, and is REGISTERED in the
    /// invoke handler. (The gate semantics are covered above; this pins the
    /// wiring.)
    #[test]
    fn clipboard_document_start_revokes_only_the_callers_window() {
        let source = include_str!("clipboard.rs");
        let body = source
            .split("pub fn clipboard_document_start(")
            .nth(1)
            // The function ends at the first column-0 brace; without this
            // cut the slice would run into this test's own source (whose
            // literals would then match themselves).
            .and_then(|tail| tail.split("\n}").next())
            .expect("clipboard_document_start should be defined");
        assert!(
            body.contains("let label = webview.label();"),
            "the window must come from the Tauri-injected parameter:\n{body}"
        );
        assert!(
            body.contains("revoke_window_authorization(label)"),
            "the command must revoke the caller's own window"
        );
        assert!(
            !body.contains("note_paste_key"),
            "a document start must never REGISTER anything"
        );
        let script = paste_gate_init_script();
        assert!(
            script.contains("invoke('clipboard_document_start')"),
            "every injected document must run the invalidation point:\n{script}"
        );
        assert!(
            !script.contains("clipboard_document_start', {"),
            "the invalidation call must stay payload-free"
        );
        // The invalidation must run BEFORE the report listener registers —
        // the first act of the document, not an afterthought.
        let start = script
            .find("invoke('clipboard_document_start')")
            .expect("document start call present");
        let listener = script
            .find("window.addEventListener('keydown'")
            .expect("report listener present");
        assert!(
            start < listener,
            "the document-start revocation must precede the listener registration"
        );
    }

    /// The injected script, by shape: it REPORTS a trusted Ctrl/Cmd+V to the
    /// native gate and exposes a fixed reader — and it carries NO secret of
    /// any kind, so nothing in the page's JS world is worth stealing.
    #[test]
    fn paste_gate_script_is_armed_by_a_real_paste_only() {
        let script = paste_gate_init_script();
        // Synthetic key events never reach the shell …
        assert!(
            script.contains("if (!event.isTrusted) return;"),
            "the report listener must ignore untrusted events"
        );
        // … and the keystroke must be the page's own paste combination.
        assert!(script.contains(
            "if (!(event.ctrlKey || event.metaKey) || event.altKey) return;"
        ));
        assert!(script.contains("if (String(event.key || '').toLowerCase() !== 'v') return;"));
        // The report carries no payload (the shell derives the window).
        assert!(script.contains("invoke('clipboard_note_paste_key')"));
        assert!(
            !script.contains("clipboard_note_paste_key', {"),
            "the report must not carry a payload"
        );
        // The reader is fixed once and non-writable, and invokes the bare
        // command — no ticket, no token, nothing to present.
        assert!(script.contains("Object.defineProperty(window, '__omtReadClipboardImage'"));
        assert!(script.contains("writable: false") && script.contains("configurable: false"));
        assert!(script.contains("invoke('clipboard_read_image')"));
        // One keystroke = one report, even if the listener is ever
        // registered twice on one document (the per-event marker).
        assert!(script.contains("__omtPasteKeyReported"));
        // No secrets and no expiry arithmetic in the page: the deadline is
        // the native gate's business now.
        assert!(
            !script.to_lowercase().contains("ticket"),
            "no ticket may exist anywhere in the script:\n{script}"
        );
        assert!(!script.contains("Date.now()"));
        assert!(!script.contains("random"));
    }

    /// The loader (`crates/omtn-loader.html`) re-runs the script after its
    /// `document.open/write/close` rewrite: WebKitGTK keeps the window
    /// object (globals, the read-only reader) but clears every listener,
    /// and runs initialization scripts again. So the second pass must
    /// RE-REGISTER the keydown listener while still not redefining the
    /// read-only reader — r2's early return kept the reader and lost the
    /// listener (the second Ctrl+V then reported nothing; the review's
    /// xvfb rig measured exactly that with real trusted keys).
    #[test]
    fn paste_gate_script_reregisters_the_listener_on_the_second_document() {
        let script = paste_gate_init_script();
        assert!(
            !script.contains("in window) return;"),
            "an early return would strand the listener after the loader rewrite:\n{script}"
        );
        // The reader is still defined at most once (guarded, not skipped).
        assert!(
            script.find("if (!('__omtReadClipboardImage' in window)) {").is_some(),
            "the reader definition must stay guarded"
        );
        assert!(
            script.contains("window.addEventListener('keydown'"),
            "the report listener must register unconditionally"
        );
        // One keystroke = one report even across a double registration.
        assert!(
            script.contains("__omtPasteKeyReported"),
            "the per-event dedupe marker must guard the report"
        );
    }

    /// r3-g (review omtn-p3d-r4 [P2]): the bridge is resolved at USE time.
    /// The injection-time capture made a late `__TAURI__` disable every
    /// later key report in that document (the review's `late-bridge` rig:
    /// previous script saw `clipboard_note_paste_key`, this one saw zero).
    /// And because the document-start invalidation can be deferred with the
    /// bridge, both the report and the reader must complete it first — the
    /// reader before it touches the clipboard.
    #[test]
    fn paste_gate_script_resolves_the_bridge_when_needed() {
        let script = paste_gate_init_script();
        assert!(
            !script.contains("var invoke = (tauri && tauri.core"),
            "no injection-time bridge capture may exist:\n{script}"
        );
        assert!(script.contains("function bridgeInvoke()"), "{script}");
        // The keydown handler resolves the bridge when the key arrives …
        let listener = script
            .find("function notePaste(event)")
            .expect("report listener present");
        let key_tail = &script[listener..];
        assert!(
            key_tail.contains("var invoke = bridgeInvoke();"),
            "the keystroke path must look the bridge up at key time"
        );
        let ensure = key_tail
            .find("currentEnsure()")
            .expect("the report must complete a deferred invalidation");
        let note = key_tail
            .find("invoke('clipboard_note_paste_key')")
            .expect("report present");
        assert!(
            ensure < note,
            "the old document's registration must be invalidated before the new report"
        );
        // … and the reader does the same before it reads.
        let reader = script
            .split("value: function() {")
            .nth(1)
            .expect("reader body present");
        let reader_body = reader.split("writable: false").next().unwrap();
        assert!(
            reader_body.contains("var invoke = bridgeInvoke();"),
            "the reader must look the bridge up at call time"
        );
        let ensure = reader_body
            .find("currentEnsure().then(")
            .expect("the reader must complete the deferred invalidation");
        let read = reader_body
            .find("invoke('clipboard_read_image')")
            .expect("read call present");
        assert!(
            ensure < read,
            "the previous document's registration must be known dead before a read"
        );
        // One shared invalidation promise, retried if the native call fails.
        assert!(script.contains("var documentStart = null;"));
        assert!(
            script.contains("if (documentStart === pending) documentStart = null;"),
            "a failed invalidation must be retryable, not silently latched"
        );
        // r3-h (review omtn-p3d-r5 [P1]): the fixed reader must consult the
        // CURRENT document's invalidation state, not the closure it was
        // first defined in. The shared cell survives the loader's rewrite.
        assert!(
            script.contains("window.__omtPasteGateState"),
            "the per-document state cell must live on the surviving window:\n{script}"
        );
        assert!(
            script.contains("state.ensure = ensureDocumentStart;"),
            "every injection must publish its own invalidation state"
        );
        assert!(
            script.contains("function currentEnsure()"),
            "reader and listener must resolve the state at use time"
        );
    }

    /// The wiring: the command consumes the authorization BEFORE touching
    /// the clipboard, and neither the command nor the script carries a
    /// ticket parameter anymore. (Source-level pin, same technique as the
    /// CSP pin test in main.rs.)
    #[test]
    fn clipboard_read_image_consumes_the_authorization_before_reading() {
        let source = include_str!("clipboard.rs");
        let body = source
            .split("pub async fn clipboard_read_image(")
            .nth(1)
            .and_then(|tail| tail.split("\nfn ").next())
            .expect("clipboard_read_image should be defined");
        let code: Vec<&str> = body
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect();
        let begin = code
            .iter()
            .position(|line| line.contains("begin_read(webview.label())"))
            .expect("the command must start a scoped request");
        let confirm = code
            .iter()
            .position(|line| line.contains("if !confirm(&app, dialog).await?"))
            .expect("the command must ask for native confirmation");
        let read = code
            .iter()
            .position(|line| line.contains("read_image(clipboard)"))
            .expect("the command reads the clipboard");
        assert!(
            begin < confirm && confirm < read,
            "the native confirmation must gate the read:\n{}",
            code.join("\n")
        );
        assert!(
            !body.contains("ticket"),
            "the command must not take a ticket from the page"
        );
        // The registration side: only a local terminal window may arm, and a
        // refusal must not register anything.
        let note = source
            .split("pub fn clipboard_note_paste_key(")
            .nth(1)
            .and_then(|tail| tail.split("\nfn ").next())
            .expect("clipboard_note_paste_key should be defined");
        let note_code: Vec<&str> = note
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect();
        let gate_check = note_code
            .iter()
            .position(|line| line.contains("crate::is_terminal_window(label)"))
            .expect("the registration must check the window kind");
        let register = note_code
            .iter()
            .position(|line| line.contains("note_paste_key(label)"))
            .expect("the registration arms the gate");
        assert!(
            gate_check < register,
            "a non-terminal window must be refused before anything is registered:\n{}",
            note_code.join("\n")
        );
        assert!(
            note.contains("Err(CLIPBOARD_READ_REFUSED"),
            "a foreign window gets a refusal, not an authorization"
        );
        // The first revision's distribution machinery is gone for good (the
        // names are assembled so this assertion cannot match itself).
        assert!(
            !source.contains(["rotate", "_ticket"].concat().as_str())
                && !source.contains(["push", "_ticket"].concat().as_str()),
            "no ticket distribution may remain"
        );
    }
}
