import { vi } from 'vitest';
import { createTerminalSessionRuntime } from '../../terminal_runtime.js';

const androidChrome = 'Mozilla/5.0 (Linux; Android 14) AppleWebKit/537.36 Chrome/124.0 Mobile Safari/537.36';

export function touchRuntime({ userAgent = androidChrome, maxTouchPoints, alternateScreen, followOnScroll } = {}) {
    const documentListeners = {};
    const viewportListeners = {};
    const viewport = {
        scrollTop: 500,
        scrollHeight: 1000,
        clientHeight: 300,
        addEventListener(name, fn) { viewportListeners[name] = fn; },
        removeEventListener() {},
    };
    const subscribe = () => ({ dispose() {} });
    const term = {
        loadAddon() {},
        open() {},
        onScroll: subscribe,
        onSelectionChange: subscribe,
        onData: subscribe,
        onResize: subscribe,
        scrollLines: vi.fn(),
        buffer: { active: { viewportY: 0, baseY: 0 } },
    };
    if (alternateScreen) {
        term.element = alternateScreen;
        term.buffer.active.type = 'alternate';
    }
    const scrollState = { handleXtermScroll: vi.fn(), handleViewportScroll: vi.fn() };
    const app = { _terminalOptions: () => ({}) };
    if (followOnScroll) {
        scrollState.autoFollow = false;
        scrollState.handleXtermScroll.mockImplementation(() => { scrollState.autoFollow = true; });
        app._flushDeferredFullScreenRedraw = () => false;
        app._scheduleTerminalBottomReconcile = vi.fn();
    }
    const entry = createTerminalSessionRuntime({
        app,
        sessionId: 'sid',
        deps: {
            TerminalCtor: function () { return term; },
            FitAddonCtor: class {},
            WebLinksAddonCtor: class {},
            chooseRenderer: () => ({
                rendererKind: userAgent === androidChrome ? 'dom-android-chrome' : 'dom',
                useCanvasAddon: false,
            }),
            createElement() {
                return {
                    style: {},
                    setAttribute() {},
                    appendChild() {},
                    contains: () => true,
                    ownerDocument: {
                        addEventListener(name, fn) { documentListeners[name] = fn; },
                        removeEventListener() {},
                    },
                    addEventListener() {},
                    removeEventListener() {},
                    remove() {},
                    querySelector: selector => selector === '.xterm-viewport' ? viewport : null,
                };
            },
            terminalRoot: { appendChild() {} },
            ResizeObserverCtor: class {
                observe() {}
                disconnect() {}
            },
            createScrollState: () => scrollState,
            createScheduler: () => ({ requestFit() {}, requestResizeObserved() {} }),
            createSnapshotReplay: () => ({ dispose() {} }),
            navigatorUserAgent: userAgent,
            navigatorMaxTouchPoints: maxTouchPoints,
        },
    });
    return { app, entry, documentListeners, term, scrollState, viewport, viewportListeners };
}
