import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { readSource } from './helpers/source.js';

const load = new Function('window', 'WebSocket', readSource('js/tauri_ws.js') + '\nreturn window.__omtNewWebSocket;');
const url = 'wss://example.test/ws';
const flush = () => vi.advanceTimersByTimeAsync(0);

function shim({ platform = 'android', userAgent = '', invoke, listen, bridge, browser } = {}) {
    const listeners = new Map();
    const calls = [];
    const ipc = (cmd, { req }) => {
        calls.push({ cmd, req });
        return invoke?.(cmd, req);
    };
    const tauri = {
        core: bridge ? undefined : { invoke: ipc },
        event: {
            listen: async (name, fn) => {
                const type = name.split(':').pop();
                await listen?.(type);
                listeners.set(type, fn);
                return () => listeners.delete(type);
            },
        },
    };
    const window = {
        __TAURI__: browser ? undefined : tauri,
        __OMT_SHELL__: platform ? { platform } : undefined,
        __OMT_SHELL_INVOKE__: bridge ? ipc : undefined,
        navigator: { userAgent },
    };
    class NativeSocket {
        constructor(url, protocols) { Object.assign(this, { url, protocols }); }
    }
    const factory = load(window, NativeSocket);
    const emit = (type, payload) => listeners.get(type)({ payload });
    return { factory, calls, listeners, emit, NativeSocket, TauriWebSocket: window.TauriWebSocket };
}

async function connect(opts) {
    const client = shim(opts);
    const ws = client.factory(url);
    await flush();
    return { ...client, ws };
}

beforeEach(() => vi.useFakeTimers());
afterEach(() => {
    vi.useRealTimers();
    vi.restoreAllMocks();
});

describe('Tauri WebSocket factory', () => {
    it('requests desktop pooling only on opted-in device sockets and forwards invalidation', async () => {
        const { factory, emit, calls } = shim({ platform: 'macos', invoke: cmd => cmd === 'ws_proxy_claim' });
        const ws = factory(url + '/device/d', [], null, null, null, null, { nativeDevice: true, sharedMux: true });
        await flush();
        emit('open');
        const refresh = vi.fn();
        ws.addEventListener('catalog', refresh);
        emit('catalog');
        expect(refresh).toHaveBeenCalledOnce();
        expect(await ws.claimSession('sid')).toBe(true);
        expect(calls.map(c => c.cmd)).toEqual(['ws_proxy_open', 'ws_proxy_claim']);
        ws.close();
        emit('close', { code: 1000 });
    });

    it.each([{ platform: 'windows' }, { browser: true }])('keeps browser transport for %o', (opts) => {
        const { factory, NativeSocket, calls } = shim(opts);
        const ws = factory(url, ['binary', 'json']);
        expect(ws).toBeInstanceOf(NativeSocket);
        expect(ws).toMatchObject({ url, protocols: ['binary', 'json'] });
        expect(calls).toEqual([]);
    });

    it.each([{}, { platform: '', userAgent: 'Mozilla/5.0 (Linux; Android 15)' }, { bridge: true }])(
        'routes Android frames and protocols through available IPC %o', async (opts) => {
            const { factory, calls, TauriWebSocket } = shim(opts);
            expect(factory(url, ['binary', 'json'])).toBeInstanceOf(TauriWebSocket);
            await flush();
            expect(calls).toEqual([{ cmd: 'ws_proxy_open', req: {
                id: expect.any(String), url, headers: {}, protocols: ['binary', 'json'],
            } }]);
        });

    it('sends only explicit overrides and scopes the token to its account endpoint', async () => {
        const { factory, calls } = shim();
        const proxy = { mode: 'custom', url: 'socks5://proxy.example:1080' };
        factory(url, null, proxy, 'p', 'e', 'token', { p2pEnabled: false });
        factory(url, null, null, null, null, 'unused');
        await flush();
        expect(calls[0].req).toMatchObject({ proxy, profileId: 'p', accountEndpointId: 'e', accountToken: 'token', p2pEnabled: false });
        expect(calls[1].req).toEqual({ id: expect.any(String), url, headers: {}, protocols: [] });
    });
});

describe('connection lifetime', () => {
    it('cleans up late listeners without opening a socket when cancelled immediately', async () => {
        const { factory, calls, listeners } = shim();
        const ws = factory(url);
        ws.close(1001, 'leaving');
        ws.onclose = vi.fn();
        await flush();
        expect(ws.readyState).toBe(3);
        expect(ws.onclose).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ code: 1001, reason: 'leaving' }));
        expect(calls).toEqual([]);
        expect(listeners.size).toBe(0);
    });

    it('releases successful and late subscriptions if one registration rejects', async () => {
        const delayed = Promise.withResolvers();
        const { ws, listeners, calls } = await connect({ listen(type) {
            if (type === 'error') throw Error('registration failed');
            if (type === 'open') return delayed.promise;
        } });
        expect(ws.readyState).toBe(3);
        delayed.resolve();
        await flush();
        expect(listeners.size).toBe(0);
        expect(calls).toEqual([]);
    });

    it('preserves the requested close when native account lookup is cancelled', async () => {
        const lookup = Promise.withResolvers();
        const { ws } = await connect({ invoke: cmd => cmd === 'ws_proxy_open' ? lookup.promise : undefined });
        ws.onclose = vi.fn();
        ws.onerror = vi.fn();
        ws.close(1001, 'leaving');
        lookup.reject(Error('websocket open cancelled'));
        await flush();
        expect(ws.onerror).not.toHaveBeenCalled();
        expect(ws.onclose).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ code: 1001, reason: 'leaving' }));
    });

    it.each(['connect', 'close', 'waiting for IPC', 'waiting for listeners'])('bounds %s and closes just once', async (step) => {
        const pending = Promise.withResolvers();
        const { ws, emit, calls, listeners } = await connect({
            invoke: (cmd) => step === 'waiting for IPC' && cmd === 'ws_proxy_open' ? pending.promise : undefined,
            listen: () => step === 'waiting for listeners' ? pending.promise : undefined,
        });
        const events = [];
        ws.onerror = (e) => events.push(['error', e.message]);
        ws.onclose = (e) => events.push(['close', e.code]);
        if (step === 'close') {
            ws.close(1000, 'done');
            emit('open');
            expect(ws.readyState).toBe(2);
            expect(calls.map(c => c.cmd)).toEqual(['ws_proxy_open', 'ws_proxy_close']);
        }
        await vi.advanceTimersByTimeAsync(20000);
        expect(ws.readyState).toBe(3);
        expect(events).toEqual([['error', expect.stringContaining('watchdog')], ['close', 1006]]);
        expect(listeners.size).toBe(0);
        const count = calls.length;
        pending.resolve();
        await flush();
        expect(calls.length - count).toBe(step === 'waiting for IPC' ? 1 : 0);
        if (step === 'waiting for IPC') expect(calls.at(-1).cmd).toBe('ws_proxy_close');
        expect(listeners.size).toBe(0);
        expect(events).toHaveLength(2);
    });

    it.each([true, false])('clears the timer on open even if IPC replies later (%s)', async (late) => {
        const pending = Promise.withResolvers();
        const { ws, emit, listeners } = await connect({ invoke: () => late ? pending.promise : undefined });
        ws.onclose = vi.fn();
        emit('open');
        pending.resolve();
        await vi.advanceTimersByTimeAsync(30000);
        expect(ws.readyState).toBe(1);
        expect(ws._watchdogTimer).toBeNull();
        expect(ws.onclose).not.toHaveBeenCalled();
        expect(listeners.size).toBe(5);
        ws.close();
        await vi.advanceTimersByTimeAsync(20000);
        expect(ws.onclose).toHaveBeenCalledOnce();
    });
});

describe('Tauri WebSocket frames', () => {
    it('keeps delayed Blobs, views, detach, text and close in order and counts unsent bytes', async () => {
        const { ws, calls, emit } = await connect();
        emit('open');
        const read = Promise.withResolvers();
        const blob = new Blob(['A']);
        blob.arrayBuffer = () => read.promise;
        const bytes = Uint8Array.of(0, 66, 0);
        ws.send(blob);
        ws.send(bytes.subarray(1, 2));
        bytes.fill(9);
        ws.detachSession('abc');
        ws.send('中');
        ws.close();
        ws.close();
        await flush();
        expect(calls.map(c => c.cmd)).toEqual(['ws_proxy_open']);
        expect(ws.bufferedAmount).toBe(5);
        read.resolve(Uint8Array.of(65).buffer);
        await flush();
        expect(ws.bufferedAmount).toBe(0);
        expect(calls.slice(1).map(c => c.cmd)).toEqual([
            'ws_proxy_send', 'ws_proxy_send', 'ws_proxy_detach_session', 'ws_proxy_send', 'ws_proxy_close',
        ]);
        expect(calls.filter(c => c.cmd === 'ws_proxy_send').map(({ req }) => [req.dataB64, req.binary]))
            .toEqual([['QQ==', true], ['Qg==', true], ['5Lit', false]]);
    });

    it.each(['blob', 'send', 'detach_session'])('releases pending work on close during %s', async step => {
        const pending = Promise.withResolvers();
        const { ws, emit, calls } = await connect({
            invoke: cmd => cmd === 'ws_proxy_' + step ? pending.promise : undefined,
        });
        emit('open');
        const blob = new Blob(['A']);
        blob.arrayBuffer = () => pending.promise;
        ws.send(step === 'blob' ? blob : 'A');
        const detached = vi.fn();
        ws.detachSession('abc').then(detached);
        ws.close();
        await flush();
        expect(detached).not.toHaveBeenCalled();
        await vi.runAllTimersAsync();
        expect(detached).toHaveBeenCalledOnce();
        expect(ws.bufferedAmount).toBe(0);
        const count = calls.length;
        pending.resolve(Uint8Array.of(65).buffer);
        await flush();
        expect(calls).toHaveLength(count);
    });

    it('keeps the multiplexed socket usable after a channel quota rejection', async () => {
        const { ws, calls, emit } = await connect({ invoke(cmd, req) {
            if (cmd === 'ws_proxy_send' && req.dataB64 === 'YQ==') throw Error('omt-quota: full');
        } });
        emit('open');
        ws.onquota = vi.fn();
        ws.send('a', 'one');
        ws.send('b', 'two');
        await flush();
        expect(ws.onquota).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ sid: 'one', code: 4400 }));
        expect(calls.at(-1).req.dataB64).toBe('Yg==');
        expect(ws.readyState).toBe(1);
        expect(ws.bufferedAmount).toBe(0);
    });

    it('delivers path, text, binary, error and close events to listeners', async () => {
        const { ws, emit, listeners } = await connect();
        const seen = [];
        for (const type of ['open', 'path', 'message', 'error', 'close']) {
            ws.addEventListener(type, e => seen.push([e.type, e.path ?? e.data ?? e.message ?? e.code ?? ws.readyState]));
        }
        emit('path', { path: 'direct' });
        emit('open');
        emit('message', { dataB64: '5Lit' });
        ws.binaryType = 'arraybuffer';
        emit('message', { dataB64: 'aGk=', binary: true });
        emit('error', { error: 'boom' });
        ws.onclose = vi.fn();
        emit('close', { code: 1000, reason: 'done' });
        expect(seen).toEqual([['path', 'direct'], ['open', 1], ['message', '中'],
            ['message', new TextEncoder().encode('hi').buffer], ['error', 'boom'], ['close', 1000]]);
        expect(ws.onclose).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ wasClean: true }));
        expect(listeners.size).toBe(0);
    });

    it('dispatches properties and unique listeners in order despite removal and exceptions', async () => {
        const { ws, emit } = await connect();
        const log = vi.spyOn(console, 'error').mockImplementation(() => {});
        const seen = [];
        const removed = () => seen.push('removed');
        const after = () => seen.push('after');
        ws.onopen = () => seen.push('onopen');
        ws.addEventListener('open', removed);
        ws.removeEventListener('open', removed);
        ws.addEventListener('open', () => { throw Error('boom'); });
        ws.addEventListener('open', after);
        ws.addEventListener('open', after);
        emit('open');
        expect(seen).toEqual(['onopen', 'after']);
        expect(log).toHaveBeenCalledOnce();
    });
});
