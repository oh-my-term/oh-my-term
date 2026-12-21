import { describe, it, expect, vi, afterEach } from 'vitest';
import { JSDOM } from 'jsdom';
import { readShellInfo } from '../shell_bridge.js';
import { fragmentClass, readSource } from './helpers/source.js';
import { sessionMethods } from './helpers/sessions.js';

const dialog = fragmentClass(readSource('js/dialog.js')).prototype;
const terminal = fragmentClass(readSource('js/terminal.js')).prototype;

describe('v5.1.0 Tailscale DERP/IP-DERP & create-session high-latency UX', () => {
    afterEach(() => {
        vi.restoreAllMocks();
        vi.unstubAllGlobals();
    });

    it('keeps the probed node pin out of TXT discovery and allows it on a single HTTPS node', async () => {
        const dom = new JSDOM(`
            <input id="setupDirectDerpUrl">
            <label class="setup-ts-checkbox-row"><input id="setupDirectIpDerp" type="checkbox"></label>
            <div class="setup-mirror-adv-grid">
                <input id="setupDirectDerpCertSha256"><input id="setupDirectDerpSni">
            </div>
            <div id="setupDirectDerpProbeResult"></div>`);
        vi.stubGlobal('document', dom.window.document);
        const app = Object.assign(Object.create(dialog), {
            t: key => key,
            _setDirectSetupError: vi.fn(),
            _hostInvoke: vi.fn().mockResolvedValue({ ok: true, cert_sha256: 'SHA256:test' }),
        });
        app._wireAddClientKeyboardAndPaste(document.body);
        const url = document.getElementById('setupDirectDerpUrl');
        const pin = document.getElementById('setupDirectDerpCertSha256');
        const result = document.getElementById('setupDirectDerpProbeResult');
        app._applyTailscaleFields({ derp_servers: [{ url: 'txt://discovery.example' }] });
        expect(pin.parentElement.hidden).toBe(true);
        await app._probeDirectDerp();
        expect(result.textContent).toContain('add_device_ts_probe_ok');
        expect(result.querySelector('button')).toBeNull();
        url.value = 'https://node.example';
        url.dispatchEvent(new dom.window.Event('input'));
        expect(pin.parentElement.hidden).toBe(false);
        await app._probeDirectDerp();
        result.querySelector('button').click();
        expect(pin.value).toBe('SHA256:test');
        url.value = 'TXT://discovery.example, https://node.example';
        url.dispatchEvent(new dom.window.Event('input'));
        expect(pin.value).toBe('');
        expect(app._buildPrimaryDerpServerSpec('TXT://discovery.example', true, 'stale', 'old'))
            .toEqual({ url: 'TXT://discovery.example', ip_derp: false });
    });

    it('shell_bridge exposes tailscale_derp capability and profile.direct.tailscale', () => {
        const ts = {
            node_key: 'nodekey:' + 'ab'.repeat(32),
            derp_servers: [{ url: 'https://1.2.3.4:3443', ip_derp: true }],
        };
        const info = readShellInfo({
            __OMT_SHELL__: {
                contract_version: 6,
                desktop_shell: true,
                ws_device_mux: true,
                tailscale_derp: true,
                profile: {
                    id: 'p_ts1',
                    name: 'ts-box',
                    color: '#000',
                    host: 'https://1.2.3.4:3443',
                    direct: {
                        ws_url: 'ws://derp.omt.invalid/' + 'ab'.repeat(32) + '/ws/device',
                        device_id: 'direct_ts_' + 'ab'.repeat(8),
                        fingerprint: '',
                        tailscale: ts,
                    },
                },
            },
        });
        expect(info.tailscale_derp).toBe(true);
        expect(info.profile.direct.tailscale).toEqual(ts);
    });

    it('parses omt_direct YAML with tailscale_derp without mixing DERP URLs or cert_sha256 into direct fields', () => {
        const ctx = {
            _parseDirectSmartInput: dialog._parseDirectSmartInput,
            _parseDirectConfigPaste: dialog._parseDirectConfigPaste,
        };
        const yaml = [
            'omt_direct:',
            '  name: china-dev-box',
            '  addresses:',
            '    - 100.64.0.12:4222',
            '    - 192.168.1.50:4222',
            '  tofu_fingerprint: deadbeef',
            '  identity_sha256: SHA256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA',
            '  tailscale_derp:',
            '    node_key: nodekey:' + '11'.repeat(32),
            '    tailscale_ip: 100.64.0.12',
            '    servers:',
            '      - url: https://203.0.113.10:3443',
            '        name: cn-ip-derp',
            '        ip_derp: true',
            '        cert_sha256: SHA256:BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB',
            '        sni: derp.internal',
            '      - url: https://derp.example.com',
        ].join('\n');

        const parsed = ctx._parseDirectConfigPaste(yaml);
        expect(parsed.isYaml).toBe(true);
        expect(parsed.name).toBe('china-dev-box');
        expect(parsed.addrs).toEqual(['100.64.0.12:4222', '192.168.1.50:4222']);
        expect(parsed.fp).toBe('SHA256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA');
        expect(parsed.tailscale).toEqual({
            node_key: 'nodekey:' + '11'.repeat(32),
            tailscale_ip: '100.64.0.12',
            derp_servers: [
                {
                    url: 'https://203.0.113.10:3443',
                    name: 'cn-ip-derp',
                    ip_derp: true,
                    cert_sha256: 'SHA256:BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB',
                    sni: 'derp.internal',
                },
                {
                    url: 'https://derp.example.com',
                    ip_derp: false,
                },
            ],
        });
    });

    it('computes pure DERP and Happy Eyeballs WS URLs and wire IDs matching Rust DirectDevice', () => {
        const ctx = {
            _directEndpointHasAddress: sessionMethods._directEndpointHasAddress,
            _canonicalNodeKeyHex: sessionMethods._canonicalNodeKeyHex,
            _directEndpointWsUrl: sessionMethods._directEndpointWsUrl,
            _directEndpointWireId: sessionMethods._directEndpointWireId,
        };
        const hexKey = '0123456789abcdef'.repeat(4);
        const pureDerp = {
            address: '0.0.0.0:0',
            fingerprint: '',
            tailscale: {
                node_key: 'nodekey:' + hexKey,
                derp_servers: [{ url: 'https://1.2.3.4:3443', ip_derp: true }],
            },
        };
        expect(ctx._directEndpointWsUrl(pureDerp)).toBe(`ws://derp.omt.invalid/${hexKey}/ws/device`);
        expect(ctx._directEndpointWireId(pureDerp)).toBe(`direct_ts_${hexKey.slice(0, 16)}`);

        const happyEyeballs = {
            address: '100.64.1.5:4222',
            fingerprint: '',
            tailscale: pureDerp.tailscale,
        };
        expect(ctx._directEndpointWsUrl(happyEyeballs)).toBe('ws://100.64.1.5:4222/ws/device');
        expect(ctx._directEndpointWireId(happyEyeballs)).toBe('direct_100_64_1_5_4222');
    });

    it('shows immediate spinner & status while createSession waits on high-latency API and cleans up afterward', async () => {
        const dom = new JSDOM(`
            <div id="newSessionModal">
                <input id="newDeviceId" value="dev1:key1">
                <input id="newName" value="slow-tab">
                <input id="newCmd" value="bash">
                <input id="newArgs" value="">
                <input id="newCwd" value="">
                <input id="newGroupName" value="">
                <input id="newDeviceSearch" value="">
                <div id="newSessionStatus" hidden><span id="newSessionStatusText"></span></div>
                <div id="newSessionError"></div>
                <button data-new-session-create>Create</button>
            </div>
            <div id="terminalArea"></div>
        `);
        vi.stubGlobal('document', dom.window.document);

        let resolveApi;
        const apiPromise = new Promise((r) => { resolveApi = r; });

        const ctx = {
            clients: [{ device_id: 'dev1', client_key: 'key1', os: 'linux' }],
            t: (k) => k,
            escHtml: (s) => String(s),
            showModalError: vi.fn(),
            _createFieldLengthError: () => null,
            _newSessionConnectionValue: (c) => `${c.device_id}:${c.client_key}`,
            _resolveNewSessionDefaults: () => ({ cmd: 'bash', args: '', cwd: '' }),
            _defaultSessionName: () => 'bash',
            _localCreateStorageWritable: async () => true,
            _registerLocalCreate: vi.fn(),
            _rememberNewSessionDevice: vi.fn(),
            _emitCdpEvent: vi.fn(),
            fetchSessions: vi.fn(async () => {}),
            connectTerminal: vi.fn(),
            closeNewSessionDialog: vi.fn(function () { this._setNewSessionCreatingUi(false); }),
            _runExclusiveUiAction: async (_key, _opts, fn) => fn(),
            api: vi.fn(() => apiPromise),
            _setNewSessionCreatingUi: dialog._setNewSessionCreatingUi,
            _newSessionTrustState: dialog._newSessionTrustState,
            createSession: dialog.createSession,
        };

        const btn = dom.window.document.querySelector('[data-new-session-create]');
        const run = ctx.createSession(btn);

        // Wait one microtask for pre-flight storage check to resolve and reach api()
        await new Promise((r) => setTimeout(r, 0));

        expect(btn.disabled).toBe(true);
        expect(btn.getAttribute('aria-busy')).toBe('true');
        expect(btn.classList.contains('is-loading')).toBe(true);
        expect(dom.window.document.getElementById('newName').disabled).toBe(true);
        expect(dom.window.document.getElementById('newSessionStatus').hidden).toBe(false);
        expect(dom.window.document.getElementById('newSessionStatusText').textContent).toBe('session_creating_request');

        resolveApi({ id: 'sess-slow-1', name: 'slow-tab', status: 'starting' });
        await run;

        expect(btn.disabled).toBe(false);
        expect(btn.getAttribute('aria-busy')).toBeNull();
        expect(btn.textContent).toBe('Create');
        expect(dom.window.document.getElementById('newName').disabled).toBe(false);
        expect(dom.window.document.getElementById('newSessionStatus').hidden).toBe(true);
        expect(ctx.connectTerminal).toHaveBeenCalledWith('sess-slow-1');
    });

    it('quick-create shows immediate busy toast, prevents duplicate concurrent requests, and dismisses toast on completion', async () => {
        vi.stubGlobal('document', { getElementById: () => null });
        let resolveCreate;
        const createPromise = new Promise((r) => { resolveCreate = r; });
        const dismissToast = vi.fn();

        const ctx = Object.assign(Object.create(sessionMethods), {
            sessions: [{ id: 's1', device_id: 'dev1' }],
            devices: [{ id: 'dev1', name: 'tokyo-vps' }],
            clients: [{ device_id: 'dev1', client_key: 'k1', os: 'linux' }],
            hideContextMenu: vi.fn(),
            showToast: vi.fn(() => dismissToast),
            showMessage: vi.fn(),
            fetchClients: vi.fn(async () => {}),
            fetchSessions: vi.fn(async () => {}),
            connectTerminal: vi.fn(),
            _sessionT: (k, v) => (v?.name ? `${k}:${v.name}` : k),
            _preferredNewSessionConnectionValue: () => 'dev1:k1',
            _newSessionConnectionValue: (c) => `${c.device_id}:${c.client_key}`,
            _resolveNewSessionDefaults: () => ({ cmd: 'bash', args: '', cwd: '' }),
            _defaultSessionName: () => 'bash',
            _localCreateStorageWritable: async () => true,
            _registerLocalCreate: vi.fn(),
            _rememberNewSessionDevice: vi.fn(),
            api: vi.fn(() => createPromise),
        });

        const first = ctx.createSessionOnDeviceOf('s1');
        // Second rapid click while first is in flight must be ignored
        const second = ctx.createSessionOnDeviceOf('s1');
        await second;

        expect(ctx.showToast).toHaveBeenCalledOnce();
        expect(ctx.showToast.mock.calls[0][0]).toBe('session_quick_creating:tokyo-vps');

        await new Promise((r) => setTimeout(r, 0));
        expect(ctx.api).toHaveBeenCalledOnce();

        resolveCreate({ id: 's2', name: 'bash', status: 'starting' });
        await first;

        expect(dismissToast).toHaveBeenCalled();
        expect(ctx.connectTerminal).toHaveBeenCalledWith('s2');
    });

    it('slices full omtc tailscale status output from omt_direct: so header DERP URL/cert never pollute direct fields', () => {
        const ctx = {
            _parseDirectSmartInput: dialog._parseDirectSmartInput,
            _parseDirectConfigPaste: dialog._parseDirectConfigPaste,
        };
        const output = [
            'local tailscale IPs: (none detected)',
            'DERP node_key: nodekey:' + '11'.repeat(32),
            'DERP servers (1):',
            '  - https://192.0.2.1:8443 [IP-DERP, cert_sha256=SHA256:' + 'A'.repeat(43) + ']',
            '',
            '# Paste into omta (+ Device -> Direct / Tailscale):',
            'omt_direct:',
            '  name: demo-derp-only',
            '  addresses: []',
            '  identity_sha256: SHA256:' + 'B'.repeat(43),
            '  tailscale_derp:',
            '    node_key: nodekey:' + '11'.repeat(32),
            '    servers:',
            '      - url: https://192.0.2.1:8443',
            '        ip_derp: true',
        ].join('\n');
        const parsed = ctx._parseDirectConfigPaste(output);
        expect(parsed.addr).toBe('');
        expect(parsed.addrs).toEqual([]);
        expect(parsed.fp).toBe('SHA256:' + 'B'.repeat(43));
        expect(parsed.tailscale?.derp_servers).toHaveLength(1);
        expect(parsed.tailscale?.derp_servers[0].url).toBe('https://192.0.2.1:8443');
    });

    it('locks device switching while createSession modal is in-flight', () => {
        const dom = new JSDOM(`
            <div id="newSessionModal" class="is-creating">
                <input id="newDeviceId" value="dev1:key1">
                <div id="newConnectionList" class="ns-conn-list">
                    <div class="conn-item selected" data-val="dev1:key1"></div>
                    <div class="conn-item" data-val="dev2:key2"></div>
                </div>
            </div>
        `);
        vi.stubGlobal('document', dom.window.document);
        const ctx = {
            _applyNewSessionDeviceDefaults: vi.fn(),
            _toggleNewSessionDeviceDetails: vi.fn(),
            selectConnection: dialog.selectConnection,
        };
        const items = dom.window.document.querySelectorAll('.conn-item');
        ctx.selectConnection(items[1]);
        expect(dom.window.document.getElementById('newDeviceId').value).toBe('dev1:key1');
        expect(ctx._applyNewSessionDeviceDefaults).not.toHaveBeenCalled();
    });

    it('preserves quoted or post-tailscale identity_sha256, host_header/cert_name/ipv4/ipv6, and flags invalid explicit fingerprint', () => {
        const ctx = {
            _parseDirectSmartInput: dialog._parseDirectSmartInput,
            _parseDirectConfigPaste: dialog._parseDirectConfigPaste,
            _buildPrimaryDerpServerSpec: dialog._buildPrimaryDerpServerSpec,
        };
        const yaml = [
            'omt_direct:',
            '  name: edge-box',
            '  addresses: []',
            '  tailscale_derp:',
            '    node_key: nodekey:' + '22'.repeat(32),
            '    servers:',
            '      - url: https://198.51.100.10:8443',
            '        name: edge-node',
            '        sni: edge.example.com',
            '        host_header: edge.example.com:8443',
            '        cert_name: derp.internal.example.com',
            '        ipv4: 198.51.100.10',
            '        ipv6: none',
            '  identity_sha256: "SHA256:' + 'C'.repeat(43) + '"',
        ].join('\n');
        const parsed = ctx._parseDirectConfigPaste(yaml);
        expect(parsed.fp).toBe('SHA256:' + 'C'.repeat(43));
        expect(parsed.fpInvalid).toBe(false);
        expect(parsed.tailscale?.derp_servers[0]).toMatchObject({
            url: 'https://198.51.100.10:8443',
            name: 'edge-node',
            sni: 'edge.example.com',
            host_header: 'edge.example.com:8443',
            cert_name: 'derp.internal.example.com',
            ipv4: '198.51.100.10',
            ipv6: 'none',
        });

        ctx._directPrimaryDerpMeta = { ...parsed.tailscale.derp_servers[0] };
        const built = ctx._buildPrimaryDerpServerSpec('https://198.51.100.10:8443', false, '', 'edge.example.com');
        expect(built.host_header).toBe('edge.example.com:8443');
        expect(built.cert_name).toBe('derp.internal.example.com');
        expect(built.ipv4).toBe('198.51.100.10');
        expect(built.ipv6).toBe('none');

        const badYaml = 'omt_direct:\n  name: bad\n  addresses:\n    - 10.0.0.1:4222\n  identity_sha256: "not-a-valid-fp"\n';
        const badParsed = ctx._parseDirectConfigPaste(badYaml);
        expect(badParsed.fpInvalid).toBe(true);
        expect(badParsed.fp).toBe('not-a-valid-fp');
    });

    it('stale createSession POST response does not lock a newly reopened dialog', async () => {
        const dom = new JSDOM(`
            <div id="newSessionModal">
                <input id="newDeviceId" value="dev1:key1">
                <input id="newName" value="stale-tab">
                <input id="newCmd" value="bash">
                <input id="newArgs" value="">
                <input id="newCwd" value="">
                <input id="newGroupName" value="">
                <input id="newDeviceSearch" value="">
                <div id="newSessionStatus" hidden><span id="newSessionStatusText"></span></div>
                <div id="newSessionError"></div>
                <button data-new-session-create>Create</button>
            </div>
            <div id="terminalArea"></div>
        `);
        vi.stubGlobal('document', dom.window.document);

        let resolveApi;
        const apiPromise = new Promise((r) => { resolveApi = r; });

        const ctx = {
            _newSessionDialogGen: 1,
            clients: [{ device_id: 'dev1', client_key: 'key1', os: 'linux' }],
            t: (k) => k,
            showModalError: vi.fn(),
            _createFieldLengthError: () => null,
            _newSessionConnectionValue: (c) => `${c.device_id}:${c.client_key}`,
            _resolveNewSessionDefaults: () => ({ cmd: 'bash', args: '', cwd: '' }),
            _defaultSessionName: () => 'bash',
            _localCreateStorageWritable: async () => true,
            _registerLocalCreate: vi.fn(),
            _rememberNewSessionDevice: vi.fn(),
            _emitCdpEvent: vi.fn(),
            fetchSessions: vi.fn(async () => {}),
            connectTerminal: vi.fn(),
            closeNewSessionDialog: vi.fn(),
            _runExclusiveUiAction: async (_key, _opts, fn) => fn(),
            api: vi.fn(() => apiPromise),
            _setNewSessionCreatingUi: dialog._setNewSessionCreatingUi,
            _newSessionTrustState: dialog._newSessionTrustState,
            createSession: dialog.createSession,
        };

        const btn = dom.window.document.querySelector('[data-new-session-create]');
        const run = ctx.createSession(btn);
        await new Promise((r) => setTimeout(r, 0));

        // User closes dialog and reopens a fresh one while old POST is still in flight.
        ctx._newSessionDialogGen = 2;
        ctx._setNewSessionCreatingUi(false);
        expect(btn.disabled).toBe(false);

        resolveApi({ id: 'sess-stale-1', name: 'stale-tab', status: 'starting' });
        await run;

        // Reopened dialog must stay unlocked, while local create intent is still registered.
        expect(btn.disabled).toBe(false);
        expect(dom.window.document.getElementById('newName').disabled).toBe(false);
        expect(dom.window.document.getElementById('newSessionStatus').hidden).toBe(true);
        expect(ctx._registerLocalCreate).toHaveBeenCalledWith('sess-stale-1', expect.objectContaining({ deviceId: 'dev1' }));
    });

    it('arms 32s loading timeout on first open for DERP sessions even before entry.deviceViewerTarget is populated', () => {
        const ctx = {
            _sessionLoadingTimeoutMs: 15000,
            _budgetNow: () => 1000,
            sessions: [{ id: 's-derp', device_id: 'dev-derp' }],
            terminals: {
                's-derp': {
                    deviceViewerTarget: null,
                    sessionLoading: { active: true, timedOut: false, timeoutTimer: null, timeoutDeadline: 0 },
                },
            },
            _deviceViewerTarget: (devId) => (devId === 'dev-derp' ? { derp: true } : null),
            _armSessionLoadingTimeout: terminal._armSessionLoadingTimeout,
        };
        ctx._armSessionLoadingTimeout('s-derp');
        expect(ctx.terminals['s-derp'].sessionLoading.timeoutDeadline).toBe(33000);
        clearTimeout(ctx.terminals['s-derp'].sessionLoading.timeoutTimer);
    });
});
