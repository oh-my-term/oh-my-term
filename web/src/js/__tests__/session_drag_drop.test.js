// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { readSource } from './helpers/source.js';

const sessionsSource = readSource('js/sessions.js');

function loadApp() {
    const src = `
        class Harness {
            constructor() {
                this._setMenuAnchor = () => {}; this._clearMenuAnchor = () => {};
                this.sessions = [
                    { id: 'sess-1', name: 'one', group_name: '', cmd: 'bash', status: 'running' },
                    { id: 'sess-2', name: 'two', group_name: '', cmd: 'bash', status: 'running' },
                ];
                this.currentSessionId = null;
                this.terminals = {};
                this._showAttachedOnlySessions = false;
                this._touchDragInstalled = false;
            }
            escHtml(s) { return String(s); }
            escAttr(s) { return String(s); }
            jsArg(v) { return JSON.stringify(v); }
            _loadGroupOrder() { return []; }
            _loadSessionOrder() { return []; }
            _syncAttachedOnlyButton() {}
            _setupTouchDragDrop() {}
            _isSessionAttached() { return false; }
            _moveSessionToGroup() {}
            _saveSessionOrder() {}
            _sessionT(key) { return key; }
            ${sessionsSource}
        }
        return new Harness();
    `;
    return new Function(src)();
}

function pointer(type, opts = {}) {
    return new PointerEvent(type, {
        bubbles: true,
        cancelable: true,
        pointerType: 'mouse',
        pointerId: 1,
        ...opts,
    });
}

function touch(type, { x = 20, y = 20 } = {}) {
    const event = new Event(type, { bubbles: true, cancelable: true });
    const point = { clientX: x, clientY: y };
    Object.defineProperty(event, 'touches', { value: type === 'touchend' ? [] : [point] });
    Object.defineProperty(event, 'changedTouches', { value: [point] });
    return event;
}

describe('session pointer drag-and-drop ordering', () => {
    beforeEach(() => {
        vi.useFakeTimers();
        // Reorder persists to localStorage; isolate each case so an earlier
        // case's order doesn't leak in via the real _loadSessionOrder (the
        // Harness mock is overridden by the inlined sessions.js definition).
        localStorage.clear();
        document.body.innerHTML = '<div id="sessionList"></div>';
        document.body.innerHTML = '<div id="sessionList"></div><div id="contextMenu"></div><div id="moveGroupMenu"></div><div id="groupContextMenu"></div>';
        document.elementFromPoint = vi.fn().mockReturnValue(null);
        document.elementsFromPoint = vi.fn().mockReturnValue([]);
    });

    afterEach(() => {
        vi.clearAllTimers();
        vi.useRealTimers();
    });

    it('shows a bottom insertion marker and reorders after pointerup on the lower half of a session', () => {
        const app = loadApp();
        const saveOrder = vi.spyOn(app, '_saveSessionOrder');
        app.renderSessionList();

        const list = document.getElementById('sessionList');
        list.setPointerCapture = vi.fn();
        list.releasePointerCapture = vi.fn();

        const items = [...document.querySelectorAll('.session-item')];
        const dragItem = items[0];
        const targetItem = items[1];
        const dragHandle = dragItem.querySelector('.drag-handle');
        // clientY 135 lands in the lower half of a 100..140 row → "after".
        targetItem.getBoundingClientRect = () => ({ top: 100, bottom: 140, height: 40 });

        // pointerdown on the drag-handle arms the drag (adds .dragging).
        dragHandle.dispatchEvent(pointer('pointerdown', { clientX: 5, clientY: 10 }));
        expect(dragItem.classList.contains('dragging')).toBe(true);

        // pointermove over the target reveals the insertion marker.
        document.elementFromPoint.mockReturnValue(targetItem);
        targetItem.dispatchEvent(pointer('pointermove', { clientX: 50, clientY: 135 }));
        expect(targetItem.classList.contains('drag-over-after')).toBe(true);

        // pointerup commits the reorder and persists.
        targetItem.dispatchEvent(pointer('pointerup', { clientX: 50, clientY: 135 }));

        const order = [...document.querySelectorAll('.session-item')].map((el) => el.dataset.sessionId);
        expect(order).toEqual(['sess-2', 'sess-1']);
        expect(saveOrder).toHaveBeenCalled();
    });

    it('reorders above the target when pointerup lands on the upper half', () => {
        const app = loadApp();
        const saveOrder = vi.spyOn(app, '_saveSessionOrder');
        app.renderSessionList();
        const list = document.getElementById('sessionList');
        list.setPointerCapture = vi.fn();
        list.releasePointerCapture = vi.fn();

        const items = [...document.querySelectorAll('.session-item')];
        // drag sess-2 above sess-1
        const dragItem = items[1];
        const targetItem = items[0];
        targetItem.getBoundingClientRect = () => ({ top: 100, bottom: 140, height: 40 });

        dragItem.querySelector('.drag-handle').dispatchEvent(pointer('pointerdown', { clientY: 110 }));
        document.elementFromPoint.mockReturnValue(targetItem);
        targetItem.dispatchEvent(pointer('pointermove', { clientY: 105 })); // upper half → before
        expect(targetItem.classList.contains('drag-over-before')).toBe(true);
        targetItem.dispatchEvent(pointer('pointerup', { clientY: 105 }));

        const order = [...document.querySelectorAll('.session-item')].map((el) => el.dataset.sessionId);
        expect(order).toEqual(['sess-2', 'sess-1']);
        expect(saveOrder).toHaveBeenCalled();
    });

    it('does not arm a drag for touch pointers (left to _setupTouchDragDrop)', () => {
        const app = loadApp();
        app.renderSessionList();
        const items = [...document.querySelectorAll('.session-item')];
        items[0].querySelector('.drag-handle').dispatchEvent(
            new PointerEvent('pointerdown', { bubbles: true, pointerType: 'touch', pointerId: 2 }),
        );
        expect(items[0].classList.contains('dragging')).toBe(false);
    });

    it('touch drag skips the transformed source row and persists the underlying drop target', () => {
        const app = loadApp();
        const saveOrder = vi.spyOn(app, '_saveSessionOrder');
        app.renderSessionList();

        const items = [...document.querySelectorAll('.session-item')];
        const dragItem = items[0];
        const targetItem = items[1];
        const dragHandle = dragItem.querySelector('.drag-handle');
        const list = document.getElementById('sessionList');

        dragHandle.dispatchEvent(touch('touchstart', { y: 10 }));
        vi.advanceTimersByTime(251);
        expect(dragItem.classList.contains('dragging')).toBe(true);

        // CSS transform moves dragItem under the finger, so it is the first
        // hit-test result. The real drop target remains underneath it.
        document.elementFromPoint.mockReturnValue(dragItem);
        document.elementsFromPoint.mockReturnValue([dragHandle, dragItem, targetItem]);
        list.dispatchEvent(touch('touchmove', { y: 135 }));
        list.dispatchEvent(touch('touchend', { y: 135 }));

        const order = [...document.querySelectorAll('.session-item')].map((el) => el.dataset.sessionId);
        expect(order).toEqual(['sess-2', 'sess-1']);
        expect(saveOrder).toHaveBeenCalledTimes(1);
        expect(JSON.parse(localStorage.getItem('terminalSessionOrder'))).toEqual(['sess-2', 'sess-1']);
    });

    it('touch drop between items 4 and 5 inserts as the 4th, not the 5th', () => {
        // Regression: touchend placed by drag direction (fromIdx < toIdx →
        // after), so dragging item 1 down with the finger on the top half of
        // item 5 landed AFTER item 5. Placement must follow the finger's
        // half-split within the target row, like the mouse path.
        const app = loadApp();
        app.sessions = ['a', 'b', 'c', 'd', 'e'].map((n, i) => (
            { id: `sess-${i + 1}`, name: n, group_name: '', cmd: 'bash', status: 'running' }
        ));
        app.renderSessionList();
        const list = document.getElementById('sessionList');

        const items = [...document.querySelectorAll('.session-item')];
        const dragItem = items[0];       // sess-1
        const targetItem = items[4];     // sess-5, finger on its top half

        dragItem.querySelector('.drag-handle').dispatchEvent(touch('touchstart', { y: 10 }));
        vi.advanceTimersByTime(251);
        expect(dragItem.classList.contains('dragging')).toBe(true);

        // Row height 40, top 100 → midpoint 120. Finger at 105 = top half of
        // sess-5, i.e. visually "between 4 and 5".
        targetItem.getBoundingClientRect = () => ({ top: 100, bottom: 140, height: 40 });
        document.elementFromPoint.mockReturnValue(dragItem);
        document.elementsFromPoint.mockReturnValue([dragItem, targetItem]);
        list.dispatchEvent(touch('touchmove', { y: 105 }));
        expect(targetItem.classList.contains('drag-over-before')).toBe(true);
        list.dispatchEvent(touch('touchend', { y: 105 }));

        const order = [...document.querySelectorAll('.session-item')].map((el) => el.dataset.sessionId);
        expect(order).toEqual(['sess-2', 'sess-3', 'sess-4', 'sess-1', 'sess-5']);
        expect(JSON.parse(localStorage.getItem('terminalSessionOrder'))).toEqual(
            ['sess-2', 'sess-3', 'sess-4', 'sess-1', 'sess-5'],
        );
    });

    it('long-press on the drag handle does not open the session menu mid-drag', () => {
        // Regression: the drag arms at 250ms, but Android fires contextmenu at
        // ~500ms with a touch slop (~20px) wider than our arm-cancel threshold
        // (8px). A slight finger drift translates the row, so the contextmenu
        // hit-test lands on the row body — bypassing the handle's guard — and
        // the menu popped on top of the drag. showContextMenu must refuse
        // while a drag is armed.
        const app = loadApp();
        app.renderSessionList();
        const list = document.getElementById('sessionList');

        const items = [...document.querySelectorAll('.session-item')];
        const dragItem = items[0];
        dragItem.getBoundingClientRect = () => ({ top: 100, bottom: 140, height: 40 });

        dragItem.querySelector('.drag-handle').dispatchEvent(touch('touchstart', { y: 10 }));
        vi.advanceTimersByTime(251);
        expect(app._sessionDragging).toBe(true);

        // Finger drifts 3px (< arm-cancel 8px, < Android slop): the row
        // translates and the contextmenu target becomes the row body.
        document.elementFromPoint.mockReturnValue(dragItem);
        document.elementsFromPoint.mockReturnValue([dragItem]);
        list.dispatchEvent(touch('touchmove', { y: 13 }));
        expect(dragItem.style.transform).toBe('translateY(3px)');

        // jsdom cannot run the row's inline oncontextmenu (it references the
        // global `app`, which the harness does not define), so exercise the
        // guard directly — the row→showContextMenu wiring is asserted in the
        // 'drag-handle long-press' test below.
        app.showContextMenu(dragItem.dataset.sessionId, 10, 10);
        expect(document.getElementById('contextMenu').style.display).not.toBe('block');

        // Same call with no drag armed still opens the menu (intended row
        // long-press UX on touch).
        app._sessionDragging = false;
        app.showContextMenu(dragItem.dataset.sessionId, 10, 10);
        expect(document.getElementById('contextMenu').style.display).toBe('block');
    });

    it('drag-handle long-press (contextmenu) does not open the session menu', () => {
        // Regression: on touch, android fires a contextmenu event on long-press;
        // it bubbled to the session-item oncontextmenu and opened the menu on top
        // of the drag handle, stealing the gesture. The handle now stops it.
        const app = loadApp();
        app.renderSessionList();
        const item = document.querySelector('.session-item');
        const handle = item.querySelector('.drag-handle');
        // Assert the delegated wiring directly: the handle's own data-act
        // guard wins the nearest-match lookup (its contextmenu handler stops
        // the event); the row's action opens the menu.
        expect(handle.getAttribute('data-act')).toBe('drag-handle');
        expect(item.getAttribute('data-act')).toBe('session-item');
        const actions = app._dataActSessions();
        expect(String(actions.contextmenu['drag-handle'])).toMatch(/stopPropagation/);
        expect(String(actions.contextmenu['session-item'])).toMatch(/showContextMenu/);
    });

    it('installs pointer listeners once across re-renders (no duplicate finishDrop)', () => {
        const app = loadApp();
        app.renderSessionList();
        app.renderSessionList(); // re-render must NOT re-add pointer listeners
        const list = document.getElementById('sessionList');
        list.setPointerCapture = vi.fn();
        list.releasePointerCapture = vi.fn();
        const saveOrder = vi.spyOn(app, '_saveSessionOrder');
        const items = [...document.querySelectorAll('.session-item')];
        items[1].getBoundingClientRect = () => ({ top: 100, bottom: 140, height: 40 });

        items[0].querySelector('.drag-handle').dispatchEvent(pointer('pointerdown', { clientY: 10 }));
        document.elementFromPoint = vi.fn().mockReturnValue(items[1]);
        items[1].dispatchEvent(pointer('pointerup', { clientY: 135 }));

        // Regression: without the _pointerDragInstalled guard, each render adds
        // another listener and finishDrop (hence _saveSessionOrder) fires N times.
        expect(saveOrder).toHaveBeenCalledTimes(1);
    });

    it('skips list rebuild mid-drag so the dropped node does not duplicate', () => {
        const app = loadApp();
        app.renderSessionList();
        const list = document.getElementById('sessionList');
        list.setPointerCapture = vi.fn();
        list.releasePointerCapture = vi.fn();
        const items = [...document.querySelectorAll('.session-item')];

        items[0].querySelector('.drag-handle').dispatchEvent(pointer('pointerdown', { clientY: 10 }));
        // A WS-driven refresh during the drag must bail out (no innerHTML rebuild).
        const htmlBeforeRefresh = list.innerHTML;
        app.renderSessionList();
        expect(list.innerHTML).toBe(htmlBeforeRefresh);

        items[1].getBoundingClientRect = () => ({ top: 100, bottom: 140, height: 40 });
        document.elementFromPoint = vi.fn().mockReturnValue(items[1]);
        items[1].dispatchEvent(pointer('pointerup', { clientY: 135 }));

        const ids = [...document.querySelectorAll('.session-item')].map((el) => el.dataset.sessionId);
        expect(new Set(ids).size).toBe(ids.length); // no duplicate session rows
    });
});

describe('session list default ordering', () => {
    // omts lists sessions newest-first; without this, a freshly created
    // session lands at the top of its group and reshuffles the rest.
    const session = (id, createdAt) => ({
        id, name: id, group_name: 'work', cmd: 'bash', status: 'running',
        created_at: createdAt,
    });

    it('appends a newly created session at the end of its group', () => {
        const app = loadApp();
        app.sessions = [
            session('sess-new', '2026-09-04T10:00:00Z'),
            session('sess-first', '2026-09-01T10:00:00Z'),
            session('sess-second', '2026-09-02T10:00:00Z'),
        ];
        app.renderSessionList();

        const order = [...document.querySelectorAll('.session-item')].map((el) => el.dataset.sessionId);
        expect(order).toEqual(['sess-first', 'sess-second', 'sess-new']);
    });

    it('keeps saved drag slots first and appends never-dragged sessions by creation', () => {
        const app = loadApp();
        app._loadSessionOrder = () => ['sess-second', 'sess-first'];
        app.sessions = [
            session('sess-new', '2026-09-04T10:00:00Z'),
            session('sess-first', '2026-09-01T10:00:00Z'),
            session('sess-second', '2026-09-02T10:00:00Z'),
        ];
        app.renderSessionList();

        const order = [...document.querySelectorAll('.session-item')].map((el) => el.dataset.sessionId);
        expect(order).toEqual(['sess-second', 'sess-first', 'sess-new']);
    });
});
