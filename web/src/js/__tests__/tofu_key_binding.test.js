// TOFU first-trust ceremony key binding (issue #210 S1).
//
// The ceremony is opened by one specific AUTH handshake: the key the user
// verifies, the key persisted into known_hosts, and the handshake allowed to
// continue must all be the SAME object. A malicious omts could open the modal
// on its own device key A, then forward the real device's legitimate AUTH
// reply (key B) — the old "latest proof wins" snapshot let the user verify
// B's commit while the ceremony pinned A as `bootstrap`.
//
// Fix under test, two layers:
//   1. submit-time binding — a refreshed proof is only usable when it belongs
//      to the same identity key the ceremony captured;
//   2. supersedence — a same-device proof under a DIFFERENT key terminates
//      the open ceremony (rejects the old handshake); the incumbent pinned
//      key is exempt so a live rotation ceremony survives old-key traffic.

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

const DEVICE = 'device-binding-1';
const COMMIT = '0123456789abcdef';
const FP_A = 'SHA256:attacker-fp';
const FP_B = 'SHA256:real-device-fp';

const keyA = new Uint8Array(32).fill(1); // attacker device identity
const keyB = new Uint8Array(32).fill(9); // real device identity

function b32(bytes) {
    return btoa(String.fromCharCode(...bytes));
}

async function proofFor(pubkeyRaw) {
    return await tofuPrompt.bootstrapFingerprintFromCommit(pubkeyRaw, COMMIT);
}

async function openBootstrapModal(app, capturedPubkeyB64, opts = null) {
    const verifyCalls = [];
    const orig = app._verifyBootstrapCommit;
    app._verifyBootstrapCommit = async function (...args) {
        const result = await orig.apply(this, args);
        verifyCalls.push({ args, result });
        return result;
    };
    const promise = app._knownHostsCheckDecision(
        DEVICE, FP_A, 'review-device', '', null,
        capturedPubkeyB64, new Uint8Array(0), opts,
    );
    let overlay = null;
    for (let i = 0; i < 20 && !overlay; i++) {
        overlay = document.querySelector('[data-dialog="tofu-ceremony"]');
        if (!overlay) await new Promise((r) => setTimeout(r, 10));
    }
    if (!overlay) throw new Error('bootstrap TOFU modal did not open');
    return { promise, overlay, verifyCalls };
}

async function submitCommit(overlay, commit = COMMIT) {
    const input = overlay.querySelector('#tofuCodeInput');
    input.value = commit;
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

function savedPin() {
    return JSON.parse(localStorage.getItem('omt_known_hosts') || '{}')[DEVICE];
}

// Emulates exactly what _e2eHandleAuthReply does when a later AUTH reply for
// the same device passes signature verification: refresh the latest-wins
// proof snapshot, then run the supersedence check.
async function laterAuthReply(app, pubkeyRaw, fingerprint) {
    app._e2eLatestAuthProof = {
        deviceId: DEVICE,
        verifiedPubkeyRawB64: b32(pubkeyRaw),
        bootstrapFingerprint: await proofFor(pubkeyRaw),
    };
    app._e2eSupersedeOpenCeremonyIfStale(DEVICE, fingerprint, b32(pubkeyRaw));
}

describe('TOFU ceremony key binding — issue #210 S1', () => {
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
        // migrateKnownHostsEntry lives in trust.js, which is not bundled into
        // Session — pass entries through so _knownHostsLoad works here.
        app.migrateKnownHostsEntry = (entry) => entry;
        // trust.js is not bundled into Session; pin the decision to first_seen
        // and use a realistic entry shape so the persisted pin can be asserted.
        app.resolveKnownHostsDecision = (known, incoming) => ({
            action: 'first_seen',
            entry: {
                fingerprint: incoming.fingerprint,
                device_name: incoming.device_name,
                hostname: incoming.hostname,
                first_seen: '2026-09-09T00:00:00.000Z',
                last_seen: '2026-09-09T00:00:00.000Z',
            },
        });
        app.applyBootstrapVerification = (entry, nowIso, mode) => ({
            ...entry,
            verification: mode === 'rotation' ? 'rotation' : 'bootstrap',
            verified_at: nowIso || null,
        });
        app._postTrustEvent = () => {};
        app.currentSessionId = null;
    });

    it('A/B attack: a different-key AUTH reply kills the open ceremony before any verdict', async () => {
        const { promise } = await openBootstrapModal(app, b32(keyA));
        expect(app._e2eActiveTofuCeremony).not.toBeNull();

        // Real device's legitimate AUTH reply arrives while the attacker-key
        // modal is open — the handler must invalidate the ceremony. The
        // 'superseded' verdict lets the stale reply exit SILENTLY: calling
        // _e2eReject here would tear down the pending that the replacement
        // handshake (key B) still shares and needs.
        await laterAuthReply(app, keyB, FP_B);

        expect(await promise).toBe('superseded');
        expect(app._e2eActiveTofuCeremony).toBeNull();
        // Fail closed: nothing pinned for the device under either key.
        expect(savedPin()).toBeUndefined();
    });

    it('a stale queued decision exits before opening any modal', async () => {
        let valid = false; // auth attempt already replaced while queued
        const promise = app._knownHostsCheckDecision(
            DEVICE, FP_A, 'review-device', '', null, b32(keyA), new Uint8Array(0),
            { isValid: () => valid },
        );
        expect(await promise).toBe(false);
        expect(document.querySelector('[data-dialog="tofu-ceremony"]')).toBeNull();
        expect(app._e2eActiveTofuCeremony).toBeNull();
        expect(savedPin()).toBeUndefined();
    });

    it('a verdict whose auth attempt was replaced before the pin write is discarded', async () => {
        let valid = true;
        let releaseAcceptance;
        window.__omtTrustedDevices.recordAcceptance = () => new Promise((resolve) => {
            releaseAcceptance = resolve;
        });
        const { promise, overlay } = await openBootstrapModal(
            app, b32(keyA), { isValid: () => valid },
        );

        app._e2eLatestAuthProof = {
            deviceId: DEVICE,
            verifiedPubkeyRawB64: b32(keyA),
            bootstrapFingerprint: await proofFor(keyA),
        };
        await submitCommit(overlay);
        // Verdict accepted; the decision is now parked inside
        // recordAcceptance. Replace the auth attempt before the pin write.
        valid = false;
        releaseAcceptance();

        expect(await promise).toBe(false);
        expect(savedPin()).toBeUndefined();
    });

    it('A/B attack: submitting the real device commit verifies the CAPTURED key, never the newer one', async () => {
        const { promise, overlay, verifyCalls } = await openBootstrapModal(app, b32(keyA));

        // Same-device newer proof from key B, but the invalidation layer is
        // bypassed in this scenario — the submit-time binding is the second
        // line of defense and must hold on its own.
        app._e2eLatestAuthProof = {
            deviceId: DEVICE,
            verifiedPubkeyRawB64: b32(keyB),
            bootstrapFingerprint: await proofFor(keyB),
        };

        // User types the REAL device's commit (the only commit they can read
        // off a console). Pre-fix this verified against B and pinned A.
        await submitCommit(overlay);

        expect(verifyCalls).toHaveLength(1);
        // Verification object = the ceremony's captured key A...
        expect(verifyCalls[0].args[1]).toBe(b32(keyA));
        // ...with A's captured (empty) proof, never B's.
        expect(verifyCalls[0].args[3]).toEqual(new Uint8Array(0));
        expect(verifyCalls[0].result.ok).toBe(false);
        // Nothing leaked into the pin.
        expect(savedPin()).toBeUndefined();
        expect(await rejectAndSettle(overlay, promise)).toBe(false);
    });

    it('same-key proof refresh is the legitimate recovery and pins exactly the verified object', async () => {
        const { promise, overlay, verifyCalls } = await openBootstrapModal(app, b32(keyA));

        // Device ran `omtc init --bootstrap-only` after pairing began: same
        // identity key, proof goes from empty to present.
        app._e2eLatestAuthProof = {
            deviceId: DEVICE,
            verifiedPubkeyRawB64: b32(keyA),
            bootstrapFingerprint: await proofFor(keyA),
        };

        await submitCommit(overlay);

        expect(await promise).toBe(true);
        expect(verifyCalls).toHaveLength(1);
        expect(verifyCalls[0].args[1]).toBe(b32(keyA));
        expect(verifyCalls[0].args[3]).toEqual(app._e2eLatestAuthProof.bootstrapFingerprint);
        expect(verifyCalls[0].result.ok).toBe(true);

        // Verified object == pinned object: same fingerprint and same raw key.
        const pin = savedPin(app);
        expect(pin.fingerprint).toBe(FP_A);
        expect(pin.pubkey_raw_b64).toBe(b32(keyA));
        expect(pin.verification).toBe('bootstrap');
    });

    it('user rejection persists nothing', async () => {
        const { promise, overlay } = await openBootstrapModal(app, b32(keyA));
        expect(await rejectAndSettle(overlay, promise)).toBe(false);
        expect(savedPin()).toBeUndefined();
    });

    describe('_e2eProofSupersedesOpenCeremony', () => {
        function openCeremony(pubkeyB64) {
            app._e2eActiveTofuCeremony = {
                deviceId: DEVICE,
                verifiedPubkeyRawB64: pubkeyB64,
                invalidate: () => {},
            };
        }

        it('same key refresh does not supersede', () => {
            openCeremony(b32(keyA));
            expect(app._e2eProofSupersedesOpenCeremony(DEVICE, FP_A, b32(keyA))).toBe(false);
        });

        it('same device different key supersedes', () => {
            openCeremony(b32(keyA));
            expect(app._e2eProofSupersedesOpenCeremony(DEVICE, FP_B, b32(keyB))).toBe(true);
        });

        it('different device does not supersede', () => {
            openCeremony(b32(keyA));
            expect(app._e2eProofSupersedesOpenCeremony('device-other', FP_B, b32(keyB))).toBe(false);
        });

        it('the incumbent pinned key does not supersede a live rotation ceremony', () => {
            // known_hosts pins key B; a rotation ceremony for its successor
            // key A is open. Old-key traffic from the trusted device must
            // not kill the rotation prompt.
            localStorage.setItem('omt_known_hosts', JSON.stringify({
                [DEVICE]: { fingerprint: FP_B, pubkey_raw_b64: b32(keyB) },
            }));
            openCeremony(b32(keyA));
            expect(app._e2eProofSupersedesOpenCeremony(DEVICE, FP_B, b32(keyB))).toBe(false);
        });

        it('legacy pin (fingerprint only, no pubkey_raw) is still recognized as the incumbent', () => {
            localStorage.setItem('omt_known_hosts', JSON.stringify({
                [DEVICE]: { fingerprint: FP_B },
            }));
            openCeremony(b32(keyA));
            expect(app._e2eProofSupersedesOpenCeremony(DEVICE, FP_B, b32(keyB))).toBe(false);
        });
    });
});
