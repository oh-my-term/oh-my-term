// @vitest-environment jsdom
// Device drag-and-drop (pointer + touch paths, mirrored from the session
// list): half-split placement, group-header and tail drops regroup, orders
// persist to device_ui, and the poll rebuild bails out mid-drag.

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { readSource } from './helpers/source.js';

const devicesSource = readSource('js/devices.js');

function loadApp() {
    const src = `
        class Harness {
            constructor() {
                this.allDevices = [];
                this.sessions = [];
                this._p2p = null;
                this._prefSyncTimers = {};
            }
            escHtml(s) { return String(s); }
            escAttr(s) { return String(s); }
            api = async () => ({ ok: true });
            showMessage = async () => {};
            _deviceT(key) { return key; }
            ${devicesSource}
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

function touch(type, { x = 20, y = 20, id = 1 } = {}) {
    const event = new Event(type, { bubbles: true, cancelable: true });
    const point = { clientX: x, clientY: y, identifier: id };
    const inTouches = type === 'touchend' || type === 'touchcancel' ? [] : [point];
    Object.defineProperty(event, 'touches', { value: inTouches });
    Object.defineProperty(event, 'changedTouches', { value: [point] });
    return event;
}

const device = (id, extra = {}) => ({
    id,
    name: id,
    status: 'active',
    connected: false,
    client_version: '3.7.0',
    client_os: 'linux',
    registered_ip: '10.0.0.1',
    created_at: '2026-09-01T00:00:00Z',
    last_seen_at: '2026-09-08T00:00:00Z',
    ...extra,
});

let app;

beforeEach(() => {
    localStorage.clear();
    document.body.innerHTML = '<input id="deviceSearchInput"><div id="deviceList"></div>'
        + '<div id="deviceContextMenu"></div><div id="deviceMoveGroupMenu"></div><div id="deviceGroupContextMenu"></div>';
    document.elementFromPoint = vi.fn().mockReturnValue(null);
    document.elementsFromPoint = vi.fn().mockReturnValue([]);
    app = loadApp();
    app.allDevices = [device('dev-1'), device('dev-2')];
    app.renderDeviceList();
});

afterEach(() => {
    vi.useRealTimers();
});

describe('device pointer drag-and-drop', () => {
    it('reorders after pointerup on the lower half of another device', () => {
        const items = [...document.querySelectorAll('.device-item')];
        const list = document.getElementById('deviceList');
        list.setPointerCapture = vi.fn();
        list.releasePointerCapture = vi.fn();
        items[1].getBoundingClientRect = () => ({ top: 100, bottom: 140, height: 40 });

        items[0].querySelector('.drag-handle').dispatchEvent(pointer('pointerdown', { clientY: 10 }));
        expect(items[0].classList.contains('dragging')).toBe(true);

        document.elementFromPoint.mockReturnValue(items[1]);
        items[1].dispatchEvent(pointer('pointermove', { clientY: 135 }));
        expect(items[1].classList.contains('drag-over-after')).toBe(true);

        items[1].dispatchEvent(pointer('pointerup', { clientY: 135 }));

        const order = [...document.querySelectorAll('.device-item')].map(el => el.dataset.deviceId);
        expect(order).toEqual(['dev-2', 'dev-1']);
        expect(app._deviceUiPrefs().deviceOrder).toEqual(['dev-2', 'dev-1']);
    });

    it('dropping on a group header moves the device into that group', () => {
        const items = [...document.querySelectorAll('.device-item')];
        const list = document.getElementById('deviceList');
        list.setPointerCapture = vi.fn();
        list.releasePointerCapture = vi.fn();
        app._updateDeviceUiPrefs({ groupOrder: ['lab'], deviceGroups: { 'dev-2': 'lab' } });
        app.renderDeviceList();

        const headers = [...document.querySelectorAll('.group-header')];
        const labHeader = headers.find(h => h.querySelector('.group-name').textContent === 'lab');
        const dev1 = [...document.querySelectorAll('.device-item')]
            .find(el => el.dataset.deviceId === 'dev-1');

        dev1.querySelector('.drag-handle').dispatchEvent(pointer('pointerdown', { clientY: 10 }));
        document.elementFromPoint.mockReturnValue(labHeader);
        labHeader.dispatchEvent(pointer('pointermove', { clientY: 50 }));
        expect(labHeader.classList.contains('drag-over-group')).toBe(true);
        labHeader.dispatchEvent(pointer('pointerup', { clientY: 50 }));

        expect(app._deviceUiPrefs().deviceGroups['dev-1']).toBe('lab');
    });

    it('touch drag persists the underlying drop target through the translated row', () => {
        vi.useFakeTimers();
        const list = document.getElementById('deviceList');
        const items = [...document.querySelectorAll('.device-item')];
        const dragItem = items[0];
        const targetItem = items[1];

        dragItem.querySelector('.drag-handle').dispatchEvent(touch('touchstart', { y: 10 }));
        vi.advanceTimersByTime(251);
        expect(dragItem.classList.contains('dragging')).toBe(true);

        document.elementFromPoint.mockReturnValue(dragItem);
        document.elementsFromPoint.mockReturnValue([dragItem, targetItem]);
        targetItem.getBoundingClientRect = () => ({ top: 100, bottom: 140, height: 40 });
        list.dispatchEvent(touch('touchmove', { y: 135 }));
        list.dispatchEvent(touch('touchend', { y: 135 }));

        expect(app._deviceUiPrefs().deviceOrder).toEqual(['dev-2', 'dev-1']);
    });

    it('a second finger lifting never commits the first finger’s drag', () => {
        vi.useFakeTimers();
        const list = document.getElementById('deviceList');
        const items = [...document.querySelectorAll('.device-item')];
        const dragItem = items[0];
        const targetItem = items[1];

        dragItem.querySelector('.drag-handle').dispatchEvent(touch('touchstart', { y: 10, id: 1 }));
        vi.advanceTimersByTime(251);
        expect(dragItem.classList.contains('dragging')).toBe(true);

        document.elementFromPoint.mockReturnValue(dragItem);
        document.elementsFromPoint.mockReturnValue([dragItem, targetItem]);
        targetItem.getBoundingClientRect = () => ({ top: 100, bottom: 140, height: 40 });
        list.dispatchEvent(touch('touchmove', { y: 135, id: 1 }));
        // Finger 2 (id 2) lifts over the target while finger 1 holds the row.
        list.dispatchEvent(touch('touchend', { y: 135, id: 2 }));
        // No save happened (the drag did not commit) and the row still drags.
        expect(app._deviceUiPrefs().deviceOrder).toEqual([]);
        expect(dragItem.classList.contains('dragging')).toBe(true);

        // The gesture's own finger lifts → the drop commits.
        list.dispatchEvent(touch('touchend', { y: 135, id: 1 }));
        expect(app._deviceUiPrefs().deviceOrder).toEqual(['dev-2', 'dev-1']);
    });

    it('a poll-driven refresh does not rebuild the list mid-drag', () => {
        const items = [...document.querySelectorAll('.device-item')];
        const list = document.getElementById('deviceList');
        list.setPointerCapture = vi.fn();
        list.releasePointerCapture = vi.fn();

        items[0].querySelector('.drag-handle').dispatchEvent(pointer('pointerdown', { clientY: 10 }));
        const before = list.innerHTML;
        app.allDevices = [...app.allDevices, device('dev-3')];
        app.renderDeviceList();
        expect(list.innerHTML).toBe(before);
    });

    it('guards from the FIRST touch frame; slop-cancel and early touchend release it', () => {
        vi.useFakeTimers();
        const list = document.getElementById('deviceList');
        const dragItem = [...document.querySelectorAll('.device-item')][0];
        const before = list.innerHTML;

        // Inside the 250ms arm window: the poll rebuild must NOT detach the
        // row the finger is holding (that used to orphan the gesture and
        // freeze _deviceDragging at true forever).
        dragItem.querySelector('.drag-handle').dispatchEvent(touch('touchstart', { y: 10 }));
        expect(app._deviceDragging).toBe(true);
        app.allDevices = [...app.allDevices, device('dev-3')];
        app.renderDeviceList();
        expect(list.innerHTML).toBe(before);

        // Slop-cancel (>8px before the timer fires) releases the guard.
        list.dispatchEvent(touch('touchmove', { y: 40 }));
        expect(app._deviceDragging).toBe(false);
        app.renderDeviceList();
        expect(list.innerHTML).not.toBe(before);

        // A quick tap-and-release before arming releases it too.
        const item2 = [...document.querySelectorAll('.device-item')]
            .find(el => el.dataset.deviceId === 'dev-2');
        item2.querySelector('.drag-handle').dispatchEvent(touch('touchstart', { y: 10 }));
        expect(app._deviceDragging).toBe(true);
        item2.dispatchEvent(touch('touchend', { y: 10 }));
        expect(app._deviceDragging).toBe(false);
    });

    it('installs pointer listeners once across re-renders (save fires once per drop)', () => {
        app.renderDeviceList(); // second render must not double-bind listeners
        const list = document.getElementById('deviceList');
        list.setPointerCapture = vi.fn();
        list.releasePointerCapture = vi.fn();
        const update = vi.spyOn(app, '_updateDeviceUiPrefs');
        const items = [...document.querySelectorAll('.device-item')];
        items[1].getBoundingClientRect = () => ({ top: 100, bottom: 140, height: 40 });

        items[0].querySelector('.drag-handle').dispatchEvent(pointer('pointerdown', { clientY: 10 }));
        document.elementFromPoint = vi.fn().mockReturnValue(items[1]);
        items[1].dispatchEvent(pointer('pointerup', { clientY: 135 }));

        const orderWrites = update.mock.calls.filter(([patch]) => 'deviceOrder' in patch);
        expect(orderWrites).toHaveLength(1);
    });
});

describe('device drag wiring', () => {
    it('contextmenu on the drag handle never opens the device menu', () => {
        const item = document.querySelector('.device-item');
        const handle = item.querySelector('.drag-handle');
        expect(handle.getAttribute('data-act')).toBe('device-drag-handle');
        expect(item.getAttribute('data-act')).toBe('device-item');
        const actions = app._dataActDevices();
        expect(String(actions.contextmenu['device-drag-handle'])).toMatch(/stopPropagation/);
        expect(String(actions.contextmenu['device-item'])).toMatch(/showDeviceContextMenu/);
    });
});
