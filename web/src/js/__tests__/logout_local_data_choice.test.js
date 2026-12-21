// @vitest-environment jsdom
// issue #16 B4-05: signing out used to leave every localStorage entry in
// place, including the browser identity private key and the trusted-device
// pins. The user must now explicitly choose "clear" or "keep" before the
// logout request is sent; cancel means nothing happens, Enter is not a
// choice, and a logout the server did not confirm leaves the data alone.
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { readSource } from './helpers/source.js';
import { createOmtI18n, OMT_I18N_DICTIONARIES } from '../i18n.js';

const appSource = readSource('js/app.js');
const settingsSource = readSource('js/settings.js');
const utilsSource = readSource('js/utils.js');
const backupSource = readSource('js/backup.js');
const cryptoSource = readSource('js/crypto.js');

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
            ${settingsSource}
            ${utilsSource}
            ${backupSource}
            ${cryptoSource}
        }
        return new Harness();
    `;
    return new Function(src)();
}

/** The 14 keys the audit found left behind after a sign-out, plus representative values. */
const LEFTOVER_KEYS = {
    omt_diag_hb: '{"t":1}',
    omt_known_hosts: '{"dev":{"fingerprint":"fp","pubkey_raw_b64":"AAAA"}}',
    omt_p2p_off_devices: '["dev"]',
    omt_identity: JSON.stringify({ public_key: 'ssh-ed25519 AAAA', private_key_jwk: { x: 'x' } }),
    omt_client_name: 'laptop',
    terminalDeviceUi: '{"dev":{"deviceGroups":[]}}',
    terminalGroupOrder: '["g"]',
    omt_claude_tui_wrap: '1',
    omt_startup_colors_v1: '{"colors":{}}',
    omt_reload_diag: '[{"t":"2026-11-24T00:00:00Z"}]',
    omt_onboarding_confirmed: '1',
    omt_diag_alive: '2026-11-24T00:00:00Z',
    omt_p2p_roam_migrated: '1',
    terminalSessionOrder: '["s"]',
};

function seedLocalData() {
    for (const [key, value] of Object.entries(LEFTOVER_KEYS)) localStorage.setItem(key, value);
    // A neighbouring app's data on the same origin must survive a clear.
    localStorage.setItem('some_other_app_setting', 'keep-me');
    localStorage.setItem('files_other_app', 'keep-me');
    localStorage.setItem('terminalOtherApp', 'keep-me');
    localStorage.setItem('theme', 'omt-theme');
    localStorage.setItem('omt_oauth_trust:https://example.test:provider', '{}');
}

function signedIn(app) {
    app._usesNativeJwtAuth = () => false;
    app.disconnectTerminal = vi.fn();
    app.showLogin = vi.fn();
    app._clearVerifiedAccountContext = vi.fn();
    app.refreshTimer = setInterval(vi.fn(), 1000);
    return app;
}

function dialog() {
    return document.querySelector('.modal-overlay');
}

function dialogButton(id) {
    return document.getElementById(id);
}

function pressEnterOnDialog() {
    dialog().querySelector('.modal-content').dispatchEvent(
        new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
}

function leftoverKeysPresent() {
    return Object.keys(LEFTOVER_KEYS).filter((key) => localStorage.getItem(key) !== null);
}

describe('logout keep/clear local data (issue #16 B4-05)', () => {
    beforeEach(() => {
        localStorage.clear();
        sessionStorage.clear();
        document.body.innerHTML = '';
    });
    afterEach(() => {
        vi.unstubAllGlobals();
        vi.useRealTimers();
    });

    it('asks before sending anything, and focuses the dialog rather than either choice', async () => {
        const app = signedIn(loadApp());
        app._fetch = vi.fn(async () => ({ ok: true, status: 200 }));


        const pending = app.doLogout();

        expect(app._fetch).not.toHaveBeenCalled();
        expect(dialog()).toBeTruthy();
        for (const id of ['_logoutChoiceClear', '_logoutChoiceKeep', '_logoutChoiceCancel']) {
            expect(dialogButton(id)).toBeTruthy();
        }
        // No default selection: Enter pressed with the dialog focused chooses nothing.
        expect(document.activeElement.tagName).not.toBe('BUTTON');

        pressEnterOnDialog();
        expect(app._fetch).not.toHaveBeenCalled();
        expect(dialog()).toBeTruthy();

        dialogButton('_logoutChoiceCancel').click();
        await pending;
    });

    it('"clear" signs out and removes every Oh My Term key, leaving other apps alone', async () => {
        seedLocalData();
        const app = signedIn(loadApp());
        app._identity = { privateKeyJwk: { kty: 'OKP' } };
        app._identityKey = {};
        app._credentialKey = {};
        app._cryptoReady = true;
        app._serverUrl = 'https://example.test';
        sessionStorage.setItem('omt_crypto_ready', '1');
        app._fetch = vi.fn(async () => ({ ok: true, status: 200 }));

        const pending = app.doLogout();
        dialogButton('_logoutChoiceClear').click();
        await pending;

        expect(app._fetch).toHaveBeenCalledWith('/auth/logout', { method: 'POST' });
        expect(leftoverKeysPresent()).toEqual([]);
        expect(localStorage.getItem('theme')).toBe('omt-theme');
        expect(localStorage.getItem('some_other_app_setting')).toBe('keep-me');
        expect(localStorage.getItem('files_other_app')).toBe('keep-me');
        expect(localStorage.getItem('terminalOtherApp')).toBe('keep-me');
        expect(localStorage.getItem('omt_oauth_trust:https://example.test:provider')).toBeNull();
        expect(app._identity).toBeNull();
        expect(app._identityKey).toBeNull();
        expect(app._credentialKey).toBeNull();
        expect(app._cryptoReady).toBe(false);
        expect(app._serverUrl).toBe('');
        expect(sessionStorage.getItem('omt_crypto_ready')).toBeNull();
        expect(app.showLogin).toHaveBeenCalledTimes(1);
        expect(app._clearVerifiedAccountContext).toHaveBeenCalledTimes(1);
        expect(app.disconnectTerminal).toHaveBeenCalledTimes(1);
    });

    it('clears only the owned user databases and waits for deletion before showing login', async () => {
        const databases = ['omt_trusted_devices', 'omt-rename-intent', 'omt_agent', 'omt_acp_history_v1', 'omt_split_history_v1'];
        const requests = [];
        const deleteDatabase = vi.fn(() => {
            const request = {};
            requests.push(request);
            return request;
        });
        vi.stubGlobal('indexedDB', { deleteDatabase });
        const app = signedIn(loadApp());
        app._fetch = vi.fn(async () => ({ ok: true, status: 200 }));
        app._retireAgentLocalData = vi.fn();

        const pending = app.doLogout();
        dialogButton('_logoutChoiceClear').click();
        await vi.waitFor(() => expect(requests).toHaveLength(databases.length), { interval: 1 });
        expect(deleteDatabase.mock.calls.flat()).toEqual(databases);
        expect(app._retireAgentLocalData).toHaveBeenCalledOnce();
        expect(app.showLogin).not.toHaveBeenCalled();

        for (const request of requests) request.onsuccess();
        await pending;
        expect(app.showLogin).toHaveBeenCalledOnce();
    });

    it('reports a failed database deletion and still signs out', async () => {
        vi.stubGlobal('indexedDB', {
            deleteDatabase: vi.fn(() => {
                const request = {};
                queueMicrotask(() => request.onerror());
                return request;
            }),
        });
        const app = signedIn(loadApp());
        app._fetch = vi.fn(async () => ({ ok: true, status: 200 }));
        app.showToast = vi.fn();
        const pending = app.doLogout();
        dialogButton('_logoutChoiceClear').click();
        await pending;
        expect(app.showLogin).toHaveBeenCalledOnce();
        expect(app.showToast).toHaveBeenCalledWith(app.t('logout_choice_clear_failed'), 15000);
    });

    it('"keep" signs out and leaves the data untouched', async () => {
        const deleteDatabase = vi.fn();
        vi.stubGlobal('indexedDB', { deleteDatabase });
        seedLocalData();
        const app = signedIn(loadApp());
        app._fetch = vi.fn(async () => ({ ok: true, status: 200 }));

        const pending = app.doLogout();
        dialogButton('_logoutChoiceKeep').click();
        await pending;

        expect(app._fetch).toHaveBeenCalledWith('/auth/logout', { method: 'POST' });
        expect(leftoverKeysPresent()).toEqual(Object.keys(LEFTOVER_KEYS));
        expect(deleteDatabase).not.toHaveBeenCalled();
        expect(app.showLogin).toHaveBeenCalledTimes(1);
    });

    it('applies the same local choice when signing out all devices', async () => {
        seedLocalData();
        const app = signedIn(loadApp());
        app._fetch = vi.fn(async () => ({ ok: true, status: 200 }));
        const pending = app.logoutAllDevices(document.createElement('button'));
        expect(dialog().textContent).toContain(app.t('settings_logout_all_confirm'));
        expect(app._fetch).not.toHaveBeenCalled();
        dialogButton('_logoutChoiceClear').click();
        await pending;
        expect(app._fetch).toHaveBeenCalledWith('/api/v1/user/logout-all', { method: 'POST' });
        expect(leftoverKeysPresent()).toEqual([]);
    });

    it('an expired session cancels an open logout choice', async () => {
        const app = signedIn(loadApp());
        app.showLogin = Object.getPrototypeOf(app).showLogin;
        document.body.innerHTML = '<div id="terminalView"></div><div id="loginView"></div>';
        app._hideStartupLoading = vi.fn();
        app._updateSoftKeyboardVisibility = vi.fn();
        app._renderLoginForm = vi.fn();
        app._consumeLoginUrlStateAndShowOauthNotice = vi.fn();
        app._fetch = vi.fn(async () => ({ ok: false, status: 401 }));
        const pending = app.doLogout();
        await app.api('GET', '/api/v1/user/profile');
        await pending;
        expect(dialog()).toBeNull();
        expect(app._logoutInFlight).toBe(false);
        expect(app._fetch).toHaveBeenCalledTimes(1);
        expect(app._renderLoginForm).toHaveBeenCalledOnce();
        clearInterval(app.refreshTimer);
    });

    it('a key generation started before cleanup cannot restore browser identity', async () => {
        const app = signedIn(loadApp());
        let finishKeyGeneration;
        app._generateIdentityKey = () => new Promise(resolve => { finishKeyGeneration = resolve; });
        const creating = app._createIdentity('test');
        const rejected = expect(creating).rejects.toThrow('login flow superseded');
        app._fetch = vi.fn(async () => ({ ok: true, status: 200 }));
        const pending = app.doLogout();
        dialogButton('_logoutChoiceClear').click();
        await pending;
        finishKeyGeneration({ publicKey: 'test', privateKeyJwk: {} });
        await rejected;
        expect(app._identity).toBeNull();
        expect(localStorage.getItem('omt_identity')).toBeNull();
    });

    it('rejects a stale key operation before the other tab’s storage event is delivered', async () => {
        const app = signedIn(loadApp());
        let finishKeyGeneration;
        app._generateIdentityKey = () => new Promise(resolve => { finishKeyGeneration = resolve; });
        const creating = app._createIdentity('test');
        const rejected = expect(creating).rejects.toThrow('login flow superseded');
        localStorage.setItem('omt_browser_identity_reset', 'new-browser-identity-generation');
        finishKeyGeneration({ publicKey: 'test', privateKeyJwk: {} });
        await rejected;
        expect(localStorage.getItem('omt_identity')).toBeNull();
        clearInterval(app.refreshTimer);
    });

    it('removes the old identity before publishing the new generation', async () => {
        seedLocalData();
        const app = signedIn(loadApp());
        app._fetch = vi.fn(async () => ({ ok: true, status: 200 }));
        const publish = app._publishBrowserIdentityReset.bind(app);
        const observed = vi.fn();
        app._publishBrowserIdentityReset = () => {
            observed(localStorage.getItem('omt_identity'));
            return publish();
        };
        const pending = app.doLogout();
        dialogButton('_logoutChoiceClear').click();
        await pending;
        expect(observed).toHaveBeenCalledExactlyOnceWith(null);
        expect(localStorage.getItem('omt_browser_identity_reset')).toBeTruthy();
    });

    it('reports storage errors after sign-out while dropping the in-memory key', async () => {
        seedLocalData();
        localStorage.setItem('omt_browser_identity_reset', 'previous-generation');
        const app = signedIn(loadApp());
        app._identity = { privateKeyJwk: {} };
        app._fetch = vi.fn(async () => ({ ok: true, status: 200 }));
        app.showToast = vi.fn();
        const removeItem = Storage.prototype.removeItem;
        const remove = vi.spyOn(Storage.prototype, 'removeItem').mockImplementation(function (key) {
            if (key === 'omt_identity') throw new DOMException('Storage unavailable', 'SecurityError');
            return removeItem.call(this, key);
        });
        try {
            const pending = app.doLogout();
            dialogButton('_logoutChoiceClear').click();
            await pending;
            expect(app._identity).toBeNull();
            expect(localStorage.getItem('omt_identity')).toBeTruthy();
            expect(localStorage.getItem('omt_browser_identity_reset')).toBe('previous-generation');
            expect(app.showLogin).toHaveBeenCalledOnce();
            expect(app.showToast).toHaveBeenCalledWith(app.t('logout_choice_clear_failed'), 15000);
        } finally {
            remove.mockRestore();
        }
    });

    it('preserves a quoted confirmation title as the accessible name', async () => {
        const app = signedIn(loadApp());
        const title = 'Continue with "Example"';
        const pending = app.showConfirm(title, 'Continue?');
        const confirmation = dialog();
        expect(confirmation.querySelector('[role="dialog"]').getAttribute('aria-label')).toBe(title);
        confirmation.querySelector('.modal-content button').click();
        await pending;
        clearInterval(app.refreshTimer);
    });

    it('cancel sends no request and keeps both the session and the data', async () => {
        seedLocalData();
        const app = signedIn(loadApp());
        app._fetch = vi.fn(async () => ({ ok: true, status: 200 }));

        const pending = app.doLogout();
        dialogButton('_logoutChoiceCancel').click();
        await pending;

        expect(app._fetch).not.toHaveBeenCalled();
        expect(leftoverKeysPresent()).toEqual(Object.keys(LEFTOVER_KEYS));
        expect(app.showLogin).not.toHaveBeenCalled();
        expect(app.disconnectTerminal).not.toHaveBeenCalled();
        expect(app._clearVerifiedAccountContext).not.toHaveBeenCalled();
        expect(app.refreshTimer).toBeTruthy();
        expect(dialog()).toBeNull();
    });

    it('Escape cancels like the cancel button (no request, no teardown)', async () => {
        const app = signedIn(loadApp());
        app._fetch = vi.fn(async () => ({ ok: true, status: 200 }));

        const pending = app.doLogout();
        dialog().querySelector('.modal-content').dispatchEvent(
            new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
        await pending;

        expect(app._fetch).not.toHaveBeenCalled();
        expect(app.showLogin).not.toHaveBeenCalled();
        expect(dialog()).toBeNull();
    });

    it('a logout the server refused does not clear, even after "clear" was chosen', async () => {
        seedLocalData();
        const app = signedIn(loadApp());
        app._fetch = vi.fn(async () => ({ ok: false, status: 403 }));
        app.showToast = vi.fn();

        const pending = app.doLogout();
        dialogButton('_logoutChoiceClear').click();
        await pending;

        expect(app._fetch).toHaveBeenCalledTimes(1);
        expect(leftoverKeysPresent()).toEqual(Object.keys(LEFTOVER_KEYS));
        expect(app.showToast).toHaveBeenCalledTimes(1);
        expect(app.showLogin).not.toHaveBeenCalled();
    });

    it('an unreachable logout does not clear either', async () => {
        seedLocalData();
        const app = signedIn(loadApp());
        app._fetch = vi.fn(async () => {
            throw new TypeError('Failed to fetch');
        });
        app.showToast = vi.fn();

        const pending = app.doLogout();
        dialogButton('_logoutChoiceClear').click();
        await pending;

        expect(leftoverKeysPresent()).toEqual(Object.keys(LEFTOVER_KEYS));
        expect(app.showToast).toHaveBeenCalledTimes(1);
        expect(app.showLogin).not.toHaveBeenCalled();
    });

    it('a second click while the dialog is open does not open a second dialog or send anything', async () => {
        const app = signedIn(loadApp());
        app._fetch = vi.fn(async () => ({ ok: true, status: 200 }));

        const first = app.doLogout();
        const second = app.doLogout();
        await second;

        expect(document.querySelectorAll('.modal-overlay').length).toBe(1);
        dialogButton('_logoutChoiceCancel').click();
        await first;
        expect(app._fetch).not.toHaveBeenCalled();
        // The guard is released: a later sign-out asks again.
        const later = app.doLogout();
        expect(document.querySelectorAll('.modal-overlay').length).toBe(1);
        dialogButton('_logoutChoiceCancel').click();
        await later;
    });

    it('the choice wording exists in both languages and describes both outcomes', () => {
        for (const lang of ['en', 'zh']) {
            const i18n = createOmtI18n(OMT_I18N_DICTIONARIES, {
                storage: null,
                navigator: { language: lang },
            });
            i18n.setLanguage(lang);
            for (const key of ['logout_choice_title', 'logout_choice_body', 'logout_choice_clear_desc',
                'logout_choice_keep_desc', 'logout_choice_clear', 'logout_choice_keep']) {
                expect(i18n.t(key), `${lang}:${key}`).not.toBe(key);
            }
            expect(i18n.t('logout_choice_clear_desc')).toContain(lang === 'zh' ? '身份密钥' : 'identity key');
            expect(i18n.t('logout_choice_keep_desc')).toContain(lang === 'zh' ? '沿用你的身份' : 'use your identity');
        }
    });
});
