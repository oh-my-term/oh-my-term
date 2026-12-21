// @vitest-environment jsdom
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { fragmentClass, readSource } from './helpers/source.js';
import { urlsOverlappingSelection } from '../long_press_helpers.js';
import { SoftKeyboard } from '../soft_keyboard.js';
import {
    pathLikeSelectionText, normalizeTerminalPath, pathAtLineColumn, pathAnchoredOrShaped,
} from '../terminal_path_links.js';

const appSrc = readSource('js/app.js');
const settingsSrc = readSource('js/settings.js');
const terminalSrc = readSource('js/terminal.js');
const keyboardSrc = readSource('js/keyboard.js');
const stylesSrc = readSource('styles.css');
const i18nSrc = readSource('js/i18n.js');

const {
    _androidInsetsApply: apply, _syncNativeKeyboardViewport: syncViewport, _imePanLiftOffset: liftOffset,
    _kbHost: kbHost, adjustMobileFont: adjust, _imePanLiftEnabled: enabled, _setImePanLift: setLift,
    _onSnapshotV2PartialShown: shown, _readFontSettings: read,
} = fragmentClass(appSrc, keyboardSrc, settingsSrc, terminalSrc).prototype;

function layout(pan = false) {
    return {
        _imePanLiftEnabled: () => pan,
        _imePanCursorSurvivesLift: () => true,
        _androidInsetsApply: apply,
        _syncTerminalAreaGeometry() {},
    };
}

describe('system-IME accommodation modes (edge-to-edge android shell)', () => {
    beforeEach(() => { localStorage.clear(); });
    afterEach(() => {
        vi.unstubAllGlobals();
        document.body.innerHTML = '';
        document.body.className = '';
        document.documentElement.style.cssText = '';
    });

    const PAYLOAD = {
        safeTop: 24, safeLeft: 0, safeRight: 0, safeBottom: 48,
        imeBottom: 800, imeVisible: true,
        terminalBottomGap: 0, isLandscape: false, immersiveLandscape: false,
    };

    it('resize mode: the gap grows to the IME top so the layout shrinks', () => {
        const app = layout();
        apply.call(app, PAYLOAD);
        const root = document.documentElement;
        expect(root.style.getPropertyValue('--omt-terminal-bottom-gap')).toBe('800px'); // max(800, 48)
        expect(document.body.classList.contains('ime-pan-lift')).toBe(false);
        expect(root.dataset.omtImeVisible).toBe('1');
        expect(root.style.getPropertyValue('--omt-ime-bottom')).toBe('800px');
    });

    it('keeps the Android gesture-bar inset out of the gap when the WebView already ends at the IME', () => {
        const viewport = new EventTarget();
        viewport.height = window.innerHeight - 296;
        vi.stubGlobal('visualViewport', viewport);
        document.body.innerHTML = '<div id="app"></div>';
        const appEl = document.getElementById('app');
        appEl.getBoundingClientRect = () => ({ height: parseFloat(appEl.style.height) });
        const app = { _shellInfo: { platform: 'android' }, _syncTerminalAreaGeometry() {} };
        try {
            apply.call(app, { ...PAYLOAD, imeBottom: 296, safeBottom: 16 });
            expect(document.documentElement.style.getPropertyValue('--omt-terminal-bottom-gap')).toBe('0px');
            expect(appEl.style.paddingBottom).toBe('');
        } finally {
            vi.unstubAllGlobals();
            document.body.innerHTML = '';
        }
    });

    it('pan mode (toggle on): the shell gap stands and the body carries ime-pan-lift', () => {
        const app = layout(true);
        apply.call(app, PAYLOAD);
        expect(document.documentElement.style.getPropertyValue('--omt-terminal-bottom-gap')).toBe('48px');
        expect(document.body.classList.contains('ime-pan-lift')).toBe(true);
    });

    it.each([true, false])('pan keeps full layout with both viewport listeners (keyboard setup first: %s)', (keyboardFirst) => {
        const bodySrc = readSource('body.html');
        const start = bodySrc.indexOf('<div id="softKeyboard">');
        const end = bodySrc.indexOf('<div id="newSessionModal"', start);
        const viewport = new EventTarget();
        viewport.height = window.innerHeight;
        viewport.offsetTop = 0;
        const originalViewport = Object.getOwnPropertyDescriptor(window, 'visualViewport');
        Object.defineProperty(window, 'visualViewport', { configurable: true, value: viewport });
        document.documentElement.style.cssText = '';
        document.body.className = '';
        document.body.innerHTML = '<div id="app"><div id="mainArea"><div id="terminalArea"></div></div>' + bodySrc.slice(start, end);
        let pan = true;
        const requestFit = vi.fn();
        const app = {
            isMobile: true,
            terminals: {},
            _shellInfo: { platform: 'android' },
            _imePanLiftEnabled: () => pan,
            _imePanCursorSurvivesLift: () => true,
            _androidInsetsApply: apply,
            _syncTerminalAreaGeometry: () => {},
            _loadNativeAndroidInsets: () => null,
            _requestTerminalFit: requestFit,
            _applyAndroidInsets: apply,
            _syncNativeKeyboardViewport: syncViewport,
            _imePanLiftOffset: liftOffset,
        };
        const appEl = document.getElementById('app');
        const termEl = document.getElementById('terminalArea');
        // Follow the live layout height and translation, including listener
        // ordering. The browser check also measures these with production CSS.
        appEl.getBoundingClientRect = () => ({ height: parseFloat(appEl.style.height) || window.innerHeight });
        termEl.getBoundingClientRect = () => {
            const gap = parseFloat(appEl.style.paddingBottom || document.documentElement.style.getPropertyValue('--omt-terminal-bottom-gap')) || 0;
            const bottom = (parseFloat(appEl.style.height) || window.innerHeight) - gap;
            const lift = app._imePanLiftOffset();
            return { top: 40 - lift, bottom: bottom - lift, height: bottom - 40 };
        };
        const kb = new SoftKeyboard(kbHost.call(app));
        const hidden = { ...PAYLOAD, imeVisible: false, imeBottom: 0, terminalBottomGap: 48 };
        try {
            if (keyboardFirst) kb.setup();
            apply.call(app, hidden);
            if (!keyboardFirst) kb.setup();
            requestFit.mockClear(); // startup before native insets can use the browser path
            const fullHeight = termEl.getBoundingClientRect().height;
            const up = { ...PAYLOAD, imeBottom: 296 };
            apply.call(app, up); // native insets arrive before vv shrinks
            viewport.height = window.innerHeight - 296;
            viewport.dispatchEvent(new Event('resize'));
            viewport.dispatchEvent(new Event('scroll'));
            expect(appEl.style.height).toBe(window.innerHeight + 'px');
            expect(termEl.getBoundingClientRect().height).toBe(fullHeight);
            expect(termEl.getBoundingClientRect().bottom).toBe(viewport.height);
            expect(requestFit).not.toHaveBeenCalledWith(undefined, 'visual-viewport');

            pan = false;
            apply.call(app, up); // switch while keyboard is up
            expect(appEl.style.height).toBe(viewport.height + 'px');
            expect(app._imePanLiftOffset()).toBe(0);
            pan = true;
            apply.call(app, up);
            expect(termEl.getBoundingClientRect().height).toBe(fullHeight);
            expect(termEl.getBoundingClientRect().bottom).toBe(viewport.height);

            apply.call(app, hidden); // vv can still be short during close
            expect(termEl.getBoundingClientRect().height).toBe(fullHeight);
            expect(app._imePanLiftOffset()).toBe(0);
        } finally {
            if (originalViewport) Object.defineProperty(window, 'visualViewport', originalViewport);
            else delete window.visualViewport;
            document.body.innerHTML = '';
            document.body.className = '';
            document.documentElement.style.cssText = '';
        }
    });

    it.each([false, true])('pan aligns the sibling shortcut bar and terminal independently (fixed bar: %s)', (fixedBar) => {
        document.body.innerHTML = '<div id="app"><div id="mainArea"><div id="terminalArea"></div></div><div id="softKeyboard"></div></div>';
        document.documentElement.style.cssText = '';
        document.body.className = '';
        const app = {
            _shellInfo: { platform: 'android' },
            _imePanLiftEnabled: () => true,
            _imePanCursorSurvivesLift: () => true,
            _androidInsetsApply: apply,
            _imePanLiftOffset: liftOffset,
            _syncTerminalAreaGeometry: () => {},
        };
        const root = document.documentElement;
        const fullBottom = window.innerHeight - (fixedBar ? 0 : 48);
        const termBottom = fullBottom - (fixedBar ? 0 : 60);
        const keyboard = document.getElementById('softKeyboard');
        const terminal = document.getElementById('terminalArea');
        terminal.getBoundingClientRect = () => ({
            top: 40 - app._imePanLiftOffset(),
            bottom: termBottom - app._imePanLiftOffset(), height: termBottom - 40,
        });
        keyboard.getBoundingClientRect = () => {
            const lift = root.dataset.omtImeVisible === '1'
                ? parseFloat(root.style.getPropertyValue('--omt-ime-keyboard-lift')) || 0 : 0;
            return { top: fullBottom - 60 - lift, bottom: fullBottom - lift, height: 60 };
        };
        try {
            const hidden = { ...PAYLOAD, imeVisible: false, imeBottom: 0, terminalBottomGap: 48 };
            apply.call(app, hidden);
            const height = terminal.getBoundingClientRect().height;
            const up = { ...PAYLOAD, imeBottom: 296 };
            for (let i = 0; i < 3; i++) {
                apply.call(app, up);
                expect(keyboard.getBoundingClientRect().bottom).toBe(window.innerHeight - 296);
                expect(terminal.getBoundingClientRect().bottom).toBe(keyboard.getBoundingClientRect().top);
                expect(terminal.getBoundingClientRect().height).toBe(height);
            }
            apply.call(app, hidden);
            expect(app._imePanLiftOffset()).toBe(0);
            expect(root.style.getPropertyValue('--omt-ime-keyboard-lift')).toBe('0px');
        } finally {
            document.body.innerHTML = '';
            document.body.className = '';
            root.style.cssText = '';
        }
    });

    it.each([true, false])('restores the shell gap on close (pan: %s)', pan => {
        const app = layout(pan);
        apply.call(app, PAYLOAD);
        apply.call(app, { ...PAYLOAD, imeVisible: false, imeBottom: 0, terminalBottomGap: 48 });
        expect(document.documentElement.style.getPropertyValue('--omt-terminal-bottom-gap')).toBe('48px');
    });

    function resizeLayout() {
        const frames = [];
        const viewport = Object.assign(new EventTarget(), { height: innerHeight - 296, offsetTop: 0 });
        vi.stubGlobal('visualViewport', viewport);
        vi.stubGlobal('requestAnimationFrame', cb => frames.push(cb));
        document.body.innerHTML = '<div id="app"><div id="terminalArea"></div></div>';
        const root = document.getElementById('app');
        const terminal = document.getElementById('terminalArea');
        terminal.getBoundingClientRect = () => ({ top: 40, bottom: innerHeight, height: innerHeight - 40 });
        const app = layout();
        const payload = { ...PAYLOAD, imeBottom: 296 };
        const insets = (next = payload) => apply.call(app, next);
        function frame() {
            expect(frames.length).toBeGreaterThan(0);
            for (const cb of frames.splice(0)) cb();
        }
        return { app, viewport, root, terminal, insets, frame, frames };
    }

    it.each(['pan', 'close'])('invalidates pending correction on %s', change => {
        const { app, insets, root, frame, frames } = resizeLayout();
        insets();
        if (change === 'pan') {
            app._imePanLiftEnabled = () => true;
            insets();
        } else {
            insets({ ...PAYLOAD, imeVisible: false, imeBottom: 0 });
        }
        frame();
        expect(frames).toHaveLength(0);
        expect(root.style.paddingBottom).toBe('');
    });

    it('credits the actual viewport shrink during the keyboard animation', () => {
        const { app, viewport, insets } = resizeLayout();
        document.getElementById('terminalArea').remove();
        app._imeHiddenTermH = innerHeight - 100;
        const { style } = document.documentElement;
        insets();
        expect(style.getPropertyValue('--omt-terminal-bottom-gap')).toBe('48px');
        expect(style.getPropertyValue('--omt-ime-lift')).toBe('196px');
        viewport.height = innerHeight - 100;
        insets();
        expect(style.getPropertyValue('--omt-terminal-bottom-gap')).toBe('196px');
    });

    it('corrects a late layout and returns to base padding when the next layout fits', () => {
        const { insets, root, frame, terminal, viewport } = resizeLayout();
        insets();
        expect(root.style.paddingBottom).toBe('48px');
        frame();
        expect(root.style.paddingBottom).toBe('344px');
        terminal.getBoundingClientRect = () => ({ bottom: viewport.height, height: viewport.height });
        insets();
        frame();
        frame();
        expect(root.style.paddingBottom).toBe('48px');
    });

    it('bounds a noisy first measurement by the keyboard height', () => {
        const { insets, root, frame, terminal } = resizeLayout();
        terminal.getBoundingClientRect = () => ({ bottom: innerHeight * 2, height: innerHeight });
        insets();
        frame();
        expect(root.style.paddingBottom).toBe('344px');
    });

    it('keeps the first correction when it brings the second frame into view', () => {
        const { insets, root, frame, terminal, app } = resizeLayout();
        terminal.getBoundingClientRect = () => ({
            bottom: innerHeight - (parseFloat(root.style.paddingBottom) || 0),
            height: innerHeight,
        });
        insets();
        frame();
        expect(root.style.paddingBottom).toBe('296px');
        frame();
        expect(root.style.paddingBottom).toBe('296px');
        expect(app._androidInsetsCompWrites).toBe(1);
        expect(app._androidInsetsCompArmed).toBe(0);
    });

    it('replaying the same insets invalidates both measurement frames', () => {
        const { insets, root, frame, frames, viewport, app } = resizeLayout();
        insets();
        const stale = frames.shift();
        viewport.height = innerHeight - 96;
        insets();
        expect(root.style.paddingBottom).toBe('200px');
        stale();
        expect(root.style.paddingBottom).toBe('200px');
        expect(frames).toHaveLength(1);
        frame();
        expect(root.style.paddingBottom).toBe('296px');
        const lastFrame = frames.shift();
        insets();
        lastFrame();
        expect(root.style.paddingBottom).toBe('200px');
        frame();
        frame();
        expect(app._androidInsetsCompArmed).toBe(0);
    });

    it('a frame frozen before sleep cannot clear a new measurement on resume', () => {
        const { app, frame, frames, insets } = resizeLayout();
        insets();
        frame();
        const suspended = frames.shift();
        app._androidInsetsEpoch++;
        app._androidInsetsCompArmed = 0;
        insets();
        suspended();
        expect(app._androidInsetsCompArmed).toBeGreaterThan(0);
        frame();
        frame();
        expect(app._androidInsetsCompArmed).toBe(0);
    });

    it('pan lift rides a transform (no ResizeObserver, no layout change)', () => {
        // --omt-ime-lift = imeBottom credited for any visualViewport deficit
        // (real-device WebViews shrink vv for the IME; translating the full
        // imeBottom there would shove the term area twice as far).
        expect(stylesSrc).toMatch(/:root\[data-omt-ime-visible="1"\] body\.ime-pan-lift #terminalArea\s*\{\s*transform: translateY\(calc\(-1 \* var\(--omt-ime-lift, var\(--omt-ime-bottom, 0px\)\)\)\)/);
    });

    it('pan mode holds the layout gap constant across IME toggles', () => {
        const app = layout(true);
        apply.call(app, { ...PAYLOAD, imeVisible: false, imeBottom: 0, terminalBottomGap: 48 });
        apply.call(app, PAYLOAD); // IME up in pan mode
        expect(document.documentElement.style.getPropertyValue('--omt-terminal-bottom-gap')).toBe('48px');
    });

    it('uses the full terminal bottom, including the header, on the first visible inset', () => {
        const { app, terminal, insets } = resizeLayout();
        app._imePanLiftEnabled = () => true;
        terminal.getBoundingClientRect = () => ({ top: 84, bottom: innerHeight, height: innerHeight - 84 });
        insets();
        expect(document.documentElement.style.getPropertyValue('--omt-ime-lift')).toBe('296px');
    });

    it('measures pan after removing resize padding when switching modes', () => {
        const { app, terminal, root, insets, viewport } = resizeLayout();
        viewport.height = innerHeight;
        terminal.getBoundingClientRect = () => {
            const height = innerHeight - (parseFloat(root.style.paddingBottom) || 0);
            return { top: 0, bottom: height, height };
        };
        insets();
        expect(root.style.paddingBottom).toBe('296px');
        app._imePanLiftEnabled = () => true;
        insets();
        expect(root.style.paddingBottom).toBe('');
        expect(document.documentElement.style.getPropertyValue('--omt-ime-lift')).toBe('296px');
    });

    it('a successful partial delivery clears the recovery popup', () => {
        const app = {
            _recordTerminalOperation: () => {},
            _syncSessionLoadingVisibility: () => true,
            setConnected: () => {},
            _hideOverlay: () => {},
            currentSessionId: 'sid',
        };
        const el = document.createElement('div');
        const popup = document.createElement('div');
        popup.className = 'terminal-recovery-popup';
        el.appendChild(popup);
        const entry = { el };
        shown.call(app, 'sid', entry, { partialReason: ['continuation-incomplete'] });
        expect(el.querySelector('.terminal-recovery-popup')).toBeNull();
    });

    it('resize mode pins an inline !important padding so landscape overrides cannot kill the gap', () => {
        const app = layout();
        document.body.innerHTML = '<div id="app"></div>';
        apply.call(app, PAYLOAD);
        expect(document.getElementById('app').style.getPropertyValue('padding-bottom')).toBe('800px');
        expect(document.getElementById('app').style.getPropertyPriority('padding-bottom')).toBe('important');
        apply.call(app, { ...PAYLOAD, imeVisible: false, imeBottom: 0, terminalBottomGap: 24 });
        expect(document.getElementById('app').style.getPropertyValue('padding-bottom')).toBe('');
    });

    it('dismisses the selection menu once per actual change in lift', () => {
        const { app, insets } = resizeLayout();
        app._imePanLiftEnabled = () => true;
        app._imePanLiftOffset = liftOffset;
        insets({ ...PAYLOAD, imeVisible: false, imeBottom: 0 });
        app._dismissPanSensitiveOverlays = vi.fn();
        insets();
        expect(app._dismissPanSensitiveOverlays).toHaveBeenCalledOnce();
        insets({ ...PAYLOAD, imeVisible: false, imeBottom: 0 });
        expect(app._dismissPanSensitiveOverlays).toHaveBeenCalledTimes(2);
        // The translated terminal area must not displace the fixed menu.
        const sidebarSrc = readSource('js/sidebar.js');
        expect(sidebarSrc).toContain('document.body.appendChild(dropdown);');
        expect(sidebarSrc).toContain('placeMenu(dropdown, anchor, { placement, alignEnd: true });');
    });

    it('settings: the android-only toggle exists, stores omt_ime_pan_lift, and re-applies insets', () => {
        expect(settingsSrc).toContain('data-act="set-ime-pan-lift"');
        expect(settingsSrc).toMatch(/_shellInfo\.platform === 'android'/);
        expect(enabled.call({})).toBe(false);
        const reapplied = [];
        setLift.call({
            _applyAndroidInsets: (p) => { reapplied.push(p); },
            _loadNativeAndroidInsets: () => PAYLOAD,
        }, true);
        expect(localStorage.getItem('omt_ime_pan_lift')).toBe('1');
        expect(reapplied).toHaveLength(1);
        expect(i18nSrc).toContain('settings_ime_pan_lift:');
    });

    it('pan lift is experimental: OFF by default everywhere, opt-in remembered', () => {
        // 2026-10-31 feedback: the lift is experimental — no platform turns
        // it on by default anymore; the toggle is a pure opt-in and the
        // stored choice (either way) wins.
        const app = { _shellInfo: { platform: 'android' },
            _applyAndroidInsets() {}, _loadNativeAndroidInsets: () => PAYLOAD };
        expect(enabled.call(app)).toBe(false);
        expect(enabled.call({ _shellInfo: { platform: 'ios' } })).toBe(false);
        setLift.call(app, true);
        expect(localStorage.getItem('omt_ime_pan_lift')).toBe('1');
        expect(enabled.call({ _shellInfo: { platform: 'android' } })).toBe(true);
        setLift.call(app, false);
        expect(enabled.call(app)).toBe(false);
    });

    it('an IME window resize preserves the chosen font and does not request a font refit', () => {
        localStorage.setItem('term_font_size', '13');
        const fit = vi.fn();
        const app = { isMobile: true, term: { options: { fontSize: 13 } },
            _readFontSettings: read, _requestTerminalFit: fit };
        adjust.call(app);
        expect(app.term.options.fontSize).toBe(13);
        expect(fit).not.toHaveBeenCalled();
    });

    it('selection menus clamp above the IME even when visualViewport stays full-height', () => {
        // The edge-to-edge shell never shrinks vv on IME — the menu must
        // still clear the insets-reported keyboard top.
        expect(terminalSrc).toMatch(/if \(imeBottom > 0\) \{\s*visBottom = Math\.min\(visBottom, window\.innerHeight - imeBottom\);/);
    });
});

describe('selection-menu recognition: folded cross-row links and paths', () => {
    it('keeps a URL whose selection carries context text and is cut mid-link', () => {
        const url = 'https://example.com/long/path/continued';
        expect(urlsOverlappingSelection([url], 'see https://example.com/long/path/continu')).toEqual([url]);
        expect(urlsOverlappingSelection([url], 'https://example.com/long')).toEqual([url]);
        expect(urlsOverlappingSelection([url], 'read https://example.com/long/path/continued now')).toEqual([url]);
    });

    it('still excludes complete URLs that merely sit next to the selection', () => {
        expect(urlsOverlappingSelection(['https://unrelated.example/x'], 'hello world foo bar')).toEqual([]);
        expect(urlsOverlappingSelection(['https://docs.example.com/x'], 'see the docs here')).toEqual([]);
        // Adjacent links sharing only the scheme/domain stay excluded: the
        // shared run must be >= 12 chars AND contain a dot (codex #5 —
        // "https://" alone is 8 and used to pull in every adjacent link).
        expect(urlsOverlappingSelection(
            ['https://one.example/a', 'https://two.example/b'],
            'see https://one.example/a',
        )).toEqual(['https://one.example/a']);
        expect(urlsOverlappingSelection(['https://example.com/x'], 'example.com test')).toEqual([]);
    });

    it('recognizes bare relative paths with path shape, rejects slash prose', () => {
        expect(pathAnchoredOrShaped('src/app.js')).toBe(true);
        expect(pathAnchoredOrShaped('web/src/js')).toBe(true);
        expect(pathAnchoredOrShaped('/abs/x.js')).toBe(true);
        expect(pathAnchoredOrShaped('~/home/x')).toBe(true);
        expect(pathAnchoredOrShaped('./rel/x')).toBe(true);
        expect(pathAnchoredOrShaped('and/or')).toBe(false);
        expect(pathAnchoredOrShaped('TCP/IP')).toBe(false);
        expect(pathAnchoredOrShaped('plainword')).toBe(false);
        expect(pathLikeSelectionText('src/components/Sidebar/DeviceListItem.tsx')).toBe('src/components/Sidebar/DeviceListItem.tsx');
        expect(pathLikeSelectionText('and/or')).toBeNull();
    });

    it('normalizeTerminalPath joins bare relatives onto the session cwd', () => {
        const app = { sessions: [{ id: 's1', cwd: '/home/alice/proj' }], currentSessionId: 's1' };
        expect(normalizeTerminalPath(app, 'src/app.js')).toBe('/home/alice/proj/src/app.js');
        expect(normalizeTerminalPath(app, '/etc/passwd')).toBe('/etc/passwd');
        expect(normalizeTerminalPath(app, '~/x/y')).toBe('~/x/y');
        // Windows drive-absolute is already absolute — joining it onto the
        // cwd produced "cwd/C:/x" (codex #6).
        const win = { sessions: [{ id: 's1', cwd: 'C:\\work\\project' }], currentSessionId: 's1' };
        expect(normalizeTerminalPath(win, 'C:/src/app.js')).toBe('C:/src/app.js');
    });

    it('click recognition follows the same shape rule', () => {
        expect(pathAtLineColumn('edit src/app.js now', 9)).toEqual({ path: 'src/app.js', start: 5, end: 15 });
        expect(pathAtLineColumn('this and/or that', 9)).toBeNull();
    });
});

describe('IME visualViewport pan guard & offsetTop recovery', () => {
    const {
        _canAncestorScrollVertically,
        _installViewportScrollGuard,
        _ensureViewportTopAnchor,
        _clampAndroidVisualViewportScroll,
    } = fragmentClass(appSrc).prototype;

    function fireTouch(target, type, x, y, count = 1) {
        const touches = Array.from({ length: count }, () => ({ clientX: x, clientY: y }));
        const ev = new Event(type, { bubbles: true, cancelable: true });
        Object.defineProperty(ev, 'touches', { value: touches });
        target.dispatchEvent(ev);
        return ev;
    }

    afterEach(() => {
        vi.unstubAllGlobals();
        document.body.innerHTML = '';
        document.documentElement.removeAttribute('data-omt-ime-visible');
    });

    it('blocks upward/downward touch pan on empty ACP stream when IME is open, but allows genuine scrolling', () => {
        const viewport = new EventTarget();
        viewport.height = window.innerHeight - 300;
        viewport.offsetTop = 0;
        viewport.scale = 1;
        vi.stubGlobal('visualViewport', viewport);
        document.documentElement.dataset.omtImeVisible = '1';

        document.body.innerHTML = `
            <div id="app">
                <div class="acp-stream-wrap" style="overflow-y:auto">
                    <div class="acp-empty-state">Empty</div>
                </div>
            </div>`;
        const wrap = document.querySelector('.acp-stream-wrap');
        const empty = document.querySelector('.acp-empty-state');
        let sh = 400;
        let ch = 400;
        let st = 0;
        Object.defineProperty(wrap, 'scrollHeight', { get: () => sh, configurable: true });
        Object.defineProperty(wrap, 'clientHeight', { get: () => ch, configurable: true });
        Object.defineProperty(wrap, 'scrollTop', { get: () => st, set: (v) => { st = v; }, configurable: true });

        const app = {
            _shellInfo: { platform: 'android' },
            _canAncestorScrollVertically,
            _installViewportScrollGuard,
            _ensureViewportTopAnchor,
            _clampAndroidVisualViewportScroll,
        };
        app._installViewportScrollGuard();

        // 1. Empty ACP stream (scrollHeight === clientHeight): swiping up MUST be prevented
        fireTouch(empty, 'touchstart', 200, 500);
        const blockedEmpty = fireTouch(empty, 'touchmove', 200, 420);
        expect(blockedEmpty.defaultPrevented).toBe(true);
        fireTouch(empty, 'touchend', 200, 420, 0);

        // 2. Scrollable ACP stream with room below: swiping up MUST be allowed
        sh = 1200;
        st = 100;
        fireTouch(empty, 'touchstart', 200, 500);
        const allowedMid = fireTouch(empty, 'touchmove', 200, 420);
        expect(allowedMid.defaultPrevented).toBe(false);

        // 3. At bottom boundary (scrollTop + clientHeight >= scrollHeight): swiping up MUST be prevented
        st = 800;
        const blockedAtBottom = fireTouch(empty, 'touchmove', 200, 360);
        expect(blockedAtBottom.defaultPrevented).toBe(true);

        // 4. Reversing direction downward at bottom boundary (scrollTop > 0): MUST be allowed
        const allowedReverse = fireTouch(empty, 'touchmove', 200, 410);
        expect(allowedReverse.defaultPrevented).toBe(false);
        fireTouch(empty, 'touchend', 200, 410, 0);

        // 5. Horizontal swipe is never blocked
        sh = 400;
        st = 0;
        fireTouch(empty, 'touchstart', 200, 500);
        const allowedHoriz = fireTouch(empty, 'touchmove', 120, 495);
        expect(allowedHoriz.defaultPrevented).toBe(false);
        fireTouch(empty, 'touchend', 120, 495, 0);

        // 6. Pinch-zoomed (scale > 1) is never blocked
        viewport.scale = 1.5;
        fireTouch(empty, 'touchstart', 200, 500);
        const allowedZoom = fireTouch(empty, 'touchmove', 200, 420);
        expect(allowedZoom.defaultPrevented).toBe(false);
        fireTouch(empty, 'touchend', 200, 420, 0);
    });

    it('clamps non-zero visualViewport.offsetTop via top-origin anchor scrollIntoView in addition to window.scrollTo', () => {
        const viewport = new EventTarget();
        viewport.height = window.innerHeight - 300;
        viewport.offsetTop = 240;
        viewport.scale = 1;
        vi.stubGlobal('visualViewport', viewport);
        const scrollToSpy = vi.spyOn(window, 'scrollTo').mockImplementation(() => {});

        const app = {
            _shellInfo: { platform: 'android' },
            _ensureViewportTopAnchor,
            _clampAndroidVisualViewportScroll,
        };
        const anchor = app._ensureViewportTopAnchor();
        const intoViewSpy = vi.fn(() => { viewport.offsetTop = 0; });
        anchor.scrollIntoView = intoViewSpy;

        expect(app._clampAndroidVisualViewportScroll()).toBe(true);
        expect(scrollToSpy).toHaveBeenCalledWith(0, 0);
        expect(intoViewSpy).toHaveBeenCalledWith({ block: 'start', inline: 'nearest' });
        expect(viewport.offsetTop).toBe(0);
        scrollToSpy.mockRestore();
    });

    it('styles.css locks overscroll on .acp-stream-wrap and touch-action on .acp-header / .acp-empty-state', () => {
        expect(stylesSrc).toMatch(/\.acp-stream-wrap\s*\{[^}]*overscroll-behavior:\s*contain/);
        expect(stylesSrc).toMatch(/\.acp-header\s*\{[^}]*touch-action:\s*none/);
        expect(stylesSrc).toMatch(/\.acp-empty-state\s*\{[^}]*touch-action:\s*none/);
    });
});
