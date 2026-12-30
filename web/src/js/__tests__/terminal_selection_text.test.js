// @vitest-environment jsdom
import { readSource } from './helpers/source.js';
import { afterAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { createRequire } from 'node:module';
import * as selection from '../terminal_selection_text.js';
import * as runtime from '../terminal_runtime.js';
import * as helpers from '../long_press_helpers.js';
import * as pathLinks from '../terminal_path_links.js';

const require = createRequire(import.meta.url);
const { Terminal } = require('@xterm/xterm');
const here = import.meta.dirname;
const evidence = resolve(here, '../../../../docs/testing/tui-wrap-research');
const input = readFileSync(resolve(evidence, 'source.md'), 'utf8');
const expected = runtime.extractTerminalHttpUrls(input);
const regex = runtime.WEB_LINKS_URL_REGEX;
const terminals = [];
const cached = new Map();
const write = (term, text) => new Promise(done => term.write(text, done));

async function recordedTerm(app, cols) {
    const key = `${app}:${cols}`;
    if (cached.has(key)) return cached.get(key);
    const recording = JSON.parse(readFileSync(resolve(evidence, `${app}.capture.json`)));
    const term = new Terminal({ cols: recording.cols, rows: recording.rows, allowProposedApi: true });
    terminals.push(term);
    for (const event of recording.records) {
        if (event.resize) {
            if (term.cols === cols) break;
            term.resize(...event.resize);
        } else await write(term, Buffer.from(event.data, 'base64'));
    }
    cached.set(key, term);
    return term;
}
function fullRange(term) {
    return { start: { row: 0, col: 0 }, end: { row: term.buffer.active.length - 1, col: term.cols } };
}
function blockRange(term, label) {
    const buffer = term.buffer.active;
    let start = -1;
    for (let row = 0; row < buffer.length; row++) {
        if (buffer.getLine(row).translateToString(true).includes(label)) { start = row; break; }
    }
    if (start < 0) throw new Error(`Missing recorded block: ${label}`);
    let end = start;
    while (end + 1 < buffer.length && buffer.getLine(end + 1).translateToString(true).trim()) end++;
    return { start: { row: start, col: 0 }, end: { row: end, col: term.cols } };
}
function snapshot(term, range = fullRange(term), options = {}) {
    return selection.captureTerminalSelection(term, range, { urlRegex: regex, ...options });
}
async function customTerm(text, cols = 40, alternate = true) {
    const term = new Terminal({ cols, rows: 12, allowProposedApi: true });
    terminals.push(term);
    await write(term, (alternate ? '\x1b[?1049h' : '') + text);
    return term;
}
afterAll(() => terminals.forEach(term => term.dispose()));

describe('selection reconstruction on recorded fullscreen output', () => {
    for (const app of ['claude', 'codex']) for (const cols of [40, 80, 120]) {
        it(`${app} ${cols} columns reconstructs unambiguous targets without adding prose`, async () => {
            const term = await recordedTerm(app, cols);
            expect(term.buffer.active.type).toBe('alternate');
            // At 80 cols Claude renders a full URL row followed by "then
            // continue ...". The same cells could be a URL ending in
            // "apkthen" followed by "continue ...". Without OSC 8 neither
            // target can be established; do not offer a guessed prefix.
            const targets = expected.filter(url => !(app === 'claude' && cols === 80 && url === expected[1]))
                .map(url => app === 'codex' && url.endsWith('/继续测试')
                    ? input.match(/^CJK URL: (\S+)/m)[1] : url);
            expect(snapshot(term).urls).toEqual(targets);
            expect(snapshot(term).urls.some(url => url.endsWith('apkthen'))).toBe(false);
        });
        it(`${app} ${cols} columns preserves code and diff lines and indentation`, async () => {
            const term = await recordedTerm(app, cols);
            for (const label of ['def example():', '- removed_line']) {
                const result = snapshot(term, blockRange(term, label));
                expect(result.foldedText).toBe(result.text);
            }
        });
        it(`${app} ${cols} columns keeps a table as selected, with links confined to cells`, async () => {
            const term = await recordedTerm(app, cols);
            const range = blockRange(term, app === 'claude' ? '┌' : 'Name');
            const result = snapshot(term, range);
            expect(result.foldedText).toBe(result.text);
            expect(result.urls).toEqual([expected.find(url => url.includes('/table/'))]);
        });
    }
    for (const app of ['claude', 'codex']) for (const cols of [80, 120]) {
        it(`${app} ${cols} columns preserves English word separators`, async () => {
            const term = await recordedTerm(app, cols);
            const result = snapshot(term, blockRange(term, 'English paragraph:'));
            expect(result.foldedText.trim()).toBe(input.match(/^English paragraph: .+/m)[0]);
            expect(result.foldedText).not.toContain('papaquebec');
        });
    }
    for (const app of ['claude', 'codex']) {
        it(`${app} completes a six-row URL from only its final fragment`, async () => {
            const term = await recordedTerm(app, 40);
            const range = blockRange(term, 'Raw URL:');
            const last = range.end.row;
            const line = term.buffer.active.getLine(last).translateToString(true);
            const selected = { start: { row: last, col: line.length - 8 }, end: { row: last, col: line.length } };
            const result = snapshot(term, selected);
            expect(result.urls).toEqual([expected[0]]);
            expect(result.text).toBe(line.slice(-8));
            expect(result.foldedText).toBe(line.slice(-8));
        });
        it(`${app} recognizes only the path selection despite nearby labels and URLs`, async () => {
            const term = await recordedTerm(app, 80);
            const range = blockRange(term, 'Path:');
            const firstLine = term.buffer.active.getLine(range.start.row).translateToString(true);
            range.start.col = firstLine.indexOf('/tmp/');
            range.end.col = term.buffer.active.getLine(range.end.row).translateToString(true).length;
            const result = snapshot(term, range);
            expect(result.pathText).toBe(input.match(/^Path: (.+)/m)[1]);
            expect(result.urls).toEqual([]);
            expect(result.foldedText).not.toContain('Path:');
        });
    }
});

describe('position and boundary invariants with real xterm cells', () => {
    it('preserves selected printed spaces and source indentation', async () => {
        const term = await customTerm('  code  ');
        expect(snapshot(term, { start: { row: 0, col: 0 }, end: { row: 0, col: 8 } }))
            .toMatchObject({ text: '  code  ', foldedText: '  code  ' });
    });
    it('does not offer a target when its continuation exceeds the read limit', async () => {
        const term = new Terminal({ cols: 40, rows: 80, allowProposedApi: true });
        terminals.push(term);
        await write(term, '\x1b[?1049h  https://example.com/' + 'a'.repeat(16)
            + ('\r\n  ' + 'b-'.repeat(18)).repeat(70));
        expect(snapshot(term, { start: { row: 0, col: 2 }, end: { row: 0, col: 10 } }).urls).toEqual([]);
    });
    it('does not guess whether a bare word after a full URL row is a suffix', async () => {
        const term = await customTerm('  https://example.com/download.apk\r\n  then', 36);
        const result = snapshot(term, { start: { row: 0, col: 2 }, end: { row: 1, col: 6 } });
        expect(result.urls).toEqual([]);
        expect(result.foldedText).toBe(result.text);
    });
    it('keeps source line breaks without needing syntax colors', async () => {
        const term = await customTerm('  const first = "a very long string";\r\n  return second + third;', 40);
        const result = snapshot(term, { start: { row: 0, col: 0 }, end: { row: 1, col: 26 } });
        expect(result.foldedText).toBe(result.text);
    });
    it('preserves punctuation and a word separator in prose', async () => {
        const term = await customTerm('  alpha bravo charlie.\r\n  delta echo foxtrot', 25);
        expect(snapshot(term, { start: { row: 0, col: 2 }, end: { row: 1, col: 20 } }).foldedText)
            .toBe('alpha bravo charlie. delta echo foxtrot');
    });
    // CJK paragraphs were the original field-report shape (2026-10-08): the
    // recorded evidence is English-only, so pin the CJK concatenation paths
    // explicitly — full-width punctuation tails, CJK heads, and mixed runs.
    it('folds a pure CJK paragraph across rows without inserting anything', async () => {
        const l1 = '这是一段比较长的中文文本用来测试跨行折叠，第一行结尾';
        const l2 = '第二行接着输出更多中文内容，这是常见的段落形态。';
        const term = await customTerm(`  ${l1}\r\n  ${l2}`, 80);
        const result = snapshot(term, { start: { row: 0, col: 2 }, end: { row: 1, col: 80 } });
        expect(result.foldedText).toBe(`${l1}${l2}`);
    });
    it('folds a CJK paragraph whose tail is an English word and head is CJK', async () => {
        const l1 = '这段中文里嵌着 English word 和数字 123，跨越';
        const l2 = '两行输出，折叠后应保持为同一段落。';
        const term = await customTerm(`  ${l1}\r\n  ${l2}`, 80);
        const result = snapshot(term, { start: { row: 0, col: 2 }, end: { row: 1, col: 80 } });
        expect(result.foldedText).toBe(`${l1}${l2}`);
    });
    // WKWebView (omtn shells) paints a real DOM selection while xterm's own
    // selection model stays empty; the fold path needs the DOM endpoints
    // reverse-mapped onto buffer cells or it degrades to raw text.
    const rowDom = (lines) => {
        const host = document.createElement('div');
        const rows = document.createElement('div');
        rows.className = 'xterm-rows';
        for (const line of lines) {
            const row = document.createElement('div');
            row.textContent = line;
            rows.appendChild(row);
        }
        host.appendChild(rows);
        return { host, rows };
    };
    const fakeSelection = (anchorNode, anchorOffset, focusNode, focusOffset) => ({
        rangeCount: 1, isCollapsed: false, anchorNode, anchorOffset, focusNode, focusOffset,
    });
    // Newer claude caps prose at a max width below the terminal width: the
    // right margin is WIDE but its edge is aligned across the paragraph —
    // same wrap signature as a full-width render, must fold (2026-10-08
    // omtn-macos field report: 100 cols, ~60-col rows, ~35-col margin).
    it('folds CJK bounded-width lines whose right margin is wide but aligned', async () => {
        const l1 = '新版 claude 的正文排版有最大宽度限制，不会铺满整个终端宽度，右侧留下';
        const l2 = '一致的空白，这种形态的行尾余宽很大但边缘对齐，应识别为折行续接。';
        const term = await customTerm(`  ${l1}\r\n  ${l2}`, 100);
        expect(snapshot(term, { start: { row: 0, col: 2 }, end: { row: 1, col: 80 } }).foldedText)
            .toBe(`${l1}${l2}`);
    });
    it('keeps two bounded-width English rows separate without enough width evidence', async () => {
        const l1 = 'The bounded-width renderer leaves a wide right margin that';
        const l2 = 'stays aligned across the paragraph, which is still a wrap.';
        const term = await customTerm(`  ${l1}\r\n  ${l2}`, 100);
        expect(snapshot(term, { start: { row: 0, col: 2 }, end: { row: 1, col: 70 } }).foldedText)
            .toBe(`${l1}\n  ${l2}`);
    });
    it('does not join short hard lines with ragged ends', async () => {
        const term = await customTerm('  Hard break first line.' + String.fromCharCode(13,10) + '  Hard break second line.', 100);
        expect(snapshot(term, { start: { row: 0, col: 2 }, end: { row: 1, col: 26 } }).foldedText)
            .toContain('\n');
    });
    it('maps a single-row DOM selection onto cell columns', async () => {
        const term = await customTerm('  alpha bravo charlie', 30);
        const { rows } = rowDom(['  alpha bravo charlie']);
        expect(selection.domSelectionToRange(term, rows.parentElement,
            fakeSelection(rows.children[0].firstChild, 2, rows.children[0].firstChild, 7)))
            .toEqual({ start: { row: 0, col: 2 }, end: { row: 0, col: 7 } });
    });
    it('doubles the column for CJK text (UTF-16 units to cells)', async () => {
        const term = await customTerm('  中文段落甲中文段落乙', 30);
        const { rows } = rowDom(['  中文段落甲中文段落乙']);
        // offset 5 = after the two spaces + three CJK chars (3 UTF-16 units)
        expect(selection.domSelectionToRange(term, rows.parentElement,
            fakeSelection(rows.children[0].firstChild, 5, rows.children[0].firstChild, 9)))
            .toEqual({ start: { row: 0, col: 8 }, end: { row: 0, col: 16 } });
    });
    it('maps a two-row DOM selection spanning the fold boundary', async () => {
        const l1 = '这是一段比较长的中文文本用来测试跨行折叠，第一行结尾';
        const l2 = '第二行接着输出更多中文内容，这是常见的段落形态。';
        const term = await customTerm(`  ${l1}\r\n  ${l2}`, 80);
        const { rows } = rowDom([`  ${l1}`, `  ${l2}`]);
        const range = selection.domSelectionToRange(term, rows.parentElement,
            fakeSelection(rows.children[0].firstChild, 2, rows.children[1].firstChild, l2.length + 2));
        expect(range).toEqual({ start: { row: 0, col: 2 }, end: { row: 1, col: 50 } });
        // The recovered range must actually fold — the user-facing symptom
        // was the fold button emitting raw lines with breaks and spaces.
        expect(snapshot(term, range).foldedText).toBe(`${l1}${l2}`);
    });
    it('rejects a selection whose endpoints live outside the row tree', async () => {
        const term = await customTerm('  text', 20);
        const outside = document.createElement('div');
        outside.textContent = 'elsewhere';
        expect(selection.domSelectionToRange(term, outside,
            fakeSelection(outside.firstChild, 0, outside.firstChild, 4))).toBeNull();
    });
    it('does not consume spaces printed on a soft continuation as URL gutter', async () => {
        const term = await customTerm('https://example.com/a  tail', 21, false);
        const result = snapshot(term, { start: { row: 0, col: 0 }, end: { row: 1, col: 6 } });
        expect(result.text).toBe('https://example.com/a  tail');
        expect(result.urls).toEqual(['https://example.com/a']);
    });
    it('reconstructs a Windows path without removing its backslashes', async () => {
        const term = await customTerm('  C:\\Users\\tester\\Documents\\\r\n  long-folder\\source.rs:123:45', 38);
        const result = snapshot(term, { start: { row: 0, col: 2 }, end: { row: 1, col: 30 } });
        expect(result.pathText).toBe('C:\\Users\\tester\\Documents\\long-folder\\source.rs:123:45');
    });
    it('only offers the touched adjacent URL even when both share nearly all text', async () => {
        const first = 'https://example.com/shared/first';
        const second = 'https://example.com/shared/second';
        const term = await customTerm(`  ${first}\r\n  ${second}`, 80);
        const range = { start: { row: 1, col: 29 }, end: { row: 1, col: 34 } };
        expect(snapshot(term, range).urls).toEqual([second]);
        expect(selection.terminalSelectionLinkAtCell(term, 1, 29, { urlRegex: regex }).url).toBe(second);
        const oldModule = window.__omtTerminalSelectionText;
        window.__omtTerminalSelectionText = selection;
        try {
            expect(runtime.terminalHttpUrlAtCell(term.buffer.active, 1, 29, term.cols, term)).toBe(second);
        } finally { window.__omtTerminalSelectionText = oldModule; }
    });
    it('copies only selected prose, without its neighboring link', async () => {
        const term = await customTerm('  https://example.com/shared/first\r\n\r\n  Selected prose\r\n\r\n  more context');
        const result = snapshot(term, { start: { row: 2, col: 2 }, end: { row: 2, col: 16 } });
        expect(result).toMatchObject({ text: 'Selected prose', foldedText: 'Selected prose', urls: [], pathText: null });
    });
    it('uses OSC 8 targets for labels, including CJK punctuation, and rejects non-HTTP targets', async () => {
        const uri = 'https://example.com/中文（完整目标）';
        const term = await customTerm(`\x1b]8;;${uri}\x1b\\中🙂é label\x1b]8;;\x1b\\\r\n\x1b]8;;javascript:alert(1)\x1b\\unsafe\x1b]8;;\x1b\\`);
        expect(snapshot(term, { start: { row: 0, col: 2 }, end: { row: 0, col: 4 } }).urls).toEqual([uri]);
        expect(snapshot(term, { start: { row: 1, col: 0 }, end: { row: 1, col: 6 } }).urls).toEqual([]);
    });
    it('keeps ordinary shell hard lines separate and uses the following soft-wrap flag', async () => {
        const term = await customTerm('https://example.com/abcdefghij\r\nNext paragraph', 20, false);
        const result = snapshot(term);
        expect(result.text).toBe('https://example.com/abcdefghij\nNext paragraph' + '\n'.repeat(9));
        expect(result.foldedText).toBe(result.text);
        expect(result.urls).toEqual(['https://example.com/abcdefghij']);
    });
    it('preserves a space printed at the soft-wrap boundary', async () => {
        const term = await customTerm('alpha beta gamma delta', 11, false);
        const range = { start: { row: 0, col: 0 }, end: { row: 1, col: 11 } };
        const result = snapshot(term, range);
        expect(result.text).toBe('alpha beta gamma delta');
        expect(result.foldedText).toBe(result.text);
    });
    it('never turns two absolute paths into one path', async () => {
        const term = await customTerm('  /tmp/one\r\n  /tmp/two');
        expect(snapshot(term, { start: { row: 0, col: 2 }, end: { row: 1, col: 10 } }).pathText).toBeNull();
    });
    it('freezes a target and copy text before a repaint', async () => {
        const term = await customTerm('\x1b]8;;https://example.com/first\x1b\\label\x1b]8;;\x1b\\');
        const before = snapshot(term, { start: { row: 0, col: 0 }, end: { row: 0, col: 5 } });
        await write(term, '\x1b[2J\x1b[H\x1b]8;;https://example.com/second\x1b\\other\x1b]8;;\x1b\\');
        expect(before).toMatchObject({ text: 'label', foldedText: 'label', urls: ['https://example.com/first'] });
        expect(snapshot(term).urls).toEqual(['https://example.com/second']);
    });
    it('turning paragraph reconstruction off keeps hard breaks and OSC 8 recognition', async () => {
        const term = await recordedTerm('codex', 80);
        const range = blockRange(term, 'URL with prose:');
        const result = snapshot(term, range, { paragraphWrap: false });
        expect(result.foldedText).toBe(result.text);
        expect(result.urls).toEqual([expected[1]]);
    });
    it('desktop hover and modifier-click use the full multi-row target', async () => {
        const term = await recordedTerm('claude', 40);
        const range = blockRange(term, 'Raw URL:');
        const open = vi.fn();
        const provider = selection.terminalSelectionLinkProvider(term, () => ({ urlRegex: regex }), open);
        let links;
        provider.provideLinks(range.end.row + 1, result => { links = result; });
        expect(links).toHaveLength(1);
        expect(links[0].text).toBe(expected[0]);
        links[0].activate({});
        expect(open).not.toHaveBeenCalled();
        links[0].activate({ ctrlKey: true });
        expect(open).toHaveBeenCalledWith(expected[0]);
    });
});

describe('the real selection module in the shared terminal menu', () => {
    let app;
    beforeEach(() => {
        document.body.innerHTML = '';
        window.__omtTerminalSelectionText = selection;
        window.__omtTerminalRuntime = runtime;
        window.__omtLongPress = helpers;
        window.__omtTerminalPathLinks = pathLinks;
        const source = readSource('js/terminal.js');
        const App = new Function(`return class { ${source} }`)();
        app = new App();
        app.terminals = {};
        app._shellInfo = { mobile_shell: true, platform: 'android' };
        app._terminalT = key => key;
        app.t = key => key;
        app._terminalTHtml = key => key;
        app.escHtml = text => text.replace(/[&<>]/g, '_');
        app._updateSelectionHandles = () => {};
        app._syncAllInputModes = () => {};
        app.showToast = () => {};
        app._hideTerminalSelectionOverlay = () => document.getElementById('terminalSelectionMenu')?.remove();
    });
    it('copies complete targets as separate lines, including a label target', async () => {
        const first = 'https://example.com/first';
        const second = 'https://example.com/second';
        const term = await customTerm(`  ${first}\r\n  \x1b]8;;${second}\x1b\\friendly label\x1b]8;;\x1b\\`, 80);
        const entry = { term, sessionId: 'selection', _selectionRange: { start: { row: 0, col: 2 }, end: { row: 1, col: 16 } } };
        app.terminals.selection = entry;
        const copied = [];
        window.__omtShellBridge = { writeClipboardText: async (_win, _info, { text }) => copied.push(text) };
        app._showTerminalSelectionOverlay(entry, { x: 0, y: 0 });
        document.getElementById('terminalSelectionCopyLink').click();
        const copySub = document.getElementById('terminalSelectionCopySubmenu');
        expect(copySub).not.toBeNull();
        expect([...copySub.querySelectorAll('[data-copy-item]')].map(el => el.textContent)).toEqual([first, second]);
        copySub.querySelector('[data-copy-all]').click();
        expect(copied).toEqual([`${first}\n${second}`]);
    });
    it('opens a partially selected OSC 8 label and copies only that label fragment', async () => {
        const term = await customTerm('\x1b]8;;https://example.com/complete\x1b\\friendly label\x1b]8;;\x1b\\\r\n  unrelated context');
        const entry = { term, sessionId: 'selection', _selectionRange: { start: { row: 0, col: 9 }, end: { row: 0, col: 14 } } };
        app.terminals.selection = entry;
        const opened = [];
        const copied = [];
        window.__omtShellBridge = { openExternalUrl: (_win, _info, { url }) => opened.push(url),
            writeClipboardText: async (_win, _info, { text }) => copied.push(text) };
        app._showTerminalSelectionOverlay(entry, { x: 0, y: 0 });
        expect(entry._pendingSelectionText).toBe('label');
        expect(document.getElementById('terminalSelectionOpenLink').title).toBe('https://example.com/complete');
        document.getElementById('terminalSelectionOpenLink').click();
        expect(opened).toEqual(['https://example.com/complete']);
        await app._copyTerminalSelection(entry);
        expect(copied).toEqual(['label']);
    });
});

// Per-line manual unwrap data: foldSelection exposes `lines` aligned with
// text.split('\n') so the manual unwrap dialog can re-do the joins with the
// user's own checkboxes. The rebuild invariant is the contract: replaying
// the rule's own boxes through the dialog's join algorithm must reproduce
// foldedText exactly, on every corpus shape.
describe('per-line manual unwrap data (lines)', () => {
    const rebuild = result => {
        const display = result.text.split('\n');
        let out = display[0];
        for (let i = 1; i < display.length; i++) {
            if (result.lines[i].ruleJoined) {
                let sep = result.lines[i].glue || '';
                if (sep === ' ' && /\s$/.test(out)) sep = '';
                out += sep + result.lines[i].join;
            } else out += '\n' + display[i];
        }
        return out;
    };
    for (const app of ['claude', 'codex']) for (const cols of [40, 80, 120]) {
        it(`${app} ${cols} columns aligns lines with text and reproduces foldedText`, async () => {
            const term = await recordedTerm(app, cols);
            const ranges = [fullRange(term),
                blockRange(term, app === 'claude' ? '┌' : 'Name'),
                blockRange(term, 'def example():')];
            if (cols !== 40) ranges.splice(1, 0, blockRange(term, 'English paragraph:'));
            for (const range of ranges) {
                const result = snapshot(term, range);
                expect(result.text.split('\n').length, `${app} ${cols}`).toBe(result.lines.length);
                expect(result.lines[0].ruleJoined).toBe(false);
                expect(result.lines[0].join).toBe(result.text.split('\n')[0]);
                expect(rebuild(result), `${app} ${cols}`).toBe(result.foldedText);
            }
        });
    }
    it('joins prose continuations without leading indent and word-boundary glue', async () => {
        const term = await recordedTerm('claude', 80);
        const result = snapshot(term, blockRange(term, 'English paragraph:'));
        const joined = result.lines.filter(l => l.ruleJoined);
        expect(joined.length).toBeGreaterThan(0);
        for (const line of joined) {
            expect(line.join).toBe(line.join.replace(/^[ \t]+/, ''));
            expect(line.glue).toBe(' ');
        }
    });
    it('computes manual glue independent of the rule: han-han tight, han-ascii spaced', async () => {
        const hanHan = await customTerm('  中文段落第一行结尾\r\n  第二行汉字接续上文', 80);
        const r1 = snapshot(hanHan, { start: { row: 0, col: 0 }, end: { row: 1, col: 80 } });
        expect(r1.lines[1].glue).toBe('');
        expect(r1.lines[1].join).toBe('第二行汉字接续上文');
        const hanAscii = await customTerm('  这段中文结束于汉字\r\n  English word 接续行', 80);
        const r2 = snapshot(hanAscii, { start: { row: 0, col: 0 }, end: { row: 1, col: 80 } });
        expect(r2.lines[1].glue).toBe(' ');
    });
    it('glues an edge-filled mid-token JSON cut tight even without the rule joining it', async () => {
        // tui-bug3 shape: row filled exactly to the edge, cut inside
        // "zmaticoo", next row resumes inside the JSON run.
        const l1 = '  {"desc":"' + 'a'.repeat(22) + ' zmatic';
        const l2 = '  oo客户要求","x":1}';
        const term = await customTerm(`${l1}\r\n${l2}`, 40);
        const result = snapshot(term, { start: { row: 0, col: 0 }, end: { row: 1, col: 40 } });
        expect(result.lines[1].glue).toBe('');
        // Manual join with that box reproduces the un-cut token.
        const display = result.text.split('\n');
        expect(display[0].slice(-6)).toBe('zmatic');
        expect(result.lines[1].join.startsWith('oo客户要求')).toBe(true);
    });
    it('restores the word boundary before a delimiter-led run like C++ (review P1-1)', async () => {
        // A regression slipped in when the inline ladder moved into
        // glueSeparator(): the second regex branch gained '+' and glued
        // "aaa|C++" tight. The baseline branch has no '+' — pin it.
        const l1 = '  ' + 'a'.repeat(38);
        const l2 = '  C++ developer';
        const term = await customTerm(`${l1}\r\n${l2}`, 40);
        const result = snapshot(term, { start: { row: 0, col: 0 }, end: { row: 1, col: 40 } });
        expect(result.lines[1].glue).toBe(' ');
        const joined = result.lines.reduce((out, line) => out + line.glue + line.join, '');
        expect(joined).toBe('  ' + 'a'.repeat(38) + ' C++ developer');
    });
    it('keeps manual join data usable when paragraphWrap is off', async () => {
        const term = await recordedTerm('claude', 80);
        const range = blockRange(term, 'English paragraph:');
        const result = snapshot(term, range, { paragraphWrap: false });
        expect(result.foldedText).toBe(result.text);
        expect(result.lines.every(l => !l.ruleJoined)).toBe(true);
        expect(result.lines.length).toBe(result.text.split('\n').length);
        // Manual boxes still rebuild a folded shape.
        const display = result.text.split('\n');
        let out = display[0];
        for (let i = 1; i < display.length; i++) out += result.lines[i].glue + result.lines[i].join;
        expect(out).not.toContain('\n');
    });
});

// Field report 2026-11-20: Claude Code wraps a URL at the phone width, and
// its filename extension lands on the next printed line:
//   http://host/share/h3s-app/h3s-query.
//   apk
// The URL row soft-wraps first (isWrapped continuation), then the extension
// is a hard newline at the same logical indent. Before this fix the token
// stopped at "h3s-query." and WEB_LINKS_URL_REGEX trimmed the dot, so the
// menu offered a wrong truncated target; manual unwrap inserted a space.
describe('filename extension split across soft and hard wraps', () => {
    const splitUrl = 'http://gpu1.example.test/share/h3s-app/h3s-query.apk';
    const rows = [
        '● 需要你做的就两件，都是真机操作',
        '',
        '  1. 装 0.9.4 App 验 EQ 听感（最关键）',
        '',
        '  http://gpu1.example.test/share/h3s-app/h3s-query.',
        '  apk',
        '',
        '  AVD 已验证四项全 PASS',
    ];
    for (const cols of [34, 40, 47, 52, 80]) {
        it(`reconstructs the complete URL at ${cols} columns`, async () => {
            const term = await customTerm(rows.join('\r\n') + '\r\n', cols);
            const result = snapshot(term);
            expect(result.urls).toEqual([splitUrl]);
            expect(result.foldedText).toContain('h3s-query.apk');
            const apk = result.lines.find(line => line.join === 'apk');
            expect(apk).toEqual({ join: 'apk', glue: '', ruleJoined: true });
        });
    }
    it('recognizes a TUI-wrapped link above blank rows in a tall viewport', async () => {
        const url = 'https://EXAMPLE.com:443/release/build.apk';
        const term = await customTerm('  ' + url.slice(0, -3) + '\r\n  apk', 141);
        term.resize(141, 60);
        const result = snapshot(term, { start: { row: 0, col: 2 }, end: { row: 1, col: 5 } });
        expect(result.foldedText).toBe(url);
        expect(result.urls).toEqual([url]);
    });
    it('suppresses an unknown suffix instead of publishing the prefix', async () => {
        const term = await customTerm('  https://example.com/file.\r\n  foo\r\n', 40);
        const result = snapshot(term);
        expect(result.urls).toEqual([]);
        const foo = result.lines.find(line => line.join === 'foo');
        // Offered as a manual tight join, but not auto-folded or published.
        expect(foo).toEqual({ join: 'foo', glue: '', ruleJoined: false });
        expect(result.foldedText).toContain('file.\n  foo');
    });
    it('does not join a sentence period before prose', async () => {
        const term = await customTerm('  https://example.com/download.\r\n  then\r\n', 36);
        const result = snapshot(term);
        expect(result.urls).toEqual([]);
        expect(result.foldedText).toBe(result.text);
    });
    it('resolves the complete target from the suffix row for hover/click', async () => {
        const term = await customTerm(rows.join('\r\n') + '\r\n', 40);
        const buffer = term.buffer.active;
        let apkRow = -1;
        for (let row = 0; row < buffer.length; row++) {
            if (buffer.getLine(row).translateToString(true).trim() === 'apk') { apkRow = row; break; }
        }
        expect(apkRow).toBeGreaterThan(0);
        expect(selection.terminalSelectionLinkAtCell(term, apkRow, 3, { urlRegex: regex }))
            .toMatchObject({ url: splitUrl });
        let links;
        selection.terminalSelectionLinkProvider(term, () => ({ urlRegex: regex }))
            .provideLinks(apkRow + 1, value => { links = value; });
        expect(links.map(link => link.text)).toEqual([splitUrl]);
    });
});

// 2026-11-21 independent review counter-examples: the suffix rule must not
// leak into neighboring blocks, and a plausible-looking suffix must stay
// ambiguous when other evidence (query tail, case, region) says prose.
describe('filename split false positives', () => {
    it('does not stitch a numbered list item onto a full URL row', async () => {
        const term = await customTerm('  https://example.com/abcdefghi12\r\n  1. next item\r\n', 34);
        const result = snapshot(term);
        expect(result.urls).toEqual(['https://example.com/abcdefghi12']);
        expect(result.foldedText).not.toContain('abcdefghi121');
    });
    it('keeps a query tail ambiguous instead of joining the next word', async () => {
        const term = await customTerm('  https://example.com/search?q=download.\r\n  go\r\n', 40);
        const result = snapshot(term);
        expect(result.urls).toEqual([]);
        expect(result.foldedText).toContain('download.\n  go');
    });
    it('does not join a sentence-final URL to a capitalized word', async () => {
        const term = await customTerm('  https://example.com/page.\r\n  Go\r\n', 40);
        const result = snapshot(term);
        expect(result.urls).toEqual([]);
        expect(result.foldedText).toContain('page.\n  Go');
    });
    it('still joins a compound extension split', async () => {
        const term = await customTerm('  https://example.com/backup.\r\n  tar.gz\r\n', 40);
        expect(snapshot(term).urls).toEqual(['https://example.com/backup.tar.gz']);
    });
    it('aligns a split filename with a soft-wrapped list item body', async () => {
        const term = await customTerm('  - https://example.com/a-long-directory/file.\r\n    apk\r\n', 34);
        expect(snapshot(term).urls).toEqual(['https://example.com/a-long-directory/file.apk']);
    });
    it('does not inherit a logical line across a blank screen row', async () => {
        const term = await customTerm(
            '  https://example.com/abcdefghi12\r\n' + ' '.repeat(34) + 'notes.\r\n  apk\r\n', 34);
        const result = snapshot(term);
        expect(result.foldedText).not.toContain('notes.apk');
        expect(result.urls.some(url => url.includes('notes'))).toBe(false);
    });
    it('folds and links agree about a suffix split in the normal buffer', async () => {
        const term = await customTerm('  https://example.com/file.\r\n  apk\r\n', 40, false);
        const result = snapshot(term);
        expect(result.foldedText).toBe(result.text);
        expect(result.urls).toEqual(['https://example.com/file']);
    });
});
