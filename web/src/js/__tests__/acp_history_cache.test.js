import { describe, it, expect, afterEach } from 'vitest';
import { IDBFactory, IDBKeyRange } from 'fake-indexeddb';
import {
    AcpHistoryCache,
    acpHistoryEncodeRow,
    acpHistoryDecodeRow,
} from '../acp_history_cache.js';

if (!globalThis.IDBKeyRange) globalThis.IDBKeyRange = IDBKeyRange;

function makeEnvelope(seq, event) {
    return { v: 1, seq, ts: 1700000000000 + seq, event };
}

describe('AcpHistoryCache v4: metadata-only folded events, per-message compression, eviction, and clean wipe', () => {
    const caches = [];

    afterEach(async () => {
        while (caches.length) {
            await caches.pop().close();
        }
    });

    it('compresses long per-message payloads and round-trips cleanly', async () => {
        const longText = '```rust\nfn main() {\n    println!("hello world");\n}\n```\n'.repeat(40);
        const env = makeEnvelope(1, { type: 'agent_message_chunk', turn_id: 't1', text: longText });
        const rawBytes = new TextEncoder().encode(JSON.stringify(env)).byteLength;

        const row = await acpHistoryEncodeRow(env);
        expect(row.v).toBe(2);
        expect(row.seq).toBe(1);
        expect(row.c).toBe(1); // deflate-raw via CompressionStream
        expect(row.b.byteLength).toBeLessThan(rawBytes / 3);

        const decoded = await acpHistoryDecodeRow(row);
        expect(decoded).toEqual(env);
    });

    it('stores only metadata for folded tool/thought events by default and fetches details only via saveDetails', async () => {
        const idb = new IDBFactory();
        const cache = new AcpHistoryCache(idb);
        caches.push(cache);

        const hugeOutput = 'line of tool output repeated\n'.repeat(500);
        const hugeThought = 'deep reasoning trace repeated\n'.repeat(500);
        const events = [
            makeEnvelope(1, { type: 'user_message', turn_id: 't1', text: 'Run build' }),
            makeEnvelope(2, { type: 'agent_thought_chunk', turn_id: 't1', text: hugeThought }),
            makeEnvelope(3, {
                type: 'tool_call',
                turn_id: 't1',
                tool_call_id: 'tc-1',
                title: 'cargo test',
                kind: 'execute',
                status: 'completed',
                raw_input: { command: 'cargo test' },
                raw_output: hugeOutput,
            }),
            makeEnvelope(4, { type: 'agent_message_chunk', turn_id: 't1', text: 'Build passed.' }),
        ];

        const checkpoint = await cache.subscriptionCheckpoint('s-1');
        expect(checkpoint).toBeNull();
        const saved = await cache.confirmSubscription('s-1', checkpoint, {
            historyEpoch: 'ep-1',
            historyFloor: 1,
            lastSeq: 4,
            events,
        });
        expect(saved.cacheIssue).toBeUndefined();
        expect(saved.missingRanges).toEqual([]);
        expect(saved.missingDetails).toEqual([]);

        // Default save must NOT persist folded thought/tool details in `details` store
        const detailsBefore = await cache.loadDetails('s-1', 'ep-1', [2, 3]);
        expect(detailsBefore).toEqual([]);

        // Summary metadata is persisted and marked detail_deferred
        const loaded = await cache.load('s-1');
        expect(loaded.events.map(e => e.seq)).toEqual([1, 2, 3, 4]);
        expect(loaded.events[1].event).toEqual({
            detail_deferred: true,
            type: 'agent_thought_chunk',
            turn_id: 't1',
        });
        expect(loaded.events[2].event).toEqual({
            detail_deferred: true,
            type: 'tool_call',
            turn_id: 't1',
            tool_call_id: 'tc-1',
            title: 'cargo test',
            kind: 'execute',
            status: 'completed',
        });

        // Explicit on-demand detail save works and compresses details
        await cache.saveDetails('s-1', 'ep-1', [events[2]]);
        const detailsAfter = await cache.loadDetails('s-1', 'ep-1', [3]);
        expect(detailsAfter).toHaveLength(1);
        expect(detailsAfter[0].event.raw_output).toBe(hugeOutput);
    });

    it('preserves an initial write failure until the missing record arrives', async () => {
        const cache = new AcpHistoryCache(new IDBFactory());
        caches.push(cache);
        const row = seq => makeEnvelope(seq, { type: 'user_message', text: String(seq) });
        const id = 'partial';
        const record = { historyEpoch: 'a', historyFloor: 1, lastSeq: 2 };
        const missingRanges = [{ from: 1, to: 1 }];
        await cache.confirmSubscription(id, null, { ...record, events: [row(2)], missingRanges });
        expect((await cache.load(id)).missingRanges).toEqual(missingRanges);
        await cache.save(id, { ...record, events: [row(1)] });
        expect((await cache.load(id)).missingRanges).toEqual([]);
    });

    it('rolls forward by evicting old details and oldest summaries instead of blocking new messages', async () => {
        const idb = new IDBFactory();
        const cache = new AcpHistoryCache(idb, null, { maxBytes: 900 });
        caches.push(cache);

        const cp = await cache.subscriptionCheckpoint('s-roll');
        const initial = [];
        for (let seq = 1; seq <= 8; seq++) {
            initial.push(makeEnvelope(seq, {
                type: 'user_message',
                turn_id: `t${seq}`,
                text: `unique-msg-${seq}-${Math.sin(seq).toFixed(8)}`,
            }));
        }
        const first = await cache.confirmSubscription('s-roll', cp, {
            historyEpoch: 'ep-roll',
            historyFloor: 1,
            lastSeq: 8,
            events: initial,
        });
        expect(first.cacheIssue).toBeUndefined();
        expect(first.missingRanges).toEqual([]);

        const newer = [];
        for (let seq = 9; seq <= 20; seq++) {
            newer.push(makeEnvelope(seq, {
                type: 'user_message',
                turn_id: `t${seq}`,
                text: `newer-msg-${seq}-${Math.cos(seq).toFixed(8)}`,
            }));
        }
        const second = await cache.save('s-roll', {
            historyEpoch: 'ep-roll',
            historyFloor: 1,
            lastSeq: 20,
            events: newer,
        });
        expect(second.cacheIssue).toBeUndefined();
        expect(second.missingRanges).toEqual([]);
        expect(second.localFloor).toBeGreaterThan(1);

        const loaded = await cache.load('s-roll');
        expect(loaded.lastSeq).toBe(20);
        expect(loaded.events.at(-1).seq).toBe(20);
        expect(loaded.events[0].seq).toBe(second.localFloor);
    });

    it('evicts the oldest session when reaching maxSessions', async () => {
        const idb = new IDBFactory();
        const cache = new AcpHistoryCache(idb, null, { maxSessions: 2 });
        caches.push(cache);

        for (let i = 1; i <= 3; i++) {
            const sid = `sess-${i}`;
            const cp = await cache.subscriptionCheckpoint(sid);
            const res = await cache.confirmSubscription(sid, cp, {
                historyEpoch: `ep-${i}`,
                historyFloor: 1,
                lastSeq: 1,
                updatedAt: 1000 * i,
                events: [makeEnvelope(1, { type: 'user_message', turn_id: 't1', text: `hi ${i}` })],
            });
            expect(res.error).toBeUndefined();
        }
        expect(await cache.load('sess-1')).toBeNull();
        expect((await cache.load('sess-2'))?.lastSeq).toBe(1);
        expect((await cache.load('sess-3'))?.lastSeq).toBe(1);
    });

    it('wipes legacy v3 database on upgrade to v4 so the client cleanly re-syncs from omtc', async () => {
        const idb = new IDBFactory();
        await new Promise((resolve, reject) => {
            const req = idb.open('omt_acp_history_v1', 3);
            req.onupgradeneeded = () => {
                const db = req.result;
                const heads = db.createObjectStore('heads', { keyPath: 'sessionId' });
                heads.createIndex('updatedAt', 'updatedAt');
                for (const name of ['summaries', 'details', 'sizes', 'sessions']) {
                    db.createObjectStore(name);
                }
            };
            req.onsuccess = () => {
                const db = req.result;
                const tx = db.transaction(['heads', 'summaries'], 'readwrite');
                tx.objectStore('heads').put({
                    sessionId: 'legacy-s',
                    historyEpoch: 'ep-old',
                    storageEpoch: 'ep-old',
                    lastSeq: 1,
                    count: 1,
                    bytes: 100,
                    updatedAt: 1,
                });
                tx.objectStore('summaries').put(makeEnvelope(1, { type: 'user_message', text: 'old' }), ['legacy-s', 'ep-old', 1]);
                tx.oncomplete = () => { db.close(); resolve(); };
                tx.onerror = () => reject(tx.error);
            };
            req.onerror = () => reject(req.error);
        });

        const cache = new AcpHistoryCache(idb);
        caches.push(cache);
        expect(await cache.load('legacy-s')).toBeNull();
        expect(await cache.subscriptionCheckpoint('legacy-s')).toBeNull();
    });

    it('evicts cached details before summaries and never evicts summaries for an oversized detail', async () => {
        const idb = new IDBFactory();
        const cache = new AcpHistoryCache(idb, null, { maxBytes: 1200 });
        caches.push(cache);

        const cp = await cache.subscriptionCheckpoint('s-det');
        const toolDetail = makeEnvelope(2, {
            type: 'tool_call',
            turn_id: 't1',
            tool_call_id: 'tc-2',
            title: 'read',
            status: 'completed',
            raw_output: Array.from({ length: 40 }, (_, i) => `k${i}=${Math.sin(i + 1).toFixed(6)}`).join(' '),
        });
        await cache.confirmSubscription('s-det', cp, {
            historyEpoch: 'ep-d',
            historyFloor: 1,
            lastSeq: 3,
            events: [
                makeEnvelope(1, { type: 'user_message', turn_id: 't1', text: 'first' }),
                toolDetail,
                makeEnvelope(3, { type: 'agent_message_chunk', turn_id: 't1', text: 'done' }),
            ],
        });
        await cache.saveDetails('s-det', 'ep-d', [toolDetail]);
        expect((await cache.loadDetails('s-det', 'ep-d', [2])).length).toBe(1);

        // Save more summaries until detail at seq 2 must be reclaimed while keeping seq 1..3 summaries intact
        const more = [];
        for (let seq = 4; seq <= 10; seq++) {
            more.push(makeEnvelope(seq, {
                type: 'user_message',
                turn_id: `t${seq}`,
                text: `msg-${seq}-${Math.cos(seq).toFixed(8)}`,
            }));
        }
        const saved = await cache.save('s-det', {
            historyEpoch: 'ep-d',
            historyFloor: 1,
            lastSeq: 10,
            events: more,
        });
        expect(saved.cacheIssue).toBeUndefined();
        expect(saved.localFloor).toBe(1);
        expect(await cache.loadDetails('s-det', 'ep-d', [2])).toEqual([]);

        // Attempting to cache an oversized detail must never evict summaries or set cacheIssue
        const giantDetail = makeEnvelope(2, {
            type: 'tool_call',
            turn_id: 't1',
            tool_call_id: 'tc-2',
            title: 'read',
            status: 'completed',
            raw_output: Array.from({ length: 400 }, (_, i) => `v${i}=${Math.sin(i * 1.7).toFixed(9)}`).join(';'),
        });
        const detRes = await cache.saveDetails('s-det', 'ep-d', [giantDetail]);
        expect(detRes.cacheIssue).toBeUndefined();
        expect(detRes.localFloor).toBe(1);
        const loaded = await cache.load('s-det');
        expect(loaded.events.map(e => e.seq)).toEqual([1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);
    });

    it('supports paging via loadPreviousSegment, exportArchives, and wipes corrupt rows automatically', async () => {
        const idb = new IDBFactory();
        const cache = new AcpHistoryCache(idb);
        caches.push(cache);

        const cp = await cache.subscriptionCheckpoint('s-page');
        const events = [
            makeEnvelope(1, { type: 'user_message', turn_id: 't1', text: 'A'.repeat(300) }),
            makeEnvelope(2, { type: 'agent_message_chunk', turn_id: 't1', text: 'B'.repeat(300) }),
            makeEnvelope(3, { type: 'user_message', turn_id: 't2', text: 'C'.repeat(300) }),
            makeEnvelope(4, { type: 'agent_message_chunk', turn_id: 't2', text: 'D'.repeat(300) }),
        ];
        await cache.confirmSubscription('s-page', cp, {
            historyEpoch: 'ep-p',
            historyFloor: 1,
            lastSeq: 4,
            events,
        });

        const seg = await cache.loadPreviousSegment('s-page', 'ep-p', 4, 2);
        expect(seg.gap).toBeNull();
        expect(seg.events.map(e => e.seq)).toEqual([2, 3]);
        expect(seg.events[0].event.text).toBe('B'.repeat(300));

        const exported = await cache.exportArchives('s-page', true);
        expect(exported.archives).toHaveLength(1);
        expect(exported.archives[0].events.map(e => e.seq)).toEqual([1, 2, 3, 4]);

        // Corrupt a stored row directly in IndexedDB and verify load wipes the session cleanly
        const db = await cache._open();
        await new Promise((resolve, reject) => {
            const tx = db.transaction(['summaries'], 'readwrite');
            tx.objectStore('summaries').put({ v: 2, seq: 4, c: 99, b: new Uint8Array([1, 2, 3]) }, ['s-page', 'ep-p', 4]);
            tx.oncomplete = resolve;
            tx.onerror = () => reject(tx.error);
        });
        expect(await cache.load('s-page')).toBeNull();
        expect(await cache.subscriptionCheckpoint('s-page')).toBeNull();
    });

    it('reclaims summaries in batches with headroom without full-table sizes scans and keeps load() readonly', async () => {
        const idb = new IDBFactory();
        const cache = new AcpHistoryCache(idb, null, { maxBytes: 12 * 1024 });
        caches.push(cache);

        const cp = await cache.subscriptionCheckpoint('s-fast-evict');
        const seed = [];
        for (let seq = 1; seq <= 140; seq++) {
            seed.push(makeEnvelope(seq, { type: 'agent_message_chunk', turn_id: 't1', text: `c${seq}` }));
        }
        await cache.confirmSubscription('s-fast-evict', cp, {
            historyEpoch: 'ep-fe',
            historyFloor: 1,
            lastSeq: 140,
            events: seed,
        });

        const txModes = [];
        let reclaimCalls = 0;
        const origReclaim = cache._reclaimSpace.bind(cache);
        cache._reclaimSpace = function(...args) {
            reclaimCalls++;
            return origReclaim(...args);
        };
        const origTx = cache._db.transaction.bind(cache._db);
        cache._db.transaction = function(stores, mode) {
            txModes.push({ stores, mode });
            return origTx(stores, mode);
        };

        // Saving a full 96-event page over the cap must reclaim in a handful of batched headroom passes, NOT 96 per-event scans.
        const page = [];
        for (let seq = 141; seq <= 236; seq++) {
            page.push(makeEnvelope(seq, { type: 'agent_message_chunk', turn_id: 't2', text: `n${seq}` }));
        }
        const saved = await cache.save('s-fast-evict', {
            historyEpoch: 'ep-fe',
            historyFloor: 1,
            lastSeq: 236,
            events: page,
        });
        expect(saved.cacheIssue).toBeUndefined();
        expect(saved.localFloor).toBeGreaterThan(1);
        expect(reclaimCalls).toBeLessThanOrEqual(8);

        // load() must open a readonly transaction (never an exclusive readwrite lock).
        txModes.length = 0;
        const loaded = await cache.load('s-fast-evict');
        expect(loaded?.lastSeq).toBe(236);
        expect(txModes.every(t => t.mode === 'readonly')).toBe(true);
    });
});
