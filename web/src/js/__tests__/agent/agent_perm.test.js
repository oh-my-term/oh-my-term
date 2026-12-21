import { describe, it, expect, afterEach } from 'vitest';
import {
    decide, matchesPattern, defaultDecisions, recordDecision, recordDeny,
    loadRules, saveRules, readRules, updateRules, withRulesLock, setRulesLock,
    loadYolo, saveYolo, mcpPermName, PERM_RULES_KEY, YOLO_KEY,
    readWithdrawn, noteWithdrawn, WITHDRAWN_KEY,
} from '../../agent/perm.js';

const emptyRules = () => ({ allow: [], deny: [], sessionAllow: [] });

describe('matchesPattern', () => {
    it('matches exact names and prefix wildcards only', () => {
        expect(matchesPattern('terminal_write', 'terminal_write')).toBe(true);
        expect(matchesPattern('plugin_x_*', 'plugin_x_get')).toBe(true);
        expect(matchesPattern('plugin_x_*', 'plugin_y_get')).toBe(false);
        expect(matchesPattern('term', 'terminal_write')).toBe(false);
    });

    // issue #16 W8-10: MCP servers are exact names. The old prefix form let
    // "mcp_github_*" match server "github_" as well ("_" is legal in a name).
    it('MCP server names are exact: one server cannot match its name-extension', () => {
        expect(matchesPattern('mcp:github', 'mcp:github')).toBe(true);
        expect(matchesPattern('mcp:github', 'mcp:github_')).toBe(false);
        expect(matchesPattern(mcpPermName('github_'), 'mcp:github')).toBe(false);
        expect(mcpPermName('github')).toBe('mcp:github');
        expect(mcpPermName('a-b_C9')).toBe('mcp:a-b_C9');
        expect(mcpPermName('a.b')).toBe('mcp:a%2Eb');
        expect(mcpPermName('*')).toBe('mcp:%2A');
        expect(mcpPermName('中文')).toBe('mcp:%4E2D%6587'); // per UTF-16 code unit
        // A model-supplied server name can never become a wildcard rule or
        // forge the separator.
        expect(mcpPermName('github*').endsWith('*')).toBe(false);
        expect(mcpPermName('mcp:github')).toBe('mcp:mcp%3Agithub');
    });
});

describe('decide', () => {
    it('deny beats allow', () => {
        const rules = { allow: ['terminal_write'], deny: ['terminal_write'], sessionAllow: [] };
        expect(decide({ toolName: 'terminal_write', risk: 'mutating', rules })).toBe('deny');
    });

    it('sessionAllow grants without persistence', () => {
        const rules = { allow: [], deny: [], sessionAllow: ['session_create'] };
        expect(decide({ toolName: 'session_create', risk: 'mutating', rules })).toBe('allow');
    });

    it('agent-created sessions make terminal writes and closes allow', () => {
        expect(decide({ toolName: 'terminal_write', risk: 'mutating', rules: emptyRules(), ctx: { agentCreatedSession: true } })).toBe('allow');
        expect(decide({ toolName: 'session_close', risk: 'dangerous', rules: emptyRules(), ctx: { agentCreatedSession: true } })).toBe('allow');
        expect(decide({ toolName: 'terminal_write', risk: 'mutating', rules: emptyRules(), ctx: { agentCreatedSession: false } })).toBe('ask');
    });

    it('readonly defaults to allow, unknown mutating asks, unknown dangerous denies', () => {
        expect(decide({ toolName: 'whatever_read', risk: 'readonly', rules: emptyRules() })).toBe('allow');
        expect(decide({ toolName: 'whatever_mut', risk: 'mutating', rules: emptyRules() })).toBe('ask');
        expect(decide({ toolName: 'whatever_danger', risk: 'dangerous', rules: emptyRules() })).toBe('deny');
    });

    it('built-in defaults match the design matrix', () => {
        const d = defaultDecisions();
        expect(d.session_create).toBe('ask');
        expect(d.terminal_read).toBe('allow');
        expect(d.plan_update).toBe('allow');
    });
});

describe('remembering decisions', () => {
    it('always-allow is persisted for non-dangerous tools only', () => {
        // Control: a per-terminal grant is what the contract lets the user
        // remember across chats (agent-harness.md §8.2).
        const r1 = recordDecision(emptyRules(), { toolName: 'terminal_write:s1', risk: 'mutating', remember: 'always' });
        expect(r1.allow).toContain('terminal_write:s1');
        const r2 = recordDecision(emptyRules(), { toolName: 'session_close', risk: 'dangerous', remember: 'always' });
        expect(r2.allow).toEqual([]);
    });

    // issue #16 W8-02: approving session_create once hands the agent a
    // terminal it can type into unasked (decide(): terminal_write →
    // agent-created session); file_write rewrites the workspace files that
    // feed the next chat. Both are chat-scoped only (contract §8.2 lists
    // them as "ask (session-level memory)").
    const CHAT_SCOPED = ['session_create', 'file_write'];

    it('"always" on a chat-scoped tool degrades to chat memory and is never persisted', () => {
        for (const toolName of CHAT_SCOPED) {
            const r = recordDecision(emptyRules(), { toolName, risk: 'mutating', remember: 'always' });
            expect(r.allow, toolName).toEqual([]);
            expect(r.sessionAllow, toolName).toContain(toolName);
            // A pre-existing persisted entry is not extended either.
            const stale = { allow: [toolName], deny: [], sessionAllow: [] };
            const next = recordDecision(stale, { toolName, risk: 'mutating', remember: 'always' });
            expect(next.allow, toolName).toEqual([toolName]); // untouched here; loadRules/saveRules drop it
            expect(next.sessionAllow, toolName).toContain(toolName);
        }
    });

    it('legacy stored "always allow" entries for chat-scoped tools no longer pre-approve them', () => {
        for (const toolName of CHAT_SCOPED) {
            const ask = { toolName, risk: 'mutating', ctx: {} };
            // Exact entry written by older builds, and wildcards that would match it.
            expect(decide({ ...ask, rules: { allow: [toolName], deny: [], sessionAllow: [] } }), toolName).toBe('ask');
            expect(decide({ ...ask, rules: { allow: ['*', toolName.slice(0, 8) + '*'], deny: [], sessionAllow: [] } }), toolName).toBe('ask');
            // Chat memory still applies — the normal "allow for this chat" path.
            expect(decide({ ...ask, rules: { allow: [], deny: [], sessionAllow: [toolName] } }), toolName).toBe('allow');
            // An explicit stored deny keeps winning.
            expect(decide({ ...ask, rules: { allow: [], deny: [toolName], sessionAllow: [toolName] } }), toolName).toBe('deny');
        }
    });

    it('a wildcard still governs the tools it was stored for', () => {
        // Only the chat-scoped names ignore persisted entries; the same
        // wildcard keeps working for everything else.
        const rules = { allow: ['session_*'], deny: [], sessionAllow: [] };
        expect(decide({ toolName: 'session_list', risk: 'mutating', rules })).toBe('allow');
        expect(decide({ toolName: 'session_create', risk: 'mutating', rules })).toBe('ask');
        const target = { allow: ['terminal_write:s1'], deny: [], sessionAllow: [] };
        const ctx = { baseToolName: 'terminal_write' };
        expect(decide({ toolName: 'terminal_write:s1', risk: 'mutating', rules: target, ctx })).toBe('allow');
        expect(decide({ toolName: 'terminal_write:s2', risk: 'mutating', rules: target, ctx })).toBe('ask');
    });

    it('loadRules drops the legacy persisted chat-scoped grants and keeps the rest', () => {
        const storage = { items: {}, getItem(k) { return this.items[k] || null; }, setItem(k, v) { this.items[k] = v; } };
        storage.items[PERM_RULES_KEY] = JSON.stringify({ allow: ['session_create', 'file_write', 'terminal_write:s1', 'session_*'], deny: ['session_close'] });
        const loaded = loadRules(storage);
        expect(loaded.allow).toEqual(['terminal_write:s1', 'session_*']);
        expect(loaded.deny).toEqual(['session_close']);
    });

    it('loadRules rewrites stored "mcp_<server>_*" names to the exact form and leaves the rest', () => {
        const storage = { items: {}, getItem(k) { return this.items[k] || null; }, setItem(k, v) { this.items[k] = v; } };
        storage.items[PERM_RULES_KEY] = JSON.stringify({
            allow: ['mcp_github_*', 'mcp_a_b_*', 'mcp_a__*', 'file_x', 'terminal_write:s1'],
            deny: ['mcp_files_*', 'session_close'],
        });
        const loaded = loadRules(storage);
        expect(loaded.allow).toEqual(['mcp:github', 'mcp:a_b', 'mcp:a_', 'file_x', 'terminal_write:s1']);
        expect(loaded.deny).toEqual(['mcp:files', 'session_close']);
        // Entries that are not the dialog's spelling are kept verbatim: a
        // bare wildcard stops matching the new names (tightening), and a
        // hand-edited "mcp_github" never matched a server anyway.
        storage.items[PERM_RULES_KEY] = JSON.stringify({ allow: ['mcp_*', 'mcp_github', '*', 7, null], deny: [] });
        expect(loadRules(storage).allow).toEqual(['mcp_*', 'mcp_github', '*', 7, null]);
        expect(decide({ toolName: 'mcp:github', risk: 'mutating', rules: { allow: ['mcp_*'], deny: [], sessionAllow: [] } })).toBe('ask');
        // Partial storage keeps the old per-list tolerance.
        storage.items[PERM_RULES_KEY] = JSON.stringify({ allow: ['mcp_github_*'] });
        expect(loadRules(storage)).toEqual({ allow: ['mcp:github'], deny: [], sessionAllow: [] });
    });

    it('saveRules never writes a chat-scoped grant, even from rules that still carry one', () => {
        const storage = { items: {}, getItem(k) { return this.items[k] || null; }, setItem(k, v) { this.items[k] = v; } };
        saveRules(storage, {
            allow: ['session_create', 'file_write', 'terminal_write:s1'], deny: ['session_close'], sessionAllow: ['session_create'],
        });
        expect(JSON.parse(storage.items[PERM_RULES_KEY])).toEqual({ allow: ['terminal_write:s1'], deny: ['session_close'] });
        expect(loadRules(storage).allow).toEqual(['terminal_write:s1']);
    });

    it('yolo turns asks into allows but never overrides deny (§8.0)', () => {
        const rules = emptyRules();
        // dangerous default (session_close) and mutating default both pass…
        expect(decide({ toolName: 'session_close', risk: 'dangerous', rules, ctx: {}, yolo: true })).toBe('allow');
        expect(decide({ toolName: 'session_create', risk: 'mutating', rules, ctx: {}, yolo: true })).toBe('allow');
        // …an explicit deny rule is still the hardest boundary.
        const denied = { allow: [], deny: ['session_close'], sessionAllow: [] };
        expect(decide({ toolName: 'session_close', risk: 'dangerous', rules: denied, ctx: {}, yolo: true })).toBe('deny');
        // yolo off → original matrix.
        expect(decide({ toolName: 'session_close', risk: 'dangerous', rules, ctx: {}, yolo: false })).toBe('ask');
    });

    it('yolo state persists via loadYolo/saveYolo', () => {
        const storage = { items: {}, getItem(k) { return this.items[k] || null; }, setItem(k, v) { this.items[k] = v; } };
        expect(loadYolo(storage)).toBe(false);
        saveYolo(storage, true);
        expect(storage.items[YOLO_KEY]).toBe('1');
        expect(loadYolo(storage)).toBe(true);
        saveYolo(storage, false);
        expect(loadYolo(storage)).toBe(false);
    });

    it('dangerous tools get no session memory either (review M4)', () => {
        // One "allow for this chat" on a dangerous tool must not auto-approve
        // its later calls — including against user-created sessions.
        const r = recordDecision(emptyRules(), { toolName: 'session_close', risk: 'dangerous', remember: 'session' });
        expect(r.sessionAllow).toEqual([]);
        const decision = decide({
            toolName: 'session_close', risk: 'dangerous', rules: r,
            ctx: { agentCreatedSession: false },
        });
        expect(decision).toBe('ask');
    });

    it('session memory is not persisted by saveRules', () => {
        const rules = { allow: ['a'], deny: [], sessionAllow: ['b'] };
        const storage = { items: {}, getItem(k) { return this.items[k] || null; }, setItem(k, v) { this.items[k] = v; } };
        saveRules(storage, rules);
        const stored = JSON.parse(storage.items[PERM_RULES_KEY]);
        expect(stored.sessionAllow).toBeUndefined();
        const loaded = loadRules(storage);
        expect(loaded.sessionAllow).toEqual([]);
    });

    it('deny-always removes any allow for the tool', () => {
        const rules = { allow: ['session_create'], deny: [], sessionAllow: [] };
        const next = recordDeny(rules, { toolName: 'session_create', remember: 'always' });
        expect(next.allow).toEqual([]);
        expect(next.deny).toContain('session_create');
    });
});

describe('target-scoped grants', () => {
    it('remembered writes apply only to the authorized terminal', () => {
        const rules = { allow: ['terminal_write:one'], deny: [], sessionAllow: [] };
        const common = { risk: 'mutating', rules, ctx: { baseToolName: 'terminal_write' } };
        expect(decide({ ...common, toolName: 'terminal_write:one' })).toBe('allow');
        expect(decide({ ...common, toolName: 'terminal_write:two' })).toBe('ask');
    });
    it('does not expand legacy broad allows into target grants', () => {
        const rules = { allow: ['terminal_write', '*'], deny: [], sessionAllow: [] };
        expect(decide({ toolName: 'terminal_write:two', risk: 'mutating', rules, ctx: { baseToolName: 'terminal_write' } })).toBe('ask');
    });
    it('broad deny still overrides a target grant and full access', () => {
        const rules = { allow: ['terminal_write:one'], deny: ['terminal_write'], sessionAllow: [] };
        expect(decide({ toolName: 'terminal_write:one', risk: 'mutating', rules, ctx: { baseToolName: 'terminal_write' }, yolo: true })).toBe('deny');
    });
    it('wildcard grants cannot remember dangerous operations', () => {
        expect(decide({ toolName: 'session_close', risk: 'dangerous', rules: { allow: ['*'], deny: [], sessionAllow: [] } })).toBe('ask');
    });
});

// issue #16 W8-10 / codex P3 review ②: the old engine took any trailing "*".
// A deny wider than one server, written by hand as "mcp_git*", must keep its
// reach now that exact names replaced the prefixes — otherwise a migrated
// per-server allow would win exactly where the user had denied.
describe('legacy hand-written MCP denies keep their reach', () => {
    const storage = () => ({ items: {}, getItem(k) { return this.items[k] || null; }, setItem(k, v) { this.items[k] = v; } });
    const on = (toolName, rules, risk = 'mutating') => decide({ toolName, risk, rules });

    it('a wide deny denies every server it named, whatever is allowed for them', () => {
        const rules = { allow: ['mcp:github', 'mcp:gitlab', 'mcp:files'], deny: ['mcp_git*'], sessionAllow: ['mcp:github'] };
        expect(on('mcp:github', rules)).toBe('deny');
        expect(on('mcp:gitlab', rules)).toBe('deny');
        expect(on('mcp:github_', rules)).toBe('deny'); // the old prefix reached it too
        expect(on('mcp:files', rules)).toBe('allow');
        expect(on('mcp:gitea', rules)).toBe('deny');
    });

    it('after the upgrade the wide deny still outranks the per-server allows that were migrated', () => {
        const s = storage();
        s.items[PERM_RULES_KEY] = JSON.stringify({ allow: ['mcp_github_*', 'mcp_gitlab_*', 'mcp_files_*'], deny: ['mcp_git*'] });
        const rules = loadRules(s);
        expect(rules.allow).toEqual(['mcp:github', 'mcp:gitlab', 'mcp:files']);
        expect(rules.deny).toEqual(['mcp_git*']);
        expect(on('mcp:github', rules)).toBe('deny');
        expect(on('mcp:gitlab', rules)).toBe('deny');
        expect(on('mcp:files', rules)).toBe('allow');
        // What the same table meant before the upgrade, for comparison.
        const before = { allow: ['mcp_github_*', 'mcp_gitlab_*', 'mcp_files_*'], deny: ['mcp_git*'], sessionAllow: [] };
        expect(on('mcp_github_get', before)).toBe('deny');
        expect(on('mcp_files_get', before)).toBe('allow');
    });

    it('a prefix ending in "_" covers the server named before it, as the old engine did', () => {
        const rules = { allow: [], deny: ['mcp_github_*'], sessionAllow: ['mcp:github', 'mcp:github_x'] };
        // The dialog's own old spelling, if it ever reaches the engine unmigrated.
        expect(on('mcp:github', rules)).toBe('deny');
        expect(on('mcp:github_x', rules)).toBe('deny');
        expect(on('mcp:githubx', rules)).toBe('ask');
    });

    it('a deny on the whole MCP surface blocks both tools, with or without a server', () => {
        const rules = { allow: ['mcp:github'], deny: ['mcp_*'], sessionAllow: ['mcp:github'] };
        expect(on('mcp_list_tools', rules, 'readonly')).toBe('deny');
        expect(on('mcp_call', rules)).toBe('deny');
        expect(on('mcp:github', rules)).toBe('deny');
        expect(decide({ toolName: 'mcp_call', risk: 'mutating', rules, yolo: true })).toBe('deny');
    });

    it('the legacy shape is read for denies only — it never widens a grant', () => {
        expect(on('mcp:github', { allow: ['mcp_git*'], deny: [], sessionAllow: [] })).toBe('ask');
        expect(on('mcp:github', { allow: ['mcp_github_*'], deny: [], sessionAllow: [] })).toBe('ask');
        expect(on('mcp:github', { allow: ['mcp:github'], deny: [], sessionAllow: [] })).toBe('allow');
    });

    it('other tools and targets are untouched by the legacy reading', () => {
        expect(on('terminal_write:s1', { allow: ['terminal_write:s1'], deny: ['mcp_terminal*'], sessionAllow: [] })).toBe('allow');
        expect(on('mcpish_tool', { allow: [], deny: ['mcp_git*'], sessionAllow: [] })).toBe('ask');
        expect(on('mcp:x', { allow: [], deny: [null, 7, 'mcp_', 'mcp_*x'], sessionAllow: [] })).toBe('ask');
    });
});

// issue #16, round 4 ②: the stored table is shared by every chat and tab, so
// a change to it is read, changed, written back and read again as ONE step.
// "Could not read" is never taken for "no rules", and the answer says whether
// the change really landed.
describe('the shared table is read, changed and written as one step (round 4)', () => {
    const KEY = PERM_RULES_KEY;
    function mem() {
        return { items: {}, getItem(k) { return this.items[k] || null; }, setItem(k, v) { this.items[k] = v; } };
    }
    afterEach(() => { setRulesLock(undefined); });

    it('a table that cannot be read is reported; loadRules stays the tolerant front', () => {
        expect(readRules(mem())).toEqual({ ok: true, rules: emptyRules() });
        const blocked = mem();
        blocked.getItem = () => { throw new Error('SecurityError'); };
        expect(readRules(blocked)).toEqual({ ok: false, error: 'SecurityError' });
        expect(loadRules(blocked)).toEqual(emptyRules());
        const corrupt = mem();
        corrupt.items[KEY] = '{allow:';
        expect(readRules(corrupt).ok).toBe(false);
        const notAnObject = mem();
        notAnObject.items[KEY] = 'null';
        expect(readRules(notAnObject).ok).toBe(false);
        const good = mem();
        good.items[KEY] = JSON.stringify({ allow: ['mcp_github_*', 'session_create'], deny: ['mcp:files'] });
        expect(readRules(good)).toEqual({
            ok: true, rules: { allow: ['mcp:github'], deny: ['mcp:files'], sessionAllow: [] },
        });
    });

    it('a change is not written over a table that could not be read', async () => {
        const full = mem();
        saveRules(full, { allow: [], deny: ['mcp:files'], sessionAllow: [] });
        const raw = full.items[KEY];
        full.getItem = () => { throw new Error('SecurityError'); };
        const out = await updateRules(full, (r) => recordDecision(
            r, { toolName: 'file_read', risk: 'readonly', remember: 'always' }));
        expect(out).toEqual({ ok: false, error: 'SecurityError' });
        expect(full.items[KEY]).toBe(raw);
    });

    it('a write that fails is reported, and so is a change that throws', async () => {
        const full = mem();
        saveRules(full, { allow: ['mcp:x'], deny: [], sessionAllow: [] });
        full.setItem = () => { throw new Error('QuotaExceededError'); };
        expect(await updateRules(full, (r) => ({ ...r, allow: [] })))
            .toEqual({ ok: false, error: 'QuotaExceededError' });
        expect(await updateRules(full, () => { throw new Error('boom'); }))
            .toEqual({ ok: false, error: 'boom' });
    });

    // issue #16, review round 5: the read-back after the write had no case of
    // its own — with it removed from updateRules, every test here stayed green.
    it('a table that reads before the change but not after the write is not reported as saved (round 5)', async () => {
        const store = mem();
        saveRules(store, { allow: [], deny: [], sessionAllow: [] });
        const rawGet = store.getItem.bind(store);
        let reads = 0;
        store.getItem = (k) => {
            reads += 1;
            // The read before the change goes through; the one after the write does not.
            if (reads === 2) throw new Error('SecurityError: went away');
            return rawGet(k);
        };
        const out = await updateRules(store, (r) => recordDecision(
            r, { toolName: 'file_delete', risk: 'mutating', remember: 'always' }));
        expect(out).toEqual({ ok: false, error: 'SecurityError: went away', written: true });
        store.getItem = rawGet;
        // The write itself went through: the grant is on record.
        expect(loadRules(store).allow).toEqual(['file_delete']);
    });

    // issue #16, review round 7 (codex r6, P2): a change that decides to write
    // nothing used to answer with the bare stored table, and the harness took
    // that for its whole rule set — a chat's own session grants were wiped by
    // any lapsed approval. It is said now; and a write that landed but cannot
    // be read back is told apart from one that never happened.
    it('a change that writes nothing says so, and the table stays as it was (round 7)', async () => {
        const store = mem();
        saveRules(store, { allow: ['file_read'], deny: ['file_delete'], sessionAllow: [] });
        const out = await updateRules(store, () => null);
        expect(out).toEqual({
            ok: true, skipped: true, rules: { allow: ['file_read'], deny: ['file_delete'], sessionAllow: [] },
        });
        expect(loadRules(store)).toEqual({ allow: ['file_read'], deny: ['file_delete'], sessionAllow: [] });
    });

    it('a write that landed but could not be read back is reported as written, not confirmed (round 7)', async () => {
        const store = mem();
        saveRules(store, { allow: [], deny: [], sessionAllow: [] });
        const rawGet = store.getItem.bind(store);
        let reads = 0;
        store.getItem = (k) => {
            reads += 1;
            if (reads === 2) throw new Error('SecurityError: went away');
            return rawGet(k);
        };
        const out = await updateRules(store, (r) => recordDecision(
            r, { toolName: 'file_delete', risk: 'mutating', remember: 'always' }));
        expect(out).toEqual({ ok: false, error: 'SecurityError: went away', written: true });
    });

    it('a write the storage refuses is reported as not written (round 7)', async () => {
        const store = mem();
        saveRules(store, { allow: [], deny: [], sessionAllow: [] });
        store.setItem = () => { throw new Error('QuotaExceededError'); };
        const out = await updateRules(store, (r) => recordDecision(
            r, { toolName: 'file_delete', risk: 'mutating', remember: 'always' }));
        expect(out).toEqual({ ok: false, error: 'QuotaExceededError' });
        expect(out.written).not.toBe(true);
    });

    it('the answer is the table as it reads back, with the session memory the change made', async () => {
        const store = mem();
        saveRules(store, { allow: ['terminal_read'], deny: ['mcp:files'], sessionAllow: [] });
        const out = await updateRules(store, (r) => recordDecision(
            { ...r, sessionAllow: ['mcp:x'] },
            { toolName: 'terminal_write:s1', risk: 'mutating', remember: 'session' }));
        expect(out.ok).toBe(true);
        expect(out.rules).toEqual({
            allow: ['terminal_read'], deny: ['mcp:files'], sessionAllow: ['mcp:x', 'terminal_write:s1'],
        });
        // The chat's session memory is not what got persisted.
        expect(loadRules(store)).toEqual({ allow: ['terminal_read'], deny: ['mcp:files'], sessionAllow: [] });
    });

    it('null leaves the table as it is', async () => {
        const store = mem();
        saveRules(store, { allow: ['terminal_read'], deny: [], sessionAllow: [] });
        expect(await updateRules(store, () => null))
            .toEqual({ ok: true, skipped: true, rules: { allow: ['terminal_read'], deny: [], sessionAllow: [] } });
    });

    // A lock shared by the "pages" of a test, in the shape of Web Locks. Each
    // request waits its turn: the step runs on a later task, one at a time.
    function sharedLock() {
        const queue = [];
        let busy = false;
        const api = {
            calls: 0,
            request(name, options, step) {
                api.calls += 1;
                return new Promise((resolve, reject) => {
                    queue.push({ step, resolve, reject });
                    pump();
                });
            },
        };
        const pump = () => {
            if (busy || !queue.length) return;
            busy = true;
            const { step, resolve, reject } = queue.shift();
            setTimeout(() => {
                let out;
                try { out = { value: step() }; } catch (e) { out = { error: e }; }
                busy = false;
                pump();
                if (out.error) reject(out.error); else resolve(out.value);
            }, 0);
        };
        return api;
    }

    it('under a shared lock every change takes its turn and reads what the ones before wrote', async () => {
        const lock = sharedLock();
        setRulesLock(lock);
        const store = mem();
        saveRules(store, { allow: [], deny: [], sessionAllow: [] });
        const always = (toolName) => (r) => recordDecision(r, { toolName, risk: 'mutating', remember: 'always' });
        const both = await Promise.all([
            updateRules(store, always('mcp:x')),
            updateRules(store, (r) => recordDeny(r, { toolName: 'mcp:y', risk: 'mutating', remember: 'always' })),
            updateRules(store, always('file_read')),
        ]);
        expect(lock.calls).toBe(3);
        expect(both.every((o) => o.ok)).toBe(true);
        expect(loadRules(store)).toEqual({ allow: ['mcp:x', 'file_read'], deny: ['mcp:y'], sessionAllow: [] });
    });

    it('a step that throws does not leave the lock held', async () => {
        const lock = sharedLock();
        setRulesLock(lock);
        expect(await withRulesLock(() => { throw new Error('boom'); }).catch((e) => e.message)).toBe('boom');
        expect(await withRulesLock(() => 'next')).toBe('next');
        // The same with the runtime's own lock, where it has one: the step's
        // failure must not travel into the lock as a throwing callback.
        setRulesLock(undefined);
        const own = typeof navigator !== 'undefined' && navigator.locks;
        if (own && typeof own.request === 'function') {
            expect(await withRulesLock(() => { throw new Error('boom'); }).catch((e) => e.message)).toBe('boom');
            expect(await withRulesLock(() => 'after')).toBe('after');
            const { held } = await own.query();
            expect(held.filter((l) => l.name === 'omt-agent-perm-rules')).toEqual([]);
        }
    });

    // issue #16, review round 21 (codex r20, P2): two pages completing one
    // lost marker each withdrew the grants again — the second withdrawal
    // took a grant the user had given after the first. The step that
    // changes the table can now hand over what follows the change (leaving
    // the note of the withdrawal): it runs only once the change is on
    // record, and its failure is told apart from a change that never landed.
    it('what follows a change runs once the change is on record, and what it sees is the new table (round 21)', async () => {
        const store = mem();
        saveRules(store, { allow: [], deny: [], sessionAllow: [] });
        const calls = [];
        const out = await updateRules(store, (r) => recordDecision(
            r, { toolName: 'file_delete', risk: 'mutating', remember: 'always' }), () => {
                calls.push(loadRules(store).allow);
            });
        expect(calls).toEqual([['file_delete']]);
        expect(out.ok).toBe(true);
        expect(out.rules.allow).toEqual(['file_delete']);
    });

    it('nothing follows a change that is not on record: not read, nothing to write, write refused, not read back (round 21)', async () => {
        let calls = 0;
        const settled = () => { calls += 1; };
        // The table could not be read.
        const blind = mem();
        blind.getItem = () => { throw new Error('SecurityError'); };
        expect(await updateRules(blind, () => emptyRules(), settled)).toEqual({ ok: false, error: 'SecurityError' });
        // The change wrote nothing.
        const same = mem();
        saveRules(same, { allow: ['file_read'], deny: [], sessionAllow: [] });
        expect((await updateRules(same, () => null, settled)).skipped).toBe(true);
        // The storage refused the write.
        const refused = mem();
        saveRules(refused, { allow: [], deny: [], sessionAllow: [] });
        refused.setItem = () => { throw new Error('QuotaExceededError'); };
        expect(await updateRules(refused, (r) => ({ ...r, allow: ['file_read'] }), settled))
            .toEqual({ ok: false, error: 'QuotaExceededError' });
        // The write landed but could not be read back.
        const gone = mem();
        saveRules(gone, { allow: [], deny: [], sessionAllow: [] });
        const rawGet = gone.getItem.bind(gone);
        let reads = 0;
        gone.getItem = (k) => {
            reads += 1;
            if (reads === 2) throw new Error('SecurityError: went away');
            return rawGet(k);
        };
        expect(await updateRules(gone, (r) => recordDecision(
            r, { toolName: 'file_delete', risk: 'mutating', remember: 'always' }), settled))
            .toEqual({ ok: false, error: 'SecurityError: went away', written: true });
        expect(calls).toBe(0);
    });

    it('what follows a change and fails is reported with the change on record, and the lock is let go (round 21)', async () => {
        const lock = sharedLock();
        setRulesLock(lock);
        const store = mem();
        saveRules(store, { allow: [], deny: [], sessionAllow: [] });
        const out = await updateRules(store, (r) => recordDecision(
            r, { toolName: 'file_delete', risk: 'mutating', remember: 'always' }), () => {
                throw new Error('QuotaExceededError');
            });
        expect(out).toEqual({ ok: false, error: 'QuotaExceededError', written: true });
        // The change itself is on record.
        expect(loadRules(store).allow).toEqual(['file_delete']);
        // And the next change still gets its turn.
        const next = await updateRules(store, (r) => recordDeny(
            r, { toolName: 'mcp:y', risk: 'mutating', remember: 'always' }));
        expect(next.ok).toBe(true);
        expect(lock.calls).toBe(2);
    });

    // issue #16, review round 22 (codex r21): what follows a change is handed
    // the table as it read back — the caller checks on it that the change
    // really is on record before it vouches for it — with this chat's session
    // grants as the change made them.
    it('what follows a change is handed the table as it read back, and the session grants of the change (round 22)', async () => {
        const store = mem();
        saveRules(store, { allow: ['mcp:fake'], deny: [], sessionAllow: [] });
        const handed = [];
        const out = await updateRules(store, (r) => ({ ...r, allow: [], sessionAllow: ['mcp:other'] }), (rules) => { handed.push(rules); });
        expect(out.ok).toBe(true);
        expect(handed.length).toBe(1);
        expect(handed[0]).toEqual(out.rules);
        // The stored part is what read back; the session grants are the change's.
        expect(handed[0].allow).toEqual([]);
        expect(handed[0].sessionAllow).toEqual(['mcp:other']);
        // A grant that read back still on record is seen there — the caller
        // refuses, and the answer says the change is on record all the same.
        const stubborn = mem();
        saveRules(stubborn, { allow: ['mcp:fake'], deny: [], sessionAllow: [] });
        stubborn.setItem = () => {};
        const refused = await updateRules(stubborn, (r) => ({ ...r, allow: [] }), (rules) => {
            if (rules.allow.includes('mcp:fake')) throw new Error('still on record');
        });
        expect(refused).toEqual({ ok: false, error: 'still on record', written: true });
        expect(loadRules(stubborn).allow).toEqual(['mcp:fake']);
    });
});

// issue #16, review round 21 (codex r20, P2): the withdrawal of a server's
// grants leaves a note in a key of its own — which withdrawal it last made,
// per server. Another page completing the same lost marker reads the note
// inside the lock and withdraws nothing again; a note that cannot be read
// makes nothing skip.
describe('the note of a withdrawal is kept apart from the table (round 21)', () => {
    const KEY = WITHDRAWN_KEY;
    function mem() {
        return { items: {}, getItem(k) { return this.items[k] || null; }, setItem(k, v) { this.items[k] = v; } };
    }

    it('one note per server, the latest one; other servers keep theirs', () => {
        const store = mem();
        expect(readWithdrawn(store)).toEqual({});
        noteWithdrawn(store, 'fake', '2@aaaaaaaa');
        expect(readWithdrawn(store)).toEqual({ fake: '2@aaaaaaaa' });
        noteWithdrawn(store, 'fake', '3@bbbbbbbb');
        noteWithdrawn(store, 'other', '1@cccccccc');
        expect(readWithdrawn(store)).toEqual({ fake: '3@bbbbbbbb', other: '1@cccccccc' });
        expect(Object.keys(store.items)).toEqual([KEY]);
    });

    it('a note that cannot be read is no note — nothing is skipped on a guess — and the next note replaces the junk', () => {
        const blind = mem();
        blind.getItem = () => { throw new Error('SecurityError'); };
        expect(readWithdrawn(blind)).toEqual({});
        expect(readWithdrawn(null)).toEqual({});
        expect(readWithdrawn(undefined)).toEqual({});
        for (const junk of ['{', 'null', '[]', '5', '"x"']) {
            const store = mem();
            store.items[KEY] = junk;
            expect(readWithdrawn(store)).toEqual({});
            noteWithdrawn(store, 'fake', '2@aaaaaaaa');
            expect(readWithdrawn(store)).toEqual({ fake: '2@aaaaaaaa' });
        }
    });

    it('only strings are taken for notes; the table of rules is not touched', () => {
        const store = mem();
        saveRules(store, { allow: ['mcp:fake'], deny: [], sessionAllow: [] });
        const table = store.items[PERM_RULES_KEY];
        store.items[KEY] = JSON.stringify({ fake: 5, other: null, third: '1@aaaaaaaa', fourth: { key: '1@b' } });
        expect(readWithdrawn(store)).toEqual({ third: '1@aaaaaaaa' });
        noteWithdrawn(store, 'fake', '2@bbbbbbbb');
        expect(readWithdrawn(store)).toEqual({ third: '1@aaaaaaaa', fake: '2@bbbbbbbb' });
        expect(store.items[PERM_RULES_KEY]).toBe(table);
    });

    it('a server named like a built-in property is a plain name: it is kept, and it reaches no prototype', () => {
        const store = mem();
        noteWithdrawn(store, '__proto__', '1@aaaaaaaa');
        noteWithdrawn(store, 'constructor', '2@bbbbbbbb');
        const out = readWithdrawn(store);
        expect(Object.getPrototypeOf(out)).toBe(null);
        expect(Object.keys(out).sort()).toEqual(['__proto__', 'constructor']);
        expect(out['__proto__']).toBe('1@aaaaaaaa');
        expect(out['constructor']).toBe('2@bbbbbbbb');
        // The same from a note found in storage, not only from the function
        // that writes one.
        const stored = mem();
        stored.items[KEY] = '{"__proto__":"1@aaaaaaaa"}';
        const read = readWithdrawn(stored);
        expect(Object.getPrototypeOf(read)).toBe(null);
        expect(Object.keys(read)).toEqual(['__proto__']);
        expect(read['__proto__']).toBe('1@aaaaaaaa');
        expect(({}).polluted).toBe(undefined);
    });
});

// issue #16, round 4 ①: a remembered grant for an MCP server was the plain
// name "mcp:<server>", and counted for whatever the server's tools were now.
// A grant is bound to the revision it was given for — the count of tool-set
// changes on record for the server, or the code digest of a plugin tool —
// and counts only while the binding names the revision of the call.
describe('a grant is bound to what it was given for (round 4 ①)', () => {
    const bound = () => ({ allow: ['mcp:fake'], deny: [], sessionAllow: [], grants: { 'mcp:fake': '2' } });
    const onFake = (rules, revision) => decide({
        toolName: 'mcp:fake', risk: 'mutating', rules, ctx: revision === undefined ? {} : { revision },
    });

    it('counts only while the revision of the call is the one it names', () => {
        expect(onFake(bound(), '2')).toBe('allow');
        expect(onFake(bound(), '2')).toBe('allow');
        expect(onFake(bound(), '3')).toBe('ask');
        // A grant on record with no binding was given before bindings were
        // kept: for all anyone knows it was for an earlier tool set.
        expect(onFake({ allow: ['mcp:fake'], deny: [], sessionAllow: [] }, '2')).toBe('ask');
    });

    it('a chat-scoped grant is bound the same way', () => {
        const rules = { allow: [], deny: [], sessionAllow: ['mcp:fake'], sessionGrants: { 'mcp:fake': '2' } };
        expect(onFake(rules, '2')).toBe('allow');
        expect(onFake(rules, '3')).toBe('ask');
        expect(onFake({ allow: [], deny: [], sessionAllow: ['mcp:fake'] }, '2')).toBe('ask');
    });

    it('a wildcard is the user\'s own blanket rule and counts as written', () => {
        const rules = { allow: ['plugin_x_*'], deny: [], sessionAllow: [], grants: {} };
        expect(decide({ toolName: 'plugin_x_get', risk: 'mutating', rules, ctx: { revision: '9' } })).toBe('allow');
    });

    it('with no revision to compare — nothing about the tool changes under its name — the grant counts as it always did', () => {
        expect(onFake(bound())).toBe('allow');
        expect(onFake({ allow: ['mcp:fake'], deny: [], sessionAllow: [] })).toBe('allow');
        // A deny is not weakened by any of this.
        expect(decide({ toolName: 'mcp:fake', risk: 'mutating', rules: { allow: ['mcp:fake'], deny: ['mcp:fake'], grants: { 'mcp:fake': '2' } }, ctx: { revision: '2' } })).toBe('deny');
    });

    it('a remembered answer carries the revision it was given for, each kind in its own map; a refusal drops the binding', () => {
        const next = recordDecision(emptyRules(), { toolName: 'mcp:fake', risk: 'mutating', remember: 'always', revision: 2 });
        expect(next).toEqual({ allow: ['mcp:fake'], deny: [], sessionAllow: [], grants: { 'mcp:fake': '2' } });
        // Given again under a later revision, it is the later one it is bound to.
        expect(recordDecision(next, { toolName: 'mcp:fake', risk: 'mutating', remember: 'always', revision: 5 }).grants)
            .toEqual({ 'mcp:fake': '5' });
        // Without a revision the grant is kept, unbound, and whatever binding
        // was there no longer speaks for it.
        expect(recordDecision(next, { toolName: 'mcp:fake', risk: 'mutating', remember: 'always' }).grants).toBeUndefined();
        // "Once" remembers nothing.
        expect(recordDecision(emptyRules(), { toolName: 'mcp:fake', risk: 'mutating', remember: 'once', revision: 2 })).toEqual(emptyRules());
        // A chat-scoped answer is bound in memory with the chat-scoped grant —
        // and leaves a stored "always" under the same name exactly as it was
        // (issue #16, round 4 ③: "this chat" must not make it "always" for
        // what it was not given for).
        const both = recordDecision(next, { toolName: 'mcp:fake', risk: 'mutating', remember: 'session', revision: 9 });
        expect(both).toEqual({
            allow: ['mcp:fake'], deny: [], sessionAllow: ['mcp:fake'], grants: { 'mcp:fake': '2' }, sessionGrants: { 'mcp:fake': '9' },
        });
        // Each counts for its own revision.
        expect(onFake(both, '2')).toBe('allow');
        expect(onFake(both, '9')).toBe('allow');
        expect(onFake(both, '4')).toBe('ask');
        // A chat-scoped tool "always" degrades to chat memory, binding included.
        const scoped = recordDecision(emptyRules(), { toolName: 'file_write', risk: 'mutating', remember: 'always', revision: 'r1' });
        expect(scoped).toEqual({ allow: [], deny: [], sessionAllow: ['file_write'], sessionGrants: { file_write: 'r1' } });

        const refused = recordDeny(both, { toolName: 'mcp:fake', remember: 'always' });
        expect(refused.grants).toBeUndefined();
        expect(refused.sessionGrants).toBeUndefined();
        expect(refused.deny).toEqual(['mcp:fake']);
        expect(refused.allow).toEqual([]);
        // Refused for this chat: the chat's grant and its binding go; the stored one stays.
        const forChat = recordDeny(both, { toolName: 'mcp:fake', remember: 'session' });
        expect(forChat.sessionAllow).toEqual([]);
        expect(forChat.sessionGrants).toBeUndefined();
        expect(forChat.grants).toEqual({ 'mcp:fake': '2' });
        // Refused just this once: nothing remembered changes.
        expect(recordDeny(both, { toolName: 'mcp:fake', remember: 'once' })).toEqual(both);
        // Other bindings stay.
        const two = { ...next, grants: { 'mcp:fake': '2', 'mcp:other': '4' } };
        expect(recordDeny(two, { toolName: 'mcp:fake', remember: 'always' }).grants).toEqual({ 'mcp:other': '4' });
    });

    it('only the bindings of persisted grants are stored, and they come back with them', () => {
        const storage = { items: {}, getItem(k) { return this.items[k] || null; }, setItem(k, v) { this.items[k] = v; } };
        saveRules(storage, {
            allow: ['mcp:fake', 'file_write'], deny: [], sessionAllow: ['mcp:other'],
            grants: { 'mcp:fake': '2', file_write: '7', 'mcp:other': '4' },
        });
        // file_write is chat-scoped and never persisted; neither is its binding.
        expect(JSON.parse(storage.items[PERM_RULES_KEY])).toEqual({ allow: ['mcp:fake'], deny: [], grants: { 'mcp:fake': '2' } });
        expect(loadRules(storage).grants).toEqual({ 'mcp:fake': '2' });
        // Nothing bound, no field.
        saveRules(storage, { allow: ['mcp:fake'], deny: [], sessionAllow: [] });
        expect(JSON.parse(storage.items[PERM_RULES_KEY])).toEqual({ allow: ['mcp:fake'], deny: [] });
        expect(loadRules(storage).grants).toBeUndefined();
        // Whatever else is in the map is dropped; only string-to-string counts.
        storage.items[PERM_RULES_KEY] = JSON.stringify({ allow: [], deny: [], grants: { a: 5, b: 'x', c: null, d: {} } });
        expect(loadRules(storage).grants).toEqual({ b: 'x' });
        storage.items[PERM_RULES_KEY] = JSON.stringify({ allow: [], deny: [], grants: { a: 5 } });
        expect(loadRules(storage).grants).toBeUndefined();
        storage.items[PERM_RULES_KEY] = JSON.stringify({ allow: [], deny: [], grants: ['x'] });
        expect(loadRules(storage).grants).toBeUndefined();
    });

    it('a change made through the one step hands back the bindings it made', async () => {
        const storage = { items: {}, getItem(k) { return this.items[k] || null; }, setItem(k, v) { this.items[k] = v; } };
        const out = await updateRules(storage, (stored) => recordDecision(
            { ...stored, sessionAllow: ['file_write'] },
            { toolName: 'mcp:fake', risk: 'mutating', remember: 'always', revision: 3 }));
        expect(out.ok).toBe(true);
        // The persisted binding read back, and the chat's own for its chat-scoped grant (given under revision 7 in this chat).
        expect(out.rules.allow).toEqual(['mcp:fake']);
        expect(out.rules.grants).toEqual({ 'mcp:fake': '3' });
        const again = await updateRules(storage, (stored) => recordDecision(
            { ...stored, sessionAllow: ['file_write'], sessionGrants: { file_write: '4' } },
            { toolName: 'file_write', risk: 'mutating', remember: 'session', revision: 7 }));
        expect(again.rules.sessionAllow).toEqual(['file_write']);
        // The chat's binding comes back out with its chat-scoped grant; the stored one is untouched.
        expect(again.rules.grants).toEqual({ 'mcp:fake': '3' });
        expect(again.rules.sessionGrants).toEqual({ file_write: '7' });
        expect(JSON.parse(storage.items[PERM_RULES_KEY])).toEqual({ allow: ['mcp:fake'], deny: [], grants: { 'mcp:fake': '3' } });
    });
});

// issue #16, review round 7 (codex r6, P1): a grant for a terminal session is
// bound to the target it was given for — the session on its device — like one
// for an MCP server is bound to its tool set. It used to count by name alone.
describe('a grant for a terminal session is bound to its target (round 7)', () => {
    const rules = {
        allow: ['terminal_write:s1'], deny: [], sessionAllow: ['terminal_key:s1'],
        grants: { 'terminal_write:s1': 'on-A' }, sessionGrants: { 'terminal_key:s1': 'on-A' },
    };
    const ask = (over) => decide({
        toolName: 'terminal_write:s1', risk: 'mutating', rules,
        ctx: { baseToolName: 'terminal_write', revision: 'on-A' }, ...over,
    });

    it('counts while its binding names the target of the call, stored or for the chat', () => {
        expect(ask({})).toBe('allow');
        expect(decide({
            toolName: 'terminal_key:s1', risk: 'mutating', rules,
            ctx: { baseToolName: 'terminal_key', revision: 'on-A' },
        })).toBe('allow');
    });

    it('does not count for another target — the same session on another device', () => {
        expect(ask({ ctx: { baseToolName: 'terminal_write', revision: 'on-B' } })).toBe('ask');
        expect(decide({
            toolName: 'terminal_key:s1', risk: 'mutating', rules,
            ctx: { baseToolName: 'terminal_key', revision: 'on-B' },
        })).toBe('ask');
    });

    it('one given before targets were tracked — no binding on record — does not count either', () => {
        expect(ask({ rules: { allow: ['terminal_write:s1'], deny: [], sessionAllow: [] } })).toBe('ask');
    });

    it('with no target given the names count as they always did, and a deny stands regardless', () => {
        expect(ask({ ctx: { baseToolName: 'terminal_write' } })).toBe('allow');
        expect(ask({ rules: { ...rules, deny: ['terminal_write:s1'] } })).toBe('deny');
    });
});
