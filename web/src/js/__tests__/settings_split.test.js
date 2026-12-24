// @vitest-environment jsdom
import { describe, it, expect, beforeEach, vi } from 'vitest';
import { readSource } from './helpers/source.js';
import { JSDOM } from 'jsdom';

const settingsSource = readSource('js/settings.js');
const terminalSource = readSource('js/terminal.js');
const stylesSource = readSource('styles.css');
const bodyHtml = readSource('body.html');

function makeDom() {
    document.body.innerHTML = '<div id="settingsContent"></div>';
    const app = new Function(`
        return new class {
            constructor() {
                this._isTauri = false;
                this._settingsActive = true;
                this._settingsTab = null;
                this._shellInfo = { mobile_shell: true, contract_version: 4 };
                this._readFontSettings = () => ({ fontFamily: 'monospace', fontSize: 14 });
                this.escHtml = value => String(value).replace(/[&<>"]/g, character => ({
                    '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;',
                }[character]));
                this.escAttr = this.escHtml;
                this.t = key => key;
                this.tHtml = this.t;
            }
            ${settingsSource}
            ${terminalSource}
        };
    `)();
    app._omtaUpdateBridge = () => async () => ({
        update_enabled: true, manifest_url: 'https://u/x.json', allow_http: false,
    });
    app._setOmtaUpdateStatus = () => {};
    app._applyOmtaUpdateConfig = () => {};
    app._loadOmtaUpdateSettings = () => {};
    return { window, app };
}

beforeEach(() => {
    localStorage.clear();
});

describe('settings page split (terminal / soft keyboard / color scheme)', () => {
    it('terminal page keeps fonts and drops the theme + soft-keyboard blocks', () => {
        const { app } = makeDom();
        const el = document.getElementById('settingsContent');
        app._renderTerminalSettings(el);
        expect(el.querySelector('#termFontFamily')).toBeTruthy();
        expect(el.querySelector('#settThemeSettings')).toBeFalsy();
        expect(el.querySelector('#setSoftKbAuto')).toBeFalsy();
    });

    it('color scheme page owns the theme controls and the unsaved-changes guard', () => {
        const { window, app } = makeDom();
        app._settingsTab = 'colors';
        const el = window.document.getElementById('settingsContent');
        app._renderColorSchemeSettings(el);
        expect(el.querySelector('#settThemeSettings')).toBeTruthy();
        expect(el.querySelector('#settThemePreference')).toBeTruthy();
        expect(el.querySelector('#terminalColorMode-global option[value="preset:pi-dark"]')).toBeTruthy();
        const custom = el.querySelector('#settThemeCustom');
        custom.value = '{"terminal":{"blue":"#123456"}}';
        custom.dispatchEvent(new Event('input', { bubbles: true }));
        expect(app._settingsHasUnsavedChanges()).toBe(true);
    });

    it('soft keyboard page renders the switch on mobile shells, hint elsewhere', () => {
        const { app } = makeDom();
        const el = document.getElementById('settingsContent');
        app._renderSoftKbSettings(el);
        expect(el.querySelector('#setSoftKbAuto')).toBeTruthy();
        expect(el.querySelector('.st-switch')).toBeTruthy();
        expect(el.textContent).toContain('settings_soft_kb_auto_desc');

        app._shellInfo = { mobile_shell: false };
        app._renderSoftKbSettings(el);
        expect(el.querySelector('#setSoftKbAuto')).toBeFalsy();
        expect(el.textContent).toContain('settings_softkb_desktop_hint');
    });

    it('settings nav registers both new tabs (desktop and mobile lists)', () => {
        expect(bodyHtml).toContain('data-arg-tab="softkb"');
        expect(bodyHtml).toContain('data-arg-tab="colors"');
        expect((bodyHtml.match(/data-arg-tab="softkb"/g) || []).length).toBe(2);
        expect((bodyHtml.match(/data-arg-tab="colors"/g) || []).length).toBe(2);
    });
});

describe('omta startup auto-check auto-save', () => {
    it('flipping the checkbox persists immediately, without the Save button', async () => {
        const { app } = makeDom();
        const el = document.getElementById('settingsContent');
        app._renderInstallSettings(el);
        const box = el.querySelector('#settOmtaAutoCheck');
        expect(box).toBeTruthy();
        expect(localStorage.getItem('omt_omta_auto_check_enabled')).toBe(null);
        box.checked = true;
        box.dispatchEvent(new Event('change', { bubbles: true }));
        expect(localStorage.getItem('omt_omta_auto_check_enabled')).toBe('1');
        box.checked = false;
        box.dispatchEvent(new Event('change', { bubbles: true }));
        expect(localStorage.getItem('omt_omta_auto_check_enabled')).toBe('0');
    });
});

describe('omta startup auto-check default (daily startup check ON by default)', () => {
    it('absent preference renders the toggle as ON; explicit 0 renders OFF', () => {
        const { app } = makeDom();
        delete app._applyOmtaUpdateConfig; // restore the real implementation
        const el = document.getElementById('settingsContent');
        app._renderInstallSettings(el);
        expect(el.querySelector('#settOmtaAutoCheck')).toBeTruthy();
        app._applyOmtaUpdateConfig({
            update_enabled: true, manifest_url: 'https://u/x.json', allow_http: false,
        });
        expect(el.querySelector('#settOmtaAutoCheck').checked).toBe(true);
        localStorage.setItem('omt_omta_auto_check_enabled', '0');
        app._applyOmtaUpdateConfig({
            update_enabled: true, manifest_url: 'https://u/x.json', allow_http: false,
        });
        expect(el.querySelector('#settOmtaAutoCheck').checked).toBe(false);
        localStorage.setItem('omt_omta_auto_check_enabled', '1');
        app._applyOmtaUpdateConfig({
            update_enabled: true, manifest_url: 'https://u/x.json', allow_http: false,
        });
        expect(el.querySelector('#settOmtaAutoCheck').checked).toBe(true);
    });

    it('renders OFF when localStorage reads throw (matches the conservative startup policy)', () => {
        const { app } = makeDom();
        delete app._applyOmtaUpdateConfig;
        const el = document.getElementById('settingsContent');
        app._renderInstallSettings(el);
        const spy = vi.spyOn(Storage.prototype, 'getItem')
            .mockImplementation(() => { throw new Error('storage denied'); });
        try {
            app._applyOmtaUpdateConfig({
                update_enabled: true, manifest_url: 'https://u/x.json', allow_http: false,
            });
            expect(el.querySelector('#settOmtaAutoCheck').checked).toBe(false);
        } finally {
            spy.mockRestore();
        }
    });
});

describe('batch style anchors', () => {
    it('conn-dot refuses to shrink inside the flex header row', () => {
        const rule = stylesSource.match(/\.conn-dot \{[^}]+\}/);
        expect(rule).toBeTruthy();
        expect(rule[0]).toMatch(/flex:\s*0 0 auto/);
    });

    it('styled dropdown + switch ship both theme modes', () => {
        for (const cls of ['.omt-dd-btn', '.omt-dd-menu', '.st-switch']) {
            expect(stylesSource).toContain(cls);
        }
        expect(stylesSource).toContain('body.theme-light .omt-dd-btn');
        expect(stylesSource).toContain('body.theme-light .st-switch span');
    });
});
