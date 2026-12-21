// @vitest-environment jsdom
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { readSource } from './helpers/source.js';
import { createOmtI18n, OMT_I18N_DICTIONARIES } from '../i18n.js';

// issue #16 W1-02: a link flow used to start without the per-flow nonce, so
// omts could only tell "some browser redeemed this link state", never
// "the browser that started it". omts now requires the initiating account's
// session for an unsealed link exchange; the page seals the nonce as well
// (like login), so the callback page / in-shell exchange is redeemed on the
// nonce alone — mirror mode drops the session cookie. The system-browser
// link flow keeps its poll-credential binding and sends no nonce.
const appSource = readSource('js/app.js');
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
        <div id="terminalView" style="display:none"></div>
        <div id="settingsView" style="display:none"></div>
        <div id="loginView"></div>
        <div id="softKeyboard" style="display:none"></div>
    `;
}

function jsonResponse(status, body) {
    return { status, ok: status >= 200 && status < 300, json: async () => body };
}

function hostInvokeStub() {
    const calls = [];
    const invoke = vi.fn(async (cmd, args) => {
        calls.push({ cmd, args });
        return null;
    });
    return { invoke, calls };
}

function stubLocation() {
    const assign = vi.fn();
    Object.defineProperty(window, 'location', {
        configurable: true,
        value: {
            href: 'https://tauri.localhost/terminal.html',
            origin: 'https://tauri.localhost',
            pathname: '/terminal.html',
            assign,
        },
    });
    return assign;
}

function trustStub() {
    return {
        validateOAuthAuthorizeUrl: (url, opts) => ({
            authorizeUrl: url,
            authorizationHost: 'login.dingtalk.com',
            ...opts,
        }),
        oauthTrustStorageKey: (base, id) => `trust:${base}:${id}`,
        oauthTrustFingerprint: d => ({ host: d.authorizationHost }),
        requiresOAuthTrustConfirmation: () => false,
    };
}

const DINGTALK = {
    id: 'dingtalk',
    provider_type: 'dingtalk',
    display_name: 'DingTalk',
    native_callback_supported: false,
    native_callback_registered: false,
};

const GOOGLE = {
    id: 'google',
    provider_type: 'google',
    display_name: 'Google',
    native_callback_supported: false,
    native_callback_registered: false,
};

describe('oauth link flow seals the per-flow nonce (issue #16 W1-02)', () => {
    beforeEach(() => {
        localStorage.clear();
        sessionStorage.clear();
        setupDom();
    });

    afterEach(() => {
        vi.useRealTimers();
        delete window.__omtShellBridge;
    });

    it('an in-page link flow sends the nonce with init and with the exchange', async () => {
        const app = loadApp();
        app._oauthCallbackTarget = () => 'android';
        app._serverUrl = 'https://api.example.com';
        app._hostInvoke = hostInvokeStub().invoke;
        window.__omtOAuthTrust = trustStub();
        stubLocation();

        let initState = null;
        let initNonce = null;
        app._fetch = vi.fn(async (url, opts) => {
            const body = JSON.parse(opts.body);
            if (url.endsWith('/api/v1/user/oauth-links/init')) {
                expect(body.callback_target).toBe('android');
                initNonce = body.flow_nonce;
                initState = body.state;
                return jsonResponse(200, {
                    state: body.state,
                    callback_target: 'android',
                    authorize_url: 'https://login.dingtalk.com/oauth2/auth?x=1',
                    callback_url: 'https://tauri.localhost/oauth-callback/dingtalk',
                });
            }
            if (url.endsWith('/api/v1/auth/oauth/exchange')) {
                // The shell intercepts the callback navigation and omta
                // exchanges in place: the same nonce must come back.
                expect(body.flow_nonce).toBe(initNonce);
                return jsonResponse(200, { linked: true, provider_id: 'dingtalk' });
            }
            throw new Error('unexpected fetch: ' + url);
        });

        await app._oauthLogin(DINGTALK, 'link');
        expect(app._fetch).toHaveBeenCalledTimes(1);
        expect(initNonce).toMatch(/^[0-9a-f]{64}$/);
        expect(app._readOAuthFlowNonce(initState)).toBe(initNonce);

        await app._exchangeOAuthCallback('dingtalk', 'link', { code: 'provider-code', state: initState });
        expect(app._fetch).toHaveBeenCalledTimes(2);
    });

    it('a system-browser link flow sends no nonce (poll credential binds it instead)', async () => {
        vi.useFakeTimers();
        const app = loadApp();
        app._oauthCallbackTarget = () => 'android';
        app._serverUrl = 'https://api.example.com';
        app._hostInvoke = hostInvokeStub().invoke;
        window.__omtOAuthTrust = trustStub();
        stubLocation();

        const initBodies = [];
        app._fetch = vi.fn(async (url, opts) => {
            if (url.endsWith('/api/v1/user/oauth-links/init')) {
                initBodies.push(JSON.parse(opts.body));
                return jsonResponse(200, {
                    state: 'c'.repeat(64),
                    callback_target: 'system-browser',
                    authorize_url: 'https://accounts.google.com/o/oauth2/v2/auth?client_id=x',
                    callback_url: 'https://api.example.com/oauth-callback/google',
                    poll_token: 'sealed-poll-token',
                });
            }
            if (url.endsWith('/api/v1/auth/oauth/poll')) {
                return jsonResponse(200, { status: 'ok', purpose: 'link', linked: true, provider_id: 'google' });
            }
            throw new Error('unexpected fetch: ' + url);
        });

        const flow = app._oauthLogin(GOOGLE, 'link');
        await vi.advanceTimersByTimeAsync(1600);
        await flow;

        expect(initBodies).toHaveLength(1);
        expect(initBodies[0].callback_target).toBe('system-browser');
        expect(initBodies[0].flow_nonce).toBeUndefined();
        expect(sessionStorage.length).toBe(0);
    });
});
