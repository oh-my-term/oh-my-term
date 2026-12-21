import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { terminal } from './helpers/terminal.js';

// A broadcast snapshot (fan-out of ANOTHER observer's TYPE_REFRESH) must NOT
// re-assert the receiver's geometry. The receiver is e2eReady and did not set
// attachSnapshotRefreshInFlight; before the fix, suppressResize came out false
// and settle() re-fit + re-sent the receiver's size, ping-ponging the PTY.
function makeEntry(overrides = {}) {
    return {
        e2eReady: true,
        e2eStatus: 'ready',
        wsConfirmed: true,
        ended: false,
        ws: { readyState: 1 },
        term: { cols: 80, rows: 24, focus: vi.fn() },
        lastSeenPtySize: null,
        attachSnapshotRefreshInFlight: false,
        attachSnapshotResizeTarget: null,
        attachSnapshotRefreshScheduled: false,
        snapshotReplay: { begin: vi.fn(), phase: 'live' },
        ...overrides,
    };
}

describe('broadcast snapshot does not re-assert receiver geometry', () => {
    const processTerminalMessage = terminal._processTerminalMessage;
    const snapshotBeginAllowed = terminal._snapshotBeginAllowed;
    const previousWebSocket = globalThis.WebSocket;

    beforeEach(() => {
        vi.useFakeTimers();
        globalThis.WebSocket = { OPEN: 1 };
    });
    afterEach(() => {
        vi.useRealTimers();
        globalThis.WebSocket = previousWebSocket;
    });

    function makeApp(entry) {
        return {
            currentSessionId: 'sid',
            terminals: { sid: entry },
            _terminalT: (key) => key,
            _recordTerminalOperation: vi.fn(),
            _syncSessionLoadingVisibility: vi.fn(() => false),
            _appendSessionLoadingStep: vi.fn(),
            // `_processTerminalMessage` records the replay step through the
            // i18n helper (2026-11-24 overlay-log batch).
            _terminalT: (key) => key,
            setConnected: vi.fn(),
            _hideOverlay: vi.fn(),
            renderSessionList: vi.fn(),
            _emitCdpEvent: vi.fn(),
            _frozenBuffer: [],
            _syncForeignSizeMismatchButton: vi.fn(),
            _snapshotBeginAllowed: snapshotBeginAllowed,
        };
    }

    it('suppresses resize for a broadcast snapshot the receiver did not request', () => {
        const entry = makeEntry({ e2eReady: true, attachSnapshotRefreshInFlight: false });
        const app = makeApp(entry);

        processTerminalMessage.call(app, 'sid', { type: 'snapshot_begin', data: '3,5' }, entry);

        expect(entry.snapshotReplay.begin).toHaveBeenCalledTimes(1);
        expect(entry.snapshotReplay.begin).toHaveBeenCalledWith(
            expect.objectContaining({ suppressResize: true }),
        );
    });

    it('still suppresses (and clears the flag) for a snapshot the receiver requested', () => {
        const entry = makeEntry({ e2eReady: true, attachSnapshotRefreshInFlight: true });
        const app = makeApp(entry);

        processTerminalMessage.call(app, 'sid', { type: 'snapshot_begin', data: '3,5' }, entry);

        expect(entry.snapshotReplay.begin).toHaveBeenCalledWith(
            expect.objectContaining({ suppressResize: true }),
        );
        expect(entry.attachSnapshotRefreshInFlight).toBe(false);
    });

    it('suppresses for a pre-e2e attach-time snapshot', () => {
        const entry = makeEntry({ e2eReady: false });
        const app = makeApp(entry);

        processTerminalMessage.call(app, 'sid', { type: 'snapshot_begin', data: '' }, entry);

        expect(entry.snapshotReplay.begin).toHaveBeenCalledWith(
            expect.objectContaining({ suppressResize: true }),
        );
    });
});
