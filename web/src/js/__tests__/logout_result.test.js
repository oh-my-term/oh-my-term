// @vitest-environment jsdom
// issue #16 B1-04: omts answers 403 and keeps the session when a logout
// carried the session cookie from an Origin it does not recognise. The page
// used to ignore the response and show the login screen over a session that
// was still signed in. The notice must also be one the user can actually
// see from the logout menu (a toast on the body), and the state checks use
// the page's real notice method and a timer that really ticks.
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { readSource } from './helpers/source.js';
import { createOmtI18n, OMT_I18N_DICTIONARIES } from '../i18n.js';

const appSource = readSource('js/app.js');
const settingsSource = readSource('js/settings.js');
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
            ${settingsSource}
            ${utilsSource}
        }
        return new Harness();
    `;
    return new Function(src)();
}

/** A signed-in page: the page skeleton of a session, with spies on what a logout tears down. */
function signedIn(app) {
    app._usesNativeJwtAuth = () => false;
    app.disconnectTerminal = vi.fn();
    app.showLogin = vi.fn();
    app._clearVerifiedAccountContext = vi.fn();
    app.refreshTimer = setInterval(vi.fn(), 1000);
    // B4-05 put a keep/clear choice in front of the request; these cases only
    // pin the result handling, so answer it (keeping data preserves the old
    // no-local-changes behavior).
    app._confirmLogoutChoice = async () => 'keep';
    return app;
}

function expectNothingTornDown(app) {
    expect(app.disconnectTerminal).not.toHaveBeenCalled();
    expect(app.showLogin).not.toHaveBeenCalled();
    expect(app._clearVerifiedAccountContext).not.toHaveBeenCalled();
    expect(app.refreshTimer).toBeTruthy();
}

/** The notice the page puts on the body, as text; null when there is none. */
function noticeOnScreen() {
    const toasts = [...document.querySelectorAll('body > .omt-toast')];
    return toasts.length ? toasts.map((el) => el.textContent).join('\n') : null;
}

describe('logout result (issue #16 B1-04)', () => {
    beforeEach(() => {
        vi.useFakeTimers();
        localStorage.clear();
        sessionStorage.clear();
        document.body.innerHTML = '';
    });
    afterEach(() => {
        vi.useRealTimers();
    });

    it('a refused logout (403) tears nothing down and shows, on screen, that the session is still valid', async () => {
        const app = signedIn(loadApp());
        app._fetch = vi.fn(async () => ({ ok: false, status: 403 }));

        await app.doLogout();

        expect(app._fetch).toHaveBeenCalledWith('/auth/logout', { method: 'POST' });
        expectNothingTornDown(app);
        const text = noticeOnScreen();
        expect(text).toBe(app._logoutUnconfirmedText('logout_unconfirmed', 403));
        expect(text).toContain('HTTP 403');
        expect(text).toContain('Sign out everywhere');
        // The notice stays long enough to be read.
        vi.advanceTimersByTime(14000);
        expect(noticeOnScreen()).toBe(text);
        vi.advanceTimersByTime(1000);
        expect(noticeOnScreen()).toBeNull();
    });

    it('the page keeps working behind a refused logout: its refresh timer still ticks', async () => {
        const app = signedIn(loadApp());
        const tick = vi.fn();
        app.refreshTimer = setInterval(tick, 1000);
        app._fetch = vi.fn(async () => ({ ok: false, status: 403 }));

        await app.doLogout();
        vi.advanceTimersByTime(3000);

        expect(tick).toHaveBeenCalledTimes(3);
    });

    it('clears this server’s OAuth flow state when local data is kept', async () => {
        const app = signedIn(loadApp());
        app._serverUrl = 'https://login.example.test/omt';
        app._jwtToken = 'old OAuth token';
        app._fetch = vi.fn(async () => ({ ok: true, status: 200 }));
        const ownKeys = [
            'omt_oauth_jwt_token',
            app._oauthLinkTicketKey(app._serverUrl),
            app._oauthFlowNonceKey('pending-1'),
            app._oauthFlowNonceKey('pending-2'),
        ];
        const otherKey = 'omt_oauth_flow_nonce:https://login.example.test/other:pending';
        for (const key of [...ownKeys, otherKey]) sessionStorage.setItem(key, 'value');

        await app.doLogout();

        expect(app._jwtToken).toBeNull();
        for (const key of ownKeys) expect(sessionStorage.getItem(key)).toBeNull();
        expect(sessionStorage.getItem(otherKey)).toBe('value');
    });

    it('any other refused status is reported the same way', async () => {
        const app = signedIn(loadApp());
        app._fetch = vi.fn(async () => ({ ok: false, status: 502 }));

        await app.doLogout();

        expectNothingTornDown(app);
        expect(noticeOnScreen()).toContain('HTTP 502');
    });

    it('a request that does not reach the server is reported too, and resolves', async () => {
        const app = signedIn(loadApp());
        app._fetch = vi.fn(async () => {
            throw new TypeError('Failed to fetch');
        });

        await expect(app.doLogout()).resolves.toBeUndefined();

        expectNothingTornDown(app);
        expect(noticeOnScreen()).toBe(app._logoutUnconfirmedText('logout_unreached'));
    });

    it('a shell page gets advice that matches how it authenticates', async () => {
        const app = signedIn(loadApp());
        app._usesNativeJwtAuth = () => true;
        app._fetch = vi.fn(async () => ({ ok: false, status: 403 }));

        await app.doLogout();

        expectNothingTornDown(app);
        const text = noticeOnScreen();
        expect(text).toBe(app._logoutUnconfirmedText('logout_unconfirmed', 403));
        expect(text).toContain('Sign out everywhere');
        expect(text).not.toContain('cookies');
    });

    it('an accepted logout tears the interface down after the server answered, and stops the timer', async () => {
        const app = signedIn(loadApp());
        const tick = vi.fn();
        app.refreshTimer = setInterval(tick, 1000);
        app._fetch = vi.fn(async () => ({ ok: true, status: 200 }));

        await app.doLogout();
        vi.advanceTimersByTime(3000);

        expect(noticeOnScreen()).toBeNull();
        expect(app.disconnectTerminal).toHaveBeenCalledTimes(1);
        expect(app.showLogin).toHaveBeenCalledTimes(1);
        expect(app.refreshTimer).toBeNull();
        expect(tick).not.toHaveBeenCalled();
        expect(app._fetch.mock.invocationCallOrder[0])
            .toBeLessThan(app.disconnectTerminal.mock.invocationCallOrder[0]);
    });

    it('a second click while the first request is in flight sends nothing and changes nothing', async () => {
        const app = signedIn(loadApp());
        let answer;
        app._fetch = vi.fn(() => new Promise((resolve) => { answer = resolve; }));

        const first = app.doLogout();
        const second = app.doLogout();
        // B4-05 resolves the keep/clear choice before the request; let that
        // microtask settle so the first call is the one holding the request.
        await vi.advanceTimersByTimeAsync(0);

        // Asserted before either request is answered, so that a page without
        // the guard fails here with "sent twice" instead of waiting forever.
        expect(app._fetch).toHaveBeenCalledTimes(1);
        await second;
        expectNothingTornDown(app);

        answer({ ok: true, status: 200 });
        await first;
        expect(app.showLogin).toHaveBeenCalledTimes(1);
        // The guard is released: a later logout goes through again.
        const later = app.doLogout();
        await vi.advanceTimersByTimeAsync(0);
        answer({ ok: true, status: 200 });
        await later;
        expect(app._fetch).toHaveBeenCalledTimes(2);
        expect(app.showLogin).toHaveBeenCalledTimes(2);
    });

    it('the wording exists in both languages', () => {
        for (const lang of ['en', 'zh']) {
            const i18n = createOmtI18n(OMT_I18N_DICTIONARIES, {
                storage: null,
                navigator: { language: lang },
            });
            i18n.setLanguage(lang);
            for (const key of ['logout_unconfirmed', 'logout_unreached', 'logout_advice', 'logout_advice_native']) {
                expect(i18n.t(key, { status: 403 }), `${lang}:${key}`).not.toBe(key);
            }
            expect(i18n.t('logout_unconfirmed', { status: 403 })).toContain('403');
            expect(i18n.t('logout_advice')).toContain(lang === 'zh' ? '退出所有设备' : 'Sign out everywhere');
        }
    });
});
