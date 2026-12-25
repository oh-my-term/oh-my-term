import { describe, it, expect, vi, afterEach } from 'vitest';
import { readFileSync } from 'fs';
import { resolve, dirname } from 'path';
import { fileURLToPath } from 'url';
import { fragmentClass } from './helpers/source.js';
import { JSDOM } from 'jsdom';
import * as tofuPrompt from '../tofu_prompt.js';

const __dirname = dirname(fileURLToPath(import.meta.url));
const sessionsSrc = readFileSync(resolve(__dirname, '../sessions.js'), 'utf-8');
const appSrc = readFileSync(resolve(__dirname, '../app.js'), 'utf-8');
const e2eSrc = readFileSync(resolve(__dirname, '../e2e.js'), 'utf-8');

function loadMethod(source, signature, replacement) {
    const start = source.indexOf(signature);
    if (start < 0) throw new Error(`missing method: ${signature}`);
    let depth = 0;
    let end = -1;
    for (let i = source.indexOf('{', start); i < source.length; i += 1) {
        if (source[i] === '{') depth += 1;
        else if (source[i] === '}') {
            depth -= 1;
            if (depth === 0) { end = i + 1; break; }
        }
    }
    return new Function(`return (${replacement.replace(/\{\s*$/, '')}${source.slice(source.indexOf('{', start), end)})`)();
}

function encodeFakeFrame(sid, type = 1) {
    const hdr = new TextEncoder().encode(JSON.stringify({ sid, type }));
    const out = new Uint8Array(2 + hdr.length);
    out[0] = (hdr.length >> 8) & 0xff;
    out[1] = hdr.length & 0xff;
    out.set(hdr, 2);
    return out.buffer;
}

describe('v5.0.2 DeviceMux, offline startup recovery, and TOFU reject UX', () => {
    afterEach(() => {
        vi.useRealTimers();
        vi.unstubAllGlobals();
    });

    it('multiplexes multiple terminal channels over a single physical WebSocket per device', async () => {
        const physicalSockets = [];
        vi.stubGlobal('window', {
            __omtNewWebSocket: (url) => {
                const ws = {
                    url,
                    readyState: 0,
                    bufferedAmount: 0,
                    send: vi.fn(),
                    close: vi.fn(),
                };
                physicalSockets.push(ws);
                return ws;
            },
        });

        const ctx = {
            terminals: {},
            _Proto: {
                Header: {
                    decode(bytes) {
                        return JSON.parse(new TextDecoder().decode(bytes));
                    },
                },
                MsgType: { TYPE_LIST_SESSIONS: 42 },
            },
            _e2e: { '@device/dev1': { currentKey: new Uint8Array(32) } },
            _sendFrame: vi.fn((_ws, _hdr, _body, onSettled) => {
                if (typeof onSettled === 'function') queueMicrotask(onSettled);
                return true;
            }),
            t: (k) => k,
            _deviceMuxKey: loadMethod(sessionsSrc, '_deviceMuxKey(target, url) {', 'function(target, url) {'),
            _getOrCreateDeviceMux: loadMethod(
                sessionsSrc,
                '_getOrCreateDeviceMux(target, preferredUrl = null, deviceProxy = null) {',
                'function(target, preferredUrl = null, deviceProxy = null) {',
            ),
            _openDeviceMuxChannel: loadMethod(
                sessionsSrc,
                '_openDeviceMuxChannel(target, wireSid, deviceProxy = null, preferDirected = true) {',
                'function(target, wireSid, deviceProxy = null, preferDirected = true) {',
            ),
        };

        const target = { deviceId: 'dev1', wsUrl: 'wss://example/ws/device/dev1', nodeUrl: 'wss://example/n1/ws/device/dev1' };
        const ch1 = ctx._openDeviceMuxChannel(target, 'sess-1');
        const ch2 = ctx._openDeviceMuxChannel(target, 'sess-2');
        expect(physicalSockets).toHaveLength(1);

        const ch1Open = vi.fn();
        const ch2Open = vi.fn();
        const ch1Msg = vi.fn();
        const ch2Msg = vi.fn();
        ch1.onopen = ch1Open;
        ch2.onopen = ch2Open;
        ch1.onmessage = ch1Msg;
        ch2.onmessage = ch2Msg;

        // Physical socket opens once -> both logical channels open.
        physicalSockets[0].readyState = 1;
        physicalSockets[0].onopen();
        expect(ch1.readyState).toBe(1);
        expect(ch2.readyState).toBe(1);
        expect(ch1Open).toHaveBeenCalledOnce();
        expect(ch2Open).toHaveBeenCalledOnce();

        // Demux frames by header.sid.
        physicalSockets[0].onmessage({ data: encodeFakeFrame('sess-1') });
        physicalSockets[0].onmessage({ data: encodeFakeFrame('sess-2') });
        expect(ch1Msg).toHaveBeenCalledOnce();
        expect(ch2Msg).toHaveBeenCalledOnce();

        // MuxChannel supports addEventListener / removeEventListener (split_view switch path).
        const onceClose = vi.fn();
        ch1.addEventListener('close', onceClose, { once: true });

        // Closing one terminal channel must NOT close the shared physical socket,
        // and must emit an authenticated detach op if the catalog channel is ready.
        const mux = ctx._deviceMuxMap.get('dev1');
        mux.catalogAuthed = true;
        mux.catalogChannel = { readyState: 1 };
        ch1.close();
        await new Promise((r) => setTimeout(r, 0));
        expect(ch1.readyState).toBe(3);
        expect(ch2.readyState).toBe(1);
        expect(onceClose).toHaveBeenCalledOnce();
        expect(physicalSockets[0].close).not.toHaveBeenCalled();
        expect(ctx._sendFrame).toHaveBeenCalledOnce();
    });

    it('shows public STUN advice only inside affected reconnect panels and remembers dismissal per device', () => {
        vi.useFakeTimers();
        vi.stubGlobal('window', { __omtNewWebSocket: () => ({ close: vi.fn() }) });
        const dom = new JSDOM('<div class="overlay-panel"></div><div id="agent"></div><div id="other"></div>', { url: 'https://example.test' });
        vi.stubGlobal('document', dom.window.document);
        vi.stubGlobal('localStorage', dom.window.localStorage);
        const app = new (fragmentClass(sessionsSrc, readFileSync(resolve(__dirname, '../terminal.js'), 'utf-8')))();
        app._hasTauriHost = true;
        app.t = app._terminalT = key => key;
        app.showToast = vi.fn();
        app._Proto = { Header: { decode: () => ({ sid: 'term' }) } };
        const target = (id, ...urls) => app._deviceViewerTarget(id, [{
            id, name: 'Desk', direct_endpoint: { tailscale: { node_key: 'a'.repeat(64),
                derp_servers: urls.map(url => ({ url })) } },
        }]);
        const txt = 'txt://stun.ohmyterm.com';
        const desk = target('d', txt);
        const other = target('other', 'https://public.ohmyterm.cn/derp', 'https://public-us.ohmyterm.com');
        expect(other.publicStunOnly).toBe(true);
        expect(target('d', txt, 'https://self.example').publicStunOnly).toBeFalsy();
        expect(target('d', txt + '.example').publicStunOnly).toBeFalsy();
        app.terminals = { a: { deviceViewerTarget: desk }, b: { deviceViewerTarget: other } };
        const panel = document.querySelector('.overlay-panel');
        const agent = document.querySelector('#agent');
        const render = () => app._syncPublicStunHint(panel, 'a');
        const open = (device = desk, path = 'derp-relay') => {
            const mux = app._getOrCreateDeviceMux(device);
            mux.ws.transportPath = path;
            mux.attachChannel('term');
            mux.ws.onopen();
            return mux;
        };
        const drop = (device, path) => open(device, path).ws.onclose({ code: 1006 });
        drop();
        vi.advanceTimersByTime(91000);
        drop();
        drop(other);
        drop(desk, null);
        open().destroy();
        open().ws.onclose({ code: 1000 });
        app._getOrCreateDeviceMux(desk).ws.onclose({ code: 1006 });
        drop(desk, 'p2p-udp');
        expect(app.showToast).not.toHaveBeenCalled();
        render();
        expect(panel.childElementCount).toBe(0);
        const silent = open();
        silent.detectSilentSocket(0, new Error());
        silent.detectSilentSocket(0, new Error());
        render();
        expect(app.showToast).not.toHaveBeenCalled();
        const link = panel.querySelector('a');
        expect(link.href).toBe('https://ohmyterm.com/docs/omts.html#relay');
        app._openHelpExternalUrl = vi.fn(() => true);
        link.click();
        expect(app._openHelpExternalUrl).toHaveBeenCalledWith(link.href);
        vi.advanceTimersByTime(91000);
        render();
        expect(panel.childElementCount).toBe(0);
        drop();
        drop();
        const relay = open();
        vi.advanceTimersByTime(21000);
        relay.ws.onmessage({ data: encodeFakeFrame('term') });
        relay.ws.onclose({ code: 1006 });
        drop();
        drop();
        render();
        expect(panel.childElementCount).toBe(0);
        drop();
        app._syncPublicStunHint(agent, 'a');
        render();
        drop(other);
        drop(other);
        drop(other);
        const otherPanel = document.querySelector('#other');
        app._syncPublicStunHint(otherPanel, 'b');
        expect(document.querySelectorAll('.public-stun-hint')).toHaveLength(3);
        agent.querySelector('button').click();
        expect(panel.childElementCount + agent.childElementCount).toBe(0);
        expect(otherPanel.querySelector('button')).toBeTruthy();
        app._publicStunDrops.clear();
        drop();
        drop();
        drop();
        render();
        expect(panel.childElementCount).toBe(0);
        dom.window.close();
    });

    it('replaces only a silent return path without replaying terminal input', async () => {
        vi.useFakeTimers();
        const sockets = [];
        vi.stubGlobal('window', { __omtNewWebSocket: (...args) => {
            const ws = { send: vi.fn(), close: vi.fn(), pooled: args[6].sharedMux };
            sockets.push(ws);
            return ws;
        } });
        const app = new (fragmentClass(sessionsSrc))();
        app.t = key => key;
        app._shellInfo = { shared_device_mux: true };
        app._Proto = { MsgType: { TYPE_LIST_SESSIONS: 1 }, Header: { decode: () => ({ sid: 'term' }) } };
        app._markDeviceLive = vi.fn();
        app._ensureDeviceMuxCatalog = async () => ({});
        app._sendFrame = () => true;
        const target = { deviceId: 'd', wsUrl: 'ws://localhost/ws/device', derp: true };
        const mux = app._getOrCreateDeviceMux(target);
        const ch = mux.attachChannel('term');
        sockets[0].onopen();
        ch.send('input');
        const miss = async () => {
            const done = expect(app._exchangeDeviceCatalogMux(target, target.wsUrl, null))
                .rejects.toThrow('direct_device_timeout');
            await vi.advanceTimersByTimeAsync(6001);
            await done;
        };
        await miss();
        sockets[0].onmessage({ data: encodeFakeFrame('term') });
        await miss();
        expect(ch.readyState).toBe(1);
        await miss();
        expect(ch.readyState).toBe(3);
        expect(sockets[0].close).toHaveBeenCalledWith(4003, 'relay path recovery');
        const next = app._getOrCreateDeviceMux(target);
        expect(sockets.map(s => s.pooled)).toEqual([true, false]);
        sockets[1].onopen();
        expect(sockets[1].send).not.toHaveBeenCalled();
        next.destroy();
    });

    it('uses an independent link for a duplicate sid and never detaches the other viewer', async () => {
        const sockets = [];
        vi.stubGlobal('window', { __omtNewWebSocket: (...args) => {
            const ws = { send: vi.fn(), close: vi.fn(), pooled: args[6].sharedMux };
            if (ws.pooled) ws.claimSession = async sid => sid !== 'duplicate';
            sockets.push(ws);
            return ws;
        } });
        const app = {
            t: key => key,
            _shellInfo: { shared_device_mux: true },
            _deviceMuxKey: () => 'route',
            _getOrCreateDeviceMux: loadMethod(sessionsSrc,
                '_getOrCreateDeviceMux(target, preferredUrl = null, deviceProxy = null) {',
                'function(target, preferredUrl = null, deviceProxy = null) {'),
        };
        const mux = app._getOrCreateDeviceMux({ deviceId: 'd', wsUrl: 'ws://localhost/ws/device' });
        const a = mux.attachChannel('one');
        const b = mux.attachChannel('duplicate');
        mux.sendDetachFor = vi.fn();
        sockets[0].onopen();
        await Promise.resolve();
        expect(sockets.map(s => s.pooled)).toEqual([true, false]);
        sockets[1].onopen();
        a.send('a');
        b.send('b');
        expect(sockets[0].send.mock.calls).toEqual([['a', 'one']]);
        expect(sockets[1].send.mock.calls).toEqual([['b']]);
        b.close();
        expect(sockets[1].close).toHaveBeenCalledOnce();
        expect(mux.sendDetachFor).not.toHaveBeenCalled();
        expect(a.readyState).toBe(1);
        mux.destroy();
    });

    it('preserves TOFU rejection backoff across online/visibility recovery', async () => {
        vi.useFakeTimers();
        const dom = new JSDOM('<!DOCTYPE html><html><body><div id="terminalView" style="display:block"></div></body></html>', { url: 'https://omts.example/' });
        vi.stubGlobal('window', dom.window);
        vi.stubGlobal('document', dom.window.document);

        const ctx = {
            _deviceCatalogBackoff: new Map([['dev1', { failures: 2, nextAt: Date.now() + 30000 }]]),
            _deviceTofuRejectedUntil: new Map(),
            _markDeviceTofuRejected: loadMethod(sessionsSrc, '_markDeviceTofuRejected(deviceId, durationMs = 60000) {', 'function(deviceId, durationMs = 60000) {'),
            _clearDeviceTofuRejected: loadMethod(sessionsSrc, '_clearDeviceTofuRejected(deviceId) {', 'function(deviceId) {'),
            _isDeviceTofuRejected: loadMethod(sessionsSrc, '_isDeviceTofuRejected(deviceId) {', 'function(deviceId) {'),
            _expireAllDeviceMuxCatalogs: vi.fn(),
            _shortenIdleDeviceMuxes: vi.fn(),
            fetchDevices: vi.fn(async () => {}),
            fetchSessions: vi.fn(async () => {}),
            fetchAllDevices: vi.fn(async () => {}),
            _installNetworkRecoveryListeners: loadMethod(appSrc, '_installNetworkRecoveryListeners() {', 'function() {'),
        };
        ctx._markDeviceTofuRejected('dev1', 60000);
        ctx._installNetworkRecoveryListeners();
        dom.window.dispatchEvent(new dom.window.Event('online'));
        expect(ctx._deviceCatalogBackoff.size).toBe(0);
        expect(ctx._isDeviceTofuRejected('dev1')).toBe(true);
        ctx._clearDeviceTofuRejected('dev1');
        expect(ctx._isDeviceTofuRejected('dev1')).toBe(false);
    });

    it('recovers primary account automatically after offline startup when network returns', async () => {
        vi.useFakeTimers();
        const dom = new JSDOM('<!DOCTYPE html><html><body><div id="terminalView" style="display:block"></div></body></html>', { url: 'https://omts.example/' });
        vi.stubGlobal('window', dom.window);
        vi.stubGlobal('document', dom.window.document);
        vi.stubGlobal('location', dom.window.location);

        let onlineNow = false;
        const ctx = {
            _serverUrl: 'https://omts.example',
            _shellInfo: { workspace_first: true },
            _workspaceProfiles: [],
            _workspacePrimaryUnavailable: false,
            _workspacePrimaryOffline: false,
            _deviceCatalogBackoff: new Map([['dev1', { failures: 3, nextAt: Date.now() + 60000 }]]),
            _showStartupLoading: vi.fn(),
            showTerminal: vi.fn(),
            _syncWorkspaceAuth: vi.fn(),
            _updateWorkspaceAccountMenu: vi.fn(),
            _syncPrefsFromServer: vi.fn(),
            _expireAllDeviceMuxCatalogs: vi.fn(),
            fetchDevices: vi.fn(async () => {}),
            fetchSessions: vi.fn(async () => {}),
            fetchAllDevices: vi.fn(async () => {}),
            testAuth: vi.fn(async () => (onlineNow ? true : null)),
            _clearStartupAuthRetry: loadMethod(appSrc, '_clearStartupAuthRetry() {', 'function() {'),
            _scheduleStartupAuthRetry: loadMethod(appSrc, '_scheduleStartupAuthRetry() {', 'function() {'),
            _clearPrimaryAccountRecovery: loadMethod(appSrc, '_clearPrimaryAccountRecovery() {', 'function() {'),
            _schedulePrimaryAccountRecovery: loadMethod(appSrc, '_schedulePrimaryAccountRecovery() {', 'function() {'),
            _attemptPrimaryAccountRecovery: loadMethod(appSrc, 'async _attemptPrimaryAccountRecovery() {', 'async function() {'),
            _installNetworkRecoveryListeners: loadMethod(appSrc, '_installNetworkRecoveryListeners() {', 'function() {'),
            _verifyStartupAuth: loadMethod(appSrc, 'async _verifyStartupAuth() {', 'async function() {'),
        };

        await ctx._verifyStartupAuth();
        expect(ctx._workspacePrimaryUnavailable).toBe(true);
        expect(ctx._workspacePrimaryOffline).toBe(true);
        expect(ctx.showTerminal).toHaveBeenCalledOnce();

        // Network returns -> browser fires `online` -> account auto-recovers and refreshes!
        onlineNow = true;
        dom.window.dispatchEvent(new dom.window.Event('online'));
        await Promise.resolve();
        await Promise.resolve();
        await Promise.resolve();

        expect(ctx._workspacePrimaryOffline).toBe(false);
        expect(ctx._workspacePrimaryUnavailable).toBe(false);
        expect(ctx._deviceCatalogBackoff.size).toBe(0);
        expect(ctx.fetchDevices).not.toHaveBeenCalled();
        expect(ctx.fetchSessions).toHaveBeenCalled();
        expect(ctx.fetchAllDevices).toHaveBeenCalledOnce();
    });

    it('renders bootstrap TOFU modal with bottom Reject button and no reject radio option', async () => {
        const dom = new JSDOM('<!DOCTYPE html><html><body></body></html>', { url: 'https://tofu.test/' });
        vi.stubGlobal('window', dom.window);
        vi.stubGlobal('document', dom.window.document);
        dom.window.__omtTofu = tofuPrompt;
        dom.window.__omtTrustedDevices = {
            probeEphemeralStorage: async () => ({ persistent: true }),
            recordAcceptance: async () => {},
        };

        const showTofuModal = loadMethod(
            e2eSrc,
            '_showTofuModal(model, ctx) {',
            'function(model, ctx) {',
        );
        const ctx = {
            t: (k) => k,
            _escHtml: (s) => String(s ?? ''),
            _placeSessionDialog: (el) => document.body.appendChild(el),
            currentSessionId: 'sid-1',
        };
        const promise = showTofuModal.call(ctx, {
            bootstrap: true,
            deviceName: 'dedirock-122586636',
            hostname: '',
            newFp: 'SHA256:testfp',
            prevFp: null,
            skipAllowed: true,
            acceptEnabled: () => false,
        }, {
            sessionId: 'sid-1',
            onSubmitBootstrapCommit: async () => true,
            onSubmitSkipVerification: async () => true,
        });

        await new Promise((r) => setTimeout(r, 15));
        const overlay = document.querySelector('[data-dialog="tofu-ceremony"]');
        expect(overlay).toBeTruthy();
        expect(overlay.querySelector('#tofuRadioReject')).toBeNull();
        expect(overlay.querySelector('#tofuRadioCommit')).toBeTruthy();
        expect(overlay.querySelector('#tofuRadioSkip')).toBeTruthy();
        const rejectBtn = overlay.querySelector('#tofuRejectBtn');
        expect(rejectBtn).toBeTruthy();

        rejectBtn.click();
        expect(await promise).toBe(false);
        expect(document.querySelector('[data-dialog="tofu-ceremony"]')).toBeNull();
    });

    it('refreshes catalog cache timestamp at idle_catalog close and applies 180s quiet TTL for remote DERP devices', async () => {
        vi.useFakeTimers();
        const sockets = [];
        vi.stubGlobal('window', { __omtNewWebSocket: () => {
            const ws = { readyState: 1, send: vi.fn(), close: vi.fn() };
            sockets.push(ws);
            return ws;
        } });
        vi.stubGlobal('document', { hidden: false });
        const app = new (fragmentClass(sessionsSrc))();
        app.t = key => key;
        app._shellInfo = { shared_device_mux: true };
        const target = { deviceId: 'dev-derp', name: 'mbp-aniu', wsUrl: 'ws://localhost/ws/device', derp: true, lan: false };
        const mux = app._getOrCreateDeviceMux(target);
        sockets[0].onopen();
        const now = Date.now();
        const sampleSessions = [{ id: 's1', name: 'shell', created_ms: now, updated_ms: now }];
        mux.lastCatalogRaw = { sessions: sampleSessions, device_name: 'mbp-aniu' };
        mux.lastCatalogAt = now;
        app._deviceCatalogCache = new Map([['dev-derp', { target, sessions: sampleSessions, device_name: 'mbp-aniu', at: now }]]);
        mux.scheduleIdleClose();

        // Advance 60s so idle_catalog closes the catalog-only mux.
        await vi.advanceTimersByTimeAsync(60000);
        expect(mux.state).toBe('closed');

        // 70s after idle close (130s total): cache was refreshed at idle_catalog close and honors 180s quiet TTL for remote DERP.
        await vi.advanceTimersByTimeAsync(70000);
        const fresh = app._getFreshMuxCatalog(target);
        expect(fresh).not.toBeNull();
        expect(fresh).toHaveLength(1);

        // After 180s from idle close: cache expires normally.
        await vi.advanceTimersByTimeAsync(111000);
        expect(app._getFreshMuxCatalog(target)).toBeNull();
    });
});
