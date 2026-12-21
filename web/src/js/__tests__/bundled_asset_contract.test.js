import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';

describe('bundled terminal asset contract', () => {
  it('does not load executable or stylesheet dependencies from the network', () => {
    const head = readFileSync('src/head.html', 'utf8');
    expect(head).not.toMatch(/<(?:script|link)\b[^>]+https?:\/\//i);
  });

  it('assembles every third-party runtime dependency from pinned local packages', () => {
    const makefile = readFileSync('../Makefile', 'utf8');
    for (const dependency of [
      'node_modules/@xterm/xterm/css/xterm.css',
      'node_modules/@xterm/addon-fit/lib/addon-fit.js',
      'node_modules/@xterm/addon-web-links/lib/addon-web-links.js',
      'node_modules/@xterm/addon-canvas/lib/addon-canvas.js',
      'node_modules/marked/lib/marked.umd.js',
      'node_modules/dompurify/dist/purify.min.js',
    ]) {
      expect(makefile).toContain(dependency);
    }
    // N12 (gitea#8): the xterm JS enters the assembly through the patch
    // script — which itself reads the LOCKED local package (fail-closed on
    // a sha256 mismatch), so the "pinned local package" contract holds
    // through one extra hop.
    expect(makefile).toContain('web/scripts/patch_xterm_n12.py');
    const patch = readFileSync('scripts/patch_xterm_n12.py', 'utf8');
    expect(patch).toContain('"node_modules" / "@xterm" / "xterm" / "lib" / "xterm.js"');
    expect(patch).toMatch(/BASELINE_SHA256\s*=\s*"([0-9a-f]{64})"/);
  });
});
