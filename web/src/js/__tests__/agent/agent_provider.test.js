import { describe, it, expect } from 'vitest';
import {
    blocksToOpenAIMessages,
    openaiAggregateToolCalls,
    openaiAggToBlocks,
    createAnthropicAggregator,
    createOmtnTransport,
    createSSEParser,
    streamCompletion,
    estimateTokens,
    estimateMessageTokens,
    truncateMiddle,
    joinEndpoint,
    classifyProviderError,
    providerHeaders,
} from '../../agent/provider.js';

describe('blocksToOpenAIMessages', () => {
    it('converts assistant tool_use into tool_calls', () => {
        const out = blocksToOpenAIMessages([
            { role: 'assistant', blocks: [
                { type: 'text', text: 'running it' },
                { type: 'tool_use', id: 'call_1', name: 'session_list', input: {} },
            ] },
        ]);
        expect(out).toEqual([{
            role: 'assistant',
            content: 'running it',
            tool_calls: [{ id: 'call_1', type: 'function', function: { name: 'session_list', arguments: '{}' } }],
        }]);
    });

    it('splits tool_result blocks into role:tool messages with error prefix', () => {
        const out = blocksToOpenAIMessages([
            { role: 'user', blocks: [
                { type: 'tool_result', tool_use_id: 'call_1', content: 'ok output' },
                { type: 'tool_result', tool_use_id: 'call_2', content: 'boom', is_error: true },
                { type: 'text', text: 'and a note' },
            ] },
        ]);
        expect(out).toEqual([
            { role: 'tool', tool_call_id: 'call_1', content: 'ok output' },
            { role: 'tool', tool_call_id: 'call_2', content: '[tool execution failed] boom' },
            { role: 'user', content: 'and a note' },
        ]);
    });

    it('emits empty content for empty user messages', () => {
        expect(blocksToOpenAIMessages([{ role: 'user', blocks: [] }]))
            .toEqual([{ role: 'user', content: '' }]);
    });
});

describe('openai stream aggregation', () => {
    it('accumulates chunked tool_call arguments by index', () => {
        let agg = openaiAggregateToolCalls(null, { content: 'thinking' });
        agg = openaiAggregateToolCalls(agg, { tool_calls: [{ index: 0, id: 'a', function: { name: 'terminal_', arguments: '{"ses' } }] });
        agg = openaiAggregateToolCalls(agg, { tool_calls: [{ index: 0, function: { name: 'write', arguments: 'sion_id":"s1"}' } }] });
        const blocks = openaiAggToBlocks(agg, {});
        expect(blocks.blocks).toEqual([
            { type: 'text', text: 'thinking' },
            { type: 'tool_use', id: 'a', name: 'terminal_write', input: { session_id: 's1' } },
        ]);
        expect(blocks.stop_reason).toBe('tool_use');
    });

    it('wraps malformed JSON as _invalid_json for self-correction', () => {
        const agg = openaiAggregateToolCalls(null, { tool_calls: [{ index: 0, id: 'b', function: { name: 'x', arguments: '{oops' } }] });
        const blocks = openaiAggToBlocks(agg, {});
        expect(blocks.blocks[0].input).toEqual({ _invalid_json: '{oops' });
    });
});

describe('anthropic aggregator', () => {
    it('assembles text and tool_use blocks from SSE events', () => {
        const agg = createAnthropicAggregator();
        agg.handle('message_start', { message: { usage: { input_tokens: 10, output_tokens: 0 } } });
        agg.handle('content_block_start', { index: 0, content_block: { type: 'text' } });
        agg.handle('content_block_delta', { index: 0, delta: { type: 'text_delta', text: 'hello ' } });
        agg.handle('content_block_delta', { index: 0, delta: { type: 'text_delta', text: 'world' } });
        agg.handle('content_block_stop', { index: 0 });
        agg.handle('content_block_start', { index: 1, content_block: { type: 'tool_use', id: 'tu_1', name: 'session_list' } });
        agg.handle('content_block_delta', { index: 1, delta: { type: 'input_json_delta', partial_json: '{"a":1' } });
        agg.handle('content_block_delta', { index: 1, delta: { type: 'input_json_delta', partial_json: '}' } });
        agg.handle('content_block_stop', { index: 1 });
        agg.handle('message_delta', { delta: { stop_reason: 'tool_use' }, usage: { output_tokens: 7 } });
        const done = agg.finalize();
        expect(done.blocks).toEqual([
            { type: 'text', text: 'hello world' },
            { type: 'tool_use', id: 'tu_1', name: 'session_list', input: { a: 1 } },
        ]);
        expect(done.stop_reason).toBe('tool_use');
        expect(done.usage).toEqual({ input_tokens: 10, output_tokens: 7 });
    });

    it('keeps partial text when the stream is cut mid-block', () => {
        const agg = createAnthropicAggregator();
        agg.handle('content_block_start', { index: 0, content_block: { type: 'text' } });
        agg.handle('content_block_delta', { index: 0, delta: { type: 'text_delta', text: 'partial' } });
        const done = agg.finalize();
        expect(done.blocks).toEqual([{ type: 'text', text: 'partial' }]);
    });

    it('surfaces mid-stream error events instead of finalizing empty (review M9)', () => {
        const agg = createAnthropicAggregator();
        agg.handle('content_block_start', { index: 0, content_block: { type: 'text' } });
        agg.handle('content_block_delta', { index: 0, delta: { type: 'text_delta', text: 'some text' } });
        agg.handle('error', { error: { type: 'overloaded_error', message: 'Overloaded' } });
        expect(() => agg.finalize()).toThrow(/overloaded/i);
    });
});

describe('omtn transport abort (review M2)', () => {
    function fakeRig() {
        const listeners = new Map();
        const listen = (name, cb) => {
            listeners.set(name, cb);
            return async () => { listeners.delete(name); };
        };
        const invokeFetch = async () => {
            /* native side started; no terminal event will ever arrive */
        };
        return { listen, invokeFetch, listeners };
    }

    it('rejects with AbortError when the signal fires mid-stream', async () => {
        const rig = fakeRig();
        const transport = createOmtnTransport(rig.invokeFetch, rig.listen, { deadlineMs: 60000 });
        const controller = new AbortController();
        const promise = transport.postStream({
            url: 'https://api.example.com/v1/chat/completions',
            headers: {}, body: {}, signal: controller.signal,
            onText: () => {},
        });
        await new Promise((r) => setTimeout(r, 10));
        controller.abort();
        await expect(promise).rejects.toMatchObject({ name: 'AbortError' });
    });

    it('resolves via the :done event when the stream completes', async () => {
        const rig = fakeRig();
        const transport = createOmtnTransport(rig.invokeFetch, rig.listen, { deadlineMs: 5000 });
        const promise = transport.postStream({
            url: 'https://api.example.com/v1/chat/completions',
            headers: {}, body: {}, onText: () => {},
        });
        await new Promise((r) => setTimeout(r, 10));
        const doneKey = [...rig.listeners.keys()].find((k) => k.endsWith(':done'));
        rig.listeners.get(doneKey)({ payload: { status: 200 } });
        await expect(promise).resolves.toEqual({ status: 200 });
    });
});

describe('streamCompletion secret scheme resolution', () => {
    // Captures the postStream opts; resolves immediately (empty turn).
    function captureTransport() {
        const captured = [];
        return {
            captured,
            postStream: async (opts) => { captured.push(opts); },
        };
    }
    const baseProfile = { protocol: 'anthropic', base_url: 'https://ark.example/api', model: 'm', secret_name: 'k' };

    it('defaults per protocol but honors an explicit profile scheme', async () => {
        const t = captureTransport();
        await streamCompletion({ profile: { ...baseProfile }, transport: t, messages: [] });
        expect(t.captured[0].secretScheme).toBe('x-api-key'); // anthropic default

        const t2 = captureTransport();
        await streamCompletion({
            profile: { ...baseProfile, secret_scheme: 'bearer' }, // ark-style bearer
            transport: t2, messages: [],
        });
        expect(t2.captured[0].secretScheme).toBe('bearer');
    });

    it('openai default is bearer and no secret means no scheme', async () => {
        const t = captureTransport();
        await streamCompletion({ profile: { ...baseProfile, protocol: 'openai' }, transport: t, messages: [] });
        expect(t.captured[0].secretScheme).toBe('bearer');

        const t2 = captureTransport();
        await streamCompletion({ profile: { ...baseProfile, secret_name: null }, transport: t2, messages: [] });
        expect(t2.captured[0].secretScheme).toBe(null);
    });

    // Real-device lesson (ace / ark): the streaming anthropic path had NO
    // full-path test — emit() threw on the first chunk and every SSE event
    // after it was silently dropped. Replay a real single-chunk ark stream
    // (all events in one onText call, spaces inside JSON, usage on both
    // message_start and message_delta) through streamCompletion end to end.
    it('aggregates a full anthropic stream delivered as ONE chunk (real-device regression)', async () => {
        const sse = [
            'event: message_start',
            'data: {"type":"message_start","message":{"usage":{"input_tokens":38,"output_tokens":1}}}',
            '',
            'event: content_block_start',
            'data: {"type": "content_block_start", "index":0, "content_block": {"type": "text", "text": ""}}',
            '',
            'event: content_block_delta',
            'data: {"type": "content_block_delta", "index":0, "delta":{"type": "text_delta", "text":"ok"}}',
            '',
            'event: content_block_stop',
            'data: {"type": "content_block_stop", "index": 0}',
            '',
            'event: message_delta',
            'data: {"type": "message_delta", "delta":{"stop_reason":"end_turn"},"usage":{"input_tokens":38,"output_tokens":1}}',
            '',
            'event: message_stop',
            'data: {"type": "message_stop"}',
            '',
            '',
        ].join('\n');
        const deltas = [];
        const transport = {
            postStream: async (opts) => {
                opts.onText(sse); // single chunk, like the native bridge delivers
                return { status: 200 };
            },
        };
        const out = await streamCompletion({
            profile: { ...baseProfile },
            transport,
            system: 'be terse',
            messages: [{ role: 'user', blocks: [{ type: 'text', text: 'say ok' }] }],
            tools: [],
            onDelta: (t) => deltas.push(t),
        });
        expect(out.blocks).toEqual([{ type: 'text', text: 'ok' }]);
        expect(out.stop_reason).toBe('end_turn');
        expect(out.usage).toEqual({ input_tokens: 38, output_tokens: 1 });
        expect(deltas.join('')).toBe('ok');
    });
});

describe('createSSEParser', () => {
    it('parses events across chunk boundaries', () => {
        const parser = createSSEParser();
        let events = parser.feed('event: message_start\nda');
        expect(events).toEqual([]);
        events = parser.feed('ta: {"x":1}\n\n');
        expect(events).toEqual([{ event: 'message_start', data: '{"x":1}' }]);
    });

    it('ignores comments and joins multi-line data', () => {
        const parser = createSSEParser();
        const events = parser.feed(': heartbeat\ndata: line1\ndata: line2\n\n');
        expect(events).toEqual([{ event: null, data: 'line1\nline2' }]);
    });

    it('handles CRLF', () => {
        const parser = createSSEParser();
        const events = parser.feed('data: hi\r\n\r\n');
        expect(events).toEqual([{ event: null, data: 'hi' }]);
    });
});

describe('token estimation / truncation', () => {
    it('estimates CJK as ~1 token per char', () => {
        expect(estimateTokens('你好')).toBe(2);
        expect(estimateTokens('abcdefgh')).toBe(2);
    });

    it('estimates message blocks', () => {
        const tokens = estimateMessageTokens([
            { role: 'user', blocks: [{ type: 'text', text: '你好' }, { type: 'tool_result', tool_use_id: 'x', content: 'abcdefgh' }] },
        ]);
        expect(tokens).toBe(4);
    });

    it('truncates the middle with an explicit marker (byte budget)', () => {
        const out = truncateMiddle('a'.repeat(50) + 'MIDDLE' + 'b'.repeat(50), 40);
        expect(out).toContain('[tool output truncated, original 106 bytes]');
        expect(out.startsWith('a'.repeat(28))).toBe(true);
        expect(out.endsWith('b'.repeat(12))).toBe(true);
    });

    it('caps CJK output by bytes, not chars (契约 §3.1)', () => {
        const cjk = '中'.repeat(5000); // 5000 chars = 15000 UTF-8 bytes
        const out = truncateMiddle(cjk, 10000);
        expect(out).toContain('original 15000 bytes');
        // head budget = 7000 bytes; a split character at the cut edge becomes
        // one U+FFFD replacement (3 bytes) — allow that single-char tolerance.
        const kept = out.split('\n[tool output truncated')[0];
        expect(new TextEncoder().encode(kept).length).toBeLessThanOrEqual(7003);
    });
});

describe('joinEndpoint', () => {
    it('appends /v1 paths and tolerates bases already ending in /v1', () => {
        expect(joinEndpoint('https://api.x.com', '/v1/messages')).toBe('https://api.x.com/v1/messages');
        expect(joinEndpoint('https://api.x.com/v1/', '/v1/messages')).toBe('https://api.x.com/v1/messages');
        expect(joinEndpoint('https://relay.local/api', '/v1/chat/completions')).toBe('https://relay.local/api/v1/chat/completions');
    });
});

describe('classifyProviderError', () => {
    it('classifies status-coded errors', () => {
        expect(classifyProviderError({ status: 429 })).toBe('rate_limited');
        expect(classifyProviderError({ status: 401 })).toBe('unauthorized');
        expect(classifyProviderError({ status: 400, message: 'maximum context length exceeded' })).toBe('context_window_exceeded');
        expect(classifyProviderError({ message: 'Failed to fetch' })).toBe('transport');
        expect(classifyProviderError({ message: 'weird' })).toBe('api_error');
    });
});

describe('providerHeaders', () => {
    it('selects auth headers per protocol', () => {
        const anth = providerHeaders({ protocol: 'anthropic' }, { directApiKey: 'k' });
        expect(anth['x-api-key']).toBe('k');
        expect(anth['anthropic-version']).toBe('2023-06-01');
        const oai = providerHeaders({ protocol: 'openai' }, { directApiKey: 'k' });
        expect(oai.authorization).toBe('Bearer k');
    });

    it('merges extra headers and expands {{session_id}} templates', () => {
        const h = providerHeaders(
            {
                protocol: 'anthropic',
                extra_headers: {
                    'x-custom': '1',
                    'x-opencode-session': '{{session_id}}',
                    'x-trace': 'sess-{{session_id}}-end',
                },
            },
            { sessionId: 'ses_abc123\r\n' },
        );
        expect(h['x-custom']).toBe('1');
        expect(h['x-opencode-session']).toBe('ses_abc123');
        expect(h['x-trace']).toBe('sess-ses_abc123-end');

        const fallback = providerHeaders(
            { protocol: 'anthropic', extra_headers: { 'x-opencode-session': '{{session_id}}' } },
            {},
        );
        expect(fallback['x-opencode-session']).toBe('osan');
    });

    it('respects secret_scheme for directApiKey across protocols', () => {
        const anthBearer = providerHeaders(
            { protocol: 'anthropic', secret_scheme: 'bearer' },
            { directApiKey: 'k' },
        );
        expect(anthBearer.authorization).toBe('Bearer k');
        expect(anthBearer['x-api-key']).toBeUndefined();
        expect(anthBearer['anthropic-version']).toBe('2023-06-01');

        const oaiApiKey = providerHeaders(
            { protocol: 'openai', secret_scheme: 'x-api-key' },
            { directApiKey: 'k' },
        );
        expect(oaiApiKey['x-api-key']).toBe('k');
        expect(oaiApiKey.authorization).toBeUndefined();
    });
});

describe('omtn asynchronous subscriptions', () => {
    it('waits for every listener before fetching and releases resolved handles', async () => {
        const listeners = new Map();
        let removed = 0;
        const listen = async (name, fn) => {
            await new Promise((r) => setTimeout(r, 1));
            listeners.set(name, fn);
            return () => { removed++; listeners.delete(name); };
        };
        const invoke = async (_, args) => {
            expect(listeners.size).toBe(3);
            listeners.get('agent-http:' + args.request_id + ':done')({ payload: { status: 200 } });
        };
        const t = createOmtnTransport(invoke, listen);
        await expect(t.postStream({ url: 'https://api.example.com', body: {}, headers: {}, onText() {} })).resolves.toEqual({ status: 200 });
        expect(removed).toBe(3);
        expect(listeners.size).toBe(0);
    });
    it('does not launch a native request for an already aborted signal', async () => {
        let invoked = false;
        const controller = new AbortController(); controller.abort();
        const t = createOmtnTransport(async () => { invoked = true; }, async () => () => {});
        await expect(t.postStream({ signal: controller.signal, body: {}, onText() {} })).rejects.toMatchObject({ name: 'AbortError' });
        expect(invoked).toBe(false);
    });
    it('abort releases UI even when fetch IPC has not returned and requests native cancellation', async () => {
        const commands = [];
        const controller = new AbortController();
        const t = createOmtnTransport((cmd) => {
            commands.push(cmd);
            if (cmd === 'agent_http_fetch') { queueMicrotask(() => controller.abort()); return new Promise(() => {}); }
            return Promise.resolve();
        }, async () => () => {}, { canCancel: true });
        await expect(t.postStream({ signal: controller.signal, body: {}, onText() {} })).rejects.toMatchObject({ name: 'AbortError' });
        expect(commands).toEqual(['agent_http_fetch', 'agent_http_cancel']);
    });
    it('repeats cancellation after late native acceptance', async () => {
        const commands = [];
        let accept;
        const controller = new AbortController();
        const transport = createOmtnTransport((command) => {
            commands.push(command);
            if (command === 'agent_http_fetch') {
                queueMicrotask(() => controller.abort());
                return new Promise((resolve) => { accept = resolve; });
            }
            return Promise.resolve();
        }, async () => () => {}, { canCancel: true });
        await expect(transport.postStream({ signal: controller.signal, body: {}, onText() {} }))
            .rejects.toMatchObject({ name: 'AbortError' });
        accept();
        await new Promise((resolve) => setTimeout(resolve, 0));
        expect(commands).toEqual(['agent_http_fetch', 'agent_http_cancel', 'agent_http_cancel']);
    });

    it('joinEndpoint preserves query parameters, strips hash, and rejects embedded credentials', () => {
        expect(joinEndpoint('https://proxy.example.com/hub/v1/?region=test#frag', '/v1/models'))
            .toBe('https://proxy.example.com/hub/v1/models?region=test');
        expect(joinEndpoint('https://proxy.example.com/hub/v1/?region=test#frag', '/v1/chat/completions'))
            .toBe('https://proxy.example.com/hub/v1/chat/completions?region=test');
        expect(joinEndpoint('https://proxy.example.com/hub/v1/?region=test#frag', '/v1/messages'))
            .toBe('https://proxy.example.com/hub/v1/messages?region=test');
        expect(() => joinEndpoint('https://user:pw@proxy.example.com/v1', '/v1/models'))
            .toThrow(/credentials/);
    });

    it('joinEndpoint avoids duplicating /v1 on versioned provider bases (/v3, /v4, /v1beta/openai)', () => {
        expect(joinEndpoint('https://open.bigmodel.cn/api/paas/v4', '/v1/chat/completions'))
            .toBe('https://open.bigmodel.cn/api/paas/v4/chat/completions');
        expect(joinEndpoint('https://ark.cn-beijing.volces.com/api/v3', '/v1/chat/completions'))
            .toBe('https://ark.cn-beijing.volces.com/api/v3/chat/completions');
        expect(joinEndpoint('https://generativelanguage.googleapis.com/v1beta/openai', '/v1/chat/completions'))
            .toBe('https://generativelanguage.googleapis.com/v1beta/openai/chat/completions');
        expect(joinEndpoint('https://api.minimax.cn/anthropic/v1', '/v1/messages'))
            .toBe('https://api.minimax.cn/anthropic/v1/messages');
    });

    it('get passes headers_only and bounds stalled listener registration with late unlisten cleanup', async () => {
        const seenArgs = [];
        const listeners = new Map();
        const invoke = async (cmd, args) => {
            seenArgs.push({ cmd, args });
            if (cmd === 'agent_http_fetch') {
                queueMicrotask(() => {
                    const cb = listeners.get(`agent-http:${args.request_id}:done`);
                    if (cb) cb({ payload: { status: 200 } });
                });
            }
        };
        const listen = async (event, cb) => {
            listeners.set(event, cb);
            return () => { listeners.delete(event); };
        };
        const t = createOmtnTransport(invoke, listen);
        const res = await t.get({
            url: 'https://api.example.com/v1/models?region=test',
            headers: {},
            headersOnly: true,
            secretName: 'k1',
            secretScheme: 'bearer',
        });
        expect(res).toEqual({ status: 200 });
        expect(seenArgs[0].args.method).toBe('GET');
        expect(seenArgs[0].args.headers_only).toBe(true);
        expect(listeners.size).toBe(0);

        let resolveLateListen;
        let lateCleaned = false;
        const slowTransport = createOmtnTransport(
            async () => {},
            () => new Promise((resolve) => { resolveLateListen = resolve; }),
            { listenTimeoutMs: 25 },
        );
        await expect(slowTransport.get({ url: 'https://api.example.com/v1/models', headers: {}, headersOnly: true }))
            .rejects.toMatchObject({ code: 'timeout' });
        resolveLateListen(() => { lateCleaned = true; });
        await new Promise((resolve) => setTimeout(resolve, 0));
        expect(lateCleaned).toBe(true);
    });
});
