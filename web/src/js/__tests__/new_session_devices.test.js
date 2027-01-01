import { execFileSync } from 'node:child_process';
import { describe, it, expect, beforeEach, onTestFinished } from 'vitest';
import { readSource } from './helpers/source.js';
import { sessionHttp } from './helpers/session_http.js';
import { replyJson } from './helpers/local_http.js';

const styles = readSource('styles.css');
let app, window, document, connections, requests, routes;

const omtcRows = [
    {
        device_id: 'dev-a',
        client_key: 'key-a',
        device_name: 'Alpha',
        client_os: 'linux',
        client_version: '3.1.0',
        registered_ip: '10.0.0.8',
        remote_addr: '198.51.100.8:443',
        created_at: '2026-04-01T00:00:00Z',
        last_seen_at: '2026-04-28T10:00:00Z',
    },
    {
        device_id: 'dev-b',
        client_key: 'key-b',
        device_name: 'Beta',
        client_os: 'darwin',
        client_version: '3.2.1',
        registered_ip: '10.0.0.9',
        remote_addr: '203.0.113.9:443',
        created_at: '2026-04-02T00:00:00Z',
        last_seen_at: '2026-04-29T10:00:00Z',
    },
];

async function openWithOmtcRows(rows = omtcRows) {
    connections.splice(0, connections.length, ...rows);
    await app.openNewSessionDialog();
}

function connectionNames() {
    return [...document.querySelectorAll('#newConnectionList .conn-item')]
        .map(el => el.querySelector('.conn-name')?.textContent || el.textContent.trim());
}

describe('New Session device picker', () => {
    beforeEach(async () => {
        connections = [...omtcRows];
        ({ app, window, document, requests, routes } = await sessionHttp(connections));
    });
    it.each(['', 'proxy'])('prefills a new Codex handoff for provider "%s" without submitting it', async providerId => {
        app._deviceLlmProviders = new Map([['dev-a', [{ id: 'proxy', agents: ['codex'] }]]]);
        app.getEffectiveDeviceAcpAgentDefaults = () => ({ provider_id: providerId ? '' : 'proxy' });
        await app.openNewSessionDialog('dev-a', {
            agentId: 'codex', handoff: { providerId, cwd: '/repo', prompt: 'review this' },
        });
        expect(document.getElementById('newSessionModal').style.display).toBe('flex');
        expect(document.getElementById('newAcpAgentSelect').value).toBe('codex');
        expect(document.getElementById('newAcpProvider').value).toBe(providerId);
        expect(document.getElementById('newAcpCwd').value).toBe('/repo');
        expect(document.getElementById('newAcpInitialPrompt').value).toBe('review this');
        expect(app._nsAcpResume?.selected).toBeFalsy();
        expect(requests.some(r => r.method === 'POST' && r.url?.includes('sessions'))).toBe(false);
    });

    it('shares concurrent directory reads only within the same login and retries after failure', async () => {
        let calls = 0;
        app._serverApi = async () => ++calls;
        const first = app._readDeviceDirectory();
        const same = app._readDeviceDirectory();
        app._jwtToken = 'another-login';
        expect(await Promise.all([first, same, app._readDeviceDirectory()])).toEqual([1, 1, 2]);
        expect(await app._readDeviceDirectory()).toBe(3);
        app._workspaceServerRequest = async profile => {
            if (profile.id === 'b') throw new Error('offline');
            return ++calls;
        };
        const profile = { id: 'a' };
        const other = { id: 'b' };
        const read = app._readDeviceDirectory(profile);
        const again = app._readDeviceDirectory(profile);
        await expect(app._readDeviceDirectory(other)).rejects.toThrow('offline');
        expect(await Promise.all([read, again])).toEqual([4, 4]);
        app._workspaceServerRequest = async () => ++calls;
        expect(await app._readDeviceDirectory(other)).toBe(5);
    });

    it('reattaches a cached view without waiting for a slow device and ignores stale results', async () => {
        const target = { deviceId: 'd' };
        const live = { id: 'd~a', device_id: 'd', session_kind: 'acp' };
        app.sessions = [{ ...live, _cachedAt: 123 }];
        app.terminals = { 'd~a': { snapshotPreview: true } };
        app._isDeviceTrustedInKnownHosts = () => true;
        app._deviceSessionApi = async () => [live];
        let calls = 0;
        app._resumeSnapshotViews = () => { calls++; };
        app._sessionsRequestSeq = 1;
        const first = app._listDeviceSessions(target, '/api/v1/terminal/sessions');
        app._sessionsRequestSeq++;
        await first;
        expect(calls).toBe(0);
        expect(app.sessions[0]._cachedAt).toBe(123);
        await app._listDeviceSessions(target, '/api/v1/terminal/sessions');
        expect(calls).toBe(1);
        expect(app.sessions[0]).toEqual(live);
    });

    it('publishes fast device sessions incrementally without waiting for a slow sibling device', async () => {
        const fastTarget = { deviceId: 'fast' };
        const slowTarget = { deviceId: 'slow' };
        const fastLive = { id: 'fast~s1', device_id: 'fast', name: 'Fast Live', session_kind: 'acp', status: 'running' };
        const fastNew = { id: 'fast~s2', device_id: 'fast', name: 'Fast New', session_kind: 'acp', status: 'running' };
        const slowCached = { id: 'slow~s1', device_id: 'slow', name: 'Slow Cached', session_kind: 'acp', status: 'running', _cachedAt: 100 };
        app.devices = [
            { id: 'fast', name: 'workstation', connected: false, _cachedAt: 100 },
            { id: 'slow', name: 'phone-a', connected: false, _cachedAt: 100 },
        ];
        app.sessions = [
            { ...fastLive, _cachedAt: 100 },
            slowCached,
        ];
        app._isDeviceTrustedInKnownHosts = () => true;
        let renderCalls = 0;
        app.renderSessionList = () => { renderCalls++; };
        app._sessionsRequestSeq = 5;
        let resolveSlow;
        app._deviceSessionApi = (t) => (t.deviceId === 'fast'
            ? Promise.resolve([fastLive, fastNew])
            : new Promise((resolve) => { resolveSlow = resolve; }));

        const fastPromise = app._listDeviceSessions(fastTarget, '/api/v1/terminal/sessions');
        const slowPromise = app._listDeviceSessions(slowTarget, '/api/v1/terminal/sessions');
        await fastPromise;

        // Fast device sessions are already live and rendered while slow device is still pending.
        expect(app.sessions.filter(s => s.device_id === 'fast')).toEqual([fastLive, fastNew]);
        expect(app.sessions.find(s => s.id === 'slow~s1')?._cachedAt).toBe(100);
        expect(app.devices.find(d => d.id === 'fast')?._cachedAt).toBeUndefined();
        expect(app.devices.find(d => d.id === 'fast')?.connected).toBe(true);
        expect(renderCalls).toBe(1);

        resolveSlow([{ ...slowCached, _cachedAt: undefined }]);
        await slowPromise;
    });

    it('rechecks a restored terminal during polling backoff and attaches only after a live reply', async () => {
        const live = { id: 'd~bash', device_id: 'd', status: 'running' };
        app.sessions = [{ ...live, _cachedAt: 123, session_kind: 'terminal' }];
        const el = document.createElement('div');
        el.innerHTML = '<div class="catalog-notice"></div>';
        app.terminals = { [live.id]: { snapshotPreview: true, el } };
        app.currentSessionId = live.id;
        app.devices = [{ id: 'd', connected: true }];
        app._deviceCatalogBackoff = new Map([['d', { nextAt: Date.now() + 60000 }]]);
        app._deviceViewerTarget = () => ({deviceId: 'd'});
        app._isDeviceTrustedInKnownHosts = () => true;
        const attached = [];
        app._openSessionWS = sid => attached.push(sid);
        app._deviceSessionApi = async () => [live];
        app._refreshPreviewDevice('d');
        await Promise.resolve();
        expect(attached).toEqual([live.id]);
        expect(el.querySelector('.catalog-notice')).toBeNull();
        app._resumeSnapshotViews();
        expect(attached).toHaveLength(1);
    });

    it('opens Agent first and keeps the same title when switching kinds', async () => {
        await openWithOmtcRows();
        const tabs = [...document.querySelectorAll('#newSessionModal .ns-kind-tab')];
        expect(tabs.map(el => el.dataset.sessionKind)).toEqual(['acp', 'terminal']);
        expect(document.getElementById('newSessionKind').value).toBe('acp');
        expect(tabs[0].getAttribute('aria-selected')).toBe('true');
        tabs[1].click();
        expect(document.getElementById('newSessionKind').value).toBe('terminal');
        expect(document.getElementById('newSessionRegularHeading').dataset.i18n).toBe('new_session');
        await openWithOmtcRows();
        expect(document.getElementById('newSessionKind').value).toBe('acp');
    });

    it.each(['acp', 'terminal'])('offers authorization before creating a %s session', async sessionKind => {
        const id = 'p~dev';
        const profile = { id: 'p', name: 'Work', direct_device: {} };
        app._workspaceProfiles = [profile];
        app._workspaceDevices = async () => [{ id, wire_id: 'dev', profile_id: 'p', status: 'active',
            name: 'Work', direct_profile: true, connected: false }];
        app._deviceViewerTarget = () => ({ deviceId: id, name: 'Work', profileId: 'p' });
        if (sessionKind === 'acp') app._catalogNeedsAuthorization = new Set([id]);
        else app._untrustedCatalogDeviceIds = new Set([id]);
        let attempts = 0;
        app._exchangeDeviceCatalog = async () => {
            attempts++;
            throw Object.assign(new Error('not authorized'), { e2eRejectDetails: {
                kind: 'authorized_keys_missing', title: 'Authorize', body: 'Trust this key', pubkey: 'ssh-ed25519 test',
            } });
        };
        app.fetchClients = async () => { app.clients = await app._workspaceList(profile, '/api/v1/terminal/clients'); };
        await app.openNewSessionDialog('', { sessionKind });
        expect(connectionNames()[0]).toContain(app.t(sessionKind === 'acp'
            ? 'device_state_needs_authorization' : 'device_state_untrusted'));
        expect(attempts).toBe(0);
        await app.createSession();
        expect(attempts).toBe(1);
        expect(document.querySelector('[data-e2e-authorize-pubkey-modal]')?.textContent).toContain('ssh-ed25519 test');
        expect(requests.some(r => r.method === 'POST')).toBe(false);
    });

    it('uses saved device groups and their order across accounts, including search', async () => {
        app._deviceUi = app._normalizeDeviceUi({
            deviceGroups: { 'dev-a': 'Shared', 'dev-b': 'Shared', 'dev-c': 'Work' },
            groupOrder: ['Work', 'Shared'],
        });
        await openWithOmtcRows([
            { ...omtcRows[0], profile_id: 'one', profile_name: 'First' },
            { ...omtcRows[1], profile_id: 'two', profile_name: 'Second' },
            { ...omtcRows[0], device_id: 'dev-c', device_name: 'Gamma', profile_id: 'one' },
        ]);
        const labels = () => [...document.querySelectorAll('#newConnectionList [role="group"]')]
            .map(group => group.getAttribute('aria-label'));
        expect(labels()).toEqual(['Work', 'Shared']);
        expect(connectionNames()).toEqual(['Gamma', 'Alpha', 'Beta']);
        document.getElementById('newDeviceSearch').value = 'shared';
        app.renderNewSessionConnections();
        expect(labels()).toEqual(['Shared']);
        expect(connectionNames()).toEqual(['Alpha', 'Beta']);
    });

    it.each([['acp', 'newAcpCwd'], ['terminal', 'newCwd']])('completes %s directory history without submitting', async (kind, id) => {
        app._rememberDeviceRecentCwd('dev-a', '/projects/alpha');
        app._rememberDeviceRecentCwd('dev-a', '/other');
        app._rememberDeviceRecentCwd('dev-b', '/projects/private');
        await app.openNewSessionDialog('dev-a', { sessionKind: kind });
        const input = document.getElementById(id);
        const menu = document.getElementById(input.getAttribute('aria-controls'));
        input.click();
        expect(menu.hidden).toBe(false);
        expect([...menu.children].map(el => el.textContent)).toEqual(['/other', '/projects/alpha']);
        input.focus();
        input.value = '/proj';
        input.dispatchEvent(new window.InputEvent('input', { bubbles: true, inputType: 'insertText' }));
        expect(menu.textContent).toBe('/projects/alpha');
        expect(input.value).toBe('/projects/alpha');
        expect(input.selectionStart).toBe(5);
        expect(input.selectionEnd).toBe(input.value.length);
        input.dispatchEvent(new window.KeyboardEvent('keydown', { key: 'Tab', bubbles: true, cancelable: true }));
        expect(input.value).toBe('/projects/alpha');
        expect(menu.hidden).toBe(true);
        expect(requests.some(r => r.method === 'POST')).toBe(false);
    });

    it('suggests only matching directories and discards a listing after changing devices', async () => {
        await openWithOmtcRows();
        const input = document.getElementById('newAcpCwd');
        const menu = document.getElementById('newAcpRecentCwds');
        app._deviceViewerTarget = () => ({ deviceId: 'dev-a' });
        const type = value => {
            input.value = value;
            input.dispatchEvent(new window.Event('input', { bubbles: true }));
        };
        app._listDeviceDirectory = async () => ({ entries: [
            { name: 'alpha', is_dir: true }, { name: 'alpine.txt', is_dir: false }, { name: 'beta', is_dir: true },
        ] });
        type('/home/al');
        await expect.poll(() => menu.textContent).toBe('/home/alpha');
        let finish;
        app._listDeviceDirectory = () => new Promise(resolve => { finish = resolve; });
        type('/home/b');
        await expect.poll(() => !!finish).toBe(true);
        app._deviceViewerTarget = () => null;
        document.querySelector('#newConnectionList [data-val^="dev-b:"]').click();
        finish({ entries: [{ name: 'beta', is_dir: true }] });
        await Promise.resolve();
        expect(menu.hidden).toBe(true);
    });

    it('uses a user-local Node bootstrap for built-in npm installs and keeps custom commands intact', () => {
        const cmd = app._acpAgentInstallCommand('pi', 'linux', '', { useNpmMirror: true });
        const wrapped = app._wrapInstallCommandWithSentinel(cmd, 'bash', 'linux');
        if (process.platform !== 'win32') {
            const script = wrapped.split("'")[1];
            execFileSync('sh', ['-n', '-c', script]);
            const run = (npm) => execFileSync('sh', ['-ec', npm + '; ' + script, 'omt',
                'sh', '-c', 'printf %s "$npm_config_prefix"'], { env: { HOME: '/home/test', PATH: '/usr/bin:/bin' } }).toString();
            expect(run('npm() { echo /missing/npm; }')).toBe('/home/test/.npm-global');
        }
        expect(wrapped).toContain('npm_config_prefix=');
        expect(wrapped).toContain('Node.js SHA-256 mismatch');
        expect(wrapped).toContain('https://npmmirror.com/mirrors/node');
        expect(wrapped).toContain(cmd);
        expect(wrapped).toContain('OMT_AGENT_INSTALL_EXIT');
        expect(app._wrapInstallCommandWithSentinel(cmd, 'zsh', 'darwin')).toContain('Darwin-arm64');
        expect(app._wrapInstallCommandWithSentinel(cmd, 'pwsh', 'windows')).not.toContain('sh -ec');
        expect(app._userNpmInstallCommand('npm install -g custom')).toBe('npm install -g custom');
    });

    it('defaults to recent-use ordering from browser localStorage', async () => {
        window.localStorage.setItem('omt_recent_terminal_devices', JSON.stringify({
            'dev-a:key-a': 100,
            'dev-b:key-b': 200,
        }));

        await openWithOmtcRows();

        expect(connectionNames()).toEqual(['Beta', 'Alpha']);
        expect(document.getElementById('newDeviceId').value).toBe('dev-b:key-b');
    });

    it('ignores a slow device response after a dialog is reopened', async () => {
        const clients = 'GET /api/v1/terminal/clients';
        routes.set(clients, [() => {}, response => replyJson(response, [omtcRows[1]])]);
        const first = app.openNewSessionDialog('dev-a');
        await expect.poll(() => requests.filter(({ path }) => path.endsWith('/clients')).length, { timeout: 2000 }).toBe(1);
        await app.openNewSessionDialog('dev-b');
        const stale = requests.find(({ path }) => path.endsWith('/clients')).response;
        replyJson(stale, [omtcRows[0]]);
        await first;
        app.renderNewSessionConnections();
        expect(connectionNames()).toEqual(['Beta']);
        expect(document.getElementById('newDeviceId').value).toBe('dev-b:key-b');
    });

    it('stays on the device picker when an explicitly requested device went offline', async () => {
        app.isMobile = true;
        await app.openNewSessionDialog('gone');
        expect(document.getElementById('newDeviceId').value).toBe('');
        expect(document.querySelector('[data-new-session-next]').disabled).toBe(true);
        expect(document.getElementById('newSessionModal').dataset.mobileStep).toBe('device');
    });

    it.each(['input', 'change'])('keeps a group chosen by %s across device changes until reopening', async eventType => {
        const third = { ...omtcRows[1], device_id: 'dev-c', client_key: 'key-c', device_name: 'Gamma' };
        connections.push(third);
        await app.openNewSessionDialog('dev-a');
        const group = document.getElementById('newGroupName');
        const select = id => document.querySelector(`#newConnectionList [data-val^="${id}:"]`).click();
        const edit = value => {
            group.value = value;
            group.dispatchEvent(new window.Event(eventType, { bubbles: true }));
        };

        expect(group.value).toBe('Alpha');
        edit('Beta');
        select('dev-b');
        select('dev-c');
        expect(group.value).toBe('Beta');
        edit('');
        select('dev-a');
        expect(group.value).toBe('');
        app.closeNewSessionDialog();
        await app.openNewSessionDialog('dev-c');
        expect(group.value).toBe('Gamma');

        // Explicitly choosing the current default also makes it a manual value.
        edit('Gamma');
        select('dev-a');
        expect(group.value).toBe('Gamma');
    });

    it('supports name ascending and descending sort modes', async () => {
        await openWithOmtcRows();

        document.querySelector('[data-sort-mode="name_asc"]').click();
        expect(connectionNames()).toEqual(['Alpha', 'Beta']);

        document.querySelector('[data-sort-mode="name_desc"]').click();
        expect(connectionNames()).toEqual(['Beta', 'Alpha']);
    });

    it('searches name, ID, OS, version, registered IP, remote address, and dates', async () => {
        await openWithOmtcRows();

        for (const query of ['Alpha', 'dev-a', 'linux', '3.1.0', '10.0.0.8', '198.51.100.8', '2026-04-01', '2026-04-28']) {
            const search = document.getElementById('newDeviceSearch');
            search.value = query;
            search.dispatchEvent(new window.Event('input', { bubbles: true }));
            expect(connectionNames()).toEqual(['Alpha']);
        }
    });

    it('exposes full device details in title and aria-label', async () => {
        await openWithOmtcRows([omtcRows[0]]);

        const item = document.querySelector('#newConnectionList .conn-item');
        const title = item.getAttribute('title');
        expect(title).toContain('OS: linux');
        expect(title).toContain('Version: 3.1.0');
        expect(title).toContain('Registered:');
        expect(title).toContain('IP: 10.0.0.8');
        expect(title).toContain('Remote: 198.51.100.8:443');
        expect(item.getAttribute('aria-label')).toBe(title);
    });

    it('double-clicking a desktop row sends one create request', async () => {
        await openWithOmtcRows();
        document.querySelector('[data-session-kind="terminal"]').click();
        routes.set('POST /api/v1/terminal/sessions', [response => replyJson(response, { error: 'expired' }, 401)]);
        const item = document.querySelector('#newConnectionList .conn-item');
        for (let i = 0; i < 2; i++) {
            item.dispatchEvent(new window.MouseEvent('dblclick', { bubbles: true, cancelable: true }));
        }
        await expect.poll(() => document.getElementById('loginUsername'), { timeout: 2000 }).toBeTruthy();
        await app._fetchProviders();

        expect(requests.filter(({ method }) => method === 'POST')).toHaveLength(1);
        expect(item.getAttribute('data-act')).toBe('conn-item');
        expect(item.getAttribute('aria-selected')).toBe('true');
        expect(item.hasAttribute('ondblclick')).toBe(false);
    });

    it('expands a mobile row on double-click without submitting', async () => {
        app.isMobile = true;
        await openWithOmtcRows();
        const item = document.querySelector('#newConnectionList .conn-item');
        item.dispatchEvent(new window.MouseEvent('dblclick', { bubbles: true, cancelable: true }));
        expect(document.querySelector('[data-new-session-create]').disabled).toBe(false);
        expect(requests.filter(({ method }) => method === 'POST')).toHaveLength(0);
        expect(item.classList.contains('expanded')).toBe(true);
    });

    it('shows the name before the collapsed advanced fields', () => {
        const name = document.getElementById('newName');
        const advanced = document.querySelector('details#newSessionAdvanced');
        expect(advanced.open).toBe(false);
        expect(name.compareDocumentPosition(advanced) & window.Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    });

    it('keeps the device list vertical and truncates long names', () => {
        expect(styles).toMatch(/\.ns-conn-list\s*\{[^}]*flex-direction:\s*column/);
        expect(styles).toMatch(/\.conn-item \.conn-name\s*\{[^}]*text-overflow:\s*ellipsis[^}]*white-space:\s*nowrap/);
    });

    it('allows the desktop list to shrink and stacks it on portrait tablets', () => {
        expect(document.querySelector('#newSessionModal .modal-content.new-session-modal-content')).toBeTruthy();
        expect(styles).toMatch(/\.ns-connections\s*\{[^}]*flex:\s*0 1 280px[^}]*min-width:\s*170px[^}]*max-height:\s*390px/);
        expect(styles).toMatch(/#newSessionModal \.new-session-modal-content\s*\{[^}]*max-width:\s*780px/);
        const tablet = styles.slice(styles.indexOf('@media (max-width: 834px) and (orientation: portrait) and (pointer: coarse)'));
        expect(tablet).toMatch(/#newSessionModal \.ns-layout\s*\{[^}]*flex-direction:\s*column/);
        expect(tablet).toMatch(/#newSessionModal \.ns-connections\s*\{[^}]*border-right:\s*none/);
    });

    it('places mobile selected device chip and back button inside the New Session header row and prevents vertical mirror input stretching', () => {
        const header = document.querySelector('#newSessionModal .ns-modal-header');
        expect(header).toBeTruthy();
        const heading = header.querySelector('#newSessionRegularHeading');
        const stepBar = header.querySelector('.ns-mobile-step-bar');
        expect(heading).toBeTruthy();
        expect(stepBar).toBeTruthy();
        expect(document.querySelector('.new-session-parameters .ns-mobile-step-bar')).toBeNull();
        const chip = stepBar.querySelector('#newSessionSelectedDeviceChip');
        const backBtn = stepBar.querySelector('.ns-mobile-back-btn');
        expect(chip).toBeTruthy();
        expect(backBtn).toBeTruthy();
        expect(chip.compareDocumentPosition(backBtn) & window.Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
        expect(styles).toMatch(/\.acp-install-mirror-input\s*\{[^}]*flex:\s*0\s+0\s+auto;/s);
        expect(styles).toMatch(/\.acp-install-mirror-row\s*>\s*\.acp-install-mirror-input\s*\{[^}]*flex:\s*1\s+1\s+220px;/s);
    });

    it('shows a themed sort menu beside search with all three choices', () => {
        const controls = document.querySelector('.new-session-device-controls');
        expect(document.querySelector('#newSessionModal label[data-i18n="new_session_devices"]')).toBeNull();
        expect(controls.querySelector('input#newDeviceSearch')).toBeTruthy();
        const trigger = controls.querySelector('button#newDeviceSort');
        const menu = controls.querySelector('.new-session-sort-menu');
        expect(menu.hidden).toBe(true);
        trigger.click();
        expect(menu.hidden).toBe(false);
        expect([...menu.querySelectorAll('[role="option"]')].map(el => el.textContent.trim()))
            .toEqual(['Recent', 'A-Z↑', 'Z-A↓']);
        expect(styles).toMatch(/\.new-session-sort-menu\s*\{[^}]*background:[^;}]*var\(--omt-surface\)/);
        expect(styles).toMatch(/\.new-session-device-controls\s*\{[^}]*align-items:\s*center/);
        expect(styles).toMatch(/\.new-session-device-controls > \.sidebar-search\s*\{[^}]*flex:\s*1/);
    });

    it('applies all four safe-area insets outside orientation-specific rules', () => {
        const overlay = styles.match(/#newSessionModal\s*\{([^}]*)\}/)?.[1];
        for (const side of ['top', 'right', 'bottom', 'left']) {
            expect(overlay).toContain(`padding-${side}: var(--omt-safe-${side}`);
        }
        expect(styles).toMatch(/@media\s*\(max-width:\s*640px\)\s*\{[\s\S]*?#newSessionModal\s*\{[^}]*padding:\s*var\(--omt-safe-top,\s*0px\)\s+var\(--omt-safe-right,\s*0px\)\s+var\(--omt-safe-bottom,\s*0px\)\s+var\(--omt-safe-left,\s*0px\)/);
        expect(styles).toMatch(/@media\s*\(max-width:\s*640px\)\s*\{[\s\S]*?#newSessionModal \.new-session-modal-content\s*\{[^}]*max-height:\s*100%/);
    });

    it('renders one compact OS icon and name, with details only after a click', async () => {
        await openWithOmtcRows([omtcRows[0]]);

        const item = document.querySelector('#newConnectionList .conn-item');
        const linuxIcon = item.querySelector('.conn-os-icon-linux');
        expect(linuxIcon).toBeTruthy();
        // Glyph bodies live in body.html's sprite; the row only carries a
        // <use> reference (no per-row multi-KB path on the 5s rebuilds).
        const use = linuxIcon.querySelector('svg use');
        expect(use).toBeTruthy();
        expect(use.getAttribute('href')).toBe('#omt-os-icon-linux');
        expect(linuxIcon.getAttribute('role')).toBe('img');
        expect(item.querySelector('.conn-name').textContent).toBe('Alpha');
        expect(item.textContent).not.toContain('OS: linux');
        expect(item.querySelector('.conn-meta')).toBeNull();
        expect(item.classList.contains('expanded')).toBe(false);

        item.click();
        expect(item.classList.contains('expanded')).toBe(true);
        expect(item.textContent).toContain('OS: linux');
    });

    it('uses the new device directory and preserves edits when reselecting it', async () => {
        for (const row of omtcRows) app._updateDeviceSessionOverride(row.device_id, { cwd: '/home/' + row.device_id });
        await openWithOmtcRows(omtcRows);
        const cwd = document.getElementById('newCwd');
        const other = [...document.querySelectorAll('.conn-item')].find(el => !el.classList.contains('selected'));
        const id = other.dataset.val.split(':')[0];
        expect(cwd.value).not.toBe('/home/' + id);
        other.click();
        expect(cwd.value).toBe('/home/' + id);
        cwd.value = '/edited';
        other.click();
        expect(cwd.value).toBe('/edited');
    });

    it('keeps mobile rows compact until tapped, then expands full device details', async () => {
        app.isMobile = true;
        await openWithOmtcRows([omtcRows[0]]);

        const item = document.querySelector('#newConnectionList .conn-item');
        expect(item.textContent).toContain('Alpha');
        expect(item.textContent).not.toContain('Registered:');

        item.click();

        expect(item.classList.contains('expanded')).toBe(true);
        expect(item.textContent).toContain('Registered:');
        expect(item.textContent).toContain('IP: 10.0.0.8');
    });

    it.each([
        ['custom name', 'deploy shell', 'bash', 'deploy shell'],
        ['default shell', '', 'bash', 'bash'],
        ['customized command', '', 'htop --tree', undefined],
    ])('keeps the display name and local create intent for %s', async (_label, name, command, expected) => {
        await openWithOmtcRows([omtcRows[0]]);
        document.querySelector('[data-session-kind="terminal"]').click();
        expect(document.getElementById('newCmd').value).toBe('bash');
        document.getElementById('newName').value = name;
        document.getElementById('newCmd').value = command;
        routes.set('POST /api/v1/terminal/sessions', [() => {}]);
        const creating = app.createSession();
        const submits = () => requests.filter(({ method }) => method === 'POST');
        await expect.poll(() => submits().length, { timeout: 2000 }).toBe(1);
        const [{ path, body, response }] = submits();
        app.closeNewSessionDialog();
        replyJson(response, { id: 'sess-1', name: expected, status: 'starting' });
        await creating;

        expect(path).toBe('/api/v1/terminal/sessions');
        expect(body.name).toBe(expected);
        expect(body).not.toHaveProperty('cmd');
        expect(app._peekLocalCreate('sess-1')).toMatchObject({ name: expected ?? '', cmd: command });
        const recent = JSON.parse(window.localStorage.getItem('omt_recent_terminal_devices'));
        expect(recent['dev-a:key-a']).toEqual(expect.any(Number));
    });

    it('ignores duplicate create clicks while a real response is pending', async () => {
        await openWithOmtcRows([omtcRows[0]]);
        document.querySelector('[data-session-kind="terminal"]').click();
        routes.set('POST /api/v1/terminal/sessions', [() => {}]);
        const create = document.querySelector('[data-new-session-create]');
        expect(create).toBeTruthy();
        create.click();
        create.click();
        const posts = () => requests.filter(({ method }) => method === 'POST');
        await expect.poll(() => posts().length, { timeout: 2000 }).toBe(1);
        expect(create.disabled).toBe(true);
        replyJson(posts()[0].response, { error: 'expired' }, 401);
        await expect.poll(() => create.disabled, { timeout: 2000 }).toBe(false);
        await app._fetchProviders();
        expect(posts()).toHaveLength(1);
    });
});

it('quick-create posts the group shown in the sidebar while the move request is pending', async () => {
    const path = '/api/v1/terminal/sessions';
    const source = { id: 'session-1', device_id: 'dev-a', name: 'shell', status: 'running', group_name: 'A' };
    const { app, document, routes, requests } = await sessionHttp([omtcRows[0]], [source]);
    await app.fetchSessions();
    routes.set(`PATCH ${path}/${source.id}`, [() => {}]);
    routes.set(`POST ${path}`, [response => replyJson(response, { error: 'expired' }, 401)]);

    const move = app._moveSessionToGroup(source.id, 'B');
    await expect.poll(() => requests.find(row => row.method === 'PATCH')).toBeTruthy();
    const patch = requests.find(row => row.method === 'PATCH');
    try {
        expect(document.querySelector('.session-item[data-session-id="session-1"]')?.dataset.group).toBe('B');
        await app.createSessionOnDeviceOf(source.id);
        expect(requests.find(row => row.method === 'POST')?.body.group_name).toBe('B');
    } finally {
        replyJson(patch.response, { ...source, group_name: 'B' });
        await move;
        await app._fetchProviders();
    }
});

it('updates the provider dropdown after the chosen agent changes and a new catalog arrives', async () => {
    const { app, document, routes } = await sessionHttp();
    const deviceId = omtcRows[0].device_id;
    routes.set('GET /api/v1/devices', [response => replyJson(response, {
        devices: [{ id: deviceId, name: 'Alpha', relay_node_id: 0, connected: true }],
    })]);
    await app.openNewSessionDialog('', { sessionKind: 'terminal' });
    const target = app._deviceViewerTarget(deviceId);
    expect(target).toBeTruthy();
    const mux = app._getOrCreateDeviceMux(target);
    onTestFinished(() => mux.destroy());
    const providers = [
        { id: 'claude-only', agents: ['claude-code'] },
        { id: 'pi-only', agents: ['pi'], default_model: 'test-model[1m]' },
        { id: 'no-default', agents: ['pi'] },
        { id: 'codex-only', agents: ['codex'] },
    ];
    const applyCatalog = agents => app._applyDeviceCatalogPush(mux, {
        sessions: [], llm_providers: providers, acp_agents: agents.map(id => ({ id, available: true })),
    });
    applyCatalog(['claude', 'pi']);
    document.querySelector('[data-session-kind="acp"]').click();

    const provider = document.getElementById('newAcpProvider');
    const agent = document.getElementById('newAcpAgentSelect');
    provider._omtDdBtn.click();
    document.querySelector('.omt-dd-item[data-value="claude-only"]').click();
    expect(provider.value).toBe('claude-only');

    agent._omtDdBtn.click();
    document.querySelector('.omt-dd-item[data-value="pi"]').click();
    expect(provider.value).toBe('');
    expect([...provider.options].map(option => option.value)).toEqual(['', 'pi-only', 'no-default']);
    provider._omtDdBtn.click();
    const unavailable = document.querySelector('.omt-dd-item[data-value="no-default"]');
    expect(unavailable.getAttribute('aria-disabled')).toBe('true');
    expect(unavailable.textContent).toContain('default_model');
    document.querySelector('.omt-dd-item[data-value="pi-only"]').click();

    applyCatalog(['codex']);
    expect(agent.value).toBe('codex');
    expect(provider.value).toBe('');
    expect([...provider.options].map(option => option.value)).toEqual(['', 'codex-only']);
});

it('allows selecting uninstalled ACP agents and offers guided terminal installation', async () => {
    const { app, document, routes } = await sessionHttp([omtcRows[0]]);
    const deviceId = omtcRows[0].device_id;
    routes.set('GET /api/v1/devices', [response => replyJson(response, {
        devices: [{ id: deviceId, name: 'Alpha', relay_node_id: 0, connected: true }],
    })]);
    const connected = [];
    app.connectTerminal = (sid) => connected.push(sid);
    const queued = [];
    app._queueSessionBootstrapInput = (sid, cmd, devId) => queued.push({ sid, cmd, devId });

    await app.openNewSessionDialog('', { sessionKind: 'terminal' });
    const target = app._deviceViewerTarget(deviceId);
    expect(target).toBeTruthy();
    const mux = app._getOrCreateDeviceMux(target);
    onTestFinished(() => mux.destroy());

    app._applyDeviceCatalogPush(mux, {
        sessions: [],
        llm_providers: [],
        acp_agents: [
            { id: 'claude', name: 'Claude Code', available: true, source: 'native', install_hint: '' },
            { id: 'codex', name: 'Codex', available: false, source: 'adapter', install_hint: 'Install `codex` + `npm i -g @agentclientprotocol/codex-acp`' },
            { id: 'antigravity', name: 'Antigravity', available: false, source: 'native', install_hint: 'Install Antigravity CLI (`agy`)' },
        ],
    });
    document.querySelector('[data-session-kind="acp"]').click();

    const agent = document.getElementById('newAcpAgentSelect');
    const installBox = document.getElementById('newAcpInstallBox');
    const installCmd = document.getElementById('newAcpInstallCmd');
    const installText = document.getElementById('newAcpInstallText');

    // Initially defaults to available agent (claude) and hides install prompt
    expect(agent.value).toBe('claude');
    expect(installBox.hidden).toBe(true);

    // Uninstalled options are selectable (not disabled)
    const codexOpt = [...agent.options].find(o => o.value === 'codex');
    expect(codexOpt.disabled).toBe(false);
    agent._omtDdBtn.click();
    const codexItem = document.querySelector('.omt-dd-item[data-value="codex"]');
    expect(codexItem.getAttribute('aria-disabled')).toBeNull();
    expect(codexItem.classList.contains('is-unavailable')).toBe(true);
    codexItem.click();

    expect(agent.value).toBe('codex');
    expect(installBox.hidden).toBe(false);
    expect(installText.textContent).toContain('Codex');
    expect(installCmd.value).toBe('npm install -g --no-audit --no-fund --fetch-retries=5 --loglevel=info @openai/codex @agentclientprotocol/codex-acp');

    // Mirror picker is visible for npm agents with built-in chips + custom registry input
    const mirrorRow = document.getElementById('newAcpInstallMirrorRow');
    const registryInput = document.getElementById('newAcpInstallRegistryInput');
    const mirrorChips = document.querySelectorAll('#newAcpInstallMirrorCandidates .acp-install-mirror-chip');
    expect(mirrorRow.hidden).toBe(false);
    expect(mirrorChips.length).toBeGreaterThanOrEqual(4);
    const nsNpmmirrorChip = [...mirrorChips].find(b => b.dataset.mirrorUrl === 'https://registry.npmmirror.com');
    const officialChip = [...mirrorChips].find(b => b.dataset.mirrorUrl === 'https://registry.npmjs.org');
    nsNpmmirrorChip.click();
    expect(registryInput.value).toBe('https://registry.npmmirror.com');
    expect(installCmd.value).toContain('--registry=https://registry.npmmirror.com');
    // Typing a custom registry URL updates the command directly without editing the raw command
    registryInput.value = 'https://mirrors.cloud.tencent.com/npm';
    registryInput.dispatchEvent(new window.Event('input', { bubbles: true }));
    expect(installCmd.value).toContain('--registry=https://mirrors.cloud.tencent.com/npm');
    officialChip.click();
    expect(registryInput.value).toBe('https://registry.npmjs.org');
    expect(installCmd.value).not.toContain('--registry=');

    // Switching to Antigravity hides npm mirror toggle and shows progress-bar + retry curl installer
    agent._omtDdBtn.click();
    document.querySelector('.omt-dd-item[data-value="antigravity"]').click();
    expect(mirrorRow.hidden).toBe(true);
    expect(installCmd.value).toBe('curl -fL --progress-bar --retry 3 --retry-delay 2 --connect-timeout 15 https://antigravity.google/cli/install.sh | bash');
    expect(app._acpAgentInstallCommand('antigravity', 'windows')).toBe('irm https://antigravity.google/cli/install.ps1 | iex');

    const catalogCalls = [];
    const originalCatalog = app._requestDeviceCatalog;
    const initialAgents = app._deviceAcpAgents.get(deviceId);
    app._requestDeviceCatalog = async (device, op) => {
        if (!op) return {};
        catalogCalls.push(op);
        return { agent_resources: { id: op.request.job_id, state: 'succeeded' } };
    };
    const recheck = app._recheckNewSessionAcpAgents;
    let checked = false;
    app._recheckNewSessionAcpAgents = async () => { checked = true; };
    const installing = app._launchAcpAgentInstaller({ deviceId, agentId: 'antigravity', agentName: 'Antigravity', installCmd: installCmd.value });
    const progress = installBox.querySelector('.ns-acp-install-actions + .acp-runtime-install');
    expect(progress).toBeTruthy();
    expect(progress.querySelector('button')).toBeTruthy();
    await installing;
    agent.value = 'claude';
    app._renderNewSessionAcpInstallPrompt();
    expect(progress.hidden).toBe(true);
    agent.value = 'antigravity';
    const option = agent.selectedOptions[0];
    option.dataset.available = '1';
    app._renderNewSessionAcpInstallPrompt();
    expect(installBox.hidden).toBe(true);
    expect(installBox.nextElementSibling).toBe(progress);
    expect(progress.hidden).toBe(false);
    option.dataset.available = '0';
    app._renderNewSessionAcpInstallPrompt();
    expect(installBox.lastElementChild).toBe(progress);
    expect(checked).toBe(true);
    expect(catalogCalls).toHaveLength(1);
    expect(catalogCalls[0].request).toEqual({ kind: 'runtime', action: 'start', agent: 'antigravity', adapter: false, mirror: false, job_id: expect.any(String) });
    expect(connected).toEqual([]);
    expect(queued).toEqual([]);
    app._requestDeviceCatalog = originalCatalog;
    app._deviceAcpAgents.set(deviceId, initialAgents);
    app._recheckNewSessionAcpAgents = recheck;

    // A user-edited command must still be visible in a terminal.
    installCmd.value += ' # custom';
    const createdBodies = [];
    const origApi = app.api.bind(app);
    app.api = async (method, path, body) => {
        if (method === 'POST' && path === '/api/v1/terminal/sessions') {
            createdBodies.push(body);
            return { id: 'sess-install-1', device_id: deviceId, name: body.name, status: 'starting' };
        }
        return origApi(method, path, body);
    };
    app.fetchSessions = async () => {};
    const confirms = [];
    app.showConfirm = async (title, msg) => {
        confirms.push({ title, msg });
        return true;
    };
    await app.createSession();
    expect(confirms).toHaveLength(1);
    expect(confirms[0].msg).toContain('antigravity.google/cli/install.sh');
    expect(createdBodies).toHaveLength(1);
    expect(createdBodies[0].device_id).toBe(deviceId);
    expect(createdBodies[0].name).toContain('Antigravity');
    expect(createdBodies[0].session_kind).toBeUndefined();
    expect(queued).toHaveLength(1);
    expect(queued[0].sid).toBe('sess-install-1');
    expect(queued[0].devId).toBe(deviceId);
    expect(queued[0].cmd).toContain('curl -fL --progress-bar --retry 3 --retry-delay 2 --connect-timeout 15 https://antigravity.google/cli/install.sh | bash');
    expect(queued[0].cmd).toContain('OMT_AGENT_INSTALL_EXIT:%s');
    expect(connected).toEqual(['sess-install-1']);
    expect(app._deviceAcpAgents.has(deviceId)).toBe(false);

    // Live install progress bar tracks downloading %, completion, failure diagnosis, and mirror retry
    const bar = document.getElementById('acpInstallStatusBar');
    const barTitle = document.getElementById('acpInstallBarTitle');
    const barDetail = document.getElementById('acpInstallBarDetail');
    const barFill = document.getElementById('acpInstallBarFill');
    const createBtn = document.getElementById('acpInstallBarCreateBtn');
    const cancelBtn = document.getElementById('acpInstallBarCancelBtn');
    const retryMirrorBtn = document.getElementById('acpInstallBarRetryMirrorBtn');
    const mirrorPicker = document.getElementById('acpInstallMirrorPicker');
    const mirrorInput = document.getElementById('acpInstallMirrorInput');
    const mirrorApplyBtn = document.getElementById('acpInstallMirrorApplyBtn');

    app.currentSessionId = 'sess-install-1';
    const job = app._acpInstallJobs.get('sess-install-1');
    expect(job.status).toBe('connecting');
    app._updateAcpInstallStatusBar();
    expect(bar.hidden).toBe(false);
    expect(bar.classList.contains('is-connecting')).toBe(true);
    expect(cancelBtn.hidden).toBe(false);

    // Simulate command sent -> running -> curl progress
    job.status = 'running';
    app._feedAcpInstallOutput('sess-install-1', '######## 42.5%\r');
    expect(job.percent).toBe(43);
    expect(barFill.style.width).toBe('43%');
    expect(barDetail.textContent).toContain('43%');

    // Simulate running npm job -> Cancel sends Ctrl+C and ignores delayed exit 130
    app._startAcpInstallJob({
        sessionId: 'sess-install-npm',
        deviceId,
        agentId: 'codex',
        agentName: 'Codex',
        rawCmd: 'npm install -g --no-audit --no-fund --fetch-retries=5 --loglevel=info @openai/codex @agentclientprotocol/codex-acp',
        shellCmd: 'bash',
        clientOs: 'linux',
        usesNpm: true,
    });
    const sentInputs = [];
    app.terminals['sess-install-npm'] = { sessionId: 'sess-install-npm', e2eReady: true, ws: {} };
    app._sendInput = (sid, data) => { sentInputs.push({ sid, data }); return true; };
    app.currentSessionId = 'sess-install-npm';
    app._acpInstallJobs.get('sess-install-npm').status = 'running';
    app._updateAcpInstallStatusBar();
    cancelBtn.click();
    expect(sentInputs).toEqual([{ sid: 'sess-install-npm', data: '\x03' }]);
    expect(bar.classList.contains('is-cancelled')).toBe(true);
    expect(retryMirrorBtn.hidden).toBe(false);
    // Delayed Ctrl+C exit sentinel must not overwrite cancelled state with failed
    app._feedAcpInstallOutput('sess-install-npm', 'OMT_AGENT_INSTALL_EXIT:130\n');
    expect(bar.classList.contains('is-cancelled')).toBe(true);

    // Click "Change mirror & retry" -> shows input + candidate list; pick candidate then custom URL
    retryMirrorBtn.click();
    expect(mirrorPicker.hidden).toBe(false);
    const chips = [...document.querySelectorAll('#acpInstallMirrorCandidates .acp-install-mirror-chip')];
    expect(chips.length).toBeGreaterThanOrEqual(4);
    const tencentChip = chips.find(c => c.dataset.argUrl === 'https://mirrors.cloud.tencent.com/npm/');
    expect(tencentChip).toBeTruthy();
    tencentChip.click();
    expect(mirrorInput.value).toBe('https://mirrors.cloud.tencent.com/npm/');

    // User can also enter a custom registry URL and retry
    mirrorInput.value = 'https://npm.example.internal/registry/';
    mirrorApplyBtn.click();
    expect(sentInputs).toHaveLength(2);
    expect(sentInputs[1].data).toContain('--registry=https://npm.example.internal/registry/');
    expect(bar.classList.contains('is-running')).toBe(true);
    expect(mirrorPicker.hidden).toBe(true);

    // Simulate failure with ETIMEDOUT and verify mirror picker re-opens
    app._feedAcpInstallOutput('sess-install-npm', 'npm ERR! code ETIMEDOUT\nOMT_AGENT_INSTALL_EXIT:1\n');
    expect(bar.classList.contains('is-failed')).toBe(true);
    expect(barTitle.textContent).toContain('1');
    expect(retryMirrorBtn.hidden).toBe(false);

    // Retry with npmmirror candidate and succeed
    retryMirrorBtn.click();
    const npmmirrorChip = document.querySelector('.acp-install-mirror-chip[data-arg-url="https://registry.npmmirror.com"]');
    npmmirrorChip.click();
    mirrorApplyBtn.click();
    expect(sentInputs[2].data).toContain('--registry=https://registry.npmmirror.com');
    expect(sentInputs[2].data).not.toContain('npm.example.internal');

    app._requestDeviceCatalog = async () => {
        app._deviceAcpAgents.set(deviceId, [{ id: 'codex', name: 'Codex', available: true }]);
    };
    app._feedAcpInstallOutput('sess-install-npm', 'added 12 packages\nOMT_AGENT_INSTALL_EXIT:0\n');
    await expect.poll(() => app._acpInstallJobs.get('sess-install-npm')?.status).toBe('succeeded');
    expect(bar.classList.contains('is-succeeded')).toBe(true);
    expect(createBtn.hidden).toBe(false);
    expect(cancelBtn.hidden).toBe(true);

    // Switching to another session hides the banner
    app.currentSessionId = 'unrelated-session';
    app._updateAcpInstallStatusBar();
    expect(bar.hidden).toBe(true);

    app._clearAcpInstallJob('sess-install-1');
    app._clearAcpInstallJob('sess-install-npm');
});

it('Qoder matches configured LLM providers and requires a model; createSession marks user-edited ACP names', async () => {
    const { app, window, document, routes } = await sessionHttp([{ ...omtcRows[0], client_version: '5.8.7' }]);
    const deviceId = omtcRows[0].device_id;
    routes.set('GET /api/v1/devices', [response => replyJson(response, {
        devices: [{ id: deviceId, name: 'Alpha', relay_node_id: 0, connected: true }],
    })]);
    await app.openNewSessionDialog('', { sessionKind: 'terminal' });
    const target = app._deviceViewerTarget(deviceId);
    const mux = app._getOrCreateDeviceMux(target);
    onTestFinished(() => mux.destroy());
    app._applyDeviceCatalogPush(mux, {
        sessions: [],
        acp_agents: [
            { id: 'qoder', name: 'Qoder', available: true, source: 'native', install_hint: '' },
        ],
        llm_providers: [
            { id: 'with-model', name: 'DeepSeek', models: [{ id: 'deepseek-v4' }], agents: ['qodercli'] },
            { id: 'no-model', name: 'EmptyProv', default_model: '', models: [], agents: [] },
            { id: 'claude-only', name: 'ClaudeOnly', default_model: 'c1', agents: ['claude-code'] },
        ],
    });

    document.querySelector('[data-session-kind="acp"]').click();
    const agentSel = document.getElementById('newAcpAgentSelect');
    expect(agentSel.value).toBe('qoder');

    const opts = [...document.getElementById('newAcpProvider').options];
    expect(opts.map(o => o.value)).toEqual(['', 'with-model', 'no-model']);
    expect(opts.find(o => o.value === 'with-model').disabled).toBe(false);
    expect(opts.find(o => o.value === 'no-model').disabled).toBe(true);

    const registered = [];
    app._registerLocalCreate = (sid, payload) => registered.push({ sid, payload });
    app._localCreateStorageWritable = async () => true;
    app.fetchSessions = async () => {};
    app.connectTerminal = () => {};
    const origApi = app.api.bind(app);
    app.api = async (method, path, body) => {
        if (method === 'POST' && path === '/api/v1/terminal/sessions') {
            return { id: `sid-${registered.length + 1}`, device_id: deviceId, name: body?.name || 'session', status: 'starting' };
        }
        return origApi(method, path, body);
    };
    routes.set('GET /api/v1/devices', [response => replyJson(response, {
        devices: [{ id: deviceId, name: 'Alpha', relay_node_id: 0, connected: true }],
    })]);

    // 1. Auto-generated name -> user_set_name must be omitted
    document.getElementById('newAcpCwd').value = '/home/user/demo-repo';
    app._nsUserEditedName = false;
    app._updateAutoAcpSessionName({ force: true });
    expect(document.getElementById('newName').value).toBe('demo-repo');
    await app.createSession();
    expect(document.getElementById('newSessionError').textContent).toBe('');
    expect(registered).toHaveLength(1);
    const autoArgs = JSON.parse(registered[0].payload.args);
    expect(autoArgs.user_set_name).toBeUndefined();

    // 2. User edits name -> user_set_name must be true
    await app.openNewSessionDialog();
    document.querySelector('[data-session-kind="acp"]').click();
    document.getElementById('newAcpCwd').value = '/home/user/demo-repo';
    app._updateAutoAcpSessionName({ force: true });
    const nameEl = document.getElementById('newName');
    nameEl.value = 'Fix Qoder Provider';
    nameEl.dispatchEvent(new window.Event('input', { bubbles: true }));
    expect(app._nsUserEditedName).toBe(true);
    await app.createSession();
    expect(document.getElementById('newSessionError').textContent).toBe('');
    expect(registered).toHaveLength(2);
    const customArgs = JSON.parse(registered[1].payload.args);
    expect(customArgs.user_set_name).toBe(true);
    expect(registered[1].payload.name).toBe('Fix Qoder Provider');
});

it('retries transient busy on mutating device catalog RPCs and skips ACP prefetch during mutations', async () => {
    const { app } = await sessionHttp([{ ...omtcRows[0], client_version: '5.8.7' }]);
    const deviceId = omtcRows[0].device_id;
    const target = { deviceId, wsUrl: 'wss://device.invalid/ws', name: 'Alpha' };

    // 1. Mutating reserve retries short backoff on legacy omtc "busy" and succeeds
    let calls = 0;
    app._deviceCatalogBusyRetryDelays = [1, 1];
    app._exchangeDeviceCatalog = async (_t, _url, op) => {
        calls += 1;
        if (calls === 1) throw new Error('busy');
        return { sessions: [{ id: 's-new', name: op.name }] };
    };
    const res = await app._requestDeviceCatalog(target, { op: 'reserve', name: 'demo' });
    expect(calls).toBe(2);
    expect(res.sessions[0].id).toBe('s-new');

    // 2. _prefetchNsAcpResumeSessions skips background prefetch while a mutating catalog request is active
    let prefetchCalls = 0;
    app._listDeviceAcpSessions = async () => {
        prefetchCalls += 1;
        return { sessions: [] };
    };
    const fakeMutating = Promise.resolve();
    fakeMutating.mutating = true;
    (app._deviceCatalogRequests ||= new Map()).set(deviceId, fakeMutating);
    app._prefetchNsAcpResumeSessions(deviceId, 'claude');
    expect(prefetchCalls).toBe(0);

    app._deviceCatalogRequests.delete(deviceId);
    app._prefetchNsAcpResumeSessions(deviceId, 'claude');
    expect(prefetchCalls).toBe(1);
});
