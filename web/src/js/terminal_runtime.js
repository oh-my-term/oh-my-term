// xterm's default URL regex (addon-web-links) treats only ASCII whitespace and
// punctuation as boundaries, so CJK punctuation glued to a URL gets swallowed
// into it ("…/m4/（md + html）" matched "…/m4/（md" → 404 on click). Extend both
// of its character classes with the CJK counterparts of that exclusion set:
// CJK punctuation (。，「」【】…), fullwidth ASCII variants （）：！～ (U+FF01–FF5E
// is exactly the ASCII set shifted) plus the halfwidth ideographic
// punctuation run \uFF61-\uFF64 (｡｢｣､), the General Punctuation run
// \u2013-\u2026 (en/em dash — incl. the Chinese em dash ——, curly quotes
// “”‘’, bullets/daggers, ellipsis …), the reference mark
// \u203B (※ — a common CJK list bullet), and the box-drawing block
// \u2500-\u257F (terminal UIs glue │├└ frames straight onto wrapped
// content). CJK ideographs stay
// allowed so Chinese-path URLs (…/wiki/北京大学) still match in full.
export const WEB_LINKS_URL_REGEX = /(https?|HTTPS?):[/]{2}[^\s"'!*(){}|\\\^<>`\u2013-\u2026\u203B\u2500-\u257F\u3000-\u303F\uFF01-\uFF5E\uFF61-\uFF64]*[^\s"':,.!?{}|\\\^~\[\]`()<>\u2013-\u2026\u203B\u2500-\u257F\u3000-\u303F\uFF01-\uFF5E\uFF61-\uFF64]/;

const TERMINAL_LINK_WINDOW_MAX = 2048;

function terminalHttpUrlMatches(text) {
    const input = String(text || '');
    const regex = new RegExp(WEB_LINKS_URL_REGEX.source, `${WEB_LINKS_URL_REGEX.flags.replace(/g/g, '')}g`);
    const matches = [];
    let match;
    while ((match = regex.exec(input)) !== null) {
        const url = match[0];
        try {
            const parsed = new URL(url);
            if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') continue;
            matches.push({ url, start: match.index, end: match.index + url.length, host: parsed.host });
        } catch (_) {
            // Keep the selection menu aligned with WebLinksAddon: a regex
            // hit alone is not a link unless the browser URL parser accepts it.
        }
    }
    return matches;
}

// Extract links from the exact text representation supplied by the caller.
// Selection callers use extractTerminalHttpUrlsFromRows() when terminal row
// metadata is available.
export function extractTerminalHttpUrls(text) {
    const seen = new Set();
    const urls = [];
    for (const match of terminalHttpUrlMatches(text)) {
        if (seen.has(match.url)) continue;
        seen.add(match.url);
        urls.push(match.url);
    }
    return urls;
}

// A whitespace-free printable-ASCII run — the shape a folded URL fragment
// takes in any locale. Non-ASCII (CJK text etc.) never continues a URL:
// width-aware TUIs fold ASCII URLs mid-token, but a CJK token after a
// URL-ending row is ordinary prose, not a fragment.
const ASCII_TOKEN = /^[\x21-\x7e]+$/;

// Extract selection links without guessing that every hard terminal row is a
// continuation. Soft wraps are authoritative. For application-inserted hard
// wraps, accept only a URL ending at the previous row plus visible continuation
// evidence: the previous row reached the terminal edge (width-aware terminal
// UIs — the row is full, so the content MUST continue; the continuation may
// be indented OR flush-left mid-token, the English-locale TUI fold shape —
// field report 2026-09-25 "英文环境折行复制大概都有问题"), or a leading URL
// delimiter such as /, ?, or # (a fold at a path boundary regardless of
// width). Ordinary prose on the next row stays a separate token and cannot
// mutate the URL host.
export function extractTerminalHttpUrlsFromRows(rows) {
    if (!Array.isArray(rows) || !rows.length) return [];
    const logical = [];
    for (const row of rows) {
        const text = String(row && row.text || '');
        if (row && row.isWrapped && logical.length) {
            logical[logical.length - 1].text += text;
            logical[logical.length - 1].endsNearRightEdge = !!row.endsNearRightEdge;
        } else {
            logical.push({
                text,
                indented: !!(row && row.indented),
                endsNearRightEdge: !!(row && row.endsNearRightEdge),
            });
        }
    }

    const candidates = [];
    for (let i = 0; i < logical.length; i++) {
        let text = logical[i].text;
        let endsNearRightEdge = logical[i].endsNearRightEdge;
        while (i + 1 < logical.length) {
            const next = logical[i + 1];
            const matches = terminalHttpUrlMatches(text);
            const lastMatch = matches[matches.length - 1];
            const nextText = next.text;
            const hasContinuationShape = !!nextText
                && !/\s/.test(nextText)
                && !/^https?:\/\//i.test(nextText)
                && ASCII_TOKEN.test(nextText)
                && ((next.indented && endsNearRightEdge)
                    || endsNearRightEdge
                    || /^[/?#&.%=_~+\-]/.test(nextText));
            if (!lastMatch || lastMatch.end !== text.length || !hasContinuationShape) break;
            text += nextText;
            endsNearRightEdge = next.endsNearRightEdge;
            i += 1;
        }
        candidates.push(text);
    }
    return extractTerminalHttpUrls(candidates.join('\n'));
}

export function terminalHttpUrlHost(url) {
    try {
        const parsed = new URL(String(url || ''));
        return (parsed.protocol === 'http:' || parsed.protocol === 'https:') ? parsed.host : '';
    } catch (_) {
        return '';
    }
}

// Resolve a URL under an xterm cell without depending on WebLinksAddon's
// private linkifier. Only xterm soft-wrapped rows form one logical block;
// hard newlines never do. Boundary indentation is folded the same way as the
// cross-line copy action, while the hit offset remains cell-aware for CJK,
// emoji, and combining sequences.
export function terminalHttpUrlAtCell(buffer, row, hitCol, cols, term = null, paragraphWrap = false) {
    const selectionText = typeof window !== 'undefined' && window.__omtTerminalSelectionText;
    if (term && selectionText) return selectionText.terminalSelectionLinkAtCell(term, row, hitCol, {
        paragraphWrap, urlRegex: WEB_LINKS_URL_REGEX,
    })?.url || null;
    if (!buffer || !Number.isInteger(row) || row < 0 || !Number.isFinite(hitCol)) return null;
    const current = buffer.getLine(row);
    if (!current) return null;

    const lineText = line => String(line.translateToString(true, 0, cols) || '').replace(/\u00a0/g, ' ');
    // Hard application-inserted wraps (width-aware TUIs like claude code
    // fold long URLs with a REAL newline plus indentation) must continue a
    // URL exactly like terminal soft wraps \u2014 field report 2026-09-25: a
    // long-press on a TUI-folded link only served the current physical row.
    // Same shape rules as extractTerminalHttpUrlsFromRows: the previous row
    // must END with a URL, and the next row must look like a continuation
    // (indented after a right-edge row, or a leading URL delimiter).
    const trailingTrimmed = (line) => lineText(line).replace(/[ \t]+$/, '');
    const endsWithUrl = (text) => {
        const matches = terminalHttpUrlMatches(text);
        return matches.length > 0 && matches[matches.length - 1].end === text.length;
    };
    const nearRightEdge = (line) => {
        const width = Number(cols) || 0;
        let c = width - 1;
        while (c >= 0) {
            const cell = line.getCell && line.getCell(c);
            if (cell && cell.getWidth() !== 0 && /\S/.test(cell.getChars())) break;
            c -= 1;
        }
        return c >= width - 3;
    };
    const looksLikeContinuation = (prevText, prevLine, line) => {
        if (line.isWrapped) return true;
        const raw = lineText(line);
        const trimmed = raw.replace(/^[ \t]+/, '');
        if (!trimmed || /\s/.test(trimmed) || /^https?:\/\//i.test(trimmed)) return false;
        // Non-ASCII never continues a URL (CJK prose after a URL-ending row).
        if (!ASCII_TOKEN.test(trimmed)) return false;
        // Width-full previous row: the content must continue, indented OR
        // flush-left mid-token (English-locale TUI fold shape); or the fold
        // happened at a path boundary (delimiter-led continuation).
        return (nearRightEdge(prevLine) || /^[/?#&.%=_~+\-]/.test(trimmed))
            && endsWithUrl(prevText);
    };
    let total = lineText(current).length;
    let startRow = row;
    let cursor = current;
    while (cursor && startRow > 0) {
        const previous = buffer.getLine(startRow - 1);
        if (!previous) break;
        const hard = looksLikeContinuation(trailingTrimmed(previous), previous, cursor);
        if (!cursor.isWrapped && !hard) break;
        total += lineText(previous).length;
        if (total > TERMINAL_LINK_WINDOW_MAX) return null;
        startRow -= 1;
        cursor = previous;
    }

    let endRow = row;
    while (true) {
        const next = buffer.getLine(endRow + 1);
        if (!next) break;
        if (!next.isWrapped
            && !looksLikeContinuation(trailingTrimmed(buffer.getLine(endRow)), buffer.getLine(endRow), next)) break;
        total += lineText(next).length;
        if (total > TERMINAL_LINK_WINDOW_MAX) return null;
        endRow += 1;
    }

    const segments = [];
    let hitOffset = null;
    let foldedLength = 0;
    for (let lineRow = startRow; lineRow <= endRow; lineRow++) {
        const line = buffer.getLine(lineRow);
        if (!line) return null;
        const raw = lineText(line);
        const leading = lineRow === startRow ? 0 : (raw.match(/^[ \t]*/) || [''])[0].length;
        const segment = raw.slice(leading).replace(/[ \t]+$/, '');
        if (lineRow === row) {
            const col = Math.max(0, Math.min(Number(cols) || 0, Math.floor(hitCol)));
            const rawPrefix = String(line.translateToString(false, 0, col) || '').replace(/\u00a0/g, ' ');
            // A touch on indentation that gets folded away is not inside the
            // first glyph of the continuation URL.
            if (rawPrefix.length < leading) return null;
            hitOffset = foldedLength + Math.max(0, Math.min(segment.length, rawPrefix.length - leading));
        }
        segments.push(segment);
        foldedLength += segment.length;
    }
    if (hitOffset == null || foldedLength > TERMINAL_LINK_WINDOW_MAX) return null;
    const match = terminalHttpUrlMatches(segments.join(''))
        .find(candidate => candidate.start <= hitOffset && hitOffset < candidate.end);
    return match ? match.url : null;
}

export function createTerminalSessionRuntime({ app, sessionId, deps }) {
    const options = app._terminalOptions(sessionId);
    const fontSize = app._readSessionFontSize?.(sessionId, options.fontSize);
    if (fontSize !== undefined) options.fontSize = fontSize;
    const term = new deps.TerminalCtor({
        ...options,
        // Without a linkHandler, xterm activates OSC 8 hyperlinks via its
        // default confirm() + window.open() — the latter is swallowed by
        // omtn's navigation guard, so such links silently do nothing in the
        // shell. Route them through the same external-url bridge as the
        // WebLinksAddon above (which only covers URL-autodetected links).
        linkHandler: {
            allowNonHttpProtocols: true,
            activate: (event, uri) => {
                if (event && (event.ctrlKey || event.metaKey)) {
                    if (/^https?:/i.test(uri)) deps.openExternalUrl?.(uri);
                    else deps.openTerminalFileLink?.(uri);
                }
            },
        },
    });
    const fitAddon = new deps.FitAddonCtor();
    term.loadAddon(fitAddon);
    let termPathLinksDisposable = null;
    let webLinksAddon = null;
    const selectionText = typeof window !== 'undefined' && window.__omtTerminalSelectionText;
    if (selectionText && typeof term.registerLinkProvider === 'function') {
        term.registerLinkProvider(selectionText.terminalSelectionLinkProvider(term, () => ({
            paragraphWrap: false,
            urlRegex: WEB_LINKS_URL_REGEX,
        }), deps.openExternalUrl));
    } else {
        webLinksAddon = new deps.WebLinksAddonCtor((event, uri) => {
            if (event && (event.ctrlKey || event.metaKey)) deps.openExternalUrl?.(uri);
        }, { urlRegex: WEB_LINKS_URL_REGEX });
        term.loadAddon(webLinksAddon);
    }
    if (deps.createPathLinkProvider && typeof term.registerLinkProvider === 'function') {
        const pathLinks = term.registerLinkProvider(deps.createPathLinkProvider(app, term, sessionId));
        if (pathLinks) termPathLinksDisposable = pathLinks;
    }

    const el = deps.createElement('div');
    el.style.cssText = 'position:absolute;inset:4px';
    el.id = 'term-' + sessionId;
    el.className = 'term-instance';
    if (options.theme?.background) el.style.setProperty('--term-instance-background', options.theme.background);
    deps.terminalRoot.appendChild(el);
    void el.offsetHeight;
    try {
        term.open(el);
    } catch (error) {
        el.remove();
        try { term.dispose(); } catch (_) {}
        throw error;
    }

    // Floating "recover size" button: shown when another observer resized the
    // shared PTY and the local term area no longer matches. Clicking re-asserts
    // the local size and refreshes the snapshot (see app.reassertTerminalSize).
    const mismatchBtn = deps.createElement('button');
    mismatchBtn.type = 'button';
    mismatchBtn.className = 'term-size-sync-btn';
    mismatchBtn.style.cssText = 'position:absolute;top:8px;right:8px;z-index:60;display:none;align-items:center;gap:4px;pointer-events:auto;';
    mismatchBtn.setAttribute('data-i18n-title', 'term_size_sync_btn_title');
    mismatchBtn.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))('<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" style="width:12px;height:12px;vertical-align:middle"><path d="M21 12a9 9 0 01-15.5 6.2"/><path d="M3 12a9 9 0 0115.5-6.2"/><path d="M18 2v4h-4"/><path d="M6 22v-4h4"/></svg><span data-i18n="term_size_sync_btn_label"></span>');
    el.appendChild(mismatchBtn);
    app._applyI18n?.(mismatchBtn);
    const onMismatchClick = () => app.reassertTerminalSize?.();
    mismatchBtn.addEventListener('click', onMismatchClick);

    const selected = deps.chooseRenderer({
        userAgent: deps.navigatorUserAgent,
        hasCanvasAddon: !!deps.CanvasAddonCtor,
        isSoftwareGpu: !!deps.isSoftwareGpu,
        shellInfo: app._shellInfo || null,
    });
    let canvasAddon = null;
    let rendererKind = selected.rendererKind;
    if (selected.useCanvasAddon && deps.CanvasAddonCtor) {
        try {
            canvasAddon = new deps.CanvasAddonCtor();
            term.loadAddon(canvasAddon);
        } catch (error) {
            console.warn('[omt] canvas renderer unavailable:', error);
            try { canvasAddon?.dispose(); } catch (_) {}
            canvasAddon = null;
            rendererKind = 'dom';
        }
    }

    const entry = {
        sessionId,
        app,
        term,
        fitAddon,
        webLinksAddon,
        canvasAddon,
        rendererKind,
        el,
        mismatchBtn,
        disposables: [],
        renderBuffer: [],
        renderFlushPending: false,
        ws: null,
        wsConfirmed: false,
        reconnectTimer: null,
        reconnectAttempt: 0,
    };
    if (typeof termPathLinksDisposable !== 'undefined') {
        entry.pathLinksDisposable = termPathLinksDisposable;
    }

    entry.scrollState = deps.createScrollState(entry);
    entry.scheduler = deps.createScheduler(entry);
    entry.snapshotReplay = deps.createSnapshotReplay(entry);
    // gitea#8: the V2 receiver-side arbiter (null when the module is absent
    // — tests assemble a subset of files; the legacy path stays the owner).
    entry.snapshotV2 = deps.createSnapshotV2 ? deps.createSnapshotV2(entry) : null;
    if (deps.afterOpen) deps.afterOpen(entry);

    const ro = new deps.ResizeObserverCtor(() => entry.scheduler.requestResizeObserved?.('resize-observer'));
    ro.observe(el);
    entry.resizeObserver = ro;

    const handleXtermScroll = () => {
        const wasAutoFollow = entry.scrollState.autoFollow;
        entry.scrollState.handleXtermScroll(term);
        const flushedDeferred = app._flushDeferredFullScreenRedraw?.(entry) === true;
        if (!wasAutoFollow && entry.scrollState.autoFollow && !flushedDeferred) {
            app._scheduleTerminalBottomReconcile?.(entry, null, true);
        }
    };
    entry.disposables.push(term.onScroll(handleXtermScroll));
    const viewport = el.querySelector?.('.xterm-viewport');
    if (viewport) {
        const onViewportScroll = () => {
            const wasAutoFollow = entry.scrollState.autoFollow;
            entry.scrollState.handleViewportScroll?.(viewport, term);
            const flushedDeferred = app._flushDeferredFullScreenRedraw?.(entry) === true;
            if (!wasAutoFollow && entry.scrollState.autoFollow && !flushedDeferred) {
                app._scheduleTerminalBottomReconcile?.(entry, null, true);
            }
        };
        viewport.addEventListener('scroll', onViewportScroll, { passive: true });
        entry.disposables.push({
            dispose: () => viewport.removeEventListener('scroll', onViewportScroll),
        });
        const touchScroll = installMobileTouchScroll({
            el,
            viewport,
            term,
            scrollState: entry.scrollState,
            handleXtermScroll,
            userAgent: deps.navigatorUserAgent,
            maxTouchPoints: deps.navigatorMaxTouchPoints,
            isSelectionDragActive: () => entry.longPressSelectionDrag === true,
            onGestureEngage: () => entry.cancelPendingLongPress?.(),
        });
        if (touchScroll) {
            entry.touchScrollShim = touchScroll;
            entry.disposables.push(touchScroll);
        }
    }
    entry.disposables.push(term.onSelectionChange(() => app._handleTerminalSelectionChange?.(entry)));
    entry.disposables.push(term.onData((data) => app._handleTerminalData?.(sessionId, data, entry)));
    entry.disposables.push(term.onResize(() => {
        entry.scheduler.requestResizeObserved?.('xterm-onresize');
        // A resize (soft keyboard show/hide refits the terminal) moves cell
        // coordinates out from under the fixed-positioned selection
        // handles — let the app layer tear the selection down.
        app._handleTerminalResize?.(entry);
    }));
    entry.disposables.push({ dispose: () => mismatchBtn.removeEventListener('click', onMismatchClick) });

    entry.dispose = () => {
        entry.disposed = true;
        // gitea#8 round-2 R10: the V2 arbiter owns timers (request/tx
        // deadlines, freeze retries) and pending writes — dispose it
        // FIRST, or a payload callback still in flight settles a
        // transaction of a destroyed entry (PartialShown + replay
        // revival on a dead terminal).
        try { entry.snapshotV2?.dispose?.(); } catch (e) {}
        if (entry.bottomReconcileRaf != null) {
            const cancel = typeof cancelAnimationFrame === 'function' ? cancelAnimationFrame : clearTimeout;
            cancel(entry.bottomReconcileRaf);
            entry.bottomReconcileRaf = null;
        }
        for (const d of entry.disposables.splice(0)) {
            try { d.dispose(); } catch (e) {}
        }
        try { entry.snapshotReplay?.dispose?.(); } catch (e) {}
        try { entry.scheduler?.dispose?.(); } catch (e) {}
        try { entry.resizeObserver?.disconnect?.(); } catch (e) {}
        try { entry.canvasAddon?.dispose?.(); } catch (e) {}
        try { entry.pathLinksDisposable?.dispose?.(); } catch (e) {}
        try { entry.webLinksAddon?.dispose?.(); } catch (e) {}
        try { entry.fitAddon?.dispose?.(); } catch (e) {}
        try { entry.term?.dispose?.(); } catch (e) {}
        try { entry.mismatchBtn?.remove?.(); } catch (e) {}
        try { entry.el?.remove?.(); } catch (e) {}
    };

    return entry;
}

/// Which environments own one-finger touch scrolling through the shim.
///
/// Android Chrome-family (the WebView and Chrome browsers) was the original
/// population. Apple touch devices joined it (gitea #12, omtn-ios 4.2.35):
/// WebKit will not natively drag-scroll the xterm viewport — the canvas
/// layer (.xterm-screen) covers it as a SIBLING, and touch chaining only
/// walks ancestors — so a one-finger drag in the term area did nothing at
/// all. iPadOS 13+ desktop-site UAs say "Macintosh"; navigator
/// maxTouchPoints > 1 disambiguates them from actual pointer-only Macs
/// (trackpads report 0-1, so omtn-mac and desktop browsers stay out).
function mobileTouchScrollApplies(ua, maxTouchPoints) {
    ua = ua || '';
    if (/Android/i.test(ua)) return /(?:Chrome|Chromium|CriOS)\//i.test(ua);
    if (/(?:iPhone|iPad|iPod)/i.test(ua)) return true;
    return /Macintosh/i.test(ua)
        && Number.isFinite(maxTouchPoints)
        && maxTouchPoints > 1;
}

function installMobileTouchScroll({ el, viewport, term, scrollState, handleXtermScroll, userAgent, maxTouchPoints, isSelectionDragActive, onGestureEngage }) {
    const ua = userAgent || '';
    if (!mobileTouchScrollApplies(ua, maxTouchPoints)) return null;

    for (const node of [
        el,
        viewport,
        el.querySelector?.('.xterm'),
        el.querySelector?.('.xterm-screen'),
        el.querySelector?.('.xterm-rows'),
    ]) {
        if (node?.style) node.style.touchAction = 'none';
    }

    let tracking = false;
    let dragging = false;
    let startX = 0;
    let startY = 0;
    let lastY = 0;
    let pixelRemainder = 0;
    let appliedPixelDelta = 0;
    let pointerId = null;
    let lastClientX = 0;
    let lastClientY = 0;
    // Keep in sync with the long-press cancel slop in terminal.js
    // (_initLongPressSelection): any movement that can engage this shim's
    // scrolling (>= this many px) must also cancel the pending long-press,
    // or a slow drift fires the selection mid-scroll.
    const threshold = 6;

    const cellHeight = () => {
        const height = term?._core?._renderService?.dimensions?.css?.cell?.height;
        if (Number.isFinite(height) && height > 0) return height;
        if (Number.isFinite(term?.rows) && term.rows > 0 && Number.isFinite(viewport?.clientHeight) && viewport.clientHeight > 0) {
            return viewport.clientHeight / term.rows;
        }
        return 18;
    };

    const beginAt = (y, x) => {
        tracking = true;
        dragging = false;
        startY = y;
        startX = Number.isFinite(x) ? x : 0;
        lastY = y;
        lastClientX = Number.isFinite(x) ? x : 0;
        lastClientY = y;
        pixelRemainder = 0;
        appliedPixelDelta = 0;
    };

    const dispatchWheel = (lines, point) => {
        const target = term?.element;
        if (!target || typeof target.dispatchEvent !== 'function') return false;
        const view = target.ownerDocument?.defaultView;
        const WheelEventCtor = view?.WheelEvent
            || (typeof globalThis !== 'undefined' ? globalThis.WheelEvent : null);
        if (typeof WheelEventCtor !== 'function') return false;
        const deltaMode = Number.isFinite(WheelEventCtor.DOM_DELTA_LINE)
            ? WheelEventCtor.DOM_DELTA_LINE
            : 1;
        target.dispatchEvent(new WheelEventCtor('wheel', {
            bubbles: true,
            cancelable: true,
            deltaY: lines,
            deltaMode,
            clientX: Number.isFinite(point?.clientX) ? point.clientX : lastClientX,
            clientY: Number.isFinite(point?.clientY) ? point.clientY : lastClientY,
        }));
        return true;
    };

    const scrollByPixelDelta = (delta, point) => {
        if (typeof term?.scrollLines === 'function') {
            pixelRemainder += delta;
            const lineHeight = cellHeight();
            const lines = pixelRemainder > 0
                ? Math.floor(pixelRemainder / lineHeight)
                : Math.ceil(pixelRemainder / lineHeight);
            if (lines !== 0) {
                const mouseMode = term.modes?.mouseTrackingMode;
                const appHandlesWheel = term.buffer?.active?.type === 'alternate'
                    || mouseMode === 'vt200' || mouseMode === 'drag' || mouseMode === 'any';
                if (appHandlesWheel) {
                    // Follow xterm's wheel routing for applications that
                    // request mouse events in either buffer.
                    dispatchWheel(lines, point);
                } else {
                    term.scrollLines(lines);
                }
                const applied = lines * lineHeight;
                pixelRemainder -= applied;
                appliedPixelDelta += applied;
                if (!appHandlesWheel) {
                    if (handleXtermScroll) handleXtermScroll();
                    else scrollState?.handleXtermScroll?.(term);
                }
            }
            return true;
        }

        const maxScrollTop = Math.max(0, (viewport.scrollHeight || 0) - (viewport.clientHeight || 0));
        const nextScrollTop = Math.max(0, Math.min(maxScrollTop, (viewport.scrollTop || 0) + delta));
        if (nextScrollTop !== viewport.scrollTop) {
            viewport.scrollTop = nextScrollTop;
            scrollState?.handleViewportScroll?.(viewport, term);
        }
        return false;
    };

    const moveTo = (y, event) => {
        // Engage on displacement from the gesture START, not on the
        // single-event delta: a slow drag delivers a stream of 1-3px moves
        // whose per-event deltas never cross the 6px gate, so the gesture
        // reached Chromium's own ~8px CUMULATIVE slop with preventDefault
        // never having run — and Chromium synthesized the mouse sequence
        // (mousedown arms xterm's SelectionService drag; the following
        // synthesized mousemoves extend it → stray highlight while
        // scrolling). Cumulative engage fires our first preventDefault at
        // 6px, before that decision, and no mouse events are synthesized.
        //
        // 2026-11-10: the gate measures the FULL vector (hypot(dx, dy)),
        // not |ΔY| alone. A diagonal drag whose horizontal component
        // dominates keeps |ΔY| below threshold for a long stretch — no
        // preventDefault ran, so the WebView kept owning the gesture and
        // fired its own selection semantics (iOS WebKit routes an
        // uncancelled drag on a touch-action:none element into text
        // selection; Chromium synthesizes the mouse drag-select sequence)
        // while the terminal still scrolled once ΔY finally engaged — the
        // "diagonal swipe triggers selection mode" field report. Scrolling
        // still applies only the Y component; the X component just claims
        // the gesture. Matches the long-press cancel slop in terminal.js
        // (also hypot ≥ 6), so no movement can fall between the two gates.
        const point = event?.touches?.[0] || event;
        if (!dragging) {
            const curX = Number.isFinite(point?.clientX) ? point.clientX : startX;
            if (Math.hypot(startX - curX, startY - y) < threshold) return;
            // The gesture just became a scroll. Stand down the pending
            // long-press BEFORE the stopPropagation below severs the
            // el-level cancel path — otherwise a 6px-then-hold drag lets
            // the 500ms timer fire the selection mid-scroll (codex review
            // P1, 2026-11-10). No-op once the press already fired: that
            // drag set longPressSelectionDrag and isSelectionDragActive
            // above keeps this shim out of the gesture entirely.
            onGestureEngage?.();
        }
        const delta = lastY - y;
        dragging = true;
        lastY = y;
        if (Number.isFinite(point?.clientX)) lastClientX = point.clientX;
        if (Number.isFinite(point?.clientY)) lastClientY = point.clientY;
        else lastClientY = y;

        const handledByXterm = scrollByPixelDelta(delta, point);
        event?.preventDefault?.();
        // This listener runs in the document CAPTURE phase; xterm's own
        // touchmove (Terminal.ts → Viewport.handleTouchMove) fires later on
        // the .terminal element and unconditionally does
        // viewport.scrollTop += deltaY — preventDefault cannot stop another
        // JS listener, so without stopPropagation one gesture drove BOTH
        // scroll paths (double speed). Only reached past the 6px engage
        // gate: below it (long-press arming, two-finger) we never get here.
        event?.stopPropagation?.();
        if (handledByXterm) return;
    };

    const endAt = (y, x) => {
        if (tracking && dragging && Number.isFinite(y) && typeof term?.scrollLines === 'function') {
            const totalDelta = startY - y;
            const consumed = appliedPixelDelta + pixelRemainder;
            if (Number.isFinite(x)) lastClientX = x;
            lastClientY = y;
            scrollByPixelDelta(totalDelta - consumed, { clientX: lastClientX, clientY: lastClientY });
        }
        tracking = false;
        dragging = false;
        pixelRemainder = 0;
        appliedPixelDelta = 0;
        pointerId = null;
    };

    const cancel = () => endAt(null);

    const start = (event) => {
        if (!event || !el.contains?.(event.target) || event.touches?.length !== 1) {
            tracking = false;
            dragging = false;
            return;
        }
        beginAt(event.touches[0].clientY, event.touches[0].clientX);
    };

    const move = (event) => {
        if (!tracking || !event || !el.contains?.(event.target) || event.touches?.length !== 1) {
            tracking = false;
            dragging = false;
            return;
        }
        // An overlay-mode long-press drag is extending the text selection —
        // the same finger must not scroll the viewport underneath it.
        if (isSelectionDragActive && isSelectionDragActive()) {
            tracking = false;
            dragging = false;
            return;
        }
        moveTo(event.touches[0].clientY, event);
    };

    const pointerStart = (event) => {
        if (!event || event.pointerType !== 'touch' || !el.contains?.(event.target)) return;
        pointerId = event.pointerId;
        beginAt(event.clientY, event.clientX);
    };

    const pointerMove = (event) => {
        if (!tracking || !event || event.pointerType !== 'touch' || event.pointerId !== pointerId || !el.contains?.(event.target)) return;
        // Mirror the touchmove gate — Android dispatches both event kinds.
        if (isSelectionDragActive && isSelectionDragActive()) {
            tracking = false;
            dragging = false;
            return;
        }
        moveTo(event.clientY, event);
    };

    const eventTarget = el.ownerDocument || el;
    eventTarget.addEventListener('pointerdown', pointerStart, { passive: true, capture: true });
    eventTarget.addEventListener('pointermove', pointerMove, { passive: false, capture: true });
    const pointerEnd = (event) => {
        if (!event || event.pointerType !== 'touch' || event.pointerId !== pointerId) {
            cancel();
            return;
        }
        endAt(event.clientY, event.clientX);
    };
    const touchEnd = (event) => {
        const point = event?.changedTouches?.[0];
        endAt(point?.clientY, point?.clientX);
    };

    eventTarget.addEventListener('pointerup', pointerEnd, { passive: true, capture: true });
    eventTarget.addEventListener('pointercancel', cancel, { passive: true, capture: true });
    eventTarget.addEventListener('touchstart', start, { passive: true, capture: true });
    eventTarget.addEventListener('touchmove', move, { passive: false, capture: true });
    eventTarget.addEventListener('touchend', touchEnd, { passive: true, capture: true });
    eventTarget.addEventListener('touchcancel', cancel, { passive: true, capture: true });

    return {
        // Hand a mid-gesture takeover back to the shim: after the overlay-mode
        // long-press selection aborts (flick detected right after the press
        // fired), re-arm tracking from the finger's current position so the
        // same touch continues scrolling. Callers: terminal.js
        // abortLongPressSelection via entry.touchScrollShim.
        rebegin: (y) => {
            if (Number.isFinite(y)) beginAt(y, lastClientX);
        },
        dispose: () => {
            // Removal must pass capture:true to match the registrations
            // above — the default (bubble) removal silently no-ops and leaks
            // all eight document-capture listeners per session.
            eventTarget.removeEventListener('pointerdown', pointerStart, { capture: true });
            eventTarget.removeEventListener('pointermove', pointerMove, { capture: true });
            eventTarget.removeEventListener('pointerup', pointerEnd, { capture: true });
            eventTarget.removeEventListener('pointercancel', cancel, { capture: true });
            eventTarget.removeEventListener('touchstart', start, { capture: true });
            eventTarget.removeEventListener('touchmove', move, { capture: true });
            eventTarget.removeEventListener('touchend', touchEnd, { capture: true });
            eventTarget.removeEventListener('touchcancel', cancel, { capture: true });
        },
    };
}
