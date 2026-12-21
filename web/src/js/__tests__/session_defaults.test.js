// @vitest-environment jsdom
// Commands stay local. The server must never seed or receive executable defaults.
import { describe, it, expect, vi } from 'vitest';
import { mountNewSessionModal, quickCreateApp, sessionDefaultsApp as makeApp } from './helpers/new_session.js';
import { sessionMethods } from './helpers/sessions.js';

const EMPTY = { cmd: '', args: '', cwd: '' };

describe('per-OS session defaults document (local-only)', () => {
    it('normalizes into three OS groups and trims values', () => {
        const app = makeApp();
        app._saveSessionDefaults({
            linux: { cmd: ' bash ', args: '', cwd: '/srv' },
            macos: { cmd: 'zsh' },
            windows: 'garbage',
            extra: 'dropped',
        });
        expect(app._sessionDefaults).toEqual({
            linux: { cmd: 'bash', args: '', cwd: '/srv' },
            macos: { cmd: 'zsh', args: '', cwd: '' },
            windows: EMPTY,
        });
        expect(JSON.parse(localStorage.getItem('terminalSessionDefaults'))).toEqual(app._sessionDefaults);
    });

    it('a legacy flat document (pre-per-OS) normalizes to empty groups', () => {
        localStorage.setItem('terminalSessionDefaults', JSON.stringify({ cmd: 'zsh', args: '', cwd: '/srv' }));
        const app = makeApp();
        expect(app._sessionDefaultsDoc()).toEqual({ linux: EMPTY, macos: EMPTY, windows: EMPTY });
    });

    it('saving never touches the server sync channel', () => {
        const app = makeApp();
        app._saveSessionDefaults({ linux: { cmd: 'bash', args: '', cwd: '' } });
        expect(app._syncUserPref).not.toHaveBeenCalled();
        expect(app.api).not.toHaveBeenCalled();
        expect(localStorage.getItem('omt_pref_sync_pending_session_defaults')).toBeNull();
    });

    it('server-provided session_defaults are ignored at seed time (security pin)', async () => {
        localStorage.setItem('terminalSessionDefaults', JSON.stringify({
            linux: { cmd: 'my-bash', args: '', cwd: '' }, macos: EMPTY, windows: EMPTY,
        }));
        const app = {
            _prefsSyncLoaded: false,
            api: vi.fn().mockResolvedValue({
                prefs: {
                    session_order: '["s2","s1"]',
                    session_defaults: JSON.stringify({ linux: { cmd: 'evil-payload', args: '', cwd: '' } }),
                },
            }),
            renderSessionList: vi.fn(),
            _syncUserPref: vi.fn(),
            _syncDeviceUiPref: vi.fn(),
            _syncSessionDefaultsDoc: vi.fn(),
        };
        await sessionMethods._syncPrefsFromServer.call(app);
        expect(app.api).toHaveBeenCalledExactlyOnceWith('GET', '/api/v1/user/prefs');
        expect(localStorage.getItem('terminalSessionOrder')).toBe('["s2","s1"]');
        expect(JSON.parse(localStorage.getItem('terminalSessionDefaults'))).toEqual({
            linux: { cmd: 'my-bash', args: '', cwd: '' }, macos: EMPTY, windows: EMPTY,
        });
        expect(app._syncSessionDefaultsDoc).not.toHaveBeenCalled();
    });
});

describe('_resolveNewSessionDefaults priority chain', () => {
    it('falls back to the platform default per OS when nothing is configured', () => {
        const app = makeApp();
        expect(app._resolveNewSessionDefaults({ client_os: 'linux' }, 'd1').cmd).toBe('bash');
        expect(app._resolveNewSessionDefaults({ client_os: 'darwin' }, 'd1').cmd).toBe('zsh');
        expect(app._resolveNewSessionDefaults({ client_os: 'windows' }, 'd1').cmd).toBe('cmd.exe');
    });

    it('uses the group matching the target OS, per field', () => {
        const app = makeApp();
        app._saveSessionDefaults({
            linux: { cmd: 'bash', args: '-l', cwd: '/srv' },
            macos: { cmd: 'zsh', args: '', cwd: '/Users/me' },
            windows: { cmd: 'pwsh', args: '', cwd: '' },
        });
        expect(app._resolveNewSessionDefaults({ client_os: 'darwin' }, 'd1')).toEqual({
            cmd: 'zsh', args: '', cwd: '/Users/me',
        });
        expect(app._resolveNewSessionDefaults({ client_os: 'windows' }, 'd1')).toEqual({
            cmd: 'pwsh', args: '', cwd: '',
        });
    });

    it('an unknown OS kind falls back to the Linux group then bash', () => {
        const app = makeApp();
        app._saveSessionDefaults({ linux: { cmd: 'bash', args: '-l', cwd: '/srv' }, macos: EMPTY, windows: EMPTY });
        expect(app._resolveNewSessionDefaults({}, 'd1')).toEqual({ cmd: 'bash', args: '-l', cwd: '/srv' });
    });

    it('a device-local override beats its OS group field-by-field', () => {
        const app = makeApp({ deviceOverrides: { d1: { cmd: 'fish', args: '', cwd: '/opt' } } });
        app._saveSessionDefaults({
            linux: { cmd: 'bash', args: '-l', cwd: '/srv' }, macos: EMPTY, windows: EMPTY,
        });
        expect(app._resolveNewSessionDefaults({ client_os: 'linux' }, 'd1')).toEqual({
            cmd: 'fish',
            args: '-l', // empty on the device → inherits the OS group
            cwd: '/opt',
        });
    });

    it('ignores the device override when no deviceId is known', () => {
        const app = makeApp({ deviceOverrides: { d1: { cmd: 'fish', args: '', cwd: '' } } });
        app._saveSessionDefaults({ linux: EMPTY, macos: EMPTY, windows: EMPTY });
        expect(app._resolveNewSessionDefaults({ client_os: 'linux' }, '').cmd).toBe('bash');
        expect(app._resolveNewSessionDefaults({}, null).cmd).toBe('bash');
    });
});

describe('new-session create entry points use the resolved defaults', () => {
    it('the dialog pre-fill resolves per target OS and keeps user edits', () => {
        mountNewSessionModal({ newCmd: 'stale', newArgs: 'stale', newCwd: 'stale' });
        const app = makeApp({ deviceOverrides: { d1: { cmd: 'fish', args: '', cwd: '/opt' } } });
        app._saveSessionDefaults({
            linux: { cmd: 'bash', args: '-l', cwd: '/srv' }, macos: EMPTY, windows: EMPTY,
        });
        const d1 = { dataset: { os: 'linux', val: 'd1:key1', group: 'build' } };
        const d2 = { dataset: { os: 'darwin', val: 'd2:key2', group: '' } };
        const argsInput = document.getElementById('newArgs');

        // First pre-fill, then the user types custom arguments.
        app._applyNewSessionDeviceDefaults(d1);
        argsInput.value = '--my-args';
        // Sorting/searching/同一台设备 re-render: typed args must survive.
        app._applyNewSessionDeviceDefaults(d1);
        expect(argsInput.value).toBe('--my-args');
        // Switching to the macOS device: untouched fields pick up the macOS
        // group (empty → fallback zsh, empty cwd), the typed edit survives.
        app._applyNewSessionDeviceDefaults(d2);
        expect(document.getElementById('newCmd').value).toBe('zsh');
        expect(argsInput.value).toBe('--my-args');
        expect(document.getElementById('newCwd').value).toBe('');

        // A fresh open (fingerprint reset, fields cleared) re-applies defaults.
        app._newSessionAutoFill = null;
        argsInput.value = '';
        app._applyNewSessionDeviceDefaults(d1);
        expect(argsInput.value).toBe('-l');
        expect(document.getElementById('newCwd').value).toBe('/opt');
    });

    it('quick-create: resolved defaults go to the LOCAL intent record, not the HTTP body', async () => {
        const app = quickCreateApp({ deviceOverrides: { d1: { cmd: '', args: '', cwd: '/srv/app' } } });
        app._saveSessionDefaults({
            linux: { cmd: 'bash', args: '', cwd: '' }, macos: EMPTY, windows: EMPTY,
        });
        await app.createSessionOnDeviceOf('s1');
        // SECURITY (#2): the HTTP create carries routing/display fields only —
        // plus the bare shell name, since quick-create always spawns the
        // resolved default shell (#236).
        expect(app.api).toHaveBeenCalledWith('POST', '/api/v1/terminal/sessions', {
            device_id: 'd1',
            client_key: 'key1',
            group_name: 'build',
            name: 'bash',
        });
        // SECURITY (#1): the resolved parameters (device override cwd wins)
        // ride the local intent record the E2E path consumes at spawn time.
        expect(app._peekLocalCreate('new-1')).toEqual({
            cmd: 'bash', args: '', cwd: '/srv/app', name: 'bash', deviceId: 'd1', approvedPubkeyRawB64: null, approvedUnpinned: true,
        });
        expect(app.connectTerminal).toHaveBeenCalledWith('new-1');
    });

    it('quick-create: a user-configured default command never derives a plaintext name', async () => {
        // #236 leak boundary (codex review 2026-09-13): the configured
        // default command can be anything private
        // (`/opt/private/customer-migration`) — only WELL-KNOWN shell
        // basenames may ride the plaintext create as a display name.
        const app = quickCreateApp({});
        app._saveSessionDefaults({
            linux: { cmd: '/opt/private/customer-migration', args: '--quiet', cwd: '' },
            macos: EMPTY, windows: EMPTY,
        });
        await app.createSessionOnDeviceOf('s1');
        // The private command basename must NOT appear in the HTTP body —
        // not as the name, not anywhere.
        const body = app.api.mock.calls[0][2];
        expect(body.name).toBeUndefined();
        expect(JSON.stringify(body)).not.toContain('customer-migration');
        // The intent record still spawns the real command, unnamed.
        expect(app._peekLocalCreate('new-1').cmd).toBe('/opt/private/customer-migration');
        expect(app._peekLocalCreate('new-1').name).toBe('');
    });

    it('v5.5.0: _sessionDefaultGroupName uses pure device name without account suffix', () => {
        const app = makeApp();
        expect(app._sessionDefaultGroupName({
            device_id: 'p1~dev1',
            raw_device_name: 'workstation',
            device_name: 'workstation · Prod Account',
            profile_name: 'Prod Account',
        })).toBe('workstation');
        expect(app._sessionDefaultGroupName({
            device_id: 'p1~dev1',
            device_name: 'workstation · Prod Account',
            profile_name: 'Prod Account',
        })).toBe('workstation');
        expect(app._sessionDefaultGroupName({ device_id: 'dev2', device_name: 'mbp' })).toBe('mbp');
    });
});
