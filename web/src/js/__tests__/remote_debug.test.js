import { afterEach, beforeEach, describe, expect, it, onTestFinished, vi } from 'vitest';
import { Buffer } from 'node:buffer';
import { webcrypto } from 'node:crypto';
import { once } from 'node:events';
import { readSource } from './helpers/source.js';
import { listenWebSocketPeer } from './helpers/websocket_peer.js';
import {
    buildRemoteDebugCommandHandlers,
    createRemoteDebugCryptoPeer,
    startRemoteDebugPageSession,
} from '../remote_debug.js';
import { projectTrace } from '../terminal_snapshot_replay.js';


class FakeWebSocket {
    static instances = [];

    constructor(url, protocols) {
        this.url = url;
        this.protocols = protocols;
        this.binaryType = '';
        this.sent = [];
        this.closed = false;
        this.listeners = new Map();
        FakeWebSocket.instances.push(this);
    }

    addEventListener(type, fn) {
        const list = this.listeners.get(type) || [];
        list.push(fn);
        this.listeners.set(type, list);
    }

    send(data) {
        this.sent.push(data);
    }

    close() {
        if (this.closed) return;
        this.closed = true;
        this.emit('close', {});
    }

    emit(type, event = {}) {
        for (const fn of this.listeners.get(type) || []) fn(event);
    }
}

function makeWritableTerminalApp(overrides = {}) {
    const ws = { readyState: 1 };
    const entry = {
        sessionId: 'sid',
        e2eReady: true,
        ws,
        lastSeenPtySize: { cols: 80, rows: 24 },
        term: { focus: vi.fn() },
    };
    entry.term.cols = 100;
    entry.term.rows = 30;
    const app = {
        currentSessionId: 'sid',
        terminals: { sid: entry },
        sessions: [{ id: 'sid', name: 'write-session', status: 'running' }],
        _sendInput: vi.fn(() => true),
        refreshTerminalSnapshot: vi.fn(() => true),
        refitTerminal: vi.fn(),
        reconnectNow: vi.fn(),
        reassertTerminalSize: vi.fn(),
        connectTerminal: vi.fn(),
        ...overrides,
    };
    return { app, entry, ws };
}

describe('remote debug E2EE helpers', () => {
    it('encrypts command payloads so the relay only sees bytes', async () => {
        const page = await createRemoteDebugCryptoPeer({
            code: '12345678',
            role: 'page',
            cryptoApi: webcrypto,
        });
        const operator = await createRemoteDebugCryptoPeer({
            code: '12345678',
            role: 'operator',
            cryptoApi: webcrypto,
        });
        await page.establish(operator.publicKeyBytes, {
            pagePublicKeyBytes: page.publicKeyBytes,
            operatorPublicKeyBytes: operator.publicKeyBytes,
        });
        await operator.establish(page.publicKeyBytes, {
            pagePublicKeyBytes: page.publicKeyBytes,
            operatorPublicKeyBytes: operator.publicKeyBytes,
        });

        const encrypted = await operator.encryptJson({ command: 'dumpTerminalState' });
        expect(encrypted).toBeInstanceOf(Uint8Array);
        expect(new TextDecoder().decode(encrypted)).not.toContain('dumpTerminalState');

        const decrypted = await page.decryptJson(encrypted);
        expect(decrypted).toEqual({ command: 'dumpTerminalState' });
    });

    it('rejects replayed encrypted payloads', async () => {
        const page = await createRemoteDebugCryptoPeer({
            code: '87654321',
            role: 'page',
            cryptoApi: webcrypto,
        });
        const operator = await createRemoteDebugCryptoPeer({
            code: '87654321',
            role: 'operator',
            cryptoApi: webcrypto,
        });
        await page.establish(operator.publicKeyBytes, {
            pagePublicKeyBytes: page.publicKeyBytes,
            operatorPublicKeyBytes: operator.publicKeyBytes,
        });
        await operator.establish(page.publicKeyBytes, {
            pagePublicKeyBytes: page.publicKeyBytes,
            operatorPublicKeyBytes: operator.publicKeyBytes,
        });

        const encrypted = await operator.encryptJson({ command: 'ping' });
        expect(await page.decryptJson(encrypted)).toEqual({ command: 'ping' });
        await expect(page.decryptJson(encrypted)).rejects.toThrow(/replay/i);
    });

    it('does not decrypt when peers use different page-only secrets', async () => {
        const page = await createRemoteDebugCryptoPeer({
            code: 'PAGEONLY',
            role: 'page',
            cryptoApi: webcrypto,
        });
        const operator = await createRemoteDebugCryptoPeer({
            code: 'VISIBLETOOMTS',
            role: 'operator',
            cryptoApi: webcrypto,
        });
        await page.establish(operator.publicKeyBytes, {
            pagePublicKeyBytes: page.publicKeyBytes,
            operatorPublicKeyBytes: operator.publicKeyBytes,
        });
        await operator.establish(page.publicKeyBytes, {
            pagePublicKeyBytes: page.publicKeyBytes,
            operatorPublicKeyBytes: operator.publicKeyBytes,
        });

        const encrypted = await operator.encryptJson({ command: 'ping' });
        await expect(page.decryptJson(encrypted)).rejects.toThrow();
    });
});

describe('remote debug command handlers', () => {
    it('exposes lightweight terminal diagnostics without row payloads', async () => {
        globalThis.document = {
            getElementById(id) {
                if (id === 'disconnectedOverlay') return { dataset: { mode: 'reconnect-prompt' } };
                if (id === 'headerReconnectBtn') return { style: { display: '' } };
                return null;
            },
        };
        const entry = {
            sessionId: 'sid',
            _desktopSelectionMenuInitialized: true,
            _desktopContextMenuSuppressor: () => {},
            _desktopLastContextMenuPrevented: true,
            e2eReady: false,
            e2eStatus: 'pending',
            wsConfirmed: true,
            ws: { readyState: WebSocket.OPEN },
            reconnectTimer: 123,
            reconnectAttempt: 2,
            reconnectAttemptActive: true,
            reconnectAttemptId: 7,
            reconnectOverlayGraceElapsed: true,
            sessionLoading: {
                active: true,
                timedOut: false,
            },
            needsResizeOnShow: true,
            attachSnapshotRefreshScheduled: true,
            attachSnapshotRefreshSent: false,
            attachSnapshotRefreshCount: 1,
            attachSnapshotRefreshFollowupPending: true,
            attachSnapshotRefreshInFlight: true,
            attachSnapshotResizeTarget: {
                cols: 51,
                rows: 29,
                reason: 'rekey',
                refreshCount: 0,
            },
            snapshotReplay: {
                phase: 'snapshot_pending',
                suppressResize: true,
                waitingForWriteDrain: true,
                flushAfterWriteDrain: false,
                snapshotBuffer: [new Uint8Array([1, 2])],
                liveOutputBuffer: ['abc'],
            },
            scheduler: {
                pending: true,
                lastReason: 'snapshot-replay',
                lastCols: 51,
                lastRows: 29,
                confirmedPtyCols: 50,
                confirmedPtyRows: 28,
                isVisible: () => true,
            },
            el: { querySelector: () => null, querySelectorAll: () => [] },
            term: {
                cols: 51,
                rows: 29,
                hasSelection: () => true,
                getSelection: () => 'selected text',
                modes: { mouseTrackingMode: 'any' },
                buffer: {
                    active: {
                        type: 'alternate',
                        length: 1234,
                        viewportY: 10,
                        baseY: 99,
                        cursorX: 2,
                        cursorY: 25,
                        getLine: () => null,
                    },
                },
            },
        };
        const app = {
            currentSessionId: 'sid',
            terminals: { sid: entry },
            sessions: [{ id: 'sid', name: 'diag-session', status: 'running' }],
            isMobile: false,
            _shellInfo: { platform: 'macos', desktop_shell: true, mobile_shell: false },
        };
        globalThis.__OMT_WEB_ASSETS_VERSION__ = '3.53.test';
        const handlers = buildRemoteDebugCommandHandlers({ app });

        const result = await handlers.dumpTerminalDiagnostics({ sessionId: 'sid' });

        expect(result).toMatchObject({
            sessionId: 'sid',
            sessionName: 'diag-session',
            sessionStatus: 'running',
            isCurrentSession: true,
            terminalEntryExists: true,
            e2eReady: false,
            e2eStatus: 'pending',
            wsReadyState: 1,
            wsReadyStateName: 'OPEN',
            wsConfirmed: true,
            reconnectTimerActive: true,
            reconnectAttempt: 2,
            reconnectAttemptActive: true,
            reconnectAttemptId: 7,
            reconnectOverlayGraceElapsed: true,
            sessionLoadingActive: true,
            sessionLoadingTimedOut: false,
            disconnectedOverlayMode: 'reconnect-prompt',
            headerReconnectVisible: true,
            needsResizeOnShow: true,
            page: {
                webAssetsVersion: '3.53.test',
                isMobile: false,
                shellPlatform: 'macos',
                desktopShell: true,
                mobileShell: false,
            },
            selectionInteraction: {
                initialized: true,
                hasSelection: true,
                selectionLength: 13,
                nativeDomSelection: false,
                nativeDomSelectionLength: 0,
                nativeDomSelectionInTerminal: false,
                nativeContextMenuSuppressorArmed: true,
                lastNativeContextMenuPrevented: true,
            },
            term: {
                cols: 51,
                rows: 29,
                bufferType: 'alternate',
                mouseTrackingMode: 'any',
                bufferLength: 1234,
                viewportY: 10,
                baseY: 99,
                cursorX: 2,
                cursorY: 25,
            },
            scheduler: {
                pending: true,
                lastReason: 'snapshot-replay',
                lastCols: 51,
                lastRows: 29,
                confirmedPtyCols: 50,
                confirmedPtyRows: 28,
                visible: true,
            },
            attachSnapshotRefresh: {
                scheduled: true,
                sent: false,
                count: 1,
                followupPending: true,
                inFlight: true,
                resizeTarget: {
                    cols: 51,
                    rows: 29,
                    reason: 'rekey',
                    refreshCount: 0,
                },
            },
            snapshotReplay: {
                phase: 'snapshot_pending',
                suppressResize: true,
                waitingForWriteDrain: true,
                snapshotChunks: 1,
                snapshotBytes: 2,
                liveChunks: 1,
                liveBytes: 3,
            },
        });
        expect(result).not.toHaveProperty('fullBufferRows');
        expect(result).not.toHaveProperty('visibleRows');
        delete globalThis.__OMT_WEB_ASSETS_VERSION__;
    });

    it('exposes a terminal dump command with full buffer repeat counts', async () => {
        const lines = ['● Done:', 'work', '● Done:', '● Done:'];
        const entry = {
            sessionId: 'sid',
            rendererKind: 'canvas',
            snapshotReplay: {
                phase: 'live',
                waitingForWriteDrain: true,
                flushAfterWriteDrain: true,
                snapshotBuffer: [new Uint8Array([1, 2]), 'abc'],
                liveOutputBuffer: ['x'],
            },
            xtermWritePending: true,
            onXtermWriteDrained: () => {},
            deferredFullScreenRedraw: new Uint8Array([1, 2, 3, 4]),
            scrollState: { autoFollow: true },
            el: {
                querySelector: () => ({ scrollTop: 5, scrollHeight: 100, clientHeight: 20 }),
                querySelectorAll: () => lines.slice(2).map((textContent) => ({ textContent })),
            },
            term: {
                cols: 80,
                rows: 2,
                buffer: {
                    active: {
                        viewportY: 2,
                        baseY: 2,
                        length: 4,
                        getLine: (idx) => ({
                            translateToString: () => lines[idx],
                        }),
                    },
                },
            },
        };
        const app = {
            currentSessionId: 'sid',
            terminals: { sid: entry },
            sessions: [{ id: 'sid', name: 'omt-mobile-cc [gpu]', status: 'running' }],
        };
        const handlers = buildRemoteDebugCommandHandlers({ app });

        const result = await handlers.dumpTerminalState({ sessionId: 'sid' });

        expect(result.sessionName).toBe('omt-mobile-cc [gpu]');
        expect(result.sessionStatus).toBe('running');
        expect(result.fullBufferRows).toHaveLength(4);
        expect(result.frequentBufferRows).toContainEqual({ text: '● Done:', count: 3 });
        expect(result.viewportScrollTop).toBe(5);
        expect(result.xtermWritePending).toBe(true);
        expect(result.hasXtermWriteDrainHook).toBe(true);
        expect(result.snapshotReplaySnapshotChunks).toBe(2);
        expect(result.snapshotReplaySnapshotBytes).toBe(5);
        expect(result.snapshotReplayLiveChunks).toBe(1);
        expect(result.snapshotReplayLiveBytes).toBe(1);
        expect(result.deferredFullScreenRedrawBytes).toBe(4);
    });

    it('arms, dumps, and exports snapshot replay traces for a session', async () => {
        const trace = {
            id: 'trace-1',
            state: 'complete',
            requestedBy: 'remote-debug',
            sessionId: 'sid',
            createdAt: '2026-01-01T00:00:00.000Z',
            startedAt: '2026-01-01T00:00:01.000Z',
            completedAt: '2026-01-01T00:00:02.000Z',
            completionReason: 'settled',
            maxBytes: 524288,
            maxStages: 80,
            maxOutbound: 200,
            droppedStages: 0,
            droppedOutboundData: 0,
            cursorRow: 5,
            cursorCol: 3,
            suppressResize: false,
            snapshotChunks: [{ index: 0, length: 3, storedLength: 3, truncated: false, hash: 'h0', base64: 'Y2h1bms=', preview: 'chu' }],
            liveOutputChunks: [],
            outboundData: [],
            stages: [{
                name: 'after-snapshot-write-drain', timestamp: '2026-01-01T00:00:01.500Z', replayPhase: 'live', extra: null,
                buffer: {
                    cols: 80, bufferLength: 0, bufferRowsTruncated: false,
                    viewportY: 0, baseY: 0, cursorX: 0, cursorY: 0,
                    rows: [], visibleRows: [], visibleRowsTruncated: false, viewport: null,
                },
            }],
            rawSnapshot: { length: 3, storedLength: 3, truncated: false, hash: 'rh', base64: 'cmF3', preview: 'raw' },
            compactedSnapshot: { length: 7, storedLength: 7, truncated: false, hash: 'ch', base64: 'Y29tcGFjdA==', preview: 'comp' },
            replayBytes: { length: 6, storedLength: 6, truncated: false, hash: 'ph', base64: 'cmVwbGF5', preview: 'rep' },
        };
        const snapshotReplay = {
            armTrace: vi.fn(() => ({ armed: true, traceId: 'trace-1' })),
            dumpTrace: vi.fn(() => trace),
            dumpTraceProjected: vi.fn((selectors = {}) => projectTrace(trace, selectors)),
        };
        const entry = {
            sessionId: 'sid',
            e2eReady: true,
            ws: { readyState: WebSocket.OPEN },
            snapshotReplay,
            el: { querySelector: () => null, querySelectorAll: () => [] },
            term: {
                buffer: {
                    active: {
                        length: 0,
                        getLine: () => null,
                    },
                },
            },
        };
        const app = {
            currentSessionId: 'sid',
            terminals: { sid: entry },
            sessions: [{ id: 'sid', name: 'trace-session', status: 'running', groupName: 'g' }],
            _sendRefresh: vi.fn(),
        };
        const handlers = buildRemoteDebugCommandHandlers({ app, allowWrite: true });

        const armed = await handlers.traceNextSnapshotReplay({ sessionId: 'sid' });
        const dumped = await handlers.dumpSnapshotReplayTrace({ sessionId: 'sid' });
        const fixture = await handlers.exportSnapshotReplayFixture({ sessionId: 'sid' });

        expect(snapshotReplay.armTrace).toHaveBeenCalledWith(expect.objectContaining({ requestedBy: 'remote-debug' }));
        expect(app._sendRefresh).toHaveBeenCalledWith('sid', 256 * 1024, entry.ws);
        expect(armed).toMatchObject({ sessionId: 'sid', armed: true, refreshRequested: true, traceId: 'trace-1' });

        // Default dump routes through dumpTraceProjected with no expansion (summary).
        expect(snapshotReplay.dumpTraceProjected).toHaveBeenCalledWith(expect.objectContaining({ includeRawSnapshot: false }));
        expect(dumped.id).toBe('trace-1');
        expect(dumped.state).toBe('complete');
        expect(dumped.rawSnapshot.base64).toBeUndefined();
        expect(dumped.rawSnapshot.hash).toBe('rh');
        expect(dumped.stages[0].buffer.rows).toBeUndefined();
        expect(dumped.stages[0].buffer.rowsCount).toBe(0);

        expect(fixture).toMatchObject({
            sessionId: 'sid',
            sessionName: 'trace-session',
            traceId: 'trace-1',
            state: 'complete',
        });
        expect(fixture.rawSnapshot.base64).toBeUndefined();

        // Selectors pass through to dumpTraceProjected verbatim.
        snapshotReplay.dumpTraceProjected.mockClear();
        const expanded = await handlers.dumpSnapshotReplayTrace({ sessionId: 'sid', includeRawSnapshot: true });
        expect(snapshotReplay.dumpTraceProjected).toHaveBeenCalledWith(expect.objectContaining({ includeRawSnapshot: true }));
        expect(expanded.rawSnapshot.base64).toBe('cmF3');
    });

    it('has an allowlisted attach command that uses the normal page attach path', async () => {
        const app = {
            currentSessionId: null,
            terminals: {},
            sessions: [{ id: 'sid', name: 'attach-me', status: 'running' }],
            connectTerminal: vi.fn((sid) => {
                app.currentSessionId = sid;
            }),
        };
        const handlers = buildRemoteDebugCommandHandlers({ app, allowWrite: true });

        const result = await handlers.attachTerminal({ sessionId: 'sid' });

        expect(app.connectTerminal).toHaveBeenCalledWith('sid');
        expect(result).toMatchObject({
            sessionId: 'sid',
            attached: true,
            currentSessionId: 'sid',
            sessionName: 'attach-me',
            sessionStatus: 'running',
        });
    });

    it('returns a structured attach failure when the normal page attach path throws', async () => {
        const app = {
            currentSessionId: null,
            terminals: {},
            sessions: [{ id: 'sid', name: 'known', status: 'running' }],
            connectTerminal: vi.fn(() => {
                throw new Error('network dropped');
            }),
        };
        const handlers = buildRemoteDebugCommandHandlers({ app, allowWrite: true });

        const result = await handlers.attachTerminal({ sessionId: 'sid' });

        expect(app.connectTerminal).toHaveBeenCalledWith('sid');
        expect(result).toMatchObject({
            sessionId: 'sid',
            attached: false,
            currentSessionId: null,
            terminalEntryExists: false,
            reason: 'connectTerminal failed: network dropped',
        });
    });

    it('returns a bounded page console dump from the existing debug ring', async () => {
        globalThis.__omtDebug = {
            entries: Array.from({ length: 105 }, (_, index) => ({
                t: String(index),
                level: 'info',
                text: `line-${index}`,
            })),
        };
        const handlers = buildRemoteDebugCommandHandlers({ app: {} });

        const result = await handlers.dumpPageConsole({});

        expect(result).toMatchObject({
            available: true,
            totalEntries: 105,
            returnedEntries: 100,
            truncated: true,
            limit: 100,
        });
        expect(result.entries[0].text).toBe('line-5');
        expect(result.entries.at(-1).text).toBe('line-104');
        delete globalThis.__omtDebug;
    });

    it('dumps the localStorage reload-diag ring without write access', async () => {
        const handlers = buildRemoteDebugCommandHandlers({ app: {} });
        expect(await handlers.dumpReloadDiag()).toMatchObject({ available: false });

        globalThis.window = {
            __omtReloadDiag: {
                dump: () => ({
                    now: '2026-10-26T08:00:00.000Z',
                    alive: null,
                    exit: '2026-10-26T07:59:00.000Z',
                    entries: [{ k: 'boot', nav: 'reload', prev: { abrupt: true, gap_s: 62 } }],
                }),
            },
        };
        try {
            const result = await handlers.dumpReloadDiag();
            expect(result).toMatchObject({
                available: true,
                entries: [{ k: 'boot', nav: 'reload', prev: { abrupt: true, gap_s: 62 } }],
            });
        } finally {
            delete globalThis.window;
        }
    });

    it('gates every structured write command when write access is disabled', async () => {
        const { app } = makeWritableTerminalApp();
        const handlers = buildRemoteDebugCommandHandlers({ app });
        const calls = [
            () => handlers.sendTerminalText({ sessionId: 'sid', text: 'pwd' }),
            () => handlers.sendTerminalKey({ sessionId: 'sid', key: 'Enter' }),
            () => handlers.attachTerminal({ sessionId: 'sid' }),
            () => handlers.reconnectTerminal({ sessionId: 'sid' }),
            () => handlers.refreshTerminalSnapshot({ sessionId: 'sid' }),
            () => handlers.refitTerminal({ sessionId: 'sid' }),
            () => handlers.focusTerminal({ sessionId: 'sid' }),
            () => handlers.recoverTerminalSize({ sessionId: 'sid' }),
        ];

        for (const call of calls) {
            const result = await call();
            expect(result).toMatchObject({
                ok: false,
                error: { code: 'write_not_authorized' },
            });
        }
        expect(app._sendInput).not.toHaveBeenCalled();
        expect(app.refreshTerminalSnapshot).not.toHaveBeenCalled();
        expect(app.refitTerminal).not.toHaveBeenCalled();
        expect(app.connectTerminal).not.toHaveBeenCalled();
        expect(app.reconnectNow).not.toHaveBeenCalled();
        expect(app.reassertTerminalSize).not.toHaveBeenCalled();
    });

    it('does not let the existing snapshot trace shortcut refresh without write access', async () => {
        const { app } = makeWritableTerminalApp();
        app.terminals.sid.snapshotReplay = { armTrace: vi.fn() };
        const handlers = buildRemoteDebugCommandHandlers({ app });

        const result = await handlers.traceNextSnapshotReplay({ sessionId: 'sid' });

        expect(result).toMatchObject({ ok: false, error: { code: 'write_not_authorized' } });
        expect(app.terminals.sid.snapshotReplay.armTrace).not.toHaveBeenCalled();
    });

    it('runs allowlisted terminal controls without adding implicit input', async () => {
        const { app, entry, ws } = makeWritableTerminalApp();
        const handlers = buildRemoteDebugCommandHandlers({ app, allowWrite: true });

        const textResult = await handlers.sendTerminalText({ sessionId: 'sid', text: 'echo ready' });
        const keyResult = await handlers.sendTerminalKey({ sessionId: 'sid', key: 'Enter' });
        const refreshResult = await handlers.refreshTerminalSnapshot({ sessionId: 'sid', maxBytes: 1 });
        const refitResult = await handlers.refitTerminal({ sessionId: 'sid' });
        const focusResult = await handlers.focusTerminal({ sessionId: 'sid' });
        const reconnectResult = await handlers.reconnectTerminal({ sessionId: 'sid' });
        const recoverResult = await handlers.recoverTerminalSize({ sessionId: 'sid' });

        expect(textResult).toEqual({ sessionId: 'sid', sent: true, bytes: 10 });
        expect(keyResult).toEqual({ sessionId: 'sid', sent: true, bytes: 1, key: 'Enter' });
        expect(app._sendInput).toHaveBeenNthCalledWith(1, 'sid', 'echo ready', ws);
        expect(app._sendInput).toHaveBeenNthCalledWith(2, 'sid', '\r', ws);
        expect(app._sendInput).not.toHaveBeenCalledWith('sid', 'echo ready\r', ws);
        expect(refreshResult).toMatchObject({ sessionId: 'sid', refreshed: true, sent: true, maxBytes: 4096 });
        expect(app.refreshTerminalSnapshot).toHaveBeenCalledWith('sid', 4096);
        expect(refitResult).toEqual({ sessionId: 'sid', triggered: true });
        expect(app.refitTerminal).toHaveBeenCalledExactlyOnceWith('sid');
        expect(focusResult).toEqual({ sessionId: 'sid', focused: true });
        expect(entry.term.focus).toHaveBeenCalledTimes(1);
        expect(reconnectResult).toMatchObject({ sessionId: 'sid', triggered: true });
        expect(app.reconnectNow).toHaveBeenCalledTimes(1);
        expect(recoverResult).toMatchObject({ sessionId: 'sid', triggered: true });
        expect(app.reassertTerminalSize).toHaveBeenCalledTimes(1);
        expect(textResult).not.toHaveProperty('text');
        expect(keyResult).not.toHaveProperty('bytesSent');
    });

    it('rejects terminal input before it can reach a stale or invalid entry', async () => {
        const { app, entry, ws } = makeWritableTerminalApp();
        const handlers = buildRemoteDebugCommandHandlers({ app, allowWrite: true });

        expect(await handlers.sendTerminalText({ text: 'x' })).toMatchObject({
            ok: false,
            error: { code: 'session_id_required' },
        });
        expect(await handlers.sendTerminalText({ sessionId: 'sid', text: '' })).toMatchObject({
            ok: false,
            error: { code: 'input_text_required' },
        });
        expect(await handlers.sendTerminalText({ sessionId: 'sid', text: 'x'.repeat(4097) })).toMatchObject({
            ok: false,
            error: { code: 'input_too_large', bytes: 4097, maxBytes: 4096 },
        });
        expect(await handlers.sendTerminalKey({ sessionId: 'sid', key: 'F1' })).toMatchObject({
            ok: false,
            error: { code: 'terminal_key_not_allowed' },
        });

        entry.e2eReady = false;
        expect(await handlers.sendTerminalText({ sessionId: 'sid', text: 'x' })).toMatchObject({
            ok: false,
            error: { code: 'terminal_not_ready' },
        });
        entry.e2eReady = true;
        ws.readyState = 3;
        expect(await handlers.sendTerminalText({ sessionId: 'sid', text: 'x' })).toMatchObject({
            ok: false,
            error: { code: 'terminal_websocket_not_open' },
        });
        expect(app._sendInput).not.toHaveBeenCalled();

        delete app.terminals.sid;
        ws.readyState = 1;
        expect(await handlers.refreshTerminalSnapshot({ sessionId: 'sid' })).toMatchObject({
            ok: false,
            error: { code: 'terminal_entry_not_found' },
        });
    });

    it('keeps current-session-only recovery controls from switching sessions', async () => {
        const { app } = makeWritableTerminalApp();
        app.sessions.push({ id: 'other', name: 'other', status: 'running' });
        app.terminals.other = { sessionId: 'other', e2eReady: true, ws: { readyState: 1 }, term: {} };
        const handlers = buildRemoteDebugCommandHandlers({ app, allowWrite: true });

        expect(await handlers.reconnectTerminal({ sessionId: 'other' })).toMatchObject({
            ok: false,
            error: { code: 'session_not_current', currentSessionId: 'sid' },
        });
        expect(await handlers.recoverTerminalSize({ sessionId: 'other' })).toMatchObject({
            ok: false,
            error: { code: 'session_not_current', currentSessionId: 'sid' },
        });
        expect(await handlers.focusTerminal({ sessionId: 'other' })).toMatchObject({
            ok: false,
            error: { code: 'session_not_current', currentSessionId: 'sid' },
        });
        expect(app.reconnectNow).not.toHaveBeenCalled();
        expect(app.reassertTerminalSize).not.toHaveBeenCalled();
    });

    it('only triggers size recovery for a ready, idle, current mismatch', async () => {
        const { app, entry } = makeWritableTerminalApp();
        const handlers = buildRemoteDebugCommandHandlers({ app, allowWrite: true });

        entry.lastSeenPtySize = { cols: entry.term.cols, rows: entry.term.rows };
        expect(await handlers.recoverTerminalSize({ sessionId: 'sid' })).toMatchObject({
            ok: false,
            error: { code: 'terminal_size_not_mismatched' },
        });
        entry.lastSeenPtySize = { cols: 80, rows: 24 };
        entry.attachSnapshotRefreshInFlight = true;
        expect(await handlers.recoverTerminalSize({ sessionId: 'sid' })).toMatchObject({
            ok: false,
            error: { code: 'terminal_size_recovery_in_progress' },
        });
        expect(app.reassertTerminalSize).not.toHaveBeenCalled();
    });
});

async function openPageSession(options) {
    const statuses = [];
    let releases = 0;
    const { url, accept } = await listenWebSocketPeer((request, response) => {
        if (request.method !== 'POST' || request.url !== '/release') {
            response.writeHead(404).end();
            return;
        }
        releases += 1;
        response.writeHead(204).end();
    });
    const origin = new URL(url);
    origin.protocol = 'http:';
    const app = {
        _fetch: (path, options) => fetch(new URL(path, origin), options),
        _wsUrl: path => new URL(path, url).href,
    };
    const session = await startRemoteDebugPageSession({
        app,
        cryptoApi: webcrypto,
        onStatus: status => statuses.push(status),
        direct: {
            code: 'ABCD1234',
            ttl_seconds: 600,
            release: () => app._fetch('/release', { method: 'POST' }),
            connect() {
                const ws = new WebSocket(url, 'vite-hmr');
                ws.addEventListener('message', event => {
                    // The first frame comes from Vite itself.
                    if (event.data === '{"type":"connected"}') event.stopImmediatePropagation();
                }, { once: true });
                return ws;
            },
        },
        ...options,
    });
    onTestFinished(() => session.release());
    const { peer, frames } = await accept();
    return {
        session, statuses, peer, frames,
        async read(index) {
            await expect.poll(() => frames.length, { timeout: 2000 }).toBeGreaterThan(index);
            return frames[index];
        },
        async finish() {
            const closed = peer.readyState === WebSocket.CLOSED
                ? Promise.resolve()
                : once(peer, 'close', { signal: AbortSignal.timeout(2000) });
            await session.release();
            await closed;
            await expect.poll(() => releases, { timeout: 2000 }).toBe(1);
        },
    };
}

async function exchangeHello(page, authSecret = page.session.code.split('-')[1]) {
    const operator = await createRemoteDebugCryptoPeer({
        code: authSecret, role: 'operator', cryptoApi: webcrypto,
    });
    const firstHello = JSON.parse(await page.read(0));
    expect(firstHello).toMatchObject({ kind: 'hello', role: 'page', pub: expect.any(String) });
    page.peer.send(JSON.stringify({
        kind: 'hello',
        role: 'operator',
        pub: Buffer.from(operator.publicKeyBytes).toString('base64'),
    }));
    const pageHello = JSON.parse(await page.read(1));
    expect(pageHello).toEqual(firstHello);
    const pagePublicKeyBytes = new Uint8Array(Buffer.from(pageHello.pub, 'base64'));
    await operator.establish(pagePublicKeyBytes, {
        pagePublicKeyBytes,
        operatorPublicKeyBytes: operator.publicKeyBytes,
    });
    // The page sends its hello before deriving the shared key. Its second
    // connected status is emitted after it can accept an encrypted proof.
    await expect.poll(() => page.statuses, { timeout: 2000 }).toEqual(['connected', 'connected']);
    return operator;
}

async function sendOperatorProof(page, operator) {
    page.peer.send(await operator.encryptJson({ type: 'operatorProof' }));
    return operator.decryptJson(await page.read(2));
}

describe('remote debug page session hardening', () => {
    it('waits for an encrypted operator proof before sending ready', async () => {
        const page = await openPageSession();
        const operator = await exchangeHello(page);

        expect(page.session.established).toBe(false);
        expect(page.session.connectionState).toBe('connected');
        expect(page.statuses).not.toContain('ready');
        expect(page.frames).toHaveLength(2);

        const ready = await sendOperatorProof(page, operator);
        expect(ready).toEqual({ type: 'ready', capabilities: { write: false } });
        expect(page.session.established).toBe(true);
        expect(page.session.connectionState).toBe('ready');
        expect(page.statuses.at(-1)).toBe('ready');
        expect(page.frames).toHaveLength(3);
        await page.finish();
    });

    it('advertises write capability only when the page session was explicitly enabled', async () => {
        const page = await openPageSession({ allowWrite: true });
        expect(page.session.allowWrite).toBe(true);
        expect(page.session.capabilities).toEqual({ write: true });
        const operator = await exchangeHello(page);

        expect(await sendOperatorProof(page, operator)).toEqual({ type: 'ready', capabilities: { write: true } });
        await page.finish();
    });

    it('enforces the page-side write gate for an encrypted command', async () => {
        const page = await openPageSession();
        const operator = await exchangeHello(page);
        await sendOperatorProof(page, operator);
        page.peer.send(await operator.encryptJson({
            id: 'write-1',
            command: 'sendTerminalText',
            args: { sessionId: 'sid', text: 'should not send' },
        }));

        expect(await operator.decryptJson(await page.read(3))).toMatchObject({
            id: 'write-1',
            ok: false,
            error: { code: 'write_not_authorized' },
        });
        await page.finish();
    });

    it('blocks a wrong encrypted operator proof without sending ready', async () => {
        const page = await openPageSession({ maxConsecutiveFailures: 1 });
        const operator = await exchangeHello(page, 'WRONGSECRET1');
        const closed = once(page.peer, 'close', { signal: AbortSignal.timeout(2000) });
        page.peer.send(await operator.encryptJson({ type: 'operatorProof' }));
        await closed;

        expect(page.session.established).toBe(false);
        expect(page.session.connectionState).toBe('blocked');
        expect(page.session.failureCount).toBe(1);
        expect(page.session.closed).toBe(true);
        expect(page.frames).toHaveLength(2);
        await page.finish();
    });

    it('stops the page session after repeated invalid operator messages', async () => {
        const page = await openPageSession();
        await page.read(0);

        const closed = once(page.peer, 'close', { signal: AbortSignal.timeout(2000) });
        for (const message of [
            'not-json',
            '{"kind":"hello","role":"operator"}',
            '{"kind":"hello","role":"wrong","pub":"bad"}',
        ]) {
            page.peer.send(message);
        }
        await closed;

        expect(page.session.failureCount).toBe(3);
        expect(page.session.connectionState).toBe('blocked');
        expect(page.session.closed).toBe(true);
        expect(page.statuses.at(-1)).toBe('blocked');
        await page.finish();
    });
});

describe('remote debug relay session release', () => {
    // Regression (2026-10-07 relay incident): the relay session exists
    // server-side once create succeeds and consumes the per-user quota until
    // its TTL. Any failure between create and the WS event registration
    // (e.g. the Android TauriWebSocket shim lacking addEventListener) used to
    // leak the slot, and retries stacked leaked sessions into HTTP 429.

    beforeEach(() => {
        FakeWebSocket.instances = [];
        vi.spyOn(console, 'warn').mockImplementation(() => {});
    });

    afterEach(() => {
        vi.restoreAllMocks();
    });

    function makeReleaseApp() {
        const fetchCalls = [];
        const app = {
            _fetch: vi.fn(async (path, opts = {}) => {
                fetchCalls.push({ path, opts });
                if (opts.method === 'POST' && path.endsWith('/remote-debug/release')) return { ok: true };
                return {
                    ok: true,
                    json: async () => ({
                        code: 'ABCD1234',
                        page_token: 'page-token',
                        ttl_seconds: 600,
                        node_id: 2,
                    }),
                };
            }),
            _wsUrl: (path, nodeId) => `wss://example.test${nodeId ? '/n' + nodeId : ''}${path}`,
        };
        return { app, fetchCalls };
    }

    // issue #16 W2-03: the relay code and the page token never appear in a
    // URL — they ride the WebSocket subprotocol and request bodies, since
    // the request line lands in every access log.
    const releaseCalls = (fetchCalls) => fetchCalls.filter((c) => c.path.endsWith('/remote-debug/release'));

    it('the credentials ride the subprotocol and the request bodies, never a URL', async () => {
        const { app, fetchCalls } = makeReleaseApp();
        const session = await startRemoteDebugPageSession({
            app,
            WebSocketCtor: FakeWebSocket,
            cryptoApi: webcrypto,
            onStatus: () => {},
        });
        const ws = FakeWebSocket.instances[0];
        // Multi-node: both legs still go to the creating node.
        expect(ws.url).toBe('wss://example.test/n2/ws/remote-debug/page');
        expect(ws.protocols).toEqual(['omt', 'omt-rd-page.ABCD1234.page-token']);

        await session.extend();
        const extend = fetchCalls.find((c) => c.path.endsWith('/remote-debug/extend'));
        expect(extend.path).toBe('/n2/api/v1/terminal/remote-debug/extend');
        expect(JSON.parse(extend.opts.body)).toEqual({ code: 'ABCD1234', page_token: 'page-token' });

        session.release();
        expect(releaseCalls(fetchCalls)).toHaveLength(1);
        expect(releaseCalls(fetchCalls)[0].opts.method).toBe('POST');
        expect(JSON.parse(releaseCalls(fetchCalls)[0].opts.body)).toEqual({ code: 'ABCD1234', page_token: 'page-token' });

        // And the source keeps no request-line form to fall back to.
        const source = readSource('js/remote_debug.js');
        expect(source).not.toMatch(/remote-debug\/page\//);
        expect(source).not.toMatch(/page_token=/);
    });

    it('releases the relay session when the WebSocket constructor throws', async () => {
        const { app, fetchCalls } = makeReleaseApp();
        class BoomWebSocket {
            constructor() { throw new Error('no ws'); }
        }
        await expect(startRemoteDebugPageSession({
            app,
            WebSocketCtor: BoomWebSocket,
            cryptoApi: webcrypto,
        })).rejects.toThrow('no ws');

        expect(releaseCalls(fetchCalls)).toHaveLength(1);
        // Multi-node: release must reach the creating node.
        expect(releaseCalls(fetchCalls)[0].path).toBe('/n2/api/v1/terminal/remote-debug/release');
    });

    it('releases the relay session when the crypto peer cannot be built (insecure-origin review finding)', async () => {
        const { app, fetchCalls } = makeReleaseApp();
        // crypto.subtle is undefined on insecure origins: the peer build
        // throws AFTER create succeeded — this window used to leak too.
        await expect(startRemoteDebugPageSession({
            app,
            WebSocketCtor: FakeWebSocket,
            cryptoApi: {},
        })).rejects.toThrow();

        expect(releaseCalls(fetchCalls)).toHaveLength(1);
    });

    it('releases the relay session when the shim lacks addEventListener (Android crash regression)', async () => {
        const { app, fetchCalls } = makeReleaseApp();
        class ShimWithoutEvents {
            constructor(url) {
                this.url = url;
                this.binaryType = '';
                this.onopen = null;
                this.onmessage = null;
                this.onclose = null;
                this.onerror = null;
            }
            send() {}
            close() {}
        }
        await expect(startRemoteDebugPageSession({
            app,
            WebSocketCtor: ShimWithoutEvents,
            cryptoApi: webcrypto,
        })).rejects.toThrow('addEventListener is not a function');

        expect(releaseCalls(fetchCalls)).toHaveLength(1);
    });

    it('releases the relay session when the page WebSocket closes', async () => {
        const { app, fetchCalls } = makeReleaseApp();
        const session = await startRemoteDebugPageSession({
            app,
            WebSocketCtor: FakeWebSocket,
            cryptoApi: webcrypto,
            onStatus: () => {},
        });
        const ws = FakeWebSocket.instances[0];
        expect(releaseCalls(fetchCalls)).toHaveLength(0);

        ws.emit('close', {});

        expect(releaseCalls(fetchCalls)).toHaveLength(1);
        expect(session.closed).toBe(true);
    });

    it('release() frees the session exactly once across release and the close event', async () => {
        const { app, fetchCalls } = makeReleaseApp();
        const session = await startRemoteDebugPageSession({
            app,
            WebSocketCtor: FakeWebSocket,
            cryptoApi: webcrypto,
            onStatus: () => {},
        });

        session.release();
        FakeWebSocket.instances[0].emit('close', {});

        expect(releaseCalls(fetchCalls)).toHaveLength(1);
        expect(session.closed).toBe(true);
    });
});
