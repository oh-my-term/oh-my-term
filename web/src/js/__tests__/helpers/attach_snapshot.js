import { afterEach, beforeEach, expect, vi } from 'vitest';
import { terminal } from './terminal.js';

export function useAttachTimers() {
    beforeEach(() => {
        vi.useFakeTimers();
        vi.stubGlobal('WebSocket', { OPEN: 1, CONNECTING: 0 });
    });
    afterEach(() => {
        vi.restoreAllMocks();
        vi.useRealTimers();
        vi.unstubAllGlobals();
    });
}

export function makeScheduler({ matches = false, ...size } = {}) {
    return {
        flush: vi.fn(),
        isVisible: vi.fn(() => true),
        ...size,
        matchesConfirmedPtyGeometry: vi.fn(() => matches),
        confirmPtyGeometry: vi.fn(() => true),
        recordResizeRequested: vi.fn(() => true),
    };
}

export function makeAttachEntry({
    matches = false,
    scheduler = makeScheduler({ matches, lastCols: 153, lastRows: 46 }),
    ...overrides
} = {}) {
    return {
        e2eReady: true,
        ws: { readyState: 1 },
        term: { cols: 153, rows: 46 },
        scheduler,
        snapshotReplay: { phase: 'live' },
        attachSnapshotRefreshScheduled: false,
        attachSnapshotRefreshSent: false,
        attachSnapshotRefreshCount: 0,
        attachSnapshotRefreshFollowupPending: false,
        attachSnapshotRefreshInFlight: false,
        needsResizeOnShow: false,
        ...overrides,
    };
}

export function makeAttachApp(entry, overrides = {}) {
    return {
        terminals: { sid: entry },
        _recordTerminalOperation: vi.fn(),
        _sendResize: vi.fn(() => true),
        _sendRefresh: vi.fn(() => true),
        _emitCdpEvent: vi.fn(),
        _syncSessionLoadingVisibility: vi.fn(),
        _syncForeignSizeMismatchButton: vi.fn(),
        _omtcSupportsPtyResizeConfirmation: vi.fn(() => true),
        _sendAttachSnapshotRefresh: terminal._sendAttachSnapshotRefresh,
        _sendLegacyAttachSnapshotRefresh: terminal._sendLegacyAttachSnapshotRefresh,
        _clearAttachSnapshotResizeTarget: terminal._clearAttachSnapshotResizeTarget,
        _sendAttachSnapshotResizeTarget: terminal._sendAttachSnapshotResizeTarget,
        _scheduleAttachSnapshotRefresh: terminal._scheduleAttachSnapshotRefresh,
        reassertTerminalSize: terminal.reassertTerminalSize,
        ...overrides,
    };
}

// Both legacy fallbacks retain the attach wait until an answer or a failed send.
export function pendingRefresh({ entry = { ws: { readyState: WebSocket.OPEN } }, sendResult = true } = {}) {
    const timeout = vi.fn();
    const timer = setTimeout(timeout, 1000);
    const clear = vi.spyOn(globalThis, 'clearTimeout');
    Object.assign(entry, {
        attachSnapshotRefreshInFlight: true,
        attachSnapshotRefreshFollowupPending: true,
        attachSnapshotRefreshScheduled: true,
        attachSnapshotRefreshTimer: timer,
    });
    const app = {
        terminals: { sid: entry },
        _sendRefresh: vi.fn(() => sendResult),
        _recordTerminalOperation: vi.fn(),
        _syncSessionLoadingVisibility: vi.fn(),
        _settleAttachRefreshFailure: terminal._settleAttachRefreshFailure,
        _onSnapshotV2FormatDowngrade: terminal._onSnapshotV2FormatDowngrade,
        _onSnapshotV2Unanswered: terminal._onSnapshotV2Unanswered,
    };
    function expectSettled() {
        expect(entry.attachSnapshotRefreshInFlight).toBe(false);
        expect(entry.attachSnapshotRefreshFollowupPending).toBe(false);
        expect(entry.attachSnapshotRefreshScheduled).toBe(false);
        expect(entry.attachSnapshotRefreshTimer).toBeNull();
        expect(clear).toHaveBeenCalledExactlyOnceWith(timer);
        expect(app._syncSessionLoadingVisibility).toHaveBeenCalledExactlyOnceWith('sid', entry);
        vi.advanceTimersByTime(1000);
        expect(timeout).not.toHaveBeenCalled();
    }
    return { app, entry, clear, expectSettled };
}
