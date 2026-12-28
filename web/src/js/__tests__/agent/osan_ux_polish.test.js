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
        const firstRow = sessPanel.querySelector('.osan-scope-check-row');
        // Row 1 holds session name + device name + requested badge; Row 2 pairs ID chip with concise kind meta.
        expect(firstRow.querySelector('.osan-scope-check-top .osan-scope-check-label')).toBeTruthy();
        expect(firstRow.querySelector('.osan-scope-check-top .osan-scope-check-device')).toBeTruthy();
        expect(firstRow.querySelector('.osan-scope-check-top .osan-scope-check-meta')).toBeNull();
        expect(firstRow.querySelector('.osan-scope-check-sub .osan-scope-id-chip')).toBeTruthy();
        expect(firstRow.querySelector('.osan-scope-check-sub .osan-scope-check-meta')).toBeTruthy();
        expect(firstRow.querySelector('.osan-scope-check-sub .osan-scope-check-meta').textContent).not.toContain('mac-studio');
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

    it('16: supports unlimited/per-session limits, time & token hard stops, /goal watcher yield, toggleable runtime clock, and ACP-aligned retry classification', async () => {
        const [{ AgentHarness }, providerMod, { ToolRegistry }] = await Promise.all([
            import('../../agent/core.js'),
            import('../../agent/provider.js'),
            import('../../agent/tools.js'),
        ]);

        // 1. ACP-aligned retry classification: hard quota / billing / window limits NEVER retry.
        for (const err of [
            { status: 429, message: 'You exceeded your current quota, please check your plan and billing details.' },
            { status: 429, message: "You've hit your 5-hour limit · resets 1:50pm" },
            { status: 429, message: 'insufficient_quota' },
            { status: 402, message: 'Payment required' },
            { status: 429, message: '账户余额不足，请充值' },
            { status: 401, message: 'invalid_api_key' },
            { status: 400, message: 'model_not_found' },
        ]) {
            expect(providerMod.isRetriableProviderError(err)).toBe(false);
        }
        expect(providerMod.classifyProviderError({ status: 429, message: 'insufficient_quota' })).toBe('quota_exceeded');
        expect(providerMod.classifyProviderError({ status: 429, message: "You've hit your 5-hour limit · resets 1:50pm" })).toBe('quota_exceeded');

        // Transient rate-limit burst, 5xx/529 overload, and dropped connections DO retry.
        for (const err of [
            { status: 429, message: 'Rate limit exceeded, please retry after 3s' },
            { status: 503, message: 'Service temporarily unavailable' },
            { status: 529, message: 'Overloaded' },
            { status: 408, message: 'Request timeout' },
            { message: 'Load failed' },
            { message: 'ECONNRESET' },
        ]) {
            expect(providerMod.isRetriableProviderError(err)).toBe(true);
        }
        expect(providerMod.parseRetryAfterMs({ retryAfter: '4' })).toBe(4000);
        expect(providerMod.parseRetryAfterMs({ message: 'Please retry after 7 seconds' })).toBe(7000);

        // 2. Runtime clock injection (default ON, ephemeral, toggleable OFF) + unlimited steps (0) + token hard stop.
        const streamedMsgs = [];
        let callCount = 0;
        const reg = new ToolRegistry();
        reg.register({
            name: 'noop',
            description: 'noop',
            risk: 'readonly',
            input_schema: { type: 'object', properties: {} },
            async run() { return { ok: true, step: callCount }; },
        });
        const harness = new AgentHarness({
            app: {},
            registry: reg,
            profile: { id: 'p1', protocol: 'openai', model: 'm1', base_url: 'https://api.example.com/v1' },
            transportFor: () => ({ kind: 'direct' }),
            config: { maxIterations: 0, maxRunTokens: 500, injectClock: true },
            stream: async ({ messages, tools }) => {
                streamedMsgs.push(messages);
                callCount += 1;
                if (!tools.length) {
                    return { blocks: [{ type: 'text', text: 'summary at limit' }], stop_reason: 'end_turn', usage: { input_tokens: 10, output_tokens: 10 } };
                }
                return {
                    blocks: [{ type: 'tool_use', id: 'c' + callCount, name: 'noop', input: {} }],
                    stop_reason: 'tool_use',
                    usage: { input_tokens: 200, output_tokens: 100 },
                };
            },
        });
        const tokOut = await harness.sendUserMessage('run until token cap');
        expect(tokOut.status).toBe('token_limit');
        expect(callCount).toBe(3); // 2 tool calls (600 >= 500 tokens) + 1 forced summary
        // Clock was injected into streamed messages, NOT persisted into harness.messages.
        const firstStreamedLast = streamedMsgs[0][streamedMsgs[0].length - 1];
        expect(firstStreamedLast.blocks.some((b) => b.type === 'text' && b.text.includes('[runtime clock]') && b.text.includes('round=1/∞'))).toBe(true);
        expect(harness.messages[0].blocks.some((b) => b.type === 'text' && b.text.includes('[runtime clock]'))).toBe(false);

        // Toggle injectClock = false -> no [runtime clock] injected.
        streamedMsgs.length = 0;
        harness.config.injectClock = false;
        harness.config.maxRunTokens = 0;
        const doneHarness = new AgentHarness({
            app: {},
            registry: reg,
            profile: { id: 'p1', protocol: 'openai', model: 'm1', base_url: 'https://api.example.com/v1' },
            transportFor: () => ({ kind: 'direct' }),
            config: { maxIterations: 0, injectClock: false },
            stream: async ({ messages }) => {
                streamedMsgs.push(messages);
                return { blocks: [{ type: 'text', text: 'done' }], stop_reason: 'end_turn', usage: {} };
            },
        });
        await doneHarness.sendUserMessage('no clock please');
        expect(streamedMsgs[0][0].blocks.some((b) => b.text.includes('[runtime clock]'))).toBe(false);

        // 3. Time limit hard stop.
        const slowHarness = new AgentHarness({
            app: {},
            registry: reg,
            profile: { id: 'p1', protocol: 'openai', model: 'm1', base_url: 'https://api.example.com/v1' },
            transportFor: () => ({ kind: 'direct' }),
            config: { maxIterations: 0, maxDurationMs: 40 },
            stream: async ({ signal, tools }) => {
                if (!tools.length) return { blocks: [{ type: 'text', text: 'time summary' }], stop_reason: 'end_turn', usage: {} };
                await new Promise((resolve, reject) => {
                    const t = setTimeout(resolve, 2000);
                    signal?.addEventListener('abort', () => { clearTimeout(t); reject(new DOMException('aborted', 'AbortError')); }, { once: true });
                });
                return { blocks: [{ type: 'text', text: 'late' }], stop_reason: 'end_turn', usage: {} };
            },
        });
        const timeOut = await slowHarness.sendUserMessage('slow');
        expect(timeOut.status).toBe('time_limit');

        // 4. /goal yields cleanly to `waiting` when an active event watcher exists (no tight polling loop).
        const watchApp = { _agentListWatchers: () => [{ watch_id: 'w-1' }] };
        const goalHarness = new AgentHarness({
            app: watchApp,
            registry: reg,
            profile: { id: 'p1', protocol: 'openai', model: 'm1', base_url: 'https://api.example.com/v1' },
            transportFor: () => ({ kind: 'direct' }),
            config: { sessionId: 'chat-g1', maxIterations: 0 },
            stream: async () => ({ blocks: [{ type: 'text', text: 'Subscribed watcher; waiting.' }], stop_reason: 'end_turn', usage: {} }),
        });
        goalHarness.sessionId = 'chat-g1';
        await goalHarness.setGoal('finish multi-session job');
        const goalOut = await goalHarness.sendUserMessage('start');
        expect(goalOut.status).toBe('waiting_event');
        expect(goalHarness.goal.status).toBe('waiting');

        // 5. Per-session limit overrides in Chat Info popover & Settings toggles.
        const app = makeApp();
        app.switchAgentView(true);
        app._agentState.sessionId = 'chat-limits-1';
        app._agentState.sessionMeta = { id: 'chat-limits-1', title: 'Limits Chat' };
        app._agentState.harness = { sessionId: 'chat-limits-1', config: { maxIterations: 200, maxDurationMs: 0, maxRunTokens: 0, injectClock: true } };
        app._agentUpdateMeta = vi.fn(async () => {});
        document.getElementById('agentInfoBtn').click();
        document.getElementById('agentSessionMaxSteps').value = '0';
        document.getElementById('agentSessionMaxDuration').value = '45';
        document.getElementById('agentSessionMaxTokens').value = '500';
        document.getElementById('agentSessionLimitsApply').click();
        expect(app._agentState.harness.config.maxIterations).toBe(0);
        expect(app._agentState.harness.config.maxDurationMs).toBe(45 * 60000);
        expect(app._agentState.harness.config.maxRunTokens).toBe(500000);
    });

    it('17: supports inline Rename (including draft chats), 3-way limit toggles with ? help tooltip, and complexity-aware watch_subscribe watchdog/timeout', async () => {
        const app = makeApp();
        app.switchAgentView(true);

        // 1. Draft chat can be renamed directly from #agentInfoBtn popover.
        app._agentState.sessionId = 'draft-rename-1';
        app._agentState.draftMeta = { id: 'draft-rename-1', title: '' };
        app._agentState.sessionMeta = { id: 'draft-rename-1', title: '' };
        app._agentState.harness = { sessionId: 'draft-rename-1', config: { maxIterations: 200, maxDurationMs: 0, maxRunTokens: 0 } };
        app._agentTextModal = vi.fn(async () => 'Renamed Draft Session');
        document.getElementById('agentInfoBtn').click();
        const renameBtn = document.getElementById('agentInfoRenameBtn');
        expect(renameBtn).toBeTruthy();
        renameBtn.click();
        await Promise.resolve();
        await Promise.resolve();
        expect(app._agentState.draftMeta.title).toBe('Renamed Draft Session');
        expect(app._agentState.draftMeta.title_source).toBe('manual');

        // 2. ? help icon & 3-way segmented limit controls (Global / Unlimited / Custom).
        document.getElementById('agentInfoBtn').click();
        const helpBtn = document.getElementById('agentLimitsHelpBtn');
        expect(helpBtn).toBeTruthy();
        expect(helpBtn.getAttribute('aria-expanded')).toBe('false');
        helpBtn.click();
        expect(helpBtn.getAttribute('aria-expanded')).toBe('true');
        expect(document.querySelector('.agent-info-help-wrap').classList.contains('is-open')).toBe(true);
        expect(document.querySelector('.agent-info-help-tip').textContent).toBe('agent_chat_limits_help_tip');

        const limitRows = Array.from(document.querySelectorAll('.agent-info-limit-row'));
        expect(limitRows.length).toBe(3);
        // Click Unlimited on Steps, Custom(30) on Duration, keep Global on Tokens.
        limitRows[0].querySelector('[data-limit-mode="unlimited"]').click();
        expect(document.getElementById('agentSessionMaxSteps').value).toBe('0');
        expect(document.getElementById('agentSessionMaxSteps').hidden).toBe(true);
        limitRows[1].querySelector('[data-limit-mode="custom"]').click();
        expect(document.getElementById('agentSessionMaxDuration').hidden).toBe(false);
        document.getElementById('agentSessionMaxDuration').value = '30';
        limitRows[2].querySelector('[data-limit-mode="global"]').click();
        document.getElementById('agentSessionLimitsApply').click();
        expect(app._agentState.harness.config.maxIterations).toBe(0);
        expect(app._agentState.harness.config.maxDurationMs).toBe(30 * 60000);
        expect(app._agentState.harness.config.maxRunTokens).toBe(0);

        // 3. watch_subscribe check_interval_ms fires non-terminal watch_checkin, and timeout_ms wakes with watch_timeout.
        vi.useFakeTimers();
        try {
            const received = [];
            const mockHarness = {
                sessionId: 'chat-wd-1',
                state: { running: false },
                goal: { text: 'watch build', status: 'waiting' },
                sendUserMessage: vi.fn((text) => {
                    received.push(text);
                    return Promise.resolve({ status: 'completed' });
                }),
                steer: vi.fn((text) => received.push(text)),
                _persist: vi.fn(async () => {}),
            };
            app._agentState.sessionId = 'chat-wd-1';
            app._agentState.harness = mockHarness;
            app._agentState.draftMeta = null;
            app._agentState.sessionMeta = { id: 'chat-wd-1', title: 'Watchdog Chat' };
            app.sessions = [{ id: 'sess-wd', name: 'claude-wd', device_id: 'd1', session_kind: 'acp', agent_state: 'thinking' }];
            app.terminals = { 'sess-wd': { isAcp: true, acpView: { agentState: 'thinking', transcript: { items: [] } } } };

            const reg = app._agentRegisterWatcher({
                chatId: 'chat-wd-1',
                sessionId: 'sess-wd',
                events: ['acp_turn_done', 'acp_error'],
                checkIntervalMs: 60000,
                timeoutMs: 150000,
                once: true,
                note: 'check progress',
            });
            expect(reg.check_interval_ms).toBe(60000);
            expect(app._agentListWatchers('chat-wd-1')[0].check_interval_ms).toBe(60000);

            // Advance 60s -> first watch_checkin fires, watcher stays alive, /goal reactivated.
            vi.advanceTimersByTime(60000);
            expect(received.length).toBe(1);
            expect(received[0]).toContain('[event: watch_checkin]');
            expect(received[0]).toContain('"checkin_count": 1');
            expect(mockHarness.goal.status).toBe('active');
            expect(app._agentListWatchers('chat-wd-1').length).toBe(1);

            // Advance another 60s (120s total) -> second watch_checkin fires, watcher still alive.
            vi.advanceTimersByTime(60000);
            expect(received.length).toBe(2);
            expect(received[1]).toContain('"checkin_count": 2');
            expect(app._agentListWatchers('chat-wd-1').length).toBe(1);

            // Advance remaining 30s (150s total) -> watch_timeout wakes Osan & unregisters watcher.
            vi.advanceTimersByTime(30000);
            expect(received.length).toBe(3);
            expect(received[2]).toContain('[event: watch_timeout]');
            expect(app._agentListWatchers('chat-wd-1').length).toBe(0);

            // Register another watcher and fire real acp_turn_done before checkin -> cancels timers cleanly.
            app._agentRegisterWatcher({
                chatId: 'chat-wd-1',
                sessionId: 'sess-wd',
                events: ['acp_turn_done'],
                checkIntervalMs: 60000,
                timeoutMs: 180000,
                once: true,
            });
            app._agentNotifySessionEvent('acp_state', 'sess-wd', { state: 'idle' });
            expect(received.length).toBe(4);
            expect(received[3]).toContain('[event: acp_turn_done]');
            expect(app._agentListWatchers('chat-wd-1').length).toBe(0);
            vi.advanceTimersByTime(200000);
            expect(received.length).toBe(4);
        } finally {
            vi.useRealTimers();
        }
    });

    it('18: moves Schedules to sidebar tabs with grouped run history, and supports in-session cron_create/list/delete + 5-field cron', async () => {
        const scheduleMod = await import('../../agent/schedule.js');
        window.__omtAgentSchedule = scheduleMod;
        localStorage.removeItem(scheduleMod.SCHEDULES_KEY);
        if (!navigator.locks) {
            Object.defineProperty(navigator, 'locks', {
                configurable: true,
                value: { request: (_n, _o, fn) => Promise.resolve((typeof _o === 'function' ? _o : fn)({ name: _n })) },
            });
        }

        // 1. 5-field cron parser sanity checks.
        const baseTs = new Date(2026, 5, 1, 8, 50, 0, 0).getTime(); // Mon 08:50 local
        expect(scheduleMod.nextCronFireAfter('*/15 * * * *', baseTs)).toBe(new Date(2026, 5, 1, 9, 0, 0, 0).getTime());
        expect(scheduleMod.nextCronFireAfter('30 9 * * 1-5', baseTs)).toBe(new Date(2026, 5, 1, 9, 30, 0, 0).getTime());
        expect(() => scheduleMod.parseCronExpr('bad cron')).toThrow();

        // 2. Sidebar dual tabs (Sessions | Schedules) + schedule runs grouped under schedule card (not polluting Chats).
        const app = makeApp();
        app._splitLayoutKey = () => 'acct-1';
        app.switchAgentView(true);
        const sched = await scheduleMod.saveSchedule(localStorage, {
            name: 'Nightly Check',
            prompt: 'check cluster health',
            spec: { kind: 'daily', time: '09:00', days: [1, 2, 3, 4, 5] },
            scope: { mode: 'scoped', deviceIds: [], sessionIds: [] },
            provider: 'p1',
            model: 'm1',
            approval: 'deny',
            enabled: true,
            account: 'acct-1',
            source: 'user',
        }, Date.now());
        app._agentState.sessions = [
            { id: 'chat-normal-1', title: 'Normal Chat', updated_at: 3000 },
            { id: 'chat-sched-run-1', title: 'Nightly Check', preview: 'All green', schedule_id: sched.id, origin: 'schedule', created_at: 2000, updated_at: 2000 },
            { id: 'chat-sched-adopted', title: 'Followed Up', schedule_id: null, origin: 'schedule', created_at: 1000, updated_at: 1000 },
        ];
        app._agentRenderSessionList();
        const chatRows = Array.from(document.querySelectorAll('#agentSessionList .agent-session-row')).map((r) => r.dataset.sessionId);
        expect(chatRows).toContain('chat-normal-1');
        expect(chatRows).toContain('chat-sched-adopted');
        expect(chatRows).not.toContain('chat-sched-run-1');
        expect(document.getElementById('agentScheduleTabBadge').hidden).toBe(false);
        expect(document.getElementById('agentScheduleTabBadge').textContent).toBe('1');

        // Switch to Schedules tab -> grouped run drawer appears under Nightly Check.
        document.getElementById('agentSidebarTabSchedules').click();
        expect(document.getElementById('agentSessionList').hidden).toBe(true);
        expect(document.getElementById('agentSchedulePane').hidden).toBe(false);
        const toggleBtn = document.querySelector('#agentSchedulePane .agent-schedule-runs-toggle');
        expect(toggleBtn).toBeTruthy();
        toggleBtn.click();
        expect(document.querySelectorAll('#agentSchedulePane .agent-schedule-run-item')).toHaveLength(1);

        // 3. In-session cron_create / cron_list / cron_delete tools + /goal waiting + unified watch/cron popover.
        vi.useFakeTimers();
        try {
            const received = [];
            const mockHarness = {
                sessionId: 'chat-cron-1',
                state: { running: false },
                goal: { text: 'monitor build', status: 'waiting' },
                sendUserMessage: vi.fn((text) => {
                    received.push(text);
                    return Promise.resolve({ status: 'completed' });
                }),
                steer: vi.fn((text) => received.push(text)),
                _persist: vi.fn(async () => {}),
            };
            app._agentState.sessionId = 'chat-cron-1';
            app._agentState.harness = mockHarness;
            const { createBuiltinTools } = await import('../../agent/tools.js');
            const tools = createBuiltinTools({ app, state: { createdSessions: new Map(), scope: { mode: 'all', deviceIds: [], sessionIds: [] } } });
            const ctx = { agent: { sessionId: 'chat-cron-1' } };

            const created = await tools.execute('cron_create', {
                interval_ms: 60000,
                max_runs: 2,
                note: 'check build logs',
            }, ctx);
            expect(created.ok).toBe(true);
            expect(created.result.cron_id).toMatch(/^cron-/);
            expect(document.getElementById('agentWatchBtn').hidden).toBe(false);
            expect(document.getElementById('agentWatchBtn').textContent).toContain('⏱');

            const listed = await tools.execute('cron_list', {}, ctx);
            expect(listed.ok).toBe(true);
            expect(listed.result.crons).toHaveLength(1);

            // First cron tick fires at 60s, reactivates /goal, stays active for 1 more run.
            vi.advanceTimersByTime(60000);
            expect(received).toHaveLength(1);
            expect(received[0]).toContain('[event: cron_tick]');
            expect(received[0]).toContain('check build logs');
            expect(mockHarness.goal.status).toBe('active');
            expect(app._agentListSessionCrons('chat-cron-1')).toHaveLength(1);

            // Second cron tick fires at 120s (final run) and auto-unregisters.
            vi.advanceTimersByTime(60000);
            expect(received).toHaveLength(2);
            expect(app._agentListSessionCrons('chat-cron-1')).toHaveLength(0);
            expect(document.getElementById('agentWatchBtn').hidden).toBe(true);

            // Create and cancel via cron_delete.
            const c2 = await tools.execute('cron_create', { delay_ms: 30000, note: 'cancel me' }, ctx);
            expect(c2.ok).toBe(true);
            const del = await tools.execute('cron_delete', { cron_id: c2.result.cron_id }, ctx);
            expect(del.ok).toBe(true);
            expect(del.result.removed).toBe(1);
            vi.advanceTimersByTime(60000);
            expect(received).toHaveLength(2);
        } finally {
            vi.useRealTimers();
            localStorage.removeItem(scheduleMod.SCHEDULES_KEY);
        }
    });

    it('19: renders live/replay [event: ...] as compact Event Card (not raw YOU bubble), copies Session ID via shell bridge, and supports full ACP queue/control ops', async () => {
        const app = makeApp();
        app.switchAgentView(true);

        // 1. Live [event: acp_turn_done] renders as .agent-event-card instead of a raw YOU user bubble.
        const rawEvent = [
            '[event: acp_turn_done] Watched session "demo-agent (dev1~sess-1)" on device "dev-box" triggered "acp_turn_done".',
            'Context note: demo-agent stage 1 complete.',
            '<tool_output source="event" untrusted="true">',
            JSON.stringify({ previous_state: 'thinking', state: 'idle', last_reply_snippet: 'Done!' }, null, 2),
            '</tool_output>',
            'Inspect the session if needed and proceed with the next authorized step.',
        ].join('\n');
        app._agentAppendUserLive(rawEvent, [{ type: 'text', text: rawEvent }]);
        expect(document.querySelector('#agentTranscript .agent-msg-user')).toBeNull();
        const card = document.querySelector('#agentTranscript .agent-event-card');
        expect(card).toBeTruthy();
        expect(card.dataset.eventType).toBe('acp_turn_done');
        expect(card.querySelector('.agent-event-target').textContent).toBe('demo-agent · dev-box');
        expect(card.querySelector('.agent-event-trans').textContent).toBe('thinking → idle');
        expect(card.querySelector('.agent-event-note').textContent).toBe('demo-agent stage 1 complete.');
        expect(card.querySelector('.agent-event-detail pre').textContent).not.toContain('<tool_output');

        // 2. Session ID Copy button uses __omtShellBridge.writeClipboardText (works in macOS WKWebView).
        const copied = [];
        window.__omtShellBridge = {
            writeClipboardText: vi.fn(async (_w, _info, { text }) => { copied.push(text); }),
        };
        app._agentState.sessionId = 'agent-copy-test-1';
        app._agentState.draftMeta = null;
        app._agentState.sessionMeta = { id: 'agent-copy-test-1', title: 'Copy Test' };
        document.getElementById('agentInfoBtn').click();
        const copyBtn = Array.from(document.querySelectorAll('#agentPopover .agent-info-copy-btn'))
            .find((b) => b.id !== 'agentInfoRenameBtn');
        expect(copyBtn).toBeTruthy();
        copyBtn.click();
        await Promise.resolve();
        await Promise.resolve();
        expect(copied).toEqual(['agent-copy-test-1']);
        delete window.__omtShellBridge;

        // 3. acp_session_read exposes queued_prompts + edit/goal/keep_alive; acp_session_control supports cancel_queued, send_queued_now, edit_last_message, respond_permission.
        const { createBuiltinTools } = await import('../../agent/tools.js');
        const sentPayloads = [];
        const acpView = {
            agentId: 'claude',
            agentName: 'Claude Code',
            agentState: 'thinking',
            cwd: '/repo',
            permissionMode: 'yolo',
            providerId: null,
            selectedModelId: 'opus',
            keepAlive: true,
            canEditLastMessage: true,
            editLastMessageMode: 'fork',
            activeGoal: { objective: 'ship v1', status: 'active' },
            queuedPrompts: [
                { queue_id: 'q-1', text: 'first queued', created_at_ms: 1000 },
                { queue_id: 'q-2', text: 'second queued', created_at_ms: 2000 },
            ],
            pendingPerms: new Map([['req-1', { requestId: 'req-1', title: 'Run bash', toolKind: 'execute', options: [{ optionId: 'allow_once', name: 'Allow', kind: 'allow_once' }] }]]),
            items: [],
            _renderQueueBar: vi.fn(),
        };
        const fakeApp = {
            sessions: [{ id: 'dev1~acp-1', name: 'demo-project', device_id: 'dev1', session_kind: 'acp', agent_state: 'thinking' }],
            terminals: { 'dev1~acp-1': { ws: { readyState: 1 }, e2eReady: true, isAcp: true, acpView } },
            _sendInput: vi.fn((_sid, payload, _ws, onSettled) => {
                sentPayloads.push(JSON.parse(payload));
                if (typeof onSettled === 'function') onSettled(true);
            }),
        };
        const tools = createBuiltinTools({
            app: fakeApp,
            state: { createdSessions: new Map(), scope: { mode: 'scoped', deviceIds: [], sessionIds: ['dev1~acp-1'] } },
        });
        const ctx = { agent: { sessionId: 'agent-copy-test-1' } };
        const snap = await tools.execute('acp_session_read', { session_id: 'dev1~acp-1' }, ctx);
        expect(snap.ok).toBe(true);
        expect(snap.result.queued_prompts).toHaveLength(2);
        expect(snap.result.queued_prompts[0].queue_id).toBe('q-1');
        expect(snap.result.can_edit_last_message).toBe(true);
        expect(snap.result.edit_last_message_mode).toBe('fork');
        expect(snap.result.keep_alive).toBe(true);
        expect(snap.result.pending_permissions[0].options[0].option_id).toBe('allow_once');

        // Withdraw q-1 cleanly via cancel_queued (no bogus follow-up prompt sent!).
        const cancelRes = await tools.execute('acp_session_control', {
            session_id: 'dev1~acp-1', action: 'cancel_queued', queue_id: 'q-1',
        }, ctx);
        expect(cancelRes.ok).toBe(true);
        expect(cancelRes.result.cancelled_ids).toEqual(['q-1']);
        expect(cancelRes.result.remaining_queued).toBe(1);
        expect(sentPayloads[0]).toEqual({ op: 'cancel_queued', queue_id: 'q-1' });

        // Prioritize remaining q-2 via send_queued_now.
        const prioRes = await tools.execute('acp_session_control', {
            session_id: 'dev1~acp-1', action: 'send_queued_now', queue_id: 'q-2',
        }, ctx);
        expect(prioRes.ok).toBe(true);
        expect(sentPayloads[1]).toEqual({ op: 'send_queued_now', queue_id: 'q-2' });

        // Fork-mode edit_last_message requires confirm_fork: true.
        const needConfirm = await tools.execute('acp_session_control', {
            session_id: 'dev1~acp-1', action: 'edit_last_message', value: 'revised prompt',
        }, ctx);
        expect(needConfirm.ok).toBe(false);
        const editOk = await tools.execute('acp_session_control', {
            session_id: 'dev1~acp-1', action: 'edit_last_message', value: 'revised prompt', confirm_fork: true,
        }, ctx);
        expect(editOk.ok).toBe(true);
        expect(sentPayloads[2].op).toBe('edit_last_message');
        expect(sentPayloads[2].confirm_fork).toBe(true);

        // Respond to pending permission request.
        const permRes = await tools.execute('acp_session_control', {
            session_id: 'dev1~acp-1', action: 'respond_permission', request_id: 'req-1', option_id: 'allow_once',
        }, ctx);
        expect(permRes.ok).toBe(true);
        expect(sentPayloads[3]).toEqual({ op: 'permission', request_id: 'req-1', option_id: 'allow_once', cancelled: false });
    });

    it('20: activates /goal immediately even while running and renders pinned Goal bar with Edit, Clear, and Hide controls', async () => {
        const app = makeApp();
        app.switchAgentView(true);
        const steered = [];
        const mockHarness = {
            sessionId: 'chat-goal-ui-1',
            state: { running: true },
            goal: null,
            _steerQueue: [],
            setGoal: vi.fn(async (t) => { mockHarness.goal = { text: t, status: 'active', rounds: 0 }; }),
            clearGoal: vi.fn(async () => { mockHarness.goal = null; }),
            steer: vi.fn((t) => { steered.push(t); mockHarness._steerQueue.push(t); }),
        };
        app._agentState.sessionId = 'chat-goal-ui-1';
        app._agentState.harness = mockHarness;

        const input = document.getElementById('agentInput');
        input.value = '/goal ship release v2 and verify all checks';
        await app._agentSend();
        expect(mockHarness.setGoal).toHaveBeenCalledWith('ship release v2 and verify all checks');
        expect(steered).toEqual(['ship release v2 and verify all checks']);
        const bar = document.getElementById('agentGoal');
        expect(bar.style.display).toBe('flex');
        expect(bar.querySelector('.agent-goal-body').textContent).toBe('ship release v2 and verify all checks');

        // Edit goal inline.
        bar.querySelector('[data-goal-action="edit"]').click();
        const editor = bar.querySelector('.agent-goal-editor');
        expect(editor).toBeTruthy();
        editor.value = 'updated release goal';
        bar.querySelector('[data-goal-action="save-edit"]').click();
        await Promise.resolve();
        await Promise.resolve();
        expect(mockHarness.setGoal).toHaveBeenLastCalledWith('updated release goal');
        expect(bar.querySelector('.agent-goal-body').textContent).toBe('updated release goal');

        // Minimize & restore.
        bar.querySelector('[data-goal-action="minimize"]').click();
        expect(bar.classList.contains('is-minimized')).toBe(true);
        bar.querySelector('[data-goal-action="restore"]').click();
        expect(bar.classList.contains('is-minimized')).toBe(false);

        // Clear goal with inline confirmation.
        bar.querySelector('[data-goal-action="clear"]').click();
        expect(bar.querySelector('[data-goal-action="confirm-clear"]')).toBeTruthy();
        bar.querySelector('[data-goal-action="confirm-clear"]').click();
        await Promise.resolve();
        await Promise.resolve();
        expect(mockHarness.clearGoal).toHaveBeenCalled();
        expect(bar.style.display).toBe('none');
    });

    it('21: Codex review regressions — chat switch draft isolation, steer preserves composer, bounded queue merge, token-limit tool pairing, revoked watcher & log scope isolation, delay maxRuns=1', async () => {
        const [{ AgentHarness, MAX_USER_ATTACHMENTS }, { createBuiltinTools, ToolRegistry }] = await Promise.all([
            import('../../agent/core.js'),
            import('../../agent/tools.js'),
        ]);

        // 1. Switching chats clears composer text & attachments; draft store saves attachments array.
        const draftMap = new Map();
        const savedPayloads = [];
        const prevAcpView = window.__omtAcpView;
        window.__omtAcpView = {
            getAcpDraftStore: () => ({
                save: async (k, v) => { savedPayloads.push(v); draftMap.set(k, v); },
                load: async (k) => draftMap.get(k) || null,
                remove: async (k) => { draftMap.delete(k); },
            }),
        };
        const app = makeApp();
        app.switchAgentView(true);
        const input = document.getElementById('agentInput');
        app._agentState.sessionId = 'chat-draft-A';
        input.value = 'draft for A';
        app._agentState.attachments = [{ kind: 'file', name: 'a.txt', text: 'hello' }];
        await app._agentSaveDraftNow('chat-draft-A');
        expect(Array.isArray(savedPayloads[0])).toBe(true);
        const mkHarness = (sid) => ({
            sessionId: sid,
            messages: [],
            scope: { mode: 'scoped', deviceIds: [], sessionIds: [] },
            state: { plan: [] },
            goal: null,
        });
        app._agentShowActiveChat(mkHarness('chat-draft-B'), { id: 'chat-draft-B', title: 'Chat B' });
        await new Promise((r) => setTimeout(r, 10));
        expect(input.value).toBe('');
        expect(app._agentState.attachments).toEqual([]);
        app._agentShowActiveChat(mkHarness('chat-draft-A'), { id: 'chat-draft-A', title: 'Chat A' });
        await new Promise((r) => setTimeout(r, 10));
        expect(input.value).toBe('draft for A');
        expect(app._agentState.attachments).toHaveLength(1);
        expect(app._agentState.attachments[0].name).toBe('a.txt');
        window.__omtAcpView = prevAcpView;

        // 2. onSteer callback does NOT clear user typing in composer via _agentFlashInput().
        const onSteerBlock = panelSource.split('onSteer:')[1].split('onPlan:')[0];
        expect(onSteerBlock).not.toContain('_agentFlashInput');
        expect(onSteerBlock).toContain('_agentSetQueueStatus');

        // 3. Queue merge respects MAX_USER_ATTACHMENTS and leaves overflow queued.
        const mkAtt = (i) => ({ kind: 'file', name: `f${i}.txt`, text: `body-${i}` });
        const qHarness = new AgentHarness({
            app: {},
            registry: { list: () => [], definitions: () => [] },
            profile: { id: 'p1', protocol: 'openai', model: 'm1', base_url: 'https://api.example.com/v1' },
            transportFor: () => ({ kind: 'direct' }),
            stream: async () => ({ blocks: [{ type: 'text', text: 'ok' }], stop_reason: 'end_turn' }),
        });
        const half = Math.ceil(MAX_USER_ATTACHMENTS / 2);
        qHarness.steer('msg-1', Array.from({ length: half }, (_, i) => mkAtt(i)));
        qHarness.steer('msg-2', Array.from({ length: MAX_USER_ATTACHMENTS - half + 1 }, (_, i) => mkAtt(100 + i)));
        const drained1 = qHarness.drainSteerQueue({ mergeAll: true });
        expect(drained1.text).toBe('msg-1');
        expect(drained1.attachments).toHaveLength(half);
        expect(qHarness.listSteerQueue()).toHaveLength(1);

        // 4. Token-limit stop emits synthetic cancelled tool_result blocks for every unexecuted tool_use.
        let rounds = 0;
        const limReg = new ToolRegistry();
        limReg.register({
            name: 'noop',
            description: 'noop',
            risk: 'readonly',
            input_schema: { type: 'object', properties: {} },
            async run() { return { ok: true }; },
        });
        const limitHarness = new AgentHarness({
            app: {},
            registry: limReg,
            profile: { id: 'p1', protocol: 'openai', model: 'm1', base_url: 'https://api.example.com/v1' },
            transportFor: () => ({ kind: 'direct' }),
            config: { maxIterations: 0, maxRunTokens: 100 },
            stream: async ({ tools }) => {
                rounds += 1;
                if (!tools.length) {
                    return { blocks: [{ type: 'text', text: 'wrapped up' }], stop_reason: 'end_turn', usage: { input_tokens: 10, output_tokens: 5 } };
                }
                return {
                    blocks: [{ type: 'tool_use', id: 'tu-' + rounds, name: 'noop', input: {} }],
                    stop_reason: 'tool_use',
                    usage: { input_tokens: 80, output_tokens: 40 },
                };
            },
        });
        const limRes = await limitHarness.sendUserMessage('hit cap on first tool round');
        expect(limRes.status).toBe('token_limit');
        const pairedToolResult = limitHarness.messages.find(
            (m) => m.role === 'user' && m.blocks.some((b) => b.type === 'tool_result' && b.tool_use_id === 'tu-1'),
        );
        expect(pairedToolResult).toBeTruthy();

        // 5. omt_console_logs drops logs mentioning unauthorized sibling sessions on the same device.
        const scopedState = {
            createdSessions: new Map(),
            scope: { mode: 'scoped', deviceIds: [], sessionIds: ['dev1~sess-A'] },
        };
        const logApp = {
            sessions: [
                { id: 'dev1~sess-A', name: 'alpha', device_id: 'dev1', session_kind: 'acp' },
                { id: 'dev1~sess-B', name: 'beta', device_id: 'dev1', session_kind: 'acp' },
            ],
            devices: [{ id: 'dev1', name: 'mac' }],
            terminals: {},
            _agentState: { sessionId: 'chat-log-1' },
        };
        const prevOmtDebug = globalThis.__omtDebug;
        globalThis.__omtDebug = {
            entries: [
                { level: 'error', msg: 'error in dev1~sess-B secret details' },
                { level: 'error', msg: 'error in dev1~sess-A ok' },
            ],
        };
        try {
            const scopedTools = createBuiltinTools({ app: logApp, state: scopedState });
            const logRes = await scopedTools.execute('omt_console_logs', { level: 'error' });
            expect(logRes.ok).toBe(true);
            expect(logRes.result.entries.map((e) => e.msg || e.text)).toEqual(['error in dev1~sess-A ok']);
            expect(logRes.result.dropped_by_scope).toBe(1);
        } finally {
            globalThis.__omtDebug = prevOmtDebug;
        }

        // 6. Revoked watcher stops delivering & delay schedule clamps maxRuns to 1.
        app._agentState.sessionId = 'chat-w-scope';
        const watchSteer = vi.fn();
        app._agentState.harness = {
            sessionId: 'chat-w-scope',
            state: {
                running: true,
                scope: { mode: 'scoped', deviceIds: [], sessionIds: ['dev1~sess-ok'] },
                createdSessions: new Map(),
            },
            steer: watchSteer,
        };
        app._agentRegisterWatcher({ chatId: 'chat-w-scope', sessionId: 'dev1~sess-ok', events: ['acp_turn_done'], once: false });
        app._agentState.harness.state.scope = { mode: 'scoped', deviceIds: [], sessionIds: [] };
        app._agentNotifySessionEvent('dev1~sess-ok', 'acp_turn_done', { summary: 'secret' });
        expect(watchSteer).not.toHaveBeenCalled();

        const delayCron = app._agentRegisterSessionCron({
            chatId: 'chat-w-scope',
            delayMs: 30000,
            maxRuns: 10,
            note: 'once only',
        });
        expect(delayCron.max_runs).toBe(1);
        app._agentUnregisterSessionCron(delayCron.cron_id);
    });

    it('renders compact narrow-screen labels inside header capsules while preserving full labels and container-query switch', () => {
        const app = makeApp();
        app.switchAgentView(true);
        app._agentState.sessionId = 'chat-narrow-pills';
        app._agentState.harness = {
            sessionId: 'chat-narrow-pills',
            yolo: true,
            sessionYolo: false,
            state: { running: false, scope: { mode: 'scoped', deviceIds: ['d1', 'd2'], sessionIds: ['s1', 's2'] } },
        };

        app._agentRenderPermPill();
        const permBtn = document.getElementById('agentPermBtn');
        expect(permBtn.querySelector('.osan-pill-full').textContent).toBe('agent_perm_mode_all');
        expect(permBtn.querySelector('.osan-pill-compact').textContent).toBe('agent_perm_mode_all_short');
        expect(permBtn.querySelector('.osan-pill-compact').getAttribute('aria-hidden')).toBe('true');
        expect(permBtn.getAttribute('aria-label')).toBe('agent_perm_mode_title: agent_perm_mode_all');

        app._agentRenderScopeBadge({ mode: 'scoped', deviceIds: ['d1', 'd2'], sessionIds: ['s1', 's2'] });
        const scopeBtn = document.getElementById('agentScopeBtn');
        expect(scopeBtn.querySelector('.osan-pill-full').textContent).toContain('osan_scope_pill_scoped');
        expect(scopeBtn.querySelector('.osan-pill-compact').textContent).toBe('🔒 4');

        app._agentRenderScopeBadge({ mode: 'all', deviceIds: [], sessionIds: [] });
        expect(scopeBtn.querySelector('.osan-pill-compact').textContent).toContain('osan_scope_pill_all_short');

        app._agentRegisterWatcher({
            chatId: 'chat-narrow-pills',
            sessionId: 'dev1~s1',
            events: ['acp_turn_done'],
            once: true,
        });
        const cron = app._agentRegisterSessionCron({
            chatId: 'chat-narrow-pills',
            delayMs: 60000,
            note: 'check build',
        });
        const watchBtn = document.getElementById('agentWatchBtn');
        expect(watchBtn.hidden).toBe(false);
        expect(watchBtn.querySelector('.osan-pill-full').textContent).toContain('agent_watch_badge');
        expect(watchBtn.querySelector('.osan-pill-full').textContent).toContain('agent_cron_badge');
        expect(watchBtn.querySelector('.osan-pill-compact').textContent).toBe('👁 1 · ⏱ 1');
        app._agentUnregisterSessionCron(cron.cron_id);

        expect(stylesSource).toMatch(/container-name:\s*agent-chat-header/);
        expect(stylesSource).toMatch(/@container\s+agent-chat-header\s*\(max-width:\s*600px\)/);
        expect(stylesSource).toMatch(/\.osan-scope-btn\s+\.osan-pill-full\s*\{\s*display:\s*none;\s*\}/);
        expect(stylesSource).toMatch(/\.osan-scope-btn\s+\.osan-pill-compact\s*\{\s*display:\s*inline;\s*\}/);
    });
});
