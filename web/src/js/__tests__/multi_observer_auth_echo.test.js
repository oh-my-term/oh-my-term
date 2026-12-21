// Regression test for false-positive "possible MITM" banner when two
// observers on the same session race their AUTH handshakes.
//
// Root cause: `ws_relay::send_to_browser(sid, frame)` on the server
// broadcasts every frame on a session to every observer connection,
// including TYPE_AUTH replies. When two observers have pending AUTH
// handshakes concurrently (e.g. after a device reconnect), each
// observer receives the OTHER observer's AUTH reply. The receiver
// then runs ECDH(ownPrivKey × otherPeerEcdhPub), derives the wrong
// transport key, the key_confirm HMAC fails, and `_e2eReject` fires
// the "E2E key confirmation failed — possible MITM attack" banner.
//
// The fix: device echoes the initiator's ecdh_pub in the AUTH reply
// (AuthBody.ecdh_pub_echo, proto field 9). Browser compares the echo
// against its own pending.publicKey BEFORE running ECDH — mismatch
// silently drops the frame.
//
// Checked structurally because exercising the full handshake stack
// (protobuf + WebCrypto + noble curves) isn't worth the setup for a
// correlation guard.

import { describe, it, expect } from 'vitest';
import { readFileSync } from 'fs';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const e2eSrc = readFileSync(join(__dirname, '..', 'e2e.js'), 'utf-8');

describe('multi-observer AUTH — ecdh_pub_echo disambiguator', () => {
    it('_e2eStartAuth stores publicKey alongside x25519Private in pending', () => {
        const m = e2eSrc.match(/_e2eStartAuth\s*\([^)]*\)\s*\{([\s\S]*?)\n    \}/);
        expect(m, '_e2eStartAuth must exist').not.toBeNull();
        const body = m[1];
        // pending entry must carry publicKey so the echo filter can compare.
        expect(body).toMatch(/__e2ePending\[sessionId\]\s*=\s*\{[^}]*publicKey\s*[:,]/);
    });

    it('_e2eHandleAuthReply filters by ecdh_pub_echo BEFORE ECDH', () => {
        const m = e2eSrc.match(/_e2eHandleAuthReply\s*\([^)]*\)\s*\{([\s\S]*?)\n    \}/);
        expect(m, '_e2eHandleAuthReply must exist').not.toBeNull();
        const body = m[1];

        const echoIdx = body.search(/authBody\.ecdhPubEcho/);
        expect(echoIdx, 'handler must read authBody.ecdhPubEcho').toBeGreaterThan(-1);

        const ecdhIdx = body.search(/getSharedSecret\s*\(/);
        expect(ecdhIdx, 'handler must call ECDH').toBeGreaterThan(-1);

        // The echo filter must run BEFORE ECDH — otherwise the wrong
        // shared secret is derived and key_confirm fails with a
        // false-positive MITM.
        expect(echoIdx).toBeLessThan(ecdhIdx);
    });

    it('echo mismatch returns silently (no _e2eReject, no error)', () => {
        const m = e2eSrc.match(/_e2eHandleAuthReply\s*\([^)]*\)\s*\{([\s\S]*?)\n    \}/);
        const body = m[1];

        // Locate the echo-filter guard window.
        const guardIdx = body.search(/authBody\.ecdhPubEcho/);
        expect(guardIdx).toBeGreaterThan(-1);

        // Within ~400 chars of the guard start there must be a silent
        // `return` and NO `_e2eReject` call (silent drop, not MITM
        // banner).
        const window = body.slice(guardIdx, guardIdx + 400);
        expect(window).toMatch(/return\b/);
        expect(window).not.toMatch(/_e2eReject/);
    });
});
