// @vitest-environment jsdom
import { describe, it, expect, beforeEach, vi } from 'vitest';
import { readFileSync } from 'fs';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';
import * as providerMod from '../../agent/provider.js';
import * as coreMod from '../../agent/core.js';
import * as toolsMod from '../../agent/tools.js';
import * as storeMod from '../../agent/store.js';
import * as permMod from '../../agent/perm.js';

const __dirname = dirname(fileURLToPath(import.meta.url));
const JS_DIR = join(__dirname, '..', '..');

function loadMixinClass(filename) {
    const src = readFileSync(join(JS_DIR, filename), 'utf-8');
    const Ctor = new Function(`return class Mixin {\n${src}\n};`)();
    return Ctor;
}

describe('B1: per-window Osan state persistence & graceful stale session fallback', () => {
    const AgentPanelMixin = loadMixinClass('agent_panel.js');

    beforeEach(() => {
        localStorage.clear();
        sessionStorage.clear();
        document.body.className = '';
        delete window.__OMT_WINDOW_LABEL__;
        delete window.__OMT_NORMAL_WINDOW__;
    });

    function makeWinApp({ label = 'main', splitLayout = null, ownWindow = false, profileId = 'default' } = {}) {
        const app = new AgentPanelMixin();
        app._shellInfo = { desktop_shell: true, agent_window: true, profile: { id: profileId } };
        app._agentEnabled = () => true;
        app._agentInOwnWindow = () => ownWindow;
        app._agentPlacement = () => 'dock';
        app._agentDocked = false;
        app._agentState = {
            sessionId: null,
            sessions: [],
            sidebarTab: 'sessions',
        };
        app._splitView = splitLayout ? { layoutId: splitLayout } : null;
        app.switchAgentView = vi.fn((show) => { app._switchedTo = show; });
        app._agentSwitchSession = vi.fn(async (id) => { app._agentState.sessionId = id; return true; });
        app._agentRestoreDraftFor = vi.fn(async () => {});
        app._agentRecoverInterruptedSessions = vi.fn(async () => {});
        app._agentSwitchSidebarTab = vi.fn();
        app.showToast = vi.fn();
        app._agentT = (k, vars) => (vars && vars.name ? `${k}:${vars.name}` : k);
        window.__OMT_WINDOW_LABEL__ = label;
        return app;
    }

    it('isolates Osan open/session/dockWidth per window so one window never opens Osan in all windows', () => {
        // Window 1 (main) opens Osan docked on chat-A with 520px width.
        const winMain = makeWinApp({ label: 'main' });
        winMain._agentDocked = true;
        winMain._agentDockWidthPx = 520;
        winMain._agentState.sessionId = 'chat-A';
        winMain._agentState.sessions = [{ id: 'chat-A', title: 'Alpha Chat' }];
        winMain._agentSaveUiState();

        // Window 2 (split layout S1) never opened Osan.
        const winSplit = makeWinApp({ label: 'terminal-split-2-s1', splitLayout: 's1' });
        winSplit._agentMaybeRestoreOpenOnStartup();
        expect(winSplit.switchAgentView).not.toHaveBeenCalled();

        // Window 3 (terminal-2) had Osan open in page mode on chat-B.
        const win2 = makeWinApp({ label: 'terminal-2' });
        document.body.classList.add('agent-mode');
        win2._agentState.sessionId = 'chat-B';
        win2._agentState.sessions = [{ id: 'chat-B', title: 'Beta Chat' }];
        win2._agentSaveUiState();
        document.body.classList.remove('agent-mode');

        // On restart, main restores dock + 520px + chat-A; terminal-2 restores page + chat-B; split S1 stays closed!
        const mainRestart = makeWinApp({ label: 'main' });
        mainRestart._agentMaybeRestoreOpenOnStartup();
        expect(mainRestart.switchAgentView).toHaveBeenCalledWith(true);
        expect(mainRestart._agentLocalPlacement).toBe('dock');
        expect(mainRestart._agentDockWidthPx).toBe(520);
        expect(mainRestart._agentReadUiState().lastSessionId).toBe('chat-A');

        const win2Restart = makeWinApp({ label: 'terminal-2' });
        win2Restart._agentMaybeRestoreOpenOnStartup();
        expect(win2Restart.switchAgentView).toHaveBeenCalledWith(true);
        expect(win2Restart._agentLocalPlacement).toBe('page');
        expect(win2Restart._agentReadUiState().lastSessionId).toBe('chat-B');

        const splitRestart = makeWinApp({ label: 'terminal-split-2-s1', splitLayout: 's1' });
        splitRestart._agentMaybeRestoreOpenOnStartup();
        expect(splitRestart.switchAgentView).not.toHaveBeenCalled();
    });

    it('gracefully notifies instead of hijacking another session when the previously bound Osan session is gone', async () => {
        const win = makeWinApp({ label: 'terminal-3' });
        win._agentDocked = true;
        win._agentState.sessionId = 'chat-deleted';
        win._agentState.sessions = [{ id: 'chat-deleted', title: 'Old Deleted Task' }];
        win._agentSaveUiState();

        const restarted = makeWinApp({ label: 'terminal-3' });
        restarted._agentState.sessions = [{ id: 'chat-unrelated', title: 'Unrelated' }];
        await restarted._agentRestoreSessionOnInit();

        expect(restarted._agentSwitchSession).not.toHaveBeenCalled();
        expect(restarted._agentRestoreDraftFor).toHaveBeenCalledWith('__new__');
        expect(restarted.showToast).toHaveBeenCalledWith('agent_session_restore_missing:Old Deleted Task', 5000);
    });
});

describe('B2: Osan settings tabbed layout, cross-tab search, danger emphasis & diagnostics baseline', () => {
    const AgentPanelMixin = loadMixinClass('agent_panel.js');

    beforeEach(() => {
        localStorage.clear();
        sessionStorage.clear();
        document.body.innerHTML = '<div id="settingsContent" class="agent-settings"></div>';
        window.__omtAgentTools = toolsMod;
        window.__omtAgentStore = storeMod;
        window.__omtAgentPerm = { loadYolo: () => false, saveYolo: () => {} };
        window.__omtAgentCore = coreMod;
        window.__OMT_WEB_ASSETS_VERSION__ = '5.12.1';
    });

    function mountSettingsApp() {
        const app = new AgentPanelMixin();
        app._shellInfo = {
            desktop_shell: true,
            platform: 'macos',
            omtn_version: '5.12.2-beta.4',
            page_sessions: true,
            agent_window: true,
            agent: { secrets: true, http: true, http_cancel: true, fs: true, mcp: true, bash: true },
        };
        app._omtaCurrentVersion = '5.12.2-beta.4';
        app._agentState = { inited: true, sessionId: null, sessions: [], sidebarTab: 'sessions' };
        app._agentT = (k, vars) => (vars && vars.count !== undefined ? `${k}:${vars.count}` : k);
        app._agentEnsureInited = () => true;
        app._agentRenderGrants = async () => {};
        app._agentRenderMcpServers = async () => {};
        app._agentRenderPlugins = async () => {};
        app._agentRefreshKeyState = async () => {};
        app._agentRenderMemorySection = (host) => {
            const s = document.createElement('section');
            s.className = 'agent-settings-section agent-memory-section';
            s.innerHTML = '<h4>Memory</h4>';
            host.appendChild(s);
        };
        const host = document.getElementById('settingsContent');
        app._agentRenderAgentSettingsInto(host);
        return { app, host };
    }

    it('renders all 6 tabs, preserves active tab across re-renders, marks dangerous sections, and searches across tabs', () => {
        const { app, host } = mountSettingsApp();
        const tabs = [...host.querySelectorAll('[data-osan-settings-tab]')].map((b) => b.dataset.osanSettingsTab);
        expect(tabs).toEqual(['basic', 'tools', 'workspace', 'automation', 'appearance', 'diagnostics']);

        // Basic active by default, others hidden.
        expect(host.querySelector('#osan-settings-tab-basic').hidden).toBe(false);
        expect(host.querySelector('#osan-settings-tab-tools').hidden).toBe(true);
        expect(host.querySelector('#osan-settings-tab-diagnostics').hidden).toBe(true);

        // Dangerous items have visual danger emphasis + risk badge.
        expect(host.querySelector('.agent-permission-section').classList.contains('osan-danger-section')).toBe(true);
        expect(host.querySelectorAll('.osan-risk-badge').length).toBeGreaterThanOrEqual(2);
        expect(host.querySelector('.agent-tool-item-row.is-danger-tool')).toBeTruthy();

        // Diagnostics tab shows omtn_version and web_assets_baseline clearly.
        host.querySelector('[data-osan-settings-tab="diagnostics"]').click();
        expect(host.querySelector('#osan-settings-tab-diagnostics').hidden).toBe(false);
        expect(host.querySelector('#osan-settings-tab-diagnostics').textContent).toContain('5.12.2-beta.4');
        expect(host.querySelector('#osan-settings-tab-diagnostics').textContent).toContain('web_assets_baseline');

        // Re-rendering preserves the remembered tab instead of jumping back to basic.
        host.innerHTML = '';
        app._agentRenderAgentSettingsInto(host);
        expect(host.querySelector('#osan-settings-tab-diagnostics').hidden).toBe(false);
        expect(host.querySelector('#osan-settings-tab-basic').hidden).toBe(true);

        // Cross-tab search finds `page_dom_snapshot` inside Tools tab even while on Diagnostics.
        const search = host.querySelector('#agentSettingsSearch');
        search.value = 'page_dom_snapshot';
        search.dispatchEvent(new Event('input'));
        expect(host.querySelector('#osan-settings-tab-tools').hidden).toBe(false);
        expect(host.querySelector('#osan-settings-tab-diagnostics').hidden).toBe(true);
        expect(host.querySelector('.agent-tool-item-row.is-search-hit')?.textContent).toContain('page_dom_snapshot');

        // Clearing search returns to the remembered tab (`diagnostics`).
        search.value = '';
        search.dispatchEvent(new Event('input'));
        expect(host.querySelector('#osan-settings-tab-diagnostics').hidden).toBe(false);
        expect(host.querySelector('#osan-settings-tab-tools').hidden).toBe(true);
    });
});

describe('B3: reproducible 10-turn cache telemetry & web_assets_baseline clarity', () => {
    it('tracks 10-turn cache_read_tokens / input_tokens and verifies prefix stability with 0 prefix changes', () => {
        const reg = toolsMod.createBuiltinTools({
            app: {
                _shellInfo: { omtn_version: '5.12.2-beta.4', platform: 'macos', desktop_shell: true, page_sessions: true, agent: { bash: true } },
                _omtaCurrentVersion: '5.12.2-beta.4',
            },
            state: { createdSessions: new Map(), plan: [] },
        });
        const harness = new coreMod.AgentHarness({
            profile: { id: 'p1', name: 'Relay Claude', protocol: 'anthropic', base_url: 'https://relay.example.com/v1', model: 'claude-sonnet-4-5' },
            registry: reg,
            deps: { provider: providerMod, store: storeMod, perm: permMod },
            app: { _shellInfo: { desktop_shell: true, platform: 'macos', omtn_version: '5.12.2-beta.4' } },
            state: { createdSessions: new Map(), plan: [] },
        });
        const sys = harness._systemPrompt();
        const defs = reg.defs(harness._effectiveAllowedTools());
        // Tools are sorted alphabetically for deterministic prefix serialization.
        const names = defs.map((d) => d.name);
        expect(names).toEqual(names.slice().sort((a, b) => a.localeCompare(b)));

        // Simulate 10 consecutive turns (turn 1 warms cache, turns 2..10 hit 98% cache).
        for (let i = 0; i < 10; i += 1) {
            harness._noteRequestPrefix(sys, defs);
            harness._noteUsage({
                input_tokens: 10000 + i * 200,
                output_tokens: 150,
                cache_read_tokens: i === 0 ? 0 : Math.round((10000 + i * 200) * 0.98),
            });
        }
        const status = harness.selfStatus();
        expect(status.cache_stats.prompt_cache_markers).toBe(true);
        expect(status.cache_stats.prefix_changes).toBe(0);
        expect(status.cache_stats.prefix_fingerprint).toMatch(/^[0-9a-f]{8}$/);
        expect(status.cache_stats.recent_turns.length).toBe(10);
        expect(status.cache_stats.recent_10_hit_rate_pct).toBeGreaterThan(85);
    });

    it('exposes web_assets_baseline, note, omtn_version, and omta_version in osan_status and omt_diagnose', async () => {
        globalThis.__OMT_WEB_ASSETS_VERSION__ = '5.12.1';
        const app = {
            _shellInfo: { omtn_version: '5.12.2-beta.4', platform: 'macos', desktop_shell: true, page_sessions: true, agent: { bash: true } },
            _omtaCurrentVersion: '5.12.2-beta.4',
            allDevices: [],
            sessions: [],
        };
        const reg = toolsMod.createBuiltinTools({ app, state: { createdSessions: new Map(), plan: [] } });
        const st = await reg.execute('osan_status', {}, { scope: { mode: 'all', deviceIds: [], sessionIds: [] } });
        expect(st.ok).toBe(true);
        expect(st.result.host.web_assets_baseline).toBe('5.12.1');
        expect(st.result.host.web_assets_source).toBe('ota');
        expect(st.result.host.web_assets_version).toBe('5.12.2-beta.4');
        expect(st.result.host.omtn_version).toBe('5.12.2-beta.4');
        expect(st.result.host.omta_version).toBe('5.12.2-beta.4');
        expect(st.result.host.web_assets_baseline_note).toContain('baseline');

        const diag = await reg.execute('omt_diagnose', {}, { scope: { mode: 'all', deviceIds: [], sessionIds: [] } });
        expect(diag.ok).toBe(true);
        expect(diag.result.app.web_assets_baseline).toBe('5.12.1');
        expect(diag.result.app.web_assets_source).toBe('ota');
        expect(diag.result.app.web_assets_version).toBe('5.12.2-beta.4');
        expect(diag.result.app.omtn_version).toBe('5.12.2-beta.4');
        expect(diag.result.app.omta_version).toBe('5.12.2-beta.4');

        // Bundled .app fallback (no OTA override) explicitly reports web_assets_source = 'bundled'
        app._omtaSource = 'bundled';
        app._omtaCurrentVersion = '5.13.0-beta.4';
        globalThis.__OMT_WEB_ASSETS_VERSION__ = '5.13.0-beta.4';
        const stBundled = await reg.execute('osan_status', {}, { scope: { mode: 'all', deviceIds: [], sessionIds: [] } });
        expect(stBundled.result.host.web_assets_source).toBe('bundled');
        expect(stBundled.result.host.web_assets_version).toBe('5.13.0-beta.4');
        const diagBundled = await reg.execute('omt_diagnose', {}, { scope: { mode: 'all', deviceIds: [], sessionIds: [] } });
        expect(diagBundled.result.app.web_assets_source).toBe('bundled');
        expect(diagBundled.result.app.web_assets_version).toBe('5.13.0-beta.4');
        globalThis.__OMT_WEB_ASSETS_VERSION__ = '5.12.1';
    });
});

describe('Bug 1 & Bug 2: Page Session create -> session_list -> page_dom_snapshot, cross-window isolation & restart recovery', () => {
    const PageSessionsMixin = loadMixinClass('page_sessions.js');

    beforeEach(() => {
        localStorage.clear();
        sessionStorage.clear();
    });

    function makePageApp(invokeImpl) {
        const app = new PageSessionsMixin();
        app._shellInfo = { desktop_shell: true, page_sessions: true, profile: { id: 'default' } };
        app.sessions = [];
        app.terminals = {};
        app.renderSessionList = vi.fn();
        app._renderSplitChrome = vi.fn();
        window.__omtShellBridge = {
            invokeCommand: () => invokeImpl,
        };
        app._initPageSessions();
        return app;
    }

    it('contract: immediately after page_session_create, session_list sees it and page_dom_snapshot succeeds without cross-window clobber', async () => {
        const opened = new Set();
        const invoke = vi.fn(async (cmd, args) => {
            if (cmd === 'page_session_open') {
                opened.add(args.pageId);
                return { page_id: args.pageId, visible: !!args.bounds?.visible };
            }
            if (cmd === 'page_session_action' && args.action === 'dom_snapshot') {
                return {
                    ok: true,
                    snapshot_id: 'snap_1',
                    url: 'https://example.com',
                    title: 'Example Domain',
                    nodes: [{ tag: 'h1', text: 'Example Domain', selector: 'h1', visible: true }],
                    interactive: [],
                };
            }
            if (cmd === 'page_session_close') {
                opened.delete(args.pageId);
                return {};
            }
            return { ok: true };
        });

        const app1 = makePageApp(invoke);
        const state1 = {
            createdSessions: new Map(),
            plan: [],
            scope: { mode: 'scoped', deviceIds: [], sessionIds: ['acp-1'] },
        };
        const reg1 = toolsMod.createBuiltinTools({ app: app1, state: state1 });
        const ctx1 = { scope: state1.scope };

        // 1) Create hidden ephemeral page session
        const cr = await reg1.execute('page_session_create', {
            url: 'https://example.com',
            name: 'probe-bg',
            visible: false,
            partition: 'ephemeral',
            viewport: { width: 1024, height: 720 },
        }, ctx1);
        expect(cr.ok).toBe(true);
        const sid = cr.result.session_id;
        expect(sid).toMatch(/^page_/);
        expect(cr.result.native_webview_supported).toBe(true);
        expect(opened.has(sid)).toBe(true);

        // 2) Immediately check session_list() -> MUST contain sid!
        const listed = await reg1.execute('session_list', {}, ctx1);
        expect(listed.ok).toBe(true);
        const found = listed.result.sessions.find((s) => s.id === sid);
        expect(found).toBeTruthy();
        expect(found.session_kind).toBe('page');
        expect(found.visible).toBe(false);
        expect(found.partition).toBe('ephemeral');

        // 3) Immediately call page_dom_snapshot() -> MUST succeed!
        const dom = await reg1.execute('page_dom_snapshot', { session_id: sid }, ctx1);
        expect(dom.ok).toBe(true);
        expect(dom.result.title).toBe('Example Domain');

        // 4) Simulate a second concurrent window creating & closing another page session
        const app2 = makePageApp(invoke);
        // Simulate stale pre-creation state in Window 2 before atomic upsert fix
        app2._pageSessionsById = new Map();
        const other = await app2.createPageSession({ url: 'https://example.org', visible: false, partition: 'ephemeral' });
        await app2.deletePageSession(other.id);

        // Window 1's page session MUST still exist in localStorage and remain accessible!
        const storedAfter = JSON.parse(localStorage.getItem('omt_page_sessions_v1') || '[]');
        expect(storedAfter.some((p) => p.id === sid)).toBe(true);
        expect(app1._isPageSession(sid)).toBe(true);
    });

    it('Bug 2: after restart, ephemeral page sessions surface as expired+recoverable and persistent hidden pages as hibernated+recoverable', async () => {
        const invoke = vi.fn(async (cmd, args) => {
            if (cmd === 'page_session_open') return { page_id: args.pageId };
            if (cmd === 'page_session_action') return { ok: true, snapshot_id: 's2', title: 'Restored', nodes: [] };
            return {};
        });
        const appBefore = makePageApp(invoke);
        const ephem = await appBefore.createPageSession({
            url: 'https://example.com', name: 'ephem-worker', visible: false, partition: 'ephemeral',
        });
        const persist = await appBefore.createPageSession({
            url: 'https://gemini.google.com/app', name: 'gemini-bg', visible: false, partition: 'default',
        });

        // Simulate full app restart (new instance, fresh in-memory state, persisted localStorage)
        const appAfter = makePageApp(invoke);
        const stateAfter = {
            createdSessions: new Map(),
            plan: [],
            scope: { mode: 'all', deviceIds: [], sessionIds: [] },
        };
        const regAfter = toolsMod.createBuiltinTools({ app: appAfter, state: stateAfter });
        const listed = await regAfter.execute('session_list', {}, { scope: stateAfter.scope });
        expect(listed.ok).toBe(true);

        const ephemRow = listed.result.sessions.find((s) => s.id === ephem.id);
        expect(ephemRow).toBeTruthy();
        expect(ephemRow.status).toBe('expired');
        expect(ephemRow.page_state).toBe('expired_after_restart');
        expect(ephemRow.recoverable).toBe(true);

        const persistRow = listed.result.sessions.find((s) => s.id === persist.id);
        expect(persistRow).toBeTruthy();
        expect(persistRow.status).toBe('hibernated');
        expect(persistRow.page_state).toBe('hibernated');
        expect(persistRow.recoverable).toBe(true);

        // Calling page_dom_snapshot wakes the hibernated session seamlessly
        const woken = await regAfter.execute('page_dom_snapshot', { session_id: persist.id }, { scope: stateAfter.scope });
        expect(woken.ok).toBe(true);
        expect(woken.result.title).toBe('Restored');
    });
});

describe('Bug 3: omt_console_logs relaxed scope filter preserves unattributed logs and reports dropped_by_scope', () => {
    it('keeps matched-scope and unattributed logs (with attribution_unknown:true) while dropping foreign-session logs', async () => {
        globalThis.__omtDebug = {
            entries: [
                { level: 'error', text: '[acp] dragon-ball screenshot tool failed' },
                { level: 'error', sessionId: 'foreign-sess-1', text: 'secret error on unauthorized session' },
                { level: 'error', text: 'crash on foreign-sess-1 in background' },
                { level: 'error', text: '[omt-page-error] TypeError: Cannot read properties of null' },
            ],
        };
        const app = {
            sessions: [
                { id: 'auth-sess-1', name: 'dragon-ball', device_id: 'dev-auth-1', session_kind: 'acp' },
                { id: 'foreign-sess-1', name: 'other-secret', device_id: 'dev-foreign-1', session_kind: 'acp' },
            ],
            allDevices: [
                { id: 'dev-auth-1', name: 'laptop-a' },
                { id: 'dev-foreign-1', name: 'prod-box' },
            ],
        };
        const scope = { mode: 'scoped', deviceIds: [], sessionIds: ['auth-sess-1'] };
        const reg = toolsMod.createBuiltinTools({ app, state: { createdSessions: new Map(), plan: [], scope } });
        const res = await reg.execute('omt_console_logs', { level: 'error' }, { scope });
        expect(res.ok).toBe(true);
        expect(res.result.total_buffered_unfiltered).toBe(4);
        expect(res.result.dropped_by_scope).toBe(2);
        expect(res.result.returned).toBe(2);
        expect(res.result.entries[0].text).toContain('dragon-ball');
        expect(res.result.entries[0].attribution_unknown).toBeUndefined();
        expect(res.result.entries[1].text).toContain('[omt-page-error]');
        expect(res.result.entries[1].attribution_unknown).toBe(true);
        delete globalThis.__omtDebug;
    });
});

describe('Bug 4: Osan panel queue UI reuses ACP queue card UI with expand, edit, insert, merge, and cancel', () => {
    const AgentPanelMixin = loadMixinClass('agent_panel.js');

    beforeEach(() => {
        document.body.innerHTML = `
            <div id="agentQueueStatus" class="acp-queue-bar agent-queue-bar" hidden></div>
            <textarea id="agentInput"></textarea>
        `;
    });

    it('renders ACP-aligned queue cards with expand, prioritize, merge, edit-recall, and cancel', () => {
        const harness = new coreMod.AgentHarness({
            profile: { id: 'p1', name: 'Test', protocol: 'anthropic', base_url: 'https://api.anthropic.com', model: 'claude' },
            registry: new toolsMod.ToolRegistry(),
            deps: { provider: providerMod, store: storeMod, perm: permMod },
            app: {},
            state: { createdSessions: new Map(), plan: [] },
        });
        harness.state.running = true;
        harness.steer('First long queued instruction that definitely exceeds thirty-six characters\nwith a second line');
        harness.steer('Second urgent note');

        const app = new AgentPanelMixin();
        app._agentCurrentHarness = () => harness;
        app._agentState = { attachments: [] };
        app._agentResizeInput = vi.fn();
        app._agentScheduleSaveDraft = vi.fn();
        app._agentRenderAttachments = vi.fn();
        app._agentT = (k, vars) => (vars && vars.n !== undefined ? `${k}:${vars.n}` : k);

        app._agentSetQueueStatus();
        const bar = document.getElementById('agentQueueStatus');
        expect(bar.hidden).toBe(false);
        expect(bar.querySelector('.acp-queue-header')).toBeTruthy();
        expect(bar.querySelector('.acp-queue-insert-all-btn')).toBeTruthy();
        expect(bar.querySelectorAll('.acp-queue-row').length).toBe(2);

        // Expand long item
        bar.querySelector('.acp-queue-expand-btn').click();
        expect(bar.querySelector('pre.acp-queue-detail')?.textContent).toContain('with a second line');

        // Prioritize 2nd item while running -> moves to front, marks prioritized, opens ACP insert choice modal
        bar.querySelectorAll('.acp-queue-row')[1].querySelector('.acp-queue-now-btn').click();
        expect(harness.listSteerQueue()[0].full_text).toBe('Second urgent note');
        expect(harness.listSteerQueue()[0].prioritized).toBe(true);
        const choiceDialog = document.querySelector('.acp-insert-choice');
        expect(choiceDialog).toBeTruthy();
        // Choosing "Wait until this turn ends" closes modal and keeps Options button visible
        choiceDialog.querySelector('.acp-restart-btn').click();
        expect(document.querySelector('.acp-insert-choice')).toBeNull();
        expect(bar.querySelectorAll('.acp-queue-row')[0].querySelector('.acp-queue-now-btn').textContent).toBe('acp_insert_change');

        // Merge all while running -> combines into 1 prioritized item and opens choice modal
        bar.querySelector('.acp-queue-insert-all-btn').click();
        expect(harness.listSteerQueue().length).toBe(1);
        expect(harness.listSteerQueue()[0].full_text).toContain('Second urgent note');
        expect(harness.listSteerQueue()[0].full_text).toContain('First long queued instruction');
        document.querySelector('.acp-insert-choice .acp-restart-btn').click();

        // Edit recalls text to #agentInput and empties queue
        bar.querySelector('.acp-queue-edit-btn').click();
        expect(document.getElementById('agentInput').value).toContain('Second urgent note');
        expect(harness.listSteerQueue().length).toBe(0);
        expect(bar.hidden).toBe(true);
    });

    it('interrupts and dispatches queued prompt when clicking Insert -> Interrupt and send, and auto-dispatches on Stop', () => {
        const sent = [];
        const harness = new coreMod.AgentHarness({
            profile: { id: 'p1', name: 'Test', protocol: 'anthropic', base_url: 'https://api.anthropic.com', model: 'claude' },
            registry: new toolsMod.ToolRegistry(),
            deps: { provider: providerMod, store: storeMod, perm: permMod },
            app: {},
            state: { createdSessions: new Map(), plan: [] },
        });
        harness.state.running = true;
        harness.requestStop = vi.fn(() => { harness.state.stopRequested = true; });
        harness.sendUserMessage = vi.fn((text, opts) => {
            sent.push({ text, opts });
            return Promise.resolve({ status: 'done' });
        });
        harness.steer('Queued A');
        harness.steer('Queued B');

        const app = new AgentPanelMixin();
        app._agentCurrentHarness = () => harness;
        app._agentState = { attachments: [], running: true };
        app._agentSetActivity = vi.fn();
        app._agentSetRunning = vi.fn((r) => { harness.state.running = r; });
        app._agentFinalizeDelta = vi.fn(() => null);
        app._agentFinalizeTurnFold = vi.fn();
        app._agentShowOutcome = vi.fn();
        app._agentUpdateStatus = vi.fn();
        app._agentT = (k, vars) => (vars && vars.n !== undefined ? `${k}:${vars.n}` : k);

        app._agentSetQueueStatus();
        const bar = document.getElementById('agentQueueStatus');
        // Click Insert on Queued B -> choose "Interrupt and send"
        bar.querySelectorAll('.acp-queue-row')[1].querySelector('.acp-queue-now-btn').click();
        document.querySelector('.acp-insert-choice .acp-stop-btn').click();
        expect(harness.requestStop).toHaveBeenCalledTimes(1);
        expect(harness._drainQueuedOnStop).toBe('head');

        // Simulate stopped turn completing -> Queued B immediately dispatches ("自动上屏"), Queued A remains queued
        harness.state.running = false;
        app._agentOnTurnEnd({ status: 'stopped' });
        expect(sent).toHaveLength(1);
        expect(sent[0].text).toBe('Queued B');
        expect(harness.listSteerQueue().map((q) => q.full_text)).toEqual(['Queued A']);

        // Now simulate running again with 2 queued items, and clicking Stop button directly
        harness.state.running = true;
        harness.steer('Queued C');
        app._agentStop();
        expect(harness._drainQueuedOnStop).toBe('all');
        harness.state.running = false;
        app._agentOnTurnEnd({ status: 'stopped' });
        expect(sent).toHaveLength(2);
        expect(sent[1].text).toBe('Queued A\n\nQueued C');
        expect(harness.listSteerQueue()).toHaveLength(0);

        // Idle Insert sends immediately without requiring Edit
        harness.steer('Idle item');
        app._agentSetQueueStatus();
        bar.querySelector('.acp-queue-now-btn').click();
        expect(sent).toHaveLength(3);
        expect(sent[2].text).toBe('Idle item');
        expect(harness.listSteerQueue()).toHaveLength(0);
    });

    it('collapses Osan plan card by default showing only the active stage and expands on click', () => {
        document.body.innerHTML = '<div id="agentPlan" class="agent-plan" style="display:none"></div>';
        const app = new AgentPanelMixin();
        const plan = [
            { step: 'Step 1 done', status: 'completed' },
            { step: 'Step 2 done', status: 'completed' },
            { step: 'Step 3 waiting approval', status: 'in_progress' },
            { step: 'Step 4 release', status: 'pending' },
        ];
        app._agentRenderPlan(plan);
        const el = document.getElementById('agentPlan');
        expect(el.style.display).toBe('block');
        const summary = el.querySelector('.agent-plan-summary');
        expect(summary.getAttribute('aria-expanded')).toBe('false');
        expect(el.querySelector('.agent-plan-cur-text').textContent).toBe('Step 3 waiting approval');
        expect(el.querySelector('.agent-plan-progress').textContent).toBe('2/4');
        // Collapsed by default: full list is not mounted
        expect(el.querySelector('.agent-plan-list')).toBeNull();

        // Click to expand full plan list
        summary.click();
        expect(el.querySelector('.agent-plan-summary').getAttribute('aria-expanded')).toBe('true');
        const rows = el.querySelectorAll('.agent-plan-step');
        expect(rows.length).toBe(4);
        expect(rows[0].classList.contains('agent-plan-done')).toBe(true);
        expect(rows[2].classList.contains('agent-plan-active')).toBe(true);

        // Click again to collapse
        el.querySelector('.agent-plan-summary').click();
        expect(el.querySelector('.agent-plan-list')).toBeNull();
    });
});

describe('Split View synthetic @device/* TOFU modal & non-silent rejection', () => {
    const E2EMixin = loadMixinClass('e2e.js');
    const SessionsMixin = loadMixinClass('sessions.js');

    beforeEach(() => {
        document.body.innerHTML = '';
        window.__omtTofu = {
            tofuContinueEnabled: ({ action, input, skipAcked }) =>
                action === 'skip' ? !!skipAcked : String(input || '').trim().length >= 8,
            validateBootstrapCommitInput: (v) => String(v || '').trim(),
            validateBootstrapTrustCodeInput: () => null,
        };
    });

    it('mounts TOFU modal on document.body in Split View for synthetic @device/* sessionId instead of silently resolving false', async () => {
        const app = new E2EMixin();
        app.t = (k) => k;
        app._escHtml = (s) => String(s || '');
        app._placeSessionDialog = (overlay, host) => host.appendChild(overlay);
        app._splitView = { panes: new Map([['real-pane-1', { terminal: document.createElement('div') }]]) };
        app.currentSessionId = 'real-pane-1';

        const p = app._showTofuModal(
            { bootstrap: true, deviceName: 'pirten', hostname: 'pirten', newFp: 'SHA256:test', oldFp: null, skipAllowed: true },
            { sessionId: '@device/d7026e02aa84c2f9', onSubmitBootstrapCommit: async () => true, onSubmitSkipVerification: async () => true },
        );
        const modal = document.body.querySelector('[data-dialog="tofu-ceremony"]');
        expect(modal).toBeTruthy();
        expect(modal.parentElement).toBe(document.body);
        modal.querySelector('#tofuRejectBtn').click();
        await expect(p).resolves.toBe(false);
    });

    it('shows a visible toast when _trustAndLoadDeviceCatalog fails with tofu_rejected instead of failing silently', async () => {
        const app = new SessionsMixin();
        app._sessionT = (k) => k;
        app.showToast = vi.fn();
        app.renderDeviceList = vi.fn();
        app.renderSessionList = vi.fn();
        app._deviceViewerTarget = () => ({ deviceId: 'dev-1', name: 'pirten' });
        app._requestDeviceCatalog = vi.fn(async () => {
            throw Object.assign(new Error('rejected'), { e2eRejectDetails: { kind: 'tofu_rejected' } });
        });

        const ok = await app._trustAndLoadDeviceCatalog('dev-1');
        expect(ok).toBe(false);
        expect(app.showToast).toHaveBeenCalledWith('tofu_trust_cancelled');
    });
});

describe('P0 Context Usage: single source of truth across reload, provider usage, UI badge, and osan_status', () => {
    const AgentPanelMixin = loadMixinClass('agent_panel.js');

    beforeEach(() => {
        document.body.innerHTML = `
            <button id="agentCtxBtn"><span class="agent-ctx-fill"></span><span class="agent-ctx-text"></span></button>
        `;
    });

    it('never reports a fake 94% estimate after reload before provider usage arrives, and never lets estimate override real 61% provider usage', async () => {
        // Build a large unpruned history whose naive CJK estimate exceeds 90% of 262144 (~246k tokens).
        const bigChunk = '中'.repeat(1200);
        const restoredMsgs = [];
        for (let i = 0; i < 205; i += 1) {
            restoredMsgs.push({ role: 'user', blocks: [{ type: 'text', text: bigChunk }] });
        }
        const harness = new coreMod.AgentHarness({
            profile: { id: 'p1', name: 'DS', protocol: 'openai', base_url: 'https://api.example.com/v1', model: 'deepseek-v4.1-flash', max_context_tokens: 262144 },
            registry: new toolsMod.ToolRegistry(),
            deps: { provider: providerMod, store: storeMod, perm: permMod },
            app: {},
            state: { createdSessions: new Map(), plan: [] },
        });
        harness.messages = restoredMsgs;
        harness.config.maxContextTokens = 262144;
        harness.config.compactReserveTokens = 4096;

        // Naive local estimate is indeed ~94% (>246k / 262k), the exact failure mode.
        expect(harness.estimateTokens()).toBeGreaterThan(240000);

        const app = new AgentPanelMixin();
        app._agentCurrentHarness = () => harness;
        app._agentT = (k, vars) => (vars ? `${k}:${JSON.stringify(vars)}` : k);
        app._agentFmtTokens = (n) => (n >= 1000 ? Math.round(n / 1000) + 'k' : String(n));

        // 1) Immediately after reload (before provider usage arrives): MUST be unavailable, NOT 94%!
        const before = harness.contextUsage();
        const stBefore = harness.selfStatus().context;
        app._agentRenderContextMeter();
        expect(before.source).toBe('unavailable');
        expect(before.percent).toBeNull();
        expect(before.used).toBeNull();
        expect(stBefore.source).toBe('unavailable');
        expect(stBefore.percent).toBeNull();
        expect(stBefore.used_tokens).toBeNull();
        expect(stBefore.messages_in_context).toBe(205);
        expect(stBefore.messages_note).toContain('IR messages');
        expect(stBefore.compaction_threshold_tokens).toBe(before.compaction_threshold_tokens);
        expect(stBefore.compaction_threshold_percent).toBe(before.compaction_threshold_percent);
        expect(stBefore.compaction_threshold_percent).toBe(88.4);
        expect(document.querySelector('#agentCtxBtn .agent-ctx-text').textContent).toBe('—');
        expect(document.getElementById('agentCtxBtn').classList.contains('is-danger')).toBe(false);

        // 2) After provider returns real 159733 tokens (61%), even though naive estimate is still 246k (94%):
        //    ALL THREE (contextUsage, osan_status, UI badge) MUST report 61%, and _needsCompaction MUST be false!
        harness._lastInputTokens = 159733;
        const after = harness.contextUsage();
        const stAfter = harness.selfStatus().context;
        app._agentRenderContextMeter();
        expect(after.source).toBe('provider');
        expect(after.percent).toBe(61);
        expect(after.used).toBe(159733);
        expect(stAfter.source).toBe('provider');
        expect(stAfter.percent).toBe(61);
        expect(stAfter.used_tokens).toBe(159733);
        expect(document.querySelector('#agentCtxBtn .agent-ctx-text').textContent).toBe('61%');
        expect(await harness._needsCompaction()).toBe(false);
    });

    it('store.rebuildTranscript restores last_usage and clears it after a compact event', () => {
        const restored = storeMod.rebuildTranscript([
            { seq: 1, kind: 'message', payload: { role: 'user', blocks: [{ type: 'text', text: 'hi' }] } },
            { seq: 2, kind: 'usage', payload: { input_tokens: 159733, model: 'deepseek-v4.1-flash' } },
        ]);
        expect(restored.last_usage).toEqual({ input_tokens: 159733, model: 'deepseek-v4.1-flash', seq: 2 });

        const afterCompact = storeMod.rebuildTranscript([
            { seq: 1, kind: 'message', payload: { role: 'user', blocks: [{ type: 'text', text: 'hi' }] } },
            { seq: 2, kind: 'usage', payload: { input_tokens: 159733, model: 'deepseek-v4.1-flash' } },
            { seq: 3, kind: 'compact', payload: { summary: 'earlier work', first_kept_seq: 3 } },
        ]);
        expect(afterCompact.last_usage).toBeNull();
    });

    it('omt_console_logs reports total_buffered and level_counts_in_scope BEFORE applying level=error filter', async () => {
        globalThis.__omtDebug = {
            entries: [
                { level: 'info', text: 'ws connected' },
                { level: 'log', text: 'heartbeat ok' },
                { level: 'warn', text: 'slow response' },
            ],
        };
        const scope = { mode: 'scoped', deviceIds: [], sessionIds: ['auth-1'] };
        const reg = toolsMod.createBuiltinTools({ app: { sessions: [], allDevices: [] }, state: { createdSessions: new Map(), plan: [], scope } });
        const res = await reg.execute('omt_console_logs', { level: 'error' }, { scope });
        expect(res.ok).toBe(true);
        expect(res.result.total_buffered).toBe(3);
        expect(res.result.total_buffered_unfiltered).toBe(3);
        expect(res.result.dropped_by_scope).toBe(0);
        expect(res.result.level_counts_in_scope).toEqual({ info: 1, log: 1, warn: 1 });
        expect(res.result.matched).toBe(0);
        expect(res.result.returned).toBe(0);
        delete globalThis.__omtDebug;
    });
});

describe('Osan queue overflow guard & ACP-aligned user attachment bubble + preview modal', () => {
    const AgentPanelMixin = loadMixinClass('agent_panel.js');
    const PNG_B64 = 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=';

    function makeAttachmentApp() {
        document.body.innerHTML = `
            <div id="agentView">
                <div id="agentTranscript"></div>
                <div id="agentAttachments" class="agent-attachments" hidden></div>
            </div>
        `;
        const app = new AgentPanelMixin();
        app._agentT = (k) => k;
        app._agentFmtBytes = (n) => `${n} B`;
        app._agentScrollTranscript = () => {};
        app._agentSaveDraftNow = async () => {};
        app._agentState = { attachments: [] };
        app._agentUi = { deltaNode: null, deltaRaw: '' };
        return app;
    }

    it('queue bar CSS never relies on undefined --acp-column-width and constrains horizontal width', () => {
        const css = readFileSync(join(JS_DIR, '..', 'styles.css'), 'utf-8');
        expect(css).toMatch(/\.acp-queue-bar\s*\{[^}]*width:\s*min\(100%,\s*var\(--acp-column-width,\s*100%\)\)[^}]*max-width:\s*100%[^}]*min-width:\s*0/s);
        expect(css).toMatch(/\.agent-queue-bar\s*\{[^}]*width:\s*100%[^}]*max-width:\s*1048px[^}]*min-width:\s*0/s);
        expect(css).toMatch(/\.acp-queue-row\s*\{[^}]*min-width:\s*0[^}]*max-width:\s*100%/s);
    });

    it('unifies user text + attachments into one bubble and opens modal preview on image & file click', () => {
        const app = makeAttachmentApp();
        const blocks = [
            { type: 'image', media_type: 'image/png', data: PNG_B64, name: 'shot.png' },
            { type: 'text', text: coreMod.attachedFileText('notes.md', 'SECRET-FILE-CONTENT') },
            { type: 'text', text: 'please inspect both' },
        ];
        app._agentRenderTranscript([{ role: 'user', _ts: 1700000000000, blocks }]);

        const transcript = document.getElementById('agentTranscript');
        const userMsgs = transcript.querySelectorAll('.agent-msg-user');
        expect(userMsgs).toHaveLength(1);
        const card = userMsgs[0].querySelector('.agent-msg-user-card');
        expect(card).not.toBeNull();
        expect(card.querySelector('.agent-msg-body').textContent).toBe('please inspect both');
        expect(transcript.textContent).not.toContain('SECRET-FILE-CONTENT');

        const chips = card.querySelectorAll('.agent-msg-attachments .agent-attach-chip');
        expect(chips).toHaveLength(2);
        expect(chips[0].tagName).toBe('BUTTON');
        expect(chips[0].className).toContain('acp-user-attach-chip');
        expect(chips[0].className).toContain('has-thumb');

        // Click sent image chip -> opens lightbox modal with full image
        chips[0].click();
        let modal = document.querySelector('.acp-attach-modal-backdrop.agent-attach-modal-backdrop');
        expect(modal).not.toBeNull();
        expect(modal.querySelector('.acp-attach-modal-title').textContent).toBe('shot.png');
        const fullImg = modal.querySelector('.acp-attach-modal-img');
        expect(fullImg).not.toBeNull();
        expect(fullImg.getAttribute('src')).toBe('data:image/png;base64,' + PNG_B64);

        // Escape closes modal
        document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
        expect(document.querySelector('.acp-attach-modal-backdrop')).toBeNull();

        // Click sent text file chip -> opens modal with file content
        chips[1].click();
        modal = document.querySelector('.acp-attach-modal-backdrop');
        expect(modal).not.toBeNull();
        expect(modal.querySelector('.acp-attach-modal-title').textContent).toBe('notes.md');
        expect(modal.querySelector('.acp-attach-modal-text').textContent).toBe('SECRET-FILE-CONTENT');
        modal.querySelector('.acp-attach-modal-close').click();
        expect(document.querySelector('.acp-attach-modal-backdrop')).toBeNull();
    });

    it('renders staged attachments in composer as clickable preview chips', () => {
        const app = makeAttachmentApp();
        app._agentState.attachments = [
            { id: 'att-1', kind: 'image', name: 'clip.png', size: 128, media_type: 'image/png', data: PNG_B64, reading: false },
        ];
        app._agentRenderAttachments();
        const openBtn = document.querySelector('#agentAttachments .agent-attach-open');
        expect(openBtn).not.toBeNull();
        openBtn.click();
        const modal = document.querySelector('.acp-attach-modal-backdrop');
        expect(modal).not.toBeNull();
        expect(modal.querySelector('.acp-attach-modal-img').getAttribute('src')).toBe('data:image/png;base64,' + PNG_B64);
        app._agentCloseAttachmentPreview();
    });
});

describe('P0 Page Session UI visibility, standalone fallback, and show/hide controls', () => {
    const PageSessionsMixin = loadMixinClass('page_sessions.js');

    function makeUiPageApp(invokeMock, { agentWindow = false, splitView = null, agentMode = false } = {}) {
        localStorage.clear();
        document.body.className = agentMode ? 'agent-mode' : '';
        document.body.innerHTML = '<div id="terminal"></div>';
        const app = new PageSessionsMixin();
        // Real omtn-desktop ALWAYS sets capability `_shellInfo.agent_window = true` in every
        // window (main, split, and standalone Osan). Only `_agentDesktopWindow` (set for `?agent=1`)
        // distinguishes a standalone Osan-only window.
        app._shellInfo = { desktop_shell: true, agent_window: true, capabilities: { page_sessions: true } };
        app._agentDesktopWindow = !!agentWindow;
        app._pageSessionsSupported = () => true;
        app._pageInvoke = invokeMock;
        app.sessions = [];
        app.terminals = {};
        app.currentSessionId = null;
        app.renderSessionList = vi.fn();
        app._renderSplitChrome = vi.fn();
        app._splitView = splitView;
        app._splitPane = (sid) => (splitView && splitView.panes ? splitView.panes.get(sid) : null);
        app._splitViewForSession = (sid) => (splitView && splitView.panes && splitView.panes.has(sid) ? splitView : null);
        app._splitFirstSlot = splitView ? (() => (splitView.full ? null : { col: 0, row: 0, width: 1, height: 1 })) : undefined;
        app._splitAddPane = splitView ? vi.fn((sid) => {
            const termEl = document.createElement('div');
            document.body.appendChild(termEl);
            splitView.panes.set(sid, { sid, minimized: false, terminal: termEl });
            const entry = app._createPageTerminalEntry(sid);
            // Mock non-zero bounding rect so _isPageViewportOccluded returns false
            entry.pageView.viewport.getBoundingClientRect = () => ({ left: 20, top: 60, right: 620, bottom: 560, width: 600, height: 500 });
            return true;
        }) : undefined;
        app._splitRemovePane = splitView ? vi.fn((sid) => { splitView.panes.delete(sid); }) : undefined;
        app._splitConnectSelection = splitView ? vi.fn((sid) => {
            const existing = splitView.panes.get(sid);
            if (existing) existing.minimized = false;
        }) : undefined;
        app._agentSetPlacement = vi.fn((mode) => {
            if (mode === 'docked') {
                document.body.classList.remove('agent-mode');
                document.body.classList.add('agent-docked');
            }
        });
        app._isPageViewportOccluded = () => false;
        app._initPageSessions();
        return app;
    }

    it('opens visible:true page in standalone native window from standalone Osan window and reports attached:true immediately', async () => {
        const calls = [];
        const invoke = vi.fn(async (cmd, args) => {
            calls.push({ cmd, args });
            return { page_id: args.pageId, visible: !!args.bounds?.visible };
        });
        const app = makeUiPageApp(invoke, { agentWindow: true });
        const state = { createdSessions: new Map(), plan: [], scope: { mode: 'scoped', deviceIds: [], sessionIds: [] } };
        const reg = toolsMod.createBuiltinTools({ app, state });
        const ctx = { scope: state.scope };

        const cr = await reg.execute('page_session_create', {
            url: 'https://gemini.google.com/app',
            name: 'Gemini Login',
            visible: true,
            open_in_split: true,
        }, ctx);
        expect(cr.ok).toBe(true);
        expect(cr.result.attached).toBe(true);
        expect(cr.result.visible).toBe(true);
        expect(cr.result.display_mode).toBe('standalone_window');
        const openCall = calls.find((c) => c.cmd === 'page_session_open');
        expect(openCall.args.bounds.visible).toBe(true);
        expect(openCall.args.bounds.standalone).toBe(true);

        const listed = await reg.execute('session_list', {}, ctx);
        const row = listed.result.sessions.find((s) => s.id === cr.result.session_id);
        expect(row.attached).toBe(true);
        expect(row.visible).toBe(true);
        expect(row.native_open).toBe(true);
        expect(row.display_mode).toBe('standalone_window');
    });

    it('creates visible:false background page (attached:false) then promotes via page_session_control(show) and demotes via hide', async () => {
        const calls = [];
        const invoke = vi.fn(async (cmd, args) => {
            calls.push({ cmd, args });
            return { page_id: args.pageId, visible: !!args.bounds?.visible };
        });
        const splitView = { panes: new Map(), full: false };
        const app = makeUiPageApp(invoke, { agentWindow: false, splitView, agentMode: true });
        const state = { createdSessions: new Map(), plan: [], scope: { mode: 'scoped', deviceIds: [], sessionIds: [] } };
        const reg = toolsMod.createBuiltinTools({ app, state });
        const ctx = { scope: state.scope };

        const cr = await reg.execute('page_session_create', {
            url: 'https://example.com',
            name: 'BG Worker',
            visible: false,
            partition: 'ephemeral',
        }, ctx);
        expect(cr.ok).toBe(true);
        const sid = cr.result.session_id;

        // Background page: native_open=true, attached=false, visible=false
        let listed = await reg.execute('session_list', {}, ctx);
        let row = listed.result.sessions.find((s) => s.id === sid);
        expect(row.attached).toBe(false);
        expect(row.native_open).toBe(true);
        expect(row.visible).toBe(false);
        expect(row.display_mode).toBe('background');

        // Promote via page_session_control(action:"show") -> docks fullscreen Osan, attaches Split pane, shows native WebView!
        const shown = await reg.execute('page_session_control', { session_id: sid, action: 'show' }, ctx);
        expect(shown.ok).toBe(true);
        expect(shown.result.attached).toBe(true);
        expect(shown.result.visible).toBe(true);
        expect(shown.result.display_mode).toBe('split_pane');
        expect(app._agentSetPlacement).toHaveBeenCalledWith('docked');

        listed = await reg.execute('session_list', {}, ctx);
        row = listed.result.sessions.find((s) => s.id === sid);
        expect(row.attached).toBe(true);
        expect(row.visible).toBe(true);
        expect(row.display_mode).toBe('split_pane');

        // Demote back via page_session_control(action:"hide")
        const hidden = await reg.execute('page_session_control', { session_id: sid, action: 'hide' }, ctx);
        expect(hidden.ok).toBe(true);
        expect(hidden.result.attached).toBe(false);
        expect(hidden.result.visible).toBe(false);
        expect(hidden.result.display_mode).toBe('background');
    });

    it('hands off Page Session from standalone Osan agent_window into live main window Split View (with centered standalone fallback when no main window exists)', async () => {
        const agentCalls = [];
        const mainCalls = [];
        const agentInvoke = vi.fn(async (cmd, args) => {
            agentCalls.push({ cmd, args });
            return { page_id: args.pageId, visible: !!args.bounds?.visible };
        });
        const mainInvoke = vi.fn(async (cmd, args) => {
            mainCalls.push({ cmd, args });
            return { page_id: args.pageId, visible: !!args.bounds?.visible };
        });

        // 1) No main window alive: agent_window falls back to centered standalone window (not 48,48) + toast.
        const agentOnly = makeUiPageApp(agentInvoke, { agentWindow: true });
        agentOnly.showToast = vi.fn();
        const crNoMain = await agentOnly.createPageSession({
            url: 'https://gemini.google.com/app/conv-1',
            name: 'Gemini No Main',
            visible: true,
            openInSplit: true,
        });
        expect(crNoMain.display_mode).toBe('standalone_window');
        const openNoMain = agentCalls.find((c) => c.cmd === 'page_session_open');
        expect(openNoMain.args.bounds.standalone).toBe(true);
        expect(openNoMain.args.bounds.x).not.toBe(48);
        expect(agentOnly.showToast).toHaveBeenCalledWith('page_handoff_fallback_standalone');

        // 2) Live main window with Split View exists: agent_window writes handoff request -> main window consumes -> docks in Split View!
        const splitView = { panes: new Map(), full: false };
        const mainWin = makeUiPageApp(mainInvoke, { agentWindow: false, splitView });
        // Regression guard for Issue 4: main/split windows have capability `_shellInfo.agent_window === true`
        // yet MUST NOT be treated as agent-only windows.
        expect(mainWin._shellInfo.agent_window).toBe(true);
        expect(mainWin._isAgentOnlyWindow()).toBe(false);
        mainWin.showToast = vi.fn();
        const agentWin = makeUiPageApp(agentInvoke, { agentWindow: true });
        expect(agentWin._isAgentOnlyWindow()).toBe(true);
        // Restore main window heartbeat after makeUiPageApp cleared localStorage
        mainWin._writeMainWindowPageHeartbeat();
        agentWin.showToast = vi.fn();

        const createPromise = agentWin.createPageSession({
            url: 'https://gemini.google.com/app/conv-2',
            name: 'Gemini Handoff',
            preset: 'gemini',
            partition: 'work',
            group_name: 'Research',
            visible: true,
            openInSplit: true,
        });
        // BroadcastChannel delivers immediately in-process; if running in an environment
        // without BroadcastChannel, fall back to manual localStorage consumption.
        await new Promise((r) => setTimeout(r, 20));
        await mainWin._consumePendingPageHandoff();

        const crHandoff = await createPromise;
        expect(crHandoff.attached).toBe(true);
        expect(crHandoff.display_mode).toBe('split_pane');
        expect(splitView.panes.has(crHandoff.id)).toBe(true);
        expect(mainWin.showToast).toHaveBeenCalled();
        expect(agentWin.showToast).toHaveBeenCalled();

        // 3) Compact Page Control Bar: single browser row + floating info popup (never expands bar height, no duplicate YOLO)
        const entry = mainWin.terminals[crHandoff.id];
        expect(entry).toBeTruthy();
        const bar = entry.pageView.bar;
        const infoPopover = entry.pageView.infoPopover;
        // No redundant group/preset/local clutter rows or inline drawer in the bar
        expect(bar.querySelector('.page-bar-group')).toBeNull();
        expect(bar.querySelector('.page-bar-preset')).toBeNull();
        expect(bar.querySelector('.page-local-badge')).toBeNull();
        expect(bar.querySelector('.page-info-drawer')).toBeNull();
        expect(bar.querySelector('.page-copy-url-btn')).toBeTruthy();
        expect(bar.querySelector('.page-info-btn')).toBeTruthy();
        expect(bar.querySelector('.page-bar-font-btn')).toBeTruthy();
        expect(infoPopover.hidden).toBe(true);

        // Clicking Page Session icon opens the floating info popover (appended to body, NOT inside bar)
        // with session ID, name, partition, and local hint — and NO duplicate YOLO toggle inside it.
        bar.querySelector('.page-info-btn').click();
        expect(infoPopover.hidden).toBe(false);
        expect(bar.contains(infoPopover)).toBe(false);
        expect(infoPopover.querySelector('.page-bar-name').textContent).toBe('Gemini Handoff');
        expect(infoPopover.querySelector('.page-bar-id-btn').textContent).toContain(crHandoff.id.slice(0, 10));
        expect(infoPopover.querySelector('.page-bar-partition').textContent).toBe('page_partition_custom');
        expect(infoPopover.querySelector('.page-local-hint-banner')).toBeTruthy();
        expect(infoPopover.querySelector('.page-drawer-yolo-btn')).toBeNull();
        expect(infoPopover.querySelector('.page-yolo-btn')).toBeNull();

        // Toggle YOLO ON + verify single ACP-styled YOLO badge updates cleanly
        expect(bar.querySelector('.page-bar-inline-yolo').classList.contains('acp-perm-badge')).toBe(true);
        expect(bar.querySelector('.page-bar-inline-yolo').classList.contains('is-off')).toBe(true);
        await mainWin._pageSetYolo(crHandoff.id, true);
        mainWin._handleNativePageEvent({
            page_id: crHandoff.id,
            kind: 'yolo_approved',
            payload: { button_text: 'Allow', auto_approved_count: 3 },
        });
        expect(bar.querySelector('.page-bar-inline-yolo').classList.contains('is-active')).toBe(true);
        expect(bar.querySelector('.page-bar-inline-yolo').classList.contains('is-yolo')).toBe(true);
        expect(bar.querySelector('.page-bar-inline-yolo .page-yolo-count').textContent).toBe('3');

        // Inline double-click rename inside floating info popover updates record & popover
        infoPopover.querySelector('.page-bar-name').dispatchEvent(new MouseEvent('dblclick', { bubbles: true }));
        const renameInput = infoPopover.querySelector('.page-bar-name-input');
        expect(renameInput.hidden).toBe(false);
        renameInput.value = 'Gemini Renamed';
        renameInput.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
        expect(mainWin._getPageSessionRec(crHandoff.id).name).toBe('Gemini Renamed');
        expect(infoPopover.querySelector('.page-bar-name').textContent).toBe('Gemini Renamed');

        // Clicking info button again closes the floating popover
        bar.querySelector('.page-info-btn').click();
        expect(infoPopover.hidden).toBe(true);
    });

    it('recovers a hibernated/recoverable page session via showPageSession without getting stuck', async () => {
        const calls = [];
        const invoke = vi.fn(async (cmd, args) => {
            calls.push({ cmd, args });
            return { page_id: args.pageId, visible: !!args.bounds?.visible };
        });
        const splitView = { panes: new Map(), full: false };
        const mainWin = makeUiPageApp(invoke, { agentWindow: false, splitView });
        expect(mainWin._isAgentOnlyWindow()).toBe(false);

        const sid = 'page_hibernated_rec1';
        localStorage.setItem('omt_page_sessions_v1', JSON.stringify([{
            id: sid,
            name: 'Hibernated Gemini',
            url: 'https://gemini.google.com/app',
            preset: 'gemini',
            partition: 'default',
            background: true,
            page_state: 'hibernated',
            recoverable: true,
        }]));
        mainWin._loadLocalPageSessions();
        mainWin._mergeLocalPageSessions();
        const beforeRow = mainWin.sessions.find((s) => s.id === sid);
        expect(beforeRow.recoverable).toBe(true);
        expect(mainWin._isPageSessionAttachedToUi(sid)).toBe(false);

        const shown = await mainWin.showPageSession(sid, { openInSplit: true, focus: true });
        expect(shown.ok).toBe(true);
        expect(shown.attached).toBe(true);
        expect(shown.display_mode).toBe('split_pane');
        expect(calls.some((c) => c.cmd === 'page_session_open' && c.args.pageId === sid)).toBe(true);
        const afterRow = mainWin.sessions.find((s) => s.id === sid);
        expect(afterRow.recoverable).toBe(false);
        expect(mainWin._isPageSessionAttachedToUi(sid)).toBe(true);
    });

    it('renders local badge on sidebar page rows and page-specific controls in Split View pane header', () => {
        const SessionsMixin = loadMixinClass('sessions.js');
        const sessApp = new SessionsMixin();
        sessApp.t = (k) => k;
        sessApp._sessionT = (k) => k;
        sessApp.escHtml = (s) => String(s ?? '');
        sessApp.escAttr = (s) => String(s ?? '');
        sessApp._isSessionAttached = () => false;
        sessApp._sessionSignedNameState = () => ({ verified: true });
        sessApp._pageLocalBadgeTooltip = () => 'Local · Test-MacBook';
        sessApp.currentSessionId = null;

        const pageRow = {
            id: 'page_abc12345_xyz',
            name: 'Gemini Carbon',
            session_kind: 'page',
            is_local_page: true,
            status: 'running',
            preset: 'gemini',
            url: 'https://gemini.google.com/app/c1',
            yolo: true,
            auto_approved_count: 2,
            visible: true,
        };
        expect(sessApp._sessionDeviceName(pageRow)).toBe('page_local_label');
        const html = sessApp._renderSessionItem(pageRow);
        expect(html).toContain('is-page-session');
        expect(html).toContain('session-page-local-chip');
        expect(html).toContain('Local · Test-MacBook');
        expect(html).toContain('YOLO · 2');

        // Split View pane header: hides terminal-only buttons, shows page status dot + YOLO toggle + Local badge
        const SplitViewMixin = loadMixinClass('split_view.js');
        document.body.innerHTML = '<span id="menuSessionLabel"></span>';
        const svApp = new SplitViewMixin();
        svApp.t = (k) => k;
        svApp._isAcpSession = () => false;
        svApp._isPageSession = (sid) => sid === pageRow.id;
        svApp._getPageSessionRec = (sid) => (sid === pageRow.id ? { ...pageRow, page_state: 'awaiting_approval' } : null);
        svApp._pageLocalBadgeTooltip = () => 'Local · Test-MacBook';
        svApp._splitName = () => pageRow.name;
        svApp._splitSession = () => pageRow;
        svApp._sessionStatusBadges = () => '';
        svApp.getDeviceName = () => '';
        svApp._syncSessionFontControl = () => {};
        svApp._splitClearReconnect = () => {};
        svApp._splitCloseMinimized = () => {};
        svApp._syncNavDropdown = () => {};
        svApp._splitSyncKeyboardMode = () => {};
        svApp.terminals = {};
        svApp.currentSessionId = pageRow.id;
        const fontEl = document.createElement('div');
        const fontZero = document.createElement('button');
        fontZero.dataset.adjust = '0';
        fontZero.textContent = '100%';
        fontEl.appendChild(fontZero);
        const pane = {
            sid: pageRow.id,
            minimized: false,
            element: document.createElement('div'),
            name: document.createElement('span'),
            title: document.createElement('div'),
            expand: document.createElement('button'),
            badges: document.createElement('span'),
            badgesHtml: '',
            subTerm: document.createElement('button'),
            pageStatusDot: document.createElement('span'),
            pageYolo: document.createElement('button'),
            pageLocalBadge: document.createElement('span'),
            files: document.createElement('button'),
            nav: document.createElement('button'),
            fontToggle: document.createElement('button'),
            font: fontEl,
            freeze: document.createElement('button'),
            frozenBadge: document.createElement('span'),
            terminal: document.createElement('div'),
            preview: document.createElement('div'),
            previewMessage: document.createElement('div'),
            locate: document.createElement('button'),
            retry: document.createElement('button'),
            transfer: document.createElement('button'),
        };
        svApp._splitView = {
            target: document.createElement('span'),
            quota: document.createElement('span'),
            minimizedToggle: document.createElement('button'),
            minimizedLabel: document.createElement('span'),
            minimizedCount: document.createElement('span'),
            minimizedMenu: document.createElement('div'),
            broadcastToggle: document.createElement('button'),
            keyboardToggle: document.createElement('button'),
            connection: { restricted: false, live: null, transferring: false },
            filePanels: new Map(),
            panes: new Map([[pageRow.id, pane]]),
        };
        svApp._renderSplitChrome();
        expect(pane.element.classList.contains('is-page-pane')).toBe(true);
        expect(pane.files.hidden).toBe(true);
        expect(pane.nav.hidden).toBe(true);
        expect(pane.fontToggle.hidden).toBe(false);
        expect(pane.font.hidden).toBe(false);
        expect(pane.freeze.hidden).toBe(true);
        expect(pane.pageStatusDot.hidden).toBe(false);
        expect(pane.pageStatusDot.className).toContain('state-awaiting_approval');
        expect(pane.pageYolo.hidden).toBe(true);
        expect(pane.pageLocalBadge.hidden).toBe(false);
        expect(pane.pageLocalBadge.textContent).toBe('page_local_label');
        expect(pane.pageLocalBadge.title).toBe('Local · Test-MacBook');
    });
});

describe('ACP Split View stuck reconnecting bar on P2P recovery & Osan request body too large recovery', () => {
    const SplitViewMixin = loadMixinClass('split_view.js');
    const TerminalMixin = loadMixinClass('terminal.js');

    it('classifies "request body too large (max 2097152 bytes)" as context_window_exceeded', () => {
        expect(providerMod.classifyProviderError(new Error('request body too large (max 2097152 bytes)'))).toBe('context_window_exceeded');
        expect(providerMod.classifyProviderError({ status: 413, message: 'body too large' })).toBe('context_window_exceeded');
    });

    it('prunes old base64 images from tool_result and user blocks and compacts with images:false', async () => {
        const streamSpy = vi.fn(async () => ({ blocks: [{ type: 'text', text: '## Goal\nKeep going' }] }));
        const harness = new coreMod.AgentHarness({
            profile: { id: 'p1', name: 'P', protocol: 'anthropic', base_url: 'https://api.example.com', model: 'claude', max_context_tokens: 200000 },
            deps: { provider: providerMod, perm: permMod, store: storeMod },
            stream: streamSpy,
            transportFor: () => ({}),
            config: { compactKeepRecentTokens: 10 },
        });
        harness.messages = [
            {
                role: 'user',
                blocks: [
                    { type: 'image', name: 'shot1.png', media_type: 'image/png', data: 'AAAA'.repeat(200) },
                    { type: 'tool_result', tool_use_id: 't1', content: 'ok', images: [{ name: 'shot2.png', media_type: 'image/png', data: 'BBBB'.repeat(200) }] },
                ],
            },
            { role: 'assistant', blocks: [{ type: 'text', text: 'saw it' }] },
            { role: 'user', blocks: [{ type: 'text', text: 'recent turn '.repeat(30) }] },
        ];
        const cutCount = harness._pruneOldToolResults({ aggressive: true });
        expect(cutCount).toBeGreaterThanOrEqual(2);
        expect(harness.messages[0].blocks[0].type).toBe('text');
        expect(harness.messages[0].blocks[0].text).toContain('shot1.png');
        expect(harness.messages[0].blocks[1].images).toBeUndefined();
        expect(harness.messages[0].blocks[1].content).toContain('omitted to free context');

        await harness._summarize(harness.messages, '');
        expect(streamSpy).toHaveBeenCalled();
        expect(streamSpy.mock.calls[0][0].images).toBe(false);
    });

    it('clears ACP reconnect bar on background Split View pane when P2P recovers', () => {
        const setReconnectState = vi.fn();
        const split = new SplitViewMixin();
        const term = new TerminalMixin();
        const app = Object.assign(Object.create(null), {
            _splitClearReconnect: split._splitClearReconnect,
            _splitHideStatusOverlay: split._splitHideStatusOverlay,
            _p2pRecoverReconnectUi: term._p2pRecoverReconnectUi,
            _syncAcpReconnectBar: term._syncAcpReconnectBar,
            _resetSessionLoading: vi.fn(),
            _finishReconnectAttempt: vi.fn(),
            _cancelPendingOfflineOverlay: vi.fn(),
            _stopReconnectCountdownTicker: vi.fn(),
            _reconnectOverlayCollapsibleModes: new Set(['reconnecting', 'reconnect-prompt', 'disconnected', 'loading']),
            currentSessionId: 'other-pane',
            terminals: {
                'acp-pane-1': {
                    isAcp: true,
                    ended: false,
                    acpView: { setReconnectState },
                },
            },
            _splitViewForSession: () => ({
                panes: new Map([['acp-pane-1', { reconnectOverlay: { dataset: {}, style: {} }, reconnectCapsule: { style: {} } }]]),
            }),
        });

        // Split pane reconnectOverlay has NO dataset.mode for ACP panes, AND sid !== currentSessionId!
        app._p2pRecoverReconnectUi('acp-pane-1');
        expect(setReconnectState).toHaveBeenCalledWith(null);
        expect(app._resetSessionLoading).toHaveBeenCalledWith('acp-pane-1', { hideOverlay: true });
    });
});

describe('Mirror switch single-confirm consolidation (B) & frosted jump-to-bottom / composer gradient (C)', () => {
    const SettingsMixin = loadMixinClass('settings.js');

    it('B: uses unified mirror_update_channel_set on mirror_unified_apply shell without double popups', async () => {
        localStorage.clear();
        document.body.innerHTML = '<div data-mirror-list><div data-mirror-status></div></div>';
        const calls = [];
        const app = new SettingsMixin();
        app.t = (k) => k;
        app.showToast = vi.fn();
        app._shellInfo = { desktop_shell: true, mobile_shell: false, contract_version: 6, mirror_unified_apply: true };
        app._resolveMirror = () => ({
            id: 'custom:mirror',
            name: 'gpu',
            omtaManifest: 'https://mirror.example.test/share/omtd/dist/omta-update.json',
            omtnCatalog: 'https://mirror.example.test/share/omtd/dist/metainfo.json',
            omtc: 'https://mirror.example.test/share/omtd/dist',
        });
        const invoke = async (cmd, args) => {
            calls.push([cmd, args]);
            if (cmd === 'omta_update_get_config') return { allow_http: false };
            if (cmd === 'mirror_update_channel_set') return { omta: { manifest_url: args.omtaConfig.manifest_url }, omtn: { catalog_url: args.omtnCatalogUrl } };
            return {};
        };
        app._omtaUpdateBridge = () => invoke;
        app._omtaValidateBridge = () => invoke;
        app._omtnUpdateBridge = () => invoke;
        app._applyOmtaUpdateConfig = vi.fn();
        app._refillOmtnFromSettings = vi.fn();
        app._refreshOmtcDerivedUi = vi.fn();
        app._rerenderMirrorPanel = vi.fn();
        app._mirrorDisplayName = (m) => m.name;

        const ok = await app._applyDefaultMirror('custom:mirror');
        expect(ok).toBe(true);
        expect(calls.map((c) => c[0])).toEqual([
            'omta_update_get_config',
            'omta_update_channel_validate',
            'omtn_update_channel_validate',
            'mirror_update_channel_set',
        ]);
        expect(calls.map((c) => c[0])).not.toContain('omta_update_set_config');
        expect(calls.map((c) => c[0])).not.toContain('omtn_update_check_set');
    });

    it('B: target version install shows ONE consolidated confirm on upgrade and ONE downgrade confirm on downgrade', async () => {
        const makePickerApp = (currentVer) => {
            document.body.innerHTML = `
                <div id="picker">
                    <input data-omta-version value="" />
                    <button data-omta-install>Install</button>
                    <span data-target-status></span>
                </div>
            `;
            const app = new SettingsMixin();
            app.t = (k, vars) => (vars ? `${k}:${JSON.stringify(vars)}` : k);
            app._developerMode = () => true;
            app._omtaCurrentVersion = currentVer;
            app._omtaSavedManifestUrl = 'https://mirror.example.test/share/omtd/dist/omta-update.json';
            app.showConfirm = vi.fn(async () => false); // stop before reload
            const invoked = [];
            const invoke = vi.fn(async (cmd, args) => {
                invoked.push([cmd, args]);
                if (cmd === 'omta_update_version') {
                    return { state: 'update_ready', latest_version: args.version, current_version: currentVer };
                }
                return {};
            });
            app._omtaUpdateBridge = () => invoke;
            app._bindOmtaVersionPicker(document.getElementById('picker'));
            return { app, invoked, root: document.getElementById('picker') };
        };

        // 1) Upgrade (5.12.2-beta.8 -> 5.12.2-beta.12): 0 pre-download confirm, 1 post-verify consolidated confirm
        const up = makePickerApp('5.12.2-beta.8');
        up.root.querySelector('[data-omta-version]').value = '5.12.2-beta.12';
        await up.root.querySelector('[data-omta-install]').onclick();
        expect(up.invoked).toEqual([['omta_update_version', { version: '5.12.2-beta.12' }]]);
        expect(up.app.showConfirm).toHaveBeenCalledTimes(1);
        const body = up.app.showConfirm.mock.calls[0][1];
        expect(body).toContain('settings_omta_switch_meta_source');
        expect(body).toContain('settings_omta_switch_meta_sig');

        // 2) Downgrade (5.12.2-beta.12 -> 5.12.1): 1 explicit downgrade confirm BEFORE download; no 2nd modal!
        const down = makePickerApp('5.12.2-beta.12');
        down.app.showConfirm = vi.fn(async () => true);
        down.app._saveWorkspaceForReload = vi.fn();
        // Suppress actual jsdom reload error
        const origLoc = window.location;
        down.root.querySelector('[data-omta-version]').value = '5.12.1';
        await down.root.querySelector('[data-omta-install]').onclick().catch(() => {});
        expect(down.app.showConfirm).toHaveBeenCalledTimes(1);
        expect(down.app.showConfirm.mock.calls[0][0]).toBe('target_downgrade_title');
        expect(down.invoked.map((c) => c[0])).toEqual(['omta_update_version', 'omta_update_activate_now']);
        void origLoc;
    });

    it('C: styles jump-to-bottom as frosted pill, floats working slot with gradient fade, and keeps input boxes opaque', () => {
        const css = readFileSync(join(JS_DIR, '..', 'styles.css'), 'utf-8');
        // ACP jump-bottom & working slot & gradient mask
        expect(css).toMatch(/\.acp-jump-bottom-btn\s*\{[^}]*backdrop-filter:\s*blur\(10px\)/s);
        expect(css).toMatch(/\.acp-working-slot\s*\{[^}]*position:\s*absolute[^}]*background:\s*transparent/s);
        expect(css).toMatch(/\.acp-stream-stage::after\s*\{[^}]*linear-gradient\(to bottom,\s*transparent,\s*var\(--omt-bg\)\)/s);
        expect(css).toMatch(/\.acp-composer\s*\{[^}]*border-top:\s*0[^}]*background:\s*transparent/s);
        expect(css).toMatch(/\.acp-composer-box\s*\{[^}]*background:\s*var\(--omt-input-bg\)/s);
        // Osan scroll-bottom & gradient mask & opaque box
        expect(css).toMatch(/\.agent-scroll-bottom\s*\{[^}]*backdrop-filter:\s*blur\(10px\)/s);
        expect(css).toMatch(/\.agent-transcript-wrap::after\s*\{[^}]*linear-gradient\(to bottom,\s*transparent,\s*var\(--omt-bg\)\)/s);
        expect(css).toMatch(/\.agent-composer\s*\{[^}]*border-top:\s*0[^}]*background:\s*transparent/s);
        expect(css).toMatch(/\.agent-composer-box\s*\{[^}]*background:\s*var\(--omt-input-bg\)/s);
    });

    it('D: acp_session_read truncates at 2000 by default with byte-exact spill_path, honors max_chars, spills long tool outputs, and survives core _resultFor without mid-chopping', async () => {
        const { createBuiltinTools } = await import('../../agent/tools.js');
        const { AgentHarness } = await import('../../agent/core.js');
        const { truncateMiddle } = await import('../../agent/provider.js');

        const longAssistantReport = Array.from({ length: 220 }, (_, idx) =>
            `Line ${String(idx + 1).padStart(3, '0')}: 中文报告段落 A/B/C verification — detail_${idx + 1} [ok]`,
        ).join('\n');
        expect(longAssistantReport.length).toBeGreaterThan(10000);

        const longToolOutput = Array.from({ length: 120 }, (_, idx) =>
            `tool-out-${String(idx + 1).padStart(3, '0')}: PASS check_case_${idx + 1} (duration=${idx}ms)`,
        ).join('\n');
        expect(longToolOutput.length).toBeGreaterThan(5000);

        const acpView = {
            agentId: 'antigravity',
            agentName: 'Antigravity',
            agentState: 'idle',
            cwd: '/workspace/oh-my-term',
            permissionMode: 'yolo',
            items: [
                { kind: 'user', text: 'Give me the full report', ts: 1000 },
                {
                    kind: 'tool',
                    toolCallId: 'tc-long-1',
                    toolKind: 'execute',
                    title: 'Run test suite',
                    status: 'completed',
                    content: [{ type: 'text', text: longToolOutput }],
                },
                {
                    kind: 'tool',
                    toolCallId: 'tc-host-pruned',
                    toolKind: 'read',
                    title: 'Read giant file',
                    status: 'completed',
                    rawOutput: '[truncated]',
                },
                {
                    kind: 'assistant',
                    text: longAssistantReport,
                    ts: 2000,
                    durationMs: 4200,
                },
            ],
            pendingPerms: new Map(),
            queuedPrompts: [],
        };
        const app = {
            sessions: [
                { id: 'dev1~acp-long', device_id: 'dev1', session_kind: 'acp', cwd: '/workspace/oh-my-term' },
                { id: 'dev1~acp-other', device_id: 'dev1', session_kind: 'acp', cwd: '/tmp' },
            ],
            terminals: {
                'dev1~acp-long': { ws: { readyState: 1 }, e2eReady: true, isAcp: true, acpView },
            },
        };
        const scope = { mode: 'scoped', deviceIds: [], sessionIds: ['dev1~acp-long'] };
        const state = { createdSessions: new Map(), plan: [], scope };
        const reg = createBuiltinTools({ app, state });
        const ctx = { app, scope };

        // (i) Default call still truncates at 2000 chars and emits spill_path for both assistant & tool items
        const defRes = await reg.execute('acp_session_read', { session_id: 'dev1~acp-long' }, ctx);
        expect(defRes.ok).toBe(true);
        const defAssistant = defRes.result.items.find((it) => it.kind === 'assistant');
        expect(defAssistant.text).toBe(longAssistantReport.slice(0, 2000));
        expect(defAssistant.truncated).toBe(true);
        expect(defAssistant.total_chars).toBe(longAssistantReport.length);
        expect(defAssistant.spill_path).toMatch(/^omt-spill:\/\/acp\//);

        const defToolLong = defRes.result.items.find((it) => it.tool_call_id === 'tc-long-1');
        expect(defToolLong.output).toBe(longToolOutput.slice(0, 2000));
        expect(defToolLong.truncated).toBe(true);
        expect(defToolLong.total_chars).toBe(longToolOutput.length);
        expect(defToolLong.spill_path).toMatch(/^omt-spill:\/\/acp\//);

        const defToolPruned = defRes.result.items.find((it) => it.tool_call_id === 'tc-host-pruned');
        expect(defToolPruned.detail_truncated_by_host).toBe(true);

        // (ii) Explicit max_chars=25000 returns full text without truncation AND survives AgentHarness._resultFor
        const bigRes = await reg.execute('acp_session_read', { session_id: 'dev1~acp-long', max_chars: 25000 }, ctx);
        expect(bigRes.ok).toBe(true);
        const bigAssistant = bigRes.result.items.find((it) => it.kind === 'assistant');
        expect(bigAssistant.truncated).toBe(false);
        expect(bigAssistant.spill_path).toBeUndefined();
        expect(bigAssistant.text).toBe(longAssistantReport);
        const bigTool = bigRes.result.items.find((it) => it.tool_call_id === 'tc-long-1');
        expect(bigTool.truncated).toBe(false);
        expect(bigTool.output).toBe(longToolOutput);

        const harness = new AgentHarness({
            store: { save: async () => {} },
            registry: reg,
            deps: {
                provider: { truncateMiddle, streamCompletion: async () => ({ blocks: [] }) },
                perm: { decide: () => 'allow', loadRules: () => ({}) },
            },
            config: { toolOutputMaxBytes: 10000 },
        });
        const wrappedBig = harness._resultFor({ id: 'call-big', name: 'acp_session_read', input: { session_id: 'dev1~acp-long', max_chars: 25000 } }, bigRes);
        expect(wrappedBig.block.content).not.toContain('[tool output truncated');
        expect(wrappedBig.block.content).not.toContain('_tool_output_max_bytes');
        expect(wrappedBig.block.content).toContain('Line 220:');

        // (iii) Reading spill_path via session_file_read returns byte-exact full original text (for assistant & tool)
        const spillRead = await reg.execute('session_file_read', { session_id: 'dev1~acp-long', path: defAssistant.spill_path }, ctx);
        expect(spillRead.ok).toBe(true);
        expect(spillRead.result.content).toBe(longAssistantReport);
        expect(Buffer.byteLength(spillRead.result.content, 'utf8')).toBe(Buffer.byteLength(longAssistantReport, 'utf8'));
        expect(spillRead.result.truncated).toBe(false);

        const wrappedSpill = harness._resultFor({ id: 'call-spill', name: 'session_file_read', input: { session_id: 'dev1~acp-long', path: defAssistant.spill_path } }, spillRead);
        expect(wrappedSpill.block.content).not.toContain('[tool output truncated');
        expect(wrappedSpill.block.content).toContain('Line 001:');
        expect(wrappedSpill.block.content).toContain('Line 180:');

        const toolSpillRead = await reg.execute('session_file_read', { session_id: 'dev1~acp-long', path: defToolLong.spill_path }, ctx);
        expect(toolSpillRead.ok).toBe(true);
        expect(toolSpillRead.result.content).toBe(longToolOutput);

        // Paging with char_offset / max_chars also works cleanly
        const paged = await reg.execute('session_file_read', { session_id: 'dev1~acp-long', path: defAssistant.spill_path, char_offset: 100, max_chars: 250 }, ctx);
        expect(paged.ok).toBe(true);
        expect(paged.result.content).toBe(longAssistantReport.slice(100, 350));
        expect(paged.result.truncated).toBe(true);

        // Cross-session scope isolation: cannot read spill using another session_id or out-of-scope session
        const wrongSid = await reg.execute('session_file_read', { session_id: 'dev1~acp-other', path: defAssistant.spill_path }, ctx);
        expect(wrongSid.ok).toBe(false);
        expect(wrongSid.error).toContain('belongs to session');
    });

    it('Reconnect polish: never stamps height:0px while hidden, restores textarea height & preserves/migrates/recovers ACP drafts', async () => {
        const css = readFileSync(join(JS_DIR, '..', 'styles.css'), 'utf-8');
        expect(css).not.toContain('clamp(36px, 100%, 46px)');
        expect(css).toMatch(/\.acp-composer-input\s*\{[^}]*flex:\s*0 [01] auto/s);

        const { AcpSessionView } = await import('../../acp_view.js');

        // 1) Hidden/detached textarea must NEVER receive inline height:0px
        const host = document.createElement('div');
        const view = new AcpSessionView(host, {
            sessionId: 'dev1~s1',
            session: { agent_id: 'antigravity', agent_state: 'idle' },
            draftKey: null,
            historyCache: null,
            sendCommand: () => true,
        });
        view.textarea.value = 'line 1\nline 2\nline 3';
        Object.defineProperty(view.textarea, 'scrollHeight', { configurable: true, get: () => 0 });
        view._autoResizeTextarea();
        expect(view.textarea.style.height).toBe('');
        expect(view._pendingTextareaResize).toBe(true);

        // Once mounted & visible with real scrollHeight, reconnect clears and restores exact height
        document.body.appendChild(host);
        Object.defineProperty(view.textarea, 'offsetParent', { configurable: true, get: () => host });
        view.textarea.getBoundingClientRect = () => ({ width: 320, height: 40 });
        Object.defineProperty(view.textarea, 'scrollHeight', { configurable: true, get: () => 88 });
        view.setReconnectState(null);
        expect(view.textarea.style.height).toBe('88px');
        expect(view._pendingTextareaResize).toBe(false);

        // 2) Late draftKey binding persists in-progress text that was typed while _draftKey was null
        const oldScope = 'omt.catalog.v1.oldtokenhash';
        const newScope = 'omt.catalog.v1.newtokenhash';
        const oldKey = 'omt.draft.v1.' + JSON.stringify([oldScope, 'dev1~s1']);
        const newKey = 'omt.draft.v1.' + JSON.stringify([newScope, 'dev1~s1']);
        view.setDraftKey(oldKey);
        expect(localStorage.getItem(oldKey)).toBe('line 1\nline 2\nline 3');

        // 3) JWT scope rotation migrates localStorage draft and updates live AcpSessionView._draftKey
        const sessionsSrc = readFileSync(join(JS_DIR, 'sessions.js'), 'utf-8');
        const SessMixin = new Function(`return class Sess { ${sessionsSrc} };`)();
        const app = new SessMixin();
        app.terminals = { 'dev1~s1': { acpView: view } };
        app.sessions = [{ id: 'dev1~s1', device_id: 'dev1', profile_id: '' }];
        app._sessionSnapshotKeys = () => new Map([['', newScope]]);
        app._migrateAcpDraftScope(oldScope, newScope);
        expect(localStorage.getItem(oldKey)).toBeNull();
        expect(localStorage.getItem(newKey)).toBe('line 1\nline 2\nline 3');
        expect(view._draftKey).toBe(newKey);

        // 4) Unacknowledged inflight prompt sent right before WS disconnect is restored on snapshot_end
        view._inflightPromptDrafts.set('ui-lost-1', { text: 'half typed prompt lost on dead ws', attachments: [] });
        view.textarea.value = '';
        view.handleWireEvent({ seq: 0, event: { type: 'snapshot_begin', history_epoch: 'ep1', first_seq: 1, last_seq: 10 } });
        view.handleWireEvent({ seq: 0, event: { type: 'snapshot_end', history_epoch: 'ep1', last_seq: 10, state: 'idle' } });
        expect(view.textarea.value).toContain('half typed prompt lost on dead ws');
        expect(view._inflightPromptDrafts.size).toBe(0);

        view.destroy();
        host.remove();
        localStorage.removeItem(newKey);
    });

    it('Grant to Osan context menu: appears only when Osan enabled, has SVG icons, filters chats, updates scope, and syncs across windows', async () => {
        const { fragmentClass, readSource } = await import('../helpers/source.js');
        const AppClass = fragmentClass(
            readSource('js/utils.js'),
            readSource('js/sessions.js'),
            readSource('js/devices.js'),
            readSource('js/agent_panel.js'),
        );
        document.body.innerHTML = readSource('body.html');

        const app = new AppClass();
        app.t = (k, vars) => (vars ? `${k}:${JSON.stringify(vars)}` : k);
        app._sessionT = app.t;
        app._sessionTHtml = (k) => k;
        app._deviceT = app.t;
        app._agentT = app.t;
        app._setMenuAnchor = () => {};
        app._clearMenuAnchor = () => {};
        app._cancelLongPress = () => {};
        app._bindContextMenuHoverSubmenus = () => {};
        app._positionToolbarSessionMenu = () => false;
        app._directDeviceProfileId = () => null;
        app._deviceUiPrefs = () => ({ deviceGroups: {}, groupOrder: [] });
        app._deviceGroupOf = () => '';
        app._deviceGroupOrderSort = (a, b) => a.localeCompare(b);
        app.terminals = {};
        app.sessions = [
            { id: 'd1~s1', device_id: 'd1', name: 'Build Session', status: 'running', session_kind: 'acp' },
        ];
        app.allDevices = [
            { id: 'd1', name: 'laptop-b', status: 'active', connected: true },
        ];
        app.devices = app.allDevices;

        // 1) Disabled Osan -> no Grant to Osan entries
        localStorage.removeItem('omt_agent_enabled');
        app.showDeviceContextMenu('d1', 10, 10);
        expect(document.querySelector('#deviceContextMenu [data-act="ctx-device-grant-osan"]')).toBeNull();
        app.showContextMenu('d1~s1', 10, 10);
        expect(document.querySelector('#contextMenu [data-act="ctx-session-grant-osan"]')).toBeNull();

        // 2) Enabled Osan -> entries appear with SVG icons on device & session menus (and stay enabled offline)
        localStorage.setItem('omt_agent_enabled', '1');
        app.showDeviceContextMenu('d1', 10, 10);
        const devItem = document.querySelector('#deviceContextMenu [data-act="ctx-device-grant-osan"]');
        expect(devItem).not.toBeNull();
        expect(devItem.querySelector('svg')).not.toBeNull();

        app.showContextMenu('d1~s1', 10, 10);
        const sessItem = document.querySelector('#contextMenu [data-act="ctx-session-grant-osan"]');
        expect(sessItem).not.toBeNull();
        expect(sessItem.querySelector('svg')).not.toBeNull();

        // 3) Grant dialog: filter by name/ID, toggle grant/revoke, persist to store, sync locally & broadcast cross-window
        const metas = new Map([
            ['chat-a', { id: 'chat-a', title: 'Dragon Ball Coord', preview: 'inspect shots', updated_at: 2000, scope: { mode: 'scoped', deviceIds: [], sessionIds: [] } }],
            ['chat-b', { id: 'chat-b', title: 'Release Ops', preview: 'beta build', updated_at: 3000, pinned: true, scope: { mode: 'scoped', deviceIds: [], sessionIds: ['d1~s1'] } }],
            ['chat-all', { id: 'chat-all', title: 'Global Admin', preview: 'full', updated_at: 1000, scope: { mode: 'all', deviceIds: [], sessionIds: [] } }],
        ]);
        const updatedPatches = [];
        app._agentStore = {
            listMetas: async () => Array.from(metas.values()),
            getMeta: async (id) => metas.get(id),
            updateMeta: async (id, patch) => {
                const next = Object.assign({}, metas.get(id), patch);
                metas.set(id, next);
                updatedPatches.push({ id, patch });
                return next;
            },
        };
        const posted = [];
        app._agentPost = (msg) => { posted.push(msg); return true; };
        const localScopes = [];
        app._agentState = {
            sessionId: 'chat-a',
            sessionMeta: metas.get('chat-a'),
            sessions: Array.from(metas.values()),
            harness: { setScope: (sc) => localScopes.push(sc) },
        };
        app._agentRenderScopeBadge = vi.fn();
        app._agentRenderSessionList = vi.fn();
        app.showToast = vi.fn();

        // Drive the modal asynchronously
        const dialogPromise = app.openAgentGrantTargetDialog({
            kind: 'session',
            id: 'd1~s1',
            name: 'Build Session',
            deviceId: 'd1',
            deviceName: 'laptop-b',
        });
        await new Promise((r) => setTimeout(r, 15));

        const filter = document.querySelector('.osan-grant-modal-body .osan-scope-filter');
        expect(filter).not.toBeNull();
        // Initially 3 chats visible; chat-all checkbox is checked & disabled; chat-b is checked; chat-a is unchecked
        const allRow = document.querySelector('[data-chat-id="chat-all"] input');
        expect(allRow.checked).toBe(true);
        expect(allRow.disabled).toBe(true);
        expect(document.querySelector('[data-chat-id="chat-b"] input').checked).toBe(true);
        expect(document.querySelector('[data-chat-id="chat-a"] input').checked).toBe(false);

        // Filter to "dragon" -> only chat-a remains
        filter.value = 'dragon';
        filter.dispatchEvent(new Event('input', { bubbles: true }));
        expect(document.querySelectorAll('.osan-grant-modal-body [data-chat-id]')).toHaveLength(1);
        expect(document.querySelector('[data-chat-id="chat-a"]')).not.toBeNull();

        // Check chat-a to grant
        const cbA = document.querySelector('[data-chat-id="chat-a"] input');
        cbA.checked = true;
        cbA.dispatchEvent(new Event('change', { bubbles: true }));

        // Clear filter and uncheck chat-b to revoke
        filter.value = '';
        filter.dispatchEvent(new Event('input', { bubbles: true }));
        const cbB = document.querySelector('[data-chat-id="chat-b"] input');
        cbB.checked = false;
        cbB.dispatchEvent(new Event('change', { bubbles: true }));

        // Click primary Save button
        const saveBtn = Array.from(document.querySelectorAll('.agent-modal button')).find((b) => b.textContent === 'agent_save');
        expect(saveBtn).not.toBeNull();
        saveBtn.click();

        const changed = await dialogPromise;
        expect(changed).toBe(true);
        expect(metas.get('chat-a').scope.sessionIds).toContain('d1~s1');
        expect(metas.get('chat-b').scope.sessionIds).not.toContain('d1~s1');
        expect(localScopes.at(-1).sessionIds).toContain('d1~s1');
        expect(posted.some((m) => m.type === 'scopeUpdated' && m.chatId === 'chat-a')).toBe(true);
        expect(posted.some((m) => m.type === 'scopeUpdated' && m.chatId === 'chat-b')).toBe(true);

        // 4) Remote standalone Osan window receiving scopeUpdated applies immediately to its harness
        const remoteScopes = [];
        const remoteWin = new AppClass();
        remoteWin._agentState = {
            sessionId: 'chat-a',
            sessionMeta: { id: 'chat-a', scope: { mode: 'scoped', deviceIds: [], sessionIds: [] } },
            sessions: [{ id: 'chat-a', scope: { mode: 'scoped', deviceIds: [], sessionIds: [] } }],
            harness: { setScope: (sc) => remoteScopes.push(sc) },
        };
        remoteWin._agentRenderScopeBadge = vi.fn();
        remoteWin._agentRenderSessionList = vi.fn();
        await remoteWin._agentOnMessage({ type: 'scopeUpdated', chatId: 'chat-a', scope: { mode: 'scoped', deviceIds: ['d1'], sessionIds: ['d1~s1'] } });
        expect(remoteScopes).toHaveLength(1);
        expect(remoteScopes[0].deviceIds).toEqual(['d1']);
        expect(remoteScopes[0].sessionIds).toEqual(['d1~s1']);

        localStorage.removeItem('omt_agent_enabled');
    });

    it('delivers page_* watch events via _agentNotifyPageEvent, isolates per-window recovery snapshots, relays locked-chat events cross-window, and auto-watches timed-out acp_session_prompt', async () => {
        const { fragmentClass, readSource } = await import('../helpers/source.js');
        const AppClass = fragmentClass(readSource('js/utils.js'), readSource('js/agent_panel.js'));
        // 1) _agentNotifyPageEvent dispatches page_turn_done / page_dom_idle / page_download to registered watchers
        const app = new AppClass();
        const delivered = [];
        app._agentState = {
            sessionId: 'chat-page-watch',
            running: false,
            sessions: [{ id: 'chat-page-watch', title: 'Page Watch' }],
            harness: {
                state: { running: false },
                sendUserMessage: (txt) => { delivered.push(txt); return Promise.resolve(); },
            },
        };
        app._agentRenderWatchBadge = vi.fn();
        app._agentRenderSessionList = vi.fn();
        app._agentWindowStateKey = () => 'split:win-a';

        const reg = app._agentRegisterWatcher({
            chatId: 'chat-page-watch',
            sessionId: 'page_test_1',
            events: ['page_turn_done', 'page_dom_idle', 'page_download'],
            once: true,
            timeoutMs: 60000,
            note: 'verify page payload',
        });
        expect(reg.watch_id).toBeTruthy();

        app._agentNotifyPageEvent('page_test_1', 'turn_done', {
            url: 'https://gemini.google.com/app/test',
            last_reply: '42 lines',
            quiet_ms: 1200,
        });
        expect(delivered).toHaveLength(1);
        expect(delivered[0]).toContain('[event: page_turn_done]');
        expect(delivered[0]).toContain('42 lines');
        expect(delivered[0]).toContain('verify page payload');
        expect(app._agentListWatchers('chat-page-watch')).toHaveLength(0);

        // 2) Per-window recovery snapshots do not clobber each other across windows
        localStorage.removeItem('omt_agent_recovery_v1');
        app._agentRegisterWatcher({
            chatId: 'chat-page-watch',
            sessionId: 'page_test_2',
            events: ['page_turn_done'],
            timeoutMs: 60000,
        });
        const winB = new AppClass();
        winB._agentWindowStateKey = () => 'split:win-b';
        winB._agentState = { sessionId: null, running: false, sessions: [] };
        // Window B has 0 watchers and saves its empty snapshot: must NOT wipe Window A's snapshot
        winB._agentSaveRecoverySnapshot();
        const snap = JSON.parse(localStorage.getItem('omt_agent_recovery_v1'));
        expect(snap.by_window['split:win-a'].entries).toHaveLength(1);
        expect(snap.by_window['split:win-a'].entries[0].watches[0].session_id).toBe('page_test_2');
        expect(snap.by_window['split:win-b']).toBeUndefined();

        // 3) Cross-window deliverEvent relay delivers to the window holding the chat harness
        const relayed = [];
        winB._agentState = {
            sessionId: 'chat-owned-in-b',
            running: false,
            sessions: [{ id: 'chat-owned-in-b', title: 'Owned B' }],
            harness: {
                state: { running: false },
                sendUserMessage: (txt) => { relayed.push(txt); return Promise.resolve(); },
            },
        };
        winB._agentEnabled = () => true;
        await winB._agentOnMessage({
            type: 'deliverEvent',
            chatId: 'chat-owned-in-b',
            promptText: '[event: watch_timeout] relayed wakeup',
            noticeLabel: 'gemini-probe',
            eventKind: 'watch_timeout',
        });
        expect(relayed).toEqual(['[event: watch_timeout] relayed wakeup']);

        // 4) acp_session_prompt auto-registers watch_subscribe when wait=true times out on a busy ACP session
        const acpApp = new AppClass();
        acpApp._agentState = { sessionId: 'chat-acp-auto', running: true, sessions: [] };
        acpApp._agentRenderWatchBadge = vi.fn();
        acpApp._agentRenderSessionList = vi.fn();
        acpApp._agentWindowStateKey = () => 'split:win-acp';
        acpApp.sessions = [{ id: 'dev1~acp1', name: 'Agy', session_kind: 'acp', agent_state: 'idle' }];
        const acpView = { agentState: 'idle', items: [], queuedPrompts: [], pendingPerms: new Map() };
        acpApp.terminals = { 'dev1~acp1': { isAcp: true, ws: { readyState: 1 }, acpView, e2eReady: true } };
        acpApp._sendInput = vi.fn((_sid, _payload, _ws, onSettled) => {
            acpView.agentState = 'thinking';
            if (onSettled) onSettled();
            return true;
        });

        const state = { createdSessions: new Map(), plan: [], scope: { mode: 'scoped', deviceIds: [], sessionIds: ['dev1~acp1'] } };
        const toolReg = toolsMod.createBuiltinTools({ app: acpApp, state });
        const promptRes = await toolReg.execute('acp_session_prompt', {
            session_id: 'dev1~acp1',
            text: 'long task',
            wait: true,
            timeout_ms: 1000,
        }, { scope: state.scope, agent: { sessionId: 'chat-acp-auto' } });

        expect(promptRes.ok).toBe(true);
        expect(promptRes.result.timed_out).toBe(true);
        expect(promptRes.result.auto_watch).toBeTruthy();
        expect(promptRes.result.auto_watch.reused).toBe(false);
        expect(promptRes.result.auto_watch.events).toContain('acp_turn_done');
        expect(acpApp._agentListWatchers('chat-acp-auto')).toHaveLength(1);

        // Clean up timers
        app._agentClearWatchersForChat('chat-page-watch');
        acpApp._agentClearWatchersForChat('chat-acp-auto');
        localStorage.removeItem('omt_agent_recovery_v1');
    });

    it('renders New Page Session as a floating window in Split View and a styled modal-content card outside Split View', async () => {
        const PageMixin = loadMixinClass('page_sessions.js');
        document.body.innerHTML = '';

        // 1) Split View mode: floating window directly on document.body (no full-screen .modal-overlay)
        const splitApp = new PageMixin();
        splitApp._splitView = { panes: new Map() };
        splitApp._pageSessionsSupported = () => true;
        splitApp._schedulePageBoundsSync = vi.fn();
        splitApp._dragFloatingPanel = vi.fn();
        splitApp.t = (k) => k;

        await splitApp.openNewPageSessionDialog();
        const win = document.querySelector('.page-create-window');
        expect(win).toBeTruthy();
        expect(document.querySelector('.modal-overlay.page-create-modal')).toBeNull();
        expect(win.querySelector('.page-create-header h3')).toBeTruthy();
        expect(win.querySelector('.page-create-close')).toBeTruthy();
        expect(win.querySelectorAll('.modal-field input').length).toBe(3);
        expect(splitApp._dragFloatingPanel).toHaveBeenCalledTimes(1);

        // Repeat open reuses the existing floating window instead of stacking duplicates
        await splitApp.openNewPageSessionDialog();
        expect(document.querySelectorAll('.page-create-window').length).toBe(1);

        // Escape inside the window closes it cleanly
        win.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
        expect(document.querySelector('.page-create-window')).toBeNull();

        // 2) Normal View mode: .modal-overlay wrapping styled .modal-content.page-create-card (never bare .modal-box)
        const normalApp = new PageMixin();
        normalApp._splitView = null;
        normalApp._pageSessionsSupported = () => true;
        normalApp._schedulePageBoundsSync = vi.fn();
        normalApp.t = (k) => k;

        await normalApp.openNewPageSessionDialog();
        const overlay = document.querySelector('.modal-overlay.page-create-modal');
        expect(overlay).toBeTruthy();
        expect(overlay.querySelector('.modal-content.page-create-card')).toBeTruthy();
        expect(overlay.querySelector('.modal-box')).toBeNull();
        overlay.querySelector('.page-create-close').click();
        expect(document.querySelector('.modal-overlay.page-create-modal')).toBeNull();
    });

    it('auto-expands full Split View grid for multiple docked page sessions and hides native webviews during pane/divider drags', async () => {
        const PageMixin = loadMixinClass('page_sessions.js');
        const SplitMixin = loadMixinClass('split_view.js');
        document.body.innerHTML = '<div id="terminal"></div>';

        const app = new PageMixin();
        app._splitSetTrackCount = SplitMixin.prototype._splitSetTrackCount;
        app._splitEnsureSlotForPane = SplitMixin.prototype._splitEnsureSlotForPane;
        app._splitSyncGridSelects = vi.fn();
        app._splitRenderGrid = vi.fn();
        app._splitSetSessionsOpen = vi.fn();
        app.renderSessionList = vi.fn();
        app._renderSplitChrome = vi.fn();
        app._pageSessionsSupported = () => true;
        app.t = (k) => k;
        app.terminals = {};
        app.sessions = [];
        app._pageNativeOpen = new Set();
        app._pageLastBounds = new Map();
        app._pageInvoke = vi.fn(async () => ({ ok: true }));

        const panes = new Map([['term-1', { sid: 'term-1', col: 0, row: 0, width: 1, height: 1, minimized: false }]]);
        app._splitView = {
            columns: 1,
            rows: 1,
            columnWeights: [1],
            rowWeights: [1],
            geometry: { columns: 3, rows: 2, cellWidth: 320, cellHeight: 240 },
            selects: { columns: { value: '1' }, rows: { value: '1' } },
            panes,
        };
        app._splitPane = (sid) => panes.get(sid) || null;
        app._splitFirstSlot = () => {
            for (let r = 0; r < app._splitView.rows; r++) {
                for (let c = 0; c < app._splitView.columns; c++) {
                    const taken = [...panes.values()].some((p) => !p.minimized && p.col === c && p.row === r);
                    if (!taken) return { col: c, row: r, width: 1, height: 1 };
                }
            }
            return null;
        };
        app._splitAddPane = vi.fn((sid, slot) => {
            const vp = document.createElement('div');
            vp.getBoundingClientRect = () => ({ left: 400, top: 60, width: 480, height: 500, right: 880, bottom: 560 });
            document.body.appendChild(vp);
            panes.set(sid, { sid, ...slot, minimized: false });
            app.terminals[sid] = { isPage: true, el: vp, pageView: { viewport: vp } };
            return true;
        });

        const row1 = await app.createPageSession({ url: 'https://gemini.google.com/app', name: 'Gemini 1', open: true, openInSplit: true });
        expect(app._splitView.columns).toBe(2);
        expect(row1.display_mode).toBe('split_pane');
        expect(row1.attached).toBe(true);
        expect(panes.has(row1.id)).toBe(true);

        const row2 = await app.createPageSession({ url: 'https://chatgpt.com', name: 'ChatGPT 2', open: true, openInSplit: true });
        expect(app._splitView.rows).toBe(2);
        expect(row2.display_mode).toBe('split_pane');
        expect(row2.attached).toBe(true);
        expect(panes.has(row2.id)).toBe(true);

        // During Split View pane drag or divider drag, docked page viewports are treated as occluded
        // so native child windows park cleanly while the HTML drag ghost moves between cells.
        const vp1 = app.terminals[row1.id].pageView.viewport;
        expect(app._isPageViewportOccluded(vp1)).toBe(false);
        app._splitView.cancelPaneDrag = () => {};
        expect(app._isPageViewportOccluded(vp1)).toBe(true);
        app._splitView.cancelPaneDrag = null;
        app._splitView.cancelDividerDrag = () => {};
        expect(app._isPageViewportOccluded(vp1)).toBe(true);
        app._splitView.cancelDividerDrag = null;
        expect(app._isPageViewportOccluded(vp1)).toBe(false);
    });

    it('marks Osan header bar as a Tauri window drag region on macOS overlay windows without hijacking buttons', () => {
        const AgentPanelMixin = loadMixinClass('agent_panel.js');
        document.documentElement.classList.add('omt-mac-overlay');
        document.body.innerHTML = '<div id="agentView"></div>';
        try {
            const app = new AgentPanelMixin();
            app._agentT = (k) => k;
            app._agentEnabled = () => true;
            app._agentState = { sessions: [], sessionId: null };
            app._agentBuildDom();

            const header = document.querySelector('#agentView .agent-header');
            expect(header).toBeTruthy();
            expect(header.hasAttribute('data-tauri-drag-region')).toBe(true);
            expect(header.querySelector('.agent-header-start').hasAttribute('data-tauri-drag-region')).toBe(true);
            expect(header.querySelector('.agent-brand').hasAttribute('data-tauri-drag-region')).toBe(true);
            expect(header.querySelector('.agent-brand-mark').hasAttribute('data-tauri-drag-region')).toBe(true);
            expect(header.querySelector('.agent-brand-copy').hasAttribute('data-tauri-drag-region')).toBe(true);
            expect(header.querySelector('.agent-header-actions').hasAttribute('data-tauri-drag-region')).toBe(true);

            // Interactive buttons must NOT carry data-tauri-drag-region so clicks remain responsive.
            for (const btn of header.querySelectorAll('button')) {
                expect(btn.hasAttribute('data-tauri-drag-region')).toBe(false);
            }
        } finally {
            document.documentElement.classList.remove('omt-mac-overlay');
        }
    });

    it('preserves persisted Osan lastSessionId across synchronous startup _agentSaveUiState calls and restores it on init', async () => {
        const prevWinLabel = window.__OMT_WINDOW_LABEL__;
        const prevNormalWin = window.__OMT_NORMAL_WINDOW__;
        delete window.__OMT_WINDOW_LABEL__;
        delete window.__OMT_NORMAL_WINDOW__;
        try {
        const AgentPanelMixin = loadMixinClass('agent_panel.js');
        localStorage.setItem('omt_agent_window_states_v1', JSON.stringify({
            'win:main': {
                open: true,
                placement: 'dock',
                lastSessionId: 'agent-prev-session-42',
                lastSessionTitle: 'Previous Work',
                sidebarTab: 'sessions',
                dockWidth: 460,
                updatedAt: Date.now(),
            },
        }));
        const app = new AgentPanelMixin();
        app._agentInOwnWindow = () => false;
        app._agentPlacement = () => 'dock';
        app._agentDocked = true;
        app._agentState = { sessionId: null, sessions: [{ id: 'agent-prev-session-42', title: 'Previous Work' }], sidebarTab: 'sessions' };
        app._agentPendingRestoreUi = app._agentReadUiState();
        app._agentSwitchSidebarTab = vi.fn();
        app._agentRestoreDraftFor = vi.fn(async () => {});
        app._agentRecoverInterruptedSessions = vi.fn(async () => {});
        app._agentSwitchSession = vi.fn(async (id) => {
            app._agentState.sessionId = id;
            return true;
        });

        // Simulate synchronous `_agentSaveUiState()` fired by `switchAgentView(true)` / `_agentShowDocked()`
        // BEFORE `_agentRestoreSessionOnInit()` finishes.
        app._agentSaveUiState();
        const mid = app._agentReadUiState();
        expect(mid.lastSessionId).toBe('agent-prev-session-42');
        expect(mid.lastSessionTitle).toBe('Previous Work');

        // Async init restore must switch straight into the previously open Osan session.
        await app._agentRestoreSessionOnInit();
        expect(app._agentSwitchSession).toHaveBeenCalledWith('agent-prev-session-42');
        expect(app._agentState.sessionId).toBe('agent-prev-session-42');
        expect(app._agentInitRestored).toBe(true);

        // Once restored, explicitly starting a new chat (sessionId = null) IS allowed to clear lastSessionId.
        app._agentState.sessionId = null;
        app._agentSaveUiState();
        expect(app._agentReadUiState().lastSessionId).toBeNull();
        } finally {
            if (prevWinLabel !== undefined) window.__OMT_WINDOW_LABEL__ = prevWinLabel;
            else delete window.__OMT_WINDOW_LABEL__;
            if (prevNormalWin !== undefined) window.__OMT_NORMAL_WINDOW__ = prevNormalWin;
            else delete window.__OMT_NORMAL_WINDOW__;
        }
    });
});
