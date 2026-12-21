// @vitest-environment jsdom
// #239 R2: the first TYPE_CREATE must be bound to the device identity the
// user approved — not to the relay-controlled session record.
//
// Attack this closes: the user approves a create on device A (pinned key
// KA). omts re-routes the attach to device B (authorized for the same
// user, pinned KB) and completes the E2E handshake with B; today the
// create fires on B before the ack binding check can refuse it (and the
// manual record check is bypassable because omts can rewrite
// sess.device_id after AUTH). The fix captures the approved device's
// TOFU-pinned pubkey at approval time and refuses to send unless it equals
// the peer key the handshake cryptographically verified.
//
// Mixed idioms, matching the repo:
//  - structural source checks for the e2e.js mixin (not importable);
//  - a functional test for the tools.js pending registry (importable).

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { readFileSync } from 'fs';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const e2eSrc = readFileSync(join(__dirname, '..', 'e2e.js'), 'utf-8');
const toolsSrc = readFileSync(join(__dirname, '..', 'agent', 'tools.js'), 'utf-8');
const sessionsSrc = readFileSync(join(__dirname, '..', 'sessions.js'), 'utf-8');
const panelSrc = readFileSync(join(__dirname, '..', 'agent_panel.js'), 'utf-8');

function extractMethod(src, name) {
    const re = new RegExp(`${name}\\s*\\([^)]*\\)\\s*\\{([\\s\\S]*?)\\n    \\}`);
    const m = src.match(re);
    return m ? m[1] : null;
}

describe('R2: intents capture the approved device identity at approval time', () => {
    it('agent pending stores the approved pubkey, captured from the device pin', () => {
        const body = extractMethod(toolsSrc, 'export function registerPendingCreate');
        expect(body).not.toBeNull();
        // Round 2: the null key no longer auto-passes — the entry records
        // HOW it was unpinned so the send gate can demand a fresh ceremony.
        expect(body).toMatch(/const approvedPubkeyRawB64 = approvedDevicePubkeyB64\(String\(deviceId \|\| ''\)\)/);
        expect(body).toMatch(/approvedUnpinned: !approvedPubkeyRawB64/);
    });

    it('agent pending exposes the approved pubkey to the send gate', () => {
        const body = extractMethod(toolsSrc, 'export function agentPendingCreateFor');
        expect(body).not.toBeNull();
        expect(body).toMatch(/approvedPubkeyRawB64: entry\.approvedPubkeyRawB64/);
        expect(body).toMatch(/approvedUnpinned: entry\.approvedUnpinned === true/);
    });

    it('manual local create record stores + returns the approved pubkey and unpinned marker', () => {
        const reg = extractMethod(sessionsSrc, '_registerLocalCreate');
        expect(reg).not.toBeNull();
        expect(reg).toMatch(/approvedPubkeyRawB64/);
        expect(reg).toMatch(/approvedUnpinned: !approvedPubkeyRawB64/);
        const peek = extractMethod(sessionsSrc, '_peekLocalCreate');
        expect(peek).not.toBeNull();
        expect(peek).toMatch(/approvedPubkeyRawB64: entry\.approvedPubkeyRawB64 \|\| null/);
        expect(peek).toMatch(/approvedUnpinned: entry\.approvedUnpinned === true/);
        const freeze = extractMethod(sessionsSrc, '_freezeLocalCreatePubkey');
        expect(freeze).not.toBeNull();
        expect(freeze).toMatch(/approvedUnpinned = false/);
    });
});

describe('R2: TYPE_CREATE send gate binds to the verified peer', () => {
    const body = extractMethod(e2eSrc, 'async _e2eHandleSessionKey');

    it('matches a verified Ed25519 or P-384 peer against the approved key', () => {
        const helper = extractMethod(e2eSrc, '_e2eCreateTargetBinding');
        expect(helper).not.toBeNull();
        const bind = new Function('sessionId', 'approvedPubkeyRawB64', 'approvedUnpinned', 'approvedDirectFingerprint', helper);
        const check = (pubkeyRaw, approved) => bind.call({
            _e2e: { sid: { pubkeyRaw } },
        }, 'sid', approved, false);
        for (const size of [32, 97]) {
            const peer = new Uint8Array(size).fill(4);
            const approved = btoa(String.fromCharCode(...peer));
            expect(check(peer, approved).ok).toBe(true);
            expect(check(new Uint8Array(size), approved).ok).toBe(false);
            expect(check(null, approved).ok).toBe(false);
            expect(check(new Uint8Array(31), approved).ok).toBe(false);
        }
    });

    it('requires the approved direct fingerprint and the authenticated device fingerprint to match', () => {
        const helper = extractMethod(e2eSrc, '_e2eCreateTargetBinding');
        const bind = new Function('sessionId', 'approvedPubkeyRawB64', 'approvedUnpinned', 'approvedDirectFingerprint', helper);
        const check = (verifiedDeviceFingerprint, approved, configured = 'SHA256:one') => bind.call({
            _e2e: { sid: { verifiedDeviceFingerprint } },
            terminals: { sid: { deviceViewerTarget: { fingerprint: configured } } },
        }, 'sid', null, true, approved);
        expect(check('SHA256:one', 'SHA256:one').ok).toBe(true);
        expect(check('SHA256:two', 'SHA256:one').ok).toBe(false);
        expect(check('SHA256:one', null).ok).toBe(false);
        expect(check('SHA256:one', 'SHA256:one', null).ok).toBe(false);
    });

    it('round 2: a null approved key is no longer an auto-pass', () => {
        const helper = extractMethod(e2eSrc, '_e2eCreateTargetBinding');
        // The old bypass line must be gone.
        expect(helper).not.toMatch(/return \{ ok: true, unpinned: true \}/);
        // Unpinned-at-approval proceeds ONLY over a fresh user-visible
        // TOFU ceremony on THIS connection...
        expect(helper).toMatch(/approvedUnpinned === true/);
        expect(helper).toMatch(/tofuFresh !== true/);
        // ...and the stale / tampered shape (no key, no marker) refuses.
        expect(helper).toMatch(/approval record carries no target binding/);
    });

    it('the handshake records whether its trust decision was a fresh ceremony', () => {
        // AUTH handler passes a decisionOut sink into the TOFU check...
        expect(e2eSrc).toMatch(/decisionOut: tofuDecision/);
        // ...the check records the decision action into it...
        expect(e2eSrc).toMatch(/opts\.decisionOut\.action = decision\.action/);
        // ...and 'match' (silent fast path) never counts as fresh.
        expect(e2eSrc).toMatch(
            /tofuDecision\.action === 'first_seen' \|\| tofuDecision\.action === 'changed'/
        );
        // The session state carries the flag the binding gate reads.
        expect(e2eSrc).toMatch(/tofuFresh,/);
    });

    it('the agent branch gates the send on the binding', () => {
        expect(body).not.toBeNull();
        expect(body).toMatch(
            /const agentBind = pendingCreate\s*\?\s*this\._e2eCreateTargetBinding\(sessionId, pendingCreate\.approvedPubkeyRawB64,\s*pendingCreate\.approvedUnpinned === true\)\s*: null;/
        );
        expect(body).toMatch(/pendingCreate && agentBind && !agentBind\.ok/);
        // A refused agent create must kill the attempt (no later attach can
        // materialize it) — never fall through to sending.
        expect(body).toMatch(/this\._agentMarkCreateAbandoned\?\.\(sessionId\)/);
        // An unpinned target bound over a fresh ceremony freezes the
        // confirmed key so a reconnect retry compares keys, not ceremonies.
        expect(body).toMatch(/this\._agentFreezeApprovedPubkey\?\.\(sessionId, agentBind\.freezePubkeyB64\)/);
    });

    it('the manual branch gates the send on the binding', () => {
        expect(body).toMatch(
            /const localBind = this\._e2eCreateTargetBinding\(\s*sessionId, localCreate\.approvedPubkeyRawB64,\s*localCreate\.approvedUnpinned === true,\s*localCreate\.approvedDirectFingerprint\);/
        );
        expect(body).toMatch(/if \(!localBind\.ok\)/);
        expect(body).toMatch(/Create refused: the connected device is not the approved one/);
        expect(body).toMatch(/this\._freezeLocalCreatePubkey\?\.\(sessionId, localBind\.freezePubkeyB64\)/);
    });

    it('panel exposes the abandon + freeze hooks the create path uses', () => {
        expect(panelSrc).toMatch(/_agentMarkCreateAbandoned\(sessionId\)/);
        expect(panelSrc).toMatch(/_agentFreezeApprovedPubkey\(sessionId, pubkeyB64\)/);
        expect(panelSrc).toMatch(/tools\.freezeApprovedPubkey/);
    });
});

// Functional: the pending registry round-trips the captured key.
describe('R2: registerPendingCreate captures the pinned key', () => {
    let tools;

    beforeEach(async () => {
        vi.resetModules();
        tools = await import(join(__dirname, '..', 'agent', 'tools.js'));
        localStorage.setItem('omt_known_hosts', JSON.stringify({
            'dev-a': { fingerprint: 'SHA256:aaa', pubkey_raw_b64: 'AAA=' },
        }));
    });

    afterEach(() => {
        vi.useRealTimers();
        localStorage.clear();
    });

    it('captures the pinned pubkey keyed by the approved deviceId', async () => {
        const app = {};
        const reg = tools.registerPendingCreate(app, 'sid-1', {
            nonce: new Uint8Array(32),
            deviceId: 'dev-a',
            state: {},
            params: { cmd: 'echo hi' },
            ttlMs: 5_000,
        });
        const pending = tools.agentPendingCreateFor(app, 'sid-1');
        expect(pending).not.toBeNull();
        // The captured value is whatever the (stubbed) store held for dev-a.
        expect(pending.approvedPubkeyRawB64).toBe('AAA=');
        reg.cancel();
    });

    it('an unpinned device yields a null approved key (TOFU binds instead)', async () => {
        const app = {};
        const reg = tools.registerPendingCreate(app, 'sid-2', {
            nonce: new Uint8Array(32),
            deviceId: 'dev-unknown',
            state: {},
            params: { cmd: 'echo hi' },
            ttlMs: 5_000,
        });
        const pending = tools.agentPendingCreateFor(app, 'sid-2');
        expect(pending.approvedPubkeyRawB64).toBeNull();
        expect(pending.approvedUnpinned).toBe(true);
        reg.cancel();
    });

    it('freezeApprovedPubkey pins the ceremony-confirmed key into the live entry', async () => {
        const app = {};
        const reg = tools.registerPendingCreate(app, 'sid-freeze', {
            nonce: new Uint8Array(32),
            deviceId: 'dev-unknown',
            state: {},
            params: { cmd: 'echo hi' },
            ttlMs: 5_000,
        });
        expect(tools.agentPendingCreateFor(app, 'sid-freeze').approvedUnpinned).toBe(true);
        tools.freezeApprovedPubkey(app, 'sid-freeze', 'QQo=');
        const frozen = tools.agentPendingCreateFor(app, 'sid-freeze');
        expect(frozen.approvedPubkeyRawB64).toBe('QQo=');
        expect(frozen.approvedUnpinned).toBe(false);
        reg.cancel();
    });

    it('freezeApprovedPubkey is a no-op for an unknown or expired entry', async () => {
        const app = {};
        tools.freezeApprovedPubkey(app, 'sid-absent', 'QQo=');
        expect(tools.agentPendingCreateFor(app, 'sid-absent')).toBeNull();
        const reg = tools.registerPendingCreate(app, 'sid-expired', {
            nonce: new Uint8Array(32), deviceId: 'dev-a', state: {}, params: {}, ttlMs: 1,
        });
        await new Promise((r) => setTimeout(r, 20));
        tools.freezeApprovedPubkey(app, 'sid-expired', 'QQo=');
        expect(tools.agentPendingCreateFor(app, 'sid-expired')).toBeNull();
        reg.cancel();
    });
});
