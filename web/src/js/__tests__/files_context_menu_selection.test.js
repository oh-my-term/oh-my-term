// @vitest-environment jsdom
import { describe, it, expect, beforeEach, vi } from 'vitest';
import { readSource } from './helpers/source.js';

const filesSource = readSource('js/files.js');
const css = readSource('styles.css');

function loadApp() {
    globalThis.window = globalThis;
    const src = `
        class Harness {
            constructor() {
                this._currentFileItems = {
                    '/tmp/a.txt': { name: 'a.txt', is_dir: false, size: 1 },
                    '/tmp/manual.pdf': { name: 'manual.pdf', is_dir: false, size: 1 },
                };
            }
            escHtml(s) { return String(s).replace(/[&<>"']/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c])); }
            escAttr(s) { return this.escHtml(s); }
            _isMediaFile() { return false; }
            ${filesSource}
        }
        return new Harness();
    `;
    return new Function(src)();
}

describe('Files context menu selection guard', () => {
    beforeEach(() => {
        document.body.innerHTML = '<div id="fileContextMenu"></div>';
    });

    it('clears any native text selection when opening the file context menu', () => {
        const app = loadApp();
        const removeAllRanges = vi.fn();
        vi.spyOn(window, 'getSelection').mockReturnValue({ removeAllRanges });
        app.showFileContextMenu({ clientX: 10, clientY: 20, preventDefault() {}, stopPropagation() {} }, '/tmp/a.txt');
        expect(removeAllRanges).toHaveBeenCalled();
    });

    it('marks file rows and file row children as non-selectable on touch devices', () => {
        expect(css).toMatch(/\.file-item,\s*\.file-item\s+\*/);
        expect(css).toMatch(/user-select\s*:\s*none/);
        expect(css).toMatch(/-webkit-user-select\s*:\s*none/);
        expect(css).toMatch(/-webkit-touch-callout\s*:\s*none/);
    });

    it('hides the edit action for pdf previews', () => {
        const app = loadApp();
        app.showFileContextMenu({ clientX: 10, clientY: 20, preventDefault() {}, stopPropagation() {} }, '/tmp/manual.pdf');
        const menuText = document.getElementById('fileContextMenu').textContent;
        expect(menuText).toContain('View');
        expect(menuText).toContain('Download');
        expect(menuText).not.toContain('Edit');
    });

// gitea #10 Files batch: iOS touch long-press never produces a DOM
// contextmenu (WebKit), so file rows had no menu entry on iPad/iPhone. The
// touchstart delegate arms a 500ms single-finger stationary press; these pin
// the gesture contract: fire window, every abort path, the release-click
// swallow, the Android double-fire dedupe, and the desktop path untouched.
describe('Files touch long-press (gitea #10)', () => {
    function rowEl(path = '/tmp/a.txt') {
        const el = document.createElement('div');
        el.setAttribute('data-act', 'file-item');
        el.setAttribute('data-path', path);
        el.setAttribute('data-kind', 'file');
        document.body.appendChild(el);
        return el;
    }
    const fireTouch = (type, props = {}) => {
        const ev = new Event(type, { cancelable: true });
        Object.assign(ev, props);
        document.dispatchEvent(ev);
    };
    function withGesture(fn) {
        document.body.innerHTML = '<div id="fileContextMenu"></div><div id="fileList"></div>';
        const app = loadApp();
        app._activeFilesSessionId = 'sess-1';
        app.fileOpen = vi.fn();
        const handlers = app._dataActFiles();
        const el = rowEl();
        const fireStart = (touches) => handlers.touchstart['file-item'](el, { touches });
        const menuText = () => document.getElementById('fileContextMenu').textContent;
        const menuHasContent = () => menuText().length > 0;
        try {
            fn({ app, el, fireStart, menuText, menuHasContent });
        } finally {
            app._cancelFileLongPress?.();
            el.remove();
        }
    }
    const t = (x, y) => ({ clientX: x, clientY: y });

    it('opens the menu at 500ms with a stationary single finger (no contextmenu needed)', () => {
        vi.useFakeTimers();
        withGesture(({ app, fireStart, menuHasContent }) => {
            fireStart([t(100, 200)]);
            vi.advanceTimersByTime(499);
            expect(menuHasContent()).toBe(false);
            vi.advanceTimersByTime(1);
            expect(menuHasContent()).toBe(true);
            expect(app._longPressClickPending).toBe(true); // release click swallowed
        });
        vi.useRealTimers();
    });

    it('a short tap never opens the menu', () => {
        vi.useFakeTimers();
        withGesture(({ fireStart, menuHasContent }) => {
            fireStart([t(100, 200)]);
            document.dispatchEvent(new Event('touchend'));
            vi.advanceTimersByTime(800);
            expect(menuHasContent()).toBe(false);
        });
        vi.useRealTimers();
    });

    it('movement beyond the slop cancels (scroll wins)', () => {
        vi.useFakeTimers();
        withGesture(({ fireStart, menuHasContent }) => {
            fireStart([t(100, 200)]);
            fireTouch('touchmove', { touches: [t(110, 200)] });
            vi.advanceTimersByTime(800);
            expect(menuHasContent()).toBe(false);
        });
        vi.useRealTimers();
    });

    it('a second finger cancels', () => {
        vi.useFakeTimers();
        withGesture(({ fireStart, menuHasContent }) => {
            fireStart([t(100, 200)]);
            fireTouch('touchmove', { touches: [t(100, 200), t(300, 400)] });
            vi.advanceTimersByTime(800);
            expect(menuHasContent()).toBe(false);
        });
        vi.useRealTimers();
    });

    it('touchcancel aborts', () => {
        vi.useFakeTimers();
        withGesture(({ fireStart, menuHasContent }) => {
            fireStart([t(100, 200)]);
            document.dispatchEvent(new Event('touchcancel'));
            vi.advanceTimersByTime(800);
            expect(menuHasContent()).toBe(false);
        });
        vi.useRealTimers();
    });

    it('a rerender mid-press cancels (the pressed row is being replaced)', () => {
        vi.useFakeTimers();
        withGesture(({ app, fireStart, menuHasContent }) => {
            fireStart([t(100, 200)]);
            app._renderFileList([], '/tmp');
            vi.advanceTimersByTime(800);
            expect(menuHasContent()).toBe(false);
        });
        vi.useRealTimers();
    });

    it('a fired press does not open the file on release, and the menu actions still work', () => {
        vi.useFakeTimers();
        withGesture(({ app, fireStart, menuHasContent }) => {
            fireStart([t(100, 200)]);
            vi.advanceTimersByTime(500);
            expect(menuHasContent()).toBe(true);
            // The release: cancelable touchend is prevented (no click-away,
            // no open) — the guard flag stands for any click still synthesized.
            let prevented = false;
            fireTouch('touchend', { preventDefault() { prevented = true; } });
            expect(prevented).toBe(true);
            expect(app._longPressClickPending).toBe(true);
            // The NEXT interaction with the menu works: choosing View opens.
            const viewItem = document.querySelector('[data-act="file-ctx-view"]');
            expect(viewItem).not.toBeNull();
            const handlers = app._dataActFiles();
            handlers.click['file-ctx-view'](viewItem);
            expect(app.fileOpen).toHaveBeenCalledWith('/tmp/a.txt');
        });
        vi.useRealTimers();
    });

    it('Android double-fire dedupe: a contextmenu right after the touch press does not reopen', () => {
        vi.useFakeTimers();
        withGesture(({ app, fireStart, menuHasContent }) => {
            const menu = document.getElementById('fileContextMenu');
            fireStart([t(100, 200)]);
            vi.advanceTimersByTime(500);
            expect(menuHasContent()).toBe(true);
            const htmlAfterPress = menu.innerHTML;
            // The system contextmenu arrives for the SAME row: suppressed.
            const handlers = app._dataActFiles();
            let prevented = false;
            handlers.contextmenu['file-item'](app.el || document.querySelector('[data-act="file-item"]'),
                { preventDefault() { prevented = true; } });
            expect(prevented).toBe(true);
            expect(menu.innerHTML).toBe(htmlAfterPress); // not rebuilt/flickered
        });
        vi.useRealTimers();
    });

    it('the Android contextmenu echo does not close the just-opened menu (review P1, real closer chain)', () => {
        vi.useFakeTimers();
        withGesture(({ app, menuHasContent }) => {
            const menu = document.getElementById('fileContextMenu');
            app.showFileContextMenu({ clientX: 10, clientY: 20, preventDefault() {}, stopPropagation() {} }, '/tmp/a.txt');
            vi.advanceTimersByTime(1); // closer registers on setTimeout(0)
            expect(menu.style.display).toBe('block');
            // The touch press JUST fired (dedupe window open): the system
            // contextmenu echo bubbles to the capture-phase closer.
            app._fileLongPressCtxAt = Date.now();
            const row = document.querySelector('[data-act="file-item"]');
            row.dispatchEvent(new Event('contextmenu', { bubbles: true }));
            expect(menu.style.display).toBe('block'); // NOT closed
            // Outside the window (or with no touch press) the same event
            // still closes the menu — the closer itself is intact.
            app._fileLongPressCtxAt = 0;
            row.dispatchEvent(new Event('contextmenu', { bubbles: true }));
            expect(menu.style.display).toBe('none');
        });
        vi.useRealTimers();
    });

    it('special-character and Windows paths still open (review P2: no escaped selector)', () => {
        for (const p of ['/tmp/a&b.txt', "/tmp/it's.txt", 'C:\\Users\\test\\a.txt']) {
            document.body.innerHTML = '<div id="fileContextMenu"></div><div id="fileList"></div>';
            const app = loadApp();
            app._activeFilesSessionId = 'sess-1';
            const el = document.createElement('div');
            el.setAttribute('data-act', 'file-item');
            el.setAttribute('data-path', p);
            el.setAttribute('data-kind', 'file');
            document.body.appendChild(el);
            vi.useFakeTimers();
            app._startFileLongPress(el, { touches: [{ clientX: 5, clientY: 5 }] });
            vi.advanceTimersByTime(500);
            expect(document.getElementById('fileContextMenu').textContent.length).toBeGreaterThan(0);
            app._cancelFileLongPress();
            vi.useRealTimers();
            el.remove();
        }
    });

    it('a STATIONARY second finger landing anywhere cancels (review P2)', () => {
        vi.useFakeTimers();
        withGesture(({ fireStart, menuHasContent }) => {
            fireStart([t(100, 200)]);
            // Second finger lands OUTSIDE file rows (delegate never sees it)
            // and does not move: the gesture's own document touchstart
            // listener must kill the press.
            const ev = new Event('touchstart', { bubbles: true });
            ev.touches = [t(100, 200), t(400, 500)];
            document.body.dispatchEvent(ev);
            vi.advanceTimersByTime(800);
            expect(menuHasContent()).toBe(false);
        });
        vi.useRealTimers();
    });

    it('a touchcancel after the menu opens cleans up and does not swallow the next touch (review P2)', () => {
        vi.useFakeTimers();
        withGesture(({ fireStart, menuHasContent }) => {
            fireStart([t(100, 200)]);
            vi.advanceTimersByTime(500);
            expect(menuHasContent()).toBe(true);
            // System gesture steals the touch AFTER the menu opened.
            document.dispatchEvent(new Event('touchcancel'));
            // The NEXT gesture's release must not be preventDefault-ed by
            // the dead gesture's stale touchend listener.
            const next = new Event('touchend', { cancelable: true });
            document.dispatchEvent(next);
            expect(next.defaultPrevented).toBe(false);
        });
        vi.useRealTimers();
    });

    it('directory rows open a directory menu (Open, not View)', () => {
        vi.useFakeTimers();
        withGesture(({ app, fireStart, menuText }) => {
            const el = document.querySelector('[data-act="file-item"]');
            el.setAttribute('data-kind', 'dir');
            app._currentFileItems['/tmp/docs'] = { name: 'docs', is_dir: true, size: 0 };
            el.setAttribute('data-path', '/tmp/docs');
            fireStart([t(100, 200)]);
            vi.advanceTimersByTime(500);
            expect(menuText()).toContain('Open');
        });
        vi.useRealTimers();
    });

    it('the view-switch teardown hook is wired first thing in switchView (source invariant)', () => {
        // switchView's full run needs the whole app harness; the wiring is
        // what matters — the cancel must be at the top, before any branch
        // can leave the Files surface with a live press behind.
        const start = filesSource.indexOf('switchView(view) {');
        expect(start).toBeGreaterThan(0);
        const head = filesSource.slice(start, start + 400);
        expect(head).toContain('_cancelFileLongPress?.()');
    });

    it('desktop right-click still opens the menu directly (no touch state required)', () => {
        withGesture(({ app, menuHasContent }) => {
            const el = document.querySelector('[data-act="file-item"]');
            const handlers = app._dataActFiles();
            handlers.contextmenu['file-item'](el, { clientX: 5, clientY: 6, preventDefault() {}, stopPropagation() {} });
            expect(menuHasContent()).toBe(true);
        });
    });

    it('shows the full wrappable filename header in the context menu and clamps coordinates', () => {
        const app = loadApp();
        const longName = 'super_long_archive_report_2026_12_30_final_verified_build_output.tar.gz';
        app._currentFileItems['/tmp/' + longName] = { name: longName, is_dir: false, size: 1024 };
        app.showFileContextMenu({ clientX: -10, clientY: -5, preventDefault() {}, stopPropagation() {} }, '/tmp/' + longName);
        const menu = document.getElementById('fileContextMenu');
        const header = menu.querySelector('.ctx-file-header .ctx-file-name');
        expect(header).toBeTruthy();
        expect(header.textContent).toBe(longName);
        expect(parseInt(menu.style.left, 10)).toBeGreaterThanOrEqual(4);
        expect(parseInt(menu.style.top, 10)).toBeGreaterThanOrEqual(4);
    });

    it('marks long filenames for smaller 2-line rendering while leaving short names normal', () => {
        const app = loadApp();
        expect(app._fileNameVisualLen('ai')).toBe(2);
        expect(app._fileNameVisualLen('very_long_filename_here.txt')).toBeGreaterThanOrEqual(18);
        expect(app._fileNameVisualLen('中文长文件名测试报告文档.pdf')).toBeGreaterThanOrEqual(18);
        expect(css).toContain('-webkit-line-clamp: 2');
        expect(css).toContain('.fi-name.is-long-name');
        expect(css).toContain('.ctx-file-header');
    });
});
});
