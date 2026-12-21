// @vitest-environment jsdom
// Background→foreground recovery deadlock (2026-11-09 android field report):
// 1. the snapshot-recovery watchdog used to bare-return past its 3-reset cap,
//    leaving ws=null with no timer/no watchdog/no attempt — the session stuck
//    on "Reconnecting" forever (field: resets=4, zero TCP sockets). The cap
//    branch now soft-resets: hand recovery back to the reconnect loop, gated
//    one-shot 60s backstop, keys kept.
// 2. mobile shells tear P2P state down on visibilitychange hidden (negotiating
//    included) and gate grant queries/consumption while suspended; visible
//    re-opens a grant round for healthy sessions. Platform detection is LIVE
//    (late shell-info injection must not permanently misjudge).
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { readFileSync } from 'fs';
import { dirname, join } from 'path';
import { fileURLToPath } from 'url';

const here = dirname(fileURLToPath(import.meta.url));
const terminalSource = readFileSync(join(here, '..', 'terminal.js'), 'utf8');

function terminalAppClass() {
    return new Function(`return class TestTerminalApp {
        constructor() {
            this.terminals = {};
            this.currentSessionId = null;
            this._shellInfo = null;
            this._p2p = null;
            this._e2e = {};
        }
        ${terminalSource}
    }`)();
}

function setHidden(hidden) {
    Object.defineProperty(document, 'hidden', {
        get: () => hidden,
        configurable: true,
    });
}

// Minimal P2P double whose close() exercises the REAL re-entry shape: the
// terminal's onStateChange('relay') hook fires synchronously (that path can
// abort attempts / schedule reconnects — the detaching guard exists for it).
class FakeP2pClient {
    constructor(opts) {
        this.opts = opts;
        this.closed = [];
        this.onGrantCalls = [];
        this._activeSid = null;
        this._states = new Map();
    }
    static available() { return true; }
    isActive(sid) { return this._activeSid === sid; }
    close(sid) {
        this.closed.push(sid);
        try {
            this.opts && this.opts.onStateChange && this.opts.onStateChange(sid, 'relay', 'closed');
        } catch (e) { /* guard under test must absorb it */ }
    }
    onGrant(sid, grant) { this.onGrantCalls.push([sid, grant]); }
    reopen() {}
    state(sid) { return this._states.get(sid) || null; }
    _put(sid, s) { this._states.set(sid, s); }
}

describe('snapshot recovery watchdog (bg-recovery deadlock fix)', () => {
    let app;
    let entry;
    let fakeWs;
    const sid = 'sess-1';

    beforeEach(() => {
        vi.useFakeTimers();
        document.body.innerHTML = '';
        const App = terminalAppClass();
        app = new App();
        app._logObserverDiagnostic = vi.fn();
        app._e2eCleanup = vi.fn();
        app._openSessionWS = vi.fn();
        app._startReconnectAttempt = vi.fn();
        app._scheduleReconnect = vi.fn();
        app._showReconnectPrompt = vi.fn();
        app._p2p = new FakeP2pClient({
            onStateChange: () => app._p2pRecheckDisconnectedUi?.(sid),
        });
        app.currentSessionId = sid;
        fakeWs = {
            onopen: null, onmessage: null, onclose: null, close: vi.fn(),
        };
        entry = {
            ws: fakeWs,
            e2eReady: false,
            observer: { resumeResult: 'snapshot_required', lastAckedSeq: 0 },
            snapshotRecoveryResets: 3,
        };
        app.terminals[sid] = entry;
    });

    afterEach(() => {
        vi.useRealTimers();
        setHidden(false);
    });

    it('past the cap the watchdog soft-resets instead of giving up', () => {
        app._armSnapshotRecoveryWatchdog(sid, entry);
        vi.advanceTimersByTime(15000);
        expect(entry.snapshotRecoveryResets).toBe(4);
        expect(app._p2p.closed).toEqual([sid]);
        expect(entry.ws).toBeNull();
        expect(fakeWs.close).toHaveBeenCalled();
        expect(fakeWs.onclose).toBeNull();
        // Exactly ONE schedule — the close() re-entry (onStateChange →
        // recheck) must not double-fire under the detaching guard.
        expect(app._scheduleReconnect).toHaveBeenCalledTimes(1);
        expect(app._showReconnectPrompt).toHaveBeenCalledTimes(1);
        expect(app._e2eCleanup).not.toHaveBeenCalled();
        expect(entry.observer.resumeResult).toBe('snapshot_required');
        expect(entry.detaching).toBe(false);
    });

    it('the gated backstop does not barge in on a live recovery owner', () => {
        app._armSnapshotRecoveryWatchdog(sid, entry);
        vi.advanceTimersByTime(15000);
        // A recovery owner exists (the real scheduler arms reconnectTimer;
        // simulate that) → the one-shot backstop must stand down.
        entry.reconnectTimer = setTimeout(() => {}, 5000);
        vi.advanceTimersByTime(60000);
        expect(app._scheduleReconnect).toHaveBeenCalledTimes(1);
    });

    it('the gated backstop nudges the no-owner terminal state once', () => {
        app._armSnapshotRecoveryWatchdog(sid, entry);
        vi.advanceTimersByTime(15000);
        // Terminal state: ws null, scheduler spy armed no timer, no attempt
        // (the exact field-deadlock shape) → the backstop nudges once.
        expect(entry.ws).toBeNull();
        vi.advanceTimersByTime(60000);
        expect(app._scheduleReconnect).toHaveBeenCalledTimes(2);
        // One-shot: it does not self-perpetuate.
        vi.advanceTimersByTime(120000);
        expect(app._scheduleReconnect).toHaveBeenCalledTimes(2);
    });

    it('an old watchdog stands down when a newer connection took over', () => {
        app._armSnapshotRecoveryWatchdog(sid, entry);
        // A reconnect replaced the ws AFTER arming — the new connection's
        // own machinery owns recovery now.
        const newWs = { onopen: null, onmessage: null, onclose: null, close: vi.fn() };
        entry.ws = newWs;
        vi.advanceTimersByTime(15000);
        expect(app._e2eCleanup).not.toHaveBeenCalled();
        expect(app._scheduleReconnect).not.toHaveBeenCalled();
        expect(newWs.close).not.toHaveBeenCalled();
    });

    it('a watchdog armed with no ws never arms (r3: null-ws window)', () => {
        entry.ws = null;
        app._armSnapshotRecoveryWatchdog(sid, entry);
        expect(entry.snapshotRecoveryTimer).toBeFalsy();
        vi.advanceTimersByTime(30000);
        expect(app._e2eCleanup).not.toHaveBeenCalled();
        expect(app._scheduleReconnect).not.toHaveBeenCalled();
    });

    it('ws→null with a pending reconnect timer: the old callback stands down', () => {
        // r3 reproduced timeline: attempt timeout nulls the ws and arms a
        // VALID reconnect timer; the stale watchdog must neither bump
        // resets nor cancel that timer.
        app._armSnapshotRecoveryWatchdog(sid, entry);
        entry.ws = null;
        const validTimer = setTimeout(() => {}, 8000);
        entry.reconnectTimer = validTimer;
        vi.advanceTimersByTime(15000);
        expect(entry.snapshotRecoveryResets).toBe(3); // unchanged
        expect(app._scheduleReconnect).not.toHaveBeenCalled();
        expect(app._e2eCleanup).not.toHaveBeenCalled();
        expect(entry.reconnectTimer).toBe(validTimer); // NOT cleared
    });

    it('within the cap the hard reset arms a bounded attempt before reopening', () => {
        entry.snapshotRecoveryResets = 0;
        const staleCb = vi.fn();
        entry.reconnectTimer = setTimeout(staleCb, 20000);
        app._armSnapshotRecoveryWatchdog(sid, entry);
        vi.advanceTimersByTime(15000);
        expect(entry.snapshotRecoveryResets).toBe(1);
        expect(app._e2eCleanup).toHaveBeenCalledWith(sid);
        expect(entry.observer).toEqual({});
        // The reopened connection MUST leave with an owning attempt (15s
        // timeout) — a bare _openSessionWS can hang in helloPending with
        // no recovery owner (round-2 review P1).
        expect(app._startReconnectAttempt).toHaveBeenCalledWith(sid, entry);
        expect(app._openSessionWS).toHaveBeenCalledWith(sid);
        // Order matters (r3): the attempt (owner + 15s timeout) must be
        // running BEFORE the socket opens.
        const attemptOrder = app._startReconnectAttempt.mock.invocationCallOrder[0];
        const openOrder = app._openSessionWS.mock.invocationCallOrder[0];
        expect(attemptOrder).toBeLessThan(openOrder);
        expect(entry.reconnectTimer).toBeNull();
        vi.advanceTimersByTime(10000);
        expect(staleCb).not.toHaveBeenCalled();
    });

    it('the budget refills only on real recovery completion', () => {
        entry.snapshotRecoveryResets = 4;
        entry.e2eStatus = 'pending';
        entry.observer = { resumeResult: 'replay', helloPending: false };
        app._e2e[sid] = { currentKey: {} };
        app._appendSessionLoadingStep = vi.fn();
        app._e2eBindStallRecovery = vi.fn();
        app._syncSessionLoadingVisibility = vi.fn();
        app._promoteObserverResumeReady(sid, entry);
        // Promote happens at heartbeat time, BEFORE the replay/snapshot
        // actually settles — it must NOT refill the budget.
        expect(entry.snapshotRecoveryResets).toBe(4);
        // replayDone with a snapshot still in flight neither refills…
        entry.observer = { replayDone: false, lastAckedSeq: 0 };
        entry.snapshotReplay = { phase: 'snapshot_pending' };
        app._handleObserverReplayDone(sid, entry, { ackedSeq: 1, channelId: null, connectionEpoch: null });
        expect(entry.snapshotRecoveryResets).toBe(4);
        // …a settled replay (no pending snapshot) does.
        entry.snapshotReplay = { phase: 'live' };
        app._handleObserverReplayDone(sid, entry, { ackedSeq: 2, channelId: null, connectionEpoch: null });
        expect(entry.snapshotRecoveryResets).toBe(0);
    });
});

describe('mobile background P2P suspension (visibilitychange)', () => {
    let app;
    let entry;
    let client;
    let visHandler = null;
    const sid = 'sess-1';

    function captureVisHandler() {
        const orig = document.addEventListener.bind(document);
        document.addEventListener = (type, handler, ...rest) => {
            if (type === 'visibilitychange') visHandler = handler;
            return orig(type, handler, ...rest);
        };
    }

    function initApp(platform) {
        const App = terminalAppClass();
        app = new App();
        app._shellInfo = platform ? { platform } : null;
        app._sendFrame = vi.fn();
        app._Proto = { MsgType: { TYPE_P2P_GRANT: 55 } };
        app._p2pAllowedForSession = () => true;
        globalThis.omtResolveTauriInvoke = (win) => win.__OMT_SHELL_INVOKE__ || null;
        window.__OMT_SHELL_INVOKE__ = () => {};
        window.__TAURI__ = { core: { Channel: class {} } };
        window.__omtP2p = { P2pClient: FakeP2pClient };
        app._initP2p();
        client = app._p2p;
        entry = {
            ws: { onopen: null, onmessage: null, onclose: null, close: vi.fn(), readyState: 1 },
            e2eReady: true,
        };
        app.terminals[sid] = entry;
        app._e2e[sid] = { currentKey: {} };
    }

    beforeEach(() => {
        vi.useFakeTimers();
        document.body.innerHTML = '';
        captureVisHandler();
    });

    afterEach(() => {
        vi.useRealTimers();
        setHidden(false);
        if (visHandler) document.removeEventListener('visibilitychange', visHandler);
        visHandler = null;
        delete window.__omtP2p;
        delete window.__TAURI__;
        delete window.__OMT_SHELL_INVOKE__;
    });

    it('android hidden tears down active AND negotiating channels, gates grants', () => {
        initApp('android');
        client._activeSid = sid;
        client._put(sid, { phase: 'active', closed: false });
        setHidden(true);
        document.dispatchEvent(new Event('visibilitychange'));
        expect(client.closed).toEqual([sid]);
        expect(app._p2pBackgroundSuspended).toBe(true);
        app._maybeQueryP2pGrant(sid);
        expect(app._sendFrame).not.toHaveBeenCalled();
        app._handleP2pGrant(sid, { status: 'grant' });
        expect(client.onGrantCalls).toEqual([]);
    });

    it('hidden also closes a mid-negotiation channel', () => {
        initApp('android');
        client._put(sid, { phase: 'negotiating', closed: false });
        setHidden(true);
        document.dispatchEvent(new Event('visibilitychange'));
        expect(client.closed).toEqual([sid]);
    });

    it('late shell-info injection still detects the mobile platform (live check)', () => {
        initApp(null); // _initP2p ran BEFORE the shell injected its info
        app._shellInfo = { platform: 'android' };
        client._activeSid = sid;
        client._put(sid, { phase: 'active', closed: false });
        setHidden(true);
        document.dispatchEvent(new Event('visibilitychange'));
        expect(client.closed).toEqual([sid]);
    });

    it('android hidden→visible re-opens a grant round for healthy sessions', () => {
        initApp('android');
        client._activeSid = sid;
        client._put(sid, { phase: 'active', closed: false });
        setHidden(true);
        document.dispatchEvent(new Event('visibilitychange'));
        expect(client.closed).toEqual([sid]);
        const spy = vi.spyOn(app, '_maybeQueryP2pGrant');
        setHidden(false);
        document.dispatchEvent(new Event('visibilitychange'));
        expect(app._p2pBackgroundSuspended).toBe(false);
        expect(spy).toHaveBeenCalledWith(sid);
        // Un-suspended: the query path works again (tombstone lifted).
        app._maybeQueryP2pGrant(sid);
        expect(app._sendFrame).toHaveBeenCalled();
    });

    it('the visibility listener registers once across P2P re-inits', () => {
        initApp('android');
        app._initP2p(); // preference toggle re-runs _initP2p
        const spy = vi.spyOn(app, '_maybeQueryP2pGrant');
        setHidden(false);
        document.dispatchEvent(new Event('visibilitychange'));
        expect(spy).toHaveBeenCalledTimes(1);
    });

    it('desktop shells keep channels and background negotiation on hidden', () => {
        initApp('linux');
        client._activeSid = sid;
        client._put(sid, { phase: 'active', closed: false });
        setHidden(true);
        document.dispatchEvent(new Event('visibilitychange'));
        expect(client.closed).toEqual([]);
        app._handleP2pGrant(sid, { status: 'grant' });
        expect(client.onGrantCalls).toHaveLength(1);
    });
});

describe('legacy snapshot settle refills the budget (r3 P2-6)', () => {
    it('settle() on the replay class calls the app refill hook', async () => {
        const mod = await import('../terminal_snapshot_replay.js');
        const refill = vi.fn();
        const entry = {
            sessionId: 's1',
            snapshotRecoveryResets: 4,
            app: { _refillSnapshotRecoveryBudget: refill },
        };
        const replay = new mod.TerminalSnapshotReplay(entry);
        replay.settle();
        expect(refill).toHaveBeenCalledWith(entry);
    });
});
