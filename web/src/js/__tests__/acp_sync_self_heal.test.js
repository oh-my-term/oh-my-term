// @vitest-environment jsdom
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { AcpSessionView } from '../acp_view.js';
import { fragmentClass, readSource } from './helpers/source.js';

const sessionsProto = fragmentClass(readSource('js/sessions.js')).prototype;
const terminalProto = fragmentClass(readSource('js/terminal.js')).prototype;

function encodeFakeFrame(sid, type = 1, extra = {}) {
    const hdr = new TextEncoder().encode(JSON.stringify({ sid, type, ...extra }));
    const out = new Uint8Array(2 + hdr.length);
    out[0] = (hdr.length >> 8) & 0xff;
    out[1] = hdr.length & 0xff;
    out.set(hdr, 2);
    return out.buffer;
}

describe('ACP transient-state & sync self-healing + DeviceMux catalog recovery', () => {
    beforeEach(() => {
        document.body.innerHTML = '';
        localStorage.clear();
    });

    afterEach(() => {
        vi.useRealTimers();
        vi.unstubAllGlobals();
    });

    it('probes with op:sync when resuming (new_session / provider_switch / load) drops resync_required, and clears stateReason on recovery', async () => {
        vi.useFakeTimers();
        const host = document.createElement('div');
        document.body.appendChild(host);
        const sent = [];
        const view = new AcpSessionView(host, {
            sessionId: 'dev1~acp-new-sess',
            session: { id: 'dev1~acp-new-sess', agent_id: 'claude', agent_name: 'Claude Code' },
            historyCache: null,
            sendCommand: (cmd) => { sent.push(cmd); return true; },
            t: (_k, fb) => fb || _k,
        });
        const emit = (seq, event) => view.handleRawOutput(JSON.stringify({ v: 1, seq, ts: Date.now(), event }) + '\n');

        // Initial settled snapshot with an existing conversation
        emit(0, { type: 'snapshot_begin', after_seq: 0, first_seq: 1, latest_seq: 1, history_epoch: 'ep-old', state: 'idle', acp_session_id: 'old-sid' });
        emit(1, { type: 'assistant_message', turn_id: 't1', text: 'old conversation text' });
        emit(0, { type: 'snapshot_end', latest_seq: 1, history_epoch: 'ep-old', state: 'idle' });
        expect(view.agentState).toBe('idle');

        // User starts new conversation -> backend emits resuming(new_session), then resync_required is lost.
        emit(0, { type: 'agent_status', state: 'resuming', reason: 'new_session' });
        expect(view.agentState).toBe('resuming');
        expect(view.stateReason).toBe('new_session');

        // Before 12s, no unsolicited sync probe fires.
        await vi.advanceTimersByTimeAsync(11_000);
        expect(sent.filter(c => c.op === 'sync')).toHaveLength(0);

        // At 12s silence, transient probe triggers op:sync automatically.
        await vi.advanceTimersByTimeAsync(1_200);
        const syncCmds = sent.filter(c => c.op === 'sync');
        expect(syncCmds).toHaveLength(1);
        const reqId = syncCmds[0].sync_request_id;

        // Backend replies with the new empty conversation snapshot.
        emit(0, {
            type: 'snapshot_begin',
            after_seq: 0,
            first_seq: 0,
            latest_seq: 0,
            history_epoch: 'ep-new',
            state: 'idle',
            acp_session_id: 'new-sid',
            sync_request_id: reqId,
        });
        emit(0, {
            type: 'snapshot_end',
            latest_seq: 0,
            history_epoch: 'ep-new',
            state: 'idle',
            sync_request_id: reqId,
        });

        expect(view.agentState).toBe('idle');
        expect(view.stateReason).toBe('');
        expect(view.acpSessionId).toBe('new-sid');
        expect(view.historyEpoch).toBe('ep-new');
        expect(view.transcript.items).toHaveLength(0);

        // No further probes once idle.
        await vi.advanceTimersByTimeAsync(30_000);
        expect(sent.filter(c => c.op === 'sync')).toHaveLength(1);
        view.destroy();
    });

    it('resets transient startup probe when startup_step progress keeps arriving', async () => {
        vi.useFakeTimers();
        const host = document.createElement('div');
        document.body.appendChild(host);
        const sent = [];
        const view = new AcpSessionView(host, {
            sessionId: 'dev1~acp-boot',
            session: { id: 'dev1~acp-boot', agent_id: 'claude', agent_name: 'Claude Code' },
            historyCache: null,
            sendCommand: (cmd) => { sent.push(cmd); return true; },
            t: (_k, fb) => fb || _k,
        });
        const emit = (seq, event) => view.handleRawOutput(JSON.stringify({ v: 1, seq, ts: Date.now(), event }) + '\n');

        emit(0, { type: 'agent_status', state: 'starting' });
        await vi.advanceTimersByTimeAsync(9_000);
        emit(0, { type: 'startup_step', phase: 'initialize', detail: 'Warming up' });
        await vi.advanceTimersByTimeAsync(9_000);
        expect(sent.filter(c => c.op === 'sync')).toHaveLength(0);

        // Once progress goes silent for 12s, probe fires.
        await vi.advanceTimersByTimeAsync(3_500);
        expect(sent.filter(c => c.op === 'sync')).toHaveLength(1);
        view.destroy();
    });

    it('escalates to onSyncStalled after 2 unanswered sync attempts instead of looping forever on a silent socket', async () => {
        vi.useFakeTimers();
        const host = document.createElement('div');
        document.body.appendChild(host);
        const sent = [];
        const onSyncStalled = vi.fn(() => true);
        const view = new AcpSessionView(host, {
            sessionId: 'dev1~acp-stall',
            session: { id: 'dev1~acp-stall', agent_id: 'claude', agent_name: 'Claude Code' },
            historyCache: null,
            sendCommand: (cmd) => { sent.push(cmd); return true; },
            onSyncStalled,
            t: (_k, fb) => fb || _k,
        });

        await view.sendHistorySync();
        expect(sent.filter(c => c.op === 'sync')).toHaveLength(1);

        // Attempt 1 timeout (4s): retries sync once before escalating.
        await vi.advanceTimersByTimeAsync(4_100);
        expect(onSyncStalled).not.toHaveBeenCalled();
        expect(sent.filter(c => c.op === 'sync')).toHaveLength(2);

        // Attempt 2 timeout (6s): escalates to transport recovery and stops spinning.
        await vi.advanceTimersByTimeAsync(6_100);
        expect(onSyncStalled).toHaveBeenCalledTimes(1);

        // Does not keep firing syncs once transport recovery took over.
        await vi.advanceTimersByTimeAsync(30_000);
        expect(sent.filter(c => c.op === 'sync')).toHaveLength(2);
        view.destroy();
    });

    it('terminal._recoverStalledAcpSession tears down stalled DeviceMux or standalone WS with cooldown', () => {
        vi.useFakeTimers();
        vi.setSystemTime(new Date('2026-12-23T12:00:00Z'));

        const muxClose = vi.fn();
        const p2pClose = vi.fn();
        const app = Object.assign(Object.create(terminalProto), {
            sessions: [{ id: 's-mux', device_id: 'dev-mux' }, { id: 's-ws', device_id: 'dev-ws' }],
            terminals: {
                's-mux': { isAcp: true, ended: false, userDetached: false, deviceViewerTarget: { deviceId: 'dev-mux' }, ws: { readyState: 1, close: vi.fn() } },
                's-ws': { isAcp: true, ended: false, userDetached: false, ws: { readyState: 1, close: muxClose } },
            },
            _p2p: { isActive: (sid) => sid === 's-ws', close: p2pClose },
            _recoverStalledDeviceMux: vi.fn((devId) => devId === 'dev-mux'),
        });

        // DeviceMux session delegates to _recoverStalledDeviceMux.
        expect(app._recoverStalledAcpSession('s-mux')).toBe(true);
        expect(app._recoverStalledDeviceMux).toHaveBeenCalledWith('dev-mux', 'acp_sync_stalled');
        // Cooldown prevents thrashing within 15s.
        expect(app._recoverStalledAcpSession('s-mux')).toBe(false);

        // Standalone WS + active P2P tears down both P2P and WS with 4003.
        expect(app._recoverStalledAcpSession('s-ws')).toBe(true);
        expect(p2pClose).toHaveBeenCalledWith('s-ws');
        expect(muxClose).toHaveBeenCalledWith(4003, 'acp sync stalled');

        // After 15s cooldown, recovery can run again.
        vi.advanceTimersByTime(15_001);
        expect(app._recoverStalledAcpSession('s-mux')).toBe(true);
        const muxCalls = app._recoverStalledDeviceMux.mock.calls.filter(([id]) => id === 'dev-mux');
        expect(muxCalls).toHaveLength(2);
    });

    it('DeviceMux resets wedged catalog channel after 2 timeouts even while terminal frames keep arriving, and destroys mux on _recoverStalledDeviceMux', async () => {
        vi.useFakeTimers();
        const sockets = [];
        vi.stubGlobal('window', {
            __omtNewWebSocket: (url) => {
                const ws = {
                    url,
                    readyState: 1,
                    bufferedAmount: 0,
                    send: vi.fn(),
                    close: vi.fn(),
                };
                sockets.push(ws);
                return ws;
            },
        });

        const ctx = Object.assign(Object.create(sessionsProto), {
            terminals: {},
            _Proto: {
                Header: { decode: (bytes) => JSON.parse(new TextDecoder().decode(bytes)) },
                MsgType: { TYPE_LIST_SESSIONS: 42 },
            },
            _e2e: {},
            _e2eCleanup: vi.fn((sid) => { delete ctx._e2e[sid]; }),
            _sendFrame: vi.fn(() => true),
            t: (k) => k,
        });

        const target = { deviceId: 'dev-derp', wsUrl: 'wss://derp.example/ws', derp: true };
        const termCh = ctx._openDeviceMuxChannel(target, 'term-1');
        const rawWs = sockets[0];
        rawWs.onopen();
        await Promise.resolve();
        expect(termCh.readyState).toBe(1);

        const mux = ctx._deviceMuxMap.get('dev-derp');
        // Simulate an already-authenticated catalog channel.
        const catCh = mux.catalogChannel = mux.attachChannel(mux.controlSid, true);
        await Promise.resolve();
        mux.catalogAuthed = true;
        ctx._e2e[mux.controlSid] = { currentKey: new Uint8Array(32) };
        ctx.terminals[mux.controlSid] = { ws: catCh };

        // Timeout #1: terminal receives traffic meanwhile -> detectSilentSocket stays false, catalogTimeouts=1.
        const p1 = ctx._exchangeDeviceCatalogMux(target, target.wsUrl, null, null);
        const p1Handled = p1.catch((e) => e);
        await Promise.resolve();
        rawWs.onmessage({ data: encodeFakeFrame('term-1', 1) });
        await vi.advanceTimersByTimeAsync(6_100);
        expect((await p1Handled).message).toBe('direct_device_timeout');
        expect(mux.state).toBe('open');
        expect(mux.catalogAuthed).toBe(true);
        expect(mux.catalogTimeouts).toBe(1);

        // Timeout #2: terminal still receives traffic -> catalog resets WITHOUT killing term-1!
        const p2 = ctx._exchangeDeviceCatalogMux(target, target.wsUrl, null, null);
        const p2Handled = p2.catch((e) => e);
        await Promise.resolve();
        rawWs.onmessage({ data: encodeFakeFrame('term-1', 1) });
        await vi.advanceTimersByTimeAsync(6_100);
        expect((await p2Handled).message).toBe('direct_device_timeout');
        expect(mux.state).toBe('open');
        expect(termCh.readyState).toBe(1);
        expect(mux.catalogAuthed).toBe(false);
        expect(mux.catalogChannel).toBeNull();
        expect(ctx._e2eCleanup).toHaveBeenCalledWith(mux.controlSid);

        // Explicit _recoverStalledDeviceMux tears down physical mux with 4003 relay path recovery & bypassPool flag.
        expect(ctx._recoverStalledDeviceMux('dev-derp', 'acp_sync_stalled')).toBe(true);
        expect(mux.state).toBe('closed');
        expect(termCh.readyState).toBe(3);
        expect(ctx._stalledDeviceSockets.has('dev-derp')).toBe(true);
        expect(rawWs.close).toHaveBeenCalledWith(4003, 'relay path recovery');
    });
});
