import { describe, it, expect } from 'vitest';
import { fragmentClass, readSource } from './helpers/source.js';
import { terminal } from './helpers/terminal.js';

const sidebar = fragmentClass(readSource('js/sidebar.js')).prototype;

// 2026-11-07 feedback: the "Session ended · showing the cached last page"
// banner used to be WRITTEN INTO the terminal — on a fullscreen TUI it
// overwrote the very picture the user came to see. It must now be a
// one-shot popup over the CURRENT session only: nothing is ever written
// into the terminal stream, and the frozen page stays fully
// visible/selectable after OK.
describe('frozen finalize popup (2026-11-07)', () => {
    const finalize = terminal._frozenFinalize;

    const makeFake = ({ currentSessionId = 's1', capturedAt = 1790000000 } = {}) => {
        const calls = { writes: [], overlay: [], hidden: 0, setConnected: [], freezeUI: 0, connDot: 0 };
        const entry = {
            frozenView: { state: 'loading', capturedAtUnix: capturedAt },
            ws: { close: () => {} },
            term: { write: (...a) => calls.writes.push(a) },
            frozenLoadTimer: null,
        };
        const fake = {
            currentSessionId,
            terminals: { s1: entry },
            setConnected: (v) => calls.setConnected.push(v),
            _hideOverlay: () => { calls.hidden += 1; },
            _syncSessionLoadingVisibility: () => {},
            _clearConnDotReconnecting: () => { calls.connDot += 1; },
            _terminalT: (key) => `[${key}]`,
            _showOverlayState: (prefix, opts) => calls.overlay.push({ prefix, opts }),
            _updateFreezeUI: () => { calls.freezeUI += 1; },
        };
        return { fake, entry, calls };
    };

    it('writes NOTHING into the terminal; pops the frozen overlay on the current session', () => {
        const { fake, entry, calls } = makeFake();
        finalize.call(fake, 's1', entry);
        expect(calls.writes).toEqual([]); // the terminal stream is never touched
        expect(calls.overlay.length).toBe(1);
        const { prefix, opts } = calls.overlay[0];
        expect(prefix).toBe('overlay_session_frozen');
        expect(opts.mode).toBe('ended'); // terminal state → OK/Close semantics
        expect(opts.vars.time).toBeTypeOf('string');
        expect(opts.vars.time).not.toBe('[frozen_banner_no_time]');
    });

    it('a BACKGROUND session freeze never pops over what the user is viewing', () => {
        const { fake, entry, calls } = makeFake({ currentSessionId: 'other' });
        finalize.call(fake, 's1', entry);
        expect(calls.overlay).toEqual([]);
        expect(calls.writes).toEqual([]);
    });

    it('followup-review P2: the foreground seal also clears the conn UI and badge', () => {
        const { fake, entry, calls } = makeFake();
        finalize.call(fake, 's1', entry);
        expect(calls.setConnected).toEqual([false]);
        expect(calls.hidden).toBe(1);
        expect(calls.connDot).toBe(1);
        expect(calls.freezeUI).toBe(1); // frozenBadge sync for the cached page
    });

    it('followup-review P2: a BACKGROUND seal leaves the visible session\'s UI untouched', () => {
        const { fake, entry, calls } = makeFake({ currentSessionId: 'other' });
        finalize.call(fake, 's1', entry);
        expect(calls.setConnected).toEqual([]); // no disconnect of someone else
        expect(calls.hidden).toBe(0);          // no overlay dismiss
        expect(calls.connDot).toBe(0);         // no reconnecting-dot clear
        expect(calls.freezeUI).toBe(1);        // badge still refreshes (global hint)
    });

    it('a missing capture time still resolves its placeholder (no {time} leak)', () => {
        const { fake, entry, calls } = makeFake({ capturedAt: 0 });
        finalize.call(fake, 's1', entry);
        expect(calls.overlay.length).toBe(1);
        expect(calls.overlay[0].opts.vars.time).toBe('[frozen_banner_no_time]');
    });

    it('the seal itself is unchanged: WS closed, entry dead-readonly, state done', () => {
        const { fake, entry } = makeFake();
        let wsClosed = false;
        entry.ws = { close: () => { wsClosed = true; } };
        finalize.call(fake, 's1', entry);
        expect(wsClosed).toBe(true);
        expect(entry.ws).toBeNull();
        expect(entry.ended).toBe(true);
        expect(entry.deadSessionKind).toBe('exited');
        expect(entry.frozenView.state).toBe('done');
        expect(entry.frozenView.capturedAtUnix).toBe(1790000000);
    });
});

// followup-review P2: frozenBadge serves two independent meanings — the
// user's output-freeze toggle (_frozen) and the CURRENT session's
// finalized cached page (frozenView.state === 'done'). A cached page
// must NEVER set _frozen=true (that flag refuses input and buffers
// output — both meaningless on a dead entry).
describe('frozenBadge dual meaning (sidebar _updateFreezeUI)', () => {
    const updateFreezeUI = sidebar._updateFreezeUI;

    const makeBadgeDoc = () => {
        const els = {};
        els.frozenBadge = { style: { display: 'unset' } };
        els.freezeBtn = null; // the btn/dropdown branches are no-ops on null
        els.navDropdownFreezeItem = null;
        return {
            els,
            doc: { getElementById: (id) => els[id] || null },
            badge: els.frozenBadge,
        };
    };

    const run = ({ frozen, terminals, currentSessionId }) => {
        const { doc, badge } = makeBadgeDoc();
        const fake = {
            _frozen: frozen,
            terminals: terminals || {},
            currentSessionId: currentSessionId || null,
            _syncFreezeButton() {},
            _syncNavDropdown() {},
        };
        const prevDoc = global.document;
        global.document = doc; // the compiled method resolves `document` globally
        try {
            updateFreezeUI.call(fake);
        } finally {
            global.document = prevDoc;
        }
        return badge.style.display;
    };

    it('shows for the user output-freeze toggle (unchanged meaning)', () => {
        expect(run({ frozen: true })).toBe('flex');
        expect(run({ frozen: false })).toBe('none');
    });

    it('shows for the CURRENT session\'s finalized cached page, without _frozen', () => {
        const terminals = { s1: { frozenView: { state: 'done' } } };
        expect(run({ frozen: false, terminals, currentSessionId: 's1' })).toBe('flex');
        // a different visible session: the cached page belongs to the
        // background — the badge follows the CURRENT entry only
        expect(run({ frozen: false, terminals, currentSessionId: 's2' })).toBe('none');
        // loading (not yet sealed) is not a hint yet
        expect(run({
            frozen: false,
            terminals: { s1: { frozenView: { state: 'loading' } } },
            currentSessionId: 's1',
        })).toBe('none');
    });
});
