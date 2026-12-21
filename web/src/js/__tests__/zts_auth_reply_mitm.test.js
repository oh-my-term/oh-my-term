// Paired regression tests for AUTH_REPLY ecdh_signature MITM resistance.
// Closes issue #53.
//
// Spec: (archived specs, see git history) §5.4.
// The Rust mirror lives in crates/omtc-lib/tests/zts_auth_reply_mitm.rs
// and shares the hex fixture at crates/omtc-lib/tests/fixtures/ (repo split v2:
// the vector lives with the Rust decoder tests so both languages read one file)
// (regenerated via scripts/regen-zts-auth-reply-fixture.sh — see top comment
// of the generator bin).
//
// Harness pattern mirrors e2e_auth_reply_signature.test.js / bootstrap_trust_code_e2e.test.js:
// read e2e.js as a class-body fragment, wrap it in `class E2ESession { ... }`,
// and stub _e2eGetEd25519 with @noble/curves/ed25519.

import { readSource } from './helpers/source.js';
import { describe, test, expect, beforeEach } from 'vitest';
import { ed25519 } from '@noble/curves/ed25519';
import { readFileSync } from 'fs';
import { join } from 'path';

const __dirname = import.meta.dirname;
const e2eSource = readSource('js/e2e.js');

const E2ESession = new Function(`
    class E2ESession {
${e2eSource}
    }
    return E2ESession;
`)();

function hexToBytes(hex) {
    return Uint8Array.from(hex.match(/.{2}/g).map((h) => parseInt(h, 16)));
}

// -- Minimal protobuf wire-format decoder (enough for Header + AuthBody) ----
//
// The JS side doesn't depend on protobufjs at test time — we only need to
// pluck fields 1, 2, 5, 7, 9, 10 out of an AuthBody (all length-delimited).
// Keep this decoder tiny and local: avoids pulling a new devDep just for a
// paired regression test that two functions would cover.
function readVarint(buf, pos) {
    let result = 0;
    let shift = 0;
    while (true) {
        const b = buf[pos++];
        result |= (b & 0x7f) << shift;
        if ((b & 0x80) === 0) break;
        shift += 7;
        if (shift > 35) throw new Error('varint too long');
    }
    return { value: result >>> 0, pos };
}

function decodeProtoFields(buf) {
    // Returns a map { fieldNum -> Uint8Array (for wire type 2) | number (for varint) }.
    // Multiple occurrences of the same tag -> last wins (we don't need repeated fields here).
    //
    // Wire types: 0=varint, 1=fixed64, 2=length-delimited, 5=fixed32.
    // Unknown-but-valid wire types (1/5) are silently skipped for forward-compat:
    // if AuthBody later grows a fixed32/fixed64 field, this decoder won't break
    // existing regression tests. Truly unknown wire types still throw.
    const out = {};
    let pos = 0;
    while (pos < buf.length) {
        const { value: tag, pos: p1 } = readVarint(buf, pos);
        pos = p1;
        const fieldNum = tag >>> 3;
        const wireType = tag & 7;
        if (wireType === 2) {
            const { value: len, pos: p2 } = readVarint(buf, pos);
            pos = p2;
            out[fieldNum] = buf.slice(pos, pos + len);
            pos += len;
        } else if (wireType === 0) {
            const { value, pos: p2 } = readVarint(buf, pos);
            pos = p2;
            out[fieldNum] = value;
        } else if (wireType === 1) {
            // fixed64 — skip 8 bytes.
            pos += 8;
        } else if (wireType === 5) {
            // fixed32 — skip 4 bytes.
            pos += 4;
        } else {
            throw new Error(`unsupported wire type ${wireType} at pos ${pos}`);
        }
    }
    return out;
}

// Decode the v3 frame: [hdr_len: 2B u16BE][header][body]. Returns
// { sid, authBody: { ecdhPub, reconnectToken, ecdhSignature, ecdhPubEcho, pubkeyRaw } }.
// Field numbers match proto/omt_v3.proto (AuthBody tags 2/5/7/9/10, Header tag 1).
function decodeAuthReplyFrame(frame) {
    if (frame.length < 2) throw new Error('frame too short');
    const hdrLen = (frame[0] << 8) | frame[1];
    const hdr = frame.slice(2, 2 + hdrLen);
    const body = frame.slice(2 + hdrLen);

    const hdrFields = decodeProtoFields(hdr);
    const sidBytes = hdrFields[1] || new Uint8Array(0);
    const sid = new TextDecoder().decode(sidBytes);

    const bodyFields = decodeProtoFields(body);
    return {
        sid,
        authBody: {
            ecdhPub: bodyFields[2] || new Uint8Array(0),
            reconnectToken: bodyFields[5] || new Uint8Array(0),
            ecdhSignature: bodyFields[7] || new Uint8Array(0),
            ecdhPubEcho: bodyFields[9] || new Uint8Array(0),
            pubkeyRaw: bodyFields[10] || new Uint8Array(0),
        },
    };
}

function buildSession() {
    const s = new E2ESession();
    s._e2eGetEd25519 = async () => ed25519;
    return s;
}

// Stub localStorage — vitest node env has none.
function installLocalStorage() {
    const store = new Map();
    globalThis.localStorage = {
        getItem: (k) => (store.has(k) ? store.get(k) : null),
        setItem: (k, v) => { store.set(k, String(v)); },
        removeItem: (k) => { store.delete(k); },
        clear: () => { store.clear(); },
    };
    return store;
}

const FIXTURE_HEX = readFileSync(
    join(__dirname, '..', '..', '..', '..',
        'crates', 'omtc-lib', 'tests', 'fixtures', 'zts_auth_reply_valid.hex'),
    'utf-8',
).trim();
const FIXTURE_FRAME = hexToBytes(FIXTURE_HEX);
const DECODED = decodeAuthReplyFrame(FIXTURE_FRAME);

describe('minimal protobuf decoder self-test', () => {
    // Pins decodeProtoFields against a hand-built byte sequence so a varint
    // bug in the decoder can't silently mask a real MITM-test failure.
    test('decodes known bytes correctly and skips fixed32', () => {
        // Field 1 (varint): 42            → tag = (1<<3)|0 = 0x08, value = 0x2A
        // Field 2 (bytes):  [0xAA, 0xBB]  → tag = (2<<3)|2 = 0x12, len = 0x02
        // Field 3 (fixed32, must be skipped): tag = (3<<3)|5 = 0x1D, 4 bytes of 0x00
        const bytes = new Uint8Array([
            0x08, 0x2A,
            0x12, 0x02, 0xAA, 0xBB,
            0x1D, 0x00, 0x00, 0x00, 0x00,
        ]);
        const fields = decodeProtoFields(bytes);
        // Field 1: varint 42.
        expect(fields[1]).toBe(42);
        // Field 2: length-delimited bytes [0xAA, 0xBB].
        expect(fields[2]).toBeInstanceOf(Uint8Array);
        expect(Array.from(fields[2])).toEqual([0xAA, 0xBB]);
        // Field 3: skipped silently — decoder did not throw and did not
        // produce an entry for fieldNum 3.
        expect(fields[3]).toBeUndefined();
    });
});

describe('AUTH_REPLY fixture decodes under current code path', () => {
    test('fixture_structure_matches_authbody_shape', () => {
        expect(DECODED.sid.length).toBeGreaterThan(0);
        expect(DECODED.authBody.ecdhPub).toBeInstanceOf(Uint8Array);
        expect(DECODED.authBody.ecdhPub.length).toBe(32);
        expect(DECODED.authBody.ecdhPubEcho.length).toBe(32);
        expect(DECODED.authBody.pubkeyRaw.length).toBe(32);
        expect(DECODED.authBody.ecdhSignature.length).toBe(64);
        expect(DECODED.authBody.reconnectToken.length).toBe(32);
    });
});

describe('_verifyAuthReplySignature against fixture (MITM variants)', () => {
    const DEVICE_ID = 'zts-mitm-device';
    let session;
    let fingerprint;

    beforeEach(async () => {
        installLocalStorage();
        session = buildSession();
        fingerprint = await session._ed25519SshFingerprint(DECODED.authBody.pubkeyRaw);
    });

    test('valid_fixture_verifies', async () => {
        // Happy path: signature verifies under _canonicalAuthReplyMessage(sid,
        // browserEcdh=ecdhPubEcho, omtcEcdh=ecdhPub, reconnectToken) with the
        // advertised pubkey_raw. No prior pin → TOFU-accept.
        session._knownHostsLoad = () => ({});
        const r = await session._verifyAuthReplySignature({
            sid: DECODED.sid,
            browserEcdh: DECODED.authBody.ecdhPubEcho,
            omtcEcdh: DECODED.authBody.ecdhPub,
            ecdhSignature: DECODED.authBody.ecdhSignature,
            pubkeyRaw: DECODED.authBody.pubkeyRaw,
            fingerprint,
            reconnectToken: DECODED.authBody.reconnectToken,
            deviceId: DEVICE_ID,
        });
        expect(r).toBe('ok');
    });

    test('tamper_ecdh_pub_fails', async () => {
        session._knownHostsLoad = () => ({});
        const tampered = new Uint8Array(DECODED.authBody.ecdhPub);
        tampered[0] ^= 0x01;

        const r = await session._verifyAuthReplySignature({
            sid: DECODED.sid,
            browserEcdh: DECODED.authBody.ecdhPubEcho,
            omtcEcdh: tampered,
            ecdhSignature: DECODED.authBody.ecdhSignature,
            pubkeyRaw: DECODED.authBody.pubkeyRaw,
            fingerprint,
            reconnectToken: DECODED.authBody.reconnectToken,
            deviceId: DEVICE_ID,
        });
        expect(r).toBe('reject');
    });

    test('tamper_reconnect_token_fails', async () => {
        session._knownHostsLoad = () => ({});
        const tamperedToken = new Uint8Array(DECODED.authBody.reconnectToken);
        tamperedToken[0] ^= 0x01;

        const r = await session._verifyAuthReplySignature({
            sid: DECODED.sid,
            browserEcdh: DECODED.authBody.ecdhPubEcho,
            omtcEcdh: DECODED.authBody.ecdhPub,
            ecdhSignature: DECODED.authBody.ecdhSignature,
            pubkeyRaw: DECODED.authBody.pubkeyRaw,
            fingerprint,
            reconnectToken: tamperedToken,
            deviceId: DEVICE_ID,
        });
        expect(r).toBe('reject');
    });

    test('stripped_signature_with_pinned_pubkey_rejects', async () => {
        // Downgrade attack: prior session pinned pubkey_raw_b64 for this
        // device, then this reply arrives with an empty ecdh_signature.
        // Browser-side logic must refuse to fall through to legacy accept.
        const pinnedB64 = btoa(
            String.fromCharCode.apply(null, Array.from(DECODED.authBody.pubkeyRaw)),
        );
        session._knownHostsLoad = () => ({
            [DEVICE_ID]: { pubkey_raw_b64: pinnedB64 },
        });

        const r = await session._verifyAuthReplySignature({
            sid: DECODED.sid,
            browserEcdh: DECODED.authBody.ecdhPubEcho,
            omtcEcdh: DECODED.authBody.ecdhPub,
            ecdhSignature: new Uint8Array(0),
            pubkeyRaw: DECODED.authBody.pubkeyRaw,
            fingerprint,
            reconnectToken: DECODED.authBody.reconnectToken,
            deviceId: DEVICE_ID,
        });
        expect(r).toBe('reject');
    });

    test('wrong_pubkey_raw_fails', async () => {
        // Substitute a different 32-byte pubkey. The signature was produced
        // by the real omtc identity key, so verification under any other key
        // must fail. With no prior pin this exercises the "signature present
        // but verify fails" path → reject.
        session._knownHostsLoad = () => ({});
        const wrongPub = new Uint8Array(32).fill(0x99);
        // Recompute matching fingerprint so the fp binding path is satisfied
        // and we isolate the signature-verify failure.
        const wrongFp = await session._ed25519SshFingerprint(wrongPub);

        const r = await session._verifyAuthReplySignature({
            sid: DECODED.sid,
            browserEcdh: DECODED.authBody.ecdhPubEcho,
            omtcEcdh: DECODED.authBody.ecdhPub,
            ecdhSignature: DECODED.authBody.ecdhSignature,
            pubkeyRaw: wrongPub,
            fingerprint: wrongFp,
            reconnectToken: DECODED.authBody.reconnectToken,
            deviceId: DEVICE_ID,
        });
        expect(r).toBe('reject');
    });

    test('unsigned_reply_rejected_without_pin (strict mode P2)', async () => {
        // P2 flag-day: even without a prior pubkey_raw_b64 pin, an empty
        // ecdh_signature must be rejected. No 'legacy' acceptance path.
        installLocalStorage();  // fresh storage — no pin for this deviceId
        const session = buildSession();
        const fp = await session._ed25519SshFingerprint(DECODED.authBody.pubkeyRaw);
        const r = await session._verifyAuthReplySignature({
            sid: DECODED.sid,
            browserEcdh: DECODED.authBody.ecdhPubEcho,
            omtcEcdh: DECODED.authBody.ecdhPub,
            ecdhSignature: new Uint8Array(0),
            pubkeyRaw: DECODED.authBody.pubkeyRaw,
            fingerprint: fp,
            reconnectToken: DECODED.authBody.reconnectToken,
            deviceId: 'zts-strict-unsigned-fresh',
        });
        expect(r).toBe('reject');
    });

    test('_authReplyLegacyDecision is removed from E2ESession', () => {
        const session = buildSession();
        expect(session._authReplyLegacyDecision).toBeUndefined();
    });
});
