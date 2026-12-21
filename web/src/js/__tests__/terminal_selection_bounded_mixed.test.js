// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { readSource } from './helpers/source.js';
import { createRequire } from 'node:module';
import * as selection from '../terminal_selection_text.js';
import { WEB_LINKS_URL_REGEX } from '../terminal_runtime.js';

const { Terminal } = createRequire(import.meta.url)('@xterm/xterm');
const terminals = [];
const write = (term, text) => new Promise(done => term.write(text, done));
afterEach(() => terminals.splice(0).forEach(term => term.dispose()));
const lines = [
    '命令正好能取证（hasSelection/坐标/renderer）。在麻烦你之前，',
    '先确认当前终端选区的起止位置。新版 claude 会将正文限制在固定',
    '宽度，右侧留白用于显示状态。这里包含加粗文字和 English words',
    '，行尾会在词边界重新折行，因此相邻两行的右缘不一定完全对齐。',
    '中文和英文混排时，需要进一步查看选区信息，使用',
    'captureTerminalSelection 检查选区，并确认当前的页面 renderer',
    '是否正确处理中文和全角标点（包括括号）。请保留选区内的所有原始',
    '完整内容和 text。',
];
const range = { start: { row: 21, col: 2 }, end: { row: 28, col: 19 } };
async function paragraph(styled = true) {
    const term = new Terminal({ cols: 100, rows: 45, allowProposedApi: true });
    terminals.push(term);
    const rendered = lines.map(line => styled
        ? line.replace('加粗文字', '\x1b[1;36m加粗文字\x1b[0m')
            .replace('captureTerminalSelection', '\x1b[1;33mcaptureTerminalSelection\x1b[0m')
        : line);
    await write(term, '\x1b[?1049h\x1b[22;1H' + rendered.map(line => `  ${line}`).join('\r\n'));
    return term;
}
const capture = (term, selected = range, options = {}) => selection.captureTerminalSelection(
    term, selected, { urlRegex: WEB_LINKS_URL_REGEX, ...options });

// 2026-10-09 field report: the wrap eats the pangu space at han↔ASCII
// boundaries, so the fold must restore it; borrowed general punctuation
// (… — “) glues directly instead of staying a hard line break.
const joined = lines.slice(0, 5).join('') + ' ' + lines[5] + ' ' + lines.slice(6).join('');

it('folds an eight-row styled bounded mixed paragraph through real xterm cells', async () => {
    const term = await paragraph();
    expect(term.buffer.active.type).toBe('alternate');
    expect(Array.from({ length: 8 }, (_, n) => term.buffer.active.getLine(21 + n).isWrapped))
        .toEqual(Array(8).fill(false));
    const result = capture(term);
    expect(result.text).toBe(lines.join('\n  '));
    expect(result.text).toContain('\n  ');
    expect(result.foldedText).not.toContain('\n');
    expect(result.foldedText).toBe(joined);
});

it.each([
    ['中文→ASCII', '中'.repeat(29) + '文', 'renderer' + '字'.repeat(26), ' '],
    ['ASCII→中文', '中'.repeat(26) + 'renderer', '文'.repeat(30), ' '],
    ['ASCII数字→中文', '中'.repeat(27) + '4.2.47', '文'.repeat(30), ' '],
    ['ASCII符号→中文', '中'.repeat(28) + ' +', '文'.repeat(30), ' '],
    ['全角逗号→中文', '中'.repeat(29) + '，', '文'.repeat(30), ''],
    ['全角右括号→中文', '中'.repeat(29) + '）', '文'.repeat(30), ''],
    ['省略号→ASCII', '中'.repeat(29) + '（…', 'words' + '字'.repeat(26), ''],
    ['破折号→ASCII', '中'.repeat(28) + '——', 'claude' + '字'.repeat(26), ''],
    ['引号头→中文', '中'.repeat(29) + '文', '“' + '字'.repeat(29), ''],
])('joins %s after wrap evidence has already passed', async (_label, a, b, glue) => {
    const term = new Terminal({ cols: 100, rows: 12, allowProposedApi: true });
    terminals.push(term);
    await write(term, `\x1b[?1049h  ${a}\r\n  ${b}`);
    expect(capture(term, { start: { row: 0, col: 2 }, end: { row: 1, col: 100 } }).foldedText).toBe(a + glue + b);
});

it('recognizes a bounded-width URL wrapped across rows (no OSC 8) and folds it directly', async () => {
    // Newer claude bounds prose (~64 cols in a 100-col terminal) and emits
    // no OSC 8: the URL's continuation judgment must share the paragraph's
    // inferred prose edge, or the ~36-col fake margin fits any next token
    // and the URL dies unrecognized (2026-10-09, urls: [] in the field
    // repro). Codex bounds width too (~78 cols) but carries OSC 8 targets,
    // so its links never depended on this inference.
    const cjk = '中'.repeat(31);
    let url = 'https://github.com/oh-my-term/oh-my-term/pull/1234';
    while (url.length < 62) url += '0';
    const rows = ['  ' + cjk, '  ' + url, '  9999 ' + '中'.repeat(28), '  ' + '中'.repeat(12)];
    const term = new Terminal({ cols: 100, rows: 12, allowProposedApi: true });
    terminals.push(term);
    await write(term, '\x1b[?1049h' + rows.join('\r\n'));
    const result = capture(term, { start: { row: 0, col: 0 }, end: { row: 3, col: 100 } });
    expect(result.urls).toEqual([url + '9999']);
    expect(result.foldedText).toContain(url + '9999');
});

it('joins a codex "• Opened <url>" whose continuation row sits flush at column 0', async () => {
    // Codex's Opened lines are bullet items whose wrapped continuation
    // does NOT align with the item body (col 2) but sits at col 0 — the
    // item-alignment rule in sameRegion cut the URL at the wrap (real
    // codex capture 2026-10-09, 124-col terminal).
    const url = 'https://example.com/documentation/terminal-interface/rendering/blockquote-and-line-wrapping?language=zh-';
    const tail = 'CN&theme=dark&viewport=80&preserve_indentation=true';
    const term = new Terminal({ cols: 124, rows: 12, allowProposedApi: true });
    terminals.push(term);
    await write(term, '\x1b[?1049h• Opened ' + url + '\r\n' + tail + ' in your browser.');
    const result = capture(term, { start: { row: 0, col: 0 }, end: { row: 1, col: 124 } });
    expect(result.urls).toEqual([url + tail]);
});

it.each([56, 58])('reconstructs a Claude response URL at %i columns from either row', async cols => {
    // Field report: a standalone download response, with no surrounding
    // prose to infer its width. Keep the original cell layout and replace
    // only the private hostname with an equally long example hostname.
    const head = 'http://files.example.org/share/omtd/dist/omtn-android-';
    const tail = 'v4.3.15.apk';
    const url = head + tail;
    const term = new Terminal({ cols, rows: 12, allowProposedApi: true });
    terminals.push(term);
    await write(term, '\x1b[?1049h\r\n❯ 给我apk下载地址\r\n\r\n  Ran 1 shell command \r\n\r\n'
        + `\x1b[32m●\x1b[0m ${head}\r\n  ${tail}`);
    expect(term.buffer.active.getLine(6).isWrapped).toBe(false);
    const selected = { start: { row: 5, col: 2 }, end: { row: 6, col: 13 } };
    expect(capture(term, selected)).toMatchObject({
        text: head + '\n  ' + tail, foldedText: url, urls: [url],
    });
    const segments = [{ row: 5, start: 2, end: 56 }, { row: 6, start: 2, end: 13 }];
    expect(capture(term, selected).links).toEqual([{ url, segments }]);
    for (const row of [5, 6]) {
        expect(selection.terminalSelectionLinkAtCell(term, row, 4, { urlRegex: WEB_LINKS_URL_REGEX }))
            .toEqual({ url, range: selected });
    }
    expect(capture(term, { start: { row: 6, col: 4 }, end: { row: 6, col: 9 } }))
        .toMatchObject({ text: tail.slice(2, 7), foldedText: tail.slice(2, 7), urls: [url] });
    const provider = selection.terminalSelectionLinkProvider(term, () => ({ urlRegex: WEB_LINKS_URL_REGEX }));
    let links;
    provider.provideLinks(7, result => { links = result; });
    expect(links.map(link => ({ text: link.text, range: link.range }))).toEqual([{
        text: url, range: { start: { x: 3, y: 6 }, end: { x: 13, y: 7 } },
    }]);
    const disabled = capture(term, selected, { paragraphWrap: false });
    expect(disabled.foldedText).toBe(disabled.text);
    expect(disabled.urls).toEqual([head]);
});

it('keeps consecutive Claude response bullets separate from each other', async () => {
    const head = 'http://files.example.org/share/omtd/dist/omtn-android-';
    const term = new Terminal({ cols: 56, rows: 12, allowProposedApi: true });
    terminals.push(term);
    await write(term, `\x1b[?1049h● ${head}\r\n● v4.3.15.apk`);
    const result = capture(term, { start: { row: 0, col: 0 }, end: { row: 1, col: 13 } });
    expect(result.foldedText).toBe(result.text);
    expect(result.urls).toEqual([head]);
});

it('uses paragraph width for a short final row with the same CJK glue', async () => {
    const term = new Terminal({ cols: 100, rows: 12, allowProposedApi: true });
    terminals.push(term);
    const text = ['中'.repeat(30), '文'.repeat(30), '结尾'];
    await write(term, '\x1b[?1049h  ' + text.join('\r\n  '));
    expect(capture(term, { start: { row: 0, col: 2 }, end: { row: 2, col: 100 } }).foldedText).toBe(text.join(''));
});

it('preserves eight physical rows in the menu', async () => {
    document.body.innerHTML = '';
    window.__omtTerminalSelectionText = selection;
    const App = new Function(`return class { ${readSource('js/terminal.js')} }`)();
    const app = new App();
    const term = await paragraph();
    const entry = { term, sessionId: 'local-test', _selectionRange: range };
    app.terminals = { 'local-test': entry };
    app._shellInfo = { desktop_shell: true, platform: 'macos' };
    app._terminalT = app.t = app._terminalTHtml = key => key;
    app.escHtml = text => text.replace(/[&<>]/g, '_');
    app._updateSelectionHandles = app._syncAllInputModes = app.showToast = () => {};
    app._hideTerminalSelectionOverlay = () => document.getElementById('terminalSelectionMenu')?.remove();
    app._claudeTuiWrapEnabled = () => true;
    const copied = [];
    window.__omtShellBridge = { writeClipboardText: async (_win, _info, { text }) => copied.push(text) };
    app._showTerminalSelectionOverlay(entry, { x: 0, y: 0, desktop: true });
    expect(entry._pendingSelectionText).toBe(lines.join('\n  '));
    document.getElementById('terminalSelectionCopy').click();
    await vi.waitFor(() => expect(copied).toHaveLength(1));
    expect(copied[0]).toBe(lines.join('\n  '));
});

it('bold and foreground changes do not split this prose region', async () => {
    expect(capture(await paragraph(true))).toEqual(capture(await paragraph(false)));
});

it('preserves hard lines when paragraphWrap is disabled', async () => {
    const result = capture(await paragraph(), range, { paragraphWrap: false });
    expect(result.foldedText).toBe(result.text);
});

it('folds a partial selection using surrounding paragraph width without copying that context', async () => {
    const result = capture(await paragraph(), { start: { row: 25, col: 4 }, end: { row: 26, col: 26 } });
    expect(result.foldedText).toBe(lines[4].slice(1) + ' captureTerminalSelection');
});

it.each([
    ['blank line', '', '  另一个短段落'],
    ['list item', '  - 一个新的列表项目', '    列表内容'],
    ['quote boundary', '  > 一个新的引用', '  > 引用内容'],
    ['indent boundary', '    新的缩进块', '    缩进内容'],
    ['table boundary', '  │列一│列二│', '  │甲乙│丙丁│'],
])('does not transfer paragraph width across a %s', async (_label, boundary, after) => {
    const term = new Terminal({ cols: 100, rows: 12, allowProposedApi: true });
    terminals.push(term);
    const a = '中'.repeat(30), b = '文'.repeat(30);
    await write(term, `\x1b[?1049h  ${a}\r\n  ${b}\r\n${boundary}\r\n${after}`);
    const result = capture(term, { start: { row: 0, col: 2 }, end: { row: 3, col: 100 } });
    expect(result.foldedText).toBe(a + b + '\n' + boundary + '\n' + after);
});

it('leaves a syntax-recognized code block untouched even with long rows', async () => {
    const term = new Terminal({ cols: 100, rows: 12, allowProposedApi: true });
    terminals.push(term);
    await write(term, '\x1b[?1049h  const a = "' + 'x'.repeat(45) + '";\r\n  const b = "' + 'y'.repeat(45) + '";\r\n  return a;');
    const result = capture(term, { start: { row: 0, col: 2 }, end: { row: 2, col: 100 } });
    expect(result.foldedText).toBe(result.text);
});

it('does not infer paragraph wrapping in the normal buffer', async () => {
    const term = new Terminal({ cols: 100, rows: 12, allowProposedApi: true });
    terminals.push(term);
    await write(term, ['中'.repeat(30), '文'.repeat(30), '结尾'].map(x => '  ' + x).join('\r\n'));
    const result = capture(term, { start: { row: 0, col: 2 }, end: { row: 2, col: 100 } });
    expect(result.foldedText).toBe(result.text);
});

it('keeps English words separated when the final row is short', async () => {
    const term = new Terminal({ cols: 100, rows: 12, allowProposedApi: true });
    terminals.push(term);
    const text = ['The bounded-width renderer leaves a wide right margin that',
        'stays aligned across the paragraph while explaining these', 'final words.'];
    await write(term, '\x1b[?1049h  ' + text.join('\r\n  '));
    expect(capture(term, { start: { row: 0, col: 2 }, end: { row: 2, col: 100 } }).foldedText).toBe(text.join(' '));
});

it('never widens the original content edge when other rows reach the terminal edge', async () => {
    const term = new Terminal({ cols: 100, rows: 12, allowProposedApi: true });
    terminals.push(term);
    await write(term, '\x1b[?1049h  ' + ['x'.repeat(96), 'a b', 'y'.repeat(98), 'z'.repeat(98)].join('\r\n  '));
    expect(capture(term, { start: { row: 0, col: 2 }, end: { row: 3, col: 100 } }).foldedText)
        .toBe('x'.repeat(96) + ' a b ' + 'y'.repeat(98) + ' ' + 'z'.repeat(98));
});

it.each(['primary button', 'live raw keyboard text'])('retains plain copy semantics for %s', async path => {
    document.body.innerHTML = '';
    window.__omtTerminalSelectionText = selection;
    const App = new Function(`return class { ${readSource('js/terminal.js')} }`)();
    const app = new App();
    const term = await paragraph();
    const entry = { term, sessionId: 'plain-test', _selectionRange: range };
    app.terminals = { 'plain-test': entry };
    app._shellInfo = { desktop_shell: true, platform: 'macos' };
    app._terminalT = app.t = app._terminalTHtml = key => key;
    app.escHtml = text => text.replace(/[&<>]/g, '_');
    app._updateSelectionHandles = app._syncAllInputModes = app.showToast = () => {};
    app._hideTerminalSelectionOverlay = () => document.getElementById('terminalSelectionMenu')?.remove();
    app._claudeTuiWrapEnabled = () => true;
    const copied = [];
    window.__omtShellBridge = { writeClipboardText: async (_win, _info, { text }) => copied.push(text) };
    app._showTerminalSelectionOverlay(entry, { x: 0, y: 0, desktop: true });
    if (path === 'primary button') {
        document.getElementById('terminalSelectionCopy').click();
        await vi.waitFor(() => expect(copied).toHaveLength(1));
        expect(copied[0]).toBe(lines.join('\n  '));
    } else {
        await app._copyTerminalSelection(entry, { keepSelection: true, liveText: 'new highlighted text' });
        expect(copied).toEqual(['new highlighted text']);
    }
});

// Preserve the reported cell geometry, with example names and identifiers.
const splitDownload = [
    '  装哪个包：http://files.example.org/share/omtd/bet',
    '  a/omtn-android-dev-v4.3.23-beta-71fe69f-20261031.',
    '  apk',
    '  （dev 签名，和正式版共存、互不覆盖；树和分支 HEAD',
    '  完全一致，我核对过）',
];
const downloadUrl = 'http://files.example.org/share/omtd/beta/omtn-android-dev-v4.3.23-beta-71fe69f-20261031.apk';
const downloadRange = { start: { row: 0, col: 12 }, end: { row: 2, col: 5 } };
const quoteRows = [
    '  ▎ I originally enrolled as an individual (Test Dev). I am the sole owner and legal operator (经营者) of Example Sample Network Technology Center' + ' ',
    '  ▎ (个体工商户), a legally registered business in Testcity District, Example, Place (Unified Social Credit Code: 000000000000000000, registered on Oct 10,',
    '  ▎ 2026). The business holds a D-U-N-S Number: 123456789. I would like to convert my individual membership to an organization membership under this' + ' ',
    '  ▎ registered business.',
];
const quoteRange = { start: { row: 0, col: 4 }, end: { row: 3, col: 24 } };
const quoteJoined = quoteRows.map(row => row.slice(4).trimEnd()).join(' ');

async function hardRows(rows, cols = 200, alternate = true) {
    const term = new Terminal({ cols, rows: 12, allowProposedApi: true });
    terminals.push(term);
    await write(term, (alternate ? '\x1b[?1049h' : '') + rows.join('\r\n'));
    for (let i = 0; i < rows.length; i++) {
        expect(term.buffer.active.getLine(i).isWrapped).toBe(false);
        expect(term.buffer.active.getLine(i).translateToString(true)).toBe(rows[i]);
    }
    return term;
}

it.each([53, 80, 100])('joins the three-row URL including a bare extension at %i cols', async cols => {
    const term = await hardRows(splitDownload, cols);
    const result = capture(term, downloadRange);
    expect(result.text).toBe(splitDownload[0].slice(7) + '\n' + splitDownload.slice(1, 3).join('\n'));
    expect(result.foldedText).toBe(downloadUrl);
    expect(result.urls).toEqual([downloadUrl]);
    expect(result.links).toEqual([{ url: downloadUrl, segments: [
        { row: 0, start: 12, end: 51 }, { row: 1, start: 2, end: 51 }, { row: 2, start: 2, end: 5 },
    ] }]);
    expect(capture(term, { start: { row: 2, col: 2 }, end: { row: 2, col: 5 } }))
        .toMatchObject({ text: 'apk', foldedText: 'apk', urls: [downloadUrl] });
    expect(selection.terminalSelectionLinkAtCell(term, 2, 3, { urlRegex: WEB_LINKS_URL_REGEX }))
        .toEqual({ url: downloadUrl, range: downloadRange });
    let links;
    selection.terminalSelectionLinkProvider(term, () => ({ urlRegex: WEB_LINKS_URL_REGEX }))
        .provideLinks(3, value => { links = value; });
    expect(links.map(link => ({ text: link.text, range: link.range }))).toEqual([{
        text: downloadUrl, range: { start: { x: 13, y: 1 }, end: { x: 5, y: 3 } },
    }]);
    const disabled = capture(term, downloadRange, { paragraphWrap: false });
    expect(disabled.foldedText).toBe(disabled.text);
    expect(disabled.urls).not.toContain(downloadUrl);
});

it.each([
    ['Chinese prose', '  中文说明'],
    ['indent change', '    apk'],
    ['new bullet', '  - apk'],
    ['word followed by prose', '  apk then continue'],
    ['new quote', '  ▎ apk'],
])('does not append a bare suffix across %s', async (_label, tail) => {
    const term = await hardRows([...splitDownload.slice(0, 2), tail], 80);
    const result = capture(term, { start: downloadRange.start, end: { row: 2, col: 80 } });
    expect(result.urls).not.toContain(downloadUrl);
    expect(result.urls.every(url => !url.includes('中文'))).toBe(true);
});

it('keeps a bare word after an already complete three-row URL ambiguous', async () => {
    const rows = [...splitDownload.slice(0, 2), '  then'];
    rows[1] += 'apk';
    const term = await hardRows(rows, 80);
    const result = capture(term, { start: downloadRange.start, end: { row: 2, col: 6 } });
    expect(result.urls).toEqual([]);
    expect(result.foldedText).toBe(result.text);
});

it('does not infer a two-row filename suffix from a sentence-ending dot', async () => {
    const head = '  https://example.com/download.';
    const term = await hardRows([head, '  then'], head.length + 2);
    const result = capture(term, { start: { row: 0, col: 2 }, end: { row: 1, col: 6 } });
    expect(result.urls).toEqual([]);
    expect(result.foldedText).toBe(result.text);
});

it.each([160, 200])('folds four quoted English rows with word-sized gaps at %i cols', async cols => {
    const term = await hardRows(quoteRows, cols);
    const result = capture(term, quoteRange);
    expect(result.text).toBe(quoteRows[0].slice(4) + '\n' + quoteRows.slice(1).join('\n'));
    expect(result.foldedText).toBe(quoteJoined);
    expect(capture(term, { start: { row: 0, col: 0 }, end: quoteRange.end }).foldedText)
        .toBe('  ▎ ' + quoteJoined);
    expect(capture(term, { start: { row: 2, col: 4 }, end: { row: 3, col: 14 } }).foldedText)
        .toBe(quoteRows[2].slice(4) + 'registered');
    const disabled = capture(term, quoteRange, { paragraphWrap: false });
    expect(disabled.foldedText).toBe(disabled.text);
});

it.each([
    ['indented quote code', rows => rows.map(row => row.replace('▎ ', '▎     '))],
    ['syntax-recognized code', rows => rows.map((row, i) => i ? row : '  ▎ const value = "example";')],
    ['table columns', rows => rows.map(row => '│ ' + row.slice(4) + ' │ next │')],
    ['bullet items', rows => rows.map(row => '  - ' + row.slice(4))],
    ['quoted bullet items', rows => rows.map(row => '  ▎ - ' + row.slice(4))],
    ['explicit Markdown breaks', rows => rows.map(row => row.trimEnd() + '  ')],
    ['indent boundary', rows => rows.map((row, i) => i === 2 ? '  ' + row : row)],
    ['short hard lines', () => ['  ▎ First sentence.', '  ▎ Second sentence.', '  ▎ Third sentence.', '  ▎ Last sentence.']],
    ['short Chinese lines', () => ['  ▎ 中文第一行', '  ▎ 中文第二行', '  ▎ 中文第三行', '  ▎ 中文末行']],
])('preserves %s instead of treating it as the English quote', async (_label, change) => {
    const term = await hardRows(change(quoteRows));
    const result = capture(term, { start: { row: 0, col: 0 }, end: { row: 3, col: 200 } });
    expect(result.foldedText).toBe(result.text);
});

it('does not use quote width in the normal buffer or across a blank line', async () => {
    const normal = await hardRows(quoteRows, 200, false);
    expect(capture(normal, quoteRange).foldedText).toBe(capture(normal, quoteRange).text);
    const rows = [...quoteRows.slice(0, 2), '', ...quoteRows.slice(2)];
    const term = await hardRows(rows);
    const result = capture(term, { start: { row: 0, col: 0 }, end: { row: 4, col: 200 } });
    expect(result.foldedText).toBe(result.text);
});

async function withCopyMenu(term, selected, action) {
    document.body.innerHTML = '';
    const globals = ['__omtTerminalSelectionText', '__omtTerminalRuntime', '__omtShellBridge', '__omtPasteSafety'];
    const saved = globals.map(key => window[key]);
    try {
        window.__omtTerminalSelectionText = selection;
        window.__omtTerminalRuntime = { WEB_LINKS_URL_REGEX };
        window.__omtPasteSafety = null;
        const App = new Function(`return class { ${readSource('js/terminal.js')} }`)();
        const app = new App();
        const entry = { term, sessionId: 'quote-regression', _selectionRange: selected };
        app.terminals = { 'quote-regression': entry };
        app._shellInfo = { desktop_shell: true, platform: 'macos' };
        app._terminalT = app.t = app._terminalTHtml = key => key;
        app.escHtml = text => text.replace(/[&<>]/g, '_');
        for (const method of ['_updateSelectionHandles', '_syncAllInputModes', 'showToast',
            '_removeSelectionHandles', '_hideSelectionMagnifier', '_clearTerminalSelectionFreeze',
            '_sweepNativeTerminalSelection']) app[method] = () => {};
        app._claudeTuiWrapEnabled = () => true;
        const copied = [];
        window.__omtShellBridge = { writeClipboardText: async (_win, _info, { text }) => copied.push(text) };
        app._showTerminalSelectionOverlay(entry, { x: 0, y: 0, desktop: true });
        await action({ app, entry, copied });
    } finally {
        globals.forEach((key, i) => { window[key] = saved[i]; });
        document.body.innerHTML = '';
    }
}

it.each([160, 200])('keeps quote rows intact through the menu at %i cols', async cols => {
    await withCopyMenu(await hardRows(quoteRows, cols), quoteRange, async ({ entry, copied }) => {
        document.getElementById('terminalSelectionCopy').click();
        await vi.waitFor(() => expect(copied).toEqual([quoteRows.join('\n').slice(quoteRange.start.col)]));
    });
});

it('preserves the quote gutters with plain copy', async () => {
    await withCopyMenu(await hardRows(quoteRows), quoteRange, async ({ entry, copied }) => {
        const raw = entry._pendingSelectionText;
        document.getElementById('terminalSelectionCopy').click();
        await vi.waitFor(() => expect(copied).toEqual([raw]));
    });
});

it('does not concatenate hard-wrapped URL rows on copy', async () => {
    await withCopyMenu(await hardRows(splitDownload, 80), downloadRange, async ({ copied }) => {
        const raw = document.getElementById('terminalSelectionOpenLink')?.title;
        expect(raw).not.toBe(downloadUrl);
        document.getElementById('terminalSelectionCopy').click();
        await vi.waitFor(() => expect(copied[0]).toContain('\n'));
    });
});

it.each(['raw changed', 'folded changed', 'legacy mismatch'])('rejects mismatched copies: %s', async mode => {
    await withCopyMenu(await hardRows(quoteRows), quoteRange, async ({ app, entry, copied }) => {
        if (mode === 'raw changed') entry._pendingSelectionText += ' ';
        else entry._pendingFoldedSelectionText = 'unrelated later content';
        if (mode === 'legacy mismatch') entry._pendingSelectionSnapshot = null;
        const raw = entry._pendingSelectionText;
        await app._copyTerminalSelection(entry, { foldLines: true });
        expect(copied).toEqual([raw]);
    });
});

// tui-bug3 (field report 2026-11-02): a TUI width cut landing mid-token
// inside a long JSON line. The cut fills the row to the edge and the next
// row resumes with a delimiter-dense run — glued WITHOUT a space (the old
// asciiWord rule injected one: "zmatic|oo" copied as "zmatic oo").
const bug3Json = "{\"type\":\"object\",\"title\":\"Global Config\",\"description\":\"key=MTG内部过滤码，value=OpenRTB 3.0标准loss reason码（规范十进制字符串）。60001须保持102（zmaticoo客户要求）\",\"additionalProperties\":{\"type\":\"string\",\"title\":\"标准码\",\"pattern\":\"^(0|[1-9][0-9]{0,9})$\"}}";
function bug3Wrap(text, cols) {
    const lines = [];
    let line = '  ', w = 2;
    for (const ch of text) {
        const cw = ch.codePointAt(0) > 0x2e7f ? 2 : 1;
        if (w + cw > cols) { lines.push(line); line = '  '; w = 2; }
        line += ch; w += cw;
    }
    if (line.trim()) lines.push(line);
    return lines;
}
it('glues a mid-token JSON cut (zmatic|oo) without a space', async () => {
    // find a width where the TUI cut lands inside "zmaticoo" (like the
    // field report's terminal); several widths must qualify.
    const hits = [];
    for (let cols = 80; cols <= 200; cols++) {
        const wrapped = bug3Wrap(bug3Json, cols);
        const cut = wrapped.findIndex(l => /zmati[c]?$/.test(l));
        if (cut >= 0 && wrapped[cut + 1].startsWith('  ' + (wrapped[cut].endsWith('zmatic') ? 'oo' : 'coo'))) hits.push({ cols, wrapped });
    }
    // only the zmati|coo and zmatic|oo cuts end a row with zmati/zmatic,
    // so exactly two widths in the scan qualify.
    expect(hits.length).toBe(2);
    for (const { cols, wrapped } of hits) {
        const term = new Terminal({ cols, rows: 8, allowProposedApi: true });
        terminals.push(term);
        await write(term, '\x1b[?1049h' + wrapped.join('\r\n'));
        const result = capture(term, { start: { row: 0, col: 0 }, end: { row: wrapped.length - 1, col: cols } });
        expect(result.foldedText, `cols=${cols}`).toContain('zmaticoo\u5ba2\u6237\u8981\u6c42');
        expect(result.foldedText, `cols=${cols}`).not.toMatch(/zmatic?\s+[co]oo/);
    }
});
