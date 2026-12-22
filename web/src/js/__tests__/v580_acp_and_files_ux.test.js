// @vitest-environment jsdom
import fs from 'node:fs';
import path from 'node:path';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { AcpSessionView, extractGoalMarkers } from '../acp_view.js';
import { createOmtI18n, OMT_I18N_DICTIONARIES } from '../i18n.js';
import { openAgentWindow } from '../shell_bridge.js';
import { fragmentClass } from './helpers/source.js';

const REPO_ROOT = path.resolve(import.meta.dirname, '../../../../');
const filesSrc = fs.readFileSync(path.join(REPO_ROOT, 'web/src/js/files.js'), 'utf8');
const splitSrc = fs.readFileSync(path.join(REPO_ROOT, 'web/src/js/split_view.js'), 'utf8');
const stylesSrc = fs.readFileSync(path.join(REPO_ROOT, 'web/src/styles.css'), 'utf8');

describe('v5.8.0 ACP UX polish (goal markers, submenus, unified menu, copy tooltips, continuous history, i18n)', () => {
    let host;
    let view;
    let sent;
    let copied;
    let zhI18n;

    beforeEach(() => {
        host = document.createElement('div');
        document.body.appendChild(host);
        sent = [];
        copied = [];
        zhI18n = createOmtI18n(OMT_I18N_DICTIONARIES);
        zhI18n.setLanguage('zh');
        view = new AcpSessionView(host, {
            sessionId: 'dev1~acp-580',
            session: { agent_id: 'claude', agent_name: 'Claude Code', cwd: '/repo/app' },
            sendCommand: (cmd) => { sent.push(cmd); return true; },
            copyText: (text) => { copied.push(text); },
            saveHistoryArchive: async () => {},
            historyCache: null,
            t: (k, v) => zhI18n.t(k, v),
        });
    });

    afterEach(() => {
        view?.destroy();
        host?.remove();
    });

    it.each(['yoloBadge', 'agentLogoBtn', 'modelCtxBtn'])('keeps %s open on split-pane wheel input', key => {
        const Split = fragmentClass(splitSrc);
        const app = Object.assign(new Split(), {
            _shellInfo: { desktop_shell: true },
            _splitView: { panes: new Map([['s', { terminal: host }]]) },
            currentSessionId: 's',
            terminals: { s: { term: { focus: () => view.textarea.focus() } } },
            _splitActivate(sid, focus) { if (focus) this.terminals[sid].term.focus(); },
        });
        view[key].click();
        const panel = view._popup.panel;
        const target = panel.appendChild(document.createElement('span'));
        app._splitActivateFromWheel('s', target);
        expect(panel.hidden).toBe(false);
        app._splitActivateFromWheel('s', view.streamWrap);
        expect(document.activeElement).toBe(view.textarea);
        expect(panel.hidden).toBe(true);
    });

    const emit = (seq, event) => {
        view.handleWireEvent({ v: 1, seq, ts: 1700000000000 + seq, event });
        view.render();
    };

    it('renders GOAL_COMPLETE and GOAL_CANCELLED semantically while ignoring code blocks', () => {
        const parsed = extractGoalMarkers('Done.\n```html\n<!-- GOAL_COMPLETE -->\n```\nInline `<!-- GOAL_CANCELLED -->` ok.\n<!-- GOAL_COMPLETE -->');
        expect(parsed.markers).toEqual(['complete']);
        expect(parsed.text).toContain('```html\n<!-- GOAL_COMPLETE -->\n```');
        expect(parsed.text).toContain('`<!-- GOAL_CANCELLED -->`');
        expect(parsed.text.trimEnd().endsWith('<!-- GOAL_COMPLETE -->')).toBe(false);

        emit(1, { type: 'goal_update', goal: { objective: 'Ship v5.8.0', status: 'active' } });
        emit(2, { type: 'user_message', turn_id: 't1', text: '/goal Ship v5.8.0' });
        emit(3, { type: 'agent_message_chunk', turn_id: 't1', text: 'All checks passed.\n<!-- GOAL_COMPLETE -->' });
        emit(4, { type: 'turn_done', turn_id: 't1', stop_reason: 'end_turn' });

        const card = host.querySelector('.acp-assistant-card');
        expect(card.textContent).not.toContain('GOAL_COMPLETE');
        const badge = card.querySelector('.acp-goal-marker-badge.is-complete');
        expect(badge).not.toBeNull();
        expect(badge.textContent).toContain('目标已完成');
        expect(view.activeGoal.status).toBe('complete');
    });

    it('provides copy icon + clipboard tooltip on user bubble, agent bubble, info card Session ID, and history Session ID', async () => {
        emit(1, {
            type: 'session_ready',
            agent_id: 'codex',
            agent_name: 'Codex',
            acp_session_id: 'sid-copy-test-123',
            cwd: '/repo/app',
        });
        emit(2, { type: 'user_message', turn_id: 't1', text: 'Hello user text' });
        emit(3, { type: 'agent_message_chunk', turn_id: 't1', text: 'Hello assistant text\n<!-- GOAL_COMPLETE -->' });
        emit(4, { type: 'turn_done', turn_id: 't1', stop_reason: 'end_turn' });

        // User bubble dual copy (rich text + plain text with distinct icons & tooltips)
        const userRichCopy = host.querySelector('.acp-user-bubble [data-copy-mode="rich"]');
        const userPlainCopy = host.querySelector('.acp-user-bubble [data-copy-mode="plain"]');
        expect(userRichCopy).not.toBeNull();
        expect(userPlainCopy).not.toBeNull();
        expect(userRichCopy.innerHTML).not.toBe(userPlainCopy.innerHTML);
        userRichCopy.click();
        await Promise.resolve();
        await Promise.resolve();
        expect(host.querySelector('.acp-copy-tooltip')?.textContent).toBe('已复制富文本');
        userPlainCopy.click();
        await Promise.resolve();
        await Promise.resolve();
        expect(copied.at(-1)).toBe('Hello user text');
        expect(host.querySelector('.acp-copy-tooltip')?.textContent).toBe('已复制纯文本');

        // Assistant bubble dual copy (strips GOAL_COMPLETE marker)
        const asstRichCopy = host.querySelector('.acp-assistant-card [data-copy-mode="rich"]');
        const asstPlainCopy = host.querySelector('.acp-assistant-card [data-copy-mode="plain"]');
        expect(asstRichCopy).not.toBeNull();
        expect(asstPlainCopy).not.toBeNull();
        asstPlainCopy.click();
        await Promise.resolve();
        expect(copied.at(-1)).toBe('Hello assistant text');
        expect(host.querySelector('.acp-copy-tooltip')?.textContent).toBe('已复制纯文本');

        // Agent info card distinguishes Agent Session ID and OMT Session ID, both copyable
        host.querySelector('.acp-agent-logo-btn').click();
        const cardText = host.querySelector('.acp-agent-info-card').textContent;
        expect(cardText).toContain('Agent 会话 ID');
        expect(cardText).toContain('OMT 会话 ID');
        const infoCopy = host.querySelector('.acp-agent-info-card .acp-sid-copy-btn');
        expect(infoCopy).not.toBeNull();
        infoCopy.click();
        await Promise.resolve();
        expect(copied.at(-1)).toBe('sid-copy-test-123');
        const omtInfoCopy = host.querySelector('.acp-agent-info-card .acp-omt-sid-copy-btn');
        expect(omtInfoCopy).not.toBeNull();
        omtInfoCopy.click();
        await Promise.resolve();
        expect(copied.at(-1)).toBe('dev1~acp-580');

        // History popover Session ID copy
        host.querySelector('.acp-history-btn').click();
        emit(0, {
            type: 'session_list_result',
            sessions: [{ session_id: 'hist-sid-999', title: 'Prior', cwd: '/repo/app' }],
        });
        const histCopy = host.querySelector('.acp-history-item .acp-sid-copy-btn');
        expect(histCopy).not.toBeNull();
        histCopy.click();
        await Promise.resolve();
        expect(copied.at(-1)).toBe('hist-sid-999');
    });

    it('renders unified permission+agent menu with prefix icons & right-aligned checkmarks, and localized Model/Thinking submenus', () => {
        emit(1, {
            type: 'session_ready',
            agent_id: 'antigravity',
            agent_name: 'Antigravity',
            modes: [{ id: 'plan', name: 'Plan' }, { id: 'code', name: 'Code' }],
            current_mode: 'plan',
            config_options: [
                {
                    id: 'model',
                    category: 'model',
                    currentValue: 'm1',
                    options: [{ value: 'm1', name: 'Gemini 4' }, { value: 'm2', name: 'Claude 4' }],
                },
                {
                    id: 'thought_level',
                    name: 'Thinking',
                    category: 'thought_level',
                    currentValue: 'medium',
                    options: [
                        { value: 'low', name: 'low' },
                        { value: 'medium', name: 'medium' },
                        { value: 'high', name: 'high' },
                    ],
                },
            ],
        });

        // Unified menu (no duplicate modePicker)
        expect(host.querySelector('.acp-mode-picker')).toBeNull();
        host.querySelector('.acp-yolo-badge').click();
        const opts = [...host.querySelectorAll('.acp-perm-menu .acp-mode-option')];
        expect(opts.length).toBe(6); // 3 permission + 2 agent modes + keep-alive toggle
        for (const opt of opts) {
            expect(opt.querySelector('.acp-menu-icon svg')).not.toBeNull();
            expect(opt.querySelector('.acp-menu-label')).not.toBeNull();
            expect(opt.querySelector('.acp-menu-check')).not.toBeNull();
        }
        const activeModeOpt = host.querySelector('.acp-perm-menu .acp-mode-option[data-mode-id="plan"]');
        expect(activeModeOpt.querySelector('.acp-menu-check').textContent).toBe('✓');

        // Model & Thinking level submenus with zh i18n
        host.querySelector('.acp-model-ctx-btn').click();
        const thoughtWrap = host.querySelector('.acp-submenu-wrap[data-submenu="thinking"]');
        expect(thoughtWrap.querySelector('.acp-menu-label').textContent).toBe('思考深度');
        expect(thoughtWrap.querySelector('.acp-submenu-value').textContent).toBe('中');
        thoughtWrap.querySelector('.acp-submenu-trigger').click();
        const thoughtPanel = thoughtWrap.querySelector('.acp-submenu');
        expect(thoughtPanel.hidden).toBe(false);
        expect(thoughtPanel.querySelector('[data-thought-value="high"] .acp-menu-label').textContent).toBe('高');

        // Export local history is NOT rendered inside chat stream DOM
        expect(host.querySelector('.acp-history-archive')).toBeNull();
        expect(view.canExportHistoryArchive()).toBe(true);
    });

    it('keeps .acp-status-pill visible on narrow/mobile screens in CSS', () => {
        expect(stylesSrc).not.toMatch(/\.acp-status-pill[^}]*display:\s*none/);
    });

    it('loads earlier history pages when wheel/scroll reaches top even on compact views and shows retained start note', async () => {
        emit(0, {
            type: 'snapshot_begin',
            after_seq: 0,
            first_seq: 50,
            latest_seq: 52,
            history_paged: true,
            history_floor: 20,
            history_epoch: 'ep-top',
            state: 'idle',
        });
        emit(50, { type: 'user_message', turn_id: 't50', text: 'Latest Q' });
        emit(51, { type: 'agent_message_chunk', turn_id: 't50', text: 'Latest A' });
        emit(52, { type: 'turn_done', turn_id: 't50', stop_reason: 'end_turn' });
        emit(0, { type: 'snapshot_end', latest_seq: 52, history_floor: 20, history_epoch: 'ep-top', state: 'idle' });

        // Simulate wheel-up at scrollTop = 0 and verify continuous multi-page loading
        Object.defineProperty(view.streamWrap, 'clientHeight', { value: 400, configurable: true });
        view.streamWrap.scrollTop = 0;
        view.streamWrap.dispatchEvent(new WheelEvent('wheel', { deltaY: -120, bubbles: true }));
        await Promise.resolve();
        await Promise.resolve();
        const req1 = sent.find(c => c.op === 'history_page' && c.before_seq === 50);
        expect(req1).toBeTruthy();

        // Deliver page 1 (seqs 48..49); because scrollTop stays 0 and more history exists, page 2 auto-triggers!
        emit(0, {
            type: 'history_page',
            request_id: req1.request_id,
            before_seq: 50,
            history_epoch: 'ep-top',
            history_floor: 20,
            events: [
                { v: 1, seq: 48, ts: 1700000000048, event: { type: 'user_message', turn_id: 't48', text: 'Earlier Q1' } },
                { v: 1, seq: 49, ts: 1700000000049, event: { type: 'agent_message_chunk', turn_id: 't48', text: 'Earlier A1' } },
            ],
        });
        await Promise.resolve();
        await Promise.resolve();
        await Promise.resolve();
        expect(sent.some(c => c.op === 'history_page' && c.before_seq === 48)).toBe(true);

        // Floor banner is never shown to the user; when the Agent supports loadSession,
        // omta silently backfills earlier history from the Agent automatically once.
        view._history.remoteFloor = 48;
        view._history.localFloor = 48;
        view._pageJob = null;
        view.acpSessionId = 'agent-sid-123';
        view.cwd = '/workspace/demo';
        view.sessionCapabilities = { load: true, list: true, fork: false };
        view._renderHistoryButton();
        expect(view.historyFloorNote.hidden).toBe(true);
        expect(view.historyMore.hidden).toBe(false);
        expect(view.historyMore.getAttribute('aria-busy')).toBe('true');
        expect(sent.filter(c => c.op === 'load_session')).toEqual([{
            op: 'load_session',
            session_id: 'agent-sid-123',
            fork: false,
            silent: true,
            cwd: '/workspace/demo',
        }]);
        // Re-rendering must not trigger duplicate load_session calls for the same session.
        view._renderHistoryButton();
        expect(sent.filter(c => c.op === 'load_session')).toHaveLength(1);

        // Header history button uses a clock SVG icon (never the ambiguous ↺ refresh char).
        expect(view.historyBtn.querySelector('svg.acp-history-btn-icon')).toBeTruthy();
        expect(view.historyBtn.textContent).not.toContain('↺');
    });

    it('counts each collapsed fold_group as 1 visible message when clicking Load earlier messages', async () => {
        emit(0, {
            type: 'snapshot_begin',
            after_seq: 0,
            first_seq: 100,
            latest_seq: 102,
            history_paged: true,
            history_floor: 1,
            history_epoch: 'ep-fold',
            state: 'idle',
        });
        emit(100, { type: 'user_message', turn_id: 't100', text: 'Latest Q' });
        emit(101, { type: 'agent_message_chunk', turn_id: 't100', text: 'Latest A' });
        emit(102, { type: 'turn_done', turn_id: 't100', stop_reason: 'end_turn' });
        emit(0, { type: 'snapshot_end', latest_seq: 102, history_floor: 1, history_epoch: 'ep-fold', state: 'idle' });

        // Click "Load earlier messages"
        view.historyMore.click();
        await Promise.resolve();
        await Promise.resolve();
        const req1 = sent.find(c => c.op === 'history_page' && c.before_seq === 100);
        expect(req1).toBeTruthy();

        // Page 1: 10 interleaved thoughts + tools (seqs 90..99) collapse into ONE fold_group (+1 visible node < 6)
        const page1Events = [];
        for (let s = 90; s <= 99; s++) {
            page1Events.push({
                v: 1,
                seq: s,
                ts: 1700000000000 + s,
                event: s % 2 === 0
                    ? { type: 'agent_thought_chunk', turn_id: 't90', text: `Thought ${s}` }
                    : { type: 'tool_call', turn_id: 't90', tool_call_id: `tc-${s}`, title: `Run ${s}`, status: 'completed' },
            });
        }
        emit(0, {
            type: 'history_page',
            request_id: req1.request_id,
            before_seq: 100,
            history_epoch: 'ep-fold',
            history_floor: 1,
            events: page1Events,
        });
        await Promise.resolve();
        await Promise.resolve();
        await Promise.resolve();

        // Because the 10 raw events folded into 1 visible node, it must automatically request page 2
        const req2 = sent.find(c => c.op === 'history_page' && c.before_seq === 90);
        expect(req2).toBeTruthy();

        // Page 2: 6 more folded tool calls (seqs 84..89) merge into the SAME fold_group (+0 visible nodes!)
        const page2Events = [];
        for (let s = 84; s <= 89; s++) {
            page2Events.push({
                v: 1,
                seq: s,
                ts: 1700000000000 + s,
                event: { type: 'tool_call', turn_id: 't90', tool_call_id: `tc-${s}`, title: `Run ${s}`, status: 'completed' },
            });
        }
        emit(0, {
            type: 'history_page',
            request_id: req2.request_id,
            before_seq: 90,
            history_epoch: 'ep-fold',
            history_floor: 1,
            events: page2Events,
        });
        await Promise.resolve();
        await Promise.resolve();
        await Promise.resolve();

        // Still only 1 net visible node added (all 16 items folded as 1), so page 3 must be requested
        const req3 = sent.find(c => c.op === 'history_page' && c.before_seq === 84);
        expect(req3).toBeTruthy();

        // Page 3: 5 visible user/assistant messages (seqs 79..83) -> total net visible = 1 + 5 = 6 -> stops!
        emit(0, {
            type: 'history_page',
            request_id: req3.request_id,
            before_seq: 84,
            history_epoch: 'ep-fold',
            history_floor: 1,
            events: [
                { v: 1, seq: 79, ts: 1700000000079, event: { type: 'user_message', turn_id: 't79', text: 'Q1' } },
                { v: 1, seq: 80, ts: 1700000000080, event: { type: 'agent_message_chunk', turn_id: 't79', text: 'A1' } },
                { v: 1, seq: 81, ts: 1700000000081, event: { type: 'user_message', turn_id: 't81', text: 'Q2' } },
                { v: 1, seq: 82, ts: 1700000000082, event: { type: 'agent_message_chunk', turn_id: 't81', text: 'A2' } },
                { v: 1, seq: 83, ts: 1700000000083, event: { type: 'user_message', turn_id: 't83', text: 'Q3' } },
            ],
        });
        await Promise.resolve();
        await Promise.resolve();
        await Promise.resolve();

        expect(sent.some(c => c.op === 'history_page' && c.before_seq === 79)).toBe(false);
        expect(view._buildDisplayNodes().length).toBe(8);
    });
});

describe('v5.8.0 Files breadcrumb ellipsis, multi-select, destination autocomplete, toolbar default & Osan window', () => {
    const FilesHarness = fragmentClass(filesSrc);
    const SplitHarness = fragmentClass(splitSrc);

    function createFilesApp() {
        document.body.innerHTML = `
            <div id="filesView">
                <div id="fileBreadcrumb" class="file-breadcrumb"></div>
                <div id="fileBulkBar" class="files-bulk-bar" hidden></div>
                <div id="fileList"></div>
                <div id="fileContextMenu" style="display:none"></div>
            </div>
        `;
        const app = new FilesHarness();
        const zh = createOmtI18n(OMT_I18N_DICTIONARIES);
        zh.setLanguage('zh');
        app.escHtml = (s) => String(s ?? '').replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;');
        app.escAttr = (s) => app.escHtml(s).replace(/"/g, '&quot;');
        app._fileT = (k, v) => zh.t(k, v);
        app._fileTHtml = (k, v) => app.escHtml(zh.t(k, v));
        app._updateFilesNavBack = () => {};
        app._syncFilesHideDotfilesControl = () => {};
        app._filesHideDotfiles = () => false;
        app._fileSurfaceSessionId = () => 's1';
        app._fileSurfaceWs = () => ({ readyState: 1 });
        app._fileSurfaceContext = () => ({ sessionId: 's1', stillCurrent: () => true });
        app._errorCodeLine = (_c, msg) => msg;
        app._formatSize = (n) => `${n || 0}B`;
        app._fileIconHtml = () => '<span class="fi-icon"></span>';
        app._fileItemActsAsDir = (it) => Boolean(it?.is_dir);
        app._fileItemIsBrokenSymlink = () => false;
        app._viewerKindForName = () => 'text';
        app._hideFileDriveMenu = () => {};
        app.showMessage = () => {};
        app.showToast = () => {};
        app.fileListDir = () => {};
        app._fileState = () => (app._st ||= { fileManagerPath: '/home/u/work' });
        app._filesElement = (id) => document.getElementById(id);
        return app;
    }

    it('collapses long Files breadcrumb with ellipsis, expands with clickable middle segments, copy, and collapse', () => {
        const app = createFilesApp();
        app._renderBreadcrumb('/home/exampleuser/code/oh-my-term/gitea/oh-my-term/crates/omtc/src', 'acp.rs');
        const bc = document.getElementById('fileBreadcrumb');
        const ellipsis = bc.querySelector('.fb-ellipsis');
        expect(ellipsis).not.toBeNull();
        expect(ellipsis.textContent).toBe('…');

        // Expand shows every middle segment + copy + collapse
        app._toggleFilesBreadcrumbExpanded(true);
        expect(bc.classList.contains('is-expanded')).toBe(true);
        expect(bc.querySelector('a[data-path="/home/exampleuser/code"]')).not.toBeNull();
        expect(bc.querySelector('.fb-copy-btn')).not.toBeNull();
        expect(bc.querySelector('.fb-collapse-btn')).not.toBeNull();

        // Collapse returns to compact ellipsis
        app._toggleFilesBreadcrumbExpanded(false);
        expect(bc.classList.contains('is-expanded')).toBe(false);
        expect(bc.querySelector('.fb-ellipsis')).not.toBeNull();
    });

    it('renders icons on every file context menu item, supports multi-select bulk delete/copy/move, and caps autocomplete with ……', async () => {
        const app = createFilesApp();
        const items = [
            { name: 'a.txt', is_dir: false, size: 10 },
            { name: 'b.txt', is_dir: false, size: 20 },
            { name: 'sub', is_dir: true, size: 0 },
        ];
        app._renderFileList(items, '/home/u/work');

        // Context menu icons + new items
        app.showFileContextMenu({ clientX: 20, clientY: 20 }, '/home/u/work/a.txt');
        const ctxItems = [...document.querySelectorAll('#fileContextMenu .ctx-item')];
        expect(ctxItems.length).toBeGreaterThanOrEqual(8);
        for (const item of ctxItems) {
            expect(item.querySelector('svg.ctx-item-icon')).not.toBeNull();
        }
        expect(document.querySelector('#fileContextMenu [data-act="file-ctx-multiselect"]')).not.toBeNull();
        expect(document.querySelector('#fileContextMenu [data-act="file-ctx-copy"]')).not.toBeNull();
        expect(document.querySelector('#fileContextMenu [data-act="file-ctx-move"]').textContent).toContain('移动到…');

        // Multi-select + bulk delete with confirmation
        app._enterFilesMultiSelect('/home/u/work/a.txt');
        app._toggleFileSelection('/home/u/work/b.txt');
        const bulkBar = document.getElementById('fileBulkBar');
        expect(bulkBar.hidden).toBe(false);
        expect(bulkBar.textContent).toContain('已选 2 项');
        expect(document.querySelectorAll('.file-item.is-selected')).toHaveLength(2);

        const sentOps = [];
        app._fileSend = (msg, cb) => {
            sentOps.push(msg);
            if (msg.type === 'file_list') {
                const dirs = Array.from({ length: 12 }, (_, idx) => ({
                    name: `proj-${String(idx).padStart(2, '0')}`,
                    is_dir: true,
                }));
                cb({ cwd: msg.cwd, data: JSON.stringify(dirs) });
            } else {
                cb({ status: 'ok' });
            }
            return true;
        };

        let confirmCalls = 0;
        app.showConfirm = async () => { confirmCalls++; return true; };
        await app.fileBulkDelete();
        expect(confirmCalls).toBe(1);
        expect(sentOps.filter(o => o.type === 'file_delete')).toHaveLength(2);

        // Destination modal prefix autocomplete with 8-item cap + …… expand + multi-file batch file_copy & file_move
        app._enterFilesMultiSelect('/home/u/work/a.txt');
        app._toggleFileSelection('/home/u/work/b.txt');
        const copyPromise = app.fileBulkCopy();
        const input = document.querySelector('.file-dest-input');
        expect(input).not.toBeNull();
        input.value = '/home/u/work/proj-';
        input.dispatchEvent(new Event('input'));
        await Promise.resolve();
        await Promise.resolve();

        let sugItems = document.querySelectorAll('.file-dest-sug-item');
        expect(sugItems).toHaveLength(8);
        const moreBtn = document.querySelector('.file-dest-more-btn');
        expect(moreBtn).not.toBeNull();
        expect(moreBtn.textContent).toBe('……');
        moreBtn.click();
        sugItems = document.querySelectorAll('.file-dest-sug-item');
        expect(sugItems).toHaveLength(12);

        // Click first candidate to autocomplete and confirm multi-file copy (2 files)
        sugItems[0].click();
        expect(input.value).toBe('/home/u/work/proj-00/');
        document.querySelector('.file-dest-ok').click();
        await copyPromise;
        expect(sentOps.filter(o => o.type === 'file_copy')).toHaveLength(2);
        expect(sentOps.some(o => o.type === 'file_copy' && o.cwd === '/home/u/work/a.txt' && o.name === '/home/u/work/proj-00/a.txt')).toBe(true);
        expect(sentOps.some(o => o.type === 'file_copy' && o.cwd === '/home/u/work/b.txt' && o.name === '/home/u/work/proj-00/b.txt')).toBe(true);

        // Multi-file batch file_move (2 files)
        app._enterFilesMultiSelect('/home/u/work/a.txt');
        app._toggleFileSelection('/home/u/work/b.txt');
        const movePromise = app.fileBulkMove();
        const moveInput = document.querySelector('.file-dest-input');
        moveInput.value = '/home/u/work/proj-01';
        document.querySelector('.file-dest-ok').click();
        await movePromise;
        expect(sentOps.filter(o => o.type === 'file_move')).toHaveLength(2);

        // Switching sessions while destination modal is open aborts transfer cleanly
        let sessionStillCurrent = true;
        app._fileSurfaceContext = () => ({ sessionId: 's1', stillCurrent: () => sessionStillCurrent });
        app._enterFilesMultiSelect('/home/u/work/a.txt');
        const abortedMove = app.fileBulkMove();
        sessionStillCurrent = false;
        document.querySelector('.file-dest-input').value = '/home/u/work/proj-02';
        document.querySelector('.file-dest-ok').click();
        await abortedMove;
        expect(sentOps.filter(o => o.type === 'file_move')).toHaveLength(2);
    });

    it('defaults mobile/narrow control bar to bottom when unset while honoring explicit preferences', () => {
        const s = new SplitHarness();
        localStorage.removeItem('omt_toolbar_position');
        s.isMobile = true;
        expect(s._toolbarPosition()).toBe('bottom');
        s.isMobile = false;
        s.isNarrowViewport = () => true;
        expect(s._toolbarPosition()).toBe('bottom');
        s.isNarrowViewport = () => false;
        expect(s._toolbarPosition()).toBe('top');

        localStorage.setItem('omt_toolbar_position', 'top');
        s.isMobile = true;
        expect(s._toolbarPosition()).toBe('top');
        localStorage.removeItem('omt_toolbar_position');
    });

    it('invokes open_terminal_window with agent=true only when agent_window capability is present', async () => {
        const invoked = [];
        const win = {
            __TAURI__: {
                core: {
                    invoke: async (cmd, args) => { invoked.push({ cmd, args }); },
                },
            },
        };
        // Legacy omtn-desktop without agent_window returns false instead of opening a plain terminal window
        expect(await openAgentWindow(win, { contract_version: 1, desktop_shell: true })).toBe(false);
        expect(invoked).toEqual([]);
        const ok = await openAgentWindow(win, { contract_version: 1, desktop_shell: true, agent_window: true });
        expect(ok).toBe(true);
        expect(invoked).toEqual([{ cmd: 'open_terminal_window', args: { sessionId: null, agent: true } }]);
    });
});
