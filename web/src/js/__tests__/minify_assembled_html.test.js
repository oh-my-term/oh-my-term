// Pins the esbuild behaviors scripts/minify-assembled-html.js relies on, and
// runs the script over the assembled pages to guard the invariants that keep
// the CSP chain intact. Runs after `make assemble` (npm pretest hook, R1).
//
// Why these pins matter:
// - template-literal contents must stay byte-identical: the CSP script hash
//   for the agent sandbox FRAME_BOOTSTRAP is taken over the raw source text,
//   while the browser executes the EVALUATED string. If minification changed
//   the literal (e.g. converted it to a plain string), both sides of
//   csp_script_hash.test.js would still agree — only a real browser would
//   show the violation. This test is the only guard for that gap.
// - identifiers must survive (no minifyIdentifiers): user-visible stack
//   traces from the debug console / remote-debug keep function names.
// - `</script` must stay escaped inside JS strings, or the inline block
//   would terminate early.
import { describe, expect, it } from 'vitest';
import { execFileSync } from 'child_process';
import { createRequire } from 'module';
import { createHash } from 'crypto';
import { readFileSync } from 'fs';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const repoRoot = join(__dirname, '..', '..', '..', '..');

const requireFromWeb = createRequire(join(repoRoot, 'web', 'package.json'));
const esbuild = requireFromWeb('esbuild');

const MINIFY_JS = {
    minifyWhitespace: true,
    minifySyntax: true,
    charset: 'utf8',
    legalComments: 'inline',
};

const SCRIPT_RE = /<script(?![^>]*\bsrc=)[^>]*>([\s\S]*?)<\/script>/g;
// Must mirror gen-csp-script-hashes.py's AGENT_FRAME_RE — minification may
// merge the const into a declaration chain, so only the assignment anchors.
const FRAME_RE = /FRAME_BOOTSTRAP\s*=\s*`([^`]+)`/g;

function frameBootstrap(html) {
    return [...html.matchAll(FRAME_RE)].map((m) => m[1]);
}

describe('minify-assembled-html esbuild pins', () => {
    it('preserves template-literal contents byte-for-byte', () => {
        const template = 'const FRAME_BOOTSTRAP = `line1\n  line2 <b>x</b>`;';
        expect(esbuild.transformSync(template, MINIFY_JS).code).toContain(
            'FRAME_BOOTSTRAP=`line1\n  line2 <b>x</b>`',
        );
    });

    it('keeps identifiers (whitespace+syntax only)', () => {
        const code = '(function(){ function createOmtI18n(){ return 1; } window.__omtI18n = { createOmtI18n }; })();';
        const out = esbuild.transformSync(code, MINIFY_JS).code;
        expect(out).toContain('function createOmtI18n');
        expect(out).toContain('{createOmtI18n}');
    });

    it('re-escapes </script inside JS strings so inline blocks stay parseable', () => {
        const out = esbuild.transformSync('const s = "</script>";', MINIFY_JS).code;
        expect(out).not.toContain('</script');
        expect(out).toContain('<\\/script>');
    });

    it('preserves string literal values while normalizing quotes', () => {
        const out = esbuild.transformSync("window.__OMT_WEB_ASSETS_VERSION__ = '3.70.23';", MINIFY_JS).code;
        expect(out).toContain('window.__OMT_WEB_ASSETS_VERSION__="3.70.23"');
    });
});

describe('assembled pages (post-minify invariants)', () => {
    const terminalHtml = readFileSync(join(repoRoot, 'web', 'static', 'terminal.html'), 'utf-8');

    it('no inline script block leaks a raw </script sequence', () => {
        for (const m of terminalHtml.matchAll(SCRIPT_RE)) {
            expect(m[1]).not.toMatch(/<\/script/i);
        }
    });

    it('keeps the agent sandbox FRAME_BOOTSTRAP literal intact for the CSP hash', () => {
        // The extracted raw text is what gen-csp-script-hashes.py hashes; the
        // evaluated string is what the sandbox iframe executes. Minification
        // must not move one away from the other.
        const source = readFileSync(join(repoRoot, 'web', 'src', 'js', 'agent', 'sandbox.js'), 'utf-8');
        const expected = frameBootstrap(source);
        const actual = frameBootstrap(terminalHtml);
        expect(actual).toEqual(expected);
    });

    it('FRAME_BOOTSTRAP is raw==cooked and its hash is actually shipped', () => {
        // The CSP hash is taken over the RAW source text between the
        // backticks, but the iframe executes the EVALUATED (cooked) string.
        // They are equal only while the literal holds no escape sequences,
        // no ${} interpolation, and the file has no CR (cooked normalizes
        // \r\n to \n) — if any of those appear, every hash stays green while
        // the sandbox iframe silently gets blocked by its own CSP.
        const source = readFileSync(join(repoRoot, 'web', 'src', 'js', 'agent', 'sandbox.js'), 'utf-8');
        const literal = frameBootstrap(source)[0];
        expect(literal).toBeDefined();
        expect(literal).not.toMatch(/\\|\$\{/);
        expect(source).not.toContain('\r');
        // "Extraction works" is not enough: the hash derived from the
        // extracted literal must be the one actually shipped on both CSP
        // surfaces (omtn meta + nginx $csp_ui fragment).
        const hash = "'sha256-" + createHash('sha256').update(literal).digest('base64') + "'";
        expect(terminalHtml).toContain(hash);
        expect(readFileSync(join(repoRoot, 'deploy', 'nginx', 'csp-script-hashes.conf'), 'utf-8'))
            .toContain(hash);
    });

    it('keeps the window.__omt* bridge globals and version marker intact', () => {
        // End-to-end guard for the no-minifyIdentifiers contract: property
        // names survive, so cross-block window bridges keep working.
        expect(terminalHtml).toMatch(/window\.__OMT_WEB_ASSETS_VERSION__\s*=\s*['"][0-9.]+['"]/);
        for (const g of [
            '__omtAgentSandbox',
            '__omtShellBridge',
            '__omtI18n',
            '__omtTerminalRuntime',
            '__omtSoftKeyboard',
        ]) {
            expect(terminalHtml).toContain(`window.${g}`);
        }
    });
});
