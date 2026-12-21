import { describe, it, expect, vi } from 'vitest';
import { useAttachTimers } from './helpers/attach_snapshot.js';
import { terminal } from './helpers/terminal.js';

function makeCtx() {
    const ctx = {
        terminals: { s1: null },
        _armSnapshotRecoveryWatchdog: terminal._armSnapshotRecoveryWatchdog,
        _e2eCleanup: vi.fn(),
        _openSessionWS: vi.fn(),
        _logObserverDiagnostic: vi.fn(),
        _clearReconnectAttemptTimers: vi.fn(),
        _scheduleReconnect: vi.fn(),
        _startReconnectAttempt: vi.fn(),
        _showReconnectPrompt: vi.fn(),
        _p2p: null,
        currentSessionId: 's1',
    };
    ctx.entry = {
        observer: { lastAckedSeq: 42, resumeResult: 'snapshot_required' },
        e2eReady: false,
        snapshotRecoveryResets: 0,
        ws: { close: vi.fn(), onmessage: null, onclose: null },
    };
    ctx.staleWs = ctx.entry.ws;
    ctx.terminals.s1 = ctx.entry;
    return ctx;
}

describe('snapshot_required recovery watchdog (2026-08-22 prod loop)', () => {
    useAttachTimers();

    it('hard-resets a stalled snapshot_required recovery after 15s', () => {
        const ctx = makeCtx();
        ctx._armSnapshotRecoveryWatchdog('s1', ctx.entry);
        vi.advanceTimersByTime(14999);
        expect(ctx._e2eCleanup).not.toHaveBeenCalled();
        vi.advanceTimersByTime(1);
        expect(ctx._e2eCleanup).toHaveBeenCalledWith('s1');
        expect(ctx.staleWs.close).toHaveBeenCalled();
        expect(ctx._openSessionWS).toHaveBeenCalledWith('s1');
        // The reopened connection leaves with an owning attempt (bounded
        // recovery — round-2 review P1).
        expect(ctx._startReconnectAttempt).toHaveBeenCalledWith('s1', ctx.entry);
        expect(ctx.entry.observer).toEqual({}); // fresh hello, not resume
    });

    it.each([
        ['E2E recovered', ctx => { ctx.entry.e2eReady = true; }],
        ['ack advanced', ctx => { ctx.entry.observer.lastAckedSeq = 43; }],
        ['resume result changed', ctx => { ctx.entry.observer.resumeResult = 'replay'; }],
        ['entry replaced', ctx => { ctx.terminals.s1 = { e2eReady: false, observer: {} }; }],
    ])('skips a stale recovery once %s', (_, recover) => {
        const ctx = makeCtx();
        ctx._armSnapshotRecoveryWatchdog('s1', ctx.entry);
        recover(ctx);
        vi.advanceTimersByTime(15001);
        expect(ctx._e2eCleanup).not.toHaveBeenCalled();
        expect(ctx.staleWs.close).not.toHaveBeenCalled();
        expect(ctx._openSessionWS).not.toHaveBeenCalled();
    });

    it('past the cap hands over to the reconnect loop instead of stopping (bg-recovery deadlock)', () => {
        // 2026-11-09 android field deadlock: the old over-cap bare return
        // left ws=null with no timer/no watchdog — the session stuck on
        // "Reconnecting" forever. Rounds past the cap now soft-reset:
        // channel+WS torn down, reconnect scheduled, keys kept.
        const ctx = makeCtx();
        for (let round = 0; round < 5; round++) {
            // each round: fresh stall state, arm, fire
            ctx.entry.observer = { lastAckedSeq: 100, resumeResult: 'snapshot_required' };
            ctx.entry.ws = { close: vi.fn(), onmessage: null, onclose: null };
            ctx._armSnapshotRecoveryWatchdog('s1', ctx.entry);
            vi.advanceTimersByTime(15001);
            // the reset path clears the observer; restore a stalled one for the next round
        }
        // Rounds 1-3 hard-reset (fresh WS)…
        expect(ctx._openSessionWS).toHaveBeenCalledTimes(3);
        expect(ctx._e2eCleanup).toHaveBeenCalledTimes(3);
        // …rounds 4-5 soft-reset: no more key teardown, recovery handed
        // to the reconnect loop with the Retry prompt surfaced.
        expect(ctx._scheduleReconnect).toHaveBeenCalledTimes(2);
        expect(ctx._showReconnectPrompt).toHaveBeenCalledTimes(2);
        expect(ctx.entry.snapshotRecoveryResets).toBe(5);
        expect(ctx.entry.e2eReady).toBe(false);
    });

    it('re-arming replaces the pending timer (no double fire)', () => {
        const ctx = makeCtx();
        ctx._armSnapshotRecoveryWatchdog('s1', ctx.entry);
        ctx._armSnapshotRecoveryWatchdog('s1', ctx.entry);
        vi.advanceTimersByTime(15001);
        expect(ctx._e2eCleanup).toHaveBeenCalledTimes(1);
    });

    it.each([
        [3, 'snapshot_required', 1],
        [2, 'replay', 0],
    ])('arms recovery for a %i (%s) resume result %i times', (result, name, expected) => {
        const ctx = makeCtx();
        const { entry } = ctx;
        entry.observer = {};
        Object.assign(ctx, {
            _Proto: { ObserverResumeResult: { SNAPSHOT_REQUIRED: 3, REPLAY: 2 } },
            _e2e: { s1: { currentKey: {} } },
            _appendSessionLoadingStep: vi.fn(),
            _terminalT: key => key,
            _syncSessionLoadingVisibility: vi.fn(),
            _scheduleAttachSnapshotRefresh: vi.fn(),
        });
        terminal._handleObserverHelloAck.call(ctx, 's1', entry, entry.ws, { result });
        expect(entry.observer.resumeResult).toBe(name);
        expect(ctx._scheduleAttachSnapshotRefresh).toHaveBeenCalledTimes(expected);
        if (expected) {
            expect(ctx._scheduleAttachSnapshotRefresh).toHaveBeenCalledWith('s1', entry, 'observer-resume-snapshot');
        }
        vi.advanceTimersByTime(15000);
        expect(ctx._openSessionWS).toHaveBeenCalledTimes(expected);
    });
});
