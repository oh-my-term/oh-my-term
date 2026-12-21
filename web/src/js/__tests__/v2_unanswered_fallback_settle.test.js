import { describe, it, expect, vi } from 'vitest';
import { pendingRefresh, useAttachTimers } from './helpers/attach_snapshot.js';
import { terminal } from './helpers/terminal.js';

describe('v2-unanswered legacy fallback settle', () => {
    useAttachTimers();

    it('releases the attach wait when the queue refuses the send', () => {
        const { app, entry, expectSettled } = pendingRefresh({ sendResult: false });
        app._onSnapshotV2Unanswered('sid', entry, 'deadline');
        expect(app._sendRefresh).toHaveBeenCalledWith('sid', 256 * 1024, entry.ws, expect.any(Function));
        expectSettled();
        const rec = app._recordTerminalOperation.mock.calls[0];
        expect(rec[1]).toBe('attach-snapshot-refresh');
        expect(rec[2].phase).toBe('v2-unanswered-legacy-fallback');
        expect(rec[2].extra).toMatchObject({ reason: 'deadline', sent: false });
    });

    it('keeps the wait armed until the legacy answer arrives', () => {
        const { app, entry, clear } = pendingRefresh();
        app._onSnapshotV2Unanswered('sid', entry, 'deadline');
        expect(entry.attachSnapshotRefreshInFlight).toBe(true);
        expect(entry.attachSnapshotRefreshFollowupPending).toBe(true);
        expect(clear).not.toHaveBeenCalled();
        expect(app._syncSessionLoadingVisibility).not.toHaveBeenCalled();
        expect(app._recordTerminalOperation.mock.calls[0][2].extra.sent).toBe(true);
    });

    it('settles asynchronous failure without clearing a newer attach', () => {
        const { app, entry, expectSettled } = pendingRefresh();
        app._onSnapshotV2Unanswered('sid', entry, 'deadline');
        const settle = app._sendRefresh.mock.calls[0][3];
        expect(entry.attachSnapshotRefreshInFlight).toBe(true);
        settle(false, 'encrypt-failed');
        expectSettled();

        entry.attachSnapshotRefreshInFlight = true;
        entry.__v2FallbackAttempt++;
        settle(false, 'late');
        expect(entry.attachSnapshotRefreshInFlight).toBe(true);
        expect(app._syncSessionLoadingVisibility).toHaveBeenCalledTimes(1);
    });

    it.each([false, true])('uses V2 for geometry followup only after confirmation (%s)', confirmed => {
        const request = vi.fn(() => 'v2');
        const entry = {
            ws: { readyState: WebSocket.OPEN },
            snapshotV2: { v2Confirmed: confirmed, request },
        };
        const app = {
            terminals: { sid: entry },
            _snapshotV2TryRequest: (_sid, e, reason) => e.snapshotV2.request(reason),
            _sendRefresh: vi.fn(() => true),
            _recordTerminalOperation: vi.fn(),
            _emitCdpEvent: vi.fn(),
        };
        terminal._sendAttachSnapshotRefresh.call(app, 'sid', entry, 'attach-followup', 1);
        if (confirmed) {
            expect(request).toHaveBeenCalledExactlyOnceWith('attach-followup');
            expect(app._sendRefresh).not.toHaveBeenCalled();
        } else {
            expect(request).not.toHaveBeenCalled();
            expect(app._sendRefresh).toHaveBeenCalledExactlyOnceWith('sid', 256 * 1024, entry.ws);
        }
    });

    it.each([
        ['no pending attach', (_, entry) => { entry.attachSnapshotRefreshInFlight = false; }],
        ['stale entry', app => { delete app.terminals.sid; }],
        ['socket connecting', (_, entry) => { entry.ws.readyState = WebSocket.CONNECTING; }],
    ])('skips the fallback for %s', (_, arrange) => {
        const { app, entry } = pendingRefresh();
        arrange(app, entry);
        app._onSnapshotV2Unanswered('sid', entry, 'deadline');
        expect(app._sendRefresh).not.toHaveBeenCalled();
        expect(app._syncSessionLoadingVisibility).not.toHaveBeenCalled();
    });
});
