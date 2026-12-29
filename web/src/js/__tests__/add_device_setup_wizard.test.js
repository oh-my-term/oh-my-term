import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { JSDOM } from 'jsdom';
import { fragmentClass, readSource } from './helpers/source.js';
import { createOmtI18n, escapeHtml, OMT_I18N_DICTIONARIES } from '../i18n.js';

const body = JSDOM.fragment(readSource('body.html'));
const dialogs = ['addClientModal', 'setupSuccessModal', 'newSessionModal'].map(id => body.getElementById(id));
const DialogApp = fragmentClass(readSource('js/dialog.js'), readSource('js/sessions.js'), readSource('js/devices.js'));
const crypto = fragmentClass(readSource('js/crypto.js')).prototype;
const { t, tHtml } = createOmtI18n(OMT_I18N_DICTIONARIES, { navigator: { language: 'en' } });
const byId = id => document.getElementById(id);

beforeEach(() => {
    vi.useFakeTimers();
    const { window } = new JSDOM('<!doctype html>', { url: 'https://example.com' });
    const { document } = window;
    document.body.append(...dialogs.map(node => document.importNode(node, true)));
    vi.stubGlobal('window', window);
    vi.stubGlobal('document', document);
    vi.stubGlobal('localStorage', window.localStorage);
});

afterEach(() => {
    window.close();
    vi.unstubAllGlobals();
    vi.useRealTimers();
});

function flushMicrotasks() {
    return Promise.resolve().then(() => Promise.resolve());
}

function buildApp(overrides = {}) {
    const app = Object.assign(new DialogApp(), {
        _serverUrl: '',
        _username: 'tester',
        _isTauri: false,
        cryptoReady: true,
        _identity: { publicKey: 'ssh-ed25519 TESTKEY tester@browser' },
        _identityPublicKeyWithClientName() { return this._identity?.publicKey || ''; },
        clients: [],
        api: vi.fn(),
        fetchClients: vi.fn(async () => {}),
        escHtml: escapeHtml,
        escAttr: escapeHtml,
        t, tHtml,
        _readOmtcSource: () => '',
        _readOmtcPubkey: () => '',
        _deducedPrefix: () => '',
        _getGroupNames: () => [],
        _nativeErrorText: crypto._nativeErrorText,
    }, overrides);
    vi.stubGlobal('app', app);
    return app;
}

describe('Add Device setup wizard', () => {
    let app;
    beforeEach(() => { app = buildApp(); });

    function mockSetup(...statuses) {
        app.api = vi.fn(async (method, path) => {
            const expires_at = '2026-05-22T12:00:00Z';
            if (method === 'POST' && path === '/api/v1/devices/setup-token') {
                return { setup_token: 'TOK', setup_id: 'setup-1', expires_at };
            }
            if (method === 'GET' && path === '/api/v1/devices/setup-token/setup-1/status') {
                const status = await (statuses.length > 1 ? statuses.shift() : statuses[0]);
                return { device_id: '', device_name: '', expires_at, ...status };
            }
            throw new Error('unexpected ' + method + ' ' + path);
        });
    }

    it('keeps setup wizard status and success surfaces free of dark-theme inline colors', () => {
        expect(byId('setupStatusArea').getAttribute('style') || '').not.toMatch(/#11111b|#d4d4e0|#2a2a44/);
        expect(byId('setupSuccessArea').getAttribute('style') || '').not.toMatch(/rgba\(34,197,94|#dcfce7|#d4d4e0/);
        const guide = byId('setupBootstrapGuide');
        for (const element of [guide, ...guide.querySelectorAll('[style]')]) {
            expect(element.getAttribute('style') || '').not.toMatch(/#d4d4e0|#a0a0b8/);
        }
    });

    it('uses the Android native identity key without showing the browser-key warning', async () => {
        const nativeKey = 'ssh-ed25519 ANDROIDKEY omt@android';
        app._nativeIdentityBridge = true;
        app._getIdentityPublicKeySSH = vi.fn(async () => nativeKey);
        mockSetup({ state: 'issued' });

        await app.openAddClient();
        await flushMicrotasks();

        expect(app._getIdentityPublicKeySSH).toHaveBeenCalledOnce();
        expect(byId('setupKeyWarning').style.display).toBe('none');
        expect(byId('setupPubkey').textContent).toBe(nativeKey);
        expect(byId('setupCmdBox').style.display).not.toBe('none');
        expect(byId('setupLinuxCmd').textContent).toContain(nativeKey);
    });

    it('stays closed when a pending native identity lookup finishes after Close', async () => {
        const nativeKey = Promise.withResolvers();
        app._nativeIdentityBridge = true;
        app._getIdentityPublicKeySSH = vi.fn(() => nativeKey.promise);

        const opening = app.openAddClient();
        await flushMicrotasks();
        app.closeAddClient();
        nativeKey.resolve('ssh-ed25519 LATEKEY omt@android');
        await opening;
        await flushMicrotasks();

        expect(byId('addClientModal').style.display).toBe('none');
        expect(app.api).not.toHaveBeenCalled();
        expect(byId('setupCmdBox').style.display).toBe('none');
        expect(byId('setupSuccessArea').style.display).toBe('none');
    });

    it('polls from waiting to registered to online and renders a success handoff', async () => {
        const device = { device_id: 'dev-online', device_name: 'Laptop' };
        mockSetup({ state: 'issued' }, { state: 'registered', ...device }, { state: 'online', ...device });

        await app.openAddClient();
        expect(byId('setupStatusArea').textContent).toContain('Waiting for the install command to run.');

        await vi.advanceTimersByTimeAsync(1000);
        expect(byId('setupStatusArea').textContent).toContain('Registered. Waiting for omtc to come online.');

        await vi.advanceTimersByTimeAsync(1000);
        expect(byId('setupStatusArea').textContent).toContain('Device online.');
        expect(byId('addClientModal').style.display).toBe('none');
        expect(byId('setupSuccessModal').style.display).toBe('flex');
        expect(byId('setupSuccessArea').textContent).toContain('16-character device fingerprint');
        expect(byId('setupSuccessArea').textContent).not.toContain('omtc status');
        expect(byId('setupSuccessArea').textContent).toContain('omtc tofu');
        expect(byId('setupCreateSessionBtn').style.display).not.toBe('none');
    });

    it('clicking Create Session opens the existing new-session modal and preselects the freshest matching device row', async () => {
        app.fetchClients = vi.fn(async () => {
            app.clients = [
                { device_id: 'dev-other', client_key: 'key-other', device_name: 'Other', client_os: 'linux' },
                {
                    device_id: 'dev-online',
                    client_key: 'key-stale',
                    device_name: 'Laptop',
                    client_os: 'linux',
                    last_seen_at: '2026-05-22T10:00:00Z',
                    created_at: '2026-05-22T08:00:00Z',
                },
                {
                    device_id: 'dev-online',
                    client_key: 'key-fresh',
                    device_name: 'Laptop',
                    client_os: 'linux',
                    last_seen_at: '2026-05-22T11:00:00Z',
                    created_at: '2026-05-22T09:00:00Z',
                },
            ];
        });
        mockSetup({ state: 'online', device_id: 'dev-online', device_name: 'Laptop' });

        await app.openAddClient();
        await flushMicrotasks();
        expect(byId('setupCreateSessionBtn').style.display).not.toBe('none');

        await app._setupCreateSession();

        expect(byId('addClientModal').style.display).toBe('none');
        expect(byId('setupSuccessModal').style.display).toBe('none');
        expect(byId('newSessionModal').style.display).toBe('flex');
        expect(byId('newDeviceId').value).toBe('dev-online:key-fresh');
        expect(document.querySelector('#newConnectionList .conn-item.selected')?.dataset.val).toBe('dev-online:key-fresh');
    });

    it('clicking Create Session leaves selection empty when the fetched client list does not include the requested device', async () => {
        app.fetchClients = vi.fn(async () => {
            app.clients = [
                { device_id: 'dev-other', client_key: 'key-other', device_name: 'Other', client_os: 'linux' },
                { device_id: 'dev-alt', client_key: 'key-alt', device_name: 'Alt', client_os: 'linux' },
            ];
        });
        mockSetup({ state: 'online', device_id: 'dev-missing', device_name: 'Missing Box' });

        await app.openAddClient();
        await flushMicrotasks();
        expect(byId('setupCreateSessionBtn').style.display).not.toBe('none');

        await app._setupCreateSession();

        expect(byId('newSessionModal').style.display).toBe('flex');
        expect(byId('newDeviceId').value).toBe('');
        expect(document.querySelector('#newConnectionList .conn-item.selected')).toBeNull();
    });

    it.each(['regenerate', 'reopen'])('ignores stale poll responses after %s', async action => {
        const previous = Promise.withResolvers();
        const current = { state: 'online', device_id: 'dev-fresh', device_name: 'Fresh Box' };
        const token = vi.fn().mockReturnValueOnce('old').mockReturnValueOnce('new');
        const status = vi.fn().mockReturnValueOnce({ state: 'issued' }).mockReturnValue(current);
        app.api = vi.fn(async (method, path) => {
            if (method === 'POST' && path === '/api/v1/devices/setup-token') {
                const id = token();
                return { setup_token: id.toUpperCase(), setup_id: id, expires_at: '2026-05-22T13:00:00Z' };
            }
            if (method === 'GET' && path === '/api/v1/devices/setup-token/old/status') return previous.promise;
            if (method === 'GET' && path === '/api/v1/devices/setup-token/new/status') return status();
            throw new Error('unexpected ' + method + ' ' + path);
        });

        await app.openAddClient();
        await vi.advanceTimersByTimeAsync(1000);
        expect(app.api.mock.calls.at(-1).slice(0, 2)).toEqual(['GET', '/api/v1/devices/setup-token/old/status']);
        if (action === 'regenerate') await app._setupGenerateToken(app._identity.publicKey);
        else {
            app.closeAddClient();
            await app.openAddClient();
        }
        expect(byId('setupStatusArea').textContent).toContain('Waiting for the install command to run.');
        previous.resolve({ state: 'online', device_id: 'dev-stale', device_name: 'Stale Device' });
        await flushMicrotasks();
        expect(byId('setupStatusArea').textContent).not.toContain('Stale Device');
        expect(byId('setupSuccessArea').textContent).not.toContain('Stale Device');

        await vi.advanceTimersByTimeAsync(1000);
        expect(byId('setupSuccessArea').textContent).toContain('Fresh Box');
        expect(byId('setupCreateSessionBtn').style.display).not.toBe('none');
    });

    it('shows regenerate when setup expires and stops polling', async () => {
        mockSetup({ state: 'expired' });

        await app.openAddClient();
        await vi.advanceTimersByTimeAsync(1000);

        expect(byId('setupStatusArea').textContent).toContain('Setup expired. Generate a new command to continue.');
        expect(byId('setupRegenerateBtn').style.display).not.toBe('none');

        const callsAfterExpiry = app.api.mock.calls.length;
        await vi.advanceTimersByTimeAsync(5000);
        await flushMicrotasks();
        expect(app.api.mock.calls.length).toBe(callsAfterExpiry);
    });

    it.each([true, false])('recovers from a temporary status failure with error node present %s', async hasErrorNode => {
        const poll = Promise.withResolvers();
        mockSetup(poll.promise, {
            state: 'online', device_id: 'dev-online', device_name: 'Recovered Box',
        });
        await app.openAddClient();
        if (!hasErrorNode) byId('setupError').remove();
        poll.reject(new Error('temporary network issue'));
        await vi.advanceTimersByTimeAsync(0);
        if (hasErrorNode) {
            expect(byId('setupError').textContent).toBe('Failed: temporary network issue');
            expect(byId('setupError').style.display).toBe('block');
        }
        expect(byId('setupCmdBox').style.display).toBe('');
        await vi.advanceTimersByTimeAsync(1000);
        expect(byId('setupStatusArea').textContent).toContain('Device online.');
        expect(byId('setupSuccessArea').textContent).toContain('Recovered Box');
        expect(byId('setupCreateSessionBtn').style.display).not.toBe('none');
    });
});

describe('Add Device wizard installation methods', () => {
    const V2_SHELL = { ssh_install: true, ssh_install_version: 2 };
    const V1_SHELL = { ssh_install: true, ssh_install_version: 0 };
    let app, shellInvokes;

    async function openWizard(shellInfo = V2_SHELL) {
        shellInvokes = [];
        if (shellInfo) window.__omtShellBridge = { invokeCommand: () => () => async () => null };
        app = buildApp({
            _shellInfo: shellInfo,
            cryptoReady: false,
            _identity: null,
            _isIdentityEncrypted: () => false,
            api: vi.fn(async () => ({ setup_token: 'TOK', setup_id: 'sid', expires_at: '' })),
            _sshInvoke(cmd, args) {
                shellInvokes.push([cmd, args]);
                if (cmd === 'ssh_install_forget') return Promise.resolve(null);
                return Promise.reject(new Error('not stubbed: ' + cmd));
            },
        });
        await app.openAddClient();
        await flushMicrotasks();
    }

    async function openSsh(user = 'op') {
        await openWizard();
        byId('sshHost').value = 'target.lan';
        byId('sshUser').value = user;
        window.__TAURI__ = { core: { Channel: class { onmessage = null; } } };
    }

    function configureInstaller() {
        app._setupToken = 'TOK';
        app._setupOrigin = 'https://example.com';
        app._setupAuthorizedPubkey = 'ssh-ed25519 X';
        app._downloadCatalogUrl = () => 'https://example.com/metainfo.json';
        app._shellQuote = (v) => "'" + v + "'";
    }

    function linuxReport() {
        return {
            uname_os: 'Linux', uname_arch: 'x86_64',
            detected_platform: 'linux/amd64', platform_matches: true,
            sftp_available: true, resume_mode: false, tools_missing: [],
        };
    }

    it.each([['no shell', null], ['legacy shell', V1_SHELL]])('shows only copy-paste with %s', async (_, shell) => {
        await openWizard(shell);
        expect(byId('setupMethodRow').hidden).toBe(true);
        expect(byId('setupMethodTabs').style.display).toBe('none');
        expect(byId('setupPaneSsh').style.display).toBe('none');
        expect(byId('setupPaneCopy').style.display).not.toBe('none');
    });

    it.each(['setup', 'setupDirect'])('keeps %s mirror settings and command copying within their rows', async prefix => {
        await openWizard();
        const advanced = byId(prefix + 'MirrorAdvanced');
        expect(advanced.parentElement.contains(byId(prefix + 'Mirror'))).toBe(true);
        expect(advanced.open).toBe(false);
        advanced.querySelector('summary').click();
        expect(advanced.open).toBe(true);
        expect(advanced.contains(byId(prefix + 'MirrorVersion'))).toBe(true);
        expect(advanced.contains(byId(prefix + 'MirrorCustomUrl'))).toBe(true);
        const writeText = vi.fn(async () => {});
        vi.stubGlobal('navigator', { clipboard: { writeText } });
        for (const platform of ['Linux', 'Windows']) {
            const id = prefix + platform + 'Cmd';
            const command = 'example ' + platform.repeat(40);
            app._setInstallCmdBox(id, command);
            const code = byId(id);
            const copy = code.closest('.setup-install-command').querySelector('[data-act="copy-install-cmd"]');
            expect(copy.dataset.argId).toBe(id);
            expect(code.querySelector('.setup-cmd-tail').hidden).toBe(true);
            app.copyInstallCmd(id, copy);
            expect(writeText).toHaveBeenLastCalledWith(command);
            app._toggleInstallCmdCollapse(id);
            expect(code.querySelector('.setup-cmd-tail').hidden).toBe(false);
        }
    });

    it('v2 shell defaults to the copy command and can still switch to SSH', async () => {
        await openWizard();
        expect(byId('setupMethodRow').hidden).toBe(false);
        expect(byId('setupMethodTabs').style.display).not.toBe('none');
        expect(byId('setupPaneSsh').style.display).toBe('none');
        expect(byId('setupPaneCopy').style.display).toBe('block');
        expect(byId('setupPaneUnix').style.display).toBe('block');
        app.switchSetupOs('windows');
        expect(byId('setupPaneUnix').style.display).toBe('none');
        expect(byId('setupPaneWindows').style.display).toBe('block');
        app.switchSetupMethod('ssh');
        expect(byId('setupPaneSsh').style.display).toBe('block');
        expect(byId('setupPaneCopy').style.display).toBe('none');
        app.switchSetupMethod('copy');
        expect(byId('setupPaneWindows').style.display).toBe('block');
        app.switchSetupMethod('ssh');
        app.closeAddClient();
        await app.openAddClient();
        expect(byId('setupPaneSsh').style.display).toBe('none');
        expect(byId('setupPaneUnix').style.display).toBe('block');
    });

    it('probe stores the detected platform; run spec carries it and the session id', async () => {
        await openSsh();
        const report = linuxReport();
        app._sshInvoke = (cmd, args) => {
            shellInvokes.push([cmd, args]);
            if (cmd === 'ssh_install_forget') return Promise.resolve(null);
            if (cmd === 'ssh_install_probe') return Promise.resolve(report);
            throw new Error('not stubbed: ' + cmd);
        };
        await app.sshProbe();
        await flushMicrotasks();
        expect(byId('sshProbeResult').textContent).toContain('Linux x86_64');
        expect(byId('sshRunBtn').style.display).not.toBe('none');
        const probeArgs = shellInvokes.find(([c]) => c === 'ssh_install_probe')[1];
        expect(probeArgs.spec.platform).toBeUndefined();
        expect(probeArgs.spec.detected_platform).toBeUndefined();
        expect(typeof probeArgs.sessionId).toBe('string');
        const spec = app._sshSpecFromForm();
        expect(spec.platform).toBe('linux/amd64');
        expect(spec.target.host).toBe('target.lan');
        expect(spec.topology.jump).toBeUndefined();
    });

    it('connection edit after a probe invalidates it and forgets the session', async () => {
        await openSsh();
        const report = linuxReport();
        app._sshInvoke = (cmd, args) => {
            shellInvokes.push([cmd, args]);
            if (cmd === 'ssh_install_forget') return Promise.resolve(null);
            if (cmd === 'ssh_install_probe') return Promise.resolve(report);
            throw new Error('not stubbed: ' + cmd);
        };
        await app.sshProbe();
        await flushMicrotasks();
        const firstSession = app._sshSessionId;
        // Editing a connection detail must invalidate probe + session.
        byId('sshPort').value = '2222';
        byId('sshPort').onchange();
        expect(app._sshSessionId).not.toBe(firstSession);
        expect(app._sshProbeReport).toBeNull();
        expect(byId('sshRunBtn').style.display).toBe('none');
        expect(byId('sshProbeResult').textContent)
            .toContain('Connection details changed');
        const forgets = shellInvokes.filter(([c]) => c === 'ssh_install_forget');
        expect(forgets.length).toBe(1);
        expect(forgets[0][1].sessionId).toBe(firstSession);
    });

    it('a stale probe resolve (field edited mid-probe) cannot resurrect ready state', async () => {
        await openSsh();
        let resolveProbe;
        const report = linuxReport();
        app._sshInvoke = (cmd, args) => {
            shellInvokes.push([cmd, args]);
            if (cmd === 'ssh_install_forget') return Promise.resolve(null);
            if (cmd === 'ssh_install_probe') {
                return new Promise((resolve) => { resolveProbe = resolve; });
            }
            return Promise.reject(new Error('not stubbed: ' + cmd));
        };
        const probing = app.sshProbe();
        await flushMicrotasks();
        const sessionAtProbe = app._sshSessionId;
        // The user edits a connection detail WHILE the probe is in flight.
        byId('sshHost').value = 'other.lan';
        byId('sshHost').onchange();
        expect(app._sshSessionId).not.toBe(sessionAtProbe);
        resolveProbe(report);
        await probing;
        await flushMicrotasks();
        // The stale report must be dropped: no report, the Install button
        // stays out of the DOM (gitea #9 display flow).
        expect(app._sshProbeReport).toBeNull();
        expect(byId('sshRunBtn').style.display).toBe('none');
        expect(byId('sshProbeResult').textContent)
            .toContain('Connection details changed');
    });

    it('run aborts when the wizard session drifted (never falls into the legacy path)', async () => {
        await openSsh();
        const report = linuxReport();
        app._sshInvoke = (cmd, args) => {
            shellInvokes.push([cmd, args]);
            if (cmd === 'ssh_install_forget') return Promise.resolve(null);
            if (cmd === 'ssh_install_probe') return Promise.resolve(report);
            if (cmd === 'installer_metainfo_verify') {
                return Promise.resolve({ token: 'tok', binaries: [{ key: 'omtc-linux-amd64-v1.2.3.gz' }] });
            }
            return Promise.reject(new Error('not stubbed: ' + cmd));
        };
        await app.sshProbe();
        await flushMicrotasks();
        configureInstaller();
        const running = app.sshRun();
        await flushMicrotasks();
        // Close the wizard WHILE the metainfo verify is awaited — the run
        // must abort instead of invoking ssh_install_run with a dead
        // session (and must never call it with sessionId null).
        app.closeAddClient();
        await running;
        await flushMicrotasks();
        const runCalls = shellInvokes.filter(([c]) => c === 'ssh_install_run');
        expect(runCalls.length).toBe(0);
    });

    it('probe failure keeps Install out of the DOM and points at the retry path (gitea #9)', async () => {
        await openSsh('root');
        app._sshInvoke = (cmd) => {
            if (cmd === 'ssh_install_forget') return Promise.resolve(null);
            if (cmd === 'ssh_install_probe') {
                return Promise.reject(new Error('authentication failed (wrong password or key)'));
            }
            throw new Error('not stubbed: ' + cmd);
        };
        await app.sshProbe();
        await flushMicrotasks();
        expect(byId('sshProbeResult').textContent)
            .toContain('authentication failed');
        expect(byId('sshProbeHint').style.display).toBe('block');
        expect(byId('sshProbeHint').textContent).toBe(t('ssh_probe_failed_next'));
        expect(byId('sshRunBtn').style.display).toBe('none');
    });

    it('probe success reveals Install with a next-step hint, reopening the wizard clears it (gitea #9)', async () => {
        await openSsh();
        const report = linuxReport();
        app._sshInvoke = (cmd) => {
            if (cmd === 'ssh_install_forget') return Promise.resolve(null);
            if (cmd === 'ssh_install_probe') return Promise.resolve(report);
            throw new Error('not stubbed: ' + cmd);
        };
        await app.sshProbe();
        await flushMicrotasks();
        expect(byId('sshRunBtn').style.display).toBe('block');
        expect(byId('sshProbeHint').textContent).toBe(t('ssh_probe_ok_next'));
        // A fresh wizard open must not show the previous open's ready
        // state — including the probe-derived rows (codex P2).
        byId('sshResumeNote').style.display = 'block';
        byId('sshMacAutostartRow').style.display = 'block';
        await app.openAddClient();
        await flushMicrotasks();
        expect(byId('sshRunBtn').style.display).toBe('none');
        expect(byId('sshProbeHint').style.display).toBe('none');
        expect(byId('sshProbeResult').style.display).toBe('none');
        expect(byId('sshResumeNote').style.display).toBe('none');
        expect(byId('sshMacAutostartRow').style.display).toBe('none');
    });

    it('a failed download arms Retry against the same session (no fresh probe)', async () => {
        await openSsh();
        const report = linuxReport();
        app._sshInvoke = (cmd, args) => {
            shellInvokes.push([cmd, args]);
            if (cmd === 'ssh_install_forget') return Promise.resolve(null);
            if (cmd === 'ssh_install_probe') return Promise.resolve(report);
            if (cmd === 'installer_metainfo_verify') {
                return Promise.resolve({ token: 'tok', binaries: [{ key: 'omtc-linux-amd64-v1.2.3.gz' }] });
            }
            if (cmd === 'installer_download_start') return Promise.resolve('dl-1');
            throw new Error('not stubbed: ' + cmd);
        };
        await app.sshProbe();
        await flushMicrotasks();
        configureInstaller();
        // Drive sshRun until the metainfo await, then fail the download.
        const running = app.sshRun();
        await flushMicrotasks();
        const runCall = shellInvokes.filter(([c]) => c === 'installer_download_start').pop();
        expect(runCall).toBeTruthy();
        runCall[1].onProgress.onmessage({ state: 'failed', error: 'checksum mismatch' });
        await running;
        await flushMicrotasks();
        expect(byId('sshRunBtn').style.display).toBe('block');
        expect(byId('sshRunBtn').textContent).toBe(t('ssh_retry_install'));
        expect(byId('sshCancelBtn').style.display).toBe('none');
        expect(byId('sshProbeHint').textContent).toBe(t('ssh_install_failed_retry'));
        expect(byId('sshProgressLog').textContent).toContain('checksum mismatch');
        // The probe report and session survive: Retry must not need them
        // rebuilt.
        expect(app._sshProbeReport).toBe(report);
        expect(typeof app._sshSessionId).toBe('string');
        expect(shellInvokes.filter(([c]) => c === 'ssh_install_forget').length).toBe(0);
    });

    it('retry re-runs the install without another probe', async () => {
        await openSsh();
        const report = linuxReport();
        let downloads = 0;
        app._sshInvoke = (cmd, args) => {
            shellInvokes.push([cmd, args]);
            if (cmd === 'ssh_install_forget') return Promise.resolve(null);
            if (cmd === 'ssh_install_probe') return Promise.resolve(report);
            if (cmd === 'installer_metainfo_verify') {
                return Promise.resolve({ token: 'tok', binaries: [{ key: 'omtc-linux-amd64-v1.2.3.gz' }] });
            }
            if (cmd === 'installer_download_start') {
                downloads += 1;
                const n = downloads;
                // First attempt fails, the retry succeeds.
                Promise.resolve().then(() => args.onProgress.onmessage(
                    n === 1
                        ? { state: 'failed', error: 'checksum mismatch' }
                        : { state: 'done', download_id: 'dl-' + n },
                ));
                return Promise.resolve('dl-' + n);
            }
            if (cmd === 'ssh_install_run') return Promise.resolve('task-1');
            throw new Error('not stubbed: ' + cmd);
        };
        await app.sshProbe();
        await flushMicrotasks();
        configureInstaller();
        await app.sshRun();
        await flushMicrotasks();
        expect(byId('sshRunBtn').style.display).toBe('block');
        // Retry: the same button, no probe.
        await app.sshRun();
        await flushMicrotasks();
        expect(shellInvokes.filter(([c]) => c === 'ssh_install_probe').length).toBe(1);
        expect(shellInvokes.filter(([c]) => c === 'installer_metainfo_verify').length).toBe(2);
        expect(shellInvokes.filter(([c]) => c === 'ssh_install_run').length).toBe(1);
        expect(app._sshTaskId).toBe('task-1');
    });

    it('POSIX works without an SFTP subsystem (exec-channel upload); Windows still needs it', async () => {
        await openSsh();
        app._sshInvoke = (cmd) => {
            if (cmd === 'ssh_install_forget') return Promise.resolve(null);
            if (cmd === 'ssh_install_probe') {
                return Promise.resolve({
                    uname_os: 'Linux', uname_arch: 'aarch64',
                    detected_platform: 'linux/arm64', platform_matches: true,
                    sftp_available: false, resume_mode: false, tools_missing: [],
                });
            }
            throw new Error('not stubbed: ' + cmd);
        };
        await app.sshProbe();
        await flushMicrotasks();
        expect(byId('sshRunBtn').style.display).toBe('block');
        expect(byId('sshProbeResult').textContent).not.toContain('sftp');

        // Windows keeps the SFTP push path, so the gate stays.
        app._sshInvoke = (cmd) => {
            if (cmd === 'ssh_install_forget') return Promise.resolve(null);
            if (cmd === 'ssh_install_probe') {
                return Promise.resolve({
                    uname_os: 'Windows', uname_arch: 'x86_64',
                    detected_platform: 'windows/amd64', platform_matches: true,
                    sftp_available: false, resume_mode: false, tools_missing: [],
                });
            }
            throw new Error('not stubbed: ' + cmd);
        };
        await app.sshProbe();
        await flushMicrotasks();
        expect(byId('sshRunBtn').style.display).toBe('none');
        expect(byId('sshProbeResult').textContent).toContain('sftp');
    });

    it('a run failure keeps the wizard session so Retry can reuse it', async () => {
        await openSsh();
        const report = linuxReport();
        const channels = [];
        app._sshInvoke = (cmd, args) => {
            shellInvokes.push([cmd, args]);
            if (cmd === 'ssh_install_forget') return Promise.resolve(null);
            if (cmd === 'ssh_install_probe') return Promise.resolve(report);
            if (cmd === 'installer_metainfo_verify') {
                return Promise.resolve({ token: 'tok', binaries: [{ key: 'omtc-linux-amd64-v1.2.3.gz' }] });
            }
            if (cmd === 'installer_download_start') {
                Promise.resolve().then(() => args.onProgress.onmessage({ state: 'done', download_id: 'dl-1' }));
                return Promise.resolve('dl-1');
            }
            if (cmd === 'ssh_install_run') return Promise.resolve('task-1');
            throw new Error('not stubbed: ' + cmd);
        };
        window.__TAURI__ = {
            core: { Channel: function () { this.onmessage = null; channels.push(this); } },
        };
        await app.sshProbe();
        await flushMicrotasks();
        configureInstaller();
        // The probe above already made one channel; the run and its
        // download channel are the next two.
        channels.length = 0;
        await app.sshRun();
        await flushMicrotasks();
        const runChannel = channels[0];
        expect(runChannel).toBeTruthy();
        runChannel.onmessage({ kind: 'register-exchanged', data: {} });
        expect(app._sshSetupTokenSpent).toBe(true);
        runChannel.onmessage({ kind: 'failed', data: { error: 'remote install step failed' } });
        expect(byId('sshRunBtn').style.display).toBe('block');
        expect(byId('sshProbeHint').textContent).toBe(t('ssh_install_failed_retry'));

        // Retry mints a fresh single-use setup token before invoking run.
        const oldToken = app._setupToken;
        app.api = vi.fn(async (method, path) => {
            if (method === 'POST' && path === '/api/v1/devices/setup-token') {
                return { setup_token: 'TOK-2', setup_id: 'sid-2', expires_at: '' };
            }
            if (method === 'GET' && String(path).includes('/status')) {
                return { state: 'issued', device_id: '', device_name: '', expires_at: '' };
            }
            throw new Error('unexpected ' + method + ' ' + path);
        });
        await app.sshRun();
        await flushMicrotasks();
        expect(app.api).toHaveBeenCalledWith('POST', '/api/v1/devices/setup-token', {});
        expect(app._setupToken).toBe('TOK-2');
        expect(app._setupToken).not.toBe(oldToken);
        expect(app._sshSetupTokenSpent).toBe(false);
        expect(shellInvokes.filter(([c]) => c === 'ssh_install_probe').length).toBe(1);
    });

    it('a stale install rejection cannot repaint the reopened wizard (codex round-2)', async () => {
        await openSsh();
        const report = linuxReport();
        let rejectMeta = null;
        app._sshInvoke = (cmd) => {
            if (cmd === 'ssh_install_forget') return Promise.resolve(null);
            if (cmd === 'ssh_install_probe') return Promise.resolve(report);
            if (cmd === 'installer_metainfo_verify') {
                return new Promise((_, rej) => { rejectMeta = rej; });
            }
            throw new Error('not stubbed: ' + cmd);
        };
        await app.sshProbe();
        await flushMicrotasks();
        configureInstaller();
        const running = app.sshRun();
        await flushMicrotasks();
        expect(rejectMeta).toBeTypeOf('function');
        // The wizard closes and REOPENs while the old metainfo verify hangs;
        // the new open probes the same target successfully.
        await app.openAddClient();
        await flushMicrotasks();
        byId('sshHost').value = 'target.lan';
        byId('sshUser').value = 'op';
        await app.sshProbe();
        await flushMicrotasks();
        expect(byId('sshRunBtn').style.display).toBe('block');
        // The stale rejection lands — the reopened wizard keeps its state.
        rejectMeta(new Error('old wizard metainfo blew up'));
        await running;
        await flushMicrotasks();
        expect(byId('sshRunBtn').style.display).toBe('block');
        expect(byId('sshProbeHint').textContent).toBe(t('ssh_probe_ok_next'));
        expect(app._sshProbeReport).toBe(report);
    });

    it('a stale probe resolve stays fully silent in the reopened wizard (codex round-3)', async () => {
        await openSsh();
        const report = linuxReport();
        let resolveProbe = null;
        app._sshInvoke = (cmd) => {
            if (cmd === 'ssh_install_forget') return Promise.resolve(null);
            if (cmd === 'ssh_install_probe') {
                return new Promise((res) => { resolveProbe = () => res(report); });
            }
            throw new Error('not stubbed: ' + cmd);
        };
        const probing = app.sshProbe();
        await flushMicrotasks();
        expect(resolveProbe).toBeTypeOf('function');
        await app.closeAddClient();
        await app.openAddClient();
        await flushMicrotasks();
        resolveProbe();
        await probing;
        await flushMicrotasks();
        // Nothing from the old probe may resurrect in the reopened wizard.
        expect(byId('sshProbeResult').style.display).toBe('none');
        expect(byId('sshProbeHint').style.display).toBe('none');
        expect(byId('sshRunBtn').style.display).toBe('none');
        expect(app._sshProbeReport).toBeNull();
    });

    it('closing the wizard forgets the SSH session', async () => {
        await openWizard();
        const sid = app._sshSessionId;
        app.closeAddClient();
        const forgets = shellInvokes.filter(([c]) => c === 'ssh_install_forget');
        expect(forgets.length).toBe(1);
        expect(forgets[0][1].sessionId).toBe(sid);
        expect(app._sshSessionId).toBeNull();
    });
});

describe('Unified Add Device single-modal flow', () => {
    let app;
    beforeEach(() => {
        app = buildApp({
            _serverUrl: 'https://primary.example',
            _jwtToken: 'jwt-primary',
            _shellInfo: {
                workspace_first: true,
                desktop_shell: true,
                multi_profile: true,
                account_direct_devices: true,
                local_omtc_setup: true,
                profile: { id: 'default', name: 'Primary' },
            },
            _workspaceProfiles: [
                { id: 'acct-work', name: 'Work', host: 'work.example', web_base_url: 'https://work.example' },
                { id: 'dir-1', name: 'MyMac', direct_device: { address: '10.0.0.2:42042', fingerprint: 'SHA256:abc' } },
            ],
            _hostInvoke: vi.fn(async (cmd) => {
                if (cmd === 'local_omtc_installed') return true;
                return { ok: true };
            }),
            _openProfileSetup: vi.fn(async () => {}),
            _loadWorkspaceProfiles: vi.fn(async () => {}),
            fetchDevices: vi.fn(async () => {}),
            fetchSessions: vi.fn(async () => {}),
            fetchAllDevices: vi.fn(async () => {}),
            showToast: vi.fn(),
            _workspaceServerRequest: vi.fn(async (profile, method, path) => {
                if (method === 'POST' && path === '/api/v1/devices/setup-token') {
                    return { setup_token: 'TOK-' + profile.id, setup_id: 'sid-' + profile.id, expires_at: '2026-12-10T00:00:00Z' };
                }
                if (method === 'GET' && path.includes('/status')) {
                    return { state: 'issued' };
                }
                return { ok: true };
            }),
            _serverApi: vi.fn(async () => ({ ok: true })),
        });
        app.api = vi.fn(async (method, path) => {
            if (method === 'POST' && path === '/api/v1/devices/setup-token') {
                return { setup_token: 'TOK-PRIMARY', setup_id: 'sid-primary', expires_at: '2026-12-10T00:00:00Z' };
            }
            if (method === 'GET' && path.includes('/status')) return { state: 'issued' };
            return { ok: true };
        });
    });

    afterEach(() => app.closeAddClient());

    it('opens directly in one modal with searchable account picker and New account trigger', async () => {
        await app.openAddClient();
        await flushMicrotasks();

        expect(body.querySelector('.device-add-choices')).toBeNull();
        expect(document.querySelector('.device-add-choices')).toBeNull();
        expect(byId('addClientModal').style.display).toBe('flex');
        expect(byId('setupTargetSection').hidden).toBe(false);
        expect(byId('setupDirectFlow').hidden).toBe(false);
        expect(byId('setupAccountFlow').hidden).toBe(true);
        expect(app.api).not.toHaveBeenCalledWith('POST', '/api/v1/devices/setup-token', expect.anything());
        await app._switchSetupTarget('account');
        expect(byId('setupAccountPickerLabel').textContent).toBe('Primary');
        expect(byId('setupLinuxCmd').textContent).toContain('TOK-PRIMARY');

        app._toggleSetupAccountPicker(byId('setupAccountPickerBtn'));
        const search = document.querySelector('.add-device-account-search');
        expect(search).toBeTruthy();
        search.value = 'work';
        search.dispatchEvent(new window.Event('input', { bubbles: true }));
        const rows = [...document.querySelectorAll('.add-device-account-item')];
        expect(rows).toHaveLength(1);
        expect(rows[0].textContent).toContain('Work');
        rows[0].click();
        await flushMicrotasks();

        expect(byId('setupAccountPickerLabel').textContent).toBe('Work');
        expect(byId('setupLinuxCmd').textContent).toContain('TOK-acct-work');

        app._toggleSetupAccountPicker(byId('setupAccountPickerBtn'));
        document.querySelector('.add-device-account-new').click();
        expect(app._openProfileSetup).toHaveBeenCalledWith('account');
    });

    it('requires confirmation between authorization, import and review, including keyboard input', async () => {
        await app.openAddClient();
        const visible = () => [...document.querySelectorAll('[data-guide-panel]:not([hidden])')]
            .map(panel => panel.dataset.guidePanel);
        expect(visible()).toEqual(['auth']);
        expect(document.querySelector('#setupTargetTabs [aria-selected=true]').dataset.setupTarget).toBe('direct');
        const actions = app._dataActDialog().click;
        actions['direct-guide-next']();
        actions['setup-direct-parse']();
        expect(visible()).toEqual(['import']);
        expect(byId('setupDirectSmartHint').hidden).toBe(false);
        const box = byId('setupDirectPasteBox');
        box.value = 'omt_direct:\n  addresses:\n    - 192.0.2.10:4222';
        box.dispatchEvent(new window.Event('input', { bubbles: true }));
        expect(visible()).toEqual(['import']);
        expect(byId('setupDirectSummary').textContent).toContain('192.0.2.10:4222');
        expect(byId('setupDirectManualFields').hidden).toBe(true);
        box.dispatchEvent(new window.KeyboardEvent('keydown', { key: 'Enter', ctrlKey: true, bubbles: true, cancelable: true }));
        expect(visible()).toEqual(['review']);
        expect(byId('setupDirectAddr').value).toBe('192.0.2.10:4222');
        expect(app._hostInvoke.mock.calls.some(([cmd]) => cmd === 'local_direct_device_add')).toBe(false);
        expect(byId('setupDirectTailscaleDetails').classList.contains('setup-mirror-advanced')).toBe(false);
        expect(byId('setupDirectManualFields').hidden).toBe(true);
        expect(byId('directDeferredHint').hidden).toBe(true);
        actions['direct-guide-manual']();
        expect(byId('setupDirectManualFields').hidden).toBe(false);
        byId('setupDirectAddr').value = '192.0.2.20:4222';
        actions['direct-guide-back']();
        actions['setup-direct-parse']();
        expect(byId('setupDirectAddr').value).toBe('192.0.2.20:4222');
        actions['direct-guide-back']();
        actions['direct-guide-back']();
        expect(visible()).toEqual(['auth']);
        actions['direct-guide-next']();
        actions['direct-guide-manual']();
        expect(visible()).toEqual(['review']);
        app.closeAddClient();
        await app.openAddClient();
        expect(visible()).toEqual(['auth']);
        expect(box.value).toBe('');
    });

    it('offers retry instead of a disabled Added button when the public key is unavailable', async () => {
        app._nativeIdentityBridge = true;
        app._getIdentityPublicKeySSH = vi.fn().mockRejectedValueOnce(new Error('Unlock cancelled'))
            .mockResolvedValueOnce(null).mockResolvedValueOnce('ssh-ed25519 TESTKEY');
        await app.openAddClient();
        const next = document.querySelector('[data-act="direct-guide-next"]');
        const retry = document.querySelector('[data-act="direct-guide-retry"]');
        const actions = app._dataActDialog().click;
        expect(byId('setupDirectAuthPubkeyStatus').textContent).toContain('Unlock cancelled');
        expect(next.hidden).toBe(true);
        expect(retry.hidden).toBe(false);
        await actions['direct-guide-retry']();
        expect(byId('setupDirectAuthPubkeyStatus').textContent).toContain('Skip');
        expect(next.disabled).toBe(true);
        await actions['direct-guide-retry']();
        expect(byId('setupDirectAuthPubkey').textContent).toBe('ssh-ed25519 TESTKEY');
        expect(byId('setupDirectCopyPubkeyBtn').hidden).toBe(false);
        expect(retry.hidden).toBe(true);
        expect(next.hidden).toBe(false);
        expect(next.disabled).toBe(false);
        actions['direct-guide-next']();
        expect(app._directGuideStep).toBe('import');
    });

    it('defers authorization and clears stale results before manual entry', async () => {
        await app.openAddClient();
        const actions = app._dataActDialog().click;
        actions['direct-guide-later']();
        const box = byId('setupDirectPasteBox');
        const input = text => {
            box.value = text;
            box.dispatchEvent(new window.Event('input', { bubbles: true }));
        };
        input('omt_direct:\n  addresses:\n    - 192.0.2.1:4222\n    - 192.0.2.2:4222\n  identity_sha256: SHA256:' + 'a'.repeat(43));
        expect(byId('setupDirectSummary').textContent).toContain('SHA256:');
        actions['setup-direct-parse']();
        expect(byId('directDeferredHint').hidden).toBe(false);
        document.querySelectorAll('[data-direct-addr-choice]')[1].click();
        expect(byId('setupDirectSummary').textContent).toContain('192.0.2.2:4222');
        actions['direct-guide-back']();
        input('invalid output');
        expect(byId('setupDirectSummary').hidden).toBe(true);
        actions['setup-direct-parse']();
        expect(app._directGuideStep).toBe('import');
        actions['direct-guide-manual']();
        expect(byId('setupDirectManualFields').hidden).toBe(false);
        expect(byId('setupDirectAddr').value).toBe('');
        expect(byId('setupDirectFp').value).toBe('');
    });

    it('supports Direct installed form with auth pubkey and Direct install commands with optional STUN', async () => {
        await app.openAddClient();
        await flushMicrotasks();

        await app._switchSetupTarget('direct');
        await flushMicrotasks();
        expect(byId('setupDirectFlow').hidden).toBe(false);
        expect(byId('setupDirectAuthPubkey').textContent).toContain('ssh-ed25519 TESTKEY');

        // Direct -> Not installed yet generates OMT_DIRECT=1 without registration tokens and supports optional STUN.
        app._switchDirectSetupMode('install');
        byId('setupDirectListen').value = '0.0.0.0:42099';
        byId('setupDirectStunDomain').value = 'stun.omts.example';
        app._renderDirectInstallCommands();

        const linuxCmd = byId('setupDirectLinuxCmd').textContent;
        expect(linuxCmd).toContain('OMT_DIRECT=1');
        expect(linuxCmd).not.toContain('OMT_SETUP_TOKEN');
        expect(linuxCmd).not.toContain('OMT_SERVER_URL');
        expect(linuxCmd).toContain("OMT_DIRECT_LISTEN='0.0.0.0:42099'");
        expect(linuxCmd).toContain("OMTC_STUN_DOMAIN='stun.omts.example'");
        expect(linuxCmd).toContain('OMT_AUTHORIZED_PUBKEY=');

        const winCmd = byId('setupDirectWindowsCmd').textContent;
        expect(winCmd).toContain("$env:OMT_DIRECT='1'");
        expect(winCmd).not.toContain('OMT_SETUP_TOKEN');
        expect(winCmd).toContain("$env:OMTC_STUN_DOMAIN='stun.omts.example'");

        // Direct -> Already installed has no manual Name or Save-to field; name syncs from omtc on connect.
        app._switchDirectSetupMode('installed');
        expect(body.querySelector('#setupDirectName, #setupDirectSaveRow')).toBeNull();
        expect(byId('setupDirectName')).toBeNull();
        expect(byId('setupDirectSaveRow')).toBeNull();
        byId('setupDirectAddr').value = '192.168.1.50:42042';
        byId('setupDirectFp').value = 'SHA256:1234567890abcdef';
        await app._submitDirectDeviceForm(byId('setupDirectSubmitBtn'));

        expect(app._hostInvoke).toHaveBeenCalledWith('local_direct_device_add', {
            name: '192.168.1.50',
            endpoint: { address: '192.168.1.50:42042', fingerprint: 'SHA256:1234567890abcdef' },
        });
        expect(byId('addClientModal').style.display).toBe('none');

        // Leaving fingerprint blank submits with fingerprint: '' so first connect runs TOFU confirmation.
        await app.openAddClient({ target: 'direct', directMode: 'installed' });
        await flushMicrotasks();
        app._hostInvoke.mockClear();
        byId('setupDirectAddr').value = '192.168.1.51:42042';
        byId('setupDirectFp').value = '';
        await app._submitDirectDeviceForm(byId('setupDirectSubmitBtn'));
        expect(app._hostInvoke).toHaveBeenCalledWith('local_direct_device_add', {
            name: '192.168.1.51',
            endpoint: { address: '192.168.1.51:42042', fingerprint: '' },
        });
        expect(byId('addClientModal').style.display).toBe('none');
    });

    it('supports context-aware openAddClient, smart direct paste, address normalization, and install-to-connect handoff', async () => {
        await app.openAddClient({ target: 'account', accountName: 'Work' });
        await flushMicrotasks();
        expect(byId('setupAccountPickerLabel').textContent).toBe('Work');

        await app.openAddClient({ target: 'direct', directMode: 'install' });
        await flushMicrotasks();
        expect(byId('setupDirectFlow').hidden).toBe(false);
        expect(byId('setupDirectInstallPane').hidden).toBe(false);

        byId('setupDirectListen').value = '0.0.0.0:42088';
        app._renderDirectInstallCommands(true);
        expect(byId('setupDirectAdvBadge').hidden).toBe(false);
        app._goDirectConnectFromInstall();
        expect(byId('setupDirectInstalledPane').hidden).toBe(false);
        expect(byId('setupDirectAddr').placeholder).toContain('42088');
        expect(app._directGuideStep).toBe('import');

        const parsed = app._parseDirectSmartInput('Listening on 10.0.0.8:42055 (fingerprint SHA256:AbCdEfGhIjKlMnOpQrStUvWxYz)');
        expect(parsed).toEqual({ addr: '10.0.0.8:42055', fp: 'SHA256:AbCdEfGhIjKlMnOpQrStUvWxYz' });

        // YAML paste with multiple addresses populates name, fingerprint, and renders clickable address chips.
        const yaml = [
            'omt_direct:',
            '  name: demo-desktop',
            '  addresses:',
            '    - 192.168.1.20:4222',
            '    - 10.0.0.27:4222',
            '  tofu_fingerprint: 0011223344556677',
            '  identity_sha256: SHA256:AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8',
        ].join('\n');
        const yamlParsed = app._parseDirectConfigPaste(yaml);
        expect(yamlParsed.name).toBe('demo-desktop');
        expect(yamlParsed.addrs).toEqual(['192.168.1.20:4222', '10.0.0.27:4222']);
        expect(yamlParsed.fp).toBe('SHA256:AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8');
        app._applyDirectConfigPaste(yamlParsed);
        expect(app._directParsedName).toBe('demo-desktop');
        expect(byId('setupDirectAddr').value).toBe('192.168.1.20:4222');
        expect(byId('setupDirectAddrChoices').hidden).toBe(false);
        const chips = [...document.querySelectorAll('#setupDirectAddrChoices [data-direct-addr-choice]')];
        expect(chips.map(c => c.textContent)).toEqual(['192.168.1.20:4222', '10.0.0.27:4222']);
        chips[1].click();
        expect(byId('setupDirectAddr').value).toBe('10.0.0.27:4222');

        // Bare IP without port defaults to 4222 and uses local_direct_device_probe when available.
        expect(app._normalizeDirectAddress('10.0.0.27')).toEqual({
            addr: '10.0.0.27:4222',
            defaultedPort: true,
            bareHost: '10.0.0.27',
        });
        expect(app._normalizeDirectAddress('https://10.0.0.9/')).toEqual({ addr: '10.0.0.9:4222', defaultedPort: true, bareHost: '10.0.0.9' });
        expect(app._normalizeDirectAddress('240e:38b::1')).toEqual({ addr: '[240e:38b::1]:4222', defaultedPort: true, bareHost: '240e:38b::1' });
        expect(app._normalizeDirectAddress('[240e:38b::1]')).toEqual({ addr: '[240e:38b::1]:4222', defaultedPort: true, bareHost: '240e:38b::1' });
        expect(app._normalizeDirectAddress('[240e:38b::1]:4223')).toEqual({ addr: '[240e:38b::1]:4223', defaultedPort: false, bareHost: '' });
        const v6Yaml = app._parseDirectConfigPaste('omt_direct:\n  addresses:\n    - 192.168.1.20:4222\n    - "[240e:38b::1]:4222"\n    - 127.0.0.1:4222\n');
        expect(v6Yaml.addrs).toEqual(['192.168.1.20:4222', '[240e:38b::1]:4222', '127.0.0.1:4222']);
    });

    it('blocks Direct install command rendering without OMT_AUTHORIZED_PUBKEY and recovers on retry', async () => {
        app._nativeIdentityBridge = true;
        let shouldFail = true;
        app._getIdentityPublicKeySSH = vi.fn(async () => {
            if (shouldFail) throw new Error('window main is not bound to an active profile');
            return 'ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIRecoveredKey user@mac';
        });

        await app.openAddClient({ target: 'direct', directMode: 'install' });
        await flushMicrotasks();

        // Must never render a broken OMT_DIRECT=1 command missing OMT_AUTHORIZED_PUBKEY.
        expect(byId('setupDirectPaneUnix').style.display).toBe('none');
        expect(byId('setupDirectPaneWindows').style.display).toBe('none');
        expect(byId('setupDirectLinuxCmd').textContent).toBe('');
        expect(byId('setupDirectWindowsCmd').textContent).toBe('');
        expect(byId('setupDirectInstallPubkeyNotice').hidden).toBe(false);
        expect(byId('setupDirectInstallPubkeyRetry').hidden).toBe(false);
        expect(byId('setupDirectInstallPubkeyStatus').textContent).toContain('update the desktop app');
        expect(byId('setupDirectInstallPubkeyStatus').textContent).not.toContain('window main is not bound');
        expect(byId('setupDirectAuthPubkeyStatus').textContent).toContain('update the desktop app');
        expect(app._formatDirectPubkeyError(Object.assign(new Error('cancelled'), { name: 'IdentityUnlockError', code: 'cancelled' })))
            .toContain('Identity key unlock was cancelled');
        expect(app._formatDirectPubkeyError(new Error('key_file_invalid: unsupported key')))
            .toContain('unsupported key');

        // Switching OS while pubkey is missing keeps both command panes hidden.
        app._switchDirectSetupOs('windows');
        expect(byId('setupDirectPaneWindows').style.display).toBe('none');
        app._switchDirectSetupOs('unix');

        // Retrying after key becomes available renders a valid command containing OMT_AUTHORIZED_PUBKEY.
        shouldFail = false;
        await app._loadDirectPublicKey();
        await flushMicrotasks();
        expect(byId('setupDirectInstallPubkeyNotice').hidden).toBe(true);
        expect(byId('setupDirectPaneUnix').style.display).toBe('block');
        expect(byId('setupDirectLinuxCmd').textContent).toContain('OMT_AUTHORIZED_PUBKEY=');
        expect(byId('setupDirectLinuxCmd').textContent).toContain('OMT_TAILSCALE_MODE=official');
        expect(byId('setupDirectLinuxCmd').textContent).toContain('AAAAC3NzaC1lZDI1NTE5AAAAIRecoveredKey');
        expect(byId('setupDirectWindowsCmd').textContent).toContain("$env:OMT_AUTHORIZED_PUBKEY='ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIRecoveredKey user@mac'");

        // Switching across the 3 cross-network options updates the generated commands & DERP input visibility.
        expect(byId('setupDirectCustomDerpRow').hidden).toBe(true);
        app._switchDirectNetMode('custom');
        expect(byId('setupDirectCustomDerpRow').hidden).toBe(false);
        byId('setupDirectInstallDerp').value = 'https://derp.example.com';
        app._renderDirectInstallCommands(true);
        expect(byId('setupDirectLinuxCmd').textContent).toContain('OMT_TAILSCALE_MODE=custom');
        expect(byId('setupDirectLinuxCmd').textContent).toContain("OMT_DERP_URL='https://derp.example.com'");
        expect(byId('setupDirectWindowsCmd').textContent).toContain("$env:OMT_TAILSCALE_MODE='custom'");
        expect(byId('setupDirectWindowsCmd').textContent).toContain("$env:OMT_DERP_URL='https://derp.example.com'");

        app._switchDirectNetMode('trial');
        expect(byId('setupDirectCustomDerpRow').hidden).toBe(true);
        expect(byId('setupDirectLinuxCmd').textContent).toContain('OMT_TAILSCALE_MODE=trial');
        expect(byId('setupDirectLinuxCmd').textContent).not.toContain('OMT_DERP_URL=');
    });
});
