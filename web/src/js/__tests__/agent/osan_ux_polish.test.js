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
    app._agentRefreshSessionList = vi.fn(async () => {});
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

    it('10: clamps docked ctx popover inside #agentView, removes YOLO status dup, compacts scope pill, and orders composer like ACP', () => {
        const app = makeApp({ width: 2040, height: 900 });
        app.switchAgentView(true);

        // Popover stays strictly inside a right-docked #agentView (x: 1600..2040).
        const agentView = document.getElementById('agentView');
        agentView.getBoundingClientRect = () => ({ left: 1600, top: 0, right: 2040, bottom: 900, width: 440, height: 900 });
        const ctxBtn = document.getElementById('agentCtxBtn');
        ctxBtn.getBoundingClientRect = () => ({ left: 1760, right: 1830, top: 840, bottom: 870, width: 70, height: 30 });
        ctxBtn.click();
        const pop = document.getElementById('agentPopover');
        expect(pop).not.toBeNull();
        const left = parseInt(pop.style.left, 10);
        expect(left).toBeGreaterThanOrEqual(1608);
        expect(left).toBeLessThanOrEqual(2040 - 240 - 8);

        // #agentStatus never duplicates YOLO even when harness.sessionYolo/yolo is on.
        app._agentCaps = () => ({ http: true, secrets: true });
        app._agentState.running = true;
        app._agentState.harness = { yolo: true, sessionYolo: true, state: { running: true } };
        app._agentUpdateStatus('running');
        const status = document.getElementById('agentStatus');
        expect(status.textContent).not.toContain('YOLO');

        // Scope badge is compact with full breakdown in title.
        app._agentRenderScopeBadge({ mode: 'scoped', deviceIds: ['d1'], sessionIds: ['s1'] });
        const scopeBtn = document.getElementById('agentScopeBtn');
        expect(scopeBtn.textContent).toContain('osan_scope_pill_scoped');
        expect(scopeBtn.title).toContain('osan_scope_scoped');

        // Composer controls left of Send follow ACP order: Model -> ctx -> attach -> Send.
        const controls = document.querySelector('.agent-composer-controls');
        const orderedIds = Array.from(controls.querySelectorAll('#agentModelSelect, #agentCtxBtn, #agentAttachBtn, #agentSendBtn'))
            .map((el) => el.id);
        expect(orderedIds).toEqual(['agentModelSelect', 'agentCtxBtn', 'agentAttachBtn', 'agentSendBtn']);
    });

    it('11: renders rich session/device target card, 2-tab filtered scope picker with expandable 8…8 IDs, and pre-selects requested sessions', async () => {
        const app = makeApp();
        app.switchAgentView(true);
        app.allDevices = [
            { device_id: 'a1b2c3d4e5f60718', device_name: 'host-alpha', platform: 'linux', online: true },
            { device_id: 'b2c3d4e5f6071829', device_name: 'host-beta', platform: 'linux', online: true },
        ];
        app.sessions = [
            { id: 'a1b2c3d4e5f60718~11112222-3333-4444-5555-666677778888', name: 'worker-alpha', device_id: 'a1b2c3d4e5f60718', session_kind: 'acp', agent_id: 'claude' },
            { id: 'b2c3d4e5f6071829~22223333-4444-5555-6666-777788889999', name: 'worker-beta', device_id: 'b2c3d4e5f6071829', session_kind: 'acp', agent_id: 'codex' },
        ];

        // Single-session scope prompt shows session name + device name + short expandable ID + Allow device button.
        let capturedNodes = null;
        let capturedButtons = null;
        app._agentModal = vi.fn(async (_title, nodes, buttons) => {
            capturedNodes = nodes;
            capturedButtons = buttons;
            return { action: 'deny' };
        });
        await app._agentAskScopeGrant({
            kind: 'session',
            toolName: 'session_close',
            sessionId: 'a1b2c3d4e5f60718~11112222-3333-4444-5555-666677778888',
            deviceId: '',
        });
        const card = capturedNodes.find((n) => n.classList && n.classList.contains('osan-scope-target-card'));
        expect(card).toBeTruthy();
        expect(card.textContent).toContain('worker-alpha');
        expect(card.textContent).toContain('host-alpha');
        expect(capturedButtons.some((b) => b.value?.action === 'grant_device' && b.value?.deviceId === 'a1b2c3d4e5f60718')).toBe(true);

        // Pick modal with 2 preselected sessions opens on Sessions tab, checks both, supports filter + 8…8 ID expand.
        await app._agentAskScopeGrant({
            kind: 'pick',
            toolName: 'scope_request',
            preselectedSessionIds: [
                'a1b2c3d4e5f60718~11112222-3333-4444-5555-666677778888',
                'b2c3d4e5f6071829~22223333-4444-5555-6666-777788889999',
            ],
        });
        const pickBody = capturedNodes.find((n) => n.classList && n.classList.contains('osan-scope-modal-body'));
        const sessTab = pickBody.querySelector('.osan-scope-tab[data-tab="sessions"]');
        const devTab = pickBody.querySelector('.osan-scope-tab[data-tab="devices"]');
        expect(sessTab.classList.contains('is-active')).toBe(true);
        expect(devTab.classList.contains('is-active')).toBe(false);
        const sessPanel = pickBody.querySelector('[data-panel="sessions"]');
        const checked = Array.from(sessPanel.querySelectorAll('input[type="checkbox"]')).filter((c) => c.checked);
        expect(checked).toHaveLength(2);
        const idChip = sessPanel.querySelector('.osan-scope-id-chip');
        expect(idChip.textContent).toBe('a1b2c3d4…77778888');
        idChip.click();
        expect(idChip.textContent).toBe('a1b2c3d4e5f60718~11112222-3333-4444-5555-666677778888');
        const filter = pickBody.querySelector('.osan-scope-filter');
        filter.value = '22223333';
        filter.dispatchEvent(new window.Event('input'));
        expect(sessPanel.querySelectorAll('.osan-scope-check-row')).toHaveLength(1);
    });

    it('12: prompts Open file / Open folder after native session export', async () => {
        const app = makeApp();
        app.switchAgentView(true);
        app._agentStore = {
            listEvents: vi.fn(async () => [{ kind: 'message', payload: { role: 'user', blocks: [{ type: 'text', text: 'hi' }] } }]),
            getMeta: vi.fn(async () => ({ id: 'chat-export-1', title: 'Export Test' })),
        };
        app._agentState.sessionId = 'chat-export-1';
        app._agentState.sessionMeta = { id: 'chat-export-1', title: 'Export Test' };
        const invokeSpy = vi.fn(async () => '/tmp/Export-Test.md');
        app._fileSaveBridgeInvoke = () => invokeSpy;
        app._saveFileViaBridge = vi.fn(async () => ({ handle: 'h-1', path: '/tmp/Export-Test.md' }));
        app._formatDownloadSize = (n) => `${n} B`;
        app._agentModal = vi.fn(async (_title, _nodes, buttons) => {
            expect(buttons.map((b) => b.value)).toEqual(['open', 'reveal', 'close']);
            return 'reveal';
        });
        const ok = await app._agentExportCurrentSession();
        expect(ok).toBe(true);
        expect(invokeSpy).toHaveBeenCalledWith('save_file_reveal', { handle: 'h-1' });
    });

    it('13: fixes Split View background attach/send, scope_request + user-prompt preselection, session_create client_key auto-resolve, and omtn network probe', async () => {
        const [{ createBuiltinTools, ensureAttached }, { AgentHarness }] = await Promise.all([
            import('../../agent/tools.js'),
            import('../../agent/core.js'),
        ]);
        const termSrc = readSource('js/terminal.js');
        const protoSrc = readSource('js/proto.js');
        expect(termSrc).toContain('this._agentBackgroundAttachSid === sessionId');
        expect(protoSrc).toContain('this._agentBackgroundSendSid === sessionId');

        // ensureAttached sets _agentBackgroundAttachSid around _openSessionWS so Split View permits background attach.
        let sawBgAttach = false;
        const fakeApp = {
            sessions: [{ id: 'c3d4e5f60718293a~abc12345', name: 'osan-check', device_id: 'c3d4e5f60718293a' }],
            allDevices: [{ device_id: 'c3d4e5f60718293a', device_name: 'host-gamma', client_key: 'device', online: true }],
            terminals: {},
            _splitView: { panes: new Map(), connection: { restricted: false } },
            _openSessionWS(sid) {
                sawBgAttach = this._agentBackgroundAttachSid === sid;
                this.terminals[sid] = { ws: { readyState: 1 }, e2eReady: true };
            },
            _serverUrl: 'https://omts.example.com',
            _fetch: vi.fn(async (path) => ({ ok: true, status: 200, path })),
        };
        const entry = await ensureAttached(fakeApp, 'c3d4e5f60718293a~abc12345', { needE2E: false, waitMs: 500 });
        expect(sawBgAttach).toBe(true);
        expect(fakeApp._agentBackgroundAttachSid).toBeUndefined();
        expect(entry).toBeTruthy();

        // omt_network_probe prefers app._fetch when running cross-origin (omtn tauri://localhost -> https omts).
        const tools = createBuiltinTools({ app: fakeApp, state: { createdSessions: new Map() } });
        const probeRes = await tools.execute('omt_network_probe', { target: 'omts' });
        expect(fakeApp._fetch).toHaveBeenCalledWith('/healthz', expect.objectContaining({ method: 'GET' }));
        expect(fakeApp._fetch).toHaveBeenCalledWith('/api/v1/version', expect.objectContaining({ method: 'GET' }));
        expect(probeRes.ok).toBe(true);
        expect(probeRes.result.checks.every((c) => c.ok)).toBe(true);

        // session_create schema no longer requires client_key.
        const createDef = tools.get('session_create');
        expect(createDef.input_schema.required).toEqual(['device_id', 'cmd']);

        // scope_request and user-message extraction pre-select explicit session IDs.
        const harness = new AgentHarness({
            app: fakeApp,
            tools,
        });
        harness.setScope({ mode: 'scoped', deviceIds: [], sessionIds: [] });
        harness._turnCounter = 1;
        harness.messages = [{
            role: 'user',
            blocks: [{ type: 'text', text: 'Inspect a1b2c3d4e5f60718~11112222-3333-4444-5555-666677778888 and send to b2c3d4e5f6071829~22223333-4444-5555-6666-777788889999' }],
        }];
        const fromDeviceList = harness._scopeRequirementFor({ name: 'device_list', input: {} });
        expect(fromDeviceList).toEqual({
            kind: 'pick',
            preselectedDeviceIds: [],
            preselectedSessionIds: [
                'a1b2c3d4e5f60718~11112222-3333-4444-5555-666677778888',
                'b2c3d4e5f6071829~22223333-4444-5555-6666-777788889999',
            ],
        });
        const fromScopeReq = harness._scopeRequirementFor({
            name: 'scope_request',
            input: { session_ids: ['a1b2c3d4e5f60718~11112222-3333-4444-5555-666677778888'], reason: 'Check status' },
        });
        expect(fromScopeReq).toEqual({
            kind: 'pick',
            preselectedDeviceIds: [],
            preselectedSessionIds: ['a1b2c3d4e5f60718~11112222-3333-4444-5555-666677778888'],
            reason: 'Check status',
        });
    });

    it('14: supports event-driven watchers (ACP turn_done, PTY pattern, session_ended, steer-vs-wake, watch badge)', async () => {
        const app = makeApp();
        app.switchAgentView(true);
        const sendUserMessage = vi.fn(async () => ({ status: 'done' }));
        const steer = vi.fn();
        const fakeHarness = {
            sessionId: 'chat-watch-1',
            state: { running: false },
            _steerQueue: [],
            sendUserMessage,
            steer,
        };
        app._agentState.sessionId = 'chat-watch-1';
        app._agentState.harness = fakeHarness;
        app.allDevices = [{ device_id: 'dev1', device_name: 'gpu-box', online: true }];
        app.sessions = [
            { id: 'dev1~acp-1', name: 'build-agent', device_id: 'dev1', session_kind: 'acp', agent_id: 'claude', agent_state: 'running_tool' },
            { id: 'dev1~pty-1', name: 'deploy-sh', device_id: 'dev1', session_kind: 'terminal', status: 'running' },
        ];
        app.terminals = {
            'dev1~acp-1': {
                ws: { readyState: 1 },
                isAcp: true,
                acpView: {
                    agentState: 'running_tool',
                    transcript: { items: [{ kind: 'assistant', text: 'Build succeeded with 0 errors.' }] },
                },
            },
            'dev1~pty-1': { ws: { readyState: 1 }, isAcp: false },
        };

        // 1. Register ACP turn_done watcher (once: true) -> watch badge visible
        const reg1 = app._agentRegisterWatcher({
            chatId: 'chat-watch-1',
            sessionId: 'dev1~acp-1',
            events: ['acp_turn_done', 'acp_permission_needed'],
            once: true,
            note: 'Notify session B when build finishes',
        });
        expect(reg1.watch_id).toMatch(/^watch-/);
        expect(reg1.current_state).toBe('running_tool');
        expect(app._agentWatchedSessions.has('dev1~acp-1')).toBe(true);
        const watchBtn = document.getElementById('agentWatchBtn');
        expect(watchBtn.hidden).toBe(false);
        expect(watchBtn.textContent).toContain('agent_watch_badge');

        // 2. ACP transitions running_tool -> idle -> fires acp_turn_done, wakes idle harness, auto-unsubscribes
        app._agentNotifySessionEvent('acp_state', 'dev1~acp-1', { state: 'idle' });
        expect(sendUserMessage).toHaveBeenCalledTimes(1);
        const wokePrompt = sendUserMessage.mock.calls[0][0];
        expect(wokePrompt).toContain('[event: acp_turn_done]');
        expect(wokePrompt).toContain('build-agent');
        expect(wokePrompt).toContain('gpu-box');
        expect(wokePrompt).toContain('Notify session B when build finishes');
        expect(wokePrompt).toContain('Build succeeded with 0 errors.');
        expect(app._agentListWatchers('chat-watch-1')).toHaveLength(0);
        expect(watchBtn.hidden).toBe(true);

        // 3. PTY pattern watcher with ANSI escape codes + busy harness -> steers instead of sendUserMessage
        fakeHarness.state.running = true;
        const reg2 = app._agentRegisterWatcher({
            chatId: 'chat-watch-1',
            sessionId: 'dev1~pty-1',
            events: ['pty_pattern', 'session_ended'],
            pattern: 'DEPLOY_DONE',
            once: false,
        });
        expect(app._agentListWatchers('chat-watch-1')).toHaveLength(1);
        app._agentNotifySessionEvent('pty_output', 'dev1~pty-1', { chunk: '\x1b[32mDEPLOY_DONE\x1b[0m\r\n' });
        expect(steer).toHaveBeenCalledTimes(1);
        expect(steer.mock.calls[0][0]).toContain('[event: pty_pattern]');
        expect(steer.mock.calls[0][0]).toContain('DEPLOY_DONE');
        // once: false keeps watcher registered until explicitly cancelled via popover or API
        expect(app._agentListWatchers('chat-watch-1')).toHaveLength(1);
        watchBtn.click();
        const cancelBtn = document.querySelector('#agentPopover .agent-watch-item-cancel');
        expect(cancelBtn).toBeTruthy();
        cancelBtn.click();
        expect(app._agentListWatchers('chat-watch-1')).toHaveLength(0);
        expect(app._agentUnregisterWatcher(reg2.watch_id)).toBe(false);
    });

    it('15: hides closed docked sidebar via visibility:hidden, moves Export into Info popover, and passes scoped watch_subscribe through ToolRegistry', async () => {
        const app = makeApp();
        app.switchAgentView(true);

        // Closed drawer must stay visibility:hidden + pointer-events:none so WebKit fixed popovers never reveal it.
        expect(stylesSource).toMatch(/\.agent-layout\s*\{[^}]*overflow:\s*hidden/);
        expect(stylesSource).toMatch(/body\.agent-docked\s+\.agent-session-sidebar\s*\{[^}]*visibility:\s*hidden;[^}]*pointer-events:\s*none/);

        // Header has Info icon before title and no default Export button; clicking Info shows full name, ID, and Export.
        const header = document.querySelector('.agent-chat-header');
        const infoBtn = document.getElementById('agentInfoBtn');
        const titleEl = document.getElementById('agentChatTitle');
        expect(infoBtn).not.toBeNull();
        expect(infoBtn.nextElementSibling).toBe(titleEl);
        expect(header.querySelector('#agentExportBtn')).toBeNull();

        app._agentState.sessionId = 'agent-info-123';
        app._agentState.sessionMeta = {
            id: 'agent-info-123',
            title: 'Very Long Full Conversation Name For Inspection',
            model: 'deepseek-v4.1-flash',
            created_at: 1735123456000,
            scope: { mode: 'scoped', deviceIds: ['d1'], sessionIds: ['s1'] },
        };
        infoBtn.click();
        const infoPop = document.getElementById('agentPopover');
        expect(infoPop).not.toBeNull();
        expect(infoPop.textContent).toContain('Very Long Full Conversation Name For Inspection');
        expect(infoPop.textContent).toContain('agent-info-123');
        expect(infoPop.querySelector('#agentExportBtn')).not.toBeNull();

        // watch_subscribe executed through ToolRegistry validates scope with correct (app, state, ctx, sid) argument order.
        const { createBuiltinTools } = await import('../../agent/tools.js');
        const scopedState = {
            createdSessions: new Map(),
            scope: { mode: 'scoped', deviceIds: [], sessionIds: ['dev1~sess-ok'] },
        };
        const fakeApp = {
            sessions: [{ id: 'dev1~sess-ok', name: 'target-acp', device_id: 'dev1', session_kind: 'acp', agent_state: 'thinking' }],
            terminals: { 'dev1~sess-ok': { ws: { readyState: 1 }, isAcp: true, acpView: { agentState: 'thinking' } } },
            _agentState: { sessionId: 'agent-info-123' },
            _agentRegisterWatcher: vi.fn((opts) => ({ watch_id: 'watch-test-1', ...opts })),
        };
        const tools = createBuiltinTools({ app: fakeApp, state: scopedState });
        const okRes = await tools.execute('watch_subscribe', {
            session_id: 'dev1~sess-ok',
            events: ['acp_turn_done'],
        });
        expect(okRes.ok).toBe(true);
        expect(okRes.result.watch_id).toBe('watch-test-1');

        const deniedRes = await tools.execute('watch_subscribe', {
            session_id: 'dev1~sess-denied',
            events: ['acp_turn_done'],
        });
        expect(deniedRes.ok).toBe(false);
        expect(deniedRes.error).toContain('dev1~sess-denied');
        expect(deniedRes.error).not.toContain('[object Object]');
    });
});
