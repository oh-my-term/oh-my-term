import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { terminal } from './helpers/terminal.js';

// The 2026-09-19 lab live-fire: a deploy (server restart) drops the
// relay WS, the user collapses the reconnect overlay into the capsule, and
// the recovery that follows never clears it — setConnected(true) either ran
// before the capsule existed or the recovery chain (attempt completion)
// never calls it. The capsule then announces "Reconnecting" on a fully
// interactive session for minutes. These tests pin the clear hooks AND the
// codex r1 counterexamples: a device-side disconnect and a mid-E2E recovery
// must NOT be swept as "recovered", and the collapsed-mode bookkeeping must
// be reset so the NEXT real disconnect still gets its overlay.

function makeNode(id) {
    return {
        id,
        style: {},
        dataset: {},
        classList: {
            _set: new Set(),
            add(cls) { this._set.add(cls); },
            remove(cls) { this._set.delete(cls); },
            toggle(cls, on) { on ? this._set.add(cls) : this._set.delete(cls); },
            contains(cls) { return this._set.has(cls); },
        },
        title: '',
        querySelector: () => null,
    };
}

function installDom() {
    const nodes = {
        connDot: makeNode('connDot'),
        disconnectedOverlay: makeNode('disconnectedOverlay'),
        reconnectCapsule: makeNode('reconnectCapsule'),
        terminalArea: makeNode('terminalArea'),
        overlayRetryCountdown: makeNode('overlayRetryCountdown'),
        viewTabFiles: makeNode('viewTabFiles'),
    };
    nodes.disconnectedOverlay.style.display = 'none';
    globalThis.document = { getElementById: (id) => nodes[id] || null };
    return nodes;
}

function makeApp({ entry } = {}) {
    const nodes = installDom();
    const app = {
        terminals: { sid: entry || {} },
        currentSessionId: 'sid',
        connected: null,
        _reconnectOverlayCollapsed: null,
        _reconnectOverlayCollapsibleModes: new Set([
            'loading', 'loading-timeout', 'reconnect-prompt', 'disconnected',
        ]),
        _terminalT: vi.fn((key) => `t:${key}`),
        _resetSessionLoading: vi.fn(),
        _finishReconnectAttempt: vi.fn((sidArg, e) => {
            e.reconnectAttemptActive = false;
            e.reconnectAttempt = 0;
        }),
        _shouldShowSessionLoading: vi.fn(() => false),
        _updateInputboxVisibility: vi.fn(),
        _restoreInputboxState: vi.fn(),
        _updateHeaderReconnectBtn: vi.fn(),
        _hideReconnectCapsule: terminal._hideReconnectCapsule,
        _hideOverlay: terminal._hideOverlay,
        _hideReconnectCountdown: terminal._hideReconnectCountdown,
        _stopReconnectCountdownTicker: terminal._stopReconnectCountdownTicker,
        _reconnectCapsuleStale: terminal._reconnectCapsuleStale,
        _clearStaleReconnectCapsule: terminal._clearStaleReconnectCapsule,
        collapseReconnectOverlay: terminal.collapseReconnectOverlay,
        expandReconnectOverlay: terminal.expandReconnectOverlay,
        _maybeCompleteReconnectAttempt: terminal._maybeCompleteReconnectAttempt,
    };
    return { app, nodes };
}

function uninstallDom() {
    delete globalThis.document;
}

/** A session that has fully recovered: connected, relay-confirmed, no
 * reconnect attempt in flight, no pending recovery step. */
function healthyEntry() {
    return { ended: false, wsConfirmed: true, reconnectAttemptActive: false };
}

function showOverlay(nodes, mode = 'loading') {
    nodes.disconnectedOverlay.style.display = 'flex';
    nodes.disconnectedOverlay.dataset.mode = mode;
}

describe('stale reconnect capsule (2026-09-19 live-fire)', () => {
    beforeEach(() => vi.useFakeTimers());
    afterEach(() => { vi.useRealTimers(); uninstallDom(); });

    it('collapsing an already-recovered overlay mints no capsule at all', () => {
        // Recovery raced the user's click: setConnected(true) ran while the
        // overlay was still on screen. The click must just take the overlay
        // down — a capsule born here would be a leftover from birth.
        const { app, nodes } = makeApp({ entry: healthyEntry() });
        app.connected = true;
        showOverlay(nodes, 'loading');

        app.collapseReconnectOverlay();
        expect(nodes.disconnectedOverlay.style.display).toBe('none');
        expect(nodes.reconnectCapsule.style.display).toBe('none');
        expect(nodes.terminalArea.classList.contains('reconnect-capsule-visible')).toBe(false);
        expect(app._reconnectOverlayCollapsed).toBeNull();
    });

    it('keeps the capsule while the session is genuinely reconnecting', () => {
        const { app, nodes } = makeApp({
            entry: { ended: false, wsConfirmed: false, reconnectAttemptActive: true },
        });
        app.connected = false;
        showOverlay(nodes, 'loading');

        app.collapseReconnectOverlay();
        vi.advanceTimersByTime(1000);
        // Still up = the capsule is an honest promise, not a leftover.
        expect(nodes.reconnectCapsule.style.display).toBe('flex');
    });

    it('collapses into a capsule mid-reconnect, then the recovery endpoint sweeps it', () => {
        // The live-fire sequence: collapse while the WS is down, the relay
        // comes back, the attempt completes — the capsule must not outlive
        // the recovery.
        const { app, nodes } = makeApp({
            entry: { ended: false, wsConfirmed: false, reconnectAttemptActive: true },
        });
        app.connected = false;
        showOverlay(nodes, 'loading');

        app.collapseReconnectOverlay();
        expect(nodes.reconnectCapsule.style.display).toBe('flex');
        expect(app._reconnectOverlayCollapsed).toBe('loading');

        // The relay comes back: confirm + connected + attempt finishes.
        app.connected = true;
        app.terminals.sid.wsConfirmed = true;
        app._maybeCompleteReconnectAttempt('sid', app.terminals.sid);
        expect(app.terminals.sid.reconnectAttemptActive).toBe(false);
        expect(nodes.reconnectCapsule.style.display).toBe('none');
        // Collapsed-mode bookkeeping went with it (codex r1 P2-1): the next
        // real disconnect must get its overlay back.
        expect(app._reconnectOverlayCollapsed).toBeNull();
    });

    it('does not sweep while a device-side offline overlay is pending', () => {
        // client_disconnected keeps the browser WS confirmed — the offline
        // grace timer is the only pending marker (codex r1 P2-2a).
        const { app, nodes } = makeApp({ entry: healthyEntry() });
        app.connected = true;
        app.terminals.sid.offlineOverlayDelayTimer = 12345;
        nodes.reconnectCapsule.style.display = 'flex';

        app._clearStaleReconnectCapsule();
        expect(nodes.reconnectCapsule.style.display).toBe('flex');

        // Grace cancelled (device_reconnected) → now it is a leftover.
        app.terminals.sid.offlineOverlayDelayTimer = null;
        app._clearStaleReconnectCapsule();
        expect(nodes.reconnectCapsule.style.display).toBe('none');
    });

    it('does not sweep while the session-loading gate is still open', () => {
        // A confirmed WS can still be mid-E2E/snapshot recovery (codex r1
        // P2-2b) — the loading gate is the authority, not wsConfirmed.
        const { app, nodes } = makeApp({ entry: healthyEntry() });
        app.connected = true;
        app._shouldShowSessionLoading = vi.fn(() => true);
        nodes.reconnectCapsule.style.display = 'flex';

        app._clearStaleReconnectCapsule();
        expect(nodes.reconnectCapsule.style.display).toBe('flex');
    });

    it('a capsule minted while collapsed stays honest until its own macrotask check', () => {
        // Collapse mid-reconnect, then the session recovers BEFORE the
        // next-tick self-check runs — the capsule is torn down then.
        const { app, nodes } = makeApp({
            entry: { ended: false, wsConfirmed: false, reconnectAttemptActive: true },
        });
        app.connected = false;
        showOverlay(nodes, 'loading');
        app.collapseReconnectOverlay();

        app.connected = true;
        app.terminals.sid.wsConfirmed = true;
        app.terminals.sid.reconnectAttemptActive = false;
        vi.advanceTimersByTime(0);
        expect(nodes.reconnectCapsule.style.display).toBe('none');
        expect(app._reconnectOverlayCollapsed).toBeNull();
    });

    it('is a real button so the keyboard can reach and activate it', () => {
        // Action delegation dispatches click only; a <div> could be neither
        // focused nor activated, leaving no way to re-open the overlay.
        const html = readFileSync(fileURLToPath(new URL('../../body.html', import.meta.url)), 'utf8');
        const tag = html.match(/<(\w+)[^>]*\bid="reconnectCapsule"[^>]*>/);
        expect(tag[1]).toBe('button');
        expect(tag[0]).toContain('type="button"');
        expect(tag[0]).toContain('data-act="expand-reconnect-overlay"');
    });

    it('hands keyboard focus to the overlay when the focused capsule expands', () => {
        const { app, nodes } = makeApp({
            entry: { ended: false, wsConfirmed: false, reconnectAttemptActive: true },
        });
        app.connected = false;
        showOverlay(nodes, 'loading');
        app.collapseReconnectOverlay();
        nodes.overlayCollapseBtn = { ...makeNode('overlayCollapseBtn'), focus: vi.fn() };

        // Pointer activation without focus on the capsule: leave focus alone.
        app.expandReconnectOverlay();
        expect(nodes.disconnectedOverlay.style.display).toBe('flex');
        expect(nodes.overlayCollapseBtn.focus).not.toHaveBeenCalled();

        app.collapseReconnectOverlay();
        globalThis.document.activeElement = nodes.reconnectCapsule;
        app.expandReconnectOverlay();
        expect(nodes.reconnectCapsule.style.display).toBe('none');
        expect(nodes.overlayCollapseBtn.focus).toHaveBeenCalledTimes(1);
    });
});
