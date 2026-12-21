import { describe, it, expect, beforeEach, vi } from 'vitest';
import { readSource } from './helpers/source.js';
import { JSDOM } from 'jsdom';
import { OMT_I18N_DICTIONARIES } from '../i18n.js';

const panelSource = readSource('js/agent_panel.js');
const e2eSource = readSource('js/e2e.js');
const trustSource = readSource('js/trust.js');
const utilsSource = readSource('js/utils.js');
const sessionsSource = readSource('js/sessions.js');
const shortcutsSource = readSource('js/shortcuts.js');
const bodyHtml = readSource('body.html');

function makeDom(extraHtml = '') {
    const dom = new JSDOM(
        '<!doctype html>'
        + '<div id="terminalView" style="display:block"></div>'
        + '<div id="mainArea" style="display:flex"></div>'
        + '<div id="terminal" style="display:block"></div>'
        + '<div id="terminalPlaceholder" style="display:none"></div>'
        + '<div id="filesView" style="display:none"></div>'
        + '<div id="loginView" style="display:none"></div>'
        + '<div id="loadingView" style="display:none"></div>'
        + '<div id="helpView" style="display:none"></div>'
        + '<div id="softKeyboard" style="display:none"></div>'
        + '<div id="settingsView" style="display:none"></div>'
        + '<div id="settingsContent"></div>'
        + '<div id="agentView" style="display:none"></div>'
        + '<button id="viewTabTerminal"></button><button id="viewTabFiles"></button>'
        + '<button id="viewTabAgent" style="display:none"></button>'
        + '<div id="agentSessionList"></div>'
        + '<button id="agentSendBtn"></button><button id="agentStopBtn" hidden></button>'
        + '<input id="agentInput" />'
        + extraHtml,
        { url: 'https://example.com' },
    );
    globalThis.window = dom.window;
    globalThis.document = dom.window.document;
    globalThis.localStorage = dom.window.localStorage;
    return dom;
}

describe('TOFU + onboarding i18n coverage', () => {
    const dictEntries = Object.values(OMT_I18N_DICTIONARIES)[0];

    it('ships zh translations for every tofu_modal_* and trust_ob_* key', () => {
        const tofuKeys = Object.keys(dictEntries).filter((k) => k.startsWith('tofu_modal_'));
        const obKeys = Object.keys(dictEntries).filter((k) => k.startsWith('trust_ob_'));
        expect(tofuKeys.length).toBeGreaterThanOrEqual(20);
        expect(obKeys.length).toBeGreaterThanOrEqual(11);
        for (const key of [...tofuKeys, ...obKeys]) {
            const entry = dictEntries[key];
            expect(entry.en, key).toBeTruthy();
            expect(entry.zh, key).toBeTruthy();
        }
    });

    it('_showTofuModal renders through the translator instead of hardcoded copy', () => {
        for (const gone of [
            'Private / incognito browsing detected',
            'How do you want to proceed?',
            'Find the bootstrap commit',
            'No previous key — first-time enrollment',
            'Code from omtc (over E2E)',
            "I accept that skipping verification means",
        ]) {
            expect(e2eSource, gone).not.toContain(gone);
        }
        expect(e2eSource).toContain("this.t(model.bootstrap ? 'tofu_modal_title_bootstrap' : 'tofu_modal_title_rotation')");
    });

    it('onboarding dialog copy is keyed (trust_ob_*) with a module fallback', () => {
        expect(trustSource).toContain("omtModuleTHtml");
        expect(trustSource).not.toContain('Code is served by:');
        expect(trustSource).not.toContain('What each can do if compromised:');
    });
});

describe('agent experimental master switch', () => {
    function makeApp() {
        makeDom();
        globalThis.__omtI18n = { omtModuleT: (inst, key) => inst.t(key) };
        const app = new Function(`
          class App {
            constructor() {
              this.t = (key, vars) => key;
              this.tHtml = this.t;
              this.isMobile = false;
            }
            ${panelSource}
          }
          return new App();
        `)();
        return app;
    }

    it('is disabled by default and hides the header entry', () => {
        const app = makeApp();
        expect(app._agentEnabled()).toBe(false);
        app._updateAgentEntryVisibility();
        expect(document.getElementById('viewTabAgent').style.display).toBe('none');
    });

    it('persisting "1" shows the entry, removing hides it again', () => {
        const app = makeApp();
        app._setAgentEnabled(true);
        expect(localStorage.getItem('omt_agent_enabled')).toBe('1');
        expect(document.getElementById('viewTabAgent').style.display).toBe('');
        app._setAgentEnabled(false);
        expect(localStorage.getItem('omt_agent_enabled')).toBe(null);
        expect(document.getElementById('viewTabAgent').style.display).toBe('none');
    });

    it('the settings page renders the immediate-effect toggle', () => {
        const app = makeApp();
        const host = document.createElement('div');
        // Minimal stubs for the settings render path.
        app._agentProfiles = () => [];
        app._agentSettingsRenderProfilePicker = () => {};
        app._agentLoadProfileForm = () => {};
        app._agentRenderModels = () => {};
        app._agentUpdateStatus = () => {};
        app._agentRefreshKeyState = () => {};
        app.openSettingsTab = () => {};
        app._agentRenderAgentSettingsInto(host);
        const box = host.querySelector('#agentEnableToggle');
        expect(box).not.toBeNull();
        expect(box.checked).toBe(false);
        box.checked = true;
        box.dispatchEvent(new window.Event('change'));
        expect(localStorage.getItem('omt_agent_enabled')).toBe('1');
    });
});

describe('agent composer send/stop slot', () => {
    it('running hides Send and shows Stop on desktop', () => {
        makeDom();
        const app = new Function(`
          class App {
            constructor() { this._agentState = { running: false }; this.isMobile = false; this.t = (key, vars) => key; }
            _agentCurrentHarness() { return { _steerQueue: [] }; }
            _agentSetQueueStatus() {}
            _agentUpdateStatus() {}
            ${panelSource}
          }
          return new App();
        `)();
        const send = document.getElementById('agentSendBtn');
        const stop = document.getElementById('agentStopBtn');
        app._agentSetRunning(true);
        expect(send.hidden).toBe(true);
        expect(stop.hidden).toBe(false);
        app._agentSetRunning(false);
        expect(send.hidden).toBe(false);
        expect(stop.hidden).toBe(true);
    });

    it('mobile keeps Send visible mid-run for steering', () => {
        makeDom();
        const app = new Function(`
          class App {
            constructor() { this._agentState = { running: false }; this.isMobile = true; this.t = (key, vars) => key; }
            _agentCurrentHarness() { return { _steerQueue: [] }; }
            _agentSetQueueStatus() {}
            _agentUpdateStatus() {}
            ${panelSource}
          }
          return new App();
        `)();
        const send = document.getElementById('agentSendBtn');
        app._agentSetRunning(true);
        expect(send.hidden).toBe(false);
    });
});

describe('agent chat list pin (no favorite)', () => {
    it('renders a pin button with pinned state, and no favorite control', () => {
        expect(panelSource).not.toContain('agent_favorite_chat');
        expect(panelSource).toMatch(/is-pinned/);
        expect(panelSource).toMatch(/aria-pressed.*meta\.pinned/s);
    });

    it('favorite translation keys are gone from the dictionary', () => {
        const entries = Object.values(OMT_I18N_DICTIONARIES)[0];
        expect(entries.agent_favorite_chat).toBeUndefined();
        expect(entries.agent_unfavorite_chat).toBeUndefined();
        // The previously missing scroll-bottom key now exists.
        expect(entries.agent_scroll_bottom.zh).toBeTruthy();
    });
});

describe('session list filters (done/pending)', () => {
    function makeSessionsApp() {
        makeDom();
        globalThis.__omtI18n = { omtModuleT: (inst, key) => inst.t(key) };
        return new Function(`
          class App {
            constructor() { this.sessions = []; this.terminals = {}; this.t = (key, vars) => key; }
            ${sessionsSource}
          }
          return new App();
        `)();
    }

    it('done filter keeps only completed-unread sessions', () => {
        const app = makeSessionsApp();
        app.sessions = [
            { id: 'a', activity_active: false, activity_completed_unread: true },
            { id: 'b', activity_active: true },
            { id: 'c', activity_active: false, activity_completed_unread: false },
        ];
        app._sessionListFilter = 'done';
        expect(app._filteredSessionsForRender().map((s) => s.id)).toEqual(['a']);
    });

    it('pending filter keeps flagged sessions and composes with attached-only', () => {
        const app = makeSessionsApp();
        app.sessions = [
            { id: 'a', pending: true },
            { id: 'b', pending: false },
            { id: 'c', pending: true },
        ];
        app.terminals = { c: { ws: { readyState: 1 } } };
        app._sessionListFilter = 'pending';
        app._showAttachedOnlySessions = true;
        expect(app._filteredSessionsForRender().map((s) => s.id)).toEqual(['c']);
    });

    it('toggling the same filter clears it', () => {
        const app = makeSessionsApp();
        app._sessionListFilter = null;
        app.renderSessionList = () => {};
        app.toggleSessionListFilter('pending');
        expect(app._sessionListFilter).toBe('pending');
        app.toggleSessionListFilter('pending');
        expect(app._sessionListFilter).toBe(null);
    });

    it('body wires both filter buttons with data-act handlers', () => {
        expect(bodyHtml).toMatch(/id="doneOnlyBtn"[^>]*data-act="toggle-done-only"/);
        expect(bodyHtml).toMatch(/id="pendingOnlyBtn"[^>]*data-act="toggle-pending-only"/);
    });
});

describe('quick new-session-on-device (context menu)', () => {
    function makeApp(overrides = {}) {
        makeDom();
        const app = new Function(`
          class App {
            constructor() { this.sessions = [{ id: 'sid-1', device_id: 'dev-1' }]; this.t = (key, vars) => key; this.tHtml = this.t; }
            ${sessionsSource}
          }
          return new App();
        `)();
        app.hideContextMenu = () => {};
        app.fetchClients = vi.fn(async () => {});
        app._preferredNewSessionConnectionValue = () => overrides.preferred ?? 'dev-1:key-1';
        app._newSessionConnectionValue = () => 'dev-1:key-1';
        app._newSessionOsKind = () => overrides.os ?? 'linux';
        app.clients = [{ device_id: 'dev-1', client_key: 'key-1', client_os: 'linux' }];
        app.api = vi.fn(async () => ({ id: 'new-1' }));
        app.connectTerminal = vi.fn();
        app.fetchSessions = vi.fn(async () => {});
        app.showMessage = vi.fn();
        app._rememberNewSessionDevice = vi.fn();
        return app;
    }

    it('creates a session on the same device; the resolved command rides the local intent', async () => {
        const app = makeApp();
        await app.createSessionOnDeviceOf('sid-1');
        // Audit #2: the HTTP create carries routing/display fields only.
        expect(app.api).toHaveBeenCalledWith('POST', '/api/v1/terminal/sessions',
            expect.objectContaining({ device_id: 'dev-1', client_key: 'key-1' }));
        expect(app.api.mock.calls[0][2].cmd).toBeUndefined();
        // Audit #1: the resolved command lives in the local intent record.
        expect(app._peekLocalCreate('new-1').cmd).toBe('bash');
        expect(app.connectTerminal).toHaveBeenCalledWith('new-1');
    });

    it('resolves the platform default (cmd.exe for windows) into the intent record', async () => {
        const app = makeApp({ os: 'windows' });
        await app.createSessionOnDeviceOf('sid-1');
        expect(app.api.mock.calls[0][2].cmd).toBeUndefined();
        expect(app._peekLocalCreate('new-1').cmd).toBe('cmd.exe');
    });

    it('surfaces an error when the device is not reachable in the client list', async () => {
        const app = makeApp({ preferred: '' });
        await app.createSessionOnDeviceOf('sid-1');
        expect(app.api).not.toHaveBeenCalled();
        expect(app.showMessage).toHaveBeenCalled();
    });

    it('context menu includes the quick-create item after the pending toggle', () => {
        expect(sessionsSource).toMatch(/ctx-toggle-pending[\s\S]{0,220}ctx-new-session-same-device/);
    });
});

describe('shortcuts system', () => {
    function makeApp(extra = {}) {
        makeDom();
        const app = new Function(`
          class App {
            constructor() {
              this.t = (key, vars) => key;
              this.tHtml = this.t;
              this.terminals = {};
              this.currentSessionId = null;
              this.isMobile = false;
              this._shellInfo = ${JSON.stringify(extra.shellInfo ?? {})};
            }
            ${shortcutsSource}
          }
          return new App();
        `)();
        return app;
    }

    it('exposes the documented defaults', () => {
        const app = makeApp();
        expect(app._shortcutDefaults()).toEqual({
            toggle_inputbox: 'Ctrl+Alt+I',
            switch_terminal: 'Ctrl+Alt+T',
            switch_files: 'Ctrl+Alt+F',
            new_session: 'Ctrl+Alt+N',
            copy: 'Ctrl+Shift+C',
            paste: 'Ctrl+Shift+V',
        });
    });

    it('parses and matches combinations with exact modifiers', () => {
        const app = makeApp();
        const ev = { ctrlKey: true, altKey: true, shiftKey: false, metaKey: false, key: 'i' };
        expect(app._shortcutEventMatches(ev, 'Ctrl+Alt+I')).toBe(true);
        expect(app._shortcutEventMatches({ ...ev, key: 'I' }, 'Ctrl+Alt+I')).toBe(true);
        expect(app._shortcutEventMatches({ ...ev, shiftKey: true }, 'Ctrl+Alt+I')).toBe(false);
        expect(app._shortcutEventMatches(ev, 'Ctrl+Alt+O')).toBe(false);
        expect(app._shortcutParseable('Ctrl')).toBe(false);
        expect(app._shortcutParseable('Ctrl+Alt+F1')).toBe(false);
    });

    it('stores overrides and clears them back to defaults', () => {
        const app = makeApp();
        app._shortcutSetBinding('copy', 'Ctrl+Shift+X');
        expect(app._shortcutBindings().copy).toBe('Ctrl+Shift+X');
        app._shortcutSetBinding('copy', '');
        expect(app._shortcutBindings().copy).toBe('Ctrl+Shift+C');
        expect(localStorage.getItem('omt_shortcuts')).toBe(null);
    });

    it('copy works from the xterm helper textarea but not a normal input', () => {
        const app = makeApp();
        const xtermArea = document.createElement('textarea');
        xtermArea.className = 'xterm-helper-textarea';
        const ev = { target: xtermArea };
        expect(app._shortcutTargetEditable(ev, 'copy')).toBe(false);
        const plain = document.createElement('input');
        expect(app._shortcutTargetEditable({ target: plain }, 'copy')).toBe(true);
        expect(app._shortcutTargetEditable({ target: plain }, 'switch_terminal')).toBe(true);
        expect(app._shortcutTargetEditable({ target: plain }, 'toggle_inputbox')).toBe(false);
    });

    it('switch_files declines when the files tab is disabled', () => {
        makeDom();
        const app = new Function(`
          class App {
            constructor() { this.t = (key, vars) => key; }
            ${shortcutsSource}
          }
          return new App();
        `)();
        const tab = document.getElementById('viewTabFiles');
        tab.disabled = true;
        expect(app._shortcutRunAction('switch_files')).toBe(false);
        tab.disabled = false;
        app.switchView = vi.fn();
        expect(app._shortcutRunAction('switch_files')).toBe(true);
        expect(app.switchView).toHaveBeenCalledWith('files');
    });

    it('settings page renders a row per action and the global section', () => {
        const app = makeApp({ shellInfo: { global_shortcut: true } });
        app._hostInvoke = vi.fn(async () => {});
        const host = document.createElement('div');
        app._renderShortcutsSettings(host);
        const rows = host.querySelectorAll('.shortcut-row');
        expect(rows.length).toBe(7); // 6 in-app + 1 global
        expect(host.textContent).toContain('Ctrl+Alt+I');
        const globalBtn = host.querySelector('[data-shortcut-global]');
        expect(globalBtn.disabled).toBe(false);
    });

    it('hides the global hotkey control when the shell cannot register one', () => {
        const app = makeApp({ shellInfo: {} });
        const host = document.createElement('div');
        app._renderShortcutsSettings(host);
        expect(host.querySelector('[data-shortcut-global]').disabled).toBe(true);
    });

    it('recording a new binding stores it and updates the row', () => {
        const app = makeApp({ shellInfo: { global_shortcut: false } });
        const host = document.createElement('div');
        app._renderShortcutsSettings(host);
        document.body.appendChild(host);
        const btn = host.querySelector('[data-action-id="copy"]');
        app._shortcutStartRecording(btn);
        expect(app._shortcutRecorder).toBeTruthy();
        app._shortcutRecorderOnKey({ ctrlKey: true, shiftKey: true, altKey: false, metaKey: false, key: 'X', preventDefault: () => {}, stopPropagation: () => {} });
        expect(app._shortcutBindings().copy).toBe('Ctrl+Shift+X');
        expect(app._shortcutRecorder).toBe(null);
        host.remove();
    });

    it('recording a combination owned by another action is refused with a hint', () => {
        makeDom();
        const app = makeApp({ shellInfo: {} });
        app._shortcutSetBinding('copy', 'Ctrl+Shift+X');
        const host = document.createElement('div');
        app._renderShortcutsSettings(host);
        document.body.appendChild(host);
        const btn = host.querySelector('[data-action-id="toggle_inputbox"]');
        app._shortcutStartRecording(btn);
        app._shortcutRecorderOnKey({ ctrlKey: true, shiftKey: true, altKey: false, metaKey: false, key: 'X', preventDefault: () => {}, stopPropagation: () => {} });
        // The write was refused: copy keeps its override, the inputbox keeps
        // its default, and the button shows the conflict hint.
        expect(app._shortcutBindings().copy).toBe('Ctrl+Shift+X');
        expect(app._shortcutBindings().toggle_inputbox).toBe('Ctrl+Alt+I');
        expect(btn.classList.contains('conflict')).toBe(true);
        expect(btn.textContent).toContain('shortcuts_conflict'); // hint shown (t() returns keys here)
        expect(app._shortcutRecorder).toBe(null);
        host.remove();
        localStorage.removeItem('omt_shortcuts');
    });

    it('recording a free combination still works with detection in place', () => {
        makeDom();
        const app = makeApp({ shellInfo: {} });
        const host = document.createElement('div');
        app._renderShortcutsSettings(host);
        document.body.appendChild(host);
        const btn = host.querySelector('[data-action-id="toggle_inputbox"]');
        app._shortcutStartRecording(btn);
        app._shortcutRecorderOnKey({ ctrlKey: true, shiftKey: true, altKey: false, metaKey: false, key: 'Y', preventDefault: () => {}, stopPropagation: () => {} });
        expect(app._shortcutBindings().toggle_inputbox).toBe('Ctrl+Shift+Y');
        host.remove();
        localStorage.removeItem('omt_shortcuts');
    });

    it('paste routes through xterm paste() so bracketed paste applies', async () => {
        makeDom();
        const app = makeApp();
        const pasted = [];
        app.currentSessionId = 's1';
        app.terminals.s1 = { term: { paste: (text) => pasted.push(text), hasSelection: () => false } };
        const readText = vi.fn(async () => 'line1\nline2');
        Object.defineProperty(globalThis.navigator, 'clipboard', { value: { readText }, configurable: true });
        try {
            expect(app._shortcutRunAction('paste')).toBe(true);
            await Promise.resolve();
            await Promise.resolve();
            expect(pasted).toEqual(['line1\nline2']);
        } finally {
            delete globalThis.navigator.clipboard;
        }
    });

    it('paste declines when no terminal is attached (browser handles it)', () => {
        const app = makeApp();
        app.currentSessionId = 's1';
        app.terminals.s1 = {};
        expect(app._shortcutRunAction('paste')).toBe(false);
    });

    it('failed global registration does not persist the ON state', async () => {
        const app = makeApp({ shellInfo: { global_shortcut: true } });
        app.showMessage = vi.fn();
        app._hostInvoke = vi.fn(async () => { throw new Error('accelerator taken'); });
        await app._shortcutSetGlobalBinding('Ctrl+Alt+O');
        expect(app._hostInvoke).toHaveBeenCalledWith('set_global_shortcut', { accelerator: 'Ctrl+Alt+O' });
        expect(localStorage.getItem('omt_global_shortcut')).toBe(null);
        expect(app.showMessage).toHaveBeenCalled();
        // A successful registration persists.
        app._hostInvoke = vi.fn(async () => {});
        await app._shortcutSetGlobalBinding('Ctrl+Alt+O');
        expect(localStorage.getItem('omt_global_shortcut')).toBe('Ctrl+Alt+O');
        localStorage.removeItem('omt_global_shortcut');
    });
});

describe('confirm dialog + misc translations', () => {
    it('showConfirm uses the solid danger button (no inline red-on-green)', () => {
        expect(utilsSource).toContain('modal-btn danger-solid');
        expect(utilsSource).not.toContain('style="border-color:var(--omt-danger);color:var(--omt-danger)"');
    });

    it('detach is translated as 断开连接 and nav hint keys exist', () => {
        const entries = Object.values(OMT_I18N_DICTIONARIES)[0];
        expect(entries.session_context_detach.zh).toBe('断开连接');
        expect(entries.show_completed_sessions_only.zh).toBeTruthy();
        expect(entries.show_pending_sessions_only.zh).toBeTruthy();
        expect(entries.session_context_new_on_device.zh).toBeTruthy();
        expect(entries.settings_shortcuts_tab.zh).toBe('快捷键');
    });
});

describe('agent master switch vs settings return path', () => {
    const settingsSource = readSource('js/settings.js');

    function makeSettingsApp(agentEnabled) {
        makeDom();
        return new Function(`
          class App {
            constructor() {
              this.t = (key, vars) => key;
              this.tHtml = this.t;
              this._settingsReturnToAgent = true;
              this._agentEnabled = () => ${JSON.stringify(agentEnabled)};
              this.switchAgentView = () => { this.switched = true; };
              this._emitCdpEvent = () => {};
              this._updateSoftKeyboardVisibility = () => {};
            }
            ${settingsSource}
          }
          return new App();
        `)();
    }

    it('closing settings returns to the agent view while it is enabled', () => {
        const app = makeSettingsApp(true);
        document.getElementById('settingsView').style.display = 'flex';
        app.toggleSettings();
        expect(app.switched).toBe(true);
    });

    it('closing settings stays out of the agent workspace after the master switch is turned off', () => {
        const app = makeSettingsApp(false);
        document.getElementById('settingsView').style.display = 'flex';
        app.toggleSettings();
        expect(app.switched).toBeUndefined();
        expect(app._settingsReturnToAgent).toBe(false);
    });
});
