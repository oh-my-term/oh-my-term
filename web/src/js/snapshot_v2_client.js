// ── Snapshot V2 receiver-side arbiter (gitea #8) ─────────────────────────
//
// One instance per terminal entry. Owns EVERYTHING the wire-spec and the
// decision-tables demand of the receiving viewer for TYPE_SNAPSHOT_V2:
//
//   - frame validation (identity, phase/payload agreement, geometry,
//     resource ceilings, defaults_known presence, length arithmetic)
//   - the recovery state machine (Idle/Dirty/Requested/Delivering/
//     Backoff/Degraded with PartialShown, dirtyGen/coveredGen/replayGen
//     accounting — decision-tables §3.1)
//   - the write barrier: drain the old xterm write, then ONE
//     clear+reset+payload+modes write; the write callback is the physical
//     drain proof (END/ACK alone settle nothing)
//   - mode restoration from BEGIN.modes — the actual fix for the #8 family:
//     legacy replay's term.reset() wiped DEC private modes and the ring
//     bytes never re-carried them; here the modes ride the transaction
//     metadata and are re-asserted explicitly after the payload.
//
// Legacy snapshots (TYPE_SNAPSHOT_BEGIN + output frames) stay owned by
// TerminalSnapshotReplay until a valid V2 BEGIN confirms the capability
// (X3: before that confirmation this viewer keeps accepting legacy).

const MAX_PAYLOAD = 16 * 1024 * 1024; // wire-spec §4: single payload ≤ 16 MiB
const MAX_CHUNK = 64 * 1024;          // single CHUNK.data ≤ 64 KiB
const MAX_CHUNKS = 256;               // chunk_count ≤ 256
const REQUEST_DEADLINE_MS = 4000;     // no BEGIN by then → Backoff
const TX_DEADLINE_MS = 6000;          // BEGIN accepted → full delivery (chunks+END+hash) by then
const MAX_TX_LIVE_BUFFER = 4 * 1024 * 1024; // live bytes held during a transaction
const MAX_AUTO_ATTEMPTS = 3;          // per dirty generation, then Degraded (manual refresh still works)
const MAX_COLS = 4096, MAX_ROWS = 4096; // local geometry capacity before xterm allocates

const enc = new TextEncoder();

// DEC private-mode restore bytes for SnapshotModesV2 — the FINAL state,
// both sets AND resets (round-1 F02). The holder's normalized payload
// carries its own vt100 mode prefix which can DISAGREE with the tracker's
// end state (probe: `?1000h ?1002l` leaves the prefix saying ?1000h while
// the true mode is NONE), so the tail must assert every axis explicitly.
//
// Round-2 R01: xterm treats ANY reset in the mouse-PROTOCOL family
// (9/1000/1002/1003) as clearing the protocol, and any reset in the
// ENCODING family (1006/1016) as back to DEFAULT — so a per-member
// h/l interleave ("?1000h ?1002l") wipes the member it just armed. Each
// exclusive family must RESET ALL MEMBERS FIRST, then set the target.
function modeTailBytes(modes) {
    if (!modes) return [];
    const parts = [];
    const set = (num, on) => parts.push(enc.encode(`\x1b[?${num}${on ? 'h' : 'l'}`));
    // mouse protocol family: NONE/X10/VT200/DRAG/ANY → 9/1000/1002/1003
    set(9, false); set(1000, false); set(1002, false); set(1003, false);
    if (modes.mouseProtocol === 1) set(9, true);
    else if (modes.mouseProtocol === 2) set(1000, true);
    else if (modes.mouseProtocol === 3) set(1002, true);
    else if (modes.mouseProtocol === 4) set(1003, true);
    // encoding family: DEFAULT/SGR/SGR_PIXELS → 1006/1016
    set(1006, false); set(1016, false);
    if (modes.mouseEncoding === 1) set(1006, true);
    else if (modes.mouseEncoding === 2) set(1016, true);
    set(1004, modes.focus === true);
    set(1, modes.appCursor === true);
    // DECKPAM/DECKPNM: application keypad is ?66 (NOT 667 — round-1 F02
    // probe: xterm ignores ?667 for applicationKeypadMode).
    set(66, modes.appKeypad === true);
    set(2004, modes.bracketedPaste === true);
    return parts;
}

function enterAltScreenBytes() {
    return enc.encode('\x1b[?1049h');
}

function randomBytes(n) {
    const out = new Uint8Array(n);
    const rng = globalThis.crypto?.getRandomValues?.bind(globalThis.crypto);
    if (rng) {
        rng(out);
    } else {
        // Deterministic-enough fallback for sandboxes without Web Crypto:
        // these ids only need uniqueness within a session, not secrecy.
        for (let i = 0; i < n; i += 1) out[i] = Math.floor(Math.random() * 256);
    }
    return out;
}

function bytesEqual(a, b) {
    if (!a || !b || a.length !== b.length) return false;
    let diff = 0;
    for (let i = 0; i < a.length; i += 1) diff |= a[i] ^ b[i];
    return diff === 0;
}

async function sha256(bytes) {
    const digest = await crypto.subtle.digest('SHA-256', bytes);
    return new Uint8Array(digest);
}

// Round-1 F11 / round-2 R08+R09 / round-3 N01 / round-4 Q09+Q10+Q11:
// protobufjs merges duplicated wire fields silently, so a body carrying
// two BEGIN oneof members decodes as "the last one" and the duplicate
// evidence vanishes. A raw walk rejects — with PER MESSAGE rules:
//   - duplicate checks apply ONLY to fields KNOWN to the schema (Q11:
//     unknown extension fields may legally repeat — the wire-spec lets
//     forward-compat extensions through; protobufjs skips them)
//   - the payload oneof family (4..7) counts only on the Frame level
//   - EVERY payload message gets its known-singular scan (Q10: CHUNK's
//     index/total_len/data and END's lengths/digest used to ride through
//     with "last value wins")
//   - partial_reason (BEGIN field 13) is repeated — legal twice
// Varints stay bounded (R09). The Frame scan also records how many
// identity (field 3) occurrences it saw and whether that submessage was
// CLEAN, so the caller can attribute a malformed frame to OUR request
// only when the identity is provably unambiguous (Q09: an early conflict
// elsewhere must not launder a foreign-then-own identity merge).
const FRAME_KNOWN_SINGULAR = new Set([1, 2, 3]);    // version/phase/identity
const IDENTITY_KNOWN = new Set([1, 2, 3, 4, 5, 6, 7]);
const BEGIN_KNOWN = new Set([1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27]);
const BEGIN_REPEATED_FIELDS = new Set([13]);        // partial_reason
const MODES_KNOWN = new Set([1, 2, 3, 4, 5, 6, 7]);
const WRAPPER_KNOWN = new Set([1]);                 // BoolValue.value
const CHUNK_KNOWN = new Set([1, 2, 3]);
const END_KNOWN = new Set([1, 2, 3]);
const ABORT_KNOWN = new Set([1]);
const V2_ONEOF_FAMILY = new Set([4, 5, 6, 7]);      // Frame: begin/chunk/end/abort
// Applied-settle auto-chain throttle (codex r2 P1): one follow-up round
// per half second — every round delivered real progress, so the chain is
// legitimate, but a loss storm must not translate into a request storm.
const REMAINING_ROUND_DELAY_MS = 500;

function scanWireFields(bytes, where, opts = {}) {
    let i = 0;
    const seen = new Set();
    let oneofMembers = 0;
    while (i < bytes.length) {
        let tag = 0n, shift = 0n, b, tagBytes = 0;
        do {
            if (i >= bytes.length) return where; // truncated tag
            if (++tagBytes > 5) return where;    // >32-bit field numbers
            b = bytes[i++];
            tag |= BigInt(b & 0x7f) << shift;
            shift += 7n;
        } while (b & 0x80);
        const fieldNo = Number(tag >> 3n);
        const wireType = Number(tag & 7n);
        if (fieldNo === 0) return where;
        // Count identity occurrences BEFORE the duplicate early-exit: a
        // second field 3 aborts the walk at the dup check, and the count
        // is exactly what tells the caller the identity is ambiguous
        // (Q09: foreign-then-own merges decode as "own").
        if (opts.countIdentity === true && fieldNo === 3) opts.identitySeen.n += 1;
        const known = opts.known?.has(fieldNo) === true;
        if (known) {
            const repeated = opts.repeated?.has(fieldNo) === true;
            if (!repeated && seen.has(fieldNo)) return where;
            seen.add(fieldNo);
        }
        if (opts.oneofFamily === true && V2_ONEOF_FAMILY.has(fieldNo)) oneofMembers += 1;
        const readVarint = () => {
            let v = 0n, s2 = 0n, n = 0;
            do {
                if (i >= bytes.length) return null;
                if (++n > 10) return null; // >64-bit: malformed
                b = bytes[i++];
                v |= BigInt(b & 0x7f) << s2;
                s2 += 7n;
            } while (b & 0x80);
            return v;
        };
        let sub = null;
        if (wireType === 0) {
            if (readVarint() === null) return where;
        } else if (wireType === 2) {
            const v = readVarint();
            if (v === null) return where;
            const len = Number(v);
            if (len > bytes.length - i) return where;
            sub = bytes.subarray(i, i + len);
            i += len;
        } else if (wireType === 5) {
            i += 4;
        } else if (wireType === 1) {
            i += 8;
        } else {
            return where; // groups/unknown wire types: reject
        }
        if (i > bytes.length) return where;
        if (sub !== null && opts.submessageSchemas?.[fieldNo]) {
            const subWhere = opts.submessageSchemas[fieldNo](sub);
            if (subWhere !== null) return subWhere;
        }
    }
    return (opts.oneofFamily === true && oneofMembers > 1) ? 'top' : null;
}

/** Frame-level scan. Returns null when clean, else
 *  { where, identitySeen, identityClean } for attribution (Q09). */
function scanForDuplicateFields(bytes) {
    const identitySeen = { n: 0 };
    let identityClean = true;
    const where = scanWireFields(bytes, 'top', {
        known: FRAME_KNOWN_SINGULAR,
        oneofFamily: true,
        countIdentity: true,
        identitySeen,
        submessageSchemas: {
            3: (sub) => {
                const r = scanWireFields(sub, 'identity', { known: IDENTITY_KNOWN });
                if (r !== null) identityClean = false;
                return r;
            },
            4: (sub) => scanWireFields(sub, 'begin', {
                known: BEGIN_KNOWN,
                repeated: BEGIN_REPEATED_FIELDS,
                submessageSchemas: {
                    9: (s2) => scanWireFields(s2, 'defaults_known', { known: WRAPPER_KNOWN }),
                    19: (s2) => scanWireFields(s2, 'modes', { known: MODES_KNOWN }),
                },
            }),
            5: (sub) => scanWireFields(sub, 'chunk', { known: CHUNK_KNOWN }),
            6: (sub) => scanWireFields(sub, 'end', { known: END_KNOWN }),
            7: (sub) => scanWireFields(sub, 'abort', { known: ABORT_KNOWN }),
        },
    });
    return where === null ? null : { where, identitySeen: identitySeen.n, identityClean };
}

function concat(chunks) {
    let total = 0;
    for (const c of chunks) total += c.length;
    const out = new Uint8Array(total);
    let off = 0;
    for (const c of chunks) { out.set(c, off); off += c.length; }
    return out;
}

export class SnapshotV2Client {
    /**
     * @param {string} sessionId
     * @param {Object} deps — terminal-app surface:
     *   getEntry()            → the terminal entry (term, snapshotReplay, …)
     *   viewerId()            → Uint8Array(32) or null (SHA-256 of the
     *                           authenticated viewer pubkey)
     *   sourceId()            → Uint8Array(32) or null (SHA-256 of the
     *                           authenticated device/omtc pubkey)
     *   connGen()             → Uint8Array(16) for the live connection
     *   sendRequest(maxBytes, viewerId, connGen, reqId) → boolean
     *   onPartialShown(meta)  → Recovery notice + loading sync
     *   onLegacyAnswer()      → holder answered legacy for a V2 request
     *   record(event, extra)  → diagnostics
     */
    constructor(sessionId, deps) {
        this.sessionId = sessionId;
        this.deps = deps;
        this.state = 'idle';          // idle|dirty|requested|delivering|degraded
        this.dirtyGen = 0;
        this.coveredGen = 0;
        this.v2Confirmed = false;     // first valid BEGIN accepted (X3)
        this.capability = null;       // {sourceId, holderGen} once confirmed
        this.pending = null;          // {reqId, connGen, timer}
        this.tx = null;               // the Delivering transaction
        this.attempts = 0;            // automatic attempts since the last progress (F12/R07)
        this.lastFailure = null;
        this.parked = false;          // budget exhausted → Degraded, manual refresh exits (N06/N07)
        this.everDelivered = false;   // round-4 Q01: a confirmed session that has NEVER safely shown must hold live
        this.backoffTimer = null;     // round-4 Q02: bounded auto-retry after a failure
        this.heldLive = [];           // round-3 N02: bounded live hold between failure and recovery
        this.heldLiveBytes = 0;
        this.disposed = false;
        // Codex r2 P1-6: sticky per-CONNECTION format verdict — a session
        // the holder answered raw-no-v2-snapshot for keeps serving legacy
        // until the connection dies (noteConnectionLost re-opens the
        // negotiation; probing V2 again every manual refresh would loop).
        this.formatDowngraded = false;
        this.remainingTimer = null;
    }

    // ── public surface ─────────────────────────────────────────────────

    /** A delivery-loss event: p2p overflow, ws drop, watchdog… The next
     *  recovery request will re-snapshot from a fresh generation. */
    markDirty(reason) {
        if (this.disposed) return;
        this.dirtyGen += 1;
        if (this.state === 'delivering') {
            // decision-tables: delivery-time loss voids the in-flight
            // transaction; its late END/chunks must not touch the new gen.
            this._failTransaction('delivery-time-loss');
        }
        if (this.state === 'idle' || this.state === 'degraded') this.state = 'dirty';
        this.deps.record?.('v2-dirty', { reason, dirtyGen: this.dirtyGen });
    }

    /** The connection died: everything bound to its generation is void
     *  (round-1 F10, round-2 R06) — pending requests, a delivering
     *  transaction, AND the capability verdict (the wire-spec cache key
     *  includes viewer_conn_gen: a new connection re-negotiates from
     *  scratch; X3 lets legacy flow again until a fresh valid BEGIN). */
    noteConnectionLost() {
        if (this.disposed) return;
        this._cancelPending('connection-lost');
        if (this.state === 'delivering' || this.state === 'requested') this._failTransaction('connection-lost');
        this.v2Confirmed = false;
        this.capability = null;
        // Round-3 N07: a new connection is a fresh recovery process —
        // the attempt budget must not survive it, or one bad stretch
        // parks the session across every future reconnect.
        this.attempts = 0;
        this.parked = false;
        this.lastFailure = null;
        if (this.backoffTimer) { clearTimeout(this.backoffTimer); this.backoffTimer = null; }
        if (this.remainingTimer) { clearTimeout(this.remainingTimer); this.remainingTimer = null; }
        // A new connection renegotiates from scratch — the old one's raw
        // verdict does not carry over (a holder restart may serve V2 fine).
        this.formatDowngraded = false;
        // Round-4 Q01: the new connection must re-earn the safe display.
        this.everDelivered = false;
        // Round-3 N02: the held live bytes belonged to a stream that no
        // longer exists — the new connection re-syncs from scratch.
        this.heldLive = [];
        this.heldLiveBytes = 0;
        if (this.state !== 'delivering') this.state = this.dirtyGen > this.coveredGen ? 'dirty' : 'idle';
        this.deps.onConnectionLost?.();
    }

    /** Recovery entry point (replaces the legacy scheduling for V2-capable
     *  sessions). Returns 'v2' | 'legacy' — the caller keeps its legacy
     *  path for the latter (pre-confirmation or legacy holder). */
    request(reason, maxBytes = 256 * 1024) {
        if (this.disposed) return 'legacy';
        if (this.formatDowngraded) return 'legacy';
        const viewerId = this.deps.viewerId?.();
        const connGen = this.deps.connGen?.();
        if (!viewerId || !connGen) return 'legacy';
        // Round-1 F10: a pending request bound to a DIFFERENT connection
        // generation is stale — cancel it, never merge across connections.
        // The state must leave 'requested' too, or the merge branch below
        // would swallow the new request without ever sending it.
        if (this.pending && !bytesEqual(this.pending.connGen, connGen)) {
            this._cancelPending('stale-conn-gen');
            this.state = this.dirtyGen > this.coveredGen ? 'dirty' : 'idle';
        }
        // Round-1 F05: a delivering transaction past its deadline is stuck
        // (holder try_send loss, missing END) — void it so a manual refresh
        // can always take a FRESH transaction.
        if (this.state === 'delivering' && this.tx && this.tx.deadlineAt <= Date.now()) {
            this._failTransaction('tx-deadline-stuck');
            this.state = this.dirtyGen > this.coveredGen ? 'dirty' : 'idle';
        }
        if (this.state === 'requested' || this.state === 'delivering') {
            // Same-generation in-flight merge: the pending request already
            // covers this dirty generation (holder is single-in-flight).
            return 'v2';
        }
        // Round-1 F12 / round-2 R07 / round-3 N06+N07: the attempt budget
        // belongs to the RECOVERY PROCESS — consumed by automatic
        // attempts, reset only by PROGRESS (a successful physical
        // delivery), a user action, or a reconnected device. When it runs
        // out:
        //   - V2-confirmed session → 'v2-parked': V2 owns it, the caller
        //     must NOT fall back to legacy (our own isolation filter would
        //     drop that answer while recovery flags wait on it). The
        //     parked transition SETTLES the attach lifecycle through
        //     onPartialShown so nothing waits on a response that will
        //     never come, and the recovery notice offers the manual
        //     exit.
        //   - NOT yet confirmed (old holder answered legacy all along —
        //     the X3 window) → 'legacy': the caller's compat refresh
        //     keeps working; only the pointless V2 probing stops.
        const restartRecovery = reason === 'manual-refresh' || reason === 'foreign-size-recover'
            || (this.parked && reason === 'device-reconnected');
        if (restartRecovery) {
            this.attempts = 0;
            this.parked = false;
            if (this.backoffTimer) { clearTimeout(this.backoffTimer); this.backoffTimer = null; }
        }
        if (this.attempts >= MAX_AUTO_ATTEMPTS) {
            const wasParked = this.parked;
            this.parked = true;
            this.state = 'degraded';
            this.deps.record?.('v2-attempt-budget-exhausted', { dirtyGen: this.dirtyGen });
            if (!wasParked && this.v2Confirmed) {
                // One settle per parking, not per suppressed call.
                this.deps.onPartialShown?.({
                    partialReason: ['attempt-budget-exhausted'],
                    parked: true,
                });
            }
            return this.v2Confirmed ? 'v2-parked' : 'legacy';
        }
        this.parked = false;
        const reqId = randomBytes(16);
        // Deadline arming (fixplan P2): the send queue is ASYNC — with a
        // settle-aware sendRequest (5th param) the response deadline arms
        // only when the transport ACCEPTED the frame, and a drop (false)
        // ends the request immediately. A queue-wait cap (2× the response
        // deadline) bounds a settle that never comes. Legacy 4-arg
        // sendRequests keep the arm-at-enqueue behavior.
        const sendFn = this.deps.sendRequest;
        const settleAware = typeof sendFn === 'function' && sendFn.length >= 5;
        const pending = {
            reqId, connGen,
            // r2 N2 (decision-tables :93): the covered generation is
            // CLAIMED at request scheduling — a loss landing while the
            // request was in flight stays dirty and schedules the next
            // round; it must never be swallowed by the callback reading
            // the LATEST dirtyGen.
            claimedDirtyGen: this.dirtyGen,
            timer: null,
            queueTimer: null,
        };
        const onSettled = settleAware ? (ok, why) => {
            if (this.pending !== pending) return; // superseded
            if (this.disposed) return;            // review2 N1: late settle after dispose
            if (ok) {
                if (pending.queueTimer) { clearTimeout(pending.queueTimer); pending.queueTimer = null; }
                if (!pending.timer) {
                    pending.timer = setTimeout(() => this._requestDeadline(pending), REQUEST_DEADLINE_MS);
                }
                return;
            }
            this._clearPendingTimer();
            this.pending = null;
            this.deps.record?.('v2-send-failed', { why });
            this._toBackoff('send-failed:' + why);
        } : null;
        this.pending = pending; // before send: a synchronous settle must see it
        // A confirmed session can't use the legacy reply. Include local
        // send failures in its budget so a blocked queue can't retry forever.
        const confirmed = this.v2Confirmed;
        if (confirmed) this.attempts += 1;
        const sent = sendFn?.(maxBytes, viewerId, connGen, reqId, onSettled);
        if (sent !== true) {
            // Either a plain sync refusal, or the sendFn already ran a
            // synchronous settle(false) (pending dropped, backoff armed).
            if (this.pending === pending) {
                this._clearPendingTimer();
                this.pending = null;
                if (confirmed) this._toBackoff('send-refused');
            }
            return confirmed ? 'v2' : 'legacy';
        }
        if (this.pending !== pending) {
            // A SYNCHRONOUS settle(false) ended the request during send:
            // state already went to backoff — 'requested' must not
            // resurrect it. Backoff owns recovery for a confirmed session.
            return 'v2';
        }
        if (!confirmed) this.attempts += 1;
        this.state = 'requested';
        if (settleAware) {
            // A synchronous settle(true) already armed the response
            // deadline inside the send — the queue cap would only
            // duplicate it.
            if (!pending.timer) {
                pending.queueTimer = setTimeout(() => {
                    if (this.pending !== pending || pending.timer) return;
                    this._clearPendingTimer();
                    this.pending = null;
                    this.deps.record?.('v2-send-queue-timeout', {});
                    this._toBackoff('send-queue-timeout');
                }, REQUEST_DEADLINE_MS * 2);
            }
        } else {
            pending.timer = setTimeout(() => this._requestDeadline(pending), REQUEST_DEADLINE_MS);
        }
        // this.pending already holds `pending` (set before send).
        this.deps.record?.('v2-request', { reason, reqId: [...reqId].map(b => b.toString(16).padStart(2, '0')).join('') });
        return 'v2';
    }

    /** One validated E2E-decrypted frame (msg.type === 'snapshot_v2'). */
    handleFrame(msg) {
        if (this.disposed) return;
        const frame = msg?._snapshotV2;
        if (!frame) {
            this.deps.record?.('v2-frame-dropped', { why: 'decode-failed' });
            return;
        }
        if (frame.version !== 2) {
            this.deps.record?.('v2-frame-dropped', { why: 'version', version: frame.version });
            return;
        }
        // Round-1 F11 / round-2 R08 / round-3 N01+N08: the wire-level
        // duplicate-field scan runs BEFORE the decoded frame is trusted —
        // protobufjs merges repeated fields, so a body carrying two
        // members of the oneof would decode as "the last one" and the
        // evidence would vanish. A malformed frame only cancels OUR
        // pending when its identity is itself unambiguous AND fully
        // attributable to this request — a dup inside identity leaves the
        // decoded values untrustworthy, and a foreign frame must never
        // touch our negotiation.
        if (msg._snapshotV2Raw) {
            const dup = scanForDuplicateFields(msg._snapshotV2Raw);
            if (dup !== null) {
                this.deps.record?.('v2-frame-dropped', { why: 'duplicate-fields', ...dup });
                const badIdent = msg._snapshotV2.identity || {};
                const pending = this.pending;
                const mine = this.deps.viewerId?.();
                const trustedSource = this.deps.sourceId?.();
                const badViewer = new Uint8Array(badIdent.viewerId || []);
                const badSource = new Uint8Array(badIdent.sourceId || []);
                // Round-4 Q09: attribution needs the identity PROVABLY
                // unambiguous — exactly ONE occurrence at the top level,
                // its own submessage clean — AND both trust anchors
                // actually present (a missing cache must not degrade into
                // "match anything"). Anything less: drop the frame, leave
                // the pending to its own deadline.
                if (pending && dup.identitySeen === 1 && dup.identityClean === true
                    && mine && trustedSource
                    && badIdent.sid === (this.deps.wireSessionId?.() || this.sessionId)
                    && bytesEqual(badViewer, mine)
                    && bytesEqual(badSource, trustedSource)
                    && new Uint8Array(badIdent.holderGen || []).length === 16
                    && bytesEqual(new Uint8Array(badIdent.reqId || []), pending.reqId)
                    && bytesEqual(new Uint8Array(badIdent.viewerConnGen || []), pending.connGen)) {
                    this._cancelPending('duplicate-fields-own-request');
                    this._toBackoff('duplicate-fields');
                }
                return;
            }
        }
        // protobufjs decodes oneofs FLAT: the active member sits directly
        // on the frame (frame.begin / frame.chunk / …) and the virtual
        // `payload` getter returns the active member's NAME (string).
        const phase = frame.phase;
        const kind = frame.begin ? 'begin' : frame.chunk ? 'chunk' : frame.end ? 'end' : frame.abort ? 'abort' : null;
        if (!kind) {
            this.deps.record?.('v2-frame-dropped', { why: 'empty-payload' });
            return;
        }
        // Phase/payload agreement (wire-spec §4: phase must be known AND
        // correspond to the oneof). The oneof-name string doubles as a
        // redundant cross-check when protobufjs exposes it.
        const phaseNum = Number(phase || 0);
        // SnapshotPhaseV2: 0 unspecified, 1 BEGIN_META, 2 CHUNK, 3 END, 4 ABORT
        if ((phaseNum === 1) !== (kind === 'begin')
            || (phaseNum === 2) !== (kind === 'chunk')
            || (phaseNum === 3) !== (kind === 'end')
            || (phaseNum === 4) !== (kind === 'abort')
            || phaseNum === 0) {
            this.deps.record?.('v2-frame-dropped', { why: 'phase-payload-mismatch', phase: phaseNum, kind });
            return;
        }
        const ident = frame.identity || {};
        if (ident.sid !== (this.deps.wireSessionId?.() || this.sessionId)) {
            this.deps.record?.('v2-frame-dropped', { why: 'sid' });
            return;
        }
        const viewerId = new Uint8Array(ident.viewerId || []);
        const mine = this.deps.viewerId?.();
        // Round-2 R08: the viewer identity is MANDATORY, not best-effort —
        // a missing/short viewer_id must not slip past an only-when-it-
        // matches filter and reach the state machine.
        if (viewerId.length !== 32 || (mine && !bytesEqual(viewerId, mine))) {
            if (mine && viewerId.length === 32) {
                // Foreign viewer's transaction: normal transport confirmation
                // only — never reset/write, never touch our state machine.
                this.deps.record?.('v2-foreign-transaction', {});
            } else {
                this.deps.record?.('v2-frame-dropped', { why: 'viewer-id' });
            }
            return;
        }
        const sourceId = new Uint8Array(ident.sourceId || []);
        const trustedSource = this.deps.sourceId?.();
        if (trustedSource && (sourceId.length !== 32 || !bytesEqual(sourceId, trustedSource))) {
            this.deps.record?.('v2-frame-dropped', { why: 'source-id' });
            return;
        }
        const holderGen = new Uint8Array(ident.holderGen || []);
        if (holderGen.length !== 16) {
            this.deps.record?.('v2-frame-dropped', { why: 'holder-gen' });
            return;
        }
        if (kind === 'begin') {
            this._handleBegin(frame, ident, frame.begin, sourceId, holderGen);
        } else if (kind === 'chunk') {
            this._handleChunk(frame, ident, frame.chunk);
        } else if (kind === 'end') {
            this._handleEnd(frame, ident, frame.end);
        } else {
            this._handleAbort(frame, ident, frame.abort);
        }
    }

    dispose() {
        this.disposed = true;
        this._clearPendingTimer();
        // Void the pending too (review2 N1): a request still awaiting
        // encrypt/P2P routing at dispose time would otherwise let its
        // LATE settle(true) pass the `this.pending !== pending` check
        // and re-arm the deadline timer of a disposed client — a zombie
        // reference plus post-dispose deadline records.
        this.pending = null;
        if (this.backoffTimer) { clearTimeout(this.backoffTimer); this.backoffTimer = null; }
        if (this.remainingTimer) { clearTimeout(this.remainingTimer); this.remainingTimer = null; }
        this._failTransaction('dispose');
    }

    // ── frame handlers ─────────────────────────────────────────────────

    _handleBegin(frame, ident, begin, sourceId, holderGen) {
        const viewerConnGen = new Uint8Array(ident.viewerConnGen || []);
        const pending = this.pending;
        // Round-2 R06: the BEGIN must answer the pending request AND that
        // request must still belong to the CURRENT connection — a direct
        // connection swap (no reconnect hook) leaves a stale pending whose
        // connGen matches an old generation.
        const currentConnGen = this.deps.connGen?.() || null;
        if (!pending || !bytesEqual(new Uint8Array(ident.reqId || []), pending.reqId)
            || !bytesEqual(viewerConnGen, pending.connGen)
            || (currentConnGen && !bytesEqual(pending.connGen, currentConnGen))) {
            // Not our outstanding request (late BEGIN after timeout, or a
            // replayed transaction) — ignore, keep dirty.
            this.deps.record?.('v2-begin-dropped', { why: 'request-mismatch' });
            return;
        }
        // Metadata validation. Everything rejects the TRANSACTION — never a
        // mid-transaction downgrade to legacy (wire-spec §4). Round-1 F12:
        // a rejection must also TERMINATE the pending request (timer and
        // all), or a later BEGIN with the same reqId reopens it.
        const reject = (why, extra = {}) => {
            this.deps.record?.('v2-begin-rejected', { why, ...extra });
            this._cancelPending('begin-rejected');
            this._toBackoff('begin-rejected:' + why);
        };
        const cols = Number(begin.cols || 0), rows = Number(begin.rows || 0);
        if (!Number.isInteger(cols) || cols <= 0 || cols > MAX_COLS
            || !Number.isInteger(rows) || rows <= 0 || rows > MAX_ROWS) {
            return reject('geometry');
        }
        // Round-1 F11: unknown kinds never deliver (NORMALIZED=1 is the
        // only kind the M3 holder emits; RAW is reserved).
        if (![1, 2].includes(Number(begin.kind || 0))) return reject('kind');
        const total = Number(begin.totalLen || 0);
        const prefixLen = Number(begin.prefixLen || 0);
        const bodyLen = Number(begin.bodyLen || 0);
        const contLen = Number(begin.continuationLen || 0);
        const chunkCount = Number(begin.chunkCount || 0);
        if (total > MAX_PAYLOAD || prefixLen + bodyLen + contLen !== total) {
            return reject('lengths', { total, prefixLen, bodyLen, contLen });
        }
        if (total === 0 ? chunkCount !== 0 : (chunkCount < 1 || chunkCount > MAX_CHUNKS)) {
            return reject('chunk-count', { total, chunkCount });
        }
        // Round-1 F11: the wrapper decodes as {value} — read THROUGH it;
        // comparing the wrapper object itself never matched.
        const defaultsKnown = begin.defaultsKnown;
        if (defaultsKnown === null || defaultsKnown === undefined) {
            return reject('defaults-known-absent');
        }
        const modes = begin.modes || null;
        if (!modes) return reject('modes-absent');
        if (![1, 2].includes(Number(modes.activeBuffer || 0))) return reject('active-buffer');
        if (![0, 1, 2, 3, 4].includes(Number(modes.mouseProtocol || 0))
            || ![0, 1, 2].includes(Number(modes.mouseEncoding || 0))) {
            return reject('mouse-enum');
        }
        if (defaultsKnown.value === true) {
            // all-defaults confirmed yet a non-default mode field — reject
            // the metadata (wire-spec §6 defaults table; same full-field
            // conjunction the holder-side validator enforces).
            const allDefault = Number(modes.activeBuffer) === 1
                && Number(modes.mouseProtocol) === 0
                && Number(modes.mouseEncoding) === 0
                && modes.focus !== true
                && modes.appCursor !== true
                && modes.appKeypad !== true
                && modes.bracketedPaste !== true;
            if (!allDefault) return reject('defaults-conflict');
        }
        // Round-1 F11: a transaction whose holder did NOT cut at a safe
        // boundary must never reach reset/write — partial does not relax
        // the safe-cut hard gate (contract C2.1).
        if (begin.safeBoundary !== true) {
            return reject('unsafe-boundary');
        }
        if (begin.fullEligible === true) {
            // Receiver-side axis mirror (Rust snapshot_v2.rs:238, r2 N5):
            // a full claim contradicting ANY declared axis is malformed
            // metadata — TERMINATE the transaction, never consume it as a
            // downgraded partial. This is a different failure family from
            // an honest full claim the local decoder cannot authenticate.
            const contra = [];
            if (Number(begin.kind) !== 1) contra.push('kind');
            if (begin.safeBoundary !== true) contra.push('safe-boundary');
            if (begin.trackerTrusted !== true) contra.push('tracker-trusted');
            if (begin.screenPoisoned === true) contra.push('screen-poisoned');
            if (begin.trustedBaseline !== true) contra.push('trusted-baseline');
            if (begin.bodyTruncated === true) contra.push('body-truncated');
            if (begin.continuationComplete !== true) contra.push('continuation-complete');
            if (begin.decoderEquivalenceVerified !== true) contra.push('decoder-unverified');
            if (begin.attrsSupported !== true) contra.push('attrs-supported');
            if (begin.wrapRestorable !== true) contra.push('wrap-restorable');
            if (begin.modesRestorable !== true) contra.push('modes-restorable');
            if (contra.length) {
                return reject('full-claim-contradictory:' + contra.join(','), { axes: contra.join(',') });
            }
            // Honest full claim, LOCAL decoder gate: the shipped bundle's
            // N12 fix marker is the only thing that can authenticate the
            // sender's equivalence claim here. Without it the delivery
            // proceeds as PARTIAL, never Applied.
            if (!globalThis.__OMT_XTERM_UTF8_INTERIM_FIXED__) {
                this.deps.record?.('v2-full-claim-unauthenticated', {});
            }
        }
        const snapshotId = new Uint8Array(ident.snapshotId || []);
        if (snapshotId.length !== 16 || snapshotId.every(b => b === 0)) {
            return reject('snapshot-id');
        }
        // Registration — the first valid BEGIN also confirms the V2
        // capability and binds the cache key (wire-spec §2).
        this._clearPendingTimer();
        this.pending = null;
        this.v2Confirmed = true;
        this.parked = false;
        this.capability = { sourceId, holderGen };
        this.state = 'delivering';
        // Round-3 N05: the arbiter owns the terminal from REGISTRATION,
        // not from the write — a legacy replay timer still armed from the
        // X3 window used to reset/write the screen mid-transaction (its
        // dispose cancels timers without settling). _failTransaction
        // revives it (tx.disposedLegacyReplay) when the tx dies.
        const entryNow = this.deps.getEntry?.();
        if (entryNow && !entryNow.disposed && entryNow.snapshotReplay
            && entryNow.snapshotReplay.phase !== 'disposed') {
            entryNow.snapshotReplay.dispose?.();
        }
        // Round-3 N02: bytes held from a FAILED recovery are covered by
        // this snapshot (its cut point is later than everything held) —
        // they die here, never replayed on top of the fresh state.
        this.heldLive = [];
        this.heldLiveBytes = 0;
        this.tx = {
            snapshotId,
            reqId: pending.reqId,
            connGen: pending.connGen,
            // r2 N2: the generation this transaction may clear — fixed at
            // request scheduling, handed over by the BEGIN.
            claimedDirtyGen: pending.claimedDirtyGen ?? this.dirtyGen,
            // M5: full reaches Applied only when the receiver-side mirror
            // passed AND the local decoder carries the certified N12 fix.
            fullLocalOk: begin.fullEligible === true
                && globalThis.__OMT_XTERM_UTF8_INTERIM_FIXED__ === true,
            sourceId,
            holderGen,
            begin,
            modes,
            cols, rows,
            total, prefixLen, bodyLen, contLen, chunkCount,
            received: new Array(chunkCount).fill(null),
            receivedLen: 0,
            seenChunks: 0,
            // Round-1 F05: the delivery deadline covers chunks+END+hash —
            // a lost frame no longer occupies the transaction forever.
            deadlineAt: Date.now() + TX_DEADLINE_MS,
            deadlineTimer: setTimeout(() => this._txDeadline(), TX_DEADLINE_MS),
            // Round-1 F04: live bytes held during THIS transaction belong to
            // it — a voided transaction's buffer dies with it.
            liveBuffer: [],
            // Round-3 N05: whether THIS registration disposed the legacy
            // replay (so a later failure can revive it).
            disposedLegacyReplay: !!(entryNow && entryNow.snapshotReplay
                && entryNow.snapshotReplay.phase === 'disposed'),
        };
        this.deps.record?.('v2-begin', {
            snapshotId: [...snapshotId].map(b => b.toString(16).padStart(2, '0')).join(''),
            total, chunkCount, safeBoundary: begin.safeBoundary === true,
            partialReason: (begin.partialReason || []).join(','),
        });
    }

    _handleChunk(frame, ident, chunk) {
        const tx = this.tx;
        if (!tx) return; // chunk without our BEGIN: transport-only
        // Round-1 F10: the FULL transaction identity must match — snapshot
        // id alone let a swapped reqId/connGen/holderGen through.
        if (!this._identMatchesTx(ident, tx)) {
            this.deps.record?.('v2-chunk-dropped', { why: 'identity' });
            return;
        }
        const idx = Number(chunk.chunkIndex || 0);
        const data = chunk.data ? new Uint8Array(chunk.data) : new Uint8Array(0);
        if (!(idx >= 0 && idx < tx.chunkCount) || tx.received[idx]) {
            return this._chunkFailure('chunk-index', { idx });
        }
        // Round-1 F11: chunk_index continuity — exactly the next expected
        // index, not merely "any unfilled slot".
        if (idx !== tx.seenChunks) {
            return this._chunkFailure('chunk-order', { idx, expected: tx.seenChunks });
        }
        if (data.length === 0 || data.length > MAX_CHUNK) {
            return this._chunkFailure('chunk-data', { idx, len: data.length });
        }
        if (Number(chunk.totalLen || 0) !== tx.total) {
            return this._chunkFailure('total-len', { idx });
        }
        tx.received[idx] = data;
        tx.receivedLen += data.length;
        tx.seenChunks += 1;
        // Progress extends the delivery deadline (a slow-but-alive stream
        // must not die mid-transaction; a dead one stops extending).
        this._armTxDeadline(tx);
    }

    _identMatchesTx(ident, tx) {
        return bytesEqual(new Uint8Array(ident.snapshotId || []), tx.snapshotId)
            && bytesEqual(new Uint8Array(ident.reqId || []), tx.reqId)
            && bytesEqual(new Uint8Array(ident.viewerConnGen || []), tx.connGen)
            && bytesEqual(new Uint8Array(ident.sourceId || []), tx.sourceId)
            && bytesEqual(new Uint8Array(ident.holderGen || []), tx.holderGen);
    }

    _armTxDeadline(tx) {
        clearTimeout(tx.deadlineTimer);
        tx.deadlineAt = Date.now() + TX_DEADLINE_MS;
        tx.deadlineTimer = setTimeout(() => this._txDeadline(), TX_DEADLINE_MS);
    }

    _txDeadline() {
        const tx = this.tx;
        if (!tx || this.state !== 'delivering') return;
        this.deps.record?.('v2-tx-deadline', {});
        this._failTransaction('tx-deadline');
        this._toBackoff('tx-deadline');
    }

    _handleEnd(frame, ident, end) {
        const tx = this.tx;
        if (!tx) return;
        if (!this._identMatchesTx(ident, tx)) {
            this.deps.record?.('v2-end-dropped', { why: 'identity' });
            return;
        }
        // Round-2 R11: END is a one-shot trigger. A retransmitted END (a
        // different transport seq) landing before the first delivery's
        // write callback must not start a SECOND hash→deliver cycle (two
        // reset+payload writes on one transaction).
        if (tx.endSeen) {
            this.deps.record?.('v2-end-dropped', { why: 'duplicate-end' });
            return;
        }
        tx.endSeen = true;
        const fail = (why) => this._chunkFailure('end:' + why);
        if (Number(end.totalLen || 0) !== tx.total) return fail('total-len');
        if (Number(end.chunkCount || 0) !== tx.chunkCount) return fail('chunk-count');
        if (tx.seenChunks !== tx.chunkCount || tx.receivedLen !== tx.total) {
            return fail('incomplete');
        }
        const payload = concat(tx.received);
        sha256(payload).then(digest => {
            if (this.tx !== tx || this.state !== 'delivering') return; // superseded mid-hash
            if (!bytesEqual(digest, new Uint8Array(end.sha256 || []))) {
                return this._chunkFailure('sha256');
            }
            // M5: the assembled payload rides the tx so an
            // onUnfreeze wake can re-drive delivery without reassembly.
            tx.assembledPayload = payload;
            this._deliver(tx, payload);
        }).catch(() => this._chunkFailure('hash-error'));
    }

    _handleAbort(frame, ident, abort) {
        const reason = String(abort?.reason || '');
        if (!reason) {
            this.deps.record?.('v2-abort-dropped', { why: 'empty-reason' });
            return;
        }
        // Must match the registered request identity; a foreign ABORT
        // never tears down anything (and never establishes capability).
        const pending = this.pending;
        const tx = this.tx;
        const reqId = new Uint8Array(ident.reqId || []);
        const connGen = new Uint8Array(ident.viewerConnGen || []);
        if (pending && bytesEqual(reqId, pending.reqId) && bytesEqual(connGen, pending.connGen)) {
            this._clearPendingTimer();
            this.pending = null;
            this.deps.record?.('v2-abort', { reason });
            if (!this._tryFormatDowngrade(reason)) {
                this._toBackoff('abort:' + reason);
            }
            return;
        }
        if (tx && this._identMatchesTx(ident, tx)) {
            // Round-2 R08: the FULL transaction identity — an ABORT that
            // swapped sourceId/holderGen must not tear down our tx.
            this.deps.record?.('v2-abort', { reason });
            this._failTransaction('abort:' + reason);
            if (!this._tryFormatDowngrade(reason)) {
                this._toBackoff('abort:' + reason);
            }
            return;
        }
        // Both refusals apply to the whole connection generation. A slow
        // response may arrive after a new request ID was issued. Only the
        // current connection and the same confirmed holder can downgrade
        // in that case.
        const currentConnGen = this.deps.connGen?.();
        const currentViewerId = this.deps.viewerId?.();
        const cap = this.capability;
        const sourceId = new Uint8Array(ident.sourceId || []);
        const holderGen = new Uint8Array(ident.holderGen || []);
        const snapshotId = new Uint8Array(ident.snapshotId || []);
        const validRequestIds =
            reqId.length === 16 && reqId.some((b) => b !== 0)
            && snapshotId.length === 16 && snapshotId.some((b) => b !== 0);
        if ((reason === 'raw-no-v2-snapshot' || reason === 'stale-generation')
            && validRequestIds
            && currentConnGen && currentViewerId && cap
            && bytesEqual(connGen, currentConnGen)
            && bytesEqual(new Uint8Array(ident.viewerId || []), currentViewerId)
            && bytesEqual(sourceId, cap.sourceId)
            && bytesEqual(holderGen, cap.holderGen)) {
            this.deps.record?.('v2-abort', { reason, staleRequest: true });
            if (this._tryFormatDowngrade(reason)) return;
        }
        this.deps.record?.('v2-abort-dropped', { why: 'identity', reason });
    }

    /** A holder can reject the V2 format or the connection's generation.
     *  Each request on this connection uses the same generation, so even
     *  a fresh request ID cannot recover from stale-generation. Use the
     *  legacy refresh on this connection and renegotiate on the next one. */
    _tryFormatDowngrade(reason) {
        if (reason !== 'stale-generation' && (reason !== 'raw-no-v2-snapshot' || !this.v2Confirmed)) return false;
        // Tear down any newer-round pending request/transaction FIRST
        // (probe-verified on the stale-request path): without this the
        // downgrade leaves a live request timer, and its late BEGIN can
        // re-take the terminal after legacy already revived it. Also
        // clear the parked banner state and the held live output — the
        // legacy path owns the session from here.
        this._cancelPending('format-downgrade');
        this._failTransaction('format-downgrade');
        this.parked = false;
        this.attempts = 0;
        this.lastFailure = null;
        this.heldLive = [];
        this.heldLiveBytes = 0;
        this.v2Confirmed = false;
        this.formatDowngraded = true;
        this.capability = null;
        this.state = this.dirtyGen > this.coveredGen ? 'dirty' : 'idle';
        if (this.backoffTimer) { clearTimeout(this.backoffTimer); this.backoffTimer = null; }
        if (this.remainingTimer) { clearTimeout(this.remainingTimer); this.remainingTimer = null; }
        const entry = this.deps.getEntry?.();
        if (entry) this._reviveLegacyReplay(entry);
        this.deps.record?.('v2-format-downgrade', { reason });
        // Codex r2 P1-6: onV2Unanswered only serves the attach lifecycle —
        // the dedicated callback covers the REST (a mid-session loss now
        // recovers via one legacy refresh, not only via live flow).
        this.deps.onFormatDowngrade?.(reason);
        this.deps.onV2Unanswered?.(reason);
        return true;
    }

    /** Round-1 F08: a legacy snapshot arriving while a V2 request is
     *  pending is NOT evidence about OUR negotiation — the holder
     *  unicasts a legacy answer to the REQUESTING omtc connection and the
     *  relay broadcasts other observers' results to everyone, with no
     *  reqId/connGen correlation. Cancelling pending or counting toward a
     *  permanent legacy verdict on such a fan-out mis-kills real V2
     *  holders. X3 keeps the legacy consumption; capability is only ever
     *  CONFIRMED positively by a matching valid BEGIN (the 4s request
     *  deadline reaps genuinely unanswered requests).
     */
    noteLegacyAnswer() {
        if (this.disposed) return;
        this.deps.record?.('v2-legacy-answer-observed', {});
    }

    /** Output arriving while a transaction owns the terminal (post-BEGIN,
     *  pre-drain). The holder gates output during the transaction, so this
     *  is a defensive hold — the bytes flush after the physical drain. */
    bufferLive(chunk) {
        if (this.state !== 'delivering' || !this.tx) return false;
        const tx = this.tx;
        tx.liveBuffer.push(chunk);
        tx.liveBytes = (tx.liveBytes || 0) + chunk.length;
        // Round-1 F05: a bounded hold — an unbounded stream of live bytes
        // during a stalled transaction is both a leak and a stall; overflow
        // voids the transaction and records a fresh dirty.
        if (tx.liveBytes > MAX_TX_LIVE_BUFFER) {
            this.markDirty('v2-live-overflow');
            return false;
        }
        return true;
    }

    /** Round-3 N02: while a CONFIRMED V2 session is between failures and
     *  its next valid delivery, live output must NOT flow through the
     *  legacy paths — a failure is not a license to open the live gate
     *  (X4/C4.1: without a safe display, keep the gate). The dispatcher
     *  asks this before routing output; held bytes are bounded, drop
     *  OLDEST on overflow, and are superseded by the next BEGIN. */
    ownsLiveOutput() {
        if (this.disposed || !this.v2Confirmed) return false;
        if (this.state === 'requested' || this.state === 'delivering') return true;
        if (this.state === 'dirty') return true;
        if (this.state === 'degraded') return this.parked === true;
        // Round-4 Q01: 'idle' after a failure (dirtyGen === coveredGen on a
        // FIRST attach that never markDirty'd) still means "nothing was
        // safely shown yet" — the live gate stays closed until the first
        // verified delivery flips everDelivered.
        if (this.state === 'idle') return this.everDelivered !== true;
        return false;
    }

    holdLive(chunk) {
        this.heldLive.push(chunk);
        this.heldLiveBytes += chunk.length;
        // Round-4 Q12: `length > 1` let a single OVERSIZE chunk (a small
        // encrypted frame can decompress to megabytes) through untouched.
        // The cap is absolute: drop-oldest until within budget — including
        // dropping the chunk that just arrived.
        while (this.heldLiveBytes > MAX_TX_LIVE_BUFFER && this.heldLive.length > 0) {
            const oldest = this.heldLive.shift();
            this.heldLiveBytes -= oldest.length;
            this.deps.record?.('v2-live-hold-overflow', {
                dropped: oldest.length, heldBytes: this.heldLiveBytes,
            });
        }
    }

    // ── delivery (the write barrier) ───────────────────────────────────

    _deliver(tx, payload) {
        // Round-2 R03: a (re)scheduled delivery must first prove it still
        // owns the transaction — a retry timer firing after markDirty /
        // deadline / dispose used to resurrect a ghost 'delivering'.
        // Round-3 N04: ownership includes the CURRENT connection — a
        // 'moved' / watchdog-recovery swap that never ran the void hooks
        // must not let a stale transaction reset a screen that now
        // belongs to a new generation.
        const connGenNow = this.deps.connGen?.() || null;
        if (this.disposed || this.tx !== tx || this.state !== 'delivering') return;
        if (connGenNow && !bytesEqual(tx.connGen, connGenNow)) {
            this._failTransaction('stale-conn-gen');
            return;
        }
        const entry = this.deps.getEntry?.();
        const term = entry?.term;
        if (!entry || !term || entry.disposed) {
            return this._failTransaction('entry-gone');
        }
        // Slice the payload by the EXPLICIT partition lengths — never by
        // guessing escape runs (wire-spec §4).
        const prefix = payload.subarray(0, tx.prefixLen);
        const body = payload.subarray(tx.prefixLen, tx.prefixLen + tx.bodyLen);
        const continuation = payload.subarray(tx.prefixLen + tx.bodyLen);
        const parts = [];
        if (prefix.length) {
            // M5 partition ownership: a non-empty holder prefix IS the
            // mode restoration (tracker xterm-semantics bytes) — the
            // viewer must not stack its own reconstruction on top.
            parts.push(prefix);
        } else {
            // Empty prefix = old holder or all-default modes: the legacy
            // client-side reconstruction stays authoritative.
            if (Number(tx.modes.activeBuffer) === 2) parts.push(enterAltScreenBytes());
        }
        parts.push(body);
        if (continuation.length) parts.push(continuation);
        if (!prefix.length) parts.push(...modeTailBytes(tx.modes));
        const bytes = concat(parts);
        // Round-2 R12: the Degraded banner must never depend on the holder
        // supplying non-empty reason codes — M4 locally downgrades every
        // full claim (decoder-equivalence is M5) and appends its own
        // reason; an empty list still gets a generic one.
        const partialReason = (tx.begin.partialReason || []).filter(Boolean).slice();
        if (tx.begin.fullEligible === true && !globalThis.__OMT_XTERM_UTF8_INTERIM_FIXED__) {
            partialReason.push('full-claim-unverified-locally');
        }
        if (!partialReason.length) partialReason.push('partial');
        const meta = {
            kind: tx.begin.kind,
            totalLen: tx.total,
            partialReason,
            screenPoisoned: tx.begin.screenPoisoned === true,
            safeBoundary: tx.begin.safeBoundary === true,
        };
        // Physical write barrier, step 1: drain whatever write is still
        // in xterm's parser queue — an EMPTY write's callback fires only
        // after all previously queued bytes are parsed, so the reset below
        // can never race a half-consumed live write (the legacy path's
        // waitingForWriteDrain, expressed without its machinery).
        term.write(new Uint8Array(0), () => {
            const cgNow = this.deps.connGen?.() || null;
            if (this.tx !== tx || this.disposed || entry.disposed
                || (cgNow && !bytesEqual(tx.connGen, cgNow))) {
                // Round-2 R03: this empty write armed NOTHING — the barrier
                // flag is set only later by the payload write — so it must
                // release nothing either: clearing the shared flag here
                // let a live write cut in front of a still-parsing
                // snapshot write owned by someone else.
                return;
            }
            // Round-1 F03 / round-2 R02: the freeze gates get one bounded
            // wait (~1.2s). A user selection freeze or an output-watchdog
            // pause must not have its screen swapped mid-inspection — and
            // on exhaustion the transaction DIES rather than forcing the
            // write (contract :425: END complete but still frozen → hold;
            // :443: auto recovery never clears the pause). The user's
            // manual refresh is the exit.
            if (entry.selectionFrozen === true || entry.splitFrozen === true || entry.outputWatchdogPaused === true) {
                if ((tx.freezeWaits || 0) < 12) {
                    tx.freezeWaits = (tx.freezeWaits || 0) + 1;
                    // Round-2 R03: the retry timer belongs to the tx — a
                    // voided tx cancels it in _failTransaction instead of
                    // letting it fire into a ghost delivery.
                    tx.freezeTimer = setTimeout(() => {
                        tx.freezeTimer = null;
                        // M5: the assembled payload rides the tx so an
            // onUnfreeze wake can re-drive delivery without reassembly.
            tx.assembledPayload = payload;
            this._deliver(tx, payload);
                    }, 100);
                    return;
                }
                this.deps.record?.('v2-deliver-freeze-hold-exhausted', {});
                this._failTransaction('freeze-hold-exhausted');
                this._toBackoff('freeze-hold-exhausted');
                return;
            }
            // Round-1 F03: the snapshot REPLACES terminal state — the same
            // entry cleanup the legacy replay's begin() performs (stale
            // renderBuffer flushed AFTER the snapshot would append
            // pre-snapshot content on top of it: probe showed NEWOLD).
            entry.renderBuffer = [];
            entry.renderFlushPending = false;
            if (entry.clearRenderFlushTimer) entry.clearRenderFlushTimer();
            if (entry.frozenBuffer) entry.frozenBuffer = [];
            entry.deferredFullScreenRedraw = null;
            entry.deferredFullScreenRedrawTail = null;
            entry.deferredRedrawBytes = 0;
            // A snapshot's bounded data re-arms the output ACCOUNTING from
            // scratch (legacy R10 semantics) — but never the PAUSE itself
            // (round-2 R02, contract :443).
            entry.outputWatchdogWindow = [];
            entry.outputWatchdogBacklogRemaining = 0;
            // Supersede any legacy replay in flight — the arbiter owns the
            // terminal now (dispose drops its timers/buffers without settle).
            entry.snapshotReplay?.dispose?.();
            // Geometry: applied AFTER validation, BEFORE reset/payload; no
            // auto-resize is sent to the PTY (wire-spec §4).
            if ((term.cols !== tx.cols || term.rows !== tx.rows) && typeof term.resize === 'function') {
                try { term.resize(tx.cols, tx.rows); } catch (e) { /* local only */ }
            }
            // Round-3 N03: the payload write joins the SAME counted
            // barrier protocol as _writeTracked (xtermWritePendingCount +
            // epoch + onXtermWriteDrained) instead of arming a bare
            // boolean: a dead transaction's callback can then neither
            // clear a barrier another writer still holds, nor leave a
            // legacy waiter un-woken when it IS the last drain.
            entry.xtermWritePendingCount = (entry.xtermWritePendingCount || 0) + 1;
            entry.xtermWritePending = true;
            try { term.clear(); } catch (e) {}
            try { term.reset(); } catch (e) {}
            this.deps.record?.('v2-write', { bytes: bytes.length, cols: tx.cols, rows: tx.rows });
            const doneWrite = () => {
                // Round-4 Q03: the count is PHYSICAL — it returns on real
                // drain regardless of epoch; only the business settle is
                // guarded (in _afterWrite).
                entry.xtermWritePendingCount = Math.max(0, (entry.xtermWritePendingCount || 1) - 1);
                entry.xtermWritePending = entry.xtermWritePendingCount > 0;
                if (!entry.xtermWritePending && entry.onXtermWriteDrained) entry.onXtermWriteDrained();
                this._afterWrite(tx, meta, entry);
            };
            // Same ordered-slice treatment as the legacy replay: one huge
            // term.write occupies xterm for a single long task; FIFO keeps
            // the byte order and the parser state survives across calls.
            // All slices go in synchronously — an async hand-off would let a
            // live write (or the next transaction's reset) land between
            // them.
            const slicer = typeof window !== 'undefined'
                && window.__omtTerminalOutput
                && window.__omtTerminalOutput.chunkWriteSlices;
            const slices = slicer ? slicer(bytes) : [bytes];
            for (let i = 0; i < slices.length; i++) {
                term.write(slices[i], i === slices.length - 1 ? doneWrite : undefined);
            }
        });
    }

    /** Round-2 R04: the legacy replay object must come back alive whenever
     *  this arbiter stops owning the terminal (success OR void) — a
     *  disposed replay left live output piling into an unbounded hold
     *  buffer with no drain scheduling. Never called for a disposed
     *  entry (round-2 R10: a dead entry must not resurrect anything). */
    _reviveLegacyReplay(entry) {
        if (!entry || entry.disposed) return;
        const snapshotModule = (typeof globalThis !== 'undefined' && globalThis.__omtTerminalSnapshot) || null;
        if (snapshotModule && (!entry.snapshotReplay || entry.snapshotReplay.phase === 'disposed')) {
            entry.snapshotReplay = new snapshotModule.TerminalSnapshotReplay(entry);
        }
    }

    _afterWrite(tx, meta, entryRef) {
        const entry = entryRef || this.deps.getEntry?.();
        if (!entry) return;
        // Round-3 N03/N04: the physical barrier is released by the counted
        // write callback BEFORE this runs — a dead transaction settles
        // nothing here. Liveness = tx ownership + entry alive + client
        // alive + the transaction's connection still current.
        const cgNow = this.deps.connGen?.() || null;
        if (this.disposed || this.tx !== tx || entry.disposed
            || (cgNow && !bytesEqual(tx.connGen, cgNow))) {
            this._reviveLegacyReplay(entry);
            return;
        }
        clearTimeout(tx.deadlineTimer);
        if (tx.freezeTimer) clearTimeout(tx.freezeTimer);
        this.tx = null;
        // Round-2 R07: a physically-verified delivery is PROGRESS — the
        // automatic attempt budget starts a fresh recovery process here.
        this.attempts = 0;
        this.parked = false;
        this.lastFailure = null;
        this.everDelivered = true; // round-4 Q01: safe display achieved
        if (this.backoffTimer) { clearTimeout(this.backoffTimer); this.backoffTimer = null; }
        // Post-S live output held during THIS transaction flushes now —
        // strictly after the payload's physical drain. The buffer is
        // tx-owned: a voided transaction's bytes died with it.
        const held = tx.liveBuffer || [];
        this._reviveLegacyReplay(entry);
        if (tx.fullLocalOk) {
            // M5 APPLIED: the snapshot's OWN write drained (this callback),
            // the transaction and its connection are still current, and the
            // full claim passed both the receiver-side axis mirror and the
            // local decoder gate. The covered generation is the CLAIMED
            // one — anything dirtier stays dirty for the next round.
            this.coveredGen = Math.max(this.coveredGen, tx.claimedDirtyGen);
            this.state = this.dirtyGen > this.coveredGen ? 'dirty' : 'idle';
            for (const chunk of held) this.deps.appendLive?.(chunk);
            this.deps.onApplied?.(meta);
            // Issue #8 fix: same end-state verification as the legacy
            // trailing confirmation — the assembled prefix/modeTail bytes
            // normally restore the buffer/mouse modes, but verify against
            // tx.modes and force-restore any divergence (local writes
            // only). Post-S live output flushed above must land on the
            // CORRECT buffer state.
            this.deps.verifyModesRestore?.(tx.modes);
            this.deps.record?.('v2-applied', {
                coveredGen: this.coveredGen, dirtyGen: this.dirtyGen,
            });
            // Code-review P0-3: a loss that arrived AFTER the request was
            // claimed is still uncovered — without scheduling, the client
            // sat in 'dirty' holding live output with nobody ever asking
            // again. Codex r2 hardening: the auto-chain is THROTTLED (one
            // round per 500ms — a loss storm must not hammer the holder)
            // and a REFUSED send falls back to the bounded backoff timer
            // instead of stranding 'dirty' with nothing scheduled.
            if (this.state === 'dirty' && !this.remainingTimer) {
                this.remainingTimer = setTimeout(() => {
                    this.remainingTimer = null;
                    if (this.disposed || this.state !== 'dirty') return;
                    const outcome = this.request('applied-remaining-dirty');
                    if (outcome !== 'v2' && this.state === 'dirty' && !this.backoffTimer) {
                        this._toBackoff('applied-remaining-send-failed');
                    }
                }, REMAINING_ROUND_DELAY_MS);
            }
            return;
        }
        // PARTIAL-shown: live may resume, the dirty account survives, the
        // banner shows the gap.
        this.state = 'degraded';
        for (const chunk of held) this.deps.appendLive?.(chunk);
        this.deps.onPartialShown?.(meta);
        this.deps.record?.('v2-partial-shown', { reasons: meta.partialReason.join(',') });
    }

    /** M5: the user unfroze the terminal — a delivery parked on the
     *  freeze gates rechecks NOW instead of burning the bounded wait
     *  (12×100ms). Contract :437 stays: this never touches the output
     *  watchdog pause, only the freeze-hold retry loop. */
    onUnfreeze() {
        if (this.disposed || !this.tx) return;
        const tx = this.tx;
        if (!tx.freezeTimer) return; // not currently freeze-held
        clearTimeout(tx.freezeTimer);
        tx.freezeTimer = null;
        // A user action re-arms the freeze budget (the manual-refresh
        // precedent) and re-checks the gates immediately: freeze really
        // gone → the delivery proceeds now; still frozen → the bounded
        // wait resumes with a fresh budget.
        tx.freezeWaits = 0;
        this._deliver(tx, tx.assembledPayload);
    }

    // ── state plumbing ─────────────────────────────────────────────────

    _chunkFailure(why, extra = {}) {
        this.deps.record?.('v2-tx-failed', { why, ...extra });
        this._failTransaction(why);
        this._toBackoff(why);
    }

    _failTransaction(why) {
        const tx = this.tx;
        if (tx) {
            clearTimeout(tx.deadlineTimer);
            if (tx.freezeTimer) clearTimeout(tx.freezeTimer); // round-2 R03
            // Round-3 N05: if THIS transaction's registration disposed the
            // legacy replay, its death hands the terminal back — a live
            // dispatcher object must not stay disposed while output keeps
            // arriving (the V2 hold gate covers the between-failures
            // window; the revived replay serves the post-connection paths).
            if (tx.disposedLegacyReplay) {
                this._reviveLegacyReplay(this.deps.getEntry?.());
            }
            // Round-1 F04: held live bytes belong to the voided
            // transaction — a NEW transaction's snapshot already contains
            // the S-prefix they trailed (probe: OLD-LIVE replayed on top
            // of the fresh snapshot). They die here.
            tx.liveBuffer = [];
            this.tx = null;
            this.deps.record?.('v2-tx-dropped', { why });
        }
        if (this.state === 'delivering') this.state = 'dirty';
    }

    _cancelPending(why) {
        if (!this.pending) return;
        this._clearPendingTimer();
        this.pending = null;
        this.deps.record?.('v2-pending-cancelled', { why });
    }

    _requestDeadline(pending) {
        if (this.pending !== pending) return;
        this._clearPendingTimer();
        this.pending = null;
        this.deps.record?.('v2-request-deadline', {});
        this._toBackoff('deadline');
    }

    _toBackoff(why) {
        if (this.disposed) return;
        this.lastFailure = why;
        this.state = this.dirtyGen > this.coveredGen ? 'dirty' : 'idle';
        // gitea#8 M4 e2e fix: a failure while the capability is still
        // UNCONFIRMED means the X3 window never closed — nobody will ever
        // answer this negotiation (an M2-era holder, a request the relay
        // ate, an identity mismatch). The attach lifecycle must not wait
        // on it: one callback so the caller can fall back to legacy (a
        // CONFIRMED session keeps its backoff retry and never fires this
        // — its isolation filter would drop a legacy answer anyway).
        if (!this.v2Confirmed) this.deps.onV2Unanswered?.(why);
        // Round-4 Q02: a failure with the live gate CLOSED must not just
        // sit there silently swallowing the stream until the user notices
        // — schedule ONE bounded auto-retry (the attempt budget still
        // caps the total; exhaustion opens the recovery notice).
        // Manual refresh, a new connection, or success cancels it.
        if (this.v2Confirmed && !this.backoffTimer) {
            this.backoffTimer = setTimeout(() => {
                this.backoffTimer = null;
                if (this.disposed || !this.v2Confirmed) return;
                this.request('backoff-retry');
            }, 1000);
        }
        this.deps.record?.('v2-backoff', { why, attempts: this.attempts });
    }

    _clearPendingTimer() {
        if (this.pending?.timer) clearTimeout(this.pending.timer);
        if (this.pending?.queueTimer) clearTimeout(this.pending.queueTimer);
    }
}
