import { describe, it, expect, vi } from 'vitest';
import { sessionMethods } from './helpers/sessions.js';

describe('fetchSessions closed-session pruning', () => {
    it.each(['api', 'signed-names'])('ignores an older response delayed in %s', async (phase) => {
        const requests = [];
        const signing = Promise.withResolvers();
        const names = Promise.withResolvers();
        const destroyed = [];
        const app = {
            terminals: {}, currentSessionId: null,
            api: () => new Promise(resolve => requests.push(resolve)),
            async _seedSessionSignedNames(rows) {
                if (phase === 'signed-names' && !rows.length) {
                    signing.resolve();
                    await names.promise;
                }
            },
            _pruneClosedSessionTerminals: sessionMethods._pruneClosedSessionTerminals,
            _syncPrefsFromServer() {},
            _destroyTerminal(id) { destroyed.push(id); delete this.terminals[id]; },
            renderSessionList() {},
        };
        const old = sessionMethods.fetchSessions.call(app);
        if (phase === 'signed-names') {
            requests[0]([]);
            await signing.promise;
        }
        const fresh = sessionMethods.fetchSessions.call(app);
        requests[1]([{ id: 'new' }]);
        expect(await fresh).toBe(true);
        app.terminals.new = {};
        if (phase === 'api') requests[0]([]);
        else names.resolve();
        expect(await old).not.toBe(true);
        expect(app.sessions).toEqual([{ id: 'new' }]);
        expect(destroyed).toEqual([]);
        expect(app.terminals.new).toBeDefined();
    });

    it('cleans up the active terminal when the fetched session list no longer contains it', async () => {

        const destroyCalls = [];
        const app = {
            sessions: [{ id: 'closed' }, { id: 'alive' }],
            terminals: {
                closed: { reconnectTimer: setTimeout(() => {}, 10), ws: { readyState: 1 } },
                alive: { ws: { readyState: 1 } },
            },
            currentSessionId: 'closed',
            term: { dispose: () => {} },
            fitAddon: {},
            api: vi.fn().mockResolvedValue([{ id: 'alive', name: 'alive', status: 'running' }]),
            _seedSessionSignedNames: vi.fn().mockResolvedValue(undefined),
            renderSessionList: vi.fn(),
            _pruneClosedSessionTerminals: sessionMethods._pruneClosedSessionTerminals,
            _syncPrefsFromServer() {},
            _destroyTerminal(sessionId) {
                destroyCalls.push(sessionId);
                const entry = this.terminals[sessionId];
                if (entry?.reconnectTimer) clearTimeout(entry.reconnectTimer);
                delete this.terminals[sessionId];
            },
            setConnected: vi.fn(),
            setSessionLabel: vi.fn(),
        };

        globalThis.document = {
            getElementById(id) {
                if (id === 'offlineInput' || id === 'terminal' || id === 'terminalPlaceholder' || id === 'disconnectedOverlay') {
                    return { style: { display: 'initial' } };
                }
                return { style: {} };
            },
        };

        expect(await sessionMethods.fetchSessions.call(app)).toBe(true);

        expect(app.sessions).toEqual([{ id: 'alive', name: 'alive', status: 'running' }]);
        expect(destroyCalls).toEqual(['closed']);
        expect(app.terminals.closed).toBeUndefined();
        expect(app.currentSessionId).toBeNull();
        expect(app.term).toBeNull();
        expect(app.fitAddon).toBeNull();
        expect(app.setConnected).toHaveBeenCalledWith(false);
        expect(app.setSessionLabel).toHaveBeenCalledWith('');
        expect(app.renderSessionList).toHaveBeenCalled();
    });

    it('also prunes missing background terminals so they cannot keep reconnecting', async () => {

        const destroyCalls = [];
        const app = {
            sessions: [{ id: 'stale' }, { id: 'current' }],
            terminals: {
                stale: { reconnectTimer: setTimeout(() => {}, 10), ws: null },
                current: { ws: { readyState: 1 } },
            },
            currentSessionId: 'current',
            term: { dispose: () => {} },
            fitAddon: {},
            api: vi.fn().mockResolvedValue([{ id: 'current', name: 'current', status: 'running' }]),
            _seedSessionSignedNames: vi.fn().mockResolvedValue(undefined),
            renderSessionList: vi.fn(),
            _pruneClosedSessionTerminals: sessionMethods._pruneClosedSessionTerminals,
            _syncPrefsFromServer() {},
            _destroyTerminal(sessionId) {
                destroyCalls.push(sessionId);
                const entry = this.terminals[sessionId];
                if (entry?.reconnectTimer) clearTimeout(entry.reconnectTimer);
                delete this.terminals[sessionId];
            },
            setConnected: vi.fn(),
            setSessionLabel: vi.fn(),
        };

        expect(await sessionMethods.fetchSessions.call(app)).toBe(true);

        expect(destroyCalls).toEqual(['stale']);
        expect(app.terminals.stale).toBeUndefined();
        expect(app.currentSessionId).toBe('current');
        expect(app.terminals.current).toBeDefined();
        expect(app.setConnected).not.toHaveBeenCalled();
    });

    it('never prunes local page session terminals or split panes when remote sessions omit them', async () => {
        const pageId = 'page_my5n5mrl_egrdw';
        const pageRow = {
            id: pageId,
            name: 'Gemini',
            session_kind: 'page',
            is_local_page: true,
            status: 'running',
            device_id: 'local',
        };
        const panes = new Map([[pageId, {}], ['closed-remote', {}], ['alive-remote', {}]]);
        const destroyCalls = [];
        const removedPanes = [];
        const notedLists = [];
        const persistDeadCalls = [];
        const app = {
            sessions: [{ id: 'closed-remote' }, { id: 'alive-remote' }, pageRow],
            terminals: {
                [pageId]: { isPage: true, ws: null, ended: false },
                'closed-remote': { ws: null },
                'alive-remote': { ws: { readyState: 1 } },
            },
            currentSessionId: pageId,
            _splitView: { panes },
            _splitRemovePane(sid) {
                removedPanes.push(sid);
                panes.delete(sid);
            },
            _mergeLocalPageSessions() {
                this.sessions = (this.sessions || []).concat([pageRow]);
            },
            _isPageSession: (sid) => sid === pageId,
            _noteSessionFirstSeen(list) {
                notedLists.push(list.map((s) => s.id));
            },
            _persistDeadSessionState(entry, listed) {
                persistDeadCalls.push({ id: listed?.id || null, isPage: !!entry?.isPage });
            },
            api: vi.fn().mockResolvedValue([{ id: 'alive-remote', name: 'alive', status: 'running' }]),
            _seedSessionSignedNames: vi.fn().mockResolvedValue(undefined),
            renderSessionList: vi.fn(),
            _pruneClosedSessionTerminals: sessionMethods._pruneClosedSessionTerminals,
            _syncPrefsFromServer() {},
            _destroyTerminal(sessionId) {
                destroyCalls.push(sessionId);
                delete this.terminals[sessionId];
            },
            setConnected: vi.fn(),
            setSessionLabel: vi.fn(),
        };

        expect(await sessionMethods.fetchSessions.call(app)).toBe(true);

        expect(destroyCalls).toEqual(['closed-remote']);
        expect(removedPanes).toEqual(['closed-remote']);
        expect(app.terminals[pageId]).toBeDefined();
        expect(panes.has(pageId)).toBe(true);
        expect(app.currentSessionId).toBe(pageId);
        expect(notedLists).toEqual([['alive-remote', pageId]]);
        expect(persistDeadCalls.some((c) => c.isPage)).toBe(false);

        // Even an empty prune (e.g. primary profile sign-out / disconnectPrimaryProfileTerminals)
        // or a page session known only via session_kind/is_local_page must never prune page entries.
        app.terminals.page_only_in_sessions = { ws: null };
        app.sessions.push({ id: 'page_only_in_sessions', session_kind: 'page', is_local_page: true });
        panes.set('page_only_in_sessions', {});
        app._pruneClosedSessionTerminals([], () => true);

        expect(app.terminals[pageId]).toBeDefined();
        expect(app.terminals.page_only_in_sessions).toBeDefined();
        expect(panes.has(pageId)).toBe(true);
        expect(panes.has('page_only_in_sessions')).toBe(true);
        expect(app.terminals['alive-remote']).toBeUndefined();
    });

    it('keeps local page rows uncached when fetchSessions fails offline', async () => {
        const pageRow = {
            id: 'page_offline_1',
            name: 'Local Page',
            session_kind: 'page',
            is_local_page: true,
            status: 'running',
            connected: true,
        };
        const remoteRow = { id: 'remote-1', name: 'Remote', status: 'running', connected: true };
        const app = {
            sessions: [remoteRow, pageRow],
            _sessionSnapshotKeys: () => new Map([['', 'k']]),
            _retainedCatalogRows: sessionMethods._retainedCatalogRows,
            api: vi.fn().mockRejectedValue(new TypeError('offline')),
            renderSessionList: vi.fn(),
        };

        const errSpy = vi.spyOn(console, 'error').mockImplementation(() => {});
        try {
            await sessionMethods.fetchSessions.call(app);
        } finally {
            errSpy.mockRestore();
        }

        const outRemote = app.sessions.find((s) => s.id === 'remote-1');
        const outPage = app.sessions.find((s) => s.id === 'page_offline_1');
        expect(outRemote._cachedAccount).toBe(true);
        expect(outRemote.connected).toBe(false);
        expect(outPage._cachedAt).toBeUndefined();
        expect(outPage._cachedAccount).toBeUndefined();
        expect(outPage.connected).toBe(true);
    });
});

describe('workspace refresh during network loss', () => {
    it('retains both profiles offline, without carrying primary rows across sign-out', async () => {
        const primary = { id: 'p', device_id: 'd' };
        const other = { id: 'other~s', profile_id: 'other', device_id: 'other~d' };
        const app = {
            sessions: [primary, other], _workspaceProfiles: [{ id: 'other' }],
            _workspaceList: vi.fn().mockRejectedValue(new TypeError('offline')),
        };
        const own = vi.fn().mockRejectedValue(new TypeError('offline'));
        const refresh = () => sessionMethods._workspaceApi.call(app, 'GET', '/api/v1/terminal/sessions', null, own);
        expect(await refresh()).toEqual([primary, other]);
        app._workspacePrimaryOffline = app._workspacePrimaryUnavailable = true;
        expect(await refresh()).toEqual([primary, other]);
        expect(own).toHaveBeenCalledTimes(1);
        app._workspacePrimaryOffline = false;
        expect(await refresh()).toEqual([other]);
        app._workspacePrimaryUnavailable = false;
        own.mockRejectedValue({ status: 401 });
        expect(await refresh()).toEqual([other]);
    });

    it('keeps primary panes through repeated outages but prunes confirmed closures per profile', async () => {
        const primary = { id: 'p', device_id: 'd' };
        const secondary = { id: 'other~s', device_id: 'other~d', profile_id: 'other' };
        const panes = new Map([['p', {}], ['other~s', {}]]);
        const app = {
            sessions: [primary, secondary], terminals: { p: {}, 'other~s': {} },
            _workspaceProfiles: [{ id: 'other' }], _splitView: { panes },
            _splitRemovePane(id) { panes.delete(id); },
            _destroyTerminal(id) { delete this.terminals[id]; },
            _workspaceList: vi.fn().mockResolvedValue([]),
            _seedSessionSignedNames: async () => {}, renderSessionList() {}, _syncPrefsFromServer() {},
            _pruneClosedSessionTerminals: sessionMethods._pruneClosedSessionTerminals,
            api(method, path) { return sessionMethods._workspaceApi.call(this, method, path, null, own); },
        };
        const own = vi.fn().mockRejectedValue(new TypeError('offline'));
        for (let i = 0; i < 3; i++) {
            expect(await sessionMethods.fetchSessions.call(app)).toBe(true);
            expect(app.sessions).toEqual([primary]);
            expect([...panes.keys()]).toEqual(['p']);
            expect(Object.keys(app.terminals)).toEqual(['p']);
        }
        own.mockResolvedValue([]);
        await sessionMethods.fetchSessions.call(app);
        expect(panes.size).toBe(0);
        expect(app.terminals).toEqual({});
    });
});

describe('local account session catalog', () => {
    async function coldStart() {
        const { appDom } = await import('./helpers/app_dom.js');
        const { app, window, document } = appDom('https://server.example', { lang: 'zh' });
        Object.assign(window, { TextEncoder });
        Object.assign(app, { _hasTauriHost: true, _serverUrl: 'https://server.example', _jwtToken: 'test-auth',
            _shellInfo: { desktop_shell: true, profile: { id: 'main' } },
            devices: [{ id: 'd', name: 'Laptop', status: 'active', connected: true, direct_endpoint: 'secret-route' }],
            sessions: [{ id: 'd~s', device_id: 'd', name: 'Work', status: 'running', session_kind: 'acp',
                agent_id: 'codex', cmd: 'private command', cwd: '/private', pending: true }] });
        await app._prepareSessionSnapshot();
        app._saveSessionSnapshot();
        app.devices = [];
        app.sessions = [];
        return { app, window, document };
    }

    it('recovers the layout scope before authentication without setting the authenticated user', async () => {
        const { app } = await coldStart();
        app._restoreSessionSnapshot();
        app._userId = 18;
        const scope = app._splitLayoutKey();
        app._saveSessionSnapshot();
        app._userId = null;
        app._workspacePrimaryOffline = true;
        await app._prepareSessionSnapshot();
        expect(app._restoreSessionSnapshot()).toBe(true);
        expect(app._splitLayoutKey()).toBe(scope);
        expect(app._userId).toBeNull();
        app._jwtToken = 'different-login';
        expect(app._splitLayoutKey()).toBeNull();
    });

    it('keeps the last agent status visible offline and isolates drafts by account', async () => {
        const { app, document } = await coldStart();
        app._restoreSessionSnapshot();
        const row = app.sessions[0];
        delete row._cachedAt;
        app._cacheAgentState(row.id, 'sleeping', null);
        const key = app._acpDraftKey(row.id);
        expect(key).toBeTruthy();
        app._restoreSessionSnapshot();
        app.renderSessionList();
        const item = document.querySelector('#sessionList .session-item');
        expect(item.querySelector('.catalog-chip')).toBeNull();
        expect(item.querySelector('.status-cached.status-sleeping').getAttribute('aria-label')).toContain('休眠中');
        expect(item.querySelector('.session-item-tooltip').textContent).toContain('上次同步时 · 休眠中');
        app._jwtToken = 'other-account';
        await app._prepareSessionSnapshot();
        expect(app._acpDraftKey(row.id)).not.toBe(key);
    });

    it('only restores the old catalog once when account and device recovery overlap', async () => {
        const { app } = await coldStart();
        app._restoreSessionSnapshot();
        app._workspacePrimaryOffline = true;
        expect(app._splitHasCachedSessions()).toBe(false);
        app._userId = 18;
        expect(app._splitHasCachedSessions()).toBe(true);
        const opening = Promise.withResolvers();
        app._splitRestoreOnLogin = vi.fn(() => opening.promise);
        app._pendingOfflineRecovery = { wantNormalRestore: true };
        app._tryReplayPendingOfflineRecovery();
        app._tryReplayPendingOfflineRecovery();
        expect(app._splitRestoreOnLogin).toHaveBeenCalledTimes(1);
        app._splitView = {};
        opening.resolve();
        await vi.waitFor(() => expect(app._pendingOfflineRecovery).toBeNull());
    });

    it('shows read-only data before authentication, without storing secrets or active routes', async () => {
        const { app, window, document } = await coldStart();
        const key = app._sessionSnapshotKeys().get('');
        expect(key).toBeTruthy();
        expect(key + window.localStorage.getItem(key)).not.toMatch(/test-auth|secret-route|private/);
        const order = [];
        app.showTerminal = () => {
            app.renderSessionList();
            order.push(document.getElementById('sessionList').textContent);
        };
        app._attemptPrimaryAccountRecovery = () => order.push('connect');
        await app._verifyStartupAuth();
        expect(order).toEqual([expect.stringMatching(/账号未连接.*本地缓存[\s\S]*Work/), 'connect']);
        expect(app.devices[0].connected).toBe(false);
        expect(document.getElementById('newSessionBtn').disabled).toBe(true);
        const menu = document.createElement('div');
        menu.innerHTML = '<button data-act="ctx-new-agent-submenu"></button><div data-act="ctx-delete-session"></div><div data-act="ctx-session-info"></div>';
        app._showSnapshotMenuState(menu, 'd');
        expect(menu.querySelectorAll('[aria-disabled=true]')).toHaveLength(2);
        expect(menu.querySelector('[data-act=ctx-session-info]')).toBeTruthy();

        // Deleting or opening settings for an offline local direct device must stay enabled.
        app._directDeviceProfileId = (dev) => (dev?.local_direct_device ? dev.profile_id : null);
        app.allDevices = [{ id: 'dir~1', profile_id: 'p_dir1', local_direct_device: true, connected: false }];
        app._deviceCatalogFailed = new Set(['dir~1']);
        const dirMenu = document.createElement('div');
        dirMenu.innerHTML = '<div data-act="ctx-device-new-session"></div><div data-act="ctx-device-settings"></div><div data-act="ctx-device-delete"></div>';
        app._showSnapshotMenuState(dirMenu, 'dir~1');
        expect(dirMenu.querySelector('[data-act=ctx-device-delete]')).toBeTruthy();
        expect(dirMenu.querySelector('[data-act=ctx-device-settings]')).toBeTruthy();
        expect(dirMenu.querySelector('[aria-disabled=true]')).toBeTruthy();
        app.showToast = vi.fn();
        await app.openNewSessionDialog('d');
        expect(app.showToast).toHaveBeenCalledWith(expect.stringContaining('账号未连接'), 3500);
        await expect(app.api('DELETE', '/api/v1/user/devices/d')).rejects.toThrow('账号未连接');
        await expect(app.api('DELETE', '/api/v1/terminal/sessions/d~s')).rejects.toThrow('账号未连接');
        await expect(app.api('POST', '/api/v1/terminal/sessions', { device_id: 'd' })).rejects.toThrow('账号未连接');
    });

    it('keeps an unreachable device read-only while its sibling can create and refresh', async () => {
        const { app, document } = await coldStart();
        app._restoreSessionSnapshot();
        app.devices = [{ id: 'd', connected: true }, { id: 'live', connected: true }];
        app._isDeviceTrustedInKnownHosts = () => true;
        app._deviceSessionApi = vi.fn().mockRejectedValueOnce(new Error('timeout')).mockResolvedValueOnce([]);
        const target = { deviceId: 'd', relay: true };
        const originalTime = app.sessions[0]._cachedAt;
        app.sessions = await app._listDeviceSessions(target, '/api/v1/terminal/sessions');
        expect(app.sessions[0]._cachedAt).toBe(originalTime);
        expect(app._cachedSessionReason('d')).toContain('设备尚未同步');
        expect(app._cachedSessionReason('live')).toBe('');
        app.renderSessionList();
        expect(document.getElementById('newSessionBtn').disabled).toBe(false);
        await expect(app._requestDeviceCatalog(target, { op: 'patch' })).rejects.toThrow('设备尚未同步');
        app.sessions = await app._listDeviceSessions(target, '/api/v1/terminal/sessions');
        expect(app.sessions).toEqual([]);
        expect(app._cachedSessionReason('d')).toBe('');
    });

    it('isolates login changes, server changes, signout and malformed snapshots', async () => {
        const { app, window } = await coldStart();
        const key = app._sessionSnapshotKeys().get('');
        app._jwtToken = 'another';
        await app._prepareSessionSnapshot();
        expect(app._restoreSessionSnapshot()).toBe(false);
        app._jwtToken = 'test-auth';
        app._serverUrl += '/other';
        await app._prepareSessionSnapshot();
        expect(app._restoreSessionSnapshot()).toBe(false);
        app._serverUrl = 'https://server.example';
        await app._prepareSessionSnapshot();
        expect(app._restoreSessionSnapshot()).toBe(true);
        window.localStorage.setItem(key, '{');
        expect(app._restoreSessionSnapshot()).toBe(false);
        app._forgetPrimarySnapshot();
        expect(window.localStorage.getItem(key)).toBeNull();
        expect(app.devices).toEqual([]);
        expect(app.sessions).toEqual([]);
    });

    it('keeps cached ACP history visible until a successful device sync and attaches once', async () => {
        const { app, document } = await coldStart();
        app._restoreSessionSnapshot();
        app.devices = [{ id: 'd', connected: true }];
        expect(app._cachedSessionReason('d')).toContain('设备尚未同步');
        const el = document.createElement('div');
        const entry = { el, acpView: { root: el, ensureCacheHydrated: vi.fn().mockResolvedValue(true) } };
        app.terminals['d~s'] = entry;
        app._getOrCreateTerminal = () => entry;
        app._resetSessionLoading = vi.fn();
        app._openSessionWS('d~s');
        expect(entry.acpView.ensureCacheHydrated).toHaveBeenCalledOnce();
        expect(el.textContent).toContain('本地缓存');
        app._openSessionWS = vi.fn();
        app.currentSessionId = 'd~s';
        app._resumeSnapshotViews();
        expect(app._openSessionWS).not.toHaveBeenCalled();
        app.sessions = [{ id: 'd~s', device_id: 'd' }];
        app._resumeSnapshotViews();
        app._resumeSnapshotViews();
        expect(app._openSessionWS).toHaveBeenCalledOnce();
        expect(el.textContent).toBe('');
        expect(app._cachedSessionReason('d')).toBe('');
        app.sessions = [];
        app._saveSessionSnapshot();
        app._restoreSessionSnapshot();
        expect(app.sessions).toEqual([]);
    });

    it('caches and restores local mobile direct-device and standalone direct-profile sessions on cold start', async () => {
        const { appDom } = await import('./helpers/app_dom.js');
        const { app, window, document } = appDom('https://server.example', { lang: 'zh' });
        const directProfile = {
            id: 'local-direct-1',
            name: 'MobileHost',
            local_mobile: true,
            direct_device: {
                address: '192.0.2.99:9900',
                fingerprint: 'SHA256:abc123directfp',
            },
        };
        const devId = 'local-direct-1~abc123directfp';
        Object.assign(app, {
            _hasTauriHost: true,
            _shellInfo: { mobile_shell: true, local_direct_devices: true, workspace_first: true },
            _workspaceProfiles: [directProfile],
            devices: [{
                id: devId,
                wire_id: 'abc123directfp',
                name: 'MobileHost',
                profile_id: 'local-direct-1',
                status: 'active',
                connected: true,
                direct_profile: true,
                local_direct_device: true,
            }],
            sessions: [{
                id: `${devId}~sess-1`,
                device_id: devId,
                device_name: 'MobileHost',
                profile_id: 'local-direct-1',
                name: 'Local ACP',
                status: 'running',
                session_kind: 'acp',
                agent_id: 'codex',
                cwd: '/secret/private/dir',
            }],
        });

        const key = app._sessionSnapshotKeys().get('local-direct-1');
        expect(key).toBeTruthy();
        app._saveSessionSnapshot();
        const stored = window.localStorage.getItem(key);
        expect(stored).toBeTruthy();
        // Never leak raw IP/port routes or private cwd into localStorage snapshot.
        expect(key + stored).not.toMatch(/192\.0\.2\.99|9900|\/secret\/private/);

        // Draft key works for direct-device sessions too.
        expect(app._acpDraftKey(`${devId}~sess-1`)).toBeTruthy();

        // Simulate cold start restore before direct device handshake finishes.
        app.devices = [];
        app.sessions = [];
        expect(app._restoreSessionSnapshot()).toBe(true);
        expect(app.devices).toHaveLength(1);
        expect(app.devices[0].id).toBe(devId);
        expect(app.devices[0].direct_profile).toBe(true);
        expect(app.devices[0].local_direct_device).toBe(true);
        expect(app.devices[0].connected).toBe(false);
        expect(app.devices[0]._cachedAt).toBeUndefined();
        expect(app.sessions).toHaveLength(1);
        expect(app.sessions[0].name).toBe('Local ACP');
        expect(app.sessions[0]._cachedAt).toBeTypeOf('number');
        expect(app.sessions[0]._cachedAccount).toBeUndefined();
        // Direct device shows "设备尚未同步" rather than "账号未连接".
        expect(app._cachedSessionReason(devId)).toContain('设备尚未同步');
        app.renderSessionList();
        expect(document.getElementById('sessionList').textContent).toContain('Local ACP');

        // Fingerprint change isolates cache from a different host.
        directProfile.direct_device = { address: '192.0.2.99:9900', fingerprint: 'SHA256:otherhostfp' };
        app.devices = [];
        app.sessions = [];
        expect(app._restoreSessionSnapshot()).toBe(false);
    });

    it('renders 3-step live sync progress inside .catalog-notice across auth, device, and catalog sync stages', async () => {
        const { appDom } = await import('./helpers/app_dom.js');
        const { app, document } = appDom('https://server.example', { lang: 'zh' });
        const notice = document.createElement('div');
        notice.className = 'catalog-notice';
        const strong = document.createElement('strong');
        notice.appendChild(strong);

        // Stage 1: primary account auth recovery in flight
        app._workspacePrimaryOffline = true;
        app._primaryRecoveryInFlight = true;
        app.devices = [{ id: 'd1', connected: false, _cachedAt: Date.now() }];
        app.sessions = [{ id: 'd1~s1', device_id: 'd1', _cachedAt: Date.now(), _cachedAccount: true }];
        app._renderCatalogNoticeProgress(notice, 'd1');
        let box = notice.querySelector('.catalog-sync-progress');
        expect(box.dataset.syncStep).toBe('1');
        expect(box.dataset.syncState).toBe('active');
        expect(box.querySelector('.catalog-sync-text').textContent).toContain('步骤 1/3');
        expect(box.querySelector('.catalog-sync-retry').hidden).toBe(true);

        // Stage 2a: account recovered, device list still loading (cached device row)
        app._workspacePrimaryOffline = false;
        app._primaryRecoveryInFlight = false;
        app.devices = [{ id: 'd1', connected: false, _cachedAt: Date.now() }];
        app._renderCatalogNoticeProgress(notice, 'd1');
        expect(box.dataset.syncStep).toBe('2');
        expect(box.dataset.syncState).toBe('active');
        expect(box.dataset.syncMode).toBe('steps');
        expect(box.querySelector('.catalog-sync-steps').hidden).toBe(false);
        expect(box.querySelector('.catalog-sync-text').textContent).toContain('步骤 2/3');

        // Stage 2b: server confirmed device is offline -> compact offline notice, no stuck stepper
        app.devices = [{ id: 'd1', name: 'cold-box', connected: false }];
        app._renderCatalogNoticeProgress(notice, 'd1');
        expect(box.dataset.syncState).toBe('offline');
        expect(box.dataset.syncMode).toBe('offline');
        expect(box.querySelector('.catalog-sync-steps').hidden).toBe(true);
        expect(box.querySelector('.catalog-sync-track').hidden).toBe(true);
        expect(box.querySelector('.catalog-sync-text').textContent).toContain('该设备当前离线');
        expect(box.querySelector('.catalog-sync-text').textContent).not.toContain('步骤 2/3');
        expect(box.querySelector('.catalog-sync-retry').hidden).toBe(false);
        expect(box.querySelector('.catalog-sync-retry').textContent).toBe('重新检测');
        expect(strong.textContent).toContain('设备当前离线');

        // Stage 3a: device connected and catalog sync in progress -> stepper reappears
        app.devices = [{ id: 'd1', connected: true }];
        app._deviceCatalogRequests = new Map([['d1', Promise.resolve()]]);
        app._renderCatalogNoticeProgress(notice, 'd1');
        expect(box.dataset.syncStep).toBe('3');
        expect(box.dataset.syncState).toBe('active');
        expect(box.dataset.syncMode).toBe('steps');
        expect(box.querySelector('.catalog-sync-steps').hidden).toBe(false);
        expect(box.querySelector('.catalog-sync-track').hidden).toBe(false);
        expect(box.querySelector('.catalog-sync-text').textContent).toContain('步骤 3/3');
        expect(box.querySelectorAll('.catalog-sync-step.is-done').length).toBe(2);

        // Stage 3b: catalog sync failed -> shows warn state + Retry button triggering retry
        app._deviceCatalogRequests.clear();
        app._deviceCatalogFailed = new Set(['d1']);
        app._renderCatalogNoticeProgress(notice, 'd1');
        expect(box.dataset.syncStep).toBe('3');
        expect(box.dataset.syncState).toBe('error');
        const retryBtn = box.querySelector('.catalog-sync-retry');
        expect(retryBtn.hidden).toBe(false);
        const retrySpy = vi.spyOn(app, '_retryCachedSync').mockImplementation(() => {});
        retryBtn.click();
        expect(retrySpy).toHaveBeenCalledWith('d1');
    });
});
