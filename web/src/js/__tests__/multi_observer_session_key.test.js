// Regression tests for the multi-observer stall bug.
//
// Bug: when a second browser attached to an already-authed session, the
// device's handle_type_auth unconditionally OVERWROTE the session key with
// the new observer's ECDH-derived key. The first observer, which still held
// the old key and ignored AUTH replays (terminal.js:550), silently failed
// every AES-GCM decrypt and froze.
//
// Fix (option A — full spec): the device generates a shared session_key
// ONCE per session (on the first observer's AUTH). Each observer's ECDH
// result becomes its *transport key*. After replying to TYPE_AUTH, the
// device sends a TYPE_SESSION_KEY frame containing the shared session_key
// wrapped with that observer's transport key (AAD-bound to the observer's
// fingerprint so mis-addressed broadcasts fail the tag check instead of
// being mistaken for a failed rotation).
//
// Browser side:
//   _e2eHandleAuthReply stashes transportKey, leaves currentKey=null, and
//   DOES NOT mark e2eReady / arm stall detector / send TYPE_CREATE yet.
//   _e2eHandleSessionKey filters by pubkey_fingerprint and on first delivery
//   (currentKey==null) unwraps with transportKey, sets currentKey, marks
//   ready, arms stall detector, and sends TYPE_CREATE for starting sessions.
//
// These are source-level structural checks — the full crypto stack isn't
// worth bringing up for a correlation-layer invariant.

import { describe, it, expect } from 'vitest';
import { readFileSync } from 'fs';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const e2eSrc = readFileSync(join(__dirname, '..', 'e2e.js'), 'utf-8');
const libRsSrc = readFileSync(
    join(__dirname, '..', '..', '..', '..', 'crates', 'omtc-lib', 'src', 'lib.rs'),
    'utf-8'
);
const e2eCryptoRsSrc = readFileSync(
    join(__dirname, '..', '..', '..', '..', 'crates', 'omtc-lib', 'src', 'e2e_crypto.rs'),
    'utf-8'
);

function extractMethod(src, name) {
    const re = new RegExp(`${name}\\s*\\([^)]*\\)\\s*\\{([\\s\\S]*?)\\n    \\}`);
    const m = src.match(re);
    return m ? m[1] : null;
}

describe('Multi-observer: _e2eHandleAuthReply stashes transport key without marking ready', () => {
    const body = extractMethod(e2eSrc, '_e2eHandleAuthReply');

    it('method exists', () => {
        expect(body).not.toBeNull();
    });

    it('stores transportKey (not currentKey) on the session entry', () => {
        // The session object literal must include `transportKey,` and
        // `currentKey: null` — the shared session_key arrives via the
        // subsequent TYPE_SESSION_KEY frame.
        expect(body).toMatch(/transportKey/);
        expect(body).toMatch(/currentKey\s*:\s*null/);
    });

    it('does NOT set e2eReady or mark the entry as encrypted', () => {
        // Both of these must be deferred to _e2eHandleSessionKey's initial-
        // delivery branch. If either fires here, UI/protocol treats the
        // session as ready before a valid shared key is in place.
        expect(body).not.toMatch(/e2eReady\s*=\s*true/);
        expect(body).not.toMatch(/e2eStatus\s*=\s*['"]encrypted['"]/);
    });

    it('does NOT arm the stall detector', () => {
        expect(body).not.toMatch(/stallDetector\.arm/);
    });

    it('does NOT send TYPE_CREATE (deferred until session_key is installed)', () => {
        expect(body).not.toMatch(/_sendCreate/);
    });
});

describe('Multi-observer: _e2eHandleSessionKey filters by fingerprint and branches on delivery', () => {
    const body = extractMethod(e2eSrc, '_e2eHandleSessionKey');

    it('method exists', () => {
        expect(body).not.toBeNull();
    });

    it('extracts pubkey_fingerprint from SessionKeyBody', () => {
        expect(body).toMatch(/pubkeyFingerprint/);
    });

    it('compares incoming fingerprint against this browser\'s own pubkey', () => {
        // Must call _e2eMyPubkeyRaw() and compare with _constantTimeEqual.
        expect(body).toMatch(/_e2eMyPubkeyRaw/);
        expect(body).toMatch(/_constantTimeEqual/);
    });

    it('silently returns on fingerprint mismatch (no _e2eReject / no _e2eStartAuth)', () => {
        // Locate the filter guard and its ~300-char window. The only control
        // flow action inside must be `return`.
        const idx = body.search(/_constantTimeEqual\s*\(\s*mine\s*,\s*fpAad\s*\)/);
        expect(idx).toBeGreaterThan(-1);
        const window = body.slice(idx, idx + 300);
        expect(window).toMatch(/return\b/);
        expect(window).not.toMatch(/_e2eReject/);
        expect(window).not.toMatch(/_e2eStartAuth/);
    });

    it('has an initial-delivery branch that unwraps with transportKey', () => {
        // The initial-delivery path MUST use session.transportKey (not
        // session.currentKey, which is null at that point).
        expect(body).toMatch(/session\.transportKey/);
        // And it must distinguish that path from the rotation path via the
        // currentKey==null signal.
        expect(body).toMatch(/currentKey\s*==\s*null|initialDelivery/);
    });

    it('arms the stall detector and marks e2eReady on initial delivery', () => {
        expect(body).toMatch(/_e2eBindStallRecovery\(sessionId,\s*ws,\s*true\)/);
        expect(body).toMatch(/e2eReady\s*=\s*true/);
    });

    it('sends TYPE_CREATE for starting sessions on initial delivery', () => {
        expect(body).toMatch(/_sendCreate/);
    });
});

describe('Multi-observer: _e2eMyPubkeyRaw helper exists and decodes JWK x', () => {
    const body = extractMethod(e2eSrc, '_e2eMyPubkeyRaw');

    it('method exists', () => {
        expect(body).not.toBeNull();
    });

    it('reads from identity.privateKeyJwk.x (base64url)', () => {
        expect(body).toMatch(/privateKeyJwk/);
        expect(body).toMatch(/\.x/);
    });

    it('handles base64url → base64 padding', () => {
        // Must translate `-` → `+` and `_` → `/`, and pad to a multiple of 4.
        expect(body).toMatch(/replace\(\s*\/-/);
        expect(body).toMatch(/replace\(\s*\/_/);
    });
});

describe('Multi-observer: device handle_type_auth reuses the shared session_key', () => {
    // Rust source-level check — fast and avoids a full cargo harness here.
    // The real correctness proof is the cargo test
    // `test_multi_observer_share_session_key`; this guards against later
    // regressions that would re-introduce unconditional insert().
    const handlerMatch = libRsSrc.match(
        /(async\s+)?fn\s+handle_type_auth[\s\S]*?\n\}\n/
    );

    it('handler exists', () => {
        expect(handlerMatch).not.toBeNull();
    });

    it('calls insert_random only when no key exists for the session', () => {
        const src = handlerMatch[0];
        // Must NOT contain an unconditional `store.insert(&header.sid, ...)`
        // at the top of handle_type_auth — the bug was exactly that.
        // We allow `insert_random` inside a `!store.has(&header.sid)` /
        // `was_empty` guard, and allow the wrap_session_key_for_browser
        // call afterward.
        expect(src).toMatch(/insert_random/);
        expect(src).toMatch(/has\(&header\.sid\)|was_empty/);
        expect(src).toMatch(/wrap_session_key_for_browser/);
    });

    it('passes a per-observer AAD (fingerprint) to the wrap', () => {
        const src = handlerMatch[0];
        // The third arg to wrap_session_key_for_browser must be derived from
        // the browser's verifying key — binding the wrap to its recipient.
        expect(src).toMatch(/browser_verifying_key|browser_fp_aad/);
    });
});

describe('Multi-observer: SessionKeyStore API supports the shared-key model', () => {
    it('exposes insert_random for the first-observer path', () => {
        expect(e2eCryptoRsSrc).toMatch(/pub fn insert_random/);
    });

    it('wrap_session_key_for_browser accepts an AAD parameter', () => {
        expect(e2eCryptoRsSrc).toMatch(
            /pub fn wrap_session_key_for_browser[\s\S]*?aad:\s*&\[u8\]/
        );
    });
});
