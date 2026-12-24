// @vitest-environment jsdom
import { describe, it, expect, vi, beforeEach, afterEach, onTestFinished } from 'vitest';
import { fragmentClass, readSource } from './helpers/source.js';

const appMethods = fragmentClass(readSource('js/app.js')).prototype;
const IOS_SHELL = { mobile_shell: true, platform: 'ios', contract_version: 5 };
const LAYOUT_H = 1088;

function makeVv(height) {
    return {
        height, scale: 1, offsetTop: 0, pageTop: 0, listeners: {},
        addEventListener(type, cb) { (this.listeners[type] ||= new Set()).add(cb); },
        removeEventListener(type, cb) { this.listeners[type]?.delete(cb); },
        fire(type) {
            for (const cb of this.listeners[type] || []) cb({ target: this });
        },
    };
}

function makeBridgeApp() {
    return {
        _shellInfo: IOS_SHELL,
        _imePanLiftEnabled: () => false,
        _syncTerminalAreaGeometry: () => {},
        _healIosViewportStall: () => {},
        _applyAndroidInsets: appMethods._applyAndroidInsets,
        _androidInsetsApply: appMethods._androidInsetsApply,
        _synthesizeIosImeInsets: appMethods._synthesizeIosImeInsets,
        _restoreIosViewportOrigin: appMethods._restoreIosViewportOrigin,
        _iosKbSnapshot: appMethods._iosKbSnapshot,
        _measureSafeBottomPx: appMethods._measureSafeBottomPx,
        _unclampIosViewport: appMethods._unclampIosViewport,
        _kbTracePush: appMethods._kbTracePush,
        _dumpIosKbTrace: appMethods._dumpIosKbTrace,
        _iosForegroundResync: appMethods._iosForegroundResync,
    };
}

function installBridge(app = makeBridgeApp()) {
    const listeners = [window, document].map(target => [target, vi.spyOn(target, 'addEventListener')]);
    try {
        appMethods._installIosImeViewportBridge.call(app);
    } finally {
        for (const [target, spy] of listeners) {
            const registered = [...spy.mock.calls];
            spy.mockRestore();
            onTestFinished(() => {
                for (const args of registered) target.removeEventListener(...args);
            });
        }
    }
    return app;
}

function extractMethod(src, signature) {
    const start = src.indexOf(signature);
    if (start < 0) return null;
    let i = src.indexOf('{', start + signature.length - 1);
    let depth = 0;
    for (; i < src.length; i++) {
        if (src[i] === '{') depth++;
        else if (src[i] === '}') {
            depth--;
            if (depth === 0) return src.slice(start, i + 1);
        }
    }
    return null;
}

beforeEach(() => vi.useFakeTimers());
afterEach(() => {
    vi.useRealTimers();
    vi.unstubAllGlobals();
    document.body.replaceChildren();
    document.documentElement.removeAttribute('style');
    delete document.documentElement.dataset.omtImeVisible;
    restoreVis();
});

function setVis(value) {
    Object.defineProperty(document, 'visibilityState', { configurable: true, value });
}

function restoreVis() {
    delete document.visibilityState;
}

function mockScrollOrigin(vv) {
    vi.stubGlobal('scrollY', 0);
    const scrollTo = vi.fn((_x, y) => {
        window.scrollY = y || 0;
        if (!y) vv.offsetTop = 0;
    });
    vi.stubGlobal('scrollTo', scrollTo);
    return {
        calls: scrollTo.mock.calls,
        set: y => { window.scrollY = y; },
        reinstall: fn => scrollTo.mockImplementation(fn),
    };
}

function mountViewport({ layout = LAYOUT_H, height = layout, focused = true } = {}) {
    const vv = makeVv(height);
    vi.stubGlobal('innerHeight', layout);
    vi.stubGlobal('visualViewport', vv);
    const appEl = document.createElement('div');
    appEl.id = 'app';
    appEl.getBoundingClientRect = () => ({ top: 0, bottom: layout, height: layout, left: 0, right: 810, width: 810 });
    document.body.appendChild(appEl);
    if (focused) {
        const input = document.createElement('textarea');
        document.body.appendChild(input);
        input.focus();
    }
    return { vv, appEl, origin: mockScrollOrigin(vv) };
}

describe('iOS IME viewport bridge', () => {
    const root = document.documentElement;
    let vv, appEl, origin;
    beforeEach(() => {
        ({ vv, appEl, origin } = mountViewport());
    });

    // WKWebView shrinks visualViewport while #app keeps its layout height.
    function keyboardFrames(...deficits) {
        for (const deficit of deficits) {
            vv.height = LAYOUT_H - deficit;
            vv.fire('resize');
            vi.advanceTimersToNextFrame();
        }
    }

    function expectKeyboard(padding) {
        expect(root.dataset.omtImeVisible).toBe(padding ? '1' : '0');
        expect(appEl.style.paddingBottom).toBe(padding ? padding + 'px' : '');
    }

    it('confirms the second show frame, then clears padding on the first settled dismiss', () => {
        const app = installBridge();
        expect(app._iosImeViewportBridgeInstalled).toBe(true);
        expect(app._vvResizeHooked).toBe(true);
        keyboardFrames(488);
        expectKeyboard(0);
        keyboardFrames(488);
        expectKeyboard(488);
        expect(root.style.getPropertyValue('--omt-ime-bottom')).toBe('488px');
        expect(root.style.getPropertyValue('--omt-terminal-bottom-gap')).toBe('488px');
        keyboardFrames(0);
        expectKeyboard(0);
        expect(root.style.getPropertyValue('--omt-ime-bottom')).toBe('0px');
    });

    it('corrects scroll shifts on show and dismiss, then leaves a clean origin alone', () => {
        const app = installBridge();
        vv.offsetTop = 394;
        keyboardFrames(488, 488);
        expectKeyboard(488);
        expect(origin.calls[0]).toEqual([0, 0]);
        const afterShow = origin.calls.length;
        origin.set(199);
        keyboardFrames(0);
        expectKeyboard(0);
        expect(origin.calls.length).toBeGreaterThan(afterShow);
        const afterHeal = origin.calls.length;
        keyboardFrames(0);
        app._synthesizeIosImeInsets();
        expect(origin.calls.length).toBe(afterHeal);
    });

    it('keeps padding through the first unsettled dismiss frame', () => {
        installBridge();
        keyboardFrames(488, 488);
        expectKeyboard(488);
        keyboardFrames(50);
        expectKeyboard(488);
        keyboardFrames(50);
        expectKeyboard(0);
    });

    it('traces only the two applied decisions for a show and a settled dismiss', () => {
        const app = installBridge();
        const baseline = app._dumpIosKbTrace().entries.length;
        keyboardFrames(488, 488, 0);
        const entries = app._dumpIosKbTrace().entries.slice(baseline);
        expect(entries.filter(e => e.k === 'syn' && e.applied)).toMatchObject([
            { vis: true, deficit: 488, hideSettled: false },
            { vis: false, deficit: 0, hideSettled: true },
        ]);
        expect(entries.filter(e => e.k === 'apply').at(-1)).toMatchObject({ imeBottom: 0, vis: false });
    });

    it('keeps a full show, dismiss and accessory cycle in the trace buffer', () => {
        const app = installBridge();
        const sequence = fn => Array.from({ length: 20 }, (_, i) => fn(i));
        keyboardFrames(
            ...sequence(i => Math.round(488 * (i + 1) / 20)),
            ...sequence(i => Math.round(488 - 488 * (i + 1) / 20)),
            ...sequence(i => 147 + i),
            ...sequence(i => 20 - i),
        );
        const { cap, entries } = app._dumpIosKbTrace();
        expect(cap).toBe(512);
        expect(entries.length).toBeLessThanOrEqual(cap);
        const decisions = entries.filter(e => e.k === 'syn' && e.applied);
        expect(decisions.find(e => e.vis)).toMatchObject({ acc: false });
        expect(decisions.at(-1).vis).toBe(false);
    });

    it('ignores a lingering accessory bar and still recognizes the next keyboard', () => {
        installBridge();
        keyboardFrames(488, 488);
        expectKeyboard(488);
        keyboardFrames(0);
        expectKeyboard(0);
        keyboardFrames(147, 147);
        expectKeyboard(0);
        keyboardFrames(488, 488);
        expectKeyboard(488);
    });

    it('distinguishes a moving keyboard from a stationary accessory bar', () => {
        const app = installBridge();
        keyboardFrames(80, 122, 146, 171, 244, 268, 488);
        expectKeyboard(488);
        keyboardFrames(300, 200, 150);
        expect(root.dataset.omtImeVisible).toBe('1');
        expect(parseInt(appEl.style.paddingBottom, 10)).toBeGreaterThanOrEqual(150);
        keyboardFrames(50, 0);
        expectKeyboard(0);
        expect(app._dumpIosKbTrace().entries.filter(e => e.k === 'syn' && e.applied && e.vis)).toHaveLength(1);
        keyboardFrames(147, 147);
        expectKeyboard(0);
    });

    it('adapts the accessory threshold to a short keyboard', () => {
        installBridge();
        keyboardFrames(300, 300, 0);
        expectKeyboard(0);
        keyboardFrames(200, 200);
        expectKeyboard(200);
    });

    it.each([
        ['rotated layout with stale viewport', 600, LAYOUT_H],
        ['layout jump with one pixel of deficit', 834, 833],
        ['overshoot without a layout change', LAYOUT_H, LAYOUT_H + 112],
    ])('keeps the last padding through %s', (_, layout, viewport) => {
        installBridge();
        keyboardFrames(488, 488);
        expectKeyboard(488);
        vi.stubGlobal('innerHeight', layout);
        keyboardFrames(LAYOUT_H - viewport);
        expectKeyboard(488);
    });

    it('remeasures a shorter keyboard on switch and reopen', () => {
        const app = installBridge();
        keyboardFrames(244, 488, 488);
        expectKeyboard(488);
        keyboardFrames(100, 0, 200, 200);
        expectKeyboard(200);
        expect(app._iosKbLastBottom).toBe(200);
        keyboardFrames(100, 0, 200, 200);
        expectKeyboard(200);
    });

    it('leaves safe-area env() values to the stylesheet except for the keyboard bottom', () => {
        installBridge();
        keyboardFrames(488, 488);
        expectKeyboard(488);
        for (const side of ['top', 'left', 'right']) {
            expect(root.style.getPropertyValue('--omt-safe-' + side)).toBe('');
        }
        expect(root.style.getPropertyValue('--omt-safe-bottom')).toBe('0px');
    });

    it('ignores one rotation-shaped deficit before a confirmed show', () => {
        installBridge();
        for (const deficit of [0, 278, 0, 488]) {
            keyboardFrames(deficit);
            expectKeyboard(0);
        }
        keyboardFrames(488);
        expectKeyboard(488);
    });

    it('ignores a zoomed viewport', () => {
        vv.scale = 0.6;
        installBridge();
        keyboardFrames(LAYOUT_H - 400, LAYOUT_H - 400);
        expectKeyboard(0);
    });

    it('clears a stale keyboard deficit when the focused input disappears', () => {
        installBridge();
        keyboardFrames(488, 488);
        expectKeyboard(488);
        document.activeElement.blur();
        keyboardFrames(488, 488);
        expectKeyboard(0);
    });

    it.each([
        ['Android', { ...IOS_SHELL, platform: 'android' }, false],
        ['without shell info', null, false],
        ['desktop iOS', { ...IOS_SHELL, mobile_shell: false }, false],
        ['active Android bridge', IOS_SHELL, true],
    ])('leaves viewport ownership alone on %s', (_, info, androidBridge) => {
        if (androidBridge) vi.stubGlobal('__OMT_ANDROID_INSETS__', { imeVisible: false });
        const apply = vi.fn();
        installBridge({ ...makeBridgeApp(), _shellInfo: info, _applyAndroidInsets: apply });
        expect(vv.listeners.resize).toBeUndefined();
        expect(apply).not.toHaveBeenCalled();
    });

    it('keeps the full gap for Android payloads when the layout did not shrink', () => {
        vv.height = LAYOUT_H - 488;
        const app = makeBridgeApp();
        app._shellInfo = null;
        app._applyAndroidInsets({
            safeTop: 0, safeLeft: 0, safeRight: 0, safeBottom: 20,
            imeBottom: 488, imeVisible: true,
            terminalBottomGap: 0, isLandscape: false, immersiveLandscape: false,
        });
        expect(root.style.getPropertyValue('--omt-terminal-bottom-gap')).toBe('488px');
    });

    it('avoids double padding when the terminal already clears the keyboard', () => {
        vv.height = LAYOUT_H - 488;
        const termEl = document.createElement('div');
        termEl.id = 'terminalArea';
        termEl.getBoundingClientRect = () => ({ top: 88, bottom: vv.height, height: vv.height - 88, left: 0, right: 810, width: 810 });
        appEl.appendChild(termEl);
        installBridge();
        keyboardFrames(488, 488);
        vi.advanceTimersToNextFrame();
        expectKeyboard(488);
    });
});

describe('iOS viewport watchdog', () => {
    it('kicks once, then clamps until the viewport recovers', () => {
        const { vv, appEl, origin } = mountViewport({ focused: false });
        const app = installBridge();
        expect(app._iosViewportStallTimer).toBeTruthy();
        vv.height = LAYOUT_H - 456;
        appMethods._healIosViewportStall.call(app);
        expect(origin.calls).toEqual([[0, 0]]);
        expect(appEl.style.maxHeight).toBe('');
        appMethods._healIosViewportStall.call(app);
        expect(appEl.style.maxHeight).toBe(vv.height + 'px');
        expect(appEl.style.overflow).toBe('hidden');
        vv.height = LAYOUT_H;
        appMethods._healIosViewportStall.call(app);
        expect(appEl.style.maxHeight).toBe('');
        expect(appEl.style.overflow).toBe('');
        expect(app._iosViewportHealRounds).toBe(0);
    });

    it('corrects the origin without clamping while an editable holds focus', () => {
        const { vv, appEl, origin } = mountViewport({ height: LAYOUT_H - 456 });
        const app = installBridge();
        appMethods._healIosViewportStall.call(app);
        expect(app._iosViewportHealRounds || 0).toBe(0);
        expect(appEl.style.maxHeight).toBe('');
        origin.set(199);
        vv.offsetTop = 199;
        appMethods._healIosViewportStall.call(app);
        expect(origin.calls[0]).toEqual([0, 0]);
        expect(app._iosViewportHealRounds || 0).toBe(0);
        expect(appEl.style.maxHeight).toBe('');
    });

    it('resets an origin above a short layout without starting a clamp', () => {
        const { vv, appEl, origin } = mountViewport({ layout: 635, height: 703 });
        appEl.getBoundingClientRect = () => ({ top: -199, bottom: 635, height: 834, left: 0, right: 810, width: 810 });
        const app = installBridge();
        origin.set(199);
        vv.offsetTop = 199;
        appMethods._healIosViewportStall.call(app);
        expect(origin.calls).toEqual([[0, 0]]);
        expect(app._iosViewportHealRounds || 0).toBe(0);
        expect(appEl.style.maxHeight).toBe('');
        expect(appEl.style.overflow).toBe('');
    });

    it('leaves a pinch-zoomed viewport under user control', () => {
        const { vv, appEl, origin } = mountViewport({ height: LAYOUT_H - 456, focused: false });
        vv.scale = 1.2;
        const app = installBridge();
        origin.set(199);
        vv.offsetTop = 199;
        appMethods._healIosViewportStall.call(app);
        appMethods._healIosViewportStall.call(app);
        expect(origin.calls).toHaveLength(0);
        expect(app._iosViewportHealRounds || 0).toBe(0);
        expect(appEl.style.maxHeight).toBe('');
        expect(document.documentElement.style.height).toBe('');
    });
});

describe('iOS viewport origin restore', () => {
    it.each([false, true])('resets the window without scrolling the terminal, confirmation pending %s', pending => {
        const { vv, appEl, origin } = mountViewport({ layout: 635, height: 703 });
        const app = makeBridgeApp();
        if (!pending) {
            app._iosImeAppliedImeVisible = false;
            app._iosKbLastBottom = 428;
        }
        const scroller = document.createElement('div');
        scroller.className = 'xterm-viewport';
        scroller.scrollTop = 137;
        document.body.appendChild(scroller);
        origin.set(199);
        vv.offsetTop = 199;
        app._synthesizeIosImeInsets();
        expect(origin.calls[0]).toEqual([0, 0]);
        expect(window.scrollY).toBe(0);
        expect(scroller.scrollTop).toBe(137);
        expect(appEl.style.paddingBottom).toBe('');
        expect(Boolean(app._iosImeVisibleConfirmTimer)).toBe(pending);
    });

    it('requires a visible, valid and unzoomed iOS viewport', () => {
        const { vv, origin } = mountViewport({ focused: false });
        const app = makeBridgeApp();
        const restore = () => app._restoreIosViewportOrigin('test');
        origin.set(199);
        setVis('hidden');
        expect(restore()).toBe(false);
        restoreVis();
        for (const height of [0, Number.NaN]) {
            vv.height = height;
            expect(restore()).toBe(false);
            vv.height = LAYOUT_H;
            vi.stubGlobal('innerHeight', height);
            expect(restore()).toBe(false);
            vi.stubGlobal('innerHeight', LAYOUT_H);
        }
        app._shellInfo = { ...IOS_SHELL, platform: 'android' };
        expect(restore()).toBe(false);
        app._shellInfo = IOS_SHELL;
        vv.scale = 1.2;
        expect(restore()).toBe(false);
        vv.scale = 1;
        expect(origin.calls).toEqual([]);
        expect(restore()).toBe(true);
        expect(origin.calls).toEqual([[0, 0]]);
    });
});

describe('iOS lock/unlock lifecycle (gitea #10)', () => {
    const terminalSrc = readSource('js/terminal.js');

    // Establish a real keyboard layout through the production synth path:
    // two observations apply the 488px padding (flip debounce).
    function armKeyboardPadding(app, vv, keyboardH = 488) {
        vv.height = LAYOUT_H - keyboardH;
        app._synthesizeIosImeInsets();
        app._synthesizeIosImeInsets();
    }

    function mountTerminal() {
        const { vv, appEl, origin } = mountViewport();
        // The default terminal fits the padded area. Compensation tests override this rect.
        const tArea = document.createElement('div');
        tArea.id = 'terminalArea';
        const currentPad = () => parseInt(appEl.style.paddingBottom, 10) || 0;
        tArea.getBoundingClientRect = () => {
            const bottom = LAYOUT_H - currentPad();
            return { top: 0, bottom, height: bottom, left: 0, right: 810, width: 810 };
        };
        document.body.appendChild(tArea);
        return { app: makeBridgeApp(), vv, appEl, tArea, origin };
    }

    it('hidden (rotation-shaped) geometry never mints a layout — lock-in-rotation shape', () => {
        const { app, vv, appEl } = mountTerminal();
        armKeyboardPadding(app, vv);
        expect(appEl.style.paddingBottom).toBe('488px');
        // Locked mid-rotation: page hidden, vv rotated-shaped but VALID
        // (810 of 1088) — a 278px deficit must still not become a layout.
        setVis('hidden');
        vv.height = 810;
        app._synthesizeIosImeInsets();
        expect(appEl.style.paddingBottom).toBe('488px');
        expect(document.documentElement.dataset.omtImeVisible).toBe('1');
    });

    it.each([0, NaN])('preserves padding on a visible page with viewport height %s', height => {
        const { app, vv, appEl } = mountTerminal();
        armKeyboardPadding(app, vv);
        vv.height = height;
        app._synthesizeIosImeInsets();
        expect(appEl.style.paddingBottom).toBe('488px');
    });

    it('discards stale compensation frames after suspension', () => {
        const { app, vv, appEl, tArea } = mountTerminal();
        // A REAL measurable shortfall (review r2: without terminalArea
        // the guard tests exited at `if (!termMeasure)` and proved
        // nothing): the terminal rect sits 24px below the visible band,
        // so an UNGUARDED compensation frame would write 488+24=512.
        tArea.getBoundingClientRect = () => {
            const pad = parseInt(appEl.style.paddingBottom, 10) || 0;
            const bottom = LAYOUT_H - pad + 24;
            return { top: 0, bottom, height: bottom, left: 0, right: 810, width: 810 };
        };
        // Capture the compensation rAF chain that _applyAndroidInsets
        // arms (two chained frames), the way a pre-lock apply leaves it.
        const rafCbs = [];
        const realRaf = window.requestAnimationFrame;
        window.requestAnimationFrame = (cb) => { rafCbs.push(cb); return rafCbs.length; };
        try {
            vv.height = LAYOUT_H - 488;
            app._applyAndroidInsets({ imeVisible: true, imeBottom: 488, safeBottom: 0 });
            expect(appEl.style.paddingBottom).toBe('488px');
            expect(rafCbs.length).toBe(1); // frame 1 (frame 2 chains inside)
            // Sanity: with NO guard trigger the frame DOES compensate
            // (proves the measurement path is live, so the inert
            // results below are the guards working, not a dead path).
            rafCbs.splice(0).forEach((cb) => cb());
            expect(appEl.style.paddingBottom).toBe('512px');
            appEl.style.setProperty('padding-bottom', '488px', 'important');
            // The lock: page hidden → the epoch the frames guard on is
            // invalidated. Unlock hands vv.height=0.
            setVis('hidden');
            app._iosImeEpoch = (app._iosImeEpoch || 0) + 1;
            app._androidInsetsEpoch = (app._androidInsetsEpoch || 0) + 1;
            vv.height = 0;
            // The suspended frame finally runs (thawed rAF) — twice, so
            // the chained second frame gets its shot too.
            rafCbs.splice(0).forEach((cb) => cb());
            rafCbs.splice(0).forEach((cb) => cb());
            expect(appEl.style.paddingBottom).toBe('488px');
            // And the visible-but-degenerate shape is equally inert even
            // with a FRESH epoch (the size guard, not just the epoch).
            restoreVis();
            vv.height = LAYOUT_H - 488;
            app._applyAndroidInsets({ imeVisible: true, imeBottom: 488, safeBottom: 0 });
            vv.height = 0;
            rafCbs.splice(0).forEach((cb) => cb());
            rafCbs.splice(0).forEach((cb) => cb());
            expect(appEl.style.paddingBottom).toBe('488px');
        } finally {
            window.requestAnimationFrame = realRaf;
        }
    });

    it('resync completes on confirmed geometry only: no resize needed, stale pad dropped, clamp released, done once, fit-hold managed', () => {
        const { app, vv, appEl } = mountTerminal();
        armKeyboardPadding(app, vv);
        // Unlock: keyboard gone, vv back to full height, NO resize event
        // fires. A stale watchdog clamp from the suspension must drop too.
        vv.height = LAYOUT_H;
        app._iosViewportClamped = true;
        app._iosViewportClampHeight = 624;
        appEl.style.maxHeight = '624px';
        appEl.style.overflow = 'hidden';
        let doneCount = 0;
        // Two consumers fire the resync in unknowable order (bridge
        // lifecycle + terminal resume); the later round supersedes.
        app._iosForegroundResync('visible');
        app._iosForegroundResync('resume', () => { doneCount++; });
        // First sample ran synchronously: pad and clamp already gone.
        expect(appEl.style.paddingBottom).toBe('');
        expect(appEl.style.maxHeight).toBe('');
        expect(app._iosViewportClamped).toBe(false);
        expect(app._iosResumeFitHold).toBe(true); // scheduler fits held
        expect(doneCount).toBe(0); // ...but not complete: samples pending
        // A hidden blip mid-resync strands the round; its done survives
        // and fires on the next COMPLETED round, exactly once.
        setVis('hidden');
        app._iosImeEpoch = (app._iosImeEpoch || 0) + 1; // the hidden listener
        vi.advanceTimersByTime(1000);
        expect(doneCount).toBe(0);
        expect(app._iosResumeFitHold).toBe(true);
        restoreVis();
        app._iosForegroundResync('resume');
        vi.advanceTimersByTime(1000); // 2×100ms samples + 150ms settle
        expect(doneCount).toBe(1);
        expect(app._iosResumeFitHold).toBe(false); // released for fits
    });

    it('defers completion until the scroll origin reads clean', () => {
        const { app, vv, origin } = mountTerminal();
        armKeyboardPadding(app, vv);
        vv.height = LAYOUT_H; // keyboard gone, NO resize event (att20)
        // Model WebKit ignoring the kick first (the residue), honoring
        // it later — reinstall swaps only the scrollTo behavior.
        let honored = false;
        origin.reinstall((_x, y) => { if (honored) { origin.set(y || 0); if (!y) vv.offsetTop = 0; } });
        origin.set(199);
        vv.offsetTop = 199;
        let doneCount = 0;
        let doneOrigin = -1;
        app._iosForegroundResync('resume', () => {
            doneCount++;
            doneOrigin = Number(window.scrollY) || 0;
        });
        // The layout is otherwise QUIET (pad clears, nothing moves)
        // — without the originKicked streak-break the resync would
        // bless the scrolled layout as converged (the att20 bug).
        vi.advanceTimersByTime(2000);
        expect(doneCount).toBe(0);
        expect(app._iosResumeFitHold).toBe(true);
        // WebKit starts honoring the kick. Normal convergence lands
        // within ~2 more seconds; the 61-tick hard cap is still
        // ~4s away — completing INSIDE this window proves it was
        // the convergence path, not the timeout bailing out.
        honored = true;
        vi.advanceTimersByTime(150);
        expect(doneCount).toBe(0); // kick tick + 1st quiet sample
        vi.advanceTimersByTime(5000);
        expect(doneCount).toBe(1);
        expect(doneOrigin).toBe(0); // done fired on a clean origin
        expect(app._iosResumeFitHold).toBe(false);
        const trace = app._dumpIosKbTrace().entries;
        expect(trace.some((e) => e.k === 'vis' && e.why === 'resync-done')).toBe(true);
        expect(trace.some((e) => e.k === 'vis' && e.why === 'dones-timeout')).toBe(false);
    });

    it('times out without confirming the layout when WebKit ignores every origin reset', () => {
        const { app, vv, origin } = mountTerminal();
        armKeyboardPadding(app, vv);
        vv.height = LAYOUT_H;
        origin.reinstall(() => {}); // scrollTo logged, never applied
        origin.set(199);
        vv.offsetTop = 199;
        let doneCount = 0;
        let doneOrigin = -1;
        app._iosForegroundResync('resume', () => {
            doneCount++;
            doneOrigin = Number(window.scrollY) || 0;
        });
        vi.advanceTimersByTime(8000); // past the 61-tick cap
        expect(doneCount).toBe(1); // the cap is the ONLY exit
        expect(doneOrigin).toBe(199); // fired with the residue intact
        expect(app._iosResumeFitHold).toBe(false); // interaction restored
        const trace = app._dumpIosKbTrace().entries;
        expect(trace.some((e) => e.k === 'vis' && e.why === 'dones-timeout')).toBe(true);
        expect(trace.some((e) => e.k === 'vis' && e.why === 'resync-done')).toBe(false);
    });

    it('releases resume at the invalid-sample limit, then keeps fitting suspended until recovery', () => {
        const { app, vv, appEl } = mountTerminal();
        armKeyboardPadding(app, vv);
        vv.height = 0; // unlock hands garbage that never heals this round
        let doneCount = 0;
        app._iosForegroundResync('resume', () => { doneCount++; });
        expect(appEl.style.paddingBottom).toBe('488px'); // kept
        vi.advanceTimersByTime(2000); // old code completed here on invalid samples
        expect(doneCount).toBe(0);
        vi.advanceTimersByTime(1000); // past the 30×100ms invalid cap
        expect(doneCount).toBe(1);   // resume released (repaint is safe)...
        expect(app._iosResumeFitHold).toBe(true); // ...but garbage is NOT fittable
        expect(appEl.style.paddingBottom).toBe('488px'); // never minted
        // The viewport finally recovers with NO event at all: the slowed
        // sampling loop is the only actor left — it must converge, clear
        // the stale pad, and release the hold (the r2 no-event repro).
        vv.height = LAYOUT_H;
        vi.advanceTimersByTime(2500); // 500ms cadence + convergence ticks
        expect(appEl.style.paddingBottom).toBe('');
        expect(app._iosResumeFitHold).toBe(false);
        expect(doneCount).toBe(1); // still exactly once
    });

    it('waits for both a valid sample and IME confirmation', () => {
        const { app, vv, appEl } = mountTerminal();
        armKeyboardPadding(app, vv); // pad 488, applied keyboard-up
        // The unlock left the APPLIED state flipped down while the
        // keyboard is still up (dirty half-state): the resync's first
        // valid sample must re-arm the 120ms show-flip confirmation.
        app._iosImeAppliedImeVisible = false;
        document.documentElement.dataset.omtImeVisible = '0';
        vv.height = 0;
        let doneCount = 0;
        app._iosForegroundResync('resume', () => { doneCount++; });
        expect(doneCount).toBe(0);
        // Geometry only recovers on the THIRD tick: invalid samples must
        // not have completed the round (old code flushed at 200ms).
        vi.advanceTimersByTime(210);
        vv.height = LAYOUT_H - 488; // keyboard is BACK (still open)
        vi.advanceTimersByTime(100); // valid sample: arms the show flip
        expect(app._iosImeVisibleConfirmTimer).not.toBeNull(); // real confirm pending
        expect(doneCount).toBe(0);
        vi.advanceTimersByTime(150); // the 120ms confirmation fires and applies
        expect(app._iosImeVisibleConfirmTimer).toBeNull();
        expect(doneCount).toBe(0); // convergence still counting
        vi.advanceTimersByTime(400); // quiet ticks converge
        expect(doneCount).toBe(1);
        expect(appEl.style.paddingBottom).toBe('488px');
    });

    it('a keyboard still open across the unlock keeps its padding (no false dismissal)', () => {
        const { app, vv, appEl } = mountTerminal();
        armKeyboardPadding(app, vv);
        let doneCount = 0;
        app._iosForegroundResync('resume', () => { doneCount++; });
        // The resync resets the flip confirmation, so the first sample
        // re-arms and the second re-applies — the 488 must survive.
        vi.advanceTimersByTime(1000);
        expect(appEl.style.paddingBottom).toBe('488px');
        expect(document.documentElement.dataset.omtImeVisible).toBe('1');
        expect(doneCount).toBe(1);
    });

    it('waits for compensation and times out if the layout never settles', () => {
        const { app, vv, appEl, tArea } = mountTerminal();
        armKeyboardPadding(app, vv);
        // A PERSISTENT 24px shortfall: every synth apply writes 488 and
        // every armed compensation frame lifts it to 512, forever. The
        // r1 settle step called done at 250ms while a compensation frame
        // was still armed — convergence must not (fingerprint keeps
        // moving), and the tick cap must eventually restore interaction.
        tArea.getBoundingClientRect = () => {
            const pad = parseInt(appEl.style.paddingBottom, 10) || 0;
            const bottom = LAYOUT_H - pad + 24;
            return { top: 0, bottom, height: bottom, left: 0, right: 810, width: 810 };
        };
        let doneCount = 0;
        app._iosForegroundResync('resume', () => { doneCount++; });
        vi.advanceTimersByTime(1000); // compensation frames live in here
        expect(doneCount).toBe(0);    // oscillating layout ≠ settled
        expect(app._iosResumeFitHold).toBe(true);
        vi.advanceTimersByTime(6000); // past the 60-tick cap
        expect(doneCount).toBe(1);    // give up: restore interaction
        expect(app._iosResumeFitHold).toBe(false);
    });

    it('releases an outgrown clamp even with focused input', () => {
        const { app, vv, appEl } = mountTerminal();
        // The suspension left the app clamped at 100px; the viewport has
        // since grown to 700 — the clamp is stale regardless of focus.
        app._iosViewportClamped = true;
        app._iosViewportClampHeight = 100;
        appEl.style.maxHeight = '100px';
        appEl.style.overflow = 'hidden';
        vv.height = 700;
        appMethods._healIosViewportStall.call(app);
        expect(appEl.style.maxHeight).toBe('');
        expect(appEl.style.overflow).toBe('');
        expect(app._iosViewportClamped).toBe(false);
    });

    it('clears stale keyboard padding when the viewport recovers without a resize event', () => {
        const { app, vv, appEl } = mountTerminal();
        armKeyboardPadding(app, vv);
        // The unlock's no-event loss outlived even the resync loop: the
        // viewport is fully restored but the applied pad lingers. The
        // 1s watchdog is the independent backstop.
        vv.height = LAYOUT_H;
        appMethods._healIosViewportStall.call(app);
        expect(appEl.style.paddingBottom).toBe('');
        expect(document.documentElement.dataset.omtImeVisible).toBe('0');
    });

    it('waits until a new shortfall settles during convergence', () => {
        const { app, vv, appEl, tArea } = mountTerminal();
        armKeyboardPadding(app, vv); // keyboard layout armed pre-lock
        vv.height = 0; // the unlock hands garbage first — round is mid-flight
        let doneCount = 0;
        app._iosForegroundResync('resume', () => { doneCount++; });
        // Geometry recovers AND the terminal rect develops a 24px
        // shortfall at the same moment: the old code's settle step could
        // complete on the stale fingerprint with a compensation frame
        // still armed (done at ~250ms). The armed gate + write counter
        // must hold completion behind every compensation write.
        vi.advanceTimersByTime(210);
        vv.height = LAYOUT_H - 488;
        tArea.getBoundingClientRect = () => {
            const pad = parseInt(appEl.style.paddingBottom, 10) || 0;
            const bottom = LAYOUT_H - pad + 24;
            return { top: 0, bottom, height: bottom, left: 0, right: 810, width: 810 };
        };
        vi.advanceTimersByTime(1500); // compensation writes keep coming
        expect(doneCount).toBe(0);    // NOT settled — no early flush
        expect(app._iosResumeFitHold).toBe(true);
        vi.advanceTimersByTime(7000); // past the 60-comparison cap
        expect(doneCount).toBe(1);    // timeout restores interaction
    });

    it('reapplies changes during convergence even without a resize event', () => {
        const { app, vv, appEl } = mountTerminal();
        armKeyboardPadding(app, vv); // keyboard layout: pad 488, vv 600
        let doneCount = 0;
        app._iosForegroundResync('resume', () => { doneCount++; });
        // The round is mid-convergence (a stable comparison is running)
        // when the viewport recovers with NO event: vv 600 → 700. The
        // pad must be recomputed (488 → 388) — outputs alone (r3) would
        // have completed here at ~200ms with the stale 488 forever.
        vi.advanceTimersByTime(110); // one stable comparison logged
        vv.height = LAYOUT_H - 388;  // keyboard shrank, no vv event
        vi.advanceTimersByTime(90);
        expect(doneCount).toBe(0);   // input changed — no completion
        vi.advanceTimersByTime(500); // re-apply + reconverge
        expect(doneCount).toBe(1);
        expect(appEl.style.paddingBottom).toBe('388px');
        expect(app._iosResumeFitHold).toBe(false);
    });

    it('each compensation guard independently prevents stale padding', () => {
        const { app, vv, appEl, tArea } = mountTerminal();
        // Deferred frames: capture instead of run, so a test can age the
        // frame's world (invalidate the epoch / hide the page) BEFORE it
        // executes — the exact suspension shape.
        const frames = [];
        const realRaf = window.requestAnimationFrame;
        window.requestAnimationFrame = (cb) => { frames.push(cb); return frames.length; };
        const runFrames = () => frames.splice(0).forEach((cb) => cb());
        tArea.getBoundingClientRect = () => {
            const pad = parseInt(appEl.style.paddingBottom, 10) || 0;
            const bottom = LAYOUT_H - pad + 24;
            return { top: 0, bottom, height: bottom, left: 0, right: 810, width: 810 };
        };
        const pad = () => appEl.style.paddingBottom;
        const resetPad = () => appEl.style.setProperty('padding-bottom', '488px', 'important');
        const apply = (fn, payload) => fn.call(app, payload);
        const payload = { imeVisible: true, imeBottom: 488, safeBottom: 0 };
        const loadApplyWithout = (snippet) => {
            // The epoch/hidden guards moved into the factored-out
            // _androidInsetsApply when _applyAndroidInsets became a
            // thin wrapper — remove them where they live now. The
            // call site passes only `payload`; forceResize stays
            // undefined (falsy) exactly like the wrapper does.
            const body = appMethods._androidInsetsApply.toString();
            expect(body).toContain(snippet); // guard exists → removable
            return new Function(`return (${body.replace(snippet, '').replace('_androidInsetsApply(payload, forceResize) {', 'function(payload, forceResize) {')});`)();
        };
        vv.height = LAYOUT_H - 488;
        try {
            // --- Guard 1 (epoch): suspension invalidates the counter
            // between the apply and its frames.
            apply(app._applyAndroidInsets, payload);
            app._androidInsetsEpoch = (app._androidInsetsEpoch || 0) + 1; // hidden listener
            runFrames();
            expect(pad()).toBe('488px'); // guard held
            resetPad();
            apply(loadApplyWithout('if (this._androidInsetsEpoch !== epoch) return; // superseded'), payload);
            app._androidInsetsEpoch = (app._androidInsetsEpoch || 0) + 1; // same invalidation
            runFrames();
            expect(pad()).toBe('512px'); // counterfactual: no guard → writes

            // --- Guard 2 (hidden): page hidden before the frames run.
            setVis('hidden');
            resetPad();
            apply(app._applyAndroidInsets, payload);
            runFrames();
            expect(pad()).toBe('488px'); // guard held
            resetPad();
            apply(loadApplyWithout("if (typeof document !== 'undefined' && document.visibilityState === 'hidden') return;"), payload);
            runFrames();
            expect(pad()).toBe('512px'); // counterfactual
            restoreVis();

            // --- Guard 3 (degenerate size): visible page, live epoch,
            // vv.height=0 (the unlock shape). Independent proof.
            resetPad();
            vv.height = 0;
            apply(app._applyAndroidInsets, payload);
            runFrames();
            expect(pad()).toBe('488px'); // guard held
            resetPad();
            apply(loadApplyWithout('if (!Number.isFinite(vv.height) || !(vv.height > 0)) return;'), payload);
            runFrames();
            expect(pad()).toBe('976px'); // counterfactual — the original 488→976 field repro
        } finally {
            window.requestAnimationFrame = realRaf;
        }
    });

    it('suspends on hide and resynchronizes on show and page-cache restore', () => {
        const { app } = mountTerminal();
        app._iosForegroundResync = vi.fn();
        installBridge(app);
        const epoch = app._iosImeEpoch || 0;
        setVis('hidden');
        document.dispatchEvent(new Event('visibilitychange'));
        expect(app._iosImeEpoch).toBe(epoch + 1);
        expect(app._iosResumeFitHold).toBe(true);
        expect(app._iosForegroundResync).not.toHaveBeenCalled();

        setVis('visible');
        document.dispatchEvent(new Event('visibilitychange'));
        window.dispatchEvent(new PageTransitionEvent('pageshow', { persisted: false }));
        window.dispatchEvent(new PageTransitionEvent('pageshow', { persisted: true }));
        expect(app._iosForegroundResync.mock.calls).toEqual([['visible'], ['pageshow']]);
    });

    it('defers terminal resume until layout settles and checks generations in resume timers', () => {
        const resume = extractMethod(terminalSrc, 'resumeAfterLayoutSettles = () => {');
        expect(resume).not.toBeNull();
        expect(resume).toContain('_iosForegroundResync');
        expect(terminalSrc).toContain('resumeAfterLayoutSettles()');
        const timers = extractMethod(terminalSrc, 'runResumeTimers = () => {');
        expect(timers).not.toBeNull();
        expect(timers).toContain('_iosImeEpoch');
        expect(timers).toContain('document.hidden');
    });

    it('recovers buried Chinese IME padding via focusin and stall watchdog without needing keyboard switch', () => {
        const { app, vv, appEl } = mountTerminal();
        installBridge(app);
        // Simulate iOS Chinese 9-key IME shrinking visualViewport after focus
        // without firing a trailing visualViewport resize event.
        const ta = document.createElement('textarea');
        document.body.appendChild(ta);
        ta.focus();
        vv.height = LAYOUT_H - 390;
        ta.dispatchEvent(new FocusEvent('focusin', { bubbles: true }));
        vi.advanceTimersByTime(400);
        expect(document.documentElement.dataset.omtImeVisible).toBe('1');
        expect(appEl.style.paddingBottom).toBe('390px');

        // Also verify watchdog catches a missed IME height change while focus stays held.
        vv.height = LAYOUT_H - 430;
        appMethods._healIosViewportStall.call(app);
        expect(appEl.style.paddingBottom).toBe('430px');
        ta.remove();
    });
});
