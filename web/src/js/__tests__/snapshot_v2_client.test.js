import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import {
    VIEWER, SOURCE, HOLDER_GEN, CONN_GEN, SNAP_ID, sha256Of, snapshotHarness,
} from './helpers/snapshot_v2.js';
import { trackDigests } from './helpers/webcrypto_tasks.js';

const enc = new TextEncoder();
const SID = 's-demo';
const { P, ident, beginFrame, chunkFrame, endFrame, abortFrame, makeHarness } = snapshotHarness(SID);
const settleDigests = trackDigests();

// The protocol deadlines use a controlled clock. WebCrypto still runs normally.
beforeEach(() => vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'Date'] }));
afterEach(() => vi.useRealTimers());

describe('SnapshotV2Client receiver', () => {
    it('happy path: request → BEGIN/chunks/END → one reset+payload+modes write', async () => {
        const h = makeHarness();
        expect(h.client.request('test')).toBe('v2');
        expect(h.client.state).toBe('requested');
        const reqId = h.reqId();
        const payload = enc.encode('你好\nhi');
        h.client.handleFrame(beginFrame(reqId, {
            totalLen: payload.length, bodyLen: payload.length,
            defaultsKnown: { value: false },
            modes: P.SnapshotModesV2.create({ activeBuffer: 1, mouseProtocol: 2, appCursor: true, bracketedPaste: true }),
        }));
        expect(h.client.state).toBe('delivering');
        expect(h.client.v2Confirmed).toBe(true);
        expect(h.writes.length).toBe(0); // BEGIN alone writes nothing
        h.client.handleFrame(chunkFrame(reqId, 0, payload, payload.length));
        expect(h.writes.length).toBe(0); // chunks only collect
        h.client.handleFrame(endFrame(reqId, payload.length, 1, await sha256Of(payload)));
        await settleDigests();
        expect(h.term.reset).toHaveBeenCalledTimes(1);
        expect(h.term.clear).toHaveBeenCalledOnce();
        const text = h.lastWriteText();
        expect(text).toContain('你好');
        expect(text).toContain('\x1b[?1h');       // app cursor
        expect(text).toContain('\x1b[?2004h');    // bracketed paste
        expect(text).toContain('\x1b[?1000h');    // VT200 mouse
        expect(h.client.state).toBe('degraded');  // M4: partial-shown
        expect(h.partialShown).toHaveBeenCalledTimes(1);
    });

    it('applies the device snapshot to the workspace row associated with its wire SID', async () => {
        const h = makeHarness({ sessionId: 'p_other~device~s-demo', wireSessionId: () => SID });
        h.client.request('test');
        const reqId = h.reqId();
        const payload = enc.encode('hello');
        h.client.handleFrame(beginFrame(reqId));
        h.client.handleFrame(chunkFrame(reqId, 0, payload, payload.length));
        h.client.handleFrame(endFrame(reqId, payload.length, 1, await sha256Of(payload)));
        await settleDigests();
        expect(h.term.reset).toHaveBeenCalledTimes(1);
        expect(h.lastWriteText()).toContain('hello');
    });

    it('hash mismatch fails the transaction without any reset/write', async () => {
        const h = makeHarness();
        h.client.request('test');
        const reqId = h.reqId();
        const payload = enc.encode('hello');
        h.client.handleFrame(beginFrame(reqId));
        h.client.handleFrame(chunkFrame(reqId, 0, payload, 5));
        h.client.handleFrame(endFrame(reqId, 5, 1, new Uint8Array(32).fill(0xAA)));
        await settleDigests();
        expect(h.term.reset).toHaveBeenCalledTimes(0);
        expect(h.writes.length).toBe(0);
        expect(h.client.tx).toBeNull();
    });

    it('foreign viewer transaction: no state change, no write', () => {
        const h = makeHarness();
        h.client.request('test');
        const reqId = h.reqId();
        const frame = beginFrame(reqId);
        frame._snapshotV2.identity.viewerId = new Uint8Array(32).fill(0xEE);
        h.client.handleFrame(frame);
        expect(h.client.state).toBe('requested');
        expect(h.client.tx).toBeNull();
        expect(h.client.v2Confirmed).toBe(false);
    });

    it('BEGIN with absent defaults_known wrapper rejects the transaction', () => {
        const h = makeHarness();
        h.client.request('test');
        const reqId = h.reqId();
        h.client.handleFrame(beginFrame(reqId, { defaultsKnown: null }));
        expect(h.client.tx).toBeNull();
        expect(h.client.state).not.toBe('delivering');
    });

    it('ABORT answering the pending request clears it and keeps dirty', () => {
        const h = makeHarness();
        h.client.markDirty('gap');
        h.client.request('test');
        const reqId = h.reqId();
        h.client.handleFrame(abortFrame(reqId, 'timeout'));
        expect(h.client.pending).toBeNull();
        expect(h.client.state).toBe('dirty');
        expect(h.client.tx).toBeNull();
    });

    it('wrong source_id drops the frame entirely', () => {
        const h = makeHarness();
        h.client.request('test');
        const reqId = h.reqId();
        const frame = beginFrame(reqId);
        frame._snapshotV2.identity.sourceId = new Uint8Array(32).fill(0x99);
        h.client.handleFrame(frame);
        expect(h.client.tx).toBeNull();
        expect(h.client.v2Confirmed).toBe(false);
    });

    it('a legacy fan-out never cancels our pending or poisons the capability verdict', () => {
        const h = makeHarness();
        h.client.request('test');
        const reqId = h.reqId();
        h.client.noteLegacyAnswer();
        h.client.noteLegacyAnswer();
        h.client.noteLegacyAnswer();
        expect(h.client.pending).not.toBeNull(); // pending survives fan-outs
        // and the real V2 answer still delivers:
        h.client.handleFrame(beginFrame(reqId, { totalLen: 5, bodyLen: 5 }));
        expect(h.client.state).toBe('delivering');
    });

    it('a pending request bound to a stale connGen is cancelled, not merged', () => {
        const h = makeHarness();
        h.client.request('test');
        const oldReq = h.reqId();
        // simulate a reconnect: the harness connGen flips
        const newConn = new Uint8Array(16).fill(0x23);
        h.client.deps.connGen = () => newConn;
        expect(h.client.request('after-reconnect')).toBe('v2');
        expect(h.client.pending).not.toBeNull();
        // the OLD BEGIN must not deliver (its connGen is stale)
        h.client.handleFrame(beginFrame(oldReq));
        expect(h.client.state).toBe('requested'); // not delivering
        expect(h.client.tx).toBeNull();
    });

    it('markDirty during delivery voids the transaction (late END cannot settle)', async () => {
        const h = makeHarness();
        h.client.request('test');
        const reqId = h.reqId();
        const payload = enc.encode('hello');
        h.client.handleFrame(beginFrame(reqId));
        h.client.markDirty('delivery-time-loss');
        expect(h.client.tx).toBeNull();
        h.client.handleFrame(chunkFrame(reqId, 0, payload, 5));
        h.client.handleFrame(endFrame(reqId, 5, 1, await sha256Of(payload)));
        await settleDigests();
        expect(h.writes.length).toBe(0); // nothing settled from the voided tx
    });

    it('alt-buffer transaction enters 1049 BEFORE the payload', async () => {
        const h = makeHarness();
        h.client.request('test');
        const reqId = h.reqId();
        const payload = enc.encode('alt!');
        h.client.handleFrame(beginFrame(reqId, {
            totalLen: payload.length, bodyLen: payload.length,
            defaultsKnown: { value: false },
            modes: P.SnapshotModesV2.create({ activeBuffer: 2 }),
        }));
        h.client.handleFrame(chunkFrame(reqId, 0, payload, payload.length));
        h.client.handleFrame(endFrame(reqId, payload.length, 1, await sha256Of(payload)));
        await settleDigests();
        const text = h.lastWriteText();
        const altIdx = text.indexOf('\x1b[?1049h');
        const payloadIdx = text.indexOf('alt!');
        expect(altIdx).toBeGreaterThan(-1);
        expect(payloadIdx).toBeGreaterThan(altIdx);
    });

    it('mouse NONE emits the family RESETS (final state, not set-only)', async () => {
        const h = makeHarness();
        h.client.request('test');
        const reqId = h.reqId();
        const payload = enc.encode('m');
        // true end state NONE (payload prefix lies with ?1000h — not our concern;
        // the tail must assert NONE regardless)
        h.client.handleFrame(beginFrame(reqId, {
            totalLen: payload.length, bodyLen: payload.length,
            modes: P.SnapshotModesV2.create({ activeBuffer: 1, mouseProtocol: 0 }),
        }));
        h.client.handleFrame(chunkFrame(reqId, 0, payload, payload.length));
        h.client.handleFrame(endFrame(reqId, payload.length, 1, await sha256Of(payload)));
        await settleDigests();
        const text = h.lastWriteText();
        expect(text).toContain('\x1b[?9l');
        expect(text).toContain('\x1b[?1000l');
        expect(text).toContain('\x1b[?1002l');
        expect(text).toContain('\x1b[?1003l');
        expect(text).not.toContain('\x1b[?1000h');
    });

    it('appKeypad uses ?66, not ?667', async () => {
        const h = makeHarness();
        h.client.request('test');
        const reqId = h.reqId();
        const payload = enc.encode('k');
        h.client.handleFrame(beginFrame(reqId, {
            totalLen: payload.length, bodyLen: payload.length,
            defaultsKnown: { value: false },
            modes: P.SnapshotModesV2.create({ activeBuffer: 1, appKeypad: true }),
        }));
        h.client.handleFrame(chunkFrame(reqId, 0, payload, payload.length));
        h.client.handleFrame(endFrame(reqId, payload.length, 1, await sha256Of(payload)));
        await settleDigests();
        const text = h.lastWriteText();
        expect(text).toContain('\x1b[?66h');
        expect(text).not.toContain('?667');
    });

    it('unsafe boundary / bad kind / mouse enum reject the transaction', () => {
        const h = makeHarness();
        const freshRequest = () => {
            // the attempt budget resets only on progress or
            // MANUAL refresh — chained negative probes in ONE harness
            // must use the manual exit or the budget parks them.
            expect(h.client.request('manual-refresh')).toBe('v2');
            return h.reqId();
        };
        let reqId = freshRequest();
        h.client.handleFrame(beginFrame(reqId, { safeBoundary: false, totalLen: 5, bodyLen: 5 }));
        expect(h.client.pending).toBeNull(); // reject TERMINATES the request (F12)
        expect(h.client.tx).toBeNull();
        reqId = freshRequest();
        h.client.handleFrame(beginFrame(reqId, { kind: 99, totalLen: 5, bodyLen: 5 }));
        expect(h.client.tx).toBeNull();
        reqId = freshRequest();
        h.client.handleFrame(beginFrame(reqId, {
            totalLen: 5, bodyLen: 5,
            modes: P.SnapshotModesV2.create({ activeBuffer: 1, mouseProtocol: 99 }),
        }));
        expect(h.client.tx).toBeNull();
        // defaults_known=true must contradict ANY non-default axis (full
        // conjunction, same as the holder-side validator) — not just alt.
        reqId = freshRequest();
        h.client.handleFrame(beginFrame(reqId, {
            totalLen: 5, bodyLen: 5,
            defaultsKnown: { value: true },
            modes: P.SnapshotModesV2.create({ activeBuffer: 1, appCursor: true }),
        }));
        expect(h.client.tx).toBeNull();
    });

    it('duplicated oneof members on the wire are rejected before decode is trusted', () => {
        const h = makeHarness();
        h.client.request('test');
        const reqId = h.reqId();
        const good = P.SnapshotFrameV2.encode(P.SnapshotFrameV2.create({
            version: 2, phase: 1, identity: ident(reqId),
            begin: P.SnapshotBeginV2.create({
                kind: 1, cols: 8, rows: 4, totalLen: 5, bodyLen: 5, chunkCount: 1,
                defaultsKnown: { value: true }, safeBoundary: true,
                modes: P.SnapshotModesV2.create({ activeBuffer: 1 }),
            }),
        })).finish();
        const beginBody = P.SnapshotBeginV2.encode(P.SnapshotBeginV2.create({
            kind: 2, cols: 8, rows: 4, totalLen: 5, bodyLen: 5, chunkCount: 1,
            defaultsKnown: { value: true }, safeBoundary: true,
            modes: P.SnapshotModesV2.create({ activeBuffer: 1 }),
        })).finish();
        // hand-craft: good frame bytes + a SECOND field-4 member (raw tag
        // 0x22 = field 4 / wire type 2, proper varint length prefix)
        const varint = (v) => { const out = []; do { let b = v & 0x7f; v = Math.floor(v / 128); if (v) b |= 0x80; out.push(b); } while (v); return out; };
        const lenBytes = varint(beginBody.length);
        const out = new Uint8Array(good.length + 1 + lenBytes.length + beginBody.length);
        out.set(good, 0);
        out[good.length] = 0x22;
        out.set(lenBytes, good.length + 1);
        out.set(beginBody, good.length + 1 + lenBytes.length);
        h.client.handleFrame({ _snapshotV2: P.SnapshotFrameV2.decode(out), _snapshotV2Raw: out });
        expect(h.client.tx).toBeNull(); // duplicate field 4 → rejected
    });

    it('a write superseded mid-flight still releases the app write lock', async () => {
        const h = makeHarness();
        // hold the PAYLOAD write's callback so we can supersede the tx
        // between submission and physical-drain proof (the empty drain
        // write still completes immediately)
        let gate = null;
        h.term.write = (bytes, cb) => {
            h.writes.push(new Uint8Array(bytes));
            if (bytes.length === 0) { if (cb) cb(); return; }
            gate = cb;
        };
        h.client.request('test');
        const reqId = h.reqId();
        const payload = enc.encode('hello');
        h.client.handleFrame(beginFrame(reqId));
        h.client.handleFrame(chunkFrame(reqId, 0, payload, 5));
        h.client.handleFrame(endFrame(reqId, 5, 1, await sha256Of(payload)));
        await settleDigests(); // payload write submitted, callback gated
        expect(h.entry.xtermWritePending).toBe(true);
        h.client.markDirty('supersede-mid-write'); // void the tx pre-drain
        gate(); // physical drain completes NOW
        expect(h.entry.xtermWritePending).toBeFalsy(); // barrier released anyway
        expect(h.partialShown).not.toHaveBeenCalled(); // a dead tx never settles
    });

    it('a transaction past its deadline is voided and a fresh request can proceed', async () => {
        const h = makeHarness();
        h.client.request('test');
        const reqId = h.reqId();
        h.client.handleFrame(beginFrame(reqId));
        // no chunks/END ever arrive; expire the deadline
        h.client.tx.deadlineAt = Date.now() - 1;
        h.client._txDeadline();
        expect(h.client.tx).toBeNull();
        expect(['dirty', 'idle']).toContain(h.client.state);
        // manual refresh takes a FRESH transaction
        expect(h.client.request('manual-refresh')).toBe('v2');
        expect(h.client.pending).not.toBeNull();
    });

    it('resets the mouse family before enabling the target mode', async () => {
        const h = makeHarness();
        h.client.request('test');
        const reqId = h.reqId();
        const payload = enc.encode('v');
        h.client.handleFrame(beginFrame(reqId, {
            totalLen: payload.length, bodyLen: payload.length,
            defaultsKnown: { value: false },
            modes: P.SnapshotModesV2.create({ activeBuffer: 1, mouseProtocol: 2, mouseEncoding: 1 }),
        }));
        h.client.handleFrame(chunkFrame(reqId, 0, payload, payload.length));
        h.client.handleFrame(endFrame(reqId, payload.length, 1, await sha256Of(payload)));
        await settleDigests();
        const text = h.lastWriteText();
        // VT200 target: family resets precede the set — "?1000h ?1002l"
        // would clear the protocol right after arming it.
        const setIdx = text.indexOf('\x1b[?1000h');
        const lastFamilyReset = Math.max(
            text.lastIndexOf('\x1b[?9l'),
            text.lastIndexOf('\x1b[?1000l'),
            text.lastIndexOf('\x1b[?1002l'),
            text.lastIndexOf('\x1b[?1003l'),
        );
        expect(setIdx).toBeGreaterThan(lastFamilyReset);
        // SGR encoding: same rule within the encoding family.
        const encSetIdx = text.indexOf('\x1b[?1006h');
        const lastEncReset = Math.max(text.lastIndexOf('\x1b[?1006l'), text.lastIndexOf('\x1b[?1016l'));
        expect(encSetIdx).toBeGreaterThan(lastEncReset);
    });

    it('ends a frozen transaction after 12 retries without modifying the screen or selection', async () => {
        const h = makeHarness();
        h.client.request('test');
        const reqId = h.reqId();
        const payload = enc.encode('frozen');
        h.client.handleFrame(beginFrame(reqId, { totalLen: payload.length, bodyLen: payload.length }));
        h.client.handleFrame(chunkFrame(reqId, 0, payload, payload.length));
        h.entry.selectionFrozen = true; // the user is mid-inspection
        h.client.handleFrame(endFrame(reqId, payload.length, 1, await sha256Of(payload)));
        await settleDigests();
        await vi.advanceTimersByTimeAsync(1199);
        expect(h.client.state).toBe('delivering');
        expect(h.client.tx.freezeWaits).toBe(12);
        await vi.advanceTimersByTimeAsync(1);
        expect(h.records.some(r => r.event === 'v2-deliver-freeze-hold-exhausted')).toBe(true);
        expect(h.term.reset).toHaveBeenCalledTimes(0);       // screen untouched
        // only EMPTY drain probes were ever written — no payload at all
        expect(h.writes.every((w) => w.length === 0)).toBe(true);
        expect(h.entry.selectionFrozen).toBe(true); // pause survives
        expect(h.client.tx).toBeNull();   // the transaction died instead
    });

    it('cancels the scheduled freeze retry when the transaction is invalidated', async () => {
        const h = makeHarness();
        h.client.request('test');
        const reqId = h.reqId();
        const payload = enc.encode('ghost');
        h.client.handleFrame(beginFrame(reqId, { totalLen: payload.length, bodyLen: payload.length }));
        h.client.handleFrame(chunkFrame(reqId, 0, payload, payload.length));
        h.entry.outputWatchdogPaused = true;
        h.client.handleFrame(endFrame(reqId, payload.length, 1, await sha256Of(payload)));
        await settleDigests();
        expect(h.client.state).toBe('delivering');
        expect(h.client.tx.freezeTimer).toBeTruthy();
        h.client.markDirty('void-mid-freeze'); // tx dies; retry timer must die with it
        expect(h.client.tx).toBeNull();
        expect(h.client.state).not.toBe('delivering');
        await vi.advanceTimersByTimeAsync(150); // the 100 ms retry would have fired
        expect(h.client.state).not.toBe('delivering'); // no resurrection
        expect(h.term.reset).toHaveBeenCalledTimes(0);
        expect(h.partialShown).not.toHaveBeenCalled();
        // and the manual exit still takes a FRESH request
        expect(h.client.request('manual-refresh')).toBe('v2');
    });

    it('a superseded EMPTY write releases no barrier it never armed', async () => {
        const h = makeHarness();
        h.client.request('test');
        const reqId = h.reqId();
        const payload = enc.encode('b');
        h.client.handleFrame(beginFrame(reqId, { totalLen: 1, bodyLen: 1 }));
        h.client.handleFrame(chunkFrame(reqId, 0, payload, 1));
        h.client.handleFrame(endFrame(reqId, 1, 1, await sha256Of(payload)));
        // hold the EMPTY drain write's callback (the payload write fires
        // immediately — it never gets that far in this scenario anyway)
        const gates = [];
        h.term.write = (bytes, cb) => {
            h.writes.push(new Uint8Array(bytes));
            if (bytes.length === 0) { gates.push(cb); return; }
            if (cb) cb();
        };
        await settleDigests();
        expect(gates.length).toBe(1); // our drain probe is parked
        // a DIFFERENT writer armed the shared barrier while our drain
        // probe sat in xterm's queue
        h.entry.xtermWritePending = true;
        h.client.markDirty('supersede-before-drain');
        gates[0](); // our empty-drain callback fires NOW — must NOT release
        expect(h.entry.xtermWritePending).toBe(true); // not ours to release
        expect(h.partialShown).not.toHaveBeenCalled(); // and nothing settled
    });

    it('a retransmitted END delivers exactly once', async () => {
        const h = makeHarness();
        h.client.request('test');
        const reqId = h.reqId();
        const payload = enc.encode('once');
        h.client.handleFrame(beginFrame(reqId, { totalLen: payload.length, bodyLen: payload.length }));
        h.client.handleFrame(chunkFrame(reqId, 0, payload, payload.length));
        const digest = await sha256Of(payload);
        h.client.handleFrame(endFrame(reqId, payload.length, 1, digest));
        h.client.handleFrame(endFrame(reqId, payload.length, 1, digest)); // retransmit
        await settleDigests();
        expect(h.term.reset).toHaveBeenCalledTimes(1);
        expect(h.partialShown).toHaveBeenCalledTimes(1);
    });

    it('preserves the retry budget across gaps and falls back only before V2 confirmation', async () => {
        const h = makeHarness();
        // ── phase 1: NOT yet V2-confirmed (an old holder answering legacy)
        for (let i = 0; i < 3; i += 1) {
            expect(h.client.request('attach')).toBe('v2');
            h.client.handleFrame(abortFrame(h.reqId(), 'no-capacity'));
        }
        h.client.markDirty('fresh-gap'); // a new gap must NOT reset the budget
        // X3 window (round-3 N07): unconfirmed + exhausted → the caller's
        // LEGACY compat refresh keeps working, only V2 probing stops.
        expect(h.client.request('attach')).toBe('legacy');
        // ── phase 2: confirm the capability with a real delivery (progress
        // resets the budget), then exhaust it again
        const payload = enc.encode('ok');
        expect(h.client.request('manual-refresh')).toBe('v2');
        const reqId = h.reqId();
        h.client.handleFrame(beginFrame(reqId, { totalLen: 2, bodyLen: 2 }));
        h.client.handleFrame(chunkFrame(reqId, 0, payload, 2));
        h.client.handleFrame(endFrame(reqId, 2, 1, await sha256Of(payload)));
        await settleDigests();
        expect(h.client.v2Confirmed).toBe(true);
        expect(h.client.attempts).toBe(0);
        for (let i = 0; i < 3; i += 1) {
            expect(h.client.request('attach')).toBe('v2');
            h.client.handleFrame(abortFrame(h.reqId(), 'no-capacity'));
        }
        const settles = h.partialShown.mock.calls.length;
        expect(h.client.request('attach')).toBe('v2-parked');
        expect(h.client.state).toBe('degraded');
        expect(h.client.parked).toBe(true);
        // parked SETTLES the attach lifecycle exactly once (round-3 N06):
        // nothing may keep waiting on a response that will never come
        expect(h.partialShown.mock.calls.length).toBe(settles + 1);
        expect(h.partialShown.mock.calls[h.partialShown.mock.calls.length - 1][0])
            .toMatchObject({ parked: true });
        expect(h.client.lastFailure).toBe('abort:no-capacity');
        h.client.request('attach'); // repeat: no double settle, no request
        expect(h.partialShown.mock.calls.length).toBe(settles + 1);
        const lastReq = h.reqId();
        expect(h.client.request('attach')).toBe('v2-parked');
        expect(h.reqId()).toBe(lastReq);
        // ... and the manual exit still works
        expect(h.client.request('manual-refresh')).toBe('v2');
        expect(h.reqId()).not.toBe(lastReq);
        expect(h.client.parked).toBe(false);
    });

    it('restarts a parked recovery automatically when the device returns on the same connection', () => {
        const h = makeHarness();
        h.client.v2Confirmed = true;
        for (let i = 0; i < 3; i += 1) {
            expect(h.client.request('test')).toBe('v2');
            h.client.handleFrame(abortFrame(h.reqId(), 'no-capacity'));
        }
        expect(h.client.request('backoff-retry')).toBe('v2-parked');
        const lastReq = h.reqId();
        expect(h.client.request('device-reconnected')).toBe('v2');
        expect(h.client.parked).toBe(false);
        expect(h.client.attempts).toBe(1);
        expect(h.reqId()).not.toBe(lastReq);
        h.client.dispose();
    });

    it.each([false, true])('uses one legacy refresh after a generation refusal (V2 confirmed: %s)', confirmed => {
        const h = makeHarness();
        h.client.v2Confirmed = confirmed;
        const refreshLegacy = vi.fn();
        h.client.deps.onFormatDowngrade = refreshLegacy;

        expect(h.client.request('attach')).toBe('v2');
        const requestId = h.reqId();
        h.client.handleFrame(abortFrame(new Uint8Array(16).fill(0x55), 'stale-generation'));
        expect(refreshLegacy).not.toHaveBeenCalled();
        h.client.handleFrame(abortFrame(requestId, 'stale-generation'));
        h.client.handleFrame(abortFrame(requestId, 'stale-generation'));

        expect(refreshLegacy).toHaveBeenCalledExactlyOnceWith('stale-generation');
        expect(h.client.backoffTimer).toBeNull();
        expect(h.client.pending).toBeNull();
        expect(h.client.ownsLiveOutput()).toBe(false);
        expect(h.client.request('manual-refresh')).toBe('legacy');
        h.client.noteConnectionLost();
        expect(h.client.request('attach')).toBe('v2');
        h.client.dispose();
    });

    it('recognizes a late generation refusal from the same confirmed holder', () => {
        const h = makeHarness();
        h.client.v2Confirmed = true;
        h.client.capability = { sourceId: SOURCE, holderGen: HOLDER_GEN };
        const refreshLegacy = vi.fn();
        h.client.deps.onFormatDowngrade = refreshLegacy;
        h.client.request('attach');
        const oldRequest = h.reqId();
        h.client._requestDeadline(h.client.pending);
        h.client.request('manual-refresh');
        expect(h.reqId()).not.toEqual(oldRequest);
        h.client.handleFrame(abortFrame(oldRequest, 'stale-generation'));
        expect(refreshLegacy).toHaveBeenCalledExactlyOnceWith('stale-generation');
        expect(h.client.pending).toBeNull();
        h.client.dispose();
    });

    it('a new connection resets the attempt budget', () => {
        const h = makeHarness();
        for (let i = 0; i < 3; i += 1) {
            h.client.request('attach');
            h.client.handleFrame(abortFrame(h.reqId(), 'no-capacity'));
        }
        expect(h.client.request('attach')).toBe('legacy'); // exhausted, unconfirmed
        h.client.noteConnectionLost();
        expect(h.client.lastFailure).toBeNull();
        expect(h.client.request('attach')).toBe('v2'); // fresh process on the new connection
    });

    it('after a confirmed failure, live output is held (bounded) instead of flowing', async () => {
        const h = makeHarness();
        const payload = enc.encode('hold');
        h.client.request('attach');
        const reqId = h.reqId();
        h.client.handleFrame(beginFrame(reqId, { totalLen: 4, bodyLen: 4 }));
        h.client.handleFrame(chunkFrame(reqId, 0, payload, 4));
        h.client.handleFrame(endFrame(reqId, 4, 1, await sha256Of(payload)));
        await settleDigests();
        expect(h.client.v2Confirmed).toBe(true);
        expect(h.client.ownsLiveOutput()).toBe(false); // degraded + delivered: live flows
        h.client.markDirty('gap');                      // next recovery pending
        expect(h.client.ownsLiveOutput()).toBe(true);   // gate CLOSED
        h.client.holdLive(new Uint8Array(1024).fill(1));
        h.client.holdLive(new Uint8Array(1024).fill(2));
        expect(h.client.heldLive.length).toBe(2);
        // a new BEGIN supersedes the hold entirely
        expect(h.client.request('manual-refresh')).toBe('v2');
        const req2 = h.reqId();
        h.client.handleFrame(beginFrame(req2, { totalLen: 4, bodyLen: 4 }));
        expect(h.client.heldLive.length).toBe(0);
        expect(h.client.heldLiveBytes).toBe(0);
    });

    it('noteConnectionLost voids the capability — legacy flows again until a fresh BEGIN', () => {
        const h = makeHarness();
        h.client.request('test');
        const reqId = h.reqId();
        h.client.handleFrame(beginFrame(reqId, { totalLen: 5, bodyLen: 5 }));
        expect(h.client.v2Confirmed).toBe(true);
        h.client.noteConnectionLost();
        expect(h.client.v2Confirmed).toBe(false);
        expect(h.client.capability).toBeNull();
        expect(h.client.tx).toBeNull();
        expect(h.client.pending).toBeNull();
    });

    it('cross-member oneof duplicates (END then BEGIN) are rejected by the wire scan', () => {
        const h = makeHarness();
        h.client.request('test');
        const reqId = h.reqId();
        const beginBody = P.SnapshotBeginV2.encode(P.SnapshotBeginV2.create({
            kind: 1, cols: 8, rows: 4, totalLen: 5, bodyLen: 5, chunkCount: 1,
            defaultsKnown: { value: true }, safeBoundary: true,
            modes: P.SnapshotModesV2.create({ activeBuffer: 1 }),
            partialReason: ['a', 'b'], // repeated field 13: legal twice
        })).finish();
        const endBody = P.SnapshotEndV2.encode(P.SnapshotEndV2.create({
            totalLen: 5, chunkCount: 1, sha256: new Uint8Array(32),
        })).finish();
        const varint = (v) => { const out = []; do { let b = v & 0x7f; v = Math.floor(v / 128); if (v) b |= 0x80; out.push(b); } while (v); return out; };
        const appendField = (out, tag, body) => {
            out.push(tag);
            out.push(...varint(body.length));
            out.push(...body);
        };
        // A complete legal frame (version/phase/identity/begin), then a
        // SECOND oneof member appended (field 6 = end): protobufjs keeps
        // the LAST member — decode alone says "end" — but the scan sees
        // two members of the exclusive family and rejects. The begin body
        // carries TWO partial_reason entries to prove repeated field 13
        // stays legal inside the submessage scan.
        const legal = P.SnapshotFrameV2.encode(P.SnapshotFrameV2.create({
            version: 2, phase: 1, identity: ident(reqId),
            begin: P.SnapshotBeginV2.decode(beginBody),
        })).finish();
        const out = Array.from(legal);
        appendField(out, 0x32, endBody); // field 6 (end), wire type 2
        const bytes = new Uint8Array(out);
        h.client.handleFrame({ _snapshotV2: P.SnapshotFrameV2.decode(bytes), _snapshotV2Raw: bytes });
        expect(h.client.tx).toBeNull();
        // attribution: identity matches OUR pending → the malformed answer
        // must also TERMINATE the request (round-2 R08)
        expect(h.client.pending).toBeNull();
    });

    it('a duplicate-field frame with a FOREIGN identity only drops — it never cancels our pending', () => {
        const h = makeHarness();
        h.client.request('test');
        const reqId = h.reqId();
        const legal = P.SnapshotFrameV2.encode(P.SnapshotFrameV2.create({
            version: 2, phase: 1, identity: P.SnapshotIdentityV2.create({
                sid: 'OTHER-session', viewerId: VIEWER, viewerConnGen: CONN_GEN,
                sourceId: SOURCE, holderGen: HOLDER_GEN, reqId, snapshotId: SNAP_ID(),
            }),
            begin: P.SnapshotBeginV2.create({
                kind: 1, cols: 8, rows: 4, totalLen: 5, bodyLen: 5, chunkCount: 1,
                defaultsKnown: { value: true }, safeBoundary: true,
                modes: P.SnapshotModesV2.create({ activeBuffer: 1 }),
            }),
        })).finish();
        const out = Array.from(legal);
        out.push(0x08, 0x02); // duplicate field 1 (version) varint
        const bytes = new Uint8Array(out);
        h.client.handleFrame({ _snapshotV2: P.SnapshotFrameV2.decode(bytes), _snapshotV2Raw: bytes });
        expect(h.client.pending).not.toBeNull(); // foreign malformed frame: no side effects
    });

    it('an absent viewer_id never reaches the state machine', () => {
        const h = makeHarness();
        h.client.request('test');
        const reqId = h.reqId();
        const frame = beginFrame(reqId, { totalLen: 5, bodyLen: 5 });
        frame._snapshotV2.identity.viewerId = new Uint8Array(0);
        h.client.handleFrame(frame);
        expect(h.client.tx).toBeNull();
        expect(h.client.state).toBe('requested');
    });

    it('a FIRST-attach failure (never markDirty\'d) keeps the live gate closed', () => {
        const h = makeHarness();
        h.client.request('attach');
        const reqId = h.reqId();
        h.client.handleFrame(beginFrame(reqId, { totalLen: 5, bodyLen: 5 }));
        expect(h.client.v2Confirmed).toBe(true);
        h.client.handleFrame(abortFrame(reqId, 'timeout'));
        // dirtyGen === coveredGen === 0 → state 'idle', but NOTHING was
        // safely shown yet — live must NOT flow through the gate.
        expect(h.client.state).toBe('idle');
        expect(h.client.ownsLiveOutput()).toBe(true);
        // ... until a real delivery
        expect(h.client.request('manual-refresh')).toBe('v2');
    });

    it('a single OVERSIZE chunk cannot exceed the hold cap', () => {
        const h = makeHarness();
        h.client.v2Confirmed = true;
        h.client.state = 'dirty';
        h.client.holdLive(new Uint8Array(5 * 1024 * 1024).fill(7)); // 5MiB in one chunk
        expect(h.client.heldLiveBytes).toBeLessThanOrEqual(4 * 1024 * 1024);
        expect(h.client.heldLive.length).toBe(0); // the oversize chunk itself dropped
    });

    it('a failure while confirmed schedules exactly one bounded backoff retry', async () => {
        const h = makeHarness();
        const payload = enc.encode('bk');
        h.client.request('attach');
        const reqId = h.reqId();
        h.client.handleFrame(beginFrame(reqId, { totalLen: 2, bodyLen: 2 }));
        h.client.handleFrame(chunkFrame(reqId, 0, payload, 2));
        h.client.handleFrame(endFrame(reqId, 2, 1, await sha256Of(payload)));
        await settleDigests();
        expect(h.client.v2Confirmed).toBe(true);
        expect(h.client.everDelivered).toBe(true);
        // new gap → dirty → failed recovery → backoff must be armed
        h.client.markDirty('gap');
        h.client.request('attach');
        h.client.handleFrame(abortFrame(h.reqId(), 'busy'));
        expect(h.client.backoffTimer).not.toBeNull();
        const sendsBefore = h.reqId();
        // double failure must not double-arm
        h.client.request('attach'); // merged (requested state)
        expect(h.client.backoffTimer).not.toBeNull();
        await vi.advanceTimersByTimeAsync(1100);
        expect(h.client.backoffTimer).toBeNull(); // fired
        expect(h.client.state).not.toBe('idle');  // retry in flight
        expect(h.reqId()).not.toBe(sendsBefore);
    });

    it('duplicated key fields inside CHUNK are rejected by the wire scan', () => {
        const h = makeHarness();
        h.client.request('test');
        const reqId = h.reqId();
        // craft the CHUNK SUBMESSAGE with a duplicated chunk_index — the
        // duplicate must live INSIDE field 5's body, not at the top level
        // round-5 note: chunk_index must be NON-ZERO or proto3 omits it
        // and the "duplicate" never exists on the wire (the old test
        // passed via chunk-order, not the scanner).
        const chunkBody = Array.from(P.SnapshotChunkV2.encode(
            P.SnapshotChunkV2.create({ chunkIndex: 1, totalLen: 5, data: enc.encode('hi') }),
        ).finish());
        chunkBody.push(0x08, 0x02); // second chunk_index (field 1) = 2
        const identBody = P.SnapshotIdentityV2.encode(ident(reqId)).finish();
        const varint = (v) => { const o = []; do { let b = v & 0x7f; v = Math.floor(v / 128); if (v) b |= 0x80; o.push(b); } while (v); return o; };
        const out = [0x08, 0x02, 0x10, 0x02]; // version=2, phase=CHUNK
        out.push(0x1A, ...varint(identBody.length), ...identBody);
        out.push(0x2A, ...varint(chunkBody.length), ...chunkBody); // field 5
        const bytes = new Uint8Array(out);
        h.client.handleFrame(beginFrame(reqId, { totalLen: 5, bodyLen: 5 }));
        expect(h.client.state).toBe('delivering'); // BEGIN fine
        h.client.handleFrame({ _snapshotV2: P.SnapshotFrameV2.decode(bytes), _snapshotV2Raw: bytes });
        // the malformed CHUNK is dropped by the scanner BEFORE decoding is
        // trusted: the transaction survives, the chunk never lands
        expect(h.client.tx).not.toBeNull();
        expect(h.client.tx.seenChunks).toBe(0);
        expect(h.client.state).toBe('delivering');
    });

    it('repeated UNKNOWN extension fields stay legal (forward compat)', () => {
        const h = makeHarness();
        h.client.request('test');
        const reqId = h.reqId();
        const legal = P.SnapshotFrameV2.encode(P.SnapshotFrameV2.create({
            version: 2, phase: 2, identity: ident(reqId),
            chunk: P.SnapshotChunkV2.create({ chunkIndex: 0, totalLen: 5, data: enc.encode('hi') }),
        })).finish();
        const varint = (v) => { const o = []; do { let b = v & 0x7f; v = Math.floor(v / 128); if (v) b |= 0x80; o.push(b); } while (v); return o; };
        const out = Array.from(legal);
        for (const v of [1, 2]) {
            out.push(0xC2, 0x06); // field 100, wire type 2
            out.push(...varint(2));
            out.push(0x68, 0x69); // "hi"
        }
        const bytes = new Uint8Array(out);
        // the frame must NOT be dropped as duplicate-fields: it decodes and
        // buffers (delivering state proves the scan let it through)
        h.client.handleFrame(beginFrame(reqId, { totalLen: 5, bodyLen: 5 }));
        expect(h.client.state).toBe('delivering');
        h.client.handleFrame({ _snapshotV2: P.SnapshotFrameV2.decode(bytes), _snapshotV2Raw: bytes });
        expect(h.client.state).toBe('delivering'); // chunk accepted, not dropped
        expect(h.client.tx).not.toBeNull();
    });

    it('a foreign-then-own duplicate identity never cancels our pending', () => {
        const h = makeHarness();
        h.client.request('test');
        const reqId = h.reqId();
        const ownIdent = P.SnapshotIdentityV2.encode(ident(reqId)).finish();
        const foreignIdent = P.SnapshotIdentityV2.encode(P.SnapshotIdentityV2.create({
            sid: 'OTHER', viewerId: new Uint8Array(32).fill(0xEE), viewerConnGen: CONN_GEN,
            sourceId: new Uint8Array(32).fill(0x99), holderGen: HOLDER_GEN,
            reqId, snapshotId: SNAP_ID(),
        })).finish();
        const varint = (v) => { const o = []; do { let b = v & 0x7f; v = Math.floor(v / 128); if (v) b |= 0x80; o.push(b); } while (v); return o; };
        const out = [0x08, 0x02, 0x10, 0x01]; // version=2, phase=1
        for (const body of [foreignIdent, ownIdent]) {
            out.push(0x1A, ...varint(body.length), ...body); // field 3 twice
        }
        const bytes = new Uint8Array(out);
        h.client.handleFrame({ _snapshotV2: P.SnapshotFrameV2.decode(bytes), _snapshotV2Raw: bytes });
        // protobufjs merges to the LAST identity (ours) — the dup scan must
        // not let that launder attribution: identitySeen === 2 → drop only.
        expect(h.client.pending).not.toBeNull();
        expect(h.client.tx).toBeNull();
    });

    it('chunk over the 64KiB cap fails the transaction', () => {
        const h = makeHarness();
        h.client.request('test');
        const reqId = h.reqId();
        const big = new Uint8Array(64 * 1024 + 1);
        h.client.handleFrame(beginFrame(reqId, { totalLen: big.length, bodyLen: big.length }));
        h.client.handleFrame(chunkFrame(reqId, 0, big, big.length));
        expect(h.client.tx).toBeNull();
    });

    // Before V2 is confirmed the attach lifecycle must be able to fall back to legacy.
    it('unconfirmed request deadline fires onV2Unanswered exactly once', async () => {
        const h = makeHarness();
        expect(h.client.request('test')).toBe('v2');
        await vi.advanceTimersByTimeAsync(4000);
        expect(h.unanswered).toEqual(['deadline']);
        expect(h.client.state).toBe('idle');
    });

    it('unconfirmed ABORT fires onV2Unanswered (holder refused the negotiation)', () => {
        const h = makeHarness();
        h.client.request('test');
        const reqId = h.reqId();
        h.client.handleFrame(abortFrame(reqId, 'capacity'));
        expect(h.unanswered).toEqual(['abort:capacity']);
        expect(h.client.state).toBe('idle');
    });

    it('confirmed failures never fire onV2Unanswered (backoff owns them)', async () => {
        const h = makeHarness();
        h.client.request('test');
        const reqId = h.reqId();
        const body = enc.encode('AB');
        h.client.handleFrame(beginFrame(reqId, { totalLen: 2, bodyLen: 2 }));
        h.client.handleFrame(chunkFrame(reqId, 0, body, 2));
        const digest = await sha256Of(body);
        h.client.handleFrame(endFrame(reqId, 2, 1, digest));
        await settleDigests();
        expect(h.client.everDelivered).toBe(true); // confirmed + delivered
        h.client.markDirty('p2p-gap');
        expect(h.client.request('test')).toBe('v2');
        const reqId2 = h.reqId();
        expect(String(reqId2) !== String(reqId)).toBe(true);
        h.client.handleFrame(abortFrame(reqId2, 'boundary-timeout'));
        expect(h.unanswered).toEqual([]); // backoff retry scheduled, no legacy fallback
        expect(h.client.state).not.toBe('idle');
        // Fire the backoff retry AND its request deadline: a confirmed
        // session must keep its failures to itself in every branch.
        await vi.advanceTimersByTimeAsync(6000);
        expect(h.unanswered).toEqual([]);
    });
});

// Deadline arming on the settle-aware send path (fixplan P2): the send
// queue is async — the response deadline must arm only when the transport
// ACCEPTED the frame, a drop ends the request at once, and a settle that
// never comes is bounded by a queue-wait cap (2× the response deadline).
describe('SnapshotV2Client settle-aware deadline arming', () => {
    function settleHarness() {
        let settleCb = null;
        const h = makeHarness();
        h.client.deps.sendRequest = (maxBytes, viewerId, connGen, reqId, onSettled) => {
            h.client.deps._captured = new Uint8Array(reqId);
            settleCb = onSettled;
            return true;
        };
        return { ...h, settle: (ok, why) => settleCb?.(ok, why) };
    }

    it('starts the response deadline when the transport accepts the request', async () => {
        const h = settleHarness();
        expect(h.client.request('test')).toBe('v2');
        expect(h.client.state).toBe('requested');
        // Five seconds parked in the send queue: the response deadline
        // has NOT armed yet (old behavior already failed here) and the
        // queue cap (8s) has not fired either.
        await vi.advanceTimersByTimeAsync(5000);
        expect(h.client.pending).not.toBeNull();
        h.settle(true, undefined);
        await vi.advanceTimersByTimeAsync(3900);
        expect(h.client.pending).not.toBeNull(); // inside the deadline
        await vi.advanceTimersByTimeAsync(200);
        expect(h.client.pending).toBeNull();     // deadline fired
    });

    it('settle(false) ends the request immediately (no deadline race)', async () => {
        const h = settleHarness();
        expect(h.client.request('test')).toBe('v2');
        h.settle(false, 'relay-blocked');
        expect(h.client.pending).toBeNull();
        expect(h.client.state).not.toBe('requested');
        await vi.advanceTimersByTimeAsync(10000);
        expect(h.client.pending).toBeNull(); // nothing fires later
    });

    it('a settle that never comes is bounded by the queue-wait cap', async () => {
        const h = settleHarness();
        expect(h.client.request('test')).toBe('v2');
        await vi.advanceTimersByTimeAsync(2 * 4000 + 200);
        expect(h.client.pending).toBeNull(); // queue cap aborted it
        expect(h.client.state).not.toBe('requested');
    });

    it('keeps a synchronously rejected send out of the requested state', async () => {
        const h = settleHarness();
        h.client.deps.sendRequest = (maxBytes, viewerId, connGen, reqId, onSettled) => {
            onSettled(false, 'sync-refused-by-queue'); // fires DURING send
            return true;
        };
        const attemptsBefore = h.client.attempts;
        expect(h.client.request('test')).toBe('v2'); // V2 owns recovery
        expect(h.client.state).not.toBe('requested'); // backoff stands
        expect(h.client.pending).toBeNull();
        expect(h.client.attempts).toBe(attemptsBefore); // never reached the holder
        expect(vi.getTimerCount()).toBe(0); // no queue cap left dangling
        await vi.advanceTimersByTimeAsync(2 * 4000 + 200);
        expect(h.client.state).not.toBe('requested');
    });

    it.each([false, true])('bounds confirmed recovery when every local send fails (settles: %s)', async (settles) => {
        const h = settleHarness();
        h.client.v2Confirmed = true;
        h.client.deps.sendRequest = vi.fn((maxBytes, viewerId, connGen, reqId, onSettled) => {
            if (settles) onSettled(false, 'queue-blocked');
            return settles;
        });
        expect(h.client.request('manual-refresh')).toBe('v2');
        await vi.advanceTimersByTimeAsync(15000);
        expect(h.client.deps.sendRequest).toHaveBeenCalledTimes(3);
        expect(h.partialShown).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ parked: true }));
        expect(h.client.lastFailure).toBe(settles ? 'send-failed:queue-blocked' : 'send-refused');
        expect(h.client.pending).toBeNull();
        expect(vi.getTimerCount()).toBe(0);
    });

    it('arms only the response deadline on synchronous acceptance', async () => {
        const h = settleHarness();
        h.client.deps.sendRequest = (maxBytes, viewerId, connGen, reqId, onSettled) => {
            onSettled(true, undefined); // accepted DURING send
            return true;
        };
        expect(h.client.request('test')).toBe('v2');
        expect(h.client.state).toBe('requested');
        expect(vi.getTimerCount()).toBe(1); // deadline only, no queue cap
        await vi.advanceTimersByTimeAsync(2 * 4000 + 200); // past BOTH windows
        expect(h.client.pending).toBeNull();  // deadline fired...
        expect(h.client.state).not.toBe('requested'); // ...queue cap did not double-fire
    });

    it('clears the queue cap on rejection and both timers on dispose', async () => {
        const h = settleHarness();
        expect(h.client.request('test')).toBe('v2');
        expect(vi.getTimerCount()).toBe(1); // the queue cap
        h.settle(false, 'relay-blocked');
        expect(vi.getTimerCount()).toBe(0); // cap cleared with the pending

        // Second round: dispose mid-flight clears whatever is armed.
        expect(h.client.request('test')).toBe('v2');
        const armed = vi.getTimerCount();
        expect(armed).toBeGreaterThanOrEqual(1);
        h.client.dispose();
        expect(vi.getTimerCount()).toBe(0);
    });

    // review2 N1: a request still awaiting encrypt/P2P routing at dispose
    // time — its LATE settle(true) must not re-arm the deadline timer of
    // a disposed client (zombie reference + post-dispose records).
    it('ignores late acceptance after disposal', async () => {
        const h = settleHarness();
        expect(h.client.request('test')).toBe('v2');
        h.client.dispose();
        expect(h.client.pending).toBeNull();      // pending VOIDED, not just timers
        h.settle(true, undefined);                // late acceptance after dispose
        expect(vi.getTimerCount()).toBe(0);       // no deadline re-armed
        await vi.advanceTimersByTimeAsync(2 * 4000 + 200);
        expect(vi.getTimerCount()).toBe(0);
        expect(h.client.disposed).toBe(true);
    });
});
