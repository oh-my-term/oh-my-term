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
        // The #174 blind spot: this surface never observed any resize
        // broadcast (resume came back snapshot_required after the observer
        // window truncated), so lastSeenPtySize is unknown.
        lastSeenPtySize: null,
        scheduler: {
            confirmPtyGeometry: vi.fn(() => true),
        },
        attachSnapshotResizeTarget: null,
        attachSnapshotRefreshScheduled: false,
        attachSnapshotRefreshInFlight: false,
        ...overrides,
    };
}

describe('snapshot applied-geometry report (issue #174)', () => {
    const syncBtn = terminal._syncForeignSizeMismatchButton;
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

    function makeApp(entry) {
        const app = {
            currentSessionId: 'sid',
            terminals: { sid: entry },
            _recordTerminalOperation: vi.fn(),
            _sendAttachSnapshotRefresh: vi.fn(() => true),
            _sendAttachSnapshotResizeTarget: vi.fn(),
            _clearAttachSnapshotResizeTarget: vi.fn((e) => {
                e.attachSnapshotResizeTarget = null;
            }),
            _syncSessionLoadingVisibility: vi.fn(),
        };
        app._syncForeignSizeMismatchButton = (...args) => syncBtn.call(app, ...args);
        return app;
    }

    it('re-anchors lastSeenPtySize, confirms scheduler geometry, and lights the recover button after a snapshot confirmation', () => {
        // omtc appends a senderId=0 resize frame right after the snapshot
        // chunks (omtc cmd_terminal snapshot_result). A surface that missed
        // every resize broadcast must recover its geometry knowledge here.
        const entry = makeEntry();
        const app = makeApp(entry);
        const log = vi.spyOn(console, 'log').mockImplementation(() => {});

        processTerminalMessage.call(app, 'sid', {
            type: 'resize', cols: 120, rows: 40, _sender_id: 0,
        }, entry);

        expect(entry.lastSeenPtySize).toEqual({ cols: 120, rows: 40 });
        expect(entry.scheduler.confirmPtyGeometry).toHaveBeenCalledWith(120, 40);
        expect(entry.mismatchBtn.style.display).toBe('flex');
        log.mockRestore();
    });

    it('keeps a pending attach resize target when the snapshot confirmation reports a different size', () => {
        // Attach refresh armed a target (153x46) and waits for its resize
        // confirmation. The snapshot confirmation arrives first carrying the
        // CURRENT PTY size (120x40): it must not clear or retarget the
        // pending target (term == target), but lastSeenPtySize still
        // re-anchors so the recover button can light once the target is
        // abandoned.
        const entry = makeEntry({
            attachSnapshotRefreshInFlight: true,
            attachSnapshotResizeTarget: {
                cols: 153, rows: 46, reason: 'e2e-rekey',
                refreshCount: 1, ws: null, attempts: 1, retryTimer: null,
            },
        });
        // target.ws must equal entry.ws for the matching branch to engage.
        entry.attachSnapshotResizeTarget.ws = entry.ws;
        const app = makeApp(entry);
        const log = vi.spyOn(console, 'log').mockImplementation(() => {});

        processTerminalMessage.call(app, 'sid', {
            type: 'resize', cols: 120, rows: 40, _sender_id: 0,
        }, entry);

        expect(entry.attachSnapshotResizeTarget).not.toBeNull();
        expect(app._clearAttachSnapshotResizeTarget).not.toHaveBeenCalled();
        expect(app._sendAttachSnapshotRefresh).not.toHaveBeenCalled();
        expect(app._sendAttachSnapshotResizeTarget).not.toHaveBeenCalled();
        expect(entry.lastSeenPtySize).toEqual({ cols: 120, rows: 40 });
        expect(entry.scheduler.confirmPtyGeometry).toHaveBeenCalledWith(120, 40);
        log.mockRestore();
    });

    it('clears the target and requests the refresh when the snapshot confirmation matches it', () => {
        // When the pending target IS the applied geometry, the snapshot
        // confirmation doubles as the resize confirmation: clear the target
        // and pull a snapshot rendered at the right size.
        const entry = makeEntry({
            attachSnapshotRefreshInFlight: true,
            attachSnapshotResizeTarget: {
                cols: 153, rows: 46, reason: 'e2e-rekey',
                refreshCount: 1, ws: null, attempts: 1, retryTimer: null,
            },
        });
        entry.attachSnapshotResizeTarget.ws = entry.ws;
        const app = makeApp(entry);
        const log = vi.spyOn(console, 'log').mockImplementation(() => {});

        processTerminalMessage.call(app, 'sid', {
            type: 'resize', cols: 153, rows: 46, _sender_id: 0,
        }, entry);

        expect(app._clearAttachSnapshotResizeTarget).toHaveBeenCalledWith(entry);
        expect(app._sendAttachSnapshotRefresh).toHaveBeenCalledWith(
            'sid', entry, 'e2e-rekey', 1,
        );
        expect(entry.lastSeenPtySize).toEqual({ cols: 153, rows: 46 });
        log.mockRestore();
    });

    it('hides the recover button when the snapshot geometry already matches the local grid', () => {
        // Same-size snapshots (the common case on a healthy single observer)
        // must not surface the button.
        const entry = makeEntry({ mismatchBtn: makeBtn(true) });
        const app = makeApp(entry);
        const log = vi.spyOn(console, 'log').mockImplementation(() => {});

        processTerminalMessage.call(app, 'sid', {
            type: 'resize', cols: 153, rows: 46, _sender_id: 0,
        }, entry);

        expect(entry.lastSeenPtySize).toEqual({ cols: 153, rows: 46 });
        expect(entry.mismatchBtn.style.display).toBe('none');
        log.mockRestore();
    });
});
