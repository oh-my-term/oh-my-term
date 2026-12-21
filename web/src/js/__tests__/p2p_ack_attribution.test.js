// #208 P2P ack attribution regression (prod omtn-mac flood, 2026-09-08).
//
// omtc addresses every TYPE_P2P_ACK to its intended viewer: header.senderId
// is that viewer's E2E sender id (AUTH-assigned). The viewer-side guard must
// compare against ITS OWN id — never against a value learned from the kv>0
// stream, because device frames carry sender 0 and only echo-stamped refresh
// frames ever latch a nonzero id. Sessions without a resize/refresh therefore
// never had a reference value and dropped EVERY ack (200ms cadence → 5/s
// console flood), while sessions that happened to refresh passed by accident.

import { describe, it, expect } from 'vitest';
import { readFileSync } from 'fs';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const termSrc = readFileSync(join(__dirname, '..', 'terminal.js'), 'utf-8');

function ackArmBody(src) {
    const marker = 'if (typeNum === P.MsgType.TYPE_P2P_ACK)';
    const start = src.indexOf(marker);
    expect(start).toBeGreaterThan(-1);
    const brace = src.indexOf('{', start);
    let depth = 0;
    for (let i = brace; i < src.length; i++) {
        if (src[i] === '{') depth++;
        if (src[i] === '}') depth--;
        if (depth === 0) return src.slice(brace + 1, i);
    }
    throw new Error('ack arm body not closed');
}

describe('P2P ack attribution', () => {
    it('attributes acks to our OWN auth-assigned E2E sender id', () => {
        const arm = ackArmBody(termSrc);
        expect(arm).toContain('this._e2e?.[sessionId]?.senderId');
    });

    it('never derives the reference value from the kv>0 stream', () => {
        // Device kv frames are sender 0; the echo-frame-derived _omtcSenderId
        // was the accident that made the old guard pass on refreshed
        // sessions and flood on all others.
        expect(termSrc).not.toContain('_omtcSenderId');
    });

    it('rate-limits the mismatch warning (200ms re-ack cadence must not flood)', () => {
        const arm = ackArmBody(termSrc);
        expect(arm).toContain('_p2pAckWarnAt');
        expect(arm).toContain('console.warn');
    });

    it('rejects acks whose sid names a sibling session', () => {
        // sender ids are only unique PER session: a cross-posted sid would
        // share our numeric id and ack our pending queue (codex review
        // 2026-09-08, P2).
        const arm = ackArmBody(termSrc);
        expect(arm).toContain('header.sid !== sessionId');
    });
});
