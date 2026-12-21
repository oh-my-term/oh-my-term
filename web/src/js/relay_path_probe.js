// RTT samples are shared only by sockets using the same omts route.
class RelayPathHealth {
    constructor() {
        this.rtt = null;
        this.variation = 0;
        this.weakLevel = 0;
        this.cleanSamples = 0;
        this.lastTimeoutAt = -Infinity;
        this.lastEcho = null;
    }

    noteTimeout(startedAt, now) {
        // Concurrent checks of one route can fail on the same outage.
        if (this.lastTimeoutAt > startedAt) return;
        this.lastTimeoutAt = now;
        this.weakLevel = Math.min(3, this.weakLevel + 1);
        this.cleanSamples = 0;
    }

    sample(rtt, late) {
        if (this.rtt === null) {
            this.rtt = rtt;
            this.variation = rtt / 2;
        } else {
            this.variation += (Math.abs(this.rtt - rtt) - this.variation) / 4;
            this.rtt += (rtt - this.rtt) / 8;
        }
        if (late || this.rtt > 400 || this.variation > 150) {
            this.weakLevel = Math.min(3, this.weakLevel + 1);
            this.cleanSamples = 0;
        } else if (this.weakLevel && ++this.cleanSamples >= 6) {
            this.weakLevel--;
            this.cleanSamples = 0;
        }
    }

    retryMs() {
        if (this.rtt === null) return 1_250;
        return Math.min(2_500, Math.max(1_000, this.rtt + 4 * this.variation));
    }

    deadlineMs() {
        return this.weakLevel ? 6_000 + 2_000 * this.weakLevel : 4_500;
    }
}

// A probe confirms the viewer↔omts WebSocket only. It never feeds the
// authenticated omtc watchdog and never blocks terminal input.
class RelayPathProbe {
    constructor(send, onResult, clock = () => performance.now(), observe = null,
        health = new RelayPathHealth(), minimumDeadline = () => 0, pendingBytes = () => 0) {
        this._send = send;
        this._onResult = onResult;
        this._clock = clock;
        this._observe = observe;
        this._health = health;
        this._minimumDeadline = minimumDeadline;
        this._pendingBytes = pendingBytes;
        this._source = Symbol();
        this._lastReplyAt = clock();
        this._sample();
        this._sampling = setInterval(() => this._sample(), 25_000);
    }

    get checking() {
        return this._check?.handover === true;
    }

    _sample() {
        if (!this._check && !document.hidden) this._start(false);
    }

    check() {
        if (document.hidden || this.checking) return;
        // A pre-handover sample cannot answer for the path after the change.
        this.cancel();
        this._start(true, true);
    }

    checkAfterInput() {
        if (document.hidden) return;
        // Quiet-period sampling only learns. Input makes an in-flight
        // sample actionable or starts a new check if the echo is old.
        if (this._check) this._check.recover = true;
        else if (this._clock() - this._lastReplyAt >= 5_000) this._start(false, true);
    }

    setHealth(health) {
        this.cancel();
        this._health = health;
    }

    noteInbound() {
        if (this._check) this._check.lastInbound = this._clock();
    }

    _report(sample) {
        try { this._observe?.(sample); } catch (_) { /* diagnostics only */ }
    }

    _start(handover, recover = false) {
        const now = this._clock();
        const retryMs = this._health.retryMs();
        const windowMs = Math.max(this._health.deadlineMs(), this._minimumDeadline());
        this._check = { handover, recover, retryMs, startedAt: now, deadline: now + windowMs, windowMs,
            sent: new Map(), skipped: false, awaiting: null, replyDueAt: 0, extended: false, lastInbound: -Infinity,
            queued: 0, queueProgressAt: now };
        this._tick(this._check);
    }

    _tick(check) {
        if (this._check !== check) return;
        if (document.hidden) {
            this.cancel();
            return;
        }
        const now = this._clock();
        const queued = this._pendingBytes();
        if (!check.queued || queued < check.queued) check.queueProgressAt = now;
        check.queued = queued;
        if (check.awaiting && now >= check.replyDueAt) {
            this._report({ ...check.awaiting, result: 'timeout', handover: check.handover });
            check.awaiting = null;
        }
        if (now >= check.deadline) {
            const stalledQueue = queued > 0 && now - check.queueProgressAt >= check.retryMs;
            const failed = check.sent.size >= 2 || stalledQueue;
            const echo = this._health.lastEcho;
            const peerHealthy = echo && echo.source !== this._source && now - echo.at <= 2_500;
            // Output, buffer progress, and a sibling's echo are hints for a
            // short grace interval. The current socket still needs its echo.
            if (check.recover && failed && !check.extended && (peerHealthy
                || now - check.lastInbound <= 1_000 || (queued > 0 && !stalledQueue))) {
                check.extended = true;
                check.deadline = now + check.retryMs;
                this._timeout = setTimeout(() => this._tick(check), check.sent.size < 3 ? 0 : check.retryMs);
                return;
            }
            this._check = null;
            if (!failed) return;
            this._health.noteTimeout(check.startedAt, now);
            if (check.recover) this._onResult(false, undefined);
            return;
        }

        const attempt = check.sent.size + 1;
        let wakeAt = check.awaiting ? check.replyDueAt : check.deadline;
        if (!check.awaiting && attempt <= 3 && check.deadline - now >= 1_000) {
            const nonce = Array.from(crypto.getRandomValues(new Uint8Array(12)),
                (byte) => byte.toString(16).padStart(2, '0')).join('');
            if (this._send(nonce, check.handover)) {
                const budgetMs = Math.min(check.deadline - now, check.retryMs * (1 + (attempt - 1) / 2));
                check.awaiting = { attempt, budgetMs };
                check.sent.set(nonce, { at: now, ...check.awaiting });
                check.replyDueAt = now + budgetMs;
                wakeAt = check.replyDueAt;
                if (check.handover) this._report({ ...check.awaiting, result: 'sent', handover: true });
            } else {
                if (!check.skipped) this._report({ result: 'skipped', handover: check.handover, attempt });
                check.skipped = true;
                wakeAt = Math.min(wakeAt, now + 250);
            }
        }
        if (queued > 0) wakeAt = Math.min(wakeAt, now + 250);
        this._timeout = setTimeout(() => this._tick(check), wakeAt - now);
    }

    receive(nonce) {
        const check = this._check;
        const sample = check?.sent.get(nonce);
        if (!sample) return;
        const now = this._clock();
        const rtt = now - sample.at;
        const lateReply = rtt > sample.budgetMs || check.sent.size > 1;
        this._lastReplyAt = now;
        this._health.sample(rtt, lateReply);
        this._health.lastEcho = { at: now, source: this._source };
        this._report({ result: 'ok', handover: check.handover, rttMs: rtt,
            attempt: sample.attempt, budgetMs: sample.budgetMs, lateReply,
            weakLevel: this._health.weakLevel, windowMs: check.windowMs });
        clearTimeout(this._timeout);
        this._check = null;
        if (check.handover) this._onResult(true, rtt);
    }

    cancel() {
        clearTimeout(this._timeout);
        if (this.checking) this._report({ result: 'cancelled', handover: true });
        this._check = null;
    }

    stop() {
        this.cancel();
        clearInterval(this._sampling);
    }
}
