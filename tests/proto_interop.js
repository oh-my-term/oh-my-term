#!/usr/bin/env node
'use strict';

const fs = require('fs');
const path = require('path');
const vm = require('vm');

// Load proto_gen.js in a sandbox that has protobufjs available
const protoGenPath = path.join(__dirname, '..', 'web', 'src', 'js', 'proto_gen.js');
const protoGenSrc = fs.readFileSync(protoGenPath, 'utf8');

// The proto_gen.js file bundles protobufjs/minimal runtime AND the generated closure.
// In browser, it runs in global scope. In Node, we evaluate it in a sandbox.
//
// Two key tricks needed for the vm sandbox:
// 1. Set sandbox.window = sandbox so that window.protobuf = n sets sandbox.protobuf,
//    making `protobuf` available as a bare name in the generated closure code.
// 2. Pass Uint8Array, Buffer, Array, TextEncoder, and TextDecoder from the host
//    Node context into the sandbox.
//    Without this, protobufjs's `instanceof Uint8Array` check fails because the sandbox
//    has its own Uint8Array class, and protobufjs 8 also expects the Encoding API.
const sandbox = {
    self: {}, console, setTimeout, Uint8Array, Buffer, Array, TextEncoder, TextDecoder,
};
vm.createContext(sandbox);
sandbox.window = sandbox;   // window.protobuf = sandbox.protobuf (bare name in context)
vm.runInContext(protoGenSrc, sandbox);

// After running proto_gen.js, $root should be available on the sandbox.
// The file ends with: var $root = protobuf.roots["default"];
const $root = sandbox.$root || (sandbox.protobuf && sandbox.protobuf.roots && sandbox.protobuf.roots["default"]);
if (!$root || !$root.omt || !$root.omt.v3) {
    console.error('ERROR: Could not find $root.omt.v3 after evaluating proto_gen.js');
    console.error('sandbox keys:', Object.keys(sandbox).filter(k => !['window','self','setTimeout','console'].includes(k)));
    if (sandbox.protobuf) {
        console.error('protobuf.roots:', Object.keys(sandbox.protobuf.roots || {}));
    }
    process.exit(1);
}

const P = $root.omt.v3;
// Repo split v2: the committed vectors live in the public crate's
// fixtures so omt-common's cargo test verifies the same bytes the JS
// side reads. Writes here (js_*.bin) regenerate committed fixtures.
const vectorDir = path.join(
    __dirname, '..', 'crates', 'omt-common', 'tests', 'fixtures',
    'proto_vectors');

function encodeFrame(headerObj, body) {
    const hdrMsg = P.Header.create(headerObj);
    const hdrBytes = P.Header.encode(hdrMsg).finish();
    const hdrLen = hdrBytes.length;
    const frame = new Uint8Array(2 + hdrLen + body.length);
    frame[0] = (hdrLen >> 8) & 0xFF;
    frame[1] = hdrLen & 0xFF;
    frame.set(hdrBytes, 2);
    frame.set(body, 2 + hdrLen);
    return frame;
}

function decodeFrame(data) {
    const buf = data instanceof Uint8Array ? data : new Uint8Array(data);
    if (buf.length < 2) throw new Error(`Frame too short: ${buf.length}`);
    const hdrLen = (buf[0] << 8) | buf[1];
    if (2 + hdrLen > buf.length) throw new Error(`Header overflow`);
    const hdrBytes = buf.subarray(2, 2 + hdrLen);
    const body = buf.subarray(2 + hdrLen);
    const header = P.Header.decode(hdrBytes);
    return { header, body };
}

function assert(cond, msg) {
    if (!cond) {
        console.error('ASSERTION FAILED:', msg);
        process.exit(1);
    }
}

// ── Decode Rust-encoded vectors ───────────────────────

function testDecodeRustVectors() {
    console.log('--- Decoding Rust vectors ---');

    // Vector 1: TYPE_OUTPUT
    const v1 = fs.readFileSync(path.join(vectorDir, 'rust_output.bin'));
    const { header: h1, body: b1 } = decodeFrame(new Uint8Array(v1));
    assert(h1.sid === 'session-abc', `sid: got ${h1.sid}`);
    assert(h1.type === P.MsgType.TYPE_OUTPUT, `type: got ${h1.type}`);
    assert(h1.kv === 1, `kv: got ${h1.kv}`);
    const seq1 = typeof h1.seq === 'object' ? h1.seq.toNumber() : h1.seq;
    assert(seq1 === 100, `seq: got ${seq1}`);
    assert(h1.senderId === 0, `senderId: got ${h1.senderId}`);
    assert(Buffer.from(b1).toString() === 'Hello from Rust!', `body: got ${Buffer.from(b1).toString()}`);
    console.log('  rust_output.bin: OK');

    // Vector 2: TYPE_CREATE
    const v2 = fs.readFileSync(path.join(vectorDir, 'rust_create.bin'));
    const { header: h2, body: b2 } = decodeFrame(new Uint8Array(v2));
    assert(h2.sid === 'session-xyz', `sid: got ${h2.sid}`);
    assert(h2.type === P.MsgType.TYPE_CREATE, `type: got ${h2.type}`);
    assert(h2.name === 'my-shell', `name: got ${h2.name}`);
    assert(h2.deviceId === 'dev-001', `deviceId: got ${h2.deviceId}`);
    const create = P.CreateBody.decode(b2);
    assert(create.cmd === '/bin/bash', `cmd: got ${create.cmd}`);
    assert(create.args === '-l', `args: got ${create.args}`);
    assert(create.cwd === '/home/user', `cwd: got ${create.cwd}`);
    assert(create.cols === 120, `cols: got ${create.cols}`);
    assert(create.rows === 40, `rows: got ${create.rows}`);
    // #211: the Rust-encoded creation nonce must decode byte-exact (32×0x77)
    assert(create.createNonce && create.createNonce.length === 32,
        `createNonce.length: got ${create.createNonce && create.createNonce.length}`);
    for (let i = 0; i < 32; i++) {
        assert(create.createNonce[i] === 0x77, `createNonce[${i}]: got ${create.createNonce[i]}`);
    }
    console.log('  rust_create.bin: OK');

    // Vector 3: TYPE_REFRESH
    const v3data = fs.readFileSync(path.join(vectorDir, 'rust_refresh.bin'));
    const { header: h3, body: b3 } = decodeFrame(new Uint8Array(v3data));
    assert(h3.sid === 'session-refresh', `sid: got ${h3.sid}`);
    assert(h3.type === P.MsgType.TYPE_REFRESH, `type: got ${h3.type}`);
    assert(h3.kv === 5, `kv: got ${h3.kv}`);
    const seq3 = typeof h3.seq === 'object' ? h3.seq.toNumber() : h3.seq;
    assert(seq3 === 999, `seq: got ${seq3}`);
    assert(h3.senderId === 42, `senderId: got ${h3.senderId}`);
    const refresh = P.RefreshBody.decode(b3);
    assert(refresh.maxBytes === 65536, `maxBytes: got ${refresh.maxBytes}`);
    console.log('  rust_refresh.bin: OK');

    // Vector 4: TYPE_CLAIM (new in phase 2b: MsgType=12 + req_id Header field)
    const v4 = fs.readFileSync(path.join(vectorDir, 'rust_claim.bin'));
    const { header: h4, body: b4 } = decodeFrame(new Uint8Array(v4));
    assert(h4.sid === 'session-claim', `sid: got ${h4.sid}`);
    assert(h4.type === P.MsgType.TYPE_CLAIM, `type: got ${h4.type} (expected TYPE_CLAIM=${P.MsgType.TYPE_CLAIM})`);
    assert(h4.kv === 7, `kv: got ${h4.kv}`);
    assert(h4.senderId === 99, `senderId: got ${h4.senderId}`);
    assert(h4.reqId === 'req-42', `reqId: got ${h4.reqId}`);
    const claim = P.ClaimBody.decode(b4);
    assert(claim.sessionIds.length === 3, `sessionIds.length: got ${claim.sessionIds.length}`);
    assert(claim.sessionIds[0] === 'sess-a' && claim.sessionIds[1] === 'sess-b' && claim.sessionIds[2] === 'sess-c',
        `sessionIds: got ${JSON.stringify(claim.sessionIds)}`);
    console.log('  rust_claim.bin: OK');
}

// ── Generate JS-encoded vectors ───────────────────────

function generateJsVectors() {
    console.log('--- Generating JS vectors ---');
    fs.mkdirSync(vectorDir, { recursive: true });

    const frame1 = encodeFrame({
        sid: 'session-abc',
        type: P.MsgType.TYPE_OUTPUT,
        kv: 1,
        seq: 100,
        senderId: 0,
        comp: P.CompAlgo.COMP_NONE,
    }, Buffer.from('Hello from JS!'));
    fs.writeFileSync(path.join(vectorDir, 'js_output.bin'), frame1);
    console.log('  js_output.bin: written');

    const createBody = P.CreateBody.encode(P.CreateBody.create({
        cmd: '/bin/bash',
        args: '-l',
        cwd: '/home/user',
        cols: 120,
        rows: 40,
        env: '{"TERM":"xterm-256color"}',
        // #211: 32×0x88 — the Rust decoder must see the nonce byte-exact
        createNonce: new Uint8Array(32).fill(0x88),
    })).finish();
    const frame2 = encodeFrame({
        sid: 'session-xyz',
        type: P.MsgType.TYPE_CREATE,
        name: 'my-shell',
        deviceId: 'dev-001',
    }, createBody);
    fs.writeFileSync(path.join(vectorDir, 'js_create.bin'), frame2);
    console.log('  js_create.bin: written');

    const refreshBody = P.RefreshBody.encode(P.RefreshBody.create({
        maxBytes: 65536,
    })).finish();
    const frame3 = encodeFrame({
        sid: 'session-refresh',
        type: P.MsgType.TYPE_REFRESH,
        kv: 5,
        seq: 999,
        senderId: 42,
    }, refreshBody);
    fs.writeFileSync(path.join(vectorDir, 'js_refresh.bin'), frame3);
    console.log('  js_refresh.bin: written');

    // Vector 4: TYPE_CLAIM with req_id + ClaimBody (phase 2b new surface)
    const claimBody = P.ClaimBody.encode(P.ClaimBody.create({
        sessionIds: ['sess-a', 'sess-b', 'sess-c'],
    })).finish();
    const frame4 = encodeFrame({
        sid: 'session-claim',
        type: P.MsgType.TYPE_CLAIM,
        kv: 7,
        seq: 1,
        senderId: 99,
        reqId: 'req-42',
    }, claimBody);
    fs.writeFileSync(path.join(vectorDir, 'js_claim.bin'), frame4);
    console.log('  js_claim.bin: written');
}

// ── Main ──────────────────────────────────────────────

try {
    testDecodeRustVectors();
    generateJsVectors();
    console.log('\nAll interop tests passed');
} catch (e) {
    console.error('FAILED:', e.message);
    console.error(e.stack);
    process.exit(1);
}
