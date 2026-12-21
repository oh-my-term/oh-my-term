// @vitest-environment jsdom
import { describe, it, expect, beforeEach, vi } from 'vitest';
import { readSource } from './helpers/source.js';
import { createOmtI18n, OMT_I18N_DICTIONARIES } from '../i18n.js';

// Tauri broadcasts callbacks. A retired login or reauth flow must ignore late events
// without touching the active popup, its guard, or staged credentials.
const appSource = readSource('js/app.js');
const tauriWsSource = readSource('js/tauri_ws.js');
const utilsSource = readSource('js/utils.js');
// settings.js supplies the real translation methods used by app.js.
const settingsSource = readSource('js/settings.js');

// Compile once. Each invocation still gets its own app and Tauri module state.
const loadApp = new Function(`
    ${tauriWsSource}
    class Harness {
        ${appSource}
        ${settingsSource}
        ${utilsSource}
    }
    return new Harness();
`);

function setupDom() {
    document.body.innerHTML = `
        <div id="loginView" style="display:block"></div>
        <div id="loginError" style="display:none"></div>
        <div id="loginFormStep"></div>
        <div id="totpStep" style="display:none"></div>
        <input id="loginUsername" value="bob" />
        <input id="loginPassword" value="pw-b" />
        <button id="loginSubmitBtn">Sign in</button>
        <input id="totpCode" value="" />
        <button id="totpSubmitBtn">Verify</button>
    `;
}

const PROVIDER = { id: 'mock', provider_type: 'custom', display_name: 'Mock' };

// Keep callbacks even after unlisten so we can replay already queued native events.
function tauriStub() {
    const callbackListeners = [];
    const errorListeners = [];
    const unlistenSpies = [];
    const popupStates = [];
    const open = vi.fn(async () => null);
    const close = vi.fn(async () => null);
    const invoke = vi.fn(async (command, args) => {
        if (command === 'open_oauth_window') {
            popupStates.push(args.state);
            return open(args);
        }
        if (command === 'close_oauth_window') return close();
        return null;
    });
    const listen = vi.fn(async (name, callback) => {
        (name === 'oauth-callback' ? callbackListeners : errorListeners).push(callback);
        const unlisten = vi.fn();
        unlistenSpies.push(unlisten);
        return unlisten;
    });
    window.__TAURI__ = { event: { listen }, core: { invoke } };
    return {
        callbackListeners, errorListeners, unlistenSpies, popupStates, open, close, listen,
        async broadcast(code, state = popupStates[0]) {
            for (const callback of [...callbackListeners]) await callback({ payload: { code, state } });
        },
        async broadcastError(message) {
            for (const callback of [...errorListeners]) await callback({ payload: { message } });
        },
    };
}

function trustStub() {
    return {
        validateOAuthAuthorizeUrl: (url, opts) => ({
            authorizeUrl: url,
            authorizationHost: 'login.example.test',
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

function exchangeCalls(app) {
    return app._fetch.mock.calls.filter(c => String(c[0]).includes('/auth/oauth/exchange'));
}

// Pause a real async call at its entry, then let the test supply the result or error.
function pause() {
    const entered = Promise.withResolvers();
    const result = Promise.withResolvers();
    return {
        started: entered.promise,
        wait(arg) {
            entered.resolve(arg);
            return result.promise;
        },
        resolve: result.resolve,
        reject: result.reject,
    };
}

function pauseListen(tauri, number) {
    const gate = pause();
    const register = tauri.listen.getMockImplementation();
    tauri.listen.mockImplementation(async (...args) => {
        if (tauri.listen.mock.calls.length === number) await gate.wait(args[0]);
        return register(...args);
    });
    return gate;
}

function desktop({ login = false, toast = false } = {}) {
    const app = loadApp();
    app._isTauri = true;
    app._serverUrl = 'https://example.test';
    app.showConfirm = vi.fn(async () => true);
    if (login) {
        app.testAuth = vi.fn(async () => true);
        app.showTerminal = vi.fn();
    }
    if (toast) app.showToast = vi.fn();
    window.__omtOAuthTrust = trustStub();
    return { app, tauri: tauriStub() };
}

function pendingGrant(app, purpose = 'set-password') {
    const grant = Promise.withResolvers();
    if (purpose === 'account-delete') app._pendingDeleteReauthResolve = grant.resolve;
    else app._pendingOauthSetPasswordResolve = grant.resolve;
    return grant.promise;
}

const alice = () => jsonResponse(200, { jwt_token: 'jwt-a', user: { id: 'u-a', username: 'alice', role: 'user' } });
const carol = () => jsonResponse(200, { jwt_token: 'jwt-c', user: { id: 'u-c', username: 'carol', role: 'user' } });
const noExchange = () => { throw new Error('unexpected OAuth exchange'); };

function initResponse(opts) {
    const body = JSON.parse(opts.body);
    const callbackUrl = `https://example.test/oauth-callback/${body.provider_id}`;
    return jsonResponse(200, {
        state: body.state,
        callback_target: 'desktop',
        callback_url: callbackUrl,
        authorize_url: `https://login.example.test/oauth?client_id=id&response_type=code&redirect_uri=${encodeURIComponent(callbackUrl)}&scope=openid&state=${body.state}`,
    });
}

async function startDesktopFlow(app, exchangeImpl = noExchange, { initImpl = initResponse, purpose = 'login' } = {}) {
    app._fetch = vi.fn(async (path, opts) => {
        if (String(path).includes('/oauth/init')
            || String(path).includes('/oauth/reauth-init')
            || String(path).includes('/oauth-links/init')) {
            return initImpl(opts);
        }
        if (String(path).includes('/auth/oauth/exchange')) {
            return exchangeImpl(opts);
        }
        throw new Error('unexpected fetch: ' + path);
    });
    await app._oauthLogin(PROVIDER, purpose);
}

describe('desktop OAuth listener ownership', () => {
    beforeEach(() => {
        localStorage.clear();
        setupDom();
        globalThis.StallDetector = class {};
        window.__omtI18n = { createOmtI18n, OMT_I18N_DICTIONARIES };
        delete window.__TAURI__;
        delete window.__omtOAuthTrust;
    });

    // Password sign-in is still waiting for the TOTP code when the popup responds.
    async function loginToTotp(app) {
        const realFetch = app._fetch;
        app._fetch = vi.fn(async (path, opts) => {
            if (String(path).includes('/auth/login')) {
                return jsonResponse(200, { requires_totp: true, login_ticket: 'ticket-b' });
            }
            if (realFetch) return realFetch(path, opts);
            throw new Error('unexpected fetch: ' + path);
        });
        await app.handleLogin();
    }

    function expectStagedLogin(app) {
        expect(app._pendingPassword).toBe('pw-b');
        expect(app._loginTicket).toBe('ticket-b');
        expect(document.getElementById('loginError').style.display).toBe('none');
    }

    function expectVisibleError() {
        const error = document.getElementById('loginError');
        expect(error.style.display).toBe('block');
        expect(error.textContent.length).toBeGreaterThan(0);
    }

    it.each(['callback', 'error'])('ignores a late popup %s after a password takeover', async (event) => {
        const { app, tauri } = desktop({ login: true });
        await startDesktopFlow(app);

        await loginToTotp(app);
        expectStagedLogin(app);
        expect(tauri.callbackListeners).toHaveLength(1);
        expect(tauri.errorListeners).toHaveLength(1);
        if (event === 'callback') await tauri.broadcast('code-a');
        else await tauri.broadcastError('late sign-in error');

        expect(exchangeCalls(app)).toHaveLength(0);
        expect(app.testAuth).not.toHaveBeenCalled();
        expect(app.showTerminal).not.toHaveBeenCalled();
        expectStagedLogin(app);
        expect(tauri.close).not.toHaveBeenCalled();
        for (const unlisten of tauri.unlistenSpies) expect(unlisten).toHaveBeenCalledOnce();
    });

    it('one callback reaching two listener groups exchanges exactly once', async () => {
        const { app, tauri } = desktop({ login: true });
        await startDesktopFlow(app);

        // Password sign-in takes over (clears the guard, retires group A),
        // then a NEW desktop OAuth flow registers its own listeners.
        await loginToTotp(app);
        await startDesktopFlow(app, carol);
        expect(tauri.callbackListeners).toHaveLength(2);

        // C's popup callback broadcasts to BOTH groups.
        await tauri.broadcast('code-c', tauri.popupStates[1]);

        const calls = exchangeCalls(app);
        expect(calls).toHaveLength(1);
        expect(JSON.parse(calls[0][1].body).code).toBe('code-c');
        expect(app._jwtToken).toBe('jwt-c');
        expect(app.showTerminal).toHaveBeenCalled();
        expect(tauri.close).toHaveBeenCalledOnce();
    });

    it('an exchange error after takeover clears no password and closes no window', async () => {
        const { app, tauri } = desktop({ login: true });
        const exchange = pause();
        await startDesktopFlow(app, exchange.wait);
        const listenerRun = tauri.broadcast('code-a');
        await exchange.started;
        await loginToTotp(app);
        exchange.resolve(jsonResponse(403, { error: 'account disabled' }));
        await listenerRun;

        expectStagedLogin(app);
        expect(tauri.close).not.toHaveBeenCalled();
    });

    it('a stale "account not linked" parks no ticket and shows no notice', async () => {
        const { app, tauri } = desktop();
        app._storePendingOAuthLinkTicket = vi.fn();
        app._showOAuthNotLinkedNotice = vi.fn();
        const exchange = pause();
        await startDesktopFlow(app, exchange.wait);
        const listenerRun = tauri.broadcast('code-a');
        await exchange.started;
        await loginToTotp(app);
        exchange.resolve(jsonResponse(403, {
            error: 'account not linked',
            link_ticket: 'lt-1',
            external_username: 'ext-user',
        }));
        await listenerRun;

        expect(app._storePendingOAuthLinkTicket).not.toHaveBeenCalled();
        expect(app._showOAuthNotLinkedNotice).not.toHaveBeenCalled();
        expect(app._pendingPassword).toBe('pw-b');
    });

    it('a foreign popup callback is ignored while the group keeps waiting', async () => {
        const { app, tauri } = desktop();
        await startDesktopFlow(app);

        const foreign = 'f'.repeat(64);
        await tauri.broadcast('code-x', foreign);

        expect(exchangeCalls(app)).toHaveLength(0);
        // Not our callback: the group stays armed for its own state.
        expect(tauri.unlistenSpies).toHaveLength(2);
        for (const unlisten of tauri.unlistenSpies) expect(unlisten).not.toHaveBeenCalled();
        expect(app._oauthFlowGuardUntil).toBeGreaterThan(Date.now());
    });

    it('a current flow still shows its exchange failure and closes its popup', async () => {
        const { app, tauri } = desktop();
        await startDesktopFlow(app, async () => jsonResponse(403, { error: 'account disabled' }));

        await tauri.broadcast('code-a');

        expectVisibleError();
        expect(tauri.close).toHaveBeenCalledOnce();
    });

    it('a late init failure after a password takeover stays silent', async () => {
        const { app, tauri } = desktop({ login: true });
        const init = pause();
        const flow = startDesktopFlow(app, noExchange, { initImpl: init.wait });
        await init.started;
        await loginToTotp(app);
        init.resolve(jsonResponse(500, {}));
        await flow;

        expect(tauri.callbackListeners).toHaveLength(0);
        expect(tauri.open).not.toHaveBeenCalled();
        expectStagedLogin(app);
    });

    it('a late init cannot steal the listener group from a newer flow', async () => {
        const { app, tauri } = desktop({ login: true });
        const init = pause();
        const flowA = startDesktopFlow(app, noExchange, { initImpl: init.wait });
        const opts = await init.started;
        expect(app._fetch).toHaveBeenCalled();

        // Flow C runs to a live popup while A's init is still in flight.
        await startDesktopFlow(app, carol);
        expect(tauri.popupStates).toHaveLength(1);

        init.resolve(initResponse(opts));
        await flowA;

        expect(tauri.callbackListeners).toHaveLength(1);
        expect(tauri.popupStates).toHaveLength(1);
        await tauri.broadcast('code-c');
        expect(exchangeCalls(app)).toHaveLength(1);
        expect(app._jwtToken).toBe('jwt-c');
    });

    it.each(['active', 'expired'])('blocks new flows during exchange with an %s popup guard', async (guard) => {
        const { app, tauri } = desktop({ login: true });
        const exchange = pause();
        await startDesktopFlow(app, exchange.wait);
        if (guard === 'expired') app._oauthFlowGuardUntil = 0;
        const listenerRun = tauri.broadcast('code-a');
        await exchange.started;
        await app._oauthLogin(PROVIDER, 'login');
        expect(tauri.callbackListeners).toHaveLength(1);
        expect(tauri.open).toHaveBeenCalledOnce();
        expectVisibleError();

        exchange.resolve(alice());
        await listenerRun;
        expect(app._jwtToken).toBe('jwt-a');
        expect(app.showTerminal).toHaveBeenCalled();
        expect(app._oauthFlowGuardUntil).toBe(0);
    });

    it('a password sign-in does not cancel a desktop reauth flow', async () => {
        const { app, tauri } = desktop();
        const grant = pendingGrant(app);
        await startDesktopFlow(app, async () => jsonResponse(200, { reauth_grant: 'grant-1' }), {
            purpose: 'reauth:set-password',
        });

        // A password sign-in happens while the reauth popup is open: the
        // reauth group keeps its own lifecycle.
        await loginToTotp(app);
        await tauri.broadcast('code-r');

        expect(await grant).toBe('grant-1');
        expect(app._pendingOauthSetPasswordResolve).toBeNull();
        expect(app._pendingPassword).toBe('pw-b');
    });

    it('a displaced desktop flow never applies its late success', async () => {
        const { app, tauri } = desktop({ login: true });
        const exchange = pause();
        await startDesktopFlow(app, async (opts) => {
            if (JSON.parse(opts.body).code === 'code-a') return exchange.wait();
            return carol();
        });
        const listenerRun = tauri.broadcast('code-a');
        await exchange.started;
        // Simulate lease expiry without changing the login generation.
        app._oauthFlowGuardUntil = 0;
        await startDesktopFlow(app, carol);
        expect(tauri.callbackListeners).toHaveLength(2);

        exchange.resolve(alice());
        await listenerRun;
        // A's success landed on a displaced group: no terminal, no token.
        expect(app._jwtToken).toBeFalsy();
        expect(app.showTerminal).not.toHaveBeenCalled();

        await tauri.broadcast('code-c', tauri.popupStates[1]);
        expect(app._jwtToken).toBe('jwt-c');
        expect(app.showTerminal).toHaveBeenCalled();
    });

    it('a takeover during the close IPC does not release the newer flow\'s guard', async () => {
        const { app, tauri } = desktop({ login: true });
        const close = pause();
        tauri.close.mockImplementation(close.wait);
        await startDesktopFlow(app, alice);

        const listenerRun = tauri.broadcast('code-a');
        await close.started;
        expect(tauri.close).toHaveBeenCalledOnce();
        expect(app._jwtToken).toBe('jwt-a');
        // A's exchange applied; its close is parked. A password sign-in
        // takes over and a new OAuth flow C arms its own guard.
        await loginToTotp(app);
        await startDesktopFlow(app, carol);
        const cGuard = app._oauthFlowGuardUntil;
        expect(cGuard).toBeGreaterThan(Date.now());

        close.resolve();
        await listenerRun;
        expect(app._oauthFlowGuardUntil).toBe(cGuard);
    });

    it('a desktop reauth failure never clears the password login\'s staged credentials', async () => {
        const { app, tauri } = desktop({ toast: true });
        const grant = pendingGrant(app);
        await startDesktopFlow(app, async () => jsonResponse(403, { error: 'account disabled' }), {
            purpose: 'reauth:set-password',
        });

        await loginToTotp(app);
        await tauri.broadcast('code-r');

        expect(await grant).toBeNull();
        expect(app.showToast).toHaveBeenCalled();
        expectStagedLogin(app);
    });

    it('does not open a displaced popup after native listener registration returns', async () => {
        const { app, tauri } = desktop({ login: true });
        const listen = pauseListen(tauri, 1);

        const flowA = startDesktopFlow(app);
        await expect(listen.started).resolves.toBe('oauth-callback');
        await loginToTotp(app);
        await startDesktopFlow(app, carol);
        expect(tauri.open).toHaveBeenCalledTimes(1);

        listen.resolve();
        await flowA;
        expect(tauri.open).toHaveBeenCalledTimes(1);
    });

    it('shows the popup startup error and releases the guard', async () => {
        const { app, tauri } = desktop();
        tauri.open.mockRejectedValue(new Error('shell refused'));
        await startDesktopFlow(app);

        expectVisibleError();
        expect(app._oauthFlowGuardUntil).toBe(0);
        expect(tauri.unlistenSpies).toHaveLength(2);
        for (const unlisten of tauri.unlistenSpies) expect(unlisten).toHaveBeenCalledOnce();
    });

    it('pre-listener exits settle the reauth waiter', async () => {
        const { app, tauri } = desktop({ login: true, toast: true });
        const grantA = pendingGrant(app);
        const init = pause();
        const flowA = startDesktopFlow(app, noExchange, {
            purpose: 'reauth:set-password',
            initImpl: init.wait,
        });
        await init.started;

        // A newer flow registers (displacing A's would-be group state) and
        // holds the guard; A's parked init then returns ok.
        await startDesktopFlow(app, carol);
        const state = '5'.repeat(64);
        init.resolve(jsonResponse(200, {
            state, callback_target: 'desktop', callback_url: 'https://example.test/oauth-callback/mock',
            authorize_url: `https://login.example.test/oauth?client_id=id&state=${state}`,
        }));
        await flowA;
        expect(await grantA).toBeNull();
        expect(tauri.callbackListeners).toHaveLength(1);
    });

    it('declining the first-use trust confirmation settles the reauth waiter', async () => {
        const { app, tauri } = desktop({ toast: true });
        app.showConfirm.mockResolvedValue(false);
        window.__omtOAuthTrust.oauthTrustStorageKey = (base, id) => `t:${base}:${id}`;
        window.__omtOAuthTrust.requiresOAuthTrustConfirmation = () => true;
        const grant = pendingGrant(app);
        await startDesktopFlow(app, noExchange, {
            purpose: 'reauth:set-password',
        });
        expect(app.showConfirm).toHaveBeenCalled();
        expect(tauri.open).not.toHaveBeenCalled();
        expect(tauri.listen).not.toHaveBeenCalled();
        expect(await grant).toBeNull();
    });

    it.each([
        { owner: 'active', completed: false },
        { owner: 'finished', completed: true },
    ])('unwinds a failed second listen while the new flow is $owner', async ({ completed }) => {
        const { app, tauri } = desktop({ login: true, toast: true });
        const grant = pendingGrant(app, 'account-delete');
        const listen = pauseListen(tauri, 2);
        const flowA = startDesktopFlow(app, noExchange, { purpose: 'reauth:account-delete' });
        await expect(listen.started).resolves.toBe('oauth-error');
        expect(tauri.listen).toHaveBeenCalledTimes(2);
        await loginToTotp(app);
        await startDesktopFlow(app, carol);
        const cGuard = app._oauthFlowGuardUntil;
        expect(cGuard).toBeGreaterThan(Date.now());
        if (completed) {
            await tauri.broadcast('code-c');
            const calls = exchangeCalls(app);
            expect(calls).toHaveLength(1);
            expect(JSON.parse(calls[0][1].body).code).toBe('code-c');
            expect(app._jwtToken).toBe('jwt-c');
            expect(app._oauthFlowGuardUntil).toBe(0);
        }

        listen.reject(new Error('ipc gone'));
        await flowA;
        expect(tauri.unlistenSpies[0]).toHaveBeenCalled();
        expect(await grant).toBeNull();
        expect(app._oauthFlowGuardUntil).toBe(completed ? 0 : cGuard);
        expect(app.showToast).not.toHaveBeenCalled();
    });

    it('keeps a delivered grant if opening the popup later fails', async () => {
        const { app, tauri } = desktop({ toast: true });
        const open = pause();
        tauri.open.mockImplementation(open.wait);
        const resolverCalls = [];
        app._pendingDeleteReauthResolve = (g) => resolverCalls.push(g);
        const flow = startDesktopFlow(app, () =>
            jsonResponse(200, { reauth_grant: 'grant-a' }), { purpose: 'reauth:account-delete' });
        const popup = await open.started;
        expect(popup.state).toBeTruthy();

        // The popup completed and the grant was delivered while the open
        // IPC was still parked.
        await tauri.broadcast('code-a', popup.state);
        expect(resolverCalls).toEqual(['grant-a']);

        open.reject(new Error('shell gone'));
        await flow;
        expect(resolverCalls).toEqual(['grant-a']);
        expect(app.showToast).not.toHaveBeenCalled();
    });

    it('reports the first reauth startup failure', async () => {
        const { app, tauri } = desktop({ toast: true });
        tauri.open.mockRejectedValue(new Error('shell refused'));
        const resolverCalls = [];
        app._pendingDeleteReauthResolve = (g) => resolverCalls.push(g);
        await startDesktopFlow(app, noExchange, {
            purpose: 'reauth:account-delete',
        });

        expect(resolverCalls).toEqual([null]);
        expect(app.showToast).toHaveBeenCalledTimes(1);
        expect(app._oauthFlowGuardUntil).toBe(0);
    });

    it('does not cancel a delivered grant if displaced before the listener returns', async () => {
        const { app, tauri } = desktop({ login: true });
        const body = pause();
        const confirm = pause();
        const resolverCalls = [];
        app._pendingDeleteReauthResolve = (g) => resolverCalls.push(g);
        // Keep the listener suspended exactly after the real exchange delivers the grant.
        const delivered = pause();
        const exchange = app._exchangeOAuthCallback.bind(app);
        vi.spyOn(app, '_exchangeOAuthCallback').mockImplementationOnce(async (...args) => {
            const result = await exchange(...args);
            await delivered.wait();
            return result;
        });
        await startDesktopFlow(app, body.wait, { purpose: 'reauth:account-delete' });

        await loginToTotp(app);
        window.__omtOAuthTrust.requiresOAuthTrustConfirmation = () => true;
        app.showConfirm.mockImplementation(confirm.wait);
        const cFlow = app._oauthLogin(PROVIDER, 'link');
        await confirm.started;

        const listenerRun = tauri.broadcast('code-a');
        await body.started;
        body.resolve(jsonResponse(200, { reauth_grant: 'grant-a' }));
        await delivered.started;
        expect(resolverCalls).toEqual(['grant-a']);
        await loginToTotp(app);
        confirm.resolve(true);
        await cFlow;
        expect(tauri.callbackListeners).toHaveLength(2);

        delivered.resolve();
        await listenerRun;
        expect(resolverCalls).toEqual(['grant-a']);
    });

    it('preserves the staged login when rejecting a second settings flow', async () => {
        const { app, tauri } = desktop({ toast: true });
        const exchange = pause();
        const grantA = pendingGrant(app, 'account-delete');
        await startDesktopFlow(app, exchange.wait, { purpose: 'reauth:account-delete' });
        await loginToTotp(app);
        const listenerRun = tauri.broadcast('code-a');
        await exchange.started;

        const grantC = pendingGrant(app, 'account-delete');
        await app._oauthLogin(PROVIDER, 'reauth:account-delete');
        expectStagedLogin(app);
        expect(app.showToast).toHaveBeenCalled();
        expect(await grantC).toBeNull();
        expect(app._pendingDeleteReauthResolve).toBeNull();

        exchange.resolve(jsonResponse(200, { reauth_grant: 'grant-a' }));
        await listenerRun;
        expect(await grantA).toBe('grant-a');
    });

    it('a reauth displaced mid-exchange settles its waiter', async () => {
        const { app, tauri } = desktop({ login: true });
        const exchange = pause();
        const grant = pendingGrant(app);
        await startDesktopFlow(app, exchange.wait, { purpose: 'reauth:set-password' });
        const listenerRun = tauri.broadcast('code-r');
        await exchange.started;
        await loginToTotp(app);
        await startDesktopFlow(app, carol);

        exchange.resolve(jsonResponse(200, { reauth_grant: 'grant-a' }));
        await listenerRun;
        expect(await grant).toBeNull();
        expect(app._pendingOauthSetPasswordResolve).toBeNull();
    });

    it('settles only the displaced reauth and delivers the new grant', async () => {
        const { app, tauri } = desktop({ toast: true });
        const grantA = pendingGrant(app);
        await startDesktopFlow(app, noExchange, {
            purpose: 'reauth:set-password',
        });
        // The first attempt's popup wait outlives the guard; settings
        // retries and installs a NEW waiter for flow C.
        app._oauthFlowGuardUntil = 0;
        const grantC = pendingGrant(app);
        await startDesktopFlow(app, async () => jsonResponse(200, { reauth_grant: 'grant-c' }), {
            purpose: 'reauth:set-password',
        });

        await tauri.broadcast('code-c', tauri.popupStates[1]);
        expect(await grantA).toBeNull();
        expect(await grantC).toBe('grant-c');
        expect(app._pendingOauthSetPasswordResolve).toBeNull();
    });

    it('settles a reauth displaced by a new login registration', async () => {
        const { app, tauri } = desktop({ login: true });
        const grant = pendingGrant(app);
        await startDesktopFlow(app, noExchange, {
            purpose: 'reauth:set-password',
        });

        // A password sign-in releases the guard (without cancelling the
        // reauth), then a new LOGIN registration displaces the group.
        await loginToTotp(app);
        await startDesktopFlow(app, carol);

        await tauri.broadcast('code-r');
        expect(await grant).toBeNull();
        expect(app._pendingOauthSetPasswordResolve).toBeNull();
    });
});
