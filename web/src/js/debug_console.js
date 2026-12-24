// Capture local diagnostics before other modules start. The ring buffer stays in memory.
const MAX_ENTRIES = 500;

export function installDebugConsole(win) {
    if (!win || typeof win !== 'object' || !win.document) return null;
    if (win.__omtDebug && win.__omtDebug._installed) return win.__omtDebug;

    const doc = win.document;
    const consoleRef = win.console;
    const entries = [];
    if (typeof createNetworkDiagnostics === 'function') {
        win.__omtNetworkDiagnostics = createNetworkDiagnostics();
        win.__omtNetworkTools = { normalizeNetworkKind, classifyNetworkFailure, debugTerminalPaste };
    }

    const native = {
        log: consoleRef.log ? consoleRef.log.bind(consoleRef) : null,
        info: consoleRef.info ? consoleRef.info.bind(consoleRef) : null,
        warn: consoleRef.warn ? consoleRef.warn.bind(consoleRef) : null,
        error: consoleRef.error ? consoleRef.error.bind(consoleRef) : null,
        debug: consoleRef.debug ? consoleRef.debug.bind(consoleRef) : null,
    };

    function nowTs() {
        const d = new Date();
        const ms = String(d.getMilliseconds()).padStart(3, '0');
        return d.toLocaleTimeString('en-GB', { hour12: false }) + '.' + ms;
    }

    function stringify(arg) {
        if (arg == null) return String(arg);
        if (arg instanceof Error) return arg.stack || (arg.name + ': ' + arg.message);
        if (typeof arg === 'object') {
            try { return JSON.stringify(arg); } catch (_) { return Object.prototype.toString.call(arg); }
        }
        return String(arg);
    }

    function push(level, args) {
        try {
            const text = (Array.isArray(args) ? Array.from(args) : [args]).map(stringify).join(' ');
            entries.push({ t: nowTs(), level, text });
            if (entries.length > MAX_ENTRIES) entries.shift();
            if (paused) {
                pendingWhilePaused += 1;
                updateCount();
            } else {
                scheduleRender();
            }
        } catch (_) { /* logging must never throw */ }
    }

    ['log', 'info', 'warn', 'error', 'debug'].forEach((level) => {
        const fn = native[level];
        if (typeof fn !== 'function') return;
        consoleRef[level] = function (...args) {
            try { fn(...args); } catch (_) {}
            push(level, args);
        };
    });

    function onError(e) {
        const parts = [];
        if (e && e.message) parts.push(e.message);
        if (e && e.filename) parts.push('@ ' + e.filename + ':' + (e.lineno || 0) + ':' + (e.colno || 0));
        if (e && e.error) parts.push(e.error);
        push('error', [parts.join(' ') || 'window.onerror']);
    }
    function onRejection(e) {
        push('error', ['[unhandledrejection]', e && e.reason]);
    }
    win.addEventListener('error', onError);
    win.addEventListener('unhandledrejection', onRejection);

    let panel = null;
    let list = null;
    let input = null;
    let count = null;
    const history = [];
    let historyIdx = 0;
    let rafPending = false;
    // Pause freezes re-rendering so the user can select text without the list
    // scrolling out from under them; entries keep accumulating while paused
    // (and the counter shows how many arrived), so nothing is lost.
    // `pausedView` is the snapshot the frozen screen shows — filter, count,
    // Copy and Export must all read the SAME view, otherwise they would
    // include lines that are not on screen (and “pause to copy what I see”
    // would silently copy more).
    let paused = false;
    let pausedView = null;
    let pendingWhilePaused = 0;
    let filterTerms = [];
    let tab = 'logs';
    let networkCapture = false;
    let networkScope = null;
    let networkDetails = false;
    let exportPreview = null;
    const diagnostics = win.__omtNetworkDiagnostics;

    const tr = (key, fallback) => {
        const value = win.app?.t?.(key);
        return value && value !== key ? value : fallback;
    };


    function ensurePanel() {
        if (panel) return;
        panel = doc.createElement('div');
        panel.id = 'omtDebugConsole';
        panel.className = 'omt-debug-console omt-debug-hidden';
        panel.innerHTML =
            (globalThis.__omtTrustedHtml || ((v) => v))('<div class="omt-debug-bar">'
            + '<span class="omt-debug-title">omta debug</span>'
            + '<span class="omt-debug-tabs" role="group">'
            + '<button type="button" class="omt-debug-btn" data-act="logs" aria-pressed="true">Logs</button>'
            + '<button type="button" class="omt-debug-btn" data-act="network" aria-pressed="false">Network</button>'
            + '</span>'
            + '<span class="omt-debug-actions">'
            + '<button type="button" class="omt-debug-btn" data-act="pause">Pause</button>'
            + '<button type="button" class="omt-debug-btn" data-act="copy">Copy</button>'
            + '<button type="button" class="omt-debug-btn" data-act="export">Export</button>'
            + '<button type="button" class="omt-debug-btn" data-act="clear">Clear</button>'
            + '<button type="button" class="omt-debug-btn" data-act="close">Close</button>'
            + '</span></div>'
            + '<div class="omt-debug-tools">'
            + '<input class="omt-debug-filter" type="text" spellcheck="false" autocomplete="off"'
            + ' placeholder="filter — space-separated, e.g. error p2p">'
            + '<span class="omt-debug-count"></span>'
            + '</div>'
            + '<div class="omt-debug-list" tabindex="0"></div>'
            + '<div class="omt-debug-network" hidden>'
            + '<div class="omt-debug-tools omt-debug-net-tools">'
            + '<select class="omt-dd" data-net="scope" aria-label="Network session"></select>'
            + '<select class="omt-dd" data-net="view" aria-label="Report history"><option value="recent"></option><option value="capture"></option></select>'
            + '<button type="button" class="omt-debug-btn" data-net="record"></button>'
            + '<button type="button" class="omt-debug-btn" data-net="mark"></button>'
            + '<button type="button" class="omt-debug-btn" data-net="details" aria-pressed="false"></button>'
            + '</div><pre class="omt-debug-timeline" tabindex="0"></pre></div>'
            + '<div class="omt-debug-export" hidden>'
            + '<div class="omt-debug-actions">'
            + '<button type="button" class="omt-debug-btn" data-export="save"></button>'
            + '<button type="button" class="omt-debug-btn" data-export="json"></button>'
            + '<button type="button" class="omt-debug-btn" data-export="copy"></button>'
            + '<button type="button" class="omt-debug-btn" data-export="paste"></button>'
            + '</div>'
            + '<div class="omt-debug-preview" role="dialog" hidden>'
            + '<p data-paste="target"></p><p data-paste="hint"></p><pre tabindex="0" data-paste="body"></pre>'
            + '<div class="omt-debug-actions">'
            + '<button type="button" class="omt-debug-btn" data-paste="cancel"></button>'
            + '<button type="button" class="omt-debug-btn" data-paste="confirm"></button>'
            + '</div></div></div>'
            + '<div class="omt-debug-inputbar">'
            + '<span class="omt-debug-prompt">&gt;</span>'
            + '<input class="omt-debug-input" type="text" spellcheck="false"'
            + ' autocomplete="off" placeholder="help | sel | term | sessions | devices | ver | js &lt;expr&gt;">'
            + '</div>');
        (doc.body || doc.documentElement).appendChild(panel);
        window.__omtDropdowns?.mountOmtDropdownsIn?.(panel);
        list = panel.querySelector('.omt-debug-list');
        input = panel.querySelector('.omt-debug-input');
        count = panel.querySelector('.omt-debug-count');
        const filterInput = panel.querySelector('.omt-debug-filter');
        filterInput.addEventListener('input', () => {
            filterTerms = filterInput.value.toLowerCase().split(/\s+/).filter(Boolean);
            render(true);
        });
        filterInput.addEventListener('keydown', (e) => {
            e.stopPropagation();
            if (e.key === 'Escape') { filterInput.blur(); return; }
            if (e.key === 'Enter') { e.preventDefault(); filterInput.blur(); }
        });
        input.addEventListener('keydown', (e) => {
            e.stopPropagation();
            if (e.key === 'Escape') { input.blur(); return; }
            if (e.key !== 'Enter') return;
            const line = input.value.trim();
            if (!line) return;
            history.push(line);
            if (history.length > 50) history.shift();
            historyIdx = history.length;
            input.value = '';
            push('info', ['> ' + line]);
            runCommand(line);
        });
        input.addEventListener('keyup', (e) => {
            e.stopPropagation();
            if (e.key === 'ArrowUp' && historyIdx > 0) {
                historyIdx -= 1;
                input.value = history[historyIdx];
            } else if (e.key === 'ArrowDown') {
                historyIdx = Math.min(history.length, historyIdx + 1);
                input.value = history[historyIdx] || '';
            }
        });
        panel.querySelector('[data-act="clear"]').addEventListener('click', () => {
            if (tab === 'network') diagnostics?.clear();
            else clearAll();
        });
        panel.querySelector('[data-act="copy"]').addEventListener('click', () => {
            void copyVisible(tab === 'network' ? exportSnapshot().text : undefined);
        });
        panel.querySelector('[data-act="export"]').addEventListener('click', toggleExport);
        panel.querySelector('[data-act="logs"]').addEventListener('click', () => setTab('logs'));
        panel.querySelector('[data-act="network"]').hidden = !diagnostics;
        panel.querySelector('[data-act="network"]').addEventListener('click', () => setTab('network'));
        panel.querySelector('[data-net="scope"]').addEventListener('change', (event) => {
            networkScope = event.target.value;
            render(true);
        });
        panel.querySelector('[data-net="view"]').addEventListener('change', (event) => {
            networkCapture = event.target.value === 'capture';
            render(true);
        });
        panel.querySelector('[data-net="record"]').addEventListener('click', () => {
            if (diagnostics.captureState() === 'recording') diagnostics.stop();
            else {
                diagnostics.start(networkScope || null);
                networkCapture = true;
            }
            render(true);
        });
        panel.querySelector('[data-net="mark"]').addEventListener('click', () => diagnostics.mark());
        panel.querySelector('[data-net="details"]').addEventListener('click', (event) => {
            networkDetails = !networkDetails;
            event.currentTarget.setAttribute('aria-pressed', String(networkDetails));
            render(true);
        });
        panel.querySelector('[data-export="save"]').addEventListener('click', () => {
            void exportFile(exportPreview.text, exportPreview.name, 'text/plain');
        });
        panel.querySelector('[data-export="json"]').addEventListener('click', () => {
            void exportFile(exportPreview.json, exportPreview.name.replace(/\.log$/, '.json'), 'application/json');
        });
        panel.querySelector('[data-export="copy"]').addEventListener('click', () => { void copyVisible(exportPreview.text); });
        panel.querySelector('[data-export="paste"]').addEventListener('click', showPastePreview);
        panel.querySelector('[data-paste="cancel"]').addEventListener('click', closePastePreview);
        panel.querySelector('[data-paste="confirm"]').addEventListener('click', commitPaste);
        diagnostics?.notify(() => {
            if (tab === 'network') scheduleRender();
        });
        const pauseBtn = panel.querySelector('[data-act="pause"]');
        pauseBtn.addEventListener('click', () => {
            paused = !paused;
            pauseBtn.textContent = paused ? 'Resume' : 'Pause';
            if (paused) {
                // Freeze the current view: everything below reads this
                // snapshot until Resume, so Copy/Export can never include
                // lines that arrived after the pause. Render it NOW — a rAF
                // queued before the click would otherwise be dropped by the
                // paused guard, leaving the DOM one frame behind the snapshot
                // (screen shows 1 line, Copy already has 2).
                pausedView = entries.slice();
                pendingWhilePaused = 0;
                render(true);
            } else {
                pausedView = null;
                pendingWhilePaused = 0;
                render(true);
            }
            updateCount();
        });
        panel.querySelector('[data-act="close"]').addEventListener('click', () => setVisible(false));
    }

    function setTab(next) {
        tab = next;
        if (tab === 'network' && networkScope === null) {
            networkScope = win.app?.currentSessionId || '';
        }
        panel.querySelector('[data-act="logs"]').textContent = tr('debug_net_logs', 'Logs');
        panel.querySelector('[data-act="network"]').textContent = tr('debug_net_title', 'Network');
        for (const name of ['logs', 'network']) {
            panel.querySelector('[data-act="' + name + '"]').setAttribute('aria-pressed', String(tab === name));
        }
        panel.querySelector('.omt-debug-tools').hidden = tab !== 'logs';
        panel.querySelector('[data-act="pause"]').hidden = tab !== 'logs';
        panel.querySelector('.omt-debug-inputbar').hidden = tab !== 'logs';
        panel.querySelector('.omt-debug-network').hidden = tab !== 'network';
        list.hidden = tab !== 'logs';
        closeExport();
        render(true);
    }

    function networkReport(recording = networkCapture) {
        const ua = win.navigator?.userAgent || '';
        let platform = 'web';
        try {
            const info = win.__omtShellBridge?.readShellInfo?.(win);
            if (info) platform = info.platform || 'web';
        } catch (_) {}
        if (platform === 'web' && /Android/.test(ua)) platform = 'android';
        if (platform === 'web' && /iPhone|iPad/.test(ua)) platform = 'ios';
        return diagnostics.report({
            sid: recording ? null : networkScope,
            recording,
            version: win.__OMT_WEB_ASSETS_VERSION__,
            platform,
        });
    }

    function renderNetwork() {
        const net = panel.querySelector('.omt-debug-network');
        const scope = net.querySelector('[data-net="scope"]');
        const sessions = win.app?.sessions || [];
        const terminals = win.app?.terminals || {};
        const all = tr('debug_net_all', 'All sessions in this window');
        const options = [['', all]];
        for (const id of Object.keys(terminals)) {
            const session = sessions.find((item) => item.id === id);
            const device = session?.device_name || win.app?.devices?.find((d) => d.device_id === session?.device_id)?.device_name;
            options.push([id, (session?.name || diagnostics.alias(id)) + (device ? ' [' + device + ']' : '')]);
        }
        if (networkScope && !Object.hasOwn(terminals, networkScope)) options.push([networkScope, diagnostics.alias(networkScope)]);
        scope.replaceChildren(...options.map(([id, label]) => {
            const option = doc.createElement('option');
            option.value = id;
            option.textContent = label;
            return option;
        }));
        scope.value = networkScope;
        const state = diagnostics.captureState();
        const view = net.querySelector('[data-net="view"]');
        view.options[0].textContent = tr('debug_net_recent', 'Recent 10 minutes');
        view.options[1].textContent = tr('debug_net_capture', 'Recording');
        view.options[1].disabled = state === 'none';
        if (state === 'none') networkCapture = false;
        view.value = networkCapture ? 'capture' : 'recent';
        scope.disabled = state === 'recording';
        net.querySelector('[data-net="record"]').textContent = state === 'recording'
            ? tr('debug_net_stop', 'Stop recording') : tr('debug_net_start', 'Start recording');
        net.querySelector('[data-net="mark"]').textContent = tr('debug_net_mark', 'Mark issue');
        net.querySelector('[data-net="details"]').textContent = networkDetails
            ? tr('debug_net_summary', 'Summary') : tr('debug_net_details', 'Events');
        const report = networkReport();
        const panelText = net.querySelector('.omt-debug-timeline');
        const wasAtBottom = panelText.scrollHeight - panelText.scrollTop - panelText.clientHeight < 12;
        panelText.textContent = !report.events.length ? tr('debug_net_empty', 'Waiting for connection events…')
            : networkDetails ? report.events.slice(-400).map((event) => networkEventLine(event)).join('\n')
                : summarizeNetworkReport(report);
        if (wasAtBottom && networkDetails) panelText.scrollTop = panelText.scrollHeight;
    }

    function exportSnapshot() {
        const stamp = new Date().toISOString().replace(/[:.]/g, '-');
        if (tab === 'logs') return { text: formatLines(visibleEntries()), name: 'omt-debug-' + stamp + '.log' };
        const report = networkReport();
        return {
            text: report.events.length ? summarizeNetworkReport(report) : '',
            json: JSON.stringify(report, null, 2),
            name: 'omt-network-' + stamp + '.log',
        };
    }

    function toggleExport() {
        const area = panel.querySelector('.omt-debug-export');
        if (!area.hidden) { closeExport(); return; }
        exportPreview = exportSnapshot();
        const labels = {
            save: tr('debug_net_save', 'Save file'),
            json: tr('debug_net_json', 'Save JSON'),
            copy: tr('debug_net_copy', 'Copy'),
            paste: tr('debug_net_paste', 'Paste into current session'),
        };
        for (const [action, label] of Object.entries(labels)) {
            panel.querySelector('[data-export="' + action + '"]').textContent = label;
        }
        panel.querySelector('[data-export="json"]').hidden = !exportPreview.json;
        panel.querySelector('[data-export="paste"]').disabled = !exportPreview.text || !win.app?._debugExportTarget?.();
        area.hidden = false;
    }

    function closePastePreview() {
        panel?.querySelector('.omt-debug-preview')?.setAttribute('hidden', '');
        if (exportPreview) delete exportPreview.target;
    }

    function closeExport() {
        closePastePreview();
        panel?.querySelector('.omt-debug-export')?.setAttribute('hidden', '');
        exportPreview = null;
    }

    function showPastePreview() {
        const target = win.app?._debugExportTarget?.();
        if (!target || !exportPreview?.text) return;
        exportPreview.target = target;
        const preview = panel.querySelector('.omt-debug-preview');
        const label = target.name + (target.device ? ' [' + target.device + ']' : '');
        preview.querySelector('[data-paste="target"]').textContent = tr('debug_net_paste_target', 'Target session') + ' · ' + label;
        preview.querySelector('[data-paste="hint"]').textContent = tr('debug_net_paste_hint', 'Review the text before pasting. It will not be submitted automatically.');
        preview.querySelector('[data-paste="body"]').textContent = win.__omtNetworkTools?.debugTerminalPaste(exportPreview.text).clean ?? exportPreview.text;
        preview.querySelector('[data-paste="cancel"]').textContent = tr('debug_net_cancel', 'Cancel');
        preview.querySelector('[data-paste="confirm"]').textContent = tr('debug_net_paste_confirm', 'Paste');
        preview.hidden = false;
    }

    function commitPaste() {
        const target = exportPreview?.target;
        if (!target) return;
        const result = win.app?._debugPasteExport?.(target.id, exportPreview.text);
        if (result !== 'terminal' && result !== 'draft') {
            panel.querySelector('[data-paste="hint"]').textContent = tr('debug_net_paste_unavailable', 'The session is unavailable. You can copy or save the report.');
            return;
        }
        setVisible(false);
        const message = result === 'draft'
            ? tr('debug_net_in_draft', 'Report added to Input Box') : tr('debug_net_pasted', 'Report pasted');
        win.app?.showToast?.(message + ' · ' + target.name);
    }

    function clearAll() {
        entries.length = 0;
        // While paused the frozen view must stay a snapshot — an empty ARRAY
        // (not null, which would fall back to the live ring and let Copy
        // include lines that arrived after the Clear).
        pausedView = paused ? [] : null;
        pendingWhilePaused = 0;
        render(true);
    }

    // The view being displayed: the frozen snapshot while paused, else the
    // live ring. Every reader (render, count, Copy, Export) goes through it.
    function bufferForView() {
        return paused && pausedView ? pausedView : entries;
    }

    function matchesFilter(e) {
        if (!filterTerms.length) return true;
        const hay = (e.level + ' ' + e.text).toLowerCase();
        return filterTerms.every((term) => hay.includes(term));
    }

    function visibleEntries() {
        return bufferForView().filter(matchesFilter);
    }

    function formatLines(list) {
        return list
            .map((e) => e.t + ' ' + e.level.toUpperCase().padEnd(5) + ' ' + e.text)
            .join('\n');
    }

    // Kept on the public API (`__omtDebug.formatAll`) for tests and remote
    // tooling; Copy/Export use the FILTERED view instead.
    function formatAll() {
        return formatLines(entries);
    }

    function updateCount(shownLen) {
        if (!count) return;
        const shown = typeof shownLen === 'number' ? shownLen : visibleEntries().length;
        count.textContent = shown + '/' + bufferForView().length
            + (filterTerms.length ? ' filtered' : '')
            + (paused ? ' · paused +' + pendingWhilePaused : '');
    }

    // Clipboard: desktop WKWebView does NOT reliably settle
    // navigator.clipboard.writeText (the promise can hang forever — the
    // 2026-11-25 mbp `[unhandledrejection] writeText` line), so go through
    // the shell bridge first (native pasteboard on omtn-mac), then the web
    // API with an explicit catch, then execCommand. Never leave a rejected
    // promise unhandled.
    // A clipboard promise that never settles must not leave the button
    // silent (WKWebView's writeText is known to hang on older shells).
    function withTimeout(promise, ms, label) {
        return Promise.race([
            promise,
            new Promise((_, reject) => {
                setTimeout(() => reject(new Error(label + ' timed out')), ms);
            }),
        ]);
    }

    async function copyVisible(text = formatLines(visibleEntries())) {
        if (!text) { push('warn', ['nothing to copy']); return; }
        const summary = 'copied ' + text.split('\n').length + ' line(s)';
        try {
            const bridge = win.__omtShellBridge;
            if (bridge && typeof bridge.writeClipboardText === 'function') {
                // Pass `undefined` (not null) so writeClipboardText resolves
                // the shell info itself.
                await withTimeout(
                    bridge.writeClipboardText(win, undefined, { text }), 3000, 'clipboard');
                push('info', [summary]);
                return;
            }
            const clip = win.navigator && win.navigator.clipboard;
            if (clip && typeof clip.writeText === 'function') {
                await withTimeout(clip.writeText(text), 3000, 'clipboard');
                push('info', [summary]);
                return;
            }
            throw new Error('clipboard API unavailable');
        } catch (err) {
            try {
                const ta = doc.createElement('textarea');
                ta.value = text;
                ta.setAttribute('readonly', '');
                ta.style.position = 'fixed';
                ta.style.top = '-1000px';
                ta.style.opacity = '0';
                (doc.body || doc.documentElement).appendChild(ta);
                ta.select();
                const ok = doc.execCommand && doc.execCommand('copy');
                ta.remove();
                if (ok) { push('info', [summary + ' (fallback)']); return; }
            } catch (_) { /* fall through to the manual hint */ }
            push('error', ['copy failed: ' + ((err && err.message) || err)
                + ' — pause, select the list and press Ctrl/Cmd+C']);
        }
    }

    // Native save bridge (omtn `files_save` capability): the only path that
    // both tells us the file was committed and works on mobile WebViews,
    // which silently drop blob downloads.
    function shellSaveBridge() {
        const bridge = win.__omtShellBridge;
        if (!bridge || typeof bridge.readShellInfo !== 'function'
            || typeof bridge.invokeCommand !== 'function') return null;
        let info = null;
        try { info = bridge.readShellInfo(win); } catch (_) { info = null; }
        if (!info || info.files_save !== true) return null;
        try {
            const invoke = bridge.invokeCommand(win);
            return typeof invoke === 'function' ? invoke : null;
        } catch (_) { return null; }
    }

    async function saveViaShell(invoke, name, text, mime) {
        const bytes = new TextEncoder().encode(text);
        const handle = await invoke('save_file_begin', { name, mime });
        const CHUNK = 768 * 1024; // same IPC budget as files.js's save path
        try {
            for (let off = 0; off < bytes.length; off += CHUNK) {
                const slice = bytes.subarray(off, Math.min(off + CHUNK, bytes.length));
                let bin = '';
                for (let i = 0; i < slice.length; i += 0x8000) {
                    bin += String.fromCharCode.apply(null, slice.subarray(i, i + 0x8000));
                }
                await invoke('save_file_write', { handle, chunkB64: btoa(bin) });
            }
            return await invoke('save_file_commit', { handle });
        } catch (err) {
            try { await invoke('save_file_abort', { handle }); } catch (_) { /* best effort */ }
            throw err;
        }
    }

    async function exportFile(text, name, mime) {
        if (!text) return;
        const byteLen = new TextEncoder().encode(text).length;
        const invoke = shellSaveBridge();
        if (invoke) {
            try {
                await saveViaShell(invoke, name, text, mime);
                push('info', ['export: saved ' + name + ' (' + byteLen + ' bytes)']);
                return;
            } catch (err) {
                push('warn', ['native save failed (' + ((err && err.message) || err)
                    + ') — falling back to share/download']);
            }
        }
        let file = null;
        try { file = new File([text], name, { type: mime }); } catch (_) { file = null; }
        try {
            if (file && win.navigator && typeof win.navigator.canShare === 'function'
                && win.navigator.canShare({ files: [file] })) {
                await win.navigator.share({ files: [file] });
                push('info', ['export: share sheet opened (' + byteLen + ' bytes)']);
                return;
            }
        } catch (err) {
            if (err && err.name === 'AbortError') { push('info', ['export cancelled']); return; }
            push('warn', ['share failed (' + ((err && err.message) || err) + ') — falling back to download']);
        }
        try {
            const url = URL.createObjectURL(new Blob([text], { type: mime }));
            const a = doc.createElement('a');
            a.href = url;
            a.download = name;
            (doc.body || doc.documentElement).appendChild(a);
            a.click();
            a.remove();
            setTimeout(() => URL.revokeObjectURL(url), 30000);
            // A click only triggers the download; a WebView without a
            // download handler can still swallow it silently.
            push('info', ['export: download triggered (' + name
                + ') — if no file appears, use Copy']);
        } catch (err) {
            push('error', ['export failed: ' + ((err && err.message) || err)]);
        }
    }

    function render(force) {
        rafPending = false;
        if (!list) return;
        if (!force && (panel.classList.contains('omt-debug-hidden') || (tab === 'logs' && paused))) return;
        if (tab === 'network') { renderNetwork(); return; }
        const shown = visibleEntries();
        const frag = doc.createDocumentFragment();
        for (const e of shown) {
            const row = doc.createElement('div');
            row.className = 'omt-debug-line omt-debug-lv-' + e.level;
            const t = doc.createElement('span');
            t.className = 'omt-debug-ts';
            t.textContent = e.t;
            const m = doc.createElement('span');
            m.className = 'omt-debug-msg';
            m.textContent = e.text;
            row.appendChild(t);
            row.appendChild(m);
            frag.appendChild(row);
        }
        list.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))('');
        list.appendChild(frag);
        list.scrollTop = list.scrollHeight;
        updateCount(shown.length);
    }

    function scheduleRender() {
        if (!panel || panel.classList.contains('omt-debug-hidden')) return;
        if (tab === 'logs' && paused) return;
        if (rafPending) return;
        rafPending = true;
        const raf = win.requestAnimationFrame || ((f) => win.setTimeout(f, 16));
        raf(() => render(false));
    }

    function setVisible(v) {
        ensurePanel();
        panel.classList.toggle('omt-debug-hidden', !v);
        if (!v) closeExport();
        if (v) {
            if (tab === 'network') render(true);
            else setTab('logs');
            // Focus the input line on desktop: opening the console is usually followed
            // by typing a command. On mobile, skip auto-focus so the soft keyboard does
            // not immediately obscure the log list.
            try { if (tab === 'logs' && !win.app?.isMobile && input?.focus) input.focus(); } catch (_) {}
        }
    }

    function firstTerminal() {
        const app = win.app;
        const es = app && app.terminals ? Object.values(app.terminals) : [];
        return es.length ? es[0] : null;
    }

    const commands = {
        help() {
            push('info', ['commands: help | sel [sid-prefix] | fold | term | sessions | devices | ver | storage | create-intent | ime [on|off|clear|dump] | startup-diag | reload-diag [clear] | wheel-takeover [on|off] | wheel-diag [clear] | dump <name> | billing-reset | js <expression>']);
        },
        // gitea #10: wipe the SHELL's local purchase state (entitlement
        // blob + cache + fold) so a sandbox tester goes back to "never
        // purchased" WITHOUT reinstalling (a reinstall loses configured
        // keys). Pairs with the sandbox account's Clear Purchase History
        // (iOS Settings → App Store → Sandbox Account) for a full reset.
        async 'billing-reset'() {
            const invoke = win.__TAURI__ && win.__TAURI__.tauri
                && win.__TAURI__.tauri.invoke;
            if (typeof invoke !== 'function') {
                push('error', ['no shell bridge — billing-reset works only inside an omtn shell']);
                return;
            }
            push('info', ['clearing local purchase state…']);
            try {
                const ent = await invoke('billing_debug_reset');
                push('info', ['purchase state cleared — tier: ' + ((ent && ent.tier) || 'free')]);
            } catch (err) {
                push('error', ['billing_debug_reset failed: '
                    + (err && err.message ? err.message : String(err))]);
            }
        },
        // Selection-fold diagnostics (2026-10-08 fold-copy reports): dump
        // the capture over the CURRENT selection — per-row wrap evidence
        // (indent/end/gap), the fold verdicts, and both text forms — so a
        // "copy still has line breaks" report pinpoints the failing gate in
        // one shot instead of another blind train.
        fold() {
            const app = win.app;
            const es = app && app.terminals ? Object.values(app.terminals) : [];
            const e = es.find(x => x.term && x.term.hasSelection && x.term.hasSelection());
            if (!e) { push('warn', ['select text in a terminal first, then run fold']); return; }
            const t = e.term;
            let pos = null;
            try { pos = t.getSelectionPosition ? t.getSelectionPosition() : null; } catch (_) {}
            if (!pos) { push('warn', ['no selection position']); return; }
            const mod = win.__omtTerminalSelectionText;
            if (!mod) { push('error', ['selection module missing']); return; }
            const b = t.buffer.active;
            const rows = [];
            for (let y = pos.start.y; y <= pos.end.y && y - pos.start.y < 40; y++) {
                const line = b.getLine(y);
                if (!line) continue;
                const s = line.translateToString(true);
                rows.push({ y, wrapped: !!line.isWrapped, len: s.trimEnd().length, text: s.trimEnd().slice(0, 60) });
            }
            let snap = null;
            try {
                snap = mod.captureTerminalSelection(t, {
                    start: { row: pos.start.y, col: pos.start.x },
                    end: { row: pos.end.y, col: pos.end.x },
                }, { paragraphWrap: false });
            } catch (err) { push('error', ['capture failed: ' + err]); }
            push('info', [JSON.stringify({
                bufferType: b.type, cols: t.cols,
                rows, foldedEqualsText: snap ? snap.foldedText === snap.text : null,
                foldedBreaks: snap ? (snap.foldedText.match(/\n/g) || []).length : null,
                foldedHead: snap ? snap.foldedText.slice(0, 120) : null,
            })]);
        },
        sel(prefix) {
            const app = win.app;
            let es = app && app.terminals ? Object.values(app.terminals) : [];
            if (prefix) es = es.filter((e) => (e.sessionId || '').startsWith(prefix));
            if (!es.length) { push('warn', ['no terminal entries']); return; }
            for (const e of es.slice(0, 5)) {
                const t = e.term;
                let pos = null;
                try { pos = t.getSelectionPosition ? t.getSelectionPosition() : null; } catch (_) {}
                push('info', [JSON.stringify({
                    sid: (e.sessionId || '').slice(0, 8),
                    hasSelection: t.hasSelection ? t.hasSelection() : null,
                    text: t.getSelection ? String(t.getSelection() || '').slice(0, 40) : null,
                    pos,
                    longPressSelecting: app ? app._longPressSelecting : null,
                })]);
            }
        },
        term() {
            const e = firstTerminal();
            if (!e) { push('warn', ['no terminal entries']); return; }
            const t = e.term;
            const b = t.buffer && t.buffer.active;
            push('info', [JSON.stringify({
                sid: (e.sessionId || '').slice(0, 8),
                rows: t.rows, cols: t.cols,
                bufferType: b ? b.type : null,
                bufferLen: b ? b.length : null,
                wsState: e.ws ? e.ws.readyState : null,
                renderer: (t._core && t._core._renderService
                    && t._core._renderService._renderer
                    && t._core._renderService._renderer.constructor
                    && t._core._renderService._renderer.constructor.name) || 'unknown',
            })]);
        },
        sessions() {
            const app = win.app;
            const ss = (app && app.sessions) || [];
            if (!ss.length) { push('warn', ['no sessions']); return; }
            for (const s of ss.slice(-10)) {
                // Parking flags (gitea #10): a parked session must NEVER be
                // reconnected by an automatic path — if a parked session
                // shows a live ws here, that's the reconnect bug's smoking
                // gun (report which flag was set and the ws state).
                const e = app && app.terminals ? app.terminals[s.id] : null;
                push('info', [JSON.stringify({
                    id: (s.id || '').slice(0, 8), name: s.name || '', status: s.status || '',
                    ws: e && e.ws ? (e.ws.readyState === 1 ? 'open'
                        : e.ws.readyState === 0 ? 'connecting' : 'closed') : null,
                    userDetached: !!(e && e.userDetached),
                    paywallDetached: !!(e && e.paywallDetached),
                    quotaBlocked: !!(e && e.quotaBlocked),
                    reconnectTimer: !!(e && e.reconnectTimer),
                })]);
            }
        },
        devices() {
            const app = win.app;
            const ds = (app && app.devices) || [];
            if (!ds.length) { push('warn', ['no devices']); return; }
            for (const d of ds.slice(0, 12)) {
                push('info', [JSON.stringify({ name: d.name || '', connected: !!d.connected })]);
            }
        },
        ver() {
            const html = doc.documentElement.innerHTML;
            const m = html.match(/3\.\d+\.\d+/g) || [];
            const uniq = Array.from(new Set(m)).slice(0, 5);
            push('info', [JSON.stringify({
                omtaVersionStrings: uniq,
                ua: (win.navigator && win.navigator.userAgent || '').slice(0, 90),
            })]);
        },
        // localStorage health + create-intent state. The create-intent record
        // is security-critical: if `_peekLocalCreate` misses it, the browser
        // refuses to send TYPE_CREATE and the session stays "starting" with
        // the confusing "no local create intent" line. This command separates
        // the two possible causes in one shot — storage failing (setItem
        // throws / silently reads back stale) vs the record pruned/overwritten
        // — and is also the quickest check for the rarer "writes never
        // persist" case (setItem succeeds in-page but the on-disk
        // localstorage.sqlite3 stops advancing).
        storage() {
            // Deliberately carries NO command text, query string, or raw
            // parse-error message: this output can be copied/exported as a
            // bug report, and `cmd`/URLs may contain private data. The
            // setItem probe proves the CURRENT PAGE accepts and reads back a
            // write; it does not prove the sqlite file was flushed, so treat
            // "ok" as a necessary-but-not-sufficient signal.
            const out = { origin: null, probe: null, pending: null, knownHosts: null, bytes: null };
            try { out.origin = String(win.location.origin || ''); } catch (_) {}
            const probeKey = '__omt_storage_probe';
            try {
                const v = String(Date.now());
                win.localStorage.setItem(probeKey, v);
                const read = win.localStorage.getItem(probeKey);
                win.localStorage.removeItem(probeKey);
                out.probe = read === v ? 'ok' : 'mismatch';
            } catch (err) {
                out.probe = 'throw: ' + ((err && err.name) || 'Error');
            }
            try {
                const raw = win.localStorage.getItem('terminalPendingCreates');
                if (raw === null) {
                    out.pending = 'absent';
                } else {
                    const map = JSON.parse(raw);
                    const now = Date.now();
                    out.pending = Object.entries(map).slice(0, 10).map(([sid, ent]) => ({
                        sid: String(sid).slice(0, 8),
                        age_s: ent && typeof ent.ts === 'number' ? Math.round((now - ent.ts) / 1000) : null,
                        device: ent && ent.deviceId ? String(ent.deviceId).slice(0, 8) : null,
                        pinned: !!(ent && ent.approvedPubkeyRawB64),
                    }));
                }
            } catch (err) {
                out.pending = 'unreadable: ' + ((err && err.name) || 'Error');
            }
            try {
                const hosts = JSON.parse(win.localStorage.getItem('omt_known_hosts') || '{}');
                const stamps = Object.values(hosts || {}).map((h) => h && h.last_seen).filter(Boolean).sort();
                out.knownHosts = {
                    count: Object.keys(hosts || {}).length,
                    newest_last_seen: stamps[stamps.length - 1] || null,
                };
            } catch (err) {
                out.knownHosts = 'unreadable: ' + ((err && err.name) || 'Error');
            }
            try {
                let bytes = 0;
                for (let i = 0; i < win.localStorage.length; i++) {
                    const k = win.localStorage.key(i);
                    bytes += (k || '').length + (win.localStorage.getItem(k) || '').length;
                }
                out.bytes = bytes;
            } catch (_) {}
            push('info', [JSON.stringify(out)]);
        },
        // Alias: the command people will reach for while debugging the
        // "no local create intent" gate.
        'create-intent'() { return commands.storage(); },
        // IME event telemetry (omtn#2): arm/disarm the terminal-input recorder
        // and dump its ring buffer. The dump CONTAINS what was typed into the
        // terminal while armed — export only from a reproduction session.
        ime(sub) {
            const ime = win.__omtImeDebug;
            if (!ime) { push('error', ['ime_debug module not installed (older bundle?)']); return; }
            if (sub === 'on') { ime.enable(); push('info', ['ime telemetry armed (terminal input only)']); return; }
            if (sub === 'off') { ime.disable(); push('info', ['ime telemetry disarmed']); return; }
            if (sub === 'clear') { ime.clear(); push('info', ['ime buffer cleared']); return; }
            if (sub === 'dump') {
                const dump = ime.dump();
                push('info', [dump]);
                push('info', ['(full dump also on console.log — copy from there if the panel truncates)']);
                try { consoleRef.log(dump); } catch (_) {}
                return;
            }
            push('info', [JSON.stringify({ armed: ime.isArmed(), buffered: ime.events.length })]);
        },
        // Startup forensics (omtn#1 bug 1): which guard loop reloaded, how
        // often, and when. Key naming (see omtn-loader.html / onboarding.html):
        // the plain key counts the CURRENT failure episode, *Last archives
        // the previous one after a successful boot. Guard counters are not
        // cleared on success and therefore accumulate per browser session.
        'startup-diag'() {
            const read = (k) => {
                try { return win.sessionStorage.getItem(k); } catch (_) { return null; }
            };
            const nav = win.performance && win.performance.getEntriesByType
                && win.performance.getEntriesByType('navigation')[0];
            // nav.startTime is relative to performance.timeOrigin — without
            // adding it back the timestamp reads as 1970.
            const navStartIso = (nav && Number.isFinite(nav.startTime)
                && Number.isFinite(win.performance.timeOrigin))
                ? new Date(win.performance.timeOrigin + nav.startTime).toISOString()
                : null;
            push('info', [JSON.stringify({
                entryBootReloads: read('omtEntryBootReloads'),
                entryBootReloadsLast: read('omtEntryBootReloadsLast'),
                loaderGuardReloads: read('omtLoaderGuardReloads'),
                onboardingBootReloads: read('omtOnboardingBootReloads'),
                onboardingBootReloadsLast: read('omtOnboardingBootReloadsLast'),
                navType: nav ? nav.type : null,
                navStart: navStartIso,
                webAssets: (typeof win.__OMT_WEB_ASSETS_VERSION__ === 'string'
                    ? win.__OMT_WEB_ASSETS_VERSION__ : null),
            })]);
        },
        // Page-lifetime ring from localStorage (gitea #10): survives a
        // WebContent process death, unlike this in-memory console. `boot`
        // entries with prev.abrupt + nav "reload" are the fingerprint of
        // the "page refreshed out of nowhere" report — cross-check the
        // shell's reload-diag.log when a Mac is available.
        'reload-diag'(sub) {
            const diag = win.__omtReloadDiag;
            if (!diag) { push('error', ['reload_diag module not installed (older bundle?)']); return; }
            if (sub === 'clear') { diag.clear(); push('info', ['reload-diag ring cleared']); return; }
            const dump = diag.dump();
            push('info', ['alive=' + dump.alive + ' exit=' + dump.exit]);
            for (const e of dump.entries) {
                push('info', [JSON.stringify(e)]);
                try { consoleRef.log(JSON.stringify(e)); } catch (_) {}
            }
            push('info', ['(' + dump.entries.length + ' entries also on console.log — copy from there if the panel truncates)']);
        },
        // iPad trackpad wheel takeover (codex v3): live switch for the
        // A+B vs A+B+C comparison, plus an event ring that answers "did
        // trusted wheels arrive / were they cancelable / where did they
        // route" without a debugger.
        'wheel-takeover'(sub) {
            const app = win.app;
            if (sub === 'off' || sub === 'on') {
                if (app) app._iosWheelTakeover = (sub === 'on');
                if (sub === 'off') win.__omtWheelDiag?.stop?.();
                push('info', ['wheel-takeover = ' + sub + ' (finish the current gesture, then start a new one)']);
            } else {
                push('info', ['wheel-takeover = ' + (app && app._iosWheelTakeover === true ? 'on' : 'off')]);
            }
        },
        'wheel-diag'(sub) {
            const diag = win.__omtWheelDiag;
            if (!diag) { push('error', ['wheel diag not installed (non-iOS shell or older bundle?)']); return; }
            if (sub === 'clear') { diag.clear(); push('info', ['wheel-diag ring cleared']); return; }
            if (sub && sub.startsWith('mark ')) {
                diag.mark(sub.slice(5));
                push('info', ['wheel-diag marked: ' + sub.slice(5)]);
                return;
            }
            if (sub === 'stop') {
                diag.stop?.();
                push('info', ['wheel-diag: JS scrolling fully stopped']);
                return;
            }
            const entries = diag.dump();
            if (!entries.length) { push('info', ['no trusted wheel events recorded yet']); return; }
            for (const e of entries) {
                push('info', [JSON.stringify(e)]);
                try { consoleRef.log(JSON.stringify(e)); } catch (_) {}
            }
            push('info', ['(' + entries.length + ' entries also on console.log — copy from there if the panel truncates)']);
        },
        // Generic diagnostics dump — reusable for ANY future forensics
        // need, not just the wheel investigation. Modules register a
        // source on win.__omtDiagSources (name → () => payload object,
        // sync or async); `dump <name>` serializes it into a JSON FILE and
        // hands the file to the system share sheet (navigator.share with
        // files, iOS 15+) where the USER picks the destination — Files,
        // AirDrop, mail, nothing leaves the device otherwise. Falls back
        // to an <a download> click where the Web Share API is missing.
        async 'dump'(name) {
            const sources = win.__omtDiagSources || {};
            const source = sources[name];
            if (!source) {
                push('error', ['unknown dump source: ' + name + ' (available: ' + (Object.keys(sources).join(', ') || 'none') + ')']);
                return;
            }
            let payload;
            try {
                payload = await source();
            } catch (err) {
                push('error', ['dump source failed: ' + (err && err.message)]);
                return;
            }
            const text = JSON.stringify(payload, null, 1);
            const stamp = new Date().toISOString().replace(/[:.]/g, '-');
            await exportFile(text, 'omt-' + name + '-' + stamp + '.json', 'application/json');
        },
        js(expr) {
            if (!expr) { push('warn', ['usage: js <expression>']); return; }
            // Release pages disallow dynamic code. Avoid triggering a policy violation.
            const policy = doc.querySelector('meta[http-equiv="Content-Security-Policy" i]')?.content;
            const scripts = policy?.split(';').find(rule => /^\s*script-src\s/i.test(rule));
            if (scripts && !scripts.includes("'unsafe-eval'")) {
                push('error', ['Dynamic evaluation is disabled. Use the built-in commands.']);
                return;
            }
            let fn;
            try {
                fn = new Function((globalThis.__omtTrustedDebugScript || ((v) => v))(
                    '"use strict"; return (async () => (' + expr + '))()'));
            } catch (err) {
                push('error', ['compile: ' + (err && err.message)]);
                return;
            }
            Promise.resolve()
                .then(() => fn())
                .then((v) => push('info', [stringify(v)]))
                .catch((err) => {
                    const msg = err && err.message ? err.message : String(err);
                    if (/Content Security Policy|EvalError/i.test(msg)) {
                        push('error', ['blocked by CSP (no unsafe-eval in release builds) — use the built-in commands']);
                    } else {
                        push('error', [msg]);
                    }
                });
        },
    };

    function runCommand(line) {
        const sp = line.indexOf(' ');
        const name = (sp < 0 ? line : line.slice(0, sp)).toLowerCase();
        const arg = sp < 0 ? '' : line.slice(sp + 1).trim();
        const fn = commands[name];
        if (typeof fn !== 'function') {
            push('error', ['unknown command: ' + name + ' (try help)']);
            return;
        }
        try { fn(arg); } catch (err) { push('error', [err && err.message ? err.message : String(err)]); }
    }

    function toggle() {
        setVisible(panel ? panel.classList.contains('omt-debug-hidden') : true);
    }

    function onKey(e) {
        if (e && e.ctrlKey && e.shiftKey && (e.key === 'D' || e.key === 'd')) {
            e.preventDefault();
            e.stopPropagation();
            toggle();
        }
    }
    doc.addEventListener('keydown', onKey, true);

    const api = {
        _installed: true,
        entries,
        push: (level, ...args) => push(level, args),
        show: () => setVisible(true),
        hide: () => setVisible(false),
        toggle,
        clear: clearAll,
        formatAll,
        restore() {
            try {
                ['log', 'info', 'warn', 'error', 'debug'].forEach((l) => {
                    if (native[l]) consoleRef[l] = native[l];
                });
                win.removeEventListener('error', onError);
                win.removeEventListener('unhandledrejection', onRejection);
                doc.removeEventListener('keydown', onKey, true);
                if (panel && panel.parentNode) panel.parentNode.removeChild(panel);
                diagnostics?.notify(null);
                panel = null;
                list = null;
                input = null;
                if (win.__omtDebug === api) delete win.__omtDebug;
            } catch (_) {}
        },
    };
    win.__omtDebug = api;
    if (diagnostics) {
        win.__omtDiagSources ||= {};
        win.__omtDiagSources.network = () => networkReport();
    }
    return api;
}
