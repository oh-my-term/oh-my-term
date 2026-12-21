// CSP inline-handler elimination contract:
//   1. No ` on<event>=` attribute may appear in any shipped source file —
//      with script-src hashed, such an attribute silently does nothing
//      (the #178 white-screen hazard this rework closed).
//   2. Every data-act emitted by a template or static markup must be
//      registered in a handler table — an unregistered action is a silent
//      dead button, the biggest risk of the delegation model.
import { describe, expect, it } from 'vitest';
import { existsSync, readdirSync, readFileSync } from 'fs';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const jsDir = join(__dirname, '..');
const repoRoot = join(__dirname, '..', '..', '..', '..');

function read(rel) {
    return readFileSync(join(repoRoot, rel), 'utf-8');
}

// Leading space keeps `data-act` / CSS selectors / object keys from
// matching; the single known survivor is a trust.js comment documenting
// the attribute-injection syntax this pattern guards against (#128).
const INLINE_HANDLER_RE = / on[a-z]+=/g;
const ALLOWED_INLINE_HANDLER_HITS = [
    { file: 'web/src/js/trust.js', why: 'comment quoting the injection syntax' },
];

function jsSources() {
    return readdirSync(jsDir)
        .filter((f) => f.endsWith('.js'))
        .map((f) => `web/src/js/${f}`);
}

function htmlSources() {
    return readdirSync(join(repoRoot, 'web/src'))
        .filter((f) => f.endsWith('.html'))
        .map((f) => `web/src/${f}`);
}

describe('no inline event handlers survive (CSP hashed script-src)', () => {
    it('web/src/js/*.js and web/src/*.html carry zero ` on<event>=` attributes', () => {
        const offenders = [];
        for (const rel of [...jsSources(), ...htmlSources()]) {
            const text = read(rel);
            for (const _m of text.matchAll(INLINE_HANDLER_RE)) {
                offenders.push(rel);
            }
        }
        const allowed = new Set(ALLOWED_INLINE_HANDLER_HITS.map((h) => h.file));
        const unexplained = offenders.filter((f) => !allowed.has(f));
        expect(unexplained).toEqual([]);
        // The whitelisted survivor must remain a comment — if it ever
        // becomes live markup the whitelist entry has to be revisited.
        const trust = read('web/src/js/trust.js');
        for (const line of trust.split('\n')) {
            if (INLINE_HANDLER_RE.test(line)) {
                expect(line.trim().startsWith('//'), line).toBe(true);
            }
            INLINE_HANDLER_RE.lastIndex = 0;
        }
    });

    it('proto_gen.js (generated) stays clean too, when present', () => {
        const rel = join('web/src/js', 'proto_gen.js');
        if (!existsSync(rel)) return; // produced by make proto-js / pretest
        expect(read(rel).match(INLINE_HANDLER_RE)).toBeNull();
    });
});

function registrarBlocks(source) {
    // Extract only the handler-table bodies, so unrelated quoted keys
    // elsewhere cannot widen the registry. Class fragments indent members
    // at 4 spaces, so a registrar method ends at the first line-4 `}` —
    // inner `};` closures sit at deeper indent and cannot end it early.
    const blocks = [];
    const re = /_dataAct[A-Za-z]*\(\) \{([\s\S]*?)\n    \}|const ADMIN_DATA_ACTS = \{([\s\S]*?)\n\};/g;
    for (const m of source.matchAll(re)) blocks.push(m[1] ?? m[2]);
    return blocks.join('\n');
}

function registeredActions(source) {
    // Handler-table entries are formatted one per line:
    //     'action-name': (el, ev) => ...
    const names = new Set();
    for (const m of registrarBlocks(source).matchAll(/^\s+'([a-z0-9-]+)':\s/gm)) {
        names.add(m[1]);
    }
    return names;
}

function usedActions(source) {
    const names = new Set();
    for (const m of source.matchAll(/data-act="([a-z0-9-]+)"/g)) {
        names.add(m[1]);
    }
    return names;
}

describe('data-act values are all registered', () => {
    it('terminal page: used actions ⊆ _dataAct* registry tables', () => {
        let registry = new Set();
        let used = new Set();
        // debug_console.js predates the dispatcher: its data-act attributes
        // are bound directly via querySelectorAll after render.
        const directlyBound = new Set(['clear', 'copy', 'close']);
        for (const rel of jsSources()) {
            const text = read(rel);
            registry = new Set([...registry, ...registeredActions(text)]);
            if (rel.endsWith('debug_console.js')) continue;
            used = new Set([...used, ...usedActions(text)]);
        }
        used = new Set([...used, ...usedActions(read('web/src/body.html'))]);
        const unregistered = [...used].filter((n) => !registry.has(n) && !directlyBound.has(n));
        expect(unregistered, 'actions with no handler (dead buttons)').toEqual([]);
        // Every registrar defined on the class is composed into the
        // dispatcher's table list — a forgotten compose line = dead module.
        const app = read('web/src/js/app.js');
        for (const m of app.matchAll(/^    _dataAct([A-Za-z]+)\(\) \{/gm)) {
            expect(app, `_dataAct${m[1]} defined but not composed`).toContain(
                `this._dataAct${m[1]}()`);
        }
    });

    it('admin page: used actions ⊆ its ADMIN_DATA_ACTS table', () => {
        const admin = read('web/src/admin.html');
        const registry = registeredActions(admin);
        const used = usedActions(admin);
        expect([...used].filter((n) => !registry.has(n))).toEqual([]);
    });
});
