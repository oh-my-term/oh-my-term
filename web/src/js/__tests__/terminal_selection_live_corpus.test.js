import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { readFileSync } from 'node:fs';
import { gunzipSync } from 'node:zlib';
import { createRequire } from 'node:module';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import * as selection from '../terminal_selection_text.js';
import { WEB_LINKS_URL_REGEX } from '../terminal_runtime.js';

const { Terminal } = createRequire(import.meta.url)('@xterm/xterm');
const evidence = resolve(dirname(fileURLToPath(import.meta.url)), '../../../../docs/testing/tui-wrap-research/live');
const sources = JSON.parse(readFileSync(resolve(evidence, 'cases.json')));
const limitations = JSON.parse(readFileSync(resolve(evidence, 'limitations.json')));
const recordings = ['claude', 'claude-standalone', 'codex', 'codex-standalone'].map(name => ({
    name, ...JSON.parse(gunzipSync(readFileSync(resolve(evidence, name + '.screens.json.gz')))),
}));
const options = { urlRegex: WEB_LINKS_URL_REGEX };
const write = (term, text) => new Promise(done => term.write(text, done));

it('contains complete live sessions and every resize checkpoint', () => {
    for (const recording of recordings) {
        const codex = recording.name.startsWith('codex');
        expect(recording.app).toBe(codex ? 'codex' : 'claude');
        expect(recording.version).toContain(codex ? '0.163.0' : '2.1.294');
        expect(recording.model).toBe(codex ? 'gpt-6-luna' : 'glm-5.3[1m]');
        const groups = recording.name.endsWith('-standalone') ? ['standalone'] : ['downloads', 'structure', 'paths-prose'];
        expect(recording.screens).toHaveLength(groups.length * 5);
        for (const group of groups) {
            expect(recording.screens.filter(s => s.case === group).map(s => s.cols)).toEqual([80, 40, 56, 120, 80]);
        }
    }
});

// Replay the recorded response cells at their ORIGINAL columns, retaining
// colors and OSC 8 targets. Only CLI chrome/user prompts were cropped from
// these screens; case text and layout are taken from live PTY captures.
async function replay(screen) {
    const term = new Terminal({ cols: screen.cols, rows: screen.height, allowProposedApi: true });
    let raw = screen.type === 'alternate' ? '\x1b[?1049h' : '';
    for (let y = 0; y < screen.rows.length; y++) {
        const row = screen.rows[y];
        // These two CLI versions emit explicit row positioning for their
        // answer redraws. Fail loudly if a future recording needs soft-wrap
        // replay support, instead of silently discarding that information.
        expect(row.isWrapped).toBe(false);
        for (const cell of row.cells) {
            const codes = [0];
            if (cell.fg !== -1) codes.push(...(cell.fg < 256 ? [38, 5, cell.fg]
                : [38, 2, cell.fg >> 16 & 255, cell.fg >> 8 & 255, cell.fg & 255]));
            if (cell.bg !== -1) codes.push(...(cell.bg < 256 ? [48, 5, cell.bg]
                : [48, 2, cell.bg >> 16 & 255, cell.bg >> 8 & 255, cell.bg & 255]));
            if (cell.bold) codes.push(1);
            if (cell.italic) codes.push(3);
            raw += `\x1b[${y + 1};${cell.x + 1}H\x1b[${codes.join(';')}m`;
            if (cell.uri) raw += `\x1b]8;;${cell.uri}\x1b\\`;
            raw += cell.text;
            if (cell.uri) raw += '\x1b]8;;\x1b\\';
        }
    }
    await write(term, raw + '\x1b[0m');
    for (let y = 0; y < screen.rows.length; y++) {
        expect(term.buffer.active.getLine(y).translateToString(true)).toBe(screen.rows[y].text);
    }
    return term;
}

for (const recording of recordings) for (const screen of recording.screens) {
    describe(`${recording.app} ${screen.case} ${screen.cols} cols checkpoint ${screen.checkpoint}`, () => {
        let term;
        beforeAll(async () => { term = await replay(screen); });
        afterAll(() => term?.dispose());
        const source = sources.find(s => s.id === screen.case);
        const blocks = screen.case === 'standalone'
            ? [['', 'CASE_D01', source.markdown.split('\n\n')[0]]]
            : [...source.markdown.matchAll(/(CASE_[A-Z]\d+)\n\n([\s\S]*?)(?=\n\nCASE_|\n\nEND_)/g)];
        for (const [, id, body] of blocks) {
            const labelRow = screen.case === 'standalone' ? -1 : screen.rows.findIndex(r => r.text.includes(id));
            let start = labelRow + 1;
            let end = start;
            while (end < screen.rows.length && !/CASE_[A-Z]\d+|END_/.test(screen.rows[end].text)) end++;
            while (start < end && !screen.rows[start].text.trim()) start++;
            while (end > start && !screen.rows[end - 1].text.trim()) end--;
            const range = { start: { row: start, col: 0 }, end: { row: end, col: 0 } };
            const limited = limitations.find(l => l.app === recording.app && l.cols === screen.cols && l.id === id);
            const urls = limited?.urls || [...body.matchAll(/https?:\/\/[^\s)]+/g)].map(m => m[0]);
            it(`${id} identifies only complete supported targets and preserves copy boundaries`, () => {
                expect(screen.case === 'standalone' || labelRow >= 0).toBe(true);
                const result = selection.captureTerminalSelection(term, range, options);
                expect(result.urls).toEqual(urls);
                expect(result.text).not.toMatch(/CASE_[A-Z]\d+|END_/);
                // Every row segment of an offered target must resolve to the
                // same full URL, including when only the final row is hit.
                for (const link of result.links) for (const segment of link.segments) {
                    const hit = selection.terminalSelectionLinkAtCell(term, segment.row, segment.start, options);
                    expect(hit.url).toBe(link.url);
                    const cell = term.buffer.active.getLine(segment.row).getCell(segment.start);
                    const partial = selection.captureTerminalSelection(term, {
                        start: { row: segment.row, col: segment.start },
                        end: { row: segment.row, col: segment.start + cell.getWidth() },
                    }, options);
                    expect(partial.text).toBe(cell.getChars());
                    expect(partial.foldedText).toBe(cell.getChars());
                    expect(partial.urls).toContain(link.url);
                }
                if (['CASE_B06', 'CASE_B07', 'CASE_B08', 'CASE_C08'].includes(id)) {
                    expect(result.foldedText).toBe(result.text);
                }
                if (['CASE_C01', 'CASE_C02', 'CASE_C03', 'CASE_C04'].includes(id)) {
                    const first = screen.rows[start].cells.find(c => c.text.trim());
                    const path = selection.captureTerminalSelection(term, {
                        start: { row: start, col: first.x }, end: range.end,
                    }, options);
                    expect(path.pathText).toBe(limited && 'pathText' in limited ? limited.pathText : body);
                }
                if (['CASE_C06', 'CASE_C07'].includes(id)) expect(result.foldedText.trim()).toBe(body);
            });
        }
    });
}

it('does not mistake ordinary English for code or a sentence period for a URL suffix', async () => {
    const term = new Terminal({ cols: 56, rows: 12, allowProposedApi: true });
    try {
        const head = 'https://example.org/numbered/alpha-bravo-charl';
        const tail = 'ie-delta/echo-foxtrot-golf-hotel/download.apk';
        await write(term, `\x1b[?1049h  1. Open ${head}\r\n     ${tail}\r\n     for Android.\r\n  2. Keep this separate.`);
        const result = selection.captureTerminalSelection(term, {
            start: { row: 0, col: 0 }, end: { row: 3, col: 56 },
        }, options);
        expect(result.urls).toEqual([head + tail]);
        expect(result.foldedText).toContain(head + tail);
        expect(result.foldedText).toContain('\n  2. Keep this separate.');
    } finally { term.dispose(); }
});

it.each([null, 'https://example.org/download.apk', 'https://example.org/download.apkthen'])(
    'uses OSC 8 to resolve otherwise identical rendered boundaries: %s', async uri => {
        const term = new Terminal({ cols: 36, rows: 12, allowProposedApi: true });
        try {
            const open = uri ? `\x1b]8;;${uri}\x1b\\` : '';
            const close = uri ? '\x1b]8;;\x1b\\' : '';
            await write(term, `\x1b[?1049h  ${open}https://example.org/download.apk\r\n  then${close} continue with prose.`);
            const result = selection.captureTerminalSelection(term, {
                start: { row: 0, col: 2 }, end: { row: 1, col: 27 },
            }, options);
            expect(result.urls).toEqual(uri ? [uri] : []);
        } finally { term.dispose(); }
    });
