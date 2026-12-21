import { afterEach, describe, expect, it, vi } from 'vitest';
import { fragmentClass, readSource } from './helpers/source.js';
import { JSDOM } from 'jsdom';

const devicesSrc = readSource('js/devices.js');
const i18nSrc = readSource('js/i18n.js');

function loadApp() {
    const harnessSrc = `
        class Harness {
            constructor() {
                this.allDevices = [];
            }
            // devices.js hides its context menu through the shared menu-anchor
            // helpers (group-bar batch); this harness never reaches them.
            _setMenuAnchor() {}
            _clearMenuAnchor() {}
            escHtml(s) {
                if (s == null) return '';
                const d = document.createElement('div');
                d.textContent = String(s);
                return d.innerHTML;
            }
            escAttr(s) {
                if (s == null) return '';
                return String(s)
                    .replace(/&/g, '&amp;')
                    .replace(/"/g, '&quot;')
                    .replace(/'/g, '&#39;')
                    .replace(/</g, '&lt;')
                    .replace(/>/g, '&gt;');
            }
            jsArg(s) {
                return this.escAttr(JSON.stringify(String(s ?? '')));
            }
            ${devicesSrc}
        }
        return new Harness();
    `;
    return new Function(harnessSrc)();
}

function setupDom(html = '<!DOCTYPE html><body><input id="deviceSearchInput"><div id="deviceList"></div></body>') {
    const dom = new JSDOM(html);
    vi.stubGlobal('window', dom.window);
    vi.stubGlobal('document', dom.window.document);
    return dom;
}

function runInlineHandler(button, app) {
    // Inline handlers are gone (CSP data-act rework): execute the same
    // intent through the delegated registry the page installs.
    const act = button.getAttribute('data-act');
    expect(act).toBeTruthy();
    const handler = app._dataActDevices().click[act];
    expect(handler).toBeTruthy();
    handler(button, { stopPropagation: vi.fn() });
}

function makeAuthorizeHarness(response) {
    vi.stubGlobal('window', {
        __omtAuthorizePubkey: {
            buildAuthorizePubkeyIntent: vi.fn(async () => 'intent'),
        },
    });
    const app = loadApp();
    app._Proto = {};
    app._showAuthorizePubkeyModal = vi.fn(async () => ({
        targetPubkey: 'ssh-ed25519 AAAA...',
        fingerprint: 'SHA256:parsed',
    }));
    app._captureDeviceIdentity = vi.fn(async () => null);
    app._getIdentityPublicKeySSH = vi.fn(async () => 'ssh-ed25519 AAAAidentity');
    app._connectionPublicKey = vi.fn(() => ({ algorithm: 1, raw: new Uint8Array(32) }));
    app._signWithIdentity = vi.fn(async () => new Uint8Array([4, 5, 6]));
    app.api = vi.fn(async () => response);
    app.showMessage = vi.fn(async () => {});
    return app;
}

afterEach(() => {
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
    delete globalThis.__omtDeviceXss;
});

describe('device-card browser pubkey authorization UI', () => {
    it('exposes authorize-pubkey methods on the TerminalApp prototype', () => {
        expect(devicesSrc).toMatch(/async authorizePubkeyForDevice\s*\(/);
        expect(devicesSrc).toMatch(/_showAuthorizePubkeyModal\s*\(/);
    });

    it('builds a signed authorize-pubkey intent and posts it to the omts endpoint', () => {
        expect(devicesSrc).toContain('window.__omtAuthorizePubkey');
        expect(devicesSrc).toContain('parseAuthorizePubkeyPayload');
        expect(devicesSrc).toContain('buildAuthorizePubkeyIntent');
        expect(devicesSrc).toContain('targetPubkey');
        expect(devicesSrc).toContain('parsed.targetPubkey');
        expect(devicesSrc).not.toContain('parsed.publicKey');
        expect(devicesSrc).toContain('_getIdentityPublicKeySSH');
        expect(devicesSrc).toContain('_connectionPublicKey');
        expect(devicesSrc).toContain('_signWithIdentity');
        expect(devicesSrc).toContain("this.api('POST', '/api/v1/user/devices/' + encodeURIComponent(deviceId) + '/authorize-pubkey'");
        expect(devicesSrc).toContain('intent_b64');
    });

    it('supports text paste, QR image, and pubkey file input paths', () => {
        expect(devicesSrc).toContain('authorize_pubkey_text_tab');
        expect(devicesSrc).toContain('authorize_pubkey_scan_tab');
        expect(devicesSrc).toContain('authorize_pubkey_file_tab');
        expect(devicesSrc).toContain('accept="image/*"');
        expect(devicesSrc).toContain('BarcodeDetector');
        expect(devicesSrc).toContain('decodeQrFromImageData');
        expect(devicesSrc).toContain('authorize_pubkey_fingerprint');
    });

    it('defines localized strings for the authorize-pubkey flow', () => {
        [
            'device_action_authorize_pubkey',
            'authorize_pubkey_title',
            'authorize_pubkey_modal_title',
            'authorize_pubkey_modal_body',
            'authorize_pubkey_text_tab',
            'authorize_pubkey_scan_tab',
            'authorize_pubkey_file_tab',
            'authorize_pubkey_placeholder',
            'authorize_pubkey_select_image',
            'authorize_pubkey_select_file',
            'authorize_pubkey_confirm',
            'authorize_pubkey_success',
            'authorize_pubkey_already',
            'authorize_pubkey_failed',
            'authorize_pubkey_fingerprint',
            'authorize_pubkey_warning',
        ].forEach(key => {
            expect(i18nSrc).toContain(key);
        });
    });

    it('keeps device display names as data when executing context-menu handlers', () => {
        setupDom('<!DOCTYPE html><body><input id="deviceSearchInput"><div id="deviceList"></div>'
            + '<div id="deviceContextMenu"></div><div id="deviceMoveGroupMenu"></div><div id="deviceGroupContextMenu"></div></body>');
        const app = loadApp();
        // sessions.js is not part of this harness; the device menu closes it.
        app.hideContextMenu = () => {};
        const displayName = "x');globalThis.__omtDeviceXss=1;//";
        app.allDevices = [{
            id: 'dev-1',
            name: displayName,
            status: 'active',
            connected: true,
            client_version: '3.38.2',
        }];

        app.renderDeviceList();
        app.showDeviceContextMenu('dev-1', 10, 10);

        const menu = document.getElementById('deviceContextMenu');
        expect(menu.style.display).toBe('block');
        const mockApp = {
            allDevices: app.allDevices,
            _deviceContextId: 'dev-1',
            hideDeviceContextMenu: vi.fn(),
            renameDevice: vi.fn(),
            authorizePubkeyForDevice: vi.fn(),
            deleteDevice: vi.fn(),
            revokeDevice: vi.fn(),
        };
        // Borrow the real registrar (and the name helpers it calls) so the
        // table's `this` binds to mockApp.
        mockApp._dataActDevices = app._dataActDevices;
        mockApp._deviceT = app._deviceT;
        mockApp._deviceSignedState = app._deviceSignedState;
        mockApp._deviceDisplayNameOf = app._deviceDisplayNameOf;
        mockApp._deviceContextDevice = function () {
            return this.allDevices.find(d => d.id === this._deviceContextId) || null;
        };
        [
            { act: 'ctx-device-rename', method: 'renameDevice' },
            { act: 'ctx-device-authorize', method: 'authorizePubkeyForDevice' },
            { act: 'ctx-device-delete', method: 'deleteDevice' },
        ].forEach(({ act, method }) => {
            delete globalThis.__omtDeviceXss;
            const item = menu.querySelector(`[data-act="${act}"]`);
            expect(item).toBeTruthy();
            // The display name travels as escaped DATA, never as code.
            expect(item.getAttribute('data-act')).toBe(act);
            expect(app.allDevices[0].name).toContain('__omtDeviceXss');

            runInlineHandler(item, mockApp);

            expect(globalThis.__omtDeviceXss).toBeUndefined();
            expect(mockApp[method]).toHaveBeenLastCalledWith('dev-1', displayName);
        });
    });

    it('renders the authorize-pubkey modal with the new title and explanatory copy', async () => {
        setupDom('<!DOCTYPE html><body></body>');
        const app = loadApp();

        const modalPromise = app._showAuthorizePubkeyModal('dev-1', 'Device One');

        const title = document.getElementById('authorizePubkeyTitle').textContent;
        expect(title).toContain('Device One');
        expect(title).toMatch(/(?:authorize|public|pub).*key/i);
        expect(document.querySelector('.authorize-pubkey-device').textContent).toBe('dev-1');
        const explainer = document.querySelector('.authorize-pubkey-explainer').textContent;
        expect(explainer).toContain('authorized_keys');
        expect(explainer).toMatch(/Only (?:authorize|add) keys you trust\./);

        document.getElementById('authorizePubkeyCancel').click();
        await expect(modalPromise).resolves.toBeNull();
    });

    it('does not show success when the authorize-pubkey API returns no response after auth redirect', async () => {
        const app = makeAuthorizeHarness(undefined);

        await app.authorizePubkeyForDevice('dev-1', 'Device One');

        expect(app.api).toHaveBeenCalledWith(
            'POST',
            '/api/v1/user/devices/dev-1/authorize-pubkey',
            { intent_b64: 'intent' },
        );
        expect(app.showMessage).not.toHaveBeenCalled();
    });

    it('shows the already-authorized message for omts already_authorized responses', async () => {
        const app = makeAuthorizeHarness({
            status: 'already_authorized',
            already_present: true,
            fingerprint: 'SHA256:omts',
        });

        await app.authorizePubkeyForDevice('dev-1', 'Device One');

        expect(app.showMessage).toHaveBeenCalledWith(
            expect.stringContaining('Device One'),
            expect.stringContaining('already authorized'),
            'success',
        );
    });

    it('signs the wire ID and sends the authorization through the device account', async () => {
        const app = makeAuthorizeHarness({});
        const device = { id: 'acct~dev-1', wire_id: 'dev-1', profile_id: 'acct', catalog_on_device: true };
        app.allDevices = [device];
        app._workspaceProfiles = [{ id: 'acct' }];
        app._hostInvoke = vi.fn(async () => ({ status: 200, data: { status: 'authorized' } }));
        const sessions = fragmentClass(readSource('js/sessions.js')).prototype;
        app._workspaceServerRequest = sessions._workspaceServerRequest;
        const fallback = vi.fn();
        app.api = (...args) => sessions._workspaceApi.call(app, ...args, fallback);
        await app.authorizePubkeyForDevice(device.id, 'Device One');
        expect(app._captureDeviceIdentity).toHaveBeenCalledWith(device.id, expect.anything());
        expect(window.__omtAuthorizePubkey.buildAuthorizePubkeyIntent)
            .toHaveBeenCalledWith(expect.objectContaining({ deviceId: device.wire_id }));
        expect(app._hostInvoke).toHaveBeenCalledWith('profile_workspace_request', {
            profileId: 'acct', method: 'POST', path: '/api/v1/user/devices/dev-1/authorize-pubkey',
            body: { intent_b64: 'intent' },
        });
        expect(fallback).not.toHaveBeenCalled();
    });

    it('includes omtc warnings in the authorize-pubkey success message', async () => {
        const app = makeAuthorizeHarness({
            status: 'authorized',
            fingerprint: 'SHA256:omts',
            warning: 'loose permissions',
        });

        await app.authorizePubkeyForDevice('dev-1', 'Device One');

        expect(app.showMessage).toHaveBeenCalledWith(
            expect.stringContaining('Device One'),
            expect.stringMatching(/(?:Authorized|public key authorized).*SHA256:omts/i),
            'success',
        );
        expect(app.showMessage.mock.calls[0][1]).toContain('Warning: loose permissions');
    });

    it('ignores stale async file reads after a newer pubkey input is parsed', async () => {
        const dom = setupDom('<!DOCTYPE html><body></body>');
        window.__omtAuthorizePubkey = {
            parseAuthorizePubkeyPayload: vi.fn(payload => ({
                targetPubkey: `ssh-ed25519 ${payload}`,
                fingerprint: `SHA256:${payload}`,
            })),
        };
        const app = loadApp();
        let resolveOldFile;
        const oldFileRead = new Promise(resolve => {
            resolveOldFile = resolve;
        });
        app._readAuthorizePubkeyTextFile = vi.fn(file => {
            return file && file.name === 'old.pub' ? oldFileRead : Promise.resolve('new');
        });

        const modalPromise = app._showAuthorizePubkeyModal('dev-1', 'Device One');
        const fileInput = document.querySelector('#authorizePubkeyFile');
        Object.defineProperty(fileInput, 'files', {
            value: [new dom.window.File(['old'], 'old.pub', { type: 'text/plain' })],
            configurable: true,
        });
        fileInput.dispatchEvent(new dom.window.Event('change', { bubbles: true }));
        await Promise.resolve();

        const textInput = document.querySelector('#authorizePubkeyText');
        textInput.value = 'new';
        textInput.dispatchEvent(new dom.window.Event('input', { bubbles: true }));
        expect(document.querySelector('#authorizePubkeyPreview').textContent).toContain('SHA256:new');

        resolveOldFile('old');
        await oldFileRead;
        await new Promise(resolve => setTimeout(resolve, 0));

        expect(document.querySelector('#authorizePubkeyPreview').textContent).toContain('SHA256:new');
        expect(document.querySelector('#authorizePubkeyPreview').textContent).not.toContain('SHA256:old');

        document.querySelector('#authorizePubkeyCancel').click();
        await expect(modalPromise).resolves.toBeNull();
    });
});
