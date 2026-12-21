import { beforeEach, describe, expect, it, vi } from 'vitest';
import { readSource } from './helpers/source.js';
import { JSDOM } from 'jsdom';

// In-app account deletion (#215-3): the Security settings entry, the
// password/reauth confirmation legs, and the OAuth-first "set password"
// flow. Server-side cascade lives in omts (handler_account).

const utilsSource = readSource('js/utils.js');
const settingsSource = readSource('js/settings.js');

let app;

function makeApp() {
    const src = `
        class SettingsApp {
            constructor() {
                this.api = vi.fn();
                this._fetch = vi.fn();
                this.showConfirm = vi.fn(async () => true);
                this.showPrompt = vi.fn();
                this.showMessage = vi.fn();
                this.showToast = vi.fn();
                this.disconnectTerminal = vi.fn();
                this.showLogin = vi.fn();
                this._usesNativeJwtAuth = vi.fn(() => false);
                this._oauthCallbackTarget = vi.fn(() => 'desktop');
                this._oauthLogin = vi.fn(async () => {});
                this.refreshTimer = null;
            }
            t(key) { return key; }
            tHtml(key) { return key; }
            escHtml(v) { return String(v); }
            escAttr(v) { return String(v); }
            ${utilsSource}
            ${settingsSource}
        }
        return new SettingsApp();
    `;
    return new Function('vi', src)(vi);
}

function mockProviders() {
    app._fetch.mockResolvedValue({
        json: async () => ({ providers: [{ id: 'github', provider_type: 'github', display_name: 'GitHub', native_callback_supported: false, native_callback_registered: false }] }),
    });
}

beforeEach(() => {
    const dom = new JSDOM('<!doctype html><html><body><div id="settingsContent"></div></body></html>', {
        url: 'https://example.test/',
    });
    globalThis.window = dom.window;
    globalThis.document = dom.window.document;
    globalThis.localStorage = dom.window.localStorage;
    globalThis.sessionStorage = dom.window.sessionStorage;
    localStorage.setItem('omt_identity', 'secret-identity');
    localStorage.setItem('omt_known_hosts', 'tofu-anchor');
    sessionStorage.setItem('omt_crypto_ready', '1');
    app = makeApp();
    globalThis.app = app;
});

describe('startDeleteReauth stale success copy (codex r10 F2)', () => {
    it('a new round hides the previous success message immediately', async () => {
        let resolver;
        app._oauthLogin = vi.fn(async () => {
            resolver = app._pendingDeleteReauthResolve;
        });
        app.startDeleteReauth({ id: 'github', provider_type: 'github' });
        const msg = document.createElement('div');
        msg.id = 'settDeleteReauthMsg';
        msg.style.display = 'none';
        document.body.appendChild(msg);

        resolver('grant-a');
        expect(msg.style.display).toBe('block');

        // Retry: the new round parks in init (resolver never called yet) —
        // the stale success must already be hidden, not wait for a null.
        app.startDeleteReauth({ id: 'github', provider_type: 'github' });
        expect(app._deleteReauthGrant).toBeNull();
        expect(msg.style.display).toBe('none');
    });
});

describe('startDeleteReauth round generation (codex r9 N1/N2)', () => {
    it('a stale round cannot touch the current round grant', async () => {
        const captured = [];
        app._oauthLogin = vi.fn(async () => {
            captured.push(app._pendingDeleteReauthResolve);
        });
        app.startDeleteReauth({ id: 'github', provider_type: 'github' });
        app.startDeleteReauth({ id: 'github', provider_type: 'github' });
        expect(captured).toHaveLength(2);
        expect(captured[1]).not.toBe(captured[0]);

        // Current round verifies; the STALE round's late cancellation and
        // replayed success must both be dropped.
        captured[1]('grant-c');
        expect(app._deleteReauthGrant).toBe('grant-c');
        captured[0](null);
        expect(app._deleteReauthGrant).toBe('grant-c');
        captured[0]('grant-a');
        expect(app._deleteReauthGrant).toBe('grant-c');
    });

    it('a cancelled round never shows the verification success copy', async () => {
        let resolver;
        app._oauthLogin = vi.fn(async () => {
            resolver = app._pendingDeleteReauthResolve;
        });
        app.startDeleteReauth({ id: 'github', provider_type: 'github' });
        const msg = document.createElement('div');
        msg.id = 'settDeleteReauthMsg';
        msg.style.display = 'none';
        document.body.appendChild(msg);

        // Round cancelled (e.g. entry-guard rejection / displaced flow).
        resolver(null);
        expect(app._deleteReauthGrant).toBeNull();
        expect(msg.style.display).toBe('none');

        // A real grant still shows the success copy.
        resolver('grant-x');
        expect(app._deleteReauthGrant).toBe('grant-x');
        expect(msg.style.display).toBe('block');
        expect(msg.textContent.trim().length).toBeGreaterThan(0);
    });
});

describe('startDeleteReauth resolver wiring (codex r8 F2)', () => {
    it('installs the resolver BEFORE starting the OAuth flow', async () => {
        let resolverAtCall = 'not-installed';
        app._oauthLogin = vi.fn(async () => {
            resolverAtCall = app._pendingDeleteReauthResolve;
        });
        app.startDeleteReauth({ id: 'github', provider_type: 'github' });
        expect(app._oauthLogin).toHaveBeenCalledWith(
            { id: 'github', provider_type: 'github' }, 'reauth:account-delete');
        // _oauthLogin binds the resolver at initiation; it must already be
        // THE new one when the call starts.
        expect(typeof resolverAtCall).toBe('function');
        app._pendingDeleteReauthResolve('grant-x');
        expect(app._deleteReauthGrant).toBe('grant-x');
    });
});

describe('Settings account deletion entry', () => {
    it('renders a distinct destructive action in Security settings', async () => {
        app._loadTotpStatus = vi.fn();
        await app._renderSecuritySettings(document.getElementById('settingsContent'));
        const button = document.querySelector('[data-settings-delete-account]');
        expect(button).not.toBeNull();
        expect(button.classList.contains('settings-danger-btn')).toBe(true);
        expect(document.getElementById('settDeleteArea')).not.toBeNull();
        expect(document.getElementById('settingsContent').textContent).toContain('This cannot be undone');
    });

    it('reveal renders the password field, TOTP only when enabled, and reauth providers in a native shell', async () => {
        app._loadTotpStatus = vi.fn();
        await app._renderSecuritySettings(document.getElementById('settingsContent'));
        app.api.mockImplementation(async (method, path) => {
            if (path === '/api/v1/user/profile') return { totp_enabled: true };
            if (path === '/api/v1/user/oauth-links') return [{ provider_id: 'github', id: 'link-1' }];
            throw new Error(`unexpected api ${method} ${path}`);
        });
        mockProviders();
        await app.revealDeleteArea();

        expect(document.getElementById('settDeletePassword')).not.toBeNull();
        expect(document.getElementById('settDeleteTotp')).not.toBeNull();
        const reauthButton = document.querySelector('button[data-delete-reauth-id="github"]');
        expect(reauthButton).not.toBeNull();
    });

    it('reveal omits the reauth leg for browser-target sessions', async () => {
        app._loadTotpStatus = vi.fn();
        await app._renderSecuritySettings(document.getElementById('settingsContent'));
        app._oauthCallbackTarget.mockReturnValue('browser');
        app.api.mockImplementation(async (method, path) => {
            if (path === '/api/v1/user/profile') return { totp_enabled: false };
            if (path === '/api/v1/user/oauth-links') return [{ provider_id: 'github', id: 'link-1' }];
            throw new Error(`unexpected api ${method} ${path}`);
        });
        mockProviders();
        await app.revealDeleteArea();

        expect(document.getElementById('settDeletePassword')).not.toBeNull();
        expect(document.getElementById('settDeleteTotp')).toBeNull();
        expect(document.querySelector('button[data-delete-reauth-id]')).toBeNull();
    });

    it('submit without password or grant explains what is missing and never calls the API', async () => {
        app._loadTotpStatus = vi.fn();
        await app._renderSecuritySettings(document.getElementById('settingsContent'));
        app.api.mockResolvedValue({});
        mockProviders();
        await app.revealDeleteArea();
        document.getElementById('settDeletePassword').value = '';

        await app.submitDeleteAccount();

        expect(app.api).not.toHaveBeenCalledWith('DELETE', '/api/v1/user/account', expect.anything());
        const msg = document.getElementById('settDeleteMsg');
        expect(msg.style.display).toBe('block');
        expect(msg.textContent).toContain('Enter your current password');
    });

    it('successful password deletion wipes the local identity and returns to sign-in', async () => {
        app._loadTotpStatus = vi.fn();
        await app._renderSecuritySettings(document.getElementById('settingsContent'));
        app.api.mockResolvedValue({ ok: true });
        mockProviders();
        await app.revealDeleteArea();
        document.getElementById('settDeletePassword').value = 'hunter2hunter2';

        await app.submitDeleteAccount();

        expect(app.api).toHaveBeenCalledWith('DELETE', '/api/v1/user/account', { password: 'hunter2hunter2' });
        expect(localStorage.getItem('omt_identity')).toBeNull();
        expect(localStorage.getItem('omt_known_hosts')).toBeNull();
        expect(sessionStorage.getItem('omt_crypto_ready')).toBeNull();
        expect(app.disconnectTerminal).toHaveBeenCalled();
        expect(app.showLogin).toHaveBeenCalled();
    });

    it('grant-based deletion sends the grant instead of a password', async () => {
        app._loadTotpStatus = vi.fn();
        await app._renderSecuritySettings(document.getElementById('settingsContent'));
        app.api.mockResolvedValue({ ok: true });
        mockProviders();
        await app.revealDeleteArea();
        app._deleteReauthGrant = 'one-shot-grant';
        document.getElementById('settDeletePassword').value = '';

        await app.submitDeleteAccount();

        expect(app.api).toHaveBeenCalledWith('DELETE', '/api/v1/user/account', { reauth_grant: 'one-shot-grant' });
        expect(app.showLogin).toHaveBeenCalled();
    });

    it('a consumed grant is not replayed after a failed confirmation (codex impl r1 P2-2)', async () => {
        app._loadTotpStatus = vi.fn();
        await app._renderSecuritySettings(document.getElementById('settingsContent'));

        const deleteBodies = [];
        const deleteResults = [
            { error: 'confirmation failed' }, // grant + wrong TOTP: consumed, rejected
            { ok: true }, // password + corrected TOTP: success
        ];
        app.api.mockImplementation(async (method, path, body) => {
            if (path === '/api/v1/user/profile') return { totp_enabled: true };
            if (path === '/api/v1/user/oauth-links') return [];
            if (method === 'DELETE' && path === '/api/v1/user/account') {
                deleteBodies.push(body);
                const result = deleteResults[deleteBodies.length - 1] || { ok: true };
                if (result.error) throw new Error(result.error);
                return result;
            }
            throw new Error(`unexpected api ${method} ${path}`);
        });
        mockProviders();
        await app.revealDeleteArea();
        app._deleteReauthGrant = 'one-shot-grant';

        // Attempt 1: the grant + a wrong TOTP code — the server consumed the
        // grant, then rejected the confirmation.
        document.getElementById('settDeletePassword').value = 'hunter2hunter2';
        document.getElementById('settDeleteTotp').value = '000000';
        await app.submitDeleteAccount();
        expect(deleteBodies[0]).toEqual({ reauth_grant: 'one-shot-grant', totp_code: '000000' });
        expect(localStorage.getItem('omt_identity')).toBe('secret-identity');

        // Attempt 2: corrected TOTP, no fresh reauth — the stale grant must
        // NOT be re-sent; the password leg takes over.
        document.getElementById('settDeleteTotp').value = '123456';
        await app.submitDeleteAccount();
        expect(deleteBodies[1]).toEqual({ password: 'hunter2hunter2', totp_code: '123456' });
        expect(localStorage.getItem('omt_identity')).toBeNull();
        expect(app.showLogin).toHaveBeenCalled();
    });

    it('failed confirmation keeps the local identity and surfaces the error', async () => {
        app._loadTotpStatus = vi.fn();
        await app._renderSecuritySettings(document.getElementById('settingsContent'));
        app.api.mockImplementation(async (method, path) => {
            if (path === '/api/v1/user/profile') return { totp_enabled: false };
            if (path === '/api/v1/user/oauth-links') return [];
            if (method === 'DELETE' && path === '/api/v1/user/account') {
                throw new Error('confirmation failed');
            }
            throw new Error(`unexpected api ${method} ${path}`);
        });
        mockProviders();
        await app.revealDeleteArea();
        document.getElementById('settDeletePassword').value = 'wrong-password';

        await app.submitDeleteAccount();

        expect(app.api).toHaveBeenCalledWith('DELETE', '/api/v1/user/account', { password: 'wrong-password' });
        expect(localStorage.getItem('omt_identity')).toBe('secret-identity');
        expect(app.showLogin).not.toHaveBeenCalled();
        const msg = document.getElementById('settDeleteMsg');
        expect(msg.style.display).toBe('block');
        expect(msg.textContent).toContain('confirmation failed');
    });
});

describe('OAuth-first set-password flow', () => {
    it('linked accounts render the set-password entry; unlinked do not', async () => {
        app.api.mockImplementation(async (method, path) => {
            if (path === '/api/v1/user/oauth-links') return [{ provider_id: 'github', id: 'link-1' }];
            throw new Error(`unexpected api ${method} ${path}`);
        });
        mockProviders();
        await app._renderLinkedSettings(document.getElementById('settingsContent'));
        expect(document.querySelector('[data-settings-oauth-set-password]')).not.toBeNull();

        app.api.mockImplementation(async (method, path) => {
            if (path === '/api/v1/user/oauth-links') return [];
            throw new Error(`unexpected api ${method} ${path}`);
        });
        await app._renderLinkedSettings(document.getElementById('settingsContent'));
        expect(document.querySelector('[data-settings-oauth-set-password]')).toBeNull();
    });

    it('prompts for a password, mints a reauth grant via the linked provider, and submits it', async () => {
        app.showPrompt.mockResolvedValueOnce('new-password-1');
        app.api.mockImplementation(async (method, path) => {
            if (path === '/api/v1/user/profile') return { totp_enabled: false };
            if (path === '/api/v1/user/oauth-links') return [{ provider_id: 'github', id: 'link-1' }];
            if (method === 'POST' && path === '/api/v1/user/password') return { ok: true };
            throw new Error(`unexpected api ${method} ${path}`);
        });
        mockProviders();
        app._oauthLogin.mockImplementation(async (provider, purpose) => {
            expect(purpose).toBe('reauth:set-password');
            expect(provider.id).toBe('github');
            // The OAuth popup completes → the exchange hands the grant to
            // the registered resolver (app.js wiring), mirrored here.
            const resolver = app._pendingOauthSetPasswordResolve;
            app._pendingOauthSetPasswordResolve = null;
            if (resolver) resolver('grant-123');
        });

        await app.setOauthPassword();

        expect(app.api).toHaveBeenCalledWith('POST', '/api/v1/user/password', {
            password: 'new-password-1',
            reauth_grant: 'grant-123',
        });
        expect(app.showLogin).toHaveBeenCalled();
    });

    it('a too-short password is rejected before any OAuth round trip', async () => {
        app.showPrompt.mockResolvedValue('short');
        app.api.mockResolvedValue({ totp_enabled: false });
        await app.setOauthPassword();
        expect(app._oauthLogin).not.toHaveBeenCalled();
        expect(app.api).not.toHaveBeenCalledWith('POST', '/api/v1/user/password', expect.anything());
    });

    it('collects the TOTP code when the profile has TOTP enabled (codex impl r1 P1-1)', async () => {
        app.showPrompt.mockResolvedValueOnce('new-password-1');
        app.showPrompt.mockResolvedValueOnce('123456');
        app.api.mockImplementation(async (method, path) => {
            if (path === '/api/v1/user/profile') return { totp_enabled: true };
            if (path === '/api/v1/user/oauth-links') return [{ provider_id: 'github', id: 'link-1' }];
            if (method === 'POST' && path === '/api/v1/user/password') return { ok: true };
            throw new Error(`unexpected api ${method} ${path}`);
        });
        mockProviders();
        app._oauthLogin.mockImplementation(async (provider, purpose) => {
            expect(purpose).toBe('reauth:set-password');
            // Ordering (codex impl r2): the TOTP prompt happens AFTER the
            // OAuth round trip so the code cannot go stale inside the
            // provider flow — only the password prompt has run so far.
            expect(app.showPrompt).toHaveBeenCalledTimes(1);
            const resolver = app._pendingOauthSetPasswordResolve;
            app._pendingOauthSetPasswordResolve = null;
            if (resolver) resolver('grant-totp');
        });

        await app.setOauthPassword();

        expect(app.showPrompt).toHaveBeenCalledTimes(2);
        expect(app.api).toHaveBeenCalledWith('POST', '/api/v1/user/password', {
            password: 'new-password-1',
            reauth_grant: 'grant-totp',
            totp_code: '123456',
        });
        expect(app.showLogin).toHaveBeenCalled();
    });
});
