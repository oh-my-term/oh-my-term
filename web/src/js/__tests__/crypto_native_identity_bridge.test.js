import { describe, expect, it, vi } from 'vitest';
import { readSource } from './helpers/source.js';

const cryptoSrc = readSource('js/crypto.js');

function loadHarness() {
    const src = `
        class Harness {
            constructor() {
                this._isTauri = false;
                this._nativeIdentityBridge = false;
                this._identity = null;
                this._userKeyPub = null;
                this._ed25519RawFromOpenSshPublicKey = (pubkey) => pubkey;
                this.showPrompt = async () => null;
                this.t = (key, vars) => (vars ? key + ':' + JSON.stringify(vars) : key);
            }
            ${cryptoSrc}
        }
        return new Harness();
    `;
    return new Function(src)();
}

describe('crypto native identity bridge', () => {
    it('uses the native desktop identity bridge in shell mode even when legacy tauri mode is disabled', async () => {
        const app = loadHarness();
        const invoke = vi.fn(async (command, payload) => {
            if (command === 'get_identity_pubkey_ssh') return 'ssh-ed25519 AAAAdesktop';
            if (command === 'sign_with_identity') return [7, 8, 9];
            throw new Error(`unexpected command: ${command} ${JSON.stringify(payload || {})}`);
        });
        globalThis.window = {
            __TAURI__: { core: { invoke } },
        };

        app._nativeIdentityBridge = true;

        await expect(app._getIdentityPublicKeySSH()).resolves.toBe('ssh-ed25519 AAAAdesktop');
        await expect(app._signWithIdentity(new Uint8Array([1, 2, 3]))).resolves.toEqual(
            new Uint8Array([7, 8, 9]),
        );
        expect(invoke).toHaveBeenCalledWith('get_identity_pubkey_ssh', {});
        expect(invoke).toHaveBeenCalledWith('sign_with_identity', {
            data: [1, 2, 3],
        });
    });

    it('can use the injected shell invoke bridge even when window.__TAURI__ is unavailable', async () => {
        const app = loadHarness();
        const invoke = vi.fn(async (command, payload) => {
            if (command === 'get_identity_pubkey_ssh') return 'ssh-ed25519 AAAAremote-shell';
            if (command === 'sign_with_identity') return [4, 5, 6];
            throw new Error(`unexpected command: ${command} ${JSON.stringify(payload || {})}`);
        });
        globalThis.window = {
            __OMT_SHELL_INVOKE__: invoke,
        };

        app._nativeIdentityBridge = true;

        await expect(app._getIdentityPublicKeySSH()).resolves.toBe('ssh-ed25519 AAAAremote-shell');
        await expect(app._signWithIdentity(new Uint8Array([9, 8, 7]))).resolves.toEqual(
            new Uint8Array([4, 5, 6]),
        );
    });

    it('prompts for a passphrase when the native bridge rejects with an Error object', async () => {
        const app = loadHarness();
        app.showPrompt = vi.fn(async () => 'secret-passphrase');
        const invoke = vi.fn(async (command) => {
            if (command === 'get_identity_pubkey_ssh') {
                throw new Error('passphrase_required');
            }
            if (command === 'unlock_identity') {
                return 'ssh-ed25519 AAAAunlocked';
            }
            throw new Error(`unexpected command: ${command}`);
        });
        globalThis.window = {
            __OMT_SHELL_INVOKE__: invoke,
        };

        app._nativeIdentityBridge = true;

        await expect(app._getIdentityPublicKeySSH()).resolves.toBe('ssh-ed25519 AAAAunlocked');
        expect(app.showPrompt).toHaveBeenCalled();
        expect(invoke).toHaveBeenCalledWith('unlock_identity', { passphrase: 'secret-passphrase' });
    });

    // ── issue #227: structured unlock prompt ──────────────────────────────

    function unlockHarness() {
        const app = loadHarness();
        app._nativeIdentityBridge = true;
        return app;
    }

    it('names the key file and the operation in the unlock prompt', async () => {
        const app = unlockHarness();
        app.showPrompt = vi.fn(async () => 'secret-passphrase');
        const invoke = vi.fn(async (command) => {
            if (command === 'get_identity_pubkey_ssh') throw new Error('passphrase_required');
            if (command === 'get_identity_key_info') {
                return { path: '/home/u/.ssh/id_ed25519', encrypted: true, available: true };
            }
            if (command === 'unlock_identity') return 'ssh-ed25519 AAAAunlocked';
            throw new Error(`unexpected command: ${command}`);
        });
        globalThis.window = { __OMT_SHELL_INVOKE__: invoke };

        await expect(app._getIdentityPublicKeySSH({ key: 'unlock_identity_action_connect' }))
            .resolves.toBe('ssh-ed25519 AAAAunlocked');
        const promptArg = app.showPrompt.mock.calls[0][1];
        expect(promptArg).toContain('/home/u/.ssh/id_ed25519');
        expect(promptArg).toContain('unlock_identity_action_connect');
    });

    it('re-prompts with a hint on a wrong passphrase, without pathless degrade', async () => {
        const app = unlockHarness();
        app.showPrompt = vi.fn()
            .mockResolvedValueOnce('wrong-passphrase')
            .mockResolvedValueOnce('right-passphrase');
        const invoke = vi.fn(async (command, payload = {}) => {
            if (command === 'get_identity_pubkey_ssh') throw new Error('passphrase_required');
            if (command === 'get_identity_key_info') {
                return { path: '/home/u/.ssh/id_ed25519', encrypted: true, available: true };
            }
            if (command === 'unlock_identity') {
                if (payload.passphrase === 'wrong-passphrase') throw new Error('passphrase_invalid');
                return 'ssh-ed25519 AAAAunlocked';
            }
            throw new Error(`unexpected command: ${command}`);
        });
        globalThis.window = { __OMT_SHELL_INVOKE__: invoke };

        await expect(app._getIdentityPublicKeySSH()).resolves.toBe('ssh-ed25519 AAAAunlocked');
        expect(app.showPrompt).toHaveBeenCalledTimes(2);
        expect(app.showPrompt.mock.calls[1][1]).toContain('unlock_identity_retry');
        expect(app.showPrompt.mock.calls[1][1]).toContain('/home/u/.ssh/id_ed25519');
    });

    it('stays in the dialog on empty input and rejects as cancelled on dismiss', async () => {
        const app = unlockHarness();
        app.showPrompt = vi.fn()
            .mockResolvedValueOnce('')
            .mockResolvedValueOnce(null);
        const invoke = vi.fn(async (command) => {
            if (command === 'get_identity_pubkey_ssh') throw new Error('passphrase_required');
            if (command === 'get_identity_key_info') return { path: '/k', encrypted: true, available: true };
            throw new Error(`unexpected command: ${command}`);
        });
        globalThis.window = { __OMT_SHELL_INVOKE__: invoke };

        await expect(app._getIdentityPublicKeySSH()).rejects.toMatchObject({
            name: 'IdentityUnlockError',
            reason: 'cancelled',
        });
        // Empty input re-prompts (2 calls); unlock_identity was never invoked.
        expect(app.showPrompt).toHaveBeenCalledTimes(2);
        expect(invoke.mock.calls.filter(([c]) => c === 'unlock_identity')).toHaveLength(0);
    });

    it('rejects as key_unavailable with the native detail instead of returning null', async () => {
        const app = unlockHarness();
        const invoke = vi.fn(async (command) => {
            if (command === 'get_identity_pubkey_ssh') {
                throw new Error('key_file_unavailable: failed to read key file: ENOENT');
            }
            throw new Error(`unexpected command: ${command}`);
        });
        globalThis.window = { __OMT_SHELL_INVOKE__: invoke };

        await expect(app._getIdentityPublicKeySSH()).rejects.toMatchObject({
            name: 'IdentityUnlockError',
            reason: 'key_unavailable',
        });
    });

    it('retries sign_with_identity once after an interactive idle re-unlock', async () => {
        const app = unlockHarness();
        app.showPrompt = vi.fn(async () => 'secret-passphrase');
        let signCalls = 0;
        const invoke = vi.fn(async (command, payload = {}) => {
            if (command === 'sign_with_identity') {
                signCalls += 1;
                if (signCalls === 1) throw new Error('identity locked after idle — unlock again to sign');
                return [1, 2, 3];
            }
            if (command === 'get_identity_key_info') return { path: '/k', encrypted: true, available: true };
            if (command === 'unlock_identity') return 'ssh-ed25519 AAAAunlocked';
            throw new Error(`unexpected command: ${command}`);
        });
        globalThis.window = { __OMT_SHELL_INVOKE__: invoke };

        await expect(app._signWithIdentity(new Uint8Array([9, 9]))).resolves.toEqual(new Uint8Array([1, 2, 3]));
        expect(signCalls).toBe(2);
        expect(app.showPrompt).toHaveBeenCalledTimes(1);
    });

    it('falls back to the pathless copy when key info is missing (old omtn)', async () => {
        const app = unlockHarness();
        app.showPrompt = vi.fn(async () => 'secret-passphrase');
        const invoke = vi.fn(async (command) => {
            if (command === 'get_identity_pubkey_ssh') throw new Error('passphrase_required');
            // old omtn: no key-info command
            if (command === 'unlock_identity') return 'ssh-ed25519 AAAAunlocked';
            throw new Error(`unexpected command: ${command}`);
        });
        globalThis.window = { __OMT_SHELL_INVOKE__: invoke };

        await expect(app._getIdentityPublicKeySSH()).resolves.toBe('ssh-ed25519 AAAAunlocked');
        expect(app.showPrompt.mock.calls[0][1]).toContain('unlock_identity_no_path');
    });
});
