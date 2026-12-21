const DEFAULT_CAPACITY = 300;
const DEFAULT_TAIL_ROWS = 80;
const MAX_PREVIEW = 160;

function fnv1a(text) {
    let h = 0x811c9dc5;
    const s = String(text || '');
    for (let i = 0; i < s.length; i += 1) {
        h ^= s.charCodeAt(i);
        h = Math.imul(h, 0x01000193) >>> 0;
    }
    return h.toString(16).padStart(8, '0');
}

function chunkText(input) {
    if (input == null) return '';
    if (input instanceof Uint8Array) {
        try { return new TextDecoder().decode(input.subarray(0, MAX_PREVIEW)); } catch {}
        return '[bytes:' + input.byteLength + ']';
    }
    return String(input).slice(0, MAX_PREVIEW);
}

function chunkLength(input) {
    if (input == null) return 0;
    if (input instanceof Uint8Array) return input.byteLength;
    return String(input).length;
}

function inputSummary(input) {
    const preview = chunkText(input);
    return {
        length: chunkLength(input),
        hash: fnv1a(preview + ':' + chunkLength(input)),
        preview,
    };
}

function rowStats(rows) {
    const counts = new Map();
    for (const row of rows) {
        const text = (row.text || '').trim();
        if (!text) continue;
        const hash = fnv1a(text);
        const cur = counts.get(hash) || { hash, text: text.slice(0, MAX_PREVIEW), count: 0 };
        cur.count += 1;
        counts.set(hash, cur);
    }
    const top = [...counts.values()].sort((a, b) => b.count - a.count)[0] || null;
    return {
        nonEmptyRows: [...counts.values()].reduce((sum, item) => sum + item.count, 0),
        uniqueRows: counts.size,
        top,
    };
}

function terminalSummary(entry) {
    const term = entry?.term;
    const buffer = term?.buffer?.active;
    const length = Number.isFinite(buffer?.length) ? buffer.length : 0;
    const start = Math.max(0, length - DEFAULT_TAIL_ROWS);
    const tailRows = [];
    for (let i = start; i < length; i += 1) {
        const text = buffer?.getLine?.(i)?.translateToString?.(true) || '';
        tailRows.push({ bufferIndex: i, text });
    }
    const visibleDomRows = [...(entry?.el?.querySelectorAll?.('.xterm:not(.replay-shield) .xterm-rows > div') || [])]
        .map((row, domIndex) => ({ domIndex, text: row.textContent || '' }));
    const viewport = entry?.el?.querySelector?.('.xterm-viewport');
    return {
        renderer: entry?.rendererKind,
        phase: entry?.snapshotReplay?.phase,
        cols: term?.cols,
        rows: term?.rows,
        bufferLength: length,
        viewportY: buffer?.viewportY,
        baseY: buffer?.baseY,
        cursorX: buffer?.cursorX,
        cursorY: buffer?.cursorY,
        tailHash: fnv1a(tailRows.map((row) => row.text).join('\n')),
        visibleDomHash: fnv1a(visibleDomRows.map((row) => row.text).join('\n')),
        repeatedRows: rowStats(tailRows),
        dom: {
            visibleRowCount: visibleDomRows.length,
            viewportScrollTop: viewport?.scrollTop,
            viewportScrollHeight: viewport?.scrollHeight,
            viewportClientHeight: viewport?.clientHeight,
        },
    };
}

export function createTerminalOperationHistory({ capacity = DEFAULT_CAPACITY } = {}) {
    let enabled = false;
    let totalMessages = 0;
    const entries = [];

    const publicDump = (sessionId) => {
        const filtered = sessionId
            ? entries.filter((entry) => entry.sessionId === sessionId)
            : entries.slice();
        const startSeq = entries.length ? entries[0].seq : null;
        const endSeq = entries.length ? entries[entries.length - 1].seq : null;
        return {
            sessionId: sessionId || null,
            enabled,
            capacity,
            totalMessages,
            evictedCount: Math.max(0, totalMessages - entries.length),
            startSeq,
            endSeq,
            entries: filtered,
        };
    };

    return {
        setEnabled(value) {
            enabled = value === true;
        },
        isEnabled() {
            return enabled;
        },
        record({ sessionId, operation, phase = null, entry = null, input = null, extra = null } = {}) {
            if (!enabled || !sessionId || !operation) return null;
            totalMessages += 1;
            const item = {
                seq: totalMessages,
                timestamp: new Date().toISOString(),
                sessionId,
                operation,
                phase,
                input: inputSummary(input),
                summary: terminalSummary(entry),
                extra,
            };
            entries.push(item);
            while (entries.length > capacity) entries.shift();
            return item;
        },
        dump: publicDump,
        clear() {
            entries.splice(0);
            totalMessages = 0;
        },
    };
}
