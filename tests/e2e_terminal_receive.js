async () => {
    const sid = 'check-terminal-receive';
    const params = { name: 'AES-GCM', length: 256 };
    const P = app._Proto;
    const empty = new Uint8Array();
    const sockets = [];
    const entry = { frozenView: true, attachSnapshotRefreshCount: 2 };
    const row = { id: sid, status: 'running' };
    app.terminals[sid] = entry;
    app.sessions.push(row);

    function check(condition, message) {
        if (!condition) throw new Error(message);
    }

    async function openSocket() {
        const socket = new WebSocket('wss://' + location.host + '/receive');
        sockets.push(socket);
        socket.binaryType = 'arraybuffer';
        await new Promise((resolve, reject) => {
            socket.addEventListener('open', resolve, { once: true });
            socket.addEventListener('error', () => reject(new Error('测试 WebSocket 未能打开')), { once: true });
        });
        return socket;
    }

    async function installKey(ws, raw) {
        const transportKey = await crypto.subtle.generateKey(params, false, ['encrypt', 'decrypt']);
        entry.ws = ws;
        const session = { sessionId: sid, ownerWs: ws, transportKey, currentKey: null, senderId: 7, sendSeq: 0 };
        app._e2e[sid] = session;
        await deliverKey(ws, session, raw, 1);
        check(session.currentKey, '会话密钥未装入');
        return session;
    }

    async function deliverKey(ws, session, raw, kv) {
        const iv = crypto.getRandomValues(new Uint8Array(12));
        const cipher = new Uint8Array(await crypto.subtle.encrypt({ name: 'AES-GCM', iv }, session.transportKey, raw));
        const wrap = new Uint8Array(iv.length + cipher.length);
        wrap.set(iv);
        wrap.set(cipher, iv.length);
        const body = P.SessionKeyBody.encode({ kv, key: wrap }).finish();
        await receive(ws, app._encodeFrame({ sid, type: P.MsgType.TYPE_SESSION_KEY }, body));
    }

    async function frame(session, seq, type = P.MsgType.TYPE_HEARTBEAT) {
        const header = P.Header.encode({ sid, kv: session.currentKv, seq, type, senderId: 0 }).finish();
        const sealed = await app._e2eEncrypt({ senderId: 0, sendSeq: seq, currentKey: session.currentKey },
            header, empty);
        const bytes = new Uint8Array(2 + header.length + sealed.length);
        new DataView(bytes.buffer).setUint16(0, header.length);
        bytes.set(header, 2);
        bytes.set(sealed, 2 + header.length);
        return bytes;
    }

    let activeChannel;
    async function receive(socket, bytes, source = 'ws', afterQueued = null) {
        await new Promise((resolve, reject) => {
            socket.addEventListener('message', async event => {
                try {
                    const received = new Uint8Array(event.data);
                    const { header, body } = app._decodeFrame(received);
                    if (header.type === P.MsgType.TYPE_SESSION_KEY) {
                        await app._e2eHandleSessionKey(sid, header, body, socket);
                        resolve();
                        return;
                    }
                    const headerBytes = received.subarray(2, received.length - body.length);
                    const channelAlive = () => socket === activeChannel && socket.readyState === WebSocket.OPEN;
                    app._handleEncryptedFrame(sid, entry, source === 'ws' ? socket : entry.ws, null,
                        header, headerBytes, body, header.type, source, channelAlive);
                    await Promise.resolve();
                    afterQueued?.();
                    await entry._recvQueue;
                    resolve();
                } catch (error) {
                    reject(error);
                }
            }, { once: true });
            socket.send(bytes);
        });
    }

    const seq = () => app._e2e[sid].receive.lastSeen.get(0);
    try {
        const oldWs = await openSocket();
        const newWs = await openSocket();
        const anotherWs = await openSocket();
        const oldKey = crypto.getRandomValues(new Uint8Array(32));
        const session = await installKey(oldWs, oldKey);
        await receive(oldWs, await frame(session, 9));
        check(seq() === 9, '真实密文未提交序号');

        const damaged = await frame(session, 25);
        damaged[damaged.length - 1] ^= 1;
        await receive(oldWs, damaged);
        check(seq() === 9, '认证失败的帧推进了序号');

        const late = await frame(session, 10);
        await deliverKey(oldWs, session, oldKey, 1);
        check(session.currentKv === 1 && seq() === 9, '重复下发密钥清除了接收水位');
        await deliverKey(oldWs, session, oldKey, 2);
        check(session.currentKv === 2 && seq() === 9, '相同密钥的新版本清除了接收水位');

        entry.movedHops = 5;
        await receive(oldWs, late, 'ws', () => {
            entry.ws = newWs;
            session.ownerWs = newWs;
        });
        check(seq() === 9 && entry.movedHops === 5, '旧 WebSocket 的解密结果提交到了新连接');
        await receive(newWs, late);
        check(seq() === 10 && entry.movedHops === 0, '换连接后同密钥仍可接收下一帧');

        activeChannel = await openSocket();
        const copy = await frame(session, 11);
        await receive(activeChannel, copy, 'p2p');
        entry.movedHops = 5;
        await receive(newWs, copy);
        check(seq() === 11 && entry.movedHops === 5, '同密钥不同通道重复处理了同一帧');

        const lateChannel = await frame(session, 12);
        await receive(activeChannel, lateChannel, 'p2p', () => { activeChannel = anotherWs; });
        check(seq() === 11 && entry.movedHops === 5, '旧直连的解密结果提交到了新通道');
        await receive(activeChannel, lateChannel, 'p2p');
        check(seq() === 12, '新直连没收到旧通道尚未提交的帧');

        const staleCiphertext = await frame(session, 99);
        const rotatedKey = crypto.getRandomValues(new Uint8Array(32));
        await deliverKey(newWs, session, rotatedKey, 3);
        check(session.currentKv === 3 && seq() === undefined, '换用新密钥时沿用了旧水位');
        const rotatedFrame = await frame(session, 1);
        await receive(newWs, rotatedFrame);
        check(seq() === 1, '同一连接换新密钥后丢弃了低序号新帧');
        await receive(newWs, staleCiphertext);
        check(seq() === 1, '旧密钥的高序号推进了新密钥的接收状态');

        app._e2eCleanup(sid);
        const reused = await installKey(newWs, rotatedKey);
        entry.movedHops = 5;
        await receive(newWs, rotatedFrame);
        check(seq() === 1 && entry.movedHops === 5, '重新认证同一密钥时放过了旧帧');
        const reusedCiphertext = await frame(reused, 99);
        const fresh = await installKey(newWs, crypto.getRandomValues(new Uint8Array(32)));
        await receive(newWs, await frame(fresh, 1));
        check(seq() === 1, '重新认证换用新密钥后丢弃了低序号新帧');
        await receive(newWs, reusedCiphertext);
        check(seq() === 1, '旧密钥的高序号推进了新密钥的接收状态');

        const dl = app._p2pDownlinkTracker(sid, entry);
        let activeAfterFirst = false;
        await receive(newWs, await frame(fresh, 2), 'ws', () => {
            app._p2pDownlinkArm(sid, 0);
            app._p2pDownlinkActivate(sid);
            entry._recvQueue = entry._recvQueue.then(() => { activeAfterFirst = dl.active; });
            app._p2pDownlinkActivate(sid);
        });
        check(activeAfterFirst && dl.acked === 2, '直连收帧窗口启用时跳过了在途帧的提交');
        const staged = await frame(fresh, 4, P.MsgType.TYPE_FILES_CWD);
        await receive(newWs, staged);
        check(seq() === 2 && dl.hasPendingSeq(4), '乱序业务帧提前提交');
        entry.ws = anotherWs;
        fresh.ownerWs = anotherWs;
        await receive(anotherWs, staged);
        await receive(anotherWs, await frame(fresh, 3));
        await entry._recvQueue;
        check(seq() === 4 && dl.acked === 4, '新连接未替换失效的暂存帧');

        await receive(anotherWs, await frame(fresh, 6));
        check(seq() === 4 && dl.acked === 4 && dl.hasPendingSeq(6), '高序号心跳越过了尚未收到的业务帧');
        await receive(anotherWs, await frame(fresh, 5, P.MsgType.TYPE_FILES_CWD));
        check(seq() === 5 && dl.acked === 6, '补齐业务帧后未提交已经解密的心跳序号');
    } finally {
        app._p2pDownlinkDeactivate(sid);
        app._e2eCleanup(sid);
        app.sessions.splice(app.sessions.indexOf(row), 1);
        delete app.terminals[sid];
        for (const socket of sockets) socket.close();
    }
}
