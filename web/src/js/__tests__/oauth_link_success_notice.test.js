// @vitest-environment jsdom
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { readSource } from './helpers/source.js';
import { createOmtI18n, OMT_I18N_DICTIONARIES } from '../i18n.js';

const appSource = readSource('js/app.js');
const peersSource = readSource('js/peers.js');
const settingsSource = readSource('js/settings.js');
const utilsSource = readSource('js/utils.js');
const stylesSource = readSource('styles.css');

function loadApp() {
    globalThis.StallDetector = class {
        constructor() {}
    };
    globalThis.window.__omtI18n = {
        createOmtI18n,
        OMT_I18N_DICTIONARIES,
    };
    const src = `
        class Harness {
            ${peersSource}
            ${appSource}
            ${settingsSource}
            ${utilsSource}
        }
        return new Harness();
    `;
    return new Function(src)();
}

function setupDom(url) {
    document.body.innerHTML = `
        <div id="loadingView" style="display:flex"></div>
        <div id="unlockView" style="display:none"></div>
        <input id="unlockPassword" />
        <div id="loginView" style="display:none"></div>
        <div id="terminalView" style="display:none"></div>
        <div id="mainArea" style="display:flex"></div>
        <div id="settingsView" style="display:none"></div>
        <div id="softKeyboard" style="display:none"></div>
        <div id="adminMenuItem" style="display:none"></div>
        <div id="headerControls" style="display:none"></div>
        <div id="sidebar" class=""></div>
        <button id="tabSessions"></button>
        <textarea id="oiTextarea"></textarea>
        <div id="settingsNav">
            <button data-tab="profile">Profile</button>
            <button data-tab="linked">Linked Accounts</button>
        </div>
        <div id="settingsMobileMenu">
            <button data-tab="profile">Profile</button>
            <button data-tab="linked">Linked Accounts</button>
        </div>
        <span id="settingsMobileCurrent"></span>
        <div id="settingsContent"></div>
        <input id="oiVibeMode" type="checkbox" />
    `;
    window.history.replaceState(null, '', url);
    window.matchMedia = vi.fn(() => ({
        matches: false,
        addEventListener: vi.fn(),
        removeEventListener: vi.fn(),
    }));
}

async function flushAsyncWork() {
    await Promise.resolve();
    await Promise.resolve();
    await Promise.resolve();
}

function deferred() {
    let resolve;
    let reject;
    const promise = new Promise((res, rej) => {
        resolve = res;
        reject = rej;
    });
    return { promise, resolve, reject };
}

function stubMainUi(app, options = {}) {
    const profileResponse = options.profileResponse || { display_name: 'Robin', email: 'robin@example.com' };
    app._fetch = vi.fn((path) => {
        if (path === '/auth/providers') {
            return Promise.resolve({
                ok: true,
                json: async () => ({
                    providers: [
                        { id: 'github', display_name: 'GitHub' },
                        { id: 'google', display_name: 'Google' },
                    ],
                }),
            });
        }
        if (path === '/api/v1/version') {
            return Promise.resolve({ ok: false, json: async () => ({}) });
        }
        if (path === '/auth/status') {
            return Promise.resolve({
                ok: true,
                json: async () => ({ user_id: 7, username: 'robin', role: 'user' }),
            });
        }
        throw new Error('unexpected _fetch path: ' + path);
    });
    app.api = vi.fn(async (method, path) => {
        if (method === 'GET' && path === '/api/v1/user/profile') {
            if (options.profileDeferred) return options.profileDeferred.promise;
            return profileResponse;
        }
        if (method === 'GET' && path === '/api/v1/user/oauth-links') {
            return [{ id: 9, provider_id: 'github', external_username: 'alice' }];
        }
        throw new Error('unexpected api call: ' + method + ' ' + path);
    });
    app.showOnboardingDialog = vi.fn(() => Promise.resolve());
    app.applyTheme = vi.fn();
    app._installModalKeyboardAvoidance = vi.fn();
    // _refreshShellRuntimeState (app.js) also reaches into
    // ios_trackpad_input / billing / title-sync fragments this harness
    // does not carry — stub the whole set.
    app.installIosTrackpadInput = vi.fn();
    app._installIosImeViewportBridge = vi.fn();
    app._ensureBillingListener = vi.fn();
    app._refreshBillingEntitlement = vi.fn();
    app._disposeWindowTitleSync = vi.fn();
    app.initTerminal = vi.fn();
    app.initDesktopNavBtn = vi.fn();
    app.initMobileNavBtn = vi.fn();
    app.initNavDropdownClickAway = vi.fn();
    app.fetchSessions = vi.fn();
    app.fetchDevices = vi.fn();
    app.fetchAllDevices = vi.fn();
    app.setupMobileKeys = vi.fn();
    app._loadSidebarWidth = vi.fn();
    app.initSidebarResize = vi.fn();
    app.initGestures = vi.fn();
    app._emitCdpEvent = vi.fn();
    app.hideContextMenu = vi.fn();
    app._hideGroupContextMenu = vi.fn();
    app.sendInputbox = vi.fn();
    app._updateInputboxVisibility = vi.fn();
    app.showToast = vi.fn();
}

describe('OAuth linked success notice on authenticated return', () => {
    beforeEach(() => {
        vi.useFakeTimers();
        localStorage.clear();
        setupDom('/');
    });

    afterEach(() => {
        vi.clearAllTimers();
        vi.useRealTimers();
    });

    it('opens Linked Accounts, shows a toast, and clears the success banner after one render', async () => {
        setupDom('/?oauth_notice=github_linked&settings=linked');
        const app = loadApp();
        stubMainUi(app);

        await app.init();
        await flushAsyncWork();

        expect(document.getElementById('settingsView').style.display).toBe('flex');
        expect(document.getElementById('mainArea').style.display).toBe('none');
        expect(app._settingsTab).toBe('linked');
        expect(app.showToast).toHaveBeenCalledWith('GitHub linked successfully.', 3500);
        const banner = document.querySelector('.linked-accounts-success-banner');
        expect(banner).toBeTruthy();
        expect(banner?.getAttribute('style')).toBeNull();
        expect(document.getElementById('settingsContent').textContent).toContain('GitHub linked successfully.');
        expect(window.location.search).toBe('');

        app.settingsTab('linked');
        await flushAsyncWork();

        expect(document.getElementById('settingsContent').textContent).not.toContain('GitHub linked successfully.');
    });

    it('keeps Linked Accounts content when a delayed profile render resolves after the oauth-success redirect', async () => {
        setupDom('/?oauth_notice=github_linked&settings=linked');
        const profileDeferred = deferred();
        const app = loadApp();
        stubMainUi(app, { profileDeferred });

        await app.init();
        await flushAsyncWork();

        const content = document.getElementById('settingsContent').textContent;
        expect(app._settingsTab).toBe('linked');
        expect(content).toContain(app.t('linked_accounts'));
        expect(content).toContain('GitHub linked successfully.');
        expect(content).not.toContain('Profile');

        profileDeferred.resolve({ display_name: 'Late profile', email: 'late@example.com' });
        await flushAsyncWork();

        const finalContent = document.getElementById('settingsContent').textContent;
        expect(finalContent).toContain(app.t('linked_accounts'));
        expect(finalContent).toContain('GitHub linked successfully.');
        expect(finalContent).not.toContain('Profile');
    });

    it('uses theme-aware classes for the linked-accounts success banner', () => {
        expect(settingsSource).toContain('class="linked-accounts-success-banner"');
        expect(settingsSource).not.toContain('background:#0f1f12');
        expect(stylesSource).toContain('.linked-accounts-success-banner');
        expect(stylesSource).toContain('body.theme-light .linked-accounts-success-banner');
    });
});
