// @vitest-environment jsdom
import { readSource } from './helpers/source.js';
import { describe, it, expect, vi } from 'vitest';
import { readFileSync } from 'fs';
import { join } from 'path';
import { createTerminalSessionRuntime } from '../terminal_runtime.js';

// Long-press selection gesture invariants (omtn-android overlay mode).
//
// Incident: scrolling too easily entered selection mode, and a finished
// selection sometimes stranded (handles visible, no copy/cancel overlay),
// forcing the user to re-select just to dismiss. These tests pin the
// gesture-contract fixes in terminal.js + terminal_runtime.js.

const __dirname = import.meta.dirname;
const terminalSrc = readSource('js/terminal.js');
const runtimeSrc = readSource('js/terminal_runtime.js');

function terminalAppClass() {
    return new Function(`return class TestTerminalApp {
        constructor() {
            this.terminals = {};
            this._shellInfo = { mobile_shell: true, platform: 'android', contract_version: 5 };
        }
        ${terminalSrc}
    }`)();
}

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

function makeButtonEl() {
    return { style: {}, setAttribute: vi.fn(), addEventListener: vi.fn(), removeEventListener: vi.fn(), remove: vi.fn() };
}

function makeRuntime() {
    const listeners = {};
    const documentListeners = {};
    const viewport = {
        scrollTop: 500,
        scrollHeight: 1000,
        clientHeight: 300,
        addEventListener: (name, fn) => { listeners[name] = fn; },
        removeEventListener: vi.fn(),
    };
    const term = {
        loadAddon: vi.fn(),
        open: vi.fn(),
        onScroll: vi.fn(() => ({ dispose: vi.fn() })),
        onSelectionChange: vi.fn(() => ({ dispose: vi.fn() })),
        onData: vi.fn(() => ({ dispose: vi.fn() })),
        onResize: vi.fn(() => ({ dispose: vi.fn() })),
        scrollLines: vi.fn(),
        buffer: { active: { viewportY: 0, baseY: 0 } },
    };
    const scrollState = { handleXtermScroll: vi.fn(), handleViewportScroll: vi.fn() };
    const entry = createTerminalSessionRuntime({
        app: { _terminalOptions: () => ({}) },
        sessionId: 'sid',
        deps: {
            TerminalCtor: vi.fn(function () { return term; }),
            FitAddonCtor: vi.fn(function () { return {}; }),
            WebLinksAddonCtor: vi.fn(function () { return {}; }),
            CanvasAddonCtor: null,
            chooseRenderer: vi.fn(() => ({ rendererKind: 'dom-android-chrome', useCanvasAddon: false })),
            createElement: vi.fn((tag) => {
                if (tag === 'button') return makeButtonEl();
                return {
                    style: {},
                    appendChild: vi.fn(),
                    contains: vi.fn(() => true),
                    ownerDocument: {
                        addEventListener: (name, fn) => { documentListeners[name] = fn; },
                        removeEventListener: vi.fn(),
                    },
                    addEventListener: (name, fn) => { listeners[name] = fn; },
                    remove: vi.fn(),
                    querySelector: vi.fn((selector) => selector === '.xterm-viewport' ? viewport : null),
                };
            }),
            terminalRoot: { appendChild: vi.fn() },
            ResizeObserverCtor: vi.fn(function () { return { observe: vi.fn(), disconnect: vi.fn() }; }),
            createScrollState: vi.fn(() => scrollState),
            createScheduler: vi.fn(() => ({ requestFit: vi.fn(), requestResizeObserved: vi.fn() })),
            createSnapshotReplay: vi.fn(() => ({ dispose: vi.fn() })),
            navigatorUserAgent: 'Mozilla/5.0 (Linux; Android 14) AppleWebKit/537.36 Chrome/124.0 Mobile Safari/537.36',
        },
    });
    return { entry, documentListeners, term, scrollState, viewport };
}

function makeSelectionMenuHarness() {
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
        touchToSelectionPoint: (_term, x) => ({ hitCol: 1, boundaryCol: x > 40 ? 9 : 1, row: 0 }),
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
    // Mirrors _afterTerminalRuntimeOpen's real order: the scroll closer and
    // the stray-selection resize guard live in the desktop-menu init.
    app._initDesktopSelectionMenu(entry);
    app._initLongPressSelection(entry);
    return { app, entry, el };
}


const gesturesSrc = readSource('js/gestures_methods.js');
function installReviewShim(revision, entry, platform) {
    const source = readFileSync(join(__dirname, 'snapshots', revision + '-terminal_runtime.js'), 'utf8');
    const install = new Function(source.slice(source.indexOf('function mobileTouchScrollApplies')) + '; return installMobileTouchScroll;')();
    const viewport = document.createElement('div');
    entry.el.appendChild(viewport);
    entry.term.scrollLines = vi.fn();
    return entry.touchScrollShim = install({
        el: entry.el, viewport, term: entry.term,
        userAgent: platform === 'ios' ? 'Mozilla/5.0 (iPhone) AppleWebKit/605.1.15' : 'Mozilla/5.0 (Linux; Android 14) Chrome/124.0',
        isSelectionDragActive: () => entry.longPressSelectionDrag === true,
        // Mirrors the REAL install site (terminal_runtime.js
        // createTerminalEntry): the shim stands the pending long-press down
        // at engage time — its stopPropagation severs the el-level cancel
        // path (codex review P1, 2026-11-10).
        onGestureEngage: () => entry.cancelPendingLongPress?.(),
    });
}
function pointerEvent(type, x, y, id = 1) {
    const event = new Event(type, { bubbles: true, cancelable: true });
    Object.assign(event, { pointerType: 'touch', pointerId: id, clientX: x, clientY: y });
    return event;
}
const cases = [];
for (const revision of ['parent', 'head']) {
    for (const platform of ['android', 'ios']) {
        for (const path of ['touch', 'pointer-and-touch']) cases.push([revision, platform, path]);
    }
}
it.each(cases)('%s %s %s: diagonal scrolling must cancel pending long press', (revision, platform, path) => {
    vi.useFakeTimers();
    document.body.innerHTML = '';
    const { app, entry, el } = makeSelectionMenuHarness();
    app._shellInfo.platform = platform;
    const shim = installReviewShim(revision, entry, platform);
    const target = document.createElement('span');
    el.appendChild(target);
    try {
        if (path === 'pointer-and-touch') target.dispatchEvent(pointerEvent('pointerdown', 40, 100));
        target.dispatchEvent(touchEvent('touchstart', { x: 40, y: 100 }));
        vi.advanceTimersByTime(100);
        if (path === 'pointer-and-touch') target.dispatchEvent(pointerEvent('pointermove', 48, 97));
        const diagonal = touchEvent('touchmove', { x: 48, y: 97 });
        target.dispatchEvent(diagonal);
        vi.advanceTimersByTime(100);
        if (path === 'pointer-and-touch') target.dispatchEvent(pointerEvent('pointermove', 60, 60));
        target.dispatchEvent(touchEvent('touchmove', { x: 60, y: 60 }));
        vi.advanceTimersByTime(301);
        console.log(JSON.stringify({revision, platform, path, diagonalPrevented: diagonal.defaultPrevented, scrollCalls: entry.term.scrollLines.mock.calls, selectionCalls: entry.term.select.mock.calls.length, selectionActive: entry.longPressSelectionDrag === true}));
        expect(entry.term.scrollLines).toHaveBeenCalled();
        expect(entry.term.select).not.toHaveBeenCalled();
    } finally {
        shim.dispose();
        target.dispatchEvent(touchEvent('touchend', { x: 60, y: 60 }));
        app._hideTerminalSelectionOverlay();
        vi.clearAllTimers();
        vi.useRealTimers();
    }
});
it.each(['parent', 'head'])('%s: stationary/sub-6px long press survives', revision => {
    vi.useFakeTimers();
    document.body.innerHTML = '';
    const { app, entry, el } = makeSelectionMenuHarness();
    const shim = installReviewShim(revision, entry, 'ios');
    try {
        el.dispatchEvent(pointerEvent('pointerdown', 40, 100));
        el.dispatchEvent(touchEvent('touchstart', {x: 40, y: 100}));
        vi.advanceTimersByTime(100);
        el.dispatchEvent(pointerEvent('pointermove', 43, 104));
        const move = touchEvent('touchmove', {x: 43, y: 104});
        el.dispatchEvent(move);
        vi.advanceTimersByTime(400);
        expect(move.defaultPrevented).toBe(false);
        expect(entry.term.select).toHaveBeenCalledTimes(1);
        expect(entry.term.scrollLines).not.toHaveBeenCalled();
    } finally {
        shim.dispose();
        el.dispatchEvent(touchEvent('touchend', {x:43, y:104}));
        app._hideTerminalSelectionOverlay();
        vi.clearAllTimers();
        vi.useRealTimers();
    }
});

it.each(['parent', 'head'])('%s: iOS browser long press can extend selection horizontally', revision => {
    vi.useFakeTimers();
    document.body.innerHTML = '';
    const { app, entry, el } = makeSelectionMenuHarness();
    app._shellInfo = null;
    window.__omtLongPress.touchToSelectionPoint = (_term, x) => ({hitCol:1, boundaryCol:x > 40 ? 9 : 1, row:0});
    const shim = installReviewShim(revision, entry, 'ios');
    try {
        el.dispatchEvent(pointerEvent('pointerdown', 40, 100));
        el.dispatchEvent(touchEvent('touchstart', {x:40, y:100}));
        vi.advanceTimersByTime(500);
        expect(entry.term.select).toHaveBeenLastCalledWith(0, 0, 5);
        // Mirror xterm's Viewport touchmove (a DESCENDANT of el: it does
        // viewport.scrollTop += deltaY, which preventDefault cannot stop —
        // only the drag branch's stopPropagation can). codex round-2 P2:
        // without it the text scrolled under the extending selection.
        const xtermViewport = document.createElement('div');
        el.appendChild(xtermViewport);
        let nativeScrollDelta = 0;
        xtermViewport.addEventListener('touchmove', (e) => {
            nativeScrollDelta += 40;
            e.preventDefault();
        });
        // The real finger lands INSIDE the viewport (a descendant of el):
        // dispatch on xtermViewport so its bubble listener is on the
        // propagation path — that is the only shape stopPropagation can cut.
        xtermViewport.dispatchEvent(pointerEvent('pointermove', 80, 100));
        xtermViewport.dispatchEvent(touchEvent('touchmove', {x:80, y:100}));
        console.log(JSON.stringify({revision, nonOverlaySelectionCalls: entry.term.select.mock.calls}));
        expect(entry.term.select).toHaveBeenLastCalledWith(0, 0, 9);
        expect(nativeScrollDelta).toBe(0);
    } finally {
        shim.dispose();
        el.dispatchEvent(touchEvent('touchend', {x:80,y:100}));
        app._hideTerminalSelectionOverlay();
        vi.clearAllTimers();
        vi.useRealTimers();
    }
});
const classifyTwoFinger = new Function(readSource('js/gestures.js') + ';return classifyTwoFinger;')();
it.each(['parent', 'head'])('%s: second finger hands scrolling to container gestures', revision => {
    document.body.innerHTML = '<div id="terminal"><div id="entry"></div></div>';
    const el = document.getElementById('entry');
    const entry = {el, term:{rows:24, options:{}, buffer:{active:{type:'normal'}}}, scrollState:{scrollLines:vi.fn()}};
    const shim = installReviewShim(revision, entry, 'ios');
    const GesturesApp = new Function('return class {' + gesturesSrc + '}')();
    const app = new GesturesApp();
    Object.assign(app, {_readFontSettings:()=>({fontSize:14}), terminals:{s1:entry}, currentSessionId:'s1'});
    window.__omtGestures = {classifyTwoFinger};
    app.initGestures();
    try {
        el.dispatchEvent(pointerEvent('pointerdown',40,100));
        el.dispatchEvent(touchEvent('touchstart',{x:40,y:100}));
        el.dispatchEvent(pointerEvent('pointermove',48,100));
        el.dispatchEvent(touchEvent('touchmove',{x:48,y:100}));
        el.dispatchEvent(pointerEvent('pointerdown',200,100,2));
        el.dispatchEvent(touchEvent('touchstart',{touches:[{clientX:48,clientY:100},{clientX:200,clientY:100}]}));
        el.dispatchEvent(pointerEvent('pointermove',58,50));
        el.dispatchEvent(pointerEvent('pointermove',210,50,2));
        el.dispatchEvent(touchEvent('touchmove',{touches:[{clientX:58,clientY:50},{clientX:210,clientY:50}]}));
        expect(entry.term.scrollLines).not.toHaveBeenCalled();
        expect(entry.scrollState.scrollLines).toHaveBeenCalled();
    } finally { shim.dispose(); }
});
it.each(['parent', 'head'])('%s: rebegin preserves vertical scroll delta with stale last X', revision => {
    document.body.innerHTML = '<div id="entry"></div>';
    const el = document.getElementById('entry');
    const entry = {el, term:{rows:24, buffer:{active:{type:'normal'}}}};
    const shim = installReviewShim(revision, entry, 'ios');
    try {
        el.dispatchEvent(touchEvent('touchstart',{x:40,y:100}));
        entry.longPressSelectionDrag = true;
        el.dispatchEvent(touchEvent('touchmove',{x:100,y:200}));
        entry.longPressSelectionDrag = false;
        shim.rebegin(200);
        const still = touchEvent('touchmove',{x:100,y:200});
        el.dispatchEvent(still);
        console.log(JSON.stringify({revision, rebeginStationaryPrevented:still.defaultPrevented}));
        expect(entry.term.scrollLines).not.toHaveBeenCalled();
        el.dispatchEvent(touchEvent('touchmove',{x:100,y:160}));
        expect(entry.term.scrollLines).toHaveBeenCalledWith(2);
    } finally { shim.dispose(); }
});
