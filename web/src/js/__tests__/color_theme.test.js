// @vitest-environment jsdom
import { beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { readFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { OMT_I18N_DICTIONARIES } from '../i18n.js';
import { mountTerminalPalette } from '../terminal_palette.js';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '../../../..') + '/';
const source = readFileSync(root + 'web/src/js/color_theme.js', 'utf8');
const settingsSource = readFileSync(root + 'web/src/js/settings.js', 'utf8');
const sidebarSource = readFileSync(root + 'web/src/js/sidebar.js', 'utf8');
const terminalSource = readFileSync(root + 'web/src/js/terminal.js', 'utf8');
const sessionsSource = readFileSync(root + 'web/src/js/sessions.js', 'utf8');
const storageKey = 'omt_color_theme_v1';
const modes = ['light', 'dark'];
const contrastForegrounds = ['text', 'muted', 'subtle', 'accent'];
const contrastBackgrounds = ['bg', 'surface', 'surface-raised'];

let theme;

function defaults() {
    return {
        light: { temperature: -100, custom: {} },
        dark: { temperature: -100, custom: {} },
    };
}

function configAt(mode, temperature, custom = {}) {
    return {
        light: {
            temperature: mode === 'light' ? temperature : -100,
            custom: mode === 'light' ? custom : {},
        },
        dark: {
            temperature: mode === 'dark' ? temperature : -100,
            custom: mode === 'dark' ? custom : {},
        },
    };
}

function mixHex(a, b, ratio) {
    return '#' + a.slice(1).match(/../g).map((part, index) =>
        Math.round(parseInt(part, 16) * (1 - ratio)
            + parseInt(b.slice(1 + index * 2, 3 + index * 2), 16) * ratio)
            .toString(16).padStart(2, '0')).join('');
}

function luminance(hex) {
    const rgb = hex.slice(1, 7).match(/../g).map(value => parseInt(value, 16) / 255)
        .map(value => value <= .04045 ? value / 12.92 : ((value + .055) / 1.055) ** 2.4);
    return rgb[0] * .2126 + rgb[1] * .7152 + rgb[2] * .0722;
}

function contrast(a, b) {
    const values = [luminance(a), luminance(b)].sort((x, y) => y - x);
    return (values[0] + .05) / (values[1] + .05);
}

function loadTheme() {
    new Function('window', 'document', 'localStorage', 'Event', source)(
        window, document, window.localStorage, window.Event,
    );
    return window.__omtTheme;
}

function makeSettingsApp() {
    const src = `
        return new class {
            constructor() {
                this._isTauri = false;
                this._settingsActive = true;
                this._settingsTab = 'colors';
                this._shellInfo = {};
                this._readFontSettings = () => ({ fontFamily: 'monospace', fontSize: 14 });
                this.escHtml = value => String(value).replace(/[&<>\"]/g, character => ({
                    '&': '&amp;', '<': '&lt;', '>': '&gt;', '\"': '&quot;',
                }[character]));
                this.escAttr = this.escHtml;
                this.t = key => key;
                this.tHtml = this.t;
            }
            ${settingsSource}
            ${sidebarSource}
            ${terminalSource}
        };
    `;
    return new Function(src)();
}

function renderSettings() {
    document.body.innerHTML = '<div id="settingsContent"></div>';
    const app = makeSettingsApp();
    const content = document.getElementById('settingsContent');
    app._renderColorSchemeSettings(content);
    return { app, content };
}

beforeAll(() => {
    window.matchMedia ||= () => ({matches:false, addEventListener() {}});
    window.__omtTerminalPalette = { mountTerminalPalette };
    localStorage.clear();
    theme = loadTheme();
});

beforeEach(() => {
    localStorage.clear();
    document.body.className = '';
    document.body.removeAttribute('data-color-mode');
    document.body.removeAttribute('style');
});

describe('terminal color scheme overrides', () => {
    const makeApp = () => {
        const app = new Function(`return new class {
            ${terminalSource}
            ${settingsSource}
            ${sessionsSource}
        }`)();
        app._serverUrl = 'https://server.example';
        app._userId = 1;
        app.sessions = [
            { id: 'a', device_id: 'first' },
            { id: 'b', device_id: 'first' },
            { id: 'c', device_id: 'second' },
        ];
        app.terminals = Object.fromEntries(app.sessions.map(({ id }) =>
            [id, { term: { options: {} }, el: document.createElement('div') }]));
        app.t = key => key;
        app.tHtml = app.t;
        app.setMsgTone = vi.fn();
        return app;
    };
    const light = { mode: 'light', custom: { background: '#f0f0f0' } };
    const dark = { mode: 'dark', custom: { background: '#101820', blue: '#99ccff' } };

    it('uses session, then device, then global colors on creation and for live terminals', () => {
        const app = makeApp();
        const bg = sid => app.terminals[sid].term.options.theme.background;
        app.applyTerminalTheme();
        const global = bg('c');

        app._saveTerminalColorPreference('device', 'first', light);
        expect(bg('a')).toBe('#f0f0f0');
        expect(bg('b')).toBe('#f0f0f0');
        expect(bg('c')).toBe(global);
        app._saveTerminalColorPreference('session', 'a', dark);
        expect(app._terminalOptions('a').theme).toMatchObject(dark.custom);
        expect(bg('a')).toBe('#101820');
        expect(app.terminals.a.el.style.getPropertyValue('--term-instance-background')).toBe('#101820');
        expect(bg('b')).toBe('#f0f0f0');

        app._saveTerminalColorPreference('session', 'a', null);
        expect(bg('a')).toBe('#f0f0f0');
        app._saveTerminalColorPreference('device', 'first', null);
        expect(bg('a')).toBe(global);
    });

    it('keeps overrides local to the server and account and ignores malformed stored colors', () => {
        const app = makeApp();
        const global = app._terminalOptions('a').theme.background;
        app._saveTerminalColorPreference('device', 'first', light);
        app._saveTerminalColorPreference('session', 'a', dark);
        const reloaded = makeApp();
        expect(reloaded._activeTerminalTheme('a').background).toBe('#101820');
        reloaded._userId = 2;
        expect(reloaded._activeTerminalTheme('a').background).toBe(global);
        reloaded._userId = 1;
        reloaded._serverUrl = 'https://other.example';
        expect(reloaded._activeTerminalTheme('a').background).toBe(global);

        const key = app._terminalColorPreferenceKey('session', 'a');
        localStorage.setItem(key, JSON.stringify({ mode: 'dark', custom: { background: 'var(--not-a-color)' } }));
        expect(app._activeTerminalTheme('a').background).toBe('#f0f0f0');
    });

    it('keeps global ambient transparency for inherited colors and uses a solid backdrop for overrides', () => {
        const app = makeApp();
        localStorage.setItem('omt_terminal_backdrop', 'ambient');
        app._saveTerminalColorPreference('device', 'first', light);
        expect(app._activeTerminalTheme('a').background).toBe('#f0f0f0');
        expect(app._activeTerminalTheme('c').background).toBe('rgba(0, 0, 0, 0)');
        expect(document.body.classList.contains('theme-light')).toBe(false);
    });

    it('previews changes, validates colors before save, and can restore inheritance', () => {
        const app = makeApp();
        app._saveTerminalColorPreference('device', 'first', light);
        const container = document.createElement('div');
        app._renderTerminalColorEditor(container, 'session', 'a');
        const form = container.querySelector('form');
        const mode = form.querySelector('select');
        const custom = form.querySelector('textarea');
        const preview = form.querySelector('.terminal-color-preview');
        const status = form.querySelector('[role="status"]');
        const update = (node, value, type) => {
            node.value = value;
            node.dispatchEvent(new Event(type));
        };
        const submit = () => form.dispatchEvent(new Event('submit', { cancelable: true }));
        expect(mode.value).toBe('inherit');
        expect(preview.style.backgroundColor).toBe('rgb(240, 240, 240)');
        update(mode, 'dark', 'change');
        update(custom, '{"bogus":"#fff"}', 'input');
        submit();
        expect(status.textContent).toBe('terminal_colors_invalid');
        expect(app._readTerminalColorPreference('session', 'a')).toBeNull();

        update(custom, JSON.stringify(dark.custom), 'input');
        expect(preview.style.backgroundColor).toBe('rgb(16, 24, 32)');
        submit();
        expect(status.textContent).toBe('terminal_colors_saved');
        expect(app._readTerminalColorPreference('session', 'a')).toEqual(dark);
        update(mode, 'inherit', 'change');
        submit();
        expect(app._activeTerminalTheme('a').background).toBe('#f0f0f0');
    });

    it('shares named presets across scopes and keeps custom palette copies independent', () => {
        const app = makeApp();
        const builtIn = app._readTerminalColorPresets().find(item => item.id === 'claude-light');
        expect(app._readTerminalColorPresets().map(item => item.name)).toEqual(['claude-light', 'codex-light', 'pi-dark']);
        const copy = app._saveTerminalColorPreset('Work Claude', { ...builtIn, preset: builtIn.id });
        expect(copy.custom.background).toBe(builtIn.custom.background);
        expect(() => app._saveTerminalColorPreset('work claude', dark)).toThrow('terminal_colors_preset_name_used');
        app._saveTerminalColorPreference('global', null, { preset: 'codex-light' });
        app._saveTerminalColorPreference('device', 'first', { preset: 'pi-dark' });
        app._saveTerminalColorPreference('session', 'a', { preset: copy.id });
        expect(app._terminalOptions('a').theme.background).toBe(builtIn.custom.background);
        expect(app._terminalOptions('b').theme.background).toBe('#151824');
        expect(app._terminalOptions('c').theme.background).toBe('#f6f8fc');

        app._saveTerminalColorPreset(copy.name, dark, copy.id);
        expect(app.terminals.a.term.options.theme.background).toBe('#101820');
        expect(makeApp()._readTerminalColorPresets().find(item => item.id === 'claude-light')).toEqual(builtIn);
        app._deleteTerminalColorPreset(copy.id);
        expect(app.terminals.a.term.options.theme.background).toBe('#151824');
        app._saveTerminalColorPreset(copy.name, dark);
        expect(app._readTerminalColorPreference('session', 'a')).toBeNull();
    });

    it('duplicates a built-in preset from the editor and can apply the copy to a session', async () => {
        const app = makeApp();
        app.showPrompt = vi.fn(async () => 'Claude work');
        const container = document.createElement('div');
        app._renderTerminalColorEditor(container, 'session', 'a');
        const mode = container.querySelector('select');
        mode.value = 'preset:claude-light';
        mode.dispatchEvent(new Event('change'));
        expect(container.querySelector('[data-delete-color-preset]').hidden).toBe(true);
        container.querySelector('[data-copy-color-preset]').click();
        await vi.waitFor(() => expect(mode.selectedOptions[0].textContent).toBe('Claude work'));
        container.querySelector('form').dispatchEvent(new Event('submit', { cancelable: true }));
        expect(app._activeTerminalTheme('a').background).toBe('#f8f3e9');
        expect(app._readTerminalColorPresets().map(item => item.name)).toContain('Claude work');
    });

    it('starts a custom preset from the inherited scheme and saves it by name', async () => {
        const app = makeApp();
        app.showPrompt = vi.fn(async () => 'My light terminal');
        const container = document.createElement('div');
        app._saveTerminalColorPreference('global', null, { preset: 'claude-light' });
        app._renderTerminalColorEditor(container, 'device', 'first');
        const mode = container.querySelector('select');
        const create = container.querySelector('[data-save-color-preset]');
        const details = container.querySelector('details');
        expect(mode.value).toBe('inherit');
        expect(create.textContent).toBe('terminal_colors_preset_add');
        create.click();
        expect(mode.value).toBe('light');
        expect(details.open).toBe(false);
        expect(container.querySelector('[data-palette-color="background"]').title).toContain('#F8F3E9');
        expect(JSON.parse(details.querySelector('textarea').value).background).toBe('#f8f3e9');
        create.click();
        await vi.waitFor(() => expect(mode.selectedOptions[0].textContent).toBe('My light terminal'));
        expect(app._readTerminalColorPresets().find(item => item.name === 'My light terminal').custom.background).toBe('#f8f3e9');
    });

    it('adjusts a named scheme visually and applies the draft independently of the preset', () => {
        const app = makeApp();
        app._saveTerminalColorPreference('session', 'a', { preset: 'codex-light' });
        const container = document.createElement('div');
        document.body.appendChild(container);
        try {
            app._renderTerminalColorEditor(container, 'session', 'a');
            const swatch = container.querySelector('[data-palette-color="background"]');
            const preview = container.querySelector('.terminal-color-preview');
            expect(container.querySelectorAll('[data-palette-color]')).toHaveLength(22);
            expect(swatch.title).toContain('#F6F8FC');
            expect(container.querySelector('.terminal-color-custom').open).toBe(false);
            swatch.click();
            const popup = document.querySelector('.terminal-palette-picker');
            const hex = popup.querySelector('.terminal-palette-hex input');
            hex.value = '#343F55';
            hex.dispatchEvent(new Event('input'));
            expect(preview.style.backgroundColor).toBe('rgb(52, 63, 85)');
            expect(swatch.title).toContain('#343F55');
            expect(app._readTerminalColorPreference('session', 'a').preset).toBe('codex-light');
            popup.querySelector('.terminal-palette-done').click();
            expect(document.activeElement).toBe(swatch);
            expect(document.querySelector('.terminal-palette-picker')).toBeNull();
            container.querySelector('form').dispatchEvent(new Event('submit', { cancelable: true }));
            expect(app.terminals.a.term.options.theme.background).toBe('#343f55');
            expect(app._readTerminalColorPresets().find(item => item.id === 'codex-light').custom.background)
                .toBe('#f6f8fc');
        } finally {
            container.remove();
        }
    });

    it('supports selection opacity and keyboard color changes without dropping existing extended ANSI colors', () => {
        const app = makeApp();
        app._saveTerminalColorPreference('session', 'a', {
            mode: 'dark',
            custom: { extendedAnsi: ['#102030'], selectionBackground: '#1a4a3780', brightBlue: '#2980ef' },
        });
        const container = document.createElement('div');
        document.body.appendChild(container);
        try {
            app._renderTerminalColorEditor(container, 'session', 'a');
            container.querySelector('[data-palette-color="selectionBackground"]').click();
            const picker = document.querySelector('.terminal-palette-picker');
            const opacity = picker.querySelector('.terminal-palette-opacity input');
            expect(opacity.value).toBe('128');
            opacity.value = '64';
            opacity.dispatchEvent(new Event('input'));
            expect(picker.querySelector('.terminal-palette-hex input').value).toBe('#1A4A3740');
            picker.querySelector('.terminal-palette-done').click();
            const blue = container.querySelector('[data-palette-color="brightBlue"]');
            blue.click();
            const plane = document.querySelector('.terminal-palette-plane');
            plane.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true, cancelable: true }));
            expect(blue.title).not.toContain('#2980EF');
            plane.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
            container.querySelector('form').dispatchEvent(new Event('submit', { cancelable: true }));
            const { custom } = app._readTerminalColorPreference('session', 'a');
            expect(custom.selectionBackground).toBe('#1a4a3740');
            expect(custom.brightBlue).not.toBe('#2980ef');
            expect(custom.extendedAnsi).toEqual(['#102030']);
        } finally {
            container.remove();
        }
    });

    it('quick-switches from the session submenu and marks the active scheme when reopened', () => {
        const app = makeApp();
        document.body.innerHTML = '<div id="contextMenu"><button aria-expanded="false"></button></div>';
        const trigger = document.querySelector('#contextMenu button');
        app.contextSessionId = 'a';
        app._dataActSessions().click['ctx-session-colors'](trigger);
        const menu = document.getElementById('sessionColorMenu');
        expect(trigger.getAttribute('aria-expanded')).toBe('true');
        expect(menu.querySelector('[aria-checked="true"]').textContent).toBe('Follow device or global scheme');
        [...menu.querySelectorAll('button')].find(item => item.textContent === 'pi-dark').click();
        expect(app.terminals.a.term.options.theme.background).toBe('#151824');
        expect(app._readTerminalColorPreference('session', 'b')).toBeNull();
        expect(document.getElementById('sessionColorMenu')).toBeNull();
        app._showSessionColorMenu(trigger);
        expect(document.querySelector('#sessionColorMenu [aria-checked="true"]').textContent).toBe('pi-dark');
        app._hideSessionColorMenu();
    });
});

describe('omta color theme module', () => {
    it('keeps translucent UI layers out of opaque terminal colors and selection mixing', () => {
        const config = theme.validate(configAt('light', 70, {ui: {bg:'#f008', text:'#1234', accent:'#00f8'}}));
        const result = theme.terminal({}, 'light', config);
        expect(result.background).toBe('#ff0000');
        expect(result.foreground).toBe('#112233');
        expect(result.cursor).toBe('#0000ff');
        expect(result.selectionBackground).toMatch(/^#[0-9a-f]{6}$/);
        expect(theme.palette('light', config).bg).toBe('#ff000088');
    });

    it('coalesces native updates while retaining the latest appearance and skipping duplicates', async () => {
        let finish;
        const invoke = vi.fn().mockImplementationOnce(() => new Promise(resolve => { finish = resolve; }))
            .mockResolvedValue(undefined);
        window.__OMT_SHELL_INVOKE__ = invoke;
        try {
            localStorage.setItem('theme', 'light');
            const isolated = theme;
            isolated.apply();
            isolated.save(configAt('light', -100));
            isolated.save(configAt('light', 100));
            expect(invoke).toHaveBeenCalledTimes(1);
            finish();
            await vi.waitFor(() => expect(invoke).toHaveBeenCalledTimes(2));
            expect(invoke.mock.calls[1]).toEqual(['omtn_set_theme', {
                dark:false, background:'#f7f0dc', foreground:'#29251c', accent:'#167447',
            }]);
            isolated.apply();
            expect(invoke).toHaveBeenCalledTimes(2);
        } finally {
            delete window.__OMT_SHELL_INVOKE__;
            window.__omtTheme = theme;
        }
    });

    it('exposes the public API and defaults both modes to cool -100', () => {
        for (const method of ['validate', 'read', 'save', 'mode', 'palette', 'terminal', 'apply', 'example']) {
            expect(typeof theme[method], method).toBe('function');
        }

        expect(theme.read()).toEqual(defaults());
        localStorage.setItem('theme', 'light');
        expect(theme.mode()).toBe('light');
        theme.apply();
        expect(document.body.dataset.colorMode).toBe('light');
        expect(document.body.classList.contains('theme-light')).toBe(true);

        for (const mode of modes) {
            const cool = theme.palette(mode, configAt(mode, -100));
            const warm = theme.palette(mode, configAt(mode, 100));
            const current = theme.palette(mode, defaults());
            const neutral = theme.palette(mode, configAt(mode, 0));
            expect(current.bg).toBe(cool.bg);
            expect(theme.palette(mode, configAt(mode, 70)).bg).toBe(mixHex(neutral.bg, warm.bg, .70));
        }

        const example = JSON.parse(theme.example());
        expect(example.ui).toEqual(expect.any(Object));
        expect(example.terminal).toEqual(expect.any(Object));
        for (const group of [example.ui, example.terminal]) {
            for (const value of Object.values(group)) expect(value).toMatch(/^#[0-9a-f]{6}$/i);
        }
    });

    it('keeps light and dark temperatures and custom maps independent', () => {
        const config = {
            light: {
                temperature: 100,
                custom: { ui: { accent: '#123456' }, terminal: { blue: '#234567' } },
            },
            dark: {
                temperature: -100,
                custom: { ui: { accent: '#abcdef' }, terminal: { blue: '#fedcba' } },
            },
        };
        theme.save(config);

        expect(theme.read()).toEqual(config);
        expect(theme.palette('light').accent).toBe('#123456');
        expect(theme.palette('dark').accent).toBe('#abcdef');

        theme.save({ ...theme.read(), light: { temperature: 0, custom: {} } });
        expect(theme.read().light.temperature).toBe(0);
        expect(theme.read().dark).toEqual(config.dark);
    });

    it.each(modes)('uses a neutral gray midpoint between cool and warm for %s', mode => {
        const cool = theme.palette(mode, configAt(mode, -100));
        const warm = theme.palette(mode, configAt(mode, 100));
        const midpoint = theme.palette(mode, configAt(mode, 0));

        for (const key of ['bg', 'surface', 'surface-raised', 'text', 'muted', 'subtle']) {
            expect(cool[key], `${mode} cool ${key}`).toMatch(/^#[0-9a-f]{6}$/i);
            expect(warm[key], `${mode} warm ${key}`).toMatch(/^#[0-9a-f]{6}$/i);
            expect(cool[key], `${mode} ${key} has distinct endpoints`).not.toBe(warm[key]);
            const channels = midpoint[key].slice(1).match(/../g);
            expect(new Set(channels).size, `${mode} neutral ${key}`).toBe(1);
        }
    });

    it('maps the active palette into terminal settings and preserves custom ANSI colors', () => {
        const config = {
            light: { temperature: -100, custom: { terminal: { blue: '#112233', brightBlue: '#223344' } } },
            dark: { temperature: 100, custom: { terminal: { blue: '#aabbcc', brightBlue: '#bbccdd' } } },
        };
        const base = { fontSize: 14, cursorBlink: true, unrelated: 'keep' };
        theme.save(config);

        for (const mode of modes) {
            localStorage.setItem('theme', mode);
            const palette = theme.palette(mode);
            const terminal = theme.terminal(base);
            expect(terminal).toMatchObject(base);
            expect(terminal.background).toBe(palette.bg);
            expect(terminal.foreground).toBe(palette.text);
            expect(terminal.cursor).toBe(palette.accent);
            expect(terminal.cursorAccent).toBe(palette.bg);
            expect(terminal.selectionForeground).toBe(palette.text);
            expect(terminal.selectionBackground).toMatch(/^#[0-9a-f]{6}$/i);
            expect(terminal.blue).toBe(config[mode].custom.terminal.blue);
            expect(terminal.brightBlue).toBe(config[mode].custom.terminal.brightBlue);
        }
    });

    it('rejects unknown keys and executable CSS or URLs without replacing valid storage', () => {
        const valid = {
            light: {
                temperature: 100,
                custom: { ui: { text: '#123456' }, terminal: { blue: '#234567' } },
            },
            dark: {
                temperature: -100,
                custom: { ui: { text: '#abcdef' }, terminal: { red: '#fedcba' } },
            },
        };
        theme.save(valid);
        const stored = localStorage.getItem(storageKey);
        const invalid = [
            ['unknown key', { ...valid, light: { ...valid.light, custom: { ui: { ...valid.light.custom.ui, '--omt-bg': '#010203' } } } }],
            ['CSS value', { ...valid, light: { ...valid.light, custom: { ui: { ...valid.light.custom.ui, text: 'var(--omt-text)' } } } }],
            ['URL value', { ...valid, light: { ...valid.light, custom: { ui: { ...valid.light.custom.ui, text: 'url(https://example.test/theme.css)' } } } }],
            ['null custom map', { ...valid, light: { ...valid.light, custom: null } }],
            ['array custom map', { ...valid, light: { ...valid.light, custom: [] } }],
            ['string custom map', { ...valid, light: { ...valid.light, custom: 'colors' } }],
        ];

        for (const [label, value] of invalid) {
            expect(() => theme.validate(value), label).toThrow();
            expect(() => theme.save(value), label).toThrow();
            expect(localStorage.getItem(storageKey), label).toBe(stored);
            expect(theme.read(), label).toEqual(valid);
        }

        localStorage.setItem(storageKey, '{malformed json');
        expect(() => theme.read()).not.toThrow();
        expect(theme.read()).toEqual(defaults());

        localStorage.setItem(storageKey, stored);
        const pasteAndSave = text => theme.save(JSON.parse(text));
        expect(() => pasteAndSave('{"light":}')).toThrow();
        expect(localStorage.getItem(storageKey)).toBe(stored);
        expect(theme.read()).toEqual(valid);
    });

    it('synchronizes storage changes, theme changes and localStorage clearing', () => {
        const changed = vi.fn();
        window.addEventListener('omt-colors-changed', changed);
        try {
            const config = configAt('dark', -100, { ui: { accent: '#abcdef' } });
            localStorage.setItem('theme', 'dark');
            localStorage.setItem(storageKey, JSON.stringify(config));
            window.dispatchEvent(new StorageEvent('storage', { key: storageKey, newValue: JSON.stringify(config) }));
            expect(document.body.dataset.colorMode).toBe('dark');
            expect(document.body.classList.contains('theme-light')).toBe(false);
            expect(document.body.style.getPropertyValue('--omt-accent')).toBe('#abcdef');
            expect(changed).toHaveBeenCalledTimes(1);

            window.dispatchEvent(new StorageEvent('storage', { key: 'unrelated-setting', newValue: '1' }));
            expect(changed).toHaveBeenCalledTimes(1);

            localStorage.setItem('theme', 'light');
            window.dispatchEvent(new StorageEvent('storage', { key: 'theme', oldValue: 'dark', newValue: 'light' }));
            expect(document.body.dataset.colorMode).toBe('light');
            expect(document.body.classList.contains('theme-light')).toBe(true);
            expect(changed).toHaveBeenCalledTimes(2);

            localStorage.clear();
            window.dispatchEvent(new StorageEvent('storage', { key: null, oldValue: null, newValue: null }));
            expect(document.body.dataset.colorMode).toBe('light');
            expect(document.body.style.getPropertyValue('--omt-accent')).toBe(theme.palette('light', defaults()).accent);
            expect(changed).toHaveBeenCalledTimes(3);
        } finally {
            window.removeEventListener('omt-colors-changed', changed);
        }
    });
});

describe('terminal settings color controls', () => {
    it('updates password strength colors across modes without rebuilding the control', () => {
        const app = makeSettingsApp();
        document.body.innerHTML = '<input id="identityPw">' + app._strengthBarHtml();
        const input = document.getElementById('identityPw');
        input.value = 'x';
        app._updateStrengthBar();
        expect(document.getElementById('identityStrLabel').style.color).toBe('var(--omt-danger)');
        expect(document.querySelectorAll('.str-seg')[1].style.background).toBe('var(--omt-border)');
        input.value = 'Example-Long-Password-123!';
        app._updateStrengthBar();
        expect(document.getElementById('identityStrLabel').style.color).toBe('var(--omt-accent)');
        for (const mode of modes) {
            localStorage.setItem('theme', mode);
            theme.apply();
            expect(document.body.style.getPropertyValue('--omt-accent')).toBe(theme.palette(mode).accent);
            expect(document.getElementById('identityStrLabel').style.color).toBe('var(--omt-accent)');
        }
    });
    it('refreshes external mode changes without losing drafts or overwriting another palette', () => {
        localStorage.setItem('theme', 'light');
        const { app, content } = renderSettings();
        const custom = content.querySelector('#settThemeCustom');
        custom.value = '{"terminal":{"blue":"#123456"}}';
        custom.dispatchEvent(new Event('input', { bubbles: true }));
        expect(app._settingsHasUnsavedChanges()).toBe(true);

        const external = theme.read();
        external.dark.temperature = -100;
        theme.save(external);
        localStorage.setItem('theme', 'dark');
        app.applyTheme();
        expect(content.querySelector('#settThemePreference').value).toBe('dark');
        expect(content.querySelector('#settThemeTemperature').value).toBe('-100');
        expect(app._settingsHasUnsavedChanges()).toBe(true);

        localStorage.setItem('theme', 'light');
        app.applyTheme();
        expect(custom.value).toBe('{"terminal":{"blue":"#123456"}}');
        content.querySelector('#settThemeApplyCustom').click();
        expect(theme.read().light.custom.terminal.blue).toBe('#123456');
        expect(theme.read().dark.temperature).toBe(-100);
        expect(app._settingsHasUnsavedChanges()).toBe(false);
    });
    it('switches the active scheme with the select and edits only that scheme', () => {
        const config = {
            light: { temperature: -100, custom: {} },
            dark: { temperature: 100, custom: {} },
        };
        theme.save(config);
        localStorage.setItem('theme', 'light');
        const { content } = renderSettings();
        const preference = content.querySelector('#settThemePreference');
        const temperature = content.querySelector('#settThemeTemperature');

        expect(preference?.tagName).toBe('SELECT');
        expect(preference.value).toBe('light');
        expect(temperature.value).toBe('-100');

        preference.value = 'dark';
        preference.dispatchEvent(new window.Event('change', { bubbles: true }));
        expect(localStorage.getItem('theme')).toBe('dark');
        expect(temperature.value).toBe('100');

        temperature.value = '0';
        temperature.dispatchEvent(new window.Event('input', { bubbles: true }));
        expect(theme.read().light.temperature).toBe(-100);
        expect(theme.read().dark.temperature).toBe(0);
    });

    it('keeps the saved theme when applying null, array or malformed custom JSON', () => {
        const valid = {
            light: { temperature: 70, custom: { terminal: { blue: '#123456' } } },
            dark: { temperature: -100, custom: {} },
        };
        theme.save(valid);
        localStorage.setItem('theme', 'light');
        const { content } = renderSettings();
        const custom = content.querySelector('#settThemeCustom');
        const apply = content.querySelector('#settThemeApplyCustom');
        const stored = localStorage.getItem(storageKey);

        for (const text of ['[]', 'null', '{"ui":}']) {
            custom.value = text;
            custom.dispatchEvent(new window.Event('input', { bubbles: true }));
            apply.click();
            expect(localStorage.getItem(storageKey)).toBe(stored);
            expect(theme.read()).toEqual(valid);
        }
    });

    it('saves valid ANSI overrides and resets only the active scheme', () => {
        const initial = {
            light: { temperature: -100, custom: { terminal: { blue: '#123456' } } },
            dark: { temperature: 100, custom: { terminal: { red: '#abcdef' } } },
        };
        const replacement = { terminal: { blue: '#112233', brightBlue: '#223344' } };
        theme.save(initial);
        localStorage.setItem('theme', 'dark');
        const { content } = renderSettings();
        const custom = content.querySelector('#settThemeCustom');
        const apply = content.querySelector('#settThemeApplyCustom');
        const reset = content.querySelector('#settThemeReset');

        custom.value = JSON.stringify(replacement);
        custom.dispatchEvent(new window.Event('input', { bubbles: true }));
        apply.click();
        expect(theme.read().dark.custom).toEqual(replacement);
        expect(theme.read().light).toEqual(initial.light);

        reset.click();
        expect(theme.read().dark).toEqual({ temperature: -100, custom: {} });
        expect(theme.read().light).toEqual(initial.light);
    });
});

describe('theme exchange and omtn bootstrap colors', () => {
    it('derives semantic surfaces from custom status colors while retaining explicit overrides', () => {
        const config = theme.validate(configAt('dark', 70, {ui: {
            success:'#123', danger:'#456', info:'#789', muted:'#abc', 'danger-border':'#fedcba',
        }}));
        const colors = theme.palette('dark', config);
        expect(colors['success-soft']).toBe('#1122331a');
        expect(colors['success-border']).toBe('#1122334d');
        expect(colors['danger-soft']).toBe('#4455661a');
        expect(colors['danger-border']).toBe('#fedcba');
        expect(colors['info-soft']).toBe('#7788991a');
        expect(colors['muted-bg']).toBe('#aabbcc08');
        expect(colors.accent).toBe('#64e6a2');
    });

    it('round trips full UI colors including transparency and extended ANSI colors', () => {
        const config = defaults();
        config.light.custom = {ui:{accent:'#a23', overlay:'#1234'}, terminal:{extendedAnsi:['#123456','#abcdef']}};
        theme.save(config);
        const exported = JSON.parse(theme.exportColors('light', {blue:'#123456'}));
        expect(exported.ui.overlay).toBe('#11223344');
        expect(exported.ui['accent-glow']).toBe('#aa22331f');
        expect(exported.terminal.blue).toBe('#123456');
        expect(exported.terminal.extendedAnsi).toEqual(['#123456','#abcdef']);
        config.light.custom = exported;
        expect(() => theme.save(config)).not.toThrow();
        const before = localStorage.getItem(storageKey);
        config.light.custom.terminal.extendedAnsi = Array(241).fill('#ffffff');
        expect(() => theme.save(config)).toThrow();
        expect(localStorage.getItem(storageKey)).toBe(before);
    });

    it('shares only validated colors with the loader and respects manual mode at startup', () => {
        const config = defaults();
        config.light.custom = {ui:{bg:'#faf0dd',text:'#221a11',accent:'#765432'}};
        theme.save(config);
        localStorage.setItem('theme', 'light');
        const loader = readFileSync(root + 'crates/omtn-loader.html', 'utf8');
        const source = loader.split('// OMT_STARTUP_COLORS_START')[1].split('// OMT_STARTUP_COLORS_END')[0];
        new Function(source)();
        expect(document.documentElement.style.getPropertyValue('--omt-startup-bg')).toBe('#faf0dd');
        expect(document.documentElement.style.getPropertyValue('--omt-startup-text')).toBe('#221a11');
        const snapshot = JSON.parse(localStorage.getItem('omt_startup_colors_v1'));
        expect(Object.keys(snapshot.light).sort()).toEqual(['accent','bg','text']);
        snapshot.light.bg = 'url(https://example.test/tracker)';
        localStorage.setItem('omt_startup_colors_v1', JSON.stringify(snapshot));
        window.dispatchEvent(new StorageEvent('storage', {key:'omt_startup_colors_v1'}));
        expect(document.documentElement.style.getPropertyValue('--omt-startup-bg')).toBe('#f7f0dc');
    });
});

describe('color theme contrast', () => {
    it('keeps no-script CSS defaults aligned with the authoritative runtime cool palette', () => {
        const css = readFileSync(root + 'web/src/styles.css', 'utf8');
        for (const [mode, selector] of [['dark', ':root'], ['light', 'body.theme-light']]) {
            const block = css.split(selector + ' {')[1].split('}')[0];
            const palette = theme.palette(mode, configAt(mode, -100));
            for (const match of block.matchAll(/--omt-([\w-]+):\s*(#[a-f0-9]+);/g)) {
                expect(palette[match[1]], `${mode}/${match[1]}`).toBe(match[2]);
            }
        }
    });
    it.each(modes)('keeps all preset text colors readable in %s mode', mode => {
        for (const temperature of Array.from({length:201}, (_, index) => index - 100)) {
            const palette = theme.palette(mode, configAt(mode, temperature));
            expect(contrast(palette['border-strong'], palette['surface-raised'])).toBeGreaterThanOrEqual(1.5);
            for (const status of ['success', 'danger', 'warm', 'subtle']) {
                expect(contrast(palette.bg, palette[status]), `${mode}/${temperature}: status badge ${status}`)
                    .toBeGreaterThanOrEqual(4.5);
            }
            for (const foreground of contrastForegrounds) {
                for (const background of contrastBackgrounds) {
                    expect(
                        contrast(palette[foreground], palette[background]),
                        `${mode} ${temperature}: ${foreground}/${background}`,
                    ).toBeGreaterThanOrEqual(4.5);
                }
            }
        }
    });
});

describe('terminal settings color exchange and preview', () => {
    it('defines complete English and Chinese copy for every static theme key', () => {
        const keys = [...new Set([...settingsSource.matchAll(/\bsettings_theme_[a-z0-9_]+\b/g)]
            .map(match => match[0]))]
            .sort();
        const dictionary = Object.assign({}, ...Object.values(OMT_I18N_DICTIONARIES));
        const missing = keys.filter(key => !dictionary[key]);
        const incomplete = keys.flatMap(key => ['en', 'zh']
            .filter(lang => typeof dictionary[key]?.[lang] !== 'string'
                || dictionary[key][lang].trim() === '')
            .map(lang => `${key}.${lang}`));

        expect(missing).toEqual([]);
        expect(incomplete).toEqual([]);
    });

    it('renders a complete mode export and a standalone semantic plus ANSI preview', () => {
        localStorage.setItem('theme', 'light');
        const originalExportColors = theme.exportColors;
        theme.exportColors = vi.fn(mode => JSON.stringify({
            ui: { text: mode === 'light' ? '#123456' : '#654321' },
            terminal: { black: '#010101', brightWhite: '#fefefe' },
        }, null, 2));
        try {
            const { content } = renderSettings();
            const exportArea = content.querySelector('#settThemeExport');
            expect(exportArea).toBeTruthy();
            expect(JSON.parse(exportArea.value)).toEqual({
                ui: { text: '#123456' },
                terminal: { black: '#010101', brightWhite: '#fefefe' },
            });
            expect(content.querySelectorAll('[data-theme-preview]').length).toBe(4);
            expect(content.querySelectorAll('[data-theme-agent]').length).toBe(3);
            expect(content.querySelectorAll('[data-theme-ansi]').length).toBe(16);
            expect(content.querySelector('[data-theme-preview="normal"] [data-theme-preview-text]').textContent)
                .toBe('settings_theme_preview_normal_sample');
            expect(content.querySelector('[data-theme-agent="agent-assistant"] [data-theme-agent-text]').textContent)
                .toBe('settings_theme_preview_agent_assistant_sample');
        } finally {
            if (originalExportColors) theme.exportColors = originalExportColors;
            else delete theme.exportColors;
        }
    });

    it('keeps export edits as a draft until apply and rejects invalid imports safely', () => {
        localStorage.setItem('theme', 'light');
        const original = {
            light: { temperature: 70, custom: { ui: { text: '#123456' } } },
            dark: { temperature: 70, custom: {} },
        };
        theme.save(original);
        const { app, content } = renderSettings();
        const exportArea = content.querySelector('#settThemeExport');
        const apply = content.querySelector('#settThemeExportApply');
        const stored = localStorage.getItem(storageKey);

        exportArea.value = '{"ui":{"text":"#abcdef"},"terminal":{"red":"#fedcba"}}';
        exportArea.dispatchEvent(new window.Event('input', { bubbles: true }));
        expect(localStorage.getItem(storageKey)).toBe(stored);
        expect(app._settingsHasUnsavedChanges()).toBe(true);

        exportArea.value = '{"ui":}';
        exportArea.dispatchEvent(new window.Event('input', { bubbles: true }));
        apply.click();
        expect(localStorage.getItem(storageKey)).toBe(stored);
        expect(theme.read()).toEqual(original);

        exportArea.value = '{"ui":{"text":"#abcdef"}}';
        exportArea.dispatchEvent(new window.Event('input', { bubbles: true }));
        apply.click();
        expect(localStorage.getItem(storageKey)).toBe(stored);
        expect(theme.read()).toEqual(original);
    });

    it('applies a valid complete export to the selected mode and refreshes the preview', () => {
        localStorage.setItem('theme', 'light');
        theme.save({
            light: { temperature: -100, custom: {} },
            dark: { temperature: 100, custom: {} },
        });
        const { content } = renderSettings();
        const normalText = content.querySelector('[data-theme-preview="normal"] [data-theme-preview-text]');
        const errorText = content.querySelector('[data-theme-preview="error"] [data-theme-preview-text]');
        const beforeNormal = normalText.style.color;
        const beforeError = errorText.style.color;
        const exportArea = content.querySelector('#settThemeExport');

        exportArea.value = JSON.stringify({
            ui: { text: '#102030', danger: '#d04050' },
            terminal: { red: '#405060' },
        });
        exportArea.dispatchEvent(new window.Event('input', { bubbles: true }));
        content.querySelector('#settThemeExportApply').click();

        expect(theme.read().light.custom).toEqual({
            ui: { text: '#102030', danger: '#d04050' },
            terminal: { red: '#405060' },
        });
        expect(normalText.style.color).not.toBe(beforeNormal);
        expect(errorText.style.color).not.toBe(beforeError);
        expect(content.querySelector('[data-theme-ansi="red"] [data-theme-ansi-text]').style.color).not.toBe('');
        expect(content.querySelector('#settThemeExport').value).toContain('"ui"');
        expect(content.querySelector('#settThemeCustom').value).toContain('"danger"');
    });
});
