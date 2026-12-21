// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { readSource } from './helpers/source.js';
import { createOmtI18n, OMT_I18N_DICTIONARIES } from '../i18n.js';
import * as shellBridge from '../shell_bridge.js';

const appSource = readSource('js/app.js');
const peersSource = readSource('js/peers.js');
const utilsSource = readSource('js/utils.js');
// app.js calls this.t() but t()/tHtml() are defined in settings.js (one
// class-level definition) — the harness class must carry them too.
const settingsSource = readSource('js/settings.js');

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

function setupDom() {
    document.body.innerHTML = `
        <div id="loadingView" style="display:flex"></div>
        <div id="loginView" style="display:none"></div>
        <div id="terminalView" style="display:none"></div>
        <div id="mainArea" style="display:none"></div>
        <div id="settingsView" style="display:none"></div>
        <div id="helpView" style="display:none"></div>
        <div id="unlockView" style="display:none"></div>
        <input id="unlockPassword" />
        <input id="loginUsername" />
        <input id="loginPassword" />
        <button id="loginSubmitBtn">Sign in</button>
        <div id="loginError" style="display:none"></div>
        <input id="oiVibeMode" type="checkbox" />
    `;
    window.history.replaceState(null, '', '/');
}

describe('desktop shell native identity bridge late invoke', () => {
    beforeEach(() => {
        localStorage.clear();
        setupDom();
        delete window.__TAURI__;
        delete window.__TAURI_INTERNALS__;
        delete window.__OMT_SHELL_INVOKE__;
        window.__OMT_SHELL__ = {
            contract_version: 2,
            platform: 'windows',
            desktop_shell: true,
            local_assets: true,
            ws_proxy_available: true,
            native_shortcut_bridge: true,
        };
        window.__omtShellBridge = shellBridge;
    });

    it('does not initialize browser storage identity when the native invoke bridge appears after construction', async () => {
        const app = loadApp();

        expect(app._hasTauriHost).toBe(true);
        expect(app._shellMode).toBe(true);
        expect(app._localAssets).toBe(true);
        expect(app._hostInvoke).toBeNull();
        expect(app._nativeIdentityBridge).toBe(false);

        const invoke = vi.fn(async (command) => {
            if (command === 'onboarding_get_server_url') {
                return 'https://desktop.example.test';
            }
            throw new Error(`unexpected invoke command: ${command}`);
        });
        window.__TAURI__ = { core: { invoke } };

        app._applyI18n = vi.fn();
        app._installModalKeyboardAvoidance = vi.fn();
        // _refreshShellRuntimeState (app.js) also reaches into
        // ios_trackpad_input / billing / title-sync fragments this harness
        // does not carry — stub the whole set.
        app.installIosTrackpadInput = vi.fn();
        app._installIosImeViewportBridge = vi.fn();
        app._ensureBillingListener = vi.fn(async () => true);
        app._refreshBillingEntitlement = vi.fn();
        app._disposeWindowTitleSync = vi.fn();
        app._installAndroidInsetsBridge = vi.fn();
        app._installChromeContextMenuGuards = vi.fn();
        app._warnLegacyKnownHosts = vi.fn();
        app._consumeOAuthReturnUrlState = vi.fn();
        app._updateSoftKeyboardVisibility = vi.fn();
        app._deducedPrefix = vi.fn(() => '');
        app.testAuth = vi.fn(async () => false);
        app.showLogin = vi.fn();

        await app.init();

        app._fetch = vi.fn(async (path) => {
            if (path === '/auth/login') {
                return {
                    ok: true,
                    json: async () => ({ token: 'jwt-shell-token', requires_totp: false }),
                };
            }
            throw new Error(`unexpected fetch path: ${path}`);
        });
        app._initCrypto = vi.fn(async () => undefined);
        app._loginSuccess = vi.fn(async () => undefined);

        document.getElementById('loginUsername').value = 'robin';
        document.getElementById('loginPassword').value = 'secret';

        await app.handleLogin();

        expect(app._serverUrl).toBe('https://desktop.example.test');
        expect(app._usesNativeJwtAuth()).toBe(true);
        expect(app._nativeIdentityBridge).toBe(true);
        expect(typeof app._hostInvoke).toBe('function');
        expect(app._initCrypto).not.toHaveBeenCalled();
        expect(app._loginSuccess).toHaveBeenCalled();
    });

    it('treats native identity bridge login success like desktop shell instead of forcing a reload', async () => {
        const app = loadApp();
        setupDom();
        Object.defineProperty(window, 'location', {
            configurable: true,
            value: {
                href: 'https://desktop.example.test/omt4280/',
            },
        });

        app._isTauri = false;
        app._nativeIdentityBridge = true;
        app._cryptoReady = false;
        app._deducedPrefix = vi.fn(() => '/omt4280');
        app.showTerminal = vi.fn();

        await app._loginSuccess();

        expect(app._cryptoReady).toBe(true);
        expect(app.showTerminal).toHaveBeenCalled();
        expect(document.getElementById('loginView').style.display).toBe('none');
        expect(window.location.href).toBe('https://desktop.example.test/omt4280/');
    });
});
