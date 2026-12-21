import { beforeEach, describe, expect, it, vi } from 'vitest';
import { readFileSync } from 'fs';
import { dirname, join } from 'path';
import { fileURLToPath } from 'url';
import { JSDOM } from 'jsdom';

const __dirname = dirname(fileURLToPath(import.meta.url));
const adminHtml = readFileSync(join(__dirname, '..', '..', 'admin.html'), 'utf-8');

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
    Object.defineProperty(window.navigator, 'clipboard', {
        configurable: true,
        value: { writeText: vi.fn().mockResolvedValue() },
    });
    Object.defineProperty(globalThis, 'navigator', {
        configurable: true,
        value: window.navigator,
    });

    const factory = new Function(`${classMatch[0]}\nreturn new AdminApp();`);
    const app = factory();
    app.toast = vi.fn();
    app.switchTab = vi.fn();
    return { app, window };
}

/** renderP2p writes innerHTML into the element it is given — hand it a
 * real container in the document so getElementById finds the form. */
function mount(app, overrides) {
    app.api = vi.fn().mockImplementation(() => Promise.resolve(settingsResponse(overrides)));
    const el = document.body.appendChild(document.createElement('div'));
    return app.renderP2p(el).then(() => el);
}

function settingsResponse(overrides = {}) {
    return {
        open_registration: false,
        p2p_relay_enabled: true,
        ...overrides,
    };
}

describe('admin P2P relay settings (per-user relay policy, global master switch)', () => {
    beforeEach(() => {
        vi.restoreAllMocks();
    });

    it('renders the master switch from the server state', async () => {
        const { app } = buildApp();
        await mount(app, { p2p_relay_enabled: true });
        expect(document.getElementById('settP2pRelayEnabled').checked).toBe(true);

        const { app: app2 } = buildApp();
        await mount(app2, { p2p_relay_enabled: false });
        expect(document.getElementById('settP2pRelayEnabled').checked).toBe(false);
    });

    it('the global allow list and mode radios are gone — per-user access lives in the user list', async () => {
        const { app } = buildApp();
        await mount(app, { p2p_relay_enabled: true });
        expect(document.querySelector('input[name="settP2pRelayMode"]')).toBeNull();
        expect(document.getElementById('p2pRelayAllowlistField')).toBeNull();
        expect(document.getElementById('p2pAllowlistSearch')).toBeNull();
        expect(document.getElementById('p2pAllowlistRows')).toBeNull();
    });

    it('reset restores the server state; dirty tracking gates the reset button', async () => {
        const { app, window } = buildApp();
        await mount(app, { p2p_relay_enabled: true });
        expect(document.getElementById('p2pSettResetBtn').disabled).toBe(true);

        const toggle = document.getElementById('settP2pRelayEnabled');
        toggle.checked = false;
        toggle.dispatchEvent(new window.Event('change', { bubbles: true }));
        expect(document.getElementById('p2pSettResetBtn').disabled).toBe(false);

        app.resetP2p();
        expect(toggle.checked).toBe(true);
        expect(document.getElementById('p2pSettResetBtn').disabled).toBe(true);
    });

    it('saving carries only the master switch', async () => {
        const { app } = buildApp();
        await mount(app, { p2p_relay_enabled: false });

        const put = vi.fn().mockResolvedValue({});
        app.api = put;
        await app.saveP2p();

        expect(put).toHaveBeenCalledTimes(1);
        expect(put).toHaveBeenCalledWith('PUT', '/api/v1/admin/settings', {
            p2p_relay_enabled: false,
        });
    });

    it('an omts without P2P settings renders the unsupported note, not a form', async () => {
        const { app } = buildApp();
        const el = document.body.appendChild(document.createElement('div'));
        app.api = vi.fn().mockResolvedValue({ open_registration: false });
        await app.renderP2p(el);
        expect(document.getElementById('p2pSettingsForm')).toBeNull();
        expect(el.textContent).toContain('p2p_unsupported_title');
    });

    // Real switchTab: a slow GET for a tab the user already left must never
    // overwrite the page they are now looking at — in BOTH directions.
    function deferred() {
        let resolve;
        const promise = new Promise((res) => { resolve = res; });
        return { promise, resolve };
    }
    const flush = () => new Promise((r) => setTimeout(r, 0));

    it('a slow settings response never overwrites the P2P tab it lost the race to', async () => {
        const { app } = buildApp();
        app.switchTab = Object.getPrototypeOf(app).switchTab;
        document.body.appendChild(Object.assign(document.createElement('div'), { id: 'adminContent' }));
        const gate = deferred();
        let settingsCalls = 0;
        app.api = vi.fn((method, path) => {
            if (path === '/api/v1/admin/settings' && settingsCalls++ === 0) return gate.promise;
            return Promise.resolve(settingsResponse());
        });

        app.switchTab('settings');
        app.switchTab('p2p');
        await flush();
        const content = () => document.getElementById('adminContent').innerHTML;
        expect(app._tab).toBe('p2p');
        expect(content()).toContain('p2pSettingsForm');

        gate.resolve(settingsResponse());
        await flush();
        expect(app._tab).toBe('p2p');
        expect(content()).toContain('p2pSettingsForm');
        expect(content()).not.toContain('systemSettingsForm');
    });

    it('a slow P2P response never overwrites the settings tab it lost the race to', async () => {
        const { app } = buildApp();
        app.switchTab = Object.getPrototypeOf(app).switchTab;
        document.body.appendChild(Object.assign(document.createElement('div'), { id: 'adminContent' }));
        const gate = deferred();
        let settingsCalls = 0;
        app.api = vi.fn((method, path) => {
            if (path === '/api/v1/admin/settings' && settingsCalls++ === 0) return gate.promise;
            return Promise.resolve(settingsResponse());
        });

        app.switchTab('p2p');
        app.switchTab('settings');
        await flush();
        const content = () => document.getElementById('adminContent').innerHTML;
        expect(app._tab).toBe('settings');
        expect(content()).toContain('systemSettingsForm');

        gate.resolve(settingsResponse());
        await flush();
        expect(app._tab).toBe('settings');
        expect(content()).toContain('systemSettingsForm');
        expect(content()).not.toContain('p2pSettingsForm');
    });
});
