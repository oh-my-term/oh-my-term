import { describe, it, expect, vi } from 'vitest';
import { readFileSync } from 'fs';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';
import { openExternalUrl } from '../shell_bridge.js';
import {
    createTerminalSessionRuntime,
    extractTerminalHttpUrls,
    extractTerminalHttpUrlsFromRows,
    terminalHttpUrlAtCell,
    terminalHttpUrlHost,
    WEB_LINKS_URL_REGEX,
} from '../terminal_runtime.js';

const repoRoot = join(dirname(fileURLToPath(import.meta.url)), '..', '..', '..', '..');

// The addon matches against the joined windowed line with the regex used
// non-anchored (computeLink adds the g flag), so plain String.match mirrors
// what the user hovers: the first match is the link xterm underlines.
function matchUrl(text) {
    const m = text.match(WEB_LINKS_URL_REGEX);
    return m ? m[0] : null;
}

describe('WEB_LINKS_URL_REGEX CJK boundaries', () => {
    it('stops at fullwidth parens glued to the URL (issue: 404 on click)', () => {
        expect(matchUrl('方案页：http://docs.example.org:8080/guide/v1/（md + html）'))
            .toBe('http://docs.example.org:8080/guide/v1/');
    });

    it('keeps CJK ideographs inside the URL (Chinese-path wiki links)', () => {
        expect(matchUrl('see https://zh.wikipedia.org/wiki/北京大学 for details'))
            .toBe('https://zh.wikipedia.org/wiki/北京大学');
    });

    it('treats CJK punctuation after the URL as boundary', () => {
        expect(matchUrl('链接https://a.com/b。结尾句号')).toBe('https://a.com/b');
        expect(matchUrl('https://a.com/x，逗号后')).toBe('https://a.com/x');
        expect(matchUrl('详见“https://a.com/doc”的说明')).toBe('https://a.com/doc');
        expect(matchUrl('文档【https://a.com/guide】合集')).toBe('https://a.com/guide');
        expect(matchUrl('《https://a.com/ref》引用')).toBe('https://a.com/ref');
    });

    it('stops at the Chinese em dash glued to the URL', () => {
        expect(matchUrl('https://dev.example.com:6443/auth/callback——没配的话扫码授权会被拒绝'))
            .toBe('https://dev.example.com:6443/auth/callback');
        expect(matchUrl('见https://a.com/x——结论')).toBe('https://a.com/x');
    });

    it('stops at the ellipsis glued to the URL', () => {
        expect(matchUrl('访问https://a.com/list…还有更多')).toBe('https://a.com/list');
    });

    it('stops at the reference mark, halfwidth ideographic punctuation, and box-drawing frames', () => {
        // ※ (U+203B) is a common CJK list bullet glued straight onto content.
        expect(matchUrl('https://a.com/item※备注文字')).toBe('https://a.com/item');
        // ｡｢｣､ (U+FF61–FF64): halfwidth ideographic punctuation.
        expect(matchUrl('https://a.com/x｡句点')).toBe('https://a.com/x');
        // Terminal UIs draw │├└ frames glued to wrapped content.
        expect(matchUrl('│https://a.com/x│')).toBe('https://a.com/x');
        expect(matchUrl('└─https://a.com/x──┘')).toBe('https://a.com/x');
    });

    it('preserves the default ASCII behavior', () => {
        expect(matchUrl('plain https://a.com/path?q=1&x=2 end')).toBe('https://a.com/path?q=1&x=2');
        expect(matchUrl('https://a.com/path.')).toBe('https://a.com/path');
        expect(matchUrl('paren https://en.wikipedia.org/wiki/Foo_(bar) ok'))
            .toBe('https://en.wikipedia.org/wiki/Foo_');
        expect(matchUrl('http://a.com:8080/x')).toBe('http://a.com:8080/x');
        expect(matchUrl('no scheme a.com/x')).toBeNull();
    });
});

describe('terminal selection URL recognition', () => {
    function lineFromCells(cells, { wrapped = false } = {}) {
        const between = (start = 0, end = cells.length) => cells
            .slice(start, end)
            .filter(cell => cell[1] > 0)
            .map(cell => cell[0] || ' ')
            .join('');
        return {
            isWrapped: wrapped,
            getCell: (i) => (cells[i]
                ? { getWidth: () => cells[i][1], getChars: () => cells[i][0] || ' ' }
                : undefined),
            translateToString: (trimRight = false, start = 0, end = cells.length) => {
                const text = between(start, end);
                return trimRight ? text.replace(/\s+$/, '') : text;
            },
        };
    }

    function asciiLine(text, options) {
        return lineFromCells([...text].map(char => [char, 1]), options);
    }

    function fakeBuffer(lines) {
        return { getLine: row => lines[row] };
    }

    it('extracts all valid http(s) links in source order and removes duplicates', () => {
        expect(extractTerminalHttpUrls(
            'one https://a.example/x two http://b.example:8080/y again https://a.example/x'
        )).toEqual(['https://a.example/x', 'http://b.example:8080/y']);
        expect(extractTerminalHttpUrls('no scheme a.example/x and javascript:alert(1)')).toEqual([]);
    });

    it('uses the folded selection representation for a URL split by boundary spaces', () => {
        expect(extractTerminalHttpUrls('https://example.com/very/long')).toEqual([
            'https://example.com/very/long',
        ]);
    });

    it('extracts adjacent hard-line links separately and shows parsed authority changes', () => {
        expect(extractTerminalHttpUrls('https://a.example\nhttps://b.example')).toEqual([
            'https://a.example',
            'https://b.example',
        ]);
        const authorityChange = extractTerminalHttpUrls('https://trusted.example@evil.example');
        expect(authorityChange).toEqual(['https://trusted.example@evil.example']);
        expect(terminalHttpUrlHost(authorityChange[0])).toBe('evil.example');
    });

    it('folds only hard rows with URL continuation evidence', () => {
        expect(extractTerminalHttpUrlsFromRows([
            { text: 'https://exa', isWrapped: false, indented: false, endsNearRightEdge: true },
            { text: 'mple.com/docs', isWrapped: false, indented: true },
        ])).toEqual(['https://example.com/docs']);
        expect(extractTerminalHttpUrlsFromRows([
            { text: 'https://example.com', isWrapped: false, indented: false },
            { text: '/docs/start', isWrapped: false, indented: false },
        ])).toEqual(['https://example.com/docs/start']);
    });

    it('does not append ordinary hard-line prose or a labelled second URL', () => {
        expect(extractTerminalHttpUrlsFromRows([
            { text: 'https://a.example', isWrapped: false, indented: false },
            { text: 'continued', isWrapped: false, indented: false },
        ])).toEqual(['https://a.example']);
        expect(extractTerminalHttpUrlsFromRows([
            { text: 'first: https://a.example', isWrapped: false, indented: false },
            { text: 'second: https://b.example', isWrapped: false, indented: false },
        ])).toEqual(['https://a.example', 'https://b.example']);
        expect(extractTerminalHttpUrlsFromRows([
            { text: 'https://a.example', isWrapped: false, endsNearRightEdge: false },
            { text: 'continued', isWrapped: false, indented: true },
        ])).toEqual(['https://a.example']);
    });

    it('finds the full URL from either side of a soft-wrapped boundary with indentation', () => {
        const buffer = fakeBuffer([
            asciiLine('https://exa'),
            asciiLine('   mple.com/path', { wrapped: true }),
        ]);
        expect(terminalHttpUrlAtCell(buffer, 0, 8, 32)).toBe('https://example.com/path');
        expect(terminalHttpUrlAtCell(buffer, 1, 7, 32)).toBe('https://example.com/path');
        expect(terminalHttpUrlAtCell(buffer, 1, 1, 32)).toBeNull();
    });

    it('treats a wrapped /path continuation as part of the URL', () => {
        const buffer = fakeBuffer([
            asciiLine('https://example.com'),
            asciiLine('  /docs/start', { wrapped: true }),
        ]);
        expect(terminalHttpUrlAtCell(buffer, 1, 4, 40)).toBe('https://example.com/docs/start');
    });

    it('does not cross a hard newline when resolving the touched URL', () => {
        const buffer = fakeBuffer([
            asciiLine('https://exa'),
            asciiLine('mple.com/path'),
        ]);
        expect(terminalHttpUrlAtCell(buffer, 1, 3, 32)).toBeNull();
    });

    it('folds a TUI-inserted hard wrap: delimiter-led continuation (2026-09-25 field report)', () => {
        // claude-code style fold: the URL row ends at the path boundary and
        // the continuation is indented, starting with a URL delimiter.
        const buffer = fakeBuffer([
            asciiLine('install from http://example.com/'),
            asciiLine('  /1.apk'),
        ]);
        expect(terminalHttpUrlAtCell(buffer, 1, 4, 32)).toBe('http://example.com//1.apk');
        expect(terminalHttpUrlAtCell(buffer, 0, 20, 32)).toBe('http://example.com//1.apk');
    });

    it('folds an English-locale TUI fold: full-width row + flush-left fragment (2026-09-25)', () => {
        // English TUI output folds URLs mid-token with NO indentation: the
        // row runs to the terminal edge and the fragment starts flush-left
        // with an ordinary character.
        const buffer = fakeBuffer([
            asciiLine('download https://a.example/downl'),
            asciiLine('oad/file.apk'),
        ]);
        expect(terminalHttpUrlAtCell(buffer, 1, 4, 32)).toBe('https://a.example/download/file.apk');
        expect(terminalHttpUrlAtCell(buffer, 0, 14, 32)).toBe('https://a.example/download/file.apk');
    });

    it('folds an English-locale TUI fold via the rows extractor', () => {
        expect(extractTerminalHttpUrlsFromRows([
            { text: 'download https://a.example/downl', isWrapped: false, endsNearRightEdge: true },
            { text: 'oad/file.apk', isWrapped: false },
        ])).toEqual(['https://a.example/download/file.apk']);
    });

    it('does not continue a URL with CJK prose, a second URL, or spaced prose', () => {
        expect(extractTerminalHttpUrlsFromRows([
            { text: 'visit https://a.example/downl', isWrapped: false, endsNearRightEdge: true },
            { text: '中文内容不是续行', isWrapped: false },
        ])).toEqual(['https://a.example/downl']);
        expect(extractTerminalHttpUrlsFromRows([
            { text: 'see https://a.example/xxxx', isWrapped: false, endsNearRightEdge: true },
            { text: 'two words', isWrapped: false },
        ])).toEqual(['https://a.example/xxxx']);
    });

    it('folds a TUI-inserted hard wrap: right-edge row + indented continuation', () => {
        // Width-aware TUI fold: the previous row runs to the right edge and
        // the next row is indented — fold like a soft wrap. The touched URL
        // resolves across the fold from either row.
        const buffer = fakeBuffer([
            asciiLine('see https://a.example/aaaa/bbbb/cc'.slice(0, 32)),
            asciiLine('    cc/1.apk'),
        ]);
        expect(terminalHttpUrlAtCell(buffer, 1, 6, 32)).toBe('https://a.example/aaaa/bbbb/cc/1.apk');
        expect(terminalHttpUrlAtCell(buffer, 0, 12, 32)).toBe('https://a.example/aaaa/bbbb/cc/1.apk');
    });

    it('maps wide and combining cells before a CJK URL onto string offsets', () => {
        const cells = [
            ['中', 2], ['', 0], ['e\u0301', 1], [' ', 1],
            ...[...'https://example.com/北京'].map(char => [char, 1]),
        ];
        const buffer = fakeBuffer([lineFromCells(cells)]);
        expect(terminalHttpUrlAtCell(buffer, 0, 12, cells.length)).toBe('https://example.com/北京');
        expect(terminalHttpUrlAtCell(buffer, 0, 3, cells.length)).toBeNull();
    });

    it('uses half-open hit containment and refuses oversized logical blocks', () => {
        const line = asciiLine('x https://example.com y');
        const buffer = fakeBuffer([line]);
        expect(terminalHttpUrlAtCell(buffer, 0, 1, 23)).toBeNull();
        expect(terminalHttpUrlAtCell(buffer, 0, 2, 23)).toBe('https://example.com');
        expect(terminalHttpUrlAtCell(buffer, 0, 21, 23)).toBeNull();

        const oversized = fakeBuffer([asciiLine('https://example.com/' + 'a'.repeat(2050))]);
        expect(terminalHttpUrlAtCell(oversized, 0, 5, 4096)).toBeNull();
    });
});

describe('terminal runtime wires the URL regex into WebLinksAddon', () => {
    function makeDeps() {
        const el = {
            style: {},
            setAttribute: vi.fn(),
            addEventListener: vi.fn(),
            appendChild: vi.fn(),
            querySelector: vi.fn(() => null),
        };
        const term = {
            loadAddon: vi.fn(),
            open: vi.fn(),
            onScroll: vi.fn(() => ({ dispose: vi.fn() })),
            onSelectionChange: vi.fn(() => ({ dispose: vi.fn() })),
            onData: vi.fn(() => ({ dispose: vi.fn() })),
            onResize: vi.fn(() => ({ dispose: vi.fn() })),
            registerLinkProvider: vi.fn(() => ({ dispose: vi.fn() })),
        };
        return {
            deps: {
                TerminalCtor: vi.fn(function () { return term; }),
                FitAddonCtor: vi.fn(function () { return { fit: vi.fn(), dispose: vi.fn() }; }),
                WebLinksAddonCtor: vi.fn(function () { return { dispose: vi.fn() }; }),
                chooseRenderer: vi.fn(() => ({ rendererKind: 'dom', useCanvasAddon: false })),
                createElement: vi.fn(() => el),
                terminalRoot: { appendChild: vi.fn() },
                ResizeObserverCtor: vi.fn(function () { return { observe: vi.fn(), disconnect: vi.fn() }; }),
                createScrollState: vi.fn(() => ({ handleXtermScroll: vi.fn() })),
                createScheduler: vi.fn(() => ({ requestFit: vi.fn(), requestResizeObserved: vi.fn(), dispose: vi.fn() })),
                createSnapshotReplay: vi.fn(() => ({ dispose: vi.fn() })),
                navigatorUserAgent: 'ua-test',
            },
            term,
        };
    }

    it('installs shared reconstruction in the shipped runtime without a competing row-only detector', () => {
        const { deps, term } = makeDeps();
        const provider = { provideLinks: vi.fn() };
        const createProvider = vi.fn(() => provider);
        vi.stubGlobal('window', { __omtTerminalSelectionText: { terminalSelectionLinkProvider: createProvider } });
        try {
            deps.openExternalUrl = vi.fn();
            const app = { _terminalOptions: () => ({}), _claudeTuiWrapEnabled: () => false };
            const entry = createTerminalSessionRuntime({ app, sessionId: 's1', deps });
            expect(term.registerLinkProvider).toHaveBeenCalledWith(provider);
            expect(createProvider.mock.calls[0][1]()).toEqual({ paragraphWrap: false, urlRegex: WEB_LINKS_URL_REGEX });
            expect(createProvider.mock.calls[0][2]).toBe(deps.openExternalUrl);
            expect(deps.WebLinksAddonCtor).not.toHaveBeenCalled();
            expect(entry.webLinksAddon).toBeNull();
        } finally { vi.unstubAllGlobals(); }
    });

    it('passes { urlRegex } so CJK-aware matching overrides the xterm default', () => {
        const { deps } = makeDeps();
        createTerminalSessionRuntime({ app: { _terminalOptions: () => ({}) }, sessionId: 's1', deps });
        expect(deps.WebLinksAddonCtor).toHaveBeenCalledTimes(1);
        expect(deps.WebLinksAddonCtor).toHaveBeenCalledWith(expect.any(Function), { urlRegex: WEB_LINKS_URL_REGEX });
    });

    it('routes OSC 8 link activation through openExternalUrl on a modifier click', () => {
        const { deps } = makeDeps();
        deps.openExternalUrl = vi.fn();
        createTerminalSessionRuntime({ app: { _terminalOptions: () => ({}) }, sessionId: 's1', deps });

        const { linkHandler } = deps.TerminalCtor.mock.calls[0][0];
        linkHandler.activate({ metaKey: true }, 'https://example.com/a');
        linkHandler.activate({ ctrlKey: true }, 'https://example.com/b');
        expect(deps.openExternalUrl).toHaveBeenCalledTimes(2);

        // Plain clicks and synthetic-free calls stay inert: the TUI owns them.
        deps.openExternalUrl.mockClear();
        linkHandler.activate({}, 'https://example.com/c');
        linkHandler.activate(null, 'https://example.com/d');
        expect(deps.openExternalUrl).not.toHaveBeenCalled();
    });

    // W4-07 / B4-03 (issue #16 audit): an OSC 8 URI is attacker-controlled
    // terminal output whose visible text can claim to be an https:// link.
    // terminal.js wires deps.openExternalUrl to shell_bridge.openExternalUrl,
    // which now keeps absolute http(s) only — exercised here end to end with
    // the real bridge function instead of a mock.
    it('drops non-http OSC 8 URIs before they can reach window.open (W4-07 / B4-03)', () => {
        const { deps } = makeDeps();
        const win = { open: vi.fn() };
        // Same wiring as TerminalApp._getOrCreateTerminal's deps.openExternalUrl.
        deps.openExternalUrl = (url) => openExternalUrl(win, null, { url });
        createTerminalSessionRuntime({ app: { _terminalOptions: () => ({}) }, sessionId: 's1', deps });

        const { linkHandler } = deps.TerminalCtor.mock.calls[0][0];
        for (const uri of ['file:///etc/passwd', 'intent://x#Intent;end', 'javascript:alert(1)', 'data:text/html,<b>x</b>']) {
            linkHandler.activate({ ctrlKey: true }, uri);
        }
        expect(win.open).not.toHaveBeenCalled();

        linkHandler.activate({ ctrlKey: true }, 'https://example.com/a');
        expect(win.open).toHaveBeenCalledTimes(1);
        expect(win.open).toHaveBeenCalledWith('https://example.com/a', '_blank', 'noopener');
    });

    it("terminal.js hands links to shell_bridge.openExternalUrl; window.open is only the bridge-less fallback", () => {
        const src = readFileSync(join(repoRoot, 'web', 'src', 'js', 'terminal.js'), 'utf-8');
        expect(src).toMatch(
            /openExternalUrl:\s*\(url\)\s*=>\s*\{\s*const sb = window\.__omtShellBridge;\s*if \(sb && typeof sb\.openExternalUrl === 'function'\) \{\s*sb\.openExternalUrl\(window,\s*this\._shellInfo,\s*\{\s*url\s*\}\);\s*\} else if \(typeof window\.open === 'function'\) \{\s*window\.open\(url,\s*'_blank',\s*'noopener'\);\s*\}\s*\},/,
        );
    });
});
