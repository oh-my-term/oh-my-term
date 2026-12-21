// Browser-side signed_meta cache: in-memory map keyed by
// (scope, scope_id, field) → { state, value, rev, signer_fp }.
//
// Ingest path: omts broadcasts `TypeSignedMetaPut` frames to all
// browsers via ws_relay.rs:857-869 after a successful handle_put. The
// browser dispatch arm (added in terminal.js) decodes entries and calls
// cache.ingest(entries, { verify }).
//
// `verify` is an async function: (entry) => Promise<bool>. In production
// it performs Ed25519 verification against the TOFU-pinned pubkey for
// `entry.signer_fp`. In tests it can short-circuit.
//
// Replay protection: an incoming entry is dropped if its rev is <= the
// stored rev for the same (scope, scope_id, field). Matches the
// rev-monotonicity contract enforced omts-side at
// handler_signed_meta::handle_put.

export class SignedMetaCache {
    constructor() {
        this._map = new Map();
        this._listeners = new Set();
        this._maxRevStore = null;
    }

    // Optional IndexedDB-backed floor of the highest rev ever VERIFIED here
    // (signed_meta.js MaxRevStore). Attached by app init. When present:
    //  - every record that verifies is persisted (survives restarts), and
    //  - seed callers can ask hasVerifiedHistory() to flag a name whose
    //    signed record VANISHED server-side (record_missing) — a silent
    //    rename by a compromised relay would otherwise go unannounced.
    setMaxRevStore(store) {
        this._maxRevStore = store;
    }

    async hasVerifiedHistory(scope, scope_id, field) {
        if (!this._maxRevStore) return false;
        try {
            const known = await this._maxRevStore.get(scope, scope_id, field);
            return known !== null;
        } catch {
            return false;
        }
    }

    async _persistVerifiedFloor(scope, scope_id, field, rev) {
        if (!this._maxRevStore) return;
        try {
            await this._maxRevStore.set(scope, scope_id, field, BigInt(rev));
        } catch (e) {
            console.warn('signed_meta: failed to persist max_rev floor:', e);
        }
    }

    _key(scope, scope_id, field) {
        return `${scope}|${scope_id}|${field}`;
    }

    _verifyResult(value) {
        if (value === true) return { ok: true, reason: null };
        if (value && typeof value === 'object') {
            return {
                ok: value.ok === true,
                reason: value.reason || null,
            };
        }
        return { ok: false, reason: null };
    }

    async ingest(entries, opts) {
        const verify = opts && opts.verify;
        if (typeof verify !== 'function') {
            throw new Error('SignedMetaCache.ingest requires opts.verify');
        }
        let touched = false;
        for (const e of entries) {
            const k = this._key(e.scope, e.scope_id, e.field);
            const prev = this._map.get(k);
            const incomingRev = BigInt(e.rev);
            const prevRev = prev ? BigInt(prev.rev) : null;
            if (prev && incomingRev < prevRev) continue;
            const verdict = this._verifyResult(await verify(e));
            const ok = verdict.ok;
            if (prev && incomingRev === prevRev) {
                if (ok && prev.state !== 'verified') {
                    this._map.set(k, {
                        state: 'verified',
                        value: new TextDecoder().decode(e.value),
                        rev: e.rev,
                        signer_fp: e.signer_fp,
                    });
                    this._persistVerifiedFloor(e.scope, e.scope_id, e.field, e.rev);
                    touched = true;
                }
                continue;
            }
            const record = {
                state: ok ? 'verified' : 'unverified',
                value: new TextDecoder().decode(e.value),
                rev: e.rev,
                signer_fp: e.signer_fp,
                reason: ok ? null : verdict.reason,
            };
            this._map.set(k, record);
            if (ok) this._persistVerifiedFloor(e.scope, e.scope_id, e.field, e.rev);
            touched = true;
        }
        if (touched) {
            for (const cb of this._listeners) {
                try { cb(); } catch {}
            }
        }
    }

    seedRecord(record) {
        if (!record) return false;
        const k = this._key(record.scope, record.scope_id, record.field);
        const prev = this._map.get(k);
        if (prev && BigInt(record.rev) <= BigInt(prev.rev)) return false;
        this._map.set(k, {
            state: record.state || 'unverified',
            value: String(record.value || ''),
            rev: record.rev,
            signer_fp: record.signer_fp || '',
            reason: record.reason || null,
        });
        return true;
    }

    lookup(scope, scope_id, field) {
        return this._map.get(this._key(scope, scope_id, field)) || null;
    }

    subscribe(cb) {
        this._listeners.add(cb);
        return () => this._listeners.delete(cb);
    }
}
