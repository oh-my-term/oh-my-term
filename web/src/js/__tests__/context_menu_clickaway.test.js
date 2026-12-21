// Context-menu click-away hardening (2026-11-11 field report): clicks in the
// term area could leave the session/device/group menus open. Root cause: the
// click-away listened for document-capture 'click', but three swallowers make
// that miss presses — (1) the terminal's release guard (terminal.js) eats
// synthesized taps at document-capture with stopImmediatePropagation, (2) the
// terminal's EARLIER window-capture mousedown interceptor (cmd/ctrl+click
// links) would outrank a same-event-type click-away, and (3) a touch
// long-press that opens the menu ends with a synthesized mousedown→click
// compat sequence that must not self-close the fresh menu. The fix registers
// the click-away at WINDOW capture on 'pointerdown' — window precedes
// document in the capture path, and pointer events are never part of the
// synthesized compat sequence.

// @vitest-environment jsdom
import { readSource } from './helpers/source.js';
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { readFileSync } from 'fs';
import { join } from 'path';

const __dirname = import.meta.dirname;

function loadFrom(file, marker) {
    const src = readFileSync(join(__dirname, '..', file), 'utf8');
    const start = src.indexOf(marker);
    if (start < 0) throw new Error('marker not found in ' + file);
    return src.slice(start);
}

const showSrc = loadFrom('sessions.js', "_positionToolbarSessionMenu(menu = document.getElementById('contextMenu')) {");
const hideSrc = loadFrom('sessions.js', 'hideContextMenu() {');
const sidebarSrc = loadFrom('sidebar.js', 'toggleMenu() {');

function makeApp() {
    const App = new Function(`
        return class CtxHarness {
            constructor() {
                this.sessions = [{ id: 's1', name: 'sh', status: 'running' }];
                this.terminals = { s1: {} };
                this._sessionTHtml = (k) => k;
                this._hideMoveGroupMenu = () => {};
                this._setMenuAnchor = () => {};
                this._clearMenuAnchor = () => {};
            }
            ${showSrc}
            ${hideSrc}
        };`)();
    return new App();
}

function makeSidebarApp() {
    const App = new Function(`
        return class SidebarHarness {
            // The real _sync* methods ride along with the sliced fragment
            // and call the translator — give them one.
            _sidebarT(key) { return key; }
            _hideTerminalSelectionOverlay() {}
            ${sidebarSrc}
        };`)();
    return new App();
}

const termArea = () => {
    const el = document.createElement('div');
    el.className = 'xterm';
    document.body.appendChild(el);
    return el;
};

beforeEach(() => {
    document.body.innerHTML = '<div id="contextMenu"></div>'
        + '<div id="moveGroupMenu"></div><div id="groupContextMenu"></div>';
});

afterEach(() => { vi.useRealTimers(); });

function openMenu() {
    const app = makeApp();
    app.showContextMenu('s1', 10, 10);
    return app;
}

describe('click-away survives event swallowers', () => {
    it('a pointerdown in the term area closes the menu even with an earlier window-capture mousedown interceptor (terminal cmd+click path)', () => {
        vi.useFakeTimers();
        // Simulates terminal.js windowMouseDownCapture: registered BEFORE
        // the menu opens, on window capture, swallowing the mousedown with
        // stopImmediatePropagation — a same-event-type click-away registered
        // later would never see the press.
        const hostile = (e) => {
            if (e.type !== 'mousedown') return;
            e.preventDefault();
            e.stopImmediatePropagation();
        };
        window.addEventListener('mousedown', hostile, true);
        const app = openMenu();
        vi.advanceTimersByTime(1); // setTimeout(0) click-away registration

        termArea().dispatchEvent(new MouseEvent('pointerdown', { bubbles: true }));
        vi.advanceTimersByTime(200); // 130ms fade-out
        expect(document.getElementById('contextMenu').style.display).toBe('none');
        window.removeEventListener('mousedown', hostile, true);
    });

    it('a document-capture guard (release-guard shape) cannot stop the close either', () => {
        vi.useFakeTimers();
        const hostile = (e) => {
            e.preventDefault();
            e.stopImmediatePropagation();
        };
        document.addEventListener('pointerdown', hostile, true);
        const app = openMenu();
        vi.advanceTimersByTime(1);
        termArea().dispatchEvent(new MouseEvent('pointerdown', { bubbles: true }));
        vi.advanceTimersByTime(200);
        expect(document.getElementById('contextMenu').style.display).toBe('none');
        document.removeEventListener('pointerdown', hostile, true);
    });

    it('the synthesized mousedown of a long-press release does NOT close the fresh menu (touch open path)', () => {
        vi.useFakeTimers();
        // Touch long-press opens the menu; on release the WebView synthesizes
        // mousedown → mouseup → click (no pointer events). The click-away is
        // pointerdown-only, so the menu must survive the compat sequence.
        const app = openMenu();
        vi.advanceTimersByTime(1);
        const row = document.createElement('div');
        row.className = 'session-item';
        document.body.appendChild(row);
        row.dispatchEvent(new MouseEvent('mousedown', { bubbles: true }));
        row.dispatchEvent(new MouseEvent('mouseup', { bubbles: true }));
        row.dispatchEvent(new MouseEvent('click', { bubbles: true }));
        vi.advanceTimersByTime(300);
        expect(document.getElementById('contextMenu').style.display).toBe('block');
        // Cleanup: close via the real path so the click-away unwinds.
        app.hideContextMenu();
        vi.advanceTimersByTime(200);
    });

    it('a touch press outside the menu closes it (pointerdown fires on touch)', () => {
        vi.useFakeTimers();
        const app = openMenu();
        vi.advanceTimersByTime(1);
        termArea().dispatchEvent(new MouseEvent('pointerdown', { bubbles: true }));
        vi.advanceTimersByTime(200);
        expect(document.getElementById('contextMenu').style.display).toBe('none');
    });

    it('a press on the menu itself does not close it', () => {
        vi.useFakeTimers();
        const app = openMenu();
        vi.advanceTimersByTime(1);
        document.getElementById('contextMenu')
            .dispatchEvent(new MouseEvent('pointerdown', { bubbles: true }));
        vi.advanceTimersByTime(200);
        expect(document.getElementById('contextMenu').style.display).toBe('block');
        // The click-away stays armed for an inside press — tear it down so
        // it does not leak into the next test's window.
        app.hideContextMenu();
        vi.advanceTimersByTime(200);
    });

    it('reopening mid-fade keeps the new menu up (no self-close)', () => {
        vi.useFakeTimers();
        const app = openMenu();
        vi.advanceTimersByTime(1);
        termArea().dispatchEvent(new MouseEvent('pointerdown', { bubbles: true }));
        // Fade is pending; immediately right-click another session row.
        app.showContextMenu('s1', 10, 10);
        vi.advanceTimersByTime(500);
        expect(document.getElementById('contextMenu').style.display).toBe('block');
    });
});

describe('header menu lifecycle (codex r2)', () => {
    const tick = () => new Promise((r) => setTimeout(r, 5));
    const openHeader = () => {
        document.body.innerHTML = '<div class="menu-wrap">'
            + '<button class="menu-btn"><svg><circle></circle></svg></button>'
            + '<div id="headerMenu"></div></div>'
            + '<div id="outside"></div>';
        const app = makeSidebarApp();
        // Count through an object reference: a bare `let closes` destructured
        // into the test would be a value snapshot that never sees increments.
        const counter = { closes: 0 };
        const origClose = app.closeMenu.bind(app);
        app.closeMenu = () => { counter.closes++; origClose(); };
        return { app, counter };
    };

    it('the armed click-away closes the open header menu for an outside target (direct invocation)', async () => {
        // Direct handler call: in the vitest jsdom sandbox the fragment's
        // setTimeout-domain window and the test-domain window diverge for
        // this harness, so a DOM dispatch here would not exercise the
        // product listener (the session-menu cases above DO cover the real
        // element-dispatch → window-capture path with the same product
        // pattern). This case pins the handler's own behavior.
        const { app, counter } = openHeader();
        app.toggleMenu();
        await tick(); // arm the click-away
        expect(typeof app._menuClickAway).toBe('function');
        app._menuClickAway({ target: document.getElementById('outside') });
        expect(counter.closes).toBe(1);
        expect(document.getElementById('headerMenu').classList.contains('open')).toBe(false);
    });

    it('a press on the button icon (svg/path target) does not close via click-away', async () => {
        const { app, counter } = openHeader();
        app.toggleMenu();
        await tick();
        document.querySelector('.menu-btn svg')
            .dispatchEvent(new MouseEvent('pointerdown', { bubbles: true }));
        expect(counter.closes).toBe(0);
        expect(document.getElementById('headerMenu').classList.contains('open')).toBe(true);
        app.closeMenu();
        await tick();
    });

    it('a fast open→close→open→close cycle leaks no stale click-away listener', async () => {
        const { app, counter } = openHeader();
        app.toggleMenu();
        app.closeMenu();
        app.toggleMenu();
        app.closeMenu();
        await tick(); // both arming timers must have been cancelled
        const baseline = counter.closes; // the two explicit closes
        // Any stale listener would still call closeMenu (and count) on an
        // outside press even though the menu is already closed.
        document.getElementById('outside')
            .dispatchEvent(new MouseEvent('pointerdown', { bubbles: true }));
        app._menuClickAway && app._menuClickAway({ target: document.getElementById('outside') });
        expect(counter.closes).toBe(baseline);
    });
});

describe('every click-away site uses the window-capture pointerdown form', () => {
    // Shape pins: the same defect class exists at six sites; keep them on
    // window-capture pointerdown, never back on document 'click' or the
    // swallowable mousedown/touchstart pair.
    const sources = {
        'sessions.js': readSource('js/sessions.js'),
        'devices.js': readSource('js/devices.js'),
        'sidebar.js': readSource('js/sidebar.js'),
    };

    it('sessions.js registers the session + group + device-filter click-aways on window pointerdown', () => {
        expect(sources['sessions.js'].match(/window\.addEventListener\('pointerdown', handler, true\)/g)?.length).toBe(3);
        expect(sources['sessions.js']).not.toContain("document.addEventListener('click', handler, true)");
        expect(sources['sessions.js']).not.toContain("window.addEventListener('mousedown', handler, true)");
    });

    it('devices.js registers the device + device-group + tooltip dismissers on window pointerdown', () => {
        // Three sites: deviceContextMenu, deviceGroupContextMenu, and the
        // status-dot tooltip (all three name their listener `handler`).
        expect(sources['devices.js'].match(/window\.addEventListener\('pointerdown', handler, true\)/g)?.length).toBe(3);
        expect(sources['devices.js']).not.toContain("document.addEventListener('click', handler, true)");
        expect(sources['devices.js']).not.toContain("window.addEventListener('mousedown', handler, true)");
        expect(sources['devices.js']).not.toContain("document.addEventListener('click', this._deviceTooltipOutsideHandler, true)");
    });

    it('sidebar.js registers the header-menu click-away on window pointerdown', () => {
        expect(sources['sidebar.js']).toContain("window.addEventListener('pointerdown', this._menuClickAway, true)");
        expect(sources['sidebar.js']).not.toContain("document.addEventListener('click', this._menuClickAway, true)");
        // The menu button contains an inline SVG: the guard must be a
        // contains() check, not target identity.
        expect(sources['sidebar.js']).toContain('menuBtn.contains(e.target)');
    });
});
