// Device list rendering: single-line rows grouped like the session list —
// group headers (order + collapse), default group last, search filtering,
// row anatomy (status dot / OS icon / name / drag handle), and the
// mid-drag rebuild guard.

import { describe, beforeEach, vi } from 'vitest';
import { expect, it } from 'vitest';
import { readSource } from './helpers/source.js';
import { JSDOM } from 'jsdom';

const devicesSrc = readSource('js/devices.js');
const osIconsSrc = readSource('js/os_icons.js');

function loadApp() {
    const harnessSrc = `
        class Harness {
            constructor() {
                this._setMenuAnchor = () => {}; this._clearMenuAnchor = () => {};
                this.allDevices = [];
                this.sessions = [];
                this._p2p = null;
                this._prefSyncTimers = {};
            }
            escHtml(s) { return String(s); }
            escAttr(s) { return String(s); }
            api = async () => ({ ok: true });
            showMessage = async () => {};
            ${devicesSrc}
        }
        return new Harness();
    `;
    return new Function(harnessSrc)();
}

function installOsIcons() {
    const src = osIconsSrc.replace(/^export /gm, '');
    new Function(`${src}; window.__omtOsIcons = { omtOsKind, omtOsIconSvg };`)();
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

let dom;
let app;

beforeEach(() => {
    dom = new JSDOM('<!doctype html><html><body><div id="deviceList"></div></body></html>', {
        url: 'https://example.test/',
    });
    globalThis.window = dom.window;
    globalThis.document = dom.window.document;
    globalThis.localStorage = dom.window.localStorage;
    window.localStorage.clear();
    installOsIcons();
    app = loadApp();
});

describe('device list groups', () => {
    it('renders single-line rows with status dot, OS icon, name and drag handle', () => {
        app.allDevices = [device('dev-a', { connected: true, client_os: 'windows' })];
        app.renderDeviceList();

        const row = document.querySelector('.device-item');
        expect(row).toBeTruthy();
        expect(row.dataset.deviceId).toBe('dev-a');
        expect(row.querySelector('.device-status-dot.is-online')).toBeTruthy();
        expect(row.querySelector('.conn-os-icon-windows use')).toBeTruthy();
        expect(row.querySelector('.device-item-name').textContent).toBe('dev-a');
        expect(row.querySelector('.drag-handle')).toBeTruthy();
        // Detail lines ride the status-dot tooltip, not inline action buttons.
        expect(row.querySelector('.device-status-tooltip .device-status-tooltip-line')).toBeTruthy();
        expect(row.querySelector('.device-actions')).toBeNull();
    });

    it('orders groups by saved order, then alphabetically, default group last', () => {
        app._updateDeviceUiPrefs({
            groupOrder: ['work'],
            deviceGroups: { 'dev-1': 'work', 'dev-2': 'lab', 'dev-3': '' },
        });
        app.allDevices = [device('dev-1'), device('dev-2'), device('dev-3')];
        app.renderDeviceList();

        const names = [...document.querySelectorAll('.group-header .group-name')]
            .map(el => el.textContent);
        expect(names).toEqual(['work', 'lab', 'Default']);
    });

    it('collapsing a group hides its rows but keeps the header and count', () => {
        app._updateDeviceUiPrefs({
            deviceGroups: { 'dev-1': 'work', 'dev-2': 'work' },
            collapsed: ['work'],
        });
        app.allDevices = [device('dev-1'), device('dev-2')];
        app.renderDeviceList();

        expect(document.querySelectorAll('.device-item')).toHaveLength(0);
        const header = [...document.querySelectorAll('.group-header')]
            .find(h => h.querySelector('.group-name').textContent === 'work');
        expect(header).toBeTruthy();
        expect(header.querySelector('.group-chevron').textContent).toBe('▸');

        // Toggle expands again and persists by RAW group name.
        app.toggleDeviceGroup('work');
        expect(app._deviceUiPrefs().collapsed).toEqual([]);
        expect(document.querySelectorAll('.device-item')).toHaveLength(2);
    });

    it('search filters rows within groups, matches group names wholesale, hides empty groups', () => {
        app._updateDeviceUiPrefs({ deviceGroups: { 'dev-1': 'work', 'dev-2': 'lab' } });
        app.allDevices = [
            device('dev-1', { name: 'build-box' }),
            device('dev-2', { name: 'nas' }),
        ];
        document.body.innerHTML = '<input id="deviceSearchInput" value="build"><div id="deviceList"></div>';
        app.renderDeviceList();

        const names = [...document.querySelectorAll('.device-item .device-item-name')]
            .map(el => el.textContent);
        expect(names).toEqual(['build-box']);
        // The empty "lab" group header is hidden while filtered.
        const headers = [...document.querySelectorAll('.group-header .group-name')]
            .map(el => el.textContent);
        expect(headers).toEqual(['work']);

        // A group-name hit shows the whole group.
        document.getElementById('deviceSearchInput').value = 'lab';
        app.renderDeviceList();
        expect([...document.querySelectorAll('.device-item .device-item-name')]
            .map(el => el.textContent)).toEqual(['nas']);

        // No match at all → explicit empty state, no stale rows.
        document.getElementById('deviceSearchInput').value = 'zzz';
        app.renderDeviceList();
        expect(document.querySelectorAll('.device-item')).toHaveLength(0);
        expect(document.getElementById('deviceList').textContent).toContain('No matching devices');
    });
});

describe('device list states', () => {
    it('tags revoked / pending devices by text; the dot stays connection-scoped', () => {
        app.allDevices = [
            device('dev-off', { status: 'revoked' }),
            device('dev-pending', { status: 'pending' }),
        ];
        app.renderDeviceList();

        // Both are disconnected → grey dots; authorization state is the
        // text tag's job, never a color on the connection dot.
        expect(document.querySelector('[data-device-id="dev-off"] .device-status-dot.is-offline')).toBeTruthy();
        expect(document.querySelector('[data-device-id="dev-pending"] .device-status-dot.is-offline')).toBeTruthy();
        expect(document.querySelector('[data-device-id="dev-off"] .device-state-tag.device-state-revoked')).toBeTruthy();
        expect(document.querySelector('[data-device-id="dev-pending"] .device-state-tag.device-state-pending')).toBeTruthy();
        expect(document.querySelector('[data-device-id="dev-off"] .device-status-dot.is-online')).toBeNull();
    });

    it('warns the name itself when the signed name fails verification', () => {
        app._deviceSignedState = () => ({ value: 'dev-off', verified: false, reason: 'sig_invalid' });
        app.allDevices = [device('dev-off')];
        app.renderDeviceList();
        const name = document.querySelector('[data-device-id="dev-off"] .device-item-name');
        expect(name.classList.contains('device-name-unverified')).toBe(true);

        app._deviceSignedState = () => ({ value: 'dev-off', verified: true, reason: '' });
        app.renderDeviceList();
        expect(document.querySelector('[data-device-id="dev-off"] .device-item-name')
            .classList.contains('device-name-unverified')).toBe(false);
    });

    it('rings the status dot only for devices with a live P2P session in this app', () => {
        app.allDevices = [device('dev-a', { connected: true }), device('dev-b', { connected: true })];
        app.sessions = [{ id: 's-1', device_id: 'dev-a' }];
        app._p2p = { isActive: vi.fn((sid) => sid === 's-1') };
        app.renderDeviceList();

        expect(document.querySelector('[data-device-id="dev-a"] .device-status-dot.has-p2p')).toBeTruthy();
        expect(document.querySelector('[data-device-id="dev-b"] .device-status-dot.has-p2p')).toBeNull();
    });
});

describe('device list refresh safety', () => {
    it('skips the innerHTML rebuild while a drag is in progress', () => {
        app.allDevices = [device('dev-a')];
        app.renderDeviceList();
        const list = document.getElementById('deviceList');
        const before = list.innerHTML;

        app._deviceDragging = true;
        app.allDevices = [device('dev-a'), device('dev-b')];
        app.renderDeviceList();
        expect(list.innerHTML).toBe(before);
    });

    it('orders devices within a group by saved drag order, then creation time', () => {
        app.allDevices = [
            device('dev-new', { created_at: '2026-09-04T00:00:00Z' }),
            device('dev-first', { created_at: '2026-09-01T00:00:00Z' }),
            device('dev-second', { created_at: '2026-09-02T00:00:00Z' }),
        ];
        app.renderDeviceList();
        expect([...document.querySelectorAll('.device-item')].map(el => el.dataset.deviceId))
            .toEqual(['dev-first', 'dev-second', 'dev-new']);

        app._updateDeviceUiPrefs({ deviceOrder: ['dev-second', 'dev-first'] });
        app.renderDeviceList();
        expect([...document.querySelectorAll('.device-item')].map(el => el.dataset.deviceId))
            .toEqual(['dev-second', 'dev-first', 'dev-new']);
    });
});

describe('device list default account grouping', () => {
    it('groups devices by account by default and places direct-only devices in Default', () => {
        app._shellInfo = { workspace_first: true, profile: { id: 'p-main', name: 'MainAcct' } };
        app.allDevices = [
            device('d-main', { name: 'box-main' }),
            device('p2~d-work', { name: 'box-work · WorkAcct', raw_name: 'box-work', profile_id: 'p2', profile_name: 'WorkAcct' }),
            device('p3~d-direct', { name: 'MacMini', raw_name: 'MacMini', profile_id: 'p3', profile_name: 'MacMini', direct_profile: true }),
            device('loc~d-mob', { name: 'HomeBox', raw_name: 'HomeBox', profile_id: 'loc', profile_name: 'HomeBox', local_direct_device: true }),
        ];
        app.renderDeviceList();

        const groups = [...document.querySelectorAll('.group-header')].map(el => ({
            raw: el.dataset.group,
            label: el.querySelector('.group-name').textContent,
            count: Number(el.querySelector('.group-count').textContent),
        }));
        expect(groups).toEqual([
            { raw: 'MainAcct', label: 'MainAcct', count: 1 },
            { raw: 'WorkAcct', label: 'WorkAcct', count: 1 },
            { raw: '', label: 'Default', count: 2 },
        ]);
        // Inside its own account group, the device displays its clean name without redundant account suffix.
        expect(document.querySelector('[data-device-id="p2~d-work"] .device-item-name').textContent).toBe('box-work');
        expect(document.querySelector('[data-device-id="p3~d-direct"] .device-item-name').textContent).toBe('MacMini');
    });

    it('keeps explicit move to Default and shows account suffix when moved to another group', async () => {
        app._shellInfo = { workspace_first: true };
        app.allDevices = [
            device('p2~d-work', { name: 'box-work · WorkAcct', raw_name: 'box-work', profile_id: 'p2', profile_name: 'WorkAcct' }),
        ];
        app.renderDeviceList();
        expect(document.querySelector('.group-header').dataset.group).toBe('WorkAcct');

        await app._moveDeviceToGroup('p2~d-work', '');
        expect(document.querySelector('.group-header').dataset.group).toBe('');
        expect(document.querySelector('[data-device-id="p2~d-work"] .device-item-name').textContent).toBe('box-work · WorkAcct');
    });

    it('deleting an implicit account group moves its devices to Default and supports Undo without confirm', async () => {
        app._shellInfo = { workspace_first: true };
        app.showConfirm = vi.fn(async () => true);
        let undoCb = null;
        app.showToast = vi.fn((_msg, _ms, opts) => { undoCb = opts?.onAction || null; });
        app.allDevices = [
            device('p2~d-work', { name: 'box-work · WorkAcct', raw_name: 'box-work', profile_id: 'p2', profile_name: 'WorkAcct' }),
        ];
        app.renderDeviceList();
        app._deviceContextGroupName = 'WorkAcct';
        await app.deleteDeviceGroup();
        expect(app.showConfirm).not.toHaveBeenCalled();
        expect(document.querySelector('.group-header').dataset.group).toBe('');
        expect(app._deviceUiPrefs().deviceGroups['p2~d-work']).toBe('');
        expect(typeof undoCb).toBe('function');

        undoCb();
        expect(document.querySelector('.group-header').dataset.group).toBe('WorkAcct');
    });
});
