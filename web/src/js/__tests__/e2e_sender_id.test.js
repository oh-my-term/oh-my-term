// issue #16 W6-01: the browser's sender_id is the 4-byte prefix of every
// AES-GCM nonce it sends (nonce = sender_id || seq; omtc itself is always 0).
// AuthBody.sender_id sits in the plaintext AUTH reply, outside the
// Ed25519-signed canonical message, so a relay can rewrite it — to 0, to make
// this browser share omtc's nonce space under the same session key. The page
// therefore derives its id from its own transport key and never reads the
// reply's value back.
import { describe, it, expect, vi, afterEach } from 'vitest';
import { createHmac, createHash } from 'node:crypto';
import { readFileSync } from 'fs';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const e2eSrc = readFileSync(join(__dirname, '..', 'e2e.js'), 'utf-8');

function makeE2EApp() {
    const src = `
        class E2EApp {
            ${e2eSrc}
        }
        return new E2EApp();
    `;
    return new Function(src)();
}

function deferred() {
    let resolve;
    const promise = new Promise((done) => { resolve = done; });
    return { promise, resolve };
}

// The derivation restated with Node's own HMAC — independent of the page's
// Web Crypto call, so a drifted label, hash or byte order fails here.
// First 4 bytes (big-endian) of HMAC-SHA256(transportKey, 'omt-v3-sender-id-v1').
function expectedSenderId(transportKey, attempt = 0) {
    const label = attempt ? 'omt-v3-sender-id-v1#' + attempt : 'omt-v3-sender-id-v1';
    return createHmac('sha256', transportKey).update(label).digest().readUInt32BE(0);
}

function beBytes(value) {
    return [value >>> 24, (value >>> 16) & 0xff, (value >>> 8) & 0xff, value & 0xff];
}

// Two fixed transport keys. A's id has its top bit set (a full uint32, not a
// signed int32) — that pins large values surviving unchanged.
const TRANSPORT_KEY_A = Uint8Array.from({ length: 32 }, (_, i) => (i * 7 + 3) & 0xff);
const TRANSPORT_KEY_B = Uint8Array.from({ length: 32 }, (_, i) => (i * 4 + 11) & 0xff);
const ID_A = expectedSenderId(TRANSPORT_KEY_A);
const ID_B = expectedSenderId(TRANSPORT_KEY_B);

// Runs a successful AUTH reply (TOFU included) to completion and returns the
// app; `_e2e.sid` is whatever the page installed.
async function authReply({ replySenderId, transportKey = TRANSPORT_KEY_A, app = makeE2EApp() }) {
    const ws = { name: 'current' };
    const attempt = { ws };
    const publicKey = new Uint8Array(32).fill(1);
    const entry = { ws, e2eAuthAttempt: attempt, e2eReady: false };
    app.terminals = { sid: entry };
    app.sessions = [{ id: 'sid', device_id: 'device', device_name: 'device' }];
    app.__e2ePending = {
        sid: { ws, attempt, publicKey, x25519Private: new Uint8Array(32).fill(2) },
    };
    app._e2eGetX25519 = vi.fn(async () => ({
        getSharedSecret: () => new Uint8Array(32).fill(3),
    }));
    app._e2eDeriveRawKey = vi.fn(async () => transportKey.slice());
    app._computeKeyConfirm = vi.fn(async () => new Uint8Array([4]));
    app._verifyAuthReplySignature = vi.fn(async () => 'ok');
    app._knownHostsCheck = vi.fn(async () => true);
    app._e2eReject = vi.fn();

    await app._e2eHandleAuthReply('sid', { status: '' }, {
        ecdhPub: new Uint8Array(32).fill(5),
        ecdhPubEcho: publicKey,
        keyConfirm: new Uint8Array([4]),
        pubkey: 'fingerprint',
        reconnectToken: new Uint8Array(32).fill(6),
        ecdhSignature: new Uint8Array(64).fill(7),
        pubkeyRaw: new Uint8Array(32).fill(8),
        senderId: replySenderId,
    }, ws);

    expect(app._e2eReject).not.toHaveBeenCalled();
    expect(app._e2e.sid).toBeDefined();
    return app;
}

afterEach(() => vi.restoreAllMocks());

describe('E2E sender_id is derived from the transport key, never the AUTH reply', () => {
    it.each([
        ['0 (omtc own number — the nonce-reuse collision)', 0],
        ['another observer number', 73],
    ])('ignores a reply that offers %s', async (_case, replySenderId) => {
        const app = await authReply({ replySenderId });

        expect(app._e2e.sid.senderId).toBe(ID_A);
        expect(Number.isInteger(app._e2e.sid.senderId)).toBe(true);
        expect(app._e2e.sid.senderId).toBeGreaterThan(0);
        expect(app._e2e.sid.senderId).toBeLessThanOrEqual(0xffffffff);
        expect(app._e2e.sid.senderId).not.toBe(replySenderId);
    });

    it('matches the first 4 big-endian bytes of HMAC-SHA256(transportKey, label)', async () => {
        const app = makeE2EApp();

        await expect(app._e2eDeriveSenderId(TRANSPORT_KEY_A)).resolves.toBe(ID_A);
        await expect(app._e2eDeriveSenderId(TRANSPORT_KEY_B)).resolves.toBe(ID_B);
        expect(ID_A).toBeGreaterThanOrEqual(0x80000000); // guard on the test data itself
        expect(ID_B).not.toBe(ID_A);
    });

    it('gives observers with different transport keys different ids', async () => {
        // 200 handshakes, keys fixed by a hash so the run is reproducible.
        const app = makeE2EApp();
        const ids = [];
        for (let i = 0; i < 200; i++) {
            const transportKey = createHash('sha256').update('observer-' + i).digest();
            ids.push(await app._e2eDeriveSenderId(transportKey));
        }

        expect(ids.every((id) => Number.isInteger(id) && id > 0)).toBe(true);
        expect(new Set(ids).size).toBe(ids.length);

        // End to end: two observers of the same session do not share an id.
        const a = await authReply({ replySenderId: 73, transportKey: TRANSPORT_KEY_A });
        const b = await authReply({ replySenderId: 73, transportKey: TRANSPORT_KEY_B });
        expect(a._e2e.sid.senderId).toBe(ID_A);
        expect(b._e2e.sid.senderId).toBe(ID_B);
    });

    it('never returns 0: a zero draw is retried with "#n" appended to the label', async () => {
        const app = makeE2EApp();
        const labels = [];
        const macs = [
            new Uint8Array(32),                               // zero → retry
            Uint8Array.from([0, 0, 0, 5, ...new Array(28).fill(1)]),
        ];
        vi.spyOn(globalThis.crypto.subtle, 'importKey').mockResolvedValue({});
        vi.spyOn(globalThis.crypto.subtle, 'sign').mockImplementation(async (_alg, _key, data) => {
            labels.push(new TextDecoder().decode(data));
            return macs[labels.length - 1].buffer;
        });

        await expect(app._e2eDeriveSenderId(TRANSPORT_KEY_A)).resolves.toBe(5);
        expect(labels).toEqual(['omt-v3-sender-id-v1', 'omt-v3-sender-id-v1#1']);
        expect(expectedSenderId(TRANSPORT_KEY_A, 1)).toBe(
            createHmac('sha256', TRANSPORT_KEY_A).update('omt-v3-sender-id-v1#1')
                .digest().readUInt32BE(0)
        );
    });

    it('falls back to 1 after nine zero draws instead of ever handing out 0', async () => {
        const app = makeE2EApp();
        const labels = [];
        vi.spyOn(globalThis.crypto.subtle, 'importKey').mockResolvedValue({});
        vi.spyOn(globalThis.crypto.subtle, 'sign').mockImplementation(async (_alg, _key, data) => {
            labels.push(new TextDecoder().decode(data));
            return new Uint8Array(32).buffer;
        });

        await expect(app._e2eDeriveSenderId(TRANSPORT_KEY_A)).resolves.toBe(1);
        expect(labels).toHaveLength(9);
        expect(labels[0]).toBe('omt-v3-sender-id-v1');
        expect(labels[8]).toBe('omt-v3-sender-id-v1#8');
    });

    it('prefixes outgoing nonces with the derived id, never with omtc 0', async () => {
        const app = await authReply({ replySenderId: 0 });
        const session = app._e2e.sid;
        session.currentKey = { session: 'key' };

        expect(Array.from(app._e2eBuildNonce(session.senderId, 5))).toEqual([
            ...beBytes(ID_A), 0, 0, 0, 0, 0, 0, 0, 5,
        ]);

        let encryptIv;
        vi.spyOn(globalThis.crypto.subtle, 'encrypt').mockImplementation(async (opts) => {
            encryptIv = Array.from(opts.iv);
            return new Uint8Array(4).buffer;
        });
        const sealed = await app._e2eEncrypt(session, new Uint8Array([1, 2]), new Uint8Array([9, 9]));

        expect(encryptIv.slice(0, 4)).toEqual(beBytes(ID_A));
        expect(encryptIv.slice(0, 4)).not.toEqual([0, 0, 0, 0]);
        expect(Array.from(sealed.slice(0, 12))).toEqual(encryptIv);
    });

    it('does not install the session when ownership moved during the derivation await', async () => {
        const app = makeE2EApp();
        const wsA = { name: 'old' };
        const wsB = { name: 'new' };
        const attemptA = { ws: wsA };
        const attemptB = { ws: wsB };
        const publicKey = new Uint8Array(32).fill(1);
        const pendingA = { ws: wsA, attempt: attemptA, publicKey };
        const pendingB = { ws: wsB, attempt: attemptB, publicKey: new Uint8Array(32).fill(8) };
        const entry = { ws: wsA, e2eAuthAttempt: attemptA, e2eReady: false };
        app.terminals = { sid: entry };
        app.sessions = [{ id: 'sid', device_id: 'device', device_name: 'device' }];
        app.__e2ePending = { sid: pendingA };
        app._e2eGetX25519 = vi.fn(async () => ({
            getSharedSecret: () => new Uint8Array(32).fill(3),
        }));
        app._e2eDeriveRawKey = vi.fn(async () => TRANSPORT_KEY_A.slice());
        app._computeKeyConfirm = vi.fn(async () => new Uint8Array([4]));
        app._e2eImportAesKey = vi.fn(async () => ({ transport: 'key' }));
        app._verifyAuthReplySignature = vi.fn(async () => 'ok');
        app._knownHostsCheck = vi.fn(async () => true);
        const deriving = deferred();
        app._e2eDeriveSenderId = vi.fn(() => deriving.promise);
        app._e2eReject = vi.fn();

        const reply = app._e2eHandleAuthReply('sid', { status: '' }, {
            ecdhPub: new Uint8Array(32).fill(5),
            ecdhPubEcho: publicKey,
            keyConfirm: new Uint8Array([4]),
            pubkey: 'fingerprint',
            reconnectToken: new Uint8Array(32).fill(6),
            ecdhSignature: new Uint8Array(64).fill(7),
            pubkeyRaw: new Uint8Array(32).fill(8),
            senderId: 73,
        }, wsA);
        await vi.waitFor(() => expect(app._e2eDeriveSenderId).toHaveBeenCalledOnce());

        // A newer attempt takes the session while the HMAC is in flight.
        entry.ws = wsB;
        entry.e2eAuthAttempt = attemptB;
        app.__e2ePending.sid = pendingB;
        deriving.resolve(ID_A);
        await reply;

        expect(app._e2e.sid).toBeUndefined();
        expect(app.__e2ePending.sid).toBe(pendingB);
        expect(entry.e2eReady).toBe(false);
        expect(app._e2eReject).not.toHaveBeenCalled();
    });

    it('rekeys with the derived id and accepts only its own echo', async () => {
        const app = await authReply({ replySenderId: 0 });
        const ws = app.terminals.sid.ws;
        const session = app._e2e.sid;
        session.currentKey = { session: 'key' };
        const previousWebSocket = globalThis.WebSocket;
        globalThis.WebSocket = { OPEN: 1 };
        ws.readyState = 1;
        ws.send = vi.fn();
        app._appendSessionLoadingStep = vi.fn();
        app._signWithIdentity = vi.fn(async () => new Uint8Array([4, 5, 6]));
        app._encodeFrame = vi.fn(() => new Uint8Array([7, 8, 9]));
        app._scheduleAttachSnapshotRefresh = vi.fn();
        app._syncSessionLoadingVisibility = vi.fn();
        app._maybeCompleteReconnectAttempt = vi.fn();
        app._e2eUpdateIcon = vi.fn();
        app._e2eBindStallRecovery = vi.fn();
        const nonce = new Uint8Array(32).fill(7);
        vi.spyOn(globalThis.crypto, 'getRandomValues').mockImplementation((array) => {
            array.fill(7);
            return array;
        });
        let rekeyBody;
        let reply = { senderId: 0, ecdhPubEcho: nonce, newReconnectToken: new Uint8Array(32).fill(1) };
        Object.defineProperty(app, '_Proto', {
            configurable: true,
            value: {
                RekeyBody: {
                    create: (value) => { rekeyBody = value; return value; },
                    encode: () => ({ finish: () => new Uint8Array([1]) }),
                    decode: () => reply,
                },
                MsgType: { TYPE_REKEY: 13 },
            },
        });
        vi.useFakeTimers();

        try {
            await expect(app._e2eTryReconnect('sid', ws)).resolves.toBe(true);
            expect(rekeyBody.senderId).toBe(ID_A);
            expect(app.terminals.sid.e2ePendingRekey).toMatchObject({ ws, senderId: ID_A });

            // A relay rewriting the echo to 0 (or any other number) is ignored.
            await app._e2eHandleRekey('sid', { status: '' }, new Uint8Array(), ws);
            expect(app.terminals.sid.e2ePendingRekey).toMatchObject({ senderId: ID_A });
            expect(app.terminals.sid.e2eReady).toBe(false);
            reply = { senderId: 73, ecdhPubEcho: nonce, newReconnectToken: new Uint8Array(32).fill(1) };
            await app._e2eHandleRekey('sid', { status: '' }, new Uint8Array(), ws);
            expect(app.terminals.sid.e2ePendingRekey).toMatchObject({ senderId: ID_A });
            expect(app.terminals.sid.e2eReady).toBe(false);

            // Only the exact echo completes the resume; the id stays derived.
            reply = { senderId: ID_A, ecdhPubEcho: nonce, newReconnectToken: new Uint8Array(32).fill(2) };
            await app._e2eHandleRekey('sid', { status: '' }, new Uint8Array(), ws);
            expect(app.terminals.sid.e2ePendingRekey).toBeNull();
            expect(app.terminals.sid.e2eReady).toBe(true);
            expect(app._e2e.sid.senderId).toBe(ID_A);
        } finally {
            globalThis.WebSocket = previousWebSocket;
            vi.useRealTimers();
        }
    });

    it('keeps the reply field out of every assignment (diagnostic log only)', () => {
        expect(e2eSrc).not.toMatch(/=\s*authBody\.senderId\b/);
        expect(e2eSrc.match(/authBody\.senderId\b/g)).toHaveLength(1);
        // r2 R2-1: ownership is re-claimed right after the derivation await.
        expect(e2eSrc).toMatch(new RegExp(
            'const senderId = await this\\._e2eDeriveSenderId\\(rawKeyBytes\\);\\s*'
            + 'if \\(!this\\._e2eOwnsPendingAuth\\(sessionId, ws, pending\\)\\) return;'
        ));
    });

    // codex r1: the derivation is an await. Placed after the identity-binding
    // check it reopened the window that check closes — the binding could move
    // while the HMAC ran and the stale state was still installed. It now runs
    // before the TOFU ceremony, and nothing awaits between the binding check
    // and the install.
    it('derives the id before the binding check, with no await between that check and the install', () => {
        const derive = e2eSrc.indexOf('const senderId = await this._e2eDeriveSenderId(rawKeyBytes);');
        const tofu = e2eSrc.indexOf('await this._knownHostsCheck(');
        const bindingCheck = e2eSrc.indexOf('const staleAfterTofu = !!(pending.capturedIdentity');
        const install = e2eSrc.indexOf('this._e2e[sessionId] = {');
        expect(derive).toBeGreaterThan(-1);
        expect(derive).toBeLessThan(tofu);
        expect(tofu).toBeLessThan(bindingCheck);
        expect(bindingCheck).toBeLessThan(install);
        const tail = e2eSrc.slice(e2eSrc.indexOf('if (staleAfterTofu) {'), install);
        expect(tail).toMatch(/identity_error_binding_changed/);
        expect(tail).not.toMatch(/\bawait\b/);
    });

    it('rejects when the binding moves while the id is being derived', async () => {
        const app = makeE2EApp();
        const ws = { name: 'current' };
        const attempt = { ws };
        const publicKey = new Uint8Array(32).fill(1);
        const entry = { ws, e2eAuthAttempt: attempt, e2eReady: false };
        app.terminals = { sid: entry };
        app.sessions = [{ id: 'sid', device_id: 'device', device_name: 'device' }];
        app.__e2ePending = {
            sid: { ws, attempt, publicKey, x25519Private: new Uint8Array(32).fill(2), capturedIdentity: { v: 1 } },
        };
        app._e2eGetX25519 = vi.fn(async () => ({
            getSharedSecret: () => new Uint8Array(32).fill(3),
        }));
        app._e2eDeriveRawKey = vi.fn(async () => TRANSPORT_KEY_A.slice());
        app._computeKeyConfirm = vi.fn(async () => new Uint8Array([4]));
        app._e2eImportAesKey = vi.fn(async () => ({ transport: 'key' }));
        app._verifyAuthReplySignature = vi.fn(async () => 'ok');
        app._knownHostsCheck = vi.fn(async () => true);
        let binding = 1;
        app._identitySnapshotCurrent = vi.fn(async (snapshot) => snapshot.v === binding);
        app.t = (key) => key;
        app._e2eAuthRejectedDetails = vi.fn();
        const deriving = deferred();
        app._e2eDeriveSenderId = vi.fn(() => deriving.promise);
        app._e2eReject = vi.fn();

        const reply = app._e2eHandleAuthReply('sid', { status: '' }, {
            ecdhPub: new Uint8Array(32).fill(5),
            ecdhPubEcho: publicKey,
            keyConfirm: new Uint8Array([4]),
            pubkey: 'fingerprint',
            reconnectToken: new Uint8Array(32).fill(6),
            ecdhSignature: new Uint8Array(64).fill(7),
            pubkeyRaw: new Uint8Array(32).fill(8),
            senderId: 73,
        }, ws);
        await vi.waitFor(() => expect(app._e2eDeriveSenderId).toHaveBeenCalledOnce());
        binding = 2;   // the user rebinds the identity key while the HMAC is in flight
        deriving.resolve(ID_A);
        await reply;

        expect(app._e2e.sid).toBeUndefined();
        expect(app._e2eReject).toHaveBeenCalledOnce();
        expect(app._e2eReject.mock.calls[0][0]).toBe('sid');
        expect(app._e2eReject.mock.calls[0][1]).toBe('identity_error_binding_changed');
    });
});

// A re-delivered SESSION_KEY can carry the same key bytes with a higher kv.
// Nonces combine the sender ID with the outgoing sequence. Keep that sequence
// across key updates within one AUTH and start at zero for a fresh AUTH.
describe('E2E the send sequence never restarts inside one AUTH', () => {
    it('keeps the sequence across duplicate delivery, version changes and rotation', async () => {
        const source = name => readFileSync(join(__dirname, '..', name + '.js'), 'utf-8');
        const app = new Function(`
            ${source('proto_gen')}
            ${source('stall_detector')}
            class E2EApp {
                ${source('proto')}
                ${e2eSrc}
                stallDetector = new StallDetector();
            }
            return new E2EApp();
        `)();
        await authReply({ replySenderId: 73, app });
        app._scheduleAttachSnapshotRefresh = vi.fn();
        app.sessions[0].status = 'running';
        const session = app._e2e.sid;
        const ws = app.terminals.sid.ws;
        const P = app._Proto;
        const raw = crypto.getRandomValues(new Uint8Array(32));
        const rotated = crypto.getRandomValues(new Uint8Array(32));

        async function wrap(rawKey, kv) {
            const iv = crypto.getRandomValues(new Uint8Array(12));
            const ciphertext = await crypto.subtle.encrypt({ name: 'AES-GCM', iv }, session.transportKey, rawKey);
            const key = new Uint8Array(iv.length + ciphertext.byteLength);
            key.set(iv);
            key.set(new Uint8Array(ciphertext), iv.length);
            return app._encodeFrame({ sid: 'sid', type: P.MsgType.TYPE_SESSION_KEY },
                P.SessionKeyBody.encode({ kv, key }).finish());
        }

        async function deliver(frame) {
            const { header, body } = app._decodeFrame(frame);
            await app._e2eHandleSessionKey(header.sid, header, body, ws);
        }

        async function send(kv, seq, rawKey) {
            expect(session.currentKv).toBe(kv);
            expect(session.sendSeq).toBe(seq);
            const header = P.Header.encode({ sid: 'sid', type: P.MsgType.TYPE_HEARTBEAT,
                senderId: ID_A, kv, seq }).finish();
            const sealed = await app._e2eEncrypt(session, header, new Uint8Array());
            const nonce = sealed.subarray(0, 12);
            expect(Array.from(nonce)).toEqual([...beBytes(ID_A), 0, 0, 0, 0, 0, 0, 0, seq]);
            const key = await crypto.subtle.importKey('raw', rawKey, 'AES-GCM', false, ['decrypt']);
            const plain = await crypto.subtle.decrypt({ name: 'AES-GCM', iv: nonce, additionalData: header },
                key, sealed.subarray(12));
            expect(new Uint8Array(plain)).toEqual(Uint8Array.of(0));
        }

        try {
            const first = await wrap(raw, 1);
            await deliver(first);
            await send(1, 0, raw);
            await deliver(first);
            await send(1, 1, raw);
            await deliver(await wrap(raw, 2));
            await send(2, 2, raw);
            await deliver(await wrap(rotated, 3));
            await send(3, 3, rotated);
            await deliver(first);
            await send(3, 4, rotated);
            expect(session.sendSeq).toBe(5);
        } finally {
            app._e2eCleanup('sid');
        }
    });
});
