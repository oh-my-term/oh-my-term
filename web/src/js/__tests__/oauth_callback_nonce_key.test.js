// @vitest-environment jsdom
// issue #16 codex r2: the standalone callback page read the per-flow nonce
// (and wrote the not-linked ticket) under `location.origin`, while the
// initiating SPA keys both by ITS server base
// (`this._serverUrl || window.location.origin`). With a deployment that is
// explicitly configured as its own prefixed base (https://host/omt) the two
// keys differ by the prefix: the exchange carried no nonce and omts refused
// the sealed state. These tests run the REAL callback script against a nonce
// stored by the REAL SPA function, so a drift between the two derivations
// fails here instead of at the provider redirect.
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { readSource } from './helpers/source.js';
import { createOmtI18n, OMT_I18N_DICTIONARIES } from '../i18n.js';

const page = readSource('oauth-callback.html');
const appSource = readSource('js/app.js');
const utilsSource = readSource('js/utils.js');
// app.js calls this.t() but t()/tHtml() are defined in settings.js (one
// class-level definition) — the harness class must carry them too.
const settingsSource = readSource('js/settings.js');
// The page's main IIFE. The other block is `<script data-theme-init>` (an
// attributed tag), so the plain `<script>` tag is the main one.
const callbackScript = page.slice(page.lastIndexOf('<script>') + '<script>'.length, page.lastIndexOf('</script>'));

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

function stubLocation(url) {
    const u = new URL(url);
    const replace = vi.fn();
    Object.defineProperty(window, 'location', {
        configurable: true,
        value: { href: url, origin: u.origin, pathname: u.pathname, search: u.search, replace },
    });
    return replace;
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

// Runs the real callback script; fetch answers from a scripted list, one
// response per call (the last one repeats).
function runCallbackPage(responses) {
    const calls = [];
    vi.stubGlobal('fetch', vi.fn(async (url, init) => {
        calls.push({ url, init: { ...init }, body: JSON.parse(init.body) });
        const next = responses[Math.min(calls.length - 1, responses.length - 1)];
        return { status: next.status, ok: next.status >= 200 && next.status < 300, json: async () => next.body };
    }));
    expect(callbackScript).toContain("const marker = '/oauth-callback/';");
    new Function(callbackScript)();
    return calls;
}

const STATE = '0123456789abcdef'.repeat(4);

describe('oauth callback page keys the flow nonce like the initiating SPA (issue #16 codex r2)', () => {
    beforeEach(() => {
        localStorage.clear();
        sessionStorage.clear();
        setupCard();
    });

    afterEach(() => {
        vi.unstubAllGlobals();
        delete window.__omtShellBridge;
    });

    it('same-origin deployment configured as its own prefixed base: the exchange carries the nonce', async () => {
        const replace = stubLocation('https://app.example.test/omt/oauth-callback/github?code=c1&state=' + STATE);
        localStorage.setItem('omt_server_url', 'https://app.example.test/omt');
        const app = loadApp();
        app._serverUrl = 'https://app.example.test/omt';
        app._storeOAuthFlowNonce(STATE);
        const nonce = app._readOAuthFlowNonce(STATE);
        expect(nonce).toMatch(/^[0-9a-f]{64}$/);
        // The SPA's key carries the prefix — that is what the page must read.
        expect(sessionStorage.getItem('omt_oauth_flow_nonce:https://app.example.test:' + STATE)).toBeNull();

        const calls = runCallbackPage([{ status: 200, body: { linked: true, provider_id: 'github' } }]);
        await flush();
        await flush();

        expect(calls).toHaveLength(1);
        // The page posts a path on its own origin (the server base is relative).
        expect(calls[0].url).toBe('/omt/api/v1/auth/oauth/exchange');
        expect(calls[0].init.credentials).toBe('same-origin');
        expect(calls[0].body.flow_nonce).toBe(nonce);
        // Redeemed: the entry is consumed and the SPA is told about the link.
        expect(sessionStorage.getItem('omt_oauth_flow_nonce:https://app.example.test/omt:' + STATE)).toBeNull();
        expect(replace).toHaveBeenCalledWith('/omt/?oauth_notice=oauth_linked&settings=linked');
    });

    it('same-origin deployment without a configured server URL still carries the nonce (bare-origin key)', async () => {
        const replace = stubLocation('https://app.example.test/oauth-callback/github?code=c2&state=' + STATE);
        const app = loadApp();
        expect(app._serverUrl).toBe('');
        app._storeOAuthFlowNonce(STATE);
        const nonce = app._readOAuthFlowNonce(STATE);

        const calls = runCallbackPage([{ status: 200, body: { jwt_token: 'jwt-1' } }]);
        await flush();
        await flush();

        expect(calls).toHaveLength(1);
        expect(calls[0].url).toBe('/api/v1/auth/oauth/exchange');
        expect(calls[0].body.flow_nonce).toBe(nonce);
        expect(replace).toHaveBeenCalledWith('/');
    });

    it('a not-linked ticket lands under the key the sign-in page reads (prefixed same-origin config)', async () => {
        const replace = stubLocation('https://app.example.test/omt/oauth-callback/github?code=c3&state=' + STATE);
        localStorage.setItem('omt_server_url', 'https://app.example.test/omt');
        const app = loadApp();
        app._storeOAuthFlowNonce(STATE);
        const nonce = app._readOAuthFlowNonce(STATE);

        const calls = runCallbackPage([{
            status: 403,
            body: { error: 'account not linked', link_ticket: 'TICKET', external_username: 'octocat' },
        }]);
        await flush();
        await flush();

        expect(calls[0].body.flow_nonce).toBe(nonce);
        // The sign-in page claims the ticket with the nonce the exchange presented.
        expect(app._takePendingOAuthLinkTicket()).toMatchObject({
            ticket: 'TICKET',
            external_username: 'octocat',
            flow_nonce: nonce,
        });
        expect(sessionStorage.getItem('omt_oauth_flow_nonce:https://app.example.test/omt:' + STATE)).toBeNull();
        expect(replace).toHaveBeenCalledWith('/omt/?oauth_notice=oauth_not_linked');
    });

    it('a 404 never forwards the authorization code to a configured remote host', async () => {
        stubLocation('https://app.example.test/oauth-callback/github?code=c4&state=' + STATE);
        localStorage.setItem('omt_server_url', 'https://api.example.test/omt');
        const calls = runCallbackPage([{ status: 404, body: null }]);
        await flush();
        await flush();
        expect(calls.map(c => c.url)).toEqual(['/api/v1/auth/oauth/exchange']);
        expect(calls[0].init.credentials).toBe('same-origin');
        expect(localStorage.getItem('omt_jwt_token')).toBeNull();
    });

    it('a non-404 answer from this origin never falls back to the configured base', async () => {
        stubLocation('https://mirror.example.test/oauth-callback/github?code=c5&state=' + STATE);
        localStorage.setItem('omt_server_url', 'https://api.example.test/omt');
        const app = loadApp();
        app._storeOAuthFlowNonce(STATE);

        const calls = runCallbackPage([{ status: 403, body: { error: 'state invalid' } }]);
        await flush();
        await flush();

        expect(calls).toHaveLength(1);
        expect(document.getElementById('callback-card').dataset.state).toBe('error');
    });
});
