// Files name-filter behaviors (user feedback 2026-10-18):
// 1. The filter query is PER SESSION — session A's query must not narrow
//    session B's listing. Every Files root is a template clone whose
//    #fileFilterInput keeps its own value across unmount/remount, so the
//    app-level mirror (_filesFilterText, what _renderFileList reads) must
//    be seeded FROM the freshly mounted input — not the reverse (the old
//    direction wrote the app-level stash into the input and leaked A into
//    B).
// 2. Narrow screens: an empty filter input hides behind the magnifier
//    toggle, but a NON-EMPTY query stays visible without it (the list is
//    narrowed by it — it must stay readable and dismissible). Pure CSS:
//    :placeholder-shown marks the empty state.

import { describe, it, expect } from 'vitest';
import { readSource } from './helpers/source.js';

const filesSrc = readSource('js/files.js');
const stylesSrc = readSource('styles.css');

function extractMethod(src, signature) {
    const start = src.indexOf(signature);
    if (start < 0) return null;
    const bodyStart = src.indexOf('{', src.indexOf(')', start));
    let depth = 0;
    for (let i = bodyStart; i < src.length; i++) {
        if (src[i] === '{') depth++;
        else if (src[i] === '}') {
            depth--;
            if (depth === 0) return src.slice(bodyStart, i + 1);
        }
    }
    return null;
}

describe('files name-filter (per-session + mobile visibility)', () => {
    it('the app-level filter mirror is seeded FROM the mounted session input, never written into it', () => {
        const body = extractMethod(filesSrc, '_applyFilesInstance(files) {');
        expect(body).toBeTruthy();
        expect(body).toContain('this._filesFilterText = filterInput ? filterInput.value : \'\'');
        // The leaking direction (app-level stash → input) must be gone:
        // it carried session A's query into session B's freshly mounted root.
        expect(body).not.toMatch(/filterInput\.value = String\(this\._filesFilterText/);
    });

    it('the per-root input binding keeps mirror and DOM in sync as the user types', () => {
        const body = extractMethod(filesSrc, '_initFilesFilterOnce(root) {');
        expect(body).toBeTruthy();
        expect(body).toContain('this._fileState()._filesFilterText = input.value');
    });

    it('mobile: an empty filter hides, a non-empty one stays visible without the toggle', () => {
        // Several 640px media blocks exist; anchor on the filter one via
        // .files-filter-toggle, then walk back to its @media opener and
        // extract the FULL balanced block (toggle-open and placeholder-shown
        // rules both in scope).
        const toggleAt = stylesSrc.indexOf('.files-filter-toggle { display: flex');
        expect(toggleAt).toBeGreaterThan(-1);
        const mediaAt = stylesSrc.lastIndexOf('@media', toggleAt);
        expect(mediaAt).toBeGreaterThan(-1);
        const blockStart = stylesSrc.indexOf('{', mediaAt);
        let depth = 0;
        let blockEnd = -1;
        for (let i = blockStart; i < stylesSrc.length; i++) {
            if (stylesSrc[i] === '{') depth++;
            else if (stylesSrc[i] === '}') {
                depth--;
                if (depth === 0) { blockEnd = i + 1; break; }
            }
        }
        const block = stylesSrc.slice(blockStart, blockEnd);
        expect(block).toContain('.files-filter-input { display: none; }');
        expect(block).toMatch(/\.files-filter-input:not\(:placeholder-shown\)/);
        // The always-visible rule shares the expanded layout (own row).
        expect(block).toContain('flex: 1 1 100%');
    });
});
