import { beforeEach, describe, expect, it, vi } from 'vitest';
import { readSource } from './helpers/source.js';
import { JSDOM } from 'jsdom';

const adminHtml = readSource('admin.html');

function buildApp({ url = 'http://localhost/admin.html' } = {}) {
    const dom = new JSDOM('<!DOCTYPE html><html><body></body></html>', { url });
    const { window } = dom;

    global.document = window.document;
    global.window = window;
    global.localStorage = window.localStorage;
    global.location = window.location;
    global.history = window.history;

    const classMatch = adminHtml.match(/class AdminApp \{[\s\S]*?\n\}\n\nconst adminApp = new AdminApp\(\);/);
    if (!classMatch) throw new Error('Failed to extract AdminApp from admin.html');

    global.adminI18n = { t: (key) => key, tHtml: (key) => key, apply: () => {} };
    global.OMT_PREFIX = '';
    global.omtPath = (path) => path;
    global.fetch = vi.fn();
    window.confirm = vi.fn(() => true);

    const factory = new Function(`${classMatch[0]}\nreturn new AdminApp();`);
    const app = factory();
    app.toast = vi.fn();
    app.switchTab = vi.fn();
    return { app, window };
}

function settingsResponse(overrides = {}) {
    return {
        open_registration: false,
        p2p_relay_enabled: true,
        file_transfer_relay_bps: 1048576,
        ...overrides,
    };
}

async function mountSettings(app, overrides) {
    app.api = vi.fn().mockImplementation((_method, path) => {
        if (path === '/api/v1/admin/settings') return Promise.resolve(settingsResponse(overrides));
        return Promise.resolve({});
    });
    const el = document.body.appendChild(document.createElement('div'));
    await app.renderSettings(el);
    return el;
}

describe('admin file-transfer relay limits', () => {
    beforeEach(() => {
        vi.restoreAllMocks();
    });

    it('renders the global bandwidth field in KB/s by default', async () => {
        const { app } = buildApp();
        await mountSettings(app, { file_transfer_relay_bps: 524288 });
        expect(document.getElementById('settFtRelayBps').value).toBe('512');
        expect(document.getElementById('settFtRelayBpsUnit').value).toBe('kb');
    });

    it('round-trips MB/s values and 0 = unlimited', async () => {
        const { app } = buildApp();
        await mountSettings(app, { file_transfer_relay_bps: 2097152 });
        expect(document.getElementById('settFtRelayBps').value).toBe('2');
        expect(document.getElementById('settFtRelayBpsUnit').value).toBe('mb');
        expect(app._ftValueToBps('2', 'mb')).toBe(2097152);
        expect(app._ftValueToBps('0', 'kb')).toBe(0);
        expect(app._ftValueToBps('-1', 'kb')).toBeNaN();
        expect(app._ftValueToBps('1000000000', 'kb')).toBeNaN(); // past the 1 TB/s ceiling
        expect(app._ftHumanBps(0)).toBe('ft_unlimited');
        expect(app._ftHumanBps(2097152)).toBe('2 MB/s');
        expect(app._ftHumanBps(65536)).toBe('64 KB/s');
    });

    it('saves the bandwidth field alongside the other settings', async () => {
        const { app } = buildApp();
        await mountSettings(app, {});
        document.getElementById('settFtRelayBps').value = '128';
        document.getElementById('settFtRelayBpsUnit').value = 'kb';
        document.getElementById('settOpenReg').checked = true;
        await app.saveSettings();
        const put = app.api.mock.calls.find(([m]) => m === 'PUT');
        expect(put).toBeTruthy();
        expect(put[1]).toBe('/api/v1/admin/settings');
        expect(put[2].file_transfer_relay_bps).toBe(131072);
    });

    it('rejects a non-numeric bandwidth entry client-side without calling the API', async () => {
        const { app } = buildApp();
        await mountSettings(app, {});
        document.getElementById('settFtRelayBps').value = '-4';
        document.getElementById('settOpenReg').checked = true;
        await app.saveSettings();
        const put = app.api.mock.calls.find(([m]) => m === 'PUT');
        expect(put).toBeUndefined();
    });

    it('opens the per-user dialog with the row state and maps it to policies', async () => {
        const { app } = buildApp();
        app.api = vi.fn().mockResolvedValue(settingsResponse({ file_transfer_relay_bps: 1048576 }));
        await app.showUserConfigDialog('u-1', 'alice', 'custom', 262144, false, true);
        expect(document.getElementById('ftAllowRelay').checked).toBe(true);
        expect(document.querySelector('input[name="ftBandwidth"]:checked').value).toBe('custom');
        expect(document.getElementById('ftCustomBps').value).toBe('256');
        document.getElementById('userConfigModal').remove();

        await app.showUserConfigDialog('u-1', 'alice', 'deny', 0, false, true);
        expect(document.getElementById('ftAllowRelay').checked).toBe(false);
        expect(document.getElementById('ftBandwidthField').hidden).toBe(true);
        document.getElementById('userConfigModal').remove();

        await app.showUserConfigDialog('u-1', 'alice', 'global', 0, false, true);
        expect(document.querySelector('input[name="ftBandwidth"]:checked').value).toBe('global');
        document.getElementById('userConfigModal').remove();
    });

    it('renders the P2P relay toggle only when the server exposes the field', async () => {
        const { app } = buildApp();
        app.api = vi.fn().mockResolvedValue(settingsResponse({}));

        // Server carries p2p_relay_deny: the toggle mirrors it (deny => off).
        await app.showUserConfigDialog('u-1', 'alice', 'global', 0, true, true);
        expect(document.getElementById('ucP2pRelay')).toBeTruthy();
        expect(document.getElementById('ucP2pRelay').checked).toBe(false);
        document.getElementById('userConfigModal').remove();

        await app.showUserConfigDialog('u-1', 'alice', 'global', 0, false, true);
        expect(document.getElementById('ucP2pRelay').checked).toBe(true);
        document.getElementById('userConfigModal').remove();

        // Older omts (no p2p_relay_deny on user rows): no editable toggle.
        await app.showUserConfigDialog('u-1', 'alice', 'global', 0, false, false);
        expect(document.getElementById('ucP2pRelay')).toBeNull();
        expect(document.getElementById('userConfigModal').textContent).toContain('uc_p2p_unsupported');
        document.getElementById('userConfigModal').remove();
    });

    it('save maps checkbox+radio to the server policy and sends bps only for custom', async () => {
        const { app, window } = buildApp();
        await app.showUserConfigDialog('u-1', 'alice', 'global', 0, false, true);
        app.api = vi.fn().mockResolvedValue({});
        app.switchTab = vi.fn();

        document.querySelector('input[name="ftBandwidth"][value="unlimited"]').checked = true;
        document.querySelector('input[name="ftBandwidth"][value="unlimited"]').dispatchEvent(new window.Event('change', { bubbles: true }));
        await app.saveUserConfig('u-1'); // success removes the modal itself
        expect(app.api.mock.calls[0]).toEqual(['PUT', '/api/v1/admin/users/u-1/file-transfer', { policy: 'unlimited' }]);

        await app.showUserConfigDialog('u-1', 'bob', 'global', 0, false, true);
        app.api = vi.fn().mockResolvedValue({});
        document.getElementById('ftCustomBps').value = '2';
        document.getElementById('ftCustomUnit').value = 'mb';
        document.querySelector('input[name="ftBandwidth"][value="custom"]').checked = true;
        document.querySelector('input[name="ftBandwidth"][value="custom"]').dispatchEvent(new window.Event('change', { bubbles: true }));
        await app.saveUserConfig('u-1');
        expect(app.api.mock.calls[0][2]).toEqual({ policy: 'custom', bps: 2097152 });

        // Checkbox off => deny, no bps.
        await app.showUserConfigDialog('u-1', 'carol', 'unlimited', 0, false, true);
        app.api = vi.fn().mockResolvedValue({});
        document.getElementById('ftAllowRelay').checked = false;
        await app.saveUserConfig('u-1');
        expect(app.api.mock.calls[0][2]).toEqual({ policy: 'deny' });
    });

    it('save also PUTs the P2P relay toggle to its own endpoint', async () => {
        const { app } = buildApp();
        await app.showUserConfigDialog('u-1', 'alice', 'global', 0, true, true);
        const put = vi.fn().mockResolvedValue({});
        app.api = put;
        app.switchTab = vi.fn();

        document.getElementById('ucP2pRelay').checked = false;
        await app.saveUserConfig('u-1');
        expect(put).toHaveBeenCalledTimes(2);
        expect(put.mock.calls[0]).toEqual(['PUT', '/api/v1/admin/users/u-1/file-transfer', { policy: 'global' }]);
        expect(put.mock.calls[1]).toEqual(['PUT', '/api/v1/admin/users/u-1/p2p-relay', { enabled: false }]);
        // Success closes the modal.
        expect(document.getElementById('userConfigModal')).toBeNull();
    });

    it('a failed P2P PUT keeps the dialog open and names the partial success', async () => {
        const { app } = buildApp();
        await app.showUserConfigDialog('u-1', 'alice', 'global', 0, false, true);
        const put = vi.fn()
            .mockResolvedValueOnce({}) // file-transfer lands
            .mockRejectedValueOnce(new Error('boom')); // p2p-relay fails
        app.api = put;
        app.switchTab = vi.fn();
        // The shared i18n stub is key-only; pin errorText so the assertion
        // can see the underlying failure text riding the {error} param.
        app.errorText = () => 'boom';
        app.t = (key, params) => key + ':' + ((params && params.error) || '');

        await app.saveUserConfig('u-1');
        expect(put).toHaveBeenCalledTimes(2);
        const err = document.getElementById('ftRelayError');
        expect(err.style.display).toBe('block');
        expect(err.textContent).toContain('uc_p2p_partial');
        expect(err.textContent).toContain('boom');
        // The dialog stays open so the admin sees the partial failure.
        expect(document.getElementById('userConfigModal')).toBeTruthy();
        document.getElementById('userConfigModal').remove();
    });

    it('a save in flight never picks up values from a re-opened dialog (id + checkbox snapshotted)', async () => {
        const { app } = buildApp();
        // Alice: allowed. Her file-transfer PUT hangs until we release it.
        let releaseAlicePut;
        const aliceGate = new Promise((res) => { releaseAlicePut = res; });
        const put = vi.fn((_m, path) => {
            if (path === '/api/v1/admin/users/alice-id/file-transfer') return aliceGate;
            return Promise.resolve({});
        });
        app.api = put;
        app.switchTab = vi.fn();

        await app.showUserConfigDialog('alice-id', 'alice', 'global', 0, false, true);
        const saving = app.saveUserConfig('alice-id'); // hangs on PUT 1

        // Mid-flight: close Alice's dialog, open Bob's (denied) and let it render.
        document.getElementById('userConfigModal').remove();
        await app.showUserConfigDialog('bob-id', 'bob', 'global', 0, true, true);
        expect(document.getElementById('ucP2pRelay').checked).toBe(false);
        // The reopened dialog mirrors the busy state: its save button is
        // disabled so a click cannot be silently dropped by the mutex.
        expect(document.querySelector('[data-act="admin-user-config-save"]').disabled).toBe(true);

        releaseAlicePut();
        await saving;
        await Promise.resolve();

        const p2pCalls = put.mock.calls.filter(([m, p]) => p.endsWith('/p2p-relay'));
        expect(p2pCalls).toEqual([['PUT', '/api/v1/admin/users/alice-id/p2p-relay', { enabled: true }]]);
        // Bob's dialog must survive Alice's completion (modal snapshot).
        expect(document.getElementById('userConfigModal')).toBeTruthy();
        expect(document.getElementById('ucP2pRelay').checked).toBe(false);
        // …and its save button is live again once the mutex releases.
        expect(document.querySelector('[data-act="admin-user-config-save"]').disabled).toBe(false);
        document.getElementById('userConfigModal').remove();
    });

    it('an in-flight save mutexes out a second save of the same dialog (stale snapshot must not write last)', async () => {
        const { app } = buildApp();
        let releaseFirstPut;
        const gate = new Promise((res) => { releaseFirstPut = res; });
        let firstFtSeen = false;
        const put = vi.fn((_m, path) => {
            if (path === '/api/v1/admin/users/u-1/file-transfer' && !firstFtSeen) {
                firstFtSeen = true;
                return gate;
            }
            return Promise.resolve({});
        });
        app.api = put;
        app.switchTab = vi.fn();

        await app.showUserConfigDialog('u-1', 'alice', 'global', 0, false, true);
        const saving1 = app.saveUserConfig('u-1'); // "allow", hangs on PUT 1
        await Promise.resolve();

        // The save button is disabled while the save is in flight…
        const saveBtn = document.querySelector('[data-act="admin-user-config-save"]');
        expect(saveBtn.disabled).toBe(true);

        // …and a second save (now "deny") is refused outright: it must not
        // queue a PUT that could land after the first one and win.
        document.getElementById('ucP2pRelay').checked = false;
        await app.saveUserConfig('u-1');
        // (call #1 is the dialog's GET /admin/settings; #2 is the gated PUT)
        expect(put.mock.calls.length).toBe(2);

        releaseFirstPut();
        await saving1;
        await Promise.resolve();

        // Exactly the first save's two PUTs went out.
        expect(put.mock.calls.length).toBe(3);
        expect(put.mock.calls[2]).toEqual(['PUT', '/api/v1/admin/users/u-1/p2p-relay', { enabled: true }]);
        expect(document.getElementById('userConfigModal')).toBeNull();

        // The mutex releases after completion.
        await app.showUserConfigDialog('u-1', 'alice', 'global', 0, false, true);
        app.api = vi.fn().mockResolvedValue({});
        await app.saveUserConfig('u-1');
        expect(app.api.mock.calls.length).toBe(2);
        document.getElementById('userConfigModal')?.remove();
    });

    it('custom with an empty value surfaces an error and does not call the API', async () => {
        const { app, window } = buildApp();
        await app.showUserConfigDialog('u-1', 'alice', 'global', 0, false, true);
        app.api = vi.fn().mockResolvedValue({});
        document.getElementById('ftCustomBps').value = '';
        document.querySelector('input[name="ftBandwidth"][value="custom"]').checked = true;
        document.querySelector('input[name="ftBandwidth"][value="custom"]').dispatchEvent(new window.Event('change', { bubbles: true }));
        await app.saveUserConfig('u-1');
        expect(app.api).not.toHaveBeenCalled();
        expect(document.getElementById('ftRelayError').textContent).toBe('ft_invalid_bps');
        document.getElementById('userConfigModal').remove();
    });
});
