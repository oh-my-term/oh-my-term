// P2pClient state-machine tests (#208): negotiation flow, the §5.1 switch
// barrier routing, unacked buffer + ack drain + 2 MiB backpressure,
// fallback-with-resend, gap/refresh and teardown invariants — all driven
// through the injected invoke bridge (no Tauri).

import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { P2pClient } from '../p2p.js';

function makeClient(overrides = {}) {
    const calls = { invoke: [], signals: [], wsSends: [], frames: [], states: [] };
    const invokeImpl = overrides.invoke || (async (cmd, args) => {
        calls.invoke.push({ cmd, args });
        return 'local-blob-b64';
    });
    const client = new P2pClient({
        invoke: invokeImpl,
        makeChannel: () => {
            const ch = { onmessage: null, sent: [] };
            ch._emit = (payload) => ch.onmessage(payload);
            return ch;
        },
        sendSignal: (sid, attempt, attemptId, blobB64) => {
            calls.signals.push({ sid, attempt, attemptId, blobB64 });
        },
        sendViaWs: (sid, bytes) => {
            calls.wsSends.push({ sid, bytes });
        },
        onFrame: (sid, bytes) => {
            calls.frames.push({ sid, bytes });
        },
        onStateChange: (sid, phase, detail) => {
            calls.states.push({ sid, phase, detail });
        },
        ...overrides.client,
    });
    return { client, calls };
}

function grantFor(client, sid, stun = 'stun.example:3478') {
    client.onGrant(sid, { status: 'grant', stunAddr: stun });
}

/** Drive an active session: grant → open channel. */
async function driveToActive(client, calls, sid = 'sess-1') {
    grantFor(client, sid);
    await vi.waitFor(() => {
        expect(calls.states.some((s) => s.phase === 'negotiating')).toBe(true);
    });
    const state = client.state(sid);
    state.channel._emit({ kind: 'open' });
    await vi.waitFor(() => {
        expect(client.isActive(sid)).toBe(true);
    });
    return state;
}

describe('P2pClient capability gate', () => {
    it('layer 1 requires the shell bit AND the invoke bridge', () => {
        const win = { __OMT_SHELL__: { p2p: true } };
        expect(P2pClient.available(win, () => {})).toBe(true);
        expect(P2pClient.available(win, null)).toBe(false);
        expect(P2pClient.available({ __OMT_SHELL__: {} }, () => {})).toBe(false);
        expect(P2pClient.available({}, () => {})).toBe(false);
    });
});

it('probes an active UDP path after a route change and leaves it active', async () => {
    const { client, calls } = makeClient();
    const state = await driveToActive(client, calls);
    state.transport = 'udp';
    const attempt = state.attemptId;
    client.onNetworkChange({ type: 'cellular' });
    expect(calls.invoke).toContainEqual({ cmd: 'p2p_check_path', args: { attempt } });
    expect(client.isActive('sess-1')).toBe(true);
    expect(calls.invoke.some(({ cmd }) => cmd === 'p2p_close')).toBe(false);
    client.closeAll();
});

describe('P2pClient negotiation', () => {
    it('grant → p2p_start → SIGNAL with the attempt correlation id', async () => {
        const { client, calls } = makeClient();
        grantFor(client, 'sess-1');
        await vi.waitFor(() => {
            expect(calls.invoke.some((c) => c.cmd === 'p2p_start')).toBe(true);
        });
        expect(calls.signals).toHaveLength(1);
        expect(calls.signals[0].sid).toBe('sess-1');
        expect(calls.signals[0].attempt).toBe(1);
        expect(calls.signals[0].attemptId).toMatch(/^p2p-/);
        const start = calls.invoke.find((c) => c.cmd === 'p2p_start');
        expect(start.args.attempt).toBe(calls.signals[0].attemptId);
        expect(start.args.stun).toBe('stun.example:3478');
    });

    it('open event flips to active; signal reply feeds p2p_signal_in', async () => {
        const { client, calls } = makeClient();
        const state = await driveToActive(client, calls);
        expect(calls.states.map((s) => s.phase)).toEqual(
            expect.arrayContaining(['negotiating', 'active']),
        );
        // Reply routing uses the same attempt id.
        const state2 = client.state('sess-1');
        expect(state2.attemptId).toBe(state.attemptId);
    });

    it('handleSignalReply invokes p2p_signal_in for the live attempt only', async () => {
        const { client, calls } = makeClient();
        grantFor(client, 'sess-1');
        await vi.waitFor(() => {
            expect(client.state('sess-1').phase).toBe('negotiating');
        });
        const attemptId = client.state('sess-1').attemptId;
        await client.handleSignalReply('sess-1', 1, 'omtc-blob-b64', attemptId);
        expect(calls.invoke.some((c) => c.cmd === 'p2p_signal_in'
            && c.args.blob === 'omtc-blob-b64')).toBe(true);
        // Stale attempt numbers are ignored.
        calls.invoke.length = 0;
        await client.handleSignalReply('sess-1', 99, 'stale', attemptId);
        expect(calls.invoke.some((c) => c.cmd === 'p2p_signal_in')).toBe(false);
    });

    // F14 (issue #15): the numeric attempt counter restarts when a closed
    // state is re-created, so a pre-close epoch reply with the SAME count
    // must be rejected on the attempt id (header.req_id), not applied to
    // the fresh endpoint.
    it('handleSignalReply rejects a same-count reply from an older epoch (req_id mismatch)', async () => {
        const { client, calls } = makeClient();
        grantFor(client, 'sess-1');
        await vi.waitFor(() => {
            expect(client.state('sess-1').phase).toBe('negotiating');
        });
        const attemptId = client.state('sess-1').attemptId;
        // Missing reqId, and a reqId from another round: both refused.
        await client.handleSignalReply('sess-1', 1, 'epoch-mismatch-blob');
        await client.handleSignalReply('sess-1', 1, 'epoch-mismatch-blob', 'p2p-deadbeef-1');
        expect(calls.invoke.some((c) => c.cmd === 'p2p_signal_in')).toBe(false);
        // The matching reqId still lands.
        await client.handleSignalReply('sess-1', 1, 'omtc-blob-b64', attemptId);
        expect(calls.invoke.some((c) => c.cmd === 'p2p_signal_in'
            && c.args.attempt === attemptId)).toBe(true);
    });

    it('deny and defer never start an attempt', () => {
        const { client, calls } = makeClient();
        client.onGrant('sess-1', { status: 'deny:p2p_mode=off', stunAddr: '' });
        client.onGrant('sess-1', { status: 'defer', stunAddr: '' });
        expect(calls.invoke).toHaveLength(0);
    });

    // Multi-node no-STUN grant: an empty hint means host-candidates only —
    // exactly one attempt, and the round must land back on relay cleanly.
    it('empty stun hint: one host-only attempt, timeout → p2p_close + relay, late Open ignored', async () => {
        vi.useFakeTimers();
        try {
            const { client, calls } = makeClient();
            client.onGrant('sess-1', { status: 'grant', stunAddr: '' });
            await vi.advanceTimersByTimeAsync(0);
            const starts = () => calls.invoke.filter((c) => c.cmd === 'p2p_start');
            expect(starts()).toHaveLength(1);
            expect(starts()[0].args.stun).toBeNull();
            expect(client.state('sess-1').phase).toBe('negotiating');

            // Re-grants within the same round never mint a second host-only
            // attempt (cross-NAT cannot succeed, churn is pure waste).
            client.onGrant('sess-1', { status: 'grant', stunAddr: '' });
            expect(starts()).toHaveLength(1);

            await vi.advanceTimersByTimeAsync(15000);
            expect(client.state('sess-1').phase).toBe('relay');
            expect(calls.invoke.some((c) => c.cmd === 'p2p_close')).toBe(true);

            // Stale-round guard: a late Open from the closed native attempt
            // must not resurrect the dead round.
            client.state('sess-1').channel._emit({ kind: 'open' });
            expect(client.state('sess-1').phase).toBe('relay');
            expect(client.isActive('sess-1')).toBe(false);
        } finally {
            vi.useRealTimers();
        }
    });
});

describe('P2pClient §5.1 switch barrier', () => {
    it('active → channel only; idle/relay → WS (route returns false)', async () => {
        const { client, calls } = makeClient();
        await driveToActive(client, calls);
        const frame = new Uint8Array([1, 2, 3]);
        const viaChannel = await client.routeOutbound('sess-1', frame, 1);
        expect(viaChannel).toBe(true);
        expect(calls.invoke.some((c) => c.cmd === 'p2p_send')).toBe(true);
        expect(calls.wsSends).toHaveLength(0);

        // Inactive session: WS.
        const viaChannel2 = await client.routeOutbound('other', frame, 1);
        expect(viaChannel2).toBe(false);
    });

    it('send error falls back and the frame goes via WS', async () => {
        const { client, calls } = makeClient({
            invoke: async (cmd) => {
                if (cmd === 'p2p_send') throw new Error('backlog');
                return 'blob';
            },
        });
        await driveToActive(client, calls);
        const frame = new Uint8Array([9, 9]);
        const viaChannel = await client.routeOutbound('sess-1', frame, 5);
        expect(viaChannel).toBe(false);
        expect(client.isActive('sess-1')).toBe(false);
        // The failed frame itself is replayed via WS by the caller (here we
        // assert only the fallback state; the barrier contract is that the
        // caller WS-sends when route returns false — pinned in proto tests).
        expect(calls.states.some((s) => s.phase === 'relay')).toBe(true);
    });
});

describe('P2pClient unacked buffer & acks', () => {
    it('ack drains unacked and releases backpressure waiters', async () => {
        const { client, calls } = makeClient();
        await driveToActive(client, calls);
        const state = client.state('sess-1');
        // Real cap (2 MiB): two 1 MiB frames fill past the 2 MiB edge on
        // the third send — that one parks until an ack drains below cap.
        const miB = new Uint8Array(1024 * 1024);
        expect(await client.routeOutbound('sess-1', miB, 1)).toBe(true);
        expect(await client.routeOutbound('sess-1', miB, 2)).toBe(true);
        const parked = client.routeOutbound('sess-1', new Uint8Array(4), 3);
        await vi.waitFor(() => {
            expect(state.drainWaiters.length).toBe(1);
        });
        // Ack seq 1 (1 MiB) → unacked back under cap → waiter released.
        client.handleAck('sess-1', 1);
        expect(await parked).toBe(true);
        expect(state.unacked.has(3)).toBe(true);
        expect(state.unacked.has(1)).toBe(false);
        expect(state.unackedBytes).toBe(1024 * 1024 + 4);
    });

    it('watermark is monotone — replayed/lower acks are ignored', async () => {
        const { client, calls } = makeClient();
        await driveToActive(client, calls);
        const state = client.state('sess-1');
        await client.routeOutbound('sess-1', new Uint8Array(2), 1);
        client.handleAck('sess-1', 1);
        expect(state.ackedSeq).toBe(1);
        client.handleAck('sess-1', 1);
        expect(state.ackedSeq).toBe(1);
    });

    // F5 (issue #15): a fallback that races a dead WS must keep its unsent
    // unacked tail instead of silently clearing it — the reconnect-settle
    // point flushes it in order (omtc's watermark dedups the re-sends).
    it('fallback with a dead WS keeps the unacked tail; replayUnackedOnWs flushes it in order', async () => {
        let wsUp = false;
        const { client, calls } = makeClient({
            invoke: async (cmd, args) => {
                calls.invoke.push({ cmd, args });
                return 'local-blob-b64';
            },
            client: {
                sendViaWs: (sid, bytes) => {
                    if (!wsUp) return false;
                    calls.wsSends.push({ sid, bytes });
                    return true;
                },
            },
        });
        const state = await driveToActive(client, calls);
        expect(await client.routeOutbound('sess-1', new Uint8Array([1]), 1)).toBe(true);
        expect(await client.routeOutbound('sess-1', new Uint8Array([2]), 2)).toBe(true);
        expect(state.unacked.size).toBe(2);
        // Channel dies with the WS down: nothing can be replayed — the
        // ordered tail must survive for the settle point.
        client.state('sess-1').channel._emit({ kind: 'failed', reason: 'ice dead' });
        await vi.waitFor(() => {
            expect(client.state('sess-1').phase).toBe('relay');
        });
        expect(calls.wsSends).toHaveLength(0);
        expect(state.unacked.size).toBe(2);
        expect(state.unackedBytes).toBe(2);
        // WS is back: flush sends in seq order and drains the buffer.
        wsUp = true;
        client.replayUnackedOnWs('sess-1');
        expect(calls.wsSends).toHaveLength(2);
        expect(Array.from(calls.wsSends[0].bytes)).toEqual([1]);
        expect(Array.from(calls.wsSends[1].bytes)).toEqual([2]);
        expect(state.unacked.size).toBe(0);
        expect(state.unackedBytes).toBe(0);
    });

    // R2 (impl review): a LATER failed negotiation round (channel died
    // before Open — wasActive=false) must not clear frames retained by an
    // earlier fallback in the same E2E epoch.
    it('a failed renegotiation keeps the earlier retained unacked tail (R2)', async () => {
        let wsUp = false;
        let spawnBroken = false;
        const { client, calls } = makeClient({
            invoke: async (cmd, args) => {
                calls.invoke.push({ cmd, args });
                if (cmd === 'p2p_start' && spawnBroken) {
                    throw new Error('spawn refused');
                }
                return 'local-blob-b64';
            },
            client: {
                sendViaWs: (sid, bytes) => {
                    if (!wsUp) return false;
                    calls.wsSends.push({ sid, bytes });
                    return true;
                },
            },
        });
        const state = await driveToActive(client, calls);
        await client.routeOutbound('sess-1', new Uint8Array([9]), 1);
        // Channel dies with the WS down: the tail is retained.
        client.state('sess-1').channel._emit({ kind: 'failed', reason: 'ice dead' });
        await vi.waitFor(() => {
            expect(client.state('sess-1').phase).toBe('relay');
        });
        expect(state.unacked.size).toBe(1);
        // A new grant round starts and its negotiation fails outright.
        spawnBroken = true;
        grantFor(client, 'sess-1');
        await vi.waitFor(() => {
            expect(client.state('sess-1').phase).toBe('relay');
        });
        expect(state.unacked.size).toBe(1, 'retained tail survives the failed round');
        // The settle point still flushes it.
        wsUp = true;
        client.replayUnackedOnWs('sess-1');
        expect(calls.wsSends).toHaveLength(1);
        expect(state.unacked.size).toBe(0);
    });

    // R2 root-cause (issue #15): with the WS relay BLOCKED the retained
    // tail has no transport until the next channel opens — the Open event
    // itself must replay it ascending over the channel (p2p_send), while
    // the frames stay in `unacked` for the contiguous ACK to retire (the
    // omtc-side gate now releases a prefix, never a max-seen jump).
    it('open replays a relay-blocked retained tail via the channel (R2 root-cause)', async () => {
        const sends = [];
        const { client, calls } = makeClient({
            invoke: async (cmd, args) => {
                calls.invoke.push({ cmd, args });
                if (cmd === 'p2p_send') sends.push(args.frame);
                return 'local-blob-b64';
            },
            client: {
                sendViaWs: () => false, // relay-blocked WS
            },
        });
        const state = await driveToActive(client, calls);
        await client.routeOutbound('sess-1', new Uint8Array([0x41]), 1);
        await client.routeOutbound('sess-1', new Uint8Array([0x42]), 2);
        sends.length = 0; // drop the live sends; the tail stays parked
        // Policy flips to relay-blocked, then the channel dies: the tail
        // is retained with no WS transport (the R5 gate).
        client.onGrant('sess-1', {
            status: 'grant', stunAddr: 'stun.example:3478', relayAllowed: false,
        });
        client.state('sess-1').channel._emit({ kind: 'failed', reason: 'ice dead' });
        await vi.waitFor(() => {
            expect(client.state('sess-1').phase).toBe('relay');
        });
        expect(state.unacked.size).toBe(2);
        // New round with the relay STILL blocked: the Open event must
        // replay the tail over the channel, ascending, without touching
        // the blocked WS.
        sends.length = 0;
        client.onGrant('sess-1', {
            status: 'grant', stunAddr: 'stun.example:3478', relayAllowed: false,
        });
        await vi.waitFor(() => {
            expect(client.state('sess-1').phase).toBe('negotiating');
        });
        client.state('sess-1').channel._emit({ kind: 'open' });
        await vi.waitFor(() => {
            expect(sends.length).toBe(2);
        });
        expect(sends[0]).toBe(P2pClient._b64encode(new Uint8Array([0x41])));
        expect(sends[1]).toBe(P2pClient._b64encode(new Uint8Array([0x42])));
        // Retired by the contiguous ACK, not by the send itself.
        expect(state.unacked.size).toBe(2);
        expect(calls.wsSends).toHaveLength(0, 'the blocked WS never carried the tail');
    });

    // verify5 #4 (issue #15): proto.js's relay-blocked drop path consumes
    // a seq with no transport — retainBlocked keeps a copy in the unacked
    // tail so the next channel's Open replay can deliver it (otherwise
    // the seq is a permanent hole on omtc's gate and the ACK stalls).
    it('retainBlocked parks a policy-dropped frame for the next channel (verify5 #4)', async () => {
        const { client } = makeClient();
        client.onGrant('sess-1', {
            status: 'grant', stunAddr: 'stun.example:3478', relayAllowed: false,
        });
        await vi.waitFor(() => {
            expect(client.state('sess-1').phase).toBe('negotiating');
        });
        const state = client.state('sess-1');
        expect(state.unacked.size).toBe(0);
        const frame = new Uint8Array([0x61, 0x62]);
        client.retainBlocked('sess-1', frame, 5);
        expect(state.unacked.size).toBe(1);
        expect(state.unacked.get(5)).toBe(frame);
        expect(state.unackedBytes).toBe(2);
        // Idempotent per seq and bounded by the same budget.
        client.retainBlocked('sess-1', frame, 5);
        expect(state.unacked.size).toBe(1);
    });

    // verify6 (issue #15): the ack's abandoned list drops the named seqs
    // from the unacked tail BY AGREEMENT — even when the watermark did
    // not move (a NACK-only tick), and even below the watermark.
    it('handleAck processes the abandoned list even on a NACK-only tick (verify6)', async () => {
        const { client, calls } = makeClient();
        const state = await driveToActive(client, calls);
        await client.routeOutbound('sess-1', new Uint8Array([1]), 1);
        await client.routeOutbound('sess-1', new Uint8Array([2]), 2);
        await client.routeOutbound('sess-1', new Uint8Array([3]), 3);
        expect(state.unacked.size).toBe(3);
        // NACK-only: watermark 0 (not moving), seq 2 abandoned.
        client.handleAck('sess-1', 0, [2]);
        expect(state.unacked.has(2)).toBe(false, 'abandoned seq dropped');
        expect(state.unacked.has(1)).toBe(true);
        expect(state.unacked.has(3)).toBe(true);
        expect(state.unackedBytes).toBe(2);
        // A NACK for an absent seq is a no-op; the drain fires waiters.
        client.handleAck('sess-1', 0, [99]);
        expect(state.unacked.size).toBe(2);
    });

    // R5 (impl review): a grant that flipped relayAllowed to false must
    // gate the flush — retained frames stay put over the blocked WS.
    it('replayUnackedOnWs honors a relay-blocked policy (R5)', async () => {
        let wsUp = true;
        const { client, calls } = makeClient({
            invoke: async (cmd, args) => {
                calls.invoke.push({ cmd, args });
                return 'local-blob-b64';
            },
            client: {
                sendViaWs: (sid, bytes) => {
                    calls.wsSends.push({ sid, bytes });
                    return wsUp;
                },
            },
        });
        const state = await driveToActive(client, calls);
        await client.routeOutbound('sess-1', new Uint8Array([7]), 1);
        // Policy flips to relay-blocked, THEN the channel dies.
        client.onGrant('sess-1', {
            status: 'grant', stunAddr: 'stun.example:3478', relayAllowed: false,
        });
        client.state('sess-1').channel._emit({ kind: 'failed', reason: 'ice dead' });
        await vi.waitFor(() => {
            expect(client.state('sess-1').phase).toBe('relay');
        });
        expect(client.wsRelayBlocked('sess-1')).toBe(true);
        const sent = calls.wsSends.length;
        client.replayUnackedOnWs('sess-1');
        expect(calls.wsSends).toHaveLength(sent, 'policy must refuse the flush');
        expect(state.unacked.size).toBe(1);
    });

    // R2/verify: the retained tail must ride the wire BEFORE the next
    // round's SIGNAL — the SIGNAL consumes a seq of the same stream, and
    // omtc's watermark would swallow an overtaken prefix.
    it('flushes the retained tail ahead of the next SIGNAL (R2 verify)', async () => {
        let wsUp = false;
        const order = [];
        const { client, calls } = makeClient({
            invoke: async (cmd, args) => {
                calls.invoke.push({ cmd, args });
                return 'local-blob-b64';
            },
            client: {
                sendSignal: (sid, attempt, attemptId, blob) => {
                    order.push('signal');
                },
                sendViaWs: (sid, bytes) => {
                    order.push('ws');
                    return wsUp;
                },
            },
        });
        const state = await driveToActive(client, calls);
        await client.routeOutbound('sess-1', new Uint8Array([1]), 1);
        await client.routeOutbound('sess-1', new Uint8Array([2]), 2);
        // WS down + channel death: the tail is retained.
        client.state('sess-1').channel._emit({ kind: 'failed', reason: 'ice dead' });
        await vi.waitFor(() => {
            expect(client.state('sess-1').phase).toBe('relay');
        });
        expect(state.unacked.size).toBe(2);
        // WS is back; a new grant round starts — its SIGNAL must come
        // AFTER the flush of the retained frames on the wire.
        wsUp = true;
        order.length = 0;
        grantFor(client, 'sess-1');
        await vi.waitFor(() => {
            expect(order).toContain('signal');
        });
        const signalIdx = order.indexOf('signal');
        expect(order.slice(0, signalIdx)).toEqual(['ws', 'ws'],
            'both retained frames must precede the SIGNAL');
        expect(state.unacked.size).toBe(0);
    });
});

describe('P2pClient fallback & teardown', () => {
    it('channel failure replays unacked frames in seq order via WS', async () => {
        const { client, calls } = makeClient();
        await driveToActive(client, calls);
        await client.routeOutbound('sess-1', new Uint8Array([0x11]), 3);
        await client.routeOutbound('sess-1', new Uint8Array([0x22]), 1);
        await client.routeOutbound('sess-1', new Uint8Array([0x33]), 2);
        client.state('sess-1').channel._emit({ kind: 'failed', reason: 'ice dead' });
        await vi.waitFor(() => {
            expect(calls.states.some((s) => s.phase === 'relay')).toBe(true);
        });
        expect(calls.wsSends.map((s) => s.bytes[0])).toEqual([0x22, 0x33, 0x11]);
        expect(calls.invoke.some((c) => c.cmd === 'p2p_close')).toBe(true);
    });

    it('relay allowlist §5: relayAllowed=false drops unacked frames instead of replaying them', async () => {
        const { client, calls } = makeClient();
        client.onGrant('sess-1', { status: 'grant', stunAddr: 'stun.example:3478', relayAllowed: false });
        await vi.waitFor(() => {
            expect(calls.states.some((s) => s.phase === 'negotiating')).toBe(true);
        });
        client.state('sess-1').channel._emit({ kind: 'open' });
        await vi.waitFor(() => {
            expect(client.isActive('sess-1')).toBe(true);
        });
        await client.routeOutbound('sess-1', new Uint8Array([0x11]), 1);
        client.state('sess-1').channel._emit({ kind: 'failed', reason: 'ice dead' });
        await vi.waitFor(() => {
            expect(calls.states.some((s) => s.phase === 'relay')).toBe(true);
        });
        // No WS replay — policy forbids the relayed fallback.
        expect(calls.wsSends).toHaveLength(0);
        // The WS send path is gated until the next grant round.
        expect(client.wsRelayBlocked('sess-1')).toBe(true);
        expect(client.wsRelayBlocked('other')).toBe(false);
    });

    it('wsRelayBlocked clears once the direct channel is re-established', async () => {
        const { client, calls } = makeClient();
        client.onGrant('sess-1', { status: 'grant', stunAddr: 'stun.example:3478', relayAllowed: false });
        await vi.waitFor(() => {
            expect(calls.states.some((s) => s.phase === 'negotiating')).toBe(true);
        });
        // Blocked while negotiating, not just after a fallback.
        expect(client.wsRelayBlocked('sess-1')).toBe(true);
        // Next grant round: direct channel comes back → the WS gate lifts.
        client.onGrant('sess-1', { status: 'grant', stunAddr: 'stun.example:3478', relayAllowed: false });
        client.state('sess-1').channel._emit({ kind: 'open' });
        await vi.waitFor(() => {
            expect(client.isActive('sess-1')).toBe(true);
        });
        expect(client.wsRelayBlocked('sess-1')).toBe(false);
    });

    it('close() tears down (teardown invariant) and further grants are inert', async () => {
        const { client, calls } = makeClient();
        await driveToActive(client, calls);
        await client.close('sess-1');
        expect(client.state('sess-1')).toBe(null);
        grantFor(client, 'sess-1');
        expect(calls.invoke.filter((c) => c.cmd === 'p2p_start')).toHaveLength(1);
    });

    it('frames on a dead attempt are not delivered', async () => {
        const { client, calls } = makeClient();
        await driveToActive(client, calls);
        const state = client.state('sess-1');
        state.channel._emit({ kind: 'frame', data: 'AAAA' });
        expect(calls.frames).toHaveLength(1);
        client.state('sess-1').channel._emit({ kind: 'failed', reason: 'x' });
        await vi.waitFor(() => {
            expect(client.isActive('sess-1')).toBe(false);
        });
        state.channel._emit({ kind: 'frame', data: 'AAAA' });
        expect(calls.frames).toHaveLength(1);
    });
});

describe('P2pClient relay-blocked notice (#215 item 2)', () => {
    it('fires once when a relay-blocked session loses the direct channel', async () => {
        const blocked = [];
        const { client, calls } = makeClient({
            client: { onRelayBlocked: (sid) => blocked.push(sid) },
        });
        client.onGrant('sess-1', { status: 'grant', stunAddr: 'stun.example:3478', relayAllowed: false });
        await vi.waitFor(() => {
            expect(client.state('sess-1').phase).toBe('negotiating');
        });
        // Input is blocked from the start of a relay-blocked negotiation —
        // the user must know why (notice once per blocked epoch).
        expect(blocked).toEqual(['sess-1']);
        client.state('sess-1').channel._emit({ kind: 'open' });
        await vi.waitFor(() => {
            expect(client.isActive('sess-1')).toBe(true);
        });
        expect(blocked).toEqual(['sess-1']);
        client.state('sess-1').channel._emit({ kind: 'failed', reason: 'ice dead' });
        await vi.waitFor(() => {
            expect(client.state('sess-1').phase).toBe('relay');
        });
        // `active` re-armed the latch, so the channel death warns again —
        // the user is input-blocked a second time and must know why.
        expect(blocked).toEqual(['sess-1', 'sess-1']);
        // Later grant rounds without a recovery do not spam the notice.
        client.onGrant('sess-1', { status: 'grant', stunAddr: 'stun.example:3478', relayAllowed: false });
        await vi.waitFor(() => {
            expect(client.state('sess-1').phase).toBe('negotiating');
        });
        expect(blocked).toEqual(['sess-1', 'sess-1']);
    });

    it('re-arms after the channel recovers, and never fires when relay is allowed', async () => {
        const blocked = [];
        const { client, calls } = makeClient({
            client: { onRelayBlocked: (sid) => blocked.push(sid) },
        });
        client.onGrant('sess-1', { status: 'grant', stunAddr: 'stun.example:3478', relayAllowed: false });
        await vi.waitFor(() => {
            expect(client.state('sess-1').phase).toBe('negotiating');
        });
        client.state('sess-1').channel._emit({ kind: 'open' });
        await vi.waitFor(() => {
            expect(client.isActive('sess-1')).toBe(true);
        });
        client.state('sess-1').channel._emit({ kind: 'failed', reason: 'ice dead' });
        await vi.waitFor(() => {
            expect(client.state('sess-1').phase).toBe('relay');
        });
        // Blocked again after the death — second notice.
        expect(blocked).toEqual(['sess-1', 'sess-1']);
        // Direct channel recovers → latch re-arms.
        client.onGrant('sess-1', { status: 'grant', stunAddr: 'stun.example:3478', relayAllowed: false });
        client.state('sess-1').channel._emit({ kind: 'open' });
        await vi.waitFor(() => {
            expect(client.isActive('sess-1')).toBe(true);
        });
        expect(blocked).toEqual(['sess-1', 'sess-1']);
        client.state('sess-1').channel._emit({ kind: 'failed', reason: 'ice dead again' });
        await vi.waitFor(() => {
            expect(client.state('sess-1').phase).toBe('relay');
        });
        // The latch re-armed on `active`, so the second death warns again.
        expect(blocked).toEqual(['sess-1', 'sess-1', 'sess-1']);
    });

    it('never fires for relay-allowed sessions or intentional close()', async () => {
        const blocked = [];
        const { client, calls } = makeClient({
            client: { onRelayBlocked: (sid) => blocked.push(sid) },
        });
        // Relay allowed: fallback to WS is the normal path, no guidance.
        await driveToActive(client, calls);
        client.state('sess-1').channel._emit({ kind: 'failed', reason: 'ice dead' });
        await vi.waitFor(() => {
            expect(client.state('sess-1').phase).toBe('relay');
        });
        expect(blocked).toHaveLength(0);
        // Grant arrives while the session sits on relay (relay still allowed
        // at that point) but the new policy forbids the fallback → exactly
        // one notice (input is now blocked); the subsequent close() adds none.
        client.onGrant('sess-1', { status: 'grant', stunAddr: 'stun.example:3478', relayAllowed: false });
        await vi.waitFor(() => {
            expect(client.state('sess-1').phase).toBe('negotiating');
        });
        expect(blocked).toEqual(['sess-1']);
        await client.close('sess-1');
        expect(blocked).toEqual(['sess-1']);
    });
});

// ---------------------------------------------------------------------------
// Instability pin & probe ladder (2026-09-20, carrier CGNAT fallback): two
// short-lived channels pin the session to the relay; the pin survives
// close()/state deletion; a probe past the deadline re-negotiates and its
// failure advances the ladder; a channel alive past STABLE_LIFE_MS clears
// the history. Driven with fake timers (Date.now + setTimeout both faked).
// ---------------------------------------------------------------------------
describe('P2pClient instability pin & probe ladder', () => {
    afterEach(() => {
        vi.useRealTimers();
    });

    async function shortLivedActive(client, calls, sid = 'sess-1') {
        const state = await driveToActive(client, calls, sid);
        state.channel._emit({ kind: 'failed', reason: 'ice dead' });
        await vi.waitFor(() => {
            expect(client.state(sid).phase).toBe('relay');
        });
    }

    it('two short-lived channels pin the session; one does not', async () => {
        vi.useFakeTimers();
        vi.setSystemTime(1_000_000);
        const { client, calls } = makeClient();
        await shortLivedActive(client, calls);
        expect(client.isUnstable('sess-1')).toBe(false);
        await shortLivedActive(client, calls);
        expect(client.isUnstable('sess-1')).toBe(true);
        expect(client.probeDueAt('sess-1')).toBeGreaterThan(Date.now());
        const pin = calls.states.find((s) => typeof s.detail === 'string'
            && s.detail.startsWith('unstable-pinned'));
        expect(pin).toBeTruthy();
    });

    it('a grant inside the cooldown does not negotiate', async () => {
        vi.useFakeTimers();
        vi.setSystemTime(1_000_000);
        const { client, calls } = makeClient();
        await shortLivedActive(client, calls);
        await shortLivedActive(client, calls);
        const negotiateCount = calls.states.filter((s) => s.phase === 'negotiating').length;
        grantFor(client, 'sess-1');
        await vi.advanceTimersByTimeAsync(50);
        expect(calls.states.filter((s) => s.phase === 'negotiating').length)
            .toBe(negotiateCount);
    });

    it('the pin survives close() — the policy outlives transport deletion', async () => {
        vi.useFakeTimers();
        vi.setSystemTime(1_000_000);
        const { client, calls } = makeClient();
        await shortLivedActive(client, calls);
        await shortLivedActive(client, calls);
        await client.close('sess-1');
        expect(client.state('sess-1')).toBe(null);
        expect(client.isUnstable('sess-1')).toBe(true);
        client.disposePolicy('sess-1');
        expect(client.isUnstable('sess-1')).toBe(false);
    });

    it('an intentional close() is not a short-life failure', async () => {
        vi.useFakeTimers();
        vi.setSystemTime(1_000_000);
        const { client, calls } = makeClient();
        await driveToActive(client, calls);
        await client.close('sess-1');
        expect(client.isUnstable('sess-1')).toBe(false);
    });

    it('a channel alive past STABLE_LIFE_MS fires onStableResumed and clears the pin', async () => {
        vi.useFakeTimers();
        vi.setSystemTime(1_000_000);
        const resumed = [];
        const { client, calls } = makeClient({
            client: { onStableResumed: (sid) => resumed.push(sid) },
        });
        await shortLivedActive(client, calls);
        await shortLivedActive(client, calls);
        expect(client.isUnstable('sess-1')).toBe(true);
        await vi.advanceTimersByTimeAsync(15 * 60_000); // cooldown expires
        const state = await driveToActive(client, calls);
        await vi.advanceTimersByTimeAsync(91_000);      // stable proof
        expect(resumed).toEqual(['sess-1']);
        expect(client.isUnstable('sess-1')).toBe(false);
    });

    it('a probe that never opens advances the ladder and keeps scheduling', async () => {
        vi.useFakeTimers();
        vi.setSystemTime(1_000_000);
        const { client, calls } = makeClient();
        await shortLivedActive(client, calls);
        await shortLivedActive(client, calls);
        const firstDue = client.probeDueAt('sess-1');
        vi.setSystemTime(firstDue + 1);                 // deadline passed
        grantFor(client, 'sess-1');                     // the probe round
        await vi.waitFor(() => {
            expect(calls.states.some((s) => s.phase === 'negotiating')).toBe(true);
        });
        await vi.advanceTimersByTimeAsync(16_000);      // NEGOTIATE_TIMEOUT
        expect(client.state('sess-1').phase).toBe('relay');
        expect(client.probeDueAt('sess-1')).toBeGreaterThan(firstDue);
        const detail = calls.states.find((s) => typeof s.detail === 'string'
            && s.detail.startsWith('probe-no-channel'));
        expect(detail).toBeTruthy();
    });

    it('relay-blocked sessions climb the SHORT ladder (30s first step)', async () => {
        vi.useFakeTimers();
        vi.setSystemTime(1_000_000);
        const { client, calls } = makeClient();
        const shortActive = async () => {
            client.onGrant('sess-1', { status: 'grant', stunAddr: 'stun.example:3478', relayAllowed: false });
            await vi.waitFor(() => {
                expect(calls.states.some((s) => s.phase === 'negotiating')).toBe(true);
            });
            client.state('sess-1').channel._emit({ kind: 'open' });
            await vi.waitFor(() => expect(client.isActive('sess-1')).toBe(true));
            client.state('sess-1').channel._emit({ kind: 'failed', reason: 'ice dead' });
            await vi.waitFor(() => expect(client.state('sess-1').phase).toBe('relay'));
        };
        await shortActive();
        await shortActive();
        expect(client.isUnstable('sess-1')).toBe(true);
        // short ladder: 30s — NOT the 15min relay-available step
        expect(client.probeDueAt('sess-1') - Date.now()).toBeLessThan(60_000);
    });

    it('a stale channel event cannot pin or unpin the next round', async () => {
        vi.useFakeTimers();
        vi.setSystemTime(1_000_000);
        const { client, calls } = makeClient();
        const s1 = await driveToActive(client, calls);
        const oldCh = s1.channel;
        oldCh._emit({ kind: 'failed', reason: 'ice dead' });
        await vi.waitFor(() => expect(client.state('sess-1').phase).toBe('relay'));
        // start a new round; the OLD channel's late events must be no-ops
        // (the state's .channel has since been swapped — hold the old ref)
        grantFor(client, 'sess-1');
        await vi.waitFor(() => {
            expect(client.state('sess-1').phase).toBe('negotiating');
        });
        oldCh._emit({ kind: 'failed', reason: 'stale' });
        expect(client.state('sess-1').phase).toBe('negotiating');
    });
});

describe('P2pClient instability acceptance trajectories (codex round-2)', () => {
    afterEach(() => {
        vi.useRealTimers();
    });

    async function shortLivedActive(client, calls, sid = 'sess-1') {
        const state = await driveToActive(client, calls, sid);
        state.channel._emit({ kind: 'failed', reason: 'ice dead' });
        await vi.waitFor(() => {
            expect(client.state(sid).phase).toBe('relay');
        });
    }

    it('two never-opened negotiations also pin (CGNAT cannot punch at all)', async () => {
        vi.useFakeTimers();
        vi.setSystemTime(1_000_000);
        const { client, calls } = makeClient();
        // round 1: negotiate → timeout (abandon)
        grantFor(client, 'sess-1');
        await vi.waitFor(() => {
            expect(calls.states.some((s) => s.phase === 'negotiating')).toBe(true);
        });
        await vi.advanceTimersByTimeAsync(16_000);
        expect(client.isUnstable('sess-1')).toBe(false);
        // round 2 (budget allows): negotiate → native failed event
        client.reopen('sess-1');
        grantFor(client, 'sess-1');
        await vi.waitFor(() => {
            expect(calls.states.filter((s) => s.phase === 'negotiating').length).toBe(2);
        });
        client.state('sess-1').channel._emit({ kind: 'failed', reason: 'ice dead' });
        await vi.waitFor(() => expect(client.state('sess-1').phase).toBe('relay'));
        expect(client.isUnstable('sess-1')).toBe(true);
        expect(calls.states.some((s) => typeof s.detail === 'string'
            && s.detail.startsWith('unstable-pinned'))).toBe(true);
    });

    it('a late p2p_start result after close() cannot resurrect or pollute', async () => {
        vi.useFakeTimers();
        vi.setSystemTime(1_000_000);
        let releaseStart;
        const gate = new Promise((r) => { releaseStart = r; });
        const { client, calls } = makeClient({
            invoke: async (cmd) => {
                if (cmd === 'p2p_start') await gate;
                return 'local-blob-b64';
            },
        });
        grantFor(client, 'sess-1');
        await vi.waitFor(() => {
            expect(calls.states.some((s) => s.phase === 'negotiating')).toBe(true);
        });
        await client.close('sess-1');
        client.disposePolicy('sess-1');
        const signalsBefore = calls.signals.length;
        releaseStart();                       // the stale invoke resolves now
        await vi.advanceTimersByTimeAsync(1_000);
        // No SIGNAL went out, no state events, no policy resurrected.
        expect(calls.signals.length).toBe(signalsBefore);
        expect(client.isUnstable('sess-1')).toBe(false);
        expect(client.state('sess-1')).toBe(null);
    });

    it('a relay-allowed→blocked flip tightens a live cooldown and notifies', async () => {
        vi.useFakeTimers();
        vi.setSystemTime(1_000_000);
        const { client, calls } = makeClient();
        await shortLivedActive(client, calls);
        await shortLivedActive(client, calls);
        const longDue = client.probeDueAt('sess-1');
        // (waitFor advances the fake clock a little — allow that epsilon)
        expect(longDue - Date.now()).toBeGreaterThan(14 * 60_000);
        // the admin flips the user to relay-blocked; the next grant lands
        // while the cooldown is still running
        client.onGrant('sess-1', { status: 'deny:policy', stunAddr: '', relayAllowed: false });
        expect(client.probeDueAt('sess-1') - Date.now()).toBeLessThan(60_000);
        expect(calls.states.some((s) => s.detail === 'probe-scheduled')).toBe(true);
    });

    // codex round-3 #1: a stale p2p_start rejection must not kill the
    // successor round — the catch validates against the START-TIME id.
    it('a late p2p_start rejection cannot kill the next active round', async () => {
        vi.useFakeTimers();
        vi.setSystemTime(1_000_000);
        let rejectStart;
        const gate = new Promise((_, rej) => { rejectStart = rej; });
        let startCalls = 0;
        const { client, calls } = makeClient({
            invoke: async (cmd) => {
                if (cmd === 'p2p_start') {
                    startCalls += 1;
                    if (startCalls === 1) await gate; // round 1 hangs
                }
                return 'local-blob-b64';
            },
        });
        // round 1: start pending → native failed kills the round
        grantFor(client, 'sess-1');
        await vi.waitFor(() => {
            expect(calls.states.some((s) => s.phase === 'negotiating')).toBe(true);
        });
        client.state('sess-1').channel._emit({ kind: 'failed', reason: 'ice dead' });
        await vi.waitFor(() => expect(client.state('sess-1').phase).toBe('relay'));
        // round 2: fresh grant → opens fine
        client.reopen('sess-1');
        grantFor(client, 'sess-1');
        await vi.waitFor(() => {
            expect(calls.states.filter((s) => s.phase === 'negotiating').length).toBe(2);
        });
        client.state('sess-1').channel._emit({ kind: 'open' });
        await vi.waitFor(() => expect(client.isActive('sess-1')).toBe(true));
        // NOW the stale round-1 start rejects: the successor must survive
        rejectStart(new Error('native driver died'));
        await vi.advanceTimersByTimeAsync(1_000);
        expect(client.isActive('sess-1')).toBe(true);
        expect(client.isUnstable('sess-1')).toBe(false); // one failure only
    });

    // codex round-3 #2: _fallback invalidates the round id, so a late
    // start SUCCESS is inert — no stale SIGNAL, no second failure count.
    it('a late p2p_start success after a same-round failure is inert', async () => {
        vi.useFakeTimers();
        vi.setSystemTime(1_000_000);
        let releaseStart;
        const gate = new Promise((r) => { releaseStart = r; });
        const { client, calls } = makeClient({
            invoke: async (cmd) => {
                if (cmd === 'p2p_start') await gate;
                return 'local-blob-b64';
            },
        });
        grantFor(client, 'sess-1');
        await vi.waitFor(() => {
            expect(calls.states.some((s) => s.phase === 'negotiating')).toBe(true);
        });
        // native failed on the live round → fallback (relay, ONE shortFail)
        client.state('sess-1').channel._emit({ kind: 'failed', reason: 'ice dead' });
        await vi.waitFor(() => expect(client.state('sess-1').phase).toBe('relay'));
        const signalsBefore = calls.signals.length;
        releaseStart();                       // the stale invoke resolves now
        await vi.advanceTimersByTimeAsync(20_000); // past NEGOTIATE_TIMEOUT
        expect(calls.signals.length).toBe(signalsBefore); // no stale SIGNAL
        expect(client.state('sess-1').phase).toBe('relay');
        expect(client.isUnstable('sess-1')).toBe(false); // counted ONCE
    });

    // codex round-4: makeChannel throwing outside the try used to strand
    // the session in negotiating (the state gate then blocks every grant).
    it('a channel-creation failure settles the round, not strands negotiating', async () => {
        vi.useFakeTimers();
        vi.setSystemTime(1_000_000);
        const { client, calls } = makeClient({
            client: { makeChannel: () => { throw new Error('ipc channel gone'); } },
        });
        grantFor(client, 'sess-1');
        await vi.advanceTimersByTimeAsync(50);
        expect(client.state('sess-1').phase).toBe('relay');
        expect(client.isUnstable('sess-1')).toBe(false); // one shortFail only
        // the state gate is open again — a later round may negotiate
        client.reopen('sess-1');
        grantFor(client, 'sess-1');
        await vi.advanceTimersByTimeAsync(50);
        expect(client.state('sess-1').phase).toBe('relay'); // settled again, not stuck
    });

    // codex round-4 leftover: a native failure landing while the negotiate
    // awaiter is parked waiting for Open — the round must settle cleanly
    // (fallback resolves the parked promise instead of stranding it).
    it('a native failure while waiting for Open settles the round cleanly', async () => {
        vi.useFakeTimers();
        vi.setSystemTime(1_000_000);
        const { client, calls } = makeClient();
        grantFor(client, 'sess-1');
        await vi.waitFor(() => expect(calls.signals).toHaveLength(1));
        client.state('sess-1').channel._emit({ kind: 'failed', reason: 'ice dead' });
        await vi.waitFor(() => expect(client.state('sess-1').phase).toBe('relay'));
        // nothing stranded: the next round negotiates and signals fine
        client.reopen('sess-1');
        grantFor(client, 'sess-1');
        await vi.waitFor(() => expect(calls.signals.length).toBe(2));
    });
});
