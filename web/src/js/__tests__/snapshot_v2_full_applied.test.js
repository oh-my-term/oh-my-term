import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { sha256Of, snapshotHarness } from './helpers/snapshot_v2.js';
import { trackDigests } from './helpers/webcrypto_tasks.js';

const enc = new TextEncoder();
const { P, beginFrame, chunkFrame, endFrame, makeHarness } = snapshotHarness('s-full');
const settle = trackDigests();

// A consistent full claim. Contradiction tests override one axis at a time.
function fullBegin(reqId, over = {}) {
    return beginFrame(reqId, {
        trustedBaseline: true, continuationComplete: true, attrsSupported: true,
        wrapRestorable: true, screenPoisoned: false, bodyTruncated: false,
        decoderEquivalenceVerified: true, fullEligible: true, partialReason: [],
        ...over,
    });
}

async function deliverFull(h, payload = enc.encode('hello'), over = {}) {
    const reqId = h.reqId();
    h.client.handleFrame(fullBegin(reqId, { totalLen: payload.length, bodyLen: payload.length, ...over }));
    h.client.handleFrame(chunkFrame(reqId, 0, payload, payload.length));
    h.client.handleFrame(endFrame(reqId, payload.length, 1, await sha256Of(payload)));
    await settle();
}

beforeEach(() => vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'Date'] }));
afterEach(() => {
    vi.useRealTimers();
    delete globalThis.__OMT_XTERM_UTF8_INTERIM_FIXED__;
});

describe('M5 full grant (gitea#8 receiver)', () => {
    it('applies a certified full claim with the local marker', async () => {
        globalThis.__OMT_XTERM_UTF8_INTERIM_FIXED__ = true;
        const h = makeHarness();
        h.client.markDirty('test-loss');
        h.client.request('test');
        await deliverFull(h);
        expect(h.applied).toHaveBeenCalledTimes(1);
        expect(h.partialShown).not.toHaveBeenCalled();
        expect(h.client.state).toBe('idle');
        expect(h.client.coveredGen).toBe(1);
        expect(h.client.dirtyGen).toBe(1);
    });

    it('downgrades a full claim when the local marker is absent', async () => {
        // marker deliberately absent (the pre-certification production shape)
        const h = makeHarness();
        h.client.request('test');
        await deliverFull(h);
        expect(h.applied).not.toHaveBeenCalled();
        expect(h.partialShown).toHaveBeenCalledTimes(1);
        expect(h.client.state).toBe('degraded');
        expect(h.partialShown.mock.calls[0][0].partialReason)
            .toContain('full-claim-unverified-locally');
    });

    it.each([
        { axis: 'wrapRestorable', value: false },
        { axis: 'kind', value: 2 }, // raw
    ])('rejects a full claim with contradictory $axis', ({ axis, value }) => {
        globalThis.__OMT_XTERM_UTF8_INTERIM_FIXED__ = true;
        const h = makeHarness();
        h.client.request('test');
        const reqId = h.reqId();
        h.client.handleFrame(fullBegin(reqId, { [axis]: value }));
        expect(h.client.state).not.toBe('delivering');
        expect(h.writes.length).toBe(0);
        expect(h.client.tx).toBe(null);
        expect(h.records.some(r => r.event === 'v2-begin-rejected'
            && String(r.extra?.why || '').startsWith('full-claim-contradictory'))).toBe(true);
        expect(h.term.reset).not.toHaveBeenCalled();
    });

    it('covers the claimed generation and throttles the next request for any later loss', async () => {
        globalThis.__OMT_XTERM_UTF8_INTERIM_FIXED__ = true;
        const h = makeHarness();
        h.client.markDirty('first-loss');   // dirtyGen=1
        h.client.request('test');           // claims generation 1
        h.client.markDirty('p2p-gap');      // dirtyGen=2 WHILE requested
        await deliverFull(h);
        // The delivery APPLIED the claimed generation only.
        expect(h.applied).toHaveBeenCalledTimes(1);
        expect(h.client.coveredGen).toBe(1);
        expect(h.client.dirtyGen).toBe(2);
        expect(h.client.state).toBe('dirty');
        await vi.advanceTimersByTimeAsync(499);
        expect(h.records.filter(r => r.event === 'v2-request')).toHaveLength(1);
        await vi.advanceTimersByTimeAsync(1);
        const requests = h.records.filter(r => r.event === 'v2-request');
        expect(requests.length).toBe(2);
        expect(requests[1].extra.reason).toBe('applied-remaining-dirty');
        expect(h.client.state).toBe('requested');
    });

    it('onUnfreeze wakes a freeze-held delivery immediately', async () => {
        globalThis.__OMT_XTERM_UTF8_INTERIM_FIXED__ = true;
        const h = makeHarness();
        h.entry.selectionFrozen = true;
        h.client.request('test');
        await deliverFull(h);
        // The empty-write barrier ran; the PAYLOAD write is parked on the
        // freeze gate.
        expect(h.writes.filter(w => w.length > 0).length).toBe(0);
        expect(h.client.state).toBe('delivering');
        // The user unfreezes → the gate rechecks NOW and the write lands.
        h.entry.selectionFrozen = false;
        h.client.onUnfreeze();
        await settle();
        expect(h.writes.filter(w => w.length > 0).length).toBe(1);
        expect(h.applied).toHaveBeenCalledTimes(1);
    });

    it('partition ownership: a non-empty holder prefix suppresses client-side mode injection', async () => {
        globalThis.__OMT_XTERM_UTF8_INTERIM_FIXED__ = true;
        const h = makeHarness();
        h.client.request('test');
        // The holder restores focus only. Even though the mode says alt, the prefix owns restoration.
        const prefix = enc.encode('\x1b[?1004h');
        const body = enc.encode('hi');
        const cont = enc.encode('\x1b[0;31m');
        const payload = new Uint8Array([...prefix, ...body, ...cont]);
        await deliverFull(h, payload, {
            prefixLen: prefix.length,
            bodyLen: body.length, continuationLen: cont.length,
            defaultsKnown: { value: false },
            modes: P.SnapshotModesV2.create({ activeBuffer: 2 }),
        });
        const write = h.lastWrite();
        expect(write).toEqual(payload);
        expect(write.length).toBe(payload.length); // byte-exact: no injected bytes
        expect(new TextDecoder().decode(write)).not.toContain('\x1b[?1049h');
        expect(new TextDecoder().decode(write)).not.toContain('\x1b[?2004l');
        expect(h.applied).toHaveBeenCalledTimes(1);
    });
});
