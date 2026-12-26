import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import 'fake-indexeddb/auto';
import {
    AgentStore, AGENT_DB_NAME, openAgentDb, rebuildTranscript, repairUnpairedToolUse,
    loadProfiles, saveProfiles, normalizeProfile, normalizeProviderBaseUrl, parseExtraHeaders, normalizeExtraHeaders,
    formatExtraHeaders, selectedModelEntry, effectiveMaxContext,
    effectiveMaxOutput,
} from '../../agent/store.js';

async function resetAgentDb() {
    await new Promise((resolve, reject) => {
        const req = indexedDB.deleteDatabase(AGENT_DB_NAME);
        req.onsuccess = () => resolve();
        req.onerror = () => reject(req.error || new Error('failed to reset agent db'));
        req.onblocked = () => reject(new Error('agent db reset blocked'));
    });
}

describe('repairUnpairedToolUse', () => {
    it('appends is_error results for a trailing unpaired tool_use', () => {
        const messages = [
            { role: 'user', blocks: [{ type: 'text', text: 'go' }] },
            { role: 'assistant', blocks: [
                { type: 'text', text: 'working' },
                { type: 'tool_use', id: 't1', name: 'session_list', input: {} },
            ] },
        ];
        const out = repairUnpairedToolUse(messages);
        expect(out).toHaveLength(3);
        const repair = out[2];
        expect(repair.role).toBe('user');
        expect(repair.blocks[0].type).toBe('tool_result');
        expect(repair.blocks[0].tool_use_id).toBe('t1');
        expect(repair.blocks[0].is_error).toBe(true);
    });

    it('leaves paired sequences untouched', () => {
        const messages = [
            { role: 'assistant', blocks: [{ type: 'tool_use', id: 't1', name: 'x', input: {} }] },
            { role: 'user', blocks: [{ type: 'tool_result', tool_use_id: 't1', content: 'ok' }] },
            { role: 'assistant', blocks: [{ type: 'text', text: 'done' }] },
        ];
        expect(repairUnpairedToolUse(messages)).toHaveLength(3);
    });
});

describe('rebuildTranscript', () => {
    it('replays events and applies the compaction overlay', () => {
        const events = [
            { seq: 1, kind: 'session_meta', payload: { id: 's1', model: 'm' } },
            { seq: 2, kind: 'message', payload: { role: 'user', blocks: [{ type: 'text', text: 'old1' }] } },
            { seq: 3, kind: 'message', payload: { role: 'assistant', blocks: [{ type: 'text', text: 'old2' }] } },
            { seq: 4, kind: 'compact', payload: { summary: 'did old things' } },
            { seq: 5, kind: 'message', payload: { role: 'user', blocks: [{ type: 'text', text: 'recent' }] } },
            { seq: 6, kind: 'goal', payload: { text: 'finish', status: 'active' } },
        ];
        const out = rebuildTranscript(events);
        expect(out.session_meta.id).toBe('s1');
        expect(out.goal.status).toBe('active');
        expect(out.messages[0].blocks[0].text).toContain('did old things');
        expect(out.messages.map((m) => m.blocks[0].text)).not.toContain('old1');
        expect(out.messages.some((m) => m.blocks.some((b) => b.text === 'recent'))).toBe(true);
    });

    it('attaches the row timestamp as the render-only _ts field', () => {
        const events = [
            { seq: 1, kind: 'message', ts: 1700000000000, payload: { role: 'user', blocks: [{ type: 'text', text: 'hi' }] } },
            { seq: 2, kind: 'message', ts: 1700000009000, payload: { role: 'assistant', blocks: [{ type: 'text', text: 'yo' }] } },
        ];
        const out = rebuildTranscript(events);
        expect(out.messages[0]._ts).toBe(1700000000000);
        expect(out.messages[1]._ts).toBe(1700000009000);
        // the API-visible shape stays {role, blocks} — _ts rides along as a
        // plain property the provider builders never read
        expect(out.messages[0].role).toBe('user');
        expect(out.messages[0].blocks[0].type).toBe('text');
    });

    it('aligns restored message sequences and does not mutate event payloads', () => {
        const firstPayload = Object.freeze({
            role: 'user',
            blocks: [{ type: 'text', text: 'kept' }],
        });
        const toolPayload = Object.freeze({
            role: 'assistant',
            blocks: [{ type: 'tool_use', id: 't1', name: 'x', input: {} }],
        });
        const events = [
            { seq: 1, kind: 'message', payload: { role: 'user', blocks: [{ type: 'text', text: 'old' }] } },
            { seq: 2, kind: 'message', ts: 1700000000000, payload: firstPayload },
            { seq: 3, kind: 'compact', payload: { summary: 'old history', first_kept_seq: 2 } },
            { seq: 4, kind: 'message', ts: 1700000009000, payload: toolPayload },
        ];
        const out = rebuildTranscript(events);

        expect(out.message_seqs).toEqual([null, 2, 4, null]);
        expect(out.message_seqs).toHaveLength(out.messages.length);
        expect(out.messages[1]._ts).toBe(1700000000000);
        expect(out.messages[2]._ts).toBe(1700000009000);
        expect(firstPayload).toEqual({
            role: 'user',
            blocks: [{ type: 'text', text: 'kept' }],
        });
        expect(toolPayload).toEqual({
            role: 'assistant',
            blocks: [{ type: 'tool_use', id: 't1', name: 'x', input: {} }],
        });
        expect(firstPayload).not.toHaveProperty('_ts');
        expect(toolPayload).not.toHaveProperty('_ts');
    });

    it('keeps the kept-window on resume (real core persistence shape)', () => {
        // Shape written by AgentHarness._compact: message seqs 1..5, the
        // compact event lands AFTER them but points at the first KEPT message
        // via payload.first_kept_seq. Messages with seq >= first_kept_seq must
        // survive the rebuild — anything else silently drops the kept window
        // on every page reload (review B1).
        const events = [
            { seq: 1, kind: 'session_meta', payload: { id: 's1', model: 'm' } },
            { seq: 2, kind: 'message', payload: { role: 'user', blocks: [{ type: 'text', text: 'summarized-1' }] } },
            { seq: 3, kind: 'message', payload: { role: 'assistant', blocks: [{ type: 'text', text: 'summarized-2' }] } },
            { seq: 4, kind: 'message', payload: { role: 'user', blocks: [{ type: 'text', text: 'kept-1' }] } },
            { seq: 5, kind: 'message', payload: { role: 'assistant', blocks: [{ type: 'text', text: 'kept-2' }] } },
            { seq: 6, kind: 'compact', payload: { summary: 'older history', first_kept_seq: 4 } },
            { seq: 7, kind: 'message', payload: { role: 'user', blocks: [{ type: 'text', text: 'after-compact' }] } },
        ];
        const out = rebuildTranscript(events);
        const texts = out.messages.map((m) => m.blocks[0].text);
        expect(texts[0]).toContain('older history');
        expect(texts).toContain('kept-1');
        expect(texts).toContain('kept-2');
        expect(texts).toContain('after-compact');
        expect(texts.join(' ')).not.toContain('summarized-1');
    });

    // issue #16, review round 3 (a leftover of W8-05): _compact() never stores
    // a compaction without a summary. Should a stored record lose it anyway,
    // the rebuild must not feed an empty summary back and drop the older
    // history with it — it reads as "no compaction happened".
    it('a compaction record without a usable summary is ignored: nothing is fed back, the whole history stays', () => {
        const message = (seq, text) => ({ seq, kind: 'message', payload: { role: 'user', blocks: [{ type: 'text', text }] } });
        for (const payload of [
            {},
            { summary: '' },
            { summary: ' \n ' },
            { summary: null },
            { summary: 7 },
            { summary: '<｜｜DSML｜｜ calls>\n<｜｜DSML｜｜ invoke name="js_run">return 1;</｜｜DSML｜｜ invoke>\n</｜｜DSML｜｜ calls>' },
            { summary: '<tool_call>{"name":"js_run"}</tool_call>' },
            null,
            undefined,
        ]) {
            const what = 'payload ' + JSON.stringify(payload);
            const out = rebuildTranscript([message(1, 'old'), { seq: 2, kind: 'compact', payload }, message(3, 'new')]);
            expect(out.messages.map((m) => m.blocks[0].text), what).toEqual(['old', 'new']);
            expect(out.message_seqs, what).toEqual([1, 3]);
            expect(out.compaction, what).toBeNull();
        }
    });

    it('an earlier compaction that has a summary still counts when a later record has none', () => {
        const message = (seq, text) => ({ seq, kind: 'message', payload: { role: 'user', blocks: [{ type: 'text', text }] } });
        const out = rebuildTranscript([
            message(1, 'summarized'),
            { seq: 2, kind: 'compact', payload: { summary: 'older history', first_kept_seq: 2 } },
            message(3, 'kept-1'),
            { seq: 4, kind: 'compact', payload: {} },
            message(5, 'kept-2'),
        ]);
        const texts = out.messages.map((m) => m.blocks[0].text);
        expect(texts[0]).toContain('older history');
        expect(texts.slice(1)).toEqual(['kept-1', 'kept-2']);
        expect(out.compaction).toEqual({ summary: 'older history', first_kept_seq: 2 });
    });

    it('injects a visible [interrupted] fragment where the run stopped', () => {
        const events = [
            { seq: 1, kind: 'message', payload: { role: 'user', blocks: [{ type: 'text', text: 'go' }] } },
            { seq: 2, kind: 'message', payload: { role: 'assistant', blocks: [{ type: 'text', text: 'halfway' }] } },
            { seq: 3, kind: 'interrupted', payload: { at: 123 } },
            { seq: 4, kind: 'message', payload: { role: 'user', blocks: [{ type: 'text', text: 'next run' }] } },
        ];
        const out = rebuildTranscript(events);
        const texts = out.messages.map((m) => m.blocks[0].text);
        const idx = texts.findIndex((t) => t.startsWith('[interrupted]'));
        expect(idx).toBe(2);
        expect(texts[3]).toBe('next run');
    });

    it('repairs a transcript that crashed between persist and execute', () => {
        const events = [
            { seq: 1, kind: 'message', payload: { role: 'user', blocks: [{ type: 'text', text: 'go' }] } },
            { seq: 2, kind: 'message', payload: { role: 'assistant', blocks: [{ type: 'tool_use', id: 't9', name: 'x', input: {} }] } },
        ];
        const out = rebuildTranscript(events);
        const last = out.messages[out.messages.length - 1];
        expect(last.role).toBe('user');
        expect(last.blocks[0].is_error).toBe(true);
    });
});

describe('profiles', () => {
    it('normalizeProfile validates and normalizes', () => {
        const p = normalizeProfile({
            protocol: 'anthropic', base_url: 'https://api.anthropic.com/', model: 'claude-x',
        });
        expect(p.base_url).toBe('https://api.anthropic.com');
        expect(p.max_context_tokens).toBe(262144);
        expect(p.max_output_tokens).toBe(65536);
        expect(p.secret_scheme).toBe(null);
        expect(() => normalizeProfile({ protocol: 'openai' })).toThrow();
        expect(() => normalizeProfile({ base_url: 'https://x', protocol: 'openai' })).toThrow();
    });

    it('normalizeProfile accepts named schemes and sane header names, drops garbage', () => {
        const base = { protocol: 'anthropic', base_url: 'https://ark.example/api', model: 'm' };
        expect(normalizeProfile({ ...base, secret_scheme: 'bearer' }).secret_scheme).toBe('bearer');
        expect(normalizeProfile({ ...base, secret_scheme: 'x-api-key' }).secret_scheme).toBe('x-api-key');
        expect(normalizeProfile({ ...base, secret_scheme: 'x-custom-auth' }).secret_scheme).toBe('x-custom-auth');
        expect(normalizeProfile({ ...base, secret_scheme: '' }).secret_scheme).toBe(null);
        // An invalid header shape falls back to the per-protocol default
        // (null) rather than poisoning the profile.
        expect(normalizeProfile({ ...base, secret_scheme: 'not a header!' }).secret_scheme).toBe(null);
    });

    it('round-trips through storage without secrets', () => {
        const storage = { items: {}, getItem(k) { return this.items[k] || null; }, setItem(k, v) { this.items[k] = v; } };
        saveProfiles(storage, [normalizeProfile({ name: 'p', base_url: 'https://x', model: 'm', secret_name: 'sk' })]);
        const loaded = loadProfiles(storage);
        expect(loaded).toHaveLength(1);
        expect(loaded[0].secret_name).toBe('sk'); // name only — the key itself never exists here
    });
});

describe('profiles — model list (unified provider form)', () => {
    const ids = (p) => p.models.map((m) => m.id);
    it('accepts models as array, string, textarea shape, or legacy model field', () => {
        expect(ids(normalizeProfile({ base_url: 'https://x.test', models: ['a', 'b'] })))
            .toEqual(['a', 'b']);
        expect(ids(normalizeProfile({ base_url: 'https://x.test', models: 'a\nb\nc' })))
            .toEqual(['a', 'b', 'c']);
        expect(ids(normalizeProfile({ base_url: 'https://x.test', model: 'legacy' })))
            .toEqual(['legacy']);
        // dedupe + drop empties
        expect(ids(normalizeProfile({ base_url: 'https://x.test', models: 'a\n\na\nb' })))
            .toEqual(['a', 'b']);
    });

    it('carries the agentbase per-model fields: display name, max_context, max_output', () => {
        const p = normalizeProfile({
            base_url: 'https://x.test',
            models: 'claude-x | Claude X | 200000 | 8192\nplain-y',
        });
        expect(p.models[0]).toEqual({
            id: 'claude-x', display_name: 'Claude X', max_context: 200000, max_output: 8192,
        });
        // bare string entry: display defaults to the id, limits to 0
        expect(p.models[1]).toEqual({ id: 'plain-y', display_name: 'plain-y', max_context: 0, max_output: 0 });
        // structured entries round-trip too
        const q = normalizeProfile({
            base_url: 'https://x.test',
            models: [{ id: 'm', display_name: 'M', max_context: 1000, max_output: 2000 }],
        });
        expect(q.models[0]).toEqual({ id: 'm', display_name: 'M', max_context: 1000, max_output: 2000 });
    });

    it('selectedModelEntry/effectiveMaxContext/effectiveMaxOutput resolve per selection', () => {
        const p = normalizeProfile({
            base_url: 'https://x.test', protocol: 'anthropic',
            models: [{ id: 'big', max_context: 200000, max_output: 32000 }, { id: 'small' }],
        });
        p.model = 'big';
        expect(selectedModelEntry(p).id).toBe('big');
        expect(effectiveMaxContext(p)).toBe(200000);
        expect(effectiveMaxOutput(p)).toBe(32000);
        p.model = 'small';
        expect(effectiveMaxContext(p)).toBe(262144);
        // The Anthropic format must name a cap; unknown stays below what
        // current models refuse.
        expect(effectiveMaxOutput(p)).toBe(32000);
        expect(effectiveMaxOutput({ ...p, protocol: 'openai' })).toBe(65536);
    });

    it('model tracks the first entry when unset, and overrides when set', () => {
        expect(normalizeProfile({ base_url: 'https://x.test', models: 'a\nb' }).model).toBe('a');
        expect(normalizeProfile({ base_url: 'https://x.test', models: 'a\nb', model: 'b' }).model).toBe('b');
        // the selection is always the entry id
        expect(normalizeProfile({ base_url: 'https://x.test', models: [{ id: 'x', display_name: 'X' }] }).model).toBe('x');
    });

    it('derives the secret slot deterministically — the user never names it', () => {
        const p = normalizeProfile({ id: 'p-abc123', base_url: 'https://x.test', model: 'm' });
        expect(p.secret_name).toBe('omt-agent-pabc123');
        // an explicit legacy name survives untouched
        const q = normalizeProfile({ base_url: 'https://x.test', model: 'm', secret_name: 'sk' });
        expect(q.secret_name).toBe('sk');
    });

    it('parses, normalizes, and formats custom extra_headers', () => {
        expect(parseExtraHeaders('  \n\n  ')).toBeNull();
        const parsed = parseExtraHeaders(
            'x-opencode-session: {{session_id}}\n'
            + 'X-Proxy-Url: https://example.com:8443/a\n'
            + 'x-proxy-url: https://override.example/b\n',
        );
        expect(parsed).toEqual({
            'x-opencode-session': '{{session_id}}',
            'x-proxy-url': 'https://override.example/b',
        });
        expect(formatExtraHeaders(parsed)).toBe(
            'x-opencode-session: {{session_id}}\nx-proxy-url: https://override.example/b',
        );
        const profile = normalizeProfile({
            base_url: 'https://opencode.ai/inference/go/anthropic/v1',
            protocol: 'anthropic',
            model: 'deepseek-v4.1-flash',
            extra_headers: 'x-opencode-session: {{session_id}}',
        });
        expect(profile.extra_headers).toEqual({ 'x-opencode-session': '{{session_id}}' });
    });

    it('rejects malformed, reserved, and credential extra_headers', () => {
        expect(() => parseExtraHeaders('missing-colon')).toThrow(/Name: value/);
        expect(() => parseExtraHeaders('Bad Header: 1')).toThrow(/Invalid custom header name/);
        expect(() => parseExtraHeaders('x-empty:   ')).toThrow(/requires a value/);
        expect(() => parseExtraHeaders('Authorization: Bearer secret')).toThrow(/reserved/);
        expect(() => parseExtraHeaders('X-API-Key: sk-1')).toThrow(/reserved/);
        expect(() => parseExtraHeaders('Host: evil.example')).toThrow(/reserved/);
        expect(() => normalizeExtraHeaders({ 'x-custom-auth': '1' }, { secretScheme: 'X-Custom-Auth' }))
            .toThrow(/reserved/);
    });

    it('normalizes provider base_url preserving query, stripping hash and trailing slash, rejecting credentials', () => {
        expect(normalizeProviderBaseUrl('https://proxy.example.com/hub/v1/?region=test#frag'))
            .toBe('https://proxy.example.com/hub/v1?region=test');
        expect(normalizeProviderBaseUrl('https://proxy.example.com/')).toBe('https://proxy.example.com');
        expect(() => normalizeProviderBaseUrl('https://user:pass@proxy.example.com/v1')).toThrow(/credentials/);
        const profile = normalizeProfile({
            base_url: 'https://proxy.example.com/hub/v1/?region=test#frag',
            model: 'm1',
        });
        expect(profile.base_url).toBe('https://proxy.example.com/hub/v1?region=test');
    });
});

describe('AgentStore metadata and session persistence', () => {
    let db;
    let store;

    beforeEach(async () => {
        await resetAgentDb();
        db = await openAgentDb();
        store = new AgentStore(db);
    });

    afterEach(async () => {
        if (db) db.close();
        db = null;
        store = null;
        await resetAgentDb();
    });

    it('atomically merges flexible metadata fields while preserving the session id', async () => {
        const initial = {
            id: 's1', provider: 'p1', model: 'm1', created_at: 1, custom: { keep: true },
        };
        await store.putMeta(initial);

        const updated = await store.updateMeta('s1', {
            id: 'other-session',
            title: 'Renamed',
            title_source: 'user',
            pinned: true,
            favorite: false,
            updated_at: 2,
            preview: 'latest output',
        });

        expect(updated).toEqual({
            ...initial,
            title: 'Renamed',
            title_source: 'user',
            pinned: true,
            favorite: false,
            updated_at: 2,
            preview: 'latest output',
        });
        expect(await store.getMeta('s1')).toEqual(updated);
        expect(await store.getMeta('other-session')).toBeUndefined();
    });

    it.each(['manual', 'auto'])('does not replace an existing %s title with an auto title', async (titleSource) => {
        const initial = {
            id: 's1', title: `${titleSource} title`, title_source: titleSource, updated_at: 1,
        };
        await store.putMeta(initial);

        const result = await store.updateMeta('s1', {
            title: 'Generated title',
            title_source: 'auto',
            updated_at: 2,
        });

        expect(result).toEqual(initial);
        expect(await store.getMeta('s1')).toEqual(initial);
    });

    it('keeps a concurrent manual title when the auto update starts second', async () => {
        await store.putMeta({ id: 's1', title: 'Seed title', title_source: 'seed' });

        const manualUpdate = store.updateMeta('s1', {
            title: 'Manual title',
            title_source: 'manual',
            updated_at: 2,
        });
        const autoUpdate = store.updateMeta('s1', {
            title: 'Generated title',
            title_source: 'auto',
            updated_at: 3,
        });
        const [, autoResult] = await Promise.all([manualUpdate, autoUpdate]);

        expect(autoResult).toEqual({
            id: 's1', title: 'Manual title', title_source: 'manual', updated_at: 2,
        });
        expect(await store.getMeta('s1')).toEqual(autoResult);
    });

    it('returns null for a missing session without creating metadata', async () => {
        await expect(store.updateMeta('missing', { title: 'should not create' })).resolves.toBeNull();
        expect(await store.getMeta('missing')).toBeUndefined();
        expect(await store.listMetas()).toEqual([]);
    });

    it('rolls back transcript and metadata together when session deletion aborts', async () => {
        const initial = { id: 's1', provider: 'p1', model: 'm1' };
        await store.putMeta(initial);
        await store.appendEvent('s1', {
            kind: 'message',
            payload: { role: 'user', blocks: [{ type: 'text', text: 'keep me' }] },
        });

        // Extend the fake IDB connection with a deterministic transaction
        // failure at the second store. A real IndexedDB abort must restore
        // every write queued earlier in this same transaction.
        const failingDb = {
            transaction(...args) {
                const tx = db.transaction(...args);
                const originalObjectStore = tx.objectStore.bind(tx);
                const metaStore = originalObjectStore('meta');
                metaStore.delete = () => {
                    tx.abort();
                };
                tx.objectStore = (name) => name === 'meta'
                    ? metaStore : originalObjectStore(name);
                return tx;
            },
        };

        await expect(new AgentStore(failingDb).deleteSession('s1')).rejects.toThrow();
        expect(await store.getMeta('s1')).toEqual(initial);
        expect(await store.listEvents('s1')).toHaveLength(1);
    });

    it('removes metadata and transcript only after the shared transaction completes', async () => {
        await store.putMeta({ id: 's1', provider: 'p1', model: 'm1' });
        await store.appendEvent('s1', {
            kind: 'message',
            payload: { role: 'user', blocks: [{ type: 'text', text: 'delete me' }] },
        });

        await store.deleteSession('s1');
        expect(await store.getMeta('s1')).toBeUndefined();
        expect(await store.listEvents('s1')).toEqual([]);
    });
});
