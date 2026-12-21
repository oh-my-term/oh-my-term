import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import {
    boundaryToClient,
    contextTextAtBoundary,
    expandLinkRange,
    foldedSelectionTextForRange,
    linkSelectionRowsForRange,
    isLegalCellBoundary,
    orderedCellRange,
    pathCandidateSelectionTextForRange,
    selectionLength,
    selectionTextForRange,
    snapCellBoundary,
    touchToSelectionPoint,
    urlsOverlappingSelection,
    walkWordBounds,
} from '../long_press_helpers.js';
import { extractTerminalHttpUrlsFromRows } from '../terminal_runtime.js';

function bufferLineFromCells(cells, { wrapped = false } = {}) {
    const textBetween = (start = 0, end = cells.length) => cells
        .slice(start, end)
        .filter(c => c[1] > 0)
        .map(c => c[0] || ' ')
        .join('');
    return {
        isWrapped: wrapped,
        getCell: (x) => (cells[x]
            ? { getChars: () => cells[x][0], getWidth: () => cells[x][1] }
            : undefined),
        translateToString: (trimRight = false, start = 0, end = cells.length) => {
            const text = textBetween(start, end);
            return trimRight ? text.replace(/\s+$/, '') : text;
        },
    };
}

function cellsFor(text) {
    const cells = [];
    for (const ch of text) {
        if (/[^\x00-\xff]/u.test(ch)) cells.push([ch, 2], ['', 0]);
        else cells.push([ch, 1]);
    }
    return cells;
}

function fakeTerm(lines, {
    cols = 12,
    rows = 3,
    viewportY = 0,
    rect = { left: 10.25, top: 20.5 },
    cellW = 8.5,
    cellH = 17.25,
} = {}) {
    const screen = { getBoundingClientRect: () => rect };
    return {
        cols,
        rows,
        element: { querySelector: (sel) => sel === '.xterm-screen' ? screen : null },
        buffer: { active: { viewportY, getLine: (row) => lines[row] } },
        _core: { _renderService: { dimensions: { css: { cell: { width: cellW, height: cellH } } } } },
        _screen: screen,
    };
}

describe('long-press selection geometry', () => {
    beforeEach(() => {
        vi.stubGlobal('getComputedStyle', () => ({ paddingLeft: '1.5px', paddingTop: '2.25px' }));
    });

    afterEach(() => vi.unstubAllGlobals());

    it('uses xterm screen CSS cell geometry for hit and nearest ASCII boundary', () => {
        const line = bufferLineFromCells(cellsFor('ABCDEF'));
        const term = fakeTerm([line], { cols: 6, rows: 1 });
        const originX = 10.25 + 1;
        const y = 20.5 + 2 + 4;
        expect(touchToSelectionPoint(term, originX + 2, y)).toMatchObject({ hitCol: 0, boundaryCol: 0, row: 0 });
        expect(touchToSelectionPoint(term, originX + 7, y)).toMatchObject({ hitCol: 0, boundaryCol: 1, row: 0 });
        expect(touchToSelectionPoint(term, originX + 8.5 + 2, y)).toMatchObject({ hitCol: 1, boundaryCol: 1, row: 0 });
    });

    it('never returns the continuation boundary inside a wide CJK glyph', () => {
        const line = bufferLineFromCells(cellsFor('A中B'));
        const term = fakeTerm([line], { cols: 4, rows: 1, cellW: 10 });
        const originX = 10.25 + 1;
        const y = 20.5 + 2 + 4;
        const left = touchToSelectionPoint(term, originX + 14, y);
        const right = touchToSelectionPoint(term, originX + 26, y);
        expect(left).toMatchObject({ hitCol: 1, boundaryCol: 1 });
        expect(right).toMatchObject({ hitCol: 1, boundaryCol: 3 });
        expect(isLegalCellBoundary(line, left.boundaryCol, 4)).toBe(true);
        expect(isLegalCellBoundary(line, right.boundaryCol, 4)).toBe(true);
        expect(snapCellBoundary(line, 2, 19, 10, 4)).toBe(1);
        expect(snapCellBoundary(line, 2, 21, 10, 4)).toBe(3);
    });

    it('treats a wide emoji like one glyph and keeps a combining sequence in one cell', () => {
        const line = bufferLineFromCells([
            ['A', 1], ['🙂', 2], ['', 0], ['e\u0301', 1], ['B', 1],
        ]);
        const term = fakeTerm([line], { cols: 5, rows: 1, cellW: 10 });
        const originX = 10.25 + 1;
        const y = 20.5 + 2 + 4;
        expect(touchToSelectionPoint(term, originX + 14, y))
            .toMatchObject({ hitCol: 1, boundaryCol: 1 });
        expect(touchToSelectionPoint(term, originX + 26, y))
            .toMatchObject({ hitCol: 1, boundaryCol: 3 });
        expect(contextTextAtBoundary(line, 4, 5, 1))
            .toEqual({ before: 'e\u0301', after: 'B' });
    });

    it('clamps off-screen touches and adds viewportY', () => {
        const lines = Array.from({ length: 8 }, () => bufferLineFromCells(cellsFor('abcdef')));
        const term = fakeTerm(lines, { cols: 6, rows: 3, viewportY: 5 });
        expect(touchToSelectionPoint(term, -999, -999)).toMatchObject({ hitCol: 0, boundaryCol: 0, row: 5 });
        expect(touchToSelectionPoint(term, 9999, 9999)).toMatchObject({ hitCol: 5, boundaryCol: 6, row: 7 });
    });

    it('maps boundaries back through the same fractional screen geometry', () => {
        const line = bufferLineFromCells(cellsFor('abcdef'));
        const term = fakeTerm([line], { cols: 6, rows: 1 });
        expect(boundaryToClient(term, 3, 0)).toEqual({
            x: 10.25 + 1 + 3 * 8.5,
            y: 20.5 + 2,
            cellW: 8.5,
            cellH: 17.25,
        });
    });

    it('returns no client coordinate for an endpoint outside the viewport', () => {
        const lines = Array.from({ length: 8 }, () => bufferLineFromCells(cellsFor('abcdef')));
        const term = fakeTerm(lines, { cols: 6, rows: 3, viewportY: 3 });
        expect(boundaryToClient(term, 2, 2)).toBeNull();
        expect(boundaryToClient(term, 2, 6)).toBeNull();
        expect(boundaryToClient(term, 2, 3)).not.toBeNull();
        expect(boundaryToClient(term, 2, 5)).not.toBeNull();
    });

    it('returns null instead of guessing when xterm dimensions are unavailable', () => {
        const term = fakeTerm([bufferLineFromCells(cellsFor('abc'))], { cols: 3, rows: 1 });
        term._core._renderService.dimensions = {};
        expect(touchToSelectionPoint(term, 0, 0)).toBeNull();
        expect(boundaryToClient(term, 0, 0)).toBeNull();
    });
});

describe('long-press half-open ranges', () => {
    it('orders endpoints and counts selected cells without an inclusive +1', () => {
        expect(orderedCellRange({ col: 8, row: 2 }, { col: 3, row: 1 })).toEqual({
            start: { col: 3, row: 1 },
            end: { col: 8, row: 2 },
        });
        expect(selectionLength({ startCol: 3, startRow: 1, endCol: 8, endRow: 1, cols: 12 })).toBe(5);
        expect(selectionLength({ startCol: 10, startRow: 1, endCol: 3, endRow: 3, cols: 12 })).toBe(17);
        expect(selectionLength({ startCol: 3, startRow: 1, endCol: 3, endRow: 1, cols: 12 })).toBe(0);
    });

    it('preserves hard newlines at an exact next-row leading boundary', () => {
        const lines = [
            bufferLineFromCells(cellsFor('abc   ')),
            bufferLineFromCells(cellsFor('def   ')),
        ];
        const buffer = { getLine: row => lines[row] };
        const range = { start: { col: 1, row: 0 }, end: { col: 0, row: 1 } };
        expect(selectionLength({ startCol: 1, startRow: 0, endCol: 0, endRow: 1, cols: 6 })).toBe(5);
        expect(selectionTextForRange(buffer, range, 6)).toBe('bc\n');
    });

    it('does not insert a newline before a wrapped row', () => {
        const lines = [
            bufferLineFromCells(cellsFor('abcdef')),
            bufferLineFromCells(cellsFor('ghijkl'), { wrapped: true }),
        ];
        const buffer = { getLine: row => lines[row] };
        const range = { start: { col: 4, row: 0 }, end: { col: 2, row: 1 } };
        expect(selectionTextForRange(buffer, range, 6)).toBe('efgh');
    });

    it('folds hard and soft row boundaries together with their padding', () => {
        const hardLines = [
            bufferLineFromCells(cellsFor('  left  ')),
            bufferLineFromCells(cellsFor('   right')),
        ];
        const hardBuffer = { getLine: row => hardLines[row] };
        const hardRange = { start: { col: 0, row: 0 }, end: { col: 8, row: 1 } };
        expect(selectionTextForRange(hardBuffer, hardRange, 8)).toBe('  left\n   right');
        expect(foldedSelectionTextForRange(hardBuffer, hardRange, 8)).toBe('leftright');

        const wrappedLines = [
            bufferLineFromCells(cellsFor('https://exa ')),
            bufferLineFromCells(cellsFor('   mple.com  '), { wrapped: true }),
        ];
        const wrappedBuffer = { getLine: row => wrappedLines[row] };
        const wrappedRange = { start: { col: 0, row: 0 }, end: { col: 11, row: 1 } };
        expect(selectionTextForRange(wrappedBuffer, wrappedRange, 12)).toBe('https://exa   mple.com');
        expect(foldedSelectionTextForRange(wrappedBuffer, wrappedRange, 12)).toBe('https://example.com');
    });

    it('trims blank cells at the outer folded-copy edges', () => {
        // Leading indentation on the first row and a blank tail on the last
        // row must not leak into the clipboard (row-internal padding still
        // folds away separately).
        const lines = [
            bufferLineFromCells(cellsFor('    alpha ')),
            bufferLineFromCells(cellsFor('  beta   ')),
            bufferLineFromCells(cellsFor('gamma  ')),
        ];
        const buffer = { getLine: row => lines[row] };
        const range = { start: { col: 4, row: 0 }, end: { col: 5, row: 2 } };
        expect(foldedSelectionTextForRange(buffer, range, 10)).toBe('alphabetagamma');
    });

    it('keeps adjacent hard-line URL schemes separate while folding URL continuations', () => {
        const lines = [
            bufferLineFromCells(cellsFor('https://a.example  ')),
            bufferLineFromCells(cellsFor('  https://b.example')),
            bufferLineFromCells(cellsFor('  /docs/start       ')),
        ];
        const buffer = { getLine: row => lines[row] };
        const range = { start: { col: 0, row: 0 }, end: { col: 20, row: 2 } };
        expect(linkSelectionRowsForRange(buffer, range, 20)).toEqual([
            { text: 'https://a.example', isWrapped: false, indented: false, endsNearRightEdge: false, indent: 0 },
            { text: 'https://b.example', isWrapped: false, indented: true, endsNearRightEdge: true, indent: 2 },
            { text: '/docs/start', isWrapped: false, indented: true, endsNearRightEdge: false, indent: 2 },
        ]);
    });

    it('extracts capsule context by cell boundaries without splitting CJK', () => {
        const line = bufferLineFromCells(cellsFor('AB中文CD'));
        expect(contextTextAtBoundary(line, 4, 8, 2)).toEqual({ before: '中', after: '文' });
    });
});

describe('path-candidate selection text (#223 "View in Files")', () => {
    it('keeps hard line breaks so two lines can never melt into one path', () => {
        const lines = [
            bufferLineFromCells(cellsFor('/tmp/one  ')),
            bufferLineFromCells(cellsFor('/tmp/two ')),
        ];
        const buffer = { getLine: row => lines[row] };
        const range = { start: { col: 0, row: 0 }, end: { col: 8, row: 1 } };
        // foldedSelectionTextForRange joins these into '/tmp/one/tmp/two';
        // the path candidate must preserve the break for the guard.
        expect(foldedSelectionTextForRange(buffer, range, 10)).toBe('/tmp/one/tmp/two');
        expect(pathCandidateSelectionTextForRange(buffer, range, 10)).toBe('/tmp/one\n/tmp/two');
    });

    it('folds soft-wrapped continuation rows (with their indent cells)', () => {
        const lines = [
            bufferLineFromCells(cellsFor('~/code/very-  ')),
            bufferLineFromCells(cellsFor('   long-path  '), { wrapped: true }),
        ];
        const buffer = { getLine: row => lines[row] };
        const range = { start: { col: 0, row: 0 }, end: { col: 13, row: 1 } };
        expect(pathCandidateSelectionTextForRange(buffer, range, 14)).toBe('~/code/very-long-path');
    });

    it('folds a wrapped middle row while keeping hard breaks around it', () => {
        const lines = [
            bufferLineFromCells(cellsFor('/a  ')),
            bufferLineFromCells(cellsFor('  bc'), { wrapped: true }),
            bufferLineFromCells(cellsFor('/tmp/x ')),
        ];
        const buffer = { getLine: row => lines[row] };
        const range = { start: { col: 0, row: 0 }, end: { col: 6, row: 2 } };
        expect(pathCandidateSelectionTextForRange(buffer, range, 7)).toBe('/abc\n/tmp/x');
    });
});

describe('long-press word lookup', () => {
    it('expands from the middle of a word and treats whitespace as one unit', () => {
        expect(walkWordBounds('  hello world  ', 8)).toEqual({ start: 8, end: 13 });
        expect(walkWordBounds('foo  bar', 3)).toEqual({ start: 3, end: 4 });
    });
});

describe('selection link-range expansion (complete-URL menu action)', () => {
    it('widens the range to whole rows plus bounded context rows', () => {
        const buffer = { getLength: () => 10 };
        expect(expandLinkRange(
            buffer,
            { start: { col: 12, row: 5 }, end: { col: 3, row: 6 } },
            40,
        )).toEqual({ start: { col: 0, row: 2 }, end: { col: 40, row: 9 } });
    });

    it('clamps to the buffer and tolerates a buffer without getLength', () => {
        expect(expandLinkRange(
            { getLength: () => 4 },
            { start: { col: 2, row: 1 }, end: { col: 5, row: 3 } },
            8,
        )).toEqual({ start: { col: 0, row: 0 }, end: { col: 8, row: 4 } });
        expect(expandLinkRange(
            {},
            { start: { col: 0, row: 2 }, end: { col: 4, row: 3 } },
            8,
        )).toEqual({ start: { col: 0, row: 0 }, end: { col: 8, row: 6 } });
    });

    it('returns null without a usable range', () => {
        expect(expandLinkRange({}, null, 8)).toBeNull();
        expect(expandLinkRange(null, { start: { col: 0, row: 0 }, end: { col: 1, row: 0 } }, 8)).toBeNull();
    });

    it('completes a URL the selection cut in half via the expanded context', () => {
        // Row 0 tail glued (soft wrap) to the selection start on row 1.
        const lines = [
            bufferLineFromCells(cellsFor('see https://exa ')),
            bufferLineFromCells(cellsFor('   mple.com/pa'), { wrapped: true }),
            bufferLineFromCells(cellsFor('th more text'), { wrapped: true }),
        ];
        const buffer = { getLine: row => lines[row] };
        const selection = { start: { col: 3, row: 1 }, end: { col: 14, row: 1 } };
        const expanded = expandLinkRange(buffer, selection, 15);
        const rows = linkSelectionRowsForRange(buffer, expanded, 15);
        const folded = foldedSelectionTextForRange(buffer, selection, 15);
        // The selection covered only "mple.com/pa"; the full URL is found
        // in the expanded window and overlaps the selection.
        const extracted = extractTerminalHttpUrlsFromRows(rows);
        expect(urlsOverlappingSelection(extracted, folded))
            .toEqual(['https://example.com/path']);
    });

    it('rejects a complete URL that merely sits next to the selection', () => {
        const extracted = ['https://unrelated.example/docs'];
        expect(urlsOverlappingSelection(extracted, 'hello world')).toEqual([]);
        // But keeps URLs the selection contains or is contained by.
        expect(urlsOverlappingSelection(extracted, 'see https://unrelated.example/docs here'))
            .toEqual(extracted);
        expect(urlsOverlappingSelection(extracted, 'https://unrelated.example/do')).toEqual(extracted);
        expect(urlsOverlappingSelection(['https://a.example', 'https://b.example'], '')).toEqual([]);
    });
});
