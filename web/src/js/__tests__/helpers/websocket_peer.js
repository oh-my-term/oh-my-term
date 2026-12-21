import { webcrypto } from 'node:crypto';
import { once } from 'node:events';
import { createServer } from 'node:http';
import { createServer as createViteServer } from 'vite';
import { expect, onTestFinished } from 'vitest';

export async function listenWebSocketPeer(handleRequest) {
    const server = createServer(handleRequest);
    const vite = await createViteServer({
        configFile: false,
        optimizeDeps: { noDiscovery: true, include: [] },
        server: { middlewareMode: true, watch: null, ws: { server } },
    });
    const peers = [];
    vite.ws.on('connection', peer => {
        const frames = [];
        peer.on('message', frame => frames.push(frame));
        peers.push({ peer, frames });
    });
    server.listen(0, '127.0.0.1');
    await once(server, 'listening', { signal: AbortSignal.timeout(2000) });
    const url = `ws://127.0.0.1:${server.address().port}/?token=${vite.config.webSocketToken}`;
    onTestFinished(async () => {
        for (const { peer } of peers) peer.terminate();
        await vite.close();
        await new Promise(resolve => server.close(resolve));
    });

    return {
        url,
        async accept(index = 0) {
            await expect.poll(() => peers.length, { timeout: 2000 }).toBeGreaterThan(index);
            return peers[index];
        },
    };
}

export async function listenWebSocket() {
    const { url, accept } = await listenWebSocketPeer();
    let nextIndex = 0;
    return async function connect(app, entry) {
        const index = nextIndex++;
        const ws = new WebSocket(url, 'vite-hmr');
        ws.binaryType = 'arraybuffer';
        await once(ws, 'open', { signal: AbortSignal.timeout(2000) });
        const { peer, frames } = await accept(index);
        const key = await webcrypto.subtle.generateKey({ name: 'AES-GCM', length: 256 }, false, ['encrypt', 'decrypt']);
        const id = entry.sessionId;
        const client = { currentKey: key, currentKv: 1, senderId: 1, sendSeq: 0, ownerWs: ws, receive: { lastSeen: new Map() } };
        const remote = { currentKey: key, currentKv: 1, senderId: 0, sendSeq: 0 };
        app.terminals[id] = entry;
        app._e2e[id] = client;
        Object.assign(entry, { ws, wsConfirmed: true, e2eReady: true });
        ws.addEventListener('message', event => {
            const frame = new Uint8Array(event.data);
            const { header, body } = app._decodeFrame(frame);
            app._handleEncryptedFrame(id, entry, ws, null, header,
                frame.subarray(2, frame.length - body.length), body, header.type, 'ws');
        });

        return {
            ws, frames,
            async read(index) {
                await expect.poll(() => frames.length, { timeout: 2000 }).toBeGreaterThan(index);
                const frame = frames[index];
                const { header, body } = app._decodeFrame(frame);
                const plaintext = await app._e2eDecrypt(remote, frame.subarray(2, frame.length - body.length), body);
                return { header, data: plaintext };
            },
            async send(fields, data) {
                const header = { ...fields, sid: id, kv: remote.currentKv, seq: remote.sendSeq, senderId: remote.senderId };
                const proto = app._Proto;
                const bytes = proto.Header.encode(proto.Header.create(header)).finish();
                const sealed = await app._e2eEncrypt(remote, bytes, data);
                peer.send(app._encodeFrame(header, sealed));
                await expect.poll(() => client.receive.lastSeen.get(remote.senderId), { timeout: 2000 }).toBe(header.seq);
                await entry._recvQueue;
            },
            async close() {
                if (ws.readyState === WebSocket.CLOSED) return;
                const closed = once(ws, 'close', { signal: AbortSignal.timeout(2000) });
                peer.close();
                await closed;
            },
        };
    };
}
