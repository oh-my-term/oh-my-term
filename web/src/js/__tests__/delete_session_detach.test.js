// Regression tests for: closing a session that is the current one must NOT
// tear down WebSocket connections of *other* sessions.
//
// Root cause was: deleteSession() called this.disconnectTerminal() when the
// closed session was the currentSessionId. disconnectTerminal → _disconnectWS
// iterates every terminal and calls _detachSession on each, dropping every
// session's WS. After the subsequent fetchSessions/renderSessionList, every
// badge lost its `status-attached` class.
//
// Fix: deleteSession's current-session branch resets only view state
// (currentSessionId/term/fitAddon/pending messages/overlay visibility) and
// then lets _destroyTerminal(sessionId) detach that one session's WS.

import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { readSource } from './helpers/source.js';

const dialogSrc = readSource('js/dialog.js');

function extractMethod(src, signature) {
    const start = src.indexOf(signature);
    if (start < 0) return null;
    // Skip the parameter list first: a default value (`options = {}`)
    // contains braces the body scan would otherwise take for the body.
    let i = src.indexOf('(', start);
    let parens = 0;
    for (; i < src.length; i++) {
        if (src[i] === '(') parens++;
        else if (src[i] === ')') {
            parens--;
            if (parens === 0) { i++; break; }
        }
    }
    i = src.indexOf('{', i);
    let depth = 0;
    for (; i < src.length; i++) {
        const ch = src[i];
        if (ch === '{') depth++;
        else if (ch === '}') {
            depth--;
            if (depth === 0) return src.slice(start, i + 1);
        }
    }
    return null;
}

describe('deleteSession — structural', () => {
    it('does not call disconnectTerminal() (would tear down other sessions WSes)', () => {
        const body = extractMethod(dialogSrc, 'async deleteSession(sessionId, options = {})');
        expect(body).not.toBeNull();
        expect(body).not.toMatch(/this\.disconnectTerminal\s*\(/);
    });

    it('still resets view state when closing the current session', () => {
        const body = extractMethod(dialogSrc, 'async deleteSession(sessionId, options = {})');
        expect(body).not.toBeNull();
        expect(body).toMatch(/this\.currentSessionId\s*=\s*null/);
        expect(body).toMatch(/this\.term\s*=\s*null/);
        expect(body).toMatch(/this\.fitAddon\s*=\s*null/);
        expect(body).toMatch(/terminalPlaceholder/);
    });

    it('still destroys the closed session terminal (detaches its WS)', () => {
        const body = extractMethod(dialogSrc, 'async deleteSession(sessionId, options = {})');
        expect(body).not.toBeNull();
        expect(body).toMatch(/this\._destroyTerminal\s*\(\s*sessionId\s*\)/);
    });

    // Codex P3 (2026-11-24): a retry/second DELETE lands on the now-
    // `pending_close` row and hard-deletes it. deleteSession must be able to
    // run the local teardown alone for callers that already sent the request.
    it('can skip the server DELETE when the caller already sent it', () => {
        const body = extractMethod(dialogSrc, 'async deleteSession(sessionId, options = {})');
        expect(body).not.toBeNull();
        expect(body).toMatch(/options\.server\s*!==\s*false/);
    });
});

describe('agent session_close — single DELETE', () => {
    it('runs only the local teardown after its own REST DELETE', () => {
        const toolsSrc = readSource('js/agent/tools.js');
        const start = toolsSrc.indexOf("name: 'session_close'");
        expect(start).toBeGreaterThanOrEqual(0);
        const block = toolsSrc.slice(start, start + 2000);
        expect(block).toMatch(/app\.api\('DELETE'/);
        expect(block).toMatch(/deleteSession\(sid,\s*\{\s*server:\s*false\s*\}\)/);
    });
});

describe('deleteSession — behavioural', () => {
    // Mirror the fixed deleteSession() control flow with a fake app holding
    // two sessions (`fg` = current, `bg` = background with an open WS).
    // Verify that closing `fg` only detaches `fg`'s WS — `bg` stays attached.

    let app;
    let api;
    let domStubs;

    beforeEach(() => {
        api = vi.fn().mockResolvedValue(undefined);
        domStubs = {
            terminal: { style: { display: 'flex' } },
            terminalPlaceholder: { style: { display: 'none' } },
            disconnectedOverlay: { style: { display: 'none' } },
            offlineInput: { style: { display: 'none' } },
            connDot: { className: '', title: '' },
            viewTabFiles: { disabled: false, title: '' },
            oiTextarea: { disabled: false, focus: () => {} },
        };
        globalThis.document = {
            getElementById(id) { return domStubs[id] || { style: {} }; },
        };

        const makeWS = () => {
            const ws = { readyState: 1, onclose: () => {}, closed: false };
            ws.close = () => { ws.readyState = 3; ws.closed = true; };
            return ws;
        };

        app = {
            currentSessionId: 'fg',
            term: { dispose: () => {} },
            fitAddon: {},
            sessions: [{ id: 'fg' }, { id: 'bg' }],
            terminals: {
                fg: { ws: makeWS(), disposables: [], resizeObserver: null, term: { dispose: () => {} }, el: { remove: () => {} } },
                bg: { ws: makeWS(), disposables: [], resizeObserver: null, term: { dispose: () => {} }, el: { remove: () => {} } },
            },
            isMobile: false,
            sidebarCollapsed: false,
            connected: true,
            api,
            _emitCdpEvent: vi.fn(),
            setSessionLabel: vi.fn(),
            fetchSessions: vi.fn().mockResolvedValue(undefined),
            renderSessionList: vi.fn(),
            _e2eCleanup: vi.fn(),
            setConnected(val) {
                this.connected = val;
                domStubs.connDot.className = 'conn-dot ' + (val ? 'connected' : 'disconnected');
            },
            _detachSession(sid) {
                const entry = this.terminals[sid];
                if (!entry) return;
                if (entry.ws) { entry.ws.onclose = null; entry.ws.close(); entry.ws = null; }
                entry.wsConfirmed = false;
                if (this.currentSessionId === sid) this.setConnected(false);
                this.renderSessionList();
            },
            _destroyTerminal(sid) {
                const entry = this.terminals[sid];
                if (!entry) return;
                this._detachSession(sid);
                delete this.terminals[sid];
            },
            // The fixed deleteSession — mirrored for test isolation.
            async deleteSession(sessionId) {
                await this.api('DELETE', '/api/v1/terminal/sessions/' + sessionId);
                this._emitCdpEvent('session_deleted', { id: sessionId });
                if (this.currentSessionId === sessionId) {
                    this.currentSessionId = null;
                    this.term = null;
                    this.fitAddon = null;
                    this.setConnected(false);
                    document.getElementById('offlineInput').style.display = 'none';
                    document.getElementById('terminal').style.display = 'none';
                    document.getElementById('terminalPlaceholder').style.display = 'flex';
                    document.getElementById('disconnectedOverlay').style.display = 'none';
                    this.setSessionLabel('');
                }
                this._destroyTerminal(sessionId);
                await this.fetchSessions();
            },
        };
    });

    afterEach(() => { delete globalThis.document; });

    it('closing the current session does NOT close the background session WS', async () => {
        const bgWs = app.terminals.bg.ws;
        expect(bgWs.closed).toBe(false);

        await app.deleteSession('fg');

        // `bg` WebSocket is intact and its terminal entry still present.
        expect(bgWs.closed).toBe(false);
        expect(app.terminals.bg).toBeDefined();
        expect(app.terminals.bg.ws).toBe(bgWs);
        // `fg` is gone and view state is reset.
        expect(app.terminals.fg).toBeUndefined();
        expect(app.currentSessionId).toBeNull();
        expect(app.term).toBeNull();
    });

    it('closing a non-current session leaves current-session WS intact', async () => {
        const fgWs = app.terminals.fg.ws;
        await app.deleteSession('bg');
        expect(fgWs.closed).toBe(false);
        expect(app.currentSessionId).toBe('fg');
        expect(app.terminals.fg).toBeDefined();
        expect(app.terminals.bg).toBeUndefined();
    });
});
