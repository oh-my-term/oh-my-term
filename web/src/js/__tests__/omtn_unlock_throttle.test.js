// issue #16 W5-04 — the native wrong-passphrase throttle for `unlock_identity`
// (crates/omtn-desktop/src/identity.rs).
//
// The page's own passphrase prompt re-asks on a wrong passphrase, but that
// lives in page JS: injected script can call `unlock_identity` directly and try
// passphrases as fast as the KDF allows. The count therefore lives on the
// native side, next to the passphrase check. The Rust tests pin the native
// behaviour (backoff schedule, per-key bookkeeping, the single in-flight
// attempt per key, refusal before the KDF); this file exercises what the PAGE
// does with each native answer, by running the real prompt loop
// (`_identityUnlockPromptLoop`) against a scripted `unlock_identity`.

import { describe, test, expect } from 'vitest';
import { readSource } from './helpers/source.js';

const cryptoSrc = readSource('js/crypto.js');

// The native refusal a second call gets while the same key is still being
// decrypted (identity.rs `UNLOCK_BUSY`), verbatim up to its code.
const NATIVE_BUSY = 'unlock_busy: another unlock attempt for this key is still running — try again shortly';

function loadHarness(script) {
    // Same shape as crypto_native_identity_bridge.test.js: the real crypto.js
    // source inside a class, with the prompt and the translator stubbed.
    const src = `
        class Harness {
            constructor() {
                this._isTauri = false;
                this._nativeIdentityBridge = false;
                this._identity = null;
                this._userKeyPub = null;
                this._ed25519RawFromOpenSshPublicKey = (pubkey) => pubkey;
                this.prompts = [];
                this.showPrompt = async (title, body, opts) => {
                    this.prompts.push({ title, body, opts });
                    const next = script.answers.shift();
                    return next === undefined ? null : next;
                };
                this.t = (key, vars) => (vars ? key + ':' + JSON.stringify(vars) : key);
            }
            ${cryptoSrc}
        }
        return new Harness();
    `;
    return new Function('script', src)(script);
}

describe('issue #16 W5-04: what the page does with a throttled / busy unlock', () => {
    test('a throttled answer reads as "wrong passphrase": the prompt re-asks, and a right answer ends the loop', async () => {
        const script = { answers: ['first', 'second', 'third'] };
        const app = loadHarness(script);
        const nativeAnswers = ['passphrase_invalid', 'passphrase_invalid', 'ssh-ed25519 AAAAunlocked'];
        const calls = [];
        const invoke = async (command, payload) => {
            calls.push({ command, payload });
            const answer = nativeAnswers.shift();
            if (answer !== 'passphrase_invalid') return answer;
            throw answer;
        };

        const out = await app._identityUnlockPromptLoop(invoke, null, 'Unlock this key');

        expect(out).toBe('ssh-ed25519 AAAAunlocked');
        // Three prompts for three submissions, one native call each.
        expect(app.prompts).toHaveLength(3);
        expect(calls).toHaveLength(3);
        // The first prompt carries no hint; every re-ask does.
        expect(app.prompts[0].body).toBe('Unlock this key');
        expect(app.prompts[1].body).toBe('unlock_identity_retry\nUnlock this key');
        expect(app.prompts[2].body).toBe('unlock_identity_retry\nUnlock this key');
        // Password input, never echoed.
        expect(app.prompts.every((p) => p.opts && p.opts.type === 'password')).toBe(true);
        expect(app.prompts.every((p) => !p.body.includes('first'))).toBe(true);
    });

    test('cancelling the prompt during a throttled spell stops the operation', async () => {
        const script = { answers: ['guess', null] };
        const app = loadHarness(script);
        const invoke = async () => { throw 'passphrase_invalid'; };

        await expect(app._identityUnlockPromptLoop(invoke, null, 'body'))
            .rejects.toMatchObject({ name: 'IdentityUnlockError', reason: 'cancelled' });
        expect(app.prompts).toHaveLength(2);
    });

    // codex round 2: native refuses a second call for a key whose unlock is
    // still running with its own code. The page must not read that as a wrong
    // passphrase (no re-ask, no "incorrect passphrase" hint) and must not
    // swallow it into "no identity".
    test('a busy refusal stops the loop with translated copy — it is not a wrong passphrase', async () => {
        const script = { answers: ['the-right-passphrase', 'never-asked'] };
        const app = loadHarness(script);
        let calls = 0;
        const invoke = async () => { calls += 1; throw NATIVE_BUSY; };

        let caught;
        try {
            await app._identityUnlockPromptLoop(invoke, null, 'Unlock this key');
        } catch (e) {
            caught = e;
        }

        expect(caught).toMatchObject({ name: 'IdentityUnlockError', reason: 'busy' });
        expect(caught.message).toBe('unlock_identity_busy');
        // Asked once, called once: no retry.
        expect(app.prompts).toHaveLength(1);
        expect(calls).toBe(1);
        expect(app.prompts[0].body).toBe('Unlock this key');
        // The classifier names it, so identity-gated flows stop instead of
        // falling back to an unsigned submission.
        expect(app._classifyIdentityError(NATIVE_BUSY)).toBe('busy');
        expect(app._classifyIdentityError(new Error(NATIVE_BUSY))).toBe('busy');
        expect(app._isIdentityFlowError(NATIVE_BUSY)).toBe(true);
        // A wrong passphrase is still the retryable class.
        expect(app._classifyIdentityError('passphrase_invalid')).toBe('passphrase_invalid');
    });

    test('the page cannot name a key file: unlock_identity carries only the passphrase and the keyRef', async () => {
        const script = { answers: ['pw', 'pw'] };
        const app = loadHarness(script);
        const calls = [];
        const invoke = async (command, payload) => {
            calls.push({ command, payload });
            return 'ssh-ed25519 AAAA';
        };

        await app._identityUnlockPromptLoop(invoke, null, 'body');
        await app._identityUnlockPromptLoop(invoke, { deviceId: 'd1' }, 'body');

        expect(calls.map((c) => c.command)).toEqual(['unlock_identity', 'unlock_identity']);
        expect(calls[0].payload).toEqual({ passphrase: 'pw' });
        expect(calls[1].payload).toEqual({ passphrase: 'pw', keyRef: { deviceId: 'd1' } });
        // The throttle's key is therefore always a path NATIVE resolved.
        expect(JSON.stringify(calls.map((c) => c.payload))).not.toMatch(/path|file/i);
    });
});
