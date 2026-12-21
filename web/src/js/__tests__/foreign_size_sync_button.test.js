import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { terminal } from './helpers/terminal.js';

function makeBtn(shown = false) {
    return { style: { display: shown ? 'flex' : 'none' } };
}

function makeEntry(overrides = {}) {
    return {
        e2eReady: true,
        ended: false,
        ws: { readyState: 1 },
        term: { cols: 153, rows: 46 },
        mismatchBtn: makeBtn(false),
        lastSeenPtySize: null,
        attachSnapshotRefreshScheduled: false,
        attachSnapshotRefreshInFlight: false,
        attachSnapshotResizeTarget: null,
        attachSnapshotRefreshCount: 0,
        ...overrides,
    };
}

describe('foreign PTY size mismatch recover button', () => {
    const syncBtn = terminal._syncForeignSizeMismatchButton;
    const reassert = terminal.reassertTerminalSize;
    const processTerminalMessage = terminal._processTerminalMessage;
    const previousWebSocket = globalThis.WebSocket;

    beforeEach(() => {
        vi.useFakeTimers();
        globalThis.WebSocket = { OPEN: 1 };
    });

    afterEach(() => {
        vi.useRealTimers();
        globalThis.WebSocket = previousWebSocket;
    });

    // app stub: _scheduleAttachSnapshotRefresh mimics the real method's
    // synchronous side effect (sets attachSnapshotRefreshScheduled) so the
    // recover path's optimistic hide is observable without the full timer chain.
    function makeApp(entry) {
        const app = {
            currentSessionId: 'sid',
            terminals: { sid: entry },
            _scheduleAttachSnapshotRefresh: vi.fn(() => {
                entry.attachSnapshotRefreshScheduled = true;
            }),
        };
        app._syncForeignSizeMismatchButton = (...args) => syncBtn.call(app, ...args);
        return app;
    }

    it('records the last seen PTY size and shows the button when a foreign resize differs', () => {
        const entry = makeEntry();
        const app = makeApp(entry);
        const log = vi.spyOn(console, 'log').mockImplementation(() => {});

        processTerminalMessage.call(app, 'sid', {
            type: 'resize', cols: 120, rows: 40, _sender_id: 73,
        }, entry);

        expect(entry.lastSeenPtySize).toEqual({ cols: 120, rows: 40 });
        expect(entry.mismatchBtn.style.display).toBe('flex');
        log.mockRestore();
    });

    it('hides the button when the foreign resize matches the local term area', () => {
        const entry = makeEntry({ mismatchBtn: makeBtn(true) });
        const app = makeApp(entry);
        const log = vi.spyOn(console, 'log').mockImplementation(() => {});

        processTerminalMessage.call(app, 'sid', {
            type: 'resize', cols: 153, rows: 46, _sender_id: 73,
        }, entry);

        expect(entry.mismatchBtn.style.display).toBe('none');
        log.mockRestore();
    });

    it('hides while an attach-snapshot refresh is in flight', () => {
        const entry = makeEntry({
            lastSeenPtySize: { cols: 120, rows: 40 },
            attachSnapshotRefreshInFlight: true,
            mismatchBtn: makeBtn(true),
        });
        const app = makeApp(entry);

        syncBtn.call(app, 'sid', entry);

        expect(entry.mismatchBtn.style.display).toBe('none');
    });

    it('does not show before e2e is ready or when ws is closed', () => {
        const app = makeApp(makeEntry());
        const e1 = makeEntry({ e2eReady: false, lastSeenPtySize: { cols: 120, rows: 40 } });
        app.terminals.e1 = e1;
        syncBtn.call(app, 'e1', e1);
        expect(e1.mismatchBtn.style.display).toBe('none');

        const e2 = makeEntry({
            lastSeenPtySize: { cols: 120, rows: 40 },
            ws: { readyState: 3 }, // CLOSED
            mismatchBtn: makeBtn(true),
        });
        app.terminals.e2 = e2;
        syncBtn.call(app, 'e2', e2);
        expect(e2.mismatchBtn.style.display).toBe('none');
    });

    it('reassertTerminalSize resets the retry cap, schedules recovery, and hides the button', () => {
        const entry = makeEntry({
            lastSeenPtySize: { cols: 120, rows: 40 },
            attachSnapshotRefreshCount: 2,
            mismatchBtn: makeBtn(true),
        });
        const app = makeApp(entry);

        reassert.call(app);

        expect(app._scheduleAttachSnapshotRefresh).toHaveBeenCalledWith('sid', entry, 'foreign-size-recover');
        expect(entry.attachSnapshotRefreshCount).toBe(0);
        expect(entry.mismatchBtn.style.display).toBe('none');
    });

    it('reassertTerminalSize is a no-op when a target resize is already in flight', () => {
        const entry = makeEntry({
            lastSeenPtySize: { cols: 120, rows: 40 },
            attachSnapshotResizeTarget: { cols: 153, rows: 46, ws: { readyState: 1 } },
        });
        const app = makeApp(entry);

        reassert.call(app);

        expect(app._scheduleAttachSnapshotRefresh).not.toHaveBeenCalled();
    });

    it('reassertTerminalSize is a no-op when there is no current session', () => {
        const entry = makeEntry({ lastSeenPtySize: { cols: 120, rows: 40 } });
        const app = makeApp(entry);
        app.currentSessionId = null;

        reassert.call(app);

        expect(app._scheduleAttachSnapshotRefresh).not.toHaveBeenCalled();
    });
});
