// @vitest-environment jsdom
import { describe, it, expect, beforeEach } from 'vitest';
import { readFileSync } from 'fs';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';
import { AcpSessionView, getAcpEnterMode, setAcpEnterMode } from '../acp_view.js';

const __dirname = dirname(fileURLToPath(import.meta.url));
const dialogSource = readFileSync(join(__dirname, '..', 'dialog.js'), 'utf-8');
const bodyHtml = readFileSync(join(__dirname, '..', '..', 'body.html'), 'utf-8');

function extractMethod(src, sig) {
    const start = src.indexOf(sig);
    expect(start, sig).toBeGreaterThan(-1);
    let depth = 0;
    let i = start;
    for (; i < src.length; i++) {
        if (src[i] === '(') depth++;
        else if (src[i] === ')') {
            depth--;
            if (depth === 0) { i++; break; }
        }
    }
    for (; i < src.length; i++) {
        if (src[i] === '{') break;
    }
    depth = 0;
    for (; i < src.length; i++) {
        if (src[i] === '{') depth++;
        if (src[i] === '}') depth--;
        if (depth === 0) return src.slice(start, i + 1);
    }
    throw new Error('method not closed: ' + sig);
}

describe('AcpSessionView resume, cwd switch, goal block, interleaved folding, and Enter mode', () => {
    let host;
    let sent;
    let cwdChanges;
    let browseCalls;
    let openedFiles;
    let view;

    beforeEach(() => {
        localStorage.removeItem('omt_acp_enter_mode');
        document.body.innerHTML = '';
        host = document.createElement('div');
        document.body.appendChild(host);
        sent = [];
        cwdChanges = [];
        browseCalls = [];
        openedFiles = [];
        view = new AcpSessionView(host, {
            sessionId: 'dev1~acp-1',
            session: { agent_id: 'antigravity', agent_name: 'Antigravity', cwd: '/repo/a' },
            sendCommand: (cmd) => { sent.push(cmd); return true; },
            openFilePath: (path, line, endLine) => { openedFiles.push({ path, line, endLine }); },
            onCwdChanged: (nextCwd) => { cwdChanges.push(nextCwd); },
            onBrowseDir: async (path) => {
                browseCalls.push(path);
                return {
                    path: path || '/repo/a',
                    parent: '/repo',
                    entries: [
                        { name: 'b', path: '/repo/b', is_dir: true },
                    ],
                };
            },
        });
    });

    const emit = (seq, event) => {
        view.handleWireEvent({ v: 1, seq, ts: 1700000000000 + seq, event });
        view.render();
    };

    it('keeps typed paths when a slow directory listing finishes after editing or closing', async () => {
        let finish;
        view.onBrowseDir = () => new Promise(resolve => { finish = resolve; });
        view.cwdEl.click();
        view.cwdBrowseBtn.click();
        view.cwdInput.value = '/manual';
        view.cwdInput.dispatchEvent(new Event('input'));
        finish({ path: '/stale', entries: [] });
        await Promise.resolve();
        expect(view.cwdBrowserBox.hidden).toBe(true);
        expect(view.cwdInput.value).toBe('/manual');
        view.cwdBrowseBtn.click();
        view.cwdPopover.querySelector('.acp-cwd-close').click();
        view.cwdEl.click();
        finish({ path: '/stale', entries: [] });
        await Promise.resolve();
        expect(view.cwdInput.value).toBe('/repo/a');
        expect(sent).toEqual([]);
    });

    it('opens CWD popover, browses directories, sends set_cwd, reflects updated cwd, and supports one-click undo', async () => {
        emit(1, {
            type: 'session_ready',
            agent_id: 'antigravity',
            agent_name: 'Antigravity',
            acp_session_id: 'sid-1',
            cwd: '/repo/a',
            capabilities: { load_session: true, list_sessions: true, fork_session: true },
        });
        emit(2, { type: 'agent_status', state: 'idle', cwd: '/repo/a' });

        const cwdBtn = host.querySelector('.acp-cwd-chip');
        expect(cwdBtn.tagName).toBe('BUTTON');
        expect(cwdBtn.textContent).toBe('/repo/a');

        cwdBtn.click();
        expect(host.querySelector('.acp-cwd-popover').hidden).toBe(false);
        expect(host.querySelector('.acp-cwd-input').value).toBe('/repo/a');

        const browseBtn = host.querySelectorAll('.acp-cwd-input-row .acp-popover-btn')[0];
        browseBtn.click();
        await Promise.resolve();
        await Promise.resolve();
        expect(browseCalls).toContain('/repo/a');
        const subBtn = host.querySelector('.acp-cwd-dir-btn');
        expect(subBtn.textContent).toContain('b');
        subBtn.click();
        await Promise.resolve();
        await Promise.resolve();
        expect(host.querySelector('.acp-cwd-input').value).toBe('/repo/b');

        const applyBtn = host.querySelector('.acp-cwd-input-row .acp-popover-btn.is-primary');
        applyBtn.click();
        expect(sent).toContainEqual({ op: 'set_cwd', cwd: '/repo/b' });
        expect(host.querySelector('.acp-cwd-popover').hidden).toBe(true);

        emit(3, { type: 'agent_status', state: 'idle', cwd: '/repo/b' });
        emit(4, {
            type: 'system_notice',
            text: 'Working directory changed to /repo/b (conversation context preserved).',
            prev_cwd: '/repo/a',
            cwd: '/repo/b',
        });

        expect(cwdBtn.textContent).toBe('/repo/b');
        expect(cwdChanges).toContain('/repo/b');
        const undoBtn = host.querySelector('.acp-banner-undo-btn');
        expect(undoBtn).not.toBeNull();
        undoBtn.click();
        expect(sent).toContainEqual({ op: 'set_cwd', cwd: '/repo/a' });
    });

    it('lists historical sessions, filters, resumes/forks, and replaces transcript on new history_epoch snapshot', () => {
        emit(1, {
            type: 'session_ready',
            agent_id: 'claude',
            agent_name: 'Claude Code',
            acp_session_id: 'hist-1',
            cwd: '/repo/a',
            capabilities: { load_session: true, list_sessions: true, fork_session: true },
        });
        emit(2, { type: 'agent_status', state: 'idle', cwd: '/repo/a' });

        const histBtn = host.querySelector('.acp-history-btn');
        histBtn.click();
        expect(host.querySelector('.acp-history-popover').hidden).toBe(false);
        expect(sent).toContainEqual({ op: 'list_sessions' });

        emit(0, {
            type: 'session_list_result',
            agent_id: 'claude',
            supports_list: true,
            supports_load: true,
            supports_fork: true,
            next_cursor: 'cur-2',
            sessions: [
                { session_id: 'hist-1', cwd: '/repo/a', title: 'Current chat', updated_at: '2026-12-12T08:00:00Z' },
                { session_id: 'hist-2', cwd: '/repo/b', title: 'Old refactor', updated_at: '2026-12-12T07:00:00Z' },
            ],
        });

        const rows = host.querySelectorAll('.acp-history-item');
        expect(rows).toHaveLength(2);
        expect(rows[0].classList.contains('is-current')).toBe(true);
        const row0ActBtns = rows[0].querySelectorAll('.acp-history-item-acts button');
        expect(row0ActBtns[0].disabled).toBe(true);
        expect(row0ActBtns[1].disabled).toBe(false);

        const moreBtn = host.querySelector('.acp-history-foot .acp-popover-btn');
        expect(moreBtn.hidden).toBe(false);
        moreBtn.click();
        expect(sent).toContainEqual({ op: 'list_sessions', cursor: 'cur-2' });

        const row1ActBtns = rows[1].querySelectorAll('.acp-history-item-acts button');
        row1ActBtns[1].click();
        expect(sent).toContainEqual({
            op: 'load_session',
            session_id: 'hist-2',
            cwd: '/repo/b',
            fork: true,
            title: 'Old refactor',
        });

        emit(0, {
            type: 'snapshot_begin',
            after_seq: 0,
            first_seq: 1,
            latest_seq: 2,
            history_epoch: 'ep-new-2',
            agent_id: 'claude',
            agent_name: 'Claude Code',
            acp_session_id: 'forked-hist-2',
            cwd: '/repo/b',
            state: 'idle',
        });
        emit(1, { type: 'user_message', turn_id: 'replay-1', text: 'Replayed question' });
        emit(2, { type: 'agent_message_chunk', turn_id: 'replay-1', text: 'Replayed answer' });
        emit(0, { type: 'snapshot_end', latest_seq: 2, history_epoch: 'ep-new-2', state: 'idle' });

        expect(view.cwd).toBe('/repo/b');
        expect(view.acpSessionId).toBe('forked-hist-2');
        expect(host.textContent).toContain('Replayed question');
        expect(host.textContent).toContain('Replayed answer');
    });

    it('renders active /goal block above composer, shows expand only when >3 lines, shows Edit/Clear by default, confirms Clear, and supports undo', () => {
        emit(1, { type: 'agent_status', state: 'idle', cwd: '/repo/a' });
        emit(2, {
            type: 'goal_update',
            goal: {
                objective: 'Line one of the goal\nLine two of the goal\nLine three\nLine four hidden when collapsed',
                status: 'active',
            },
        });

        const goalBar = host.querySelector('.acp-goal-bar');
        const composer = host.querySelector('.acp-composer');
        expect(goalBar.hidden).toBe(false);
        expect(goalBar.compareDocumentPosition(composer) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
        expect(goalBar.querySelector('.acp-goal-text.is-clamped')).not.toBeNull();
        expect(goalBar.querySelector('[data-goal-action="edit"]')).not.toBeNull();
        expect(goalBar.querySelector('[data-goal-action="clear"]')).not.toBeNull();
        expect(goalBar.querySelector('[data-goal-action="expand"]')).not.toBeNull();

        expect(goalBar.querySelector('.acp-goal-detail [data-goal-action="expand"]')).not.toBeNull();
        goalBar.querySelector('[data-goal-action="minimize"]').click();
        expect(goalBar.querySelector('.acp-goal-preview').textContent).toContain('Line four');
        expect(goalBar.querySelector('.acp-goal-detail')).toBeNull();
        goalBar.querySelector('[data-goal-action="restore"]').click();

        // Expand goal block
        goalBar.querySelector('[data-goal-action="expand"]').click();
        expect(goalBar.classList.contains('is-expanded')).toBe(true);
        expect(goalBar.querySelector('.acp-goal-text.is-expanded')).not.toBeNull();

        // Enter edit mode, modify, verify incoming wire events keep textarea alive, then send replacement
        goalBar.querySelector('[data-goal-action="edit"]').click();
        const editor = goalBar.querySelector('.acp-goal-editor');
        expect(editor).not.toBeNull();
        editor.value = 'Updated objective for release';
        editor.dispatchEvent(new Event('input'));
        emit(3, { type: 'agent_status', state: 'thinking', cwd: '/repo/a' });
        expect(goalBar.querySelector('.acp-goal-editor')).toBe(editor);
        expect(editor.value).toBe('Updated objective for release');
        goalBar.querySelector('.acp-goal-action-btn.is-primary').click();
        expect(sent).toContainEqual({ op: 'set_goal', goal: 'Updated objective for release' });
        expect(goalBar.classList.contains('is-expanded')).toBe(false);
        expect(goalBar.querySelector('.acp-goal-text').textContent).toBe('Updated objective for release');
        // <= 3 lines hides Expand/Collapse while keeping Edit/Clear visible
        expect(goalBar.querySelector('[data-goal-action="expand"]')).toBeNull();
        expect(goalBar.querySelector('[data-goal-action="collapse"]')).toBeNull();

        // Clear requires secondary confirmation, then supports undo
        goalBar.querySelector('[data-goal-action="clear"]').click();
        expect(sent.filter(c => c.op === 'set_goal' && c.action === 'clear')).toHaveLength(0);
        expect(goalBar.classList.contains('is-confirming-clear')).toBe(true);
        goalBar.querySelector('[data-goal-action="confirm-clear"]').click();
        expect(sent).toContainEqual({ op: 'set_goal', action: 'clear', goal: '' });
        expect(goalBar.classList.contains('is-undo')).toBe(true);
        goalBar.querySelector('.acp-goal-action-btn.is-primary').click(); // Undo
        expect(sent.at(-1)).toEqual({ op: 'set_goal', goal: 'Updated objective for release' });
    });

    it('folds interleaved thought and tool steps together while keeping assistant prose expanded', () => {
        emit(1, { type: 'agent_status', state: 'thinking', cwd: '/repo/a' });
        emit(2, { type: 'user_message', turn_id: 't-inter', text: 'Investigate build' });
        emit(3, { type: 'agent_thought_chunk', turn_id: 't-inter', text: 'Checking Cargo.toml first.' });
        emit(4, { type: 'tool_call', turn_id: 't-inter', tool_call_id: 'tc-1', title: 'Read Cargo.toml', kind: 'read', status: 'completed' });
        emit(5, { type: 'agent_thought_chunk', turn_id: 't-inter', text: 'Now running cargo test.' });
        emit(6, { type: 'tool_call', turn_id: 't-inter', tool_call_id: 'tc-2', title: 'Run cargo test', kind: 'execute', status: 'in_progress' });

        // Running turn with interleaved thought/tool folds into ONE tool_chain group (no standalone ungrouped thoughts)
        expect(host.querySelectorAll('.acp-fold-group.mode-tool_chain')).toHaveLength(1);
        expect(host.querySelectorAll('.acp-thought-card')).toHaveLength(0);

        // Add interim assistant prose + another tool + final assistant reply
        emit(7, { type: 'agent_message_chunk', turn_id: 't-inter', text: 'Found a warning, fixing it.' });
        emit(8, { type: 'tool_call', turn_id: 't-inter', tool_call_id: 'tc-3', title: 'Edit lib.rs', kind: 'edit', status: 'completed' });
        emit(9, { type: 'agent_message_chunk', turn_id: 't-inter', text: 'Build is now green.' });
        emit(10, { type: 'turn_done', turn_id: 't-inter', stop_reason: 'end_turn' });

        // Assistant prose stays expanded while thoughts/tools fold into turn_summary groups
        const assistantMsgs = [...host.querySelectorAll('.acp-msg-assistant')].map(n => n.textContent);
        expect(assistantMsgs).toHaveLength(2);
        expect(assistantMsgs[0]).toContain('Found a warning, fixing it.');
        expect(assistantMsgs[1]).toContain('Build is now green.');
        expect(host.querySelectorAll('.acp-fold-group.mode-turn_summary')).toHaveLength(2);
    });

    it('supports default Enter-to-send with Alt/Ctrl/Cmd+Enter newline, and switches live to Enter-for-newline mode', () => {
        emit(1, { type: 'agent_status', state: 'idle', cwd: '/repo/a' });
        const ta = host.querySelector('.acp-composer-input');

        expect(getAcpEnterMode()).toBe('send');

        // Default mode: Alt+Enter inserts newline without sending
        ta.value = 'Line 1';
        ta.selectionStart = ta.selectionEnd = 6;
        ta.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', altKey: true, bubbles: true, cancelable: true }));
        expect(ta.value).toBe('Line 1\n');
        expect(sent.filter(c => c.op === 'prompt')).toHaveLength(0);

        // Ctrl+Enter also inserts newline in default mode
        ta.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', ctrlKey: true, bubbles: true, cancelable: true }));
        expect(ta.value).toBe('Line 1\n\n');
        expect(sent.filter(c => c.op === 'prompt')).toHaveLength(0);

        // Plain Enter sends in default mode
        ta.value = 'Hello world';
        ta.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
        expect(sent.filter(c => c.op === 'prompt')).toHaveLength(1);
        expect(sent.find(c => c.op === 'prompt').text).toBe('Hello world');
        emit(2, { type: 'user_message', client_req_id: sent.at(-1).client_req_id, text: 'Hello world' });

        // Switch live to Enter-for-newline mode
        setAcpEnterMode('newline');
        expect(getAcpEnterMode()).toBe('newline');

        // Plain Enter does NOT send in newline mode
        ta.value = 'Multiline draft';
        ta.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
        expect(sent.filter(c => c.op === 'prompt')).toHaveLength(1);

        // Ctrl+Enter sends in newline mode
        ta.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', ctrlKey: true, bubbles: true, cancelable: true }));
        expect(sent.filter(c => c.op === 'prompt')).toHaveLength(2);
        expect(sent.filter(c => c.op === 'prompt')[1].text).toBe('Multiline draft');
        emit(3, { type: 'user_message', client_req_id: sent.at(-1).client_req_id, text: 'Multiline draft' });

        // Meta+Enter sends in newline mode
        ta.value = 'Cmd send';
        ta.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', metaKey: true, bubbles: true, cancelable: true }));
        expect(sent.filter(c => c.op === 'prompt')).toHaveLength(3);
    });

    it('highlights the active thinking level in footer and popover and optimistically updates on click', () => {
        emit(1, { type: 'agent_status', state: 'idle', cwd: '/repo/a' });
        emit(2, {
            type: 'config_update',
            config_options: [
                {
                    id: 'model',
                    category: 'model',
                    currentValue: 'gemini-4-neon',
                    options: [{ value: 'gemini-4-neon', name: 'Gemini 4 Neon' }],
                },
                {
                    id: 'thought_level',
                    name: 'Thinking',
                    category: 'thought_level',
                    currentValue: 'MEDIUM',
                    options: [
                        { value: 'low', name: 'Low' },
                        { value: 'medium', name: 'Medium' },
                        { value: 'high', name: 'High' },
                        { value: 'xhigh', name: 'Extra' },
                    ],
                },
            ],
        });

        const thoughtBadge = host.querySelector('.acp-model-ctx-thought');
        expect(thoughtBadge.hidden).toBe(false);
        expect(thoughtBadge.textContent).toBe('Medium');

        host.querySelector('.acp-model-ctx-btn').click();
        expect(host.querySelector('.acp-thinking-current').textContent).toBe('Medium');
        host.querySelector('.acp-submenu-wrap[data-submenu="thinking"] .acp-submenu-trigger').click();
        const activeOpt = host.querySelector('.acp-thought-option.active');
        expect(activeOpt).not.toBeNull();
        expect(activeOpt.dataset.thoughtValue).toBe('medium');
        expect(activeOpt.querySelector('.acp-menu-label').textContent).toBe('Medium');
        expect(activeOpt.querySelector('.acp-menu-check').textContent).toBe('✓');
        expect(activeOpt.getAttribute('aria-checked')).toBe('true');

        // Clicking High optimistically updates badge and sends set_config
        const highOpt = host.querySelector('.acp-thought-option[data-thought-value="high"]');
        highOpt.click();
        expect(sent).toContainEqual({ op: 'set_config', config_id: 'thought_level', value: 'high' });
        expect(host.querySelector('.acp-model-ctx-thought').textContent).toBe('High');
    });

    it('previews pending attachments locally before sending and opens sent attachments in Files', async () => {
        emit(1, { type: 'agent_status', state: 'idle', cwd: '/repo/a', capabilities: { attachments: true, queue: true } });

        // Local image + text file pending attachments — staged locally WITHOUT uploading until Send.
        const imgFile = new File(['fakepng'], 'shot.png', { type: 'image/png' });
        const txtFile = new File(['console.log("hello");\n'], 'demo.js', { type: 'text/javascript' });
        const uploadedCalls = [];
        let sawUploadBarDuringSend = false;
        view.uploadAttachment = async (f, opts = {}) => {
            uploadedCalls.push(f.name);
            const prog = opts.createProgress?.({ filename: f.name, totalBytes: f.size, onCancel: () => {} });
            prog?.update?.(50, '50%', { transferred: Math.floor(f.size / 2), total: f.size });
            const bar = host.querySelector('.acp-upload-bar');
            if (bar && !bar.hidden && bar.textContent.includes(f.name)) {
                sawUploadBarDuringSend = true;
            }
            prog?.done?.();
            return `/tmp/omtc/exampleuser/acp-${f.name}`;
        };
        await view._handlePickedFiles([imgFile, txtFile]);
        expect(uploadedCalls).toEqual([]);
        expect(host.querySelector('.acp-upload-bar').hidden).toBe(true);

        const openButtons = host.querySelectorAll('.acp-attach-open');
        expect(openButtons).toHaveLength(2);

        // Preview local image before sending
        openButtons[0].click();
        let modal = host.querySelector('.acp-attach-modal');
        expect(modal).not.toBeNull();
        expect(modal.querySelector('.acp-attach-modal-title').textContent).toBe('shot.png');
        expect(modal.querySelector('.acp-attach-modal-img')).not.toBeNull();

        // Escape closes modal
        document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
        expect(host.querySelector('.acp-attach-modal')).toBeNull();

        // Preview local text file before sending
        openButtons[1].click();
        await new Promise((r) => setTimeout(r, 20));
        modal = host.querySelector('.acp-attach-modal');
        expect(modal).not.toBeNull();
        expect(modal.querySelector('.acp-attach-modal-text').textContent).toContain('console.log("hello");');
        modal.querySelector('.acp-attach-modal-close').click();
        expect(host.querySelector('.acp-attach-modal')).toBeNull();

        // Sent message with uploaded paths from another device (no local copy) opens in Files on click
        emit(2, {
            type: 'user_message',
            turn_id: 't-att',
            text: 'Check these',
            attachments: [
                { kind: 'image', name: 'remote-shot.png', path: '/tmp/omtc/exampleuser/acp-remote-shot.png', mime_type: 'image/png' },
                { kind: 'file', name: 'remote-demo.js', path: '/tmp/omtc/exampleuser/acp-remote-demo.js', mime_type: 'text/javascript' },
                { kind: 'file', name: 'orphan.bin', mime_type: 'application/octet-stream' },
            ],
        });
        const sentBtns = host.querySelectorAll('.acp-user-attach-chip.is-clickable');
        expect(sentBtns).toHaveLength(2);
        sentBtns[0].click();
        sentBtns[1].click();
        expect(openedFiles.map(x => x.path)).toEqual([
            '/tmp/omtc/exampleuser/acp-remote-shot.png',
            '/tmp/omtc/exampleuser/acp-remote-demo.js',
        ]);

        // Attachment without local copy or remote path surfaces a clear error notice when clicked
        const unavailableBtn = host.querySelector('.acp-user-attach-chip.is-unavailable');
        expect(unavailableBtn).not.toBeNull();
        unavailableBtn.click();
        expect(host.textContent).toContain('orphan.bin');

        // Send locally attached files, verify deferred upload runs with composer upload progress block,
        // and verify post-send clicks prefer local preview first (with Files button available)
        view.textarea.value = 'Local sent';
        view._syncActionButton();
        await view._submitPrompt();
        expect(uploadedCalls).toEqual(['shot.png', 'demo.js']);
        expect(sawUploadBarDuringSend).toBe(true);
        expect(host.querySelector('.acp-upload-bar').hidden).toBe(true);
        emit(3, {
            type: 'user_message',
            turn_id: 't-att-local',
            text: 'Local sent',
            attachments: [
                { kind: 'image', name: 'shot.png', path: '/tmp/omtc/exampleuser/acp-shot.png', mime_type: 'image/png' },
            ],
        });
        const localSentBtn = host.querySelector('.acp-user-attach-chip[data-attach-path="/tmp/omtc/exampleuser/acp-shot.png"]');
        expect(localSentBtn).not.toBeNull();
        localSentBtn.click();
        modal = host.querySelector('.acp-attach-modal');
        expect(modal).not.toBeNull();
        expect(modal.querySelector('.acp-attach-modal-img')).not.toBeNull();
        // Open in Files button inside local preview modal still routes to Files
        modal.querySelector('.acp-attach-modal-actions .acp-popover-btn').click();
        expect(openedFiles.at(-1).path).toBe('/tmp/omtc/exampleuser/acp-shot.png');

        // Spoofed HTML file named .pdf must NOT open in an iframe
        const spoofPdf = new File(['<script>alert(1)</script>'], 'evil.pdf', { type: 'text/html' });
        await view._handlePickedFiles([spoofPdf]);
        const spoofBtn = Array.from(host.querySelectorAll('.acp-attach-open')).find(b => b.textContent.includes('evil.pdf'));
        expect(spoofBtn).not.toBeNull();
        spoofBtn.click();
        await new Promise((r) => setTimeout(r, 20));
        expect(host.querySelector('.acp-attach-modal-frame')).toBeNull();
        expect(host.querySelector('.acp-attach-modal-text').textContent).toContain('<script>');
        host.querySelector('.acp-attach-modal-close').click();
    });
});

describe('New ACP Session dialog historical resume picker', () => {
    it('loads sessions, selects cwd + resume/fork mode, and supports undo after clear', async () => {
        document.body.innerHTML = bodyHtml;
        const DevDialog = new Function(`return class DevDialog {
            ${extractMethod(dialogSource, '    _resetNsAcpResume(')}
            ${extractMethod(dialogSource, '    _ensureNsAcpResumeState(')}
            ${extractMethod(dialogSource, '    _bindNsAcpResumeKeys(')}
            ${extractMethod(dialogSource, '    _filteredNsAcpResumeItems(')}
            ${extractMethod(dialogSource, '    _toggleNsAcpResumePicker(')}
            ${extractMethod(dialogSource, '    async _loadNsAcpResumeSessions(')}
            ${extractMethod(dialogSource, '    _selectNsAcpResumeItem(')}
            ${extractMethod(dialogSource, '    _formatNsAcpResumeTime(')}
            ${extractMethod(dialogSource, '    _sanitizeHistoricalSessionTitle(')}
            ${extractMethod(dialogSource, '    _renderNsAcpResumeUi(')}
        };`)();

        const app = new DevDialog();
        const calls = [];
        app.t = (k) => k;
        app._selectedNewSessionDeviceId = () => 'dev-1';
        app._updateAutoAcpSessionName = () => {};
        app._listDeviceAcpSessions = async (devId, agentId, opts) => {
            calls.push({ devId, agentId, opts });
            return {
                agent_id: agentId,
                supports_list: true,
                supports_load: true,
                supports_fork: true,
                next_cursor: opts?.cursor ? null : 'cur-next',
                sessions: opts?.cursor
                    ? [{ session_id: 's-2', cwd: '/proj/two', title: 'Second task', updated_at: '2026-12-12T06:00:00Z' }]
                    : [{ session_id: 's-1', cwd: '/proj/one', title: 'First task', updated_at: '2026-12-12T08:00:00Z' }],
            };
        };

        const agentSel = document.getElementById('newAcpAgentSelect');
        const opt = document.createElement('option');
        opt.value = 'claude';
        opt.textContent = 'Claude Code';
        agentSel.appendChild(opt);
        agentSel.value = 'claude';

        app._resetNsAcpResume();
        app._toggleNsAcpResumePicker();
        await Promise.resolve();
        await Promise.resolve();

        expect(calls[0]).toEqual({ devId: 'dev-1', agentId: 'claude', opts: { cursor: '' } });
        expect(document.getElementById('newAcpResumePicker').hidden).toBe(false);
        expect(document.querySelectorAll('#newAcpResumeList .ns-acp-resume-item')).toHaveLength(1);

        await app._loadNsAcpResumeSessions({ append: true });
        expect(document.querySelectorAll('#newAcpResumeList .ns-acp-resume-item')).toHaveLength(2);

        app._selectNsAcpResumeItem(app._nsAcpResume.items[1]);
        expect(document.getElementById('newAcpCwd').value).toBe('/proj/two');
        // Picker stays open with selected item visible in list: no duplicate summary box above list,
        // only the selected item is highlighted, and the resume/fork toggle renders inline on that item.
        expect(document.getElementById('newAcpResumeSelected').hidden).toBe(true);
        expect(document.querySelectorAll('#newAcpResumeList .ns-acp-resume-item.is-selected')).toHaveLength(1);
        expect(document.querySelectorAll('#newAcpResumeList .ns-acp-resume-item.is-focused')).toHaveLength(0);
        expect(document.querySelector('#newAcpResumeList .ns-acp-resume-item.is-selected .ns-acp-resume-item-mode-btn')).not.toBeNull();
        expect(app._nsAcpResume.selected.session_id).toBe('s-2');

        // Collapsing the list reveals the compact selected summary card.
        app._toggleNsAcpResumePicker();
        expect(document.getElementById('newAcpResumeSelected').hidden).toBe(false);
        expect(document.getElementById('newAcpResumeSelectedTitle').textContent).toBe('Second task');
    });
});
