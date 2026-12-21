// Regression tests for the E2E auth race that produced false-positive
// "possible MITM attack" rejections and frozen sessions after reconnect.
//
// The race:
//   1. A session's WS stalls (30s no E2E frame) → stall handler closes ws.
//   2. A late TYPE_AUTH reply from the CLOSING ws is still in the browser's
//      event loop and fires onmessage.
//   3. Meanwhile, _scheduleReconnect → _openSessionWS → a fresh
//      _e2eStartAuth has already OVERWRITTEN `__e2ePending[sessionId]`
//      with a new X25519 private key.
//   4. The late reply is processed with the NEW priv key × OLD peer ecdh_pub
//      → ECDH produces the wrong shared secret → HMAC key_confirm mismatch
//      → _e2eReject(sessionId, 'possible MITM attack').
//
// The fix: associate each pending handshake with the WebSocket it was sent
// on (pending.ws). In _e2eHandleAuthReply, if `pending.ws !== entry.ws`,
// the reply belongs to a prior handshake — drop it silently rather than
// rejecting the session as a suspected MITM.
//
// We check the fix structurally (source-level) because the full
// handshake stack (protobuf, WebCrypto, noble curves) isn't worth the
// setup for a correlation-layer bug.

import { describe, it, expect } from 'vitest';
import { readFileSync } from 'fs';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const e2eSrc = readFileSync(join(__dirname, '..', 'e2e.js'), 'utf-8');
const termSrc = readFileSync(join(__dirname, '..', 'terminal.js'), 'utf-8');

describe('E2E auth race — pending entry is bound to its WebSocket', () => {
    it('_e2eStartAuth stores the ws it sent the AUTH frame on', () => {
        // Find the _e2eStartAuth body.
        const m = e2eSrc.match(/_e2eStartAuth\s*\([^)]*\)\s*\{([\s\S]*?)\n    \}/);
        expect(m, '_e2eStartAuth must exist').not.toBeNull();
        const body = m[1];
        // The pending entry assignment must include `ws` so replies can be
        // correlated back to the handshake that created them.
        expect(body).toMatch(/__e2ePending\[sessionId\]\s*=\s*\{[^}]*ws\s*[:,]/);
    });

    it('_e2eHandleAuthReply drops the reply silently when pending.ws !== entry.ws', () => {
        const m = e2eSrc.match(/_e2eHandleAuthReply\s*\([^)]*\)\s*\{([\s\S]*?)\n    \}/);
        expect(m, '_e2eHandleAuthReply must exist').not.toBeNull();
        const body = m[1];
        expect(body).toMatch(/_e2eOwnsPendingAuth\(sessionId,\s*ws,\s*pending\)/);
        const guardIdx = body.search(/if\s*\(!this\._e2eOwnsPendingAuth/);
        expect(guardIdx).toBeGreaterThan(-1);
        const window = body.slice(guardIdx, guardIdx + 300);
        expect(window).toMatch(/return\b/);
        expect(window).not.toMatch(/_e2eReject/);

        const helper = e2eSrc.match(/_e2eOwnsPendingAuth\s*\([^)]*\)\s*\{([\s\S]*?)\n    \}/);
        expect(helper, '_e2eOwnsPendingAuth must exist').not.toBeNull();
        expect(helper[1]).toMatch(/pending\.ws\s*===\s*ws/);
    });
});

describe('E2E auth race — onmessage is nulled before ws.close on recovery paths', () => {
    it('_detachSession nulls ws.onmessage before closing the ws', () => {
        // The teardown body lives in _detachSessionInner since the
        // re-entrancy-fence wrapper landed (gitea #10 lifecycle audit).
        const m = termSrc.match(/_detachSessionInner\s*\([^)]*\)\s*\{([\s\S]*?)\n    \}/);
        expect(m, '_detachSessionInner must exist').not.toBeNull();
        const body = m[1];
        // Both onclose AND onmessage must be nulled before close() — otherwise
        // a late AUTH reply from the CLOSING socket can still fire and corrupt
        // the new handshake's pending state.
        const onmessageIdx = body.indexOf('onmessage');
        const closeIdx = body.search(/\.ws\.close\s*\(/);
        expect(onmessageIdx).toBeGreaterThan(-1);
        expect(closeIdx).toBeGreaterThan(-1);
        expect(onmessageIdx).toBeLessThan(closeIdx);
    });

    it('stall recovery handler nulls ws.onmessage before closing the ws', () => {
        // The stall-recovery helper (renamed from _stallShowBanner to
        // _stallRecoverWs in this patch) is the hot path for the race —
        // a stalled WS is half-open, may still deliver queued frames to
        // onmessage after close(). Null it first.
        const m = termSrc.match(/_stallRecoverWs\s*\(sessionId,\s*expectedWs\s*=\s*null,\s*reason\s*=\s*'watchdog'\)\s*\{([\s\S]*?)\n    \}/);
        expect(m, '_stallRecoverWs must exist (replaces _stallShowBanner)').not.toBeNull();
        const body = m[1];
        const onmessageIdx = body.indexOf('onmessage');
        const closeIdx = body.search(/\.ws\.close\s*\(/);
        expect(onmessageIdx).toBeGreaterThan(-1);
        expect(closeIdx).toBeGreaterThan(-1);
        expect(onmessageIdx).toBeLessThan(closeIdx);
    });
});

describe('Stall banner UI removal', () => {
    it('terminal.js no longer defines _stallShowBanner / _stallHideBanner', () => {
        expect(termSrc).not.toMatch(/_stallShowBanner\s*\(/);
        expect(termSrc).not.toMatch(/_stallHideBanner\s*\(/);
    });

    it('terminal.js no longer references the #stallBanner DOM element', () => {
        expect(termSrc).not.toMatch(/stallBanner/);
    });

    it('e2e.js no longer references _stallHideBanner or _stallShowBanner', () => {
        expect(e2eSrc).not.toMatch(/_stallShowBanner|_stallHideBanner/);
    });

    it('e2e.js registers onStall to call the ws-recovery helper (not the banner)', () => {
        // The onStall callback must trigger recovery (close → reconnect),
        // not a UI banner. We match `onStall(` followed by `_stallRecoverWs`
        // across the full registration line (arrow-function callbacks make
        // a non-greedy "until `)`" match unreliable).
        expect(e2eSrc).toMatch(/this\.stallDetector\.onStall\([^\n]*_stallRecoverWs/);
    });
});
