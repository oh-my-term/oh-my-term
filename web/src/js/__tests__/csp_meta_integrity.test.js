import { describe, expect, it } from 'vitest';
import { spawnSync } from 'child_process';
import { createHash } from 'crypto';
import {
    copyFileSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync,
} from 'fs';
import { tmpdir } from 'os';
import { dirname, join } from 'path';
import { fileURLToPath } from 'url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const repoRoot = join(__dirname, '..', '..', '..', '..');
const staticDir = join(__dirname, '..', '..', '..', 'static');

// Every entry omtn loads locally (crates/omtn_shell.rs ALLOWED_ENTRIES); must
// stay in sync with scripts/inject-csp-meta.py and scripts/check-csp-policy.py
// PAGES — pinned below so the lists cannot drift again (issue #16 W4-04: five
// entries shipped without any CSP because only three were listed).
const PAGES = [
    'terminal.html',
    'admin.html',
    'onboarding.html',
    'index.html',
    'trusted-devices.html',
    'oauth-callback.html',
    'native-confirm.html',
    'native-ssh-creds.html',
    'profile-switcher.html',
];

const SCRIPT_BLOCK_RE = /<script(?![^>]*\bsrc=)[^>]*>([\s\S]*?)<\/script>/g;
// Non-global on purpose: the per-page tests below reuse this one object via
// .exec(), and a /g regex would carry lastIndex across calls.
const META_RE = /<meta http-equiv="Content-Security-Policy" content="(omt-csp-v1;[^"]*)"/;
const ANY_SCRIPT_TAG_RE = /<script\b/i;

function readPage(page) {
    return readFileSync(join(staticDir, page), 'utf-8');
}

function readSource(rel) {
    return readFileSync(join(repoRoot, rel), 'utf-8');
}

/** `name = ['a', …]` python list literal → JS array. */
function pythonList(source, name) {
    const m = new RegExp(`^${name} = \\[([^\\]]*)\\]`, 'm').exec(source);
    if (!m) throw new Error(`list ${name} not found`);
    return [...m[1].matchAll(/'([^']+)'/g)].map((x) => x[1]).sort();
}

/** `const NAME: &[&str] = &[…]` rust slice literal → JS array. */
function rustList(source, name) {
    const m = new RegExp(`const ${name}: &\\[&str\\] = &\\[([^\\]]*)\\]`).exec(source);
    if (!m) throw new Error(`slice ${name} not found`);
    return [...m[1].matchAll(/"([^"]+)"/g)].map((x) => x[1]).sort();
}

function pageMeta(html) {
    const metas = [...html.matchAll(new RegExp(META_RE.source, 'g'))].map((m) => m[1]);
    return { metas, policy: metas[0] };
}

function directive(policy, name) {
    const m = new RegExp(`(?:^|;)\\s*${name}\\s+([^;]*?)\\s*(?:;|$)`).exec(policy);
    return m ? m[1] : '';
}

describe('assembled-page CSP meta (omtn local load)', () => {
    it('the page set is the full omtn entry list, in the injector, the contract check and here', () => {
        const shell = readSource(join('crates', 'omtn_shell.rs'));
        const inject = readSource(join('scripts', 'inject-csp-meta.py'));
        const check = readSource(join('scripts', 'check-csp-policy.py'));
        expect(rustList(shell, 'ALLOWED_ENTRIES')).toEqual([...PAGES].sort());
        expect(pythonList(inject, 'PAGES')).toEqual([...PAGES].sort());
        expect(pythonList(check, 'PAGES')).toEqual([...PAGES].sort());
    });

    it('omtn loads exactly the entries ALLOWED_ENTRIES names', () => {
        // Guards the regex above against a renamed / reshaped constant: the
        // sync test is only meaningful while this is the shell's real list.
        const shell = readSource(join('crates', 'omtn_shell.rs'));
        const body = shell.split('pub fn read_active_entry(')[1]?.split('\nfn ')[0] || '';
        expect(body).toMatch(/ALLOWED_ENTRIES\.contains\(&entry\)/);
    });

    it.each(PAGES)('%s carries exactly one omt CSP meta', (page) => {
        const { metas } = pageMeta(readPage(page));
        expect(metas, `${page} must contain the injected CSP meta, once`).toHaveLength(1);
        expect(metas[0]).toMatch(/^omt-csp-v1; default-src 'self';/);
    });
    it.each(PAGES)('%s script-src has no unsafe-inline / unsafe-eval', (page) => {
        const { policy } = pageMeta(readPage(page));
        const scriptSrc = directive(policy, 'script-src');
        expect(scriptSrc).not.toContain("'unsafe-inline'");
        expect(scriptSrc).not.toContain("'unsafe-eval'");
        // Inline scripts can only survive without unsafe-inline if their
        // content hashes are allow-listed.
        expect(scriptSrc).toMatch(/'sha256-/);
    });

    // The vendored Argon2id bundle (hash-wasm) compiles its inlined wasm at
    // runtime, which Chromium refuses unless script-src allows
    // 'wasm-unsafe-eval' — without it every password-protected crypto path
    // (identity vault, config-backup encryption) dies on a CompileError.
    // Narrow on purpose: wasm compilation only, no eval() and no inline.
    it.each(PAGES)('%s script-src allows wasm compilation', (page) => {
        const { policy } = pageMeta(readPage(page));
        expect(directive(policy, 'script-src')).toContain("'wasm-unsafe-eval'");
    });

    it.each(PAGES)('%s meta precedes every script tag', (page) => {
        const html = readPage(page);
        const metaAt = html.search(/<meta http-equiv="Content-Security-Policy" content="omt-csp-v1;/);
        const firstScript = html.search(ANY_SCRIPT_TAG_RE);
        expect(metaAt).toBeGreaterThan(0);
        expect(firstScript).toBeGreaterThan(0);
        // A CSP meta only governs content after it, so it must sit before
        // the first script of ANY kind — <script data-theme-init> and the
        // injected <script id="omt-color-theme"> included, not only bare
        // <script> blocks.
        expect(metaAt).toBeLessThan(firstScript);
    });

    // Chromium hashes the RAW bytes between <script> and </script> (no strip)
    // — mirror scripts/inject-csp-meta.py. A block without a hash is a page
    // that ships a script its own policy forbids (white screen in the shell).
    it.each(PAGES)('%s meta hashes cover every inline script block', (page) => {
        const html = readPage(page);
        const { policy } = pageMeta(html);
        const allowed = new Set(directive(policy, 'script-src').match(/'sha256-[^']+'/g) || []);
        expect(allowed.size).toBeGreaterThan(0);

        let blocks = 0;
        for (const m of html.matchAll(SCRIPT_BLOCK_RE)) {
            blocks += 1;
            const digest = createHash('sha256').update(m[1], 'utf-8').digest('base64');
            expect(
                allowed.has(`'sha256-${digest}'`),
                `${page}: inline block #${blocks} (${m[1].slice(0, 60).replace(/\n/g, ' ')}…) must be hashed into the meta`,
            ).toBe(true);
        }
        expect(blocks).toBeGreaterThan(0);
        if (page === 'terminal.html') {
            // Guard against the extraction silently matching nothing on the
            // main page: it ships dozens of blocks and hashes.
            expect(blocks).toBeGreaterThan(20);
            expect(allowed.size).toBeGreaterThan(20);
        }
    });

    it('connect-src keeps https/wss open for user-configured omts hosts', () => {
        const { policy } = pageMeta(readPage('terminal.html'));
        const connectSrc = directive(policy, 'connect-src');
        expect(connectSrc).toContain('https:');
        expect(connectSrc).toContain('wss:');
        // Tauri's WebView2 IPC endpoint must be reachable: blocking it killed
        // every first-wave invoke after a reload (omta hot-swap quarantines,
        // flash-onboarding). Browsers without the IPC registration can't
        // resolve it, so this is not a real network allowance.
        expect(connectSrc).toContain('http://ipc.localhost');
        expect(connectSrc).toContain('ipc:');
    });

    // The shell narrows connect-src at load time by rewriting the meta in
    // place (omtn_shell::pin_entry_csp_connect_src): it locates "connect-src "
    // and cuts at the NEXT ";", so the directive must never be the last one
    // in the policy — as the last directive it has no terminator and the pin
    // silently leaves the wildcards in place (fail-open).
    it.each(PAGES)('%s connect-src is followed by another directive (shell pin precondition)', (page) => {
        const { policy } = pageMeta(readPage(page));
        expect(policy.indexOf('connect-src ')).toBeGreaterThan(-1);
        expect(policy.indexOf(';', policy.indexOf('connect-src '))).toBeGreaterThan(policy.indexOf('connect-src '));
    });

    // issue #16 W4-06. form-action 'none': no omta page relies on a native
    // form submission (the login card is plain inputs; admin.html's three
    // <form>s are all preventDefault'ed by the document-level submit
    // listener), so a submitted form can only be an injected one phoning home
    // — form targets are not covered by connect-src. object-src 'none':
    // nothing embeds plugins; stated explicitly instead of falling back to
    // the default-src 'self'.
    it.each(PAGES)('%s forbids form submission and plugin objects', (page) => {
        const { policy } = pageMeta(readPage(page));
        expect(directive(policy, 'form-action')).toBe("'none'");
        expect(directive(policy, 'object-src')).toBe("'none'");
    });

    it('check-csp-policy.py pins form-action / object-src in its contract', () => {
        const src = readSource(join('scripts', 'check-csp-policy.py'));
        expect(src).toMatch(/'form-action':\s*\{"'none'"\}/);
        expect(src).toMatch(/'object-src':\s*\{"'none'"\}/);
    });

    // issue #16 W4-06: the assembled pages enforce Trusted Types and list
    // exactly the policies web/src/js/trusted.js creates (`dompurify` is
    // DOMPurify's). A page that lost the directive renders strings again.
    it.each(PAGES)('%s enforces Trusted Types with the declared policy list', (page) => {
        const { policy } = pageMeta(readPage(page));
        expect(directive(policy, 'require-trusted-types-for')).toBe("'script'");
        expect(directive(policy, 'trusted-types').split(/\s+/).sort()).toEqual([
            'dompurify', 'omt-blob-worker', 'omt-debug-eval', 'omt-html',
            'omt-sandbox-srcdoc', 'omt-sandbox-worker',
        ].sort());
    });

    it('check-csp-policy.py pins the Trusted Types directives in its contract', () => {
        const src = readSource(join('scripts', 'check-csp-policy.py'));
        expect(src).toMatch(/'require-trusted-types-for':\s*\{"'script'"\}/);
        expect(src).toMatch(/'trusted-types':\s*\{[^}]*'dompurify'/s);
    });

    // Behavioural twin of the line above: the gate must actually fail a page
    // that lost one of the directives. The checker reads REPO_ROOT/web/static
    // relative to its own location, so it runs from a scratch copy.
    it('check-csp-policy.py rejects an assembled page whose form-action was dropped', () => {
        const scratch = mkdtempSync(join(tmpdir(), 'omt-csp-check-'));
        try {
            mkdirSync(join(scratch, 'scripts'), { recursive: true });
            mkdirSync(join(scratch, 'web', 'static'), { recursive: true });
            copyFileSync(
                join(repoRoot, 'scripts', 'check-csp-policy.py'),
                join(scratch, 'scripts', 'check-csp-policy.py'),
            );
            for (const page of PAGES) {
                copyFileSync(join(staticDir, page), join(scratch, 'web', 'static', page));
            }
            const run = () => spawnSync(
                'python3', [join(scratch, 'scripts', 'check-csp-policy.py')], { encoding: 'utf-8' });
            expect(run().status, 'untampered pages must pass the gate').toBe(0);

            const victim = join(scratch, 'web', 'static', 'index.html');
            const original = readFileSync(victim, 'utf-8');
            const tampered = original.replace(/;\s*form-action 'none'/, '');
            expect(tampered, 'page must carry form-action to begin with').not.toEqual(original);
            writeFileSync(victim, tampered);

            const failed = run();
            expect(failed.status).not.toBe(0);
            expect(failed.stderr).toMatch(/index\.html: missing directives: form-action/);
        } finally {
            rmSync(scratch, { recursive: true, force: true });
        }
    });
});
