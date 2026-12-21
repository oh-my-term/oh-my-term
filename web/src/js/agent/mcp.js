// omt agent — MCP client (P4, omta-side protocol logic).
//
// stdio MCP over the omtn agent_mcp_* mechanism (docs/contracts/
// agent-harness.md §5.3/§6): the native side owns process spawn/exit and
// line framing; this module speaks JSON-RPC over those pipes.
//
// Model-facing surface: two generic tools (mcp_list_tools / mcp_call) rather
// than dynamically registered mcp_<server>_<tool> entries — a deliberate
// simplification (recorded as a design deviation): the model lists a
// server's tools with schemas, then calls by name. Permission rules use one
// exact per-server name, "mcp:<server>" (core.js mcpPermName).
//
// Rug-pull guard (§6): each server's tools/list result is fingerprinted
// (sha256 over name+description+inputSchema); a changed fingerprint downgrades
// the server's remembered permissions and tells the user to re-confirm. The
// withdrawal is completed before the new fingerprint is published, and one
// that could not be written stays owed until it is (issue #16, round 3 ①).
//
// Assembled as its own IIFE — window.__omtAgentMcp (Makefile).

export const MCP_PROTO_VERSION = '2024-11-05';
const REQUEST_TIMEOUT_MS = 30000;
const CALL_TIMEOUT_MS = 120000;
const FINGERPRINT_KEY = 'omt_agent_mcp_fingerprints';
// A server streaming an endless line would grow the receive buffer forever
// (native side emits per 1 MiB) — past this the instance is discarded.
const MAX_BUFFER_BYTES = 8 * 1024 * 1024;

function b64decodeText(b64) {
    if (!b64) return '';
    const bin = (typeof atob !== 'undefined' ? atob(b64) : Buffer.from(b64, 'base64').toString('binary'));
    const bytes = new Uint8Array(bin.length);
    for (let i = 0; i < bin.length; i += 1) bytes[i] = bin.charCodeAt(i);
    return new TextDecoder().decode(bytes);
}

export function mcpFingerprintKey() { return FINGERPRINT_KEY; }

// A call the client refuses is not run at all. The error carries its code
// (issue #16, review round 5): the harness passes it on with the result to
// the panel, which shows the refusal in the page language by the code. An
// error a server reports carries none — it is the server's text, not ours.
function refusal(message, code) {
    return Object.assign(new Error(message), { code });
}

// A table entry is the fingerprint whose grants are in effect, or — while the
// withdrawal of the previous tool set's grants still owes — { print, revoked:
// false }. A string from an older build means: grants in effect, nothing owed.
export function fingerprintPending(entry) {
    return !!(entry && typeof entry === 'object' && entry.revoked === false);
}

export function fingerprintOf(entry) {
    return entry && typeof entry === 'object' ? String(entry.print || '') : String(entry || '');
}

// How many times the server's tool set changed on record (issue #16, round 4
// ①): 1 from the first sighting, one more per change; a string from an older
// build counts as 0. With the fingerprint it is the revision a remembered
// grant for this server is bound to (publicationId, perm.js grants): a grant
// counts only while the binding names the current count and the current tool
// set, so one given for an earlier tool set — or in another page that has
// not noticed the change — does not carry over. A count is a whole number
// above zero, as the table is written (issue #16, review round 9: it used
// to be whatever Number() made of the field).
export function epochOf(entry) {
    if (!entry || typeof entry !== 'object') return 0;
    const epoch = entry.epoch;
    return typeof epoch === 'number' && Number.isInteger(epoch) && epoch > 0 ? epoch : 0;
}

// What a fingerprint looks like: base64 text, as fingerprintTools writes it.
const PRINT_SHAPE = /^[A-Za-z0-9+/]+={0,2}$/;

function validPrint(value) {
    return typeof value === 'string' && PRINT_SHAPE.test(value);
}

// A count as the table is written: a whole number above zero.
function validEpoch(value) {
    return typeof value === 'number' && Number.isInteger(value) && value > 0;
}

// A table entry, as one of the three shapes the table is written in (issue
// #16, review round 9) — or null: not a record of a tool set.
//   '<print>'                              a string from an older build: grants in effect, nothing owed;
//   { print, epoch }                       settled, with the count it was published under;
//   { print, revoked: false, epoch?, id? } still owed, with the count it changed from when there is one, and the name of the debt when it has one.
// Anything else is left out: no fingerprint, a count that is no count, a
// `revoked` that is not exactly false, an object with the fingerprint alone.
// Only the fingerprint used to be checked; the rest of a damaged entry — a
// `revoked` of another value, a count that read as any number — passed as a
// published tool set.
function parseEntry(entry) {
    if (typeof entry === 'string') return validPrint(entry) ? entry : null;
    if (!entry || typeof entry !== 'object' || Array.isArray(entry)) return null;
    if (!validPrint(entry.print)) return null;
    if (entry.epoch !== undefined && !validEpoch(entry.epoch)) return null;
    if (entry.id !== undefined && !validDebtId(entry.id)) {
        // A marker still owed whose name is not a name (issue #16, review
        // round 23): what is certain of it stays — owed, for this tool set —
        // under a name of its own that no note answers for. It used to be
        // left out whole, as never seen: the panel did not report it, and a
        // clean instance passed as published. Anything else with a stray
        // name is not a shape the table is written in.
        return entry.revoked === false
            ? { print: entry.print, revoked: false, ...(entry.epoch === undefined ? {} : { epoch: entry.epoch }), id: damagedDebtId(entry.id) }
            : null;
    }
    if (entry.revoked === false) return entry;
    return entry.revoked === undefined && validEpoch(entry.epoch) ? entry : null;
}

// The name a marker with a damaged name goes by: made of what it says, the
// same for every reading of it — and of no shape a note is written in
// (debtKeyOf, core.js resetServerPermissions), so a note never answers for
// it. Written back as it is when the marker stays owed.
const DAMAGED_DEBT_ID = 'damaged:';

function damagedDebtId(value) {
    const raw = typeof value === 'string' ? value : JSON.stringify(value);
    return raw.startsWith(DAMAGED_DEBT_ID) ? raw : DAMAGED_DEBT_ID + raw;
}

// The name a marker is written with: its own where that is a name, the
// damaged one kept as it is; none where it goes by its publication (a marker
// from before the names, debtKeyOf).
function writtenDebtId(key) {
    return validDebtId(key) || (typeof key === 'string' && key.startsWith(DAMAGED_DEBT_ID)) ? key : undefined;
}

// The identity of a publication — its tool set and the count it was
// published under — and what a remembered grant for the server is bound to
// (issue #16, review round 7). The count alone did not do: a table rebuilt
// from nothing counts a server's changes again from 1, and a grant another
// page's chat still held for "1" — given for another tool set — counted for
// whatever tool set was recorded as 1 now. With the tool set in the binding a
// grant counts only for the tool set it was given for.
export function publicationId(entry) {
    return epochOf(entry) + '@' + fingerprintOf(entry);
}

// The identity of a debt — a withdrawal still owed (issue #16, review round
// 22): a name of its own, made when the debt is formed and carried by its
// marker on record and by the instance that owes it, until it is completed.
// It used to be the publication the marker goes with (publicationId), which
// a table rebuilt from nothing gives out again: the note of an old debt then
// answered for a new one, and the withdrawal of a first sighting that had
// failed was never made. Markers written before this carry no name — their
// identity is the publication, as it was.
const DEBT_ID_SHAPE = /^[0-9a-f]{32}$/;

function validDebtId(value) {
    return typeof value === 'string' && DEBT_ID_SHAPE.test(value);
}

let debtSeq = 0;

function freshDebtId() {
    const webCrypto = typeof globalThis !== 'undefined' ? globalThis.crypto : null;
    if (webCrypto && typeof webCrypto.getRandomValues === 'function') {
        const bytes = new Uint8Array(16);
        webCrypto.getRandomValues(bytes);
        return Array.from(bytes, (b) => b.toString(16).padStart(2, '0')).join('');
    }
    // Without Web Crypto: the clock, a counter and Math.random — not secret,
    // only never the same twice in one page.
    debtSeq += 1;
    const mixed = Date.now().toString(16).padStart(12, '0') + debtSeq.toString(16).padStart(8, '0')
        + Math.random().toString(16).slice(2, 12).padStart(10, '0') + '00';
    return mixed.slice(0, 32);
}

// The name of the debt a marker on record stands for, where it has one.
function debtIdOf(entry) {
    return entry && typeof entry === 'object' && typeof entry.id === 'string' ? entry.id : null;
}

// The name a debt is known by to the layer that withdraws for it (the
// receipts of core.js resetServerPermissions): its own where it has one, the
// publication where it is one from before (a marker an older build wrote). A
// damaged name is no name (issue #16, review round 24): two debts whose names
// were damaged to the same thing cannot be told apart, and a receipt for one
// then answered for the other — it is handed to the layer under a name of its
// own, made here, that no receipt answers for. The withdrawal is made all the
// same, and so noted; only the skipping of a second one is lost.
function debtKeyOf(debt) {
    const id = debt && debt.id;
    if (validDebtId(id)) return id;
    if (typeof id === 'string') return freshDebtId();
    return publicationId(debt);
}

// The settled entry of a tool set seen for the n-th time. Entries from before
// the count was kept settle to the shape they came in.
function settledEntry(print, epoch) {
    return epoch > 0 ? { print, epoch } : print;
}

// The table as it reads, or the reason it does not. "Cannot be read" is not
// "never seen" (issue #16, review round 5): with no reliable record nothing
// says what a server's tool set is, so no grant for it counts, and a server
// met with the table unreadable is treated as changed — what is granted for
// it is withdrawn before its tool set goes on record. loadFingerprints is
// the tolerant front for callers that only want a look.
//
// Only what the table holds itself, and only in one of the shapes it is
// written in (issue #16, review round 7; round 9 made the shapes explicit,
// parseEntry): a string from an older build (grants in effect, nothing owed),
// a settled entry, or one still owed. A server named like an inherited
// member ("constructor") used to read that member off an empty table and
// answer revision "0"; a damaged entry counted as a published tool set. What
// is not a record of a tool set is left out, and the table has no members of
// its own beyond its entries.
export function readFingerprints(storage) {
    const none = Object.create(null);
    try {
        // Only a storage with no such item is "never seen" (issue #16,
        // review round 10): an item that is there is read, whatever it holds.
        // An empty string used to pass for "no table" — a first use — so the
        // server was started and listed, and the item overwritten, where a
        // table that cannot be read is refused and left as it is.
        const raw = storage ? storage.getItem(FINGERPRINT_KEY) : null;
        const parsed = raw === null || raw === undefined ? {} : JSON.parse(raw);
        if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) {
            return { ok: false, error: 'the stored MCP fingerprints are not an object', prints: none };
        }
        const prints = Object.create(null);
        for (const name of Object.keys(parsed)) {
            const entry = parseEntry(parsed[name]);
            if (entry !== null) prints[name] = entry;
        }
        return { ok: true, prints };
    } catch (e) {
        return { ok: false, error: String((e && e.message) || e), prints: none };
    }
}

export function loadFingerprints(storage) {
    return readFingerprints(storage).prints;
}

// The entry a table holds for a server — only its own (a copy of the table is
// an ordinary object, with the members every object inherits).
function entryOf(prints, server) {
    return Object.prototype.hasOwnProperty.call(prints, server) ? prints[server] : undefined;
}

// Answers whether the table is on record as written: a write storage refuses
// is not "best effort" (issue #16, review round 5) — what was not written
// was not published, and no grant is remembered against it.
export function saveFingerprints(storage, prints) {
    try {
        storage && storage.setItem(FINGERPRINT_KEY, JSON.stringify(prints || {}));
        return true;
    } catch (e) {
        return false;
    }
}

// An entry that is settled — nothing owed — and names exactly `print`.
function settledFor(entry, print) {
    return !!entry && !fingerprintPending(entry) && fingerprintOf(entry) === print;
}

function sameEntry(a, b) {
    return !!a && !!b && fingerprintOf(a) === fingerprintOf(b)
        && epochOf(a) === epochOf(b) && fingerprintPending(a) === fingerprintPending(b)
        // Two markers of one tool set at one count are one debt only under
        // one name (issue #16, review round 22).
        && debtIdOf(a) === debtIdOf(b);
}

// Whether the record shows the same thing to two readings of it: the entry
// as it was, or nothing at all both times. A debt an instance owes is known
// to continue by it (McpManager _refreshTools) — the record as the listing
// that formed it left it.
function sameStand(a, b) {
    if (!a || !b) return !a && !b;
    return sameEntry(a, b);
}

// Whether the record as a listing reads it (`entry`) is one of the stands
// the instance's debt is known to stand on (`stands`, the instance's
// evidenceOf): its own marker, or the entry that marker was written over.
// Nothing known is nothing it is known to stand on.
function standsOn(entry, stands) {
    return !!stands && stands.some((one) => sameStand(entry, one));
}

// Whether a marker — a tool set at a count, owed — still stands against the
// record as it reads (`entry`; nothing where the record shows none). It ends
// when the record shows that very tool set settled at that count or a later
// one — its own completion, wherever — or a later publication of the server,
// which withdrew everything before it. A record of the same tool set from
// before the count does not end it, settled or owed: that is not this marker
// (issue #16, review round 18: an older settled record come back used to
// clear a debt still owed). Nor does a record of another tool set from before
// the count — the tool set the server ran when the marker was formed.
function markerStands(marker, entry) {
    if (!entry) return true;
    // A count not yet known — the instance's own debt for a listing that
    // could not write its marker (0 and its own; see how the listing ends,
    // McpManager _refreshTools) — cannot be placed against a record: only the
    // record showing this very tool set settled says it ended. Another tool
    // set's entry, settled or owed, may be from before the debt was formed,
    // and does not end it (issue #16, review round 21: a historical entry
    // used to clear it for good). A marker taken over from the record that
    // reads 0 is one from before the counts, not a count not yet known: it
    // ends as any marker of the record does, by a later publication (review
    // round 22 — it used to be kept over a later, settled entry).
    if (marker.epoch === 0 && marker.own) return fingerprintOf(entry) !== marker.print || fingerprintPending(entry);
    if (fingerprintOf(entry) !== marker.print) return epochOf(entry) <= marker.epoch;
    return fingerprintPending(entry) || epochOf(entry) < marker.epoch;
}

// Whether an entry read back after a write speaks of the marker that write
// formed — `print` at `epoch`: that very marker, or the same tool set settled
// at that count or a later one (its completion by another page meanwhile). An
// older record of the tool set, or another tool set's entry, does not: it
// says nothing of whether this debt stands or ended (issue #16, review round
// 18).
function readsOfMarker(entry, print, epoch) {
    return !!entry && fingerprintOf(entry) === print && epochOf(entry) >= epoch;
}

// The count a debt of unknown count (0: a listing that could not write its
// marker) is settled under, by the entry on record as it reads then (McpManager
// _debtOf): one past that entry where it is another tool set's, a first
// sighting where there is none. The same tool set on record never comes
// here — owed, the record names that debt first; settled, the debt ended.
function countPast(entry, print) {
    return entry && fingerprintOf(entry) !== print ? epochOf(entry) + 1 : 1;
}

// The name the withdrawal of a listing of `print` goes by (issue #16, review
// rounds 22 and 23): where the record shows this very tool set owed already,
// the name that marker goes by — its own where it has one, its publication
// where it is one from before the names, the damaged one where that is what
// it has. One debt is asked for, written and completed under one name,
// whichever path meets it: a listing, a start, a completion. A listing used
// to go by a new name where the others went by the old one: a marker from
// before the names, already withdrawn for, was asked for again by a refresh.
// Any other sighting — a first one, a table that lost the entry, another tool
// set's marker — is a new debt, and gets a name of its own, that no note of
// an old debt answers for.
function debtNameOf(entry, print) {
    // The marker's own name as it stands — the damaged one included: here it
    // is an identity to match on (markerIsDebt), not one handed to the layer
    // (debtKeyOf).
    return fingerprintPending(entry) && fingerprintOf(entry) === print
        ? (debtIdOf(entry) || publicationId(entry)) : freshDebtId();
}

// Whether what is on record for a tool set is no other debt's — nothing
// owed there, or owed for the debt named `name`, the one a listing withdraws
// for: a marker from before the names (it goes by its publication, and says
// nothing of another debt), or one under that very name. One under another
// name is another debt, formed under the same tool set and count (issue #16,
// review round 23: a table rebuilt from nothing while a listing waited for
// its withdrawal): not this listing's to settle.
function markerIsDebt(entry, name) {
    if (!fingerprintPending(entry)) return true;
    return !(typeof entry.id === 'string' && (validDebtId(entry.id) || entry.id.startsWith(DAMAGED_DEBT_ID)))
        || entry.id === name;
}

// Whether two readings name the same withdrawal still owed (McpManager
// _debtOf). A debt read off a table that could not be read names nothing in
// particular: it is the same debt only while the table still cannot be read
// — once the table reads, that is another debt, with an identity of its own,
// and a completion that began unreadable starts over for it (_settleDebt;
// issue #16, review round 9). Two debts that read in full are the same when
// they name the same tool set at the same count, on the same record (issue
// #16, review round 7).
function sameDebt(a, b) {
    if (!a || !b) return false;
    if (a.kind !== b.kind) return false;
    // Under one name (issue #16, review round 22): a debt is not the same one
    // under another name, whatever tool set and count it reads.
    if ((a.id || null) !== (b.id || null)) return false;
    if (a.kind !== 'instance') return a.print === b.print && a.epoch === b.epoch;
    return a.print === b.print && a.epoch === b.epoch
        && (a.entry ? sameEntry(a.entry, b.entry) : !b.entry);
}

// What a call — or a listing — on a server gets while the withdrawal of its
// earlier grants is still owed (callTool, ensureServer): the client's own
// refusal, by its code (issue #16, round 4 ①; review round 7 for the listing).
//
// Two situations, two sentences (issue #16, review round 10). A debt known
// before anything is started: nothing runs on it. And one a listing found
// only after it had started the server (`started`; ensureServer, after
// _refreshTools): by then the process is up, initialized, and was asked for
// its tools — no tool was called and the listing returns nothing. "Nothing
// runs on it" said of that too, and the user was told of a process this very
// request had started that nothing had been done on it. The retry is the
// next request in both: nothing is tried again by itself.
//
// `changed` (issue #16, review round 11): whether a change of the tool set
// is known — only then does the sentence say so. A server seen for the first
// time withdraws what may be left of its grants all the same (on record
// there is nothing a grant still stored could have been given for), and
// owes like any other when that fails; but no tool set is known to have
// changed there, and the sentence used to say of it, as of any other, that
// the tools had changed.
function owedRefusal(serverName, started = false, changed = false) {
    const owed = 'MCP server ' + serverName + (changed ? ' changed its tools; its' : "'s")
        + ' remembered grants are not withdrawn yet';
    return refusal(started
        ? owed + '. The server was started and its tools listed for this request, but no tool was called on it'
            + ' and the listing returns nothing — it is tried again on the next request'
        : owed + ', so nothing runs on it — it is tried again on the next request',
        'mcp_revocation_pending');
}

// What a call — or a listing — on a server gets while the table that would
// tell whether it owes cannot be read (issue #16, review round 9): a refusal
// of its own. The table says nothing about a change — the user is not told
// of tools that changed — and nothing runs on the server until it reads.
// `started` as in owedRefusal (issue #16, review round 10).
function unreadableRefusal(serverName, started = false) {
    return refusal(started
        ? 'MCP server ' + serverName + "'s record of tool sets cannot be read."
            + ' The server was started and its tools listed for this request, but no tool was called on it'
            + ' and the listing returns nothing — it is tried again on the next request'
        : 'MCP server ' + serverName + "'s record of tool sets cannot be read, so nothing runs on it"
            + ' — it is tried again on the next request',
        'mcp_fingerprints_unreadable');
}

// What a call — or a listing — on a server gets while a listing of its
// instance is under way and nothing is owed (issue #16, review round 21):
// nothing runs on the instance until that listing has said what its tools
// are and put them on record — what it runs may no longer be the tool set on
// record. While something is owed, the refusal is owedRefusal's. Said the
// same of a first listing and of a later one: a call arriving while the
// server is being asked for its tools the first time is the common case.
function relistingRefusal(serverName) {
    return refusal('MCP server ' + serverName + ' is having its tools listed right now, so nothing runs on it'
        + ' — it is tried again on the next request', 'mcp_relisting');
}

// What a listing of an instance gets that a later listing of it has overtaken
// (issue #16, review round 23; _refreshTools): it acted on nothing, and says
// nothing of the instance. Only the refresh in the background meets it, and
// keeps it to itself.
function supersededRefusal(serverName) {
    return refusal('MCP server ' + serverName + ' is having its tools listed again — this listing was overtaken',
        'mcp_listing_superseded');
}

// Every change to the shared fingerprint table — publishing a tool set,
// clearing a debt — is one step: read, change, write, read back. The table
// is shared by every tab of the page, and a step that read the whole table,
// waited (a withdrawal comes before the write) and wrote it all back let two
// pages lose each other's entries, or give two different tool sets the same
// count (issue #16, review round 5). Steps run one at a time in this page,
// and where the browser has Web Locks — as for the rules table, perm.js —
// one at a time across pages. The step may await.
const PRINTS_LOCK_NAME = 'omt-agent-mcp-fingerprints';

export async function fingerprintTools(tools) {
    // Sorted for order-insensitive comparison; only the fields that define
    // what the model sees (metadata is untrusted, so it IS the fingerprint).
    const canonical = (tools || [])
        .map((t) => ({ name: t.name, description: t.description || '', inputSchema: t.inputSchema || t.input_schema || {} }))
        .sort((a, b) => (a.name < b.name ? -1 : a.name > b.name ? 1 : 0));
    const bytes = new TextEncoder().encode(JSON.stringify(canonical));
    const digest = await crypto.subtle.digest('SHA-256', bytes);
    let bin = '';
    for (const b of new Uint8Array(digest)) bin += String.fromCharCode(b);
    return (typeof btoa !== 'undefined' ? btoa(bin) : Buffer.from(bin, 'binary').toString('base64'));
}

// Line-frame a raw byte stream: returns the complete JSON-RPC lines found in
// this chunk plus keeps the partial tail buffered (pure function — the state
// lives in the caller's buffer).
export function feedLineBuffer(buffer, text) {
    let buf = buffer + text;
    const lines = [];
    for (;;) {
        const idx = buf.indexOf('\n');
        if (idx < 0) break;
        const line = buf.slice(0, idx).replace(/\r$/, '');
        buf = buf.slice(idx + 1);
        if (line.trim()) lines.push(line);
    }
    return { lines, rest: buf };
}

export class McpManager {
    // deps: { invoke(cmd,args), listen(name,cb)->unlisten, storage,
    //         onFingerprintChanged(server) } — the last one carries the
    //         rug-pull signal to the permission layer (grant withdrawal) and
    //         answers true once the grants are gone; anything else leaves the
    //         withdrawal owed (see _refreshTools).
    constructor({ invoke, listen, storage, onFingerprintChanged }) {
        this.invoke = invoke;
        this.listen = listen;
        this.storage = storage || null;
        this.onFingerprintChanged = onFingerprintChanged || null;
        this.instances = new Map(); // instance_id -> {server, pending:Map, buffer, tools, unlisten[], exit}
        this.spawning = new Map(); // server -> in-flight ensureServer promise (M-2: no double spawn)
        this.handover = new Map(); // server -> what an instance that left the table still owed (see _handOver)
        this.instanceSeq = 0;      // instances of the page, in the order they came up (_handOver)
        this.nextId = 1;
        this.steps = Promise.resolve(); // the queue of this page's table steps (see _inStep)
    }

    async listRegistry() {
        const res = await this.invoke('agent_mcp_registry_list', {});
        // Bare Vec<McpServerEntry> from the desktop shell (same unwrap rule
        // as the fs bridges — real-device lesson).
        return Array.isArray(res) ? res : ((res && res.servers) || []);
    }

    async addRegistryEntry(entry) {
        const res = await this.invoke('agent_mcp_registry_add', entry); // native confirm
        return res;
    }

    async removeRegistryEntry(name) {
        return await this.invoke('agent_mcp_registry_remove', { name });
    }

    // Spawn (if needed) + initialize + tools/list. Serialized per server so
    // concurrent calls never double-spawn and never observe a half-initialized
    // instance (M-2). Returns
    // {server, tools:[{name, description, input_schema}], fingerprint_changed,
    //  publication}.
    //
    // While a withdrawal for the server is still owed — on the record another
    // page wrote, or by the instance — nothing is listed, exactly as nothing
    // is called (callTool): the server's tools were not what they are now
    // when its grants were given, and listing them started a process and
    // answered with them all the same (issue #16, review round 7). The
    // instance stays for the retry.
    async ensureServer(serverName) {
        // The instance of this page is chosen again after every wait (issue
        // #16, review round 23): one closed from elsewhere while this listing
        // waited for a completion, and replaced by one that is up and listed
        // by then, used to be looked for by its old object — not found, and
        // a second process of the server started beside the replacement.
        for (;;) {
            const existing = [...this.instances.values()].find((i) => i.server === serverName);
            if (!existing || !existing.tools) break;
            // A listing of the instance is under way (issue #16, review
            // rounds 19, 21 and 23): nothing is listed from it until that
            // listing has ended — what it runs is that listing's to say, and
            // nothing is completed beside it either (the listing withdraws
            // for its own change). Refused as owed where something is, and as
            // a listing under way where nothing is: it used to be closed here
            // when the debt of its listing before was settled meanwhile by
            // another page — nothing owed any more, and what it ran not on
            // record — and the closed instance's listing went on to write
            // its marker. One found unverified with a listing under way — a
            // later change was announced, and is being asked for — is refused
            // the same way, not closed: the listing in question is what
            // vouches for the instance again, or is the last of it.
            const inFlightRefusal = () => (this._owedAside(serverName, existing)
                ? this._owedRefusal(serverName, existing) : relistingRefusal(serverName));
            if (existing.listing) throw inFlightRefusal();
            if (existing.unverified) {
                // Its last listing ended without a word on the tools (issue
                // #16, review round 22): nothing it had is vouched for. It
                // is closed, and a fresh one started below.
                this._drop(existing);
                break;
            }
            // A withdrawal that is still owed — by the record in storage or
            // by this instance — is completed here if it can be (issue #16,
            // round 4); one another page completed meanwhile is not collected
            // again (round 5, see _settleDebt).
            const settled = await this._settleDebt(existing.server, existing);
            // And judged again after the wait (issue #16, review round 22):
            // a listing of the instance may have begun meanwhile — it used to
            // hand out the cached tools, or close the instance, over one —
            // and the instance may have been closed from elsewhere: replaced,
            // the replacement is judged from the top; gone, a fresh one is
            // started below.
            const current = [...this.instances.values()].find((i) => i.server === serverName);
            if (current && current !== existing) continue;
            if (current) {
                if (current.listing) throw inFlightRefusal();
                if (settled) this._noDebt(current);
                if (this._owedFor(serverName, current)) throw this._owedRefusal(serverName, current);
                if (this._isPublished(current)) {
                    // This listing found the tool set on record, settled — or
                    // just completed the withdrawal that kept it owed.
                    current.publication = this._settledPublicationOf(current);
                    return this._serverInfo(current);
                }
                // Another page saw the server change its tools (issue #16,
                // round 4 ①): what this instance runs is no longer the tool
                // set on record. It is closed, and a fresh one started below.
                this._drop(current);
            }
            break;
        }
        // No instance of this page to answer: one start in flight per server
        // name covers all of it — the debt on the record the pages share is
        // paid first, or the server refused (issue #16, review round 9),
        // then the process is started. A listing used to start the process,
        // initialize it and ask for its tools, and only then find the debt —
        // where a call found it at once (callTool). A change nobody could
        // know before the server is up is found by the listing itself
        // (_refreshTools), and refused there.
        //
        // The payment is inside the promise (issue #16, review round 10): it
        // used to come before the look for a start in flight. A second
        // listing that waited for it — the layer writes under a lock every
        // page shares — came back with the instance it had noted before,
        // none, while the first had started one meanwhile and gone off the
        // "in flight" record: a second process of the same server.
        const inFlight = this.spawning.get(serverName);
        if (inFlight) return await inFlight;
        const leftover = [...this.instances.values()].find((i) => i.server === serverName);
        const p = (async () => {
            try {
                if (!(await this._settleDebt(serverName))) throw this._owedRefusal(serverName);
                if (leftover) {
                    // A half-initialized or failed leftover — the exit/timeout
                    // paths clean these, so treat it as "not running": retry
                    // the spawn.
                    this._cleanup(leftover);
                }
                const inst = await this._spawn(serverName);
                // Found by this listing, after it started the server: said so.
                if (this._owedFor(serverName, inst)) throw this._owedRefusal(serverName, inst, true);
                return this._serverInfo(inst);
            } finally {
                this.spawning.delete(serverName);
            }
        })();
        this.spawning.set(serverName, p);
        return await p;
    }

    // The publication a call on the instance can vouch for — what a grant
    // the harness remembers after that call is bound to (core.js
    // _rememberAfterCall): the one the instance's listing confirmed
    // (_refreshTools, or a later ensureServer that found it settled on
    // record), read against the record as it is now. Null when the instance
    // owes a withdrawal, when its listing confirmed nothing (a write that
    // did not land or did not read back the same; no tool set on record), or
    // when the record has moved on since — another publication, or a table
    // that cannot be read (issue #16, review round 7).
    _publicationOf(inst) {
        return this._stillPublished(inst, inst.publication);
    }

    // Whether the publication `confirmed` — fixed with a request as it went
    // out — is still on record for the instance as the answer comes back
    // (issue #16, review round 9): the instance owes nothing, and the record
    // holds exactly that publication, settled. What the instance has been
    // moved on to since (a tools/list_changed refresh while the request was
    // out) is not looked at: the call did not run on that.
    _stillPublished(inst, confirmed) {
        const record = this._observeMarker(inst);
        // Nor while a listing of the instance is under way (issue #16, review
        // round 21): what the instance runs is being asked for again; the
        // publication this call went out with may be over. Nor after one that
        // ended without a word on the tools (round 22, unverified).
        if (!confirmed || inst.revocationPending || inst.listing || inst.unverified) return null;
        if (!record.ok || !record.entry || fingerprintPending(record.entry)) return null;
        return publicationId(record.entry) === publicationId(confirmed) ? confirmed : null;
    }

    // The publication of an instance that owes nothing and whose tool set is
    // on record, settled — as a listing of it reads it now.
    _settledPublicationOf(inst) {
        const record = this._observeMarker(inst);
        return !inst.revocationPending && record.ok && settledFor(record.entry, inst.print)
            ? { print: inst.print, epoch: epochOf(record.entry) } : null;
    }

    // The marker the instance stands for, against the record as it reads
    // (issue #16, review round 19): one the record shows settled — or moved
    // on from — is no longer owed from the reading that says so, wherever
    // the record is read for a decision on the instance. A marker seen
    // settled on a call used to stay with the instance all the same, and to
    // be completed again once the record was lost — a second withdrawal,
    // of grants the user may have given since. And one the record shows
    // owed now is taken over in the same reading (issue #16, review round
    // 21: a later marker read while the old one ended was dropped — the
    // record lost, nothing remembered it). Answers the record.
    // Not while a listing of the instance is under way: what it owes is that
    // listing's to say when it ends, and a debt of the listing before ending
    // meanwhile must not make the instance out as owing nothing in the
    // meantime (issue #16, review round 21 — the refusal that keeps a listing
    // under way used to hang on whether anything was owed).
    _observeMarker(inst) {
        const record = this._recordOf(inst.server);
        if (record.ok && !inst.listing) this._observe(inst, record.entry);
        return record;
    }

    // What one reading of the record says of the instance's marker, written
    // back to the instance: a marker owed on record is stood for from here
    // on (the record may lose it); the instance's own marker, settled or
    // moved on from, is owed no longer.
    _observe(inst, entry) {
        if (fingerprintPending(entry)) {
            this._standFor(inst, fingerprintOf(entry), epochOf(entry), debtIdOf(entry));
        } else if (inst.owed && !markerStands(inst.owed, entry)) {
            this._noDebt(inst);
        }
    }

    // Whether a withdrawal is owed for `server` as far as can be said
    // without touching the instance — for while a listing of it is under
    // way (callTool, ensureServer, settlePendingRevocations; issue #16,
    // review round 21): a marker owed on record, a table that does not
    // read, or the instance's own mark from the moment its listing began.
    // _debtOf and _observeMarker judge the instance by the record as they
    // read it, and write what they conclude back to it; that is the
    // listing's to do.
    _owedAside(server, inst) {
        const record = this._recordOf(server);
        if (!record.ok || fingerprintPending(record.entry)) return true;
        return inst.revocationPending === true;
    }

    _serverInfo(inst) {
        return {
            server: inst.server,
            tools: inst.tools.map((t) => ({
                name: t.name,
                description: t.description || '',
                input_schema: t.inputSchema || t.input_schema || { type: 'object', properties: {} },
            })),
            fingerprint_changed: !!inst.fingerprintChanged,
            // The tool set this listing confirmed (see _publicationOf).
            publication: this._publicationOf(inst),
        };
    }

    async _spawn(serverName) {
        const instanceId = 'mcp-' + serverName + '-' + Math.random().toString(36).slice(2, 8);
        const unlisten = [];
        const inst = {
            id: instanceId,
            server: serverName,
            pending: new Map(),
            buffer: '',
            tools: null,
            fingerprintChanged: false,
            // The tool set changed and the withdrawal of its grants still owes:
            // nothing runs on this instance until it is completed.
            revocationPending: false,
            // The count on record at the listing that formed the debt the
            // instance owes, where that listing found another fingerprint
            // than the server's own — the evidence a refusal speaks of a
            // change from (see _debtOf). Null until one is seen.
            changedFrom: null,
            // The record as the debt the instance owes stands on it: the
            // entries it is known to stand on — its own marker, and the entry
            // that marker was written over where the write did not land; null
            // where none is known. The listing that comes next tells by it
            // whether the debt it finds is still that one (see
            // _refreshTools), and so does the record a listing that could not
            // see comes back to: another one, and the evidence of a change
            // goes with the record it speaks of. Evidence a listing found
            // itself is bound to the entries its own debt stands on, not to
            // whatever the record shows at the end (issue #16, review round
            // 19).
            evidenceOf: null,
            // The marker the instance stands for while it owes (issue #16,
            // review round 18): { print, epoch, own } — a tool set at a
            // count. Its own: the marker its listing formed, where the
            // withdrawal did not go through. Or one it saw on record for its
            // server, later than its own or in its place: the record may lose
            // that, and the instance is then what still remembers it. Only
            // the record settling that very marker — or a later publication —
            // ends it (markerStands); a record from before that count does
            // not, whether it shows the tool set settled or owed. Null when
            // the instance owes nothing.
            owed: null,
            // Listings of this instance under way, from asking the server for
            // its tools until the listing ends (issue #16, review rounds 19
            // and 21): while one is, nothing runs on the instance and
            // nothing is listed from it — refused, never closed, whatever it
            // owes; a closed instance's listing still writes its marker.
            listing: 0,
            // A listing of the instance ended without a word on its tools —
            // the server's answer did not come, or could not be read (issue
            // #16, review round 22): the tools it had are vouched for by
            // nobody, after the server said they changed. Nothing runs on it
            // and it vouches for no publication until a listing of it ends
            // well; a call closes it, and the next listing starts a fresh one.
            unverified: false,
            // Listings of the instance in the order they began, and the last
            // that ended well (issue #16, review round 23): a listing is
            // vouched for by its own end only while it is the latest — one
            // that began before another did not ask after the change that
            // other was told of. See _refreshTools.
            listSeq: 0,
            verifiedSeq: 0,
            // Where this instance stands among those of the page (see
            // _handOver): a later one's word is the later news.
            serial: (this.instanceSeq = (this.instanceSeq || 0) + 1),
            print: '',
            unlisten,
            exitCode: null,
            // The tool set on record as this instance's listing confirmed it
            // (see _publicationOf): { print, epoch } or null.
            publication: null,
        };
        this.instances.set(instanceId, inst);
        let listenBound = false;
        try {
            unlisten.push(await this.listen('agent-mcp:' + instanceId + ':stdout', (ev) => {
                // Native payloads use dataB64 (matching the P1a agent-http
                // events); data_b64 kept for symmetry/robustness.
                const b64data = ev.payload && (ev.payload.dataB64 || ev.payload.data_b64);
                this._onStdout(inst, b64decodeText(b64data));
            }));
            unlisten.push(await this.listen('agent-mcp:' + instanceId + ':exit', (ev) => {
                inst.exitCode = (ev.payload && ev.payload.code) !== undefined ? ev.payload.code : null;
                this._failPending(inst, 'MCP server exited (code ' + inst.exitCode + ')');
                // M-2: a dead instance must leave the table — the next
                // ensureServer respawns instead of sending into a corpse.
                this._cleanup(inst);
            }));
            listenBound = true;
            const spawned = await this.invoke('agent_mcp_spawn', {
                server_name: serverName,
                instance_id: instanceId,
            });
            // The command returns unit: null IS success (a failure rejects
            // the invoke and lands in the catch below). Treating falsy as
            // failure made every spawn "fail" on the real device.
            if (spawned && spawned.error) throw new Error(spawned.error);
        } catch (e) {
            if (!listenBound) this._cleanup(inst);
            else {
                // Handshake below failed earlier — the listener cleanup path
                // runs through _cleanup via the branch above on exit; drop it
                // explicitly since no exit may ever arrive.
                this._cleanup(inst);
            }
            try { await this.invoke('agent_mcp_close', { instance_id: instanceId }); } catch (e2) { /* best-effort */ }
            throw new Error('mcp spawn ' + serverName + ': ' + String((e && e.message) || e));
        }
        // legacy initialize handshake → initialized notification → tools/list
        const init = await this._request(inst, 'initialize', {
            protocolVersion: MCP_PROTO_VERSION,
            capabilities: { tools: {} },
            clientInfo: { name: 'omt-agent', version: '1' },
        });
        if (!init || init.error) {
            this._cleanup(inst);
            try { await this.invoke('agent_mcp_close', { instance_id: instanceId }); } catch (e) { /* best-effort */ }
            throw new Error('mcp initialize failed: ' + JSON.stringify(init && init.error));
        }
        this._notify(inst, 'notifications/initialized', {});
        try {
            await this._refreshTools(inst);
        } catch (e) {
            this._cleanup(inst);
            try { await this.invoke('agent_mcp_close', { instance_id: instanceId }); } catch (e2) { /* best-effort */ }
            throw e;
        }
        return inst;
    }

    // The shared record of one server, as it reads: { ok, entry }.
    _recordOf(server) {
        const read = readFingerprints(this.storage);
        return { ok: read.ok, entry: read.ok ? entryOf(read.prints, server) : undefined };
    }

    // Runs one change to the fingerprint table (see PRINTS_LOCK_NAME). The
    // callback handed to a Web Lock never throws and never rejects: the
    // step's outcome travels out as a value and is raised after the lock.
    _inStep(step) {
        const run = async () => {
            const nav = typeof navigator !== 'undefined' ? navigator : null;
            const locks = nav && nav.locks && typeof nav.locks.request === 'function' ? nav.locks : null;
            if (!locks) return step();
            let outcome;
            await locks.request(PRINTS_LOCK_NAME, { mode: 'exclusive' }, async () => {
                try {
                    outcome = { value: await step() };
                } catch (e) {
                    outcome = { error: e };
                }
                return outcome;
            });
            if (outcome.error) throw outcome.error;
            return outcome.value;
        };
        const next = this.steps.then(run, run);
        this.steps = next.catch(() => {});
        return next;
    }

    // Under way from the moment the server is asked for its tools until the
    // listing ends (issue #16, review rounds 19 and 21): an instance found
    // behind the record while its listing waits — for the server's answer,
    // for this page's queue, for the lock, for a withdrawal — is refused,
    // never closed, and nothing is listed from it or vouched for by it
    // (callTool, ensureServer, _stillPublished). It used to be counted from
    // the moment its marker was formed: the server's answer and the digest
    // of it came first, and an instance closed in that time — found behind
    // the record by a call — went on to write its marker all the same. The
    // count is kept apart from whether the instance owes anything: a debt of
    // the listing before, settled meanwhile, used to lift it.
    async _refreshTools(inst) {
        // One of a series (issue #16, review round 23): two change
        // notifications each start a listing, and the one that began earlier
        // used to be able to undo the later — its end, well, with the tool
        // set it asked for before the later change was announced, set the
        // instance usable again after the later listing had failed. A listing
        // vouches for the instance only while it is the latest of it
        // (listSeq, _listed): one overtaken acts on nothing when that is
        // found in time, and never vouches; a failure of an earlier one,
        // after a later one ended well, condemns nothing either.
        const seq = inst.listSeq + 1;
        inst.listSeq = seq;
        inst.listing += 1;
        try {
            const tools = await this._listed(inst, seq);
            if (seq !== inst.listSeq) throw supersededRefusal(inst.server);
            inst.unverified = false;
            inst.verifiedSeq = seq;
            return tools;
        } catch (e) {
            // The listing ended without a word on the tools: the server's
            // answer did not come, or could not be read. The instance keeps
            // what it had — but after the server said its tools changed, that
            // is vouched for by nobody: nothing runs on it and it vouches for
            // no publication until a listing of it ends well (unverified;
            // issue #16, review round 22). It used to keep its old tools and
            // its old publication, and a call went through on both.
            if (seq > inst.verifiedSeq) inst.unverified = true;
            throw e;
        } finally {
            inst.listing -= 1;
        }
    }

    async _listed(inst, seq) {
        const res = await this._request(inst, 'tools/list', {});
        if (!res || res.error) throw new Error('mcp tools/list failed: ' + JSON.stringify(res && res.error));
        const tools = (res.result && res.result.tools) || [];
        const print = await fingerprintTools(tools);
        // Overtaken while the answer was on its way, or being digested
        // (issue #16, review round 23): nothing of it is taken — not the
        // tool set, not the debt. The listing that overtook it is asked after
        // the change this one never knew of, and says what the instance runs.
        if (seq !== inst.listSeq) throw supersededRefusal(inst.server);
        // Whether the instance owes a debt from its last listing, before this
        // one says anything of its own.
        const stoodBefore = inst.revocationPending === true;
        inst.print = print;
        // Owed from this moment, before the first await of the step: nothing
        // runs on this instance until the step says otherwise.
        inst.revocationPending = true;
        // A listing that finds the instance owing nothing forms a debt
        // without evidence: the last one was completed, here or by the
        // record (issue #16, review round 13).
        if (!stoodBefore) inst.changedFrom = null;
        // Whether that debt still stands is told again inside the step, on
        // the record as it reads there.
        let stood = stoodBefore;
        const first = this._recordOf(inst.server).entry === undefined;
        // The debt the instance owes for this very tool set, if it is its own,
        // and the count it is known by (issue #16, review rounds 25 and 26):
        // a record of the tool set from before that count is no completion of
        // it. Read inside this listing's own turn (round 27: a listing that
        // queued read it before it ran, and a step before it could pay or
        // replace the very debt while it waited) — the step judges and the
        // end above it settle by the same instance state, and a name read in
        // one and used in the other used to come up unbound (round 26: the
        // end's use of `endsIt` was outside where it was made).
        let ownBefore = null;
        let ownCount = 0;
        let endsIt = () => false;
        const step = async () => {
            const read = readFingerprints(this.storage);
            if (!read.ok) {
                // The table cannot be read: nothing is written (issue #16,
                // review round 9). This used to go on and rebuild the table
                // from nothing — every other server's entry, and every owed
                // marker, gone with it. What is granted for the server is
                // withdrawn all the same: met with the table unreadable it is
                // treated as changed (round 5), and owed until the record
                // reads. The server stays off record; the next listing — or
                // call — finds the table readable, or refuses again. Whether
                // the debt stood cannot be told on a table that does not
                // read: the evidence stays as it is. A debt of the instance's
                // own is known even here (round 27): the withdrawal goes by
                // its name and count, not by a fresh one.
                inst.fingerprintChanged = true;
                const stillOwed = () => {
                    const cur = this._recordOf(inst.server).entry;
                    if (endsIt(cur)) return false;
                    if (ownBefore) return true;
                    return !settledFor(cur, print);
                };
                const key = ownBefore
                    ? (ownBefore.id || (ownBefore.epoch > 0 ? publicationId({ print, epoch: ownBefore.epoch }) : null))
                    : null;
                const { ok: withdrawn, made, kept } = await this._withdrawGrants(inst.server, stillOwed, key);
                return { entry: null, withdrawn, made, kept, confirmed: false, from: 0, changedFrom: null };
            }
            const before = entryOf(read.prints, inst.server);
            // Whether the debt the last listing left this instance still
            // stands, on the record as it reads now: only where the record is
            // as that listing left it (evidenceOf). Settled meanwhile by
            // another page, lost and formed anew by another page, moved on
            // by a later publication — that debt ended, and this listing
            // forms a new one, without the evidence of the old (issue #16,
            // review round 13).
            stood = stoodBefore && standsOn(before, inst.evidenceOf);
            if (!stood) {
                inst.changedFrom = null;
                inst.evidenceOf = null;
            }
            if (endsIt(before)) {
                // The tool set on record, settled: nothing changed, nothing
                // owed. What is read here is what the step confirmed (see
                // how the listing ends, below). Nor is it so where the
                // instance owes this tool set at a later count (issue #16,
                // review round 25): that record is from before the change it
                // saw, and says nothing of that debt.
                return { entry: before, confirmed: true, withdrawn: true, made: false, kept: false, stand: before || null };
            }
            // Everything else withdraws what is granted for the server first
            // (issue #16, review round 5): another tool set on record, an
            // entry that is owed itself, no entry at all — a first sighting,
            // or a table that lost it: on record there is nothing a grant
            // still stored could have been given for — or a table that cannot
            // be read. "Not a change" (fingerprintChanged) is only what the
            // user is told: whether there was an entry before.
            inst.fingerprintChanged = !(first && read.ok);
            // The name of the debt this withdrawal is for (issue #16, review
            // rounds 22 and 23, debtNameOf): where the record shows this very
            // tool set owed already, the name that marker goes by; else a
            // name of its own, made here and written with it — carried from
            // then on by the marker on record and by the instance that owes
            // it, and handed back by the layer with the next withdrawal for
            // the same debt. The name used to be the publication the marker
            // goes with ("1@"), which a table rebuilt from nothing gives out
            // again: the note of an old debt answered for a new one, and the
            // withdrawal of a first sighting that had failed was never made
            // (issue #16, review round 21 — it used to withdraw under no
            // name at all, and to be completed under the old one).
            // The name the instance's own debt goes by, where it has one: its
            // own; a marker from before the names goes by its publication —
            // the count one past what the record shows for it, as the
            // completion will settle it (issue #16, review round 21).
            const ownKey = ownBefore
                ? (ownBefore.id || publicationId({ print, epoch: ownBefore.epoch || countPast(before, print) }))
                : null;
            const id = ownKey || debtNameOf(before, print);
            // The debt stands while the record does not show this very tool
            // set settled at its count — and, without one of the instance's
            // own, while what the record shows owed for it is this debt
            // (markerIsDebt): the policy layer asks that once more under the
            // rules lock, so a withdrawal another page completed meanwhile —
            // and a grant the user gave after it — is left alone, and so is a
            // debt another page formed under the same tool set and count
            // while this one waited, its own to complete (issue #16, review
            // round 23: the answer given for the first used to settle the
            // second).
            const stillOwed = () => {
                const cur = this._recordOf(inst.server).entry;
                if (endsIt(cur)) return false;
                // The instance's own debt stands until the record ends it at
                // its count: a settled record below that count, or another
                // marker of this tool set, says nothing of it, and asking for
                // that other marker's name let its receipt answer for a
                // withdrawal never made here (issue #16, review round 26).
                if (ownBefore) return true;
                // Another tool set on record says nothing of this one (issue
                // #16, review round 24): its marker, owed or settled, is not
                // this debt, and the condition above used to call the
                // withdrawal not owed for it — the answer was then read as
                // one made, and a settled record written for a tool set whose
                // grants were never withdrawn.
                if (!fingerprintPending(cur) || fingerprintOf(cur) !== print) return true;
                return markerIsDebt(cur, id);
            };
            const { ok: withdrawn, made, kept } = await this._withdrawGrants(inst.server, stillOwed, id);
            // The table as it is now (the step holds the lock; this is the
            // same read the write goes onto): another page's publication of
            // this tool set keeps that page's count.
            const again = readFingerprints(this.storage);
            if (!again.ok) {
                // Unreadable by now — it waited for the withdrawal: nothing
                // is written, as above. The outcome of the withdrawal stands
                // all the same (round 27: it used to be dropped here, and a
                // withdrawal that had gone through was reported as still
                // owed, and asked for again).
                return { entry: null, withdrawn, made, kept, confirmed: false, from: 0, changedFrom: null };
            }
            const prints = Object.assign(Object.create(null), again.prints);
            const now = entryOf(prints, inst.server);
            let entry;
            // Whether the marker left owed is the instance's own: one this
            // listing formed, under the name it asked for; or the instance's
            // own from before, found on record and left as it stands. One
            // another page formed, or one from before the counts, is stood
            // for only (see how the listing ends) — it used to be made the
            // instance's own by that reading (issue #16, review round 23: a
            // marker from before the counts, so taken, was kept as a count
            // not yet known over a later publication, and completed again).
            let ownMarker = false;
            if (now && fingerprintOf(now) === print) {
                // The marker on record, as it stands: settled where the
                // withdrawal went through and it is this debt (judged on the
                // table the write goes onto — it used to be judged by the
                // tool set alone, and the answer for one debt settled
                // another under another name); owed still, as it is, where it
                // did not, or it is another's. A debt found settled already
                // (kept) is not one this listing withdrew for: its marker
                // stays as the record has it (issue #16, review round 25).
                // The instance's own debt is settled at its own count, where
                // that is later than the record's (round 26): a record from
                // before it is no count for it, and settling there would put
                // the debt below the change it saw. But only a record of this
                // debt, or one from before it, is settled: a marker another
                // page formed at this count or a later one is another debt,
                // and the receipt of the instance's own proved nothing of it
                // (round 27 — it used to be written over).
                // A marker from before the names carries none, and says
                // nothing of a named debt even at its count (round 28): it
                // is this debt's only where this debt is nameless and asks
                // under that very publication, or where it is the marker
                // this listing itself asked for.
                const nowName = debtIdOf(now);
                const ours = !fingerprintPending(now)
                    || (nowName !== null ? markerIsDebt(now, id)
                        : (id === publicationId(now)
                            || (!!ownBefore && !ownBefore.id && epochOf(now) === ownCount)));
                const older = !!ownBefore && epochOf(now) < ownCount;
                entry = made && (ours || older)
                    ? settledEntry(print, ownBefore ? Math.max(epochOf(now), ownCount) : epochOf(now))
                    : now;
                ownMarker = !made && !!ownBefore && ownBefore.epoch === epochOf(now)
                    && (ownBefore.id || null) === (debtIdOf(now) || null);
            } else {
                // The marker left here is a new one for this tool set: its
                // count stays the instance's own where it has one (round 26 —
                // a rebuilt record used to count it again from the table),
                // and its name is an own one: a marker of before was another
                // debt, and its receipt proves no withdrawal of this.
                // A settlement never goes below the count the instance's own
                // debt has (round 26); a marker left owed is this record's
                // new sighting, and counts on from what it shows — the
                // record is another one now, and the old count is not its.
                const epoch = made && ownBefore && ownBefore.epoch > 0
                    ? Math.max(ownBefore.epoch, epochOf(now) + 1) : epochOf(now) + 1;
                // A debt of the record that is gone by now was another
                // sighting's, and the one left here is new: it goes by a name
                // of its own, whatever the old one was (round 27 — a marker
                // from before the names used to carry its publication over,
                // which a rebuilt table gives out again). A debt of the
                // instance's own that still stands keeps its name.
                // A debt of the instance's own that the layer found ended
                // (kept) is no debt to carry a name on: the marker left here
                // is a new sighting, and keeps neither the old name nor its
                // receipt (round 28).
                const fromRecord = !!before && fingerprintPending(before) && fingerprintOf(before) === print;
                const name = made ? undefined
                    : ownBefore ? (kept ? freshDebtId() : writtenDebtId(ownBefore.id || id))
                        : (fromRecord ? freshDebtId() : writtenDebtId(id));
                // Not settled on the strength of a "not owed" answer: the
                // marker left owed is this listing's own, to be completed.
                entry = made ? settledEntry(print, epoch)
                    : { print, revoked: false, epoch, ...(name ? { id: name } : {}) };
                ownMarker = !made;
            }
            prints[inst.server] = entry;
            const written = saveFingerprints(this.storage, prints);
            const back = written ? readFingerprints(this.storage) : { ok: false };
            return {
                entry, withdrawn, made, kept, ownMarker,
                // The record the read-back actually saw, where it read: what
                // the tail can judge by when its own read does not (round 28).
                seen: back.ok ? (entryOf(back.prints, inst.server) || null) : undefined,
                confirmed: back.ok && sameEntry(entryOf(back.prints, inst.server), entry),
                // The count that was on record before this change.
                from: now ? epochOf(now) : 0,
                // The entry that was on record before this change — what the
                // marker was written over; where the write does not land, the
                // record still shows it (see how the listing ends, below).
                found: now || null,
                // What a refusal may call a change of tools is one this
                // listing really saw: the record named another fingerprint
                // than the one the server answered with (issue #16, review
                // round 12). `from` alone is kept for what grants bind to and
                // what completions compare — it also moves when a listing
                // finds this very tool set on record again, its marker still
                // owed, where nothing has changed.
                changedFrom: now && fingerprintOf(now) !== print ? epochOf(now) : null,
                // What the step confirmed of this tool set: the record as its
                // own last read saw it, where that read counts — the one
                // after its write — and only where it read of this very
                // debt: the entry it wrote, or that debt settled by another
                // page meanwhile (the same tool set at the same count or a
                // later one). A read of anything else confirmed nothing of it
                // — an older record of the tool set, or another tool set's
                // marker (issue #16, review round 18). Absent where there was
                // none that does (nothing written, or a read-back that did
                // not read).
                ...(back.ok && readsOfMarker(entryOf(back.prints, inst.server), print, epochOf(entry))
                    ? { stand: entryOf(back.prints, inst.server) } : {}),
            };
        };
        // The debt, as this listing leaves the instance, is written here —
        // under the table's lock, in the step's turn — not after the lock is
        // let go of: two listings of one instance that overlap (a second
        // tools/list_changed while the first waits for its withdrawal) then
        // leave it in the order of their steps, whatever the lock's timing
        // (issue #16, review round 13).
        const listed = this._inStep(async () => {
            // The last way out without a side effect (issue #16, review round
            // 24): a listing that queued behind another — for this page's
            // steps, for the table's lock — may be overtaken while it waits,
            // and went on to withdraw and to write the record all the same.
            // Nothing of it is taken from here on.
            if (seq !== inst.listSeq) throw supersededRefusal(inst.server);
            // The debt of the instance's own, read here — in this listing's
            // turn, after it queued and was confirmed the one to run (round
            // 27): a step before it may have paid or replaced it while it
            // waited, and what was read then named a debt that had ended.
            ownBefore = inst.owed && inst.owed.own === true && inst.owed.print === print ? inst.owed : null;
            ownCount = ownBefore ? ownBefore.epoch : 0;
            endsIt = (entry) => settledFor(entry, print) && epochOf(entry) >= ownCount;
            const published = await step();
            // Whether a withdrawal for this debt is in effect — made now or
            // answered by its receipt — as opposed to the layer finding
            // nothing owed at all (kept; see the step).
            const made = published.made === true;
            inst.pendingFrom = published.from;
            // The evidence of a change is the listing's that formed the debt
            // the instance owes, apart from the count above (issue #16,
            // review round 12): a refusal says "changed its tools" only where
            // a listing of this instance found another fingerprint on record
            // — the count a marker was owed under is no such finding,
            // whatever the instance owes beside it. Each listing answers for
            // the debt as it stands after it: the count it found another
            // fingerprint on record at, where it found one; the last listing's,
            // where the debt stood and this one found nothing to add — the
            // same tool set on record again, or a table that could not be
            // read; none at all where the debt is a new one's.
            if (published.changedFrom != null) inst.changedFrom = published.changedFrom;
            else if (!stood) {
                inst.changedFrom = null;
                inst.evidenceOf = null;
            }
            // The record as this step leaves it. What the step itself read
            // and confirmed of this tool set comes first where the record
            // read now is from before: its debt ended — settled, by its own
            // withdrawal or another page's — or its marker, owed at a count.
            // A record at the same count or a later one is later news and
            // takes its place: the same debt settled since (the count does
            // not move when a marker is completed), or a later publication. A
            // record from before what the step confirmed does not undo it;
            // neither does one that does not read. Where the step confirmed
            // nothing (no read of its own debt), the record read now is all
            // there is (issue #16, review rounds 13 and 18).
            const live = this._recordOf(inst.server);
            const saw = published.stand;
            let record = live;
            if (saw && (!live.ok || !live.entry || epochOf(live.entry) < epochOf(saw))) {
                record = { ok: true, entry: saw };
            }
            // The record as the step's own read after its write saw it,
            // where that read worked and this one does not (round 28): it
            // may have seen the debt ended, or a later one in its place, and
            // a record that stopped reading since says nothing against it.
            if (!record.ok && published.seen !== undefined) record = { ok: true, entry: published.seen };
            const onRecord = record.entry;
            const written = published.entry;
            // The marker the instance stands for as this listing ends, and
            // whether it owes at all.
            let owed = null;
            let owedAnything = false;
            if (written) {
                // The marker this listing formed, where its withdrawal did not go
                // through: this tool set at the count it goes on record as (issue
                // #16, review round 18 — it is known by that identity from here
                // on, and only the record settling that very marker, or a later
                // publication, ends it: markerStands) — and by the name that
                // marker carries (round 22). Its own only where it is (own,
                // from the step; issue #16, review round 23): one the listing
                // found on record and left owed is stood for, as any marker
                // of the record is.
                owed = !made && fingerprintPending(written)
                    ? { print, epoch: epochOf(written), own: published.ownMarker === true, id: debtIdOf(written) || null } : null;
                // Not where the step read that very marker back settled: its
                // completion by another page meanwhile is a fact this listing
                // keeps, and the record does not owe the marker again — lost
                // since, or showing another tool set's marker at the same
                // count (issue #16, review round 19: that used to bring it
                // back, and completing it rewrote the settled marker). Shown
                // owed again at that very count, it is that debt once more.
                const again = !!(record.ok && onRecord && owed && fingerprintPending(onRecord)
                    && fingerprintOf(onRecord) === owed.print && epochOf(onRecord) === owed.epoch
                    && debtIdOf(onRecord) === owed.id);
                if (owed && saw && !fingerprintPending(saw) && !again) owed = null;
                // Owed by this instance while its marker stands on the record
                // as this listing leaves the server: not settled there — an
                // owed marker on record, one that could not be written (the
                // record then still shows the tool set from before, or none),
                // or one lost since; a table that does not read tells
                // nothing. A withdrawal that went through owes nothing — a
                // fingerprint storage refused to keep is simply not on record
                // (no grant counts for it, serverRevision), not a debt.
                owedAnything = !!owed && (!record.ok || markerStands(owed, onRecord));
                if (!owedAnything) owed = null;
            } else {
                // Nothing was written — the table could not be read: the
                // instance owes what it owed so far, its marker as it knew
                // it, unless the withdrawal went through or the record reads
                // now and shows this tool set settled. A listing that found
                // another tool set than the one its own marker names forms a
                // debt of its own for the tool set it runs (issue #16, review
                // round 19: the old marker's tool set used to be kept, and
                // completing the debt put a record under that tool set's
                // name). Its count is not known — nothing was read to tell
                // it (0, see markerStands): it is fixed when the debt is
                // completed, one past whatever count the record shows then
                // (_debtOf). Round 19 gave it the count of a first sighting,
                // and a historical entry come back — settled, from before —
                // read as later than it, and cleared the debt for good
                // (issue #16, review round 21).
                const paid = made || (record.ok && endsIt(record.entry));
                owed = paid ? null : inst.owed;
                // Its own, for the tool set it runs, where the instance has
                // no debt of its own for that (issue #16, review round 22):
                // an instance that owed nothing so far used to be left
                // owing without a debt — nothing remembered the withdrawal
                // that had not gone through, and the first record to read
                // again, whatever it showed, cleared the mark.
                if (!paid && !(owed && (!owed.own || owed.print === print))) {
                    owed = { print, epoch: 0, own: true, id: freshDebtId() };
                    inst.changedFrom = null;
                }
                owedAnything = !paid;
            }
            // A marker on record now that is later than the instance's own —
            // another page's — is stood for as well: the record may lose it,
            // and the instance is then what remembers it. Its own, at its own
            // count, stays its own. Stood for whether this listing wrote or
            // could not (issue #16, review round 19: one seen at the end of a
            // listing that could not write was dropped). Or at the same
            // count of the same tool set under another name (issue #16,
            // review round 23): a debt another page formed there while this
            // one waited is the one on record now — the instance used to go
            // on owing its own, by a name nothing on record knew any more.
            // Where the record cannot be read now, what the step left on it
            // owed is stood for all the same (round 28): a marker this
            // listing read and did not settle is a debt the instance keeps
            // while the table cannot say otherwise, and a record lost since
            // is owed again on the next reading.
            // The later word of the two: what the record shows now (or the
            // step's read-back), and the marker the step left owed. An older
            // record seen by the read-back does not undo the marker left
            // after it (round 29). Nor is it taken up again where the
            // read-back read a later publication that ends it and the record
            // at the end no longer shows that very marker owed: the entry
            // gone since, or an older record come back, is no proof it
            // stands (review round 30). The read-back is a veto, not a debt
            // of its own — what is stood for is the record as read at the
            // end (round 18) — and where neither reading has an entry, the
            // marker left is stood for where the record cannot be read
            // (round 28).
            const shown = record.ok ? onRecord : undefined;
            const left = written && fingerprintPending(written) ? written : undefined;
            const ended = !!left && published.seen !== undefined && published.seen !== null
                && !markerStands({ print: fingerprintOf(left), epoch: epochOf(left), own: false }, published.seen);
            const last = !shown ? (ended ? undefined : left)
                : !left ? shown
                    : (epochOf(left) > epochOf(shown) ? (ended ? shown : left) : shown);
            if (last && fingerprintPending(last) && (!owed || epochOf(last) > owed.epoch
                || (fingerprintOf(last) === owed.print && epochOf(last) === owed.epoch
                    && (debtIdOf(last) || null) !== (owed.id || null)))) {
                owed = { print: fingerprintOf(last), epoch: epochOf(last), own: false, id: debtIdOf(last) || null };
                owedAnything = true;
            }
            // What the record shows of this tool set at a count below the
            // debt the instance owes says nothing of that debt (issue #16,
            // review rounds 24 and 25): a table rebuilt from nothing names
            // the tool set again at 1, and the marker kept for this listing —
            // another page's, or one from before the counts — took the place
            // of the debt of the higher count the instance had seen the
            // change for; nor does the record settling that older marker end
            // it. Its withdrawal was not made, and a completion of the lower
            // one proves nothing of it. A withdrawal actually made here, or a
            // record at the debt's own count or later, does end it.
            const own = inst.owed;
            // A debt the layer found ended (kept) is not one to put back: the
            // marker this listing left is the later word of it (round 28 —
            // a record rebuilt at a lower count used to bring the ended debt
            // back over the new one, with its old name).
            if (!made && !published.kept && own && own.own && own.print === print) {
                const shown = owed && owed.print === print ? owed.epoch
                    : (record.ok && onRecord && fingerprintOf(onRecord) === print ? epochOf(onRecord) : null);
                if (shown != null && own.epoch > shown) {
                    owed = own;
                    owedAnything = true;
                }
            }
            inst.revocationPending = owedAnything;
            inst.owed = owed;
            // The instance left the table while this listing ran — closed
            // from elsewhere, or exited: what it owes is not lost with it
            // (issue #16, review round 23; _handOver). Paid, and nothing
            // owed, the word it gave on closing is not (issue #16, review
            // round 25: a debt taken down for it at closing stayed, and the
            // record losing it later brought the server back as owed).
            if (!this.instances.has(inst.id)) {
                if (owedAnything) this._handOver(inst);
                else this._forgetHandoverOf(inst);
            }
            // No debt, no evidence: the next one is a new one's. Nor does a
            // marker the instance only stands in for carry evidence of its
            // own: that one says "changed" by its count, as it did on record.
            if (!inst.revocationPending || !(inst.owed && inst.owed.own)) inst.changedFrom = null;
            if (record.ok) {
                // Evidence carried over from the listing before speaks of the
                // record it was found on. Whether that is still the record is
                // told by what was read just now — not by the step's stand,
                // which is of an earlier moment (issue #16, review round 18:
                // an older marker read at the end used to be skipped over,
                // and the evidence kept for a record it no longer was).
                // Another record — settled, lost, formed anew by another
                // page, while this step could not see — and there is no
                // telling whose debt this is: the evidence goes with it
                // (round 13). A read at the end that did not read is no such
                // record: what the step read back of this very debt stands in
                // for it (issue #16, review round 19 — the evidence used to
                // go on one failed read).
                if (published.changedFrom == null && stood && inst.changedFrom != null) {
                    // The record as it was read at the end, or — where that
                    // read failed — as the step's own read-back saw it: a
                    // record that did not read is not evidence the debt's
                    // record changed (rounds 19 and 29).
                    const seen = live.ok ? live.entry : (record.ok ? onRecord : null);
                    if (!seen || !standsOn(seen, inst.evidenceOf)) inst.changedFrom = null;
                }
                // What the record shows the instance's own debt standing as
                // — the listing that comes next tells by it whether it is
                // still this debt. It is what that debt is known to stand
                // on: the marker the listing that holds the evidence wrote,
                // and — only where that write did not land or did not read
                // back — the entry it was written over, which the record
                // then still shows. Once the write has read back, the entry
                // it replaced coming back is another record (lost, formed
                // anew), and no proof that this debt goes on: the evidence
                // does not cross to it (issue #16, review round 21 — A/1
                // come back let a listing of A inherit the evidence of the
                // B listed over it). Nor whatever the record shows at the
                // end: an earlier marker of the tool set, or another tool
                // set's, is no stand of this debt (issue #16, review round
                // 19 — the evidence of a change was bound to an earlier owed
                // B/1 that way).
                if (inst.changedFrom != null && written && fingerprintPending(written)
                    && inst.owed && inst.owed.own) {
                    const found = published.found || null;
                    const stands = [written];
                    if (found && !published.confirmed && !sameEntry(found, written)) stands.push(found);
                    inst.evidenceOf = stands;
                }
            }
            // Confirmed — the record read back the entry this step wrote, or
            // showed it settled already — and not owed: this listing vouches
            // for the publication. A write that did not read back the same
            // vouches for nothing, whatever a later read may show (core.js
            // _rememberAfterCall, issue #16, review round 7).
            inst.publication = published.confirmed && !fingerprintPending(published.entry)
                ? { print: fingerprintOf(published.entry), epoch: epochOf(published.entry) } : null;
            return published;
        });
        await listed;
        inst.tools = tools;
        inst.lastListResult = res.result; // for list_changed resets
        return inst.tools;
    }

    // Asks the permission layer to withdraw one server's grants. True once
    // they are gone. The layer may take its time — it writes under a lock
    // shared by every page — so this waits for its answer. No policy layer
    // configured means no grants exist that this client knows of: nothing
    // owes. A layer that throws counts as "not withdrawn". `stillOwed`, when
    // given, is handed to the layer: it says, on the record as it reads at
    // that moment, whether the debt is still on record — the layer asks it
    // once more under its own lock and withdraws nothing when it says no
    // (issue #16, review round 5).
    //
    // `debtKey`, when given, names the debt the withdrawal is for — the name
    // the debt goes by, as debtKeyOf writes it — and the layer hands
    // it back with the next one for the same debt (issue #16, review round
    // 21): the layer notes, under its lock and once its change has landed,
    // which debt it withdrew for, and a second page completing that very
    // debt — both stood for a marker the record then lost — withdraws
    // nothing and only writes the record back. Each used to withdraw: the
    // second took the grants the user had given since the first. The
    // fingerprint lock is not held across the ask (the lock order is as it
    // was): a listing's step that waits for the rules lock while it holds
    // the fingerprint one is an interleaving the client keeps.
    async _withdrawGrants(server, stillOwed = null, debtKey = null) {
        // Nothing to withdraw, and nothing to keep it owed: the marker goes on
        // record settled (a client without a policy layer, as ever).
        if (!this.onFingerprintChanged) return { ok: true, made: true, kept: false };
        // Every withdrawal is made under a name of its own where it has none,
        // or none a note could stand for (issue #16, review rounds 24 and 25):
        // the name is what a chat keeps its session grants by (core.js
        // _grantNote), a withdrawal made under no name left what other chats
        // held from before it standing — and a damaged name is no name two
        // debts can be told apart by, so a note of one answered for another.
        // The identity the record is matched by is the caller's; this is the
        // one name the layer is handed, made here for both.
        if (debtKey == null || (typeof debtKey === 'string' && debtKey.startsWith(DAMAGED_DEBT_ID))) {
            debtKey = freshDebtId();
        }
        // Whether the layer made the withdrawal or found nothing owed (issue
        // #16, review rounds 25 and 26): the layer asks `stillOwed` before it
        // drops anything and once more under the rules lock, and its answer
        // of "not owed" is what makes its `true` stand for a debt found
        // settled rather than one withdrawn. Taken from that very check, not
        // from one of our own: a read here would come between the layer's
        // answer and the caller's write-back, on a table other pages write,
        // and the caller's read is the one its write must judge on.
        //
        // Three answers, three meanings (round 26): `made` — a withdrawal of
        // this debt is in effect, made now or answered by its receipt; only
        // that one lets a settled record be written. `kept` — the layer found
        // nothing owed, which proves no withdrawal of this debt, and is no
        // answer to a debt that appears again afterwards. Not `ok` — the
        // layer did not reach an answer. A failed layer whose re-read shows
        // the debt ended is the second, not the first: a re-read proves no
        // withdrawal was made (round 25 used to call it one).
        let owedSeen = null;
        const probe = stillOwed
            ? () => { const owed = stillOwed(); owedSeen = owed; return owed; }
            : null;
        try {
            if (await this.onFingerprintChanged(server, probe, debtKey)) {
                const kept = owedSeen === false;
                return { ok: true, made: !kept, kept };
            }
            const ended = stillOwed ? !stillOwed() : false;
            return { ok: ended, made: false, kept: ended };
        } catch (e) {
            return { ok: false, made: false, kept: false };
        }
    }

    // Whether a withdrawal is still owed for `server`. On the record: an
    // entry still marked owed, or a table that cannot be read. By a running
    // instance: it saw a change whose marker could not be stored, so the
    // record still shows the tool set from before (or none) while the
    // instance runs another — owed until the record shows either that tool
    // set settled (this page or another completed it) or a later
    // publication (which withdrew everything before it). A settled record
    // and an instance that owes nothing of its own: nothing is owed, and a
    // grant the user gave since stands (issue #16, review round 5 — a debt
    // another page completed used to be collected a second time here).
    //
    // Told by identity (_debtOf, issue #16, review round 7): a completion that
    // waited — for the rules lock, for the fingerprint lock — compares what
    // it started with against what it reads there, and leaves alone a debt
    // another page completed or replaced in between.
    _owedFor(server, inst = null) {
        return this._debtFor(server, inst) !== null;
    }

    // _debtOf for a decision on the instance, with what the record says of
    // the instance's marker written back to it first (see _observeMarker):
    // the instance stands for a marker it finds owed on record, and owes no
    // longer where the record shows its own ended. _debtOf itself only
    // reads the instance — so it can speak of one whose listing is under
    // way (_owedRefusal), which is that listing's to change.
    _debtFor(server, inst = null) {
        // One reading of the record decides (issue #16, review round 22):
        // what it says of the instance's marker used to be written back on
        // one reading, and the debt read on another — of a table other pages
        // write, so the two could disagree.
        const record = inst ? this._observeMarker(inst) : this._recordOf(server);
        return this._debtOf(server, inst, record);
    }

    // What a call — or a listing — on a server gets while it still owes, by
    // what is owed (issue #16, review round 9): a table that cannot be read
    // has a refusal of its own (unreadableRefusal); a marker on record, or a
    // change an instance owes, the one about the withdrawal (owedRefusal).
    // `started`: the listing asking started the server and found the debt
    // only then (issue #16, review round 10) — the sentence says what did
    // happen on it.
    //
    // The tools are said to have changed only where a change is known
    // (issue #16, review round 11). A marker on record says it by its count:
    // from a first sighting 1, one more per change (epochOf); 1 means there
    // was no count before — nothing on record to have changed from, whatever
    // a grant still stored may date from. A debt an instance owes with no
    // marker on record says it by what the listing that formed it found
    // (changed, round 12), never by its count: that moves with what the
    // listing found on record for the very same tool set too. The instance's
    // own fingerprintChanged would not do either: an entry still owed from a
    // first sighting counts as an entry, so seeing that very tool set again
    // set it.
    _owedRefusal(server, inst = null, started = false) {
        const debt = this._debtOf(server, inst);
        if (debt && debt.kind === 'unreadable') return unreadableRefusal(server, started);
        if (!debt) return owedRefusal(server, started, false);
        return owedRefusal(server, started, debt.kind === 'instance' ? debt.changed : debt.epoch > 1);
    }

    // The withdrawal still owed for `server`, or null: 'record' — the entry
    // marked owed, by its tool set and count; 'instance' — the instance's own
    // tool set, one count on from what its listing found on record (the
    // count it is settled under, and what a completion compares), and
    // whether that listing found another fingerprint there (the marker could
    // not be stored, or was lost); 'unreadable' — a table that cannot be
    // read owes, and cannot say what.
    //
    // The count an instance debt carries is the listing's, one on — what
    // the instance's tool set goes on record as when the debt is completed,
    // as it always was (issue #16, review round 13: round 12 had it follow
    // the evidence below, and settled the tool set at the count of a first
    // sighting). Whether the tools changed is told apart from it (round 12):
    // only a listing of this instance that found another fingerprint on
    // record than the one the server answered with says so. The count alone
    // did not: the marker of a first sighting, listed again the way it was,
    // already carried 1, and a debt computed as 2 from it said "changed its
    // tools" of a server nothing ever saw change. Nor does a change from
    // before the counts — the record's count is 0 then — as round 11
    // accepted: that is the first of the counts, said like a first sighting.
    //
    // Both hold for the instance's own marker only. A marker it stands in for
    // — another page's, seen on record (see _standFor) — keeps that marker's
    // count, and says "changed" by it, as it did on record. And a debt is
    // known by its marker's identity, a tool set at a count (issue #16,
    // review round 18): it is not ended by a record of the tool set from
    // before that count, settled or owed — only by that marker settled, or a
    // later publication (markerStands). It used to be "the record shows the
    // tool set settled", whatever the count: an older record come back
    // cleared a debt still owed, here and at the maintenance entry points.
    //
    // And by its name (`id`, issue #16, review round 22): a debt is the same
    // one only under the name it was formed with (sameDebt). `record` is the
    // reading of the table to judge on — the caller's, where it has read it
    // already (_debtFor); read here otherwise.
    _debtOf(server, inst = null, record = null) {
        if (!record) record = this._recordOf(server);
        if (!record.ok) return { kind: 'unreadable' };
        if (fingerprintPending(record.entry)) {
            return { kind: 'record', print: fingerprintOf(record.entry), epoch: epochOf(record.entry),
                id: debtIdOf(record.entry) || null };
        }
        if (!(inst && inst.revocationPending)) return this._handed(server, record.entry);
        const owed = inst.owed;
        // The instance's marker, by the record as it reads now: settled — or
        // moved on from — it is owed no longer (issue #16, review round 19;
        // written back to the instance by _debtFor, for the readings that
        // are a decision on it — it used to stay with the instance, and to be
        // completed again once the record was lost).
        if (owed && !markerStands(owed, record.entry)) return null;
        if (!owed) {
            // A listing of this instance is under way — it owes from its
            // first moment, before it knows its marker: what was owed so far.
            if (settledFor(record.entry, inst.print)) return null;
            if (record.entry && epochOf(record.entry) > (inst.pendingFrom || 0)) return null;
            return { kind: 'instance', print: inst.print,
                epoch: (inst.pendingFrom || 0) + 1,
                changed: (inst.changedFrom || 0) > 0,
                entry: record.entry || null,
                id: null };
        }
        return { kind: 'instance', print: owed.print,
            // The count the debt is settled under: the listing's, one on —
            // and never below the count the debt already has (issue #16,
            // review round 26: the record rebuilt at a lower count used to
            // settle a debt of a later one below its own) — one past whatever
            // the record shows now for a marker whose count is not known yet
            // (0 — a listing that could not write it), a first sighting where
            // it shows nothing (round 21).
            epoch: !owed.own ? owed.epoch
                : owed.epoch === 0 ? countPast(record.entry, owed.print)
                    : Math.max(owed.epoch, (inst.pendingFrom || 0) + 1),
            changed: owed.own ? (inst.changedFrom || 0) > 0 : owed.epoch > 1,
            entry: record.entry || null,
            // The name the debt goes by (debtKeyOf): its marker's; a marker
            // from before the names has none, and goes by its publication.
            id: owed.id || null };
    }

    // The debt an instance that left the table handed over for `server` (see
    // _handOver), by the record as it reads (`entry`): owed while its marker
    // stands there (markerStands) — ended, it is forgotten then and there.
    // None where nothing was handed over. Asked only for an instance that
    // owes nothing of its own, or for the server alone: a live instance's
    // debt is its own.
    _handed(server, entry) {
        const held = this.handover.get(server) || null;
        if (!held) return null;
        if (!markerStands(held, entry)) {
            this.handover.delete(server);
            return null;
        }
        return { kind: 'instance', print: held.print,
            epoch: !held.own ? held.epoch : held.epoch === 0 ? countPast(entry, held.print) : held.epoch,
            changed: held.own ? (held.changedFrom || 0) > 0 : held.epoch > 1,
            entry: entry || null,
            id: held.id || null };
    }

    // An instance that leaves the table while it still owes hands what it
    // owes to the server (issue #16, review round 23): a debt that lived in
    // the instance alone — its marker never written, or lost from the record
    // — used to go with it, and nothing reported the server as owed any more:
    // not the panel, not settlePendingRevocations. It is kept here, by
    // server, until the record ends it (_handed) or a completion pays it.
    // The latest instance's word is kept: a later listing of the server is
    // the later news of what it owes. By the instance's own order rather than
    // the order of the calls (issue #16, review round 24): an instance that
    // was replaced closes late, and its listing finishing after the one that
    // replaced it used to put the older word back.
    _handOver(inst) {
        if (!inst.revocationPending) return;
        const held = this.handover.get(inst.server) || null;
        if (held && (held.serial || 0) > (inst.serial || 0)) return;
        const owed = inst.owed || { print: inst.print, epoch: 0, own: true, id: freshDebtId() };
        // `from` says which instance's word this is, so a listing that
        // finishes for it can take back its own word once paid (issue #16,
        // review round 25, _forgetHandoverOf).
        this.handover.set(inst.server, { ...owed, changedFrom: inst.changedFrom || null,
            serial: inst.serial || 0, from: inst.id });
    }

    // The debt a completion paid is forgotten from what an instance that left
    // handed over (issue #16, review round 24): the record may lose it again
    // before the next reading, and the handover was left to report it once
    // more — a debt the chat had just been told was withdrawn. Only that very
    // debt: a later one handed over since is news of its own.
    _forgetHandover(server, debt) {
        const held = this.handover.get(server);
        if (!held || !debt) return;
        if (held.print !== debt.print || (held.id || null) !== (debt.id || null)) return;
        // Two markers of one tool set at different counts are different
        // debts, and only a name of its own identifies one by itself: a
        // marker from before the names, and one whose name is damaged (the
        // damaged name is made of what it says, the same for two markers the
        // same way damaged — issue #16, review rounds 24 and 26), says so
        // only by its count. A debt of the instance's own whose count was not
        // known when handed over reads it off the record afterwards; that one
        // is not told apart here.
        const named = validDebtId(held.id);
        if (!named && !(held.own && held.epoch === 0) && held.epoch !== debt.epoch) return;
        this.handover.delete(server);
    }

    // A listing that finished for an instance no longer in the table takes
    // back the word that instance gave on closing, where the listing found
    // nothing owed (issue #16, review round 25): the closing handed over a
    // debt that the listing itself then paid, and the record losing it again
    // later brought the server back as owed. Only that instance's own word —
    // one a later instance gave since is news of its own.
    _forgetHandoverOf(inst) {
        const held = this.handover.get(inst.server);
        if (held && held.from === inst.id) this.handover.delete(inst.server);
    }

    // The instance stands for a marker it saw on record for its server — a
    // tool set at a count, owed (issue #16, review round 18): the record may
    // lose it, and the instance is then what still remembers it, until the
    // record settles that marker or a later publication. Not for one older
    // than the marker it already stands for; nor for its own, at its own
    // count and under its own name — that stays its own, with the evidence of
    // its listing. One at its own count under another name is another debt,
    // formed there by another page (issue #16, review round 23): the instance
    // stands for it, as the record now has it — it used to keep its own, by a
    // name the record no longer knew.
    _standFor(inst, print, epoch, id = null) {
        const held = inst.owed;
        if (held && epoch < held.epoch) return;
        if (held && held.own && epoch === held.epoch && (held.id || null) === (id || null)) return;
        inst.owed = { print, epoch, own: false, id };
        inst.revocationPending = true;
        inst.changedFrom = null;
    }

    // The instance owes nothing any more: its marker is settled, on record
    // or by its own completion.
    _noDebt(inst) {
        inst.revocationPending = false;
        inst.owed = null;
    }

    // Completes a withdrawal still owed for `server`, and answers whether
    // none is owed any more. The record is read first: a debt another page
    // completed is not collected again. Then the grants are withdrawn —
    // unless the record says meanwhile it was — and what was owed is put on
    // record as settled: the entry that was marked, or the tool set of the
    // instance that owed it. A write that does not land leaves it owed.
    //
    // The debt as it reads at the start is the one this completes (issue
    // #16, review round 7): the policy layer is handed that comparison for
    // the rules lock, and the fingerprint lock makes it again before writing.
    // Used to be "any debt of the server is owed": a completion that waited
    // withdrew the grants given after another page had settled the debt, or
    // wrote the debt another page had put in place since as settled — or, with
    // no instance and a table that read again, an entry with no fingerprint.
    //
    // A table that cannot be read owes, and cannot say what (issue #16,
    // review round 9). Nothing is written for that: the record is withdrawn
    // as unreadable, and once it reads the completion starts over, from the
    // debt it can now name — the policy layer asked again for that one. It
    // used to go on, with "any marker will do", and settle whatever marker
    // the table showed by then: a change another page saw after this began.
    async _settleDebt(server, inst = null) {
        const debt = this._debtFor(server, inst);
        if (!debt) return true;
        if (debt.kind === 'unreadable') {
            const stillUnreadable = () => {
                const now = this._debtFor(server, inst);
                return !!now && now.kind === 'unreadable';
            };
            if (!(await this._withdrawGrants(server, stillUnreadable)).ok) return false;
            return this._debtFor(server, inst) === null ? true : this._settleNamed(server, inst);
        }
        return this._settleNamed(server, inst);
    }

    // The completion of a debt with an identity (a marker on record, or one
    // an instance owes): the one read at the start, and only that one — and
    // named to the layer as such (debtKey, see _withdrawGrants).
    async _settleNamed(server, inst) {
        const debt = this._debtFor(server, inst);
        if (!debt || debt.kind === 'unreadable') return !debt;
        const stillOwed = () => sameDebt(this._debtFor(server, inst), debt);
        const { ok, made } = await this._withdrawGrants(server, stillOwed, debtKeyOf(debt));
        if (!ok) return false;
        const cleared = await this._inStep(async () => {
            // One reading of the table, for the judgement and for the write
            // (issue #16, review round 23): the debt used to be judged on one
            // reading and written over another — a marker another page put in
            // place in between was settled by this completion all the same.
            const read = readFingerprints(this.storage);
            if (!read.ok) return false;
            const onRecord = entryOf(read.prints, server);
            // The instance stands for a marker it finds owed in its place
            // (issue #16, review rounds 24 and 25; _observe): another page
            // replaced the debt while this completion waited, and the record
            // losing that one again used to leave the instance owing its own,
            // by a name nothing on record knew — the completion stopped here
            // without looking at what the record had in place of the debt.
            // Not for an instance whose listing is under way: what it owes is
            // that listing's to say when it ends (_observeMarker), and this
            // reading is no part of it.
            if (inst && !inst.listing) this._observe(inst, onRecord);
            const now = this._debtOf(server, inst, { ok: true, entry: onRecord });
            if (!sameDebt(now, debt)) return false;
            // The very debt still stands here — on the record, in the
            // instance, or in what an instance that left handed over — and no
            // withdrawal of it is in effect: the layer found nothing owed on
            // a reading that could not see it (a table that did not read, a
            // record rebuilt under it), or it went away and came back. Its
            // answer is no receipt for this sighting (issue #16, review
            // rounds 26 and 27: only a record marker used to be checked
            // here, and a debt the instance or a handover held was signed for
            // an answer given about nothing). It stays owed; the next
            // completion asks again.
            if (!made) return false;
            const entry = settledEntry(now.print, now.epoch);
            const written = saveFingerprints(this.storage,
                Object.assign(Object.create(null), read.prints, { [server]: entry }));
            return written && sameEntry(this._recordOf(server).entry, entry);
        });
        if (cleared) this._forgetHandover(server, debt);
        // For an instance, the answer is whether it owes nothing any more,
        // not whether this debt was cleared (issue #16, review round 25): a
        // record marker read and settled here may be an older debt of its own
        // name, and the instance's own at a later count still owed — the
        // caller took "cleared" for "nothing owed", and its _noDebt wiped the
        // newer debt. Without one, it answers for the debt it set out with:
        // the debt ended — by this completion's write, or by another page
        // while this one waited — is nothing owed; a marker another page
        // formed meanwhile is not this completion's (round 7), and one that
        // appeared in the debt's place keeps the server refused (round 26:
        // "paid by another page, and nothing owed since" used to be reported
        // as owed).
        return inst ? !this._owedFor(server, inst)
            : (cleared || !this._owedFor(server, null));
    }

    // Retries every withdrawal that still owes — the ones on record in
    // storage (they survive a reload) and the ones owed by running
    // instances. The panel calls it when a chat is activated and before a
    // turn starts; ensureServer and callTool retry their own server.
    // Answers the servers still owed, once every retry has had its answer.
    async settlePendingRevocations() {
        const atStart = readFingerprints(this.storage);
        const owed = new Set(atStart.ok
            ? Object.keys(atStart.prints).filter((server) => fingerprintPending(atStart.prints[server])) : []);
        for (const inst of this.instances.values()) {
            // A listing under way included, from its first moment (issue #16,
            // review round 22): it owes from before it knows its marker — an
            // instance being listed for the first time used to be passed over
            // here, and a table that did not read was not reported of it.
            if (inst.revocationPending || inst.listing) owed.add(inst.server);
        }
        // And what an instance that left the table handed over (issue #16,
        // review round 23, _handOver): a closing used to take it out of the
        // count — only the record and the instances left were looked at.
        for (const server of this.handover.keys()) owed.add(server);
        const still = [];
        for (const server of owed) {
            // Any instance of the server, one that owes nothing of its own
            // included: it stands for the marker on record from the reading
            // the completion makes (issue #16, review round 19 — a clean
            // instance used to be passed over, and a marker the record lost
            // after a failed retry was never asked for again).
            const inst = [...this.instances.values()].find((i) => i.server === server) || null;
            // Not while a listing of that instance is under way (issue #16,
            // review round 21): the listing withdraws for the change it found,
            // in its own step — a completion beside it would ask for the same
            // debt a second time. What is owed is said all the same.
            if (inst && inst.listing) {
                if (this._owedAside(server, inst)) still.push(server);
                continue;
            }
            if (!(await this._settleDebt(server, inst))) still.push(server);
        }
        // An instance still marked owes no longer where the record shows its
        // marker ended — settled by another page, or a later publication.
        // Judged by the marker's identity (see _debtOf): a record from before
        // the count does not clear it (issue #16, review round 18 — this used
        // to clear the mark on "the record shows the tool set settled"). Not
        // one whose listing is under way by now (round 22): what it owes is
        // that listing's to say when it ends.
        for (const inst of this.instances.values()) {
            if (inst.revocationPending && !inst.listing && !still.includes(inst.server)
                && !this._owedFor(inst.server, inst)) {
                this._noDebt(inst);
            }
        }
        return still;
    }

    // The revision of the server's tool set that is on record — what a
    // remembered grant for the server must be bound to (publicationId, perm.js
    // grants). Read anew each time: another page may have published a change.
    // Null when no tool set of the server is on record: never seen, a table
    // that cannot be read, or an entry still owed. A grant given then would
    // be bound to nothing, so none counts; and "always" / "this chat" is
    // remembered only once a call has put the tool set on record (core.js
    // _askPermission) — it used to answer 1 here, the count a first sighting
    // gets, so a grant recorded at a listing that then failed, or whose
    // fingerprint did not land, covered whatever tool set was first recorded
    // later (issue #16, review round 5).
    serverRevision(server) {
        const record = this._recordOf(server);
        return record.ok && record.entry && !fingerprintPending(record.entry)
            ? publicationId(record.entry) : null;
    }

    // Whether the instance may be used: the table reads, and the record —
    // if it has an entry for the server — names the instance's tool set. No
    // entry (storage refusing the first write) is not a difference: nothing
    // says the server changed; no grant counts for it either
    // (serverRevision). A table that cannot be read tells nothing: closed.
    // The instance's own marker is judged by the same reading (_observeMarker).
    // Nor after a listing of it ended without a word on its tools (issue #16,
    // review round 22, unverified): what the instance has is vouched for by
    // nobody, whatever the record says.
    _isPublished(inst) {
        const record = this._observeMarker(inst);
        if (!record.ok || inst.unverified) return false;
        return !record.entry || fingerprintOf(record.entry) === inst.print;
    }

    // Closes an instance that must not be used any more and forgets it.
    _drop(inst) {
        try {
            Promise.resolve(this.invoke('agent_mcp_close', { instance_id: inst.id }))
                .catch(() => { /* best-effort */ });
        } catch (e) { /* best-effort */ }
        this._failPending(inst, 'MCP server ' + inst.server + ' was closed: its tool set changed');
        this._cleanup(inst);
    }

    // tools/call. Result content blocks map to {type:'text', text}; isError
    // maps to is_error so the loop's tool_result carries it. With the result
    // of a call that succeeded goes `publication` (see _publicationOf) — for
    // the harness, not the model: the tool hands it on apart from the result
    // (tools.js).
    async callTool(serverName, toolName, args) {
        const inst = [...this.instances.values()].find((i) => i.server === serverName);
        // A listing of the instance is under way (issue #16, review rounds
        // 19, 21 and 22): nothing runs on it, and nothing is completed beside
        // the listing — it withdraws for the change it found, in its own
        // step. What is owed is said; nothing owed, the listing is. The count
        // is kept apart from whether the instance owes: a debt of the listing
        // before, settled meanwhile, used to lift the refusal (and before
        // round 19 the instance was closed here, and its listing went on to
        // write its marker). Asked first of all (round 22): an instance whose
        // first listing is under way has no tools yet, and used to be taken
        // for no instance at all — the debt on record was completed beside
        // that listing.
        if (inst && (inst.listing || !inst.tools)) {
            throw this._owedAside(serverName, inst) ? this._owedRefusal(serverName, inst) : relistingRefusal(serverName);
        }
        if (!inst) {
            // No instance of this page: a debt on the record is paid first —
            // or the call refused as one on a running instance would be
            // (issue #16, review round 9) — before the caller is told to
            // list the tools, which starts the server.
            if (await this._settleDebt(serverName)) {
                throw new Error('MCP server ' + serverName + ' not running — call mcp_list_tools first');
            }
            throw this._owedRefusal(serverName);
        }
        // A listing of the instance ended without a word on its tools (issue
        // #16, review round 22, unverified): what it has is vouched for by
        // nobody — the server said its tools changed, and nothing since says
        // what they are. Nothing runs on it: it is closed, and the next
        // mcp_list_tools starts a fresh one. It used to keep its old tools
        // and its old publication, and a call went through on both.
        if (inst.unverified) {
            this._drop(inst);
            throw refusal('MCP server ' + serverName + ' changed its tools since this instance started — call mcp_list_tools again',
                'mcp_instance_stale');
        }
        // A withdrawal still owed — by this instance, or on the record the
        // pages share (issue #16, round 4 ①) — covers this call: the grant it
        // was decided on may be the withdrawn one. It is retried, and the
        // call refused either way; the next one is decided on current rules.
        if (this._owedFor(serverName, inst)) {
            if (await this._settleDebt(serverName, inst)) this._noDebt(inst);
            throw this._owedRefusal(serverName, inst);
        }
        // An instance running the tool set from before a change another page
        // published would execute what the user is no longer asked about —
        // it is closed, and the next mcp_list_tools starts a fresh one.
        if (!this._isPublished(inst)) {
            this._drop(inst);
            throw refusal('MCP server ' + serverName + ' changed its tools since this instance started — call mcp_list_tools again',
                'mcp_instance_stale');
        }
        // The publication this call can vouch for is fixed with the request:
        // what the record shows, settled, for the tool set the instance runs
        // as the request goes out (issue #16, review round 9). A refresh
        // while the request is out (notifications/tools/list_changed) moves
        // the instance on to another publication; what comes back is checked
        // against the one fixed here, and nothing else — read after the
        // call, it was whatever the instance showed by then.
        const publication = this._publicationOf(inst);
        const res = await this._request(inst, 'tools/call', { name: toolName, arguments: args || {} }, CALL_TIMEOUT_MS);
        if (res && res.error) {
            return { content: [{ type: 'text', text: JSON.stringify(res.error) }], is_error: true };
        }
        const result = (res && res.result) || {};
        const content = (result.content || [])
            .filter((b) => b.type === 'text')
            .map((b) => ({ type: 'text', text: String(b.text == null ? '' : b.text) }));
        // A tool the server reports as failed (isError) confirms nothing to
        // remember. Otherwise the publication fixed with the request — if it
        // is still on record for the instance now that the answer is back.
        return {
            content: content.length ? content : [{ type: 'text', text: JSON.stringify(result) }],
            is_error: !!result.isError,
            publication: result.isError ? null : this._stillPublished(inst, publication),
        };
    }

    async closeInstance(instanceId) {
        const inst = this.instances.get(instanceId);
        if (!inst) return;
        try { await this.invoke('agent_mcp_close', { instance_id: instanceId }); } catch (e) { /* best-effort */ }
        this._cleanup(inst);
    }

    async closeAll() {
        for (const id of [...this.instances.keys()]) await this.closeInstance(id);
    }

    _onStdout(inst, text) {
        // The native pump emits one event PER LINE with the newline
        // stripped (omtn_agent pump_stdout) — re-attach '\n' so the line
        // buffer actually emits it. Real-device lesson: without this every
        // response sat in the buffer forever and every MCP request timed
        // out (the test fakes pushed frames WITH newlines, so it was green
        // everywhere except on a real shell).
        const { lines, rest } = feedLineBuffer(
            inst.buffer, text.endsWith('\n') ? text : text + '\n');
        inst.buffer = rest;
        if (inst.buffer.length > MAX_BUFFER_BYTES) {
            // Endless-line guard (m-3): discard the instance rather than let
            // the receive buffer grow unbounded.
            this._failPending(inst, 'MCP server streamed an oversized line');
            this._cleanup(inst);
            return;
        }
        for (const line of lines) {
            let msg = null;
            try { msg = JSON.parse(line); } catch (e) { continue; }
            if (msg.id !== undefined && (msg.result !== undefined || msg.error !== undefined)) {
                const waiter = inst.pending.get(msg.id);
                if (waiter) {
                    inst.pending.delete(msg.id);
                    clearTimeout(waiter.timer);
                    waiter.resolve(msg);
                }
            } else if (msg.method === 'notifications/tools/list_changed' && inst.tools) {
                // Refresh in the background; fingerprint change marks the
                // server for re-confirmation (rug-pull guard). One that fails
                // leaves the instance unverified (_refreshTools): the tools
                // it had are kept, and nothing runs on them.
                this._refreshTools(inst).catch(() => { /* unverified: see _refreshTools */ });
            }
        }
    }

    _request(inst, method, params, timeoutMs) {
        return new Promise((resolve, reject) => {
            const id = this.nextId;
            this.nextId += 1;
            const frame = JSON.stringify({ jsonrpc: '2.0', id, method, params });
            const timeout = timeoutMs || REQUEST_TIMEOUT_MS;
            const timer = setTimeout(() => {
                inst.pending.delete(id);
                reject(new Error('mcp ' + method + ' timeout (' + timeout + 'ms)'));
            }, timeout);
            inst.pending.set(id, { resolve, reject, timer });
            this.invoke('agent_mcp_send', { instance_id: inst.id, line: frame })
                .catch((e) => {
                    inst.pending.delete(id);
                    clearTimeout(timer);
                    reject(e);
                });
        });
    }

    _notify(inst, method, params) {
        const frame = JSON.stringify({ jsonrpc: '2.0', method, params });
        return this.invoke('agent_mcp_send', { instance_id: inst.id, line: frame });
    }

    _failPending(inst, message) {
        for (const [, waiter] of inst.pending) {
            clearTimeout(waiter.timer);
            waiter.reject(new Error(message));
        }
        inst.pending.clear();
    }

    _cleanup(inst) {
        // What it still owes stays owed for its server (issue #16, review
        // round 23, _handOver) — as it leaves the table, once: the instance
        // is removed right after, and is not handed over again.
        if (this.instances.has(inst.id)) this._handOver(inst);
        for (const un of inst.unlisten || []) {
            try { un && un(); } catch (e) { /* ignore */ }
        }
        inst.unlisten = [];
        this.instances.delete(inst.id);
    }
}
