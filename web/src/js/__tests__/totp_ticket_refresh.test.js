// @vitest-environment jsdom
//
// totp-verify consumes the single-use login_ticket on EVERY attempt (the
// server consumes it before validating the code), so the frontend must
// obtain a fresh ticket before any retry. These tests pin the app.js
// behavior: lazy refresh when the ticket is missing, background prefetch
// after a wrong code (but not on 429/network errors), single-flight
// sharing between the prefetch and an eager re-submit, and falling back
// to the password step when the refresh itself fails.
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { readSource } from './helpers/source.js';
import { createOmtI18n, OMT_I18N_DICTIONARIES } from '../i18n.js';
import * as shellBridge from '../shell_bridge.js';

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
        <div id="loadingView" style="display:flex"></div>
        <div id="loginView" style="display:flex">
            <div id="loginFormStep"></div>
            <div id="totpStep" style="display:none"></div>
            <div id="registerStep" style="display:none"></div>
            <input id="loginUsername" />
            <input id="loginPassword" />
            <button id="loginSubmitBtn">Sign in</button>
            <div id="loginError"></div>
            <input id="totpCode" />
            <input id="totpRemember" type="checkbox" />
            <input id="totpRememberDays" value="30" />
            <button id="totpSubmitBtn">Verify</button>
        </div>
        <div id="terminalView" style="display:none"></div>
        <div id="mainArea" style="display:none"></div>
        <div id="settingsView" style="display:none"></div>
        <div id="helpView" style="display:none"></div>
        <div id="unlockView" style="display:none"></div>
        <input id="unlockPassword" />
        <input id="oiVibeMode" type="checkbox" />
    `;
    window.history.replaceState(null, '', '/');
}

function makeApp() {
    const app = loadApp();
    app.t = (key, vars) => (vars ? `${key}: ${Object.values(vars).join(' ')}` : key);
    app._storeToken = vi.fn();
    app._initCrypto = vi.fn(async () => undefined);
    // Mirror the real contract: completing a login clears the flow's
    // transient credentials (the real _loginSuccess does this itself).
    app._loginSuccess = vi.fn(async () => {
        app._loginTicket = null;
        app._pendingPassword = null;
    });
    return app;
}

// Simulate the state handleLogin leaves behind when the account requires
// TOTP: a stored ticket + password, TOTP step visible.
function enterTotpStep(app, { ticket = 'ticket-1', password = 'secret' } = {}) {
    app._loginTicket = ticket;
    app._pendingPassword = password;
    document.getElementById('loginUsername').value = 'robin';
    document.getElementById('loginFormStep').style.display = 'none';
    document.getElementById('totpStep').style.display = 'block';
}

const settle = () => new Promise((resolve) => setTimeout(resolve, 0));

describe('totp login ticket refresh (single-use tickets)', () => {
    beforeEach(() => {
        localStorage.clear();
        setupDom();
        delete window.__TAURI__;
        delete window.__TAURI_INTERNALS__;
        delete window.__OMT_SHELL_INVOKE__;
        window.__OMT_SHELL__ = {
            contract_version: 2,
            platform: 'windows',
            desktop_shell: true,
            local_assets: true,
            ws_proxy_available: true,
            native_shortcut_bridge: true,
        };
        window.__omtShellBridge = shellBridge;
    });

    it('refreshes the consumed ticket after a wrong code and the retry succeeds', async () => {
        const app = makeApp();
        enterTotpStep(app);
        document.getElementById('totpCode').value = '000000';

        const calls = [];
        let verifyCount = 0;
        app._fetch = vi.fn(async (path, opts) => {
            calls.push({ path, body: JSON.parse(opts.body) });
            if (path === '/auth/totp-verify') {
                verifyCount += 1;
                if (verifyCount === 1) {
                    return { ok: false, status: 401, json: async () => ({ error: 'invalid TOTP code' }) };
                }
                return { ok: true, status: 200, json: async () => ({ token: 'jwt-1' }) };
            }
            if (path === '/auth/login') {
                return { ok: true, status: 200, json: async () => ({ requires_totp: true, login_ticket: 'ticket-2' }) };
            }
            throw new Error('unexpected path: ' + path);
        });

        await app.handleTotpVerify();

        expect(calls[0].path).toBe('/auth/totp-verify');
        expect(calls[0].body.login_ticket).toBe('ticket-1');
        // Wrong code consumed the ticket → the failure prefetched a fresh
        // one by re-running the password stage.
        expect(calls[1].path).toBe('/auth/login');
        expect(app._storeToken).not.toHaveBeenCalled();
        // The prefetch is fire-and-forget; let it settle.
        await settle();
        expect(app._loginTicket).toBe('ticket-2');
        // _showLoginError cleared the password after the failure; a
        // successful refresh restores it so further retries can refresh too.
        expect(app._pendingPassword).toBe('secret');

        document.getElementById('totpCode').value = '123456';
        await app.handleTotpVerify();

        expect(calls[2].path).toBe('/auth/totp-verify');
        expect(calls[2].body.login_ticket).toBe('ticket-2');
        expect(app._storeToken).toHaveBeenCalledWith(expect.objectContaining({ token: 'jwt-1' }));
        expect(app._loginSuccess).toHaveBeenCalled();
        expect(app._loginTicket).toBeNull();
    });

    it('does not prefetch a new ticket when rate-limited (429)', async () => {
        const app = makeApp();
        enterTotpStep(app);
        document.getElementById('totpCode').value = '000000';

        app._fetch = vi.fn(async () => ({
            ok: false,
            status: 429,
            json: async () => ({ error: 'too many login attempts' }),
        }));

        await app.handleTotpVerify();
        await settle();

        expect(app._fetch).toHaveBeenCalledTimes(1);
        expect(app._fetch.mock.calls[0][0]).toBe('/auth/totp-verify');
        expect(app._loginTicket).toBeNull();
    });

    it('treats the ticket as burned after a network error without prefetching', async () => {
        const app = makeApp();
        enterTotpStep(app);
        document.getElementById('totpCode').value = '000000';

        app._fetch = vi.fn(async () => {
            throw new Error('boom');
        });

        await app.handleTotpVerify();
        await settle();

        expect(app._fetch).toHaveBeenCalledTimes(1);
        expect(app._fetch.mock.calls[0][0]).toBe('/auth/totp-verify');
        expect(app._loginTicket).toBeNull();
    });

    it('lazily fetches a ticket before submitting when none is stored', async () => {
        const app = makeApp();
        enterTotpStep(app, { ticket: null, password: 'secret' });
        document.getElementById('totpCode').value = '111111';

        const calls = [];
        app._fetch = vi.fn(async (path, opts) => {
            calls.push({ path, body: JSON.parse(opts.body) });
            if (path === '/auth/login') {
                return { ok: true, status: 200, json: async () => ({ requires_totp: true, login_ticket: 'ticket-9' }) };
            }
            return { ok: true, status: 200, json: async () => ({ token: 'jwt-1' }) };
        });

        await app.handleTotpVerify();

        expect(calls[0].path).toBe('/auth/login');
        expect(calls[1].path).toBe('/auth/totp-verify');
        expect(calls[1].body.login_ticket).toBe('ticket-9');
        expect(app._storeToken).toHaveBeenCalled();
    });

    it('drops back to the password step when the ticket refresh fails', async () => {
        const app = makeApp();
        enterTotpStep(app, { ticket: null, password: 'stale-secret' });
        document.getElementById('totpCode').value = '111111';

        app._fetch = vi.fn(async (path) => {
            expect(path).toBe('/auth/login');
            return { ok: false, status: 401, json: async () => ({ error: 'invalid credentials' }) };
        });

        await app.handleTotpVerify();

        // No totp-verify was sent — the submit was abandoned.
        expect(app._fetch).toHaveBeenCalledTimes(1);
        expect(app._loginTicket).toBeNull();
        expect(document.getElementById('loginFormStep').style.display).toBe('block');
        expect(document.getElementById('totpStep').style.display).toBe('none');
        // showLoginStep hides the old error; the bounce must explain
        // itself instead of silently swapping the form (codex review P2).
        const err = document.getElementById('loginError');
        expect(err.style.display).toBe('block');
        expect(err.textContent).toContain('invalid credentials');
    });

    it('ignores a late refresh after the user went back to the password step', async () => {
        const app = makeApp();
        enterTotpStep(app);
        document.getElementById('totpCode').value = '000000';

        let releaseLogin;
        const loginGate = new Promise((resolve) => { releaseLogin = resolve; });
        let verifyCount = 0;
        app._fetch = vi.fn(async (path) => {
            if (path === '/auth/login') {
                await loginGate;
                return { ok: true, status: 200, json: async () => ({ requires_totp: true, login_ticket: 'ticket-A' }) };
            }
            verifyCount += 1;
            return { ok: false, status: 401, json: async () => ({ error: 'invalid TOTP code' }) };
        });

        // Wrong code → prefetch starts and blocks on the gated login.
        await app.handleTotpVerify();
        // The user goes back to the password form (a NEW login flow).
        app.showLoginStep();
        expect(app._loginTicket).toBeNull();
        expect(app._pendingPassword).toBeNull();

        // The stale response lands: it must not store its ticket, revive
        // the password, or flip the forms back to the TOTP step.
        releaseLogin();
        await settle();
        expect(app._loginTicket).toBeNull();
        expect(app._pendingPassword).toBeNull();
        expect(document.getElementById('loginFormStep').style.display).toBe('block');
        expect(document.getElementById('totpStep').style.display).toBe('none');
    });

    it('serializes concurrent TOTP submits (Enter + button race)', async () => {
        const app = makeApp();
        enterTotpStep(app);
        document.getElementById('totpCode').value = '000000';

        let releaseVerify;
        const verifyGate = new Promise((resolve) => { releaseVerify = resolve; });
        app._fetch = vi.fn(async (path) => {
            expect(path).toBe('/auth/totp-verify');
            await verifyGate;
            return { ok: true, status: 200, json: async () => ({ token: 'jwt-1' }) };
        });

        // Two submits while the first is still in flight: the second must
        // be dropped, not race the first on the single-use ticket.
        const first = app.handleTotpVerify();
        const second = app.handleTotpVerify();
        releaseVerify();
        await Promise.all([first, second]);

        expect(app._fetch).toHaveBeenCalledTimes(1);
        expect(app._storeToken).toHaveBeenCalledTimes(1);
    });

    it('completes a full login when the refresh response needs no TOTP', async () => {
        const app = makeApp();
        enterTotpStep(app, { ticket: null, password: 'secret' });
        document.getElementById('totpCode').value = '111111';

        app._fetch = vi.fn(async (path) => {
            expect(path).toBe('/auth/login');
            // TOTP was disabled server-side (or a trusted-device cookie
            // satisfied it): the password stage hands back a full login.
            return { ok: true, status: 200, json: async () => ({ token: 'jwt-full' }) };
        });

        await app.handleTotpVerify();

        // The valid session is used, not discarded to the password step.
        expect(app._storeToken).toHaveBeenCalledWith(expect.objectContaining({ token: 'jwt-full' }));
        expect(app._loginSuccess).toHaveBeenCalled();
        expect(app._pendingPassword).toBeNull();
        expect(app._loginTicket).toBeNull();
        // And no totp-verify was sent for the abandoned code.
        expect(app._fetch).toHaveBeenCalledTimes(1);
    });

    it('shows the failure instead of throwing when the refreshed full login cannot initialize', async () => {
        const app = makeApp();
        enterTotpStep(app, { ticket: null, password: 'secret' });
        document.getElementById('totpCode').value = '111111';
        app._initCrypto = vi.fn(async () => {
            throw new Error('decrypt failed');
        });
        app._fetch = vi.fn(async () => ({
            ok: true,
            status: 200,
            json: async () => ({ token: 'jwt-full' }),
        }));

        // Background callers `void` this — a crypto failure must resolve
        // 'failed' (never an unhandled rejection) and say what happened.
        await expect(app._refreshLoginTicket()).resolves.toBe('failed');
        expect(app._loginSuccess).not.toHaveBeenCalled();
        expect(app._pendingPassword).toBeNull();
        expect(app._loginTicket).toBeNull();
        const err = document.getElementById('loginError');
        expect(err.style.display).toBe('block');
        expect(err.textContent).toContain('decrypt failed');
    });

    it('ending the flow clears the held ticket and password', async () => {
        const app = makeApp();
        enterTotpStep(app);
        expect(app._loginTicket).toBe('ticket-1');
        app.showLoginStep();
        expect(app._loginTicket).toBeNull();
        expect(app._pendingPassword).toBeNull();
    });

    it('drops a stale password-stage response from an abandoned flow', async () => {
        const app = makeApp();
        document.getElementById('loginUsername').value = 'robin';
        document.getElementById('loginPassword').value = 'secret';

        let release;
        const gate = new Promise((resolve) => { release = resolve; });
        app._fetch = vi.fn(async () => {
            await gate;
            return { ok: true, status: 200, json: async () => ({ requires_totp: true, login_ticket: 'ticket-A' }) };
        });

        const first = app.handleLogin();
        // While A's request hangs, the user goes back and a new flow
        // establishes its own TOTP state.
        app.showLoginStep();
        app._loginTicket = 'ticket-B';
        app._pendingPassword = 'pw-B';
        release();
        await first;

        // A's late response must not overwrite B's ticket/password or
        // flip B's forms.
        expect(app._loginTicket).toBe('ticket-B');
        expect(app._pendingPassword).toBe('pw-B');
        expect(document.getElementById('loginFormStep').style.display).toBe('block');
        expect(document.getElementById('totpStep').style.display).toBe('none');
    });

    it('does not join another flow\'s in-flight refresh', async () => {
        const app = makeApp();
        enterTotpStep(app);
        document.getElementById('totpCode').value = '000000';

        let releaseOld;
        const oldGate = new Promise((resolve) => { releaseOld = resolve; });
        let loginCalls = 0;
        app._fetch = vi.fn(async (path) => {
            expect(path).toBe('/auth/login');
            loginCalls += 1;
            if (loginCalls === 1) {
                await oldGate; // old flow's refresh hangs
                return { ok: true, status: 200, json: async () => ({ requires_totp: true, login_ticket: 'ticket-old' }) };
            }
            return { ok: true, status: 200, json: async () => ({ requires_totp: true, login_ticket: 'ticket-new' }) };
        });

        const oldRefresh = app._refreshLoginTicket(); // flow 0, gated
        app.showLoginStep(); // flow ends; B starts a new flow
        app._pendingPassword = 'pw-B'; // B's flow holds a password again
        const newRefresh = app._refreshLoginTicket(); // must NOT join A's flight

        await expect(newRefresh).resolves.toBe('ticket');
        expect(app._loginTicket).toBe('ticket-new');

        releaseOld();
        await expect(oldRefresh).resolves.toBe('stale');
        // The old landing must not have clobbered B's fresh ticket.
        expect(app._loginTicket).toBe('ticket-new');
        expect(app._fetch).toHaveBeenCalledTimes(2);
    });

    it('a stale flow\'s network error leaves the current flow\'s credentials alone', async () => {
        const app = makeApp();
        enterTotpStep(app);
        document.getElementById('totpCode').value = '000000';

        let release;
        const gate = new Promise((resolve) => { release = resolve; });
        app._fetch = vi.fn(async () => {
            await gate;
            throw new Error('boom'); // A's verify dies late
        });

        const first = app.handleTotpVerify();
        app.showLoginStep(); // user goes back → new flow
        app._pendingPassword = 'pw-B'; // new flow's state
        release();
        await first;

        // A's error display (which also nulls the password) was skipped.
        expect(app._pendingPassword).toBe('pw-B');
        const err = document.getElementById('loginError');
        expect(err.textContent).toBe('');
    });

    it('shares one in-flight refresh between the prefetch and an eager re-submit', async () => {
        const app = makeApp();
        enterTotpStep(app);
        document.getElementById('totpCode').value = '000000';

        let releaseLogin;
        const loginGate = new Promise((resolve) => { releaseLogin = resolve; });
        const calls = [];
        let verifyCount = 0;
        app._fetch = vi.fn(async (path, opts) => {
            calls.push({ path, body: JSON.parse(opts.body) });
            if (path === '/auth/login') {
                await loginGate;
                return { ok: true, status: 200, json: async () => ({ requires_totp: true, login_ticket: 'ticket-2' }) };
            }
            verifyCount += 1;
            if (verifyCount === 1) {
                return { ok: false, status: 401, json: async () => ({ error: 'invalid TOTP code' }) };
            }
            return { ok: true, status: 200, json: async () => ({ token: 'jwt-1' }) };
        });

        // First attempt: wrong code → the background prefetch starts and
        // blocks on the gated password stage.
        await app.handleTotpVerify();
        expect(calls.filter((c) => c.path === '/auth/login')).toHaveLength(1);

        // The user re-submits before the prefetch lands. _showLoginError
        // already cleared the stored password, so a second flight could not
        // capture it — the single-flight guard must share the first one.
        document.getElementById('totpCode').value = '123456';
        const second = app.handleTotpVerify();
        releaseLogin();
        await second;

        expect(calls.filter((c) => c.path === '/auth/login')).toHaveLength(1);
        const verifies = calls.filter((c) => c.path === '/auth/totp-verify');
        expect(verifies[1].body.login_ticket).toBe('ticket-2');
        expect(app._storeToken).toHaveBeenCalled();
    });

    it('drops a superseded flow\'s late crypto failure without touching the new flow', async () => {
        const app = makeApp();
        enterTotpStep(app, { ticket: null, password: 'secret' });
        document.getElementById('totpCode').value = '111111';

        let release;
        const gate = new Promise((resolve) => { release = resolve; });
        app._fetch = vi.fn(async () => ({
            ok: true,
            status: 200,
            json: async () => ({ token: 'jwt-A' }), // full login, no TOTP
        }));
        app._initCrypto = vi.fn(async (pw, isStale) => {
            await gate;
            // Contract of the guarded crypto init (crypto.js): a superseded
            // flow aborts instead of committing an identity write.
            if (isStale && isStale()) throw new Error('login flow superseded');
        });

        const first = app.handleTotpVerify();
        // Wait until the flow has actually ENTERED crypto (codex r4:
        // switching before this point only exercises the response guard).
        await settle();
        expect(app._initCrypto).toHaveBeenCalledTimes(1);
        // While A waits in crypto, the user goes back and a new flow holds
        // fresh credentials.
        app.showLoginStep();
        app._loginTicket = 'ticket-B';
        app._pendingPassword = 'pw-B';
        release();
        await first;

        expect(app._loginTicket).toBe('ticket-B');
        expect(app._pendingPassword).toBe('pw-B');
        expect(app._loginSuccess).not.toHaveBeenCalled();
        const err = document.getElementById('loginError');
        expect(err.textContent).toBe('');
    });

    it('resets the TOTP submit button a hung request left disabled', async () => {
        const app = makeApp();
        enterTotpStep(app);
        document.getElementById('totpCode').value = '000000';
        const btn = document.getElementById('totpSubmitBtn');

        let release;
        const gate = new Promise((resolve) => { release = resolve; });
        app._fetch = vi.fn(async () => {
            await gate;
            return { ok: true, status: 200, json: async () => ({ token: 'jwt-A' }) };
        });

        const first = app.handleTotpVerify();
        expect(btn.disabled).toBe(true);
        // The user goes back — the shared button must not stay disabled for
        // the NEXT flow (codex r3).
        app.showLoginStep();
        expect(btn.disabled).toBe(false);

        // A fresh password login re-enters the TOTP step with the button
        // usable.
        document.getElementById('loginUsername').value = 'robin';
        document.getElementById('loginPassword').value = 'secret';
        app._fetch = vi.fn(async (path) => {
            expect(path).toBe('/auth/login');
            return { ok: true, status: 200, json: async () => ({ requires_totp: true, login_ticket: 'ticket-B' }) };
        });
        await app.handleLogin();
        expect(btn.disabled).toBe(false);
        expect(app._loginTicket).toBe('ticket-B');

        // The hung request settles late: stale, and it must not re-disable
        // or otherwise touch the new flow\'s button.
        release();
        await first;
        expect(btn.disabled).toBe(false);
        // The stale success stored no session of its own (handleLogin's ok
        // branch does store the TOTP-stage response object; that is not a
        // session).
        expect(app._storeToken).not.toHaveBeenCalledWith(expect.objectContaining({ token: 'jwt-A' }));
    });

    it('a late OAuth result does not clobber a newer password login', async () => {
        const app = makeApp();
        app.showTerminal = vi.fn();

        let release;
        const gate = new Promise((resolve) => { release = resolve; });
        app.testAuth = vi.fn(async () => {
            await gate;
            return true;
        });

        // OAuth A verifies (hangs in testAuth).
        const oauthP = app._applyOAuthLoginResult({ jwt_token: 'jwt-A' }, true, null)
            .catch(() => 'errored');

        // Meanwhile a password login completes a NEW flow.
        document.getElementById('loginUsername').value = 'robin';
        document.getElementById('loginPassword').value = 'secret';
        app._fetch = vi.fn(async () => ({
            ok: true,
            status: 200,
            json: async () => ({ token: 'jwt-B' }),
        }));
        await app.handleLogin();
        expect(app._storeToken).toHaveBeenCalledWith(expect.objectContaining({ token: 'jwt-B' }));
        expect(app._loginSuccess).toHaveBeenCalledTimes(1);

        // A\'s verification resolves true late — it must be dropped, not
        // painted over B\'s completed login.
        release();
        await oauthP;
        expect(app.showTerminal).not.toHaveBeenCalled();
        expect(app._loginSuccess).toHaveBeenCalledTimes(1);
    });
});
