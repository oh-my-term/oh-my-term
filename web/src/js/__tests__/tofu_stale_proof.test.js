// Bootstrap TOFU stale-proof guard.
//
// A first_seen TOFU modal captures the AUTH round it opened on. When omtc
// had no bootstrap-commit yet that round's proof is legally empty
// (AUTH_REPLY omits the field), and a later AUTH — after the device ran
// `omtc init --bootstrap-only` — starts carrying a 32-byte proof. The
// still-open modal must verify against the newest signed proof
// (_e2eLatestAuthProof), not its stale snapshot; otherwise the user is
// stuck on the "upgrade omtc" error forever. Regression for the
// stale-dialog finding in the 2026-09-09 win-test rig investigation.

import { describe, it, expect, beforeEach } from 'vitest';
import { readSource } from './helpers/source.js';
import { JSDOM } from 'jsdom';
import * as tofuPrompt from '../tofu_prompt.js';

const e2eSource = readSource('js/e2e.js');

const Session = new Function(`
    class Session {
${e2eSource}
    }
    return Session;
`)();

const DEVICE = 'device-review-1';
const COMMIT = '0123456789abcdef';

// 32-byte proof that genuinely binds `pubkeyRaw` to COMMIT, so
// _verifyBootstrapCommit's constant-time compare passes for the latest-proof
// scenario.
async function proofFor(pubkeyRaw) {
    return await tofuPrompt.bootstrapFingerprintFromCommit(pubkeyRaw, COMMIT);
}

function b32(bytes) {
    return btoa(String.fromCharCode(...bytes));
}

async function openBootstrapModal(app, capturedPubkeyB64) {
    const verifyCalls = [];
    const orig = app._verifyBootstrapCommit;
    app._verifyBootstrapCommit = async function (...args) {
        const result = await orig.apply(this, args);
        verifyCalls.push({ args, result });
        return result;
    };
    const promise = app._knownHostsCheckDecision(
        DEVICE, 'SHA256:device-fp', 'review-device', '', null,
        capturedPubkeyB64, new Uint8Array(0),
    );
    let overlay = null;
    for (let i = 0; i < 20 && !overlay; i++) {
        overlay = document.querySelector('[data-dialog="tofu-ceremony"]');
        if (!overlay) await new Promise((r) => setTimeout(r, 10));
    }
    if (!overlay) throw new Error('bootstrap TOFU modal did not open');
    return { promise, overlay, verifyCalls };
}

async function submitCommit(overlay) {
    const input = overlay.querySelector('#tofuCodeInput');
    input.value = COMMIT;
    input.dispatchEvent(new window.Event('input', { bubbles: true }));
    overlay.querySelector('#tofuContinueBtn').click();
    await new Promise((resolve) => setTimeout(resolve, 20));
}

// A failed verify keeps the modal open by design; finish the ceremony via the
// bottom Reject button so the awaited promise settles.
async function rejectAndSettle(overlay, promise) {
    const reject = overlay.querySelector('#tofuRejectBtn');
    reject.click();
    return await promise;
}

describe('bootstrap TOFU modal — latest signed proof wins over stale snapshot', () => {
    let dom;
    let app;

    beforeEach(async () => {
        dom = new JSDOM('<!DOCTYPE html><html><body></body></html>', { url: 'https://tofu.test/' });
        globalThis.window = dom.window;
        globalThis.document = dom.window.document;
        globalThis.localStorage = dom.window.localStorage;
        window.__omtTofu = tofuPrompt;
        window.__omtTrustedDevices = {
            probeEphemeralStorage: async () => ({ persistent: true }),
            recordAcceptance: async () => {},
        };
        app = new Session();
        app.t = (key) => key;
        app._escHtml = (value) => String(value ?? '');
        // trust.js is not bundled into Session; pin the decision to first_seen
        // (empty known_hosts on a real page) and inline its pure entry tagger.
        app.resolveKnownHostsDecision = () => ({ action: 'first_seen' });
        app.applyBootstrapVerification = (entry, nowIso, mode) => ({
            ...entry,
            verification: mode === 'rotation' ? 'rotation' : 'bootstrap',
            verified_at: nowIso || null,
        });
        app._postTrustEvent = () => {};
        app.currentSessionId = null;
    });

    it('verifies against the newest signed proof when a later AUTH carries one', async () => {
        const stalePubkey = new Uint8Array(32).fill(1);
        const { promise, overlay, verifyCalls } = await openBootstrapModal(app, b32(stalePubkey));

        // A later AUTH round (device ran init --bootstrap-only) delivers a
        // bound proof for its own key. Issue #210 S1: "its own key" — the
        // recovery path only refreshes the proof for the SAME identity key
        // the ceremony opened on; a different key is a different handshake
        // object (covered in tofu_key_binding.test.js).
        app._e2eLatestAuthProof = {
            deviceId: DEVICE,
            verifiedPubkeyRawB64: b32(stalePubkey),
            bootstrapFingerprint: await proofFor(stalePubkey),
        };

        await submitCommit(overlay);

        const result = await promise;
        expect(result).toBe(true);
        expect(verifyCalls).toHaveLength(1);
        // Newest proof for the same key — never mixed with the captured round.
        expect(verifyCalls[0].args[1]).toBe(b32(stalePubkey));
        expect(verifyCalls[0].args[3]).toEqual(app._e2eLatestAuthProof.bootstrapFingerprint);
        expect(verifyCalls[0].result.ok).toBe(true);
    });

    it('stays fail-closed on the captured proof when no newer round arrived', async () => {
        const stalePubkey = new Uint8Array(32).fill(1);
        const { promise, overlay, verifyCalls } = await openBootstrapModal(app, b32(stalePubkey));

        await submitCommit(overlay);

        expect(verifyCalls[0].args[1]).toBe(b32(stalePubkey));
        expect(verifyCalls[0].args[3]).toEqual(new Uint8Array(0));
        expect(verifyCalls[0].result).toEqual({ ok: false, reason: 'omtc_upgrade_required' });
        expect(await rejectAndSettle(overlay, promise)).toBe(false);
    });

    it('ignores a latest proof belonging to a different device', async () => {
        const stalePubkey = new Uint8Array(32).fill(1);
        const { promise, overlay, verifyCalls } = await openBootstrapModal(app, b32(stalePubkey));

        const otherPubkey = new Uint8Array(32).fill(9);
        app._e2eLatestAuthProof = {
            deviceId: 'device-other',
            verifiedPubkeyRawB64: b32(otherPubkey),
            bootstrapFingerprint: await proofFor(otherPubkey),
        };

        await submitCommit(overlay);

        expect(verifyCalls[0].args[1]).toBe(b32(stalePubkey));
        expect(verifyCalls[0].args[3]).toEqual(new Uint8Array(0));
        expect(await rejectAndSettle(overlay, promise)).toBe(false);
    });
});
