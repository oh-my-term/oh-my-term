import { describe, it, expect, vi } from 'vitest';
import { readSource } from './helpers/source.js';
import { touchRuntime } from './helpers/touch_runtime.js';

const iPad = 'Mozilla/5.0 (iPad; CPU OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Mobile/15E148';
const terminalSrc = readSource('js/terminal.js');
const runtimeSrc = readSource('js/terminal_runtime.js');
const gesturesSrc = readSource('js/gestures_methods.js');

describe('Mobile one-finger terminal scroll (Android Chrome + iOS touch)', () => {
    it('installs a one-finger Android Chrome shim that drives xterm scroll lines', () => {
        const combined = terminalSrc + '\n' + runtimeSrc;
        expect(combined).not.toMatch(/touchTarget\s*=\s*document/);
        expect(combined).not.toMatch(/forceRepaint\s*\(\s*\)/);
        expect(combined).toMatch(/installMobileTouchScroll/);
        expect(combined).toMatch(/eventTarget\.addEventListener/);
        expect(combined).toMatch(/term\.scrollLines\(lines\)/);
        expect(combined).toMatch(/viewport\.scrollTop\s*=\s*nextScrollTop/);
    });

    it('keeps two-finger gesture scroll explicit', () => {
        expect(gesturesSrc).toMatch(/touches\.length\s*!==\s*2/);
        expect(gesturesSrc).toMatch(/scrollState\.scrollLines|scrollLines/);
    });

    it('scrolls xterm for Android Chrome one-finger touch drag', () => {
        const { app, entry, documentListeners, term, scrollState, viewport, viewportListeners } =
            touchRuntime({ followOnScroll: true });

        documentListeners.touchstart?.({
            touches: [{ clientX: 1, clientY: 2 }],
            target: {},
        });
        const smallMove = {
            touches: [{ clientX: 1, clientY: 5 }],
            target: {},
            preventDefault: vi.fn(),
        };
        documentListeners.touchmove?.(smallMove);
        expect(smallMove.preventDefault).not.toHaveBeenCalled();

        const dragMove = {
            touches: [{ clientX: 1, clientY: 32 }],
            target: {},
            preventDefault: vi.fn(),
        };
        documentListeners.touchmove?.(dragMove);

        expect(viewport.scrollTop).toBe(500);
        expect(term.scrollLines).toHaveBeenCalledWith(-1);
        expect(dragMove.preventDefault).toHaveBeenCalled();
        expect(scrollState.handleXtermScroll).toHaveBeenCalledWith(term);
        expect(scrollState.handleViewportScroll).not.toHaveBeenCalled();
        expect(viewportListeners.scroll).toBeTypeOf('function');
        expect(app._scheduleTerminalBottomReconcile).toHaveBeenCalledWith(entry, null, true);
    });

    it('engages the shim on CUMULATIVE drag distance so preventDefault precedes the slop', () => {
        // Cancel the drag before Chromium's ~8px slop can trigger mouse selection.
        const { documentListeners, term, scrollState } = touchRuntime();
        documentListeners.touchstart?.({ touches: [{ clientX: 1, clientY: 100 }], target: {} });
        // Slow drag, 2px per event: never a ≥6px single-event delta.
        for (let y = 102; y <= 120; y += 2) {
            const move = { touches: [{ clientX: 1, clientY: y }], target: {}, preventDefault: vi.fn() };
            documentListeners.touchmove?.(move);
            if (y < 106) {
                expect(move.preventDefault).not.toHaveBeenCalled();
            } else {
                expect(move.preventDefault, 'cumulative drag ' + (y - 100)).toHaveBeenCalled();
            }
        }
        expect(term.scrollLines).toHaveBeenCalledWith(-1);
        expect(scrollState.handleXtermScroll).toHaveBeenCalledWith(term);
    });

    it('also scrolls xterm from Android Chrome touch pointer events', () => {
        const { documentListeners, viewport, term, scrollState } = touchRuntime();
        documentListeners.pointerdown?.({ pointerType: 'touch', pointerId: 7, clientY: 100, target: {} });
        const move = { pointerType: 'touch', pointerId: 7, clientY: 130, target: {}, preventDefault: vi.fn() };
        documentListeners.pointermove?.(move);

        expect(viewport.scrollTop).toBe(500);
        expect(move.preventDefault).toHaveBeenCalled();
        expect(term.scrollLines).toHaveBeenCalledWith(-1);
        expect(scrollState.handleXtermScroll).toHaveBeenCalledWith(term);
        expect(scrollState.handleViewportScroll).not.toHaveBeenCalled();
    });

    it('routes alternate-buffer one-finger drags through xterm wheel handling', () => {
        const wheelEvents = [];
        class TestWheelEvent {
            static DOM_DELTA_LINE = 1;

            constructor(type, init) {
                this.type = type;
                Object.assign(this, init);
            }
        }
        const termElement = {
            ownerDocument: { defaultView: { WheelEvent: TestWheelEvent } },
            dispatchEvent: vi.fn((event) => {
                wheelEvents.push(event);
                return true;
            }),
        };
        const { documentListeners, term, entry } = touchRuntime({ alternateScreen: termElement });

        documentListeners.touchstart?.({
            touches: [{ clientX: 44, clientY: 100 }],
            target: {},
        });
        documentListeners.touchmove?.({
            touches: [{ clientX: 55, clientY: 130 }],
            target: {},
            preventDefault: vi.fn(),
        });

        expect(term.scrollLines).not.toHaveBeenCalled();
        expect(termElement.dispatchEvent).toHaveBeenCalledTimes(1);
        expect(wheelEvents[0]).toMatchObject({
            type: 'wheel',
            bubbles: true,
            cancelable: true,
            deltaY: -1,
            deltaMode: TestWheelEvent.DOM_DELTA_LINE,
            clientX: 55,
            clientY: 130,
        });

        documentListeners.touchend?.({ changedTouches: [{ clientY: 130 }] });
        entry.longPressSelectionDrag = true;
        documentListeners.touchstart?.({
            touches: [{ clientX: 55, clientY: 130 }],
            target: {},
        });
        documentListeners.touchmove?.({
            touches: [{ clientX: 55, clientY: 160 }],
            target: {},
            preventDefault: vi.fn(),
        });
        expect(termElement.dispatchEvent).toHaveBeenCalledTimes(1);
    });

    it('yields to an overlay-mode selection drag instead of scrolling (touch + pointer)', () => {
        const { documentListeners, term, viewport, entry, scrollState } = touchRuntime();

        // Long-press selection drag active: neither touch nor pointer moves scroll.
        entry.longPressSelectionDrag = true;
        documentListeners.touchstart?.({
            touches: [{ clientX: 1, clientY: 2 }],
            target: {},
        });
        const touchMove = {
            touches: [{ clientX: 1, clientY: 32 }],
            target: {},
            preventDefault: vi.fn(),
        };
        documentListeners.touchmove?.(touchMove);
        documentListeners.pointerdown?.({ pointerType: 'touch', pointerId: 7, clientY: 100, target: {} });
        const pointerMove = { pointerType: 'touch', pointerId: 7, clientY: 140, target: {}, preventDefault: vi.fn() };
        documentListeners.pointermove?.(pointerMove);

        expect(term.scrollLines).not.toHaveBeenCalled();
        expect(touchMove.preventDefault).not.toHaveBeenCalled();
        expect(pointerMove.preventDefault).not.toHaveBeenCalled();
        expect(scrollState.handleXtermScroll).not.toHaveBeenCalled();
        expect(viewport.scrollTop).toBe(500);

        // Drag over: normal one-finger scrolling resumes on the next gesture.
        entry.longPressSelectionDrag = false;
        documentListeners.touchstart?.({
            touches: [{ clientX: 1, clientY: 2 }],
            target: {},
        });
        documentListeners.touchmove?.({
            touches: [{ clientX: 1, clientY: 32 }],
            target: {},
            preventDefault: vi.fn(),
        });
        expect(term.scrollLines).toHaveBeenCalled();
    });

    it('gates the shim: Apple touch UAs install, pointer-only Macs and Android Firefox do not', () => {
        const iPhone = 'Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Mobile/15E148';
        const mac = 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Safari/605.1.15';
        const firefox = 'Mozilla/5.0 (Android 14; Mobile; rv:130.0) Gecko/130.0 Firefox/130.0';
        for (const [userAgent, maxTouchPoints, enabled] of [
            [iPhone, 5, true],
            [iPad, 5, true],
            [mac, 5, true], // iPad requesting the desktop site
            [mac, 0, false],
            [firefox, 5, false],
        ]) {
            const { documentListeners, term, entry } = touchRuntime({ userAgent, maxTouchPoints });
            documentListeners.touchstart?.({ touches: [{ clientX: 1, clientY: 100 }], target: {} });
            documentListeners.touchmove?.({
                touches: [{ clientX: 1, clientY: 130 }], target: {}, preventDefault: vi.fn(),
            });
            if (enabled) {
                expect(term.scrollLines, userAgent).toHaveBeenCalled();
            } else {
                expect(term.scrollLines, userAgent).not.toHaveBeenCalled();
                expect(entry.touchScrollShim, userAgent).toBeUndefined();
            }
        }
    });

    it('scrolls xterm for a one-finger drag on an iPad WKWebView UA', () => {
        const { documentListeners, term, scrollState } = touchRuntime({
            userAgent: iPad, maxTouchPoints: 5, followOnScroll: true,
        });

        documentListeners.touchstart?.({ touches: [{ clientX: 1, clientY: 2 }], target: {} });
        const dragMove = {
            touches: [{ clientX: 1, clientY: 32 }], target: {},
            preventDefault: vi.fn(), stopPropagation: vi.fn(),
        };
        // Below the 6px engage gate: neither preventDefault nor
        // stopPropagation may fire — xterm's own touch handling and the
        // long-press gesture still need every early move event.
        const tinyMove = {
            touches: [{ clientX: 1, clientY: 3 }], target: {},
            preventDefault: vi.fn(), stopPropagation: vi.fn(),
        };
        documentListeners.touchmove?.(tinyMove);
        expect(tinyMove.preventDefault).not.toHaveBeenCalled();
        expect(tinyMove.stopPropagation).not.toHaveBeenCalled();
        documentListeners.touchmove?.(dragMove);

        expect(term.scrollLines).toHaveBeenCalledWith(-1);
        expect(dragMove.preventDefault).toHaveBeenCalled();
        // xterm's own touchmove (Viewport.handleTouchMove) also scrolls the
        // same gesture; preventDefault cannot stop another JS listener, so
        // the shim must stop propagation once it has taken over.
        expect(dragMove.stopPropagation).toHaveBeenCalled();
        expect(scrollState.handleXtermScroll).toHaveBeenCalledWith(term);
    });
});
