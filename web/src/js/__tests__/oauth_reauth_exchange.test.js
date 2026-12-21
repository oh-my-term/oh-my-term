// @vitest-environment jsdom
import { describe, it, expect, beforeEach, vi } from 'vitest';
import { readSource } from './helpers/source.js';
import { createOmtI18n, OMT_I18N_DICTIONARIES } from '../i18n.js';

// Reauth exchange wiring (#215-3): a `reauth:<purpose>` exchange must hand
// the one-shot grant to the registered settings-flow resolver and stop —
// never sign the session in, never treat it as a login result.

const appSource = readSource('js/app.js');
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
        <div id="terminalView" style="display:none"></div>
        <div id="settingsView" style="display:none"></div>
        <div id="loginView" style="display:none"></div>
        <div id="softKeyboard" style="display:none"></div>
    `;
}

const CALLBACK_PAYLOAD = { code: 'provider-code', state: 'a'.repeat(64) };

describe('OAuth reauth exchange', () => {
    beforeEach(() => {
        localStorage.clear();
        sessionStorage.clear();
        setupDom();
    });

    it('resolves the pending reauth resolver with the grant and never signs in', async () => {
        const app = loadApp();
        app._fetch = vi.fn(async () => ({
            ok: true,
            json: async () => ({ ok: true, purpose: 'account-delete', reauth_grant: 'grant-abc' }),
        }));
        const testAuth = vi.spyOn(app, 'testAuth');
        const resolver = vi.fn();
        app._pendingDeleteReauthResolve = resolver;

        await app._exchangeOAuthCallback('github', 'reauth:account-delete', CALLBACK_PAYLOAD, false, 'GitHub');

        expect(resolver).toHaveBeenCalledWith('grant-abc');
        expect(app._pendingDeleteReauthResolve).toBeNull();
        expect(testAuth).not.toHaveBeenCalled();
    });

    it('prefers the set-password resolver when both are registered', async () => {
        const app = loadApp();
        app._fetch = vi.fn(async () => ({
            ok: true,
            json: async () => ({ ok: true, purpose: 'set-password', reauth_grant: 'grant-sp' }),
        }));
        const deleteResolver = vi.fn();
        const setPasswordResolver = vi.fn();
        app._pendingDeleteReauthResolve = deleteResolver;
        app._pendingOauthSetPasswordResolve = setPasswordResolver;

        await app._exchangeOAuthCallback('github', 'reauth:set-password', CALLBACK_PAYLOAD, false, 'GitHub');

        expect(setPasswordResolver).toHaveBeenCalledWith('grant-sp');
        // Scoped delivery: the other flow keeps its resolver and stays
        // pending on its own lifecycle (codex impl r1 P2-1).
        expect(deleteResolver).not.toHaveBeenCalled();
        expect(app._pendingDeleteReauthResolve).toBe(deleteResolver);
        expect(app._pendingOauthSetPasswordResolve).toBeNull();
    });

    it('drops a grant whose flow is gone instead of cross-delivering it', async () => {
        const app = loadApp();
        app._fetch = vi.fn(async () => ({
            ok: true,
            json: async () => ({ ok: true, purpose: 'account-delete', reauth_grant: 'grant-orphan' }),
        }));
        const setPasswordResolver = vi.fn();
        app._pendingOauthSetPasswordResolve = setPasswordResolver;
        // No delete resolver registered.

        await app._exchangeOAuthCallback('github', 'reauth:account-delete', CALLBACK_PAYLOAD, false, 'GitHub');

        expect(setPasswordResolver).not.toHaveBeenCalled();
        expect(app._pendingOauthSetPasswordResolve).toBe(setPasswordResolver);
    });

    it('throws when the exchange response carries no grant', async () => {
        const app = loadApp();
        app._fetch = vi.fn(async () => ({
            ok: true,
            json: async () => ({ ok: true, purpose: 'account-delete' }),
        }));
        const resolver = vi.fn();
        app._pendingDeleteReauthResolve = resolver;

        await expect(
            app._exchangeOAuthCallback('github', 'reauth:account-delete', CALLBACK_PAYLOAD, false, 'GitHub'),
        ).rejects.toThrow();
        expect(resolver).not.toHaveBeenCalled();
    });

    it('reauth-init posts the purpose to the reauth endpoint', async () => {
        const app = loadApp();
        app._serverUrl = '';
        app._oauthCallbackTarget = () => 'desktop';
        app._oauthCallbackUrl = () => 'https://tauri.localhost/oauth-callback/github';
        app._oauthLegacyBrowserCallbackUrl = () => 'https://example.test/oauth-callback/browser/github';
        app._hostInvoke = vi.fn();
        window.__TAURI__ = {
            core: { invoke: vi.fn(async () => {}) },
            event: { listen: vi.fn(async () => () => {}) },
        };
        app.__omtOAuthTrust = undefined;
        const fetches = [];
        app._fetch = vi.fn(async (path, init) => {
            fetches.push({ path, init });
            return {
                ok: true,
                json: async () => ({
                    state: JSON.parse(init.body).state,
                    authorize_url: 'https://provider.test/authorize',
                    callback_target: 'desktop',
                    callback_url: 'https://tauri.localhost/oauth-callback/github',
                }),
            };
        });
        window.__omtOAuthTrust = {
            validateOAuthAuthorizeUrl: () => ({ authorizeUrl: 'https://provider.test/authorize', authorizationHost: 'provider.test' }),
            requiresOAuthTrustConfirmation: () => false,
            oauthTrustStorageKey: () => 'k',
            oauthTrustFingerprint: () => ({}),
        };

        await app._oauthLogin(
            { id: 'github', provider_type: 'github', display_name: 'GitHub', native_callback_supported: false, native_callback_registered: false },
            'reauth:account-delete',
        );

        const initCall = fetches.find((f) => f.path === '/api/v1/user/oauth/reauth-init');
        expect(initCall).toBeTruthy();
        const body = JSON.parse(initCall.init.body);
        expect(body.purpose).toBe('account-delete');
        expect(body.provider_id).toBe('github');
    });
});
