// B2-b step 7 (gitea#5) — unlock prompt coordinator (crypto.js).
//
// 移动端没有桌面 native 注入协调，并发解锁的合并/排队在页面层（契约 b2b
// §3/§4，issue 约束 4）。本文件钉住：
//   - 同 keyId 并发合并为一次输入：一次 prompt、一次 unlock_identity，
//     两个调用都拿到解锁后的 pubkey（keyId 由公钥派生，同 keyId 即同
//     公钥；等待者后续签名命中 native 按 keyId 缓存的槽位）
//   - 异 keyId 排队：先行者的 prompt 未完成时，后到者不并发弹窗
//   - 先行者取消只取消自己的操作：等待者接管 prompt 重新询问
//   - key_file_invalid（结构损坏，契约 b2b §1.3）不可重试：不弹第二次
//     口令框，typed IdentityUnlockError('key_unavailable')
//   - 无口令 key（encrypted=false）不弹口令框（不要求输入不存在的口令）

import { describe, expect, it, vi } from 'vitest';
import { readSource } from './helpers/source.js';

const cryptoSrc = readSource('js/crypto.js');

function deferred() {
    let resolve;
    let reject;
    const promise = new Promise((res, rej) => { resolve = res; reject = rej; });
    return { promise, resolve, reject };
}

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
                this.t = (key, vars) => key + (vars ? ':' + JSON.stringify(vars) : '');
            }
            ${cryptoSrc}
        }
        return new Harness();
    `;
    return new Function(src)();
}

function keyRef(keyId, deviceId = 'dev1') {
    return { scope: 's'.padEnd(22, 's'), deviceId, keyId, bindingVersion: 3 };
}

// invoke mock: key-info answers per keyId; unlock answers per passphrase.
function makeInvoke({ unlockedByDefault = {} } = {}) {
    const calls = [];
    const invoke = async (command, args) => {
        calls.push([command, args]);
        if (command === 'get_identity_key_info') {
            const ref = args && args.keyRef;
            const keyId = ref && ref.keyId;
            const enc = keyId ? unlockedByDefault[keyId] !== 'plain' : true;
            return { path: 'key ' + (keyId || 'default'), fingerprint: 'SHA256:fp-' + (keyId || 'd'), encrypted: enc, unlocked: false };
        }
        if (command === 'unlock_identity') {
            const ref = args && args.keyRef;
            return 'ssh-ed25519 AAAA_' + ((ref && ref.keyId) || 'default');
        }
        throw new Error(`unexpected command: ${command}`);
    };
    invoke.calls = calls;
    return invoke;
}

function armWindow(invoke) {
    globalThis.window = { __OMT_SHELL_INVOKE__: invoke };
}

describe('unlock prompt coordinator', () => {
    it('same keyId: concurrent unlocks share ONE prompt and one unlock_identity', async () => {
        const app = loadHarness();
        app._nativeIdentityBridge = true;
        const invoke = makeInvoke();
        armWindow(invoke);
        app.showPrompt = vi.fn(async () => 'pw');

        const refA = keyRef('kkkkkkkkkkkkkkkkkkkkkA', 'dev1');
        const refB = keyRef('kkkkkkkkkkkkkkkkkkkkkA', 'dev2');
        const [a, b] = await Promise.all([
            app._unlockIdentityInteractive({ key: 'unlock_identity_action_connect' }, refA),
            app._unlockIdentityInteractive({ key: 'unlock_identity_action_sign' }, refB),
        ]);
        expect(a).toBe('ssh-ed25519 AAAA_kkkkkkkkkkkkkkkkkkkkkA');
        expect(b).toBe(a); // waiter reuses the first caller's result
        expect(app.showPrompt).toHaveBeenCalledTimes(1);
        expect(invoke.calls.filter(([c]) => c === 'unlock_identity')).toHaveLength(1);
        // The unlock went out under ONE of the two refs — both name the same key.
        const unlockArgs = invoke.calls.find(([c]) => c === 'unlock_identity')[1];
        expect(unlockArgs.keyRef.keyId).toBe('kkkkkkkkkkkkkkkkkkkkkA');
    });

    it('different keyIds queue: the second prompt only appears after the first settles', async () => {
        const app = loadHarness();
        app._nativeIdentityBridge = true;
        const invoke = makeInvoke();
        armWindow(invoke);
        const firstPrompt = deferred();
        app.showPrompt = vi.fn()
            .mockReturnValueOnce(firstPrompt.promise)
            .mockResolvedValueOnce('pwB');

        const pA = app._unlockIdentityInteractive(null, keyRef('kkkkkkkkkkkkkkkkkkkkkA'));
        const pB = app._unlockIdentityInteractive(null, keyRef('kkkkkkkkkkkkkkkkkkkkkB'));
        await new Promise((r) => setTimeout(r, 0));
        // A is prompting; B must NOT have opened a second prompt.
        expect(app.showPrompt).toHaveBeenCalledTimes(1);
        firstPrompt.resolve('pwA');
        await expect(pA).resolves.toBe('ssh-ed25519 AAAA_kkkkkkkkkkkkkkkkkkkkkA');
        await new Promise((r) => setTimeout(r, 0));
        expect(app.showPrompt).toHaveBeenCalledTimes(2);
        await expect(pB).resolves.toBe('ssh-ed25519 AAAA_kkkkkkkkkkkkkkkkkkkkkB');
        expect(invoke.calls.filter(([c]) => c === 'unlock_identity')).toHaveLength(2);
    });

    it('first caller cancels: the waiter takes over the prompt and completes', async () => {
        const app = loadHarness();
        app._nativeIdentityBridge = true;
        const invoke = makeInvoke();
        armWindow(invoke);
        app.showPrompt = vi.fn()
            .mockResolvedValueOnce(null)   // A dismisses the prompt
            .mockResolvedValueOnce('pwB'); // B takes over

        const ref = keyRef('kkkkkkkkkkkkkkkkkkkkkA');
        const pA = app._unlockIdentityInteractive(null, ref);
        const pB = app._unlockIdentityInteractive(null, { ...ref });
        await expect(pA).rejects.toMatchObject({ name: 'IdentityUnlockError', reason: 'cancelled' });
        await expect(pB).resolves.toBe('ssh-ed25519 AAAA_kkkkkkkkkkkkkkkkkkkkkA');
        expect(app.showPrompt).toHaveBeenCalledTimes(2);
        // Only B reached native — A never asked it to unlock.
        const unlocks = invoke.calls.filter(([c]) => c === 'unlock_identity');
        expect(unlocks).toHaveLength(1);
        expect(unlocks[0][1].passphrase).toBe('pwB');
    });

    it('leader cancels with TWO waiters: ONE takeover prompt serves both (merge survives cancellation)', async () => {
        const app = loadHarness();
        app._nativeIdentityBridge = true;
        const invoke = makeInvoke();
        armWindow(invoke);
        app.showPrompt = vi.fn()
            .mockResolvedValueOnce(null)   // leader dismisses the prompt
            .mockResolvedValueOnce('pwB'); // the ONE takeover input

        const ref = keyRef('kkkkkkkkkkkkkkkkkkkkkA');
        const pA = app._unlockIdentityInteractive(null, ref);
        const pB = app._unlockIdentityInteractive(null, { ...ref });
        const pC = app._unlockIdentityInteractive(null, { ...ref });
        await expect(pA).rejects.toMatchObject({ name: 'IdentityUnlockError', reason: 'cancelled' });
        await expect(pB).resolves.toBe('ssh-ed25519 AAAA_kkkkkkkkkkkkkkkkkkkkkA');
        await expect(pC).resolves.toBe('ssh-ed25519 AAAA_kkkkkkkkkkkkkkkkkkkkkA');
        // SAR P3-1: the old fall-through had EACH waiter open its own
        // prompt after a cancellation; the re-check loop keeps the merge —
        // two prompts total (leader + one taker), one native unlock.
        expect(app.showPrompt).toHaveBeenCalledTimes(2);
        expect(invoke.calls.filter(([c]) => c === 'unlock_identity')).toHaveLength(1);
    });

    it('merge-propagated binding_changed: the waiter retries once with its own prompt', async () => {
        const app = loadHarness();
        app._nativeIdentityBridge = true;
        // Leader's unlock fails with a RAW binding-table error (the prompt
        // loop throws these untyped); the waiter's own keyRef is still
        // valid, so one self-retry is taken instead of believing it.
        let unlockAttempts = 0;
        const invoke = async (command, args) => {
            if (command === 'get_identity_key_info') {
                const ref = args && args.keyRef;
                return { path: 'key ' + (ref && ref.keyId), fingerprint: 'SHA256:fp', encrypted: true, unlocked: false };
            }
            if (command === 'unlock_identity') {
                unlockAttempts += 1;
                if (unlockAttempts === 1) {
                    throw new Error('identity_binding_changed: the registry changed since the confirmation — retry');
                }
                return 'ssh-ed25519 AAAA_kkkkkkkkkkkkkkkkkkkkkA';
            }
            throw new Error(`unexpected command: ${command}`);
        };
        armWindow(invoke);
        // Two prompts: leader's + the waiter's own retry.
        app.showPrompt = vi.fn()
            .mockResolvedValueOnce('pw-leader')
            .mockResolvedValueOnce('pw-waiter');

        const ref = keyRef('kkkkkkkkkkkkkkkkkkkkkA');
        const pA = app._unlockIdentityInteractive(null, ref);
        // 无定时器：微任务 FIFO 已保证 pA 先注册 in-flight、pB 后合并。
        // （加 setTimeout 反而制造宏任务边界——pA 在边界前 reject、断言
        // 在边界后挂 handler，Node 会先报一次 unhandledRejection。）
        const pB = app._unlockIdentityInteractive(null, { ...ref });
        await expect(pA).rejects.toThrow('identity_binding_changed');
        await expect(pB).resolves.toBe('ssh-ed25519 AAAA_kkkkkkkkkkkkkkkkkkkkkA');
        expect(app.showPrompt).toHaveBeenCalledTimes(2);
        expect(unlockAttempts).toBe(2);
    });

    it('the SECOND binding_changed (own invocation) propagates — no infinite retry', async () => {
        const app = loadHarness();
        app._nativeIdentityBridge = true;
        let unlockAttempts = 0;
        const invoke = async (command) => {
            if (command === 'get_identity_key_info') {
                return { fingerprint: 'SHA256:fp', encrypted: true, unlocked: false };
            }
            if (command === 'unlock_identity') {
                unlockAttempts += 1;
                throw new Error('identity_binding_changed: moved again');
            }
            throw new Error(`unexpected command: ${command}`);
        };
        armWindow(invoke);
        app.showPrompt = vi.fn(async () => 'pw');
        const ref = keyRef('kkkkkkkkkkkkkkkkkkkkkA');
        const pA = app._unlockIdentityInteractive(null, ref);
        const pB = app._unlockIdentityInteractive(null, { ...ref }); // µ-FIFO，见上
        await expect(pA).rejects.toThrow('identity_binding_changed');
        await expect(pB).rejects.toThrow('identity_binding_changed');
        // One merged retry max: the leader's prompt + the waiter's single
        // own retry — the second binding_changed propagates untouched.
        expect(app.showPrompt).toHaveBeenCalledTimes(2);
        expect(unlockAttempts).toBe(2);
    });

    it('key_file_invalid is NOT retryable: one prompt, typed key_unavailable error', async () => {
        const app = loadHarness();
        app._nativeIdentityBridge = true;
        const invoke = makeInvoke();
        invoke && (invoke.toString()); // keep linters honest about usage
        const wrapped = async (command, args) => {
            if (command === 'unlock_identity') {
                throw new Error('key_file_invalid: bad magic');
            }
            return invoke(command, args);
        };
        armWindow(wrapped);
        app.showPrompt = vi.fn(async () => 'pw');

        await expect(app._unlockIdentityInteractive(null, keyRef('kkkkkkkkkkkkkkkkkkkkkA')))
            .rejects.toMatchObject({ name: 'IdentityUnlockError', reason: 'key_unavailable' });
        // Contract b2b §1.3: a structurally damaged container must not become
        // an infinite re-prompt — the dialog opened exactly once.
        expect(app.showPrompt).toHaveBeenCalledTimes(1);
    });

    it('key_file_invalid propagates to same-key waiters as the same typed error', async () => {
        const app = loadHarness();
        app._nativeIdentityBridge = true;
        const wrapped = async (command, args) => {
            if (command === 'unlock_identity') {
                throw new Error('key_file_invalid: truncated container');
            }
            if (command === 'get_identity_key_info') {
                return { path: 'broken', fingerprint: 'SHA256:x', encrypted: true, unlocked: false };
            }
            throw new Error('unexpected ' + command);
        };
        armWindow(wrapped);
        app.showPrompt = vi.fn(async () => 'pw');

        const ref = { keyId: 'kkkkkkkkkkkkkkkkkkkkkA' };
        const [rA, rB] = await Promise.allSettled([
            app._unlockIdentityInteractive(null, ref),
            app._unlockIdentityInteractive(null, { ...ref }),
        ]);
        expect(rA.status).toBe('rejected');
        expect(rA.reason.reason).toBe('key_unavailable');
        expect(rB.status).toBe('rejected');
        expect(rB.reason.reason).toBe('key_unavailable');
        expect(app.showPrompt).toHaveBeenCalledTimes(1);
    });

    it('a key reported unencrypted never asks for a passphrase', async () => {
        const app = loadHarness();
        app._nativeIdentityBridge = true;
        const invoke = makeInvoke({ unlockedByDefault: { kkkkkkkkkkkkkkkkkkkkkA: 'plain' } });
        armWindow(invoke);
        app.showPrompt = vi.fn(async () => 'pw');

        await expect(app._unlockIdentityInteractive(null, keyRef('kkkkkkkkkkkkkkkkkkkkkA')))
            .rejects.toMatchObject({ name: 'IdentityUnlockError', reason: 'key_unavailable' });
        expect(app.showPrompt).not.toHaveBeenCalled();
        expect(invoke.calls.some(([c]) => c === 'unlock_identity')).toBe(false);
    });

    it('the prompt names the key fingerprint and the target device', async () => {
        const app = loadHarness();
        app._nativeIdentityBridge = true;
        const invoke = makeInvoke();
        armWindow(invoke);
        app.showPrompt = vi.fn(async () => 'pw');

        await app._unlockIdentityInteractive({ key: 'unlock_identity_action_connect' },
            keyRef('kkkkkkkkkkkkkkkkkkkkkA', 'dev9'));
        const body = app.showPrompt.mock.calls[0][1];
        expect(body).toContain('unlock_identity_fingerprint:{"fingerprint":"SHA256:fp-kkkkkkkkkkkkkkkkkkkkkA"}');
        expect(body).toContain('unlock_identity_for_device:{"device":"dev9"}');
    });

    it('passphrase_invalid stays inside the loop (re-prompt), not a coordinator failure', async () => {
        const app = loadHarness();
        app._nativeIdentityBridge = true;
        let unlockAttempts = 0;
        const invoke = async (command, args) => {
            if (command === 'get_identity_key_info') {
                return { path: 'p', fingerprint: 'SHA256:f', encrypted: true, unlocked: false };
            }
            if (command === 'unlock_identity') {
                unlockAttempts += 1;
                if (unlockAttempts === 1) throw new Error('passphrase_invalid');
                return 'ssh-ed25519 AAAAok';
            }
            throw new Error('unexpected ' + command);
        };
        armWindow(invoke);
        app.showPrompt = vi.fn()
            .mockResolvedValueOnce('wrong')
            .mockResolvedValueOnce('right');

        await expect(app._unlockIdentityInteractive(null, keyRef('kkkkkkkkkkkkkkkkkkkkkA')))
            .resolves.toBe('ssh-ed25519 AAAAok');
        expect(app.showPrompt).toHaveBeenCalledTimes(2);
        expect(unlockAttempts).toBe(2);
    });
});
