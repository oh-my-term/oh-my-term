// ── v3 Binary Frame Codec ───────────────────────────────
// Wire format: [hdr_len: 2B u16BE][header: protobuf][body: bytes]
// $root is defined globally by proto_gen.js (separate script block).

// Proto type shortcuts (set after proto_gen.js is loaded).
get _Proto() {
    if (!this.__proto_cache) {
        if (typeof $root === 'undefined' || !$root.omt || !$root.omt.v3) {
            throw new Error('proto_gen.js not loaded — $root.omt.v3 missing');
        }
        this.__proto_cache = $root.omt.v3;
    }
    return this.__proto_cache;
}

/** Maximum frame size: 2 MB */
get MAX_FRAME_SIZE() { return 2 * 1024 * 1024; }

_wireSessionId(sessionId) {
    return this.terminals?.[sessionId]?.wireSessionId
        || this.sessions?.find(session => session.id === sessionId)?.wire_id || sessionId;
}

/**
 * Encode a v3 binary frame.
 * @param {Object} header — plain object matching Header fields
 * @param {Uint8Array} body — opaque body bytes (may be empty)
 * @returns {Uint8Array} — complete frame
 */
_encodeFrame(header, body) {
    const P = this._Proto;
    const hdrMsg = P.Header.create({ ...header, sid: this.terminals?.[header.sid]?.wireSessionId || header.sid });
    const hdrBytes = P.Header.encode(hdrMsg).finish();
    const hdrLen = hdrBytes.length;
    if (hdrLen > 65535) throw new Error(`Header too large: ${hdrLen} bytes`);
    const frame = new Uint8Array(2 + hdrLen + body.length);
    frame[0] = (hdrLen >> 8) & 0xFF;
    frame[1] = hdrLen & 0xFF;
    frame.set(hdrBytes, 2);
    frame.set(body, 2 + hdrLen);
    return frame;
}

/**
 * Decode a v3 binary frame.
 * @param {ArrayBuffer|Uint8Array} data — raw WS frame
 * @returns {{ header: Object, body: Uint8Array }}
 */
_decodeFrame(data) {
    const buf = data instanceof Uint8Array ? data : new Uint8Array(data);
    if (buf.length < 2) throw new Error(`Frame too short: ${buf.length} bytes`);
    const hdrLen = (buf[0] << 8) | buf[1];
    if (2 + hdrLen > buf.length) {
        throw new Error(`Header length ${hdrLen} exceeds frame size ${buf.length}`);
    }
    const hdrBytes = buf.subarray(2, 2 + hdrLen);
    const body = buf.subarray(2 + hdrLen);
    if (buf.length > this.MAX_FRAME_SIZE) {
        throw new Error(`Frame size ${buf.length} exceeds max ${this.MAX_FRAME_SIZE}`);
    }
    const P = this._Proto;
    const header = P.Header.decode(hdrBytes);
    return { header, body };
}

/**
 * MsgType enum values for convenience.
 */
get MsgType() {
    return this._Proto.MsgType;
}

/**
 * CompAlgo enum values for convenience.
 */
get CompAlgo() {
    return this._Proto.CompAlgo;
}

/**
 * Send a binary frame over the given WebSocket.
 * If an E2E session exists for the sid, encrypts the body.
 * Control messages (TYPE_AUTH, TYPE_REKEY, TYPE_SESSION_KEY) are sent plaintext.
 */
_sendFrame(ws, headerFields, body, onSettled) {
    const wsOk = !!ws && ws.readyState === WebSocket.OPEN;
    if (!wsOk) {
        // Relay socket down. While the direct channel is ACTIVE it stays the
        // session's data plane — encrypted data frames still go out through
        // routeOutbound below (the fallback `ws.send` is guarded). Control
        // frames are WS-only (they terminate at omts) and die with the
        // socket; a dead socket must not report "sent".
        const P0 = this._Proto;
        const t0 = headerFields.type;
        const wsOnly = t0 === P0.MsgType.TYPE_AUTH ||
                       t0 === P0.MsgType.TYPE_REKEY ||
                       t0 === P0.MsgType.TYPE_SESSION_KEY ||
                       t0 === P0.MsgType.TYPE_OBSERVER_HELLO ||
                       t0 === P0.MsgType.TYPE_OBSERVER_HELLO_ACK ||
                       t0 === P0.MsgType.TYPE_OBSERVER_ACK ||
                       t0 === P0.MsgType.TYPE_OBSERVER_REPLAY_DONE ||
                       t0 === P0.MsgType.TYPE_P2P_ACK ||
                       t0 === P0.MsgType.TYPE_P2P_GRANT;
        if (wsOnly || !this._p2p?.isActive?.(headerFields.sid)) return false;
    }
    body = body || new Uint8Array(0);

    const sid = headerFields.sid;
    const session = this._e2e?.[sid];
    const P = this._Proto;
    const t = headerFields.type;
    // AUTH / REKEY / SESSION_KEY run before the session key exists.
    // (The legacy plaintext type 32 bootstrap attestation was removed in
    // issue #178 / R7 — no message type bypasses the E2E encryption gate
    // any more.)
    // Observer control frames terminate at omts and remain server-visible.
    const isControl = t === P.MsgType.TYPE_AUTH ||
                      t === P.MsgType.TYPE_REKEY ||
                      t === P.MsgType.TYPE_SESSION_KEY ||
                      t === P.MsgType.TYPE_OBSERVER_HELLO ||
                      t === P.MsgType.TYPE_OBSERVER_HELLO_ACK ||
                      t === P.MsgType.TYPE_OBSERVER_ACK ||
                      t === P.MsgType.TYPE_OBSERVER_REPLAY_DONE ||
                      // P2P data plane (#208 §4): ACK watermarks and grant
                      // re-queries are Class B header-only plaintext frames
                      // addressed to omts. TYPE_P2P_SIGNAL is deliberately
                      // NOT here — it is an encrypted data-plane frame.
                      t === P.MsgType.TYPE_P2P_ACK ||
                      t === P.MsgType.TYPE_P2P_GRANT;

    if (session?.currentKey && !isControl) {
        return this._sendFrameEncrypted(ws, session, headerFields, body, onSettled) !== false;
    } else if (isControl) {
        // Control messages (auth, rekey, session_key) always sent plaintext
        ws.send(this._encodeFrame(headerFields, body));
        return true;
    } else {
        // No encryption key for data message — refuse to send plaintext
        console.warn('E2E: dropping outbound frame — no encryption key for session', sid);
        return false;
    }
}

/**
 * Encrypt and send a frame. Uses a per-session promise queue to
 * guarantee nonce ordering despite async Web Crypto.
 */
// onSettled (gitea#8 M4, codex P2-1): the per-session send queue is
// async — a synchronous `return true` only means ENQUEUED. Callers that
// arm wait flags on a send (the V2-unanswered legacy fallback) get the
// real outcome here; the callback must be exception-proof and is fired
// exactly once (true = handed to the transport, false = dropped).
_sendFrameEncrypted(ws, session, headerFields, body, onSettled) {
    const settle = (ok, why) => {
        if (typeof onSettled !== 'function') return;
        try { onSettled(ok, why); } catch (e) { /* never break the queue */ }
    };
    const op = async () => {
        const P = this._Proto;
        if (typeof session.sendSeq !== 'number') session.sendSeq = 0;
        const headerForFrame = {
            ...headerFields,
            kv: session.currentKv,
            senderId: session.senderId,
            seq: session.sendSeq,
        };
        const wireId = this.terminals?.[headerForFrame.sid]?.wireSessionId || headerForFrame.sid;
        const hdrMsg = P.Header.create({ ...headerForFrame, sid: wireId });
        const hdrBytes = P.Header.encode(hdrMsg).finish();
        const sealed = await this._e2eEncrypt(session, hdrBytes, body);
        const hdrLen = hdrBytes.length;
        const frame = new Uint8Array(2 + hdrLen + sealed.length);
        frame[0] = (hdrLen >> 8) & 0xFF;
        frame[1] = hdrLen & 0xFF;
        frame.set(hdrBytes, 2);
        frame.set(sealed, 2 + hdrLen);
        // #208 §5.1: while the P2P channel is active, kv>0 frames go to the
        // channel ONLY (omts does not filter this direction, so a relay copy
        // would double-deliver). The await inside this per-session _sendQueue
        // op IS the switch barrier — no in-flight encrypt can send on a
        // stale path. routeOutbound parks the frame in the unacked buffer
        // and returns false on fallback, in which case the WS copy goes out.
        let viaChannel = false;
        if (this._p2p) {
            try {
                viaChannel = await this._p2p.routeOutbound(headerForFrame.sid, frame, headerForFrame.seq);
            } catch (e) {
                console.warn('p2p: routing error, sending via WS:', e);
            }
        }
        // Relay allowlist §5: a policy-blocked viewer has no fallback — its
        // input frames are dropped until the direct channel re-establishes
        // (the next grant round re-negotiates automatically). The P2P
        // SIGNAL is exempt: it is the negotiation itself (E2E-encrypted,
        // omts-routed by design), and dropping it would mean a
        // relay-blocked viewer can never re-establish the direct channel at
        // all — the policy forbids relaying DATA, not negotiating.
        const isP2pSignal = headerFields.type === P.MsgType.TYPE_P2P_SIGNAL;
        // settle on EVERY branch (fixplan P2 probe: a channel-routed send
        // never settled at all — exactly zero onSettled calls on the P2P
        // path — so any caller arming a wait on the send outcome hung).
        if (viaChannel) {
            settle(true);
        } else if (!isP2pSignal && this._p2p
            && this._p2p.wsRelayBlocked(headerForFrame.sid)) {
            console.warn('p2p: relay fallback blocked by policy — input frame dropped');
            // The seq is spent; keep a copy in the unacked tail so the
            // next channel's Open replay can deliver it — otherwise the
            // seq becomes a permanent hole on omtc's gate and the ACK
            // stalls behind it (issue #15 verify5 #4).
            try {
                this._p2p.retainBlocked(headerForFrame.sid, frame, headerForFrame.seq);
            } catch (e) { /* retention is best-effort */ }
            settle(false, 'relay-blocked');
        } else if (ws && ws.readyState === WebSocket.OPEN) {
            ws.send(frame);
            // A send-timeout fallback kept this seq in the unacked tail for
            // the WS retry; the handoff just happened, so drop it there or
            // the next routeOutbound replays the same seq (double send).
            this._p2p?.confirmWsSent?.(headerForFrame.sid, headerForFrame.seq);
            settle(true);
            const entry = this.terminals?.[headerForFrame.sid];
            if (headerFields.type === P.MsgType.TYPE_INPUT && entry?.ws === ws) {
                entry._relayPathProbe?.checkAfterInput();
            }
        } else {
            settle(false, 'ws-closed');
        }
    };
    session._sendQueue = (session._sendQueue || Promise.resolve())
        .then(op)
        .catch(e => {
            console.warn('E2E send error:', e);
            settle(false, String(e?.message || e));
        });
    return true;
}

/**
 * Send an input message (keyboard data) to a session.
 * @param {string} sessionId
 * @param {string} data — keyboard input string
 * @param {WebSocket} [ws] — optional, defaults to this.ws
 */
_sendInput(sessionId, data, ws, onSettled) {
    const agentBg = this._agentBackgroundSendSid === sessionId;
    if (this._splitView && !agentBg && (this.currentSessionId !== sessionId
        || this._splitView.panes.get(sessionId)?.minimized !== false
        || !this._splitMayOpen(sessionId) || this.terminals[sessionId]?.splitFrozen)) return false;
    return this._sendTerminalInputFrame(sessionId, data, ws || this.ws, onSettled);
}

// Low-level input framing. Callers supply their own target and input policy.
_sendTerminalInputFrame(sessionId, data, ws, onSettled) {
    return this._sendFrame(ws, {
        sid: sessionId,
        type: this.MsgType.TYPE_INPUT
    }, new TextEncoder().encode(data), onSettled);
}

/**
 * Send a resize message for a session.
 * @param {string} sessionId
 * @param {number} cols
 * @param {number} rows
 * @param {WebSocket} [ws] — optional, defaults to this.ws
 */
_sendResize(sessionId, cols, rows, ws) {
    if (this._splitView && !this._splitCanResize(sessionId, cols, rows)) return false;
    ws = ws || this.ws;
    const P = this._Proto;
    const body = P.ResizeBody.encode(P.ResizeBody.create({ cols, rows })).finish();
    return this._sendFrame(ws, {
        sid: sessionId,
        type: this.MsgType.TYPE_RESIZE
    }, body);
}

/**
 * Send a TYPE_CREATE message for a starting session.
 * MUST only be called after the E2E session key is established (_sendFrame
 * refuses plaintext for this type, and compliant clients reject kv=0 per
 * spec §6.1 Class A).
 * @param {string} sessionId
 * @param {{cmd:string,args?:string,cwd?:string,env?:string,cols?:number,rows?:number,name?:string,nonce?:Uint8Array}} opts
 *   nonce (#211): agent creation proof — registered by the device against the
 *   PTY instance and echoed on TYPE_CREATE_ACK. Omitted for human creates.
 * @param {WebSocket} [ws] — optional, defaults to this.ws
 * @returns {boolean} false when the frame was NOT even enqueued (socket
 *   already closed / no usable path, or the E2E key is missing); true when
 *   it entered the per-session encrypted send queue. The queue's later
 *   settle is intentionally not exposed here — a create confirmation is
 *   consumed at enqueue time so two windows can never both spend it.
 */
_sendCreate(sessionId, opts, ws) {
    ws = ws || this.ws;
    const P = this._Proto;
    const body = P.CreateBody.encode(P.CreateBody.create({
        cmd:  opts.cmd  || '',
        args: opts.args || '',
        cwd:  opts.cwd  || '',
        env:  opts.env  || '',
        cols: opts.cols | 0,
        rows: opts.rows | 0,
        // #211: absent/empty stays byte-identical with the legacy layout
        // (proto3 omits empty bytes).
        ...(opts.nonce && opts.nonce.length ? { createNonce: opts.nonce } : {}),
    })).finish();
    return this._sendFrame(ws, {
        sid:  sessionId,
        type: this.MsgType.TYPE_CREATE,
        name: opts.name || '',
    }, body);
}

/**
 * Send a refresh message for a session.
 * @param {string} sessionId
 * @param {number} maxBytes
 * @param {WebSocket} [ws] — optional
 */
_sendRefresh(sessionId, maxBytes, ws, onSettled) {
    ws = ws || this.ws;
    const P = this._Proto;
    const body = P.RefreshBody.encode(P.RefreshBody.create({ maxBytes })).finish();
    return this._sendFrame(ws, {
        sid: sessionId,
        type: this.MsgType.TYPE_REFRESH
    }, body, onSettled);
}

/**
 * Send a snapshot-V2-negotiating refresh (gitea#8 wire-spec §2): the V2
 * sub-message declares THIS viewer can decode TYPE_SNAPSHOT_V2 and binds
 * the request identity. A legacy holder ignores the unknown field and
 * answers the legacy snapshot; a V2 holder answers with a
 * TYPE_SNAPSHOT_V2 transaction whose first valid BEGIN confirms BOTH
 * sides' capability. Nothing here decides delivery — the arbiter does.
 *
 * @param {string} sessionId
 * @param {number} maxBytes
 * @param {Uint8Array} viewerId — 32-byte SHA-256 of the authenticated viewer Ed25519 pubkey
 * @param {Uint8Array} viewerConnGen — 16-byte random generation, bound to this connection's auth
 * @param {Uint8Array} reqId — 16-byte random request id (idempotent within the identity generation)
 * @param {WebSocket} [ws] — optional
 * @returns {boolean} — false when the identity material is malformed (the
 *   request is NOT silently downgraded to legacy in that case — the caller
 *   decides whether to fall back).
 */
_sendSnapshotRequestV2(sessionId, maxBytes, viewerId, viewerConnGen, reqId, ws, onSettled) {
    ws = ws || this.ws;
    const P = this._Proto;
    if (!(viewerId instanceof Uint8Array) || viewerId.length !== 32
        || !(viewerConnGen instanceof Uint8Array) || viewerConnGen.length !== 16
        || !(reqId instanceof Uint8Array) || reqId.length !== 16) {
        return false;
    }
    const body = P.RefreshBody.encode(P.RefreshBody.create({
        maxBytes,
        snapshotV2: P.SnapshotRequestV2.create({
            version: 2,
            viewerId,
            viewerConnGen,
            reqId,
        }),
    })).finish();
    return this._sendFrame(ws, {
        sid: sessionId,
        type: this.MsgType.TYPE_REFRESH
    }, body, onSettled);
}

/**
 * Chunked file upload: send one chunk of an upload to omtc.
 * Body is binary FileUploadChunkBody. Frame is a real protobuf MsgType
 * (TYPE_FILE_UPLOAD_CHUNK), not a TerminalMessage round-trip.
 * @param {string} sessionId
 * @param {string} transferId — UUID/random id correlating chunk → ack
 * @param {number} chunkIdx — 0-based index
 * @param {boolean} isFinal — true iff this is the last chunk
 * @param {number} totalSize — total file size in bytes (sender-declared)
 * @param {string} name — basename (only meaningful on first chunk)
 * @param {string} path — destination directory (only meaningful on first chunk)
 * @param {Uint8Array} dataBytes — raw chunk payload
 */
_sendUploadChunk(sessionId, transferId, chunkIdx, isFinal, totalSize, name, path, dataBytes, ws, writeInPlace = false) {
    const P = this._Proto;
    const body = P.FileUploadChunkBody.encode(P.FileUploadChunkBody.create({
        transferId,
        chunkIdx,
        isFinal,
        totalSize,
        name: name || '',
        path: path || '',
        data: dataBytes,
        writeInPlace,
    })).finish();
    return this._sendFrame(ws || this.ws, {
        sid: sessionId,
        type: P.MsgType.TYPE_FILE_UPLOAD_CHUNK,
        reqId: transferId,
    }, body);
}

/**
 * Chunked file download: ask omtc to start streaming chunks for `path`.
 * Reply arrives as TYPE_FILE_DOWNLOAD_START_RESP, then a stream of
 * TYPE_FILE_DOWNLOAD_CHUNK frames.
 * @param {string} sessionId
 * @param {string} transferId
 * @param {string} path
 */
_sendDownloadStart(sessionId, transferId, path, ws, opts = {}) {
    const P = this._Proto;
    const payload = {
        transferId,
        path,
    };
    const offset = Number(opts.offset || 0);
    const expectedSize = Number(opts.expectedSize || 0);
    const windowBytes = Number(opts.windowBytes || 0);
    if (offset > 0) payload.offset = offset;
    if (expectedSize > 0) payload.expectedSize = expectedSize;
    if (windowBytes > 0) payload.windowBytes = windowBytes;
    const body = P.FileDownloadStartBody.encode(P.FileDownloadStartBody.create(payload)).finish();
    this._sendFrame(ws || this.ws, {
        sid: sessionId,
        type: P.MsgType.TYPE_FILE_DOWNLOAD_START,
        reqId: transferId,
    }, body);
}

/**
 * Advance the receiver's sliding-window watermark for an active download.
 * Rides TYPE_FILE_TRANSFER_CANCEL with ackedBytes > 0 so it traverses older
 * omts relays untouched; callers MUST only invoke when omtc advertised
 * windowBytes > 0 in FileDownloadStartRespBody.
 */
_sendDownloadAck(sessionId, transferId, ackedBytes, ws) {
    const P = this._Proto;
    const ack = Number(ackedBytes || 0);
    if (!(ack > 0)) return;
    const body = P.FileTransferCancelBody.encode(P.FileTransferCancelBody.create({
        transferId,
        reason: '',
        ackedBytes: ack,
    })).finish();
    this._sendFrame(ws || this.ws, {
        sid: sessionId,
        type: P.MsgType.TYPE_FILE_TRANSFER_CANCEL,
        reqId: transferId,
    }, body);
}

/**
 * Cancel an in-flight chunked upload or download.
 * @param {string} sessionId
 * @param {string} transferId
 * @param {string} [reason] — short human-readable string for omtc-side logs
 */
_sendTransferCancel(sessionId, transferId, reason, ws) {
    const P = this._Proto;
    const body = P.FileTransferCancelBody.encode(P.FileTransferCancelBody.create({
        transferId,
        reason: reason || '',
    })).finish();
    this._sendFrame(ws || this.ws, {
        sid: sessionId,
        type: P.MsgType.TYPE_FILE_TRANSFER_CANCEL,
        reqId: transferId,
    }, body);
}

/**
 * Decode a binary frame into a legacy-compatible message object.
 * This maps the protobuf frame back to the {type, session_id, data, ...}
 * format that the existing onmessage handlers expect.
 * @param {ArrayBuffer} arrayBuf — raw WS binary message
 * @returns {Object} message object with type, session_id, data, etc.
 */
_decodeMessage(arrayBuf) {
    const { header, body } = this._decodeFrame(arrayBuf);
    const P = this._Proto;
    const typeNum = header.type;

    // Map MsgType enum to string name
    const typeMap = {
        [P.MsgType.TYPE_OUTPUT]: 'output',
        [P.MsgType.TYPE_INPUT]: 'input',
        [P.MsgType.TYPE_STATUS]: 'status',
        [P.MsgType.TYPE_CREATE]: 'create',
        [P.MsgType.TYPE_RESIZE]: 'resize',
        [P.MsgType.TYPE_REFRESH]: 'refresh',
        [P.MsgType.TYPE_FILE_OP]: 'file_op',
        [P.MsgType.TYPE_SNAPSHOT]: 'snapshot',
        [P.MsgType.TYPE_CLAIM]: 'claim',
        [P.MsgType.TYPE_RECONCILE]: 'reconcile',
        [P.MsgType.TYPE_HANDOFF]: 'handoff',
        [P.MsgType.TYPE_TAKEOVER_COMPLETE]: 'takeover_complete',
        [P.MsgType.TYPE_CLIENT_DISCONNECTED]: 'client_disconnected',
        [P.MsgType.TYPE_DEVICE_RECONNECTED]: 'device_reconnected',
        [P.MsgType.TYPE_SNAPSHOT_BEGIN]: 'snapshot_begin',
        [P.MsgType.TYPE_FILES_CWD]: 'files_cwd',
        [P.MsgType.TYPE_KILL]: 'kill',
        [P.MsgType.TYPE_ERROR]: 'error',
        [P.MsgType.TYPE_TOFU_CHALLENGE]: 'tofu_challenge',
        [P.MsgType.TYPE_TOFU_CODE]: 'tofu_code',
        [P.MsgType.TYPE_OBSERVER_HELLO]: 'observer_hello',
        [P.MsgType.TYPE_OBSERVER_HELLO_ACK]: 'observer_hello_ack',
        [P.MsgType.TYPE_OBSERVER_ACK]: 'observer_ack',
        [P.MsgType.TYPE_OBSERVER_REPLAY_DONE]: 'observer_replay_done',
        // Multi-node (#197 §4): routing coordinate frame — header-only,
        // carries the owning node id.
        [P.MsgType.TYPE_MOVED]: 'moved',
        // Chunked file transfer (sprint: file-transfer-chunking). Body is a
        // binary protobuf body (FileUploadChunkRespBody, FileDownloadChunkBody,
        // etc.) — not text. We expose raw bytes via msg._rawBody so the
        // chunked-transfer dispatcher in files.js can protobuf-decode without
        // a base64 round-trip. Do NOT add a TextDecoder default arm for these.
        [P.MsgType.TYPE_FILE_UPLOAD_CHUNK]: 'file_upload_chunk',
        [P.MsgType.TYPE_FILE_UPLOAD_CHUNK_RESP]: 'file_upload_chunk_resp',
        [P.MsgType.TYPE_FILE_DOWNLOAD_START]: 'file_download_start',
        [P.MsgType.TYPE_FILE_DOWNLOAD_START_RESP]: 'file_download_start_resp',
        [P.MsgType.TYPE_FILE_DOWNLOAD_CHUNK]: 'file_download_chunk',
        [P.MsgType.TYPE_FILE_TRANSFER_CANCEL]: 'file_transfer_cancel',
        // P2P data plane (#208 §4): negotiation blob + three Class B
        // header-only coordinate types.
        [P.MsgType.TYPE_P2P_SIGNAL]: 'p2p_signal',
        [P.MsgType.TYPE_P2P_ACK]: 'p2p_ack',
        [P.MsgType.TYPE_P2P_STATE]: 'p2p_state',
        [P.MsgType.TYPE_P2P_GRANT]: 'p2p_grant',
    };

    const msg = {
        type: typeMap[typeNum] || 'unknown',
        session_id: header.sid || '',
        status: header.status || '',
        exit_code: header.exitCode || 0,
        name: header.name || '',
        device_id: header.deviceId || '',
        _req_id: header.reqId || '',
        _sender_id: Number(header.senderId || 0),
        // Multi-node (#197 §4): owning node for `moved` frames.
        node_id: Number(header.nodeId || 0),
    };

    // Decode body based on type
    switch (typeNum) {
        case P.MsgType.TYPE_OUTPUT: {
            // Body is raw terminal bytes — store as raw Uint8Array in _rawBody
            // for direct xterm.js write (skip base64 encode/decode)
            msg._rawBody = body;
            msg.data = ''; // placeholder — onmessage handler should use _rawBody
            break;
        }
        case P.MsgType.TYPE_INPUT:
            msg.data = new TextDecoder().decode(body);
            break;
        case P.MsgType.TYPE_STATUS: {
            if (body.length > 0) {
                try {
                    const b = P.StatusBody.decode(body);
                    if (!msg.status) msg.status = b.status || '';
                    if (!msg.exit_code) msg.exit_code = b.exitCode || 0;
                } catch(e) {}
            }
            break;
        }
        case P.MsgType.TYPE_RESIZE: {
            if (body.length > 0) {
                try {
                    const b = P.ResizeBody.decode(body);
                    msg.cols = b.cols || 0;
                    msg.rows = b.rows || 0;
                    // Issue #8: the snapshot trailing confirmation carries
                    // the holder's terminal-mode end-state.
                    if (b.snapshotModes) msg.snapshotModes = b.snapshotModes;
                } catch(e) {}
            }
            break;
        }
        case P.MsgType.TYPE_FILE_OP: {
            if (body.length > 0) {
                try {
                    const b = P.FileOpBody.decode(body);
                    msg.type = b.op || 'file_op';
                    msg.env = b.encoding || '';
                    msg.cwd = b.path || '';
                    msg._rawData = b.data || new Uint8Array(0);
                    msg.data = new TextDecoder().decode(b.data || new Uint8Array(0));
                    if (b.error) msg.error = b.error;
                    if (b.error) msg.status = 'error';
                } catch(e) {}
            }
            break;
        }
        case P.MsgType.TYPE_FILES_CWD:
            msg.cwd = new TextDecoder().decode(body);
            break;
        case P.MsgType.TYPE_SNAPSHOT_BEGIN:
            msg.data = new TextDecoder().decode(body);
            break;
        case P.MsgType.TYPE_TOFU_CODE: {
            // §6.8 rev-2: omtc → browser 8-digit code reply. Body is binary
            // TofuCodeBody — decode into msg.tofuCode / msg.tofuTtlSec.
            try {
                const b = P.TofuCodeBody.decode(body);
                msg.tofuCode = b.code || '';
                msg.tofuTtlSec = b.ttlSec || 0;
            } catch(e) {}
            break;
        }
        case P.MsgType.TYPE_OBSERVER_HELLO:
        case P.MsgType.TYPE_OBSERVER_HELLO_ACK:
        case P.MsgType.TYPE_OBSERVER_ACK:
        case P.MsgType.TYPE_OBSERVER_REPLAY_DONE: {
            let s = '';
            for (let i = 0; i < body.length; i++) s += String.fromCharCode(body[i]);
            msg.data = btoa(s);
            break;
        }
        case P.MsgType.TYPE_FILE_UPLOAD_CHUNK:
        case P.MsgType.TYPE_FILE_UPLOAD_CHUNK_RESP:
        case P.MsgType.TYPE_FILE_DOWNLOAD_START:
        case P.MsgType.TYPE_FILE_DOWNLOAD_START_RESP:
        case P.MsgType.TYPE_FILE_DOWNLOAD_CHUNK:
        case P.MsgType.TYPE_FILE_TRANSFER_CANCEL:
            // Chunked file transfer: body is a binary protobuf body. Hand the
            // raw bytes to _handleChunkedTransferMessage via msg._rawBody —
            // do NOT TextDecoder it (would corrupt the payload).
            msg._rawBody = body;
            break;
        case P.MsgType.TYPE_P2P_SIGNAL:
            // P2P negotiation blob (#208): binary P2pSignalBody — decode the
            // attempt id and hand the blob through as raw bytes (the p2p
            // transport layer re-encodes it for the native shell).
            try {
                const b = P.P2pSignalBody.decode(body);
                msg.attempt = Number(b.attempt || 0);
                msg._rawBody = b.blob || new Uint8Array(0);
            } catch(e) { msg._rawBody = body; }
            break;
        case P.MsgType.TYPE_P2P_ACK:
            // Class B header-only: the acked watermark rode in header.seq.
            msg._ack_seq = Number(header.seq || 0);
            break;
        case P.MsgType.TYPE_P2P_STATE:
        case P.MsgType.TYPE_P2P_GRANT:
            // Class B header-only: viewer id in _sender_id (already mapped),
            // state/decision string in status (already mapped). STUN address
            // for grants rides in header.name (already mapped).
            break;
        default:
            // Control messages: body as UTF-8 string in data
            msg.data = new TextDecoder().decode(body);
            break;
    }

    return msg;
}

/**
 * Build a legacy-compatible message object from a pre-decoded header and plaintext body.
 * Used after E2E decryption (header already decoded, body already decrypted).
 */
_decodeMessageBody(header, body) {
    const P = this._Proto;
    const typeNum = header.type;
    const typeMap = {
        [P.MsgType.TYPE_OUTPUT]: 'output',
        [P.MsgType.TYPE_INPUT]: 'input',
        [P.MsgType.TYPE_STATUS]: 'status',
        [P.MsgType.TYPE_CREATE]: 'create',
        [P.MsgType.TYPE_RESIZE]: 'resize',
        [P.MsgType.TYPE_REFRESH]: 'refresh',
        [P.MsgType.TYPE_FILE_OP]: 'file_op',
        [P.MsgType.TYPE_SNAPSHOT]: 'snapshot',
        [P.MsgType.TYPE_CLAIM]: 'claim',
        [P.MsgType.TYPE_RECONCILE]: 'reconcile',
        [P.MsgType.TYPE_HANDOFF]: 'handoff',
        [P.MsgType.TYPE_TAKEOVER_COMPLETE]: 'takeover_complete',
        [P.MsgType.TYPE_CLIENT_DISCONNECTED]: 'client_disconnected',
        [P.MsgType.TYPE_DEVICE_RECONNECTED]: 'device_reconnected',
        [P.MsgType.TYPE_SNAPSHOT_BEGIN]: 'snapshot_begin',
        [P.MsgType.TYPE_FILES_CWD]: 'files_cwd',
        [P.MsgType.TYPE_KILL]: 'kill',
        [P.MsgType.TYPE_ERROR]: 'error',
        [P.MsgType.TYPE_TOFU_CHALLENGE]: 'tofu_challenge',
        [P.MsgType.TYPE_TOFU_CODE]: 'tofu_code',
        [P.MsgType.TYPE_OBSERVER_HELLO]: 'observer_hello',
        [P.MsgType.TYPE_OBSERVER_HELLO_ACK]: 'observer_hello_ack',
        [P.MsgType.TYPE_OBSERVER_ACK]: 'observer_ack',
        [P.MsgType.TYPE_OBSERVER_REPLAY_DONE]: 'observer_replay_done',
        // Multi-node (#197 §4): routing coordinate frame — header-only,
        // carries the owning node id.
        [P.MsgType.TYPE_MOVED]: 'moved',
        // Chunked file transfer (sprint: file-transfer-chunking). See
        // _decodeMessage above for rationale — these route via msg._rawBody.
        [P.MsgType.TYPE_FILE_UPLOAD_CHUNK]: 'file_upload_chunk',
        [P.MsgType.TYPE_FILE_UPLOAD_CHUNK_RESP]: 'file_upload_chunk_resp',
        [P.MsgType.TYPE_FILE_DOWNLOAD_START]: 'file_download_start',
        [P.MsgType.TYPE_FILE_DOWNLOAD_START_RESP]: 'file_download_start_resp',
        [P.MsgType.TYPE_FILE_DOWNLOAD_CHUNK]: 'file_download_chunk',
        [P.MsgType.TYPE_FILE_TRANSFER_CANCEL]: 'file_transfer_cancel',
        // P2P data plane (#208 §4): see _decodeMessage for rationale.
        [P.MsgType.TYPE_P2P_SIGNAL]: 'p2p_signal',
        [P.MsgType.TYPE_P2P_ACK]: 'p2p_ack',
        [P.MsgType.TYPE_P2P_STATE]: 'p2p_state',
        [P.MsgType.TYPE_P2P_GRANT]: 'p2p_grant',
        // #211: create receipt — Class A ONLY. Deliberately absent from the
        // plaintext _decodeMessage map: an unencrypted copy (forged or
        // relay-injected) decodes to 'unknown' and is dropped, so only an
        // AEAD-authenticated device can influence the ack matrix.
        [P.MsgType.TYPE_CREATE_ACK]: 'create_ack',
        // Snapshot V2 (gitea#8): same Class A ONLY rule — a V2 frame that
        // resets the terminal must arrive through the E2E-authenticated
        // path. The plaintext map above stays WITHOUT this entry so a
        // forged/unencrypted copy decodes 'unknown' and is dropped.
        [P.MsgType.TYPE_SNAPSHOT_V2]: 'snapshot_v2',
    };
    const msg = {
        type: typeMap[typeNum] || 'unknown',
        session_id: header.sid || '',
        status: header.status || '',
        exit_code: header.exitCode || 0,
        name: header.name || '',
        device_id: header.deviceId || '',
        _req_id: header.reqId || '',
        _sender_id: Number(header.senderId || 0),
        // Multi-node (#197 §4): owning node for `moved` frames.
        node_id: Number(header.nodeId || 0),
    };
    switch (typeNum) {
        case P.MsgType.TYPE_OUTPUT:
            msg._rawBody = body;
            msg.data = '';
            break;
        case P.MsgType.TYPE_INPUT:
            msg.data = new TextDecoder().decode(body);
            break;
        case P.MsgType.TYPE_STATUS:
            if (body.length > 0) {
                try {
                    const b = P.StatusBody.decode(body);
                    if (!msg.status) msg.status = b.status || '';
                    if (!msg.exit_code) msg.exit_code = b.exitCode || 0;
                } catch(e) {}
            }
            break;
        case P.MsgType.TYPE_RESIZE:
            if (body.length > 0) {
                try {
                    const b = P.ResizeBody.decode(body);
                    msg.cols = b.cols || 0;
                    msg.rows = b.rows || 0;
                    // Issue #8: the snapshot trailing confirmation carries
                    // the holder's terminal-mode end-state.
                    if (b.snapshotModes) msg.snapshotModes = b.snapshotModes;
                } catch(e) {}
            }
            break;
        case P.MsgType.TYPE_FILE_OP:
            if (body.length > 0) {
                try {
                    const b = P.FileOpBody.decode(body);
                    msg.type = b.op || 'file_op';
                    msg.env = b.encoding || '';
                    msg.cwd = b.path || '';
                    msg._rawData = b.data || new Uint8Array(0);
                    msg.data = new TextDecoder().decode(b.data || new Uint8Array(0));
                    if (b.error) msg.error = b.error;
                    if (b.error) msg.status = 'error';
                } catch(e) {}
            }
            break;
        case P.MsgType.TYPE_FILES_CWD:
            msg.cwd = new TextDecoder().decode(body);
            break;
        case P.MsgType.TYPE_SNAPSHOT_BEGIN:
            msg.data = new TextDecoder().decode(body);
            break;
        case P.MsgType.TYPE_CREATE_ACK: {
            // #211: the per-request create receipt. Decoded ONLY on this
            // E2E-decrypted path; _createAckNonce rides as raw bytes and is
            // compared constant-time in the agent layer.
            try {
                const b = P.CreateAckBody.decode(body);
                msg._createAckNonce = b.createNonce || new Uint8Array(0);
                msg._createSpawned = b.spawned === true;
            } catch(e) {
                msg._createAckNonce = new Uint8Array(0);
                msg._createSpawned = false;
            }
            break;
        }
        case P.MsgType.TYPE_TOFU_CODE: {
            try {
                const b = P.TofuCodeBody.decode(body);
                msg.tofuCode = b.code || '';
                msg.tofuTtlSec = b.ttlSec || 0;
            } catch(e) {}
            break;
        }
        case P.MsgType.TYPE_OBSERVER_HELLO:
        case P.MsgType.TYPE_OBSERVER_HELLO_ACK:
        case P.MsgType.TYPE_OBSERVER_ACK:
        case P.MsgType.TYPE_OBSERVER_REPLAY_DONE: {
            let s = '';
            for (let i = 0; i < body.length; i++) s += String.fromCharCode(body[i]);
            msg.data = btoa(s);
            break;
        }
        case P.MsgType.TYPE_FILE_UPLOAD_CHUNK:
        case P.MsgType.TYPE_FILE_UPLOAD_CHUNK_RESP:
        case P.MsgType.TYPE_FILE_DOWNLOAD_START:
        case P.MsgType.TYPE_FILE_DOWNLOAD_START_RESP:
        case P.MsgType.TYPE_FILE_DOWNLOAD_CHUNK:
        case P.MsgType.TYPE_FILE_TRANSFER_CANCEL:
            // Chunked file transfer: raw protobuf body bytes for the
            // dispatcher in files.js. See _decodeMessage for rationale.
            msg._rawBody = body;
            break;
        case P.MsgType.TYPE_P2P_SIGNAL:
            // #208 review B1: the ENCRYPTED omtc SIGNAL reply lands here
            // (after _e2eDecrypt), NOT in _decodeMessage — decode the
            // attempt correlation and hand the blob through as raw bytes so
            // terminal.js can feed handleSignalReply. Without this case the
            // reply fell into the TextDecoder default and negotiation
            // silently starved to its 15s timeout.
            try {
                const b = P.P2pSignalBody.decode(body);
                msg.attempt = Number(b.attempt || 0);
                msg._rawBody = b.blob || new Uint8Array(0);
            } catch (e) {
                msg._rawBody = body;
            }
            break;
        case P.MsgType.TYPE_SNAPSHOT_V2: {
            // Snapshot V2 transaction frame (gitea#8): binary
            // SnapshotFrameV2 — identity + one begin/chunk/end/abort
            // payload. Decode only; the receiver-side arbiter
            // (snapshot_v2_client.js) owns ALL validation and delivery.
            // A decode failure must kill the frame, not fall through to
            // the TextDecoder default (garbage in msg.data).
            try {
                msg._snapshotV2 = P.SnapshotFrameV2.decode(body);
                // The raw bytes ride along for the receiver's wire-level
                // duplicate-field scan — protobufjs MERGES repeated fields,
                // so the decoded message alone cannot prove single use of
                // each field (round-1 F11).
                msg._snapshotV2Raw = body;
            } catch (e) {
                msg._snapshotV2 = null;
                msg._snapshotV2DecodeError = String(e?.message || e);
            }
            break;
        }
        default:
            msg.data = new TextDecoder().decode(body);
            break;
    }
    return msg;
}
