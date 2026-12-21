import { afterEach, describe, expect, it, vi } from 'vitest';
import { AgentHarness } from '../../agent/core.js';
import * as perm from '../../agent/perm.js';
import {
    agentPendingCreateFor, createBuiltinTools, handleAgentCreateAck, isCreateAbandoned,
    markCreateAbandoned, materializeAgentBinding, registerPendingCreate,
} from '../../agent/tools.js';

const keyA = new Uint8Array(32).fill(1);
const keyB = new Uint8Array(32).fill(9);
const nonce = new Uint8Array(32).fill(7);
const b64 = bytes => btoa(String.fromCharCode(...bytes));
const binding = { deviceId: 'device-a', pubkeyB64: b64(keyA) };
const createParams = { device_id: 'device-a', client_key: 'key', cmd: 'bash' };

afterEach(() => {
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
    vi.useRealTimers();
});

function makeApp(live = keyA, pin = keyA) {
    return {
        _e2e: live ? { s1: { pubkeyRaw: live } } : {},
        _knownHostsLoad: () => ({
            'device-a': pin && { fingerprint: 'fpA', pubkey_raw_b64: b64(pin) },
            'device-b': { fingerprint: 'fpB', pubkey_raw_b64: b64(keyB) },
        }),
        _u8: v => v,
        _b64decode: s => new Uint8Array([...atob(s)].map(c => c.charCodeAt(0))),
        _constantTimeEqual: (a, b) => a.length === b.length && a.every((v, i) => v === b[i]),
    };
}

function makeHarness(app, grants = [['s1', binding]]) {
    return new AgentHarness({
        app,
        registry: { get: () => null },
        profile: null,
        config: { state: { createdSessions: new Map(grants), plan: [], running: false, stopRequested: false } },
        storage: null,
        deps: { perm },
    });
}

function decisionFor(harness, name = 'terminal_write') {
    const input = { session_id: 's1' };
    if (name === 'terminal_write') input.text = 'ls';
    if (name === 'terminal_key') input.key = 'enter';
    return harness._permissionFor({ name, input }, { risk: name === 'session_close' ? 'dangerous' : 'mutating' });
}

describe('permission follows the device key frozen at creation', () => {
    it.each([
        ['live key matches', keyA, keyA, 'allow'],
        ['relay points at a different pinned device', keyB, keyA, 'ask'],
        ['device pin has rotated', keyA, keyB, 'allow'],
        ['device pin has been removed', keyA, null, 'allow'],
        ['reconnect uses a newly pinned key', keyB, keyB, 'ask'],
        ['live identity is missing', null, keyA, 'ask'],
    ])('%s', (_, live, pin, expected) => {
        const harness = makeHarness(makeApp(live, pin));
        for (const tool of ['terminal_write', 'terminal_key', 'session_close']) {
            expect(decisionFor(harness, tool), tool).toBe(expected);
        }
    });

    it('requires both the session and a device binding', () => {
        expect(decisionFor(makeHarness(makeApp(null), []))).toBe('ask');
        expect(decisionFor(makeHarness(makeApp(), [['other', binding]]))).toBe('ask');
        const harness = makeHarness(makeApp());
        harness.state.createdSessions = new Set(['s1']);
        expect(decisionFor(harness)).toBe('ask');
    });

    it('session_close withdraws the grant before later writes', async () => {
        const app = { ...makeApp(), api: vi.fn(async () => ({})) };
        const harness = makeHarness(app);
        const tools = createBuiltinTools({ app, state: harness.state });
        expect(decisionFor(harness)).toBe('allow');
        const out = await tools.execute('session_close', { session_id: 's1' }, {});
        expect(out.ok).toBe(true);
        expect(app.api).toHaveBeenCalledWith('DELETE', '/api/v1/terminal/sessions/s1');
        expect(decisionFor(harness)).toBe('ask');
    });

    it.each([
        ['matching pin', keyA, keyA, true],
        ['different key', keyB, keyA, false],
        ['missing pin', keyA, null, false],
        ['missing identity', null, keyA, false],
    ])('materializeAgentBinding with %s', (_, live, pin, accepted) => {
        const state = { createdSessions: new Map() };
        expect(materializeAgentBinding(makeApp(live, pin), state, 's1', 'device-a')).toBe(accepted);
        expect([...state.createdSessions]).toEqual(accepted ? [['s1', { ...binding, createNonceB64: '' }]] : []);
    });

    it.each([
        ['drifted identity', keyB, true, false],
        ['matching identity', keyA, true, true],
        ['user-approved write without a grant', keyA, false, true],
    ])('rechecks %s at send time', async (_, live, granted, allowed) => {
        vi.stubGlobal('WebSocket', { OPEN: 1 });
        const app = {
            ...makeApp(live),
            sessions: [{ id: 's1' }],
            terminals: { s1: { ws: { readyState: 1 }, e2eReady: true } },
            _sendInput: vi.fn(),
        };
        const state = { createdSessions: new Map(granted ? [['s1', binding]] : []), plan: [] };
        const tools = createBuiltinTools({ app, state });
        const out = await tools.execute('terminal_write', { session_id: 's1', text: 'ls' }, {});
        expect(out.ok).toBe(allowed);
        expect(app._sendInput).toHaveBeenCalledTimes(allowed ? 1 : 0);
        if (allowed) expect(out.result.sent).toBe(true);
        else expect(out.error).toContain('binding changed');
        expect(state.createdSessions.has('s1')).toBe(granted && allowed);
    });
});

function register(app, state, extra = {}) {
    return registerPendingCreate(app, 's1', { nonce, deviceId: 'device-a', state, params: null, ...extra });
}

function ack(app, echoed = nonce) {
    handleAgentCreateAck(app, 's1', { _createAckNonce: echoed, _createSpawned: true });
}

describe('session_create: cancellation, supersession and attach', () => {
    function startCreate({ attached = false, live = keyA } = {}) {
        vi.stubGlobal('WebSocket', { OPEN: 1 });
        const controller = new AbortController();
        const fetching = Promise.withResolvers();
        const listed = Promise.withResolvers();
        const app = {
            ...makeApp(live),
            sessions: attached ? [{ id: 's1' }] : [],
            terminals: attached ? { s1: { ws: { readyState: 1 } } } : {},
            api: async () => ({ id: 's1', name: 'n', status: attached ? 'running' : 'starting' }),
            _openSessionWS: () => { app.terminals.s1 = { ws: { readyState: 1 } }; },
            async fetchSessions() {
                if (app.sessions.length) return;
                fetching.resolve();
                await listed.promise;
                app.sessions = [{ id: 's1' }];
            },
        };
        const state = { createdSessions: new Map(), plan: [] };
        const tools = createBuiltinTools({ app, state });
        const result = tools.execute('session_create', createParams, { signal: controller.signal });
        return { app, state, result, controller, fetching: fetching.promise, attach: listed.resolve };
    }

    it.each([['matching', keyA], ['different', keyB]])('never grants an already attached session with %s identity', async (_, live) => {
        const { result, state } = startCreate({ attached: true, live });
        expect(await result).toMatchObject({ ok: true, result: { write_allowance: 'unverified' } });
        expect(state.createdSessions.size).toBe(0);
    });

    it.each([
        ['before identity arrives', null, false],
        ['during attach', keyA, false],
        ['while waiting for the ack', keyA, true],
    ])('cancelling %s invalidates even a matching late ack', async (_, live, attached) => {
        const { app, state, result, controller, fetching, attach } = startCreate({ live });
        await fetching;
        const pending = agentPendingCreateFor(app, 's1');
        if (attached) {
            attach();
            await vi.waitFor(() => expect(app.terminals.s1?.ws.readyState).toBe(1), { interval: 1 });
        }
        controller.abort();
        expect((await result).ok).toBe(false);
        expect(agentPendingCreateFor(app, 's1')).toBeNull();
        expect(isCreateAbandoned(app, 's1')).toBe(true);
        app._e2e.s1 = { pubkeyRaw: keyA };
        ack(app, pending.nonce);
        expect(state.createdSessions.size).toBe(0);
    });

    it.each(['during', 'after'])('cancelling a superseded request %s attach leaves the newer create live', async phase => {
        const { app, state, result, controller, fetching, attach } = startCreate();
        await fetching;
        const first = agentPendingCreateFor(app, 's1');
        expect(first).not.toBeNull();
        const next = register(app, state);
        if (phase === 'during') {
            controller.abort();
            expect((await result).ok).toBe(false);
        } else {
            attach();
            expect(await result).toMatchObject({ ok: true, result: { write_allowance: 'unverified' } });
            controller.abort();
        }
        expect(isCreateAbandoned(app, 's1')).toBe(false);
        expect(agentPendingCreateFor(app, 's1').nonce).toEqual(nonce);
        next.cancel();
        expect(agentPendingCreateFor(app, 's1')).toBeNull();
    });
});

describe('create_ack verifies both the instance nonce and the approved device', () => {
    function startPending(live = keyA) {
        const app = makeApp(live);
        const state = { createdSessions: new Map() };
        app._agentState = { harness: { state } };
        const pending = register(app, state);
        return { app, state, pending };
    }

    it('consumes the ack once and records the approved device and nonce', async () => {
        const { app, state, pending } = startPending();
        ack(app);
        expect(await pending.outcome).toEqual({ materialized: true, reason: 'ack', spawned: true });
        expect(state.createdSessions.get('s1')).toEqual({ ...binding, createNonceB64: b64(nonce) });
        expect(agentPendingCreateFor(app, 's1')).toBeNull();
        state.createdSessions.delete('s1');
        ack(app);
        expect(state.createdSessions.size).toBe(0);
    });

    it.each([
        ['wrong nonce', keyA, keyB, 'nonce_mismatch'],
        ['empty nonce', keyA, new Uint8Array(), 'nonce_mismatch'],
        ['different device', keyB, nonce, 'binding_refused'],
    ])('refuses %s', async (_, live, echoed, reason) => {
        const { app, state, pending } = startPending(live);
        if (reason === 'nonce_mismatch') state.createdSessions.set('s1', binding);
        ack(app, echoed);
        if (reason === 'nonce_mismatch') expect(isCreateAbandoned(app, 's1')).toBe(true);
        expect(await pending.outcome).toMatchObject({ materialized: false, reason });
        expect(state.createdSessions.size).toBe(0);
    });

    it.each([
        ['same', nonce, true],
        ['different', keyB, false],
        ['unknown', new Uint8Array(), false],
    ])('a duplicate ack for the %s instance retains only the matching grant', async (_, echoed, keep) => {
        const { app, state, pending } = startPending();
        ack(app);
        expect((await pending.outcome).materialized).toBe(true);
        ack(app, echoed);
        expect(state.createdSessions.has('s1')).toBe(keep);
    });

    it('cancellation only removes its own pending create', async () => {
        const { app, state, pending } = startPending();
        const next = register(app, state);
        pending.cancel();
        expect(await pending.outcome).toMatchObject({ materialized: false, reason: 'superseded' });
        expect(app._agentPendingCreates.get('s1').opId).toBe(next.opId);
        next.cancel();
        expect(await next.outcome).toMatchObject({ materialized: false, reason: 'cancelled' });
        expect(agentPendingCreateFor(app, 's1')).toBeNull();
    });

    it('ignores human-created sessions and limits abandonment to one session', () => {
        const app = makeApp();
        ack(app);
        expect(app._agentPendingCreates.size).toBe(0);
        expect(isCreateAbandoned(app, 's1')).toBe(false);
        markCreateAbandoned(app, 's1');
        expect(isCreateAbandoned(app, 's1')).toBe(true);
        expect(isCreateAbandoned(app, 'other')).toBe(false);
    });

    it.each(['timer', 'monotonic clock with suspended timers'])('expires before late ack via %s', async source => {
        vi.useFakeTimers();
        const { app, state, pending } = startPending();
        expect(agentPendingCreateFor(app, 's1')).not.toBeNull();
        if (source === 'timer') {
            vi.advanceTimersByTime(30_000);
            expect(app._agentPendingCreates.size).toBe(0);
        } else {
            vi.spyOn(performance, 'now').mockReturnValue(performance.now() + 31_000);
        }
        expect(agentPendingCreateFor(app, 's1')).toBeNull();
        expect(isCreateAbandoned(app, 's1')).toBe(true);
        ack(app);
        expect(await pending.outcome).toMatchObject({ materialized: false, reason: 'timeout' });
        expect(state.createdSessions.size).toBe(0);
    });
});
