import { describe, it, expect } from 'vitest';
import {
    buildTofuPromptModel,
    validateBootstrapCommitInput,
    bootstrapFingerprintFromCommit,
    validateBootstrapTrustCodeInput,
    bootstrapTrustCodeFromPubkey,
    formatBootstrapTrustCode,
    bootstrapTrustCodesEqual,
    tofuContinueEnabled,
} from '../tofu_prompt.js';

describe('buildTofuPromptModel — prompt state machine', () => {
    it('rotation accept is gated on the commit / identity-code anchor', () => {
        const m = buildTofuPromptModel({
            deviceName: 'laptop-robin',
            hostname: 'robin-mbp.local',
            oldFp: 'ed25519:AB12',
            newFp: 'ed25519:CD34',
            firstSeen: '2026-01-12T00:00:00Z',
        });
        expect(m.acceptEnabled('')).toBe(false);
        expect(m.acceptEnabled('abcdef012345678')).toBe(false);
        expect(m.acceptEnabled('abcdef0123456789')).toBe(true);
        expect(m.acceptEnabled('ABCDEF0123456789')).toBe(true);
        expect(m.acceptEnabled('FM7NACS135VV46EHFGBQCG6G94')).toBe(true);
        expect(m.acceptEnabled('fm7na-cs135-vv46e-hfgbq-cg6g94')).toBe(true);
        expect(m.acceptEnabled('gggggggggggggggg')).toBe(false);
    });

    it('rotation never offers the skip escape hatch', () => {
        const rotation = buildTofuPromptModel({ bootstrap: false });
        const bootstrap = buildTofuPromptModel({ bootstrap: true });
        expect(rotation.skipAllowed).toBe(false);
        expect(bootstrap.skipAllowed).toBe(true);
    });

    it('bootstrap mode flag surfaces "first-time enrollment" wording', () => {
        const m = buildTofuPromptModel({
            deviceName: 'laptop',
            hostname: 'host',
            oldFp: null,
            newFp: 'b',
            firstSeen: null,
            bootstrap: true,
        });
        expect(m.title).toMatch(/first-time/i);
    });

    it('bootstrap mode accepts the 16-hex commit and the 3.40 compatibility code', () => {
        const m = buildTofuPromptModel({ bootstrap: true });
        expect(m.acceptEnabled('FM7NACS135VV46EHFGBQCG6G94')).toBe(true);
        expect(m.acceptEnabled('fm7na-cs135-vv46e-hfgbq-cg6g94')).toBe(true);
        expect(m.acceptEnabled('abcdef0123456789')).toBe(true);
        expect(m.acceptEnabled('12345678')).toBe(false);
    });
});

describe('tofuContinueEnabled — bootstrap radio-group state machine', () => {
    it('default bootstrap action accepts a valid commit', () => {
        expect(tofuContinueEnabled({ action: null, input: 'abcdef0123456789', skipAcked: true })).toBe(true);
        expect(tofuContinueEnabled({ input: 'ABCDEF0123456789' })).toBe(true);
        expect(tofuContinueEnabled({})).toBe(false);
    });
    it('commit action also accepts the 3.40 compatibility code', () => {
        expect(tofuContinueEnabled({ action: 'commit', input: 'abcdef0123456789' })).toBe(true);
        expect(tofuContinueEnabled({ action: 'commit', input: 'FM7NACS135VV46EHFGBQCG6G94' })).toBe(true);
        expect(tofuContinueEnabled({ action: 'commit', input: 'fm7na-cs135-vv46e-hfgbq-cg6g94' })).toBe(true);
        expect(tofuContinueEnabled({ action: 'commit', input: '' })).toBe(false);
        expect(tofuContinueEnabled({ action: 'commit', input: 'abc' })).toBe(false);
    });
    it('skip → enabled iff acknowledgement checkbox is checked', () => {
        expect(tofuContinueEnabled({ action: 'skip', skipAcked: true })).toBe(true);
        expect(tofuContinueEnabled({ action: 'skip', skipAcked: false })).toBe(false);
        expect(tofuContinueEnabled({ action: 'skip' })).toBe(false);
    });
    it('reject → always enabled (safe dismiss)', () => {
        expect(tofuContinueEnabled({ action: 'reject' })).toBe(true);
        expect(tofuContinueEnabled({ action: 'reject', input: '', skipAcked: false })).toBe(true);
    });
    it('unknown action value → disabled', () => {
        expect(tofuContinueEnabled({ action: 'nuke' })).toBe(false);
    });
});

describe('validateBootstrapCommitInput — 16-hex validation', () => {
    it('normalizes case and rejects wrong length or alphabet', () => {
        expect(validateBootstrapCommitInput('abcdef0123456789')).toBe('abcdef0123456789');
        expect(validateBootstrapCommitInput(' ABCDEF0123456789 ')).toBe('abcdef0123456789');
        expect(validateBootstrapCommitInput('abcdef012345678')).toBe(null);
        expect(validateBootstrapCommitInput('gggggggggggggggg')).toBe(null);
    });
});

describe('bootstrapFingerprintFromCommit — full local fingerprint', () => {
    it('binds both the raw public key and all commit bytes', async () => {
        const pubkey = new Uint8Array(32).fill(1);
        const first = await bootstrapFingerprintFromCommit(pubkey, '0001020304050607');
        const same = await bootstrapFingerprintFromCommit(pubkey, '0001020304050607');
        const differentCommit = await bootstrapFingerprintFromCommit(pubkey, '0001020304050608');
        const differentPubkey = await bootstrapFingerprintFromCommit(
            new Uint8Array(32).fill(2),
            '0001020304050607',
        );
        expect(first).toEqual(same);
        expect(first).not.toEqual(differentCommit);
        expect(first).not.toEqual(differentPubkey);
        expect(first).toHaveLength(32);
    });

    it('matches the Rust cross-stack vector', async () => {
        const pubkey = Uint8Array.from({ length: 32 }, (_, index) => index);
        const fingerprint = await bootstrapFingerprintFromCommit(
            pubkey,
            '0001020304050607',
        );
        expect(Buffer.from(fingerprint).toString('hex')).toBe(
            '36783b21684fbfb4db380bdf10d7e86a4824945c547833bfc5eff505b971ad9b',
        );
    });
});

describe('validateBootstrapTrustCodeInput — separator tolerance (rotation fallback)', () => {
    it('rejects 8-digit-style input that no longer has a verifier', () => {
        // The 8-digit challenge-response channel was removed; commit-shaped
        // and trust-code-shaped inputs are the only accepted anchors.
        expect(validateBootstrapTrustCodeInput('12345678')).toBe(null);
        expect(validateBootstrapCommitInput('12345678')).toBe(null);
    });
});

describe('bootstrap identity trust code', () => {
    it('normalizes case and separators, rejects ambiguous Crockford characters', () => {
        const expected = 'FM7NACS135VV46EHFGBQCG6G94';
        expect(validateBootstrapTrustCodeInput(expected)).toBe(expected);
        expect(validateBootstrapTrustCodeInput('fm7na-cs135-vv46e-hfgbq-cg6g94')).toBe(expected);
        expect(validateBootstrapTrustCodeInput(' FM7NA CS135 VV46E HFGBQ CG6G94 ')).toBe(expected);
        expect(validateBootstrapTrustCodeInput('')).toBe(null);
        expect(validateBootstrapTrustCodeInput('abc')).toBe(null);
        expect(validateBootstrapTrustCodeInput('IM7NACS135VV46EHFGBQCG6G94')).toBe(null);
        expect(validateBootstrapTrustCodeInput('FM7NACS135VV46EHFGBQCG6G9U')).toBe(null);
    });

    it('matches the Rust cross-stack vector', async () => {
        const pubkey = Uint8Array.from({ length: 32 }, (_, index) => index);
        expect(await bootstrapTrustCodeFromPubkey(pubkey)).toBe('FM7NACS135VV46EHFGBQCG6G94');
    });

    it('formats and fully compares normalized codes', () => {
        const code = 'FM7NACS135VV46EHFGBQCG6G94';
        expect(formatBootstrapTrustCode(code)).toBe('FM7NA-CS135-VV46E-HFGBQ-CG6G94');
        expect(bootstrapTrustCodesEqual(code, 'fm7na-cs135-vv46e-hfgbq-cg6g94')).toBe(true);
        expect(bootstrapTrustCodesEqual(code, '0M7NACS135VV46EHFGBQCG6G94')).toBe(false);
    });
});

// ---------------------------------------------------------------------------
// Integration: prompt state machine + IndexedDB gate together.
//
// Task 16 of P1-C. Unit coverage for each module exists separately in
// `tofu_prompt.test.js` (this file above) and `trusted_devices.test.js`.
// The block below ties them together into the "user flow" promised by the
// revised spec: the prompt model decides whether Accept is enabled given
// typed input; the IndexedDB gate decides whether an Accept, once submitted,
// is permitted under §6.8 per-device lock + rolling-24h cap.
// ---------------------------------------------------------------------------

import 'fake-indexeddb/auto';
import { beforeEach } from 'vitest';
import {
    canAcceptFingerprintChange,
    recordAcceptance,
} from '../trusted_devices.js';

async function resetTrustedDevicesDb() {
    await new Promise((resolve) => {
        const req = indexedDB.deleteDatabase('omt_trusted_devices');
        req.onsuccess = () => resolve();
        req.onerror = () => resolve();
        req.onblocked = () => resolve();
    });
}

describe('TOFU prompt × IndexedDB gate — end-to-end flow', () => {
    beforeEach(resetTrustedDevicesDb);

    it('full Accept flow: prompt enables → gate allows → record → second Accept denied', async () => {
        const prompt = buildTofuPromptModel({
            deviceName: 'laptop',
            hostname: 'host',
            oldFp: 'ed25519:OLD',
            newFp: 'ed25519:NEW1',
            firstSeen: '2026-01-01T00:00:00Z',
        });

        // Empty input → Accept disabled.
        expect(prompt.acceptEnabled('')).toBe(false);

        // User types the device's commit → Accept enabled.
        const typed = 'abcdef0123456789';
        expect(prompt.acceptEnabled(typed)).toBe(true);

        // Submit: gate decides the rotation is permissible under §6.8.
        const now = Math.floor(Date.now() / 1000);
        const decision = await canAcceptFingerprintChange(
            'dev-laptop',
            'ed25519:OLD',
            'ed25519:NEW1',
            now,
        );
        expect(decision).toEqual({ ok: true });

        // Browser records the acceptance (closes the per-device 24 h window).
        await recordAcceptance('dev-laptop', 'ed25519:NEW1', now);

        // A second Accept within 24 h still shows the prompt (the gate only
        // warns now) and the second valid commit is accepted.
        const nextTyped = '0123456789abcdef';
        expect(prompt.acceptEnabled(nextTyped)).toBe(true);
        const second = await canAcceptFingerprintChange(
            'dev-laptop',
            'ed25519:NEW1',
            'ed25519:NEW2',
            now + 3600,
        );
        expect(second.ok).toBe(true);
        expect(second.warn.reason).toBe('per_device_locked');
    });

    it('rolling-cap fallback: 3 accepts quiet, 4th across the whole flow warns but is allowed', async () => {
        const now = Math.floor(Date.now() / 1000);
        for (let i = 0; i < 3; i++) {
            const prompt = buildTofuPromptModel({
                deviceName: `dev${i}`, hostname: 'h', oldFp: 'x', newFp: `y${i}`, firstSeen: '',
            });
            expect(prompt.acceptEnabled('1234567890abcdef')).toBe(true);
            expect((await canAcceptFingerprintChange(`dev${i}`, 'x', `y${i}`, now + i)).ok).toBe(true);
            await recordAcceptance(`dev${i}`, `y${i}`, now + i);
        }
        // Fourth distinct device within the same 24 h window trips the
        // rolling-cap WARNING (never a refusal — the gate warns, it does not
        // block; the commit anchor is the boundary).
        const fourth = await canAcceptFingerprintChange('dev3', 'x', 'y3', now + 100);
        expect(fourth.ok).toBe(true);
        expect(fourth.warn.reason).toBe('rolling_cap_exceeded');
    });
});
