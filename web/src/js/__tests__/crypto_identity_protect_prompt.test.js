// @vitest-environment jsdom
// First-run identity protection prompt (R13e): creating the very first
// browser identity must be an explicit choice — passphrase-protected or a
// plainly-labeled unencrypted skip — instead of a silent plaintext default.
import { describe, expect, it, beforeEach, vi } from 'vitest';
import { readSource } from './helpers/source.js';

const cryptoSrc = readSource('js/crypto.js');

function loadHarness() {
    globalThis.window = globalThis;
    const src = `
        class Harness {
            constructor() {
                this._isTauri = false;
                this._nativeIdentityBridge = false;
                this._identity = null;
            }
            t(key) { return key; }
            tHtml(key) { return key; }
            ${cryptoSrc}
        }
        return new Harness();
    `;
    const app = new Function(src)();
    app._createIdentity = vi.fn(async () => {});
    app._createProtectedIdentity = vi.fn(async () => {});
    app._loadIdentity = vi.fn(() => true);
    app._unlockIdentity = vi.fn(async () => {});
    return app;
}

function modal() {
    return document.querySelector('.modal-overlay.identity-protect-modal, .identity-protect-modal');
}

function ackRisk() {
    // A1 gate: the skip button stays disabled until this is ticked.
    const c = document.querySelector('.identity-protect-modal #_identityProtectAck');
    expect(c, 'risk ack checkbox').toBeTruthy();
    c.click();
}

function click(label) {
    // Resolve whatever microtask the handler chain produces.
    const btn = [...document.querySelectorAll('.identity-protect-modal button')].find(b => b.textContent === label);
    expect(btn, `button ${label}`).toBeTruthy();
    btn.click();
}

describe('first-run identity protection prompt (R13e)', () => {
    beforeEach(() => {
        localStorage.clear();
        document.body.innerHTML = '';
    });

    it('prompts on first run and creates a protected identity when a passphrase is set', async () => {
        const app = loadHarness();
        const pending = app._initCrypto('login-pw');

        const m = modal();
        expect(m).toBeTruthy();
        expect(m.textContent).toContain('identity_protect_intro');
        expect(m.textContent).toContain('identity_unprotected_body');
        // A1: skip requires an explicit risk acknowledgement first.
        expect(m.querySelector('#_identityProtectSkip').disabled).toBe(true);

        m.querySelector('#_identityProtectPw').value = 'correct horse';
        m.querySelector('#_identityProtectPw2').value = 'correct horse';
        click('identity_protect_set');
        await pending;

        expect(app._createProtectedIdentity).toHaveBeenCalledWith('correct horse', null, expect.any(Function), 'p384');
        const stale = app._createProtectedIdentity.mock.calls[0][2];
        expect(stale()).toBeFalsy();
        localStorage.setItem('omt_browser_identity_reset', 'new-browser-identity-generation');
        expect(stale()).toBe(true);
        expect(app._createIdentity).not.toHaveBeenCalled();
        expect(modal()).toBeNull();
    });

    it('skip is explicit and creates an unprotected identity', async () => {
        const app = loadHarness();
        const pending = app._initCrypto('login-pw');

        ackRisk();
        click('identity_protect_skip');
        await pending;

        expect(app._createIdentity).toHaveBeenCalledTimes(1);
        expect(app._createIdentity).toHaveBeenCalledWith(null, expect.any(Function), 'p384');
        expect(app._createProtectedIdentity).not.toHaveBeenCalled();
        expect(modal()).toBeNull();
    });

    it('rejects mismatched passphrases inline and stays open until resolved', async () => {
        const app = loadHarness();
        const pending = app._initCrypto('login-pw');

        const m = modal();
        m.querySelector('#_identityProtectPw').value = 'a';
        m.querySelector('#_identityProtectPw2').value = 'b';
        click('identity_protect_set');

        expect(app._createProtectedIdentity).not.toHaveBeenCalled();
        const err = m.querySelector('#_identityProtectError');
        expect(err.style.display).toBe('block');
        expect(err.textContent).toBe('identity_protect_mismatch');
        // Still open — the choice cannot be dodged into a default.
        expect(modal()).toBeTruthy();

        ackRisk();
        click('identity_protect_skip');
        await pending;
        expect(app._createIdentity).toHaveBeenCalledTimes(1);
    });

    it('requires a passphrase when Set is chosen with empty input', async () => {
        const app = loadHarness();
        const pending = app._initCrypto('login-pw');

        const m = modal();
        click('identity_protect_set');
        expect(m.querySelector('#_identityProtectError').textContent).toBe('identity_protect_required');

        ackRisk();
        click('identity_protect_skip');
        await pending;
    });

    it('does not prompt when an identity already exists', async () => {
        const app = loadHarness();
        localStorage.setItem('omt_identity', JSON.stringify({
            public_key: 'ssh-ed25519 AAAA',
            private_key_jwk: { kty: 'OKP', crv: 'Ed25519', d: 'x', x: 'y' },
            encrypted: false,
        }));

        await app._initCrypto('login-pw');

        expect(app._loadIdentity).toHaveBeenCalled();
        expect(modal()).toBeNull();
        expect(app._createIdentity).not.toHaveBeenCalled();
        expect(app._createProtectedIdentity).not.toHaveBeenCalled();
    });

    it('can generate Ed25519 for an older device when compatibility is selected', async () => {
        const app = loadHarness();
        const pending = app._initCrypto('login-pw');
        modal().querySelector('#_identityCompat').click();
        ackRisk();
        click('identity_protect_skip');
        await pending;
        expect(app._createIdentity).toHaveBeenCalledWith(null, expect.any(Function), 'ed25519');
    });
});
