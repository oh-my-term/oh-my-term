import { describe, it, expect, beforeEach } from 'vitest';
import 'fake-indexeddb/auto';
import {
    openTrustedDevicesDb,
    recordAcceptance,
    recordRotationAcceptance,
    canAcceptFingerprintChange,
    resetAcceptanceLog,
    probeEphemeralStorage,
    PER_DEVICE_LOCK_SEC,
    ROLLING_WINDOW_SEC,
    ROLLING_CAP,
} from '../trusted_devices.js';

async function resetDb() {
    const db = await openTrustedDevicesDb();
    db.close();
    await new Promise((resolve) => {
        const req = indexedDB.deleteDatabase('omt_trusted_devices');
        req.onsuccess = () => resolve();
        req.onerror = () => resolve();
        req.onblocked = () => resolve();
    });
}

describe('trusted_devices — per-device 24h lock', () => {
    beforeEach(resetDb);

    it('first accept for new device → allow', async () => {
        const now = 1_700_000_000;
        const r = await canAcceptFingerprintChange('dev1', null, 'fp_new', now);
        expect(r).toEqual({ ok: true });
    });

    it('second accept within 24h → allowed with a per_device_locked warning', async () => {
        const now = 1_700_000_000;
        await recordAcceptance('dev1', 'fp_a', now);
        const r = await canAcceptFingerprintChange('dev1', 'fp_a', 'fp_b', now + 3600);
        expect(r.ok).toBe(true);
        expect(r.warn.reason).toBe('per_device_locked');
        expect(r.warn.unlockAt).toBe(now + PER_DEVICE_LOCK_SEC);
    });

    it('accept after 24h → allowed', async () => {
        const now = 1_700_000_000;
        await recordAcceptance('dev1', 'fp_a', now);
        const r = await canAcceptFingerprintChange('dev1', 'fp_a', 'fp_b', now + PER_DEVICE_LOCK_SEC + 1);
        expect(r).toEqual({ ok: true });
    });
});

describe('trusted_devices — rolling 24h cap across all devices', () => {
    beforeEach(resetDb);

    it(`${ROLLING_CAP} accepts quiet; ${ROLLING_CAP + 1}-th warns but is allowed`, async () => {
        const now = 1_700_000_000;
        for (let i = 0; i < ROLLING_CAP; i++) {
            const r = await canAcceptFingerprintChange(`d${i}`, null, `fp${i}`, now + i);
            expect(r.ok).toBe(true);
            await recordAcceptance(`d${i}`, `fp${i}`, now + i);
        }
        const r = await canAcceptFingerprintChange('d_extra', null, 'fpE', now + 100);
        expect(r.ok).toBe(true);
        expect(r.warn.reason).toBe('rolling_cap_exceeded');
        expect(r.warn.cap).toBe(ROLLING_CAP);
    });

    it('accepts fall out of window after ROLLING_WINDOW_SEC → cap resets', async () => {
        const now = 1_700_000_000;
        for (let i = 0; i < ROLLING_CAP; i++) {
            await recordAcceptance(`d${i}`, `fp${i}`, now + i);
        }
        const later = now + ROLLING_WINDOW_SEC + 10;
        const r = await canAcceptFingerprintChange('d_new', null, 'fpN', later);
        expect(r.ok).toBe(true);
    });
});

describe('trusted_devices — ephemeral-mode probe', () => {
    beforeEach(resetDb);

    it('fake-indexeddb is persistent → persistent:true', async () => {
        const r = await probeEphemeralStorage();
        expect(r).toEqual({ persistent: true });
    });
});

async function logCount() {
    const db = await openTrustedDevicesDb();
    const n = await new Promise((resolve, reject) => {
        const rq = db.transaction(['tofu_acceptance_log'], 'readonly')
            .objectStore('tofu_acceptance_log').count();
        rq.onsuccess = () => resolve(rq.result);
        rq.onerror = () => reject(rq.error);
    });
    db.close();
    return n;
}

// recordRotationAcceptance is the atomic gate+record used by the rotation
// ceremony. The open-time check (canAcceptFingerprintChange) is stale by
// accept time — a twin tab can record the same rotation in between, which is
// exactly how one real upgrade got counted as N accepts and hit the cap.
describe('trusted_devices — recordRotationAcceptance (atomic gate + record)', () => {
    beforeEach(resetDb);

    it('fresh rotation → records one log entry and the device anchor', async () => {
        const now = 1_700_000_000;
        const r = await recordRotationAcceptance('dev1', 'fp_new', now);
        expect(r).toEqual({ ok: true });
        expect(await logCount()).toBe(1);
        const gate = await canAcceptFingerprintChange('dev1', 'fp_new', 'fp_x', now + 1);
        expect(gate.ok).toBe(true);
        expect(gate.warn.reason).toBe('per_device_locked');
    });

    it('twin ceremonies racing the same rotation → exactly one log entry', async () => {
        const now = 1_700_000_000;
        const results = await Promise.all([
            recordRotationAcceptance('dev1', 'fp_b', now),
            recordRotationAcceptance('dev1', 'fp_b', now),
        ]);
        // Both succeed; the twin (same fingerprint already anchored) records
        // no second log entry.
        expect(results.every((r) => r.ok)).toBe(true);
        expect(await logCount()).toBe(1);
    });

    it('cap filled by OTHER devices → warns rolling_cap_exceeded but records anyway', async () => {
        const now = 1_700_000_000;
        for (let i = 0; i < ROLLING_CAP; i++) {
            await recordRotationAcceptance(`d${i}`, `fp${i}`, now + i);
        }
        const r = await recordRotationAcceptance('d_extra', 'fpE', now + 100);
        expect(r.ok).toBe(true);
        expect(r.warn.reason).toBe('rolling_cap_exceeded');
        expect(r.warn.observed).toBe(ROLLING_CAP);
        expect(await logCount()).toBe(ROLLING_CAP + 1);
    });

    it('per-device re-rotation within 24h → warns and anchors the new fingerprint', async () => {
        const now = 1_700_000_000;
        await recordRotationAcceptance('dev1', 'fp_old', now);
        const r = await recordRotationAcceptance('dev1', 'fp_new', now + 3600);
        expect(r.ok).toBe(true);
        expect(r.warn.reason).toBe('per_device_locked');
        expect(await logCount()).toBe(2);
        const gate = await canAcceptFingerprintChange('dev1', 'fp_new', 'fp_other', now + 3601);
        expect(gate.ok).toBe(true);
        expect(gate.warn.reason).toBe('per_device_locked');
        expect(gate.warn.unlockAt).toBe(now + 3600 + PER_DEVICE_LOCK_SEC);
    });

    it('window rollover → records again', async () => {
        const now = 1_700_000_000;
        await recordRotationAcceptance('dev1', 'fp_a', now);
        const r = await recordRotationAcceptance('dev1', 'fp_b', now + PER_DEVICE_LOCK_SEC + 1);
        expect(r).toEqual({ ok: true });
        expect(await logCount()).toBe(2);
    });
});

describe('trusted_devices — resetAcceptanceLog console tool', () => {
    beforeEach(resetDb);

    it('dry run reports window state and clears nothing', async () => {
        // resetAcceptanceLog reads the wall clock (it is a console tool for
        // humans), so entries are placed relative to Date.now().
        const now = Math.floor(Date.now() / 1000);
        await recordAcceptance('dev1', 'fp_a', now - 100);
        await recordAcceptance('dev2', 'fp_b', now - ROLLING_WINDOW_SEC - 10);
        const r = await resetAcceptanceLog(false);
        expect(r).toEqual({ cleared: false, inWindow: 1, total: 2 });
        expect(await logCount()).toBe(2);
    });

    it('confirm clears only the acceptance log — anchors and locks untouched', async () => {
        const now = Math.floor(Date.now() / 1000);
        await recordAcceptance('dev1', 'fp_a', now - 100);
        const r = await resetAcceptanceLog(true);
        expect(r).toEqual({ cleared: true, removed: 1 });
        expect(await logCount()).toBe(0);
        // The TOFU anchor (fingerprint + accepted_at) survives, so the
        // per-device recency warning still fires after a counter reset.
        const gate = await canAcceptFingerprintChange('dev1', 'fp_a', 'fp_b', now + 1);
        expect(gate.ok).toBe(true);
        expect(gate.warn.reason).toBe('per_device_locked');
    });
});
