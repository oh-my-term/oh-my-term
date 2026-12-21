// @vitest-environment jsdom
import { beforeAll, beforeEach, afterEach, describe, expect, it, vi } from 'vitest';
import {
    boundaryToClient,
    foldedSelectionTextForRange,
    selectionLength,
    selectionTextForRange,
} from '../long_press_helpers.js';

let Terminal;
let terms = [];

function canvasContext() {
    return {
        measureText: () => ({
            width: 8,
            actualBoundingBoxAscent: 10,
            actualBoundingBoxDescent: 3,
        }),
        fillRect() {},
        clearRect() {},
        fillText() {},
        save() {},
        restore() {},
        beginPath() {},
        rect() {},
        clip() {},
        translate() {},
        scale() {},
        setTransform() {},
    };
}

async function openTerminal(text) {
    const host = document.createElement('div');
    document.body.appendChild(host);
    const term = new Terminal({ cols: 6, rows: 3, rendererType: 'dom' });
    term.open(host);
    terms.push(term);
    await new Promise(resolve => term.write(text, resolve));

    // jsdom has no layout engine. Supply measured renderer values only for the
    // screen-coordinate assertion; buffer/selection behavior remains xterm's.
    const screen = term.element.querySelector('.xterm-screen');
    screen.getBoundingClientRect = () => ({
        left: 100,
        top: 50,
        right: 148,
        bottom: 110,
        width: 48,
        height: 60,
    });
    Object.assign(term._core._renderService.dimensions.css.cell, {
        width: 8,
        height: 20,
    });
    return term;
}

beforeAll(async () => {
    // xterm probes canvas support while the CommonJS bundle is evaluated.
    const getContext = vi.spyOn(HTMLCanvasElement.prototype, 'getContext')
        .mockImplementation(canvasContext);
    const xterm = await import('@xterm/xterm');
    Terminal = xterm.Terminal || xterm.default.Terminal;
    getContext.mockRestore();
});

beforeEach(() => {
    document.body.innerHTML = '';
    window.matchMedia = () => ({
        matches: false,
        addListener() {},
        removeListener() {},
        addEventListener() {},
        removeEventListener() {},
    });
    class TestResizeObserver { observe() {} disconnect() {} }
    vi.stubGlobal('ResizeObserver', TestResizeObserver);
    window.ResizeObserver = TestResizeObserver;
    vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockImplementation(canvasContext);
});

afterEach(() => {
    for (const term of terms) term.dispose();
    terms = [];
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
});

describe('long-press boundaries against xterm 5.5', () => {
    it('keeps the hard-newline boundary while xterm canonicalizes its highlight', async () => {
        const term = await openTerminal('abc\r\ndef');
        const nextRowBoundary = {
            start: { col: 1, row: 0 },
            end: { col: 0, row: 1 },
        };
        const length = selectionLength({
            startCol: 1,
            startRow: 0,
            endCol: 0,
            endRow: 1,
            cols: term.cols,
        });
        term.select(1, 0, length);

        // xterm maps the exact linear endpoint back to the previous row.
        expect(term.getSelectionPosition()).toEqual({
            start: { x: 1, y: 0 },
            end: { x: 6, y: 0 },
        });
        expect(term.getSelection()).toBe('bc');

        // Our retained boundary gives the end handle row affinity and the
        // hard newline that the user actually crossed while dragging.
        expect(boundaryToClient(term, 0, 1)).toMatchObject({ x: 100, y: 70 });
        expect(selectionTextForRange(term.buffer.active, nextRowBoundary, term.cols))
            .toBe('bc\n');

        const previousRowBoundary = {
            start: { col: 1, row: 0 },
            end: { col: 6, row: 0 },
        };
        expect(boundaryToClient(term, 6, 0)).toMatchObject({ x: 148, y: 50 });
        expect(selectionTextForRange(term.buffer.active, previousRowBoundary, term.cols))
            .toBe('bc');
    });

    it('matches xterm selection text when the next row is soft-wrapped', async () => {
        const term = await openTerminal('abcdefgh');
        expect(term.buffer.active.getLine(1).isWrapped).toBe(true);
        const range = {
            start: { col: 4, row: 0 },
            end: { col: 2, row: 1 },
        };
        term.select(4, 0, selectionLength({
            startCol: 4,
            startRow: 0,
            endCol: 2,
            endRow: 1,
            cols: term.cols,
        }));
        expect(term.getSelectionPosition()).toEqual({
            start: { x: 4, y: 0 },
            end: { x: 2, y: 1 },
        });
        expect(term.getSelection()).toBe('efgh');
        expect(selectionTextForRange(term.buffer.active, range, term.cols)).toBe('efgh');
        expect(foldedSelectionTextForRange(term.buffer.active, range, term.cols)).toBe('efgh');
    });

    it('folds a hard newline and continuation indentation into one string', async () => {
        const term = await openTerminal('foo   \r\n   bar');
        const range = {
            start: { col: 0, row: 0 },
            end: { col: 6, row: 1 },
        };
        expect(selectionTextForRange(term.buffer.active, range, term.cols)).toBe('foo   \n   bar');
        expect(foldedSelectionTextForRange(term.buffer.active, range, term.cols)).toBe('foobar');
    });
});
