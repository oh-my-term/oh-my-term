// @vitest-environment jsdom
import { describe, it, expect, onTestFinished, vi } from 'vitest';
import { fragmentClass, readSource } from './helpers/source.js';
import { touchRuntime } from './helpers/touch_runtime.js';
import * as pathLinks from '../terminal_path_links.js';
import * as selectionText from '../terminal_selection_text.js';

const terminalSrc = readSource('js/terminal.js');
const runtimeSrc = readSource('js/terminal_runtime.js');

const TerminalApp = fragmentClass(terminalSrc);

function touchEvent(type, { x = 40, y = 40, touches = null } = {}) {
    const event = new Event(type, { bubbles: true, cancelable: true });
    const points = touches ?? (type === 'touchend' || type === 'touchcancel'
        ? []
        : [{ clientX: x, clientY: y }]);
    Object.defineProperty(event, 'touches', { value: points });
    Object.defineProperty(event, 'changedTouches', {
        value: [{ clientX: x, clientY: y }],
    });
    return event;
}

function makeSelectionMenuHarness({ timed = true } = {}) {
    if (timed) {
        vi.useFakeTimers();
        const scrollTo = vi.spyOn(window, 'scrollTo').mockImplementation(() => {});
        onTestFinished(() => {
            scrollTo.mockRestore();
            vi.useRealTimers();
        });
    }
    let selected = false;
    const el = document.createElement('div');
    const textarea = document.createElement('textarea');
    el.appendChild(textarea);
    document.body.appendChild(el);
    const line = {
        translateToString: () => 'alpha beta',
    };
    const term = {
        cols: 80,
        rows: 24,
        buffer: {
            active: {
                viewportY: 0,
                getLine: () => line,
            },
        },
        select: vi.fn(() => { selected = true; }),
        hasSelection: vi.fn(() => selected),
        getSelection: vi.fn(() => selected ? 'alpha' : ''),
        clearSelection: vi.fn(() => { selected = false; }),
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
        selectionLength: ({ startCol, startRow, endCol, endRow, cols }) =>
            (endRow - startRow) * cols + endCol - startCol,
        selectionTextForRange: () => 'alpha',
        foldedSelectionTextForRange: () => 'alpha',
        expandLinkRange: (_buffer, range) => range,
        linkSelectionRowsForRange: () => [{ text: 'alpha' }],
        urlsOverlappingSelection: () => [],
        compareCellBoundaries: (a, b) => a.row === b.row ? a.col - b.col : a.row - b.row,
        boundaryToClient: () => null,
    };
    window.__omtTerminalPathLinks = {
        stringIndexAtCell: () => 1,
        cellRangeForStringRange: (_line, start, end) => ({ startCell: start, endCell: end }),
        pathAtLineColumn: () => null,
    };
    window.__omtTerminalRuntime = {
        terminalHttpUrlAtCell: () => null,
        extractTerminalHttpUrlsFromRows: () => [],
    };
    const app = new TerminalApp();
    app.terminals = {};
    app._shellInfo = { mobile_shell: true, platform: 'android', contract_version: 5 };
    app.escHtml = value => String(value);
    app._terminalT = key => key;
    app._terminalTHtml = key => key;
    app._syncAllInputModes = vi.fn();
    app._updateSelectionHandles = vi.fn();
    app._copyTerminalSelection = vi.fn();
    const entry = { sessionId: 's1', el, term };
    app.terminals.s1 = entry;
    app._initLongPressSelection(entry);
    app._initDesktopSelectionMenu(entry);
    onTestFinished(() => {
        app._hideTerminalSelectionOverlay();
        entry._disposeDesktopSelectionMenu();
        document.body.replaceChildren();
        delete window.__omtTerminalBrowser;
        delete window.__omtLongPress;
        delete window.__omtTerminalPathLinks;
        delete window.__omtTerminalSelectionText;
        delete window.__omtTerminalRuntime;
    });
    return { app, entry, el };
}

describe('selection gesture stands the touch-scroll shim down while live', () => {
    it('keeps the shim gated for the whole overlay-mode selection gesture', () => {
        const { entry, documentListeners, term } = touchRuntime();
        documentListeners.touchstart?.({ touches: [{ clientX: 1, clientY: 2 }], target: {} });

        // Selection gesture engages: the shim bails and stops tracking.
        entry.longPressSelectionDrag = true;
        const gated = { touches: [{ clientX: 1, clientY: 32 }], target: {}, preventDefault: vi.fn() };
        documentListeners.touchmove?.(gated);
        expect(term.scrollLines).not.toHaveBeenCalled();

        // After the gesture ends, a fresh touch scrolls normally again.
        entry.longPressSelectionDrag = false;
        documentListeners.touchstart?.({ touches: [{ clientX: 1, clientY: 78 }], target: {} });
        const fresh = { touches: [{ clientX: 1, clientY: 110 }], target: {}, preventDefault: vi.fn() };
        documentListeners.touchmove?.(fresh);
        expect(term.scrollLines).toHaveBeenCalled();
    });
});

describe('long-press selection menu action behavior', () => {
    it.each([true, false])('selects a relative path with editable handles (mobile shell=%s)', (shell) => {
        const { app, entry, el } = makeSelectionMenuHarness();
        if (!shell) {
            app._shellInfo = null;
            window.__omtTerminalBrowser.shouldEnableLongPressSelection = () => false;
        }
        const line = 'src/bin:12 tail';
        entry.term.buffer.active.length = 1;
        entry.term.buffer.active.getLine = () => ({
            translateToString: () => line,
            getCell: (col) => col < line.length
                ? { getWidth: () => 1, getChars: () => line[col] } : undefined,
        });
        Object.assign(window.__omtTerminalPathLinks, pathLinks, { navigateTerminalPath: vi.fn() });
        window.__omtTerminalSelectionText = selectionText;
        Object.assign(window.__omtLongPress, {
            touchToSelectionPoint: (_term, x) => ({ hitCol: 6, row: 0, boundaryCol: x / 10 }),
            boundaryToClient: (_term, col) => ({ x: col * 10, y: 25, cellH: 10 }),
        });
        app._updateSelectionHandles = Object.getPrototypeOf(app)._updateSelectionHandles;
        app._showSelectionMagnifier = vi.fn();
        el.dispatchEvent(touchEvent('touchstart'));
        vi.advanceTimersByTime(700);
        el.dispatchEvent(touchEvent('touchend'));
        expect(entry.term.select).toHaveBeenLastCalledWith(0, 0, 7);
        expect(entry._pendingSelectionText).toBe('src/bin');
        expect(document.getElementById('terminalSelectionViewFiles').title).toBe('src/bin');

        for (const [end, x, nextX] of [['start', 10, 20], ['end', 70, 100]]) {
            const handle = document.querySelector('.term-sel-handle[data-end="' + end + '"]');
            handle.dispatchEvent(touchEvent('touchstart', { x }));
            handle.dispatchEvent(touchEvent('touchmove', { x: nextX }));
            handle.dispatchEvent(touchEvent('touchend', { x: nextX }));
        }
        expect(entry.term.select).toHaveBeenLastCalledWith(1, 0, 9);
        expect(entry._pendingSelectionText).toBe('rc/bin:12');
        document.getElementById('terminalSelectionCopy').click();
        expect(app._copyTerminalSelection).toHaveBeenCalledWith(entry);
        document.getElementById('terminalSelectionViewFiles').click();
        expect(window.__omtTerminalPathLinks.navigateTerminalPath.mock.calls[0].slice(0, 2)).toEqual([app, 'rc/bin']);
    });

    it('lets the first menu tap through when the original release was fully swallowed', () => {
        const { app, el } = makeSelectionMenuHarness();

        // The WebView can take over the long press and deliver no release at
        // all. Only touchstart reaches the page; the timer still establishes
        // the selection and opens its menu.
        el.dispatchEvent(touchEvent('touchstart'));
        vi.advanceTimersByTime(500);
        const copy = document.getElementById('terminalSelectionCopy');
        expect(copy).toBeTruthy();
        expect(app._longPressSelecting).toBe(true);

        // This is a NEW stream on the menu. A browser synthesizes click only
        // when touchend was not cancelled. The stale guard must retire on the
        // new touchstart and leave this stream untouched.
        copy.dispatchEvent(touchEvent('touchstart'));
        const end = touchEvent('touchend');
        copy.dispatchEvent(end);
        if (!end.defaultPrevented) {
            copy.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true }));
        }

        expect(end.defaultPrevented).toBe(false);
        expect(app._longPressSelecting).toBe(false);
        expect(app._copyTerminalSelection).toHaveBeenCalledTimes(1);

        // A completely silent WebView must not leave the gesture/input mode
        // wedged forever when the user does nothing after the menu appears.
        app._hideTerminalSelectionOverlay();
        el.dispatchEvent(touchEvent('touchstart'));
        vi.advanceTimersByTime(500);
        expect(app._longPressSelecting).toBe(true);
        vi.advanceTimersByTime(10000);
        expect(app._longPressSelecting).toBe(false);
    });
});

function openSelectionMenu(el) {
    el.dispatchEvent(touchEvent('touchstart'));
    vi.advanceTimersByTime(700); // Past the release-time veto.
    el.dispatchEvent(touchEvent('touchend'));
    vi.advanceTimersByTime(300);
}

describe('dismiss tap closes the selection UI without re-pressing', () => {
    it('a slow dismiss tap never pops a new menu at the tap spot', () => {
        const { app, entry, el } = makeSelectionMenuHarness();

        // Establish the selection + menu.
        openSelectionMenu(el);
        expect(document.getElementById('terminalSelectionCopy')).toBeTruthy();
        expect(entry.term.hasSelection()).toBe(true);

        // Dismiss with a SLOW tap elsewhere (600ms — Android single-taps
        // routinely land 400-700ms). Before the fix the 500ms timer fired on
        // the tap spot and popped a new selection menu there.
        el.dispatchEvent(touchEvent('touchstart', { x: 200, y: 100 }));
        // Dismissal is synchronous with the touchstart (document capture),
        // and the suppression flag is consumed by the SAME event's bubble
        // phase in the entry's touchstart handler — one dispatch covers both.
        expect(document.getElementById('terminalSelectionCopy')).toBe(null);
        expect(entry.term.hasSelection()).toBe(false);
        expect(entry._suppressPressOnce).toBe(false);   // single-use, consumed
        vi.advanceTimersByTime(600);
        // The timer never armed: no new selection, no resurrected menu.
        expect(document.getElementById('terminalSelectionCopy')).toBe(null);
        expect(entry.term.hasSelection()).toBe(false);
        el.dispatchEvent(touchEvent('touchend', { x: 200, y: 100 }));
        vi.advanceTimersByTime(200);
        expect(app._longPressSelecting).toBe(false);
        expect(document.getElementById('terminalSelectionCopy')).toBe(null);
    });

    it('a multi-touch dismiss start leaves no suppression residue', () => {
        const { app, entry, el } = makeSelectionMenuHarness();

        // Menu up.
        openSelectionMenu(el);
        expect(document.getElementById('terminalSelectionCopy')).toBeTruthy();

        // A two-finger start in the term area dismisses the menu and flags
        // the entry; the gesture handler bails at touches.length !== 1 BEFORE
        // the consume site, so the bail must clear the flag itself — otherwise
        // the next single-touch long-press is silently swallowed.
        el.dispatchEvent(touchEvent('touchstart', { touches: [
            { clientX: 40, clientY: 40 }, { clientX: 60, clientY: 60 }] }));
        expect(entry._suppressPressOnce).toBe(false);
        el.dispatchEvent(touchEvent('touchend'));
        vi.advanceTimersByTime(200);

        // The very next single-finger long-press selects as before.
        el.dispatchEvent(touchEvent('touchstart'));
        vi.advanceTimersByTime(500);
        expect(entry.term.hasSelection()).toBe(true);
        vi.advanceTimersByTime(200); // settle past the release-time veto
        el.dispatchEvent(touchEvent('touchend'));
        vi.advanceTimersByTime(200);
    });

    it('the next real long-press selects normally after a dismiss tap', () => {
        const { app, entry, el } = makeSelectionMenuHarness();

        // Menu up, then a quick dismiss tap outside the term area entirely —
        // no entry owns that touchstart, so no suppression flag may linger.
        openSelectionMenu(el);
        const outside = document.createElement('div');
        document.body.appendChild(outside);
        outside.dispatchEvent(touchEvent('touchstart', { x: 5, y: 5 }));
        vi.advanceTimersByTime(100);
        outside.dispatchEvent(touchEvent('touchend', { x: 5, y: 5 }));
        expect(entry._suppressPressOnce).toBeUndefined();

        // The very next long-press in the term area selects as before.
        el.dispatchEvent(touchEvent('touchstart'));
        vi.advanceTimersByTime(500);
        expect(entry.term.hasSelection()).toBe(true);
        expect(document.getElementById('terminalSelectionCopy')).toBeTruthy();
        vi.advanceTimersByTime(200); // settle past the release-time veto
        el.dispatchEvent(touchEvent('touchend'));
        vi.advanceTimersByTime(200);
    });
});

describe('flick-abort hands a hijacked slow-start scroll back to the shim', () => {
    it('tears the selection down and rebegins the shim on a post-press flick', () => {
        const { app, entry, el } = makeSelectionMenuHarness();
        const rebegin = vi.fn();
        entry.touchScrollShim = { rebegin };

        // Slow-start scroll: the finger is still down at 500ms, so the press
        // fires and hijacks the gesture (selection + menu + shim gated).
        el.dispatchEvent(touchEvent('touchstart'));
        vi.advanceTimersByTime(500);
        expect(app._longPressSelecting).toBe(true);
        expect(entry.longPressSelectionDrag).toBe(true);
        expect(document.getElementById('terminalSelectionCopy')).toBeTruthy();

        // The finger takes off — two consecutive ≥0.5px/ms moves inside the
        // 400ms window — and the gesture is handed back to the scroll shim.
        // One fast sample alone must not abort (FLICK_ABORT_SAMPLES = 2).
        vi.advanceTimersByTime(50);
        el.dispatchEvent(touchEvent('touchmove', { x: 100, y: 100 }));
        expect(rebegin).not.toHaveBeenCalled();
        expect(app._longPressSelecting).toBe(true);
        vi.advanceTimersByTime(50);
        el.dispatchEvent(touchEvent('touchmove', { x: 160, y: 100 }));
        expect(rebegin).toHaveBeenCalledWith(100);
        expect(app._longPressSelecting).toBe(false);
        expect(entry.longPressSelectionDrag).toBe(false);
        expect(entry.term.clearSelection).toHaveBeenCalled();
        expect(entry._selectionRange).toBe(null);
        expect(document.getElementById('terminalSelectionCopy')).toBe(null);

        // The release finally arrives with the guard still armed: it must
        // retire through the no-selection branch — flags stay down, neither
        // the selection nor the menu resurrects.
        el.dispatchEvent(touchEvent('touchend', { x: 160, y: 100 }));
        expect(app._longPressSelecting).toBe(false);
        expect(entry.longPressSelectionDrag).toBe(false);
        expect(entry.term.clearSelection).toHaveBeenCalled();
        expect(document.getElementById('terminalSelectionCopy')).toBe(null);
    });

    it('keeps a slow drag alive mid-gesture when the moves are slow or the window closed', () => {
        const { app, entry, el } = makeSelectionMenuHarness();
        const rebegin = vi.fn();
        entry.touchScrollShim = { rebegin };

        // Press fires; slow deliberate drags (well under 0.5px/ms) never abort.
        el.dispatchEvent(touchEvent('touchstart'));
        vi.advanceTimersByTime(500);
        vi.advanceTimersByTime(100);
        el.dispatchEvent(touchEvent('touchmove', { x: 46, y: 40 }));
        vi.advanceTimersByTime(100);
        el.dispatchEvent(touchEvent('touchmove', { x: 52, y: 40 }));
        expect(rebegin).not.toHaveBeenCalled();
        expect(app._longPressSelecting).toBe(true);

        // A fast flick after the 400ms window only leaves the selection
        // standing mid-gesture. Both fast samples land past the window
        // (press at t=500, window closes at t=900): the window condition is
        // what must keep them inert.
        vi.advanceTimersByTime(180);
        el.dispatchEvent(touchEvent('touchmove', { x: 58, y: 40 }));
        vi.advanceTimersByTime(50);
        el.dispatchEvent(touchEvent('touchmove', { x: 118, y: 40 }));
        vi.advanceTimersByTime(50);
        el.dispatchEvent(touchEvent('touchmove', { x: 178, y: 40 }));
        expect(rebegin).not.toHaveBeenCalled();
        expect(app._longPressSelecting).toBe(true);
        expect(entry.longPressSelectionDrag).toBe(true);

        // The release carries 138px of post-press travel: mid-gesture the
        // selection stood (window closed, moves "slow" enough), but the
        // release-time veto reads the travel as scroll/drag intent and
        // tears the press-built selection down — a slow-start swipe must
        // not end as a stranded menu.
        el.dispatchEvent(touchEvent('touchend', { x: 178, y: 40 }));
        vi.advanceTimersByTime(50);
        expect(app._longPressSelecting).toBe(false);
        expect(entry.longPressSelectionDrag).toBe(false);
        expect(entry._selectionRange).toBe(null);
        expect(document.getElementById('terminalSelectionCopy')).toBe(null);
    });
});

describe('release-time veto: a press without long-press intent is undone', () => {
    // A 400–700ms Android tap or a slow swipe can outlast the 500ms press gate.
    it.each(['pointermove', 'pointerup', 'pointercancel'])('cancels a pending press on %s even without the matching touch event', (type) => {
        const { app, entry, el } = makeSelectionMenuHarness();
        const pointer = (name, x) => {
            const event = new Event(name, { bubbles: true, cancelable: true });
            Object.assign(event, { pointerType: 'touch', pointerId: 7, clientX: x, clientY: 40 });
            el.dispatchEvent(event);
        };
        try {
            pointer('pointerdown', 240);
            el.dispatchEvent(touchEvent('touchstart', { x: 240 }));
            vi.advanceTimersByTime(100);
            pointer(type, type === 'pointermove' ? 180 : 240);
            // No touchmove/end/cancel: pointer delivery already proves this
            // contact moved or ended. The old timer still selected at 500ms.
            vi.advanceTimersByTime(700);
            expect(entry.term.select).not.toHaveBeenCalled();
            expect(document.getElementById('terminalSelectionCopy')).toBeNull();
            expect(app._longPressSelecting).toBe(false);
        } finally {
            el.dispatchEvent(touchEvent('touchcancel'));
        }
    });

    it('uses the release position when a horizontal swipe has no intermediate touchmove', () => {
        const { entry, el } = makeSelectionMenuHarness();
        el.dispatchEvent(touchEvent('touchstart', { x: 240 }));
        vi.advanceTimersByTime(800);
        el.dispatchEvent(touchEvent('touchend', { x: 40 }));
        expect(entry.term.hasSelection()).toBe(false);
        expect(entry._selectionRange).toBeNull();
        expect(document.getElementById('terminalSelectionCopy')).toBeNull();
        expect(entry.term.focus).not.toHaveBeenCalled();
    });

    it('keeps a pointer tap keyboard-capable and a stationary pointer hold selectable', () => {
        const { app, entry, el } = makeSelectionMenuHarness();
        const pointer = (type) => {
            const event = new Event(type, { bubbles: true });
            Object.assign(event, { pointerType: 'touch', pointerId: 7, clientX: 40, clientY: 40 });
            el.dispatchEvent(event);
        };
        try {
            pointer('pointerdown');
            el.dispatchEvent(touchEvent('touchstart'));
            vi.advanceTimersByTime(50);
            app._syncAllInputModes.mockClear();
            pointer('pointerup');
            // Changing input attributes before WebView has finished the
            // pointerup/touchend sequence can swallow the tap's touchend.
            expect(app._syncAllInputModes).not.toHaveBeenCalled();
            el.dispatchEvent(touchEvent('touchend'));
            expect(entry.term.focus).toHaveBeenCalledOnce();
            expect(app._syncAllInputModes).toHaveBeenCalled();

            pointer('pointerdown');
            el.dispatchEvent(touchEvent('touchstart'));
            vi.advanceTimersByTime(800);
            pointer('pointerup');
            el.dispatchEvent(touchEvent('touchend'));
            expect(entry.term.hasSelection()).toBe(true);
            expect(document.getElementById('terminalSelectionCopy')).toBeTruthy();
        } finally {
            el.dispatchEvent(touchEvent('touchcancel'));
        }
    });

    it('vetoes a tap-length release: the press-built selection and menu are torn down', () => {
        const { app, entry, el } = makeSelectionMenuHarness();

        // The finger happens to stay down past the 500ms gate: the press
        // fires and pops the menu while the finger is still down.
        el.dispatchEvent(touchEvent('touchstart'));
        vi.advanceTimersByTime(500);
        expect(document.getElementById('terminalSelectionCopy')).toBeTruthy();

        // The tap rhythm releases 80ms later — inside the tap band. The
        // veto undoes the press and re-owns the gesture as a plain tap.
        vi.advanceTimersByTime(80);
        const end = touchEvent('touchend');
        el.dispatchEvent(end);
        expect(entry.term.clearSelection).toHaveBeenCalled();
        expect(entry._selectionRange).toBe(null);
        expect(document.getElementById('terminalSelectionCopy')).toBe(null);
        expect(app._longPressSelecting).toBe(false);
        expect(entry.longPressSelectionDrag).toBe(false);
        // Plain-tap re-own: the touch stream is not cancelled and the
        // tap-to-focus branch ran.
        expect(end.defaultPrevented).toBe(false);
        expect(entry.term.focus).toHaveBeenCalled();
    });

    it('vetoes a slow-start drag by travelled distance when flick-abort never fires', () => {
        const { app, entry, el } = makeSelectionMenuHarness();

        el.dispatchEvent(touchEvent('touchstart'));
        vi.advanceTimersByTime(500);
        expect(document.getElementById('terminalSelectionCopy')).toBeTruthy();

        // Two slow moves (≈0.05px/ms — far under FLICK_ABORT_SPEED) never
        // abort: handle-only arbitration swallows them and the menu stays.
        vi.advanceTimersByTime(100);
        el.dispatchEvent(touchEvent('touchmove', { x: 44, y: 40 }));
        vi.advanceTimersByTime(100);
        el.dispatchEvent(touchEvent('touchmove', { x: 50, y: 40 }));
        expect(document.getElementById('terminalSelectionCopy')).toBeTruthy();

        // The release carries 10px of post-press travel — scroll intent,
        // not selection. The veto tears the press-built UI down, and the
        // release keeps press semantics (no tap-to-focus: a scroll drag
        // must not pop the keyboard).
        el.dispatchEvent(touchEvent('touchend', { x: 50, y: 40 }));
        expect(entry.term.clearSelection).toHaveBeenCalled();
        expect(entry._selectionRange).toBe(null);
        expect(document.getElementById('terminalSelectionCopy')).toBe(null);
        expect(app._longPressSelecting).toBe(false);
        expect(entry.term.focus).not.toHaveBeenCalled();
    });

    it('keeps a real long-press: a settled release past the veto window survives', () => {
        const { app, entry, el } = makeSelectionMenuHarness();

        el.dispatchEvent(touchEvent('touchstart'));
        vi.advanceTimersByTime(500);
        expect(document.getElementById('terminalSelectionCopy')).toBeTruthy();

        // A real long-press holds to read the menu and the haptic: the
        // release lands 300ms after the press fired, no travel — the veto
        // must stay out and the selection UI survives.
        vi.advanceTimersByTime(300);
        const end = touchEvent('touchend');
        el.dispatchEvent(end);
        expect(entry.term.clearSelection).not.toHaveBeenCalled();
        expect(entry._selectionRange).not.toBe(null);
        expect(document.getElementById('terminalSelectionCopy')).toBeTruthy();
        expect(end.defaultPrevented).toBe(true);
    });

    it('keeps the selection when a held finger jitters around the press anchor (WKWebView move stream)', () => {
        const { app, entry, el } = makeSelectionMenuHarness();

        el.dispatchEvent(touchEvent('touchstart'));
        vi.advanceTimersByTime(500);
        expect(document.getElementById('terminalSelectionCopy')).toBeTruthy();

        // Field report (omtn-iPad, omta 3.55.x): long-press selected a word,
        // the release tore menu + highlight straight back down, "often".
        // WKWebView streams touchmoves for a held-still finger (capacitive
        // centroid wobble, ~a frame apart): each sample strays <=1.7px from
        // the anchor, but the summed |Δ| path crosses 6px within a few
        // hundred ms — the old path-length travel gate read that as scroll
        // intent and vetoed nearly every release. Displacement around the
        // anchor must not count as travel.
        const wobble = [
            [40.8, 40.0], [39.4, 40.6], [41.0, 39.5], [39.2, 40.9],
            [40.6, 39.3], [41.2, 40.8], [39.5, 41.0], [40.9, 39.2],
        ];
        for (const [x, y] of wobble) {
            el.dispatchEvent(touchEvent('touchmove', { x, y }));
            vi.advanceTimersByTime(30);
        }
        // 8 samples * ~2px path ≈ 16px summed, ~1.7px max displacement, and
        // the release lands 240ms+ after the press fired — a settled hold.
        el.dispatchEvent(touchEvent('touchend', { x: 40.5, y: 40.3 }));
        expect(entry.term.clearSelection).not.toHaveBeenCalled();
        expect(entry._selectionRange).not.toBe(null);
        expect(document.getElementById('terminalSelectionCopy')).toBeTruthy();
        expect(app._longPressSelecting).toBe(false);
    });

    it('still vetoes an excursion past 6px that returns to the anchor before release', () => {
        const { entry, el } = makeSelectionMenuHarness();

        el.dispatchEvent(touchEvent('touchstart'));
        vi.advanceTimersByTime(500);
        expect(document.getElementById('terminalSelectionCopy')).toBeTruthy();

        // Slow drift 10px away (no flick-abort speed), then back onto the
        // anchor: the release position reads <6px, so only the REMEMBERED
        // max displacement can carry the travel verdict — the sample must
        // not decay back toward the anchor.
        vi.advanceTimersByTime(100);
        el.dispatchEvent(touchEvent('touchmove', { x: 50, y: 40 }));
        vi.advanceTimersByTime(100);
        el.dispatchEvent(touchEvent('touchmove', { x: 40, y: 40 }));
        el.dispatchEvent(touchEvent('touchend', { x: 40, y: 40 }));
        expect(entry.term.clearSelection).toHaveBeenCalled();
        expect(entry._selectionRange).toBe(null);
        expect(document.getElementById('terminalSelectionCopy')).toBe(null);
    });

    it('does not tap-band-veto a touchcancel: a system interrupt is not a release', () => {
        const { entry, el } = makeSelectionMenuHarness();

        el.dispatchEvent(touchEvent('touchstart'));
        vi.advanceTimersByTime(500);
        expect(document.getElementById('terminalSelectionCopy')).toBeTruthy();

        // The WebView takes the touch over (its own long-press callout /
        // gesture recognizer) and cancels the stream 80ms after the press
        // fired — inside the tap band. The finger never left the glass, so
        // "released before reading the menu" is not provable; the selection
        // must survive (codex review P2, 2026-11-14).
        vi.advanceTimersByTime(80);
        el.dispatchEvent(touchEvent('touchcancel'));
        expect(entry.term.clearSelection).not.toHaveBeenCalled();
        expect(entry._selectionRange).not.toBe(null);
        expect(document.getElementById('terminalSelectionCopy')).toBeTruthy();
    });

    it('never vetoes non-overlay drag-to-extend: a travelled release is the selection', () => {
        const { app, entry, el } = makeSelectionMenuHarness();
        app._shellInfo = { mobile_shell: false, platform: 'linux' };

        // Desktop/touch-browser gesture: press fires, the drag extends the
        // selection directly (no handles), and the travelled release IS the
        // deliberate selection.
        el.dispatchEvent(touchEvent('touchstart'));
        vi.advanceTimersByTime(500);
        expect(entry.term.select).toHaveBeenCalled();
        vi.advanceTimersByTime(100);
        el.dispatchEvent(touchEvent('touchmove', { x: 90, y: 40 }));
        el.dispatchEvent(touchEvent('touchend', { x: 90, y: 40 }));
        expect(entry.term.clearSelection).not.toHaveBeenCalled();
        expect(entry._selectionRange).not.toBe(null);
        expect(app._longPressSelecting).toBe(false);
    });
});

describe('WebView-synthesized mouse events must not reach xterm selection', () => {
    // A synthetic mousedown can arm xterm drag selection before the scroll shim
    // takes over. Fullscreen TUIs with mouse tracking still need single taps.
    function armXtermMultiClickListener(el) {
        let sawMultiClick = false;
        el.addEventListener('mousedown', (e) => {
            if ((e.detail || 0) >= 2) sawMultiClick = true;
        });
        return () => sawMultiClick;
    }
    // Any mousedown that survived the el-capture swallow reaches this
    // bubble-phase listener on the term area.
    function armXtermMouseDownSpy(el) {
        let saw = 0;
        el.addEventListener('mousedown', () => { saw += 1; });
        return () => saw;
    }

    it('swallows the synthesized multi-click after a quick double tap', () => {
        const { entry, el } = makeSelectionMenuHarness();
        const sawMultiClick = armXtermMultiClickListener(el);
        const inner = el.querySelector('textarea');

        // Quick double tap: both taps land far under the 500ms press, so no
        // haptic and no selection of ours — then the synthesized taps arrive.
        el.dispatchEvent(touchEvent('touchstart'));
        el.dispatchEvent(touchEvent('touchend'));
        const first = new MouseEvent('mousedown', { bubbles: true, cancelable: true, detail: 1 });
        inner.dispatchEvent(first);
        expect(first.defaultPrevented).toBe(true);    // swallowed (detail 1 too)
        el.dispatchEvent(touchEvent('touchstart'));
        el.dispatchEvent(touchEvent('touchend'));
        const second = new MouseEvent('mousedown', { bubbles: true, cancelable: true, detail: 2 });
        inner.dispatchEvent(second);
        expect(second.defaultPrevented).toBe(true);
        expect(sawMultiClick()).toBe(false);
        // Neither xterm's double-click path nor our own selected anything.
        expect(entry.term.select).not.toHaveBeenCalled();
        expect(entry.term.hasSelection()).toBe(false);
        // Both plain taps re-focused the helper textarea (tap-to-type).
        expect(entry.term.focus).toHaveBeenCalledTimes(2);
    });

    it('swallows the synthesized drag start (detail 1) that arms xterm drag-select', () => {
        const { entry, el } = makeSelectionMenuHarness();
        const sawMouseDown = armXtermMouseDownSpy(el);
        const inner = el.querySelector('textarea');

        // A slow scroll drag: the moves stay under the 6px slop, so the
        // gesture never scrolled and endSelectionGesture stands down WITHOUT
        // tap-focus (it was a drag, not a tap) — but the WebView still
        // synthesizes the mouse sequence for it. The mousedown must never
        // reach xterm, or the trailing mousemoves draw the stray highlight.
        el.dispatchEvent(touchEvent('touchstart'));
        el.dispatchEvent(touchEvent('touchmove', { x: 43, y: 43 }));
        el.dispatchEvent(touchEvent('touchmove', { x: 45, y: 45 }));
        expect(entry.term.focus).not.toHaveBeenCalled();   // drag ≠ tap
        el.dispatchEvent(touchEvent('touchend'));
        expect(entry.term.focus).not.toHaveBeenCalled();
        const down = new MouseEvent('mousedown', { bubbles: true, cancelable: true, detail: 1 });
        inner.dispatchEvent(down);
        expect(down.defaultPrevented).toBe(true);
        expect(sawMouseDown()).toBe(0);
        // No selection of ours either — this gesture never pressed.
        expect(entry.term.select).not.toHaveBeenCalled();
        expect(entry.term.hasSelection()).toBe(false);
    });

    it('keeps detail-1 synthesized mouse flowing while mouse tracking is on', () => {
        const { entry, el } = makeSelectionMenuHarness();
        entry.term.modes = { mouseTrackingMode: 'drag' };
        const sawMouseDown = armXtermMouseDownSpy(el);
        const inner = el.querySelector('textarea');

        el.dispatchEvent(touchEvent('touchstart'));
        el.dispatchEvent(touchEvent('touchend'));
        const down = new MouseEvent('mousedown', { bubbles: true, cancelable: true, detail: 1 });
        inner.dispatchEvent(down);
        // TUI touch input path: untouched (xterm disabled its own selection
        // service in this mode, so there is no stray-highlight risk).
        expect(down.defaultPrevented).toBe(false);
        expect(sawMouseDown()).toBe(1);
        // And the tap-focus takeover stays off in pass-through mode: the
        // synthesized mousedown (not our touch stream) owns focus there.
        expect(entry.term.focus).not.toHaveBeenCalled();
    });

    it('lets a real mouse multi-click through once the touch window closed', () => {
        const { el } = makeSelectionMenuHarness();
        const sawMultiClick = armXtermMultiClickListener(el);
        const inner = el.querySelector('textarea');

        // jsdom has no sourceCapabilities, so the recent-touchend fallback is
        // the live test: past its 400ms window the mousedown is not a touch
        // synthesis and must reach xterm unchanged.
        el.dispatchEvent(touchEvent('touchstart'));
        el.dispatchEvent(touchEvent('touchend'));
        vi.advanceTimersByTime(500);
        const real = new MouseEvent('mousedown', { bubbles: true, cancelable: true, detail: 2 });
        inner.dispatchEvent(real);
        expect(real.defaultPrevented).toBe(false);
        expect(sawMultiClick()).toBe(true);
    });
});

describe('long-press selection gesture contract (source invariants)', () => {
    it('waits 500ms before firing the press — quick scroll starts cannot arm it', () => {
        // Anchored to the pressTimer registration so unrelated timers in
        // terminal.js cannot satisfy (or false-fail) the check.
        expect(terminalSrc).toMatch(/pressTimer = setTimeout\([\s\S]*?\}, 500\);/);
        expect(terminalSrc).not.toMatch(/pressTimer = setTimeout\([\s\S]*?\}, 400\);/);
    });

    it('cancels the press at the shim scroll threshold, not above it', () => {
        // The Android touch-scroll shim engages at 6px; the press-cancel slop
        // must be <= that or a slow drift scrolls AND fires the selection.
        expect(terminalSrc).toMatch(/Math\.hypot\(dx, dy\) >= 6\) standDownPendingPress\(\);/);
        expect(runtimeSrc).toMatch(/const threshold = 6;/);
        // Both sides must keep the sync note so a future tweak preserves it.
        expect(runtimeSrc).toMatch(/Keep in sync with the long-press cancel slop/);
        expect(terminalSrc).toMatch(/matches the mobile touch-scroll shim's engagement/);
        // The cancel body is factored into standDownPendingPress (also fired
        // by the shim's onGestureEngage — the shim's document-capture
        // stopPropagation severs this el-level path, so it must run the same
        // teardown through the entry handle). It must still stand the
        // touchstart soft-input arming down, or a scroll gesture would keep
        // the textarea inputmode-blocked, and a fired press (dragging) owns
        // its own end paths.
        expect(terminalSrc).toMatch(/const standDownPendingPress = \(\) => \{[\s\S]{0,80}if \(dragging\) return;[\s\S]{0,40}cancelTimer\(\);\s*\n\s*movedBeyondSlop = true;[\s\S]{0,120}this\._longPressSelecting = false;\s*\n\s*this\._syncAllInputModes\?\.\(\);\s*\n\s*\};\s*\n\s*entry\.cancelPendingLongPress = standDownPendingPress;/);
        expect(runtimeSrc).toMatch(/onGestureEngage\?\.\(\)/);
    });

    it('never lets a term-area drag adjust an overlay-mode selection (handles only)', () => {
        // The press timer opens the menu with the selection, and the capture
        // touchmove swallows the gesture in overlay mode — a drag never
        // reshapes the selection; visible drag handles are the only
        // adjustment tool. The swallow is speed-sampled first so a
        // slow-start scroll can still flee (flick-abort, see below).
        const captureIdx = terminalSrc.indexOf('}, { capture: true, passive: false });');
        expect(captureIdx).toBeGreaterThan(0);
        const handlerSrc = terminalSrc.slice(
            terminalSrc.lastIndexOf("el.addEventListener('touchmove'", captureIdx),
            captureIdx,
        );
        expect(handlerSrc).toContain('if (selectionOverlayActive() && dragging)');
        expect(handlerSrc).toContain('e.stopPropagation()');
        expect(handlerSrc).toContain('e.preventDefault()');
        // Non-overlay browsers (no handles) keep the finger as the tool.
        expect(handlerSrc).toContain('extendSelectionTo');
        // Selection adjustment lives exclusively in the handle drag handler.
        const dragIdx = terminalSrc.indexOf('_setupSelectionHandleDrag(entry, handle, endName)');
        const dragBody = terminalSrc.slice(dragIdx, terminalSrc.indexOf('_showTerminalSelectionOverlay', dragIdx));
        expect(dragBody).toContain('setEnd(boundary)');
        // Flick-abort arbitration: the 3.52.12 handle-only rework dropped it
        // and slow-start scrolls were hijacked into selection mode with no
        // escape until the finger lifted (regression of the 3.50.8 fix).
        // It must survive future reworks of this handler.
        expect(terminalSrc).toContain('FLICK_ABORT_SPEED');
        expect(terminalSrc).toContain('abortLongPressSelection');
        expect(runtimeSrc).toContain('rebegin: (y) => {');
    });

    it('opens the copy menu when the press establishes the selection', () => {
        // Menu-on-release stranded the selection whenever the WebView did not
        // deliver that touchend after its own long-press takeover — the user
        // had to drag a handle just to get a menu. The show itself goes
        // through _settleImeThenShowSelectionUi (IME-close settle, below).
        const pressIdx = terminalSrc.indexOf('try { navigator.vibrate?.(15); } catch {}');
        const menuIdx = terminalSrc.indexOf(
            'this._settleImeThenShowSelectionUi(entry, { x: startX, y: startY });',
        );
        expect(pressIdx).toBeGreaterThan(0);
        expect(menuIdx).toBeGreaterThan(pressIdx);
        const endIdx = terminalSrc.indexOf('const endSelectionGesture = (e) => {');
        expect(menuIdx).toBeLessThan(endIdx);
    });

    it('arms the release guard for every overlay-mode press, bail-outs included', () => {
        // The timer can return early (blank line/word, failed
        // cell mapping) and the WebView may then deliver the release only as
        // a synthesized mouse tap. Without the guard at the TOP of the timer,
        // those paths wedge _longPressSelecting (and the dismiss listeners
        // and the input mode) for the rest of the session.
        const timerIdx = terminalSrc.indexOf('pressTimer = setTimeout(() => {');
        const guardIdx = terminalSrc.indexOf('if (overlayMode()) installReleaseGuard();', timerIdx);
        expect(guardIdx).toBeGreaterThan(timerIdx);
        expect(guardIdx).toBeLessThan(terminalSrc.indexOf('const point = touchToSelectionPoint(term, startX, startY);', timerIdx));
        // The extra guard is only for path selection outside the shell overlay.
        const successIdx = terminalSrc.indexOf('this._settleImeThenShowSelectionUi(entry, { x: startX, y: startY });');
        const between = terminalSrc.slice(terminalSrc.indexOf('\n', guardIdx), successIdx);
        expect(between.match(/.*installReleaseGuard\(\);/g)?.map(line => line.trim()))
            .toEqual(['if (pathSelection && !overlayMode()) installReleaseGuard();']);
    });

    it('guards the gesture release against the swallowed-touchend world', () => {
        // After the WebView's long-press takeover the release can arrive as a
        // fully synthesized mouse tap (mousedown→mouseup→click) with no
        // touchend at all: xterm's mousedown clears the selection and the
        // click tears the menu down. The guard consumes the sequence at
        // document-capture and finishes the gesture; the closer stands down
        // while the gesture is live.
        const guardIdx = terminalSrc.indexOf('const installReleaseGuard = () => {');
        expect(guardIdx).toBeGreaterThan(0);
        const guardBody = terminalSrc.slice(guardIdx, terminalSrc.indexOf('el.addEventListener(\'touchstart\'', guardIdx));
        for (const type of ['touchstart', 'touchend', 'touchcancel', 'mousedown', 'mouseup', 'click']) {
            expect(guardBody).toContain(`'${type}'`);
        }
        expect(guardBody).toContain('e.stopImmediatePropagation()');
        expect(guardBody).toContain('entry._selectionHandleDragging === true');
        expect(guardBody).toContain("e.type === 'touchstart'");
        expect(guardBody).toContain('e.touches.length === 1');
        expect(guardBody).toContain('releaseGuardDeadline = setTimeout');
        expect(guardBody).toContain('}, 10000)');
        expect(terminalSrc.indexOf('installReleaseGuard();')).toBeGreaterThan(0);
        // endSelectionGesture must retire the guard so a later plain tap is
        // never swallowed.
        const endIdx = terminalSrc.indexOf('const endSelectionGesture = (e) => {');
        const endBody = terminalSrc.slice(endIdx, terminalSrc.indexOf('};', endIdx));
        expect(endBody).toContain('removeReleaseGuard()');
        // The overlay closer treats gesture-live events as non-dismissals.
        const closerIdx = terminalSrc.indexOf('const closer = (e) => {');
        const closerBody = terminalSrc.slice(closerIdx, terminalSrc.indexOf('this._terminalSelectionOverlayCloser = closer;'));
        expect(closerBody).toContain('this._longPressSelecting === true');
    });

    it('never strands a live selection: touchend and touchcancel share one ending', () => {
        expect(terminalSrc).toContain('const endSelectionGesture = (e) => {');
        expect(terminalSrc).toContain("el.addEventListener('touchend', endSelectionGesture, { passive: false })");
        expect(terminalSrc).toContain("el.addEventListener('touchcancel', endSelectionGesture, { passive: false })");
        // The overlay must key on the live selection, not on `wasDragging`:
        // a stray second finger reset that flag and left no way to dismiss.
        expect(terminalSrc).not.toMatch(/const wasDragging/);
        const endIdx = terminalSrc.indexOf('const endSelectionGesture = (e) => {');
        const endBody = terminalSrc.slice(endIdx, terminalSrc.indexOf('};', endIdx));
        expect(endBody).toContain('term.hasSelection()');
        expect(endBody).toContain('_showTerminalSelectionOverlay(entry');
        // Release must not rebuild a menu the press already opened, and must
        // cancel the event so the WebView does not synthesize mousedown/click
        // (xterm's mousedown clears the selection; the click races the menu
        // closer's setTimeout(0) registration).
        expect(endBody).toContain('e.preventDefault()');
        expect(endBody).toContain('menu.dataset.session === entry.sessionId');
    });

    it('does not start a selection on a visually blank line', () => {
        expect(terminalSrc).toMatch(/if \(!lineText \|\| !lineText\.trim\(\)\) return;/);
        // Guard runs before selecting a word or a path.
        const guardIdx = terminalSrc.indexOf('if (!lineText || !lineText.trim()) return;');
        expect(terminalSrc.indexOf('if (!pathMatch && !selectionEnabled()) return;')).toBeLessThan(guardIdx);
        expect(guardIdx).toBeLessThan(terminalSrc.indexOf('walkWordBounds(lineText, strIdx);'));
    });

    it('tears the selection down when it has no copyable text', () => {
        const showIdx = terminalSrc.indexOf('\n    _showTerminalSelectionOverlay(');
        const body = terminalSrc.slice(showIdx, terminalSrc.indexOf('const menu', showIdx));
        expect(body).toMatch(/if \(!text\) \{/);
        // The clear must be explicit at the source entry: the empty-text
        // selection had nothing to dismiss it with once the menu bailed.
        expect(body).toContain('entry._selectionRange = null');
        expect(body).toContain('term.clearSelection()');
        expect(body).toContain('this._hideTerminalSelectionOverlay();');
        expect(body).toContain('return;');
    });

    it('stands down while a drag handle is mid-adjustment', () => {
        expect(terminalSrc).toContain('if (entry._selectionHandleDragging === true) return;');
        // The flag must be managed by the handle drag lifecycle.
        expect(terminalSrc).toContain('entry._selectionHandleDragging = true');
        expect(terminalSrc).toContain('entry._selectionHandleDragging = false');
        // ...and cannot outlive the handles: removing them clears it, so a
        // handle torn down mid-adjustment (closer path) cannot wedge the
        // stand-down forever if its touchend never arrives.
        const rmIdx = terminalSrc.indexOf('_removeSelectionHandles() {');
        const rmBody = terminalSrc.slice(rmIdx, terminalSrc.indexOf('}', terminalSrc.indexOf('h.remove()', rmIdx)));
        expect(rmBody).toContain('_selectionHandleDragging = false');
    });

    it('does not leak superseded overlay closers onto document', () => {
        expect(terminalSrc).toContain('if (this._terminalSelectionOverlayCloser !== closer) return;');
    });

    it('arms soft-input suppression at touchstart, before the WebView can focus the textarea', () => {
        // The WebView's own long-press takeover (and the mouse tap it
        // synthesizes) can focus the helper textarea before the 500ms timer
        // fires; with inputmode still editable that popped the IME mid-press,
        // panning/resizing the viewport and scrambling the selection. The
        // arming must sit in the touchstart handler BEFORE the timer, and the
        // disarm paths (scroll-slop cancel, extra finger) must put it back.
        const tsIdx = terminalSrc.indexOf("el.addEventListener('touchstart', (e) => {", terminalSrc.indexOf('_initLongPressSelection(entry) {'));
        const tsBody = terminalSrc.slice(tsIdx, terminalSrc.indexOf('}, { passive: true });', tsIdx));
        const armIdx = tsBody.indexOf('this._longPressSelecting = true;');
        expect(armIdx).toBeGreaterThan(0);
        expect(armIdx).toBeLessThan(tsBody.indexOf('pressTimer = setTimeout'));
        expect(tsBody.slice(armIdx - 400, armIdx)).toContain('overlayMode()');
        expect(tsBody).toMatch(/this\._longPressSelecting = false;/);
        // The extra-finger disarm must also resync: the arming flipped the
        // textarea attributes, and the boolean alone does not restore them.
        expect(tsBody).toMatch(/if \(!dragging\) \{\s*\n\s*this\._longPressSelecting = false;\s*\n\s*this\._syncAllInputModes\?\.\(\);\s*\n\s*\}/);
        // Arming must NOT gate the touch-scroll shim (scrolling stays live
        // before the press fires): the shim reads longPressSelectionDrag,
        // which only the press timer sets.
        const preTimer = tsBody.slice(0, tsBody.indexOf('pressTimer = setTimeout'));
        expect(preTimer.indexOf('entry.longPressSelectionDrag =')).toBe(-1);
    });

    it('places the selection UI with the IME kept open, un-panning only the caret pan', () => {
        // The 3.52.13 design closed the IME before placing the UI. On the
        // edge-to-edge shell every IME visibility flip changes the term area
        // size (insets terminalBottomGap 0 <-> safeBottom), so the close
        // itself reflowed the live selection away from its handles — and a
        // menu item tapped during the close-animation window landed on the
        // dying IME window (two taps per item). The placement helper must
        // therefore NEVER blur/close the IME: it only undoes the document
        // caret pan, still refuses to resurrect a UI for a dead selection,
        // and stays synchronous so there is no animation window at all.
        const helperIdx = terminalSrc.indexOf('_settleImeThenShowSelectionUi(entry, { x, y }) {');
        expect(helperIdx).toBeGreaterThan(0);
        const body = terminalSrc.slice(helperIdx, terminalSrc.indexOf('    // Copy overlay for overlay-mode long-press selection', helperIdx));
        expect(body).toContain('window.scrollTo(0, 0)');
        expect(body).toContain('entry.term.hasSelection?.() === false');
        expect(body).toContain('!entry._selectionRange');
        expect(body).not.toContain('active.blur()');
        expect(body).not.toContain("window.addEventListener('omt:android-insets'");
        expect(body).not.toContain('_selectionImeSettlePending');
        expect(body).not.toContain('setTimeout(finish, 400)');
        // The async settle flag is gone everywhere — no pre-settle show skip.
        expect(terminalSrc).not.toContain('_selectionImeSettlePending');
    });

    it('clamps the copy menu into the visible band, keyboard included', () => {
        // Edge-to-edge shell: the IME overlays the window and innerHeight
        // does not shrink. The placement math must clamp to the visual
        // viewport (which excludes the IME), falling back to subtracting
        // --omt-ime-bottom when the vv is unavailable.
        const showIdx = terminalSrc.indexOf('\n    _showTerminalSelectionOverlay(');
        const body = terminalSrc.slice(showIdx, terminalSrc.indexOf('menu.style.left', showIdx));
        expect(body).toContain("rootEl.dataset.omtImeVisible === '1'");
        expect(body).toContain('--omt-ime-bottom');
        expect(body).toContain('window.visualViewport');
        expect(body).toContain('vv.pageTop + vv.height');
        expect(body).toContain('visBottom - 8');
        expect(body).toContain('visBottom - menuH - 4');
    });

    it('keeps the copy menu above the drag-handle hit rectangles', () => {
        // The handle container is a 44x56 TRANSPARENT hit rectangle whose
        // touchstart swallows the tap (preventDefault — no click is ever
        // synthesized). A menu strip overlapping it was a dead zone: the
        // first tap armed a handle drag and rebuilt the menu, and only the
        // second tap reached the item. The menu must both paint above the
        // handles (z-index) and clear the full 56px rectangle when placed
        // below the selection.
        const stylesSrc = readSource('styles.css');
        const menuZ = Number(stylesSrc.match(/\.term-sel-menu \{[\s\S]{0,400}?z-index: (\d+)/)?.[1]);
        const handleZ = Number(stylesSrc.match(/\.term-sel-handle \{[\s\S]{0,400}?z-index: (\d+)/)?.[1]);
        expect(Number.isFinite(menuZ)).toBe(true);
        expect(Number.isFinite(handleZ)).toBe(true);
        expect(menuZ).toBeGreaterThan(handleZ);
        const showIdx = terminalSrc.indexOf('\n    _showTerminalSelectionOverlay(');
        const body = terminalSrc.slice(showIdx, terminalSrc.indexOf('menu.style.left', showIdx));
        expect(body).toContain('const HANDLE_ZONE = 56;');
    });

    it('reconciles the selection UI when returning from an external app', () => {
        // Opening a link jumps to the browser; the WebView pause/resume plus
        // the return refit can tear the fixed-position handles/menu down
        // while the xterm selection survives (or leave a stray NATIVE
        // selection with no xterm selection behind it). The return path must
        // restore the UI for a live selection and sweep strays otherwise.
        const recIdx = terminalSrc.indexOf('const reconcileSelectionUi = () => {');
        expect(recIdx).toBeGreaterThan(0);
        const recBody = terminalSrc.slice(recIdx, terminalSrc.indexOf('};', recIdx));
        // Overlay-mode only: desktop dismissals keep the selection by design
        // and must not gain handle restoration.
        expect(recBody).toContain('shouldEnableLongPressSelection');
        // The forget-dismiss path nulls _selectionRange while keeping the
        // xterm selection — the reconcile must rebuild it from the live
        // selection, or exactly the reported state (selection alive, handles
        // gone) stays unrestored.
        expect(recBody).toContain('getSelectionPosition');
        expect(recBody).toContain('_updateSelectionHandles(entry)');
        expect(recBody).toContain('_showTerminalSelectionOverlay(entry, { x: 0, y: 0 })');
        expect(recBody).toContain('_sweepNativeTerminalSelection()');
        expect(recBody).toContain('_hideTerminalSelectionOverlay({ clear: false })');
        // Scheduled on BOTH return paths (visibilitychange + bfcache pageshow).
        // Since gitea #10 both go through resumeAfterLayoutSettles (the iOS
        // foreground resync settles layout BEFORE the refit/repaint/reconcile
        // pass — refitting into a stale pad/clamp would repaint the damage).
        const visIdx = terminalSrc.indexOf("document.addEventListener('visibilitychange', () => {", recIdx);
        const pageshowIdx = terminalSrc.indexOf("window.addEventListener('pageshow', (e) => {");
        const visBody = terminalSrc.slice(visIdx, pageshowIdx);
        expect(visBody).toContain('resumeAfterLayoutSettles()');
        const pageshowBody = terminalSrc.slice(pageshowIdx, terminalSrc.indexOf('orientation', pageshowIdx));
        expect(pageshowBody).toContain('resumeAfterLayoutSettles()');
        const resumeIdx = terminalSrc.indexOf('resumeAfterLayoutSettles = () => {');
        expect(resumeIdx).toBeGreaterThan(0);
        const resumeBody = terminalSrc.slice(resumeIdx, pageshowIdx);
        expect(resumeBody).toContain('reconcileSelectionUi');
        // The sweep also runs on every clearing teardown: a native selection
        // must never outlive the xterm selection it was mistaken for.
        const hideIdx = terminalSrc.indexOf('_hideTerminalSelectionOverlay({ clear = true, forget = false, keepFrozen = false, keepHandles = false } = {}) {');
        const hideBody = terminalSrc.slice(hideIdx, terminalSrc.indexOf('async _copyTerminalSelection', hideIdx));
        expect(hideBody).toContain('if (clear) this._sweepNativeTerminalSelection();');
    });
    it('does not start a selection on a whitespace-only word range', () => {
        // Pressing the blank tail of a short row (walkWordBounds returns
        // strIdx..strIdx+1 past the trimmed end) used to leave handles and a
        // menu over an invisible selection.
        const guardIdx = terminalSrc.indexOf('if (!lineText.slice(start, end).trim()) return;');
        expect(guardIdx).toBeGreaterThan(0);
        const boundsIdx = terminalSrc.indexOf('const { start, end } = pathMatch || walkWordBounds(lineText, strIdx);');
        expect(boundsIdx).toBeGreaterThan(0);
        const cellsIdx = terminalSrc.indexOf('const { startCell, endCell } = line && pathLinks');
        expect(boundsIdx).toBeLessThan(guardIdx);
        expect(guardIdx).toBeLessThan(cellsIdx);
    });

    it('removes the shim listeners with capture:true so dispose actually unregisters', () => {
        const disposeIdx = runtimeSrc.indexOf('dispose: () => {');
        const disposeBody = runtimeSrc.slice(disposeIdx, runtimeSrc.indexOf('},', runtimeSrc.indexOf('touchcancel', disposeIdx)));
        const removals = disposeBody.split('\n').filter((l) => l.includes('removeEventListener'));
        expect(removals.length).toBe(8);
        for (const line of removals) expect(line).toContain('{ capture: true }');
    });
});

describe('selection highlight heal (KB-open long-press, intermittent no-highlight)', () => {
    function withRaf(fn) {
        const original = globalThis.requestAnimationFrame;
        // Run the callback on a microtask and resolve only after it executed,
        // so assertions below observe the heal's effects.
        let fire;
        const done = new Promise((resolve) => { fire = resolve; });
        globalThis.requestAnimationFrame = (cb) => {
            queueMicrotask(() => {
                cb(performance.now());
                fire();
            });
        };
        return Promise.resolve().then(fn).then(() => done).finally(() => {
            globalThis.requestAnimationFrame = original;
        });
    }

    function spawnOverlayMenu() {
        const menu = document.createElement('div');
        menu.id = 'terminalSelectionMenu';
        menu.className = 'term-sel-menu';
        document.body.appendChild(menu);
        return menu;
    }

    it('re-selects the stored range and forces a repaint when the model lost the selection', () => {
        const { app, entry } = makeSelectionMenuHarness({ timed: false });
        const term = entry.term;
        entry._selectionRange = { start: { col: 0, row: 0 }, end: { col: 5, row: 0 } };
        term.hasSelection = vi.fn(() => false);
        term.refresh = vi.fn();
        const menu = spawnOverlayMenu();
        return withRaf(() => {
            app._healTerminalSelectionPaint(entry);
        }).then(() => {
            expect(term.select).toHaveBeenCalledWith(0, 0, 5);
            expect(term.refresh).toHaveBeenCalledWith(0, 23);
            menu.remove();
        });
    });

    it('still repaints when the model kept the selection (renderer-miss shape)', () => {
        const { app, entry } = makeSelectionMenuHarness({ timed: false });
        const term = entry.term;
        entry._selectionRange = { start: { col: 2, row: 1 }, end: { col: 7, row: 1 } };
        // Model intact — only the paint layer missed the update.
        term.hasSelection = vi.fn(() => true);
        term.refresh = vi.fn();
        const menu = spawnOverlayMenu();
        return withRaf(() => {
            app._healTerminalSelectionPaint(entry);
        }).then(() => {
            expect(term.select).not.toHaveBeenCalled();
            expect(term.refresh).toHaveBeenCalledWith(0, 23);
            menu.remove();
        });
    });

    it('is inert without a live overlay or while dragging', () => {
        const { app, entry } = makeSelectionMenuHarness({ timed: false });
        const term = entry.term;
        entry._selectionRange = { start: { col: 0, row: 0 }, end: { col: 5, row: 0 } };
        term.hasSelection = vi.fn(() => false);
        term.select = vi.fn();
        term.refresh = vi.fn();
        const menu = spawnOverlayMenu();
        let rafCalls = 0;
        const original = globalThis.requestAnimationFrame;
        globalThis.requestAnimationFrame = (cb) => {
            rafCalls += 1;
            if (rafCalls <= 2) queueMicrotask(() => cb(performance.now()));
            return 0;
        };
        return Promise.resolve().then(() => {
            // No overlay in the DOM: full no-op (attempt runs, finds nothing).
            menu.remove();
            app._healTerminalSelectionPaint(entry);
            // Overlay up but mid-drag: must not fight the drag.
            spawnOverlayMenu();
            entry._selectionHandleDragging = true;
            app._healTerminalSelectionPaint(entry);
        }).then(() => new Promise((r) => setTimeout(r, 0))).then(() => {
            expect(term.select).not.toHaveBeenCalled();
            expect(term.refresh).not.toHaveBeenCalled();
            globalThis.requestAnimationFrame = original;
            menu.remove();
        });
    });

    it('arms the inset hook even when called mid-press (press-path regression)', () => {
        const { app, entry } = makeSelectionMenuHarness({ timed: false });
        const term = entry.term;
        entry._selectionRange = { start: { col: 0, row: 0 }, end: { col: 5, row: 0 } };
        term.hasSelection = vi.fn(() => false);
        term.select = vi.fn();
        term.refresh = vi.fn();
        const menu = spawnOverlayMenu();
        app._longPressSelecting = true;   // menu shows while the finger is down
        try {
            app._healTerminalSelectionPaint(entry);
            // The whole device failure was this flag staying false.
            expect(app._selectionInsetHealHooked).toBe(true);
            expect(term.select).not.toHaveBeenCalled();
            expect(term.refresh).not.toHaveBeenCalled();
        } finally {
            app._longPressSelecting = false;
            menu.remove();
        }
    });

    it('restores anyway when a swallowed release latches the flag past the budget', () => {
        const { app, entry } = makeSelectionMenuHarness({ timed: false });
        const term = entry.term;
        entry._selectionRange = { start: { col: 0, row: 0 }, end: { col: 5, row: 0 } };
        term.hasSelection = vi.fn(() => false);
        term.select = vi.fn();
        term.refresh = vi.fn();
        const menu = spawnOverlayMenu();
        // The release was swallowed by the WebView's long-press takeover:
        // the flag stays true for the whole chain and NEVER clears.
        app._longPressSelecting = true;
        const original = globalThis.requestAnimationFrame;
        globalThis.requestAnimationFrame = (cb) => {
            Promise.resolve().then(() => cb(performance.now()));
            return 0;
        };
        return Promise.resolve().then(async () => {
            app._healTerminalSelectionPaint(entry);
            await new Promise((r) => setTimeout(r, 0));   // run all frames
            expect(term.select).toHaveBeenCalledWith(0, 0, 5);
            expect(term.refresh).toHaveBeenCalledWith(0, 23);
        }).finally(() => {
            globalThis.requestAnimationFrame = original;
            app._longPressSelecting = false;
            menu.remove();
        });
    });

    it('applies the deferred heal once the gesture ends within the frame budget', () => {
        const { app, entry } = makeSelectionMenuHarness({ timed: false });
        const term = entry.term;
        entry._selectionRange = { start: { col: 0, row: 0 }, end: { col: 5, row: 0 } };
        term.hasSelection = vi.fn(() => false);
        term.select = vi.fn();
        term.refresh = vi.fn();
        const menu = spawnOverlayMenu();
        app._longPressSelecting = true;
        const flushRaf = () => new Promise((resolve) => {
            globalThis.requestAnimationFrame((v) => resolve(v));
        });
        const original = globalThis.requestAnimationFrame;
        globalThis.requestAnimationFrame = (cb) => {
            Promise.resolve().then(() => cb(performance.now()));
            return 0;
        };
        return Promise.resolve().then(async () => {
            app._healTerminalSelectionPaint(entry);   // press-time call
            await flushRaf();                          // busy → retry scheduled
            expect(term.refresh).not.toHaveBeenCalled();
            app._longPressSelecting = false;           // finger lifts
            await flushRaf();                          // retry applies
            expect(term.select).toHaveBeenCalledWith(0, 0, 5);
            expect(term.refresh).toHaveBeenCalledWith(0, 23);
        }).finally(() => {
            globalThis.requestAnimationFrame = original;
            menu.remove();
        });
    });
});

describe('stray selections must never resurrect the selection UI', () => {
    // Field report (omtn-android): "selection appears without a long press,
    // right after attach or on a short tap / horizontal swipe, with no
    // vibration". Chain: a long-press selection whose overlay is dismissed
    // by scrolling kept the bare xterm highlight while dropping overlay
    // ownership (_selectionRange === null). The next touchend — a short tap
    // or a swipe release — hit endSelectionGesture's fallback show and
    // rebuilt the full menu+handles with no press timer and no haptic. The
    // attach refit's resize guard missed the stray because all three of its
    // probes (_selectionRange / handles / menu) were already gone.

    it('scroll-dismiss in the mobile shell clears the selection, not just the menu', () => {
        const { app, entry, el } = makeSelectionMenuHarness();

        openSelectionMenu(el);
        expect(document.getElementById('terminalSelectionCopy')).toBeTruthy();
        expect(entry.term.hasSelection()).toBe(true);

        // The user scrolls the viewport: the el capture scroll closer runs.
        el.dispatchEvent(new Event('scroll'));
        expect(document.getElementById('terminalSelectionCopy')).toBe(null);
        // Mobile shell: the bare highlight must not outlive the menu — it is
        // the stray that resurrected the UI on the next unrelated touch.
        expect(entry.term.hasSelection()).toBe(false);
        expect(app._longPressSelecting).toBe(false);
    });

    it('a stray selection (overlay dismissed with forget) is cleared by the next tap, never re-shown', () => {
        const { app, entry, el } = makeSelectionMenuHarness();

        el.dispatchEvent(touchEvent('touchstart'));
        vi.advanceTimersByTime(500);
        vi.advanceTimersByTime(200); // settle past the release-time veto: a real long-press holds to read the menu
        el.dispatchEvent(touchEvent('touchend'));
        // Simulate any ownership-dropping dismissal that keeps the xterm
        // range (the desktop forget semantics).
        app._hideTerminalSelectionOverlay({ clear: false, forget: true });
        expect(entry.term.hasSelection()).toBe(true);
        expect(entry._selectionRange).toBe(null);

        // A plain short tap (touchstart+touchend, well under the 500ms press).
        el.dispatchEvent(touchEvent('touchstart', { x: 120, y: 90 }));
        el.dispatchEvent(touchEvent('touchend', { x: 120, y: 90 }));
        vi.advanceTimersByTime(300);
        expect(document.getElementById('terminalSelectionCopy')).toBe(null);
        expect(document.querySelector('.term-sel-handle')).toBe(null);
        expect(entry.term.hasSelection()).toBe(false);
    });

    it('the resize/attach refit clears a stray selection in the mobile shell', () => {
        const { app, entry, el } = makeSelectionMenuHarness();

        el.dispatchEvent(touchEvent('touchstart'));
        vi.advanceTimersByTime(500);
        vi.advanceTimersByTime(200); // settle past the release-time veto: a real long-press holds to read the menu
        el.dispatchEvent(touchEvent('touchend'));
        app._hideTerminalSelectionOverlay({ clear: false, forget: true });
        expect(entry.term.hasSelection()).toBe(true);

        // Attach/snapshot-replay refit: the resize guard must catch the
        // stray even though _selectionRange/handles/menu are all gone.
        app._handleTerminalResize(entry);
        expect(entry.term.hasSelection()).toBe(false);
        expect(document.getElementById('terminalSelectionCopy')).toBe(null);
    });

    it('a mid-gesture scroll never tears the live selection UI down', () => {
        const { app, entry, el } = makeSelectionMenuHarness();

        el.dispatchEvent(touchEvent('touchstart'));
        vi.advanceTimersByTime(500);
        // Finger still down (press fired): a scroll event must be ignored.
        expect(app._longPressSelecting).toBe(true);
        el.dispatchEvent(new Event('scroll'));
        expect(document.getElementById('terminalSelectionCopy')).toBeTruthy();
        expect(entry.term.hasSelection()).toBe(true);
    });
});
