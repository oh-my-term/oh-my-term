// omta IME event telemetry (omtn#2).
//
// Why this exists: iOS IME failures (pinyin reaching the PTY, candidates
// dropped) look like the Windows WeChat-voice regressions — those fixes
// landed only after live telemetry showed the REAL event chain; the
// synthesized-event rig had replayed the wrong one. This module is that
// telemetry for iOS: opt-in, in-memory ring buffer, nothing is sent anywhere.
//
// Enable: debug console command `ime on` (see debug_console.js), or
// `window.__omtImeDebug.enable()`. On a plain browser `?ime-debug=1` arms it
// on load. Export: `window.__omtImeDebug.dump()` -> JSON string.
//
// Privacy: records keystroke content (event.data / key / textarea value) for
// the TERMINAL input path only — never password fields, never the login
// form. Whatever is typed in the terminal while armed IS in the dump: enable
// only while reproducing an IME issue, export, then disable.
//
// One capture-phase listener set on document — a single record per event; a
// per-textarea + per-container pair would double-count (codex review).

export function installImeDebug(win) {
    if (!win || typeof win !== 'object' || !win.document) return null;
    if (win.__omtImeDebug && win.__omtImeDebug._installed) return win.__omtImeDebug;

    const doc = win.document;
    const CAP = 500;
    const events = [];
    let armed = false;
    let disposers = null;

    const TYPES = [
        'keydown', 'beforeinput', 'input',
        'compositionstart', 'compositionupdate', 'compositionend',
    ];

    // Terminal input path only: xterm's helper textarea and anything inside
    // an .xterm container. Login/password inputs are excluded by construction.
    function relevantTarget(t) {
        if (!t || typeof t.closest !== 'function') return false;
        return !!(t.closest('.xterm')
            || (t.classList && t.classList.contains('xterm-helper-textarea')));
    }

    function record(ev) {
        if (!armed) return;
        if (!relevantTarget(ev.target)) return;
        const t = ev.target;
        events.push({
            ts: new Date().toISOString(),
            type: ev.type,
            target: t && t.tagName ? t.tagName : null,
            inputType: ev.inputType === undefined ? null : String(ev.inputType),
            data: typeof ev.data === 'string' ? ev.data : null,
            key: typeof ev.key === 'string' ? ev.key : null,
            keyCode: typeof ev.keyCode === 'number' ? ev.keyCode : null,
            isComposing: ev.isComposing === true,
            value: t && typeof t.value === 'string' ? t.value : null,
        });
        if (events.length > CAP) events.splice(0, events.length - CAP);
    }

    function enable() {
        if (armed) return;
        armed = true;
        disposers = TYPES.map((type) => {
            const h = (ev) => record(ev);
            doc.addEventListener(type, h, true);
            return () => doc.removeEventListener(type, h, true);
        });
    }

    function disable() {
        if (!armed) return;
        armed = false;
        (disposers || []).forEach((d) => { try { d(); } catch (_) {} });
        disposers = null;
    }

    win.__omtImeDebug = {
        _installed: true,
        enable,
        disable,
        isArmed: () => armed,
        events,
        clear() { events.length = 0; },
        dump() { return JSON.stringify({ armed, count: events.length, events }, null, 2); },
    };

    // Plain-browser convenience; in-app shells use the debug console command.
    try {
        if (new win.URLSearchParams(win.location.search).get('ime-debug') === '1') enable();
    } catch (_) { /* no search params on this scheme */ }

    return win.__omtImeDebug;
}
