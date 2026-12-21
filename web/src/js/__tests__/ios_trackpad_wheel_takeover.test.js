// @vitest-environment jsdom
import { describe, it, expect, vi } from 'vitest';
import { readSource } from './helpers/source.js';

// iPad trackpad wheel takeover (codex v3 plan C, r1 review rework). On the
// iOS shell the WKWebView's UIKit scroll arbitration never targets inner
// scrollers for continuous trackpad wheels, so the page cancels every
// trusted wheel at the capture layer. Terminal areas are cancelled but NOT
// hand-scrolled — xterm's own JS wheel path owns them (hand-scrolling
// double-applied, codex r1 P1); session list and plain scrollables are
// scrolled directly; media preview keeps its own wheel behavior.

const src = readSource('js/ios_trackpad_input.js');

function makeApp() {
    const K = new Function(`return class {
        constructor() {
            this.terminals = {};
            this._shellInfo = { mobile_shell: true, platform: 'ios' };
        }
        ${src}
    }`)();
    return new K();
}

function captureWheelHandler(app) {
    const added = [];
    vi.spyOn(window, 'addEventListener').mockImplementation((type, fn, opts) => {
        if (type === 'wheel') added.push({ fn, opts });
    });
    app.installIosTrackpadInput();
    window.addEventListener.mockRestore();
    expect(added.length).toBe(1);
    // Non-passive capture is the whole point: a passive listener cannot
    // preventDefault, and WebKit latches the default-scroll decision for
    // the gesture from the FIRST event's outcome.
    expect(added[0].opts).toEqual({ passive: false, capture: true });
    return added[0].fn;
}

function trustedWheel(target, { dy = 10, dx = 0, mode = 0, cancelable = true } = {}) {
    return {
        isTrusted: true,
        deltaY: dy, deltaX: dx, deltaMode: mode, cancelable,
        target,
        preventDefault: vi.fn(),
    };
}

function sizeEl(el, { scroll = 1000, client = 200, top = 100 } = {}) {
    Object.defineProperty(el, 'scrollHeight', { value: scroll, configurable: true });
    Object.defineProperty(el, 'clientHeight', { value: client, configurable: true });
    el.scrollTop = top;
}

describe('iOS trackpad wheel takeover', () => {
    it('installs only on the iOS shell and unlocks the root overscroll', () => {
        const app = makeApp();
        captureWheelHandler(app);
        expect(document.documentElement.style.overscrollBehavior).toBe('auto');
        expect(app._iosWheelTakeover).toBe(true);

        const androidApp = makeApp();
        androidApp._shellInfo = { mobile_shell: true, platform: 'android' };
        const androidSpy = vi.spyOn(window, 'addEventListener').mockImplementation(() => {});
        androidApp.installIosTrackpadInput();
        expect(androidSpy).not.toHaveBeenCalledWith('wheel', expect.any(Function), expect.anything());
        androidSpy.mockRestore();
    });

    it('session list wheels scroll with GAIN over the raw delta', () => {
        const app = makeApp();
        const handler = captureWheelHandler(app);
        const list = document.getElementById('sessionList')
            ?? Object.assign(document.createElement('div'), { id: 'sessionList' });
        document.body.appendChild(list);
        sizeEl(list);

        const e = trustedWheel(list, { dy: 3 });
        handler(e);
        expect(e.preventDefault).toHaveBeenCalled();
        // Real-device dump 2026-11-12: raw dy arrives at 0-3 px/event with
        // NO acceleration curve (Chrome amplifies ~10x). The takeover
        // multiplies by GAIN=4 so small drags actually move.
        expect(list.scrollTop).toBe(112);
    });

    it('terminal scrollback is taken over with gain; xterm 1-px path cut off', () => {
        const app = makeApp();
        const handler = captureWheelHandler(app);
        const termEl = document.createElement('div');
        document.body.appendChild(termEl);
        const scrollLines = vi.fn();
        const handleXtermScroll = vi.fn();
        app.terminals.sidA = {
            term: {
                element: termEl,
                scrollLines,
                buffer: { active: { type: 'normal' } },
                rows: 24,
                _core: { _renderService: { dimensions: { css: { cell: { height: 18 } } } } },
            },
            scrollState: { handleXtermScroll },
        };

        const e = { ...trustedWheel(termEl, { dy: 20 }), stopPropagation: vi.fn() };
        handler(e);
        expect(e.preventDefault).toHaveBeenCalledTimes(1);
        // stopPropagation keeps xterm's own wheel listener from applying
        // the same raw delta a second time (double-scroll, codex r1 P1).
        expect(e.stopPropagation).toHaveBeenCalledTimes(1);
        // 20px × GAIN 4 = 80px → 4 lines of 18px (remainder kept).
        expect(scrollLines).toHaveBeenCalledWith(4);
        expect(handleXtermScroll).toHaveBeenCalled();
    });

    it('alternate screen and mouse reporting stay with xterm input dispatch', () => {
        const app = makeApp();
        const handler = captureWheelHandler(app);
        const altEl = document.createElement('div');
        document.body.appendChild(altEl);
        app.terminals.sidAlt = {
            term: { element: altEl, scrollLines: vi.fn(), buffer: { active: { type: 'alternate' } } },
        };
        const altE = { ...trustedWheel(altEl, { dy: 5 }), stopPropagation: vi.fn() };
        handler(altE);
        expect(altE.stopPropagation).not.toHaveBeenCalled();
        expect(app.terminals.sidAlt.term.scrollLines).not.toHaveBeenCalled();

        const mouseEl = document.createElement('div');
        mouseEl.classList.add('enable-mouse-events');
        document.body.appendChild(mouseEl);
        app.terminals.sidMouse = {
            term: { element: mouseEl, scrollLines: vi.fn(), buffer: { active: { type: 'normal' } } },
        };
        const mouseE = { ...trustedWheel(mouseEl, { dy: 5 }), stopPropagation: vi.fn() };
        handler(mouseE);
        expect(mouseE.stopPropagation).not.toHaveBeenCalled();
        expect(app.terminals.sidMouse.term.scrollLines).not.toHaveBeenCalled();
    });

    it('media preview keeps its own wheel behavior (cancel only)', () => {
        const app = makeApp();
        const handler = captureWheelHandler(app);
        const stage = document.createElement('div');
        stage.className = 'file-media-stage';
        const img = document.createElement('img');
        stage.appendChild(img);
        document.body.appendChild(stage);
        sizeEl(stage);

        handler(trustedWheel(img, { dy: 30 }));
        // No scrollTop motion — files.js owns zoom/pan on the stage.
        expect(stage.scrollTop).toBe(100);
        expect(window.__omtWheelDiag.dump().at(-1).routed).toBe('media-stage');
    });

    it('other scrollables scroll directly; empty areas consume silently', () => {
        const app = makeApp();
        const handler = captureWheelHandler(app);
        const panel = document.createElement('div');
        document.body.appendChild(panel);
        sizeEl(panel, { top: 0 });
        vi.spyOn(window, 'getComputedStyle').mockReturnValue({ overflowY: 'auto', lineHeight: '20px' });
        handler(trustedWheel(panel, { dy: 40 }));
        expect(panel.scrollTop).toBe(160); // 40 × GAIN 4
        window.getComputedStyle.mockRestore();

        const bare = document.createElement('div');
        document.body.appendChild(bare);
        const e = trustedWheel(bare);
        handler(e);
        expect(e.preventDefault).toHaveBeenCalledTimes(1);
        expect(bare.scrollTop).toBe(0);
    });

    it('skips untrusted synthesis and honors the debug kill switch', () => {
        const app = makeApp();
        const handler = captureWheelHandler(app);
        const synth = { ...trustedWheel(document.body), isTrusted: false };
        handler(synth);
        expect(synth.preventDefault).not.toHaveBeenCalled();

        app._iosWheelTakeover = false;
        const off = trustedWheel(document.body);
        handler(off);
        expect(off.preventDefault).not.toHaveBeenCalled();
        // The diag ring records regardless of the switch — an off-run must
        // still answer "did events arrive / were they cancelable" (r1).
        const last = window.__omtWheelDiag.dump().at(-1);
        expect(last.takeover).toBe(false);
    });

    it('a horizontal first event is cancelled (gesture ownership before motion)', () => {
        const app = makeApp();
        const handler = captureWheelHandler(app);
        const bare = document.createElement('div');
        document.body.appendChild(bare);
        // deltaX ≠ 0, deltaY = 0: no motion to apply, but the event must
        // still be cancelled — WebKit latches cancellability from event #1
        // (codex r1 P4); letting it through would un-cancel the rest of
        // the gesture.
        const e = trustedWheel(bare, { dy: 0, dx: 25 });
        handler(e);
        expect(e.preventDefault).toHaveBeenCalledTimes(1);
        expect(window.__omtWheelDiag.dump().at(-1).routed).toBe('consumed-flat');
    });

    it('line/page deltas normalize against the hit container metrics', () => {
        const app = makeApp();
        const handler = captureWheelHandler(app);
        const list = Object.assign(document.createElement('div'), { id: 'sessionList' });
        document.body.appendChild(list);
        sizeEl(list, { top: 500 });
        vi.spyOn(window, 'getComputedStyle').mockReturnValue({ overflowY: 'auto', lineHeight: '20px' });
        handler(trustedWheel(list, { dy: 3, mode: 1 }));
        expect(list.scrollTop).toBe(716); // 3 lines × 18px × GAIN 4 = 216
        window.getComputedStyle.mockRestore();
    });

    it('A1 shells (omtn >= 4.3.33) route the session list to native scrolling', () => {
        const app = makeApp();
        app._shellInfo = { mobile_shell: true, platform: 'ios', omtn_version: '4.3.33' };
        const handler = captureWheelHandler(app);
        document.body.innerHTML = '';
        const list = Object.assign(document.createElement('div'), { id: 'sessionList' });
        document.body.appendChild(list);
        sizeEl(list);

        const e = trustedWheel(list, { dy: 3 });
        handler(e);
        // L1 (field-verified A/B: takeover off removed the ghost): the list
        // belongs to native scrolling on axis-fixed shells — no cancel, no
        // scrollTop write, tagged for the dump.
        expect(e.preventDefault).not.toHaveBeenCalled();
        expect(list.scrollTop).toBe(100);
        expect(window.__omtWheelDiag.dump().at(-1).routed).toBe('native-list');
    });

    // codex trackpad round 2 (tmp/trackpad-followup): the pre-fix remainder
    // kept out-of-bounds distance (wanted - next with UNclamped wanted), so
    // after an edge hit the reverse direction repaid up to ~100 events of
    // debt before moving. The continuous target must be clamped first.
    it('edge overshoot leaves no remainder debt — reverse moves at once', () => {
        const app = makeApp();
        const handler = captureWheelHandler(app);
        // jsdom DOM is shared across tests in this file and earlier cases
        // never clean up: wipe the body so getElementById resolves THIS
        // element (a twin #sessionList routes the event to nowhere).
        document.body.innerHTML = '';
        const list = Object.assign(document.createElement('div'), { id: 'sessionList' });
        document.body.appendChild(list);
        sizeEl(list, { top: 0 }); // pinned at the top edge

        handler(trustedWheel(list, { dy: -10 })); // −40 wanted → clamped at 0
        expect(list.scrollTop).toBe(0);
        handler(trustedWheel(list, { dy: 0.2 })); // +0.8 → still < 1px, floor 0
        expect(list.scrollTop).toBe(0);
        handler(trustedWheel(list, { dy: 0.2 })); // accumulated 1.6 → moves NOW
        expect(list.scrollTop).toBe(1);
    });

    it('a later size change must not release clamped overshoot as displacement', () => {
        const app = makeApp();
        const handler = captureWheelHandler(app);
        document.body.innerHTML = '';
        const list = Object.assign(document.createElement('div'), { id: 'sessionList' });
        document.body.appendChild(list);
        sizeEl(list, { scroll: 1000, client: 200, top: 100 });

        handler(trustedWheel(list, { dy: 250 })); // +1000 wanted → clamped at 800
        expect(list.scrollTop).toBe(800);
        Object.defineProperty(list, 'scrollHeight', { value: 2000, configurable: true });
        handler(trustedWheel(list, { dy: -0.25 })); // −1 px, must go DOWN
        expect(list.scrollTop).toBe(799); // pre-fix: 800 + stale r≈300 → 1099 UP
    });
});
