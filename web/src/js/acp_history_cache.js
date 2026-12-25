const ACP_HISTORY_DB_NAME = 'omt_acp_history_v1';
const ACP_HISTORY_DB_VERSION = 4;
const ACP_HISTORY_RECORD_VERSION = 2;
const ACP_HISTORY_MAX_SESSIONS = 64;
const ACP_HISTORY_MAX_BYTES = 16 * 1024 * 1024;
const ACP_HISTORY_COMPRESS_MIN_BYTES = 160;
const ACP_HISTORY_CODEC_RAW = 0;
const ACP_HISTORY_CODEC_DEFLATE_RAW = 1;
const ACP_HISTORY_CODEC_LZ4 = 2;
export const ACP_HISTORY_PAGE_SIZE = 96;

const _acpHistoryEncoder = new TextEncoder();
const _acpHistoryDecoder = new TextDecoder();

export function acpHistoryMissing(ranges = [], missing = [], saved = []) {
    const merged = [];
    for (const range of [...ranges, ...missing.map(seq => ({ from: seq, to: seq }))].sort((a, b) => a.from - b.from)) {
        const last = merged.at(-1);
        if (last && range.from <= last.to + 1) last.to = Math.max(last.to, range.to);
        else merged.push({ ...range });
    }
    const stored = [...new Set(saved)].sort((a, b) => a - b);
    const remaining = [];
    for (const { from, to } of merged) {
        let first = from;
        for (const seq of stored) {
            if (seq < first) continue;
            if (seq > to) break;
            if (seq > first) remaining.push({ from: first, to: seq - 1 });
            first = seq + 1;
        }
        if (first <= to) remaining.push({ from: first, to });
    }
    return remaining;
}

export function acpHistorySummary(envelope) {
    const event = envelope.event;
    if (event.detail_expired) return envelope;
    if (event.type !== 'tool_call' && event.type !== 'tool_call_update'
        && event.type !== 'agent_thought_chunk') return envelope;
    const summary = { detail_deferred: true };
    for (const key of ['type', 'turn_id', 'tool_call_id', 'title', 'kind', 'status', 'timestamp_unknown']) {
        if (key in event) summary[key] = event[key];
    }
    // 提问卡直接用输入生成选项，不能等展开详情后才显示。
    const input = event.raw_input;
    const purpose = event.tool_summary || input?.toolSummary || input?.description;
    if (typeof purpose === 'string') summary.tool_summary = purpose.slice(0, 256);
    if (Array.isArray(input?.questions)
        || (typeof input?.question === 'string' && Array.isArray(input.options))) {
        summary.interactive = true;
        summary.raw_input = input;
    }
    return { ...envelope, event: summary };
}

async function acpHistoryTransformBytes(stream, bytes) {
    const writer = stream.writable.getWriter();
    const writeDone = writer.write(bytes).then(() => writer.close());
    const reader = stream.readable.getReader();
    const chunks = [];
    let total = 0;
    while (true) {
        const { done, value } = await reader.read();
        if (done) break;
        chunks.push(value);
        total += value.byteLength;
    }
    await writeDone;
    const out = new Uint8Array(total);
    let offset = 0;
    for (const chunk of chunks) {
        out.set(chunk, offset);
        offset += chunk.byteLength;
    }
    return out;
}

function acpHistoryBytesView(value) {
    if (value instanceof Uint8Array) return value;
    if (ArrayBuffer.isView(value)) return new Uint8Array(value.buffer, value.byteOffset, value.byteLength);
    if (value instanceof ArrayBuffer) return new Uint8Array(value);
    return null;
}

export async function acpHistoryEncodeRow(envelope) {
    const raw = _acpHistoryEncoder.encode(JSON.stringify(envelope));
    let codec = ACP_HISTORY_CODEC_RAW;
    let payload = raw;
    if (raw.byteLength >= ACP_HISTORY_COMPRESS_MIN_BYTES) {
        let compressed = null;
        let candidateCodec = ACP_HISTORY_CODEC_RAW;
        if (typeof globalThis.CompressionStream === 'function') {
            try {
                compressed = await acpHistoryTransformBytes(new globalThis.CompressionStream('deflate-raw'), raw);
                candidateCodec = ACP_HISTORY_CODEC_DEFLATE_RAW;
            } catch {}
        }
        if (!compressed && typeof globalThis.LZ4?.compress === 'function') {
            try {
                compressed = globalThis.LZ4.compress(raw);
                candidateCodec = ACP_HISTORY_CODEC_LZ4;
            } catch {}
        }
        if (compressed && compressed.byteLength < raw.byteLength) {
            codec = candidateCodec;
            payload = compressed;
        }
    }
    return {
        v: ACP_HISTORY_RECORD_VERSION,
        seq: envelope.seq,
        c: codec,
        b: payload,
    };
}

export async function acpHistoryDecodeRow(row) {
    if (!row || row.v !== ACP_HISTORY_RECORD_VERSION) {
        throw new Error('incompatible_cache_row');
    }
    const bytes = acpHistoryBytesView(row.b);
    if (!bytes) throw new Error('incompatible_cache_row');
    let raw;
    if (row.c === ACP_HISTORY_CODEC_RAW) {
        raw = bytes;
    } else if (row.c === ACP_HISTORY_CODEC_DEFLATE_RAW) {
        if (typeof globalThis.DecompressionStream !== 'function') {
            throw new Error('unsupported_cache_codec');
        }
        raw = await acpHistoryTransformBytes(new globalThis.DecompressionStream('deflate-raw'), bytes);
    } else if (row.c === ACP_HISTORY_CODEC_LZ4) {
        if (typeof globalThis.LZ4?.decompress !== 'function') {
            throw new Error('unsupported_cache_codec');
        }
        raw = globalThis.LZ4.decompress(bytes);
    } else {
        throw new Error('unsupported_cache_codec');
    }
    const envelope = JSON.parse(_acpHistoryDecoder.decode(raw));
    if (!envelope || typeof envelope !== 'object' || typeof envelope.event?.type !== 'string') {
        throw new Error('corrupt_cache_row');
    }
    return envelope;
}

function acpHistoryRequest(request) {
    return new Promise((resolve, reject) => {
        request.onsuccess = () => resolve(request.result);
        request.onerror = () => reject(request.error);
    });
}

function acpHistoryKey(head, seq) {
    return head.storageEpoch ? [head.sessionId, head.storageEpoch, seq] : [head.sessionId, seq];
}

function acpHistoryRange(head, from, to) {
    return IDBKeyRange.bound(acpHistoryKey(head, from), acpHistoryKey(head, to));
}

function acpHistoryCheckpoint(candidate, currentEpoch) {
    if (typeof candidate?.epoch === 'string' && candidate.epoch && candidate.epoch !== currentEpoch
        && Number.isSafeInteger(candidate.first) && Number.isSafeInteger(candidate.through)
        && candidate.first > 0 && candidate.first <= candidate.through) return candidate;
    return null;
}

function acpHistoryHeadCompatible(head) {
    return Boolean(head && head.formatVersion === ACP_HISTORY_RECORD_VERSION);
}

export class AcpHistoryCache {
    constructor(idbFactory = null, onWipe = null, options = {}) {
        this._onWipe = onWipe;
        this._idb = idbFactory ?? globalThis.indexedDB;
        this._maxBytes = Number.isSafeInteger(options.maxBytes) && options.maxBytes > 0
            ? options.maxBytes
            : ACP_HISTORY_MAX_BYTES;
        this._maxSessions = Number.isSafeInteger(options.maxSessions) && options.maxSessions > 0
            ? options.maxSessions
            : ACP_HISTORY_MAX_SESSIONS;
        this._dbPromise = null;
        this._db = null;
        this._pending = new Set();
    }

    _open() {
        if (!this._idb) return Promise.resolve(null);
        if (this._dbPromise) return this._dbPromise;
        this._dbPromise = new Promise((resolve) => {
            const req = this._idb.open(ACP_HISTORY_DB_NAME, ACP_HISTORY_DB_VERSION);
            req.onupgradeneeded = (ev) => {
                const db = req.result;
                // 旧版未压缩或全量缓存的库直接清空重建，客户端打开会话时从 omtc 重新拉取。
                if (ev.oldVersion < ACP_HISTORY_DB_VERSION) {
                    for (const name of Array.from(db.objectStoreNames)) {
                        db.deleteObjectStore(name);
                    }
                }
                if (!db.objectStoreNames.contains('heads')) {
                    const heads = db.createObjectStore('heads', { keyPath: 'sessionId' });
                    heads.createIndex('updatedAt', 'updatedAt');
                }
                for (const name of ['summaries', 'details', 'sizes']) {
                    if (!db.objectStoreNames.contains(name)) db.createObjectStore(name);
                }
            };
            let blocked = false;
            req.onerror = req.onblocked = () => {
                blocked = true;
                this._dbPromise = null;
                resolve(null);
            };
            req.onsuccess = () => {
                const db = req.result;
                if (blocked) return db.close();
                this._db = db;
                db.onversionchange = (ev) => {
                    db.close();
                    if (this._db === db) {
                        this._db = null;
                        this._dbPromise = null;
                    }
                    if (ev.newVersion === null) this._onWipe?.();
                };
                resolve(db);
            };
        });
        return this._dbPromise;
    }

    async close() {
        const db = this._db || await this._dbPromise?.catch(() => null);
        this._db = null;
        this._dbPromise = null;
        await Promise.allSettled(this._pending);
        db?.close();
    }

    // 同一会话的读取、去重、写入共用一个事务，其他标签页也遵守这个顺序。
    _run(stores, mode, fallback, operation) {
        const task = this._open().then(async db => {
            if (!db) return fallback;
            const tx = db.transaction(stores || Array.from(db.objectStoreNames), mode);
            const committed = new Promise(resolve => {
                tx.oncomplete = () => resolve(true);
                tx.onabort = () => resolve(false);
            });
            try {
                const result = await operation(tx);
                return await committed ? result : fallback;
            } catch {
                try { tx.abort(); } catch {}
                return fallback;
            }
        }).catch(() => fallback);
        this._pending.add(task);
        task.then(() => this._pending.delete(task));
        return task;
    }

    async migrateLegacy(sessionId) {
        return this.archiveState(sessionId);
    }

    async _archiveState(tx, sessionId, head) {
        if (!acpHistoryHeadCompatible(head)) {
            return { legacyArchive: false, cacheAvailable: false, archiveAvailable: false, archiveIncomplete: false };
        }
        return {
            legacyArchive: false,
            cacheAvailable: Boolean(head.count),
            archiveAvailable: Boolean(head.archives?.length || head.archiveOmissions),
            archiveIncomplete: Boolean(head.archiveOmissions
                || head.archives?.some(archive => archive.missingRanges?.length)),
        };
    }

    async archiveState(sessionId) {
        return this._run(['heads'], 'readonly', null, async tx => {
            const head = await acpHistoryRequest(tx.objectStore('heads').get(sessionId));
            return this._archiveState(tx, sessionId, head);
        });
    }

    async _pageRaw(tx, head, end, limit) {
        if (!Number.isSafeInteger(end) || end < 1 || !Number.isSafeInteger(limit) || limit <= 0) return [];
        const range = acpHistoryRange(head, Math.max(1, end - limit + 1), end);
        const rows = await acpHistoryRequest(tx.objectStore('summaries').getAll(range));
        // 只交付紧邻游标的一段，缺口留给远端补齐。
        let start = rows.length;
        while (start && rows[start - 1]?.seq === end) {
            start--;
            end--;
        }
        return rows.slice(start);
    }

    async _decodeRowsOrWipe(sessionId, rows) {
        try {
            return await Promise.all(rows.map(acpHistoryDecodeRow));
        } catch {
            await this.remove(sessionId);
            return null;
        }
    }

    async load(sessionId) {
        if (!sessionId) return null;
        const db = await this._open();
        if (!db) return null;
        const stores = ['heads', 'summaries'];
        const read = async (tx, touch) => {
            const heads = tx.objectStore('heads');
            const head = await acpHistoryRequest(heads.get(sessionId));
            if (!head) return null;
            if (!acpHistoryHeadCompatible(head)) return { incompatible: true };
            const archive = await this._archiveState(tx, sessionId, head);
            if (touch) heads.put({ ...head, updatedAt: Date.now() });
            const { historyEpoch, lastSeq, historyFloor, localFloor, unsavedThrough, missingRanges, missingDetails } = head;
            const cacheIssue = head.bytes + (head.archiveBytes || 0) > this._maxBytes ? 'capacity' : head.cacheIssue;
            const rawEvents = await this._pageRaw(tx, head, lastSeq, ACP_HISTORY_PAGE_SIZE);
            return { sessionId, historyEpoch, lastSeq, historyFloor, localFloor, unsavedThrough, cacheIssue,
                missingRanges, missingDetails, ...archive, rawEvents };
        };
        const result = await this._run(stores, 'readonly', null, tx => read(tx, false));
        if (!result) return null;
        if (result.incompatible) {
            await this.remove(sessionId);
            return null;
        }
        const events = await this._decodeRowsOrWipe(sessionId, result.rawEvents);
        if (!events) return null;
        const { rawEvents: _, ...meta } = result;
        return { ...meta, events };
    }

    async loadBefore(sessionId, historyEpoch, beforeSeq, limit) {
        const { events, gap } = await this.loadPreviousSegment(sessionId, historyEpoch, beforeSeq, limit);
        return gap ? [] : events;
    }

    async loadPreviousSegment(sessionId, historyEpoch, beforeSeq, limit) {
        const empty = { events: [], localFloor: 0, gap: null };
        if (!Number.isSafeInteger(beforeSeq) || beforeSeq <= 1) return empty;
        const raw = await this._run(['heads', 'summaries'], 'readonly', empty, async tx => {
            const head = await acpHistoryRequest(tx.objectStore('heads').get(sessionId));
            if (!head) return empty;
            if (!acpHistoryHeadCompatible(head)) return { incompatible: true };
            if (head.historyEpoch !== historyEpoch) return empty;
            const store = tx.objectStore('summaries');
            const range = acpHistoryRange(head, 1, beforeSeq - 1);
            const last = await acpHistoryRequest(store.openKeyCursor(range, 'prev'));
            if (!last) return empty;
            const end = last.key.at(-1);
            const rawEvents = await this._pageRaw(tx, head, end, limit);
            const gap = end < beforeSeq - 1 ? { from: end + 1, to: beforeSeq - 1 } : null;
            return { rawEvents, localFloor: head.localFloor, gap };
        });
        if (raw.incompatible) {
            await this.remove(sessionId);
            return empty;
        }
        if (!raw.rawEvents?.length) return { events: [], localFloor: raw.localFloor || 0, gap: raw.gap || null };
        const events = await this._decodeRowsOrWipe(sessionId, raw.rawEvents);
        if (!events) return empty;
        return { events, localFloor: raw.localFloor, gap: raw.gap };
    }

    async loadDetails(sessionId, historyEpoch, seqs) {
        const raw = await this._run(['heads', 'details'], 'readonly', null, async tx => {
            const head = await acpHistoryRequest(tx.objectStore('heads').get(sessionId));
            if (!head) return [];
            if (!acpHistoryHeadCompatible(head)) return { incompatible: true };
            if (head.historyEpoch !== historyEpoch) return [];
            const store = tx.objectStore('details');
            const keys = [...new Set(seqs)].sort((a, b) => a - b);
            const rows = await Promise.all(keys.map(seq => acpHistoryRequest(store.get(acpHistoryKey(head, seq)))));
            return rows.filter(Boolean);
        });
        if (!raw) return [];
        if (raw.incompatible) {
            await this.remove(sessionId);
            return [];
        }
        if (!raw.length) return [];
        const decoded = await this._decodeRowsOrWipe(sessionId, raw);
        return decoded || [];
    }

    async subscriptionCheckpoint(sessionId) {
        const res = await this._run(['heads'], 'readonly', undefined, async tx => {
            const head = await acpHistoryRequest(tx.objectStore('heads').get(sessionId));
            if (!head) return null;
            if (!acpHistoryHeadCompatible(head)) return { incompatible: true };
            return { epoch: head.historyEpoch, revision: head.revision };
        });
        if (res?.incompatible) {
            await this.remove(sessionId);
            return null;
        }
        return res;
    }

    // 压缩在打开 IndexedDB 事务前完成，避免异步 CompressionStream 导致事务自动提交。
    async _prepareRows(record, detailsOnly) {
        const rows = record.events.filter(row => row?.event && Number.isSafeInteger(row.seq)
            && row.seq > 0 && (!record.lastSeq || row.seq <= record.lastSeq));
        return Promise.all(rows.map(async envelope => {
            const summaryEnv = acpHistorySummary(envelope);
            if (detailsOnly) {
                if (!summaryEnv.event.detail_deferred || envelope.event.detail_deferred) {
                    return { seq: envelope.seq, detailRow: null, detailBytes: 0 };
                }
                const detailRow = await acpHistoryEncodeRow(envelope);
                return { seq: envelope.seq, detailRow, detailBytes: detailRow.b.byteLength };
            }
            const summaryRow = await acpHistoryEncodeRow(summaryEnv);
            return { seq: envelope.seq, summaryRow, summaryBytes: summaryRow.b.byteLength };
        }));
    }

    async confirmSubscription(sessionId, checkpoint, record) {
        if (!sessionId || !record?.historyEpoch || !Array.isArray(record.events)) return false;
        const prepared = await this._prepareRows(record, false);
        return this._run(null, 'readwrite', { error: 'storage' }, async tx => {
            let previous = await acpHistoryRequest(tx.objectStore('heads').get(sessionId));
            if (previous && !acpHistoryHeadCompatible(previous)) {
                this._delete(tx, sessionId);
                previous = null;
            }
            if (previous?.historyEpoch === record.historyEpoch) return this._merge(tx, previous, record, false, prepared);
            if (checkpoint === undefined || (previous
                ? checkpoint?.epoch !== previous.historyEpoch || checkpoint.revision !== previous.revision
                : checkpoint !== null)) return false;
            if (previous?.previousEpoch === record.historyEpoch || previous?.retiredEpochs?.includes(record.historyEpoch)
                || previous?.archives?.some(archive => archive.historyEpoch === record.historyEpoch)) return false;

            const head = await this._newHead(tx, sessionId, record.historyEpoch, previous);
            if (!head) return { error: 'capacity' };
            const restored = acpHistoryCheckpoint(record.restoredHistory, record.historyEpoch);
            await this._carryForward(tx, head, previous, restored?.through <= record.lastSeq ? restored : null);
            head.archiveOmissions ||= Boolean(record.previousCacheIncomplete);
            return this._merge(tx, head, record, false, prepared);
        });
    }

    async save(sessionId, record) {
        if (!sessionId || !record?.historyEpoch || !Array.isArray(record.events)) return false;
        return this._save(sessionId, { ...record, events: record.events.slice() }, false);
    }

    async saveDetails(sessionId, historyEpoch, envelopes) {
        if (!sessionId || !historyEpoch || !Array.isArray(envelopes)) return false;
        return this._save(sessionId, { historyEpoch, events: envelopes.slice() }, true);
    }

    async _save(sessionId, record, detailsOnly) {
        const prepared = await this._prepareRows(record, detailsOnly);
        return this._run(null, 'readwrite', { error: 'storage' }, async tx => {
            const head = await acpHistoryRequest(tx.objectStore('heads').get(sessionId));
            if (head && !acpHistoryHeadCompatible(head)) {
                this._delete(tx, sessionId);
                return false;
            }
            if (head?.historyEpoch !== record.historyEpoch) return false;
            return this._merge(tx, head, record, detailsOnly, prepared);
        });
    }

    async _evictOldestSessions(tx, keepSessionId) {
        const heads = tx.objectStore('heads');
        let count = await acpHistoryRequest(heads.count());
        if (count < this._maxSessions) return true;
        const index = heads.index('updatedAt');
        return new Promise((resolve, reject) => {
            const req = index.openCursor(null, 'next');
            req.onerror = () => reject(req.error);
            req.onsuccess = () => {
                const cursor = req.result;
                if (!cursor || count < this._maxSessions) {
                    resolve(count < this._maxSessions);
                    return;
                }
                const sid = cursor.value?.sessionId;
                if (sid && sid !== keepSessionId) {
                    this._delete(tx, sid);
                    count--;
                }
                cursor.continue();
            };
        });
    }

    async _newHead(tx, sessionId, historyEpoch, previous) {
        if (!previous && !(await this._evictOldestSessions(tx, sessionId))) return null;
        const revision = Array.from(crypto.getRandomValues(new Uint32Array(4))).join('-');
        return {
            formatVersion: ACP_HISTORY_RECORD_VERSION,
            sessionId, historyEpoch, revision, previousEpoch: previous?.historyEpoch, storageEpoch: historyEpoch,
            lastSeq: 0, historyFloor: 0, localFloor: 0, count: 0, bytes: 0, archives: [], archiveBytes: 0,
        };
    }

    async _carryForward(tx, head, previous, restored) {
        if (!previous) return;
        head.retiredEpochs = [...new Set([...(previous.retiredEpochs || []), previous.previousEpoch,
            previous.historyEpoch].filter(Boolean))].slice(-16);
        head.archiveOmissions = previous.archiveOmissions;
        const sources = [...(previous.archives || []), previous];
        for (const source of sources) {
            let { bytes, missingRanges, missingDetails } = source;
            if (source.historyEpoch === restored?.epoch) {
                const range = acpHistoryRange(source, restored.first, restored.through);
                const moved = {};
                for (const name of ['summaries', 'details', 'sizes']) {
                    const store = tx.objectStore(name);
                    moved[name] = await acpHistoryRequest(store.getAll(range));
                    for (const row of moved[name]) store.put(row, acpHistoryKey(head, row.seq));
                    store.delete(range);
                }
                for (const row of moved.sizes) {
                    const length = row.summary + row.detail;
                    bytes -= length;
                    head.bytes += length;
                    head.count++;
                    head.lastSeq = row.seq;
                    head.localFloor ||= row.seq;
                }
                const split = (ranges = []) => {
                    const inside = [];
                    const outside = [];
                    for (const { from, to } of ranges) {
                        if (from < restored.first) outside.push({ from, to: Math.min(to, restored.first - 1) });
                        if (to > restored.through) outside.push({ from: Math.max(from, restored.through + 1), to });
                        const first = Math.max(from, restored.first);
                        const last = Math.min(to, restored.through);
                        if (first <= last) inside.push({ from: first, to: last });
                    }
                    return [inside, outside];
                };
                [head.missingRanges, missingRanges] = split(missingRanges);
                [head.missingDetails, missingDetails] = split(missingDetails);
            }
            if (bytes > 0) {
                head.archives.push({ sessionId: previous.sessionId, historyEpoch: source.historyEpoch,
                    storageEpoch: source.storageEpoch, bytes, missingRanges, missingDetails });
                head.archiveBytes += bytes;
            } else {
                head.archiveOmissions ||= Boolean(missingRanges?.length || missingDetails?.length);
            }
        }
    }

    // 空间不足时按成本从低到高回收：先清理可选详情，再淘汰旧 epoch 归档，最后按批次水位滚动淘汰最旧摘要。
    async _reclaimSpace(tx, head, stored, needed, targetSeq, allowSummaryEvict) {
        let space = Math.max(0, this._maxBytes - head.bytes - (head.archiveBytes || 0));
        if (space >= needed) return space;
        const sizes = tx.objectStore('sizes');
        const details = tx.objectStore('details');
        const summaries = tx.objectStore('summaries');

        // 只查 details 索引本身（0 条详情时 O(1) 返回），绝不扫描全表 sizes。
        const detailRange = acpHistoryRange(head, 1, Infinity);
        const detailKeys = await acpHistoryRequest(details.getAllKeys(detailRange));
        if (detailKeys.length) {
            for (const key of detailKeys) {
                if (space >= needed) break;
                const seq = key.at(-1);
                if (seq === targetSeq) continue;
                const row = stored.get(seq) || await acpHistoryRequest(sizes.get(key));
                details.delete(key);
                if (row && row.detail > 0) {
                    const updated = { seq: row.seq, summary: row.summary, detail: 0 };
                    sizes.put(updated, key);
                    if (stored.has(row.seq)) stored.set(row.seq, updated);
                    head.bytes = Math.max(0, head.bytes - row.detail);
                    space = Math.max(0, this._maxBytes - head.bytes - (head.archiveBytes || 0));
                }
            }
        }
        if (space >= needed || !allowSummaryEvict) return space;

        while (space < needed && head.archives?.length) {
            const archive = head.archives.shift();
            const range = acpHistoryRange(archive, 1, Infinity);
            summaries.delete(range);
            details.delete(range);
            sizes.delete(range);
            head.archiveBytes = Math.max(0, (head.archiveBytes || 0) - (archive.bytes || 0));
            head.archiveOmissions = true;
            space = Math.max(0, this._maxBytes - head.bytes - (head.archiveBytes || 0));
        }
        if (space >= needed || targetSeq <= 1) return space;

        // 触发摘要淘汰时一次腾出至少 15% 余量并用区间批量删除，避免每条新消息都反复全库加锁淘汰。
        const summaryTarget = Math.min(
            this._maxBytes,
            Math.max(needed, Math.floor(this._maxBytes * 0.15)),
        );
        let evictedFirstSeq = 0;
        let evictedLastSeq = 0;
        let nextFloorSeq = 0;
        const summaryRange = acpHistoryRange(head, 1, targetSeq - 1);
        await new Promise((resolve, reject) => {
            const req = sizes.openCursor(summaryRange, 'next');
            req.onerror = () => reject(req.error);
            req.onsuccess = () => {
                const cursor = req.result;
                if (!cursor) return resolve();
                const row = cursor.value;
                if (space >= summaryTarget) {
                    nextFloorSeq = row.seq;
                    return resolve();
                }
                const reclaimed = (row.summary || 0) + (row.detail || 0);
                if (!evictedFirstSeq) evictedFirstSeq = row.seq;
                evictedLastSeq = row.seq;
                stored.delete(row.seq);
                head.count = Math.max(0, head.count - 1);
                head.bytes = Math.max(0, head.bytes - reclaimed);
                space = Math.max(0, this._maxBytes - head.bytes - (head.archiveBytes || 0));
                cursor.continue();
            };
        });
        if (evictedLastSeq >= evictedFirstSeq && evictedFirstSeq > 0) {
            const evictRange = acpHistoryRange(head, evictedFirstSeq, evictedLastSeq);
            summaries.delete(evictRange);
            details.delete(evictRange);
            sizes.delete(evictRange);
            head.evictedThrough = Math.max(head.evictedThrough || 0, evictedLastSeq);
            if (nextFloorSeq) {
                head.localFloor = nextFloorSeq;
            } else {
                const firstCursor = await acpHistoryRequest(sizes.openKeyCursor(acpHistoryRange(head, 1, Infinity), 'next'));
                head.localFloor = firstCursor ? firstCursor.key.at(-1) : 0;
            }
        }
        return space;
    }

    async _merge(tx, head, record, detailsOnly, prepared) {
        const sizes = tx.objectStore('sizes');
        const summaries = tx.objectStore('summaries');
        const details = tx.objectStore('details');
        const unsaved = [];
        const missing = [];
        head.updatedAt = record.updatedAt ? Math.max(head.updatedAt || 0, record.updatedAt) : Date.now();
        head.historyFloor = Math.max(head.historyFloor, Number(record.historyFloor) || 0);
        let space = Math.max(0, this._maxBytes - head.bytes - (head.archiveBytes || 0));
        const keys = [...new Set(prepared.map(item => item.seq))];
        const existing = await Promise.all(keys.map(seq => acpHistoryRequest(sizes.get(acpHistoryKey(head, seq)))));
        const stored = new Map(existing.filter(Boolean).map(row => [row.seq, row]));

        for (const item of prepared) {
            const { seq } = item;
            const key = acpHistoryKey(head, seq);
            let size = stored.get(seq);

            if (detailsOnly) {
                // 仅在用户主动展开拉取详情时按需缓存；放不下时只跳过，不挤占消息摘要也不报错。
                if (!size || size.detail || !item.detailRow) continue;
                const length = item.detailBytes;
                if (length > this._maxBytes) continue;
                if (length > space) {
                    space = await this._reclaimSpace(tx, head, stored, length, seq, false);
                }
                if (length > space) continue;
                details.put(item.detailRow, key);
                size = { seq, summary: size.summary, detail: length };
                sizes.put(size, key);
                stored.set(seq, size);
                space -= length;
                head.bytes += length;
                continue;
            }

            if (size) continue;
            const length = item.summaryBytes;
            if (length > space && length <= this._maxBytes) {
                space = await this._reclaimSpace(tx, head, stored, length, seq, true);
            }
            if (length > space) {
                // 向前翻旧页超出滑动窗口时保持 localFloor 边界，不再将旧页标记为写入缺口。
                if (head.localFloor && seq < head.localFloor) continue;
                missing.push(seq);
                unsaved.push(seq);
                continue;
            }
            size = { seq, summary: length, detail: 0 };
            summaries.put(item.summaryRow, key);
            sizes.put(size, key);
            stored.set(seq, size);
            head.count++;
            head.lastSeq = Math.max(head.lastSeq, seq);
            head.localFloor = head.localFloor ? Math.min(head.localFloor, seq) : seq;
            space -= length;
            head.bytes += length;
        }

        const reconcile = async (prior, rejected) => {
            const floor = (head.evictedThrough || 0) + 1;
            const clipped = acpHistoryMissing(prior, rejected)
                .map(({ from, to }) => ({ from: Math.max(from, floor), to }))
                .filter(({ from, to }) => from <= to);
            const present = [];
            for (const { from, to } of clipped) {
                const rows = await acpHistoryRequest(sizes.getAll(acpHistoryRange(head, from, to)));
                for (const row of rows) present.push(row.seq);
            }
            return acpHistoryMissing(clipped, [], present);
        };
        head.missingRanges = await reconcile([...(head.missingRanges || []), ...(record.missingRanges || [])], missing);
        head.missingDetails = [];
        if (unsaved.length) head.unsavedThrough = Math.max(head.unsavedThrough || 0, record.lastSeq || 0);
        if (head.lastSeq >= (head.unsavedThrough || 0)) delete head.unsavedThrough;
        if (unsaved.length || (!space && head.missingRanges.length)) head.cacheIssue = 'capacity';
        else if (!head.missingRanges.length) delete head.cacheIssue;
        tx.objectStore('heads').put(head);
        return { localFloor: head.localFloor, cacheIssue: head.cacheIssue, missingRanges: head.missingRanges,
            missingDetails: head.missingDetails, unsaved, ...(await this._archiveState(tx, head.sessionId, head)) };
    }

    async exportArchives(sessionId, includeCurrent = false) {
        if (!sessionId) return null;
        const snapshot = await this._run(null, 'readonly', null, async tx => {
            const head = await acpHistoryRequest(tx.objectStore('heads').get(sessionId));
            if (!head) return null;
            if (!acpHistoryHeadCompatible(head)) return { incompatible: true };
            const archives = [];
            const sources = (head.archives || []).map(record => ({ source: 'previous_epoch', record }));
            if (includeCurrent && head.count) sources.push({ source: 'current_epoch', record: head });
            for (const { source, record } of sources) {
                const range = acpHistoryRange(record, 1, Infinity);
                const [summaries, details] = await Promise.all(['summaries', 'details']
                    .map(name => acpHistoryRequest(tx.objectStore(name).getAll(range))));
                archives.push({ source, historyEpoch: record.historyEpoch, missingRanges: record.missingRanges,
                    missingDetails: record.missingDetails, summaries, details });
            }
            if (!archives.length && !head.archiveOmissions) return null;
            return { version: 1, sessionId, archives, earlierHistoryIncomplete: Boolean(head.archiveOmissions) };
        });
        if (!snapshot) return null;
        if (snapshot.incompatible) {
            await this.remove(sessionId);
            return null;
        }
        const archives = [];
        for (const item of snapshot.archives) {
            const full = new Map(item.details.map(row => [row.seq, row]));
            const rawList = item.summaries.map(row => full.get(row.seq) || row);
            const events = await this._decodeRowsOrWipe(sessionId, rawList);
            if (!events) return null;
            archives.push({
                source: item.source,
                historyEpoch: item.historyEpoch,
                missingRanges: item.missingRanges,
                missingDetails: item.missingDetails,
                events,
            });
        }
        return {
            version: snapshot.version,
            sessionId: snapshot.sessionId,
            archives,
            earlierHistoryIncomplete: snapshot.earlierHistoryIncomplete,
        };
    }

    _delete(tx, sessionId) {
        tx.objectStore('heads').delete(sessionId);
        const range = IDBKeyRange.bound([sessionId], [sessionId, []], false, true);
        for (const name of ['summaries', 'details', 'sizes']) tx.objectStore(name).delete(range);
    }

    async remove(sessionId) {
        if (!sessionId) return false;
        return this._run(null, 'readwrite', false, tx => {
            this._delete(tx, sessionId);
            return true;
        });
    }
}

const ACP_DRAFT_DB_NAME = 'omt_acp_drafts_v1';
const ACP_DRAFT_DB_VERSION = 1;
const ACP_DRAFT_MAX_KEYS = 32;
const ACP_DRAFT_MAX_ITEM_BYTES = 24 * 1024 * 1024;
const ACP_DRAFT_MAX_TOTAL_BYTES = 48 * 1024 * 1024;

function acpDraftEstimateBytes(items) {
    let total = 0;
    for (const item of items || []) {
        total += Number(item?.size) || 0;
        if (typeof item?.data_b64 === 'string') total += item.data_b64.length;
        if (typeof item?.previewUrl === 'string') total += item.previewUrl.length;
    }
    return total;
}

function acpDraftRehydrateFile(record) {
    const raw = record?.file || record?.blob || null;
    const name = String(record?.name || 'file');
    const type = String(record?.mime_type || raw?.type || 'application/octet-stream');
    if (raw && typeof File === 'function') {
        if (raw instanceof File) return raw;
        if (raw instanceof Blob) {
            try { return new File([raw], name, { type }); } catch (_) { return raw; }
        }
    }
    if (raw instanceof Blob) return raw;
    if (record?.bytes instanceof ArrayBuffer || ArrayBuffer.isView(record?.bytes)) {
        const view = record.bytes instanceof ArrayBuffer ? new Uint8Array(record.bytes) : record.bytes;
        if (typeof File === 'function') {
            try { return new File([view], name, { type }); } catch (_) {}
        }
        if (typeof Blob === 'function') {
            try { return new Blob([view], { type }); } catch (_) {}
        }
    }
    return null;
}

export class AcpDraftAttachmentStore {
    constructor(idbFactory = null, options = {}) {
        this._idb = idbFactory ?? globalThis.indexedDB;
        this._maxKeys = Number.isSafeInteger(options.maxKeys) && options.maxKeys > 0
            ? options.maxKeys : ACP_DRAFT_MAX_KEYS;
        this._maxItemBytes = Number.isSafeInteger(options.maxItemBytes) && options.maxItemBytes > 0
            ? options.maxItemBytes : ACP_DRAFT_MAX_ITEM_BYTES;
        this._maxTotalBytes = Number.isSafeInteger(options.maxTotalBytes) && options.maxTotalBytes > 0
            ? options.maxTotalBytes : ACP_DRAFT_MAX_TOTAL_BYTES;
        this._dbPromise = null;
        this._db = null;
        this._memory = new Map();
    }

    _open() {
        if (!this._idb) return Promise.resolve(null);
        if (this._dbPromise) return this._dbPromise;
        this._dbPromise = new Promise((resolve) => {
            try {
                const req = this._idb.open(ACP_DRAFT_DB_NAME, ACP_DRAFT_DB_VERSION);
                req.onupgradeneeded = () => {
                    const db = req.result;
                    if (!db.objectStoreNames.contains('drafts')) {
                        const store = db.createObjectStore('drafts', { keyPath: 'key' });
                        store.createIndex('updatedAt', 'updatedAt');
                    }
                };
                let blocked = false;
                req.onerror = req.onblocked = () => {
                    blocked = true;
                    this._dbPromise = null;
                    resolve(null);
                };
                req.onsuccess = () => {
                    const db = req.result;
                    if (blocked) return db.close();
                    this._db = db;
                    db.onversionchange = () => {
                        db.close();
                        if (this._db === db) {
                            this._db = null;
                            this._dbPromise = null;
                        }
                    };
                    resolve(db);
                };
            } catch (_) {
                this._dbPromise = null;
                resolve(null);
            }
        });
        return this._dbPromise;
    }

    async _serializeItems(items, asArrayBuffer = false) {
        const out = [];
        let total = 0;
        for (const att of items || []) {
            if (!att) continue;
            const size = Number(att.size || att.file?.size) || 0;
            const hasBinary = Boolean(att.file || att.path || att.data_b64);
            if (!hasBinary) continue;
            if (size > this._maxItemBytes) continue;
            const entry = {
                id: String(att.id || ('att-' + Math.random().toString(36).slice(2, 9))),
                kind: att.kind === 'image' ? 'image' : 'file',
                name: String(att.name || 'file'),
                mime_type: String(att.mime_type || att.file?.type || 'application/octet-stream'),
                size,
                path: att.path || null,
                data_b64: att.data_b64 || null,
                previewUrl: att.previewUrl || null,
                file: null,
                bytes: null,
            };
            if (att.file) {
                if (asArrayBuffer && typeof att.file.arrayBuffer === 'function') {
                    try {
                        entry.bytes = await att.file.arrayBuffer();
                    } catch (_) {
                        continue;
                    }
                } else {
                    entry.file = att.file;
                }
            }
            const est = Math.max(size, (entry.data_b64?.length || 0) + (entry.previewUrl?.length || 0));
            if (total + est > this._maxItemBytes && out.length > 0) break;
            total += est;
            out.push(entry);
        }
        return out;
    }

    async load(key) {
        if (!key) return [];
        const db = await this._open();
        let record = null;
        if (db) {
            try {
                const tx = db.transaction(['drafts'], 'readonly');
                record = await acpHistoryRequest(tx.objectStore('drafts').get(key));
            } catch (_) {
                record = null;
            }
        } else {
            record = this._memory.get(key) || null;
        }
        if (!record || !Array.isArray(record.items)) return [];
        const restored = [];
        for (const item of record.items) {
            if (!item || typeof item !== 'object') continue;
            const file = acpDraftRehydrateFile(item);
            if (!file && !item.path && !item.data_b64) continue;
            restored.push({
                id: String(item.id || ('att-' + Math.random().toString(36).slice(2, 9))),
                kind: item.kind === 'image' ? 'image' : 'file',
                name: String(item.name || file?.name || 'file'),
                mime_type: String(item.mime_type || file?.type || 'application/octet-stream'),
                size: Number(item.size || file?.size) || 0,
                file,
                path: item.path || null,
                data_b64: item.data_b64 || null,
                previewUrl: item.previewUrl || null,
                reading: false,
                uploading: false,
            });
        }
        return restored;
    }

    async save(key, items) {
        if (!key) return false;
        const list = Array.isArray(items) ? items : [];
        if (!list.length) return this.remove(key);
        const serialized = await this._serializeItems(list, false);
        if (!serialized.length) return this.remove(key);
        const record = {
            key,
            updatedAt: Date.now(),
            bytes: acpDraftEstimateBytes(serialized),
            items: serialized,
        };
        const db = await this._open();
        if (!db) {
            this._memory.set(key, record);
            return true;
        }
        const writeRecord = async (rec) => {
            const tx = db.transaction(['drafts'], 'readwrite');
            const store = tx.objectStore('drafts');
            store.put(rec);
            const all = await acpHistoryRequest(store.getAll());
            if (Array.isArray(all) && all.length > 1) {
                all.sort((a, b) => (b.updatedAt || 0) - (a.updatedAt || 0));
                let keptBytes = 0;
                for (let i = 0; i < all.length; i++) {
                    const row = all[i];
                    const rowBytes = Number(row?.bytes) || 0;
                    if (i >= this._maxKeys || (i > 0 && keptBytes + rowBytes > this._maxTotalBytes)) {
                        store.delete(row.key);
                    } else {
                        keptBytes += rowBytes;
                    }
                }
            }
            await new Promise((resolve, reject) => {
                tx.oncomplete = () => resolve(true);
                tx.onerror = tx.onabort = () => reject(tx.error || new Error('draft write failed'));
            });
            return true;
        };
        try {
            return await writeRecord(record);
        } catch (_) {
            try {
                const fallbackItems = await this._serializeItems(list, true);
                if (!fallbackItems.length) return false;
                return await writeRecord({
                    key,
                    updatedAt: Date.now(),
                    bytes: acpDraftEstimateBytes(fallbackItems),
                    items: fallbackItems,
                });
            } catch (_) {
                return false;
            }
        }
    }

    async remove(key) {
        if (!key) return false;
        this._memory.delete(key);
        const db = await this._open();
        if (!db) return true;
        try {
            const tx = db.transaction(['drafts'], 'readwrite');
            tx.objectStore('drafts').delete(key);
            await new Promise((resolve, reject) => {
                tx.oncomplete = () => resolve(true);
                tx.onerror = tx.onabort = () => reject(tx.error || new Error('draft remove failed'));
            });
            return true;
        } catch (_) {
            return false;
        }
    }
}

let _sharedAcpDraftStore = null;
export function getAcpDraftStore() {
    if (!_sharedAcpDraftStore) _sharedAcpDraftStore = new AcpDraftAttachmentStore();
    return _sharedAcpDraftStore;
}

export function removeAcpDraftAttachments(key) {
    if (!key) return Promise.resolve(false);
    return getAcpDraftStore().remove(key);
}
