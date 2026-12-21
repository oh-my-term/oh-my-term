import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { TerminalSnapshotReplay } from '../terminal_snapshot_replay.js';

const enc = new TextEncoder();

function makeCanvas(w = 100, h = 40) {
    const calls = { drawImage: 0 };
    const canvas = {
        width: w,
        height: h,
        getContext: vi.fn(() => ({
            drawImage: vi.fn(() => { calls.drawImage += 1; }),
        })),
    };
    return { canvas, calls };
}

// Minimal fake DOM: term.element with cloneNode/classList/setAttribute/
// querySelectorAll, hosted by a parent container that tracks children.
function makeTermElement({ withCanvas = false } = {}) {
    const canvas = withCanvas ? makeCanvas() : null;
    const helpers = { name: 'helpers', removed: false, remove() { this.removed = true; } };
    const a11y = { name: 'a11y', removed: false, remove() { this.removed = true; } };
    const element = {
        _children: { '.xterm-helpers': helpers, '.xterm-accessibility-tree': a11y },
        cloneCount: 0,
        classList: {
            _set: new Set(),
            add(cls) { this._set.add(cls); },
            contains(cls) { return this._set.has(cls); },
        },
        setAttribute: vi.fn(),
        querySelectorAll(selector) {
            if (selector.includes('.xterm-helpers')) return [helpers];
            if (selector.includes('canvas')) return canvas ? [canvas.canvas] : [];
            return [];
        },
        cloneNode() {
            this.cloneCount += 1;
            const src = this;
            const cloneCanvases = src.querySelectorAll('canvas');
            const clone = {
                host: null,
                parentNode: null,
                removedHelpers: [],
                canvasesCopied: 0,
                classList: {
                    _set: new Set(),
                    add(cls) { this._set.add(cls); },
                    contains(cls) { return this._set.has(cls); },
                },
                setAttribute: vi.fn(),
                querySelectorAll(selector) {
                    if (selector.includes('.xterm-helpers') || selector.includes('.xterm-accessibility-tree')) {
                        return [src._children['.xterm-helpers']];
                    }
                    if (selector.includes('canvas')) return cloneCanvases.map(() => ({
                        width: 0,
                        height: 0,
                        getContext: () => ({
                            drawImage: vi.fn(() => { clone.canvasesCopied += 1; }),
                        }),
                    }));
                    return [];
                },
            };
            return clone;
        },
    };
    return { element, canvas };
}

function makeEntry({ withCanvas = false, withResizeHook = true } = {}) {
    const { element, canvas } = makeTermElement({ withCanvas });
    const children = [];
    const host = {
        appendChild: vi.fn((node) => { node.parentNode = host; children.push(node); return node; }),
        removeChild: vi.fn((node) => {
            const idx = children.indexOf(node);
            if (idx >= 0) children.splice(idx, 1);
            node.parentNode = null;
            return node;
        }),
    };
    element.parentNode = host;
    const onResizeCallbacks = [];
    const term = {
        rows: 24,
        clear: vi.fn(),
        reset: vi.fn(),
        write: vi.fn((data, cb) => { if (cb) cb(); }),
        element,
        onResize: withResizeHook ? (fn) => { onResizeCallbacks.push(fn); return { dispose: vi.fn() }; } : undefined,
    };
    return {
        sessionId: 'sid',
        app: {
            _recordTerminalOperation: vi.fn(),
            _scheduleAttachSnapshotRefresh: vi.fn(),
            _restoreCanvasRenderer: vi.fn(() => true),
        },
        term,
        element,
        canvas,
        host,
        children,
        onResizeCallbacks,
        renderBuffer: [],
        renderFlushPending: false,
        clearRenderFlushTimer: vi.fn(),
        frozenBuffer: [],
        scheduler: { requestFit: vi.fn() },
        scrollState: { shouldFollow: () => true, scrollToBottom: vi.fn() },
        appendLiveOutput: vi.fn(),
    };
}

function driveReplay(replay, entry) {
    replay.begin({ cursorRow: 1, cursorCol: 1 });
    replay.handleOutput(enc.encode('\x1b[2J\x1b[Hreplayed'));
    replay.flush();
    // flush() → term.write(bytes, cb) — the fake write invokes cb synchronously,
    // which schedules the double-rAF reveal.
}

describe('replay visual shield', () => {
    beforeEach(() => {
        vi.useFakeTimers();
    });

    afterEach(() => {
        vi.useRealTimers();
    });

    it('mounts a shield over the term element before clear/reset, removes it after paint', () => {
        const entry = makeEntry();
        const replay = new TerminalSnapshotReplay(entry);

        driveReplay(replay, entry);

        expect(entry.term.clear).toHaveBeenCalled();
        expect(entry.term.reset).toHaveBeenCalled();
        expect(entry.children.length).toBe(1);
        const shield = entry.children[0];
        expect(shield.classList.contains('replay-shield')).toBe(true);
        expect(shield.setAttribute).toHaveBeenCalledWith('aria-hidden', 'true');
        expect(entry.replayShieldCount).toBe(1);

        // Double rAF reveals the replayed frame.
        vi.advanceTimersByTime(64);
        expect(entry.children.length).toBe(0);
        expect(entry.replayShieldCount).toBe(1);
    });

    it('copies canvas bitmaps onto the clone (canvas renderer must not flash a blank)', () => {
        const entry = makeEntry({ withCanvas: true });
        const replay = new TerminalSnapshotReplay(entry);

        driveReplay(replay, entry);

        const shield = entry.children[0];
        expect(shield.canvasesCopied).toBe(1);
        expect(entry.canvas.calls.drawImage).toBe(0); // source canvas untouched
    });

    it('safety timeout removes a stuck shield even if callbacks are lost', () => {
        const entry = makeEntry();
        // Simulate a lost write callback: write never invokes cb.
        entry.term.write = vi.fn(() => {});
        const replay = new TerminalSnapshotReplay(entry);

        replay.begin({ cursorRow: 1, cursorCol: 1 });
        replay.handleOutput(enc.encode('x'));
        replay.flush();

        expect(entry.children.length).toBe(1);
        vi.advanceTimersByTime(800);
        expect(entry.children.length).toBe(0);
    });

    it('term resize during replay drops the shield immediately', () => {
        const entry = makeEntry();
        const replay = new TerminalSnapshotReplay(entry);

        replay.begin({ cursorRow: 1, cursorCol: 1 });
        replay.handleOutput(enc.encode('x'));
        replay.flush();

        expect(entry.children.length).toBe(1);
        entry.onResizeCallbacks[0]();
        expect(entry.children.length).toBe(0);
    });

    it('consecutive replays reuse the mounted shield instead of stacking', () => {
        const entry = makeEntry();
        const replay = new TerminalSnapshotReplay(entry);

        driveReplay(replay, entry);
        const first = entry.children[0];
        driveReplay(replay, entry);

        expect(entry.children.length).toBe(1);
        expect(entry.children[0]).toBe(first);
        expect(entry.element.cloneCount).toBe(1);
    });

    it('dispose removes any remaining shield silently', () => {
        const entry = makeEntry();
        const replay = new TerminalSnapshotReplay(entry);

        replay.begin({ cursorRow: 1, cursorCol: 1 });
        replay.handleOutput(enc.encode('x'));
        replay.flush();
        expect(entry.children.length).toBe(1);

        replay.dispose();
        expect(entry.children.length).toBe(0);
    });

    it('mounts nothing when term.element is unavailable (legacy entries)', () => {
        const entry = makeEntry();
        delete entry.term.element;
        const replay = new TerminalSnapshotReplay(entry);

        expect(() => {
            driveReplay(replay, entry);
        }).not.toThrow();
        expect(entry.children.length).toBe(0);
    });
});
