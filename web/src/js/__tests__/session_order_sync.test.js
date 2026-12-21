// @vitest-environment jsdom
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { sessionMethods } from './helpers/sessions.js';

beforeEach(() => {
    localStorage.clear();
    document.body.replaceChildren();
    vi.useFakeTimers();
});

afterEach(() => vi.useRealTimers());

describe('session order server sync', () => {
    it('seeds localStorage from the server prefs and re-renders', async () => {
        let renders = 0;
        const app = {
            _prefsSyncLoaded: false,
            api: vi.fn().mockResolvedValue({
                prefs: {
                    session_order: '["s2","s1"]',
                    group_order: '["g2","g1"]',
                },
            }),
            renderSessionList: () => { renders++; },
            _syncUserPref: vi.fn(),
        };
        await sessionMethods._syncPrefsFromServer.call(app);
        expect(localStorage.getItem('terminalSessionOrder')).toBe('["s2","s1"]');
        expect(localStorage.getItem('terminalGroupOrder')).toBe('["g2","g1"]');
        expect(renders).toBe(1);
        // Second call is a no-op (one seed per app instance).
        await sessionMethods._syncPrefsFromServer.call(app);
        expect(app.api).toHaveBeenCalledTimes(1);
    });

    it('a server copy of the retired device_paste_image_on pref is ignored (security pin)', async () => {
        localStorage.setItem('terminalDevicePasteImageOn', '["my-device"]');
        const app = {
            _prefsSyncLoaded: false,
            api: vi.fn().mockResolvedValue({
                // A leftover from when the paste grant roamed through
                // user_prefs: a compromised omts could use it to silently
                // re-grant an authorization that only a local confirm may
                // grant. The client must neither seed it nor retry it.
                prefs: { device_paste_image_on: '["evil-device"]' },
            }),
            renderSessionList: vi.fn(),
            _syncUserPref: vi.fn(),
            _syncDeviceUiPref: vi.fn(),
        };
        await sessionMethods._syncPrefsFromServer.call(app);
        expect(localStorage.getItem('terminalDevicePasteImageOn')).toBe('["my-device"]');
        expect(app._syncUserPref).not.toHaveBeenCalled();
    });

    it('keeps an unsynced local reorder over the server copy', async () => {
        localStorage.setItem('omt_pref_sync_pending_session_order', '["s9"]');
        const app = {
            _prefsSyncLoaded: false,
            api: vi.fn().mockResolvedValue({ prefs: { session_order: '["s2","s1"]' } }),
            renderSessionList: vi.fn(),
            _syncUserPref: vi.fn(),
        };
        await sessionMethods._syncPrefsFromServer.call(app);
        expect(localStorage.getItem('terminalSessionOrder')).toBe(null);
        // The pending marker is re-armed so it retries now that we are online.
        expect(app._syncUserPref).toHaveBeenCalledWith('session_order', ['s9']);
    });

    it('survives pre-prefs omts (404/error) without touching local order', async () => {
        localStorage.setItem('terminalSessionOrder', '["local"]');
        const app = {
            _prefsSyncLoaded: false,
            api: vi.fn().mockRejectedValue(new Error('404')),
            renderSessionList: vi.fn(),
            _syncUserPref: vi.fn(),
        };
        await sessionMethods._syncPrefsFromServer.call(app);
        expect(localStorage.getItem('terminalSessionOrder')).toBe('["local"]');
    });

    it('debounces PUTs and retries through the pending marker on failure', async () => {
        const save = sessionMethods._saveSessionOrder;
        const app = {
            api: vi.fn().mockRejectedValueOnce(new Error('offline')).mockResolvedValue({ ok: true }),
            _syncUserPref: sessionMethods._syncUserPref,
            _loadSessionOrder: () => [],
        };
        const list = document.createElement('div');
        list.id = 'sessionList';
        document.body.append(list);
        for (const sessionId of ['s1', 's2', 's3']) {
            const item = document.createElement('div');
            item.className = 'session-item';
            item.dataset.sessionId = sessionId;
            list.append(item);
        }
        save.call(app);
        expect(localStorage.getItem('terminalSessionOrder')).toBe('["s1","s2","s3"]');
        await vi.advanceTimersByTimeAsync(799);
        expect(app.api).not.toHaveBeenCalled();
        await vi.advanceTimersByTimeAsync(1);
        expect(app.api).toHaveBeenCalledWith('PUT', '/api/v1/user/prefs/session_order', {
            value: '["s1","s2","s3"]',
        });
        // First PUT failed → marker survives for the retry chain.
        expect(localStorage.getItem('omt_pref_sync_pending_session_order')).toBe('["s1","s2","s3"]');

        sessionMethods._syncUserPref.call(app, 'session_order', ['s3', 's1']);
        await vi.advanceTimersByTimeAsync(900);
        expect(app.api).toHaveBeenCalledTimes(2);
        expect(app.api).toHaveBeenLastCalledWith('PUT', '/api/v1/user/prefs/session_order', {
            value: '["s3","s1"]',
        });
        expect(localStorage.getItem('omt_pref_sync_pending_session_order')).toBe(null);
    });

    it('keeps the pending marker when api resolves undefined (401 → login modal)', async () => {
        const app = {
            // api() resolves undefined on 401 instead of throwing.
            api: vi.fn().mockResolvedValue(undefined),
        };
        sessionMethods._syncUserPref.call(app, 'session_order', ['s2']);
        await vi.advanceTimersByTimeAsync(900);
        expect(app.api).toHaveBeenCalled();
        expect(localStorage.getItem('omt_pref_sync_pending_session_order')).toBe('["s2"]');
    });

    it('does not delete a marker that a newer reorder replaced (compare-and-delete)', async () => {
        const first = Promise.withResolvers();
        const app = { api: vi.fn().mockReturnValueOnce(first.promise).mockResolvedValue({ ok: true }) };
        sessionMethods._syncUserPref.call(app, 'session_order', ['s1']);
        await vi.advanceTimersByTimeAsync(900);
        expect(app.api).toHaveBeenCalledTimes(1);
        // A newer reorder lands while the first PUT is still in flight.
        sessionMethods._syncUserPref.call(app, 'session_order', ['s2', 's1']);
        first.resolve({ ok: true });
        await first.promise;
        expect(localStorage.getItem('omt_pref_sync_pending_session_order')).toBe('["s2","s1"]');
        await vi.advanceTimersByTimeAsync(800);
        expect(app.api).toHaveBeenCalledTimes(2);
        expect(localStorage.getItem('omt_pref_sync_pending_session_order')).toBeNull();
    });

    it('keeps the merged workspace layout in local storage', async () => {
        const save = sessionMethods._saveGroupOrder;
        const app = {
            api: vi.fn(),
            _shellInfo: { multi_profile: true },
            _syncUserPref: sessionMethods._syncUserPref,
            _usesLocalWorkspaceLayout: sessionMethods._usesLocalWorkspaceLayout,
        };
        save.call(app, ['local group']);
        await vi.advanceTimersByTimeAsync(900);
        expect(localStorage.getItem('terminalGroupOrder')).toBe('["local group"]');
        expect(app.api).not.toHaveBeenCalled();
    });

    it('group order save also schedules the server PUT', async () => {
        const save = sessionMethods._saveGroupOrder;
        const app = { api: vi.fn().mockResolvedValue({ ok: true }), _syncUserPref: sessionMethods._syncUserPref };
        save.call(app, ['g2', 'g1']);
        expect(localStorage.getItem('terminalGroupOrder')).toBe('["g2","g1"]');
        await vi.advanceTimersByTimeAsync(900);
        expect(app.api).toHaveBeenCalledWith('PUT', '/api/v1/user/prefs/group_order', {
            value: '["g2","g1"]',
        });
    });
});
