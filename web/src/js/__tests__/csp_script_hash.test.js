// CSP script-hash chain integrity: the hashes nginx ships in $csp_ui must
// match the <script> blocks the assembled pages actually contain, and the
// rendered conf must stay under nginx's per-line limit.
//
// Runs after `make assemble` (guaranteed by the npm pretest hook and by
// scripts/run-r1-tests.sh). The JS-side hashing below deliberately
// re-implements the extraction independently of the Python generator — a
// bug on either side shows up as a set mismatch.
import { describe, expect, it } from 'vitest';
import { execFileSync } from 'child_process';
import { createHash } from 'crypto';
import { existsSync, readFileSync } from 'fs';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const repoRoot = join(__dirname, '..', '..', '..', '..');

function read(rel) {
    return readFileSync(join(repoRoot, rel), 'utf-8');
}

const UI_PAGES = [
    'web/static/index.html',
    'web/static/oauth-callback.html',
    'web/static/terminal.html',
    'web/static/admin.html',
    'web/static/trusted-devices.html',
];

// Chromium hashes the RAW block bytes — leading/trailing whitespace INCLUDED
// (verified against a real browser on the test deployment; the stripped
// variant matched nothing and blocked every inline script). External src=
// scripts are covered by 'self'.
const SCRIPT_BLOCK_RE = /<script(?![^>]*\bsrc=)[^>]*>([\s\S]*?)<\/script>/g;

function expectedHashes() {
    const hashes = new Set();
    for (const page of UI_PAGES) {
        const html = read(page);
        // Minify-tolerant (make assemble compresses ` = ` to `=` and may merge
        // the const into a declaration chain), mirroring
        // gen-csp-script-hashes.py's AGENT_FRAME_RE.
        const scripts = [...html.matchAll(SCRIPT_BLOCK_RE), ...html.matchAll(/FRAME_BOOTSTRAP\s*=\s*`([^`]+)`/g)];
        for (const m of scripts) {
            hashes.add("'sha256-" + createHash('sha256').update(m[1]).digest('base64') + "'");
        }
    }
    return hashes;
}

function artifactHashes(conf) {
    return new Set(conf.match(/'sha256-[A-Za-z0-9+/=]{44}'/g) || []);
}

describe('CSP script-hash fragment (deploy/nginx/csp-script-hashes.conf)', () => {
    it('exists and carries the full page set', () => {
        const missing = UI_PAGES.filter((p) => !existsSync(join(repoRoot, p)));
        expect(missing, `run make assemble first; missing ${missing}`).toEqual([]);
        const conf = read('deploy/nginx/csp-script-hashes.conf');
        expect(artifactHashes(conf).size).toBeGreaterThan(20);
    });

    it('matches the actual inline script blocks of the assembled pages', () => {
        expect(artifactHashes(read('deploy/nginx/csp-script-hashes.conf')))
            .toEqual(expectedHashes());
    });

    it('keeps every set line far under nginx\'s 4k config-line limit', () => {
        const lines = read('deploy/nginx/csp-script-hashes.conf').split('\n');
        for (const line of lines) {
            expect(line.length).toBeLessThan(4000);
        }
    });
});

describe('rendered origin A conf (gen-csp-script-hashes --substitute)', () => {
    const templates = [
        'deploy/nginx/prod.dropin.conf.template',
        'deploy/nginx/test.conf.template',
    ];
    const haveOriginATemplates = templates.every((rel) => existsSync(join(repoRoot, rel)));

    for (const template of templates) {
        it.skipIf(!haveOriginATemplates)(`${template}: markers expand, script-src is hashed, lines stay short`, () => {
            const rendered = execFileSync(
                'python3',
                [join(repoRoot, 'scripts/gen-csp-script-hashes.py'), '--substitute', join(repoRoot, template)],
                { encoding: 'utf-8' },
            );
            // Comment docs may keep the literal placeholder spelling;
            // a live directive line must never.
            for (const line of rendered.split('\n')) {
                if (line.trim().startsWith('#')) continue;
                expect(line, line).not.toContain('@@CSP_SCRIPT_HASH_SETS@@');
                expect(line, line).not.toContain('@@CSP_SCRIPT_HASH_VARS@@');
            }
            // Hashed script-src: no 'unsafe-inline', at least one $csp_hN ref.
            const scriptSrc = rendered.match(/script-src 'self'[^;"\n]*/)[0];
            expect(scriptSrc).not.toContain("'unsafe-inline'");
            expect(scriptSrc).toMatch(/\$csp_h1\b/);
            // The substituted hash list is exactly the page set.
            expect(artifactHashes(rendered)).toEqual(expectedHashes());
            for (const line of rendered.split('\n')) {
                expect(line.length).toBeLessThan(4000);
            }
        });
    }
});

// issue #16 W4-06: deployments that serve the response header and shells that
// load the page meta must enforce the same form, object and Trusted Types rules.
describe('$csp_ui and page meta agree on restricted directives', () => {
    const MAIN = [
        'deploy/nginx/prod.dropin.conf.template',
        'deploy/nginx/test.conf.template',
    ];
    // These three exist only in the integrated view (the release repo root):
    // a lane run copies the four above and nothing else. When they are absent
    // their cases are reported as SKIPPED — never as a silent pass.
    const EXTRA = [
        'deploy/nginx/prod-dedicated.conf.template',
        'deploy/nginx/prod-multi-node.dropin.conf.template',
        'deploy/nginx/test-multi-node.conf.template',
    ];
    const haveExtra = EXTRA.every((rel) => existsSync(join(repoRoot, rel)));

    // `set $csp_ui "…";` and `default "…";` inside `map … $csp_ui { … }`;
    // comment lines never count.
    function definitions(template) {
        return template.split('\n').filter((line) => !line.trim().startsWith('#')
            && /(?:\$csp_ui\s+"|default "default-src )/.test(line));
    }

    function directives(policy, name) {
        return policy.split(';').map((part) => part.trim().split(/\s+/))
            .filter(([directive]) => directive === name)
            .map(([, ...values]) => values.sort());
    }

    function everyDefinitionCarriesThem(rel) {
        const lines = definitions(read(rel));
        expect(lines.length, `${rel} must define $csp_ui`).toBeGreaterThan(0);
        const meta = read('web/static/index.html')
            .match(/<meta http-equiv="Content-Security-Policy" content="(omt-csp-v1;[^"]*)"/)[1];
        const policyNames = directives(meta, 'trusted-types');
        expect(policyNames).toHaveLength(1);
        expect(policyNames[0].length).toBeGreaterThan(0);
        for (const line of lines) {
            const [, policy] = line.match(/^\s*(?:set \$csp_ui |default )"(default-src [^"]+)";$/);
            expect(directives(policy, 'base-uri')).toEqual([["'self'"]]);
            expect(directives(policy, 'form-action')).toEqual([["'none'"]]);
            expect(directives(policy, 'object-src')).toEqual([["'none'"]]);
            expect(directives(policy, 'require-trusted-types-for')).toEqual([["'script'"]]);
            expect(directives(policy, 'trusted-types')).toEqual(policyNames);
        }
    }

    const haveMain = MAIN.every((rel) => existsSync(join(repoRoot, rel)));
    it.skipIf(!haveMain).each(MAIN)('%s: every $csp_ui definition carries the required directives', everyDefinitionCarriesThem);
    it.skipIf(!haveExtra).each(EXTRA)('%s: every $csp_ui definition carries the required directives', everyDefinitionCarriesThem);
});
