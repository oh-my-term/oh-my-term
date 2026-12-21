import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { readSource } from './helpers/source.js';
import { JSDOM } from 'jsdom';

const settingsSource = readSource('js/settings.js');

const ANDROID_KEY = 'ssh-ed25519 AAAAandroid-key omt@android';
const DESKTOP_KEY = 'ssh-ed25519 AAAAdesktop-key omt@desktop';

function deferred() {
    let resolve;
    let reject;
    const promise = new Promise((res, rej) => {
        resolve = res;
        reject = rej;
    });
    return { promise, resolve, reject };
}

function flushMicrotasks() {
    return Promise.resolve().then(() => Promise.resolve());
}

function makeApp({ platform = 'android', mobileShell = true, contract = 5, nativeBridge = true } = {}) {
    const src = `
        class SettingsApp {
            constructor() {
                this._nativeIdentityBridge = ${nativeBridge};
                this._isTauri = false;
                this._shellInfo = {
                    platform: ${JSON.stringify(platform)},
                    mobile_shell: ${mobileShell},
                    desktop_shell: ${!mobileShell},
                    contract_version: ${contract},
                };
                this._getIdentityPublicKeySSH = vi.fn();
                this._getClientName = vi.fn(() => 'browser-client-name');
                this._identityPublicKeyWithClientName = vi.fn(() => 'ssh-ed25519 AAAAbrowser browser-client-name');
                this._setClientName = vi.fn();
                this._identity = { publicKey: 'ssh-ed25519 AAAAbrowser' };
                this.cryptoReady = true;
                this._isIdentityEncrypted = vi.fn(() => false);
                this._loadIdentity = vi.fn();
                this._shellInvoke = vi.fn();
                this.showConfirm = vi.fn(async () => true);
                this._runExclusiveUiAction = (key, options, fn) => fn();
                this.t = (key, vars = {}) => {
                    const dict = {
                        e2e_identity: 'E2E Identity',
                        loading: 'Loading...',
                        settings_identity_native_desc: 'Native E2E identity.',
                        settings_identity_native_read_only: 'Managed by omtn (read-only).',
                        settings_identity_native_android_desc: 'Resetting creates a new identity immediately. The old public key becomes invalid; redeploy the new key to your devices.',
                        settings_identity_native_reset: 'Reset & create new key',
                        settings_identity_native_reset_title: 'Reset E2E Identity?',
                        settings_identity_native_reset_confirm: 'The current public key will become invalid. Redeploy the new public key to every device. Continue?',
                        settings_identity_native_resetting: 'Resetting identity...',
                        settings_identity_native_reset_failed: 'Reset failed: ' + (vars.message || ''),
                        settings_identity_native_unavailable: 'Native identity public key unavailable.',
                        settings_identity_native_reset_done: 'New identity created. Redeploy this public key to your devices.',
                        settings_identity_status: 'Status',
                        settings_identity_ready: 'Ready',
                        settings_identity_public_key: 'Public Key',
                        settings_identity_public_key_qr: 'Public Key QR',
                        copy: 'Copy',
                        copied: 'Copied!',
                        copy_failed: 'Copy failed.',
                    };
                    return String(dict[key] || key).replace(/\\{([A-Za-z0-9_]+)\\}/g, (_, name) => String(vars[name] ?? ''));
                };
                this.tHtml = this.t;
                this.escHtml = (s) => String(s == null ? '' : s).replace(/[&<>\"]/g, c => ({'&':'&amp;','<':'&lt;','>':'&gt;','\"':'&quot;'}[c]));
                this.escAttr = this.escHtml;
            }
            ${settingsSource}
        }
        return new SettingsApp();
    `;
    return new Function('vi', src)(vi);
}

describe('native E2E identity Settings', () => {
    let dom;
    let app;

    beforeEach(() => {
        dom = new JSDOM('<!doctype html><html><body>' +
            '<div id="settingsNav">' +
            '<button id="settingsIdentityTab" data-tab="identity">E2E Identity</button>' +
            '</div>' +
            '<div id="settingsMobileMenu"><button id="settingsMobileIdentityOpt" data-tab="identity">E2E Identity</button></div>' +
            '<div id="settingsContent"></div>' +
            '</body></html>', { url: 'https://example.com' });
        globalThis.window = dom.window;
        globalThis.document = dom.window.document;
        Object.defineProperty(globalThis, 'navigator', {
            configurable: true,
            value: dom.window.navigator,
        });
        globalThis.localStorage = dom.window.localStorage;
        globalThis.sessionStorage = dom.window.sessionStorage;
        globalThis.__omtAuthorizePubkey = {
            renderAuthorizePubkeyQrSvg: vi.fn(() => '<svg data-testid="native-identity-qr"></svg>'),
        };
        app = makeApp();
        globalThis.app = app;
    });

    afterEach(() => {
        vi.restoreAllMocks();
        delete globalThis.window;
        delete globalThis.document;
        delete globalThis.navigator;
        delete globalThis.localStorage;
        delete globalThis.sessionStorage;
        delete globalThis.__omtAuthorizePubkey;
        delete globalThis.app;
    });

    it('keeps the identity nav visible and renders the native Android key, QR, and copy action', async () => {
        app._getIdentityPublicKeySSH.mockResolvedValue(ANDROID_KEY);
        const clipboardWrite = vi.fn(async () => undefined);
        Object.defineProperty(dom.window.navigator, 'clipboard', {
            configurable: true,
            value: { writeText: clipboardWrite },
        });

        app.settingsTab('identity');
        await flushMicrotasks();

        expect(document.getElementById('settingsIdentityTab').style.display).not.toBe('none');
        expect(document.getElementById('settingsMobileIdentityOpt').style.display).not.toBe('none');
        expect(localStorage.getItem('omt_identity')).toBeNull();
        expect(app._getIdentityPublicKeySSH).toHaveBeenCalledOnce();
        expect(app._identityPublicKeyWithClientName).not.toHaveBeenCalled();
        expect(document.getElementById('identityPubkey').textContent).toBe(ANDROID_KEY);
        expect(document.getElementById('identityClientName')).toBeNull();
        expect(document.querySelector('[data-identity-pubkey-qr] svg')).not.toBeNull();
        expect(document.querySelector('[data-settings-native-identity-reset]')).not.toBeNull();
        expect(document.querySelector('[onclick*="_identityDelete"]')).toBeNull();

        const copyButton = document.querySelector('[data-settings-identity-copy]');
        await copyButton.click();
        await flushMicrotasks();
        expect(clipboardWrite).toHaveBeenCalledWith(ANDROID_KEY);
    });

    it('renders native Windows/macOS identity read-only, including the public key and QR', async () => {
        for (const platform of ['windows', 'macos']) {
            app = makeApp({ platform, mobileShell: false, contract: 5 });
            globalThis.app = app;
            app._getIdentityPublicKeySSH.mockResolvedValue(DESKTOP_KEY);

            app.settingsTab('identity');
            await flushMicrotasks();

            expect(document.getElementById('identityPubkey').textContent).toBe(DESKTOP_KEY);
            expect(app._identityPublicKeyWithClientName).not.toHaveBeenCalled();
            expect(document.getElementById('identityClientName')).toBeNull();
            expect(document.querySelector('[data-identity-pubkey-qr] svg')).not.toBeNull();
            expect(document.querySelector('[data-settings-native-identity-reset]')).toBeNull();
            expect(document.querySelector('[onclick*="_identityDelete"]')).toBeNull();
            expect(document.body.textContent).toContain('Managed by omtn (read-only).');
        }
    });

    it('keeps Android contract 4 read-only until reset_identity is available', async () => {
        app = makeApp({ contract: 4 });
        globalThis.app = app;
        app._getIdentityPublicKeySSH.mockResolvedValue(ANDROID_KEY);

        app.settingsTab('identity');
        await flushMicrotasks();

        expect(document.getElementById('identityPubkey').textContent).toBe(ANDROID_KEY);
        expect(document.querySelector('[data-settings-native-identity-reset]')).toBeNull();
    });

    it('preserves editable client-name controls for browser identities', () => {
        app = makeApp({ platform: 'web', mobileShell: false, contract: 0, nativeBridge: false });
        globalThis.app = app;
        localStorage.setItem('omt_identity', JSON.stringify({
            public_key: 'ssh-ed25519 AAAAbrowser',
            encrypted: false,
        }));

        app.settingsTab('identity');

        expect(document.getElementById('identityPubkey').textContent)
            .toBe('ssh-ed25519 AAAAbrowser browser-client-name');
        const input = document.getElementById('identityClientName');
        expect(input).not.toBeNull();
        expect(input.value).toBe('browser-client-name');
        expect(document.querySelector('[data-settings-native-identity-reset]')).toBeNull();

        input.value = 'renamed-browser';
        app.settingsTab = vi.fn();
        app._identityRename();

        expect(app._setClientName).toHaveBeenCalledWith('renamed-browser');
        expect(app.settingsTab).toHaveBeenCalledWith('identity');
    });

    it('ignores a late native key lookup after switching away from identity', async () => {
        const first = deferred();
        const second = deferred();
        app._getIdentityPublicKeySSH
            .mockReturnValueOnce(first.promise)
            .mockReturnValueOnce(second.promise);

        app.settingsTab('identity');
        await flushMicrotasks();
        app._renderProfileSettings = vi.fn((content) => {
            content.textContent = 'Profile settings';
        });
        app.settingsTab('profile');
        await flushMicrotasks();

        first.resolve('ssh-ed25519 AAAAold-key old');
        await flushMicrotasks();
        expect(document.getElementById('settingsContent').textContent).toBe('Profile settings');
        expect(document.querySelector('#identityPubkey')).toBeNull();

        app.settingsTab('identity');
        await flushMicrotasks();
        second.resolve(ANDROID_KEY);
        await flushMicrotasks();
        expect(document.getElementById('identityPubkey').textContent).toBe(ANDROID_KEY);
    });

    it('resets Android identity through reset_identity and renders the returned replacement key', async () => {
        app._getIdentityPublicKeySSH.mockResolvedValue(ANDROID_KEY);
        app.settingsTab('identity');
        await flushMicrotasks();

        const replacementKey = 'ssh-ed25519 AAAAnew-key omt@android';
        const invoke = vi.fn(async (command, args) => {
            expect(args).toEqual({});
            if (command === 'reset_identity') return replacementKey;
            throw new Error('unexpected command ' + command);
        });
        app._shellInvoke.mockReturnValue(invoke);

        await app._identityResetNative(document.querySelector('[data-settings-native-identity-reset]'));

        expect(app.showConfirm).toHaveBeenCalledWith(
            'Reset E2E Identity?',
            expect.stringContaining('invalid'),
        );
        expect(invoke).toHaveBeenCalledWith('reset_identity', {});
        expect(document.getElementById('identityPubkey').textContent).toBe(replacementKey);
        expect(document.querySelector('[data-settings-native-identity-notice]').textContent)
            .toContain('New identity created');
    });

    it('edits the identity pubkey comment without resetting the key', async () => {
        const keyWithComment = 'ssh-ed25519 AAAAandroid-key old-comment';
        const keyWithNewComment = 'ssh-ed25519 AAAAandroid-key new-comment';
        app._getIdentityPublicKeySSH
            .mockResolvedValueOnce(keyWithComment)
            .mockResolvedValueOnce(keyWithNewComment);
        const invoke = vi.fn(async (command) => {
            if (command === 'set_identity_comment') return null;
            throw new Error('unexpected command ' + command);
        });
        app._shellInvoke.mockReturnValue(invoke);

        await app.settingsTab('identity');

        const commentInput = document.getElementById('nativeIdentityComment');
        expect(commentInput).not.toBeNull();
        // The stored comment is parsed back out of the pubkey line and pre-filled.
        expect(commentInput.value).toBe('old-comment');
        expect(document.getElementById('identityPubkey').textContent).toBe(keyWithComment);

        commentInput.value = 'new-comment';
        expect(app._settingsHasUnsavedChanges()).toBe(true);
        await app._saveNativeIdentityComment(
            document.querySelector('[data-settings-native-identity-comment-save]'),
        );
        await flushMicrotasks();

        // The comment is persisted via its own command — reset_identity is NOT called.
        expect(invoke).toHaveBeenCalledWith('set_identity_comment', { comment: 'new-comment' });
        expect(invoke).not.toHaveBeenCalledWith('reset_identity', expect.anything());
        // The pubkey is re-fetched (now carrying the new comment) and re-rendered.
        expect(document.getElementById('identityPubkey').textContent).toBe(keyWithNewComment);
        expect(document.getElementById('nativeIdentityComment').value).toBe('new-comment');
        expect(app._settingsHasUnsavedChanges()).toBe(false);
    });

    // ── B2-b (gitea#5): global multi-key management in the identity tab ──────
    //
    // `_renderIdentityDefaultKeyBlock` gains per-key operations (export THIS
    // key / passphrase protection / remove unbound key) behind the mobile key
    // management gates. The devices.js halves of the gates are stubbed here —
    // the settings fragment is loaded standalone; the real gate behavior is
    // pinned in mobile_device_key_ops.test.js.
    describe('native identity multi-key management (B2-b)', () => {
        const REGISTRY = () => ({
            keys: [
                { keyId: 'kkkkkkkkkkkkkkkkkkkkkA', pubkeySsh: 'ssh-ed25519 AAAAA work key', comment: 'work key', source: 'explicit', encrypted: true, unlocked: false },
                { keyId: 'kkkkkkkkkkkkkkkkkkkkkB', pubkeySsh: 'ssh-ed25519 BBBBB spare', comment: 'spare', source: 'explicit', encrypted: false, unlocked: false },
            ],
            defaultKeyId: 'kkkkkkkkkkkkkkkkkkkkkA',
            defaultVersion: 5,
            bindings: {},
            deviceVersions: {},
        });

        function makeKeyMgmtApp({ invoke }) {
            const a = makeApp();
            a._identityRegistryCapability = 'supported';
            a._shellInvoke.mockReturnValue(invoke);
            a.showPrompt = vi.fn(async () => null);
            a.showConfirm = vi.fn(async () => true);
            a._mobileKeyMgmtUiAvailable = () => true;
            a._probeMobileKeyOps = async () => true;
            a._probeIdentityKeyRename = async () => true;
            return a;
        }

        function keyListHost() {
            const host = document.createElement('div');
            const slot = document.createElement('div');
            slot.setAttribute('data-identity-default-key', '');
            host.appendChild(slot);
            document.body.appendChild(host);
            return host;
        }

        // Click handlers here chain several awaits (registry re-read → mutation
        // → say); a macrotask boundary settles them all.
        const flush = () => new Promise((r) => setTimeout(r, 0));

        beforeEach(() => {
            globalThis.window.__omtIdentityKeys = {
                DEVICE_KEY_BINDING_UI_ENABLED: true,
                MOBILE_KEY_MGMT_UI_ENABLED: true,
            };
            globalThis.window.__omtAuthorizePubkey = {
                sshFingerprint: () => 'SHA256:fp',
            };
        });

        afterEach(() => {
            delete globalThis.window.__omtIdentityKeys;
        });

        it('lists every key with a default marker and per-key operations', async () => {
            const invoke = vi.fn(async (cmd) => {
                if (cmd === 'identity_key_registry') return REGISTRY();
                throw new Error('unexpected ' + cmd);
            });
            const app = makeKeyMgmtApp({ invoke });
            const host = keyListHost();
            await app._renderIdentityDefaultKeyBlock(host);
            await flush();
            const rows = host.querySelectorAll('input[name="identityDefaultKeyPick"]');
            expect(rows.length).toBe(2);
            expect(host.querySelector('input[value="kkkkkkkkkkkkkkkkkkkkkA"]').checked).toBe(true);
            // default marker + protection state on the row copy
            expect(host.textContent).toContain('settings_identity_keys_default_tag');
            expect(host.textContent).toContain('device_settings_keys_tag_encrypted');
            expect(host.textContent).toContain('device_settings_keys_tag_unprotected');
            // per-key ops: protect (+unprotect only for sealed keys), export, remove
            expect(host.querySelectorAll('[data-identity-key-op="protect"]').length).toBe(2);
            expect(host.querySelectorAll('[data-identity-key-op="unprotect"]').length).toBe(1);
            expect(host.querySelectorAll('[data-identity-key-op="export"]').length).toBe(2);
            expect(host.querySelectorAll('[data-identity-key-op="remove"]').length).toBe(2);
            host.remove();
        });

        it('surface the native refusal when removing a key still referenced by bindings', async () => {
            const invoke = vi.fn(async (cmd) => {
                if (cmd === 'identity_key_registry') return REGISTRY();
                if (cmd === 'identity_key_remove') {
                    throw new Error('identity_key_remove: key is still bound to device dev1');
                }
                throw new Error('unexpected ' + cmd);
            });
            const app = makeKeyMgmtApp({ invoke });
            const host = keyListHost();
            await app._renderIdentityDefaultKeyBlock(host);
            await flush();
            host.querySelector('[data-identity-key-op="remove"]').click();
            await flush();
            expect(invoke).toHaveBeenCalledWith('identity_key_remove', { keyId: 'kkkkkkkkkkkkkkkkkkkkkA' });
            const msg = host.querySelector('[data-identity-default-msg]');
            expect(msg.textContent).toContain('still bound to device dev1');
            host.remove();
        });

        it('strips protection only after the current passphrase and an explicit confirm', async () => {
            const invoke = vi.fn(async (cmd) => {
                if (cmd === 'identity_key_registry') return REGISTRY();
                if (cmd === 'identity_key_set_protection') return REGISTRY();
                throw new Error('unexpected ' + cmd);
            });
            const app = makeKeyMgmtApp({ invoke });
            app.showPrompt = vi.fn(async () => 'old-pass');
            const host = keyListHost();
            await app._renderIdentityDefaultKeyBlock(host);
            await flush();
            host.querySelector('[data-identity-key-op="unprotect"]').click();
            await flush();
            // current passphrase first, then the explicit page-side downgrade confirm
            expect(app.showPrompt).toHaveBeenCalledWith(
                'settings_identity_keys_protect_current_title',
                'settings_identity_keys_protect_current_body',
                { type: 'password' },
            );
            expect(app.showConfirm).toHaveBeenCalledWith(
                'settings_identity_keys_protection_off_title',
                'settings_identity_keys_protection_off_confirm',
            );
            expect(invoke).toHaveBeenCalledWith('identity_key_set_protection', {
                keyId: 'kkkkkkkkkkkkkkkkkkkkkA',
                protect: { noneExplicit: true },
                currentPassphrase: 'old-pass',
            });
            // codex P3: the protection state (tags / buttons) is stale until
            // the block re-renders — pin that it does.
            expect(invoke.mock.calls.filter(([c]) => c === 'identity_key_registry').length)
                .toBeGreaterThanOrEqual(2);
            host.remove();
        });

        it('adds protection to a plaintext key with a confirmed passphrase', async () => {
            const invoke = vi.fn(async (cmd) => {
                if (cmd === 'identity_key_registry') return REGISTRY();
                if (cmd === 'identity_key_set_protection') return REGISTRY();
                throw new Error('unexpected ' + cmd);
            });
            const app = makeKeyMgmtApp({ invoke });
            app.showPrompt = vi.fn()
                .mockResolvedValueOnce('new-pass')   // new passphrase
                .mockResolvedValueOnce('new-pass');  // repeat
            const host = keyListHost();
            await app._renderIdentityDefaultKeyBlock(host);
            await flush();
            // key B is plaintext — no current-passphrase prompt happens
            host.querySelector('[data-identity-key-op="protect"][data-identity-key-id="kkkkkkkkkkkkkkkkkkkkkB"]').click();
            await flush();
            expect(invoke).toHaveBeenCalledWith('identity_key_set_protection', {
                keyId: 'kkkkkkkkkkkkkkkkkkkkkB',
                protect: { passphrase: 'new-pass' },
                currentPassphrase: null,
            });
            host.remove();
        });

        it('blocks the protection change when the two passphrases differ', async () => {
            const invoke = vi.fn(async (cmd) => {
                if (cmd === 'identity_key_registry') return REGISTRY();
                throw new Error('unexpected ' + cmd);
            });
            const app = makeKeyMgmtApp({ invoke });
            app.showPrompt = vi.fn()
                .mockResolvedValueOnce('aaa')
                .mockResolvedValueOnce('bbb');
            const host = keyListHost();
            await app._renderIdentityDefaultKeyBlock(host);
            await flush();
            host.querySelector('[data-identity-key-op="protect"][data-identity-key-id="kkkkkkkkkkkkkkkkkkkkkB"]').click();
            await flush();
            expect(invoke).not.toHaveBeenCalledWith('identity_key_set_protection', expect.anything());
            expect(host.querySelector('[data-identity-default-msg]').textContent)
                .toContain('device_settings_keys_gen_mismatch');
            host.remove();
        });

        it('exports the named key: export_identity_private_jwk carries the keyId (not the global read)', async () => {
            const invoke = vi.fn(async (cmd, args) => {
                if (cmd === 'identity_key_registry') return REGISTRY();
                if (cmd === 'export_identity_private_jwk') return { kty: 'OKP', crv: 'Ed25519', x: 'pub', d: 'priv' };
                if (cmd === 'share_text') return null;
                throw new Error('unexpected ' + cmd + ' ' + JSON.stringify(args || {}));
            });
            const app = makeKeyMgmtApp({ invoke });
            app._identityJwkXMatchesPublicKey = () => true;
            app._identityChooseExportFormat = async () => 'envelope';
            app._identityBackupEnvelope = (record) => record;
            app._identityBackupFileName = async () => 'backup.json';
            // '' = skip the optional backup password (the plaintext confirm
            // follows); null would cancel the export outright.
            app.showPrompt = vi.fn(async () => '');
            const host = keyListHost();
            await app._renderIdentityDefaultKeyBlock(host);
            await flush();
            await app._identityExportNative(null, 'kkkkkkkkkkkkkkkkkkkkkB');
            expect(invoke).toHaveBeenCalledWith('export_identity_private_jwk',
                expect.objectContaining({ keyId: 'kkkkkkkkkkkkkkkkkkkkkB' }));
            // The global pubkey read is NOT part of the per-key export path —
            // the registry entry already names the key's public line.
            expect(invoke).not.toHaveBeenCalledWith('get_identity_pubkey_ssh', expect.anything());
            const shared = invoke.mock.calls.find(([cmd]) => cmd === 'share_text');
            expect(shared).toBeTruthy();
            host.remove();
        });

        // ── Issue #13: the key lifecycle lives in Settings now — generate /
        // import forms (import finally takes a display name) and the rename
        // op. These moved over from the per-device page.
        function mutatingInvoke(handler) {
            return vi.fn(async (cmd, args) => {
                if (cmd === 'identity_key_registry') return REGISTRY();
                if (handler) return handler(cmd, args);
                throw new Error('unexpected ' + cmd);
            });
        }

        it('shows the lifecycle actions only when the mobile gates pass', async () => {
            const invoke = mutatingInvoke();
            const app = makeKeyMgmtApp({ invoke });
            app._mobileKeyMgmtUiAvailable = () => false;
            const host = keyListHost();
            await app._renderIdentityDefaultKeyBlock(host);
            await flush();
            expect(host.querySelector('[data-identity-keys-generate]')).toBe(null);
            expect(host.querySelector('[data-identity-keys-import]')).toBe(null);
            expect(host.querySelector('[data-identity-keys-genform]')).toBe(null);
            expect(host.querySelector('[data-identity-keys-importform]')).toBe(null);
            expect(host.querySelector('[data-identity-key-op="rename"]')).toBe(null);
            host.remove();
        });

        it('generate: mismatched passphrases are blocked before any native call', async () => {
            const invoke = mutatingInvoke();
            const app = makeKeyMgmtApp({ invoke });
            const host = keyListHost();
            await app._renderIdentityDefaultKeyBlock(host);
            await flush();
            host.querySelector('[data-identity-keys-generate]').click();
            host.querySelector('[data-ik-gen-pw]').value = 'aaa';
            host.querySelector('[data-ik-gen-pw2]').value = 'bbb';
            host.querySelector('[data-ik-gen-submit]').click();
            await flush();
            expect(invoke.mock.calls.filter(([cmd]) => cmd === 'identity_key_generate')).toHaveLength(0);
            expect(host.querySelector('[data-identity-default-msg]').textContent)
                .toContain('device_settings_keys_gen_mismatch');
            host.remove();
        });

        it('generate: empty passphrase without the unprotected tick is blocked', async () => {
            const invoke = mutatingInvoke();
            const app = makeKeyMgmtApp({ invoke });
            const host = keyListHost();
            await app._renderIdentityDefaultKeyBlock(host);
            await flush();
            host.querySelector('[data-identity-keys-generate]').click();
            host.querySelector('[data-ik-gen-pw]').value = '';
            host.querySelector('[data-ik-gen-pw2]').value = '';
            host.querySelector('[data-ik-gen-submit]').click();
            await flush();
            expect(invoke.mock.calls.filter(([cmd]) => cmd === 'identity_key_generate')).toHaveLength(0);
            expect(host.querySelector('[data-identity-default-msg]').textContent)
                .toContain('device_settings_keys_gen_empty');
            host.remove();
        });

        it('generate: matching passphrases carry the comment and the protect arm', async () => {
            const invoke = mutatingInvoke(() => REGISTRY());
            const app = makeKeyMgmtApp({ invoke });
            const host = keyListHost();
            await app._renderIdentityDefaultKeyBlock(host);
            await flush();
            host.querySelector('[data-identity-keys-generate]').click();
            host.querySelector('[data-ik-gen-comment]').value = 'phone-main';
            host.querySelector('[data-ik-gen-pw]').value = 'secret';
            host.querySelector('[data-ik-gen-pw2]').value = 'secret';
            host.querySelector('[data-ik-gen-submit]').click();
            await flush();
            expect(invoke).toHaveBeenCalledWith('identity_key_generate', {
                comment: 'phone-main',
                protect: { passphrase: 'secret' },
            });
            // Success rerenders the list (the registry re-query is the
            // rerender's own read); the form is closed by then.
            expect(host.querySelector('[data-identity-keys-genform]').hidden).toBe(true);
            host.remove();
        });

        it('generate: the unprotected tick sends the explicit noneExplicit marker', async () => {
            const invoke = mutatingInvoke();
            const app = makeKeyMgmtApp({ invoke });
            const host = keyListHost();
            await app._renderIdentityDefaultKeyBlock(host);
            await flush();
            host.querySelector('[data-identity-keys-generate]').click();
            host.querySelector('[data-ik-gen-unprotected]').checked = true;
            host.querySelector('[data-ik-gen-submit]').click();
            await flush();
            expect(invoke).toHaveBeenCalledWith('identity_key_generate', {
                comment: null,
                protect: { noneExplicit: true },
            });
            host.remove();
        });

        it('import: the name field becomes the comment; passphrase rides only when filled', async () => {
            const invoke = mutatingInvoke(() => REGISTRY());
            const app = makeKeyMgmtApp({ invoke });
            const host = keyListHost();
            await app._renderIdentityDefaultKeyBlock(host);
            await flush();
            host.querySelector('[data-identity-keys-import]').click();
            const arm = '-----BEGIN OPENSSH PRIVATE KEY-----\nabc\n-----END OPENSSH PRIVATE KEY-----';
            host.querySelector('[data-ik-import-text]').value = arm;
            host.querySelector('[data-ik-import-name]').value = 'spare from laptop';
            host.querySelector('[data-ik-import-submit]').click();
            await flush();
            expect(invoke).toHaveBeenCalledWith('identity_key_import', {
                pemOrJwk: arm,
                comment: 'spare from laptop',
            });
            // Success clears the form for the next paste.
            expect(host.querySelector('[data-ik-import-text]').value).toBe('');
            expect(host.querySelector('[data-ik-import-name]').value).toBe('');
            // An empty name stays null (never an empty string) and the
            // passphrase key is ABSENT unless filled — native treats an
            // empty passphrase string as a wrong-passphrase attempt.
            host.querySelector('[data-identity-keys-import]').click();
            host.querySelector('[data-ik-import-text]').value = arm;
            host.querySelector('[data-ik-import-pass]').value = 'top-secret';
            host.querySelector('[data-ik-import-submit]').click();
            await flush();
            expect(invoke).toHaveBeenCalledWith('identity_key_import', {
                pemOrJwk: arm,
                comment: null,
                passphrase: 'top-secret',
            });
            host.remove();
        });

        it('import: passphrase_required / passphrase_invalid map to i18n status', async () => {
            let attempt = 0;
            const invoke = mutatingInvoke(() => {
                attempt += 1;
                throw new Error(attempt === 1 ? 'passphrase_required' : 'passphrase_invalid');
            });
            const app = makeKeyMgmtApp({ invoke });
            const host = keyListHost();
            await app._renderIdentityDefaultKeyBlock(host);
            await flush();
            host.querySelector('[data-identity-keys-import]').click();
            host.querySelector('[data-ik-import-text]').value = 'sealed arm';
            host.querySelector('[data-ik-import-submit]').click();
            await flush();
            expect(host.querySelector('[data-identity-default-msg]').textContent)
                .toContain('device_settings_keys_import_pass_required');
            host.querySelector('[data-ik-import-submit]').click();
            await flush();
            expect(host.querySelector('[data-identity-default-msg]').textContent)
                .toContain('device_settings_keys_import_pass_invalid');
            host.remove();
        });

        it('rename: prompt prefills the current comment, then invokes identity_key_set_comment', async () => {
            const invoke = mutatingInvoke(() => REGISTRY());
            const app = makeKeyMgmtApp({ invoke });
            const host = keyListHost();
            await app._renderIdentityDefaultKeyBlock(host);
            await flush();
            app.showPrompt = vi.fn(async () => 'renamed spare');
            host.querySelector('[data-identity-key-op="rename"][data-identity-key-id="kkkkkkkkkkkkkkkkkkkkkB"]').click();
            await flush();
            // The prompt opens with the row's current display name.
            expect(app.showPrompt).toHaveBeenCalledWith(
                'settings_identity_keys_rename_prompt_title',
                'settings_identity_keys_rename_prompt_body',
                { defaultValue: 'spare' },
            );
            expect(invoke).toHaveBeenCalledWith('identity_key_set_comment', {
                keyId: 'kkkkkkkkkkkkkkkkkkkkkB',
                comment: 'renamed spare',
            });
            host.remove();
        });

        it('empty registry still offers generate/import here (the recovery path moved to Settings)', async () => {
            // Review P2: the device page now points at Settings on an empty
            // registry — Settings must actually offer the actions there.
            const empty = () => ({ keys: [], defaultKeyId: null, defaultVersion: 0, bindings: {}, deviceVersions: {} });
            const invoke = vi.fn(async (cmd) => {
                if (cmd === 'identity_key_registry' || cmd === 'identity_key_generate') return empty();
                throw new Error('unexpected ' + cmd);
            });
            const app = makeKeyMgmtApp({ invoke });
            const host = keyListHost();
            await app._renderIdentityDefaultKeyBlock(host);
            await flush();
            expect(host.querySelector('[data-identity-keys-generate]')).not.toBe(null);
            expect(host.querySelector('[data-identity-keys-import]')).not.toBe(null);
            expect(host.querySelector('[data-identity-default-set]')).toBe(null); // nothing to pick
            // An actual generate submit works from the empty state.
            host.querySelector('[data-identity-keys-generate]').click();
            host.querySelector('[data-ik-gen-unprotected]').checked = true;
            host.querySelector('[data-ik-gen-submit]').click();
            await flush();
            expect(invoke).toHaveBeenCalledWith('identity_key_generate', {
                comment: null,
                protect: { noneExplicit: true },
            });
            host.remove();
        });

        it('rename stays hidden when the shell predates identity_key_set_comment (own probe, fail-closed)', async () => {
            // Review P2: the generate probe passes on such shells (they have
            // generate) — rename must gate on its own probe, not inherit.
            const invoke = mutatingInvoke(() => REGISTRY());
            const app = makeKeyMgmtApp({ invoke });
            app._probeIdentityKeyRename = async () => false;
            const host = keyListHost();
            await app._renderIdentityDefaultKeyBlock(host);
            await flush();
            expect(host.querySelector('[data-identity-key-op="rename"]')).toBe(null);
            // The other lifecycle ops are unaffected.
            expect(host.querySelectorAll('[data-identity-key-op="export"]').length).toBe(2);
            expect(host.querySelector('[data-identity-keys-generate]')).not.toBe(null);
            host.remove();
        });

        it('rename: cancelling the prompt never invokes; clearing the name is a legal rename to unnamed', async () => {
            const invoke = mutatingInvoke(() => REGISTRY());
            const app = makeKeyMgmtApp({ invoke });
            const host = keyListHost();
            await app._renderIdentityDefaultKeyBlock(host);
            await flush();
            // Cancel → nothing at all.
            app.showPrompt = vi.fn(async () => null);
            host.querySelector('[data-identity-key-op="rename"][data-identity-key-id="kkkkkkkkkkkkkkkkkkkkkA"]').click();
            await flush();
            expect(invoke.mock.calls.filter(([cmd]) => cmd === 'identity_key_set_comment')).toHaveLength(0);
            // Clearing the name normalizes whitespace → comment null (the
            // unnamed state is legal; native's sanitize_comment maps None
            // to "").
            app.showPrompt = vi.fn(async () => '   ');
            host.querySelector('[data-identity-key-op="rename"][data-identity-key-id="kkkkkkkkkkkkkkkkkkkkkA"]').click();
            await flush();
            expect(invoke).toHaveBeenCalledWith('identity_key_set_comment', {
                keyId: 'kkkkkkkkkkkkkkkkkkkkkA',
                comment: null,
            });
            host.remove();
        });
    });
});
