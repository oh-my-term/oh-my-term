// @vitest-environment jsdom
import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import { readSource } from './helpers/source.js';
import * as shellBridgeModule from '../shell_bridge.js';
import { createOmtI18n, OMT_I18N_DICTIONARIES } from '../i18n.js';

// B4-01 (issue #16 audit): the login page showed whatever text the URL
// fragment carried in #message= / #code= / #oauth_error=, inside the real
// login card. On the public web that fragment is just part of a link anyone
// can send. Inside a shell it is omtn's own OAuth return and must still show.

const appSource = readSource('js/app.js');
const settingsSource = readSource('js/settings.js');
const utilsSource = readSource('js/utils.js');

const MARKER = 'B4-LEAK-MARKER';
const FIXED_NOTICE_KEY = 'oauth_return_untrusted';

// Boots the real TerminalApp constructor with the real shell bridge exposed
// on window (the assembled page does the same), after pointing the document
// at `url`. `shell: true` advertises an omtn shell the way the host does.
function boot(url, { shell = false } = {}) {
    globalThis.StallDetector = class {
        constructor() {}
    };
    window.__omtI18n = { createOmtI18n, OMT_I18N_DICTIONARIES };
    window.__omtShellBridge = { ...shellBridgeModule };
    if (shell) {
        window.__OMT_SHELL__ = { contract_version: 5, desktop_shell: true, local_assets: true };
    }
    document.body.innerHTML = `
        <div id="loginView" style="display:flex"><div id="loginError" style="display:none"></div></div>
    `;
    window.history.replaceState(null, '', url);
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

async function loginErrorText(app) {
    await app._consumeLoginUrlStateAndShowOauthNotice();
    const el = document.getElementById('loginError');
    return { text: el.textContent, shown: el.style.display === 'block' };
}

describe('login page trusts OAuth error text from the URL only inside a shell (B4-01)', () => {
    beforeEach(() => {
        localStorage.clear();
    });

    afterEach(() => {
        delete window.__OMT_SHELL__;
        delete window.__omtShellBridge;
        delete window.__omtI18n;
    });

    const BROWSER_FRAGMENTS = [
        `#message=${MARKER}`,
        `#message=Session%20expired.%20Sign%20in%20at%20https%3A%2F%2Fevil.example%2F&code=x`,
        `#code=${MARKER}`,
        `#oauth_error=${MARKER}`,
        `#oauth_error=access_denied&message=${MARKER}`,
        // No length bound and no bidi stripping either: 6000 chars with a
        // right-to-left override, exactly what the audit rendered.
        `#message=${'\u202e'.repeat(50)}${MARKER.repeat(300)}`,
    ];

    it.each(BROWSER_FRAGMENTS.map((f, i) => [i, f]))('browser mode, fragment #%i: the text never reaches the login card', async (_i, fragment) => {
        const app = boot('/' + fragment);
        expect(app._hasTauriHost).toBe(false);

        const { text, shown } = await loginErrorText(app);

        expect(text).not.toContain(MARKER);
        expect(text).not.toContain('\u202e');
        expect(shown).toBe(true);
        expect(text).toBe(app.t(FIXED_NOTICE_KEY));
        // The fragment is still stripped from the address bar.
        expect(window.location.hash).toBe('');
    });

    it('browser mode: the fixed notice is a translated sentence, not the raw key', async () => {
        const app = boot(`#message=${MARKER}`);
        const { text } = await loginErrorText(app);
        expect(text).not.toBe(FIXED_NOTICE_KEY);
        expect(text.length).toBeGreaterThan(10);
    });

    it('shell mode still shows the error omts / omtn wrote into the fragment (desktop)', async () => {
        const app = boot('/#code=github_not_linked&message=GitHub+account+not+linked', { shell: true });
        expect(app._hasTauriHost).toBe(true);

        const { text } = await loginErrorText(app);

        expect(text).toBe('GitHub account not linked');
    });

    it('shell mode still shows the provider error the native intercept wrote (oauth_error + message)', async () => {
        const app = boot('/#oauth_error=access_denied&message=User+denied+access', { shell: true });

        const { text } = await loginErrorText(app);

        expect(text).toBe('User denied access');
    });

    it('an OAuth failure raised by this page (not from the URL) keeps its own message in browser mode', async () => {
        const app = boot('/');
        app._pendingOauthError = 'oauth_error_dingtalk_code';
        app._pendingOauthErrorFromUrl = false;

        const { text } = await loginErrorText(app);

        expect(text).toBe('oauth_error_dingtalk_code');
    });

    it('the URL-sourced flag is one-shot: a later in-page error is not replaced by the fixed notice', async () => {
        const app = boot(`#message=${MARKER}`);
        await loginErrorText(app);
        app._pendingOauthError = 'second attempt failed';
        app._pendingOauthErrorFromUrl = false;

        const { text } = await loginErrorText(app);

        expect(text).toBe('second attempt failed');
    });

    it('the fixed notice ships in every language of the central dictionary', () => {
        const entries = Object.values(OMT_I18N_DICTIONARIES)
            .map(group => group && group[FIXED_NOTICE_KEY])
            .filter(Boolean);
        expect(entries).toHaveLength(1);
        expect(entries[0].en).toMatch(/could not be verified/);
        expect(entries[0].zh).toMatch(/无法验证/);
    });
});
