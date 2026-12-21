import { describe, it, expect } from 'vitest';
import { readFileSync } from 'fs';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const terminalSrc = readFileSync(join(__dirname, '..', 'terminal.js'), 'utf-8');

function methodBody(name) {
    // `name` may be a full signature or just a prefix up to `(` — the
    // signature itself can wrap, so locate the next `{` from there.
    const start = terminalSrc.indexOf(`    ${name}`);
    if (start < 0) throw new Error('missing method ' + name);
    let depth = 0;
    let bodyStart = terminalSrc.indexOf('{', start);
    for (let i = bodyStart; i < terminalSrc.length; i++) {
        const ch = terminalSrc[i];
        if (ch === '{') depth++;
        else if (ch === '}') {
            depth--;
            if (depth === 0) return terminalSrc.slice(start, i + 1);
        }
    }
    throw new Error('unterminated method ' + name);
}

describe('terminal WebSocket stale guards', () => {
    it('does not open a second browser WS while the first one is still connecting', () => {
        const body = methodBody('_openSessionWS(sessionId)');
        expect(body).toMatch(/readyState\s*===\s*WebSocket\.CONNECTING/);
    });

    it('ignores stale browser WS callbacks after a newer socket owns the session entry', () => {
        const body = methodBody('_openSessionWS(sessionId)');
        expect(body).toMatch(/const\s+ws\s*=\s*entry\.ws/);
        expect(body).toMatch(/entry\.ws\s*!==\s*ws/);
    });

    it('guards reconnect-owned ws callbacks through the shared ownership helper', () => {
        const body = methodBody('_openSessionWS(sessionId)');
        expect(body).toMatch(/ws\.onopen\s*=\s*\(\)\s*=>[\s\S]*_shouldIgnoreReconnectOwnedEvent\(entry,\s*reconnectAttemptId\)/);
        expect(body).toMatch(/ws\.onerror\s*=\s*\(\)\s*=>[\s\S]*_shouldIgnoreReconnectOwnedEvent\(entry,\s*reconnectAttemptId\)/);
    });

});
