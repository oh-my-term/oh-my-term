// One omtc key rotation must cost exactly ONE ceremony prompt and ONE
// tofu_acceptance_log entry, no matter how many sessions race the reconnect.
//
// 2026-09-08 incident: upgrading one omtc with many sessions open tripped
// "you have accepted 3 device-key rotations in the last 24 hours". Two bugs
// compounded:
//   1) every concurrent ceremony recorded its own log entry — the gate check
//      at ceremony-open time was stale by accept time (second tab / parallel
//      reconnect passed the check before the first tab recorded). Fixed by
//      recordRotationAcceptance's atomic check+record; the twin case
//      (per_device_locked carrying the SAME fingerprint) proceeds without a
//      second entry, anything else fails closed.
//   2) concurrent ceremonies clobbered each other's modal DOM (the later
//      overlay removed the earlier one) and left the earlier promises
//      pending forever, wedging those sessions. Fixed by serializing trust
//      decisions through __tofuDecisionQueue; each waiter re-reads
//      known_hosts, so a session queued behind the twin that already
//      accepted short-circuits as `match` — one prompt total.
//
// Harness mirrors e2e_known_hosts_pubkey_raw.test.js: trust.js + e2e.js are
// class-body fragments merged into one class; the modal and the IDB-backed
// gate are stubbed (their real behavior is pinned in trusted_devices.test.js).

import { describe, test, expect, beforeEach } from 'vitest';
import { readFileSync } from 'fs';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const e2eSource   = readFileSync(join(__dirname, '..', 'e2e.js'),   'utf-8');
const trustSource = readFileSync(join(__dirname, '..', 'trust.js'), 'utf-8');

const Session = new Function(`
    class Session {
${trustSource}
${e2eSource}
    }
    return Session;
`)();

const DEVICE_ID = 'dev-abc';
const OLD_FP = 'SHA256:old';
const NEW_FP = 'SHA256:new';

function installLocalStorage() {
    const store = new Map();
    globalThis.localStorage = {
        getItem: (k) => (store.has(k) ? store.get(k) : null),
        setItem: (k, v) => { store.set(k, String(v)); },
        removeItem: (k) => { store.delete(k); },
        clear: () => { store.clear(); },
    };
    return store;
}

function seedRotatedHost(store) {
    store.set('omt_known_hosts', JSON.stringify({
        [DEVICE_ID]: {
            fingerprint:  OLD_FP,
            device_name:  'dev',
            hostname:     'host',
            first_seen:   '2026-01-01T00:00:00.000Z',
            last_seen:    '2026-01-01T00:00:00.000Z',
            signed:       true,
            verification: 'bootstrap',
        },
    }));
}

function buildSession({ recordResult, recordCalls, modalCalls }) {
    const s = new Session();
    globalThis.window = globalThis.window || {};
    globalThis.window.__omtTrustedDevices = {
        probeEphemeralStorage: async () => ({ persistent: true }),
        canAcceptFingerprintChange: async () => ({ ok: true }),
        recordAcceptance: async () => {},
        recordRotationAcceptance: async () => {
            recordCalls.count += 1;
            return typeof recordResult === 'function'
                ? recordResult() : { ok: true };
        },
    };
    globalThis.window.__omtTofu = {
        buildTofuPromptModel: (args) => ({ ...args }),
    };
    s._showTofuModal = async () => { modalCalls.count += 1; return true; };
    s._postTrustEvent = () => {};
    return s;
}

function readHosts(store) {
    return JSON.parse(store.get('omt_known_hosts'));
}

describe('one rotation → one prompt, one acceptance record', () => {
    let store;
    let recordCalls;
    let modalCalls;

    beforeEach(() => {
        store = installLocalStorage();
        seedRotatedHost(store);
        recordCalls = { count: 0 };
        modalCalls = { count: 0 };
    });

    test('N concurrent changed-ceremonies for one device prompt once, record once', async () => {
        const s = buildSession({ recordCalls, modalCalls });
        const connect = () => s._knownHostsCheck(
            DEVICE_ID, NEW_FP, 'dev', 'host', null, 'NEW-B64',
        );
        const results = await Promise.all([connect(), connect(), connect()]);

        expect(results).toEqual([true, true, true]);
        expect(modalCalls.count).toBe(1);
        expect(recordCalls.count).toBe(1);
        const saved = readHosts(store)[DEVICE_ID];
        expect(saved.fingerprint).toBe(NEW_FP);
        expect(saved.verification).toBe('rotation');
    });

    test('cross-tab twin at record time: per_device_locked with the SAME fingerprint still anchors', async () => {
        // The open-time gate passed here, but by accept time the twin tab had
        // already recorded this exact rotation. We must complete our own
        // known_hosts write and proceed — refusing here re-opens a ceremony
        // on the next reconnect and re-prompts the user for the same key.
        const s = buildSession({
            recordCalls,
            modalCalls,
            recordResult: () => ({
                ok: false,
                reason: 'per_device_locked',
                unlockAt: 4294967296,
                recordedFingerprint: NEW_FP,
            }),
        });
        const ok = await s._knownHostsCheck(
            DEVICE_ID, NEW_FP, 'dev', 'host', null, 'NEW-B64',
        );

        expect(ok).toBe(true);
        const saved = readHosts(store)[DEVICE_ID];
        expect(saved.fingerprint).toBe(NEW_FP);
        expect(saved.verification).toBe('rotation');
    });

    test('record refused for a DIFFERENT fingerprint → fail closed', async () => {
        // per_device_locked anchored some other key — not our rotation.
        // Anchoring our fingerprint without a gate slot would defeat the cap.
        const s = buildSession({
            recordCalls,
            modalCalls,
            recordResult: () => ({
                ok: false,
                reason: 'per_device_locked',
                unlockAt: 4294967296,
                recordedFingerprint: 'SHA256:unrelated',
            }),
        });
        const ok = await s._knownHostsCheck(
            DEVICE_ID, NEW_FP, 'dev', 'host', null, 'NEW-B64',
        );

        expect(ok).toBe(false);
        // The stale pin must survive a failed rotation.
        expect(readHosts(store)[DEVICE_ID].fingerprint).toBe(OLD_FP);
    });

    test('cap filled by other devices between gate-check and accept → fail closed', async () => {
        const s = buildSession({
            recordCalls,
            modalCalls,
            recordResult: () => ({
                ok: false,
                reason: 'rolling_cap_exceeded',
                cap: 3,
                observed: 3,
            }),
        });
        const ok = await s._knownHostsCheck(
            DEVICE_ID, NEW_FP, 'dev', 'host', null, 'NEW-B64',
        );

        expect(ok).toBe(false);
        expect(readHosts(store)[DEVICE_ID].fingerprint).toBe(OLD_FP);
    });
});
