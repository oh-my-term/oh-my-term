// Tests for browser rename-intent canonical bytes + IndexedDB keypair.
// Cross-language byte-equality with Rust is checked separately by
// `tests/rename_intent_cross_lang.sh` (#66 phase X), which feeds the same
// vectors into both implementations and diffs.

import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import 'fake-indexeddb/auto';
import {
    canonicalIntentMessage,
    canonicalizeNewValue,
    signIntent,
    freshNonce,
    getOrCreateUserKey,
    wipeUserKey,
    _internal,
} from '../rename_intent.js';
import { ed25519 } from '@noble/curves/ed25519';

const fixedNonce = (b) => new Uint8Array(_internal.NONCE_LEN).fill(b);

describe('canonicalizeNewValue', () => {
    it('NFC-normalizes', () => {
        const nfc = 'café';
        const nfd = 'café';
        expect(canonicalizeNewValue(nfc)).toEqual(canonicalizeNewValue(nfd));
    });

    it('trims ASCII whitespace', () => {
        const enc = new TextEncoder();
        expect(canonicalizeNewValue('  prod-db  ')).toEqual(enc.encode('prod-db'));
        expect(canonicalizeNewValue('\tprod-db\n')).toEqual(enc.encode('prod-db'));
    });

    it('passes non-UTF-8 bytes through unchanged', () => {
        const bad = new Uint8Array([0xff, 0xfe, 0x00, 0x80]);
        expect(canonicalizeNewValue(bad)).toEqual(bad);
    });

    it('rejects unsupported input', () => {
        expect(() => canonicalizeNewValue(42)).toThrow();
        expect(() => canonicalizeNewValue(null)).toThrow();
    });
});

describe('canonicalIntentMessage', () => {
    const baseArgs = () => ({
        scope: 'device',
        scope_id: 'd1',
        field: 'name',
        new_value: 'prod-db',
        prior_rev: 1n,
        nonce: fixedNonce(0x42),
        issued_at: 1700000000n,
    });

    it('starts with the domain tag', () => {
        const msg = canonicalIntentMessage(baseArgs());
        const tag = _internal.DOMAIN_TAG;
        expect(msg.slice(0, tag.length)).toEqual(tag);
    });

    it('Q12: untrimmed input produces same bytes as trimmed', () => {
        const a = canonicalIntentMessage({ ...baseArgs(), new_value: '  prod-db  ' });
        const b = canonicalIntentMessage({ ...baseArgs(), new_value: 'prod-db' });
        expect(a).toEqual(b);
    });

    it('Q12: NFC and NFD inputs produce same bytes', () => {
        const nfc = canonicalIntentMessage({ ...baseArgs(), new_value: 'café' });
        const nfd = canonicalIntentMessage({ ...baseArgs(), new_value: 'café' });
        expect(nfc).toEqual(nfd);
    });

    it('rejects bad scope', () => {
        expect(() => canonicalIntentMessage({ ...baseArgs(), scope: 'dev ice' })).toThrow();
        expect(() => canonicalIntentMessage({ ...baseArgs(), scope: '' })).toThrow();
    });

    it('rejects empty new_value after canonicalize', () => {
        expect(() => canonicalIntentMessage({ ...baseArgs(), new_value: '   ' })).toThrow();
    });

    it('rejects bad nonce length', () => {
        expect(() =>
            canonicalIntentMessage({ ...baseArgs(), nonce: new Uint8Array(8) })
        ).toThrow();
    });

    it('every field tamper produces distinct canonical bytes', () => {
        const base = canonicalIntentMessage(baseArgs());
        const variants = [
            canonicalIntentMessage({ ...baseArgs(), scope: 'session' }),
            canonicalIntentMessage({ ...baseArgs(), scope_id: 'd2' }),
            canonicalIntentMessage({ ...baseArgs(), field: 'label' }),
            canonicalIntentMessage({ ...baseArgs(), new_value: 'q' }),
            canonicalIntentMessage({ ...baseArgs(), prior_rev: 2n }),
            canonicalIntentMessage({ ...baseArgs(), nonce: fixedNonce(0xaa) }),
            canonicalIntentMessage({ ...baseArgs(), issued_at: 1700000001n }),
        ];
        const all = [base, ...variants].map((u) => Array.from(u).join(','));
        expect(new Set(all).size).toBe(all.length);
    });
});

describe('signIntent + verify round-trip', () => {
    it('signs and verifies', () => {
        const priv = ed25519.utils.randomPrivateKey();
        const pub = ed25519.getPublicKey(priv);
        const args = {
            scope: 'device',
            scope_id: 'd1',
            field: 'name',
            new_value: 'prod-db',
            prior_rev: 1n,
            nonce: fixedNonce(0x33),
            issued_at: 1700000000n,
        };
        const sig = signIntent(priv, args, ed25519);
        const msg = canonicalIntentMessage(args);
        expect(ed25519.verify(sig, msg, pub)).toBe(true);
    });

    it('Q12: signing untrimmed verifies as trimmed', () => {
        const priv = ed25519.utils.randomPrivateKey();
        const pub = ed25519.getPublicKey(priv);
        const argsUntrimmed = {
            scope: 'device',
            scope_id: 'd1',
            field: 'name',
            new_value: '  prod-db  ',
            prior_rev: 0n,
            nonce: fixedNonce(0x99),
            issued_at: 1700000000n,
        };
        const sig = signIntent(priv, argsUntrimmed, ed25519);
        const argsTrimmed = { ...argsUntrimmed, new_value: 'prod-db' };
        const msgTrimmed = canonicalIntentMessage(argsTrimmed);
        expect(ed25519.verify(sig, msgTrimmed, pub)).toBe(true);
    });

    it('verify rejects tampered new_value', () => {
        const priv = ed25519.utils.randomPrivateKey();
        const pub = ed25519.getPublicKey(priv);
        const args = {
            scope: 'device',
            scope_id: 'd1',
            field: 'name',
            new_value: 'good',
            prior_rev: 0n,
            nonce: fixedNonce(0x77),
            issued_at: 1700000000n,
        };
        const sig = signIntent(priv, args, ed25519);
        const tampered = canonicalIntentMessage({ ...args, new_value: 'evil' });
        expect(ed25519.verify(sig, tampered, pub)).toBe(false);
    });
});

describe('IndexedDB user keypair persistence', () => {
    beforeEach(async () => {
        // fake-indexeddb gives us a fresh DB per test by manually wiping.
        await wipeUserKey().catch(() => {});
    });

    afterEach(async () => {
        await wipeUserKey().catch(() => {});
    });

    it('first call generates a new keypair', async () => {
        const { priv, pub } = await getOrCreateUserKey(ed25519);
        expect(priv).toBeInstanceOf(Uint8Array);
        expect(priv.length).toBe(32);
        expect(pub).toBeInstanceOf(Uint8Array);
        expect(pub.length).toBe(32);
        // pub must be derived from priv
        expect(pub).toEqual(ed25519.getPublicKey(priv));
    });

    it('second call returns the persisted keypair', async () => {
        const a = await getOrCreateUserKey(ed25519);
        const b = await getOrCreateUserKey(ed25519);
        expect(a.priv).toEqual(b.priv);
        expect(a.pub).toEqual(b.pub);
    });

    it('wipeUserKey forgets the persisted keypair', async () => {
        const a = await getOrCreateUserKey(ed25519);
        const wiped = await wipeUserKey();
        expect(wiped).toBe(true);
        const b = await getOrCreateUserKey(ed25519);
        expect(b.priv).not.toEqual(a.priv);
    });

    it('wipeUserKey on empty store returns false', async () => {
        const wiped = await wipeUserKey();
        expect(wiped).toBe(false);
    });
});

describe('freshNonce', () => {
    it('returns 16 random bytes', () => {
        const a = freshNonce();
        const b = freshNonce();
        expect(a.length).toBe(16);
        expect(b.length).toBe(16);
        expect(a).not.toEqual(b); // overwhelmingly likely
    });
});
