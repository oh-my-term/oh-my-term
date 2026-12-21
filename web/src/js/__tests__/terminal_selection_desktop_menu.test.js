// @vitest-environment jsdom
// Desktop (mouse) selection menu: right-click over a live selection opens the
// shared selection overlay (copy / folded copy / open link / cancel) without
// the touch handles; mac Cmd+C copies the live selection. Mirrors the
// behavior-test pattern of terminal_selection_links.test.js.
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
const MAC_UA = 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 Safari/605.1.15';

function stubUserAgent(ua) {
    Object.defineProperty(window.navigator, 'userAgent', {
        get: () => ua,
        configurable: true,
    });
}

describe('terminal desktop selection menu', () => {
    let app;
    let entry;
    let el;
    let opened;
    let copied;
    let normalText;
    let foldedText;
    let linkRows;
    let selectionPosition;

    beforeEach(() => {
        vi.useFakeTimers();
        document.body.innerHTML = '';
        document.getSelection()?.removeAllRanges();
        stubUserAgent(DESKTOP_UA);
        opened = [];
        copied = [];
        normalText = 'plain selection';
        foldedText = normalText;
        linkRows = null;
        selectionPosition = { start: { x: 2, y: 4 }, end: { x: 9, y: 6 } };
        window.__omtTerminalBrowser = {
            isAndroidChromeUserAgent: vi.fn(() => false),
        };
        window.__omtLongPress = {
            selectionTextForRange: () => normalText,
            foldedSelectionTextForRange: () => foldedText,
            linkSelectionRowsForRange: () => linkRows ?? [{ text: foldedText }],
            boundaryToClient: () => null,
            touchToSelectionPoint: (_term, x, y) => ({
                hitCol: Math.max(0, Math.floor(x / 10)),
                boundaryCol: Math.max(0, Math.floor(x / 10)),
                row: Math.max(0, Math.floor(y / 20)),
            }),
            orderedCellRange: (a, b) => {
                const aOffset = a.row * 80 + a.col;
                const bOffset = b.row * 80 + b.col;
                return aOffset <= bOffset ? { start: a, end: b } : { start: b, end: a };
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
            openExternalUrl: vi.fn((win, info, { url }) => { opened.push(url); }),
            writeClipboardText: vi.fn(async (win, info, { text }) => { copied.push(text); }),
        };
        window.__omtPasteSafety = {
            handleTerminalCopy: vi.fn(async (text, deps) => { await deps.clipboard.writeText(text); }),
        };
        const App = terminalAppClass();
        app = new App();
        app.escHtml = value => String(value)
            .replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;');
        app._terminalT = (key, vars = {}) => {
            if (key === 'open_link_preview') return `Open link (${vars.preview})`;
            if (key === 'open_link_full') return `Open link: ${vars.url}`;
            if (key === 'open_links_count') return `Open links (${vars.count})`;
            return key;
        };
        app._terminalTHtml = app._terminalT;
        app.t = key => key;
        app._syncAllInputModes = vi.fn();
        app._updateSelectionHandles = vi.fn();
        app.showToast = vi.fn();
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
                getSelection: vi.fn(() => normalText),
                getSelectionPosition: vi.fn(() => selectionPosition),
                clearSelection: vi.fn(),
                select: vi.fn(),
                focus: vi.fn(),
            },
            dispose: vi.fn(),
        };
        app.terminals.s1 = entry;
    });

    afterEach(() => {
        entry?._disposeDesktopSelectionMenu?.();
        app?._hideTerminalSelectionOverlay({ clear: false });
        document.getSelection()?.removeAllRanges();
        vi.useRealTimers();
        delete window.__omtLongPress;
        delete window.__omtTerminalRuntime;
        delete window.__omtShellBridge;
        delete window.__omtPasteSafety;
        delete window.__omtTerminalBrowser;
        delete window.__omtTerminalPathLinks;
    });

    function rightClick(x = 100, y = 150) {
        // Real browsers fire mousedown(button 2) before contextmenu — the
        // selection snapshot is taken there.
        el.dispatchEvent(new MouseEvent('mousedown', {
            button: 2,
            bubbles: true,
            cancelable: true,
            clientX: x,
            clientY: y,
        }));
        const e = new MouseEvent('contextmenu', { bubbles: true, cancelable: true, clientX: x, clientY: y });
        el.dispatchEvent(e);
        return e;
    }

    function openDesktopMenu(x, y) {
        app._initDesktopSelectionMenu(entry);
        const e = rightClick(x, y);
        expect(e.defaultPrevented).toBe(true);
        const menu = document.getElementById('terminalSelectionMenu');
        expect(menu).toBeTruthy();
        return menu;
    }

    it('wires both init calls before the composition-cleanup early return', () => {
        const initIdx = terminalSource.indexOf('this._initLongPressSelection(entry);');
        const desktopIdx = terminalSource.indexOf('this._initDesktopSelectionMenu(entry);');
        const macIdx = terminalSource.indexOf('this._initSelectionCopyKeys(entry);');
        const earlyReturnIdx = terminalSource.indexOf('if (!needsCompositionCleanup) return;');
        // Scope the textarea lookup to the wiring function: the gesture
        // definition body also contains an el.querySelector('textarea') (the
        // iOS tap-to-focus native-keyboard branch) and must not shadow the
        // ordering this invariant pins.
        const textareaIdx = terminalSource.indexOf("el.querySelector('textarea')", desktopIdx);
        expect(desktopIdx).toBeGreaterThan(initIdx);
        expect(macIdx).toBeGreaterThan(desktopIdx);
        expect(desktopIdx).toBeLessThan(textareaIdx);
        expect(macIdx).toBeLessThan(textareaIdx);
        expect(desktopIdx).toBeLessThan(earlyReturnIdx);
    });

    it('source keeps the Android path desktop-free', () => {
        expect(terminalSource).toMatch(/\n    _showTerminalSelectionOverlay\(entry, \{[^}]*desktop = false/);
        // No handles / no desktop closers when desktop is false.
        expect(terminalSource).toContain('if (!desktop) this._updateSelectionHandles(entry);');
        expect(terminalSource).toContain("document.addEventListener('contextmenu', closer, true);");
        // Popup-ESC router migration (2026-10-19): the desktop branch registers
        // with the shared router instead of a private capture listener.
        expect(terminalSource).toContain('this._terminalSelectionMenuKeydown = this._registerPopupEscape(menu, () => dismiss());');
    });

    it('right-click with a selection opens the menu at the pointer without handles', () => {
        const menu = openDesktopMenu(120, 200);
        // Selection range mapped from getSelectionPosition for row-aware helpers.
        expect(entry._selectionRange).toEqual({
            start: { col: 2, row: 4 },
            end: { col: 9, row: 6 },
        });
        expect(app._updateSelectionHandles).not.toHaveBeenCalled();
        expect(document.querySelector('.term-sel-handle')).toBeNull();
        expect(menu.style.left).toBe('120px');
        expect(menu.style.top).toBe('200px');
        expect(menu.querySelector('#terminalSelectionCopy')).toBeTruthy();
        expect(menu.querySelector('#terminalSelectionFoldCopy')).toBeNull();
        expect(menu.querySelector('#terminalSelectionCancel')).toBeTruthy();
    });

    it('turns a narrow desktop-shell drag into an xterm selection while TUI mouse tracking is active', () => {
        app._shellInfo = { desktop_shell: true, platform: 'windows' };
        // Responsive layout classifies a <=640px window as mobile, but the
        // native capability remains authoritative: this is still omtn-win.
        app.isMobile = true;
        entry.term.modes.mouseTrackingMode = 'any';
        let selected = false;
        entry.term.hasSelection.mockImplementation(() => selected);
        entry.term.getSelection.mockImplementation(() => selected ? 'dragged selection' : '');
        entry.term.getSelectionPosition.mockImplementation(() => selected ? selectionPosition : null);
        entry.term.select.mockImplementation(() => { selected = true; });
        const screen = document.createElement('canvas');
        el.appendChild(screen);
        const tuiMouseDown = vi.fn();
        const tuiMouseMove = vi.fn();
        screen.addEventListener('mousedown', tuiMouseDown);
        window.addEventListener('mousemove', tuiMouseMove);
        app._initDesktopSelectionMenu(entry);

        screen.dispatchEvent(new MouseEvent('mousedown', {
            button: 0, buttons: 1, bubbles: true, cancelable: true,
            clientX: 20, clientY: 40,
        }));
        window.dispatchEvent(new MouseEvent('mousemove', {
            button: 0, buttons: 1, bubbles: true, cancelable: true,
            clientX: 21, clientY: 41,
        }));
        window.dispatchEvent(new MouseEvent('mousemove', {
            button: 0, buttons: 1, bubbles: true, cancelable: true,
            clientX: 70, clientY: 80,
        }));
        screen.dispatchEvent(new MouseEvent('mouseup', {
            button: 0, buttons: 0, bubbles: true, cancelable: true,
            clientX: 70, clientY: 80,
        }));

        expect(entry.term.select).toHaveBeenCalled();
        expect(entry._selectionRange).toEqual({
            start: { col: 2, row: 2 },
            end: { col: 7, row: 4 },
        });
        expect(tuiMouseDown).not.toHaveBeenCalled();
        expect(tuiMouseMove).not.toHaveBeenCalled();

        const context = rightClick(70, 80);
        expect(context.defaultPrevented).toBe(true);
        expect(document.getElementById('terminalSelectionMenu')).toBeTruthy();
    });

    it('keeps post-release mouse movement out of a mouse-tracking TUI only while the local selection is live', () => {
        app._shellInfo = { desktop_shell: true, platform: 'macos' };
        entry.term.modes.mouseTrackingMode = 'any';
        let selected = false;
        entry.term.hasSelection.mockImplementation(() => selected);
        entry.term.getSelection.mockImplementation(() => selected ? 'mac selection survives hover' : '');
        entry.term.getSelectionPosition.mockImplementation(() => selected ? selectionPosition : null);
        entry.term.select.mockImplementation(() => { selected = true; });
        entry.term.clearSelection.mockImplementation(() => { selected = false; });
        const screen = document.createElement('canvas');
        el.appendChild(screen);
        const tuiHover = vi.fn(() => {
            // Claude's ?1003 mouse tracking receives the move, redraws the
            // alternate buffer, and xterm invalidates its local selection.
            selected = false;
            app._handleTerminalSelectionChange(entry);
        });
        screen.addEventListener('mousemove', tuiHover);
        app._initDesktopSelectionMenu(entry);

        screen.dispatchEvent(new MouseEvent('mousedown', {
            button: 0, buttons: 1, bubbles: true, cancelable: true,
            clientX: 20, clientY: 40,
        }));
        screen.dispatchEvent(new MouseEvent('mousemove', {
            button: 0, buttons: 1, bubbles: true, cancelable: true,
            clientX: 70, clientY: 80,
        }));
        screen.dispatchEvent(new MouseEvent('mouseup', {
            button: 0, buttons: 0, bubbles: true, cancelable: true,
            clientX: 70, clientY: 80,
        }));
        expect(selected).toBe(true);

        screen.dispatchEvent(new MouseEvent('mousemove', {
            button: 0, buttons: 0, bubbles: true, cancelable: true,
            clientX: 74, clientY: 82,
        }));

        expect(tuiHover).not.toHaveBeenCalled();
        expect(selected).toBe(true);
        expect(entry._selectionRange).toEqual({
            start: { col: 2, row: 2 },
            end: { col: 7, row: 4 },
        });

        const context = rightClick(74, 82);
        expect(context.defaultPrevented).toBe(true);
        expect(document.getElementById('terminalSelectionMenu')).toBeTruthy();
        expect(selected).toBe(true);

        document.getElementById('terminalSelectionCancel').click();
        screen.dispatchEvent(new MouseEvent('mousemove', {
            button: 0, buttons: 0, bubbles: true, cancelable: true,
            clientX: 76, clientY: 84,
        }));

        expect(selected).toBe(false);
        expect(entry._selectionRange).toBeNull();
        expect(tuiHover).toHaveBeenCalledTimes(1);
    });

    it('replays a click-sized desktop-shell press and deferred release to a mouse-tracking TUI', () => {
        app._shellInfo = { desktop_shell: true, platform: 'macos' };
        entry.term.modes.mouseTrackingMode = 'any';
        entry.term.hasSelection.mockReturnValue(false);
        const screen = document.createElement('canvas');
        el.appendChild(screen);
        const tuiMouseDown = vi.fn();
        const tuiMouseUp = vi.fn();
        screen.addEventListener('mousedown', tuiMouseDown);
        document.addEventListener('mouseup', tuiMouseUp);
        app._initDesktopSelectionMenu(entry);

        screen.dispatchEvent(new MouseEvent('mousedown', {
            button: 0, buttons: 1, bubbles: true, cancelable: true,
            clientX: 20, clientY: 40,
        }));
        screen.dispatchEvent(new MouseEvent('mouseup', {
            button: 0, buttons: 0, bubbles: true, cancelable: true,
            clientX: 21, clientY: 41,
        }));

        expect(entry.term.select).not.toHaveBeenCalled();
        expect(tuiMouseDown).toHaveBeenCalledTimes(1);
        expect(tuiMouseUp).not.toHaveBeenCalled();
        vi.advanceTimersByTime(0);
        expect(tuiMouseUp).toHaveBeenCalledTimes(1);
    });

    it('lets a mac cmd+click reach xterm instead of arbitrating it into a drag', () => {
        app._shellInfo = { desktop_shell: true, platform: 'macos' };
        entry.term.modes.mouseTrackingMode = 'any';
        entry.term.hasSelection.mockReturnValue(false);
        const screen = document.createElement('canvas');
        el.appendChild(screen);
        const tuiMouseDown = vi.fn();
        const tuiMouseUp = vi.fn();
        screen.addEventListener('mousedown', tuiMouseDown);
        screen.addEventListener('mouseup', tuiMouseUp);
        app._initDesktopSelectionMenu(entry);

        screen.dispatchEvent(new MouseEvent('mousedown', {
            button: 0, buttons: 1, bubbles: true, cancelable: true, metaKey: true,
            clientX: 20, clientY: 40,
        }));
        screen.dispatchEvent(new MouseEvent('mouseup', {
            button: 0, buttons: 0, bubbles: true, cancelable: true, metaKey: true,
            clientX: 20, clientY: 40,
        }));

        // xterm saw the real press/release, so Linkifier can pair them and
        // fire the WebLinksAddon activate callback; no replay, no selection.
        expect(tuiMouseDown).toHaveBeenCalledTimes(1);
        expect(tuiMouseUp).toHaveBeenCalledTimes(1);
        expect(entry.term.select).not.toHaveBeenCalled();
    });

    it('lets a ctrl+click reach xterm the same way', () => {
        app._shellInfo = { desktop_shell: true, platform: 'windows' };
        entry.term.modes.mouseTrackingMode = 'any';
        entry.term.hasSelection.mockReturnValue(false);
        const screen = document.createElement('canvas');
        el.appendChild(screen);
        const tuiMouseDown = vi.fn();
        const tuiMouseUp = vi.fn();
        screen.addEventListener('mousedown', tuiMouseDown);
        screen.addEventListener('mouseup', tuiMouseUp);
        app._initDesktopSelectionMenu(entry);

        screen.dispatchEvent(new MouseEvent('mousedown', {
            button: 0, buttons: 1, bubbles: true, cancelable: true, ctrlKey: true,
            clientX: 20, clientY: 40,
        }));
        screen.dispatchEvent(new MouseEvent('mouseup', {
            button: 0, buttons: 0, bubbles: true, cancelable: true, ctrlKey: true,
            clientX: 20, clientY: 40,
        }));

        expect(tuiMouseDown).toHaveBeenCalledTimes(1);
        expect(tuiMouseUp).toHaveBeenCalledTimes(1);
        expect(entry.term.select).not.toHaveBeenCalled();
    });

    it('lets a modifier hover move refresh xterm links while a selection is live', () => {
        app._shellInfo = { desktop_shell: true, platform: 'macos' };
        entry.term.modes.mouseTrackingMode = 'any';
        entry.term.hasSelection.mockReturnValue(true);
        const screen = document.createElement('canvas');
        el.appendChild(screen);
        const tuiHover = vi.fn();
        screen.addEventListener('mousemove', tuiHover);
        app._initDesktopSelectionMenu(entry);

        // A held modifier marks the move as a pending link click: xterm's
        // Linkifier must see it, or the hovered link goes stale and the
        // click's _linkAtPosition check fails.
        screen.dispatchEvent(new MouseEvent('mousemove', {
            button: 0, buttons: 0, bubbles: true, cancelable: true, metaKey: true,
            clientX: 74, clientY: 82,
        }));
        expect(tuiHover).toHaveBeenCalledTimes(1);

        // Unmodified hover stays local to protect the selection.
        screen.dispatchEvent(new MouseEvent('mousemove', {
            button: 0, buttons: 0, bubbles: true, cancelable: true,
            clientX: 76, clientY: 84,
        }));
        expect(tuiHover).toHaveBeenCalledTimes(1);
    });

    it('suppresses the contextmenu synthesized by a mac ctrl+click', () => {
        app._shellInfo = { desktop_shell: true, platform: 'macos' };
        entry.term.modes.mouseTrackingMode = 'any';
        entry.term.hasSelection.mockReturnValue(false);
        app._initDesktopSelectionMenu(entry);

        const e = new MouseEvent('contextmenu', {
            button: 2, bubbles: true, cancelable: true, ctrlKey: true,
            clientX: 60, clientY: 90,
        });
        el.dispatchEvent(e);

        expect(e.defaultPrevented).toBe(true);
        expect(document.getElementById('terminalSelectionMenu')).toBeNull();
    });

    it('owns a selected right-click on mousedown before WKWebView can focus xterm textarea', () => {
        app._initDesktopSelectionMenu(entry);
        const down = new MouseEvent('mousedown', {
            button: 2,
            bubbles: true,
            cancelable: true,
            clientX: 70,
            clientY: 90,
        });
        el.dispatchEvent(down);

        expect(down.defaultPrevented).toBe(true);
        const menu = document.getElementById('terminalSelectionMenu');
        expect(menu).toBeTruthy();
        expect(menu.style.left).toBe('70px');
        expect(menu.style.top).toBe('90px');

        // Even if the menu's outside-contextmenu closer registers before
        // WebKit emits the matching event, the armed window suppressor keeps
        // the fresh menu open and cancels the native menu.
        vi.advanceTimersByTime(0);
        const context = new MouseEvent('contextmenu', {
            button: 2,
            bubbles: true,
            cancelable: true,
            clientX: 70,
            clientY: 90,
        });
        document.body.dispatchEvent(context);
        expect(context.defaultPrevented).toBe(true);
        expect(document.getElementById('terminalSelectionMenu')).toBe(menu);
    });

    it('suppresses the native menu before document capture can observe contextmenu', () => {
        app._initDesktopSelectionMenu(entry);
        const documentCapture = vi.fn();
        document.addEventListener('contextmenu', documentCapture, true);
        try {
            el.dispatchEvent(new MouseEvent('mousedown', {
                button: 2,
                bubbles: true,
                cancelable: true,
            }));
            const context = new MouseEvent('contextmenu', {
                button: 2,
                bubbles: true,
                cancelable: true,
            });
            document.body.dispatchEvent(context);

            expect(context.defaultPrevented).toBe(true);
            expect(documentCapture).not.toHaveBeenCalled();
            expect(entry._desktopLastContextMenuPrevented).toBe(true);
        } finally {
            document.removeEventListener('contextmenu', documentCapture, true);
        }
    });

    it('owns a WKWebView DOM-row selection even when xterm reports no selection', async () => {
        const row = document.createElement('span');
        row.textContent = 'native DOM selection inside terminal';
        el.appendChild(row);
        const range = document.createRange();
        range.setStart(row.firstChild, 0);
        range.setEnd(row.firstChild, 20);
        document.getSelection().addRange(range);
        entry.term.hasSelection.mockReturnValue(false);
        app._initDesktopSelectionMenu(entry);

        const down = new MouseEvent('mousedown', {
            button: 2,
            bubbles: true,
            cancelable: true,
            clientX: 44,
            clientY: 55,
        });
        row.dispatchEvent(down);

        expect(down.defaultPrevented).toBe(true);
        expect(entry._rightClickSelection).toEqual({
            text: 'native DOM selection',
            range: null,
            nativeDom: true,
        });
        expect(entry.term.select).not.toHaveBeenCalled();
        const menu = document.getElementById('terminalSelectionMenu');
        expect(menu).toBeTruthy();
        expect(entry._pendingSelectionText).toBe('native DOM selection');

        const context = new MouseEvent('contextmenu', {
            button: 2,
            bubbles: true,
            cancelable: true,
        });
        row.dispatchEvent(context);
        expect(context.defaultPrevented).toBe(true);
        expect(entry.term.select).not.toHaveBeenCalled();
        menu.querySelector('#terminalSelectionCopy').click();
        await vi.advanceTimersByTimeAsync(0);
        expect(copied).toEqual(['native DOM selection']);
        expect(document.getSelection().rangeCount).toBe(0);
    });

    it('does not claim a DOM selection outside this terminal', () => {
        const outside = document.createElement('span');
        outside.textContent = 'selection belongs elsewhere';
        document.body.appendChild(outside);
        const range = document.createRange();
        range.selectNodeContents(outside);
        document.getSelection().addRange(range);
        entry.term.hasSelection.mockReturnValue(false);
        app._initDesktopSelectionMenu(entry);

        const down = new MouseEvent('mousedown', { button: 2, bubbles: true, cancelable: true });
        el.dispatchEvent(down);
        const context = new MouseEvent('contextmenu', { button: 2, bubbles: true, cancelable: true });
        el.dispatchEvent(context);
        expect(down.defaultPrevented).toBe(false);
        expect(context.defaultPrevented).toBe(false);
        expect(document.getElementById('terminalSelectionMenu')).toBeNull();
    });

    it('keeps a selected right-click out of fullscreen TUI mouse tracking', () => {
        const xterm = document.createElement('div');
        el.appendChild(xterm);
        const tuiMouseDown = vi.fn();
        const tuiContextMenu = vi.fn();
        xterm.addEventListener('mousedown', tuiMouseDown);
        xterm.addEventListener('contextmenu', tuiContextMenu);
        app._initDesktopSelectionMenu(entry);

        const down = new MouseEvent('mousedown', {
            button: 2,
            bubbles: true,
            cancelable: true,
        });
        xterm.dispatchEvent(down);
        const e = new MouseEvent('contextmenu', {
            bubbles: true,
            cancelable: true,
            clientX: 120,
            clientY: 200,
        });
        xterm.dispatchEvent(e);

        expect(tuiMouseDown).not.toHaveBeenCalled();
        expect(tuiContextMenu).not.toHaveBeenCalled();
        expect(down.defaultPrevented).toBe(true);
        expect(e.defaultPrevented).toBe(true);
        expect(document.getElementById('terminalSelectionMenu')).toBeTruthy();
    });

    it('right-click without a selection keeps the native menu', () => {
        const xterm = document.createElement('div');
        el.appendChild(xterm);
        const tuiMouseDown = vi.fn();
        const tuiContextMenu = vi.fn();
        xterm.addEventListener('mousedown', tuiMouseDown);
        xterm.addEventListener('contextmenu', tuiContextMenu);
        app._initDesktopSelectionMenu(entry);
        entry.term.hasSelection.mockReturnValue(false);
        xterm.dispatchEvent(new MouseEvent('mousedown', { button: 2, bubbles: true }));
        const e = new MouseEvent('contextmenu', { bubbles: true, cancelable: true });
        xterm.dispatchEvent(e);
        expect(tuiMouseDown).toHaveBeenCalledTimes(1);
        expect(tuiContextMenu).toHaveBeenCalledTimes(1);
        expect(e.defaultPrevented).toBe(false);
        expect(document.getElementById('terminalSelectionMenu')).toBeNull();
    });

    it('contextmenu without a preceding mousedown still opens the menu (WKWebView)', () => {
        // omtn-mac's WKWebView can deliver a right-click as contextmenu with
        // no mousedown at all — the snapshot listener never fires and the
        // custom menu silently lost to the native one while the selection
        // was still alive. The live-selection fallback must rescue it.
        app._initDesktopSelectionMenu(entry);
        const e = new MouseEvent('contextmenu', { bubbles: true, cancelable: true, clientX: 40, clientY: 80 });
        el.dispatchEvent(e);
        expect(e.defaultPrevented).toBe(true);
        expect(document.getElementById('terminalSelectionMenu')).toBeTruthy();
        expect(entry._selectionRange).toEqual({
            start: { col: 2, row: 4 },
            end: { col: 9, row: 6 },
        });
    });

    it('stays off for android shell, mobile browser, and android-chrome UA', () => {
        // Dynamic android-shell flip must suppress the handler even though it
        // was armed while shell info was absent.
        app._initDesktopSelectionMenu(entry);
        app._shellInfo = { mobile_shell: true, platform: 'android' };
        expect(rightClick().defaultPrevented).toBe(false);
        app._shellInfo = null;
        app.isMobile = true;
        expect(rightClick().defaultPrevented).toBe(false);
        app.isMobile = false;
        expect(document.getElementById('terminalSelectionMenu')).toBeNull();

        // androidChrome is snapshotted at init (UA never changes mid-session),
        // so arm a fresh entry with the UA stub already in place.
        window.__omtTerminalBrowser.isAndroidChromeUserAgent.mockReturnValue(true);
        entry._disposeDesktopSelectionMenu();
        el = document.createElement('div');
        document.body.appendChild(el);
        entry.el = el;
        app._initDesktopSelectionMenu(entry);
        expect(rightClick().defaultPrevented).toBe(false);
        expect(document.getElementById('terminalSelectionMenu')).toBeNull();
    });

    it('outside click cancels the selection without swallowing the clicked button', () => {
        openDesktopMenu();
        const button = document.createElement('button');
        button.onclick = vi.fn();
        document.body.appendChild(button);
        button.click();
        expect(document.getElementById('terminalSelectionMenu')).toBeNull();
        expect(entry.term.clearSelection).toHaveBeenCalledOnce();
        expect(entry._selectionRange).toBeNull();
        expect(entry._pendingSelectionText).toBeNull();
        expect(entry.selectionFrozen).toBe(false);
        expect(button.onclick).toHaveBeenCalledOnce();
    });

    it('Escape closes the menu without clearing the selection', () => {
        openDesktopMenu();
        vi.advanceTimersByTime(0);
        const e = new KeyboardEvent('keydown', { key: 'Escape', cancelable: true, bubbles: true });
        const stop = vi.spyOn(e, 'stopPropagation');
        el.dispatchEvent(e);
        expect(e.defaultPrevented).toBe(true);
        expect(stop).toHaveBeenCalled();
        expect(document.getElementById('terminalSelectionMenu')).toBeNull();
        expect(entry.term.clearSelection).not.toHaveBeenCalled();
    });

    it('Cancel closes the menu and clears the selection', () => {
        const menu = openDesktopMenu();
        vi.advanceTimersByTime(0);
        menu.querySelector('#terminalSelectionCancel').click();
        expect(document.getElementById('terminalSelectionMenu')).toBeNull();
        expect(entry.term.clearSelection).toHaveBeenCalled();
    });

    it('scrolling the terminal closes the menu without clearing', () => {
        openDesktopMenu();
        el.dispatchEvent(new Event('scroll'));
        expect(document.getElementById('terminalSelectionMenu')).toBeNull();
        expect(entry.term.clearSelection).not.toHaveBeenCalled();
    });

    it('Copy routes through paste-safety then closes and clears', async () => {
        const menu = openDesktopMenu();
        vi.advanceTimersByTime(0);
        menu.querySelector('#terminalSelectionCopy').click();
        await vi.advanceTimersByTimeAsync(0);
        expect(window.__omtPasteSafety.handleTerminalCopy)
            .toHaveBeenCalledWith('plain selection', expect.anything());
        expect(copied).toEqual(['plain selection']);
        expect(entry.term.clearSelection).toHaveBeenCalled();
    });

    it('multiple URLs open the chooser; a single URL opens directly', () => {
        normalText = 'see https://a.example.com/x and https://b.example.com/y';
        foldedText = normalText;
        linkRows = [
            { text: 'see https://a.example.com/x and https://b.example.com/y' },
        ];
        let menu = openDesktopMenu();
        vi.advanceTimersByTime(0);
        menu.querySelector('#terminalSelectionOpenLink').click();
        // No URL opens yet — the chooser lists both for the user to pick.
        expect(opened).toEqual([]);
        const chooser = document.querySelector('[data-terminal-link-chooser]');
        expect(chooser).toBeTruthy();
        const choices = chooser.querySelectorAll('.terminal-link-choice');
        expect(choices).toHaveLength(2);
        choices[1].click();
        expect(opened).toEqual(['https://b.example.com/y']);
        opened.length = 0;

        // One URL only → opens straight away, no chooser dialog.
        document.body.innerHTML = '';
        el = document.createElement('div');
        document.body.appendChild(el);
        entry.el = el;
        normalText = 'docs at https://solo.example.com/z';
        foldedText = normalText;
        linkRows = [{ text: 'docs at https://solo.example.com/z' }];
        app._initDesktopSelectionMenu(entry);
        rightClick();
        menu = document.getElementById('terminalSelectionMenu');
        vi.advanceTimersByTime(0);
        menu.querySelector('#terminalSelectionOpenLink').click();
        expect(opened).toEqual(['https://solo.example.com/z']);
        expect(document.querySelector('[data-terminal-link-chooser]')).toBeNull();
    });

    it('mac Cmd+C copies the live selection and keeps it', async () => {
        stubUserAgent(MAC_UA);
        app._initSelectionCopyKeys(entry);
        const e = new KeyboardEvent('keydown', {
            key: 'c', metaKey: true, cancelable: true, bubbles: true,
        });
        el.dispatchEvent(e);
        expect(e.defaultPrevented).toBe(true);
        await vi.advanceTimersByTimeAsync(0);
        expect(window.__omtPasteSafety.handleTerminalCopy)
            .toHaveBeenCalledWith('plain selection', expect.anything());
        expect(copied).toEqual(['plain selection']);
        expect(entry.term.clearSelection).not.toHaveBeenCalled();
    });

    it('Ctrl+C, shifted, composing, and selection-less Cmd+C are all no-ops', async () => {
        stubUserAgent(MAC_UA);
        app._initSelectionCopyKeys(entry);
        const cases = [
            { key: 'c', ctrlKey: true },
            { key: 'c', metaKey: true, shiftKey: true },
            { key: 'v', metaKey: true },
        ];
        for (const init of cases) {
            const e = new KeyboardEvent('keydown', { cancelable: true, bubbles: true, ...init });
            el.dispatchEvent(e);
            expect(e.defaultPrevented).toBe(false);
        }
        // Without a selection Cmd+c must fall through untouched:
        entry.term.hasSelection.mockReturnValue(false);
        const e = new KeyboardEvent('keydown', { key: 'c', metaKey: true, cancelable: true, bubbles: true });
        el.dispatchEvent(e);
        expect(e.defaultPrevented).toBe(false);
        await vi.advanceTimersByTimeAsync(0);
        expect(window.__omtPasteSafety.handleTerminalCopy).not.toHaveBeenCalled();
    });

    it('Cmd+C during IME composition is a no-op', () => {
        stubUserAgent(MAC_UA);
        app._initSelectionCopyKeys(entry);
        const e = new KeyboardEvent('keydown', {
            key: 'c', metaKey: true, isComposing: true, cancelable: true, bubbles: true,
        });
        el.dispatchEvent(e);
        expect(e.defaultPrevented).toBe(false);
        expect(window.__omtPasteSafety.handleTerminalCopy).not.toHaveBeenCalled();
    });

    it('restores the selection when the WebView cleared it before contextmenu', () => {
        app._initDesktopSelectionMenu(entry);
        // State machine: selection alive → cleared by the WebView between
        // mousedown and contextmenu → restored by term.select().
        let cleared = false;
        entry.term.hasSelection.mockImplementation(() => !cleared);
        entry.term.select.mockImplementation(() => { cleared = false; });
        el.dispatchEvent(new MouseEvent('mousedown', { button: 2, bubbles: true }));
        expect(entry._rightClickSelection).toMatchObject({
            col: 2,
            row: 4,
            len: (6 - 4) * 80 + 9 - 2,
            text: 'plain selection',
        });
        cleared = true;
        const e = new MouseEvent('contextmenu', { bubbles: true, cancelable: true, clientX: 30, clientY: 60 });
        el.dispatchEvent(e);
        expect(e.defaultPrevented).toBe(true);
        expect(entry.term.select).toHaveBeenCalledWith(2, 4, (6 - 4) * 80 + 9 - 2);
        expect(document.getElementById('terminalSelectionMenu')).toBeTruthy();
        expect(entry.term.clearSelection).not.toHaveBeenCalled();
    });

    it('uses the mousedown text snapshot when a fullscreen TUI clears selection and restoration fails', async () => {
        app._initDesktopSelectionMenu(entry);
        let live = true;
        entry.term.hasSelection.mockImplementation(() => live);
        entry.term.getSelection.mockImplementation(() => (live ? 'original TUI selection' : ''));
        entry.term.select.mockImplementation(() => { throw new Error('alternate buffer redrew'); });

        el.dispatchEvent(new MouseEvent('mousedown', { button: 2, bubbles: true }));
        live = false;
        normalText = 'redrawn buffer text';
        const e = new MouseEvent('contextmenu', {
            bubbles: true,
            cancelable: true,
            clientX: 30,
            clientY: 60,
        });
        el.dispatchEvent(e);

        expect(e.defaultPrevented).toBe(true);
        const menu = document.getElementById('terminalSelectionMenu');
        expect(menu).toBeTruthy();
        expect(menu.dataset.desktop).toBe('1');
        expect(entry._pendingSelectionText).toBe('original TUI selection');
        menu.querySelector('#terminalSelectionCopy').click();
        await vi.advanceTimersByTimeAsync(0);
        expect(copied).toEqual(['original TUI selection']);
    });

    it('keeps an open desktop menu and its text snapshot when xterm drops the selection', () => {
        const menu = openDesktopMenu();
        expect(menu.dataset.desktop).toBe('1');
        entry.term.getSelection.mockReturnValue('');

        app._handleTerminalSelectionChange(entry);

        expect(document.getElementById('terminalSelectionMenu')).toBe(menu);
        expect(entry._pendingSelectionText).toBe('plain selection');
        expect(entry.term.clearSelection).not.toHaveBeenCalled();
    });

    it('a blank-only selection neither opens the menu nor clears it', () => {
        app._initDesktopSelectionMenu(entry);
        entry.term.getSelection.mockReturnValue('   ');
        const e = rightClick();
        expect(e.defaultPrevented).toBe(false);
        expect(document.getElementById('terminalSelectionMenu')).toBeNull();
        expect(entry.term.clearSelection).not.toHaveBeenCalled();
    });

    it('non-mac UA never installs the Cmd+C listener', () => {
        // DESKTOP_UA (Linux) is active; dispatch Cmd+C — nothing intercepts.
        app._initSelectionCopyKeys(entry);
        const e = new KeyboardEvent('keydown', { key: 'c', metaKey: true, cancelable: true, bubbles: true });
        el.dispatchEvent(e);
        expect(e.defaultPrevented).toBe(false);
    });

    it('Ctrl+Shift+C copies the live selection (desktop explicit-copy chord)', async () => {
        // Desktop copy-on-selection is gone; Ctrl+C must keep sending SIGINT.
        // The Windows/Linux terminal-convention chord is the explicit copy
        // path alongside the right-click menu — on every platform, including
        // mac (terminal apps there honor it too).
        for (const ua of [DESKTOP_UA, MAC_UA]) {
            stubUserAgent(ua);
            app._initSelectionCopyKeys(entry);
            const e = new KeyboardEvent('keydown', {
                key: 'c', ctrlKey: true, shiftKey: true, cancelable: true, bubbles: true,
            });
            el.dispatchEvent(e);
            expect(e.defaultPrevented).toBe(true);
            await vi.advanceTimersByTimeAsync(0);
            expect(window.__omtPasteSafety.handleTerminalCopy)
                .toHaveBeenCalledWith('plain selection', expect.anything());
            expect(copied).toEqual(['plain selection']);
            expect(entry.term.clearSelection).not.toHaveBeenCalled();
            window.__omtPasteSafety.handleTerminalCopy.mockClear();
            copied.length = 0;
            el = document.createElement('div');
            document.body.appendChild(el);
            entry.el = el;
        }
    });

    it('Ctrl+Shift+C with no selection falls through to the shell', async () => {
        app._initSelectionCopyKeys(entry);
        entry.term.hasSelection.mockReturnValue(false);
        const e = new KeyboardEvent('keydown', {
            key: 'c', ctrlKey: true, shiftKey: true, cancelable: true, bubbles: true,
        });
        el.dispatchEvent(e);
        expect(e.defaultPrevented).toBe(false);
        await vi.advanceTimersByTimeAsync(0);
        expect(window.__omtPasteSafety.handleTerminalCopy).not.toHaveBeenCalled();
    });

    it('narrow native-desktop selection changes never touch the clipboard (mobile keeps copy-on-selection)', async () => {
        // Fullscreen TUIs (claude, vim) clear the xterm selection on the next
        // keypress, on alt-screen enter/leave, and when the alt buffer
        // scrolls — a silent write at selection time captured mid-flight
        // snapshots and stomped the user's clipboard. Desktop copies
        // explicitly (Cmd+C / Ctrl+Shift+C / right-click menu); mobile has
        // no chord to copy with and keeps the silent behavior.
        app._handleTerminalSelectionChange(entry);
        expect(window.__omtPasteSafety.handleTerminalCopy).not.toHaveBeenCalled();
        app.isMobile = true;
        app._shellInfo = { desktop_shell: true, platform: 'windows' };
        app._handleTerminalSelectionChange(entry);
        expect(window.__omtPasteSafety.handleTerminalCopy).not.toHaveBeenCalled();
        app._shellInfo = { mobile_shell: true, platform: 'android' };
        app._handleTerminalSelectionChange(entry);
        expect(window.__omtPasteSafety.handleTerminalCopy)
            .toHaveBeenCalledWith('plain selection', expect.anything());
    });

    it('pops the selection menu right after a completed TUI drag selection', () => {
        // omtn-win/mac field report: in a fullscreen TUI (mouse tracking on)
        // a finished drag produced a selection but NO menu — the window
        // capture mouseup preempted the plain-drag handler and never opened
        // the overlay, so copy was unreachable without a second right-click.
        app._shellInfo = { desktop_shell: true, platform: 'windows' };
        entry.term.modes.mouseTrackingMode = 'any';
        let selected = false;
        entry.term.hasSelection.mockImplementation(() => selected);
        entry.term.getSelection.mockImplementation(() => selected ? 'dragged selection' : '');
        entry.term.getSelectionPosition.mockImplementation(() => selected ? selectionPosition : null);
        entry.term.select.mockImplementation(() => { selected = true; });
        const screen = document.createElement('canvas');
        el.appendChild(screen);
        app._initDesktopSelectionMenu(entry);

        screen.dispatchEvent(new MouseEvent('mousedown', {
            button: 0, buttons: 1, bubbles: true, cancelable: true,
            clientX: 20, clientY: 40,
        }));
        window.dispatchEvent(new MouseEvent('mousemove', {
            button: 0, buttons: 1, bubbles: true, cancelable: true,
            clientX: 70, clientY: 80,
        }));
        screen.dispatchEvent(new MouseEvent('mouseup', {
            button: 0, buttons: 0, bubbles: true, cancelable: true,
            clientX: 70, clientY: 80,
        }));

        // Deferred one tick so xterm finalizes the programmatic selection first.
        expect(document.getElementById('terminalSelectionMenu')).toBeNull();
        vi.advanceTimersByTime(0);
        const menu = document.getElementById('terminalSelectionMenu');
        expect(menu).toBeTruthy();
        expect(menu.querySelector('#terminalSelectionCopy')).toBeTruthy();
    });

    it('a completed DIFFERENT selection refreshes the open menu instead of pinning Copy to the old block', () => {
        // 2026-09-20 stale-menu fix: selecting another block without
        // dismissing the menu used to be swallowed by the "already open"
        // guard — the menu (and its frozen copy snapshot) stayed on the OLD
        // selection. The only legitimate skip is the SAME range.
        app._shellInfo = { desktop_shell: true, platform: 'windows' };
        const menu1 = openDesktopMenu(120, 200);
        expect(app._pendingSelectionTextFor?.('s1') ?? entry._pendingSelectionText)
            .toBe('plain selection');

        vi.advanceTimersByTime(0);
        // The user drags a NEW selection elsewhere (range + text both move;
        // the beforeEach stubs close over these variables)
        selectionPosition = { start: { x: 1, y: 10 }, end: { x: 5, y: 12 } };
        normalText = 'second block';
        el.dispatchEvent(new MouseEvent('mouseup', {
            button: 0, buttons: 0, bubbles: true, cancelable: true,
            clientX: 60, clientY: 260,
        }));
        el.dispatchEvent(new MouseEvent('click', { bubbles: true, detail: 1 }));
        expect(entry.term.clearSelection).not.toHaveBeenCalled();
        vi.advanceTimersByTime(0);
        const menu2 = document.getElementById('terminalSelectionMenu');
        expect(menu2).toBeTruthy();
        expect(menu2).not.toBe(menu1);
        expect(menu2.dataset.selFingerprint).toBe(app._selectionRangeFingerprint({
            start: { col: 1, row: 10 }, end: { col: 5, row: 12 },
        }));
        expect(entry._pendingSelectionText).toBe('second block');

        // The SAME selection again must NOT rebuild (no flicker)
        const before = document.getElementById('terminalSelectionMenu');
        el.dispatchEvent(new MouseEvent('mouseup', {
            button: 0, buttons: 0, bubbles: true, cancelable: true,
            clientX: 61, clientY: 261,
        }));
        vi.advanceTimersByTime(0);
        expect(document.getElementById('terminalSelectionMenu')).toBe(before);
    });

    it('a release that ends ON TOP of the open menu still refreshes it (window capture)', () => {
        // 2026-09-20 edge follow-up: the open menu is a fixed overlay, and a
        // fresh drag whose mouseup lands on the menu itself never bubbled
        // through el — the el-scoped listener saw nothing and the menu kept
        // the OLD selection. The listener now sits at window CAPTURE; only a
        // release that IS a menu click (target inside the menu) is skipped.
        app._shellInfo = { desktop_shell: true, platform: 'windows' };
        openDesktopMenu(120, 200);
        const before = document.getElementById('terminalSelectionMenu');

        // New selection; the drag ends over the menu overlay — the event
        // target is the menu container, NOT this terminal's element tree.
        selectionPosition = { start: { x: 2, y: 20 }, end: { x: 8, y: 21 } };
        normalText = 'third block under the menu';
        before.dispatchEvent(new MouseEvent('mouseup', {
            button: 0, buttons: 0, bubbles: true, cancelable: true,
            clientX: 140, clientY: 210,
        }));
        vi.advanceTimersByTime(0);
        const refreshed = document.getElementById('terminalSelectionMenu');
        expect(refreshed).toBeTruthy();
        expect(refreshed).not.toBe(before);
        expect(refreshed.dataset.selFingerprint).toBe(app._selectionRangeFingerprint({
            start: { col: 2, row: 20 }, end: { col: 8, row: 21 },
        }));
        expect(entry._pendingSelectionText).toBe('third block under the menu');

        // A release whose target is one of the menu's ACTION items is a menu
        // click, not a selection release — no refresh, no flicker.
        const actionItem = refreshed.querySelector('#terminalSelectionCopy');
        expect(actionItem).toBeTruthy();
        actionItem.dispatchEvent(new MouseEvent('mouseup', {
            button: 0, buttons: 0, bubbles: true, cancelable: true,
        }));
        vi.advanceTimersByTime(0);
        expect(document.getElementById('terminalSelectionMenu')).toBe(refreshed);
    });

    it('freezes output while the menu is open and drains the queue on dismissal', () => {
        const menu = openDesktopMenu(120, 200);
        expect(entry.selectionFrozen).toBe(true);
        const badge = el.querySelector(':scope > .term-sel-freeze-badge');
        expect(badge).toBeTruthy();
        expect(badge.textContent).toBe('selection_freeze_badge');

        entry.term.write = vi.fn();
        app._writeTracked(entry, new TextEncoder().encode('held while frozen'));
        expect(entry.term.write).not.toHaveBeenCalled();
        expect(entry.renderBuffer.length).toBe(1);

        menu.querySelector('#terminalSelectionCancel').click();
        expect(entry.selectionFrozen).toBe(false);
        expect(el.querySelector(':scope > .term-sel-freeze-badge')).toBeNull();
        expect(entry.term.write).not.toHaveBeenCalled(); // flush is scheduled, not sync
        vi.advanceTimersByTime(10);
        expect(entry.term.write).toHaveBeenCalledTimes(1);
        expect(new TextDecoder().decode(entry.term.write.mock.calls[0][0])).toBe('held while frozen');
    });

    it('releases the freeze when the overlay hides for any other reason', () => {
        openDesktopMenu(120, 200);
        expect(entry.selectionFrozen).toBe(true);
        app._hideTerminalSelectionOverlay({ clear: false, forget: true });
        expect(entry.selectionFrozen).toBe(false);
        expect(el.querySelector(':scope > .term-sel-freeze-badge')).toBeNull();
    });

    it('offers the full URL from current-buffer context when the desktop snapshot cuts a link in half', () => {
        // The copy text must stay the frozen snapshot, but link recognition
        // runs on rows around the range in the CURRENT buffer: selecting
        // "www.baidu" inside "http://www.baidu.com/" still offers the full URL.
        normalText = 'www.baidu';
        foldedText = 'www.baidu';
        linkRows = [{ text: 'see http://www.baidu.com/ for more' }];
        const menu = openDesktopMenu(120, 200);
        const openLink = menu.querySelector('#terminalSelectionOpenLink');
        expect(openLink).toBeTruthy();
        expect(openLink.textContent).toBe('Open link (www.baidu.com/)');
        openLink.click();
        expect(opened).toEqual(['http://www.baidu.com/']);
        // The copy actions keep copying the frozen snapshot text, not the
        // expanded context.
        expect(window.__omtPasteSafety.handleTerminalCopy)
            .not.toHaveBeenCalled();
    });

    it('offers View in Files for a path selection on the desktop snapshot path too', () => {
        normalText = '/var/log/app.log';
        foldedText = '/var/log/app.log';
        entry._selectionRange = { start: { col: 2, row: 4 }, end: { col: 18, row: 4 } };
        window.__omtTerminalPathLinks = {
            pathLikeSelectionText: (text) => (/^\/[\w./-]+$/.test(text) ? text : null),
            navigateTerminalPath: vi.fn(),
        };
        const menu = openDesktopMenu(120, 200);
        const viewFiles = menu.querySelector('#terminalSelectionViewFiles');
        expect(viewFiles).toBeTruthy();
        viewFiles.click();
        expect(window.__omtTerminalPathLinks.navigateTerminalPath.mock.calls[0].slice(0, 2)).toEqual([app, '/var/log/app.log']);
        expect(document.getElementById('terminalSelectionMenu')).toBeNull();
    });
});
