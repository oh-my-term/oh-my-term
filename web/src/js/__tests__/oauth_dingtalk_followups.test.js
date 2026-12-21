// @vitest-environment jsdom
import { describe, it, expect, beforeEach, vi } from 'vitest';
import { readSource } from './helpers/source.js';
import { createOmtI18n, OMT_I18N_DICTIONARIES } from '../i18n.js';

const appSource = readSource('js/app.js');
const tauriWsSource = readSource('js/tauri_ws.js');
const settingsSource = readSource('js/settings.js');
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
            ${settingsSource}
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
        <div id="terminalView" style="display:none"></div>
        <div id="settingsContent"></div>
        <textarea id="oiTextarea"></textarea>
        <div id="softKeyboard" style="display:none"></div>
    `;
}

describe('oauth dingtalk followups (providers refresh, link buttons, error mapping)', () => {
    beforeEach(() => {
        localStorage.clear();
        setupDom();
    });

    it('re-fetches providers after logout instead of replaying the memoized list', async () => {
        const app = loadApp();
        let providersPayload = { providers: [], open_registration: false };
        const fetchSpy = vi.fn((path) => {
            if (path === '/auth/providers') {
                return Promise.resolve({ ok: true, json: async () => providersPayload });
            }
            if (path === '/auth/logout') {
                return Promise.resolve({ ok: true, json: async () => ({}) });
            }
            return Promise.resolve({ ok: false, json: async () => ({}) });
        });
        app._fetch = fetchSpy;
        app.tHtml = (key, vars) => `Sign in with ${vars.provider}`;
        app._url = (p) => p;

        // First login page visit: no dingtalk configured yet.
        await app._fetchProviders();
        expect(document.querySelectorAll('#oauthProviders button[data-provider-id]')).toHaveLength(0);

        // Admin configures dingtalk mid-session, then the user logs out.
        providersPayload = {
            providers: [{ id: 'dt', provider_type: 'dingtalk', display_name: 'DingTalk' }],
            open_registration: false,
        };
        app.disconnectTerminal = vi.fn();
        // B4-05 put a keep/clear choice in front of the logout request.
        app._confirmLogoutChoice = async () => 'keep';
        // doLogout hands control to showLogin(), which renders the full login
        // form; the re-fetch behavior under test only needs that hand-off to
        // call _fetchProviders again.
        app.showLogin = vi.fn(() => { void app._fetchProviders(); });
        await app.doLogout();
        await Promise.resolve();
        await Promise.resolve();
        await Promise.resolve();

        const buttons = document.querySelectorAll('#oauthProviders button[data-provider-id]');
        expect(buttons).toHaveLength(1);
        expect(buttons[0].dataset.providerType).toBe('dingtalk');
        expect(fetchSpy.mock.calls.filter(([p]) => p === '/auth/providers')).toHaveLength(2);
    });

    it('keeps memoizing providers within one login-page visit', async () => {
        const app = loadApp();
        const fetchSpy = vi.fn(() => Promise.resolve({
            ok: true,
            json: async () => ({ providers: [], open_registration: false }),
        }));
        app._fetch = fetchSpy;
        app._url = (p) => p;

        await app._fetchProviders();
        await app._fetchProviders();
        expect(fetchSpy).toHaveBeenCalledTimes(1);
    });

    it('link buttons in settings pass the native callback fields and guard double clicks', async () => {
        const app = loadApp();
        app.api = vi.fn(async () => []); // GET /api/v1/user/oauth-links → no links yet
        app._fetch = vi.fn((path) => {
            if (path === '/auth/providers') {
                return Promise.resolve({
                    ok: true,
                    json: async () => ({
                        providers: [{
                            id: 'dt',
                            provider_type: 'dingtalk',
                            display_name: 'DingTalk',
                            native_callback_supported: true,
                            native_callback_registered: true,
                        }],
                    }),
                });
            }
            return Promise.resolve({ ok: false, json: async () => ({}) });
        });
        let resolveLogin;
        const loginSpy = vi.spyOn(app, '_oauthLogin').mockReturnValue(new Promise((res) => { resolveLogin = res; }));

        await app._renderLinkedSettings(document.getElementById('settingsContent'));
        const button = document.querySelector('button[data-link-oauth-id]');
        expect(button).toBeTruthy();

        button.click();
        expect(button.disabled).toBe(true);
        resolveLogin(undefined);
        await Promise.resolve();
        await Promise.resolve();

        expect(loginSpy).toHaveBeenCalledWith(expect.objectContaining({
            id: 'dt',
            provider_type: 'dingtalk',
            native_callback_supported: true,
            native_callback_registered: true,
        }), 'link');
        expect(button.disabled).toBe(false);
    });

    it('maps dingtalk provider failure prefixes to actionable copy plus the raw detail', () => {
        const app = loadApp();
        app.t = (key, vars) => {
            if (key === 'error_backend_detail') return `Backend detail: ${vars.detail}`;
            return key;
        };

        const permission = app._oauthProviderFailureMessage(
            'dingtalk:permission: users/me: status 403 Forbidden: code=Forbidden.AccessDenied message=no permission');
        expect(permission).toContain('oauth_error_dingtalk_permission');
        expect(permission).toContain('Backend detail: dingtalk:permission:');
        expect(app._oauthProviderFailureMessage('dingtalk:code: user token exchange: empty access_token'))
            .toContain('oauth_error_dingtalk_code');
        expect(app._oauthProviderFailureMessage('dingtalk:upstream: users/me: boom (timeout)'))
            .toContain('oauth_error_dingtalk_upstream');

        // Unknown / legacy shapes keep the caller's generic fallback.
        expect(app._oauthProviderFailureMessage('')).toBe('');
        expect(app._oauthProviderFailureMessage('account not linked')).toBe('');
    });

    it('maps google provider failure prefixes to actionable copy plus the raw detail', () => {
        const app = loadApp();
        app.t = (key, vars) => {
            if (key === 'error_backend_detail') return `Backend detail: ${vars.detail}`;
            return key;
        };

        expect(app._oauthProviderFailureMessage(
            'google:permission: userinfo: status 403 Forbidden, body: {"error":"insufficient_permissions"}'))
            .toContain('oauth_error_google_permission');
        expect(app._oauthProviderFailureMessage(
            'google:code: userinfo: email not verified: user@example.com'))
            .toContain('oauth_error_google_code');
        expect(app._oauthProviderFailureMessage(
            'google:upstream: token exchange: boom (timeout)'))
            .toContain('oauth_error_google_upstream');
        // The classified prefix carries the detail for admins.
        const message = app._oauthProviderFailureMessage(
            'google:code: userinfo: email not verified: user@example.com');
        expect(message).toContain('Backend detail: google:code:');
    });

    it('surfaces the provider failure copy from the real exchange error shape', async () => {
        const app = loadApp();
        // Real omts shape: `error` is the coarse code, the classified
        // provider string rides in `detail` (provider_error_response).
        app._fetch = vi.fn(async () => ({
            ok: false,
            json: async () => ({
                error: 'provider misconfigured',
                detail: 'dingtalk:permission: users/me: status 403 Forbidden: code=Forbidden.AccessDenied message=denied',
            }),
        }));
        app.t = (key, vars) => (key === 'error_backend_detail' ? `Backend detail: ${vars.detail}` : key);

        await expect(app._exchangeOAuthCallback('dt', 'login', { code: 'c'.repeat(8), state: 'a'.repeat(64) }))
            .rejects.toThrow(/oauth_error_dingtalk_permission.*Forbidden\.AccessDenied/s);
    });

    it('falls back to the coarse code copy when omts sends no detail', async () => {
        const app = loadApp();
        app._fetch = vi.fn(async () => ({
            ok: false,
            json: async () => ({ error: 'provider misconfigured' }),
        }));
        app.t = (key) => (key === 'login_failed' ? 'Sign-in failed.' : key);

        await expect(app._exchangeOAuthCallback('dt', 'login', { code: 'c'.repeat(8), state: 'a'.repeat(64) }))
            .rejects.toThrow('Sign-in failed.');
    });

    it('toasts login errors when the login view is hidden (settings-tab link flow)', () => {
        const app = loadApp();
        // Real DOM shape: #loginError renders inside #loginView, which stays
        // hidden after signing in.
        const loginView = document.getElementById('loginView');
        loginView.style.display = 'none';
        loginView.innerHTML = '<div id="loginError"></div>';
        const toastSpy = vi.spyOn(app, 'showToast').mockImplementation(() => {});

        app._showLoginError('link failed for a reason');

        expect(loginView.querySelector('#loginError').textContent).toBe('');
        expect(toastSpy).toHaveBeenCalledWith('link failed for a reason', 6000);
    });

    it('writes login errors into the visible login view', () => {
        const app = loadApp();
        const loginView = document.getElementById('loginView');
        loginView.style.display = 'block';
        loginView.innerHTML = '<div id="loginError"></div>';
        const toastSpy = vi.spyOn(app, 'showToast').mockImplementation(() => {});

        app._showLoginError('password wrong');

        expect(loginView.querySelector('#loginError').textContent).toBe('password wrong');
        expect(toastSpy).not.toHaveBeenCalled();
    });

    it('rejects a second sign-in while a desktop popup flow is in flight', async () => {
        const app = loadApp();
        app._isTauri = true;
        app._serverUrl = 'https://example.test';
        app.t = (key) => key;
        app.showConfirm = vi.fn(async () => true);
        let invokeCount = 0;
        window.__TAURI__ = {
            event: {
                listen: vi.fn(async () => vi.fn()),
            },
            core: {
                invoke: vi.fn(async (command) => {
                    if (command === 'open_oauth_window') invokeCount += 1;
                }),
            },
        };
        app._fetch = vi.fn(async (path, options) => {
            const request = JSON.parse(options.body);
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
            validateOAuthAuthorizeUrl: (url) => ({ authorizationHost: 'login.example.test', authorizeUrl: url }),
            oauthTrustStorageKey: () => 'oauth-trust-test',
            requiresOAuthTrustConfirmation: () => false,
            oauthTrustFingerprint: () => ({}),
        };
        const provider = { id: 'dt', provider_type: 'dingtalk', display_name: 'DingTalk' };

        await app._oauthLogin(provider);
        expect(invokeCount).toBe(1);
        expect(app._oauthFlowGuardUntil).toBeGreaterThan(Date.now() - 1000);

        // Second attempt inside the guard window is rejected before any
        // listener/invoke work happens.
        await app._oauthLogin(provider);
        expect(invokeCount).toBe(1);
    });
});
