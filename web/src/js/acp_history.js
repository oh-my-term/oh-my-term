let historyRequestId = 0;

export function isContiguousPage(events, before, limit) {
    return Array.isArray(events) && events.length > 0 && events.length <= limit
        && Number.isSafeInteger(before) && before > events.length
        && events.every((e, i) => e?.seq === before - events.length + i && typeof e.event?.type === 'string');
}

export class AcpHistoryReader {
    constructor(sessionId, cache, send, pageSize, saveDetails) {
        this.sessionId = sessionId;
        this.cache = cache;
        this.send = send;
        this.pageSize = pageSize;
        this.saveDetails = saveDetails;
        this.epoch = '';
        this.first = 0;
        this.localFloor = 0;
        this.remoteFloor = 0;
        this.confirmedFloor = 0;
        this.missingBefore = 0;
        this.remote = false;
        this.restoredHistory = null;
        this.waiting = true;
        this.legacy = [];
        this.pending = new Map();
        this.generation = 0;
    }

    cancel() {
        this.generation++;
        for (const request of this.pending.values()) request.finish(null);
    }

    disconnect() {
        this.cancel();
        this.waiting = true;
        this.remote = false;
    }

    begin(snapshot) {
        this.cancel();
        const sameEpoch = this.epoch === snapshot.history_epoch;
        if (!sameEpoch) {
            this.localFloor = 0;
            this.confirmedFloor = 0;
            this.remoteFloor = 0;
        }
        this.missingBefore = 0;
        if (!snapshot.after_seq) {
            this.first = 0;
            this.legacy = [];
        }
        this.waiting = false;
        this.epoch = snapshot.history_epoch || '';
        this.remote = snapshot.history_paged === true && !!this.epoch;
        this.restoredHistory = this.remote ? snapshot.restored_history : null;
        if (this.remote) this.remoteFloor = Math.max(this.remoteFloor, Number(snapshot.history_floor) || 0);
    }

    advanceLiveFloor(epoch, floor, seq) {
        if (!this.remote || epoch !== this.epoch || !Number.isSafeInteger(floor) || floor <= this.remoteFloor || floor > seq) return;
        this.confirmedFloor = this.remoteFloor = floor;
    }

    get hasOlder() {
        return this.legacy.length > 0 || (this.localFloor > 0 && this.first > this.localFloor)
            || (this.remoteFloor > 0 && this.first > this.remoteFloor);
    }

    receive(reply) {
        const req = this.pending.get(reply.request_id);
        if (req && req.op === reply.type && reply.history_epoch === this.epoch) req.finish(reply);
    }

    _request(op, params) {
        if (!this.remote) return Promise.reject(new Error(this.waiting ? 'history_connecting' : 'history_unavailable'));
        const requestId = String(++historyRequestId);
        return new Promise((resolve, reject) => {
            const finish = reply => {
                if (!this.pending.delete(requestId)) return;
                clearTimeout(timer);
                if (!reply || reply.error) reject(new Error(reply?.error || 'history_interrupted'));
                else resolve(reply);
            };
            const timer = setTimeout(() => finish(null), 12000);
            this.pending.set(requestId, { op, finish });
            const request = { op, history_epoch: this.epoch, request_id: requestId, ...params };
            Promise.resolve().then(() => {
                if (!this.pending.has(requestId)) return false;
                return this.send(request);
            }).then(sent => { if (sent === false) finish(null); }, () => finish(null));
        });
    }

    async before(before) {
        if (this.legacy.length) {
            const start = Math.max(0, this.legacy.length - this.pageSize);
            return { events: this.legacy.slice(start), local: true, legacy: true };
        }
        const generation = this.generation;
        const current = () => generation === this.generation && before === this.first;
        const loadCached = () => this.cache?.loadPreviousSegment?.(this.sessionId, this.epoch, before, this.pageSize);
        let cached;
        if (this.localFloor && before > this.localFloor) {
            cached = await loadCached();
            if (!current()) throw new Error('history_interrupted');
            if (!cached?.gap && isContiguousPage(cached?.events, before, this.pageSize)) {
                this.missingBefore = 0;
                return { events: cached.events, local: true };
            }
        }
        const offlinePastCachedFloor = !this.remote && this.remoteFloor > 0 && before <= this.remoteFloor && Boolean(cached?.gap);
        if (!offlinePastCachedFloor && (!this.confirmedFloor || before > this.confirmedFloor)) {
            const reply = await this._request('history_page', { before_seq: before, limit: this.pageSize });
            if (reply.before_seq !== before || !current()) throw new Error('history_interrupted');
            const floor = Number(reply.history_floor);
            if (!Number.isSafeInteger(floor) || floor < 0 || !Array.isArray(reply.events)) {
                throw new Error('invalid_cursor');
            }
            if (reply.events.length) {
                if (!floor || reply.events[0]?.seq < floor || !isContiguousPage(reply.events, before, this.pageSize)) {
                    throw new Error('invalid_cursor');
                }
                if (reply.events[0].seq === floor) this.confirmedFloor = Math.max(this.confirmedFloor, floor);
                this.remoteFloor = Math.max(this.remoteFloor, floor);
                this.missingBefore = 0;
                return { events: reply.events, local: false };
            }
            if (!floor || before > floor) throw new Error('invalid_cursor');
            this.confirmedFloor = Math.max(this.confirmedFloor, floor);
            this.remoteFloor = Math.max(this.remoteFloor, floor);
            // 设备答复前，另一个标签页可能已经补进了更近的本地段。
            cached = undefined;
        }

        cached ??= await loadCached();
        if (!current()) throw new Error('history_interrupted');
        this.localFloor = cached?.localFloor || 0;
        const events = cached?.events || [];
        const gap = cached?.gap;
        this.missingBefore = gap || !events.length ? before : 0;
        return { events, local: true, gap };
    }

    async details(parts) {
        const generation = this.generation;
        const waiting = new Map(parts.filter(part => part.event.detail_deferred).map(part => [part.seq, part]));
        const accept = rows => {
            const accepted = [];
            for (const row of Array.isArray(rows) ? rows : []) {
                const part = waiting.get(row?.seq);
                if (!part || !row.event || row.event.detail_deferred) continue;
                const source = part.event;
                if (source.type !== row.event.type || source.turn_id !== row.event.turn_id
                    || source.tool_call_id !== row.event.tool_call_id) continue;
                part.event = row.event;
                waiting.delete(part.seq);
                accepted.push(row);
            }
            return accepted;
        };
        if (this.cache?.loadDetails && waiting.size) {
            const rows = await this.cache.loadDetails(this.sessionId, this.epoch, [...waiting.keys()]).catch(() => []);
            if (generation !== this.generation) return;
            accept(rows);
        }
        while (generation === this.generation && waiting.size) {
            const seqs = [...waiting.keys()].slice(0, 32);
            const reply = await this._request('history_detail', { seqs });
            if (generation !== this.generation) return;
            const accepted = accept(reply.events);
            if (!accepted.length) throw new Error('history_unavailable');
            this.saveDetails(accepted);
        }
    }
}
