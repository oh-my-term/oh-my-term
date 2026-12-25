import { describe, it, expect, vi, beforeEach } from 'vitest';
import {
    createBuiltinTools,
    normalizeScope,
    TOOL_GROUPS,
    loadDisabledTools,
    saveDisabledTools,
} from '../../agent/tools.js';
import { AgentHarness } from '../../agent/core.js';
import * as providerMod from '../../agent/provider.js';
import * as permMod from '../../agent/perm.js';
import * as workspaceMod from '../../agent/workspace.js';

// Tiny valid 1x1 PNG bytes (base64)
const PNG_1X1_B64 = 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=';

function makeMemoryStorage() {
    const map = new Map();
    return {
        getItem: (k) => (map.has(k) ? map.get(k) : null),
        setItem: (k, v) => { map.set(k, String(v)); },
        removeItem: (k) => { map.delete(k); },
        clear: () => { map.clear(); },
    };
}

describe('Osan capabilities & UX upgrades', () => {
    beforeEach(() => {
        globalThis.WebSocket = { OPEN: 1 };
        globalThis.window = globalThis.window || globalThis;
        globalThis.window.__omtAgentWorkspace = workspaceMod;
    });

    it('reads remote text and images over authorized session_file_read & file_view_image and enforces scope', async () => {
        const sentOps = [];
        const app = {
            sessions: [
                { id: 'dev1~acp-1', name: 'demo-app', device_id: 'dev1', session_kind: 'acp', cwd: '/workspace/demo-app', status: 'running' },
                { id: 'dev2~acp-2', name: 'other', device_id: 'dev2', session_kind: 'acp', cwd: '/tmp', status: 'running' },
            ],
            terminals: {
                'dev1~acp-1': {
                    ws: { readyState: 1 },
                    e2eReady: true,
                    isAcp: true,
                    acpView: { cwd: '/workspace/demo-app' },
                },
                'dev2~acp-2': {
                    ws: { readyState: 1 },
                    e2eReady: true,
                    isAcp: true,
                    acpView: { cwd: '/tmp' },
                },
            },
            _fileSend(msg, cb) {
                sentOps.push(msg);
                if (msg.type === 'file_list') {
                    cb({ cwd: msg.cwd, data: JSON.stringify([{ name: 'view-01.png', is_dir: false, size: 120 }, { name: 'sub', is_dir: true, size: 0 }]) });
                } else if (msg.type === 'file_read' && msg.cwd.endsWith('.png')) {
                    cb({ env: 'binary', data: PNG_1X1_B64 });
                } else if (msg.type === 'file_read') {
                    cb({ env: 'UTF-8', data: Buffer.from('line1\nline2\nline3\nline4').toString('base64') });
                }
                return true;
            },
        };
        const scope = normalizeScope({ mode: 'scoped', deviceIds: [], sessionIds: ['dev1~acp-1'] });
        const state = { createdSessions: new Map(), plan: [], scope };
        const reg = createBuiltinTools({ app, state });
        const ctx = { app, scope, agent: { profile: { id: 'p1', model: 'gpt-4o' }, _noVisionModels: new Set() } };

        // List directory relative to cwd
        const listRes = await reg.execute('session_file_list', { session_id: 'dev1~acp-1', path: 'tests/shots' }, ctx);
        expect(listRes.ok).toBe(true);
        expect(listRes.result.path).toBe('/workspace/demo-app/tests/shots');
        expect(listRes.result.entries[0].name).toBe('sub'); // dirs first
        expect(listRes.result.entries[1].name).toBe('view-01.png');

        // Read text with line offset/limit
        const txtRes = await reg.execute('session_file_read', { session_id: 'dev1~acp-1', path: 'README.md', offset: 2, limit: 2 }, ctx);
        expect(txtRes.ok).toBe(true);
        expect(txtRes.result.kind).toBe('text');
        expect(txtRes.result.content).toBe('line2\nline3');
        expect(txtRes.result.truncated).toBe(true);

        // Read remote image via file_view_image -> returns _tool_images block
        const imgRes = await reg.execute('file_view_image', { session_id: 'dev1~acp-1', path: 'tests/shots/view-01.png' }, ctx);
        expect(imgRes.ok).toBe(true);
        expect(imgRes.result.mime_type).toBe('image/png');
        expect(imgRes.result._tool_images).toHaveLength(1);
        expect(imgRes.result._tool_images[0].data).toBe(PNG_1X1_B64);

        // Fails explicitly with image_not_supported_by_provider when model rejects images
        const noVisionCtx = { app, scope, agent: { profile: { id: 'p1', model: 'text-only' }, _noVisionModels: new Set(['p1/text-only']) } };
        const errRes = await reg.execute('file_view_image', { session_id: 'dev1~acp-1', path: 'tests/shots/view-01.png' }, noVisionCtx);
        expect(errRes.ok).toBe(false);
        expect(errRes.error).toContain('image_not_supported_by_provider');

        // Out-of-scope session is strictly blocked
        const blocked = await reg.execute('file_view_image', { session_id: 'dev2~acp-2', path: '/tmp/a.png' }, ctx);
        expect(blocked.ok).toBe(false);
        expect(blocked.error).toMatch(/Scope isolation/i);
    });

    it('serializes tool_result.images into Anthropic image blocks and OpenAI image_url follow-ups', () => {
        const messages = [
            { role: 'user', blocks: [{ type: 'text', text: 'inspect image' }] },
            { role: 'assistant', blocks: [{ type: 'tool_use', id: 'tc-1', name: 'file_view_image', input: { path: 'a.png' } }] },
            {
                role: 'user',
                blocks: [{
                    type: 'tool_result',
                    tool_use_id: 'tc-1',
                    content: '{"path":"a.png"}',
                    is_error: false,
                    images: [{ media_type: 'image/png', data: PNG_1X1_B64, name: 'a.png' }],
                }],
            },
        ];

        expect(providerMod.messagesHaveImages(messages)).toBe(true);
        expect(providerMod.estimateMessageTokens(messages)).toBeGreaterThanOrEqual(providerMod.IMAGE_BLOCK_TOKENS);

        const anth = providerMod.anthropicRequestBody({ model: 'claude-opus-4-6', messages });
        const tr = anth.messages[2].content[0];
        expect(tr.type).toBe('tool_result');
        expect(Array.isArray(tr.content)).toBe(true);
        expect(tr.content[1]).toEqual({
            type: 'image',
            source: { type: 'base64', media_type: 'image/png', data: PNG_1X1_B64 },
        });

        const oai = providerMod.blocksToOpenAIMessages(messages, { images: true });
        expect(oai[2]).toMatchObject({ role: 'tool', tool_call_id: 'tc-1' });
        expect(oai[3].role).toBe('user');
        expect(oai[3].content.some((p) => p.type === 'image_url' && p.image_url.url.includes(PNG_1X1_B64))).toBe(true);
    });

    it('filters omt_console_logs by authorized session/device scope instead of blocking all logs', async () => {
        globalThis.__omtDebug = {
            entries: [
                { level: 'error', text: '[acp] dev1~acp-1 read_file failed on image' },
                { level: 'error', text: '[acp] dev9~secret-99 unrelated secret error' },
                { level: 'warn', sessionId: 'dev1~acp-1', text: 'structured warning for acp-1' },
            ],
        };
        const app = { sessions: [{ id: 'dev1~acp-1', device_id: 'dev1' }] };
        const scope = normalizeScope({ mode: 'scoped', deviceIds: [], sessionIds: ['dev1~acp-1'] });
        const reg = createBuiltinTools({ app, state: { createdSessions: new Map(), plan: [], scope } });

        const res = await reg.execute('omt_console_logs', { filter: 'acp' }, { app, scope });
        expect(res.ok).toBe(true);
        expect(res.result.available).toBe(true);
        expect(res.result.restricted_by_scope).toBe(true);
        expect(res.result.entries).toHaveLength(2);
        expect(res.result.entries.every((e) => !e.text.includes('secret-99'))).toBe(true);
        delete globalThis.__omtDebug;
    });

    it('exposes available_models, available_providers, config_options, interrupt_offer and supports interrupt_queued', async () => {
        const sent = [];
        const acpView = {
            agentId: 'claude',
            agentName: 'Claude Code',
            agentState: 'running_tool',
            cwd: '/workspace/project-b',
            permissionMode: 'yolo',
            providerId: '',
            selectedModelId: 'opus',
            lastSeq: 10,
            items: [],
            pendingPerms: new Map(),
            availableProviders: [{ id: 'openrouter', name: 'OpenRouter', default_model: 'fable-5.2' }],
            configOptions: [{ id: 'thinking', category: 'thought_level', name: 'Thinking', currentValue: 'high', options: [{ value: 'low', name: 'Low' }, { value: 'high', name: 'High' }] }],
            queuedPrompts: [{ queue_id: 'q-10', text: 'urgent check', prioritized: true }],
            _interruptOffer: { queue_id: 'q-10', turn_id: 't-1', child_gen: 2 },
            _getModelSummary: () => ({ id: 'opus', name: 'Opus 4.6', options: [{ id: 'opus', name: 'Opus 4.6' }, { id: 'fable-5.2', name: 'Fable 5.2' }] }),
        };
        const app = {
            sessions: [{ id: 'dev1~acp-1', device_id: 'dev1', session_kind: 'acp' }],
            terminals: { 'dev1~acp-1': { ws: { readyState: 1 }, e2eReady: true, isAcp: true, acpView } },
            _sendInput(sid, payload) { sent.push(JSON.parse(payload)); return true; },
        };
        const scope = normalizeScope({ mode: 'scoped', deviceIds: [], sessionIds: ['dev1~acp-1'] });
        const reg = createBuiltinTools({ app, state: { createdSessions: new Map(), plan: [], scope } });

        const snap = await reg.execute('acp_session_read', { session_id: 'dev1~acp-1' }, { app, scope });
        expect(snap.ok).toBe(true);
        expect(snap.result.available_models).toEqual([{ id: 'opus', name: 'Opus 4.6' }, { id: 'fable-5.2', name: 'Fable 5.2' }]);
        expect(snap.result.available_providers).toEqual([{ id: 'openrouter', name: 'OpenRouter', default_model: 'fable-5.2' }]);
        expect(snap.result.interrupt_offer).toEqual({ queue_id: 'q-10', turn_id: 't-1', child_gen: 2 });

        const intRes = await reg.execute('acp_session_control', { session_id: 'dev1~acp-1', action: 'interrupt_queued' }, { app, scope });
        expect(intRes.ok).toBe(true);
        expect(sent.at(-1)).toEqual({ op: 'interrupt_queued', queue_id: 'q-10', turn_id: 't-1', child_gen: 2 });
    });

    it('supports local bash, osan_switch_model, and per-tool disabledTools filtering in AgentHarness', async () => {
        const invoked = [];
        const app = {
            _shellInfo: { desktop_shell: true, agent: { secrets: true, http: true, fs: true, mcp: false, bash: true } },
            _hostInvoke: async (cmd, args) => {
                invoked.push({ cmd, args });
                if (cmd === 'agent_local_bash') {
                    return { exit_code: 0, stdout: 'hello\n', stderr: '', timed_out: false, truncated: false, duration_ms: 12, cwd: '/tmp' };
                }
                return null;
            },
            _agentSwitchProviderModel: vi.fn(async ({ provider, model }) => ({ switched: true, provider_id: provider || 'p1', provider_name: 'P1', model })),
        };
        const reg = createBuiltinTools({ app, state: { createdSessions: new Map(), plan: [] } });
        expect(reg.has('bash')).toBe(true);
        expect(reg.has('http_fetch')).toBe(true);
        expect(reg.has('osan_switch_model')).toBe(true);
        expect(TOOL_GROUPS.some((g) => g.tools.includes('bash'))).toBe(true);

        const bashRes = await reg.execute('bash', { command: 'echo hello', cwd: '/tmp' }, { app });
        expect(bashRes.ok).toBe(true);
        expect(bashRes.result.stdout).toBe('hello\n');
        expect(invoked[0].cmd).toBe('agent_local_bash');

        const swRes = await reg.execute('osan_switch_model', { model: 'gpt-4o' }, { app });
        expect(swRes.ok).toBe(true);
        expect(swRes.result.model).toBe('gpt-4o');

        // Persisted disabled tools filter out tools from AgentHarness._effectiveAllowedTools()
        const storage = makeMemoryStorage();
        saveDisabledTools(storage, ['bash', 'http_fetch']);
        expect(Array.from(loadDisabledTools(storage))).toEqual(['bash', 'http_fetch']);

        const harness = new AgentHarness({
            app,
            registry: reg,
            profile: { id: 'p1', name: 'P1', protocol: 'openai', model: 'm1', base_url: 'https://api.example.com/v1' },
            storage,
            config: { disabledTools: () => loadDisabledTools(storage) },
            deps: { provider: providerMod, perm: permMod },
        });
        const eff = harness._effectiveAllowedTools();
        expect(eff).not.toContain('bash');
        expect(eff).not.toContain('http_fetch');
        expect(eff).toContain('osan_status');
    });
});
