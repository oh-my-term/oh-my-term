// Regression for: tapping the *current* session in the drawer layout should
// also close the sidebar. Before this fix, the `isNewSession` guard at
// terminal.js:265 meant tapping the already-active session was a no-op.
//
// omtn#1 bug 2 update: the auto-close predicate is the narrow-viewport
// layout check (isNarrowViewport), NOT isMobile — wide touch shells
// (iPad / Android tablets / foldables) keep their side-by-side sidebar.

import { describe, it, expect } from 'vitest';
import { readSource } from './helpers/source.js';

const termSrc = readSource('js/terminal.js');

describe('Narrow-drawer sidebar closes on any session tap (structural)', () => {
    it('connectTerminal closes the drawer sidebar unconditionally', () => {
        // Extract the connectTerminal method body
        const start = termSrc.indexOf('connectTerminal(sessionId, options) {');
        expect(start).toBeGreaterThan(-1);
        let depth = 0, i = termSrc.indexOf('{', start), end = -1;
        for (; i < termSrc.length; i++) {
            const ch = termSrc[i];
            if (ch === '{') depth++;
            else if (ch === '}') { depth--; if (depth === 0) { end = i; break; } }
        }
        const body = termSrc.slice(start, end + 1);
        // The close block must be layout-scoped (narrow viewport), NOT gated
        // on the touch-shell flag isMobile, and not guarded by isNewSession:
        // every session tap in the drawer closes it.
        // Exact-text match: a `[^)]*`-style regex would truncate at the
        // inner parens of isNarrowViewport() (codex review P2).
        expect(body).toContain(
            'if (this.isNarrowViewport() && !this.sidebarCollapsed) {');
        expect(body).not.toMatch(/isNewSession[^]{0,80}toggleSidebar/);
        expect(body).not.toMatch(/this\.isMobile\s*&&[^]{0,80}toggleSidebar/);
    });

    it('drawer sidebar-close happens before the already-connected early-return', () => {
        // Locate connectTerminal
        const start = termSrc.indexOf('connectTerminal(sessionId, options) {');
        expect(start).toBeGreaterThan(-1);
        // Find positions of toggleSidebar and the early-return check
        const toggleIdx = termSrc.indexOf('this.toggleSidebar()', start);
        const earlyReturnIdx = termSrc.indexOf('readyState === WebSocket.OPEN', start);
        expect(toggleIdx).toBeGreaterThan(-1);
        expect(earlyReturnIdx).toBeGreaterThan(-1);
        // toggleSidebar must appear BEFORE the early-return check so the
        // already-connected path also closes the sidebar.
        expect(toggleIdx).toBeLessThan(earlyReturnIdx);
    });
});
