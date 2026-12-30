// Device context menu: per-status item matrix, long-press guards, the
// move-to-group submenu, and device-group management (rename / delete /
// reorder) — all persisted to device_ui, never to session APIs.

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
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
            showMessage = vi.fn(async () => {});
            showConfirm = vi.fn(async () => true);
            showPrompt = vi.fn(async () => 'renamed');
            hideContextMenu = () => {};
            ${devicesSrc}
        }
        return new Harness();
    `;
    return new Function('vi', harnessSrc)(vi);
}

const BODY_HTML = '<input id="deviceSearchInput"><div id="deviceList"></div>'
    + '<div id="deviceContextMenu"></div><div id="deviceMoveGroupMenu"></div><div id="deviceGroupContextMenu"></div><div id="deviceGroupMoveMenu"></div>';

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
    dom = new JSDOM(`<!doctype html><html><body>${BODY_HTML}</body></html>`, {
        url: 'https://example.test/',
    });
    globalThis.window = dom.window;
    globalThis.document = dom.window.document;
    globalThis.localStorage = dom.window.localStorage;
    window.localStorage.clear();
    const src = osIconsSrc.replace(/^export /gm, '');
    new Function(`${src}; window.__omtOsIcons = { omtOsKind, omtOsIconSvg };`)();
    app = loadApp();
});

afterEach(() => {
    vi.useRealTimers();
});

function openMenu(id) {
    app.allDevices = app.allDevices.length ? app.allDevices : [device(id)];
    app.showDeviceContextMenu(id, 10, 10);
    return document.getElementById('deviceContextMenu');
}

function actNames(menu) {
    return [...menu.querySelectorAll('[data-act]')].map(el => el.getAttribute('data-act'));
}

describe('device context menu status matrix', () => {
    it('active + connected shows the full action set', () => {
        app.allDevices = [device('dev-1', { connected: true })];
        const menu = openMenu('dev-1');
        expect(actNames(menu)).toEqual([
            'ctx-device-new-session', 'ctx-device-new-agent-submenu', 'ctx-device-rename', 'ctx-device-authorize',
            'ctx-device-move-to-group', 'ctx-device-info', 'ctx-device-settings',
            'ctx-device-revoke', 'ctx-device-delete',
        ]);
    });

    it('showDeviceInfoModal renders device details popup and closes on button click', () => {
        app.allDevices = [device('dev-info-1', { connected: true, name: 'Studio Mac', client_os: 'darwin', client_version: '5.0.0', remote_addr: '10.0.0.5' })];
        app.showDeviceInfoModal('dev-info-1');
        const modal = document.getElementById('deviceInfoModal');
        expect(modal).not.toBeNull();
        expect(modal.textContent).toContain('Studio Mac');
        expect(modal.textContent).toContain('dev-info-1');
        expect(modal.textContent).toContain('10.0.0.5');
        modal.querySelector('[data-device-info-close]').click();
        expect(document.getElementById('deviceInfoModal')).toBeNull();
    });

    it('active + connected direct device shows rename alongside new-session and delete', () => {
        app._workspaceProfiles = [{ id: 'p_dir', name: 'Box', direct_device: { address: '127.0.0.1:4222', fingerprint: '' } }];
        app.allDevices = [device('p_dir~dev', { connected: true, profile_id: 'p_dir', direct_profile: true })];
        const menu = openMenu('p_dir~dev');
        const acts = actNames(menu);
        expect(acts).toContain('ctx-device-new-session');
        expect(acts).toContain('ctx-device-rename');
        expect(acts).toContain('ctx-device-delete');
        expect(acts).not.toContain('ctx-device-revoke');
        expect(acts).not.toContain('ctx-device-authorize');
    });

    it('active + connected multi-profile account device shows rename', () => {
        app._workspaceProfiles = [{ id: 'p_acct', name: 'lab', web_base_url: 'https://lab.example/' }];
        app.allDevices = [device('p_acct~dev-1', { connected: true, profile_id: 'p_acct', wire_id: 'dev-1', catalog_on_device: true })];
        const menu = openMenu('p_acct~dev-1');
        expect(actNames(menu)).toContain('ctx-device-authorize');
        expect(actNames(menu)).toContain('ctx-device-rename');
    });

    it('active + offline hides session/rename/authorize (rename needs an online omtc)', () => {
        app.allDevices = [device('dev-1', { connected: false })];
        const menu = openMenu('dev-1');
        const acts = actNames(menu);
        expect(acts).not.toContain('ctx-device-new-session');
        expect(acts).not.toContain('ctx-device-rename');
        expect(acts).not.toContain('ctx-device-authorize');
        expect(acts).toContain('ctx-device-settings');
        expect(acts).toContain('ctx-device-revoke');
        expect(acts).toContain('ctx-device-delete');
    });

    it('revoked swaps revoke for resume and hides destructive-adjacent actions', () => {
        app.allDevices = [device('dev-1', { status: 'revoked', connected: true })];
        const menu = openMenu('dev-1');
        const acts = actNames(menu);
        expect(acts).not.toContain('ctx-device-new-session');
        expect(acts).not.toContain('ctx-device-revoke');
        expect(acts).not.toContain('ctx-device-authorize');
        expect(acts).toContain('ctx-device-resume');
        expect(acts).toContain('ctx-device-delete');
        expect(acts).toContain('ctx-device-settings');
    });

    it('pending (pre-enrollment) only gets settings / move / info / revoke / delete', () => {
        app.allDevices = [device('dev-1', { status: 'pending', connected: false })];
        const menu = openMenu('dev-1');
        const acts = actNames(menu);
        expect(acts).toEqual([
            'ctx-device-move-to-group', 'ctx-device-info', 'ctx-device-settings',
            'ctx-device-revoke', 'ctx-device-delete',
        ]);
    });

    it('refuses to open while a drag is in flight', () => {
        app._deviceDragging = true;
        const menu = openMenu('dev-1');
        expect(menu.style.display).not.toBe('block');
    });
});

describe('move-to-group submenu', () => {
    it('lists existing groups plus new-group, and moving persists to device_ui', async () => {
        app.allDevices = [device('dev-1')];
        app._updateDeviceUiPrefs({ groupOrder: ['lab'], deviceGroups: { 'dev-2': 'lab' } });
        const menu = openMenu('dev-1');

        menu.querySelector('[data-act="ctx-device-move-to-group"]')
            .dispatchEvent(new window.Event('click', { bubbles: true }));
        // The registry dispatch is exercised directly (data-act path).
        app.showDeviceMoveToGroupMenu();
        const submenu = document.getElementById('deviceMoveGroupMenu');
        const entries = [...submenu.querySelectorAll('[data-act="device-move-to-group"]')]
            .map(el => el.getAttribute('data-arg-group'));
        expect(entries).toEqual(['lab', '']); // default group last

        await app.moveDeviceToGroupFromMenu('lab');
        expect(app._deviceUiPrefs().deviceGroups['dev-1']).toBe('lab');
    });

    it('rejects invalid and duplicate group names when creating from the menu', async () => {
        app.allDevices = [device('dev-1')];
        app._deviceContextId = 'dev-1';
        app._updateDeviceUiPrefs({ groupOrder: ['lab'] });
        app.showPrompt = vi.fn(async () => 'lab');
        await app.moveDeviceToNewGroup();
        expect(app._deviceUiPrefs().deviceGroups['dev-1']).toBeUndefined();

        app.showPrompt = vi.fn(async () => 'x'.repeat(65));
        await app.moveDeviceToNewGroup();
        expect(app._deviceUiPrefs().deviceGroups['dev-1']).toBeUndefined();

        app.showPrompt = vi.fn(async () => 'work');
        await app.moveDeviceToNewGroup();
        expect(app._deviceUiPrefs().deviceGroups['dev-1']).toBe('work');
    });
});

describe('device group management', () => {
    it('renaming a group updates members, order and collapse keys atomically', async () => {
        app.allDevices = [device('dev-1'), device('dev-2')];
        app._updateDeviceUiPrefs({
            deviceGroups: { 'dev-1': 'work', 'dev-2': 'lab' },
            groupOrder: ['work', 'lab'],
            collapsed: ['work'],
        });
        app._deviceContextGroupName = 'work';
        app.showPrompt = vi.fn(async () => 'project');
        await app.renameDeviceGroup();

        const ui = app._deviceUiPrefs();
        expect(ui.deviceGroups['dev-1']).toBe('project');
        expect(ui.deviceGroups['dev-2']).toBe('lab');
        expect(ui.groupOrder).toEqual(['project', 'lab']);
        expect(ui.collapsed).toEqual(['project']);
    });

    it('renaming the default group pins implicit (unmapped) members too', async () => {
        app.allDevices = [device('dev-1'), device('dev-2')];
        // dev-2 is a member of 'lab'; dev-1 has NO deviceGroups entry — it
        // implicitly lives in the default group and must move with it.
        app._updateDeviceUiPrefs({
            deviceGroups: { 'dev-2': 'lab' },
            groupOrder: ['lab'],
        });
        app._deviceContextGroupName = '';
        app.showPrompt = vi.fn(async () => 'inbox');
        await app.renameDeviceGroup();

        const ui = app._deviceUiPrefs();
        expect(ui.deviceGroups['dev-1']).toBe('inbox');
        expect(ui.deviceGroups['dev-2']).toBe('lab');
        // The renamed group is appended to the saved order; render-time sort
        // still puts explicit-order groups first.
        expect(ui.groupOrder).toEqual(['lab', 'inbox']);
    });

    it('deleting a group moves its devices to default and drops the group', async () => {
        app._updateDeviceUiPrefs({
            deviceGroups: { 'dev-1': 'work' },
            groupOrder: ['work'],
            collapsed: ['work'],
        });
        app.allDevices = [device('dev-1')];
        app._deviceContextGroupName = 'work';
        await app.deleteDeviceGroup();

        const ui = app._deviceUiPrefs();
        expect(ui.deviceGroups['dev-1']).toBe('');
        expect(ui.groupOrder).toEqual([]);
        expect(ui.collapsed).toEqual([]);
    });

    it('deleting the default group is refused', async () => {
        app._deviceContextGroupName = '';
        await app.deleteDeviceGroup();
        expect(app.showMessage).toHaveBeenCalled();
    });

    it('the Move… submenu reorders the saved group order (top/after)', () => {
        app._updateDeviceUiPrefs({ groupOrder: ['work', 'lab', 'home'] });
        app._deviceContextGroupName = 'lab';
        app.showDeviceGroupMoveMenu();
        const menu = document.getElementById('deviceGroupMoveMenu');
        const items = [...menu.querySelectorAll('.ctx-item')].map(e => e.textContent);
        expect(items[0]).toContain('Top');
        expect(items[1]).toContain('Bottom');
        expect(items.some(t => t.includes('work'))).toBe(true); // After-list covers the other group
        app._moveDeviceGroupToPosition('top');
        expect(app._deviceUiPrefs().groupOrder).toEqual(['lab', 'work', 'home']);
        // Every step below must MOVE the entry — earlier anchors (after:X
        // with the group already right after X, bottom with it already last)
        // passed even with a no-op splice (codex review).
        app._deviceContextGroupName = 'home';
        app._moveDeviceGroupToPosition('after:lab');
        expect(app._deviceUiPrefs().groupOrder).toEqual(['lab', 'home', 'work']);
        app._deviceContextGroupName = 'lab';
        app._moveDeviceGroupToPosition('bottom');
        expect(app._deviceUiPrefs().groupOrder).toEqual(['home', 'work', 'lab']);
        app._deviceContextGroupName = 'work';
        app._moveDeviceGroupToPosition('top');
        expect(app._deviceUiPrefs().groupOrder).toEqual(['work', 'home', 'lab']);
    });
});

describe('menu reopen hygiene', () => {
    it('a menu opened mid-fade (device B right after A) does not self-close', () => {
        vi.useFakeTimers();
        app.allDevices = [device('dev-a'), device('dev-b')];
        app.showDeviceContextMenu('dev-a', 10, 10);
        // Right-click B while A's fade-out timer is still pending.
        app.showDeviceContextMenu('dev-b', 10, 10);
        vi.advanceTimersByTime(200);
        expect(document.getElementById('deviceContextMenu').style.display).toBe('block');
        vi.useRealTimers();
    });

    it('renders a group literally named "constructor" without crashing', () => {
        app.allDevices = [device('dev-1')];
        app._updateDeviceUiPrefs({ deviceGroups: { 'dev-1': 'constructor' } });
        expect(() => app.renderDeviceList()).not.toThrow();
        expect([...document.querySelectorAll('.group-header .group-name')]
            .map(el => el.textContent)).toContain('constructor');
    });
});

describe('long-press guards', () => {
    it('does not start the menu long-press on handle, status dot or badge', () => {
        vi.useFakeTimers();
        const row = document.createElement('div');
        row.innerHTML = '<span class="drag-handle"></span><span class="device-status-dot"></span>'
            + '<span class="device-name-unverified-help"></span>';
        document.body.appendChild(row);
        for (const selector of ['.drag-handle', '.device-status-dot', '.device-name-unverified-help']) {
            const target = row.querySelector(selector);
            const event = new window.Event('touchstart', { bubbles: true });
            Object.defineProperty(event, 'touches', { value: [{ clientX: 1, clientY: 1 }] });
            Object.defineProperty(event, 'target', { value: target });
            app._startDeviceLongPress(event, 'dev-1');
            vi.advanceTimersByTime(600);
            expect(document.getElementById('deviceContextMenu').style.display).not.toBe('block');
        }
    });
});

describe('direct device deletion', () => {
    it('shows delete in context menu for desktop workspace and primary direct devices', () => {
        app._workspaceProfiles = [
            { id: 'p_dir1', name: 'lab-direct', direct_device: { address: '10.0.0.2:42042', fingerprint: 'SHA256:abc' } },
            { id: 'p_acct1', name: 'work', web_base_url: 'https://omts.example.test/' },
        ];
        app.allDevices = [
            device('p_dir1~abc', { profile_id: 'p_dir1', direct_profile: true, connected: true }),
            device('p_acct1~d1', { profile_id: 'p_acct1', connected: true }),
        ];
        expect(actNames(openMenu('p_dir1~abc'))).toContain('ctx-device-delete');
        expect(actNames(openMenu('p_acct1~d1'))).toContain('ctx-device-delete');

        app._shellInfo = { profile: { id: 'default', name: 'm6 (direct)', direct: { device_id: 'own-direct', ws_url: 'ws://10.0.0.9:42042/ws/device', fingerprint: 'SHA256:def' } } };
        app.allDevices = [device('own-direct', { connected: true })];
        expect(actNames(openMenu('own-direct'))).toContain('ctx-device-delete');
    });

    it('invokes local_direct_device_remove directly without type-to-confirm and ignores cancel', async () => {
        app._shellInfo = { profile: { id: 'default', name: 'm6 (direct)', direct: { device_id: 'own-direct', ws_url: 'ws://10.0.0.9:42042/ws/device', fingerprint: 'SHA256:def' } } };
        app.allDevices = [device('own-direct', { name: 'm6 (direct)', connected: true })];
        app.showTypeToConfirm = vi.fn(async () => true);
        app._hostInvoke = vi.fn(async () => {});
        app._loadWorkspaceProfiles = vi.fn(async () => {});
        app.fetchDevices = vi.fn(async () => {});
        app.fetchSessions = vi.fn(async () => {});
        app.fetchAllDevices = vi.fn(async () => {});
        app.setP2pDeviceDisabled = vi.fn();
        app._pasteFileOffDevices = vi.fn(() => []);
        app._updatePasteFileOffDevices = vi.fn();
        app._errorCodeLine = vi.fn((_c, m) => m);

        await app.deleteDevice('own-direct', 'm6 (direct)');
        expect(app.showTypeToConfirm).not.toHaveBeenCalled();
        expect(app._hostInvoke).toHaveBeenCalledWith('local_direct_device_remove', { id: 'default' });
        expect(app._shellInfo.profile).toBeNull();
        expect(app._workspacePrimaryUnavailable).toBe(true);

        // User declining native confirmation must not trigger an error dialog.
        app._shellInfo = { profile: { id: 'default', name: 'm6 (direct)', direct: { device_id: 'own-direct', ws_url: 'ws://10.0.0.9:42042/ws/device', fingerprint: 'SHA256:def' } } };
        app._hostInvoke = vi.fn(async () => { throw new Error('profile deletion declined'); });
        await app.deleteDevice('own-direct', 'm6 (direct)');
        expect(app.showMessage).not.toHaveBeenCalled();
    });

    it('showDeviceInfoModal renders Upgrade omtc action next to version and triggers remote catalog upgrade', async () => {
        app.allDevices = [device('dev-upg-1', { connected: true, name: 'Linux Box', client_os: 'linux', client_version: '5.8.1' })];
        const calls = [];
        app._deviceViewerTarget = (id) => ({ deviceId: id });
        app._requestDeviceCatalog = async (_target, op) => {
            calls.push(op);
            return { upgrade_result: { started: true, current_version: '5.8.1' } };
        };

        app.showDeviceInfoModal('dev-upg-1');
        const modal = document.getElementById('deviceInfoModal');
        expect(modal.querySelector('[data-device-info-version]').textContent).toBe('5.8.1');
        const btn = modal.querySelector('[data-device-upgrade-omtc]');
        expect(btn).not.toBeNull();
        expect(btn.disabled).toBe(false);

        btn.click();
        await Promise.resolve();
        await Promise.resolve();
        expect(calls).toContainEqual({ op: 'upgrade_omtc' });
        expect(modal.querySelector('[data-device-upgrade-status]').hidden).toBe(false);
        modal.querySelector('[data-device-info-close]').click();

        // Older omtc returning invalid catalog operation surfaces copyable command fallback.
        app._requestDeviceCatalog = async (_target, op) => {
            if (op && op.op === 'upgrade_omtc') throw new Error('invalid catalog operation');
            return { client_version: '5.8.1' };
        };
        app.showDeviceInfoModal('dev-upg-1');
        const modal2 = document.getElementById('deviceInfoModal');
        modal2.querySelector('[data-device-upgrade-omtc]').click();
        await Promise.resolve();
        await Promise.resolve();
        expect(modal2.querySelector('[data-device-upgrade-copy]')).not.toBeNull();
        modal2.querySelector('[data-device-info-close]').click();

        // Offline device disables the upgrade button.
        app.allDevices = [device('dev-off', { connected: false, name: 'Offline Box', client_version: '5.0.0' })];
        app.showDeviceInfoModal('dev-off');
        expect(document.querySelector('#deviceInfoModal [data-device-upgrade-omtc]').disabled).toBe(true);
        document.querySelector('#deviceInfoModal [data-device-info-close]').click();
    });

    it('async refreshes live device info on showDeviceInfoModal and _pinDeviceTooltip without flicker or recursion', async () => {
        app.allDevices = [device('dev-live-1', {
            connected: false,
            name: 'Live Box',
            client_version: '5.8.1',
            client_os: 'linux',
        })];
        app.devices = app.allDevices;
        app.api = vi.fn(async () => ({
            devices: [device('dev-live-1', {
                connected: true,
                name: 'Live Box',
                client_version: '5.8.6',
                client_os: 'linux',
            })],
        }));
        app._deviceViewerTarget = (id) => ({ deviceId: id });
        const catalogCalls = [];
        app._requestDeviceCatalog = vi.fn(async (target, op) => {
            catalogCalls.push({ id: target.deviceId, op });
            app.allDevices[0].client_version = '5.8.7';
            return { client_version: '5.8.7', client_os: 'linux' };
        });

        app.showDeviceInfoModal('dev-live-1');
        const modal = document.getElementById('deviceInfoModal');
        expect(modal.querySelector('[data-device-info-version]').textContent).toBe('5.8.1');
        await app._deviceInfoRefreshInflight.get('dev-live-1');
        expect(modal.isConnected).toBe(true);
        expect(modal.querySelector('[data-device-info-version]').textContent).toBe('5.8.7');
        expect(modal.querySelector('.device-info-badge').classList.contains('is-online')).toBe(true);
        expect(modal.querySelector('[data-device-upgrade-omtc]').disabled).toBe(false);
        expect(catalogCalls).toEqual([{ id: 'dev-live-1', op: null }]);
        modal.querySelector('[data-device-info-close]').click();

        // Tooltip pin triggers throttled refresh (after cooldown) and renderDeviceList re-pin does not loop.
        app._deviceInfoRefreshAt.set('dev-live-1', 0);
        app.renderDeviceList();
        const dot = document.querySelector('.device-item[data-device-id="dev-live-1"] .device-status-dot');
        expect(dot).not.toBeNull();
        const callsBefore = app._requestDeviceCatalog.mock.calls.length;
        app._pinDeviceTooltip(dot);
        await app._deviceInfoRefreshInflight.get('dev-live-1');
        expect(app._requestDeviceCatalog.mock.calls.length).toBe(callsBefore + 1);
        // Immediate re-pin within 5s throttle window does not fire another RPC.
        app._pinDeviceTooltip(document.querySelector('.device-item[data-device-id="dev-live-1"] .device-status-dot'));
        expect(app._requestDeviceCatalog.mock.calls.length).toBe(callsBefore + 1);
    });

    it('keeps device marked online when live mux or catalog push is active despite stale offline server snapshot', () => {
        const sessionsSrc = readSource('js/sessions.js');
        const SessionHarness = new Function(`
            return class SessionHarness {
                constructor() {
                    this.allDevices = [];
                    this.devices = [];
                    this._deviceMuxMap = new Map();
                    this._renderCalls = 0;
                    this._syncModalCalls = [];
                }
                renderDeviceList() { this._renderCalls += 1; }
                _syncOpenDeviceInfoModal(id) { this._syncModalCalls.push(id); }
                ${sessionsSrc}
            };
        `)();
        const sApp = new SessionHarness();
        sApp.allDevices = [{ id: 'dev-tk', name: 'Takeover Box', connected: false, catalog_on_device: true }];
        sApp.devices = sApp.allDevices;
        sApp._deviceCatalogFailed = new Set(['dev-tk']);
        sApp._deviceCatalogBackoff = new Map([['dev-tk', { failures: 2, nextAt: Date.now() + 15000 }]]);

        // Live mux with an active terminal channel overrides stale offline status.
        sApp._deviceMuxMap.set('dev-tk', {
            state: 'open',
            catalogAuthed: false,
            hasTerminalChannels: () => true,
        });
        expect(sApp._hasLiveDeviceMux('dev-tk')).toBe(true);
        const mapped = sApp._accountDevices({
            devices: [{ id: 'dev-tk', name: 'Takeover Box', connected: false, catalog_on_device: true }],
        });
        expect(mapped.devices[0].connected).toBe(true);

        // _markDeviceLive clears failure/backoff, initializes _deviceCatalogOnline, flips connected, and re-renders.
        expect(sApp._markDeviceLive('dev-tk')).toBe(true);
        expect(sApp._deviceCatalogOnline.has('dev-tk')).toBe(true);
        expect(sApp._deviceCatalogFailed.has('dev-tk')).toBe(false);
        expect(sApp._deviceCatalogBackoff.has('dev-tk')).toBe(false);
        expect(sApp.allDevices[0].connected).toBe(true);
        expect(sApp._renderCalls).toBe(1);
        expect(sApp._syncModalCalls).toEqual(['dev-tk']);
    });
});

describe('device maintenance', () => {
    function setup() {
        vi.useFakeTimers();
        app.allDevices = [device('one', { name: 'My laptop', connected: true, client_version: '5.9.4' })];
        app._deviceViewerTarget = id => ({ deviceId: id });
        app._refreshDeviceLiveInfo = vi.fn(async () => {});
        const state = { instance: 'old', holder_pid: 41, holder: '2.1.0', expected_holder: '2.1.2' };
        app._requestDeviceCatalog = vi.fn(async (_, op) => {
            if (op.op === 'upgrade_omtc') return { upgrade_result: { job: 'a', started: true } };
            return { client_version: '5.9.4', maintenance: state };
        });
        app.showDeviceInfoModal('one');
        return { state, modal: document.getElementById('deviceInfoModal') };
    }

    it('confirms termination, does not replay restart, and waits for a new instance', async () => {
        const { state, modal } = setup();
        await vi.advanceTimersByTimeAsync(0);
        const restart = modal.querySelector('[data-device-restart]');
        const status = modal.querySelector('[data-device-upgrade-status]');
        expect(restart.hidden).toBe(false);
        expect(modal.querySelector('[data-device-holder-note]').hidden).toBe(false);
        app.showConfirm.mockResolvedValueOnce(false).mockResolvedValueOnce(true);
        const requests = () => app._requestDeviceCatalog.mock.calls.filter(([, op]) => op.op === 'restart_omtc');
        restart.click();
        await vi.advanceTimersByTimeAsync(0);
        expect(requests()).toHaveLength(0);
        restart.click();
        restart.click();
        await vi.advanceTimersByTimeAsync(1600);
        expect(requests()).toHaveLength(1);
        expect(requests()[0][1]).toEqual({ op: 'restart_omtc', instance: 'old', holder_pid: 41, confirm_end_sessions: true });
        expect(status.textContent).toBe(app._deviceT('device_restarting', { version: '5.9.4' }));
        state.instance = 'new';
        await vi.advanceTimersByTimeAsync(3000);
        expect(status.textContent).toBe(app._deviceT('device_restarting'));
        state.holder_pid = 42;
        state.holder = '2.1.2';
        await vi.advanceTimersByTimeAsync(3000);
        expect(status.textContent).toBe(app._deviceT('device_restart_done', { version: '5.9.4' }));
        expect(modal.querySelector('[data-device-holder-note]').hidden).toBe(true);
        expect(requests()).toHaveLength(1);
    });

    it.each([
        [{ state: 'installed', installed: '5.9.5' }, 'device_upgrade_pending'],
        [{ state: 'installed', installed: '5.9.4' }, 'device_upgrade_omtc_done'],
        [{ state: 'current' }, 'device_upgrade_current'],
        [{ state: 'failed', failed_stage: 'downloading' }, 'device_upgrade_download_failed'],
    ])('reports the matching upgrade result %j', async (report, key) => {
        const { state, modal } = setup();
        await vi.advanceTimersByTimeAsync(0);
        modal.querySelector('[data-device-upgrade-omtc]').click();
        state.report = { job: 'other', state: 'current' };
        await vi.advanceTimersByTimeAsync(1600);
        const status = modal.querySelector('[data-device-upgrade-status]');
        expect(status.textContent).toBe(app._deviceT('device_upgrade_omtc_started', { version: '5.9.4' }));
        state.report = { job: 'a', ...report };
        await vi.advanceTimersByTimeAsync(3000);
        expect(status.textContent).toBe(app._deviceT(key, { version: report.installed }));
        expect(app.showConfirm).not.toHaveBeenCalled();
    });

    it('keeps legacy upgrade errors actionable', async () => {
        const { modal } = setup();
        await vi.advanceTimersByTimeAsync(0);
        app._requestDeviceCatalog.mockRejectedValueOnce(new Error('session_catalog_unavailable'));
        modal.querySelector('[data-device-upgrade-omtc]').click();
        await vi.advanceTimersByTimeAsync(0);
        expect(modal.querySelector('[data-device-upgrade-status]').textContent).toContain(app._deviceT('device_upgrade_catalog_error', { version: '5.9.4' }));
        expect(modal.querySelector('[data-device-upgrade-copy]')).not.toBeNull();
    });

    it('reveals a filtered offline device in a collapsed group without changing saved filters', () => {
        vi.useFakeTimers();
        app.switchTab = vi.fn();
        app._showOnlineOnlyDevices = true;
        document.querySelector('#deviceSearchInput').value = 'unrelated';
        app.allDevices = [device('one'), device('two')];
        const prefs = app._deviceUiPrefs();
        prefs.collapsed = [''];
        app._deviceUiPrefs = () => prefs;
        app._locateSessionDevice('two');
        expect(app.switchTab).toHaveBeenCalledWith('devices');
        expect(document.querySelector('.device-located').dataset.deviceId).toBe('two');
        expect(document.querySelector('#deviceSearchInput').value).toBe('unrelated');
        expect(prefs.collapsed).toEqual(['']);
    });

    it('exposes mirror source and optional version in developer mode and sends them on upgrade_omtc', async () => {
        localStorage.removeItem('omt_developer_mode');
        const { modal: normalModal } = setup();
        await vi.advanceTimersByTimeAsync(0);
        expect(normalModal.querySelector('[data-device-upgrade-dev]')).toBeNull();
        normalModal.remove();

        localStorage.setItem('omt_developer_mode', '1');
        app._allMirrors = () => [
            { id: 'builtin:auto', auto: true, label: 'Auto' },
            { id: 'builtin:github', builtin: true, label: 'GitHub', omtc: 'https://github.com/oh-my-term/release-omtc/releases/latest/download' },
            { id: 'custom:omtd', builtin: false, label: 'omtd', omtc: 'https://mirror.example.com/share/omtd/dist' },
        ];
        const { modal } = setup();
        await vi.advanceTimersByTimeAsync(0);

        const devBox = modal.querySelector('[data-device-upgrade-dev]');
        expect(devBox).not.toBeNull();
        const actionsSlot = modal.querySelector('[data-device-upgrade-actions-slot]');
        const versionLine = modal.querySelector('[data-device-version-line]');
        const upgradeActions = modal.querySelector('[data-device-upgrade-actions]');
        expect(versionLine.contains(upgradeActions)).toBe(true);
        expect(actionsSlot.hidden).toBe(true);

        // Expanding dev options relocates upgrade/restart buttons directly below the form.
        devBox.open = true;
        devBox.dispatchEvent(new window.Event('toggle'));
        expect(actionsSlot.hidden).toBe(false);
        expect(actionsSlot.contains(upgradeActions)).toBe(true);

        // Collapsing dev options restores them inline next to the version text.
        devBox.open = false;
        devBox.dispatchEvent(new window.Event('toggle'));
        expect(actionsSlot.hidden).toBe(true);
        expect(versionLine.contains(upgradeActions)).toBe(true);

        const select = devBox.querySelector('[data-device-upgrade-mirror]');
        const customInput = devBox.querySelector('[data-device-upgrade-mirror-custom]');
        const verInput = devBox.querySelector('[data-device-upgrade-version]');

        // Invalid custom URL is blocked client-side before sending
        select.value = '__custom__';
        select.dispatchEvent(new window.Event('change'));
        expect(customInput.hidden).toBe(false);
        customInput.value = 'http://insecure.example.com/dist';
        modal.querySelector('[data-device-upgrade-omtc]').click();
        await vi.advanceTimersByTimeAsync(0);
        expect(app._requestDeviceCatalog.mock.calls.filter(([, op]) => op?.op === 'upgrade_omtc')).toHaveLength(0);
        expect(modal.querySelector('[data-device-upgrade-status]').classList.contains('is-error')).toBe(true);

        // Selecting a configured mirror + beta version forwards both fields
        select.value = 'https://mirror.example.com/share/omtd/dist';
        select.dispatchEvent(new window.Event('change'));
        expect(customInput.hidden).toBe(true);
        verInput.value = 'v5.13.3-beta.1';
        modal.querySelector('[data-device-upgrade-omtc]').click();
        await vi.advanceTimersByTimeAsync(0);

        const upgradeCalls = app._requestDeviceCatalog.mock.calls.filter(([, op]) => op?.op === 'upgrade_omtc');
        expect(upgradeCalls).toHaveLength(1);
        expect(upgradeCalls[0][1]).toEqual({
            op: 'upgrade_omtc',
            release_host: 'https://mirror.example.com/share/omtd/dist',
            version: '5.13.3-beta.1',
        });
        localStorage.removeItem('omt_developer_mode');
    });
});
