import { describe, it, expect, vi } from 'vitest';
import { readFileSync } from 'fs';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const sidebarSrc = readFileSync(join(__dirname, '..', 'sidebar.js'), 'utf-8');

function extractMethod(src, signature) {
    const start = src.indexOf(signature);
    if (start < 0) return null;
    let i = src.indexOf('{', start);
    let depth = 0;
    for (; i < src.length; i += 1) {
        const ch = src[i];
        if (ch === '{') depth += 1;
        else if (ch === '}') {
            depth -= 1;
            if (depth === 0) return src.slice(start, i + 1);
        }
    }
    return null;
}

function compileMethod(signature) {
    const method = extractMethod(sidebarSrc, `    ${signature}`);
    if (!method) throw new Error(`cannot extract ${signature}`);
    const args = signature.slice(signature.indexOf('(') + 1, signature.lastIndexOf(')'));
    const bodyStart = method.indexOf('{', signature.length);
    const body = method.slice(bodyStart + 1, -1);
    return new Function(args, body);
}

describe('manual refit snapshot refresh', () => {
    const refitTerminal = compileMethod('refitTerminal(sessionId = this.currentSessionId)');
    const refreshTerminalSnapshot = compileMethod('refreshTerminalSnapshot(sessionId = this.currentSessionId, maxBytes = 256 * 1024)');

    it('keeps normal fit lightweight when no reconnect recovery replay is pending', () => {
        const app = {
            currentSessionId: 'sid',
            terminals: {
                sid: {
                    ws: { readyState: 1 },
                    fitReplayRefreshPending: false,
                },
            },
            _requestTerminalFit: vi.fn(),
            _sendRefresh: vi.fn(),
        };

        refitTerminal.call(app);

        expect(app._requestTerminalFit).toHaveBeenCalledWith('sid', 'manual-refit', { forceResize: true });
        expect(app._sendRefresh).not.toHaveBeenCalled();
        expect(app.terminals.sid.fitReplayRefreshPending).toBe(false);
    });

    it('piggybacks one snapshot refresh onto fit for the targeted inactive session', () => {
        const app = {
            currentSessionId: 'active',
            terminals: {
                sid: {
                    ws: { readyState: 1 },
                    fitReplayRefreshPending: true,
                },
            },
            _requestTerminalFit: vi.fn(),
            _sendRefresh: vi.fn(),
        };

        refitTerminal.call(app, 'sid');

        expect(app._requestTerminalFit).toHaveBeenCalledWith('sid', 'manual-refit', { forceResize: true });
        expect(app._sendRefresh).toHaveBeenCalledWith('sid', 256 * 1024, app.terminals.sid.ws);
        expect(app.terminals.sid.fitReplayRefreshPending).toBe(false);
    });

    it('consumes the reconnect recovery refresh marker after the first fit-triggered refresh', () => {
        const app = {
            currentSessionId: 'sid',
            terminals: {
                sid: {
                    ws: { readyState: 1 },
                    fitReplayRefreshPending: true,
                },
            },
            _requestTerminalFit: vi.fn(),
            _sendRefresh: vi.fn(),
        };

        refitTerminal.call(app);
        refitTerminal.call(app);

        expect(app._requestTerminalFit).toHaveBeenCalledTimes(2);
        expect(app._sendRefresh).toHaveBeenCalledTimes(1);
        expect(app.terminals.sid.fitReplayRefreshPending).toBe(false);
    });

    it('manual snapshot refresh also clears the pending reconnect recovery marker', () => {
        const previousWebSocket = globalThis.WebSocket;
        globalThis.WebSocket = { OPEN: 1 };
        try {
            const app = {
                currentSessionId: 'sid',
                terminals: {
                    sid: {
                        ws: { readyState: 1 },
                        fitReplayRefreshPending: true,
                    },
                },
                _sendRefresh: vi.fn(),
            };

            refreshTerminalSnapshot.call(app);

            expect(app._sendRefresh).toHaveBeenCalledWith('sid', 256 * 1024, app.terminals.sid.ws);
            expect(app.terminals.sid.fitReplayRefreshPending).toBe(false);
        } finally {
            globalThis.WebSocket = previousWebSocket;
        }
    });
});
