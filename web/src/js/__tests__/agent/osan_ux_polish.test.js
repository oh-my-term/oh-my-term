// @vitest-environment jsdom
import 'fake-indexeddb/auto';
import { describe, it, expect, vi, beforeEach } from 'vitest';
import { readSource } from '../helpers/source.js';
import * as storeMod from '../../agent/store.js';
import * as providerMod from '../../agent/provider.js';
import * as coreMod from '../../agent/core.js';
import * as toolsMod from '../../agent/tools.js';
import * as permMod from '../../agent/perm.js';
import * as workspaceMod from '../../agent/workspace.js';
import * as mcpMod from '../../agent/mcp.js';
import * as markdownMod from '../../agent/markdown.js';

const panelSource = readSource('js/agent_panel.js');
const settingsSource = readSource('js/settings.js');
const splitSource = readSource('js/split_view.js');
const stylesSource = readSource('styles.css');
const bodyHtml = readSource('body.html');

const PanelApp = new Function(`
  class PanelApp {
    constructor() {
      this._shellInfo = null;
      this.sessions = [];
      this.devices = [];
      this._splitDefaultFontSize = 14;
    }
    t(key, vars) { return key + Object.entries(vars || {}).map(([k, v]) => ' ' + k + '=' + v).join(''); }
    tHtml(key) { return key; }
    escHtml(v) { return String(v ?? ''); }
    escAttr(v) { return String(v ?? ''); }
    isNarrowViewport() { return false; }
    _emitCdpEvent() {}
    _updateSoftKeyboardVisibility() {}
    closeMenu() {}
    ${panelSource}
    ${settingsSource}
    ${splitSource}
  }
  return PanelApp;
`)();

function makeApp({ width = 1280, height = 800, search = '' } = {}) {
    document.body.className = '';
    document.body.innerHTML = bodyHtml;
    document.getElementById('terminalView').style.display = 'none';
    window.history.replaceState(null, '', '/' + (search || ''));
    Object.defineProperty(window, 'innerWidth', { value: width, configurable: true, writable: true });
    Object.defineProperty(window, 'innerHeight', { value: height, configurable: true, writable: true });
    localStorage.clear();
    localStorage.setItem('omt_agent_enabled', '1');
    globalThis.__omtI18n = {
        ...globalThis.__omtI18n,
        omtModuleT: (inst, key, vars) => key + Object.entries(vars || {}).map(([k, v]) => ' ' + k + '=' + v).join(''),
        omtFallbackT: (key, vars) => key + Object.entries(vars || {}).map(([k, v]) => ' ' + k + '=' + v).join(''),
    };
    const mountSpy = vi.fn((scope) => {
        for (const sel of (scope || document).querySelectorAll('select.omt-dd:not(.omt-dd-native)')) {
            sel.classList.add('omt-dd-native');
        }
    });
    Object.assign(window, {
        __omtDropdowns: {
            mountOmtDropdownsIn: mountSpy,
            closeAll: vi.fn(),
            placeMenu: vi.fn(),
        },
        __omtAgentStore: storeMod,
        __omtAgentProvider: providerMod,
        __omtAgentCore: coreMod,
        __omtAgentTools: toolsMod,
        __omtAgentPerm: permMod,
        __omtAgentWorkspace: workspaceMod,
        __omtAgentMcp: mcpMod,
        __omtAgentMarkdown: markdownMod,
    });
    storeMod.saveProfiles(localStorage, [storeMod.normalizeProfile({
        id: 'p1', name: 'TestProv', base_url: 'https://api.example.com/v1', model: 'm1',
    })]);
    const app = new PanelApp();
    app.showMessageGuard = vi.fn();
    app.showTermToast = vi.fn();
    app.showToast = vi.fn();
    app._mountSpy = mountSpy;
    app._agentEnsureInited();
    return app;
}

describe('Osan UX polish (9 reported issues)', () => {
    beforeEach(() => {
        document.body.className = '';
        document.body.innerHTML = '';
        localStorage.clear();
    });

    it('1 & 3: consolidates tool permission toggle into chat header and hides empty status pill', () => {
        const app = makeApp();
        app.switchAgentView(true);
        const header = document.querySelector('.agent-chat-header');
        const tools = document.querySelector('.agent-composer-tools');
        const permBtn = document.getElementById('agentPermBtn');
        expect(header.contains(permBtn)).toBe(true);
        expect(tools.contains(permBtn)).toBe(false);
        expect(tools.querySelectorAll('button')).toHaveLength(2); // attach + ctx only

        const status = document.getElementById('agentStatus');
        // Without native secret transport, actionable notice is visible.
        app._agentUpdateStatus();
        expect(status.textContent).toContain('agent_need_omtn');
        expect(status.hidden).toBe(false);
        // With native transport and idle state, status is empty AND hidden (no ghost pill).
        app._agentCaps = () => ({ http: true, secrets: true });
        app._agentUpdateStatus();
        expect(status.textContent).toBe('');
        expect(status.hidden).toBe(true);
        expect(stylesSource).toMatch(/\.agent-status\[hidden\],\s*\.agent-status:empty\s*\{\s*display:\s*none\s*!important;/);
    });

    it('2: anchors ctx popover directly above ctx button and perm menu below header button', () => {
        const app = makeApp({ width: 1000, height: 800 });
        app.switchAgentView(true);
        const ctxBtn = document.getElementById('agentCtxBtn');
        ctxBtn.getBoundingClientRect = () => ({ left: 80, right: 150, top: 740, bottom: 770, width: 70, height: 30 });
        ctxBtn.click();
        const ctxPop = document.getElementById('agentPopover');
        expect(ctxPop).not.toBeNull();
        // Directly above ctxBtn: vh (800) - top (740) + 6 = 66px
        expect(ctxPop.style.bottom).toBe('66px');
        expect(ctxPop.style.top).toBe('auto');

        const permBtn = document.getElementById('agentPermBtn');
        permBtn.getBoundingClientRect = () => ({ left: 680, right: 750, top: 56, bottom: 84, width: 70, height: 28 });
        permBtn.click();
        const permPop = document.getElementById('agentPopover');
        expect(permPop).not.toBeNull();
        // Directly below permBtn: bottom (84) + 6 = 90px
        expect(permPop.style.top).toBe('90px');
        expect(permPop.style.bottom).toBe('auto');
    });

    it('4 & 5: exposes Osan toggle in Split View, docks beside Split View, and isolates placement per window', async () => {
        const app = makeApp({ width: 1400, height: 900 });
        Object.defineProperty(document.documentElement, 'clientWidth', { value: 1400, configurable: true });
        Object.defineProperty(document.documentElement, 'clientHeight', { value: 900, configurable: true });
        app._shellInfo = { desktop_shell: true, split_view: true, agent_window: true };

        // Split toolbar template includes the agent icon and split_view.js wires agentToggle.
        expect(bodyHtml).toContain('data-icon="agent"');
        expect(splitSource).toContain('view.agentToggle');

        // _toggleOsanFromSplitView opens Osan docked inside THIS window, not another window.
        app._toggleOsanFromSplitView();
        expect(document.body.classList.contains('agent-docked')).toBe(true);
        expect(document.body.classList.contains('agent-mode')).toBe(false);

        // Split viewport geometry subtracts docked Osan width so Split View shrinks cleanly beside it.
        const agentView = document.getElementById('agentView');
        Object.defineProperty(agentView, 'offsetWidth', { value: 440, configurable: true });
        const geomDocked = app._splitViewportGeometry();
        app._toggleOsanFromSplitView(); // closes dock
        expect(document.body.classList.contains('agent-docked')).toBe(false);
        const geomFull = app._splitViewportGeometry();
        expect(geomDocked.columns).toBeLessThan(geomFull.columns);

        // Standalone Osan window (?agent=1) hides placement switcher and sidebar Back button.
        const standalone = makeApp({ width: 560, height: 860, search: '?agent=1' });
        standalone._shellInfo = { desktop_shell: true, agent_window: true };
        standalone.switchAgentView(true);
        expect(document.getElementById('agentPlacement').hidden).toBe(true);
        expect(document.getElementById('agentSidebarBackBtn').hidden).toBe(true);
    });

    it('6: bottom-left Settings opens cleanly inside standalone Osan window and returns to Osan on close', () => {
        const app = makeApp({ width: 560, height: 860, search: '?agent=1' });
        app._shellInfo = { desktop_shell: true, agent_window: true };
        app.switchAgentView(true);
        expect(document.getElementById('terminalView').style.display).toBe('block');

        // Click bottom-left Settings button inside Osan.
        const settingsBtn = document.querySelector('.agent-session-sidebar-foot .agent-sidebar-foot-btn');
        expect(settingsBtn).not.toBeNull();
        expect(() => settingsBtn.click()).not.toThrow();

        // #terminalView MUST remain visible so #settingsView is actually shown!
        expect(document.getElementById('terminalView').style.display).toBe('block');
        expect(document.getElementById('settingsView').style.display).toBe('flex');
        expect(document.body.classList.contains('omt-agent-own-window')).toBe(true);
        expect(document.getElementById('settingsContent').dataset.settingsTab).toBe('agent');

        // Closing settings returns straight back to Osan.
        app.toggleSettings(true);
        expect(document.getElementById('settingsView').style.display).toBe('none');
        expect(document.body.classList.contains('agent-mode')).toBe(true);
    });

    it('7: keeps narrow and docked composer footer on a single row without wrapping', () => {
        expect(stylesSource).toMatch(/\.agent-composer-footer\s*\{[^}]*flex-wrap:\s*nowrap/);
        expect(stylesSource).toMatch(/body\.agent-docked\s+\.agent-composer-footer\s*\{[^}]*flex-wrap:\s*nowrap/);
        const mobileBlock = stylesSource.slice(stylesSource.indexOf('@media (max-width: 640px) {'), stylesSource.indexOf('/* Workspace rhythm:'));
        expect(mobileBlock).toMatch(/\.agent-composer-footer\s*\{[^}]*flex-wrap:\s*nowrap/);
        expect(mobileBlock).not.toMatch(/\.agent-composer-controls\s*\{[^}]*flex:\s*1\s+1\s+100%/);
    });

    it('8 & 9: uses themed omt-dd dropdown for model vision input and renders test result inline below buttons', async () => {
        const app = makeApp();
        app.openSettingsTab('agent');
        const picker = document.getElementById('agentProfilePicker');
        picker.openEditor('p1');

        const vision = document.querySelector('select.agent-model-vision');
        expect(vision).not.toBeNull();
        expect(vision.classList.contains('omt-dd')).toBe(true);
        expect(vision.classList.contains('omt-dd-native')).toBe(true);

        // Inline test result box lives immediately after .agent-settings-actions.
        const actions = document.querySelector('.agent-settings-actions');
        const resultBox = document.getElementById('agentProfileTestResult');
        expect(resultBox).not.toBeNull();
        expect(actions.nextElementSibling).toBe(resultBox);
        expect(resultBox.hidden).toBe(true);

        // Trigger connectivity test with empty URL -> inline error shown right below button.
        document.getElementById('agentProfileBaseUrl').value = '';
        await app._agentTestProfileConnection();
        expect(resultBox.hidden).toBe(false);
        expect(resultBox.classList.contains('is-error')).toBe(true);
        expect(resultBox.textContent).toContain('osan_test_need_url');
    });
});
