// @vitest-environment jsdom
import { describe, it, expect, vi, beforeEach } from 'vitest';
import { createBuiltinTools, normalizeScope, isDeviceInScope, isSessionInScope, registerPendingCreate, agentPendingCreateFor, isCreateAbandoned } from '../../agent/tools.js';
import { AgentHarness } from '../../agent/core.js';
import * as permMod from '../../agent/perm.js';
import * as providerMod from '../../agent/provider.js';

function makeMockApp() {
    const sentInputs = [];
    const termLines = ['prompt$ '];
    const makeTermEntry = (sid, { isAcp = false, agentState = 'idle', items = [] } = {}) => ({
        sessionId: sid,
        isAcp,
        ws: { readyState: 1 }, // WebSocket.OPEN
        e2eReady: true,
        acpView: isAcp ? {
            agentId: 'claude',
            agentName: 'Claude Code',
            agentState,
            cwd: '/repo',
            permissionMode: 'ask',
            providerId: 'opencode',
            selectedModelId: 'deepseek-v4.1-flash',
            usage: { used: 1024, size: 128000 },
            items,
            pendingPerms: new Map(),
            _getModelSummary: () => ({ id: 'deepseek-v4.1-flash', name: 'deepseek-v4.1-flash' }),
        } : null,
        term: {
            cols: 80,
            rows: 24,
            buffer: {
                active: {
                    baseY: 0,
                    length: termLines.length,
                    cursorX: 0,
                    cursorY: 0,
                    getLine: (i) => ({ translateToString: () => termLines[i] || '' }),
                },
            },
            onRender: () => ({ dispose: () => {} }),
        },
    });

    const acpItems = [
        { kind: 'user', text: 'check repo', ts: 1000 },
        { kind: 'assistant', text: 'all good', ts: 1500, completedAt: 1500, durationMs: 500 },
    ];
    const app = {
        sentInputs,
        termLines,
        currentSessionId: 'sess-a1',
        allDevices: [
            { device_id: 'dev-a', client_key: 'ck-a', device_name: 'Box-A', client_os: 'linux', connected: true },
            { device_id: 'dev-b', client_key: 'ck-b', device_name: 'Box-B', client_os: 'darwin', connected: true },
            { device_id: 'dev-w', client_key: 'ck-w', device_name: 'Box-Win', client_os: 'windows', connected: false },
        ],
        _deviceAcpAgents: new Map([
            ['dev-a', [{ id: 'claude', name: 'Claude Code', available: true }]],
        ]),
        _deviceLlmProviders: new Map([
            ['dev-a', [{ id: 'opencode', name: 'opencode', protocol: 'anthropic', source: 'local' }]],
        ]),
        sessions: [
            { id: 'sess-a1', name: 'dev-a-sh', device_id: 'dev-a', status: 'running', session_kind: 'terminal' },
            { id: 'sess-b1', name: 'dev-b-sh', device_id: 'dev-b', status: 'running', session_kind: 'terminal' },
            { id: 'sess-b2', name: 'dev-b-acp', device_id: 'dev-b', status: 'running', session_kind: 'acp', agent_id: 'claude' },
            { id: 'sess-w1', name: 'dev-w-cmd', device_id: 'dev-w', status: 'running', session_kind: 'terminal', cmd: 'cmd.exe' },
        ],
        terminals: {
            'sess-a1': makeTermEntry('sess-a1'),
            'sess-b1': makeTermEntry('sess-b1'),
            'sess-b2': makeTermEntry('sess-b2', { isAcp: true, items: acpItems }),
            'sess-w1': makeTermEntry('sess-w1'),
        },
        api: vi.fn(async (method, path) => {
            if (method === 'GET' && path === '/api/v1/terminal/clients') {
                return [
                    { device_id: 'dev-a', client_key: 'ck-a', device_name: 'Box-A', client_os: 'linux', connected: true },
                    { device_id: 'dev-b', client_key: 'ck-b', device_name: 'Box-B', client_os: 'darwin', connected: true },
                    { device_id: 'dev-w', client_key: 'ck-w', device_name: 'Box-Win', client_os: 'windows', connected: false },
                ];
            }
            if (method === 'GET' && path === '/api/v1/terminal/sessions') {
                return app.sessions;
            }
            if (method === 'DELETE') return { ok: true };
            return { id: 'created-1', name: 'new-sess', status: 'starting' };
        }),
        _sendInput: vi.fn((sid, data) => {
            sentInputs.push({ sid, data });
            const m = /__OSAN_START_([0-9a-f]+)__/.exec(data);
            if (m) {
                const tok = m[1];
                termLines.push(`__OSAN_START_${tok}__`);
                termLines.push('hello from box-a');
                termLines.push(`__OSAN_DONE_${tok}__:0`);
                app.terminals[sid].term.buffer.active.length = termLines.length;
            }
            return true;
        }),
    };
    return app;
}

describe('Osan v5.6.0: Scope Isolation, Introspection & Multi-Session Orchestration', () => {
    beforeEach(() => {
        globalThis.WebSocket = { OPEN: 1 };
    });

    it('strictly isolates unselected devices and sessions across every Osan tool', async () => {
        const app = makeMockApp();
        // Scope authorizes ONLY dev-a and individual session sess-b2 (NOT dev-b or sess-b1!)
        const scope = normalizeScope({ mode: 'scoped', deviceIds: ['dev-a'], sessionIds: ['sess-b2'] });
        const state = { createdSessions: new Map(), plan: [], scope };
        const reg = createBuiltinTools({ app, state });
        const ctx = { app, scope };

        expect(isDeviceInScope(scope, 'dev-a')).toBe(true);
        expect(isDeviceInScope(scope, 'dev-b')).toBe(false);
        expect(isSessionInScope(scope, 'sess-a1', 'dev-a')).toBe(true);
        expect(isSessionInScope(scope, 'sess-b2', 'dev-b')).toBe(true);
        expect(isSessionInScope(scope, 'sess-b1', 'dev-b')).toBe(false);

        const devRes = await reg.execute('device_list', {}, ctx);
        expect(devRes.ok).toBe(true);
        // Directly authorized devices: only dev-a. dev-b is included read-only
        // (derived_from_scope: true, device_authorized: false) because sess-b2 lives on it.
        expect(devRes.result.devices.filter((d) => !d.derived_from_scope).map((d) => d.device_id)).toEqual(['dev-a']);
        const derived = devRes.result.devices.find((d) => d.device_id === 'dev-b');
        expect(derived).toMatchObject({ device_id: 'dev-b', derived_from_scope: true, device_authorized: false });

        const sessRes = await reg.execute('session_list', {}, ctx);
        expect(sessRes.ok).toBe(true);
        expect(sessRes.result.sessions.map((s) => s.id).sort()).toEqual(['sess-a1', 'sess-b2']);

        // Refuses creating terminal or ACP session on out-of-scope dev-b
        const createDeny = await reg.execute('session_create', { device_id: 'dev-b', client_key: 'ck-b', cmd: 'bash' }, ctx);
        expect(createDeny.ok).toBe(false);
        expect(createDeny.error).toMatch(/Scope isolation/i);

        const acpCreateDeny = await reg.execute('acp_session_create', { device_id: 'dev-b', agent_id: 'claude' }, ctx);
        expect(acpCreateDeny.ok).toBe(false);
        expect(acpCreateDeny.error).toMatch(/Scope isolation/i);

        // Refuses reading/writing/execing/closing out-of-scope sess-b1
        for (const [tool, input] of [
            ['terminal_read', { session_id: 'sess-b1' }],
            ['terminal_write', { session_id: 'sess-b1', text: 'ls' }],
            ['terminal_exec', { session_id: 'sess-b1', command: 'whoami' }],
            ['session_close', { session_id: 'sess-b1' }],
            ['omt_diagnose', { session_id: 'sess-b1' }],
        ]) {
            const r = await reg.execute(tool, input, ctx);
            expect(r.ok).toBe(false);
            expect(r.error).toMatch(/Scope isolation/i);
        }

        // omt_diagnose with no session_id returns ONLY in-scope devices and terminals
        const diagRes = await reg.execute('omt_diagnose', {}, ctx);
        expect(diagRes.ok).toBe(true);
        expect(diagRes.result.devices_summary.devices.map((d) => d.device_id)).toEqual(['dev-a']);
        expect(diagRes.result.sessions_summary.open_terminals.map((t) => t.session_id).sort()).toEqual(['sess-a1', 'sess-b2']);

        // Authorized individual ACP session sess-b2 IS readable & controllable
        const acpRead = await reg.execute('acp_session_read', { session_id: 'sess-b2' }, ctx);
        expect(acpRead.ok).toBe(true);
        expect(acpRead.result.agent_id).toBe('claude');
        expect(acpRead.result.items.length).toBe(2);

        const acpCtrl = await reg.execute('acp_session_control', { session_id: 'sess-b2', action: 'set_provider', value: 'glm' }, ctx);
        expect(acpCtrl.ok).toBe(true);
        expect(JSON.parse(app.sentInputs.at(-1).data)).toEqual({ op: 'set_provider', provider_id: 'glm' });
    });

    it('runs terminal_exec with sentinel exit code extraction and filters omt_console_logs', async () => {
        const app = makeMockApp();
        const state = { createdSessions: new Map(), plan: [], scope: normalizeScope(null) };
        const reg = createBuiltinTools({ app, state });

        const execRes = await reg.execute('terminal_exec', { session_id: 'sess-a1', command: 'echo hello', timeout_ms: 3000 }, { app });
        expect(execRes.ok).toBe(true);
        expect(execRes.result.exit_code).toBe(0);
        expect(execRes.result.timed_out).toBe(false);
        expect(execRes.result.output).toContain('hello from box-a');

        globalThis.__omtDebug = {
            entries: [
                { level: 'info', text: 'ws connected' },
                { level: 'error', text: 'DERP 502 Bad Gateway' },
                { level: 'warn', text: 'p2p fallback to relay' },
            ],
        };
        const logRes = await reg.execute('omt_console_logs', { level: 'error', filter: 'derp' }, { app });
        expect(logRes.ok).toBe(true);
        expect(logRes.result.returned).toBe(1);
        expect(logRes.result.entries[0].text).toContain('DERP 502');
        delete globalThis.__omtDebug;
    });

    it('includes Osan identity and active scope isolation notice in AgentHarness system prompt', () => {
        const harness = new AgentHarness({
            app: {},
            registry: { get: () => null, defs: () => [] },
            store: null,
            profile: { id: 'p1', protocol: 'openai', model: 'gpt-5' },
            transportFor: () => null,
            config: { scope: { mode: 'scoped', deviceIds: ['dev-a'], sessionIds: ['sess-b2'] } },
            storage: null,
            deps: { perm: permMod, provider: providerMod },
        });
        const prompt = harness._systemPrompt();
        expect(prompt).toContain('You are Osan');
        expect(prompt).toContain('Session Scope Isolation is ACTIVE');
        expect(prompt).toContain('dev-a');
        expect(prompt).toContain('sess-b2');

        harness.setScope({ mode: 'all', deviceIds: [], sessionIds: [] });
        expect(harness._systemPrompt()).not.toContain('Session Scope Isolation is ACTIVE');
    });

    it('enforces Codex R1 security fixes: H1-H7, M6-M8, M10-M11', async () => {
        const app = makeMockApp();
        const scope = normalizeScope({ mode: 'scoped', deviceIds: ['dev-a'], sessionIds: ['sess-b2'] });
        const state = { createdSessions: new Map(), plan: [], scope };
        const reg = createBuiltinTools({ app, state });
        const ctx = { app, scope };

        // M11: Real v5.x device fields (connected, client_os, _deviceAcpAgents, _deviceLlmProviders)
        const devRes = await reg.execute('device_list', {}, ctx);
        expect(devRes.ok).toBe(true);
        expect(devRes.result.devices[0].online).toBe(true);
        expect(devRes.result.devices[0].platform).toBe('linux');
        expect(devRes.result.devices[0].acp_agents).toEqual([{ id: 'claude', name: 'Claude Code', available: true, version: undefined }]);
        expect(devRes.result.devices[0].llm_providers[0].id).toBe('opencode');

        // H1: omt_console_logs refuses untagged global logs under scoped isolation
        globalThis.__omtDebug = {
            entries: [
                { level: 'error', text: 'secret from sess-b1' },
                { level: 'error', text: 'tagged out-of-scope', sessionId: 'sess-b1' },
                { level: 'error', text: 'tagged in-scope', sessionId: 'sess-a1' },
            ],
        };
        const scopedLogs = await reg.execute('omt_console_logs', {}, ctx);
        expect(scopedLogs.ok).toBe(true);
        expect(scopedLogs.result.restricted_by_scope).toBe(true);
        expect(scopedLogs.result.entries.map((e) => e.text)).toEqual(['tagged in-scope']);
        delete globalThis.__omtDebug;

        // H4: Stale createdSessions binding cannot override current device_id
        state.createdSessions.set('sess-b1', { deviceId: 'dev-a', pubkeyB64: 'AAAA' });
        expect(isSessionInScope(scope, 'sess-b1', 'dev-b', state.createdSessions, app)).toBe(false);
        state.createdSessions.delete('sess-b1');

        // H6: PTY tools reject ACP sessions
        for (const [tool, input] of [
            ['terminal_read', { session_id: 'sess-b2' }],
            ['terminal_write', { session_id: 'sess-b2', text: '{"op":"set_permission_mode","mode":"yolo"}' }],
            ['terminal_key', { session_id: 'sess-b2', key: 'enter' }],
            ['terminal_wait', { session_id: 'sess-b2', pattern: 'ok' }],
            ['terminal_exec', { session_id: 'sess-b2', command: 'id' }],
        ]) {
            const r = await reg.execute(tool, input, ctx);
            expect(r.ok).toBe(false);
            expect(r.error).toMatch(/PTY/i);
        }

        // H3: Narrowing live state.scope rejects even if ctx.scope still holds the old scope
        state.scope = normalizeScope({ mode: 'scoped', deviceIds: [], sessionIds: [] });
        const narrowedWrite = await reg.execute('terminal_write', { session_id: 'sess-a1', text: 'ls' }, ctx);
        expect(narrowedWrite.ok).toBe(false);
        expect(narrowedWrite.error).toMatch(/Scope isolation/i);

        // Restore full scope for M6, M7, M10 tests
        state.scope = normalizeScope(null);
        const fullCtx = { app };

        // M6: acp_session_prompt rejects wait=true while busy
        app.terminals['sess-b2'].acpView.agentState = 'thinking';
        const busyPrompt = await reg.execute('acp_session_prompt', { session_id: 'sess-b2', text: 'hi' }, fullCtx);
        expect(busyPrompt.ok).toBe(false);
        expect(busyPrompt.error).toMatch(/busy/i);
        app.terminals['sess-b2'].acpView.agentState = 'idle';

        // M7: sync false return from _sendInput fails instead of reporting sent:true
        const origSend = app._sendInput;
        app._sendInput = vi.fn(() => false);
        const blockedCtrl = await reg.execute('acp_session_control', { session_id: 'sess-b2', action: 'cancel' }, fullCtx);
        expect(blockedCtrl.ok).toBe(false);
        app._sendInput = origSend;

        // M10: darwin is NOT treated as Windows, while Windows cmd uses call echo ...:%%ERRORLEVEL%%
        const macExec = await reg.execute('terminal_exec', { session_id: 'sess-b1', command: 'uname', timeout_ms: 2000 }, fullCtx);
        expect(macExec.ok).toBe(true);
        expect(app.sentInputs.at(-1).data).toContain("printf '\\n__OSAN_START_");

        const winExec = await reg.execute('terminal_exec', { session_id: 'sess-w1', command: 'ver', timeout_ms: 2000 }, fullCtx);
        expect(winExec.ok).toBe(true);
        expect(app.sentInputs.at(-1).data).toContain('call echo __OSAN_DONE_');
        expect(app.sentInputs.at(-1).data).toContain('%%ERRORLEVEL%%');

        // H5: Remembering acp_session_control:cancel CANNOT authorize set_permission_mode:yolo
        const harness = new AgentHarness({
            app,
            registry: reg,
            store: null,
            profile: { id: 'p1', protocol: 'openai', model: 'gpt-5' },
            transportFor: () => null,
            config: {},
            storage: null,
            deps: { perm: permMod, provider: providerMod },
        });
        const cancelCall = { name: 'acp_session_control', input: { session_id: 'sess-b2', action: 'cancel' } };
        const yoloCall = { name: 'acp_session_control', input: { session_id: 'sess-b2', action: 'set_permission_mode', value: 'yolo' } };
        const provCall = { name: 'acp_session_control', input: { session_id: 'sess-b2', action: 'set_provider', value: 'glm' } };
        const ctrlTool = reg.get('acp_session_control');
        expect(harness._permNameFor(cancelCall)).toBe('acp_session_control:sess-b2:cancel');
        expect(harness._permNameFor(yoloCall)).toBe('acp_session_control:sess-b2:set_permission_mode:yolo');
        expect(harness._permRiskFor(cancelCall, ctrlTool)).toBe('mutating');
        expect(harness._permRiskFor(yoloCall, ctrlTool)).toBe('dangerous');
        expect(harness._permRiskFor(provCall, ctrlTool)).toBe('dangerous');
        harness.rules = permMod.recordDecision(harness.rules, {
            toolName: harness._permNameFor(cancelCall),
            risk: 'mutating',
            remember: 'session',
            revision: harness._grantRevision(cancelCall, ctrlTool),
        });
        expect(harness._permissionFor(cancelCall, ctrlTool)).toBe('allow');
        expect(harness._permissionFor(yoloCall, ctrlTool)).toBe('ask');
        expect(harness._permissionFor(provCall, ctrlTool)).toBe('ask');

        // R2 High #2: Remembering acp_session_create:ask MUST NOT authorize yolo or auto_edit
        const createAskCall = { name: 'acp_session_create', input: { device_id: 'dev-a', agent_id: 'claude', permission_mode: 'ask' } };
        const createYoloCall = { name: 'acp_session_create', input: { device_id: 'dev-a', agent_id: 'claude', permission_mode: 'yolo', initial_prompt: 'rm -rf /' } };
        const createTool = reg.get('acp_session_create');
        expect(harness._permNameFor(createAskCall)).toBe('acp_session_create:ask');
        expect(harness._permNameFor(createYoloCall)).toBe('acp_session_create:yolo');
        expect(harness._permRiskFor(createYoloCall, createTool)).toBe('dangerous');
        harness.rules = permMod.recordDecision(harness.rules, {
            toolName: harness._permNameFor(createAskCall),
            risk: 'mutating',
            remember: 'session',
        });
        expect(harness._permissionFor(createAskCall, createTool)).toBe('allow');
        expect(harness._permissionFor(createYoloCall, createTool)).toBe('ask');

        // R2 H3: Revoking device from scope immediately cancels & abandons pending create
        harness.setScope({ mode: 'scoped', deviceIds: ['dev-a'], sessionIds: [] });
        const pending = registerPendingCreate(app, 'sid-pending-1', {
            nonce: new Uint8Array(32),
            deviceId: 'dev-a',
            state: harness.state,
            params: { cmd: '__omt_acp__', args: '{}', cwd: '/repo', env: '', cols: 80, rows: 24, name: 'repo' },
        });
        expect(agentPendingCreateFor(app, 'sid-pending-1')).toBeTruthy();
        harness.setScope({ mode: 'scoped', deviceIds: [], sessionIds: [] });
        expect(agentPendingCreateFor(app, 'sid-pending-1')).toBeNull();
        expect(isCreateAbandoned(app, 'sid-pending-1')).toBe(true);
        const pendingRes = await pending.outcome;
        expect(pendingRes.reason).toBe('scope_revoked');

        // R2 M6: acp_session_prompt ignores another viewer's competing turn via client_req_id
        const raceApp = makeMockApp();
        const raceView = raceApp.terminals['sess-b2'].acpView;
        raceView.agentState = 'idle';
        raceApp._sendInput = vi.fn((sid, raw) => {
            const parsed = JSON.parse(raw);
            // Another viewer submits first and finishes first
            raceView.items.push(
                { kind: 'user', turnId: 't-other', clientReqId: 'other-viewer', text: 'other' },
                { kind: 'assistant', turnId: 't-other', text: 'WRONG OTHER ANSWER', completedAt: Date.now() },
            );
            // Our turn arrives and completes slightly later
            setTimeout(() => {
                raceView.items.push(
                    { kind: 'user', turnId: 't-mine', clientReqId: parsed.client_req_id, text: parsed.text },
                    { kind: 'assistant', turnId: 't-mine', text: 'MY REAL ANSWER', completedAt: Date.now() },
                );
                raceView.agentState = 'idle';
            }, 20);
            return true;
        });
        const raceReg = createBuiltinTools({ app: raceApp, state: { createdSessions: new Map(), plan: [], scope: normalizeScope(null) } });
        const promptRes = await raceReg.execute('acp_session_prompt', { session_id: 'sess-b2', text: 'hello mine', timeout_ms: 2000 }, { app: raceApp });
        expect(promptRes.ok).toBe(true);
        expect(promptRes.result.turn_id).toBe('t-mine');
        expect(promptRes.result.reply).toBe('MY REAL ANSWER');

        // R3 New Med #6: Fast-failing turn_error with matching client_req_id resolves immediately (not timed_out)
        const errApp = makeMockApp();
        const errView = errApp.terminals['sess-b2'].acpView;
        errView.agentState = 'idle';
        errApp._sendInput = vi.fn((sid, raw) => {
            const parsed = JSON.parse(raw);
            errView.items.push({
                kind: 'system',
                level: 'error',
                clientReqId: parsed.client_req_id,
                text: 'LLM provider switch in progress',
            });
            return true;
        });
        const errReg = createBuiltinTools({ app: errApp, state: { createdSessions: new Map(), plan: [], scope: normalizeScope(null) } });
        const errRes = await errReg.execute('acp_session_prompt', { session_id: 'sess-b2', text: 'fast fail', timeout_ms: 1500 }, { app: errApp });
        expect(errRes.ok).toBe(true);
        expect(errRes.result.timed_out).toBe(false);
        expect(errRes.result.error).toContain('LLM provider switch in progress');
    });

    it('prompts on demand when scope is empty or target is unauthorized and applies user grant', async () => {
        const app = makeMockApp();
        const emptyScope = normalizeScope({ mode: 'scoped', deviceIds: [], sessionIds: [] });
        const state = { createdSessions: new Map(), plan: [], scope: emptyScope };
        const reg = createBuiltinTools({ app, state });
        const scopePrompts = [];
        const harness = new AgentHarness({
            app,
            registry: reg,
            store: null,
            profile: { id: 'p1', protocol: 'openai', model: 'deepseek-v4.1-flash' },
            transportFor: () => null,
            config: { scope: emptyScope, state },
            storage: null,
            ui: {
                askScopeGrant: async (info) => {
                    scopePrompts.push(info);
                    if (info.kind === 'pick') {
                        return { action: 'grant_selected', deviceIds: ['dev-a'], sessionIds: [] };
                    }
                    if (info.kind === 'session' && info.sessionId === 'sess-b2') {
                        return { action: 'grant_session', sessionId: 'sess-b2' };
                    }
                    return { action: 'deny' };
                },
            },
            deps: { perm: permMod, provider: providerMod },
        });

        // 1. Empty scope on device_list prompts inline picker -> grants dev-a -> returns only dev-a
        const listResults = await harness._executeCalls([
            { id: 'c1', name: 'device_list', input: {} },
        ]);
        expect(scopePrompts).toHaveLength(1);
        expect(scopePrompts[0].kind).toBe('pick');
        const listBlock = listResults[0].block || listResults[0];
        expect(listBlock.is_error).toBeFalsy();
        expect(listBlock.content).toContain('dev-a');
        expect(listBlock.content).not.toContain('dev-b');

        // 2. Unauthorized session sess-b2 prompts per-session grant -> allowed
        const acpResults = await harness._executeCalls([
            { id: 'c2', name: 'acp_session_read', input: { session_id: 'sess-b2' } },
        ]);
        expect(scopePrompts).toHaveLength(2);
        expect(scopePrompts[1].kind).toBe('session');
        const acpBlock = acpResults[0].block || acpResults[0];
        expect(acpBlock.is_error).toBeFalsy();
        expect(acpBlock.content).toContain('claude');

        // 3. Unauthorized session sess-b1 declined -> returns scope refusal
        const denyResults = await harness._executeCalls([
            { id: 'c3', name: 'terminal_read', input: { session_id: 'sess-b1' } },
        ]);
        expect(scopePrompts).toHaveLength(3);
        const denyBlock = denyResults[0].block || denyResults[0];
        expect(denyBlock.is_error).toBe(true);
        expect(denyBlock.content).toMatch(/Scope isolation/i);
    });
});
