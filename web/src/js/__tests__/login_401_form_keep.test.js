// omtn#1 bug 1-a: a stray 401 arriving while the login form is already on
// screen must NOT re-render it — the innerHTML rebuild wipes whatever the
// user is typing (the race was already documented at _fetchProviders).
// Behavioural test on the real app source (Harness pattern), pinning:
//   - form live  → api() 401 keeps the DOM untouched
//   - form absent → api() 401 still calls showLogin() (session-expiry kick)

// @vitest-environment jsdom
import { describe, it, expect, beforeEach } from 'vitest';
import { readSource } from './helpers/source.js';

const appSource = readSource('js/app.js');

function loadApp() {
    globalThis.StallDetector = class {
        constructor() {}
    };
    // Stubs come AFTER the real source: a class body allows duplicate
    // method names (the later definition wins) but only ONE constructor,
    // so app.js's constructor must stay the only one and the counters use
    // class fields.
    const src = `
        class Harness {
            showLoginCalls = 0;
            renderCalls = 0;
            ${appSource}
            _fetch(path, opts) { return Promise.resolve(this._nextRes); }
            showLogin() { this.showLoginCalls++; this._renderLoginForm(); }
            _renderLoginForm() {
                this.renderCalls++;
                const container = document.getElementById('loginView');
                if (container) {
                    container.innerHTML = '<input id="loginUsername" type="text"><input id="loginPassword" type="password">';
                }
            }
            _clearVerifiedAccountContext() {}
            _hideStartupLoading() {}
            _updateSoftKeyboardVisibility() {}
            _consumeLoginUrlStateAndShowOauthNotice() { return Promise.resolve(); }
            _fetchProviders() { return Promise.resolve(); }
        }
        return new Harness();
    `;
    return new Function(src)();
}

function setupLoginDom(visible) {
    document.body.innerHTML = `
        <div id="loginView" style="display:${visible ? 'flex' : 'none'}">
            ${visible ? '<input id="loginUsername" type="text"><input id="loginPassword" type="password">' : ''}
        </div>
        <div id="terminalView" style="display:none"></div>
    `;
}

describe('api() 401 while the login form is live (omtn#1 bug 1-a)', () => {
    let app;
    beforeEach(() => {
        app = loadApp();
    });

    it('keeps the rendered form and the user input when the form is already live', async () => {
        setupLoginDom(true);
        document.getElementById('loginUsername').value = 'user-mid-typing';
        app._nextRes = { status: 401, ok: false, text: () => Promise.resolve('') };
        await app.api('GET', '/api/v1/anything');
        expect(app.showLoginCalls).toBe(0);
        expect(app.renderCalls).toBe(0);
        expect(document.getElementById('loginUsername').value).toBe('user-mid-typing');
    });

    it('still kicks to the login view when the form is NOT live (session expiry)', async () => {
        setupLoginDom(false);
        app._nextRes = { status: 401, ok: false, text: () => Promise.resolve('') };
        await app.api('GET', '/api/v1/anything');
        expect(app.showLoginCalls).toBe(1);
        expect(app.renderCalls).toBe(1);
        expect(document.getElementById('loginUsername')).toBeTruthy();
    });

    it('a visible-but-empty login view (edge boot state) still renders the form', async () => {
        // display:flex but no form nodes yet — the suppress check requires
        // BOTH visibility and a live form, so this must still showLogin().
        document.body.innerHTML = '<div id="loginView" style="display:flex"></div>';
        app._nextRes = { status: 401, ok: false, text: () => Promise.resolve('') };
        await app.api('GET', '/api/v1/anything');
        expect(app.showLoginCalls).toBe(1);
    });
});
