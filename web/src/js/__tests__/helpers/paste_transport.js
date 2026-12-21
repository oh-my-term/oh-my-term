import { readFileSync } from 'node:fs';
import { runInNewContext } from 'node:vm';
import { expect, onTestFinished } from 'vitest';
import { replyJson } from './local_http.js';
import { sessionHttp } from './session_http.js';
import { listenWebSocket } from './websocket_peer.js';

const terminalBundle = readFileSync(new URL(import.meta.resolve('@xterm/xterm')), 'utf8');
const runtime = { setTimeout, clearTimeout, console, TextDecoder, TextEncoder, navigator };
runtime.window = runtime;
runInNewContext(terminalBundle, runtime);

export async function fileSession({ os = 'linux', version = '3.54.0', loadDevices = true, bracketed = false } = {}) {
    const device = { id: 'dev-1', client_os: os, client_version: version };
    const session = { id: 'sess-1', device_id: device.id, status: 'running' };
    const rig = await sessionHttp([], [session], { wire: true });
    rig.routes.set('GET /api/v1/devices', Array.from({ length: 2 }, () => response => replyJson(response, { devices: [device] })));
    await rig.app.fetchSessions();
    if (loadDevices) await rig.app._ensurePasteDevicesLoaded();
    rig.app.currentSessionId = session.id;
    const connect = await listenWebSocket();
    const term = new runtime.Terminal();
    onTestFinished(() => term.dispose());
    if (bracketed) await new Promise(resolve => term.write('\x1b[?2004h', resolve));
    const entry = { sessionId: session.id, term };
    const transport = await connect(rig.app, entry);
    return { ...rig, entry, transport, connect };
}

export async function readFileOp(app, transport, index, expected) {
    const { header, data } = await transport.read(index);
    expect(header.type).toBe(app.MsgType.TYPE_FILE_OP);
    const op = app._Proto.FileOpBody.decode(data);
    expect(op.op).toBe(expected);
    return { header, op };
}

export function replyFileOp(app, transport, reqId, fields) {
    const body = app._Proto.FileOpBody.encode(app._Proto.FileOpBody.create(fields)).finish();
    return transport.send({ type: app.MsgType.TYPE_FILE_OP, reqId }, body);
}

export async function readUpload(app, transport, index) {
    const { header, data } = await transport.read(index);
    expect(header.type).toBe(app.MsgType.TYPE_FILE_UPLOAD_CHUNK);
    return app._Proto.FileUploadChunkBody.decode(data);
}

export function replyUpload(app, transport, upload, error = '') {
    const type = app.MsgType.TYPE_FILE_UPLOAD_CHUNK_RESP;
    const proto = app._Proto.FileUploadChunkRespBody;
    const body = proto.encode(proto.create({
        transferId: upload.transferId, chunkIdx: upload.chunkIdx, error, done: upload.isFinal && !error,
    })).finish();
    return transport.send({ type }, body);
}
