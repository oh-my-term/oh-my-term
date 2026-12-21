// @vitest-environment jsdom
import { describe, it, expect, beforeEach, vi } from 'vitest';
import { readSource } from './helpers/source.js';
import { createOmtI18n, OMT_I18N_DICTIONARIES } from '../i18n.js';

const appSource = readSource('js/app.js');
const tauriWsSource = readSource('js/tauri_ws.js');
const utilsSource = readSource('js/utils.js');

function loadApp() {
    globalThis.StallDetector = class {
        constructor() {}
    };
    globalThis.window.__omtI18n = {
        createOmtI18n,
        OMT_I18N_DICTIONARIES,
    };
    const src = `
        ${tauriWsSource}
        class Harness {
            ${appSource}
            ${utilsSource}
        }
        return new Harness();
    `;
    return new Function(src)();
}

function setupDom() {
    document.body.innerHTML = `
        <div id="loginDivider" style="display:none"></div>
        <div id="oauthProviders" style="display:none"></div>
        <div id="registerLink" style="display:none"></div>
        <div id="loginView" style="display:block"></div>
        <div id="loginError" style="display:none"></div>
    `;
}

describe('Tauri OAuth provider rendering (stored XSS)', () => {
    beforeEach(() => {
        localStorage.clear();
        setupDom();
        delete window.__pwned;
    });

    it('does not execute provider fields as JS and invokes login with the raw string', async () => {
        const malicious = "x');window.__pwned=1;//";
        const app = loadApp();
        app._isTauri = true;
        app.tHtml = (key, vars) => `Sign in with ${vars.provider}`;
        app._url = (p) => p;
        app._fetch = vi.fn().mockResolvedValue({
            ok: true,
            json: async () => ({
                providers: [{ id: malicious, provider_type: 'custom', display_name: malicious }],
                open_registration: false,
            }),
        });
        const loginSpy = vi.spyOn(app, '_oauthLogin').mockResolvedValue(undefined);

        await app._fetchProviders();

        const btn = document.querySelector('#oauthProviders button[data-provider-id]');
        expect(btn).toBeTruthy();
        // No inline handler attribute that could break out of the JS-string context.
        expect(btn.getAttribute('onclick')).toBeNull();

        btn.click();

        expect(window.__pwned).toBeUndefined();
        expect(loginSpy).toHaveBeenCalledWith({
            id: malicious,
            provider_type: 'custom',
            display_name: malicious,
            native_callback_supported: false,
            native_callback_registered: false,
        });
    });

    it('uses the native OAuth popup for a bundled desktop shell', async () => {
        const app = loadApp();
        app._isTauri = false;
        app._localAssets = true;
        app._shellInfo = { contract_version: 2, desktop_shell: true, local_assets: true };
        app.tHtml = (key, vars) => `Sign in with ${vars.provider}`;
        app._url = (p) => p;
        app._fetch = vi.fn().mockResolvedValue({
            ok: true,
            json: async () => ({
                providers: [{ id: 'mock', provider_type: 'custom', display_name: 'Mock' }],
                open_registration: false,
            }),
        });
        const loginSpy = vi.spyOn(app, '_oauthLogin').mockResolvedValue(undefined);

        await app._fetchProviders();
        document.querySelector('#oauthProviders button[data-provider-id]').click();

        expect(loginSpy).toHaveBeenCalledWith({
            id: 'mock',
            provider_type: 'custom',
            display_name: 'Mock',
            native_callback_supported: false,
            native_callback_registered: false,
        });
        expect(document.querySelector('#oauthProviders a')).toBeNull();
    });

    it('installs OAuth event listeners before opening a fast provider popup', async () => {
        const source = appSource.slice(
            appSource.indexOf('async _oauthLogin('),
            appSource.indexOf('\n    _showLoginError(', appSource.indexOf('async _oauthLogin(')),
        );
        expect(source.indexOf("listenAppEvent('oauth-callback'")).toBeGreaterThan(-1);
        expect(source.indexOf("listenAppEvent('oauth-error'")).toBeGreaterThan(-1);
        expect(source.indexOf("core.invoke('open_oauth_window'")).toBeGreaterThan(
            source.indexOf("listenAppEvent('oauth-error'"),
        );
    });

    it('verifies the returned JWT against omts before showing the terminal', async () => {
        const app = loadApp();
        app._isTauri = true;
        app._serverUrl = 'https://example.test';
        app.testAuth = vi.fn(async () => true);
        app.showTerminal = vi.fn();
        app.showConfirm = vi.fn(async () => true);
        app._fetch = vi.fn(async (path, options) => {
            const request = JSON.parse(options.body);
            if (path === '/api/v1/auth/oauth/exchange') {
                return { ok: true, json: async () => ({ jwt_token: 'mock.jwt.signature' }) };
            }
            const callbackUrl = `https://example.test/oauth-callback/${request.provider_id}`;
            return {
                ok: true,
                json: async () => ({
                    state: request.state,
                    callback_target: 'desktop',
                    callback_url: callbackUrl,
                    authorize_url: `https://login.example.test/oauth?client_id=id&response_type=code&redirect_uri=${encodeURIComponent(callbackUrl)}&scope=openid&state=${request.state}`,
                }),
            };
        });
        window.__omtOAuthTrust = {
            validateOAuthAuthorizeUrl: (url) => ({
                authorizationHost: 'login.example.test',
                authorizeUrl: url,
            }),
            oauthTrustStorageKey: () => 'oauth-trust-test',
            requiresOAuthTrustConfirmation: () => false,
            oauthTrustFingerprint: () => ({}),
        };
        const listeners = new Map();
        window.__TAURI__ = {
            event: {
                listen: vi.fn(async (name, callback) => {
                    listeners.set(name, callback);
                    return vi.fn();
                }),
            },
            core: {
                invoke: vi.fn(async (command, args) => {
                    if (command === 'open_oauth_window') {
                        expect(listeners.has('oauth-callback')).toBe(true);
                        expect(listeners.has('oauth-error')).toBe(true);
                        await listeners.get('oauth-callback')({
                            payload: { code: 'provider-code', state: args.state },
                        });
                    }
                }),
            },
        };

        await app._oauthLogin({
            id: 'mock',
            provider_type: 'custom',
            display_name: 'Mock',
        });

        expect(app.testAuth).toHaveBeenCalled();
        expect(app.showTerminal).toHaveBeenCalled();
        expect(app._jwtToken).toBe('mock.jwt.signature');
    });
});
