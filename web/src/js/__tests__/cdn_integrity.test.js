import { describe, expect, it } from 'vitest';
import { existsSync, readFileSync } from 'fs';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const repoRoot = join(__dirname, '..', '..', '..', '..');

function read(rel) {
    return readFileSync(join(repoRoot, rel), 'utf-8');
}

const haveReleaseNginxTemplates = [
    'deploy/nginx/prod.dropin.conf.template',
    'deploy/nginx/test.conf.template',
].every((rel) => existsSync(join(repoRoot, rel)));

describe('privileged UI CDN hardening', () => {
    const htmlFiles = [
        'web/src/head.html',
        'web/src/admin.html',
        'web/src/trusted-devices.html',
    ];

    it('pins all external privileged UI assets with SRI and CORS', () => {
        for (const file of htmlFiles) {
            const html = read(file);
            expect(html).not.toContain('fonts.googleapis.com');
            expect(html).not.toContain('cdn.tailwindcss.com');
            expect(html).not.toContain('@xterm/xterm@5/');
            expect(html).not.toContain('@xterm/addon-fit@0/');
            expect(html).not.toContain('@xterm/addon-web-links@0/');
            expect(html).not.toContain('npm/marked/marked.min.js');
            expect(html).not.toContain('npm/dompurify@3/dist/purify.min.js');

            const externalTags = html.match(/<(script|link)\b[^>]+https:\/\/[^>]+>/g) || [];
            for (const tag of externalTags) {
                expect(tag, `${file} ${tag}`).toContain('integrity="sha384-');
                expect(tag, `${file} ${tag}`).toContain('crossorigin="anonymous"');
            }
        }
    });

    it.skipIf(!haveReleaseNginxTemplates)('sets CSP and frame blocking headers on content-hashed UI paths', () => {
        for (const file of [
            'deploy/nginx/prod.dropin.conf.template',
            'deploy/nginx/test.conf.template',
        ]) {
            const conf = read(file);
            expect(conf).not.toContain('https://cdn.tailwindcss.com');
            expect(conf).not.toContain('https://cdn.jsdelivr.net');
            expect(conf).toContain("frame-ancestors 'none'");
            expect(conf).toContain('X-Frame-Options "DENY"');
        }
        // Test env still serves the UI: its hashed pages carry the strict
        // header set. Prod stopped serving the UI (2026-09 security
        // decision) — the ui/ location is gone there on purpose.
        // A prefix inside a regex location is the escaped form (issue #16
        // B3-09: '.' in a prefix would otherwise match any character).
        expect(read('deploy/nginx/test.conf.template'))
            .toContain('location ~ @@URL_PREFIX_RE@@/ui/.*\\.html$');
        expect(read('deploy/nginx/test.conf.template'))
            .not.toContain('location ~ @@URL_PREFIX@@/ui/');
        expect(read('deploy/nginx/prod.dropin.conf.template'))
            .not.toMatch(/location ~ @@URL_PREFIX(?:_RE)?@@\/ui\//);
        expect(read('deploy/nginx/prod.dropin.conf.template'))
            .toContain('try_files $uri $uri/ =404;');
    });

    it.skipIf(!haveReleaseNginxTemplates)('origin A templates hash script-src instead of unsafe-inline (#178 CSP rework)', () => {
        for (const file of [
            'deploy/nginx/prod.dropin.conf.template',
            'deploy/nginx/test.conf.template',
        ]) {
            const conf = read(file);
            const scriptSrc = conf.match(/script-src 'self'[^;"\n]*/);
            expect(scriptSrc, `${file} script-src directive`).not.toBeNull();
            expect(scriptSrc[0], file).not.toContain("'unsafe-inline'");
            expect(scriptSrc[0], file).toContain('@@CSP_SCRIPT_HASH_VARS@@');
        }
    });

    it.skipIf(!haveReleaseNginxTemplates)('no template ships a bare wss: connect source (#178 CSP rework)', () => {
        for (const file of [
            'deploy/nginx/prod.dropin.conf.template',
            'deploy/nginx/test.conf.template',
        ]) {
            // Bare `wss:` matches ANY wss host — 'self' / explicit origins
            // already cover the same-origin and API WebSockets (CSP3).
            expect(read(file), file).not.toMatch(/connect-src[^;"\n]*\bwss:/);
        }
    });
});
