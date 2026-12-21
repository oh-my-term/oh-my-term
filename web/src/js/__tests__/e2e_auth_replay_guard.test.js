// @vitest-environment node
// AUTH replay guard semantics (terminal.js onmessage).
//
// 2026-08-22 prod death-loop lesson: the guard used `currentKey` presence as
// its "established session" signal. But a key can be present AND stale
// (another consumer rotated the session key out from under this observer) —
// exactly the recovering state whose re-auth replies must be allowed through,
// or the rekey-timeout / snapshot-recovery paths can never re-key and the
// session deadlocks (the 57-minute frozen-ack incident).
//
// The guard now requires e2eReady === true: frames flowing, session truly
// established. Precise per-reply correlation lives downstream in
// _e2eHandleAuthReply (pending ownership + ecdh echo + Ed25519 signature),
// so a recovering session's traffic is still fully replay-checked there.
import { describe, it, expect } from 'vitest';
import { readFileSync } from 'fs';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const termSrc = readFileSync(join(__dirname, '..', 'terminal.js'), 'utf-8');

// Extract the guard's `if (...) {` condition from the onmessage handler and
// compile it, so the tests evaluate the REAL shipped condition, not a copy.
function compileGuard() {
    const anchor = 'AUTH replay guard';
    const anchorIdx = termSrc.indexOf(anchor);
    expect(anchorIdx, 'guard comment anchor must exist').toBeGreaterThan(-1);
    const ifIdx = termSrc.indexOf('if (typeNum === P.MsgType.TYPE_AUTH', anchorIdx);
    expect(ifIdx, 'guard if-condition must exist after anchor').toBeGreaterThan(-1);
    const openIdx = termSrc.indexOf('(', ifIdx);
    // Match to the closing paren of the if-condition.
    let depth = 0;
    let endIdx = -1;
    for (let i = openIdx; i < termSrc.length; i++) {
        if (termSrc[i] === '(') depth++;
        else if (termSrc[i] === ')') {
            depth--;
            if (depth === 0) { endIdx = i; break; }
        }
    }
    expect(endIdx).toBeGreaterThan(-1);
    const condSrc = termSrc.slice(openIdx + 1, endIdx);
    // eslint-disable-next-line no-new-func
    return new Function('typeNum', 'P', 'self', 'header', 'entry', 'ws', 'pendingAuth', 'ownsPendingAuth',
        `return (${condSrc});`);
}

const TYPE_AUTH = 7;
const P = { MsgType: { TYPE_AUTH } };
const mk = ({ key = true, ready = true, owns = false, type = TYPE_AUTH }) => {
    const self = { _e2e: { sid1: key ? { currentKey: {} } : {} } };
    return {
        typeNum: type,
        P,
        self,
        header: { sid: 'sid1' },
        entry: { e2eReady: ready },
        ws: { tag: 'ws1' },
        pendingAuth: owns ? { ws: { tag: 'ws1' }, attempt: {} } : undefined,
        ownsPendingAuth: owns,
    };
};

function evalGuard(guard, c) {
    return !!guard.call(c.self, c.typeNum, c.P, c.self, c.header, c.entry, c.ws, c.pendingAuth, c.ownsPendingAuth);
}

describe('AUTH replay guard — established means e2eReady, not key presence', () => {
    const guard = compileGuard();

    it('drops unsolicited AUTH for an established (e2eReady) session', () => {
        const c = mk({ key: true, ready: true, owns: false });
        expect(evalGuard(guard, c)).toBe(true);
    });

    it('passes re-auth replies for a session holding a STALE key (recovering)', () => {
        // Key present (rotated out from under us) but not established: the
        // rekey-timeout / watchdog recovery paths must be able to re-key.
        const c = mk({ key: true, ready: false, owns: false });
        expect(evalGuard(guard, c)).toBe(false);
    });

    it('passes AUTH owned by the current pending handshake even when established', () => {
        const c = mk({ key: true, ready: true, owns: true });
        expect(evalGuard(guard, c)).toBe(false);
    });

    it('never drops non-AUTH frames', () => {
        const c = mk({ key: true, ready: true, owns: false, type: 99 });
        expect(evalGuard(guard, c)).toBe(false);
    });

    it('drops nothing when the session has no key state at all', () => {
        const c = mk({ key: false, ready: false, owns: false });
        expect(evalGuard(guard, c)).toBe(false);
    });
});
