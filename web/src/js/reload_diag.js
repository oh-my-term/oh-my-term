// Page-lifetime forensics that survives a WebContent process death
// (gitea #10). Under memory pressure iOS kills the WKWebView content
// process and WKWebView then hard-reloads the page — every in-memory
// diagnostic dies with it, and the user sees the terminal "refresh out of
// nowhere". This module keeps a small ring in localStorage (which
// persists across the process death) so the NEXT boot can see how the
// last page ended and what it was holding.
//
// Evidence model (one line per event, newest last):
// - boot:     every page start. `prev` describes the previous page:
//             {abrupt: true, gap_s}  — its alive marker survived, so its
//             pagehide never ran (content process died, or the app was
//             killed before pagehide had a chance);
//             {clean: true, gap_s}   — it exited through pagehide.
//             `nav` is the NavigationTiming entry type: "reload" is what
//             WKWebView's post-termination reload looks like, "navigate"
//             is a fresh open. `ver` rules an OTA hot-swap in/out (a
//             reload whose before/after versions differ).
// - pagehide: how a page ended normally: sessions, bufRows (the xterm
//             buffer rows across sessions — the dominant JS-heap driver).
// - bg:       visibilitychange→hidden snapshot, ≥60 s apart; usually the
//             last witness before a backgrounded kill.
//
// Read it with the debug console: `reload-diag` (or `reload-diag clear`),
// or remotely via remote-debug `dumpReloadDiag` (which also merges the
// shell-side reload-diag.log timeline). Ring cap 24 entries; nothing but
// timestamps/counts/versions is stored.

const RING_KEY = 'omt_reload_diag';
const ALIVE_KEY = 'omt_diag_alive';
const EXIT_KEY = 'omt_diag_exit';
const HB_KEY = 'omt_diag_hb';
const RING_CAP = 24;
const BG_MIN_INTERVAL_MS = 60 * 1000;
const HB_INTERVAL_MS = 5000;

export function installReloadDiag(win) {
    // The localStorage getter itself can throw (storage blocked by policy,
    // SecurityError) — grab it once under try/catch so a hostile environment
    // degrades to "no forensics" instead of an exception from a diag module.
    let store;
    try {
        store = win && typeof win === 'object' ? win.localStorage : null;
    } catch (_) { store = null; }
    if (!store || !win || !win.document) return null;
    if (win.__omtReloadDiag) return win.__omtReloadDiag;

    const entries = load();

    function load() {
        try {
            const raw = store.getItem(RING_KEY);
            const arr = raw ? JSON.parse(raw) : [];
            return Array.isArray(arr) ? arr : [];
        } catch (_) { return []; }
    }

    function persist() {
        try {
            while (entries.length > RING_CAP) entries.shift();
            store.setItem(RING_KEY, JSON.stringify(entries));
        } catch (_) { /* storage full/unavailable — diagnostics must never throw */ }
    }

    function record(entry) {
        entries.push(Object.assign({ t: new Date().toISOString() }, entry));
        persist();
    }

    function version() {
        return typeof win.__OMT_WEB_ASSETS_VERSION__ === 'string'
            ? win.__OMT_WEB_ASSETS_VERSION__ : null;
    }

    // sessions + buffer rows across live terminals (the memory proxy). Count
    // BOTH buffers, not just `.active`: entering vim keeps the 10k-line
    // normal buffer alive while active flips to the 24-line alternate —
    // reading only `.active` would report ~0 rows at exactly the moment the
    // heap is at its largest.
    function sessionStats() {
        const app = win.app;
        const terminals = app && app.terminals ? Object.values(app.terminals) : [];
        let bufRows = 0;
        let altRows = 0;
        for (const e of terminals) {
            try {
                const buffers = e.term && e.term.buffer;
                if (!buffers) continue;
                if (Number.isFinite(buffers.normal?.length)) bufRows += buffers.normal.length;
                if (Number.isFinite(buffers.alternate?.length)) altRows += buffers.alternate.length;
            } catch (_) { /* entry mid-dispose */ }
        }
        return { sessions: terminals.length, bufRows, altRows };
    }

    // --- foreground heartbeat: overwrite-written every HB_INTERVAL_MS so the
    // NEXT boot can pin the last-alive moment. Cheap by design (one small
    // key), throttled to visible pages only.
    let hbSeq = 0;
    function writeHb() {
        try {
            store.setItem(HB_KEY, JSON.stringify({ t: Date.now(), seq: ++hbSeq }));
        } catch (_) {}
    }

    // --- boot: judge how the previous page ended, then arm this one -----
    (function boot() {
        const nav = win.performance && win.performance.getEntriesByType
            && win.performance.getEntriesByType('navigation')[0];
        const now = Date.now();
        let prev = { none: true };
        try {
            const alive = store.getItem(ALIVE_KEY);
            const exit = store.getItem(EXIT_KEY);
            // Archive the last foreground heartbeat BEFORE re-arming it: it
            // narrows the previous page's time of death to ~HB_INTERVAL_MS
            // even when pagehide never ran (process-level kills).
            let lastHbMs;
            try {
                const hbRaw = store.getItem(HB_KEY);
                if (hbRaw) {
                    const hb = JSON.parse(hbRaw);
                    if (hb && Number.isFinite(hb.t)) lastHbMs = hb.t;
                }
            } catch (_) { /* corrupted heartbeat — skip */ }
            if (alive) {
                const gap = Math.round((now - Date.parse(alive)) / 1000);
                prev = Number.isFinite(gap)
                    ? { abrupt: true, gap_s: gap }
                    : { abrupt: true, gap_s: null };
            } else if (exit) {
                const gap = Math.round((now - Date.parse(exit)) / 1000);
                prev = Number.isFinite(gap)
                    ? { clean: true, gap_s: gap }
                    : { clean: true, gap_s: null };
            }
            if (Number.isFinite(lastHbMs)) prev.lastHbMs = lastHbMs;
            store.setItem(ALIVE_KEY, new Date().toISOString());
            store.removeItem(EXIT_KEY);
        } catch (_) { /* judgment is best-effort; the ring still records */ }
        writeHb();
        record({
            k: 'boot',
            nav: nav ? nav.type : null,
            redirectCount: nav && Number.isFinite(nav.redirectCount) ? nav.redirectCount : null,
            prev,
            ver: version(),
        });
    })();

    // --- foreground heartbeat: overwrite-written every HB_INTERVAL_MS so the
    // NEXT boot can pin the last-alive moment. Cheap by design (one small
    // key), throttled to visible pages only.
    win.setInterval(() => {
        if (win.document.visibilityState === 'visible') writeHb();
    }, HB_INTERVAL_MS);

    // --- JS error forensics: an exception storm right before a reload is a
    // different root cause than a memory kill; keep fingerprints small.
    function errFingerprint(message) {
        return String(message || '').replace(/\d+/g, 'N').slice(0, 160);
    }
    win.addEventListener('error', (e) => {
        record({ k: 'jserr', m: errFingerprint(e && e.message) });
    });
    win.addEventListener('unhandledrejection', (e) => {
        const r = e && e.reason;
        record({ k: 'jserr', m: errFingerprint(r && (r.message || r)) });
    });

    // --- navigation-intent audit: our OWN full-page navigations call this
    // (see app.js/settings.js nav sites) so the next boot can attribute the
    // reload to a business reason instead of "unknown". The standard window
    // location object cannot be globally intercepted reliably (Legacy
    // Unforgeable), so this is an explicit-callsite contract.
    function navIntent(reason, target) {
        record({ k: 'nav_intent', reason: String(reason || '?'), target: String(target || '') });
    }

    function onPageHide() {
        try {
            store.removeItem(ALIVE_KEY);
            store.setItem(EXIT_KEY, new Date().toISOString());
        } catch (_) {}
        record(Object.assign({ k: 'pagehide' }, sessionStats(), { ver: version() }));
    }
    win.addEventListener('pagehide', onPageHide);

    // BFCache restore: this page instance keeps running after pagehide ran,
    // so the exit marker now lies. Re-arm alive, clear exit, and note the
    // resume — otherwise a kill after the restore would misread as clean.
    function onPageShow(event) {
        if (!event || !event.persisted) return;
        try {
            store.setItem(ALIVE_KEY, new Date().toISOString());
            store.removeItem(EXIT_KEY);
        } catch (_) {}
        record(Object.assign({ k: 'resume' }, sessionStats(), { ver: version() }));
    }
    win.addEventListener('pageshow', onPageShow);

    let lastBg = 0;
    function onVisibility() {
        if (win.document.visibilityState !== 'hidden') return;
        const now = Date.now();
        if (now - lastBg < BG_MIN_INTERVAL_MS) return;
        lastBg = now;
        record(Object.assign({ k: 'bg' }, sessionStats()));
    }
    win.document.addEventListener('visibilitychange', onVisibility);

    const api = {
        dump() {
            return {
                now: new Date().toISOString(),
                alive: safeGet(ALIVE_KEY),
                exit: safeGet(EXIT_KEY),
                hb: safeGet(HB_KEY),
                entries: entries.slice(),
            };
        },
        clear() {
            entries.length = 0;
            try { store.removeItem(RING_KEY); } catch (_) {}
            try { store.removeItem(HB_KEY); } catch (_) {}
        },
        navIntent,
    };
    function safeGet(key) {
        try { return store.getItem(key); } catch (_) { return null; }
    }
    win.__omtReloadDiag = api;
    // Register with the generic debug-console dump framework
    // (`dump reload` → JSON file → system share sheet).
    win.__omtDiagSources = win.__omtDiagSources || {};
    win.__omtDiagSources.reload = () => api.dump();
    return api;
}
