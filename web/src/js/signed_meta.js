// Signed-meta verification + NFC canonicalization (browser side).
// Spec: (archived specs, see git history) §6.2.

export const DOMAIN_TAG = new TextEncoder().encode('omt-v3-signed-meta\0');
export const MAX_VALUE_LEN = 4096;

const IDENT_RE = /^[A-Za-z0-9._-]{1,64}$/;

function validateIdent(s) {
  if (!IDENT_RE.test(s)) throw new Error('bad identifier: ' + JSON.stringify(s));
}

function u16be(n) {
  const b = new Uint8Array(2);
  new DataView(b.buffer).setUint16(0, n, false);
  return b;
}

function u32be(n) {
  const b = new Uint8Array(4);
  new DataView(b.buffer).setUint32(0, n, false);
  return b;
}

function u64be(n /* BigInt */) {
  const b = new Uint8Array(8);
  const v = new DataView(b.buffer);
  v.setBigUint64(0, BigInt(n), false);
  return b;
}

function i64be(n /* BigInt */) {
  const b = new Uint8Array(8);
  const v = new DataView(b.buffer);
  v.setBigInt64(0, BigInt(n), false);
  return b;
}

function concatBytes(...parts) {
  let total = 0;
  for (const p of parts) total += p.length;
  const out = new Uint8Array(total);
  let off = 0;
  for (const p of parts) {
    out.set(p, off);
    off += p.length;
  }
  return out;
}

/**
 * Build canonical signing payload. value must be Uint8Array.
 * NFC-normalizes value if it decodes as valid UTF-8, otherwise passes bytes through.
 */
export async function canonicalPayload(scope, scopeId, field, value, rev, issuedAt) {
  validateIdent(scope);
  validateIdent(scopeId);
  validateIdent(field);

  // NFC-normalize UTF-8 value (mirrors Rust side which falls back to raw bytes on invalid UTF-8)
  let nfcBytes = value;
  try {
    const text = new TextDecoder('utf-8', { fatal: true }).decode(value);
    const normalized = text.normalize('NFC');
    nfcBytes = new TextEncoder().encode(normalized);
  } catch {
    // Not valid UTF-8 — pass through raw
  }
  if (nfcBytes.length > MAX_VALUE_LEN) {
    throw new Error('value too large: ' + nfcBytes.length);
  }

  const scopeBytes = new TextEncoder().encode(scope);
  const scopeIdBytes = new TextEncoder().encode(scopeId);
  const fieldBytes = new TextEncoder().encode(field);

  return concatBytes(
    DOMAIN_TAG,
    u16be(scopeBytes.length), scopeBytes,
    u16be(scopeIdBytes.length), scopeIdBytes,
    u16be(fieldBytes.length), fieldBytes,
    u64be(rev),
    i64be(issuedAt),
    u32be(nfcBytes.length), nfcBytes,
  );
}

/**
 * Verify a signature against a canonical public key from established trust.
 * Returns true on success, false on failure.
 */
export async function verifyEntry(pubkey, scope, scopeId, field, value, rev, issuedAt, sig) {
  let payload;
  try {
    payload = await canonicalPayload(scope, scopeId, field, value, rev, issuedAt);
  } catch {
    return false;
  }
  try {
    const p384 = pubkey?.length === 97 && pubkey[0] === 4;
    if (!(pubkey?.length === 32 || p384) || sig?.length !== (p384 ? 96 : 64)) return false;
    const key = await crypto.subtle.importKey(
      'raw', pubkey, p384 ? { name: 'ECDSA', namedCurve: 'P-384' } : { name: 'Ed25519' }, false, ['verify'],
    );
    return await crypto.subtle.verify(p384 ? { name: 'ECDSA', hash: 'SHA-384' } : 'Ed25519', key, sig, payload);
  } catch (e) {
    console.warn('verifyEntry: terminal signature verification unavailable:', e);
    return false;
  }
}

/**
 * Compute SHA-256 over sorted signature bytes. Matches Rust compute_scope_digest.
 * sigs: array of Uint8Array (each 64 bytes).
 */
export async function computeScopeDigest(sigs) {
  const sorted = sigs.slice().sort((a, b) => {
    for (let i = 0; i < Math.min(a.length, b.length); i++) {
      if (a[i] !== b[i]) return a[i] - b[i];
    }
    return a.length - b.length;
  });
  const concat = concatBytes(...sorted);
  const digest = await crypto.subtle.digest('SHA-256', concat);
  return new Uint8Array(digest);
}

// ── IndexedDB-backed max_rev_seen store ───────────────────────────────────
//
// Persistence rationale (§6.2): an attacker with any server-side write
// capability can replay an old valid entry (e.g. months-old session-name
// signature) after a browser restart if max_rev_seen lives only in memory
// or sessionStorage. IndexedDB survives restarts and is origin-scoped.
//
// Schema (objectStore "max_rev"):
//   key:    compound string "scope\0scope_id\0field" (NFC-normalized on write)
//   value:  { rev: string /* BigInt serialized as decimal */, updated_at: number }
//
// We serialize BigInt as a decimal string so IndexedDB structured clone
// accepts it. API accepts/returns BigInt for type clarity at the call site.
const DB_NAME_DEFAULT = 'omt_signed_meta';
const DB_VERSION = 1;
const STORE = 'max_rev';

function keyOf(scope, scopeId, field) {
  return scope + '\x00' + scopeId + '\x00' + field;
}

export class MaxRevStore {
  constructor(db) {
    this.db = db;
  }

  static open(name = DB_NAME_DEFAULT) {
    return new Promise((resolve, reject) => {
      const req = indexedDB.open(name, DB_VERSION);
      req.onupgradeneeded = () => {
        const db = req.result;
        if (!db.objectStoreNames.contains(STORE)) {
          db.createObjectStore(STORE);
        }
      };
      req.onsuccess = () => resolve(new MaxRevStore(req.result));
      req.onerror = () => reject(req.error);
    });
  }

  async get(scope, scopeId, field) {
    return new Promise((resolve, reject) => {
      const tx = this.db.transaction(STORE, 'readonly');
      const req = tx.objectStore(STORE).get(keyOf(scope, scopeId, field));
      req.onsuccess = () => {
        const v = req.result;
        resolve(v ? BigInt(v.rev) : null);
      };
      req.onerror = () => reject(req.error);
    });
  }

  async set(scope, scopeId, field, rev) {
    return new Promise((resolve, reject) => {
      const tx = this.db.transaction(STORE, 'readwrite');
      const req = tx.objectStore(STORE).put(
        { rev: BigInt(rev).toString(), updated_at: Date.now() },
        keyOf(scope, scopeId, field),
      );
      req.onsuccess = () => resolve();
      req.onerror = () => reject(req.error);
    });
  }

  /**
   * Returns true if incoming rev <= known max for this key (stale = replay).
   * Returns false if no prior entry (first sighting is always accepted).
   */
  async isStale(scope, scopeId, field, incomingRev) {
    const known = await this.get(scope, scopeId, field);
    if (known === null) return false;
    return BigInt(incomingRev) <= known;
  }

  /** Remove entry — called after receiving an authenticated tombstone (signed empty-value Put). */
  async delete(scope, scopeId, field) {
    return new Promise((resolve, reject) => {
      const tx = this.db.transaction(STORE, 'readwrite');
      const req = tx.objectStore(STORE).delete(keyOf(scope, scopeId, field));
      req.onsuccess = () => resolve();
      req.onerror = () => reject(req.error);
    });
  }

  async close() {
    this.db.close();
  }
}

// ── Offline queue (pure browser side, no server dependency) ──────────────
//
// localStorage key: 'omt_pending_meta'
// Stored as JSON array of mutation records:
//   { scope, scope_id, field, value /* string, pre-NFC */, user_sig_hex, queued_at }
//
// Replayed on omtc reconnect (caller is responsible for driving the replay —
// this class is a pure queue; it does not perform network I/O).
const LS_KEY = 'omt_pending_meta';

export class PendingMetaQueue {
  constructor() {
    this._load();
  }

  _load() {
    try {
      const raw = localStorage.getItem(LS_KEY);
      this.items = raw ? JSON.parse(raw) : [];
      if (!Array.isArray(this.items)) this.items = [];
    } catch {
      this.items = [];
    }
  }

  _save() {
    localStorage.setItem(LS_KEY, JSON.stringify(this.items));
  }

  enqueue(mut) {
    this.items.push({ ...mut, queued_at: Date.now() });
    this._save();
  }

  size() { return this.items.length; }

  peekAll() { return this.items.slice(); }

  removeMatching(predicate) {
    this.items = this.items.filter((it) => !predicate(it));
    this._save();
  }

  clear() {
    this.items = [];
    this._save();
  }
}

// ── High-level integration helper ────────────────────────────────────────
//
// Used by the UI layer: given a list of SignedMetaEntry-shaped objects (from
// a Query reply or a TypeSignedMetaPut broadcast), return a map keyed by
// (scope, scope_id, field) with one of:
//   { state: 'verified',   value: string, signerFp: string, rev: bigint }
//   { state: 'unverified', value: string, reason: string }            // 🚨
//   { state: 'legacy',     value: string }                            // legacy
//   { state: 'pending',    value: string, queuedAt: number }          // pending
//
// `tofuPubkey(signerFp)` is a caller-supplied lookup that returns a 32-byte
// Uint8Array or null if no TOFU entry exists.
export async function buildVerifiedView(entries, tofuPubkey, maxRevStore, pendingQueue) {
  const out = new Map();

  // 1. Overlay pending mutations first — optimistic UI.
  if (pendingQueue) {
    for (const p of pendingQueue.peekAll()) {
      out.set(keyOf(p.scope, p.scope_id, p.field), {
        state: 'pending', value: p.value, queuedAt: p.queued_at,
      });
    }
  }

  // 2. Overlay server-returned entries with signature verification.
  for (const e of entries) {
    const k = keyOf(e.scope, e.scope_id, e.field);

    // Legacy marker: no signer_fp (pre-v3 backfill sentinel row).
    if (!e.signer_fp) {
      out.set(k, { state: 'legacy', value: new TextDecoder().decode(e.value) });
      continue;
    }

    // Replay-protection: reject if incoming rev <= known max.
    if (maxRevStore && await maxRevStore.isStale(e.scope, e.scope_id, e.field, e.rev)) {
      out.set(k, { state: 'unverified', value: new TextDecoder().decode(e.value), reason: 'stale_rev' });
      continue;
    }

    const pubkey = tofuPubkey ? await tofuPubkey(e.signer_fp) : null;
    if (!pubkey) {
      out.set(k, { state: 'unverified', value: new TextDecoder().decode(e.value), reason: 'no_tofu' });
      continue;
    }

    const ok = await verifyEntry(
      pubkey, e.scope, e.scope_id, e.field, e.value,
      BigInt(e.rev), BigInt(e.issued_at), e.sig,
    );
    if (!ok) {
      out.set(k, { state: 'unverified', value: new TextDecoder().decode(e.value), reason: 'bad_sig' });
      continue;
    }
    // Happy path: persist new max rev (replay-floor advances).
    if (maxRevStore) await maxRevStore.set(e.scope, e.scope_id, e.field, BigInt(e.rev));
    out.set(k, {
      state: 'verified',
      value: new TextDecoder().decode(e.value),
      signerFp: e.signer_fp,
      rev: BigInt(e.rev),
    });
  }

  return out;
}

// Re-export keyOf for callers that want to look up the Map.
export function metaKey(scope, scopeId, field) {
  return keyOf(scope, scopeId, field);
}

/**
 * Recompute the digest over returned entries and compare against omtc-signed digest.
 * A mismatch means the server silently dropped (or withheld) rows.
 *
 * `entries`: array of objects with a `.sig` Uint8Array field (from server reply).
 * `omtcDigest`: Uint8Array(32) from TypeSignedMetaDigest (caller already verified
 *               the Ed25519 signature over this digest in a prior step).
 */
export async function verifyScopeWithDigest(entries, omtcDigest) {
  const clientDigest = await computeScopeDigest(entries.map((e) => e.sig));
  if (clientDigest.length !== omtcDigest.length) {
    return { ok: false, reason: 'digest_length' };
  }
  let diff = 0;
  for (let i = 0; i < clientDigest.length; i++) diff |= clientDigest[i] ^ omtcDigest[i];
  if (diff !== 0) return { ok: false, reason: 'digest_mismatch' };
  return { ok: true };
}
