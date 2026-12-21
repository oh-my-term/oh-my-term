import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { readSource } from './helpers/source.js';
import { JSDOM } from 'jsdom';

const utilsSource = readSource('js/utils.js');
const settingsSource = readSource('js/settings.js');

function deferred() {
    let resolve;
    let reject;
    const promise = new Promise((res, rej) => {
        resolve = res;
        reject = rej;
    });
    return { promise, resolve, reject };
}

function makeApp() {
    const src = `
        class SettingsApp {
            constructor() {
                this._username = 'demo';
                this._role = 'user';
                this.settingsTab = vi.fn();
                this.api = vi.fn();
                this._createIdentity = vi.fn();
                this._createProtectedIdentity = vi.fn();
                this._isIdentityEncrypted = vi.fn(() => false);
                // A1 informed-consent gate (7e01748): consent has its own
                // suite (identity_unprotected_confirm); here it would just
                // stand between the click and the dedup logic under test.
                this._confirmUnprotectedIdentity = vi.fn(async () => true);
                this._loadIdentity = vi.fn();
                this._serverOriginDisplay = vi.fn(() => 'https://example.com');
                this._identity = null;
                this.cryptoReady = false;
                this.t = (key) => key;
                this.tHtml = (key) => key;
            }
            ${utilsSource}
            _browserIdentityVersion() { return 'current'; }
            ${settingsSource}
        }
        return new SettingsApp();
    `;
    return new Function('vi', src)(vi);
}

describe('settings action duplicate-click guards', () => {
    let dom;
    let app;

    beforeEach(() => {
        dom = new JSDOM('<!doctype html><html><body><div id="settingsContent"></div></body></html>', {
            url: 'https://example.com',
        });
        globalThis.window = dom.window;
        globalThis.document = dom.window.document;
        globalThis.localStorage = dom.window.localStorage;
        globalThis.sessionStorage = dom.window.sessionStorage;
        app = makeApp();
        globalThis.app = app;
    });

    afterEach(() => {
        vi.restoreAllMocks();
        delete globalThis.window;
        delete globalThis.document;
        delete globalThis.localStorage;
        delete globalThis.sessionStorage;
        delete globalThis.app;
    });

    it('deduplicates rapid profile saves and keeps the button disabled until the request settles', async () => {
        const saveReq = deferred();
        app.api
            .mockResolvedValueOnce({ display_name: '', email: '' })
            .mockImplementationOnce(() => saveReq.promise);

        await app._renderProfileSettings(document.getElementById('settingsContent'));

        document.getElementById('settDisplayName').value = 'Alice';
        document.getElementById('settEmail').value = 'alice@example.com';
        const saveBtn = document.querySelector('[data-settings-profile-save]');
        expect(saveBtn).toBeTruthy();

        const first = app.saveProfile(saveBtn);
        const second = app.saveProfile(saveBtn);

        expect(app.api).toHaveBeenCalledTimes(2);
        expect(saveBtn.disabled).toBe(true);

        saveReq.resolve({});
        await first;
        await second;

        expect(app.api).toHaveBeenCalledTimes(2);
        expect(saveBtn.disabled).toBe(false);
    });

    it('deduplicates rapid identity creation clicks while key generation is pending', async () => {
        const createReq = deferred();
        app._createIdentity.mockImplementationOnce(() => createReq.promise);

        app._renderIdentitySettings(document.getElementById('settingsContent'));

        document.getElementById('identityName').value = 'demo@browser';
        const createBtn = document.querySelector('[data-settings-identity-create]');
        expect(createBtn).toBeTruthy();

        const first = app._identityCreate(createBtn);
        const second = app._identityCreate(createBtn);

        // A1 consent gate (7e01748): both calls park on the confirm await
        // BEFORE the exclusive lock exists; settle the microtasks before
        // asserting the dedup (the second caller must still lose the race
        // to the lock, not to the consent gate).
        await new Promise((resolve) => setTimeout(resolve, 0));

        expect(app._createIdentity).toHaveBeenCalledTimes(1);
        expect(createBtn.disabled).toBe(true);

        createReq.resolve();
        await first;
        await second;

        expect(createBtn.disabled).toBe(false);
    });
});
