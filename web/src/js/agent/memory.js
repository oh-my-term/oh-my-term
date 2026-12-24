// omt agent — long-term memory: short notes that outlive a chat.
//
// The notes belong to the user. One is recalled only after the user wrote it
// or approved that very text; anything else a model wanted to keep waits as
// `proposed` and reaches no prompt. Nothing is extracted from chats on its
// own: what a terminal or a file said must not become an instruction of a
// later chat without a person reading it.
//
// Storage: localStorage `omt_agent_memory`, changed under a Web Lock, never
// part of a backup file. Limits refuse a new note; none is dropped to make
// room.
//
// Assembled as its own IIFE — window.__omtAgentMemory (see the Makefile).

export const MEMORY_KEY = 'omt_agent_memory';
export const MEMORY_OFF_KEY = 'omt_agent_memory_off';
export const MEMORY_LIMITS = { text: 500, entries: 200, proposed: 50, bytes: 48 * 1024, recall: 6000 };

const SCOPE_RE = /^(global|device:[^\s]{1,200}|workspace:[^\s]{1,200})$/;

// Text that looks like a credential. A note is sent to the provider with
// every message and sits in plain storage: the wrong place for one.
const SECRET_PATTERNS = [
    /-----BEGIN [A-Z ]*PRIVATE KEY/,
    /\b(?:sk|pk|rk|ghp|gho|ghs|ghu|glpat|xox[abprs])[-_][A-Za-z0-9_-]{12,}/,
    /\bgithub_pat_[A-Za-z0-9_]{12,}/,
    /\bAKIA[0-9A-Z]{12,}/,
    /\bAIza[0-9A-Za-z_-]{20,}/,
    /\beyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\./,
    /(?:password|passwd|secret|token|api[-_ ]?key|密码|口令|密钥)\s*(?:is\b|[:=：]|是|为)\s*\S{4,}/i,
    /:\/\/[^\s/:@]+:[^\s/@]+@/,
];

function looksSecret(text) {
    if (SECRET_PATTERNS.some((re) => re.test(text))) return true;
    // A long run mixing cases and digits is a token far more often than a
    // word. Hashes in hex (commit ids) stay allowed.
    return (text.match(/[A-Za-z0-9+/_=-]{32,}/g) || []).some((run) => /[a-z]/.test(run) && /[A-Z]/.test(run) && /\d/.test(run)
        && !/[/_-]/.test(run));
}

function fail(code, message) {
    const error = new Error(message);
    error.code = code;
    return error;
}

// One paragraph of plain text, or an error saying why not.
export function cleanMemoryText(raw) {
    const text = String(raw == null ? '' : raw).replace(/\s+/g, ' ').trim();
    if (!text) throw fail('empty', 'the note is empty');
    if (text.length > MEMORY_LIMITS.text) {
        throw fail('too_long', 'a note holds at most ' + MEMORY_LIMITS.text + ' characters');
    }
    // eslint-disable-next-line no-control-regex
    if (/[\u0000-\u001f\u007f-\u009f\u200b-\u200f\u202a-\u202e\u2060-\u206f\ufeff]/.test(text)) {
        throw fail('control_chars', 'the note contains invisible or control characters');
    }
    if (/<\s*\\?\/?\s*(?:memory_notes|workspace_file|tool_output|session_summary|attached_file)/i.test(text)) {
        throw fail('markup', 'the note contains harness markup');
    }
    if (looksSecret(text)) {
        throw fail('secret', 'the note looks like it contains a credential; notes are stored in plain text and sent to the model provider');
    }
    return text;
}

function normalizeEntry(raw) {
    if (!raw || typeof raw !== 'object' || typeof raw.id !== 'string' || typeof raw.text !== 'string') return null;
    if (!SCOPE_RE.test(raw.scope)) return null;
    let text;
    try { text = cleanMemoryText(raw.text); } catch (e) { return null; }
    return {
        id: raw.id.slice(0, 64),
        scope: raw.scope,
        text,
        // Only the exact word makes a note one that is recalled.
        status: raw.status === 'active' ? 'active' : 'proposed',
        source: raw.source === 'user' ? 'user' : 'chat',
        chat_id: typeof raw.chat_id === 'string' ? raw.chat_id.slice(0, 80) : null,
        created_at: Number(raw.created_at) || 0,
        updated_at: Number(raw.updated_at) || 0,
        pinned: raw.pinned === true,
    };
}

// Throws when storage holds something that cannot be read: treating that as
// "no notes" would let the next save erase them.
export function loadMemory(storage) {
    const raw = storage.getItem(MEMORY_KEY);
    if (!raw) return [];
    let doc;
    try { doc = JSON.parse(raw); } catch (e) { doc = null; }
    if (!doc || !Array.isArray(doc.entries)) throw fail('unreadable', 'the stored notes could not be read');
    return doc.entries.map(normalizeEntry).filter(Boolean);
}

export function memoryEnabled(storage) {
    try { return storage.getItem(MEMORY_OFF_KEY) !== '1'; } catch (e) { return false; }
}

// Read, change, write as one step across pages. `change(entries)` edits the
// list in place and returns the caller's result.
async function commit(storage, change) {
    const step = () => {
        const entries = loadMemory(storage);
        const result = change(entries);
        const raw = JSON.stringify({ version: 1, entries });
        if (new TextEncoder().encode(raw).length > MEMORY_LIMITS.bytes) {
            throw fail('full', 'the notes are full; delete some first');
        }
        storage.setItem(MEMORY_KEY, raw);
        return result;
    };
    const locks = typeof navigator !== 'undefined' && navigator.locks;
    if (!locks || typeof locks.request !== 'function') return step();
    return await locks.request('omt-agent-memory', { mode: 'exclusive' }, async () => step());
}

export async function addMemory(storage, { text, scope = 'global', status = 'proposed', source = 'chat', chatId = null }) {
    const clean = cleanMemoryText(text);
    if (!SCOPE_RE.test(scope)) throw fail('scope', 'unknown note scope');
    const now = Date.now();
    return await commit(storage, (entries) => {
        const same = entries.find((e) => e.scope === scope && e.text.toLowerCase() === clean.toLowerCase());
        if (same) {
            // Approved now, whatever it was before; never the other way.
            if (status === 'active' && same.status !== 'active') {
                same.status = 'active';
                same.updated_at = now;
            }
            return same;
        }
        if (entries.length >= MEMORY_LIMITS.entries) throw fail('full', 'the notes are full; delete some first');
        if (status !== 'active' && entries.filter((e) => e.status !== 'active').length >= MEMORY_LIMITS.proposed) {
            throw fail('full', 'too many suggested notes are waiting for the user to review them');
        }
        const entry = normalizeEntry({
            id: 'm' + now.toString(36) + Math.random().toString(36).slice(2, 8),
            scope, text: clean, status, source, chat_id: chatId, created_at: now, updated_at: now,
        });
        entries.push(entry);
        return entry;
    });
}

// What the user changes in Settings: text, pinned, status.
export async function updateMemory(storage, id, patch) {
    const text = patch.text === undefined ? null : cleanMemoryText(patch.text);
    return await commit(storage, (entries) => {
        const entry = entries.find((e) => e.id === id);
        if (!entry) throw fail('missing', 'no such note');
        if (text !== null) entry.text = text;
        if (patch.pinned !== undefined) entry.pinned = patch.pinned === true;
        if (patch.status === 'active') entry.status = 'active';
        entry.updated_at = Date.now();
        return entry;
    });
}

export async function removeMemory(storage, id) {
    return await commit(storage, (entries) => {
        const at = entries.findIndex((e) => e.id === id);
        if (at < 0) throw fail('missing', 'no such note');
        return entries.splice(at, 1)[0];
    });
}

// Which notes a chat sees: general ones, those of its workspace, and those
// of devices it may use. `deviceIds: null` means every device.
export function memoryInScope(entry, { deviceIds = [], workspaceId = null } = {}) {
    if (entry.scope === 'global') return true;
    if (entry.scope.startsWith('device:')) return deviceIds === null || deviceIds.includes(entry.scope.slice(7));
    return !!workspaceId && entry.scope === 'workspace:' + workspaceId;
}

export function memoryScopeFor({ scope, sessions = [], workspace = null } = {}) {
    const workspaceId = (workspace && workspace.root_id) || null;
    if (!scope || scope.mode !== 'scoped') return { deviceIds: null, workspaceId };
    const deviceIds = new Set(scope.deviceIds || []);
    for (const s of sessions) {
        if (s && s.device_id && (scope.sessionIds || []).includes(s.id)) deviceIds.add(s.device_id);
    }
    return { deviceIds: [...deviceIds], workspaceId };
}

// The lines for the system prompt: pinned first, then the latest, whole
// notes only, and how many did not fit.
export function recallMemory(entries, where, limit = MEMORY_LIMITS.recall) {
    const active = entries.filter((e) => e.status === 'active' && memoryInScope(e, where))
        .sort((a, b) => (Number(b.pinned) - Number(a.pinned)) || (b.updated_at - a.updated_at));
    const lines = [];
    let size = 0;
    for (const e of active) {
        const date = e.updated_at ? new Date(e.updated_at).toISOString().slice(0, 10) : 'undated';
        const line = '- [' + e.id + '] (' + e.scope + ', ' + date + ') ' + e.text;
        if (size + line.length + 1 > limit) continue;
        size += line.length + 1;
        lines.push(line);
    }
    return { text: lines.join('\n'), count: lines.length, omitted: active.length - lines.length };
}

export function searchMemory(entries, where, query, limit = 20) {
    const words = String(query || '').toLowerCase().split(/\s+/).filter(Boolean).slice(0, 12);
    return entries.filter((e) => e.status === 'active' && memoryInScope(e, where))
        .map((e) => ({ e, hits: words.filter((w) => (e.text + ' ' + e.scope).toLowerCase().includes(w)).length }))
        .filter((r) => !words.length || r.hits > 0)
        .sort((a, b) => b.hits - a.hits || b.e.updated_at - a.e.updated_at)
        .slice(0, limit)
        .map(({ e }) => ({ id: e.id, scope: e.scope, text: e.text, updated_at: new Date(e.updated_at).toISOString() }));
}
