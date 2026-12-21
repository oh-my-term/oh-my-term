// omta-side P2P data-plane client (#208 design record §5.1/§5.2).
//
// Owns the viewer half of the direct channel: negotiation through
// TYPE_P2P_SIGNAL (relayed by omts, E2E-encrypted), the transport switch
// inside proto.js's `_sendQueue` serialization point (the §5.1 barrier),
// the viewer-side unacked buffer + TYPE_P2P_ACK drain + 2 MiB in-flight
// backpressure, fallback-with-resend when the channel dies, and the
// teardown invariants (any WS close / detach / window close → p2p_close).
//
// omtc is the omtc→viewer authority (STATE frames); THIS side is the
// viewer→omtc authority: every kv>0 frame we emit while active goes to the
// channel ONLY (omts does not filter browser→omtc), parks in the unacked
// buffer until omtc's ack advances the watermark, and on fallback replays
// in seq order over the WS relay — identical ciphertext bytes, so omtc's
// watermark drops the duplicates the race window may produce.
//
// All native interaction goes through the injected `invoke` bridge so
// jsdom tests drive the full state machine without Tauri.

const MAX_UNACKED_BYTES = 2 * 1024 * 1024;
/// Overall negotiation deadline (2026-11-22): covers p2p_start (STUN/DNS),
/// the SIGNAL send, and the wait for Open. The per-stage 15 s timer only
/// starts AFTER p2p_start returns, so a slow resolver could stretch a round
/// to 20–60 s before this existed.
const NEGOTIATE_OVERALL_TIMEOUT_MS = 20000;
/// One native p2p_send must not hold the per-session send queue forever
/// (the driver's SCTP/TCP write loop can stall on carrier handover or UDP
/// policing). Tightened from 12 s → 5 s (native 4 s + 1 s IPC margin) so
/// fallback + unacked replay unfreezes input promptly.
const P2P_SEND_TIMEOUT_MS = 5000;
/// Relay-first switch dwell clamp (matches omtc's SWITCH_DWELL_MAX).
const SWITCH_DWELL_MAX_MS = 5000;
/// Give up on an attempt (no channel open) and stay on relay this grant
/// round; a later grant re-query may retry.
const NEGOTIATE_TIMEOUT_MS = 15000;
/// Max attempts per session per grant (punch budget, §6).
const MAX_ATTEMPTS_PER_GRANT = 3;

// --- P2P instability cooldown (carrier CGNAT fallback, 2026-09-20) -----
// A channel that went active and died inside STABLE_LIFE_MS never proved
// the network can carry a direct connection (typical CGNAT UDP mapping
// timeout: 30-60s). Two such short-lived channels inside the window pin
// the session to the relay and probe on a backoff ladder instead of
// re-negotiating on every WS settle. A channel that survives
// STABLE_LIFE_MS clears the history — the network proved itself.
const STABLE_LIFE_MS = 90_000;
const UNSTABLE_WINDOW_MS = 30 * 60_000;
const UNSTABLE_TRIGGER = 2;
/// Backoff ladders, in ms. With the relay available the probe is a pure
/// optimization (transient single failures retry via SINGLE_RETRY_RELAY_MS and
/// WiFi↔cellular handovers reset cooldown via onNetworkChange(), so this
/// 2-failure ladder only governs persistently unpunchable networks). With the
/// relay BLOCKED the direct channel is the only input path, so probes stay
/// frequent.
const PROBE_BACKOFF_RELAY = [15 * 60_000, 30 * 60_000, 60 * 60_000];
const PROBE_BACKOFF_BLOCKED = [30_000, 120_000, 300_000, 900_000];
/// Issue #15 F1: after a single failure (not yet pinned), schedule one gentle
/// retry instead of leaving the session stranded on relay forever.
const SINGLE_RETRY_RELAY_MS = 15_000;
const SINGLE_RETRY_BLOCKED_MS = 5_000;

/**
 * @param {object} opts
 * @param {(cmd: string, args: object) => Promise<any>} opts.invoke
 *   Tauri invoke bridge (`omtResolveTauriInvoke(window)`).
 * @param {(kind: 'channel') => object} opts.makeChannel
 *   Creates a Tauri IPC channel object with `.onmessage`; injectable for
 *   tests. Production default: `new window.__TAURI__.core.Channel()`.
 * @param {(sessionId: string, attempt: number, attemptId: string, blobB64: string) => void} opts.sendSignal
 *   Sends the TYPE_P2P_SIGNAL frame through the encrypted WS path.
 * @param {(sessionId: string, bytes: Uint8Array) => void} opts.sendViaWs
 *   Raw-bytes fallback delivery (unacked replay) — the caller owns the WS.
 * @param {(sessionId: string, bytes: Uint8Array, channelAlive: () => boolean) => void} opts.onFrame
 *   Ciphertext frame arrived on the channel; feed the same receive path
 *   as WS binary messages (§5.2).
 * @param {(sessionId: string, state: 'idle'|'negotiating'|'active'|'relay', detail?: string) => void} opts.onStateChange
 * @param {(sessionId: string) => void} opts.onRelayBlocked
 *   Optional UI hook: the grant's policy forbids the relayed fallback and
 *   the direct channel is not active, so viewer input is blocked (issue
 *   #215 item 2 — surface guidance instead of dropping frames silently).
 *   Called at most once per blocked epoch; `active` re-arms it.
 */
export class P2pClient {
    constructor(opts) {
        this._invoke = opts.invoke;
        this._makeChannel = opts.makeChannel
            || (() => new window.__TAURI__.core.Channel());
        this._sendSignal = opts.sendSignal;
        this._sendViaWs = opts.sendViaWs;
        this._onFrame = opts.onFrame;
        this._onStateChange = opts.onStateChange;
        this._onRelayBlocked = opts.onRelayBlocked || null;
        /** @param {(sessionId: string) => void} opts.onStableResumed
         *  A channel stayed active past STABLE_LIFE_MS after a cooldown
         *  probe — the network proved itself, the pin lifted. UI hook for
         *  the recovery toast. */
        this._onStableResumed = opts.onStableResumed || null;
        // Batch 3b (#210 §5.1): the viewer offers its contiguous downlink
        // watermark inside the SIGNAL blob and learns whether omtc accepted
        // the downlink-unacked semantics from the answer. Both sides are
        // optional hooks — absent hooks mean legacy negotiation.
        this._downlinkOffer = opts.downlinkOffer || null;
        this._onDownlinkAccepted = opts.onDownlinkAccepted || null;
        // Relay-first switch dwell (2026-11-22): a number or a per-session
        // resolver. The viewer asks omtc to keep the relay flowing until the
        // direct path has proven itself; omtc echoes the honored value in
        // the SIGNAL answer AND the viewer only delays its own switch when
        // that ack is present (a legacy omtc flips at Open).
        this._switchDwellFor = typeof opts.switchDwellMs === 'function'
            ? opts.switchDwellMs
            : (() => Number(opts.switchDwellMs) || 0);
        // Relay-first (2026-11-22): the channel just reached Open, BEFORE
        // the dwell switch. The viewer arms its contiguous gate here: during
        // the dwell both carriers deliver the same seq stream, and without
        // the gate an out-of-order channel frame would advance the
        // anti-replay watermark past a relay copy that then gets dropped.
        this._onChannelOpen = typeof opts.onChannelOpen === 'function'
            ? opts.onChannelOpen : null;
        // "Is the viewer's contiguous gate live?" — decides whether early
        // dwell frames may be accepted at all (see acceptsFrames).
        this._earlyFramesReady = typeof opts.earlyFramesReady === 'function'
            ? opts.earlyFramesReady : null;
        // Optional diagnostics sink (terminal's attach/P2P timeline ring).
        this._onDiag = typeof opts.onDiag === 'function' ? opts.onDiag : null;
        /** sid → session state (see _newState). */
        this._sessions = new Map();
        /** Tombstones: sessions whose channel was torn down for good
         * (WS close / detach / window close). A later grant for the same
         * sid is a NEW transport epoch and must re-create state — but the
         * tombstone itself is only lifted by a fresh grant round from the
         * caller, never by a stale in-flight one. */
        this._closedSessions = new Set();
        /** Instability policy per sid (see STABLE_LIFE_MS block): SURVIVES
         * close()/state deletion — the short-life history and the cooldown
         * deadline must outlive WS reconnects, or the pin can never
         * accumulate across transport epochs (codex review #1). Cleared
         * only by disposePolicy() at real session end. */
        this._policies = new Map();
        /** sid → stable-timer handle (the STABLE_LIFE_MS proof clock). */
        this._stableTimers = new Map();
    }

    /**
     * Layer 1 of the 3-layer gate: the omtn shell advertises the driver
     * commands (#208 §4 capability bit) AND the invoke bridge is present.
     * Layers 2 (omts grant) and 3 (omtc protocol, implied by the grant)
     * are evaluated per session in `onGrant`.
     */
    static available(windowObj, invokeBridge) {
        if (!invokeBridge) return false;
        const shell = windowObj && windowObj.__OMT_SHELL__;
        return Boolean(shell && shell.p2p === true);
    }

    _newState(sessionId) {
        const state = {
            sessionId,
            phase: 'idle',        // idle | negotiating | active | relay
            attempt: 0,           // P2pSignalBody.attempt counter
            attemptId: null,      // plaintext correlation id (header.req_id)
            channel: null,
            stunAddr: '',
            /** Relay allowlist §5: may the input path fall back to the WS?
             *  From the grant's policy_flags; default true (old server). */
            relayAllowed: true,
            /** seq → ciphertext bytes, sent on the channel, not yet acked. */
            unacked: new Map(),
            unackedBytes: 0,
            /** Highest acked watermark (omtc's view of our stream).
             * Starts at -1: watermark 0 is a REAL ack (omtc settled
             * seq 0 — viewers start at sendSeq 0), so the sweep must
             * run for it; an initial 0 would skip it and strand the
             * seq-0 copy until watermark 1 arrives (verify10). */
            ackedSeq: -1,
            /** Highest seq handed to the channel. */
            lastSentSeq: 0,
            /** Resolved when the ack drain brings us under the cap. */
            drainWaiters: [],
            negotiateTimer: null,
            /** Overall round deadline (covers p2p_start) and its reject. */
            roundDeadlineTimer: null,
            _negotiateReject: null,
            /** Relay-first: what we asked omtc for, and the honored value. */
            switchDwellRequested: 0,
            switchDwellMs: 0,
            switchTimer: null,
            awaitingSwitch: false,
            openedAt: 0,
            /** Any frame delivered by THIS round's channel yet? The WS copy
             *  of a kv=0 SNAPSHOT_BEGIN is only suppressed once the channel
             *  has proven it carries data (omtc registers at Open+D+margin,
             *  so before that it may only ever send over the relay). */
            sawFrames: false,
            closed: false,
            /** Winning native carrier once Open: 'tcp' | 'udp' | null. */
            transport: null,
            /** Instability bookkeeping (see _policy): when the current
             * channel went active, and whether this round is a cooldown
             * probe. The durable half lives in _policies. */
            activeOpenedAt: 0,
            probing: false,
        };
        this._sessions.set(sessionId, state);
        return state;
    }

    state(sessionId) {
        return this._sessions.get(sessionId) || null;
    }

    isActive(sessionId) {
        const s = this._sessions.get(sessionId);
        return Boolean(s && s.phase === 'active' && !s.closed);
    }

    /** Winning direct transport ('tcp' | 'udp') while active, else null. */
    transport(sessionId) {
        const s = this._sessions.get(sessionId);
        if (!s || s.closed || s.phase !== 'active') return null;
        return s.transport || null;
    }

    /** May the terminal accept ciphertext frames from the channel? Active,
     *  or a relay-first dwell whose switch timer is pending — omtc may start
     *  fan-out at Open+dwell+margin, and a throttled browser timer must not
     *  turn those frames into a seq gap. */
    acceptsFrames(sessionId) {
        const s = this._sessions.get(sessionId);
        if (!s || s.closed) return false;
        if (s.phase === 'active') return true;
        // Dwell: only once the viewer's contiguous gate is actually live.
        // Without it, an early channel frame would advance the anti-replay
        // watermark past a relay copy (dropped as a replay) and a channel
        // BEGIN would race the relay one. The relay still carries every
        // frame until omts sees STATE(active), which is later than the
        // viewer's switch, so dropping the early copy here loses nothing.
        return s.phase === 'negotiating' && s.awaitingSwitch
            && typeof this._earlyFramesReady === 'function'
            && this._earlyFramesReady(sessionId) === true;
    }

    /**
     * True while the channel must outlive a relay WS close: active, or
     * opened and waiting out the relay-first dwell. In the latter case the
     * relay that the dwell was protecting just died — this channel is now
     * the only data path, so tearing it down would lose both transports.
     */
    keepsChannelOnWsClose(sessionId) {
        const s = this._sessions.get(sessionId);
        return Boolean(s && !s.closed
            && (s.phase === 'active'
                || (s.phase === 'negotiating' && s.awaitingSwitch)));
    }

    /** Has the current round's channel delivered at least one frame? */
    hasChannelFrames(sessionId) {
        const s = this._sessions.get(sessionId);
        return Boolean(s && !s.closed && s.sawFrames === true);
    }

    _diag(s, ev, extra) {
        if (!this._onDiag) return;
        try { this._onDiag(ev, { sessionId: s.sessionId, ...(extra || {}) }); } catch (e) { /* diagnostics only */ }
    }

    _setState(s, phase, detail) {
        s.phase = phase;
        try {
            this._onStateChange(s.sessionId, phase, detail);
        } catch (e) {
            console.warn('p2p: onStateChange handler error', e);
        }
        // Relay allowlist §5 UX: a relay-blocked session is input-blocked
        // whenever the direct channel is not active — on omtn-ios the usual
        // root cause is a denied Local Network permission. Warn once per
        // blocked epoch (latch); `active` re-arms it so a later channel
        // death warns again.
        if (s.relayAllowed === false && !s.closed) {
            if (phase === 'active') {
                s._relayBlockedNotified = false;
            } else if (!s._relayBlockedNotified) {
                s._relayBlockedNotified = true;
                this._notifyRelayBlocked(s);
            }
        }
    }

    _notifyRelayBlocked(s) {
        if (!this._onRelayBlocked) return;
        try {
            this._onRelayBlocked(s.sessionId);
        } catch (e) {
            console.warn('p2p: onRelayBlocked handler error', e);
        }
    }

    /**
     * TYPE_P2P_GRANT arrived (Class B, via WS). `grant` is
     * `{status, stunAddr}` — status `grant` | `deny:<reason>` | `defer`.
     * Layer-2 gate; the omtc protocol layer was already folded into the
     * server's decision. An empty stunAddr on a grant is the multi-node
     * no-STUN-node case: negotiate host-candidates only (same-network
     * direct paths; cross-NAT falls back to relay).
     */
    /**
     * Absorb a grant's relay-policy word WITHOUT starting a negotiation.
     * The relay-first gate parks the whole grant while the attach settles,
     * but the policy itself must never wait: `relayAllowed` drives the
     * input gate and the banner live, and a flip denied → allowed is the
     * one thing that lets the user interact during the wait (codex review
     * round 2). Returns the state (created lazily), or null when the
     * session is tombstoned/closed.
     */
    noteRelayPolicy(sessionId, relayAllowed) {
        if (this._closedSessions.has(sessionId)) return null;
        // Do NOT create state here: the caller parks the grant precisely
        // because no round has started, and a mere idle state is what makes
        // the receive path treat WS seq jumps as P2P gaps (and request a
        // snapshot refresh that can interrupt an in-flight attach). Policy
        // absorption only matters once a round/state exists — the deny path
        // creates it through onGrant anyway.
        const s = this.state(sessionId);
        if (!s || s.closed) return null;
        this._absorbRelayPolicy(s, relayAllowed);
        return s;
    }

    /**
     * Absorb the relay policy: an admin flipping the user's relay access
     * must take effect even while a cooldown pins negotiation — the banner
     * and the input gate read it live. A flip toward blocked also TIGHTENS
     * an existing cooldown (the long relay-available ladder would strand
     * the only input path) and notifies the scheduler via the
     * probe-scheduled detail; a flip toward allowed just refreshes the
     * banner.
     */
    _absorbRelayPolicy(s, relayAllowed) {
        const prevAllowed = s.relayAllowed;
        s.relayAllowed = relayAllowed !== false;
        if (prevAllowed === s.relayAllowed) return;
        if (s.relayAllowed === false) {
            const policy = this._policy(s.sessionId);
            const cap = Date.now() + PROBE_BACKOFF_BLOCKED[0];
            if (policy.cooldownUntil > cap) policy.cooldownUntil = cap;
        }
        if (s.phase !== 'idle') {
            this._setState(s, s.phase, 'probe-scheduled');
        }
    }

    onGrant(sessionId, grant) {
        if (this._closedSessions.has(sessionId)) return;
        const s = this.state(sessionId) || this._newState(sessionId);
        if (s.closed) return;
        this._absorbRelayPolicy(s, grant.relayAllowed);
        // Relay-first: a policy flip to blocked while we are dwelling must
        // not make input wait out the dwell — the direct path is now the
        // only input path, so take the open channel immediately. A flip
        // that lands BEFORE Open (answer → denied → Open) must also cancel
        // the dwell: the channel would otherwise sit idle for D with no
        // relay carrying input.
        if (s.relayAllowed === false) {
            s.switchDwellMs = 0;
            s.switchDwellRequested = 0;
        }
        if (s.relayAllowed === false && s.awaitingSwitch) {
            const roundAttemptId = s.attemptId;
            this._clearRoundTimers(s);
            this._activate(s, roundAttemptId);
            return;
        }
        if (s.phase === 'active' || s.phase === 'negotiating') return;
        if (grant.status === 'grant') {
            const policy = this._policy(sessionId);
            // Instability pin: inside a cooldown a grant round does not
            // negotiate. A grant that arrives past the deadline IS the
            // probe (the scheduler's timer or an E2E-ready re-query fired
            // it) — mark it so a failed round advances the ladder instead
            // of silently idling (codex review "budget exhausts forever").
            if (Date.now() < policy.cooldownUntil) return;
            // A probe round is one launched AFTER a pin (backoffIdx > 0).
            // A single earlier short-life (shortFails has one entry, no pin
            // yet) is still a normal round: its failure must accumulate via
            // _noteShortFailure, not skip straight to the ladder.
            const probing = policy.backoffIdx > 0;
            // Review: an empty hint means host-candidates only — cross-NAT
            // attempts CANNOT succeed, so the punch budget (3) would be pure
            // churn. Spend exactly one attempt on it.
            const budget = grant.stunAddr ? MAX_ATTEMPTS_PER_GRANT : 1;
            if (policy.attemptsThisRound >= budget) return;
            policy.attemptsThisRound = grant.stunAddr
                ? policy.attemptsThisRound + 1
                : MAX_ATTEMPTS_PER_GRANT;
            s.stunAddr = grant.stunAddr || '';
            s.probing = probing;
            this._negotiate(s).catch((e) => {
                console.warn('p2p: negotiation failed, staying on relay:', e && e.message);
                // _negotiate settles its own round on every failure path
                // (start reject, timeout, early throws) using the START-TIME
                // round id — by the time control returns here the round is
                // either abandoned or a newer round owns the state. No
                // abandon here: re-reading s.attemptId at catch time would
                // target whatever round is CURRENT, letting a stale start
                // rejection kill a healthy successor (codex round-3).
            });
        }
        // deny / defer: stay on relay; the caller (terminal) re-queries on
        // its own cadence — defer explicitly means "route not known yet".
    }

    /**
     * A negotiation ended without Open. Review: the native attempt outlives
     * the viewer-side budget (its own connect timeout is 60s) — close it so
     * a late Open can never resurrect a dead round, and a late Failed can
     * never kill the NEXT round's channel. A cooldown PROBE that never
     * opened is a probe failure: advance the ladder (codex review "un-open
     * probes must keep scheduling").
     */
    _abandonNegotiation(s) {
        const attemptId = s.attemptId;
        s._negotiateResolve = null;
        this._clearRoundTimers(s);
        this._invoke('p2p_close', { attempt: attemptId }).catch(() => {});
        // Stale-event guard: channel events carry no attempt correlation,
        // so gate them on the CURRENT attemptId (bumped per round).
        s.attemptId = null;
        if (s.probing) {
            this._advanceLadder(s, 'probe-no-channel');
        } else {
            this._noteShortFailure(s);
        }
        s.probing = false;
        this._setState(s, 'relay');
    }

    /** Codex round-2 #4: async IPC results must re-validate the round
     *  before acting — the session may have been closed, the state
     *  deleted and re-created, or a newer round started while the invoke
     *  was in flight. A stale result only cleans up its native attempt. */
    _roundAlive(s, roundAttemptId) {
        return this._sessions.get(s.sessionId) === s && !s.closed
            && s.attemptId === roundAttemptId;
    }

    /** One native send with a viewer-side deadline. The native SCTP retry
     *  loop parks writes without an overall bound; a timeout becomes an
     *  ordinary transport failure (fallback + replay keeps input loss-free). */
    _sendNativeBounded(attemptId, bytes) {
        let timer = null;
        const send = this._invoke('p2p_send', {
            attempt: attemptId,
            frame: P2pClient._b64encode(bytes),
        });
        send.catch(() => {}); // the race reports it; late rejects must not be unhandled
        return Promise.race([
            send,
            new Promise((_, reject) => {
                timer = setTimeout(
                    () => reject(new Error('p2p send timeout')),
                    P2P_SEND_TIMEOUT_MS,
                );
            }),
        ]).finally(() => {
            if (timer) clearTimeout(timer);
        });
    }

    /** Clear every timer a round may have armed: the per-stage negotiate
     *  timer, the relay-first switch timer, and the OVERALL deadline (which
     *  also covers a p2p_start that never returns). Idempotent. */
    _clearRoundTimers(s) {
        if (s.negotiateTimer) { clearTimeout(s.negotiateTimer); s.negotiateTimer = null; }
        if (s.switchTimer) { clearTimeout(s.switchTimer); s.switchTimer = null; }
        if (s.roundDeadlineTimer) { clearTimeout(s.roundDeadlineTimer); s.roundDeadlineTimer = null; }
        s._negotiateReject = null;
        s.awaitingSwitch = false;
    }

    // ------------------------------------------------------------------
    // Instability policy (see the STABLE_LIFE_MS block up top). The record
    // is keyed by sessionId in _policies and deliberately OUTLIVES the
    // transport state in _sessions: close() deletes the transport but a
    // reconnect re-creates it in the same network conditions, so the pin
    // and the backoff ladder must survive (codex review #1).
    // ------------------------------------------------------------------

    _policy(sessionId) {
        let p = this._policies.get(sessionId);
        if (!p) {
            p = {
                /** Timestamps of short-lived active→fallback transitions,
                 *  newest last, at most UNSTABLE_TRIGGER inside the window. */
                shortFails: [],
                /** While now() < cooldownUntil, grants do not negotiate. */
                cooldownUntil: 0,
                /** Issue #15 F1: gentle retry deadline after a single failure
                 *  (never blocks immediate grants and does not mark unstable). */
                retryDueAt: 0,
                /** Position on the backoff ladder (per relay availability). */
                backoffIdx: 0,
                /** Punch budget for the CURRENT query round; reopen() — the
                 *  start of a new grant round — resets it. */
                attemptsThisRound: 0,
            };
            this._policies.set(sessionId, p);
        }
        return p;
    }

    /** Real session end (detach/leave): drop the history. WS reconnects do
     *  NOT call this — only the terminal's session-teardown path may. */
    disposePolicy(sessionId) {
        this._policies.delete(sessionId);
        const t = this._stableTimers.get(sessionId);
        if (t) { clearTimeout(t); this._stableTimers.delete(sessionId); }
    }

    /** The scheduler asks when the next probe/retry may run (epoch ms). */
    probeDueAt(sessionId) {
        const p = this._policies.get(sessionId);
        if (!p) return 0;
        return p.cooldownUntil || p.retryDueAt || 0;
    }

    /** UI asks whether this session is pinned by instability (drives the
     *  differentiated banner copy). */
    isUnstable(sessionId) {
        const p = this._policies.get(sessionId);
        return Boolean(p && (p.cooldownUntil > Date.now() || p.backoffIdx > 0));
    }

    _scheduleGentleRetry(s) {
        const p = this._policy(s.sessionId);
        const delay = s.relayAllowed === false
            ? SINGLE_RETRY_BLOCKED_MS : SINGLE_RETRY_RELAY_MS;
        p.retryDueAt = Date.now() + delay;
        this._setState(s, 'relay', 'retry-scheduled:' + Math.round(delay / 1000) + 's');
    }

    _noteShortFailure(s) {
        const p = this._policy(s.sessionId);
        const now = Date.now();
        p.shortFails.push(now);
        p.shortFails = p.shortFails.filter((t) => now - t <= UNSTABLE_WINDOW_MS)
            .slice(-UNSTABLE_TRIGGER);
        if (p.shortFails.length >= UNSTABLE_TRIGGER) {
            p.retryDueAt = 0;
            this._advanceLadder(s, 'unstable-pinned');
        } else {
            // Issue #15 F1: schedule one gentle retry without pinning or
            // blocking immediate grants.
            this._scheduleGentleRetry(s);
        }
    }

    _advanceLadder(s, detail) {
        const p = this._policy(s.sessionId);
        const ladder = s.relayAllowed === false
            ? PROBE_BACKOFF_BLOCKED : PROBE_BACKOFF_RELAY;
        const step = ladder[Math.min(p.backoffIdx, ladder.length - 1)];
        p.backoffIdx = Math.min(p.backoffIdx + 1, ladder.length);
        p.cooldownUntil = Date.now() + step;
        p.retryDueAt = 0;
        s.probing = false;
        this._setState(s, 'relay', detail + ':' + Math.round(step / 1000) + 's');
    }

    _resetPolicy(sessionId) {
        const p = this._policies.get(sessionId);
        if (!p) return;
        p.shortFails = [];
        p.backoffIdx = 0;
        p.cooldownUntil = 0;
        p.retryDueAt = 0;
        p.attemptsThisRound = 0;
    }

    /** A route change can invalidate a channel even while it still looks open. */
    onNetworkChange(materialChange = true) {
        if (materialChange) {
            for (const sid of this._policies.keys()) this._resetPolicy(sid);
        }
        const requery = [];
        for (const [sid, s] of this._sessions.entries()) {
            if (s.closed) continue;
            if (s.phase === 'active' || (s.phase === 'negotiating' && s.awaitingSwitch)) {
                // Native inspects the winning path with its existing authenticated
                // ping/pong. Older shells can keep using their normal watchdog.
                this._diag(s, 'p2p_check', { transport: s.transport });
                this._invoke('p2p_check_path', { attempt: s.attemptId }).catch(() => {});
            } else if (s.phase === 'relay' || s.phase === 'idle') {
                requery.push(sid);
            }
        }
        return requery;
    }

    /** Arm the STABLE_LIFE_MS proof clock: if the channel is still active
     *  when it fires, the network proved itself — clear the history and
     *  tell the UI the direct connection recovered. Only a session that
     *  WAS unstable reports recovery: a first-time healthy connection
     *  must not toast "restored" (codex round-2 #6). */
    _armStableProof(s) {
        this._clearStableProof(s);
        const sid = s.sessionId;
        const attemptId = s.attemptId;
        const policy = this._policy(sid);
        const hadInstability = policy.backoffIdx > 0 || policy.shortFails.length > 0;
        const t = setTimeout(() => {
            this._stableTimers.delete(sid);
            const cur = this._sessions.get(sid);
            if (!cur || cur.attemptId !== attemptId || cur.phase !== 'active') return;
            this._resetPolicy(sid);
            if (hadInstability && this._onStableResumed) {
                try {
                    this._onStableResumed(sid);
                } catch (e) {
                    console.warn('p2p: onStableResumed handler error', e);
                }
            }
        }, STABLE_LIFE_MS);
        this._stableTimers.set(sid, t);
    }

    _clearStableProof(s) {
        const t = this._stableTimers.get(s.sessionId);
        if (t) { clearTimeout(t); this._stableTimers.delete(s.sessionId); }
    }

    async _negotiate(s) {
        s.attempt += 1;
        s.attemptId = 'p2p-' + s.sessionId.slice(0, 8) + '-' + s.attempt + '-' + Math.random().toString(36).slice(2, 8);
        this._setState(s, 'negotiating');
        // Stale-attempt guard (codex review): the closure captures THIS
        // round's correlation id — a late open/failed from an abandoned
        // channel can neither resurrect the round nor kill the next one.
        const roundAttemptId = s.attemptId;
        // Overall deadline (2026-11-22) — armed BEFORE p2p_start, unlike the
        // per-stage timer below: STUN gathering and an unbounded DNS resolve
        // used to sit entirely outside every viewer-side budget.
        s.roundDeadlineTimer = setTimeout(() => {
            s.roundDeadlineTimer = null;
            if (!this._roundAlive(s, roundAttemptId)) return;
            const reject = s._negotiateReject;
            s._negotiateReject = null;
            if (reject) { reject(new Error('negotiation deadline')); return; }
            // The round is still inside an await with no reject handler to
            // call (typically a p2p_start that never settles) — settle it
            // here; a late start result dies on _roundAlive.
            this._abandonNegotiation(s);
        }, NEGOTIATE_OVERALL_TIMEOUT_MS);
        // Relay-first dwell: never ask for it while the relay is denied
        // (direct is the only path and must switch immediately).
        s.switchDwellRequested = s.relayAllowed === false ? 0 : Math.max(0, Math.min(
            SWITCH_DWELL_MAX_MS, Math.round(Number(this._switchDwellFor(s.sessionId)) || 0)));
        s.switchDwellMs = 0; // only the omtc ack unlocks a dwell
        s.sawFrames = false;

        // Everything inside — channel creation included — settles its OWN
        // round on failure, always against the round id captured at mint
        // time, never re-read from s.attemptId at catch time (a newer round
        // may already own the state; codex rounds 3+4: a makeChannel throw
        // outside the try used to strand the session in negotiating).
        try {
            const channel = this._makeChannel('channel');
            s.channel = channel;
            channel.onmessage = (ev) => this._onChannelEvent(s, ev, roundAttemptId);
            const localBlobB64 = await this._invoke('p2p_start', {
                attempt: s.attemptId,
                stun: s.stunAddr || null,
                onEvent: channel,
            });
            // Stale-round guard (codex round-2 #4): close()/reopen or a newer
            // grant may have replaced this round while p2p_start was pending.
            if (!this._roundAlive(s, roundAttemptId)) {
                this._invoke('p2p_close', { attempt: roundAttemptId }).catch(() => {});
                return;
            }
            // Batch 3b: offer the contiguous downlink watermark inside the
            // E2E-encrypted blob (omts never sees it). The blob is JSON the
            // viewer owns on its way through — no native command change.
            let offerBlob = localBlobB64;
            if (this._downlinkOffer || s.switchDwellRequested > 0) {
                try {
                    const blob = JSON.parse(atob(localBlobB64));
                    let changed = false;
                    if (this._downlinkOffer) {
                        const offered = this._downlinkOffer(s.sessionId);
                        if (offered !== null && offered !== undefined) {
                            blob.downlink_acked = offered;
                            changed = true;
                        }
                    }
                    // Relay-first dwell request (opaque to omts; the answerer
                    // echoes the honored value or omits it entirely).
                    if (s.switchDwellRequested > 0) {
                        blob.switch_dwell_ms = s.switchDwellRequested;
                        changed = true;
                    }
                    if (changed) offerBlob = btoa(JSON.stringify(blob));
                } catch (e) {
                    console.warn('p2p: offer blob injection failed', e);
                }
            }
            // The SIGNAL rides the encrypted WS data plane; omts records the
            // attempt (header.req_id = attemptId) and routes omtc's reply
            // back to this conn only.
            // R2/verify (issue #15): the SIGNAL consumes a seq of the SAME
            // stream as the retained input frames — it must not overtake
            // them on the wire (omtc's watermark would then swallow the
            // prefix). Flush first; _sendSignal's ws.send keeps the order.
            if (s.unacked.size && s.relayAllowed !== false) {
                this.replayUnackedOnWs(s.sessionId);
            }
            this._sendSignal(s.sessionId, s.attempt, s.attemptId, offerBlob);

            // Punch budget: bound the wait. A reply arriving later feeds
            // handleSignalReply; the timer below abandons the round.
            await new Promise((resolve, reject) => {
                s.negotiateTimer = setTimeout(() => {
                    s.negotiateTimer = null;
                    reject(new Error('negotiation timeout'));
                }, NEGOTIATE_TIMEOUT_MS);
                s._negotiateResolve = resolve;
                s._negotiateReject = reject;
            });
        } catch (e) {
            if (this._roundAlive(s, roundAttemptId)) this._abandonNegotiation(s);
            throw e;
        }
    }

    _onChannelEvent(s, ev, roundAttemptId) {
        // Tauri ipc Channel.onmessage receives the HostEvent value itself
        // ({kind:'frame', data}). The {data: <event>} form below is the
        // injected-test harness shape — keep accepting it, but never strip
        // the REAL shape (whose `data` is the base64 payload of a frame
        // event, not a wrapper).
        const payload = (ev && typeof ev === 'object' && ev.kind !== undefined)
            ? ev
            : (ev && typeof ev === 'object' && ev.data !== undefined && ev.data && typeof ev.data === 'object'
                ? ev.data : ev);
        const kind = payload && payload.kind;
        // Stale-attempt guard (review): channel events carry no attempt
        // correlation — outside negotiating/active the round is dead, and a
        // late Open must not resurrect it (nor a late Failed kill the next
        // round). The closure-captured round id tightens this further: a
        // stale channel's events die even while a NEW round sits in
        // negotiating/active (codex review).
        if (!this._roundAlive(s, roundAttemptId)) return;
        if (s.phase !== 'negotiating' && s.phase !== 'active') return;
        if (kind === 'open') {
            if (s.negotiateTimer) {
                clearTimeout(s.negotiateTimer);
                s.negotiateTimer = null;
            }
            if (s.roundDeadlineTimer) {
                clearTimeout(s.roundDeadlineTimer);
                s.roundDeadlineTimer = null;
            }
            s._negotiateReject = null;
            if (s._negotiateResolve) {
                const r = s._negotiateResolve;
                s._negotiateResolve = null;
                r();
            }
            s.openedAt = Date.now();
            s.transport = (payload && typeof payload.transport === 'string'
                && (payload.transport === 'tcp' || payload.transport === 'udp'))
                ? payload.transport : null;
            this._diag(s, 'channel_open', {
                attempt: roundAttemptId,
                dwellMs: s.switchDwellMs,
                transport: s.transport,
            });
            // Arm the receive-side ordering BEFORE the first frame can be
            // accepted (terminal chains both carriers on _recvQueue, so the
            // activation lands ahead of anything that arrives after Open).
            // A legacy (non-3b) round ignores it: no gate to arm.
            this._onChannelOpen?.(s.sessionId);
            if (s.switchDwellMs > 0) {
                // Relay-first (2026-11-22): the channel is open but the
                // network has not proven it can carry traffic. Keep the
                // relay as the active transport for the dwell; omtc holds
                // its fan-out/filter flip for D + margin too. A failure in
                // this window is a plain fallback that never switched —
                // no omts filter, no black hole.
                s.awaitingSwitch = true;
                s.switchTimer = setTimeout(() => {
                    s.switchTimer = null;
                    if (!this._roundAlive(s, roundAttemptId) || !s.awaitingSwitch) return;
                    s.awaitingSwitch = false;
                    this._activate(s, roundAttemptId);
                }, s.switchDwellMs);
                return;
            }
            this._activate(s, roundAttemptId);
        } else if (kind === 'frame') {
            // During a relay-first dwell the viewer is still on the relay,
            // but omtc may begin fan-out right as the dwell expires — accept
            // those early frames instead of dropping a seq the gate would
            // then treat as a gap (duplicates vs the relay copy die on the
            // anti-replay check).
            if (s.phase !== 'active' && !s.awaitingSwitch) return; // stale attempt
            s.sawFrames = true;
            const bytes = P2pClient._b64decode(payload.data || '');
            try {
                this._onFrame(s.sessionId, bytes, () =>
                    this._roundAlive(s, roundAttemptId) && this.acceptsFrames(s.sessionId));
            } catch (e) {
                console.warn('p2p: onFrame handler error', e);
            }
        } else if (kind === 'probe') {
            const sample = payload.sample;
            if (sample && typeof sample === 'object') this._diag(s, 'p2p_probe', {
                result: sample.result, handover: sample.handover, attempt: sample.attempt,
                rttMs: sample.rttMs, budgetMs: sample.budgetMs, transport: payload.transport,
            });
        } else if (kind === 'failed') {
            this._fallback(s, payload.reason || 'channel failed');
        }
    }

    /** The channel takes over the viewer's data plane. Called at Open when
     *  no dwell was negotiated, or at Open+D when omtc acknowledged one. */
    _activate(s, roundAttemptId) {
        if (!this._roundAlive(s, roundAttemptId) || s.phase !== 'negotiating') return;
        s.activeOpenedAt = Date.now();
        const pol = this._policies.get(s.sessionId);
        if (pol) pol.retryDueAt = 0;
        this._armStableProof(s);
        this._setState(s, 'active', s.probing ? 'probe-active' : undefined);
        this._diag(s, 'switched', {
            attempt: roundAttemptId,
            afterOpenMs: s.openedAt ? Date.now() - s.openedAt : 0,
        });
        // R2 root-cause (issue #15): a retained tail parked by a
        // relay-blocked fallback rides the new channel FIRST — the WS
        // could never flush it, so the channel is its only transport.
        // Sent ascending; omtc's contiguous-prefix gate tolerates
        // interleaving with newer routeOutbound submissions (it parks
        // them until this prefix lands). Frames STAY in `unacked` — the
        // ack watermark (contiguous since the gate) only covers them
        // once omtc actually decrypted them, and duplicates die
        // idempotently on the gate's replay screen.
        if (!s.unacked.size) return;
        // Snapshot for ORDER, live map for MEMBERSHIP: a NACK can
        // land mid-replay and drop seqs from `unacked` — a frame
        // the receiver already abandoned must not be re-sent (it
        // would only die as a replay there). Verify8 30s-chain.
        const resend = [...s.unacked.entries()].sort((a, b) => a[0] - b[0]);
        (async () => {
            for (const [seq, bytes] of resend) {
                if (!this._roundAlive(s, roundAttemptId)) return;
                if (!s.unacked.has(seq)) continue; // NACKed meanwhile
                try {
                    await this._sendNativeBounded(roundAttemptId, bytes);
                } catch (e) {
                    // The channel that JUST opened cannot carry the
                    // prefix — fail the round; the retained tail
                    // keeps waiting for the next transport (WS
                    // flush if relay reopens, else the next
                    // channel's Open).
                    console.warn('p2p: open replay send failed:', e && e.message);
                    if (this._roundAlive(s, roundAttemptId)) {
                        this._fallback(s, 'open replay failed');
                    }
                    return;
                }
            }
        })();
    }

    /**
     * omtc's SIGNAL reply arrived (decrypted data-plane message routed
     * here by terminal.js). Completes the handshake on the native side.
     * `reqId` is the reply's header.req_id — the round's attempt id. The
     * numeric `attempt` alone cannot prove provenance: the counter starts
     * over when a closed session state is re-created, so a stale reply
     * from the pre-close epoch could match the new round's count and load
     * old ICE credentials into the fresh endpoint (issue #15 F14).
     */
    async handleSignalReply(sessionId, attempt, blobB64, reqId) {
        const s = this.state(sessionId);
        if (!s || s.attempt !== attempt || s.phase !== 'negotiating') return;
        if (!reqId || !s.attemptId || s.attemptId !== reqId) return;
        const roundAttemptId = s.attemptId;
        // Batch 3b: peek at omtc's answer for the capability bit. The blob
        // still goes to the driver untouched; the answer only tells US
        // whether the downlink-unacked semantics are on for this channel.
        if (this._onDownlinkAccepted || s.switchDwellRequested > 0) {
            try {
                const answer = JSON.parse(atob(blobB64));
                if (this._onDownlinkAccepted && answer && answer.downlink_3b === true) {
                    // The answer carries omtc's CURRENT per-session downlink
                    // seq — the negotiated base the viewer's watermark starts
                    // from (codex round 3).
                    this._onDownlinkAccepted(s.sessionId, Number(answer.downlink_base || 0));
                }
                // Relay-first: dwell ONLY when the answerer echoed it. A
                // legacy omtc flips at Open; a one-sided viewer delay would
                // black-hole exactly the D the viewer waits.
                if (s.switchDwellRequested > 0) {
                    const ack = Number(answer && answer.switch_dwell_ack_ms);
                    s.switchDwellMs = Number.isFinite(ack) && ack > 0
                        ? Math.min(ack, s.switchDwellRequested, SWITCH_DWELL_MAX_MS) : 0;
                }
            } catch (e) { /* undecodable answer: legacy behavior */ }
        }
        try {
            await this._invoke('p2p_signal_in', { attempt: s.attemptId, blob: blobB64 });
        } catch (e) {
            console.warn('p2p: signal_in failed:', e && e.message);
            // Stale-round guard: a late rejection must not kill a NEWER
            // round (codex round-2 #4) — only the still-current one falls
            // back.
            if (this._roundAlive(s, roundAttemptId)) this._fallback(s, 'signal_in failed');
        }
    }

    /**
     * The §5.1 switch barrier, called INSIDE proto.js's `_sendQueue`
     * serialization: exactly one frame at a time asks where it goes.
     * Returns true when the frame was consumed by the channel (caller
     * must not WS-send it); false → caller sends via WS.
     */
    async routeOutbound(sessionId, frameBytes, seq) {
        const s = this._sessions.get(sessionId);
        if (!s) return false;
        // R2/verify (issue #15): retained frames must reach the wire
        // BEFORE any newer frame of the same seq stream — omtc's
        // watermark would otherwise swallow them (the newer frame's seq
        // commits first, the retained prefix then reads as replayed).
        // The _sendQueue serializes us with the caller's WS send, and
        // ws.send preserves order, so an in-place flush is enough.
        if (s.phase !== 'active' && s.unacked.size
            && s.relayAllowed !== false) {
            this.replayUnackedOnWs(sessionId);
        }
        if (s.phase !== 'active') return false;

        // In-flight cap (§5.1): pause submissions until the ack drain (or
        // a fallback) brings us below. Backpressure, never drop.
        if (s.unackedBytes >= MAX_UNACKED_BYTES) {
            await new Promise((resolve) => s.drainWaiters.push(resolve));
            if (s.phase !== 'active') return false; // fell back while parked
        }

        s.unacked.set(seq, frameBytes);
        s.unackedBytes += frameBytes.length;
        if (seq > s.lastSentSeq) s.lastSentSeq = seq;
        const sendAttemptId = s.attemptId;
        try {
            // Bounded (2026-11-22): the native SCTP retry loop has no
            // deadline, and this await sits inside the per-session send
            // queue — one wedged channel used to freeze all input. A
            // timeout is a transport failure: fall back and replay.
            await this._sendNativeBounded(s.attemptId, frameBytes);
            return true;
        } catch (e) {
            console.warn('p2p: send failed — falling back to relay:', e && e.message);
            // The caller sends this frame over the WS on our `false` return;
            // keep `_fallback` from replaying that same seq a second time.
            if (this._roundAlive(s, sendAttemptId)) this._fallback(s, 'send failed', seq);
            // But a channel-failure EVENT may have won the race and already
            // replayed this seq onto the WS (a successful replay deletes it
            // from the tail). Then the caller must not send it again — that
            // was the same-seq double WS write the round-2 review found.
            if (s.phase !== 'active' && !s.unacked.has(seq)) return true;
            return false;
        }
    }

    /**
     * The caller's WS fallback actually handed `seq` to the relay socket
     * (proto.js, after routeOutbound returned false). A send-timeout
     * fallback deliberately kept the frame in the unacked tail (skipSeq)
     * so the WS could own the retry; now that the handoff happened, the
     * tail must forget it — otherwise the NEXT routeOutbound would replay
     * it and put the same seq on the wire twice (codex review round 2).
     * A refused/throwing WS send never calls this, so the tail survives
     * for the next reconnect-settle point.
     */
    confirmWsSent(sessionId, seq) {
        const s = this._sessions.get(sessionId);
        if (!s) return;
        const bytes = s.unacked.get(seq);
        if (bytes === undefined) return;
        s.unacked.delete(seq);
        s.unackedBytes = Math.max(0, s.unackedBytes - bytes.length);
    }

    /**
     * proto.js's relay-blocked drop path: the frame CONSUMED a seq and
     * has no transport (policy forbids the WS, channel not active) —
     * retain it in the unacked tail so the next channel's Open (or a
     * relay-unblocked flush) can deliver it. Without this the seq
     * becomes a permanent hole on omtc's receive gate, the ACK stalls
     * at it, and the unacked back-pressure eventually stops the whole
     * stream (verify5 #4).
     */
    retainBlocked(sessionId, frameBytes, seq) {
        const s = this._sessions.get(sessionId);
        if (!s || s.unacked.has(seq)) return;
        if (s.unackedBytes + frameBytes.length > MAX_UNACKED_BYTES) {
            // Cap: keep what's retained, drop this one — same budget the
            // active path enforces (backpressure, never unbounded).
            console.warn('p2p: relay-blocked retain over budget — frame dropped');
            return;
        }
        s.unacked.set(seq, frameBytes);
        s.unackedBytes += frameBytes.length;
    }

    /**
     * TYPE_P2P_ACK (omtc → viewer, Class B via WS): header.seq = the
     * contiguous watermark of OUR stream omtc has dispatched in order,
     * header.ack_abandoned = seqs omtc gave up on (never arrived, or
     * dispatch-refused past the retry window). Abandoned seqs drop from
     * the unacked tail BY AGREEMENT — the content is lost with both
     * sides knowing, never silently behind the watermark (issue #15).
     */
    handleAck(sessionId, watermark, abandoned, reset) {
        const s = this._sessions.get(sessionId);
        if (!s) return;
        // `reset` marks a range abandonment: omtc reports the jump
        // target AS the watermark (ack_seq), so the ordinary sweep below
        // IS the range execution — everything at or below the watermark
        // that was not individually NACKed is dropped by that sweep.
        // The flag itself carries no extra action today (no
        // per-seq receipt UI); it exists on the wire so future
        // consumers can tell "confirmed delivered" from "abandoned by
        // range".
        void reset;
        // Abandonments are processed even when the watermark itself did
        // not move (a NACK-only tick) and regardless of ackedSeq.
        if (Array.isArray(abandoned) && abandoned.length) {
            for (const seq of abandoned) {
                const bytes = s.unacked.get(seq);
                if (bytes !== undefined) {
                    s.unackedBytes -= bytes.length;
                    s.unacked.delete(seq);
                }
            }
        }
        // verify7 F5: ANY of these paths can bring unackedBytes back
        // under the cap — the drain waiters must be released even when
        // the watermark itself did not move.
        const maybeWake = () => {
            if (s.unackedBytes < MAX_UNACKED_BYTES) {
                const waiters = s.drainWaiters;
                s.drainWaiters = [];
                for (const w of waiters) w();
            }
        };
        maybeWake();
        if (watermark <= s.ackedSeq) return;
        s.ackedSeq = watermark;
        for (const seq of s.unacked.keys()) {
            if (seq <= watermark) {
                const bytes = s.unacked.get(seq);
                s.unackedBytes -= bytes.length;
                s.unacked.delete(seq);
            }
        }
        maybeWake();
    }

    /**
     * Channel death / send failure → relay. Replay every unacked frame in
     * seq order through the WS (identical ciphertext; omtc's watermark
     * drops race-window duplicates), then stay relay until the next grant.
     *
     * Relay allowlist §5: when the grant's policy says this viewer may NOT
     * fall back, the unacked frames are dropped (never replayed via WS),
     * the phase still leaves `active`, and `wsRelayBlocked` gates the WS
     * send path until the next grant re-negotiates a channel.
     */
    _fallback(s, reason, skipSeq = null) {
        if (s.phase === 'relay') return;
        const wasActive = s.phase === 'active';
        s.phase = 'relay';
        this._diag(s, 'fallback', { reason, wasActive, transport: s.transport });
        this._clearRoundTimers(s);
        // Settle, never strand: the negotiate awaiter (if parked waiting
        // for Open) must return — its round is over. Resolving (not
        // rejecting) keeps the already-handled failure from re-entering
        // the catch path (codex round-4 leftover).
        if (s._negotiateResolve) {
            const r = s._negotiateResolve;
            s._negotiateResolve = null;
            r();
        }
        this._clearStableProof(s);
        // Instability bookkeeping. Only the network's failures count — an
        // intentional close() (user detach / WS-down cleanup) never does.
        //  - active→dead inside STABLE_LIFE_MS: a short life (see below)
        //  - negotiating→dead (native failed / signal failure): the round
        //    never opened — for CGNAT users this is the MORE common shape,
        //    so it feeds the same counter (codex round-2 #2/#3: without it
        //    a relay-blocked viewer's very first failures schedule nothing).
        if (reason !== 'closed') {
            if (wasActive) {
                const lifetime = Date.now() - (s.activeOpenedAt || Date.now());
                if (lifetime >= STABLE_LIFE_MS) {
                    // Path proved itself stable before dropping: clear any old
                    // instability history, then schedule one grant-budgeted
                    // gentle recovery so even a relay-blocked session does not
                    // lose its only input path with no retry due.
                    this._resetPolicy(s.sessionId);
                    this._scheduleGentleRetry(s);
                } else if (s.probing) {
                    this._advanceLadder(s, 'probe-short-lived');
                } else {
                    this._noteShortFailure(s);
                }
            } else {
                // !wasActive && not an intentional close ⇒ the round died
                // in negotiating (native failed / signal failure). _fallback
                // runs AFTER the phase flip, so recognize it by wasActive —
                // the probing flag says whether it was a cooldown probe.
                if (s.probing) {
                    this._advanceLadder(s, 'probe-no-channel');
                } else {
                    this._noteShortFailure(s);
                }
            }
        }
        s.probing = false;
        s.transport = null;
        const unacked = [...s.unacked.entries()].sort((a, b) => a[0] - b[0]);
        const waiters = s.drainWaiters;
        s.drainWaiters = [];
        for (const w of waiters) w();
        this._invoke('p2p_close', { attempt: s.attemptId }).catch(() => {});
        // Invalidate the round: a late p2p_start resolution (success OR
        // rejection) must not pass _roundAlive afterwards. Without this a
        // stale start success still minted a SIGNAL + timeout and the same
        // failure got counted twice, pinning the session early (codex r3).
        s.attemptId = null;
        const relayBlocked = s.relayAllowed === false;
        if (!s.closed && wasActive && !relayBlocked) {
            // F5 (issue #15): replay in seq order and STOP at the first
            // unsent frame — a dead WS must not silently swallow the tail.
            // The remainder stays in `unacked` for replayUnackedOnWs()
            // (the reconnect-settle point), and omtc's watermark dedup
            // makes the eventual re-send idempotent.
            // `skipSeq` is the routeOutbound frame: its caller re-sends it
            // over the WS itself after our `false` return, so replaying it
            // here would put the same seq on the wire twice.
            for (const [seq, bytes] of unacked) {
                if (skipSeq !== null && seq === skipSeq) continue;
                let sent = false;
                try {
                    sent = this._sendViaWs(s.sessionId, bytes) !== false;
                } catch (e) {
                    console.warn('p2p: unacked replay send error', e);
                }
                if (sent) {
                    s.unacked.delete(seq);
                    s.unackedBytes -= bytes.length;
                } else {
                    break; // keep the ordered remainder for the WS retry
                }
            }
        } else if (!s.closed) {
            // R2 (impl review): a TRANSPORT failure (channel died before
            // Open, WS down, a later round failing) must not clear frames
            // retained earlier in the same E2E epoch — they may still be
            // undelivered input. Try the flush now; whatever refuses stays
            // for the next reconnect-settle point. Only a real session
            // close (below) discards them.
            this.replayUnackedOnWs(s.sessionId);
        }
        if (s.closed) {
            s.unacked.clear();
            s.unackedBytes = 0;
        }
        if (relayBlocked && wasActive) {
            // Rate-limit: this is a policy state, not an error storm.
            const now = Date.now();
            if (!s._blockedWarnAt || now - s._blockedWarnAt > 10000) {
                s._blockedWarnAt = now;
                console.warn('p2p: relay fallback blocked by policy — input waits for the direct channel');
            }
        }
        this._setState(s, 'relay', relayBlocked ? reason + ' (relay blocked)' : reason);
    }

    /**
     * F5 (issue #15): flush frames a fallback kept because the WS was
     * down at that moment. Called at the reconnect-settle point (WS open +
     * E2E re-ready). In-order, stop at the first refusal; omtc's watermark
     * drops duplicates, so re-sending frames that DID arrive is harmless.
     * While active the channel owns delivery — nothing to do.
     */
    replayUnackedOnWs(sessionId) {
        const s = this._sessions.get(sessionId);
        if (!s || s.closed || s.phase === 'active') return;
        // R5 (impl review): honor the relay policy — a grant that flipped
        // relayAllowed to false between the fallback and this flush must
        // not push frames over the WS; they stay retained (the next
        // direct channel's negotiation carries the epoch forward).
        if (this.wsRelayBlocked(sessionId)) return;
        if (!s.unacked.size) return;
        const unacked = [...s.unacked.entries()].sort((a, b) => a[0] - b[0]);
        for (const [seq, bytes] of unacked) {
            let sent = false;
            try {
                sent = this._sendViaWs(sessionId, bytes) !== false;
            } catch (e) {
                break;
            }
            if (!sent) break;
            s.unacked.delete(seq);
            s.unackedBytes -= bytes.length;
        }
        if (s.unacked.size === 0) s.unackedBytes = 0;
    }

    /**
     * Relay allowlist §5: when true, the WS send path must drop viewer
     * input frames for this session (policy forbids the relayed fallback;
     * the next grant round re-negotiates the direct channel).
     */
    wsRelayBlocked(sessionId) {
        const s = this._sessions.get(sessionId);
        return Boolean(s && s.relayAllowed === false && s.phase !== 'active');
    }

    /**
     * Teardown invariant (§5.6): any WS close code, session detach,
     * identity invalidation, window close. Also called when E2E keys are
     * lost (the channel's ciphertext is undecryptable after re-auth).
     */
    async close(sessionId) {
        const s = this._sessions.get(sessionId);
        this._closedSessions.add(sessionId);
        if (!s) return;
        // Flag the teardown BEFORE falling back so the relay-blocked notice
        // latch never fires for an intentional close.
        s.closed = true;
        this._fallback(s, 'closed');
        this._sessions.delete(sessionId);
    }

    /**
     * A new grant round is starting (the caller is about to re-query, on a
     * settled WS epoch) — lift the tombstone so `onGrant` may re-create
     * state. Only ever called from the grant-query path, never from an
     * in-flight grant: the tombstone's whole job is to drop those.
     */
    reopen(sessionId) {
        this._closedSessions.delete(sessionId);
        // A new grant round starts here (this is only called from the
        // query path): refresh the punch budget so probes can keep running
        // instead of exhausting the lifetime budget of the first state
        // (codex review "budget exhausts forever"). The instability pin is
        // deliberately NOT touched — a fresh query is not proof the network
        // changed.
        this._policy(sessionId).attemptsThisRound = 0;
    }

    /** Test/teardown: close everything (window close). */
    async closeAll() {
        for (const sid of [...this._sessions.keys()]) {
            await this.close(sid);
        }
    }

    static _b64encode(bytes) {
        if (bytes.toBase64) return bytes.toBase64();
        let bin = '';
        for (let i = 0; i < bytes.length; i += 0x8000) {
            bin += String.fromCharCode.apply(null, bytes.subarray(i, i + 0x8000));
        }
        return btoa(bin);
    }

    static _b64decode(b64) {
        if (Uint8Array.fromBase64) return Uint8Array.fromBase64(b64);
        const bin = atob(b64);
        const out = new Uint8Array(bin.length);
        for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
        return out;
    }
}
