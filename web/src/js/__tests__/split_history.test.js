// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { IDBFactory, IDBKeyRange } from 'fake-indexeddb';
import { fragmentClass, readSource } from './helpers/source.js';

const App = fragmentClass(readSource('js/split_view.js'));
function windowApp(user = 1) {
    return Object.assign(new App(), {
        _userId: user, _serverUrl: 'https://example.org', _shellInfo: { desktop_shell: true, split_windows: true },
        showToast: vi.fn(), t: k => k,
    });
}
const pos = sid => ({ sid, col: 0, row: 0, width: 1, height: 1, minimized: false });
function layout(sid) {
    return { columns: 2, rows: 1, positions: [pos(sid)], updatedAt: 100 };
}
function save(app, sid, id = 'a'.repeat(32), options) {
    const view = { layoutId: id, storageKey: app._splitLayoutKey(id), columns: 2, rows: 1,
        panes: new Map(sid ? [[sid, pos(sid)]] : []) };
    app._splitSaveLayout(view, options);
    return view;
}
const ids = async app => (await app._splitHistoryPage(app._splitLayoutKey())).map(r => r.saved.positions[0].sid);
beforeEach(() => {
    localStorage.clear();
    vi.stubGlobal('indexedDB', new IDBFactory());
    vi.stubGlobal('IDBKeyRange', IDBKeyRange);
});
afterEach(() => {
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
});

describe('Split View recovery', () => {
    it('ignores opening, focusing and closing a view with an automatically placed pane', async () => {
        const app = windowApp();
        const view = save(app, 'auto', 'legacy', { opening: true });
        view.activeSessionId = 'auto';
        app._splitSaveLayout(view);
        app._splitSaveLayout(view);
        expect(app._splitReadLayout(view.storageKey)).toMatchObject({ opening: true, positions: [pos('auto')] });
        await windowApp()._splitRecoverArchives();
        expect(app._splitSavedLayouts(app._splitLayoutKey(), true)).toEqual([]);
        expect(await ids(app)).toEqual([]);
        view.columns = 3;
        app._splitSaveLayout(view);
        await app._splitRecoverArchives();
        expect(await ids(app)).toEqual(['auto']);
        const before = localStorage.getItem(view.storageKey);
        const reopened = { ...view, lastSaved: undefined, savedStructure: undefined };
        app._splitSaveLayout(reopened, { opening: true });
        app._splitSaveLayout(reopened);
        expect(localStorage.getItem(view.storageKey)).toBe(before);
        expect(await ids(app)).toEqual(['auto']);
    });

    it('does not migrate an unopened window handoff into history', async () => {
        const app = windowApp();
        localStorage.setItem(app._splitLayoutKey('b'.repeat(32)), JSON.stringify({ ...layout('seed'), opening: true }));
        await app._splitRecoverArchives();
        expect(app._splitSavedLayouts(app._splitLayoutKey(), true)).toEqual([]);
        expect(await ids(app)).toEqual([]);
    });

    it('archives the old format before an empty save and survives damage to the current layout', async () => {
        const app = windowApp();
        const key = app._splitLayoutKey('a'.repeat(32));
        localStorage.setItem(key, JSON.stringify(layout('old')));
        save(app, null);
        await app._splitRecoverArchives();
        localStorage.setItem(key, '{');
        expect(await ids(windowApp())).toEqual(['old']);
        expect(await ids(windowApp(2))).toEqual([]);
    });

    it('imports unopened older layouts once across restarts', async () => {
        const app = windowApp();
        localStorage.setItem(app._splitLayoutKey(), JSON.stringify(layout('unopened')));
        await app._splitRecoverArchives();
        await windowApp()._splitRecoverArchives();
        localStorage.clear();
        expect(await ids(windowApp())).toEqual(['unopened']);
    });

    it('preserves both concurrent revisions and ignores focus-only changes', async () => {
        const app = windowApp();
        const other = windowApp();
        const view = save(app, 'left');
        view.activeSessionId = 'left';
        app._splitSaveLayout(view);
        save(other, 'right');
        await app._splitRecoverArchives();
        expect(app._splitPendingArchives(app._splitLayoutKey())).toEqual([]);
        localStorage.clear();
        expect((await ids(windowApp())).sort()).toEqual(['left', 'right']);
    });

    it('can read and replay staged writes after a failed database commit', async () => {
        const app = windowApp();
        app._splitHistoryTransaction = vi.fn().mockRejectedValue(new Error('unavailable'));
        save(app, 'staged');
        expect(await ids(app)).toEqual(['staged']);
        expect(app.showToast).toHaveBeenCalledTimes(1);
        const restarted = windowApp();
        await restarted._splitRecoverArchives();
        expect(restarted._splitPendingArchives(restarted._splitLayoutKey())).toEqual([]);
        expect(await ids(restarted)).toEqual(['staged']);
    });

    it('does not replace the only old record when staging exceeds quota', () => {
        const app = windowApp();
        const key = app._splitLayoutKey('a'.repeat(32));
        localStorage.setItem(key, JSON.stringify(layout('last')));
        vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => { throw new Error('quota'); });
        save(app, 'new');
        expect(app._splitReadLayout(key)).toEqual(layout('last'));
        expect(app.showToast).toHaveBeenCalled();
    });

    it('retains pruned legacy layouts and opens a separate copy', async () => {
        const app = windowApp();
        for (let i = 0; i < 11; i++) {
            const key = app._splitLayoutKey(i.toString(16).padStart(32, '0'));
            localStorage.setItem(key, JSON.stringify({ ...layout('item-' + i), updatedAt: 100 + i }));
        }
        const active = save(app, 'current', 'f'.repeat(32));
        await app._splitPruneRecentLayouts(active);
        await app._splitRecoverArchives();
        const records = await app._splitHistoryPage(app._splitLayoutKey());
        expect(records.map(r => r.saved.positions[0].sid)).toEqual(expect.arrayContaining(['item-0','item-1']));
        const openSplitWindow = vi.fn().mockResolvedValue(true);
        vi.stubGlobal('__omtShellBridge', { openSplitWindow });
        await app._splitRestoreCopy(records.find(r => r.saved.positions[0].sid === 'item-0').saved);
        const copy = openSplitWindow.mock.calls[0][2];
        expect(app._splitReadLayout(app._splitLayoutKey(copy)).positions[0].sid).toBe('item-0');
        expect(app._splitReadLayout(active.storageKey).positions[0].sid).toBe('current');
        await app._splitRecoverArchives();
    });

    it('paginates same-millisecond saves without gaps', async () => {
        const app = windowApp();
        const scope = app._splitLayoutKey();
        await Promise.all(Array.from({ length: 37 }, (_, i) =>
            app._splitArchive(scope, 'legacy', { ...layout(String(i)), revision: app._splitNewLayoutId() })));
        const first = (await app._splitHistoryPage(scope)).slice(0, 30);
        const next = await app._splitHistoryPage(scope, first.at(-1).saved);
        expect(new Set([...first, ...next].map(r => r.saved.revision)).size).toBe(37);
    });
});
