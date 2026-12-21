import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { readSource } from './helpers/source.js';
import { JSDOM } from 'jsdom';

const settingsSource = readSource('js/settings.js');

const PUBKEY = 'ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA browser';

function makeApp() {
    const src = `
        class SettingsApp {
            constructor() {
                this.cryptoReady = true;
                this._identity = { publicKey: ${JSON.stringify(PUBKEY)} };
                this._getClientName = () => '';
                this._identityPublicKeyWithClientName = () => (this._identity && this._identity.publicKey) || '';
                this._isIdentityEncrypted = vi.fn(() => false);
                this._loadIdentity = vi.fn();
                this.t = (key) => ({
                    settings_identity_ready: 'Ready',
                    settings_identity_unprotected: 'unprotected',
                    settings_identity_password_protected: 'password protected',
                    settings_identity_public_key: 'Public key',
                    settings_identity_public_key_qr: 'Public key QR',
                    settings_identity_delete: 'Delete identity',
                    copy: 'Copy',
                    copied: 'Copied',
                }[key] || key);
                this.tHtml = this.t;
                this.escHtml = (s) => String(s).replace(/[&<>"]/g, c => ({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;'}[c]));
                this.escAttr = this.escHtml;
            }
            ${settingsSource}
        }
        return new SettingsApp();
    `;
    return new Function('vi', src)(vi);
}

describe('Settings E2E Identity public-key QR', () => {
    let dom;
    let app;

    beforeEach(() => {
        dom = new JSDOM('<!doctype html><html><body><div id="settingsContent"></div></body></html>', {
            url: 'https://example.com',
        });
        globalThis.window = dom.window;
        globalThis.document = dom.window.document;
        globalThis.localStorage = dom.window.localStorage;
        globalThis.__omtAuthorizePubkey = {
            renderAuthorizePubkeyQrSvg: vi.fn(() => '<svg data-testid="identity-pubkey-qr"></svg>'),
        };
        localStorage.setItem('omt_identity', JSON.stringify({ public_key: PUBKEY }));
        app = makeApp();
        globalThis.app = app;
    });

    afterEach(() => {
        vi.restoreAllMocks();
        delete globalThis.window;
        delete globalThis.document;
        delete globalThis.localStorage;
        delete globalThis.__omtAuthorizePubkey;
        delete globalThis.app;
    });

    it('renders a QR code for the unlocked browser identity public key', () => {
        const el = document.getElementById('settingsContent');

        app._renderIdentitySettings(el);

        const qr = el.querySelector('[data-identity-pubkey-qr]');
        expect(qr).not.toBeNull();
        expect(qr.textContent).toContain('Public key QR');
        expect(qr.innerHTML).toContain('<svg');
        expect(globalThis.__omtAuthorizePubkey.renderAuthorizePubkeyQrSvg).toHaveBeenCalledWith(PUBKEY, expect.any(Object));
        expect(el.querySelector('#identityPubkey').textContent).toBe(PUBKEY);
    });
});
