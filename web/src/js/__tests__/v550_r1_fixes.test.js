import { describe, it, expect, beforeEach } from 'vitest';
import fs from 'node:fs';
import path from 'node:path';
import { JSDOM } from 'jsdom';

const ROOT = path.resolve(import.meta.dirname, '../../..');

function makeClassFromFragment(relPath, className = 'Frag') {
    const src = fs.readFileSync(path.join(ROOT, relPath), 'utf8');
    // eslint-disable-next-line no-new-func
    return new Function(`return class ${className} {\n${src}\n};`)();
}

describe('v5.5.0 R1 fixes & regressions', () => {
    beforeEach(() => {
        const dom = new JSDOM('<!doctype html><html><body></body></html>', { url: 'http://localhost/' });
        globalThis.window = dom.window;
        globalThis.document = dom.window.document;
        globalThis.localStorage = dom.window.localStorage;
        globalThis.requestAnimationFrame = (cb) => cb();
        globalThis.__omtTrustedHtml = (v) => v;
    });

    it('settings form stays pinned to its rendered profile and refuses fallback to A when B expires', async () => {
        const Settings = makeClassFromFragment('src/js/settings.js', 'SettingsFrag');
        const app = new Settings();
        const calls = [];
        app.t = (k, vars) => (vars && vars.message ? `${k}: ${vars.message}` : k);
        app.tHtml = (k) => k;
        app.escHtml = (s) => String(s ?? '');
        app.escAttr = (s) => String(s ?? '');
        app.setMsgTone = () => {};
        app._settingsRememberValues = () => {};
        app._runExclusiveUiAction = async (_k, _o, fn) => fn();
        app._hasPrimaryAccount = () => true;
        app._username = 'alice';
        app._role = 'user';
        app._workspaceProfiles = [
            { id: 'prof-b', name: 'Bob', username: 'bob', web_base_url: 'https://b.example', needs_sign_in: false },
        ];
        app._settingsProfileId = 'prof-b';
        app._identityRenderToken = 1;
        app.api = async (m, p, b) => {
            calls.push({ target: 'primary', m, p, b });
            return { username: 'alice', display_name: 'Alice', email: 'a@example.com' };
        };
        app._workspaceServerRequest = async (prof, m, p, b) => {
            calls.push({ target: prof.id, m, p, b });
            return { username: 'bob', display_name: 'Bob', email: 'b@example.com' };
        };

        const el = document.createElement('div');
        document.body.appendChild(el);
        await app._renderProfileSettings(el);
        expect(calls.length).toBe(1);
        expect(calls[0].target).toBe('prof-b');

        // Now B enters needs_sign_in (session expired).
        app._workspaceProfiles[0].needs_sign_in = true;
        document.getElementById('settDisplayName').value = 'Bob New';
        await app.saveProfile();

        // Must NOT fall back to primary account A!
        expect(calls.length).toBe(1);
        const msg = document.getElementById('settProfileMsg');
        expect(msg.textContent).toContain('settings_account_session_expired');
    });

    it('secondary profile linked accounts hides primary-only OAuth link & set-password controls', async () => {
        const Settings = makeClassFromFragment('src/js/settings.js', 'SettingsFrag');
        const app = new Settings();
        app.t = (k, vars) => (vars && vars.message ? `${k}: ${vars.message}` : k);
        app.tHtml = (k) => k;
        app.escHtml = (s) => String(s ?? '');
        app.escAttr = (s) => String(s ?? '');
        app._hasPrimaryAccount = () => true;
        app._username = 'alice';
        app._workspaceProfiles = [
            { id: 'prof-b', name: 'Bob', username: 'bob', web_base_url: 'https://b.example', needs_sign_in: false },
        ];
        app._settingsProfileId = 'prof-b';
        app._identityRenderToken = 1;
        app._workspaceServerRequest = async (_prof, _m, p) => {
            if (p === '/api/v1/user/oauth-links') {
                return [{ id: 'l1', provider_id: 'gh', external_username: 'bob-gh' }];
            }
            return { providers: [{ id: 'gh', display_name: 'GitHub' }, { id: 'gg', display_name: 'Google' }] };
        };

        const el = document.createElement('div');
        document.body.appendChild(el);
        await app._renderLinkedSettings(el);
        expect(el.querySelector('[data-settings-oauth-set-password]')).toBeNull();
        expect(el.querySelector('[data-link-oauth-id]')).toBeNull();
        // Unlink IS supported per-profile and stays rendered.
        expect(el.querySelector('[data-settings-unlink-oauth="l1"]')).not.toBeNull();
    });

    it('dialog preserves backup DERP cert_sha256/ip_derp/stun_port and drops deleted URLs', async () => {
        const Dialog = makeClassFromFragment('src/js/dialog.js', 'DialogFrag');
        const app = new Dialog();
        app.t = (k, vars) => (vars && vars.message ? `${k}: ${vars.message}` : k);
        app._setDirectSetupError = () => {};
        app._clearDerpProbeResult = () => {};
        app._normalizeDirectAddress = (v) => ({ addr: v, defaultedPort: false, bareHost: '' });
        app._parseDirectSmartInput = () => ({ fp: '' });
        app._shellInfo = { local_direct_devices: true, tailscale_derp: true };
        let submitted = null;
        app._hostInvoke = async (cmd, payload) => {
            if (cmd === 'local_direct_device_add') submitted = payload;
            return { id: 'local-1' };
        };
        app.closeAddClient = () => {};
        document.body.innerHTML = `
            <input id="setupDirectAddr" value="">
            <input id="setupDirectFp" value="">
            <textarea id="setupDirectPasteBox"></textarea>
            <input id="setupDirectDerpNodeKey" value="nodekey:abcdef1234567890">
            <input id="setupDirectDerpUrl" value="">
            <input id="setupDirectIpDerp" type="checkbox">
            <input id="setupDirectDerpCertSha256" value="">
            <input id="setupDirectDerpSni" value="">
        `;
        app._applyTailscaleFields({
            node_key: 'nodekey:abcdef1234567890',
            derp_servers: [
                { url: 'https://primary.example.com', ip_derp: false, stun_port: 3478 },
                { url: 'https://1.2.3.4:3443', ip_derp: true, cert_sha256: 'sha256:deadbeef', stun_port: 3479 },
            ],
        });
        await app._submitDirectDeviceForm(null);
        expect(submitted.endpoint.tailscale.derp_servers).toHaveLength(2);
        expect(submitted.endpoint.tailscale.derp_servers[1]).toMatchObject({
            url: 'https://1.2.3.4:3443',
            ip_derp: true,
            cert_sha256: 'sha256:deadbeef',
            stun_port: 3479,
        });

        // Deleting the second URL from input must NOT re-add it on submit!
        document.getElementById('setupDirectDerpUrl').value = 'https://primary.example.com';
        await app._submitDirectDeviceForm(null);
        expect(submitted.endpoint.tailscale.derp_servers).toHaveLength(1);
        expect(submitted.endpoint.tailscale.derp_servers[0].url).toBe('https://primary.example.com');
    });

    it('catalog_on_device / device-relay rename routes directly to omtc catalog instead of legacy omts hub', async () => {
        const Devices = makeClassFromFragment('src/js/devices.js', 'DevicesFrag');
        const app = new Devices();
        app._deviceT = (k) => k;
        app.allDevices = [{ id: 'dev-dedirock', name: 'dedirock', catalog_on_device: true, relay_node_id: 1 }];
        app.devices = app.allDevices;
        app.fetchAllDevices = async () => {};
        app.fetchSessions = async () => {};
        let renamed = null;
        app._renameDeviceOnOmtc = async (id, name) => { renamed = { id, name }; };
        app._postDeviceRename = async () => { throw new Error('must not call legacy omts rename'); };

        await app._submitDeviceRename('dev-dedirock', 'dedirock-new');
        expect(renamed).toEqual({ id: 'dev-dedirock', name: 'dedirock-new' });
    });

    it('syncs direct device client_os from catalog and omits redundant untrusted-device session banner', () => {
        const Sessions = makeClassFromFragment('src/js/sessions.js', 'SessionsFrag');
        const app = new Sessions();
        app._sessionT = (k) => k;
        app.escHtml = (s) => String(s ?? '');
        app.escAttr = (s) => String(s ?? '');
        app.devices = [{ id: 'win-direct', name: 'win-box', direct_endpoint: { address: '1.2.3.4:4222' } }];
        app.allDevices = app.devices;
        app.clients = [{ device_id: 'win-direct', device_name: 'win-box' }];
        let renderedDevices = 0;
        app.renderDeviceList = () => { renderedDevices += 1; };

        app._saveSyncedDeviceMeta('win-direct', { client_os: 'windows', client_version: '5.5.0' });
        expect(app.devices[0].client_os).toBe('windows');
        expect(app.clients[0].client_os).toBe('windows');
        expect(renderedDevices).toBe(1);

        // Untrusted devices banner must no longer appear in session list sidebar banners.
        app._untrustedCatalogDeviceIds = new Set(['dev-untrusted']);
        const banners = app._renderSidebarStatusBanners();
        expect(banners).toBe('');
    });

    it('preserves backup IP-DERP pin when primary DERP URL is deleted (M3)', () => {
        const Dialog = makeClassFromFragment('src/js/dialog.js', 'DialogFrag');
        const ctx = new Dialog();
        ctx._clearDerpProbeResult = () => {};
        ctx._applyTailscaleFields({
            node_key: 'nodekey:abc',
            derp_servers: [
                { url: 'https://primary.example.com', ip_derp: false },
                {
                    url: 'https://198.51.100.7:3443',
                    ip_derp: true,
                    cert_sha256: 'sha256:abcdef0123456789',
                    sni: 'derp.internal',
                },
            ],
        });
        // Deleting primary promotes the backup URL; form fields still reflect the old
        // primary if no input event synced them, yet promoted backup pin must survive.
        const promoted = ctx._buildPrimaryDerpServerSpec(
            'https://198.51.100.7:3443',
            false,
            '',
            '',
        );
        expect(promoted.ip_derp).toBe(true);
        expect(promoted.cert_sha256).toBe('sha256:abcdef0123456789');
        expect(promoted.sni).toBe('derp.internal');
    });

    it('uses wire_id (stripped of deviceId~) when naming ACP image uploads (M7)', async () => {
        const Terminal = makeClassFromFragment('src/js/terminal.js', 'TerminalFrag');
        const ctx = new Terminal();
        let uploadedName = '';
        ctx.sessions = [{ id: 'dev1~sid-42', wire_id: 'sid-42' }];
        ctx.terminals = {
            'dev1~sid-42': { ws: { readyState: 1 } },
        };
        ctx._requestPasteDir = async () => '/tmp/omt-paste';
        ctx._uploadPasteFile = async (_entry, _dir, name) => {
            uploadedName = name;
            return true;
        };
        globalThis.WebSocket = { OPEN: 1 };
        const uploadedPath = await ctx._uploadAcpAttachment('dev1~sid-42', { name: 'shot.png' });
        expect(uploadedName).toMatch(/^acp-sid-42-\d+-shot\.png$/);
        expect(uploadedPath).toBe(`/tmp/omt-paste/${uploadedName}`);
    });
});
