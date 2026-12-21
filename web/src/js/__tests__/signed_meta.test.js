import { describe, it, expect, beforeEach } from 'vitest';
import { readFileSync } from 'fs';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';
import 'fake-indexeddb/auto';
import {
  canonicalPayload,
  verifyEntry,
  computeScopeDigest,
  DOMAIN_TAG,
  MaxRevStore,
  PendingMetaQueue,
  buildVerifiedView,
  metaKey,
  verifyScopeWithDigest,
} from '../signed_meta.js';

const __dirname = dirname(fileURLToPath(import.meta.url));
const vectors = JSON.parse(
  readFileSync(join(
      __dirname, '..', '..', '..', '..',
      'crates', 'omt-common', 'tests', 'fixtures', 'signed_meta_vectors.json'),
    'utf-8'),
);

function hexToBytes(h) {
  const out = new Uint8Array(h.length / 2);
  for (let i = 0; i < out.length; i++) out[i] = parseInt(h.slice(i * 2, i * 2 + 2), 16);
  return out;
}

describe('canonicalPayload', () => {
  it('starts with domain tag', async () => {
    const p = await canonicalPayload('session', 's1', 'name', new TextEncoder().encode('v'), 1n, 0n);
    expect(Array.from(p.slice(0, DOMAIN_TAG.length))).toEqual(Array.from(DOMAIN_TAG));
  });

  it('NFC-normalizes value (precomposed == decomposed)', async () => {
    const nfc = new TextEncoder().encode('caf\u00E9');
    const nfd = new TextEncoder().encode('cafe\u0301');
    const p1 = await canonicalPayload('session', 's', 'name', nfc, 1n, 1n);
    const p2 = await canonicalPayload('session', 's', 'name', nfd, 1n, 1n);
    expect(Array.from(p1)).toEqual(Array.from(p2));
  });

  it('rejects invalid ASCII identifier', async () => {
    await expect(canonicalPayload('ses sion', 's', 'name', new Uint8Array(), 1n, 1n))
      .rejects.toThrow(/identifier/);
  });
});

describe('verifyEntry (cross-stack vectors)', () => {
  const pubkey = hexToBytes(vectors.pubkey_hex);

  for (const c of vectors.cases) {
    it(`verifies Rust-produced vector "${c.label}"`, async () => {
      const value = hexToBytes(c.value_hex);
      const sig = hexToBytes(c.sig_hex);
      const ok = await verifyEntry(
        pubkey,
        c.scope, c.scope_id, c.field, value,
        BigInt(c.rev), BigInt(c.issued_at),
        sig,
      );
      expect(ok).toBe(true);
    });
  }

  it('rejects flipped-bit signature', async () => {
    const c = vectors.cases[0];
    const pubkey2 = hexToBytes(vectors.pubkey_hex);
    const value = hexToBytes(c.value_hex);
    const sig = hexToBytes(c.sig_hex);
    sig[0] ^= 0x01;
    const ok = await verifyEntry(
      pubkey2,
      c.scope, c.scope_id, c.field, value,
      BigInt(c.rev), BigInt(c.issued_at),
      sig,
    );
    expect(ok).toBe(false);
  });
});

describe('computeScopeDigest', () => {
  it('is order-independent', async () => {
    const a = [new Uint8Array(64).fill(0x11), new Uint8Array(64).fill(0x22), new Uint8Array(64).fill(0x33)];
    const b = [new Uint8Array(64).fill(0x33), new Uint8Array(64).fill(0x11), new Uint8Array(64).fill(0x22)];
    expect(Array.from(await computeScopeDigest(a))).toEqual(Array.from(await computeScopeDigest(b)));
  });

  it('detects silent deletion', async () => {
    const full = [new Uint8Array(64).fill(0x11), new Uint8Array(64).fill(0x22), new Uint8Array(64).fill(0x33)];
    const trunc = [new Uint8Array(64).fill(0x11), new Uint8Array(64).fill(0x22)];
    expect(Array.from(await computeScopeDigest(full))).not.toEqual(Array.from(await computeScopeDigest(trunc)));
  });
});

describe('MaxRevStore (IndexedDB)', () => {
  it('persists across simulated browser restart', async () => {
    // Session 1: open, write
    const store1 = await MaxRevStore.open('omt-test-db-1');
    await store1.set('session', 's1', 'name', 7n);
    await store1.set('device', 'd1', 'name', 3n);
    await store1.close();

    // Session 2: fresh instance, values survive
    const store2 = await MaxRevStore.open('omt-test-db-1');
    expect(await store2.get('session', 's1', 'name')).toBe(7n);
    expect(await store2.get('device', 'd1', 'name')).toBe(3n);
    await store2.close();
  });

  it('rejects stale rev (replay protection)', async () => {
    const store = await MaxRevStore.open('omt-test-db-2');
    await store.set('session', 's1', 'name', 5n);
    expect(await store.isStale('session', 's1', 'name', 3n)).toBe(true);
    expect(await store.isStale('session', 's1', 'name', 5n)).toBe(true);  // equal = stale
    expect(await store.isStale('session', 's1', 'name', 6n)).toBe(false); // strictly newer
    await store.close();
  });

  it('first-time entry is not stale', async () => {
    const store = await MaxRevStore.open('omt-test-db-3');
    expect(await store.isStale('session', 'never-seen', 'name', 1n)).toBe(false);
    await store.close();
  });
});

describe('PendingMetaQueue (offline queue)', () => {
  beforeEach(() => {
    const store = new Map();
    globalThis.localStorage = {
      getItem: (k) => (store.has(k) ? store.get(k) : null),
      setItem: (k, v) => store.set(k, String(v)),
      removeItem: (k) => store.delete(k),
      clear: () => store.clear(),
    };
  });

  it('enqueues mutation while offline', () => {
    const q = new PendingMetaQueue();
    q.enqueue({ scope: 'session', scope_id: 's1', field: 'name', value: 'new', user_sig_hex: 'aabb' });
    expect(q.size()).toBe(1);
    const persisted = JSON.parse(localStorage.getItem('omt_pending_meta'));
    expect(persisted).toHaveLength(1);
    expect(persisted[0].scope_id).toBe('s1');
  });

  it('persists across fresh PendingMetaQueue instance (simulated restart)', () => {
    const q1 = new PendingMetaQueue();
    q1.enqueue({ scope: 'device', scope_id: 'd1', field: 'name', value: 'laptop', user_sig_hex: 'cc' });
    const q2 = new PendingMetaQueue();
    expect(q2.size()).toBe(1);
    expect(q2.peekAll()[0].value).toBe('laptop');
  });

  it('removes items after successful replay', () => {
    const q = new PendingMetaQueue();
    q.enqueue({ scope: 's', scope_id: 'a', field: 'f', value: 'v', user_sig_hex: '00' });
    q.enqueue({ scope: 's', scope_id: 'b', field: 'f', value: 'v', user_sig_hex: '00' });
    expect(q.size()).toBe(2);
    q.removeMatching((item) => item.scope_id === 'a');
    expect(q.size()).toBe(1);
    expect(q.peekAll()[0].scope_id).toBe('b');
  });
});

describe('buildVerifiedView (UI integration)', () => {
  const pubkey = hexToBytes(vectors.pubkey_hex);
  const tofu = async (fp) => (fp === 'SHA256:test' ? pubkey : null);

  it('marks verified entries as verified', async () => {
    const c = vectors.cases[0];
    const entry = {
      scope: c.scope, scope_id: c.scope_id, field: c.field,
      value: hexToBytes(c.value_hex),
      rev: c.rev, issued_at: c.issued_at,
      signer_fp: 'SHA256:test', sig: hexToBytes(c.sig_hex),
    };
    const view = await buildVerifiedView([entry], tofu, null, null);
    const v = view.get(metaKey(c.scope, c.scope_id, c.field));
    expect(v.state).toBe('verified');
  });

  it('marks entries with unknown signer as unverified', async () => {
    const c = vectors.cases[0];
    const entry = {
      scope: c.scope, scope_id: c.scope_id, field: c.field,
      value: hexToBytes(c.value_hex),
      rev: c.rev, issued_at: c.issued_at,
      signer_fp: 'SHA256:stranger', sig: hexToBytes(c.sig_hex),
    };
    const view = await buildVerifiedView([entry], tofu, null, null);
    const v = view.get(metaKey(c.scope, c.scope_id, c.field));
    expect(v.state).toBe('unverified');
    expect(v.reason).toBe('no_tofu');
  });

  it('marks entries without signer_fp as legacy', async () => {
    const entry = {
      scope: 'session', scope_id: 's1', field: 'name',
      value: new TextEncoder().encode('old-session'),
      rev: 0, issued_at: 0, signer_fp: '', sig: new Uint8Array(),
    };
    const view = await buildVerifiedView([entry], tofu, null, null);
    const v = view.get(metaKey('session', 's1', 'name'));
    expect(v.state).toBe('legacy');
  });
});

describe('verifyScopeWithDigest', () => {
  it('passes when client digest matches omtc-signed digest', async () => {
    const sig1 = new Uint8Array(64).fill(0x11);
    const sig2 = new Uint8Array(64).fill(0x22);
    const entries = [
      { sig: sig1 }, { sig: sig2 },
    ];
    const clientDigest = await computeScopeDigest([sig1, sig2]);
    const result = await verifyScopeWithDigest(entries, clientDigest);
    expect(result.ok).toBe(true);
  });

  it('fails when a row was silently deleted (digest mismatch)', async () => {
    const sig1 = new Uint8Array(64).fill(0x11);
    const sig2 = new Uint8Array(64).fill(0x22);
    const sig3 = new Uint8Array(64).fill(0x33);
    const returnedEntries = [{ sig: sig1 }, { sig: sig2 }];
    const omtcDigest = await computeScopeDigest([sig1, sig2, sig3]);
    const result = await verifyScopeWithDigest(returnedEntries, omtcDigest);
    expect(result.ok).toBe(false);
    expect(result.reason).toBe('digest_mismatch');
  });
});
