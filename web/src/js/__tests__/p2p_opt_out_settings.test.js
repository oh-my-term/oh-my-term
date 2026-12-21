// P2P opt-out (#208 §5): the settings block (master toggle + per-device
// rows) drives the REAL pref accessors extracted from terminal.js, and the
// terminal gating points consult them on init / grant-query / grant-arrival.

import { describe, it, expect, beforeEach, vi } from 'vitest';
import { readFileSync } from 'fs';
import { dirname, join } from 'path';
import { fileURLToPath } from 'url';
import { JSDOM } from 'jsdom';

const __dirname = dirname(fileURLToPath(import.meta.url));
const settingsSrc = readFileSync(join(__dirname, '..', 'settings.js'), 'utf-8');
const utilsSrc = readFileSync(join(__dirname, '..', 'utils.js'), 'utf-8');
const termSrc = readFileSync(join(__dirname, '..', 'terminal.js'), 'utf-8');

/** Pull a real method out of terminal.js source (the class is assembled by
 * concatenation, so method-level extraction is how tests reuse behavior). */
function method(src, signature) {
    const start = src.indexOf(signature);
    expect(start, signature).toBeGreaterThan(-1);
    const brace = src.indexOf('{', start);
    let depth = 0;
    for (let i = brace; i < src.length; i++) {
        if (src[i] === '{') depth++;
        if (src[i] === '}') depth--;
        if (depth === 0) return src.slice(start, i + 1);
    }
    throw new Error('method not closed: ' + signature);
}

function makeApp() {
    const src = `
        class SettingsApp {
            constructor() {
                this.devices = null;
                this.terminals = {};
                this.sessions = [];
                this._p2p = null;
                this.api = vi.fn();
                // The real methods live in terminal.js; these two are stubbed
                // here and overridden with vi.fn() where asserted.
                this._initP2p = () => {};
                this._maybeQueryP2pGrant = () => {};
                // F15 (issue #15): _applyP2pPrefChange now cancels the
                // pending late-init retry timer — stub the sibling method.
                this._cancelP2pInitRetry = () => {};
            }
            t(key) { return key; }
            tHtml(key) { return key; }
            ${utilsSrc}
            ${method(termSrc, 'getP2pDisabled() {')}
            ${method(termSrc, 'setP2pDisabled(off) {')}
            ${method(termSrc, 'getP2pDisabledDevices() {')}
            ${method(termSrc, 'setP2pDeviceDisabled(deviceId, off) {')}
            ${method(termSrc, '_p2pAllowedForSession(sessionId) {')}
            ${method(termSrc, '_p2pAllowedForDerpDevice(deviceId) {')}
            ${method(termSrc, '_reconcileDerpMuxP2pPolicy() {')}
            ${method(termSrc, '_applyP2pPrefChange() {')}
            ${settingsSrc}
        }
        return new SettingsApp();
    `;
    return new Function('vi', src)(vi);
}

let dom;

beforeEach(() => {
    dom = new JSDOM('<!doctype html><html><body><div id="settingsContent"></div></body></html>', {
        url: 'https://example.test/',
    });
    globalThis.window = dom.window;
    globalThis.document = dom.window.document;
    globalThis.localStorage = dom.window.localStorage;
    window.localStorage.clear();
});

describe('P2P opt-out settings block', () => {
    it('master checkbox reflects the stored pref and toggling persists it', async () => {
        const app = makeApp();
        app._loadTotpStatus = vi.fn();
        await app._renderSecuritySettings(document.getElementById('settingsContent'));

        const master = document.getElementById('settP2pMaster');
        expect(master.checked).toBe(true); // default: P2P on

        master.checked = false;
        master.dispatchEvent(new dom.window.Event('change', { bubbles: true }));
        expect(localStorage.getItem('omt_p2p_disabled')).toBe('1');

        master.checked = true;
        master.dispatchEvent(new dom.window.Event('change', { bubbles: true }));
        expect(localStorage.getItem('omt_p2p_disabled')).toBe(null);
    });

    it('the block is master-toggle only: per-device switches moved to the device settings modal', async () => {
        const app = makeApp();
        app._loadTotpStatus = vi.fn();
        await app._renderSecuritySettings(document.getElementById('settingsContent'));

        // The per-device rows (#settP2pDevices / _renderP2pDeviceRows) are
        // gone from settings — the per-device switch lives in the Devices
        // tab's per-device settings modal (devices.js showDeviceSettingsModal).
        expect(document.getElementById('settP2pMaster')).toBeTruthy();
        expect(document.getElementById('settP2pDevices')).toBeNull();
        expect(settingsSrc).not.toContain('_renderP2pDeviceRows');
        expect(settingsSrc).not.toContain('settP2pDevices');
    });
});

describe('P2P opt-out pref semantics (terminal.js accessors)', () => {
    it('_p2pAllowedForSession: master off forbids everything; per-device off only that device', () => {
        const app = makeApp();
        app.sessions = [
            { id: 's-1', device_id: 'dev-a' },
            { id: 's-2', device_id: 'dev-b' },
        ];
        expect(app._p2pAllowedForSession('s-1')).toBe(true);
        app.setP2pDisabled(true);
        expect(app._p2pAllowedForSession('s-1')).toBe(false);
        app.setP2pDisabled(false);
        app.setP2pDeviceDisabled('dev-a', true);
        expect(app._p2pAllowedForSession('s-1')).toBe(false);
        expect(app._p2pAllowedForSession('s-2')).toBe(true);
        // A session with no known device is not blocked by the per-device set.
        expect(app._p2pAllowedForSession('s-unknown')).toBe(true);
    });

    it('_p2pAllowedForSession: 生效代理 ≠none 的设备禁直连（#3 §0a-4——UDP 数据面无代理路径，会绕穿出口策略）', () => {
        const app = makeApp();
        app.sessions = [
            { id: 's-1', device_id: 'dev-a' },
            { id: 's-2', device_id: 'dev-b' },
        ];
        // 无策略模块（老壳未升级 / 纯浏览器）→ gate 不变
        expect(app._p2pAllowedForSession('s-1')).toBe(true);
        window.__omtProxyPolicy = {
            deviceProxyForcesRelay: (deviceId) => deviceId === 'dev-a',
        };
        expect(app._p2pAllowedForSession('s-1')).toBe(false);
        expect(app._p2pAllowedForSession('s-2')).toBe(true); // none 档不受影响
        delete window.__omtProxyPolicy;
    });

    it('_applyP2pPrefChange tears the client down on master-off and closes disabled devices on per-device-off', () => {
        const app = makeApp();
        app.sessions = [{ id: 's-1', device_id: 'dev-a' }];
        app.terminals = { 's-1': { e2eReady: true } };
        const closed = [];
        app._p2p = {
            closeAll: vi.fn(),
            close: (sid) => closed.push(sid),
        };
        app._initP2p = vi.fn();
        app._maybeQueryP2pGrant = vi.fn();

        const p2pMock = app._p2p;
        app.setP2pDisabled(true);
        expect(p2pMock.closeAll).toHaveBeenCalled();
        expect(app._p2p).toBe(null);

        app.setP2pDisabled(false);
        expect(app._initP2p).toHaveBeenCalled();
        expect(app._maybeQueryP2pGrant).toHaveBeenCalledWith('s-1');

        app._p2p = { close: (sid) => closed.push(sid), closeAll: vi.fn() };
        app.setP2pDeviceDisabled('dev-a', true);
        expect(closed).toEqual(['s-1']);
    });

    it('_reconcileDerpMuxP2pPolicy tears down live Tailscale DERP muxes in _deviceMuxMap on policy change', () => {
        const app = makeApp();
        const derpMux = {
            deviceId: 'local_ts~dev1',
            target: { derp: true },
            _p2pEnabled: true,
            destroy: vi.fn(),
        };
        const directMux = {
            deviceId: 'local_ip~dev2',
            target: { derp: false },
            _p2pEnabled: undefined,
            destroy: vi.fn(),
        };
        app._deviceMuxMap = new Map([
            ['local_ts~dev1', derpMux],
            ['local_ip~dev2', directMux],
        ]);

        // Disabling P2P globally must tear down the live DERP mux so it reconnects relay-only.
        app.setP2pDisabled(true);
        expect(derpMux.destroy).toHaveBeenCalledTimes(1);
        expect(directMux.destroy).not.toHaveBeenCalled();

        // Simulate reconnected relay-only mux, then re-enable P2P -> tears down to reconnect with P2P.
        derpMux._p2pEnabled = false;
        app.setP2pDisabled(false);
        expect(derpMux.destroy).toHaveBeenCalledTimes(2);

        // Simulate P2P-enabled mux, then per-device disable -> tears down that device's DERP mux.
        derpMux._p2pEnabled = true;
        app.setP2pDeviceDisabled('local_ts~dev1', true);
        expect(derpMux.destroy).toHaveBeenCalledTimes(3);
    });
});
