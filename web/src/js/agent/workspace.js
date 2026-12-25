// omt agent — workspace context (P2): the agent_fs_* bridge, SKILL.md and
// AGENTS.md parsing (docs/contracts/agent-harness.md §5.2 / P2 scope).
//
// The workspace is the first read_write grant the user confirmed natively,
// falling back to the first read grant when no read_write grant exists;
// model-facing file tools are bound to that single root (rel paths only).
// Skills follow the .agents/skills standard: <workspace>/.agents/skills/
// <name>/SKILL.md with `--- name/description ---` frontmatter. Progressive
// disclosure: names + descriptions go into the system prompt (layer 1), the
// body is fetched on demand via the skill_read tool (layer 2).
//
// Assembled as its own IIFE — cross-module access goes through
// window.__omtAgentWorkspace (assigned by the Makefile).

const WORKSPACE_CACHE_MS = 30000;

// Parse `---\nkey: value\n---` frontmatter. Returns {name, description, body}
// or null when the document has no usable frontmatter.
export function parseSkillDoc(text) {
    const raw = String(text == null ? '' : text);
    const m = raw.match(/^---\r?\n([\s\S]*?)\r?\n---\r?\n?([\s\S]*)$/);
    if (!m) return null;
    const meta = {};
    for (const line of m[1].split(/\r?\n/)) {
        const kv = line.match(/^([A-Za-z0-9_-]+)\s*:\s*(.*)$/);
        if (kv) meta[kv[1].toLowerCase()] = kv[2].trim();
    }
    if (!meta.name || !meta.description) return null;
    return {
        name: String(meta.name).slice(0, 64),
        description: String(meta.description).slice(0, 500),
        body: m[2],
    };
}

function b64encode(text) {
    const bytes = new TextEncoder().encode(String(text == null ? '' : text));
    let bin = '';
    for (const b of bytes) bin += String.fromCharCode(b);
    return (typeof btoa !== 'undefined' ? btoa(bin) : Buffer.from(bytes).toString('base64'));
}

// Same encoding under the name tools.js uses (file_write payload).
// (Kept as a plain exported function: assemble strips only leading
// `export ` prefixes, so re-export syntax would break the bundle.)
export function encodeText(text) {
    return b64encode(text);
}

function b64decodeText(b64) {
    if (!b64) return '';
    const bin = (typeof atob !== 'undefined' ? atob(b64) : Buffer.from(b64, 'base64').toString('binary'));
    const bytes = new Uint8Array(bin.length);
    for (let i = 0; i < bin.length; i += 1) bytes[i] = bin.charCodeAt(i);
    return new TextDecoder().decode(bytes);
}

// Invoke agent_fs_read and return the raw base64 + byte size (used for binary/image reads).
export async function fsReadRaw(invoke, rootId, relPath, maxBytes) {
    const res = await invoke('agent_fs_read', {
        root_id: rootId,
        rel_path: String(relPath),
        max_bytes: maxBytes || 65536,
    });
    if (!res || res.error) throw new Error('agent_fs_read: ' + ((res && res.error) || 'no result'));
    return { data_b64: String(res.data_b64 || ''), size: Number(res.size) || 0 };
}

// Invoke agent_fs_read and decode; throws on native errors (invoke rejects
// or the response carries {error}).
export async function fsRead(invoke, rootId, relPath, maxBytes) {
    const raw = await fsReadRaw(invoke, rootId, relPath, maxBytes);
    return b64decodeText(raw.data_b64);
}

// List all confirmed native directory grants sorted stably by path.
export async function listGrants(invoke) {
    const res = await invoke('agent_fs_grant_list', {});
    const grants = Array.isArray(res) ? res : ((res && res.grants) || []);
    return grants
        .filter((g) => g && g.root_id && g.path)
        .map((g) => ({ root_id: String(g.root_id), path: String(g.path), mode: String(g.mode || 'read') }))
        .sort((a, b) => a.path.localeCompare(b.path));
}

export async function fsList(invoke, rootId, relPath) {
    const res = await invoke('agent_fs_list', {
        root_id: rootId,
        rel_path: String(relPath || ''),
    });
    if (!res || res.error) throw new Error('agent_fs_list: ' + ((res && res.error) || 'no result'));
    // Bare Vec<FsListEntry> from both shells (same as grant_list).
    return Array.isArray(res) ? res : (res.entries || []);
}

// Resolve the workspace: the lexicographically FIRST read_write grant path,
// or the first read grant when no read_write grant exists. This is a stable
// pick, unlike map order (m-4: re-granting must not silently move the
// workspace). Cached briefly on the given state object so tool calls and
// prompt assembly agree within a turn. A caller that may no longer be
// current when the answer comes passes a holder of its own instead and
// copies the answer over once it still is (agent_panel.js _agentLoadPlugins;
// issue #16, review round 9).
export async function resolveWorkspace(invoke, state) {
    const now = Date.now();
    if (state && state.workspace && state.workspaceResolvedAt
        && now - state.workspaceResolvedAt < WORKSPACE_CACHE_MS) {
        return state.workspace;
    }
    const res = await invoke('agent_fs_grant_list', {});
    // Both shells return a bare Vec<FsGrantInfo> (real-device catch: reading
    // res.grants saw undefined and every fs tool reported "no workspace").
    const grants = Array.isArray(res) ? res : ((res && res.grants) || []);
    const rwGrants = grants.filter((g) => g.mode === 'read_write')
        .sort((a, b) => String(a.path).localeCompare(String(b.path)));
    const selected = rwGrants[0] || grants.filter((g) => g.mode === 'read')
        .sort((a, b) => String(a.path).localeCompare(String(b.path)))[0] || null;
    const workspace = selected
        ? { root_id: selected.root_id, path: selected.path, mode: selected.mode }
        : null;
    if (state) {
        state.workspace = workspace;
        state.workspaceResolvedAt = now;
        // Every answer is one write of its own, numbered (issue #16, review
        // round 12): the time is for the cache's expiry only, and two answers
        // within one clock tick — a second confirmation of an empty root, say
        // — are not told apart by it. Whoever commits an older answer against
        // the cache compares this number, not object and time.
        state.workspaceResolvedSeq = (state.workspaceResolvedSeq || 0) + 1;
    }
    return workspace;
}

// Layer-1 context for the system prompt: AGENTS.md body (truncated) + skill
// name/description list. All reads are best-effort — a broken workspace must
// not break the chat, the tools simply report errors when used.
export async function loadWorkspaceContext(invoke) {
    const out = { workspace: null, agents_md: null, skills: [], plugins: [] };
    let workspace = null;
    try {
        workspace = await resolveWorkspace(invoke, null);
    } catch (e) {
        out.error = String((e && e.message) || e);
        return out;
    }
    out.workspace = workspace;
    if (!workspace) return out;
    try {
        out.agents_md = await fsRead(invoke, workspace.root_id, 'AGENTS.md', 16384);
    } catch (e) { /* no AGENTS.md — fine */ }
    try {
        const entries = await fsList(invoke, workspace.root_id, '.agents/skills');
        for (const entry of entries) {
            if (!entry.is_dir) continue;
            try {
                const text = await fsRead(invoke, workspace.root_id,
                    '.agents/skills/' + entry.name + '/SKILL.md', 2048);
                const doc = parseSkillDoc(text);
                if (doc) out.skills.push({ name: doc.name, description: doc.description });
            } catch (e) { /* unreadable skill — skip */ }
            if (out.skills.length >= 50) break;
        }
    } catch (e) { /* no skills dir — fine */ }
    try {
        out.plugins = await listPlugins(invoke, workspace.root_id);
    } catch (e) { /* no plugins dir — fine */ }
    return out;
}

// Discover workspace plugins (.agents/plugins/<name>/plugin.json + plugin.js).
// Returns [{name, description, dir}] — sources are read separately for the
// ones the user actually enabled (§10.3: install = user gesture).
export async function listPlugins(invoke, rootId) {
    const entries = await fsList(invoke, rootId, '.agents/plugins');
    const out = [];
    for (const entry of entries) {
        if (!entry.is_dir) continue;
        try {
            const meta = JSON.parse(await fsRead(invoke, rootId,
                '.agents/plugins/' + entry.name + '/plugin.json', 4096));
            if (meta && meta.name) {
                out.push({
                    name: String(meta.name).replace(/[^A-Za-z0-9_-]/g, '').slice(0, 32),
                    description: String(meta.description || '').slice(0, 300),
                    dir: entry.name,
                });
            }
        } catch (e) { /* unreadable manifest — skip */ }
        if (out.length >= 20) break;
    }
    return out;
}

export async function readPluginSource(invoke, rootId, dir) {
    return await fsRead(invoke, rootId, '.agents/plugins/' + dir + '/plugin.js', 1024 * 1024);
}
