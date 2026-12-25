// omt agent — permission engine (omta policy layer).
//
// deny > ask > allow over tool-name rules; risk classes provide defaults;
// remembered grants live in localStorage — NOT IndexedDB — because the JS
// sandbox worker (P3) can reach IndexedDB but not localStorage
// (docs/contracts/agent-harness.md §9, adversarial-review finding).

export const RISK_READONLY = 'readonly';
export const RISK_MUTATING = 'mutating';
export const RISK_DANGEROUS = 'dangerous';

export const PERM_RULES_KEY = 'omt_agent_perm_rules';
// yolo mode (§8.0): user-opted run mode skipping all asks. Stored in
// localStorage next to the rules — same worker-unreachable property.
export const YOLO_KEY = 'omt_agent_yolo';
// remember scopes for ask decisions
export const REMEMBER_ONCE = 'once';
export const REMEMBER_SESSION = 'session';
export const REMEMBER_ALWAYS = 'always';

// Tools whose remembered grant never outlives the agent chat that received it
// (issue #16 W8-02). The contract lists both as "ask (session-level memory)"
// only (docs/contracts/agent-harness.md §8.2): session_create hands the agent
// a terminal it can type into without further asks (decide(): terminal_write →
// agent-created session is allow), and file_write rewrites the workspace —
// including AGENTS.md and the plugin/skill files that feed the next chat. So
// one "always allow" must not pre-approve them for later chats. The dialog
// offers no "always" for these either: agent_panel.js _agentPermIsChatScoped
// asks the engine through the exported decide() instead of a second list.
const CHAT_SCOPED_GRANTS = new Set(['session_create', 'acp_session_create', 'file_write']);

function isChatScopedGrant(toolName) {
    return CHAT_SCOPED_GRANTS.has(toolName);
}

// Permission name of one MCP server (issue #16 W8-10). The old name was
// "mcp_<server>_*", matched by prefix — and "_" is a legal server-name
// character (omtn_agent.rs valid_key: a-z A-Z 0-9 - _), so allowing server
// "github" (mcp_github_*) also allowed server "github_" (mcp_github__*). The
// new name is exact and uses a separator outside that alphabet; anything else
// is percent-encoded, so a "*" can never turn into a wildcard. core.js has
// the identical function (the two modules cannot import each other) —
// agent_core.test.js pins them to the same output.
export const MCP_PERM_PREFIX = 'mcp:';

export function mcpPermName(server) {
    return MCP_PERM_PREFIX + String(server)
        .replace(/[^A-Za-z0-9_-]/g, (c) => '%' + c.charCodeAt(0).toString(16).toUpperCase());
}

// Stored "mcp_<server>_*" → "mcp:<server>"; anything else is left alone.
// Wildcards such as "mcp_*" are NOT migrated: they are not produced by the
// dialog and simply stop matching the new names.
function migrateMcpPermName(pattern) {
    if (typeof pattern !== 'string') return pattern;
    const m = /^mcp_([A-Za-z0-9_-]+)_\*$/.exec(pattern);
    return m ? mcpPermName(m[1]) : pattern;
}

// rules shape: { allow: [pattern...], deny: [pattern...], sessionAllow: [pattern...] }
// sessionAllow is per agent-session and never persisted.
//
// grants is the binding of remembered grants to what they were given for
// (issue #16, round 4 ①/③): { <name>: <revision> } for the exact names in
// allow whose subject can change under that name — an MCP server's tool set,
// a plugin's code. It is stored in the same JSON as allow, so a grant and its
// binding are written together. sessionGrants is the same for the names in
// sessionAllow and lives in memory with them (the harness carries it between
// re-reads). Both are absent while empty. One map per kind: a "this chat"
// answer must not re-bind a stored "always" to what it was not given for.
function emptyRules() {
    return { allow: [], deny: [], sessionAllow: [] };
}

// Only string names bound to string revisions count; anything else in the
// stored map is dropped.
function cleanGrants(source) {
    if (!source || typeof source !== 'object' || Array.isArray(source)) return undefined;
    const out = {};
    for (const name of Object.keys(source)) {
        if (typeof source[name] === 'string') out[name] = source[name];
    }
    return Object.keys(out).length ? out : undefined;
}

function storedRules(parsed) {
    const rules = {
        // Drop legacy "always allow <chat-scoped tool>" entries written by
        // older builds (decide() ignores them anyway); the next saveRules
        // persists the cleaned list. Wildcards stay — they still govern
        // other tools.
        allow: (Array.isArray(parsed.allow) ? parsed.allow : [])
            .map(migrateMcpPermName)
            .filter((p) => !isChatScopedGrant(p)),
        // A stored "mcp_github_*" could also stand for server "github_";
        // after the rewrite it names "github" only — the cross-server
        // grant (and deny) is gone, which is the point.
        deny: (Array.isArray(parsed.deny) ? parsed.deny : []).map(migrateMcpPermName),
        sessionAllow: [],
    };
    const grants = cleanGrants(parsed.grants);
    if (grants) rules.grants = grants;
    return rules;
}

// The stored table as it reads, or the reason it does not. A decision or a
// write must not take "could not read" for "no rules" (issue #16, round 4
// ②): the denies in the table would be forgotten, and the next write would
// store the emptiness in their place. loadRules is the tolerant front for
// callers that cannot act on a failure.
export function readRules(storage) {
    try {
        const raw = storage && storage.getItem(PERM_RULES_KEY);
        if (!raw) return { ok: true, rules: emptyRules() };
        const parsed = JSON.parse(raw);
        if (!parsed || typeof parsed !== 'object') {
            return { ok: false, error: 'the stored permission rules are not an object' };
        }
        return { ok: true, rules: storedRules(parsed) };
    } catch (e) {
        return { ok: false, error: String((e && e.message) || e) };
    }
}

export function loadRules(storage) {
    const read = readRules(storage);
    return read.ok ? read.rules : emptyRules();
}

// The table of one origin is shared by every chat and tab, so a change to it
// is a read-modify-write: read, change, write the whole table back. Two
// pages doing that at once lose one of the changes — a deny remembered here
// came back as part of the table another page had read before it, and a
// grant withdrawn there was written back by a page that still held it
// (issue #16, round 4 ②). So every change runs as ONE step no other page can
// come between: where the browser has Web Locks, under a lock that is one
// queue per origin across pages. updateRules is the only way the engine
// changes the stored table. Without locks (an old WebView, the test runtime)
// the step runs at once, as it used to.
const RULES_LOCK_NAME = 'omt-agent-perm-rules';
let rulesLock;   // undefined: the browser's own; null: none; an object: that one

export function setRulesLock(locks) {
    rulesLock = locks;
}

function ruleLock() {
    if (rulesLock !== undefined) return rulesLock;
    const nav = typeof navigator !== 'undefined' ? navigator : null;
    return nav && nav.locks && typeof nav.locks.request === 'function' ? nav.locks : null;
}

export function withRulesLock(step) {
    const lock = ruleLock();
    if (!lock) {
        try {
            return Promise.resolve(step());
        } catch (e) {
            return Promise.reject(e);
        }
    }
    // The callback handed to the lock never throws and never returns a
    // rejected promise — the step's outcome travels out as a value and is
    // raised after the lock. One runtime keeps the lock when its callback
    // throws, and every later change then waits forever.
    let outcome;
    return Promise.resolve(lock.request(RULES_LOCK_NAME, { mode: 'exclusive' }, () => {
        try {
            outcome = { value: step() };
        } catch (e) {
            outcome = { error: e };
        }
        return outcome;
    })).then(() => {
        if (outcome.error) throw outcome.error;
        return outcome.value;
    });
}

// One change to the shared table: inside the lock the stored table is read,
// handed to `mutate`, and the result written back and read again. `mutate`
// returns the next rules — its allow and deny replace the stored ones, its
// other fields (a chat's sessionAllow) are handed back to the caller — or
// null to leave the table as it is. Answers { ok, rules }, or { ok: true,
// skipped: true, rules } when nothing was written — `rules` is then the
// stored table as it reads, for its stored part (issue #16, review round 7:
// taken for a whole rule set it wiped a chat's own session grants) — or
// { ok: false, error } when the table could not be read (nothing is written
// then) or the write failed; a write that landed but could not be read back
// answers { ok: false, error, written: true } — it may be on record.
//
// `settled`, when given, runs inside the step once the change has landed and
// read back, and never otherwise (issue #16, review round 21): what goes
// with the change and must not vouch for it before it is on record — a note
// of which debt a withdrawal was for (readWithdrawn). It is handed the table
// as it reads back, so that it can vouch for the change itself and not only
// for the write (review round 22: a withdrawal whose grant was still on
// record used to leave the note). Throwing from it answers like a change
// that did not land, `written: true` all the same: the caller takes the
// withdrawal as not done and asks again.
export function updateRules(storage, mutate, settled = null) {
    const step = () => {
        const read = readRules(storage);
        if (!read.ok) return read;
        const next = mutate(read.rules);
        if (!next) return { ok: true, skipped: true, rules: read.rules };
        saveRules(storage, next);
        const back = readRules(storage);
        if (!back.ok) return { ok: false, error: back.error, written: true };
        // The stored part is what was read back; the rest — a chat's
        // sessionAllow, and the bindings that go with its session grants —
        // is what the change made of it.
        const rules = {
            ...back.rules,
            allow: back.rules.allow,
            deny: back.rules.deny,
            sessionAllow: next.sessionAllow || [],
        };
        if (next.grants) rules.grants = next.grants;
        if (next.sessionGrants) rules.sessionGrants = next.sessionGrants;
        if (settled) {
            try {
                settled(rules);
            } catch (e) {
                return { ok: false, error: String((e && e.message) || e), written: true };
            }
        }
        return { ok: true, rules };
    };
    let out;
    try {
        out = withRulesLock(step);
    } catch (e) {
        out = Promise.reject(e);
    }
    return Promise.resolve(out).catch((e) => ({ ok: false, error: String((e && e.message) || e) }));
}

export function saveRules(storage, rules) {
    // A chat-scoped grant never reaches storage, even when a caller hands in
    // rules that still carry one (review of issue #16 W8-02): loading and
    // deciding would ignore it, so persisting it can only mislead.
    const allow = (rules.allow || []).filter((p) => !isChatScopedGrant(p));
    const persist = { allow, deny: rules.deny || [] };
    // The bindings of the grants that are persisted. A chat's session grants
    // keep theirs in memory (sessionGrants; the harness carries them between
    // re-reads).
    const grants = {};
    for (const name of allow) {
        const revision = rules.grants && rules.grants[name];
        if (typeof revision === 'string') grants[name] = revision;
    }
    if (Object.keys(grants).length) persist.grants = grants;
    storage && storage.setItem(PERM_RULES_KEY, JSON.stringify(persist));
}

// Withdrawals that took effect, by server: the debt each was for (issue
// #16, review round 21). The MCP client (mcp.js _withdrawGrants) hands the
// layer the identity of the debt it withdraws for — the name the debt goes
// by (mcp.js debtKeyOf): its own, made as the debt is formed, where it has
// one; the publication for a marker from before the names — and the layer,
// under the rules lock and once its change has landed, notes it here. A
// second page completing that very debt — two pages stood for a marker the
// record then lost — finds the note and withdraws nothing: each page used to
// withdraw, and the second took the grants the user had given since the
// first. Kept apart from the rules table: its shape is the permission
// engine's, and a note is no rule.
//
// One note per server, the latest: an older debt's note is of no use once a
// later one was withdrawn. A note answers for one debt only, by its name
// (issue #16, review round 22): a record rebuilt from nothing counts again
// from 1, and the note of an old debt used to be the publication a new one
// went by — it answered for the new one, and the withdrawal of a first
// sighting that had failed was never made. A debt formed now has a name no
// older note carries. The notes have no lifetime of their own: they are
// replaced, per server, by the next withdrawal, and never expire — a chat
// reading one judges by it only whether a withdrawal took effect since a
// grant it is asked about was given (core.js _pruneSessionGrants).
export const WITHDRAWN_KEY = 'omt_agent_mcp_withdrawn';

// The notes as they read: { <server>: <debt key> }, an object without
// inherited members (a server may be named "__proto__").
export function readWithdrawn(storage) {
    const out = Object.create(null);
    try {
        const raw = storage && storage.getItem(WITHDRAWN_KEY);
        const parsed = raw ? JSON.parse(raw) : {};
        if (parsed && typeof parsed === 'object' && !Array.isArray(parsed)) {
            for (const name of Object.keys(parsed)) {
                if (typeof parsed[name] === 'string') out[name] = parsed[name];
            }
        }
    } catch (e) {
        // Not readable: no note is known — nothing is skipped on a guess.
    }
    return out;
}

// Notes the debt `key` (the debt's name as mcp.js debtKeyOf writes it) whose
// withdrawal for `server` took effect. A store that cannot be read is
// written over: what was in it could not have been trusted. Throws when it
// cannot be written.
export function noteWithdrawn(storage, server, key) {
    const notes = readWithdrawn(storage);
    notes[String(server)] = String(key);
    storage.setItem(WITHDRAWN_KEY, JSON.stringify(notes));
}

export function loadYolo(storage) {
    try {
        return storage && storage.getItem(YOLO_KEY) === '1';
    } catch (e) {
        return false;
    }
}

export function saveYolo(storage, enabled) {
    try {
        storage && storage.setItem(YOLO_KEY, enabled ? '1' : '0');
    } catch (e) { /* storage unavailable — mode stays session-local */ }
}

// Pattern: exact tool name, or "prefix*" (e.g. "plugin_review_*"). Everything
// else is rejected so a corrupted rules file can't widen permissions. MCP
// servers are stored as exact names (mcp:<server>), never as prefixes.
export function matchesPattern(pattern, toolName) {
    if (typeof pattern !== 'string' || !pattern) return false;
    if (pattern === toolName) return true;
    if (pattern.endsWith('*')) return toolName.startsWith(pattern.slice(0, -1));
    return false;
}

function matchesAny(patterns, toolName) {
    return (patterns || []).some((p) => matchesPattern(p, toolName));
}

// A deny written by hand under the old naming, "mcp_<prefix>*" (any trailing
// wildcard was legal), denied every server whose flattened tool name
// "mcp_<server>_<tool>" began with that prefix. Stored as it is — loadRules
// rewrites only the dialog's "mcp_<server>_*" — it would match neither the
// exact names nor the base tool name after the upgrade, and a per-server
// allow would then win where the user had denied (issue #16 W8-10, P3
// review ②). So a deny of this shape keeps its reach over server names:
// "mcp_git*" denies mcp:github and mcp:gitlab, "mcp_*" every server; a prefix
// ending in "_" also covers the server named by what precedes it, as it used
// to. Denies only — a remembered grant never widens this way.
function matchesLegacyMcpDeny(pattern, toolName) {
    if (typeof toolName !== 'string' || toolName.indexOf(MCP_PERM_PREFIX) !== 0) return false;
    const m = /^mcp_([A-Za-z0-9_-]*)\*$/.exec(typeof pattern === 'string' ? pattern : '');
    if (!m) return false;
    const server = toolName.slice(MCP_PERM_PREFIX.length);
    return server.indexOf(m[1]) === 0 || (server + '_').indexOf(m[1]) === 0;
}

function deniedBy(patterns, toolName) {
    return (patterns || []).some((p) => matchesPattern(p, toolName) || matchesLegacyMcpDeny(p, toolName));
}

// Pure decision: 'allow' | 'ask' | 'deny'.
// deny beats ask beats allow; risk class gives the default when no rule hits;
// ctx.agentCreatedSession lets terminal_write/key/session_close target the
// agent's own sessions without asking (its sandbox is its own sessions).
// yolo (§8.0): user-opted mode turning every ask into allow — deny rules and
// native sensitive-confirm gestures (outside this layer) are NOT affected.
const SESSION_TARGET_TOOLS = new Set([
    'terminal_write',
    'terminal_key',
    'terminal_exec',
    'acp_session_prompt',
    'acp_session_control',
]);

export function decide({ toolName, risk, rules, ctx = {}, defaults = null, yolo = false }) {
    const baseToolName = ctx.baseToolName || toolName;
    if (deniedBy(rules.deny, toolName) || matchesAny(rules.deny, baseToolName)) return 'deny';
    // Old wildcard grants must not skip newly classified dangerous actions.
    // Terminal writes remembered by the UI are exact target grants, not a
    // wildcard authority to type into every terminal on every device.
    const targetScoped = baseToolName !== toolName && SESSION_TARGET_TOOLS.has(baseToolName);
    // A chat-scoped grant never consults persisted entries — neither exact
    // nor wildcard ones (a stored "*" or "session_*" must not pre-approve it).
    const persisted = isChatScopedGrant(baseToolName) ? [] : (rules.allow || []);
    // What a remembered grant is worth for this call (issue #16, round 4
    // ①/③). With a revision given — the tool set of the MCP server it acts
    // on, the code of the plugin behind it, the target of a terminal session
    // (round 7) — an exact grant counts only
    // while its binding names that revision: what the user approved is then
    // still what would run. One on record with no binding was given before
    // this was tracked, and does not count. A wildcard is the user's own
    // blanket rule and counts as written.
    const revision = ctx.revision;
    const bound = revision !== undefined && revision !== null;
    const givenFor = (grants, pattern) => !bound || pattern.endsWith('*') || grants[pattern] === String(revision);
    // A terminal grant is bound to the target it was given for like any other
    // (issue #16, review round 7): it used to count by name alone, so an
    // "always" for a session followed it onto another device.
    const allowed = targetScoped
        ? ((rules.allow || []).includes(toolName) && givenFor(rules.grants || {}, toolName))
            || ((rules.sessionAllow || []).includes(toolName) && givenFor(rules.sessionGrants || {}, toolName))
        : persisted.some((p) => matchesPattern(p, toolName) && givenFor(rules.grants || {}, p))
            || (rules.sessionAllow || []).some((p) => matchesPattern(p, toolName) && givenFor(rules.sessionGrants || {}, p));
    if (risk !== RISK_DANGEROUS && allowed) return 'allow';
    if (yolo) return 'allow';
    const d = defaults || defaultDecisions();
    if (SESSION_TARGET_TOOLS.has(baseToolName) || baseToolName === 'session_close') {
        if (ctx.agentCreatedSession === true) return 'allow';
        return 'ask';
    }
    if (Object.prototype.hasOwnProperty.call(d, baseToolName)) return d[baseToolName];
    if (risk === RISK_READONLY) return 'allow';
    if (risk === RISK_DANGEROUS) return 'deny';
    return 'ask';
}

// Tool-name → default decision for built-ins (docs/contracts/agent-harness.md
// §8.2). Kept explicit so the matrix is auditable in one place.
export function defaultDecisions() {
    return {
        session_list: 'allow',
        device_list: 'allow',
        scope_request: 'allow',
        watch_subscribe: 'allow',
        watch_list: 'allow',
        watch_unsubscribe: 'allow',
        session_create: 'ask',
        session_close: 'ask',
        terminal_read: 'allow',
        terminal_write: 'ask',
        terminal_key: 'ask',
        terminal_exec: 'ask',
        terminal_wait: 'allow',
        acp_session_create: 'ask',
        acp_session_read: 'allow',
        acp_session_prompt: 'ask',
        acp_session_control: 'ask',
        omt_diagnose: 'allow',
        omt_console_logs: 'allow',
        omt_network_probe: 'allow',
        plan_update: 'allow',
        ask_user: 'allow',
        goal_complete: 'allow',
        session_compact: 'allow',
        file_read: 'allow',
        file_list: 'allow',
        file_glob: 'allow',
        file_write: 'ask',
        file_delete: 'ask',
        skill_read: 'allow',
        js_run: 'ask',
    };
}

// Record an ask outcome. dangerous tools never get always/session memory.
// `revision` is what the grant is given for (see the top of this file); left
// out, the grant is remembered unbound.
export function recordDecision(rules, { toolName, risk, remember, revision }) {
    const next = {
        allow: (rules.allow || []).slice(),
        deny: (rules.deny || []).slice(),
        sessionAllow: (rules.sessionAllow || []).slice(),
    };
    if (rules.grants) next.grants = { ...rules.grants };
    if (rules.sessionGrants) next.sessionGrants = { ...rules.sessionGrants };
    if (!remember || remember === REMEMBER_ONCE) return next;
    if (risk === RISK_DANGEROUS) return next; // no memory in any form
    // "always" on a chat-scoped grant degrades to chat memory: a caller that
    // still asks for REMEMBER_ALWAYS can never persist it.
    const persist = remember === REMEMBER_ALWAYS && !isChatScopedGrant(toolName);
    const bucket = persist ? next.allow : next.sessionAllow;
    if (!bucket.includes(toolName)) bucket.push(toolName);
    // Remembered for what it is now (issue #16, round 4 ①/③), in the map
    // that goes with the kind of grant. Given again with nothing to bind to,
    // an earlier binding no longer speaks for it.
    const key = persist ? 'grants' : 'sessionGrants';
    if (revision !== undefined && revision !== null) {
        next[key] = { ...(next[key] || {}), [toolName]: String(revision) };
    } else if (next[key] && Object.prototype.hasOwnProperty.call(next[key], toolName)) {
        delete next[key][toolName];
        if (!Object.keys(next[key]).length) delete next[key];
    }
    return next;
}

export function recordDeny(rules, { toolName, remember }) {
    const next = {
        allow: (rules.allow || []).slice(),
        deny: (rules.deny || []).slice(),
        sessionAllow: (rules.sessionAllow || []).slice(),
    };
    if (rules.grants) next.grants = { ...rules.grants };
    if (rules.sessionGrants) next.sessionGrants = { ...rules.sessionGrants };
    if (remember === REMEMBER_ALWAYS) {
        if (!next.deny.includes(toolName)) next.deny.push(toolName);
        next.allow = next.allow.filter((p) => p !== toolName);
    } else if (remember === REMEMBER_SESSION) {
        next.sessionAllow = next.sessionAllow.filter((p) => p !== toolName);
    }
    // The bindings of the grants that are gone go with them. A refusal "this
    // once" takes nothing away from what is remembered.
    const keys = remember === REMEMBER_ALWAYS ? ['grants', 'sessionGrants']
        : (remember === REMEMBER_SESSION ? ['sessionGrants'] : []);
    for (const key of keys) {
        if (next[key] && Object.prototype.hasOwnProperty.call(next[key], toolName)) {
            delete next[key][toolName];
            if (!Object.keys(next[key]).length) delete next[key];
        }
    }
    return next;
}
