// Relay-first (2026-11-22): the viewer switches to the channel only after
// the negotiated dwell, dwell is ACK-GATED (a legacy omtc flips at Open, so
// a one-sided wait would black-hole those D ms), and both the negotiation
// round and every native send carry a viewer-side deadline so a wedged
// bridge cannot pin the session.

import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { P2pClient } from '../p2p.js';

const b64 = (obj) => btoa(JSON.stringify(obj));

function makeClient(overrides = {}) {
    const calls = { invoke: [], signals: [], wsSends: [], frames: [], states: [] };
    const invoke = overrides.invoke || (async (cmd, args) => {
        calls.invoke.push({ cmd, args });
        if (cmd === 'p2p_start') return b64({ candidates: [] });
        return null;
    });
    const client = new P2pClient({
        invoke,
        makeChannel: () => ({ onmessage: null }),
        sendSignal: (sid, attempt, attemptId, blobB64) => {
            calls.signals.push([sid, attempt, attemptId, blobB64]);
        },
        sendViaWs: (sid, bytes) => { calls.wsSends.push({ sid, bytes }); return true; },
        onFrame: (sid, bytes) => { calls.frames.push({ sid, bytes }); },
        onStateChange: (sid, phase, detail) => { calls.states.push({ sid, phase, detail }); },
        switchDwellMs: overrides.switchDwellMs,
        ...overrides.client,
    });
    return { client, calls };
}

async function startRound(client, calls, sid = 'sess-1') {
    client.onGrant(sid, { status: 'grant', stunAddr: 'stun.example:3478' });
    await vi.waitFor(() => expect(calls.signals.length).toBe(1));
    const [s, attempt, attemptId] = calls.signals[0];
    return { sid: s, attempt, attemptId };
}

describe('relay-first switch dwell', () => {
    beforeEach(() => { vi.useFakeTimers(); });
    afterEach(() => { vi.useRealTimers(); });

    it('carries switch_dwell_ms in the offer when enabled', async () => {
        const { client, calls } = makeClient({ switchDwellMs: () => 3000 });
        await startRound(client, calls);
        const blob = JSON.parse(atob(calls.signals[0][3]));
        expect(blob.switch_dwell_ms).toBe(3000);
    });

    it('clamps a request above the max and omits it when dwell is 0', async () => {
        const big = makeClient({ switchDwellMs: () => 60000 });
        await startRound(big.client, big.calls);
        expect(JSON.parse(atob(big.calls.signals[0][3])).switch_dwell_ms).toBe(5000);

        const off = makeClient({ switchDwellMs: () => 0 });
        await startRound(off.client, off.calls);
        expect(JSON.parse(atob(off.calls.signals[0][3])).switch_dwell_ms).toBeUndefined();
    });

    it('never requests a dwell when the relay is denied', async () => {
        const { client, calls } = makeClient({ switchDwellMs: () => 3000 });
        client.onGrant('sess-1', {
            status: 'grant', stunAddr: 'stun.example:3478', relayAllowed: false,
        });
        await vi.waitFor(() => expect(calls.signals.length).toBe(1));
        expect(JSON.parse(atob(calls.signals[0][3])).switch_dwell_ms).toBeUndefined();
    });

    it('without an omtc ack, Open activates immediately (legacy holder)', async () => {
        const { client, calls } = makeClient({ switchDwellMs: () => 3000 });
        const round = await startRound(client, calls);
        await client.handleSignalReply(round.sid, round.attempt, b64({}), round.attemptId);
        client.state('sess-1').channel.onmessage({ kind: 'open' });
        expect(client.isActive('sess-1')).toBe(true);
    });

    it('with an ack, the relay stays active for D, then switches', async () => {
        const { client, calls } = makeClient({ switchDwellMs: () => 3000 });
        const round = await startRound(client, calls);
        await client.handleSignalReply(
            round.sid, round.attempt, b64({ switch_dwell_ack_ms: 3000 }), round.attemptId,
        );
        const s = client.state('sess-1');
        s.channel.onmessage({ kind: 'open' });
        expect(client.isActive('sess-1')).toBe(false);
        // Early dwell frames are only accepted once the contiguous gate is
        // live (earlyFramesReady); without it the relay copy is
        // authoritative and still flowing, so dropping the channel copy
        // cannot lose a seq. See the dedicated gate/hook test below.
        expect(client.acceptsFrames('sess-1')).toBe(false);
        await vi.advanceTimersByTimeAsync(2999);
        expect(client.isActive('sess-1')).toBe(false);
        await vi.advanceTimersByTimeAsync(1);
        expect(client.isActive('sess-1')).toBe(true);
        expect(client.acceptsFrames('sess-1')).toBe(true);
    });

    it('an ack is clamped to the requested value', async () => {
        const { client, calls } = makeClient({ switchDwellMs: () => 2000 });
        const round = await startRound(client, calls);
        await client.handleSignalReply(
            round.sid, round.attempt, b64({ switch_dwell_ack_ms: 5000 }), round.attemptId,
        );
        const s = client.state('sess-1');
        s.channel.onmessage({ kind: 'open' });
        await vi.advanceTimersByTimeAsync(1999);
        expect(client.isActive('sess-1')).toBe(false);
        await vi.advanceTimersByTimeAsync(1);
        expect(client.isActive('sess-1')).toBe(true);
    });

    it('tracks whether the channel has actually delivered a frame', async () => {
        const { client, calls } = makeClient({ switchDwellMs: () => 3000 });
        const round = await startRound(client, calls);
        await client.handleSignalReply(
            round.sid, round.attempt, b64({ switch_dwell_ack_ms: 3000 }), round.attemptId,
        );
        const s = client.state('sess-1');
        s.channel.onmessage({ kind: 'open' });
        expect(client.hasChannelFrames('sess-1')).toBe(false);
        s.channel.onmessage({ kind: 'frame', data: P2pClient._b64encode(new Uint8Array([1])) });
        expect(client.hasChannelFrames('sess-1')).toBe(true);
    });

    it('arms the receive-side ordering at Open, before the dwell switch', async () => {
        const opens = [];
        const { client, calls } = makeClient({
            switchDwellMs: () => 3000,
            client: { onChannelOpen: (sid) => opens.push(sid) },
        });
        const round = await startRound(client, calls);
        await client.handleSignalReply(
            round.sid, round.attempt, b64({ switch_dwell_ack_ms: 3000 }), round.attemptId,
        );
        client.state('sess-1').channel.onmessage({ kind: 'open' });
        expect(opens).toEqual(['sess-1']);
        expect(client.isActive('sess-1')).toBe(false);
        // The hook is per-round, not a one-shot: the dwell timer finishes
        // the switch without re-firing it.
        await vi.advanceTimersByTimeAsync(3000);
        expect(client.isActive('sess-1')).toBe(true);
        expect(opens).toEqual(['sess-1']);
    });

    it('an open dwell-waiting channel survives a relay WS close', async () => {
        const { client, calls } = makeClient({ switchDwellMs: () => 3000 });
        const round = await startRound(client, calls);
        await client.handleSignalReply(
            round.sid, round.attempt, b64({ switch_dwell_ack_ms: 3000 }), round.attemptId,
        );
        // Before Open the SIGNAL exchange still owns the round.
        expect(client.keepsChannelOnWsClose('sess-1')).toBe(false);
        client.state('sess-1').channel.onmessage({ kind: 'open' });
        expect(client.isActive('sess-1')).toBe(false);
        expect(client.keepsChannelOnWsClose('sess-1')).toBe(true);
        await vi.advanceTimersByTimeAsync(3000);
        expect(client.keepsChannelOnWsClose('sess-1')).toBe(true);
    });

    it('absorbs a relay policy flip without starting a negotiation', async () => {
        const { client, calls } = makeClient({ switchDwellMs: () => 0 });
        client.onGrant('sess-1', { status: 'deny', relayAllowed: false });
        expect(client.state('sess-1').relayAllowed).toBe(false);
        const signalsBefore = calls.signals.length;
        client.noteRelayPolicy('sess-1', true);
        expect(client.state('sess-1').relayAllowed).toBe(true);
        expect(calls.signals.length).toBe(signalsBefore);
        // ...and never conjures state for a session with no round (a bare
        // idle state would make WS seq jumps look like P2P gaps).
        client.noteRelayPolicy('sess-2', true);
        expect(client.state('sess-2')).toBe(null);
    });

    it('accepts early dwell frames only once the contiguous gate is live', async () => {
        let gateLive = false;
        const { client, calls } = makeClient({
            switchDwellMs: () => 3000,
            client: { earlyFramesReady: () => gateLive },
        });
        const round = await startRound(client, calls);
        await client.handleSignalReply(
            round.sid, round.attempt, b64({ switch_dwell_ack_ms: 3000 }), round.attemptId,
        );
        client.state('sess-1').channel.onmessage({ kind: 'open' });
        expect(client.acceptsFrames('sess-1')).toBe(false);
        gateLive = true;
        expect(client.acceptsFrames('sess-1')).toBe(true);
        await vi.advanceTimersByTimeAsync(3000);
        // Active accepts regardless of the hook.
        gateLive = false;
        expect(client.acceptsFrames('sess-1')).toBe(true);
    });

    it('a channel-failure replay owns the frame; the send coroutine does not resend it', async () => {
        let rejectSend = null;
        const { client, calls } = makeClient({
            invoke: (cmd, args) => {
                calls.invoke.push({ cmd, args });
                if (cmd === 'p2p_start') return Promise.resolve(b64({ candidates: [] }));
                if (cmd === 'p2p_send') return new Promise((_res, rej) => { rejectSend = rej; });
                return Promise.resolve(null);
            },
        });
        client.onGrant('sess-1', { status: 'grant', stunAddr: 'stun.example:3478' });
        await vi.waitFor(() => expect(client.state('sess-1').phase).toBe('negotiating'));
        client.state('sess-1').channel.onmessage({ kind: 'open' });
        expect(client.isActive('sess-1')).toBe(true);

        const frame = new Uint8Array([1, 2, 3]);
        const routed = client.routeOutbound('sess-1', frame, 7);
        // The channel dies while p2p_send is still in flight: the event
        // fallback replays the retained seq onto the WS and clears it.
        client.state('sess-1').channel.onmessage({ kind: 'failed', reason: 'ice failed' });
        expect(calls.wsSends.filter((w) => w.bytes === frame)).toHaveLength(1);
        rejectSend(new Error('native send aborted'));
        await expect(routed).resolves.toBe(true);
        // The caller must not WS-send it a second time.
        expect(calls.wsSends.filter((w) => w.bytes === frame)).toHaveLength(1);
        expect(client.state('sess-1').unacked.has(7)).toBe(false);
    });

    it('a channel failure inside the dwell never activates', async () => {
        const { client, calls } = makeClient({ switchDwellMs: () => 3000 });
        const round = await startRound(client, calls);
        await client.handleSignalReply(
            round.sid, round.attempt, b64({ switch_dwell_ack_ms: 3000 }), round.attemptId,
        );
        const s = client.state('sess-1');
        s.channel.onmessage({ kind: 'open' });
        s.channel.onmessage({ kind: 'failed', reason: 'ice' });
        expect(client.isActive('sess-1')).toBe(false);
        expect(s.phase).toBe('relay');
        await vi.advanceTimersByTimeAsync(5000);
        expect(client.isActive('sess-1')).toBe(false);
    });

    it('a flip to relay-denied BEFORE Open cancels the dwell', async () => {
        const { client, calls } = makeClient({ switchDwellMs: () => 3000 });
        const round = await startRound(client, calls);
        await client.handleSignalReply(
            round.sid, round.attempt, b64({ switch_dwell_ack_ms: 3000 }), round.attemptId,
        );
        // Policy flips while the channel is still connecting.
        client.onGrant('sess-1', {
            status: 'grant', stunAddr: 'stun.example:3478', relayAllowed: false,
        });
        client.state('sess-1').channel.onmessage({ kind: 'open' });
        // The relay cannot carry input any more: direct must take over now,
        // not after the dwell the answerer echoed.
        expect(client.isActive('sess-1')).toBe(true);
    });

    it('a relay-denied policy flip during the dwell takes the channel now', async () => {
        const { client, calls } = makeClient({ switchDwellMs: () => 3000 });
        const round = await startRound(client, calls);
        await client.handleSignalReply(
            round.sid, round.attempt, b64({ switch_dwell_ack_ms: 3000 }), round.attemptId,
        );
        client.state('sess-1').channel.onmessage({ kind: 'open' });
        expect(client.isActive('sess-1')).toBe(false);
        client.onGrant('sess-1', {
            status: 'grant', stunAddr: 'stun.example:3478', relayAllowed: false,
        });
        expect(client.isActive('sess-1')).toBe(true);
    });
});

describe('viewer-side deadlines', () => {
    beforeEach(() => { vi.useFakeTimers(); });
    afterEach(() => { vi.useRealTimers(); });

    it('an unbounded p2p_start is abandoned by the overall round deadline', async () => {
        const { client, calls } = makeClient({
            invoke: (cmd, args) => {
                calls.invoke.push({ cmd, args });
                if (cmd === 'p2p_start') return new Promise(() => {});
                return Promise.resolve(null);
            },
        });
        client.onGrant('sess-1', { status: 'grant', stunAddr: 'stun.example:3478' });
        await vi.advanceTimersByTimeAsync(20000);
        expect(client.state('sess-1').phase).toBe('relay');
        expect(calls.invoke.some((c) => c.cmd === 'p2p_close')).toBe(true);
    });

    it('a wedged p2p_send times out into fallback + relay replay', async () => {
        const { client, calls } = makeClient({
            invoke: (cmd, args) => {
                calls.invoke.push({ cmd, args });
                if (cmd === 'p2p_start') return Promise.resolve(b64({ candidates: [] }));
                if (cmd === 'p2p_send') return new Promise(() => {});
                return Promise.resolve(null);
            },
        });
        client.onGrant('sess-1', { status: 'grant', stunAddr: 'stun.example:3478' });
        await vi.waitFor(() => expect(client.state('sess-1').phase).toBe('negotiating'));
        client.state('sess-1').channel.onmessage({ kind: 'open' });
        expect(client.isActive('sess-1')).toBe(true);

        const frame = new Uint8Array([1, 2, 3]);
        const sent = client.routeOutbound('sess-1', frame, 7);
        await vi.advanceTimersByTimeAsync(12000);
        await expect(sent).resolves.toBe(false);
        expect(client.isActive('sess-1')).toBe(false);
        // `false` hands the frame back to the caller's WS send; _fallback
        // must NOT replay that same seq itself (double-send on one socket).
        expect(calls.wsSends.some((w) => w.bytes === frame)).toBe(false);
        // The seam is still in the retained map for the ack/replay path.
        expect(client.state('sess-1').unacked.has(7)).toBe(true);

        // Until the caller's WS handoff is confirmed. proto.js calls this
        // after its own successful ws.send; from then on the retained tail
        // must not replay seq 7 on the next relay-path frame.
        client.confirmWsSent('sess-1', 7);
        expect(client.state('sess-1').unacked.has(7)).toBe(false);
        expect(client.state('sess-1').unackedBytes).toBe(0);
        const later = new Uint8Array([4, 5, 6]);
        await expect(client.routeOutbound('sess-1', later, 8)).resolves.toBe(false);
        expect(calls.wsSends.some((w) => w.bytes === frame)).toBe(false);
    });
});
