import { describe, it, expect } from 'vitest';
import { ToolRegistry, keySequenceFor, readTerminalTail } from '../../agent/tools.js';

describe('ToolRegistry', () => {
    it('hard-errors on name collision instead of shadowing', () => {
        const reg = new ToolRegistry();
        reg.register({ name: 'x', description: '', input_schema: {}, run: async () => 1 });
        expect(() => reg.register({ name: 'x', description: '', input_schema: {}, run: async () => 2 }))
            .toThrow('tool name collision: x');
    });

    it('rejects invalid tool names', () => {
        const reg = new ToolRegistry();
        expect(() => reg.register({ name: 'Bad-Name' })).toThrow();
        expect(() => reg.register({ name: '1abc' })).toThrow();
    });

    it('defs() filters by the allowed view', () => {
        const reg = new ToolRegistry();
        reg.register({ name: 'a', description: 'da', input_schema: {}, run: async () => 1 });
        reg.register({ name: 'b', description: 'db', input_schema: {}, run: async () => 2 });
        expect(reg.defs(['a']).map((d) => d.name)).toEqual(['a']);
    });

    it('execute refuses tools outside the allowed view (definition/execution symmetry)', async () => {
        const reg = new ToolRegistry();
        reg.register({ name: 'a', description: 'da', input_schema: {}, run: async () => ({ v: 1 }) });
        const denied = await reg.execute('a', {}, {}, ['b']);
        expect(denied.ok).toBe(false);
        expect(denied.error).toContain('not available');
        const allowed = await reg.execute('a', {}, {}, ['a']);
        expect(allowed).toEqual({ ok: true, result: { v: 1 } });
    });

    it('execute reports unknown tools and timeouts as errors, not throws', async () => {
        const reg = new ToolRegistry();
        const unknown = await reg.execute('nope', {}, {});
        expect(unknown.ok).toBe(false);
        reg.register({ name: 'slow', description: '', input_schema: {}, timeout_ms: 20, run: () => new Promise(() => {}) });
        const timedOut = await reg.execute('slow', {}, {});
        expect(timedOut.ok).toBe(false);
        expect(timedOut.error).toContain('timeout');
    });

    it('does not invoke a tool when its parent signal is already aborted', async () => {
        const reg = new ToolRegistry();
        const controller = new AbortController();
        let called = false;
        reg.register({
            name: 'blocked', description: '', input_schema: {},
            run: async () => { called = true; return 1; },
        });
        controller.abort();
        const out = await reg.execute('blocked', {}, { signal: controller.signal });
        expect(out.ok).toBe(false);
        expect(out.error).toContain('cancelled');
        expect(called).toBe(false);
    });

    it('aborts a running tool promptly and passes a linked local signal', async () => {
        const reg = new ToolRegistry();
        const controller = new AbortController();
        let localSignal;
        reg.register({
            name: 'waiter', description: '', timeout_ms: 0, input_schema: {},
            run: (_args, ctx) => {
                localSignal = ctx.signal;
                return new Promise(() => {});
            },
        });
        const execution = reg.execute('waiter', {}, { signal: controller.signal });
        await new Promise((resolve) => setTimeout(resolve, 0));
        controller.abort();
        const out = await execution;
        expect(out.ok).toBe(false);
        expect(out.error).toContain('cancelled');
        expect(localSignal).toBeDefined();
        expect(localSignal.aborted).toBe(true);
    });

    it('aborts the tool signal on timeout and reports timeout', async () => {
        const reg = new ToolRegistry();
        let localSignal;
        reg.register({
            name: 'timed', description: '', timeout_ms: 15, input_schema: {},
            run: (_args, ctx) => {
                localSignal = ctx.signal;
                return new Promise(() => {});
            },
        });
        const out = await reg.execute('timed', {}, {});
        expect(out.ok).toBe(false);
        expect(out.error).toContain('timeout');
        expect(localSignal).toBeDefined();
        expect(localSignal.aborted).toBe(true);
    });

    it('removes the parent abort listener after a tool finishes', async () => {
        const reg = new ToolRegistry();
        const controller = new AbortController();
        let localSignal;
        reg.register({
            name: 'done', description: '', input_schema: {},
            run: (_args, ctx) => { localSignal = ctx.signal; return 'ok'; },
        });
        await expect(reg.execute('done', {}, { signal: controller.signal }))
            .resolves.toEqual({ ok: true, result: 'ok' });
        controller.abort();
        expect(localSignal.aborted).toBe(false);
    });

    it('rejects missing, wrong-type, and enum arguments before run', async () => {
        const reg = new ToolRegistry();
        let called = false;
        reg.register({
            name: 'typed',
            description: '',
            input_schema: {
                type: 'object',
                properties: {
                    session_id: { type: 'string' },
                    mode: { type: 'string', enum: ['screen', 'tail'] },
                },
                required: ['session_id', 'mode'],
            },
            run: async () => { called = true; return 1; },
        });
        const missing = await reg.execute('typed', { session_id: 's' }, {});
        expect(missing.ok).toBe(false);
        expect(missing.error).toContain('mode is required');
        const wrongType = await reg.execute('typed', { session_id: 7, mode: 'tail' }, {});
        expect(wrongType.ok).toBe(false);
        expect(wrongType.error).toContain('session_id must be a string');
        const badEnum = await reg.execute('typed', { session_id: 's', mode: 'exec' }, {});
        expect(badEnum.ok).toBe(false);
        expect(badEnum.error).toContain('mode must be one of');
        expect(called).toBe(false);
    });

    // issue #16, review round 7: a tool's word about its own result (the MCP
    // tools: the tool set a call confirmed) goes to the harness apart from the
    // result — the model reads the result alone.
    it('hands what a tool says about its result to the harness apart from the result, and only when it says something (round 7)', async () => {
        const reg = new ToolRegistry();
        reg.register({ name: 'says', description: '', input_schema: {}, run: async (args, ctx) => { ctx.meta.note = 'x'; return { for: 'the model' }; } });
        reg.register({ name: 'quiet', description: '', input_schema: {}, run: async () => ({ for: 'the model' }) });
        expect(await reg.execute('says', {}, {})).toEqual({ ok: true, result: { for: 'the model' }, meta: { note: 'x' } });
        expect(await reg.execute('quiet', {}, {})).toEqual({ ok: true, result: { for: 'the model' } });
    });

    it('timeout_ms: 0 disables the cap entirely (review M1)', async () => {
        const reg = new ToolRegistry();
        let release;
        const gate = new Promise((resolve) => { release = resolve; });
        reg.register({ name: 'waiter', description: '', input_schema: {}, timeout_ms: 0, run: () => gate });
        const execution = reg.execute('waiter', {}, {});
        // Still pending far beyond the default 30s would have killed it —
        // resolve it manually to prove the run survived uncapped.
        await new Promise((r) => setTimeout(r, 30));
        release({ answer: 42 });
        const out = await execution;
        expect(out).toEqual({ ok: true, result: { answer: 42 } });
    });
});

describe('built-in tool timeout registration (review M1)', () => {
    it('pins ask_user unbounded and terminal_wait above its schema max', async () => {
        const { createBuiltinTools } = await import('../../agent/tools.js');
        const registry = createBuiltinTools({ app: {}, state: { createdSessions: new Map(), plan: [] } });
        expect(registry.get('ask_user').timeout_ms).toBe(0);
        expect(registry.get('terminal_wait').timeout_ms).toBeGreaterThanOrEqual(125000);
    });
});

describe('built-in tool cancellation', () => {
    it('cancels terminal_wait polling and disposes its render listener', async () => {
        const originalWebSocket = globalThis.WebSocket;
        globalThis.WebSocket = { OPEN: 1 };
        let disposed = false;
        try {
            const entry = {
                ws: { readyState: 1 },
                term: {
                    cols: 80,
                    rows: 24,
                    buffer: {
                        active: {
                            baseY: 0,
                            length: 1,
                            cursorX: 0,
                            cursorY: 0,
                            getLine: () => ({ translateToString: () => '' }),
                        },
                    },
                    onRender: () => ({ dispose: () => { disposed = true; } }),
                },
            };
            const { createBuiltinTools } = await import('../../agent/tools.js');
            const registry = createBuiltinTools({
                app: {
                    sessions: [{ id: 's1' }],
                    terminals: { s1: entry },
                    _openSessionWS: () => { throw new Error('must not open an existing session'); },
                },
                state: { createdSessions: new Map(), plan: [] },
            });
            const controller = new AbortController();
            const execution = registry.execute('terminal_wait', {
                session_id: 's1', pattern: 'never', timeout_ms: 120000,
            }, { signal: controller.signal });
            await new Promise((resolve) => setTimeout(resolve, 0));
            controller.abort();
            const out = await execution;
            expect(out.ok).toBe(false);
            expect(out.error).toContain('cancelled');
            expect(disposed).toBe(true);
        } finally {
            if (originalWebSocket === undefined) delete globalThis.WebSocket;
            else globalThis.WebSocket = originalWebSocket;
        }
    });

    it('does not send terminal input after cancellation while attach waits', async () => {
        const originalWebSocket = globalThis.WebSocket;
        globalThis.WebSocket = { OPEN: 1 };
        try {
            let sends = 0;
            const { createBuiltinTools } = await import('../../agent/tools.js');
            const registry = createBuiltinTools({
                app: {
                    sessions: [{ id: 's1' }],
                    terminals: { s1: { ws: { readyState: 0 }, e2eReady: false } },
                    _openSessionWS: () => {},
                    _sendInput: () => { sends += 1; },
                },
                state: { createdSessions: new Map(), plan: [] },
            });
            const controller = new AbortController();
            const execution = registry.execute('terminal_write', {
                session_id: 's1', text: 'danger',
            }, { signal: controller.signal });
            await new Promise((resolve) => setTimeout(resolve, 0));
            controller.abort();
            const out = await execution;
            expect(out.ok).toBe(false);
            expect(out.error).toContain('cancelled');
            expect(sends).toBe(0);
        } finally {
            if (originalWebSocket === undefined) delete globalThis.WebSocket;
            else globalThis.WebSocket = originalWebSocket;
        }
    });

    it('does not continue session creation after cancellation of its request', async () => {
        let resolveApi;
        let apiCalls = 0;
        let openCalls = 0;
        let refreshCalls = 0;
        const app = {
            sessions: [],
            terminals: {},
            api: () => {
                apiCalls += 1;
                return new Promise((resolve) => { resolveApi = resolve; });
            },
            _openSessionWS: () => { openCalls += 1; },
            fetchSessions: () => { refreshCalls += 1; return Promise.resolve(); },
        };
        const state = { createdSessions: new Map(), plan: [] };
        const { createBuiltinTools } = await import('../../agent/tools.js');
        const registry = createBuiltinTools({ app, state });
        const controller = new AbortController();
        const execution = registry.execute('session_create', {
            device_id: 'device', client_key: 'key', cmd: 'bash',
        }, { signal: controller.signal });
        await new Promise((resolve) => setTimeout(resolve, 0));
        expect(apiCalls).toBe(1);
        controller.abort();
        const out = await execution;
        expect(out.ok).toBe(false);
        expect(out.error).toContain('may still complete');
        resolveApi({ id: 'new-session' });
        await new Promise((resolve) => setTimeout(resolve, 0));
        expect(state.createdSessions.has('new-session')).toBe(false);
        expect(openCalls).toBe(0);
        expect(refreshCalls).toBe(0);
    });
});

describe('session_create keeps exec params off the HTTP create (audit #2)', () => {
    it('POST body is routing-only; the tool inputs ride the local pending params', async () => {
        const originalWebSocket = globalThis.WebSocket;
        globalThis.WebSocket = { OPEN: 1 };
        try {
            let seenBody = null;
            let resolveApi;
            const app = {
                sessions: [],
                terminals: {},
                api: () => new Promise((resolve) => {
                    resolveApi = resolve;
                    return { then: undefined };
                }),
                fetchSessions: async () => {},
                _openSessionWS: () => {},
            };
            app.api = (_m, _p, body) => {
                seenBody = body;
                return new Promise((resolve) => { resolveApi = resolve; });
            };
            const { createBuiltinTools } = await import('../../agent/tools.js');
            const registry = createBuiltinTools({ app, state: { createdSessions: new Map(), plan: [] } });
            const controller = new AbortController();
            const execution = registry.execute('session_create', {
                device_id: 'device', client_key: 'key', cmd: 'bash', cwd: '/srv',
            }, { signal: controller.signal });
            await new Promise((resolve) => setTimeout(resolve, 0));
            expect(seenBody).toEqual({ device_id: 'device', client_key: 'key', cols: 120, rows: 32 });

            resolveApi({ id: 'sid-x' });
            await new Promise((resolve) => setTimeout(resolve, 0));
            // The tool's LOCAL inputs live in the #211 pending-create params.
            const pending = app._agentPendingCreates && app._agentPendingCreates.get('sid-x');
            expect(pending && pending.params.cmd).toBe('bash');
            expect(pending && pending.params.cwd).toBe('/srv');

            controller.abort();
            const out = await execution;
            expect(out.ok).toBe(false);
        } finally {
            if (originalWebSocket === undefined) delete globalThis.WebSocket;
            else globalThis.WebSocket = originalWebSocket;
        }
    });
});

describe('mcp_list_tools registry discovery (win-test real-device finding)', () => {
    const mcpApp = (mcp) => ({
        _hostInvoke: async () => {},
        _shellInfo: { agent: { mcp: true } },
        _agentMcp: mcp,
    });

    it('lists registry server names without spawning when server is omitted', async () => {
        const { createBuiltinTools } = await import('../../agent/tools.js');
        let spawned = false;
        const app = mcpApp({
            listRegistry: async () => ([ // bare Vec shape (real-device lesson)
                { name: 'echo', command: '/home/alice/bin/node', args: ['s.js'] },
            ]),
            ensureServer: async () => { spawned = true; return { server: 'x', tools: [] }; },
        });
        const registry = createBuiltinTools({ app, state: { createdSessions: new Map(), plan: [] } });
        const out = await registry.execute('mcp_list_tools', {}, {});
        expect(out.ok).toBe(true);
        expect(spawned).toBe(false);
        // Names only: the command is a local absolute path (issue #16, P3
        // review) — the model needs nothing else to pick a server.
        expect(out.result).toEqual({
            servers: [{ name: 'echo' }],
        });
        expect(JSON.stringify(out.result)).not.toContain('/home/alice');
    });

    // issue #16, review round 7: the publication a call confirmed is the
    // harness's to bind a deferred "always" to — apart from the result.
    it('hands the publication a call confirmed to the harness, apart from the result (round 7)', async () => {
        const { createBuiltinTools } = await import('../../agent/tools.js');
        const publication = { print: 'abc', epoch: 3 };
        const app = mcpApp({
            listRegistry: async () => [],
            ensureServer: async () => ({ server: 'echo', tools: [], publication }),
            callTool: async () => ({ content: [{ type: 'text', text: 'ran' }], is_error: false, publication }),
        });
        const registry = createBuiltinTools({ app, state: { createdSessions: new Map(), plan: [] } });
        expect(await registry.execute('mcp_list_tools', { server: 'echo' }, {}))
            .toEqual({ ok: true, result: { server: 'echo', tools: [] }, meta: { publication } });
        expect(await registry.execute('mcp_call', { server: 'echo', tool: 'ping' }, {}))
            .toEqual({ ok: true, result: { content: [{ type: 'text', text: 'ran' }], is_error: false }, meta: { publication } });
    });

    // issue #16, review round 9: a tool the server reports as failed confirms
    // nothing to remember — whatever the client hands along, no publication
    // goes with an error.
    it('hands no publication to the harness for a tool the server reports as failed (round 9)', async () => {
        const { createBuiltinTools } = await import('../../agent/tools.js');
        const publication = { print: 'abc', epoch: 3 };
        const app = mcpApp({
            listRegistry: async () => [],
            callTool: async () => ({ content: [{ type: 'text', text: 'boom' }], is_error: true, publication }),
        });
        const registry = createBuiltinTools({ app, state: { createdSessions: new Map(), plan: [] } });
        expect(await registry.execute('mcp_call', { server: 'echo', tool: 'ping' }, {}))
            .toEqual({ ok: true, result: { content: [{ type: 'text', text: 'boom' }], is_error: true } });
    });

    // issue #16 W8-08: registration args can hold a token the user typed into
    // the form; the registry listing used to hand them to the model.
    it('does not hand registration args to the model', async () => {
        const { createBuiltinTools } = await import('../../agent/tools.js');
        const app = mcpApp({
            listRegistry: async () => [
                { name: 'github', command: '/usr/local/bin/mcp', args: ['--token', 'ghp_SECRETVALUE'] },
            ],
        });
        const registry = createBuiltinTools({ app, state: { createdSessions: new Map(), plan: [] } });
        const out = await registry.execute('mcp_list_tools', {}, {});
        expect(JSON.stringify(out.result)).not.toContain('ghp_SECRETVALUE');
        expect(out.result.servers[0].args).toBeUndefined();
    });

    // issue #16 W8-08: naming a server launches the registered command (an
    // npx-style server resolves and runs whatever upstream ships now), so the
    // tool is classed mutating; core.js downgrades only the no-argument form.
    it('is classed mutating because the named form starts a process, the bare form does not', async () => {
        const { createBuiltinTools } = await import('../../agent/tools.js');
        const started = [];
        const app = mcpApp({
            listRegistry: async () => [{ name: 'echo', command: '/bin/mcp', args: [] }],
            ensureServer: async (name) => { started.push(name); return { server: name, tools: [] }; },
        });
        const registry = createBuiltinTools({ app, state: { createdSessions: new Map(), plan: [] } });
        // Pinned by what the two forms do, not by the wording of the
        // description the model reads (issue #16, P3 review).
        const bare = await registry.execute('mcp_list_tools', {}, {});
        expect(bare.ok).toBe(true);
        expect(started).toEqual([]);
        const named = await registry.execute('mcp_list_tools', { server: 'echo' }, {});
        expect(named.ok).toBe(true);
        expect(started).toEqual(['echo']);
        expect(registry.get('mcp_list_tools').risk).toBe('mutating');
        expect(registry.get('mcp_call').risk).toBe('mutating');
    });

    it('still spawns per server when a name is given', async () => {
        const { createBuiltinTools } = await import('../../agent/tools.js');
        let spawned = null;
        const app = mcpApp({
            listRegistry: async () => [],
            ensureServer: async (name) => { spawned = name; return { server: name, tools: [] }; },
        });
        const registry = createBuiltinTools({ app, state: { createdSessions: new Map(), plan: [] } });
        const out = await registry.execute('mcp_list_tools', { server: 'echo' }, {});
        expect(out.ok).toBe(true);
        expect(spawned).toBe('echo');
        expect(out.result.server).toBe('echo');
    });

    // issue #16, P3 review ①: the argument check execute() applies is
    // available on its own, so the harness can refuse a call before any
    // permission is asked for; the text is the one execute() returns, and
    // such a call never reaches the tool (nothing starts).
    it('validate() reports exactly what execute() refuses, and nothing for a sound call', async () => {
        const { createBuiltinTools } = await import('../../agent/tools.js');
        const app = mcpApp({
            listRegistry: async () => [],
            ensureServer: async () => { throw new Error('must not start'); },
            callTool: async () => { throw new Error('must not call'); },
        });
        const registry = createBuiltinTools({ app, state: { createdSessions: new Map(), plan: [] } });
        const refused = [
            ['mcp_call', { server: ['echo'], tool: 'ping' }],
            ['mcp_call', { server: { toString: 1, valueOf: 1 }, tool: 'ping' }],
            ['mcp_list_tools', { server: 7 }],
            ['mcp_list_tools', { server: ['echo'] }],
            ['mcp_call', { server: 'echo' }],
        ];
        for (const [name, input] of refused) {
            const out = await registry.execute(name, input, {});
            expect(out.ok, name + ' ' + JSON.stringify(input)).toBe(false);
            expect(out.error).toMatch(/^invalid arguments for /);
            expect(registry.validate(name, input), name + ' ' + JSON.stringify(input)).toBe(out.error);
        }
        expect(registry.validate('mcp_list_tools', {})).toBeNull();
        expect(registry.validate('mcp_list_tools', { server: 'echo' })).toBeNull();
        expect(registry.validate('mcp_call', { server: 'echo', tool: 'ping', args: { a: 1 } })).toBeNull();
        expect(registry.validate('mcp_call', undefined)).toMatch(/^invalid arguments for mcp_call: /); // tool is required
        expect(registry.validate('no_such_tool', {})).toBe('unknown tool: no_such_tool');
    });
});

describe('keySequenceFor', () => {
    it('maps named keys and ctrl combos', () => {
        expect(keySequenceFor('enter')).toEqual({ seq: '\r' });
        expect(keySequenceFor('Ctrl-C')).toEqual({ seq: '\x03' });
        expect(keySequenceFor('f5')).toEqual({ seq: '\x1b[15~' });
        expect(keySequenceFor('meta-evil')).toBeNull();
    });
});

describe('readTerminalTail', () => {
    it('reads the last N lines with cursor info', () => {
        const lines = [];
        for (let i = 0; i < 100; i += 1) lines.push({ translateToString: () => 'line-' + i });
        const entry = {
            term: {
                cols: 80, rows: 24,
                buffer: { active: { baseY: 0, length: 100, cursorX: 3, cursorY: 99, getLine: (i) => lines[i] } },
            },
        };
        const tail = readTerminalTail(entry, 5);
        expect(tail.lines).toEqual(['line-95', 'line-96', 'line-97', 'line-98', 'line-99']);
        expect(tail.cursor).toEqual({ x: 3, y: 99 });
    });
});
