// @vitest-environment jsdom
import { describe, it, expect, vi, beforeEach } from 'vitest';
import {
    AcpSessionView,
    ACP_FOLD_PAGE_SIZE,
    ACP_TOOL_PREVIEW_MAX_CHARS,
    ACP_DIFF_PREVIEW_MAX_LINES,
    parseAtFileQuery,
    renderSafeMarkdown,
    rewriteCodexSlashSkills,
} from '../acp_view.js';
import { readSource, fragmentClass } from './helpers/source.js';
import { sessionMethods } from './helpers/sessions.js';

const dialogMethods = fragmentClass(readSource('js/dialog.js')).prototype;

describe('ACP idle/memory policy, keep_alive pin, sent image thumbnail, and resume auto session name', () => {
    beforeEach(() => {
        document.body.innerHTML = '';
        localStorage.clear();
    });

    it('renders thumbnail preview on sent user image attachment when locally cached and handles keep_alive toggle', async () => {
        const host = document.createElement('div');
        document.body.appendChild(host);
        const sent = [];
        const view = new AcpSessionView(host, {
            sessionId: 'dev1~acp-thumb',
            session: { id: 'dev1~acp-thumb', agent_id: 'claude', agent_name: 'Claude Code', keep_alive: false },
            sendCommand: (cmd) => { sent.push(cmd); return true; },
            uploadAttachment: async (f) => `/tmp/omtc/acp-${f.name}`,
            t: (_k, fb) => fb || _k,
        });
        const emit = (seq, event) => view.handleRawOutput(JSON.stringify({ v: 1, seq, ts: Date.now(), event }) + '\n');
        emit(1, { type: 'agent_status', state: 'idle', capabilities: { attachments: true, queue: true } });

        // Stage a local PNG image with previewUrl and send it
        const file = new File([new Uint8Array([0x89, 0x50, 0x4e, 0x47])], 'demo.png', { type: 'image/png' });
        view.pendingAttachments.push({
            id: 'att-1',
            kind: 'image',
            name: 'demo.png',
            mime_type: 'image/png',
            size: file.size,
            file,
            path: null,
            data_b64: null,
            previewUrl: 'data:image/png;base64,iVBORw0KGgo=',
            reading: false,
            uploading: false,
        });
        view.textarea.value = 'Look at this';
        await view._submitPrompt();

        emit(2, {
            type: 'user_message',
            turn_id: 't-1',
            text: 'Look at this',
            attachments: [{ kind: 'image', name: 'demo.png', path: '/tmp/omtc/acp-demo.png', mime_type: 'image/png' }],
        });
        view._renderStream();

        const thumb = host.querySelector('.acp-user-attach-chip.has-thumb img.acp-user-attach-thumb');
        expect(thumb).not.toBeNull();
        expect(thumb.src).toContain('data:image/png;base64,');

        // Toggle keep_alive via header pin button
        const pinBtn = host.querySelector('.acp-keep-alive-btn');
        expect(pinBtn.getAttribute('aria-pressed')).toBe('false');
        pinBtn.click();
        expect(pinBtn.getAttribute('aria-pressed')).toBe('true');
        expect(sent).toContainEqual({ op: 'set_keep_alive', keep_alive: true });

        // Memory pressure sleep reason is reflected in status pill
        emit(3, { type: 'agent_status', state: 'sleeping', reason: 'memory_pressure' });
        view._renderHeader();
        expect(host.querySelector('.acp-status-pill').textContent).toBe('Sleeping (RAM)');
        view.destroy();
    });

    it('auto-selects single matching historical session, hides manual ID btn, toggles with check mark, and updates session name', () => {
        document.body.innerHTML = `
            <input id="newSessionKind" value="acp">
            <select id="newAcpAgentSelect"><option value="claude" selected>Claude</option></select>
            <input id="newAcpCwd" value="/home/user/project-alpha">
            <input id="newName" value="">
            <div id="newAcpResumeSelected" hidden><span id="newAcpResumeSelectedTitle"></span><span id="newAcpResumeSelectedMeta"></span><button id="newAcpResumeModeBtn"></button></div>
            <input id="newAcpResumeFilter">
            <div id="newAcpResumePicker">
                <div id="newAcpResumeStatus" hidden></div>
                <div id="newAcpResumeList"></div>
                <button id="newAcpResumeMoreBtn" hidden></button>
                <button id="newAcpResumeManualBtn" hidden></button>
            </div>`;
        const app = Object.assign(Object.create(dialogMethods), {
            t: (k) => k,
            _nsUserEditedName: false,
            _nsLastAutoAcpName: '',
        });

        app._updateAutoAcpSessionName();
        expect(document.getElementById('newName').value).toBe('project-alpha');

        const st = app._ensureNsAcpResumeState();
        st.open = true;
        st.items = [
            { session_id: 'hist-123', title: '修复 Markdown 多级列表渲染\uFFFD...', cwd: '/home/user/project-beta', updated_at: new Date().toISOString() },
        ];
        st.filter = 'Markdown';
        app._renderNsAcpResumeUi();

        // Single matching item auto-selects, displays check mark, updates session name, and hides manual ID button
        expect(st.selected?.session_id).toBe('hist-123');
        expect(document.getElementById('newAcpCwd').value).toBe('/home/user/project-beta');
        expect(document.getElementById('newName').value).toBe('修复 Markdown 多级列表渲染...');
        expect(document.querySelector('#newAcpResumeList .ns-acp-resume-item-check')?.textContent).toBe('✓');
        expect(document.getElementById('newAcpResumeManualBtn').hidden).toBe(true);

        // Clicking again toggles off selection, removes check mark, and reverts session name to dir basename
        app._selectNsAcpResumeItem(st.items[0], { toggle: true, closePicker: false });
        expect(st.selected).toBeNull();
        expect(document.querySelector('#newAcpResumeList .ns-acp-resume-item-check')).toBeNull();
        expect(document.getElementById('newName').value).toBe('project-beta');

        // Clicking once more selects it again and restores the historical session name
        app._selectNsAcpResumeItem(st.items[0], { toggle: true, closePicker: false });
        expect(st.selected?.session_id).toBe('hist-123');
        expect(document.getElementById('newName').value).toBe('修复 Markdown 多级列表渲染...');

        // Non-matching filter shows the manual ID button
        st.filter = 'custom-manual-sid';
        app._renderNsAcpResumeUi();
        expect(document.getElementById('newAcpResumeManualBtn').hidden).toBe(false);
        st.selected = null;
        app._bindNsAcpResumeKeys();
        document.getElementById('newAcpResumeFilter').dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter' }));
        expect(st.selected).toBeNull();
    });

    it('setDeviceAcpPolicy sends set_acp_policy catalog op and caches updated policy & stats', async () => {
        const requests = [];
        const app = Object.assign(Object.create(sessionMethods), {
            _deviceViewerTarget: () => ({ deviceId: 'dev1' }),
            _sessionT: (k) => k,
            _requestDeviceCatalog: async (_target, op) => {
                requests.push(op);
                return {
                    acp_policy: { idle_sleep_secs: op.idle_sleep_secs, memory_budget_pct: op.memory_budget_pct },
                    acp_memory_stats: { total_system_bytes: 16e9, budget_bytes: 4.8e9, active_rss_bytes: 5e8, awake_sessions: 2, keep_alive_sessions: 1 },
                };
            },
        });

        await app.setDeviceAcpPolicy('dev1', { idle_sleep_secs: 300, memory_budget_pct: 30 });
        expect(requests).toEqual([{ op: 'set_acp_policy', idle_sleep_secs: 300, memory_budget_pct: 30 }]);
        expect(app._deviceAcpPolicies.get('dev1')).toMatchObject({ idle_sleep_secs: 300, memory_budget_pct: 30 });
        expect(app._deviceAcpMemoryStats.get('dev1').keep_alive_sessions).toBe(1);
    });

    it('preserves live omtc catalog client_version over stale omts server version during workspace device refresh', async () => {
        const app = Object.assign(Object.create(sessionMethods), {
            _workspaceServerRequest: async () => ({
                devices: [{
                    id: 'dev-a',
                    name: 'Mech',
                    client_os: 'linux',
                    client_version: '5.0.0',
                    catalog_on_device: true,
                    connected: true,
                }],
            }),
            _syncedDeviceName: () => '',
            _deviceCatalogOnline: new Set(),
            _deviceCatalogFailed: new Set(),
        });

        app._saveSyncedDeviceMeta('acct_1~dev-a', { client_os: 'linux', client_version: '5.8.1' });
        const list = await app._workspaceDevices({ id: 'acct_1', name: 'Prod' });
        expect(list[0].client_version).toBe('5.8.1');

        // Also survives reload from localStorage before live catalog reconnects.
        app._liveDeviceMeta = new Map();
        const afterReload = await app._workspaceDevices({ id: 'acct_1', name: 'Prod' });
        expect(afterReload[0].client_version).toBe('5.8.1');
    });

    it('creates compact new session modal layout with inline Provider/Name and Initial Prompt last', () => {
        const bodyHtml = readSource('body.html');
        const styles = readSource('styles.css');
        const container = document.createElement('div');
        container.innerHTML = bodyHtml;

        expect(container.querySelector('#newAcpAgentField').classList.contains('modal-field-inline')).toBe(true);
        expect(container.querySelector('#newAcpAgentField label')).not.toBeNull();
        expect(container.querySelector('#newAcpPermField').classList.contains('modal-field-inline')).toBe(true);
        expect(container.querySelector('#newAcpPermField label')).not.toBeNull();
        expect(container.querySelector('#newAcpProviderField').classList.contains('modal-field-inline')).toBe(true);
        expect(container.querySelector('#newSessionNameField').classList.contains('modal-field-inline')).toBe(true);

        const paramsBody = container.querySelector('#newSessionParamsBody');
        const lastField = paramsBody.lastElementChild;
        expect(lastField?.id).toBe('newAcpInitialPromptField');

        // Session context menu icon templates include pin/unpin icons matching all other items.
        const iconTpl = container.querySelector('#sessionContextIcons');
        expect(iconTpl.content.querySelector('[data-icon="ctx-toggle-acp-keep-alive-pin"]')).not.toBeNull();
        expect(iconTpl.content.querySelector('[data-icon="ctx-toggle-acp-keep-alive-unpin"]')).not.toBeNull();

        // User bubble shrinks to fit short text, caps at 75% wide / 85% narrow, and clamps attachment chips inside bubble.
        expect(styles).toMatch(/\.acp-user-bubble\s*\{[^}]*width:\s*fit-content;[^}]*max-width:\s*75%/s);
        expect(styles).toMatch(/@media\s*\(max-width:\s*768px\)\s*\{[^}]*\.acp-user-bubble\s*\{[^}]*max-width:\s*85%/s);
        expect(styles).toMatch(/\.acp-user-attach-chip\s*\{[^}]*max-width:\s*100%/s);
    });

    it('registers ACP image preview with popup escape/back stack and shows tooltip when toggling desktop pin button', async () => {
        const root = document.createElement('div');
        document.body.appendChild(root);
        const escapeStack = [];
        const sent = [];
        const view = new AcpSessionView(root, {
            sessionId: 's1',
            session: { id: 's1', name: 'test', keep_alive: false },
            isMobile: false,
            t: (_k, fb) => fb || _k,
            sendCommand: (cmd) => { sent.push(cmd); return true; },
            registerPopupEscape: (el, onEscape) => {
                const entry = { el, onEscape };
                escapeStack.push(entry);
                return () => {
                    const idx = escapeStack.indexOf(entry);
                    if (idx >= 0) escapeStack.splice(idx, 1);
                };
            },
        });

        // Desktop pin button click toggles keep_alive and surfaces explanatory tooltip.
        view.keepAliveBtn.click();
        expect(sent).toEqual([{ op: 'set_keep_alive', keep_alive: true }]);
        expect(root.querySelector('.acp-copy-tooltip')?.textContent).toContain('pinned');

        // Image preview registers with popup-escape (consumed by Android back channel) and closes on invoke.
        await view._openLocalAttachmentPreview({
            kind: 'image',
            name: 'shot.png',
            mime_type: 'image/png',
            previewUrl: 'data:image/png;base64,iVBORw0KGgo=',
        });
        expect(root.querySelector('.acp-attach-modal-backdrop')).not.toBeNull();
        expect(escapeStack.length).toBeGreaterThan(0);
        escapeStack[escapeStack.length - 1].onEscape();
        expect(root.querySelector('.acp-attach-modal-backdrop')).toBeNull();
        expect(escapeStack).toHaveLength(0);

        view.destroy();
    });

    it('renders circular quota ring for smallest limit window and details in popover, and disables menu text selection', async () => {
        const styles = readSource('styles.css');
        expect(styles).toMatch(/#deviceContextMenu[\s\S]*user-select:\s*none;/);
        expect(styles).toMatch(/\.acp-ctx-breakdown-grid\s*\{[^}]*grid-template-columns:\s*repeat\(3,\s*minmax\(0,\s*1fr\)\)/s);

        const root = document.createElement('div');
        document.body.appendChild(root);
        const sent = [];
        const view = new AcpSessionView(root, {
            sessionId: 's2',
            session: { id: 's2', name: 'agy', agent_id: 'antigravity', agent_name: 'Antigravity' },
            isMobile: false,
            t: (_k, fb) => fb || _k,
            sendCommand: (cmd) => { sent.push(cmd); return true; },
        });
        const emit = (seq, event) => view.handleRawOutput(JSON.stringify({ v: 1, seq, ts: Date.now(), event }) + '\n');
        view.models = { currentModelId: 'gemini-4-neon', availableModels: [{ modelId: 'gemini-4-neon', name: 'Gemini 4 Neon' }] };
        emit(1, {
            type: 'subscription_quota',
            quota: {
                agent_id: 'antigravity',
                plan: 'pro',
                updated_at_ms: Date.now(),
                groups: [
                    {
                        name: 'Claude and GPT models',
                        models_hint: 'Claude Opus 5.5',
                        windows: [{ window: 'weekly', window_minutes: 10080, remaining_pct: 100 }],
                    },
                    {
                        name: 'Gemini Models',
                        models_hint: 'Gemini 4 Neon, Gemini 4 Carbon',
                        windows: [
                            { window: 'weekly', window_minutes: 10080, remaining_pct: 13, resets_at: '2026-12-14T05:53:21Z' },
                            { window: '5h', window_minutes: 300, remaining_pct: 95, resets_at: '2026-12-13T22:21:55Z' },
                        ],
                    },
                ],
            },
        });
        view._renderComposerFooter();

        // Ring matches Gemini Models group and renders dual concentric rings:
        // outer = 5h (95%, healthy), inner = weekly (13%, warn).
        const ring = root.querySelector('.acp-quota-ring');
        expect(ring.hidden).toBe(false);
        expect(ring.classList.contains('is-dual')).toBe(true);
        expect(ring.classList.contains('is-warn')).toBe(true);
        expect(ring.dataset.window).toBe('5h');
        expect(ring.dataset.remainingPct).toBe('95');
        expect(ring.dataset.secondaryWindow).toBe('weekly');
        expect(ring.dataset.secondaryRemainingPct).toBe('13');
        const outerArc = ring.querySelector('.acp-quota-ring-arc.acp-quota-ring-outer');
        const innerArc = ring.querySelector('.acp-quota-ring-arc.acp-quota-ring-inner');
        expect(outerArc).not.toBeNull();
        expect(innerArc).not.toBeNull();
        expect(outerArc.dataset.window).toBe('5h');
        expect(outerArc.dataset.remainingPct).toBe('95');
        expect(outerArc.classList.contains('is-warn')).toBe(false);
        expect(innerArc.dataset.window).toBe('weekly');
        expect(innerArc.dataset.remainingPct).toBe('13');
        expect(innerArc.classList.contains('is-warn')).toBe(true);
        expect(Number(outerArc.getAttribute('r'))).toBeGreaterThan(Number(innerArc.getAttribute('r')));

        // Weekly-only subscription falls back to a single ring displaying weekly remaining %.
        emit(2, {
            type: 'subscription_quota',
            quota: {
                agent_id: 'codex',
                plan: 'pro',
                updated_at_ms: Date.now(),
                groups: [{ name: 'Codex', windows: [{ window: 'weekly', window_minutes: 10080, remaining_pct: 70 }] }],
            },
        });
        view._renderComposerFooter();
        expect(ring.classList.contains('is-dual')).toBe(false);
        expect(ring.dataset.window).toBe('weekly');
        expect(ring.dataset.remainingPct).toBe('70');
        expect(ring.dataset.secondaryWindow).toBeUndefined();
        expect(ring.querySelectorAll('.acp-quota-ring-arc').length).toBe(1);

        // Claude model-specific weekly group pairs with shared 5h group into dual concentric rings.
        view.models = { currentModelId: 'claude-opus-4-6', availableModels: [{ modelId: 'claude-opus-4-6', name: 'Claude Opus' }] };
        emit(3, {
            type: 'subscription_quota',
            quota: {
                agent_id: 'claude',
                plan: 'max',
                updated_at_ms: Date.now(),
                groups: [
                    {
                        name: 'Claude',
                        windows: [
                            { window: '5h', window_minutes: 300, remaining_pct: 0 },
                            { window: 'weekly', window_minutes: 10080, remaining_pct: 64 },
                        ],
                    },
                    {
                        name: 'Claude Opus',
                        models_hint: 'Opus',
                        windows: [{ window: 'weekly', window_minutes: 10080, remaining_pct: 52 }],
                    },
                ],
            },
        });
        view._renderComposerFooter();
        expect(ring.classList.contains('is-dual')).toBe(true);
        expect(ring.classList.contains('is-danger')).toBe(true);
        expect(ring.dataset.window).toBe('5h');
        expect(ring.dataset.remainingPct).toBe('0');
        expect(ring.dataset.secondaryWindow).toBe('weekly');
        expect(ring.dataset.secondaryRemainingPct).toBe('52');
        expect(ring.querySelector('.acp-quota-ring-arc.acp-quota-ring-outer').classList.contains('is-empty')).toBe(true);
        expect(ring.querySelector('.acp-quota-ring-arc.acp-quota-ring-inner').classList.contains('is-danger')).toBe(false);

        // Restore weekly-only snapshot for popover check below.
        emit(4, {
            type: 'subscription_quota',
            quota: {
                agent_id: 'codex',
                plan: 'pro',
                updated_at_ms: Date.now(),
                groups: [{ name: 'Codex', windows: [{ window: 'weekly', window_minutes: 10080, remaining_pct: 70 }] }],
            },
        });
        view._renderComposerFooter();

        // Opening popover renders quota section and sends refresh_quota.
        view._openModelPicker();
        view.modelPopover.hidden = false;
        view._footerState = null;
        view._renderComposerFooter();
        expect(sent.some((c) => c.op === 'refresh_quota')).toBe(true);
        expect(view.quotaSection.hidden).toBe(false);
        expect(view.quotaSection.textContent).toContain('70%');

        view.destroy();
    });

    it('persists per-device Agent default working directory and toggles recent CWDs via inner button without focusing input', () => {
        const deviceMethods = fragmentClass(readSource('js/devices.js')).prototype;
        const devApp = Object.create(deviceMethods);
        expect(devApp.getDeviceAcpDefaultCwd('dev-cwd-1')).toBe('');
        devApp.setDeviceAcpDefaultCwd('dev-cwd-1', '/home/robin/code/demo');
        expect(devApp.getDeviceAcpDefaultCwd('dev-cwd-1')).toBe('/home/robin/code/demo');

        document.body.innerHTML = `
            <div class="ns-cwd-picker-wrap">
                <div class="ns-cwd-input-box">
                    <input id="newAcpCwd" value="">
                    <button id="newAcpRecentCwdBtn" hidden></button>
                </div>
                <div id="newAcpRecentCwds" hidden></div>
            </div>`;
        const dlg = Object.assign(Object.create(dialogMethods), {
            getDeviceAcpDefaultCwd: (id) => devApp.getDeviceAcpDefaultCwd(id),
            _selectedNewSessionDeviceId: () => 'dev-cwd-1',
            _closeNsCwdBrowser: () => {},
            _bindNewSessionAutoNameInputs: () => {},
            _updateAutoAcpSessionName: () => {},
        });
        dlg._rememberDeviceRecentCwd('dev-cwd-1', '/home/robin/code/b');
        dlg._rememberDeviceRecentCwd('dev-cwd-1', '/home/robin/code/a');
        dlg._syncNewSessionDeviceExtras(null, true);
        expect(document.getElementById('newAcpCwd').value).toBe('/home/robin/code/demo');

        const recentBtn = document.getElementById('newAcpRecentCwdBtn');
        const recentMenu = document.getElementById('newAcpRecentCwds');
        expect(recentBtn.hidden).toBe(false);
        expect(recentMenu.hidden).toBe(true);

        dlg._toggleRecentCwdDropdown('newAcpCwd', 'newAcpRecentCwds', recentBtn);
        expect(recentMenu.hidden).toBe(false);
        expect(recentBtn.getAttribute('aria-expanded')).toBe('true');
        expect(document.activeElement).not.toBe(document.getElementById('newAcpCwd'));

        dlg._toggleRecentCwdDropdown('newAcpCwd', 'newAcpRecentCwds', recentBtn);
        expect(recentMenu.hidden).toBe(true);
        expect(recentBtn.getAttribute('aria-expanded')).toBe('false');

        // Per-agent default provider/model and use_last toggle.
        devApp.setDeviceAcpAgentDefaults('dev-cwd-1', 'claude', { provider_id: 'ds', model_id: 'deepseek-v4.1-flash' });
        expect(devApp.getEffectiveDeviceAcpAgentDefaults('dev-cwd-1', 'claude')).toEqual({
            provider_id: 'ds',
            model_id: 'deepseek-v4.1-flash',
        });
        devApp.recordDeviceAcpLastSelection('dev-cwd-1', 'claude', { provider_id: 'glm', model_id: 'glm-5' });
        // With use_last off, explicit per-agent defaults still win.
        expect(devApp.getEffectiveDeviceAcpAgentDefaults('dev-cwd-1', 'claude')).toEqual({
            provider_id: 'ds',
            model_id: 'deepseek-v4.1-flash',
        });
        // With use_last on, last used provider/model takes precedence.
        devApp.setDeviceAcpUseLastSelection('dev-cwd-1', true);
        expect(devApp.getEffectiveDeviceAcpAgentDefaults('dev-cwd-1', 'claude')).toEqual({
            provider_id: 'glm',
            model_id: 'glm-5',
        });
    });

    it('patches xterm DomRenderer selection clear bug and clears stale ghost highlight even when hasSelection is false', () => {
        const termMethods = fragmentClass(readSource('js/terminal.js')).prototype;
        const app = Object.assign(Object.create(termMethods), {
            _disarmSelectionUnfreeze: () => {},
            _hideTerminalSelectionLinkChooser: () => {},
            _removeSelectionHandles: () => {},
            _hideSelectionMagnifier: () => {},
            _clearTerminalSelectionFreeze: () => {},
            _sweepNativeTerminalSelection: () => {},
        });
        const selContainer = document.createElement('div');
        selContainer.appendChild(document.createElement('div'));
        let clearedModel = 0;
        let clearedRowFactory = 0;
        let refreshedRows = null;
        const renderer = {
            _selectionRenderModel: {
                hasSelection: true,
                selectionStart: [0, 5],
                selectionEnd: [40, 8],
                clear() {
                    clearedModel += 1;
                    this.hasSelection = false;
                    this.selectionStart = undefined;
                    this.selectionEnd = undefined;
                },
            },
            _rowFactory: {
                _selectionStart: [0, 5],
                _selectionEnd: [40, 8],
                handleSelectionChanged(s, e) {
                    clearedRowFactory += 1;
                    this._selectionStart = s;
                    this._selectionEnd = e;
                },
            },
            _selectionContainer: selContainer,
            handleSelectionChanged(s, e) {
                // Reproduces upstream xterm.js DomRenderer early return bug without clearing _selectionRenderModel.
                this._selectionContainer.replaceChildren();
                this._rowFactory.handleSelectionChanged(s, e);
                if (!s || !e) return;
            },
        };
        let clearSelectionCalls = 0;
        const term = {
            rows: 24,
            hasSelection: () => false,
            clearSelection: () => { clearSelectionCalls += 1; },
            refresh: (start, end) => { refreshedRows = [start, end]; },
            _core: { _renderService: { _renderer: { value: renderer } } },
        };

        // 1. Patch ensures handleSelectionChanged(undefined, undefined) clears _selectionRenderModel.
        app._patchDomRendererSelectionClear(term);
        renderer.handleSelectionChanged(undefined, undefined, false);
        expect(clearedModel).toBe(1);
        expect(renderer._selectionRenderModel.selectionStart).toBeUndefined();

        // 2. Simulate pre-existing stale DOM highlight while hasSelection() is false;
        //    _hideTerminalSelectionOverlay must still force-clear it and refresh rows.
        selContainer.appendChild(document.createElement('div'));
        renderer._rowFactory._selectionStart = [0, 10];
        renderer._rowFactory._selectionEnd = [40, 12];
        renderer._selectionRenderModel.selectionStart = [0, 10];
        renderer._selectionRenderModel.selectionEnd = [40, 12];
        renderer._selectionRenderModel.hasSelection = true;
        app.terminals = { s1: { sessionId: 's1', term } };

        expect(app._hasStaleTerminalSelectionPaint(term)).toBe(true);
        app._hideTerminalSelectionOverlay();
        expect(clearSelectionCalls).toBe(1);
        expect(selContainer.childElementCount).toBe(0);
        expect(renderer._rowFactory._selectionStart).toBeUndefined();
        expect(renderer._selectionRenderModel.selectionStart).toBeUndefined();
        expect(refreshedRows).toEqual([0, 23]);
        expect(clearedRowFactory).toBeGreaterThanOrEqual(2);
    });

    it('sends historical session title on in-session resume/fork and syncs OMT session name from session_ready and session_name_update', () => {
        const host = document.createElement('div');
        document.body.appendChild(host);
        const sent = [];
        const renamedTo = [];
        const view = new AcpSessionView(host, {
            sessionId: 'acp-rename-sync-1',
            session: { agent_id: 'codex', agent_name: 'Codex', cwd: '/repo', agent_state: 'idle' },
            sendCommand: (cmd) => { sent.push(cmd); return Promise.resolve(true); },
            onSessionNameChanged: (name) => renamedTo.push(name),
            historyCache: null,
        });
        view.historyItems = [{ session_id: 'hist-1', cwd: '/repo', title: 'Fix cron PATH bug' }];
        view._triggerLoadExternalSession('hist-1', '/repo', false);
        view._triggerLoadExternalSession('hist-1', '/repo', true, 'Forked title');

        expect(sent[0]).toEqual({
            op: 'load_session',
            session_id: 'hist-1',
            cwd: '/repo',
            fork: false,
            title: 'Fix cron PATH bug',
        });
        expect(sent[1]).toEqual({
            op: 'load_session',
            session_id: 'hist-1',
            cwd: '/repo',
            fork: true,
            title: 'Forked title',
        });

        view.handleWireEvent({
            v: 1,
            seq: 1,
            event: { type: 'session_ready', acp_session_id: 'hist-1', session_name: 'Fix cron PATH bug' },
        });
        view.handleWireEvent({
            v: 1,
            seq: 2,
            event: { type: 'session_name_update', name: 'Renamed by agent' },
        });
        expect(renamedTo).toEqual(['Fix cron PATH bug', 'Renamed by agent']);
        view.destroy();
    });

    it('renders concrete quota reset clock time, banked resets count, and removes artificial 420px popover cap', () => {
        const styles = readSource('styles.css');
        expect(styles).not.toMatch(/\.acp-model-ctx-popover\s*\{[^}]*min\(420px/s);
        expect(styles).toMatch(/body\.omt-toolbar-bottom:not\(\.omt-split-active\)\s+#app\s*>\s*#header\s*\{[^}]*touch-action:\s*none/s);
        expect(styles).toMatch(/\.file-breadcrumb-bar\.is-bc-expanded\s*\{[^}]*flex-wrap:\s*wrap/s);

        const host = document.createElement('div');
        document.body.appendChild(host);
        const futureMs = Date.now() + 2 * 3600 * 1000 + 15 * 60 * 1000;
        const view = new AcpSessionView(host, {
            agentId: 'antigravity',
            t: (k, vars) => {
                if (k === 'acp_quota_resets_at') return `${vars.at} 重置 (${vars.time})`;
                if (k === 'acp_quota_banked_resets_count') return `可用 ${vars.n} 次`;
                if (k === 'acp_quota_banked_reset_use') return '使用 Reset';
                return k;
            },
            sendCommand: () => Promise.resolve(),
        });
        view.handleWireEvent({
            v: 1,
            seq: 1,
            event: {
                type: 'subscription_quota',
                quota: {
                    agent_id: 'antigravity',
                    updated_at_ms: Date.now(),
                    groups: [{
                        name: 'Gemini Models',
                        windows: [{ window: '5h', window_minutes: 300, remaining_pct: 90, resets_at_ms: futureMs }],
                    }],
                    banked_resets: [{
                        reset_id: 'rst-1',
                        display_label: 'Weekly Reset',
                        remaining_count: 2,
                        claimable: true,
                    }],
                },
            },
        });
        view.modelCtxBtn.click();
        const resetText = host.querySelector('.acp-quota-reset')?.textContent || '';
        expect(resetText).toMatch(/\d{2}:\d{2}\s*重置/);
        expect(host.querySelector('.acp-quota-banked-count')?.textContent).toBe('可用 2 次');
        const useBtn = host.querySelector('.acp-quota-banked-use-btn');
        expect(useBtn).toBeTruthy();
        expect(host.querySelector('.acp-quota-banked-hint').hidden).toBe(true);
        useBtn.click();
        expect(host.querySelector('.acp-quota-banked-hint').hidden).toBe(false);
        view.destroy();
    });

    it('syncs device Agent settings to/from omtc and migrates LLM providers across devices', async () => {
        const sentOps = [];
        const app = Object.assign(Object.create(sessionMethods), {
            _deviceViewerTarget: (id) => ({ deviceId: id }),
            _sessionT: (k) => k,
            _requestDeviceCatalog: async (target, op) => {
                sentOps.push({ target: target.deviceId, op });
                if (op.op === 'set_acp_policy') {
                    return {
                        acp_policy: {
                            idle_sleep_secs: 3600,
                            memory_budget_pct: 20,
                            permission_mode: op.permission_mode || 'inherit',
                            default_cwd: op.default_cwd ?? '/work/synced',
                            use_last_selection: Boolean(op.use_last_selection),
                            agent_defaults: op.agent_defaults || {},
                            last_selections: op.last_selections || {},
                            known_models: op.known_models || {},
                        },
                    };
                }
                if (op.op === 'export_llm_providers') {
                    return {
                        llm_providers_export: [
                            { id: 'ds', name: 'DeepSeek', protocol: 'openai', base_url: 'https://api.deepseek.com/v1', api_key: 'sk-test' },
                        ],
                    };
                }
                if (op.op === 'import_llm_providers') {
                    return { llm_import_count: op.providers.length, llm_providers: [] };
                }
                return {};
            },
        });
        // Copy DeviceManager methods onto app so sync helpers run together.
        const devMethods = fragmentClass(readSource('js/devices.js')).prototype;
        for (const name of Object.getOwnPropertyNames(devMethods)) {
            if (name !== 'constructor' && typeof devMethods[name] === 'function' && !(name in app)) {
                app[name] = devMethods[name];
            }
        }
        // Hydrate from omtc catalog push (cross-omtn sync)
        app._applyDeviceAcpPolicyMeta('dev-sync', {
            acp_policy: {
                idle_sleep_secs: 1800,
                memory_budget_pct: 25,
                permission_mode: 'yolo',
                default_cwd: '/srv/project',
                use_last_selection: true,
                agent_defaults: { claude: { provider_id: 'ds', model_id: 'deepseek-v4.1-flash' } },
                last_selections: {},
                known_models: { claude: [{ id: 'claude-opus-4-6', name: 'Claude Opus 4.6' }] },
            },
        });
        expect(app.getDeviceAcpPermissionModeOverride('dev-sync')).toBe('yolo');
        expect(app.getDeviceAcpDefaultCwd('dev-sync')).toBe('/srv/project');
        expect(app.getDeviceAcpUseLastSelection('dev-sync')).toBe(true);
        expect(app.getDeviceAcpAgentDefaults('dev-sync', 'claude')).toEqual({
            provider_id: 'ds',
            model_id: 'deepseek-v4.1-flash',
        });
        expect(app.getDeviceAcpKnownModels('dev-sync', 'claude')[0].id).toBe('claude-opus-4-6');

        // Saving default CWD pushes patch to omtc
        app.setDeviceAcpDefaultCwd('dev-sync', '/srv/next');
        await Promise.resolve();
        expect(sentOps.some((e) => e.target === 'dev-sync' && e.op.op === 'set_acp_policy' && e.op.default_cwd === '/srv/next')).toBe(true);

        // Cross-device LLM provider migration exports from source and imports into target
        const mig = await app.migrateDeviceLlmProviders('dev-a', ['dev-b'], ['ds'], { overwrite: true });
        expect(mig.totalImported).toBe(1);
        expect(mig.succeededDevices).toBe(1);
        expect(sentOps.some((e) => e.target === 'dev-a' && e.op.op === 'export_llm_providers')).toBe(true);
        expect(sentOps.some((e) => e.target === 'dev-b' && e.op.op === 'import_llm_providers')).toBe(true);
    });

    it('filters per-agent models by selected provider, formats provider errors clearly, and provides combobox/multi-select/K-unit/sticky-save UX', async () => {
        const devMethods = fragmentClass(readSource('js/devices.js')).prototype;
        const makeModalApp = (catalogImpl, deviceMeta = { id: 'dev-ui', name: 'Box', client_version: '5.8.3', connected: true, catalog_on_device: true }) => {
            const app = Object.assign(Object.create(sessionMethods), {
                allDevices: [deviceMeta],
                _deviceCatalogOnline: new Set([deviceMeta.id]),
                _deviceCatalogFailed: new Set(),
                _deviceViewerTarget: (id) => ({ deviceId: id }),
                _deviceT: (k, params) => {
                    if (k === 'ds_llm_upgrade_hint') return `Upgrade omtc (${params?.version || '?'})`;
                    return k;
                },
                _sessionT: (k) => k,
                escHtml: (s) => String(s ?? '').replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;'),
                escAttr: (s) => String(s ?? '').replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;'),
                tHtml: (k) => k,
                hideDeviceContextMenu: () => {},
                _deviceDirectDetails: () => null,
                _directDeviceProfileId: () => null,
                _compareVersions: (a, b) => {
                    const pa = String(a || '').split('.').map(Number);
                    const pb = String(b || '').split('.').map(Number);
                    for (let i = 0; i < 3; i++) {
                        if ((pa[i] || 0) !== (pb[i] || 0)) return (pa[i] || 0) - (pb[i] || 0);
                    }
                    return 0;
                },
                _deviceProxyUiAvailable: () => false,
                _deviceSupportsPasteImage: () => false,
                getDeviceP2pDisabled: () => false,
                isDevicePasteImageEnabled: () => false,
                getDeviceSessionOverride: () => null,
                setDeviceSessionOverride: () => {},
                getDeviceRecentCwds: () => [],
                _requestDeviceCatalog: catalogImpl,
            });
            for (const name of Object.getOwnPropertyNames(devMethods)) {
                if (name !== 'constructor' && typeof devMethods[name] === 'function' && !(name in app)) {
                    app[name] = devMethods[name];
                }
            }
            return app;
        };

        // 1. Old omtc catalog error shows actionable upgrade/retry error box and hides empty state.
        const oldOps = [];
        const oldApp = makeModalApp(
            async (_t, op) => {
                oldOps.push(op);
                if (op.op === 'list_llm_providers_detail') throw new Error('session_catalog_unavailable');
                return {};
            },
            { id: 'dev-old', name: 'OldBox', client_version: '5.8.1', connected: true, catalog_on_device: true },
        );
        oldApp.showDeviceSettingsModal('dev-old');
        const oldOverlay = document.querySelector('[data-device-settings-modal]');
        oldOverlay.querySelector('[data-ds-tab="agent"]').click();
        await new Promise((r) => setTimeout(r, 15));
        expect(oldOverlay.querySelector('[data-ds-agent-proxy]')).toBeNull();
        oldOverlay.querySelector('[data-agent-page="providers"]').click();
        expect(oldOverlay.querySelector('.ds-llm-error-box')).not.toBeNull();
        expect(oldOverlay.querySelector('.ds-llm-error-box').textContent).toContain('Upgrade omtc (5.8.1)');
        expect(oldOverlay.querySelector('[data-ds-llm-retry]')).not.toBeNull();
        oldOverlay.querySelector('[data-ds-llm-upgrade-omtc]').click();
        await new Promise((r) => setTimeout(r, 10));
        expect(oldOps.some((op) => op.op === 'upgrade_omtc')).toBe(true);
        expect(oldOverlay.textContent).not.toContain('ds_llm_empty');
        oldOverlay.querySelector('[data-ds-close]').click();
        expect(document.querySelector('[data-device-settings-modal]')).toBeNull();

        // 2. Full provider editor UX + per-provider model filtering + sticky save + unsaved guard.
        const savedOps = [];
        const providers = [
            {
                id: 'ds',
                name: 'DeepSeek',
                protocol: 'openai',
                base_url: 'https://api.deepseek.com/v1',
                has_api_key: true,
                models: [{
                    id: 'deepseek-v4.1-flash',
                    display_name: 'DeepSeek V4.1 Flash',
                    context_window: 262144,
                    effective_context_window: 131072,
                    max_output_tokens: 65536,
                    thinking_levels: ['low', 'high'],
                    default_thinking_level: 'high',
                }],
            },
            {
                id: 'glm',
                name: 'Zhipu',
                protocol: 'anthropic',
                base_url: 'https://open.bigmodel.cn/api/anthropic',
                has_api_key: true,
                models: [{ id: 'glm-5', display_name: 'GLM 5', context_window: 204800 }],
            },
        ];
        let rejectProxy = false;
        const app = makeModalApp(async (_t, op) => {
            savedOps.push(op);
            if (op.op === 'list_llm_providers_detail') {
                return { llm_providers: providers, llm_providers_detail: providers };
            }
            if (op.agent_proxy) {
                if (rejectProxy) throw new Error('offline');
                return { acp_policy: { ...app._deviceAcpPolicies.get('dev-ui'), agent_proxy: op.agent_proxy } };
            }
            if (op.op === 'set_acp_policy') {
                return { acp_policy: { idle_sleep_secs: op.idle_sleep_secs ?? 3600, memory_budget_pct: op.memory_budget_pct ?? 20 } };
            }
            return { acp_policy: { idle_sleep_secs: 3600, memory_budget_pct: 20 } };
        });
        app._applyDeviceAcpPolicyMeta('dev-ui', {
            acp_policy: {
                idle_sleep_secs: 3600,
                memory_budget_pct: 20,
                agent_proxy: {},
                agent_defaults: { claude: { provider_id: 'ds', model_id: 'deepseek-v4.1-flash' } },
                known_models: { claude: [{ id: 'claude-opus-4-6', name: 'Claude Opus 4.6' }] },
            },
        });
        app.showDeviceSettingsModal('dev-ui');
        const overlay = document.querySelector('[data-device-settings-modal]');
        overlay.querySelector('[data-ds-tab="agent"]').click();
        await new Promise((r) => setTimeout(r, 15));

        // Per-provider model filtering: claude row has provider='ds', so ONLY DeepSeek models appear (not glm-5 or claude-opus-4-6).
        const claudeRow = overlay.querySelector('.ds-acp-agent-default-row[data-ds-agent-id="claude"]');
        for (const name of ['general', 'runtime', 'providers', 'agents']) {
            overlay.querySelector('[data-agent-page="' + name + '"]').click();
            expect([...overlay.querySelectorAll('[data-agent-pane]:not([hidden])')].map(p => p.dataset.agentPane)).toEqual([name]);
        }
        claudeRow.querySelector('summary').click();
        const proxy = claudeRow.querySelector('[data-ds-agent-proxy]');
        expect(proxy.checked).toBe(true);
        proxy.click();
        await new Promise(r => setTimeout(r, 0));
        expect(savedOps.at(-1)).toEqual({ op: 'set_acp_policy', agent_proxy: { claude: false } });
        expect(app._deviceAcpPolicies.get('dev-ui').agent_proxy.claude).toBe(false);
        rejectProxy = true;
        proxy.click();
        await new Promise(r => setTimeout(r, 0));
        expect(proxy.checked).toBe(false);
        expect(proxy.disabled).toBe(false);
        const provSel = claudeRow.querySelector('[data-ds-agent-prov]');
        const modelSel = claudeRow.querySelector('[data-ds-agent-model-select]');
        const optionVals = () => [...modelSel.options].map((o) => o.value);
        expect(optionVals()).toContain('deepseek-v4.1-flash');
        expect(optionVals()).not.toContain('glm-5');
        expect(optionVals()).not.toContain('claude-opus-4-6');

        // Switching provider to 'glm' immediately rebuilds model options to only glm-5.
        provSel.value = 'glm';
        provSel.dispatchEvent(new Event('change', { bubbles: true }));
        expect(optionVals()).toContain('glm-5');
        expect(optionVals()).not.toContain('deepseek-v4.1-flash');

        // Switching provider back to '' (default) restores native claude models only.
        provSel.value = '';
        provSel.dispatchEvent(new Event('change', { bubbles: true }));
        expect(optionVals()).toContain('claude-opus-4-6');
        expect(optionVals()).not.toContain('glm-5');

        // Open provider editor for 'ds' to verify template dropdown, K-unit toggle, and thinking multi-select.
        overlay.querySelector('[data-ds-llm-edit="ds"]').click();
        const tplMenu = overlay.querySelector('[data-ds-llm-tpl-menu]');
        const tplSearch = overlay.querySelector('[data-ds-llm-tpl-search]');
        expect(tplMenu.hidden).toBe(true);
        expect(tplSearch.closest('.omt-cb')?.contains(tplMenu)).toBe(true);
        tplSearch.value = 'deepseek';
        tplSearch.dispatchEvent(new Event('input', { bubbles: true }));
        expect(tplMenu.hidden).toBe(false);
        expect(tplMenu.querySelectorAll('[data-ds-llm-tpl-option]').length).toBeGreaterThan(0);

        // Terminal CLI shortcut switches agent type and provider and copies the generated command.
        const cliCmdEl = overlay.querySelector('[data-ds-cli-cmd]');
        expect(cliCmdEl?.textContent).toBe('omtc agent claude -p ds');
        overlay.querySelector('[data-ds-cli-agent="codex"]').click();
        expect(cliCmdEl?.textContent).toBe('omtc agent codex -p ds');
        const cliProvSel = overlay.querySelector('[data-ds-cli-provider]');
        cliProvSel.value = 'glm';
        cliProvSel.dispatchEvent(new Event('change', { bubbles: true }));
        expect(cliCmdEl?.textContent).toBe('omtc agent codex -p glm');
        const copiedTexts = [];
        Object.defineProperty(navigator, 'clipboard', {
            configurable: true,
            value: { writeText: async (txt) => { copiedTexts.push(txt); } },
        });
        overlay.querySelector('[data-ds-copy-llm-cmd]').click();
        await Promise.resolve();
        expect(copiedTexts).toEqual(['omtc agent codex -p glm']);

        // Token count defaults to K (x1024): 262144 -> 256; toggling unit switches to raw tokens 262144.
        let tokUnitBtn = overlay.querySelector('[data-ds-llm-tok-unit]');
        let tokInput = tokUnitBtn.closest('.ds-llm-tok-wrap').querySelector('input');
        expect(tokUnitBtn.textContent).toBe('K');
        expect(tokUnitBtn.title).toBe('ds_llm_token_unit_tip');
        expect(tokInput.value).toBe('256');
        tokUnitBtn.click();
        tokUnitBtn = overlay.querySelector('[data-ds-llm-tok-unit]');
        tokInput = tokUnitBtn.closest('.ds-llm-tok-wrap').querySelector('input');
        expect(tokUnitBtn.textContent).toBe('tok');
        expect(tokInput.value).toBe('262144');

        // Thinking multi-select dropdown toggles checkbox and updates linked default thinking select.
        const thinkToggle = overlay.querySelector('[data-ds-llm-think-toggle]');
        const thinkMenu = overlay.querySelector('[data-ds-llm-think-menu]');
        const defThinkSel = overlay.querySelector('[data-ds-llm-think-default]');
        expect(thinkMenu.hidden).toBe(true);
        thinkToggle.click();
        expect(thinkMenu.hidden).toBe(false);
        const mediumCb = thinkMenu.querySelector('input[type="checkbox"][value="medium"]');
        mediumCb.checked = true;
        mediumCb.dispatchEvent(new Event('change', { bubbles: true }));
        expect([...defThinkSel.options].map((o) => o.value)).toContain('medium');

        // Cancel provider edit, dirty idle policy, verify sticky Save & 3-option unsaved exit guard.
        overlay.querySelector('[data-ds-llm-cancel]').click();
        const idleSel = overlay.querySelector('#deviceSettingsAcpIdleSleep');
        idleSel.value = '300';
        idleSel.dispatchEvent(new Event('change', { bubbles: true }));
        expect(overlay.querySelector('[data-ds-save]').hidden).toBe(false);
        expect(overlay.querySelector('[data-ds-unsaved-pill]').hidden).toBe(false);

        // Attempting to close opens unsaved confirmation dialog instead of closing.
        overlay.querySelector('[data-ds-close]').click();
        const confirmDlg = overlay.querySelector('[data-ds-unsaved-confirm]');
        expect(confirmDlg.hidden).toBe(false);
        expect(document.querySelector('[data-device-settings-modal]')).not.toBeNull();

        // "Back" keeps modal open for editing.
        overlay.querySelector('[data-ds-unsaved-back]').click();
        expect(confirmDlg.hidden).toBe(true);

        // Close again and pick "Save & Exit" -> saves policy and closes modal.
        overlay.querySelector('[data-ds-close]').click();
        expect(confirmDlg.hidden).toBe(false);
        overlay.querySelector('[data-ds-unsaved-save-exit]').click();
        await new Promise((r) => setTimeout(r, 15));
        expect(savedOps.some((op) => op.op === 'set_acp_policy' && op.idle_sleep_secs === 300)).toBe(true);
        expect(document.querySelector('[data-device-settings-modal]')).toBeNull();
    });

    it('renders keep-alive session context menu item reflecting current state and shows toast/tooltip on toggle', async () => {
        const bodyHtml = readSource('body.html');
        document.body.innerHTML = bodyHtml;
        const menu = document.getElementById('contextMenu');
        const toasts = [];
        const sessionObj = {
            id: 'dev1~s-pin',
            wire_id: 's-pin',
            device_id: 'dev1',
            name: 'Pinned Session',
            session_kind: 'acp',
            status: 'active',
            keep_alive: false,
        };
        const app = Object.assign(Object.create(sessionMethods), {
            sessions: [sessionObj],
            terminals: {},
            attachedSessionId: 'dev1~s-pin',
            _sessionT: (k) => k,
            _sessionTHtml: (k) => k,
            escAttr: (s) => String(s ?? ''),
            _cancelLongPress: () => {},
            _hideSessionColorMenu: () => {},
            _setMenuAnchor: () => {},
            _clearMenuAnchor: () => {},
            hideContextMenu: () => {},
            hideDeviceContextMenu: () => {},
            _placeContextMenu: () => {},
            _deviceViewerTarget: () => null,
            showToast: (msg) => { toasts.push(msg); },
            _requestDeviceCatalog: async () => ({}),
        });

        // Unpinned state: shows unpin icon + unpinned label, no checkmark.
        app.showContextMenu('dev1~s-pin', 10, 10);
        let item = menu.querySelector('[data-act="ctx-toggle-acp-keep-alive"]');
        expect(item.dataset.iconKey).toBe('ctx-toggle-acp-keep-alive-unpin');
        expect(item.textContent).toContain('acp_keep_alive_unpin_menu_label');
        expect(item.getAttribute('aria-checked')).toBe('false');
        expect(item.querySelector('.ctx-item-check')).toBeNull();

        // Toggle -> becomes pinned and emits enabled toast immediately.
        await app.toggleAcpSessionKeepAlive('dev1~s-pin');
        expect(sessionObj.keep_alive).toBe(true);
        expect(toasts).toEqual(['acp_keep_alive_enabled_toast']);

        // Pinned state: shows pin icon + pinned label + checkmark.
        app.showContextMenu('dev1~s-pin', 10, 10);
        item = menu.querySelector('[data-act="ctx-toggle-acp-keep-alive"]');
        expect(item.dataset.iconKey).toBe('ctx-toggle-acp-keep-alive-pin');
        expect(item.textContent).toContain('acp_keep_alive_menu_label');
        expect(item.getAttribute('aria-checked')).toBe('true');
        expect(item.querySelector('.ctx-item-check')).not.toBeNull();

        // Device settings modal shell & layout must clip overflow (single scroll container on .device-settings-content)
        // and footer uses flex layout instead of position:sticky to avoid blank space under footer on mobile WebView.
        const styles = readSource('styles.css');
        expect(styles).toMatch(/\.device-settings-modal\s*\{[^}]*overflow:\s*hidden;/s);
        expect(styles).toMatch(/\.device-settings-layout\s*\{[^}]*overflow:\s*hidden;/s);
        expect(styles).toMatch(/\.device-settings-content\s*\{[^}]*overscroll-behavior:\s*contain;/s);
        expect(styles).toMatch(/\.ds-sticky-actions\s*\{[^}]*flex:\s*none;/s);
        expect(styles).not.toMatch(/\.ds-sticky-actions\s*\{[^}]*position:\s*sticky;/s);
    });

    it('supports Codex direct banked reset confirmation/consume and clears mobile selection drag handles in ACP menu', async () => {
        const host = document.createElement('div');
        document.body.appendChild(host);
        const sent = [];
        const view = new AcpSessionView(host, {
            sessionId: 's-codex-reset',
            session: { id: 's-codex-reset', name: 'codex', agent_id: 'codex', agent_name: 'Codex' },
            isMobile: true,
            t: (k, fb) => fb || k,
            sendCommand: (cmd) => { sent.push(cmd); return true; },
        });
        const emit = (seq, event) => view.handleRawOutput(JSON.stringify({ v: 1, seq, ts: Date.now(), event }) + '\n');
        emit(1, {
            type: 'subscription_quota',
            quota: {
                agent_id: 'codex',
                plan: 'pro',
                updated_at_ms: Date.now(),
                groups: [{
                    name: 'Codex',
                    windows: [{ window: 'weekly', window_minutes: 10080, remaining_pct: 68, resets_at_ms: Date.now() + 3600_000 }],
                }],
                banked_resets: [{
                    reset_id: 'RateLimitResetCredit_123',
                    display_label: 'Full reset',
                    remaining_count: 1,
                    claimable: true,
                    direct_consume: true,
                    expire_time_ms: Date.now() + 86400_000,
                }],
            },
        });
        view.modelCtxBtn.click();
        const useBtn = host.querySelector('.acp-quota-banked-use-btn');
        expect(useBtn).toBeTruthy();
        const confirmBox = host.querySelector('.acp-quota-banked-confirm');
        expect(confirmBox.hidden).toBe(true);
        useBtn.click();
        expect(confirmBox.hidden).toBe(false);
        expect(host.querySelector('.acp-quota-banked-hint').hidden).toBe(true);
        confirmBox.querySelector('.acp-quota-banked-use-btn.is-primary').click();
        expect(sent).toContainEqual({ op: 'consume_banked_reset', reset_id: 'RateLimitResetCredit_123' });

        emit(2, {
            type: 'banked_reset_result',
            agent_id: 'codex',
            reset_id: 'RateLimitResetCredit_123',
            ok: true,
            outcome: 'reset',
        });
        expect(host.querySelector('.acp-quota-banked-feedback.is-ok')).not.toBeNull();
        view.destroy();

        // Claude banked resets: shows cache timestamp, manual refresh spinning state, disabled reason,
        // and opens a terminal running official `claude` CLI (no direct OAuth write call).
        const claudeHost = document.createElement('div');
        document.body.appendChild(claudeHost);
        const claudeSent = [];
        const openedTerminals = [];
        const claudeView = new AcpSessionView(claudeHost, {
            sessionId: 's-claude-reset',
            session: { id: 's-claude-reset', name: 'claude', agent_id: 'claude', agent_name: 'Claude Code' },
            isMobile: false,
            t: (k, fb, vars) => {
                if (k === 'acp_quota_updated_ago') return `Updated ${vars.time} ago`;
                return fb || k;
            },
            sendCommand: (cmd) => { claudeSent.push(cmd); return true; },
            openResetTerminal: (opts) => { openedTerminals.push(opts); },
        });
        const emitClaude = (seq, event) => claudeView.handleRawOutput(JSON.stringify({ v: 1, seq, ts: Date.now(), event }) + '\n');
        emitClaude(1, {
            type: 'subscription_quota',
            quota: {
                agent_id: 'claude',
                plan: 'max',
                updated_at_ms: Date.now() - 5 * 60_000,
                groups: [{
                    name: 'Claude',
                    windows: [{ window: '5h', window_minutes: 300, remaining_pct: 70, resets_at: '2026-12-23T14:40:00+00:00' }],
                }],
                banked_resets: [
                    {
                        reset_id: 'full-reset-2612',
                        display_label: 'One full limit reset (December 2026)',
                        remaining_count: 1,
                        claimable: true,
                        direct_consume: false,
                        expire_time: '2026-12-25T07:59:00+00:00',
                    },
                    {
                        reset_id: 'wall-only-2612',
                        display_label: 'Limit-only reset',
                        remaining_count: 1,
                        claimable: false,
                        direct_consume: false,
                        ineligible_reason: 'not_limited',
                        expire_time: '2026-12-31T00:00:00+00:00',
                    },
                ],
            },
        });
        claudeView.modelCtxBtn.click();
        expect(claudeHost.querySelector('.acp-quota-updated')?.textContent).toBe('Updated 5m ago');

        // Clicking manual refresh shows spinning state and sends force: true; completion clears spinner.
        const refreshBtn = claudeHost.querySelector('.acp-quota-refresh-btn');
        refreshBtn.click();
        expect(claudeSent).toContainEqual({ op: 'refresh_quota', force: true });
        expect(claudeHost.querySelector('.acp-quota-refresh-btn')?.classList.contains('is-spinning')).toBe(true);
        emitClaude(2, { type: 'subscription_quota_refresh_done', agent_id: 'claude' });
        expect(claudeHost.querySelector('.acp-quota-refresh-btn')?.classList.contains('is-spinning')).toBe(false);

        const claudeBtns = claudeHost.querySelectorAll('.acp-quota-banked-item .acp-quota-banked-use-btn');
        expect(claudeBtns.length).toBe(2);
        expect(claudeBtns[0].disabled).toBe(false);
        expect(claudeBtns[1].disabled).toBe(true);
        const claudeExps = claudeHost.querySelectorAll('.acp-quota-banked-exp');
        expect(claudeExps[1].textContent).toContain('Available once a limit is reached');

        // Clicking Use Reset reveals Claude CLI hint with Open `claude` terminal button (not direct confirm).
        claudeBtns[0].click();
        expect(claudeHost.querySelector('.acp-quota-banked-confirm').hidden).toBe(true);
        expect(claudeHost.querySelector('.acp-quota-banked-hint').hidden).toBe(false);
        expect(claudeHost.querySelector('.acp-quota-banked-hint .acp-quota-banked-hint-text').textContent).toContain('/limit-reset');
        const openTermBtn = claudeHost.querySelector('.acp-quota-banked-open-term-btn');
        expect(openTermBtn).toBeTruthy();
        openTermBtn.click();
        expect(openedTerminals).toEqual([{
            agentId: 'claude',
            command: 'claude',
            sessionName: 'Claude Limit Reset',
        }]);
        expect(claudeSent.some((c) => c.op === 'consume_banked_reset')).toBe(false);
        claudeView.destroy();
        claudeHost.remove();

        // Antigravity banked resets also offers opening a terminal running `agy`.
        const agyHost = document.createElement('div');
        document.body.appendChild(agyHost);
        const agyOpened = [];
        const agyView = new AcpSessionView(agyHost, {
            sessionId: 's-agy-reset',
            session: { id: 's-agy-reset', name: 'agy', agent_id: 'antigravity', agent_name: 'Antigravity' },
            t: (k, fb) => fb || k,
            sendCommand: () => true,
            openResetTerminal: (opts) => { agyOpened.push(opts); },
        });
        agyView.handleRawOutput(JSON.stringify({
            v: 1,
            seq: 1,
            ts: Date.now(),
            event: {
                type: 'subscription_quota',
                quota: {
                    agent_id: 'antigravity',
                    updated_at_ms: Date.now(),
                    groups: [{ name: 'Gemini', windows: [{ window: 'weekly', window_minutes: 10080, remaining_pct: 50 }] }],
                    banked_resets: [{ reset_id: 'rst-1', display_label: 'Weekly Reset', remaining_count: 1, claimable: true }],
                },
            },
        }) + '\n');
        agyView.modelCtxBtn.click();
        agyHost.querySelector('.acp-quota-banked-item .acp-quota-banked-use-btn').click();
        agyHost.querySelector('.acp-quota-banked-open-term-btn').click();
        expect(agyOpened).toEqual([{
            agentId: 'antigravity',
            command: 'agy',
            sessionName: 'Antigravity Usage',
        }]);
        agyView.destroy();
        agyHost.remove();

        // Mobile ACP selection menu clears native drag handles by placing above selection (or below +56px when near top).
        const termMethods = fragmentClass(readSource('js/terminal.js')).prototype;
        const app = Object.assign(Object.create(termMethods), {
            sessions: [],
            _terminalT: (k) => k,
            _terminalTHtml: (k) => k,
            escHtml: (s) => String(s ?? ''),
            _hideTerminalSelectionOverlay: () => {},
            _hideManualUnwrapDialog: () => {},
            _uniqueTerminalSelectionLinks: (arr) => Array.from(new Set(arr)),
        });
        // Case 1: selection in middle of viewport -> menu sits ABOVE selectionRect.top (top + 120 <= 360).
        app._showAcpSelectionMenu('s1', 'Bigo', 60, 385, {
            desktop: false,
            selectionRect: { top: 360, bottom: 382, left: 60, right: 98 },
        });
        let menu = document.getElementById('terminalSelectionMenu');
        expect(parseFloat(menu.style.top)).toBeLessThanOrEqual(360 - 120);

        // Case 2: selection right at top of viewport -> menu falls back BELOW handle zone (top >= bottom + 56).
        app._showAcpSelectionMenu('s1', 'Bigo', 60, 45, {
            desktop: false,
            selectionRect: { top: 20, bottom: 42, left: 60, right: 98 },
        });
        menu = document.getElementById('terminalSelectionMenu');
        expect(parseFloat(menu.style.top)).toBeGreaterThanOrEqual(42 + 56);
        menu._cleanup?.();
        menu.remove();
    });

    it('parseAtFileQuery supports POSIX, tilde home, relative, Windows drive, and UNC paths', () => {
        expect(parseAtFileQuery('', '/home/dev/proj')).toEqual({
            dirToQuery: '/home/dev/proj',
            displayDirPrefix: '',
            filter: '',
            sep: '/',
        });
        expect(parseAtFileQuery('src/a', '/home/dev/proj')).toEqual({
            dirToQuery: '/home/dev/proj/src',
            displayDirPrefix: 'src/',
            filter: 'a',
            sep: '/',
        });
        expect(parseAtFileQuery('../other/f', '/home/dev/proj')).toEqual({
            dirToQuery: '/home/dev/other',
            displayDirPrefix: '../other/',
            filter: 'f',
            sep: '/',
        });
        expect(parseAtFileQuery('~', '/home/dev/proj')).toEqual({
            dirToQuery: '~',
            displayDirPrefix: '~/',
            filter: '',
            sep: '/',
        });
        expect(parseAtFileQuery('~/code/om', '/home/dev/proj')).toEqual({
            dirToQuery: '~/code',
            displayDirPrefix: '~/code/',
            filter: 'om',
            sep: '/',
        });
        expect(parseAtFileQuery('~\\code\\om', 'C:\\Users\\dev')).toEqual({
            dirToQuery: '~\\code',
            displayDirPrefix: '~\\code\\',
            filter: 'om',
            sep: '\\',
        });
        expect(parseAtFileQuery('/etc/ng', '/home/dev/proj')).toEqual({
            dirToQuery: '/etc',
            displayDirPrefix: '/etc/',
            filter: 'ng',
            sep: '/',
        });
        expect(parseAtFileQuery('C:', 'C:\\Users\\dev')).toEqual({
            dirToQuery: 'C:\\',
            displayDirPrefix: 'C:\\',
            filter: '',
            sep: '\\',
        });
        expect(parseAtFileQuery('C:\\Users\\f', '/home/dev/proj')).toEqual({
            dirToQuery: 'C:\\Users',
            displayDirPrefix: 'C:\\Users\\',
            filter: 'f',
            sep: '\\',
        });
        expect(parseAtFileQuery('C:/proj/s', 'C:\\work')).toEqual({
            dirToQuery: 'C:/proj',
            displayDirPrefix: 'C:/proj/',
            filter: 's',
            sep: '/',
        });
        expect(parseAtFileQuery('\\\\srv\\share\\sub\\a', 'C:\\work')).toEqual({
            dirToQuery: '\\\\srv\\share\\sub',
            displayDirPrefix: '\\\\srv\\share\\sub\\',
            filter: 'a',
            sep: '\\',
        });
        expect(parseAtFileQuery('\\\\srv', 'C:\\work')).toBeNull();
        expect(parseAtFileQuery('../other/f', 'C:\\work\\proj')).toEqual({
            dirToQuery: 'C:/work/other',
            displayDirPrefix: '../other/',
            filter: 'f',
            sep: '/',
        });
    });

    it('supports interactive @ file autocomplete with directory drill-down, space quoting, and non-trigger on emails', async () => {
        const host = document.createElement('div');
        document.body.appendChild(host);
        const fsTree = {
            '/repo': [
                { name: 'src', is_dir: true, size: 0 },
                { name: 'my folder', is_dir: true, size: 0 },
                { name: 'README.md', is_dir: false, size: 1536 },
                { name: '.env', is_dir: false, size: 64 },
            ],
            '/repo/src': [
                { name: 'app.js', is_dir: false, size: 2048 },
                { name: 'util.js', is_dir: false, size: 512 },
            ],
            '/repo/my folder': [
                { name: 'a file.txt', is_dir: false, size: 300 },
            ],
            '~': [
                { name: 'code', is_dir: true, size: 0 },
                { name: '.bashrc', is_dir: false, size: 100 },
            ],
        };
        const queried = [];
        const view = new AcpSessionView(host, {
            sessionId: 'dev~at-1',
            session: { agent_id: 'codex', agent_state: 'idle', cwd: '/repo' },
            historyCache: null,
            sendCommand: () => true,
            listFiles: async (dirPath) => {
                queried.push(dirPath);
                return { cwd: dirPath, entries: fsTree[dirPath] || [] };
            },
        });
        const input = host.querySelector('.acp-composer-input');
        const atPopup = host.querySelector('.acp-at-popup');
        const type = (value, caret = value.length) => {
            input.value = value;
            input.setSelectionRange(caret, caret);
            input.dispatchEvent(new Event('input'));
        };
        const press = (key) => input.dispatchEvent(new KeyboardEvent('keydown', { key, cancelable: true }));
        const flush = () => new Promise((r) => setTimeout(r, 0));

        // Emails must never trigger @ popup.
        type('contact user@example.com');
        await flush();
        expect(atPopup.hidden).toBe(true);

        // Typing @ lists /repo with dirs first and hidden files last.
        type('check @');
        await flush();
        expect(atPopup.hidden).toBe(false);
        expect(queried).toContain('/repo');
        const names = Array.from(atPopup.querySelectorAll('.acp-at-item .acp-slash-name'), (el) => el.textContent);
        expect(names).toEqual(['my folder/', 'src/', 'README.md', '.env']);

        // Selecting a directory with spaces opens quote and immediately drills into its children.
        press('Tab');
        await flush();
        expect(input.value).toBe('check @"my folder/');
        expect(queried).toContain('/repo/my folder');
        expect(atPopup.hidden).toBe(false);
        const childNames = Array.from(atPopup.querySelectorAll('.acp-at-item .acp-slash-name'), (el) => el.textContent);
        expect(childNames).toEqual(['a file.txt']);

        // Selecting the file closes quote, appends space, and hides popup.
        press('Enter');
        expect(input.value).toBe('check @"my folder/a file.txt" ');
        expect(atPopup.hidden).toBe(true);

        // Unix tilde ~/ works cleanly.
        type('read @~/');
        await flush();
        expect(queried).toContain('~');
        expect(atPopup.hidden).toBe(false);
        const homeNames = Array.from(atPopup.querySelectorAll('.acp-at-item .acp-slash-name'), (el) => el.textContent);
        expect(homeNames[0]).toBe('code/');

        // rewriteCodexSlashSkills preserves built-in command on collision at start of prompt.
        expect(rewriteCodexSlashSkills('/status and /release', [
            { name: 'status' },
            { name: '$status' },
            { name: '$release' },
        ])).toBe('/status and $release');

        view.destroy();
    });

    it('follows the last live tool page unless reading earlier steps', () => {
        const host = document.createElement('div');
        document.body.appendChild(host);
        const view = new AcpSessionView(host, {
            sessionId: 'live', session: { agent_id: 'claude', agent_state: 'running_tool' },
            historyCache: null, sendCommand: () => true,
        });
        const add = (start, end) => {
            for (let i = start; i <= end; i++) {
                view.handleWireEvent({ seq: i, event: { type: 'tool_call', turn_id: 't',
                    tool_call_id: 'step-' + i, title: 'Step ' + i, status: 'completed', kind: 'execute' } });
            }
            view.render();
        };
        add(1, 20);
        host.querySelector('.acp-fold-toggle').click();
        expect(host.querySelector('.acp-fold-pager')).toBeNull();
        add(21, 21);
        expect(host.querySelector('.acp-fold-page').value).toBe('2');
        const swipe = (x, y) => {
            const body = host.querySelector('.acp-fold-body');
            body.dispatchEvent(Object.assign(new Event('touchstart'), { touches: [{ clientX: 100, clientY: 100 }] }));
            body.dispatchEvent(Object.assign(new Event('touchend'), { touches: [], changedTouches: [{ clientX: x, clientY: y }] }));
        };
        swipe(165, 210);
        expect(host.querySelector('.acp-fold-page').value).toBe('2');
        swipe(165, 100);
        add(22, 41);
        expect(host.querySelector('.acp-fold-page').value).toBe('1');
        swipe(25, 100);
        expect(host.querySelector('.acp-fold-page').value).toBe('2');
        view.destroy();
    });

    it('paginates folded process groups and truncates oversized tool output & diff until user clicks expand', () => {
        const host = document.createElement('div');
        document.body.appendChild(host);
        const view = new AcpSessionView(host, {
            sessionId: 'dev~fold-1',
            session: { agent_id: 'claude', agent_state: 'idle', cwd: '/repo' },
            historyCache: null,
            sendCommand: () => true,
        });
        const emit = (seq, event) => view.handleRawOutput(JSON.stringify({ v: 1, seq, event }) + '\n');

        emit(1, { type: 'user_message', turn_id: 't-1', text: 'Do a lot of work' });
        const totalTools = ACP_FOLD_PAGE_SIZE * 2 + 5; // 45 tool calls
        for (let i = 1; i <= totalTools; i++) {
            const hugeOutput = i === 1
                ? Array.from({ length: 120 }, (_, idx) => `output line ${idx + 1} ${'x'.repeat(40)}`).join('\n')
                : `ok ${i}`;
            const diffOld = i === 2
                ? Array.from({ length: ACP_DIFF_PREVIEW_MAX_LINES + 40 }, (_, idx) => `old ${idx + 1}`).join('\n')
                : null;
            const diffNew = i === 2
                ? Array.from({ length: ACP_DIFF_PREVIEW_MAX_LINES + 40 }, (_, idx) => `new ${idx + 1}`).join('\n')
                : null;
            emit(i + 1, {
                type: 'tool_call',
                turn_id: 't-1',
                tool_call_id: `tc-${i}`,
                title: `Step ${i}`,
                kind: i === 2 ? 'edit' : 'execute',
                status: 'completed',
                raw_output: i === 2 ? null : hugeOutput,
                content: i === 2 ? [{ type: 'diff', path: 'big.js', old_text: diffOld, new_text: diffNew }] : [],
            });
        }
        emit(totalTools + 2, { type: 'agent_message_chunk', turn_id: 't-1', text: 'All done.' });
        emit(totalTools + 3, { type: 'turn_done', turn_id: 't-1', stop_reason: 'end_turn' });
        view.render();

        // Folded by default.
        const foldToggle = host.querySelector('.acp-fold-toggle');
        expect(foldToggle).toBeTruthy();
        expect(host.querySelectorAll('.acp-tool-card').length).toBe(0);

        foldToggle.click();
        const cards = () => host.querySelectorAll('.acp-tool-card');
        const page = () => host.querySelector('.acp-fold-page');
        expect(page().value).toBe('3');
        expect(cards().length).toBe(5);
        expect(cards()[0].textContent).toContain('Step 41');
        expect(host.querySelector('.acp-fold-next').disabled).toBe(true);
        expect(host.querySelector('.acp-fold-more-btn')).toBeNull();
        host.querySelector('.acp-fold-prev').click();
        expect(page().value).toBe('2');
        expect(cards().length).toBe(ACP_FOLD_PAGE_SIZE);
        expect(cards()[0].textContent).toContain('Step 21');
        host.querySelector('.acp-fold-footer-actions .acp-fold-next').click();
        expect(page().value).toBe('3');
        page().value = '1';
        page().dispatchEvent(new Event('change'));
        expect(cards().length).toBe(ACP_FOLD_PAGE_SIZE);
        expect(host.querySelector('.acp-fold-prev').disabled).toBe(true);

        // Expanding huge tool #1 shows truncated preview + Show full content button.
        const toolCards = host.querySelectorAll('.acp-tool-card');
        toolCards[0].querySelector('.acp-tool-header').click();
        const freshTool0 = host.querySelectorAll('.acp-tool-card')[0];
        const pre0 = freshTool0.querySelector('.acp-tool-pre');
        const expandFullBtn0 = freshTool0.querySelector('.acp-tool-expand-more-btn');
        expect(expandFullBtn0).toBeTruthy();
        expect(pre0.textContent).not.toContain('output line 120');
        expandFullBtn0.click();
        expect(pre0.textContent).toContain('output line 120');
        expect(freshTool0.querySelector('.acp-tool-expand-more-btn')).toBeNull();

        // Diff tool #2 auto-expands with truncated diff lines + Show full diff button.
        const freshTool1 = host.querySelectorAll('.acp-tool-card')[1];
        expect(freshTool1.querySelectorAll('.acp-diff-line').length).toBe(ACP_DIFF_PREVIEW_MAX_LINES);
        const expandDiffBtn = freshTool1.querySelector('.acp-tool-expand-more-btn');
        expect(expandDiffBtn).toBeTruthy();
        expandDiffBtn.click();
        expect(freshTool1.querySelectorAll('.acp-diff-line').length).toBeGreaterThan(ACP_DIFF_PREVIEW_MAX_LINES);
        expect(freshTool1.querySelector('.acp-tool-expand-more-btn')).toBeNull();

        host.querySelector('.acp-fold-collapse-btn').click();
        host.querySelector('.acp-fold-toggle').click();
        expect(page().value).toBe('3');
        expect(cards().length).toBe(5);

        view.destroy();
    });

    it('truncates tool content at 1KB, stops markdown bare URLs at CJK/fullwidth punctuation, and triggers @/$/slash after CJK punctuation', async () => {
        expect(ACP_TOOL_PREVIEW_MAX_CHARS).toBe(1024);

        // Markdown bare URL must stop cleanly before CJK fullwidth punctuation without breaking trailing markdown links.
        const mdEl = renderSafeMarkdown(
            '审查评论：https://gitlab.example.com/org/repo/-/merge_requests/513#note_21324（正文留档：[mr-513-review.md](file:///tmp/mr-513-review.md)）和 https://zh.wikipedia.org/wiki/中文（说明）',
            { doc: document, openExternalUrl: () => {}, openFilePath: () => {} },
        );
        const links = Array.from(mdEl.querySelectorAll('a, .acp-file-link')).map(el => ({
            text: el.textContent,
            href: el.getAttribute('href') || el.dataset?.filePath || '',
        }));
        expect(links[0].text).toBe('https://gitlab.example.com/org/repo/-/merge_requests/513#note_21324');
        expect(links[1].text).toBe('mr-513-review.md');
        expect(links[2].text).toBe('https://zh.wikipedia.org/wiki/中文');

        // Mid-sentence CJK punctuation triggers /, $, @; https:// does not trigger /.
        const host = document.createElement('div');
        document.body.appendChild(host);
        const sent = [];
        const view = new AcpSessionView(host, {
            sessionId: 'dev~cjk-1',
            session: { agent_id: 'codex', agent_state: 'idle', cwd: '/repo' },
            historyCache: null,
            sendCommand: (cmd) => { sent.push(cmd); return true; },
            listFiles: async () => ({ cwd: '/repo', entries: [{ name: 'index.js', is_dir: false, size: 120 }] }),
        });
        view.handleRawOutput(JSON.stringify({
            v: 1,
            seq: 1,
            event: {
                type: 'available_commands',
                commands: [
                    { name: 'status', description: 'Status' },
                    { name: '$fpilot', description: 'Fpilot skill' },
                ],
            },
        }) + '\n');
        const input = host.querySelector('.acp-composer-input');
        const slashPopup = host.querySelector('.acp-slash-popup');
        const atPopup = host.querySelector('.acp-at-popup');
        const type = (v) => {
            input.value = v;
            input.setSelectionRange(v.length, v.length);
            input.dispatchEvent(new Event('input'));
        };

        type('好的，/fpi');
        expect(slashPopup.hidden).toBe(false);
        expect(slashPopup.querySelector('.acp-slash-name')?.textContent).toBe('/fpilot');

        type('好的，$fpi');
        expect(slashPopup.hidden).toBe(false);
        expect(slashPopup.querySelector('.acp-slash-name')?.textContent).toBe('$fpilot');

        type('请看，@in');
        await new Promise((r) => setTimeout(r, 110));
        expect(atPopup.hidden).toBe(false);
        expect(atPopup.querySelector('.acp-at-item .acp-slash-name')?.textContent).toBe('index.js');

        type('参考 https://example.com');
        expect(slashPopup.hidden).toBe(true);

        expect(rewriteCodexSlashSkills('好的，/fpilot 帮我看下', [{ name: '$fpilot' }])).toBe('好的，$fpilot 帮我看下');

        // Queued insert-all button appears when >=2 normal queued prompts and sends promote_all_queued.
        view.handleRawOutput(JSON.stringify({
            v: 1,
            seq: 2,
            event: {
                type: 'queue_update',
                items: [
                    { queue_id: 'q1', text: 'msg 1' },
                    { queue_id: 'q2', text: 'msg 2' },
                ],
            },
        }) + '\n');
        view.render();
        const insertAllBtn = host.querySelector('.acp-queue-insert-all-btn');
        expect(insertAllBtn).toBeTruthy();
        insertAllBtn.click();
        expect(sent.at(-1)).toEqual({ op: 'promote_all_queued' });

        // Auto-retry banner & per-session override + edit last message when idle & supported.
        view.handleRawOutput(JSON.stringify({
            v: 1,
            seq: 3,
            event: {
                type: 'auto_retry_update',
                auto_retry_limit: -1,
                pending: true,
                status: { attempt: 2, max_attempts: -1, delay_ms: 5000, retry_at_ms: Date.now() + 5000, reason: '429' },
            },
        }) + '\n');
        expect(host.querySelector('.acp-retry-bar')?.hidden).toBe(false);
        host.querySelector('.acp-retry-now-btn')?.click();
        expect(sent.at(-1)).toEqual({ op: 'retry_now' });

        view.handleRawOutput(JSON.stringify({ v: 1, seq: 4, event: { type: 'user_message', turn_id: 't1', text: 'Typo prompt' } }) + '\n');
        view.handleRawOutput(JSON.stringify({ v: 1, seq: 5, event: { type: 'edit_capability_update', can_edit_last_message: true } }) + '\n');
        view.render();
        const editBtn = host.querySelector('.acp-bubble-edit-btn');
        expect(editBtn).toBeTruthy();
        editBtn.click();
        expect(input.value).toBe('Typo prompt');
        expect(host.querySelector('.acp-edit-last-bar')?.hidden).toBe(false);
        input.value = 'Fixed prompt';
        view._submitPrompt();
        expect(sent.at(-1)).toMatchObject({ op: 'edit_last_message', text: 'Fixed prompt' });

        // turn_rewound removes the previous user turn cleanly.
        view.handleRawOutput(JSON.stringify({ v: 1, seq: 6, event: { type: 'turn_rewound', turn_id: 't1' } }) + '\n');
        view.render();
        expect(host.querySelectorAll('.acp-user-bubble').length).toBe(0);

        // Replayed events: recovered historical timestamps render their true time,
        // while unknown timestamps (ts: 0 / timestamp_unknown: true) omit .acp-msg-meta instead of fabricating load time.
        const histUserTs = Date.UTC(2026, 7, 17, 13, 26, 45);
        const histAsstTs = Date.UTC(2026, 7, 17, 13, 30, 23);
        view.handleRawOutput(JSON.stringify({
            v: 1,
            seq: 7,
            ts: histUserTs,
            event: { type: 'user_message', turn_id: 'replay-1', text: 'Historical Q', created_at_ms: histUserTs, replayed: true },
        }) + '\n');
        view.handleRawOutput(JSON.stringify({
            v: 1,
            seq: 8,
            ts: histAsstTs,
            event: { type: 'agent_message_chunk', turn_id: 'replay-1', text: 'Historical A', completed_at_ms: histAsstTs, replayed: true },
        }) + '\n');
        view.handleRawOutput(JSON.stringify({
            v: 1,
            seq: 9,
            ts: 0,
            event: { type: 'user_message', turn_id: 'replay-2', text: 'No-ts Q', replayed: true, timestamp_unknown: true },
        }) + '\n');
        view.handleRawOutput(JSON.stringify({
            v: 1,
            seq: 10,
            ts: 0,
            event: { type: 'agent_message_chunk', turn_id: 'replay-2', text: 'No-ts A', replayed: true, timestamp_unknown: true },
        }) + '\n');
        view.render();

        const rows = Array.from(host.querySelectorAll('.acp-msg-row'));
        expect(rows.length).toBe(4);
        expect(rows[0].querySelector('.acp-msg-meta')?.textContent).toContain('2026-08-17');
        expect(rows[1].querySelector('.acp-msg-meta')?.textContent).toContain('2026-08-17');
        expect(rows[2].querySelector('.acp-msg-meta')).toBeNull();
        expect(rows[3].querySelector('.acp-msg-meta')).toBeNull();

        // Reading history: jump-to-bottom shows (+N) new items (without inflating on updates/chunks),
        // unchanged historical fold groups stay DOM-stable, and reading anchor stays pinned.
        view.handleRawOutput(JSON.stringify({ v: 1, seq: 11, ts: Date.now(), event: { type: 'tool_call', turn_id: 't-old', tool_call_id: 'tc-old-1', title: 'Read a.rs', status: 'completed' } }) + '\n');
        view.handleRawOutput(JSON.stringify({ v: 1, seq: 12, ts: Date.now(), event: { type: 'tool_call', turn_id: 't-old', tool_call_id: 'tc-old-2', title: 'Read b.rs', status: 'completed' } }) + '\n');
        view.handleRawOutput(JSON.stringify({ v: 1, seq: 13, ts: Date.now(), event: { type: 'agent_message_chunk', turn_id: 't-old', text: 'Long historical answer' } }) + '\n');
        view.render();

        const oldFoldEl = host.querySelector('.acp-fold-group');
        expect(oldFoldEl).toBeTruthy();

        // Simulate user scrolled up reading history.
        view.autoFollow = false;
        view._syncJumpBottomButton();
        expect(view.jumpBtn.hidden).toBe(false);
        expect(view.jumpBtn.textContent).toBe('↓ Latest');

        // Pin mid-message reading anchor: verify _withHistoryAnchor handles tall row (top < edge, bottom > edge).
        view.streamWrap.getBoundingClientRect = () => ({ top: 100, bottom: 500, height: 400 });
        view.streamWrap.scrollTop = 240;
        let anchorTop = 40; // top < edge (100), bottom (320) > edge (100)
        const readingRow = host.querySelectorAll('.acp-msg-row')[0];
        readingRow.getBoundingClientRect = () => ({ top: anchorTop, bottom: anchorTop + 280, height: 280 });
        for (const ch of Array.from(view.stream.children)) {
            if (ch !== readingRow) {
                ch.getBoundingClientRect = () => ({ top: 400, bottom: 460, height: 60 });
            }
        }
        view._withHistoryAnchor(() => {
            // Simulate layout shift of +50px above anchor (e.g. history prepended)
            anchorTop += 50;
        }, false);
        expect(view.streamWrap.scrollTop).toBe(290);

        // New live tool_call (+1), update to same tool_call (+0), new thought (+1), new assistant (+1) + chunk (+0).
        view.handleRawOutput(JSON.stringify({ v: 1, seq: 14, ts: Date.now(), event: { type: 'tool_call', turn_id: 't-new', tool_call_id: 'tc-new-1', title: 'Run test', status: 'in_progress' } }) + '\n');
        view.handleRawOutput(JSON.stringify({ v: 1, seq: 15, ts: Date.now(), event: { type: 'tool_call_update', turn_id: 't-new', tool_call_id: 'tc-new-1', status: 'completed' } }) + '\n');
        view.handleRawOutput(JSON.stringify({ v: 1, seq: 16, ts: Date.now(), event: { type: 'agent_thought_chunk', turn_id: 't-new', text: 'Thinking' } }) + '\n');
        view.handleRawOutput(JSON.stringify({ v: 1, seq: 17, ts: Date.now(), event: { type: 'agent_message_chunk', turn_id: 't-new', text: 'Part 1 ' } }) + '\n');
        view.handleRawOutput(JSON.stringify({ v: 1, seq: 18, ts: Date.now(), event: { type: 'agent_message_chunk', turn_id: 't-new', text: 'Part 2' } }) + '\n');
        view.render();

        expect(view.jumpBtn.hidden).toBe(false);
        expect(view.jumpBtn.classList.contains('has-unread')).toBe(true);
        expect(view.jumpBtn.textContent).toBe('↓ Latest (+3)');
        // Historical fold group DOM element was preserved (not torn down / replaced by live tool updates below).
        expect(host.querySelector('.acp-fold-group')).toBe(oldFoldEl);

        // Clicking jump-to-bottom resets unread count and hides button.
        view.jumpBtn.click();
        expect(view.autoFollow).toBe(true);
        expect(view.jumpBtn.hidden).toBe(true);
        expect(view.jumpBtn.classList.contains('has-unread')).toBe(false);
        expect(view.jumpBtn.textContent).toBe('↓ Latest');

        view.destroy();
    });

    it('downscales large picked images into tiny thumbnails without FileReader base64 bloat, opens full-res object URL in modal, and revokes evicted preview URLs', async () => {
        const host = document.createElement('div');
        document.body.appendChild(host);
        const view = new AcpSessionView(host, {
            sessionId: 'dev1~acp-img-mem',
            session: { id: 'dev1~acp-img-mem', agent_id: 'claude', agent_name: 'Claude Code' },
            sendCommand: () => true,
            uploadAttachment: async (f) => `/tmp/omtc/acp-${f.name}`,
            t: (_k, fb) => fb || _k,
        });

        const readAsDataUrlSpy = vi.spyOn(FileReader.prototype, 'readAsDataURL');
        const bitmapClose = vi.fn();
        const origCreateImageBitmap = globalThis.createImageBitmap;
        const origCreateElement = document.createElement.bind(document);
        const origCreateObjectURL = URL.createObjectURL;
        const origRevokeObjectURL = URL.revokeObjectURL;

        const createdCanvases = [];
        const drawCalls = [];
        const revokedUrls = [];
        let objCounter = 0;

        globalThis.createImageBitmap = vi.fn(async (_file, opts) => ({
            width: opts?.resizeWidth || 96,
            height: 72,
            close: bitmapClose,
        }));
        const createElSpy = vi.spyOn(document, 'createElement').mockImplementation((tag, options) => {
            const el = origCreateElement(tag, options);
            if (String(tag).toLowerCase() === 'canvas') {
                createdCanvases.push(el);
                el.getContext = () => ({
                    drawImage: (...args) => drawCalls.push(args),
                });
                el.toDataURL = (mime) => `data:${mime};base64,TINYTHUMB`;
            }
            return el;
        });
        URL.createObjectURL = vi.fn(() => `blob:test-${++objCounter}`);
        URL.revokeObjectURL = vi.fn((u) => { revokedUrls.push(u); });

        try {
            // 1 MiB JPEG (> 384 KiB inline threshold): should create a downscaled thumbnail
            // via createImageBitmap + canvas and NEVER read the full file via FileReader.
            const bigPhoto = new File([new Uint8Array(1024 * 1024)], 'camera.jpg', { type: 'image/jpeg' });
            await view._handlePickedFiles([bigPhoto]);

            expect(view.pendingAttachments).toHaveLength(1);
            expect(view.pendingAttachments[0].previewUrl).toBe('data:image/jpeg;base64,TINYTHUMB');
            expect(view.pendingAttachments[0].data_b64).toBeNull();
            expect(readAsDataUrlSpy).not.toHaveBeenCalled();
            expect(bitmapClose).toHaveBeenCalledTimes(1);
            expect(drawCalls).toHaveLength(1);
            expect(drawCalls[0][3]).toBeLessThanOrEqual(96);
            expect(drawCalls[0][4]).toBeLessThanOrEqual(96);
            expect(createdCanvases[0].width).toBe(0);
            expect(createdCanvases[0].height).toBe(0);

            const chipImg = host.querySelector('.acp-attach-thumb');
            expect(chipImg).not.toBeNull();
            expect(chipImg.src).toBe('data:image/jpeg;base64,TINYTHUMB');
            expect(chipImg.decoding).toBe('async');

            // Clicking the chip opens the modal with an on-demand object URL of the original file
            // (full resolution) instead of the tiny 96px thumbnail, and revokes it on close.
            host.querySelector('.acp-attach-open').click();
            const modalImg = host.querySelector('.acp-attach-modal-img');
            expect(modalImg).not.toBeNull();
            expect(modalImg.src).toBe('blob:test-1');
            host.querySelector('.acp-attach-modal-close').click();
            expect(revokedUrls).toContain('blob:test-1');

            // When canvas is unavailable for a large image, never fall back to full-size FileReader base64.
            createElSpy.mockRestore();
            const bigPng = new File([new Uint8Array(600 * 1024)], 'screen.png', { type: 'image/png' });
            await view._handlePickedFiles([bigPng]);
            expect(readAsDataUrlSpy).not.toHaveBeenCalled();
            expect(view.pendingAttachments[1].previewUrl).toBeNull();
            expect(view.pendingAttachments[1].data_b64).toBeNull();

            // Evicting > 24 entries from _sentInlinePreviews revokes cached _thumbObjectUrl.
            for (let i = 0; i < 25; i++) {
                view._rememberSentInlinePreview({
                    kind: 'image',
                    name: `img-${i}.jpg`,
                    mime_type: 'image/jpeg',
                    size: 100,
                    previewUrl: 'data:image/jpeg;base64,TINY',
                    path: `/tmp/img-${i}.jpg`,
                });
                if (i === 0) {
                    view._sentInlinePreviews.get('/tmp/img-0.jpg')._thumbObjectUrl = 'blob:evict-me';
                }
            }
            expect(revokedUrls).toContain('blob:evict-me');
        } finally {
            createElSpy.mockRestore();
            readAsDataUrlSpy.mockRestore();
            globalThis.createImageBitmap = origCreateImageBitmap;
            URL.createObjectURL = origCreateObjectURL;
            URL.revokeObjectURL = origRevokeObjectURL;
            view.destroy();
        }
    });

    it('requires explicit confirmation before forking on edit_last_message in fork mode', () => {
        const sent = [];
        const host = document.createElement('div');
        document.body.appendChild(host);
        const view = new AcpSessionView(host, {
            sessionId: 'dev1~acp-fork-edit-1',
            session: {
                id: 'dev1~acp-fork-edit-1',
                agent_id: 'antigravity',
                agent_name: 'Antigravity',
                acp_session_id: 'orig-sid-1',
                cwd: '/tmp/proj',
            },
            sendCommand: (cmd) => {
                sent.push(cmd);
                return true;
            },
            t: (_k, fb) => fb || _k,
        });
        try {
            view.handleRawOutput(JSON.stringify({
                v: 1,
                seq: 1,
                event: { type: 'session_ready', acp_session_id: 'orig-sid-1', cwd: '/tmp/proj', capabilities: { fork: true } },
            }) + '\n');
            view.handleRawOutput(JSON.stringify({ v: 1, seq: 2, event: { type: 'agent_status', state: 'idle' } }) + '\n');
            view.handleRawOutput(JSON.stringify({ v: 1, seq: 3, event: { type: 'user_message', turn_id: 't1', text: 'Original Q' } }) + '\n');
            view.handleRawOutput(JSON.stringify({ v: 1, seq: 4, event: { type: 'turn_done', turn_id: 't1', stop_reason: 'end_turn' } }) + '\n');
            view.handleRawOutput(JSON.stringify({ v: 1, seq: 5, event: { type: 'edit_capability_update', can_edit_last_message: true, edit_mode: 'fork' } }) + '\n');
            view.render();

            const editBtn = host.querySelector('.acp-bubble-edit-btn');
            expect(editBtn).toBeTruthy();
            editBtn.click();
            expect(host.querySelector('.acp-edit-last-bar')?.textContent).toContain('branch');
            view.textarea.value = 'Branched Q';

            // First submit opens confirmation panel and does NOT send anything.
            expect(view._submitPrompt()).toBe(false);
            expect(sent.length).toBe(0);
            expect(host.querySelector('.acp-side-panel')?.hidden).toBe(false);

            // Confirming sends edit_last_message with confirm_fork: true.
            const confirmBtn = host.querySelector('.acp-edit-fork-confirm-btn');
            expect(confirmBtn).toBeTruthy();
            confirmBtn.click();
            expect(sent.at(-1)).toMatchObject({ op: 'edit_last_message', text: 'Branched Q', confirm_fork: true });

            // turn_rewound updates acpSessionId in place.
            view.handleRawOutput(JSON.stringify({
                v: 1,
                seq: 6,
                event: { type: 'turn_rewound', turn_id: 't1', acp_session_id: 'forked-sid-9', forked: true },
            }) + '\n');
            view.render();
            expect(view.acpSessionId).toBe('forked-sid-9');
            expect(host.querySelectorAll('.acp-user-bubble').length).toBe(0);
        } finally {
            view.destroy();
            host.remove();
        }
    });

    it('renders Claude 0.120.1 effort/fast/ultracode options and dismissible legacy adapter attach banner', () => {
        const host = document.createElement('div');
        document.body.appendChild(host);
        const sent = [];
        const installCalls = [];
        window.__omtSkippedLegacyAdapterSessions?.clear?.();
        const view = new AcpSessionView(host, {
            sessionId: 'acp-claude-upgrade-1',
            session: { id: 'acp-claude-upgrade-1', name: 'Claude', agent_id: 'claude', agent_name: 'Claude Code' },
            sendCommand: (cmd) => sent.push(cmd),
            installAdapter: (opts) => installCalls.push(opts),
            t: (_k, fb) => fb || _k,
        });
        try {
            // 1. On attach (`snapshot_begin`) with legacy_adapter, show upgrade bar with Skip for now.
            view.handleRawOutput(JSON.stringify({
                v: 1,
                seq: 0,
                event: {
                    type: 'snapshot_begin',
                    after_seq: 0,
                    first_seq: 1,
                    latest_seq: 0,
                    agent_id: 'claude',
                    agent_name: 'Claude Code',
                    state: 'idle',
                    legacy_adapter: {
                        legacy_package: '@zed-industries/claude-code-acp',
                        recommended_package: '@agentclientprotocol/claude-agent-acp',
                        agent_version: '0.16.2',
                    },
                },
            }) + '\n');
            const bar = host.querySelector('.acp-legacy-adapter-bar');
            expect(bar).toBeTruthy();
            expect(bar.hidden).toBe(false);
            bar.querySelector('.acp-restart-btn.primary')?.click();
            expect(installCalls).toEqual([{ useMirror: false, registry: '', fromLegacyBanner: true }]);

            // Clicking mirror upgrade opens unified mirror picker with custom URL input.
            const mirrorBtn = bar.querySelectorAll('.acp-legacy-adapter-actions button')[1];
            mirrorBtn.click();
            const picker = bar.querySelector('.omt-npm-mirror-picker');
            expect(picker).toBeTruthy();
            const customInput = picker.querySelector('.acp-install-mirror-input');
            customInput.value = 'https://registry.example.com/npm';
            customInput.dispatchEvent(new Event('input', { bubbles: true }));
            picker.querySelector('.acp-restart-btn.primary').click();
            expect(installCalls[1]).toEqual({
                useMirror: true,
                registry: 'https://registry.example.com/npm',
                fromLegacyBanner: true,
            });

            // Upgrade lifecycle: running hides banner; succeeded permanently clears it.
            view.setLegacyAdapterUpgradeState('running');
            expect(bar.hidden).toBe(true);
            view.setLegacyAdapterUpgradeState('dismissed_incomplete');
            expect(bar.hidden).toBe(false);
            view.setLegacyAdapterUpgradeState('succeeded');
            expect(bar.hidden).toBe(true);

            // Reset for Skip test:
            window.__omtSkippedLegacyAdapterSessions?.clear?.();
            view.handleRawOutput(JSON.stringify({
                v: 1,
                seq: 0,
                event: {
                    type: 'snapshot_begin',
                    after_seq: 0,
                    first_seq: 1,
                    latest_seq: 0,
                    agent_id: 'claude',
                    agent_name: 'Claude Code',
                    state: 'idle',
                    legacy_adapter: {
                        legacy_package: '@zed-industries/claude-code-acp',
                        recommended_package: '@agentclientprotocol/claude-agent-acp',
                        agent_version: '0.16.2',
                    },
                },
            }) + '\n');
            expect(bar.hidden).toBe(false);

            // Clicking Skip hides banner for this session across re-attach.
            bar.querySelector('.acp-legacy-adapter-skip')?.click();
            expect(bar.hidden).toBe(true);
            view.handleRawOutput(JSON.stringify({
                v: 1,
                seq: 1,
                event: {
                    type: 'session_ready',
                    agent_id: 'claude',
                    agent_name: '@zed-industries/claude-code-acp',
                    agent_version: '0.16.2',
                },
            }) + '\n');
            expect(bar.hidden).toBe(true);

            // 2. Claude 0.120.1 configOptions: effort + fast (boolean) + ultracode (boolean).
            view.handleRawOutput(JSON.stringify({
                v: 1,
                seq: 2,
                event: {
                    type: 'config_update',
                    config_options: [
                        { id: 'effort', name: 'Effort', category: 'thought_level', type: 'select', currentValue: 'high', options: [{ value: 'default', name: 'Default' }, { value: 'high', name: 'High' }] },
                        { id: 'fast', name: 'Fast mode', category: 'speed', type: 'boolean', currentValue: false },
                        { id: 'ultracode', name: 'Ultracode', category: 'model_config', type: 'boolean', currentValue: true },
                    ],
                },
            }) + '\n');
            const thought = view._getThoughtLevelSummary();
            expect(thought?.id).toBe('effort');
            expect(thought?.current).toBe('high');
            const speed = view._getSpeedConfigOptions();
            expect(speed.map((o) => o.id)).toEqual(['fast']);
            const workflows = view._getWorkflowToggleConfigOptions();
            expect(workflows.map((o) => ({ id: o.id, enabled: o.enabled }))).toEqual([{ id: 'ultracode', enabled: true }]);
            view._onQuickFastModeClick();
            expect(sent.at(-1)).toEqual({ op: 'set_config', config_id: 'fast', value: true });
        } finally {
            view.destroy();
            host.remove();
            window.__omtSkippedLegacyAdapterSessions?.clear?.();
        }
    });

    it('always shows Add model provider action in provider submenu even with zero configured providers', () => {
        const host = document.createElement('div');
        document.body.appendChild(host);
        const onAdd = vi.fn();
        const view = new AcpSessionView(host, {
            sessionId: 'acp-add-prov-1',
            session: { id: 'acp-add-prov-1', name: 'Claude', agent_id: 'claude', agent_name: 'Claude Code', device_id: 'dev-1' },
            availableProviders: [],
            openAddProvider: onAdd,
            sendCommand: () => true,
            t: (_k, fb) => fb || _k,
        });
        try {
            view.modelCtxBtn.click();
            expect(view._providerSubmenuItem.hidden).toBe(false);
            const addBtn = view.providerOptions.querySelector('[data-provider-add="1"]');
            expect(addBtn).toBeTruthy();
            expect(addBtn.textContent).toContain('Add model provider');
            addBtn.click();
            expect(onAdd).toHaveBeenCalledTimes(1);
        } finally {
            view.destroy();
            host.remove();
        }
    });

    it('renders edit icon button for user-added providers only (not default) and calls openEditProvider without switching', () => {
        const host = document.createElement('div');
        document.body.appendChild(host);
        const onEdit = vi.fn();
        const sent = [];
        const view = new AcpSessionView(host, {
            sessionId: 'acp-edit-prov-1',
            session: { id: 'acp-edit-prov-1', name: 'Codex', agent_id: 'codex', agent_name: 'Codex', device_id: 'dev-1', provider_id: 'opencode' },
            availableProviders: [
                { id: 'opencode', name: 'opencode', default_model: 'deepseek-v4.1-flash' },
                { id: 'deepseek', name: 'DeepSeek', default_model: 'deepseek-chat' },
            ],
            openEditProvider: onEdit,
            sendCommand: (cmd) => { sent.push(cmd); return true; },
            t: (_k, fb) => fb || _k,
        });
        try {
            view.modelCtxBtn.click();
            const defaultOpt = view.providerOptions.querySelector('[data-provider-id=""]');
            expect(defaultOpt).toBeTruthy();
            expect(defaultOpt.closest('.acp-provider-row')).toBeNull();
            expect(view.providerOptions.querySelector('[data-provider-edit=""]')).toBeNull();

            const editOpencode = view.providerOptions.querySelector('[data-provider-edit="opencode"]');
            const editDeepseek = view.providerOptions.querySelector('[data-provider-edit="deepseek"]');
            expect(editOpencode).toBeTruthy();
            expect(editDeepseek).toBeTruthy();

            editDeepseek.click();
            expect(onEdit).toHaveBeenCalledTimes(1);
            expect(onEdit).toHaveBeenCalledWith('deepseek');
            expect(sent).toEqual([]);
        } finally {
            view.destroy();
            host.remove();
        }
    });

    it('shows restart-session banner when updated adapter is already installed on disk and preserves it across snapshot replay', () => {
        const host = document.createElement('div');
        document.body.appendChild(host);
        const sent = [];
        window.__omtSkippedLegacyAdapterSessions?.clear?.();
        const view = new AcpSessionView(host, {
            sessionId: 'acp-codex-restart-1',
            session: { id: 'acp-codex-restart-1', name: 'Codex', agent_id: 'codex', agent_name: 'Codex' },
            sendCommand: (cmd) => { sent.push(cmd); return true; },
            installAdapter: vi.fn(),
        });
        try {
            view.handleRawOutput(JSON.stringify({
                v: 1,
                seq: 0,
                event: {
                    type: 'snapshot_begin',
                    after_seq: 0,
                    first_seq: 1,
                    latest_seq: 1,
                    agent_id: 'codex',
                    agent_name: 'Codex',
                    state: 'ready',
                    legacy_adapter: {
                        agent_id: 'codex',
                        legacy_package: '@agentclientprotocol/codex-acp',
                        recommended_package: '@agentclientprotocol/codex-acp',
                        agent_version: '0.16.0',
                        installed_ready: true,
                    },
                },
            }) + '\n' + JSON.stringify({
                v: 1,
                seq: 0,
                event: {
                    type: 'session_ready',
                    agent_id: 'codex',
                    agent_name: 'codex-acp',
                    agent_version: '0.16.0',
                },
            }) + '\n' + JSON.stringify({
                v: 1,
                seq: 0,
                event: { type: 'snapshot_end', latest_seq: 1 },
            }) + '\n');

            const bar = host.querySelector('.acp-legacy-adapter-bar');
            expect(bar.hidden).toBe(false);
            expect(bar.textContent).toContain('already installed');
            const restartBtn = bar.querySelector('.acp-restart-btn.primary');
            expect(restartBtn?.textContent).toContain('Restart session');
            restartBtn.click();
            expect(sent.at(-1)).toEqual({ op: 'restart_adapter' });
            expect(bar.querySelector('.acp-restart-btn.primary')?.disabled).toBe(true);

            // Live session_ready from upgraded adapter clears the banner.
            view.handleRawOutput(JSON.stringify({
                v: 1,
                seq: 2,
                event: {
                    type: 'session_ready',
                    agent_id: 'codex',
                    agent_name: 'codex-acp',
                    agent_version: '2.18.0',
                },
            }) + '\n');
            expect(bar.hidden).toBe(true);
        } finally {
            view.destroy();
            host.remove();
            window.__omtSkippedLegacyAdapterSessions?.clear?.();
        }
    });

    it('ignores omitted historical available_commands and triggers history sync on manual retry when remote paging is inactive', () => {
        const host = document.createElement('div');
        document.body.appendChild(host);
        const view = new AcpSessionView(host, {
            sessionId: 'acp-history-retry-1',
            session: { id: 'acp-history-retry-1', name: 'Claude', agent_id: 'claude', agent_name: 'Claude Code' },
            sendCommand: () => true,
            t: (_k, fb) => fb || _k,
        });
        try {
            view.handleRawOutput(JSON.stringify({
                v: 1,
                seq: 0,
                event: {
                    type: 'available_commands',
                    commands: [{ name: 'rename', description: 'Rename session' }],
                },
            }) + '\n' + JSON.stringify({
                v: 1,
                seq: 5,
                event: {
                    type: 'available_commands',
                    commands_omitted: true,
                },
            }) + '\n');
            expect(view.commands).toEqual([{ name: 'rename', description: 'Rename session' }]);

            // Simulate non-remote fallback + manual Retry click -> triggers scheduleHistorySync(0).
            const syncSpy = vi.spyOn(view, 'scheduleHistorySync').mockImplementation(() => {});
            view._history.remote = false;
            view._pageError = 'history_unavailable';
            view._loadOlder(true);
            expect(syncSpy).toHaveBeenCalledWith(0);
            expect(view._pageError).toBe(false);
        } finally {
            view.destroy();
            host.remove();
        }
    });

    it('clears composer on goal_update ACK for /goal prompts and renders localized session_renamed history notice', () => {
        const host = document.createElement('div');
        document.body.appendChild(host);
        const sent = [];
        const view = new AcpSessionView(host, {
            sessionId: 'acp-goal-ack-1',
            session: { id: 'acp-goal-ack-1', name: 'Codex', agent_id: 'codex', agent_name: 'Codex', agent_state: 'idle' },
            sendCommand: (cmd) => { sent.push(cmd); return true; },
            t: (key, params) => {
                if (key === 'acp_session_renamed_notice') return `会话已重命名为「${params?.name}」。`;
                if (key === 'acp_session_forked_from_notice') return `已从「${params?.name}」分叉继续。`;
                if (key === 'acp_session_forked_notice') return '已从原会话分叉继续。';
                return key;
            },
        });
        try {
            // 1. Sending /goal clears composer immediately when goal_update arrives (without user_message).
            view.textarea.value = '/goal Port project to macOS';
            expect(view._submitPrompt()).toBe(true);
            expect(view._sendingPrompt).toBeTruthy();
            expect(view.textarea.value).toBe('/goal Port project to macOS');
            view.handleRawOutput(JSON.stringify({
                v: 1,
                seq: 10,
                event: {
                    type: 'goal_update',
                    goal_rev: 2,
                    goal: { objective: 'Port project to macOS', status: 'active', source: 'agent_meta' },
                },
            }) + '\n');
            expect(view._sendingPrompt).toBeNull();
            expect(view.textarea.value).toBe('');

            // 2. An unrelated goal_update does NOT prematurely ACK a regular non-/goal prompt.
            view.textarea.value = 'regular question';
            expect(view._submitPrompt()).toBe(true);
            expect(view._sendingPrompt).toBeTruthy();
            view.handleRawOutput(JSON.stringify({
                v: 1,
                seq: 11,
                event: {
                    type: 'goal_update',
                    goal_rev: 3,
                    goal: null,
                },
            }) + '\n');
            expect(view._sendingPrompt).toBeTruthy();
            expect(view.textarea.value).toBe('regular question');
            view._clearSendingPromptState();

            // 3. session_renamed system_notice renders localized feedback in session history.
            view.handleRawOutput(JSON.stringify({
                v: 1,
                seq: 12,
                event: {
                    type: 'system_notice',
                    kind: 'session_renamed',
                    name: 'feelime-issue4',
                    text: 'Session renamed to "feelime-issue4".',
                },
            }) + '\n');
            const notice = view.items.find(it => it.kind === 'system' && it.text.includes('feelime-issue4'));
            expect(notice).toBeTruthy();
            expect(notice.text).toBe('会话已重命名为「feelime-issue4」。');

            // 4. session_forked system_notice renders localized boundary text.
            view.handleRawOutput(JSON.stringify({
                v: 1,
                seq: 13,
                event: {
                    type: 'system_notice',
                    kind: 'session_forked',
                    parent_session_id: 'parent-1',
                    parent_name: 'Main Thread',
                    cutoff_seq: 42,
                    text: 'Branched from "Main Thread".',
                },
            }) + '\n');
            const forkNotice = view.items.find(it => it.kind === 'system' && it.text.includes('Main Thread'));
            expect(forkNotice).toBeTruthy();
            expect(forkNotice.text).toBe('已从「Main Thread」分叉继续。');
        } finally {
            view.destroy();
            host.remove();
        }
    });

    it('builds agent handoff dialog with agent session id (not OMT id), session file paths, target agent suffix, and guidelines', async () => {
        const fs = await import('node:fs');
        const path = await import('node:path');
        const dialogSrc = fs.readFileSync(path.resolve(__dirname, '../dialog.js'), 'utf8');
        const classSrc = `class H {\n${dialogSrc}\n}\nreturn H;`;
        const H = new Function(classSrc)();
        const app = new H();
        app._getLang = () => 'zh';
        app._acpDirBasename = (cwd) => String(cwd || '').split('/').filter(Boolean).pop() || '/';
        app._deviceAcpAgents = new Map([
            ['dev-1', [
                { id: 'codex', name: 'Codex', available: true },
                { id: 'claude', name: 'Claude Code', available: true },
                { id: 'pi', name: 'Pi', available: true },
            ]],
        ]);
        app.sessions = [{
            id: 'dev-1~omt-uuid-9999',
            device_id: 'dev-1',
            session_kind: 'acp',
            agent_id: 'codex',
            agent_name: 'Codex',
            name: 'task-932-bigo',
            cwd: '/data/work/repo',
            group_name: 'Work',
        }];
        app.terminals = {};
        let resolveHandoffInfo;
        app.getAcpSessionHandoffInfo = vi.fn(() => new Promise((resolve) => {
            resolveHandoffInfo = resolve;
        }));
        const openSpy = vi.fn().mockResolvedValue(undefined);
        app.openNewSessionDialog = openSpy;

        // Opens dialog immediately WITHOUT blocking on getAcpSessionHandoffInfo,
        // honoring the explicit targetAgentId selected from the submenu.
        await app.handoffAgentSession('dev-1~omt-uuid-9999', { x: 10, y: 20 }, { targetAgentId: 'claude' });

        expect(app.getAcpSessionHandoffInfo).toHaveBeenCalledWith('dev-1', 'omt-uuid-9999');
        expect(openSpy).toHaveBeenCalledTimes(1);
        const [devId, opts] = openSpy.mock.calls[0];
        expect(devId).toBe('dev-1');
        expect(opts.sessionKind).toBe('acp');
        expect(opts.agentId).toBe('claude');
        expect(opts.groupName).toBe('Work');
        expect(opts.agentHandoff.cwd).toBe('/data/work/repo');
        expect(opts.agentHandoff.sourceName).toBe('task-932-bigo');
        expect(opts.agentHandoff.infoPromise).toBeTruthy();

        // Initial prompt before RPC resolves still includes core handoff guardrails
        // and never mislabels OMT session ID as the Agent Session ID.
        expect(opts.agentHandoff.prompt).not.toContain('原 Agent Session ID：omt-uuid-9999');
        expect(opts.agentHandoff.prompt).toContain('git status');
        expect(opts.agentHandoff.prompt).toContain('不要把大日志文件全量塞进上下文');

        // Resolve RPC and verify _buildAgentHandoffPrompt incorporates native Agent Session ID & file paths.
        resolveHandoffInfo({
            session_id: 'omt-uuid-9999',
            agent_id: 'codex',
            agent_name: 'Codex',
            name: 'task-932-bigo',
            cwd: '/data/work/repo',
            acp_session_id: '01a25ebf-f123-7143-b3cc-4c6ba001645e',
            agent_session_file: '/home/u/.codex/sessions/2026/12/31/rollout-01a25ebf-f123-7143-b3cc-4c6ba001645e.jsonl',
            omt_history_file: '/home/u/.omt/acp-sessions/omt-uuid-9999.history.jsonl',
        });
        const resolvedInfo = await opts.agentHandoff.infoPromise;
        const fullPrompt = app._buildAgentHandoffPrompt({
            sourceAgentId: resolvedInfo.agent_id,
            sourceAgentName: resolvedInfo.agent_name,
            sourceName: resolvedInfo.name,
            cwd: resolvedInfo.cwd,
            agentSessionId: resolvedInfo.acp_session_id,
            agentSessionFile: resolvedInfo.agent_session_file,
            omtHistoryFile: resolvedInfo.omt_history_file,
        });
        expect(fullPrompt).toContain('01a25ebf-f123-7143-b3cc-4c6ba001645e');
        expect(fullPrompt).toContain('/home/u/.codex/sessions/2026/12/31/rollout-01a25ebf-f123-7143-b3cc-4c6ba001645e.jsonl');
        expect(fullPrompt).toContain('/home/u/.omt/acp-sessions/omt-uuid-9999.history.jsonl');
        expect(fullPrompt).not.toContain('额度');
        expect(fullPrompt).not.toMatch(/quota/i);
        expect(app._handoffAgentSuffix('claude')).toBe('claude');
        expect(app._handoffAgentSuffix('codex')).toBe('codex');
        expect(app._handoffAgentSuffix('antigravity')).toBe('agy');

        // Auto-resize initial prompt textarea grows up to 10 lines and enables scroll beyond 10 lines.
        const ta = document.createElement('textarea');
        ta.id = 'newAcpInitialPrompt';
        ta.style.fontSize = '14px';
        ta.style.lineHeight = '20px';
        ta.style.paddingTop = '8px';
        ta.style.paddingBottom = '8px';
        ta.style.borderTopWidth = '1px';
        ta.style.borderBottomWidth = '1px';
        document.body.appendChild(ta);
        ta.value = 'line1\nline2\nline3\nline4\nline5';
        app._autoResizeNewSessionPrompt(ta);
        expect(ta.style.height).toBe('118px');
        expect(ta.style.overflowY).toBe('hidden');
        ta.value = Array.from({ length: 16 }, (_, i) => `line ${i + 1}`).join('\n');
        app._autoResizeNewSessionPrompt(ta);
        expect(ta.style.height).toBe('218px');
        expect(ta.style.overflowY).toBe('auto');
        ta.remove();
    });

    it('opens an Agent submenu for ctx-handoff-agent, puts other agents first, tags current agent, and forwards selected targetAgentId', async () => {
        const { fragmentClass, readSource } = await import('./helpers/source.js');
        const SessionsMixin = fragmentClass(readSource('js/sessions.js'));
        document.body.innerHTML = `<div id="contextMenu" style="display:block"></div>`;
        const app = Object.create(SessionsMixin.prototype);
        app._sessionT = (k) => ({ session_handoff_current_agent: '当前', acp_agent_missing: '未安装' }[k] || k);
        app._deviceSupportsAcp = () => true;
        app._deviceAcpAgents = new Map([
            ['dev-1', [
                { id: 'codex', name: 'Codex', available: true },
                { id: 'claude', name: 'Claude Code', available: true },
                { id: 'pi', name: 'Pi', available: true },
            ]],
        ]);
        app.sessions = [{
            id: 'dev-1~s1',
            device_id: 'dev-1',
            session_kind: 'acp',
            agent_id: 'codex',
            name: 'work',
        }];
        app.terminals = {};
        app.hideContextMenu = vi.fn();
        app.hideDeviceContextMenu = vi.fn();
        app.closeNavDropdown = vi.fn();
        app._positionSubmenu = vi.fn();
        app.handoffAgentSession = vi.fn();

        const parentMenu = document.getElementById('contextMenu');
        const trigger = document.createElement('button');
        trigger.dataset.act = 'ctx-handoff-agent';
        parentMenu.appendChild(trigger);

        app._showCtxAgentSubmenu('dev-1', trigger, parentMenu, { handoffSessionId: 'dev-1~s1' });
        const submenu = document.getElementById('ctxAgentSubmenu');
        expect(submenu).toBeTruthy();
        const items = [...submenu.querySelectorAll('.ctx-agent-submenu-item')];
        // Other agents (claude, pi) appear before the current agent (codex)
        expect(items.map(el => el.dataset.agentId)).toEqual(['claude', 'pi', 'codex']);
        expect(items[2].textContent).toContain('(当前)');

        items[1].click();
        expect(app.handoffAgentSession).toHaveBeenCalledWith('dev-1~s1', expect.any(Object), { targetAgentId: 'pi' });
        submenu.remove();
    });
});
