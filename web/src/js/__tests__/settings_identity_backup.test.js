import { describe, it, expect, beforeEach, afterEach, afterAll, vi } from 'vitest';
import { readSource } from './helpers/source.js';
import { generateKeyPairSync } from 'node:crypto';
import { readFileSync, rmSync, writeFileSync, mkdtempSync, chmodSync } from 'node:fs';
import { join } from 'node:path';
import { tmpdir } from 'node:os';
import { execFileSync } from 'node:child_process';
import { JSDOM } from 'jsdom';

const cryptoSource = readSource('js/crypto.js');
const settingsSource = readSource('js/settings.js');
const utilsSource = readSource('js/utils.js');

// RFC 8032 Test 1 vector (same one pinned in crates/omtn-android identity.rs).
const RFC8032_SEED = '9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60';
const RFC8032_PUB = 'd75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a';

function hexToBytes(hex) {
    const out = new Uint8Array(hex.length / 2);
    for (let i = 0; i < out.length; i++) out[i] = parseInt(hex.slice(i * 2, i * 2 + 2), 16);
    return out;
}

function bytesToB64(bytes) {
    let bin = '';
    for (const b of bytes) bin += String.fromCharCode(b);
    return btoa(bin);
}

function bytesToB64Url(bytes) {
    return bytesToB64(bytes).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
}

function deferred() {
    let resolve;
    let reject;
    const promise = new Promise((res, rej) => {
        resolve = res;
        reject = rej;
    });
    return { promise, resolve, reject };
}

// OpenSSH wire format for an Ed25519 public key, mirroring crypto.js
// _generateIdentityKey: [len]["ssh-ed25519"][len][32B pubkey].
function sshPubkeyFromRaw(raw) {
    const alg = new TextEncoder().encode('ssh-ed25519');
    const wire = new Uint8Array(4 + alg.length + 4 + raw.length);
    const view = new DataView(wire.buffer);
    view.setUint32(0, alg.length, false);
    wire.set(alg, 4);
    view.setUint32(4 + alg.length, raw.length, false);
    wire.set(raw, 4 + alg.length + 4);
    return 'ssh-ed25519 ' + bytesToB64(wire);
}

const PUB_RAW = hexToBytes(RFC8032_PUB);
const CANONICAL_PUBKEY = sshPubkeyFromRaw(PUB_RAW);
const JWK = {
    kty: 'OKP',
    crv: 'Ed25519',
    d: bytesToB64Url(hexToBytes(RFC8032_SEED)),
    x: bytesToB64Url(PUB_RAW),
};

function unprotectedRecord() {
    return {
        public_key: CANONICAL_PUBKEY,
        private_key_jwk: JSON.parse(JSON.stringify(JWK)),
        encrypted: false,
        created_at: '2026-01-01T00:00:00.000Z',
    };
}

const { privateKey, publicKey } = generateKeyPairSync('ed25519');
const OPENSSL_PKCS8_PEM = privateKey.export({ type: 'pkcs8', format: 'pem' });
const OPENSSL_PKCS8_PUB_B64URL = publicKey.export({ format: 'jwk' }).x;
let SSH_KEYGEN_PEM, SSH_KEYGEN_PUB_WIRE, SSH_KEYGEN_ENCRYPTED_PEM;
const afterAllCleanup = new Set();
afterAll(() => {
    for (const dir of afterAllCleanup) rmSync(dir, { recursive: true, force: true });
});
const keyDir = mkdtempSync(join(tmpdir(), 'omt-import-'));
try {
    const path = join(keyDir, 'id');
    execFileSync('ssh-keygen', ['-q', '-t', 'ed25519', '-C', 'fixture@omt', '-N', '', '-f', path]);
    SSH_KEYGEN_PEM = readFileSync(path, 'utf8');
    SSH_KEYGEN_PUB_WIRE = readFileSync(path + '.pub', 'utf8').split(' ')[1];
    execFileSync('ssh-keygen', ['-p', '-P', '', '-N', 'test-only', '-f', path]);
    SSH_KEYGEN_ENCRYPTED_PEM = readFileSync(path, 'utf8');
} finally {
    rmSync(keyDir, { recursive: true, force: true });
}

function backupEnvelope(record, clientName, overrides = {}) {
    return {
        type: 'omt-identity-backup',
        version: 1,
        exported_at: '2026-08-18T00:00:00.000Z',
        client_name: clientName === undefined ? 'demo@browser' : clientName,
        identity: record,
        ...overrides,
    };
}

// Mirrors e2e.js _ed25519RawFromOpenSshPublicKey for the crypto harness.
function rawFromSshPubkey(ssh) {
    const parts = String(ssh).trim().split(/\s+/);
    const wire = Uint8Array.from(atob(parts[1]), c => c.charCodeAt(0));
    return wire.slice(4 + 11 + 4);
}

// Deterministic argon2id stand-in for backup-layer tests: the real vendored
// wasm is exercised in crypto_argon2id_kdf.test.js; here the record
// round-trips only need a password/salt-sensitive KDF.
function mockArgon2id() {
    return { argon2id: async ({ password, salt }) => {
        const enc = new TextEncoder();
        const key = await crypto.subtle.importKey(
            'raw', enc.encode('omt-test-argon2-mock'),
            { name: 'HMAC', hash: 'SHA-256' }, false, ['sign']);
        const sig = await crypto.subtle.sign('HMAC', key,
            enc.encode(String(password) + '|' + String.fromCharCode(...salt)));
        return new Uint8Array(sig);
    } };
}

function makeCryptoApp() {
    globalThis.__omtArgon2id = mockArgon2id();
    const src = `
        class CryptoApp {
            constructor() {
                this._identity = null;
                this._cryptoReady = false;
                this._identityKey = null;
                this._credentialKey = null;
                this._ed25519RawFromOpenSshPublicKey = ${rawFromSshPubkey.toString()};
                this._ed25519SshFingerprint = async (raw) => 'SHA256:' + bytesToB64Url(new Uint8Array(32));
            }
            ${cryptoSource}
        }
        return new CryptoApp();
    `;
    return new Function('bytesToB64Url', src)(bytesToB64Url);
}

function makeSettingsApp() {
    const src = `
        class SettingsApp {
            constructor() {
                this._username = 'demo';
                this._role = 'user';
                this._identity = null;
                this.cryptoReady = false;
                this.settingsTab = vi.fn();
                this.t = (key) => key;
                this.tHtml = this.t;
                this.escHtml = (s) => String(s).replace(/[&<>"]/g, c => ({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;'}[c]));
                this.escAttr = this.escHtml;
                // crypto.js collaborators are unit-tested in their own harness
                // above; stub them here to keep this harness on the UI flow.
                this._getClientName = vi.fn(() => 'demo@browser');
                this._isIdentityEncrypted = vi.fn(() => false);
                this._loadIdentity = vi.fn();
                this._unlockIdentity = vi.fn();
                this._browserIdentityVersion = () => 'current';
                this._withBrowserIdentityLock = async (fn) => fn();
                this._resetBrowserIdentity = () => {
                    this._identity = null;
                    this._cryptoReady = false;
                    this._identityKey = null;
                    this._credentialKey = null;
                    sessionStorage.removeItem('omt_crypto_ready');
                };
                this._setClientName = vi.fn();
                this._identityBackupEnvelope = vi.fn((record, clientName) => ({
                    type: 'omt-identity-backup', version: 1,
                    exported_at: '2026-08-18T00:00:00.000Z',
                    client_name: clientName, identity: record,
                }));
                this._identityBackupFileName = vi.fn(async () => 'omt-identity-test.json');
                this._protectIdentityRecordForExport = vi.fn(async (record) => ({
                    ...record,
                    private_key_enc: 'enc', private_key_iv: 'iv', salt: 'salt',
                    iterations: 210000, encrypted: true,
                }));
                this._parseIdentityBackup = vi.fn();
                this._openSshPrivatePemFromJwk = vi.fn(() => 'FAKE-PEM');
                this._identityOpenSshFileName = vi.fn(async () => 'id_ed25519_omt_test.pem');
                this._verifyProtectedIdentityRecord = vi.fn();
                this._readIdentityBackupFile = vi.fn();
                this._identitySaveBackupText = vi.fn();
                this._identityJwkXMatchesPublicKey = vi.fn(() => true);
                this._ed25519RawFromOpenSshPublicKey = vi.fn(() => new Uint8Array(32));
                this._ed25519SshFingerprint = vi.fn(async () => 'SHA256:abc123');
                this._connectionPublicKey = vi.fn(() => ({ algorithm: 1, raw: new Uint8Array(32) }));
                this._connectionSshFingerprint = vi.fn(async () => 'SHA256:abc123');
            }
            ${utilsSource}
            ${settingsSource}
        }
        return new SettingsApp();
    `;
    return new Function('vi', src)(vi);
}

function withDom(fn) {
    return async () => {
        const dom = new JSDOM('<!doctype html><html><body><div id="settingsContent"></div></body></html>', {
            url: 'https://example.com',
        });
        globalThis.window = dom.window;
        globalThis.document = dom.window.document;
        globalThis.localStorage = dom.window.localStorage;
        globalThis.sessionStorage = dom.window.sessionStorage;
        globalThis.__omtAuthorizePubkey = {
            renderAuthorizePubkeyQrSvg: vi.fn(() => '<svg></svg>'),
        };
        try {
            await fn();
        } finally {
            delete globalThis.window;
            delete globalThis.document;
            delete globalThis.localStorage;
            delete globalThis.sessionStorage;
            delete globalThis.__omtAuthorizePubkey;
        }
    };
}

afterEach(() => {
    vi.restoreAllMocks();
});

describe('crypto.js identity backup data layer', () => {
    it('builds an envelope with a deep-copied identity record', () => {
        const app = makeCryptoApp();
        const record = unprotectedRecord();
        const envelope = app._identityBackupEnvelope(record, 'alice@browser');
        expect(envelope.type).toBe('omt-identity-backup');
        expect(envelope.version).toBe(1);
        expect(envelope.client_name).toBe('alice@browser');
        expect(typeof envelope.exported_at).toBe('string');
        expect(envelope.identity).toEqual(record);
        envelope.identity.public_key = 'mutated';
        expect(record.public_key).toBe(CANONICAL_PUBKEY);
    });

    it('re-encrypts for export without touching session unlock state, and verifies back', async () => {
        const app = makeCryptoApp();
        const record = unprotectedRecord();
        const protectedRecord = await app._protectIdentityRecordForExport(record, 'hunter2');
        expect(protectedRecord.encrypted).toBe(true);
        expect(protectedRecord.public_key).toBe(record.public_key);
        expect(protectedRecord.created_at).toBe(record.created_at);
        expect(app._identityKey).toBeNull();
        expect(app._credentialKey).toBeNull();
        const jwk = await app._verifyProtectedIdentityRecord(protectedRecord, 'hunter2');
        expect(jwk).toEqual(JWK);
    });

    it('rejects a wrong password during protected-record verification', async () => {
        const app = makeCryptoApp();
        const protectedRecord = await app._protectIdentityRecordForExport(unprotectedRecord(), 'right');
        await expect(app._verifyProtectedIdentityRecord(protectedRecord, 'wrong'))
            .rejects.toThrow();
    });

    it('compares JWK x against the SSH public key bytes (RFC 8032 Test 1)', () => {
        const app = makeCryptoApp();
        expect(app._identityJwkXMatchesPublicKey(CANONICAL_PUBKEY, JWK)).toBe(true);
        // comment after the key is tolerated (canonicalization)
        expect(app._identityJwkXMatchesPublicKey(`${CANONICAL_PUBKEY} demo@browser`, JWK)).toBe(true);
        // flipped first byte of x
        const badX = Array.from(PUB_RAW);
        badX[0] ^= 1;
        expect(app._identityJwkXMatchesPublicKey(CANONICAL_PUBKEY, { ...JWK, x: bytesToB64Url(new Uint8Array(badX)) })).toBe(false);
        expect(app._identityJwkXMatchesPublicKey(CANONICAL_PUBKEY, { ...JWK, kty: 'EC' })).toBe(false);
        expect(app._identityJwkXMatchesPublicKey(CANONICAL_PUBKEY, { ...JWK, x: 'short' })).toBe(false);
        expect(app._identityJwkXMatchesPublicKey('ssh-ed25519 !!!notbase64!!!', JWK)).toBe(false);
    });

    it('parses a valid unprotected backup and returns the record + client name', async () => {
        const app = makeCryptoApp();
        const { record, clientName } = await app._parseIdentityBackup(
            JSON.stringify(backupEnvelope(unprotectedRecord(), 'bob@browser')));
        expect(record.public_key).toBe(CANONICAL_PUBKEY);
        expect(record.encrypted).toBe(false);
        expect(clientName).toBe('bob@browser');
    });

    it('accepts a backup without created_at (native Android export shape)', async () => {
        const app = makeCryptoApp();
        const rec = unprotectedRecord();
        delete rec.created_at;
        const { record } = await app._parseIdentityBackup(JSON.stringify(backupEnvelope(rec)));
        expect(record.created_at).toBeUndefined();
    });

    it('accepts a structurally valid encrypted backup without decrypting it', async () => {
        const app = makeCryptoApp();
        const rec = {
            public_key: CANONICAL_PUBKEY,
            private_key_enc: 'enc', private_key_iv: 'iv', salt: 'salt',
            iterations: 210000, encrypted: true, created_at: '2026-01-01T00:00:00.000Z',
        };
        const { record } = await app._parseIdentityBackup(JSON.stringify(backupEnvelope(rec)));
        expect(record.encrypted).toBe(true);
    });

    it.each([
        ['json', '{ not valid json'],
        ['type', JSON.stringify(backupEnvelope(unprotectedRecord(), undefined, { type: 'something-else' }))],
        ['version', JSON.stringify(backupEnvelope(unprotectedRecord(), undefined, { version: 2 }))],
        ['record', JSON.stringify({ type: 'omt-identity-backup', version: 1, identity: { public_key: 'garbage' } })],
        ['mismatch', JSON.stringify(backupEnvelope((() => {
            const rec = unprotectedRecord();
            const badX = Array.from(PUB_RAW);
            badX[0] ^= 1;
            rec.private_key_jwk.x = bytesToB64Url(new Uint8Array(badX));
            return rec;
        })()))],
    ])('rejects a backup with reason %s', async (reason, text) => {
        const app = makeCryptoApp();
        await expect(app._parseIdentityBackup(text)).rejects.toThrow(`omt-import:${reason}`);
    });

    it('rejects an encrypted record with out-of-range iterations or missing fields', async () => {
        const app = makeCryptoApp();
        const base = {
            public_key: CANONICAL_PUBKEY,
            private_key_enc: 'enc', private_key_iv: 'iv', salt: 'salt',
            iterations: 210000, encrypted: true,
        };
        await expect(app._parseIdentityBackup(JSON.stringify(backupEnvelope({ ...base, iterations: 10 }))))
            .rejects.toThrow('omt-import:record');
        await expect(app._parseIdentityBackup(JSON.stringify(backupEnvelope({ ...base, iterations: 999999999 }))))
            .rejects.toThrow('omt-import:record');
        const { salt, ...noSalt } = base;
        expect(salt).toBe('salt');
        await expect(app._parseIdentityBackup(JSON.stringify(backupEnvelope(noSalt)))).rejects.toThrow('omt-import:record');
    });

    it('drops a client_name that is too long or contains newlines', async () => {
        const app = makeCryptoApp();
        const long = await app._parseIdentityBackup(JSON.stringify(backupEnvelope(unprotectedRecord(), 'x'.repeat(200))));
        expect(long.clientName).toBe('');
        const nl = await app._parseIdentityBackup(JSON.stringify(backupEnvelope(unprotectedRecord(), 'a\nb')));
        expect(nl.clientName).toBe('');
    });

    it('derives the backup file name from the key fingerprint, with fallbacks', async () => {
        const app = makeCryptoApp();
        const withFp = await app._identityBackupFileName(unprotectedRecord(), 'ignored');
        expect(withFp).toMatch(/^omt-identity-[A-Za-z0-9]{16}-\d{8}\.json$/);
        const noFp = Object.create(app);
        noFp._ed25519SshFingerprint = async () => { throw new Error('no'); };
        const fallback = await noFp._identityBackupFileName(unprotectedRecord(), 'demo@browser');
        expect(fallback).toMatch(/^omt-identity-demo@browser-\d{8}\.json$/);
        const neither = await noFp._identityBackupFileName(unprotectedRecord(), ' 你好 ! ');
        expect(neither).toMatch(/^omt-identity-key-\d{8}\.json$/);
    });
});

describe('crypto.js OpenSSH private-key interop', () => {
    it('parses a real ssh-keygen Ed25519 key with its comment', async () => {
        const app = makeCryptoApp();
        const { record, clientName } = await app._parseIdentityBackup(SSH_KEYGEN_PEM);
        expect(record.public_key).toBe(`ssh-ed25519 ${SSH_KEYGEN_PUB_WIRE}`);
        expect(clientName).toBe('fixture@omt');
        expect(record.encrypted).toBe(false);
        expect(app._identityJwkXMatchesPublicKey(record.public_key, record.private_key_jwk)).toBe(true);
    });

    it('rejects a passphrase-protected OpenSSH key with the encrypted reason', async () => {
        const app = makeCryptoApp();
        await expect(app._parseIdentityBackup(SSH_KEYGEN_ENCRYPTED_PEM))
            .rejects.toThrow('omt-import:encrypted');
    });

    it('parses an openssl PKCS#8 Ed25519 key via WebCrypto', async () => {
        const app = makeCryptoApp();
        const { record, clientName } = await app._parseIdentityBackup(OPENSSL_PKCS8_PEM);
        expect(clientName).toBe('');
        expect(record.encrypted).toBe(false);
        expect(record.private_key_jwk.x).toBe(OPENSSL_PKCS8_PUB_B64URL);
        expect(app._identityJwkXMatchesPublicKey(record.public_key, record.private_key_jwk)).toBe(true);
    });

    it('round-trips encode → parse with the same key and a new comment', async () => {
        const app = makeCryptoApp();
        const { record } = await app._parseIdentityBackup(SSH_KEYGEN_PEM);
        const pem = app._openSshPrivatePemFromJwk(record.private_key_jwk, 'moved@omt');
        expect(pem).toMatch(/^-----BEGIN OPENSSH PRIVATE KEY-----\n[\s\S]+\n-----END OPENSSH PRIVATE KEY-----\n$/);
        const back = await app._parseIdentityBackup(pem);
        expect(back.clientName).toBe('moved@omt');
        expect(back.record.public_key).toBe(`ssh-ed25519 ${SSH_KEYGEN_PUB_WIRE}`);
        expect(back.record.private_key_jwk).toEqual(record.private_key_jwk);
    });

    it('rejects malformed PEM bodies', async () => {
        const app = makeCryptoApp();
        await expect(app._parseIdentityBackup('-----BEGIN OPENSSH PRIVATE KEY-----\nnot base64!!\n-----END OPENSSH PRIVATE KEY-----\n'))
            .rejects.toThrow('omt-import:pem');
        await expect(app._parseIdentityBackup('random text')).rejects.toThrow('omt-import:type');
    });

    it('exported PEM verifies with the real ssh-keygen binary', async () => {
        const app = makeCryptoApp();
        const { record } = await app._parseIdentityBackup(SSH_KEYGEN_PEM);
        const pem = app._openSshPrivatePemFromJwk(record.private_key_jwk, 'interop@omt');
        const dir = mkdtempSync(join(tmpdir(), 'omt-ssh-interop-'));
        afterAllCleanup.add(dir);
        const keyPath = join(dir, 'id_ed25519_omt_test');
        writeFileSync(keyPath, pem);
        chmodSync(keyPath, 0o600);
        const pub = execFileSync('ssh-keygen', ['-y', '-f', keyPath], { encoding: 'utf8' }).trim();
        const fingerprint = execFileSync('ssh-keygen', ['-lf', keyPath], { encoding: 'utf8' }).trim();
        // newer ssh-keygen -y appends the comment; compare the key fields only
        expect(pub.split(/\s+/).slice(0, 2).join(' ')).toBe(`ssh-ed25519 ${SSH_KEYGEN_PUB_WIRE}`);
        expect(fingerprint).toContain('interop@omt');
    });
});

describe('settings.js browser identity backup UI', () => {
    // Start an export and pick a format in the chooser modal once it renders.
    async function exportWithFormat(app, format) {
        const p = app._identityExport();
        await vi.waitFor(() => {
            const radio = document.querySelector(`input[name="identityExportFormat"][value="${format}"]`);
            if (!radio) throw new Error('format chooser not rendered yet');
            radio.click();
            document.getElementById('_fmtOk').click();
        });
        await p;
    }

    it('shows export + import on an unlocked identity, with the file input wired', withDom(async () => {
        const app = makeSettingsApp();
        globalThis.app = app;
        localStorage.setItem('omt_identity', JSON.stringify(unprotectedRecord()));
        app._identity = { publicKey: CANONICAL_PUBKEY };
        app.cryptoReady = true;
        app._identityPublicKeyWithClientName = () => CANONICAL_PUBKEY;

        const el = document.getElementById('settingsContent');
        app._renderBrowserIdentitySettings(el);

        expect(el.querySelector('[data-settings-identity-export]')).not.toBeNull();
        expect(el.querySelector('[data-settings-identity-import]')).not.toBeNull();
        expect(el.querySelector('#identityImportFile')).not.toBeNull();
    }));

    it('hides export but keeps import when no identity exists', withDom(async () => {
        const app = makeSettingsApp();
        globalThis.app = app;

        const el = document.getElementById('settingsContent');
        app._renderBrowserIdentitySettings(el);

        expect(el.querySelector('[data-settings-identity-export]')).toBeNull();
        expect(el.querySelector('[data-settings-identity-import]')).not.toBeNull();
    }));

    it('exports an encrypted identity as-is without prompting', withDom(async () => {
        const app = makeSettingsApp();
        globalThis.app = app;
        const record = {
            public_key: CANONICAL_PUBKEY,
            private_key_enc: 'e', private_key_iv: 'i', salt: 's',
            iterations: 210000, encrypted: true,
        };
        localStorage.setItem('omt_identity', JSON.stringify(record));
        app.showPrompt = vi.fn();
        app.showConfirm = vi.fn();

        await exportWithFormat(app, 'envelope');

        expect(app.showPrompt).not.toHaveBeenCalled();
        const [text, filename] = app._identitySaveBackupText.mock.calls[0];
        expect(JSON.parse(text).identity).toEqual(record);
        expect(filename).toBe('omt-identity-test.json');
    }));

    it('exports unprotected identity with a password when provided', withDom(async () => {
        const app = makeSettingsApp();
        globalThis.app = app;
        localStorage.setItem('omt_identity', JSON.stringify(unprotectedRecord()));
        app.showPrompt = vi.fn(async () => 'secret');
        app.showConfirm = vi.fn();

        await exportWithFormat(app, 'envelope');

        expect(app._protectIdentityRecordForExport).toHaveBeenCalledWith(
            expect.objectContaining({ encrypted: false }), 'secret');
        expect(JSON.parse(app._identitySaveBackupText.mock.calls[0][0]).identity.encrypted).toBe(true);
    }));

    it('requires an explicit confirmation for a plaintext export', withDom(async () => {
        const app = makeSettingsApp();
        globalThis.app = app;
        localStorage.setItem('omt_identity', JSON.stringify(unprotectedRecord()));
        app.showPrompt = vi.fn(async () => '');
        app.showConfirm = vi.fn(async () => false);

        await exportWithFormat(app, 'envelope');

        expect(app.showConfirm).toHaveBeenCalledTimes(1);
        expect(app._identitySaveBackupText).not.toHaveBeenCalled();

        app.showConfirm = vi.fn(async () => true);
        await exportWithFormat(app, 'envelope');
        expect(app._identitySaveBackupText).toHaveBeenCalledTimes(1);
    }));

    it('aborts the export when the password prompt is cancelled', withDom(async () => {
        const app = makeSettingsApp();
        globalThis.app = app;
        localStorage.setItem('omt_identity', JSON.stringify(unprotectedRecord()));
        app.showPrompt = vi.fn(async () => null);

        await exportWithFormat(app, 'envelope');

        expect(app._identitySaveBackupText).not.toHaveBeenCalled();
    }));

    it('aborts the export when the format chooser is cancelled', withDom(async () => {
        const app = makeSettingsApp();
        globalThis.app = app;
        localStorage.setItem('omt_identity', JSON.stringify(unprotectedRecord()));
        app.showPrompt = vi.fn();

        const p = app._identityExport();
        await vi.waitFor(() => {
            const btn = document.getElementById('_fmtCancel');
            if (!btn) throw new Error('chooser not rendered');
            btn.click();
        });
        await p;

        expect(app._identitySaveBackupText).not.toHaveBeenCalled();
        expect(app.showPrompt).not.toHaveBeenCalled();
    }));

    it('exports an OpenSSH private key after a plaintext confirmation', withDom(async () => {
        const app = makeSettingsApp();
        globalThis.app = app;
        localStorage.setItem('omt_identity', JSON.stringify(unprotectedRecord()));
        app.showPrompt = vi.fn();
        app.showConfirm = vi.fn(async () => true);

        await exportWithFormat(app, 'openssh');

        expect(app.showPrompt).not.toHaveBeenCalled();
        expect(app._openSshPrivatePemFromJwk).toHaveBeenCalledWith(
            expect.objectContaining({ kty: 'OKP' }), 'demo@browser');
        const [text, filename] = app._identitySaveBackupText.mock.calls[0];
        expect(text).toBe('FAKE-PEM');
        expect(filename).toBe('id_ed25519_omt_test.pem');
    }));

    it('defaults the chooser to OpenSSH — Export with no radio change goes PEM', withDom(async () => {
        const app = makeSettingsApp();
        globalThis.app = app;
        app._renderBrowserIdentitySettings(document.getElementById('settingsContent'));
        localStorage.setItem('omt_identity', JSON.stringify(unprotectedRecord()));
        app.showPrompt = vi.fn();
        app.showConfirm = vi.fn(async () => true);

        const p = app._identityExport();
        await vi.waitFor(() => {
            const radio = document.querySelector('input[name="identityExportFormat"][value="openssh"]');
            if (!radio) throw new Error('chooser not rendered');
            expect(radio.checked).toBe(true);
            document.getElementById('_fmtOk').click();
        });
        await p;

        expect(app._openSshPrivatePemFromJwk).toHaveBeenCalledTimes(1);
        expect(app._identitySaveBackupText.mock.calls[0][1]).toBe('id_ed25519_omt_test.pem');
    }));

    it('derives the OpenSSH file name with a .pem extension from the fingerprint', withDom(async () => {
        const app = makeSettingsApp();
        delete app._identityOpenSshFileName; // use the real settings.js implementation
        const name = await app._identityOpenSshFileName(CANONICAL_PUBKEY);
        // the harness fingerprint stub returns SHA256:abc123…
        expect(name).toBe('id_ed25519_omt_abc123.pem');
    }));

    it('refuses an OpenSSH export of a locked protected identity', withDom(async () => {
        const app = makeSettingsApp();
        globalThis.app = app;
        app._renderBrowserIdentitySettings(document.getElementById('settingsContent'));
        localStorage.setItem('omt_identity', JSON.stringify({
            public_key: CANONICAL_PUBKEY,
            private_key_enc: 'e', private_key_iv: 'i', salt: 's',
            iterations: 210000, encrypted: true,
        }));
        app._identity = null; // locked — private key not in memory
        app.showConfirm = vi.fn();

        await exportWithFormat(app, 'openssh');

        expect(app._identitySaveBackupText).not.toHaveBeenCalled();
        const msg = document.getElementById('identityBackupMsg');
        expect(msg.textContent).toBe('settings_identity_export_unlock_first');
    }));

    it('imports an unprotected backup after confirmation and rebuilds state', withDom(async () => {
        const app = makeSettingsApp();
        globalThis.app = app;
        app._renderBrowserIdentitySettings(document.getElementById('settingsContent'));
        const imported = unprotectedRecord();
        app._parseIdentityBackup.mockReturnValue({ record: imported, clientName: 'bob@browser' });
        app._readIdentityBackupFile.mockResolvedValue('file-content');
        app.showPrompt = vi.fn();
        app.showConfirm = vi.fn(async () => true);

        await app._identityImportFileChanged({ target: { files: [{ name: 'b.json' }], value: 'x' } });

        expect(app._verifyProtectedIdentityRecord).not.toHaveBeenCalled();
        expect(app.showConfirm).toHaveBeenCalledTimes(1);
        expect(JSON.parse(localStorage.getItem('omt_identity'))).toEqual(imported);
        expect(app._setClientName).toHaveBeenCalledWith('bob@browser');
        expect(app._loadIdentity).toHaveBeenCalledTimes(1);
        expect(app._unlockIdentity).not.toHaveBeenCalled();
        expect(app.settingsTab).toHaveBeenCalledWith('identity');
        expect(app._identityBrowserNotice).toBe('settings_identity_import_done');
    }));

    it('verifies the password before persisting an encrypted import; wrong password changes nothing', withDom(async () => {
        const app = makeSettingsApp();
        globalThis.app = app;
        app._renderBrowserIdentitySettings(document.getElementById('settingsContent'));
        const existing = unprotectedRecord();
        existing.public_key = sshPubkeyFromRaw(hexToBytes('11'.repeat(32)));
        localStorage.setItem('omt_identity', JSON.stringify(existing));
        const imported = {
            public_key: CANONICAL_PUBKEY,
            private_key_enc: 'e', private_key_iv: 'i', salt: 's',
            iterations: 210000, encrypted: true,
        };
        app._parseIdentityBackup.mockReturnValue({ record: imported, clientName: '' });
        app._readIdentityBackupFile.mockResolvedValue('file-content');
        app.showPrompt = vi.fn(async () => 'guess');
        app._verifyProtectedIdentityRecord.mockRejectedValueOnce(new Error('OperationError: decrypt failed'));
        app.showConfirm = vi.fn(async () => true);

        await app._identityImportFileChanged({ target: { files: [{}], value: '' } });

        expect(app.showConfirm).not.toHaveBeenCalled();
        expect(localStorage.getItem('omt_identity')).toBe(JSON.stringify(existing));
        const msg = document.getElementById('identityBackupMsg');
        expect(msg.textContent).toBe('settings_identity_import_wrong_password');

        // Correct password flows through unlock after confirmation.
        app._verifyProtectedIdentityRecord.mockResolvedValueOnce(JWK);
        await app._identityImportFileChanged({ target: { files: [{}], value: '' } });
        expect(app.showConfirm).toHaveBeenCalledTimes(1);
        expect(JSON.parse(localStorage.getItem('omt_identity'))).toEqual(imported);
        expect(app._unlockIdentity).toHaveBeenCalledWith('guess');
    }));

    it('keeps localStorage untouched when the replace confirmation is declined', withDom(async () => {
        const app = makeSettingsApp();
        globalThis.app = app;
        app._renderBrowserIdentitySettings(document.getElementById('settingsContent'));
        const existing = unprotectedRecord();
        localStorage.setItem('omt_identity', JSON.stringify(existing));
        app._parseIdentityBackup.mockReturnValue({ record: unprotectedRecord(), clientName: '' });
        app._readIdentityBackupFile.mockResolvedValue('file-content');
        app.showConfirm = vi.fn(async () => false);

        await app._identityImportFileChanged({ target: { files: [{}], value: '' } });

        expect(localStorage.getItem('omt_identity')).toBe(JSON.stringify(existing));
        expect(app._loadIdentity).not.toHaveBeenCalled();
    }));

    it('surfaces structured parse failures as their i18n keys', withDom(async () => {
        const app = makeSettingsApp();
        globalThis.app = app;
        app._renderBrowserIdentitySettings(document.getElementById('settingsContent'));
        app._readIdentityBackupFile.mockResolvedValue('garbage');
        app._parseIdentityBackup.mockImplementation(() => { throw new Error('omt-import:type'); });

        await app._identityImportFileChanged({ target: { files: [{}], value: '' } });

        expect(document.getElementById('identityBackupMsg').textContent)
            .toBe('settings_identity_import_err_type');
    }));
});

describe('settings.js native identity export UI', () => {
    it('gates the export capability on mobile shells only', () => {
        const app = makeSettingsApp();
        app._shellInfo = { mobile_shell: true, contract_version: 5 };
        expect(app._identityCanExportNative()).toBe(true);
        app._shellInfo = { desktop_shell: true, contract_version: 5 };
        expect(app._identityCanExportNative()).toBe(false);
        app._shellInfo = null;
        expect(app._identityCanExportNative()).toBe(false);
    });

    it('invokes pubkey, jwk, then share_text with the built envelope', withDom(async () => {
        const app = makeSettingsApp();
        globalThis.app = app;
        app._shellInfo = { mobile_shell: true };
        const invocations = [];
        app._shellInvoke = () => async (cmd, args) => {
            invocations.push({ cmd, args });
            if (cmd === 'get_identity_pubkey_ssh') return `${CANONICAL_PUBKEY} phone@android`;
            if (cmd === 'export_identity_private_jwk') return JWK;
            if (cmd === 'share_text') return null;
            throw new Error(`unexpected command ${cmd}`);
        };
        app.showPrompt = vi.fn(async () => 'secret');
        app.showConfirm = vi.fn();

        const p = app._identityExportNative();
        await vi.waitFor(() => {
            const radio = document.querySelector('input[name="identityExportFormat"][value="envelope"]');
            if (!radio) throw new Error('chooser not rendered');
            radio.click();
            document.getElementById('_fmtOk').click();
        });
        await p;

        expect(invocations.map(i => i.cmd)).toEqual([
            'get_identity_pubkey_ssh', 'export_identity_private_jwk', 'share_text',
        ]);
        expect(app._protectIdentityRecordForExport).toHaveBeenCalledTimes(1);
        // The browser download path is never taken on the native flow.
        expect(app._identitySaveBackupText).not.toHaveBeenCalled();
        // Envelope was built with the pubkey comment as client name.
        expect(app._identityBackupEnvelope).toHaveBeenCalledWith(
            expect.objectContaining({ encrypted: true, public_key: CANONICAL_PUBKEY }),
            'phone@android');
        const share = invocations[2];
        expect(share.args.title).toBe('omt-identity-test.json');
        expect(share.args.mime).toBe('application/json');
        expect(share.args.text).toContain('omt-identity-backup');
    }));

    it('saves the export through the Downloads bridge when the shell has it', withDom(async () => {
        // files_save shells put the export straight into the Downloads
        // collection (the same bridge Files-tab downloads use) — no share
        // sheet detour, exact mime carried through the opts override.
        const app = makeSettingsApp();
        globalThis.app = app;
        app._shellInfo = { mobile_shell: true, files_save: true };
        const invocations = [];
        const invoke = async (cmd, args) => {
            invocations.push({ cmd, args });
            if (cmd === 'get_identity_pubkey_ssh') return `${CANONICAL_PUBKEY} phone@android`;
            if (cmd === 'export_identity_private_jwk') return JWK;
            throw new Error(`unexpected command ${cmd}`);
        };
        app._shellInvoke = () => invoke;
        app._fileSaveBridgeInvoke = () => invoke;
        const saved = [];
        app._saveFileViaBridge = vi.fn(async (inv, bytes, name, opts) => {
            saved.push({ name, opts, len: bytes.length });
            return { handle: 'sf-1', path: 'Download/id_ed25519_omt_test.pem' };
        });
        app._showFileSavedModal = vi.fn();
        app.showPrompt = vi.fn();
        app.showConfirm = vi.fn(async () => true);

        const p = app._identityExportNative();
        await vi.waitFor(() => {
            const radio = document.querySelector('input[name="identityExportFormat"][value="openssh"]');
            if (!radio) throw new Error('chooser not rendered');
            if (!radio.checked) radio.click();
            document.getElementById('_fmtOk').click();
        });
        await p;

        expect(invocations.map(i => i.cmd)).toEqual([
            'get_identity_pubkey_ssh', 'export_identity_private_jwk',
        ]);
        expect(saved).toHaveLength(1);
        expect(saved[0].name).toBe('id_ed25519_omt_test.pem');
        expect(saved[0].opts.mime).toBe('text/plain');
        expect(saved[0].len).toBe('FAKE-PEM'.length);
        expect(app._showFileSavedModal).toHaveBeenCalledWith(
            'sf-1', 'Download/id_ed25519_omt_test.pem', 'id_ed25519_omt_test.pem', 'FAKE-PEM'.length);
        expect(invocations.some(i => i.cmd === 'share_text')).toBe(false);
    }));

    it('falls back to the share sheet when the save bridge fails', withDom(async () => {
        const app = makeSettingsApp();
        globalThis.app = app;
        app._shellInfo = { mobile_shell: true, files_save: true };
        const invocations = [];
        const invoke = async (cmd, args) => {
            invocations.push({ cmd, args });
            if (cmd === 'get_identity_pubkey_ssh') return `${CANONICAL_PUBKEY} phone@android`;
            if (cmd === 'export_identity_private_jwk') return JWK;
            if (cmd === 'share_text') return null;
            throw new Error(`unexpected command ${cmd}`);
        };
        app._shellInvoke = () => invoke;
        app._fileSaveBridgeInvoke = () => invoke;
        app._saveFileViaBridge = vi.fn(async () => {
            throw new Error('save_file_begin: not allowed by ACL');
        });
        app._showFileSavedModal = vi.fn();
        app.showPrompt = vi.fn();
        app.showConfirm = vi.fn(async () => true);

        const p = app._identityExportNative();
        await vi.waitFor(() => {
            const radio = document.querySelector('input[name="identityExportFormat"][value="openssh"]');
            if (!radio) throw new Error('chooser not rendered');
            if (!radio.checked) radio.click();
            document.getElementById('_fmtOk').click();
        });
        await p;

        expect(invocations.map(i => i.cmd)).toEqual([
            'get_identity_pubkey_ssh', 'export_identity_private_jwk', 'share_text',
        ]);
        expect(app._showFileSavedModal).not.toHaveBeenCalled();
        const share = invocations[2];
        expect(share.args.title).toBe('id_ed25519_omt_test.pem');
    }));

    it('shares an OpenSSH private key as text/plain when that format is chosen', withDom(async () => {
        const app = makeSettingsApp();
        globalThis.app = app;
        app._shellInfo = { mobile_shell: true };
        const invocations = [];
        app._shellInvoke = () => async (cmd, args) => {
            invocations.push({ cmd, args });
            if (cmd === 'get_identity_pubkey_ssh') return `${CANONICAL_PUBKEY} phone@android`;
            if (cmd === 'export_identity_private_jwk') return JWK;
            if (cmd === 'share_text') return null;
            throw new Error(`unexpected command ${cmd}`);
        };
        app.showPrompt = vi.fn();
        app.showConfirm = vi.fn(async () => true);

        const p = app._identityExportNative();
        await vi.waitFor(() => {
            const radio = document.querySelector('input[name="identityExportFormat"][value="openssh"]');
            if (!radio) throw new Error('chooser not rendered');
            if (!radio.checked) radio.click();
            document.getElementById('_fmtOk').click();
        });
        await p;

        expect(app._protectIdentityRecordForExport).not.toHaveBeenCalled();
        expect(app._openSshPrivatePemFromJwk).toHaveBeenCalledWith(JWK, 'phone@android');
        const share = invocations.find((i) => i.cmd === 'share_text');
        expect(share.args.mime).toBe('text/plain');
        expect(share.args.text).toBe('FAKE-PEM');
        expect(share.args.title).toBe('id_ed25519_omt_test.pem');
    }));

    it('passes the export purpose and stays silent when omtn asks for confirmation', withDom(async () => {
        // omtn-android gates the JWK behind a native confirm page (issue
        // #178 R8): the first invoke fails with "confirmation required" and
        // the page is about to be replaced — omta must not misreport that as
        // "app too old", and the invoke must carry the purpose string.
        const app = makeSettingsApp();
        globalThis.app = app;
        app._shellInfo = { mobile_shell: true };
        const invocations = [];
        app._shellInvoke = () => async (cmd, args) => {
            invocations.push({ cmd, args });
            if (cmd === 'get_identity_pubkey_ssh') return `${CANONICAL_PUBKEY} phone@android`;
            if (cmd === 'export_identity_private_jwk') {
                throw new Error('confirmation required — approve the export in the confirmation screen');
            }
            throw new Error(`unexpected command ${cmd}`);
        };
        app.showPrompt = vi.fn();
        app.showConfirm = vi.fn();

        app._identityRenderToken = 1;
        app._getIdentityPublicKeySSH = async () => CANONICAL_PUBKEY;
        await app._renderNativeIdentitySettings(document.getElementById('settingsContent'), 1);

        await app._identityExportNative();

        const exportCall = invocations.find((i) => i.cmd === 'export_identity_private_jwk');
        expect(exportCall.args.purpose).toBe('settings_identity_native_export_purpose');
        const message = document.querySelector('[data-settings-native-identity-message]');
        expect(message.textContent).not.toBe('settings_identity_export_app_too_old');
    }));

    it('shows the upgrade notice when the app is too old for the export commands', withDom(async () => {
        const app = makeSettingsApp();
        globalThis.app = app;
        app._shellInfo = { mobile_shell: true };
        app._shellInvoke = () => async (cmd) => {
            if (cmd === 'get_identity_pubkey_ssh') return CANONICAL_PUBKEY;
            throw new Error('command export_identity_private_jwk not found');
        };
        app.showPrompt = vi.fn();

        // Render the native tab first so the message element exists.
        app._identityRenderToken = 1;
        app._getIdentityPublicKeySSH = async () => CANONICAL_PUBKEY;
        await app._renderNativeIdentitySettings(document.getElementById('settingsContent'), 1);

        await app._identityExportNative();

        const message = document.querySelector('[data-settings-native-identity-message]');
        expect(message).not.toBeNull();
        expect(message.textContent).toBe('settings_identity_export_app_too_old');
    }));
});

describe('settings.js native identity import UI', () => {
    async function renderNativeIdentity(app, publicKey = CANONICAL_PUBKEY) {
        app._nativeIdentityBridge = true;
        app._isTauri = false;
        app._shellInfo = { platform: 'android', mobile_shell: true, contract_version: 5 };
        app._settingsTab = 'identity';
        app._identityRenderToken = 1;
        app._getIdentityPublicKeySSH = vi.fn(async () => publicKey);
        await app._renderNativeIdentitySettings(
            document.getElementById('settingsContent'),
            app._identityRenderToken,
            publicKey,
        );
    }

    function nativeImportEvent(file = { name: 'identity.json' }) {
        return { target: { files: [file], value: 'selected' } };
    }

    function nativeFeedback() {
        return document.querySelector('[data-settings-native-identity-notice]')
            || document.querySelector('[data-settings-native-identity-message]')
            || document.getElementById('identityBackupMsg');
    }

    it('shows a visible parse error and never calls native import', withDom(async () => {
        const app = makeSettingsApp();
        globalThis.app = app;
        await renderNativeIdentity(app);
        app._readIdentityBackupFile.mockResolvedValue('not a backup');
        app._parseIdentityBackup.mockRejectedValue(new Error('omt-import:type'));
        app._shellInvoke = vi.fn(() => vi.fn());

        await app._identityNativeImportFileChanged(nativeImportEvent({ name: 'broken.json' }));

        const message = nativeFeedback();
        expect(message).not.toBeNull();
        expect(message.textContent).toContain('settings_identity_import_err_type');
        expect(app._shellInvoke).not.toHaveBeenCalled();
    }));

    it('shows a visible password error and never calls native import', withDom(async () => {
        const app = makeSettingsApp();
        globalThis.app = app;
        await renderNativeIdentity(app);
        app._readIdentityBackupFile.mockResolvedValue('encrypted backup');
        app._parseIdentityBackup.mockResolvedValue({
            record: {
                public_key: CANONICAL_PUBKEY,
                private_key_enc: 'enc', private_key_iv: 'iv', salt: 'salt',
                iterations: 210000, encrypted: true,
            },
            clientName: 'phone@android',
        });
        app.showPrompt = vi.fn(async () => 'wrong password');
        app._verifyProtectedIdentityRecord.mockRejectedValue(new Error('decrypt failed'));
        app._shellInvoke = vi.fn(() => vi.fn());

        await app._identityNativeImportFileChanged(nativeImportEvent({ name: 'encrypted.json' }));

        const message = nativeFeedback();
        expect(message).not.toBeNull();
        expect(message.textContent).toContain('settings_identity_import_wrong_password');
        expect(app._shellInvoke).not.toHaveBeenCalled();
    }));

    it('keeps only a public-key marker when native approval navigates away', withDom(async () => {
        const app = makeSettingsApp();
        globalThis.app = app;
        await renderNativeIdentity(app);
        const imported = unprotectedRecord();
        app._readIdentityBackupFile.mockResolvedValue('valid backup');
        app._parseIdentityBackup.mockResolvedValue({ record: imported, clientName: 'phone@android' });
        const invoke = vi.fn(async (command, args) => {
            expect(command).toBe('import_identity_private_jwk');
            expect(args).toEqual({ jwk: JWK, comment: 'phone@android' });
            throw new Error('confirmation required — approve the import in the confirmation screen');
        });
        app._shellInvoke = vi.fn(() => invoke);

        await app._identityNativeImportFileChanged(nativeImportEvent());

        const raw = sessionStorage.getItem('omt_native_import_pending');
        expect(raw).not.toBeNull();
        const pending = JSON.parse(raw);
        expect(Object.keys(pending).sort()).toEqual(['publicKey', 'startedAt']);
        expect(pending.publicKey).toBe(imported.public_key);
        expect(typeof pending.startedAt).toBe('number');
        expect(JSON.stringify(pending)).not.toContain('private_key_jwk');
        expect(JSON.stringify(pending)).not.toContain(RFC8032_SEED);
        expect(invoke).toHaveBeenCalledTimes(1);
    }));

    async function resumeWithActualKey(app, expectedPublicKey, actualPublicKey) {
        await renderNativeIdentity(app, actualPublicKey);
        sessionStorage.setItem('omt_native_import_pending', JSON.stringify({
            publicKey: expectedPublicKey,
            startedAt: Date.now(),
        }));
        app._getIdentityPublicKeySSH.mockResolvedValue(actualPublicKey);
        const openSettingsTab = vi.fn();
        app.openSettingsTab = openSettingsTab;
        app._shellInvoke = vi.fn(() => { throw new Error('resume must not import again'); });
        await app._resumeNativeIdentityImport();
        await vi.waitFor(() => {
            if (!nativeFeedback()?.textContent.trim()) throw new Error('feedback not rendered');
        });
        return { openSettingsTab, feedback: nativeFeedback()?.textContent.trim() || '' };
    }

    it('resumes after approval, compares the real key, opens identity settings, and does not re-import', withDom(async () => {
        const app = makeSettingsApp();
        globalThis.app = app;
        const expected = `${CANONICAL_PUBKEY} imported-backup`;
        const actual = `${CANONICAL_PUBKEY} native-comment`;
        const { openSettingsTab, feedback } = await resumeWithActualKey(app, expected, actual);

        expect(app._getIdentityPublicKeySSH).toHaveBeenCalled();
        expect(openSettingsTab).toHaveBeenCalledWith('identity');
        expect(sessionStorage.getItem('omt_native_import_pending')).toBeNull();
        expect(app._shellInvoke).not.toHaveBeenCalled();
        expect(feedback).toContain('settings_identity_import_verified');
    }));

    it('reports a mismatched real key, clears the marker, and does not re-import', withDom(async () => {
        const app = makeSettingsApp();
        globalThis.app = app;
        const expected = CANONICAL_PUBKEY;
        const actual = sshPubkeyFromRaw(hexToBytes('11'.repeat(32))) + ' native-comment';
        const { openSettingsTab, feedback } = await resumeWithActualKey(app, expected, actual);

        expect(app._getIdentityPublicKeySSH).toHaveBeenCalled();
        expect(openSettingsTab).toHaveBeenCalledWith('identity');
        expect(sessionStorage.getItem('omt_native_import_pending')).toBeNull();
        expect(app._shellInvoke).not.toHaveBeenCalled();
        expect(feedback).toContain('settings_identity_import_not_applied');
    }));

    it('ignores repeated clicks while one native import is still pending', withDom(async () => {
        const app = makeSettingsApp();
        globalThis.app = app;
        await renderNativeIdentity(app);
        const imported = unprotectedRecord();
        const read = deferred();
        app._readIdentityBackupFile.mockReturnValue(read.promise);
        app._parseIdentityBackup.mockResolvedValue({ record: imported, clientName: '' });
        const invoke = vi.fn(async () => {
            throw new Error('confirmation required — approve the import in the confirmation screen');
        });
        app._shellInvoke = vi.fn(() => invoke);

        const first = app._identityNativeImportFileChanged(nativeImportEvent({ name: 'first.json' }));
        await vi.waitFor(() => {
            if (app._readIdentityBackupFile.mock.calls.length !== 1) throw new Error('first file read not started');
        });
        const second = app._identityNativeImportFileChanged(nativeImportEvent({ name: 'second.json' }));
        await Promise.resolve();
        expect(app._readIdentityBackupFile).toHaveBeenCalledTimes(1);
        expect(app._parseIdentityBackup).not.toHaveBeenCalled();
        expect(app._shellInvoke).not.toHaveBeenCalled();

        read.resolve('valid backup');
        await Promise.all([first, second]);
        expect(app._parseIdentityBackup).toHaveBeenCalledTimes(1);
        expect(app._shellInvoke).toHaveBeenCalledTimes(1);
        expect(invoke).toHaveBeenCalledTimes(1);
    }));
});

afterAll(() => {
    delete globalThis.__omtArgon2id;
});
