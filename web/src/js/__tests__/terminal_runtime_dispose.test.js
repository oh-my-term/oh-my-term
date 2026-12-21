import { describe, it, expect, vi } from 'vitest';
import { createTerminalSessionRuntime } from '../terminal_runtime.js';

// The runtime appends a floating "recover size" button to the term container.
// Tests that stub deps.createElement need a button-capable element for that tag.
function makeButtonEl() {
    return {
        style: { display: '' },
        setAttribute: vi.fn(),
        addEventListener: vi.fn(),
        removeEventListener: vi.fn(),
        remove: vi.fn(),
    };
}

function makeDeps({ rendererKind = 'dom', useCanvasAddon = false } = {}) {
    const disposables = [];
    const term = {
        loadAddon: vi.fn(),
        open: vi.fn(),
        onScroll: vi.fn(() => {
            const d = { dispose: vi.fn() };
            disposables.push(d);
            return d;
        }),
        onSelectionChange: vi.fn(() => {
            const d = { dispose: vi.fn() };
            disposables.push(d);
            return d;
        }),
        onData: vi.fn(() => {
            const d = { dispose: vi.fn() };
            disposables.push(d);
            return d;
        }),
        onResize: vi.fn(() => {
            const d = { dispose: vi.fn() };
            disposables.push(d);
            return d;
        }),
        registerLinkProvider: vi.fn(() => {
            const d = { dispose: vi.fn() };
            disposables.push(d);
            return d;
        }),
        dispose: vi.fn(),
        buffer: { active: { viewportY: 0, baseY: 0 } },
    };
    const fitAddon = { fit: vi.fn(), dispose: vi.fn() };
    const canvasAddon = { dispose: vi.fn() };
    const webLinksAddon = { dispose: vi.fn() };
    const root = {
        appendChild: vi.fn(),
    };
    const el = {
        style: {},
        id: '',
        remove: vi.fn(),
        appendChild: vi.fn(),
        querySelector: vi.fn(() => null),
    };
    const ro = { observe: vi.fn(), disconnect: vi.fn() };
    return {
        disposables,
        deps: {
            TerminalCtor: vi.fn(function () { return term; }),
            FitAddonCtor: vi.fn(function () { return fitAddon; }),
            WebLinksAddonCtor: vi.fn(function () { return webLinksAddon; }),
            CanvasAddonCtor: useCanvasAddon ? vi.fn(function () { return canvasAddon; }) : null,
            chooseRenderer: vi.fn(() => ({ rendererKind, useCanvasAddon })),
            createElement: vi.fn((tag) => tag === 'button' ? makeButtonEl() : el),
            terminalRoot: root,
            ResizeObserverCtor: vi.fn(function () { return ro; }),
            createScrollState: vi.fn(() => ({ handleXtermScroll: vi.fn() })),
            createScheduler: vi.fn(() => ({ requestFit: vi.fn(), requestResizeObserved: vi.fn(), dispose: vi.fn() })),
            createSnapshotReplay: vi.fn(() => ({ dispose: vi.fn() })),
            createPathLinkProvider: vi.fn(() => ({ provideLinks: vi.fn() })),
            navigatorUserAgent: 'ua',
        },
        term,
        fitAddon,
        canvasAddon,
        webLinksAddon,
        root,
        el,
        ro,
    };
}

describe('createTerminalSessionRuntime', () => {
    it('creates DOM renderer without CanvasAddon', () => {
        const { deps, term } = makeDeps({ rendererKind: 'dom', useCanvasAddon: false });
        const entry = createTerminalSessionRuntime({ app: { _terminalOptions: () => ({}) }, sessionId: 'sid', deps });
        expect(entry.rendererKind).toBe('dom');
        expect(term.loadAddon).toHaveBeenCalledTimes(2);
        expect(term.registerLinkProvider).toHaveBeenCalledTimes(1);
    });

    it('loads CanvasAddon only when selected', () => {
        const { deps, term, canvasAddon } = makeDeps({ rendererKind: 'canvas', useCanvasAddon: true });
        const entry = createTerminalSessionRuntime({ app: { _terminalOptions: () => ({}) }, sessionId: 'sid', deps });
        expect(entry.rendererKind).toBe('canvas');
        expect(term.loadAddon).toHaveBeenCalledWith(canvasAddon);
    });

    it('keeps the DOM terminal open if canvas activation fails', () => {
        const { deps, term, canvasAddon } = makeDeps({ rendererKind: 'canvas', useCanvasAddon: true });
        term.loadAddon.mockImplementation(addon => {
            if (addon === canvasAddon) throw new Error('canvas context unavailable');
        });
        const entry = createTerminalSessionRuntime({ app: { _terminalOptions: () => ({}) }, sessionId: 'sid', deps });
        expect(entry.rendererKind).toBe('dom');
        expect(entry.canvasAddon).toBeNull();
        expect(canvasAddon.dispose).toHaveBeenCalledOnce();
        expect(term.dispose).not.toHaveBeenCalled();
    });

    it('removes a partially mounted terminal when xterm fails to open', () => {
        const { deps, term, el } = makeDeps();
        term.open.mockImplementation(() => { throw new Error('terminal setup failed'); });
        expect(() => createTerminalSessionRuntime({
            app: { _terminalOptions: () => ({}) }, sessionId: 'sid', deps,
        })).toThrow('terminal setup failed');
        expect(el.remove).toHaveBeenCalledOnce();
        expect(term.dispose).toHaveBeenCalledOnce();
    });

    it('forwards app._shellInfo into chooseRenderer (mac desktop shell IME routing)', () => {
        const { deps } = makeDeps({ rendererKind: 'dom-macos-desktop-shell', useCanvasAddon: false });
        const shellInfo = { platform: 'macos', desktop_shell: true };
        const app = { _terminalOptions: () => ({}), _shellInfo: shellInfo };
        createTerminalSessionRuntime({ app, sessionId: 'sid', deps });
        expect(deps.chooseRenderer).toHaveBeenCalledWith(expect.objectContaining({
            userAgent: 'ua',
            hasCanvasAddon: expect.any(Boolean),
            isSoftwareGpu: expect.any(Boolean),
            shellInfo,
        }));
    });

    it('passes null shellInfo when app has no shell info (browser-only mode)', () => {
        const { deps } = makeDeps({ rendererKind: 'canvas', useCanvasAddon: true });
        const app = { _terminalOptions: () => ({}) }; // no _shellInfo -> browser
        createTerminalSessionRuntime({ app, sessionId: 'sid', deps });
        expect(deps.chooseRenderer).toHaveBeenCalledWith(expect.objectContaining({
            shellInfo: null,
        }));
    });

    it('routes xterm onResize into the scheduler instead of sending resize directly', () => {
        let resizeHandler = null;
        const { deps } = makeDeps();
        deps.TerminalCtor = vi.fn(function () { return ({
            loadAddon: vi.fn(),
            open: vi.fn(),
            onScroll: vi.fn(() => ({ dispose: vi.fn() })),
            onSelectionChange: vi.fn(() => ({ dispose: vi.fn() })),
            onData: vi.fn(() => ({ dispose: vi.fn() })),
            onResize: vi.fn((handler) => {
                resizeHandler = handler;
                return { dispose: vi.fn() };
            }),
            dispose: vi.fn(),
            buffer: { active: { viewportY: 0, baseY: 0 } },
        }); });
        const scheduler = { requestFit: vi.fn(), requestResizeObserved: vi.fn(), dispose: vi.fn() };
        deps.createScheduler = vi.fn(() => scheduler);
        const app = { _terminalOptions: () => ({}), _sendResize: vi.fn() };
        createTerminalSessionRuntime({ app, sessionId: 'sid', deps });
        resizeHandler({ cols: 100, rows: 30 });
        expect(scheduler.requestResizeObserved).toHaveBeenCalledWith('xterm-onresize');
        expect(app._sendResize).not.toHaveBeenCalled();
    });

    it('routes native xterm viewport scroll into scroll state', () => {
        let viewportScrollHandler = null;
        const viewport = {
            addEventListener: vi.fn((name, handler) => {
                if (name === 'scroll') viewportScrollHandler = handler;
            }),
            removeEventListener: vi.fn(),
        };
        const { deps, term } = makeDeps();
        deps.createElement = vi.fn((tag) => {
            if (tag === 'button') return makeButtonEl();
            return {
                style: {},
                id: '',
                remove: vi.fn(),
                appendChild: vi.fn(),
                querySelector: vi.fn((selector) => selector === '.xterm-viewport' ? viewport : null),
            };
        });
        const scrollState = { handleXtermScroll: vi.fn(), handleViewportScroll: vi.fn() };
        deps.createScrollState = vi.fn(() => scrollState);

        createTerminalSessionRuntime({ app: { _terminalOptions: () => ({}) }, sessionId: 'sid', deps });

        expect(viewport.addEventListener).toHaveBeenCalledWith('scroll', expect.any(Function), { passive: true });
        viewportScrollHandler();
        expect(scrollState.handleViewportScroll).toHaveBeenCalledWith(viewport, term);
    });

    it('reconciles rendering when a user scroll returns to bottom', () => {
        const { deps, term } = makeDeps();
        const scrollState = {
            autoFollow: false,
            handleXtermScroll: vi.fn(() => { scrollState.autoFollow = true; }),
        };
        deps.createScrollState = vi.fn(() => scrollState);
        const app = {
            _terminalOptions: () => ({}),
            _flushDeferredFullScreenRedraw: vi.fn(() => false),
            _scheduleTerminalBottomReconcile: vi.fn(),
        };
        const entry = createTerminalSessionRuntime({ app, sessionId: 'sid', deps });
        const onScroll = term.onScroll.mock.calls[0][0];

        onScroll();

        expect(app._scheduleTerminalBottomReconcile).toHaveBeenCalledWith(entry, null, true);
    });

    it('lets a flushed deferred redraw own the post-write reconcile', () => {
        const { deps, term } = makeDeps();
        const scrollState = {
            autoFollow: false,
            handleXtermScroll: vi.fn(() => { scrollState.autoFollow = true; }),
        };
        deps.createScrollState = vi.fn(() => scrollState);
        const app = {
            _terminalOptions: () => ({}),
            _flushDeferredFullScreenRedraw: vi.fn(() => true),
            _scheduleTerminalBottomReconcile: vi.fn(),
        };
        createTerminalSessionRuntime({ app, sessionId: 'sid', deps });
        const onScroll = term.onScroll.mock.calls[0][0];

        onScroll();

        expect(app._scheduleTerminalBottomReconcile).not.toHaveBeenCalled();
    });

    it.each([
        ['normal', 'none', false],
        ['normal', 'x10', false],
        ['normal', 'vt200', true],
        ['normal', 'drag', true],
        ['normal', 'any', true],
        ['alternate', 'none', true],
    ])('routes Android touch drags in the %s buffer with %s mouse tracking', (bufferType, mouseMode, sendsWheel) => {
        const listeners = {};
        const ownerDocument = {
            defaultView: { WheelEvent: class { constructor(type, options) { Object.assign(this, options, { type }); } } },
            addEventListener: vi.fn((name, handler) => {
                listeners[name] = handler;
            }),
            removeEventListener: vi.fn(),
        };
        const viewport = {
            scrollTop: 1000,
            scrollHeight: 1600,
            clientHeight: 500,
            style: {},
            addEventListener: vi.fn(),
            removeEventListener: vi.fn(),
        };
        const { deps, term } = makeDeps();
        term.buffer.active.type = bufferType;
        term.buffer.active.viewportY = 100;
        term.buffer.active.baseY = 100;
        term.modes = { mouseTrackingMode: mouseMode };
        term.element = { ownerDocument, dispatchEvent: vi.fn() };
        term.scrollLines = vi.fn((lines) => {
            term.buffer.active.viewportY += lines;
        });
        term._core = {
            _renderService: {
                dimensions: {
                    css: { cell: { height: 20 } },
                },
            },
        };
        const el = {
            style: {},
            id: '',
            ownerDocument,
            remove: vi.fn(),
            appendChild: vi.fn(),
            contains: vi.fn(() => true),
            querySelector: vi.fn((selector) => selector === '.xterm-viewport' ? viewport : null),
        };
        deps.createElement = vi.fn((tag) => tag === 'button' ? makeButtonEl() : el);
        deps.navigatorUserAgent = 'Mozilla/5.0 (Linux; Android 10) AppleWebKit/537.36 Chrome/147.0.0.0 Mobile Safari/537.36';
        const scrollState = { handleXtermScroll: vi.fn(), handleViewportScroll: vi.fn() };
        deps.createScrollState = vi.fn(() => scrollState);

        createTerminalSessionRuntime({ app: { _terminalOptions: () => ({}) }, sessionId: 'sid', deps });

        expect(el.style.touchAction).toBe('none');
        expect(viewport.style.touchAction).toBe('none');
        listeners.pointerdown({ pointerType: 'touch', pointerId: 7, clientY: 100, target: el });
        const moveEvent = {
            pointerType: 'touch',
            pointerId: 7,
            clientY: 250,
            target: el,
            preventDefault: vi.fn(),
        };
        listeners.pointermove(moveEvent);

        if (sendsWheel) {
            expect(term.element.dispatchEvent).toHaveBeenCalledWith(expect.objectContaining({
                type: 'wheel', deltaY: -7, deltaMode: 1, clientY: 250,
            }));
            expect(term.scrollLines).not.toHaveBeenCalled();
            expect(term.buffer.active.viewportY).toBe(100);
            expect(scrollState.handleXtermScroll).not.toHaveBeenCalled();
        } else {
            expect(term.element.dispatchEvent).not.toHaveBeenCalled();
            expect(term.scrollLines).toHaveBeenCalledWith(-7);
            expect(term.buffer.active.viewportY).toBe(93);
            expect(scrollState.handleXtermScroll).toHaveBeenCalledWith(term);
        }
        expect(moveEvent.preventDefault).toHaveBeenCalled();
    });

    it('uses the final Android Chrome pointer position when move events are sparse', () => {
        const listeners = {};
        const ownerDocument = {
            addEventListener: vi.fn((name, handler) => {
                listeners[name] = handler;
            }),
            removeEventListener: vi.fn(),
        };
        const viewport = {
            scrollTop: 1000,
            scrollHeight: 1600,
            clientHeight: 500,
            addEventListener: vi.fn(),
            removeEventListener: vi.fn(),
        };
        const { deps, term } = makeDeps();
        term.buffer.active.viewportY = 100;
        term.buffer.active.baseY = 100;
        term.scrollLines = vi.fn((lines) => {
            term.buffer.active.viewportY += lines;
        });
        term._core = {
            _renderService: {
                dimensions: {
                    css: { cell: { height: 20 } },
                },
            },
        };
        const el = {
            style: {},
            id: '',
            ownerDocument,
            remove: vi.fn(),
            appendChild: vi.fn(),
            contains: vi.fn(() => true),
            querySelector: vi.fn((selector) => selector === '.xterm-viewport' ? viewport : null),
        };
        deps.createElement = vi.fn((tag) => tag === 'button' ? makeButtonEl() : el);
        deps.navigatorUserAgent = 'Mozilla/5.0 (Linux; Android 10) AppleWebKit/537.36 Chrome/147.0.0.0 Mobile Safari/537.36';

        createTerminalSessionRuntime({ app: { _terminalOptions: () => ({}) }, sessionId: 'sid', deps });

        listeners.pointerdown({ pointerType: 'touch', pointerId: 7, clientY: 100, target: el });
        listeners.pointermove({
            pointerType: 'touch',
            pointerId: 7,
            clientY: 130,
            target: el,
            preventDefault: vi.fn(),
        });
        listeners.pointerup({ pointerType: 'touch', pointerId: 7, clientY: 700, target: el });

        expect(term.scrollLines).toHaveBeenNthCalledWith(1, -1);
        expect(term.scrollLines).toHaveBeenNthCalledWith(2, -29);
        expect(term.buffer.active.viewportY).toBe(70);
    });

    it('disposes xterm resources, observer, snapshot timers, scheduler, and DOM element', () => {
        const { deps, term, fitAddon, ro, el, disposables } = makeDeps();
        const entry = createTerminalSessionRuntime({ app: { _terminalOptions: () => ({}) }, sessionId: 'sid', deps });
        entry.dispose();
        for (const d of disposables) {
            expect(d.dispose).toHaveBeenCalled();
        }
        expect(entry.scheduler.dispose).toHaveBeenCalled();
        expect(entry.snapshotReplay.dispose).toHaveBeenCalled();
        expect(fitAddon.dispose).toHaveBeenCalled();
        expect(ro.disconnect).toHaveBeenCalled();
        expect(term.dispose).toHaveBeenCalled();
        expect(el.remove).toHaveBeenCalled();
    });
});
