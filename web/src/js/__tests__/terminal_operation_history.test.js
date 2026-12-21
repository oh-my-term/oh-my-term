import { describe, it, expect } from 'vitest';
import { createTerminalOperationHistory } from '../terminal_operation_history.js';

function line(text) {
    return { translateToString: () => text };
}

function makeEntry(lines = ['one', 'two', 'two']) {
    return {
        sessionId: 'sid',
        rendererKind: 'dom-android-chrome',
        snapshotReplay: { phase: 'live' },
        el: {
            querySelector: () => ({ scrollTop: 7, scrollHeight: 100, clientHeight: 20 }),
            querySelectorAll: () => lines.slice(0, 2).map((textContent) => ({ textContent })),
        },
        term: {
            cols: 80,
            rows: 2,
            buffer: {
                active: {
                    length: lines.length,
                    viewportY: 0,
                    baseY: Math.max(0, lines.length - 2),
                    cursorY: 1,
                    cursorX: 2,
                    getLine: (idx) => line(lines[idx] || ''),
                },
            },
        },
    };
}

describe('terminal operation history', () => {
    it('keeps ring buffer metadata so remote debug can detect evicted records', () => {
        const history = createTerminalOperationHistory({ capacity: 2 });
        const entry = makeEntry();
        history.setEnabled(true);

        history.record({ sessionId: 'sid', operation: 'one', entry });
        history.record({ sessionId: 'sid', operation: 'two', entry });
        history.record({ sessionId: 'sid', operation: 'three', entry });

        const dump = history.dump('sid');
        expect(dump.capacity).toBe(2);
        expect(dump.totalMessages).toBe(3);
        expect(dump.evictedCount).toBe(1);
        expect(dump.startSeq).toBe(2);
        expect(dump.endSeq).toBe(3);
        expect(dump.entries.map((e) => e.operation)).toEqual(['two', 'three']);
    });

    it('does not record while disabled, then records summaries when enabled', () => {
        const history = createTerminalOperationHistory({ capacity: 10 });
        const entry = makeEntry(['alpha', 'beta', 'beta', '']);

        history.setEnabled(false);
        history.record({ sessionId: 'sid', operation: 'ignored', entry, input: 'secret' });
        expect(history.dump('sid').totalMessages).toBe(0);

        history.setEnabled(true);
        history.record({ sessionId: 'sid', operation: 'tracked-write', phase: 'before', entry, input: 'hello' });

        const dump = history.dump('sid');
        expect(dump.totalMessages).toBe(1);
        expect(dump.entries[0].input.length).toBe(5);
        expect(dump.entries[0].input.preview).toBe('hello');
        expect(dump.entries[0].summary.cols).toBe(80);
        expect(dump.entries[0].summary.repeatedRows.top.count).toBe(2);
        expect(dump.entries[0].summary.dom.visibleRowCount).toBe(2);
    });
});
