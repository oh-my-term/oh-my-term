// @vitest-environment jsdom
import { createServer } from 'node:http';
import { once } from 'node:events';
import { beforeEach, expect, it, onTestFinished } from 'vitest';
import { fragmentClass, readSource } from '../helpers/source.js';
import { AgentHarness } from '../../agent/core.js';
import { ToolRegistry } from '../../agent/tools.js';
import * as provider from '../../agent/provider.js';
import * as store from '../../agent/store.js';
import * as perm from '../../agent/perm.js';
import { createOmtI18n, OMT_I18N_DICTIONARIES } from '../../i18n.js';

const Settings = fragmentClass(readSource('js/agent_panel.js'));
const template = 'x-opencode-session: {{session_id}}';
const field = id => document.getElementById('agentProfile' + id);
const extraHeaders = count => Object.fromEntries(Array.from({ length: count }, (_, i) => ['x-header-' + i, 'value']));

beforeEach(() => {
    localStorage.clear();
    document.body.replaceChildren();
    window.__omtAgentStore = store;
    window.__omtAgentProvider = provider;
    window.__omtAgentPerm = perm;
});

it('设置页、连接测试和四种生成请求使用相同的认证方式与会话模板', async () => {
    const calls = [];
    const server = createServer((request, response) => {
        calls.push({ path: request.url, headers: request.headers });
        request.resume();
        if (request.method === 'GET') return response.end('{"data":[]}');
        response.setHeader('Content-Type', 'text/event-stream');
        response.end('event: content_block_start\ndata: {"index":0,"content_block":{"type":"text"}}\n\n'
            + 'event: content_block_delta\ndata: {"index":0,"delta":{"type":"text_delta","text":"ok"}}\n\n'
            + 'event: content_block_stop\ndata: {"index":0}\n\n'
            + 'event: message_delta\ndata: {"delta":{"stop_reason":"end_turn"}}\n\n');
    });
    server.listen(0, '127.0.0.1');
    await once(server, 'listening');
    onTestFinished(() => new Promise(resolve => server.close(resolve)));
    const app = new Settings();
    app._agentRenderAgentSettingsInto(document.body);
    const headers = field('ExtraHeaders');
    expect(headers.placeholder).toBe(template);
    field('Name').value = 'OpenCode Go';
    field('BaseUrl').value = `http://127.0.0.1:${server.address().port}/inference/go/anthropic/v1`;
    field('Protocol').value = 'anthropic';
    field('Scheme').value = 'bearer';
    document.querySelector('#agentModelRows input').value = 'example';
    headers.value = template;
    expect(app._agentSaveProfile()).toBe(true);
    expect(app._agentSettingsHasUnsavedChanges()).toBe(false);
    headers.value = template + '\nAuthorization: invalid';
    expect(app._agentSettingsHasUnsavedChanges()).toBe(true);
    expect(app._agentSaveProfile()).toBe(false);
    expect(document.activeElement).toBe(headers);
    expect(headers.selectionStart).toBe(template.length + 1);
    await app._agentTestProfileConnection();
    expect(calls).toHaveLength(0);
    app._agentLoadProfileForm();
    expect(headers.value).toBe(template);
    const [profile] = store.loadProfiles(localStorage);
    expect(profile.extra_headers).toEqual({ 'x-opencode-session': '{{session_id}}' });
    expect(profile.secret_scheme).toBe('bearer');
    field('ApiKey').value = 'test-key';
    await app._agentTestProfileConnection();
    const harness = new AgentHarness({
        app, profile, registry: new ToolRegistry(), store: null, storage: localStorage,
        deps: { provider, perm }, transportFor: app._agentTransportFor.bind(app),
        config: { sessionId: 'conversation-42', directApiKey: 'test-key' },
    });
    await harness.sendUserMessage('hello');
    await harness._forcedSummaryTurn();
    await harness._summarize([{ role: 'user', blocks: [{ type: 'text', text: 'x' }] }], '');
    await harness.generateTitle();
    // The test asks twice: the model list, then the model itself.
    expect(calls).toHaveLength(6);
    for (const [i, call] of calls.entries()) {
        expect(call.path).toBe('/inference/go/anthropic/v1/' + (i ? 'messages' : 'models'));
        expect(call.headers.authorization).toBe('Bearer test-key');
        expect(call.headers['x-api-key']).toBeUndefined();
        expect(call.headers['anthropic-version']).toBe('2023-06-01');
        expect(call.headers['x-opencode-session']).toBe(i > 1 ? 'conversation-42' : 'osan');
    }
    document.querySelector('.osan-preset-chip').click();
    expect(headers.value).toBe('');
    expect(field('Scheme').value).toBe('');
    expect(field('ApiKey').value).toBe('');
});

it.each([
    ['anthropic', 30],
    ['openai', 31],
])('按 %s 协议内建头算原生上限，序列化时不计入也不携带密钥', (protocol, max) => {
    const profile = {
        protocol, base_url: 'http://127.0.0.1', model: 'example', secret_scheme: 'X-Custom-Key',
    };
    const options = { transportKind: 'omtn', directApiKey: 'temporary-key' };
    for (const count of [30, 31, 32]) {
        const input = { ...profile, extra_headers: { ...extraHeaders(count), 'X-Header-0': 'last value' } };
        if (count > max) {
            expect(() => store.normalizeProfile(input, options)).toThrow(expect.objectContaining({ headerError: 'limit', max }));
            expect(() => provider.providerHeaders(input, options)).toThrow(expect.objectContaining({ headerError: 'limit', max }));
            continue;
        }
        store.saveProfiles(localStorage, [store.normalizeProfile(input, options)]);
        const [saved] = store.loadProfiles(localStorage);
        const serialized = JSON.stringify(provider.providerHeaders(saved, options));
        const headers = JSON.parse(serialized);
        expect(Object.keys(headers)).toHaveLength(count + (protocol === 'anthropic' ? 2 : 1));
        expect(headers['content-type']).toBe('application/json');
        expect(headers['anthropic-version']).toBe(protocol === 'anthropic' ? '2023-06-01' : undefined);
        expect(headers['X-Header-0']).toBe('last value');
        expect(headers['x-header-0']).toBeUndefined();
        expect(headers['x-custom-key']).toBeUndefined();
        expect(serialized).not.toContain('temporary-key');
    }
    for (const reserved of ['Content-Type', 'X-CUSTOM-KEY', ...(protocol === 'anthropic' ? ['Anthropic-Version'] : [])]) {
        const extra_headers = { [reserved]: 'value' };
        expect(() => store.normalizeProfile({ ...profile, extra_headers }, options))
            .toThrow(expect.objectContaining({ headerError: 'reserved' }));
    }
    if (protocol === 'openai') {
        const extra_headers = { 'Anthropic-Version': 'user version' };
        expect(provider.providerHeaders({ ...profile, extra_headers }, options)['Anthropic-Version']).toBe('user version');
    }
});

it.each([
    ['anthropic', 55],
    ['openai', 28],
])('按 %s 请求的 UTF-8 字节数校验原生请求头和会话模板', (protocol, builtInBytes) => {
    const profile = { protocol, base_url: 'http://127.0.0.1', model: 'example' };
    const native = { transportKind: 'omtn' };
    const value8KiB = '界'.repeat(2730) + 'é';
    const input = {
        ...profile,
        extra_headers: {
            'x-a': value8KiB,
            'x-b': value8KiB,
            'x-c': value8KiB,
            'x-d': 'd'.repeat(8192 - builtInBytes - 12 - 8) + '{{session_id}}',
        },
    };
    const saved = store.normalizeProfile(input, native);
    const headers = provider.providerHeaders(saved, { ...native, sessionId: '12345678' });
    expect(Object.entries(headers).reduce((bytes, [name, value]) => bytes + Buffer.byteLength(name + value), 0)).toBe(32768);
    expect(() => provider.providerHeaders(saved, { ...native, sessionId: '123456789' }))
        .toThrow(expect.objectContaining({ headerError: 'total_length', line: 4 }));

    input.extra_headers = { 'x-a': 'a'.repeat(8188) + '{{session_id}}' };
    const withTemplate = store.normalizeProfile(input, native);
    expect(provider.providerHeaders(withTemplate, native)['x-a']).toHaveLength(8192);
    expect(() => provider.providerHeaders(withTemplate, { ...native, sessionId: '界界' }))
        .toThrow(expect.objectContaining({ headerError: 'value_length', line: 1 }));
    expect(() => store.normalizeProfile({ ...input, extra_headers: { 'x-a': value8KiB + 'a' } }, native))
        .toThrow(expect.objectContaining({ headerError: 'value_length', line: 1 }));
    expect(provider.providerHeaders({ ...profile, extra_headers: { ['x'.repeat(128)]: 'valid' } }, native)['x'.repeat(128)]).toBe('valid');
    expect(() => provider.providerHeaders({ ...profile, extra_headers: { ['x'.repeat(129)]: 'invalid' } }, native))
        .toThrow(expect.objectContaining({ headerError: 'name_length', line: 1 }));
    expect(() => provider.providerHeaders({ ...profile, extra_headers: { 'x-b': 'invalid\u0007' } }, native))
        .toThrow(expect.objectContaining({ headerError: 'value', line: 1 }));
});

it('保存、探测和直连发送按 Fetch 规则校验，并实际发送 Latin-1 和自定义认证头', async () => {
    const requests = [];
    const server = createServer({ maxHeaderSize: 65536 }, (request, response) => {
        requests.push({ path: request.url, headers: request.headers, rawHeaders: request.rawHeaders });
        request.resume();
        if (request.method === 'GET') return response.end('{"data":[]}');
        response.setHeader('Content-Type', 'text/event-stream');
        response.end('data: {"choices":[{"delta":{"content":"ok"},"finish_reason":"stop"}]}\n\ndata: [DONE]\n\n');
    });
    server.listen(0, '127.0.0.1');
    await once(server, 'listening');
    onTestFinished(() => new Promise(resolve => server.close(resolve)));

    const baseUrl = `http://127.0.0.1:${server.address().port}/v1`;
    store.saveProfiles(localStorage, [store.normalizeProfile({
        base_url: baseUrl, model: 'example', secret_scheme: 'X-Custom-Key',
    })]);
    const app = new Settings();
    const i18n = createOmtI18n(OMT_I18N_DICTIONARIES);
    i18n.setLanguage('zh');
    app.t = i18n.t;
    app._agentRenderAgentSettingsInto(document.body);
    expect(field('Scheme').value).toBe('X-Custom-Key');
    const status = document.getElementById('agentSettingsStatus');
    const headers = field('ExtraHeaders');
    headers.value = 'x-locale: 漢字';
    expect(app._agentSaveProfile()).toBe(false);
    expect(status.textContent).toContain('Latin-1');
    await app._agentTestProfileConnection();
    expect(status.textContent).toContain('第 1 行');
    expect(requests).toHaveLength(0);

    const large = 'é'.repeat(9000);
    headers.value = store.formatExtraHeaders({
        ...extraHeaders(32), 'x-a': large, 'x-b': large, 'x-c': large, 'x-d': large,
        'X-Header-0': '{{session_id}}',
    });
    expect(app._agentSaveProfile()).toBe(true);
    expect(field('Scheme').value).toBe('X-Custom-Key');
    field('ApiKey').value = 'temporary-key';
    await app._agentTestProfileConnection();
    const [profile] = store.loadProfiles(localStorage);
    const completion = {
        profile, messages: [], transport: app._agentTransportFor(profile),
        directApiKey: 'temporary-key', sessionId: 'chat-42',
    };
    await provider.streamCompletion(completion);
    expect(requests.map(entry => entry.path)).toEqual(['/v1/models', '/v1/chat/completions', '/v1/chat/completions']);
    for (const [index, { headers: sent, rawHeaders }] of requests.entries()) {
        expect(sent['x-a']).toBe(large);
        expect(sent['x-d']).toBe(large);
        expect(sent['x-header-31']).toBe('value');
        expect(sent['x-header-0']).toBe(index === 2 ? 'chat-42' : 'osan');
        expect(rawHeaders.filter((part, i) => i % 2 === 0 && part.toLowerCase() === 'x-header-0')).toHaveLength(1);
        expect(sent['x-custom-key']).toBe('temporary-key');
        expect(sent.authorization).toBeUndefined();
    }
    expect(localStorage.getItem(store.PROFILES_KEY)).not.toContain('temporary-key');

    await expect(provider.streamCompletion({ ...completion, sessionId: '超出字节范围' }))
        .rejects.toThrow(/第 1 行.*Latin-1/);
    await expect(provider.streamCompletion({ ...completion, directApiKey: '测试不应出现在错误中的值' }))
        .rejects.toThrow('请检查 API Key 和对应的请求头是否适用于浏览器连接。');
    expect(requests).toHaveLength(3);
});

it('原生桌面壳下测试未保存/新输入密钥的 OpenCode 配置走 agent_http_fetch (public_fetch) 避免 WebView CORS Load failed', async () => {
    const invoked = [];
    const listeners = new Map();
    const app = new Settings();
    app._shellInfo = { desktop_shell: true, agent: { http: true, secrets: true } };
    app._hostInvoke = async (cmd, args) => {
        invoked.push({ cmd, args });
        if (cmd === 'agent_http_fetch') {
            const rid = args.request_id;
            queueMicrotask(() => {
                if (args.method === 'POST') {
                    const sse = 'event: content_block_delta\ndata: {"index":0,"delta":{"type":"text_delta","text":"ok"}}\n\n'
                        + 'event: message_delta\ndata: {"delta":{"stop_reason":"end_turn"}}\n\n';
                    const b64 = Buffer.from(sse, 'utf8').toString('base64');
                    listeners.get(`agent-http:${rid}:chunk`)?.({ payload: { data_b64: b64 } });
                }
                listeners.get(`agent-http:${rid}:done`)?.({ payload: { status: 200, headers: [] } });
            });
        }
        return null;
    };
    app._agentListen = () => async (eventName, handler) => {
        listeners.set(eventName, handler);
        return () => listeners.delete(eventName);
    };
    app._agentRenderAgentSettingsInto(document.body);
    field('Name').value = 'opencode';
    field('BaseUrl').value = 'https://opencode.ai/inference/go/anthropic';
    field('Protocol').value = 'anthropic';
    field('Scheme').value = 'x-api-key';
    field('ExtraHeaders').value = 'x-opencode-session: claude-env-mbp';
    field('ApiKey').value = 'sk-opencode-test';
    const modelInput = document.querySelector('#agentModelRows input');
    modelInput.value = 'deepseek-v4.1-flash';
    modelInput.dispatchEvent(new Event('input', { bubbles: true }));
    if (field('Model')) field('Model').value = 'deepseek-v4.1-flash';

    await app._agentTestProfileConnection();

    const fetches = invoked.filter(x => x.cmd === 'agent_http_fetch');
    expect(fetches).toHaveLength(2);
    expect(fetches[0].args.method).toBe('GET');
    expect(fetches[0].args.url).toBe('https://opencode.ai/inference/go/anthropic/v1/models');
    expect(fetches[0].args.public_fetch).toBe(true);
    expect(fetches[0].args.secret_name).toBeNull();
    expect(fetches[0].args.headers['x-api-key']).toBe('sk-opencode-test');
    expect(fetches[0].args.headers['x-opencode-session']).toBe('claude-env-mbp');
    expect(fetches[1].args.method).toBe('POST');
    expect(fetches[1].args.url).toBe('https://opencode.ai/inference/go/anthropic/v1/messages');
    expect(fetches[1].args.public_fetch).toBe(true);
    expect(fetches[1].args.headers['x-api-key']).toBe('sk-opencode-test');
    expect(fetches[1].args.headers['x-opencode-session']).toBe('claude-env-mbp');
});
