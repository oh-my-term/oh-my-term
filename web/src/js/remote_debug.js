function textEncoder() {
    return new TextEncoder();
}

const REMOTE_DEBUG_MAX_CONSECUTIVE_FAILURES = 3;
const REMOTE_DEBUG_FULL_BUFFER_ROW_LIMIT = 500;
const REMOTE_DEBUG_INTERACTION_TRACE_CAPACITY = 256;
const REMOTE_DEBUG_PAGE_CONSOLE_ENTRY_LIMIT = 100;
const REMOTE_DEBUG_PAGE_CONSOLE_TEXT_LIMIT = 4096;
const REMOTE_DEBUG_MAX_INPUT_BYTES = 4096;
const REMOTE_DEBUG_DEFAULT_REFRESH_BYTES = 256 * 1024;
export const REMOTE_DEBUG_WRITE_COMMANDS = Object.freeze([
    'sendTerminalText',
    'sendTerminalKey',
    'attachTerminal',
    'reconnectTerminal',
    'refreshTerminalSnapshot',
    'refitTerminal',
    'focusTerminal',
    'recoverTerminalSize',
]);
const REMOTE_DEBUG_TERMINAL_KEYS = Object.freeze({
    Escape: '\x1b',
    Tab: '\t',
    Enter: '\r',
    Backspace: '\x7f',
    Delete: '\x1b[3~',
    Insert: '\x1b[2~',
    Home: '\x1b[H',
    End: '\x1b[F',
    PageUp: '\x1b[5~',
    PageDown: '\x1b[6~',
    ArrowUp: '\x1b[A',
    ArrowDown: '\x1b[B',
    ArrowLeft: '\x1b[D',
    ArrowRight: '\x1b[C',
    'Ctrl-C': '\x03',
    'Ctrl-L': '\x0c',
});
const REMOTE_DEBUG_INTERACTION_EVENTS = [
    'mousedown', 'mousemove', 'mouseup', 'contextmenu', 'click',
    'pointerdown', 'pointermove', 'pointerup', 'pointercancel',
    'touchstart', 'touchmove', 'touchend', 'touchcancel',
    'wheel', 'scroll',
];

function textDecoder() {
    return new TextDecoder();
}

function concatBytes(...parts) {
    const total = parts.reduce((sum, part) => sum + part.byteLength, 0);
    const out = new Uint8Array(total);
    let offset = 0;
    for (const part of parts) {
        out.set(part, offset);
        offset += part.byteLength;
    }
    return out;
}

function bytesToBase64(bytes) {
    if (bytes.toBase64) return bytes.toBase64();
    let binary = '';
    for (const byte of bytes) binary += String.fromCharCode(byte);
    return btoa(binary);
}

function base64ToBytes(text) {
    if (Uint8Array.fromBase64) return Uint8Array.fromBase64(text);
    const binary = atob(text);
    const out = new Uint8Array(binary.length);
    for (let i = 0; i < binary.length; i += 1) out[i] = binary.charCodeAt(i);
    return out;
}

function makeNonce(senderId, seq) {
    const nonce = new Uint8Array(12);
    const view = new DataView(nonce.buffer);
    view.setUint32(0, senderId, false);
    view.setBigUint64(4, BigInt(seq), false);
    return nonce;
}

function roleSenderId(role) {
    if (role === 'page') return 1;
    if (role === 'operator') return 2;
    throw new Error('unknown remote debug role');
}

function generateAuthSecret(cryptoApi) {
    const alphabet = 'ABCDEFGHJKLMNPQRSTUVWXYZ23456789';
    const bytes = new Uint8Array(12);
    cryptoApi.getRandomValues(bytes);
    return [...bytes].map((b) => alphabet[b % alphabet.length]).join('');
}

async function deriveRemoteDebugKey({
    subtle,
    privateKey,
    remotePublicKeyBytes,
    code,
    pagePublicKeyBytes,
    operatorPublicKeyBytes,
}) {
    const remotePublicKey = await subtle.importKey(
        'raw',
        remotePublicKeyBytes,
        { name: 'ECDH', namedCurve: 'P-256' },
        false,
        [],
    );
    const shared = new Uint8Array(await subtle.deriveBits(
        { name: 'ECDH', public: remotePublicKey },
        privateKey,
        256,
    ));
    const keyMaterial = await subtle.importKey('raw', shared, 'HKDF', false, ['deriveKey']);
    const info = concatBytes(
        textEncoder().encode('omt-remote-debug-v1'),
        pagePublicKeyBytes,
        operatorPublicKeyBytes,
    );
    return subtle.deriveKey(
        {
            name: 'HKDF',
            hash: 'SHA-256',
            salt: textEncoder().encode(code),
            info,
        },
        keyMaterial,
        { name: 'AES-GCM', length: 256 },
        false,
        ['encrypt', 'decrypt'],
    );
}

export async function createRemoteDebugCryptoPeer({ code, role, cryptoApi = crypto }) {
    const subtle = cryptoApi.subtle;
    const keyPair = await subtle.generateKey(
        { name: 'ECDH', namedCurve: 'P-256' },
        true,
        ['deriveBits'],
    );
    const publicKeyBytes = new Uint8Array(await subtle.exportKey('raw', keyPair.publicKey));
    const senderId = roleSenderId(role);
    let aesKey = null;
    let sendSeq = 0;
    let lastRecvSeq = 0;

    return {
        role,
        publicKeyBytes,

        async establish(remotePublicKeyBytes, transcript) {
            aesKey = await deriveRemoteDebugKey({
                subtle,
                privateKey: keyPair.privateKey,
                remotePublicKeyBytes,
                code,
                pagePublicKeyBytes: transcript.pagePublicKeyBytes,
                operatorPublicKeyBytes: transcript.operatorPublicKeyBytes,
            });
            sendSeq = 0;
            lastRecvSeq = 0;
        },

        async encryptJson(value) {
            if (!aesKey) throw new Error('remote debug key not established');
            sendSeq += 1;
            const plaintext = textEncoder().encode(JSON.stringify(value));
            const nonce = makeNonce(senderId, sendSeq);
            const ciphertext = new Uint8Array(await subtle.encrypt(
                { name: 'AES-GCM', iv: nonce },
                aesKey,
                plaintext,
            ));
            return textEncoder().encode(JSON.stringify({
                v: 1,
                from: senderId,
                seq: sendSeq,
                ct: bytesToBase64(ciphertext),
            }));
        },

        async decryptJson(wireBytes) {
            if (!aesKey) throw new Error('remote debug key not established');
            const envelope = JSON.parse(textDecoder().decode(wireBytes));
            if (envelope.v !== 1 || !Number.isSafeInteger(envelope.seq)) {
                throw new Error('invalid remote debug envelope');
            }
            if (envelope.seq <= lastRecvSeq) {
                throw new Error('remote debug replay rejected');
            }
            const ciphertext = base64ToBytes(envelope.ct || '');
            const nonce = makeNonce(envelope.from, envelope.seq);
            const plaintext = new Uint8Array(await subtle.decrypt(
                { name: 'AES-GCM', iv: nonce },
                aesKey,
                ciphertext,
            ));
            lastRecvSeq = envelope.seq;
            return JSON.parse(textDecoder().decode(plaintext));
        },
    };
}

function collectBufferRows(entry, { limit = REMOTE_DEBUG_FULL_BUFFER_ROW_LIMIT } = {}) {
    const buffer = entry?.term?.buffer?.active;
    if (!buffer || !Number.isFinite(buffer.length)) {
        return { rows: [], total: 0, truncated: false, frequentRows: [] };
    }
    const total = Math.max(0, Math.floor(buffer.length));
    const capped = Math.max(0, Math.floor(limit));
    const start = capped > 0 && total > capped ? total - capped : 0;
    const rows = [];
    const counts = new Map();
    for (let i = 0; i < total; i += 1) {
        const line = buffer.getLine(i)?.translateToString(true) || '';
        if (i >= start) {
            rows.push({ bufferIndex: i, text: line });
        }
        const text = line.trim();
        if (text) counts.set(text, (counts.get(text) || 0) + 1);
    }
    const frequentRows = [...counts.entries()]
        .filter(([, count]) => count >= 3)
        .sort((a, b) => b[1] - a[1])
        .slice(0, 20)
        .map(([text, count]) => ({ text, count }));
    return { rows, total, truncated: start > 0, frequentRows };
}

function debugChunkByteLength(chunk) {
    if (!chunk) return 0;
    if (chunk instanceof Uint8Array) return chunk.byteLength;
    if (chunk instanceof ArrayBuffer) return chunk.byteLength;
    if (typeof chunk === 'string') return textEncoder().encode(chunk).byteLength;
    if (typeof chunk.byteLength === 'number') return chunk.byteLength;
    if (typeof chunk.length === 'number') return chunk.length;
    return 0;
}

function debugChunkListSummary(chunks) {
    if (!Array.isArray(chunks)) return { count: 0, bytes: 0 };
    return {
        count: chunks.length,
        bytes: chunks.reduce((sum, chunk) => sum + debugChunkByteLength(chunk), 0),
    };
}

function fallbackTerminalSnapshot(app, sessionId) {
    const sid = sessionId || app?.currentSessionId;
    const entry = app?.terminals?.[sid];
    const term = entry?.term;
    const viewport = entry?.el?.querySelector?.('.xterm-viewport');
    const visibleRows = [...(entry?.el?.querySelectorAll?.('.xterm:not(.replay-shield) .xterm-rows > div') || [])]
        .map((row, domIndex) => ({ domIndex, text: row.textContent }));
    const buffer = term?.buffer?.active;
    return {
        sessionId: entry?.sessionId,
        renderer: entry?.rendererKind,
        phase: entry?.snapshotReplay?.phase,
        autoFollow: entry?.scrollState?.autoFollow,
        cols: term?.cols,
        rowsCount: term?.rows,
        viewportY: buffer?.viewportY,
        baseY: buffer?.baseY,
        viewportScrollTop: viewport?.scrollTop,
        viewportScrollHeight: viewport?.scrollHeight,
        viewportClientHeight: viewport?.clientHeight,
        visibleRows,
    };
}

export function remoteDebugPageDiagnostics(entry) {
    const resources = typeof performance !== 'undefined'
        ? performance.getEntriesByType('resource')
            .map((item) => item.name || '')
            .filter((name) => /metainfo|terminal\.|\/ui\//.test(name))
            .slice(-30)
        : [];
    const replaySource = String(entry?.snapshotReplay?.constructor || '');
    const snapshotSummary = debugChunkListSummary(entry?.snapshotReplay?.snapshotBuffer);
    const liveSummary = debugChunkListSummary(entry?.snapshotReplay?.liveOutputBuffer);
    return {
        locationHref: typeof location !== 'undefined' ? location.href : '',
        documentTitle: typeof document !== 'undefined' ? document.title : '',
        resources,
        xtermWritePending: entry?.xtermWritePending === true,
        hasXtermWriteDrainHook: typeof entry?.onXtermWriteDrained === 'function',
        snapshotReplayWaitingForWriteDrain: entry?.snapshotReplay?.waitingForWriteDrain === true,
        snapshotReplayFlushAfterWriteDrain: entry?.snapshotReplay?.flushAfterWriteDrain === true,
        snapshotReplaySnapshotChunks: snapshotSummary.count,
        snapshotReplaySnapshotBytes: snapshotSummary.bytes,
        snapshotReplayLiveChunks: liveSummary.count,
        snapshotReplayLiveBytes: liveSummary.bytes,
        deferredFullScreenRedrawBytes: debugChunkByteLength(entry?.deferredFullScreenRedraw)
            + debugChunkListSummary(entry?.deferredFullScreenRedrawTail).bytes,
        snapshotReplayHasWriteDrainCode: replaySource.includes('waitingForWriteDrain')
            && replaySource.includes('onXtermWriteDrained'),
    };
}

function wsReadyStateName(state) {
    switch (state) {
        case 0: return 'CONNECTING';
        case 1: return 'OPEN';
        case 2: return 'CLOSING';
        case 3: return 'CLOSED';
        default: return 'UNKNOWN';
    }
}

function remoteDebugNativeDomSelection(entry) {
    const empty = { hasSelection: false, selectionLength: 0, inTerminal: false };
    if (typeof document === 'undefined' || typeof document.getSelection !== 'function') return empty;
    try {
        const selection = document.getSelection();
        if (!selection || selection.rangeCount === 0 || selection.isCollapsed) return empty;
        const root = entry?.el || entry?.term?.element;
        const anchor = selection.anchorNode;
        const focus = selection.focusNode;
        return {
            hasSelection: true,
            selectionLength: selection.toString().length,
            inTerminal: !!root && !!anchor && !!focus && root.contains?.(anchor) && root.contains?.(focus),
        };
    } catch {
        return empty;
    }
}

// gitea#19 P2 遗留：诊断上报的页面版本要报当前激活的 omta 版本，不能直接信
// build 期注入的 __OMT_WEB_ASSETS_VERSION__ —— 壳 OTA 激活新页面后它仍是
// 旧值（同 notifyOmtaReady 的根因）。优先问 native 的 omta_update_get_status
// （current_version 是当前页面的唯一权威），注入全局仅作无该 command 老壳的
// fallback（老壳不 OTA，不会 stale）。
async function remoteDebugWebAssetsVersion() {
    const bridge = typeof window !== 'undefined' ? window.__omtShellBridge : null;
    const invoke = bridge?.invokeCommand?.(window);
    if (typeof invoke === 'function') {
        try {
            const status = await invoke('omta_update_get_status');
            const native = String((status && status.current_version) || '').trim();
            if (native) return native;
        } catch (_) { /* 老壳无该 command —— 落到注入全局 */ }
    }
    return typeof globalThis !== 'undefined'
        ? globalThis.__OMT_WEB_ASSETS_VERSION__ || null
        : null;
}

export async function remoteDebugTerminalDiagnostics(app, sessionId, entry) {
    const buffer = entry?.term?.buffer?.active;
    const snapshotSummary = debugChunkListSummary(entry?.snapshotReplay?.snapshotBuffer);
    const liveSummary = debugChunkListSummary(entry?.snapshotReplay?.liveOutputBuffer);
    const wsReadyState = Number.isFinite(entry?.ws?.readyState) ? entry.ws.readyState : null;
    const overlay = typeof document !== 'undefined' ? document.getElementById('disconnectedOverlay') : null;
    const headerReconnectBtn = typeof document !== 'undefined' ? document.getElementById('headerReconnectBtn') : null;
    let selectionLength = 0;
    let hasSelection = false;
    try {
        hasSelection = typeof entry?.term?.hasSelection === 'function' && entry.term.hasSelection();
        selectionLength = hasSelection && typeof entry?.term?.getSelection === 'function'
            ? (entry.term.getSelection() || '').length
            : 0;
    } catch {}
    const nativeDomSelection = remoteDebugNativeDomSelection(entry);
    return {
        ...remoteDebugSessionDiagnostics(app, sessionId),
        sessionId: sessionId || null,
        isCurrentSession: !!sessionId && app?.currentSessionId === sessionId,
        terminalEntryExists: !!entry,
        e2eReady: entry?.e2eReady === true,
        e2eStatus: entry?.e2eStatus || null,
        wsReadyState,
        wsReadyStateName: wsReadyStateName(wsReadyState),
        wsConfirmed: entry?.wsConfirmed === true,
        reconnectTimerActive: !!entry?.reconnectTimer,
        reconnectAttempt: entry?.reconnectAttempt || 0,
        reconnectAttemptActive: entry?.reconnectAttemptActive === true,
        reconnectAttemptId: entry?.reconnectAttemptId ?? null,
        reconnectOverlayGraceElapsed: entry?.reconnectOverlayGraceElapsed === true,
        sessionLoadingActive: entry?.sessionLoading?.active === true,
        sessionLoadingTimedOut: entry?.sessionLoading?.timedOut === true,
        disconnectedOverlayMode: overlay?.dataset?.mode || null,
        headerReconnectVisible: !!headerReconnectBtn && headerReconnectBtn.style?.display !== 'none',
        needsResizeOnShow: entry?.needsResizeOnShow === true,
        page: {
            webAssetsVersion: await remoteDebugWebAssetsVersion(),
            innerWidth: typeof window !== 'undefined' ? window.innerWidth : null,
            innerHeight: typeof window !== 'undefined' ? window.innerHeight : null,
            isMobile: app?.isMobile === true,
            shellPlatform: app?._shellInfo?.platform || null,
            desktopShell: app?._shellInfo?.desktop_shell === true,
            mobileShell: app?._shellInfo?.mobile_shell === true,
        },
        selectionInteraction: {
            initialized: entry?._desktopSelectionMenuInitialized === true,
            hasSelection,
            selectionLength,
            nativeDomSelection: nativeDomSelection.hasSelection,
            nativeDomSelectionLength: nativeDomSelection.selectionLength,
            nativeDomSelectionInTerminal: nativeDomSelection.inTerminal,
            nativeContextMenuSuppressorArmed: !!entry?._desktopContextMenuSuppressor,
            lastNativeContextMenuPrevented: entry?._desktopLastContextMenuPrevented === true,
        },
        term: {
            cols: entry?.term?.cols ?? null,
            rows: entry?.term?.rows ?? null,
            bufferType: buffer?.type || null,
            mouseTrackingMode: entry?.term?.modes?.mouseTrackingMode || null,
            bufferLength: Number.isFinite(buffer?.length) ? buffer.length : null,
            viewportY: buffer?.viewportY ?? null,
            baseY: buffer?.baseY ?? null,
            cursorX: buffer?.cursorX ?? null,
            cursorY: buffer?.cursorY ?? null,
        },
        scheduler: {
            pending: entry?.scheduler?.pending === true,
            lastReason: entry?.scheduler?.lastReason || null,
            lastCols: entry?.scheduler?.lastCols ?? null,
            lastRows: entry?.scheduler?.lastRows ?? null,
            confirmedPtyCols: entry?.scheduler?.confirmedPtyCols ?? null,
            confirmedPtyRows: entry?.scheduler?.confirmedPtyRows ?? null,
            humanStealPending: entry?.scheduler?.humanStealPending === true,
            pendingOwnResize: entry?.scheduler?.pendingOwnResize === true,
            visible: typeof entry?.scheduler?.isVisible === 'function'
                ? entry.scheduler.isVisible() === true
                : null,
        },
        attachSnapshotRefresh: {
            scheduled: entry?.attachSnapshotRefreshScheduled === true,
            sent: entry?.attachSnapshotRefreshSent === true,
            count: entry?.attachSnapshotRefreshCount || 0,
            followupPending: entry?.attachSnapshotRefreshFollowupPending === true,
            inFlight: entry?.attachSnapshotRefreshInFlight === true,
            resizeTarget: entry?.attachSnapshotResizeTarget
                ? {
                    cols: entry.attachSnapshotResizeTarget.cols,
                    rows: entry.attachSnapshotResizeTarget.rows,
                    reason: entry.attachSnapshotResizeTarget.reason,
                    refreshCount: entry.attachSnapshotResizeTarget.refreshCount,
                }
                : null,
        },
        snapshotReplay: {
            phase: entry?.snapshotReplay?.phase || null,
            suppressResize: entry?.snapshotReplay?.suppressResize === true,
            replayShieldActive: entry?.snapshotReplay?.shieldElement != null,
            replayShieldCount: entry?.replayShieldCount || 0,
            waitingForWriteDrain: entry?.snapshotReplay?.waitingForWriteDrain === true,
            flushAfterWriteDrain: entry?.snapshotReplay?.flushAfterWriteDrain === true,
            snapshotChunks: snapshotSummary.count,
            snapshotBytes: snapshotSummary.bytes,
            liveChunks: liveSummary.count,
            liveBytes: liveSummary.bytes,
        },
    };
}

export function remoteDebugSessionDiagnostics(app, sessionId) {
    const sessions = Array.isArray(app?.sessions)
        ? app.sessions
        : app?.sessions instanceof Map
            ? [...app.sessions.values()]
            : [];
    const current = sessions.find((session) => session?.id === sessionId || session?.session_id === sessionId) || null;
    return {
        sessionName: current?.name || null,
        sessionStatus: current?.status || null,
        sessionGroupName: current?.group_name || current?.groupName || '',
        sessionList: sessions.map((session) => ({
            id: session?.id || session?.session_id || null,
            name: session?.name || '',
            status: session?.status || '',
            groupName: session?.group_name || session?.groupName || '',
            deviceId: session?.device_id || session?.deviceId || '',
        })),
    };
}

function remoteDebugFindSession(app, sessionId) {
    if (!sessionId) return null;
    const sessions = Array.isArray(app?.sessions)
        ? app.sessions
        : app?.sessions instanceof Map
            ? [...app.sessions.values()]
            : [];
    return sessions.find((session) => session?.id === sessionId || session?.session_id === sessionId) || null;
}

function remoteDebugEntry(app, sessionId) {
    const sid = sessionId || app?.currentSessionId;
    return { sid, entry: sid ? app?.terminals?.[sid] : null };
}

function remoteDebugInteractionTarget(target, terminalElement) {
    if (!target || typeof target.closest !== 'function') return 'unknown';
    if (target.closest('#terminalSelectionMenu')) return 'selection-menu';
    if (target.closest('.term-sel-handle')) return 'selection-handle';
    if (terminalElement && (target === terminalElement || terminalElement.contains?.(target))) return 'terminal';
    return 'other';
}

function clampInteractionTraceCapacity(value) {
    const n = Number(value);
    if (!Number.isFinite(n)) return REMOTE_DEBUG_INTERACTION_TRACE_CAPACITY;
    return Math.max(32, Math.min(1024, Math.floor(n)));
}

function interactionMutationTouchesSelectionUi(mutations) {
    for (const mutation of mutations || []) {
        for (const node of [...(mutation.addedNodes || []), ...(mutation.removedNodes || [])]) {
            if (node?.nodeType !== 1) continue;
            if (node.matches?.('#terminalSelectionMenu, .term-sel-handle')
                || node.querySelector?.('#terminalSelectionMenu, .term-sel-handle')) return true;
        }
    }
    return false;
}

function createTerminalInteractionTrace({ app, sessionId, capacity }) {
    const { sid, entry } = remoteDebugEntry(app, sessionId);
    const terminalElement = entry?.term?.element || entry?.el || null;
    if (!sid || !entry || !terminalElement || typeof document === 'undefined') {
        return { started: false, sessionId: sid || null, reason: 'terminal session not attached' };
    }

    const limit = clampInteractionTraceCapacity(capacity);
    const entries = [];
    let totalEvents = 0;
    let stopped = false;
    const listeners = [];
    const disposables = [];

    const snapshot = (kind, event = null) => {
        if (stopped) return;
        totalEvents += 1;
        const term = entry.term;
        const buffer = term?.buffer?.active;
        let selectionLength = 0;
        try { selectionLength = term?.hasSelection?.() ? (term.getSelection?.() || '').length : 0; } catch {}
        const nativeDomSelection = remoteDebugNativeDomSelection(entry);
        const menu = document.getElementById('terminalSelectionMenu');
        const touch = event?.touches?.[0] || event?.changedTouches?.[0] || null;
        const item = {
            seq: totalEvents,
            atMs: typeof performance !== 'undefined' && typeof performance.now === 'function'
                ? Math.round(performance.now() * 10) / 10
                : Date.now(),
            kind,
            eventType: event?.type || null,
            target: remoteDebugInteractionTarget(event?.target, terminalElement),
            defaultPrevented: event?.defaultPrevented === true,
            cancelable: event?.cancelable === true,
            button: Number.isFinite(event?.button) ? event.button : null,
            buttons: Number.isFinite(event?.buttons) ? event.buttons : null,
            pointerType: event?.pointerType || null,
            clientX: Number.isFinite(event?.clientX) ? event.clientX
                : (Number.isFinite(touch?.clientX) ? touch.clientX : null),
            clientY: Number.isFinite(event?.clientY) ? event.clientY
                : (Number.isFinite(touch?.clientY) ? touch.clientY : null),
            deltaY: Number.isFinite(event?.deltaY) ? event.deltaY : null,
            deltaMode: Number.isFinite(event?.deltaMode) ? event.deltaMode : null,
            touches: Number.isFinite(event?.touches?.length) ? event.touches.length : null,
            selectionLength,
            nativeDomSelectionLength: nativeDomSelection.selectionLength,
            nativeDomSelectionInTerminal: nativeDomSelection.inTerminal,
            lastNativeContextMenuPrevented: entry?._desktopLastContextMenuPrevented === true,
            selectionMenuVisible: !!menu,
            selectionMenuDesktop: menu?.dataset?.desktop === '1',
            bufferType: buffer?.type || null,
            mouseTrackingMode: term?.modes?.mouseTrackingMode || null,
            viewportY: buffer?.viewportY ?? null,
            baseY: buffer?.baseY ?? null,
        };
        entries.push(item);
        if (entries.length > limit) entries.splice(0, entries.length - limit);
    };

    for (const type of REMOTE_DEBUG_INTERACTION_EVENTS) {
        const listener = (event) => {
            // Capture after the full dispatch so defaultPrevented and any
            // synchronous menu/selection changes reflect the winning handler.
            queueMicrotask(() => snapshot('dom-event', event));
        };
        document.addEventListener(type, listener, { capture: true, passive: true });
        listeners.push([type, listener]);
    }
    if (typeof entry.term?.onSelectionChange === 'function') {
        disposables.push(entry.term.onSelectionChange(() => snapshot('xterm-selection-change')));
    }
    let observer = null;
    if (typeof MutationObserver !== 'undefined' && document.body) {
        observer = new MutationObserver((mutations) => {
            if (interactionMutationTouchesSelectionUi(mutations)) snapshot('selection-menu-mutation');
        });
        observer.observe(document.body, { childList: true, subtree: true });
    }
    snapshot('trace-started');

    const dump = () => ({
        started: true,
        active: !stopped,
        sessionId: sid,
        capacity: limit,
        totalEvents,
        evictedCount: Math.max(0, totalEvents - entries.length),
        entries: entries.slice(),
        userAgent: typeof navigator !== 'undefined' ? navigator.userAgent : '',
        timestamp: new Date().toISOString(),
    });
    const stop = () => {
        if (!stopped) {
            stopped = true;
            for (const [type, listener] of listeners) {
                document.removeEventListener(type, listener, { capture: true });
            }
            for (const disposable of disposables) {
                try { disposable?.dispose?.(); } catch {}
            }
            observer?.disconnect?.();
        }
        return dump();
    };
    return { started: true, sessionId: sid, dump, stop };
}

// Whitelist + coerce trace selector fields coming from operator --args-json so
// unknown keys cannot reach projectTrace. See docs/guides/remote-debug.md
// "Trace Selectors" for what each field does.
function pickTraceSelectors(args) {
    const a = args && typeof args === 'object' ? args : {};
    const asRange = (v) => (Array.isArray(v) && v.length >= 2 ? [Number(v[0]), Number(v[1])] : null);
    return {
        includeRawSnapshot: a.includeRawSnapshot === true,
        includeCompactedSnapshot: a.includeCompactedSnapshot === true,
        includeReplayBytes: a.includeReplayBytes === true,
        includeSnapshotChunks: a.includeSnapshotChunks === true,
        includeLiveOutputChunks: a.includeLiveOutputChunks === true,
        outboundRange: asRange(a.outboundRange),
        stageRange: asRange(a.stageRange),
        stageInclude: a.stageInclude === 'buffer' || a.stageInclude === 'visible' ? a.stageInclude : null,
    };
}

function websocketOpenCode() {
    return typeof WebSocket !== 'undefined' && Number.isFinite(WebSocket.OPEN) ? WebSocket.OPEN : 1;
}

function clampSnapshotTraceRefreshBytes(value) {
    const n = Number(value);
    if (!Number.isFinite(n)) return REMOTE_DEBUG_DEFAULT_REFRESH_BYTES;
    return Math.max(4096, Math.min(512 * 1024, Math.floor(n)));
}

function clampPageConsoleLimit(value) {
    const n = Number(value);
    if (!Number.isFinite(n)) return REMOTE_DEBUG_PAGE_CONSOLE_ENTRY_LIMIT;
    return Math.max(1, Math.min(REMOTE_DEBUG_PAGE_CONSOLE_ENTRY_LIMIT, Math.floor(n)));
}

function remoteDebugFailure(code, message, details = {}) {
    return {
        ok: false,
        error: {
            code,
            message,
            ...details,
        },
    };
}

function remoteDebugSessionContext(app, args, { requireEntry = true } = {}) {
    const rawSessionId = args?.sessionId;
    if (typeof rawSessionId !== 'string' || rawSessionId.trim() === '') {
        return {
            error: remoteDebugFailure(
                'session_id_required',
                'sessionId is required for this command',
            ),
        };
    }
    const sid = rawSessionId;
    const session = remoteDebugFindSession(app, sid);
    if (!session) {
        return {
            error: remoteDebugFailure(
                'session_not_in_bound_page',
                'sessionId is not present in the bound page',
                { sessionId: sid },
            ),
        };
    }
    const entry = app?.terminals?.[sid] || null;
    if (requireEntry && !entry) {
        return {
            error: remoteDebugFailure(
                'terminal_entry_not_found',
                'terminal entry is not attached in the bound page',
                { sessionId: sid },
            ),
        };
    }
    return { sid, session, entry };
}

function remoteDebugCurrentSessionContext(app, args) {
    const context = remoteDebugSessionContext(app, args);
    if (context.error) return context;
    if (app?.currentSessionId !== context.sid) {
        return {
            error: remoteDebugFailure(
                'session_not_current',
                'command only applies to the page current session',
                {
                    sessionId: context.sid,
                    currentSessionId: app?.currentSessionId || null,
                },
            ),
        };
    }
    return context;
}

function remoteDebugWebsocketIsOpen(ws) {
    return !!ws && ws.readyState === websocketOpenCode();
}

function remoteDebugWriteGate(allowWrite, command) {
    if (allowWrite === true) return null;
    return remoteDebugFailure(
        'write_not_authorized',
        'write access was not enabled for this Remote Debug session',
        { command },
    );
}

function remoteDebugEntryReadyForInput(context) {
    if (context.entry?.e2eReady !== true) {
        return remoteDebugFailure(
            'terminal_not_ready',
            'terminal E2EE handshake is not ready',
            { sessionId: context.sid },
        );
    }
    if (!remoteDebugWebsocketIsOpen(context.entry.ws)) {
        return remoteDebugFailure(
            'terminal_websocket_not_open',
            'terminal WebSocket is not open',
            { sessionId: context.sid },
        );
    }
    return null;
}

export function remoteDebugConsoleEntries(limit) {
    const ring = typeof globalThis !== 'undefined' ? globalThis.__omtDebug?.entries : null;
    if (!Array.isArray(ring)) {
        return {
            available: false,
            totalEntries: 0,
            returnedEntries: 0,
            truncated: false,
            entries: [],
        };
    }
    const capped = clampPageConsoleLimit(limit);
    const selected = ring.slice(-capped).map((entry) => {
        if (!entry || typeof entry !== 'object') return { text: String(entry ?? '') };
        const text = String(entry.text ?? '');
        return {
            ...entry,
            text: text.length > REMOTE_DEBUG_PAGE_CONSOLE_TEXT_LIMIT
                ? text.slice(0, REMOTE_DEBUG_PAGE_CONSOLE_TEXT_LIMIT) + '…'
                : text,
        };
    });
    return {
        available: true,
        totalEntries: ring.length,
        returnedEntries: selected.length,
        truncated: ring.length > selected.length,
        limit: capped,
        entries: selected,
    };
}

function snapshotReplayTraceFixture({ app, sessionId, projected }) {
    const session = remoteDebugSessionDiagnostics(app, sessionId);
    return {
        sessionId,
        sessionName: session.sessionName,
        sessionStatus: session.sessionStatus,
        sessionGroupName: session.sessionGroupName,
        traceId: projected?.id ?? null,
        ...(projected || {
            state: 'missing',
            snapshotChunks: [],
            liveOutputChunks: [],
            outboundData: [],
            stages: [],
        }),
        userAgent: typeof navigator !== 'undefined' ? navigator.userAgent : '',
        timestamp: new Date().toISOString(),
    };
}

export function buildRemoteDebugCommandHandlers({ app, snapshotBuilder, allowWrite = false, writeSessionId = null } = {}) {
    const buildSnapshot = snapshotBuilder
        || (typeof window !== 'undefined' && window.__omtTerminalDebug?.buildTerminalDebugSnapshot)
        || fallbackTerminalSnapshot;
    const writeEnabled = allowWrite === true;
    const writeGate = (command, sessionId) => {
        const denied = remoteDebugWriteGate(writeEnabled, command);
        if (denied || writeSessionId === null) return denied;
        if (command === 'billingDebugReset' || (sessionId || app.currentSessionId) !== writeSessionId) {
            return remoteDebugFailure('write_scope_mismatch', 'This code permits writes only to the authorized session.');
        }
        return null;
    };
    let interactionTrace = null;

    const sendTerminalText = async ({ sessionId, text } = {}) => {
        const gate = writeGate('sendTerminalText', sessionId);
        if (gate) return gate;
        const context = remoteDebugSessionContext(app, { sessionId });
        if (context.error) return context.error;
        if (typeof text !== 'string' || text.length === 0) {
            return remoteDebugFailure(
                'input_text_required',
                'text must be a non-empty string',
                { sessionId: context.sid },
            );
        }
        const bytes = textEncoder().encode(text).byteLength;
        if (bytes > REMOTE_DEBUG_MAX_INPUT_BYTES) {
            return remoteDebugFailure(
                'input_too_large',
                `text exceeds the ${REMOTE_DEBUG_MAX_INPUT_BYTES}-byte UTF-8 limit`,
                { sessionId: context.sid, bytes, maxBytes: REMOTE_DEBUG_MAX_INPUT_BYTES },
            );
        }
        const readyError = remoteDebugEntryReadyForInput(context);
        if (readyError) return readyError;
        let sent = false;
        try {
            sent = app._sendInput(context.sid, text, context.entry.ws) === true;
        } catch (error) {
            return remoteDebugFailure(
                'input_send_failed',
                error?.message || String(error || 'input send failed'),
                { sessionId: context.sid, bytes },
            );
        }
        if (!sent) {
            return remoteDebugFailure(
                'input_send_failed',
                'terminal input was not sent',
                { sessionId: context.sid, bytes },
            );
        }
        return { sessionId: context.sid, sent: true, bytes };
    };

    return {
        async ping() {
            return { ok: true };
        },
        async dumpPageConsole({ limit } = {}) {
            return remoteDebugConsoleEntries(limit);
        },
        // gitea #10: the reload-diag ring lives in localStorage precisely so
        // it survives the WebContent process death under investigation — but
        // the in-memory page-console ring above dies with the process. This
        // is the post-reload retrieval path; read-only (timestamps/counts).
        // When running inside an omtn shell it also merges the SHELL-side
        // timeline (watchdog lifecycle, navigation intents, the terminate
        // witness) via the read-only reload_diag_read command, so one dump
        // answers "when / who / why" across both sides.
        async dumpReloadDiag() {
            const diag = typeof window !== 'undefined' ? window.__omtReloadDiag : null;
            const base = {
                available: false,
                userAgent: typeof navigator !== 'undefined' ? navigator.userAgent : '',
                timestamp: new Date().toISOString(),
            };
            if (!diag || typeof diag.dump !== 'function') return base;
            let shellLog = null;
            try {
                const invoke = typeof window !== 'undefined'
                    && window.__TAURI__ && window.__TAURI__.tauri
                    && window.__TAURI__.tauri.invoke;
                if (typeof invoke === 'function') {
                    shellLog = await invoke('reload_diag_read', { limit: 120 });
                }
            } catch (_) { shellLog = null; }
            return {
                ...base,
                available: true,
                ...diag.dump(),
                shellLog,
            };
        },
        async dumpTerminalState({ sessionId } = {}) {
            const sid = sessionId || app?.currentSessionId;
            const entry = app?.terminals?.[sid];
            const snapshot = buildSnapshot ? buildSnapshot(app, sid) : {};
            const full = collectBufferRows(entry);
            return {
                ...snapshot,
                ...remoteDebugSessionDiagnostics(app, sid),
                ...remoteDebugPageDiagnostics(entry),
                fullBufferRows: full.rows,
                fullBufferRowsTotal: full.total,
                fullBufferRowsTruncated: full.truncated,
                fullBufferRowsLimit: REMOTE_DEBUG_FULL_BUFFER_ROW_LIMIT,
                frequentBufferRows: full.frequentRows,
                userAgent: typeof navigator !== 'undefined' ? navigator.userAgent : '',
                timestamp: new Date().toISOString(),
            };
        },
        async dumpTerminalDiagnostics({ sessionId } = {}) {
            const sid = sessionId || app?.currentSessionId;
            const entry = sid ? app?.terminals?.[sid] : null;
            return {
                ...(await remoteDebugTerminalDiagnostics(app, sid, entry)),
                userAgent: typeof navigator !== 'undefined' ? navigator.userAgent : '',
                timestamp: new Date().toISOString(),
                // gitea #10 hide-gap forensics: one-timeline keyboard
                // geometry trace (iOS bridge only; null elsewhere).
                iosKbTrace: app?._dumpIosKbTrace ? app._dumpIosKbTrace() : null,
                // gitea #10 hardware-keyboard forensics: raw DOM events →
                // xterm onData → unified input, when omt_kbtrace is enabled.
                kbEventTrace: app?._dumpKbEventTrace ? app._dumpKbEventTrace() : null,
                // Attach/P2P timeline (relay-first gate, dwell, fallbacks).
                attachP2pTimeline: app?._dumpAttachDiag ? app._dumpAttachDiag() : null,
            };
        },
        async dumpXtermOperationHistory({ sessionId } = {}) {
            const sid = sessionId || app?.currentSessionId;
            const history = app?._terminalOperationHistory;
            if (!history || typeof history.dump !== 'function') {
                return {
                    sessionId: sid || null,
                    enabled: false,
                    capacity: 0,
                    totalMessages: 0,
                    evictedCount: 0,
                    startSeq: null,
                    endSeq: null,
                    entries: [],
                };
            }
            return history.dump(sid);
        },
        async startTerminalInteractionTrace({ sessionId, capacity } = {}) {
            interactionTrace?.stop?.();
            interactionTrace = createTerminalInteractionTrace({ app, sessionId, capacity });
            if (!interactionTrace.started) return interactionTrace;
            return interactionTrace.dump();
        },
        async dumpTerminalInteractionTrace() {
            if (!interactionTrace?.started) {
                return { started: false, active: false, reason: 'interaction trace not started' };
            }
            return interactionTrace.dump();
        },
        async stopTerminalInteractionTrace() {
            if (!interactionTrace?.started) {
                return { started: false, active: false, reason: 'interaction trace not started' };
            }
            const result = interactionTrace.stop();
            interactionTrace = null;
            return result;
        },
        async attachTerminal({ sessionId } = {}) {
            const gate = writeGate('attachTerminal', sessionId);
            if (gate) return gate;
            const context = remoteDebugSessionContext(app, { sessionId }, { requireEntry: false });
            if (context.error) return context.error;
            const { sid } = context;
            if (typeof app?.connectTerminal !== 'function') {
                return remoteDebugFailure(
                    'attach_unavailable',
                    'connectTerminal is unavailable on the bound page',
                    { sessionId: sid },
                );
            }
            try {
                await app.connectTerminal(sid);
            } catch (error) {
                const message = error instanceof Error && error.message
                    ? error.message
                    : String(error || 'unknown error');
                return {
                    ...remoteDebugSessionDiagnostics(app, sid),
                    sessionId: sid,
                    attached: false,
                    currentSessionId: app?.currentSessionId || null,
                    terminalEntryExists: !!app?.terminals?.[sid],
                    reason: `connectTerminal failed: ${message}`,
                    ok: false,
                    error: {
                        code: 'attach_failed',
                        message,
                        sessionId: sid,
                    },
                };
            }
            return {
                ...remoteDebugSessionDiagnostics(app, sid),
                sessionId: sid,
                attached: true,
                currentSessionId: app?.currentSessionId || null,
                terminalEntryExists: !!app?.terminals?.[sid],
            };
        },
        async sendTerminalText(args = {}) {
            return sendTerminalText(args);
        },
        // gitea #10: sandbox testers need a path back to the "never
        // purchased" state WITHOUT reinstalling the app (reinstall loses
        // configured keys). Wipes the shell's LOCAL purchase state only —
        // pair it with the sandbox account's "Clear Purchase History"
        // (iOS Settings → App Store → Sandbox Account) for a full reset.
        async billingDebugReset() {
            const gate = writeGate('billingDebugReset');
            if (gate) return gate;
            // codex plan P1-1: same bridge fix as the settings entry —
            // window.__TAURI__.tauri.invoke does not exist on Tauri 2;
            // __omtShellBridge.invokeCommand resolves the real entry.
            const bridge = typeof window !== 'undefined' ? window.__omtShellBridge : null;
            const invoke = bridge && typeof bridge.invokeCommand === 'function'
                ? bridge.invokeCommand(window)
                : null;
            if (typeof invoke !== 'function') {
                return remoteDebugFailure(
                    'billing_reset_unavailable',
                    'no shell bridge — billingDebugReset only works inside an omtn shell',
                );
            }
            try {
                const entitlement = await invoke('billing_debug_reset');
                return { ok: true, entitlement };
            } catch (error) {
                const message = error instanceof Error && error.message
                    ? error.message
                    : String(error || 'billing_debug_reset failed');
                return remoteDebugFailure('billing_reset_failed', message);
            }
        },
        async sendTerminalKey({ sessionId, key } = {}) {
            const gate = writeGate('sendTerminalKey', sessionId);
            if (gate) return gate;
            const context = remoteDebugSessionContext(app, { sessionId });
            if (context.error) return context.error;
            if (typeof key !== 'string' || !Object.prototype.hasOwnProperty.call(REMOTE_DEBUG_TERMINAL_KEYS, key)) {
                return remoteDebugFailure(
                    'terminal_key_not_allowed',
                    'key is not in the Remote Debug terminal key allowlist',
                    { sessionId: context.sid, key: typeof key === 'string' ? key : null },
                );
            }
            const result = await sendTerminalText({
                sessionId: context.sid,
                text: REMOTE_DEBUG_TERMINAL_KEYS[key],
            });
            if (result?.ok === false) return result;
            return { ...result, key };
        },
        async refreshTerminalSnapshot({ sessionId, maxBytes = REMOTE_DEBUG_DEFAULT_REFRESH_BYTES } = {}) {
            const gate = writeGate('refreshTerminalSnapshot', sessionId);
            if (gate) return gate;
            const context = remoteDebugSessionContext(app, { sessionId });
            if (context.error) return context.error;
            const readyError = remoteDebugEntryReadyForInput(context);
            if (readyError) return readyError;
            if (typeof app?.refreshTerminalSnapshot !== 'function') {
                return remoteDebugFailure(
                    'refresh_unavailable',
                    'manual snapshot refresh is unavailable on the bound page',
                    { sessionId: context.sid },
                );
            }
            const bytes = clampSnapshotTraceRefreshBytes(maxBytes);
            let sent = false;
            try {
                sent = app.refreshTerminalSnapshot(context.sid, bytes) === true;
            } catch (error) {
                return remoteDebugFailure(
                    'refresh_send_failed',
                    error?.message || String(error || 'refresh send failed'),
                    { sessionId: context.sid, maxBytes: bytes },
                );
            }
            if (!sent) {
                return remoteDebugFailure(
                    'refresh_send_failed',
                    'terminal snapshot refresh was not sent',
                    { sessionId: context.sid, maxBytes: bytes },
                );
            }
            return {
                sessionId: context.sid,
                refreshed: true,
                sent: true,
                maxBytes: bytes,
            };
        },
        async refitTerminal({ sessionId } = {}) {
            const gate = writeGate('refitTerminal', sessionId);
            if (gate) return gate;
            const context = remoteDebugSessionContext(app, { sessionId });
            if (context.error) return context.error;
            if (typeof app?.refitTerminal !== 'function') {
                return remoteDebugFailure('refit_unavailable', 'terminal refit is unavailable on the bound page');
            }
            try {
                app.refitTerminal(context.sid);
            } catch (error) {
                return remoteDebugFailure('refit_failed', error?.message || String(error || 'terminal refit failed'),
                    { sessionId: context.sid });
            }
            return { sessionId: context.sid, triggered: true };
        },
        async focusTerminal({ sessionId } = {}) {
            const gate = writeGate('focusTerminal', sessionId);
            if (gate) return gate;
            const context = remoteDebugCurrentSessionContext(app, { sessionId });
            if (context.error) return context.error;
            if (typeof context.entry?.term?.focus !== 'function') {
                return remoteDebugFailure(
                    'terminal_focus_unavailable',
                    'terminal focus is unavailable on the bound page',
                    { sessionId: context.sid },
                );
            }
            try {
                context.entry.term.focus();
            } catch (error) {
                return remoteDebugFailure(
                    'terminal_focus_failed',
                    error?.message || String(error || 'terminal focus failed'),
                    { sessionId: context.sid },
                );
            }
            return { sessionId: context.sid, focused: true };
        },
        async reconnectTerminal({ sessionId } = {}) {
            const gate = writeGate('reconnectTerminal', sessionId);
            if (gate) return gate;
            const context = remoteDebugCurrentSessionContext(app, { sessionId });
            if (context.error) return context.error;
            if (typeof app?.reconnectNow !== 'function') {
                return remoteDebugFailure(
                    'reconnect_unavailable',
                    'reconnectNow is unavailable on the bound page',
                    { sessionId: context.sid },
                );
            }
            try {
                app.reconnectNow();
            } catch (error) {
                return remoteDebugFailure(
                    'reconnect_failed',
                    error?.message || String(error || 'reconnect failed'),
                    { sessionId: context.sid },
                );
            }
            return {
                sessionId: context.sid,
                currentSessionId: app?.currentSessionId || null,
                triggered: true,
            };
        },
        async recoverTerminalSize({ sessionId } = {}) {
            const gate = writeGate('recoverTerminalSize', sessionId);
            if (gate) return gate;
            const context = remoteDebugCurrentSessionContext(app, { sessionId });
            if (context.error) return context.error;
            const readyError = remoteDebugEntryReadyForInput(context);
            if (readyError) return readyError;
            if (typeof app?.reassertTerminalSize !== 'function') {
                return remoteDebugFailure(
                    'recover_size_unavailable',
                    'reassertTerminalSize is unavailable on the bound page',
                    { sessionId: context.sid },
                );
            }
            const { entry } = context;
            const seen = entry.lastSeenPtySize;
            const cols = entry.term?.cols;
            const rows = entry.term?.rows;
            const hasMismatch = Number.isInteger(cols) && cols > 0
                && Number.isInteger(rows) && rows > 0
                && Number.isInteger(seen?.cols) && seen.cols > 0
                && Number.isInteger(seen?.rows) && seen.rows > 0
                && (cols !== seen.cols || rows !== seen.rows);
            if (!hasMismatch) {
                return remoteDebugFailure(
                    'terminal_size_not_mismatched',
                    'the page does not currently report a terminal size mismatch',
                    { sessionId: context.sid },
                );
            }
            if (entry.attachSnapshotResizeTarget
                || entry.attachSnapshotRefreshScheduled
                || entry.attachSnapshotRefreshInFlight) {
                return remoteDebugFailure(
                    'terminal_size_recovery_in_progress',
                    'terminal size recovery is already in progress',
                    { sessionId: context.sid },
                );
            }
            try {
                app.reassertTerminalSize();
            } catch (error) {
                return remoteDebugFailure(
                    'recover_size_failed',
                    error?.message || String(error || 'terminal size recovery failed'),
                    { sessionId: context.sid },
                );
            }
            return {
                sessionId: context.sid,
                currentSessionId: app?.currentSessionId || null,
                triggered: true,
                previousCols: seen.cols,
                previousRows: seen.rows,
                requestedCols: cols,
                requestedRows: rows,
            };
        },
        async traceNextSnapshotReplay({ sessionId, requestRefresh = true, refreshBytes = REMOTE_DEBUG_DEFAULT_REFRESH_BYTES } = {}) {
            if (requestRefresh !== false) {
                const gate = writeGate('traceNextSnapshotReplay', sessionId);
                if (gate) return gate;
            }
            const { sid, entry } = remoteDebugEntry(app, sessionId);
            if (!sid || !entry) {
                return {
                    sessionId: sid || null,
                    armed: false,
                    refreshRequested: false,
                    refreshSkippedReason: 'session not found',
                };
            }
            if (!entry.snapshotReplay || typeof entry.snapshotReplay.armTrace !== 'function') {
                return {
                    sessionId: sid,
                    armed: false,
                    refreshRequested: false,
                    refreshSkippedReason: 'snapshot replay trace unavailable',
                };
            }
            const armed = entry.snapshotReplay.armTrace({ requestedBy: 'remote-debug' }) || {};
            let refreshRequested = false;
            let refreshSkippedReason = '';
            if (requestRefresh !== false) {
                if (typeof app?._sendRefresh !== 'function') {
                    refreshSkippedReason = 'refresh helper unavailable';
                } else if (!entry.e2eReady) {
                    refreshSkippedReason = 'e2e not ready';
                } else if (!entry.ws || entry.ws.readyState !== websocketOpenCode()) {
                    refreshSkippedReason = 'terminal websocket not open';
                } else {
                    app._sendRefresh(sid, clampSnapshotTraceRefreshBytes(refreshBytes), entry.ws);
                    refreshRequested = true;
                }
            }
            return {
                sessionId: sid,
                armed: armed.armed === true,
                traceId: armed.traceId || null,
                state: armed.state || null,
                refreshRequested,
                refreshSkippedReason,
            };
        },
        async dumpSnapshotReplayTrace(args = {}) {
            const { sid, entry } = remoteDebugEntry(app, args?.sessionId);
            const selectors = pickTraceSelectors(args);
            const result = entry?.snapshotReplay?.dumpTraceProjected?.(selectors);
            return result || {
                sessionId: sid || null,
                state: 'missing',
                snapshotChunks: [],
                liveOutputChunks: [],
                outboundData: [],
                stages: [],
            };
        },
        async exportSnapshotReplayFixture(args = {}) {
            const { sid, entry } = remoteDebugEntry(app, args?.sessionId);
            const selectors = pickTraceSelectors(args);
            const projected = entry?.snapshotReplay?.dumpTraceProjected?.(selectors);
            return snapshotReplayTraceFixture({ app, sessionId: sid || null, projected });
        },
    };
}

export async function openNativeRemoteDebugTransport(invoke, ip, port, Channel) {
    const channel = new Channel();
    const socket = new EventTarget();
    const started = await invoke('remote_debug_direct_start', { ip, port, onEvent: channel });
    const code = started.code;
    let closed = false;
    channel.onmessage = (event) => {
        if (event.type === 'packet') {
            socket.dispatchEvent(new MessageEvent('message', { data: Uint8Array.from(event.bytes).buffer }));
        } else if (event.type === 'closed') {
            closed = true;
            socket.dispatchEvent(new Event('close'));
        }
    };
    let releasing;
    const release = () => {
        if (releasing) return releasing;
        if (closed) return Promise.resolve();
        closed = true;
        releasing = invoke('remote_debug_direct_stop', { code });
        return releasing;
    };
    socket.close = () => { void release().catch(() => {}); };
    let pendingSend = Promise.resolve();
    socket.send = (packet) => {
        const bytes = Array.from(packet instanceof ArrayBuffer ? new Uint8Array(packet) : packet);
        pendingSend = pendingSend.then(async () => {
            if (!closed) await invoke('remote_debug_direct_send', { code, bytes });
        }).catch(() => socket.dispatchEvent(new Event('error')));
    };
    window.addEventListener('pagehide', () => { void release().catch(() => {}); }, { once: true });
    return {
        ...started,
        release,
        async extend() {
            return { ttl_seconds: await invoke('remote_debug_direct_extend', { code }) };
        },
        connect() {
            setTimeout(() => { if (!closed) socket.dispatchEvent(new Event('open')); }, 0);
            return socket;
        },
    };
}

export async function startRemoteDebugPageSession({
    app,
    WebSocketCtor = WebSocket,
    cryptoApi = crypto,
    onStatus = () => {},
    maxConsecutiveFailures = REMOTE_DEBUG_MAX_CONSECUTIVE_FAILURES,
    allowWrite = false,
    direct = null,
    relay = null,
    writeSessionId = null,
} = {}) {
    if (!app || typeof app._fetch !== 'function' || typeof app._wsUrl !== 'function') {
        throw new Error('remote debug requires TerminalApp URL helpers');
    }
    const request = relay?.request || ((path, options) => app._fetch(path, options));
    const wsUrl = relay?.wsUrl || ((path, node) => app._wsUrl(path, node));
    const socketCtor = relay?.WebSocketCtor || WebSocketCtor;
    let created = direct;
    if (!created) {
        const resp = await request('/api/v1/terminal/remote-debug', { method: 'POST' });
        if (resp.status === 403) {
            throw new Error(app.t?.('remote_debug_relay_refused') || 'The selected server refused Remote Debug relay.');
        }
        if (!resp.ok) throw new Error('create remote debug session failed: HTTP ' + resp.status);
        created = await resp.json();
    }

    // The relay session exists server-side from here on and consumes the
    // per-user quota until its TTL. Every terminal path below (a throwing
    // crypto peer — crypto.subtle is undefined on insecure origins —, a
    // throwing WebSocket constructor, a shim without addEventListener, a
    // closed WS, Stop) releases it at once instead of leaking the quota
    // slot for the full TTL — retries used to stack leaked sessions into
    // HTTP 429. Returns the release request's promise (resolved when already
    // released) so the restart path can await it before creating the
    // replacement.
    let relaySessionReleased = false;
    const releaseRelaySession = () => {
        if (relaySessionReleased) return Promise.resolve();
        relaySessionReleased = true;
        try {
            // Multi-node (#197 §7): release must reach the creating node.
            // The credentials ride the body, never the request line (issue
            // #16 W2-03: the request line lands in access logs).
            if (direct) return Promise.resolve(direct.release()).catch(() => {});
            return Promise.resolve(request(
                (created.node_id ? '/n' + created.node_id : '')
                    + '/api/v1/terminal/remote-debug/release',
                {
                    method: 'POST',
                    headers: { 'Content-Type': 'application/json' },
                    body: JSON.stringify({ code: created.code, page_token: created.page_token }),
                },
            )).catch(() => {});
        } catch {
            return Promise.resolve();
        }
    };

    let authSecret;
    let peer;
    let writeEnabled;
    let capabilities;
    let handlers;
    let ws;
    try {
        authSecret = generateAuthSecret(cryptoApi);
        peer = await createRemoteDebugCryptoPeer({
            code: authSecret,
            role: 'page',
            cryptoApi,
        });
        writeEnabled = allowWrite === true;
        capabilities = Object.freeze({ write: writeEnabled });
        handlers = buildRemoteDebugCommandHandlers({ app, allowWrite: writeEnabled, writeSessionId });
        // The credentials — relay code and page token — ride the subprotocol,
        // never the request line: the request line lands in access logs, and
        // the two are all it takes to attach as the page (issue #16 W2-03).
        // The 101 settles on "omt"; the server never echoes the entry back.
        const wsPath = '/ws/remote-debug/page';
        // Multi-node (#197 §7, review P1-4): the remote-debug hub is per-process
        // memory — BOTH legs (page WS + extend) must go to the creating node.
        ws = direct ? direct.connect() : new socketCtor(wsUrl(wsPath, created.node_id || null), [
            'omt', 'omt-rd-page.' + created.code + '.' + created.page_token,
        ]);
        ws.binaryType = 'arraybuffer';
    } catch (e) {
        // The WS may have been constructed before the throw — close it so a
        // shim's native socket and Tauri listeners do not dangle until TTL.
        if (ws) { try { ws.close(); } catch {} }
        releaseRelaySession();
        throw e;
    }
    const addWsEventListener = (type, handler) => {
        try {
            ws.addEventListener(type, handler);
        } catch (e) {
            try { ws.close(); } catch {}
            releaseRelaySession();
            throw e;
        }
    };

    let established = false;
    let keyEstablished = false;
    let closed = false;
    let connectionState = 'connecting';
    let failureCount = 0;
    const failureLimit = Math.max(1, Math.floor(
        Number.isFinite(maxConsecutiveFailures)
            ? maxConsecutiveFailures
            : REMOTE_DEBUG_MAX_CONSECUTIVE_FAILURES,
    ));

    const sendJson = (value) => {
        ws.send(textEncoder().encode(JSON.stringify(value)));
    };
    const sendEncrypted = async (value) => {
        ws.send(await peer.encryptJson(value));
    };
    const resetFailures = () => {
        failureCount = 0;
    };
    const recordFailure = () => {
        if (closed) return false;
        failureCount += 1;
        if (failureCount < failureLimit) {
            connectionState = 'error';
            onStatus('error');
            return false;
        }
        closed = true;
        connectionState = 'blocked';
        onStatus('blocked');
        try { ws.close(); } catch {}
        return true;
    };

    addWsEventListener('open', () => {
        if (closed) return;
        connectionState = 'connected';
        onStatus('connected');
        sendJson({
            kind: 'hello',
            role: 'page',
            pub: bytesToBase64(peer.publicKeyBytes),
        });
    });

    addWsEventListener('message', (event) => {
        if (closed) return;
        (async () => {
            const bytes = event.data instanceof ArrayBuffer
                ? new Uint8Array(event.data)
                : event.data instanceof Blob
                    ? new Uint8Array(await event.data.arrayBuffer())
                    : textEncoder().encode(String(event.data || ''));
            if (closed) return;
            let msg = null;
            try { msg = JSON.parse(textDecoder().decode(bytes)); } catch {}
            if (msg?.kind === 'hello' && msg.role === 'operator' && msg.pub) {
                const operatorPublicKeyBytes = base64ToBytes(msg.pub);
                sendJson({
                    kind: 'hello',
                    role: 'page',
                    pub: bytesToBase64(peer.publicKeyBytes),
                });
                await peer.establish(operatorPublicKeyBytes, {
                    pagePublicKeyBytes: peer.publicKeyBytes,
                    operatorPublicKeyBytes,
                });
                if (closed) return;
                keyEstablished = true;
                established = false;
                connectionState = 'connected';
                onStatus('connected');
                return;
            }
            if (!keyEstablished) {
                throw new Error('invalid remote debug operator hello');
            }

            const command = await peer.decryptJson(bytes);
            if (closed) return;
            if (!established) {
                if (command?.type !== 'operatorProof') {
                    throw new Error('invalid remote debug operator proof');
                }
                resetFailures();
                established = true;
                connectionState = 'ready';
                onStatus('ready');
                await sendEncrypted({ type: 'ready', capabilities });
                return;
            }
            resetFailures();
            const id = command.id || null;
            try {
                const fn = handlers[command.command];
                if (typeof fn !== 'function') {
                    await sendEncrypted({
                        id,
                        ok: false,
                        error: {
                            code: 'command_not_allowed',
                            message: 'remote debug command not allowed',
                        },
                    });
                    return;
                }
                const result = await fn(command.args || {});
                if (result?.ok === false && result.error) {
                    await sendEncrypted({ id, ok: false, error: result.error });
                } else {
                    await sendEncrypted({ id, ok: true, result });
                }
            } catch (e) {
                await sendEncrypted({
                    id,
                    ok: false,
                    error: {
                        code: e?.code || 'remote_debug_command_failed',
                        message: e?.message || String(e),
                    },
                });
            }
        })().catch((e) => {
            const blocked = recordFailure();
            try { console.warn('remote debug page session:', e); } catch {}
            if (blocked) {
                try { console.warn('remote debug page session stopped after repeated failures'); } catch {}
            }
        });
    });

    addWsEventListener('error', () => {
        if (closed) return;
        connectionState = 'error';
        onStatus('error');
    });
    addWsEventListener('close', () => {
        handlers.stopTerminalInteractionTrace?.();
        closed = true;
        releaseRelaySession();
        if (connectionState !== 'blocked') {
            connectionState = 'closed';
            onStatus('closed');
        }
    });

    return {
        // Multi-node (#197 §7): the DISPLAYED code carries the @n<id> tag so
        // the operator connects via the owning node's sub-path; the raw
        // relay code (untagged) stays the credential for API/WS routes.
        code: created.code + '-' + authSecret
            + (created.node_id ? '@n' + created.node_id : ''),
        relayCode: created.code,
        address: direct?.address || relay?.address || null,
        get allowWrite() { return writeEnabled; },
        capabilities,
        ttlSeconds: created.ttl_seconds,
        expiresAtMs: Date.now() + (created.ttl_seconds * 1000),
        async extend() {
            if (direct) {
                const extended = await direct.extend();
                this.ttlSeconds = extended.ttl_seconds;
                this.expiresAtMs = Date.now() + this.ttlSeconds * 1000;
                return { ttlSeconds: this.ttlSeconds, expiresAtMs: this.expiresAtMs };
            }
            const extendResp = await request(
                // Multi-node: extend must reach the creating node (#197 §7).
                // The credentials ride the body (issue #16 W2-03).
                (created.node_id ? '/n' + created.node_id : '')
                    + '/api/v1/terminal/remote-debug/extend',
                {
                    method: 'POST',
                    headers: { 'Content-Type': 'application/json' },
                    body: JSON.stringify({ code: created.code, page_token: created.page_token }),
                },
            );
            if (!extendResp.ok) throw new Error('extend remote debug session failed: HTTP ' + extendResp.status);
            const extended = await extendResp.json();
            this.ttlSeconds = extended.ttl_seconds;
            this.expiresAtMs = Date.now() + (extended.ttl_seconds * 1000);
            return { ttlSeconds: this.ttlSeconds, expiresAtMs: this.expiresAtMs };
        },
        close() {
            handlers.stopTerminalInteractionTrace?.();
            closed = true;
            connectionState = 'closed';
            try { ws.close(); } catch {}
        },
        // Stop path: also free the server-side relay session now. The ws
        // close event releases too; releaseRelaySession is idempotent.
        // Returns the DELETE promise so a restart can await the slot
        // freeing before creating the replacement.
        release() {
            this.close();
            return releaseRelaySession();
        },
        get established() { return established; },
        get closed() { return closed; },
        get connectionState() { return connectionState; },
        get failureCount() { return failureCount; },
    };
}
