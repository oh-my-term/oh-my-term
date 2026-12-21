// @vitest-environment jsdom
// issue #16 W1-01 step 2: the system-browser sign-in used to let the
// callback page redeem the flow, so whoever's browser finished the consent
// parked a result for whoever ran init. Now the page asks omts for the
// "shell" exchange (init carries exchange_mode), the callback page hands
// `code` + `state` back to the shell through `omt-oauth://callback`, and the
// page that started the flow — alone holding the poll token — exchanges.
// Either side may be too old to play along; the flow then polls as before.
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { readSource } from './helpers/source.js';
import { loginApp } from './helpers/login.js';
// Namespace import on purpose: against a shell_bridge.js without the
// handoff functions the file still loads, so each case reports on its own.
import * as shellBridge from '../shell_bridge.js';

const OAUTH_HANDOFF_DOM_EVENT = 'omt:android-oauth-handoff';
const OAUTH_HANDOFF_EVENT = 'omt-oauth-handoff';
const oauthHandoffCapable = (...args) => shellBridge.oauthHandoffCapable(...args);
const onOAuthHandoff = (...args) => shellBridge.onOAuthHandoff(...args);

const callbackHtml = readSource('oauth-callback.html');
// The page's main IIFE. The other block is `<script data-theme-init>` (an
// attributed tag), so the plain `<script>` tag is the main one.
const callbackScript = callbackHtml.slice(
    callbackHtml.lastIndexOf('<script>') + '<script>'.length, callbackHtml.lastIndexOf('</script>'));

function setupDom() {
    document.body.innerHTML = `
        <div id="terminalView" style="display:none"></div>
        <div id="settingsView" style="display:none"></div>
        <div id="loginView"></div>
        <div id="softKeyboard" style="display:none"></div>
    `;
}

const STATE = 'a'.repeat(64);
const OTHER_STATE = 'c'.repeat(64);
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

// The page only talks to the bridge through these two functions; the real
// implementations are covered further down.
// `armGate`: an optional promise the subscription waits behind, to act out
// "the flow was superseded while the listener was being armed".
function bridgeStub(capable, subscribe = true, armGate = null) {
    const callbacks = [];
    const unsubscribe = vi.fn();
    window.__omtShellBridge = {
        oauthHandoffCapable: vi.fn(() => capable),
        onOAuthHandoff: vi.fn(async (_win, _info, cb) => {
            if (armGate) await armGate.promise;
            if (!subscribe) return false;
            callbacks.push(cb);
            return unsubscribe;
        }),
    };
    return { callbacks, unsubscribe };
}

// A system-browser flow on an Android shell, with every network call
// recorded. `echo` = omts confirms the shell exchange; `subscribe` = the
// shell's channel accepts the listener; `answer` scripts the exchange response.
function startFlow({ purpose = 'login', echo = true, capable = true, subscribe = true, armGate = null, answer = null }) {
    const app = loginApp();
    app._oauthCallbackTarget = () => 'android';
    app._serverUrl = 'https://api.example.com';
    const host = hostInvokeStub();
    app._hostInvoke = host.invoke;
    window.__omtOAuthTrust = trustStub();
    stubLocation();
    app._showLoginError = vi.fn();
    app.showToast = vi.fn();
    app.showTerminal = vi.fn();
    app.testAuth = vi.fn(async () => true);
    app._oauthFlowGuardUntil = 0;
    const hand = bridgeStub(capable, subscribe, armGate);
    const initCalls = [];
    const pollCalls = [];
    const exchangeCalls = [];
    let initState = '';
    app._fetch = vi.fn(async (url, opts) => {
        const body = JSON.parse(opts.body);
        if (url.endsWith('/init')) {
            initCalls.push({ url, body });
            initState = 'b'.repeat(64);
            return jsonResponse(200, {
                state: initState,
                callback_target: 'system-browser',
                authorize_url: AUTHORIZE_URL,
                callback_url: 'https://api.example.com/oauth-callback/google',
                poll_token: 'sealed-poll-token',
                ...(echo ? { exchange_mode: 'shell' } : {}),
            });
        }
        if (url.endsWith('/api/v1/auth/oauth/poll')) {
            pollCalls.push(body);
            return jsonResponse(200, {
                jwt_token: 'jwt-polled',
                user: { id: 'u1', username: 'polled', role: 'user' },
            });
        }
        if (url.endsWith('/api/v1/auth/oauth/exchange')) {
            exchangeCalls.push(body);
            return answer
                ? answer(body)
                : jsonResponse(200, {
                    jwt_token: 'jwt-shell',
                    user: { id: 'u9', username: 'shell', role: 'user' },
                });
        }
        throw new Error('unexpected fetch: ' + url);
    });
    const flow = app._oauthLogin(GOOGLE, purpose);
    return { app, host, hand, initCalls, pollCalls, exchangeCalls, flow, initState: () => initState };
}

// Lets init + the browser open settle; the flow is then waiting on the shell.
const settleOpen = () => vi.advanceTimersByTimeAsync(1600);

describe('app: system-browser sign-in hands the result back through the shell', () => {
    beforeEach(() => {
        localStorage.clear();
        sessionStorage.clear();
        setupDom();
        vi.useFakeTimers();
    });

    afterEach(() => {
        vi.useRealTimers();
        delete window.__omtShellBridge;
        delete window.__omtOAuthTrust;
    });

    it('an older shell (no handoff capability) keeps the poll and never requests the shell exchange', async () => {
        const f = startFlow({ capable: false });
        await settleOpen();
        await f.flow;

        expect(f.initCalls[0].body.exchange_mode).toBeUndefined();
        expect(window.__omtShellBridge.onOAuthHandoff).not.toHaveBeenCalled();
        expect(f.pollCalls).toEqual([{ state: f.initState(), poll_token: 'sealed-poll-token' }]);
        expect(f.exchangeCalls).toHaveLength(0);
        expect(localStorage.getItem('omt_jwt_token')).toBe('jwt-polled');
    });

    it('a server that does not confirm the shell exchange falls back to the poll', async () => {
        const f = startFlow({ echo: false });
        await settleOpen();
        await f.flow;

        expect(f.initCalls[0].body.exchange_mode).toBe('shell');
        expect(window.__omtShellBridge.onOAuthHandoff).not.toHaveBeenCalled();
        expect(f.pollCalls).toHaveLength(1);
        expect(f.exchangeCalls).toHaveLength(0);
        expect(localStorage.getItem('omt_jwt_token')).toBe('jwt-polled');
    });

    it('exchanges with the poll token once the shell hands the matching result back', async () => {
        const f = startFlow({});
        await settleOpen();

        // Listener armed BEFORE the consent surface opened.
        expect(f.hand.callbacks).toHaveLength(1);
        expect(f.host.calls.find(c => c.cmd === 'open_external_url')?.args.url).toBe(AUTHORIZE_URL);
        expect(f.exchangeCalls).toHaveLength(0);
        expect(f.pollCalls).toHaveLength(0);

        f.hand.callbacks[0]({ code: 'shell-code', state: f.initState() });
        await vi.advanceTimersByTimeAsync(0);
        await f.flow;

        expect(f.exchangeCalls).toEqual([{
            provider_id: 'google',
            code: 'shell-code',
            state: f.initState(),
            poll_token: 'sealed-poll-token',
        }]);
        expect(f.pollCalls).toHaveLength(0);
        expect(localStorage.getItem('omt_jwt_token')).toBe('jwt-shell');
        expect(f.app.showTerminal).toHaveBeenCalled();
        expect(f.app._oauthFlowGuardUntil).toBe(0);
        expect(f.app._showLoginError).not.toHaveBeenCalled();
        // The listener is gone once the result was applied.
        expect(f.hand.unsubscribe).toHaveBeenCalledTimes(1);
        expect(f.app._oauthHandoffDispose).toBeNull();
    });

    it('a handback whose exchange omts refuses ends the flow: the error is shown, the guard is released and the listener is gone', async () => {
        // (issue #16, review oauth-sar-r1: the code can be stale by the time it
        // comes back — spent, or the state expired — and omts says so.)
        const f = startFlow({ answer: () => jsonResponse(403, { error: 'state invalid or expired' }) });
        await settleOpen();

        f.hand.callbacks[0]({ code: 'stale-code', state: f.initState() });
        await vi.advanceTimersByTimeAsync(0);
        await f.flow;

        expect(f.exchangeCalls).toEqual([{
            provider_id: 'google',
            code: 'stale-code',
            state: f.initState(),
            poll_token: 'sealed-poll-token',
        }]);
        expect(f.pollCalls).toHaveLength(0);
        expect(localStorage.getItem('omt_jwt_token')).toBeNull();
        expect(f.app._showLoginError).toHaveBeenCalledTimes(1);
        expect(f.app._oauthFlowGuardUntil).toBe(0);
        expect(f.hand.unsubscribe).toHaveBeenCalledTimes(1);
        expect(f.app._oauthHandoffDispose).toBeNull();
        expect(f.app.showTerminal).not.toHaveBeenCalled();
    });

    it('a handback whose state is not this flow\'s is dropped and never exchanged', async () => {
        const f = startFlow({});
        await settleOpen();

        f.hand.callbacks[0]({ code: 'foreign-code', state: OTHER_STATE });
        await vi.advanceTimersByTimeAsync(0);

        expect(f.exchangeCalls).toHaveLength(0);
        expect(f.app._showLoginError).not.toHaveBeenCalled();
        // Still waiting for its own result.
        expect(f.hand.unsubscribe).not.toHaveBeenCalled();

        f.hand.callbacks[0]({ code: 'shell-code', state: f.initState() });
        await vi.advanceTimersByTimeAsync(0);
        await f.flow;

        expect(f.exchangeCalls).toHaveLength(1);
        expect(f.exchangeCalls[0].state).toBe(f.initState());
        expect(f.exchangeCalls[0].code).toBe('shell-code');
    });

    it('generation fence: the previous flow\'s listener is dropped and a late handback reaches nothing', async () => {
        const f = startFlow({});
        await settleOpen();
        const first = f.hand.callbacks[0];
        const firstState = f.initState();

        // A newer flow takes over the generation. (While one sign-in waits,
        // the in-progress guard keeps a second `_oauthLogin` out; what gets
        // here is a restarted flow after the guard was released.)
        const secondState = 'd'.repeat(64);
        const secondFlow = f.app._runSystemBrowserOAuth(
            { state: secondState, poll_token: 'second-poll-token' }, secondState, AUTHORIZE_URL, null,
            { handoff: true, provider: GOOGLE, purpose: 'login' });
        await vi.advanceTimersByTimeAsync(0);
        expect(f.hand.callbacks).toHaveLength(2);
        expect(f.hand.unsubscribe).toHaveBeenCalledTimes(1);

        // The retired flow's callback is dead…
        first({ code: 'late-code', state: firstState });
        await vi.advanceTimersByTimeAsync(0);
        expect(f.exchangeCalls).toHaveLength(0);
        await f.flow; // the superseded sign-in ends silently

        // …and the old state means nothing to the new listener either.
        f.hand.callbacks[1]({ code: 'late-code', state: firstState });
        await vi.advanceTimersByTimeAsync(0);
        expect(f.exchangeCalls).toHaveLength(0);
        expect(f.hand.unsubscribe).toHaveBeenCalledTimes(1);

        f.hand.callbacks[1]({ code: 'new-code', state: secondState });
        await vi.advanceTimersByTimeAsync(0);
        await secondFlow;

        expect(f.exchangeCalls).toEqual([{
            provider_id: 'google',
            code: 'new-code',
            state: secondState,
            poll_token: 'second-poll-token',
        }]);
        expect(localStorage.getItem('omt_jwt_token')).toBe('jwt-shell');
        expect(f.hand.unsubscribe).toHaveBeenCalledTimes(2);
    });

    it('superseded while the listener is being armed: silent, no browser, no leftover listener', async () => {
        let openGate;
        const armGate = { promise: new Promise(resolve => { openGate = resolve; }) };
        const f = startFlow({ armGate });
        // init has answered, the subscription is pending…
        for (let i = 0; i < 8; i++) await Promise.resolve();
        expect(window.__omtShellBridge.onOAuthHandoff).toHaveBeenCalledTimes(1);
        // …and a newer flow takes over before it settles.
        f.app._cancelSystemBrowserOAuth();
        openGate();
        await vi.advanceTimersByTimeAsync(0);
        await f.flow;

        expect(f.host.calls.find(c => c.cmd === 'open_external_url')).toBeUndefined();
        expect(f.app._showLoginError).not.toHaveBeenCalled();
        // The late subscription is undone at once.
        expect(f.hand.unsubscribe).toHaveBeenCalledTimes(1);
        expect(f.app._oauthHandoffDispose).toBeNull();
    });

    it('cancelling the sign-in drops the listener and ignores the handback', async () => {
        const f = startFlow({});
        await settleOpen();

        f.app._cancelSystemBrowserOAuth();
        expect(f.hand.unsubscribe).toHaveBeenCalledTimes(1);
        f.hand.callbacks[0]({ code: 'shell-code', state: f.initState() });
        await vi.advanceTimersByTimeAsync(0);
        await f.flow;

        expect(f.exchangeCalls).toHaveLength(0);
        expect(f.app._showLoginError).not.toHaveBeenCalled();
        expect(localStorage.getItem('omt_jwt_token')).toBeNull();
    });

    it('a password submission retires a pending shell handoff', async () => {
        const f = startFlow({});
        await settleOpen();
        document.getElementById('loginView').innerHTML = '<input id="loginUsername"><input id="loginPassword">';
        await f.app.handleLogin();
        expect(f.hand.unsubscribe).toHaveBeenCalledOnce();
        f.hand.callbacks[0]({ code: 'shell-code', state: f.initState() });
        await vi.advanceTimersByTimeAsync(0);
        await f.flow;
        expect(f.exchangeCalls).toHaveLength(0);
        expect(localStorage.getItem('omt_jwt_token')).toBeNull();
    });

    it('waiting for the handback times out with the poll window', async () => {
        const f = startFlow({});
        await settleOpen();
        await vi.advanceTimersByTimeAsync(30 * 60 * 1000 + 10);
        await f.flow;

        expect(f.exchangeCalls).toHaveLength(0);
        expect(f.app._showLoginError).toHaveBeenCalledTimes(1);
        expect(f.app._showLoginError.mock.calls[0][0]).toContain('Timed out');
        expect(f.hand.unsubscribe).toHaveBeenCalledTimes(1);
        expect(f.app._oauthFlowGuardUntil).toBe(0);
    });

    it('fails closed when the shell advertises the capability but has no channel', async () => {
        const f = startFlow({ subscribe: false });
        await settleOpen();
        await f.flow;

        // omts was asked for the shell exchange and agreed, but nothing can
        // come back: the browser never opens and nothing is polled.
        expect(f.initCalls[0].body.exchange_mode).toBe('shell');
        expect(f.host.calls.find(c => c.cmd === 'open_external_url')).toBeUndefined();
        expect(f.pollCalls).toHaveLength(0);
        expect(f.exchangeCalls).toHaveLength(0);
        expect(f.app._showLoginError).toHaveBeenCalledWith(expect.stringContaining('update the app'));
        expect(f.app._oauthFlowGuardUntil).toBe(0);
        expect(f.app._oauthHandoffDispose).toBeNull();
    });

    it('a not-linked shell sign-in stores the ticket with the nonce omts hands back', async () => {
        const f = startFlow({
            answer: () => jsonResponse(403, {
                error: 'account not linked',
                link_ticket: 'ticket-1',
                flow_nonce: 'nonce-1',
                provider_id: 'google',
                external_username: 'alice@example.com',
            }),
        });
        f.app._storePendingOAuthLinkTicket = vi.fn();
        f.app._showOAuthNotLinkedNotice = vi.fn();
        await settleOpen();

        f.hand.callbacks[0]({ code: 'shell-code', state: f.initState() });
        await vi.advanceTimersByTimeAsync(0);
        await f.flow;

        expect(f.exchangeCalls[0].poll_token).toBe('sealed-poll-token');
        expect(f.app._storePendingOAuthLinkTicket)
            .toHaveBeenCalledWith('google', 'ticket-1', 'alice@example.com', 'nonce-1');
        expect(f.app._showOAuthNotLinkedNotice).toHaveBeenCalledWith('Google');
        expect(f.app._showLoginError).not.toHaveBeenCalled();
        expect(f.pollCalls).toHaveLength(0);
    });

    it('a link flow commits the binding in the page — no poll, no other browser involved', async () => {
        const f = startFlow({
            purpose: 'link',
            answer: () => jsonResponse(200, { linked: true, provider_id: 'google' }),
        });
        await settleOpen();

        expect(f.initCalls[0].url).toContain('/api/v1/user/oauth-links/init');
        expect(f.initCalls[0].body.exchange_mode).toBe('shell');
        f.hand.callbacks[0]({ code: 'shell-code', state: f.initState() });
        await vi.advanceTimersByTimeAsync(0);
        await f.flow;

        expect(f.exchangeCalls).toHaveLength(1);
        expect(f.exchangeCalls[0].poll_token).toBe('sealed-poll-token');
        expect(f.pollCalls).toHaveLength(0);
        expect(f.app._pendingLinkedAccountsBanner).toBe('oauth_linked');
        expect(f.hand.unsubscribe).toHaveBeenCalledTimes(1);
    });
});

describe('shell bridge: OAuth handoff channel', () => {
    const code = 'shell-code';
    const info = (platform, bit = true) => ({ platform, oauth_handoff: bit });

    it('exports the channel under the names the page and the shells use', () => {
        expect(shellBridge.OAUTH_HANDOFF_DOM_EVENT).toBe(OAUTH_HANDOFF_DOM_EVENT);
        expect(shellBridge.OAUTH_HANDOFF_EVENT).toBe(OAUTH_HANDOFF_EVENT);
        expect(typeof shellBridge.oauthHandoffCapable).toBe('function');
        expect(typeof shellBridge.onOAuthHandoff).toBe('function');
    });

    it('only a shell that advertises the capability has a channel', () => {
        const win = { addEventListener: vi.fn(), removeEventListener: vi.fn() };
        expect(oauthHandoffCapable(win, info('android'))).toBe(true);
        expect(oauthHandoffCapable(win, info('android', false))).toBe(false);
        expect(oauthHandoffCapable(win, info('desktop'))).toBe(false);
        expect(oauthHandoffCapable(win, null)).toBe(false);
        // iOS rides the Tauri event API.
        const iosWin = { __TAURI__: { event: { listen: vi.fn() } } };
        expect(oauthHandoffCapable(iosWin, info('ios'))).toBe(true);
        expect(oauthHandoffCapable({}, info('ios'))).toBe(false);
    });

    it('android: a window event carries { code, state }; wrong shapes are dropped; unsubscribe works', async () => {
        const target = new EventTarget();
        const cb = vi.fn();
        const un = await onOAuthHandoff(target, info('android'), cb);
        expect(typeof un).toBe('function');

        const fire = detail => target.dispatchEvent(new CustomEvent(OAUTH_HANDOFF_DOM_EVENT, { detail }));
        fire({ code, state: STATE });
        expect(cb).toHaveBeenCalledWith({ code, state: STATE });

        for (const bad of [
            null, undefined, 'text',
            { code: '', state: STATE },
            { code: 'x'.repeat(4097), state: STATE },
            { code, state: 'short' },
            { code, state: STATE + '0' },
            { code, state: 'g'.repeat(64) },
            { state: STATE },
            { code: 42, state: STATE },
        ]) {
            fire(bad);
        }
        fire('not-an-object');
        expect(cb).toHaveBeenCalledTimes(1);

        un();
        fire({ code, state: STATE });
        expect(cb).toHaveBeenCalledTimes(1);
    });

    it('ios: a Tauri event carries { code, state }', async () => {
        let handler = null;
        const unlisten = vi.fn();
        const win = { __TAURI__: { event: { listen: vi.fn(async (name, h) => {
            expect(name).toBe(OAUTH_HANDOFF_EVENT);
            handler = h;
            return unlisten;
        }) } } };
        const cb = vi.fn();
        const un = await onOAuthHandoff(win, info('ios'), cb);
        handler({ payload: { code, state: STATE } });
        handler({ payload: { code, state: 'nope' } });
        handler({});
        expect(cb).toHaveBeenCalledTimes(1);
        expect(cb).toHaveBeenCalledWith({ code, state: STATE });
        un();
        expect(unlisten).toHaveBeenCalledTimes(1);
    });

    it('no channel: nothing is subscribed', async () => {
        const cb = vi.fn();
        expect(await onOAuthHandoff({ addEventListener: vi.fn() }, info('android', false), cb)).toBe(false);
        expect(await onOAuthHandoff({ addEventListener: vi.fn() }, info('desktop'), cb)).toBe(false);
    });
});

// ---- the callback page -----------------------------------------------------
function stubPageLocation(url) {
    const u = new URL(url);
    const replace = vi.fn();
    Object.defineProperty(window, 'location', {
        configurable: true,
        value: { href: url, origin: u.origin, pathname: u.pathname, search: u.search, replace },
    });
    return replace;
}

function stubUserAgent(value) {
    Object.defineProperty(navigator, 'userAgent', { value, configurable: true });
}

function setupCard() {
    document.body.innerHTML = `
        <section class="callback-card" id="callback-card" data-state="loading">
            <div class="card-meta"><span class="callback-label">Signing in</span></div>
            <div class="state-mark" id="state-mark"></div>
            <h1 id="title"></h1>
            <p id="message"></p>
            <div class="progress"><span class="progress-bar"></span></div>
        </section>
    `;
}

const flush = () => new Promise(resolve => setTimeout(resolve, 0));

function runCallbackPage(responses) {
    const calls = [];
    vi.stubGlobal('fetch', vi.fn(async (url, init) => {
        calls.push({ url, body: JSON.parse(init.body) });
        const next = responses[Math.min(calls.length - 1, responses.length - 1)];
        return { status: next.status, ok: next.status >= 200 && next.status < 300, json: async () => next.body };
    }));
    new Function(callbackScript)();
    return calls;
}

const PAGE_STATE = '0123456789abcdef'.repeat(4);
const ANDROID_UA = 'Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0 Mobile Safari/537.36';
const DESKTOP_UA = 'Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0 Safari/537.36';
const HANDOFF_LINK = 'omt-oauth://callback?code=shell-code&state=' + PAGE_STATE;

describe('oauth callback page: shell exchange hands the code to the app instead of redeeming it', () => {
    beforeEach(() => {
        localStorage.clear();
        sessionStorage.clear();
        setupCard();
        stubUserAgent(ANDROID_UA);
    });

    afterEach(() => {
        vi.unstubAllGlobals();
        delete navigator.userAgent;
    });

    it('shell exchange (403 handoff required): one request, then the scheme hop with code + state', async () => {
        const replace = stubPageLocation('https://app.example.test/oauth-callback/google?code=shell-code&state=' + PAGE_STATE);
        const calls = runCallbackPage([{ status: 403, body: { error: 'handoff required' } }]);
        await flush();
        await flush();

        // The single request is the probe; it is refused and nothing is retried.
        expect(calls).toHaveLength(1);
        expect(calls[0].body).toEqual({ provider_id: 'google', code: 'shell-code', state: PAGE_STATE });
        expect(replace).toHaveBeenCalledTimes(1);
        expect(replace).toHaveBeenCalledWith(HANDOFF_LINK);
        expect(document.getElementById('callback-card').dataset.state).toBe('success');
        expect(document.getElementById('title').textContent).toContain('return to the app');
        expect(document.getElementById('message').textContent).toContain('Go back to the Oh My Term app');
        // The manual way back, plus what to do without the app.
        const link = document.querySelector('.callback-link a');
        expect(link).not.toBeNull();
        expect(link.getAttribute('href')).toBe(HANDOFF_LINK);
        expect(link.textContent).toContain('Nothing happened? Tap here to return to the app');
        expect(document.querySelector('.callback-note').textContent).toContain('close this page');
    });

    it('only uses the Dev app scheme when omts returns the Dev handoff', async () => {
        const url = 'https://app.example.test/oauth-callback/google?code=shell-code&state=' + PAGE_STATE;
        const replace = stubPageLocation(url + '&android_dev=1');
        runCallbackPage([{ status: 403, body: { error: 'handoff required' } }]);
        await flush();
        expect(replace).toHaveBeenCalledWith(HANDOFF_LINK);

        setupCard();
        const devReplace = stubPageLocation(url);
        runCallbackPage([{ status: 403, body: { error: 'android dev handoff required' } }]);
        await flush();
        const devLink = HANDOFF_LINK.replace('omt-oauth:', 'omt-oauth-dev:');
        expect(devReplace).toHaveBeenCalledWith(devLink);
        expect(document.querySelector('.callback-link a').getAttribute('href')).toBe(devLink);
    });

    it('never redeems a shell-exchange state itself, even on a deployment with a remote API', async () => {
        localStorage.setItem('omt_server_url', 'https://api.example.test');
        const replace = stubPageLocation('https://app.example.test/oauth-callback/google?code=shell-code&state=' + PAGE_STATE);
        const calls = runCallbackPage([{ status: 403, body: { error: 'handoff required' } }]);
        await flush();
        await flush();

        // 403 is a real answer, not the 404 of a mirror host: no fallback.
        expect(calls).toHaveLength(1);
        expect(calls[0].url).toBe('/api/v1/auth/oauth/exchange');
        expect(replace).toHaveBeenCalledWith(HANDOFF_LINK);
    });

    it('a desktop browser keeps the card (no "open app?" prompt) with the manual link', async () => {
        stubUserAgent(DESKTOP_UA);
        const replace = stubPageLocation('https://app.example.test/oauth-callback/google?code=shell-code&state=' + PAGE_STATE);
        runCallbackPage([{ status: 403, body: { error: 'handoff required' } }]);
        await flush();
        await flush();

        expect(replace).not.toHaveBeenCalled();
        expect(document.querySelector('.callback-link a').getAttribute('href')).toBe(HANDOFF_LINK);
    });

    it('a code that cannot travel through the link is an error card, not a dead hop', async () => {
        // "%": the app rejects percent signs in the handback link.
        const replace = stubPageLocation('https://app.example.test/oauth-callback/google?code=a%25b&state=' + PAGE_STATE);
        runCallbackPage([{ status: 403, body: { error: 'handoff required' } }]);
        await flush();
        await flush();

        expect(replace).not.toHaveBeenCalled();
        expect(document.getElementById('callback-card').dataset.state).toBe('error');
        expect(document.querySelector('.callback-link')).toBeNull();
    });

    it('legacy state: the page still redeems and hops the old way, with no callback link', async () => {
        const replace = stubPageLocation('https://app.example.test/oauth-callback/google?code=shell-code&state=' + PAGE_STATE);
        const calls = runCallbackPage([{ status: 200, body: { delivered_via: 'poll' } }]);
        await flush();
        await flush();

        expect(calls).toHaveLength(1);
        expect(replace).toHaveBeenCalledTimes(1);
        expect(replace).toHaveBeenCalledWith('omt-oauth://done?state=' + PAGE_STATE);
        expect(document.querySelector('.callback-link')).toBeNull();
        expect(document.getElementById('title').textContent).toBe('Sign-in complete');
    });
});
