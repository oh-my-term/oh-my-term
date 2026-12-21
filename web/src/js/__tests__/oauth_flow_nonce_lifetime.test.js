// @vitest-environment jsdom
// issue #16 codex r2: the per-flow nonce was dropped after 15 minutes on
// both the initiating SPA (app.js _readOAuthFlowNonce / _sweepOAuthFlowNonces)
// and oauth-callback.html, while omts keeps the OAuth init state for 30
// minutes (main.rs oauth_init_state_store, 1800s). A user who finished the
// provider consent in minute 16..30 reached an exchange that still knew the
// state but had no nonce to present — the sealed state was refused. Both
// ends now keep the entry 35 minutes (>= state TTL + init round-trip) and
// still sweep it afterwards. Runs the REAL callback script and the REAL SPA
// functions; only Date is faked so the page's promise chain stays real.
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { readSource } from './helpers/source.js';
import { createOmtI18n, OMT_I18N_DICTIONARIES } from '../i18n.js';

const page = readSource('oauth-callback.html');
const appSource = readSource('js/app.js');
const utilsSource = readSource('js/utils.js');
const settingsSource = readSource('js/settings.js');
const callbackScript = page.slice(page.lastIndexOf('<script>') + '<script>'.length, page.lastIndexOf('</script>'));

const STATE = '0123456789abcdef'.repeat(4);
const T0 = Date.UTC(2026, 10, 24, 8, 0, 0);
const MINUTE = 60 * 1000;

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

// Runs the real callback script against a scripted link exchange; returns
// the parsed request body.
async function runCallbackLinkExchange() {
    let body = null;
    vi.stubGlobal('fetch', vi.fn(async (url, init) => {
        body = JSON.parse(init.body);
        return { status: 200, ok: true, json: async () => ({ linked: true, provider_id: 'github' }) };
    }));
    document.body.innerHTML = `
        <section class="callback-card" id="callback-card" data-state="loading">
            <div class="card-meta"><span class="callback-label"></span></div>
            <div class="state-mark" id="state-mark"></div>
            <h1 id="title"></h1><p id="message"></p>
        </section>`;
    new Function(callbackScript)();
    await new Promise(resolve => setTimeout(resolve, 0));
    await new Promise(resolve => setTimeout(resolve, 0));
    return body;
}

// A link flow started on the SPA (real store function) under a same-origin
// prefixed deployment; returns the nonce the SPA minted.
function startLinkFlow() {
    stubLocation('https://app.example.test/omt/?settings=linked');
    localStorage.setItem('omt_server_url', 'https://app.example.test/omt');
    const app = loadApp();
    app._storeOAuthFlowNonce(STATE);
    const nonce = app._readOAuthFlowNonce(STATE);
    expect(nonce).toMatch(/^[0-9a-f]{64}$/);
    return { app, nonce };
}

describe('per-flow nonce outlives the OAuth init state window (issue #16 codex r2)', () => {
    beforeEach(() => {
        localStorage.clear();
        sessionStorage.clear();
        vi.useFakeTimers({ toFake: ['Date'], now: T0 });
    });

    afterEach(() => {
        vi.useRealTimers();
        vi.unstubAllGlobals();
    });

    it('a link finishing 20 minutes after the start is still sealed (callback page + SPA)', async () => {
        const { app, nonce } = startLinkFlow();
        vi.setSystemTime(T0 + 20 * MINUTE);

        // The initiating page's own read (in-shell exchange path).
        expect(app._readOAuthFlowNonce(STATE)).toBe(nonce);
        // The standalone callback page's exchange for the same flow.
        stubLocation('https://app.example.test/omt/oauth-callback/github?code=c1&state=' + STATE);
        const body = await runCallbackLinkExchange();
        expect(body.flow_nonce).toBe(nonce);
        expect(body.state).toBe(STATE);
    });

    it('the entry is still bounded: gone at 36 minutes on both ends', async () => {
        const { app, nonce } = startLinkFlow();
        vi.setSystemTime(T0 + 36 * MINUTE);

        expect(app._readOAuthFlowNonce(STATE)).toBe('');
        app._sweepOAuthFlowNonces();
        expect(sessionStorage.getItem('omt_oauth_flow_nonce:https://app.example.test/omt:' + STATE)).toBeNull();

        // Re-seed what the sweep removed to probe the page's own bound.
        sessionStorage.setItem('omt_oauth_flow_nonce:https://app.example.test/omt:' + STATE,
            JSON.stringify({ nonce, saved_at: T0 }));
        stubLocation('https://app.example.test/omt/oauth-callback/github?code=c2&state=' + STATE);
        const body = await runCallbackLinkExchange();
        expect(body).not.toHaveProperty('flow_nonce');
    });
});
