// StallDetector — per-session "no data in N seconds" liveness detector.
//
// Security invariant: this module is driven ONLY by client-decrypted E2E data
// arrivals (via bump()). It MUST NOT have an input tied to any server-reported
// status — a compromised omts must not be able to silence the stall banner.
//
// Public API:
//   const d = new StallDetector({ timeoutMs: 30000 });
//   d.onStall(sid, () => showBanner(sid));  // register callback
//   d.arm(sid);                              // start/reset the timer
//   d.bump(sid);                             // reset on any E2E frame for sid
//   d.disarm(sid);                           // stop and clear
class StallDetector {
    constructor({ timeoutMs = 30000 } = {}) {
        this._timeoutMs = timeoutMs;
        this._timers = Object.create(null);
        this._callbacks = Object.create(null);
    }

    onStall(sid, cb) {
        this._callbacks[sid] = cb;
    }

    arm(sid) {
        this.bump(sid);
    }

    bump(sid) {
        if (this._timers[sid]) clearTimeout(this._timers[sid]);
        this._timers[sid] = setTimeout(() => {
            const cb = this._callbacks[sid];
            if (cb) cb();
        }, this._timeoutMs);
    }

    disarm(sid) {
        if (this._timers[sid]) {
            clearTimeout(this._timers[sid]);
            delete this._timers[sid];
        }
    }
}
