import { terminalPathTokens } from './terminal_path_links.js';

// Selection processing never changes terminal cells. Keep positions through
// reconstruction so recognition context cannot become clipboard content.
const CONTEXT_ROWS = 32;
const MAX_TOKEN_CHARS = 8192;
const ITEM = /^(?:[-*•●]|\d+[.)])\s+/;
const RULE = /^[\s─━┌┐└┘├┤┬┴┼═╔╗╚╝╠╣╦╩╬─\-]{3,}$/u;
const TOKEN = /^[^\s"'!*(){}|\\\^<>`\u2013-\u2026\u203B\u2500-\u257F\u3000-\u303F\uFF01-\uFF5E\uFF61-\uFF64]+/u;
const PATH_TOKEN = /^[^\s"'`<>(){}[\]│]+/u;
// Require syntax beyond a keyword: "for Android" and "return to the
// previous screen" are prose. Quoted assignments also identify plain diff
// output, where the renderer may supply no syntax colors.
const CODE = /^(?:```|(?:def|function)\s+\w+\s*\(|class\s+\w+[^\n]*[:{]|(?:const|let|var)\s+\w+\s*=|import\s+(?:["'{*]|\w+\s+from\b)|export\s+(?:default\b|(?:function|class|const|let|var)\b)|(?:if|for|while)\s*\(|(?:if|for|while)\s+.+:\s*$|(?:[+-]\s+)?\w+\s*=\s*["'`])/;
// A filename split before its extension (".../h3s-query." + "apk") is a
// wrap, not a sentence break. Only a known extension is strong enough to
// join automatically; an unknown short word stays ambiguous, because
// "download." + "then" is equally shaped (field report 2026-11-20).
const FILE_EXTENSIONS = new Set((
    'apk aab zip gz tgz bz2 xz zst zstd 7z rar tar pdf txt md json jsonl '
    + 'yaml yml toml xml csv tsv html htm css js mjs ts wasm bin iso img dmg '
    + 'exe msi deb rpm pkg sh bash ps1 py rs go java kt png jpg jpeg gif webp '
    + 'svg ico mp4 mkv mp3 wav flac log lock conf ini cfg env crt pem key sig '
    + 'asc patch diff patches torrent'
).split(' '));

function compare(a, b) { return a.row - b.row || a.col - b.col; }
function intersects(segment, range) {
    return compare({ row: segment.row, col: segment.end }, range.start) > 0
        && compare({ row: segment.row, col: segment.start }, range.end) < 0;
}
function httpTarget(uri) {
    try {
        const parsed = new URL(uri);
        return parsed.protocol === 'http:' || parsed.protocol === 'https:' ? uri : null;
    } catch { return null; }
}

// xterm 5.5 has no public URI getter on IBufferCell. Keep its pinned-version
// adapter here; a missing link service simply leaves text recognition intact.
function cellHttpTarget(term, cell) {
    const id = cell.extended && cell.extended.urlId;
    if (!id) return null;
    const service = term._core && term._core._oscLinkService;
    const data = service && service.getLinkData(id);
    return data && httpTarget(data.uri);
}

function readRow(term, y) {
    const line = term.buffer.active.getLine(y);
    if (!line) return null;
    const cells = [];
    let text = '';
    let printedEnd = 0;
    for (let col = 0; col < term.cols; col++) {
        const cell = line.getCell(col);
        if (!cell || cell.getWidth() === 0) continue;
        const chars = cell.getChars();
        const value = (chars || ' ').replace(/\u00a0/g, ' ');
        const fg = cell.getFgColor ? cell.getFgColor() : -1;
        const bg = cell.getBgColor ? cell.getBgColor() : -1;
        const entry = { row: y, col, width: cell.getWidth(), text: value,
            from: text.length, to: text.length + value.length,
            style: `${fg}/${bg}/${cell.isItalic ? !!cell.isItalic() : false}`,
            colored: fg !== -1, uri: cellHttpTarget(term, cell) };
        cells.push(entry);
        text += value;
        if (chars) printedEnd = text.length;
    }
    const trimmed = text.trimEnd();
    const indent = (trimmed.match(/^ */) || [''])[0].length;
    const last = cells.findLast(c => c.from < trimmed.length);
    return { row: y, text, cells, printedEnd, isWrapped: !!line.isWrapped,
        indent, end: last ? last.col + last.width : 0,
        content: trimmed.slice(indent), start: indent, right: term.cols,
        block: 0, key: '', code: false, item: false, quote: false, table: false };
}

function offsetAt(row, col) {
    const cell = row.cells.find(c => c.col >= col);
    return cell ? cell.from : row.text.length;
}
function columnAt(row, offset) {
    const cell = row.cells.find(c => c.to > offset);
    return cell ? cell.col : row.end;
}
function region(row, start, end, key, table = false) {
    const from = offsetAt(row, start);
    const to = offsetAt(row, end);
    return { ...row, start, right: end, key, table,
        from, content: row.text.slice(from, to).trimEnd() };
}

function regionsFor(rows, cols, alternate) {
    const regions = [];
    let block = 0;
    let plainTableColumns = null;
    let blockRows = [];
    let lastPlain = null;
    const finishBlock = () => {
        // Strong syntax works without colors. A bare assignment also occurs
        // in URL query continuations, so it needs styling evidence.
        const code = blockRows.some(r => CODE.test(r.content)
            || (/^(?:[+-]\s+)?\w+\s*=/.test(r.content)
                && r.cells.some(c => c.col >= r.start && c.col < r.end && c.colored && !c.uri)));
        if (code) for (const r of blockRows) r.code = true;
        blockRows = [];
    };
    for (let i = 0; i < rows.length; i++) {
        const row = rows[i];
        if (!row.content || RULE.test(row.content)) {
            finishBlock();
            if (!row.content) plainTableColumns = null;
            block++;
            // A soft-wrap continuation only inherits the LOGICAL line right
            // above it; a break in that run (blank/rule row) ends it.
            lastPlain = null;
            continue;
        }
        row.block = block;
        const bars = [...row.text.matchAll(/│/g)].map(m => columnAt(row, m.index));
        if (bars.length >= 2) {
            for (let j = 0; j + 1 < bars.length; j++) {
                let start = bars[j] + 1;
                while (start < bars[j + 1] && row.text[offsetAt(row, start)] === ' ') start++;
                const r = region(row, start, bars[j + 1], `table:${bars[j]}:${bars[j + 1]}`, true);
                // Cell padding and its actual content start are separate.
                r.columnStart = bars[j] + 1;
                r.columnEnd = bars[j + 1];
                regions.push(r);
            }
            lastPlain = null;
            continue;
        }
        if (rows[i + 1] && /━{3}/u.test(rows[i + 1].text)) {
            const heads = [...row.text.matchAll(/\S(?:.*?\S)?(?= {2,}|$)/g)];
            if (heads.length > 1) plainTableColumns = heads.map(m => columnAt(row, m.index));
        }
        if (plainTableColumns) {
            for (let j = 0; j < plainTableColumns.length; j++) {
                const r = region(row, plainTableColumns[j], plainTableColumns[j + 1] || cols,
                    `table:${plainTableColumns[j]}`, true);
                r.columnStart = r.start;
                r.columnEnd = r.right;
                regions.push(r);
            }
            lastPlain = null;
            continue;
        }
        let start = row.indent;
        const quote = row.content.match(/^(?:>|▎)\s*/u);
        if (quote) start += quote[0].length;
        const item = ITEM.exec(row.content);
        // Both sampled fullscreen renderers reserve a symmetric gutter.
        // Use it only for prose; token reconstruction also has delimiters
        // and positions as evidence, and tables use their own column edge.
        const right = alternate && row.indent >= 2 ? cols - 2 : cols;
        const r = region(row, start, Math.max(right, row.end), quote ? `quote:${row.indent}` : 'text');
        r.quote = !!quote;
        r.item = !!item;
        r.itemContent = item ? row.indent + item[0].length : row.indent;
        // Soft-wrapped rows have start=0; continuation checks must compare
        // against the LOGICAL line's head indent, not the physical row above
        // (2026-11-20: URL soft wrap made the next hard line look misaligned).
        // Inherit only from the immediately preceding row of the same block:
        // a blank/rule/table row in between ends the logical line, and a
        // stale head from an older paragraph mis-indents this one.
        const inherited = row.isWrapped && lastPlain
            && lastPlain.row === row.row - 1 && lastPlain.block === block;
        r.head = inherited ? lastPlain.head : r;
        r.logicalText = (inherited ? lastPlain.logicalText : '') + r.content;
        lastPlain = r;
        regions.push(r);
        blockRows.push(r);
    }
    finishBlock();
    return regions;
}

function sameRegion(prev, next) {
    if (!next || next.row !== prev.row + 1 || next.block !== prev.block || next.key !== prev.key) return false;
    if (next.item || prev.code !== next.code) return false;
    if (prev.table) return prev.columnStart === next.columnStart;
    return next.start === (prev.item ? prev.itemContent : prev.start);
}
function unitsFor(row, start, count) {
    const result = [];
    const from = row.from + start;
    for (const cell of row.cells) {
        const lo = Math.max(from, cell.from);
        const hi = Math.min(from + count, cell.to);
        for (let n = lo; n < hi; n++) result.push({ char: row.text[n], cell });
    }
    return result;
}
function segmentsFor(units) {
    const segments = [];
    for (const { cell } of units) {
        const last = segments[segments.length - 1];
        if (last && last.row === cell.row && last.end >= cell.col) last.end = Math.max(last.end, cell.col + cell.width);
        else segments.push({ row: cell.row, start: cell.col, end: cell.col + cell.width });
    }
    return segments;
}
function tokenWidth(row, count) {
    const units = unitsFor(row, 0, count);
    const cells = new Set(units.map(u => u.cell));
    return [...cells].reduce((n, c) => n + c.width, 0);
}
// Indentation used when a hard line is judged against its logical line.
// Soft-wrapped rows have start=0; their physical start says nothing about
// the paragraph's gutter (2026-11-20 field report: a URL wrapped mid-path,
// then its filename extension continued on the next printed line).
function alignStart(region) {
    // Follow the head chain to the logical line's first physical row: a
    // soft continuation's own start is 0, and a list item's indent is not
    // its body column (2026-11-21 review: " - url" wrapped, then the
    // filename suffix line looked misaligned against the bullet indent).
    if (region.head && region.head !== region) return alignStart(region.head);
    return region.item ? region.itemContent : region.start;
}
// A filename split before its extension is a wrap the renderer made at its
// own width, so it arrives as a hard newline. Treat it as a continuation
// only with positive evidence: an established URL/path token ending in a
// dot, a short ASCII suffix alone on the next line, no printed trailing
// space, same paragraph. Known extensions join; unknown short words stay
// "ambiguous" (suggest the join, but never publish the truncated prefix).
function suffixBoundary(prev, next, value) {
    if (!prev || !next || prev.table || prev.code || next.item) return null;
    if (next.row !== prev.row + 1 || next.block !== prev.block || next.key !== prev.key) return null;
    // An indent change means a new logical line ("    apk" under a URL at
    // indent 2 is prose or a sub-item, not a split filename).
    if (next.start !== alignStart(prev)) return null;
    const nextText = next.content;
    // A single extension, or a compound one ("tar.gz") whose last part is
    // still a known extension. Anything longer is prose.
    if (!/^[A-Za-z0-9]{1,8}(?:\.[A-Za-z0-9]{1,8})?$/.test(nextText)) return null;
    const printed = prev.text.slice(0, prev.printedEnd);
    if (!printed.endsWith('.') || /\s$/.test(printed)) return null;
    const token = value ?? (/[^\s]*$/.exec(prev.logicalText || '')?.[0] || '');
    if (!token.endsWith('.')) return null;
    const urlLike = /^https?:\/\/\S*\.$/i.test(token)
        || /^(?:\/|~\/|\.\.?\/|[A-Za-z]:[\\/])\S*\.$/.test(token);
    if (!urlLike) return null;
    // "search?q=download." is a query tail, not a filename: a split there
    // cannot be confirmed by the extension alone.
    const tail = (/[^/]*$/.exec(token) || [''])[0];
    if (/[?#]/.test(tail)) return 'ambiguous';
    const parts = nextText.split('.');
    const known = FILE_EXTENSIONS.has(parts[parts.length - 1].toLowerCase());
    if (!known) return 'ambiguous';
    // Case is evidence too: "Go" starting a sentence is mixed case, while a
    // real extension arrives as printed ("apk"/"APK"). Mixed case stays
    // ambiguous so a sentence-final URL is never joined to the next word.
    const uniform = nextText === nextText.toLowerCase() || nextText === nextText.toUpperCase();
    return uniform ? 'join' : 'ambiguous';
}
// Returns 'join', 'ambiguous', or false. 'ambiguous' ends the token at the
// boundary and suppresses it from the link list; the manual unwrap dialog
// still suggests a tight join there.
function continuation(prev, next, value, kind, proseRight) {
    // Indentation on a terminal soft continuation is printed content too.
    // A URL/path cannot consume those spaces as layout gutter.
    if (next.isWrapped && next.row === prev.row + 1) return next.start === 0 ? 'join' : false;
    const suffix = kind === 'url' || kind === 'path' ? suffixBoundary(prev, next, value) : null;
    if (suffix) return suffix;
    // A list item under a full row ("https://…/12" then "1. next item") is
    // a new block, not a wrapped continuation; sameRegion has always
    // rejected it, and a shared indent must not override that. (Table cells
    // are fine: collectTokens only pairs a cell with its own column.)
    if (next.item) return false;
    // Codex's "• Opened <url> in your browser." continuation rows sit flush
    // at column 0 instead of aligning with the item body — accept that
    // alignment too (a plain next paragraph of a bullet is still excluded
    // by the token shape + wrap-gap evidence below). The same flush-left
    // shape appears when a renderer hard-wraps a full row.
    const gap = (proseRight?.get(prev) ?? prev.right) - prev.end;
    const aligned = next.start === alignStart(prev)
        || (prev.item && !next.item && next.start === prev.start)
        || (next.start === 0 && gap <= 1);
    if (!aligned || prev.code) return false;
    const head = (kind === 'url' ? TOKEN : PATH_TOKEN).exec(next.content);
    if (!head || /^https?:\/\//i.test(head[0])) return false;
    if (kind === 'path' && /^(?:\/|~\/|[A-Za-z]:[\\/])/.test(head[0])) return false;
    // Same wrap-gap reference frame as the paragraph fold: the inferred
    // prose edge when the renderer bounds width, else the terminal edge.
    const doesNotFit = tokenWidth(next, head[0].length) + 1 > gap;
    // A plain word followed by prose is a word boundary, even if the URL
    // on the previous row happened to fill the available content width.
    // A sentence's final period is not evidence of a filename suffix.
    const tokenShape = /[\\/.?&#%=_~+\-\d]/.test(head[0].replace(/[.,;:!?]+$/, ''));
    const cut = gap <= 1;
    const partialEscape = /%(?:[a-f\d])?$/i.test(value);
    const incompleteHost = /^https?:\/\/[^/]*$/i.test(value) && !httpTarget(value);
    return (doesNotFit && tokenShape) || (cut && tokenShape && head[0].length === next.content.length)
        || (partialEscape && doesNotFit)
        || (incompleteHost && tokenShape && doesNotFit) ? 'join' : false;
}

function collectTokens(regions, kind, regex, paragraphWrap, unreadTailBoundary, proseRight) {
    const candidates = [];
    const pathContinuationEnds = new Map();
    for (let i = 0; i < regions.length; i++) {
        const first = regions[i];
        const starts = kind === 'url' ? first.content.matchAll(/https?:\/\//ig) : terminalPathTokens(first.content);
        for (const match of starts) {
            const start = match.index;
            // A joined tail can also look like a standalone relative path.
            if (start < (pathContinuationEnds.get(first) || 0)) continue;
            const tokenPattern = kind === 'url' ? TOKEN : PATH_TOKEN;
            const chunk = match.token || tokenPattern.exec(first.content.slice(start))?.[0];
            if (!chunk) continue;
            let value = chunk;
            let units = unitsFor(first, start, value.length);
            let previous = first;
            let index = i;
            let incomplete = value.length > MAX_TOKEN_CHARS;
            let ambiguous = false;
            while (start + chunk.length === first.content.length && value.length < MAX_TOKEN_CHARS) {
                // A table has several regions per screen row. Find only its
                // own next cell, never concatenate a neighboring column.
                const nextIndex = regions.findIndex((r, n) => n > index && r.row === previous.row + 1 && r.key === previous.key);
                const next = regions[nextIndex];
                if (!next || (!paragraphWrap && !next.isWrapped)) break;
                const decision = continuation(previous, next, value, kind, proseRight);
                if (!decision) break;
                if (decision === 'ambiguous') { ambiguous = true; break; }
                const leading = tokenPattern.exec(next.content);
                if (!leading) break;
                if (value.length + leading[0].length > MAX_TOKEN_CHARS) { incomplete = true; break; }
                value += leading[0];
                units.push(...unitsFor(next, 0, leading[0].length));
                if (kind === 'path') pathContinuationEnds.set(next, leading[0].length);
                previous = next;
                index = nextIndex;
                if (leading[0].length !== next.content.length) break;
            }
            const following = regions.find(r => r.row === previous.row + 1 && r.key === previous.key);
            const reachesEnd = units.at(-1)?.cell.col + units.at(-1)?.cell.width === previous.end;
            // A full row followed by an ordinary word cannot establish
            // whether the token ends there, even when prose follows that
            // word ("download.ap" / "k then ..." is a real renderer output).
            // Read and size limits have the same uncertainty.
            // Preserve the selected text but do not offer a guessed target.
            if (reachesEnd && value.length === MAX_TOKEN_CHARS && following && continuation(previous, following, value, kind, proseRight)) incomplete = true;
            if (reachesEnd && paragraphWrap && ((previous.row === unreadTailBoundary)
                || (sameRegion(previous, following) && !following.isWrapped && !previous.code
                    && (proseRight?.get(previous) ?? previous.right) - previous.end <= 1
                    && /^[A-Za-z]+(?:[.,;:!?]*(?:\s|$))/.test(following.content)))) incomplete = true;
            if (ambiguous || incomplete) {
                candidates.push({ value, segments: segmentsFor(units), units, incomplete: true, ambiguous });
                continue;
            }
            if (kind === 'url') {
                if (!regex) continue;
                const parsed = new RegExp(regex.source, regex.flags.replace(/g/g, '')).exec(value);
                if (!parsed || parsed.index !== 0 || !httpTarget(parsed[0])) continue;
                value = parsed[0];
                units = units.slice(0, value.length);
            }
            candidates.push({ value, segments: segmentsFor(units), units });
        }
    }
    return candidates;
}

function collectOscLinks(rows, regions, proseRight) {
    const links = [];
    for (const row of rows) for (const cell of row.cells) {
        if (!cell.uri) continue;
        const previous = links[links.length - 1];
        const tail = previous && previous.segments[previous.segments.length - 1];
        const before = tail && regions.find(r => r.row === tail.row && tail.start >= r.start && tail.start < r.right);
        const after = regions.find(r => r.row === cell.row && cell.col >= r.start && cell.col < r.right);
        const crossesRow = tail && tail.row + 1 === cell.row && before && after
            && (after.isWrapped || (sameRegion(before, after) && cell.col === after.start
                && (continuation(before, after, previous.value, 'url', proseRight)
                    || (proseRight?.get(before) ?? before.right) - before.end <= 1)));
        if (previous && previous.value === cell.uri && tail
            && ((tail.row === cell.row && tail.end === cell.col) || crossesRow)) {
            if (tail.row === cell.row) tail.end = cell.col + cell.width;
            else previous.segments.push({ row: cell.row, start: cell.col, end: cell.col + cell.width });
        } else links.push({ value: cell.uri,
            segments: [{ row: cell.row, start: cell.col, end: cell.col + cell.width }], authoritative: true });
    }
    return links;
}
function selectedText(row, range) {
    const start = row.row === range.start.row ? range.start.col : 0;
    const end = row.row === range.end.row ? range.end.col : Infinity;
    const from = offsetAt(row, start);
    const to = offsetAt(row, end);
    // Discard empty screen cells, preserving spaces the program printed.
    return row.text.slice(from, Math.min(to, row.printedEnd));
}
function asciiWord(text) { return /^[A-Za-z0-9.,;:!?]$/.test(text); }
// Infer the real prose right edge per region: bounded-width renderers
// (newer claude caps prose well below the terminal width) leave a wide but
// consistent right margin, so wrap-gap evidence must measure against the
// prose edge, not the terminal edge. Shared by the paragraph fold AND the
// URL/path continuation judgment — both wrap evidence, one reference frame.
function inferProseRight(regions, paragraphWrap, alternate) {
    const proseRight = new Map();
    if (!paragraphWrap || !alternate) return proseRight;
    for (let i = 0; i < regions.length;) {
        const run = [regions[i++]];
        while (i < regions.length && sameRegion(run.at(-1), regions[i])) run.push(regions[i++]);
        if (run.length < 3 || run[0].table || run[0].code) continue;
        const right = Math.max(...run.map(r => r.end));
        // Infer a bounded prose edge from repeated long rows in this
        // region. A short continuation or final row need not reach it.
        const alignedEnds = run.filter(r => right - r.end <= 4).length >= 2;
        // English word wrapping leaves gaps as wide as the next word.
        // For a quote with at least three boundaries, require every next
        // word to overflow one shared edge. Keep indented code, list items,
        // explicit Markdown breaks and non-English runs out of this rule.
        const wordWrappedQuote = run.length >= 4 && run.every(r => r.quote
            && r.start === r.indent + 2 && !ITEM.test(r.content)
            && /[A-Za-z]{2,} [A-Za-z]{2,}/.test(r.content)
            && !/ {2,}$/.test(r.text.slice(0, r.printedEnd)))
            && run.slice(1).every((next, n) => {
                const head = next.content.match(/^\S+/);
                return head && tokenWidth(next, head[0].length) + 1 > right - run[n].end;
            });
        if (right > run[0].right / 3 && (alignedEnds || wordWrappedQuote)) {
            for (const r of run) proseRight.set(r, Math.min(right, r.right));
        }
    }
    return proseRight;
}

// Glue for a row-boundary join, shared by the paragraph fold (rule path)
// and the manual unwrap dialog (user path). Chinese prose borrows general
// punctuation (… — “ ” →) that no CJK block covers, so punctuation gets
// its own class. Han against ASCII takes a pangu space: the wrap eats the
// source's space at that boundary (2026-10-09 field report: claude限宽 /
// 逐边界trace / 4.2.47我加的).
function glueSeparator(prevRegion, nextRegion, previous, proseRight) {
    const tailChar = prevRegion.content.slice(-1);
    const headChar = nextRegion.content[0];
    const punct = /[⺀-〿‐-‧←-⇿！-｠￠-￦]/u;
    const han = /[㐀-鿿豈-﫿]/u;
    if (punct.test(tailChar) || punct.test(headChar)) return '';
    if (han.test(tailChar) && han.test(headChar)) return '';
    if (han.test(tailChar) || han.test(headChar)) return ' ';
    if (asciiWord(tailChar) && asciiWord(headChar)) {
        // A row filled to the edge with no printed trailing space can hide
        // either a wrap-eaten word boundary ("under this|registered") or a
        // TUI width cut landing mid-token ("zmatic|oo", field report
        // tui-bug3). The next row's first token disambiguates: prose
        // resumes with an ordinary word (short, then whitespace), while a
        // mid-token cut resumes inside one long delimiter-dense run
        // (JSON/URL/identifier tail).
        const gap = (proseRight.get(prevRegion) ?? prevRegion.right) - prevRegion.end;
        const tailSpace = /\s/.test(previous.text.slice(0, previous.printedEnd).slice(-1));
        const nextRun = /[^\s]+/.exec(nextRegion.content)?.[0] ?? '';
        const midWord = gap <= 1 && !tailSpace
            && /[\\/.?&#%=_~+\-"'][\dA-Za-z]|[\dA-Za-z][\\/.?&#%=_~\-"']/.test(nextRun.slice(0, 16));
        return midWord ? '' : ' ';
    }
    if (/\s/.test(previous.text.slice(0, previous.printedEnd).slice(-1))) return ' ';
    // No class matched: for the rule this keeps the line break; a manual
    // join (the user checked the box) defaults to tight — a space is only
    // restored when evidence says the wrap ate one.
    return null;
}

function foldSelection(rows, regions, range, candidates, paragraphWrap, alternate, proseRight) {
    let text = '';
    let foldedText = '';
    let previous = null;
    // Per logical line (text.split('\n')) boundary data for the manual
    // unwrap dialog: `join` is what the line contributes when glued onto
    // the line above (TUI indent stripped — the same slice the rule's
    // `part` uses; xterm soft-wrapped rows append verbatim), `glue` the
    // separator for a manual join (null glue class → tight), `ruleJoined`
    // whether the heuristic folded this line. lines[0] has no boundary
    // above, so its join is the raw line and its checkbox stays disabled.
    // Rule and manual paths share one glue ladder, so a manual re-join
    // with the rule's boxes can reproduce foldedText exactly.
    const lines = [];
    for (let i = 0; i < rows.length; i++) {
        const row = rows[i];
        if (row.row < range.start.row || row.row > range.end.row) continue;
        if (row.row === range.end.row && range.end.col === 0) break;
        const selected = selectedText(row, range);
        // Region lookups lifted out of the rule gate: manual joins need
        // glue/join for every boundary, not just the ones the heuristic
        // folds (paragraphWrap=false keeps ruleJoined false everywhere
        // but leaves the manual data usable).
        const prevRegion = previous ? regions.find(r => r.row === previous.row && !r.table) : null;
        const nextRegion = regions.find(r => r.row === row.row && !r.table);
        // Filename split across a hard newline: strong evidence joins (and
        // keeps the manual checkbox pre-checked); a merely plausible suffix
        // stays unchecked but defaults to a tight join in the dialog.
        // Same enablement as the token stitch (paragraphWrap && alternate):
        // a normal-buffer fold must not join what the link scanner refuses
        // to stitch (2026-11-21 review).
        const suffix = paragraphWrap && alternate && previous && !row.isWrapped
            ? suffixBoundary(prevRegion, nextRegion, null) : null;
        let boundaryGlue = null;
        if (!previous || !row.isWrapped) {
            const crossing = previous && candidates.find(c => !c.authoritative && !c.incomplete
                && c.segments.some(s => s.row === previous.row && intersects(s, range))
                && c.segments.some(s => s.row === row.row && intersects(s, range)));
            let joinSlice = null;
            if (previous) {
                if (crossing && prevRegion && nextRegion && !prevRegion.code) boundaryGlue = '';
                else if (suffix) boundaryGlue = '';
                else if (prevRegion && nextRegion) boundaryGlue = glueSeparator(prevRegion, nextRegion, previous, proseRight);
                joinSlice = nextRegion ? selected.slice(offsetAt(row, nextRegion.start)) : selected.replace(/^[ \t]+/, '');
            }
            lines.push({ join: joinSlice ?? selected, glue: boundaryGlue ?? '', ruleJoined: false });
        } else lines[lines.length - 1].join += selected;
        text += previous && !row.isWrapped ? '\n' + selected : selected;
        let separator = previous ? '\n' : '';
        let part = selected;
        if (previous && row.isWrapped) separator = '';
        else if (previous && paragraphWrap) {
            const crossing = candidates.find(c => !c.authoritative && !c.incomplete && c.segments.some(s => s.row === previous.row && intersects(s, range))
                && c.segments.some(s => s.row === row.row && intersects(s, range)));
            if (suffix && prevRegion && nextRegion && !prevRegion.code) {
                separator = suffix === 'join' ? '' : '\n';
                if (separator !== '\n') part = part.slice(offsetAt(row, nextRegion.start));
            } else if (crossing && prevRegion && nextRegion && !prevRegion.code) {
                separator = '';
                part = part.slice(offsetAt(row, nextRegion.start));
            } else if (alternate && prevRegion && nextRegion && !prevRegion.code
                && !candidates.some(c => c.incomplete && c.segments.some(s => s.row === previous.row))
                && sameRegion(prevRegion, nextRegion)) {
                const head = nextRegion.content.match(/^\S+/);
                const gap = (proseRight.get(prevRegion) ?? prevRegion.right) - prevRegion.end;
                // A continuation's first token cannot fit the remaining gap.
                // Use the terminal edge for full-width renderers;
                // inferProseRight supplies a bounded edge only after several
                // rows establish it. Two similar row ends alone also occur
                // in explicit Markdown hard breaks, so they cannot justify
                // a join. The tail/head rules below decide the glue.
                if (head && tokenWidth(nextRegion, head[0].length) + 1 > gap) {
                    separator = boundaryGlue ?? '\n';
                    if (separator !== '\n') part = part.slice(offsetAt(row, nextRegion.start));
                }
            }
        }
        if (separator === ' ' && /\s$/.test(foldedText)) separator = '';
        foldedText += separator + part;
        if (previous && separator !== '\n' && !row.isWrapped) lines[lines.length - 1].ruleJoined = true;
        previous = row;
    }
    return { text, foldedText, lines };
}

export function captureTerminalSelection(term, range, { paragraphWrap = true, urlRegex } = {}) {
    if (!term || !range || compare(range.start, range.end) >= 0 || !term.buffer?.active?.getLine) return null;
    const buffer = term.buffer.active;
    if (!Number.isFinite(buffer.length) || !Number.isFinite(term.cols)) return null;
    const first = Math.max(0, range.start.row - CONTEXT_ROWS);
    const last = Math.min(buffer.length - 1, range.end.row + CONTEXT_ROWS);
    const rows = [];
    for (let y = first; y <= last; y++) {
        const row = readRow(term, y);
        if (row) rows.push(row);
    }
    const alternate = buffer.type === 'alternate';
    const regions = regionsFor(rows, term.cols, alternate);
    // Computed once, shared by OSC-link stitching, token continuation and
    // the paragraph fold: all three need the wrap-gap reference frame.
    const proseRight = inferProseRight(regions, paragraphWrap, alternate);
    const oscLinks = collectOscLinks(rows, regions, proseRight);
    // Blank rows produce no regions. Only the final scanned row can border
    // unread content; a scanned blank row already terminates a token.
    const unreadTailBoundary = last < buffer.length - 1 ? last : null;
    const tokens = collectTokens(regions, 'url', urlRegex, paragraphWrap && alternate, unreadTailBoundary, proseRight);
    const links = [...oscLinks, ...tokens.filter(t => !t.incomplete && !t.units.some(u => u.cell.uri))];
    const pathTokens = collectTokens(regions, 'path', null, paragraphWrap && alternate, unreadTailBoundary, proseRight);
    const paths = pathTokens.filter(p => !p.incomplete && !p.units.some(u => u.cell.uri)
        && !links.some(l => l.segments.some(s => p.segments.some(t => t.row === s.row && t.start < s.end && t.end > s.start))));
    const selectedLinks = links.filter(l => l.segments.some(s => intersects(s, range)))
        .sort((a, b) => a.segments[0].row - b.segments[0].row || a.segments[0].start - b.segments[0].start);
    const selectedPaths = paths.filter(p => p.segments.some(s => intersects(s, range)));
    const copying = foldSelection(rows, regions, range, [...tokens, ...pathTokens], paragraphWrap, alternate, proseRight);
    let pathText = null;
    if (selectedPaths.length === 1) {
        const path = selectedPaths[0];
        const covered = rows.every(r => r.cells.every(c => !/\S/.test(c.text)
            || !intersects({ row: r.row, start: c.col, end: c.col + c.width }, range)
            || path.segments.some(s => s.row === r.row && c.col >= s.start && c.col < s.end)));
        // For a complete token on one row, the user's selection decides
        // the target. Wrapped paths still need their reconstructed value.
        if (covered) pathText = path.segments.length > 1 ? path.value : copying.text.trim();
    }
    return { ...copying, urls: [...new Set(selectedLinks.map(l => l.value))],
        links: selectedLinks.map(({ value, segments }) => ({ url: value, segments })), pathText,
        bufferType: buffer.type, cols: term.cols };
}

// Map a browser DOM selection inside the terminal's row tree onto buffer
// cell coordinates. WKWebView (omtn desktop/iOS shells) can paint a real
// WebKit selection while xterm's own selection model stays empty — that
// path used to copy raw DOM text, so the fold button reproduced the raw
// lines (trailing line breaks and indentation included).
// `sel` defaults to document.getSelection(); passed through for tests.
export function domSelectionToRange(term, el, sel) {
    const selection = sel
        || (typeof document !== 'undefined' && document.getSelection ? document.getSelection() : null);
    if (!selection || selection.rangeCount === 0 || selection.isCollapsed) return null;
    const rowsContainer = el && el.querySelector ? el.querySelector('.xterm-rows') : null;
    if (!rowsContainer) return null;
    const rowDivs = Array.from(rowsContainer.children);
    const point = (node, offset) => {
        if (!node) return null;
        let domRow = node.nodeType === 3 /* TEXT_NODE */ ? node.parentElement : node;
        while (domRow && domRow.parentElement !== rowsContainer) domRow = domRow.parentElement;
        if (!domRow) return null;
        const rowIndex = rowDivs.indexOf(domRow);
        if (rowIndex < 0) return null;
        const bufferRow = (term.buffer.active.viewportY || 0) + rowIndex;
        // Row-internal UTF-16 offset: a text node adds its preceding
        // siblings (renderer spans split text runs); an element node's
        // offset counts children.
        let units = 0;
        if (node.nodeType === 3) {
            units = offset;
            for (let sib = node.previousSibling; sib; sib = sib.previousSibling) units += (sib.textContent || '').length;
        } else {
            for (let i = 0; i < offset && i < domRow.childNodes.length; i++) units += (domRow.childNodes[i].textContent || '').length;
        }
        const line = term.buffer.active.getLine(bufferRow);
        if (!line) return null;
        let col = 0;
        let acc = 0;
        for (let c = 0; c < term.cols; c++) {
            const cell = line.getCell(c);
            if (!cell || cell.getWidth() === 0) continue;
            if (acc >= units) { col = c; break; }
            acc += (cell.getChars() || ' ').length;
            col = c + cell.getWidth();
        }
        return { row: bufferRow, col };
    };
    const anchor = point(selection.anchorNode, selection.anchorOffset);
    const focus = point(selection.focusNode, selection.focusOffset);
    if (!anchor || !focus) return null;
    const forward = anchor.row < focus.row || (anchor.row === focus.row && anchor.col <= focus.col);
    return forward ? { start: anchor, end: focus } : { start: focus, end: anchor };
}

export function terminalSelectionLinkAtCell(term, row, col, options) {
    const snapshot = captureTerminalSelection(term, {
        start: { row, col }, end: { row, col: col + 1 },
    }, options);
    const link = snapshot && snapshot.links[0];
    if (!link) return null;
    const first = link.segments[0];
    const last = link.segments[link.segments.length - 1];
    return { url: link.url, range: {
        start: { row: first.row, col: first.start }, end: { row: last.row, col: last.end },
    } };
}

// Use the same candidates for desktop hover/click and the selection menu.
// Replacing the line-only detector prevents it from offering a cut-off URI.
export function terminalSelectionLinkProvider(term, optionsForSelection, openExternalUrl) {
    return {
        provideLinks(line, callback) {
            const result = captureTerminalSelection(term, {
                start: { row: line - 1, col: 0 }, end: { row: line - 1, col: term.cols },
            }, optionsForSelection());
            callback((result?.links || []).map(link => {
                const first = link.segments[0];
                const last = link.segments.at(-1);
                return { text: link.url, range: {
                    start: { x: first.start + 1, y: first.row + 1 },
                    end: { x: last.end, y: last.row + 1 },
                }, activate(event) {
                    if (event && (event.ctrlKey || event.metaKey)) openExternalUrl?.(link.url);
                } };
            }));
        },
    };
}
