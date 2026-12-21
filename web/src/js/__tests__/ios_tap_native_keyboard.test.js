// @vitest-environment jsdom
import { describe, it, expect, vi } from 'vitest';
import { readSource } from './helpers/source.js';

// iOS tap-to-focus on the term area (soft board collapsed): the overlay-mode
// tap-to-focus re-ownership is Android-only, and xterm's focus via the
// WebView-synthesized mousedown carries no user activation there, so the
// native keyboard never rose on real devices. A plain tap must now focus the
// textarea synchronously inside the touchend (with suppression readOnly /
// inputmode=none normalized away, like the collapsed bar's
// switchToNativeKeyboard), which is what lets iOS raise the system keyboard
// for CJK input.

const terminalSrc = readSource('js/terminal.js');

function terminalAppClass() {
    return new Function(`return class TestTerminalApp {
        constructor() {
            this.terminals = {};
            this._shellInfo = { mobile_shell: true, platform: 'ios', contract_version: 5 };
        }
        ${terminalSrc}
    }`)();
}

function touchEvent(type, { x = 40, y = 40 } = {}) {
    const event = new Event(type, { bubbles: true, cancelable: true });
    const points = type === 'touchend' ? [] : [{ clientX: x, clientY: y }];
    Object.defineProperty(event, 'touches', { value: points });
    Object.defineProperty(event, 'changedTouches', {
        value: [{ clientX: x, clientY: y }],
    });
    return event;
}

// Same skeleton as long_press_selection_gesture.test.js's
// makeSelectionMenuHarness, trimmed to what a plain tap touches.
function makeIosTapHarness() {
    const el = document.createElement('div');
    const textarea = document.createElement('textarea');
    el.appendChild(textarea);
    document.body.appendChild(el);
    const line = { translateToString: () => 'alpha beta' };
    const term = {
        cols: 80,
        rows: 24,
        buffer: { active: { viewportY: 0, getLine: () => line } },
        select: vi.fn(),
        hasSelection: vi.fn(() => false),
        clearSelection: vi.fn(),
        focus: vi.fn(),
    };
    window.__omtTerminalBrowser = {
        shouldEnableLongPressSelection: () => true,
        isAndroidChromeUserAgent: () => false,
    };
    window.__omtLongPress = {
        touchToSelectionPoint: () => ({ hitCol: 1, boundaryCol: 1, row: 0 }),
        walkWordBounds: () => ({ start: 0, end: 5 }),
        orderedCellRange: (start, end) => ({ start, end }),
        selectionLength: () => 5,
        selectionTextForRange: () => 'alpha',
        foldedSelectionTextForRange: () => 'alpha',
        expandLinkRange: (_b, r) => r,
        linkSelectionRowsForRange: () => [],
        urlsOverlappingSelection: () => [],
        compareCellBoundaries: (a, b) => a.row === b.row ? a.col - b.col : a.row - b.row,
        boundaryToClient: () => null,
    };
    window.__omtTerminalPathLinks = {
        stringIndexAtCell: () => 1,
        cellRangeForStringRange: (_l, s, e) => ({ startCell: s, endCell: e }),
        pathAtLineColumn: () => null,
    };
    window.__omtTerminalRuntime = {
        terminalHttpUrlAtCell: () => null,
        extractTerminalHttpUrlsFromRows: () => [],
    };
    const App = terminalAppClass();
    const app = new App();
    app.escHtml = value => String(value);
    app._terminalT = key => key;
    app._terminalTHtml = key => key;
    app._syncAllInputModes = vi.fn();
    app._updateSelectionHandles = vi.fn();
    app._copyTerminalSelection = vi.fn();
    const entry = { sessionId: 's1', el, term };
    app.terminals.s1 = entry;
    app._initDesktopSelectionMenu(entry);
    app._initLongPressSelection(entry);
    return { app, entry, el, textarea };
}

describe('iOS plain tap on the term area raises the native keyboard', () => {
    it('focuses the textarea synchronously and clears suppression attributes', () => {
        const { el, textarea } = makeIosTapHarness();
        textarea.readOnly = true;
        textarea.setAttribute('inputmode', 'none');

        el.dispatchEvent(touchEvent('touchstart', { x: 40 }));
        el.dispatchEvent(touchEvent('touchend', { x: 40 }));

        expect(textarea.readOnly).toBe(false);
        expect(textarea.getAttribute('inputmode')).toBe('');
        expect(document.activeElement).toBe(textarea);
    });

    it('does not pop the keyboard for a scroll drag (moved beyond slop)', () => {
        const { el, textarea } = makeIosTapHarness();
        el.dispatchEvent(touchEvent('touchstart', { x: 40 }));
        el.dispatchEvent(touchEvent('touchmove', { x: 120, y: 160 }));
        el.dispatchEvent(touchEvent('touchend', { x: 120, y: 160 }));
        expect(document.activeElement).not.toBe(textarea);
    });

    it('does not pop the keyboard when the soft board is expanded', () => {
        const { el, textarea } = makeIosTapHarness();
        const full = document.createElement('div');
        full.id = 'kbFull';
        full.style.display = 'block';
        document.body.appendChild(full);
        try {
            el.dispatchEvent(touchEvent('touchstart', { x: 40 }));
            el.dispatchEvent(touchEvent('touchend', { x: 40 }));
            expect(document.activeElement).not.toBe(textarea);
        } finally {
            full.remove();
        }
    });

    it('leaves the Android overlay path untouched (its own branch re-owns focus)', () => {
        const { app, el, textarea } = makeIosTapHarness();
        app._shellInfo.platform = 'android';
        el.dispatchEvent(touchEvent('touchstart', { x: 40 }));
        el.dispatchEvent(touchEvent('touchend', { x: 40 }));
        // Overlay mode: the synthesized tap is swallowed wholesale, so no
        // native-keyboard focus happens from THIS stream (term.focus only
        // fires with synthesizedMouseSwallowed bookkeeping, not used here).
        expect(document.activeElement).not.toBe(textarea);
    });
});
