import { describe, expect, it, vi } from 'vitest';
import { readFileSync } from 'fs';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const e2eSource = readFileSync(join(__dirname, '..', 'e2e.js'), 'utf-8');

// e2e.js is a class-body fragment; wrap into a class to instantiate.
const E2ESession = new Function(`
    class E2ESession {
${e2eSource}
    }
    return E2ESession;
`)();

function unlockError(reason, message) {
    const e = new Error(message);
    e.name = 'IdentityUnlockError';
    e.reason = reason;
    return e;
}

describe('E2E auth surfaces a cancelled identity unlock distinctly (#227)', () => {
    it('rejects with mode identity-cancelled instead of identity-missing', async () => {
        const app = new E2ESession();
        const ws = { sentinel: true };
        app.terminals = { s1: { ws } };
        app._e2eOwnsAuthAttempt = () => true;
        // Provided by the crypto.js mixin on the real app object.
        app._isIdentityUnlockError = (e) => !!e && e.name === 'IdentityUnlockError';
        app._captureDeviceIdentity = vi.fn(async () => null);
        app._getIdentityPublicKeySSH = vi.fn(async () => {
            throw unlockError('cancelled', 'identity_unlock_cancelled');
        });
        app._e2eReject = vi.fn();

        await expect(app._e2eStartAuth('s1', ws)).resolves.toBe(false);
        expect(app._e2eReject).toHaveBeenCalledWith(
            's1',
            'identity_unlock_cancelled',
            expect.objectContaining({
                mode: 'identity-cancelled',
                copyKey: 'overlay_identity_cancelled',
            }),
        );
    });

    it('keeps the identity-missing mode for key-file failures', async () => {
        const app = new E2ESession();
        const ws = { sentinel: true };
        app.terminals = { s1: { ws } };
        app._e2eOwnsAuthAttempt = () => true;
        app._isIdentityUnlockError = (e) => !!e && e.name === 'IdentityUnlockError';
        app._captureDeviceIdentity = vi.fn(async () => null);
        app._getIdentityPublicKeySSH = vi.fn(async () => {
            throw unlockError('key_unavailable', 'identity_key_unavailable');
        });
        app._e2eReject = vi.fn();

        await expect(app._e2eStartAuth('s1', ws)).resolves.toBe(false);
        expect(app._e2eReject).toHaveBeenCalledWith(
            's1',
            'identity_key_unavailable',
            expect.objectContaining({ mode: 'identity-missing' }),
        );
    });
});
