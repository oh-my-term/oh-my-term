// @vitest-environment jsdom
import { describe, it, expect, beforeEach, vi } from 'vitest';
import { readSource } from './helpers/source.js';
import { createOmtI18n, OMT_I18N_DICTIONARIES } from '../i18n.js';

const appSource = readSource('js/app.js');
const utilsSource = readSource('js/utils.js');
// app.js calls this.t() but t()/tHtml() are defined in settings.js (one
// class-level definition) — the harness class must carry them too.
const settingsSource = readSource('js/settings.js');
const stylesSource = readSource('styles.css');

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

function setupDom(url) {
    document.body.innerHTML = `
        <div id="terminalView" style="display:flex"></div>
        <div id="settingsView" style="display:none"></div>
        <div id="loginView" style="display:none"></div>
        <div id="softKeyboard" style="display:none"></div>
    `;
    window.history.replaceState(null, '', url);
}

describe('OAuth notice modal on browser login', () => {
    beforeEach(() => {
        localStorage.clear();
        setupDom('/');
    });

    it('showLogin opens a blocking modal for github_not_linked and clears the URL marker', async () => {
        setupDom('/?oauth_notice=github_not_linked&settings=linked');
        const replaceSpy = vi.spyOn(window.history, 'replaceState');
        const app = loadApp();
        app._fetchProviders = vi.fn();

        app.showLogin();

        expect(document.getElementById('oauthNoticeModal')).toBeTruthy();
        expect(document.getElementById('oauthNoticePrimary')).toBeTruthy();
        expect(document.getElementById('oauthNoticeDismiss')).toBeTruthy();
        expect(document.querySelector('.oauth-notice-summary')?.textContent).toBe(
            'Direct GitHub sign-in works only after GitHub is linked from Linked Accounts.',
        );
        expect(document.querySelector('.oauth-notice-steps')).toBeTruthy();
        expect(document.getElementById('oauthNoticeModal').textContent).toContain('Sign in');
        expect(document.getElementById('oauthNoticeModal').textContent).toContain('Linked Accounts');
        expect(document.getElementById('oauthNoticeModal').textContent).toContain('GitHub');
        expect(window.location.search).toBe('');
        expect(replaceSpy).toHaveBeenCalled();
    });

    it('unknown oauth_notice values are ignored', async () => {
        setupDom('/?oauth_notice=unexpected&settings=linked');
        const app = loadApp();
        app._fetchProviders = vi.fn();

        app.showLogin();

        expect(document.getElementById('oauthNoticeModal')).toBeNull();
        expect(window.location.search).toBe('');
    });

    it('uses theme-aware classes for the github-not-linked summary and steps', () => {
        expect(appSource).toContain('class="modal-content oauth-notice-modal"');
        expect(appSource).toContain('class="oauth-notice-summary"');
        expect(appSource).toContain('class="oauth-notice-steps"');
        expect(stylesSource).toContain('.oauth-notice-summary');
        expect(stylesSource).toContain('.oauth-notice-steps');
        expect(stylesSource).toContain('body.theme-light .oauth-notice-summary');
        expect(stylesSource).toContain('body.theme-light .oauth-notice-steps');
    });
});
