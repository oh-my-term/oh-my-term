// Regression test for the "mobile blank terminal after switching apps" bug.
//
// Background (commit abd4a9c switched mobile to xterm.js CanvasAddon):
// On mobile browsers, the OS may drop a canvas's backing surface while
// the tab is in the background. The CanvasAddon only repaints damaged
// regions, so coming back to the foreground leaves the canvas blank
// until a full refresh is forced. Ctrl+L only emits a clear-screen +
// prompt (1-2 dirty rows), which is why it doesn't recover.
//
// First fix (74b25a4) added `term.refresh(0, rows-1)` on visibilitychange
// + pageshow. That turned out insufficient on real Android Chrome: the
// OS drops both the visible canvas backing AND the CanvasAddon's offscreen
// texture atlas, so the redraw blits cached glyphs from a zeroed atlas
// → still blank. Stronger fix: dispose + reload the CanvasAddon on
// visibility return so a fresh canvas + fresh atlas are created.

import { describe, it, expect } from 'vitest';
import { readSource } from './helpers/source.js';

const termSrc = readSource('js/terminal.js');
const runtimeSrc = readSource('js/terminal_runtime.js');

describe('visibility-driven canvas repaint', () => {
    it('keeps a visibilitychange listener', () => {
        expect(termSrc).toMatch(/addEventListener\(\s*['"]visibilitychange['"]/);
    });

    it('registers a pageshow listener (iOS Safari bfcache)', () => {
        expect(termSrc).toMatch(/addEventListener\(\s*['"]pageshow['"]/);
    });

    it('forces a full xterm refresh of all rows on the active terminal', () => {
        // Canonical "redraw everything" pattern: term.refresh(0, term.rows - 1).
        // Match anywhere in the file — the helper that does this must exist.
        expect(termSrc).toMatch(/\.refresh\s*\(\s*0\s*,\s*[\w.]+\.rows\s*-\s*1\s*\)/);
    });

    it('only repaints when the page is actually visible', () => {
        // visibilitychange fires when going hidden too — guard with !document.hidden
        // (or visibilityState === 'visible') so we don't pointlessly repaint.
        expect(termSrc).toMatch(/addEventListener\(\s*['"]visibilitychange['"]/);
        expect(termSrc).toMatch(/!document\.hidden|visibilityState[\s\S]*?['"]visible['"]/);
    });

    it('only repaints on bfcache restore for pageshow', () => {
        // pageshow fires on every navigation; the bfcache restore case is
        // what we care about (event.persisted === true).
        const pageshowBlock = termSrc.match(
            /addEventListener\(\s*['"]pageshow['"][\s\S]{0,400}?\}\s*\)/
        );
        expect(pageshowBlock).not.toBeNull();
        expect(pageshowBlock[0]).toMatch(/\.persisted\b/);
    });

    it('disposes and reloads the CanvasAddon on visibility return', () => {
        // term.refresh alone isn't enough — Android Chrome also zeroes the
        // CanvasAddon's offscreen atlas. Repaint helper must dispose + new
        // up the addon so a fresh canvas + atlas pair gets allocated.
        expect(termSrc).toMatch(/canvasAddon\.dispose\s*\(\s*\)/);
        expect(termSrc).toMatch(/new\s+window\.CanvasAddon\.CanvasAddon\s*\(\s*\)/);
    });

    it('persists the CanvasAddon reference on the per-session entry', () => {
        // Required so we can dispose+reload it later. Must be set on the
        // entry alongside fitAddon.
        expect(runtimeSrc).toMatch(/canvasAddon\s*[,}]/);
        expect(termSrc).toMatch(/entry\.canvasAddon\b/);
    });
});
