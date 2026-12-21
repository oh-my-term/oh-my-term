// @vitest-environment jsdom
// gitea #10: sandbox testers need a path back to the "never purchased"
// state without reinstalling the app (reinstall loses configured keys).
// The billingDebugReset remote-debug command wipes the SHELL's local
// purchase state via the billing_debug_reset Tauri command — these tests
// pin the write gate, the no-bridge failure shape, and the happy path.
import { afterEach, describe, expect, it, vi } from 'vitest';
import { buildRemoteDebugCommandHandlers } from '../remote_debug.js';

describe('billingDebugReset (gitea #10 sandbox tester reset)', () => {
    afterEach(() => {
        if (window.__TAURI__) delete window.__TAURI__;
        if (window.__omtShellBridge) delete window.__omtShellBridge;
    });

    it('refuses to run without write access', async () => {
        const handlers = buildRemoteDebugCommandHandlers({ app: {}, allowWrite: false });
        const result = await handlers.billingDebugReset();
        expect(result).toMatchObject({
            ok: false,
            error: { code: 'write_not_authorized', command: 'billingDebugReset' },
        });
    });

    it('reports a structured failure when no Tauri bridge exists', async () => {
        const handlers = buildRemoteDebugCommandHandlers({ app: {}, allowWrite: true });
        const result = await handlers.billingDebugReset();
        expect(result).toMatchObject({
            ok: false,
            error: { code: 'billing_reset_unavailable' },
        });
    });

    // codex billing plan P1-1: the bridge entry is
    // __omtShellBridge.invokeCommand (window.__TAURI__.tauri.invoke does
    // not exist on Tauri 2 — the old probe silently disabled the button).
    it('wipes via the shell command and returns the fresh entitlement', async () => {
        const calls = [];
        const impl = vi.fn(async (cmd) => { calls.push(cmd); return { tier: 'free', products: [] }; });
        window.__omtShellBridge = { invokeCommand: () => impl };
        const handlers = buildRemoteDebugCommandHandlers({ app: {}, allowWrite: true });
        const result = await handlers.billingDebugReset();
        expect(calls).toEqual(['billing_debug_reset']);
        expect(result).toEqual({ ok: true, entitlement: { tier: 'free', products: [] } });
        delete window.__omtShellBridge;
    });

    it('maps a shell failure to billing_reset_failed', async () => {
        const impl = vi.fn(async () => { throw new Error('not allowed by ACL'); });
        window.__omtShellBridge = { invokeCommand: () => impl };
        const handlers = buildRemoteDebugCommandHandlers({ app: {}, allowWrite: true });
        const result = await handlers.billingDebugReset();
        expect(result).toMatchObject({
            ok: false,
            error: { code: 'billing_reset_failed', message: 'not allowed by ACL' },
        });
        delete window.__omtShellBridge;
    });
});
