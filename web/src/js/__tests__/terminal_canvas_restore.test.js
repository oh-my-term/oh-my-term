import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { terminal } from './helpers/terminal.js';

describe('_restoreCanvasRenderer', () => {
    const restoreCanvasRenderer = terminal._restoreCanvasRenderer;
    const originalWindow = global.window;
    const originalRequestAnimationFrame = global.requestAnimationFrame;

    beforeEach(() => {
        global.window = {
            CanvasAddon: {
                CanvasAddon: vi.fn(function () { return { marker: 'new-canvas-addon' }; }),
            },
        };
    });

    afterEach(() => {
        global.window = originalWindow;
        global.requestAnimationFrame = originalRequestAnimationFrame;
    });

    it('routes canvas restore back through the scheduler without sending resize', () => {
        const oldCanvasAddon = { dispose: vi.fn() };
        const scheduler = { flush: vi.fn() };
        const term = {
            rows: 24,
            loadAddon: vi.fn(),
            refresh: vi.fn(),
        };
        const entry = {
            rendererKind: 'canvas',
            canvasAddon: oldCanvasAddon,
            scheduler,
            term,
        };

        restoreCanvasRenderer.call({}, entry, { defer: false, reason: 'snapshot-replay-settle' });

        expect(oldCanvasAddon.dispose).toHaveBeenCalledTimes(1);
        expect(scheduler.flush).toHaveBeenCalledWith({ sendResize: false });
        expect(term.loadAddon).toHaveBeenCalledTimes(1);
        expect(term.refresh).toHaveBeenCalledWith(0, term.rows - 1);
    });
});

describe('repainting after a screen transition', () => {
    const repaintVisible = terminal._repaintVisibleTerminals;
    const originalDocument = global.document;
    const visibleEntry = () => ({ el: { getClientRects: () => [{}] } });

    afterEach(() => {
        global.document = originalDocument;
    });

    it('repaints all visible split panes even when none changed size', () => {
        global.document = { hidden: false };
        const first = visibleEntry();
        const second = visibleEntry();
        const minimized = { el: { getClientRects: () => [] } };
        const repaint = vi.fn();
        repaintVisible.call({
            _splitView: {},
            terminals: { first, second, minimized },
            _restoreCanvasRenderer: repaint,
        }, 'mac-screen-transition');

        expect(repaint.mock.calls).toEqual([
            [first, { defer: false, reason: 'mac-screen-transition' }],
            [second, { defer: false, reason: 'mac-screen-transition' }],
        ]);
    });

    it('repaints only the current Normal View session once the window is visible', () => {
        global.document = { hidden: true };
        const active = visibleEntry();
        const repaint = vi.fn();
        const app = { _entryForSession: () => active, _restoreCanvasRenderer: repaint };
        repaintVisible.call(app, 'mac-screen-transition');
        expect(repaint).not.toHaveBeenCalled();
        global.document.hidden = false;
        repaintVisible.call(app, 'visibility-return');
        expect(repaint).toHaveBeenCalledExactlyOnceWith(active, { defer: false, reason: 'visibility-return' });
    });
});
