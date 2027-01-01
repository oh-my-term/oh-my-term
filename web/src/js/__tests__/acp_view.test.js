// @vitest-environment jsdom
import { describe, it, expect, vi, beforeEach } from 'vitest';
import { resolveFilesPath } from '../terminal_path_links.js';
import { fragmentClass, readSource } from './helpers/source.js';
import {
    AcpSessionView,
    computeUnifiedDiff,
    extractAcpPathsFromText,
    extractAcpPointContext,
    extractAcpSelectionContext,
    formatAcpClockTime,
    formatAcpDuration,
    isSafeExternalUrl,
    parseSafeFileUrl,
    renderSafeMarkdown,
} from '../acp_view.js';

describe('ACP safe markdown & diff utilities', () => {
    it('opens Markdown files using the originating live ACP cwd and keeps line ranges', () => {
        const app = new (fragmentClass(readSource('js/terminal.js')))();
        app.sessions = [{id: 's', cwd: '/stale'}];
        app.terminals = {s: {acpView: {cwd: '/project'}}};
        const saved = window.__omtTerminalPathLinks;
        const navigateTerminalPath = vi.fn();
        window.__omtTerminalPathLinks = {resolveFilesPath, navigateTerminalPath};
        try {
            const frag = renderSafeMarkdown('[方案](./worktrees/app/12@展示%20诊断/feature.md#L5-L9) [文件](docs/test.rs:42) [远程](//host/file.md) [隐藏](javascript%3Aalert.md)', {
                openFilePath: (...args) => app._openAcpFileLink('s', ...args),
            });
            const links = frag.querySelectorAll('.acp-file-link');
            expect(links.length).toBe(2);
            expect(links[0].textContent).toBe('方案');
            links[0].click();
            expect(navigateTerminalPath).toHaveBeenCalledWith(app, '/project/worktrees/app/12@展示 诊断/feature.md', 's', {line: 5, endLine: 9});
            expect(links[1].dataset.fileLine).toBe('42');
        } finally { window.__omtTerminalPathLinks = saved; }
    });

    it('unwraps bracketed destinations and padding while preserving code and rejecting unsafe URLs', () => {
        const openFilePath = vi.fn();
        const frag = renderSafeMarkdown([
            '- [Excel](</reports/a.xlsx>)',
            '- [CSV](  < /reports/样本 (1).csv >  )',
            '- [doc](　./docs/path.md#L3　)',
            '- [site]( <https://example.org/a(b)> )',
            '- [bad](<javascript:alert(1)>) [host](<//host/a.csv>) [bad2](<data:text/html,bad>)',
            '- \x60[raw](</x.csv>)\x60',
        ].join('\n'), { openFilePath });
        expect(frag.querySelectorAll('a')).toHaveLength(4);
        const files = [...frag.querySelectorAll('.acp-file-link')];
        expect(files.map(a => a.dataset.filePath)).toEqual(['/reports/a.xlsx', '/reports/样本 (1).csv', './docs/path.md']);
        files[1].click();
        expect(openFilePath).toHaveBeenCalledWith('/reports/样本 (1).csv', null, null);
        expect(files[2].dataset.fileLine).toBe('3');
        expect(frag.querySelector('code').textContent).toContain('[raw](</x.csv>)');
    });

    it('blocks unsafe URL schemes and strips XSS payloads to literal text', () => {
        expect(isSafeExternalUrl('https://example.com/docs')).toBe(true);
        expect(isSafeExternalUrl('http://localhost:8080')).toBe(true);
        expect(isSafeExternalUrl('javascript:alert(1)')).toBe(false);
        expect(isSafeExternalUrl('data:text/html,<script>alert(1)</script>')).toBe(false);

        const host = document.createElement('div');
        const md = [
            '# Title <script>alert(1)</script>',
            '',
            'Try [bad](javascript:alert(1)) and [good](https://example.com) with **bold** and `code`.',
            '',
            '```rs',
            'fn main() { println!("hi"); }',
            '```',
        ].join('\n');
        host.appendChild(renderSafeMarkdown(md));
        expect(host.querySelector('script')).toBeNull();
        expect(host.querySelectorAll('a')).toHaveLength(1);
        expect(host.querySelector('a').getAttribute('href')).toBe('https://example.com');
        expect(host.querySelector('.acp-code-lang').textContent).toBe('rs');
        expect(host.querySelector('.acp-code-block code').textContent).toContain('println!');
        expect(host.textContent).toContain('<script>alert(1)</script>');
    });

    it('computes unified diff for new files and modified files with collapsed context', () => {
        const created = computeUnifiedDiff(null, 'line1\nline2\n');
        expect(created.isNewFile).toBe(true);
        expect(created.added).toBe(2);
        expect(created.removed).toBe(0);

        const oldLines = Array.from({ length: 20 }, (_, i) => `row-${i + 1}`);
        const newLines = [...oldLines];
        newLines[10] = 'row-11-updated';
        const edited = computeUnifiedDiff(oldLines.join('\n'), newLines.join('\n'), 2);
        expect(edited.isNewFile).toBe(false);
        expect(edited.added).toBe(1);
        expect(edited.removed).toBe(1);
        expect(edited.lines.some(l => l.type === 'skip')).toBe(true);
        expect(edited.lines.some(l => l.type === 'del' && l.text === 'row-11')).toBe(true);
        expect(edited.lines.some(l => l.type === 'add' && l.text === 'row-11-updated')).toBe(true);
    });
});

describe('AcpSessionView interactive lifecycle', () => {
    let host;
    let sent;
    let view;

    beforeEach(() => {
        host = document.createElement('div');
        document.body.appendChild(host);
        sent = [];
        view = new AcpSessionView(host, {
            sessionId: 'dev1~acp-1',
            session: { agent_id: 'antigravity', agent_name: 'Antigravity', cwd: '/repo' },
            sendCommand: (cmd) => { sent.push(cmd); return true; },
        });
    });

    const emit = (seq, event) => {
        view.handleWireEvent({ v: 1, seq, ts: 1700000000000 + seq, event });
        view.render();
    };

    it('keeps the draft while a provider restart blocks sending', () => {
        view.textarea.value = 'draft';
        emit(1, { type: 'agent_status', state: 'resuming', reason: 'provider_switch' });
        expect(view.statusPill.textContent).toBe('Switching provider…');
        expect(view.actionBtn.disabled).toBe(true);
        emit(2, { type: 'agent_status', state: 'idle' });
        expect(view.textarea.value).toBe('draft');
        expect(view.actionBtn.disabled).toBe(false);
        emit(3, { type: 'agent_status', state: 'resuming' });
        expect(view.statusPill.textContent).toBe('Resuming…');
    });

    it('keeps Send disabled and unchanged from clicking + until the new conversation is ready', () => {
        view.textarea.value = 'draft';
        emit(1, {type:'session_ready', capabilities:{new_session:true}});
        emit(2, {type:'agent_status',state:'idle'});
        const label = view.actionBtn.textContent;
        view.newSessionBtn.click();
        expect(view.actionBtn.disabled).toBe(true);
        expect(view._submitPrompt()).toBe(false);
        emit(3, {type:'agent_status',state:'resuming',reason:'new_session'});
        expect(view.actionBtn.disabled).toBe(true);
        expect(view.actionBtn.textContent).toBe(label);
        emit(4, {type:'agent_status',state:'idle'});
        expect(view.actionBtn.disabled).toBe(false);
        expect(view.textarea.value).toBe('draft');
    });

    it('shows Claude versions without replacing the model selection alias', () => {
        view.agentId = view.session.agent_id = 'claude';
        emit(1, {type:'session_ready',models:{currentModelId:'default',availableModels:[
            {modelId:'default',name:'Default (recommended)',description:'Opus 4.6 · Most capable'},
            {modelId:'sonnet',name:'Sonnet',description:'Sonnet 4.5 · Best for everyday tasks'}
        ]}});
        expect(view.modelNameEl.textContent).toBe('Opus 4.6 · Default');
        expect(view._getModelSummary().options[1].name).toBe('Sonnet 4.5');
        emit(2, {type:'response_model', model_id:'claude-opus-5-5'});
        expect(view._getModelSummary().id).toBe('default');
        expect(view.modelNameEl.textContent).toBe('Opus 5.5 · Default');
        expect(view.modelCtxBtn.title).toContain('claude-opus-5-5');
        emit(3, {type:'model_update',model_id:'sonnet'});
        expect(view.modelNameEl.textContent).toBe('Sonnet 4.5');
        expect(view.modelCtxBtn.title).not.toContain('claude-opus');
    });

    it('replaces internal omt-proxy / omt_proxy prefixes with active provider display name across Pi, Codex, and other agents', () => {
        // Pi reports "omt-proxy/gpt-6.3-astra" as both modelId and name.
        view.agentId = view.session.agent_id = 'pi';
        emit(1, {
            type: 'snapshot_begin',
            provider_id: 'p-pirten',
            available_providers: [{ id: 'p-pirten', name: 'pirten', default_model: 'gpt-6.3-astra' }],
        });
        emit(2, {
            type: 'session_ready',
            models: {
                currentModelId: 'omt-proxy/gpt-6.3-astra',
                availableModels: [
                    { modelId: 'omt-proxy/gpt-6.3-astra', name: 'omt-proxy/gpt-6.3-astra' },
                    { modelId: 'omt-proxy/gpt-6.3-mini', name: 'omt-proxy / gpt-6.3-mini' },
                ],
            },
        });
        expect(view.providerBadge.textContent).toBe('pirten');
        expect(view._getModelSummary().id).toBe('omt-proxy/gpt-6.3-astra');
        expect(view._getModelSummary().name).toBe('pirten / gpt-6.3-astra');
        expect(view.modelNameEl.textContent).toBe('pirten / gpt-6.3-astra');
        expect(view._getModelSummary().options[1]).toEqual({
            id: 'omt-proxy/gpt-6.3-mini',
            name: 'pirten / gpt-6.3-mini',
        });

        // Codex uses `omt_proxy` as its internal provider key.
        view.agentId = view.session.agent_id = 'codex';
        emit(3, {
            type: 'models_update',
            models: {
                currentModelId: 'omt_proxy/o4-mini',
                availableModels: [{ modelId: 'omt_proxy/o4-mini', name: 'omt_proxy/o4-mini' }],
            },
        });
        expect(view._getModelSummary().id).toBe('omt_proxy/o4-mini');
        expect(view._getModelSummary().name).toBe('pirten / o4-mini');
        expect(view.modelNameEl.textContent).toBe('pirten / o4-mini');
    });

    it('only starts new conversations on a compatible, idle holder and guides the user when blocked', () => {
        view.render();
        const button = view.newSessionBtn;
        expect(button.hidden).toBe(true);
        emit(1, { type: 'session_ready', capabilities: { new_session: true } });
        expect(button.hidden).toBe(false);
        expect(view.newSessionWrap.nextElementSibling).toBe(view.historyWrap);
        expect(button.getAttribute('aria-label')).toBe('New agent conversation');
        emit(2, { type: 'agent_status', state: 'thinking' });
        expect(button.getAttribute('aria-disabled')).toBe('true');
        expect(button.classList.contains('is-blocked')).toBe(true);
        button.click();
        expect(sent).toEqual([]);
        expect(view.newSessionPopover.hidden).toBe(false);
        expect(view.newSessionPopover.textContent).toContain('current turn');
        // Clicking the guided Stop CTA cancels the running turn.
        view.newSessionPopover.querySelector('.acp-new-session-pop-cta').click();
        expect(sent).toEqual([{ op: 'cancel' }]);
        expect(view.newSessionPopover.hidden).toBe(true);

        // When blocked by active background tasks, clicking + explains why and offers one-click jump to tasks panel.
        emit(3, { type: 'agent_status', state: 'idle' });
        view.handleWireEvent({ seq: 0, ts: Date.now(), event: {
            type: 'background_tasks', session_id: view.acpSessionId,
            tasks: [{ id: 'bg1', state: 'started', can_stop: true }],
        } });
        view.render();
        const openTasks = vi.spyOn(view, '_openTasks').mockImplementation(() => {});
        button.click();
        expect(view.newSessionPopover.hidden).toBe(false);
        expect(view.newSessionPopover.textContent).toContain('1 background task');
        view.newSessionPopover.querySelector('.acp-new-session-pop-cta').click();
        expect(openTasks).toHaveBeenCalledWith(true);
        openTasks.mockRestore();
    });

    it.each([['', 'proxy'], ['proxy', '']])('offers a fresh Codex session for %s -> %s without stopping the original', async (from, to) => {
        const app = new (fragmentClass(readSource('js/dialog.js')))();
        app.t = k => k;
        app.showConfirm = vi.fn().mockResolvedValueOnce(false).mockResolvedValueOnce(true).mockResolvedValueOnce('alternative');
        app.openNewSessionDialog = vi.fn();
        view.agentId = 'codex';
        view.session.device_id = 'dev1';
        view.providerId = from;
        view.openCodexHandoff = app._openCodexHandoff.bind(app);
        view.items.push({ kind: 'user', text: 'earlier' }, { kind: 'user', text: 'question' },
            { kind: 'tool', text: 'private' }, { kind: 'assistant', text: 'reply' });
        view.setAvailableProviders([{ id: 'proxy', name: 'Proxy' }, { id: 'other', name: 'Other' }]);
        view.render();
        const select = async () => {
            view.modelCtxBtn.click();
            view.providerOptions.querySelector('[data-provider-id="' + to + '"]').click();
            await Promise.resolve();
        };
        await select();
        expect(app.openNewSessionDialog).not.toHaveBeenCalled();
        await select();
        expect(app.openNewSessionDialog).toHaveBeenCalledWith('dev1', {
            agentId: 'codex', handoff: { providerId: to, cwd: '/repo', prompt: '' },
        });
        await select();
        expect(app.openNewSessionDialog.mock.calls[1][1].handoff.prompt).toBe('codex_handoff_user：question\n\nCodex：reply');
        // When the source Codex session has an active acpSessionId, handoff pre-wires forkSource
        // so the new session forks with full context + fork_parent history instead of starting blank.
        app.showConfirm.mockResolvedValueOnce(true);
        view.acpSessionId = 'codex-thread-99';
        view.session.name = 'Main Codex Task';
        await select();
        expect(app.openNewSessionDialog).toHaveBeenLastCalledWith('dev1', {
            agentId: 'codex',
            handoff: {
                providerId: to,
                cwd: '/repo',
                prompt: '',
                forkSource: { session_id: 'codex-thread-99', title: 'Main Codex Task', cwd: '/repo' },
            },
        });
        view.acpSessionId = '';
        expect(sent.some(cmd => cmd.op === 'set_provider')).toBe(false);
        if (from) {
            view.modelCtxBtn.click();
            view.providerOptions.querySelector('[data-provider-id="other"]').click();
            expect(sent).toContainEqual({ op: 'set_provider', provider_id: 'other' });
        }
    });

    it.each(['turn_done', 'turn_error'])('shows one failed agy turn on %s', type => {
        const message = '⚠ agent executor error: generating and executing: Error 400, Message: upstream_error, Status: INVALID_ARGUMENT, Details: []';
        emit(1, { type: 'user_message', text: 'Continue', turn_id: 't' });
        emit(2, { type: 'tool_call', tool_call_id: 'tool', status: 'completed', turn_id: 't' });
        emit(3, { type: 'agent_message_chunk', text: '\n' + message + '\n', turn_id: 't' });
        emit(4, { type, turn_id: 't', stop_reason: 'end_turn', message, duration_ms: 95000 });
        expect(host.querySelector('.acp-fold-status.failed')).toBeTruthy();
        expect(host.querySelector('.acp-system-banner.level-error')?.textContent).toContain('upstream_error');
        expect(host.textContent.split('upstream_error')).toHaveLength(2);
    });

    it('explains remote MCP waits only when OpenCode opens a conversation', () => {
        view.agentId = 'opencode';
        view.agentState = 'starting';
        view.startupPhase = 'initializing';
        view._renderEmptyState();
        expect(host.textContent).not.toContain('npx');
        view.startupPhase = 'opening_session';
        view._renderEmptyState();
        expect(host.querySelector('.acp-startup-tip').textContent).toContain('opencode mcp list');
        expect(host.textContent).not.toContain('npx');
    });

    it.each([[320, true], [1200, false]])('offers one explicit repair for a failed npx startup at %ipx', async (width, light) => {
        host.style.width = width + 'px';
        host.classList.toggle('theme-light', light);
        view.session.agent_id = 'claude';
        let finish;
        view.repairAdapter = vi.fn(() => new Promise(resolve => { finish = resolve; }));
        emit(1, { type: 'turn_error', dependency_issue: 'npx_incomplete', message: 'ACP initialization failed' });
        emit(2, { type: 'agent_status', state: 'exited', exit_code: -1 });
        expect(view.repairAdapter).not.toHaveBeenCalled();
        expect(host.textContent).toContain('npx cache is missing');
        const button = host.querySelector('.acp-dependency button');
        button.click();
        button.click();
        view.render();
        expect(view.repairAdapter).toHaveBeenCalledTimes(1);
        expect(host.querySelector('.acp-dependency button')).toBeNull();
        finish('repaired');
        await vi.waitFor(() => expect(host.textContent).toContain('Adapter repaired'));
        expect(sent).toEqual([]);
    });

    it('handles the old initialize error, retries failure and leaves other errors alone', async () => {
        view.session.agent_id = 'claude';
        view.repairAdapter = vi.fn().mockRejectedValueOnce(new Error('private diagnostic'));
        emit(1, { type: 'turn_error', message: 'other error' });
        emit(2, { type: 'turn_error', dependency_issue: 'other', message: 'native failure' });
        expect(host.querySelector('.acp-dependency button')).toBeNull();
        emit(3, { type: 'turn_error', message: "ACP 'initialize' error: ACP agent stdout closed (category: missing_optional_dependency)" });
        host.querySelector('.acp-dependency button').click();
        await vi.waitFor(() => expect(host.textContent).toContain('Could not confirm'));
        expect(host.textContent).not.toContain('private diagnostic');
        expect(host.querySelectorAll('.acp-dependency button')).toHaveLength(1);
    });

    it('switches only one message between source and preview, including during streaming', () => {
        const text = '**message**\n\n[report]( </docs/a.xlsx> )';
        emit(1, { type: 'user_message', text: '**question**', turn_id: 't' });
        emit(2, { type: 'agent_message_chunk', text, turn_id: 't' });
        const toggle = () => host.querySelector('.acp-assistant-card .acp-toggle-markdown');
        const body = () => host.querySelector('.acp-assistant-body');
        expect(toggle().nextElementSibling.dataset.copyMode).toBe('rich');
        expect(body().querySelector('strong')).toBeTruthy();
        toggle().click();
        expect(body().textContent).toBe(text);
        expect(body().querySelector('a')).toBeNull();
        emit(3, { type: 'agent_message_chunk', text: ' more', turn_id: 't' });
        expect(body().textContent).toBe(text + ' more');
        host.querySelector('.acp-user-bubble .acp-toggle-markdown').click();
        expect(host.querySelector('.acp-user-bubble strong').textContent).toBe('question');
        expect(body().querySelector('a')).toBeNull();
        toggle().click();
        expect(body().querySelector('a').dataset.filePath).toBe('/docs/a.xlsx');
    });

    it('offers a fixed Pi upgrade on the original device for a known supported range', async () => {
        view.session.agent_id = 'pi';
        const app = new (fragmentClass(readSource('js/dialog.js')))();
        app.t = k => k;
        app._readAcpInstallNpmMirrorPref = () => false;
        app._launchAcpHelperTerminal = vi.fn();
        view.installAdapter = opts => app._launchAcpAdapterInstallerFromSession({ ...opts, deviceId: 'dev1', agentId: 'pi' });
        emit(1, { type: 'turn_error', dependency_issue: 'pi_version', message: 'Pi 0.84.2 is incompatible with openma-pi-acp (requires >=1.3.0 <2)' });
        expect(host.textContent).toContain('Pi 0.84.2');
        expect(app._launchAcpHelperTerminal).not.toHaveBeenCalled();
        host.querySelector('.acp-dependency button').click();
        expect(app._launchAcpHelperTerminal).toHaveBeenCalledWith(expect.objectContaining({
            deviceId: 'dev1', trackInstall: true, rawCmd: expect.stringContaining('@earendil-works/pi-coding-agent@1 @openma/pi-acp'),
        }));
    });

    it('explains an unavailable adapter version without blaming authentication', () => {
        view.session.agent_id = 'codex';
        view.installAdapter = vi.fn();
        emit(1, { type: 'turn_error', dependency_issue: 'npx_version_unavailable', message: 'ACP agent stdout closed' });
        expect(host.textContent).toContain('npm could not find the required adapter version');
        expect(host.querySelectorAll('.acp-dependency button')).toHaveLength(2);
    });

    it('offers global install and mirror picker on npx initialize timeout for npx adapters only', () => {
        view.session.agent_id = 'codex';
        view.installAdapter = vi.fn();
        emit(1, { type: 'turn_error', dependency_issue: 'npx_timeout', message: "ACP request 'initialize' timed out" });
        expect(host.textContent).toContain('timed out while downloading or upgrading npm dependencies');
        const buttons = host.querySelectorAll('.acp-dependency .acp-dependency-actions button');
        expect(buttons).toHaveLength(2);
        buttons[0].click();
        expect(view.installAdapter).toHaveBeenNthCalledWith(1, { useMirror: false, registry: '' });
        // Clicking the mirror button opens the inline mirror picker with built-in chips + custom URL input
        buttons[1].click();
        const picker = host.querySelector('.acp-dependency .omt-npm-mirror-picker');
        expect(picker).toBeTruthy();
        const tencentChip = [...picker.querySelectorAll('.acp-install-mirror-chip')]
            .find(b => b.dataset.mirrorUrl === 'https://mirrors.cloud.tencent.com/npm/');
        expect(tencentChip).toBeTruthy();
        tencentChip.click();
        picker.querySelector('.acp-restart-btn.primary').click();
        expect(view.installAdapter).toHaveBeenNthCalledWith(2, {
            useMirror: true,
            registry: 'https://mirrors.cloud.tencent.com/npm',
        });

        // Legacy timeout on non-npx native agents should NOT render npx guidance.
        view.session.agent_id = 'qoder';
        emit(2, { type: 'turn_error', message: "ACP request 'initialize' timed out" });
        expect(host.querySelectorAll('.acp-dependency')).toHaveLength(1);
    });

    it('tracks device installs without resending a start after disconnection and supports cancellation', async () => {
        vi.useFakeTimers();
        try {
            const app = new (fragmentClass(readSource('js/dialog.js')))();
            app.t = k => k;
            app._deviceViewerTarget = () => ({ deviceId: 'device', profileId: 'profile' });
            const actions = [];
            let cancelled = false;
            app._requestDeviceCatalog = async (_, { request }) => {
                actions.push(request.action);
                if (request.action === 'start') throw new Error('lost acknowledgement');
                if (request.action === 'cancel') cancelled = true;
                return { agent_resources: { id: request.job_id, state: cancelled ? 'cancelled' : 'running', log: ['npm http fetch'] } };
            };
            const options = { host, deviceId: 'device', agentId: 'pi', agentName: 'Pi' };
            const first = app._installOnDevice(options);
            await app._installOnDevice(options);
            await vi.advanceTimersByTimeAsync(3500);
            expect(host.querySelector('.acp-runtime-install pre').textContent).toContain('npm http fetch');
            host.querySelector('.acp-runtime-install button').click();
            await vi.advanceTimersByTimeAsync(1500);
            await first;
            expect(actions).toEqual(['start', 'status', 'cancel', 'status']);
            expect(host.querySelector('.acp-runtime-install').textContent).toContain('acp_install_bar_cancelled');
        } finally { vi.useRealTimers(); }
    });

    it('transforms adapter upgrade banner to completed state and forwards custom registry', async () => {
        const app = new (fragmentClass(readSource('js/dialog.js')))();
        app.t = (k) => k;
        app._deviceViewerTarget = () => ({ deviceId: 'dev1', profileId: 'p1', wireDeviceId: 'dev1' });
        const requests = [];
        const states = [];
        app._requestDeviceCatalog = async (_, payload) => {
            if (!payload) return {};
            requests.push(payload.request);
            return {
                agent_resources: {
                    id: payload.request.job_id,
                    state: 'succeeded',
                    log: ['Installing @agentclientprotocol/claude-agent-acp (registry: https://mirrors.cloud.tencent.com/npm)', 'Verified: @agentclientprotocol/claude-agent-acp@0.120.1'],
                },
            };
        };
        await app._installOnDevice({
            host,
            deviceId: 'dev1',
            agentId: 'claude',
            agentName: 'Claude Code',
            adapter: true,
            mirror: true,
            registry: 'https://mirrors.cloud.tencent.com/npm/',
            mode: 'adapter_upgrade',
            onStateChange: (s) => states.push(s),
        });
        expect(requests[0]).toMatchObject({
            kind: 'runtime',
            action: 'start',
            agent: 'claude',
            adapter: true,
            mirror: true,
            registry: 'https://mirrors.cloud.tencent.com/npm',
        });
        expect(states).toEqual(['running', 'succeeded']);
        const panel = host.querySelector('.acp-runtime-install');
        expect(panel.classList.contains('is-succeeded')).toBe(true);
        expect(panel.textContent).toContain('acp_adapter_upgrade_succeeded');
        expect(panel.querySelector('.acp-restart-btn.primary')?.textContent).toBe('acp_adapter_upgrade_continue');
        expect(panel.querySelector('pre')?.textContent).toContain('Verified: @agentclientprotocol/claude-agent-acp@0.120.1');
        // Clicking Continue dismisses the completed banner
        panel.querySelector('.acp-restart-btn.primary').click();
        expect(host.querySelector('.acp-runtime-install')).toBeNull();
    });

    it('blocks built-in Claude adapter upgrade when target device omtc is older than 5.13.2', async () => {
        const app = new (fragmentClass(readSource('js/dialog.js')))();
        app.t = (k, vars) => (vars?.version ? `${k}:${vars.version}` : k);
        app.allDevices = [{ id: 'dev-old', client_version: '5.12.1' }];
        app._deviceViewerTarget = () => ({ deviceId: 'dev-old', profileId: 'p1', wireDeviceId: 'dev-old' });
        app._requestDeviceCatalog = vi.fn();
        app.showToast = vi.fn();
        await app._installOnDevice({
            host,
            deviceId: 'dev-old',
            agentId: 'claude',
            agentName: 'Claude Code',
            adapter: true,
        });
        expect(app._requestDeviceCatalog).not.toHaveBeenCalled();
        expect(app.showToast).toHaveBeenCalledWith('acp_legacy_adapter_omtc_upgrade_required:5.12.1', 'error');
        expect(app._omtcSupportsModernClaudeAdapter('dev-old')).toBe(false);
        app.allDevices = [{ id: 'dev-new', client_version: '5.13.2-beta.4' }];
        expect(app._omtcSupportsModernClaudeAdapter('dev-new')).toBe(true);
    });

    it('keeps Antigravity controls stable, opens and copies only the complete URL, and reports verification errors', () => {
        view.session.agent_id = view.agentId = 'antigravity';
        view.acpSessionId = '';
        view.sendCommand = vi.fn(() => true);
        view.openExternalUrl = vi.fn();
        view.copyText = vi.fn(() => true);
        emit(1, { type: 'turn_error', auth_issue: 'agent_login', inline_login: true });
        host.querySelector('.acp-auth-guidance button').click();
        const panel = view.loginPanel;
        const login = (state, text) => emit(0, { type: 'agent_login', state, text });
        const url = 'https://example.org/login?state=' + 'a'.repeat(1500);
        const input = panel.querySelector('input');
        const submit = input.nextElementSibling;
        expect(input.disabled).toBe(true);
        login('output', 'Open this link:\n' + url.slice(0, 120));
        expect(panel.querySelector('a')).toBeNull();
        login('output', url.slice(120) + '\nThen paste the authorization code');
        expect(panel.textContent).not.toContain('state=');
        panel.querySelector('a').click();
        panel.querySelector('.acp-copy-btn').click();
        expect(view.openExternalUrl).toHaveBeenCalledWith(url);
        expect(view.copyText).toHaveBeenCalledWith(url);
        input.value = ' test-code ';
        input.dispatchEvent(new Event('input'));
        submit.click();
        submit.click();
        login('output', 'Checking…');
        expect(view.sendCommand).toHaveBeenCalledTimes(2);
        expect(view.sendCommand).toHaveBeenLastCalledWith({ op: 'agent_login', action: 'reply', reply: 'test-code' });
        expect(input.disabled && submit.disabled).toBe(true);
        expect(panel.textContent).toContain('Verifying');
        expect(panel.querySelector('a')).toBeNull();
        login('output', 'token exchange failed: oauth2: "invalid_grant" "Malformed auth code." test-code');
        login('failed');
        expect(panel.textContent).toContain('code format');
        expect(panel.textContent).not.toContain('test-code');
        expect(view._loginOutput).toBe('');
        panel.querySelector('button').click();
        expect(view.sendCommand).toHaveBeenCalledTimes(3);
        expect(panel.querySelector('input').disabled).toBe(true);
        login('cancelled');
    });

    it.each(['codex', 'claude', 'antigravity', 'qoder'])('signs in to %s inside ACP without replaying private output', agent => {
        view.session.agent_id = view.agentId = agent;
        view.acpSessionId = '';
        view.sendCommand = vi.fn(() => true);
        emit(1, { type: 'turn_error', auth_issue: agent === 'qoder' ? 'qoder_login_with_provider' : 'agent_login', inline_login: true });
        if (agent === 'qoder') expect(host.textContent).toContain('even when using a custom provider');
        const btn = host.querySelector('.acp-auth-guidance button');
        btn.click();
        btn.click();
        expect(view.sendCommand).toHaveBeenCalledTimes(1);
        expect(view.sendCommand).toHaveBeenCalledWith({ op: 'agent_login', action: 'start' });
        const output = { type: 'agent_login', state: 'output', text: 'https://example.org/verify abc123' };
        view._applyWireEvent({ seq: 0, event: output }, true);
        expect(host.textContent).not.toContain('abc123');
        emit(0, output);
        expect(view.loginPanel.querySelector('a').href).toBe('https://example.org/verify');
        expect(view.loginPanel.textContent).not.toContain('https://');
        expect(view.loginPanel.querySelector('.acp-copy-btn')).not.toBeNull();
        expect(Boolean(view.loginPanel.querySelector('input'))).toBe(!['codex', 'qoder'].includes(agent));
        emit(0, { type: 'agent_login', state: 'restarting' });
        emit(2, { type: 'session_ready', acp_session_id: 'ok' });
        expect(view.loginPanel.hidden).toBe(true);
        expect(host.textContent).not.toContain('abc123');
    });

    it('reopens Claude after an external login only on explicit retry', () => {
        view.session.agent_id = view.agentId = 'claude';
        view.sendCommand = vi.fn(() => true);
        emit(1, {type:'turn_error',auth_issue:'agent_login',inline_login:true,login_resume:true});
        view.render();
        const retry = host.querySelector('.acp-auth-guidance button:not(.primary)');
        expect(view.sendCommand).not.toHaveBeenCalled();
        retry.click();
        expect(view.sendCommand).toHaveBeenCalledWith({op:'agent_login',action:'retry'});
    });

    it('guides one-click stale macOS Keychain cleanup for Claude and handles locked Keychain fallback', () => {
        view.session.agent_id = view.agentId = 'claude';
        view.sendCommand = vi.fn(() => true);
        emit(1, {
            type: 'turn_error',
            auth_issue: 'claude_macos_keychain_conflict',
            inline_login: true,
            login_resume: true,
        });
        view.render();
        const card = host.querySelector('.acp-auth-guidance');
        expect(card).not.toBeNull();
        expect(card.textContent).toContain('Keychain');
        const clearBtn = card.querySelector('button.primary');
        const reloginBtn = card.querySelector('button:not(.primary)');
        expect(clearBtn).not.toBeNull();
        expect(reloginBtn).not.toBeNull();

        clearBtn.click();
        expect(view.sendCommand).toHaveBeenCalledWith({ op: 'agent_login', action: 'clear_keychain' });
        emit(0, { type: 'agent_login', state: 'keychain_locked' });
        expect(view.loginPanel.hidden).toBe(false);
        expect(view.loginPanel.textContent).toContain('Keychain is locked');
        expect(view.loginPanel.querySelector('button')?.textContent).toContain('Sign in again');

        clearBtn.click();
        emit(0, { type: 'agent_login', state: 'restarting' });
        emit(2, { type: 'session_ready', acp_session_id: 'resumed-after-keychain' });
        expect(view.loginPanel.hidden).toBe(true);
        expect(host.querySelector('.acp-auth-guidance')?.hidden).toBe(true);
        expect(host.querySelector('.acp-auth-guidance button')).toBeNull();
    });

    it('guides inline macOS Keychain unlock for Claude without opening a terminal and handles wrong password', () => {
        view.session.agent_id = view.agentId = 'claude';
        view.sendCommand = vi.fn(() => true);
        emit(1, {
            type: 'turn_error',
            auth_issue: 'claude_macos_keychain_locked',
            inline_login: true,
            login_resume: true,
        });
        view.render();
        const card = host.querySelector('.acp-auth-guidance');
        expect(card).not.toBeNull();
        expect(card.textContent).toContain('Keychain is locked');
        const unlockBtn = card.querySelector('.acp-unlock-keychain-btn');
        expect(unlockBtn).not.toBeNull();

        unlockBtn.click();
        expect(view.loginPanel.hidden).toBe(false);
        const pwInput = view.loginPanel.querySelector('.acp-keychain-password-input');
        const submitBtn = view.loginPanel.querySelector('.acp-keychain-unlock-submit');
        expect(pwInput?.type).toBe('password');
        expect(submitBtn?.disabled).toBe(true);

        pwInput.value = 'wrong-pw';
        pwInput.dispatchEvent(new Event('input'));
        expect(submitBtn.disabled).toBe(false);
        submitBtn.click();
        expect(pwInput.value).toBe('');
        expect(view.sendCommand).toHaveBeenCalledWith({ op: 'agent_login', action: 'unlock_keychain', reply: 'wrong-pw' });

        emit(0, { type: 'agent_login', state: 'keychain_wrong_password' });
        expect(view.loginPanel.hidden).toBe(false);
        expect(view.loginPanel.textContent).toContain('Incorrect');

        // Re-open prompt and submit valid password.
        view.loginPanel.querySelector('button').click();
        const pwInput2 = view.loginPanel.querySelector('.acp-keychain-password-input');
        const submitBtn2 = view.loginPanel.querySelector('.acp-keychain-unlock-submit');
        pwInput2.value = 'real-pw';
        pwInput2.dispatchEvent(new Event('input'));
        submitBtn2.click();
        expect(view.sendCommand).toHaveBeenCalledWith({ op: 'agent_login', action: 'unlock_keychain', reply: 'real-pw' });

        emit(0, { type: 'agent_login', state: 'restarting' });
        emit(2, { type: 'session_ready', acp_session_id: 'resumed-after-unlock' });
        expect(view.loginPanel.hidden).toBe(true);
        expect(host.querySelector('.acp-auth-guidance')?.hidden).toBe(true);
    });

    it('keeps claude_macos_keychain_locked unlock card visible across reconnect delta snapshots', () => {
        view.session.agent_id = view.agentId = 'claude';
        view.sendCommand = vi.fn(() => true);
        emit(1, {
            type: 'turn_error',
            auth_issue: 'claude_macos_keychain_locked',
            inline_login: true,
            login_resume: true,
            message: 'Sign-in required',
        });
        view.render();
        expect(host.querySelector('.acp-auth-guidance')?.hidden).toBe(false);
        expect(host.querySelector('.acp-unlock-keychain-btn')).not.toBeNull();

        // Simulate a reconnect delta snapshot where omtc replays stale ready_event (seq 0)
        // while the session is still waiting in await_login.
        emit(0, { type: 'snapshot_begin', after_seq: 1, latest_seq: 1, state: 'starting' });
        emit(0, { type: 'session_ready', acp_session_id: 'old-session-before-lock' });
        emit(0, { type: 'snapshot_end', latest_seq: 1, state: 'starting' });
        view.render();

        expect(host.querySelector('.acp-auth-guidance')?.hidden).toBe(false);
        expect(host.querySelector('.acp-unlock-keychain-btn')).not.toBeNull();
    });

    it('offers guided inline sign-in and retry buttons on legacy session/prompt OAuth expiry for supported agents', () => {
        view.session.agent_id = view.agentId = 'claude';
        view.sendCommand = vi.fn(() => true);
        emit(1, {
            type: 'turn_error',
            message: "ACP 'session/prompt' error: Internal error: Failed to authenticate: OAuth session expired and could not be refreshed",
        });
        // A routine session_ready on reconnect/attach must NOT clear legacy auth buttons.
        emit(2, { type: 'session_ready', acp_session_id: 'expired-session' });
        view.render();
        const card = host.querySelector('.acp-auth-guidance');
        expect(card).not.toBeNull();
        expect(card.textContent).not.toContain('Update omtc');
        const loginBtn = card.querySelector('button.primary');
        const retryBtn = card.querySelector('button:not(.primary)');
        expect(loginBtn).not.toBeNull();
        expect(retryBtn).not.toBeNull();
        loginBtn.click();
        expect(view.sendCommand).toHaveBeenCalledWith({ op: 'agent_login', action: 'start' });
        emit(0, { type: 'agent_login', state: 'output', text: 'Open https://claude.ai/oauth/authorize?code=1 to sign in' });
        expect(view.loginPanel.hidden).toBe(false);
        expect(view.loginPanel.querySelector('a')?.href).toBe('https://claude.ai/oauth/authorize?code=1');
        emit(0, { type: 'agent_login', state: 'restarting' });
        emit(3, { type: 'session_ready', acp_session_id: 'resumed' });
        expect(view.loginPanel.hidden).toBe(true);
        expect(host.querySelector('.acp-auth-guidance button')).toBeNull();
    });

    it('restores a private login after a reconnect and historical ready event', () => {
        view.session.agent_id = view.agentId = 'claude';
        view.sendCommand = vi.fn(() => true);
        view._loginResumable = true;
        view._beginLogin();
        const start = view.sendCommand.mock.calls.at(-1)[0];
        expect(start.resume_key).toMatch(/^[0-9a-f]{64}$/);
        emit(0, {type:'agent_login',state:'output',text:'private link'});
        expect(sessionStorage.getItem(view._loginStorageKey)).not.toContain('private link');
        view.setReconnectState({attempt:1});
        view.setReconnectState(null);
        emit(0, {type:'snapshot_begin',after_seq:0,first_seq:1,latest_seq:1,agent_id:'claude',capabilities:{login_resume:true}});
        emit(1, {type:'session_ready',acp_session_id:'current'});
        emit(0, {type:'snapshot_end',latest_seq:1,state:'starting'});
        expect(view.sendCommand).toHaveBeenCalledWith({op:'agent_login',action:'resume',resume_key:start.resume_key});
        emit(0,{type:'agent_login',state:'resumed',text:'private link'});
        expect(view.loginPanel.hidden).toBe(false);
        expect(view.loginPanel.querySelector('input')).not.toBeNull();
        emit(0,{type:'agent_login',state:'cancelled'});
        expect(sessionStorage.getItem(view._loginStorageKey)).toBeNull();
    });

    it('keeps the Codex device code above folded CLI output across chunks', () => {
        view.session.agent_id = view.agentId = 'codex';
        view.sendCommand = vi.fn(() => true);
        view.copyText = vi.fn(() => true);
        view.openExternalUrl = vi.fn();
        view._beginLogin();
        const chunk = text => emit(0, { type: 'agent_login', state: 'output', text });
        const panel = view.loginPanel;
        chunk('Welcome\n'.repeat(20) + 'https://auth.openai.com/codex/device\n2. Enter code\n   \x1b[1mABCD-');
        expect(panel.querySelector('details')).toBeNull();
        chunk('EF123\x1b[0m\n');
        const row = panel.firstElementChild;
        expect(row.querySelector('code').textContent).toBe('ABCD-EF123');
        expect(panel.querySelector('details').open).toBe(false);
        expect(panel.querySelector('details pre').textContent).toContain('Welcome');
        chunk('Never share this code.');
        expect(panel.firstElementChild).toBe(row);
        expect(view.copyText).not.toHaveBeenCalled();
        row.querySelector('button').click();
        expect(view.copyText).toHaveBeenCalledWith('ABCD-EF123');
        row.querySelector('a').click();
        expect(view.openExternalUrl).toHaveBeenCalledWith('https://auth.openai.com/codex/device');
        emit(0, { type: 'agent_login', state: 'cancelled' });
        expect(panel.textContent).not.toContain('ABCD-EF123');
        expect(view._loginOutput).toBe('');
    });

    it('renders Qoder browser device auth card, supports retry, model menu sign-in, and quota switch-account action', () => {
        view.session.agent_id = view.agentId = 'qoder';
        view.acpSessionId = 'qoder-sess-1';
        view.providerId = 'custom-provider';
        view.sessionCapabilities = { load: true };
        view.sendCommand = vi.fn(() => true);
        view.openExternalUrl = vi.fn();

        // Model menu exposes "Sign in / Switch account" for Qoder even with a custom provider.
        view._openModelPicker();
        view._renderModelMenu({ options: [] }, false);
        expect(view._providerLogin.hidden).toBe(false);
        expect(view._providerLogin.textContent).toContain('Switch account');

        // Quota error banner offers one-click account switch without killing the session.
        emit(1, {
            type: 'turn_error',
            message: "ACP 'session/prompt' error: You've reached your credit usage limit. Please upgrade your subscription plan.",
        });
        view.render();
        const switchBtn = host.querySelector('.acp-qoder-switch-account-btn');
        expect(switchBtn).not.toBeNull();
        switchBtn.click();
        expect(view.sendCommand).toHaveBeenCalledWith({ op: 'agent_login', action: 'start' });

        // Qoder device-auth flow omits password input, promotes the Qoder device URL above folded CLI output, and handles chunked URLs.
        const panel = view.loginPanel;
        expect(panel.querySelector('input')).toBeNull();
        emit(0, { type: 'agent_login', state: 'output', text: 'Starting browser login...\n\nPlease open:\n  https://qoder.com/device/selectAccounts?sourceType=CLI' });
        const row = panel.querySelector('.acp-device-auth');
        expect(row).not.toBeNull();
        expect(panel.querySelector('details.acp-login-details')?.open).toBe(false);
        emit(0, { type: 'agent_login', state: 'output', text: '&nonce=123\n\nWaiting for browser authorization...\n' });
        expect(panel.querySelector('.acp-device-auth')).toBe(row);
        const link = row.querySelector('a');
        expect(link.href).toBe('https://qoder.com/device/selectAccounts?sourceType=CLI&nonce=123');
        link.click();
        expect(view.openExternalUrl).toHaveBeenCalledWith('https://qoder.com/device/selectAccounts?sourceType=CLI&nonce=123');

        // Failure/timeout exposes Retry button for Qoder.
        emit(0, { type: 'agent_login', state: 'timeout' });
        const retryBtn = [...panel.querySelectorAll('button')].find(b => b.textContent === 'Retry');
        expect(retryBtn).toBeTruthy();
        retryBtn.click();
        expect(view.sendCommand).toHaveBeenCalledTimes(2);
        emit(0, { type: 'agent_login', state: 'cancelled' });
        expect(panel.hidden).toBe(true);
    });

    it('blocks Pi sign-in during reconnect and enables the same card after recovery', () => {
        view.session.agent_id = view.agentId = 'pi';
        view.sendCommand = vi.fn(() => true);
        view.setReconnectState({ attempt: 1 });
        emit(1, { type: 'turn_error', auth_issue: 'agent_login', inline_login: true });
        const btn = host.querySelector('.acp-auth-guidance button');
        expect(btn.disabled).toBe(true);
        btn.click();
        view._beginLogin();
        expect(view.sendCommand).not.toHaveBeenCalled();
        view.setReconnectState(null);
        expect(btn.disabled).toBe(false);
        btn.click();
        expect(view.sendCommand).toHaveBeenCalledTimes(1);
        emit(0, { type: 'agent_login', state: 'cancelled' });
        view.setReconnectState({ attempt: 2 });
        expect(host.querySelector('.acp-auth-guidance button').disabled).toBe(true);
    });

    it('distinguishes a dropped Pi login frame from a CLI failure', async () => {
        view.session.agent_id = view.agentId = 'pi';
        view.sendCommand = vi.fn(() => false);
        view._beginLogin();
        await Promise.resolve();
        expect(view.loginPanel.textContent).toContain('Sign-in request not sent');
        expect(view._loginActive).toBe(false);
        view.sendCommand = vi.fn(() => true);
        view._beginLogin();
        emit(0, { type: 'agent_login', state: 'failed' });
        expect(view.loginPanel.textContent).toContain('Sign-in failed');
    });

    it('resumes the private prompt if a reply was dropped while reconnecting', async () => {
        view.session.agent_id = view.agentId = 'pi';
        view._loginResumable = true;
        view.sendCommand = vi.fn(() => true);
        view._beginLogin();
        const ticket = view._loginTicket;
        view.sendCommand.mockReturnValueOnce(false);
        view._loginStep = 'selected';
        view._loginCommand('reply', 'private');
        view.setReconnectState({ attempt: 1 });
        await Promise.resolve();
        expect(view._loginTicket).toEqual(ticket);
        expect(view._loginTicket.step).toBe('pi-list');
        view.setReconnectState(null);
        view._resumeLogin();
        expect(view.sendCommand).toHaveBeenLastCalledWith({op:'agent_login',action:'resume',resume_key:ticket.key});
        expect(view.sendCommand).toHaveBeenCalledTimes(3);
        emit(0, { type: 'agent_login', state: 'cancelled' });
    });

    it('searches Pi login choices from the device and submits the current Google AI Ultra option', () => {
        view.session.agent_id = view.agentId = 'pi';
        view.sendCommand = vi.fn(() => true);
        emit(1, { type: 'turn_error', auth_issue: 'agent_login', inline_login: true });
        host.querySelector('.acp-auth-guidance button').click();
        const output = text => emit(0, { type: 'agent_login', state: 'output', text });
        output('Login methods:\n  1) Other (API key)\n  2) Sign in with Google');
        output(' (AI Ultra)\n\nLogin method [1-2]: ');
        const search = view.loginPanel.querySelector('input[type=search]');
        search.value = 'google-ai-ultra';
        search.dispatchEvent(new Event('input'));
        const matches = view.loginPanel.querySelectorAll('.acp-login-choices button');
        expect(matches).toHaveLength(1);
        expect(matches[0].textContent).toContain('AI Ultra');
        matches[0].click();
        expect(view.sendCommand).toHaveBeenLastCalledWith({ op: 'agent_login', action: 'reply', reply: '2' });
        output('Open this URL to sign in:\n  https://example.org/google\n');
        expect(view.loginPanel.querySelector('a').href).toBe('https://example.org/google');
        expect(view.loginPanel.querySelector('input').hidden).toBe(true);
        output('Paste authorization code: ');
        expect(view.loginPanel.querySelector('input').hidden).toBe(false);
        emit(0, { type: 'agent_login', state: 'cancelled' });
        expect(view.loginPanel.hidden).toBe(true);
    });

    it('offers OpenCode sign-in in the model menu and shows its actual login methods', () => {
        view.session.agent_id = view.agentId = 'opencode';
        view.acpSessionId = 'existing';
        view.providerId = '';
        view.sendCommand = vi.fn(() => true);
        view._openModelPicker();
        view._renderModelMenu({ options: [] }, false);
        expect(view._providerLogin.hidden).toBe(false);
        view._providerLogin.click();
        const btn = [...view.loginPanel.querySelectorAll('.acp-login-choices button')].find(b => b.textContent === 'OpenAI');
        btn.click();
        expect(view.sendCommand).toHaveBeenCalledWith({ op: 'agent_login', action: 'start', reply: 'openai' });
        emit(0, { type: 'agent_login', state: 'output', text: '◆  Login method\n│  ● Browser\n│  ○ Headless\n└' });
        view.loginPanel.querySelectorAll('.acp-login-choices button')[1].click();
        expect(view.sendCommand).toHaveBeenLastCalledWith({ op: 'agent_login', action: 'choose', reply: '1' });
        emit(0, { type: 'agent_login', state: 'cancelled' });
        view.providerId = 'custom';
        view._renderModelMenu({ options: [] }, false);
        expect(view._providerLogin.hidden).toBe(true);
    });

    it('restores rejected prompt text and attachments back to the input box without restoring accepted prompts', () => {
        emit(1, { type: 'agent_status', state: 'idle' });
        view.omtcCapabilities = { attachments: true, queue: true };
        view.textarea.value = 'Please refactor the parser';
        view.pendingAttachments = [{
            id: 'att-1',
            kind: 'image',
            name: 'shot.png',
            path: '/tmp/shot.png',
            mime_type: 'image/png',
            uploading: false,
        }];
        view._submitPrompt();
        expect(sent).toHaveLength(1);
        const reqId = sent[0].client_req_id;
        expect(reqId).toBeTruthy();
        // Before ACK: composer stays greyed/disabled with sending spinner and draft intact
        expect(view.composerInner.classList.contains('is-sending')).toBe(true);
        expect(view.textarea.disabled).toBe(true);
        expect(view.actionBtn.classList.contains('is-sending')).toBe(true);
        expect(view.actionBtn.querySelector('.acp-send-spinner')).toBeTruthy();
        expect(view.actionBtn.disabled).toBe(true);
        expect(view.textarea.value).toBe('Please refactor the parser');
        expect(view.pendingAttachments).toHaveLength(1);
        // Duplicate submit while waiting for ACK is ignored
        expect(view._submitPrompt()).toBe(false);
        expect(sent).toHaveLength(1);

        // Server rejects prompt because provider switch is in progress -> unlocks composer with draft intact!
        emit(2, {
            type: 'turn_error',
            client_req_id: reqId,
            message: 'LLM provider switch in progress; wait before sending prompts.',
        });
        expect(view.composerInner.classList.contains('is-sending')).toBe(false);
        expect(view.textarea.disabled).toBe(false);
        expect(view.textarea.value).toBe('Please refactor the parser');
        expect(view.pendingAttachments).toHaveLength(1);
        expect(view.pendingAttachments[0].path).toBe('/tmp/shot.png');

        // Re-submit and accept via user_message -> ACK clears draft and later turn_error must NOT re-insert!
        view._submitPrompt();
        const reqId2 = sent[1].client_req_id;
        expect(view.composerInner.classList.contains('is-sending')).toBe(true);
        emit(3, { type: 'user_message', client_req_id: reqId2, text: 'Please refactor the parser' });
        expect(view.composerInner.classList.contains('is-sending')).toBe(false);
        expect(view.textarea.disabled).toBe(false);
        expect(view.textarea.value).toBe('');
        expect(view.pendingAttachments).toHaveLength(0);
        emit(4, { type: 'turn_error', client_req_id: reqId2, message: 'Upstream 500 error' });
        expect(view.textarea.value).toBe('');
    });

    it('renders header, modes, plan, thought, tool diff, permission approval, and deduplicates replay', () => {
        emit(1, {
            type: 'session_ready',
            agent_id: 'antigravity',
            agent_name: 'Antigravity ACP',
            agent_version: '1.5.28',
            cwd: '/workspace/app',
            current_mode: 'default',
            modes: [
                { id: 'default', name: 'Default' },
                { id: 'plan', name: 'Plan' },
            ],
        });
        expect(host.querySelector('.acp-agent-badge').textContent).toContain('Antigravity ACP');
        expect(host.querySelector('.acp-agent-version').textContent).toBe('v1.5.28');
        expect(host.querySelector('.acp-cwd-chip').textContent).toBe('/workspace/app');

        // Switching mode via custom popover picker sends set_mode command
        host.querySelector('.acp-mode-btn').click();
        host.querySelector('.acp-mode-option[data-mode-id="plan"]').click();
        expect(sent).toContainEqual({ op: 'set_mode', mode_id: 'plan' });

        // Starting state disables send; idle enables send
        const ta = host.querySelector('.acp-composer-input');
        ta.value = 'Fix the bug';
        ta.dispatchEvent(new Event('input'));
        expect(host.querySelector('.acp-send-btn').disabled).toBe(true);
        emit(2, { type: 'agent_status', state: 'idle' });
        expect(host.querySelector('.acp-send-btn').disabled).toBe(false);
        host.querySelector('.acp-send-btn').click();
        expect(sent.at(-1)).toEqual({
            op: 'prompt', text: 'Fix the bug', client_req_id: expect.stringMatching(/\S/),
        });

        // Plan, thought, tool call with diff, and permission request
        emit(3, { type: 'user_message', turn_id: 't-1', text: 'Fix the bug' });
        emit(4, {
            type: 'plan',
            turn_id: 't-1',
            entries: [
                { content: 'Read code', status: 'completed' },
                { content: 'Edit file', status: 'in_progress' },
            ],
        });
        expect(host.querySelector('.acp-plan-bar').hidden).toBe(false);
        expect(host.querySelector('.acp-plan-title').textContent).toContain('1/2');

        emit(5, { type: 'agent_thought_chunk', turn_id: 't-1', text: 'Inspecting lines...' });
        emit(6, {
            type: 'tool_call',
            turn_id: 't-1',
            tool_call_id: 'tc-1',
            title: 'Edit main.rs',
            kind: 'edit',
            status: 'in_progress',
            locations: [{ path: 'src/main.rs', line: 10 }],
        });
        emit(7, {
            type: 'permission_request',
            request_id: 'perm-1',
            turn_id: 't-1',
            tool_call_id: 'tc-1',
            title: 'Allow editing src/main.rs',
            kind: 'edit',
            content: [{ type: 'diff', path: 'src/main.rs', old_text: 'a\n', new_text: 'b\n' }],
            options: [
                { option_id: 'allow_once', name: 'Allow once', kind: 'allow_once' },
                { option_id: 'reject_once', name: 'Reject', kind: 'reject_once' },
            ],
        });

        // Pre-execution diff & sticky tray are both visible before approval
        expect(host.querySelector('.acp-perm-tray').hidden).toBe(false);
        const permCard = host.querySelector('.acp-perm-card.pending');
        expect(permCard).not.toBeNull();
        expect(permCard.querySelector('.acp-diff-line.type-add').textContent).toContain('b');

        // Approve permission
        permCard.querySelector('.acp-perm-btn.allow').click();
        expect(sent).toContainEqual({
            op: 'permission',
            request_id: 'perm-1',
            option_id: 'allow_once',
            cancelled: false,
        });

        emit(8, {
            type: 'permission_resolved',
            request_id: 'perm-1',
            outcome: 'selected',
            option_id: 'allow_once',
            option_name: 'Allow once',
        });
        expect(host.querySelector('.acp-perm-tray').hidden).toBe(true);
        expect(host.querySelector('.acp-perm-card.resolved')).not.toBeNull();

        emit(9, { type: 'agent_message_chunk', turn_id: 't-1', text: 'Updated `src/main.rs`.' });
        emit(10, { type: 'turn_done', turn_id: 't-1', stop_reason: 'end_turn' });
        expect(host.querySelector('.acp-assistant-body').textContent).toContain('Updated src/main.rs.');

        emit(11, { type: 'agent_message_chunk', turn_id: 'background-1', text: 'Separate task' });
        const cards = host.querySelectorAll('.acp-assistant-card');
        expect(cards).toHaveLength(2);
        expect(cards[1].querySelector('.acp-msg-meta').textContent).toContain('Background task result');

        // Duplicate seq <= 10 must be ignored
        emit(9, { type: 'agent_message_chunk', turn_id: 't-1', text: 'DUPLICATE' });
        expect(host.querySelector('.acp-assistant-body').textContent).not.toContain('DUPLICATE');
    });

    it('clamps long approval tray banners and folds long permission command blocks with expand/collapse', () => {
        const longCmd = Array.from({ length: 45 }, (_, i) => `line_${i + 1} = "python3 -c 'print(${i + 1})'"`).join('\n');
        emit(1, {
            type: 'permission_request',
            request_id: 'perm-long',
            title: longCmd,
            kind: 'execute',
            raw_input: { command: longCmd },
            options: [
                { option_id: 'allow_once', name: 'Allow once', kind: 'allow_once' },
                { option_id: 'reject_once', name: 'Reject', kind: 'reject_once' },
            ],
        });

        const tray = host.querySelector('.acp-perm-tray');
        expect(tray.hidden).toBe(false);
        const trayText = tray.querySelector('.acp-perm-tray-text').textContent;
        expect(trayText).not.toContain('\n');
        expect(trayText.length).toBeLessThanOrEqual(270);

        const permCard = host.querySelector('.acp-perm-card.pending');
        expect(permCard.querySelector('.acp-perm-title').classList.contains('is-clamped')).toBe(true);
        const expandBtns = permCard.querySelectorAll('.acp-tool-expand-more-btn');
        expect(expandBtns.length).toBeGreaterThanOrEqual(1);
        const pre = permCard.querySelector('.acp-perm-pre');
        expect(pre.textContent).toContain('…');

        // Expand then collapse back cleanly
        expandBtns[0].click();
        expect(permCard.querySelector('.acp-perm-pre').classList.contains('is-expanded')).toBe(true);
        const collapseBtn = permCard.querySelector('.acp-tool-collapse-btn');
        expect(collapseBtn).not.toBeNull();
        collapseBtn.click();
        expect(permCard.querySelector('.acp-perm-pre').classList.contains('is-expanded')).toBe(false);
        expect(permCard.querySelector('.acp-tool-expand-more-btn')).not.toBeNull();
    });

    it('supports slash-command autocomplete and Stop button cancellation', () => {
        emit(1, {
            type: 'available_commands',
            commands: [
                { name: 'review', description: 'Review current diff' },
                { name: 'compact', description: 'Compact context' },
            ],
        });
        const ta = host.querySelector('.acp-composer-input');
        ta.value = '/rev';
        ta.dispatchEvent(new Event('input'));
        expect(host.querySelector('.acp-slash-popup').hidden).toBe(false);
        expect(host.querySelectorAll('.acp-slash-item')).toHaveLength(1);
        host.querySelector('.acp-slash-item').click();
        expect(ta.value).toBe('/review ');
        expect(host.querySelector('.acp-slash-popup').hidden).toBe(true);

        // When thinking, Stop button is visible and sends cancel; Send button stays disabled
        // until omtc advertises queue capability, and queues follow-ups once advertised.
        emit(2, { type: 'agent_status', state: 'thinking' });
        const stopBtn = host.querySelector('.acp-stop-btn');
        expect(stopBtn.hidden).toBe(false);
        stopBtn.click();
        expect(sent).toContainEqual({ op: 'cancel' });

        // Without queue capability (older omtc), mid-turn send stays disabled
        ta.value = 'Follow-up after current step';
        ta.dispatchEvent(new Event('input'));
        const sendBtn = host.querySelector('.acp-send-btn');
        expect(sendBtn.disabled).toBe(true);

        // Once omtc advertises queue capability, mid-turn prompt queues follow-up
        emit(3, {
            type: 'session_ready',
            agent_id: 'claude',
            agent_name: 'Claude Code',
            capabilities: { attachments: true, queue: true },
        });
        emit(4, { type: 'agent_status', state: 'thinking' });
        expect(sendBtn.disabled).toBe(false);
        sendBtn.click();
        expect(sent.at(-1)).toEqual({
            op: 'prompt',
            client_req_id: expect.stringMatching(/\S/),
            text: 'Follow-up after current step',
            delivery: 'queue',
        });
    });

    it('handles incomplete streaming markdown, reject labels, send failures, configOptions modes, and gap resync', async () => {
        // Incomplete streaming markers must never hang
        for (const partial of ['# ', '## ', '- ', '1. ', '```']) {
            const box = document.createElement('div');
            box.appendChild(renderSafeMarkdown(partial));
            expect(box.textContent.length).toBeGreaterThan(0);
        }

        // Grouped configOptions category=mode drives the custom mode picker
        emit(1, {
            type: 'session_ready',
            agent_id: 'codex',
            agent_name: 'Codex',
            config_options: [{
                id: 'mode',
                category: 'mode',
                currentValue: 'ask',
                options: [
                    { group: 'safety', name: 'Safety', options: [
                        { value: 'ask', name: 'Ask' },
                        { value: 'auto', name: 'Auto' },
                    ] },
                ],
            }],
        });
        // Unified mode/permission picker hosts grouped configOptions category=mode (no duplicate .acp-mode-picker)
        expect(host.querySelector('.acp-mode-picker')).toBeNull();
        host.querySelector('.acp-mode-btn').click();
        expect(host.querySelector('.acp-mode-option[data-mode-id="auto"]')).not.toBeNull();
        host.querySelector('.acp-mode-option[data-mode-id="auto"]').click();
        expect(sent).toContainEqual({ op: 'set_config', config_id: 'mode', value: 'auto' });

        // Removing mode from config_update removes stale agent mode items from the unified menu
        emit(2, { type: 'config_update', config_options: [] });
        host.querySelector('.acp-mode-btn').click();
        expect(host.querySelector('.acp-mode-option[data-mode-id="auto"]')).toBeNull();
        host.querySelector('.acp-mode-btn').click();

        // Failed permission send re-enables buttons; reject_once displays Rejected
        emit(3, {
            type: 'permission_request',
            request_id: 'perm-r',
            title: 'Run rm',
            kind: 'execute',
            options: [
                { option_id: 'allow_once', name: 'Allow', kind: 'allow_once' },
                { option_id: 'reject_once', name: 'Reject', kind: 'reject_once' },
            ],
        });
        const origSend = view.sendCommand;
        view.sendCommand = () => false;
        host.querySelector('.acp-perm-card .acp-perm-btn.reject').click();
        expect(host.querySelector('.acp-perm-card .acp-perm-btn.reject').disabled).toBe(false);
        view.sendCommand = origSend;

        emit(4, {
            type: 'permission_resolved',
            request_id: 'perm-r',
            outcome: 'selected',
            option_id: 'reject_once',
            option_name: 'Reject',
        });
        expect(host.querySelector('.acp-perm-card.resolved .acp-perm-badge').textContent).toBe('Rejected');

        // Sequence gap or resync_required triggers sync request
        vi.useFakeTimers();
        emit(0, { type: 'resync_required', latest_seq: 12 });
        await vi.advanceTimersByTimeAsync(150);
        expect(sent).toContainEqual(expect.objectContaining({ op: 'sync', after_seq: 4, history_page_size: 96 }));
        vi.useRealTimers();
    });

    it('renders v5.4.0 assistant card border, timestamps/duration, auto-collapsed permissions, YOLO badge, sleeping state, and fullscreen composer', () => {
        emit(1, {
            type: 'agent_status',
            state: 'idle',
            yolo: true,
            provider_id: 'anthropic-main',
        });
        expect(host.querySelector('.acp-yolo-badge').hidden).toBe(false);
        expect(host.querySelector('.acp-provider-badge').textContent).toBe('anthropic-main');

        const startMs = 1700000100000;
        emit(2, { type: 'user_message', turn_id: 't-9', text: 'Hello', created_at_ms: startMs });
        emit(3, {
            type: 'permission_request',
            request_id: 'perm-y',
            title: 'Edit foo.rs',
            kind: 'edit',
            options: [{ option_id: 'allow_once', name: 'Allow once', kind: 'allow_once' }],
        });
        emit(4, {
            type: 'permission_resolved',
            request_id: 'perm-y',
            outcome: 'selected',
            option_id: 'allow_once',
            option_name: 'Allow once',
            auto_approved: true,
        });
        // Resolved permission auto-collapses into a compact clickable summary row
        const collapsedCard = host.querySelector('.acp-perm-card.resolved.collapsed');
        expect(collapsedCard).not.toBeNull();
        expect(collapsedCard.querySelector('.acp-perm-badge').textContent).toContain('YOLO');
        // Clicking summary row expands details
        collapsedCard.querySelector('.acp-perm-summary-row').click();
        expect(host.querySelector('.acp-perm-card.resolved.collapsed')).toBeNull();

        emit(5, { type: 'agent_message_chunk', turn_id: 't-9', text: 'All done.' });
        emit(6, {
            type: 'turn_done',
            turn_id: 't-9',
            stop_reason: 'end_turn',
            completed_at_ms: startMs + 3400,
            duration_ms: 3400,
        });
        const card = host.querySelector('.acp-assistant-card');
        expect(card).not.toBeNull();
        expect(card.nextElementSibling.textContent).toContain('3.4s');

        // Sleeping state keeps composer enabled so next message wakes the agent
        emit(7, { type: 'agent_status', state: 'sleeping' });
        expect(host.querySelector('.acp-status-pill').textContent).toBe('Sleeping');
        const ta = host.querySelector('.acp-composer-input');
        expect(ta.disabled).toBe(false);

        // Fullscreen composer toggle & Escape exit
        host.querySelector('.acp-composer-expand-btn').click();
        expect(host.querySelector('.acp-view').classList.contains('is-composer-fullscreen')).toBe(true);
        ta.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
        expect(host.querySelector('.acp-view').classList.contains('is-composer-fullscreen')).toBe(false);
    });

    it('v5.5.0: formats full timestamps + adaptive durations, file:// and reversed (label)[url] links, folding, wizard, model/ctx, reconnect bar, and fuzzy slash', () => {
        // 1. Adaptive duration formatting & full YYYY-MM-DD HH:MM:SS timestamp
        expect(formatAcpDuration(450)).toBe('450ms');
        expect(formatAcpDuration(3400)).toBe('3.4s');
        expect(formatAcpDuration((5 * 60 + 3) * 1000)).toBe('5m 3s');
        expect(formatAcpDuration((2 * 3600 + 5 * 60 + 3) * 1000)).toBe('2h 5m 3s');
        expect(formatAcpDuration((26 * 3600 + 5 * 60 + 3) * 1000)).toBe('1d 2h 5m 3s');
        expect(formatAcpClockTime(new Date(2026, 11, 12, 1, 6, 9).getTime())).toBe('2026-12-12 01:06:09');

        // 2. Link parsing: standard [label](file:///...), reversed (label)[file:///...], and (label)[https://...]
        expect(parseSafeFileUrl('file:///home/u/app.rs#L10-L20')).toEqual({
            path: '/home/u/app.rs',
            line: 10,
            endLine: 20,
            raw: 'file:///home/u/app.rs#L10-L20',
        });
        const openedFiles = [];
        const openedUrls = [];
        const mdHost = document.createElement('div');
        mdHost.appendChild(renderSafeMarkdown(
            'Open (main.rs)[file:///repo/src/main.rs#L12] and [readme](file:///repo/README.md) and (docs)[https://example.com/guide]',
            {
                openFilePath: (p, l) => openedFiles.push({ p, l }),
                openExternalUrl: (u) => openedUrls.push(u),
            },
        ));
        const fileBtns = mdHost.querySelectorAll('.acp-file-link');
        expect(fileBtns).toHaveLength(2);
        fileBtns[0].click();
        fileBtns[1].click();
        expect(openedFiles).toEqual([
            { p: '/repo/src/main.rs', l: 12 },
            { p: '/repo/README.md', l: null },
        ]);
        const extLinks = mdHost.querySelectorAll('a.acp-link:not(.acp-file-link)');
        expect(extLinks).toHaveLength(1);
        extLinks[0].click();
        expect(openedUrls).toEqual(['https://example.com/guide']);

        // 3. Live consecutive tool-chain folding & completed-turn folding + expand/collapse
        const zhHost = document.createElement('div');
        document.body.appendChild(zhHost);
        const zhSent = [];
        const zhView = new AcpSessionView(zhHost, {
            sessionId: 'dev1~acp-zh',
            session: { agent_id: 'antigravity', agent_name: 'Antigravity', cwd: '/repo' },
            t: (k, v) => {
                const map = {
                    acp_msg_elapsed: '耗时 {duration}',
                    acp_perm_tray_label: '等待确认：{title}',
                };
                let s = map[k] || k;
                if (v) for (const [vk, vv] of Object.entries(v)) s = s.replace(`{${vk}}`, String(vv));
                return s;
            },
            sendCommand: (cmd) => { zhSent.push(cmd); return true; },
        });
        const zEmit = (seq, event) => {
            zhView.handleWireEvent({ v: 1, seq, ts: 1700000000000 + seq, event });
            zhView.render();
        };
        zEmit(1, {
            type: 'session_ready',
            agent_id: 'antigravity',
            agent_name: 'Antigravity',
            agent_version: '1.5.28',
            cwd: '/repo',
            models: {
                currentModelId: 'gemini-3-pro',
                availableModels: [
                    { modelId: 'gemini-3-pro', name: 'Gemini 3 Pro' },
                    { modelId: 'claude-sonnet', name: 'Claude Sonnet' },
                ],
            },
        });
        zEmit(2, { type: 'agent_status', state: 'idle' });
        zEmit(3, { type: 'usage_update', used: 262144, size: 1048576 });
        expect(zhHost.querySelector('.acp-model-ctx-btn').hidden).toBe(false);
        expect(zhHost.querySelector('.acp-model-ctx-usage').textContent).toContain('25%');
        zhHost.querySelector('.acp-model-ctx-btn').click();
        expect(zhHost.querySelector('.acp-model-ctx-popover').hidden).toBe(false);

        zEmit(4, { type: 'user_message', turn_id: 't-fold', text: 'Check files', created_at_ms: 1700000100000 });
        zEmit(5, { type: 'agent_thought_chunk', turn_id: 't-fold', text: 'Let me check two files.' });
        zEmit(6, { type: 'tool_call', turn_id: 't-fold', tool_call_id: 'tc-a', title: 'Read a.rs', kind: 'read', status: 'completed' });
        zEmit(7, { type: 'tool_call', turn_id: 't-fold', tool_call_id: 'tc-b', title: 'Read b.rs', kind: 'read', status: 'in_progress' });
        // Before final reply, consecutive tools auto-fold into a tool-chain group
        expect(zhHost.querySelector('.acp-fold-group.mode-tool_chain')).not.toBeNull();

        zEmit(8, { type: 'agent_message_chunk', turn_id: 't-fold', text: 'Checked both files.' });
        zEmit(9, {
            type: 'turn_done',
            turn_id: 't-fold',
            stop_reason: 'end_turn',
            completed_at_ms: 1700000100000 + 7503000,
            duration_ms: 7503000,
        });
        // After final reply, all intermediate steps (thought + 2 tools) fold into one turn-process group
        const turnFold = zhHost.querySelector('.acp-fold-group.mode-turn_summary');
        expect(turnFold).not.toBeNull();
        expect(zhHost.querySelector('.acp-assistant-card + .acp-msg-meta').textContent).toContain('耗时 2h 5m 3s');
        // Expanding reveals details + collapse footer button
        turnFold.querySelector('.acp-fold-toggle').click();
        expect(zhHost.querySelector('.acp-fold-body')).not.toBeNull();
        zhHost.querySelector('.acp-fold-collapse-btn').click();
        expect(zhHost.querySelector('.acp-fold-body')).toBeNull();

        // 4. Interactive multi-tab ask_question wizard (structured AskUserQuestion)
        zEmit(10, {
            type: 'tool_call',
            turn_id: 't-q',
            tool_call_id: 'tc-ask',
            title: 'AskUserQuestion',
            kind: 'other',
            status: 'in_progress',
            raw_input: {
                questions: [
                    {
                        header: 'Scope',
                        question: 'Which package should we update?',
                        options: [{ label: 'omtc' }, { label: 'omta' }],
                    },
                    {
                        header: 'Tests',
                        question: 'Run full tests?',
                        options: [{ label: 'Yes' }, { label: 'No' }],
                    },
                ],
            },
        });
        const wizard = zhHost.querySelector('.acp-q-wizard');
        expect(wizard).not.toBeNull();
        expect(wizard.querySelectorAll('.acp-q-tab')).toHaveLength(3); // Q1, Q2, Submit
        // Click first option on Q1 -> auto-advances to Q2
        wizard.querySelector('.acp-q-option').click();
        expect(zhHost.querySelectorAll('.acp-q-tab')[1].classList.contains('active')).toBe(true);
        // Click first option on Q2 -> auto-advances to Submit review tab
        zhHost.querySelector('.acp-q-option').click();
        const submitBtn = zhHost.querySelector('.acp-q-nav-btn.primary');
        expect(submitBtn.disabled).toBe(false);
        submitBtn.click();
        expect(zhSent.some(c => c.op === 'prompt' && c.text.includes('omtc') && c.text.includes('Yes'))).toBe(true);

        // 5. Non-blocking reconnect bar & restart-and-continue mode prompt
        let retried = false;
        zhView.setReconnectState({
            status: 'reconnecting',
            message: 'Connection lost',
            countdownSec: 4,
            onRetry: () => { retried = true; },
        });
        expect(zhHost.querySelector('.acp-reconnect-bar').hidden).toBe(false);
        expect(zhHost.querySelector('.acp-reconnect-left').textContent).toContain('4s');
        zhHost.querySelector('.acp-reconnect-retry-btn').click();
        expect(retried).toBe(true);
        zhView.setReconnectState(null);
        expect(zhHost.querySelector('.acp-reconnect-bar').hidden).toBe(true);

        zEmit(11, {
            type: 'permission_mode_restart_required',
            target_mode: 'yolo',
            message: 'Restart required',
        });
        expect(zhHost.querySelector('.acp-restart-bar').hidden).toBe(false);
        zhHost.querySelector('.acp-restart-btn.primary').click();
        expect(zhSent.some(c => c.op === 'restart_and_continue' && c.mode === 'yolo')).toBe(true);

        // 6. Fuzzy slash command matching
        zEmit(12, {
            type: 'available_commands',
            commands: [
                { name: 'goal', description: 'Run autonomous goal' },
                { name: 'compact', description: 'Compact context' },
            ],
        });
        const zta = zhHost.querySelector('.acp-composer-input');
        zta.value = '/gl';
        zta.dispatchEvent(new Event('input'));
        expect(zhHost.querySelector('.acp-slash-popup').hidden).toBe(false);
        expect(zhHost.querySelector('.acp-slash-name').textContent).toBe('/goal');
    });

    it('v5.5.0 R2: preserves wizard state on send failure, enforces payload/legacy-attachment guards, and fires ACP selection context menu', async () => {
        const selCalls = [];
        let allowSend = false;
        const r2Host = document.createElement('div');
        document.body.appendChild(r2Host);
        const r2View = new AcpSessionView(r2Host, {
            sessionId: 'acp-r2',
            sendCommand: () => allowSend,
            onSelectionContextMenu: (text, x, y, opts) => selCalls.push({ text, x, y, opts }),
        });
        const rEmit = (seq, event) => {
            r2View.handleWireEvent({ v: 1, seq, ts: Date.now(), event });
            r2View.render();
        };
        rEmit(1, { type: 'agent_status', state: 'idle' });
        rEmit(2, {
            type: 'tool_call',
            turn_id: 't-q-r2',
            tool_call_id: 'q-fail',
            title: 'ask_question',
            kind: 'other',
            status: 'in_progress',
            raw_input: {
                questions: [{
                    header: 'Confirm',
                    question: 'Proceed?',
                    options: [{ label: 'Yes' }, { label: 'No' }],
                }],
            },
        });
        r2Host.querySelector('.acp-q-option').click();
        const submitBtn = r2Host.querySelector('.acp-q-nav-btn.primary');
        submitBtn.click();
        await Promise.resolve();
        // Send failed -> wizard MUST NOT mark itself submitted!
        expect(r2Host.querySelector('.acp-q-nav-btn.primary')).not.toBeNull();
        expect(r2Host.querySelector('.acp-q-nav-btn.primary').disabled).toBe(false);
        allowSend = true;
        r2Host.querySelector('.acp-q-nav-btn.primary').click();
        await Promise.resolve();
        expect(r2Host.querySelector('.acp-q-wizard.is-submitted')).not.toBeNull();

        // Legacy omtc (attachments=false) rejects inline-only attachment without clearing draft
        r2View.pendingAttachments.push({
            id: 'att-inline',
            kind: 'image',
            name: 'shot.png',
            mime_type: 'image/png',
            path: null,
            data_b64: 'AAAA',
            uploading: false,
        });
        const okLegacy = await Promise.resolve(r2View._submitPrompt());
        expect(okLegacy).toBe(false);
        expect(r2View.pendingAttachments).toHaveLength(1);

        // Oversized inline payload (>1.5 MB) rejected without clearing draft
        rEmit(3, {
            type: 'session_ready',
            agent_id: 'claude',
            agent_name: 'Claude',
            capabilities: { attachments: true, queue: true },
        });
        r2View.pendingAttachments[0].data_b64 = 'A'.repeat(1_600_000);
        const okHuge = await Promise.resolve(r2View._submitPrompt());
        expect(okHuge).toBe(false);
        expect(r2View.pendingAttachments).toHaveLength(1);

        // Context menu on selected text inside ACP stream forwards text to onSelectionContextMenu
        rEmit(4, { type: 'agent_message_chunk', turn_id: 't-1', text: 'Check /etc/hosts and https://example.com' });
        const bodyEl = r2Host.querySelector('.acp-assistant-body');
        const range = document.createRange();
        range.selectNodeContents(bodyEl);
        const sel = window.getSelection();
        sel.removeAllRanges();
        sel.addRange(range);
        r2View.streamWrap.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true, clientX: 120, clientY: 220 }));
        expect(selCalls).toHaveLength(1);
        expect(selCalls[0].text).toContain('/etc/hosts');
        expect(selCalls[0].x).toBe(120);
        sel.removeAllRanges();
    });

    it('renders single-question ask_question in one view without tabs and recalls queued prompts on edit', async () => {
        const sent = [];
        const qHost = document.createElement('div');
        document.body.appendChild(qHost);
        const qView = new AcpSessionView(qHost, {
            sessionId: 'acp-q-edit',
            sendCommand: (cmd) => {
                sent.push(cmd);
                return true;
            },
        });
        const emit = (seq, event) => {
            qView.handleWireEvent({ v: 1, seq, ts: Date.now(), event });
            qView.render();
        };

        emit(1, {
            type: 'session_ready',
            agent_id: 'qoder',
            agent_name: 'Qoder',
            capabilities: { attachments: true, queue: true },
        });
        emit(2, { type: 'agent_status', state: 'idle' });
        expect(qHost.querySelector('[data-agent-icon="qoder"]')).not.toBeNull();

        // Single-question ask_question: no tablist / no 2-tab bar; select & submit in one view
        emit(3, {
            type: 'tool_call',
            turn_id: 't-single-q',
            tool_call_id: 'q-single',
            title: 'ask_question',
            kind: 'other',
            status: 'in_progress',
            raw_input: {
                questions: [{
                    header: 'CLI',
                    question: 'Which CLI?',
                    options: [{ label: 'Qoder CLI' }, { label: 'Other CLI' }],
                }],
            },
        });
        const singleWizard = qHost.querySelector('.acp-q-wizard.is-single');
        expect(singleWizard).not.toBeNull();
        expect(singleWizard.querySelectorAll('.acp-q-tab')).toHaveLength(0);
        expect(singleWizard.querySelector('.acp-q-nav-btn.primary').disabled).toBe(true);
        singleWizard.querySelector('.acp-q-option').click();
        expect(qHost.querySelectorAll('.acp-q-tab')).toHaveLength(0);
        const submitBtn = qHost.querySelector('.acp-q-nav-btn.primary');
        expect(submitBtn.disabled).toBe(false);
        submitBtn.click();
        await Promise.resolve();
        expect(sent.some((c) => c.op === 'prompt' && c.text.includes('Qoder CLI'))).toBe(true);

        // Queued prompt Edit button withdraws from queue and restores full text + attachments into composer
        emit(4, { type: 'agent_status', state: 'running' });
        const longPrompt = 'Full queued prompt body: ' + 'x'.repeat(620);
        emit(5, {
            type: 'queue_update',
            items: [{
                queue_id: 'q-101',
                text: longPrompt.slice(0, 512),
                full_text: longPrompt,
                attachments_count: 1,
                attachments: [{ kind: 'file', name: 'spec.md', path: '/tmp/spec.md', mime_type: 'text/markdown' }],
                delivery_unknown: false,
                created_at_ms: Date.now(),
            }],
        });
        expect(qHost.querySelector('.acp-queue-bar').hidden).toBe(false);
        const editBtn = qHost.querySelector('.acp-queue-edit-btn');
        expect(editBtn).not.toBeNull();
        const ta = qHost.querySelector('.acp-composer-input');
        ta.value = 'existing draft';
        editBtn.click();

        expect(sent.some((c) => c.op === 'cancel_queued' && c.queue_id === 'q-101')).toBe(true);
        expect(qHost.querySelector('.acp-queue-bar').hidden).toBe(true);
        expect(ta.value).toBe(`${longPrompt}\n\nexisting draft`);
        expect(qView.pendingAttachments).toHaveLength(1);
        expect(qView.pendingAttachments[0].name).toBe('spec.md');
    });

    it('keeps merged insert text visible and distinguishes an unanswered insert from a reply', () => {
        const host = document.createElement('div');
        document.body.appendChild(host);
        const view = new AcpSessionView(host, {
            sessionId: 'insert', lang: 'zh', sendCommand: () => true, getThemeMode: () => 'light',
        });
        const emit = (seq, event) => {
            view.handleWireEvent({ v: 1, seq, ts: 10000 + seq, event });
            view.render();
        };
        emit(0, { type: 'snapshot_begin', after_seq: 0, agent_id: 'antigravity', state: 'running' });
        emit(1, { type: 'user_message', turn_id: 't1', text: 'original' });
        emit(2, { type: 'agent_thought_chunk', turn_id: 't1', text: 'planning' });
        emit(3, { type: 'user_message', turn_id: 't1', text: 'first\n\nsecond', steering: true });
        emit(4, { type: 'turn_done', turn_id: 't1', stop_reason: 'end_turn' });
        expect(host.textContent).toContain('original');
        expect(host.textContent).toContain('first\n\nsecond');
        expect(view.items.at(-1).kind).toBe('system');
        emit(5, { type: 'agent_status', state: 'resuming' });
        view.textarea.value = 'draft';
        expect(view._submitPrompt()).toBe(false);
        expect(view.textarea.value).toBe('draft');
        view.destroy();
    });

    it('suppresses Antigravity duplicate plain-text ask_question echo while preserving real assistant prose', () => {
        const host = document.createElement('div');
        document.body.appendChild(host);
        const view = new AcpSessionView(host, {
            sessionId: 'acp-agy-q-dedup',
            lang: 'zh',
            sendCommand: () => true,
            getThemeMode: () => 'light',
        });
        const emit = (seq, event, ts = 1797254358000) => {
            view.handleWireEvent({ v: 1, seq, ts, event });
            view.render();
        };

        emit(0, { type: 'snapshot_begin', after_seq: 0, agent_id: 'antigravity', agent_name: 'Antigravity', state: 'running' });
        emit(1, { type: 'user_message', turn_id: 't1', text: '建一下仓库' });
        emit(2, {
            type: 'tool_call',
            turn_id: 't1',
            tool_call_id: 'tc-ask-1',
            title: 'ask_question',
            status: 'completed',
            raw_input: {
                questions: [
                    {
                        question: 'GitHub 仓库可见性设为私有还是公开？',
                        options: ['(Recommended) Private（私有仓库）', 'Public（公开仓库）'],
                    },
                    {
                        question: '是否需要初始化仓库文件？',
                        options: [
                            '(Recommended) 仅初始化 README.md',
                            '保持完全空白',
                        ],
                    },
                ],
            },
        });
        // Antigravity also streams a plain-text rendering of the exact same questions.
        emit(3, {
            type: 'agent_message_chunk',
            turn_id: 't1',
            text: 'GitHub 仓库可见性设为私有还是公开？\n- [1] (Recommended) Private（私有仓库）\n- [2] Public（公开仓库）\n是否需要初始化仓库文件?\n- [1] (Recommended) 仅初始化 README.md\n- [2] 保持完全空白',
        });
        emit(4, { type: 'turn_done', turn_id: 't1', duration_ms: 19800 });

        expect(host.querySelectorAll('.acp-q-wizard')).toHaveLength(1);
        expect(host.querySelectorAll('.acp-assistant-card')).toHaveLength(0);
        expect(host.querySelector('.acp-q-wizard > .acp-msg-meta')?.textContent).toContain('19.8s');

        // A real non-echo assistant message after a structured question must NOT be hidden.
        emit(5, { type: 'user_message', turn_id: 't2', text: '1. Private\n2. README' });
        emit(6, {
            type: 'tool_call',
            turn_id: 't2',
            tool_call_id: 'tc-ask-2',
            title: 'ask_question',
            status: 'completed',
            raw_input: {
                questions: [{ question: '继续吗？', options: ['继续', '取消'] }],
            },
        });
        emit(7, {
            type: 'agent_message_chunk',
            turn_id: 't2',
            text: '补充说明：当前目录已有未提交改动，请确认后再继续。',
        });
        emit(8, { type: 'turn_done', turn_id: 't2', duration_ms: 1200 });

        expect(host.querySelectorAll('.acp-assistant-card')).toHaveLength(1);
        expect(host.querySelector('.acp-assistant-card').textContent).toContain('当前目录已有未提交改动');
    });

    it('renders Codex sandbox:/ links as clickable file links and expands partial ACP selections for URLs and omtc-verified paths', async () => {
        expect(parseSafeFileUrl('sandbox:/mnt/data/iDroid-v0.7.1-tray-perf-arm64.apk')).toEqual({
            path: '/mnt/data/iDroid-v0.7.1-tray-perf-arm64.apk',
            line: null,
            endLine: null,
            raw: 'sandbox:/mnt/data/iDroid-v0.7.1-tray-perf-arm64.apk',
        });
        expect(parseSafeFileUrl('sandbox:///home/u/app.rs#L12-L20')).toEqual({
            path: '/home/u/app.rs',
            line: 12,
            endLine: 20,
            raw: 'sandbox:///home/u/app.rs#L12-L20',
        });
        expect(parseSafeFileUrl('sandbox:/home/u/app.rs:42')).toEqual({
            path: '/home/u/app.rs',
            line: 42,
            endLine: null,
            raw: 'sandbox:/home/u/app.rs:42',
        });
        expect(parseSafeFileUrl('sandbox://evil.example/etc/passwd')).toBeNull();
        expect(isSafeExternalUrl('sandbox:/mnt/data/a.apk')).toBe(false);

        const opened = [];
        const mdHost = document.createElement('div');
        document.body.appendChild(mdHost);
        mdHost.appendChild(renderSafeMarkdown(
            '[直接下载 APK（22.4 MB）](sandbox:/mnt/data/iDroid-v0.7.1-tray-perf-arm64.apk)\n\n`~/worktrees/idroid/oneplus-v07/build/apk/idroid.apk`\n\n`https://github.com/oh-my-term/release-omta/releases/tag/v5.8.1`',
            { openFilePath: (p, l, e) => opened.push({ p, l, e }) },
        ));
        const link = mdHost.querySelector('a.acp-file-link');
        expect(link).not.toBeNull();
        expect(link.textContent).toBe('直接下载 APK（22.4 MB）');
        expect(link.dataset.filePath).toBe('/mnt/data/iDroid-v0.7.1-tray-perf-arm64.apk');
        link.click();
        expect(opened).toEqual([{ p: '/mnt/data/iDroid-v0.7.1-tray-perf-arm64.apk', l: null, e: null }]);

        // Partial path selection expands to the full token
        const codes = mdHost.querySelectorAll('code');
        const pathNode = codes[0].firstChild;
        const pathRange = document.createRange();
        const rawPathText = pathNode.textContent;
        const pStart = rawPathText.indexOf('/oneplus-v07/bu');
        pathRange.setStart(pathNode, pStart);
        pathRange.setEnd(pathNode, pStart + '/oneplus-v07/bu'.length);
        const sel = window.getSelection();
        sel.removeAllRanges();
        sel.addRange(pathRange);
        const pathCtx = extractAcpSelectionContext(sel, mdHost);
        expect(pathCtx.text).toBe('/oneplus-v07/bu');
        expect(pathCtx.expandedText).toBe('~/worktrees/idroid/oneplus-v07/build/apk/idroid.apk');

        // Partial URL selection recovers the full overlapping URL
        const urlNode = codes[1].firstChild;
        const urlRange = document.createRange();
        const rawUrlText = urlNode.textContent;
        const uStart = rawUrlText.indexOf('release-omta/rel');
        urlRange.setStart(urlNode, uStart);
        urlRange.setEnd(urlNode, uStart + 'release-omta/rel'.length);
        sel.removeAllRanges();
        sel.addRange(urlRange);
        const urlCtx = extractAcpSelectionContext(sel, mdHost);
        expect(urlCtx.text).toBe('release-omta/rel');
        expect(urlCtx.overlappingUrls).toEqual(['https://github.com/oh-my-term/release-omta/releases/tag/v5.8.1']);
        sel.removeAllRanges();

        // Only ambiguous selections require a device probe.
        const TerminalHarness = fragmentClass(readSource('js/terminal.js'));
        const probes = [];
        const openedFiles = [];
        let probeResponder = () => ({ status: 'ok', data: 'application/octet-stream' });
        const app = new TerminalHarness();
        app.sessions = [{ id: 's1', cwd: '/home/u/code/idroid' }];
        app.escHtml = (v) => String(v);
        app._terminalT = (k, vars) => (vars?.preview ? k + ':' + vars.preview : k);
        app._terminalTHtml = (k) => k;
        app._hideTerminalSelectionOverlay = () => {};
        app._fileSurfaceWs = () => ({ readyState: 1 });
        app._openAcpFileLink = (sid, p, l, e) => openedFiles.push({ sid, p, l, e });
        globalThis.WebSocket = { OPEN: 1 };
        window.__omtAcpView = { parseSafeFileUrl };
        app._fileSend = (msg, cb) => {
            probes.push(msg);
            cb(probeResponder(msg));
            return 'req-1';
        };

        // A path with an explicit prefix can be offered synchronously.
        app._showAcpSelectionMenu('s1', '/oneplus-v07/bu', 50, 60, {
            desktop: true,
            expandedText: '~/worktrees/idroid/oneplus-v07/build/apk/idroid.apk',
        });
        expect(probes).toHaveLength(0);
        const viewBtn = document.querySelector('#terminalSelectionViewFiles');
        expect(viewBtn).not.toBeNull();
        expect(viewBtn.title).toBe('~/worktrees/idroid/oneplus-v07/build/apk/idroid.apk');
        viewBtn.click();
        expect(openedFiles).toEqual([{
            sid: 's1',
            p: '~/worktrees/idroid/oneplus-v07/build/apk/idroid.apk',
            l: null,
            e: null,
        }]);

        app._showAcpSelectionMenu('s1', '方案', 50, 60, {linkFilePath: './docs/功能.md'});
        expect(document.querySelector('#terminalSelectionViewFiles')).not.toBeNull();
        expect(probes).toHaveLength(0);

        // 2. Non-existent path rejected by omtc -> View in Files is NOT shown
        probeResponder = () => ({ status: 'error', message: 'No such file or directory (os error 2)' });
        app._showAcpSelectionMenu('s1', '/oneplus-v07/bu', 50, 60, {
            desktop: true,
            expandedText: '/nonexistent/fake/path',
        });
        await Promise.resolve();
        expect(document.querySelector('#terminalSelectionViewFiles')).toBeNull();

        // 3. Partial URL selection shows Open Link & Copy Link for full URL while keeping Copy for selection
        app._showAcpSelectionMenu('s1', 'release-omta/rel', 50, 60, {
            desktop: true,
            overlappingUrls: ['https://github.com/oh-my-term/release-omta/releases/tag/v5.8.1'],
        });
        expect(document.querySelector('#terminalSelectionOpenLink')?.title)
            .toBe('https://github.com/oh-my-term/release-omta/releases/tag/v5.8.1');
        expect(document.querySelector('#terminalSelectionCopyLink')?.title)
            .toBe('https://github.com/oh-my-term/release-omta/releases/tag/v5.8.1');
        expect(document.querySelector('#terminalSelectionCopy')?.hidden).toBe(false);
        document.querySelector('#terminalSelectionMenu')?.remove();
        delete window.__omtAcpView;
    });

    it('detects @paths, links, and files inside multi-word selections, at right-click/long-press points, and offers open/dir/copy actions', async () => {
        // 1. Multi-word prose containing @~/.config/feg/rds/crm.ini (exact field scenario) + CJK glued prefix + false positives
        const paths = extractAcpPathsFromText(
            'fpilot_finance 这个账号的权限你可以通过 @~/.config/feg/rds/crm.ini 授予吗啊？ 看看~/notes/a.md 别误判 alice@example.com github.com 23/30 v5.11.5',
        );
        expect(paths.map(p => p.path)).toEqual(['~/.config/feg/rds/crm.ini', '~/notes/a.md']);

        // 2. Right-click without selection on <a> link, file link, or inline code path; prose without link/path stays untouched
        const host = document.createElement('div');
        document.body.appendChild(host);
        const selCalls = [];
        const view = new AcpSessionView(host, {
            sessionId: 'acp-ctx-point',
            sendCommand: () => true,
            onSelectionContextMenu: (text, x, y, opts) => selCalls.push({ text, x, y, opts }),
        });
        view.handleWireEvent({
            v: 1,
            seq: 1,
            ts: Date.now(),
            event: {
                type: 'user_message',
                turn_id: 't-1',
                text: 'fpilot_finance 这个账号的权限你可以通过 @~/.config/feg/rds/crm.ini 授予吗啊？',
            },
        });
        view.handleWireEvent({
            v: 1,
            seq: 2,
            ts: Date.now(),
            event: {
                type: 'agent_message_chunk',
                turn_id: 't-1',
                text: '查看 [文档](https://example.com/docs) 与 [配置](./config/app.toml) 或 `~/.config/feg/rds/crm.ini` 普通文本。',
            },
        });
        view.render();

        // 2a. Selecting the entire user bubble sentence extracts @~/.config/feg/rds/crm.ini
        const userBody = host.querySelector('.acp-user-body');
        const sel = window.getSelection();
        const fullRange = document.createRange();
        fullRange.selectNodeContents(userBody);
        sel.removeAllRanges();
        sel.addRange(fullRange);
        const ctxMenuEv = new MouseEvent('contextmenu', { bubbles: true, cancelable: true, clientX: 90, clientY: 110 });
        userBody.dispatchEvent(ctxMenuEv);
        expect(ctxMenuEv.defaultPrevented).toBe(true);
        expect(selCalls).toHaveLength(1);
        expect(selCalls[0].opts.fileCandidates.map(c => c.path)).toContain('~/.config/feg/rds/crm.ini');
        sel.removeAllRanges();

        // 2b. Right-click directly on external <a> link without selection
        const links = host.querySelectorAll('.acp-assistant-body a');
        const extEv = new MouseEvent('contextmenu', { bubbles: true, cancelable: true, clientX: 40, clientY: 60 });
        links[0].dispatchEvent(extEv);
        expect(extEv.defaultPrevented).toBe(true);
        expect(selCalls).toHaveLength(2);
        expect(selCalls[1].opts.fromPoint).toBe(true);
        expect(selCalls[1].opts.overlappingUrls).toEqual(['https://example.com/docs']);

        // 2c. Right-click directly on file <a> link without selection
        const fileLinkEv = new MouseEvent('contextmenu', { bubbles: true, cancelable: true, clientX: 45, clientY: 65 });
        links[1].dispatchEvent(fileLinkEv);
        expect(fileLinkEv.defaultPrevented).toBe(true);
        expect(selCalls).toHaveLength(3);
        expect(selCalls[2].opts.fromPoint).toBe(true);
        expect(selCalls[2].opts.linkFilePath).toBe('./config/app.toml');

        // 2d. Right-click directly on inline <code> path without selection
        const codeEl = host.querySelector('.acp-assistant-body code');
        const codeEv = new MouseEvent('contextmenu', { bubbles: true, cancelable: true, clientX: 50, clientY: 70 });
        codeEl.dispatchEvent(codeEv);
        expect(codeEv.defaultPrevented).toBe(true);
        expect(selCalls).toHaveLength(4);
        expect(selCalls[3].opts.fromPoint).toBe(true);
        expect(selCalls[3].opts.fileCandidates[0].path).toBe('~/.config/feg/rds/crm.ini');

        // 2e. Right-click on plain empty container without link/file does NOT prevent default
        const plainEv = new MouseEvent('contextmenu', { bubbles: true, cancelable: true, clientX: 5, clientY: 5 });
        view.streamWrap.dispatchEvent(plainEv);
        expect(plainEv.defaultPrevented).toBe(false);
        expect(selCalls).toHaveLength(4);

        // 2f. Touch long-press on a link fires menu after 500ms and suppresses trailing click
        vi.useFakeTimers();
        try {
            const touchStart = new Event('touchstart', { bubbles: true });
            Object.defineProperty(touchStart, 'touches', { value: [{ clientX: 40, clientY: 60 }] });
            links[0].dispatchEvent(touchStart);
            vi.advanceTimersByTime(510);
            expect(selCalls).toHaveLength(5);
            expect(selCalls[4].opts.desktop).toBe(false);
            expect(selCalls[4].opts.fromPoint).toBe(true);
            expect(selCalls[4].opts.overlappingUrls).toEqual(['https://example.com/docs']);
            const clickEv = new MouseEvent('click', { bubbles: true, cancelable: true });
            links[0].dispatchEvent(clickEv);
            expect(clickEv.defaultPrevented).toBe(true);
        } finally {
            vi.useRealTimers();
        }
        view.destroy();
        host.remove();

        // 3. _showAcpSelectionMenu renders Open in Files + Open folder + Copy path (and keeps URL actions alongside file actions)
        const TerminalHarness = fragmentClass(readSource('js/terminal.js'));
        const openedFiles = [];
        const copied = [];
        const app = new TerminalHarness();
        app.sessions = [{ id: 's1', cwd: '/home/u/work' }];
        app.escHtml = (v) => String(v);
        app._terminalT = (k, vars) => (vars?.preview ? `${k}:${vars.preview}` : (vars?.count ? `${k}:${vars.count}` : k));
        app._terminalTHtml = (k) => k;
        app._hideTerminalSelectionOverlay = () => {};
        app._openAcpFileLink = (sid, p, l, e) => openedFiles.push({ sid, p, l, e });
        app.showToast = () => {};
        app.t = (k) => k;
        window.__omtAcpView = { parseSafeFileUrl, extractAcpPathsFromText, extractAcpPointContext };
        const prevBridge = window.__omtShellBridge;
        window.__omtShellBridge = {
            writeClipboardText: (_w, _i, { text }) => { copied.push(text); return Promise.resolve(); },
        };
        try {
            // 3a. Multi-word selection with @path AND URL shows both link and file+dir+copy-path actions
            app._showAcpSelectionMenu(
                's1',
                '检查 @~/.config/feg/rds/crm.ini 和 https://example.com/docs',
                50,
                60,
                {
                    desktop: true,
                    overlappingUrls: ['https://example.com/docs'],
                    fileCandidates: [{ path: '~/.config/feg/rds/crm.ini', line: null, endLine: null }],
                },
            );
            expect(document.querySelector('#terminalSelectionCopy')?.hidden).toBe(false);
            expect(document.querySelector('#terminalSelectionOpenLink')?.title).toBe('https://example.com/docs');
            expect(document.querySelector('#terminalSelectionCopyLink')?.title).toBe('https://example.com/docs');
            expect(document.querySelector('#terminalSelectionViewFiles')?.title).toBe('~/.config/feg/rds/crm.ini');
            const dirBtn = document.querySelector('#terminalSelectionOpenDir');
            expect(dirBtn?.title).toBe('~/.config/feg/rds/');
            dirBtn.click();
            expect(openedFiles).toEqual([{ sid: 's1', p: '~/.config/feg/rds/', l: null, e: null }]);

            // 3b. Point-hit on a single file hides redundant Copy and exposes Copy path
            app._showAcpSelectionMenu('s1', '~/.config/feg/rds/crm.ini', 50, 60, {
                desktop: true,
                fromPoint: true,
                fileCandidates: [{ path: '~/.config/feg/rds/crm.ini', line: null, endLine: null }],
            });
            expect(document.querySelector('#terminalSelectionCopy')?.hidden).toBe(true);
            const copyPathBtn = document.querySelector('#terminalSelectionCopyPath');
            expect(copyPathBtn?.title).toBe('~/.config/feg/rds/crm.ini');
            copyPathBtn.click();
            expect(copied).toEqual(['~/.config/feg/rds/crm.ini']);

            // 3c. Multiple paths in one selection show count actions and copy all paths
            app._showAcpSelectionMenu('s1', '对比 ~/.config/a.ini 和 ~/.config/b.ini', 50, 60, {
                desktop: true,
                fileCandidates: [
                    { path: '~/.config/a.ini', line: null, endLine: null },
                    { path: '~/.config/b.ini', line: null, endLine: null },
                ],
            });
            expect(document.querySelector('#terminalSelectionViewFiles')?.textContent).toBe('view_in_files_count:2');
            document.querySelector('#terminalSelectionCopyPath').click();
            const copyPathSub = document.querySelector('#terminalSelectionCopySubmenu');
            expect(copyPathSub).not.toBeNull();
            expect([...copyPathSub.querySelectorAll('[data-copy-item]')].map(el => el.textContent))
                .toEqual(['~/.config/a.ini', '~/.config/b.ini']);
            copyPathSub.querySelector('[data-copy-all]').click();
            expect(copied.at(-1)).toBe('~/.config/a.ini\n~/.config/b.ini');
        } finally {
            document.querySelector('#terminalSelectionCopySubmenu')?.remove();
            document.querySelector('#terminalSelectionMenu')?.remove();
            window.__omtShellBridge = prevBridge;
            delete window.__omtAcpView;
        }
    });

    it('renders GFM markdown tables directly following a paragraph line, handles inline code pipes and alignments', () => {
        const md = [
            '**验证结果**',
            '| 方向 | 结果 | 备注 |',
            '|:---|:---:|---:|',
            '| linux-client(trusted) → demo-server:22 | ✓ 通 | `a | b` |',
            '| mbp(trusted) → demo-server:22 | ✓ 通 | escaped \\| pipe |',
            '**最终状态**',
            '- demo-server: ok',
        ].join('\n');
        const frag = renderSafeMarkdown(md);
        const host = document.createElement('div');
        host.appendChild(frag);
        const p = host.querySelector('p.acp-md-p');
        expect(p?.textContent).toBe('验证结果');
        const table = host.querySelector('table.acp-md-table');
        expect(table).not.toBeNull();
        const ths = [...table.querySelectorAll('thead th')];
        expect(ths.map(el => el.textContent)).toEqual(['方向', '结果', '备注']);
        expect(ths.map(el => el.style.textAlign)).toEqual(['left', 'center', 'right']);
        const rows = [...table.querySelectorAll('tbody tr')];
        expect(rows).toHaveLength(2);
        const row0Cells = [...rows[0].querySelectorAll('td')];
        expect(row0Cells.map(el => el.textContent)).toEqual([
            'linux-client(trusted) → demo-server:22',
            '✓ 通',
            'a | b',
        ]);
        expect(row0Cells[2].querySelector('code')?.textContent).toBe('a | b');
        const row1Cells = [...rows[1].querySelectorAll('td')];
        expect(row1Cells[2].textContent).toBe('escaped | pipe');
        expect(host.querySelector('ul li')?.textContent).toBe('demo-server: ok');
    });

    it('allows resuming or forking historical sessions in place when ACP session exits unexpectedly', () => {
        const sent = [];
        const exHost = document.createElement('div');
        document.body.appendChild(exHost);
        const exView = new AcpSessionView(exHost, {
            sessionId: 'acp-exited-1',
            sendCommand: (cmd) => { sent.push(cmd); return true; },
        });
        const emit = (seq, event) => {
            exView.handleWireEvent({ v: 1, seq, ts: Date.now(), event });
            exView.render();
        };
        emit(1, {
            type: 'session_ready',
            agent_id: 'codex',
            agent_name: 'Codex',
            acp_session_id: 'agent-sid-99',
            cwd: '/repo',
            capabilities: { load_session: true, list_sessions: true, fork_session: true },
        });
        emit(2, { type: 'agent_status', state: 'exited', exit_code: 137 });

        const bar = exHost.querySelector('.acp-exited-bar');
        expect(bar.hidden).toBe(false);
        expect(bar.textContent).toContain('137');
        expect(exHost.querySelector('.acp-composer-input').disabled).toBe(true);

        // One-click Resume & Fork from the exited recovery bar
        exHost.querySelector('.acp-exited-resume-btn').click();
        expect(sent.at(-1)).toEqual({
            op: 'load_session',
            session_id: 'agent-sid-99',
            cwd: '/repo',
            fork: false,
        });
        exHost.querySelector('.acp-exited-fork-btn').click();
        expect(sent.at(-1)).toEqual({
            op: 'load_session',
            session_id: 'agent-sid-99',
            cwd: '/repo',
            fork: true,
        });

        // History popover also enables Resume for the current exited session ID
        exHost.querySelector('.acp-exited-history-btn').click();
        expect(sent.at(-1)).toEqual({ op: 'list_sessions' });
        emit(3, {
            type: 'session_list_result',
            sessions: [{ session_id: 'agent-sid-99', title: 'Prior work', cwd: '/repo' }],
            supports_list: true,
            supports_load: true,
            supports_fork: true,
        });
        const resumeBtn = exHost.querySelector('.acp-history-item .acp-popover-btn.is-primary');
        expect(resumeBtn).not.toBeNull();
        expect(resumeBtn.disabled).toBe(false);

        // Once revived, session_ready restores idle state, hides exited bar, and unlocks composer
        emit(4, {
            type: 'session_ready',
            agent_id: 'codex',
            agent_name: 'Codex',
            acp_session_id: 'agent-sid-100',
            cwd: '/repo',
            capabilities: { load_session: true, list_sessions: true, fork_session: true },
        });
        expect(exView.agentState).toBe('idle');
        expect(bar.hidden).toBe(true);
        expect(exHost.querySelector('.acp-composer-input').disabled).toBe(false);
    });

    it('renders Codex Fast mode toggle in composer footer & model menu and supports /fast command', () => {
        const sent = [];
        const fastHost = document.createElement('div');
        document.body.appendChild(fastHost);
        const fastView = new AcpSessionView(fastHost, {
            sessionId: 'acp-codex-fast',
            agentId: 'codex',
            sendCommand: (cmd) => { sent.push(cmd); return true; },
        });
        const emit = (seq, event) => {
            fastView.handleWireEvent({ v: 1, seq, ts: Date.now(), event });
            fastView.render();
        };
        emit(1, {
            type: 'session_ready',
            agent_id: 'codex',
            agent_name: 'Codex',
            acp_session_id: 'codex-sid-1',
            cwd: '/repo',
            config_options: [
                { id: 'model', category: 'model', type: 'select', currentValue: 'gpt-5.4', options: [{ value: 'gpt-5.4', name: '5.4' }] },
                { id: 'reasoning_effort', category: 'thought_level', type: 'select', currentValue: 'medium', options: [{ value: 'medium', name: 'Medium' }] },
                {
                    id: 'fast-mode',
                    name: 'Fast mode',
                    description: '1.5x speed, increased usage',
                    category: 'speed',
                    type: 'select',
                    currentValue: 'off',
                    options: [
                        { value: 'off', name: 'Off' },
                        { value: 'on', name: 'On' },
                    ],
                },
            ],
        });
        emit(2, { type: 'agent_status', state: 'idle' });

        const fastBtn = fastHost.querySelector('.acp-fast-mode-btn');
        expect(fastBtn).not.toBeNull();
        expect(fastBtn.hidden).toBe(false);
        expect(fastBtn.textContent).toBe('');
        expect(fastBtn.getAttribute('aria-label')).toBeTruthy();
        expect(fastBtn.classList.contains('is-active')).toBe(false);

        // One-click footer toggle enables fast-mode via set_config
        fastBtn.click();
        expect(sent.at(-1)).toEqual({ op: 'set_config', config_id: 'fast-mode', value: 'on' });
        expect(fastBtn.classList.contains('is-active')).toBe(false);
        const confirmSpeed = (seq, currentValue, on = 'on') => emit(seq, {
            type: 'config_update',
            config_options: [{ id: 'fast-mode', type: 'select', category: 'speed', currentValue,
                options: [{ value: 'off' }, { value: on }] }],
        });
        confirmSpeed(3, 'on');
        expect(fastView.configOptions[0].currentValue).toBe('on');
        expect(fastBtn.classList.contains('is-active')).toBe(true);

        // Model popover renders speed toggle row reflecting active state
        fastHost.querySelector('.acp-model-ctx-btn').click();
        const menuRow = fastHost.querySelector('.acp-speed-option[data-speed-id="fast-mode"]');
        expect(menuRow).not.toBeNull();
        expect(menuRow.getAttribute('aria-checked')).toBe('true');
        menuRow.click();
        expect(sent.at(-1)).toEqual({ op: 'set_config', config_id: 'fast-mode', value: 'off' });
        confirmSpeed(4, 'off', 'fast');
        expect(fastBtn.classList.contains('is-active')).toBe(false);
        fastBtn.click();
        expect(sent.at(-1).value).toBe('fast');

        // Slash autocomplete includes /fast and submitting `/fast on` toggles without sending a prompt turn
        const ta = fastHost.querySelector('.acp-composer-input');
        ta.value = '/fa';
        ta.setSelectionRange(3, 3);
        ta.dispatchEvent(new Event('input'));
        expect(fastHost.querySelector('.acp-slash-popup').hidden).toBe(false);
        expect(fastHost.querySelector('.acp-slash-popup').textContent).toContain('/fast');

        ta.value = '/fast on';
        const handled = fastView._submitPrompt();
        expect(handled).toBe(true);
        expect(sent.at(-1)).toEqual({ op: 'set_config', config_id: 'fast-mode', value: 'fast' });
        expect(ta.value).toBe('');
    });

    it('applies omtc capabilities from snapshot_begin, avoids false upgrade error during cache preview, and retries stalled sync', async () => {
        vi.useFakeTimers();
        try {
            const syncHost = document.createElement('div');
            document.body.appendChild(syncHost);
            const sent = [];
            const toasts = [];
            const syncView = new AcpSessionView(syncHost, {
                sessionId: 'sess-sync-watchdog',
                session: { id: 'sess-sync-watchdog', agent_id: 'antigravity', agent_name: 'Antigravity', cwd: '/repo' },
                sendCommand: (cmd) => {
                    sent.push(cmd);
                    return true;
                },
                showToast: (msg) => toasts.push(msg),
                t: (k) => k,
            });

            // 1. Cache preview showing running_tool must NOT emit false "upgrade omtc" error
            //    and must NOT trigger silent agent reload before live sync settles.
            const previewShown = syncView._showCachePreview({
                historyEpoch: 'ep-cache-1',
                lastSeq: 50,
                localFloor: 49,
                historyFloor: 0,
                events: [
                    { v: 1, seq: 49, ts: 1700000000001, event: { type: 'user_message', turn_id: 't1', text: 'Working?' } },
                    { v: 1, seq: 50, ts: 1700000000002, event: { type: 'agent_status', state: 'running_tool' } },
                ],
            });
            expect(previewShown).toBe(true);
            syncView.acpSessionId = 'agent-sid-cache';
            syncView._renderHistoryButton();
            expect(sent.some(c => c.op === 'load_session')).toBe(false);

            const ta = syncHost.querySelector('.acp-composer-input');
            ta.value = 'Status update';
            ta.dispatchEvent(new Event('input'));
            const sendBtn = syncHost.querySelector('.acp-send-btn');
            expect(sendBtn.title).toBe('Connecting to device…');
            expect(syncView._submitPrompt()).toBe(false);
            expect(syncView.items.some(it => it.kind === 'banner' && String(it.text).includes('Upgrade omtc'))).toBe(false);
            expect(toasts).toContain('Connecting to device…');

            // 2. Sync watchdog retries op:'sync' if snapshot_begin does not arrive within 4s.
            sent.length = 0;
            await syncView.sendHistorySync();
            expect(sent.filter(c => c.op === 'sync')).toHaveLength(1);
            const firstSyncId = sent[0].sync_request_id;
            await vi.advanceTimersByTimeAsync(4100);
            expect(sent.filter(c => c.op === 'sync')).toHaveLength(2);
            expect(sent.at(-1).sync_request_id).not.toBe(firstSyncId);

            // 3. snapshot_begin carrying capabilities unlocks mid-turn queue immediately (even without session_ready).
            const activeSyncId = sent.at(-1).sync_request_id;
            syncView.handleWireEvent({
                v: 1,
                seq: 0,
                ts: 1700000005000,
                event: {
                    type: 'snapshot_begin',
                    sync_request_id: activeSyncId,
                    after_seq: 50,
                    first_seq: 51,
                    latest_seq: 50,
                    history_epoch: 'ep-cache-1',
                    history_paged: true,
                    history_floor: 1,
                    state: 'running_tool',
                    capabilities: { attachments: true, queue: true, load_session: true, list_sessions: true, fork_session: true },
                },
            });
            syncView.handleWireEvent({
                v: 1,
                seq: 0,
                ts: 1700000005001,
                event: {
                    type: 'snapshot_end',
                    sync_request_id: activeSyncId,
                    latest_seq: 50,
                    history_epoch: 'ep-cache-1',
                    state: 'running_tool',
                },
            });
            syncView.render();
            expect(syncView.omtcCapabilities.queue).toBe(true);
            expect(sendBtn.disabled).toBe(false);
            expect(syncView._submitPrompt()).toBe(true);
            expect(sent.at(-1)).toMatchObject({ op: 'prompt', text: 'Status update', delivery: 'queue' });

            // Watchdog stays cleared after snapshot_begin arrived.
            const syncCountAfter = sent.filter(c => c.op === 'sync').length;
            await vi.advanceTimersByTimeAsync(15000);
            expect(sent.filter(c => c.op === 'sync')).toHaveLength(syncCountAfter);

            // 4. A stalled IndexedDB subscriptionCheckpoint must never block sendHistorySync past 150ms.
            syncView._historyCache = {
                subscriptionCheckpoint: () => new Promise(() => {}),
            };
            const pendingSync = syncView.sendHistorySync();
            await vi.advanceTimersByTimeAsync(160);
            expect(await pendingSync).toBe(true);
            expect(sent.filter(c => c.op === 'sync')).toHaveLength(syncCountAfter + 1);
            syncView.destroy();
        } finally {
            vi.useRealTimers();
        }
    });
});

describe('ACP local drafts and state', () => {
    it('restores unsent text only for its own session and clears it only after successful send', async () => {
        let sent = false;
        const open = key => new AcpSessionView(document.createElement('div'), {
            sessionId: 'd~s', session: { agent_state: 'idle' }, draftKey: key,
            historyCache: null, sendCommand: () => sent,
        });
        const key = 'test.acp.draft';
        const first = open(key);
        first.textarea.value = '  第一行\n第二行 ';
        first.textarea.dispatchEvent(new Event('input'));
        first.destroy();
        const other = open(key + '.other');
        expect(other.textarea.value).toBe('');
        other.destroy();
        const restored = open(key);
        expect(restored.textarea.value).toBe('  第一行\n第二行 ');
        await restored._submitPrompt();
        expect(localStorage.getItem(key)).toBe('  第一行\n第二行 ');
        sent = true;
        await restored._submitPrompt();
        // Draft stays preserved until ACK arrives
        expect(localStorage.getItem(key)).toBe('  第一行\n第二行 ');
        expect(restored.composerInner.classList.contains('is-sending')).toBe(true);
        restored.handleWireEvent({
            v: 1, seq: 1, ts: 1,
            event: { type: 'user_message', client_req_id: restored._sendingPrompt.reqId, text: '第一行\n第二行' },
        });
        expect(localStorage.getItem(key)).toBeNull();
        expect(restored.composerInner.classList.contains('is-sending')).toBe(false);
        restored.destroy();
    });

    it('restores unsent image and file attachments per session and clears them only after send', async () => {
        const { AcpDraftAttachmentStore } = await import('../acp_history_cache.js');
        const store = new AcpDraftAttachmentStore(null);
        let sent = false;
        const open = (key) => new AcpSessionView(document.createElement('div'), {
            sessionId: 'd~s',
            session: { agent_state: 'idle' },
            draftKey: key,
            draftStore: store,
            historyCache: null,
            uploadAttachment: async (file) => ({ path: `/tmp/${file.name}` }),
            sendCommand: () => sent,
        });
        const key = 'test.acp.draft.attachments';
        const imgFile = new File([new Uint8Array([137, 80, 78, 71])], 'shot.png', { type: 'image/png' });
        const docFile = new File(['hello draft'], 'notes.txt', { type: 'text/plain' });

        const first = open(key);
        await first._handlePickedFiles([imgFile, docFile]);
        expect(first.pendingAttachments).toHaveLength(2);
        first.destroy();

        const other = open(key + '.other');
        await new Promise((r) => setTimeout(r, 0));
        expect(other.pendingAttachments).toHaveLength(0);
        other.destroy();

        const restored = open(key);
        await vi.waitFor(() => expect(restored.pendingAttachments).toHaveLength(2));
        expect(restored.pendingAttachments.map((a) => [a.kind, a.name])).toEqual([
            ['image', 'shot.png'],
            ['file', 'notes.txt'],
        ]);
        expect(restored.pendingAttachments[0].file).toBeTruthy();
        expect(restored.pendingAttachments[1].file).toBeTruthy();
        expect(restored.attachPreview.hidden).toBe(false);

        // Failed send keeps cached draft attachments intact.
        await restored._submitPrompt();
        expect(restored.pendingAttachments).toHaveLength(2);
        expect(await store.load(key)).toHaveLength(2);

        // Successful send keeps attachments visible in sending state until ACK clears both UI and store.
        sent = true;
        await restored._submitPrompt();
        expect(restored.composerInner.classList.contains('is-sending')).toBe(true);
        expect(restored.pendingAttachments).toHaveLength(2);
        restored.handleWireEvent({
            v: 1, seq: 1, ts: 1,
            event: { type: 'user_message', client_req_id: restored._sendingPrompt.reqId, text: '' },
        });
        expect(restored.pendingAttachments).toHaveLength(0);
        await vi.waitFor(async () => expect(await store.load(key)).toHaveLength(0));
        restored.destroy();
    });

    it('keeps a dedicated fixed-height working slot outside the message stream across idle and running turns', () => {
        const host = document.createElement('div');
        const v = new AcpSessionView(host, {
            sessionId: 'd~s',
            session: { agent_state: 'idle' },
            historyCache: null,
            sendCommand: () => true,
        });
        expect(v.workingSlot).toBeTruthy();
        expect(v.streamStage.contains(v.workingSlot)).toBe(true);
        expect(v.stream.contains(v.workingSlot)).toBe(false);
        expect(v.workingSlot.querySelector('.acp-working-indicator')).toBeNull();

        v.handleWireEvent({ seq: 1, ts: Date.now(), event: { type: 'user_message', turn_id: 't1', text: 'hi' } });
        v.handleWireEvent({ seq: 2, ts: Date.now(), event: { type: 'agent_status', state: 'thinking' } });
        v.render();
        expect(v.workingSlot.querySelector('.acp-working-indicator')).toBeTruthy();
        expect(v.stream.querySelector('.acp-working-indicator')).toBeNull();

        v.handleWireEvent({ seq: 3, ts: Date.now(), event: { type: 'agent_status', state: 'idle' } });
        v.render();
        expect(v.workingSlot.querySelector('.acp-working-indicator')).toBeNull();
        expect(v.streamStage.contains(v.workingSlot)).toBe(true);
        v.destroy();
    });

    it('reports live state, not cached replay, and explains missing history', () => {
        const onLiveState = vi.fn();
        const v = new AcpSessionView(document.createElement('div'), {
            sessionId: 'd~s', historyCache: null, onLiveState, sendCommand: () => true,
        });
        v._applyWireEvent({ event: { type: 'agent_status', state: 'thinking' } }, true);
        expect(onLiveState).not.toHaveBeenCalled();
        v.handleWireEvent({ event: { type: 'agent_status', state: 'exited', exit_code: -1 } });
        expect(onLiveState).toHaveBeenCalledWith('exited', -1);
        v.handleWireEvent({ event: { type: 'system_banner', reason: 'missing_history', text: 'History missing' } });
        expect(v.items.at(-1).text).toBe('History missing');
        v.destroy();
    });

    it('keeps caret scrolled to bottom line when pressing Alt+Enter at end of scrollable composer', () => {
        const v = new AcpSessionView(document.createElement('div'), {
            sessionId: 'd~alt-enter', historyCache: null, sendCommand: () => true,
        });
        const ta = v.textarea;
        ta.value = 'line1\nline2\nline3\nline4\nline5';
        ta.selectionStart = ta.selectionEnd = ta.value.length;
        Object.defineProperty(ta, 'clientHeight', { value: 80, configurable: true });
        Object.defineProperty(ta, 'scrollHeight', { value: 240, configurable: true });
        ta.scrollTop = 40;

        v._insertNewlineAtCaret(ta);
        expect(ta.value).toBe('line1\nline2\nline3\nline4\nline5\n');
        expect(ta.selectionStart).toBe(ta.value.length);
        expect(ta.scrollTop).toBe(240);
        v.destroy();
    });

    it('transitions starting -> idle on session_ready even if backend omitted agent_status idle after login', () => {
        const onLiveState = vi.fn();
        const sent = [];
        const v = new AcpSessionView(document.createElement('div'), {
            sessionId: 'd~agy-login',
            historyCache: null,
            onLiveState,
            sendCommand: (cmd) => { sent.push(cmd); return true; },
        });
        v.handleWireEvent({ v: 1, seq: 1, ts: 1, event: { type: 'agent_status', state: 'starting', agent_id: 'antigravity' } });
        v.handleWireEvent({ v: 1, seq: 2, ts: 2, event: { type: 'turn_error', auth_issue: 'agent_login', inline_login: true, login_resume: true, message: 'Sign-in required' } });
        expect(v.agentState).toBe('starting');

        v.handleWireEvent({ v: 1, seq: 3, ts: 3, event: { type: 'session_ready', agent_id: 'antigravity', acp_session_id: 'sid-1' } });
        v.render();

        expect(v.agentState).toBe('idle');
        expect(onLiveState).toHaveBeenCalledWith('idle', null);
        v.textarea.value = 'hi after login';
        v._syncActionButton();
        expect(v.actionBtn.disabled).toBe(false);
        v.textarea.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', code: 'Enter', bubbles: true, cancelable: true }));
        expect(sent.filter(c => c.op === 'prompt')).toHaveLength(1);
        v.destroy();
    });

    it('aligns iPad/mobile external hardware keyboard Enter and Cmd/Option/Ctrl+Enter with desktop while preserving virtual keyboard newline', () => {
        const sent = [];
        const host = document.body.appendChild(document.createElement('div'));
        const v = new AcpSessionView(host, {
            sessionId: 'd~ipad-hw-kb',
            isMobile: true,
            enterMode: 'send',
            session: { agent_state: 'idle' },
            historyCache: null,
            sendCommand: (cmd) => { sent.push(cmd); return true; },
        });
        v.handleWireEvent({ v: 1, seq: 1, ts: 1, event: { type: 'agent_status', state: 'idle' } });
        v.render();
        const ta = v.textarea;

        // Virtual touch keyboard (empty code) bare Enter stays newline, does NOT send.
        ta.value = 'touch line';
        ta.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', code: '', bubbles: true, cancelable: true }));
        expect(sent.filter(c => c.op === 'prompt')).toHaveLength(0);

        // When virtual keyboard is visible (omtImeVisible="1"), bare Enter stays newline even if code is set.
        document.documentElement.dataset.omtImeVisible = '1';
        ta.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', code: 'Enter', bubbles: true, cancelable: true }));
        expect(sent.filter(c => c.op === 'prompt')).toHaveLength(0);
        delete document.documentElement.dataset.omtImeVisible;

        // Hardware keyboard in default 'send' mode: Alt/Ctrl/Cmd+Enter inserts newline; Shift+Enter stays newline; bare Enter sends.
        ta.value = 'line1';
        ta.selectionStart = ta.selectionEnd = ta.value.length;
        ta.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', code: 'Enter', metaKey: true, bubbles: true, cancelable: true }));
        expect(ta.value).toBe('line1\n');
        expect(sent.filter(c => c.op === 'prompt')).toHaveLength(0);

        ta.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', code: 'Enter', shiftKey: true, bubbles: true, cancelable: true }));
        expect(sent.filter(c => c.op === 'prompt')).toHaveLength(0);

        ta.value = 'send on bare enter';
        ta.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', code: 'Enter', bubbles: true, cancelable: true }));
        expect(sent.filter(c => c.op === 'prompt').map(c => c.text)).toEqual(['send on bare enter']);
        v.handleWireEvent({ v: 1, seq: 2, ts: 2, event: { type: 'user_message', client_req_id: sent.at(-1).client_req_id, text: 'send on bare enter' } });

        // Switch to 'newline' mode: bare hardware Enter inserts newline, Cmd/Option/Ctrl+Enter sends.
        v._enterMode = 'newline';
        ta.value = 'stay draft';
        ta.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', code: 'Enter', bubbles: true, cancelable: true }));
        expect(sent.filter(c => c.op === 'prompt')).toHaveLength(1);

        ta.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', code: 'Enter', metaKey: true, bubbles: true, cancelable: true }));
        expect(sent.filter(c => c.op === 'prompt').map(c => c.text)).toEqual(['send on bare enter', 'stay draft']);
        v.handleWireEvent({ v: 1, seq: 3, ts: 3, event: { type: 'user_message', client_req_id: sent.at(-1).client_req_id, text: 'stay draft' } });

        ta.value = 'opt send';
        ta.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', code: 'Enter', altKey: true, bubbles: true, cancelable: true }));
        expect(sent.filter(c => c.op === 'prompt').map(c => c.text)).toEqual(['send on bare enter', 'stay draft', 'opt send']);
        v.handleWireEvent({ v: 1, seq: 4, ts: 4, event: { type: 'user_message', client_req_id: sent.at(-1).client_req_id, text: 'opt send' } });

        ta.value = 'ctrl send';
        ta.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', code: 'NumpadEnter', ctrlKey: true, bubbles: true, cancelable: true }));
        expect(sent.filter(c => c.op === 'prompt').map(c => c.text)).toEqual(['send on bare enter', 'stay draft', 'opt send', 'ctrl send']);

        v.destroy();
        host.remove();
    });

    it('preserves workingSlot, planBar, and earlier stream DOM nodes across streaming chunks while scrolled up', () => {
        const host = document.body.appendChild(document.createElement('div'));
        const v = new AcpSessionView(host, {
            sessionId: 'd~stream-stable',
            historyCache: null,
            sendCommand: () => true,
        });
        v.handleWireEvent({ v: 1, seq: 1, ts: 1, event: { type: 'user_message', turn_id: 't1', text: 'first prompt' } });
        v.handleWireEvent({ v: 1, seq: 2, ts: 2, event: { type: 'system_notice', text: 'Earlier notice' } });
        v.handleWireEvent({ v: 1, seq: 3, ts: 3, event: { type: 'agent_message_chunk', turn_id: 't1', text: 'Earlier reply' } });
        v.handleWireEvent({ v: 1, seq: 4, ts: 4, event: { type: 'turn_done', turn_id: 't1' } });
        v.handleWireEvent({ v: 1, seq: 5, ts: 5, event: { type: 'plan', turn_id: 't1', entries: [{ status: 'in_progress', content: 'Step 1' }] } });
        v.handleWireEvent({ v: 1, seq: 6, ts: 6, event: { type: 'agent_status', state: 'thinking' } });
        v.handleWireEvent({ v: 1, seq: 7, ts: 7, event: { type: 'agent_message_chunk', turn_id: 't2', text: 'Streaming ' } });
        v.render();

        v.autoFollow = false;
        const noticeNode = v.stream.querySelector('.acp-system-banner');
        const replyNode = v.stream.querySelector('.acp-msg-assistant');
        const workingBtn = v.workingSlot.querySelector('.acp-working-indicator');
        const planSummary = v.planBar.querySelector('.acp-plan-summary');
        expect(noticeNode).toBeTruthy();
        expect(replyNode).toBeTruthy();
        expect(workingBtn).toBeTruthy();
        expect(planSummary).toBeTruthy();

        v.handleWireEvent({ v: 1, seq: 8, ts: 8, event: { type: 'agent_message_chunk', turn_id: 't2', text: 'more output...' } });
        v.render();

        // Unchanged earlier rows, working indicator, and plan bar keep exact DOM identity.
        expect(v.stream.querySelector('.acp-system-banner')).toBe(noticeNode);
        expect(v.stream.querySelector('.acp-msg-assistant')).toBe(replyNode);
        expect(v.workingSlot.querySelector('.acp-working-indicator')).toBe(workingBtn);
        expect(v.planBar.querySelector('.acp-plan-summary')).toBe(planSummary);

        v.destroy();
        host.remove();
    });

    it('clears sending state on queue_update ACK and unlocks on ACK timeout without losing draft', () => {
        vi.useFakeTimers();
        try {
            const host = document.body.appendChild(document.createElement('div'));
            const sent = [];
            const toasts = [];
            const v = new AcpSessionView(host, {
                sessionId: 'd~sending-ack',
                historyCache: null,
                sendCommand: (cmd) => { sent.push(cmd); return true; },
                showToast: (msg) => toasts.push(msg),
            });
            v.omtcCapabilities = { attachments: true, queue: true };
            v.handleWireEvent({ v: 1, seq: 1, ts: 1, event: { type: 'agent_status', state: 'thinking' } });

            // 1) Queued follow-up enters sending state until queue_update ACKs it
            v.textarea.value = 'Queued follow-up';
            v._submitPrompt();
            expect(v.composerInner.classList.contains('is-sending')).toBe(true);
            expect(v.textarea.disabled).toBe(true);
            expect(v.stopBtn.disabled).toBe(false); // Stop button stays usable while sending queued prompt
            const reqId1 = sent[0].client_req_id;
            v.handleWireEvent({
                v: 1, seq: 2, ts: 2,
                event: { type: 'queue_update', items: [{ queue_id: 'q-1', client_req_id: reqId1, text: 'Queued follow-up' }] },
            });
            expect(v.composerInner.classList.contains('is-sending')).toBe(false);
            expect(v.textarea.disabled).toBe(false);
            expect(v.textarea.value).toBe('');

            // 2) If ACK never arrives within 20s, sending state unlocks with draft preserved and toast shown
            v.handleWireEvent({ v: 1, seq: 3, ts: 3, event: { type: 'agent_status', state: 'idle' } });
            v.textarea.value = 'Slow network message';
            v._submitPrompt();
            expect(v.composerInner.classList.contains('is-sending')).toBe(true);
            vi.advanceTimersByTime(20_000);
            expect(v.composerInner.classList.contains('is-sending')).toBe(false);
            expect(v.textarea.disabled).toBe(false);
            expect(v.textarea.value).toBe('Slow network message');
            expect(toasts.some(t => /confirmation|超时/i.test(t))).toBe(true);

            v.destroy();
            host.remove();
        } finally {
            vi.useRealTimers();
        }
    });

    it('resets _adapterRestarting on agent_status ready/sleeping and non-cache snapshot_begin so restart button never stays stuck', () => {
        const host = document.createElement('div');
        document.body.appendChild(host);
        const sent = [];
        const v = new AcpSessionView(host, {
            sessionId: 'd~restart-reset',
            historyCache: null,
            sendCommand: (cmd) => { sent.push(cmd); return true; },
        });
        const legacy = {
            agent_id: 'codex',
            legacy_package: '@agentclientprotocol/codex-acp',
            recommended_package: '@agentclientprotocol/codex-acp',
            agent_version: '2.15.0',
            installed_ready: true,
        };
        v.handleWireEvent({ v: 1, seq: 1, ts: 1, event: { type: 'snapshot_begin', agent_id: 'codex', state: 'ready', legacy_adapter: legacy } });
        v.handleWireEvent({ v: 1, seq: 2, ts: 2, event: { type: 'snapshot_end' } });

        const btn1 = v.legacyAdapterBar.querySelector('.acp-restart-btn');
        expect(btn1).not.toBeNull();
        expect(btn1.disabled).toBe(false);
        btn1.click();
        expect(sent).toEqual([{ op: 'restart_adapter' }]);
        expect(v._adapterRestarting).toBe(true);
        expect(v.legacyAdapterBar.querySelector('.acp-restart-btn').disabled).toBe(true);

        // Returning to ready via agent_status clears the restarting lock
        v.handleWireEvent({ v: 1, seq: 3, ts: 3, event: { type: 'agent_status', state: 'ready' } });
        expect(v._adapterRestarting).toBe(false);
        expect(v.legacyAdapterBar.querySelector('.acp-restart-btn').disabled).toBe(false);

        // Non-cache snapshot_begin also clears the restarting lock
        v.legacyAdapterBar.querySelector('.acp-restart-btn').click();
        expect(v._adapterRestarting).toBe(true);
        v.handleWireEvent({ v: 1, seq: 4, ts: 4, event: { type: 'snapshot_begin', agent_id: 'codex', state: 'ready', legacy_adapter: legacy } });
        v.handleWireEvent({ v: 1, seq: 5, ts: 5, event: { type: 'snapshot_end' } });
        expect(v._adapterRestarting).toBe(false);
        expect(v.legacyAdapterBar.querySelector('.acp-restart-btn').disabled).toBe(false);

        v.destroy();
        host.remove();
    });
});
