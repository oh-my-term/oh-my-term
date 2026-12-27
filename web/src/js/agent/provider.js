// omt agent — LLM provider layer.
//
// Internal message IR is Anthropic-native blocks (see docs/contracts/
// agent-harness.md §3.1); protocol adapters are boundary-only conversions.
// Two transports: `direct` (page fetch — same-origin endpoints / CORS-friendly
// providers, key held in session memory by the caller) and `omtn`
// (agent_http_fetch native bridge — key stays native-side, see §5.1).

import { buildProviderHeaders } from './store.js';

// --- token estimation / truncation ------------------------------------------

// CJK-aware estimate: 1 CJK char ≈ 1 token, otherwise 4 chars ≈ 1 token.
// Real provider usage wins when available; this is the fallback.
export function estimateTokens(str) {
    if (!str) return 0;
    let cjk = 0;
    let other = 0;
    for (const ch of String(str)) {
        const cp = ch.codePointAt(0);
        if ((cp >= 0x4e00 && cp <= 0x9fff) || (cp >= 0x3000 && cp <= 0x30ff)
            || (cp >= 0xff00 && cp <= 0xffef)) cjk += 1;
        else other += 1;
    }
    return cjk + Math.ceil(other / 4);
}

// Flat cost of one image block. Providers bill images by resolution, which
// the harness does not know; composer attachments are downscaled to at most
// 1568px on the long edge, where both protocols land near this figure.
export const IMAGE_BLOCK_TOKENS = 1600;

export function estimateMessageTokens(messages) {
    let total = 0;
    for (const m of messages || []) {
        for (const b of m.blocks || []) {
            if (b.type === 'tool_result') {
                total += estimateTokens(b.content);
                if (Array.isArray(b.images) && b.images.length) {
                    total += IMAGE_BLOCK_TOKENS * b.images.length;
                }
            } else if (b.type === 'raw') total += estimateTokens(JSON.stringify(b.raw));
            else if (b.type === 'image') total += IMAGE_BLOCK_TOKENS;
            else total += estimateTokens(b.text || b.input && JSON.stringify(b.input) || '');
        }
    }
    return total;
}

// What an image block becomes for a model that takes no image input.
function imagePlaceholder(block) {
    const name = block && block.name ? String(block.name).replace(/[\r\n\]]/g, ' ').slice(0, 120) : 'image';
    return '[image omitted: ' + name + ' — the selected model does not accept image input]';
}

export function messagesHaveImages(messages) {
    return (messages || []).some((m) => (m.blocks || []).some((b) => (
        b && (b.type === 'image' || (b.type === 'tool_result' && Array.isArray(b.images) && b.images.length > 0))
    )));
}

// Middle truncation keeping head+tail, with an explicit marker so the model
// knows what it sees is partial (docs/contracts/agent-harness.md §3.1).
// Truncate oversized tool output by UTF-8 BYTES (契约 §3.1: 10k bytes — a
// char budget would let CJK content through at 3x the cap). The middle is
// dropped; an explicit marker states the original size. A byte cut can split
// a multi-byte character at either edge — the TextDecoder drops the partial
// sequence instead of producing replacement chars.
export function truncateMiddle(text, maxBytes) {
    const str = String(text == null ? '' : text);
    if (!maxBytes) return str;
    if (str.length * 3 <= maxBytes) return str; // fast path: 3 bytes/char covers BMP CJK
    const bytes = new TextEncoder().encode(str);
    if (bytes.length <= maxBytes) return str;
    const headBytes = Math.floor(maxBytes * 0.7);
    const tailBytes = Math.floor(maxBytes * 0.3);
    const decoder = new TextDecoder('utf-8');
    const headPart = decoder.decode(bytes.slice(0, headBytes), { stream: false });
    const tailPart = decoder.decode(bytes.slice(bytes.length - tailBytes), { stream: false });
    return headPart
        + '\n[tool output truncated, original ' + bytes.length + ' bytes]\n'
        + tailPart;
}

// --- URL joining -------------------------------------------------------------

// base may be "https://host", "https://host/v1", "https://host/api/paas/v4",
// "https://host/v1beta/openai", etc. When the base path already ends with a
// version segment (or /v1beta/openai), append only the tail after /v1.
const VERSIONED_API_BASE_RE = /\/v\d+(?:[a-z0-9]*)?(?:\/openai)?$/i;

export function joinEndpoint(base, path, { v1 = '/v1' } = {}) {
    const raw = String(base || '').trim();
    const wantsV1 = path.startsWith(v1 + '/');
    const append = (p) => {
        if (wantsV1 && VERSIONED_API_BASE_RE.test(p)) {
            return p + path.slice(v1.length);
        }
        return p + path;
    };
    if (/^https?:\/\//i.test(raw)) {
        const parsed = new URL(raw);
        if (parsed.username || parsed.password) {
            throw new Error('base_url must not contain embedded credentials');
        }
        parsed.hash = '';
        const p = parsed.pathname.replace(/\/+$/, '');
        parsed.pathname = append(p);
        return parsed.href;
    }
    const b = raw.replace(/\/+$/, '');
    return append(b);
}

// --- OpenAI (chat completions) boundary conversion ----------------------------

// IR blocks -> openai messages. tool_use becomes tool_calls on the assistant
// message; tool_result blocks are split into standalone role:"tool" messages
// (openai has no in-message tool result representation). is_error becomes a
// text prefix because openai has no error flag.
//
// Image blocks of a user message become image_url parts of one multi-part
// user message (`images: false` swaps each for a text placeholder — a model
// without vision rejects the whole request otherwise).
//
// `reasoningOrigin` names the provider profile the request goes to. A
// thinking block that profile produced is sent back as reasoning_content on
// its assistant message: DeepSeek's thinking mode rejects a tools request
// (HTTP 400) when an earlier assistant message lost it. Blocks of another
// origin are dropped — a provider that never sent the field may refuse it.
export function blocksToOpenAIMessages(messages, { images = true, reasoningOrigin = null } = {}) {
    const out = [];
    for (const msg of messages || []) {
        let assistantToolCalls = null;
        let assistantText = '';
        let assistantReasoning = '';
        const afterTools = [];
        const pendingToolImages = [];
        const pushUserPart = (part) => {
            const last = afterTools[afterTools.length - 1];
            if (last && last.role === 'user' && Array.isArray(last.content)) {
                last.content.push(part);
            } else if (part.type === 'text') {
                afterTools.push({ role: 'user', content: part.text });
            } else if (last && last.role === 'user') {
                last.content = [{ type: 'text', text: last.content }, part];
            } else {
                afterTools.push({ role: 'user', content: [part] });
            }
        };
        for (const block of msg.blocks || []) {
            if (block.type === 'text') {
                if (msg.role === 'assistant') assistantText += block.text;
                else pushUserPart({ type: 'text', text: block.text });
            } else if (block.type === 'image' && msg.role !== 'assistant') {
                if (images && block.data) {
                    pushUserPart({
                        type: 'image_url',
                        image_url: { url: 'data:' + (block.media_type || 'image/png') + ';base64,' + block.data },
                    });
                } else {
                    pushUserPart({ type: 'text', text: imagePlaceholder(block) });
                }
            } else if (block.type === 'thinking' && msg.role === 'assistant') {
                if (reasoningOrigin && block.origin === reasoningOrigin && block.text) {
                    assistantReasoning += block.text;
                }
            } else if (block.type === 'tool_use') {
                if (!assistantToolCalls) assistantToolCalls = [];
                assistantToolCalls.push({
                    id: block.id,
                    type: 'function',
                    function: {
                        name: block.name,
                        arguments: JSON.stringify(block.input || {}),
                    },
                });
            } else if (block.type === 'tool_result') {
                const content = typeof block.content === 'string'
                    ? block.content : JSON.stringify(block.content ?? '');
                afterTools.push({
                    role: 'tool',
                    tool_call_id: block.tool_use_id,
                    content: (block.is_error ? '[tool execution failed] ' : '') + content,
                });
                if (Array.isArray(block.images) && block.images.length) {
                    for (const img of block.images) {
                        if (img) pendingToolImages.push(img);
                    }
                }
            }
            // raw blocks are dropped on the openai wire.
        }
        if (pendingToolImages.length && msg.role !== 'assistant') {
            for (const img of pendingToolImages) {
                const label = img && img.name ? String(img.name).replace(/[\r\n\]]/g, ' ').slice(0, 120) : 'image';
                if (images && img.data) {
                    pushUserPart({ type: 'text', text: '[Tool image attachment: ' + label + ']' });
                    pushUserPart({
                        type: 'image_url',
                        image_url: { url: 'data:' + (img.media_type || 'image/png') + ';base64,' + img.data },
                    });
                } else {
                    pushUserPart({ type: 'text', text: imagePlaceholder(img) });
                }
            }
        }
        if (msg.role === 'assistant') {
            const m = { role: 'assistant' };
            if (assistantText) m.content = assistantText;
            else if (!assistantToolCalls) m.content = '';
            if (assistantReasoning) m.reasoning_content = assistantReasoning;
            if (assistantToolCalls) m.tool_calls = assistantToolCalls;
            out.push(m);
        } else {
            if (!afterTools.length) out.push({ role: 'user', content: '' });
            else out.push(...afterTools);
        }
    }
    return out;
}

export function openaiToolDefs(tools) {
    return (tools || []).map((t) => ({
        type: 'function',
        function: {
            name: t.name,
            description: t.description || '',
            parameters: t.input_schema || { type: 'object', properties: {} },
        },
    }));
}

// Aggregate chunked streaming tool_calls by index (openai splits one call's
// arguments across many deltas). Returns the finalized call list from the
// accumulated state, or null while no tool calls arrived.
export function openaiAggregateToolCalls(agg, delta) {
    const next = agg
        ? { calls: agg.calls.slice(), content: agg.content, reasoning: agg.reasoning || '' }
        : { calls: [], content: '', reasoning: '' };
    if (delta && typeof delta.content === 'string') next.content += delta.content;
    const reasoning = openaiReasoningDelta(delta);
    if (reasoning) next.reasoning += reasoning;
    if (delta && Array.isArray(delta.tool_calls)) {
        for (const part of delta.tool_calls) {
            const idx = Number(part.index || 0);
            if (!next.calls[idx]) {
                next.calls[idx] = { id: part.id || '', name: '', args: '' };
            }
            const call = next.calls[idx];
            if (part.id) call.id = part.id;
            if (part.function && part.function.name) call.name += part.function.name;
            if (part.function && typeof part.function.arguments === 'string') {
                call.args += part.function.arguments;
            }
        }
    }
    return next;
}

// The reasoning text of one streamed delta: `reasoning_content` (DeepSeek,
// Qwen, GLM, Kimi) or `reasoning` (OpenRouter-style gateways).
export function openaiReasoningDelta(delta) {
    if (!delta) return '';
    if (typeof delta.reasoning_content === 'string') return delta.reasoning_content;
    if (typeof delta.reasoning === 'string') return delta.reasoning;
    return '';
}

// Aggregate state -> IR blocks. Malformed JSON arguments become an
// {"_invalid_json": ...} input so the model can self-correct. `origin` is
// the provider profile id recorded on the thinking block (see
// blocksToOpenAIMessages).
export function openaiAggToBlocks(agg, { stopReason, origin = null }) {
    const blocks = [];
    if (agg && agg.reasoning) {
        const thinking = { type: 'thinking', text: agg.reasoning };
        if (origin) thinking.origin = origin;
        blocks.push(thinking);
    }
    if (agg && agg.content) blocks.push({ type: 'text', text: agg.content });
    let usedTools = false;
    if (agg) {
        for (const call of agg.calls) {
            if (!call || !call.id) continue;
            let input = {};
            try {
                input = call.args ? JSON.parse(call.args) : {};
            } catch (e) {
                input = { _invalid_json: call.args };
            }
            blocks.push({ type: 'tool_use', id: call.id, name: call.name, input });
            usedTools = true;
        }
    }
    return {
        blocks,
        stop_reason: usedTools ? 'tool_use' : (stopReason || 'end_turn'),
    };
}

// --- Anthropic boundary conversion ---------------------------------------------

// `images: false` swaps image blocks for a text placeholder (see
// blocksToOpenAIMessages). `cache: true` marks the three stable prefixes —
// tools, system prompt, conversation so far — as cache breakpoints, so a
// long tool loop re-reads its history at the cached rate instead of paying
// for the whole context on every iteration. Only the official endpoint gets
// the markers (streamCompletion): compatible gateways differ on whether
// they accept the field.
export function anthropicRequestBody({ model, system, messages, tools, maxTokens, images = true, cache = false }) {
    const body = {
        model,
        max_tokens: maxTokens || 65536,
        stream: true,
        messages: (messages || []).map((m) => {
            // Only text/image/tool_use/tool_result round-trip: thinking
            // blocks without a signature are rejected by the API, and raw
            // blocks are internal-only.
            const content = [];
            for (const b of m.blocks || []) {
                if (b.type === 'tool_result' && Array.isArray(b.images) && b.images.length) {
                    const parts = [];
                    if (b.content !== undefined && b.content !== null && b.content !== '') {
                        parts.push({ type: 'text', text: typeof b.content === 'string' ? b.content : JSON.stringify(b.content) });
                    }
                    for (const img of b.images) {
                        if (!img) continue;
                        parts.push(images && img.data
                            ? { type: 'image', source: { type: 'base64', media_type: img.media_type || 'image/png', data: img.data } }
                            : { type: 'text', text: imagePlaceholder(img) });
                    }
                    const tr = { type: 'tool_result', tool_use_id: b.tool_use_id, content: parts };
                    if (b.is_error) tr.is_error = true;
                    content.push(tr);
                } else if (b.type === 'text' || b.type === 'tool_use' || b.type === 'tool_result') {
                    content.push(b);
                } else if (b.type === 'image' && m.role !== 'assistant') {
                    content.push(images && b.data
                        ? { type: 'image', source: { type: 'base64', media_type: b.media_type || 'image/png', data: b.data } }
                        : { type: 'text', text: imagePlaceholder(b) });
                }
            }
            // A message whose blocks were all dropped (thinking only) would
            // be refused as empty content.
            if (!content.length) content.push({ type: 'text', text: '(no content)' });
            return { role: m.role, content };
        }),
    };
    if (system) {
        body.system = cache
            ? [{ type: 'text', text: system, cache_control: { type: 'ephemeral' } }]
            : system;
    }
    if (tools && tools.length) {
        // Canonical alphabetical order guarantees byte-identical tool prefixes
        // across turns, restarts, and dynamic MCP tool refreshes.
        body.tools = tools.slice()
            .sort((a, b) => String(a.name || '').localeCompare(String(b.name || '')))
            .map((t) => ({
                name: t.name,
                description: t.description || '',
                input_schema: t.input_schema || { type: 'object', properties: {} },
            }));
        if (cache) {
            const last = body.tools.length - 1;
            body.tools[last] = { ...body.tools[last], cache_control: { type: 'ephemeral' } };
        }
    }
    if (cache && body.messages.length) {
        // Place the conversation cache breakpoint on the last PERSISTENT
        // content block (skipping any trailing ephemeral `[runtime clock]`
        // block injected for this turn only), so the entire persistent history
        // including the latest tool_result stays inside the cached KV prefix.
        const isEphemeralClock = (blk) => !!(
            blk && blk.type === 'text' && typeof blk.text === 'string'
            && blk.text.startsWith('[runtime clock] ')
        );
        let placed = false;
        for (let mIdx = body.messages.length - 1; mIdx >= 0 && !placed; mIdx -= 1) {
            const msg = body.messages[mIdx];
            if (!msg || !Array.isArray(msg.content) || !msg.content.length) continue;
            for (let bIdx = msg.content.length - 1; bIdx >= 0; bIdx -= 1) {
                if (isEphemeralClock(msg.content[bIdx])) continue;
                msg.content = msg.content.slice();
                msg.content[bIdx] = { ...msg.content[bIdx], cache_control: { type: 'ephemeral' } };
                placed = true;
                break;
            }
        }
    }
    return body;
}

// Prompt caching is enabled by default for ALL Anthropic-protocol endpoints
// (official Anthropic API AND third-party Anthropic-compatible relays/gateways),
// unless explicitly disabled via `profile.prompt_cache === false`.
export function supportsPromptCacheMarkers(profile) {
    if (!profile || profile.protocol !== 'anthropic') return false;
    if (profile.prompt_cache === false) return false;
    return true;
}

// Anthropic SSE stream assembler. Feed it parsed event objects
// ({event, data}) in order; it produces IR blocks + usage.
export function createAnthropicAggregator() {
    const blocks = [];
    const usage = {};
    let stopReason = 'end_turn';
    let streamError = null;
    let current = null; // {index, type, text|inputJson}
    return {
        handle(event, data) {
            const d = typeof data === 'string' ? safeJson(data) : data;
            if (!d) return;
            switch (event || d.type) {
                case 'message_start':
                    Object.assign(usage, d.message && d.message.usage || {});
                    break;
                case 'content_block_start': {
                    const cb = d.content_block || {};
                    current = { index: d.index, type: cb.type, text: '', inputJson: '' };
                    if (cb.type === 'tool_use') {
                        current.id = cb.id;
                        current.name = cb.name;
                    }
                    break;
                }
                case 'content_block_delta': {
                    const delta = d.delta || {};
                    if (!current) break;
                    if (delta.type === 'text_delta') current.text += delta.text || '';
                    if (delta.type === 'input_json_delta') current.inputJson += delta.partial_json || '';
                    if (delta.type === 'thinking_delta') current.text += delta.thinking || '';
                    break;
                }
                case 'content_block_stop': {
                    if (!current) break;
                    if (current.type === 'text') blocks.push({ type: 'text', text: current.text });
                    if (current.type === 'tool_use') {
                        let input = {};
                        try { input = current.inputJson ? JSON.parse(current.inputJson) : {}; }
                        catch (e) { input = { _invalid_json: current.inputJson }; }
                        blocks.push({ type: 'tool_use', id: current.id, name: current.name, input });
                    }
                    current = null;
                    break;
                }
                case 'message_delta':
                    if (d.delta && d.delta.stop_reason) stopReason = d.delta.stop_reason;
                    if (d.usage) Object.assign(usage, d.usage);
                    break;
                case 'error':
                    // Mid-stream provider error (overloaded, over_limit…).
                    // Record it — throwing directly from handle() is swallowed
                    // by the omtn event-dispatch layer; finalize() re-raises
                    // where both transports can see it.
                    streamError = new Error('anthropic stream error: '
                        + ((d.error && d.error.message) || JSON.stringify(d.error || d)));
                    break;
                default:
                    break;
            }
        },
        finalize() {
            if (streamError) throw streamError;
            if (current) { // stream cut mid-block: keep what we have
                if (current.type === 'text' && current.text) blocks.push({ type: 'text', text: current.text });
            }
            const usedTools = blocks.some((b) => b.type === 'tool_use');
            // With prompt caching, input_tokens counts only what follows the
            // last cache breakpoint. The context meter and the compaction
            // trigger need the whole prompt, so the cached parts are added
            // back; the cached share is reported next to it.
            const cacheRead = usage.cache_read_input_tokens || 0;
            const cacheWrite = usage.cache_creation_input_tokens || 0;
            const total = { input_tokens: (usage.input_tokens || 0) + cacheRead + cacheWrite, output_tokens: usage.output_tokens || 0 };
            if (cacheRead) total.cache_read_tokens = cacheRead;
            return {
                blocks,
                stop_reason: usedTools ? 'tool_use' : stopReason,
                usage: total,
            };
        },
        // Read-only view for the streaming UI emitter (streamCompletion's
        // emit() polls closed blocks per event). P1 bug caught on a real
        // device: the emitter accessed a closure variable that was never
        // exposed, so the FIRST chunk's onText threw "agg.blocks is not
        // iterable" and every following SSE event was silently dropped.
        get blocks() { return blocks; },
    };
}

function safeJson(text) {
    try { return JSON.parse(text); } catch (e) { return null; }
}

// --- SSE parser -----------------------------------------------------------------

// Stateful SSE line parser (one instance per stream — no shared state).
// feed(chunk) accumulates text and returns the [{event, data}] entries that
// became complete. Handles CRLF, comments (heartbeats), multi-line data.
export function createSSEParser() {
    let buffer = '';
    let pendingEvent = null;
    let pendingData = null;
    return {
        feed(chunk) {
            const events = [];
            buffer += chunk;
            let idx;
            // eslint-disable-next-line no-cond-assign
            while ((idx = buffer.indexOf('\n')) >= 0) {
                const line = buffer.slice(0, idx).replace(/\r$/, '');
                buffer = buffer.slice(idx + 1);
                if (line === '') {
                    if (pendingEvent !== null || pendingData !== null) {
                        events.push({ event: pendingEvent, data: pendingData || '' });
                    }
                    pendingEvent = null;
                    pendingData = null;
                } else if (line.startsWith(':')) {
                    // comment / heartbeat
                } else if (line.startsWith('event:')) {
                    pendingEvent = line.slice(6).trim();
                } else if (line.startsWith('data:')) {
                    const d = line.slice(5).replace(/^ /, '');
                    pendingData = pendingData === null ? d : pendingData + '\n' + d;
                }
            }
            return events;
        },
    };
}

// --- Transports -------------------------------------------------------------------

// direct: page fetch with an absolute URL. Key/auth headers are supplied by
// the caller (session memory for direct profiles — never persisted).
export function createDirectTransport(fetchImpl = (typeof fetch !== 'undefined' ? fetch.bind(globalThis) : null)) {
    return {
        kind: 'direct',
        async get({ url, headers, signal, onText, headersOnly = false }) {
            if (typeof fetchImpl !== 'function') throw new Error('direct transport unavailable (no fetch)');
            const resp = await fetchImpl(url, { method: 'GET', headers, signal, credentials: 'omit', redirect: 'error' });
            if (headersOnly || !resp.body) {
                void resp.body?.cancel().catch(() => {});
                return { status: resp.status };
            }
            const reader = resp.body.getReader();
            const decoder = new TextDecoder();
            try {
                for (;;) {
                    const { done, value } = await reader.read();
                    if (done) break;
                    onText && onText(decoder.decode(value, { stream: true }));
                }
            } catch (e) {
                void reader.cancel().catch(() => {});
                throw e;
            }
            return { status: resp.status };
        },
        async postStream({ url, headers, body, signal, onText, rejectRedirects = false }) {
            if (typeof fetchImpl !== 'function') throw new Error('direct transport unavailable (no fetch)');
            const resp = await fetchImpl(url, {
                method: 'POST',
                headers,
                body: JSON.stringify(body),
                redirect: rejectRedirects ? 'error' : 'follow',
                signal,
            });
            if (!resp.ok) {
                let detail = '';
                try { detail = (await resp.text()).slice(0, 500); } catch (e) { /* ignore */ }
                const err = new Error('provider HTTP ' + resp.status + (detail ? ': ' + detail : ''));
                err.status = resp.status;
                const ra = resp.headers && typeof resp.headers.get === 'function'
                    ? resp.headers.get('retry-after') : '';
                if (ra) err.retryAfter = ra;
                throw err;
            }
            if (!resp.body || typeof resp.body.getReader !== 'function') {
                // Non-streaming endpoint: deliver whole body as one chunk.
                const text = await resp.text();
                onText(text);
                return { status: resp.status };
            }
            const reader = resp.body.getReader();
            const decoder = new TextDecoder();
            for (;;) {
                const { done, value } = await reader.read();
                if (done) break;
                onText(decoder.decode(value, { stream: true }));
            }
            return { status: resp.status };
        },
    };
}

// omtn: agent_http_fetch native bridge (docs/contracts/agent-harness.md §5.1).
// secret_name/secret_scheme are resolved natively — the key never enters JS.
export function createOmtnTransport(invoke, listen, opts = {}) {
    // Production fetch = the Tauri `invoke` passed in; opts.invokeFetch is
    // the test hook (it must actually run agent_http_fetch or the transport
    // throws 'omtn transport unavailable' on every call).
    const fetchImpl = opts.invokeFetch
        || (typeof invoke === 'function' ? (cmd, args) => invoke(cmd, args) : null);
    async function request({ method, url, headers, body, secretName, secretScheme, signal, onText, headersOnly = false }) {
        if (typeof fetchImpl !== 'function') {
            throw new Error('omtn transport unavailable');
        }
        const requestId = 'agent-http-' + Math.random().toString(36).slice(2, 10);
        const unlisteners = [];
        let settled = false;
        let cleanedUp = false;
        let started = false;
        let rejectDone;
        let resolveDone;
        const donePromise = new Promise((resolve, reject) => { resolveDone = resolve; rejectDone = reject; });
        donePromise.catch(() => {});
        const decoder = new TextDecoder();
        const finish = (error, status) => {
            if (settled) return;
            settled = true;
            if (error) rejectDone(error); else resolveDone(status);
        };
        let cancelRequested = false;
        const cancelNative = () => {
            cancelRequested = true;
            if (started && opts.canCancel) {
                Promise.resolve().then(() => fetchImpl('agent_http_cancel', { request_id: requestId })).catch(() => {});
            }
        };
        const onAbort = () => { cancelNative(); finish(new DOMException('aborted', 'AbortError')); };
        const listenTimeoutMs = Number(opts.listenTimeoutMs) || 5000;
        const registerListener = (eventName, handler) => {
            let resolvedUnlisten = null;
            let abandoned = false;
            const reg = Promise.resolve(listen(eventName, handler)).then((fn) => {
                if (abandoned || cleanedUp) {
                    try { if (typeof fn === 'function') fn(); } catch (_) {}
                    return null;
                }
                resolvedUnlisten = fn;
                unlisteners.push(fn);
                return fn;
            });
            return raceAbortAndTimeout(reg, signal, listenTimeoutMs, 'omtn listen timeout').catch((err) => {
                abandoned = true;
                if (typeof resolvedUnlisten === 'function') {
                    try { resolvedUnlisten(); } catch (_) {}
                }
                throw err;
            });
        };
        try {
            if (signal && signal.aborted) throw new DOMException('aborted', 'AbortError');
            if (signal) signal.addEventListener('abort', onAbort, { once: true });
            await registerListener('agent-http:' + requestId + ':chunk', (ev) => {
                if (settled || !onText) return;
                const b64 = ev.payload && (ev.payload.data_b64 || ev.payload.dataB64) || '';
                const bytes = b64decode(b64);
                if (bytes) onText(decoder.decode(bytes, { stream: true }));
            });
            await registerListener('agent-http:' + requestId + ':done', (ev) => {
                finish(null, (ev.payload && ev.payload.status) || 0);
            });
            await registerListener('agent-http:' + requestId + ':error', (ev) => {
                const msg = (ev.payload && (ev.payload.message || ev.payload.error)) || 'agent_http_fetch failed';
                finish(new Error('omtn http: ' + msg));
            });
            if (signal && signal.aborted) throw new DOMException('aborted', 'AbortError');
            started = true;
            const invokeArgs = {
                request_id: requestId, url, method, headers,
                body_b64: body === undefined ? null : b64encode(JSON.stringify(body)),
                secret_name: secretName || null, secret_scheme: secretScheme || null,
            };
            if (opts.publicFetch && !secretName) invokeArgs.public_fetch = true;
            if (headersOnly) invokeArgs.headers_only = true;
            const invocation = Promise.resolve(fetchImpl('agent_http_fetch', invokeArgs)).then(() => {
                if (cancelRequested) cancelNative();
            }).catch((error) => finish(error));
            void invocation;
            const status = await withTimeout(donePromise, opts.deadlineMs || 300000, 'agent_http_fetch timeout');
            return { status };
        } catch (error) {
            if (!settled) cancelNative();
            throw error;
        } finally {
            settled = true;
            cleanedUp = true;
            if (signal) signal.removeEventListener('abort', onAbort);
            for (const unlisten of unlisteners) {
                try { if (typeof unlisten === 'function') await unlisten(); } catch (e) { /* best effort cleanup */ }
            }
        }
    }
    return {
        kind: 'omtn',
        publicFetch: opts.publicFetch === true,
        get(options) {
            return request({ ...options, method: 'GET', body: undefined });
        },
        async postStream(options) {
            // The status comes last, after the body went by: its start is
            // kept, or the provider's reason for a refusal would be lost.
            let head = '';
            const result = await request({
                ...options,
                method: 'POST',
                onText: (text) => {
                    if (head.length < 500) head += text;
                    if (options.onText) options.onText(text);
                },
            });
            if (result.status >= 400) {
                const detail = head.trim().slice(0, 500);
                const error = new Error('provider HTTP ' + result.status + ' (omtn)' + (detail ? ': ' + detail : ''));
                error.status = result.status;
                throw error;
            }
            return result;
        },
    };
}

function withTimeout(promise, ms, message) {
    return new Promise((resolve, reject) => {
        const timer = setTimeout(() => {
            const err = new Error(message);
            err.code = 'timeout';
            reject(err);
        }, ms);
        promise.then(
            (v) => { clearTimeout(timer); resolve(v); },
            (e) => { clearTimeout(timer); reject(e); },
        );
    });
}

function raceAbortAndTimeout(promise, signal, ms, message) {
    return new Promise((resolve, reject) => {
        if (signal && signal.aborted) {
            reject(new DOMException('aborted', 'AbortError'));
            return;
        }
        let done = false;
        const finish = (fn, val) => {
            if (done) return;
            done = true;
            clearTimeout(timer);
            if (signal) signal.removeEventListener('abort', onAbort);
            fn(val);
        };
        const onAbort = () => finish(reject, new DOMException('aborted', 'AbortError'));
        const timer = setTimeout(() => {
            const err = new Error(message);
            err.code = 'timeout';
            finish(reject, err);
        }, ms);
        if (signal) signal.addEventListener('abort', onAbort, { once: true });
        Promise.resolve(promise).then(
            (v) => finish(resolve, v),
            (e) => finish(reject, e),
        );
    });
}

// Minimal base64 helpers (UTF-8 safe) — TextEncoder/Decoder based.
export function b64encode(text) {
    const bytes = new TextEncoder().encode(String(text == null ? '' : text));
    if (bytes.toBase64) return bytes.toBase64();
    let bin = '';
    for (const b of bytes) bin += String.fromCharCode(b);
    return (typeof btoa !== 'undefined' ? btoa(bin) : Buffer.from(bytes).toString('base64'));
}

export function b64decode(b64) {
    if (!b64) return new Uint8Array(0);
    if (Uint8Array.fromBase64) return Uint8Array.fromBase64(b64);
    const bin = (typeof atob !== 'undefined' ? atob(b64) : Buffer.from(b64, 'base64').toString('binary'));
    const bytes = new Uint8Array(bin.length);
    for (let i = 0; i < bin.length; i += 1) bytes[i] = bin.charCodeAt(i);
    return bytes;
}

// --- Stream entry point -------------------------------------------------------------

// Classify provider errors for loop control flow (aligned with omtc ACP
// retry.rs: hard quota / billing / auth / invalid-request errors NEVER retry;
// only transient rate-limit bursts, upstream 5xx/overloaded, and dropped
// transport connections retry with exponential backoff).
const QUOTA_HARD_STOP_PHRASES = [
    'insufficient_quota',
    'quota_exceeded',
    'quota exceeded',
    'quota exhausted',
    'exceeded your current quota',
    'out of quota',
    'no remaining quota',
    'quota limit',
    'daily quota',
    'hourly quota',
    'weekly quota',
    'monthly quota',
    'model quota',
    'free tier quota',
    'quota will reset',
    'exhausted your capacity',
    'capacity exhausted',
    '5-hour limit',
    '5 hour limit',
    'daily limit',
    'weekly limit',
    'monthly limit',
    'session limit',
    'spending limit',
    'subscription limit',
    'usage cap',
    'out of extra usage',
    'out of credits',
    'insufficient credits',
    'credits exhausted',
    'credit limit',
    'credit balance',
    'insufficient balance',
    'account balance',
    'budget exceeded',
    'billing',
    'plan limit',
    'usage limit',
    '额度已用完',
    '配额已用完',
    '额度不足',
    '余额不足',
    '达到限额',
    '超出限额',
    '超出配额',
    '已达上限',
];

export function classifyProviderError(err) {
    const status = err && err.status;
    const msg = String((err && err.message) || '');
    const lower = msg.toLowerCase();

    // Hard billing / account / window quota limits must NEVER be treated as
    // transient rate limits even when returned with HTTP 429.
    if (status === 402
        || QUOTA_HARD_STOP_PHRASES.some((p) => lower.includes(p))
        || ((lower.includes('hit your') || lower.includes('reached your')) && lower.includes('limit'))
        || ((lower.includes('resets ') || lower.includes('resets at') || lower.includes('reset in '))
            && (lower.includes('limit') || lower.includes('quota') || lower.includes('capacity')))) {
        return 'quota_exceeded';
    }
    if (status === 401 || status === 403
        || /unauthorized|unauthenticated|forbidden|invalid.?api.?key|authentication.?failed|failed to authenticate|authentication_error|oauth.*expired|re-authenticate|login required|not signed in/i.test(msg)) {
        return 'unauthorized';
    }
    if ((status === 400 || status === 413 || !status)
        && /context_length_exceeded|context window exceeded|maximum.*context.*length|prompt is too long|request too large|request body too large|body too large|payload too large/i.test(msg)) {
        return 'context_window_exceeded';
    }
    if (status === 400 && /context|token|maximum.*length/i.test(msg)) return 'context_window_exceeded';
    if (status === 400 || status === 404 || status === 422
        || /model_not_found|invalid_model|invalid_argument|invalid certificate|certificate verify failed/i.test(msg)) {
        return 'api_error';
    }
    if (status === 429 || /rate.?limit|too many requests|resource_exhausted/i.test(msg)) {
        return 'rate_limited';
    }
    // The provider is up but cannot take the request right now: 5xx, 520-524,
    // 529 (Anthropic), and mid-stream overloaded / gateway errors.
    if ((status >= 500 && status <= 599)
        || /overloaded|temporarily unavailable|service unavailable|bad gateway|gateway timeout|deadline_exceeded|server_error|internal_error|upstream connect error/i.test(msg)) {
        return 'overloaded';
    }
    if (status === 408
        || /Failed to fetch|Load failed|NetworkError|network error|fetch failed|CORS|omtn http|timeout|timed out|connection reset|connection closed|broken pipe|unexpected eof|econnreset|econnrefused|etimedout|epipe|eai_again|enotfound/i.test(msg)) {
        return 'transport';
    }
    return 'api_error';
}

export function parseRetryAfterMs(err) {
    const rawHeader = err && (err.retryAfter || (err.headers && typeof err.headers.get === 'function' && err.headers.get('retry-after')));
    if (rawHeader) {
        const secs = Number(String(rawHeader).trim());
        if (Number.isFinite(secs) && secs > 0) {
            return Math.max(500, Math.min(60000, Math.round(secs * 1000)));
        }
        const dateMs = Date.parse(String(rawHeader));
        if (Number.isFinite(dateMs)) {
            const delta = dateMs - Date.now();
            if (delta > 0) return Math.max(500, Math.min(60000, delta));
        }
    }
    const msg = String((err && err.message) || '');
    const m = /retry[\s-]?after[:\s]+(\d+(?:\.\d+)?)\s*(?:s|sec|seconds?)?/i.exec(msg);
    if (m) {
        const secs = Number(m[1]);
        if (Number.isFinite(secs) && secs > 0) {
            return Math.max(500, Math.min(60000, Math.round(secs * 1000)));
        }
    }
    return 0;
}

// Was a request that carried images turned down because of them?
// 'unsupported' — this model takes no image input at all; 'invalid' — it
// does, but not this one (too large, unreadable, wrong type); null — the
// error says nothing about images. Only the provider's own words count: an
// unrelated 400 on a request with an image must not mark the model.
export function imageRejection(err) {
    const status = err && err.status;
    if (status && ![400, 404, 413, 415, 422].includes(status)) return null;
    const msg = String((err && err.message) || '');
    if (!/image|vision|multi-?modal|media[_ ]type/i.test(msg)) return null;
    if (/too large|too big|too small|exceed|at most|maximum|dimension|pixels|corrupt|could not (?:process|decode|be decoded)|(?:invalid|malformed|unable to|failed to)[^.]{0,40}(?:base64|image data|decode|media[_ ]type)/i.test(msg)) {
        return 'invalid';
    }
    if (/not support|unsupported|(?:does not|doesn['’]t|do not|don['’]t) (?:support|accept|have)|no endpoints? found|not (?:allowed|available|enabled|a vision|multimodal)|cannot (?:accept|read|process)|only (?:supports? )?text|text[- ]only|unknown variant|expected [`'"]?text|unexpected|unrecognized/i.test(msg)) {
        return 'unsupported';
    }
    return null;
}

// The models a provider lists, as model entries. Limits and image input are
// filled in where the provider states them (OpenRouter, Anthropic, Gemini and
// others do; OpenAI does not). Nothing here is trusted beyond being shown.
const MODEL_LIST_MAX_CHARS = 2 * 1024 * 1024;
const MODEL_LIST_MAX = 1000;

export function parseModelList(text) {
    let data;
    try { data = JSON.parse(text); } catch (e) { throw new Error('the provider did not answer with a model list'); }
    const rows = Array.isArray(data) ? data : Array.isArray(data && data.data) ? data.data
        : Array.isArray(data && data.models) ? data.models : null;
    if (!rows) throw new Error('the provider did not answer with a model list');
    const number = (...values) => values.map(Number).find((n) => Number.isFinite(n) && n > 0) || 0;
    const out = [];
    const seen = new Set();
    for (const row of rows) {
        const id = String((row && typeof row === 'object' ? row.id || row.name : row) || '')
            .replace(/^models\//, '').trim();
        if (!id || id.length > 200 || seen.has(id)) continue;
        seen.add(id);
        const top = (row && row.top_provider) || {};
        const input = (row && row.architecture && row.architecture.input_modalities)
            || (row && row.input_modalities);
        const imageCap = row && row.capabilities && row.capabilities.image_input;
        const vision = Array.isArray(input) ? input.includes('image')
            : typeof (imageCap && imageCap.supported) === 'boolean' ? imageCap.supported : null;
        out.push({
            id,
            display_name: String((row && (row.display_name || (row.id && row.name))) || id).slice(0, 200),
            max_context: number(row && row.context_length, row && row.max_input_tokens,
                row && row.context_window, top.context_length),
            max_output: number(top.max_completion_tokens, row && row.max_tokens, row && row.max_completion_tokens),
            ...(vision === null ? {} : { vision }),
        });
        if (out.length >= MODEL_LIST_MAX) break;
    }
    return out.sort((a, b) => a.id.localeCompare(b.id));
}

export async function listModels({ profile, transport, directApiKey, sessionId, signal }) {
    const anthropic = profile.protocol === 'anthropic';
    const url = new URL(joinEndpoint(profile.base_url, '/v1/models'));
    if (anthropic) url.searchParams.set('limit', '1000');
    let text = '';
    const { status } = await transport.get({
        url: url.href,
        headers: providerHeaders(profile, { directApiKey, sessionId, transportKind: transport.kind }),
        signal,
        secretName: profile.secret_name || null,
        secretScheme: profile.secret_name
            ? (profile.secret_scheme || (anthropic ? 'x-api-key' : 'bearer')) : null,
        onText: (chunk) => { if (text.length <= MODEL_LIST_MAX_CHARS) text += chunk; },
    });
    if (status >= 400) {
        throw Object.assign(new Error('provider HTTP ' + status + (text ? ': ' + text.slice(0, 300) : '')), { status });
    }
    if (text.length > MODEL_LIST_MAX_CHARS) throw new Error('the model list is too large');
    return parseModelList(text);
}

// Error classes a request may be sent again for, as long as nothing of the
// response reached the transcript. `transport` covers a dropped connection —
// the usual failure on a laptop that just woke or changed network.
export function isRetriableProviderError(err) {
    const cls = classifyProviderError(err);
    return cls === 'rate_limited' || cls === 'overloaded' || cls === 'transport';
}

export function providerHeaders(profile, options) {
    try {
        return buildProviderHeaders(profile, options);
    } catch (error) {
        if (error.headerError && options?.headerErrorMessage) {
            error.message = options.headerErrorMessage(error);
        }
        throw error;
    }
}

// Stream one assistant turn. Returns {blocks, stop_reason, usage}.
// onDelta(text) streams visible text increments to the UI as they arrive.
// onThinking(text) streams reasoning increments (openai-style reasoning
// fields); `images: false` sends placeholders instead of image blocks.
export async function streamCompletion({ profile, transport, system, messages, tools, signal, onDelta, onThinking, directApiKey, sessionId, images = true }) {
    const protocol = profile.protocol || 'openai';
    const url = protocol === 'anthropic'
        ? joinEndpoint(profile.base_url, '/v1/messages')
        : joinEndpoint(profile.base_url, '/v1/chat/completions');
    const baseOpts = {
        url,
        headers: providerHeaders(profile, {
            directApiKey, sessionId, transportKind: transport.kind,
            includeDirectKey: transport.publicFetch === true,
            headerErrorMessage: transport.headerErrorMessage,
        }),
        signal,
        secretName: profile.secret_name || null,
        secretScheme: profile.secret_name
            ? (profile.secret_scheme || (protocol === 'anthropic' ? 'x-api-key' : 'bearer'))
            : null,
    };

    if (protocol === 'anthropic') {
        const agg = createAnthropicAggregator();
        // Per-block emitted length: one shared counter would swallow the
        // first delta of every text block after the first.
        const emitted = new WeakMap();
        const emit = () => {
            for (const b of agg.blocks) {
                if (b.type !== 'text') continue;
                const last = emitted.get(b) || 0;
                if (b.text.length > last) {
                    onDelta && onDelta(b.text.slice(last));
                    emitted.set(b, b.text.length);
                }
            }
        };
        await transport.postStream({
            ...baseOpts,
            body: anthropicRequestBody({
                model: profile.model,
                system,
                messages,
                tools,
                maxTokens: ((typeof window !== 'undefined' && window.__omtAgentStore)
                    ? window.__omtAgentStore.effectiveMaxOutput(profile)
                    : 0)
                    || profile.max_output_tokens,
                images,
                cache: supportsPromptCacheMarkers(profile),
            }),
            onText: wireSSE((event, data) => { agg.handle(event, data); emit(); }, signal),
        });
        const finalized = agg.finalize();
        finalized.usage = finalized.usage || { input_tokens: 0, output_tokens: 0 };
        return finalized;
    }

    // openai chat completions
    let agg = null;
    let usage = { input_tokens: 0, output_tokens: 0 };
    let finishReason = null;
    await transport.postStream({
        ...baseOpts,
        body: {
            model: profile.model,
            messages: [{ role: 'system', content: system || '' }].concat(
                blocksToOpenAIMessages(messages, { images, reasoningOrigin: profile.id || null })),
            ...(tools && tools.length ? { tools: openaiToolDefs(tools) } : {}),
            stream: true,
            stream_options: { include_usage: true },
        },
        onText: wireSSE((event, data) => {
            if (data === '[DONE]') return;
            const d = safeJson(data);
            if (!d) return;
            if (d.usage) {
                usage = {
                    input_tokens: d.usage.prompt_tokens || 0,
                    output_tokens: d.usage.completion_tokens || 0,
                };
                const cached = (d.usage.prompt_tokens_details && d.usage.prompt_tokens_details.cached_tokens)
                    || d.usage.prompt_cache_hit_tokens || 0;
                if (cached) usage.cache_read_tokens = cached;
            }
            const choice = d.choices && d.choices[0];
            if (!choice) return;
            if (choice.finish_reason) finishReason = choice.finish_reason;
            agg = openaiAggregateToolCalls(agg, choice.delta || {});
            const delta = (choice.delta && choice.delta.content) || '';
            if (delta) onDelta && onDelta(delta);
            const reasoning = openaiReasoningDelta(choice.delta);
            if (reasoning) onThinking && onThinking(reasoning);
        }, signal),
    });
    // `length` is the output cap: the reply was cut, not finished.
    const finalized = openaiAggToBlocks(agg, {
        stopReason: finishReason === 'tool_calls' ? 'tool_use'
            : finishReason === 'length' ? 'max_tokens' : 'end_turn',
        origin: profile.id || null,
    });
    finalized.usage = usage;
    return finalized;
}

// Wire a raw-text stream into {event, data} SSE events. Works for both
// protocols (anthropic uses `event:` lines; openai only `data:`).
function wireSSE(onEvent, signal) {
    const parser = createSSEParser();
    return (text) => {
        if (signal && signal.aborted) throw new DOMException('aborted', 'AbortError');
        for (const ev of parser.feed(text)) onEvent(ev.event, ev.data);
    };
}
