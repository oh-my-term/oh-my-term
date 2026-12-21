// @vitest-environment jsdom
// Manual unwrap dialog: "copy (manual unwrap)" opens a per-line join editor
// over the frozen selection snapshot. Only explicitly selected rows join.
// Mirrors the behavior-test pattern of terminal_selection_desktop_menu.
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { readSource } from './helpers/source.js';
import {
    extractTerminalHttpUrls,
    extractTerminalHttpUrlsFromRows,
    terminalHttpUrlHost,
} from '../terminal_runtime.js';

const terminalSource = readSource('js/terminal.js');

function terminalAppClass() {
    return new Function(`return class TestTerminalApp {
        constructor() {
            this.terminals = {};
            this._shellInfo = null;
            this.isMobile = false;
        }
        ${terminalSource}
    }`)();
}

const DESKTOP_UA = 'Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 Chrome/120 Safari/537.36';

function stubUserAgent(ua) {
    Object.defineProperty(window.navigator, 'userAgent', {
        get: () => ua,
        configurable: true,
    });
}

describe('terminal selection manual unwrap dialog', () => {
    let app;
    let entry;
    let el;
    let copied;
    let toasts;
    let snapshot;

    beforeEach(() => {
        vi.useFakeTimers();
        document.body.innerHTML = '';
        document.getSelection()?.removeAllRanges();
        stubUserAgent(DESKTOP_UA);
        copied = [];
        toasts = [];
        snapshot = {
            text: 'first line\n  second joined\n  third row',
            foldedText: 'first line second joined\n  third row',
            lines: [
                { join: 'first line', glue: '', ruleJoined: false },
                { join: 'second joined', glue: ' ', ruleJoined: true },
                { join: 'third row', glue: '', ruleJoined: false },
            ],
            urls: [],
            links: [],
            pathText: null,
            bufferType: 'alternate',
            cols: 80,
        };
        window.__omtTerminalBrowser = { isAndroidChromeUserAgent: vi.fn(() => false) };
        window.__omtTerminalSelectionText = {
            captureTerminalSelection: vi.fn(() => snapshot),
        };
        window.__omtLongPress = {
            selectionTextForRange: () => snapshot.text,
            foldedSelectionTextForRange: () => snapshot.foldedText,
            linkSelectionRowsForRange: () => [{ text: snapshot.foldedText }],
            boundaryToClient: () => null,
            touchToSelectionPoint: (_t, x, y) => ({
                hitCol: Math.max(0, Math.floor(x / 10)),
                boundaryCol: Math.max(0, Math.floor(x / 10)),
                row: Math.max(0, Math.floor(y / 20)),
            }),
            orderedCellRange: (a, b) => {
                const ao = a.row * 80 + a.col;
                const bo = b.row * 80 + b.col;
                return ao <= bo ? { start: a, end: b } : { start: b, end: a };
            },
            selectionLength: ({ startCol, startRow, endCol, endRow, cols }) =>
                (endRow - startRow) * cols + endCol - startCol,
        };
        window.__omtTerminalRuntime = {
            extractTerminalHttpUrls,
            extractTerminalHttpUrlsFromRows,
            terminalHttpUrlHost,
        };
        window.__omtShellBridge = {
            openExternalUrl: vi.fn(),
            writeClipboardText: vi.fn(async (_win, _info, { text }) => { copied.push(text); }),
        };
        window.__omtPasteSafety = {
            handleTerminalCopy: vi.fn(async (text, deps) => { await deps.clipboard.writeText(text); }),
        };
        const App = terminalAppClass();
        app = new App();
        app.escHtml = value => String(value)
            .replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;');
        app._terminalT = (key, vars = {}) => (vars && Object.keys(vars).length
            ? `${key}:${Object.values(vars).join(',')}` : key);
        app._terminalTHtml = app._terminalT;
        app.t = key => key;
        app._syncAllInputModes = vi.fn();
        app._updateSelectionHandles = vi.fn();
        app.showToast = vi.fn(msg => toasts.push(msg));
        app.getPasteSafetyMode = () => 'off';
        app.showMixedScriptModal = vi.fn(async () => true);
        el = document.createElement('div');
        document.body.appendChild(el);
        entry = {
            sessionId: 's1',
            el,
            term: {
                cols: 80,
                modes: { mouseTrackingMode: 'none' },
                buffer: { active: {} },
                hasSelection: vi.fn(() => true),
                getSelection: vi.fn(() => snapshot.text),
                getSelectionPosition: vi.fn(() => ({ start: { x: 2, y: 4 }, end: { x: 9, y: 6 } })),
                clearSelection: vi.fn(),
                select: vi.fn(),
                focus: vi.fn(),
            },
            dispose: vi.fn(),
        };
        app.terminals.s1 = entry;
    });

    afterEach(() => {
        // A dialog left open by one test keeps its document keydown trap
        // alive; the next test's Tab then hits the detached dialog's trap.
        app?._hideManualUnwrapDialog();
        entry?._disposeDesktopSelectionMenu?.();
        app?._hideTerminalSelectionOverlay({ clear: false });
        document.getSelection()?.removeAllRanges();
        vi.useRealTimers();
        delete window.__omtLongPress;
        delete window.__omtTerminalRuntime;
        delete window.__omtTerminalSelectionText;
        delete window.__omtShellBridge;
        delete window.__omtPasteSafety;
        delete window.__omtTerminalBrowser;
        delete window.__omtTerminalPathLinks;
    });

    function openMenu() {
        app._initDesktopSelectionMenu(entry);
        el.dispatchEvent(new MouseEvent('mousedown', {
            button: 2, bubbles: true, cancelable: true, clientX: 120, clientY: 150,
        }));
        el.dispatchEvent(new MouseEvent('contextmenu', {
            bubbles: true, cancelable: true, clientX: 120, clientY: 150,
        }));
        return document.getElementById('terminalSelectionMenu');
    }

    function openDialog() {
        const menu = openMenu();
        expect(menu).toBeTruthy();
        menu.querySelector('#terminalSelectionManualUnwrap').click();
        const overlay = document.querySelector('[data-terminal-manual-unwrap]');
        expect(overlay).toBeTruthy();
        expect(document.getElementById('terminalSelectionMenu')).toBeFalsy();
        return overlay;
    }

    it('opens the editor with no pre-checks and a disabled first row', () => {
        const overlay = openDialog();
        const boxes = [...overlay.querySelectorAll('.terminal-manual-unwrap-row input')];
        expect(boxes).toHaveLength(3);
        expect(boxes[0].disabled).toBe(true);
        expect(boxes[0].checked).toBe(false);
        expect(boxes[1].checked).toBe(false);
        expect(boxes[2].checked).toBe(false);
        expect(overlay.querySelector('.terminal-manual-unwrap-toggle input')).toBeNull();
        // Rows show the raw line text (indent included), clipped by CSS.
        const rows = [...overlay.querySelectorAll('.terminal-manual-unwrap-text')];
        expect(rows.map(r => r.textContent)).toEqual(['first line', '  second joined', '  third row']);
    });

    it('preview shows the exact join result and returns to the editor', async () => {
        const overlay = openDialog();
        overlay.querySelectorAll('.terminal-manual-unwrap-row input')[1].click();
        const previewBtn = overlay.querySelectorAll('.modal-actions .modal-btn')[0];
        previewBtn.click();
        const preview = overlay.querySelector('.terminal-manual-unwrap-preview');
        expect(preview.hidden).toBe(false);
        // Selected box (row 2) joined with its glue space and indent stripped.
        expect(preview.value).toBe('first line second joined\n  third row');
        expect(overlay.querySelector('.terminal-manual-unwrap-list').hidden).toBe(true);
        // Manual override round-trips: check row 3 too, preview again.
        previewBtn.click(); // back to editor
        expect(overlay.querySelector('.terminal-manual-unwrap-list').hidden).toBe(false);
        const boxes = [...overlay.querySelectorAll('.terminal-manual-unwrap-row input')];
        boxes[2].checked = true;
        previewBtn.click();
        expect(overlay.querySelector('.terminal-manual-unwrap-preview').value)
            .toBe('first line second joinedthird row');
    });

    it('copy writes the joined text through paste safety and closes', async () => {
        const overlay = openDialog();
        overlay.querySelectorAll('.terminal-manual-unwrap-row input')[1].click();
        const copyBtn = overlay.querySelectorAll('.modal-actions .modal-btn')[1];
        copyBtn.click();
        await vi.advanceTimersByTimeAsync(0);
        expect(copied).toEqual(['first line second joined\n  third row']);
        expect(window.__omtPasteSafety.handleTerminalCopy).toHaveBeenCalled();
        expect(toasts).toContain('copied');
        expect(document.querySelector('[data-terminal-manual-unwrap]')).toBeFalsy();
    });

    it('a refused clipboard keeps the dialog open for retry', async () => {
        window.__omtShellBridge.writeClipboardText = vi.fn(async () => { throw new Error('denied'); });
        const overlay = openDialog();
        const copyBtn = overlay.querySelectorAll('.modal-actions .modal-btn')[1];
        copyBtn.click();
        await vi.advanceTimersByTimeAsync(0);
        expect(toasts).toContain('copy_failed');
        expect(document.querySelector('[data-terminal-manual-unwrap]')).toBeTruthy();
        expect(copyBtn.disabled).toBe(false);
    });

    it('Escape and overlay clicks close the dialog', () => {
        const overlay = openDialog();
        document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
        expect(document.querySelector('[data-terminal-manual-unwrap]')).toBeFalsy();
        const overlay2 = openDialog();
        overlay2.dispatchEvent(new MouseEvent('click', { bubbles: true }));
        expect(document.querySelector('[data-terminal-manual-unwrap]')).toBeFalsy();
    });

    it('previews the sanitized clipboard text, not the raw join', () => {
        window.__omtPasteSafety.sanitizeForCopy = vi.fn(text => ({ text: text.normalize('NFC').replace(/\u200b/g, '') }));
        snapshot.lines = [{ join: 'first\u200b line', glue: '', ruleJoined: false },
            ...snapshot.lines.slice(1)];
        const overlay = openDialog();
        overlay.querySelectorAll('.terminal-manual-unwrap-row input')[1].click();
        const previewBtn = overlay.querySelectorAll('.modal-actions .modal-btn')[0];
        previewBtn.click();
        // The zero-width char exists only in the raw join, so the sanitized
        // result (not the raw one) is what the preview shows.
        expect(overlay.querySelector('.terminal-manual-unwrap-preview').value)
            .toBe('first line second joined\n  third row');
        expect(window.__omtPasteSafety.sanitizeForCopy).toHaveBeenCalled();
    });
    it('an explicit empty manualText never falls back to pending text', async () => {
        entry._pendingSelectionText = 'UNRELATED';
        entry._pendingFoldedSelectionText = 'UNRELATED';
        const ok = await app._copyTerminalSelection(entry, { manualText: '' });
        expect(ok).toBe(false);
        expect(copied).toEqual([]);
    });
    it('a finished copy closes only its own dialog, not a newer one', async () => {
        let resolveWrite;
        window.__omtShellBridge.writeClipboardText = vi.fn(() => new Promise(resolve => { resolveWrite = resolve; }));
        const overlayA = openDialog();
        const copyBtnA = overlayA.querySelectorAll('.modal-actions .modal-btn')[1];
        copyBtnA.click();
        // While A's write is pending: close A, open B.
        app._hideManualUnwrapDialog();
        const overlayB = openDialog();
        resolveWrite && resolveWrite();
        await vi.advanceTimersByTimeAsync(0);
        expect(document.querySelector('[data-terminal-manual-unwrap]')).toBeTruthy();
        expect(overlayB.isConnected).toBe(true);
        expect(overlayA.isConnected).toBe(false);
    });
    it('hides the menu entry for single-line selections', () => {
        snapshot = { ...snapshot, text: 'only line', lines: [{ join: 'only line', glue: '', ruleJoined: false }] };
        const menu = openMenu();
        expect(menu.querySelector('#terminalSelectionManualUnwrap')).toBeFalsy();
        expect(menu.querySelector('#terminalSelectionFoldCopy')).toBeNull();
    });

// Field report 2026-11-20: checking the split "apk" line used to join it
// with a space ("h3s-query. apk"). The boundary now suggests a tight join,
// can be flipped per boundary, and the dialog detects the resulting URL so
// a failed automatic recognition is still one tap away from a correct copy.
describe('manual unwrap filename split', () => {
    const url = 'http://gpu1.example.test/share/h3s-app/h3s-query.apk';
    function splitSnapshot() {
        snapshot.text = '  http://gpu1.example.test/share/h3s-app/h3s-query.\n  apk';
        snapshot.foldedText = '  ' + url;
        snapshot.lines = [
            { join: 'http://gpu1.example.test/share/h3s-app/h3s-query.', glue: '', ruleJoined: false },
            { join: 'apk', glue: '', ruleJoined: true },
        ];
    }
    it('lists a tight-joined URL with copy and open actions in both modes', async () => {
        splitSnapshot();
        const overlay = openDialog();
        overlay.querySelectorAll('.terminal-manual-unwrap-row input')[1].click();
        const glue = overlay.querySelector('.terminal-manual-unwrap-glue');
        expect(glue.textContent).toBe('manual_unwrap_glue_tight');
        const row = overlay.querySelector('.terminal-manual-unwrap-link');
        expect(row.querySelector('span').textContent).toBe(url);
        expect(overlay.querySelectorAll('.modal-actions .modal-btn')[1].hidden).toBe(true);
        const [copy, open] = row.querySelectorAll('button');
        expect(copy.querySelector('svg')).toBeTruthy();
        expect(open.querySelector('svg')).toBeTruthy();
        open.click();
        expect(window.__omtShellBridge.openExternalUrl)
            .toHaveBeenCalledWith(window, app._shellInfo, { url });
        expect(overlay.isConnected).toBe(true);
        const previewBtn = overlay.querySelectorAll('.modal-actions .modal-btn')[0];
        previewBtn.click();
        expect(overlay.querySelector('.terminal-manual-unwrap-preview').value).toBe('  ' + url);
        const link = overlay.querySelector('.terminal-manual-unwrap-link');
        expect(link.querySelector('span').textContent).toBe(url);
        link.querySelector('button[title="copy_link"]').click();
        await vi.advanceTimersByTimeAsync(0);
        expect(copied).toContain(url);
        expect(window.__omtShellBridge.writeClipboardText).toHaveBeenCalled();
    });
    it('flips a boundary between tight and space', () => {
        splitSnapshot();
        const overlay = openDialog();
        overlay.querySelectorAll('.terminal-manual-unwrap-row input')[1].click();
        const previewBtn = overlay.querySelectorAll('.modal-actions .modal-btn')[0];
        const glue = overlay.querySelector('.terminal-manual-unwrap-glue');
        expect(glue.hidden).toBe(false);
        glue.click();
        expect(glue.textContent).toBe('manual_unwrap_glue_space');
        previewBtn.click();
        expect(overlay.querySelector('.terminal-manual-unwrap-preview').value)
            .toBe('  http://gpu1.example.test/share/h3s-app/h3s-query. apk');
        previewBtn.click();
        glue.click();
        expect(glue.textContent).toBe('manual_unwrap_glue_tight');
        previewBtn.click();
        expect(overlay.querySelector('.terminal-manual-unwrap-preview').value).toBe('  ' + url);
    });
    it('suppresses the incomplete URL until the seam is joined', () => {
        snapshot.text = '  https://example.com/file.\n  foo';
        snapshot.lines = [
            { join: 'https://example.com/file.', glue: '', ruleJoined: false },
            { join: 'foo', glue: '', ruleJoined: false },
        ];
        const overlay = openDialog();
        expect(overlay.querySelector('.terminal-manual-unwrap-link')).toBeFalsy();
        const previewBtn = overlay.querySelectorAll('.modal-actions .modal-btn')[0];
        previewBtn.click();
        expect(overlay.querySelector('.terminal-manual-unwrap-preview').value)
            .toBe('  https://example.com/file.\n  foo');
        // The automatic pass declined this boundary; the preview must not
        // republish the truncated prefix just by re-scanning the text.
        expect(overlay.querySelector('.terminal-manual-unwrap-link')).toBeFalsy();
        previewBtn.click();
        const boxes = [...overlay.querySelectorAll('.terminal-manual-unwrap-row input')];
        boxes[1].checked = true;
        boxes[1].dispatchEvent(new Event('change'));
        expect(overlay.querySelector('.terminal-manual-unwrap-link span').textContent)
            .toBe('https://example.com/file.foo');
        boxes[1].checked = false;
        boxes[1].dispatchEvent(new Event('change'));
        expect(overlay.querySelector('.terminal-manual-unwrap-link')).toBeFalsy();
    });
    it('routes link copying through paste safety (sanitize + mixed script)', async () => {
        splitSnapshot();
        const overlay = openDialog();
        overlay.querySelectorAll('.terminal-manual-unwrap-row input')[1].click();
        overlay.querySelectorAll('.modal-actions .modal-btn')[0].click();
        window.__omtPasteSafety.handleTerminalCopy.mockClear();
        overlay.querySelector('.terminal-manual-unwrap-link button[title="copy_link"]').click();
        await vi.advanceTimersByTimeAsync(0);
        expect(window.__omtPasteSafety.handleTerminalCopy).toHaveBeenCalled();
        expect(copied).toContain(url);
    });
    it('Tab from the editable preview is not swallowed', () => {
        const overlay = openDialog();
        overlay.querySelectorAll('.modal-actions .modal-btn')[0].click();
        const preview = overlay.querySelector('.terminal-manual-unwrap-preview');
        preview.focus();
        const tab = new KeyboardEvent('keydown', { key: 'Tab', bubbles: true, cancelable: true });
        document.dispatchEvent(tab);
        expect(tab.defaultPrevented).toBe(false);
        // Wrapping at the last control still traps.
        const cancel = overlay.querySelectorAll('.modal-actions .modal-btn')[2];
        cancel.focus();
        const wrap = new KeyboardEvent('keydown', { key: 'Tab', bubbles: true, cancelable: true });
        document.dispatchEvent(wrap);
        expect(wrap.defaultPrevented).toBe(true);
    });
    it('lets the user confirm an ambiguous suffix with a tight join', () => {
        snapshot.text = '  https://example.com/file.\n  foo';
        snapshot.lines = [
            { join: 'https://example.com/file.', glue: '', ruleJoined: false },
            { join: 'foo', glue: '', ruleJoined: false },
        ];
        const overlay = openDialog();
        const boxes = [...overlay.querySelectorAll('.terminal-manual-unwrap-row input')];
        expect(boxes[1].checked).toBe(false);
        boxes[1].checked = true;
        boxes[1].dispatchEvent(new Event('change'));
        overlay.querySelectorAll('.modal-actions .modal-btn')[0].click();
        expect(overlay.querySelector('.terminal-manual-unwrap-preview').value)
            .toBe('  https://example.com/file.foo');
        expect(overlay.querySelector('.terminal-manual-unwrap-link span').textContent)
            .toBe('https://example.com/file.foo');
    });
    it('lets the user edit the preview and copies exactly that text', async () => {
        splitSnapshot();
        const overlay = openDialog();
        const previewBtn = overlay.querySelectorAll('.modal-actions .modal-btn')[0];
        previewBtn.click();
        const preview = overlay.querySelector('.terminal-manual-unwrap-preview');
        expect(preview.tagName).toBe('TEXTAREA');
        preview.value = 'http://gpu1.example.test/share/h3s-app/h3s-query .apk';
        preview.dispatchEvent(new Event('input'));
        expect(overlay.querySelector('.terminal-manual-unwrap-link span').textContent)
            .toBe('http://gpu1.example.test/share/h3s-app/h3s-query');
        overlay.querySelectorAll('.modal-actions .modal-btn')[1].click();
        await vi.advanceTimersByTimeAsync(0);
        expect(copied).toEqual(['http://gpu1.example.test/share/h3s-app/h3s-query .apk']);
    });
    it('lists every recognized URL and keeps preview edits when switching back', () => {
        const overlay = openDialog();
        const previewBtn = overlay.querySelectorAll('.modal-actions .modal-btn')[0];
        previewBtn.click();
        const preview = overlay.querySelector('.terminal-manual-unwrap-preview');
        const urls = Array.from({ length: 8 }, (_, i) => `https://example.com/file-${i}`);
        preview.value = [...urls, urls[0], 'https://EXAMPLE.com:443/file-0'].join('\n');
        preview.dispatchEvent(new Event('input'));
        const addresses = () => [...overlay.querySelectorAll('.terminal-manual-unwrap-link span')]
            .map(el => el.textContent);
        expect(addresses()).toEqual(urls);
        previewBtn.click();
        expect(addresses()).toEqual(urls);
    });
    it('cancel closes the editor without writing anything', () => {
        const overlay = openDialog();
        const cancel = overlay.querySelectorAll('.modal-actions .modal-btn')[2];
        expect(cancel.textContent).toBe('cancel');
        cancel.click();
        expect(document.querySelector('[data-terminal-manual-unwrap]')).toBeFalsy();
        expect(copied).toEqual([]);
    });
});

describe('selection menu close keeps the frozen frame', () => {
    it('dismisses the menu without copying; selection stays frozen', () => {
        const menu = openMenu();
        expect(entry.selectionFrozen).toBe(true);
        const close = menu.querySelector('#terminalSelectionClose');
        expect(close).toBeTruthy();
        close.click();
        expect(document.getElementById('terminalSelectionMenu')).toBeFalsy();
        expect(copied).toEqual([]);
        expect(entry.selectionFrozen).toBe(true);
        expect(entry.el.querySelector('.term-sel-freeze-badge')).toBeTruthy();
        expect(entry._selectionRange).toBeTruthy();
        expect(entry._pendingSelectionText).toBeTruthy();
    });
    it('the next plain press releases the freeze (desktop has no handles)', () => {
        const menu = openMenu();
        menu.querySelector('#terminalSelectionClose').click();
        // A right-click may open a fresh menu; it must not release first.
        document.dispatchEvent(new MouseEvent('mousedown', {
            button: 2, bubbles: true, cancelable: true,
        }));
        expect(entry.selectionFrozen).toBe(true);
        document.dispatchEvent(new MouseEvent('mousedown', {
            button: 0, bubbles: true, cancelable: true,
        }));
        expect(entry.selectionFrozen).toBe(false);
        expect(entry.el.querySelector('.term-sel-freeze-badge')).toBeFalsy();
    });
});
});
