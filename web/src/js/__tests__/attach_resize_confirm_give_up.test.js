import { describe, it, expect, vi } from 'vitest';
import { useAttachTimers } from './helpers/attach_snapshot.js';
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
        lastSeenPtySize: { cols: 120, rows: 40 },
        scheduler: {
            recordResizeRequested: vi.fn(() => true),
        },
        attachSnapshotRefreshInFlight: true,
        attachSnapshotRefreshFollowupPending: true,
        attachSnapshotResizeTarget: null,
        ...overrides,
    };
}

// Issue #93: when omtc never confirms the attach resize (its PTY resize
// failed — omtc suppresses the confirmation), the 1s retry loop must give
// up after _attachResizeConfirmMaxAttempts sends, unlock the refresh
// in-flight gate, and surface the recover-size button — instead of keeping
// the session loading gate true until the 15s reconnect-attempt timeout
// tears the WebSocket down in a loop.
describe('attach resize confirmation give-up cap', () => {
    useAttachTimers();

    function makeApp(entry) {
        return {
            currentSessionId: 'sid',
            terminals: { sid: entry },
            _attachResizeConfirmMaxAttempts: 5,
            _sendResize: vi.fn(() => true),
            _sendAttachSnapshotRefresh: vi.fn(() => true),
            _recordTerminalOperation: vi.fn(),
            _syncSessionLoadingVisibility: vi.fn(),
            _clearAttachSnapshotResizeTarget: terminal._clearAttachSnapshotResizeTarget,
            _syncForeignSizeMismatchButton: vi.fn(terminal._syncForeignSizeMismatchButton),
            _sendAttachSnapshotResizeTarget: terminal._sendAttachSnapshotResizeTarget,
        };
    }

    function makeTarget(entry) {
        return {
            cols: 153, rows: 46, reason: 'e2e-rekey',
            refreshCount: 1, ws: entry.ws, attempts: 0, retryTimer: null,
        };
    }

    it('gives up after the tick cap, clears the target, unlocks every gate, and pulls a refresh-only snapshot', () => {
        const entry = makeEntry();
        const app = makeApp(entry);
        const target = makeTarget(entry);
        entry.attachSnapshotResizeTarget = target;

        expect(app._sendAttachSnapshotResizeTarget('sid', entry, target)).toBe(true);
        expect(app._sendResize).toHaveBeenCalledTimes(1);

        // 4 more timer-driven ticks attempt resends; attempts count ticks
        // (not successful sends): 4 ticks so far, one below the cap of 5.
        for (let i = 0; i < 4; i++) vi.advanceTimersByTime(1000);
        expect(app._sendResize).toHaveBeenCalledTimes(5);
        expect(target.attempts).toBe(4);
        expect(entry.attachSnapshotResizeTarget).toBe(target);

        // The next 1s tick hits the cap: no further resize, target cleared,
        // every in-flight gate (followupPending included) unlocked, and one
        // refresh-only snapshot requested so its #174 geometry confirmation
        // can re-anchor lastSeenPtySize.
        vi.advanceTimersByTime(1000);
        expect(app._sendResize).toHaveBeenCalledTimes(5);
        expect(entry.attachSnapshotResizeTarget).toBeNull();
        expect(entry.attachSnapshotRefreshInFlight).toBe(false);
        expect(entry.attachSnapshotRefreshFollowupPending).toBe(false);
        expect(app._sendAttachSnapshotRefresh).toHaveBeenCalledWith(
            'sid', entry, 'e2e-rekey', 1,
        );
        expect(app._syncSessionLoadingVisibility).toHaveBeenCalledWith('sid', entry);
        expect(app._syncForeignSizeMismatchButton).toHaveBeenCalledWith('sid', entry);

        const phases = app._recordTerminalOperation.mock.calls
            .map((c) => c[2] && c[2].phase);
        expect(phases).toContain('resize-confirmation-gave-up');
        // Button condition: term (153x46) != lastSeenPtySize (120x40), ws
        // open, no target/in-flight → lights up as the manual way out.
        expect(entry.mismatchBtn.style.display).toBe('flex');

        // No further timers keep the loop alive.
        expect(vi.getTimerCount()).toBe(0);
    });

    it('still reaches the cap when every send fails (tick-based counting)', () => {
        // #93 variant: WS stays OPEN but _sendResize keeps failing (e.g.
        // mid-rekey with no session key). Successful-send counting would
        // freeze attempts at 0 and loop forever.
        const entry = makeEntry();
        const app = makeApp(entry);
        app._sendResize = vi.fn(() => false);
        const target = makeTarget(entry);
        entry.attachSnapshotResizeTarget = target;

        app._sendAttachSnapshotResizeTarget('sid', entry, target);
        for (let i = 0; i < 5; i++) vi.advanceTimersByTime(1000);

        // Initial send + 4 resend ticks; the 5th tick hits the cap and
        // gives up instead of sending again.
        expect(app._sendResize).toHaveBeenCalledTimes(5);
        expect(entry.attachSnapshotResizeTarget).toBeNull();
        expect(entry.attachSnapshotRefreshInFlight).toBe(false);
        expect(vi.getTimerCount()).toBe(0);
    });

    it('still completes normally when the confirmation arrives inside the retry window', () => {
        const entry = makeEntry();
        const app = makeApp(entry);
        const target = makeTarget(entry);
        entry.attachSnapshotResizeTarget = target;

        app._sendAttachSnapshotResizeTarget('sid', entry, target);
        // Confirmation arrives after two sends: the resize handler clears
        // the target (simulated by the real clear helper + a WS-close-style
        // teardown of the retry timer).
        vi.advanceTimersByTime(1000);
        app._clearAttachSnapshotResizeTarget(entry);

        // Timer guard sees no matching target and stops resending.
        vi.advanceTimersByTime(5000);
        expect(app._sendResize).toHaveBeenCalledTimes(2);
        expect(entry.attachSnapshotResizeTarget).toBeNull();
        expect(app._sendAttachSnapshotRefresh).not.toHaveBeenCalled();
    });
});
