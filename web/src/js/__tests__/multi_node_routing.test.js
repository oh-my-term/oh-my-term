// @vitest-environment jsdom
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { fragmentClass, readSource } from './helpers/source.js';
import { terminal, termSrc } from './helpers/terminal.js';

const client = fragmentClass(readSource('js/app.js')).prototype;

describe('app _wsUrl — /n<id>/ segment insertion', () => {

    function makeApp({ serverUrl = null, prefix = '/omt' } = {}) {
        return { _serverUrl: serverUrl, _deducedPrefix: () => prefix, _wsUrl: client._wsUrl };
    }

    // The browser branch reads the real (jsdom) location; derive the
    // expected scheme/host from it so the assertion is environment-proof.
    const browserBase = () => {
        const proto = location.protocol === 'https:' ? 'wss:' : 'ws:';
        return `${proto}//${location.host}`;
    };

    it('inserts /n<id> between the deployment prefix and the path', () => {
        expect(makeApp()._wsUrl('/ws/terminal/sid-1', 3))
            .toBe(`${browserBase()}/omt/n3/ws/terminal/sid-1`);
    });

    it('omits the segment when nodeId is null, 0, or missing', () => {
        const app = makeApp();
        expect(app._wsUrl('/ws/terminal/sid-1', null)).toBe(`${browserBase()}/omt/ws/terminal/sid-1`);
        expect(app._wsUrl('/ws/terminal/sid-1', 0)).toBe(`${browserBase()}/omt/ws/terminal/sid-1`);
        expect(app._wsUrl('/ws/terminal/sid-1')).toBe(`${browserBase()}/omt/ws/terminal/sid-1`);
    });

    it('puts /n<id> right after the host for a root deployment (empty prefix)', () => {
        expect(makeApp({ prefix: '' })._wsUrl('/ws/terminal/sid-1', 2))
            .toBe(`${browserBase()}/n2/ws/terminal/sid-1`);
    });

    it('Tauri _serverUrl mode keeps the segment after the base path', () => {
        const app = makeApp({ serverUrl: 'https://backend.example/omt' });
        expect(app._wsUrl('/ws/client', 5)).toBe('wss://backend.example/omt/n5/ws/client');
        expect(app._wsUrl('/ws/client', null)).toBe('wss://backend.example/omt/ws/client');
    });
});

describe('app _fetch — 421 wrong_node single retry', () => {
    let fetchMock;

    // `body === undefined` models an unparseable (non-JSON) body: clone()
    // succeeds but .json() rejects, exactly like a real HTML error page.
    function makeRes(status, body = undefined) {
        const res = {
            status,
            clone() { return res; },
            json() {
                if (body === undefined) return Promise.reject(new SyntaxError('Unexpected token <'));
                return Promise.resolve(body);
            },
        };
        return res;
    }

    function makeApp() {
        return Object.assign(Object.create(client), { _serverUrl: '', _jwtToken: null, _deducedPrefix: () => '/omt' });
    }

    beforeEach(() => {
        fetchMock = vi.fn();
        vi.stubGlobal('fetch', fetchMock);
    });

    afterEach(() => {
        vi.unstubAllGlobals();
    });

    it('retries once via the /n<id>/ sub-path and returns the second response', async () => {
        const first = makeRes(421, { node_id: 5 });
        const second = makeRes(200, { ok: true });
        fetchMock.mockResolvedValueOnce(first).mockResolvedValueOnce(second);

        const res = await makeApp()._fetch('/api/v1/sessions', { method: 'POST' });

        expect(res).toBe(second);
        expect(fetchMock).toHaveBeenCalledTimes(2);
        expect(fetchMock.mock.calls[0][0]).toBe('/omt/api/v1/sessions');
        expect(fetchMock.mock.calls[0][1].__omtNodeRetry).toBeUndefined();
        expect(fetchMock.mock.calls[1][0]).toBe('/omt/n5/api/v1/sessions');
        expect(fetchMock.mock.calls[1][1].__omtNodeRetry).toBe(true);
        expect(fetchMock.mock.calls[1][1].method).toBe('POST');
    });

    it.each([
        ['mount', app => { app._serverUrl = 'https://example.test/mount2'; }],
        ['token', app => { app._jwtToken = null; }],
        ['account', app => { app._identityAccountCtxGen++; }],
    ])('does not replay a pending POST across a change of %s', async (_, change) => {
        const app = Object.assign(makeApp(), {
            _serverUrl: 'https://example.test/mount1', _hasTauriHost: true,
            _jwtToken: 'first', _identityAccountCtxGen: 2,
        });
        let finish;
        const body = new Promise(resolve => { finish = resolve; });
        const first = makeRes(421, body);
        fetchMock.mockResolvedValueOnce(first).mockResolvedValueOnce(makeRes(200));
        const pending = app._fetch('/api/v1/sessions', { method: 'POST', body: 'payload' });
        await Promise.resolve();
        change(app);
        finish({ node_id: 2 });
        expect(await pending).toBe(first);
        expect(fetchMock).toHaveBeenCalledOnce();
    });

    it.each([1.5, -1, 'Infinity', 'not a node', Number.MAX_SAFE_INTEGER + 1])(
        'does not route to an invalid node %s', async node_id => {
            const first = makeRes(421, { node_id });
            fetchMock.mockResolvedValueOnce(first);
            expect(await makeApp()._fetch('/api/v1/sessions')).toBe(first);
            expect(fetchMock).toHaveBeenCalledOnce();
        });

    it('returns a 421 received on the retry as-is — the guard cannot loop', async () => {
        const first = makeRes(421, { node_id: 5 });
        const second = makeRes(421, { node_id: 6 });
        fetchMock.mockResolvedValueOnce(first).mockResolvedValueOnce(second);

        const res = await makeApp()._fetch('/api/v1/sessions');

        expect(res).toBe(second);
        expect(fetchMock).toHaveBeenCalledTimes(2);
    });

    it('passes a 421 without a usable node_id through untouched', async () => {
        const first = makeRes(421, { error: 'wrong_node' }); // no node_id field
        fetchMock.mockResolvedValueOnce(first);

        const res = await makeApp()._fetch('/api/v1/sessions');

        expect(res).toBe(first);
        expect(fetchMock).toHaveBeenCalledTimes(1);
    });

    it('passes a 421 with an unparseable body through untouched', async () => {
        const first = makeRes(421); // .json() rejects
        fetchMock.mockResolvedValueOnce(first);

        const res = await makeApp()._fetch('/api/v1/sessions');

        expect(res).toBe(first);
        expect(fetchMock).toHaveBeenCalledTimes(1);
    });

    it('does not inspect non-421 responses', async () => {
        const notFound = makeRes(404, { node_id: 9 });
        fetchMock.mockResolvedValueOnce(notFound);

        const res = await makeApp()._fetch('/api/v1/sessions');

        expect(res).toBe(notFound);
        expect(fetchMock).toHaveBeenCalledTimes(1);
    });
});

describe('terminal moved — directed reconnect with a hop guard', () => {
    function makeApp() {
        return {
            _processTerminalMessage: terminal._processTerminalMessage,
            currentSessionId: 'sid-1',
            _openSessionWS: vi.fn(),
            _showOverlay: vi.fn(),
            _stopNodeRequery: vi.fn(),
        };
    }

    it('records the owner node, tears the stale WS down, and reconnects', () => {
        const app = makeApp();
        const closeSnap = {};
        const ws = {
            onmessage() {},
            onclose() {},
            close: vi.fn(() => {
                closeSnap.onmessage = ws.onmessage;
                closeSnap.onclose = ws.onclose;
            }),
        };
        const entry = { term: {}, ws, movedHops: 0 };

        app._processTerminalMessage('sid-1', { type: 'moved', node_id: 7 }, entry);

        expect(entry.movedHops).toBe(1);
        expect(entry.wsNodeId).toBe(7);
        expect(entry.knownNodeId).toBe(7);
        expect(entry.ws).toBeNull();
        // Handlers must already be detached when close() runs, so the close
        // event cannot re-enter the old reconnect machinery.
        expect(closeSnap.onmessage).toBeNull();
        expect(closeSnap.onclose).toBeNull();
        expect(ws.close).toHaveBeenCalledTimes(1);
        expect(app._openSessionWS).toHaveBeenCalledWith('sid-1');
        expect(app._stopNodeRequery).toHaveBeenCalledWith(entry);
        expect(app._showOverlay).not.toHaveBeenCalled();
    });

    it('still follows the second hop — only >=3 refuses', () => {
        const app = makeApp();
        const ws = { onmessage() {}, onclose() {}, close: vi.fn() };
        const entry = { term: {}, ws, movedHops: 1 };

        app._processTerminalMessage('sid-1', { type: 'moved', node_id: 8 }, entry);

        expect(entry.movedHops).toBe(2);
        expect(entry.wsNodeId).toBe(8);
        expect(app._openSessionWS).toHaveBeenCalledWith('sid-1');
        expect(app._showOverlay).not.toHaveBeenCalled();
    });

    it('refuses the 3rd hop: blocking overlay, no teardown, no reconnect', () => {
        const app = makeApp();
        const ws = { onmessage() {}, onclose() {}, close: vi.fn() };
        const entry = { term: {}, ws, movedHops: 2 };

        app._processTerminalMessage('sid-1', { type: 'moved', node_id: 7 }, entry);

        expect(entry.movedHops).toBe(3);
        expect(app._showOverlay).toHaveBeenCalledTimes(1);
        expect(app._showOverlay.mock.calls[0][0]).toMatch(/routing loop/);
        expect(app._showOverlay.mock.calls[0][1]).toBe(true);
        expect(ws.close).not.toHaveBeenCalled();
        expect(entry.ws).toBe(ws);
        expect(entry.wsNodeId).toBeUndefined();
        expect(app._openSessionWS).not.toHaveBeenCalled();
        expect(app._stopNodeRequery).toHaveBeenCalledWith(entry);
    });

    it('ignores a moved frame without a usable node_id', () => {
        const app = makeApp();
        const ws = { onmessage() {}, onclose() {}, close: vi.fn() };
        const entry = { term: {}, ws, movedHops: 0 };

        app._processTerminalMessage('sid-1', { type: 'moved' }, entry);

        expect(entry.movedHops).toBe(0);
        expect(entry.ws).toBe(ws);
        expect(ws.close).not.toHaveBeenCalled();
        expect(app._openSessionWS).not.toHaveBeenCalled();
    });
});

describe('terminal node re-query — reopen conditions (P1-4)', () => {
    let app;

    beforeEach(() => {
        vi.useFakeTimers();
        app = {
            _startNodeRequery: terminal._startNodeRequery,
            _nodeRequeryTick: terminal._nodeRequeryTick,
            _stopNodeRequery: terminal._stopNodeRequery,
            currentSessionId: 'sid-1',
            terminals: {},
            api: vi.fn(),
            _detachSession: vi.fn(),
            _attachSession: vi.fn(),
        };
    });

    afterEach(() => {
        vi.useRealTimers();
    });

    it('P1-4: same node + healthy WS survives a device blip without reopening', async () => {
        const entry = { wsNodeId: 2, ws: { readyState: WebSocket.OPEN } };
        app.api.mockResolvedValue({ node_id: 2, device_online: true });

        app.terminals['sid-1'] = entry;
        await app._nodeRequeryTick('sid-1', entry);

        expect(app.api).toHaveBeenCalledTimes(1);
        expect(app._detachSession).not.toHaveBeenCalled();
        expect(app._attachSession).not.toHaveBeenCalled();
        expect(entry.wsNodeId).toBe(2);
        expect(entry.knownNodeId).toBe(2); // learned, not forgotten
    });

    it('P1-4: same node + WS down + device still offline does not reopen either', async () => {
        const entry = { wsNodeId: 2, ws: null };
        app.api.mockResolvedValue({ node_id: 2, device_online: false });

        app.terminals['sid-1'] = entry;
        await app._nodeRequeryTick('sid-1', entry);

        expect(app._detachSession).not.toHaveBeenCalled();
        expect(app._attachSession).not.toHaveBeenCalled();
        expect(entry.wsNodeId).toBe(2);
    });

    it('node change reopens at the base URL and resets the reconnect state', async () => {
        const entry = {
            wsNodeId: 2,
            ws: { readyState: WebSocket.OPEN },
            movedHops: 2,
            reconnectAttempt: 4,
            reconnectTimer: setTimeout(() => { throw new Error('should have been cleared'); }, 5000),
            nodeRequeryTimer: setInterval(() => { throw new Error('should have been cleared'); }, 1000),
        };
        app.api.mockResolvedValue({ node_id: 5, device_online: false });

        app.terminals['sid-1'] = entry;
        await app._nodeRequeryTick('sid-1', entry);

        // Back to the base URL — the `moved` redirect does the pointing.
        expect(entry.wsNodeId).toBeNull();
        expect(entry.knownNodeId).toBe(5);
        expect(entry.movedHops).toBe(0);
        expect(entry.reconnectAttempt).toBe(0);
        expect(entry.reconnectTimer).toBeNull();
        expect(entry.nodeRequeryTimer).toBeNull();
        expect(app._detachSession).toHaveBeenCalledWith('sid-1');
        expect(app._attachSession).toHaveBeenCalledWith('sid-1');
        vi.advanceTimersByTime(60000); // stale timers must not fire
    });

    it('device back online with our own WS down reopens even on the same node', async () => {
        const entry = { wsNodeId: 2, ws: { readyState: WebSocket.CLOSED } };
        app.api.mockResolvedValue({ node_id: 2, device_online: true });

        app.terminals['sid-1'] = entry;
        await app._nodeRequeryTick('sid-1', entry);

        expect(entry.wsNodeId).toBeNull();
        expect(app._detachSession).toHaveBeenCalledWith('sid-1');
        expect(app._attachSession).toHaveBeenCalledWith('sid-1');
    });

    it('falls back to knownNodeId while wsNodeId is cleared — no false node change', async () => {
        const entry = { wsNodeId: null, knownNodeId: 2, ws: { readyState: WebSocket.OPEN } };
        app.api.mockResolvedValue({ node_id: 2, device_online: false });

        app.terminals['sid-1'] = entry;
        await app._nodeRequeryTick('sid-1', entry);

        expect(app._detachSession).not.toHaveBeenCalled();
        expect(app._attachSession).not.toHaveBeenCalled();
    });

    it('background tab: returns before the API call', async () => {
        const entry = { wsNodeId: 2, ws: { readyState: WebSocket.OPEN } };
        Object.defineProperty(document, 'visibilityState', {
            value: 'hidden',
            configurable: true,
        });
        try {
            app.terminals['sid-1'] = entry;
            await app._nodeRequeryTick('sid-1', entry);
        } finally {
            delete document.visibilityState;
        }

        expect(app.api).not.toHaveBeenCalled();
        expect(app._detachSession).not.toHaveBeenCalled();
    });

    it('API failure returns silently and keeps the loop armed', async () => {
        const entry = { wsNodeId: 2, ws: null, nodeRequeryTimer: 123 };
        app.api.mockRejectedValue(new Error('network down'));

        app.terminals['sid-1'] = entry;
        await app._nodeRequeryTick('sid-1', entry);

        expect(app._detachSession).not.toHaveBeenCalled();
        expect(entry.wsNodeId).toBe(2);
        expect(entry.nodeRequeryTimer).toBe(123);
    });

    it('stops the loop for an ended entry without polling', async () => {
        const entry = {
            ended: true,
            nodeRequeryDelayTimer: setTimeout(() => { throw new Error('should have been cleared'); }, 5000),
        };

        app.terminals['sid-1'] = entry;
        await app._nodeRequeryTick('sid-1', entry);

        expect(app.api).not.toHaveBeenCalled();
        expect(entry.nodeRequeryDelayTimer).toBeNull();
    });

    it('stops the loop when the node endpoint answers nothing usable', async () => {
        const entry = { wsNodeId: 2, ws: null };
        app.api.mockResolvedValue(null);

        app.terminals['sid-1'] = entry;
        await app._nodeRequeryTick('sid-1', entry);

        expect(app._detachSession).not.toHaveBeenCalled();
        expect(app._attachSession).not.toHaveBeenCalled();
    });
});

describe('terminal node re-query — 10s blind window, 3s cadence', () => {
    let app;

    beforeEach(() => {
        vi.useFakeTimers();
        app = {
            _startNodeRequery: terminal._startNodeRequery,
            _nodeRequeryTick: terminal._nodeRequeryTick,
            _stopNodeRequery: terminal._stopNodeRequery,
            currentSessionId: 'sid-1',
            terminals: {},
            api: vi.fn(),
            _detachSession: vi.fn(),
            _attachSession: vi.fn(),
        };
    });

    afterEach(() => {
        vi.useRealTimers();
    });

    it('waits out the 10s blind window, then polls immediately and every 3s', async () => {
        const entry = { wsNodeId: 2, ws: { readyState: WebSocket.OPEN } };
        app.api.mockResolvedValue({ node_id: 2, device_online: false }); // steady state

        app._startNodeRequery('sid-1', entry);
        expect(entry.nodeRequeryDelayTimer).not.toBeNull();

        await vi.advanceTimersByTimeAsync(9999);
        expect(app.api).not.toHaveBeenCalled();

        await vi.advanceTimersByTimeAsync(1);
        expect(app.api).toHaveBeenCalledTimes(1);
        expect(app.api.mock.calls[0]).toEqual(['GET', '/api/v1/terminal/sessions/sid-1/node']);

        await vi.advanceTimersByTimeAsync(3000);
        expect(app.api).toHaveBeenCalledTimes(2);

        await vi.advanceTimersByTimeAsync(9000); // t=22s: ticks at 13/16/19/22
        expect(app.api).toHaveBeenCalledTimes(5);
    });

    it('_stopNodeRequery clears both timers so no tick ever fires', async () => {
        const entry = { wsNodeId: 2, ws: { readyState: WebSocket.OPEN } };
        app.api.mockResolvedValue({ node_id: 2, device_online: false }); // steady state

        app._startNodeRequery('sid-1', entry);
        await vi.advanceTimersByTimeAsync(10000); // blind window over: interval armed
        expect(entry.nodeRequeryDelayTimer).toBeNull();
        expect(entry.nodeRequeryTimer).not.toBeNull();

        app._stopNodeRequery(entry);

        expect(entry.nodeRequeryTimer).toBeNull();
        await vi.advanceTimersByTimeAsync(60000);
        expect(app.api).toHaveBeenCalledTimes(1); // only the immediate tick
    });

    it('_startNodeRequery is idempotent while armed — no double timers', async () => {
        const entry = { wsNodeId: 2, ws: { readyState: WebSocket.OPEN } };

        app._startNodeRequery('sid-1', entry);
        const delayTimer = entry.nodeRequeryDelayTimer;
        app._startNodeRequery('sid-1', entry);
        expect(entry.nodeRequeryDelayTimer).toBe(delayTimer);

        await vi.advanceTimersByTimeAsync(10000);
        expect(app.api).toHaveBeenCalledTimes(1); // exactly one immediate tick
    });

    it('_startNodeRequery refuses an ended entry', async () => {
        app._startNodeRequery('sid-1', { ended: true });
        await vi.advanceTimersByTimeAsync(60000);
        expect(app.api).not.toHaveBeenCalled();
    });
});

describe('movedHops reset — E2E decrypt success path (source contract)', () => {
    it('a decrypted relay frame stands the node re-query down', () => {
        const resetAfterBump = termSrc.match(
            /this\.stallDetector\.bump\(sessionId\);[\s\S]{0,400}?entry\.movedHops\s*=\s*0\s*;/
        );
        expect(resetAfterBump).not.toBeNull();

        const standDown = termSrc.match(
            /if \(source === 'ws' && \(entry\.nodeRequeryTimer \|\| entry\.nodeRequeryDelayTimer\)\) \{\s*this\._stopNodeRequery\(entry\)/
        );
        expect(standDown).not.toBeNull();
    });
});
