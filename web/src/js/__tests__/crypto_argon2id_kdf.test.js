// @vitest-environment jsdom
// Argon2id migration for the browser identity vault (#189, item 3):
// new protected identities default to Argon2id (vendored hash-wasm wasm),
// legacy PBKDF2 records unlock via the version field and re-encrypt with
// Argon2id in place (one-time, no flag day), and a missing wasm bundle
// fails loud instead of silently downgrading the KDF.
import { readSource } from './helpers/source.js';
import { describe, expect, it, beforeEach, beforeAll, afterAll } from 'vitest';
import { readFileSync } from 'fs';
import { createHash } from 'node:crypto';
import { join } from 'path';

const __dirname = import.meta.dirname;
const cryptoSrc = readSource('js/crypto.js');
const e2eSrc = readSource('js/e2e.js');
const argon2VendorSrc = readSource('js/vendor/argon2id.js');

function loadHarness() {
    globalThis.window = globalThis;
    const src = `
        class Harness {
            constructor() {
                this._isTauri = false;
                this._nativeIdentityBridge = false;
                this._identity = null;
                this._identityKey = null;
                this._credentialKey = null;
            }
            ${e2eSrc}
            ${cryptoSrc}
        }
        return new Harness();
    `;
    return new Function(src)();
}

// Build a legacy (pre-Argon2id) PBKDF2 record exactly as the old
// _createProtectedIdentity wrote it: salt + iterations + AES-GCM ciphertext.
async function legacyRecord(app, password, privateKeyJwk, publicKey) {
    const salt = crypto.getRandomValues(new Uint8Array(16));
    const master = await app._deriveMasterKey(password, salt, { iterations: 210000 });
    const key = await app._deriveSubKey(master, 'omt-identity');
    const { iv, ciphertext } = await app._aesEncrypt(key, JSON.stringify(privateKeyJwk));
    return {
        public_key: publicKey,
        private_key_enc: ciphertext,
        private_key_iv: iv,
        salt: app._toBase64(salt),
        iterations: 210000,
        encrypted: true,
        created_at: '2026-01-01T00:00:00.000Z',
    };
}

function storedRecord() {
    return JSON.parse(localStorage.getItem('omt_identity'));
}

// Load the vendored hash-wasm bundle once for the whole file, in a fresh
// function scope so the UMD wrapper takes its global branch (no CJS
// module/exports in scope).
beforeAll(() => {
    new Function(argon2VendorSrc)();
    expect(typeof globalThis.__omtArgon2id?.argon2id).toBe('function');
});

describe('argon2id identity vault KDF (#189)', () => {

    beforeEach(() => {
        localStorage.clear();
        sessionStorage.clear();
    });

    it('createProtectedIdentity writes an argon2id record without PBKDF2 fields', async () => {
        const app = loadHarness();
        await app._createProtectedIdentity('correct horse', 'test@browser');
        const rec = storedRecord();
        expect(rec.public_key).toMatch(/^ecdsa-sha2-nistp384 /);
        expect(rec.kdf).toBe('argon2id');
        expect(rec.argon2).toEqual({ m: 19456, t: 2, p: 1 });
        expect(rec.iterations).toBeUndefined();
        expect(rec.salt).toBeTruthy();
        expect(app._isIdentityEncrypted()).toBe(true);
    });

    it('unlocks an argon2id record and keeps the JWK intact', async () => {
        const app = loadHarness();
        await app._createProtectedIdentity('correct horse');
        const created = storedRecord();
        const app2 = loadHarness();
        await app2._unlockIdentity('correct horse');
        expect(app2._identity.publicKey).toBe(created.public_key);
        expect(app2._identity.privateKeyJwk).toEqual(app._identity.privateKeyJwk);
        // record on disk is untouched by a plain unlock
        expect(storedRecord()).toEqual(created);
    });

    it('rejects a wrong password on an argon2id record', async () => {
        const app = loadHarness();
        await app._createProtectedIdentity('correct horse');
        const app2 = loadHarness();
        await expect(app2._unlockIdentity('wrong')).rejects.toThrow();
    });

    it('unlocks a legacy PBKDF2 record and migrates it to argon2id in place', async () => {
        const app = loadHarness();
        const { publicKey, privateKeyJwk } = await app._generateIdentityKey('ed25519');
        localStorage.setItem('omt_identity', JSON.stringify(
            await legacyRecord(app, 'legacy-pw', privateKeyJwk, publicKey)));

        const app2 = loadHarness();
        await app2._unlockIdentity('legacy-pw');
        expect(app2._identity.privateKeyJwk).toEqual(privateKeyJwk);

        const migrated = storedRecord();
        expect(migrated.kdf).toBe('argon2id');
        expect(migrated.argon2).toEqual({ m: 19456, t: 2, p: 1 });
        expect(migrated.iterations).toBeUndefined();
        expect(migrated.public_key).toBe(publicKey);
        expect(migrated.created_at).toBe('2026-01-01T00:00:00.000Z');

        // the in-memory keys of the RUNNING instance can decrypt the record
        // that is now on disk — the migration must not leave a mixed state
        const privKeyStr = await app2._aesDecrypt(
            app2._identityKey, migrated.private_key_iv, migrated.private_key_enc);
        expect(JSON.parse(privKeyStr)).toEqual(privateKeyJwk);

        // the migrated record unlocks cleanly in a fresh instance, with the
        // original password, via the argon2id path
        const app3 = loadHarness();
        await app3._unlockIdentity('legacy-pw');
        expect(app3._identity.privateKeyJwk).toEqual(privateKeyJwk);
    });

    it('rejects a stored record with tampered argon2 params without touching it', async () => {
        const app = loadHarness();
        await app._createProtectedIdentity('correct horse');
        const rec = storedRecord();
        rec.argon2 = { ...rec.argon2, m: 999999 };
        localStorage.setItem('omt_identity', JSON.stringify(rec));
        const app2 = loadHarness();
        await expect(app2._unlockIdentity('correct horse')).rejects.toThrow('omt:bad-kdf-params');
        expect(storedRecord().argon2.m).toBe(999999); // left as-is
        // the KDF failure maps to copy that says retrying will not help
        expect(app2._unlockFailureKey(new Error('omt:bad-kdf-params')))
            .toBe('settings_identity_kdf_unavailable');
        expect(app2._unlockFailureKey(new Error('omt:kdf-unavailable')))
            .toBe('settings_identity_kdf_unavailable');
        expect(app2._unlockFailureKey(new Error('OperationError'))).toBeNull();
    });

    it('a wrong password on a legacy record leaves it unmigrated', async () => {
        const app = loadHarness();
        const { publicKey, privateKeyJwk } = await app._generateIdentityKey('ed25519');
        localStorage.setItem('omt_identity', JSON.stringify(
            await legacyRecord(app, 'legacy-pw', privateKeyJwk, publicKey)));
        const app2 = loadHarness();
        await expect(app2._unlockIdentity('wrong')).rejects.toThrow();
        expect(storedRecord().iterations).toBe(210000);
        expect(storedRecord().kdf).toBeUndefined();
    });

    it('corrupted argon2id ciphertext fails decryption and leaves the record untouched', async () => {
        const app = loadHarness();
        await app._createProtectedIdentity('correct horse');
        const rec = storedRecord();
        const bytes = app._fromBase64(rec.private_key_enc);
        bytes[bytes.length - 1] ^= 0xff; // break the GCM tag
        rec.private_key_enc = app._toBase64(bytes);
        localStorage.setItem('omt_identity', JSON.stringify(rec));
        const app2 = loadHarness();
        await expect(app2._unlockIdentity('correct horse')).rejects.toThrow();
        expect(storedRecord().private_key_enc).toBe(rec.private_key_enc);
    });

    it('_recordKdfParams ranges: legacy default, valid argon2id, out-of-range rejected', () => {
        const app = loadHarness();
        expect(app._recordKdfParams({})).toEqual({ iterations: 210000 });
        expect(app._recordKdfParams({ iterations: 1000 })).toEqual({ iterations: 1000 });
        // legacy iterations are clamped to the same range the import path enforces
        expect(app._recordKdfParams({ iterations: 10000001 })).toBeNull();
        expect(app._recordKdfParams({ iterations: 999 })).toBeNull();
        expect(app._recordKdfParams({ kdf: 'argon2id', argon2: { m: 19456, t: 2, p: 1 } }))
            .toEqual({ kdf: 'argon2id', m: 19456, t: 2, p: 1 });
        // caps leave headroom above the working profile but stop a tampered
        // record from demanding absurd wasm memory / CPU (#189 review)
        expect(app._recordKdfParams({ kdf: 'argon2id', argon2: { m: 65536, t: 16, p: 8 } }))
            .toEqual({ kdf: 'argon2id', m: 65536, t: 16, p: 8 });
        expect(app._recordKdfParams({ kdf: 'argon2id', argon2: { m: 65537, t: 2, p: 1 } })).toBeNull();
        expect(app._recordKdfParams({ kdf: 'argon2id', argon2: { m: 19456, t: 17, p: 1 } })).toBeNull();
        expect(app._recordKdfParams({ kdf: 'argon2id', argon2: { m: 19456, t: 2, p: 9 } })).toBeNull();
        expect(app._recordKdfParams({ kdf: 'argon2id', argon2: { m: 19456, t: 0, p: 1 } })).toBeNull();
        expect(app._recordKdfParams({ kdf: 'argon2id' })).toBeNull();
    });

    it('export protection produces an argon2id record that verifies on import', async () => {
        const app = loadHarness();
        const { publicKey, privateKeyJwk } = await app._generateIdentityKey();
        const out = await app._protectIdentityRecordForExport(
            { public_key: publicKey, private_key_jwk: privateKeyJwk, created_at: '2026-02-02T00:00:00.000Z' },
            'export-pw');
        expect(out.kdf).toBe('argon2id');
        expect(out.iterations).toBeUndefined();
        // verify path dispatches on the record's own KDF
        const jwk = await app._verifyProtectedIdentityRecord(out, 'export-pw');
        expect(jwk).toEqual(privateKeyJwk);
        await expect(app._verifyProtectedIdentityRecord(out, 'nope')).rejects.toThrow();
        // legacy exports still verify
        const legacy = await legacyRecord(app, 'legacy-pw', privateKeyJwk, publicKey);
        expect(await app._verifyProtectedIdentityRecord(legacy, 'legacy-pw')).toEqual(privateKeyJwk);
    });

    it('backup envelope accepts argon2id records, rejects out-of-range params', async () => {
        const app = loadHarness();
        const { publicKey, privateKeyJwk } = await app._generateIdentityKey();
        const good = await app._protectIdentityRecordForExport(
            { public_key: publicKey, private_key_jwk: privateKeyJwk }, 'pw');
        const envelope = JSON.stringify({
            type: 'omt-identity-backup', version: 1, client_name: 'x', identity: good,
        });
        expect(app._parseIdentityBackupEnvelope(envelope).record.kdf).toBe('argon2id');

        const bad = JSON.stringify({
            type: 'omt-identity-backup', version: 1,
            identity: { ...good, argon2: { m: 1073741824, t: 2, p: 1 } },
        });
        expect(() => app._parseIdentityBackupEnvelope(bad)).toThrow('omt-import:record');
    });

    it('missing wasm bundle fails loud — no silent PBKDF2 downgrade', async () => {
        const saved = globalThis.__omtArgon2id;
        delete globalThis.__omtArgon2id;
        delete globalThis.hashwasm;
        try {
            const app = loadHarness();
            await expect(app._createProtectedIdentity('pw')).rejects.toThrow('omt:kdf-unavailable');
            // a legacy record still unlocks (its KDF does not need the wasm)
            const { publicKey, privateKeyJwk } = await app._generateIdentityKey();
            localStorage.setItem('omt_identity', JSON.stringify(
                await legacyRecord(app, 'legacy-pw', privateKeyJwk, publicKey)));
            const app2 = loadHarness();
            await app2._unlockIdentity('legacy-pw');
            expect(app2._identity.privateKeyJwk).toEqual(privateKeyJwk);
            // ...but the in-place migration is deferred, not silently downgraded
            expect(storedRecord().kdf).toBeUndefined();
        } finally {
            globalThis.__omtArgon2id = saved;
        }
    });
});

describe('vendor argon2id integrity', () => {
    it('bundled SHA-256 matches pinned value', () => {
        const pinned = readSource('js/vendor/argon2id.sha256').trim();
        const actual = createHash('sha256').update(readFileSync(join(__dirname, '..', 'vendor', 'argon2id.js'))).digest('hex');
        expect(actual).toBe(pinned);
    });

    it('argon2id output is deterministic and password/salt-sensitive', async () => {
        const api = globalThis.__omtArgon2id;
        const run = (password, salt) => api.argon2id({
            password, salt, parallelism: 1, iterations: 2, memorySize: 19456,
            hashLength: 32, outputType: 'binary',
        });
        const salt = new Uint8Array(16).fill(7);
        const a = await run('pw', salt);
        const b = await run('pw', salt);
        const c = await run('pw2', salt);
        const d = await run('pw', new Uint8Array(16).fill(9));
        expect(a.length).toBe(32);
        expect(Buffer.from(a).equals(Buffer.from(b))).toBe(true);
        expect(Buffer.from(a).equals(Buffer.from(c))).toBe(false);
        expect(Buffer.from(a).equals(Buffer.from(d))).toBe(false);
    });

    it('known-answer vector pins the vendored wasm against accidental swaps', async () => {
        // Cross-checked against the Rust argon2 crate (argon2-cffi backend)
        // at (m=19456, t=2, p=1, 32-byte output) — same profile the vault
        // uses. If the vendored bundle is ever regenerated from a DIFFERENT
        // hash-wasm build/algorithm, this digest changes and the pin above
        // alone would not have caught a same-sha256 mislabel.
        const api = globalThis.__omtArgon2id;
        const out = await api.argon2id({
            password: 'omt-known-answer',
            salt: new Uint8Array(16).fill(7),
            parallelism: 1, iterations: 2, memorySize: 19456,
            hashLength: 32, outputType: 'binary',
        });
        expect(Buffer.from(out).toString('hex'))
            .toBe('81c5d06bb8d32af13cdf356c1fd12965d683c8258fc35f5f05ee082e1bd1091e');
    });
});

afterAll(() => {
    delete globalThis.__omtArgon2id;
    delete globalThis.hashwasm;
});
