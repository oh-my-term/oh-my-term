// Batch 3b (#210 §5.1) codex rounds 4-6: pin the REAL receive-path wiring
// in terminal.js — the parts the pure p2p_downlink.test.js cannot see.
// Round 2 lost committed JS edits and round 3 "closed" findings against a
// file that did not contain them; these assertions make the wiring itself
// the test.

import { describe, it, expect } from 'vitest';
import { readFileSync } from 'fs';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const termSrc = readFileSync(join(__dirname, '..', 'terminal.js'), 'utf-8');
const dlSrc = readFileSync(join(__dirname, '..', 'p2p_downlink.js'), 'utf-8');
const p2pSrc = readFileSync(join(__dirname, '..', 'p2p.js'), 'utf-8');

function extractBlock(src, marker) {
    const start = src.indexOf(marker);
    expect(start).toBeGreaterThan(-1);
    const brace = src.indexOf('{', start);
    let depth = 0;
    for (let i = brace; i < src.length; i++) {
        if (src[i] === '{') depth++;
        if (src[i] === '}') depth--;
        if (depth === 0) return src.slice(brace + 1, i);
    }
    throw new Error('block not closed: ' + marker);
}

describe('3b carrier bypass: anti-replay must follow the contiguous watermark', () => {
    it('never stages carrier markers (holes replaced them in round 6)', () => {
        expect(termSrc).not.toContain('carrierApplied');
        expect(termSrc).not.toContain('f.carrierApplied');
    });

    it('settles BOTH carrier types after their content is dispatched', () => {
        // exactly two call sites: the heartbeat arm and the signal arm.
        expect(termSrc.split('settleCarrier();').length - 1).toBe(2);
        const heartbeats = termSrc.indexOf('TYPE_HEARTBEAT');
        const hbCall = termSrc.indexOf('settleCarrier();');
        expect(hbCall).toBeGreaterThan(heartbeats);
        const signals = termSrc.indexOf('TYPE_P2P_SIGNAL');
        expect(termSrc.indexOf('settleCarrier();', hbCall + 1)).toBeGreaterThan(signals);
    });

    it('dedupes a duplicate carrier against staged frames AND attested holes', () => {
        expect(termSrc).toContain('dl.hasPendingSeq(Number(header.seq))');
        expect(dlSrc).toContain('hasPendingSeq(seq)');
        expect(dlSrc).toContain('return this._staged.has(seq) || this._holes.has(seq);');
    });
});

describe('3b activation: legacy answers never gate, seeds never rewind', () => {
    it('refuses to activate a tracker that was never armed for 3b', () => {
        // codex r4 counterexample: a legacy answer (no downlink_3b) opened
        // the channel, Activate created a tracker at base 0 and wedged the
        // whole session behind the seq counter.
        const fn = extractBlock(termSrc, '_p2pDownlinkActivate(sessionId)');
        expect(fn).toContain('!dl._armed3b');
    });

    it('treats phase re-asserts during active as no-ops', () => {
        const fn = extractBlock(termSrc, '_p2pDownlinkActivate(sessionId)');
        expect(fn).toContain('if (dl.active) return;');
    });

    it('arms the tracker only from a 3b answer and disarms on any non-active phase', () => {
        const arm = extractBlock(termSrc, '_p2pDownlinkArm(sessionId, base)');
        expect(arm).toContain('dl._armed3b = true');
        const de = extractBlock(termSrc, '_p2pDownlinkDeactivate(sessionId)');
        expect(de).toContain('dl._armed3b = false');
        expect(de).toContain('dl._negotiatedBase = 0');
        // p2p.js forwards the negotiated base from the encrypted answer.
        expect(p2pSrc).toContain('answer.downlink_base');
    });

    // F13 (issue #15): the gate may ACTIVATE while a frame is mid-decrypt
    // (channel Open raced the await). Committing on the stale pre-decrypt
    // `gated` snapshot leaves that seq outside the gate's frontier — the
    // gate then waits on a hole at exactly that seq while omtc's replay of
    // it dies on the anti-replay check (unhealable). The commit must
    // re-evaluate the LIVE gate, exactly like settleCarrier does.
    it('advances the contiguous gate at COMMIT time, not on the pre-decrypt snapshot (F13)', () => {
        // The PRE-decrypt gate()/stage() branch legitimately keeps the
        // snapshot (`if (gated && !bypassGate)` there decides staging
        // before any await); what must be live is the post-decrypt
        // advance: `gateAtCommit` re-reads dl.active after the await.
        expect(termSrc).toContain('const gateAtCommit = !bypassGate');
        expect(termSrc).toContain('if (gateAtCommit) {');
        const runFrame = extractBlock(termSrc, 'const runFrame = async (f) =>');
        expect(runFrame).toContain('gateAtCommit');
        // And the advance itself sits inside the gateAtCommit arm.
        const arm = runFrame.slice(runFrame.indexOf('if (gateAtCommit)'));
        expect(arm.slice(0, 400)).toContain('dl.advance(Number(header.seq))');
    });

    // F5 (issue #15): a fallback that races a dead WS must KEEP its
    // unsent unacked tail (first refusal stops the replay) instead of
    // clearing it — the reconnect-settle point re-sends it.
    it('fallback keeps the ordered unacked tail when the WS refuses, and the settle point flushes it (F5)', () => {
        const fallback = extractBlock(p2pSrc, '_fallback(s, reason, skipSeq = null)');
        expect(fallback).toContain('sent = this._sendViaWs(s.sessionId, bytes) !== false;');
        expect(fallback).toContain('if (skipSeq !== null && seq === skipSeq) continue;');
        expect(fallback).toContain('break; // keep the ordered remainder for the WS retry');
        expect(p2pSrc).toContain('replayUnackedOnWs(sessionId)');
        // The flush rides the same reconnect-settle point as the grant
        // re-query (E2E re-ready) — and the rekey path (impl-review R3),
        // which restores E2E without passing through hello-ack.
        expect(termSrc).toContain('this._p2p?.replayUnackedOnWs?.(sessionId);');
        const e2eSrc = readFileSync(join(__dirname, '..', 'e2e.js'), 'utf-8');
        expect(e2eSrc).toContain('this._p2p?.replayUnackedOnWs?.(sessionId);');
        // Only a REAL session close (closed flag) discards the tail; a
        // transport failure retries the flush instead (impl-review R2)…
        expect(fallback).toContain('} else if (!s.closed) {');
        expect(fallback).toContain('if (s.closed) {');
        // …and the flush itself refuses while relay policy blocks the WS
        // (impl-review R5).
        const flush = extractBlock(p2pSrc, 'replayUnackedOnWs(sessionId) {');
        expect(flush).toContain('if (this.wsRelayBlocked(sessionId)) return;');
    });

    // R1/verify round: the queued activation is epoch-tagged and a
    // fallback's deactivate voids it — a stale task must never re-open
    // the gate the fallback closed (which would stage relay frames behind
    // a hole that cannot heal).
    it('voids a queued activation when a fallback deactivates first (R1 verify)', () => {
        const fn = extractBlock(termSrc, '_p2pDownlinkActivate(sessionId)');
        expect(fn).toContain('dl._activateEpoch !== myEpoch');
        const de = extractBlock(termSrc, '_p2pDownlinkDeactivate(sessionId)');
        expect(de).toContain('dl._activateEpoch = (dl._activateEpoch || 0) + 1;');
    });

    // R2/verify round: the relay-path submit flushes any retained tail
    // first — the newer frame must not overtake the prefix on the wire.
    it('routeOutbound flushes the retained tail before a relay-path frame (R2 verify)', () => {
        const fn = extractBlock(p2pSrc, 'routeOutbound(sessionId, frameBytes, seq)');
        expect(fn).toContain('if (s.phase !== \'active\' && s.unacked.size');
        expect(fn).toContain('this.replayUnackedOnWs(sessionId);');
    });

    // Relay-first dwell round: the gate must arm at Open, not at the switch.
    // During the dwell both carriers deliver the same seq stream; without
    // the gate an early channel frame advances the anti-replay watermark
    // past a relay copy that is then dropped as a replay.
    it('arms the contiguous gate at channel Open, ahead of the dwell switch', () => {
        expect(termSrc).toContain('onChannelOpen: (sessionId) => this._p2pDownlinkActivate?.(sessionId),');
        expect(p2pSrc).toContain('this._onChannelOpen?.(s.sessionId);');
        const activate = extractBlock(termSrc, '_p2pDownlinkActivate(sessionId)');
        // Serialized behind the receive queue, so nothing can slip in first.
        expect(activate).toContain('entry._recvQueue');
    });

    // A relay WS close must not tear down a channel that is open and only
    // waiting out the dwell — the relay it was protecting just died.
    it('keeps a dwell-waiting channel across a relay WS close', () => {
        const fn = extractBlock(termSrc, '_handleTerminalWsClosed(sessionId, entry, ws, reconnectAttemptId = null) {');
        expect(fn).toContain('keepsChannelOnWsClose(sessionId)');
        expect(p2pSrc).toContain('keepsChannelOnWsClose(sessionId)');
    });

    // The path-coupled kv=0 BEGIN is fanned out on both carriers during a
    // switch window; only the first copy may start the transaction.
    it('drops the cross-carrier duplicate SNAPSHOT_BEGIN (boundaries stay distinct)', () => {
        const fn = extractBlock(termSrc, '_snapshotBeginAllowed(entry, msg) {');
        expect(fn).toContain('if (msg._fromBoundary) return true;');
        expect(fn).toContain('entry._snapshotBeginSource !== source');
        expect(fn).toContain('entry._snapshotBeginSource = source;');
        // The handler routes through it and records the drop.
        expect(termSrc).toContain('if (!this._snapshotBeginAllowed(entry, msg)) {');
        expect(termSrc).toContain("phase: 'cross-carrier-dup'");
    });

    // proto.js confirms the WS handoff so a send-timeout seq retained by
    // _fallback is not replayed by the next routeOutbound (double send).
    it('confirms the WS handoff for a timed-out seq', () => {
        const protoSrc = readFileSync(join(__dirname, '..', 'proto.js'), 'utf-8');
        expect(protoSrc).toContain('this._p2p?.confirmWsSent?.(headerForFrame.sid, headerForFrame.seq);');
        expect(p2pSrc).toContain('confirmWsSent(sessionId, seq) {');
    });
});
