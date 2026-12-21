import { describe, it, expect } from 'vitest';
import { installTerminalDebugSnapshot } from '../terminal_debug.js';

describe('terminal debug snapshot', () => {
    it('returns DOM row indices and buffer row indices', () => {
        const rows = [
            { textContent: 'row a' },
            { textContent: 'row b' },
        ];
        const entry = {
            sessionId: 'sid',
            rendererKind: 'dom-android-chrome',
            snapshotReplay: { phase: 'live' },
            scrollState: { autoFollow: false },
            el: {
                querySelector: () => ({ scrollTop: 42 }),
                querySelectorAll: () => rows,
            },
            term: {
                cols: 80,
                rows: 2,
                buffer: {
                    active: {
                        viewportY: 10,
                        baseY: 20,
                        getLine: (idx) => ({
                            translateToString: () => `buffer ${idx}`,
                        }),
                    },
                },
            },
        };
        const app = { currentSessionId: 'sid', terminals: { sid: entry } };
        const target = {};
        installTerminalDebugSnapshot({ target, app });
        const snap = target.__omtTermDebugSnapshot();
        expect(snap.visibleRows).toEqual([
            { domIndex: 0, text: 'row a' },
            { domIndex: 1, text: 'row b' },
        ]);
        expect(snap.bufferRows).toEqual([
            { bufferIndex: 10, text: 'buffer 10' },
            { bufferIndex: 11, text: 'buffer 11' },
        ]);
        expect(snap.viewportScrollTop).toBe(42);
    });
});
