// Pure helpers for long-press text selection on mobile (spec §5 / item 7).
// Lives in its own file because terminal.js is wrapped into the
// TerminalApp class body at assembly time (Makefile:111, 119), which
// would make top-level function declarations invalid there.
// Exposed via window.__omtLongPress — see Makefile registration.

export function terminalScreenMetrics(term) {
    const screen = term && term.element && term.element.querySelector
        ? term.element.querySelector('.xterm-screen')
        : null;
    const dims = term && term._core && term._core._renderService
        ? term._core._renderService.dimensions
        : null;
    const cell = dims && dims.css && dims.css.cell;
    const cellW = cell && cell.width;
    const cellH = cell && cell.height;
    if (!screen || !Number.isFinite(cellW) || cellW <= 0
        || !Number.isFinite(cellH) || cellH <= 0) return null;
    const rect = screen.getBoundingClientRect();
    const style = typeof getComputedStyle === 'function' ? getComputedStyle(screen) : null;
    // Match xterm's MouseService content origin exactly. It intentionally
    // resolves computed padding to whole CSS pixels before cell mapping.
    const paddingLeft = style ? parseInt(style.paddingLeft, 10) || 0 : 0;
    const paddingTop = style ? parseInt(style.paddingTop, 10) || 0 : 0;
    return {
        screen,
        x: rect.left + paddingLeft,
        y: rect.top + paddingTop,
        cellW,
        cellH,
        cols: term.cols,
        rows: term.rows,
        viewportY: term.buffer.active.viewportY,
    };
}

export function cellLeadColumn(line, col) {
    let lead = col;
    while (lead > 0) {
        const cell = line && line.getCell ? line.getCell(lead) : null;
        if (!cell || cell.getWidth() !== 0) break;
        lead--;
    }
    return lead;
}

export function isLegalCellBoundary(line, col, cols) {
    if (col <= 0 || col >= cols) return true;
    const cell = line && line.getCell ? line.getCell(col) : null;
    return !cell || cell.getWidth() !== 0;
}

export function snapCellBoundary(line, rawBoundary, localX, cellW, cols) {
    const boundary = Math.max(0, Math.min(cols, rawBoundary));
    if (isLegalCellBoundary(line, boundary, cols)) return boundary;
    const lead = cellLeadColumn(line, boundary);
    const leadCell = line && line.getCell ? line.getCell(lead) : null;
    const glyphWidth = Math.max(1, leadCell ? leadCell.getWidth() : 1);
    const glyphMidX = (lead + glyphWidth / 2) * cellW;
    return localX < glyphMidX ? lead : Math.min(cols, lead + glyphWidth);
}

// Map one touch to both concepts used by long-press selection:
// hitCol identifies the glyph under the finger (word/path lookup), while
// boundaryCol is the nearest insertion boundary (selection caret/handles).
// A wide glyph's continuation cell is never returned as either concept.
export function touchToSelectionPoint(term, clientX, clientY) {
    const metrics = terminalScreenMetrics(term);
    if (!metrics) return null;
    const localX = clientX - metrics.x;
    const localY = clientY - metrics.y;
    const viewportRow = Math.max(0, Math.min(
        metrics.rows - 1,
        Math.ceil(localY / metrics.cellH) - 1,
    ));
    const row = viewportRow + metrics.viewportY;
    const line = term.buffer.active.getLine(row);
    const rawHit = Math.max(0, Math.min(
        metrics.cols - 1,
        Math.floor(localX / metrics.cellW),
    ));
    const hitCol = cellLeadColumn(line, rawHit);
    // Matches xterm's selection coordinate rule: the left half of a cell
    // resolves to its leading boundary, the right half to its trailing one.
    const rawBoundary = Math.ceil((localX + metrics.cellW / 2) / metrics.cellW) - 1;
    const boundaryCol = snapCellBoundary(
        line,
        rawBoundary,
        localX,
        metrics.cellW,
        metrics.cols,
    );
    return { hitCol, boundaryCol, row, metrics };
}

export function boundaryToClient(term, col, row) {
    const metrics = terminalScreenMetrics(term);
    if (!metrics) return null;
    const viewportRow = row - metrics.viewportY;
    // A hidden endpoint has no honest screen coordinate. Pinning it to the
    // first/last visible row draws a handle beside unrelated text and poisons
    // the next drag's grab offset, so callers hide it until it is visible.
    if (viewportRow < 0 || viewportRow >= metrics.rows) return null;
    const c = Math.max(0, Math.min(metrics.cols, col));
    return {
        x: metrics.x + c * metrics.cellW,
        y: metrics.y + viewportRow * metrics.cellH,
        cellW: metrics.cellW,
        cellH: metrics.cellH,
    };
}

export function compareCellBoundaries(a, b) {
    if (a.row !== b.row) return a.row - b.row;
    return a.col - b.col;
}

export function orderedCellRange(a, b) {
    return compareCellBoundaries(a, b) <= 0
        ? { start: { ...a }, end: { ...b } }
        : { start: { ...b }, end: { ...a } };
}

// xterm's programmatic select API counts visible buffer cells. A hard newline
// between (cols,row) and (0,row+1) has no cell of its own; selectionTextForRange
// preserves that distinction for copying while this length drives highlight.
export function selectionLength({ startCol, startRow, endCol, endRow, cols }) {
    if (endRow < startRow || (endRow === startRow && endCol <= startCol)) return 0;
    return (endRow - startRow) * cols + endCol - startCol;
}

export function selectionTextForRange(buffer, range, cols) {
    if (!buffer || !range || compareCellBoundaries(range.start, range.end) >= 0) return '';
    const parts = [];
    for (let row = range.start.row; row <= range.end.row; row++) {
        const line = buffer.getLine(row);
        const startCol = row === range.start.row ? range.start.col : 0;
        const endCol = row === range.end.row ? range.end.col : cols;
        let text = line ? line.translateToString(true, startCol, endCol) : '';
        text = text.replace(/\u00a0/g, ' ');
        if (row === range.start.row) {
            parts.push(text);
        } else if (line && line.isWrapped) {
            parts[parts.length - 1] += text;
        } else {
            parts.push(text);
        }
    }
    return parts.join('\n');
}

// Copy a multi-row range as one logical line. This is intentionally
// range-aware instead of replacing newlines in selectionTextForRange(): xterm
// omits the newline for soft-wrapped rows, but applications such as Claude
// Code can still render indentation cells at the start of the continuation.
// Internal row boundaries lose their adjoining whitespace, and the folded
// result is trimmed so leading/trailing blank cells at the outer selection
// edges never leak into the clipboard.
export function foldedSelectionTextForRange(buffer, range, cols) {
    if (!buffer || !range || compareCellBoundaries(range.start, range.end) >= 0) return '';
    const parts = [];
    for (let row = range.start.row; row <= range.end.row; row++) {
        const line = buffer.getLine(row);
        const startCol = row === range.start.row ? range.start.col : 0;
        const endCol = row === range.end.row ? range.end.col : cols;
        let text = line ? line.translateToString(true, startCol, endCol) : '';
        text = text.replace(/\u00a0/g, ' ');
        if (row > range.start.row) text = text.replace(/^[ \t]+/, '');
        if (row < range.end.row) text = text.replace(/[ \t]+$/, '');
        parts.push(text);
    }
    return parts.join('').trim();
}

// #223 "View in Files" recognition input: fold SOFT-wrapped continuation rows
// together (stripping their indent cells, exactly like
// foldedSelectionTextForRange) but KEEP hard line breaks. Folding hard breaks
// away would melt a two-line selection ("/tmp/one", "/tmp/two") into the fake
// single path "/tmp/one/tmp/two" (codex review 2026-09-13) \u2014 path recognition
// relies on its exactly-one-line guard, so it must see the real line
// structure.
export function pathCandidateSelectionTextForRange(buffer, range, cols) {
    if (!buffer || !range || compareCellBoundaries(range.start, range.end) >= 0) return '';
    const parts = [];
    for (let row = range.start.row; row <= range.end.row; row++) {
        const line = buffer.getLine(row);
        const startCol = row === range.start.row ? range.start.col : 0;
        const endCol = row === range.end.row ? range.end.col : cols;
        let text = line ? line.translateToString(true, startCol, endCol) : '';
        text = text.replace(/\u00a0/g, ' ');
        if (row > range.start.row && line && line.isWrapped) {
            text = text.replace(/^[ \t]+/, '');
            parts[parts.length - 1] += text;
        } else {
            parts.push(text);
        }
    }
    return parts.join('\n');
}

// Widen a selection range to whole rows plus up to `maxRows` rows beyond each
// end, for URL recognition around the user's selection: the selection edges
// may cut a URL in half, and the copy menu still needs the complete link —
// completed across the terminal text that surrounds it (boundary spaces and
// newlines are folded away exactly like the cross-line copy action).
// Whitespace-only rows are kept: a blank row must break URL continuation the
// same way extractTerminalHttpUrlsFromRows' folding does.
export function expandLinkRange(buffer, range, cols, maxRows = 3) {
    if (!buffer || !range) return null;
    const last = typeof buffer.getLength === 'function' ? buffer.getLength() : null;
    const clampRow = (row) => {
        if (!Number.isFinite(row) || row < 0) return 0;
        if (Number.isFinite(last) && row > last) return Math.max(0, last);
        return row;
    };
    return {
        start: { col: 0, row: clampRow(range.start.row - maxRows) },
        end: {
            col: Number.isFinite(cols) ? cols : range.end.col,
            row: clampRow(range.end.row + maxRows),
        },
    };
}

// Keep only URLs that overlap the selection: the selection contains the
// complete URL(s), or the URL completes a selection the user cut mid-link.
// A complete but unrelated link that merely sits next to the selection must
// not hijack the menu's open-link action.
export function urlsOverlappingSelection(urls, foldedSelectionText) {
    const folded = String(foldedSelectionText || '').trim();
    if (!folded) return [];
    return (Array.isArray(urls) ? urls : []).filter(url =>
        String(url).includes(folded)
        || folded.includes(String(url))
        || sharesUrlOverlap(String(url), folded));
}

// Substantive overlap test for selections that carry context text around the
// URL fragment: "see https://example.com/x" (leading prose) or a URL cut at
// both selection edges folds to text that neither contains nor is contained
// in the URL, yet clearly participates in it. Longest-common-substring of
// >= 12 chars CONTAINING A DOT keeps that path open while adjacent prose
// stays excluded: 12+dot means a shared host/path body ("example.com" at 11
// — a prose mention of the domain — is out; the scheme alone ("https://" = 8)
// is out; every URL shares it with every other URL, so a bare-length
// threshold pulled in ALL adjacent links (codex review 2026-09-24).
const URL_OVERLAP_MIN_CHARS = 12;
const URL_OVERLAP_MAX_INPUT = 4096;
function sharesUrlOverlap(url, folded) {
    if (url.length < URL_OVERLAP_MIN_CHARS || folded.length < URL_OVERLAP_MIN_CHARS) return false;
    // O(n*m) with per-round allocation — bounded inputs only. A giant
    // selection falls back to the exact containment checks above.
    if (url.length > URL_OVERLAP_MAX_INPUT || folded.length > URL_OVERLAP_MAX_INPUT) return false;
    // Rolling common-suffix lengths per url offset.
    let prev = new Array(url.length + 1).fill(0);
    for (let j = folded.length - 1; j >= 0; j--) {
        const cur = new Array(url.length + 1).fill(0);
        const ch = folded[j];
        for (let i = url.length - 1; i >= 0; i--) {
            if (url[i] === ch) {
                const run = prev[i + 1] + 1;
                if (run >= URL_OVERLAP_MIN_CHARS) {
                    // The shared run must contain a dot — host/path body,
                    // not whitespace-adjacent prose or a bare scheme.
                    const seg = folded.substr(j, run);
                    if (seg.includes('.')) return true;
                    cur[i] = run;
                } else {
                    cur[i] = run;
                }
            } else {
                cur[i] = 0;
            }
        }
        prev = cur;
    }
    return false;
}

// Preserve terminal row metadata for link recognition. The URL parser can
// always fold xterm soft wraps, while hard rows need stronger continuation
// evidence before they are joined.
export function linkSelectionRowsForRange(buffer, range, cols) {
    if (!buffer || !range || compareCellBoundaries(range.start, range.end) >= 0) return [];
    const rows = [];
    for (let row = range.start.row; row <= range.end.row; row++) {
        const line = buffer.getLine(row);
        const startCol = row === range.start.row ? range.start.col : 0;
        const endCol = row === range.end.row ? range.end.col : cols;
        let text = line ? line.translateToString(true, startCol, endCol) : '';
        text = text.replace(/\u00a0/g, ' ');
        const indented = row > range.start.row && /^[ \t]+/.test(text);
        // Left-padding depth in columns (claude TUI list items are
        // sub-paragraphs indented past the base padding) \u2014 recorded before
        // the boundary trim strips it.
        const indent = (text.match(/^[ \t]*/) || [''])[0].length;
        let lastContentCol = endCol - 1;
        while (line && line.getCell && lastContentCol >= startCol) {
            const cell = line.getCell(lastContentCol);
            if (cell && cell.getWidth() !== 0 && /\S/.test(cell.getChars())) break;
            lastContentCol -= 1;
        }
        const endsNearRightEdge = row < range.end.row && lastContentCol >= cols - 3;
        if (row > range.start.row) text = text.replace(/^[ \t]+/, '');
        if (row < range.end.row) text = text.replace(/[ \t]+$/, '');
        rows.push({ text, isWrapped: !!(line && line.isWrapped), indented, endsNearRightEdge, indent });
    }
    return rows;
}

export function contextTextAtBoundary(line, boundaryCol, cols, radius = 11) {
    const boundary = Math.max(0, Math.min(cols, boundaryCol));
    let start = Math.max(0, boundary - radius);
    let end = Math.min(cols, boundary + radius);
    start = cellLeadColumn(line, start);
    while (end < cols && !isLegalCellBoundary(line, end, cols)) end++;
    return {
        before: line ? line.translateToString(false, start, boundary) : '',
        after: line ? line.translateToString(false, boundary, end) : '',
    };
}

// strIdx is an index into lineText (string units), NOT a buffer cell
// column — wide glyphs make the two diverge. Callers convert cell→string
// before and string→cell after (terminal_path_links.js).
export function walkWordBounds(lineText, strIdx) {
    const isWord = (ch) => ch && /\S/.test(ch);
    const ch = lineText[strIdx];
    if (!isWord(ch)) {
        return { start: strIdx, end: strIdx + 1 };
    }
    let start = strIdx;
    while (start > 0 && isWord(lineText[start - 1])) start--;
    let end = strIdx + 1;
    while (end < lineText.length && isWord(lineText[end])) end++;
    return { start, end };
}
