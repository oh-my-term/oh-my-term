import { describe, it, expect, beforeEach } from 'vitest';
import { readSource } from './helpers/source.js';
import { JSDOM } from 'jsdom';

const source = readSource('js/reload_diag.js');

function makeWin({ storage } = {}) {
    const dom = new JSDOM('<!doctype html><html><body></body></html>', { url: 'https://omt.test/' });
    const win = dom.window;
    if (storage) for (const [k, v] of Object.entries(storage)) win.localStorage.setItem(k, v);
    win.__OMT_WEB_ASSETS_VERSION__ = '4.2.57';
    win.performance.getEntriesByType = (type) => (type === 'navigation'
        ? [{ type: 'reload', startTime: 0 }] : []);
    // Evaluate the module body in the window's realm so its addEventListener
    // calls land on this window.
    const install = new Function('window', 'localStorage', 'document', 'performance',
        source.replace(/^export /m, '') + '\nreturn installReloadDiag(window);');
    return { win, api: install(win, win.localStorage, win.document, win.performance) };
}

describe('reload_diag (gitea #10 page-lifetime forensics)', () => {
    it('fresh install records boot with prev.none and arms the alive marker', () => {
        const { win, api } = makeWin();
        const boot = api.dump().entries[0];
        expect(boot.k).toBe('boot');
        expect(boot.nav).toBe('reload');
        expect(boot.prev).toEqual({ none: true });
        expect(boot.ver).toBe('4.2.57');
        expect(api.dump().alive).toBeTruthy(); // armed for the next boot's judgment
    });

    it('a surviving alive marker from the previous page reads as an abrupt end', () => {
        const stale = new Date(Date.now() - 90_000).toISOString();
        const { api } = makeWin({ storage: { omt_diag_alive: stale } });
        const boot = api.dump().entries[0];
        expect(boot.prev.abrupt).toBe(true);
        expect(boot.prev.gap_s).toBe(90);
    });

    it('an exit marker (pagehide ran last time) reads as a clean end', () => {
        const stale = new Date(Date.now() - 30_000).toISOString();
        const { api } = makeWin({ storage: { omt_diag_exit: stale } });
        const boot = api.dump().entries[0];
        expect(boot.prev.clean).toBe(true);
        expect(boot.prev.gap_s).toBe(30);
    });

    it('pagehide clears alive, writes exit and records session stats', () => {
        const { win, api } = makeWin();
        win.app = {
            terminals: {
                a: { term: { buffer: { normal: { length: 4200 }, alternate: { length: 24 } } } },
                b: { term: { buffer: { normal: { length: 0 }, alternate: { length: 60 } } } },
            },
        };
        win.dispatchEvent(new win.Event('pagehide'));
        const dump = api.dump();
        expect(dump.alive).toBeNull();
        expect(dump.exit).toBeTruthy();
        const last = dump.entries[dump.entries.length - 1];
        expect(last.k).toBe('pagehide');
        expect(last).toMatchObject({ sessions: 2, bufRows: 4200, altRows: 84 });
    });

    it('counts the normal buffer even while the alternate is active (vim case)', () => {
        // 10k-line scrollback stays alive under the 24-line alternate —
        // reading only `.active` would report ~0 rows at peak heap.
        const { win, api } = makeWin();
        win.app = { terminals: { v: { term: { buffer: {
            normal: { length: 10024 }, alternate: { length: 24 },
        } } } } };
        win.dispatchEvent(new win.Event('pagehide'));
        const last = api.dump().entries.at(-1);
        expect(last).toMatchObject({ bufRows: 10024, altRows: 24 });
    });

    it('a throwing localStorage getter degrades to no diagnostics, not an exception', () => {
        const dom = new JSDOM('<!doctype html><html><body></body></html>', { url: 'https://omt.test/' });
        const win = dom.window;
        Object.defineProperty(win, 'localStorage', {
            configurable: true,
            get() { throw new Error('storage blocked'); },
        });
        const install = new Function('window', 'localStorage', 'document', 'performance',
            source.replace(/^export /m, '') + '\nreturn installReloadDiag(window);');
        expect(() => install(win, undefined, win.document, win.performance)).not.toThrow();
        expect(install(win, undefined, win.document, win.performance)).toBeNull();
    });

    it('a BFCache restore (pageshow persisted) re-arms alive so a later kill still reads abrupt', () => {
        const { win, api } = makeWin();
        win.dispatchEvent(new win.Event('pagehide'));
        expect(api.dump().alive).toBeNull();

        win.dispatchEvent(new win.Event('pageshow')); // plain show: no re-arm
        expect(api.dump().alive).toBeNull();

        const persisted = new win.Event('pageshow');
        Object.defineProperty(persisted, 'persisted', { value: true });
        win.dispatchEvent(persisted);
        const dump = api.dump();
        expect(dump.alive).toBeTruthy();
        expect(dump.exit).toBeNull();
        expect(dump.entries.at(-1).k).toBe('resume');
    });

    it('boot archives the previous heartbeat into prev.lastHbMs (death-time narrowing)', () => {
        const hbT = Date.now() - 30_000;
        const { api } = makeWin({ storage: { omt_diag_hb: JSON.stringify({ t: hbT, seq: 7 }) } });
        const boot = api.dump().entries[0];
        expect(boot.prev.lastHbMs).toBe(hbT);
    });

    it('js errors land in the ring as fingerprinted jserr entries', () => {
        const { win, api } = makeWin();
        win.dispatchEvent(new win.ErrorEvent('error', { message: 'boom at node 42' }));
        const last = api.dump().entries.at(-1);
        expect(last.k).toBe('jserr');
        expect(last.m).toBe('boom at node N');
    });

    it('navIntent records audited navigation reasons for the next boot to attribute', () => {
        const { api } = makeWin();
        api.navIntent('ota-activate', 'reload');
        const last = api.dump().entries.at(-1);
        expect(last).toMatchObject({ k: 'nav_intent', reason: 'ota-activate', target: 'reload' });
    });

    it('clear also wipes the heartbeat key', () => {
        const { win, api } = makeWin();
        expect(api.dump().hb).toBeTruthy();
        api.clear();
        expect(api.dump().hb).toBeNull();
    });

    it('visibility hidden snapshots are throttled to one per minute', () => {
        const { win, api } = makeWin();
        Object.defineProperty(win.document, 'visibilityState', {
            configurable: true, value: 'hidden',
        });
        win.document.dispatchEvent(new win.Event('visibilitychange'));
        win.document.dispatchEvent(new win.Event('visibilitychange'));
        const bgs = api.dump().entries.filter((e) => e.k === 'bg');
        expect(bgs.length).toBe(1);
    });

    it('the ring is capped at 24 entries', () => {
        const { win, api } = makeWin();
        for (let i = 0; i < 30; i++) {
            win.dispatchEvent(new win.Event('pagehide'));
        }
        expect(api.dump().entries.length).toBeLessThanOrEqual(24);
    });

    it('clear wipes the ring', () => {
        const { api } = makeWin();
        expect(api.dump().entries.length).toBeGreaterThan(0);
        api.clear();
        expect(api.dump().entries).toEqual([]);
    });
});
