// #208 §5.6 teardown invariant — codex review 2026-09-08 (P1):
// the active-detach paths never reach _handleTerminalWsClosed (they null
// ws.onclose BEFORE close(), by design — late-frame suppression), so the
// P2P channel must be torn from _e2eCleanup (which every detach/re-auth/
// reject path funnels through) and explicitly on the MOVED socket swap.

import { describe, it, expect } from 'vitest';
import { readFileSync } from 'fs';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const e2eSrc = readFileSync(join(__dirname, '..', 'e2e.js'), 'utf-8');
const termSrc = readFileSync(join(__dirname, '..', 'terminal.js'), 'utf-8');

function methodBody(src, signature) {
    const start = src.indexOf(signature);
    expect(start).toBeGreaterThan(-1);
    const brace = src.indexOf('{', start);
    let depth = 0;
    for (let i = brace; i < src.length; i++) {
        if (src[i] === '{') depth++;
        if (src[i] === '}') depth--;
        if (depth === 0) return src.slice(brace + 1, i);
    }
    throw new Error('method body not closed: ' + signature);
}

describe('P2P teardown invariant wiring', () => {
    it('_e2eCleanup tears the P2P channel (covers reject/rekey/detach/re-auth)', () => {
        const body = methodBody(e2eSrc, '_e2eCleanup(sessionId) {');
        expect(body).toContain('this._p2p.close(sessionId)');
    });

    it('MOVED socket swap tears the P2P channel before the new epoch dials', () => {
        const start = termSrc.indexOf('Tear this WS down WITHOUT the reconnect-backoff machinery');
        expect(start).toBeGreaterThan(-1);
        // 2026-10-19: the moved branch also ends the session's file pulls here
        // (round-1 P9), and round-2 #9 made that teardown unconditional —
        // these explicit paths close the P2P epoch too, so no p2p-alive
        // exemption. Window widened to keep p2p.close/openSessionWS
        // ordering in scope.
        const window = termSrc.slice(start, start + 2000);
        expect(window).toContain('this._p2p.close(sessionId)');
        // and the new dial must come after the teardown, not before
        expect(window.indexOf('this._p2p.close(sessionId)'))
            .toBeLessThan(window.indexOf('this._openSessionWS(sessionId)'));
        // round-2 #9: the pull/upload teardown here is NOT gated on the
        // P2P data plane being alive (unlike the passive ws-closed path).
        expect(window).toContain('_abortPendingTransferOnDisconnect');
        expect(window).not.toContain('_p2pDataPlaneAlive');
    });

    it('p2p.close() tombstones so a stale grant cannot resurrect the epoch', () => {
        const p2pSrc = readFileSync(join(__dirname, '..', 'p2p.js'), 'utf-8');
        const body = methodBody(p2pSrc, 'async close(sessionId) {');
        expect(body).toContain('_closedSessions.add(sessionId)');
    });
});
