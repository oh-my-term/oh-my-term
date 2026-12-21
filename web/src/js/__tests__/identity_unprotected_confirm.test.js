// @vitest-environment jsdom
// A1 (2026-09-18 audit): minting an UNENCRYPTED identity is one tap away
// and the key equals the authorized_keys entry. Both entry points (the
// first-run setup dialog and the settings identity panel) must pass an
// informed-consent gate: warning copy, an explicit acknowledgement
// checkbox, Continue disabled until ticked, and Cancel minting nothing.

import { describe, it, expect, vi, beforeEach } from 'vitest';
import { readSource } from './helpers/source.js';

const dialogSrc = readSource('js/dialog.js');
const settingsSrc = readSource('js/settings.js');

function loadApp(which) {
    globalThis.window = globalThis;
    const src = `
        class Harness {
            constructor() {
                this.t = (k) => ({ identity_unprotected_title: 'TITLE', identity_unprotected_body: 'BODY',
                                   identity_unprotected_ack: 'ACK', identity_unprotected_continue: 'GO',
                                   cancel: 'CANCEL', add_device_key_generating: 'GEN', add_device_key_failed: 'FAILED',
                                   settings_identity_generating: 'GEN', settings_identity_failed: 'FAILED' }[k] || k);
                this.created = [];
                this.exclusiveRan = false;
            }
            escHtml(s) { return String(s).replace(/[&<>"]/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;' }[c])); }
            _runExclusiveUiAction(tag, opts, fn) { this.exclusiveRan = true; return fn(); }
            _browserIdentityVersion() { return this.identityVersion || 'current'; }
            async _createIdentity(name) { this.created.push(name); }
            _identityPublicKeyWithClientName() { return 'pub'; }
            _setupGenerateToken() { this.done = true; }
            settingsTab() { this.tabbed = true; }
            ${dialogSrc}
            ${which === 'settings' ? settingsSrc : ''}
        }
        return new Harness();
    `;
    const app = new Function(src)();
    // dialogSrc's class-body _setupGenerateToken overwrites the harness
    // stub above (later definitions win in a class body) and runs the setup
    // wizard on the bare DOM as a fire-and-forget — its TypeError surfaces
    // as an unhandled rejection. Shadow it per-instance: this suite covers
    // the consent gate, not the wizard that follows it.
    app._setupGenerateToken = () => { app.done = true; };
    return app;
}

function setupDom(which) {
    document.body.innerHTML = which === 'dialog'
        ? '<input id="setupKeyName" value="rig@browser"><div id="setupKeyMsg"></div><div id="setupKeyWarning"></div><div><div id="setupPubkey"></div></div>'
        : '<input id="identityName" value="rig@browser">'
          + '<input id="identityProtect" type="checkbox"><input id="identityPw"><input id="identityPwConfirm"><div id="identityMsg"></div>';
}

describe('unprotected identity informed-consent gate (A1)', () => {
    beforeEach(() => { document.body.innerHTML = ''; });

    it('Continue stays disabled until the risk acknowledgement is ticked', async () => {
        const app = loadApp('gate');
        const p = app._confirmUnprotectedIdentity();
        const cont = document.querySelector('[data-identity-unprotected-continue]');
        const ack = document.querySelector('[data-identity-unprotected-ack]');
        expect(cont.disabled).toBe(true);
        ack.click();
        expect(cont.disabled).toBe(false);
        cont.click();
        await expect(p).resolves.toBe(true);
    });

    it('Cancel / outside click resolves false without minting', async () => {
        const app = loadApp('gate');
        const p = app._confirmUnprotectedIdentity();
        document.querySelector('[data-identity-unprotected-cancel]').click();
        await expect(p).resolves.toBe(false);
        const p2 = app._confirmUnprotectedIdentity();
        document.querySelector('.modal-overlay').dispatchEvent(
            new MouseEvent('click', { bubbles: true }));
        await expect(p2).resolves.toBe(false);
    });

    it('setup dialog: no identity minted when the user cancels the gate', async () => {
        setupDom('dialog');
        const app = loadApp('dialog');
        const pending = app._setupQuickCreate(null);
        await new Promise((r) => setTimeout(r, 0));
        document.querySelector('[data-identity-unprotected-cancel]').click();
        await pending;
        expect(app.created).toEqual([]);
        expect(app.exclusiveRan).toBe(false);
    });

    it('setup dialog: acknowledged consent proceeds to create the identity', async () => {
        setupDom('dialog');
        const app = loadApp('dialog');
        const pending = app._setupQuickCreate(null);
        await new Promise((r) => setTimeout(r, 0));
        document.querySelector('[data-identity-unprotected-ack]').click();
        document.querySelector('[data-identity-unprotected-continue]').click();
        await pending;
        expect(app.created).toEqual(['rig@browser']);
        // The generating message was shown (the flow ran past the gate).
        expect(document.getElementById('setupKeyMsg').textContent).toBe('GEN');
    });

    it('setup dialog: a reset while consent is pending prevents stale creation', async () => {
        setupDom('dialog');
        const app = loadApp('dialog');
        const pending = app._setupQuickCreate(null);
        app.identityVersion = 'reset';
        document.querySelector('[data-identity-unprotected-ack]').click();
        document.querySelector('[data-identity-unprotected-continue]').click();
        await pending;
        expect(app.created).toEqual([]);
        expect(app.exclusiveRan).toBe(false);
    });

    it('settings identity panel: unprotected branch gated, protected branch not', async () => {
        setupDom('settings');
        const app = loadApp('settings');
        // Unprotected: gate refused → nothing minted.
        const refused = app._identityCreate(null);
        await new Promise((r) => setTimeout(r, 0));
        document.querySelector('[data-identity-unprotected-cancel]').click();
        await refused;
        expect(app.created).toEqual([]);
        // Unprotected with consent → minted.
        const allowed = app._identityCreate(null);
        await new Promise((r) => setTimeout(r, 0));
        document.querySelector('[data-identity-unprotected-ack]').click();
        document.querySelector('[data-identity-unprotected-continue]').click();
        await allowed;
        expect(app.created).toEqual(['rig@browser']);
        // Protected branch takes its own path (password validation), no gate.
        setupDom('settings');
        document.getElementById('identityProtect').checked = true;
        const prot = app._identityCreate(null);
        await prot;
        expect(document.querySelector('[data-identity-unprotected-ack]')).toBeNull();
        expect(app.created).toEqual(['rig@browser']);
    });
});

describe('first-run protection prompt gate (A1)', () => {
    const cryptoSrc = readSource('js/crypto.js');
    function loadCryptoApp() {
        globalThis.window = globalThis;
        const src = `
            class Harness {
                constructor() { this.t = (k) => ({ identity_unprotected_body: 'BODY', identity_unprotected_ack: 'ACK',
                    identity_protect_title: 'T', identity_protect_intro: 'I', identity_protect_password: 'P',
                    identity_protect_password_confirm: 'P2', identity_protect_skip: 'SKIP', identity_protect_set: 'SET',
                    identity_protect_required: 'REQ', identity_protect_mismatch: 'MIS' }[k] || k); }
                tHtml(k) { return this.t(k); }
                ${cryptoSrc}
            }
            return new Harness();
        `;
        return new Function(src)();
    }

    it('skip stays disabled until the risk acknowledgement is ticked', async () => {
        const app = loadCryptoApp();
        const p = app._promptIdentityProtection();
        const skip = document.getElementById('_identityProtectSkip');
        expect(skip.disabled).toBe(true);
        document.getElementById('_identityProtectAck').click();
        expect(skip.disabled).toBe(false);
        skip.click();
        await expect(p).resolves.toEqual({ action: 'skip', algorithm: 'p384' });
    });
});
