// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { readSource } from './helpers/source.js';

const appSrc = readSource('js/app.js');
const terminalSrc = readSource('js/terminal.js');
const bodyHtml = readSource('body.html');
const stylesCss = readSource('styles.css');

function extractMediaBlock(css, blockStart) {
    let depth = 0;
    for (let index = blockStart; index < css.length; index += 1) {
        const ch = css[index];
        if (ch === '{') depth += 1;
        if (ch === '}') {
            depth -= 1;
            if (depth === 0) {
                return css.slice(blockStart + 1, index);
            }
        }
    }
    return '';
}

const mobileLayoutCss = [...stylesCss.matchAll(/@media\s*\(max-width:\s*640px\)\s*\{/g)]
    .map(match => extractMediaBlock(stylesCss, match.index + match[0].length - 1))
    .join('\n');

describe('startup sign-in verification', () => {
    let app;
    beforeEach(() => {
        const App = new Function(`return class { ${appSrc} }`)();
        app = Object.create(App.prototype);
        document.body.innerHTML = new DOMParser().parseFromString(bodyHtml, 'text/html')
            .getElementById('loadingView').outerHTML;
        app.t = key => key;
        app._startupAuthReady = true;
        app._nativeIdentityBridge = true;
        app._jwtToken = 'cached-sign-in';
        app._clearVerifiedAccountContext = vi.fn();
        app._setVerifiedAccountContext = vi.fn();
        app.showLogin = vi.fn();
        app.showTerminal = vi.fn();
    });

    afterEach(() => vi.useRealTimers());

    it.each([429, 502, 503])('keeps the login state and retries after HTTP %s', async status => {
        app._fetch = vi.fn()
            .mockResolvedValueOnce({ ok: false, status })
            .mockResolvedValueOnce({ ok: true, json: async () => ({ user_id: 42 }) });
        await app._verifyStartupAuth();
        expect(document.getElementById('startupAuthRetryBtn').hidden).toBe(false);
        expect(document.getElementById('startupLoadingSpinner').hidden).toBe(true);
        expect(app.showLogin).not.toHaveBeenCalled();
        expect(app._clearVerifiedAccountContext).not.toHaveBeenCalled();
        expect(app._jwtToken).toBe('cached-sign-in');

        await app._dataActApp().click['retry-startup-auth']();
        expect(document.getElementById('startupAuthRetryBtn').hidden).toBe(true);
        expect(app._setVerifiedAccountContext).toHaveBeenCalledWith(42);
        expect(app.showTerminal).toHaveBeenCalledTimes(1);
    });

    it('prompts sign-in after the server rejects the current credentials', async () => {
        app._fetch = vi.fn(async () => ({ ok: false, status: 401 }));
        await app._verifyStartupAuth();
        expect(app.showLogin).toHaveBeenCalledTimes(1);
        expect(document.getElementById('startupAuthRetryBtn').hidden).toBe(true);
    });

    it('times out and ignores a late response after a successful retry', async () => {
        vi.useFakeTimers();
        let finish;
        app._fetch = vi.fn()
            .mockImplementationOnce(() => new Promise(resolve => { finish = resolve; }))
            .mockResolvedValueOnce({ ok: true, json: async () => ({ user_id: 42 }) });
        const firstAttempt = app._verifyStartupAuth();
        const signal = app._fetch.mock.calls[0][1].signal;
        await vi.advanceTimersByTimeAsync(12000);
        await firstAttempt;
        expect(signal.aborted).toBe(true);
        expect(document.getElementById('startupAuthRetryBtn').hidden).toBe(false);
        expect(app.showLogin).not.toHaveBeenCalled();

        await app._retryStartupAuth();
        finish({ ok: true, json: async () => ({ user_id: 99 }) });
        await vi.advanceTimersByTimeAsync(1);
        expect(app._userId).toBe(42);
        expect(app._setVerifiedAccountContext).toHaveBeenCalledTimes(1);
        expect(app.showTerminal).toHaveBeenCalledTimes(1);
    });

    it('mobile workspace_first enters terminal immediately and verifies auth asynchronously without blocking on loadingView', async () => {
        app._shellInfo = { workspace_first: true, mobile_shell: true };
        app._jwtToken = 'cached-sign-in';
        app._primarySnapshot = null;
        app._restoreSessionSnapshot = vi.fn(() => false);
        app._installNetworkRecoveryListeners = vi.fn();
        app._attemptPrimaryAccountRecovery = vi.fn();
        app._fetch = vi.fn(() => new Promise(() => {})); // never resolves during boot
        await app._verifyStartupAuth();
        expect(app.showTerminal).toHaveBeenCalledTimes(1);
        expect(app._attemptPrimaryAccountRecovery).toHaveBeenCalledTimes(1);
        expect(app._workspacePrimaryOffline).toBe(true);
        expect(app._fetch).not.toHaveBeenCalled();
    });

    it('showTerminal on workspace_first hides loadingView immediately even with empty cache and pending fetchSessions', async () => {
        const { appDom } = await import('./helpers/app_dom.js');
        const { app: domApp, document: doc, window: win } = appDom('https://server.example', { lang: 'zh' });
        const loadingView = doc.getElementById('loadingView');
        loadingView.style.display = 'flex';
        domApp._shellInfo = { workspace_first: true, mobile_shell: true };
        domApp._workspacePrimaryOffline = false;
        domApp._workspacePrimaryUnavailable = true;
        domApp.sessions = [];
        domApp.devices = [];
        domApp._restoreSessionSnapshot = vi.fn(() => false);
        domApp.fetchSessions = vi.fn(() => new Promise(() => {}));
        domApp.fetchDevices = vi.fn(() => new Promise(() => {}));
        domApp.initTerminal = vi.fn();
        domApp.setupMobileKeys = vi.fn();
        win.matchMedia = vi.fn(() => ({ matches: false, addEventListener: vi.fn() }));
        domApp.showTerminal();
        expect(loadingView.style.display).toBe('none');
        expect(doc.getElementById('terminalView').style.display).toBe('block');
    });

    it('restores cached remote sessions and last open session immediately even when local page sessions already populate this.sessions', async () => {
        const { appDom } = await import('./helpers/app_dom.js');
        const { app: domApp, document: doc, window: win } = appDom('https://server.example', { lang: 'zh' });
        const profile = { id: 'acct-1', name: 'Personal', web_base_url: 'https://server.example', role: 'admin', needs_sign_in: false };
        const devId = 'acct-1~dev-1';
        const sid = `${devId}~acp-1`;
        const localPage = { id: 'page_local_1', name: 'Local Page', session_kind: 'page', is_local_page: true, status: 'running' };

        Object.assign(domApp, {
            _hasTauriHost: true,
            _serverUrl: '',
            _shellInfo: { workspace_first: true, mobile_shell: true, mobile_workspace_accounts: true, local_direct_devices: true },
            _workspaceProfiles: [profile],
            _workspacePrimaryUnavailable: true,
            _workspacePrimaryOffline: false,
            devices: [{ id: devId, name: 'workstation', profile_id: profile.id, status: 'active', connected: true }],
            sessions: [{ id: sid, device_id: devId, device_name: 'workstation', profile_id: profile.id, name: 'session-alpha', session_kind: 'acp', agent_id: 'codex', status: 'running' }],
            _lastCatalogSync: Date.now(),
        });
        domApp._saveSessionSnapshot();
        const normalKey = domApp._normalSessionStorageKey();
        expect(normalKey).toBeTruthy();
        win.localStorage.setItem(normalKey, sid);

        // Cold start: constructor's _initPageSessions already placed a local page
        // session into this.sessions before showTerminal() runs.
        domApp.devices = [];
        domApp.allDevices = [];
        domApp.sessions = [localPage];
        domApp._mergeLocalPageSessions = () => {
            if (!domApp.sessions.some(s => s.id === localPage.id)) domApp.sessions.push(localPage);
        };
        domApp.fetchSessions = vi.fn(() => new Promise(() => {}));
        domApp.fetchDevices = vi.fn(() => new Promise(() => {}));
        domApp.initTerminal = vi.fn();
        domApp.setupMobileKeys = vi.fn();
        domApp.connectTerminal = vi.fn((id) => { domApp.currentSessionId = id; });
        win.matchMedia = vi.fn(() => ({ matches: true, addEventListener: vi.fn() }));

        domApp.showTerminal();
        expect(doc.getElementById('loadingView').style.display).toBe('none');
        expect(domApp.sessions.some(s => s.id === sid && s._cachedAt)).toBe(true);
        expect(doc.getElementById('sessionList').textContent).toContain('session-alpha');
        expect(doc.getElementById('sessionList').textContent).not.toContain('暂无会话');

        await vi.waitFor(() => expect(domApp.connectTerminal).toHaveBeenCalledWith(sid));
    });

    it('falls back to pure-JS SHA-256 when WebCrypto is unavailable and preserves snapshot while primary is offline', async () => {
        const { appDom } = await import('./helpers/app_dom.js');
        const { app: domApp, window: win } = appDom('https://server.example', { lang: 'zh' });
        Object.assign(win, { TextEncoder });
        Object.assign(domApp, {
            _hasTauriHost: true,
            _serverUrl: 'https://server.example',
            _jwtToken: 'jwt-fallback-token',
            _shellInfo: { workspace_first: true, mobile_shell: true },
            devices: [{ id: 'd1', name: 'workstation', status: 'active', connected: true }],
            sessions: [{ id: 'd1~s1', device_id: 'd1', name: 'Work', status: 'running' }],
            _lastCatalogSync: Date.now(),
        });
        await domApp._prepareSessionSnapshot();
        const webCryptoKey = domApp._primarySnapshot?.key;
        expect(webCryptoKey).toMatch(/^omt\.catalog\.v1\.[0-9a-f]{64}$/);
        domApp._saveSessionSnapshot();

        // Simulate a WebView/context where crypto.subtle is unavailable:
        // pure-JS SHA-256 must derive the exact same key and restore the snapshot.
        const origCrypto = globalThis.crypto;
        vi.stubGlobal('crypto', { getRandomValues: origCrypto.getRandomValues.bind(origCrypto) });
        try {
            await domApp._prepareSessionSnapshot();
            expect(domApp._primarySnapshot?.key).toBe(webCryptoKey);
        } finally {
            vi.stubGlobal('crypto', origCrypto);
        }

        // While primary is offline with 0 loaded devices, _saveSessionSnapshot
        // must NOT erase the persisted snapshot from localStorage.
        domApp.devices = [];
        domApp.sessions = [];
        domApp._workspacePrimaryOffline = true;
        domApp._saveSessionSnapshot();
        expect(win.localStorage.getItem(webCryptoKey)).toBeTruthy();
        expect(domApp._restoreSessionSnapshot()).toBe(true);
        expect(domApp.sessions).toHaveLength(1);
    });

    it('renders live 3-step sync progress in the sidebar catalog banner and advances across steps', async () => {
        const { appDom } = await import('./helpers/app_dom.js');
        const { app: domApp, document: doc } = appDom('https://server.example', { lang: 'zh' });
        const now = Date.now() - 10_000;
        domApp.devices = [
            { id: 'd1', name: 'workstation', connected: false, _cachedAt: now },
            { id: 'd2', name: 'build-host', connected: false, _cachedAt: now },
        ];
        domApp.sessions = [
            { id: 'd1~s1', device_id: 'd1', name: 'session-alpha', _cachedAt: now, _cachedAccount: true },
            { id: 'd2~s2', device_id: 'd2', name: 'session-beta', _cachedAt: now, _cachedAccount: true },
        ];
        domApp._workspacePrimaryOffline = true;
        domApp._primaryRecoveryInFlight = true;
        domApp.renderSessionList();

        const sidebarNotice = doc.querySelector('#sessionList .catalog-notice[data-sidebar-sync="1"]');
        expect(sidebarNotice).toBeTruthy();
        expect(sidebarNotice.querySelector('.catalog-sync-progress')?.dataset.syncStep).toBe('1');
        expect(sidebarNotice.querySelector('.catalog-sync-steps')?.textContent).toContain('连接服务器');
        expect(sidebarNotice.querySelector('.catalog-sync-steps')?.textContent).toContain('检测设备');
        expect(sidebarNotice.querySelector('.catalog-sync-steps')?.textContent).toContain('同步会话');
        expect(sidebarNotice.querySelector('.catalog-sync-text')?.textContent).toContain('步骤 1/3');
        expect(sidebarNotice.querySelector('.catalog-sync-fill')?.classList.contains('is-active')).toBe(true);

        // Advance to Step 3 with 1/2 devices already synced
        domApp._workspacePrimaryOffline = false;
        domApp._primaryRecoveryInFlight = false;
        domApp.devices = [
            { id: 'd1', name: 'workstation', connected: true },
            { id: 'd2', name: 'build-host', connected: true },
        ];
        domApp.sessions = [
            { id: 'd1~s1', device_id: 'd1', name: 'session-alpha', _cachedAt: now },
            { id: 'd2~s2', device_id: 'd2', name: 'session-beta' },
        ];
        domApp._deviceCatalogRequests = new Map([['d1', { mutating: false }]]);
        domApp.renderSessionList();
        const updated = doc.querySelector('#sessionList .catalog-notice[data-sidebar-sync="1"]');
        expect(updated.querySelector('.catalog-sync-progress')?.dataset.syncStep).toBe('3');
        expect(updated.querySelector('.catalog-sync-text')?.textContent).toContain('步骤 3/3');
        expect(updated.querySelector('.catalog-sync-text')?.textContent).toContain('已同步 1/2 台设备');
        expect(updated.querySelectorAll('.catalog-sync-step.is-done')).toHaveLength(2);
    });

    it('separates long-term offline devices from active sync count and renders a compact offline summary once online devices finish', async () => {
        const { appDom } = await import('./helpers/app_dom.js');
        const { app: domApp, document: doc } = appDom('https://server.example', { lang: 'zh' });
        const now = Date.now() - 60_000;
        domApp._workspacePrimaryOffline = false;
        domApp._primaryRecoveryInFlight = false;
        domApp.devices = [
            { id: 'd1', name: 'workstation', connected: true },
            { id: 'd2', name: 'build-host', connected: true },
            { id: 'd3', name: 'archived-box', connected: false },
        ];
        // While d1 is still syncing online and d3 is known offline:
        domApp.sessions = [
            { id: 'd1~s1', device_id: 'd1', name: 'session-alpha', _cachedAt: now },
            { id: 'd2~s2', device_id: 'd2', name: 'session-beta' },
            { id: 'd3~s3', device_id: 'd3', name: 'session-old', _cachedAt: now },
        ];
        domApp._deviceCatalogRequests = new Map([['d1', { mutating: false }]]);
        domApp.renderSessionList();

        const syncing = doc.querySelector('#sessionList .catalog-notice[data-sidebar-sync="1"]');
        expect(syncing.classList.contains('is-offline-summary')).toBe(false);
        expect(syncing.querySelector('.catalog-sync-progress')?.dataset.syncMode).toBe('steps');
        expect(syncing.querySelector('.catalog-sync-text')?.textContent).toContain('已同步 1/2 台在线设备（1 台离线）');
        expect(syncing.querySelector('.catalog-sync-text')?.textContent).not.toContain('。 ·');

        // Once all online devices finish syncing and only the offline device stays cached:
        domApp._deviceCatalogRequests.clear();
        domApp.sessions = [
            { id: 'd1~s1', device_id: 'd1', name: 'session-alpha' },
            { id: 'd2~s2', device_id: 'd2', name: 'session-beta' },
            { id: 'd3~s3', device_id: 'd3', name: 'session-old', _cachedAt: now },
        ];
        domApp.renderSessionList();

        const summary = doc.querySelector('#sessionList .catalog-notice[data-sidebar-sync="1"]');
        expect(summary.classList.contains('is-offline-summary')).toBe(true);
        expect(summary.querySelector('strong')?.textContent).toBe('在线设备已同步（2 台）· 1 台离线');
        expect(summary.querySelector('.catalog-snapshot-time')?.hidden).toBe(true);
        const box = summary.querySelector('.catalog-sync-progress');
        expect(box?.dataset.syncMode).toBe('offline');
        expect(box?.querySelector('.catalog-sync-steps')?.hidden).toBe(true);
        expect(box?.querySelector('.catalog-sync-track')?.hidden).toBe(true);
        expect(box?.querySelector('.catalog-sync-text')?.textContent).toContain('archived-box 当前离线，其缓存会话只读');
        expect(box?.querySelector('.catalog-sync-retry')?.textContent).toBe('重新检测');

        // When most devices are already synced (e.g. 16/17) and only 1 abnormal device failed:
        domApp.devices = [
            ...Array.from({ length: 16 }, (_, i) => ({ id: `ok-${i}`, name: `host-${i}`, connected: true })),
            { id: 'bad-1', name: 'flaky-host', connected: true },
        ];
        domApp.sessions = [
            { id: 'ok-0~s0', device_id: 'ok-0', name: 'live-session' },
            { id: 'bad-1~s1', device_id: 'bad-1', name: 'cached-session', _cachedAt: now },
        ];
        domApp._deviceCatalogRequests = new Map();
        domApp._deviceCatalogFailed = new Set(['bad-1']);
        domApp.renderSessionList();

        const partial = doc.querySelector('#sessionList .catalog-notice[data-sidebar-sync="1"]');
        expect(partial.classList.contains('is-offline-summary')).toBe(true);
        expect(partial.querySelector('strong')?.textContent).toBe('已同步 16/17 台设备 · 1 台暂未连上');
        expect(partial.querySelector('strong')?.textContent).not.toContain('设备尚未同步');
        expect(partial.querySelector('.catalog-snapshot-time')?.hidden).toBe(true);
        const partialBox = partial.querySelector('.catalog-sync-progress');
        expect(partialBox?.dataset.syncMode).toBe('partial');
        expect(partialBox?.querySelector('.catalog-sync-steps')?.hidden).toBe(true);
        expect(partialBox?.querySelector('.catalog-sync-track')?.hidden).toBe(true);
        expect(partialBox?.querySelector('.catalog-sync-text')?.textContent).toContain('flaky-host 暂未连上');
        expect(partialBox?.querySelector('.catalog-sync-text')?.textContent).toContain('其余设备正常使用');
    });
});

describe('android startup safe-area and loading contract', () => {
    it('loadingView exposes a visible startup spinner and loading copy', () => {
        expect(bodyHtml).toContain('id="loadingView"');
        expect(bodyHtml).toContain('id="startupLoadingSpinner"');
        expect(bodyHtml).toContain('id="startupLoadingCopy"');
    });

    it('showTerminal keeps a startup loading gate active until bootstrap fetches settle', () => {
        expect(appSrc).toMatch(/_showStartupLoading\s*\(/);
        expect(appSrc).toMatch(/const startupSessions = this\.fetchSessions\(\)/);
        expect(appSrc).toMatch(/Promise\.all\(\[startupSessions, this\.fetchDevices\(false\), startupRestore\]\)/);
        expect(appSrc).toMatch(/_hideStartupLoading\s*\(/);
    });

    it('shared styles consume Android safe-area and keyboard-aware bottom-gap variables', () => {
        expect(stylesCss).toContain('--omt-safe-top');
        expect(stylesCss).toContain('--omt-safe-bottom');
        expect(stylesCss).toContain('--omt-safe-left');
        expect(stylesCss).toContain('--omt-safe-right');
        expect(stylesCss).toContain('--omt-terminal-bottom-gap');
        expect(stylesCss).toMatch(/#header\s*\{[^}]*padding-top\s*:\s*calc\([^;]*--omt-safe-top/);
        expect(stylesCss).toMatch(/#app\s*\{[\s\S]*padding-bottom\s*:\s*var\(--omt-terminal-bottom-gap/);
        expect(stylesCss).toMatch(/#loadingView[^{]*\{[\s\S]*padding-top\s*:\s*var\(--omt-safe-top/);
    });

    it('landscape mobile shell consumes horizontal safe area and keeps keyboard inside terminal pane', () => {
        expect(appSrc).toMatch(/--omt-safe-left/);
        expect(appSrc).toMatch(/--omt-safe-right/);
        expect(appSrc).toMatch(/--omt-terminal-area-left/);
        expect(appSrc).toMatch(/--omt-terminal-area-width/);
        expect(appSrc).toMatch(/headerControls/);
        expect(appSrc).toMatch(/desktopChordShortcuts/);
        expect(appSrc).toMatch(/window\.innerWidth\s*>\s*window\.innerHeight/);
        expect(appSrc).toMatch(/if\s*\(\s*width\s*<=\s*0\s*\)\s*return/);
        expect(appSrc).toMatch(/dataset\.omtLandscape/);
        expect(appSrc).toMatch(/dataset\.omtImmersiveLandscape/);
        expect(bodyHtml).toContain('id="headerControls"');
        expect(bodyHtml).toContain('id="desktopChordShortcuts"');
        expect(bodyHtml).toContain('id="viewTabTerminal"');
        expect(bodyHtml).toContain('id="viewTabFiles"');
        expect(stylesCss).toMatch(/#sidebar\s*\{[\s\S]*padding-left\s*:\s*var\(--omt-safe-left/);
        expect(stylesCss).toMatch(/@media\s*\(max-height:\s*400px\)\s*and\s*\(orientation:\s*landscape\)\s*\{[\s\S]*#header\s*\{[\s\S]*display\s*:\s*flex/);
        expect(stylesCss).toMatch(/@media\s*\(max-height:\s*400px\)\s*and\s*\(orientation:\s*landscape\)\s*\{[\s\S]*#header\s*\{[\s\S]*padding-left\s*:\s*calc\(8px\s*\+\s*var\(--omt-safe-left/);
        expect(stylesCss).toMatch(/@media\s*\(max-height:\s*400px\)\s*and\s*\(orientation:\s*landscape\)\s*\{[\s\S]*#app\s*\{[\s\S]*padding-bottom\s*:\s*0/);
        expect(stylesCss).toMatch(/#headerControls\s*\{[\s\S]*display\s*:\s*flex/);
        expect(stylesCss).toMatch(/#desktopChordShortcuts\s*\{[\s\S]*display\s*:\s*flex/);
        expect(stylesCss).toMatch(/@media\s*\(max-height:\s*400px\)\s*and\s*\(orientation:\s*landscape\)\s*\{[\s\S]*#sessionLabel\s*\{[\s\S]*display\s*:\s*none\s*!important/);
        expect(stylesCss).toMatch(/@media\s*\(max-height:\s*400px\)\s*and\s*\(orientation:\s*landscape\)\s*\{[\s\S]*#sessionLabelMobile\s*\{[\s\S]*display\s*:\s*inline-block\s*!important/);
        expect(stylesCss).toMatch(/@media\s*\(max-width:\s*640px\)\s*\{[\s\S]*#desktopChordShortcuts\s*\{[\s\S]*display\s*:\s*none\s*!important/);
        expect(stylesCss).toMatch(/@media\s*\(max-width:\s*640px\)\s*\{[\s\S]*\.header-view-tab\s+\.view-tab-label\s*\{[\s\S]*display\s*:\s*none\s*!important/);
        expect(stylesCss).toMatch(/@media\s*\(max-height:\s*400px\)\s*and\s*\(orientation:\s*landscape\)\s*\{[\s\S]*#softKeyboard\s*\{[\s\S]*position\s*:\s*fixed/);
        expect(stylesCss).toMatch(/@media\s*\(max-height:\s*400px\)\s*and\s*\(orientation:\s*landscape\)\s*\{[\s\S]*#softKeyboard\s*\{[\s\S]*left\s*:\s*var\(--omt-terminal-area-left/);
        expect(stylesCss).toMatch(/@media\s*\(max-height:\s*400px\)\s*and\s*\(orientation:\s*landscape\)\s*\{[\s\S]*#softKeyboard\s*\{[\s\S]*width\s*:\s*var\(--omt-terminal-area-width/);
    });

    it('desktop header keeps Terminal and Files as full-text tabs in header controls', () => {
        expect(bodyHtml).toContain('class="view-tab-label" data-i18n="terminal">Terminal</span>');
        expect(bodyHtml).toContain('class="view-tab-label" data-i18n="files">Files</span>');
        expect(bodyHtml).toContain('id="freezeBtn"');
        expect(bodyHtml).toContain('id="desktopNavBtn"');
        expect(stylesCss).toMatch(/\.header-view-tab\s*\{[\s\S]*display\s*:\s*inline-flex/);
        expect(stylesCss).toMatch(/\.header-view-tab\s+\.view-tab-label\s*\{[\s\S]*display\s*:\s*inline-block/);
    });

    it('mobile portrait keeps term/files and nav controls visible while hiding desktop-only shortcuts and labels', () => {
        expect(appSrc).toMatch(/headerControls\)\s*headerControls\.style\.display\s*=\s*'flex'/);
        expect(mobileLayoutCss).not.toMatch(/#headerControls\s*\{[^}]*display\s*:\s*none/);
        expect(mobileLayoutCss).toMatch(/#desktopChordShortcuts\s*\{[^}]*display\s*:\s*none\s*!important/);
        expect(mobileLayoutCss).toMatch(/\.header-view-tab\s+\.view-tab-label\s*\{[^}]*display\s*:\s*none\s*!important/);
        expect(bodyHtml).toContain('id="desktopNavBtn"');
    });

    it('removes legacy mobile tab DOM and old terminal tab row wiring', () => {
        expect(bodyHtml).not.toContain('id="mobileViewTabs"');
        expect(bodyHtml).not.toContain('id="mobileViewTabTerminal"');
        expect(bodyHtml).not.toContain('id="mobileViewTabFiles"');
        expect(bodyHtml).not.toContain('id="desktopShortcuts"');
        expect(bodyHtml).not.toContain('id="viewTabs"');
        expect(appSrc).not.toMatch(/filesBtn\.disabled\s*=/);
        expect(appSrc).not.toMatch(/desktopShortcuts/);
        expect(terminalSrc).not.toMatch(/mobileViewTabFiles/);
        expect(stylesCss).not.toMatch(/#viewTabs/);
    });
});
