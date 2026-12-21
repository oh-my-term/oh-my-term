import { describe, it, expect, beforeEach } from 'vitest';
import { SignedMetaCache } from '../signed_meta_cache.js';

describe('SignedMetaCache', () => {
    let cache;
    beforeEach(() => {
        cache = new SignedMetaCache();
    });

    it('lookup returns null when empty', () => {
        expect(cache.lookup('device', 'dev-1', 'name')).toBeNull();
    });

    it('ingest + lookup returns value for a verified entry', async () => {
        const entry = mkEntry('dev-1', 'name', 'my-laptop', 1);
        await cache.ingest([entry], { verify: async () => true });
        const got = cache.lookup('device', 'dev-1', 'name');
        expect(got).not.toBeNull();
        expect(got.value).toBe('my-laptop');
        expect(got.state).toBe('verified');
    });

    it('ingest rejects rev-stale entries (replay protection)', async () => {
        const e1 = mkEntry('dev-1', 'name', 'old', 5);
        const e2 = mkEntry('dev-1', 'name', 'new', 3);
        await cache.ingest([e1], { verify: async () => true });
        await cache.ingest([e2], { verify: async () => true });
        expect(cache.lookup('device', 'dev-1', 'name').value).toBe('old');
    });

    it('ingest updates value when rev advances', async () => {
        const e1 = mkEntry('dev-1', 'name', 'old', 1);
        const e2 = mkEntry('dev-1', 'name', 'new', 2);
        await cache.ingest([e1], { verify: async () => true });
        await cache.ingest([e2], { verify: async () => true });
        expect(cache.lookup('device', 'dev-1', 'name').value).toBe('new');
    });

    it('ingest marks unverified entries as unverified in cache', async () => {
        const e = mkEntry('dev-1', 'name', 'fake', 1);
        await cache.ingest([e], { verify: async () => false });
        const got = cache.lookup('device', 'dev-1', 'name');
        expect(got.state).toBe('unverified');
        expect(got.value).toBe('fake');
    });

    it('ingest preserves unverified reason from verifier result', async () => {
        const e = mkEntry('dev-1', 'name', 'fake', 1);
        await cache.ingest([e], { verify: async () => ({ ok: false, reason: 'no_tofu' }) });
        const got = cache.lookup('device', 'dev-1', 'name');
        expect(got.state).toBe('unverified');
        expect(got.value).toBe('fake');
        expect(got.reason).toBe('no_tofu');
    });

    it('seedRecord stores server-listed signed metadata revs for later intents', () => {
        cache.seedRecord({
            scope: 'device',
            scope_id: 'dev-1',
            field: 'name',
            value: 'listed-name',
            rev: 7,
            signer_fp: 'SHA256:aa',
            state: 'unverified',
            reason: 'no_tofu',
        });
        const got = cache.lookup('device', 'dev-1', 'name');
        expect(got.value).toBe('listed-name');
        expect(got.rev).toBe(7);
        expect(got.state).toBe('unverified');
        expect(got.reason).toBe('no_tofu');
    });

    it('seedRecord ignores stale server-listed metadata', async () => {
        await cache.ingest([mkEntry('dev-1', 'name', 'newer', 9)], { verify: async () => true });
        cache.seedRecord({
            scope: 'device',
            scope_id: 'dev-1',
            field: 'name',
            value: 'older',
            rev: 7,
            signer_fp: 'SHA256:aa',
            state: 'unverified',
        });
        expect(cache.lookup('device', 'dev-1', 'name').value).toBe('newer');
    });

    it('ingest upgrades an equal-rev unverified seed when the signature verifies', async () => {
        cache.seedRecord({
            scope: 'device',
            scope_id: 'dev-1',
            field: 'name',
            value: 'listed-name',
            rev: 7,
            signer_fp: 'SHA256:aa',
            state: 'unverified',
        });

        await cache.ingest([mkEntry('dev-1', 'name', 'listed-name', 7)], { verify: async () => true });

        const got = cache.lookup('device', 'dev-1', 'name');
        expect(got.value).toBe('listed-name');
        expect(got.rev).toBe(7);
        expect(got.state).toBe('verified');
    });

    it('notifyListeners fires on ingest', async () => {
        let notified = 0;
        cache.subscribe(() => notified++);
        const e = mkEntry('dev-1', 'name', 'x', 1);
        await cache.ingest([e], { verify: async () => true });
        expect(notified).toBeGreaterThanOrEqual(1);
    });

    it('subscribe returns an unsubscribe function', async () => {
        let notified = 0;
        const unsub = cache.subscribe(() => notified++);
        const e = mkEntry('dev-1', 'name', 'x', 1);
        await cache.ingest([e], { verify: async () => true });
        expect(notified).toBe(1);
        unsub();
        const e2 = mkEntry('dev-1', 'name', 'y', 2);
        await cache.ingest([e2], { verify: async () => true });
        expect(notified).toBe(1);  // still 1 — unsub worked
    });
});

function mkEntry(scope_id, field, value, rev) {
    return {
        scope: 'device', scope_id, field,
        value: new TextEncoder().encode(value),
        rev, issued_at: 100,
        signer_fp: 'SHA256:aa', sig: new Uint8Array(64),
    };
}
