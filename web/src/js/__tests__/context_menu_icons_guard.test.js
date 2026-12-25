// @vitest-environment jsdom
import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import { readSource, fragmentClass } from './helpers/source.js';

const AppClass = fragmentClass(
    readSource('js/utils.js'),
    readSource('js/sessions.js'),
    readSource('js/devices.js'),
    readSource('js/files.js'),
    readSource('js/terminal.js'),
);

function assertEveryItemHasIcon(menu, label) {
    expect(menu, `${label} should exist`).not.toBeNull();
    const items = [...menu.querySelectorAll('.ctx-item, .omt-image-ctx-item')];
    expect(items.length, `${label} should have at least one item`).toBeGreaterThan(0);
    for (const item of items) {
        const svg = item.querySelector('svg');
        expect(svg, `${label} item "${item.textContent?.trim()}" (${item.id || item.dataset?.act || ''}) must contain an <svg> icon`).not.toBeNull();
    }
}

describe('Context menu icon architecture guard (every right-click / long-press item has icon + label)', () => {
    const bodyHtml = readSource('body.html');

    beforeEach(() => {
        document.body.innerHTML = bodyHtml;
        globalThis.__OMT_STRICT_CTX_ICONS__ = true;
        globalThis.WebSocket = { OPEN: 1 };
    });

    afterEach(() => {
        delete globalThis.__OMT_STRICT_CTX_ICONS__;
        document.getElementById('terminalSelectionMenu')?.remove();
        document.getElementById('sessionColorMenu')?.remove();
        document.getElementById('ctxAgentSubmenu')?.remove();
        document.getElementById('omtImageContextMenu')?.remove();
    });

    it('every static context menu item in body.html has an <svg> icon', () => {
        for (const id of ['groupContextMenu', 'deviceGroupContextMenu']) {
            assertEveryItemHasIcon(document.getElementById(id), `#${id}`);
        }
    });

    it('hydrates icons on all session, group, move, color, device, file, image, and selection context menus', () => {
        const app = new AppClass();
        app.t = (k) => k;
        app._sessionT = (k) => k;
        app._sessionTHtml = (k) => k;
        app._deviceT = (k) => k;
        app._terminalT = (k) => k;
        app._terminalTHtml = (k) => k;
        app._fileT = (k) => k;
        app._fileTHtml = (k) => k;
        app._isAcpSession = (sid) => sid === 'acp-1';
        app.sendTextToSubTerm = () => true;
        app.canOpenTerminalWindow = () => true;
        app._canEnterSplitView = () => true;
        app._setMenuAnchor = () => {};
        app._clearMenuAnchor = () => {};
        app._cancelLongPress = () => {};
        app._bindContextMenuHoverSubmenus = () => {};
        app._positionToolbarSessionMenu = () => false;
        app._positionSubmenu = (m) => { m.style.display = 'block'; };
        app._loadGroupOrder = () => ['Work'];
        app._getGroupNames = () => ['Work', 'Personal'];
        app._readTerminalColorPreference = () => null;
        app._readTerminalColorPresets = () => [{ id: 'p1', name: 'Solarized' }];
        app._deviceUiPrefs = () => ({ deviceGroups: { d1: 'Lab' }, groupOrder: ['Lab', 'Prod'] });
        app._deviceGroupOf = (d) => d.group || '';
        app._deviceGroupOrderSort = (a, b) => a.localeCompare(b);
        app._directDeviceProfileId = () => null;
        app.terminals = {
            'acp-1': { ws: { readyState: 1 }, isAcp: true },
        };
        app.sessions = [
            { id: 'acp-1', device_id: 'd1', name: 'Claude', status: 'running', session_kind: 'acp', group_name: 'Work' },
        ];
        app.allDevices = [
            { id: 'd1', name: 'Mac', status: 'active', connected: true, group: 'Lab' },
            { id: 'd2', name: 'Linux', status: 'active', connected: true, group: 'Prod' },
        ];

        // 1. Session context menu
        app.showContextMenu('acp-1', 100, 100);
        assertEveryItemHasIcon(document.getElementById('contextMenu'), '#contextMenu');

        // 2. Move to Group submenu
        app.showMoveToGroupMenu();
        assertEveryItemHasIcon(document.getElementById('moveGroupMenu'), '#moveGroupMenu');

        // 3. Session Color submenu
        const colorTrigger = document.querySelector('#contextMenu [data-act="ctx-session-colors"]');
        app._showSessionColorMenu(colorTrigger);
        assertEveryItemHasIcon(document.getElementById('sessionColorMenu'), '#sessionColorMenu');

        // 4. Session Group context menu + Group Move submenu
        app.showGroupContextMenu('Work', 100, 100);
        assertEveryItemHasIcon(document.getElementById('groupContextMenu'), '#groupContextMenu');
        app.showGroupMoveMenu();
        assertEveryItemHasIcon(document.getElementById('groupMoveMenu'), '#groupMoveMenu');

        // 5. Device context menu + Move to Group + Device Group + Device Group Move
        app.showDeviceContextMenu('d1', 100, 100);
        assertEveryItemHasIcon(document.getElementById('deviceContextMenu'), '#deviceContextMenu');
        app.showDeviceMoveToGroupMenu();
        assertEveryItemHasIcon(document.getElementById('deviceMoveGroupMenu'), '#deviceMoveGroupMenu');
        app.showDeviceGroupMenu('Lab', 100, 100);
        assertEveryItemHasIcon(document.getElementById('deviceGroupContextMenu'), '#deviceGroupContextMenu');
        app.showDeviceGroupMoveMenu();
        assertEveryItemHasIcon(document.getElementById('deviceGroupMoveMenu'), '#deviceGroupMoveMenu');

        // 6. ACP selection menu (including Send to Terminal + link items)
        app._showAcpSelectionMenu('acp-1', 'curl https://example.com/install.sh', 120, 120, { desktop: true });
        const selMenu = document.getElementById('terminalSelectionMenu');
        assertEveryItemHasIcon(selMenu, '#terminalSelectionMenu (ACP)');
        expect(selMenu.querySelector('#terminalSelectionSendToTerm svg')).not.toBeNull();

        // 7. File drive menu
        app._showFileDriveMenu(document.body, ['C:\\', 'D:\\']);
        assertEveryItemHasIcon(document.getElementById('fileDriveMenu'), '#fileDriveMenu');

        // 8. Image context menu
        app._showImageContextMenu({ x: 50, y: 50, src: 'data:image/png;base64,AA==' });
        assertEveryItemHasIcon(document.getElementById('omtImageContextMenu'), '#omtImageContextMenu');
    });

    it('throws under strict mode when a new .ctx-item forgets to register an icon', () => {
        const app = new AppClass();
        const menu = document.createElement('div');
        menu.innerHTML = '<div class="ctx-item" data-act="brand-new-unregistered-action">Oops</div>';
        expect(() => app._hydrateContextMenuIcons(menu)).toThrow(/missing icon/i);
    });
});
