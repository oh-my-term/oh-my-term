// @vitest-environment jsdom
import { describe, it, expect, vi } from 'vitest';
import {
    pathAtLineColumn,
    pathLikeSelectionText,
    resolveFilesPath,
    navigateTerminalPath,
    terminalPathLinkProvider,
    cellIndexAtStringIndex,
    cellRangeForStringRange,
    stringIndexAtCell,
    terminalFileLinkPath,
} from '../terminal_path_links.js';

// Fake IBufferLine: cells is an array of [chars, width] pairs (width 0 marks
// the continuation half of a wide glyph).
function bufferLineFromCells(cells) {
    return {
        translateToString: () => cells.filter(c => c[1] > 0).map(c => c[0]).join(''),
        getCell: (x) => (cells[x]
            ? { getChars: () => cells[x][0], getWidth: () => cells[x][1] }
            : undefined),
    };
}

function asciiLine(text) {
    return bufferLineFromCells(text.split('').map(ch => [ch, 1]));
}

// CJK glyphs render two cells wide: each char contributes one [char, 2] cell
// followed by a ['', 0] continuation cell.
function cjkPrefixedLine(cjk, rest) {
    const cells = [];
    for (const ch of cjk) cells.push([ch, 2], ['', 0]);
    for (const ch of rest) cells.push([ch, 1]);
    return bufferLineFromCells(cells);
}

describe('terminal path links', () => {
    it.each(['src/bin', '目录/构建', 'README.md', '.env', 'src\\build.cmd'])(
        'recognizes relative path %s under the pointer and in a selection',
        (path) => {
            const line = 'edit ' + path + ':12:4';
            expect(pathAtLineColumn(line, 5)).toEqual({ path, start: 5, end: 5 + path.length });
            expect(pathLikeSelectionText('「' + path + ':12:4」')).toBe(path);
            const term = { buffer: { active: { getLine: () => asciiLine(line) } } };
            terminalPathLinkProvider({}, term).provideLinks(1, (links) => {
                expect(links.map(link => link.text)).toEqual([path]);
            });
        },
    );

    it('resolves relative names against the supplied directory', () => {
        expect(resolveFilesPath('README.md', '/work')).toBe('/work/README.md');
        expect(resolveFilesPath('../My Notes', '/work/app')).toBe('/work/app/../My Notes');
        expect(resolveFilesPath('src\\build.cmd', 'D:\\work\\')).toBe('D:\\work\\src\\build.cmd');
        expect(resolveFilesPath('E:\\', 'D:\\work')).toBe('E:\\');
    });

    it('routes explicit terminal file links to the attached device only', () => {
        expect(terminalFileLinkPath('file:///work/a%20b.md#L2')).toBe('/work/a b.md');
        expect(terminalFileLinkPath('file:///D:/repo/main.ts')).toBe('D:/repo/main.ts');
        expect(terminalFileLinkPath('docs/report.md')).toBe('docs/report.md');
        expect(terminalFileLinkPath('file://another-device/work/a.md')).toBeNull();
        expect(terminalFileLinkPath('javascript:alert(1)')).toBeNull();
    });

    it('lets the user pick between process matches before Files opens', async () => {
        HTMLDialogElement.prototype.showModal ||= function () { this.open = true; };
        HTMLDialogElement.prototype.close ||= function () {
            this.open = false;
            this.dispatchEvent(new Event('close'));
        };
        const paths = ['/one/src/main.ts', '/two/src/main.ts'];
        const app = {
            currentSessionId: 'session',
            t: key => key,
            _fileSurfaceWs: () => ({ readyState: WebSocket.OPEN }),
            _fileSend: vi.fn((msg, reply) => {
                if (msg.type === 'file_resolve_terminal_path') {
                    reply({ data: JSON.stringify({
                        complete: true,
                        matches: paths.map(path => ({ path, process: 'node', foreground: true })),
                    }) });
                } else reply({ error: 'file' });
            }),
            switchView: vi.fn(), fileOpen: vi.fn(),
        };
        navigateTerminalPath(app, 'src/main.ts', 'session', { live: true });
        await vi.waitFor(() => expect(document.querySelectorAll('.terminal-path-candidate')).toHaveLength(2));
        expect(app.switchView).not.toHaveBeenCalled();
        document.querySelectorAll('.terminal-path-candidate')[1].click();
        await vi.waitFor(() => expect(app.fileOpen).toHaveBeenCalledWith(paths[1]));
    });

    it('extracts an absolute path under the clicked terminal column', () => {
        const line = 'vim /var/log/nginx/error.log:12';
        const match = pathAtLineColumn(line, line.indexOf('nginx'));
        expect(match).toEqual({
            path: '/var/log/nginx/error.log',
            start: 4,
            end: 28,
        });
    });

    it('strips leading @ from anchored @path mentions in terminal paths and selections', () => {
        const line = '通过 @~/.config/feg/rds/crm.ini 授予';
        const match = pathAtLineColumn(line, line.indexOf('crm.ini'));
        expect(match).toEqual({
            path: '~/.config/feg/rds/crm.ini',
            start: line.indexOf('~/'),
            end: line.indexOf('~/') + '~/.config/feg/rds/crm.ini'.length,
        });
        expect(pathLikeSelectionText('@~/.config/feg/rds/crm.ini')).toBe('~/.config/feg/rds/crm.ini');
    });

    it('maps string indexes to cell columns across wide glyphs', () => {
        const line = cjkPrefixedLine('配置文件', ': /home/user/app.json');
        // String: 配置文件: /home/user/app.json — path starts at string 6,
        // but at cell 10 (four 2-cell glyphs before it).
        expect(line.translateToString()).toBe('配置文件: /home/user/app.json');
        expect(cellIndexAtStringIndex(line, 6)).toBe(10);
        expect(cellIndexAtStringIndex(line, 0)).toBe(0);
        // end index (exclusive) lands one past the last path cell
        expect(cellIndexAtStringIndex(line, 25)).toBe(29);
    });

    it('maps cell columns to string indexes across wide glyphs', () => {
        const line = cjkPrefixedLine('配置文件', ': /home/user/app.json');
        expect(stringIndexAtCell(line, 10)).toBe(6);
        expect(stringIndexAtCell(line, 9)).toBe(5);
        expect(stringIndexAtCell(line, 0)).toBe(0);
    });

    // cellRangeForStringRange backs the long-press word selection: word
    // bounds come back as string indexes (walkWordBounds over
    // translateToString) while term.select()/handles speak cell columns.
    // Each wide glyph before the word shifts both boundaries by one cell;
    // without the conversion the selection drifted by one cell per
    // preceding wide glyph (user-visible: copied text off by 2-3 chars).
    it('cellRangeForStringRange is identity on pure-ASCII lines', () => {
        const line = asciiLine('ab foo cd');
        // word "foo": string 3..6 (exclusive)
        expect(cellRangeForStringRange(line, 3, 6)).toEqual({ startCell: 3, endCell: 6 });
    });

    it('cellRangeForStringRange shifts both bounds past leading wide glyphs', () => {
        // 你好 occupy cells 0-3; "foo" is string 3..6 → cells 5..8
        const line = cjkPrefixedLine('你好', ' foo bar');
        expect(line.translateToString()).toBe('你好 foo bar');
        expect(cellRangeForStringRange(line, 3, 6)).toEqual({ startCell: 5, endCell: 8 });
    });

    it('cellRangeForStringRange extends past a wide word tail (continuation cell)', () => {
        // "ab 中文 cd": 中文 is string 3..5 → cells 3..6 exclusive; the raw
        // end lookup lands on 文's continuation cell and must move +1 so the
        // selection covers both halves of 文.
        const cells = [];
        for (const ch of 'ab ') cells.push([ch, 1]);
        for (const ch of '中文') cells.push([ch, 2], ['', 0]);
        for (const ch of ' cd') cells.push([ch, 1]);
        const line = bufferLineFromCells(cells);
        expect(cellRangeForStringRange(line, 3, 5)).toEqual({ startCell: 3, endCell: 7 });
    });

    it('cellRangeForStringRange tolerates word tails at end of line', () => {
        // Wide tail at EOL: the continuation cell exists → +1 lands exactly
        // on the line width.
        const wideCells = [];
        for (const ch of 'ab ') wideCells.push([ch, 1]);
        for (const ch of '中文') wideCells.push([ch, 2], ['', 0]);
        const wideLine = bufferLineFromCells(wideCells);
        expect(cellRangeForStringRange(wideLine, 3, 5)).toEqual({ startCell: 3, endCell: 7 });
        // Narrow tail at EOL: getCell past the last cell returns undefined —
        // no throw, no +1.
        expect(cellRangeForStringRange(asciiLine('ab c'), 3, 4)).toEqual({ startCell: 3, endCell: 4 });
    });

    it('cellRangeForStringRange starts on the lead cell after a wide separator', () => {
        // "回复　谢谢" with U+3000 (wide AND a word separator): pressing 谢
        // walks to word 3..5; the raw start lookup lands on the U+3000's
        // continuation cell and must move +1 to 谢's lead cell.
        const cells = [];
        for (const ch of '回复　谢谢') cells.push([ch, 2], ['', 0]);
        const line = bufferLineFromCells(cells);
        expect(line.translateToString()).toBe('回复　谢谢');
        expect(cellRangeForStringRange(line, 3, 5)).toEqual({ startCell: 6, endCell: 10 });
    });

    it('cellRangeForStringRange keeps a wide word head on its lead cell', () => {
        // word "中" is string 0..1 → cells 0..2 (exclusive, tail fix +1)
        const line = cjkPrefixedLine('中', ' x');
        expect(line.translateToString()).toBe('中 x');
        expect(cellRangeForStringRange(line, 0, 1)).toEqual({ startCell: 0, endCell: 2 });
    });

    it('navigates directories to the Files tab listing and file paths to the preview', () => {
        const app = {
            switchView: vi.fn(),
            fileListDir: vi.fn(),
            fileOpen: vi.fn(),
        };
        navigateTerminalPath(app, '/var/log/');
        navigateTerminalPath(app, '/var/log/app.log');
        expect(app.switchView).toHaveBeenCalledWith('files');
        expect(app.fileListDir).toHaveBeenCalledWith('/var/log');
        expect(app.fileOpen).toHaveBeenCalledWith('/var/log/app.log');
    });

    it('opens a cached file path in the preview without a round trip', () => {
        const app = {
            switchView: vi.fn(),
            fileListDir: vi.fn(),
            fileOpen: vi.fn(),
            currentSessionId: 'sess-1',
            _fileSend: vi.fn(),
            _currentFileItems: {
                '/var/log/app.log': { name: 'app.log', is_dir: false, size: 1 },
            },
        };
        navigateTerminalPath(app, '/var/log/app.log');
        expect(app.fileOpen).toHaveBeenCalledWith('/var/log/app.log');
        expect(app._fileSend).not.toHaveBeenCalled();
        expect(app.fileListDir).not.toHaveBeenCalled();
    });

    it('treats slashless terminal paths as directories when the current file listing knows they are directories', () => {
        const app = {
            switchView: vi.fn(),
            fileListDir: vi.fn(),
            fileOpen: vi.fn(),
            currentSessionId: 'sess-1',
            _fileSend: vi.fn((msg, cb) => cb({ data: '[]' })),
        };

        navigateTerminalPath(app, '~/share');

        expect(app.switchView).toHaveBeenCalledWith('files');
        expect(app._fileSend).toHaveBeenCalledWith(
            expect.objectContaining({
                type: 'file_list',
                session_id: 'sess-1',
                cwd: '~/share',
            }),
            expect.any(Function),
        );
        expect(app.fileListDir).toHaveBeenCalledWith('~/share');
        expect(app.fileOpen).not.toHaveBeenCalled();
    });

    it('opens the preview when a terminal path is not a directory', () => {
        const configPath = '~/.config/agentcall/config.yaml';
        const app = {
            switchView: vi.fn(),
            fileListDir: vi.fn(),
            fileOpen: vi.fn(),
            currentSessionId: 'sess-1',
            _fileSend: vi.fn((msg, cb) => {
                if (msg.cwd === configPath) cb({ error: 'Not a directory' });
                else cb({ data: '[]' });
            }),
        };

        navigateTerminalPath(app, configPath);

        expect(app.switchView).toHaveBeenCalledWith('files');
        expect(app._fileSend).toHaveBeenNthCalledWith(
            1,
            expect.objectContaining({
                type: 'file_list',
                session_id: 'sess-1',
                cwd: configPath,
            }),
            expect.any(Function),
        );
        expect(app.fileOpen).toHaveBeenCalledWith(configPath);
        expect(app.fileListDir).not.toHaveBeenCalled();
    });

    it('provides a ctrl-click xterm link handler that previews detected file paths', async () => {
        const app = {
            switchView: vi.fn(),
            fileListDir: vi.fn(),
            fileOpen: vi.fn(),
        };
        const lineText = 'cat /tmp/demo.txt';
        const term = {
            buffer: {
                active: {
                    getLine: () => asciiLine(lineText),
                },
            },
        };
        const provider = terminalPathLinkProvider(app, term);
        const links = await new Promise((resolve) => provider.provideLinks(1, resolve));

        expect(links).toHaveLength(1);
        links[0].activate({ ctrlKey: true }, links[0].text);
        expect(app.fileOpen).toHaveBeenCalledWith('/tmp/demo.txt');
    });

    it('uses xterm 1-based line numbers for link ranges and 0-based buffer indices', async () => {
        const app = {
            switchView: vi.fn(),
            fileListDir: vi.fn(),
            fileOpen: vi.fn(),
        };
        let requestedLine = null;
        const term = {
            buffer: {
                active: {
                    getLine: (idx) => {
                        requestedLine = idx;
                        return idx === 4 ? asciiLine('cat /tmp/demo.txt') : null;
                    },
                },
            },
        };
        const provider = terminalPathLinkProvider(app, term);
        const links = await new Promise((resolve) => provider.provideLinks(5, resolve));

        expect(requestedLine).toBe(4);
        expect(links).toHaveLength(1);
        expect(links[0].range).toEqual({
            start: { x: 5, y: 5 },
            end: { x: 17, y: 5 },
        });
    });

    it('shifts link ranges past CJK prefixes by the wide-glyph cell width', async () => {
        const app = {
            switchView: vi.fn(),
            fileListDir: vi.fn(),
            fileOpen: vi.fn(),
        };
        const path = '/home/e2e-user/.claude/settings.json';
        const term = {
            buffer: {
                active: {
                    getLine: () => cjkPrefixedLine('配置文件', ': ' + path),
                },
            },
        };
        const provider = terminalPathLinkProvider(app, term);
        const links = await new Promise((resolve) => provider.provideLinks(1, resolve));

        expect(links).toHaveLength(1);
        expect(links[0].text).toBe(path);
        // Path occupies cells 10..45 (four 2-cell glyphs + ": " before it).
        expect(links[0].range).toEqual({
            start: { x: 11, y: 1 },
            end: { x: 46, y: 1 },
        });
    });

    it('stops path links at CJK punctuation instead of swallowing trailing prose', async () => {
        const app = { switchView: vi.fn(), fileListDir: vi.fn(), fileOpen: vi.fn() };
        const path = '/home/e2e-user/.claude/settings.json';
        const cases = [
            '配置文件: ' + path + '，悬停看后续',
            '见 ' + path + '。完结',
            '见 ' + path + '）后续',
            '见 ' + path + '…等等',
            '见 ' + path + '！注意',
            '见 ' + path + '”引用',
            '配置 ' + path + '——没配的话会被拒绝',
        ];
        for (const text of cases) {
            const term = { buffer: { active: { getLine: () => asciiLine(text) } } };
            const provider = terminalPathLinkProvider(app, term);
            const links = await new Promise((resolve) => provider.provideLinks(1, resolve));
            expect(links, text).toHaveLength(1);
            expect(links[0].text, text).toBe(path);
        }
    });

    it('still matches Chinese paths in full when CJK ideographs are inside the path', async () => {
        const app = { switchView: vi.fn(), fileListDir: vi.fn(), fileOpen: vi.fn() };
        const path = '/home/用户/配置文件.json';
        const term = {
            buffer: { active: { getLine: () => asciiLine('打开 ' + path + ' 查看') } },
        };
        const provider = terminalPathLinkProvider(app, term);
        const links = await new Promise((resolve) => provider.provideLinks(1, resolve));
        expect(links).toHaveLength(1);
        expect(links[0].text).toBe(path);
    });

    it('extracts a clean path under a tapped column when CJK punctuation follows it', () => {
        const path = '/home/e2e-user/.claude/settings.json';
        const line = '配置文件: ' + path + '，悬停看后续';
        const match = pathAtLineColumn(line, line.indexOf('settings'));
        expect(match).toEqual({ path, start: 6, end: 42 });
    });
});
