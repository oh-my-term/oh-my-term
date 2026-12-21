import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { chunkWriteSlices } from '../terminal_output_sanitizer.js';
import { TerminalSnapshotReplay } from '../terminal_snapshot_replay.js';
import { terminal } from './helpers/terminal.js';

function makeSettleCtx({ requested, current, pending = true }) {
    const ctx = {
        phase: 'snapshot_writing',
        suppressResize: false,
        liveOutputBuffer: [],
        record: vi.fn(),
        traceStage: vi.fn(),
        completeTrace: vi.fn(),
        _schedulePostRenderScroll: vi.fn(),
        entry: {
            sessionId: 'sess-1',
            term: { cols: current[0], rows: current[1], refresh: vi.fn() },
            rendererKind: 'dom',
            attachSnapshotRefreshFollowupPending: pending,
            attachSnapshotRequestedGeometry: requested
                ? { cols: requested[0], rows: requested[1] } : null,
            scheduler: { requestFit: vi.fn() },
            scrollState: null,
            appendLiveOutput: vi.fn(),
            app: {
                _attachDiag: vi.fn(),
                _refillSnapshotRecoveryBudget: vi.fn(),
                _scheduleAttachSnapshotRefresh: vi.fn(),
                _syncSessionLoadingVisibility: vi.fn(),
            },
        },
    };
    return ctx;
}

describe('conditional attach follow-up', () => {
    const settle = TerminalSnapshotReplay.prototype.settle;

    it('skips the second snapshot when the geometry did not move', () => {
        const ctx = makeSettleCtx({ requested: [120, 40], current: [120, 40] });
        settle.call(ctx);
        expect(ctx.entry.app._scheduleAttachSnapshotRefresh).not.toHaveBeenCalled();
        expect(ctx.entry.scheduler.requestFit).toHaveBeenCalledWith('snapshot-replay');
        expect(ctx.entry.scheduler.requestFit).not.toHaveBeenCalledWith('attach-snapshot-followup');
        expect(ctx.entry.attachSnapshotRefreshFollowupPending).toBe(false);
        expect(ctx.record).toHaveBeenCalledWith(
            'attach-snapshot-refresh', 'followup-skipped-geometry-stable', null,
            expect.objectContaining({ cols: 120, rows: 40 }),
        );
    });

    it('keeps the follow-up when the surface was resized after the request', () => {
        const ctx = makeSettleCtx({ requested: [120, 40], current: [153, 46] });
        settle.call(ctx);
        expect(ctx.entry.app._scheduleAttachSnapshotRefresh)
            .toHaveBeenCalledWith('sess-1', ctx.entry, 'attach-followup');
        expect(ctx.entry.attachSnapshotRefreshFollowupPending).toBe(false);
    });

    it('keeps the follow-up when the request geometry is unknown', () => {
        const ctx = makeSettleCtx({ requested: null, current: [120, 40] });
        settle.call(ctx);
        expect(ctx.entry.app._scheduleAttachSnapshotRefresh).toHaveBeenCalledTimes(1);
    });

    it('does nothing follow-up-wise when none was pending', () => {
        const ctx = makeSettleCtx({ requested: [120, 40], current: [153, 46], pending: false });
        settle.call(ctx);
        expect(ctx.entry.app._scheduleAttachSnapshotRefresh).not.toHaveBeenCalled();
        expect(ctx.entry.scheduler.requestFit).toHaveBeenCalledTimes(1); // replay fit only
    });
});

describe('chunked tracked write', () => {
    const writeTracked = terminal._writeTracked;

    beforeEach(() => vi.stubGlobal('window', { __omtTerminalOutput: { chunkWriteSlices } }));
    afterEach(() => vi.unstubAllGlobals());

    function makeApp(entry) {
        return {
            entry,
            _recordTerminalOperation: vi.fn(),
            _outputWatchdogAccountWrite: vi.fn(() => 0),
            _outputWatchdogLimitBytes: 8 * 1024 * 1024,
            _updateOutputWatchdogBanner: vi.fn(),
            _scheduleTerminalBottomReconcile: vi.fn(),
        };
    }

    function makeEntry(writeImpl) {
        return {
            term: { write: writeImpl },
            selectionFrozen: false,
            outputWatchdogPaused: false,
            outputWatchdogBacklogRemaining: 0,
            xtermWritePendingCount: 0,
            xtermWritePending: false,
            xtermWriteEpoch: 0,
            forceBottomRefreshOnNextWrite: false,
            scrollState: { shouldFollow: () => false },
        };
    }

    it('slices a large Uint8Array in order with <=64KiB writes', () => {
        const writes = [];
        const entry = makeEntry((chunk, cb) => { writes.push(chunk); if (cb) cb(); });
        const app = makeApp(entry);
        const payload = new Uint8Array(200 * 1024);
        for (let i = 0; i < payload.length; i++) payload[i] = i & 0xff;
        const callback = vi.fn();
        writeTracked.call(app, entry, payload, callback);

        expect(writes.length).toBeGreaterThan(1);
        for (const w of writes) expect(w.length).toBeLessThanOrEqual(64 * 1024);
        const merged = new Uint8Array(writes.reduce((n, w) => n + w.length, 0));
        let off = 0;
        for (const w of writes) { merged.set(w, off); off += w.length; }
        expect(merged.length).toBe(payload.length);
        expect(Buffer.compare(Buffer.from(merged), Buffer.from(payload))).toBe(0);
        expect(callback).toHaveBeenCalledTimes(1);
        expect(entry.xtermWritePendingCount).toBe(0);
    });

    it('queues every slice before a later write (no interleaving window)', () => {
        const queue = [];
        const entry = makeEntry((chunk, cb) => { queue.push({ chunk, cb }); });
        const app = makeApp(entry);
        const first = new Uint8Array(96 * 1024);
        first.fill(0x41);
        writeTracked.call(app, entry, first, vi.fn());
        const second = new TextEncoder().encode('B');
        writeTracked.call(app, entry, second, vi.fn());

        // Both slices of `first` are already in xterm's queue when the
        // unrelated write arrives — async chaining used to leave a hole.
        expect(queue.map((q) => q.chunk)).toEqual([...chunkWriteSlices(first), second]);
        const out = [];
        for (const item of queue) {
            out.push(item.chunk);
            if (item.cb) item.cb();
        }
        const merged = new Uint8Array(out.reduce((n, c) => n + c.length, 0));
        let off = 0;
        for (const c of out) { merged.set(c, off); off += c.length; }
        const expected = new Uint8Array(first.length + second.length);
        expected.set(first, 0);
        expected.set(second, first.length);
        expect(Buffer.compare(Buffer.from(merged), Buffer.from(expected))).toBe(0);
        expect(entry.xtermWritePendingCount).toBe(0);
    });

    it('makes progress on arbitrary binary payloads (never an empty slice)', () => {
        const writes = [];
        const entry = makeEntry((chunk, cb) => { writes.push(chunk); if (cb) cb(); });
        const app = makeApp(entry);
        // Every byte a UTF-8 continuation byte: a backward boundary search
        // without a progress guard would loop forever on empty slices.
        const payload = new Uint8Array(200 * 1024).fill(0x80);
        const callback = vi.fn();
        writeTracked.call(app, entry, payload, callback);
        expect(writes.length).toBeGreaterThan(1);
        for (const w of writes) expect(w.length).toBeGreaterThan(0);
        expect(writes.reduce((n, w) => n + w.length, 0)).toBe(payload.length);
        expect(callback).toHaveBeenCalledTimes(1);
        expect(entry.xtermWritePendingCount).toBe(0);
    });

    it('never splits a UTF-8 sequence across slices', () => {
        const writes = [];
        const entry = makeEntry((chunk, cb) => { writes.push(chunk); if (cb) cb(); });
        const app = makeApp(entry);
        // 3-byte chars so a 64KiB boundary would land mid-sequence.
        const payload = new TextEncoder().encode('中'.repeat(40000));
        writeTracked.call(app, entry, payload, vi.fn());
        // A slice boundary is clean when the FOLLOWING slice starts on a
        // lead byte (never mid-sequence). The last byte of the previous
        // slice may legitimately be a continuation byte — it completes a
        // character.
        for (const w of writes.slice(1)) {
            expect((w[0] & 0xC0)).not.toBe(0x80);
        }
    });

    it('leaves small payloads and strings as a single write', () => {
        const writes = [];
        const entry = makeEntry((chunk, cb) => { writes.push(chunk); if (cb) cb(); });
        const app = makeApp(entry);
        writeTracked.call(app, entry, new Uint8Array(1024), vi.fn());
        expect(writes).toHaveLength(1);
        const bigString = 'a'.repeat(200 * 1024);
        writeTracked.call(app, entry, bigString, vi.fn());
        expect(writes).toHaveLength(2);
        expect(writes[1]).toBe(bigString);
    });
});

describe('chunkWriteSlices boundary safety', () => {
    const cat = (slices) => {
        const out = new Uint8Array(slices.reduce((n, s) => n + s.length, 0));
        let off = 0;
        for (const s of slices) { out.set(s, off); off += s.length; }
        return out;
    };

    it('terminates for tiny chunk sizes even mid UTF-8 sequence', () => {
        // "中" == E4 B8 AD: a cut at 1 or 2 lands inside the sequence, and
        // a naive backtrack-to-offset would emit an empty slice forever.
        const payload = new TextEncoder().encode('中中中');
        for (const size of [1, 2, 3]) {
            const slices = chunkWriteSlices(payload, size);
            expect(slices.length).toBeGreaterThan(0);
            for (const s of slices) expect(s.length).toBeGreaterThan(0);
            expect(Array.from(cat(slices))).toEqual(Array.from(payload));
        }
    });

    it('falls back to the default chunk for an invalid size', () => {
        const payload = new Uint8Array(4096).fill(0x41);
        for (const size of [0, -1, 1.5, NaN]) {
            const slices = chunkWriteSlices(payload, size);
            expect(slices).toHaveLength(1);
            expect(slices[0].length).toBe(payload.length);
        }
    });
});
