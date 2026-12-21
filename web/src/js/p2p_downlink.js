// Batch 3b (#210 §5.1): the viewer's contiguous gate for omtc's downlink
// stream + the TYPE_P2P_ACK scheduler.
//
// The ACK watermark is CONTIGUOUS: `seq` = highest S such that every frame
// ≤ S was authenticated and committed in order (0 valid = nothing yet). A
// receiver never acks past a gap — out-of-order frames are STAGED (bounded)
// and the withheld ack is what tells omtc to replay its unacked log.
// Addressed-SIGNAL holes are not guessable: omtc attests them (heartbeat
// `downlink_aux`), and only attested holes let the frontier jump.
//
// Pure state machine — no DOM, no WS: the caller feeds frames and drains
// what comes back. Timers live here (ack throttle); the send callback is
// injected so jsdom tests drive everything without a socket.

/** Frames committed since the last ack before we must send one. */
export const ACK_MAX_FRAMES = 16;
/** Bytes committed since the last ack before we must send one. */
export const ACK_MAX_BYTES = 256 * 1024;
/** Max delay between commits and the ack that covers them. */
export const ACK_MAX_DELAY_MS = 200;
/** Anti-burst floor between two acks. */
export const ACK_MIN_INTERVAL_MS = 20;
/** Idle repeat: re-ack the watermark so a lost tail ack can't deadlock the
 * sender's log drain (a repeat never lies — it re-states the frontier). */
export const ACK_IDLE_REPEAT_MS = 1000;
/** Staging bounds — a 3b receiver holds at most this much out-of-order
 * ciphertext while a gap is unfilled. Overflow requests a refresh (output
 * recovery); the ack stays pinned, so omtc's replay still heals the gap. */
export const MAX_STAGED_FRAMES = 256;
export const MAX_STAGED_BYTES = 1024 * 1024;

export class P2pDownlink {
    constructor(sessionId, opts) {
        this.sessionId = sessionId;
        this._sendAck = opts && opts.sendAck;
        this._onOverflow = opts && opts.onOverflow;
        /** Contiguous watermark: every seq ≤ acked is committed. */
        this.acked = 0;
        /** False until the first frame pins the stream start (the offer's
         * base). An ack before any frame would claim data we never saw. */
        this._started = false;
        /** Next undelivered seq after `acked` — equals acked + 1 unless a
         * hole sits right above the frontier. */
        this._next = 1;
        /** Attested skipped seqs awaiting the frontier to reach them. */
        this._holes = new Set();
        /** seq → staged frame context (out-of-order, undecryptable yet). */
        this._staged = new Map();
        this._stagedBytes = 0;
        this._stagedOverflow = false;
        /** Ack accounting. */
        this._pendingFrames = 0;
        this._pendingBytes = 0;
        this._lastAckAt = 0;
        this._ackTimer = null;
        this._idleTimer = null;
        this.active = false;       // 3b negotiated (omtc answered downlink_3b)
    }

    /** Activate after omtc's SIGNAL answer carried downlink_3b. `base` is
     * the watermark we offered at negotiation (everything below it reached
     * us before this channel existed). */
    activate(base) {
        this.active = true;
        // The negotiated base (omtc's current per-session downlink seq at
        // answer time) is the watermark start on EVERY activation: content
        // below it reached the viewer via the attach snapshot or the relay
        // history, and any staged state from a previous activation is
        // obsolete by the same argument.
        this.acked = base;
        this._next = base + 1;
        this._started = true;
        this._holes.clear();
        this._stagedBytes = 0;
        this._stagedOverflow = false;
        this._staged.clear();
        this._pendingCursor = null;
        // The max-delay throttle measures from activation, not from epoch 0.
        // Backdate one floor interval: activation is not an ack, so the
        // first watermark must never be floor-held.
        this._lastAckAt = Date.now() - ACK_MIN_INTERVAL_MS;
        this._armIdleTimer();
    }

    deactivate() {
        this.active = false;
        if (this._ackTimer) { clearTimeout(this._ackTimer); this._ackTimer = null; }
        if (this._idleTimer) { clearTimeout(this._idleTimer); this._idleTimer = null; }
    }

    /**
     * Gate one downlink frame BEFORE decrypt/commit.
     * Returns 'commit' (contiguous — process it now), 'dup' (≤ acked:
     * replayed duplicate — drop), or 'stage' (a gap sits below — park it;
     * the caller stashes the frame context and returns).
     */
    gate(seq) {
        if (!this.active) return 'commit'; // legacy mode: today's semantics
        if (seq <= this.acked) return 'dup';
        if (seq === this._next) return 'commit';
        return 'stage';
    }

    /** Park an out-of-order frame. The ack stays pinned below the oldest
     * gap so omtc replays. Codex round 7 finding 6: past the hard cap the
     * OLDEST staged seq is evicted (and the overflow signal fires once) —
     * a refusal would strand a hole that the refresh cannot re-baseline
     * (the snapshot itself arrives as a staged frame and would be refused
     * by the same full buffer). Eviction is loss-free: the ack frontier
     * never advances past the evicted seq, so omtc's unacked log — and the
     * refresh snapshot — re-deliver it. */
    stage(seq, item) {
        const bytes = item && item.bytes ? item.bytes : 0;
        const staged = this._staged.get(seq);
        if (staged) {
            if (!staged.ownsFrame || staged.ownsFrame()) return true;
            this._staged.delete(seq);
            this._stagedBytes -= staged.bytes || 0;
        }
        while (this._staged.size >= MAX_STAGED_FRAMES
            || (bytes > 0 && this._stagedBytes + bytes > MAX_STAGED_BYTES)) {
            if (this._staged.size === 0) {
                // Lone oversized frame: nothing to evict — admit with
                // overshoot and still ask for the refresh.
                if (!this._stagedOverflow) {
                    this._stagedOverflow = true;
                    if (this._onOverflow) {
                        try { this._onOverflow(); } catch (e) { /* caller's path */ }
                    }
                }
                break;
            }
            let oldest = null;
            for (const s of this._staged.keys()) {
                if (oldest === null || s < oldest) oldest = s;
            }
            const victim = this._staged.get(oldest);
            this._staged.delete(oldest);
            this._stagedBytes -= (victim && victim.bytes ? victim.bytes : 0);
            if (!this._stagedOverflow) {
                this._stagedOverflow = true;
                if (this._onOverflow) {
                    try { this._onOverflow(); } catch (e) { /* caller's path */ }
                }
            }
        }
        this._staged.set(seq, item);
        this._stagedBytes += bytes;
        return true;
    }

    /** Codex round 6: has this seq already been accounted for — staged as
     * an out-of-order business frame, or attested (a carrier whose content
     * was applied in place)? Carriers dedupe a second delivery of the same
     * control frame against it. */
    hasPendingSeq(seq) {
        return this._staged.has(seq) || this._holes.has(seq);
    }

    /** A frame was committed. Returns AT MOST ONE staged frame — the one
     * that just became contiguous. Its seq stays at _next until ITS OWN
     * advance() moves the watermark: the caller re-runs the returned item
     * through gate() (which now reads 'commit') and advance() again,
     * cascading one frame at a time. Eager multi-frame drain is a trap:
     * _next would jump past frames that never finished decrypt+commit,
     * their re-entrant gate would mis-stage them (silent loss), and the
     * ack would advance over frames the sender never saw committed. */
    advance(seq) {
        if (seq <= this.acked) return [];
        if (!this._started) {
            this._started = true;
            this.acked = seq;
            this._next = seq + 1;
        } else if (seq !== this._next) {
            // Non-contiguous commits are refused outright (codex round 2):
            // the frontier only ever moves via the contiguous path here or
            // via attestHoles(). Callers probing "is this contiguous?" pass
            // bypassed control frames — refusing keeps them from silently
            // skipping unstaged business frames.
            return [];
        } else {
            this.acked = seq;
            this._next = seq + 1;
        }
        // The frontier folds attested holes above it.
        while (this._holes.has(this._next)) {
            this._holes.delete(this._next);
            this.acked = this._next;
            this._next += 1;
        }
        const item = this._staged.get(this._next);
        if (item === undefined) {
            this._onCommitted();
            return [];
        }
        // Pop the staged frame but LEAVE _next on it: gate(item.seq) now
        // reads 'commit' and its advance() carries the cascade.
        this._staged.delete(this._next);
        this._stagedBytes -= (item && item.bytes ? item.bytes : 0);
        this._onCommitted();
        return [item];
    }

    /** omtc attested these seqs will never arrive (addressed delivery that
     * skips this viewer). Punching a hole can make ONE staged frame
     * contiguous — returned exactly like advance() does (at most one;
     * the caller re-runs it through gate() + advance()). */
    attestHoles(seqs) {
        for (const s of seqs || []) {
            if (s > this.acked && !this._staged.has(s)) this._holes.add(s);
        }
        // Holes right above the frontier fold into it immediately — that
        // moves the watermark, so the ack scheduler must hear about it.
        let moved = false;
        while (this._holes.has(this._next)) {
            this._holes.delete(this._next);
            this.acked = this._next;
            this._next += 1;
            moved = true;
        }
        const item = this._staged.get(this._next);
        if (item === undefined) {
            if (moved) this._onCommitted();
            return [];
        }
        this._staged.delete(this._next);
        this._stagedBytes -= (item && item.bytes ? item.bytes : 0);
        this._onCommitted();
        return [item];
    }

    /** 3b-mode snapshot boundary: remember the cursor the kv=0 BEGIN
     * carried; the encrypted boundary heartbeat applies it. */
    setPendingCursor(cursor) { this._pendingCursor = cursor; }
    takePendingCursor() {
        const c = this._pendingCursor;
        this._pendingCursor = null;
        return c;
    }

    stagingPressure() {
        return { frames: this._staged.size, bytes: this._stagedBytes };
    }

    _onCommitted() {
        this._pendingFrames += 1;
        const now = Date.now();
        const sinceLast = now - this._lastAckAt;
        if (this._pendingFrames >= ACK_MAX_FRAMES
            || this._pendingBytes >= ACK_MAX_BYTES
            || sinceLast >= ACK_MAX_DELAY_MS) {
            this.sendAck();
            return;
        }
        if (!this._ackTimer) {
            // Max delay counts from the LAST ack (not the first commit), so
            // the watermark never lags more than ACK_MAX_DELAY_MS behind.
            this._ackTimer = setTimeout(() => {
                this._ackTimer = null;
                this.sendAck();
            }, Math.max(ACK_MAX_DELAY_MS - sinceLast, 1));
        }
    }

    /** Caller notes the wire size of a committed frame (ack byte throttle). */
    noteBytes(n) { this._pendingBytes += n; }

    /** Send (or re-state) the contiguous watermark now. */
    sendAck() {
        if (!this.active) return;
        const since = Date.now() - this._lastAckAt;
        if (since < ACK_MIN_INTERVAL_MS) {
            // Anti-burst floor: hold the ack to just past the floor instead
            // of dropping it (a dropped watermark repeat is a lost one).
            if (!this._ackTimer) {
                this._ackTimer = setTimeout(() => {
                    this._ackTimer = null;
                    this.sendAck();
                }, ACK_MIN_INTERVAL_MS - since);
            }
            return;
        }
        this._lastAckAt = Date.now();
        this._pendingFrames = 0;
        this._pendingBytes = 0;
        if (this._ackTimer) { clearTimeout(this._ackTimer); this._ackTimer = null; }
        if (this._sendAck) {
            try { this._sendAck(this.acked); } catch (e) { /* caller's path */ }
        }
        this._armIdleTimer();
    }

    _armIdleTimer() {
        if (this._idleTimer) clearTimeout(this._idleTimer);
        this._idleTimer = setTimeout(() => {
            this._idleTimer = null;
            if (!this.active) return;
            if (this._started) this.sendAck();
            this._armIdleTimer();
        }, ACK_IDLE_REPEAT_MS);
    }

    /** Test/teardown. */
    dispose() { this.deactivate(); }
}
