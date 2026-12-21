// Browser-signed rename-intent envelope (#66 phase 4b).
//
// Mirror of `omt_common::rename_intent` (Rust). Both sides produce
// byte-identical `canonicalIntentMessage` outputs for shared inputs.
// Cross-language test vectors live in tests/rename_intent_cross_lang.sh.
//
// Runtime rename intents are signed with the browser identity key that users
// deploy to authorized_keys. The older IndexedDB user-key helpers remain below
// for compatibility tests and possible future key-rotation UX, but they are
// not the trust anchor for active rename requests.
//
// qwen3.6 review blockers, all built into this layer:
// - Q12: `canonicalizeNewValue` (NFC + trim) runs INSIDE
//   `canonicalIntentMessage` — the bytes signed by the browser are byte-
//   equal to what omtc later passes into the SignedMetaEntry it attests.
// - Q1: u16BE for ASCII idents (validated <=64), u32BE for new_value bytes
//   (bounded by MAX_NEW_VALUE_LEN), 16-byte fixed-length nonce.
// - Q4: noble's `verify` on the Rust verify side rejects malleable sigs;
//   for `sign` here we use the standard noble API which produces canonical
//   signatures.

const DOMAIN_TAG = new TextEncoder().encode('omt-v3-rename-intent\0');
const MAX_NEW_VALUE_LEN = 4096;
const NONCE_LEN = 16;
const PUBKEY_LEN = 32;
const SIGNATURE_LEN = 64;
const ISSUED_AT_SKEW_SECS = 300;

const IDENT_RE = /^[A-Za-z0-9._-]{1,64}$/;

// IndexedDB schema constants.
const DB_NAME = 'omt-rename-intent';
const DB_VERSION = 1;
const STORE = 'userkey';
const STORE_KEY = 'singleton';

/**
 * NFC-normalize + trim. Mirrors Rust's `canonicalize_new_value` —
 * non-string input passes through unchanged. Trim is ASCII whitespace
 * only (the same `String::trim()` semantics Rust uses, which trims
 * whitespace recognized by `char::is_whitespace`; for the ASCII
 * cases we care about — space, tab, CR, LF — both implementations
 * agree byte-for-byte).
 *
 * @param {string|Uint8Array} input
 * @returns {Uint8Array}
 */
export function canonicalizeNewValue(input) {
    if (input instanceof Uint8Array) {
        // Try UTF-8 decode; if invalid, pass through unchanged.
        try {
            const decoder = new TextDecoder('utf-8', { fatal: true });
            const s = decoder.decode(input);
            return new TextEncoder().encode(s.normalize('NFC').trim());
        } catch {
            return input;
        }
    }
    if (typeof input === 'string') {
        return new TextEncoder().encode(input.normalize('NFC').trim());
    }
    throw new TypeError('canonicalizeNewValue: input must be string or Uint8Array');
}

function _u16BE(n) {
    return new Uint8Array([(n >> 8) & 0xff, n & 0xff]);
}

function _u32BE(n) {
    // JS bitops are 32-bit signed — for u32 use unsigned shift on a number.
    const a = (n >>> 24) & 0xff;
    const b = (n >>> 16) & 0xff;
    const c = (n >>> 8) & 0xff;
    const d = n & 0xff;
    return new Uint8Array([a, b, c, d]);
}

function _u64BE(n) {
    // n may exceed 2^53. Accept BigInt or number; serialize as 8 bytes BE.
    const big = typeof n === 'bigint' ? n : BigInt(n);
    const buf = new Uint8Array(8);
    let v = big;
    for (let i = 7; i >= 0; i--) {
        buf[i] = Number(v & 0xffn);
        v = v >> 8n;
    }
    return buf;
}

function _i64BE(n) {
    // Two's-complement over 8 bytes BE. BigInt handles negatives via
    // `BigInt.asUintN(64, big)` to fold to unsigned representation.
    const big = typeof n === 'bigint' ? n : BigInt(n);
    const u = BigInt.asUintN(64, big);
    return _u64BE(u);
}

function _concat(...arrs) {
    let total = 0;
    for (const a of arrs) total += a.length;
    const out = new Uint8Array(total);
    let off = 0;
    for (const a of arrs) {
        out.set(a, off);
        off += a.length;
    }
    return out;
}

/**
 * Produce the canonical signing payload bytes. MUST be byte-equal to
 * `omt_common::rename_intent::canonical_intent_message`.
 *
 * Layout:
 *   "omt-v3-rename-intent\0"
 *    || u16BE(len(scope))               || scope
 *    || u16BE(len(scope_id))            || scope_id
 *    || u16BE(len(field))               || field
 *    || u32BE(len(canonical(new_value)))|| canonical(new_value)
 *    || u64BE(prior_rev)
 *    || nonce(16B)                                         (fixed-len)
 *    || i64BE(issued_at)
 *
 * @param {{scope: string, scope_id: string, field: string,
 *          new_value: string|Uint8Array, prior_rev: number|bigint,
 *          nonce: Uint8Array, issued_at: number|bigint}} args
 * @returns {Uint8Array}
 */
export function canonicalIntentMessage({
    scope,
    scope_id,
    field,
    new_value,
    prior_rev,
    nonce,
    issued_at,
}) {
    if (!IDENT_RE.test(scope)) throw new Error(`bad scope: ${JSON.stringify(scope)}`);
    if (!IDENT_RE.test(scope_id)) throw new Error(`bad scope_id: ${JSON.stringify(scope_id)}`);
    if (!IDENT_RE.test(field)) throw new Error(`bad field: ${JSON.stringify(field)}`);
    if (!(nonce instanceof Uint8Array) || nonce.length !== NONCE_LEN) {
        throw new Error(`bad nonce: must be Uint8Array(${NONCE_LEN})`);
    }
    const canonical = canonicalizeNewValue(new_value);
    if (canonical.length === 0) throw new Error('new_value is empty after canonicalize');
    if (canonical.length > MAX_NEW_VALUE_LEN) {
        throw new Error(`new_value canonicalized length ${canonical.length} exceeds ${MAX_NEW_VALUE_LEN}`);
    }

    const enc = new TextEncoder();
    const scopeBytes = enc.encode(scope);
    const scopeIdBytes = enc.encode(scope_id);
    const fieldBytes = enc.encode(field);

    return _concat(
        DOMAIN_TAG,
        _u16BE(scopeBytes.length), scopeBytes,
        _u16BE(scopeIdBytes.length), scopeIdBytes,
        _u16BE(fieldBytes.length), fieldBytes,
        _u32BE(canonical.length), canonical,
        _u64BE(prior_rev),
        nonce,
        _i64BE(issued_at),
    );
}

/**
 * Sign a rename intent with the user's Ed25519 private key. Returns the
 * 64-byte signature.
 *
 * @param {Uint8Array} userPriv 32-byte Ed25519 seed
 * @param {object} args same as canonicalIntentMessage
 * @param {object} ed noble ed25519 module (window.__omtNobleEd25519.ed25519)
 * @returns {Uint8Array} 64-byte signature
 */
export function signIntent(userPriv, args, ed) {
    if (!(userPriv instanceof Uint8Array) || userPriv.length !== PUBKEY_LEN) {
        throw new Error(`userPriv must be Uint8Array(${PUBKEY_LEN})`);
    }
    if (!ed || typeof ed.sign !== 'function') {
        throw new Error('signIntent: noble ed25519 module not provided');
    }
    const msg = canonicalIntentMessage(args);
    return ed.sign(msg, userPriv);
}

/**
 * Build a fresh 16-byte cryptographically secure random nonce.
 * @returns {Uint8Array}
 */
export function freshNonce() {
    const n = new Uint8Array(NONCE_LEN);
    crypto.getRandomValues(n);
    return n;
}

// ── IndexedDB-backed user keypair ───────────────────────────────────────

function _openDb() {
    return new Promise((resolve, reject) => {
        const req = indexedDB.open(DB_NAME, DB_VERSION);
        req.onupgradeneeded = () => {
            req.result.createObjectStore(STORE);
        };
        req.onsuccess = () => {
            const db = req.result;
            db.onversionchange = () => db.close();
            resolve(db);
        };
        req.onerror = () => reject(req.error || new Error('indexedDB open failed'));
    });
}

function _idbGet(db, key) {
    return new Promise((resolve, reject) => {
        const tx = db.transaction(STORE, 'readonly');
        const req = tx.objectStore(STORE).get(key);
        req.onsuccess = () => resolve(req.result || null);
        req.onerror = () => reject(req.error);
    });
}

function _idbPut(db, key, value) {
    return new Promise((resolve, reject) => {
        const tx = db.transaction(STORE, 'readwrite');
        tx.objectStore(STORE).put(value, key);
        tx.oncomplete = () => resolve();
        tx.onerror = () => reject(tx.error);
    });
}

/**
 * Load the per-origin user keypair from IndexedDB, or generate + persist a
 * fresh one. Returns `{priv, pub}` as Uint8Array(32) each.
 *
 * Multi-tab semantics: two browser tabs racing on first call may both
 * generate and try to persist a keypair. Whichever transaction commits
 * second overwrites the first's record; the in-memory copy in the losing
 * tab continues to work for THAT session (omtc's TrustedUserPubkeys is
 * additive — both pubkeys end up registered) but the persistent record
 * will be the winner. A subsequent reload picks up the persisted
 * winner. Acceptable: rename intents from each running tab still verify;
 * only one of the two pubkeys survives the next reload.
 *
 * Recovery: clearing site data removes the keypair. The next call
 * generates a fresh one. The Trusted-Devices UI may need a "rotate user
 * key" action in the future; not in scope for #66 phase 4b.
 *
 * @param {object} ed noble ed25519 module
 * @returns {Promise<{priv: Uint8Array, pub: Uint8Array}>}
 */
export async function getOrCreateUserKey(ed) {
    if (!ed || typeof ed.getPublicKey !== 'function' || !ed.utils?.randomPrivateKey) {
        throw new Error('getOrCreateUserKey: noble ed25519 module not provided');
    }
    const db = await _openDb();
    try {
        const existing = await _idbGet(db, STORE_KEY);
        if (existing && existing.priv instanceof Uint8Array && existing.priv.length === PUBKEY_LEN) {
            // Re-derive pub from priv to defend against persisted-record tampering
            // (an attacker with localStorage write but not crypto.subtle still
            // can't forge a matching pub from an arbitrary priv they store).
            const pub = ed.getPublicKey(existing.priv);
            return { priv: existing.priv, pub };
        }

        const priv = ed.utils.randomPrivateKey();
        const pub = ed.getPublicKey(priv);
        await _idbPut(db, STORE_KEY, { priv, createdAt: Date.now() });
        return { priv, pub };
    } finally {
        db.close();
    }
}

/**
 * Wipe the persisted user keypair. Returns true if a record existed and
 * was removed. Use sparingly — wiping invalidates all rename intents
 * the previous key produced (which is the point: e.g., key rotation
 * after a suspected leak).
 *
 * @returns {Promise<boolean>}
 */
export async function wipeUserKey() {
    const db = await _openDb();
    try {
        const had = (await _idbGet(db, STORE_KEY)) !== null;
        await new Promise((resolve, reject) => {
            const tx = db.transaction(STORE, 'readwrite');
            tx.objectStore(STORE).delete(STORE_KEY);
            tx.oncomplete = () => resolve();
            tx.onerror = () => reject(tx.error);
        });
        return had;
    } finally {
        db.close();
    }
}

/**
 * Internal/test export. Lets the cross-language test pipeline drive
 * the canonicalization layer without the IndexedDB plumbing.
 */
export const _internal = {
    DOMAIN_TAG,
    MAX_NEW_VALUE_LEN,
    NONCE_LEN,
    PUBKEY_LEN,
    SIGNATURE_LEN,
    ISSUED_AT_SKEW_SECS,
    IDENT_RE,
    _u16BE,
    _u32BE,
    _u64BE,
    _i64BE,
};
