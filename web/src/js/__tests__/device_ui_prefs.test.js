// device_ui user-pref store: normalization, server sync (debounced PUT with
// the pending-marker protocol), and deletion cleanup. Grouping/ordering live
// in ONE client-owned JSON document — the same contract as
// session_order/group_order. DISPLAY-ONLY: p2pOff left the document (it is a
// channel-security override, local-only now — see the P2P describe block).

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { readSource } from './helpers/source.js';
import { JSDOM } from 'jsdom';

const devicesSrc = readSource('js/devices.js');
const termSrc = readSource('js/terminal.js');
const sessionsSrc = readSource('js/sessions.js');

function method(src, signature) {
    const start = src.indexOf(signature);
    expect(start, signature).toBeGreaterThan(-1);
    // Past the signature: a default like (opts = {}) carries braces that
    // are not the method body.
    const brace = src.indexOf('{', start + signature.length - 1);
    let depth = 0;
    for (let i = brace; i < src.length; i++) {
        if (src[i] === '{') depth++;
        if (src[i] === '}') depth--;
        if (depth === 0) return src.slice(start, i + 1);
    }
    throw new Error('method not closed: ' + signature);
}

function loadApp() {
    const harnessSrc = `
        class Harness {
            constructor() {
                this.allDevices = [];
                this.sessions = [];
                this._prefSyncTimers = {};
            }
            escHtml(s) { return String(s); }
            escAttr(s) { return String(s); }
            _errorCodeLine(nameOrCode, message) { return message; } // degraded stub; the real helper is covered by error_codes.test.js
            api = vi.fn(async () => ({ ok: true }));
            showMessage = vi.fn(async () => {});
            showConfirm = vi.fn(async () => true);
            ${method(termSrc, 'getP2pDisabledDevices() {')}
            ${method(termSrc, 'setP2pDeviceDisabled(deviceId, off) {')}
            _applyP2pPrefChange() {}
            ${devicesSrc}
        }
        return new Harness();
    `;
    return new Function('vi', harnessSrc)(vi);
}

let dom;

beforeEach(() => {
    dom = new JSDOM('<!doctype html><html><body><div id="deviceList"></div></body></html>', {
        url: 'https://example.test/',
    });
    globalThis.window = dom.window;
    globalThis.document = dom.window.document;
    globalThis.localStorage = dom.window.localStorage;
    window.localStorage.clear();
});

afterEach(() => {
    vi.useRealTimers();
});

describe('device_ui pref normalization', () => {
    it('defaults missing/garbage documents to the v1 shape', () => {
        const app = loadApp();
        expect(app._deviceUiPrefs()).toEqual({
            deviceOrder: [], deviceGroups: {}, groupOrder: [], collapsed: [],
        });
        app._deviceUi = null;
        localStorage.setItem('terminalDeviceUi', '{not json');
        expect(app._deviceUiPrefs()).toEqual({
            deviceOrder: [], deviceGroups: {}, groupOrder: [], collapsed: [],
        });
    });

    it('drops non-string entries and dedupes arrays', () => {
        const app = loadApp();
        const normalized = app._normalizeDeviceUi({
            deviceOrder: ['a', 'a', 3, null, 'b'],
            deviceGroups: { a: 'work', b: 42 },
            groupOrder: ['work', 'work'],
            collapsed: ['x'],
            p2pOff: ['a'],
        });
        expect(normalized.deviceOrder).toEqual(['a', 'b']);
        expect(normalized.deviceGroups).toEqual({ a: 'work' });
        expect(normalized.groupOrder).toEqual(['work']);
        expect(normalized.collapsed).toEqual(['x']);
        // SECURITY: p2pOff is dropped by normalization so a stale roamed
        // copy cannot re-enter the synced document through a save.
        expect(normalized).not.toHaveProperty('p2pOff');
        expect(localStorage.getItem('omt_pref_sync_pending_device_ui')).toBeNull();
    });
});

describe('device_ui pref sync', () => {
    it('caches locally and PUTs the whole document as one string value', async () => {
        vi.useFakeTimers();
        const app = loadApp();
        app._updateDeviceUiPrefs({ groupOrder: ['work'] });

        expect(JSON.parse(localStorage.getItem('terminalDeviceUi')).groupOrder).toEqual(['work']);
        expect(localStorage.getItem('omt_pref_sync_pending_device_ui')).not.toBeNull();

        await vi.advanceTimersByTimeAsync(900);
        expect(app.api).toHaveBeenCalledWith('PUT', '/api/v1/user/prefs/device_ui', {
            value: expect.stringContaining('"groupOrder":["work"]'),
        });
        // Compare-and-delete: success clears the pending marker.
        expect(localStorage.getItem('omt_pref_sync_pending_device_ui')).toBeNull();
    });

    it('a seeded server device_ui never carries p2pOff into the cache (audit round-3 #4)', async () => {
        const syncSrc = method(sessionsSrc, 'async _syncPrefsFromServer(opts = {}) {')
            .replace('async _syncPrefsFromServer(opts = {}) {', 'async function() {');
        // eslint-disable-next-line no-new-func
        const sync = new Function(`return (${syncSrc});`)();
        localStorage.setItem('terminalDeviceUi', JSON.stringify({
            deviceOrder: [], deviceGroups: {}, groupOrder: [], collapsed: [], p2pOff: ['mine'],
        }));
        const app = {
            _prefsSyncLoaded: false,
            api: vi.fn().mockResolvedValue({
                prefs: {
                    // A compromised omts plants disables (or an EMPTY list to
                    // make the migration lose the user's real disables).
                    device_ui: JSON.stringify({
                        deviceOrder: ['x'], deviceGroups: {}, groupOrder: [], collapsed: [], p2pOff: ['planted'],
                    }),
                },
            }),
            renderSessionList: vi.fn(),
            renderDeviceList: vi.fn(),
            _syncUserPref: vi.fn(),
            _syncDeviceUiPref: vi.fn(),
        };
        await sync.call(app);
        const cache = JSON.parse(localStorage.getItem('terminalDeviceUi'));
        expect(cache).not.toHaveProperty('p2pOff');
        expect(cache.deviceOrder).toEqual(['x']);
    });

    it('keeps the pending marker when the PUT resolves undefined (401 → login)', async () => {
        vi.useFakeTimers();
        const app = loadApp();
        app.api = vi.fn(async () => undefined);
        app._updateDeviceUiPrefs({ collapsed: ['work'] });

        await vi.advanceTimersByTimeAsync(900);
        expect(localStorage.getItem('omt_pref_sync_pending_device_ui')).not.toBeNull();
        // The next successful sync (after re-login) sends the same payload.
        app.api = vi.fn(async () => ({ ok: true }));
        app._syncDeviceUiPref();
        await vi.advanceTimersByTimeAsync(900);
        expect(app.api).toHaveBeenCalled();
        expect(localStorage.getItem('omt_pref_sync_pending_device_ui')).toBeNull();
    });

    it('skips the PUT when the value exceeds the server-side 64KiB budget', async () => {
        vi.useFakeTimers();
        const app = loadApp();
        app._updateDeviceUiPrefs({ deviceOrder: ['x'.repeat(70000)] });
        await vi.advanceTimersByTimeAsync(900);
        expect(app.api).not.toHaveBeenCalled();
    });

    it('measures the budget in UTF-8 bytes, not JS chars (CJK survives)', async () => {
        vi.useFakeTimers();
        const app = loadApp();
        // ~30k JS chars but ~90k UTF-8 bytes: the old char-count check let
        // this through and the server 413'd every PUT forever after.
        const groups = {};
        for (let i = 0; i < 400; i++) groups['dev-' + i] = '组' + '名'.repeat(60);
        expect(JSON.stringify({ deviceGroups: groups }).length).toBeLessThan(60000);
        app._updateDeviceUiPrefs({ deviceGroups: groups });
        await vi.advanceTimersByTimeAsync(900);
        expect(app.api).not.toHaveBeenCalled();
    });

    it('retries a pending marker on a cold start before the pref is ever read', async () => {
        vi.useFakeTimers();
        const app = loadApp();
        // Last session's PUT failed: the marker survived. The localStorage
        // cache holds the same document — _updateDeviceUiPrefs writes both.
        localStorage.setItem('terminalDeviceUi', JSON.stringify({ groupOrder: ['work'] }));
        localStorage.setItem('omt_pref_sync_pending_device_ui', JSON.stringify({ groupOrder: ['work'] }));
        app._syncDeviceUiPref();
        await vi.advanceTimersByTimeAsync(900);
        expect(app.api).toHaveBeenCalledWith('PUT', '/api/v1/user/prefs/device_ui', {
            value: expect.stringContaining('"groupOrder":["work"]'),
        });
    });

    it('a second edit inside the debounce window replaces the pending payload', async () => {
        vi.useFakeTimers();
        const app = loadApp();
        app._updateDeviceUiPrefs({ groupOrder: ['a'] });
        app._updateDeviceUiPrefs({ groupOrder: ['b'] });
        await vi.advanceTimersByTimeAsync(900);
        // Exactly one PUT carrying the LATEST edit (the old marker must not
        // shadow it — that used to resurrect settings the user deleted).
        expect(app.api).toHaveBeenCalledTimes(1);
        expect(app.api).toHaveBeenCalledWith('PUT', '/api/v1/user/prefs/device_ui', {
            value: expect.stringContaining('"groupOrder":["b"]'),
        });
    });
});

describe('per-device P2P off-set (local-only)', () => {
    it('migrates the legacy CSV and the roamed device_ui copy into the local store once', () => {
        const app = loadApp();
        localStorage.setItem('omt_p2p_off_devices', 'dev-legacy,dev-both');
        localStorage.setItem('terminalDeviceUi', JSON.stringify({
            deviceOrder: [], deviceGroups: {}, groupOrder: [], collapsed: [], p2pOff: ['dev-roamed'],
        }));

        expect(app.getP2pDisabledDevices().has('dev-legacy')).toBe(true);
        expect(app.getP2pDisabledDevices().has('dev-both')).toBe(true);
        expect(app.getP2pDisabledDevices().has('dev-roamed')).toBe(true);
        // Absorbed into ONE local JSON array; the migration flag is set.
        expect(JSON.parse(localStorage.getItem('omt_p2p_off_devices'))).toEqual(
            ['dev-both', 'dev-legacy', 'dev-roamed']);
        expect(localStorage.getItem('omt_p2p_roam_migrated')).toBe('1');

        // After migration a planted roamed copy is dead weight: a fresh
        // device_ui document (e.g. a compromised omts re-seeding p2pOff)
        // cannot alter the off-set.
        localStorage.setItem('terminalDeviceUi', JSON.stringify({
            deviceOrder: [], deviceGroups: {}, groupOrder: [], collapsed: [], p2pOff: ['dev-injected'],
        }));
        expect(app.getP2pDisabledDevices().has('dev-injected')).toBe(false);
    });

    it('toggles write the local JSON array only — no device_ui, no server traffic', () => {
        vi.useFakeTimers();
        const app = loadApp();
        app.setP2pDeviceDisabled('dev-a', true);
        expect(JSON.parse(localStorage.getItem('omt_p2p_off_devices'))).toEqual(['dev-a']);
        app.setP2pDeviceDisabled('dev-a', false);
        expect(JSON.parse(localStorage.getItem('omt_p2p_off_devices'))).toEqual([]);
        // The roaming document and the sync channel stay untouched.
        expect(localStorage.getItem('terminalDeviceUi')).toBeNull();
        expect(localStorage.getItem('omt_pref_sync_pending_device_ui')).toBeNull();
        expect(app.api).not.toHaveBeenCalled();
    });

    it('writing the off-set triggers the live-session reconcile', () => {
        const app = loadApp();
        const reconcile = vi.spyOn(app, '_applyP2pPrefChange').mockImplementation(() => {});
        app.setP2pDeviceDisabled('dev-a', true);
        expect(reconcile).toHaveBeenCalled();
    });
});

describe('device deletion cleans the synced prefs', () => {
    it('deleting a device purges its group/order entries and its local p2p-off flag', async () => {
        const app = loadApp();
        app._updateDeviceUiPrefs({
            deviceGroups: { 'dev-1': 'work', 'dev-2': '' },
            deviceOrder: ['dev-1', 'dev-2'],
        });
        app.setP2pDeviceDisabled('dev-1', true);
        app.allDevices = [
            { id: 'dev-1', name: 'one', status: 'active' },
            { id: 'dev-2', name: 'two', status: 'active' },
        ];
        app.api = vi.fn(async () => ({}));
        app.showTypeToConfirm = vi.fn(async () => true);
        app.fetchAllDevices = vi.fn(async () => {});

        await app.deleteDevice('dev-1', 'one');

        const ui = app._deviceUiPrefs();
        expect(ui.deviceGroups).toEqual({ 'dev-2': '' });
        expect(ui.deviceOrder).toEqual(['dev-2']);
        // The off-set is local now; the deleted id must not linger in it.
        expect(app.getP2pDisabledDevices().has('dev-1')).toBe(false);
        expect(JSON.parse(localStorage.getItem('omt_p2p_off_devices'))).toEqual([]);
    });

    it('canceling the type-to-confirm leaves the device untouched', async () => {
        const app = loadApp();
        app.api = vi.fn(async () => ({}));
        app.showTypeToConfirm = vi.fn(async () => false);
        app.fetchAllDevices = vi.fn(async () => {});

        await app.deleteDevice('dev-1', 'one');

        expect(app.api).not.toHaveBeenCalled();
        expect(app.fetchAllDevices).not.toHaveBeenCalled();
    });
});
