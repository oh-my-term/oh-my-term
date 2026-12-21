import { describe, it, expect, beforeEach, vi } from 'vitest';
import { readSource } from './helpers/source.js';
import { JSDOM } from 'jsdom';

const bodyHtml = readSource('body.html');
const settingsSource = readSource('js/settings.js');

function makeApp() {
    const dom = new JSDOM(
        '<!doctype html><div id="settingsNav"></div><div id="settingsMobileMenu"></div><span id="settingsMobileCurrent"></span><div id="settingsContent"></div>',
        { url: 'https://example.com' },
    );
    globalThis.window = dom.window;
    globalThis.document = dom.window.document;
    globalThis.localStorage = dom.window.localStorage;
    const src = `
      class SettingsApp {
        constructor() {
          this._isTauri = false;
          this._settingsTab = 'language';
          this._applyI18n = vi.fn();
          this.t = (key) => ({ language: 'Language', english: 'English', chinese: '中文' }[key] || key);
          this.tHtml = this.t;
          this.escHtml = (s) => String(s).replace(/[&<>"]/g, c => ({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;'}[c]));
          this.escAttr = this.escHtml;
        }
        ${settingsSource}
      }
      return new SettingsApp();
    `;
    return new Function('vi', src)(vi);
}

describe('Settings Language entry', () => {
    beforeEach(() => {
        delete globalThis.window;
        delete globalThis.document;
        delete globalThis.localStorage;
    });

    it('adds Language to desktop and mobile Settings navigation', () => {
        expect(bodyHtml).toMatch(/data-tab="language"/);
        expect(bodyHtml).toContain('data-act="settings-tab" data-arg-tab="language"');
        expect(bodyHtml).toContain('Language');
    });

    it('routes settingsTab(language) to _renderLanguageSettings', () => {
        const app = makeApp();
        app._renderLanguageSettings = vi.fn();
        app.settingsTab('language');
        expect(app._renderLanguageSettings).toHaveBeenCalled();
    });

    it('persists selected language and refreshes i18n bindings', () => {
        const app = makeApp();
        const el = document.getElementById('settingsContent');
        app._renderLanguageSettings(el);
        el.querySelector('input[value="zh"]').dispatchEvent(new window.Event('change', { bubbles: true }));
        expect(localStorage.getItem('omt_lang')).toBe('zh');
        expect(app._applyI18n).toHaveBeenCalled();
    });
});
