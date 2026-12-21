import { webcrypto } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const source = readFileSync(new URL('../relay_path_probe.js', import.meta.url), 'utf8');
const { RelayPathProbe, RelayPathHealth } = new Function('document', 'crypto', source + '\nreturn { RelayPathProbe, RelayPathHealth };')(
    { hidden: false }, webcrypto,
);

describe('per-WebSocket path probe', () => {
    let path;
    let sent;
    let result;
    beforeEach(() => {
        vi.useFakeTimers();
        sent = [];
        result = vi.fn();
        path = new RelayPathProbe((id) => { sent.push(id); return true; }, result, Date.now);
    });
    afterEach(() => {
        path.stop();
        vi.useRealTimers();
    });

    it('requires a post-handover reply, and accepts a late first reply during retry', async () => {
        path.check();
        path.receive(sent[0]);
        expect(result).not.toHaveBeenCalled();
        await vi.advanceTimersByTimeAsync(1250);
        expect(sent).toHaveLength(3);
        path.receive(sent[1]);
        expect(result).toHaveBeenCalledWith(true, 1250);
        await vi.advanceTimersByTimeAsync(1250);
        expect(result).toHaveBeenCalledTimes(1);
    });

    it('replaces a silent path within 4.5 seconds and coalesces duplicate route hints', async () => {
        await vi.advanceTimersByTimeAsync(50);
        path.receive(sent[0]);
        path.check();
        await vi.advanceTimersByTimeAsync(1000);
        expect(sent).toHaveLength(3);
        path.check();
        await vi.advanceTimersByTimeAsync(3499);
        expect(result).not.toHaveBeenCalled();
        await vi.advanceTimersByTimeAsync(1);
        expect(result).toHaveBeenCalledWith(false, undefined);
        expect(sent).toHaveLength(4);
    });

    it('bounds recovery when output continues but the uplink has stopped', async () => {
        path.check();
        for (let i = 0; i < 11; i++) {
            path.noteInbound();
            await vi.advanceTimersByTimeAsync(500);
        }
        expect(result).not.toHaveBeenCalled();
        path.noteInbound();
        await vi.advanceTimersByTimeAsync(250);
        expect(result).toHaveBeenCalledWith(false, undefined);
    });

    it('keeps a path when both attempts were skipped by the transport', async () => {
        path.stop();
        path = new RelayPathProbe(() => false, result, Date.now);
        path.check();
        await vi.advanceTimersByTimeAsync(4500);
        expect(path.checking).toBe(false);
        expect(result).not.toHaveBeenCalled();
    });

    it('carries weak-path evidence through a socket replacement', async () => {
        path.stop();
        const health = new RelayPathHealth();
        health.sample(50, false);
        path = new RelayPathProbe(id => { sent.push(id); return true; }, result, Date.now, null, health);
        path.check();
        const first = sent.at(-1);
        await vi.advanceTimersByTimeAsync(1700);
        path.receive(first);
        expect(result).toHaveBeenLastCalledWith(true, 1700);
        path.stop();
        result.mockClear();
        path = new RelayPathProbe(id => { sent.push(id); return true; }, result, Date.now, null, health);
        path.checkAfterInput();
        await vi.advanceTimersByTimeAsync(7999);
        expect(result).not.toHaveBeenCalled();
        await vi.advanceTimersByTimeAsync(1);
        expect(result).toHaveBeenCalledWith(false, undefined);
    });

    it('learns from a silent periodic probe without replacing an idle socket', async () => {
        const health = new RelayPathHealth();
        path.stop();
        path = new RelayPathProbe(() => true, result, Date.now, null, health);
        await vi.advanceTimersByTimeAsync(4500);
        expect(health.weakLevel).toBe(1);
        expect(result).not.toHaveBeenCalled();
        path.check();
        await vi.advanceTimersByTimeAsync(7999);
        expect(result).not.toHaveBeenCalled();
        await vi.advanceTimersByTimeAsync(1);
        expect(result).toHaveBeenCalledWith(false, undefined);
        expect(health.weakLevel).toBe(2);
    });

    it('gives an independently failed socket one grace interval after a sibling echo', async () => {
        const health = new RelayPathHealth();
        path.stop();
        path = new RelayPathProbe(() => true, result, Date.now, null, health);
        path.check();
        await vi.advanceTimersByTimeAsync(4000);
        let siblingNonce;
        const sibling = new RelayPathProbe(nonce => { siblingNonce = nonce; return true; },
            vi.fn(), Date.now, null, health);
        sibling.receive(siblingNonce);
        await vi.advanceTimersByTimeAsync(5749 - 4000);
        expect(result).not.toHaveBeenCalled();
        await vi.advanceTimersByTimeAsync(1);
        expect(result).toHaveBeenCalledWith(false, undefined);
        sibling.stop();
    });

    it.each([true, false])('recovers a blocked queue only when it stops draining (%s)', async stalled => {
        let queued = 2048;
        path.stop();
        path = new RelayPathProbe(() => false, result, Date.now, null, undefined, undefined, () => queued);
        path.check();
        for (let i = 0; i < 9; i++) {
            if (!stalled) queued -= 64;
            await vi.advanceTimersByTimeAsync(500);
        }
        expect(result).toHaveBeenCalledTimes(stalled ? 1 : 0);
    });

    it('keeps waiting for the probe reply while polling the send queue', async () => {
        path.stop();
        let queued = 2048;
        const observe = vi.fn();
        const send = vi.fn(() => true);
        path = new RelayPathProbe(send, result, Date.now, observe, undefined, undefined, () => queued);
        path.check();
        send.mockClear();
        queued = 1024;
        await vi.advanceTimersByTimeAsync(1249);
        expect(send).not.toHaveBeenCalled();
        expect(observe).not.toHaveBeenCalledWith(expect.objectContaining({ result: 'timeout' }));
        await vi.advanceTimersByTimeAsync(1);
        expect(observe).toHaveBeenCalledWith(expect.objectContaining({ result: 'timeout', attempt: 1 }));
        expect(send).toHaveBeenCalledTimes(1);
    });

    it('starts a check when input is sent over a path with no recent proof', async () => {
        await vi.advanceTimersByTimeAsync(50);
        path.receive(sent[0]);
        await vi.advanceTimersByTimeAsync(5000);
        path.checkAfterInput();
        expect(sent).toHaveLength(2);
        await vi.advanceTimersByTimeAsync(4500);
        expect(result).toHaveBeenCalledWith(false, undefined);
    });
});


it('sends encrypted relay input while a liveness check is in flight', async () => {
    const proto = readFileSync(new URL('../proto.js', import.meta.url), 'utf8');
    const ws = { readyState: 1, send: vi.fn() };
    const prototype = new Function('WebSocket', 'return class { ' + proto + '\n}')({ OPEN: 1 }).prototype;
    const probe = { checking: true, checkAfterInput: vi.fn(), waitForCheck: () => new Promise(() => {}) };
    const context = {
        _Proto: {
            MsgType: { TYPE_INPUT: 1, TYPE_P2P_SIGNAL: 2 },
            Header: { create: frame => frame, encode: () => ({ finish: () => new Uint8Array() }) },
        },
        _e2eEncrypt: async () => new Uint8Array(),
        terminals: { sid: { ws, _relayPathProbe: probe } },
    };
    const session = { currentKv: 1, senderId: 1 };
    prototype._sendFrameEncrypted.call(context, ws, session, { sid: 'sid', type: 1 }, new Uint8Array());
    await session._sendQueue;
    expect(ws.send).toHaveBeenCalledOnce();
    expect(probe.checkAfterInput).toHaveBeenCalledOnce();
}, 1000);

it('debounces desktop visibility changes and retains a native hint received while hidden', async () => {
    vi.useFakeTimers();
    try {
        const source = readFileSync(new URL('../terminal.js', import.meta.url), 'utf8');
        const start = source.indexOf('    _initNetworkHandover() {');
        const end = source.indexOf('    _onNetworkHandover(change,', start);
        const shell = new EventTarget();
        const visibility = { hidden: false, addEventListener: vi.fn() };
        let now = 0;
        const App = new Function('window', 'document', 'navigator', 'performance',
            'return class { ' + source.slice(start, end) + ' }')(shell, visibility, {}, { now: () => now });
        const app = new App();
        app._shellInfo = { platform: 'macos' };
        app._onNetworkHandover = vi.fn();
        app._initNetworkHandover();
        const setHidden = hidden => {
            visibility.hidden = hidden;
            visibility.addEventListener.mock.calls[0][1]();
        };

        setHidden(true);
        now += 9999;
        setHidden(false);
        await vi.advanceTimersByTimeAsync(100);
        expect(app._onNetworkHandover).not.toHaveBeenCalled();

        setHidden(true);
        now += 10000;
        setHidden(false);
        await vi.advanceTimersByTimeAsync(100);
        expect(app._onNetworkHandover).toHaveBeenLastCalledWith(undefined, false);

        setHidden(true);
        shell.dispatchEvent(new CustomEvent('omt:network-path-changed', { detail: { kind: 'path_change' } }));
        now += 100;
        setHidden(false);
        await vi.advanceTimersByTimeAsync(100);
        expect(app._onNetworkHandover).toHaveBeenCalledTimes(2);
        expect(app._onNetworkHandover).toHaveBeenLastCalledWith(undefined, true);
    } finally {
        vi.useRealTimers();
    }
});
