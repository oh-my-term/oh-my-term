import { describe, it, expect, beforeAll, afterEach, vi } from 'vitest';
import { readSource } from './helpers/source.js';

const protoGenSource = readSource('js/proto_gen.js');
const protoSource = readSource('js/proto.js');

// Build a minimal codec object that wraps the proto.js methods.
// proto.js defines class methods that reference `this._Proto`, `this.MAX_FRAME_SIZE`, etc.
// We create a plain object with those methods bound to it.
let codec;

beforeAll(() => {
  // Step 1: Load proto_gen.js — it defines `protobuf` global and `$root`
  // proto_gen.js uses `n.util.global.protobuf = n` which sets globalThis.protobuf
  // and at the end does `var $root = protobuf.roots["default"]`
  // We need to expose $root globally after running the script.
  globalThis.window = globalThis;  // proto_gen's runtime checks for window
  const protoGenFn = new Function(protoGenSource);
  protoGenFn();
  // `protobuf` global is set by the minified runtime via n.util.global.protobuf = n.
  // `$root` is declared with `var` inside the Function scope so it doesn't leak —
  // expose it explicitly from protobuf.roots["default"].
  globalThis.$root = globalThis.protobuf.roots['default'];

  // Step 2: Build the codec object using proto.js method bodies.
  // proto.js contains bare class method/getter definitions (same syntax used inside `class TerminalApp {}`).
  // We wrap them in a class, instantiate it, and use that as the codec.
  const codecSource = `
    class ProtoCodec {
      ${protoSource}
    }
    return new ProtoCodec();
  `;
  const codecFn = new Function(codecSource);
  codec = codecFn();
  globalThis.WebSocket = globalThis.WebSocket || { OPEN: 1 };
});

describe('Proto codec', () => {
  afterEach(() => {
    vi.restoreAllMocks();
    if (codec) codec._e2e = {};
  });

  it('proto_gen_loaded', () => {
    // Sanity check: $root and required types are accessible via the codec
    const P = codec._Proto;
    expect(P).toBeDefined();
    expect(P.Header).toBeDefined();
    expect(P.MsgType).toBeDefined();
  });

  it('header_encode_decode_roundtrip', () => {
    const P = codec._Proto;
    const header = {
      sid: 'session-abc',
      type: P.MsgType.TYPE_OUTPUT,
      status: 'ok',
      name: 'test-device',
    };
    const frame = codec._encodeFrame(header, new Uint8Array(0));
    const decoded = codec._decodeFrame(frame);

    expect(decoded.header.sid).toBe('session-abc');
    expect(decoded.header.type).toBe(P.MsgType.TYPE_OUTPUT);
    expect(decoded.header.name).toBe('test-device');
    expect(decoded.body.length).toBe(0);
  });

  it('status_body_roundtrip', () => {
    const P = codec._Proto;
    const statusBody = P.StatusBody.create({ status: 'exited', exitCode: 42 });
    const encoded = P.StatusBody.encode(statusBody).finish();
    const decoded = P.StatusBody.decode(encoded);

    expect(decoded.status).toBe('exited');
    expect(decoded.exitCode).toBe(42);
  });

  // Batch 3b (#210 §5.1): the downlink bookkeeping record rides in the
  // encrypted HeartbeatBody. The browser must decode the aux record (3b
  // mode) and absorb a legacy aux-less heartbeat unchanged.
  it('heartbeat_downlink_aux_decode', () => {
    const P = codec._Proto;
    const body = P.HeartbeatBody.create({
      seq: 9,
      sentAtMs: '1700000000000',
      downlinkAux: P.DownlinkAuxRecord.create({ viewer: 7, skippedSeqs: [12, 13] }),
    });
    const encoded = P.HeartbeatBody.encode(body).finish();
    const decoded = P.HeartbeatBody.decode(encoded);
    expect(decoded.seq.toString()).toBe('9');
    expect(decoded.downlinkAux).toBeDefined();
    expect(decoded.downlinkAux.viewer).toBe(7);
    expect(Array.from(decoded.downlinkAux.skippedSeqs)).toEqual([12, 13]);

    const legacy = P.HeartbeatBody.create({ seq: 1, sentAtMs: '5' });
    const legacyDecoded = P.HeartbeatBody.decode(P.HeartbeatBody.encode(legacy).finish());
    expect(legacyDecoded.downlinkAux ?? null).toBeNull();
  });

  it('observer channel message types and bodies round-trip', () => {
    const P = codec._Proto;
    expect(P.MsgType.TYPE_OBSERVER_HELLO).toBeDefined();
    expect(P.MsgType.TYPE_OBSERVER_HELLO_ACK).toBeDefined();
    expect(P.MsgType.TYPE_OBSERVER_ACK).toBeDefined();
    expect(P.MsgType.TYPE_OBSERVER_REPLAY_DONE).toBeDefined();

    const hello = P.ObserverHelloBody.create({
      channelId: 'chan-1',
      resumeToken: new Uint8Array([1, 2, 3]),
      lastAckedSeq: 41,
      sessionEpochHint: 7,
    });
    const helloDecoded = P.ObserverHelloBody.decode(P.ObserverHelloBody.encode(hello).finish());
    expect(helloDecoded.channelId).toBe('chan-1');
    expect(Array.from(helloDecoded.resumeToken)).toEqual([1, 2, 3]);
    expect(Number(helloDecoded.lastAckedSeq)).toBe(41);
    expect(Number(helloDecoded.sessionEpochHint)).toBe(7);

    const ack = P.ObserverHelloAckBody.create({
      channelId: 'chan-1',
      resumeToken: new Uint8Array([9, 8, 7]),
      connectionEpoch: 3,
      result: P.ObserverResumeResult.OBSERVER_RESUME_RESULT_REPLAY,
      replayFromSeq: 42,
      replayToSeq: 45,
    });
    const ackDecoded = P.ObserverHelloAckBody.decode(P.ObserverHelloAckBody.encode(ack).finish());
    expect(ackDecoded.channelId).toBe('chan-1');
    expect(Array.from(ackDecoded.resumeToken)).toEqual([9, 8, 7]);
    expect(Number(ackDecoded.connectionEpoch)).toBe(3);
    expect(ackDecoded.result).toBe(P.ObserverResumeResult.OBSERVER_RESUME_RESULT_REPLAY);
    expect(Number(ackDecoded.replayFromSeq)).toBe(42);
    expect(Number(ackDecoded.replayToSeq)).toBe(45);
  });

  it('frame_encode_decode_roundtrip', () => {
    const P = codec._Proto;
    const body = new TextEncoder().encode('terminal output data');
    const header = {
      sid: 'sess-123',
      type: P.MsgType.TYPE_OUTPUT,
    };
    const frame = codec._encodeFrame(header, body);

    // Verify frame structure: [hdr_len: 2B][header bytes][body bytes]
    const hdrLen = (frame[0] << 8) | frame[1];
    expect(hdrLen).toBeGreaterThan(0);
    expect(frame.length).toBe(2 + hdrLen + body.length);

    const decoded = codec._decodeFrame(frame);
    expect(decoded.header.sid).toBe('sess-123');
    expect(decoded.header.type).toBe(P.MsgType.TYPE_OUTPUT);
    expect(decoded.body).toEqual(body);
  });

  it('empty_body_frame', () => {
    const P = codec._Proto;
    const header = { sid: 'ctrl', type: P.MsgType.TYPE_KILL };
    const frame = codec._encodeFrame(header, new Uint8Array(0));
    const decoded = codec._decodeFrame(frame);

    expect(decoded.header.sid).toBe('ctrl');
    expect(decoded.header.type).toBe(P.MsgType.TYPE_KILL);
    expect(decoded.body.length).toBe(0);
  });

  it('refuses resize frames before the e2e session key is ready', () => {
    const ws = { readyState: WebSocket.OPEN, send: vi.fn() };
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});
    codec._e2e = {};

    const accepted = codec._sendResize('sid-no-key', 100, 30, ws);

    expect(accepted).toBe(false);
    expect(ws.send).not.toHaveBeenCalled();
    expect(warn).toHaveBeenCalledWith(
      expect.stringContaining('dropping outbound frame'),
      'sid-no-key',
    );
  });

  it('reports encrypted resize frames as accepted after the e2e session key is ready', () => {
    const P = codec._Proto;
    const ws = { readyState: WebSocket.OPEN, send: vi.fn() };
    const session = { currentKey: {}, currentKv: 7, senderId: 9 };
    codec._e2e = { 'sid-ready': session };
    const encrypted = vi.spyOn(codec, '_sendFrameEncrypted').mockImplementation(() => true);

    const accepted = codec._sendResize('sid-ready', 120, 40, ws);

    expect(accepted).toBe(true);
    expect(encrypted).toHaveBeenCalledTimes(1);
    const [, observedSession, headerFields, body] = encrypted.mock.calls[0];
    expect(observedSession).toBe(session);
    expect(headerFields.sid).toBe('sid-ready');
    expect(headerFields.type).toBe(P.MsgType.TYPE_RESIZE);
    expect(body.length).toBeGreaterThan(0);
  });

  it('projects resize sender id for omtc confirmation routing', () => {
    const P = codec._Proto;
    const body = P.ResizeBody.encode(P.ResizeBody.create({ cols: 120, rows: 40 })).finish();

    const omtcMessage = codec._decodeMessageBody(P.Header.create({
      sid: 'sid-ready',
      type: P.MsgType.TYPE_RESIZE,
      senderId: 0,
    }), body);
    const browserMessage = codec._decodeMessageBody(P.Header.create({
      sid: 'sid-ready',
      type: P.MsgType.TYPE_RESIZE,
      senderId: 73,
    }), body);

    expect(omtcMessage._sender_id).toBe(0);
    expect(browserMessage._sender_id).toBe(73);
  });

  it('writes monotonic sender seq into encrypted frame headers', async () => {
    const P = codec._Proto;
    const ws = { readyState: WebSocket.OPEN, send: vi.fn() };
    const session = { currentKey: {}, currentKv: 7, senderId: 9, sendSeq: 0 };
    codec._e2e = { 'sid-ready': session };
    const observed = [];
    const originalEncrypt = codec._e2eEncrypt;
    codec._e2eEncrypt = vi.fn(async (sessionArg, hdrBytes) => {
      const header = P.Header.decode(hdrBytes);
      observed.push({
        senderId: Number(header.senderId),
        seq: Number(header.seq),
        kv: Number(header.kv),
      });
      sessionArg.sendSeq += 1;
      return new Uint8Array([1, 2, 3]);
    });

    try {
      expect(codec._sendInput('sid-ready', 'a', ws)).toBe(true);
      expect(codec._sendInput('sid-ready', 'b', ws)).toBe(true);
      await session._sendQueue;

      expect(observed).toEqual([
        { senderId: 9, seq: 0, kv: 7 },
        { senderId: 9, seq: 1, kv: 7 },
      ]);
      expect(ws.send).toHaveBeenCalledTimes(2);
    } finally {
      if (originalEncrypt === undefined) delete codec._e2eEncrypt;
      else codec._e2eEncrypt = originalEncrypt;
    }
  });
});

// fixplan P2 (2026-11-07): _sendFrameEncrypted must settle on EVERY
// branch. The probe that found the bug: a channel-routed (P2P viaChannel)
// send made exactly ZERO onSettled calls — any caller arming a wait on
// the send outcome hung. Lock all six paths.
describe('Proto _sendFrameEncrypted settle matrix', () => {
  const P = () => codec._Proto;

  const makeSession = () => ({ sendSeq: 0, currentKv: 7, senderId: 9 });

  const setupCodec = ({ e2eReject } = {}) => {
    const originalEncrypt = codec._e2eEncrypt;
    codec._e2eEncrypt = e2eReject
      ? async () => { throw new Error('encrypt-failed'); }
      : async (_s, _h, body) => body;
    return () => {
      if (originalEncrypt === undefined) delete codec._e2eEncrypt;
      else codec._e2eEncrypt = originalEncrypt;
    };
  };

  const mkWs = (open = true) => ({
    readyState: open ? WebSocket.OPEN : 3,
    send: vi.fn(),
  });

  afterEach(() => {
    codec._p2p = undefined;
    vi.restoreAllMocks();
  });

  it('viaChannel=true settles true (the zero-settle P2P path)', async () => {
    const restore = setupCodec();
    try {
      const session = makeSession();
      const settled = [];
      codec._p2p = {
        routeOutbound: async () => true,
        wsRelayBlocked: () => false,
      };
      expect(codec._sendFrameEncrypted(mkWs(), session, { sid: 's', type: P().MsgType.TYPE_INPUT },
        new Uint8Array(0), (ok, why) => settled.push([ok, why]))).toBe(true);
      await session._sendQueue;
      expect(settled).toEqual([[true, undefined]]);
    } finally { restore(); }
  });

  it('relay-blocked input settles false (no fallback by policy)', async () => {
    const restore = setupCodec();
    try {
      const session = makeSession();
      const settled = [];
      const ws = mkWs();
      codec._p2p = {
        routeOutbound: async () => false,
        wsRelayBlocked: () => true,
      };
      codec._sendFrameEncrypted(ws, session, { sid: 's', type: P().MsgType.TYPE_INPUT },
        new Uint8Array(0), (ok, why) => settled.push([ok, why]));
      await session._sendQueue;
      expect(settled).toEqual([[false, 'relay-blocked']]);
      expect(ws.send).not.toHaveBeenCalled();
    } finally { restore(); }
  });

  it('an open ws settles true after ws.send', async () => {
    const restore = setupCodec();
    try {
      const session = makeSession();
      const settled = [];
      const ws = mkWs();
      codec._sendFrameEncrypted(ws, session, { sid: 's', type: P().MsgType.TYPE_INPUT },
        new Uint8Array(0), (ok, why) => settled.push([ok, why]));
      await session._sendQueue;
      expect(settled).toEqual([[true, undefined]]);
      expect(ws.send).toHaveBeenCalledTimes(1);
    } finally { restore(); }
  });

  it('a closed ws settles false with ws-closed', async () => {
    const restore = setupCodec();
    try {
      const session = makeSession();
      const settled = [];
      codec._sendFrameEncrypted(mkWs(false), session, { sid: 's', type: P().MsgType.TYPE_INPUT },
        new Uint8Array(0), (ok, why) => settled.push([ok, why]));
      await session._sendQueue;
      expect(settled).toEqual([[false, 'ws-closed']]);
    } finally { restore(); }
  });

  it('a P2P SIGNAL is exempt from the relay block (negotiation must flow)', async () => {
    const restore = setupCodec();
    try {
      const session = makeSession();
      const settled = [];
      const ws = mkWs();
      codec._p2p = {
        routeOutbound: async () => false,
        wsRelayBlocked: () => true,
      };
      codec._sendFrameEncrypted(ws, session, { sid: 's', type: P().MsgType.TYPE_P2P_SIGNAL },
        new Uint8Array(0), (ok, why) => settled.push([ok, why]));
      await session._sendQueue;
      expect(settled).toEqual([[true, undefined]]);
      expect(ws.send).toHaveBeenCalledTimes(1);
    } finally { restore(); }
  });

  it('an encrypt failure settles false through the queue catch', async () => {
    const restore = setupCodec({ e2eReject: true });
    try {
      const session = makeSession();
      const settled = [];
      codec._sendFrameEncrypted(mkWs(), session, { sid: 's', type: P().MsgType.TYPE_INPUT },
        new Uint8Array(0), (ok, why) => settled.push([ok, why]));
      await session._sendQueue.catch(() => {});
      expect(settled.length).toBe(1);
      expect(settled[0][0]).toBe(false);
      expect(settled[0][1]).toContain('encrypt-failed');
    } finally { restore(); }
  });
});
