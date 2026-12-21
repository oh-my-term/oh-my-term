// gitea#9 / gitea#25: device-password AUTH (omtc passwd) over OPAQUE PAKE.
//
// Trial-based entry: the browser cannot know in advance that a device
// enabled password auth, so the authorized_keys rejection modal offers a
// password alternative, and a password-path rejection opens a retry modal.
// The Rust mirror lives in crates/omtc-lib/src/pake.rs + auth.rs; the wire
// fields are AuthBody.pake_request(16) / pake_response(17) / pake_finish(18)
// with register_key(14) / auth_issued_at(15) frozen on the KE1 frame and
// repeated verbatim on KE3. The retired HMAC password_proof(13) is gone —
// these tests pin the KE1 → KE2 → KE3 flow with a mocked wasm client
// (`__pakeWasmPromise` stub, same interface as the vendored module).

import { describe, it, expect, vi, afterEach } from 'vitest';
import { readFileSync } from 'fs';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';
import { JSDOM } from 'jsdom';

const __dirname = dirname(fileURLToPath(import.meta.url));
const e2eSrc = readFileSync(join(__dirname, '..', 'e2e.js'), 'utf-8');

function makeE2EApp() {
    const src = `
        class E2EApp {
            escHtml(s) {
                if (s == null) return '';
                const d = document.createElement('div');
                d.textContent = String(s);
                return d.innerHTML;
            }
            escAttr(s) {
                return String(s ?? '').replace(/&/g, '&amp;').replace(/"/g, '&quot;')
                    .replace(/'/g, '&#39;').replace(/</g, '&lt;').replace(/>/g, '&gt;');
            }
            ${e2eSrc}
        }
        return new E2EApp();
    `;
    return new Function(src)();
}

function setupDom() {
    const dom = new JSDOM('<!DOCTYPE html><body></body>');
    vi.stubGlobal('window', dom.window);
    vi.stubGlobal('document', dom.window.document);
    return dom;
}

function stubStartAuthCommon(app, ws) {
    app.terminals = { sid: { ws } };
    app.cryptoReady = true;
    app._appendSessionLoadingStep = vi.fn();
    app._captureDeviceIdentity = vi.fn(async () => null);
    app._identitySnapshotCurrent = vi.fn(async () => true);
    app._getIdentityPublicKeySSH = vi.fn(async () => 'ssh-ed25519 test');
    app._e2eGetX25519 = vi.fn(async () => ({
        utils: { randomPrivateKey: () => new Uint8Array(32).fill(1) },
        getPublicKey: (p) => p.slice(),
    }));
    app._ed25519RawFromOpenSshPublicKey = vi.fn(() => new Uint8Array(32).fill(4));
    app._signWithIdentity = vi.fn(async () => new Uint8Array(64).fill(5));
    app._sendFrame = vi.fn();
    Object.defineProperty(app, '_Proto', {
        configurable: true,
        value: {
            AuthBody: {
                create: (value) => value,
                encode: () => ({ finish: () => new Uint8Array([1]) }),
            },
            MsgType: { TYPE_AUTH: 1 },
        },
    });
}

afterEach(() => vi.restoreAllMocks());

// ── mock wasm client ────────────────────────────────────────────────────
// Same interface as web/src/js/vendor/omt-pake.js: client_login_start
// returns the flattened [u32-be ke1_len || ke1 || state] blob;
// client_login_finish returns the KE3 bytes.

const MOCK_KE1 = new Uint8Array([0xa0, 0xa1, 0xa2, 0xa3]);
const MOCK_STATE = new Uint8Array(48).fill(0x5a);
const MOCK_KE2 = new Uint8Array([0xb0, 0xb1, 0xb2]);
const MOCK_KE3 = new Uint8Array([0xc0, 0xc1, 0xc2]);

function flatPakeStart() {
    const blob = new Uint8Array(4 + MOCK_KE1.length + MOCK_STATE.length);
    new DataView(blob.buffer).setUint32(0, MOCK_KE1.length, false);
    blob.set(MOCK_KE1, 4);
    blob.set(MOCK_STATE, 4 + MOCK_KE1.length);
    return blob;
}

function stubPake(app, { start, finish } = {}) {
    const wasm = {
        client_login_start: start || (() => flatPakeStart()),
        client_login_finish: finish || (() => MOCK_KE3.slice()),
    };
    app.__pakeWasmPromise = Promise.resolve(wasm);
    return app;
}

async function sha256(bytes) {
    return new Uint8Array(await crypto.subtle.digest('SHA-256', bytes));
}

function concatBytes(...parts) {
    const total = parts.reduce((n, p) => n + p.length, 0);
    const out = new Uint8Array(total);
    let off = 0;
    for (const p of parts) { out.set(p, off); off += p.length; }
    return out;
}

// Expected _pakeContext bytes, built independently of e2e.js — pins the
// JS mirror of omtc pake.rs build_context (CTX_DOMAIN || be4-len-prefixed
// parts || register_key byte || issued_at be8).
async function expectedContext(deviceId, sid, userPk, ecdhPub, registerKey, issuedAtSecs) {
    const enc = new TextEncoder();
    const digest = await sha256(concatBytes(
        enc.encode('omt-pake-transport-v1'), ecdhPub, enc.encode(sid)));
    const parts = [
        enc.encode('omt-pake-r25519-sha512-3dh-argon2id-v1'),
        deviceId,
        digest,
        enc.encode(sid),
        userPk,
    ];
 let size = 0;
    for (const p of parts) size += 4 + p.length;
    const out = new Uint8Array('omt-pake-ctx-v1'.length + size + 1 + 8);
    out.set(enc.encode('omt-pake-ctx-v1'), 0);
    let off = 'omt-pake-ctx-v1'.length;
    const dv = new DataView(out.buffer);
    for (const p of parts) {
        dv.setUint32(off, p.length, false); off += 4;
        out.set(p, off); off += p.length;
    }
    out[off] = registerKey ? 1 : 0; off += 1;
    dv.setBigUint64(off, BigInt(issuedAtSecs), false);
    return out;
}

describe('gitea#25 password-mode AUTH request (KE1)', () => {
    it('defaults to ed25519: no pake fields on the body, signature over "ed25519"', async () => {
        const app = makeE2EApp();
        const ws = { name: 'ws' };
        stubStartAuthCommon(app, ws);

        let created = null;
        app._Proto.AuthBody.create = (v) => { created = v; return v; };
        await app._e2eStartAuth('sid', ws);

        const dec = new TextDecoder();
        expect(dec.decode(created.challenge)).toBe('ed25519');
        expect(created.pakeRequest).toBeUndefined();
        expect(created.registerKey).toBeUndefined();
        const signMsg = app._signWithIdentity.mock.calls[0][0];
        expect(dec.decode(signMsg.slice(0, 7))).toBe('ed25519');
    });

    it('stash flips the handshake to password mode: KE1 on the wire, intent frozen', async () => {
        const app = stubPake(makeE2EApp());
        const ws = { name: 'ws' };
        stubStartAuthCommon(app, ws);
        app.__e2ePasswordAuth = { sid: { password: 'device-pass-1', registerKey: true } };

        let created = null;
        app._Proto.AuthBody.create = (v) => { created = v; return v; };
        const before = Math.floor(Date.now() / 1000);
        await app._e2eStartAuth('sid', ws);
        const after = Math.floor(Date.now() / 1000);

        const dec = new TextDecoder();
        expect(dec.decode(created.challenge)).toBe('password');
        expect(created.registerKey).toBe(true);
        expect(created.authIssuedAt).toBeGreaterThanOrEqual(before);
        expect(created.authIssuedAt).toBeLessThanOrEqual(after);
        // The wire KE1 is the wasm blob's head slice — never the client state.
        expect(new Uint8Array(created.pakeRequest)).toEqual(MOCK_KE1);
        expect(created.pakeFinish).toBeUndefined();

        // KE1 signature layout: 'password' || ecdh || sid || user_pk ||
        // (no proof bytes) || rk=1 || issued_at_be8. The proof slot stays
        // empty until the KE3 frame — that is what makes the KE1
        // non-replayable as a finalization.
        const enc = new TextEncoder();
        const pubKey = new Uint8Array(32).fill(1);
        const userPk = new Uint8Array(32).fill(4);
        const tsBytes = new Uint8Array(8);
        new DataView(tsBytes.buffer).setBigUint64(0, BigInt(created.authIssuedAt), false);
        const signMsg = app._signWithIdentity.mock.calls[0][0];
        expect(signMsg).toEqual(concatBytes(
            enc.encode('password'), pubKey, enc.encode('sid'), userPk,
            new Uint8Array([1]), tsBytes,
        ));

        // Pending stash keeps the client state + password for exactly one
        // KE2 round-trip, plus the frozen intent the KE3 must repeat.
        const pake = app.__e2ePending.sid.pake;
        // stateBlob is the FULL flattened start blob (finish re-splits it).
        expect(pake.stateBlob).toEqual(flatPakeStart());
        expect(pake.password).toBe('device-pass-1');
        expect(pake.registerKey).toBe(true);
        expect(pake.issuedAtSecs).toBe(created.authIssuedAt);
        expect(pake.userPkBytes).toEqual(userPk);
    });

    it('signs the UTF-8 bytes of a non-ASCII session id', async () => {
        const app = stubPake(makeE2EApp());
        const ws = { name: 'ws' };
        stubStartAuthCommon(app, ws);
        app.terminals = { '会话-sid': { ws } };
        app.__e2ePasswordAuth = { '会话-sid': { password: 'device-pass-1', registerKey: false } };

        let created = null;
        app._Proto.AuthBody.create = (v) => { created = v; return v; };
        await app._e2eStartAuth('会话-sid', ws);

        // UTF-8 length of '会话-sid' is 3+3+4=10 bytes, NOT the UTF-16 count 6.
        const sidBytes = new TextEncoder().encode('会话-sid');
        expect(sidBytes.length).toBe(10);
        const signMsg = app._signWithIdentity.mock.calls[0][0];
        // 'password'(8) + ecdh(32) then the sid bytes at offset 40.
        expect(signMsg.slice(40, 50)).toEqual(sidBytes);
        expect(new Uint8Array(created.pakeRequest)).toEqual(MOCK_KE1);
    });

    it('stash without registerKey sends registerKey=false and rk byte 0', async () => {
        const app = stubPake(makeE2EApp());
        const ws = { name: 'ws' };
        stubStartAuthCommon(app, ws);
        app.__e2ePasswordAuth = { sid: { password: 'device-pass-1', registerKey: false } };

        let created = null;
        app._Proto.AuthBody.create = (v) => { created = v; return v; };
        await app._e2eStartAuth('sid', ws);
        expect(created.registerKey).toBe(false);

        // Last 9 bytes: rk byte (0) followed by the big-endian timestamp.
        const signMsg = app._signWithIdentity.mock.calls[0][0];
        expect(signMsg[signMsg.length - 9]).toBe(0);
    });

    it('wasm load failure fails closed — no frame, no legacy-proof fallback', async () => {
        const app = makeE2EApp();
        const ws = { name: 'ws' };
        stubStartAuthCommon(app, ws);
        app.__pakeWasmPromise = Promise.reject(new Error('omt:pake-unavailable'));
        app._e2eReject = vi.fn();
        app.__e2ePasswordAuth = { sid: { password: 'device-pass-1', registerKey: false } };

        await expect(app._e2eStartAuth('sid', ws)).resolves.toBe(false);
        expect(app._e2eReject).toHaveBeenCalledOnce();
        expect(app._sendFrame).not.toHaveBeenCalled();
        expect(app.__e2ePending?.sid?.pake ?? null).toBeNull();
    });
});

describe('gitea#25 pake_continue round (KE2 → KE3)', () => {
    const DEVICE_PK = new Uint8Array(32).fill(0x7d);

    function setupPending(app, ws, pakeOverrides = {}) {
        const attempt = { ws };
        const publicKey = new Uint8Array(32).fill(1);
        app.terminals = { sid: { ws, e2eAuthAttempt: attempt } };
        app.__e2ePending = {
            sid: {
                ws, attempt, publicKey,
                identityPubkeySsh: 'ssh-ed25519 test',
                identityPubkeyRaw: new Uint8Array(32).fill(4),
                identityKeyRef: null,
                pake: {
                    state: 'ready',
                    stateBlob: flatPakeStart(),
                    password: 'device-pass-1',
                    registerKey: true,
                    issuedAtSecs: 1770000000,
                    userPkBytes: new Uint8Array(32).fill(4),
                    ...pakeOverrides,
                },
            },
        };
        app._e2eReject = vi.fn();
        app._signWithIdentity = vi.fn(async () => new Uint8Array(64).fill(5));
        app._sendFrame = vi.fn();
        Object.defineProperty(app, '_Proto', {
            configurable: true,
            value: {
                AuthBody: {
                    create: (value) => value,
                    encode: () => ({ finish: () => new Uint8Array([1]) }),
                },
                MsgType: { TYPE_AUTH: 1 },
            },
        });
        return { attempt, publicKey };
    }

    it('verifies KE2, builds the context, and sends KE3 in the proof slot', async () => {
        const captured = {};
        const app = stubPake(makeE2EApp(), {
            finish: (stateBlob, password, ke2, context, serverId) => {
                captured.stateBlob = stateBlob;
                captured.password = password;
                captured.ke2 = ke2;
                captured.context = context;
                captured.serverId = serverId;
                return MOCK_KE3.slice();
            },
        });
        const ws = { name: 'ws' };
        const { publicKey } = setupPending(app, ws);

        let created = null;
        app._Proto.AuthBody.create = (v) => { created = v; return v; };
        await app._e2eHandleAuthReply('sid', { status: 'pake_continue' }, {
            pakeResponse: MOCK_KE2,
            pubkeyRaw: DEVICE_PK,
            ecdhPubEcho: publicKey,
        }, ws);

        // The wasm client got the stashed flattened blob + password, the
        // relayed KE2 verbatim, and the device identity pubkey from the KE2
        // frame.
        expect(new Uint8Array(captured.stateBlob)).toEqual(flatPakeStart());
        expect(captured.password).toBe('device-pass-1');
        expect(new Uint8Array(captured.ke2)).toEqual(MOCK_KE2);
        expect(new Uint8Array(captured.serverId)).toEqual(DEVICE_PK);

        // Context binding: transport digest + frozen intent, byte-identical
        // to the omtc-side construction.
        const enc = new TextEncoder();
        expect(new Uint8Array(captured.context)).toEqual(await expectedContext(
            DEVICE_PK, 'sid', new Uint8Array(32).fill(4), publicKey, true, 1770000000));

        // KE3 frame: proof slot carries the KE3, intent repeated verbatim.
        const dec = new TextDecoder();
        expect(dec.decode(created.challenge)).toBe('password');
        expect(new Uint8Array(created.pakeFinish)).toEqual(MOCK_KE3);
        expect(created.registerKey).toBe(true);
        expect(created.authIssuedAt).toBe(1770000000);

        const userPk = new Uint8Array(32).fill(4);
        const tsBytes = new Uint8Array(8);
        new DataView(tsBytes.buffer).setBigUint64(0, BigInt(1770000000), false);
        const signMsg = app._signWithIdentity.mock.calls[0][0];
        expect(signMsg).toEqual(concatBytes(
            enc.encode('password'), publicKey, enc.encode('sid'), userPk,
            MOCK_KE3, new Uint8Array([1]), tsBytes,
        ));
        expect(app._sendFrame).toHaveBeenCalledOnce();

        // Password dropped from memory right after the KE3 leaves.
        expect(app.__e2ePending.sid.pake.password).toBe('');
        expect(app.__e2ePending.sid.pake.state).toBe('awaiting_result');
        expect(app._e2eReject).not.toHaveBeenCalled();
    });

    it('a replayed pake_continue after the KE3 left is dropped, not re-finished', async () => {
        const app = stubPake(makeE2EApp());
        const ws = { name: 'ws' };
        const { publicKey } = setupPending(app, ws);
        const reply = {
            pakeResponse: MOCK_KE2,
            pubkeyRaw: DEVICE_PK,
            ecdhPubEcho: publicKey,
        };

        await app._e2eHandleAuthReply('sid', { status: 'pake_continue' }, reply, ws);
        expect(app._sendFrame).toHaveBeenCalledOnce();

        // Replay of the exact same KE2: the login is consumed; the blanked
        // password must never be re-run through finish.
        await app._e2eHandleAuthReply('sid', { status: 'pake_continue' }, reply, ws);
        expect(app._sendFrame).toHaveBeenCalledOnce();
        expect(app._e2eReject).not.toHaveBeenCalled();
    });

    it('a stale finish failure does not tear down a newer handshake', async () => {
        const app = stubPake(makeE2EApp(), {
            finish: () => { throw new Error('ke2 mac mismatch'); },
        });
        const ws = { name: 'ws' };
        const { publicKey } = setupPending(app, ws);
        // Ownership was lost while the old attempt awaited the wasm —
        // e.g. a newer attempt already replaced this pending entry.
        app._e2eOwnsPendingAuth = vi.fn(() => false);

        await app._e2eHandleAuthReply('sid', { status: 'pake_continue' }, {
            pakeResponse: MOCK_KE2,
            pubkeyRaw: DEVICE_PK,
            ecdhPubEcho: publicKey,
        }, ws);

        expect(app._e2eReject).not.toHaveBeenCalled();
        expect(app._sendFrame).not.toHaveBeenCalled();
    });

    it('a KE2 that fails client-side verification is the wrong-password outcome', async () => {
        const app = stubPake(makeE2EApp(), {
            finish: () => { throw new Error('ke2 mac mismatch'); },
        });
        const ws = { name: 'ws' };
        const { publicKey } = setupPending(app, ws);

        await app._e2eHandleAuthReply('sid', { status: 'pake_continue' }, {
            pakeResponse: MOCK_KE2,
            pubkeyRaw: DEVICE_PK,
            ecdhPubEcho: publicKey,
        }, ws);

        expect(app._e2eReject).toHaveBeenCalledOnce();
        expect(app._e2eReject.mock.calls[0][1]).toBe(app._e2eT('e2e_password_wrong'));
        // password_rejected classification → the retry modal (with the
        // password section) comes up instead of the generic failure overlay.
        expect(app._e2eReject.mock.calls[0][2].details).toMatchObject({
            kind: 'password_rejected',
        });
        expect(app._sendFrame).not.toHaveBeenCalled();
    });

    it('malformed pake_continue (missing device key) rejects without a frame', async () => {
        const app = stubPake(makeE2EApp());
        const ws = { name: 'ws' };
        const { publicKey } = setupPending(app, ws);

        await app._e2eHandleAuthReply('sid', { status: 'pake_continue' }, {
            pakeResponse: MOCK_KE2,
            pubkeyRaw: new Uint8Array(8),
            ecdhPubEcho: publicKey,
        }, ws);

        expect(app._e2eReject).toHaveBeenCalledOnce();
        expect(app._sendFrame).not.toHaveBeenCalled();
    });

    it('pake_continue without an in-flight PAKE login is rejected', async () => {
        const app = stubPake(makeE2EApp());
        const ws = { name: 'ws' };
        const { publicKey } = setupPending(app, ws, { absent: true });
        delete app.__e2ePending.sid.pake;

        await app._e2eHandleAuthReply('sid', { status: 'pake_continue' }, {
            pakeResponse: MOCK_KE2,
            pubkeyRaw: DEVICE_PK,
            ecdhPubEcho: publicKey,
        }, ws);

        expect(app._e2eReject).toHaveBeenCalledOnce();
        expect(app._sendFrame).not.toHaveBeenCalled();
    });
});

describe('gitea#9 stash lifecycle', () => {
    it('survives an auth rejection so the retry modal can resubmit', async () => {
        const app = makeE2EApp();
        const ws = { name: 'ws' };
        const attempt = { ws };
        const publicKey = new Uint8Array(32).fill(1);
        app.sessions = [{ id: 'sid', client_version: '3.39.36' }];
        app.terminals = { sid: { ws, e2eAuthAttempt: attempt } };
        app.__e2ePending = {
            sid: { ws, attempt, publicKey, identityPubkeySsh: 'ssh-ed25519 test' },
        };
        app.__e2ePasswordAuth = { sid: { password: 'device-pass-1', registerKey: false } };
        app._e2eReject = vi.fn();
        app._e2eAuthRejectedDetails = vi.fn(() => ({ message: 'denied', kind: 'denied' }));

        await app._e2eHandleAuthReply('sid', { status: 'unauthorized' }, {
            challenge: new TextEncoder().encode('password verification failed'),
            ecdhPubEcho: publicKey,
        }, ws);

        expect(app._e2eReject).toHaveBeenCalledOnce();
        expect(app.__e2ePasswordAuth.sid).toEqual({
            password: 'device-pass-1',
            registerKey: false,
        });
    });

    it('is cleared once the handshake completes', async () => {
        const app = makeE2EApp();
        const ws = { name: 'ws' };
        const attempt = { ws };
        const publicKey = new Uint8Array(32).fill(1);
        app.sessions = [{ id: 'sid', device_id: 'dev1', client_version: '3.39.36' }];
        app.terminals = { sid: { ws, e2eAuthAttempt: attempt } };
        app.__e2ePending = {
            sid: { ws, attempt, publicKey, identityPubkeySsh: 'ssh-ed25519 test' },
        };
        app.__e2ePasswordAuth = { sid: { password: 'device-pass-1', registerKey: true } };
        app._e2eGetX25519 = vi.fn(async () => ({
            getSharedSecret: () => new Uint8Array(32).fill(3),
        }));
        app._e2eDeriveRawKey = vi.fn(async () => new Uint8Array(32).fill(9));
        app._computeKeyConfirm = vi.fn(async () => new Uint8Array(32).fill(4));
        app._e2eImportAesKey = vi.fn(async () => ({ aes: true }));
        app._verifyAuthReplySignature = vi.fn(async () => 'ok');
        app._knownHostsCheck = vi.fn(async () => true);
        app._e2eSupersedeOpenCeremonyIfStale = vi.fn();
        app._e2eReject = vi.fn();

        await app._e2eHandleAuthReply('sid', { status: '' }, {
            ecdhPub: new Uint8Array(32).fill(5),
            ecdhPubEcho: publicKey,
            keyConfirm: new Uint8Array(32).fill(4),
            pubkey: 'fingerprint',
            reconnectToken: new Uint8Array(32).fill(6),
            ecdhSignature: new Uint8Array(64).fill(7),
            pubkeyRaw: new Uint8Array(32).fill(8),
            senderId: 73,
        }, ws);

        expect(app._e2eReject).not.toHaveBeenCalled();
        expect(app.__e2ePasswordAuth.sid).toBeUndefined();
        expect(app._e2e.sid.transportKey).toEqual({ aes: true });
    });
});

describe('gitea#9 rejection classification', () => {
    function detailsFor(app, errorMsg) {
        return app._e2eAuthRejectedDetails(errorMsg, 'ssh-ed25519 AAAA test');
    }

    it('classifies omtc password errors as password_rejected', () => {
        const app = makeE2EApp();
        for (const msg of [
            'password verification failed',
            'password auth is not enabled on this device',
            'password attempt rejected: retry after 3s',
            'passwd store unusable',
        ]) {
            expect(detailsFor(app, msg).kind).toBe('password_rejected');
        }
    });

    it('keeps authorized_keys and signature rejections on their existing paths', () => {
        const app = makeE2EApp();
        expect(detailsFor(app, 'browser key not in authorized_keys: SHA256:x').kind)
            .toBe('authorized_keys_missing');
        expect(detailsFor(app, 'browser signature verification failed').kind)
            .toBeUndefined();
    });
});

describe('gitea#9 password modal UI', () => {
    it('authorized_keys modal offers the password section and submits the stash', () => {
        const dom = setupDom();
        const app = makeE2EApp();
        const ws = { name: 'ws' };
        app.terminals = {
            sid: {
                ws,
                e2eRejectDetails: {
                    kind: 'authorized_keys_missing',
                    title: 'Authorize',
                    body: 'not authorized',
                    pubkey: 'ssh-ed25519 AAAA test',
                    message: 'msg',
                },
            },
        };
        app._e2eAuthorizePubkeyQrHtml = vi.fn(() => '<svg></svg>');
        app.retryE2E = vi.fn();
        app._openE2eIdentitySettings = vi.fn();

        app._showE2eAuthorizePubkeyModal('sid');
        const overlay = dom.window.document.querySelector('[data-e2e-authorize-pubkey-modal]');
        expect(overlay).toBeTruthy();
        const input = overlay.querySelector('[data-e2e-authorize-password]');
        expect(input).toBeTruthy();
        expect(overlay.querySelector('[data-e2e-authorize-password-temp]').textContent)
            .toBeTruthy();
        expect(overlay.querySelector('[data-e2e-authorize-password-register]').textContent)
            .toBeTruthy();

        input.value = 'device-pass-1';
        expect(input.closest('[data-e2e-authorize-password-section]').hidden).toBe(true);
        overlay.querySelector('[data-auth-password]').click();
        expect(overlay.querySelector('[data-auth-key-panel]').hidden).toBe(true);
        overlay.querySelector('[data-e2e-authorize-password-register]').click();
        expect(app.retryE2E).not.toHaveBeenCalled();
        overlay.querySelector('[data-e2e-authorize-retry]').click();

        expect(dom.window.document.querySelector('[data-e2e-authorize-pubkey-modal]')).toBeNull();
        expect(app.__e2ePasswordAuth.sid).toEqual({
            password: 'device-pass-1',
            registerKey: true,
        });
        expect(app.retryE2E).toHaveBeenCalledOnce();
    });

    it('password_rejected opens the retry modal without the QR ceremony', () => {
        const dom = setupDom();
        const app = makeE2EApp();
        app.terminals = {
            sid: {
                e2eRejectDetails: {
                    kind: 'password_rejected',
                    title: 'pw failed',
                    body: 'password verification failed',
                    message: 'pw failed',
                },
            },
        };
        app._e2eAuthorizePubkeyQrHtml = vi.fn(() => '<svg></svg>');
        app.retryE2E = vi.fn();

        app._showE2eAuthorizePubkeyModal('sid');
        const overlay = dom.window.document.querySelector('[data-e2e-authorize-pubkey-modal]');
        expect(overlay).toBeTruthy();
        expect(app._e2eAuthorizePubkeyQrHtml).not.toHaveBeenCalled();
        expect(overlay.querySelector('[data-e2e-authorize-pubkey-grid]')).toBeNull();

        const input = overlay.querySelector('[data-e2e-authorize-password]');
        input.value = 'short';
        overlay.querySelector('[data-e2e-authorize-retry]').click();
        // Too short → inline error, no stash, no retry.
        const errBox = overlay.querySelector('[data-e2e-authorize-password-error]');
        expect(errBox.style.display).not.toBe('none');
        expect(app.__e2ePasswordAuth?.sid).toBeUndefined();
        expect(app.retryE2E).not.toHaveBeenCalled();

        input.value = 'device-pass-1';
        overlay.querySelector('[data-e2e-authorize-retry]').click();
        expect(app.__e2ePasswordAuth.sid).toEqual({
            password: 'device-pass-1',
            registerKey: false,
        });
        expect(app.retryE2E).toHaveBeenCalledOnce();
    });

    it('Enter in the password field submits the temp (non-registering) connect', () => {
        const dom = setupDom();
        const app = makeE2EApp();
        app.terminals = {
            sid: {
                e2eRejectDetails: {
                    kind: 'password_rejected',
                    title: 'pw failed',
                    body: 'retry after 3s',
                    message: 'pw failed',
                },
            },
        };
        app.retryE2E = vi.fn();

        app._showE2eAuthorizePubkeyModal('sid');
        const overlay = dom.window.document.querySelector('[data-e2e-authorize-pubkey-modal]');
        const input = overlay.querySelector('[data-e2e-authorize-password]');
        input.value = 'device-pass-1';
        input.dispatchEvent(new dom.window.KeyboardEvent('keydown', {
            key: 'Enter',
            bubbles: true,
        }));

        expect(app.__e2ePasswordAuth.sid).toEqual({
            password: 'device-pass-1',
            registerKey: false,
        });
        expect(app.retryE2E).toHaveBeenCalledOnce();
    });
});
