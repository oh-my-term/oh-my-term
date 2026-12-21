import { afterEach, beforeEach, vi } from 'vitest';
import * as osIcons from '../../os_icons.js';
import { fragmentClass, readSource } from './source.js';

const DialogApp = fragmentClass(
    readSource('js/utils.js'),
    readSource('js/dialog.js'),
    readSource('js/sessions.js'),
    readSource('js/devices.js'),
);

const { _errorCodeLine } = fragmentClass(readSource('js/app.js')).prototype;
let modal;

beforeEach(() => {
    localStorage.clear();
    document.body.replaceChildren();
    vi.stubGlobal('__omtOsIcons', osIcons);
});

afterEach(() => vi.unstubAllGlobals());

export function mountNewSessionModal(values = {}) {
    modal ??= new DOMParser().parseFromString(readSource('body.html'), 'text/html').getElementById('newSessionModal');
    document.body.replaceChildren(modal.cloneNode(true));
    for (const [id, value] of Object.entries(values)) document.getElementById(id).value = value;
}

export function sessionDefaultsApp({ deviceOverrides = {}, api = vi.fn() } = {}) {
    return Object.assign(new DialogApp(), {
        _deviceSessionOverride: id => deviceOverrides[id] || null,
        _syncUserPref: vi.fn(),
        api,
    });
}

function createActions(clients, response) {
    return {
        clients,
        sessions: [],
        t: key => key,
        fetchClients: vi.fn(async () => {}),
        fetchSessions: vi.fn(async () => {}),
        connectTerminal: vi.fn(),
        _emitCdpEvent: vi.fn(),
        _errorCodeLine: vi.fn(_errorCodeLine),
        _getGroupNames: () => ['Default'],
        _localCreateStorageWritable: vi.fn(async () => true),
        api: vi.fn(async () => response),
    };
}

const linuxClient = () => ({ device_id: 'd1', client_key: 'key1', client_os: 'linux' });

export function quickCreateApp({ groupName = 'build', deviceOverrides } = {}) {
    return Object.assign(sessionDefaultsApp({ deviceOverrides }), createActions([linuxClient()], { id: 'new-1' }), {
        sessions: [{ id: 's1', device_id: 'd1', group_name: groupName }],
        hideContextMenu: vi.fn(),
        _preferredNewSessionConnectionValue: () => 'd1:key1',
        _rememberNewSessionDevice: vi.fn(),
        showMessage: vi.fn(),
    });
}

export function filledDialog(response) {
    mountNewSessionModal({
        newDeviceId: 'd1:key1', newSessionKind: 'terminal', newCmd: '/usr/bin/bash', newArgs: '-l', newCwd: '/tmp', newGroupName: 'build',
    });
    return Object.assign(new DialogApp(), createActions([linuxClient()], response), {
        _resolveNewSessionDefaults: () => ({ cmd: '/usr/bin/bash', args: '', cwd: '' }),
        _rememberNewSessionDevice: vi.fn(),
        _runExclusiveUiAction: vi.fn(async (_key, _opts, fn) => fn()),
        closeNewSessionDialog: vi.fn(),
        showModalError: vi.fn(),
        t: vi.fn(key => key),
    });
}
