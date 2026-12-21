// #3（monorepo oh-my-term/oh-my-term#3）+ archive#31：用户等待区间
// （TOFU 队列/仪式、身份解锁）不得消耗连接预算。
//
// 本文件钉三层契约：
//   1. terminal 侧预算暂停/恢复语义（剩余预算、不赠新预算、嵌套计数、
//      owner 换代丢弃）
//   2. e2e 侧 TOFU 接线（排队/仪式输入两个阶段发出 onUserWait 通知）
//   3. owner 失效结束未决仪式（断连清理释放队列，不挂死）
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { readFileSync } from 'fs';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';
import { JSDOM } from 'jsdom';

const __dirname = dirname(fileURLToPath(import.meta.url));
const termSrc = readFileSync(join(__dirname, '..', 'terminal.js'), 'utf-8');
const e2eSource = readFileSync(join(__dirname, '..', 'e2e.js'), 'utf-8');
const trustSrc = readFileSync(join(__dirname, '..', 'trust.js'), 'utf-8');
const cryptoSrc = readFileSync(join(__dirname, '..', 'crypto.js'), 'utf-8');

function loadTermMethod(name) {
    const re = new RegExp(name + '\\s*\\(([^)]*)\\)\\s*\\{([\\s\\S]*?)\\n\\s{4}\\}');
    const m = termSrc.match(re);
    if (!m) throw new Error(`cannot extract ${name}`);
    // eslint-disable-next-line no-new-func
    return new Function(m[1], m[2]);
}

const E2eSession = new Function(`
    class Session {
${e2eSource}
${trustSrc}
    }
    return Session;
`)();

const CryptoSession = new Function(`
    class Session {
${cryptoSrc}
    }
    return Session;
`)();

// ── terminal 侧预算语义 ─────────────────────────────────────
describe('user-wait budget suspension (terminal side)', () => {
    beforeEach(() => { vi.useFakeTimers(); });
    afterEach(() => { vi.useRealTimers(); });

    function makeApp() {
        const armTimeout = loadTermMethod('_armSessionLoadingTimeout');
        const armAttempt = loadTermMethod('_armReconnectAttemptTimeout');
        const pause = loadTermMethod('_pauseUserWaitBudgets');
        const suspend = loadTermMethod('_suspendBudgetTimers');
        const resume = loadTermMethod('_resumeBudgetTimers');
        const events = [];
        const entry = {
            sessionLoading: { active: true, timedOut: false, lines: [] },
            ws: { readyState: 1 },
        };
        const app = {
            terminals: { sid: entry },
            currentSessionId: 'sid',
            _reconnectAttemptTimeoutMs: 15000,
            _sessionLoadingTimeoutMs: 15000,
            _budgetNow: () => Date.now(),
            _appendSessionLoadingStep: (sid, step) => events.push('step:' + step),
            _terminalT: (key) => key,
            _shouldShowSessionLoading: () => true,
            _syncSessionLoadingVisibility: () => true,
            _failReconnectAttempt: (sid) => events.push('fail-attempt'),
            _hideOverlay: () => events.push('hide-overlay'),
            _detachSession: () => events.push('detach'),
            _beginSessionLoading: () => events.push('begin-loading'),
            _attachSession: () => events.push('attach'),
            _isCurrentReconnectAttempt: () => true,
            _abortReconnectAttempt: () => events.push('abort-attempt'),
            _clearReconnectAttemptTimers: () => {},
            _shouldIgnoreReconnectOwnedEvent: () => false,
        };
        app._suspendBudgetTimers = (e) => suspend.call(app, e);
        app._resumeBudgetTimers = (sid, e, s) => resume.call(app, sid, e, s);
        app._armSessionLoadingTimeout = (sid, rem) => armTimeout.call(app, sid, rem);
        app._armReconnectAttemptTimeout = (sid, e, id, rem) => armAttempt.call(app, sid, e, id, rem);
        return { app, entry, events, pause, armTimeout, armAttempt };
    }

    it('a pending user wait suspends the 15s loading timeout; resuming spends only the budget', () => {
        const { app, entry, events, pause, armTimeout } = makeApp();
        armTimeout.call(app, 'sid');

        const stop = pause.call(app, 'sid');
        vi.advanceTimersByTime(60000); // 用户等待 60s（预算 15s）
        expect(events).toEqual([]);
        expect(entry.sessionLoading.timedOut).toBe(false);

        stop();
        vi.advanceTimersByTime(14999); // 暂停发生在 t=0：全额 15s
        expect(events).toEqual([]);
        vi.advanceTimersByTime(1);
        expect(events).toContain('step:overlay_connect_timeout');
        expect(entry.sessionLoading.timedOut).toBe(true);
    });

    it('suspension mid-flight preserves only the unspent remainder (no fresh budget)', () => {
        const { app, entry, events, pause, armTimeout } = makeApp();
        armTimeout.call(app, 'sid');
        vi.advanceTimersByTime(2000); // 已花 2s，剩 13s

        const stop = pause.call(app, 'sid');
        vi.advanceTimersByTime(40000); // 用户等待 40s
        stop();

        vi.advanceTimersByTime(12999);
        expect(entry.sessionLoading.timedOut).toBe(false);
        vi.advanceTimersByTime(1);
        expect(entry.sessionLoading.timedOut).toBe(true);
    });

    it('reconnect attempt timeout is suspended too, on the same counter', () => {
        const { app, entry, events, pause, armAttempt } = makeApp();
        entry.reconnectAttemptId = 1;
        armAttempt.call(app, 'sid', entry, 1);

        const stop = pause.call(app, 'sid');
        vi.advanceTimersByTime(30000);
        expect(events).toEqual([]);

        stop();
        vi.advanceTimersByTime(15000);
        expect(events).toContain('abort-attempt');
    });

    it('nested pauses keep budgets suspended until the last one stops', () => {
        const { app, entry, events, pause, armTimeout } = makeApp();
        armTimeout.call(app, 'sid');
        const stopA = pause.call(app, 'sid');
        const stopB = pause.call(app, 'sid');
        stopA();
        vi.advanceTimersByTime(30000);
        expect(events).toEqual([]);
        stopB();
        vi.advanceTimersByTime(15000);
        expect(entry.sessionLoading.timedOut).toBe(true);
    });


    it('F2/F3: a stale token from a replaced budget cannot touch the new one; new waits suspend new timers', () => {
        const { app, entry, events, pause, armTimeout, armAttempt } = makeApp();
        armTimeout.call(app, 'sid');
        const staleStop = pause.call(app, 'sid'); // 旧连接的等待，永不 stop

        // 新 attach：_beginSessionLoading 换代（重置等待状态 + arm 新预算）
        app._resetUserWaitGeneration = loadTermMethod('_resetUserWaitGeneration').bind(app);
        app._beginSessionLoading = () => {}; // 不走完整 UI 路径
        app._resetUserWaitGeneration(entry);
        const freshState = { active: true, timedOut: false, lines: [] };
        entry.sessionLoading = freshState;
        armTimeout.call(app, 'sid');

        // 新连接的新等待：必须能暂停新 timer（旧 depth 不再遮蔽）
        const newStop = pause.call(app, 'sid');
        vi.advanceTimersByTime(30000);
        expect(events).toEqual([]);
        expect(freshState.timedOut).toBe(false);
        newStop();
        vi.advanceTimersByTime(15000);
        expect(freshState.timedOut).toBe(true);

        // 旧 token 这时才 stop：不得影响已超时的新预算（无新 timer、无复活）
        staleStop();
        expect(events).toContain('step:overlay_connect_timeout');
    });

    it('F4: a saved-but-exhausted budget resumes at 0ms instead of dropping the watchdog', () => {
        const { app, entry, events, pause, armTimeout } = makeApp();
        armTimeout.call(app, 'sid');
        vi.advanceTimersByTime(15000 - 1); // 距 deadline 还差 1ms
        const stop = pause.call(app, 'sid');
        vi.advanceTimersByTime(5); // deadline 已过（回调被暂停没能跑）
        stop();
        // 剩余 0：下一次 tick 立即触发超时，看门狗不丢
        vi.advanceTimersByTime(1);
        expect(entry.sessionLoading.timedOut).toBe(true);
        expect(events).toContain('step:overlay_connect_timeout');
    });

    it('a stale stop never re-arms timers for a replaced owner (new attach gets its own budget)', () => {
        const { app, entry, events, pause, armTimeout } = makeApp();
        armTimeout.call(app, 'sid');
        const stop = pause.call(app, 'sid');

        // 新 attach 换代：loading state 对象被替换，arm 了新预算
        entry.sessionLoading = { active: true, timedOut: false, lines: [] };
        armTimeout.call(app, 'sid');

        stop(); // 旧等待结束——不得触碰新 timer
        vi.advanceTimersByTime(14000);
        expect(entry.sessionLoading.timedOut).toBe(false);
        expect(events).toEqual([]);
        vi.advanceTimersByTime(1000);
        expect(entry.sessionLoading.timedOut).toBe(true);
    });
});

// ── e2e 侧 TOFU 接线 ───────────────────────────────────────
describe('e2e TOFU user-wait notification wiring', () => {
    let dom;
    let app;
    let waits;

    beforeEach(() => {
        dom = new JSDOM('<!DOCTYPE html><html><body></body></html>', { url: 'http://localhost/' });
        globalThis.window = dom.window;
        globalThis.document = dom.window.document;
        Object.defineProperty(globalThis, 'navigator', {
            value: dom.window.navigator, configurable: true,
        });
        waits = [];
        app = new E2eSession();
        app.terminals = {
            sid: { ws: { readyState: 1 }, sessionLoading: { active: true, lines: [] } },
        };
        app.sessions = [{ id: 'sid', device_id: 'dev1', device_name: 'dev1' }];
        app._pauseUserWaitBudgets = (sessionId, kind) => {
            const rec = { sessionId, kind, stopped: false };
            waits.push(rec);
            return () => { rec.stopped = true; };
        };
        app._knownHostsLoad = () => ({});
        app._knownHostsSave = () => {};
        app.t = (key) => key;
        app._e2eT = (key) => key;
        window.__omtTofu = {
            tofuContinueEnabled: ({ action, input, skipAcked }) => {
                if (action === 'commit') return /^[0-9a-f]{16}$/i.test(String(input || ''));
                if (action === 'skip') return !!skipAcked;
                if (action === 'reject') return true;
                return false;
            },
            validateBootstrapCommitInput: (input) => /^[0-9a-f]{16}$/i.test(String(input || ''))
                ? String(input).toLowerCase() : null,
            validateBootstrapTrustCodeInput: () => null,
            buildTofuPromptModel: () => ({
                bootstrap: true, deviceName: 'dev1', hostname: '',
                oldFp: null, newFp: 'fp',
            }),
        };
        window.__omtTrustedDevices = {
            probeEphemeralStorage: async () => ({ persistent: true }),
            recordAcceptance: async () => {},
            recordRotationAcceptance: async () => ({ ok: true }),
            canAcceptFingerprintChange: async () => ({ ok: true }),
        };
    });

    it('queue wait starts at enqueue, stops when the decision dequeues; ceremony opens an input wait', async () => {
        const gate = {};
        const blocker = new Promise((resolve) => { gate.resolveFirst = resolve; });
        app.__tofuDecisionQueue = blocker; // 占住队列：前一个仪式未决

        const onUserWait = (kind) => {
            const rec = { sessionId: 'sid', kind, stopped: false };
            waits.push(rec);
            return () => { rec.stopped = true; };
        };
        const second = app._knownHostsCheck(
            'dev1', 'SHA256:fp', 'dev1', undefined, undefined, null, null,
            { isValid: () => true, onUserWait },
        );
        await Promise.resolve();
        await Promise.resolve();
        // 队列被占 → 第二个决策的 queue 等待应已开始且未结束
        const queueWait = waits.find((w) => w.kind === 'trust-queue');
        expect(queueWait).toBeTruthy();
        expect(queueWait.stopped).toBe(false);

        gate.resolveFirst();
        await vi.waitFor(() => {
            // 出队（决策开始执行）→ queue 等待结束；first_seen 弹出仪式 → input 等待
            const q = waits.find((w) => w.kind === 'trust-queue');
            expect(q.stopped).toBe(true);
            expect(waits.find((w) => w.kind === 'trust-input')).toBeTruthy();
            expect(document.querySelector('[data-dialog="tofu-ceremony"]')).toBeTruthy();
        });
        void second;
    });


    it('F1: a late verification failure after the modal settled never re-opens a wait token', async () => {
        let resolveVerify;
        const gateVerify = new Promise((r) => { resolveVerify = r; });
        app._knownHostsLoad = () => ({});
        const onUserWait = (kind) => {
            const rec = { kind, stopped: false };
            waits.push(rec);
            return () => { rec.stopped = true; };
        };
        app.__tofuDecisionQueue = Promise.resolve();
        const ws = app.terminals.sid.ws;
        app.terminals.sid.e2eAuthAttempt = { ws };
        const p = app._knownHostsCheck(
            'dev1', 'SHA256:fp1', 'dev1', undefined, undefined, null, null,
            { isValid: () => true, onUserWait, owner: { sessionId: 'sid', ws, attempt: { ws } } },
        );
        await vi.waitFor(() => {
            expect(document.querySelector('[data-dialog="tofu-ceremony"]')).toBeTruthy();
        });
        const beforeCount = waits.filter((w) => w.kind === 'trust-input').length;
        expect(beforeCount).toBeGreaterThan(0);

        // 填入合法 commit 格式并点击 Continue → 进入验证（挂起）
        const input = document.getElementById('tofuCodeInput');
        input.value = '0123456789abcdef';
        input.dispatchEvent(new dom.window.Event('input', { bubbles: true }));
        const btn = document.getElementById('tofuContinueBtn');
        await vi.waitFor(() => { expect(btn.disabled).toBe(false); });
        btn.click();
        // 验证中：input 等待已停（机器段）
        await vi.waitFor(() => {
            expect(waits.filter((w) => w.kind === 'trust-input').every((w) => w.stopped)).toBe(true);
        });

        // 验证挂起期间 modal 被 owner 失效 settle（cleanup）
        app._e2eClearPendingAuth('sid', app.terminals.sid, app.terminals.sid.ws);
        await vi.waitFor(() => {
            expect(document.querySelector('[data-dialog="tofu-ceremony"]')).toBeFalsy();
        });
        // 迟到的验证失败返回：不得重新打开任何 wait token
        resolveVerify(false);
        await new Promise((r) => setTimeout(r, 20));
        const inputWaits = waits.filter((w) => w.kind === 'trust-input');
        expect(inputWaits.length).toBe(beforeCount);
        expect(inputWaits.every((w) => w.stopped)).toBe(true);
        void p;
        void gateVerify;
    });

    it('auth reply passes an owner-bound onUserWait into the trust decision', () => {
        // userWaitPause 来自 _e2eUserWaitPause helper（内部走
        // _pauseUserWaitBudgets）；onUserWait/owner 在 opts 里。
        const authFn = e2eSource.match(
            /const userWaitPause = this\._e2eUserWaitPause\(sessionId\);[\s\S]{0,900}?const tofuOk = (?:allowDirectUserPinFastPath \? true : |viewerTarget\?\.fingerprint \? true : )?await this\._knownHostsCheck\([\s\S]*?\n        \);/,
        );
        expect(authFn).toBeTruthy();
        expect(String(authFn[0])).toContain('onUserWait: userWaitPause');
        expect(String(authFn[0])).toContain('owner: { sessionId, ws, attempt: pending.attempt }');
        const helper = e2eSource.match(/_e2eUserWaitPause\(sessionId\) \{[\s\S]{0,900}?\n    \}/);
        expect(helper).toBeTruthy();
        expect(String(helper[0])).toContain('_pauseUserWaitBudgets');
    });

    it('owner invalidation settles a pending ceremony and releases the queue', async () => {
        const ws = app.terminals.sid.ws;
        app.terminals.sid.e2eAuthAttempt = { ws };
        app.__e2ePending = {
            sid: { ws, attempt: { ws } },
        };
        let valid = true;
        const decision = app._knownHostsCheck(
            'dev1', 'SHA256:fp1', 'dev1', undefined, undefined, null, null,
            { isValid: () => valid, owner: { sessionId: 'sid', ws, attempt: { ws } } },
        );
        await vi.waitFor(() => {
            expect(document.querySelector('[data-dialog="tofu-ceremony"]')).toBeTruthy();
        });

        // owner 作废（超时清理路径）：ceremony 必须 settle(false) 释放队列
        valid = false;
        app._e2eClearPendingAuth('sid', app.terminals.sid, ws);
        const settled = await Promise.race([
            decision.then((v) => ({ v })),
            new Promise((r) => setTimeout(() => r('TIMEOUT'), 200)),
        ]);
        expect(settled).not.toBe('TIMEOUT');
    });
});

// ── crypto 侧解锁等待（archive#31）─────────────────────────
describe('identity unlock user-wait notification (crypto side)', () => {
    let app;
    let waits;
    let promptGate;
    let onUserWait;

    function makeCryptoApp(invokeBehavior) {
        const inst = new CryptoSession();
        inst.t = (k) => k;
        inst._isTauri = true; // route through the native bridge branch
        inst._shellInvoke = () => async (cmd, params) => invokeBehavior(cmd, params);
        inst._cacheTauriPubkey = () => {};
        inst.showPrompt = () => new Promise((resolve) => { promptGate.resolve = resolve; });
        return inst;
    }

    beforeEach(() => {
        waits = [];
        promptGate = {};
        onUserWait = (kind) => {
            const rec = { kind, stopped: false };
            waits.push(rec);
            return () => { rec.stopped = true; };
        };
        // key-info: encrypted key；首次读抛 passphrase_required → 进解锁协调器
        const invokeBehavior = async (cmd) => {
            if (cmd === 'get_identity_key_info') return { path: '/k', fingerprint: 'fp', encrypted: true };
            if (cmd === 'get_identity_pubkey_ssh') throw new Error('passphrase_required');
            if (cmd === 'unlock_identity') return 'ssh-ed25519 AAAA unlocked';
            throw new Error('unexpected ' + cmd);
        };
        app = makeCryptoApp(invokeBehavior);
        app.__testOnUserWait = onUserWait;
    });

    it('the passphrase dialog suspends via onUserWait and resumes on submit', async () => {
        const p = app._getIdentityPublicKeySSH({ key: 'k', onUserWait: app.__testOnUserWait });
        // 队列段（短暂）先开后停；prompt 段保持挂起直到提交口令。
        await vi.waitFor(() => {
            expect(waits.some((w) => w.kind === 'identity-unlock' && !w.stopped)).toBe(true);
        });

        promptGate.resolve('correct horse battery staple');
        const pubkey = await p;
        expect(pubkey).toBe('ssh-ed25519 AAAA unlocked');
        expect(waits.every((w) => w.stopped)).toBe(true); // all intervals closed
    });


    it('F5: a showPrompt rejection does not leak the wait token', async () => {
        app.showPrompt = () => Promise.reject(new Error('dialog blew up'));
        const p = app._getIdentityPublicKeySSH({ key: 'k', onUserWait: app.__testOnUserWait })
            .catch((e) => ({ caught: e }));
        const result = await p;
        expect(result.caught).toBeTruthy();
        // prompt token 必须全部释放（无挂起计数）
        expect(waits.length).toBeGreaterThan(0);
        expect(waits.every((w) => w.stopped)).toBe(true);
    });

    it('a follower merging into the leader prompt suspends too (same-key merge)', async () => {
        const invokeBehavior = async (cmd) => {
            if (cmd === 'get_identity_key_info') return { encrypted: true };
            if (cmd === 'get_identity_pubkey_ssh') throw new Error('passphrase_required');
            if (cmd === 'unlock_identity') return 'ssh-ed25519 AAAA merged';
            throw new Error('unexpected ' + cmd);
        };
        app = makeCryptoApp(invokeBehavior);
        const ow = onUserWait;
        const leader = app._getIdentityPublicKeySSH({ key: 'a', onUserWait: ow });
        await vi.waitFor(() => { expect(promptGate.resolve).toBeTruthy(); });
        // Follower arrives while the leader's prompt is up (same coordinator
        // key — no keyRef → 'default'): it merges and suspends its own budget.
        const follower = app._getIdentityPublicKeySSH({ key: 'b', onUserWait: ow });
        await vi.waitFor(() => { expect(waits.filter((w) => !w.stopped).length).toBeGreaterThanOrEqual(2); });

        promptGate.resolve('pass');
        const [l, f] = await Promise.all([leader, follower]);
        expect(l).toBe('ssh-ed25519 AAAA merged');
        expect(f).toBe('ssh-ed25519 AAAA merged');
        expect(waits.every((w) => w.stopped)).toBe(true);
    });
});
