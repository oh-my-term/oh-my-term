import { once } from 'node:events';
import { setTimeout as delay } from 'node:timers/promises';
import { beforeEach, describe, expect, it } from 'vitest';
import { appDom } from './helpers/app_dom.js';
import { listenHttp, replyJson } from './helpers/local_http.js';

const version = { project_version: '5', protocol_version: '2' };
const provider = id => ({ providers: [{ id, display_name: id, provider_type: 'github' }] });

function partialJson(response) {
    response.writeHead(200, { 'Content-Type': 'application/json' });
    response.write('{');
    return once(response, 'close', { signal: AbortSignal.timeout(12000) });
}

describe('changing the login server', () => {
    let app, window, document, input, oldRoot, newRoot, requests, routes;

    beforeEach(async () => {
        requests = [];
        routes = new Map();
        const origin = await listenHttp((request, response) => {
            requests.push({ path: request.url, authorization: request.headers.authorization, response });
            const handler = routes.get(request.url)?.shift();
            if (handler) handler(response);
            else if (request.url.endsWith('/api/v1/version')) replyJson(response, version);
            else response.writeHead(401).end();
        });
        oldRoot = origin + '/account-a';
        newRoot = origin + '/account-b';
        startLogin();
    });

    function startLogin(authRequestTimeoutMs) {
        window?.close();
        ({ app, window, document } = appDom(oldRoot, { token: 'old-token', authRequestTimeoutMs }));
        window.sessionStorage.setItem('omt_oauth_jwt_token', 'old-session');
        app._showServerUrlConfig({ fromLogin: true });
        input = document.getElementById('serverUrlInput');
        input.value = newRoot;
    }

    async function pendingRequest(path) {
        await expect.poll(() => requests.map(request => request.path), { timeout: 2000 }).toContain(path);
        return requests.find(request => request.path === path).response;
    }

    async function loadOldProviders() {
        routes.set('/account-a/auth/providers', [response => replyJson(response, {
            ...provider('old'), password_login_enabled: false, open_registration: true,
        })]);
        await app._fetchProviders();
        expect(app._oauthProviders).toEqual(provider('old').providers);
    }

    it('drops the previous token and cached methods before authenticating on another mount', async () => {
        await loadOldProviders();
        await app._saveServerUrl();
        await app._fetchProviders();

        expect(app._serverUrl).toBe(newRoot);
        expect(app._jwtToken).toBeNull();
        expect(app._wsProtocols()).toBeUndefined();
        expect(window.localStorage.getItem('omt_server_url')).toBe(newRoot);
        expect(window.localStorage.getItem('omt_jwt_token')).toBeNull();
        expect(window.sessionStorage.getItem('omt_oauth_jwt_token')).toBeNull();
        const next = requests.slice(1);
        expect(next.map(request => request.path)).toEqual([
            '/account-b/api/v1/version', '/account-b/auth/status', '/account-b/auth/providers',
        ]);
        expect(next.every(request => request.authorization === undefined)).toBe(true);
        expect(app._oauthProviders).toBeNull();
        expect(app._oauthProvidersPromise).toBeNull();
        expect(app._oauthOpenRegistration).toBeUndefined();
        expect(app._passwordLoginEnabled).toBeUndefined();
        expect(document.getElementById('loginUsername')).toBeTruthy();
        expect(document.getElementById('passwordLoginFields').hidden).toBe(false);
    });

    it('keeps the signed-in account when confirming the same server with a trailing slash', async () => {
        input.value = oldRoot + '/';
        await app._saveServerUrl();
        await app._fetchProviders();
        expect(window.localStorage.getItem('omt_jwt_token')).toBe('old-token');
        expect(requests.find(request => request.path === '/account-a/auth/status').authorization).toBe('Bearer old-token');
    });

    it.each([[503, {}], [200, {}], [200, null]])(
        'leaves credentials and providers intact if validation returns %i %j', async (status, data) => {
            await loadOldProviders();
            const cached = app._oauthProviders;
            routes.set('/account-b/api/v1/version', [response => replyJson(response, data, status)]);
            await app._saveServerUrl();

            expect(app._serverUrl).toBe(oldRoot);
            expect(window.localStorage.getItem('omt_jwt_token')).toBe('old-token');
            expect(app._oauthProviders).toBe(cached);
            expect(app._oauthProvidersPromise).toBeNull();
            expect(requests.map(request => request.path)).toEqual(['/account-a/auth/providers', '/account-b/api/v1/version']);
            expect(document.getElementById('serverUrlBtn').disabled).toBe(false);
            expect(document.getElementById('serverUrlError').textContent).not.toBe('');
        });

    it.each(['credentials', 'query', 'fragment', 'malformed'])('rejects an address with %s', async invalid => {
        input.value = {
            credentials: newRoot.replace('://', '://name:pw@'),
            query: newRoot + '?',
            fragment: newRoot + '#x',
            malformed: 'invalid',
        }[invalid];
        await app._saveServerUrl();
        expect(requests).toHaveLength(0);
        expect(window.localStorage.getItem('omt_server_url')).toBe(oldRoot);
        expect(document.getElementById('serverUrlError').textContent).not.toBe('');
    });

    it('ignores an earlier provider reply with an incomplete body', async () => {
        routes.set('/account-a/auth/providers', [() => {}]);
        routes.set('/account-b/auth/providers', [response => replyJson(response, provider('new'))]);
        const old = app._fetchProviders();
        const response = await pendingRequest('/account-a/auth/providers');
        const closed = partialJson(response);

        await app._saveServerUrl();
        await app._fetchProviders();
        await old;
        await closed;

        expect(app._oauthProviders).toEqual(provider('new').providers);
        expect(document.getElementById('passwordLoginFields').hidden).toBe(false);
        expect(document.querySelector('#oauthProviders button').dataset.providerId).toBe('new');
        expect(requests).toHaveLength(4);
    });

    it('lets the user cancel an address check and keeps the original login active', async () => {
        routes.set('/account-b/api/v1/version', [() => {}]);
        const check = app._saveServerUrl();
        const response = await pendingRequest('/account-b/api/v1/version');
        const closed = once(response, 'close', { signal: AbortSignal.timeout(2000) });
        input.dispatchEvent(new window.KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
        await Promise.all([check, closed, app._fetchProviders()]);
        expect(response.writableFinished).toBe(false);
        expect(app._serverUrl).toBe(oldRoot);
        expect(window.localStorage.getItem('omt_jwt_token')).toBe('old-token');
        expect(document.activeElement).toBe(document.querySelector('.login-server-config'));
        expect(requests.some(request => request.path === '/account-b/auth/status')).toBe(false);
    });

    it('allows retry after a failed provider request while sharing simultaneous reads', async () => {
        app.showLogin();
        await app._fetchProviders();
        expect(document.getElementById('passwordLoginFields').hidden).toBe(false);
        routes.set('/account-a/auth/providers', [response => replyJson(response, {
            ...provider('available'), password_login_enabled: false,
        })]);
        const pending = app._fetchProviders();
        expect(app._fetchProviders()).toBe(pending);
        await pending;
        expect(document.getElementById('passwordLoginFields').hidden).toBe(true);
        expect(document.querySelector('#oauthProviders button').dataset.providerId).toBe('available');
        expect(requests).toHaveLength(2);
    });

    it('returns to a usable form after a stalled provider request', async () => {
        startLogin(250);
        routes.set('/account-a/auth/providers', [() => {}]);
        app.showLogin();
        expect(document.getElementById('passwordLoginFields').hidden).toBe(true);
        const pending = app._fetchProviders();
        const response = await pendingRequest('/account-a/auth/providers');
        const closed = once(response, 'close', { signal: AbortSignal.timeout(12000) });
        await Promise.all([pending, closed]);
        expect(document.getElementById('passwordLoginFields').hidden).toBe(false);
        expect(app._oauthProvidersPromise).toBeNull();
        expect(app._providerCheck).toBeNull();
        expect(response.writableFinished).toBe(false);
    });

    it.each(['late body', 'broken connection'])('keeps newer verification after an earlier %s', async outcome => {
        routes.set('/account-a/auth/status', [() => {}, response => replyJson(response, {
            user_id: 2, username: 'new', role: 'user',
        })]);
        const old = app.testAuth();
        const response = await pendingRequest('/account-a/auth/status');
        if (outcome === 'late body') {
            response.writeHead(200, { 'Content-Type': 'application/json' });
            response.write('{');
        }
        app._storeToken({ token: 'new-token' });
        expect(await app.testAuth()).toBe(true);
        const current = app._identityAccountCtx;
        const generation = app._identityAccountCtxGen;
        expect(current.userId).toBe('2');
        if (outcome === 'late body') response.end('"user_id":1,"username":"previous","role":"admin"}');
        else response.destroy();

        expect(await old).toBe(false);
        expect([app._userId, app._username, app._role]).toEqual([2, 'new', 'user']);
        expect(app._identityAccountCtx).toBe(current);
        expect(app._identityAccountCtxGen).toBe(generation);
    });

    it('leaves a token stored by another tab on another mount alone', () => {
        window.localStorage.setItem('omt_server_url', newRoot);
        window.localStorage.setItem('omt_jwt_token', 'new');
        app._storeToken({ token: 'old-tab' });
        expect(app._jwtToken).toBe('old-tab');
        expect(window.localStorage.getItem('omt_jwt_token')).toBe('new');
    });

    it('discards a cached token when startup discovers a different native root', () => {
        app._rememberServerRoot(newRoot);
        expect(app._jwtToken).toBeNull();
        expect(window.localStorage.getItem('omt_jwt_token')).toBeNull();
        expect(window.localStorage.getItem('omt_server_url')).toBe(newRoot);
    });

    it('preserves the primary login storage while starting a draft', () => {
        app._mobileProfileDraft = 'draft';
        app._rememberServerRoot(newRoot);
        app._storeToken({ token: 'draft-token' });
        expect(app._jwtToken).toBe('draft-token');
        expect(window.localStorage.getItem('omt_server_url')).toBe(oldRoot);
        expect(window.localStorage.getItem('omt_jwt_token')).toBe('old-token');
    });

    it('bounds version checks and leaves the old account available after a timeout', async () => {
        startLogin(250);
        routes.set('/account-b/api/v1/version', [() => {}]);
        const check = app._saveServerUrl();
        const response = await pendingRequest('/account-b/api/v1/version');
        const closed = once(response, 'close', { signal: AbortSignal.timeout(12000) });
        await Promise.all([check, closed]);
        expect(document.getElementById('serverUrlError').textContent).toContain('0.25 seconds');
        expect(document.getElementById('serverUrlBtn').disabled).toBe(false);
        expect(window.localStorage.getItem('omt_jwt_token')).toBe('old-token');
        expect(app._serverUrlProbe).toBeNull();
        expect(response.writableFinished).toBe(false);
    });

    it('does not submit when Enter immediately follows the last IME composition', async () => {
        const enter = () => input.dispatchEvent(new window.KeyboardEvent('keydown', { key: 'Enter', cancelable: true }));
        input.dispatchEvent(new window.CompositionEvent('compositionend'));
        expect(enter()).toBe(true);
        expect(document.getElementById('serverUrlBtn').disabled).toBe(false);
        expect(requests).toHaveLength(0);
        await delay(110);
        expect(enter()).toBe(false);
        await expect.poll(() => document.getElementById('loginUsername'), { timeout: 2000 }).toBeTruthy();
        await app._fetchProviders();
        expect(requests.filter(request => request.path === '/account-b/api/v1/version')).toHaveLength(1);
    });

    it('keeps the primary account untouched when editing a mobile profile draft', async () => {
        app.showLogin();
        await app._fetchProviders();
        app._mobileProfileDraft = 'draft';
        app._shellInfo = { mobile_workspace_accounts: true };
        await app._showServerUrlConfig({ fromLogin: true });
        expect(document.getElementById('loginUsername')).toBeTruthy();
        expect(document.getElementById('serverUrlInput')).toBeNull();
        expect(window.localStorage.getItem('omt_server_url')).toBe(oldRoot);
        expect(window.localStorage.getItem('omt_jwt_token')).toBe('old-token');
    });
});
