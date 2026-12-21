// P2P-active sessions must not wear relay reconnect UI (user report
// 2026-09-18: the terminal kept a "Reconnecting · 15s" capsule while the
// direct channel carried a fully interactive session — output flowing,
// input echoing — because this.connected and the retry loop only track the
// relay WS). The direct channel owns the data plane: while it is active the
// relay retry loop stays silent, an active channel survives a relay WS
// close, and if it is the LAST live transport when it dies, the normal
// disconnect UI takes over immediately — the offline verdict never arms a
// reconnect loop, so nothing else would surface the state.

import { afterEach, beforeEach, describe, it, expect, onTestFinished, vi } from 'vitest';
import { fragmentClass, readSource } from './helpers/source.js';
import { terminal, termSrc } from './helpers/terminal.js';

const proto = fragmentClass(readSource('js/proto.js')).prototype;

describe('P2P data plane gates relay reconnect UI', () => {
    it('liveness goes through the channel owner (isActive), not a cached flag', () => {
        const fn = terminal._p2pDataPlaneAlive;
        expect(fn.call({ _p2p: { isActive: () => true } }, 's1')).toBe(true);
        expect(fn.call({ _p2p: { isActive: () => false } }, 's1')).toBe(false);
        expect(fn.call({ _p2p: null }, 's1')).toBe(false);
        expect(fn.call({}, 's1')).toBe(false);
    });

    it('channel activation rolls back disconnect UI and re-confirms the session', () => {
        const fn = terminal._p2pRecoverReconnectUi;
        const entry = {
            ended: false, wsConfirmed: false, wsConfirmTimer: 123,
            // 2026-09-20 lab2 regression: a relay-blocked session's
            // snapshot refresh never completes, so the whole refresh family
            // was still armed when the channel activated — its InFlight gate
            // then swallowed every keystroke on the recovered session.
            attachSnapshotRefreshInFlight: true,
            attachSnapshotRefreshScheduled: true,
            attachSnapshotRefreshFollowupPending: true,
            attachSnapshotResizeTarget: { cols: 80, rows: 24 },
            attachSnapshotRecoveryNeeded: true,
        };
        const calls = [];
        const fakeThis = {
            terminals: { s1: entry },
            connected: false,
            currentSessionId: 's1',
            _reconnectOverlayCollapsibleModes: new Set(['disconnected', 'reconnect-prompt']),
            _resetSessionLoading: (sid, opts) => calls.push(['resetLoading', sid, opts]),
            _finishReconnectAttempt: (sid) => calls.push(['finishAttempt', sid]),
            _cancelPendingOfflineOverlay: (e) => calls.push(['cancelOffline', e]),
            _clearAttachSnapshotRefreshTimer: (e) => { e.attachSnapshotRefreshScheduled = false; calls.push(['clearRefreshTimer', e]); },
            _clearAttachSnapshotResizeTarget: (e) => calls.push(['clearResizeTarget', e]),
            _hideOverlay: () => calls.push(['hideOverlay']),
            setConnected: (v) => calls.push(['setConnected', v]),
            renderSessionList: () => calls.push('renderSessionList'),
            _emitCdpEvent: (...a) => calls.push(['emit', ...a]),
        };
        global.document = global.document || {};
        global.document.getElementById = () => null;
        fn.call(fakeThis, 's1');
        expect(entry.wsConfirmed).toBe(true);
        expect(calls).toContainEqual(['setConnected', true]);
        // the retry lifecycle (timeout, grace, loading surface) cannot survive
        expect(calls).toContainEqual(['finishAttempt', 's1']);
        expect(calls).toContainEqual(['resetLoading', 's1', { hideOverlay: true }]);
        // neither can the wedged relay-side refresh machinery
        expect(calls).toContainEqual(['clearRefreshTimer', entry]);
        expect(calls).toContainEqual(['clearResizeTarget', entry]);
        expect(entry.attachSnapshotRefreshInFlight).toBe(false);
        expect(entry.attachSnapshotRefreshScheduled).toBe(false);
        expect(entry.attachSnapshotRefreshFollowupPending).toBe(false);
        expect(entry.attachSnapshotResizeTarget).toBeNull();
        expect(entry.attachSnapshotRecoveryNeeded).toBe(false);
        // ended sessions stay dead — recovery must not resurrect them
        const dead = { ended: true, wsConfirmed: false };
        fn.call({ ...fakeThis, terminals: { s1: dead }, setConnected: () => { throw new Error('must not run'); } }, 's1');
        expect(dead.wsConfirmed).toBe(false);
    });

    it('channel deactivation always leaves a live recovery loop behind', () => {
        const fn = terminal._p2pRecheckDisconnectedUi;
        const setCalls = [];
        const popups = [];
        const reschedules = [];
        const base = (entry, connected) => ({
            terminals: { s1: entry },
            connected,
            _armP2pProbe: () => { },
            currentSessionId: 's1',
            _p2p: null,
            setConnected: (v) => setCalls.push(v),
            _scheduleOfflineOverlay: (sid, e, prefix) => popups.push(prefix),
            _scheduleReconnect: (sid) => reschedules.push(sid),
        });
        // relay WS open + confirmed + device online + relay allowed → carried
        fn.call(base({ ws: { readyState: WebSocket.OPEN }, wsConfirmed: true }, true), 's1');
        // server offline verdict invalidates an OPEN-looking socket
        fn.call(base({ deviceOffline: true, ws: { readyState: WebSocket.OPEN }, wsConfirmed: true }, true), 's1');
        // relay-denied policy on an otherwise HEALTHY control connection is
        // NOT a transport failure (2026-09-20): the banner explains the
        // policy and the cooldown probe scheduler owns recovery — no WS
        // rebuild, no disconnect UI, and the exemption MUST hand recovery
        // to the probe scheduler (codex round-3: the entry point exists).
        const probed = [];
        const blocked = base({ ws: { readyState: WebSocket.OPEN }, wsConfirmed: true }, true);
        blocked._p2p = { wsRelayBlocked: () => true };
        blocked._armP2pProbe = () => { probed.push('s1'); };
        fn.call(blocked, 's1');
        expect(probed).toEqual(['s1']);
        // 2026-09-20 lab2 flap regression: "alive" is a CONTROL-plane
        // proof. wsConfirmed is data-plane (first relayed output / the 1s
        // fallback timer) and a relay-blocked session never produces relayed
        // output — during the first second of a reconnect attempt the
        // exemption used to fail and the fallback aborted the attempt the
        // instant the grant's negotiate fired its first state event, so
        // blocked users looped connect→grant→abort forever (the WS closed
        // ~4ms after the grant reply and p2p_start never reached the
        // shell). The completed E2E handshake (e2eReady) is the
        // control-plane equivalent — the grant query itself only runs
        // after it, so any grant-path recheck now lands in the exemption.
        const midAttempt = base({
            ws: { readyState: WebSocket.OPEN },
            wsConfirmed: false,           // 1s confirm timer not yet fired
            e2eReady: true,               // AUTH completed, grant query ran
            reconnectAttemptActive: true, // this is a reconnect attempt
            reconnectAttemptId: 9,
        }, true);
        midAttempt._p2p = { wsRelayBlocked: () => true };
        midAttempt._armP2pProbe = () => { probed.push('s1-mid'); };
        midAttempt._abortReconnectAttempt = () => { throw new Error('flap: aborted a grant-path recheck'); };
        fn.call(midAttempt, 's1');
        expect(probed).toEqual(['s1', 's1-mid']);
        // The handshake-in-progress case keeps the old behavior: neither
        // proof present → the wedged attempt is still aborted so the retry
        // loop resumes (bounded recovery, no infinite CLOSING sockets).
        const handshaking = base({
            ws: { readyState: WebSocket.OPEN },
            wsConfirmed: false,
            e2eReady: false,
            reconnectAttemptActive: true,
            reconnectAttemptId: 10,
        }, true);
        const halfOpenAborts = [];
        handshaking._abortReconnectAttempt = (sid) => halfOpenAborts.push(sid);
        fn.call(handshaking, 's1');
        expect(halfOpenAborts).toEqual(['s1']);
        // pending hello / unfinished replay cannot carry either — but with
        // the control plane confirmed (wsConfirmed/e2eReady) that is
        // recovery IN PROGRESS, not a wedge: the 2026-09-20 attach-flap
        // exemption leaves them alone (the loading timeout + snapshot
        // watchdog bound a genuinely stuck attach).
        fn.call(base({ ws: { readyState: WebSocket.OPEN }, wsConfirmed: true, observer: { helloPending: true } }, true), 's1');
        fn.call(base({ ws: { readyState: WebSocket.OPEN }, wsConfirmed: true, observer: { resumeResult: 'replay', replayDone: false } }, true), 's1');
        // 2026-09-20 attach-flap regression: P2P-capable device answers the
        // grant query right after E2E, mid-replay — the negotiate's state
        // event used to abort the healthy attempt ~75ms in (omts saw
        // connect → resume → grant → disconnected every 15s). Control-plane
        // confirmed + OPEN socket + relay allowed = hands off.
        const midReplay = base({
            ws: { readyState: WebSocket.OPEN },
            wsConfirmed: false,          // no relayed output yet
            e2eReady: true,              // E2E done — grant query already ran
            observer: { resumeResult: 'replay', replayDone: false },
            reconnectAttemptActive: true,
            reconnectAttemptId: 11,
        }, true);
        midReplay._abortReconnectAttempt = () => { throw new Error('attach flap: aborted a mid-replay attempt'); };
        midReplay.setConnected = (v) => { if (v !== false) throw new Error('must not flip UI'); setCalls.push(v); };
        fn.call(midReplay, 's1');
        // a COMPLETED replay counts as recovered
        fn.call(base({ ws: { readyState: WebSocket.OPEN }, wsConfirmed: true, observer: { resumeResult: 'replay', replayDone: true } }, true), 's1');
        // 1 recovery loop only: the offline verdict (the observer-pending
        // cases above are exempted; the relay-blocked/healthy case
        // contributes NONE)
        expect(setCalls).toEqual([false]);
        expect(reschedules).toEqual(['s1']);
        expect(popups).toEqual(['overlay_device_offline']);
        // ...but a relay-blocked session whose control socket is REALLY
        // gone still recovers — the exemption is policy-only, not a blanket
        // skip.
        const blockedDead = base({ ws: null, wsConfirmed: false }, true);
        blockedDead._p2p = { wsRelayBlocked: () => true };
        fn.call(blockedDead, 's1');
        expect(reschedules).toEqual(['s1', 's1']);
        // a wedged silent attempt is aborted so the retry loop resumes (the
        // abort owns setConnected(false) and re-scheduling itself)
        const aborted = [];
        const wedged = base({ ws: null, wsConfirmed: false, reconnectAttemptActive: true, reconnectAttemptId: 3 }, true);
        wedged._abortReconnectAttempt = (sid, e, id, opts) => { aborted.push([sid, id, opts]); setCalls.push('via-abort'); };
        fn.call(wedged, 's1');
        expect(aborted).toEqual([['s1', 3, { scheduleReconnect: true }]]);
        expect(setCalls[2]).toBe('via-abort');
        // an armed reconnect loop means recovery is already running: only the
        // UI flips (no double-schedule, no duplicate popup)
        const looped = base({ ws: null, wsConfirmed: false, reconnectTimer: 7, reconnectRetryAt: 999 }, true);
        fn.call(looped, 's1');
        expect(setCalls).toEqual([false, false, 'via-abort', false]);
        expect(reschedules.length).toBe(2);
        expect(popups.length).toBe(2);
        // background session with a confirmed control plane is mid-recovery
        // (attach-flap exemption): nothing to arm, nothing to flip
        const bg = base({ ws: { readyState: WebSocket.OPEN }, wsConfirmed: true, observer: { helloPending: true } }, true);
        bg.currentSessionId = 'other';
        fn.call(bg, 's1');
        expect(setCalls.length).toBe(4);
        expect(reschedules.length).toBe(2);
        // ended sessions stay dead
        fn.call(base({ ended: true, ws: null, wsConfirmed: false }, true), 's1');
        expect(setCalls.length).toBe(4);
        expect(reschedules.length).toBe(2);
    });

    it.each([
        { active: true, keep: undefined },
        { active: false, keep: undefined },
        { active: false, keep: true }, // An open channel can still be dwelling on the relay.
        { active: false, keep: false },
    ])('relay close with active=$active, keepsChannelOnWsClose=$keep', ({ active, keep }) => {
        const ws = {};
        const entry = { ws, relayNodeId: 2 };
        const p2p = { isActive: () => active, close: vi.fn() };
        if (keep !== undefined) p2p.keepsChannelOnWsClose = () => keep;
        const retryNodes = [];
        const app = {
            currentSessionId: 's1',
            _p2p: p2p,
            _p2pDataPlaneAlive: terminal._p2pDataPlaneAlive,
            setConnected: vi.fn(),
            _abortPendingTransferOnDisconnect: vi.fn(),
            _shouldIgnoreReconnectOwnedEvent: () => false,
            _logObserverDiagnostic() {},
            _scheduleReconnect: () => retryNodes.push(entry.wsNodeId),
            renderSessionList() {},
            _emitCdpEvent() {},
        };
        expect(terminal._handleTerminalWsClosed.call(app, 's1', entry, {})).toBe(false);
        expect(retryNodes).toEqual([]);
        expect(terminal._handleTerminalWsClosed.call(app, 's1', entry, ws)).toBe(true);
        const retained = keep ?? active;
        expect(retryNodes).toEqual([retained ? 2 : undefined]);
        expect(p2p.close).toHaveBeenCalledTimes(retained ? 0 : 1);
        expect(app.setConnected).toHaveBeenCalledTimes(active ? 0 : 1);
        expect(app._abortPendingTransferOnDisconnect).toHaveBeenCalledTimes(active ? 0 : 1);
        if (!active) expect(app.setConnected).toHaveBeenCalledWith(false);
    });

    it('status:offline latches the verdict and keeps the session visually connected while the channel is alive', () => {
        expect(termSrc).toContain("if ((isCurrent || this._splitPane?.(sessionId)) && !this._p2pDataPlaneAlive?.(sessionId)) {\n                    if (isCurrent) this.setConnected(false);");
        // the latch the recheck hook consults, and its clear points
        expect(termSrc).toContain('entry.deviceOffline = true;');
        expect(termSrc).toContain('entry.deviceOffline = false;');
        // Authenticated traffic on the parked relay proves that route is
        // back. A direct frame says nothing about the device's relay route.
        expect(termSrc).toMatch(/if \(source === 'ws' && entry\.relayOfflineWait === ws\) \{\s*entry\.relayOfflineWait = null;\s*entry\.deviceOffline = false;/);
    });

    it('a pending offline popup re-checks the data plane before firing', () => {
        vi.useFakeTimers();
        onTestFinished(() => vi.useRealTimers());
        const entry = {};
        const app = {
            terminals: { s1: entry },
            currentSessionId: 's1',
            _reconnectOverlayGraceMs: 100,
            _p2pDataPlaneAlive: () => false,
            _showOverlayState: vi.fn(),
        };
        terminal._scheduleOfflineOverlay.call(app, 's1', entry, 'offline');
        app._p2pDataPlaneAlive = () => true;
        vi.advanceTimersByTime(100);
        expect(entry.offlineOverlayDelayTimer).toBeNull();
        expect(app._showOverlayState).not.toHaveBeenCalled();
    });

    it.each([true, false])('retries the relay but hides prompts and timeouts while P2P is active (%s)', active => {
        vi.useFakeTimers();
        onTestFinished(() => vi.useRealTimers());
        const entry = { reconnectAttempt: 1 };
        const app = {
            currentSessionId: 's1',
            terminals: { s1: entry },
            _p2pDataPlaneAlive: () => active,
            _showReconnectPrompt: vi.fn(),
            _startReconnectCountdownTicker: vi.fn(),
            _resetUserWaitGeneration: vi.fn(),
            _startReconnectAttempt: terminal._startReconnectAttempt,
            _armReconnectAttemptTimeout: vi.fn(),
            _showSessionLoadingForReconnectAttempt: vi.fn(),
            _attachSession: vi.fn(),
        };
        terminal._scheduleReconnect.call(app, 's1');
        expect(app._showReconnectPrompt).toHaveBeenCalledTimes(active ? 0 : 1);
        expect(app._startReconnectCountdownTicker).toHaveBeenCalledTimes(active ? 0 : 1);
        vi.advanceTimersByTime(999);
        expect(app._attachSession).not.toHaveBeenCalled();
        vi.advanceTimersByTime(1);
        expect(app._attachSession).toHaveBeenCalledWith('s1');
        expect(entry.reconnectAttemptActive).toBe(true);
        expect(app._armReconnectAttemptTimeout).toHaveBeenCalledTimes(active ? 0 : 1);
        expect(app._showSessionLoadingForReconnectAttempt).toHaveBeenCalledTimes(active ? 0 : 1);
    });

    it('phase flips are wired to the recovery pair', () => {
        const seg = termSrc.slice(termSrc.indexOf("if (phase === 'active') {\n                    this._p2pDownlinkActivate(sessionId);"));
        expect(seg).toContain('this._p2pRecoverReconnectUi?.(sessionId);');
        expect(seg.indexOf('this._p2pRecoverReconnectUi?.(sessionId);')).toBeLessThan(seg.indexOf('this._p2pRecheckDisconnectedUi?.(sessionId);'));
    });
});

// _handleTerminalData: relay-family input suppression (observer replay
// window, snapshot-refresh window) must not extend to channel-carried
// input — a relay-blocked session's snapshot refresh never completes, so
// that gate used to swallow every keystroke on a recovered session whose
// prompt was already rendered (2026-09-20 lab2).
describe('_handleTerminalData rides the active channel past relay-family input gates', () => {
    beforeEach(() => vi.stubGlobal('window', {}));
    afterEach(() => vi.unstubAllGlobals());

    const entry = (extra = {}) => ({
        ws: { readyState: WebSocket.OPEN },
        observer: {},
        snapshotReplay: { phase: 'live', recordOutboundData: () => { } },
        ...extra,
    });
    const makeFake = ({ channelActive }) => {
        const sent = [];
        return {
            sent,
            fake: {
                _p2pDataPlaneAlive: () => channelActive,
                _terminalInputPath: terminal._terminalInputPath,
                _filterTerminalQueries: (data) => data,
                modifiers: {},
                _recordTerminalOperation: () => { },
                _sendInput: (sid, data) => sent.push(data),
            },
        };
    };

    it('an active channel sends input while a relay snapshot refresh is wedged mid-flight', () => {
        const fn = terminal._handleTerminalData;
        const { fake, sent } = makeFake({ channelActive: true });
        fn.call(fake, 's1', 'echo OK\r', entry({
            attachSnapshotRefreshInFlight: true,
            attachSnapshotRefreshScheduled: true,
        }));
        expect(sent).toEqual(['echo OK\r']);
    });

    it('relay-carried sessions forward input during a refresh — F07: upstream typing must not wait for the snapshot', () => {
        const fn = terminal._handleTerminalData;
        const { fake, sent } = makeFake({ channelActive: false });
        fn.call(fake, 's1', 'ls\r', entry({ attachSnapshotRefreshInFlight: true }));
        fn.call(fake, 's1', 'ls\r', entry({ attachSnapshotRefreshScheduled: true }));
        // round-1 F07 (C4.2): the old gate silently dropped input — even
        // Ctrl+C — while a snapshot refresh was in flight. Input upstream
        // is independent of snapshot downstream; it flows.
        expect(sent).toEqual(['ls\r', 'ls\r']);
    });
});

// proto.js _sendFrame: with the relay socket dead, an active channel still
// carries encrypted data frames; WS-only control frames must report failure
// instead of silently vanishing into a closed socket.
describe('_sendFrame routes around a dead relay socket for the active channel', () => {
    const MT = {
        TYPE_AUTH: 1, TYPE_REKEY: 2, TYPE_SESSION_KEY: 3,
        TYPE_OBSERVER_HELLO: 4, TYPE_OBSERVER_HELLO_ACK: 5, TYPE_OBSERVER_ACK: 6,
        TYPE_OBSERVER_REPLAY_DONE: 7, TYPE_P2P_ACK: 8, TYPE_P2P_GRANT: 9,
        TYPE_INPUT: 10,
    };

    function makeFake({ channelActive }) {
        const encCalls = [];
        const fake = {
            _Proto: { MsgType: MT },
            _e2e: { s1: { currentKey: new Uint8Array(32) } },
            _p2p: { isActive: () => channelActive },
            _sendFrameEncrypted: function (ws, session, h) { encCalls.push(h.type); return true; },
            _encodeFrame: () => new Uint8Array(0),
        };
        return { fake, encCalls };
    }

    const deadWs = null;

    it('data frames ride the channel when the socket is down', () => {
        const fn = proto._sendFrame;
        const { fake, encCalls } = makeFake({ channelActive: true });
        expect(fn.call(fake, deadWs, { sid: 's1', type: MT.TYPE_INPUT }, new Uint8Array(1))).toBe(true);
        expect(encCalls).toEqual([MT.TYPE_INPUT]);
    });

    it('control frames and channel-less sessions still fail with a dead socket', () => {
        const fn = proto._sendFrame;
        // WS-only control frame: no channel path exists
        const { fake } = makeFake({ channelActive: true });
        expect(fn.call(fake, deadWs, { sid: 's1', type: MT.TYPE_P2P_ACK }, new Uint8Array(0))).toBe(false);
        // data frame but no active channel: nothing carries it
        const { fake: f2, encCalls } = makeFake({ channelActive: false });
        expect(fn.call(f2, deadWs, { sid: 's1', type: MT.TYPE_INPUT }, new Uint8Array(1))).toBe(false);
        expect(encCalls).toEqual([]);
        // healthy socket behaves as before for control frames
        const { fake: f3 } = makeFake({ channelActive: false });
        const openWs = { readyState: WebSocket.OPEN, send: () => {} };
        expect(fn.call(f3, openWs, { sid: 's1', type: MT.TYPE_P2P_ACK }, new Uint8Array(0))).toBe(true);
    });

    it.each([true, false])('checks the socket again after encrypting a relay fallback (open=%s)', async open => {
        const ws = { readyState: WebSocket.OPEN, send: vi.fn() };
        const session = {};
        const settled = vi.fn();
        const Header = { create: fields => fields, encode: () => ({ finish: () => new Uint8Array() }) };
        const app = {
            _Proto: { Header, MsgType: MT },
            _e2eEncrypt: async () => {
                if (!open) ws.readyState = WebSocket.CLOSED;
                return new Uint8Array([1]);
            },
        };
        const header = { sid: 's1', type: MT.TYPE_INPUT };
        proto._sendFrameEncrypted.call(app, ws, session, header, new Uint8Array(1), settled);
        await session._sendQueue;
        expect(ws.send).toHaveBeenCalledTimes(open ? 1 : 0);
        expect(settled).toHaveBeenCalledExactlyOnceWith(open, open ? undefined : 'ws-closed');
    });
});
