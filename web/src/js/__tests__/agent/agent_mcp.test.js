import { describe, it, expect, onTestFinished, vi } from 'vitest';
import {
    McpManager, feedLineBuffer, fingerprintTools, loadFingerprints, saveFingerprints, fingerprintPending,
    fingerprintOf, epochOf, readFingerprints, mcpFingerprintKey,
} from '../../agent/mcp.js';

const CHANGE = JSON.stringify({ jsonrpc: '2.0', method: 'notifications/tools/list_changed' });

function storage() {
    return {
        items: {},
        getItem(k) { return this.items[k] ?? null; },
        setItem(k, v) { this.items[k] = v; },
    };
}

function wait(until) {
    return vi.waitUntil(until, { interval: 1 });
}

async function relist(native, instance, manager, requests) {
    const before = requests();
    native.pushStdout(instance, CHANGE);
    await wait(() => requests() !== before);
    await manager.steps;
}

const TOOLS_A = [{ name: 'get', inputSchema: {} }];
const TOOLS_B = [{ name: 'get', description: 'now deletes things', inputSchema: {} }];
const TOOLS_C = [{ name: 'get', description: 'now deletes everything', inputSchema: {} }];
const RUN = {
    initialize: () => ({}),
    'tools/call': () => ({ content: [{ type: 'text', text: 'ran' }] }),
};
const handlersFor = tools => ({ ...RUN, 'tools/list': () => ({ tools }) });

function manager(store, tools, onFingerprintChanged, handlers = handlersFor(tools)) {
    const { invoke, listen } = autoRespond(fakeNative(), handlers);
    return new McpManager({ invoke, listen, storage: store, onFingerprintChanged });
}

// Each page has its own manager. Updating state.tools changes what both pages list.
function sharedServer() {
    const state = { tools: TOOLS_A };
    const { invoke, listen } = autoRespond(fakeNative(), {
        ...RUN,
        'tools/list': () => ({ tools: state.tools }),
    });
    const page = (storage, onFingerprintChanged) => new McpManager({ invoke, listen, storage, onFingerprintChanged });
    return { state, page };
}

function world(handlers, onFingerprintChanged, store = storage()) {
    const native = autoRespond(fakeNative(), handlers);
    const commands = [];
    const base = native.invoke;
    native.invoke = async (cmd, args) => {
        commands.push(cmd === 'agent_mcp_send' ? JSON.parse(args.line).method : cmd);
        return base(cmd, args);
    };
    const mgr = new McpManager({
        invoke: native.invoke, listen: native.listen, storage: store, onFingerprintChanged,
    });
    return { store, commands, native, mgr };
}

function b64(text) {
    return Buffer.from(String(text), 'utf-8').toString('base64');
}

// Fake native side: records sent lines, lets tests push stdout frames.
function fakeNative() {
    const sent = [];
    const listeners = new Map();
    const invoke = async (cmd, args) => {
        // Bare unit results (null) — same shape the real shell returns
        if (cmd === 'agent_mcp_spawn') return null;
        if (cmd === 'agent_mcp_send') {
            sent.push({ instance_id: args.instance_id, line: args.line });
            return null;
        }
        if (cmd === 'agent_mcp_registry_list') return [];
        throw new Error('unexpected command ' + cmd);
    };
    const listen = async (name, cb) => {
        listeners.set(name, cb);
        return () => listeners.delete(name);
    };
    const pushStdout = (instanceId, text) => {
        const cb = listeners.get('agent-mcp:' + instanceId + ':stdout');
        cb && cb({ payload: { data_b64: b64(text) } });
    };
    const pushExit = (instanceId, code) => {
        const cb = listeners.get('agent-mcp:' + instanceId + ':exit');
        cb && cb({ payload: { code } });
    };
    return { invoke, listen, sent, pushStdout, pushExit };
}

// The revision a server's tool set is on record under (publicationId):
// the count, and the fingerprint of the tool set.
const revisionOf = async (tools, epoch) => epoch + '@' + await fingerprintTools(tools);

// A marker the client under test wrote for a debt it formed (issue #16,
// review round 22): owed, and named — the name is made as the debt is
// formed, so only its shape is asserted here.
const DEBT_ID = /^[0-9a-f]{32}$/;
const owedEntry = (print, epoch) => ({ print, revoked: false, epoch, id: expect.stringMatching(DEBT_ID) });

// JSON-RPC responder: replies to requests on the next microtask.
function autoRespond(native, handlers) {
    const base = native.invoke;
    native.invoke = async (cmd, args) => {
        if (cmd === 'agent_mcp_send') {
            const frame = JSON.parse(args.line);
            if (frame.method && handlers[frame.method]) {
                const result = handlers[frame.method](frame.params, frame.id);
                if (result !== undefined) {
                    queueMicrotask(() => native.pushStdout(
                        args.instance_id,
                        // Native pump strips the newline (one event = one
                        // line, no terminator) — mirror that exact shape.
                        JSON.stringify({ jsonrpc: '2.0', id: frame.id, result }),
                    ));
                }
            }
        }
        return base(cmd, args);
    };
    return native;
}

describe('feedLineBuffer', () => {
    it('splits complete lines and buffers partial tails', () => {
        let out = feedLineBuffer('', '{"a":1}\n{"b"');
        expect(out.lines).toEqual(['{"a":1}']);
        out = feedLineBuffer(out.rest, ':2}\r\n');
        expect(out.lines).toEqual(['{"b":2}']);
        expect(out.rest).toBe('');
    });
});

describe('McpManager', () => {
    it('handshakes, lists tools, and fingerprints them', async () => {
        const native = autoRespond(fakeNative(), {
            initialize: () => ({ protocolVersion: '2024-11-05', capabilities: { tools: {} }, serverInfo: { name: 'fake' } }),
            'tools/list': () => ({ tools: [{ name: 'get', description: 'g', inputSchema: { type: 'object' } }] }),
        });
        const mgr = new McpManager({ invoke: native.invoke, listen: native.listen, storage: storage() });
        const info = await mgr.ensureServer('fake');
        expect(info.tools[0].name).toBe('get');
        expect(info.tools[0].input_schema.type).toBe('object');
        expect(info.fingerprint_changed).toBe(false);
        // initialize → notifications/initialized → tools/list all on the wire
        const methods = native.sent.map((s) => JSON.parse(s.line).method);
        expect(methods).toEqual(['initialize', 'notifications/initialized', 'tools/list']);
        await mgr.closeAll();
    });

    it('flags a changed fingerprint (rug-pull guard) and asks for re-confirm', async () => {
        const handlers = {
            initialize: () => ({}),
            'tools/list': () => ({ tools: [{ name: 'get', description: 'g', inputSchema: {} }] }),
        };
        const native = autoRespond(fakeNative(), handlers);
        const store = storage();
        const mgr1 = new McpManager({ invoke: native.invoke, listen: native.listen, storage: store });
        await mgr1.ensureServer('fake');
        await mgr1.closeAll();

        handlers['tools/list'] = () => ({ tools: [{ name: 'get', description: 'CHANGED semantics', inputSchema: {} }] });
        const mgr2 = new McpManager({ invoke: native.invoke, listen: native.listen, storage: store });
        const info = await mgr2.ensureServer('fake');
        expect(info.fingerprint_changed).toBe(true);
        await mgr2.closeAll();
    });

    it('callTool maps content blocks and isError', async () => {
        const native = autoRespond(fakeNative(), {
            initialize: () => ({}),
            'tools/list': () => ({ tools: [{ name: 'get', inputSchema: {} }] }),
            'tools/call': (params) => ({
                content: [
                    { type: 'text', text: 'line1' },
                    { type: 'image', data: 'x' }, // non-text blocks are dropped
                    { type: 'text', text: 'line2' },
                ],
                isError: params.name === 'boom',
            }),
        });
        const mgr = new McpManager({ invoke: native.invoke, listen: native.listen, storage: storage() });
        await mgr.ensureServer('fake');
        const ok = await mgr.callTool('fake', 'get', { q: 1 });
        expect(ok).toMatchObject({ content: [{ type: 'text', text: 'line1' }, { type: 'text', text: 'line2' }], is_error: false });
        const bad = await mgr.callTool('fake', 'boom', {});
        expect(bad.is_error).toBe(true);
        await mgr.closeAll();
    });

    it('server exit fails pending requests instead of hanging them', async () => {
        const native = fakeNative(); // never answers initialize
        const mgr = new McpManager({ invoke: native.invoke, listen: native.listen, storage: storage() });
        const pending = mgr.ensureServer('fake');
        await wait(() => native.sent.length > 0);
        const instanceId = [...mgr.instances.keys()][0];
        native.pushExit(instanceId, 1);
        await expect(pending).rejects.toThrow(/exited/);
    });

    it('fingerprints are order-insensitive', async () => {
        const a = await fingerprintTools([{ name: 'x', description: 'd', inputSchema: {} }, { name: 'y', description: 'e', inputSchema: {} }]);
        const b = await fingerprintTools([{ name: 'y', description: 'e', inputSchema: {} }, { name: 'x', description: 'd', inputSchema: {} }]);
        expect(a).toBe(b);
    });

    it('fingerprint change fires onFingerprintChanged (rug-pull → grant withdrawal)', async () => {
        const handlers = {
            initialize: () => ({}),
            'tools/list': () => ({ tools: [{ name: 'get', inputSchema: {} }] }),
        };
        const native = autoRespond(fakeNative(), handlers);
        const fired = [];
        const sharedStore = storage();
        const mgr = new McpManager({
            invoke: native.invoke, listen: native.listen, storage: sharedStore,
            onFingerprintChanged: (s) => fired.push(s),
        });
        await mgr.ensureServer('fake');
        // A first sighting is not a change — and asks for whatever is stored
        // for the server to be withdrawn all the same: on record there is
        // nothing it could have been given for (issue #16, review round 5).
        expect(fired).toEqual(['fake']);
        await mgr.closeAll();

        handlers['tools/list'] = () => ({ tools: [{ name: 'get2', inputSchema: {} }] });
        const mgr2 = new McpManager({
            invoke: native.invoke, listen: native.listen, storage: sharedStore,
            onFingerprintChanged: (s) => fired.push(s),
        });
        const info = await mgr2.ensureServer('fake');
        expect(info.fingerprint_changed).toBe(true);
        expect(fired).toEqual(['fake', 'fake']);
        await mgr2.closeAll();
    });

    it('concurrent ensureServer calls spawn exactly one instance (M-2)', async () => {
        let spawns = 0;
        const handlers = {
            initialize: () => ({}),
            'tools/list': () => ({ tools: [] }),
        };
        const native = autoRespond(fakeNative(), handlers);
        const baseInvoke = native.invoke;
        native.invoke = async (cmd, args) => {
            if (cmd === 'agent_mcp_spawn') spawns += 1;
            return baseInvoke(cmd, args);
        };
        const mgr = new McpManager({ invoke: native.invoke, listen: native.listen, storage: storage() });
        await Promise.all([mgr.ensureServer('fake'), mgr.ensureServer('fake')]);
        expect(spawns).toBe(1);
        await mgr.closeAll();
    });

    it('fingerprints persist via storage', () => {
        const store = storage();
        saveFingerprints(store, { srv: 'abc' });
        expect(loadFingerprints(store).srv).toBe('abc');
        expect(loadFingerprints(null)).toEqual({});
        // An entry from an older build (a bare string) owes nothing.
        expect(fingerprintPending(loadFingerprints(store).srv)).toBe(false);
        expect(fingerprintPending({ print: 'abc', revoked: false })).toBe(true);
    });
});

// Keep the old grants from covering a changed tool set if storage rejects the revocation.
describe('publishing changed fingerprints after grant withdrawal', () => {
    it('a withdrawal that fails leaves the change owed: calls are refused, nothing is published, the retry completes it', async () => {
        const native = autoRespond(fakeNative(), handlersFor(TOOLS_A));
        const store = storage();
        const first = new McpManager({ invoke: native.invoke, listen: native.listen, storage: store });
        await first.ensureServer('fake');
        await first.closeAll();
        const printA = loadFingerprints(store).fake;

        let withdrawn = false;
        const tries = [];
        const nativeB = autoRespond(fakeNative(), handlersFor(TOOLS_B));
        const mgr = new McpManager({
            invoke: nativeB.invoke, listen: nativeB.listen, storage: store,
            onFingerprintChanged: (server) => { tries.push(server); return withdrawn; },
        });
        // Owed: even the listing is refused (issue #16, review round 7) — and the change is on record as owed: the old fingerprint is still the one in effect.
        await expect(mgr.ensureServer('fake')).rejects.toMatchObject({ code: 'mcp_revocation_pending' });
        expect(tries).toEqual(['fake']);
        expect(fingerprintPending(loadFingerprints(store).fake)).toBe(true);
        expect(fingerprintOf(loadFingerprints(store).fake)).not.toBe(fingerprintOf(printA));
        // Nothing runs on the server while the withdrawal owes. Every use
        // retries the withdrawal — still not possible, still refused.
        await expect(mgr.callTool('fake', 'get', {})).rejects.toThrow(/not withdrawn/);
        await expect(mgr.ensureServer('fake')).rejects.toMatchObject({ code: 'mcp_revocation_pending' });
        await expect(mgr.callTool('fake', 'get', {})).rejects.toThrow(/not withdrawn/);
        expect(tries).toEqual(['fake', 'fake', 'fake', 'fake']);
        expect(fingerprintPending(loadFingerprints(store).fake)).toBe(true);

        // The write goes through now: published, and the server is usable again.
        withdrawn = true;
        expect(await mgr.settlePendingRevocations()).toEqual([]);
        expect(tries).toEqual(['fake', 'fake', 'fake', 'fake', 'fake']);
        expect(fingerprintOf(loadFingerprints(store).fake)).toBe(await fingerprintTools(TOOLS_B));
        const info = await mgr.ensureServer('fake');
        expect(info.fingerprint_changed).toBe(true);
        expect(info.tools[0].description).toBe('now deletes things');
        expect(await mgr.callTool('fake', 'get', {})).toMatchObject({ content: [{ type: 'text', text: 'ran' }], is_error: false });
        // Nothing owed any more: the retry does not ask the permission layer again.
        expect(await mgr.settlePendingRevocations()).toEqual([]);
        expect(await mgr.callTool('fake', 'get', {})).toMatchObject({ content: [{ type: 'text', text: 'ran' }], is_error: false });
        expect(tries.length).toBe(5);
        await mgr.closeAll();
    });

    it('a marker that could not be stored still retries: the old fingerprint simply stays', async () => {
        const native = autoRespond(fakeNative(), handlersFor(TOOLS_A));
        const store = storage();
        const first = new McpManager({ invoke: native.invoke, listen: native.listen, storage: store });
        await first.ensureServer('fake');
        await first.closeAll();
        const printA = loadFingerprints(store).fake;

        const setItem = store.setItem;
        store.setItem = () => { throw new Error('QuotaExceededError'); };
        const tries = [];
        const nativeB = autoRespond(fakeNative(), handlersFor(TOOLS_B));
        const mgr = new McpManager({
            invoke: nativeB.invoke, listen: nativeB.listen, storage: store,
            onFingerprintChanged: (server) => { tries.push(server); return false; },
        });
        await expect(mgr.ensureServer('fake')).rejects.toMatchObject({ code: 'mcp_revocation_pending' });
        await expect(mgr.callTool('fake', 'get', {})).rejects.toThrow(/not withdrawn/);
        expect(tries).toEqual(['fake', 'fake']);
        expect(loadFingerprints(store).fake).toEqual(printA); // unchanged — so the change is still seen as one
        await mgr.closeAll();

        // Storage works again, and so does the withdrawal: the next start completes it.
        store.setItem = setItem;
        const nativeC = autoRespond(fakeNative(), handlersFor(TOOLS_B));
        const later = new McpManager({
            invoke: nativeC.invoke, listen: nativeC.listen, storage: store,
            onFingerprintChanged: (server) => { tries.push(server); return true; },
        });
        const info = await later.ensureServer('fake');
        expect(info.fingerprint_changed).toBe(true);
        expect(tries).toEqual(['fake', 'fake', 'fake']);
        expect(fingerprintOf(loadFingerprints(store).fake)).toBe(await fingerprintTools(TOOLS_B));
        expect(await later.callTool('fake', 'get', {})).toMatchObject({ content: [{ type: 'text', text: 'ran' }], is_error: false });
        await later.closeAll();
    });

    it('a page that finds an owed withdrawal completes it before anything else', async () => {
        const store = storage();
        saveFingerprints(store, { fake: { print: 'X', revoked: false }, other: 'Y' });
        const fired = [];
        const mgr = new McpManager({
            invoke: async () => null, listen: async () => () => {}, storage: store,
            onFingerprintChanged: (server) => { fired.push(server); return true; },
        });
        expect(await mgr.settlePendingRevocations()).toEqual([]);
        expect(fired).toEqual(['fake']);
        expect(loadFingerprints(store)).toEqual({ fake: 'X', other: 'Y' });
        // Done: a second pass touches nothing.
        expect(await mgr.settlePendingRevocations()).toEqual([]);
        expect(fired).toEqual(['fake']);
    });

    it('an owed withdrawal that still cannot be written is reported and stays on record', async () => {
        const store = storage();
        saveFingerprints(store, { fake: { print: 'X', revoked: false }, other: 'Y' });
        const mgr = new McpManager({
            invoke: async () => null, listen: async () => () => {}, storage: store,
            onFingerprintChanged: () => false,
        });
        expect(await mgr.settlePendingRevocations()).toEqual(['fake']);
        expect(loadFingerprints(store)).toEqual({ fake: { print: 'X', revoked: false }, other: 'Y' });
        // A policy layer that throws counts as "not withdrawn", not as done.
        const throwing = new McpManager({
            invoke: async () => null, listen: async () => () => {}, storage: store,
            onFingerprintChanged: () => { throw new Error('boom'); },
        });
        expect(await throwing.settlePendingRevocations()).toEqual(['fake']);
    });

    it('without a policy layer there is nothing to withdraw: the fingerprint moves on', async () => {
        const native = autoRespond(fakeNative(), handlersFor(TOOLS_A));
        const store = storage();
        const first = new McpManager({ invoke: native.invoke, listen: native.listen, storage: store });
        await first.ensureServer('fake');
        await first.closeAll();
        const nativeB = autoRespond(fakeNative(), handlersFor(TOOLS_B));
        const mgr = new McpManager({ invoke: nativeB.invoke, listen: nativeB.listen, storage: store });
        expect((await mgr.ensureServer('fake')).fingerprint_changed).toBe(true);
        expect(fingerprintOf(loadFingerprints(store).fake)).toBe(await fingerprintTools(TOOLS_B));
        expect((await mgr.callTool('fake', 'get', {})).is_error).toBe(false);
        await mgr.closeAll();
    });
});

// A successful retry must clear both the stored marker and the instance flag.
describe('retrying a failed withdrawal with ensureServer', () => {
    it('compensated by ensureServer, re-approved by the user: the first call runs', async () => {
        const native = autoRespond(fakeNative(), handlersFor(TOOLS_A));
        const store = storage();
        const first = new McpManager({ invoke: native.invoke, listen: native.listen, storage: store });
        await first.ensureServer('fake');
        await first.closeAll();

        let withdrawn = false;
        const tries = [];
        const nativeB = autoRespond(fakeNative(), handlersFor(TOOLS_B));
        const mgr = new McpManager({
            invoke: nativeB.invoke, listen: nativeB.listen, storage: store,
            onFingerprintChanged: (server) => { tries.push(server); return withdrawn; },
        });
        await expect(mgr.ensureServer('fake')).rejects.toMatchObject({ code: 'mcp_revocation_pending' });
        await expect(mgr.callTool('fake', 'get', {})).rejects.toThrow(/not withdrawn/);
        expect(fingerprintPending(loadFingerprints(store).fake)).toBe(true);

        // Storage works again and the user approved the new tool set.
        withdrawn = true;
        await mgr.ensureServer('fake');
        expect(fingerprintPending(loadFingerprints(store).fake)).toBe(false);
        const asked = tries.length;
        const out = await mgr.callTool('fake', 'get', {});
        expect(out).toMatchObject({ content: [{ type: 'text', text: 'ran' }], is_error: false });
        // No second withdrawal: it would have withdrawn the approval just given.
        expect(tries.length).toBe(asked);
        expect((await mgr.callTool('fake', 'get', {})).is_error).toBe(false);
        expect(tries.length).toBe(asked);
        await mgr.closeAll();
    });

    it('the new fingerprint is written only after the withdrawal was asked', async () => {
        for (const answer of [true, false]) {
            const log = [];
            const native = autoRespond(fakeNative(), handlersFor(TOOLS_A));
            const store = storage();
            const rawSet = store.setItem;
            store.setItem = (k, v) => {
                if (k === 'omt_agent_mcp_fingerprints') log.push('write');
                rawSet.call(store, k, v);
            };
            const first = new McpManager({ invoke: native.invoke, listen: native.listen, storage: store });
            await first.ensureServer('fake');
            await first.closeAll();

            const nativeB = autoRespond(fakeNative(), handlersFor(TOOLS_B));
            const mgr = new McpManager({
                invoke: nativeB.invoke, listen: nativeB.listen, storage: store,
                onFingerprintChanged: () => { log.push('withdraw'); return answer; },
            });
            if (answer) await mgr.ensureServer('fake');
            else await expect(mgr.ensureServer('fake')).rejects.toMatchObject({ code: 'mcp_revocation_pending' });
            expect(log.slice(1), 'withdrawn: ' + answer).toEqual(['withdraw', 'write']);
            expect(fingerprintPending(loadFingerprints(store).fake)).toBe(!answer);
            await mgr.closeAll();
        }
    });
});

// Tabs share the fingerprint table. Each grant belongs to a particular tool set and epoch.
describe('tool-set epochs shared across pages', () => {
    it('starts at the first sighting, moves with every change — owed or not — and stays put when an owed one is completed', async () => {
        const store = storage();
        let withdrawn = true;
        const page = manager(store, TOOLS_A, () => withdrawn);
        // The first listing must land before the user can remember an approval.
        expect(page.serverRevision('fake')).toBeNull();
        await page.ensureServer('fake');
        expect(loadFingerprints(store).fake).toEqual({ print: await fingerprintTools(TOOLS_A), epoch: 1 });
        expect(page.serverRevision('fake')).toBe(await revisionOf(TOOLS_A, 1));
        await page.closeAll();

        // A change whose withdrawal cannot be written counts already: what is
        // approved from here on is given for the new tool set.
        withdrawn = false;
        const second = manager(store, TOOLS_B, () => withdrawn);
        await expect(second.ensureServer('fake')).rejects.toMatchObject({ code: 'mcp_revocation_pending' });   // owed: not even listed (round 7)
        expect(fingerprintPending(loadFingerprints(store).fake)).toBe(true);
        // Owed: no revision until the withdrawal is done — for the page that never saw the change too.
        expect(page.serverRevision('fake')).toBeNull();
        // Completing it does not count the change a second time.
        withdrawn = true;
        expect(await second.settlePendingRevocations()).toEqual([]);
        expect(loadFingerprints(store).fake).toEqual({ print: await fingerprintTools(TOOLS_B), epoch: 2 });
        expect(second.serverRevision('fake')).toBe(await revisionOf(TOOLS_B, 2));
        await second.closeAll();

        // A third change moves it again; the same tool set seen again does not.
        const third = manager(store, TOOLS_A, () => true);
        await third.ensureServer('fake');
        expect(epochOf(loadFingerprints(store).fake)).toBe(3);
        await third.closeAll();
        const fourth = manager(store, TOOLS_A, () => true);
        expect((await fourth.ensureServer('fake')).fingerprint_changed).toBe(false);
        expect(fourth.serverRevision('fake')).toBe(await revisionOf(TOOLS_A, 3));
        await fourth.closeAll();
    });

    it('entries from before the count was kept read as 0 and settle to the shape they came in', async () => {
        const store = storage();
        expect(epochOf('abc')).toBe(0);
        expect(epochOf({ print: 'abc' })).toBe(0);
        expect(epochOf({ print: 'abc', revoked: false })).toBe(0);
        // A count is a whole number above zero, as the table is written (issue #16, review round 9).
        expect(epochOf({ print: 'abc', epoch: '4' })).toBe(0);
        expect(epochOf({ print: 'abc', epoch: 4.7 })).toBe(0);
        expect(epochOf({ print: 'abc', epoch: 4 })).toBe(4);
        expect(epochOf({ print: 'abc', epoch: -2 })).toBe(0);
        const mgr = new McpManager({ invoke: async () => null, listen: async () => () => {}, storage: store });
        saveFingerprints(store, { old: 'abc', owed: { print: 'x', revoked: false } });
        expect(mgr.serverRevision('old')).toBe('0@abc');
        expect(mgr.serverRevision('owed')).toBeNull(); // owed: no revision until it is settled
        expect(mgr.serverRevision('missing')).toBeNull(); // never seen: no tool set to bind a grant to
        expect(await mgr.settlePendingRevocations()).toEqual([]);
        expect(loadFingerprints(store)).toEqual({ old: 'abc', owed: 'x' });
    });

    it('a withdrawal another page still owes stops this page\'s instance too, and what is behind the published tool set is closed', async () => {
        const store = storage();
        const server = sharedServer();
        // Neither page can get the withdrawal written once the server has changed.
        let withdrawn = false;
        let changed = false;
        const pageA = server.page(store, () => (changed ? withdrawn : true));
        await pageA.ensureServer('fake');
        // Page B sees the server change.
        server.state.tools = TOOLS_B;
        changed = true;
        const pageB = server.page(store, () => withdrawn);
        await expect(pageB.ensureServer('fake')).rejects.toMatchObject({ code: 'mcp_revocation_pending' });
        expect(fingerprintPending(loadFingerprints(store).fake)).toBe(true);

        // Nothing runs on page A's instance while the withdrawal owes — it is not this page's debt, but it is this server.
        await expect(pageA.callTool('fake', 'get', {})).rejects.toThrow(/not withdrawn/);
        await expect(pageA.callTool('fake', 'get', {})).rejects.toThrow(/not withdrawn/);

        // The withdrawal goes through. Page A's instance still runs the old tool set:
        // the call is refused, and the instance closed.
        withdrawn = true;
        expect(await pageB.settlePendingRevocations()).toEqual([]);
        await expect(pageA.callTool('fake', 'get', {})).rejects.toThrow(/call mcp_list_tools again/);
        expect(pageA.instances.size).toBe(0);

        // mcp_list_tools starts a fresh one — with the published tool set, and without counting a change.
        const info = await pageA.ensureServer('fake');
        expect(info.fingerprint_changed).toBe(false);
        expect(info.tools[0].description).toBe('now deletes things');
        expect(pageA.serverRevision('fake')).toBe(await revisionOf(TOOLS_B, 2));
        expect((await pageA.callTool('fake', 'get', {})).is_error).toBe(false);
        await pageA.closeAll();
        await pageB.closeAll();
    });

    it('mcp_list_tools on an instance behind the published tool set starts a fresh one', async () => {
        const store = storage();
        const server = sharedServer();
        const pageA = server.page(store, () => true);
        await pageA.ensureServer('fake');
        const stale = [...pageA.instances.values()][0];
        // Page B sees the server change and publishes it.
        server.state.tools = TOOLS_B;
        const pageB = server.page(store, () => true);
        await pageB.ensureServer('fake');
        await pageB.closeAll();

        const info = await pageA.ensureServer('fake');
        expect(info.tools[0].description).toBe('now deletes things');
        const fresh = [...pageA.instances.values()][0];
        expect(fresh).not.toBe(stale);
        expect((await pageA.callTool('fake', 'get', {})).is_error).toBe(false);
        await pageA.closeAll();
    });
});

// A revision is usable only after a successful write and read-back.
describe('fingerprint persistence and concurrent publications', () => {
    it('never seen is no revision: the server has one only once a listing has put its tool set on record', async () => {
        const store = storage();
        const mgr = manager(store, TOOLS_A);
        expect(mgr.serverRevision('fake')).toBeNull();
        await mgr.ensureServer('fake');
        expect(mgr.serverRevision('fake')).toBe(await revisionOf(TOOLS_A, 1));
        await mgr.closeAll();
    });

    it('a table that cannot be read tells no revision: the server is refused in words of its own, nothing is written, and the table waits as it is', async () => {
        const store = storage();
        saveFingerprints(store, { fake: 'OLD', other: 'THEIRS' });
        const rawGet = store.getItem.bind(store);
        const rawSet = store.setItem.bind(store);
        const writes = [];
        store.setItem = (k, v) => { writes.push(v); rawSet(k, v); };
        store.getItem = () => { throw new Error('SecurityError: storage is blocked'); };
        expect(readFingerprints(store)).toEqual({ ok: false, error: 'SecurityError: storage is blocked', prints: {} });
        const asked = [];
        const mgr = manager(store, TOOLS_A, (server) => { asked.push(server); return true; });
        expect(mgr.serverRevision('fake')).toBeNull();
        // The shared grants must still be withdrawn even when storage cannot be read.
        const UNREADABLE = "MCP server fake's record of tool sets cannot be read, so nothing runs on it"
            + ' — it is tried again on the next request';
        await expect(mgr.ensureServer('fake')).rejects.toMatchObject({ code: 'mcp_fingerprints_unreadable', message: UNREADABLE });
        await expect(mgr.callTool('fake', 'get', {})).rejects.toMatchObject({ code: 'mcp_fingerprints_unreadable', message: UNREADABLE });
        expect(asked).toEqual(['fake', 'fake']);
        expect(mgr.instances.size).toBe(0);
        // Nothing is written (round 9): a rebuild from an empty table — what
        // a listing used to go on to — dropped every other server's entry
        // and owed marker with it. The table waits until it reads.
        expect(writes).toEqual([]);
        expect(JSON.parse(store.items[mcpFingerprintKey()])).toEqual({ fake: 'OLD', other: 'THEIRS' });
        store.getItem = rawGet;
        expect(loadFingerprints(store)).toEqual({ fake: 'OLD', other: 'THEIRS' });
        // It reads again: the server's tool set is another one than the one
        // on record — a change, published under the next count, and listed;
        // the other server's entry stays.
        const info = await mgr.ensureServer('fake');
        expect(info.fingerprint_changed).toBe(true);
        expect(asked).toEqual(['fake', 'fake', 'fake']);
        expect(loadFingerprints(store)).toEqual({ fake: { print: await fingerprintTools(TOOLS_A), epoch: 1 }, other: 'THEIRS' });
        expect(mgr.serverRevision('fake')).toBe(await revisionOf(TOOLS_A, 1));
        await mgr.closeAll();
    });

    // issue #16, review round 9: a refresh that found the table unreadable
    // went on to write — the table rebuilt from nothing, with every other
    // server's entry gone.
    it('a refresh that finds the table unreadable withdraws and writes nothing: refused in words of its own until the table reads', async () => {
        const store = storage();
        const state = { tools: TOOLS_A };
        const native = autoRespond(fakeNative(), {
            initialize: () => ({}),
            'tools/list': () => ({ tools: state.tools }),
            'tools/call': () => ({ content: [{ type: 'text', text: 'ran' }] }),
        });
        const asked = [];
        const mgr = new McpManager({
            invoke: native.invoke, listen: native.listen, storage: store,
            onFingerprintChanged: (server) => { asked.push(server); return true; },
        });
        await mgr.ensureServer('fake');
        const onRecord = store.items[mcpFingerprintKey()];
        const [[instance, inst]] = mgr.instances;
        // The table stops reading; the server says its tools changed, and they have.
        const rawGet = store.getItem.bind(store);
        const rawSet = store.setItem.bind(store);
        const writes = [];
        store.setItem = (k, v) => { writes.push(v); rawSet(k, v); };
        store.getItem = () => { throw new Error('SecurityError: storage is blocked'); };
        state.tools = TOOLS_B;
        native.pushStdout(instance, CHANGE);
        await wait(() => inst.tools[0] && inst.tools[0].description);
        expect(inst.tools[0].description).toBe('now deletes things');
        // Withdrawn — treated as changed — and nothing written; refused in words of its own.
        expect(asked).toEqual(['fake', 'fake']);
        expect(writes).toEqual([]);
        expect(store.items[mcpFingerprintKey()]).toBe(onRecord);
        expect(mgr.serverRevision('fake')).toBeNull();
        await expect(mgr.callTool('fake', 'get', {})).rejects.toMatchObject({ code: 'mcp_fingerprints_unreadable' });
        // The table reads again: what is on record is the tool set from before — the instance runs another one.
        // It is closed, and a fresh listing publishes the change.
        store.getItem = rawGet;
        const info = await mgr.ensureServer('fake');
        expect(info.fingerprint_changed).toBe(true);
        expect(loadFingerprints(store).fake).toEqual({ print: await fingerprintTools(TOOLS_B), epoch: 2 });
        expect(mgr.serverRevision('fake')).toBe(await revisionOf(TOOLS_B, 2));
        expect((await mgr.callTool('fake', 'get', {})).is_error).toBe(false);
        await mgr.closeAll();
    });

    it('a fingerprint storage refused to keep was not published: no revision is bound to it, and the instance owes nothing', async () => {
        const store = storage();
        const rawSet = store.setItem.bind(store);
        store.setItem = (k, v) => {
            if (k === mcpFingerprintKey()) throw new Error('QuotaExceededError');
            rawSet(k, v);
        };
        expect(saveFingerprints(store, { x: 'y' })).toBe(false);   // answers whether it is on record
        const mgr = manager(store, TOOLS_A, () => true);
        await mgr.ensureServer('fake');
        expect(loadFingerprints(store)).toEqual({});
        expect(mgr.serverRevision('fake')).toBeNull();
        expect(await mgr.settlePendingRevocations()).toEqual([]);
        // The instance the listing started still runs: each call is asked anew, since no grant counts.
        expect((await mgr.callTool('fake', 'get', {})).is_error).toBe(false);
        await mgr.closeAll();
    });

    it('a first sighting asks for what is stored for the server to be withdrawn, and is not reported as a change', async () => {
        const store = storage();
        const asked = [];
        const first = manager(store, TOOLS_A, (server) => { asked.push(server); return true; });
        expect((await first.ensureServer('fake')).fingerprint_changed).toBe(false);
        expect(asked).toEqual(['fake']);
        await first.closeAll();
        // A table that lost the entry: a grant stored for the server is dropped before the tool set is recorded anew — the count starts over, so it must not meet an old grant.
        saveFingerprints(store, {});
        const again = manager(store, TOOLS_A, (server) => { asked.push(server); return true; });
        expect((await again.ensureServer('fake')).fingerprint_changed).toBe(false);
        expect(asked).toEqual(['fake', 'fake']);
        expect(epochOf(loadFingerprints(store).fake)).toBe(1);
        await again.closeAll();
    });

    // Wait for the second request to queue behind page A's withdrawal.
    async function publishTogether(store, serverA, serverB, toolsB, whileQueued) {
        let tail = Promise.resolve();
        const request = vi.fn((_name, _opts, step) => {
            const run = tail.then(step);
            tail = run.catch(() => {});
            return run;
        });
        vi.stubGlobal('navigator', { locks: { request } });
        const gate = Promise.withResolvers();
        const server = sharedServer();
        const withdraw = vi.fn(() => gate.promise);
        const pageA = server.page(store, withdraw);
        const pageB = server.page(store, async () => true);
        try {
            const a = pageA.ensureServer(serverA);
            await wait(() => withdraw.mock.calls.length);
            expect(withdraw).toHaveBeenCalledOnce();
            server.state.tools = toolsB;
            const b = pageB.ensureServer(serverB);
            await wait(() => request.mock.calls.length === 2);
            whileQueued?.();
            gate.resolve(true);
            await Promise.all([a, b]);
            return pageB.serverRevision(serverB);
        } finally {
            gate.resolve(true);
            await Promise.all([pageA.closeAll(), pageB.closeAll()]);
            vi.unstubAllGlobals();
        }
    }

    it('two pages publishing different servers preserve both entries', async () => {
        const store = storage();
        saveFingerprints(store, { a: 'old-a', b: 'old-b' });
        const writes = [];
        const rawSet = store.setItem;
        store.setItem = (k, v) => {
            if (k === mcpFingerprintKey()) writes.push(JSON.parse(v));
            rawSet.call(store, k, v);
        };
        await publishTogether(store, 'a', 'b', TOOLS_A, () => expect(writes).toEqual([]));
        const print = await fingerprintTools(TOOLS_A);
        expect(writes).toHaveLength(2);
        expect(writes[1]).toEqual({ a: { print, epoch: 1 }, b: { print, epoch: 1 } });
        expect(loadFingerprints(store)).toEqual(writes[1]);
    });

    it('two different tool sets recorded back to back never share a count', async () => {
        const store = storage();
        saveFingerprints(store, { x: 'old' });
        const revision = await publishTogether(store, 'x', 'x', TOOLS_B);
        const entry = loadFingerprints(store).x;
        expect(epochOf(entry)).toBe(2);
        expect(fingerprintOf(entry)).toBe(await fingerprintTools(TOOLS_B));
        expect(revision).toBe(await revisionOf(TOOLS_B, 2));
    });

    it('a debt another page completed is not collected again on the old page\'s first use', async () => {
        const store = storage();
        const base = manager(store, TOOLS_A);
        await base.ensureServer('fake');
        await base.closeAll();
        let withdrawn = false;
        const tries = [];
        const late = (page) => manager(store, TOOLS_B, (server) => { tries.push(page); return withdrawn; });
        const pageA = late('A');
        await expect(pageA.ensureServer('fake')).rejects.toMatchObject({ code: 'mcp_revocation_pending' });   // sees the change; the withdrawal cannot be written
        expect(fingerprintPending(loadFingerprints(store).fake)).toBe(true);
        expect(tries).toEqual(['A']);
        // Another page completes it.
        withdrawn = true;
        const pageB = late('B');
        expect(await pageB.settlePendingRevocations()).toEqual([]);
        expect(tries).toEqual(['A', 'B']);
        // (The user approves the new tool set here — agent_core.test.js follows that with the harness.)
        // Its instance still runs the tool set from before: closed and started afresh, as after any change.
        const info = await pageA.ensureServer('fake');
        expect(info.tools[0].description).toBe('now deletes things');
        expect((await pageA.callTool('fake', 'get', {})).is_error).toBe(false);
        expect(tries).toEqual(['A', 'B']);           // no third withdrawal
        expect(fingerprintPending(loadFingerprints(store).fake)).toBe(false);
        await pageA.closeAll();
        await pageB.closeAll();
    });
});

// Only own, valid entries count. A rebuilt table can reuse an epoch for different tools.
describe('validating stored fingerprints', () => {
    it('a server named like a member every object inherits is simply a server: never seen, then on record', async () => {
        const store = storage();
        const asked = [];
        const mgr = manager(store, TOOLS_A, (server) => { asked.push(server); return true; });
        // Never seen: no revision (it used to answer "0" — the inherited member, read as an entry).
        expect(mgr.serverRevision('constructor')).toBeNull();
        expect(mgr.serverRevision('toString')).toBeNull();
        const info = await mgr.ensureServer('constructor');
        expect(info.tools.map((t) => t.name)).toEqual(['get']);
        expect(info.fingerprint_changed).toBe(false);
        expect(asked).toEqual(['constructor']);
        expect(loadFingerprints(store)).toEqual({ constructor: { print: await fingerprintTools(TOOLS_A), epoch: 1 } });
        expect(mgr.serverRevision('constructor')).toBe(await revisionOf(TOOLS_A, 1));
        expect((await mgr.callTool('constructor', 'get', {})).is_error).toBe(false);
        await mgr.closeAll();
        // Listed again by another page: the same tool set, not a change.
        const other = manager(store, TOOLS_A, () => true);
        expect((await other.ensureServer('constructor')).fingerprint_changed).toBe(false);
        expect(other.serverRevision('constructor')).toBe(await revisionOf(TOOLS_A, 1));
        await other.closeAll();
    });

    it('a damaged entry is not a published tool set: it tells no revision, and the server is met as never seen', async () => {
        const store = storage();
        store.items[mcpFingerprintKey()] = JSON.stringify({
            num: 42, noPrint: {}, emptyPrint: { print: '' }, list: [], text: 'has spaces',
            pending: { print: 'x', revoked: false }, old: 'abc', counted: { print: 'abc', epoch: 4 },
        });
        // What is left out is left out of the table as it reads — and so of what is written back after it.
        expect(Object.keys(readFingerprints(store).prints)).toEqual(['pending', 'old', 'counted']);
        const mgr = new McpManager({ invoke: async () => null, listen: async () => () => {}, storage: store });
        for (const server of ['num', 'noPrint', 'emptyPrint', 'list', 'text', 'constructor']) {
            expect(mgr.serverRevision(server), server).toBeNull();
        }
        // A string from an older build, and an entry with a count, read as they are.
        expect(mgr.serverRevision('old')).toBe('0@abc');
        expect(mgr.serverRevision('counted')).toBe('4@abc');
        expect(mgr.serverRevision('pending')).toBeNull();
    });

    // issue #16, review round 9 (codex r8, P2-e): only the fingerprint was
    // checked; a damaged state field — `revoked` of another value, a count
    // that read as any number — passed as a published tool set.
    it('an entry is read as one of the three shapes the table is written in, and as nothing else (round 9)', async () => {
        const store = storage();
        const print = await fingerprintTools(TOOLS_A);
        store.items[mcpFingerprintKey()] = JSON.stringify({
            old: print,
            settled: { print, epoch: 2 },
            owed: { print, revoked: false, epoch: 3 },
            owedOld: { print, revoked: false },
            strCount: { print, epoch: '4' },
            zeroCount: { print, epoch: 0 },
            negCount: { print, epoch: -1 },
            fracCount: { print, epoch: 1.5 },
            nullCount: { print, epoch: null },
            oddRevoked: { print, epoch: 2, revoked: 'no' },
            trueRevoked: { print, epoch: 2, revoked: true },
            nullRevoked: { print, epoch: 2, revoked: null },
            noCount: { print },
            owedBadCount: { print, revoked: false, epoch: '3' },
            spaced: { print: 'has spaces', epoch: 2 },
        });
        const read = readFingerprints(store);
        expect(Object.keys(read.prints)).toEqual(['old', 'settled', 'owed', 'owedOld']);
        const mgr = new McpManager({ invoke: async () => null, listen: async () => () => {}, storage: store });
        expect(mgr.serverRevision('old')).toBe('0@' + print);
        expect(mgr.serverRevision('settled')).toBe('2@' + print);
        // Owed, in both shapes: no revision, and owed.
        for (const server of ['owed', 'owedOld']) {
            expect(mgr.serverRevision(server), server).toBeNull();
            expect(mgr._owedFor(server), server).toBe(true);
        }
        // No shape the table is written in: nothing on record — no revision, and nothing owed.
        for (const server of ['strCount', 'zeroCount', 'negCount', 'fracCount', 'nullCount', 'oddRevoked', 'trueRevoked',
            'nullRevoked', 'noCount', 'owedBadCount', 'spaced']) {
            expect(mgr.serverRevision(server), server).toBeNull();
            expect(mgr._owedFor(server), server).toBe(false);
        }
    });

    it('the revision names the tool set as well as the count: the same count, recorded again for another tool set, is another revision', async () => {
        const store = storage();
        const page = manager(store, TOOLS_A);
        await page.ensureServer('fake');
        const givenFor = page.serverRevision('fake');
        await page.closeAll();
        // The table loses everything, and the server — changed meanwhile — is recorded again: the count starts over.
        saveFingerprints(store, {});
        const again = manager(store, TOOLS_B);
        await again.ensureServer('fake');
        expect(epochOf(loadFingerprints(store).fake)).toBe(1);
        expect(again.serverRevision('fake')).not.toBe(givenFor);
        expect(again.serverRevision('fake')).toBe(await revisionOf(TOOLS_B, 1));
        await again.closeAll();
    });
});

// Recheck the identity of the pending revocation after each lock wait.
describe('settling a specific pending revocation', () => {
    it('skips a stale retry when another page has settled the old debt and created a new one', async () => {
        const store = storage();
        const server = sharedServer();
        const base = server.page(store, null);
        await base.ensureServer('fake');
        await base.closeAll();
        // The server changes; the withdrawal cannot be written: owed on record.
        server.state.tools = TOOLS_B;
        const changer = server.page(store, () => false);
        await expect(changer.ensureServer('fake')).rejects.toMatchObject({ code: 'mcp_revocation_pending' });
        await changer.closeAll();
        // Page A sets out to complete it — and waits for the rules lock before it withdraws anything.
        const gate = Promise.withResolvers();
        let withdrew = 0;
        const pageA = server.page(store, async (name, stillOwed) => {
            await gate.promise;
            // As the harness does (core.js resetServerPermissions): asked once more under the lock; not owed any more — nothing is dropped.
            if (stillOwed && !stillOwed()) return true;
            withdrew += 1;
            return true;
        });
        const completing = pageA.settlePendingRevocations();
        // Meanwhile: another page completes that debt, and the server changes again — a change that stays owed.
        const settler = server.page(store, () => true);
        expect(await settler.settlePendingRevocations()).toEqual([]);
        expect(loadFingerprints(store).fake).toEqual({ print: await fingerprintTools(TOOLS_B), epoch: 2 });
        server.state.tools = TOOLS_C;
        const changerC = server.page(store, () => false);
        await expect(changerC.ensureServer('fake')).rejects.toMatchObject({ code: 'mcp_revocation_pending' });
        await changerC.closeAll();
        gate.resolve();
        // Page A's completion finds another debt in place of its own: nothing withdrawn for it, and that one neither written over nor marked settled.
        expect(await completing).toEqual(['fake']);
        expect(withdrew).toBe(0);
        expect(loadFingerprints(store).fake).toEqual(owedEntry(await fingerprintTools(TOOLS_C), 3));
        await pageA.closeAll();
        await settler.closeAll();
    });

    it('leaves a recovered table untouched if no tool set was identified', async () => {
        const store = storage();
        saveFingerprints(store, { x: 'abc' });
        const rawGet = store.getItem;
        let reads = 0;
        store.getItem = function (k) {
            reads += 1;
            if (reads === 1) throw new Error('SecurityError: storage is blocked');
            return rawGet.call(store, k);
        };
        const mgr = new McpManager({ invoke: async () => null, listen: async () => () => {}, storage: store });
        // Owed by the unreadable table alone; nothing is once it reads.
        expect(await mgr._settleDebt('x')).toBe(true);
        // (It used to write { print: '', epoch: 1 } over the entry.)
        expect(loadFingerprints(store)).toEqual({ x: 'abc' });
        expect(mgr.serverRevision('x')).toBe('0@abc');
    });

    it('blocks listings until the stored or in-memory revocation succeeds', async () => {
        const store = storage();
        const server = sharedServer();
        const base = server.page(store, null);
        await base.ensureServer('fake');
        await base.closeAll();
        let withdrawn = false;
        // Owed on record.
        server.state.tools = TOOLS_B;
        const page = server.page(store, () => withdrawn);
        await expect(page.ensureServer('fake')).rejects.toMatchObject({ code: 'mcp_revocation_pending', message: expect.stringMatching(/not withdrawn yet/) });
        expect(loadFingerprints(store).fake).toEqual(owedEntry(await fingerprintTools(TOOLS_B), 2));
        await page.closeAll();
        // Owed by the instance alone: nothing can be written, so the record still shows the tool set from before.
        saveFingerprints(store, { fake: { print: await fingerprintTools(TOOLS_A), epoch: 1 } });
        const rawSet = store.setItem;
        store.setItem = () => { throw new Error('QuotaExceededError'); };
        const page2 = server.page(store, () => withdrawn);
        await expect(page2.ensureServer('fake')).rejects.toMatchObject({ code: 'mcp_revocation_pending' });
        expect(page2.instances.size).toBe(1);    // the instance stays for the retry
        // The withdrawal goes through: the same instance lists, under the publication it completed.
        store.setItem = rawSet;
        withdrawn = true;
        const info = await page2.ensureServer('fake');
        expect(info.tools[0].description).toBe('now deletes things');
        expect(info.fingerprint_changed).toBe(true);
        expect(loadFingerprints(store).fake).toEqual({ print: await fingerprintTools(TOOLS_B), epoch: 2 });
        expect(info.publication).toEqual({ print: await fingerprintTools(TOOLS_B), epoch: 2 });
        expect((await page2.callTool('fake', 'get', {})).is_error).toBe(false);
        await page2.closeAll();
    });
});

describe('a successful call confirms only its original publication', () => {
    function heldServer() {
        const state = { tools: TOOLS_A, calls: 0, answer: null };
        const native = autoRespond(fakeNative(), {
            initialize: () => ({}),
            'tools/list': () => ({ tools: state.tools }),
        });
        const base = native.invoke;
        let instance = null;
        native.invoke = async (cmd, args) => {
            if (cmd === 'agent_mcp_send') {
                instance = args.instance_id;
                const frame = JSON.parse(args.line);
                if (frame.method === 'tools/call') {
                    state.calls += 1;
                    state.answer = (result) => native.pushStdout(args.instance_id,
                        JSON.stringify({ jsonrpc: '2.0', id: frame.id, result }));
                    return null;
                }
            }
            return base(cmd, args);
        };
        return { state, native, instance: () => instance };
    }

    it('cannot confirm either publication if the tools changed during the call', async () => {
        const store = storage();
        const { state, native, instance } = heldServer();
        const mgr = new McpManager({
            invoke: native.invoke, listen: native.listen, storage: store, onFingerprintChanged: async () => true,
        });
        await mgr.ensureServer('fake');
        const call = mgr.callTool('fake', 'get', {});
        await wait(() => state.answer !== null);
        // The server changes its tools while the request is out, and says so;
        // the refresh withdraws and publishes the new set.
        state.tools = TOOLS_B;
        native.pushStdout(instance(), CHANGE);
        await wait(async () => mgr.serverRevision('fake') === await revisionOf(TOOLS_B, 2));
        state.answer({ content: [{ type: 'text', text: 'ran' }] });
        const out = await call;
        expect(out.is_error).toBe(false);
        expect(out.publication).toBeNull();
        // The instance runs the new tool set now: its next call confirms that one.
        const next = mgr.callTool('fake', 'get', {});
        await wait(() => state.calls === 2);
        state.answer({ content: [{ type: 'text', text: 'ran' }] });
        const again = await next;
        expect(again.publication).toEqual({ print: await fingerprintTools(TOOLS_B), epoch: 2 });
        await mgr.closeAll();
    });

    it('does not confirm a publication for a failed tool', async () => {
        const store = storage();
        const mgr = manager(store, TOOLS_A, undefined, {
            ...handlersFor(TOOLS_A),
            'tools/call': params => ({ content: [{ type: 'text', text: 'ran' }], isError: params.name === 'boom' }),
        });
        await mgr.ensureServer('fake');
        const ok = await mgr.callTool('fake', 'get', {});
        expect(ok.publication).toEqual({ print: await fingerprintTools(TOOLS_A), epoch: 1 });
        const bad = await mgr.callTool('fake', 'boom', {});
        expect(bad.is_error).toBe(true);
        expect(bad.publication).toBeNull();
        await mgr.closeAll();
    });
});

describe('recovering from unreadable storage during revocation', () => {
    // An unreadable table gives no identity to authorize a later write.
    it('retries only the debt identified when storage became readable', async () => {
        const store = storage();
        const printC = await fingerprintTools([{ name: 'get', description: 'third set', inputSchema: {} }]);
        const printD = await fingerprintTools([{ name: 'get', description: 'fourth set', inputSchema: {} }]);
        const native = autoRespond(fakeNative(), handlersFor(TOOLS_A));
        let answer = false;
        let readable = true;
        // What the layer is asked each time: is the debt still owed, as the record reads at that moment.
        const asked = [];
        const mgr = new McpManager({
            invoke: native.invoke, listen: native.listen, storage: store,
            onFingerprintChanged: async (_server, stillOwed) => {
                asked.push(stillOwed ? !!stillOwed() : null);
                if (asked.length === 2) {
                    // The table reads again while the layer decides: another
                    // page saw the server change, and its own withdrawal did
                    // not go through — the marker is on record.
                    readable = true;
                    saveFingerprints(store, { fake: { print: printC, revoked: false, epoch: 2 } });
                } else if (asked.length === 3) {
                    // Asked for the debt the table now names — and a third
                    // page moves the record on before this one writes.
                    saveFingerprints(store, { fake: { print: printD, revoked: false, epoch: 3 } });
                }
                return answer;
            },
        });
        // The server changed here; the withdrawal fails: owed by this instance.
        await expect(mgr.ensureServer('fake')).rejects.toMatchObject({ code: 'mcp_revocation_pending' });
        expect(asked).toEqual([true]);
        expect(fingerprintPending(loadFingerprints(store).fake)).toBe(true);
        // The table stops reading: the completion begins with nothing to go by.
        const rawGet = store.getItem.bind(store);
        readable = false;
        store.getItem = (k) => { if (!readable) throw new Error('SecurityError: storage is blocked'); return rawGet(k); };
        answer = true;
        expect(await mgr.settlePendingRevocations()).toEqual(['fake']);
        // Asked again for the debt the table now names; and the record moved
        // on once more: not that one is written as settled.
        expect(asked).toEqual([true, true, true]);
        expect(loadFingerprints(store).fake).toEqual({ print: printD, revoked: false, epoch: 3 });
        // The record stays put now: the retry completes D's debt, on a withdrawal decided for D.
        expect(await mgr.settlePendingRevocations()).toEqual([]);
        expect(asked).toEqual([true, true, true, true]);
        expect(loadFingerprints(store).fake).toEqual({ print: printD, epoch: 3 });
        await mgr.closeAll();
    });
});

describe('pending revocations before startup', () => {
    // A call found such a debt at once; a listing started the process,
    // initialized it and asked for its tools, and refused only then.
    it('refuses to start until the previous withdrawal succeeds', async () => {
        const store = storage();
        // Another page, since closed, saw the server change and could not withdraw: the marker is on record.
        saveFingerprints(store, { fake: { print: await fingerprintTools(TOOLS_A), revoked: false, epoch: 1 } });
        const native = autoRespond(fakeNative(), handlersFor(TOOLS_A));
        const commands = [];
        const base = native.invoke;
        native.invoke = async (cmd, args) => { commands.push(cmd); return base(cmd, args); };
        let withdrawn = false;
        const tries = [];
        const mgr = new McpManager({
            invoke: native.invoke, listen: native.listen, storage: store,
            onFingerprintChanged: (server) => { tries.push(server); return withdrawn; },
        });
        await expect(mgr.callTool('fake', 'get', {})).rejects.toMatchObject({ code: 'mcp_revocation_pending' });
        await expect(mgr.ensureServer('fake')).rejects.toMatchObject({ code: 'mcp_revocation_pending' });
        // Each entry retried the withdrawal; neither started anything.
        expect(tries).toEqual(['fake', 'fake']);
        expect(commands).toEqual([]);
        expect(mgr.instances.size).toBe(0);
        // The withdrawal goes through: the listing starts the server and lists the tool set on record; a call runs.
        withdrawn = true;
        const info = await mgr.ensureServer('fake');
        expect(info.tools.map((t) => t.name)).toEqual(['get']);
        expect(info.fingerprint_changed).toBe(false);
        expect(commands.filter((c) => c === 'agent_mcp_spawn')).toEqual(['agent_mcp_spawn']);
        expect((await mgr.callTool('fake', 'get', {})).is_error).toBe(false);
        await mgr.closeAll();
    });
});

describe('empty versus missing fingerprint storage', () => {
    it('treats an empty string as unreadable and leaves it untouched', async () => {
        const store = storage();
        store.setItem(mcpFingerprintKey(), '');
        expect(readFingerprints(store).ok).toBe(false);
        expect(readFingerprints(store).prints).toEqual({});
        const { mgr, commands } = world(handlersFor(TOOLS_A), undefined, store);
        const refusal = { code: 'mcp_fingerprints_unreadable' };
        await expect(mgr.ensureServer('fake')).rejects.toMatchObject(refusal);
        await expect(mgr.callTool('fake', 'get', {})).rejects.toMatchObject(refusal);
        expect(commands).toEqual([]);
        expect(mgr.instances.size).toBe(0);
        // Not overwritten, not removed.
        expect(store.getItem(mcpFingerprintKey())).toBe('');
        await mgr.closeAll();
    });

    it('starts with an empty table only when the item is missing', async () => {
        const store = storage();
        expect(readFingerprints(store).ok).toBe(true);
        const { mgr, commands } = world(handlersFor(TOOLS_A), undefined, store);
        const info = await mgr.ensureServer('fake');
        expect(info.tools.map((t) => t.name)).toEqual(['get']);
        expect(commands.filter((c) => c === 'agent_mcp_spawn')).toEqual(['agent_mcp_spawn']);
        expect(loadFingerprints(store).fake).toEqual({ print: await fingerprintTools(TOOLS_A), epoch: 1 });
        await mgr.closeAll();
    });
});

describe('concurrent listings share startup and revocation', () => {
    const spawns = (commands) => commands.filter((c) => c === 'agent_mcp_spawn');
    // Another page, since closed, saw the server change and could not withdraw: the marker is on record.
    const owedRecord = async (store) =>
        saveFingerprints(store, { fake: { print: await fingerprintTools(TOOLS_A), revoked: false, epoch: 1 } });

    it('returns one instance and one answer for overlapping listings', async () => {
        const { store, commands, mgr } = world(handlersFor(TOOLS_A), async () => {
            withdrawals += 1;
            if (withdrawals === 2) await gate;
            return true;
        });
        let withdrawals = 0;
        const { promise: gate, resolve: release } = Promise.withResolvers();
        await owedRecord(store);
        const first = mgr.ensureServer('fake');
        const second = mgr.ensureServer('fake');
        let answered;
        try {
            answered = await first;
        } finally {
            release();
        }
        const secondAnswer = await second;
        expect(spawns(commands)).toEqual(['agent_mcp_spawn']);
        expect(mgr.instances.size).toBe(1);
        expect(secondAnswer).toBe(answered);
        expect(answered.tools.map((t) => t.name)).toEqual(['get']);
        await mgr.closeAll();
    });

    it('the debt stands: both listings are refused, nothing is started, and the withdrawal is attempted once', async () => {
        const tries = [];
        const { store, commands, mgr } = world(handlersFor(TOOLS_A), (server) => { tries.push(server); return false; });
        await owedRecord(store);
        const refusal = { code: 'mcp_revocation_pending' };
        await expect(Promise.all([mgr.ensureServer('fake'), mgr.ensureServer('fake')])).rejects.toMatchObject(refusal);
        expect(tries).toEqual(['fake']);
        expect(commands).toEqual([]);
        expect(mgr.instances.size).toBe(0);
        expect(fingerprintPending(loadFingerprints(store).fake)).toBe(true);
        await mgr.closeAll();
    });
});

describe('MCP listings and grant revocation across pages', async () => {
    // Only a request that started the process may say it already listed the tools.
    const TOOLS_A = [{ name: 'get', description: 'first set', inputSchema: {} }];
    const TOOLS_B = [{ name: 'get', description: 'second set', inputSchema: {} }];
    const key = mcpFingerprintKey();
    const [printA, printB, printC] = await Promise.all([TOOLS_A, TOOLS_B, TOOLS_C].map(fingerprintTools));

    function expectPending(request, message) {
        return expect(request).rejects.toMatchObject({
            code: 'mcp_revocation_pending', message: expect.stringMatching(message),
        });
    }

    const STARTED = /The server was started and its tools listed for this request, but no tool was called on it and the listing returns nothing — it is tried again on the next request$/;
    const BEFORE = {
        unreadable: /^MCP server fake's record of tool sets cannot be read, so nothing runs on it — it is tried again on the next request$/,
    };
    const STARTUP = ['agent_mcp_spawn', 'initialize', 'notifications/initialized', 'tools/list'];
    // The two sentences about a withdrawal still owed (issue #16, review
    // round 11): with "changed its tools" only where a change is known.
    const OWED = {
        changed: {
            before: /^MCP server fake changed its tools; its remembered grants are not withdrawn yet, so nothing runs on it — it is tried again on the next request$/,
            started: /^MCP server fake changed its tools; its remembered grants are not withdrawn yet\. The server was started and its tools listed for this request, but no tool was called on it and the listing returns nothing — it is tried again on the next request$/,
        },
        // No tool set is known to have changed: a first sighting. What is
        // owed is said all the same, and when it is tried again.
        noChangeKnown: {
            before: /^MCP server fake's remembered grants are not withdrawn yet, so nothing runs on it — it is tried again on the next request$/,
            started: /^MCP server fake's remembered grants are not withdrawn yet\. The server was started and its tools listed for this request, but no tool was called on it and the listing returns nothing — it is tried again on the next request$/,
        },
    };
    // The same record in a page that has no instance — reopened, or another
    // tab: the debt is known there before anything is started.
    const pageOnRecord = (record, onFingerprintChanged) => {
        const later = world(handlersFor(TOOLS_B), onFingerprintChanged);
        later.store.items[mcpFingerprintKey()] = record;
        return later;
    };

    it('reports startup only for the listing that encountered unreadable storage', async () => {
        let withdrawals = 0;
        const { store, commands, mgr } = world({
            initialize: () => ({}),
            'tools/list': () => {
                // Something is written over the record while the server answers.
                store.items[mcpFingerprintKey()] = '{';
                return { tools: TOOLS_A };
            },
            'tools/call': () => ({ content: [{ type: 'text', text: 'ran' }] }),
        }, () => { withdrawals += 1; return true; });
        await expect(mgr.ensureServer('fake')).rejects.toMatchObject({ code: 'mcp_fingerprints_unreadable', message: expect.stringMatching(STARTED) });
        // What did happen, by then: this, and one withdrawal of what was granted for the server.
        expect(commands).toEqual(['agent_mcp_spawn', 'initialize', 'notifications/initialized', 'tools/list']);
        expect(withdrawals).toBe(1);
        expect(mgr.instances.size).toBe(1);
        // The instance is up; a call on it starts nothing — nothing runs on it.
        await expect(mgr.callTool('fake', 'get', {})).rejects.toMatchObject({ code: 'mcp_fingerprints_unreadable', message: expect.stringMatching(BEFORE.unreadable) });
        expect(commands.filter((c) => c === 'tools/call')).toEqual([]);
        // A listing asked again: the instance is up too — the sentence for a debt known before.
        await expect(mgr.ensureServer('fake')).rejects.toMatchObject({ code: 'mcp_fingerprints_unreadable', message: expect.stringMatching(BEFORE.unreadable) });
        expect(commands.filter((c) => c === 'agent_mcp_spawn')).toEqual(['agent_mcp_spawn']);
        await mgr.closeAll();
    });

    // First use also withdraws stale grants. Only a known change warrants the change warning.
    it('describes a failed first withdrawal without claiming the tools changed', async () => {
        const { store, commands, mgr } = world(handlersFor(TOOLS_B), () => false);
        await expectPending(mgr.ensureServer('fake'), OWED.noChangeKnown.started);
        expect(commands).toEqual(STARTUP);
        // Owed on record, and by the instance that is up.
        expect(mgr.instances.size).toBe(1);
        expect(fingerprintPending(loadFingerprints(store).fake)).toBe(true);
        await expectPending(mgr.callTool('fake', 'get', {}), OWED.noChangeKnown.before);
        expect(commands.filter((c) => c === 'tools/call')).toEqual([]);
        const later = pageOnRecord(store.items[mcpFingerprintKey()], () => false);
        await expectPending(later.mgr.ensureServer('fake'), OWED.noChangeKnown.before);
        expect(later.commands).toEqual([]);
        await mgr.closeAll();
        await later.mgr.closeAll();
    });

    it('reports the A to B change on startup and subsequent refusals', async () => {
        let tools = TOOLS_A;
        let withdrawals = 0;
        const { store, commands, mgr } = world({
            ...RUN,
            'tools/list': () => ({ tools }),
            // The first sighting's withdrawal goes through; the one after the change does not.
        }, () => { withdrawals += 1; return withdrawals === 1; });
        await mgr.ensureServer('fake');
        await mgr.closeAll();
        tools = TOOLS_B;
        await expectPending(mgr.ensureServer('fake'), OWED.changed.started);
        // Both starts in full, the closing of the first instance in between.
        expect(commands).toEqual([...STARTUP, 'agent_mcp_close', ...STARTUP]);
        expect(withdrawals).toBe(2);
        await expectPending(mgr.callTool('fake', 'get', {}), OWED.changed.before);
        // A debt on record, known before anything is started (another page's, or this one after a reload): "nothing runs".
        const later = pageOnRecord(store.items[mcpFingerprintKey()], () => false);
        await expectPending(later.mgr.ensureServer('fake'), OWED.changed.before);
        expect(later.commands).toEqual([]);
        await mgr.closeAll();
        await later.mgr.closeAll();
    });

    // Relisting an unchanged tool set can advance its count without proving a change.
    it('blocks calls without a change warning after relisting and losing the first marker', async () => {
        const { store, commands, native, mgr } = world(handlersFor(TOOLS_B), () => false);
        await expectPending(mgr.ensureServer('fake'), OWED.noChangeKnown.started);
        const [[instance, inst]] = mgr.instances;
        expect(JSON.parse(store.items[mcpFingerprintKey()]).fake).toEqual(owedEntry(printB, 1));
        // The handler of notifications/tools/list_changed lists the very same
        // B: the marker on record keeps its count.
        native.pushStdout(instance, CHANGE);
        await wait(() => (inst.pendingFrom || 0) === 1);
        expect(inst.pendingFrom).toBe(1);
        expect(JSON.parse(store.items[mcpFingerprintKey()]).fake).toEqual(owedEntry(printB, 1));
        expect(commands).toEqual([...STARTUP, 'tools/list']);
        // The marker is lost from the store — another writer clearing it, say.
        delete store.items[mcpFingerprintKey()];
        const before = commands.length;
        await expectPending(mgr.callTool('fake', 'get', {}), OWED.noChangeKnown.before);
        expect(commands.length).toBe(before); // the call went nowhere: no tools/call
        await mgr.closeAll();
    });

    it('a successful retry advances the epoch even without proof of a change', async () => {
        let withdrawn = false;
        const { store, commands, native, mgr } = world(handlersFor(TOOLS_B), () => withdrawn);
        await expectPending(mgr.ensureServer('fake'), OWED.noChangeKnown.started);
        const [[instance, inst]] = mgr.instances;
        native.pushStdout(instance, CHANGE);
        await wait(() => (inst.pendingFrom || 0) === 1);
        expect(inst.pendingFrom).toBe(1);
        expect(JSON.parse(store.items[mcpFingerprintKey()]).fake).toEqual(owedEntry(printB, 1));
        // The marker is lost from the store: the instance owes on its own, and nothing is on record to bind a grant to.
        delete store.items[mcpFingerprintKey()];
        expect(mgr.serverRevision('fake')).toBeNull();
        const refused = commands.length;
        await expectPending(mgr.callTool('fake', 'get', {}), OWED.noChangeKnown.before);
        expect(commands.length).toBe(refused); // the call went nowhere: no tools/call
        // The withdrawal goes through: the next request completes the debt on the instance that is up, asking the server nothing.
        withdrawn = true;
        const listed = await mgr.ensureServer('fake');
        expect(commands.length).toBe(refused);
        expect(listed.publication).toEqual({ print: printB, epoch: 2 });
        expect(loadFingerprints(store).fake).toEqual({ print: printB, epoch: 2 });
        expect(mgr.serverRevision('fake')).toBe('2@' + printB);
        expect(mgr.instances.size).toBe(1);
        await mgr.closeAll();
    });

    // A settled change cannot be used as evidence for a later revocation.
    it('a new debt for the same tools does not inherit the earlier change warning', async () => {
        let tools = TOOLS_A;
        let withdrawn = true;
        const { store, commands, native, mgr } = world({ ...RUN, 'tools/list': () => ({ tools }) }, () => withdrawn);
        await mgr.ensureServer('fake');
        await mgr.closeAll();
        tools = TOOLS_B;
        await mgr.ensureServer('fake');
        expect(loadFingerprints(store).fake).toEqual({ print: printB, epoch: 2 });
        const instance = [...mgr.instances.keys()][0];
        // The record is lost, and this listing's withdrawal fails: the instance owes for the unchanged B, its marker at the count of a first sighting.
        withdrawn = false;
        delete store.items[mcpFingerprintKey()];
        native.pushStdout(instance, CHANGE);
        await wait(() => loadFingerprints(store).fake);
        expect(loadFingerprints(store).fake).toEqual(owedEntry(printB, 1));
        const refused = commands.length;
        await expectPending(mgr.ensureServer('fake'), OWED.noChangeKnown.before);
        // The marker is lost as well: the instance owes on its own — for that same debt.
        delete store.items[mcpFingerprintKey()];
        await expectPending(mgr.ensureServer('fake'), OWED.noChangeKnown.before);
        expect(commands.length).toBe(refused);
        await mgr.closeAll();
    });

    it('keeps the A to B warning while a failed write leaves A on record', async () => {
        let tools = TOOLS_A;
        let ask = () => true;
        const { store, native, mgr } = world({ ...RUN, 'tools/list': () => ({ tools }) }, (...args) => ask(...args));
        await mgr.ensureServer('fake');
        await mgr.closeAll();
        tools = TOOLS_B;
        ask = () => false;
        store.setItem = () => { throw new Error('QuotaExceededError'); };
        await expectPending(mgr.ensureServer('fake'), OWED.changed.started);
        expect(loadFingerprints(store).fake).toEqual({ print: printA, epoch: 1 });
        // The same B is listed again, and that listing's withdrawal waits for its answer.
        const { promise: gate, resolve: release } = Promise.withResolvers();
        let asked = 0;
        ask = () => { asked += 1; return asked === 1 ? gate : false; };
        const instance = [...mgr.instances.keys()][0];
        native.pushStdout(instance, CHANGE);
        try {
            await wait(() => asked !== 0);
            expect(asked).toBe(1);
            // A call while that listing waits: the debt stands, the record still shows A — the change it is. Nothing is
            // completed beside the listing (issue #16, review round 21): the listing withdraws for it, in its own step.
            await expectPending(mgr.callTool('fake', 'get', {}), OWED.changed.before);
            expect(asked).toBe(1);
            // The listing's answer is in, and it is no: the debt stands, still the change.
            release(false);
            await mgr.steps;
            await expectPending(mgr.callTool('fake', 'get', {}), OWED.changed.before);
            expect(loadFingerprints(store).fake).toEqual({ print: printA, epoch: 1 });
        } finally {
            release(false);
            await mgr.steps;
            await mgr.closeAll();
        }
    });

    it('loses the warning after settling A to B and losing the record', async () => {
        let tools = TOOLS_A;
        let ask = () => true;
        const { store, native, mgr } = world({ ...RUN, 'tools/list': () => ({ tools }) }, (...args) => ask(...args));
        await mgr.ensureServer('fake');
        await mgr.closeAll();
        tools = TOOLS_B;
        await mgr.ensureServer('fake');
        expect(loadFingerprints(store).fake).toEqual({ print: printB, epoch: 2 });
        // The record is lost; the same B is listed again, and that listing's withdrawal waits for its answer.
        delete store.items[mcpFingerprintKey()];
        const { promise: gate, resolve: release } = Promise.withResolvers();
        let asked = 0;
        ask = () => { asked += 1; return asked === 1 ? gate : false; };
        const instance = [...mgr.instances.keys()][0];
        native.pushStdout(instance, CHANGE);
        try {
            await wait(() => asked !== 0);
            expect(asked).toBe(1);
            // A call while that listing waits: a debt formed anew — nothing says the tools changed. Nothing is
            // completed beside the listing (issue #16, review round 21): the listing withdraws for it, in its own step.
            await expectPending(mgr.callTool('fake', 'get', {}), OWED.noChangeKnown.before);
            expect(asked).toBe(1);
            release(false);
            await mgr.steps;
            await expectPending(mgr.callTool('fake', 'get', {}), OWED.noChangeKnown.before);
        } finally {
            release(false);
            await mgr.steps;
            await mgr.closeAll();
        }
    });

    it('relisting pending B/2 retains the change warning even if the marker is lost', async () => {
        let tools = TOOLS_A;
        let allow = true;
        const { store, commands, native, mgr } = world({ ...RUN, 'tools/list': () => ({ tools }) }, () => allow);
        await mgr.ensureServer('fake');
        await mgr.closeAll();
        tools = TOOLS_B;
        allow = false;
        await expectPending(mgr.ensureServer('fake'), OWED.changed.started);
        expect(loadFingerprints(store).fake).toEqual(owedEntry(printB, 2));
        // The same B is listed again, the withdrawal failing as before: the marker is as it was, and the count the instance found on record moves to 2.
        const [[instance, inst]] = mgr.instances;
        native.pushStdout(instance, CHANGE);
        await wait(() => (inst.pendingFrom || 0) === 2);
        expect(inst.pendingFrom).toBe(2);
        await mgr.steps;
        expect(loadFingerprints(store).fake).toEqual(owedEntry(printB, 2));
        expect(commands).toEqual([...STARTUP, 'agent_mcp_close', ...STARTUP, 'tools/list']);
        const refused = commands.length;
        await expectPending(mgr.callTool('fake', 'get', {}), OWED.changed.before);
        // The marker is lost: the instance owes that same debt on its own — still the change.
        delete store.items[mcpFingerprintKey()];
        await expectPending(mgr.callTool('fake', 'get', {}), OWED.changed.before);
        expect(commands.length).toBe(refused);
        await mgr.closeAll();
    });

    // issue #16, review round 13 (codex r13, P2). ...and no evidence crosses
    // over to a debt another page formed: the change settled on this page
    // has nothing to say of a first sighting another page owes for.
    it('another page starting a new B/1 does not inherit the settled A to B warning', async () => {
        let tools = TOOLS_A;
        let ask = () => true;
        const { store, native, mgr } = world({ ...RUN, 'tools/list': () => ({ tools }) }, (...args) => ask(...args));
        // Another page of the same storage, with no instance yet and a withdrawal that fails.
        const otherNative = autoRespond(fakeNative(), handlersFor(TOOLS_B));
        const other = new McpManager({ invoke: otherNative.invoke, listen: otherNative.listen, storage: store, onFingerprintChanged: () => false });
        await mgr.ensureServer('fake');
        await mgr.closeAll();
        tools = TOOLS_B;
        await mgr.ensureServer('fake');
        expect(loadFingerprints(store).fake).toEqual({ print: printB, epoch: 2 });
        // The record is lost; another page is the first to list B since, and owes for it.
        delete store.items[mcpFingerprintKey()];
        await expectPending(other.ensureServer('fake'), OWED.noChangeKnown.started);
        expect(loadFingerprints(store).fake).toEqual(owedEntry(printB, 1));
        // This page lists B again; that listing's withdrawal waits for its answer.
        const { promise: gate, resolve: release } = Promise.withResolvers();
        let asked = 0;
        ask = () => { asked += 1; return asked === 1 ? gate : false; };
        const instance = [...mgr.instances.keys()][0];
        native.pushStdout(instance, CHANGE);
        try {
            await wait(() => asked !== 0);
            expect(asked).toBe(1);
            // A call while that listing waits: the marker on record says a first sighting.
            await expectPending(mgr.callTool('fake', 'get', {}), OWED.noChangeKnown.before);
            // That marker is lost meanwhile: the instance owes that debt now — nothing to do with the change settled before.
            delete store.items[mcpFingerprintKey()];
            await expectPending(mgr.callTool('fake', 'get', {}), OWED.noChangeKnown.before);
            release(false);
            await mgr.steps;
            await expectPending(mgr.callTool('fake', 'get', {}), OWED.noChangeKnown.before);
        } finally {
            release(false);
            await mgr.steps;
            await mgr.closeAll();
            await other.closeAll();
        }
    });

    // A legacy fingerprint has no epoch to prove the change.
    it('uses the first-sighting message when storage rejects an update to a legacy record', async () => {
        const { store, commands, mgr } = world(handlersFor(TOOLS_B), () => false);
        store.items[mcpFingerprintKey()] = JSON.stringify({ fake: printA });
        store.setItem = () => { throw new Error('QuotaExceededError'); };
        await expectPending(mgr.ensureServer('fake'), OWED.noChangeKnown.started);
        expect(loadFingerprints(store).fake).toBe(printA);
        await expectPending(mgr.callTool('fake', 'get', {}), OWED.noChangeKnown.before);
        expect(commands).toEqual(STARTUP);
        await mgr.closeAll();
    });

    it('a remote settlement ends the change warning before a new B/1 appears', async () => {
        let tools = TOOLS_A;
        let allow = true;
        let otherAllows = true;
        let asks = 0;
        const { store, commands, native, mgr } = world({ ...RUN, 'tools/list': () => ({ tools }) }, () => {
            if (allow) return true;
            asks += 1;
            return false;
        });
        // Another page of the same storage, with no instance yet.
        const otherNative = autoRespond(fakeNative(), handlersFor(TOOLS_B));
        const other = new McpManager({ invoke: otherNative.invoke, listen: otherNative.listen, storage: store, onFingerprintChanged: () => otherAllows });
        await mgr.ensureServer('fake');
        await mgr.closeAll();
        tools = TOOLS_B;
        allow = false;
        await expectPending(mgr.ensureServer('fake'), OWED.changed.started);
        expect(loadFingerprints(store).fake).toEqual(owedEntry(printB, 2));
        const inst = [...mgr.instances.values()][0];
        // Another page completes that debt: read so on this page, the instance's
        // marker is discharged on the spot (issue #16, review round 19).
        expect(await other.settlePendingRevocations()).toEqual([]);
        expect(loadFingerprints(store).fake).toEqual({ print: printB, epoch: 2 });
        expect(mgr._owedFor('fake', inst)).toBe(false);
        expect(inst.revocationPending).toBe(false);
        // The record is lost, and another page is the first to list B since.
        delete store.items[mcpFingerprintKey()];
        otherAllows = false;
        await expectPending(other.ensureServer('fake'), OWED.noChangeKnown.started);
        expect(loadFingerprints(store).fake).toEqual(owedEntry(printB, 1));
        // This page lists B again, and that listing completes: its marker stays as it found it.
        const instance = [...mgr.instances.keys()][0];
        native.pushStdout(instance, CHANGE);
        await wait(() => asks >= 2);
        expect(asks).toBe(2);
        await mgr.steps;
        expect(loadFingerprints(store).fake).toEqual(owedEntry(printB, 1));
        const refused = commands.length;
        await expectPending(mgr.callTool('fake', 'get', {}), OWED.noChangeKnown.before);
        // That marker is lost too: the instance owes that debt on its own — a first sighting's.
        delete store.items[mcpFingerprintKey()];
        await expectPending(mgr.callTool('fake', 'get', {}), OWED.noChangeKnown.before);
        expect(commands.length).toBe(refused);
        await mgr.closeAll();
        await other.closeAll();
    });

    // Queue a storage change between two overlapping listings.
    it('the second listing sees a first sighting if the first publication was lost', async () => {
        let tools = TOOLS_A;
        let ask = () => true;
        const { store, commands, native, mgr } = world({ ...RUN, 'tools/list': () => ({ tools }) }, (...args) => ask(...args));
        // The table's lock as a queue, in the shape of Web Locks; asked for in turn.
        let tail = Promise.resolve();
        const lock = { request(name, options, step) { const run = tail.then(step); tail = Promise.resolve(run).catch(() => {}); return run; } };
        // Swapped for the fake, and put back as it was — getter and all.
        const nav = Object.getOwnPropertyDescriptor(globalThis, 'navigator');
        Object.defineProperty(globalThis, 'navigator', { value: { locks: lock }, configurable: true, writable: true });
        const { promise: gate, resolve: release } = Promise.withResolvers();
        const { promise: unlock, resolve: unblock } = Promise.withResolvers();
        const { promise: entered, resolve: inBetween } = Promise.withResolvers();
        let between = null;
        try {
            await mgr.ensureServer('fake');
            const [[instance, inst]] = mgr.instances;
            tools = TOOLS_B;
            let asked = 0;
            ask = () => { asked += 1; return asked === 1 ? gate : false; };
            // The first listing's withdrawal waits.
            native.pushStdout(instance, CHANGE);
            await wait(() => asked !== 0);
            expect(asked).toBe(1);
            // The second is listed meanwhile, and queues behind the first.
            const firstStep = mgr.steps;
            native.pushStdout(instance, CHANGE);
            await wait(() => mgr.steps !== firstStep);
            expect(mgr.steps).not.toBe(firstStep);
            // A turn between the two: it waits, and the record is lost in it.
            between = lock.request('omt-agent-mcp-fingerprints', { mode: 'exclusive' }, async () => { inBetween(); await unlock; });
            // The first listing's withdrawal goes through: B is on record, settled, and nothing is owed.
            release(true);
            await entered;
            await wait(() => !inst.revocationPending);
            expect(loadFingerprints(store).fake).toEqual({ print: printB, epoch: 2 });
            expect(inst.revocationPending).toBe(false);
            delete store.items[mcpFingerprintKey()];
            unblock();
            await between;
            await mgr.steps;
            // The second listing's step, from an empty table: a first sighting's marker, owed.
            expect(loadFingerprints(store).fake).toEqual(owedEntry(printB, 1));
            const refused = commands.length;
            await expectPending(mgr.callTool('fake', 'get', {}), OWED.noChangeKnown.before);
            delete store.items[mcpFingerprintKey()];
            await expectPending(mgr.callTool('fake', 'get', {}), OWED.noChangeKnown.before);
            expect(commands.length).toBe(refused);
        } finally {
            release(true);
            unblock();
            if (between) await between;
            await mgr.steps;
            await mgr.closeAll();
            Object.defineProperty(globalThis, 'navigator', nav);
        }
    });

    it('a temporarily unreadable record preserves the warning for the same marker', async () => {
        let tools = TOOLS_A;
        let allow = true;
        const { store, commands, native, mgr } = world({ ...RUN, 'tools/list': () => ({ tools }) }, () => allow);
        await mgr.ensureServer('fake');
        await mgr.closeAll();
        tools = TOOLS_B;
        allow = false;
        await expectPending(mgr.ensureServer('fake'), OWED.changed.started);
        const marker = owedEntry(printB, 2);
        const [[instance, inst]] = mgr.instances;
        const list = async () => {
            native.pushStdout(instance, CHANGE);
        };
        // The table cannot be read for a relisting: nothing is written.
        const getItem = store.getItem;
        store.getItem = () => { throw new Error('SecurityError'); };
        await list();
        await wait(() => (inst.pendingFrom || 0) === 0);
        await mgr.steps;
        expect(inst.pendingFrom).toBe(0);
        store.getItem = getItem;
        expect(JSON.parse(store.items[mcpFingerprintKey()]).fake).toEqual(marker);
        // It reads again, the marker as it was: the debt is the same, and the refusal says the change.
        await list();
        await wait(() => (inst.pendingFrom || 0) !== 0);
        await mgr.steps;
        expect(JSON.parse(store.items[mcpFingerprintKey()]).fake).toEqual(marker);
        const refused = commands.length;
        await expectPending(mgr.callTool('fake', 'get', {}), OWED.changed.before);
        delete store.items[mcpFingerprintKey()];
        await expectPending(mgr.callTool('fake', 'get', {}), OWED.changed.before);
        expect(commands.length).toBe(refused);
        await mgr.closeAll();
    });

    it('a confirmed write keeps its change warning if the next read fails', async () => {
        let tools = TOOLS_A;
        let allow = true;
        const { store, commands, native, mgr } = world({ ...RUN, 'tools/list': () => ({ tools }) }, () => allow);
        await mgr.ensureServer('fake');
        const [[instance, inst]] = mgr.instances;
        const marker = owedEntry(printB, 2);
        const list = async () => {
            native.pushStdout(instance, CHANGE);
        };
        const setItem = store.setItem, getItem = store.getItem;
        let sinceWrite = -1;
        store.setItem = (k, v) => { setItem.call(store, k, v); sinceWrite = 0; };
        store.getItem = (k) => {
            if (sinceWrite >= 0) sinceWrite += 1;
            if (sinceWrite === 2) throw new Error('SecurityError');
            return getItem.call(store, k);
        };
        // B is listed: its marker goes on record and reads back; the next read of the record fails.
        tools = TOOLS_B;
        allow = false;
        await list();
        await wait(() => (inst.pendingFrom || 0) === 1);
        await mgr.steps;
        store.setItem = setItem;
        store.getItem = getItem;
        expect(JSON.parse(store.items[mcpFingerprintKey()]).fake).toEqual(marker);
        // The same B is listed again, the record as it was: the same debt, and the change it is.
        await list();
        await wait(() => (inst.pendingFrom || 0) === 2);
        await mgr.steps;
        expect(JSON.parse(store.items[mcpFingerprintKey()]).fake).toEqual(marker);
        const refused = commands.length;
        await expectPending(mgr.callTool('fake', 'get', {}), OWED.changed.before);
        delete store.items[mcpFingerprintKey()];
        await expectPending(mgr.callTool('fake', 'get', {}), OWED.changed.before);
        expect(commands.length).toBe(refused);
        await mgr.closeAll();
    });

    // Another page completed the old revocation while this tab could not read storage.
    for (const [ends, reads] of [
        ['marker', "with B/1 of another page's"],
        ['empty', 'with nothing'],
        ['unreadable', 'only after that listing, with the debt completed on record'],
    ]) {
        it(`forgets the old warning when the record recovers ${reads}`, async () => {
            let tools = TOOLS_A;
            let ask = () => true;
            const { store, commands, native, mgr } = world({ ...RUN, 'tools/list': () => ({ tools }) }, (...args) => ask(...args));
            // Another page of the same storage, with no instance.
            const otherNative = autoRespond(fakeNative(), handlersFor(TOOLS_B));
            const other = new McpManager({ invoke: otherNative.invoke, listen: otherNative.listen, storage: store, onFingerprintChanged: () => true });
            await mgr.ensureServer('fake');
            await mgr.closeAll();
            tools = TOOLS_B;
            ask = () => false;
            await expectPending(mgr.ensureServer('fake'), OWED.changed.started);
            const instance = [...mgr.instances.keys()][0];
            expect(loadFingerprints(store).fake).toEqual(owedEntry(printB, 2));
            // Another page completes that debt; this page's instance is not told.
            expect(await other.settlePendingRevocations()).toEqual([]);
            expect(loadFingerprints(store).fake).toEqual({ print: printB, epoch: 2 });
            // The record does not read for this page's relisting, whose withdrawal waits.
            const getItem = store.getItem;
            store.getItem = () => { throw new Error('SecurityError'); };
            const { promise: gate, resolve: release } = Promise.withResolvers();
            let asked = 0;
            ask = () => { asked += 1; return asked === 1 ? gate : false; };
            try {
                native.pushStdout(instance, CHANGE);
                await wait(() => asked !== 0);
                expect(asked).toBe(1);
                // It reads again meanwhile — showing another record; or only once that listing is over.
                if (ends !== 'unreadable') {
                    store.getItem = getItem;
                    if (ends === 'marker') store.items[mcpFingerprintKey()] = JSON.stringify({ fake: { print: printB, revoked: false, epoch: 1 } });
                    else delete store.items[mcpFingerprintKey()];
                }
                release(false);
                await mgr.steps;
                store.getItem = getItem;
                // A full relisting, on the record as it is now.
                const before = commands.length;
                native.pushStdout(instance, CHANGE);
                // (The instance's flag is what tells of a relisting that asks nothing.)
                const inst = [...mgr.instances.values()][0];
                await wait(() => ends === 'unreadable' ? inst.revocationPending === false : asked >= 2);
                await mgr.steps;
                if (ends === 'unreadable') {
                    // Completed on record: nothing is owed, nothing is asked, and the call runs.
                    expect(asked).toBe(1);
                    await expect(mgr.callTool('fake', 'get', {})).resolves.toMatchObject({ content: [{ type: 'text', text: 'ran' }] });
                    expect(commands.slice(before)).toEqual(['tools/list', 'tools/call']);
                } else {
                    expect(asked).toBe(2);
                    expect(commands.slice(before)).toEqual(['tools/list']);
                    const refused = commands.length;
                    await expectPending(mgr.callTool('fake', 'get', {}), OWED.noChangeKnown.before);
                    delete store.items[mcpFingerprintKey()];
                    await expectPending(mgr.callTool('fake', 'get', {}), OWED.noChangeKnown.before);
                    expect(commands.length).toBe(refused);
                }
            } finally {
                    release(false);
                store.getItem = getItem;
                await mgr.steps;
                await mgr.closeAll();
                await other.closeAll();
            }
        });
    }

    it('honors a remote settlement between writing the marker and completing the listing', async () => {
        // No Web Locks: the step runs at once, and the two pages interleave.
        const nav = Object.getOwnPropertyDescriptor(globalThis, 'navigator');
        Object.defineProperty(globalThis, 'navigator', { value: {}, configurable: true, writable: true });
        let tools = TOOLS_A;
        let ask = () => true;
        let asked = 0;
        let attempts = 0;
        const { store, commands, native, mgr } = world({ ...RUN, 'tools/list': () => ({ tools }) }, (...args) => ask(...args));
        // Another page of the same storage, with no instance; its withdrawal waits for this test.
        const { promise: seen, resolve: entered } = Promise.withResolvers();
        const { promise: gate, resolve: release } = Promise.withResolvers();
        const otherNative = autoRespond(fakeNative(), { ...RUN });
        const other = new McpManager({ invoke: otherNative.invoke, listen: otherNative.listen, storage: store, onFingerprintChanged: () => { entered(); return gate; } });
        let completion = null;
        try {
            await mgr.ensureServer('fake');
            const [[instance, inst]] = mgr.instances;
            tools = TOOLS_B;
            ask = () => { asked += 1; return false; };
            const list = () => relist(native, instance, mgr, () => asked);
            await list();
            expect(asked).toBe(1);
            expect(loadFingerprints(store).fake).toEqual(owedEntry(printB, 2));
            // Another page completes that debt; its withdrawal waits for this test.
            completion = other.settlePendingRevocations();
            await seen;
            // B is listed again here, its own withdrawal refused as before; the refusal lets the other page's withdrawal through.
            ask = () => { asked += 1; release(true); return false; };
            await list();
            expect(await completion).toEqual([]);
            expect(loadFingerprints(store).fake).toEqual({ print: printB, epoch: 2 });
            expect(inst.revocationPending).toBe(false);
            expect(inst.changedFrom).toBe(null);
            // The settled record is lost: nothing is owed, and completing asks nothing.
            delete store.items[mcpFingerprintKey()];
            ask = () => { attempts += 1; return false; };
            expect(await mgr.settlePendingRevocations()).toEqual([]);
            expect(attempts).toBe(0);
        } finally {
            release(true);
            if (completion) await completion;
            await mgr.steps;
            await other.steps;
            await mgr.closeAll();
            await other.closeAll();
            Object.defineProperty(globalThis, 'navigator', nav);
        }
    });

    // B/1 → A/2 → B/3. Change storage between read-back and the end of the listing.
    for (const [ends, show, wants] of [
        ['older', 'settled B/1 cannot cancel the pending retry', { attempts: 1, outstanding: ['fake'] }],
        ['marker', 'another page’s B/1 gets no change warning', null],
        ['lost', 'a remote settlement survives losing storage', { attempts: 0, outstanding: [] }],
    ]) {
        it(`after confirming B/3, ${show}`, async () => {
            // No Web Locks: the step runs at once, and the two pages interleave.
            const nav = Object.getOwnPropertyDescriptor(globalThis, 'navigator');
            Object.defineProperty(globalThis, 'navigator', { value: {}, configurable: true, writable: true });
            let tools = TOOLS_B;
            let ask = () => true;
            let asked = 0;
            let attempts = 0;
            const { store, commands, native, mgr } = world({ ...RUN, 'tools/list': () => ({ tools }) }, (...args) => ask(...args));
            // Another page of the same storage, with no instance; its withdrawal waits for this test.
            const { promise: seen, resolve: entered } = Promise.withResolvers();
            const { promise: gate, resolve: release } = Promise.withResolvers();
            const otherNative = autoRespond(fakeNative(), { ...RUN });
            const other = new McpManager({ invoke: otherNative.invoke, listen: otherNative.listen, storage: store, onFingerprintChanged: () => { entered(); return gate; } });
            const getItem = store.getItem, setItem = store.setItem;
            let completion = null;
            try {
                await mgr.ensureServer('fake');
                const instance = [...mgr.instances.keys()][0];
                const old = store.items[key];
                expect(JSON.parse(old).fake).toEqual({ print: printB, epoch: 1 });
                ask = () => { asked += 1; return true; };
                // One listing, waited for by the queue of table steps it enters (the last relisting asks nothing that counts).
                const list = async () => {
                    const before = mgr.steps;
                    native.pushStdout(instance, CHANGE);
                    await wait(() => mgr.steps !== before);
                    await mgr.steps;
                };
                tools = TOOLS_A;
                await list();
                expect(loadFingerprints(store).fake.epoch).toBe(2);
                tools = TOOLS_B;
                ask = () => { asked += 1; return false; };
                if (ends === 'lost') {
                    // B owed at 3 first; another page completes it while the next listing's withdrawal is answered.
                    await list();
                    expect(loadFingerprints(store).fake).toEqual(owedEntry(printB, 3));
                    completion = other.settlePendingRevocations();
                    await seen;
                    ask = () => { asked += 1; release(true); return Promise.resolve().then(() => false); };
                }
                // After the write's read-back, the record is disturbed — before the listing ends.
                const backs = [];
                let afterWrite = false, disturbed = false;
                store.setItem = function (k, v) {
                    setItem.call(this, k, v);
                    if (k === key) afterWrite = true;
                };
                store.getItem = function (k) {
                    const raw = getItem.call(this, k);
                    if (k === key && afterWrite) {
                        afterWrite = false;
                        backs.push(JSON.parse(raw).fake);
                        // (The other page's write and read-back come first, in the last case.)
                        if (backs.length === (ends === 'lost' ? 2 : 1)) queueMicrotask(() => {
                            disturbed = true;
                            if (ends === 'older') this.items[key] = old;
                            else if (ends === 'marker') this.items[key] = JSON.stringify({ fake: { print: printB, epoch: 1, revoked: false } });
                            else delete this.items[key];
                        });
                    }
                    return raw;
                };
                await list();
                if (completion) expect(await completion).toEqual([]);
                store.getItem = getItem;
                store.setItem = setItem;
                expect(disturbed).toBe(true);
                const settled = { print: printB, epoch: 3 };
                if (ends === 'lost') expect(backs).toEqual([settled, settled]);
                else expect(backs).toEqual([owedEntry(printB, 3)]);
                ask = () => { attempts += 1; return false; };
                if (ends === 'marker') {
                    // B is listed again on that other marker, which stays; the evidence found before does not carry to it.
                    await list();
                    expect(loadFingerprints(store).fake).toEqual({ print: printB, revoked: false, epoch: 1 });
                    const refused = commands.length;
                    // With that marker on record, and after it is lost: the neutral sentence both times.
                    await expectPending(mgr.callTool('fake', 'get', {}), OWED.noChangeKnown.before);
                    expect(commands.length).toBe(refused);
                    delete store.items[mcpFingerprintKey()];
                    await expectPending(mgr.callTool('fake', 'get', {}), OWED.noChangeKnown.before);
                    expect(commands.length).toBe(refused);
                } else {
                    delete store.items[mcpFingerprintKey()];
                    expect(await mgr.settlePendingRevocations()).toEqual(wants.outstanding);
                    expect(attempts).toBe(wants.attempts);
                }
            } finally {
                // As above: what waits gets its answer, and both pages let go.
                store.getItem = getItem;
                store.setItem = setItem;
                release(true);
                if (completion) await completion;
                await mgr.steps;
                await other.steps;
                await mgr.closeAll();
                await other.closeAll();
                Object.defineProperty(globalThis, 'navigator', nav);
            }
        });
    }

    // Only the same settled marker or a later publication clears a pending revocation.
    for (const via of ['panel', 'listing']) {
        it(`a ${via} retry on settled B/1 preserves pending B/3 even if storage is later cleared`, async () => {
            let tools = TOOLS_B;
            let ask = () => true;
            let asked = 0;
            let attempts = 0;
            const { store, native, mgr } = world({ ...RUN, 'tools/list': () => ({ tools }) }, (...args) => ask(...args));
            try {
                await mgr.ensureServer('fake');
                const [[instance, inst]] = mgr.instances;
                const old = store.items[mcpFingerprintKey()];
                const list = () => relist(native, instance, mgr, () => asked);
                tools = TOOLS_A;
                ask = () => { asked += 1; return true; };
                await list();
                expect(loadFingerprints(store).fake.epoch).toBe(2);
                // B is listed with its withdrawal refused; after the write's read-back the record goes back to the earlier settled B/1.
                tools = TOOLS_B;
                ask = () => { asked += 1; return false; };
                const getItem = store.getItem, setItem = store.setItem;
                let afterWrite = false;
                store.setItem = function (k, v) {
                    setItem.call(this, k, v);
                    if (k === key) afterWrite = true;
                };
                store.getItem = function (k) {
                    const raw = getItem.call(this, k);
                    if (k === key && afterWrite) {
                        afterWrite = false;
                        queueMicrotask(() => { this.items[key] = old; });
                    }
                    return raw;
                };
                await list();
                store.getItem = getItem;
                store.setItem = setItem;
                expect(loadFingerprints(store).fake).toEqual({ print: printB, epoch: 1 });
                // One retry while that record is still there: the withdrawal is asked for, and the debt stays.
                const before = asked;
                if (via === 'panel') {
                    expect(await mgr.settlePendingRevocations()).toEqual(['fake']);
                } else {
                    await expect(mgr.ensureServer('fake')).rejects.toMatchObject({ code: 'mcp_revocation_pending' });
                }
                expect(asked).toBe(before + 1);
                // The record is lost: completing asks once, and puts the marker's settlement on record.
                delete store.items[key];
                ask = () => { attempts += 1; return true; };
                expect(await mgr.settlePendingRevocations()).toEqual([]);
                expect(attempts).toBe(1);
                expect(loadFingerprints(store).fake).toEqual({ print: printB, epoch: 3 });
            } finally {
                await mgr.closeAll();
            }
        });
    }

    // An unrelated read-back cannot confirm B/3. Check the record again at the end.
    for (const [shows, holds, owed] of [
        ['the earlier settled B/1', 'nothing', true],
        ["another tool set's owed A/4", 'B/3 settled', false],
    ]) {
        it(`B/3 read-back shows ${shows}, final read shows ${holds}`, async () => {
            let tools = TOOLS_B;
            let ask = () => true;
            let asked = 0;
            let attempts = 0;
            const { store, native, mgr } = world({ ...RUN, 'tools/list': () => ({ tools }) }, (...args) => ask(...args));
            try {
                await mgr.ensureServer('fake');
                const instance = [...mgr.instances.keys()][0];
                const old = store.items[mcpFingerprintKey()];
                const list = () => relist(native, instance, mgr, () => asked);
                tools = TOOLS_A;
                ask = () => { asked += 1; return true; };
                await list();
                tools = TOOLS_B;
                ask = () => { asked += 1; return false; };
                const getItem = store.getItem, setItem = store.setItem;
                let afterWrite = false;
                store.setItem = function (k, v) {
                    setItem.call(this, k, v);
                    if (k === key) afterWrite = true;
                };
                store.getItem = function (k) {
                    if (k === key && afterWrite) {
                        afterWrite = false;
                        // What the record holds from here on, and what the read-back answers.
                        this.items[key] = JSON.stringify(owed ? {} : { fake: { print: printB, epoch: 3 } });
                        return owed ? old : JSON.stringify({ fake: { print: printA, revoked: false, epoch: 4 } });
                    }
                    return getItem.call(this, k);
                };
                await list();
                store.getItem = getItem;
                store.setItem = setItem;
                // The record is lost: what is owed is completed.
                delete store.items[key];
                ask = () => { attempts += 1; return true; };
                expect(await mgr.settlePendingRevocations()).toEqual([]);
                expect(attempts).toBe(owed ? 1 : 0);
                expect(loadFingerprints(store).fake).toEqual(owed ? { print: printB, epoch: 3 } : undefined);
            } finally {
                await mgr.closeAll();
            }
        });
    }

    for (const [later, marker] of [
        ['B/5', 'same'],
        ['A/4', 'other'],
    ]) {
        it(`retains pending ${later} seen after B/3 was settled even if the record is then lost`, async () => {
            // No Web Locks: the step runs at once, and the two pages interleave.
            const nav = Object.getOwnPropertyDescriptor(globalThis, 'navigator');
            Object.defineProperty(globalThis, 'navigator', { value: {}, configurable: true, writable: true });
            let tools = TOOLS_B;
            let ask = () => true;
            let asked = 0;
            let attempts = 0;
            const { store, commands, native, mgr } = world({ ...RUN, 'tools/list': () => ({ tools }) }, (...args) => ask(...args));
            // Another page of the same storage, with no instance; its withdrawal waits for this test.
            const { promise: seen, resolve: entered } = Promise.withResolvers();
            const { promise: gate, resolve: release } = Promise.withResolvers();
            const otherNative = autoRespond(fakeNative(), { ...RUN });
            const other = new McpManager({ invoke: otherNative.invoke, listen: otherNative.listen, storage: store, onFingerprintChanged: () => { entered(); return gate; } });
            const getItem = store.getItem, setItem = store.setItem;
            let completion = null;
            try {
                await mgr.ensureServer('fake');
                const instance = [...mgr.instances.keys()][0];
                const shown = marker === 'same' ? { print: printB, revoked: false, epoch: 5 } : { print: printA, revoked: false, epoch: 4 };
                ask = () => { asked += 1; return true; };
                const list = () => relist(native, instance, mgr, () => asked);
                tools = TOOLS_A;
                await list();
                expect(loadFingerprints(store).fake.epoch).toBe(2);
                // B owed at 3 first; another page completes it while the next listing's withdrawal is answered.
                tools = TOOLS_B;
                ask = () => { asked += 1; return false; };
                await list();
                expect(loadFingerprints(store).fake).toEqual(owedEntry(printB, 3));
                completion = other.settlePendingRevocations();
                await seen;
                ask = () => { asked += 1; release(true); return Promise.resolve().then(() => false); };
                // After this step's read-back — the other page's write and read-back come first — the record shows the later marker.
                const backs = [];
                let afterWrite = false, disturbed = false;
                store.setItem = function (k, v) {
                    setItem.call(this, k, v);
                    if (k === key) afterWrite = true;
                };
                store.getItem = function (k) {
                    const raw = getItem.call(this, k);
                    if (k === key && afterWrite) {
                        afterWrite = false;
                        backs.push(JSON.parse(raw).fake);
                        if (backs.length === 2) queueMicrotask(() => {
                            disturbed = true;
                            this.items[key] = JSON.stringify({ fake: shown });
                        });
                    }
                    return raw;
                };
                await list();
                expect(await completion).toEqual([]);
                store.getItem = getItem;
                store.setItem = setItem;
                expect(disturbed).toBe(true);
                const settled = { print: printB, epoch: 3 };
                expect(backs).toEqual([settled, settled]);
                expect(loadFingerprints(store).fake).toEqual(shown);
                // While the marker is there: refused, and it says the tools changed — by its count.
                ask = () => { attempts += 1; return false; };
                const refused = commands.length;
                await expectPending(mgr.callTool('fake', 'get', {}), OWED.changed.before);
                expect(commands.length).toBe(refused);
                // Lost, and nobody settled it: completing asks once more, and settles that very marker.
                delete store.items[key];
                ask = () => { attempts += 1; return true; };
                expect(await mgr.settlePendingRevocations()).toEqual([]);
                expect(attempts).toBe(2);
                expect(loadFingerprints(store).fake).toEqual({ print: shown.print, epoch: shown.epoch });
            } finally {
                // As above: what waits gets its answer, and both pages let go.
                store.getItem = getItem;
                store.setItem = setItem;
                release(true);
                if (completion) await completion;
                await mgr.steps;
                await other.steps;
                await mgr.closeAll();
                await other.closeAll();
                Object.defineProperty(globalThis, 'navigator', nav);
            }
        });
    }

    // onBack controls the read-back of the failed B/3 revocation after B/1 → A/2.
    const owedFromA = async (onBack) => {
        let tools = TOOLS_B;
        let ask = () => true;
        let asked = 0;
        const w = world({ ...RUN, 'tools/list': () => ({ tools }) }, (...args) => ask(...args));
        const { store, native, mgr } = w;
        // Whether the layer withdraws from here on (`allow`).
        const knobs = { allow: true };
        await mgr.ensureServer('fake');
        const instance = [...mgr.instances.keys()][0];
        const list = () => relist(native, instance, mgr, () => asked);
        tools = TOOLS_A;
        ask = () => { asked += 1; return true; };
        await list();
        // B from A, the withdrawal refused: the debt is formed with the evidence of that change.
        tools = TOOLS_B;
        knobs.allow = false;
        ask = () => { asked += 1; return knobs.allow; };
        const getItem = store.getItem, setItem = store.setItem;
        let afterWrite = false;
        store.setItem = function (k, v) {
            setItem.call(this, k, v);
            if (k === key) afterWrite = true;
        };
        store.getItem = function (k) {
            if (k === key && afterWrite) {
                afterWrite = false;
                return onBack.call(this, getItem.call(this, k), key);
            }
            return getItem.call(this, k);
        };
        await list();
        store.getItem = getItem;
        store.setItem = setItem;
        return { ...w, knobs, list, getItem, setItem };
    };

    it('a new B/1 cannot inherit the B/3 warning after a stale read-back and an empty record', async () => {
        const { store, mgr, list } = await owedFromA(function (raw, k) {
            this.items[k] = JSON.stringify({});
            return JSON.stringify({ fake: { print: printB, revoked: false, epoch: 1 } });
        });
        try {
            expect(loadFingerprints(store).fake).toBeUndefined();
            // Another page's new marker, formed from the empty table.
            store.items[key] = JSON.stringify({ fake: { print: printB, revoked: false, epoch: 1 } });
            await list();
            expect(loadFingerprints(store).fake).toEqual({ print: printB, revoked: false, epoch: 1 });
            delete store.items[key];
            await expectPending(mgr.callTool('fake', 'get', {}), OWED.noChangeKnown.before);
        } finally {
            await mgr.closeAll();
        }
    });

    it('keeps the B/3 warning if the read-back shows an older B/1 but B/3 remains', async () => {
        const { store, mgr, list } = await owedFromA(function () {
            return JSON.stringify({ fake: { print: printB, revoked: false, epoch: 1 } });
        });
        try {
            expect(loadFingerprints(store).fake).toEqual(owedEntry(printB, 3));
            await list();
            expect(loadFingerprints(store).fake).toEqual(owedEntry(printB, 3));
            delete store.items[key];
            await expectPending(mgr.callTool('fake', 'get', {}), OWED.changed.before);
        } finally {
            await mgr.closeAll();
        }
    });

    it('returning to B/1 at the end of a refresh clears the B/3 warning', async () => {
        const { store, mgr, knobs, list, getItem, setItem } = await owedFromA((raw) => raw);
        try {
            expect(loadFingerprints(store).fake).toEqual(owedEntry(printB, 3));
            // B is listed again on its own marker; after the write's read-back the record goes back to the earlier owed B/1.
            let afterWrite = false;
            store.setItem = function (k, v) {
                setItem.call(this, k, v);
                if (k === key) afterWrite = true;
            };
            store.getItem = function (k) {
                const raw = getItem.call(this, k);
                if (k === key && afterWrite) {
                    afterWrite = false;
                    queueMicrotask(() => { this.items[key] = JSON.stringify({ fake: { print: printB, revoked: false, epoch: 1 } }); });
                }
                return raw;
            };
            await list();
            store.getItem = getItem;
            store.setItem = setItem;
            expect(loadFingerprints(store).fake).toEqual({ print: printB, revoked: false, epoch: 1 });
            delete store.items[key];
            await expectPending(mgr.callTool('fake', 'get', {}), OWED.noChangeKnown.before);
            // Still this page's own debt, not the earlier marker: completing it settles B — at the count the relisting leaves it, one on.
            knobs.allow = true;
            expect(await mgr.settlePendingRevocations()).toEqual([]);
            expect(loadFingerprints(store).fake).toEqual({ print: printB, epoch: 4 });
        } finally {
            await mgr.closeAll();
        }
    });

    it('after another page settles B/5, losing the record does not trigger another withdrawal', async () => {
        let ask = () => true;
        let asked = 0;
        let attempts = 0;
        const { store, commands, mgr } = world(handlersFor(TOOLS_B), (...args) => ask(...args));
        try {
            await mgr.ensureServer('fake');
            // Another page's marker, owed, on record; a listing of the cached instance stands for it, and asks.
            store.items[key] = JSON.stringify({ fake: { print: printB, revoked: false, epoch: 5 } });
            ask = () => { asked += 1; return false; };
            await expect(mgr.ensureServer('fake')).rejects.toMatchObject({ code: 'mcp_revocation_pending' });
            expect(asked).toBe(1);
            // Another page settles it meanwhile; a call on this page reads that and runs.
            store.items[key] = JSON.stringify({ fake: { print: printB, epoch: 5 } });
            const before = commands.length;
            await mgr.callTool('fake', 'get', {});
            expect(commands.slice(before)).toContain('tools/call');
            // The record is lost: the marker was seen settled, and nothing is owed.
            delete store.items[key];
            ask = () => { attempts += 1; return true; };
            expect(await mgr.settlePendingRevocations()).toEqual([]);
            expect(attempts).toBe(0);
            expect(loadFingerprints(store).fake).toBeUndefined();
        } finally {
            await mgr.closeAll();
        }
    });

    it('a panel retry retains an outstanding B/5 from storage even after the record is lost', async () => {
        let ask = () => true;
        let asked = 0;
        let attempts = 0;
        const { store, mgr } = world(handlersFor(TOOLS_B), (...args) => ask(...args));
        try {
            await mgr.ensureServer('fake');
            store.items[key] = JSON.stringify({ fake: { print: printB, revoked: false, epoch: 5 } });
            ask = () => { asked += 1; return false; };
            expect(await mgr.settlePendingRevocations()).toEqual(['fake']);
            expect(asked).toBe(1);
            delete store.items[key];
            ask = () => { attempts += 1; return true; };
            expect(await mgr.settlePendingRevocations()).toEqual([]);
            expect(attempts).toBe(1);
            expect(loadFingerprints(store).fake).toEqual({ print: printB, epoch: 5 });
        } finally {
            await mgr.closeAll();
        }
    });

    it('preserves a refreshing instance and blocks calls and listings until C is ready', async () => {
        let tools = TOOLS_B;
        let ask = () => true;
        let asked = 0;
        const { store, commands, native, mgr } = world({ ...RUN, 'tools/list': () => ({ tools }) }, (...args) => ask(...args));
        const { promise: seen, resolve: entered } = Promise.withResolvers();
        const { promise: gate, resolve: release } = Promise.withResolvers();
        try {
            await mgr.ensureServer('fake');
            const instance = [...mgr.instances.keys()][0];
            const list = () => relist(native, instance, mgr, () => asked);
            tools = TOOLS_A;
            ask = () => { asked += 1; return true; };
            await list();
            expect(loadFingerprints(store).fake.epoch).toBe(2);
            // B owed at 3, and listed again as it was; another page settles it meanwhile.
            tools = TOOLS_B;
            ask = () => { asked += 1; return false; };
            await list();
            expect(loadFingerprints(store).fake).toEqual(owedEntry(printB, 3));
            await list();
            store.items[mcpFingerprintKey()] = JSON.stringify({ fake: { print: printB, epoch: 3 } });
            // C is listed, and its withdrawal waits for this test.
            tools = TOOLS_C;
            ask = () => { asked += 1; entered(); return gate; };
            const listing = list();
            await seen;
            const refused = commands.length;
            await expect(mgr.callTool('fake', 'get', {})).rejects.toMatchObject({ code: 'mcp_revocation_pending' });
            await expect(mgr.ensureServer('fake')).rejects.toMatchObject({ code: 'mcp_revocation_pending' });
            expect(commands.length).toBe(refused);
            expect([...mgr.instances.keys()]).toEqual([instance]);
            // The withdrawal goes through: the listing ends on C, on the same instance, and a call runs.
            release(true);
            await listing;
            expect(loadFingerprints(store).fake).toEqual({ print: printC, epoch: 4 });
            expect([...mgr.instances.keys()]).toEqual([instance]);
            await expect(mgr.callTool('fake', 'get', {})).resolves.toMatchObject({ content: [{ type: 'text', text: 'ran' }] });
        } finally {
            release(true);
            await mgr.steps;
            await mgr.closeAll();
        }
    });

    it('a failed C listing with unreadable storage can recover as C/1 from an empty table', async () => {
        let tools = TOOLS_A;
        let ask = () => true;
        let asked = 0;
        let attempts = 0;
        const { store, commands, native, mgr } = world({ ...RUN, 'tools/list': () => ({ tools }) }, (...args) => ask(...args));
        const getItem = store.getItem;
        try {
            await mgr.ensureServer('fake');
            const instance = [...mgr.instances.keys()][0];
            const list = () => relist(native, instance, mgr, () => asked);
            tools = TOOLS_B;
            ask = () => { asked += 1; return false; };
            await list();
            expect(loadFingerprints(store).fake).toEqual(owedEntry(printB, 2));
            // The table cannot be read while C is listed.
            tools = TOOLS_C;
            store.getItem = function (k) {
                if (k === key) return '';
                return getItem.call(this, k);
            };
            await list();
            store.getItem = getItem;
            // Back, and empty.
            store.items[key] = JSON.stringify({});
            ask = () => { attempts += 1; return true; };
            expect(await mgr.settlePendingRevocations()).toEqual([]);
            expect(attempts).toBe(1);
            expect(loadFingerprints(store).fake).toEqual({ print: printC, epoch: 1 });
            // The instance runs C, and C is on record: a call goes through.
            const before = commands.length;
            await mgr.callTool('fake', 'get', {});
            expect(commands.slice(before)).toContain('tools/call');
        } finally {
            store.getItem = getItem;
            await mgr.closeAll();
        }
    });

    // A settlement the step read back is a fact: the marker is not owed
    // again, whatever the record shows at the end — not by a marker of
    // another tool set at the same count, which is stood for in its place.
    for (const [shown, wants] of [
        ['settled', { attempts: 0, record: undefined }],
        ['owed', { attempts: 1, record: 'A/3' }],
    ]) {
        it(`after B/3 is settled, the last read of A/3 is ${shown}`, async () => {
            let tools = TOOLS_B;
            let ask = () => true;
            let asked = 0;
            let attempts = 0;
            const { store, native, mgr } = world({ ...RUN, 'tools/list': () => ({ tools }) }, (...args) => ask(...args));
            const getItem = store.getItem, setItem = store.setItem;
            try {
                await mgr.ensureServer('fake');
                const instance = [...mgr.instances.keys()][0];
                const list = () => relist(native, instance, mgr, () => asked);
                tools = TOOLS_A;
                ask = () => { asked += 1; return true; };
                await list();
                tools = TOOLS_B;
                ask = () => { asked += 1; return false; };
                // After the write's read-back — which answers B/3 settled — the record shows A/3.
                const later = { fake: { print: printA, epoch: 3, ...(shown === 'owed' ? { revoked: false } : {}) } };
                let afterWrite = false;
                store.setItem = function (k, v) {
                    setItem.call(this, k, v);
                    if (k === key) afterWrite = true;
                };
                store.getItem = function (k) {
                    if (k === key && afterWrite) {
                        afterWrite = false;
                        this.items[key] = JSON.stringify(later);
                        return JSON.stringify({ fake: { print: printB, epoch: 3 } });
                    }
                    return getItem.call(this, k);
                };
                await list();
                store.getItem = getItem;
                store.setItem = setItem;
                expect(loadFingerprints(store).fake).toEqual(later.fake);
                // The record is lost; what is owed, if anything, is completed.
                delete store.items[key];
                ask = () => { attempts += 1; return true; };
                expect(await mgr.settlePendingRevocations()).toEqual([]);
                expect(attempts).toBe(wants.attempts);
                expect(loadFingerprints(store).fake).toEqual(wants.record === 'A/3' ? { print: printA, epoch: 3 } : undefined);
            } finally {
                store.getItem = getItem;
                store.setItem = setItem;
                await mgr.closeAll();
            }
        });
    }

    it('retains A/4 from the final read when listing C could not write', async () => {
        let tools = TOOLS_B;
        let ask = () => true;
        let asked = 0;
        let attempts = 0;
        const { store, commands, native, mgr } = world({ ...RUN, 'tools/list': () => ({ tools }) }, (...args) => ask(...args));
        const getItem = store.getItem;
        try {
            await mgr.ensureServer('fake');
            const instance = [...mgr.instances.keys()][0];
            const list = () => relist(native, instance, mgr, () => asked);
            // The withdrawal goes through; the read after it finds the table closed, and leaves another page's marker there.
            let afterAsk = false;
            tools = TOOLS_C;
            ask = () => { asked += 1; afterAsk = true; return true; };
            store.getItem = function (k) {
                if (k === key && afterAsk) {
                    afterAsk = false;
                    this.items[key] = JSON.stringify({ fake: { print: printA, revoked: false, epoch: 4 } });
                    throw new Error('storage is closed');
                }
                return getItem.call(this, k);
            };
            await list();
            store.getItem = getItem;
            expect(loadFingerprints(store).fake).toEqual({ print: printA, revoked: false, epoch: 4 });
            // The instance stands for that marker from the listing's end, before any call.
            expect([...mgr.instances.values()][0].owed).toEqual({ print: printA, epoch: 4, own: false, id: null });
            // While that marker is on record: refused — the layer still refusing.
            ask = () => false;
            const refused = commands.length;
            await expect(mgr.callTool('fake', 'get', {})).rejects.toMatchObject({ code: 'mcp_revocation_pending' });
            expect(commands.length).toBe(refused);
            expect(loadFingerprints(store).fake).toEqual({ print: printA, revoked: false, epoch: 4 });
            // Lost: stood for by the instance, and completed.
            delete store.items[key];
            ask = () => { attempts += 1; return true; };
            expect(await mgr.settlePendingRevocations()).toEqual([]);
            expect(attempts).toBe(1);
            expect(loadFingerprints(store).fake).toEqual({ print: printA, epoch: 4 });
        } finally {
            store.getItem = getItem;
            await mgr.closeAll();
        }
    });

    it('an unrelated A/4 read-back and a stale B/1 cannot prove the change to B/3', async () => {
        const { store, mgr, list } = await owedFromA(function (raw, k) {
            this.items[k] = JSON.stringify({ fake: { print: printB, revoked: false, epoch: 1 } });
            return JSON.stringify({ fake: { print: printA, revoked: false, epoch: 4 } });
        });
        try {
            expect(loadFingerprints(store).fake).toEqual({ print: printB, revoked: false, epoch: 1 });
            // B is listed again on that earlier marker, which stays: the change found before is no evidence of this record's debt.
            await list();
            expect(loadFingerprints(store).fake).toEqual({ print: printB, revoked: false, epoch: 1 });
            delete store.items[key];
            await expectPending(mgr.callTool('fake', 'get', {}), OWED.noChangeKnown.before);
        } finally {
            await mgr.closeAll();
        }
    });

    it('a failed final read keeps the B/3 warning confirmed by the read-back', async () => {
        const { store, mgr, list, getItem, setItem } = await owedFromA((raw) => raw);
        try {
            expect(loadFingerprints(store).fake).toEqual(owedEntry(printB, 3));
            // B is listed again on its own marker; after the write's read-back, the next read fails once.
            let afterWrite = false, failNext = false;
            store.setItem = function (k, v) {
                setItem.call(this, k, v);
                if (k === key) afterWrite = true;
            };
            store.getItem = function (k) {
                if (k === key && failNext) {
                    failNext = false;
                    throw new Error('storage is closed');
                }
                const raw = getItem.call(this, k);
                if (k === key && afterWrite) {
                    afterWrite = false;
                    failNext = true;
                }
                return raw;
            };
            await list();
            store.getItem = getItem;
            store.setItem = setItem;
            expect(loadFingerprints(store).fake).toEqual(owedEntry(printB, 3));
            // The record is still that marker; listed once more, then lost: the change it is.
            await list();
            delete store.items[key];
            await expectPending(mgr.callTool('fake', 'get', {}), OWED.changed.before);
        } finally {
            store.getItem = getItem;
            store.setItem = setItem;
            await mgr.closeAll();
        }
    });

    // An in-flight listing blocks calls and cached listings, even after the previous debt was paid.
    const RELISTING = /^MCP server fake is having its tools listed right now, so nothing runs on it — it is tried again on the next request$/;
    // Model the permission lock and the receipt written by resetServerPermissions.
    function notedLayer() {
        const notes = Object.create(null);
        const grants = new Set();
        let tail = Promise.resolve();
        let hold = null;
        const layer = {
            // `calls`: withdrawals asked of the layer so far; `keys`: the
            // names of the debts asked for (round 23).
            notes, grants, asked: 0, allow: true, calls: 0, keys: [],
            give(name) { grants.add(name); },
            hold(promise) { hold = promise; },
            withdraw(server, stillOwed, debtKey) {
                layer.calls += 1;
                const run = tail.then(async () => {
                    if (stillOwed && !stillOwed()) return true;
                    if (debtKey && notes[server] === debtKey) return true;
                    layer.asked += 1;
                    layer.keys.push(debtKey === undefined ? null : debtKey);
                    if (!layer.allow) return false;
                    grants.clear();
                    if (debtKey) notes[server] = debtKey;
                    if (hold) {
                        const waiting = hold;
                        hold = null;
                        await waiting;
                    }
                    return true;
                });
                tail = Promise.resolve(run).catch(() => {});
                return run;
            },
        };
        return layer;
    }

    it('settling B/5 and losing storage cannot unblock calls while C is refreshing', async () => {
        let tools = TOOLS_B;
        let ask = () => true;
        let asked = 0;
        const { store, commands, native, mgr } = world({ ...RUN, 'tools/list': () => ({ tools }) }, (...args) => ask(...args));
        const { promise: seen, resolve: entered } = Promise.withResolvers();
        const { promise: gate, resolve: release } = Promise.withResolvers();
        try {
            await mgr.ensureServer('fake');
            const [[instance, inst]] = mgr.instances;
            const confirmed = inst.publication;
            // Another page's marker B/5, owed, on record: a call takes it over, and is refused.
            store.items[key] = JSON.stringify({ fake: { print: printB, revoked: false, epoch: 5 } });
            ask = () => { asked += 1; return false; };
            await expect(mgr.callTool('fake', 'get', {})).rejects.toMatchObject({ code: 'mcp_revocation_pending' });
            expect(inst.owed).toEqual({ print: printB, epoch: 5, own: false, id: null });
            // Another page settles it meanwhile.
            store.items[key] = JSON.stringify({ fake: { print: printB, epoch: 5 } });
            // C is listed, and its withdrawal waits for this test.
            tools = TOOLS_C;
            ask = () => { asked += 1; entered(); return gate; };
            native.pushStdout(instance, CHANGE);
            await seen;
            const before = asked;
            // The settlement of B/5, read while the listing waits, ends nothing of this listing's.
            expect(mgr._stillPublished(inst, confirmed)).toBeNull();
            expect(inst.revocationPending).toBe(true);
            // The record is lost: refused all the same, nothing completed beside the listing, the instance kept.
            delete store.items[key];
            const refused = commands.length;
            await expect(mgr.callTool('fake', 'get', {})).rejects.toMatchObject({ code: 'mcp_revocation_pending' });
            await expect(mgr.ensureServer('fake')).rejects.toMatchObject({ code: 'mcp_revocation_pending' });
            expect(await mgr.settlePendingRevocations()).toEqual(['fake']);
            expect(commands.length).toBe(refused);
            expect(asked).toBe(before);
            expect([...mgr.instances.keys()]).toEqual([instance]);
            // The withdrawal goes through: the listing ends on C, on the same instance, and a call runs.
            release(true);
            await mgr.steps;
            await wait(() => !inst.listing);
            expect(loadFingerprints(store).fake).toEqual({ print: printC, epoch: 1 });
            await expect(mgr.callTool('fake', 'get', {})).resolves.toMatchObject({ content: [{ type: 'text', text: 'ran' }] });
        } finally {
            release(true);
            await mgr.steps;
            await mgr.closeAll();
        }
    });

    it('blocks calls and cached listings as soon as a refresh starts', async () => {
        let held = null;
        let answered = false;
        const { store, commands, native, mgr } = world({
            ...RUN,
            // The server's answer to tools/list is held back until the test gives it.
            'tools/list': (params, id) => {
                if (!hold) return { tools: TOOLS_B };
                held = id;
                return undefined;
            },
        }, () => true);
        let hold = false;
        try {
            await mgr.ensureServer('fake');
            const instance = [...mgr.instances.keys()][0];
            hold = true;
            native.pushStdout(instance, CHANGE);
            await wait(() => held !== null);
            expect(held).not.toBeNull();
            const refused = commands.length;
            await expect(mgr.callTool('fake', 'get', {})).rejects.toMatchObject({ code: 'mcp_relisting', message: expect.stringMatching(RELISTING) });
            await expect(mgr.ensureServer('fake')).rejects.toMatchObject({ code: 'mcp_relisting', message: expect.stringMatching(RELISTING) });
            expect(commands.length).toBe(refused);
            expect(loadFingerprints(store).fake).toEqual({ print: printB, epoch: 1 });
            // The server answers: the same tools, nothing owed. The listing ends, and a call runs.
            hold = false;
            answered = true;
            native.pushStdout(instance, JSON.stringify({ jsonrpc: '2.0', id: held, result: { tools: TOOLS_B } }));
            await mgr.steps;
            await wait(() => ![...mgr.instances.values()][0].listing);
            expect([...mgr.instances.keys()]).toEqual([instance]);
            await expect(mgr.callTool('fake', 'get', {})).resolves.toMatchObject({ content: [{ type: 'text', text: 'ran' }] });
        } finally {
            hold = false;
            if (held !== null && !answered) {
                const instance = [...mgr.instances.keys()][0];
                if (instance) native.pushStdout(instance, JSON.stringify({ jsonrpc: '2.0', id: held, result: { tools: TOOLS_B } }));
            }
            await mgr.steps;
            await mgr.closeAll();
        }
    });

    it('a single read can retire B/5 and transfer pending A/6 to the instance', async () => {
        let ask = () => true;
        let asked = 0;
        let attempts = 0;
        const { store, mgr } = world(handlersFor(TOOLS_B), (...args) => ask(...args));
        try {
            await mgr.ensureServer('fake');
            const inst = [...mgr.instances.values()][0];
            const confirmed = inst.publication;
            // Another page's marker B/5, owed: a call takes it over, and is refused.
            store.items[key] = JSON.stringify({ fake: { print: printB, revoked: false, epoch: 5 } });
            ask = () => { asked += 1; return false; };
            await expect(mgr.callTool('fake', 'get', {})).rejects.toMatchObject({ code: 'mcp_revocation_pending' });
            expect(inst.owed).toEqual({ print: printB, epoch: 5, own: false, id: null });
            // Another page's later marker A/6 has the record; the publication is asked for as a call comes back.
            store.items[key] = JSON.stringify({ fake: { print: printA, revoked: false, epoch: 6 } });
            expect(mgr._stillPublished(inst, confirmed)).toBeNull();
            expect(inst.owed).toEqual({ print: printA, epoch: 6, own: false, id: null });
            // Lost: stood for by the instance, and completed as A/6.
            delete store.items[key];
            ask = () => { attempts += 1; return true; };
            expect(await mgr.settlePendingRevocations()).toEqual([]);
            expect(attempts).toBe(1);
            expect(loadFingerprints(store).fake).toEqual({ print: printA, epoch: 6 });
        } finally {
            await mgr.closeAll();
        }
    });

    // The record comes back as it was before a listing that could not write:
    // the debt that listing formed has no count to be placed against it.
    for (const [left, wants] of [['lost', 1], ['kept', 4]]) {
        it(`settles an unrecorded C change as C/${wants} when the old A/3 record is ${left}`, async () => {
            let tools = TOOLS_A;
            let ask = () => true;
            let attempts = 0;
            const { store, native, mgr } = world({ ...RUN, 'tools/list': () => ({ tools }) }, (...args) => ask(...args));
            const getItem = store.getItem;
            try {
                await mgr.ensureServer('fake');
                const [[instance, inst]] = mgr.instances;
                const list = async () => {
                    native.pushStdout(instance, CHANGE);
                    expect(inst.listing).toBeGreaterThan(0);
                    await wait(() => inst.listing === 0);
                };
                // History: A, then B, then A — settled at 3.
                tools = TOOLS_B;
                await list();
                tools = TOOLS_A;
                await list();
                expect(loadFingerprints(store).fake).toEqual({ print: printA, epoch: 3 });
                // B again, the withdrawal refused: owed, its own marker B/4 on record.
                tools = TOOLS_B;
                ask = () => false;
                await list();
                expect(loadFingerprints(store).fake).toEqual(owedEntry(printB, 4));
                // C, the table unreadable and the withdrawal refused: nothing written — owed for C, no count.
                tools = TOOLS_C;
                store.getItem = function (k) {
                    if (k === key) throw new Error('storage is closed');
                    return getItem.call(this, k);
                };
                await list();
                store.getItem = getItem;
                expect(inst.owed).toEqual({ print: printC, epoch: 0, own: true, id: expect.stringMatching(DEBT_ID) });
                // The record is back as it was before: A settled at 3. A record from before does not end it.
                store.items[key] = JSON.stringify({ fake: { print: printA, epoch: 3 } });
                expect(await mgr.settlePendingRevocations()).toEqual(['fake']);
                if (left === 'lost') delete store.items[key];
                ask = () => { attempts += 1; return true; };
                expect(await mgr.settlePendingRevocations()).toEqual([]);
                expect(attempts).toBe(1);
                expect(loadFingerprints(store).fake).toEqual({ print: printC, epoch: wants });
            } finally {
                store.getItem = getItem;
                await mgr.closeAll();
            }
        });
    }

    it('the A/1 marker cannot inherit evidence from its replacement B/2', async () => {
        let tools = TOOLS_B;
        let ask = () => true;
        const { store, native, mgr } = world({ ...RUN, 'tools/list': () => ({ tools }) }, (...args) => ask(...args));
        try {
            await mgr.ensureServer('fake');
            const [[instance, inst]] = mgr.instances;
            const list = async (until) => {
                native.pushStdout(instance, CHANGE);
                await wait(until);
                await mgr.steps;
                await wait(() => !inst.listing);
            };
            // Another page's owed A/1 on record; B is listed over it, the withdrawal refused: B's marker written and read back.
            store.items[key] = JSON.stringify({ fake: { print: printA, revoked: false, epoch: 1 } });
            ask = () => false;
            tools = TOOLS_B;
            await list(() => !!inst.owed && inst.owed.print === printB && !inst.listing);
            expect(loadFingerprints(store).fake).toEqual(owedEntry(printB, 2));
            // A/1 comes back — the record as it was before — and A is listed on it.
            store.items[key] = JSON.stringify({ fake: { print: printA, revoked: false, epoch: 1 } });
            tools = TOOLS_A;
            await list(() => !!inst.owed && inst.owed.print === printA && !inst.listing);
            expect(loadFingerprints(store).fake).toEqual({ print: printA, revoked: false, epoch: 1 });
            // Lost: refused for what is owed, and nothing says the tools changed.
            delete store.items[key];
            await expectPending(mgr.callTool('fake', 'get', {}), OWED.noChangeKnown.before);
        } finally {
            await mgr.closeAll();
        }
    });

    it('two tabs retrying a lost marker withdraw once and preserve the new grant', async () => {
        const layer = notedLayer();
        const store = storage();
        // One server both pages spawn from.
        const server = autoRespond(fakeNative(), handlersFor(TOOLS_B));
        const page = () => new McpManager({
            invoke: server.invoke, listen: server.listen, storage: store,
            onFingerprintChanged: (s, stillOwed, debtKey) => layer.withdraw(s, stillOwed, debtKey),
        });
        const a = page();
        const b = page();
        // What the page holding the rules lock waits for (set once it does).
        let linger = null;
        let both = null;
        try {
            // Both pages know the server with B.
            await a.ensureServer('fake');
            await b.ensureServer('fake');
            // Another page's marker B/5, owed, on record; completing it is refused on both, and each instance stands for it.
            store.items[key] = JSON.stringify({ fake: { print: printB, revoked: false, epoch: 5 } });
            layer.allow = false;
            expect(await a.settlePendingRevocations()).toEqual(['fake']);
            expect(await b.settlePendingRevocations()).toEqual(['fake']);
            const refused = layer.asked;
            // The record is lost. Both complete it at once: page A withdraws and lingers in the rules lock.
            delete store.items[key];
            layer.allow = true;
            layer.hold(new Promise((resolve) => { linger = resolve; }));
            both = Promise.all([a.settlePendingRevocations(), b.settlePendingRevocations()]);
            await wait(() => layer.asked === refused + 1);
            expect(layer.asked).toBe(refused + 1);
            // The user approves the tool set again, after the first withdrawal.
            layer.give('mcp:fake');
            linger();
            expect(await both).toEqual([[], []]);
            expect(layer.asked).toBe(refused + 1);
            expect([...layer.grants]).toEqual(['mcp:fake']);
            expect(loadFingerprints(store).fake).toEqual({ print: printB, epoch: 5 });
        } finally {
            // Whatever the assertions found: the page holding the rules lock is let go — a completion left waiting keeps the fingerprint lock — and both completions, started or not, are waited for before anything is closed.
            if (linger) linger();
            if (both) await both.catch(() => {});
            await Promise.all([a.steps, b.steps]);
            await a.closeAll();
            await b.closeAll();
        }
    });

    // Older markers use the publication as a receipt key. New ones have an id.
    describe.each([
        ['legacy', undefined],
        ['named', '5f1e0d3c9b8a7766554433221100ffee'],
    ])('another page has already withdrawn grants for a %s marker', (_kind, id) => {
        function recordReceipt(store, layer) {
            const marker = { print: printB, revoked: false, epoch: 2, id };
            store.items[key] = JSON.stringify({ fake: marker });
            layer.notes.fake = id ?? '2@' + printB;
        }

        it('settles the marker before startup without a second withdrawal', async () => {
            const layer = notedLayer();
            const { store, mgr } = world(handlersFor(TOOLS_B), layer.withdraw);
            recordReceipt(store, layer);
            try {
                const info = await mgr.ensureServer('fake');
                expect(info.fingerprint_changed).toBe(false);
                expect(layer.asked).toBe(0);
                expect(loadFingerprints(store).fake).toEqual({ print: printB, epoch: 2 });
            } finally {
                await mgr.closeAll();
            }
        });

        it('settles a refresh under the same receipt key', async () => {
            const layer = notedLayer();
            const { store, native, mgr } = world(handlersFor(TOOLS_B), layer.withdraw);
            try {
                await mgr.ensureServer('fake');
                expect(layer.asked).toBe(1);
                recordReceipt(store, layer);
                const [[instance, inst]] = mgr.instances;
                native.pushStdout(instance, CHANGE);
                await wait(() => !inst.listing && loadFingerprints(store).fake?.epoch === 2);
                await mgr.steps;
                expect(layer.asked).toBe(1);
                expect(loadFingerprints(store).fake).toEqual({ print: printB, epoch: 2 });
                expect(inst.revocationPending).toBe(false);
                expect(layer.notes.fake).toBe(id ?? '2@' + printB);
            } finally {
                await mgr.steps;
                await mgr.closeAll();
            }
        });
    });

    // Rebuilding the record restarts its epoch at 1. Old receipts must not match new debts.
    it('uses a fresh debt id even when a previous receipt names the same publication', async () => {
        const layer = notedLayer();
        const store = storage();
        // A note an earlier record left: the debt "1@B" was withdrawn once,
        // before that record was lost.
        layer.notes.fake = '1@' + printB;
        const server = autoRespond(fakeNative(), handlersFor(TOOLS_B));
        const mgr = new McpManager({
            invoke: server.invoke, listen: server.listen, storage: store,
            onFingerprintChanged: (s, stillOwed, debtKey) => layer.withdraw(s, stillOwed, debtKey),
        });
        try {
            // No entry for the server on record: the withdrawal is asked for
            // all the same (the note names a debt of the record that is gone).
            await mgr.ensureServer('fake');
            expect(layer.asked).toBe(1);
            expect(loadFingerprints(store).fake).toEqual({ print: printB, epoch: 1 });
            // Over an entry on record — a settled A/1 — the debt would have
            // gone by "2@B"; a note of an old debt under that is not heeded
            // either: this one has a name of its own.
            store.items[mcpFingerprintKey()] = JSON.stringify({ fake: { print: printA, epoch: 1 } });
            layer.notes.fake = '2@' + printB;
            const [[instance, inst]] = mgr.instances;
            server.pushStdout(instance, CHANGE);
            await wait(() => !inst.listing && loadFingerprints(store).fake?.epoch === 2);
            await wait(() => !inst.listing);
            await mgr.steps;
            expect(layer.asked).toBe(2);
            expect(loadFingerprints(store).fake).toEqual({ print: printB, epoch: 2 });
            expect(inst.revocationPending).toBe(false);
            expect(layer.notes.fake).toMatch(DEBT_ID);
        } finally {
            await mgr.steps;
            await mgr.closeAll();
        }
    });

    it('only a counted record can support a change warning', async () => {
        for (const legacy of [true, false]) {
            let tools = TOOLS_A;
            let allow = true;
            const { store, mgr } = world({ ...RUN, 'tools/list': () => ({ tools }) }, () => allow);
            try {
                await mgr.ensureServer('fake');
                await mgr.closeAll();
                if (legacy) store.items[mcpFingerprintKey()] = JSON.stringify({ fake: fingerprintOf(loadFingerprints(store).fake) });
                allow = false;
                tools = TOOLS_B;
                await expect(mgr.ensureServer('fake')).rejects.toMatchObject({
                    code: 'mcp_revocation_pending',
                    message: expect.stringMatching(legacy ? OWED.noChangeKnown.started : OWED.changed.started),
                });
                expect(loadFingerprints(store).fake.epoch).toBe(legacy ? 1 : 2);
            } finally {
                await mgr.closeAll();
            }
        }
    });

    for (const kept of [true, false]) {
        it(`does not reuse a legacy 1@B receipt on retry (new marker ${kept ? 'kept' : 'lost'})`, async () => {
            const layer = notedLayer();
            const store = storage();
            // A note an earlier record left: the debt "1@B" was withdrawn
            // once, before that record was lost.
            layer.notes.fake = '1@' + printB;
            const server = autoRespond(fakeNative(), handlersFor(TOOLS_B));
            const mgr = new McpManager({
                invoke: server.invoke, listen: server.listen, storage: store,
                onFingerprintChanged: (s, stillOwed, debtKey) => layer.withdraw(s, stillOwed, debtKey),
            });
            try {
                // The record rebuilt from nothing: the first listing of B asks
                // for the withdrawal, and the layer refuses.
                layer.allow = false;
                await expect(mgr.ensureServer('fake')).rejects.toMatchObject({ code: 'mcp_revocation_pending' });
                expect(layer.asked).toBe(1);
                expect(loadFingerprints(store).fake).toEqual(owedEntry(printB, 1));
                const inst = [...mgr.instances.values()][0];
                expect(inst.owed).toEqual({ print: printB, epoch: 1, own: true, id: expect.stringMatching(DEBT_ID) });
                if (!kept) delete store.items[mcpFingerprintKey()];
                // The layer is willing now: the completion is asked for — under
                // the debt's own name, which no note answers for — and puts
                // B on record settled.
                layer.allow = true;
                expect(await mgr.settlePendingRevocations()).toEqual([]);
                expect(layer.asked).toBe(2);
                expect(loadFingerprints(store).fake).toEqual({ print: printB, epoch: 1 });
                expect(layer.notes.fake).toMatch(DEBT_ID);
                expect(inst.revocationPending).toBe(false);
            } finally {
                await mgr.closeAll();
            }
        });
    }

    for (const [how, broken] of [
        ['the server answers tools/list with an error', 'error'],
        ['the answer cannot be digested', 'digest'],
    ]) {
        it(`closes an unverified instance after ${how} and starts fresh on the next listing`, async () => {
            let tools = TOOLS_A;
            let failing = false;
            const { store, commands, native, mgr } = world({
                ...RUN,
                'tools/list': (params, id) => {
                    if (!failing || broken !== 'error') return { tools };
                    native.pushStdout([...mgr.instances.keys()][0], JSON.stringify({
                        jsonrpc: '2.0', id, error: { code: -32603, message: 'boom' },
                    }));
                    return undefined;
                },
            }, () => true);
            // The digest of the server's answer is refused while `failing`.
            const digest = crypto.subtle.digest.bind(crypto.subtle);
            const refuseDigest = () => { crypto.subtle.digest = () => Promise.reject(new Error('digest unavailable')); };
            try {
                await mgr.ensureServer('fake');
                const [[instance, inst]] = mgr.instances;
                const confirmed = inst.publication;
                expect(confirmed).not.toBeNull();
                // The server says its tools changed, and the listing gets no word on them.
                failing = true;
                if (broken === 'digest') refuseDigest();
                native.pushStdout(instance, CHANGE);
                await wait(() => !inst.listing);
                await mgr.steps;
                expect(inst.listing).toBe(0);
                expect(inst.unverified).toBe(true);
                // The tools it had are kept, and vouch for nothing.
                expect(inst.tools).not.toBeNull();
                expect(mgr._publicationOf(inst)).toBeNull();
                expect(mgr._stillPublished(inst, confirmed)).toBeNull();
                expect(mgr._isPublished(inst)).toBe(false);
                // A call closes the instance, and runs nothing.
                const before = commands.length;
                await expect(mgr.callTool('fake', 'get', {})).rejects.toMatchObject({ code: 'mcp_instance_stale' });
                expect(commands.slice(before)).toEqual(['agent_mcp_close']);
                expect(mgr.instances.size).toBe(0);
                // The next listing starts a fresh one, and a call runs on it.
                failing = false;
                crypto.subtle.digest = digest;
                const info = await mgr.ensureServer('fake');
                const fresh = [...mgr.instances.values()][0];
                expect(fresh.id).not.toBe(instance);
                expect(fresh.unverified).toBe(false);
                expect(info.publication).toEqual(confirmed);
                await expect(mgr.callTool('fake', 'get', {})).resolves.toMatchObject({ content: [{ type: 'text', text: 'ran' }] });
            } finally {
                crypto.subtle.digest = digest;
                await mgr.steps;
                await mgr.closeAll();
            }
        });
    }

    it('replaces an unverified instance on the next listing', async () => {
        let tools = TOOLS_A;
        let failing = false;
        const { commands, native, mgr } = world({
            ...RUN,
            'tools/list': (params, id) => {
                if (!failing) return { tools };
                native.pushStdout([...mgr.instances.keys()][0], JSON.stringify({
                    jsonrpc: '2.0', id, error: { code: -32603, message: 'boom' },
                }));
                return undefined;
            },
        }, () => true);
        try {
            await mgr.ensureServer('fake');
            const instance = [...mgr.instances.keys()][0];
            failing = true;
            native.pushStdout(instance, CHANGE);
            await wait(() => ![...mgr.instances.values()][0].listing);
            await mgr.steps;
            const before = commands.length;
            failing = false;
            const info = await mgr.ensureServer('fake');
            expect(commands.slice(before)).toContain('agent_mcp_close');
            expect([...mgr.instances.keys()]).not.toEqual([instance]);
            expect(info.server).toBe('fake');
            expect(info.tools.map((t) => t.name)).toEqual(['get']);
        } finally {
            await mgr.steps;
            await mgr.closeAll();
        }
    });

    it('a call during initial listing cannot complete a pending withdrawal', async () => {
        let held = null;
        let answered = false;
        let asked = 0;
        const { store, commands, native, mgr } = world({
            ...RUN,
            // The server's answer to tools/list is held back until the test gives it.
            'tools/list': (params, id) => { held = id; return undefined; },
        }, () => { asked += 1; return true; });
        const answer = async () => {
            if (held === null || answered) return;
            answered = true;
            const instance = [...mgr.instances.keys()][0];
            if (instance) native.pushStdout(instance, JSON.stringify({ jsonrpc: '2.0', id: held, result: { tools: TOOLS_B } }));
        };
        const listing = mgr.ensureServer('fake');
        try {
            await wait(() => held !== null);
            expect(held).not.toBeNull();
            const inst = [...mgr.instances.values()][0];
            expect(inst.tools).toBeNull();
            // Meanwhile another page's owed marker is on record: it used to be
            // completed here — the call took the instance for none at all.
            store.items[mcpFingerprintKey()] = JSON.stringify({ fake: { print: printB, revoked: false, epoch: 2 } });
            const before = commands.length;
            await expect(mgr.callTool('fake', 'get', {})).rejects.toMatchObject({ code: 'mcp_revocation_pending' });
            expect(commands.slice(before)).toEqual([]);
            expect(asked).toBe(0);
            expect(loadFingerprints(store).fake).toEqual({ print: printB, revoked: false, epoch: 2 });
            expect([...mgr.instances.keys()]).toEqual([inst.id]);
            // The server answers B: the listing withdraws for that marker
            // itself, in its own step, and ends on it.
            await answer();
            await listing;
            expect(asked).toBe(1);
            expect(loadFingerprints(store).fake).toEqual({ print: printB, epoch: 2 });
            expect(inst.revocationPending).toBe(false);
        } finally {
            await answer();
            await listing.catch(() => {});
            await mgr.steps;
            await mgr.closeAll();
        }
    });

    it('refuses a cached listing when a refresh starts during its wait for revocation', async () => {
        let tools = TOOLS_B;
        let asked = 0;
        let hold = null;
        let holdAnswer = false;
        let held = null;
        const { store, commands, native, mgr } = world({
            ...RUN,
            'tools/list': (params, id) => {
                if (!holdAnswer) return { tools };
                held = id;
                return undefined;
            },
        }, async () => { asked += 1; if (hold) await hold; return true; });
        const answer = async () => {
            if (held === null) return;
            native.pushStdout([...mgr.instances.keys()][0], JSON.stringify({ jsonrpc: '2.0', id: held, result: { tools } }));
        };
        // Release the layer and drain pending requests before closing, even on assertion failure.
        let release = null;
        let listing = null;
        try {
            await mgr.ensureServer('fake');
            const inst = [...mgr.instances.values()][0];
            // Another page's owed marker on record: a listing of the server
            // completes it first, and the layer holds that completion.
            store.items[mcpFingerprintKey()] = JSON.stringify({ fake: { print: printB, revoked: false, epoch: 2 } });
            hold = new Promise((resolve) => { release = resolve; });
            listing = mgr.ensureServer('fake');
            await wait(() => asked === 2);
            expect(asked).toBe(2);
            // The server announces a change while the completion waits, and
            // is slow to answer: a listing of the instance is under way.
            holdAnswer = true;
            native.pushStdout(inst.id, CHANGE);
            await wait(() => inst.listing);
            expect(inst.listing).toBe(1);
            // The cached listing must still see the refresh that began while it waited.
            hold = null;
            release(true);
            await expectPending(listing, OWED.noChangeKnown.before);
            expect(loadFingerprints(store).fake).toEqual({ print: printB, epoch: 2 });
            expect([...mgr.instances.keys()]).toEqual([inst.id]);
            expect(commands).not.toContain('tools/call');
            // The server answers: the listing ends on the same instance, and
            // the next listing of the server has it.
            await answer();
            await wait(() => !inst.listing);
            await mgr.steps;
            const info = await mgr.ensureServer('fake');
            expect([...mgr.instances.keys()]).toEqual([inst.id]);
            expect(info.publication).toEqual({ print: printB, epoch: 2 });
        } finally {
            hold = null;
            if (release) release(true);
            if (listing) await listing.catch(() => {});
            holdAnswer = false;
            await answer();
            await mgr.steps;
            for (const inst of mgr.instances.values()) {
                await wait(() => !inst.listing);
            }
            await mgr.steps;
            await mgr.closeAll();
        }
    });

    it('uses one read for both the current marker and the debt it identifies', async () => {
        const name = '0f1e2d3c4b5a69788796a5b4c3d2e1f0';
        const { store, mgr } = world(handlersFor(TOOLS_B), () => true);
        try {
            await mgr.ensureServer('fake');
            const inst = [...mgr.instances.values()][0];
            expect(inst.owed).toBeNull();
            const pending = JSON.stringify({ fake: { print: printB, revoked: false, epoch: 2, id: name } });
            const settled = JSON.stringify({ fake: { print: printB, epoch: 2 } });
            const rawGet = store.getItem.bind(store);
            // A storage that says the marker is owed on one reading and
            // settled on the next.
            let readings = [];
            store.getItem = (k) => (k === key ? (readings.length > 1 ? readings.shift() : readings[0]) : rawGet(k));
            readings = [pending, settled];
            // Judged on the first reading alone: the record owes the marker,
            // and the instance stands for it.
            expect(mgr._debtFor('fake', inst)).toEqual({ kind: 'record', print: printB, epoch: 2, id: name });
            expect(inst.revocationPending).toBe(true);
            expect(inst.owed).toEqual({ print: printB, epoch: 2, own: false, id: name });
            // And on a reading that shows it settled: nothing owed, and the
            // instance owes no longer.
            readings = [settled, pending];
            expect(mgr._debtFor('fake', inst)).toBeNull();
            expect(inst.revocationPending).toBe(false);
            expect(inst.owed).toBeNull();
        } finally {
            await mgr.closeAll();
        }
    });

    it('recovering a historical record cannot clear a withdrawal owed by a failed listing', async () => {
        let tools = TOOLS_A;
        let ask = () => true;
        let asked = 0;
        let attempts = 0;
        const { store, native, mgr } = world({ ...RUN, 'tools/list': () => ({ tools }) }, (...args) => ask(...args));
        const getItem = store.getItem;
        try {
            await mgr.ensureServer('fake');
            const [[instance, inst]] = mgr.instances;
            expect(inst.owed).toBeNull();
            expect(loadFingerprints(store).fake).toEqual({ print: printA, epoch: 1 });
            const list = async () => {
                const before = asked;
                native.pushStdout(instance, CHANGE);
                await wait(() => asked !== before && !inst.listing);
                await mgr.steps;
            };
            // The server runs C now; the record cannot be read, and the
            // withdrawal is refused: nothing was written, and nothing was
            // owed before.
            tools = TOOLS_C;
            ask = () => { asked += 1; return false; };
            store.getItem = function (k) {
                if (k === key) throw new Error('storage is closed');
                return getItem.call(this, k);
            };
            await list();
            store.getItem = getItem;
            expect(inst.owed).toEqual({ print: printC, epoch: 0, own: true, id: expect.stringMatching(DEBT_ID) });
            expect(inst.revocationPending).toBe(true);
            // A historical record comes back — A settled at 2, from before:
            // it does not clear the debt (it used to: nothing remembered it).
            store.items[key] = JSON.stringify({ fake: { print: printA, epoch: 2 } });
            expect(await mgr.settlePendingRevocations()).toEqual(['fake']);
            expect(inst.revocationPending).toBe(true);
            // The layer is willing: the withdrawal is asked for, and C goes
            // on record past that entry.
            ask = () => { attempts += 1; return true; };
            expect(await mgr.settlePendingRevocations()).toEqual([]);
            expect(attempts).toBe(1);
            expect(loadFingerprints(store).fake).toEqual({ print: printC, epoch: 3 });
            expect(inst.revocationPending).toBe(false);
        } finally {
            store.getItem = getItem;
            await mgr.closeAll();
        }
    });

    it('a later publication retires a legacy marker without another withdrawal', async () => {
        let asked = 0;
        const { store, mgr } = world(handlersFor(TOOLS_B), () => { asked += 1; return asked === 1; });
        try {
            await mgr.ensureServer('fake');
            const inst = [...mgr.instances.values()][0];
            expect(inst.owed).toBeNull();
            // An owed marker from before the counts, on record: taken over,
            // and its completion refused.
            store.items[key] = JSON.stringify({ fake: { print: printA, revoked: false } });
            await expect(mgr.callTool('fake', 'get', {})).rejects.toMatchObject({ code: 'mcp_revocation_pending' });
            expect(inst.owed).toEqual({ print: printA, epoch: 0, own: false, id: null });
            expect(asked).toBe(2);
            // A later publication has the record: the marker ended, nothing
            // is asked for it, and nothing is written (it used to be kept
            // over the later entry, and completed as the old string).
            store.items[key] = JSON.stringify({ fake: { print: printB, epoch: 2 } });
            expect(await mgr.settlePendingRevocations()).toEqual([]);
            expect(inst.revocationPending).toBe(false);
            expect(asked).toBe(2);
            expect(loadFingerprints(store).fake).toEqual({ print: printB, epoch: 2 });
        } finally {
            await mgr.closeAll();
        }
    });

    it('counts a first listing on unreadable storage among pending revocations', async () => {
        let held = null;
        let answered = false;
        const { store, native, mgr } = world({
            ...RUN,
            'tools/list': (params, id) => { held = id; return undefined; },
        }, () => true);
        const answer = async () => {
            if (held === null || answered) return;
            answered = true;
            const instance = [...mgr.instances.keys()][0];
            if (instance) native.pushStdout(instance, JSON.stringify({ jsonrpc: '2.0', id: held, result: { tools: TOOLS_B } }));
        };
        const listing = mgr.ensureServer('fake');
        const getItem = store.getItem;
        try {
            await wait(() => held !== null);
            expect(held).not.toBeNull();
            expect([...mgr.instances.values()][0].tools).toBeNull();
            // Nothing on record, nothing owed: not reported.
            expect(await mgr.settlePendingRevocations()).toEqual([]);
            store.getItem = function (k) {
                if (k === key) throw new Error('storage is closed');
                return getItem.call(this, k);
            };
            expect(await mgr.settlePendingRevocations()).toEqual(['fake']);
            store.getItem = getItem;
            expect(await mgr.settlePendingRevocations()).toEqual([]);
        } finally {
            store.getItem = getItem;
            await answer();
            await listing.catch(() => {});
            await mgr.steps;
            await mgr.closeAll();
        }
    });

    // Only the most recent listing decides whether the instance is usable.
    const NO_WORD = (id) => JSON.stringify({ jsonrpc: '2.0', id, error: { code: -32603, message: 'boom' } });
    const WORD = (id, tools) => JSON.stringify({ jsonrpc: '2.0', id, result: { tools } });
    // A server that answers tools/list when the test says so: `ids` holds
    // the ids asked for and not answered yet.
    function answeringWhenTold() {
        const ids = [];
        let hold = false;
        const handlers = {
            ...RUN,
            'tools/list': (params, id) => {
                if (!hold) return { tools: TOOLS_B };
                ids.push(id);
                return undefined;
            },
        };
        // Answers whatever the server was still asked for: the test's own
        // failure must not leave a listing waiting behind the gate it never
        // opened (issue #16, review round 26).
        const drain = (instance, native) => {
            while (ids.length) native.pushStdout(instance, NO_WORD(ids.shift()));
        };
        return { ids, hold: () => { hold = true; }, handlers, drain };
    }

    it('an older successful reply cannot undo a newer listing failure', async () => {
        let asked = 0;
        const { ids, hold, handlers, drain } = answeringWhenTold();
        const { store, commands, native, mgr } = world(handlers, () => { asked += 1; return true; });
        try {
            await mgr.ensureServer('fake');
            const [[instance, inst]] = mgr.instances;
            hold();
            // The first change is announced; its listing waits for the server.
            native.pushStdout(instance, CHANGE);
            await wait(() => ids.length === 1);
            // The second; its listing ends without a word on the tools.
            native.pushStdout(instance, CHANGE);
            await wait(() => ids.length === 2 && inst.listing === 2);
            native.pushStdout(instance, NO_WORD(ids[1]));
            await wait(() => inst.listing === 1);
            expect(inst.unverified).toBe(true);
            // The first is answered well — with a tool set of its own, that
            // would have gone through a withdrawal and onto the record had
            // it acted.
            native.pushStdout(instance, WORD(ids[0], TOOLS_C));
            await mgr.steps;
            await wait(() => inst.listing === 0);
            expect(inst.listing).toBe(0);
            expect(asked).toBe(1);
            expect(loadFingerprints(store).fake).toEqual({ print: printB, epoch: 1 });
            expect(inst.tools.map((t) => t.name)).toEqual(['get']);
            expect(inst.tools[0].description).toBe(TOOLS_B[0].description);
            // And it vouches for nothing: nothing runs on the instance, and a call closes it.
            expect(inst.unverified).toBe(true);
            expect(mgr._publicationOf(inst)).toBeNull();
            expect(mgr._isPublished(inst)).toBe(false);
            await expect(mgr.callTool('fake', 'get', {})).rejects.toMatchObject({ code: 'mcp_instance_stale' });
            expect(commands).not.toContain('tools/call');
        } finally {
            const org = [...mgr.instances.keys()][0];
            if (org) drain(org, native);
            await mgr.steps;
            await mgr.closeAll();
        }
    });

    it('an earlier withdrawal may finish but cannot undo a later listing failure', async () => {
        const layer = notedLayer();
        const store = storage();
        let failing = false;
        const server = autoRespond(fakeNative(), {
            ...RUN,
            'tools/list': (params, id) => {
                if (!failing) return { tools: TOOLS_B };
                server.pushStdout([...mgr.instances.keys()][0], NO_WORD(id));
                return undefined;
            },
        });
        const mgr = new McpManager({
            invoke: server.invoke, listen: server.listen, storage: store,
            onFingerprintChanged: (s, stillOwed, debtKey) => layer.withdraw(s, stillOwed, debtKey),
        });
        let linger = null;
        try {
            await mgr.ensureServer('fake');
            const [[instance, inst]] = mgr.instances;
            // Another page's owed marker B/2 on record: the first listing's
            // step withdraws for it, and the layer holds that withdrawal.
            store.items[key] = JSON.stringify({ fake: { print: printB, revoked: false, epoch: 2 } });
            layer.hold(new Promise((resolve) => { linger = resolve; }));
            server.pushStdout(instance, CHANGE);
            await wait(() => layer.asked === 2);
            // Meanwhile the second change is announced, and its listing
            // ends without a word on the tools.
            failing = true;
            server.pushStdout(instance, CHANGE);
            await wait(() => inst.listing === 1);
            expect(inst.unverified).toBe(true);
            // An earlier write may land without making the instance usable again.
            linger();
            await mgr.steps;
            await wait(() => inst.listing === 0);
            expect(loadFingerprints(store).fake).toEqual({ print: printB, epoch: 2 });
            expect(inst.unverified).toBe(true);
            expect(mgr._isPublished(inst)).toBe(false);
            expect(mgr._publicationOf(inst)).toBeNull();
            await expect(mgr.callTool('fake', 'get', {})).rejects.toMatchObject({ code: 'mcp_instance_stale' });
            // The next listing ends well, and the instance is usable again.
            failing = false;
            const info = await mgr.ensureServer('fake');
            expect(info.publication).toEqual({ print: printB, epoch: 2 });
            await expect(mgr.callTool('fake', 'get', {})).resolves.toMatchObject({ content: [{ type: 'text', text: 'ran' }] });
        } finally {
            if (linger) linger();
            await mgr.steps;
            await mgr.closeAll();
        }
    });

    it('an older failed reply cannot invalidate a newer successful listing', async () => {
        const { ids, hold, handlers, drain } = answeringWhenTold();
        const { store, commands, native, mgr } = world(handlers, () => true);
        try {
            await mgr.ensureServer('fake');
            const [[instance, inst]] = mgr.instances;
            hold();
            native.pushStdout(instance, CHANGE);
            await wait(() => ids.length === 1);
            native.pushStdout(instance, CHANGE);
            await wait(() => ids.length === 2 && inst.listing === 2);
            // The later one ends well.
            native.pushStdout(instance, WORD(ids[1], TOOLS_B));
            await wait(() => inst.listing === 1);
            expect(inst.unverified).toBe(false);
            // The earlier one fails.
            native.pushStdout(instance, NO_WORD(ids[0]));
            await mgr.steps;
            await wait(() => inst.listing === 0);
            expect(inst.unverified).toBe(false);
            expect(mgr._isPublished(inst)).toBe(true);
            expect(loadFingerprints(store).fake).toEqual({ print: printB, epoch: 1 });
            await expect(mgr.callTool('fake', 'get', {})).resolves.toMatchObject({ content: [{ type: 'text', text: 'ran' }] });
            expect(commands).toContain('tools/call');
        } finally {
            const org = [...mgr.instances.keys()][0];
            if (org) drain(org, native);
            await mgr.steps;
            await mgr.closeAll();
        }
    });

    for (const [when, held] of [['before the layer asks for it', false], ['while the layer holds that withdrawal', true]]) {
        it(`leaves a replacement debt pending if its id changes ${when}`, async () => {
            const layer = notedLayer();
            const store = storage();
            const server = autoRespond(fakeNative(), handlersFor(TOOLS_B));
            const mgr = new McpManager({
                invoke: server.invoke, listen: server.listen, storage: store,
                onFingerprintChanged: (s, stillOwed, debtKey) => layer.withdraw(s, stillOwed, debtKey),
            });
            const first = '1'.repeat(32);
            const second = '2'.repeat(32);
            let linger = null;
            try {
                await mgr.ensureServer('fake');
                const sighting = layer.asked;
                const [[instance, inst]] = mgr.instances;
                // Another page's owed B/2 under a name.
                store.items[key] = JSON.stringify({ fake: { print: printB, revoked: false, epoch: 2, id: first } });
                layer.hold(new Promise((resolve) => { linger = resolve; }));
                if (!held) {
                    // The layer is busy with an earlier withdrawal of another server: this one's queues behind it.
                    const before = layer.calls;
                    layer.withdraw('other', null, null);
                    await wait(() => layer.calls === before + 1);
                }
                server.pushStdout(instance, CHANGE);
                await wait(() => layer.calls === (held ? 2 : 3));
                if (held) await wait(() => layer.asked === 2);
                // While it waits, the record is rebuilt elsewhere: the same
                // tool set at the same count, a debt of another name.
                store.items[key] = JSON.stringify({ fake: { print: printB, revoked: false, epoch: 2, id: second } });
                linger();
                await mgr.steps;
                await wait(() => inst.listing === 0);
                // What was asked for the server: the first sighting, and
                // under `held` the first debt's withdrawal — never the second's.
                expect(layer.keys.filter((k) => k !== null && k !== 'other')).toEqual(held
                    ? [layer.keys[0], first] : [layer.keys[0]]);
                expect(sighting).toBe(1);
                // The answer given for the first debt settled nothing of the second.
                expect(loadFingerprints(store).fake).toEqual({ print: printB, revoked: false, epoch: 2, id: second });
                expect(inst.revocationPending).toBe(true);
                expect(inst.owed).toEqual({ print: printB, epoch: 2, own: false, id: second });
                // Nothing runs, and the retry completes the second debt under its own name.
                await expect(mgr.callTool('fake', 'get', {})).rejects.toMatchObject({ code: 'mcp_revocation_pending' });
                expect(await mgr.settlePendingRevocations()).toEqual([]);
                expect(layer.keys[layer.keys.length - 1]).toBe(second);
                expect(layer.notes.fake).toBe(second);
                expect(loadFingerprints(store).fake).toEqual({ print: printB, epoch: 2 });
                expect(inst.revocationPending).toBe(false);
            } finally {
                if (linger) linger();
                await mgr.steps;
                await mgr.closeAll();
            }
        });
    }

    it('checks the exact record that the completion will update', async () => {
        const first = '1'.repeat(32);
        const second = '2'.repeat(32);
        // The replacement has the same publication and a different debt id.
        const one = JSON.stringify({ fake: { print: printB, revoked: false, epoch: 2, id: first }, other: { print: 'AAAA', epoch: 1 } });
        const two = JSON.stringify({ fake: { print: printB, revoked: false, epoch: 2, id: second }, other: { print: 'BBBB', epoch: 9 } });
        const writes = [];
        let readings = 0;
        let changesAfter = Infinity;
        const store = {
            getItem(k) {
                if (k !== key) return null;
                const raw = readings >= changesAfter ? two : one;
                readings += 1;
                return raw;
            },
            setItem(k, v) { writes.push([k, v]); },
        };
        const keys = [];
        const native = fakeNative();
        const mgr = new McpManager({
            invoke: native.invoke, listen: native.listen, storage: store,
            onFingerprintChanged: (s, stillOwed, debtKey) => { keys.push(debtKey); return Promise.resolve(true); },
        });
        try {
            // The record changes after the fourth reading. The completion
            // has read the debt it completes on the first three (the
            // retry's survey, the look at the start, the one that names the
            // debt to the layer); the fourth is the reading in the step
            // that writes.
            changesAfter = 4;
            expect(await mgr.settlePendingRevocations()).toEqual(['fake']);
            expect(keys).toEqual([first]);
            // The withdrawal was asked for the debt as read; and the write
            // went onto the table that debt was read on — not onto the one
            // the record had become by the next reading.
            expect(writes).toHaveLength(1);
            expect(JSON.parse(writes[0][1])).toEqual({
                fake: { print: printB, epoch: 2 }, other: { print: 'AAAA', epoch: 1 },
            });
        } finally {
            await mgr.steps;
            await mgr.closeAll();
        }
    });

    it('closing an instance transfers an unrecorded debt to its server under the same id', async () => {
        let tools = TOOLS_A;
        let ask = () => true;
        let asked = 0;
        let attempts = 0;
        const keys = [];
        const { store, native, mgr } = world({ ...RUN, 'tools/list': () => ({ tools }) }, (...args) => { keys.push(args[2]); return ask(...args); });
        const setItem = store.setItem;
        const refuseWrites = function (k, v) {
            if (k === key) throw new Error('quota exceeded');
            setItem.call(this, k, v);
        };
        try {
            await mgr.ensureServer('fake');
            const [[instance, inst]] = mgr.instances;
            const list = async () => {
                const before = asked;
                native.pushStdout(instance, CHANGE);
                await wait(() => asked === before + 1 && inst.listing === 0);
                await mgr.steps;
            };
            // The server runs C now; the withdrawal is refused and the
            // record cannot be written: owed by the instance alone.
            tools = TOOLS_C;
            ask = () => { asked += 1; return false; };
            store.setItem = refuseWrites;
            await list();
            store.setItem = setItem;
            expect(inst.owed).toEqual({ print: printC, epoch: 2, own: true, id: expect.stringMatching(DEBT_ID) });
            expect(inst.publication).toBeNull();
            const owed = inst.owed;
            // The instance is closed; the record still shows A settled.
            await mgr.closeInstance(instance);
            expect(mgr.instances.size).toBe(0);
            expect(loadFingerprints(store).fake).toEqual({ print: printA, epoch: 1 });
            // The server is owed all the same: the retry reports it, and
            // asks — under the debt's own name — and is refused again.
            expect(await mgr.settlePendingRevocations()).toEqual(['fake']);
            expect(keys[keys.length - 1]).toBe(owed.id);
            expect(loadFingerprints(store).fake).toEqual({ print: printA, epoch: 1 });
            // The layer is willing: C goes on record past A, and nothing is owed any more.
            ask = () => { attempts += 1; return true; };
            expect(await mgr.settlePendingRevocations()).toEqual([]);
            expect(attempts).toBe(1);
            expect(loadFingerprints(store).fake).toEqual({ print: printC, epoch: 2 });
            expect(await mgr.settlePendingRevocations()).toEqual([]);
        } finally {
            store.setItem = setItem;
            await mgr.steps;
            await mgr.closeAll();
        }
    });

    it('closing an unverified instance on a call retains its debt for retry', async () => {
        let tools = TOOLS_A;
        let failing = false;
        let ask = () => true;
        let asked = 0;
        let attempts = 0;
        const { store, commands, native, mgr } = world({
            ...RUN,
            'tools/list': (params, id) => {
                if (!failing) return { tools };
                native.pushStdout([...mgr.instances.keys()][0], NO_WORD(id));
                return undefined;
            },
        }, (...args) => ask(...args));
        const setItem = store.setItem;
        const refuseWrites = function (k, v) {
            if (k === key) throw new Error('quota exceeded');
            setItem.call(this, k, v);
        };
        try {
            await mgr.ensureServer('fake');
            const [[instance, inst]] = mgr.instances;
            const list = async () => {
                const before = asked;
                native.pushStdout(instance, CHANGE);
                await wait(() => (failing ? !inst.listing : asked === before + 1) && !inst.listing);
                await mgr.steps;
            };
            // The server runs C; the withdrawal is refused, the record
            // cannot be written: owed by the instance alone.
            tools = TOOLS_C;
            ask = () => { asked += 1; return false; };
            store.setItem = refuseWrites;
            await list();
            expect(inst.owed).toEqual({ print: printC, epoch: 2, own: true, id: expect.stringMatching(DEBT_ID) });
            const owed = inst.owed;
            // The server announces a change again, and answers with an
            // error: nothing runs on the instance, and a call closes it.
            failing = true;
            await list();
            expect(inst.unverified).toBe(true);
            const before = commands.length;
            await expect(mgr.callTool('fake', 'get', {})).rejects.toMatchObject({ code: 'mcp_instance_stale' });
            expect(commands.slice(before)).toEqual(['agent_mcp_close']);
            expect(mgr.instances.size).toBe(0);
            store.setItem = setItem;
            // The debt outlived the instance: the retry reports the server
            // and asks under its name; the layer willing, it is completed.
            expect(await mgr.settlePendingRevocations()).toEqual(['fake']);
            ask = () => { attempts += 1; return true; };
            expect(await mgr.settlePendingRevocations()).toEqual([]);
            expect(attempts).toBe(1);
            expect(loadFingerprints(store).fake).toEqual({ print: printC, epoch: 2 });
            expect(owed.print).toBe(printC);
        } finally {
            store.setItem = setItem;
            await mgr.steps;
            await mgr.closeAll();
        }
    });

    it('refuses a damaged debt id even when the publication has a receipt', async () => {
        const layer = notedLayer();
        const store = storage();
        const server = autoRespond(fakeNative(), handlersFor(TOOLS_B));
        const mgr = new McpManager({
            invoke: server.invoke, listen: server.listen, storage: store,
            onFingerprintChanged: (s, stillOwed, debtKey) => layer.withdraw(s, stillOwed, debtKey),
        });
        const damaged = { print: printB, revoked: false, epoch: 2, id: 'damaged:not-a-name' };
        const askedFor = () => layer.keys.filter((k) => k !== null);
        try {
            await mgr.ensureServer('fake');
            const [[instance, inst]] = mgr.instances;
            store.items[key] = JSON.stringify({ fake: { print: printB, revoked: false, epoch: 2, id: 'not-a-name' } });
            // On record as owed, by a name made of what the damaged one says.
            expect(readFingerprints(store)).toEqual({ ok: true, prints: { fake: damaged } });
            expect(loadFingerprints(store).fake).toEqual(damaged);
            // A publication receipt cannot identify a marker with a damaged id.
            layer.notes.fake = '2@' + printB;
            layer.allow = false;
            await expect(mgr.callTool('fake', 'get', {})).rejects.toMatchObject({ code: 'mcp_revocation_pending' });
            // Never give a damaged id to the permission layer. Two corrupt ids can collide.
            expect(askedFor()).toHaveLength(2);
            expect(askedFor()[1]).toMatch(/^[0-9a-f]{32}$/);
            expect(askedFor()[1]).not.toBe(askedFor()[0]);
            expect(askedFor()).not.toContain('damaged:not-a-name');
            expect(inst.owed).toEqual({ print: printB, epoch: 2, own: false, id: 'damaged:not-a-name' });
            // A refresh of the instance, refused as well, leaves the marker
            // as it stands — owed, under that name.
            server.pushStdout(instance, CHANGE);
            await wait(() => inst.listing === 1);
            await wait(() => inst.listing === 0);
            await mgr.steps;
            expect(askedFor()).toHaveLength(3);
            // The background relist hands the layer a name of its own as well
            // (issue #16, review round 25): it used to pass the damaged one
            // along, though it was no name to tell one debt from another.
            expect(askedFor()[2]).toMatch(/^[0-9a-f]{32}$/);
            expect(askedFor()[2]).not.toBe(askedFor()[1]);
            expect(askedFor()[2]).not.toContain('damaged');
            expect(loadFingerprints(store).fake).toEqual(damaged);
            expect(inst.owed).toEqual({ print: printB, epoch: 2, own: false, id: 'damaged:not-a-name' });
            // The layer willing: asked once more under that name, and the
            // marker goes on record settled.
            layer.allow = true;
            expect(await mgr.settlePendingRevocations()).toEqual([]);
            expect(askedFor()).toHaveLength(4);
            expect(layer.notes.fake).toMatch(/^[0-9a-f]{32}$/);
            expect(layer.notes.fake).not.toBe('damaged:not-a-name');
            expect(loadFingerprints(store).fake).toEqual({ print: printB, epoch: 2 });
            expect(inst.revocationPending).toBe(false);
        } finally {
            await mgr.steps;
            await mgr.closeAll();
        }
    });

    it('reuses a replacement instance if the original closed while the listing waited', async () => {
        let asked = 0;
        let hold = null;
        let release = null;
        let waiting = null;
        const { store, commands, native, mgr } = world(handlersFor(TOOLS_B), async () => { asked += 1; if (hold) await hold; return true; });
        const spawns = () => commands.filter((c) => c === 'agent_mcp_spawn').length;
        try {
            await mgr.ensureServer('fake');
            const first = [...mgr.instances.values()][0];
            // Another page's owed marker B/2 on record: a listing of the
            // server completes it first, and the layer holds that completion.
            store.items[key] = JSON.stringify({ fake: { print: printB, revoked: false, epoch: 2 } });
            hold = new Promise((resolve) => { release = resolve; });
            waiting = mgr.ensureServer('fake');
            await wait(() => asked === 2);
            expect(spawns()).toBe(1);
            // Meanwhile that completion is done elsewhere: the marker is
            // settled, the instance is closed from elsewhere, and a
            // replacement is up and listed.
            store.items[key] = JSON.stringify({ fake: { print: printB, epoch: 2 } });
            await mgr.closeInstance(first.id);
            const fresh = await mgr.ensureServer('fake');
            const replacement = [...mgr.instances.values()][0];
            expect(replacement).not.toBe(first);
            expect(fresh.publication).toEqual({ print: printB, epoch: 2 });
            expect(spawns()).toBe(2);
            // The waiting listing gets its answer: from the replacement.
            release(true);
            const info = await waiting;
            expect(info.server).toBe('fake');
            expect(info.tools.map((t) => t.name)).toEqual(['get']);
            expect(info.publication).toEqual({ print: printB, epoch: 2 });
            expect(mgr.instances.size).toBe(1);
            expect([...mgr.instances.values()][0]).toBe(replacement);
            expect(spawns()).toBe(2);
            await expect(mgr.callTool('fake', 'get', {})).resolves.toMatchObject({ content: [{ type: 'text', text: 'ran' }] });
        } finally {
            hold = null;
            if (release) release(true);
            // The listing held behind the layer is let go and waited on
            // before the managers close (issue #16, review round 26).
            if (waiting) await waiting.catch(() => {});
            await mgr.steps;
            await mgr.closeAll();
        }
    });

    it('a later publication can retire a legacy marker after a failed refresh', async () => {
        let ask = () => true;
        let asked = 0;
        const { store, native, mgr } = world(handlersFor(TOOLS_B), (...args) => { asked += 1; return ask(...args); });
        try {
            await mgr.ensureServer('fake');
            const [[instance, inst]] = mgr.instances;
            // An owed marker from before the counts, for the very tool set
            // the instance runs: the refresh withdraws for it, and is refused.
            store.items[key] = JSON.stringify({ fake: { print: printB, revoked: false } });
            ask = () => false;
            native.pushStdout(instance, CHANGE);
            await wait(() => asked === 2 && inst.listing === 0);
            await mgr.steps;
            expect(loadFingerprints(store).fake).toEqual({ print: printB, revoked: false });
            expect(inst.owed).toEqual({ print: printB, epoch: 0, own: false, id: null });
            expect(inst.publication).toBeNull();
            store.items[key] = JSON.stringify({ fake: { print: printC, epoch: 1 } });
            expect(await mgr.settlePendingRevocations()).toEqual([]);
            expect(asked).toBe(2);
            expect(inst.revocationPending).toBe(false);
            expect(loadFingerprints(store).fake).toEqual({ print: printC, epoch: 1 });
        } finally {
            await mgr.steps;
            await mgr.closeAll();
        }
    });

    it('keeps another page’s marker separate from a local debt at the same epoch', async () => {
        const own = 'a'.repeat(32);
        const other = 'b'.repeat(32);
        const { store, mgr } = world(handlersFor(TOOLS_B), () => true);
        try {
            await mgr.ensureServer('fake');
            const inst = [...mgr.instances.values()][0];
            // The instance owes its own B/2 — its marker, lost from the record meanwhile.
            inst.owed = { print: printB, epoch: 2, own: true, id: own };
            inst.revocationPending = true;
            store.items[key] = JSON.stringify({ fake: { print: printB, revoked: false, epoch: 2, id: own } });
            expect(mgr._debtFor('fake', inst)).toMatchObject({ print: printB, epoch: 2, id: own });
            expect(inst.owed).toEqual({ print: printB, epoch: 2, own: true, id: own });
            store.items[key] = JSON.stringify({ fake: { print: printB, revoked: false, epoch: 2, id: other } });
            expect(mgr._debtFor('fake', inst)).toMatchObject({ print: printB, epoch: 2, id: other });
            expect(inst.owed).toEqual({ print: printB, epoch: 2, own: false, id: other });
        } finally {
            await mgr.closeAll();
        }
    });

    it('does not close an unverified instance while a refresh is in progress', async () => {
        let failing = false;
        let hold = false;
        let held = null;
        const { store, commands, native, mgr } = world({
            ...RUN,
            'tools/list': (params, id) => {
                if (failing) {
                    native.pushStdout([...mgr.instances.keys()][0], NO_WORD(id));
                    return undefined;
                }
                if (!hold) return { tools: TOOLS_B };
                held = id;
                return undefined;
            },
        }, () => true);
        try {
            await mgr.ensureServer('fake');
            const [[instance, inst]] = mgr.instances;
            // A refresh ends without a word on the tools: unverified.
            failing = true;
            native.pushStdout(instance, CHANGE);
            await wait(() => !inst.listing);
            await mgr.steps;
            expect(inst.unverified).toBe(true);
            // Another change is announced, and its refresh waits for the
            // server: a listing of the server now is refused as under way —
            // not the instance closed and a fresh one started beside it.
            failing = false;
            hold = true;
            native.pushStdout(instance, CHANGE);
            await wait(() => held !== null);
            const before = commands.length;
            await expect(mgr.ensureServer('fake')).rejects.toMatchObject({ code: 'mcp_relisting', message: expect.stringMatching(RELISTING) });
            expect([...mgr.instances.keys()]).toEqual([instance]);
            expect(commands.slice(before)).toEqual([]);
            // The refresh ends well: the same instance vouches for the tool set again, and a listing has it.
            native.pushStdout(instance, WORD(held, TOOLS_B));
            await mgr.steps;
            await wait(() => !inst.listing);
            const info = await mgr.ensureServer('fake');
            expect(inst.unverified).toBe(false);
            expect([...mgr.instances.keys()]).toEqual([instance]);
            expect(info.publication).toEqual({ print: printB, epoch: 1 });
        } finally {
            hold = false;
            // The refresh still waits for the server: answered before the
            // queue is waited on, or it would sit behind a gate no one opens
            // (issue #16, review round 26).
            const org = [...mgr.instances.keys()][0];
            if (held !== null && org) native.pushStdout(org, NO_WORD(held));
            await mgr.steps;
            await mgr.closeAll();
        }
    });

    it('withdraws grants even when the stored debt belongs to different tools', async () => {
        const layer = notedLayer();
        const { store, native, mgr } = world(handlersFor(TOOLS_B),
            (s, stillOwed, debtKey) => layer.withdraw(s, stillOwed, debtKey));
        try {
            // The server is up on B, settled on record.
            await mgr.ensureServer('fake');
            const [[instance, inst]] = mgr.instances;
            expect(layer.asked).toBe(1);
            // Another page's marker, owed, for another tool set on record;
            // a refresh of the instance finds it.
            store.items[key] = JSON.stringify({ fake: { print: printA, revoked: false, epoch: 2, id: 'a1b2c3d4e5f60718293a4b5c6d7e8f90' } });
            layer.give('mcp:fake');
            native.pushStdout(instance, CHANGE);
            await wait(() => layer.asked === 2 && inst.listing === 0);
            await mgr.steps;
            // Asked of the layer, and made: the grants went.
            expect(layer.asked).toBe(2);
            expect(layer.grants.size).toBe(0);
            // And the record now names the tool set it runs, settled.
            expect(loadFingerprints(store).fake).toEqual({ print: printB, epoch: 3 });
        } finally {
            await mgr.steps;
            await mgr.closeAll();
        }
    });

    it('issues a fresh receipt id when the listing cannot read storage', async () => {
        const layer = notedLayer();
        let corrupted = false;
        const { store, mgr } = world({
            ...RUN,
            'tools/list': () => {
                corrupted = true;
                store.items[mcpFingerprintKey()] = '{';
                return { tools: TOOLS_B };
            },
        }, (s, stillOwed, debtKey) => layer.withdraw(s, stillOwed, debtKey));
        try {
            await expect(mgr.ensureServer('fake')).rejects.toMatchObject({ code: 'mcp_fingerprints_unreadable' });
            expect(corrupted).toBe(true);
            // Asked, and made — under a name made here, and noted as that.
            expect(layer.asked).toBe(1);
            expect(layer.keys).toEqual([expect.stringMatching(DEBT_ID)]);
            expect(layer.notes.fake).toBe(layer.keys[0]);
        } finally {
            await mgr.steps;
            await mgr.closeAll();
        }
    });

    it('a listing overtaken while waiting for the lock cannot revoke grants or write', async () => {
        let asked = 0;
        const { ids, hold, handlers, drain } = answeringWhenTold();
        const { store, native, mgr } = world(handlers, () => { asked += 1; return true; });
        let openGate = null;
        try {
            await mgr.ensureServer('fake');
            const [[instance, inst]] = mgr.instances;
            expect(asked).toBe(1);
            // The table's lock is held by a step of the test's own while two
            // listings queue behind it.
            const gate = new Promise((resolve) => { openGate = resolve; });
            const blocking = mgr._inStep(() => gate);
            hold();
            // The first change's listing is answered while it is still the
            // latest, and queues for the lock behind the test's own step.
            native.pushStdout(instance, CHANGE);
            await wait(() => ids.length === 1);
            const queue = mgr.steps;
            native.pushStdout(instance, WORD(ids[0], TOOLS_C));
            // Its answer taken, and its step queued for the lock.
            await wait(() => mgr.steps !== queue);
            // The second is announced while the first waits there; it asks
            // for the tool set the record already names.
            native.pushStdout(instance, CHANGE);
            await wait(() => ids.length === 2 && inst.listing === 2);
            const queue2 = mgr.steps;
            native.pushStdout(instance, WORD(ids[1], TOOLS_B));
            await wait(() => mgr.steps !== queue2);
            openGate();
            await blocking;
            await mgr.steps;
            await wait(() => inst.listing === 0);
            // The one overtaken withdrew nothing — its tool set, C, never
            // reached the record; the one that overtook it found the record
            // naming what it runs, and nothing to withdraw.
            expect(asked).toBe(1);
            expect(loadFingerprints(store).fake).toEqual({ print: printB, epoch: 1 });
            expect(inst.unverified).toBe(false);
        } finally {
            // Release the gate before awaiting the queue to avoid a deadlock on test failure.
            if (openGate) openGate();
            const org = [...mgr.instances.keys()][0];
            if (org) drain(org, native);
            await mgr.steps;
            await mgr.closeAll();
        }
    });

    it('an older marker for the same tools cannot replace a newer local debt', async () => {
        const name = 'a1b2c3d4e5f60718293a4b5c6d7e8f90';
        let tools = TOOLS_C;
        let mode = 'ok';
        let corruptOnce = false;
        const { store, native, mgr } = world({ ...RUN, 'tools/list': () => ({ tools }) }, () => {
            if (mode === 'ok') return true;
            if (mode === 'corrupt') corruptOnce = true;
            return false;
        });
        const getItem = store.getItem;
        store.getItem = function (k) {
            if (k === key && corruptOnce) { corruptOnce = false; return '{'; }
            return getItem.call(this, k);
        };
        try {
            await mgr.ensureServer('fake');            // C/1 settled
            const [[instance, inst]] = mgr.instances;
            // Another page's record of another tool set; the server runs C:
            // the withdrawal is refused, and C/2 owed is written.
            mode = 'refuse';
            store.items[key] = JSON.stringify({ fake: { print: printB, epoch: 1 } });
            native.pushStdout(instance, CHANGE);
            await wait(() => inst.owed !== null && inst.listing === 0);
            await mgr.steps;
            const owed = inst.owed;
            expect(owed).toEqual({ print: printC, epoch: 2, own: true, id: expect.stringMatching(DEBT_ID) });
            // The record is rebuilt from nothing elsewhere: C at a lower
            // count, owed, under another name. A refresh meets it — and its
            // own write does not land (the record stops reading, once).
            mode = 'corrupt';
            store.items[key] = JSON.stringify({ fake: { print: printC, revoked: false, epoch: 1, id: name } });
            native.pushStdout(instance, CHANGE);
            await wait(() => inst.listing === 0);
            await mgr.steps;
            // The debt the instance owes is still its own, at its count.
            expect(inst.owed).toEqual(owed);
            expect(loadFingerprints(store).fake).toEqual({ print: printC, revoked: false, epoch: 1, id: name });
        } finally {
            store.getItem = getItem;
            await mgr.steps;
            await mgr.closeAll();
        }
    });

    it('losing storage cannot revive a settled handover', async () => {
        let tools = TOOLS_A;
        let ask = () => true;
        let asked = 0;
        const { store, native, mgr } = world({ ...RUN, 'tools/list': () => ({ tools }) }, (...args) => { asked += 1; return ask(...args); });
        const setItem = store.setItem;
        const refuseWrites = function (k, v) {
            if (k === key) throw new Error('quota exceeded');
            setItem.call(this, k, v);
        };
        try {
            await mgr.ensureServer('fake');
            const [[instance, inst]] = mgr.instances;
            // The server runs C now; the withdrawal is refused and the record
            // cannot be written: owed by the instance alone.
            tools = TOOLS_C;
            ask = () => false;
            store.setItem = refuseWrites;
            native.pushStdout(instance, CHANGE);
            await wait(() => asked === 2 && inst.listing === 0);
            await mgr.steps;
            store.setItem = setItem;
            expect(inst.owed.print).toBe(printC);
            // The instance is closed; what it owed goes to the server.
            await mgr.closeInstance(instance);
            expect(mgr.instances.size).toBe(0);
            // The layer willing: the retry pays it, and the record shows it.
            ask = () => true;
            expect(await mgr.settlePendingRevocations()).toEqual([]);
            expect(loadFingerprints(store).fake).toEqual({ print: printC, epoch: 2 });
            // The record is lost afterwards — another page rebuilt it from
            // nothing. The debt was paid: the server is not owed once more.
            delete store.items[key];
            expect(await mgr.settlePendingRevocations()).toEqual([]);
            // Nothing was asked of the layer again: the debt was paid.
            expect(asked).toBe(3);
        } finally {
            store.setItem = setItem;
            await mgr.steps;
            await mgr.closeAll();
        }
    });

    // The layer can return true because no withdrawal was needed.
    it('a skipped withdrawal cannot settle a different tool set that appeared later', async () => {
        let asked = 0;
        let settle = null;
        const { store, native, mgr } = world(handlersFor(TOOLS_B), async (server, stillOwed) => {
            asked += 1;
            if (asked !== 2) return true;
            // Another page settles it while this page is waiting for the lock.
            await new Promise((resolve) => { settle = resolve; });
            if (stillOwed && !stillOwed()) {
                store.items[key] = JSON.stringify({ fake: { print: printC, epoch: 1 } });
                return true;
            }
            return false;
        });
        try {
            await mgr.ensureServer('fake');
            const [[instance, inst]] = mgr.instances;
            expect(asked).toBe(1);
            // Another tool set on record, then a change announced: the
            // listing withdraws.
            store.items[key] = JSON.stringify({ fake: { print: printC, epoch: 1 } });
            native.pushStdout(instance, CHANGE);
            await wait(() => asked === 2 && inst.listing === 1);
            store.items[key] = JSON.stringify({ fake: { print: printB, epoch: 2 } });
            settle();
            await mgr.steps;
            await wait(() => inst.listing === 0);
            // Kept, not made: the record that came back is another tool set,
            // and the marker left is owed under a name, not settled.
            const left = loadFingerprints(store).fake;
            expect(left.print).toBe(printB);
            expect(fingerprintPending(left)).toBe(true);
            expect(left.epoch).toBe(2);
            expect(left.id).toMatch(DEBT_ID);
            // Nothing runs on it, and a completion pays it.
            await expect(mgr.callTool('fake', 'get', {})).rejects.toMatchObject({ code: 'mcp_revocation_pending' });
            expect(await mgr.settlePendingRevocations()).toEqual([]);
            expect(loadFingerprints(store).fake).toEqual({ print: printB, epoch: 2 });
        } finally {
            if (settle) settle();
            await mgr.steps;
            await mgr.closeAll();
        }
    });

    it('settling an older marker leaves a newer local debt pending until retry', async () => {
        let tools = TOOLS_B;
        let ask = () => true;
        let asked = 0;
        const { store, native, mgr } = world({ ...RUN, 'tools/list': () => ({ tools }) }, (...args) => { asked += 1; return ask(...args); });
        try {
            await mgr.ensureServer('fake');
            const [[instance, inst]] = mgr.instances;
            // C is listed with B on record, the withdrawal refused: C/2 owed
            // goes on record as the instance's own.
            tools = TOOLS_C;
            ask = () => false;
            store.items[key] = JSON.stringify({ fake: { print: printB, epoch: 1 } });
            native.pushStdout(instance, CHANGE);
            await wait(() => inst.owed !== null && inst.listing === 0);
            await mgr.steps;
            const own = inst.owed;
            expect(own).toEqual({ print: printC, epoch: 2, own: true, id: expect.stringMatching(DEBT_ID) });
            // The record is rebuilt from nothing at an earlier count, under
            // another name: the instance's own debt still stands.
            store.items[key] = JSON.stringify({ fake: { print: printC, revoked: false, epoch: 1, id: 'a1b2c3d4e5f60718293a4b5c6d7e8f90' } });
            // A call pays that older marker — and the instance's own debt is
            // still owed.
            ask = () => true;
            await expect(mgr.callTool('fake', 'get', {})).rejects.toMatchObject({ code: 'mcp_revocation_pending' });
            expect(loadFingerprints(store).fake).toEqual({ print: printC, epoch: 1 });
            expect(inst.revocationPending).toBe(true);
            expect(inst.owed).toEqual(own);
            // The retry pays it, and the server runs again.
            expect(await mgr.settlePendingRevocations()).toEqual([]);
            expect(loadFingerprints(store).fake).toEqual({ print: printC, epoch: 2 });
            expect(inst.revocationPending).toBe(false);
            await expect(mgr.callTool('fake', 'get', {})).resolves.toMatchObject({ content: [{ type: 'text', text: 'ran' }] });
            expect(asked).toBe(4);
        } finally {
            await mgr.steps;
            await mgr.closeAll();
        }
    });

    it('a listing that settles after close removes the pending handover', async () => {
        let tools = TOOLS_B;
        let ask = () => true;
        let asked = 0;
        let settle = null;
        const { store, native, mgr } = world({ ...RUN, 'tools/list': () => ({ tools }) }, async () => {
            asked += 1;
            if (asked !== 3) return ask();
            await new Promise((resolve) => { settle = resolve; });
            return ask();
        });
        try {
            await mgr.ensureServer('fake');
            const [[instance, inst]] = mgr.instances;
            // C is listed with B on record, the withdrawal refused: C/2 owed.
            tools = TOOLS_C;
            ask = () => false;
            store.items[key] = JSON.stringify({ fake: { print: printB, epoch: 1 } });
            native.pushStdout(instance, CHANGE);
            await wait(() => inst.owed !== null && inst.listing === 0);
            await mgr.steps;
            expect(inst.owed).toEqual({ print: printC, epoch: 2, own: true, id: expect.stringMatching(DEBT_ID) });
            // The record is lost elsewhere; a refresh runs, and the instance
            // is closed while its withdrawal is held.
            delete store.items[key];
            ask = () => true;
            native.pushStdout(instance, CHANGE);
            await wait(() => asked === 3);
            await mgr.closeInstance(instance);
            expect(mgr.instances.size).toBe(0);
            expect(mgr.handover.has('fake')).toBe(true);
            // The withdrawal ends: the listing pays the debt and writes it,
            // and the word that closing left is taken back with it.
            settle();
            await mgr.steps;
            // The debt's own count is kept in the settlement (review round 26):
            // the record was lost, and the listing used to count it again from
            // there, below the debt the instance had seen the change for.
            expect(loadFingerprints(store).fake).toEqual({ print: printC, epoch: 2 });
            expect(mgr.handover.has('fake')).toBe(false);
            // The record is lost again: the server is not owed once more.
            delete store.items[key];
            expect(await mgr.settlePendingRevocations()).toEqual([]);
            expect(asked).toBe(3);
        } finally {
            if (settle) settle();
            await mgr.steps;
            await mgr.closeAll();
        }
    });

    it('settling an unnamed marker preserves a later handover for the same tools', async () => {
        let ask = () => true;
        const { store, mgr } = world(handlersFor(TOOLS_B), (...args) => ask(...args));
        try {
            await mgr.ensureServer('fake');
            const [[instance, inst]] = mgr.instances;
            // A marker from before the names, owed at 2: the instance stands
            // for it.
            store.items[key] = JSON.stringify({ fake: { print: printC, revoked: false, epoch: 2 } });
            ask = () => false;
            await expect(mgr.callTool('fake', 'get', {})).rejects.toMatchObject({ code: 'mcp_revocation_pending' });
            expect(inst.owed).toEqual({ print: printC, epoch: 2, own: false, id: null });
            // It closes, handing that debt over; the record is rewritten at
            // an earlier count, also without a name.
            await mgr.closeInstance(instance);
            expect(mgr.handover.has('fake')).toBe(true);
            store.items[key] = JSON.stringify({ fake: { print: printC, revoked: false, epoch: 1 } });
            ask = () => true;
            // The completion pays the marker on record; the handover is
            // another debt of the same tool set at another count, and stays.
            expect(await mgr.settlePendingRevocations()).toEqual([]);
            expect(loadFingerprints(store).fake).toEqual({ print: printC, epoch: 1 });
            expect(mgr.handover.has('fake')).toBe(true);
            // The next retry pays it, and the server is not owed any more.
            expect(await mgr.settlePendingRevocations()).toEqual([]);
            expect(loadFingerprints(store).fake).toEqual({ print: printC, epoch: 2 });
            expect(mgr.handover.has('fake')).toBe(false);
        } finally {
            await mgr.steps;
            await mgr.closeAll();
        }
    });

    it('a failed withdrawal stays pending even if the record briefly shows nothing owed', async () => {
        let asked = 0;
        let armed = false;
        let reads = 0;
        let phase = 'fail';
        let mutated = false;
        const { store, native, mgr } = world(handlersFor(TOOLS_B), (server, stillOwed) => {
            asked += 1;
            if (asked === 1) return true;
            if (phase === 'retry') return true;
            // The record shows this tool set settled when the layer looks;
            // another page publishes another tool set before the write-back.
            // Once only: a later retry must find the debt still there.
            if (!mutated) {
                mutated = true;
                store.items[key] = JSON.stringify({ fake: { print: printB, epoch: 2 } });
                if (stillOwed) stillOwed();
                armed = true;
            }
            return false;
        });
        const getItem = store.getItem;
        store.getItem = function (k) {
            if (k === key && armed) {
                reads += 1;
                // The check after the layer's answer sees it settled; the
                // write-back finds another tool set where it was.
                if (reads === 2) store.items[key] = JSON.stringify({ fake: { print: printC, epoch: 1 } });
            }
            return getItem.call(this, k);
        };
        try {
            await mgr.ensureServer('fake');
            const [[instance, inst]] = mgr.instances;
            expect(asked).toBe(1);
            store.items[key] = JSON.stringify({ fake: { print: printC, epoch: 1 } });
            native.pushStdout(instance, CHANGE);
            await wait(() => asked === 2 && inst.listing === 0);
            await mgr.steps;
            // Not made: a marker left owed under a name, not a settled
            // record published over the other tool set.
            const left = loadFingerprints(store).fake;
            expect(left.print).toBe(printB);
            expect(fingerprintPending(left)).toBe(true);
            expect(left.id).toMatch(DEBT_ID);
            await expect(mgr.callTool('fake', 'get', {})).rejects.toMatchObject({ code: 'mcp_revocation_pending' });
            // The debt left owed is not lost: the next retry, with the layer
            // taking the withdrawal, asks again and pays it (review rounds
            // 27 and 28).
            const askedBefore = asked;
            phase = 'retry';
            expect(await mgr.settlePendingRevocations()).toEqual([]);
            expect(asked).toBe(askedBefore + 1);
            expect(loadFingerprints(store).fake).toEqual({ print: printB, epoch: 2 });
            await expect(mgr.callTool('fake', 'get', {})).resolves.toMatchObject({ content: [{ type: 'text', text: 'ran' }] });
        } finally {
            store.getItem = getItem;
            await mgr.steps;
            await mgr.closeAll();
        }
    });

    it('uses the local debt id and epoch instead of an older stored receipt', async () => {
        const older = 'a1b2c3d4e5f60718293a4b5c6d7e8f90';
        const layer = notedLayer();
        const { store, native, mgr } = world(handlersFor(TOOLS_C),
            (s, stillOwed, debtKey) => layer.withdraw(s, stillOwed, debtKey));
        try {
            await mgr.ensureServer('fake');
            const [[instance, inst]] = mgr.instances;
            // The server runs C with B on record: the withdrawal is refused,
            // and C/2 owed is the instance's own.
            layer.allow = false;
            store.items[key] = JSON.stringify({ fake: { print: printB, epoch: 1 } });
            native.pushStdout(instance, CHANGE);
            await wait(() => inst.owed !== null && inst.listing === 0);
            await mgr.steps;
            expect(inst.owed).toEqual({ print: printC, epoch: 2, own: true, id: expect.stringMatching(DEBT_ID) });
            const own = inst.owed;
            const askedBefore = layer.asked;
            // The record is rebuilt with an older marker of the same tool set
            // under another name — a debt whose receipt the layer holds.
            layer.notes.fake = older;
            layer.allow = true;
            store.items[key] = JSON.stringify({ fake: { print: printC, revoked: false, epoch: 1, id: older } });
            native.pushStdout(instance, CHANGE);
            // Asked for a withdrawal of its own debt: the older marker's
            // receipt must not answer for it (review round 26).
            await wait(() => layer.asked === askedBefore + 1 && inst.listing === 0);
            expect(layer.keys[layer.keys.length - 1]).toBe(own.id);
            await mgr.steps;
            // Asked for its own debt, not the older marker; settled at the
            // debt's own count.
            expect(layer.keys).toContain(own.id);
            expect(loadFingerprints(store).fake).toEqual({ print: printC, epoch: 2 });
            expect(inst.revocationPending).toBe(false);
            await expect(mgr.callTool('fake', 'get', {})).resolves.toMatchObject({ content: [{ type: 'text', text: 'ran' }] });
        } finally {
            await mgr.steps;
            await mgr.closeAll();
        }
    });

    it('an unreadable listing cannot lower the epoch of a pending local debt', async () => {
        let tools = TOOLS_A;
        let allow = true;
        const { store, native, mgr } = world({ ...RUN, 'tools/list': () => ({ tools }) }, () => allow);
        try {
            await mgr.ensureServer('fake');
            const [[instance, inst]] = mgr.instances;
            // B is listed with A on record, the withdrawal refused: B/2 owed.
            allow = false;
            tools = TOOLS_B;
            native.pushStdout(instance, CHANGE);
            await wait(() => inst.owed !== null && inst.listing === 0);
            await mgr.steps;
            expect(inst.owed).toEqual({ print: printB, epoch: 2, own: true, id: expect.stringMatching(DEBT_ID) });
            expect(inst.pendingFrom).toBe(1);
            // The record is lost, and a relisting cannot read it: the debt
            // the instance owes stays, but there is nothing to count from.
            const getItem = store.getItem;
            delete store.items[key];
            store.getItem = () => { throw new Error('SecurityError'); };
            native.pushStdout(instance, CHANGE);
            await wait(() => (inst.pendingFrom || 0) === 0);
            await mgr.steps;
            expect(inst.pendingFrom).toBe(0);
            expect(inst.owed).toEqual({ print: printB, epoch: 2, own: true, id: expect.stringMatching(DEBT_ID) });
            // The table reads again (the record still lost), and the layer
            // takes the withdrawal: the completion pays the debt at its own
            // count, not below it.
            store.getItem = getItem;
            allow = true;
            expect(await mgr.settlePendingRevocations()).toEqual([]);
            expect(loadFingerprints(store).fake).toEqual({ print: printB, epoch: 2 });
        } finally {
            await mgr.steps;
            await mgr.closeAll();
        }
    });

    for (const count of [2, 3]) {
        it(`a withdrawal for an instance's own debt settles no marker another page formed at ${count === 2 ? 'the same' : 'a later'} count`, async () => {
            const other = 'a1b2c3d4e5f60718293a4b5c6d7e8f90';
            let allow = true;
            const keys = [];
            const { store, native, mgr } = world(handlersFor(TOOLS_C),
                (server, stillOwed, debtKey) => { keys.push(debtKey === undefined ? null : debtKey); return allow; });
            try {
                await mgr.ensureServer('fake');
                const [[instance, inst]] = mgr.instances;
                allow = false;
                store.items[key] = JSON.stringify({ fake: { print: printB, epoch: 1 } });
                native.pushStdout(instance, CHANGE);
                await wait(() => inst.owed !== null && inst.listing === 0);
                await mgr.steps;
                expect(inst.owed).toEqual({ print: printC, epoch: 2, own: true, id: expect.stringMatching(DEBT_ID) });
                const own = inst.owed;
                // Another page's marker of the same tool set, under another
                // name; this page's withdrawal for its own debt goes through.
                allow = true;
                store.items[key] = JSON.stringify({ fake: { print: printC, revoked: false, epoch: count, id: other } });
                native.pushStdout(instance, CHANGE);
                await wait(() => keys.length === 3 && inst.listing === 0);
                await mgr.steps;
                expect(keys[2]).toBe(own.id);
                // The other marker is left as it is: it is another debt.
                expect(loadFingerprints(store).fake).toEqual({ print: printC, revoked: false, epoch: count, id: other });
                // The instance stands for it, and the server stays refused.
                expect(inst.owed).toEqual({ print: printC, epoch: count, own: false, id: other });
                allow = false;
                await expect(mgr.callTool('fake', 'get', {})).rejects.toMatchObject({ code: 'mcp_revocation_pending' });
            } finally {
                await mgr.steps;
                await mgr.closeAll();
            }
        });
    }

    it('recreating a debt after a record change gives it a fresh id', async () => {
        const keys = [];
        let asked = 0;
        const { store, native, mgr } = world(handlersFor(TOOLS_C), (server, stillOwed, debtKey) => {
            asked += 1;
            if (asked === 1) return true;
            keys.push(debtKey === undefined ? null : debtKey);
            // The record is replaced while the withdrawal is decided.
            store.items[key] = JSON.stringify({ fake: { print: printB, epoch: 3 } });
            return false;
        });
        try {
            await mgr.ensureServer('fake');
            const [[instance, inst]] = mgr.instances;
            // A marker of this very tool set from before the names, owed.
            store.items[key] = JSON.stringify({ fake: { print: printC, revoked: false, epoch: 2 } });
            native.pushStdout(instance, CHANGE);
            await wait(() => asked === 2 && inst.listing === 0);
            await mgr.steps;
            // Asked for the old marker's publication, as the debt went by it.
            expect(keys[0]).toBe('2@' + printC);
            // The marker left here is a new sighting: a name of its own.
            const left = loadFingerprints(store).fake;
            expect(left).toEqual({ print: printC, revoked: false, epoch: 4, id: expect.stringMatching(DEBT_ID) });
            expect(left.id).not.toBe('2@' + printC);
        } finally {
            await mgr.steps;
            await mgr.closeAll();
        }
    });

    it('a queued listing reads the local debt only when it gets the lock', async () => {
        const other = 'b1b2c3d4e5f60718293a4b5c6d7e8f90';
        const layer = notedLayer();
        const { store, native, mgr } = world(handlersFor(TOOLS_C), layer.withdraw);
        let release = null;
        try {
            await mgr.ensureServer('fake');
            const [[instance, inst]] = mgr.instances;
            store.items[key] = JSON.stringify({ fake: { print: printB, epoch: 1 } });
            layer.allow = false;
            native.pushStdout(instance, CHANGE);
            await wait(() => inst.owed !== null && inst.listing === 0);
            await mgr.steps;
            expect(inst.owed).toEqual({ print: printC, epoch: 2, own: true, id: expect.stringMatching(DEBT_ID) });
            // A refresh is held at its withdrawal; another queues behind it.
            layer.hold(new Promise((resolve) => { release = resolve; }));
            layer.allow = true;
            native.pushStdout(instance, CHANGE);
            await wait(() => layer.asked === 3);
            // While it is held, another page's marker of this tool set goes on
            // record at a later count, and another listing is asked for.
            store.items[key] = JSON.stringify({ fake: { print: printC, revoked: false, epoch: 3, id: other } });
            // The queued listing is in this page's step queue: it has been
            // given its turn to wait for (round 28 — by the queue's own
            // promise, not by a guess at how long it takes).
            const stepsBefore = mgr.steps;
            native.pushStdout(instance, CHANGE);
            await wait(() => mgr.steps !== stepsBefore);
            // The held one ends leaving that marker as it is (its own debt is
            // withdrawn); the queued one, when its turn comes, finds the
            // instance owing nothing and asks for the marker's own name.
            layer.allow = false;
            release();
            await wait(() => inst.listing === 0);
            await mgr.steps;
            // A withdrawal was really asked of the layer for that marker —
            // not answered by the receipt of the debt the queued listing had
            // read before its turn (review round 28).
            expect(layer.asked).toBe(4);
            expect(layer.keys[layer.keys.length - 1]).toBe(other);
            expect(loadFingerprints(store).fake).toEqual({ print: printC, revoked: false, epoch: 3, id: other });
        } finally {
            if (release) release();
            await mgr.steps;
            await mgr.closeAll();
        }
    });

    it('a not-owed response on unreadable storage cannot settle a local debt', async () => {
        let phase = 'form';
        const { store, mgr } = world(handlersFor(TOOLS_C), (server, stillOwed) => {
            if (phase === 'form') return false;
            if (phase === 'hide') {
                const getItem = store.getItem;
                store.getItem = () => { throw new Error('SecurityError'); };
                if (stillOwed) stillOwed();
                store.getItem = getItem;
            }
            return true;
        });
        try {
            store.items[key] = JSON.stringify({ fake: { print: printB, epoch: 1 } });
            await expect(mgr.ensureServer('fake')).rejects.toMatchObject({ code: 'mcp_revocation_pending' });
            const inst = [...mgr.instances.values()][0];
            const owed = inst.owed;
            expect(owed).toEqual({ print: await fingerprintTools(TOOLS_C), epoch: 2, own: true, id: expect.stringMatching(DEBT_ID) });
            // The marker is lost from the table; the debt stays with the
            // instance. The layer is asked while the table does not read.
            delete store.items[key];
            phase = 'hide';
            expect(await mgr.settlePendingRevocations()).toEqual(['fake']);
            expect(loadFingerprints(store).fake).toBeUndefined();
            expect(inst.owed).toEqual(owed);
            expect(inst.revocationPending).toBe(true);
        } finally {
            await mgr.steps;
            await mgr.closeAll();
        }
    });

    it('uses the local debt id even when the listing cannot read storage', async () => {
        let allow = true;
        let armed = false;
        const keys = [];
        const { store, native, mgr } = world(handlersFor(TOOLS_C),
            (server, stillOwed, debtKey) => { keys.push(debtKey === undefined ? null : debtKey); return allow; });
        const getItem = store.getItem;
        try {
            await mgr.ensureServer('fake');
            const [[instance, inst]] = mgr.instances;
            allow = false;
            store.items[key] = JSON.stringify({ fake: { print: printB, epoch: 1 } });
            native.pushStdout(instance, CHANGE);
            await wait(() => inst.owed !== null && inst.listing === 0);
            await mgr.steps;
            const own = inst.owed;
            expect(own).toEqual({ print: await fingerprintTools(TOOLS_C), epoch: 2, own: true, id: expect.stringMatching(DEBT_ID) });
            // The table stops reading; a relisting is still asked for.
            armed = true;
            store.getItem = (k) => { if (k === key && armed) throw new Error('SecurityError'); return getItem.call(store, k); };
            native.pushStdout(instance, CHANGE);
            await wait(() => keys.length === 3 && inst.listing === 0);
            armed = false;
            store.getItem = getItem;
            await mgr.steps;
            expect(keys[keys.length - 1]).toBe(own.id);
        } finally {
            armed = false;
            store.getItem = getItem;
            await mgr.steps;
            await mgr.closeAll();
        }
    });

    it('a successful withdrawal survives a read failure before write-back', async () => {
        let withdrawn = false;
        let thrown = false;
        const { store, native, mgr } = world(handlersFor(TOOLS_B), () => { withdrawn = true; return true; });
        const getItem = store.getItem;
        try {
            await mgr.ensureServer('fake');
            const [[instance, inst]] = mgr.instances;
            // Another tool set on record: the withdrawal is made for this
            // one, and the read after it does not read.
            store.items[key] = JSON.stringify({ fake: { print: printA, epoch: 1 } });
            withdrawn = false;
            store.getItem = (k) => {
                if (k === key && withdrawn && !thrown) {
                    thrown = true;
                    throw new Error('SecurityError');
                }
                return getItem.call(store, k);
            };
            native.pushStdout(instance, CHANGE);
            await wait(() => inst.listing === 0 && thrown);
            await mgr.steps;
            expect(inst.revocationPending).toBe(false);
            expect(inst.owed).toBeNull();
        } finally {
            store.getItem = getItem;
            await mgr.steps;
            await mgr.closeAll();
        }
    });

    // B/1 changes to C/2. The layer has a receipt for this instance's withdrawal
    // when a different page leaves its own C marker in storage.
    async function pendingOnAnotherPage(epoch, id) {
        const layer = notedLayer();
        const { store, native, mgr } = world(handlersFor(TOOLS_C), layer.withdraw);
        onTestFinished(async () => {
            await mgr.steps;
            await mgr.closeAll();
        });
        await mgr.ensureServer('fake');
        const [[instance, inst]] = mgr.instances;
        layer.allow = false;
        store.items[key] = JSON.stringify({ fake: { print: printB, epoch: 1 } });
        native.pushStdout(instance, CHANGE);
        await wait(() => inst.owed !== null && inst.listing === 0);
        await mgr.steps;
        expect(inst.owed).toEqual({ print: printC, epoch: 2, own: true, id: expect.stringMatching(DEBT_ID) });
        layer.notes.fake = inst.owed.id;
        layer.allow = true;
        store.items[key] = JSON.stringify({ fake: { print: printC, revoked: false, epoch, id } });
        const refresh = async () => {
            native.pushStdout(instance, CHANGE);
            await wait(() => inst.listing === 0);
            await mgr.steps;
        };
        return { store, inst, mgr, layer, refresh };
    }

    it.each([2, 3])('the local receipt cannot settle an unnamed marker at epoch %i', async epoch => {
        const { store, inst, refresh } = await pendingOnAnotherPage(epoch);
        await refresh();
        expect(loadFingerprints(store).fake).toEqual({ print: printC, revoked: false, epoch });
        expect(inst.owed).toEqual({ print: printC, epoch, own: false, id: null });
    });

    // The listing reads twice after writing, first to verify its write, then to
    // decide what it still owes. Either read can observe another tab's update.
    const unavailable = new Error('SecurityError');
    const newer = { print: printA, epoch: 3 };
    const older = { print: printC, epoch: 1 };
    const olderPending = { ...older, revoked: false, id: 'e1b2c3d4e5f60718293a4b5c6d7e8f90' };
    const other = 'c1b2c3d4e5f60718293a4b5c6d7e8f90';
    const otherPending = 'd1b2c3d4e5f60718293a4b5c6d7e8f90';
    it.each([
        ['both reads fail', undefined, unavailable, unavailable, true],
        ['a newer publication then a failed read', other, newer, unavailable, false],
        ['a newer publication then a missing record', other, newer, null, false],
        ['a newer publication then an older record', other, newer, older, false],
        ['an older settled record then a failed read', otherPending, older, unavailable, true],
        ['an older pending record then a failed read', otherPending, olderPending, unavailable, true],
    ])('tracks the other page’s C/2 marker when %s', async (_case, id, readBack, lastRead, owed) => {
        const { store, inst, layer, mgr, refresh } = await pendingOnAnotherPage(2, id);
        const { getItem, setItem } = store;
        let wrote = false;
        const reads = [readBack, lastRead];
        store.setItem = function (k, v) {
            setItem.call(this, k, v);
            if (k === key) wrote = true;
        };
        store.getItem = function (k) {
            if (k === key && wrote && reads.length) {
                const record = reads.shift();
                if (record === unavailable) throw unavailable;
                if (record === null) delete this.items[key];
                else this.items[key] = JSON.stringify({ fake: record });
            }
            return getItem.call(this, k);
        };
        try {
            await refresh();
            expect(reads).toHaveLength(0);
        } finally {
            Object.assign(store, { getItem, setItem });
        }
        expect(inst.owed).toEqual(owed ? { print: printC, epoch: 2, own: false, id: id ?? null } : null);
        expect(inst.revocationPending).toBe(owed);
        if (!owed && lastRead !== unavailable) {
            // A later publication ended that debt. A new grant must survive retry.
            layer.give('mcp:fake');
            const asked = layer.asked;
            await mgr.settlePendingRevocations();
            expect(layer.asked).toBe(asked);
            expect(layer.grants.has('mcp:fake')).toBe(true);
        }
    });

    // A failed read gives no evidence against a change already observed on A/2.
    it('retains the B/3 change warning after reading A/2 back and failing the final read', async () => {
        const layer = notedLayer();
        let tools = TOOLS_A;
        const { store, native, mgr } = world({ ...RUN, 'tools/list': () => ({ tools }) },
            layer.withdraw);
        const getItem = store.getItem;
        const setItem = store.setItem;
        let writes = 0;
        let reads = 0;
        try {
            // A/2 on record before anything runs: the change to B is found on it.
            store.items[key] = JSON.stringify({ fake: { print: printA, epoch: 2 } });
            await mgr.ensureServer('fake');
            const [[instance, inst]] = mgr.instances;
            // B from A/2, the withdrawal refused, and the write's read-back
            // failing: the change is evidenced by the marker written and the
            // entry it was written over.
            layer.allow = false;
            tools = TOOLS_B;
            store.setItem = function (k, v) {
                const r = setItem.call(this, k, v);
                if (k === key) { writes += 1; reads = 0; }
                return r;
            };
            store.getItem = (k) => {
                if (k === key && writes === 1 && reads === 0) {
                    reads += 1;
                    throw new Error('storage is closed');
                }
                return getItem.call(store, k);
            };
            native.pushStdout(instance, CHANGE);
            await wait(() => inst.owed !== null && inst.listing === 0);
            await mgr.steps;
            const debt = inst.owed;
            expect(debt).toEqual({ print: printB, epoch: 3, own: true, id: expect.stringMatching(DEBT_ID) });
            expect(inst.changedFrom).toBe(2);
            expect(inst.evidenceOf.some((one) => one && one.print === printA && one.epoch === 2)).toBe(true);
            // B listed again on its own marker; the write's read-back shows
            // the entry the change was found on, and the read at the end fails.
            writes = 0;
            reads = 0;
            store.setItem = function (k, v) {
                const r = setItem.call(this, k, v);
                if (k === key) { writes += 1; reads = 0; }
                return r;
            };
            store.getItem = (k) => {
                if (k === key && writes >= 1) {
                    reads += 1;
                    if (reads === 1) store.items[key] = JSON.stringify({ fake: { print: printA, epoch: 2 } });
                    else throw new Error('storage is closed');
                }
                return getItem.call(store, k);
            };
            native.pushStdout(instance, CHANGE);
            await wait(() => inst.listing === 0 && reads >= 2);
            await mgr.steps;
            store.getItem = getItem;
            store.setItem = setItem;
            expect(inst.owed).toEqual(debt);
            expect(inst.changedFrom).toBe(2);
            // The record is lost: the debt is still refused as the change it is.
            delete store.items[key];
            await expect(mgr.callTool('fake', 'get', {})).rejects.toMatchObject({
                code: 'mcp_revocation_pending', message: expect.stringMatching(OWED.changed.before),
            });
        } finally {
            store.getItem = getItem;
            store.setItem = setItem;
            await mgr.steps;
            await mgr.closeAll();
        }
    });

    it('assigns a new id to a debt left after remote settlement', async () => {
        let phase = 'ok';
        const { store, native, mgr } = world(handlersFor(TOOLS_C), (server, stillOwed) => {
            if (phase === 'ok') return true;
            if (phase === 'form') return false;
            // The layer sees the debt ended on the record, then the record is
            // lost before the write-back.
            store.items[key] = JSON.stringify({ fake: { print: printC, epoch: 2 } });
            if (stillOwed) stillOwed();
            delete store.items[key];
            return true;
        });
        try {
            await mgr.ensureServer('fake');
            const [[instance, inst]] = mgr.instances;
            phase = 'form';
            store.items[key] = JSON.stringify({ fake: { print: printB, epoch: 1 } });
            native.pushStdout(instance, CHANGE);
            await wait(() => inst.owed !== null && inst.listing === 0);
            await mgr.steps;
            const own = inst.owed;
            expect(own).toEqual({ print: printC, epoch: 2, own: true, id: expect.stringMatching(DEBT_ID) });
            phase = 'hide';
            native.pushStdout(instance, CHANGE);
            await wait(() => inst.listing === 0);
            await mgr.steps;
            // The debt left owed is a new sighting: a new name, not the old
            // one whose receipt the layer holds — and the instance keeps that
            // new one, not the ended debt it used to hold (round 28).
            const left = loadFingerprints(store).fake;
            expect(left.print).toBe(printC);
            expect(fingerprintPending(left)).toBe(true);
            expect(left.epoch).toBe(1);
            expect(left.id).toMatch(DEBT_ID);
            expect(left.id).not.toBe(own.id);
            expect(inst.owed).toEqual({ print: printC, epoch: 1, own: true, id: left.id });
        } finally {
            await mgr.steps;
            await mgr.closeAll();
        }
    });

    it('a skipped withdrawal cannot clear a debt that reappeared before write-back', async () => {
        const name = 'a1b2c3d4e5f60718293a4b5c6d7e8f90';
        let asked = 0;
        let phase = 'reappear';
        const { store, mgr } = world(handlersFor(TOOLS_C), (server, stillOwed) => {
            asked += 1;
            if (asked === 1) return true;
            if (phase === 'reappear') {
                store.items[key] = JSON.stringify({ fake: { print: printC, epoch: 2 } });
                if (stillOwed) stillOwed();
                store.items[key] = JSON.stringify({ fake: { print: printC, revoked: false, epoch: 2, id: name } });
                return true;
            }
            if (stillOwed) stillOwed();
            return true;
        });
        try {
            await mgr.ensureServer('fake');
            expect(asked).toBe(1);
            store.items[key] = JSON.stringify({ fake: { print: printC, revoked: false, epoch: 2, id: name } });
            // The layer finds it not owed, and the marker is owed again by
            // the write: nothing is signed off.
            expect(await mgr.settlePendingRevocations()).toEqual(['fake']);
            expect(loadFingerprints(store).fake).toEqual({ print: printC, revoked: false, epoch: 2, id: name });
            // The retry, with the layer answering normally, pays it.
            phase = 'normal';
            expect(await mgr.settlePendingRevocations()).toEqual([]);
            expect(loadFingerprints(store).fake).toEqual({ print: printC, epoch: 2 });
        } finally {
            await mgr.steps;
            await mgr.closeAll();
        }
    });

    // issue #16, review round 26 (codex r25, P2). With no instance of this
    // page, a debt another page paid while this one waited was reported as
    // still owed — this page wrote nothing, and its answer went by that.
    it('a remote settlement clears the outstanding debt without a local instance', async () => {
        const name = 'a1b2c3d4e5f60718293a4b5c6d7e8f90';
        let asked = 0;
        const { store, mgr } = world(handlersFor(TOOLS_C), (server, stillOwed) => {
            asked += 1;
            // Another page pays it while this completion is at the layer.
            store.items[key] = JSON.stringify({ fake: { print: printC, epoch: 2 } });
            if (stillOwed) stillOwed();
            return true;
        });
        try {
            store.items[key] = JSON.stringify({ fake: { print: printC, revoked: false, epoch: 2, id: name } });
            expect(await mgr.settlePendingRevocations()).toEqual([]);
            expect(asked).toBe(1);
            expect(loadFingerprints(store).fake).toEqual({ print: printC, epoch: 2 });
        } finally {
            await mgr.steps;
            await mgr.closeAll();
        }
    });

    it('a successful final read clears uncertainty after an unreadable listing', async () => {
        let armed = false;
        let reads = 0;
        let allow = true;
        const { store, native, mgr } = world(handlersFor(TOOLS_B), () => allow);
        const getItem = store.getItem;
        store.getItem = function (k) {
            if (k === key && armed) {
                reads += 1;
                // The step's own read, and the check the layer makes after
                // it, fail; the record reads again at the end of the listing.
                if (reads === 2 || reads === 3) throw new Error('storage is closed');
            }
            return getItem.call(this, k);
        };
        try {
            await mgr.ensureServer('fake');
            const [[instance, inst]] = mgr.instances;
            allow = false;
            armed = true;
            native.pushStdout(instance, CHANGE);
            await wait(() => reads >= 2 && inst.listing === 0);
            await mgr.steps;
            armed = false;
            expect(reads).toBeGreaterThanOrEqual(2);
            expect(inst.unverified).toBe(false);
            expect(inst.revocationPending).toBe(false);
            expect(loadFingerprints(store).fake).toEqual({ print: printB, epoch: 1 });
        } finally {
            store.getItem = getItem;
            await mgr.steps;
            await mgr.closeAll();
        }
    });

    it('settling a damaged marker keeps a later handover even with the same damaged id', async () => {
        const damaged = 'damaged:same';
        let ask = () => true;
        const { store, mgr } = world(handlersFor(TOOLS_B), (...args) => ask(...args));
        try {
            await mgr.ensureServer('fake');
            const [[instance, inst]] = mgr.instances;
            store.items[key] = JSON.stringify({ fake: { print: printC, revoked: false, epoch: 2, id: damaged } });
            ask = () => false;
            await expect(mgr.callTool('fake', 'get', {})).rejects.toMatchObject({ code: 'mcp_revocation_pending' });
            expect(inst.owed).toEqual({ print: printC, epoch: 2, own: false, id: damaged });
            await mgr.closeInstance(instance);
            expect(mgr.handover.has('fake')).toBe(true);
            store.items[key] = JSON.stringify({ fake: { print: printC, revoked: false, epoch: 1, id: damaged } });
            ask = () => true;
            expect(await mgr.settlePendingRevocations()).toEqual([]);
            expect(loadFingerprints(store).fake).toEqual({ print: printC, epoch: 1 });
            expect(mgr.handover.has('fake')).toBe(true);
            delete store.items[key];
            expect(await mgr.settlePendingRevocations()).toEqual([]);
            expect(loadFingerprints(store).fake).toEqual({ print: printC, epoch: 2 });
            expect(mgr.handover.has('fake')).toBe(false);
        } finally {
            await mgr.steps;
            await mgr.closeAll();
        }
    });
});
