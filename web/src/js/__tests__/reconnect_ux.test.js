import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { fragmentClass, readSource } from './helpers/source.js';
import { terminal } from './helpers/terminal.js';

const sessions = fragmentClass(readSource('js/sessions.js')).prototype;

describe('reconnect UX — behavioural coverage', () => {
    let fakeApp;
    let attachLog;
    let overlay;
    let title;
    let body;
    let advice;
    let headerReconnectBtn;

    beforeEach(() => {
        vi.useFakeTimers();
        attachLog = [];
        title = { textContent: '' };
        body = { textContent: '' };
        advice = { textContent: '' };
        headerReconnectBtn = { style: { display: '' } };
        overlay = {
            style: { display: 'none' },
            dataset: {},
            querySelector(selector) {
                if (selector === '.overlay-title') return title;
                if (selector === '.overlay-body') return body;
                if (selector === '.overlay-advice') return advice;
                return null;
            },
        };

        fakeApp = {
            currentSessionId: 'sid-1',
            connected: false,
            terminals: {
                'sid-1': { ws: null, reconnectTimer: null, reconnectAttempt: 0, el: { style: { display: 'none' } } },
                'sid-2': { ws: null, reconnectTimer: null, reconnectAttempt: 0, el: { style: { display: 'none' } } },
            },
            sessions: [{ id: 'sid-1', status: 'running', name: 'Session 1' }],
            isMobile: false,
            isNarrowViewport: () => false,
            sidebarCollapsed: true,
            _frozen: false,
            _frozenBuffer: [],
            _fileViewMode: 'view',
            _currentFileItems: {},
            cryptoReady: true,
            _attachSession(sid) { attachLog.push(sid); },
            _terminalT(key) {
                const copy = {
                    overlay_reconnect_retrying_title: 'Reconnect in progress',
                    overlay_reconnect_retrying_body: 'The first automatic reconnect already failed, and the browser is retrying in the background.',
                    overlay_reconnect_retrying_advice: 'Reconnect now to bypass the backoff, or wait for the next automatic retry.',
                    connected: 'Connected',
                    disconnected: 'Disconnected',
                };
                return copy[key] || key;
            },
            _emitCdpEvent() {},
            _setOverlayCopy: terminal._setOverlayCopy,
            _overlayCopyState: terminal._overlayCopyState,
            _showOverlayState: terminal._showOverlayState,
            _showReconnectPrompt: terminal._showReconnectPrompt,
            _persistDeadSessionState: terminal._persistDeadSessionState,
            _hideOverlay: vi.fn(() => {}),
            _stallRecoverWs: terminal._stallRecoverWs,
            _updateHeaderReconnectBtn: terminal._updateHeaderReconnectBtn,
            _beginSessionLoading() {},
            _startReconnectAttempt: terminal._startReconnectAttempt,
            _resetUserWaitGeneration: terminal._resetUserWaitGeneration,
            _scheduleReconnect: terminal._scheduleReconnect,
            _isCurrentReconnectAttempt: terminal._isCurrentReconnectAttempt,
            _shouldIgnoreReconnectOwnedEvent: terminal._shouldIgnoreReconnectOwnedEvent,
            _clearReconnectAttemptTimers: terminal._clearReconnectAttemptTimers,
            _abortReconnectAttempt: terminal._abortReconnectAttempt,
            _handleTerminalWsClosed: terminal._handleTerminalWsClosed,
            _showSessionLoadingForReconnectAttempt: terminal._showSessionLoadingForReconnectAttempt,
            _processTerminalMessage: terminal._processTerminalMessage,
            _focusTerminalAfterConnect: terminal._focusTerminalAfterConnect,
            reconnectNow: terminal.reconnectNow,
            reconnect: terminal.reconnect,
            connectTerminal: terminal.connectTerminal,
            fetchSessions: sessions.fetchSessions,
            _showDeadSessionOverlay: vi.fn((sessionId, entry, session) => {
                overlay.dataset.mode = 'ended';
                title.textContent = (session?.status === 'error' || entry?.deadSessionKind === 'error') ? 'Session error' : 'Session ended';
                body.textContent = entry?.terminalErrorReason || session?.status || '';
                return true;
            }),
            api: vi.fn(async function() { return this.sessions; }),
            _seedSessionSignedNames: vi.fn(async () => {}),
            _pruneClosedSessionTerminals: vi.fn(() => {}),
            renderSessionList() {},
            _syncPrefsFromServer() {},
            _syncCurrentSessionDisplayName() {},
            _updateAutoScrollIndicator() {},
            _updateInputboxVisibility() {},
            _saveInputboxState() {},
            _restoreInputboxState() {},
            _shouldShowSessionLoading() { return false; },
            _syncSessionLoadingVisibility() { return false; },
            _resetSessionLoading() {},
            _e2eCleanup() {},
            _deactivateFilesInstance() {},
            _saveInputboxDraft() {},
            _restoreInputboxDraft() {},
            _logObserverDiagnostic() {},
            _updateFreezeUI() {},
            _getOrCreateTerminal(sessionId) {
                const entry = this.terminals[sessionId] || (this.terminals[sessionId] = {});
                entry.ws ??= null;
                entry.term ??= { focus() {}, cols: 80, rows: 24 };
                entry.fitAddon ??= {};
                entry.el ??= { style: { display: 'none' } };
                return entry;
            },
            _getFilesInstance() { return null; },
            switchView() {},
            _requestTerminalFit() {},
            setSessionLabel() {},
            _openSessionWS: vi.fn(),
            setConnected(val) { this.connected = val; },
            _detachSession: vi.fn(),
        };
        globalThis.document = {
            querySelector() { return null; },
            title: 'existing',
            getElementById(id) {
                if (id === 'disconnectedOverlay') return overlay;
                if (id === 'headerReconnectBtn') return headerReconnectBtn;
                if (id === 'terminal' || id === 'terminalPlaceholder') return { style: { display: 'none' } };
                return null;
            },
        };
    });

    afterEach(() => {
        vi.useRealTimers();
    });

    it('background session keeps rescheduling past attempt 3 (always-on)', () => {
        const entry = fakeApp.terminals['sid-2'];
        fakeApp.currentSessionId = 'sid-1';

        for (let i = 0; i < 10; i++) {
            fakeApp._scheduleReconnect('sid-2');
            expect(entry.reconnectTimer).not.toBeNull();
            clearTimeout(entry.reconnectTimer);
            entry.reconnectTimer = null;
        }

        expect(entry.reconnectAttempt).toBe(10);
    });

    it('reconnect loading overlay waits for the configured popup delay before showing', () => {
        const entry = fakeApp.terminals['sid-1'];
        fakeApp._readTerminalAdvancedSettings = vi.fn(() => ({
            renderFlushMs: 5,
            reconnectOverlayGraceMs: 1000,
        }));
        entry.reconnectAttemptActive = true;
        entry.reconnectAttemptId = 4;
        entry.sessionLoading = { timedOut: false };

        fakeApp._showSessionLoadingForReconnectAttempt('sid-1', entry, 4);

        vi.advanceTimersByTime(999);
        expect(overlay.style.display).toBe('none');
        vi.advanceTimersByTime(1);
        expect(overlay.style.display).toBe('flex');
    });

    it('successful auto-reconnect clears a stale reconnect prompt overlay', () => {
        const entry = {
            reconnectAttempt: 2,
            reconnectAttemptActive: true,
            reconnectAttemptId: 7,
            reconnectOverlayGraceElapsed: true,
            sessionLoading: {
                active: true,
                timedOut: false,
                timeoutTimer: null,
            },
            ws: { readyState: 1 },
            wsConfirmed: true,
            e2eReady: true,
            e2eStatus: 'encrypted',
            snapshotReplay: { phase: 'live' },
            attachSnapshotRefreshInFlight: false,
            attachSnapshotRefreshScheduled: false,
            attachSnapshotRefreshFollowupPending: false,
            needsResizeOnShow: false,
            ended: false,
        };

        overlay.style.display = 'flex';
        overlay.dataset.mode = 'reconnect-prompt';

        const previousWebSocket = globalThis.WebSocket;
        globalThis.WebSocket = { OPEN: 1, CONNECTING: 0 };

        try {
            const app = {
                currentSessionId: 'sid-1',
                terminals: { 'sid-1': entry },
                _clearReconnectAttemptTimers: terminal._clearReconnectAttemptTimers,
                _finishReconnectAttempt: terminal._finishReconnectAttempt,
                _hideOverlay: terminal._hideOverlay,
                _maybeCompleteReconnectAttempt: terminal._maybeCompleteReconnectAttempt,
                _resetSessionLoading: terminal._resetSessionLoading,
                _shouldShowSessionLoading: terminal._shouldShowSessionLoading,
            };

            expect(terminal._syncSessionLoadingVisibility.call(app, 'sid-1', entry)).toBe(false);
            expect(entry.reconnectAttemptActive).toBe(false);
            expect(entry.reconnectAttempt).toBe(0);
            expect(overlay.style.display).toBe('none');
            expect(Object.hasOwn(overlay.dataset, 'mode')).toBe(false);
        } finally {
            globalThis.WebSocket = previousWebSocket;
        }
    });

    it('reconnectNow() clears timer, resets attempt, re-enables auto, and reattaches', () => {
        const entry = fakeApp.terminals['sid-1'];
        entry.reconnectAttempt = 5;
        entry.reconnectTimer = setTimeout(() => { throw new Error('should have been cleared'); }, 5000);

        fakeApp.reconnectNow();

        expect(entry.reconnectAttempt).toBe(0);
        expect(entry.reconnectTimer).toBeNull();
        expect(attachLog).toEqual(['sid-1']);
        vi.advanceTimersByTime(10000);
    });

    it('_startReconnectAttempt marks the session for one post-reconnect fit-triggered snapshot refresh', () => {
        const entry = fakeApp.terminals['sid-1'];
        entry.fitReplayRefreshPending = false;

        fakeApp._startReconnectAttempt('sid-1', entry);

        expect(entry.fitReplayRefreshPending).toBe(true);
    });

    it('keeps inputbox focus on connect and restores terminal focus otherwise', () => {
        const term = { focus: vi.fn() };
        document.activeElement = { id: 'oiTextarea' };
        fakeApp._focusTerminalAfterConnect(term);
        expect(term.focus).not.toHaveBeenCalled();

        document.activeElement = { id: 'terminalArea' };
        fakeApp._focusTerminalAfterConnect(term);
        expect(term.focus).toHaveBeenCalledOnce();
    });

    it('re-showing a live terminal flushes deferred fit without forcing a synthetic resize pair', () => {
        const previousWebSocket = globalThis.WebSocket;
        globalThis.WebSocket = { OPEN: 1, CONNECTING: 0 };
        try {
            const entry = fakeApp._getOrCreateTerminal('sid-1');
            fakeApp.currentSessionId = 'sid-2';
            entry.ws = { readyState: 1 };
            entry.wsConfirmed = true;
            entry.needsResizeOnShow = true;
            entry.term = {
                cols: 132,
                rows: 41,
                focus: vi.fn(),
            };
            entry.scheduler = {
                flush: vi.fn(),
            };
            fakeApp._sendResize = vi.fn(() => true);
            fakeApp._requestTerminalFit = vi.fn();
            fakeApp._showDeadSessionOverlay = vi.fn(() => false);

            fakeApp.connectTerminal('sid-1');

            expect(entry.scheduler.flush).toHaveBeenCalledWith({ forceResize: false, allowPtySteal: true });
            expect(fakeApp._sendResize).not.toHaveBeenCalled();
            expect(entry.term.focus).toHaveBeenCalled();
        } finally {
            globalThis.WebSocket = previousWebSocket;
        }
    });

    it('reusing a live terminal requests fit without sending an immediate resize', () => {
        const previousWebSocket = globalThis.WebSocket;
        globalThis.WebSocket = { OPEN: 1, CONNECTING: 0 };
        try {
            const entry = fakeApp._getOrCreateTerminal('sid-1');
            fakeApp.currentSessionId = 'sid-2';
            entry.ws = { readyState: 1 };
            entry.wsConfirmed = true;
            entry.needsResizeOnShow = false;
            entry.term = {
                cols: 132,
                rows: 41,
                focus: vi.fn(),
            };
            entry.scheduler = {
                flush: vi.fn(),
            };
            fakeApp._requestTerminalFit = vi.fn();
            fakeApp.sendResize = vi.fn(() => true);
            fakeApp._showDeadSessionOverlay = vi.fn(() => false);

            fakeApp.connectTerminal('sid-1');

            expect(fakeApp._requestTerminalFit).toHaveBeenCalledWith('sid-1', 'session-reuse');
            expect(fakeApp.sendResize).not.toHaveBeenCalled();
            expect(entry.scheduler.flush).not.toHaveBeenCalled();
            expect(entry.term.focus).toHaveBeenCalled();
        } finally {
            globalThis.WebSocket = previousWebSocket;
        }
    });

    it('reconnectNow() aborts an in-flight reconnect attempt before starting a fresh one', () => {
        const entry = fakeApp.terminals['sid-1'];
        const ws = {
            onmessage() {},
            onclose() {},
            close: vi.fn(),
        };
        entry.ws = ws;
        entry.reconnectAttempt = 3;
        entry.reconnectAttemptActive = true;
        entry.reconnectAttemptId = 9;
        entry.reconnectAttemptTimeoutTimer = setTimeout(() => { throw new Error('should have been cleared'); }, 5000);
        entry.reconnectOverlayDelayTimer = setTimeout(() => { throw new Error('should have been cleared'); }, 5000);
        entry.sessionLoading = {
            active: true,
            lines: ['Opening browser WebSocket'],
            lastMessage: 'Opening browser WebSocket',
            timedOut: false,
            timeoutTimer: null,
        };

        fakeApp.reconnectNow();

        expect(ws.close).toHaveBeenCalledTimes(1);
        expect(entry.ws).toBeNull();
        expect(entry.reconnectAttempt).toBe(0);
        expect(entry.reconnectAttemptActive).toBe(true);
        expect(entry.reconnectAttemptId).toBe(1);
        expect(entry.reconnectOverlayDelayTimer).not.toBeNull();
        expect(attachLog).toEqual(['sid-1']);
        vi.advanceTimersByTime(10000);
    });

    it('_shouldIgnoreReconnectOwnedEvent only rejects stale callbacks for an active reconnect owner', () => {
        const entry = fakeApp.terminals['sid-1'];
        entry.reconnectAttemptActive = true;
        entry.reconnectAttemptId = 9;

        expect(fakeApp._shouldIgnoreReconnectOwnedEvent(null, 9)).toBe(false);
        expect(fakeApp._shouldIgnoreReconnectOwnedEvent(entry, null)).toBe(false);
        expect(fakeApp._shouldIgnoreReconnectOwnedEvent(entry, 9)).toBe(false);
        expect(fakeApp._shouldIgnoreReconnectOwnedEvent(entry, 8)).toBe(true);

        entry.reconnectAttemptActive = false;
        expect(fakeApp._shouldIgnoreReconnectOwnedEvent(entry, 8)).toBe(false);
    });

    it('closed live ws still schedules reconnect after reconnect attempt ownership is cleared', () => {
        const entry = fakeApp.terminals['sid-1'];
        const ws = {
            readyState: 3,
            onmessage() {},
            onclose() {},
            close: vi.fn(),
        };
        entry.ws = ws;
        entry.wsConfirmed = true;
        entry.reconnectAttempt = 0;
        entry.reconnectAttemptActive = false;
        entry.reconnectAttemptId = null;

        const handled = fakeApp._handleTerminalWsClosed('sid-1', entry, ws, 7);

        expect(handled).toBe(true);
        expect(entry.ws).toBeNull();
        expect(entry.wsConfirmed).toBe(false);
        expect(entry.reconnectAttempt).toBe(1);
        expect(entry.reconnectTimer).not.toBeNull();
        vi.advanceTimersByTime(200);
        expect(attachLog).toEqual(['sid-1']);
    });

    it('socket close preserves incomplete attach recovery without stale blocking flags', () => {
        const entry = fakeApp.terminals['sid-1'];
        const ws = { readyState: 3 };
        entry.ws = ws;
        entry.attachSnapshotRefreshInFlight = true;
        entry.attachSnapshotRefreshScheduled = false;
        entry.attachSnapshotRefreshFollowupPending = true;
        entry.attachSnapshotResizeTarget = { cols: 153, rows: 46, ws };

        fakeApp._handleTerminalWsClosed('sid-1', entry, ws, null);

        expect(entry.attachSnapshotRecoveryNeeded).toBe(true);
        expect(entry.attachSnapshotRefreshInFlight).toBe(false);
        expect(entry.attachSnapshotRefreshScheduled).toBe(false);
        expect(entry.attachSnapshotRefreshFollowupPending).toBe(false);
        expect(entry.attachSnapshotResizeTarget).toBeNull();
    });

    it('socket close preserves recovery when a requested resize was never confirmed', () => {
        const entry = fakeApp.terminals['sid-1'];
        const ws = { readyState: 3 };
        entry.ws = ws;
        entry.scheduler = { hasUnconfirmedPtyGeometry: vi.fn(() => true) };

        fakeApp._handleTerminalWsClosed('sid-1', entry, ws, null);

        expect(entry.scheduler.hasUnconfirmedPtyGeometry).toHaveBeenCalledOnce();
        expect(entry.attachSnapshotRecoveryNeeded).toBe(true);
    });

    it('_scheduleReconnect() ignores legacy autoReconnectDisabled state and keeps retrying', () => {
        const entry = fakeApp.terminals['sid-1'];
        entry.autoReconnectDisabled = true;

        fakeApp._scheduleReconnect('sid-1');

        expect(entry.reconnectAttempt).toBe(1);
        expect(entry.reconnectTimer).not.toBeNull();
        vi.advanceTimersByTime(200);
        expect(attachLog).toEqual(['sid-1']);
    });

    it('stall recovery schedules reconnect even if browser never fires ws.onclose after close()', () => {
        const entry = fakeApp.terminals['sid-1'];
        const ws = {
            readyState: 1,
            onmessage() {},
            onclose() {},
            close: vi.fn(() => {
                ws.readyState = 3;
            }),
        };
        entry.ws = ws;

        fakeApp._stallRecoverWs('sid-1');
        vi.runOnlyPendingTimers();

        expect(ws.close).toHaveBeenCalledTimes(1);
        expect(entry.ws).toBeNull();
        expect(entry.reconnectAttempt).toBe(1);
        expect(entry.reconnectTimer).not.toBeNull();

        vi.advanceTimersByTime(200);
        expect(attachLog).toEqual(['sid-1']);
    });

    it('stall recovery still recovers when close() never reaches CLOSED (wedged transport shim)', () => {
        // Regression: a transport shim (TauriWebSocket) whose close() cannot
        // complete stays CONNECTING/OPEN forever. The old guard required
        // readyState === CLOSED before handling the close, so the session
        // sat in detached state with no reconnect ever scheduled. The
        // recovery must proceed once the shim's handlers are nulled — a
        // bounded reconnect cycle beats a permanent wedge.
        const entry = fakeApp.terminals['sid-1'];
        const ws = {
            readyState: 1,
            onmessage() {},
            onclose() {},
            close: vi.fn(() => {
                // Wedged: readyState never changes.
            }),
        };
        entry.ws = ws;

        fakeApp._stallRecoverWs('sid-1');
        vi.runOnlyPendingTimers();

        expect(ws.close).toHaveBeenCalledTimes(1);
        expect(ws.onmessage).toBeNull();
        expect(entry.ws).toBeNull();
        expect(entry.reconnectAttempt).toBe(1);
        expect(entry.reconnectTimer).not.toBeNull();

        vi.advanceTimersByTime(200);
        expect(attachLog).toEqual(['sid-1']);
    });

    it('_abortReconnectAttempt nulls ws.onopen so a late open cannot resurrect an aborted socket', () => {
        const entry = fakeApp.terminals['sid-1'];
        const ws = {
            readyState: 0,
            onopen() {},
            onmessage() {},
            onclose() {},
            close: vi.fn(),
        };
        entry.ws = ws;
        entry.reconnectAttemptActive = true;
        entry.reconnectAttemptId = 3;

        const handled = fakeApp._abortReconnectAttempt('sid-1', entry, 3);

        expect(handled).toBe(true);
        expect(ws.onopen).toBeNull();
        expect(ws.onmessage).toBeNull();
        expect(ws.onclose).toBeNull();
        expect(ws.close).toHaveBeenCalledTimes(1);
        expect(entry.ws).toBeNull();
    });

    it('_abortReconnectAttempt stops the retry loop for an E2E-rejected session', () => {
        // Regression: a rejected E2E handshake is user-actionable (the
        // rejection overlay owns recovery); retrying in the background can
        // never succeed because the device will reject again. The abort must
        // not schedule another reconnect.
        const entry = fakeApp.terminals['sid-1'];
        entry.e2eStatus = 'rejected';
        entry.reconnectAttempt = 4;
        entry.reconnectAttemptActive = true;
        entry.reconnectAttemptId = 9;

        const handled = fakeApp._abortReconnectAttempt('sid-1', entry, 9);

        expect(handled).toBe(true);
        expect(entry.reconnectTimer).toBeNull();
        expect(entry.reconnectAttempt).toBe(0);
        expect(entry.reconnectAttemptActive).toBe(false);
        vi.advanceTimersByTime(60000);
        expect(attachLog).toEqual([]);
    });

    it('ws close after a successful reconnect still schedules a fresh reconnect', () => {
        const openSessionWS = terminal._openSessionWS;
        const entry = fakeApp.terminals['sid-1'];
        const scheduled = [];
        const ws = {
            readyState: 0,
            binaryType: null,
            close: vi.fn(() => {}),
            onopen: null,
            onmessage: null,
            onclose: null,
            onerror: null,
        };

        entry.term = { focus() {} };
        entry.el = { style: { display: 'block' }, offsetHeight: 1 };
        entry.scheduler = { flush: vi.fn() };
        entry.reconnectAttemptActive = true;
        entry.reconnectAttemptId = 7;
        entry.reconnectAttempt = 1;
        entry.sessionLoading = { active: true };

        fakeApp._writeTracked = vi.fn();
        fakeApp._requestTerminalFit = vi.fn();
        fakeApp._appendSessionLoadingStep = vi.fn();
        fakeApp._wsUrl = vi.fn((path) => `ws://example.test${path}`);
        fakeApp._wsProtocols = vi.fn(() => undefined);
        fakeApp._syncSessionLoadingVisibility = vi.fn(() => false);
        fakeApp._e2eTryReconnect = vi.fn(async () => true);
        fakeApp._e2eStartAuth = vi.fn(async () => {});
        fakeApp._sendObserverHello = vi.fn();
        fakeApp._scheduleReconnect = vi.fn((sid) => {
            scheduled.push(sid);
        });
        globalThis.window = {
            __omtNewWebSocket: vi.fn(() => ws),
        };

        openSessionWS.call(fakeApp, 'sid-1');
        ws.readyState = 1;
        ws.onopen();

        entry.reconnectAttemptActive = false;
        entry.reconnectAttempt = 0;
        entry.reconnectAttemptId = null;

        ws.onclose();

        expect(entry.ws).toBeNull();
        expect(entry.wsConfirmed).toBe(false);
        expect(fakeApp._scheduleReconnect).toHaveBeenCalledWith('sid-1');
        expect(scheduled).toEqual(['sid-1']);
    });

    it('stale reconnect-owned ws events stay ignored while a newer attempt is active', () => {
        const openSessionWS = terminal._openSessionWS;
        const entry = fakeApp.terminals['sid-1'];
        const ws = {
            readyState: 0,
            binaryType: null,
            close: vi.fn(() => {}),
            onopen: null,
            onmessage: null,
            onclose: null,
            onerror: null,
        };

        entry.term = { focus() {} };
        entry.el = { style: { display: 'block' }, offsetHeight: 1 };
        entry.scheduler = { flush: vi.fn() };
        entry.reconnectAttemptActive = true;
        entry.reconnectAttemptId = 7;
        entry.reconnectAttempt = 1;
        entry.sessionLoading = { active: true };

        fakeApp._writeTracked = vi.fn();
        fakeApp._requestTerminalFit = vi.fn();
        fakeApp._appendSessionLoadingStep = vi.fn();
        fakeApp._wsUrl = vi.fn((path) => `ws://example.test${path}`);
        fakeApp._wsProtocols = vi.fn(() => undefined);
        fakeApp._syncSessionLoadingVisibility = vi.fn(() => false);
        fakeApp._e2eTryReconnect = vi.fn(async () => true);
        fakeApp._e2eStartAuth = vi.fn(async () => {});
        fakeApp._sendObserverHello = vi.fn();
        fakeApp._scheduleReconnect = vi.fn();
        globalThis.window = {
            __omtNewWebSocket: vi.fn(() => ws),
        };

        openSessionWS.call(fakeApp, 'sid-1');
        ws.readyState = 1;
        ws.onopen();

        entry.reconnectAttemptActive = true;
        entry.reconnectAttemptId = 8;

        ws.onclose();

        expect(entry.ws).toBe(ws);
        expect(fakeApp._scheduleReconnect).not.toHaveBeenCalled();
    });

    it('fetchSessions() persists refresh-only dead state onto background terminal entries and clears pending reconnect timers', async () => {
        fakeApp.currentSessionId = 'sid-1';
        fakeApp.connected = false;
        fakeApp.sessions = [
            { id: 'sid-1', status: 'running', name: 'Session 1' },
            { id: 'sid-2', status: 'running', name: 'Session 2' },
        ];
        const bgEntry = fakeApp.terminals['sid-2'];
        bgEntry.reconnectTimer = setTimeout(() => { throw new Error('should have been cleared'); }, 5000);
        fakeApp.api = vi.fn(async () => [
            { id: 'sid-1', status: 'running', name: 'Session 1' },
            { id: 'sid-2', status: 'error', name: 'Broken Background Session' },
        ]);

        expect(await fakeApp.fetchSessions()).toBe(true);

        expect(bgEntry.ended).toBe(true);
        expect(bgEntry.deadSessionKind).toBe('error');
        expect(bgEntry.terminalErrorReason).toBe('error');
        expect(bgEntry.reconnectTimer).toBeNull();
        vi.advanceTimersByTime(10000);
        expect(attachLog).toEqual([]);
    });

    it('device_reconnected waits for the refreshed session list before reattaching a background session', async () => {
        const bgEntry = fakeApp.terminals['sid-2'];
        fakeApp.currentSessionId = 'sid-1';
        fakeApp.sessions = [
            { id: 'sid-1', status: 'running', name: 'Session 1' },
            { id: 'sid-2', status: 'running', name: 'Session 2' },
        ];
        bgEntry.term = { focus() {} };
        bgEntry.reconnectTimer = setTimeout(() => { throw new Error('should have been cleared'); }, 5000);
        fakeApp.api = vi.fn(async () => [
            { id: 'sid-1', status: 'running', name: 'Session 1' },
            { id: 'sid-2', status: 'error', name: 'Broken Background Session' },
        ]);
        fakeApp._detachSession = vi.fn(() => {});

        fakeApp._processTerminalMessage('sid-2', { type: 'device_reconnected' }, bgEntry);
        await Promise.resolve();
        await Promise.resolve();
        await Promise.resolve();

        expect(bgEntry.ended).toBe(true);
        expect(bgEntry.deadSessionKind).toBe('error');
        expect(bgEntry.reconnectTimer).toBeNull();
        expect(fakeApp._detachSession).not.toHaveBeenCalled();
        expect(attachLog).toEqual([]);
        vi.advanceTimersByTime(10000);
    });

    it('device_reconnected re-checks current-session ownership before touching the shared overlay', async () => {
        const entry = fakeApp.terminals['sid-2'];
        let resolveSessions;

        fakeApp.currentSessionId = 'sid-2';
        fakeApp.sessions = [
            { id: 'sid-1', status: 'running', name: 'Session 1' },
            { id: 'sid-2', status: 'running', name: 'Session 2' },
        ];
        entry.term = { focus() {} };
        fakeApp._detachSession = vi.fn(() => {});
        fakeApp._syncSessionLoadingVisibility = vi.fn(() => false);
        fakeApp.api = vi.fn(() => new Promise((resolve) => {
            resolveSessions = resolve;
        }));

        fakeApp._processTerminalMessage('sid-2', { type: 'device_reconnected' }, entry);
        fakeApp.currentSessionId = 'sid-1';
        resolveSessions([
            { id: 'sid-1', status: 'running', name: 'Session 1' },
            { id: 'sid-2', status: 'running', name: 'Session 2' },
        ]);
        await Promise.resolve();
        await Promise.resolve();
        await Promise.resolve();
        await Promise.resolve();

        expect(fakeApp._detachSession).toHaveBeenCalledWith('sid-2');
        expect(attachLog).toEqual(['sid-2']);
        expect(fakeApp._hideOverlay).not.toHaveBeenCalled();
    });

    it('device_reconnected reattaches the live current session after refresh confirms it is still running', async () => {
        const entry = fakeApp.terminals['sid-2'];

        fakeApp.currentSessionId = 'sid-2';
        fakeApp.sessions = [
            { id: 'sid-1', status: 'running', name: 'Session 1' },
            { id: 'sid-2', status: 'running', name: 'Session 2' },
        ];
        entry.term = { focus() {} };
        fakeApp._detachSession = vi.fn(() => {});
        fakeApp._syncSessionLoadingVisibility = vi.fn(() => false);
        fakeApp.api = vi.fn(async () => [
            { id: 'sid-1', status: 'running', name: 'Session 1' },
            { id: 'sid-2', status: 'running', name: 'Session 2' },
        ]);

        fakeApp._processTerminalMessage('sid-2', { type: 'device_reconnected' }, entry);
        await Promise.resolve();
        await Promise.resolve();
        await Promise.resolve();
        await Promise.resolve();

        expect(fakeApp._detachSession).toHaveBeenCalledWith('sid-2');
        expect(attachLog).toEqual(['sid-2']);
        expect(fakeApp._hideOverlay).toHaveBeenCalledTimes(1);
    });
});
