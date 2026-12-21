// Batch 3b (#210 §5.1): the viewer's contiguous gate + TYPE_P2P_ACK
// scheduler. Pure state-machine tests — staging, hole attestation, ack
// throttle, and the overflow signal.

import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import {
    P2pDownlink,
    ACK_MAX_FRAMES,
    ACK_MAX_DELAY_MS,
    ACK_MIN_INTERVAL_MS,
    ACK_IDLE_REPEAT_MS,
    MAX_STAGED_FRAMES,
} from '../p2p_downlink.js';

function makeTracker(overrides = {}) {
    const acks = [];
    let overflow = 0;
    const t = new P2pDownlink('sess-dl', {
        sendAck: (watermark) => acks.push(watermark),
        onOverflow: () => { overflow += 1; },
        ...overrides,
    });
    return { t, acks, overflow: () => overflow };
}

// The production caller protocol (terminal.js runFrame): gate decides,
// commits re-enter drained frames through the gate again, one at a time.
function feed(t, delivered, seq) {
    const verdict = t.gate(seq);
    if (verdict === 'dup') return 'dup';
    if (verdict === 'stage') {
        t.stage(seq, { seq, bytes: 10 });
        return 'stage';
    }
    delivered.push(seq);
    // re-runs each drained frame through the gate, one at a time
    for (const item of t.advance(seq)) feed(t, delivered, item.seq);
    return 'commit';
}

describe('P2pDownlink contiguous gate', () => {
    beforeEach(() => { vi.useFakeTimers(); });
    afterEach(() => { vi.useRealTimers(); });

    it('inactive tracker commits everything (legacy mode)', () => {
        const { t } = makeTracker();
        t.active = false;
        expect(t.gate(5)).toBe('commit');
        expect(t.advance(5)).toEqual([]);
        // advance on an inactive tracker still tracks the frontier but
        // never schedules acks.
    });

    it('commit on the contiguous path, stage out-of-order, drain in order', () => {
        const { t } = makeTracker();
        t.activate(0);
        expect(t.gate(1)).toBe('commit');
        expect(t.gate(3)).toBe('stage');
        expect(t.gate(4)).toBe('stage');
        // gate → 'commit' means decrypt+commit+advance(); 'stage' means the
        // caller parks the frame via stage().
        expect(t.gate(1)).toBe('commit');
        expect(t.advance(1)).toEqual([]);
        expect(t.gate(3)).toBe('stage');
        t.stage(3, { header: { seq: 3 }, bytes: 1 });
        expect(t.gate(4)).toBe('stage');
        t.stage(4, { header: { seq: 4 }, bytes: 1 });
        expect(t.gate(2)).toBe('commit');
        // advance returns ONE drained frame with _next still on it: the
        // caller re-runs it through the gate ('commit') and advance()
        // cascades — the watermark only ever covers committed frames.
        const drained = t.advance(2);
        expect(drained.map((i) => i.header.seq)).toEqual([3]);
        expect(t.gate(3)).toBe('commit');
        expect(t.advance(3).map((i) => i.header.seq)).toEqual([4]);
        expect(t.gate(4)).toBe('commit');
        expect(t.advance(4)).toEqual([]);
        expect(t.acked).toBe(4);
        expect(t.gate(4)).toBe('dup');
    });

    it("codex round-1 regression: 1,3,2,4 delivers every frame and the ack covers exactly what committed", () => {
        const { t } = makeTracker();
        t.activate(0);
        const delivered = [];
        for (const seq of [1, 3, 2, 4]) feed(t, delivered, seq);
        expect(delivered).toEqual([1, 2, 3, 4]);
        expect(t.acked).toBe(4);
        expect(t.stagingPressure().frames).toBe(0);
    });

    it('never acks past a gap; the withheld ack pins omtc replay', () => {
        const { t, acks } = makeTracker();
        t.activate(0);
        t.advance(1);
        t.advance(2);
        // 3 is lost — 4 must stage, and the ack watermark stays at 2.
        expect(t.gate(4)).toBe('stage');
        t.stage(4, { header: { seq: 4 }, bytes: 10 });
        vi.advanceTimersByTime(500);
        expect(acks.every((a) => a <= 2)).toBe(true);
        // The lost 3 arrives via omtc's replay → 4 drains; committing it
        // (advance(4)) pushes the frontier over the healed gap.
        const drained = t.advance(3);
        expect(drained.length).toBe(1);
        expect(t.advance(4)).toEqual([]);
        expect(t.acked).toBe(4);
        vi.advanceTimersByTime(300);
        expect(acks[acks.length - 1]).toBe(4);
    });

    it('attested holes let the frontier jump and drain staged frames', () => {
        const { t } = makeTracker();
        t.activate(0);
        t.advance(1);
        t.gate(3); t.stage(3, { header: { seq: 3 }, bytes: 1 });
        // omtc attests: seq 2 will never arrive for us (addressed SIGNAL
        // reply fanned to another viewer).
        const drained = t.attestHoles([2]);
        expect(drained.map((i) => i.header.seq)).toEqual([3]);
        // The caller commits the drained frame to push the frontier over it.
        expect(t.advance(3)).toEqual([]);
        expect(t.acked).toBe(3);
        expect(t.gate(2)).toBe('dup'); // it is below the frontier now
    });

    it('staging overflow signals the caller but never un-pins the ack', () => {
        const { t, overflow } = makeTracker();
        t.activate(0);
        t.advance(1);
        for (let s = 3; s < 3 + MAX_STAGED_FRAMES + 2; s++) {
            t.gate(s);
            t.stage(s, { header: { seq: s }, bytes: 10 });
        }
        expect(overflow()).toBeGreaterThanOrEqual(1);
        expect(t.acked).toBe(1); // pin holds
    });

    // Codex round 7 finding 6: overflow evicts the OLDEST staged seq
    // instead of refusing the frame — a refusal strands a hole the refresh
    // cannot re-baseline (the snapshot itself arrives as a staged frame and
    // the round-7 probe had it refused by the same full buffer). Eviction
    // keeps the ack pinned, so omtc's log re-delivers what was evicted.
    it('staging overflow evicts the oldest staged seq and still admits the new frame', () => {
        const { t, overflow } = makeTracker();
        t.activate(0);
        t.advance(1);
        const first = 3;
        const last = first + MAX_STAGED_FRAMES; // one past capacity
        for (let s = first; s < last; s++) {
            expect(t.stage(s, { header: { seq: s }, bytes: 10 })).toBe(true);
        }
        expect(t._staged.size).toBe(MAX_STAGED_FRAMES);
        expect(overflow()).toBe(0);
        // The overflow frame is ADMITTED (the round-7 refusal is gone) and
        // the oldest staged seq paid for it.
        expect(t.stage(last, { header: { seq: last }, bytes: 10 })).toBe(true);
        expect(t._staged.size).toBe(MAX_STAGED_FRAMES);
        expect(t._staged.has(first)).toBe(false);
        expect(t._staged.has(last)).toBe(true);
        expect(overflow()).toBe(1); // signaled once
        expect(t.acked).toBe(1); // pin holds — replay heals the eviction
        // A refresh snapshot arriving into the same full window is
        // admissible now (this is what the round-7 probe proved broken).
        const snap = last + 1;
        expect(t.stage(snap, { header: { seq: snap }, bytes: 10 })).toBe(true);
        expect(t._staged.has(snap)).toBe(true);
    });

    it('a lone oversized frame is admitted with overshoot, never refused', () => {
        const { t, overflow } = makeTracker();
        t.activate(0);
        expect(t.stage(2, { header: { seq: 2 }, bytes: 4 * 1024 * 1024 })).toBe(true);
        expect(t._staged.has(2)).toBe(true);
        expect(overflow()).toBe(1);
    });

    it('ack throttle: burst threshold + idle repeat, no ack before any frame', () => {
        const { t, acks } = makeTracker();
        // Idle windows before any frame repeat only the NEGOTIATED BASE —
        // that is an honest statement ("I am at the base, nothing above it
        // committed"), never a claim about frames the sender never sent.
        t.activate(0);
        vi.advanceTimersByTime(3 * ACK_IDLE_REPEAT_MS);
        expect(acks).toEqual([0, 0, 0]);
        // A fresh tracker: burst of ACK_MAX_FRAMES commits → exactly one
        // ack, at the burst threshold (not before, not delayed).
        const { t: t2, acks: acks2 } = makeTracker();
        t2.activate(0);
        for (let i = 1; i <= ACK_MAX_FRAMES; i++) t2.advance(i);
        expect(acks2).toEqual([ACK_MAX_FRAMES]);
        // Idle repeat re-states the same watermark (lost-tail-ack recovery).
        vi.advanceTimersByTime(ACK_IDLE_REPEAT_MS);
        expect(acks2).toEqual([ACK_MAX_FRAMES, ACK_MAX_FRAMES]);
        vi.advanceTimersByTime(ACK_IDLE_REPEAT_MS);
        expect(acks2.length).toBe(3);
    });

    it('anti-burst floor: two acks never within the min interval', () => {
        const { t, acks } = makeTracker();
        t.activate(0);
        t.advance(1);
        t.sendAck(); // first watermark goes out immediately (floor backdated)
        expect(acks).toEqual([1]);
        // A second demand inside the floor window is held, not dropped —
        // delivered just past the floor as a repeat of the same watermark.
        t.sendAck();
        expect(acks.length).toBe(1);
        vi.advanceTimersByTime(ACK_MIN_INTERVAL_MS + 5);
        expect(acks.length).toBe(2);
        expect(acks[1]).toBe(1);
    });

    it('activate with an offered base never acks below it', () => {
        const { t } = makeTracker();
        t.activate(41);
        t.advance(42);
        expect(t.acked).toBe(42);
        expect(t.gate(42)).toBe('dup');
        expect(t.gate(41)).toBe('dup');
        expect(t.gate(43)).toBe('commit');
    });

    it("codex round-3: attesting the SIGNAL carrier's own seq commits it, and a late business frame at that seq is a dup", () => {
        const { t } = makeTracker();
        t.activate(0);
        t.advance(1);
        // Business frame 2 arrives behind a hole (the carrier at 3 was sent
        // to another viewer), so it stages.
        t.gate(2);
        t.stage(2, { header: { seq: 2 }, bytes: 1 });
        // omtc's aux heartbeat attests the carrier seq 3 skipped us. The
        // attestation covers the carrier's own seq: the frontier jumps to 3
        // and the staged 2 drains — no permanent hole is left behind.
        const drained = t.attestHoles([3]);
        expect(drained.map((i) => i.header.seq)).toEqual([2]);
        expect(t.advance(2)).toEqual([]);
        expect(t.acked).toBe(3);
        // The carrier itself arriving late (same-seq replay) is a dup.
        expect(t.gate(3)).toBe('dup');
        // And so is the by-now-duplicate business frame.
        expect(t.gate(2)).toBe('dup');
        expect(t.gate(4)).toBe('commit');
    });

    it('codex round-3: re-activation after fallback reseeds at the NEW negotiated base and drops stale staging', () => {
        const { t } = makeTracker();
        // First activation: a frame committed, another staged behind a hole.
        t.activate(0);
        t.advance(1);
        t.gate(3);
        t.stage(3, { header: { seq: 3 }, bytes: 1 });
        expect(t.stagingPressure().frames).toBe(1);
        // Fallback → re-negotiation: omtc answers with a fresh base (its
        // per-session counter moved on). Everything below the new base
        // reached the viewer via snapshot/relay history, and staging from
        // the dead activation is obsolete by the same argument.
        t.deactivate();
        t.activate(50);
        expect(t.acked).toBe(50);
        expect(t.stagingPressure().frames).toBe(0);
        expect(t.gate(2)).toBe('dup');
        expect(t.gate(50)).toBe('dup');
        expect(t.gate(51)).toBe('commit');
        // advance on the seeded base moves from it, not from the old stream.
        t.advance(51);
        expect(t.acked).toBe(51);
    });
});
