import { describe, it, expect, vi } from 'vitest';
import { readSource } from './helpers/source.js';

const terminalSrc = readSource('js/terminal.js');

function extractMethodBody(name) {
    const match = terminalSrc.match(new RegExp(`\\n    ${name.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}\\([^)]*\\) \\{`));
    const start = match ? match.index + 1 : -1;
    expect(start).toBeGreaterThanOrEqual(0);
    const open = terminalSrc.indexOf('{', start);
    let depth = 0;
    for (let i = open; i < terminalSrc.length; i += 1) {
        if (terminalSrc[i] === '{') depth += 1;
        if (terminalSrc[i] === '}') {
            depth -= 1;
            if (depth === 0) return terminalSrc.slice(open + 1, i);
        }
    }
    throw new Error(`method not closed: ${name}`);
}

function makeMethod(name, args) {
    return new Function(...args, extractMethodBody(name));
}

describe('terminal tracked xterm writes', () => {
    it('does not rewrite terminal mouse modes when the websocket opens', () => {
        expect(terminalSrc).toMatch(/_writeTracked\s*\(/);
        expect(terminalSrc).not.toMatch(/term\.write\(\s*['"]\\x1b\[\?1000l/);
        expect(terminalSrc).not.toMatch(/_writeTracked\s*\(\s*entry\s*,\s*['"]\\x1b\[\?1000l/);
    });

    it('sanitizes full-screen redraw chunks before writing to xterm', () => {
        expect(terminalSrc).toMatch(/_sanitizeTerminalOutputForWrite/);
        expect(terminalSrc).toMatch(/sanitizeFullScreenRedrawPrefix/);
        expect(terminalSrc).toMatch(/_writeTracked\(entry,\s*this\._sanitizeTerminalOutputForWrite/);
    });

    it('defers full-screen redraw writes while xterm is scrolled back', () => {
        expect(terminalSrc).toMatch(/shouldDeferFullScreenRedrawWrite/);
        expect(terminalSrc).toMatch(/deferredFullScreenRedraw/);
        expect(terminalSrc).toMatch(/_flushDeferredFullScreenRedraw/);
    });

    it('discards deferred redraw while snapshot replay is not live', () => {
        const flush = makeMethod('_flushDeferredFullScreenRedraw', ['entry']);
        const redraw = new Uint8Array([1, 2, 3]);
        const app = {
            _recordTerminalOperation: vi.fn(),
            _outputWatchdogAccountWrite: () => 0,
            _writeTracked: vi.fn(),
        };
        const entry = {
            deferredFullScreenRedraw: redraw,
            snapshotReplay: { phase: 'snapshot_writing' },
            term: {
                buffer: { active: { viewportY: 10, baseY: 10 } },
            },
        };

        expect(flush.call(app, entry)).toBe(false);

        expect(entry.deferredFullScreenRedraw).toBeNull();
        expect(app._writeTracked).not.toHaveBeenCalled();
        expect(app._recordTerminalOperation).toHaveBeenCalledWith(
            entry,
            'xterm-write',
            { phase: 'discarded-snapshot-replay-redraw', input: redraw },
        );
    });

    it('does not defer redraw writes while snapshot replay is not live', () => {
        const writeTracked = makeMethod('_writeTracked', ['entry', 'data', 'callback']);
        const previousOutput = globalThis.window?.__omtTerminalOutput;
        if (!globalThis.window) globalThis.window = {};
        globalThis.window.__omtTerminalOutput = {
            shouldDeferFullScreenRedrawWrite: vi.fn(() => true),
        };
        const app = {
            _recordTerminalOperation: vi.fn(),
            _outputWatchdogAccountWrite: () => 0,
            // _writeTracked sizes the deferred redraw in bytes now
            // (deferredRedrawBytes) and enforces the render-buffer hard
            // limit — the real helpers from terminal.js.
            _chunkByteLength: makeMethod('_chunkByteLength', ['chunk']),
            _renderBufferBytes: makeMethod('_renderBufferBytes', ['entry']),
            _enforceRenderBufferHardLimit: makeMethod('_enforceRenderBufferHardLimit', ['entry']),
            _formatWatchdogBytes: makeMethod('_formatWatchdogBytes', ['n']),
            // Real production defaults (terminal.js class fields): without
            // them the hard-limit check reads `undefined` and drops EVERY
            // deferred redraw as over-limit.
            _outputWatchdogLimitBytes: 16 * 1024 * 1024,
            _outputWatchdogBufferHardLimitBytes: 64 * 1024 * 1024,
        };
        const entry = {
            deferredFullScreenRedraw: new Uint8Array([9, 9, 9]),
            snapshotReplay: { phase: 'snapshot_writing' },
            term: { write: vi.fn() },
        };
        const redraw = new Uint8Array([4, 5, 6]);
        const callback = vi.fn();

        try {
            writeTracked.call(app, entry, redraw, callback);
        } finally {
            globalThis.window.__omtTerminalOutput = previousOutput;
        }

        expect(entry.deferredFullScreenRedraw).toBeNull();
        expect(entry.term.write).not.toHaveBeenCalled();
        expect(callback).toHaveBeenCalledTimes(1);
        expect(app._recordTerminalOperation).toHaveBeenCalledWith(
            entry,
            'xterm-write',
            { phase: 'discarded-snapshot-replay-redraw', input: redraw },
        );
    });

    it('still defers redraw writes after snapshot replay is live', () => {
        const writeTracked = makeMethod('_writeTracked', ['entry', 'data', 'callback']);
        const previousOutput = globalThis.window?.__omtTerminalOutput;
        if (!globalThis.window) globalThis.window = {};
        globalThis.window.__omtTerminalOutput = {
            shouldDeferFullScreenRedrawWrite: vi.fn(() => true),
        };
        const app = {
            _recordTerminalOperation: vi.fn(),
            _outputWatchdogAccountWrite: () => 0,
            // _writeTracked sizes the deferred redraw in bytes now
            // (deferredRedrawBytes) and enforces the render-buffer hard
            // limit — the real helpers from terminal.js.
            _chunkByteLength: makeMethod('_chunkByteLength', ['chunk']),
            _renderBufferBytes: makeMethod('_renderBufferBytes', ['entry']),
            _enforceRenderBufferHardLimit: makeMethod('_enforceRenderBufferHardLimit', ['entry']),
            _formatWatchdogBytes: makeMethod('_formatWatchdogBytes', ['n']),
            // Real production defaults (terminal.js class fields): without
            // them the hard-limit check reads `undefined` and drops EVERY
            // deferred redraw as over-limit.
            _outputWatchdogLimitBytes: 16 * 1024 * 1024,
            _outputWatchdogBufferHardLimitBytes: 64 * 1024 * 1024,
        };
        const entry = {
            snapshotReplay: { phase: 'live' },
            term: { write: vi.fn() },
        };
        const redraw = new Uint8Array([7, 8, 9]);
        const callback = vi.fn();

        try {
            writeTracked.call(app, entry, redraw, callback);
        } finally {
            globalThis.window.__omtTerminalOutput = previousOutput;
        }

        expect(entry.deferredFullScreenRedraw).toBe(redraw);
        expect(entry.term.write).not.toHaveBeenCalled();
        expect(callback).toHaveBeenCalledTimes(1);
        expect(app._recordTerminalOperation).toHaveBeenCalledWith(
            entry,
            'xterm-write',
            { phase: 'deferred-scrollback', input: redraw },
        );
    });

    it('preserves incremental write order behind a deferred redraw', () => {
        const writeTracked = makeMethod('_writeTracked', ['entry', 'data', 'callback']);
        const previousOutput = globalThis.window?.__omtTerminalOutput;
        if (!globalThis.window) globalThis.window = {};
        const redraw = new Uint8Array([1, 2]);
        const incremental = new Uint8Array([3, 4]);
        globalThis.window.__omtTerminalOutput = {
            shouldDeferFullScreenRedrawWrite: vi.fn((_entry, data) => data === redraw),
        };
        const app = {
            _recordTerminalOperation: vi.fn(),
            _outputWatchdogAccountWrite: () => 0,
            // _writeTracked sizes the deferred redraw in bytes now
            // (deferredRedrawBytes) — the real helpers from terminal.js.
            _chunkByteLength: makeMethod('_chunkByteLength', ['chunk']),
            _renderBufferBytes: makeMethod('_renderBufferBytes', ['entry']),
            _enforceRenderBufferHardLimit: makeMethod('_enforceRenderBufferHardLimit', ['entry']),
            _formatWatchdogBytes: makeMethod('_formatWatchdogBytes', ['n']),
            // Real production defaults (terminal.js class fields): without
            // them the hard-limit check reads `undefined` and drops EVERY
            // deferred redraw as over-limit.
            _outputWatchdogLimitBytes: 16 * 1024 * 1024,
            _outputWatchdogBufferHardLimitBytes: 64 * 1024 * 1024,
        };
        const entry = {
            snapshotReplay: { phase: 'live' },
            term: { write: vi.fn() },
        };

        try {
            writeTracked.call(app, entry, redraw);
            writeTracked.call(app, entry, incremental);
        } finally {
            globalThis.window.__omtTerminalOutput = previousOutput;
        }

        expect(entry.term.write).not.toHaveBeenCalled();
        expect(entry.deferredFullScreenRedraw).toBe(redraw);
        expect(entry.deferredFullScreenRedrawTail).toEqual([incremental]);
        expect(app._recordTerminalOperation).toHaveBeenCalledWith(
            entry,
            'xterm-write',
            { phase: 'deferred-scrollback-tail', input: incremental },
        );
    });

    it('replaces an older deferred sequence when a newer full redraw arrives', () => {
        const writeTracked = makeMethod('_writeTracked', ['entry', 'data', 'callback']);
        const previousOutput = globalThis.window?.__omtTerminalOutput;
        if (!globalThis.window) globalThis.window = {};
        const first = new Uint8Array([1]);
        const incremental = new Uint8Array([2]);
        const newest = new Uint8Array([3]);
        globalThis.window.__omtTerminalOutput = {
            shouldDeferFullScreenRedrawWrite: vi.fn((_entry, data) => data === first || data === newest),
        };
        const app = {
            _recordTerminalOperation: vi.fn(),
            _outputWatchdogAccountWrite: () => 0,
            // _writeTracked sizes the deferred redraw in bytes now
            // (deferredRedrawBytes) — the real helpers from terminal.js.
            _chunkByteLength: makeMethod('_chunkByteLength', ['chunk']),
            _renderBufferBytes: makeMethod('_renderBufferBytes', ['entry']),
            _enforceRenderBufferHardLimit: makeMethod('_enforceRenderBufferHardLimit', ['entry']),
            _formatWatchdogBytes: makeMethod('_formatWatchdogBytes', ['n']),
            // Real production defaults (terminal.js class fields): without
            // them the hard-limit check reads `undefined` and drops EVERY
            // deferred redraw as over-limit.
            _outputWatchdogLimitBytes: 16 * 1024 * 1024,
            _outputWatchdogBufferHardLimitBytes: 64 * 1024 * 1024,
        };
        const entry = {
            snapshotReplay: { phase: 'live' },
            term: { write: vi.fn() },
        };

        try {
            writeTracked.call(app, entry, first);
            writeTracked.call(app, entry, incremental);
            writeTracked.call(app, entry, newest);
        } finally {
            globalThis.window.__omtTerminalOutput = previousOutput;
        }

        expect(entry.deferredFullScreenRedraw).toBe(newest);
        expect(entry.deferredFullScreenRedrawTail).toEqual([]);
    });

    it('reconciles bottom follow only after xterm has parsed the write', () => {
        const writeTracked = makeMethod('_writeTracked', ['entry', 'data', 'callback']);
        let drain = null;
        const app = {
            _recordTerminalOperation: vi.fn(),
            _outputWatchdogAccountWrite: () => 0,
            _scheduleTerminalBottomReconcile: vi.fn(),
        };
        const entry = {
            xtermWriteEpoch: 7,
            snapshotReplay: { phase: 'live' },
            scrollState: { shouldFollow: vi.fn(() => true) },
            term: {
                write: vi.fn((_data, callback) => { drain = callback; }),
            },
        };

        writeTracked.call(app, entry, new Uint8Array([1, 2, 3]));

        expect(app._scheduleTerminalBottomReconcile).not.toHaveBeenCalled();
        drain();
        expect(app._scheduleTerminalBottomReconcile).toHaveBeenCalledWith(entry, 7, false);
    });

    it('does not scroll against the pre-write buffer in the live flush path', () => {
        const flushRenderBuffer = makeMethod('_flushRenderBuffer', ['term', 'entry']);
        const term = {};
        const entry = {
            renderBuffer: [new Uint8Array([1, 2, 3])],
            renderFlushPending: true,
            scrollState: {
                shouldFollow: vi.fn(() => true),
                scrollToBottom: vi.fn(),
            },
        };
        const app = {
            _recordTerminalOperation: vi.fn(),
            _outputWatchdogAccountWrite: () => 0,
            _sanitizeTerminalOutputForWrite: vi.fn((data) => data),
            _writeTracked: vi.fn(),
        };

        flushRenderBuffer.call(app, term, entry);

        expect(app._writeTracked).toHaveBeenCalledTimes(1);
        expect(entry.scrollState.scrollToBottom).not.toHaveBeenCalled();
    });

    it('does not pull a scrolled-back user to bottom after write drain', () => {
        const writeTracked = makeMethod('_writeTracked', ['entry', 'data', 'callback']);
        let drain = null;
        const app = {
            _recordTerminalOperation: vi.fn(),
            _outputWatchdogAccountWrite: () => 0,
            _scheduleTerminalBottomReconcile: vi.fn(),
        };
        const entry = {
            snapshotReplay: { phase: 'live' },
            scrollState: { shouldFollow: vi.fn(() => false) },
            term: {
                write: vi.fn((_data, callback) => { drain = callback; }),
            },
        };

        writeTracked.call(app, entry, new Uint8Array([4, 5, 6]));
        drain();

        expect(app._scheduleTerminalBottomReconcile).not.toHaveBeenCalled();
    });

    it('forces a repaint after a deferred full-screen redraw is parsed', () => {
        const flushDeferred = makeMethod('_flushDeferredFullScreenRedraw', ['entry']);
        const writeTracked = makeMethod('_writeTracked', ['entry', 'data', 'callback']);
        let drain = null;
        const redraw = new Uint8Array([7, 8, 9]);
        const app = {
            _recordTerminalOperation: vi.fn(),
            _outputWatchdogAccountWrite: () => 0,
            _scheduleTerminalBottomReconcile: vi.fn(),
        };
        app._writeTracked = (entry, data, callback) => writeTracked.call(app, entry, data, callback);
        const entry = {
            xtermWriteEpoch: 4,
            deferredFullScreenRedraw: redraw,
            snapshotReplay: { phase: 'live' },
            scrollState: { shouldFollow: vi.fn(() => true) },
            term: {
                buffer: { active: { viewportY: 10, baseY: 10 } },
                write: vi.fn((_data, callback) => { drain = callback; }),
            },
        };

        expect(flushDeferred.call(app, entry)).toBe(true);
        expect(app._scheduleTerminalBottomReconcile).not.toHaveBeenCalled();
        drain();

        expect(app._scheduleTerminalBottomReconcile).toHaveBeenCalledWith(entry, 4, true);
    });

    it('flushes a deferred redraw and later writes in their original order', () => {
        const flushDeferred = makeMethod('_flushDeferredFullScreenRedraw', ['entry']);
        const redraw = new Uint8Array([1, 2]);
        const incrementalA = new Uint8Array([3]);
        const incrementalB = 'x';
        const app = {
            _recordTerminalOperation: vi.fn(),
            _outputWatchdogAccountWrite: () => 0,
            _writeTracked: vi.fn(),
        };
        const entry = {
            deferredFullScreenRedraw: redraw,
            deferredFullScreenRedrawTail: [incrementalA, incrementalB],
            snapshotReplay: { phase: 'live' },
            term: { buffer: { active: { viewportY: 10, baseY: 10 } } },
        };

        expect(flushDeferred.call(app, entry)).toBe(true);

        expect(entry.deferredFullScreenRedraw).toBeNull();
        expect(entry.deferredFullScreenRedrawTail).toBeNull();
        expect(app._writeTracked).toHaveBeenCalledTimes(1);
        expect([...app._writeTracked.mock.calls[0][1]]).toEqual([1, 2, 3, 120]);
        expect(entry.forceBottomRefreshOnNextWrite).toBe(true);
    });

    it('scrolls and refreshes on the frame after parsed output', () => {
        const reconcile = makeMethod('_scheduleTerminalBottomReconcile', ['entry', 'writeEpoch', 'forceRefresh']);
        const previousRaf = globalThis.requestAnimationFrame;
        let renderFrame = null;
        globalThis.requestAnimationFrame = vi.fn((callback) => {
            renderFrame = callback;
            return 11;
        });
        const entry = {
            xtermWriteEpoch: 3,
            snapshotReplay: { phase: 'live' },
            term: { rows: 24, refresh: vi.fn() },
            scrollState: {
                shouldFollow: vi.fn(() => true),
                isAtBottom: vi.fn(() => false),
                scrollToBottom: vi.fn(),
            },
        };
        const app = {
            _recordTerminalOperation: vi.fn(),
            _outputWatchdogAccountWrite: () => 0,
            // _writeTracked sizes the deferred redraw in bytes now
            // (deferredRedrawBytes) — the real helpers from terminal.js.
            _chunkByteLength: makeMethod('_chunkByteLength', ['chunk']),
            _renderBufferBytes: makeMethod('_renderBufferBytes', ['entry']),
            _enforceRenderBufferHardLimit: makeMethod('_enforceRenderBufferHardLimit', ['entry']),
            _formatWatchdogBytes: makeMethod('_formatWatchdogBytes', ['n']),
            // Real production defaults (terminal.js class fields): without
            // them the hard-limit check reads `undefined` and drops EVERY
            // deferred redraw as over-limit.
            _outputWatchdogLimitBytes: 16 * 1024 * 1024,
            _outputWatchdogBufferHardLimitBytes: 64 * 1024 * 1024,
        };

        try {
            expect(reconcile.call(app, entry, 3)).toBe(true);
            expect(entry.scrollState.scrollToBottom).not.toHaveBeenCalled();
            expect(entry.term.refresh).not.toHaveBeenCalled();

            renderFrame();

            expect(entry.scrollState.scrollToBottom).toHaveBeenCalledWith(entry.term);
            expect(entry.term.refresh).toHaveBeenCalledWith(0, 23);
        } finally {
            globalThis.requestAnimationFrame = previousRaf;
        }
    });

    it('abandons a delayed reconcile after the terminal write epoch changes', () => {
        const reconcile = makeMethod('_scheduleTerminalBottomReconcile', ['entry', 'writeEpoch', 'forceRefresh']);
        const previousRaf = globalThis.requestAnimationFrame;
        let renderFrame = null;
        globalThis.requestAnimationFrame = vi.fn((callback) => {
            renderFrame = callback;
            return 12;
        });
        const entry = {
            xtermWriteEpoch: 2,
            snapshotReplay: { phase: 'live' },
            term: { rows: 24, refresh: vi.fn() },
            scrollState: {
                shouldFollow: vi.fn(() => true),
                isAtBottom: vi.fn(() => false),
                scrollToBottom: vi.fn(),
            },
        };

        try {
            reconcile.call({ _recordTerminalOperation: vi.fn() }, entry, 2);
            entry.xtermWriteEpoch = 3;
            renderFrame();

            expect(entry.scrollState.scrollToBottom).not.toHaveBeenCalled();
            expect(entry.term.refresh).not.toHaveBeenCalled();
        } finally {
            globalThis.requestAnimationFrame = previousRaf;
        }
    });
});
