// 2026-10-16 rework of the close/delete split (feature train 2026-10):
// right-click Close on a LIVE row IS delete semantics — end the session,
// remove the row, purge the device-side last-page cache. One step, the
// pre-split mental model. Rows that die on their own (exit / disconnect /
// crash / lost) keep their loadable last page and get Delete as the
// cleanup action. The menu never offers two end-of-life verbs for one row,
// and the web tier no longer drives the POST .../close endpoint (the
// server route stays for API use).

import { describe, it, expect } from 'vitest';
import { readSource } from './helpers/source.js';

const sessionsSrc = readSource('js/sessions.js');
const dialogSrc = readSource('js/dialog.js');

function extractMethod(src, signature) {
    const start = src.indexOf(signature);
    if (start < 0) return null;
    let i = start, depth = 0;
    for (; i < src.length; i++) {
        if (src[i] === '(') depth++;
        else if (src[i] === ')') {
            depth--;
            if (depth === 0) { i++; break; }
        }
    }
    const bodyStart = src.indexOf('{', i);
    let j = bodyStart, braceDepth = 0;
    for (; j < src.length; j++) {
        if (src[j] === '{') braceDepth++;
        else if (src[j] === '}') {
            braceDepth--;
            if (braceDepth === 0) break;
        }
    }
    return src.slice(bodyStart, j + 1);
}

describe('session context menu: one end-of-life action per row (2026-10-16)', () => {
    it('live rows render Close ONLY, dead rows render Delete ONLY (if/else, not both)', () => {
        const menuBody = extractMethod(sessionsSrc, 'showContextMenu(sessionId, x, y, anchorEl) {');
        expect(menuBody).toBeTruthy();
        // The live branch appends ctx-close-session and its else renders
        // ctx-delete-session — an if/else means a row can never see both.
        // (Windowed [\s\S] hops: the branch bodies are template literals
        // whose ${…} braces would break a [^}]* chain.)
        expect(menuBody).toMatch(
            /if\s*\(session && !\['exited', 'lost', 'error'\]\.includes\(session\.status\)\)\s*\{[\s\S]{0,300}ctx-close-session[\s\S]{0,300}\}\s*else\s*\{[\s\S]{0,300}ctx-delete-session/,
        );
        // No unconditional second verb stacked after the pair.
        const closeCount = (menuBody.match(/ctx-close-session/g) || []).length;
        const deleteCount = (menuBody.match(/ctx-delete-session/g) || []).length;
        expect(closeCount).toBe(1);
        expect(deleteCount).toBe(1);
    });

    it('Close carries delete semantics: closeSessionConfirm routes to deleteSession', () => {
        const body = extractMethod(sessionsSrc, 'closeSessionConfirm() {');
        expect(body).toBeTruthy();
        expect(body).toContain('this.deleteSession(sessionId)');
        expect(body).not.toMatch(/this\.closeSession\(/);
    });

    it('the web tier no longer drives the POST close endpoint (server route stays for API use)', () => {
        expect(sessionsSrc).not.toMatch(/'POST',\s*'\/api\/v1\/terminal\/sessions\/'[^;]*\/close/);
        expect(dialogSrc).not.toMatch(/'POST',\s*'\/api\/v1\/terminal\/sessions\/'[^;]*\/close/);
        // The dead-code wrapper went with it.
        expect(dialogSrc).not.toMatch(/async closeSession\(sessionId\)/);
    });
});
