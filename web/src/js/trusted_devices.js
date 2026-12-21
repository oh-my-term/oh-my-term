// TOFU primary enforcement: origin-scoped IndexedDB store.
// Unforgeable by shell-on-omts because omts has no DOM execution.
// (§6.8 revision 2 — SQLite trigger is defense-in-depth telemetry only.)

export const PER_DEVICE_LOCK_SEC = 86400;   // 24 h
export const ROLLING_WINDOW_SEC  = 86400;   // 24 h
export const ROLLING_CAP         = 3;

const DB_NAME       = 'omt_trusted_devices';
const DB_VERSION    = 1;
const STORE_DEVICES = 'trusted_devices';    // key = device_id
const STORE_LOG     = 'tofu_acceptance_log'; // autoIncrement, index by_ts

export function openTrustedDevicesDb() {
    return new Promise((resolve, reject) => {
        const req = indexedDB.open(DB_NAME, DB_VERSION);
        req.onupgradeneeded = () => {
            const db = req.result;
            if (!db.objectStoreNames.contains(STORE_DEVICES)) {
                db.createObjectStore(STORE_DEVICES, { keyPath: 'device_id' });
            }
            if (!db.objectStoreNames.contains(STORE_LOG)) {
                const s = db.createObjectStore(STORE_LOG, { keyPath: 'id', autoIncrement: true });
                s.createIndex('by_ts', 'ts');
            }
        };
        req.onsuccess = () => {
            const db = req.result;
            db.onversionchange = () => db.close();
            resolve(db);
        };
        req.onerror   = () => reject(req.error);
    });
}

async function _tx(storeNames, mode) {
    const db = await openTrustedDevicesDb();
    const tx = db.transaction(storeNames, mode);
    return { db, tx };
}

function _awaitReq(req) {
    return new Promise((resolve, reject) => {
        req.onsuccess = () => resolve(req.result);
        req.onerror   = () => reject(req.error);
    });
}

/**
 * Persist a successful TOFU acceptance. Called ONLY after the user has typed
 * the 8-digit code AND the IndexedDB gate returned {ok:true}.
 */
export async function recordAcceptance(deviceId, newFp, nowUnixSec) {
    const { db, tx } = await _tx([STORE_DEVICES, STORE_LOG], 'readwrite');
    const devStore = tx.objectStore(STORE_DEVICES);
    const logStore = tx.objectStore(STORE_LOG);
    devStore.put({ device_id: deviceId, fingerprint: newFp, accepted_at: nowUnixSec });
    logStore.add({ device_id: deviceId, fingerprint: newFp, ts: nowUnixSec });
    await new Promise((resolve, reject) => {
        tx.oncomplete = resolve;
        tx.onabort    = () => reject(tx.error);
    });
    db.close();
}

/**
 * Assess how loudly a fingerprint change for `deviceId` should warn before
 * the user accepts. Historically this was a HARD rate limit (per-device 24h
 * lock + a rolling 24h cap across all devices) whose refusal disabled the
 * modal's Accept button — which also blocked the user's OWN re-confirmation
 * after a legitimate rotation (dev loop reinstall, omtc upgrade): typing the
 * correct fingerprint still ended in "wait 24 hours". Product decision
 * (2026-09-14): the gate no longer blocks. The confirm anchors (bootstrap
 * commit / identity trust code — both require the device console) remain the
 * actual trust boundary; the rolling counts below only size a loud warning
 * banner in the ceremony modal:
 *   - warn per_device_locked:    this device already rotated within 24 h.
 *   - warn rolling_cap_exceeded: ROLLING_CAP rotations accepted in 24 h.
 */
export async function canAcceptFingerprintChange(deviceId, oldFp, newFp, nowUnixSec) {
    const { db, tx } = await _tx([STORE_DEVICES, STORE_LOG], 'readonly');
    const devStore = tx.objectStore(STORE_DEVICES);
    const logStore = tx.objectStore(STORE_LOG);

    // Per-device recency.
    const devRec = await _awaitReq(devStore.get(deviceId));
    if (devRec && typeof devRec.accepted_at === 'number') {
        const unlockAt = devRec.accepted_at + PER_DEVICE_LOCK_SEC;
        if (nowUnixSec < unlockAt) {
            db.close();
            return { ok: true, warn: { reason: 'per_device_locked', unlockAt } };
        }
    }

    // Rolling-24 h count across ALL devices.
    const cutoff = nowUnixSec - ROLLING_WINDOW_SEC;
    const idx    = logStore.index('by_ts');
    const range  = IDBKeyRange.lowerBound(cutoff, true);
    let count = 0;
    await new Promise((resolve, reject) => {
        const cur = idx.openCursor(range);
        cur.onsuccess = (e) => {
            const c = e.target.result;
            if (!c) return resolve();
            count += 1;
            c.continue();
        };
        cur.onerror = () => reject(cur.error);
    });
    db.close();
    if (count >= ROLLING_CAP) {
        return { ok: true, warn: { reason: 'rolling_cap_exceeded', cap: ROLLING_CAP, observed: count } };
    }
    return { ok: true };
}

/**
 * Atomically re-check the warning counts and record the acceptance in ONE
 * readwrite transaction. The pre-ceremony check (canAcceptFingerprintChange)
 * is stale by accept time: a twin ceremony — second browser tab, parallel
 * session reconnect after the same omtc key rotation — passes its own check
 * before the first tab records, and each accepted twin then double-counted
 * one real rotation. IndexedDB serializes readwrite transactions across tabs,
 * so the second record here observes the first one's write:
 *   - same fingerprint already anchored within the lock window → the twin
 *     case; keep ONE log entry, report ok.
 *   - anything else records anyway and reports as `warn` — the gate warns,
 *     it no longer refuses (see canAcceptFingerprintChange).
 */
export async function recordRotationAcceptance(deviceId, newFp, nowUnixSec) {
    const { db, tx } = await _tx([STORE_DEVICES, STORE_LOG], 'readwrite');
    const devStore = tx.objectStore(STORE_DEVICES);
    const logStore = tx.objectStore(STORE_LOG);

    // Per-device recency, re-checked under the same transaction that writes.
    const devRec = await _awaitReq(devStore.get(deviceId));
    if (devRec && typeof devRec.accepted_at === 'number') {
        const unlockAt = devRec.accepted_at + PER_DEVICE_LOCK_SEC;
        if (nowUnixSec < unlockAt) {
            if (devRec.fingerprint === newFp) {
                // Twin ceremony: the concurrent tab anchored this exact key
                // already — our own known_hosts write completes in the caller.
                db.close();
                return { ok: true };
            }
            const warn = { reason: 'per_device_locked', unlockAt };
            return await _recordRotationWrite(db, tx, devStore, logStore, deviceId, newFp, nowUnixSec, warn);
        }
    }

    // Rolling-24 h count across ALL devices, re-checked the same way.
    const cutoff = nowUnixSec - ROLLING_WINDOW_SEC;
    let count = 0;
    await new Promise((resolve, reject) => {
        const cur = logStore.index('by_ts').openCursor(IDBKeyRange.lowerBound(cutoff, true));
        cur.onsuccess = (e) => {
            const c = e.target.result;
            if (!c) return resolve();
            count += 1;
            c.continue();
        };
        cur.onerror = () => reject(cur.error);
    });
    const warn = count >= ROLLING_CAP
        ? { reason: 'rolling_cap_exceeded', cap: ROLLING_CAP, observed: count }
        : null;
    return await _recordRotationWrite(db, tx, devStore, logStore, deviceId, newFp, nowUnixSec, warn);
}

async function _recordRotationWrite(db, tx, devStore, logStore, deviceId, newFp, nowUnixSec, warn) {
    devStore.put({ device_id: deviceId, fingerprint: newFp, accepted_at: nowUnixSec });
    logStore.add({ device_id: deviceId, fingerprint: newFp, ts: nowUnixSec });
    await new Promise((resolve, reject) => {
        tx.oncomplete = resolve;
        tx.onabort = () => reject(tx.error);
    });
    db.close();
    return warn ? { ok: true, warn } : { ok: true };
}

/**
 * Debug-console reset tool for the rolling-cap counter. A user who accepts a
 * burst of legitimate rotations (dev loop reinstalling omtc, new machines)
 * can exhaust the 3-per-24h cap and get locked out of a routine rotation;
 * there is deliberately no settings UI for this (issue #178 threat model:
 * the gate slows an attacker holding the browser briefly), but a guided
 * console escape hatch costs nothing the attacker does not already have —
 * anyone who can run JS in this origin owns the profile and the store.
 *
 * Called without arguments it is a dry run: dumps the window state and the
 * exact confirm command, touches nothing. `confirm === true` clears ONLY
 * tofu_acceptance_log (the rolling-cap input); trusted_devices — the TOFU
 * anchors and their per-device 24h locks — is never touched here.
 */
export async function resetAcceptanceLog(confirm = false) {
    const nowSec = Math.floor(Date.now() / 1000);
    const { db, tx } = await _tx([STORE_DEVICES, STORE_LOG], 'readonly');
    const entries = await _awaitReq(tx.objectStore(STORE_LOG).getAll());
    const anchors = await _awaitReq(tx.objectStore(STORE_DEVICES).getAll());
    db.close();

    const inWindow = entries.filter((e) => e.ts > nowSec - ROLLING_WINDOW_SEC);
    const locked = anchors.filter((a) => a.device_id !== 'omt_ephemeral_probe'
        && typeof a.accepted_at === 'number' && nowSec < a.accepted_at + PER_DEVICE_LOCK_SEC);

    if (confirm !== true) {
        if (typeof console !== 'undefined') {
            console.table(entries.map((e) => ({
                device_id: e.device_id,
                accepted_at: new Date(e.ts * 1000).toISOString(),
                in_window: e.ts > nowSec - ROLLING_WINDOW_SEC,
            })));
            console.warn(
                `[omt] rotation gate: ${inWindow.length}/${ROLLING_CAP} accepts inside the 24h window.`
                + (locked.length
                    ? ` Still under the per-device lock until >= ${new Date(
                        (locked[0].accepted_at + PER_DEVICE_LOCK_SEC) * 1000,
                    ).toISOString()}: ${locked.map((a) => a.device_id).join(', ')}.`
                    : '')
                + ' Run await __omtTrustedDevices.resetAcceptanceLog(true) to clear the counter.'
                + ' TOFU anchors are NOT touched.',
            );
        }
        return { cleared: false, inWindow: inWindow.length, total: entries.length };
    }

    {
        const { db, tx } = await _tx([STORE_LOG], 'readwrite');
        tx.objectStore(STORE_LOG).clear();
        await new Promise((resolve, reject) => {
            tx.oncomplete = resolve;
            tx.onabort = () => reject(tx.error);
        });
        db.close();
    }
    if (typeof console !== 'undefined') {
        console.warn(`[omt] rotation gate cleared (${entries.length} entries removed).`
            + ' Rolling cap reset; anchors preserved.');
    }
    return { cleared: true, removed: entries.length };
}

/**
 * Write a sentinel, close, reopen, read back. In incognito/private mode the
 * browser either refuses opens or silently returns an empty store on reopen.
 * Either failure reports `{persistent:false}` so the caller can warn loudly.
 */
export async function probeEphemeralStorage() {
    const probeKey = 'omt_ephemeral_probe';
    const probeVal = 'probe_' + Date.now();
    try {
        {
            const { db, tx } = await _tx([STORE_DEVICES], 'readwrite');
            tx.objectStore(STORE_DEVICES).put({ device_id: probeKey, fingerprint: probeVal, accepted_at: 0 });
            await new Promise((resolve, reject) => {
                tx.oncomplete = resolve;
                tx.onabort    = () => reject(tx.error);
            });
            db.close();
        }
        {
            const { db, tx } = await _tx([STORE_DEVICES], 'readwrite');
            const rec = await _awaitReq(tx.objectStore(STORE_DEVICES).get(probeKey));
            tx.objectStore(STORE_DEVICES).delete(probeKey);
            await new Promise((resolve, reject) => {
                tx.oncomplete = resolve;
                tx.onabort    = () => reject(tx.error);
            });
            db.close();
            if (!rec || rec.fingerprint !== probeVal) {
                return { persistent: false };
            }
        }
        return { persistent: true };
    } catch (_e) {
        return { persistent: false };
    }
}
