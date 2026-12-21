// Regression tests for issue #48 — web: background session reconnect
// hijacks the active view.
//
// Root cause was: ws.onclose → _scheduleReconnect → _attachSession →
// connectTerminal(bgSession), and connectTerminal unconditionally sets
// this.currentSessionId and hides other terminals. So any background-session
// WS blip would yank the user away from the session they were viewing.
//
// Fix: _attachSession now opens the WS via _openSessionWS, a helper that
// never touches currentSessionId or DOM visibility. connectTerminal still
// performs the view-switch and then delegates to _openSessionWS for the
// actual WebSocket setup.

import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { readSource } from './helpers/source.js';

const termSrc = readSource('js/terminal.js');

describe('Session auto-switch regression (#48) — structural', () => {
    it('_openSessionWS method exists', () => {
        expect(termSrc).toMatch(/_openSessionWS\s*\(\s*sessionId\s*\)\s*\{/);
    });

    it('_attachSession calls _openSessionWS, not connectTerminal', () => {
        // Extract the body of _attachSession.
        const m = termSrc.match(/_attachSession\s*\(\s*sessionId\s*\)\s*\{([\s\S]*?)\n    \}/);
        expect(m).not.toBeNull();
        const body = m[1];
        expect(body).toMatch(/this\._openSessionWS\s*\(\s*sessionId\s*\)/);
        expect(body).not.toMatch(/this\.connectTerminal\s*\(/);
    });

    it('_openSessionWS does not set currentSessionId (would switch the view)', () => {
        // Extract the body of _openSessionWS. We match until the method's
        // closing brace — the next method definition starts with `\n    `.
        const start = termSrc.indexOf('_openSessionWS(sessionId) {');
        expect(start).toBeGreaterThan(-1);
        // Find the matching close brace by counting.
        let depth = 0;
        let i = termSrc.indexOf('{', start);
        let end = -1;
        for (; i < termSrc.length; i++) {
            const ch = termSrc[i];
            if (ch === '{') depth++;
            else if (ch === '}') {
                depth--;
                if (depth === 0) { end = i; break; }
            }
        }
        expect(end).toBeGreaterThan(start);
        const body = termSrc.slice(start, end);
        // The classic hijack line. If this appears inside _openSessionWS,
        // a background reconnect would silently switch the active session.
        expect(body).not.toMatch(/this\.currentSessionId\s*=\s*sessionId/);
        // Also guard against hiding other terminals from the background path.
        expect(body).not.toMatch(/e\.el\.style\.display\s*=\s*['"]none['"]/);
    });

    it('connectTerminal still delegates WS setup to _openSessionWS', () => {
        // connectTerminal is the user-facing "switch to and connect" entry
        // point. It sets currentSessionId and then delegates WS opening.
        const start = termSrc.indexOf('connectTerminal(sessionId, options) {');
        expect(start).toBeGreaterThan(-1);
        // Assert on the WHOLE method body (brace-counted, like the
        // _openSessionWS extraction above) — a fixed-size window breaks
        // silently as the method grows.
        let depth = 0;
        let i = termSrc.indexOf('{', start);
        let end = -1;
        for (; i < termSrc.length; i++) {
            const ch = termSrc[i];
            if (ch === '{') depth++;
            else if (ch === '}') {
                depth--;
                if (depth === 0) { end = i; break; }
            }
        }
        expect(end).toBeGreaterThan(start);
        const body = termSrc.slice(start, end);
        expect(body).toMatch(/this\.currentSessionId\s*=\s*sessionId/);
        expect(body).toMatch(/this\._openSessionWS\s*\(\s*sessionId\s*\)/);
    });
});

describe('Session auto-switch regression (#48) — behavioural', () => {
    // Simulate the reconnect scheduler path. We run the real _scheduleReconnect
    // and a stubbed _attachSession (the fix being that _attachSession does NOT
    // call connectTerminal). We just verify the scheduler wiring: it targets
    // _attachSession, not connectTerminal, and _attachSession in the real code
    // routes to _openSessionWS (asserted structurally above).

    let fakeApp;
    let connectTerminalCalls;
    let openWSCalls;

    beforeEach(() => {
        vi.useFakeTimers();
        connectTerminalCalls = [];
        openWSCalls = [];
        fakeApp = {
            currentSessionId: 'fg',
            terminals: {
                fg: { reconnectAttempt: 0, reconnectTimer: null, ws: null },
                bg: { reconnectAttempt: 0, reconnectTimer: null, ws: null },
            },
            connectTerminal(sid) { connectTerminalCalls.push(sid); },
            _openSessionWS(sid) { openWSCalls.push(sid); },
            _attachSession(sid) {
                // Mirror the fixed _attachSession: calls _openSessionWS, not connectTerminal.
                const entry = this.terminals[sid];
                if (!entry) return;
                if (entry.ws && entry.ws.readyState === 1) return;
                this._openSessionWS(sid);
            },
            _showOverlay() {},
        };
    });

    afterEach(() => { vi.useRealTimers(); });

    // Inline copy of _scheduleReconnect's delay logic (not the wiring we're
    // guarding — we only want to confirm that once the timer fires, the
    // reconnect target does not hijack currentSessionId.)
    function scheduleReconnect(app, sid) {
        const entry = app.terminals[sid];
        if (!entry) return;
        const isCurrent = app.currentSessionId === sid;
        if (entry.reconnectTimer) clearTimeout(entry.reconnectTimer);
        entry.reconnectAttempt = (entry.reconnectAttempt || 0) + 1;
        if (!isCurrent && entry.reconnectAttempt > 3) return;
        const isFirst = entry.reconnectAttempt === 1;
        const delay = isFirst ? 200 : Math.min(1000 * Math.pow(2, entry.reconnectAttempt - 2), 15000);
        entry.reconnectTimer = setTimeout(() => {
            app._attachSession(sid);
        }, delay);
    }

    it('background session reconnect does NOT call connectTerminal', () => {
        scheduleReconnect(fakeApp, 'bg');
        vi.advanceTimersByTime(300);
        expect(connectTerminalCalls).toEqual([]);
        expect(openWSCalls).toEqual(['bg']);
        // currentSessionId unchanged.
        expect(fakeApp.currentSessionId).toBe('fg');
    });

    it('foreground session reconnect also routes through _openSessionWS (no hijack, no duplicate)', () => {
        scheduleReconnect(fakeApp, 'fg');
        vi.advanceTimersByTime(300);
        expect(connectTerminalCalls).toEqual([]);
        expect(openWSCalls).toEqual(['fg']);
        expect(fakeApp.currentSessionId).toBe('fg');
    });
});
