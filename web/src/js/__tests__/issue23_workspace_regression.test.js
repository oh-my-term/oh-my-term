// @vitest-environment jsdom
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { fragmentClass, readSource } from './helpers/source.js';
import { readShellInfo } from '../shell_bridge.js';

const client = fragmentClass(...['app', 'split_view', 'devices', 'sessions', 'e2e', 'terminal']
    .map(file => readSource(`js/${file}.js`))).prototype;
const onboardingHtml = readSource('onboarding.html');

describe('issue #23 unified workspace & mobile capability regressions', () => {
    beforeEach(() => {
        localStorage.clear();
    });

    afterEach(() => {
        localStorage.clear();
        document.body.innerHTML = '';
        vi.unstubAllGlobals();
        vi.useRealTimers();
    });

    it('readShellInfo preserves local_direct_devices and tailscale_derp', () => {
        const info = readShellInfo({
            __OMT_SHELL__: {
                contract_version: 8,
                mobile_shell: true,
                desktop_shell: false,
                local_direct_devices: true,
                tailscale_derp: true,
                profile: {
                    id: 'p_0123456789abcdef0123456789abcdef',
                    name: 'Lab Direct',
                    color: '#64e6a2',
                    host: '10.0.0.2:4222',
                },
            },
        });
        expect(info.local_direct_devices).toBe(true);
        expect(info.tailscale_derp).toBe(true);
        expect(info.local_device_networks).toBeUndefined();
    });

    it('_splitLayoutKey works in direct/workspace-only mode without _userId', () => {
        const fn = client._splitLayoutKey;
        const ctxLocal = {
            _userId: null,
            _shellInfo: { profile: { id: 'default', direct: { ws_url: 'ws://127.0.0.1:4222/ws/device' } } },
            _workspaceProfiles: [],
        };
        expect(fn.call(ctxLocal)).toBe('omt_split_layout:["local","default"]');
        expect(fn.call(ctxLocal, 'abc123')).toBe('omt_split_layout:["local","default"]:abc123');

        const ctxWorkspace = {
            _userId: null,
            _shellInfo: null,
            _workspaceProfiles: [{ id: 'local_1', direct_device: { address: '127.0.0.1:4222' } }],
        };
        expect(fn.call(ctxWorkspace)).toBe('omt_split_layout:["local","workspace"]');

        const ctxUnauth = { _userId: null, _shellInfo: null, _workspaceProfiles: [] };
        expect(fn.call(ctxUnauth)).toBeNull();
    });

    it('signed name entries keep composite cache scope_id and raw wire_scope_id for Ed25519 verification', () => {
        const fromDevice = client._signedNameEntryFromDevice;
        const fromSession = client._signedNameEntryFromSession;
        const sigB64 = btoa('test-sig');
        const devEntry = fromDevice.call({}, {
            id: 'p_0123456789abcdef0123456789abcdef~dev1',
            wire_id: 'dev1',
            signed_name: { value: 'WorkBox', rev: 3, issued_at: 100, signer_fp: 'ed25519:abc', sig_b64: sigB64 },
        });
        expect(devEntry.scope_id).toBe('p_0123456789abcdef0123456789abcdef~dev1');
        expect(devEntry.wire_scope_id).toBe('dev1');

        const sessEntry = fromSession.call({}, {
            id: 'p_0123456789abcdef0123456789abcdef~sess1',
            wire_id: 'sess1',
            signed_name: { value: 'Shell 1', rev: 2, issued_at: 200, signer_fp: 'ed25519:abc', sig_b64: sigB64 },
        });
        expect(sessEntry.scope_id).toBe('p_0123456789abcdef0123456789abcdef~sess1');
        expect(sessEntry.wire_scope_id).toBe('sess1');
    });

    it('_commitWorkspaceTrust parses composite deviceId even when this.devices is empty', async () => {
        const commit = client._commitWorkspaceTrust;
        const invoke = vi.fn(async () => undefined);
        const ctx = {
            _shellInfo: { multi_profile: true },
            _hostInvoke: invoke,
            devices: [],
            allDevices: [],
        };
        await commit.call(ctx, 'p_0123456789abcdef0123456789abcdef~dev42', { fingerprint: 'SHA256:test' });
        expect(invoke).toHaveBeenCalledWith('profile_workspace_update_trust', {
            profileId: 'p_0123456789abcdef0123456789abcdef',
            deviceId: 'dev42',
            pin: { fingerprint: 'SHA256:test' },
        });
    });

    it('disconnectPrimaryProfileTerminals closes only primary sessions and keeps secondary/direct terminals alive', () => {
        const disconnectPrimary = client.disconnectPrimaryProfileTerminals;
        const prune = client._pruneClosedSessionTerminals;
        const reject = vi.fn();
        document.body.innerHTML = '<div id="offlineInput"></div><div id="terminal"></div><div id="terminalPlaceholder"></div>';
        const ctx = {
            currentSessionId: 'primary-1',
            term: {},
            fitAddon: {},
            terminals: {
                'primary-1': { ws: {} },
                'p_0123456789abcdef0123456789abcdef~sec-1': { ws: {}, workspaceProfileId: 'p_0123456789abcdef0123456789abcdef' },
                'net_0123456789abcdef~mesh-1': { ws: {}, workspaceProfileId: 'net_0123456789abcdef' },
            },
            _pruneClosedSessionTerminals: prune,
            _destroyTerminal: vi.fn((sid) => { delete ctx.terminals[sid]; }),
            setConnected: vi.fn(),
            setSessionLabel: vi.fn(),
            t: key => key,
            _updateInputboxVisibility: vi.fn(),
        };
        Object.defineProperty(ctx.terminals, '@device/primary', {
            value: { deviceRequestReject: reject },
        });
        disconnectPrimary.call(ctx);
        expect(reject).toHaveBeenCalledOnce();
        expect(ctx._destroyTerminal.mock.calls).toEqual([['primary-1']]);
        expect(ctx.setSessionLabel).toHaveBeenCalledWith('');
        expect(document.getElementById('terminal').style.display).toBe('none');
        expect(document.getElementById('offlineInput').style.display).toBe('none');
        expect(document.getElementById('terminalPlaceholder').style.display).toBe('flex');
        expect(Object.keys(ctx.terminals)).toEqual([
            'p_0123456789abcdef0123456789abcdef~sec-1',
            'net_0123456789abcdef~mesh-1',
        ]);
        expect(ctx.currentSessionId).toBeNull();
    });

    it.each(['keep', 'clear'])('primary sign-out (%s) preserves the rest of the workspace', async (choice) => {
        const secondary = { fingerprint: 'secondary' };
        const ctx = {
            _workspaceProfiles: [{ id: 'p_secondary' }],
            _forgetLoginMethods: client._forgetLoginMethods,
            _oauthProviders: [{ id: 'previous' }],
            _passwordLoginEnabled: false,
            _shellInfo: { multi_profile: true },
            _jwtToken: 'primary',
            _sessionsRequestSeq: 3,
            _confirmLogoutChoice: async () => choice,
            _fetch: async () => ({ ok: true }),
            _usesNativeJwtAuth: () => true,
            _syncWorkspaceAuth: vi.fn(),
            _knownHostsLoad: () => ({ primary: {}, 'p_secondary~dev1': secondary }),
            _knownHostsSave: vi.fn(),
            _hostInvoke: vi.fn(),
            _oauthLinkTicketKey: () => 'ticket',
            _oauthFlowNonceKey: () => 'nonce',
            disconnectPrimaryProfileTerminals: vi.fn(),
            disconnectTerminal: vi.fn(),
            _resetBrowserIdentity: vi.fn(),
            _clearOmtaIndexedDB: vi.fn(),
            fetchDevices: vi.fn(),
            fetchSessions: vi.fn(),
            _updateWorkspaceAccountMenu: vi.fn(),
            showToast: vi.fn(),
            showLogin: vi.fn(),
            t: key => key,
        };
        await client.doLogout.call(ctx);
        expect(ctx._oauthProviders).toBeNull();
        expect(ctx._passwordLoginEnabled).toBeUndefined();
        expect(ctx._sessionsRequestSeq).toBe(4);
        expect(ctx._workspacePrimaryUnavailable).toBe(true);
        expect(ctx._syncWorkspaceAuth).toHaveBeenCalledWith(null);
        expect(ctx.disconnectPrimaryProfileTerminals).toHaveBeenCalledOnce();
        expect(ctx.disconnectTerminal).not.toHaveBeenCalled();
        expect(ctx.showLogin).not.toHaveBeenCalled();
        expect(ctx._resetBrowserIdentity).not.toHaveBeenCalled();
        expect(ctx._clearOmtaIndexedDB).not.toHaveBeenCalled();
        if (choice === 'clear') {
            expect(ctx._knownHostsSave).toHaveBeenCalledWith({ 'p_secondary~dev1': secondary });
            expect(ctx._hostInvoke).toHaveBeenCalledWith('profile_workspace_clear_trust', {});
        } else {
            expect(ctx._knownHostsSave).not.toHaveBeenCalled();
            expect(ctx._hostInvoke).not.toHaveBeenCalled();
        }
    });

    it('gives Tailscale DERP/P2P catalog discovery time to finish punching before starting AUTH', async () => {
        vi.useFakeTimers();
        const exchange = client._exchangeDeviceCatalog;
        const socket = { close: vi.fn() };
        vi.stubGlobal('__omtNewWebSocket', () => socket);
        const ctx = {
            terminals: {},
            _e2eStartAuth: vi.fn(async () => {}),
            _e2eCleanup: vi.fn(),
            t: key => key,
        };
        const target = { deviceId: 'local_ts~dev1', derp: true };
        const result = exchange.call(ctx, target, 'ws://tailscale-derp.omt.invalid/ws/device', null);
        const done = expect(result).rejects.toThrow('direct_device_timeout');
        await vi.advanceTimersByTimeAsync(10000);
        expect(socket.close).not.toHaveBeenCalled();
        socket.onopen();
        expect(ctx._e2eStartAuth).toHaveBeenCalledWith('@device/local_ts-dev1', socket);
        await vi.advanceTimersByTimeAsync(5999);
        expect(socket.close).not.toHaveBeenCalled();
        await vi.advanceTimersByTimeAsync(1);
        await done;
        expect(socket.close).toHaveBeenCalledOnce();
    });

    it('keeps a catalog refresh pending through the trust queue for an already verified device', async () => {
        vi.useFakeTimers();
        const exchange = client._exchangeDeviceCatalog;
        const socket = { close: vi.fn() };
        vi.stubGlobal('__omtNewWebSocket', () => socket);
        const notify = vi.fn();
        const ctx = {
            terminals: {},
            _e2eStartAuth: async () => {},
            _e2eCleanup: vi.fn(),
            t: key => key,
        };
        const result = exchange.call(ctx, { deviceId: 'device' }, 'ws://device.test', null, notify);
        const done = expect(result).rejects.toThrow('direct_device_unavailable');
        socket.onopen();
        const entry = ctx.terminals['@device/device'];
        entry._suspendDeviceCatalogTimeout();
        entry._resumeDeviceCatalogTimeout();
        await vi.advanceTimersByTimeAsync(1);
        expect(notify).not.toHaveBeenCalled();
        entry._suspendDeviceCatalogTimeout();
        await vi.advanceTimersByTimeAsync(1);
        expect(notify).toHaveBeenCalledOnce();
        socket.onclose();
        await done;
    });

    it('publishes other catalog rows while a device awaits user confirmation', async () => {
        const request = client._requestDeviceCatalog;
        const list = client._listDeviceSessions;
        let authorize;
        let waiting;
        const retained = { device_id: 'direct', id: 'old' };
        const ready = { device_id: 'other', id: 'ready' };
        const ctx = {
            sessions: [retained],
            _syncCatalogDeviceName: client._syncCatalogDeviceName,
            _exchangeDeviceCatalog(target, _url, _op, notifyUserWait) {
                if (target.deviceId === 'other') return Promise.resolve([ready]);
                waiting = notifyUserWait;
                return new Promise(resolve => { authorize = resolve; });
            },
            async _deviceSessionApi(target) {
                return request.call(this, target);
            },
        };
        const rows = Promise.all([
            list.call(ctx, { deviceId: 'direct' }),
            list.call(ctx, { deviceId: 'other' }),
        ]);
        waiting();
        expect(await rows).toEqual([[retained], [ready]]);
        const updated = { device_id: 'direct', id: 'new' };
        const pending = ctx._deviceCatalogRequests.get('direct');
        authorize([updated]);
        expect(await pending).toEqual([updated]);
    });

    it('does not apply a reservation reply as the full catalog', async () => {
        const request = client._requestDeviceCatalog;
        const list = client._listDeviceSessions;
        const target = { deviceId: 'net_group~host' };
        const old = { device_id: target.deviceId, id: 'old' };
        let reserve;
        const ctx = {
            sessions: [old],
            _requestDeviceCatalog: request,
            _syncCatalogDeviceName: client._syncCatalogDeviceName,
            _exchangeDeviceCatalog: vi.fn((_target, _url, operation) => operation
                ? new Promise(resolve => { reserve = resolve; })
                : Promise.resolve([old, { device_id: target.deviceId, id: 'new' }])),
            _deviceSessionApi: vi.fn(),
        };
        const reserved = request.call(ctx, target, { op: 'reserve' });
        expect(await list.call(ctx, target, '/api/v1/terminal/sessions')).toEqual([old]);
        expect(ctx._deviceSessionApi).not.toHaveBeenCalled();
        const queued = request.call(ctx, target);
        reserve([{ device_id: target.deviceId, id: 'new' }]);
        await reserved;
        expect(await queued).toHaveLength(2);
    });

    it('publishes the reserved network session route before an overlapping refresh can attach', async () => {
        const api = client._deviceSessionApi;
        const target = { deviceId: 'net_group~host', profileId: 'net_group', wireDeviceId: 'host' };
        const old = { device_id: target.deviceId, id: 'old' };
        const ctx = {
            sessions: [old],
            _sessionsRequestSeq: 3,
            _mapDeviceCatalogSessions: client._mapDeviceCatalogSessions,
            _requestDeviceCatalog: async (_target, operation) => ({
                sessions: [{ id: operation.id, status: 'starting', created_ms: 1, updated_ms: 1 }],
            }),
        };
        const reserved = await api.call(ctx, target, 'POST', '/api/v1/terminal/sessions', { device_id: target.deviceId });
        expect(ctx._sessionsRequestSeq).toBe(4);
        expect(ctx.sessions).toEqual([old, reserved]);
        expect(reserved).toMatchObject({ profile_id: target.profileId, wire_device_id: 'host' });
    });

    it('trusted-devices.html preserves composite profile~device known_hosts entries', () => {
        const script = readSource('trusted-devices.html').split('class TrustedDevicesPage {')[1];
        const trusted = fragmentClass(script.slice(0, script.indexOf('\n}\nconst trustedApp'))).prototype;
        localStorage.setItem('omt_known_hosts', JSON.stringify({
            primary_dev: { fingerprint: 'ed25519:1' },
            'p_0123456789abcdef0123456789abcdef~dev1': { fingerprint: 'ed25519:2' },
            'net_0123456789abcdef~dev2': { fingerprint: 'ed25519:3' },
            'bad<script>~x': { fingerprint: 'ed25519:4' },
        }));
        const loaded = trusted._knownHostsLoad();
        expect(Object.keys(loaded).sort()).toEqual([
            'net_0123456789abcdef~dev2',
            'p_0123456789abcdef0123456789abcdef~dev1',
            'primary_dev',
        ]);
    });

    it('direct device settings expose direct link details and hide inapplicable p2p/proxy/keys sections', () => {
        const detailsFn = client._deviceDirectDetails;
        const sectionsFn = client._deviceSettingsSections;
        const ctx = {
            _deviceDirectDetails: detailsFn,
            _workspaceProfiles: [],
            _shellInfo: { profile: null },
            _deviceProxyUiAvailable: () => true,
            _deviceKeyBindingUiAvailable: () => true,
        };
        const directSections = sectionsFn.call(ctx, {
            id: 'd_1',
            direct_endpoint: { address: '192.168.1.10:42042', fingerprint: 'SHA256:abc' },
        });
        expect(directSections.map(s => s.id)).toEqual(['direct', 'agent', 'paste', 'session', 'colors']);
        const secondarySections = sectionsFn.call(ctx, {
            id: 'p_0123456789abcdef0123456789abcdef~dev1',
            profile_id: 'p_0123456789abcdef0123456789abcdef',
        });
        expect(secondarySections.map(s => s.id)).toEqual(['p2p', 'agent', 'paste', 'session', 'colors']);
    });

    it('onboarding.html enforces [hidden] and styles text/password inputs', () => {
        expect(onboardingHtml).toContain('[hidden] { display: none !important; }');
        expect(onboardingHtml).toContain('input[type="url"], input[type="text"], input[type="password"], input:not([type])');
    });

    it('user-wait budget pause suspends and resumes device catalog timeout during TOFU', () => {
        const pauseFn = client._pauseUserWaitBudgets;
        const suspendFn = client._suspendBudgetTimers;
        const resumeFn = client._resumeBudgetTimers;
        let suspended = 0;
        let resumed = 0;
        const entry = {
            _suspendDeviceCatalogTimeout: () => { suspended++; },
            _resumeDeviceCatalogTimeout: () => { resumed++; },
        };
        const ctx = {
            terminals: { '@device/net_1': entry },
            _budgetNow: () => Date.now(),
            _suspendBudgetTimers: suspendFn,
            _resumeBudgetTimers: resumeFn,
        };
        const stop = pauseFn.call(ctx, '@device/net_1', 'trust-input');
        expect(suspended).toBe(1);
        expect(resumed).toBe(0);
        stop();
        expect(resumed).toBe(1);
    });
});
