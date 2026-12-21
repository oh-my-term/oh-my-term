import { describe, it, expect } from 'vitest';
import { readFileSync } from 'fs';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const body = readFileSync(join(__dirname, '..', '..', 'body.html'), 'utf-8');
const sidebarSrc = readFileSync(join(__dirname, '..', 'sidebar.js'), 'utf-8');

describe('nav dropdown terminal refresh', () => {
    it('exposes a snapshot refresh action separate from Ctrl+L clear screen', () => {
        expect(body).toMatch(/data-act="nav-refresh-snapshot"/);
        expect(body).toMatch(/title="Refresh terminal snapshot"/);
        expect(body).toMatch(/>\s*Refresh\s*</);
    });

    it('sends a TYPE_REFRESH snapshot request for the current session', () => {
        const start = sidebarSrc.indexOf('refreshTerminalSnapshot(sessionId = this.currentSessionId, maxBytes = 256 * 1024)');
        expect(start).toBeGreaterThan(-1);
        const body = sidebarSrc.slice(start, sidebarSrc.indexOf('\n    }', start) + 6);

        expect(body).toMatch(/this\.currentSessionId/);
        expect(body).toMatch(/this\.terminals\[sessionId\]/);
        expect(body).toMatch(/this\._sendRefresh\s*\(\s*sessionId\s*,\s*maxBytes\s*,\s*entry\.ws\s*\)/);
        expect(body).not.toMatch(/_sendInput/);
    });

    // round-5 S01: _snapshotV2TryRequest is TRI-STATE — the boolean `!`
    // consumed 'legacy' as truthy and the nav refresh silently sent
    // NOTHING for identity-less sessions. This executes the real method
    // against a fake `this` for all three outcomes.
    it('refreshTerminalSnapshot falls back to the legacy refresh on a legacy/failed V2 outcome', () => {
        const start = sidebarSrc.indexOf('refreshTerminalSnapshot(sessionId = this.currentSessionId, maxBytes = 256 * 1024)');
        const method = sidebarSrc.slice(start, sidebarSrc.indexOf('\n    }', start) + 6);
        const fn = new Function(`return function ${method}`)();

        const run = (outcome, v2Confirmed = false) => {
            const calls = { v2: 0, legacy: 0 };
            const entry = {
                ws: { readyState: 1 }, // WebSocket.OPEN
                snapshotV2: { request: () => outcome, v2Confirmed },
            };
            const fake = {
                currentSessionId: 's1',
                terminals: { s1: entry },
                _snapshotV2TryRequest: (sid, e) => { calls.v2 += 1; return e.snapshotV2.request(); },
                _sendRefresh: () => { calls.legacy += 1; },
                _setSnapshotRecoveryStatus: () => {},
            };
            fn.call(fake);
            return calls;
        };
        expect(run('legacy')).toEqual({ v2: 1, legacy: 1 });
        expect(run(false)).toEqual({ v2: 1, legacy: 1 });
        expect(run(undefined)).toEqual({ v2: 1, legacy: 1 });
        expect(run('legacy', true)).toEqual({ v2: 1, legacy: 0 });
        expect(run('v2')).toEqual({ v2: 1, legacy: 0 });
        expect(run('v2-parked')).toEqual({ v2: 1, legacy: 0 });
    });
});
