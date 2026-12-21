// Relay-blocked negotiation exemption (2026-09-20): the input-drop gate in
// proto.js must let TYPE_P2P_SIGNAL through — it is the negotiation itself
// (E2E-encrypted, omts-routed by design). Without the exemption a
// relay-blocked viewer could never re-establish the direct channel: its
// SIGNAL would be dropped alongside user data, every grant round would
// time out, and the policy would have accidentally forbidden negotiating,
// not relaying data.

import { describe, it, expect } from 'vitest';
import { readFileSync } from 'node:fs';

const protoSrc = readFileSync(new URL('../proto.js', import.meta.url), 'utf8');

describe('P2P SIGNAL exemption from the relay-blocked drop gate', () => {
    it('the drop gate checks an isP2pSignal exemption', () => {
        const start = protoSrc.indexOf('_sendFrameEncrypted(ws, session, headerFields, body, onSettled) {');
        expect(start).toBeGreaterThan(-1);
        const body = protoSrc.slice(start, start + 4000);
        // The exemption is derived from the frame type…
        expect(body).toContain(
            'const isP2pSignal = headerFields.type === P.MsgType.TYPE_P2P_SIGNAL;',
        );
        // …and the drop condition requires it to be false (2026-11-07
        // settle rework: the viaChannel branch settled early, so the
        // relay-block check is now the FIRST else-if — the !isP2pSignal
        // short-circuit is unchanged)
        expect(body).toMatch(
            /else if \(!isP2pSignal && this\._p2p\s*\n\s*&& this\._p2p\.wsRelayBlocked\(headerForFrame\.sid\)\) \{/,
        );
    });

    it('SIGNAL stays an ENCRYPTED data-plane frame — not a plaintext control frame', () => {
        // The isControl allowlist must still exclude TYPE_P2P_SIGNAL: the
        // exemption routes the ciphertext via the WS, it does not downgrade
        // the frame to plaintext (omts would read it).
        const ctl = protoSrc.indexOf('const isControl = t === P.MsgType.TYPE_AUTH');
        expect(ctl).toBeGreaterThan(-1);
        const end = protoSrc.indexOf('TYPE_P2P_GRANT;', ctl);
        expect(end).toBeGreaterThan(-1);
        const block = protoSrc.slice(ctl, end + 'TYPE_P2P_GRANT;'.length);
        // (the "TYPE_P2P_SIGNAL is deliberately NOT here" COMMENT sits above
        // the block — assert no COMPARISON line mentions it instead)
        expect(block).not.toMatch(/t === P\.MsgType\.TYPE_P2P_SIGNAL/);
    });

    it('user data frames are still dropped when the relay is policy-blocked', () => {
        // The exemption must not have neutered the drop itself.
        const start = protoSrc.indexOf('_sendFrameEncrypted(ws, session, headerFields, body, onSettled) {');
        const body = protoSrc.slice(start, start + 4000);
        expect(body).toContain("console.warn('p2p: relay fallback blocked by policy — input frame dropped')");
    });
});
