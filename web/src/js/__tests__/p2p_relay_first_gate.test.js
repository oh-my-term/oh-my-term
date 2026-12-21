// Relay-first attach gate (2026-11-22): with the relay available, a GRANT
// is parked until the attach timeline has settled (E2E + hello + snapshot
// live, no refresh in flight, and a moment of real relay traffic), then
// released exactly once. relay-denied grants and desktop defaults bypass
// the gate. The per-device / global prefs and the WS-epoch reset are pinned
// here too.

import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { readFileSync } from 'fs';
import { dirname, join } from 'path';
import { fileURLToPath } from 'url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const termSrc = readFileSync(join(__dirname, '..', 'terminal.js'), 'utf-8');

function method(signature) {
    const start = termSrc.indexOf(signature);
    expect(start, signature).toBeGreaterThan(-1);
    const brace = termSrc.indexOf('{', start);
    let depth = 0;
    for (let i = brace; i < termSrc.length; i++) {
        if (termSrc[i] === '{') depth++;
        if (termSrc[i] === '}') {
            depth--;
            if (depth === 0) return termSrc.slice(start, i + 1);
        }
    }
    throw new Error('method not closed: ' + signature);
}

function makeApp({ mobile = true } = {}) {
    const src = `
        class GateApp {
            constructor() {
                this.terminals = {};
                this.sessions = [{ id: 'sess-1', device_id: 'dev-1' }];
                this.currentSessionId = 'sess-1';
                this._p2p = { onGrant: vi.fn(), reopen: vi.fn(), noteRelayPolicy: vi.fn() };
                this._maybeQueryP2pGrant = vi.fn();
                this._p2pBackgroundSuspended = false;
                this._p2pOnMobileShell = () => MOBILE;
                this._Proto = { MsgType: { TYPE_P2P_GRANT: 1 } };
                this._e2e = {};
            }
            ${method('getP2pRelayFirst() {')}
            ${method('setP2pRelayFirst(on) {')}
            ${method('getP2pRelayFirstDevices() {')}
            ${method('setP2pRelayFirstDevice(deviceId, mode) {')}
            ${method('p2pRelayFirstForDevice(deviceId) {')}
            ${method('p2pRelayFirstForSession(sessionId) {')}
            ${method('_p2pSwitchDwellMs(sessionId) {')}
            ${method('_attachDiag(sessionId, ev, extra) {')}
            ${method('_p2pAttachSettled(sessionId, entry) {')}
            ${method('_armP2pGrantGate(sessionId, entry) {')}
            ${method('_releaseP2pGrantGate(sessionId, entry) {')}
            ${method('_resetP2pGrantGate(sessionId, entry) {')}
            ${method('_p2pAllowedForSession(sessionId) {')}
            ${method('getP2pDisabled() {')}
            ${method('getP2pDisabledDevices() {')}
            ${method('_p2pRelayAllowedFromFlags(flags) {')}
            ${method('_handleP2pGrant(sessionId, header) {')}
            ${method('_p2pDownlinkActivate(sessionId) {')}
            ${method('_p2pDownlinkDeactivate(sessionId) {')}
            ${method('_snapshotBeginAllowed(entry, msg) {')}
        }
        return new GateApp();
    `;
    return new Function('vi', 'MOBILE', src)(vi, mobile);
}

function makeEntry(overrides = {}) {
    const now = Date.now();
    return {
        ws: { readyState: 1 },
        e2eReady: true,
        observer: { helloPending: false },
        attachSnapshotRefreshInFlight: false,
        attachSnapshotRefreshScheduled: false,
        attachSnapshotRefreshFollowupPending: false,
        attachSnapshotResizeTarget: null,
        snapshotReplay: { phase: 'live' },
        snapshotV2: null,
        _p2pRelayFrameAt: now - 3000,
        _p2pE2eReadyAt: now - 3000,
        _p2pPendingGrant: null,
        _p2pGrantGateTimer: null,
        ...overrides,
    };
}

const GRANT = { status: 'grant', name: 'stun.example:3478', policyFlags: 1 };

beforeEach(() => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date('2026-11-22T10:00:00Z'));
    globalThis.window = { __omtDiagSources: {} };
    globalThis.localStorage = {
        _m: new Map(),
        getItem(k) { return this._m.has(k) ? this._m.get(k) : null; },
        setItem(k, v) { this._m.set(k, String(v)); },
        removeItem(k) { this._m.delete(k); },
        clear() { this._m.clear(); },
    };
});

afterEach(() => {
    vi.useRealTimers();
    delete globalThis.window;
    delete globalThis.localStorage;
});

describe('relay-first policy resolution', () => {
    it('defaults on for the mobile shell, off on desktop', () => {
        expect(makeApp({ mobile: true }).getP2pRelayFirst()).toBe(true);
        expect(makeApp({ mobile: false }).getP2pRelayFirst()).toBe(false);
    });

    it('stores an explicit 0 so opting out on mobile sticks', () => {
        const app = makeApp({ mobile: true });
        app.setP2pRelayFirst(false);
        expect(localStorage.getItem('omt_p2p_relay_first')).toBe('0');
        expect(app.getP2pRelayFirst()).toBe(false);
    });

    it('per-device verdict overrides the global default', () => {
        const app = makeApp({ mobile: true });
        app.setP2pRelayFirstDevice('dev-1', 'off');
        expect(app.p2pRelayFirstForDevice('dev-1')).toBe(false);
        expect(app.p2pRelayFirstForDevice('dev-2')).toBe(true);
        expect(app.p2pRelayFirstForSession('sess-1')).toBe(false);
        app.setP2pRelayFirstDevice('dev-1', 'on');
        expect(app.p2pRelayFirstForSession('sess-1')).toBe(true);
    });

    it('dwell is independent of relay-first (desktop keeps it too)', () => {
        expect(makeApp({ mobile: true })._p2pSwitchDwellMs('sess-1')).toBe(3000);
        const desktop = makeApp({ mobile: false });
        expect(desktop.getP2pRelayFirst()).toBe(false);
        expect(desktop._p2pSwitchDwellMs('sess-1')).toBe(3000);
        // A manual override still wins (including 0 to disable).
        localStorage.setItem('omt_p2p_switch_dwell_ms', '0');
        expect(desktop._p2pSwitchDwellMs('sess-1')).toBe(0);
    });
});

describe('relay-first grant gate', () => {
    it('parks an allowed grant until the attach settles, then releases once', async () => {
        const app = makeApp({ mobile: true });
        const entry = makeEntry({
            e2eReady: false,
            _p2pRelayFrameAt: 0,
            _p2pE2eReadyAt: 0,
        });
        app.terminals['sess-1'] = entry;

        app._handleP2pGrant('sess-1', GRANT);
        expect(app._p2p.onGrant).not.toHaveBeenCalled();
        expect(entry._p2pPendingGrant).toBeTruthy();

        // Unsettled polls keep parking.
        await vi.advanceTimersByTimeAsync(2000);
        expect(app._p2p.onGrant).not.toHaveBeenCalled();

        // E2E done + relay traffic seen for > 2.5s; geometry of the attach
        // is still mid-flight → still parked.
        entry.e2eReady = true;
        entry.attachSnapshotRefreshInFlight = true;
        entry._p2pRelayFrameAt = Date.now() - 3000;
        entry._p2pE2eReadyAt = Date.now() - 3000;
        await vi.advanceTimersByTimeAsync(1000);
        expect(app._p2p.onGrant).not.toHaveBeenCalled();

        entry.attachSnapshotRefreshInFlight = false;
        await vi.advanceTimersByTimeAsync(500);
        expect(app._p2p.onGrant).toHaveBeenCalledTimes(1);
        expect(app._p2p.onGrant.mock.calls[0][1].relayAllowed).toBe(true);

        // The gate stops polling after the release.
        await vi.advanceTimersByTimeAsync(2000);
        expect(app._p2p.onGrant).toHaveBeenCalledTimes(1);
    });

    it('applies the relay policy even while the grant is parked', () => {
        const app = makeApp({ mobile: true });
        const entry = makeEntry({ e2eReady: false });
        app.terminals['sess-1'] = entry;

        // denied -> allowed while the attach is unsettled: the negotiation
        // still parks, but the policy must land NOW (it is what reopens the
        // relay for input during the wait).
        app._p2p.noteRelayPolicy.mockClear();
        app._handleP2pGrant('sess-1', GRANT);
        expect(app._p2p.onGrant).not.toHaveBeenCalled();
        expect(app._p2p.noteRelayPolicy).toHaveBeenCalledWith('sess-1', true);
        expect(entry._p2pPendingGrant).toBeTruthy();
    });

    it('dedupes only the unsequenced raw BEGIN; distinct boundaries are distinct snapshots', () => {
        const app = makeApp({ mobile: true });
        const entry = { snapshotReplay: { phase: 'live' } };

        // Idle: either carrier starts a new snapshot.
        expect(app._snapshotBeginAllowed(entry, {})).toBe(true);
        entry.snapshotReplay.phase = 'snapshot_pending';
        // Same carrier may supersede its own transaction.
        expect(app._snapshotBeginAllowed(entry, {})).toBe(true);
        // The other carrier's copy of the SAME raw BEGIN is the duplicate.
        expect(app._snapshotBeginAllowed(entry, { _viaP2p: true })).toBe(false);

        // Distinct encrypted boundaries were already seq-deduped by the
        // gate — a second one IS a second snapshot, whatever carrier.
        expect(app._snapshotBeginAllowed(entry, { _fromBoundary: true })).toBe(true);
        expect(app._snapshotBeginAllowed(entry, { _fromBoundary: true, _viaP2p: true })).toBe(true);
        // Duplicates of one boundary never reach here twice (gate 'dup').

        // Writing phase is still one transaction; settled replay frees both.
        entry.snapshotReplay.phase = 'snapshot_writing';
        expect(app._snapshotBeginAllowed(entry, { _viaP2p: true })).toBe(false);
        entry.snapshotReplay.phase = 'live';
        expect(app._snapshotBeginAllowed(entry, { _viaP2p: true })).toBe(true);
    });

    it('an in-progress observer replay holds the gate (loading waits for it)', () => {
        const app = makeApp({ mobile: true });
        const entry = makeEntry({
            observer: { helloPending: false, resumeResult: 'replay', replayDone: false },
        });
        expect(app._p2pAttachSettled('sess-1', entry)).toBe(false);
        entry.observer.replayDone = true;
        expect(app._p2pAttachSettled('sess-1', entry)).toBe(true);
        // The hard cap still wins over a stuck resume.
        entry.observer.replayDone = false;
        entry._p2pE2eReadyAt = Date.now() - 31000;
        expect(app._p2pAttachSettled('sess-1', entry)).toBe(true);
    });

    it('bypasses the gate when the relay is denied', () => {
        const app = makeApp({ mobile: true });
        const entry = makeEntry({ e2eReady: false });
        app.terminals['sess-1'] = entry;

        // policy word non-zero with the allow bit cleared = relay denied
        // (0 means "no policy expressed" and stays allowed).
        app._handleP2pGrant('sess-1', { ...GRANT, policyFlags: 2 });
        expect(app._p2p.onGrant).toHaveBeenCalledTimes(1);
        expect(app._p2p.onGrant.mock.calls[0][1].relayAllowed).toBe(false);
        expect(entry._p2pPendingGrant).toBeFalsy();
    });

    it('desktop default negotiates immediately', () => {
        const app = makeApp({ mobile: false });
        app.terminals['sess-1'] = makeEntry({ e2eReady: false });
        app._handleP2pGrant('sess-1', GRANT);
        expect(app._p2p.onGrant).toHaveBeenCalledTimes(1);
    });

    it('the user opting out of relay-first also bypasses the gate', () => {
        const app = makeApp({ mobile: true });
        app.setP2pRelayFirst(false);
        app.terminals['sess-1'] = makeEntry({ e2eReady: false });
        app._handleP2pGrant('sess-1', GRANT);
        expect(app._p2p.onGrant).toHaveBeenCalledTimes(1);
    });

    it('a quiet PTY is released by the 15s post-E2E cap', async () => {
        const app = makeApp({ mobile: true });
        const entry = makeEntry({ _p2pRelayFrameAt: 0, _p2pE2eReadyAt: Date.now() });
        app.terminals['sess-1'] = entry;
        app._handleP2pGrant('sess-1', GRANT);
        expect(app._p2pAttachSettled('sess-1', entry)).toBe(false);
        await vi.advanceTimersByTimeAsync(14999);
        expect(app._p2pAttachSettled('sess-1', entry)).toBe(false);
        await vi.advanceTimersByTimeAsync(1);
        expect(app._p2pAttachSettled('sess-1', entry)).toBe(true);
    });

    it('a WS epoch reset drops the parked grant and restarts the clocks', () => {
        const app = makeApp({ mobile: true });
        const entry = makeEntry({ e2eReady: false, _p2pRelayFrameAt: 0 });
        app.terminals['sess-1'] = entry;
        app._handleP2pGrant('sess-1', GRANT);
        expect(entry._p2pPendingGrant).toBeTruthy();

        app._resetP2pGrantGate('sess-1', entry);
        expect(entry._p2pPendingGrant).toBeNull();
        expect(entry._p2pRelayFrameAt).toBe(0);
        expect(entry._p2pE2eReadyAt).toBe(0);
        expect(entry._p2pGrantGateTimer).toBeNull();
    });
});
