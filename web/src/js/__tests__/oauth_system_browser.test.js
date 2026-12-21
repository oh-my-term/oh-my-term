// @vitest-environment jsdom
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { readSource } from './helpers/source.js';
import { createOmtI18n, OMT_I18N_DICTIONARIES } from '../i18n.js';

// Google on mobile shells rides the system-browser flow (plan B): the
// authorize page opens in the real browser via open_external_url, the shell
// page stays alive and claims the parked JWT by polling omts. Feishu rides
// the same flow (an embedded webview traps the authorize page — universal
// links are dead there — so the native Feishu app could never be pulled up).
// DingTalk keeps the in-webview callback (tauri.localhost navigation), and
// desktop/browser targets are untouched.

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

const STATE = 'a'.repeat(64);
const AUTHORIZE_URL = 'https://accounts.google.com/o/oauth2/v2/auth?client_id=x';

function trustStub() {
    return {
        validateOAuthAuthorizeUrl: (url, opts) => ({
            authorizeUrl: url,
            authorizationHost: 'accounts.google.com',
            ...opts,
        }),
        oauthTrustStorageKey: (base, id) => `trust:${base}:${id}`,
        oauthTrustFingerprint: d => ({ host: d.authorizationHost }),
        requiresOAuthTrustConfirmation: () => false,
    };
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

const GOOGLE = {
    id: 'google',
    provider_type: 'google',
    display_name: 'Google',
    native_callback_supported: false,
    native_callback_registered: false,
};

const DINGTALK = {
    id: 'dingtalk',
    provider_type: 'dingtalk',
    display_name: 'DingTalk',
    native_callback_supported: false,
    native_callback_registered: false,
};

const FEISHU = {
    id: 'feishu',
    provider_type: 'feishu',
    display_name: 'Feishu',
    native_callback_supported: false,
    native_callback_registered: false,
};

const GITHUB = {
    id: 'github',
    provider_type: 'github',
    display_name: 'GitHub',
    native_callback_supported: false,
    native_callback_registered: false,
};

describe('oauth system-browser flow (plan B)', () => {
    beforeEach(() => {
        localStorage.clear();
        sessionStorage.clear();
        setupDom();
    });

    afterEach(() => {
        vi.useRealTimers();
        delete window.__omtShellBridge;
    });

    it('maps mobile shell platforms to distinct callback targets', () => {
        const app = loadApp();
        app._shellInfo = { mobile_shell: true, platform: 'ios' };
        expect(app._oauthCallbackTarget()).toBe('ios');
        app._shellInfo = { mobile_shell: true, platform: 'android' };
        expect(app._oauthCallbackTarget()).toBe('android');
        app._shellInfo = { mobile_shell: true };
        expect(app._oauthCallbackTarget()).toBe('android');
        app._shellInfo = { desktop_shell: true };
        expect(app._oauthCallbackTarget()).toBe('desktop');
        app._shellInfo = null;
        expect(app._oauthCallbackTarget()).toBe('browser');
    });

    it('sends google sign-in to the system browser and claims the result by polling', async () => {
        vi.useFakeTimers();
        const app = loadApp();
        app._oauthCallbackTarget = () => 'android';
        app._serverUrl = 'https://api.example.com';
        const host = hostInvokeStub();
        app._hostInvoke = host.invoke;
        window.__omtOAuthTrust = trustStub();
        const assign = stubLocation();
        const showLoginError = vi.fn();
        app._showLoginError = showLoginError;
        app.showTerminal = vi.fn();
        app.testAuth = vi.fn(async () => true);
        app._oauthFlowGuardUntil = 0;

        const initCalls = [];
        const pollCalls = [];
        let initResponse = null;
        app._fetch = vi.fn(async (url, opts) => {
            if (url.endsWith('/api/v1/auth/oauth/init')) {
                const body = JSON.parse(opts.body);
                initCalls.push(body);
                // system-browser: the state is server-minted — the client
                // must NOT send one (codex r1 P1-1).
                expect(body.state).toBeUndefined();
                initResponse = {
                    state: 'b'.repeat(64),
                    callback_target: 'system-browser',
                    authorize_url: AUTHORIZE_URL,
                    callback_url: 'https://api.example.com/oauth-callback/google',
                    poll_token: 'sealed-poll-token',
                };
                return jsonResponse(200, initResponse);
            }
            if (url.endsWith('/api/v1/auth/oauth/poll')) {
                pollCalls.push(JSON.parse(opts.body));
                return jsonResponse(200, {
                    jwt_token: 'jwt-abc',
                    user: { id: 'u1', username: 'alice', role: 'user' },
                });
            }
            throw new Error('unexpected fetch: ' + url);
        });

        const flow = app._oauthLogin(GOOGLE, 'login');
        await vi.advanceTimersByTimeAsync(1600);
        await flow;

        expect(initCalls).toHaveLength(1);
        expect(initCalls[0].callback_target).toBe('system-browser');
        expect(showLoginError).not.toHaveBeenCalled();
        const open = host.calls.find(c => c.cmd === 'open_external_url');
        expect(open).toBeDefined();
        expect(open.args.url).toBe(AUTHORIZE_URL);
        expect(pollCalls).toEqual([
            { state: initResponse.state, poll_token: 'sealed-poll-token' },
        ]);
        expect(assign).not.toHaveBeenCalled();
        expect(localStorage.getItem('omt_jwt_token')).toBe('jwt-abc');
        expect(app.showTerminal).toHaveBeenCalled();
        expect(app._oauthFlowGuardUntil).toBe(0);
    });

    it('routes the authorize handoff through open_oauth_session when the shell advertises it', async () => {
        vi.useFakeTimers();
        const app = loadApp();
        app._shellInfo = { mobile_shell: true, platform: 'ios', oauth_session: true };
        app._oauthCallbackTarget = () => 'ios';
        app._serverUrl = 'https://api.example.com';
        const host = hostInvokeStub();
        app._hostInvoke = host.invoke;
        window.__omtOAuthTrust = trustStub();
        stubLocation();
        app._showLoginError = vi.fn();
        app.showTerminal = vi.fn();
        app.testAuth = vi.fn(async () => true);
        app._oauthFlowGuardUntil = 0;

        app._fetch = vi.fn(async (url, opts) => {
            if (url.endsWith('/api/v1/auth/oauth/init')) {
                const body = JSON.parse(opts.body);
                return jsonResponse(200, {
                    state: 'f'.repeat(64),
                    callback_target: 'system-browser',
                    authorize_url: AUTHORIZE_URL,
                    callback_url: 'https://api.example.com/oauth-callback/google',
                    poll_token: 'auto-return-token',
                });
            }
            if (url.endsWith('/api/v1/auth/oauth/poll')) {
                return jsonResponse(200, {
                    jwt_token: 'jwt-auto',
                    user: { id: 'u4', username: 'dave', role: 'user' },
                });
            }
            throw new Error('unexpected fetch: ' + url);
        });

        const flow = app._oauthLogin(GOOGLE, 'login');
        await vi.advanceTimersByTimeAsync(1600);
        await flow;

        // ASWAS surface instead of SFSafariViewController — the callback
        // page's scheme hop then collapses it automatically.
        const open = host.calls.find(c => c.cmd === 'open_oauth_session');
        expect(open).toBeDefined();
        expect(open.args.url).toBe(AUTHORIZE_URL);
        expect(host.calls.find(c => c.cmd === 'open_external_url')).toBeUndefined();
        expect(localStorage.getItem('omt_jwt_token')).toBe('jwt-auto');
    });

    it('keeps dingtalk on the in-webview callback path', async () => {
        const app = loadApp();
        app._oauthCallbackTarget = () => 'android';
        app._serverUrl = 'https://api.example.com';
        const host = hostInvokeStub();
        app._hostInvoke = host.invoke;
        window.__omtOAuthTrust = trustStub();
        const assign = stubLocation();
        app._fetch = vi.fn(async (url, opts) => {
            expect(url.endsWith('/api/v1/auth/oauth/init')).toBe(true);
            const body = JSON.parse(opts.body);
            expect(body.callback_target).toBe('android');
            return jsonResponse(200, {
                state: body.state,
                callback_target: 'android',
                authorize_url: 'https://login.dingtalk.com/oauth2/auth?x=1',
                callback_url: 'https://api.example.com/oauth-callback/dingtalk',
            });
        });

        await app._oauthLogin(DINGTALK, 'login');

        expect(app._hostInvoke).toHaveBeenCalledWith('prepare_oauth_callback', expect.any(Object));
        expect(assign).toHaveBeenCalledWith('https://login.dingtalk.com/oauth2/auth?x=1');
        expect(host.calls.find(c => c.cmd === 'open_external_url')).toBeUndefined();
    });

    it('sends feishu sign-in to the system browser so the native app can be pulled up', async () => {
        vi.useFakeTimers();
        const app = loadApp();
        app._oauthCallbackTarget = () => 'ios';
        app._serverUrl = 'https://api.example.com';
        const host = hostInvokeStub();
        app._hostInvoke = host.invoke;
        window.__omtOAuthTrust = trustStub();
        const assign = stubLocation();
        app._showLoginError = vi.fn();
        app.showTerminal = vi.fn();
        app.testAuth = vi.fn(async () => true);
        app._oauthFlowGuardUntil = 0;

        const FEISHU_AUTHORIZE_URL = 'https://accounts.feishu.cn/open-apis/authen/v1/authorize?app_id=x';
        let initResponse = null;
        app._fetch = vi.fn(async (url, opts) => {
            if (url.endsWith('/api/v1/auth/oauth/init')) {
                const body = JSON.parse(opts.body);
                expect(body.callback_target).toBe('system-browser');
                initResponse = {
                    state: 'c'.repeat(64),
                    callback_target: 'system-browser',
                    authorize_url: FEISHU_AUTHORIZE_URL,
                    callback_url: 'https://api.example.com/oauth-callback/feishu',
                    poll_token: 'feishu-poll-token',
                };
                return jsonResponse(200, initResponse);
            }
            if (url.endsWith('/api/v1/auth/oauth/poll')) {
                return jsonResponse(200, {
                    jwt_token: 'jwt-feishu',
                    user: { id: 'u2', username: 'bob', role: 'user' },
                });
            }
            throw new Error('unexpected fetch: ' + url);
        });

        const flow = app._oauthLogin(FEISHU, 'login');
        await vi.advanceTimersByTimeAsync(1600);
        await flow;

        const open = host.calls.find(c => c.cmd === 'open_external_url');
        expect(open).toBeDefined();
        expect(open.args.url).toBe(FEISHU_AUTHORIZE_URL);
        expect(assign).not.toHaveBeenCalled();
        expect(localStorage.getItem('omt_jwt_token')).toBe('jwt-feishu');
    });

    it('sends github sign-in to the system browser (in-webview trap has no close button)', async () => {
        vi.useFakeTimers();
        const app = loadApp();
        app._oauthCallbackTarget = () => 'ios';
        app._serverUrl = 'https://api.example.com';
        const host = hostInvokeStub();
        app._hostInvoke = host.invoke;
        window.__omtOAuthTrust = trustStub();
        const assign = stubLocation();
        app._showLoginError = vi.fn();
        app.showTerminal = vi.fn();
        app.testAuth = vi.fn(async () => true);
        app._oauthFlowGuardUntil = 0;

        const GITHUB_AUTHORIZE_URL = 'https://github.com/login/oauth/authorize?client_id=x';
        app._fetch = vi.fn(async (url, opts) => {
            if (url.endsWith('/api/v1/auth/oauth/init')) {
                const body = JSON.parse(opts.body);
                expect(body.callback_target).toBe('system-browser');
                return jsonResponse(200, {
                    state: 'd'.repeat(64),
                    callback_target: 'system-browser',
                    authorize_url: GITHUB_AUTHORIZE_URL,
                    callback_url: 'https://api.example.com/oauth-callback/github',
                    poll_token: 'github-poll-token',
                });
            }
            if (url.endsWith('/api/v1/auth/oauth/poll')) {
                return jsonResponse(200, {
                    jwt_token: 'jwt-github',
                    user: { id: 'u3', username: 'carol', role: 'user' },
                });
            }
            throw new Error('unexpected fetch: ' + url);
        });

        const flow = app._oauthLogin(GITHUB, 'login');
        await vi.advanceTimersByTimeAsync(1600);
        await flow;

        const open = host.calls.find(c => c.cmd === 'open_external_url');
        expect(open).toBeDefined();
        expect(open.args.url).toBe(GITHUB_AUTHORIZE_URL);
        expect(assign).not.toHaveBeenCalled();
        expect(localStorage.getItem('omt_jwt_token')).toBe('jwt-github');
    });

    it('the waiting hint carries a cancel that releases the flow guard', async () => {
        vi.useFakeTimers();
        const app = loadApp();
        app._oauthCallbackTarget = () => 'ios';
        app._serverUrl = 'https://api.example.com';
        const host = hostInvokeStub();
        app._hostInvoke = host.invoke;
        window.__omtOAuthTrust = trustStub();
        stubLocation();
        app._showLoginError = vi.fn();
        app.testAuth = vi.fn(async () => true);
        app._oauthFlowGuardUntil = 0;

        const hints = [];
        app._showLoginHint = (hint, opts) => hints.push({ hint, opts });
        app._fetch = vi.fn(async (url, opts) => {
            if (url.endsWith('/api/v1/auth/oauth/init')) {
                const body = JSON.parse(opts.body);
                return jsonResponse(200, {
                    state: 'e'.repeat(64),
                    callback_target: 'system-browser',
                    authorize_url: 'https://github.com/login/oauth/authorize?client_id=x',
                    callback_url: 'https://api.example.com/oauth-callback/github',
                    poll_token: 'github-poll-token',
                });
            }
            if (url.endsWith('/api/v1/auth/oauth/poll')) {
                return jsonResponse(204);
            }
            throw new Error('unexpected fetch: ' + url);
        });

        const flow = app._oauthLogin(GITHUB, 'login');
        await vi.advanceTimersByTimeAsync(2000);

        // Flow is mid-poll: guard up, hint shown with a cancel action.
        expect(app._oauthFlowGuardUntil).toBeGreaterThan(Date.now());
        expect(hints).toHaveLength(1);
        expect(hints[0].opts.actionLabel).toBe('Cancel sign-in');
        hints[0].opts.onAction();
        // Cancel bumps the generation and releases the guard immediately.
        expect(app._oauthFlowGuardUntil).toBe(0);
        // The loop wakes from its backoff sleep, sees a stale generation,
        // and returns (resolves without applying any sign-in result).
        await vi.advanceTimersByTimeAsync(20000);
        await flow;
        expect(localStorage.getItem('omt_jwt_token')).toBeNull();
    });

    it('fails fast when the init response lacks a poll token', async () => {
        const app = loadApp();
        app._oauthCallbackTarget = () => 'ios';
        app._serverUrl = 'https://api.example.com';
        const host = hostInvokeStub();
        app._hostInvoke = host.invoke;
        window.__omtOAuthTrust = trustStub();
        stubLocation();
        const showLoginError = vi.fn();
        app._showLoginError = showLoginError;
        app._fetch = vi.fn(async (url, opts) => {
            const body = JSON.parse(opts.body);
            return jsonResponse(200, {
                // Server-minted state so the ONLY failure is the missing
                // poll token (this test pins that check specifically).
                state: body.state || 'b'.repeat(64),
                callback_target: 'system-browser',
                authorize_url: AUTHORIZE_URL,
                callback_url: 'https://api.example.com/oauth-callback/google',
            });
        });

        await app._oauthLogin(GOOGLE, 'login');

        expect(host.calls.find(c => c.cmd === 'open_external_url')).toBeUndefined();
        expect(showLoginError).toHaveBeenCalled();
    });

    it('surfaces a failed poll and resets the flow guard', async () => {
        vi.useFakeTimers();
        const app = loadApp();
        app._serverUrl = 'https://api.example.com';
        app._hostInvoke = hostInvokeStub().invoke;
        app.showToast = vi.fn();
        app._fetch = vi.fn(async url => {
            expect(url.endsWith('/api/v1/auth/oauth/poll')).toBe(true);
            return jsonResponse(403, { error: 'poll token invalid' });
        });

        const flow = app._runSystemBrowserOAuth(
            { poll_token: 'sealed' }, STATE, AUTHORIZE_URL);
        const assertion = expect(flow).rejects.toThrow(/could not be verified|校验失败/);
        await vi.advanceTimersByTimeAsync(1600);
        await assertion;
        expect(app._oauthFlowGuardUntil).toBe(0);
    });

    // issue #16 W1-01: omts pins the parked result to the network the
    // exchange ran on. A poll refused for another network is not a glitch
    // the user should blindly retry — it gets its own message.
    it('a poll refused for another network gets its own message', async () => {
        vi.useFakeTimers();
        const app = loadApp();
        app._serverUrl = 'https://api.example.com';
        app._hostInvoke = hostInvokeStub().invoke;
        app.showToast = vi.fn();
        app._fetch = vi.fn(async url => {
            expect(url.endsWith('/api/v1/auth/oauth/poll')).toBe(true);
            return jsonResponse(403, { error: 'poll origin mismatch' });
        });

        const flow = app._runSystemBrowserOAuth(
            { poll_token: 'sealed' }, STATE, AUTHORIZE_URL);
        const assertion = expect(flow).rejects.toThrow(/different network|不同的网络/);
        await vi.advanceTimersByTimeAsync(1600);
        await assertion;
        expect(app._oauthFlowGuardUntil).toBe(0);
    });

    // issue #16 W1-01: a system-browser link is committed by the poll. The
    // exchange in the other browser already said "return to the app", so a
    // declined claim only surfaces here — with its reason.
    it('a link claim the server declined is reported with its reason', async () => {
        vi.useFakeTimers();
        const app = loadApp();
        app._serverUrl = 'https://api.example.com';
        app._hostInvoke = hostInvokeStub().invoke;
        app.showToast = vi.fn();
        app._fetch = vi.fn(async url => {
            expect(url.endsWith('/api/v1/auth/oauth/poll')).toBe(true);
            return jsonResponse(200, {
                status: 'ok', purpose: 'link', linked: false,
                reason: 'session_revoked', provider_id: 'google',
            });
        });

        const flow = app._runSystemBrowserOAuth(
            { poll_token: 'sealed' }, STATE, AUTHORIZE_URL);
        const assertion = expect(flow).rejects.toThrow(/no longer valid|已失效/);
        await vi.advanceTimersByTimeAsync(1600);
        await assertion;
        expect(app._oauthFlowGuardUntil).toBe(0);
    });

    // codex r2: the claim re-checks the provider too — one disabled or
    // removed between consent and claim must not leave a live binding.
    it('a link claim refused because the provider is gone says so', async () => {
        vi.useFakeTimers();
        const app = loadApp();
        app._serverUrl = 'https://api.example.com';
        app._hostInvoke = hostInvokeStub().invoke;
        app.showToast = vi.fn();
        app._fetch = vi.fn(async url => {
            expect(url.endsWith('/api/v1/auth/oauth/poll')).toBe(true);
            return jsonResponse(200, {
                status: 'ok', purpose: 'link', linked: false,
                reason: 'provider_unavailable', provider_id: 'google',
            });
        });

        const flow = app._runSystemBrowserOAuth(
            { poll_token: 'sealed' }, STATE, AUTHORIZE_URL);
        const assertion = expect(flow).rejects.toThrow(/disabled or removed|被停用或移除/);
        await vi.advanceTimersByTimeAsync(1600);
        await assertion;
        expect(app._oauthFlowGuardUntil).toBe(0);
    });

    it('a link claim refused because the identity is taken names the provider', async () => {
        vi.useFakeTimers();
        const app = loadApp();
        app._serverUrl = 'https://api.example.com';
        app._hostInvoke = hostInvokeStub().invoke;
        app.showToast = vi.fn();
        app._oauthProviders = [{ id: 'google', display_name: 'Google Contoso' }];
        app._fetch = vi.fn(async url => {
            expect(url.endsWith('/api/v1/auth/oauth/poll')).toBe(true);
            return jsonResponse(200, {
                status: 'ok', purpose: 'link', linked: false,
                reason: 'already_linked', provider_id: 'google',
            });
        });

        const flow = app._runSystemBrowserOAuth(
            { poll_token: 'sealed' }, STATE, AUTHORIZE_URL);
        const assertion = expect(flow).rejects.toThrow(/Google Contoso account is already linked/);
        await vi.advanceTimersByTimeAsync(1600);
        await assertion;
        expect(app._oauthFlowGuardUntil).toBe(0);
    });

    it('a superseded flow never applies its late result (codex r3 P1-1)', async () => {
        vi.useFakeTimers();
        const app = loadApp();
        app._serverUrl = 'https://api.example.com';
        app._hostInvoke = hostInvokeStub().invoke;
        window.__omtOAuthTrust = trustStub();
        stubLocation();
        app.showTerminal = vi.fn();
        app.testAuth = vi.fn(async () => true);
        app.showToast = vi.fn();

        let releaseStale;
        const staleResponse = new Promise(resolve => { releaseStale = resolve; });
        app._fetch = vi.fn(async (url, opts) => {
            if (url.endsWith('/api/v1/auth/oauth/poll')) {
                if (app._oauthPollGeneration === 1) {
                    // Flow A's poll hangs until flow B has fully applied.
                    return staleResponse.then(() =>
                        jsonResponse(200, { jwt_token: 'jwt-STALE', user: { id: 'stale' } }));
                }
                return jsonResponse(200, { jwt_token: 'jwt-FRESH', user: { id: 'fresh' } });
            }
            const body = JSON.parse(opts.body);
            return jsonResponse(200, {
                state: body.state || 'b'.repeat(64),
                callback_target: 'system-browser',
                authorize_url: AUTHORIZE_URL,
                callback_url: 'https://api.example.com/oauth-callback/google',
                poll_token: 'tok-' + app._oauthPollGeneration,
            });
        });

        const flowA = app._runSystemBrowserOAuth(
            { poll_token: 'tok-1' }, 'a'.repeat(64), AUTHORIZE_URL);
        await vi.advanceTimersByTimeAsync(1600);
        const flowB = app._runSystemBrowserOAuth(
            { poll_token: 'tok-2' }, 'b'.repeat(64), AUTHORIZE_URL);
        await vi.advanceTimersByTimeAsync(1600);
        await flowB;
        expect(localStorage.getItem('omt_jwt_token')).toBe('jwt-FRESH');

        // Flow A's stale 200 arrives after B applied — it must be dropped.
        releaseStale();
        await flowA;
        expect(localStorage.getItem('omt_jwt_token')).toBe('jwt-FRESH');
        expect(app.testAuth.mock.calls.length).toBe(1);
    });

    it('a late verification failure never deletes a newer sign-in (codex r4 #1)', async () => {
        vi.useFakeTimers();
        const app = loadApp();
        app._serverUrl = 'https://api.example.com';
        app._hostInvoke = hostInvokeStub().invoke;
        window.__omtOAuthTrust = trustStub();
        stubLocation();
        app.showTerminal = vi.fn();
        app.showToast = vi.fn();

        let releaseStaleVerify;
        const staleVerify = new Promise(resolve => { releaseStaleVerify = resolve; });
        app.testAuth = vi.fn(async () => {
            if (localStorage.getItem('omt_jwt_token') === 'jwt-STALE') {
                // Flow A's verification hangs until flow B has applied,
                // then fails — the exact interleaving from the review.
                await staleVerify;
                return false;
            }
            return true;
        });
        app._fetch = vi.fn(async (url, opts) => {
            if (url.endsWith('/api/v1/auth/oauth/poll')) {
                return jsonResponse(200, app._oauthPollGeneration === 1
                    ? { jwt_token: 'jwt-STALE', user: { id: 'stale' } }
                    : { jwt_token: 'jwt-FRESH', user: { id: 'fresh' } });
            }
            const body = JSON.parse(opts.body);
            return jsonResponse(200, {
                state: body.state || 'b'.repeat(64),
                callback_target: 'system-browser',
                authorize_url: AUTHORIZE_URL,
                callback_url: 'https://api.example.com/oauth-callback/google',
                poll_token: 'tok-' + app._oauthPollGeneration,
            });
        });

        const flowA = app._runSystemBrowserOAuth(
            { poll_token: 'tok-1' }, 'a'.repeat(64), AUTHORIZE_URL);
        await vi.advanceTimersByTimeAsync(1600);
        const flowB = app._runSystemBrowserOAuth(
            { poll_token: 'tok-2' }, 'b'.repeat(64), AUTHORIZE_URL);
        await vi.advanceTimersByTimeAsync(1600);
        await flowB;
        expect(localStorage.getItem('omt_jwt_token')).toBe('jwt-FRESH');

        releaseStaleVerify();
        await flowA;
        expect(app.testAuth.mock.calls.length).toBe(2);
        // Flow A's failed verification ran AFTER flow B's session landed —
        // the older flow must not have wiped it.
        expect(localStorage.getItem('omt_jwt_token')).toBe('jwt-FRESH');
    });

    it('recovers from an aborted first poll (codex r4 #3)', async () => {
        vi.useFakeTimers();
        const app = loadApp();
        app._serverUrl = 'https://api.example.com';
        app._hostInvoke = hostInvokeStub().invoke;
        window.__omtOAuthTrust = trustStub();
        stubLocation();
        app.showTerminal = vi.fn();
        app.testAuth = vi.fn(async () => true);
        app.showToast = vi.fn();
        let polls = 0;
        app._fetch = vi.fn(async (url, opts) => {
            if (url.endsWith('/api/v1/auth/oauth/poll')) {
                polls += 1;
                if (polls === 1) {
                    const err = new Error('aborted');
                    err.name = 'AbortError';
                    throw err;
                }
                return jsonResponse(200, {
                    jwt_token: 'jwt-abc',
                    user: { id: 'u1', username: 'alice', role: 'user' },
                });
            }
            const body = JSON.parse(opts.body);
            return jsonResponse(200, {
                state: body.state || 'b'.repeat(64),
                callback_target: 'system-browser',
                authorize_url: AUTHORIZE_URL,
                callback_url: 'https://api.example.com/oauth-callback/google',
                poll_token: 'sealed-poll-token',
            });
        });

        const flow = app._runSystemBrowserOAuth(
            { poll_token: 'sealed' }, STATE, AUTHORIZE_URL);
        await vi.advanceTimersByTimeAsync(3200);
        await flow;

        expect(polls).toBeGreaterThanOrEqual(2);
        expect(localStorage.getItem('omt_jwt_token')).toBe('jwt-abc');
    });

    it('times out when the parked grant never arrives', async () => {
        vi.useFakeTimers();
        const app = loadApp();
        app._serverUrl = 'https://api.example.com';
        app._hostInvoke = hostInvokeStub().invoke;
        app.showToast = vi.fn();
        let polls = 0;
        app._fetch = vi.fn(async () => {
            polls += 1;
            return jsonResponse(204);
        });

        const flow = app._runSystemBrowserOAuth(
            { poll_token: 'sealed' }, STATE, AUTHORIZE_URL);
        const assertion = expect(flow).rejects.toThrow(/[Tt]imed out|超时/);
        // Window matches omts's oauth init-state TTL (30 min).
        await vi.advanceTimersByTimeAsync(1810000);
        await assertion;
        expect(app._oauthFlowGuardUntil).toBe(0);
        expect(polls).toBeGreaterThan(3);
    });

    it('a poll result landing after a TOTP completion is fenced by initiation binding (codex r5 P1-1)', async () => {
        vi.useFakeTimers();
        const app = loadApp();
        app._oauthCallbackTarget = () => 'ios';
        app._serverUrl = 'https://api.example.com';
        app._hostInvoke = hostInvokeStub().invoke;
        window.__omtOAuthTrust = trustStub();
        stubLocation();
        app.showTerminal = vi.fn();
        app.testAuth = vi.fn(async () => true);
        app.showToast = vi.fn();
        app._oauthFlowGuardUntil = 0;

        let pollCount = 0;
        let releasePoll;
        const pollGate = new Promise(resolve => { releasePoll = resolve; });
        app._fetch = vi.fn(async (url, opts) => {
            if (url.endsWith('/api/v1/auth/oauth/poll')) {
                pollCount += 1;
                if (pollCount === 1) return jsonResponse(204);
                // The claimed result arrives only after the password/TOTP
                // sign-in below has fully completed.
                await pollGate;
                return jsonResponse(200, { jwt_token: 'jwt-STALE', user: { id: 'stale' } });
            }
            const body = JSON.parse(opts.body);
            return jsonResponse(200, {
                state: body.state || '9'.repeat(64),
                callback_target: 'system-browser',
                authorize_url: AUTHORIZE_URL,
                callback_url: 'https://api.example.com/oauth-callback/google',
                poll_token: 'tok',
            });
        });

        // A password sign-in reached its TOTP step first (its handleLogin
        // bump predates the OAuth flow, so the poll generation stays live).
        app._loginFlowSeq = 1;
        const flow = app._oauthLogin(GOOGLE, 'login');
        // First poll 204s at t=0, then backs off 1500ms — stop inside the
        // backoff sleep so the gated claim poll has not started yet.
        await vi.advanceTimersByTimeAsync(1400);
        expect(pollCount).toBe(1);

        // The TOTP submit finishes the password flow through the real
        // completion step (_finishLoginFlow → _loginSuccess): it bumps
        // _loginFlowSeq and clears the staged credentials WITHOUT touching
        // the poll generation — the exact gap the initiation binding must
        // close.
        app._loginTicket = 'ticket-b';
        app._pendingPassword = 'pw-b';
        await app._loginSuccess();
        expect(app._loginFlowSeq).toBe(2);
        expect(app._loginTicket).toBeNull();
        // The native TOTP flow itself verifies the profile and opens the terminal.
        expect(app.testAuth).toHaveBeenCalledTimes(1);
        expect(app.showTerminal).toHaveBeenCalledTimes(1);
        app.testAuth.mockClear();
        app.showTerminal.mockClear();
        releasePoll();
        await vi.advanceTimersByTimeAsync(1600);
        await flow;

        expect(localStorage.getItem('omt_jwt_token')).toBeNull();
        expect(app.testAuth).not.toHaveBeenCalled();
        expect(app.showTerminal).not.toHaveBeenCalled();
        expect(app._oauthFlowGuardUntil).toBe(0);
    });
});
