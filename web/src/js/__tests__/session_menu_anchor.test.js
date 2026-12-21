// 长按 group bar 弹菜单（移动端与桌面右键同款）+ 菜单锚定 item 的
// hover 视觉保持（ctx-anchor）：session 行、group bar、device 行三处，
// 长按/右键打开菜单时锚定高亮，菜单关闭时解除。

// @vitest-environment jsdom
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { readSource } from './helpers/source.js';

const sessionsSrc = readSource('js/sessions.js');

function sliceFrom(marker) {
    const start = sessionsSrc.indexOf(marker);
    if (start < 0) throw new Error('marker not found: ' + marker);
    return sessionsSrc.slice(start);
}

function makeSessionsApp() {
    const App = new Function(`
        return class MenuAnchorHarness {
            constructor() {
                this.sessions = [{ id: 's1', name: 'sh', status: 'running', group_name: 'g1' }];
                this.terminals = { s1: {} };
                this._sessionT = (k) => k;
                this._sessionTHtml = (k) => k;
                this._hideMoveGroupMenu = () => {};
            }
            ${sliceFrom("_positionToolbarSessionMenu(menu = document.getElementById('contextMenu')) {")}
            ${sliceFrom('hideContextMenu() {')}
            ${sliceFrom('showGroupContextMenu(groupName, x, y, anchorEl) {')}
            ${sliceFrom('_hideGroupContextMenu() {')}
            ${sliceFrom('_startLongPress(event, sessionId, anchorEl) {')}
            ${sliceFrom('_startGroupLongPress(event, groupEl) {')}
        };`)();
    return new App();
}

const touchEvent = (type, { x = 10, y = 10 } = {}) => {
    const event = new Event(type, { bubbles: true, cancelable: true });
    Object.defineProperty(event, 'touches', { value: [{ clientX: x, clientY: y }] });
    Object.defineProperty(event, 'target', { value: document.body });
    return event;
};

const groupBar = () => {
    const el = document.createElement('div');
    el.className = 'group-header';
    el.setAttribute('data-arg-group', 'g1');
    document.body.appendChild(el);
    return el;
};

const sessionRow = () => {
    const el = document.createElement('div');
    el.className = 'session-item';
    el.setAttribute('data-arg-id', 's1');
    document.body.appendChild(el);
    return el;
};

beforeEach(() => {
    document.body.innerHTML = '<div id="contextMenu"></div>'
        + '<div id="moveGroupMenu"></div><div id="groupContextMenu"></div>';
});

afterEach(() => { vi.useRealTimers(); });

describe('touch long-press on a group bar opens the group menu', () => {
    it('fires at 500ms with the anchored bar highlighted', () => {
        vi.useFakeTimers();
        const app = makeSessionsApp();
        const bar = groupBar();
        app._startGroupLongPress(touchEvent('touchstart'), bar);
        vi.advanceTimersByTime(499);
        expect(document.getElementById('groupContextMenu').style.display).toBe('');
        vi.advanceTimersByTime(1);
        expect(document.getElementById('groupContextMenu').style.display).toBe('block');
        expect(bar.classList.contains('ctx-anchor')).toBe(true);
        // The iOS synthesized click after the press is suppressed.
        expect(app._longPressClickPending).toBe(true);
    });

    it('a moved or lifted finger cancels the press before it fires', () => {
        vi.useFakeTimers();
        const app = makeSessionsApp();
        const bar = groupBar();
        app._startGroupLongPress(touchEvent('touchstart'), bar);
        app._cancelGroupLongPress();
        vi.advanceTimersByTime(600);
        expect(document.getElementById('groupContextMenu').style.display).toBe('');
        expect(bar.classList.contains('ctx-anchor')).toBe(false);
    });

    it('never opens on top of an armed touch drag (group reorder)', () => {
        vi.useFakeTimers();
        const app = makeSessionsApp();
        app._sessionDragging = true;
        const bar = groupBar();
        app._startGroupLongPress(touchEvent('touchstart'), bar);
        vi.advanceTimersByTime(600);
        expect(document.getElementById('groupContextMenu').style.display).toBe('');
    });
});

describe('ctx-anchor lifecycle across the three menus', () => {
    it('session menu: right-click anchors the row, hide releases it', () => {
        const app = makeSessionsApp();
        const row = sessionRow();
        app.showContextMenu('s1', 10, 10, row);
        expect(row.classList.contains('ctx-anchor')).toBe(true);
        app.hideContextMenu();
        expect(row.classList.contains('ctx-anchor')).toBe(false);
    });

    it('group menu: the previous anchor transfers to the new menu owner', () => {
        const app = makeSessionsApp();
        const row = sessionRow();
        const bar = groupBar();
        app.showContextMenu('s1', 10, 10, row);
        app.showGroupContextMenu('g1', 10, 10, bar);
        expect(row.classList.contains('ctx-anchor')).toBe(false);
        expect(bar.classList.contains('ctx-anchor')).toBe(true);
        app._hideGroupContextMenu();
        expect(bar.classList.contains('ctx-anchor')).toBe(false);
    });

    it('falls back to a list query when the caller passes no element', () => {
        const app = makeSessionsApp();
        const row = sessionRow();
        app.showContextMenu('s1', 10, 10);
        expect(row.classList.contains('ctx-anchor')).toBe(true);
        app.hideContextMenu();
        expect(row.classList.contains('ctx-anchor')).toBe(false);
    });

    it('the device menu anchors and releases through its own hide path', () => {
        // devices.js reuses the sessions-side anchor helpers; verify the
        // source wiring instead of booting the full devices harness.
        const devicesSrc = readSource('js/devices.js');
        expect(devicesSrc).toContain('this._setMenuAnchor(anchorEl');
        expect(devicesSrc).toMatch(/hideDeviceContextMenu\(\) \{\s*\n\s*this\._clearMenuAnchor\(\);/);
    });
});

it('keeps the session menu open during another pane’s auto-scroll but closes on list scroll', () => {
    vi.useFakeTimers();
    const app = makeSessionsApp();
    const src = readSource('js/app.js');
    const register = src.slice(src.indexOf('const repositionContextMenu = event =>'),
        src.indexOf("window.visualViewport?.addEventListener('resize', () => this._positionToolbarSessionMenu()"));
    const handler = new Function(register + 'return repositionContextMenu;').call(app);
    const list = document.createElement('div');
    const stream = document.createElement('div');
    document.body.append(list, stream);
    const row = sessionRow();
    list.append(row);
    try {
        app.showContextMenu('s1', 10, 10, row);
        const menu = document.getElementById('contextMenu');
        for (let n = 0; n < 20; n++) stream.dispatchEvent(new Event('scroll'));
        vi.advanceTimersByTime(150);
        expect(menu.style.display).toBe('block');
        expect(app._menuAnchorEl).toBe(row);
        list.dispatchEvent(new Event('scroll'));
        vi.advanceTimersByTime(150);
        expect(menu.style.display).toBe('none');
    } finally {
        window.removeEventListener('scroll', handler, true);
        app.hideContextMenu();
    }
});
