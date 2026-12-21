import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { terminal } from './helpers/terminal.js';

describe('_scheduleReconnect disposes the stale snapshot replay', () => {
    beforeEach(() => vi.useFakeTimers());
    afterEach(() => vi.useRealTimers());

    function makeCtx(entry) {
        return {
            terminals: { s1: entry },
            currentSessionId: null,
            _showReconnectPrompt: vi.fn(),
            _startReconnectCountdownTicker: vi.fn(),
            _stopReconnectCountdownTicker: vi.fn(),
            _startReconnectAttempt: vi.fn(),
            _attachSession: vi.fn(),
        };
    }

    it('disposes and detaches a stale replay before scheduling the retry', () => {
        const entry = {
            ended: false,
            reconnectAttempt: 3,
            reconnectRetryAt: null,
            reconnectTimer: null,
            snapshotReplay: { phase: 'snapshot_pending', dispose: vi.fn() },
        };
        const ctx = makeCtx(entry);
        const replayStub = entry.snapshotReplay;
        terminal._scheduleReconnect.call(ctx, 's1');
        expect(replayStub.dispose).toHaveBeenCalledTimes(1);
        expect(entry.snapshotReplay).toBeNull();
        expect(entry.reconnectTimer).not.toBeNull();
        vi.advanceTimersByTime(3999);
        expect(ctx._attachSession).not.toHaveBeenCalled();
        vi.advanceTimersByTime(1);
        expect(ctx._startReconnectAttempt).toHaveBeenCalledWith('s1', entry);
        expect(ctx._attachSession).toHaveBeenCalledWith('s1');
    });

    it('is a no-op for an entry without a replay', () => {
        const entry = {
            ended: false,
            reconnectAttempt: 1,
            reconnectRetryAt: null,
            reconnectTimer: null,
        };
        const ctx = makeCtx(entry);
        terminal._scheduleReconnect.call(ctx, 's1');
        expect(entry.snapshotReplay).toBeNull();
        expect(entry.reconnectTimer).not.toBeNull();
    });

    it('does nothing when the session already ended', () => {
        const entry = {
            ended: true,
            snapshotReplay: { phase: 'live', dispose: vi.fn() },
        };
        const ctx = makeCtx(entry);
        terminal._scheduleReconnect.call(ctx, 's1');
        expect(entry.snapshotReplay.dispose).not.toHaveBeenCalled();
    });
});
