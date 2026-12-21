import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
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

function makeApp({ replySenderId, currentSenderId = 73, replyNonce } = {}) {
    const app = makeE2EApp();
    const ws = { readyState: 1 };
    const nonce = new Uint8Array(32).fill(9);
    Object.defineProperty(app, '_Proto', {
        configurable: true,
        value: {
            RekeyBody: {
                decode: vi.fn(() => ({
                    senderId: replySenderId,
                    ecdhPubEcho: replyNonce ?? nonce,
                })),
            },
        },
    });
    app.__e2eSessions = {
        sid: {
            senderId: currentSenderId,
            currentKey: { existing: true },
            reconnectToken: new Uint8Array([1, 2, 3]),
        },
    };
    app.terminals = {
        sid: {
            ws,
            e2ePendingRekey: {
                ws,
                senderId: currentSenderId,
                nonce,
            },
            e2eReady: false,
            e2eStatus: 'pending',
            reconnectAttemptActive: true,
            reconnectAttemptId: 9,
            sessionLoading: {
                active: true,
                lastMessage: 'Trying E2E resume',
            },
        },
    };
    app._e2eCleanup = vi.fn((sessionId) => {
        delete app.__e2eSessions[sessionId];
    });
    app._e2eStartAuth = vi.fn(async () => {});
    return { app, ws, nonce };
}

describe('E2E rekey rejection routing', () => {
    beforeEach(() => vi.useFakeTimers());
    afterEach(() => {
        vi.restoreAllMocks();
        vi.useRealTimers();
    });

    it('falls back to full auth immediately for its addressed expired token', async () => {
        const { app, ws } = makeApp({ replySenderId: 73 });

        await app._e2eHandleRekey('sid', { status: 'expired' }, new Uint8Array(), ws);

        expect(app._e2eCleanup).toHaveBeenCalledWith('sid');
        expect(app._e2eStartAuth).toHaveBeenCalledWith('sid', ws);
        expect(app.terminals.sid.reconnectAttemptActive).toBe(true);
        expect(app.terminals.sid.e2ePendingRekey).toBeNull();
        vi.advanceTimersByTime(2000);
        expect(app._e2eStartAuth).toHaveBeenCalledTimes(1);
    });

    it('ignores a broadcast rekey rejection addressed to another observer', async () => {
        const { app } = makeApp({ replySenderId: 99 });

        await app._e2eHandleRekey('sid', { status: 'unauthorized' }, new Uint8Array(), app.terminals.sid.ws);

        expect(app._e2eCleanup).not.toHaveBeenCalled();
        expect(app._e2eStartAuth).not.toHaveBeenCalled();
    });

    it('ignores later sibling rejections after its own rekey attempt is resolved', async () => {
        const { app, ws } = makeApp({ replySenderId: 73 });

        await app._e2eHandleRekey('sid', { status: 'unauthorized' }, new Uint8Array(), ws);
        app._Proto.RekeyBody.decode.mockReturnValue({ senderId: 99 });
        await app._e2eHandleRekey('sid', { status: 'unauthorized' }, new Uint8Array(), ws);

        expect(app._e2eCleanup).toHaveBeenCalledTimes(1);
        expect(app._e2eStartAuth).toHaveBeenCalledTimes(1);
    });

    it('ignores a matching sender reply delivered from an older websocket', async () => {
        const { app } = makeApp({ replySenderId: 73 });
        const staleWs = { readyState: 1 };

        await app._e2eHandleRekey('sid', { status: 'unauthorized' }, new Uint8Array(), staleWs);

        expect(app._e2eCleanup).not.toHaveBeenCalled();
        expect(app._e2eStartAuth).not.toHaveBeenCalled();
    });

    it('ignores a matching sender reply with a different request nonce', async () => {
        const { app, ws } = makeApp({
            replySenderId: 73,
            replyNonce: new Uint8Array(32).fill(8),
        });

        await app._e2eHandleRekey('sid', { status: 'unauthorized' }, new Uint8Array(), ws);

        expect(app._e2eCleanup).not.toHaveBeenCalled();
        expect(app._e2eStartAuth).not.toHaveBeenCalled();
        expect(app.terminals.sid.e2ePendingRekey).not.toBeNull();
    });

    it('signs and records an exact websocket, sender, and nonce correlation before sending rekey', async () => {
        const { app, ws } = makeApp({ replySenderId: 73 });
        const previousWebSocket = globalThis.WebSocket;
        globalThis.WebSocket = { OPEN: 1 };
        ws.send = vi.fn();
        app._appendSessionLoadingStep = vi.fn();
        app._signWithIdentity = vi.fn(async () => new Uint8Array([4, 5, 6]));
        app._encodeFrame = vi.fn(() => new Uint8Array([7, 8, 9]));
        let createdBody;
        app._Proto.RekeyBody.create = (value) => {
            createdBody = value;
            return value;
        };
        app._Proto.RekeyBody.encode = () => ({ finish: () => new Uint8Array([1]) });
        app._Proto.MsgType = { TYPE_REKEY: 13 };
        vi.spyOn(globalThis.crypto, 'getRandomValues').mockImplementation((array) => {
            array.fill(7);
            return array;
        });

        try {
            await expect(app._e2eTryReconnect('sid', ws)).resolves.toBe(true);
        } finally {
            globalThis.WebSocket = previousWebSocket;
        }

        const expectedNonce = new Uint8Array(32).fill(7);
        expect(createdBody.ecdhPub).toEqual(expectedNonce);
        expect(app._signWithIdentity).toHaveBeenCalledWith(new Uint8Array([
            1, 2, 3,
            ...expectedNonce,
            ...new TextEncoder().encode('sid'),
        ]),
        // B2-a: the rekey signature carries the session's captured keyRef
        // (null in the legacy path this test exercises).
        null);
        expect(app.terminals.sid.e2ePendingRekey).toMatchObject({
            ws,
            senderId: 73,
            nonce: expectedNonce,
        });
        expect(ws.send).toHaveBeenCalledTimes(1);
    });

    it('falls back to full auth when an addressed rekey reply is lost', async () => {
        const { app, ws } = makeApp({ replySenderId: 73 });
        const previousWebSocket = globalThis.WebSocket;
        globalThis.WebSocket = { OPEN: 1 };
        ws.send = vi.fn();
        app._appendSessionLoadingStep = vi.fn();
        app._signWithIdentity = vi.fn(async () => new Uint8Array([4, 5, 6]));
        app._encodeFrame = vi.fn(() => new Uint8Array([7, 8, 9]));
        app._Proto.RekeyBody.create = (value) => value;
        app._Proto.RekeyBody.encode = () => ({ finish: () => new Uint8Array([1]) });
        app._Proto.MsgType = { TYPE_REKEY: 13 };

        try {
            await app._e2eTryReconnect('sid', ws);
            vi.advanceTimersByTime(1999);
            expect(app._e2eStartAuth).not.toHaveBeenCalled();
            vi.advanceTimersByTime(1);
        } finally {
            globalThis.WebSocket = previousWebSocket;
        }

        expect(app._e2eCleanup).toHaveBeenCalledWith('sid');
        expect(app._e2eStartAuth).toHaveBeenCalledWith('sid', ws);
        expect(app.terminals.sid.e2ePendingRekey).toBeNull();
    });
});
