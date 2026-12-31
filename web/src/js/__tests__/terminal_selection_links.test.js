// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { readSource } from './helpers/source.js';
import {
    extractTerminalHttpUrls,
    extractTerminalHttpUrlsFromRows,
    terminalHttpUrlHost,
} from '../terminal_runtime.js';
import { expandLinkRange, urlsOverlappingSelection } from '../long_press_helpers.js';

const terminalSource = readSource('js/terminal.js');
const keyboardSource = readSource('js/keyboard.js');
const bodySource = readSource('body.html');

function terminalAppClass() {
    return new Function(`return class TestTerminalApp {
        constructor() {
            this.terminals = {};
            this._shellInfo = { mobile_shell: true, platform: 'android', contract_version: 5 };
        }
        ${terminalSource}
    }`)();
}

function keyboardAppClass() {
    return new Function(`return class TestKeyboardApp {
        constructor() {
            this.terminals = {};
            this._frozen = false;
            this._longPressSelecting = false;
            this.isMobile = true;
        }
        ${keyboardSource}
    }`)();
}

function compareBoundary(a, b) {
    return a.row === b.row ? a.col - b.col : a.row - b.row;
}

describe('terminal selection link menu behavior', () => {
    let app;
    let entry;
    let opened;
    let normalText;
    let foldedText;
    let linkRows;

    beforeEach(() => {
        vi.useFakeTimers();
        document.body.innerHTML = '';
        const templates = new DOMParser().parseFromString(bodySource, 'text/html');
        document.body.append(templates.getElementById('terminalSelectionIcons'));
        opened = [];
        normalText = 'plain selection';
        foldedText = normalText;
        linkRows = null;
        window.__omtLongPress = {
            selectionTextForRange: () => normalText,
            foldedSelectionTextForRange: () => foldedText,
            expandLinkRange,
            urlsOverlappingSelection,
            linkSelectionRowsForRange: () => linkRows ?? [{ text: foldedText }],
            compareCellBoundaries: compareBoundary,
            boundaryToClient: () => null,
            orderedCellRange: (start, end) => ({ start, end }),
            selectionLength: ({ startCol, startRow, endCol, endRow, cols }) =>
                (endRow - startRow) * cols + endCol - startCol,
        };
        window.__omtTerminalRuntime = {
            extractTerminalHttpUrls,
            extractTerminalHttpUrlsFromRows,
            terminalHttpUrlHost,
        };
        window.__omtShellBridge = {
            openExternalUrl: vi.fn((win, info, { url }) => { opened.push(url); }),
            writeClipboardText: vi.fn(async () => {}),
        };
        const App = terminalAppClass();
        app = new App();
        app.escHtml = value => String(value)
            .replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;');
        app._terminalT = (key, vars = {}) => {
            if (key === 'open_link_preview') return `Open link (${vars.preview})`;
            if (key === 'copy_link_preview') return `Copy link (${vars.preview})`;
            if (key === 'open_link_full') return `Open link: ${vars.url}`;
            if (key === 'open_links_count') return `Open links (${vars.count})`;
            return key;
        };
        app._terminalTHtml = app._terminalT;
        app._syncAllInputModes = vi.fn();
        app._updateSelectionHandles = vi.fn();
        app.showToast = vi.fn();
        app._logObserverDiagnostic = vi.fn();
        app._detachSession = vi.fn();
        app._removeFilesInstance = vi.fn();
        entry = {
            sessionId: 's1',
            _selectionRange: {
                start: { col: 0, row: 0 },
                end: { col: 5, row: 0 },
            },
            term: {
                cols: 80,
                buffer: { active: {} },
                hasSelection: vi.fn(() => true),
                clearSelection: vi.fn(),
                select: vi.fn(),
                focus: vi.fn(),
            },
            dispose: vi.fn(),
        };
        app.terminals.s1 = entry;
    });

    afterEach(() => {
        app?._hideTerminalSelectionOverlay();
        vi.useRealTimers();
        delete window.__omtLongPress;
        delete window.__omtTerminalRuntime;
        delete window.__omtShellBridge;
    });

    function showMenu() {
        if (!entry._selectionRange) {
            entry._selectionRange = {
                start: { col: 0, row: 0 },
                end: { col: 5, row: 0 },
            };
        }
        app._showTerminalSelectionOverlay(entry, { x: 20, y: 20 });
        return document.getElementById('terminalSelectionMenu');
    }

    it('checks a wrapped URL before treating its continuation as a filesystem path', () => {
        const urlIndex = terminalSource.indexOf('terminalRuntime.terminalHttpUrlAtCell');
        const pathIndex = terminalSource.indexOf('pathLinks.pathAtLineColumn', urlIndex);
        expect(urlIndex).toBeGreaterThan(0);
        expect(pathIndex).toBeGreaterThan(urlIndex);
        expect(terminalSource.slice(urlIndex, pathIndex + 80)).toContain('!touchedUrl');
    });

    it('omits the action when the folded selection contains no link', () => {
        expect(showMenu()).toBeTruthy();
        expect(document.getElementById('terminalSelectionOpenLink')).toBeNull();
    });

    it('shows four code points from each end and leaves short selections intact', () => {
        normalText = foldedText = '<前😀四  省略中的内容\n末😀尾字';
        expect(showMenu().querySelector('.term-sel-preview').textContent).toBe('<前😀四 … 末😀尾字');

        normalText = foldedText = '一二三😀四五六七';
        expect(showMenu().querySelector('.term-sel-preview').textContent).toBe(normalText);
    });

    it('opens one folded link directly and exposes its real host and full URL', () => {
        normalText = 'https://exa\n   mple.com/docs';
        foldedText = 'https://example.com/docs';
        showMenu();
        const action = document.getElementById('terminalSelectionOpenLink');
        expect(action.textContent).toBe('Open link (example.com/docs)');
        expect(action.title).toBe('https://example.com/docs');
        expect(action.getAttribute('aria-label')).toContain('https://example.com/docs');

        action.click();

        expect(opened).toEqual(['https://example.com/docs']);
        expect(window.__omtShellBridge.openExternalUrl).toHaveBeenCalledTimes(1);
        expect(document.getElementById('terminalSelectionMenu')).toBeNull();
    });

    it('shows the end of a long URL in both actions while keeping the full target', () => {
        const url = 'https://example.com:8443/download/builds/latest/版本及设备/device.apk?build=12345678';
        normalText = foldedText = url;
        const menu = showMenu();
        const open = menu.querySelector('#terminalSelectionOpenLink');
        const copy = menu.querySelector('#terminalSelectionCopyLink');
        const openIcon = open.querySelector(':scope > svg[aria-hidden="true"]');
        const copyIcon = copy.querySelector(':scope > svg[aria-hidden="true"]');
        expect(openIcon.innerHTML).not.toBe(copyIcon.innerHTML);
        expect([...menu.querySelectorAll('.ctx-item')].every(item => item.firstElementChild?.localName === 'svg')).toBe(true);
        expect(open.textContent).toBe('Open link (example.com:8443…ild=12345678)');
        expect(copy.textContent).toBe('Copy link (example.com:8443…ild=12345678)');
        expect(open.title).toBe(url);
        expect(copy.title).toBe(url);
        expect(menu.querySelector('#terminalSelectionCopy').hidden).toBe(true);
        expect(menu.querySelector('#terminalSelectionFoldCopy')).toBeNull();
        expect(copy.hidden).toBe(false);
        copy.click();
        expect(window.__omtShellBridge.writeClipboardText)
            .toHaveBeenCalledWith(window, expect.anything(), { text: url });
    });

    it('keeps plain copy for a multiline selection even when a link was detected', () => {
        normalText = 'http://example.com/\n  /1.apk';
        foldedText = 'http://example.com//1.apk';
        showMenu();
        const copy = document.getElementById('terminalSelectionCopyLink');
        expect(copy).not.toBeNull();
        expect(document.getElementById('terminalSelectionCopy').hidden).toBe(false);
        expect(document.getElementById('terminalSelectionFoldCopy')).toBeNull();

        copy.click();

        expect(window.__omtShellBridge.writeClipboardText).toHaveBeenCalledWith(
            window, expect.anything(), { text: expect.stringMatching(/^http:\/\/example\.com\/.*1\.apk/) },
        );
        expect(document.getElementById('terminalSelectionMenu')).toBeNull();
    });

    it('keeps text-copy actions when the selected text includes prose around a link', () => {
        normalText = foldedText = 'Read https://example.com/docs for details';
        const menu = showMenu();
        expect(menu.querySelector('#terminalSelectionCopy').hidden).toBe(false);
        expect(menu.querySelector('#terminalSelectionFoldCopy')).toBeNull();
        expect(menu.querySelector('#terminalSelectionCopyLink').hidden).toBe(false);
    });

    it('merges repeated and equivalent targets after unwrapping, keeping distinct queries', () => {
        const first = 'https://EXAMPLE.com:443/long/path?a=1';
        const second = 'https://example.com/long/path?a=2';
        normalText = 'https://EXAMPLE.com:443/long\n  /path?a=1\nhttps://example.com/long/path?a=1\n' + second;
        foldedText = first + '\nhttps://example.com/long/path?a=1\n' + second;
        linkRows = [{ text: first }, { text: first }, { text: 'https://example.com/long/path?a=1' }, { text: second }];
        const menu = showMenu();
        const open = menu.querySelector('#terminalSelectionOpenLink');
        expect(open.textContent).toBe('Open links (2)');
        open.click();
        const choices = Array.from(document.querySelectorAll('.terminal-link-choice'), choice => choice.textContent);
        expect(choices).toEqual([first, second]);
        app._hideTerminalSelectionLinkChooser();
        const copyTrigger = showMenu().querySelector('#terminalSelectionCopyLink');
        expect(copyTrigger.classList.contains('ctx-submenu-trigger')).toBe(true);
        copyTrigger.click();
        const sub = document.getElementById('terminalSelectionCopySubmenu');
        expect(sub).not.toBeNull();
        const individualItems = [...sub.querySelectorAll('[data-copy-item]')].map(el => el.textContent);
        expect(individualItems).toEqual([first, second]);
        sub.querySelector('[data-copy-all]').click();
        expect(window.__omtShellBridge.writeClipboardText)
            .toHaveBeenCalledWith(window, expect.anything(), { text: first + '\n' + second });
        expect(document.getElementById('terminalSelectionCopySubmenu')).toBeNull();

        // Picking a single item in the submenu copies only that link
        window.__omtShellBridge.writeClipboardText.mockClear();
        showMenu().querySelector('#terminalSelectionCopyLink').click();
        document.querySelectorAll('#terminalSelectionCopySubmenu [data-copy-item]')[1].click();
        expect(window.__omtShellBridge.writeClipboardText)
            .toHaveBeenCalledWith(window, expect.anything(), { text: second });
    });

    it('splits open link into Page Session and system browser when Page Sessions are supported', () => {
        const first = 'https://example.com/a';
        const second = 'https://example.com/b';
        app._shellInfo = { page_sessions: true };
        app.createPageSession = vi.fn(async () => ({ id: 'page_1' }));

        normalText = foldedText = first;
        const menu = showMenu();
        const pageBtn = menu.querySelector('#terminalSelectionOpenLinkInPage');
        const browserBtn = menu.querySelector('#terminalSelectionOpenLink');
        expect(pageBtn).not.toBeNull();
        expect(browserBtn).not.toBeNull();
        pageBtn.click();
        expect(app.createPageSession).toHaveBeenCalledWith({ url: first, open: true });
        expect(opened).toEqual([]);

        // Multiple links: Page Session button opens chooser targeting Page Session
        app.createPageSession.mockClear();
        normalText = foldedText = first + '\n' + second;
        linkRows = [{ text: first }, { text: second }];
        const multiMenu = showMenu();
        multiMenu.querySelector('#terminalSelectionOpenLinkInPage').click();
        const choices = [...document.querySelectorAll('.terminal-link-choice')];
        expect(choices.map(c => c.textContent)).toEqual([first, second]);
        choices[1].click();
        expect(app.createPageSession).toHaveBeenCalledWith({ url: second, open: true });
    });

    it('expands multi-path copy into a submenu with copy-all and per-path items in ACP menu', async () => {
        const p1 = '/tmp/alpha.txt';
        const p2 = '/tmp/beta.txt';
        app._shellInfo = { page_sessions: true };
        app.createPageSession = vi.fn(async () => ({ id: 'page_2' }));
        app._probeAcpFilePathExists = vi.fn(async () => true);
        app._previewAcpPath = (p) => p;
        app._parentDirOfAcpPath = () => '/tmp';
        app._extractAcpFilePathCandidates = () => [
            { path: p1, rawPath: p1, line: null, endLine: null },
            { path: p2, rawPath: p2, line: null, endLine: null },
        ];
        app._showAcpSelectionMenu(
            'acp-1',
            `see ${p1} and ${p2} https://example.com/x`,
            40,
            40,
            {
                desktop: true,
                fileCandidates: [
                    { path: p1, rawPath: p1, line: null, endLine: null, explicit: true },
                    { path: p2, rawPath: p2, line: null, endLine: null, explicit: true },
                ],
            },
        );
        await Promise.resolve();
        await Promise.resolve();

        const menu = document.getElementById('terminalSelectionMenu');
        expect(menu.querySelector('#terminalSelectionOpenLinkInPage')).not.toBeNull();
        expect(menu.querySelector('#terminalSelectionOpenLink')).not.toBeNull();
        const copyPath = menu.querySelector('#terminalSelectionCopyPath');
        expect(copyPath.classList.contains('ctx-submenu-trigger')).toBe(true);
        copyPath.click();

        const sub = document.getElementById('terminalSelectionCopySubmenu');
        expect(sub).not.toBeNull();
        expect([...sub.querySelectorAll('[data-copy-item]')].map(el => el.textContent)).toEqual([p1, p2]);
        sub.querySelectorAll('[data-copy-item]')[0].click();
        expect(window.__omtShellBridge.writeClipboardText)
            .toHaveBeenCalledWith(window, expect.anything(), { text: p1 });
    });

    it('uses the complete touched URL instead of also offering the selected fragment', () => {
        normalText = foldedText = 'https://exa';
        entry._longPressTouchedUrl = 'https://example.com/complete';
        entry._longPressTouchedRange = {
            start: { ...entry._selectionRange.start },
            end: { ...entry._selectionRange.end },
        };
        showMenu();
        // A duplicate touchend can rebuild the menu. The internal
        // hide({ clear:false }) must retain the authoritative touch candidate.
        showMenu();
        const action = document.getElementById('terminalSelectionOpenLink');
        expect(action.textContent).toBe('Open link (example.com/complete)');
        expect(action.title).toBe('https://example.com/complete');

        action.click();
        expect(opened).toEqual(['https://example.com/complete']);
    });

    it('clears the touched URL only after a successful, real range change', () => {
        entry._longPressTouchedUrl = 'https://example.com/complete';
        entry._longPressTouchedRange = {
            start: { ...entry._selectionRange.start },
            end: { ...entry._selectionRange.end },
        };
        expect(app._applyTerminalSelectionRange(
            entry,
            { col: 0, row: 0 },
            { col: 5, row: 0 },
            { updateHandles: false },
        )).toBe(true);
        expect(entry._longPressTouchedUrl).toBe('https://example.com/complete');

        expect(app._applyTerminalSelectionRange(
            entry,
            { col: 0, row: 0 },
            { col: 6, row: 0 },
            { updateHandles: false },
        )).toBe(true);
        expect(entry._longPressTouchedUrl).toBeNull();
        expect(entry._longPressTouchedRange).toBeNull();
    });

    it('prompts for multiple links and opens exactly the chosen full URL once', () => {
        normalText = foldedText = 'https://a.example/x https://b.example/y';
        showMenu();
        const action = document.getElementById('terminalSelectionOpenLink');
        expect(action.textContent).toBe('Open links (2)');
        action.click();

        const chooser = document.querySelector('[data-terminal-link-chooser]');
        expect(chooser).toBeTruthy();
        expect(chooser.getAttribute('role')).toBeNull();
        expect(chooser.querySelector('[role="dialog"]').getAttribute('aria-modal')).toBe('true');
        const choices = [...chooser.querySelectorAll('.terminal-link-choice')];
        expect(choices.map(button => button.textContent)).toEqual([
            'https://a.example/x',
            'https://b.example/y',
        ]);
        expect(document.activeElement).toBe(choices[0]);

        choices[0].focus();
        document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Tab', shiftKey: true, bubbles: true }));
        expect(document.activeElement).toBe(
            [...chooser.querySelectorAll('button')].find(button => button.textContent === 'cancel')
        );
        document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Tab', bubbles: true }));
        expect(document.activeElement).toBe(choices[0]);

        choices[1].click();
        choices[1].click();
        expect(opened).toEqual(['https://b.example/y']);
        expect(document.querySelector('[data-terminal-link-chooser]')).toBeNull();
        expect(entry.term.focus).toHaveBeenCalled();
    });

    it('does not steal focus from a focused terminal textarea when opening the chooser', () => {
        // Moving DOM focus onto a choice button blurs the terminal textarea;
        // an open IME would close, the refit resizes the term area, and the
        // freshly built chooser used to be deleted ms later by geometry
        // sweeps. With the terminal focused, keyboard navigation works
        // through the keydown trap instead of pre-placed button focus.
        const el = document.createElement('div');
        const ta = document.createElement('textarea');
        el.appendChild(ta);
        document.body.appendChild(el);
        entry.el = el;
        ta.focus();
        normalText = foldedText = 'https://a.example/x https://b.example/y';
        showMenu().querySelector('#terminalSelectionOpenLink').click();

        const chooser = document.querySelector('[data-terminal-link-chooser]');
        expect(chooser).toBeTruthy();
        expect(document.activeElement).toBe(ta);
    });

    it('keeps a standalone chooser across terminal resize and selection-change sweeps', () => {
        // Root cause of "打开链接 vanishes instantly" on omtn-android:
        // _handleTerminalResize/_handleTerminalSelectionChange probed for the
        // chooser itself and hid the whole overlay whenever opening the
        // chooser blurred the textarea and closed the IME. A standalone
        // chooser must survive both sweeps (only menu/handles are
        // geometry-coupled); it still goes away through its own UI.
        const openStandaloneChooser = () => {
            normalText = foldedText = 'https://a.example/x https://b.example/y';
            showMenu().querySelector('#terminalSelectionOpenLink').click();
            return document.querySelector('[data-terminal-link-chooser]');
        };

        let chooser = openStandaloneChooser();
        entry.term.getSelection = vi.fn(() => '');
        app._longPressSelecting = false;
        const clearsAtOpen = entry.term.clearSelection.mock.calls.length;
        app._handleTerminalResize(entry);
        app._handleTerminalSelectionChange(entry);
        expect(document.querySelector('[data-terminal-link-chooser]')).toBe(chooser);
        // No sweep may clear the selection behind the user's back here.
        expect(entry.term.clearSelection.mock.calls.length).toBe(clearsAtOpen);

        [...chooser.querySelectorAll('button')]
            .find(button => button.textContent === 'cancel').click();
        expect(document.querySelector('[data-terminal-link-chooser]')).toBeNull();

        // The menu/handles path stays geometry-coupled: a live menu is still
        // swept on terminal resize.
        normalText = foldedText = 'plain selection';
        const menu = showMenu();
        expect(menu).toBeTruthy();
        app._longPressSelecting = false;
        app._handleTerminalResize(entry);
        expect(document.getElementById('terminalSelectionMenu')).toBeNull();
        expect(entry.term.clearSelection).toHaveBeenCalled();
    });

    it('does not merge complete links on adjacent hard lines', () => {
        normalText = 'https://a.example\nhttps://b.example';
        foldedText = 'https://a.examplehttps://b.example';
        linkRows = [
            { text: 'https://a.example', isWrapped: false, indented: false },
            { text: 'https://b.example', isWrapped: false, indented: false },
        ];
        const action = showMenu().querySelector('#terminalSelectionOpenLink');
        expect(action.textContent).toBe('Open links (2)');
    });

    it('offers and opens the complete URL for a selection cut mid-link', () => {
        // The user selected only "mple.com/pa" of a wrapped
        // https://example.com/path; the context window completes the link.
        normalText = foldedText = 'mple.com/pa';
        linkRows = [{ text: 'see https://example.com/path more text', isWrapped: false }];
        showMenu();
        const action = document.getElementById('terminalSelectionOpenLink');
        expect(action.textContent).toBe('Open link (example.com/path)');
        expect(action.title).toBe('https://example.com/path');

        action.click();

        expect(opened).toEqual(['https://example.com/path']);
    });

    it('does not offer a complete URL that merely sits next to the selection', () => {
        normalText = foldedText = 'hello world';
        linkRows = [{ text: 'see https://unrelated.example/x and hello world', isWrapped: false }];
        showMenu();
        expect(document.getElementById('terminalSelectionOpenLink')).toBeNull();
    });

    it('cancel, backdrop, and Escape close the chooser without opening anything', () => {
        normalText = foldedText = 'https://a.example https://b.example';
        const openChooser = () => {
            showMenu().querySelector('#terminalSelectionOpenLink').click();
            return document.querySelector('[data-terminal-link-chooser]');
        };

        let chooser = openChooser();
        [...chooser.querySelectorAll('button')].find(button => button.textContent === 'cancel').click();
        expect(opened).toEqual([]);

        chooser = openChooser();
        chooser.dispatchEvent(new MouseEvent('click', { bubbles: true }));
        expect(opened).toEqual([]);

        chooser = openChooser();
        document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
        expect(opened).toEqual([]);
        expect(document.querySelector('[data-terminal-link-chooser]')).toBeNull();
    });

    it('removes a chooser owned by a session when that terminal is destroyed', () => {
        normalText = foldedText = 'https://a.example https://b.example';
        showMenu().querySelector('#terminalSelectionOpenLink').click();
        expect(document.querySelector('[data-terminal-link-chooser]')?.dataset.session).toBe('s1');

        app._destroyTerminal('s1');

        expect(document.querySelector('[data-terminal-link-chooser]')).toBeNull();
        expect(app._terminalSelectionLinkChooserKeydown).toBeNull();
        expect(entry.dispose).toHaveBeenCalledTimes(1);
        expect(app.terminals.s1).toBeUndefined();
    });

    it('offers Send to device below Copy for selected text and Send link to device for single/multiple links when peer transfer is available', () => {
        app._canSendTextToPeer = () => true;
        app.showSendTextToPeerDialog = vi.fn();

        // Plain selected text: Send to device sits right after Copy.
        normalText = foldedText = 'hello peer world';
        let menu = showMenu();
        const copyEl = menu.querySelector('#terminalSelectionCopy');
        const sendEl = menu.querySelector('#terminalSelectionSendToPeer');
        expect(sendEl).toBeTruthy();
        expect(copyEl.nextElementSibling).toBe(sendEl);
        sendEl.click();
        expect(app.showSendTextToPeerDialog).toHaveBeenCalledWith('hello peer world');

        // Single bare URL: Copy is hidden, Send link to device sends the URL.
        app.showSendTextToPeerDialog.mockClear();
        normalText = foldedText = 'https://example.test/doc';
        menu = showMenu();
        expect(menu.querySelector('#terminalSelectionSendToPeer')).toBeNull();
        const sendLinkEl = menu.querySelector('#terminalSelectionSendLinkToPeer');
        expect(sendLinkEl).toBeTruthy();
        sendLinkEl.click();
        expect(app.showSendTextToPeerDialog).toHaveBeenCalledWith('https://example.test/doc');

        // Multiple links: Send links to device opens submenu with Send all + individual links.
        app.showSendTextToPeerDialog.mockClear();
        normalText = foldedText = 'see https://a.example/1 and https://b.example/2';
        menu = showMenu();
        expect(menu.querySelector('#terminalSelectionSendToPeer')).toBeTruthy();
        const multiSendLink = menu.querySelector('#terminalSelectionSendLinkToPeer');
        expect(multiSendLink).toBeTruthy();
        multiSendLink.click();
        const sub = document.getElementById('terminalSelectionCopySubmenu');
        expect(sub).toBeTruthy();
        const items = [...sub.querySelectorAll('[data-copy-item]')];
        expect(items.map(b => b.title)).toEqual(['https://a.example/1', 'https://b.example/2']);
        items[1].click();
        expect(app.showSendTextToPeerDialog).toHaveBeenCalledWith('https://b.example/2');
    });
});

describe('terminal link chooser suppresses the soft keyboard', () => {
    it('reports selection-scoped input suppression while the chooser is visible', () => {
        document.body.innerHTML = '<div data-terminal-link-chooser="1"></div>';
        const App = keyboardAppClass();
        const app = new App();
        // Reason, not boolean: 'selection' suppression must never collapse an
        // already-open native IME (see soft_keyboard.js _syncInputMode).
        expect(app._kbHost().inputSuppressed()).toBe('selection');
        expect(app._kbHost().inputSuppressed()).toBeTruthy();
    });

    it('reports freeze separately from selection suppression', () => {
        document.body.innerHTML = '';
        const App = keyboardAppClass();
        const app = new App();
        expect(app._kbHost().inputSuppressed()).toBe(false);
        app._frozen = true;
        expect(app._kbHost().inputSuppressed()).toBe('freeze');
    });
});
