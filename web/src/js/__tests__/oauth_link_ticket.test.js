// @vitest-environment jsdom
import { describe, it, expect, beforeEach, vi } from 'vitest';
import { readSource } from './helpers/source.js';
import { createOmtI18n, OMT_I18N_DICTIONARIES } from '../i18n.js';

// OAuth link-ticket flow: an exchange that verified the provider identity
// but found no linked account stores a one-shot ticket in sessionStorage,
// shows a not-linked notice, and claims the link right after the next
// successful authentication (showTerminal).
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
        <div id="loginView" style="display:none"></div>
        <div id="softKeyboard" style="display:none"></div>
    `;
    // No #loginError on purpose: the fallback-to-toast path is under test.
}

const OAUTH_CALLBACK_PAYLOAD = { code: 'provider-code', state: 'a'.repeat(64) };

function mockExchange(app, status, body) {
    app._fetch = vi.fn(async () => ({ ok: false, status, json: async () => body }));
}

async function exchange(app) {
    return app._exchangeOAuthCallback('feishu', 'login', OAUTH_CALLBACK_PAYLOAD, false, 'Feishu');
}

describe('OAuth link ticket', () => {
    beforeEach(() => {
        localStorage.clear();
        sessionStorage.clear();
        setupDom();
    });

    it('stores the ticket and shows the sign-up-aware notice on "account not linked"', async () => {
        const app = loadApp();
        app._oauthOpenRegistration = true;
        mockExchange(app, 403, { error: 'account not linked', link_ticket: 't1' });

        await expect(exchange(app)).resolves.toBeUndefined();

        const key = app._oauthLinkTicketKey(window.location.origin);
        const stored = JSON.parse(sessionStorage.getItem(key));
        expect(stored).toMatchObject({ provider_id: 'feishu', ticket: 't1' });
        expect(typeof stored.saved_at).toBe('number');

        expect(document.getElementById('oauthNoticeModal')).toBeTruthy();
        const summary = document.querySelector('.oauth-notice-summary').textContent;
        expect(summary).toContain('Feishu verified your identity');
        expect(summary).toContain('Sign in (or create an account)');
    });

    it('shows the no-sign-up notice variant when registration is closed', async () => {
        const app = loadApp();
        app._oauthOpenRegistration = false;
        mockExchange(app, 403, { error: 'account not linked', link_ticket: 't2' });

        await expect(exchange(app)).resolves.toBeUndefined();

        const summary = document.querySelector('.oauth-notice-summary').textContent;
        expect(summary).toContain('Sign in with your username and password');
    });

    it('throws the allow-list error for "account not allowed"', async () => {
        const app = loadApp();
        mockExchange(app, 403, { error: 'account not allowed' });

        await expect(exchange(app)).rejects.toThrow('This feishu account is not on the allow list.');
        expect(sessionStorage.length).toBe(0);
        expect(document.getElementById('oauthNoticeModal')).toBeNull();
    });

    it.each([
        ['github', false],
        ['feishu', true],
    ])('handles a pending %s link ticket when the user signs in with GitHub', async (pendingProvider, shouldConfirm) => {
        const app = loadApp();
        app._serverUrl = 'https://example.test';
        app._oauthCallbackTarget = () => 'ios';
        app._oauthProviders = [];
        app._storePendingOAuthLinkTicket(pendingProvider, 'earlier-ticket', 'octocat');
        app.showConfirm = vi.fn(async () => false);
        const init = {
            state: 'b'.repeat(64),
            callback_target: 'system-browser',
            callback_url: 'https://example.test/oauth-callback/github',
            authorize_url: 'https://github.com/login/oauth/authorize',
            poll_token: 'test-poll-token',
        };
        app._fetch = vi.fn(async () => ({ ok: true, json: async () => init }));
        app._runSystemBrowserOAuth = vi.fn(async () => app._maybeClaimPendingOAuthLink());
        vi.stubGlobal('__omtOAuthTrust', {
            validateOAuthAuthorizeUrl: authorizeUrl => ({ authorizeUrl }),
            oauthTrustStorageKey: () => 'test-provider-trust',
            requiresOAuthTrustConfirmation: () => false,
        });
        try {
            await app._oauthLogin({ id: 'github', provider_type: 'github' });
            expect(app._runSystemBrowserOAuth).toHaveBeenCalledOnce();
            expect(app.showConfirm).toHaveBeenCalledTimes(shouldConfirm ? 1 : 0);
            expect(app._peekPendingOAuthLinkTicket()).toBeNull();
        } finally {
            vi.unstubAllGlobals();
        }
    });

    it('claims the ticket after an explicit confirmation and reports success', async () => {
        const app = loadApp();
        app._oauthProviders = [];
        app._storePendingOAuthLinkTicket('feishu', 't1', 'octocat');
        app._username = 'alice';
        app.showConfirm = vi.fn(async () => true);
        app._fetch = vi.fn().mockResolvedValue({ ok: true });
        app.showToast = vi.fn();

        await app._maybeClaimPendingOAuthLink();

        // gitea#24 S1: the confirmation names the provider identity AND the
        // target account before anything is bound.
        expect(app.showConfirm).toHaveBeenCalledTimes(1);
        const [title, body] = app.showConfirm.mock.calls[0];
        expect(title).toContain('feishu');
        expect(body).toContain('octocat');
        expect(body).toContain('alice');

        expect(app._fetch).toHaveBeenCalledWith('/api/v1/user/oauth-links/claim', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ link_ticket: 't1', expected_account: 'alice' }),
        });
        expect(app.showToast).toHaveBeenCalledWith(
            expect.stringContaining('feishu linked to your account'),
            4000,
        );
        expect(sessionStorage.getItem(app._oauthLinkTicketKey(window.location.origin))).toBeNull();
    });

    it('binds the claim to the nonce embedded in the ticket blob and sweeps leftovers', async () => {
        const app = loadApp();
        app._oauthProviders = [];
        const nonce = 'ab'.repeat(32);
        app._storePendingOAuthLinkTicket('feishu', 't1', 'octocat', nonce);
        // A stale per-state entry from the (already consumed) exchange must
        // not survive the claim either.
        app._storeOAuthFlowNonce('c'.repeat(64));
        app.showConfirm = vi.fn(async () => true);
        app._fetch = vi.fn().mockResolvedValue({ ok: true });
        app.showToast = vi.fn();

        await app._maybeClaimPendingOAuthLink();

        const body = JSON.parse(app._fetch.mock.calls[0][1].body);
        expect(body.flow_nonce).toBe(nonce);
        // codex r2 P2-1: the claim's sweep only removes EXPIRED entries —
        // a fresh per-state key (a concurrent flow mid-flight) survives.
        expect(app._readOAuthFlowNonce('c'.repeat(64))).toMatch(/^[0-9a-fA-F]{64}$/);
    });

    it('keys the flow nonce by state — a stale nonce from another flow is unreachable (R)', async () => {
        const app = loadApp();
        const stateA = '1'.repeat(64);
        const stateB = '2'.repeat(64);
        app._storeOAuthFlowNonce(stateA);
        const nonceA = app._readOAuthFlowNonce(stateA);
        expect(nonceA).toMatch(/^[0-9a-fA-F]{64}$/);
        // The callback page of a DIFFERENT state (an attacker-initiated
        // callback opened in this tab) finds nothing to attach.
        expect(app._readOAuthFlowNonce(stateB)).toBe('');
        // codex r2 P2-1: storing flow B must NOT drop flow A's fresh entry
        // (concurrent provider buttons). A's leftover is still unreachable
        // through B's key, and A's state is one-shot server-side — it can
        // never be redeemed twice.
        app._storeOAuthFlowNonce(stateB);
        expect(app._readOAuthFlowNonce(stateA)).toMatch(/^[0-9a-fA-F]{64}$/);
        expect(app._readOAuthFlowNonce(stateB)).toMatch(/^[0-9a-fA-F]{64}$/);
        expect(app._oauthFlowNonceKey(stateA)).not.toBe(app._oauthFlowNonceKey(stateB));
    });

    it('does not claim when the confirmation is declined', async () => {
        const app = loadApp();
        app._oauthProviders = [];
        app._storePendingOAuthLinkTicket('feishu', 't1', 'octocat');
        const state = '3'.repeat(64);
        app._storeOAuthFlowNonce(state);
        app.showConfirm = vi.fn(async () => false);
        app._fetch = vi.fn();
        app.showToast = vi.fn();

        await app._maybeClaimPendingOAuthLink();

        expect(app._fetch).not.toHaveBeenCalled();
        expect(app.showToast).not.toHaveBeenCalled();
        // The ticket is consumed (never retried silently) — declining ends
        // the claim. The per-state nonce key itself is left to its TTL: it
        // is only readable through THIS state's key and the state was
        // one-shot at the server, so nothing can redeem it again.
        expect(sessionStorage.getItem(app._oauthLinkTicketKey(window.location.origin))).toBeNull();
        expect(app._readOAuthFlowNonce(state)).toMatch(/^[0-9a-fA-F]{64}$/);
    });

    it('reports a conflict when the provider is already linked to another user', async () => {
        const app = loadApp();
        app._storePendingOAuthLinkTicket('feishu', 't1');
        app.showConfirm = vi.fn(async () => true);
        app._fetch = vi.fn().mockResolvedValue({ ok: false, status: 409 });
        app.showToast = vi.fn();

        await app._maybeClaimPendingOAuthLink();

        expect(app.showToast).toHaveBeenCalledWith(
            expect.stringContaining('already linked to another user'),
            6000,
        );
        // The one-shot ticket is consumed even on conflict.
        expect(sessionStorage.getItem(app._oauthLinkTicketKey(window.location.origin))).toBeNull();
    });

    it('falls back to the manual-linking hint when the claim request fails', async () => {
        const app = loadApp();
        app._storePendingOAuthLinkTicket('feishu', 't1');
        app.showConfirm = vi.fn(async () => true);
        app._fetch = vi.fn().mockRejectedValue(new Error('offline'));
        app.showToast = vi.fn();

        await app._maybeClaimPendingOAuthLink();

        expect(app.showToast).toHaveBeenCalledWith(
            expect.stringContaining('Could not finish linking feishu'),
            6000,
        );
    });

    it('never claims a ticket older than 15 minutes', async () => {
        const app = loadApp();
        const key = app._oauthLinkTicketKey(window.location.origin);
        sessionStorage.setItem(key, JSON.stringify({
            provider_id: 'feishu',
            ticket: 'stale-ticket',
            saved_at: Date.now() - (15 * 60 * 1000 + 1000),
        }));
        app._fetch = vi.fn();
        app.showToast = vi.fn();

        await app._maybeClaimPendingOAuthLink();

        expect(app._fetch).not.toHaveBeenCalled();
        expect(app.showToast).not.toHaveBeenCalled();
    });

    it('fills the native login path identity before the first render', async () => {
        // omtn skips the page reload the browser path uses to re-run init →
        // testAuth; without an explicit fetch here, _username/_role stay
        // undefined (blank settings username, "user" badge for an admin,
        // hidden admin menu — observed on omtn-win after this train's
        // feishu not-linked → password sign-in flow).
        const app = loadApp();
        const calls = [];
        app._usesNativeJwtAuth = () => true;
        app._nativeIdentityBridge = false;
        app.testAuth = vi.fn(async () => { calls.push('testAuth'); return true; });
        app.showTerminal = () => { calls.push('showTerminal'); };
        await app._loginSuccess();
        expect(calls).toEqual(['testAuth', 'showTerminal']);
        expect(document.getElementById('loginView').style.display).toBe('none');
    });

    it('renders the terminal even when the post-login identity fetch fails', async () => {
        const app = loadApp();
        const calls = [];
        app._usesNativeJwtAuth = () => true;
        app._nativeIdentityBridge = false;
        app.testAuth = vi.fn(async () => { calls.push('testAuth'); return false; });
        app.showTerminal = () => { calls.push('showTerminal'); };
        await app._loginSuccess();
        expect(calls).toEqual(['testAuth', 'showTerminal']);
    });

    it('claims the pending link ticket as the first step of showTerminal()', () => {
        const app = loadApp();
        const calls = [];
        app._maybeClaimPendingOAuthLink = () => {
            calls.push('claim');
            // Abort showTerminal before its heavy terminal bootstrap — the
            // ordering claim ("claim runs first") is all this test needs.
            throw new Error('stop-after-claim');
        };
        expect(() => app.showTerminal()).toThrow('stop-after-claim');
        expect(calls).toEqual(['claim']);
    });

    it('falls back to a toast when #loginError does not exist', () => {
        const app = loadApp();
        app.showToast = vi.fn();

        app._showLoginError('oauth went wrong');

        expect(app.showToast).toHaveBeenCalledWith('oauth went wrong', 6000);

        const withElement = loadApp();
        const el = document.createElement('div');
        el.id = 'loginError';
        document.body.appendChild(el);
        withElement.showToast = vi.fn();
        withElement._showLoginError('inline error');
        expect(el.textContent).toBe('inline error');
        expect(withElement.showToast).not.toHaveBeenCalled();
    });
});
