// Settings → Session: per-OS global new-session defaults, STRICTLY local.
// Renders the three OS groups from the stored session_defaults document and
// saves through the local-only path (_saveSessionDefaults — no network).

import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { readSource } from './helpers/source.js';
import { JSDOM } from 'jsdom';

const bodyHtml = readSource('body.html');
const settingsSource = readSource('js/settings.js');
const sessionsSource = readSource('js/sessions.js');

function extractMethod(src, signature) {
    const start = src.indexOf(signature);
    expect(start, signature).toBeGreaterThan(-1);
    const brace = src.indexOf('{', start);
    let depth = 0;
    for (let i = brace; i < src.length; i++) {
        if (src[i] === '{') depth++;
        if (src[i] === '}') depth--;
        if (depth === 0) return src.slice(start, i + 1);
    }
    throw new Error('method not closed: ' + signature);
}

const EMPTY = { cmd: '', args: '', cwd: '' };

function makeApp() {
    const dom = new JSDOM(
        '<!doctype html><div id="settingsNav"></div><div id="settingsMobileMenu"></div><span id="settingsMobileCurrent"></div><div id="settingsContent"></div>',
        { url: 'https://example.com' },
    );
    globalThis.window = dom.window;
    globalThis.document = dom.window.document;
    globalThis.localStorage = dom.window.localStorage;
    localStorage.clear();
    const src = `
      class SettingsApp {
        constructor() {
          this._isTauri = false;
          this.t = (key) => key;
          this.tHtml = this.t;
          this.escHtml = (s) => String(s).replace(/[&<>"]/g, c => ({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;'}[c]));
          this.escAttr = this.escHtml;
          this._prefSyncTimers = {};
          this.api = vi.fn(async () => ({ ok: true }));
        }
        ${settingsSource}
        ${extractMethod(sessionsSource, '_normalizeSessionDefaults(raw) {')}
        ${extractMethod(sessionsSource, '_sessionDefaultsDoc() {')}
        ${extractMethod(sessionsSource, '_saveSessionDefaults(doc) {')}
      }
      return new SettingsApp();
    `;
    return new Function('vi', src)(vi);
}

const FIELDS = [
    ['Linux', 'linux'], ['Macos', 'macos'], ['Windows', 'windows'],
];

function readGroups() {
    const out = {};
    for (const [key, lower] of FIELDS) {
        out[lower] = {
            cmd: document.getElementById(`settSession${key}Cmd`).value,
            args: document.getElementById(`settSession${key}Args`).value,
            cwd: document.getElementById(`settSession${key}Cwd`).value,
        };
    }
    return out;
}

describe('Settings Session tab (per-OS new-session defaults, local-only)', () => {
    beforeEach(() => {
        vi.useFakeTimers();
        delete globalThis.window;
        delete globalThis.document;
        delete globalThis.localStorage;
    });

    afterEach(() => {
        vi.useRealTimers();
    });

    it('adds Session to desktop and mobile Settings navigation', () => {
        expect(bodyHtml).toMatch(/data-tab="session"/);
        expect(bodyHtml).toContain('data-act="settings-tab" data-arg-tab="session"');
    });

    it('routes settingsTab(session) to _renderSessionSettings', () => {
        const app = makeApp();
        app._renderSessionSettings = vi.fn();
        app.settingsTab('session');
        expect(app._renderSessionSettings).toHaveBeenCalled();
    });

    it('renders one group per OS from the stored document', () => {
        const app = makeApp();
        localStorage.setItem('terminalSessionDefaults', JSON.stringify({
            linux: { cmd: 'bash', args: '-l', cwd: '/srv' },
            macos: { cmd: 'zsh', args: '', cwd: '/Users/me' },
            windows: { cmd: 'pwsh', args: '', cwd: '' },
        }));
        app._renderSessionSettings(document.getElementById('settingsContent'));
        expect(readGroups()).toEqual({
            linux: { cmd: 'bash', args: '-l', cwd: '/srv' },
            macos: { cmd: 'zsh', args: '', cwd: '/Users/me' },
            windows: { cmd: 'pwsh', args: '', cwd: '' },
        });
    });

    it('saves all three groups strictly locally (no network)', async () => {
        const app = makeApp();
        app._renderSessionSettings(document.getElementById('settingsContent'));
        document.getElementById('settSessionLinuxCmd').value = ' bash ';
        document.getElementById('settSessionMacosCwd').value = '/Users/me';
        document.getElementById('settSessionWindowsCmd').value = 'pwsh';
        const table = app._dataActSettings().click;
        expect(table['session-defaults-save']).toBeTypeOf('function');
        table['session-defaults-save']();
        expect(JSON.parse(localStorage.getItem('terminalSessionDefaults'))).toEqual({
            linux: { cmd: 'bash', args: '', cwd: '' },
            macos: { cmd: '', args: '', cwd: '/Users/me' },
            windows: { cmd: 'pwsh', args: '', cwd: '' },
        });
        await vi.advanceTimersByTimeAsync(2000);
        // LOCAL-ONLY: no user_prefs traffic may fire for this document.
        expect(app.api).not.toHaveBeenCalled();
    });

    it('tracks unsaved edits for the leave confirmation', () => {
        const app = makeApp();
        const el = document.getElementById('settingsContent');
        app._renderSessionSettings(el);
        app._settingsTab = 'session';
        expect(app._settingsHasUnsavedChanges()).toBe(false);
        document.getElementById('settSessionMacosCmd').value = 'zsh';
        expect(app._settingsHasUnsavedChanges()).toBe(true);
    });
});
