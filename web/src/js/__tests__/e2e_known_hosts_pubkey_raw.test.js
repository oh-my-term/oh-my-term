// Task 5 (issue #53) — pubkey_raw_b64 persistence in the known_hosts pipeline.
//
// Task 4 (e2e_auth_reply_signature.test.js) verifies the AUTH_REPLY
// ecdh_signature but does NOT write. Task 5 wires the persistence so a
// sig-verified raw identity key is pinned into omt_known_hosts, and future
// AUTH_REPLYs that downgrade to legacy (no ecdh_signature) are rejected
// because the pin exists (see Task 4's legacy_reject_when_prior_pin_exists).
//
// Tests here cover:
//   A) trust.js migrateKnownHostsEntry — backfill pubkey_raw_b64:null for
//      both pre-verification-field and post-verification-field entries.
//   B) e2e.js _knownHostsCheck — the three write sites (match, first_seen,
//      changed) pin verifiedPubkeyRawB64 when supplied, and never downgrade
//      an already-pinned entry to null when called without it (legacy path).
//
// Harness: e2e.js expects this.{migrateKnownHostsEntry,resolveKnownHostsDecision,
// applySkipVerification,applyBootstrapVerification} to live on the same class
// instance (Rollup merges them in the single-file bundle). We replicate that
// by concatenating trust.js + e2e.js class-body fragments into one wrapper.

import { describe, test, expect, beforeEach } from 'vitest';
import { readFileSync } from 'fs';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';
import { bootstrapFingerprintFromCommit } from '../tofu_prompt.js';

const __dirname = dirname(fileURLToPath(import.meta.url));
const e2eSource   = readFileSync(join(__dirname, '..', 'e2e.js'),   'utf-8');
const trustSource = readFileSync(join(__dirname, '..', 'trust.js'), 'utf-8');

// Combine both class-body fragments into one class. Methods referenced via
// `this.migrateKnownHostsEntry(...)` / `this.applyBootstrapVerification(...)`
// from e2e.js find their trust.js siblings on the same prototype.
const Session = new Function(`
    class Session {
${trustSource}
${e2eSource}
    }
    return Session;
`)();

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

// Stub TrustedDevices (`window.__omtTrustedDevices`) and TOFU helpers
// (`window.__omtTofu`) with a minimal surface — _knownHostsCheck reads them
// before invoking `_showTofuModal`, and falls back to fail-closed if absent.
function installTofuStubs({ tofuResult }) {
    globalThis.window = globalThis.window || {};
    globalThis.window.__omtTrustedDevices = {
        probeEphemeralStorage: async () => ({ persistent: true }),
        canAcceptFingerprintChange: async () => ({ ok: true, reason: 'ok' }),
        recordAcceptance: async () => {},
        recordRotationAcceptance: async () => ({ ok: true }),
    };
    globalThis.window.__omtTofu = {
        buildTofuPromptModel: (args) => ({ ...args }),
        bootstrapFingerprintFromCommit,
    };
    globalThis.window.setTimeout = (fn) => fn();
    return { tofuResult };
}

// Helper to read the saved hosts map out of the in-memory localStorage.
function readHosts(store) {
    const raw = store.get('omt_known_hosts');
    return raw ? JSON.parse(raw) : {};
}

function buildSession({ tofuResult } = {}) {
    const s = new Session();
    // _showTofuModal does DOM work we can't easily exercise; swap in a stub
    // that returns the pre-canned verdict. Tests that only hit the `match`
    // branch never reach this.
    s._showTofuModal = async () => tofuResult;
    // _postTrustEvent fires a fetch — stub to no-op so tests don't need network.
    s._postTrustEvent = () => {};
    // _verifyBootstrapTrustCode is referenced by the bootstrap branch via the
    // onSubmitBootstrapTrustCode callback. Our _showTofuModal stub ignores those
    // callbacks entirely (returns tofuResult directly), so no stub needed.
    return s;
}

// --- A. trust.js migrateKnownHostsEntry backfill ---------------------------

describe('migrateKnownHostsEntry — pubkey_raw_b64 backfill', () => {
    let app;
    beforeEach(() => { app = new Session(); });

    test('migrate_backfills_null_when_field_absent', () => {
        const entry = { fingerprint: 'x', verification: 'bootstrap' };
        const out = app.migrateKnownHostsEntry(entry);
        expect(out).not.toBeNull();
        expect(out.pubkey_raw_b64).toBe(null);
    });

    test('migrate_preserves_existing_pubkey_raw', () => {
        const entry = {
            fingerprint: 'x',
            verification: 'bootstrap',
            pubkey_raw_b64: 'EXISTING',
        };
        const out = app.migrateKnownHostsEntry(entry);
        expect(out.pubkey_raw_b64).toBe('EXISTING');
    });

    test('migrate_handles_null_input', () => {
        expect(app.migrateKnownHostsEntry(null)).toBe(null);
        expect(app.migrateKnownHostsEntry(undefined)).toBe(null);
    });

    test('migrate_backfills_legacy_entry_without_verification', () => {
        // Pre-verification-field entry: migration fills both verification
        // (via the existing code path) AND pubkey_raw_b64 (via Task 5 addition).
        const entry = { fingerprint: 'x', first_seen: '2020-01-01' };
        const out = app.migrateKnownHostsEntry(entry);
        expect(out.verification).toBe('bootstrap');
        expect(out.verified_at).toBe('2020-01-01');
        expect(out.pubkey_raw_b64).toBe(null);
    });
});

// --- B. _knownHostsCheck — three write sites pin pubkey_raw_b64 -----------

describe('_knownHostsCheck — pubkey_raw_b64 persistence', () => {
    const DEVICE_ID = 'dev-abc';
    let store;
    beforeEach(() => {
        store = installLocalStorage();
        installTofuStubs({});
    });

    test('match_branch_pins_pubkey_raw_when_verified', async () => {
        // Seed known_hosts with an existing entry whose fingerprint matches
        // the incoming AUTH_REPLY. Task 4 verified the sig; Task 5 must pin
        // the raw b64 into the refreshed entry.
        store.set('omt_known_hosts', JSON.stringify({
            [DEVICE_ID]: {
                fingerprint:    'SHA256:existing',
                device_name:    'dev',
                hostname:       'host',
                first_seen:     '2026-01-01T00:00:00.000Z',
                last_seen:      '2026-01-01T00:00:00.000Z',
                signed:         true,
                verification:   'bootstrap',
                verified_at:    '2026-01-01T00:00:00.000Z',
                pubkey_raw_b64: null,
            },
        }));

        const s = buildSession();
        const ok = await s._knownHostsCheck(
            DEVICE_ID, 'SHA256:existing', 'dev', 'host', null, 'AAAAB64PIN',
        );
        expect(ok).toBe(true);
        const saved = readHosts(store)[DEVICE_ID];
        expect(saved.pubkey_raw_b64).toBe('AAAAB64PIN');
    });

    test('match_branch_does_not_downgrade_pin_when_legacy', async () => {
        // Legacy call path (no verified raw). Must not clobber a prior pin.
        store.set('omt_known_hosts', JSON.stringify({
            [DEVICE_ID]: {
                fingerprint:    'SHA256:existing',
                device_name:    'dev',
                hostname:       'host',
                first_seen:     '2026-01-01T00:00:00.000Z',
                last_seen:      '2026-01-01T00:00:00.000Z',
                signed:         true,
                verification:   'bootstrap',
                verified_at:    '2026-01-01T00:00:00.000Z',
                pubkey_raw_b64: 'ALREADY-PINNED',
            },
        }));

        const s = buildSession();
        // No trailing verifiedPubkeyRawB64 → legacy caller contract.
        const ok = await s._knownHostsCheck(
            DEVICE_ID, 'SHA256:existing', 'dev', 'host', null,
        );
        expect(ok).toBe(true);
        const saved = readHosts(store)[DEVICE_ID];
        expect(saved.pubkey_raw_b64).toBe('ALREADY-PINNED');
    });

    test('first_seen_branch_pins_pubkey_raw', async () => {
        // Fresh TOFU: no prior entry. _showTofuModal returns true (ceremony
        // accepted). Saved entry should carry the verified raw b64.
        const s = buildSession({ tofuResult: true });
        const ok = await s._knownHostsCheck(
            DEVICE_ID, 'SHA256:new', 'dev', 'host', null, 'NEW-RAW-B64',
        );
        expect(ok).toBe(true);
        const saved = readHosts(store)[DEVICE_ID];
        expect(saved.pubkey_raw_b64).toBe('NEW-RAW-B64');
        expect(saved.verification).toBe('bootstrap');
    });

    test('changed_branch_overwrites_pubkey_raw', async () => {
        // Existing entry with an OLD pin; rotation ceremony accepts the
        // NEW fingerprint + NEW raw. Saved entry must carry NEW-B64.
        store.set('omt_known_hosts', JSON.stringify({
            [DEVICE_ID]: {
                fingerprint:    'SHA256:old',
                device_name:    'dev',
                hostname:       'host',
                first_seen:     '2026-01-01T00:00:00.000Z',
                last_seen:      '2026-01-01T00:00:00.000Z',
                signed:         true,
                verification:   'bootstrap',
                verified_at:    '2026-01-01T00:00:00.000Z',
                pubkey_raw_b64: 'OLD-B64',
            },
        }));

        const s = buildSession({ tofuResult: true });
        const ok = await s._knownHostsCheck(
            DEVICE_ID, 'SHA256:new', 'dev', 'host', null, 'NEW-B64',
        );
        expect(ok).toBe(true);
        const saved = readHosts(store)[DEVICE_ID];
        expect(saved.pubkey_raw_b64).toBe('NEW-B64');
        expect(saved.fingerprint).toBe('SHA256:new');
        expect(saved.verification).toBe('rotation');
    });

    test('forceBootstrap reruns first_seen and verifies via the AUTH_REPLY fingerprint', async () => {
        // §6.8 upgrade-to-verified: an existing device pinned with
        // verification 'skipped' plus a queued pending-upgrade flag must be
        // forced back into the first_seen ceremony even though the
        // fingerprint matches. The commit verification goes through the
        // AUTH_REPLY bootstrapFingerprint (the post-R7 path — no legacy
        // attestation roundtrip exists), and success must mark the entry
        // bootstrap-verified and clear the pending flag.
        const pubkeyRaw = Uint8Array.from({ length: 32 }, (_, i) => 0x40 + i);
        const commit = '0123456789abcdef';
        const fingerprint = await bootstrapFingerprintFromCommit(pubkeyRaw, commit);
        const pubkeyRawB64 = Buffer.from(pubkeyRaw).toString('base64');

        store.set('omt_known_hosts', JSON.stringify({
            [DEVICE_ID]: {
                fingerprint:    'SHA256:existing',
                device_name:    'dev',
                hostname:       'host',
                first_seen:     '2026-01-01T00:00:00.000Z',
                last_seen:      '2026-01-01T00:00:00.000Z',
                signed:         true,
                verification:   'skipped',
                pubkey_raw_b64: null,
            },
        }));
        store.set('omt_pending_upgrade', JSON.stringify({ [DEVICE_ID]: { at: 'now' } }));

        const s = buildSession();
        let commitResult = null;
        s._showTofuModal = async (_model, ctx) => {
            commitResult = await ctx.onSubmitBootstrapCommit(commit);
            return commitResult.ok ? true : false;
        };

        const ok = await s._knownHostsCheck(
            DEVICE_ID, 'SHA256:existing', 'dev', 'host', null,
            pubkeyRawB64, fingerprint,
        );
        expect(ok).toBe(true);
        expect(commitResult).toEqual({ ok: true, reason: 'ok' });

        const saved = readHosts(store)[DEVICE_ID];
        expect(saved.verification).toBe('bootstrap');
        expect(saved.pubkey_raw_b64).toBe(pubkeyRawB64);
        expect(JSON.parse(store.get('omt_pending_upgrade'))[DEVICE_ID]).toBeUndefined();
    });

    test('rotated_entry_reaches_changed_ceremony_and_commit_reanchor_pins_new_key', async () => {
        // Identity-drift flow: an entry pinned under an OLD raw pubkey meets
        // an AUTH_REPLY with a DIFFERENT fingerprint ('SHA256:new'). The
        // changed ceremony must accept the device's bootstrap commit (bound
        // to the NEW key) and overwrite the pin — this is the recovery path
        // that used to be a permanent impersonation dead-end.
        const newRaw = Uint8Array.from({ length: 32 }, (_, i) => 0x60 + i);
        const commit = 'fedcba9876543210';
        const bootstrapFingerprint = await bootstrapFingerprintFromCommit(newRaw, commit);
        const newRawB64 = Buffer.from(newRaw).toString('base64');

        store.set('omt_known_hosts', JSON.stringify({
            [DEVICE_ID]: {
                fingerprint:    'SHA256:old',
                device_name:    'dev',
                hostname:       'host',
                first_seen:     '2026-01-01T00:00:00.000Z',
                last_seen:      '2026-01-01T00:00:00.000Z',
                signed:         true,
                verification:   'bootstrap',
                verified_at:    '2026-01-01T00:00:00.000Z',
                pubkey_raw_b64: 'OLD-B64',
            },
        }));

        const s = buildSession();
        let commitResult = null;
        let rotationCtx = null;
        s._showTofuModal = async (_model, ctx) => {
            rotationCtx = ctx;
            commitResult = await ctx.onSubmitRotationCommit(commit);
            return commitResult ? true : false;
        };

        const trustEvents = [];
        s._postTrustEvent = (deviceId, event, fp) => trustEvents.push({ deviceId, event, fp });

        const ok = await s._knownHostsCheck(
            DEVICE_ID, 'SHA256:new', 'dev', 'host', null,
            newRawB64, bootstrapFingerprint,
        );
        expect(ok).toBe(true);
        expect(commitResult).toBe(true);
        expect(typeof rotationCtx.onSubmitRotationCommit).toBe('function');

        const saved = readHosts(store)[DEVICE_ID];
        expect(saved.pubkey_raw_b64).toBe(newRawB64);
        expect(saved.fingerprint).toBe('SHA256:new');
        expect(saved.verification).toBe('rotation');
        expect(trustEvents).toEqual([
            { deviceId: DEVICE_ID, event: 'rotation', fp: 'SHA256:new' },
        ]);
    });

    test('rotated_ceremony_rejects_wrong_commit_and_leaves_pin_untouched', async () => {
        const newRaw = Uint8Array.from({ length: 32 }, (_, i) => 0x60 + i);
        const realCommit = 'fedcba9876543210';
        const bootstrapFingerprint = await bootstrapFingerprintFromCommit(newRaw, realCommit);
        const newRawB64 = Buffer.from(newRaw).toString('base64');

        store.set('omt_known_hosts', JSON.stringify({
            [DEVICE_ID]: {
                fingerprint:    'SHA256:old',
                device_name:    'dev',
                hostname:       'host',
                first_seen:     '2026-01-01T00:00:00.000Z',
                last_seen:      '2026-01-01T00:00:00.000Z',
                signed:         true,
                verification:   'bootstrap',
                pubkey_raw_b64: 'OLD-B64',
            },
        }));

        const s = buildSession();
        // Wrong commit AND wrong trust code → both verifiers fail, ceremony
        // declines, _knownHostsCheck returns false (session rejected).
        s._showTofuModal = async (_model, ctx) => await ctx.onSubmitRotationCommit('0000000000000000');
        const ok = await s._knownHostsCheck(
            DEVICE_ID, 'SHA256:new', 'dev', 'host', null,
            newRawB64, bootstrapFingerprint,
        );
        expect(ok).toBe(false);
        const saved = readHosts(store)[DEVICE_ID];
        expect(saved.pubkey_raw_b64).toBe('OLD-B64');
        expect(saved.fingerprint).toBe('SHA256:old');
    });
});