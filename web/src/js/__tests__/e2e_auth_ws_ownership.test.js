import { describe, it, expect, vi, afterEach } from 'vitest';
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

function fakeX25519() {
    let next = 1;
    return {
        utils: {
            randomPrivateKey: () => new Uint8Array(32).fill(next++),
        },
        getPublicKey: (privateKey) => privateKey.slice(),
        getSharedSecret: () => new Uint8Array(32).fill(3),
    };
}

afterEach(() => vi.restoreAllMocks());

describe('E2E full-auth websocket ownership', () => {
    it('does not let an old signing continuation overwrite the new websocket auth', async () => {
        const app = makeE2EApp();
        const wsA = { name: 'old' };
        const wsB = { name: 'new' };
        const entry = { ws: wsA };
        const oldSignature = deferred();
        app.terminals = { sid: entry };
        app.cryptoReady = true;
        app._appendSessionLoadingStep = vi.fn();
        app._captureDeviceIdentity = vi.fn(async () => null);
        app._identitySnapshotCurrent = vi.fn(async () => true);
        app._getIdentityPublicKeySSH = vi.fn(async () => 'ssh-ed25519 test');
        app._e2eGetX25519 = vi.fn(async () => fakeX25519());
        app._ed25519RawFromOpenSshPublicKey = vi.fn(() => new Uint8Array(32).fill(4));
        app._signWithIdentity = vi.fn()
            .mockImplementationOnce(() => oldSignature.promise)
            .mockResolvedValue(new Uint8Array(64).fill(5));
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

        const oldAuth = app._e2eStartAuth('sid', wsA);
        await vi.waitFor(() => expect(app._signWithIdentity).toHaveBeenCalledTimes(1));

        entry.ws = wsB;
        const newAuth = app._e2eStartAuth('sid', wsB);
        await expect(newAuth).resolves.toBe(true);
        const newPending = app.__e2ePending.sid;

        oldSignature.resolve(new Uint8Array(64).fill(6));
        await expect(oldAuth).resolves.toBe(false);

        expect(app.__e2ePending.sid).toBe(newPending);
        expect(app.__e2ePending.sid.ws).toBe(wsB);
        expect(app._sendFrame).toHaveBeenCalledTimes(1);
        expect(app._sendFrame).toHaveBeenCalledWith(wsB, expect.anything(), expect.anything());
    });

    it('drops a stale auth reply after an awaited TOFU check', async () => {
        const app = makeE2EApp();
        const wsA = { name: 'old' };
        const wsB = { name: 'new' };
        const attemptA = { ws: wsA };
        const attemptB = { ws: wsB };
        const publicKeyA = new Uint8Array(32).fill(1);
        const pendingA = {
            x25519Private: new Uint8Array(32).fill(2),
            publicKey: publicKeyA,
            identityPubkeySsh: 'ssh-ed25519 old',
            ws: wsA,
            attempt: attemptA,
        };
        const pendingB = { ws: wsB, attempt: attemptB, publicKey: new Uint8Array(32).fill(8) };
        const entry = { ws: wsA, e2eAuthAttempt: attemptA, e2eReady: false };
        const tofu = deferred();
        app.terminals = { sid: entry };
        app.sessions = [{ id: 'sid', device_id: 'device', device_name: 'device' }];
        app.__e2ePending = { sid: pendingA };
        app._e2eGetX25519 = vi.fn(async () => fakeX25519());
        app._e2eDeriveRawKey = vi.fn(async () => new Uint8Array(32).fill(3));
        app._computeKeyConfirm = vi.fn(async () => new Uint8Array([4]));
        app._e2eImportAesKey = vi.fn(async () => ({ transport: 'old' }));
        app._verifyAuthReplySignature = vi.fn(async () => 'ok');
        app._knownHostsCheck = vi.fn(() => tofu.promise);
        app._e2eReject = vi.fn();

        const reply = app._e2eHandleAuthReply('sid', { status: '' }, {
            ecdhPub: new Uint8Array(32).fill(5),
            ecdhPubEcho: publicKeyA,
            keyConfirm: new Uint8Array([4]),
            pubkey: 'fingerprint',
            reconnectToken: new Uint8Array(32).fill(6),
            ecdhSignature: new Uint8Array(64).fill(7),
            pubkeyRaw: new Uint8Array(32).fill(8),
            senderId: 73,
        }, wsA);
        await vi.waitFor(() => expect(app._knownHostsCheck).toHaveBeenCalledOnce());

        const currentSession = { ownerWs: wsB, currentKey: null };
        entry.ws = wsB;
        entry.e2eAuthAttempt = attemptB;
        app.__e2ePending.sid = pendingB;
        app.__e2eSessions = { sid: currentSession };
        tofu.resolve(true);
        await reply;

        expect(app.__e2eSessions.sid).toBe(currentSession);
        expect(app.__e2ePending.sid).toBe(pendingB);
        expect(entry.e2eReady).toBe(false);
        expect(app._e2eReject).not.toHaveBeenCalled();
    });

    it('routes an auth rejection only when websocket and ECDH echo both match', async () => {
        const app = makeE2EApp();
        const ws = { name: 'current' };
        const attempt = { ws };
        const publicKey = new Uint8Array(32).fill(1);
        app.sessions = [{ id: 'sid', client_version: '3.39.36' }];
        app.terminals = { sid: { ws, e2eAuthAttempt: attempt } };
        app.__e2ePending = {
            sid: { ws, attempt, publicKey, identityPubkeySsh: 'ssh-ed25519 test' },
        };
        app._e2eReject = vi.fn();
        app._e2eAuthRejectedDetails = vi.fn(() => ({ message: 'denied', kind: 'denied' }));

        await app._e2eHandleAuthReply('sid', { status: 'unauthorized' }, {
            challenge: new TextEncoder().encode('denied'),
            ecdhPubEcho: new Uint8Array(32).fill(2),
        }, ws);
        expect(app._e2eReject).not.toHaveBeenCalled();

        await app._e2eHandleAuthReply('sid', { status: 'unauthorized' }, {
            challenge: new TextEncoder().encode('denied'),
            ecdhPubEcho: publicKey,
        }, ws);
        expect(app._e2eReject).toHaveBeenCalledOnce();
    });

    it('keeps pre-rejection-echo omtc auth errors actionable during rollout', async () => {
        const app = makeE2EApp();
        const ws = { name: 'current' };
        const attempt = { ws };
        app.sessions = [{ id: 'sid', client_version: '3.39.35' }];
        app.terminals = { sid: { ws, e2eAuthAttempt: attempt } };
        app.__e2ePending = {
            sid: {
                ws,
                attempt,
                publicKey: new Uint8Array(32).fill(1),
                identityPubkeySsh: 'ssh-ed25519 test',
            },
        };
        app._e2eReject = vi.fn();
        app._e2eAuthRejectedDetails = vi.fn(() => ({ message: 'denied', kind: 'denied' }));

        await app._e2eHandleAuthReply('sid', { status: 'unauthorized' }, {
            challenge: new TextEncoder().encode('denied'),
            ecdhPubEcho: new Uint8Array(0),
        }, ws);

        expect(app._e2eReject).toHaveBeenCalledOnce();
    });
});

describe('E2E session-key websocket ownership', () => {
    it('does not mark the new connection ready from an old decrypt continuation', async () => {
        const app = makeE2EApp();
        const wsA = { name: 'old' };
        const wsB = { name: 'new' };
        const sessionA = { ownerWs: wsA, transportKey: {}, currentKey: null, sendSeq: 0 };
        const sessionB = { ownerWs: wsB, transportKey: {}, currentKey: null, sendSeq: 0 };
        const entry = { ws: wsA, e2eReady: false };
        const decrypted = deferred();
        app.__e2eSessions = { sid: sessionA };
        app.terminals = { sid: entry };
        app._e2eMyPubkeyRaw = vi.fn(() => null);
        app._scheduleAttachSnapshotRefresh = vi.fn();
        app._syncSessionLoadingVisibility = vi.fn();
        app._maybeCompleteReconnectAttempt = vi.fn();
        app._e2eUpdateIcon = vi.fn();
        app.stallDetector = { onStall: vi.fn(), arm: vi.fn(), disarm: vi.fn() };
        Object.defineProperty(app, '_Proto', {
            configurable: true,
            value: {
                SessionKeyBody: {
                    decode: () => ({
                        kv: 1,
                        key: new Uint8Array(60).fill(1),
                        pubkeyFingerprint: new Uint8Array(0),
                    }),
                },
            },
        });
        vi.spyOn(globalThis.crypto.subtle, 'decrypt').mockImplementation(() => decrypted.promise);
        vi.spyOn(globalThis.crypto.subtle, 'importKey').mockResolvedValue({ key: 'old' });

        const handling = app._e2eHandleSessionKey('sid', {}, new Uint8Array([1]), wsA);
        await vi.waitFor(() => expect(globalThis.crypto.subtle.decrypt).toHaveBeenCalledOnce());

        entry.ws = wsB;
        app.__e2eSessions.sid = sessionB;
        decrypted.resolve(new Uint8Array(32).fill(9).buffer);
        await handling;

        expect(app.__e2eSessions.sid).toBe(sessionB);
        expect(sessionB.currentKey).toBeNull();
        expect(entry.e2eReady).toBe(false);
        expect(app._scheduleAttachSnapshotRefresh).not.toHaveBeenCalled();
    });

    it('drops an incomplete transport session and queued key when its websocket closes', () => {
        const app = makeE2EApp();
        const wsA = { name: 'old' };
        const wsB = { name: 'new' };
        const partialSession = {
            ownerWs: wsA,
            transportKey: { old: true },
            currentKey: null,
        };
        app.terminals = { sid: { ws: wsA } };
        app.__e2eSessions = { sid: partialSession };
        app.__pendingSessionKeys = {
            sid: [{ ws: wsA, header: {}, body: new Uint8Array([1]) }],
        };

        expect(app._e2eDropIncompleteSessionForWs('sid', wsA)).toBe(true);
        app._e2eClearPendingAuth('sid', app.terminals.sid, wsA);
        app.terminals.sid.ws = wsB;

        expect(app.__e2eSessions.sid).toBeUndefined();
        expect(app.__pendingSessionKeys.sid).toBeUndefined();
        expect(app.terminals.sid.ws).toBe(wsB);
    });
});
