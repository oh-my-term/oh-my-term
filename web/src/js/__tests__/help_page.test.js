import { describe, it, expect, vi, beforeEach } from 'vitest';
import { readSource } from './helpers/source.js';
import { JSDOM } from 'jsdom';
import { OMT_ERROR_CODES, resolveError } from '../error_codes.js';

const bodyHtml = readSource('body.html');
const helpSource = readSource('js/help.js');

function buildApp({ lang = 'en', light = false } = {}) {
    window.__omtErrorCodes = OMT_ERROR_CODES;
    window.__omtErrorLookup = { resolveError };
    let currentLang = lang;
    if (light) document.body.classList.add('theme-light');
    const src = `class App {
      constructor(setLangRef, getLangRef) {
        this._i18n = {
          getLanguage: getLangRef,
          setLanguage: setLangRef,
        };
        this.t = (k) => ({
          help: getLangRef() === 'zh' ? '帮助' : 'Help',
          back: getLangRef() === 'zh' ? '返回' : 'Back',
          search: getLangRef() === 'zh' ? '搜索' : 'Search',
          help_no_matches: getLangRef() === 'zh' ? '自定义无匹配' : 'No matching error codes',
          help_official_docs: getLangRef() === 'zh' ? '官网文档' : 'Full docs',
        }[k] || k);
        this.tHtml = (k) => this.escHtml(this.t(k));
        this.escHtml = (s) => String(s).replace(/[&<>"]/g, c => ({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;'}[c]));
        this.escAttr = (s) => String(s ?? '').replace(/[&<>"']/g, c => ({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c]));
        this._applyI18n = vi.fn();
        this._themePref = null;
        this._setThemePref = vi.fn((pref) => { this._themePref = pref; });
        this.applyTheme = vi.fn(() => {
          document.body.classList.toggle('theme-light', this._themePref === 'light');
        });
      }
      ${helpSource}
    }
    return new App(setLang, getLang);`;
    return new Function('vi', 'setLang', 'getLang', src)(
        vi,
        (next) => { currentLang = next; },
        () => currentLang,
    );
}

describe('Help page wiring', () => {
    beforeEach(() => {
        const dom = new JSDOM('<!doctype html><body><div id="mainArea"></div><div id="settingsView" style="display:none"></div><div id="helpView" style="display:none"><div id="helpContent"></div></div></body>');
        globalThis.window = dom.window;
        globalThis.document = dom.window.document;
    });

    it('adds Help to the gear dropdown and defines the rewritten helpView shell', () => {
        expect(bodyHtml).toContain('data-act="open-help"');
        expect(bodyHtml).toContain('id="helpView"');
        expect(bodyHtml).toContain('id="helpLangToggle"');
        expect(bodyHtml).toContain('id="helpThemeToggle"');
        expect(bodyHtml).toContain('id="helpContent"');
        expect(bodyHtml).toContain('data-help-tab="guide"');
        expect(bodyHtml).toContain('data-help-tab="errors"');
        expect(bodyHtml).not.toContain('data-help-tab="glossary"');
    });

    it('places Help directly above Logout in the gear dropdown', () => {
        const helpIdx = bodyHtml.lastIndexOf('data-act="open-help"');
        const logoutIdx = bodyHtml.indexOf('data-act="logout"');
        expect(helpIdx).toBeGreaterThan(-1);
        expect(logoutIdx).toBeGreaterThan(-1);
        expect(helpIdx).toBeLessThan(logoutIdx);
        const between = bodyHtml.slice(helpIdx, logoutIdx);
        expect(between).not.toContain('menu-section-label');
        expect(between).not.toContain('<div class="menu-section">');
    });

    it('exposes a Help entry on the sign-in view (signed-out users need Getting Started most)', () => {
        const loginIdx = bodyHtml.indexOf('id="loginView"');
        expect(loginIdx).toBeGreaterThan(-1);
        const loginSection = bodyHtml.slice(loginIdx, bodyHtml.indexOf('<!-- Terminal View'));
        expect(loginSection).toContain('data-act="open-help"');
        expect(loginSection).toContain('login-utility-btn');
    });

    it('keeps the Help entry in the RUNTIME login template (showLogin re-renders loginView)', () => {
        const appSource = readSource('js/app.js');
        const fnStart = appSource.indexOf('_renderLoginForm() {');
        expect(fnStart).toBeGreaterThan(-1);
        const fnBody = appSource.slice(fnStart, appSource.indexOf('`;', fnStart));
        expect(fnBody).toContain('login-utility-actions');
        expect(fnBody).toContain('data-act="open-help"');
    });
});

describe('Rewritten Help view: guide, error codes, topbar toggles, and external links', () => {
    beforeEach(() => {
        const dom = new JSDOM('<!doctype html><body><div id="mainArea"></div><div id="settingsView" style="display:none"></div><div id="helpView" style="display:none"><div id="helpContent"></div></div></body>');
        globalThis.window = dom.window;
        globalThis.document = dom.window.document;
    });

    it('renders guide sections with direct-mode punch-only nodes, self-host guidance, and ohmyterm.com doc links', () => {
        const app = buildApp({ lang: 'zh' });
        app.openHelp();
        expect(document.getElementById('helpView').style.display).toBe('flex');

        const sections = [...document.querySelectorAll('[data-help-section]')]
            .map((el) => el.getAttribute('data-help-section'));
        expect(sections).toEqual(['getting-started', 'features', 'concepts', 'docs']);

        const gsText = document.querySelector('[data-help-section="getting-started"]').textContent;
        expect(gsText).toContain('无账号直连');
        expect(gsText).toContain('txt://stun.ohmyterm.com');
        expect(gsText).not.toContain('public.ohmyterm.cn');
        expect(gsText).not.toContain('public-us.ohmyterm.com');
        expect(gsText).toContain('不提供账号登录');
        expect(gsText).toContain('自建 omts');
        expect(gsText).not.toContain('试用地址');
        expect(gsText).not.toContain('不活跃账号会定期清理');

        const extLinks = [...document.querySelectorAll('#helpView a[data-help-ext]')]
            .map((a) => a.getAttribute('href'));
        expect(extLinks).toContain('https://ohmyterm.com/docs.html');
        expect(extLinks).toContain('https://ohmyterm.com/docs/omts.html#deploy');
        expect(extLinks).toContain('https://ohmyterm.com/docs/omtn.html#omtn-split');
        expect(extLinks).toContain('https://ohmyterm.com/docs/omtc.html');
        expect(extLinks).toContain('https://ohmyterm.com/docs/admin.html');
    });

    it('switches to Error codes tab, filters by code/category, and handles unknown OMT-XXXX codes', () => {
        const app = buildApp({ lang: 'en' });
        app.openHelp();
        document.getElementById('helpJumpErrorsBtn').click();

        const errorSections = [...document.querySelectorAll('[data-help-section]')]
            .map((el) => el.getAttribute('data-help-section'));
        expect(errorSections).toEqual(['error-codes']);
        expect(document.getElementById('helpContent').textContent).toContain('OMT-A101');
        expect(document.getElementById('helpContent').textContent).toContain('Sign-in failed');

        // Narrow by category chip
        document.querySelector('[data-help-cat="X"]').click();
        const serverRows = [...document.querySelectorAll('[data-error-code]')]
            .map((el) => el.getAttribute('data-error-code'));
        expect(serverRows).toContain('OMT-X101');
        expect(serverRows).not.toContain('OMT-A101');

        // Reset category and search a specific code
        document.querySelector('[data-help-cat="all"]').click();
        const search = document.getElementById('helpSearch');
        search.value = 'OMT-A101';
        search.dispatchEvent(new window.Event('input', { bubbles: true }));
        const matched = [...document.querySelectorAll('[data-error-code]')]
            .map((el) => el.getAttribute('data-error-code'));
        expect(matched).toEqual(['OMT-A101']);

        // Unknown well-formed code still returns generic refresh/update advice
        search.value = 'OMT-Z999';
        search.dispatchEvent(new window.Event('input', { bubbles: true }));
        const unknownText = document.getElementById('helpContent').textContent;
        expect(unknownText).toContain('OMT-Z999');
        expect(unknownText.toLowerCase()).toContain('update');

        // Unmatched free-text shows i18n empty message
        search.value = 'zzzz-no-match';
        search.dispatchEvent(new window.Event('input', { bubbles: true }));
        expect(document.getElementById('helpContent').textContent).toContain('No matching error codes');
    });

    it('provides single-button language and color-theme toggles showing the opposite mode', () => {
        const app = buildApp({ lang: 'zh', light: false });
        app.openHelp();

        const langBtn = document.getElementById('helpLangToggle');
        const themeBtn = document.getElementById('helpThemeToggle');
        expect(langBtn.textContent).toBe('EN');
        expect(themeBtn.textContent).toContain('浅色');

        app._helpToggleLanguage();
        expect(langBtn.textContent).toBe('中文');
        expect(themeBtn.textContent).toContain('Light');
        expect(document.getElementById('helpContent').textContent).toContain('Direct mode (no account)');
        expect(document.getElementById('helpContent').textContent).toContain('Self-host omts');

        app._helpToggleTheme();
        expect(document.body.classList.contains('theme-light')).toBe(true);
        expect(themeBtn.textContent).toContain('Dark');

        app._helpToggleLanguage();
        expect(langBtn.textContent).toBe('EN');
        expect(themeBtn.textContent).toContain('深色');
    });

    it('routes external doc links through shellBridge.openExternalUrl when present', () => {
        const openExternalUrl = vi.fn();
        window.__omtShellBridge = { openExternalUrl };
        const app = buildApp({ lang: 'en' });
        app.openHelp();

        const link = document.querySelector('#helpView a[data-help-ext]');
        const ev = new window.MouseEvent('click', { bubbles: true, cancelable: true });
        link.dispatchEvent(ev);
        expect(ev.defaultPrevented).toBe(true);
        expect(openExternalUrl).toHaveBeenCalledWith(window, undefined, { url: link.href });
    });

    it('RE-PARENTS the shipped helpView out of terminalView so Help works signed-out', () => {
        const dom = new JSDOM(`<!doctype html><body>
            <div id="mainArea"></div>
            <div id="terminalView" style="display:none">
                <div id="helpView" style="display:none"><div id="helpContent"></div></div>
            </div></body>`);
        globalThis.window = dom.window;
        globalThis.document = dom.window.document;
        const app = buildApp({ lang: 'en' });
        expect(document.getElementById('helpView').parentElement.id).toBe('terminalView');
        app.openHelp();
        const helpView = document.getElementById('helpView');
        expect(helpView.parentElement).toBe(document.body);
        expect(helpView.style.display).toBe('flex');
        expect(helpView.style.position).toBe('fixed');
        expect(helpView.style.inset).toBe('0px');
        app.closeHelp();
        expect(document.getElementById('helpView').style.display).toBe('none');
    });
});
