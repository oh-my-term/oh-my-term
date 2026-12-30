#!/usr/bin/env node
/**
 * UI & Theme Consistency Gate (`make check`).
 *
 * Enforces three structural invariants so raw native controls and off-theme
 * hardcoded colors cannot silently slip into `web/src/`:
 *   1. Every `<select>` in `web/src/` HTML/JS (static tags AND `createElement('select')`)
 *      must carry the `omt-dd` class so it rides the themed dropdown system.
 *   2. `web/src/styles.css` must define the global low-specificity themed baseline
 *      for text/number/password/textarea inputs, number spinner hiding,
 *      checkbox/radio/range/select controls, and the unified `.omt-cb` combobox.
 *   3. Hardcoded colors (`#hex`, `rgb()`, `rgba()`, `hsl()`, `hsla()`) outside
 *      theme token definitions and terminal ANSI palettes are ratcheted against
 *      `scripts/ui-theme-guard-baseline.json` (count may decrease, never increase;
 *      new files must stay at 0).
 */
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const WEB_SRC = path.join(ROOT, 'web/src');
const BASELINE_PATH = path.join(ROOT, 'scripts/ui-theme-guard-baseline.json');

const UPDATE_BASELINE = process.argv.includes('--update-baseline');

const JS_COLOR_EXEMPT_FILES = new Set([
    'js/color_theme.js',
    'js/terminal.js',
    'js/proto_gen.js',
    'js/app.js', // xterm/session color presets & canvas badge helpers
    'js/sessions.js', // session accent color swatch palette
    'js/acp_view.js', // agent brand SVG logo fills
]);

function walkFiles(dir, out = []) {
    for (const ent of fs.readdirSync(dir, { withFileTypes: true })) {
        const full = path.join(dir, ent.name);
        if (ent.isDirectory()) {
            if (ent.name === '__tests__' || ent.name === 'vendor') continue;
            walkFiles(full, out);
        } else if (/\.(html|js|mjs|css)$/.test(ent.name)) {
            out.push(full);
        }
    }
    return out;
}

function stripBlockCommentsPreserveLines(src) {
    return src.replace(/\/\*[\s\S]*?\*\/|<!--[\s\S]*?-->/g, (m) => m.replace(/[^\n]/g, ' '));
}

function checkSelectControls(files) {
    const violations = [];
    for (const full of files) {
        if (!/\.(html|js|mjs)$/.test(full)) continue;
        const rel = path.relative(WEB_SRC, full).replace(/\\/g, '/');
        if (rel === 'js/proto_gen.js') continue;
        const cleaned = stripBlockCommentsPreserveLines(fs.readFileSync(full, 'utf8'));
        const lines = cleaned.split('\n');
        for (let i = 0; i < lines.length; i += 1) {
            const rawLine = lines[i];
            const trimmed = rawLine.trim();
            if (trimmed.startsWith('//') || trimmed.startsWith('*')) continue;
            const codeOnly = rawLine.replace(/\/\/.*$/, '');
            const tagMatches = [...codeOnly.matchAll(/<select\b[^>]*>/gi)];
            for (const m of tagMatches) {
                const tag = m[0];
                if (!/\bomt-dd\b/.test(tag)) {
                    violations.push(`${rel}:${i + 1}: unenhanced <select> missing "omt-dd" class -> ${tag.slice(0, 120)}`);
                }
            }
            if (/createElement\(\s*['"]select['"]\s*\)/.test(codeOnly)) {
                const windowText = lines.slice(i, i + 10).join('\n');
                if (!/\bomt-dd\b/.test(windowText)) {
                    violations.push(`${rel}:${i + 1}: document.createElement('select') missing "omt-dd" class within 10 lines -> ${trimmed.slice(0, 120)}`);
                }
            }
        }
    }
    return violations;
}

function checkCssBaseline() {
    const cssPath = path.join(WEB_SRC, 'styles.css');
    const css = fs.readFileSync(cssPath, 'utf8');
    const checks = [
        [
            'global themed text/number/textarea baseline',
            /:where\(\s*input:not\(\[type="checkbox"\]\)[\s\S]*?textarea:not\(\[hidden\]\)\s*\)\s*\{[^}]*appearance:\s*none[^}]*background:\s*var\(--omt-input-bg[^}]*border:\s*1px solid var\(--omt-border\)/s,
        ],
        [
            'global number input spin-button suppression',
            /input\[type="number"\][^{]*::-webkit-inner-spin-button[^{]*\{[^}]*-webkit-appearance:\s*none/s,
        ],
        [
            'global checkbox/radio appearance:none baseline',
            /input\[type="checkbox"\][^{]*\{[^}]*appearance:\s*none/s,
        ],
        [
            'global range appearance:none baseline',
            /input\[type="range"\][^{]*\{[^}]*appearance:\s*none/s,
        ],
        [
            'global select appearance:none baseline',
            /select:not\(\[hidden\]\)\s*\{[^}]*appearance:\s*none/s,
        ],
        [
            'unified combobox (.omt-cb / .omt-cb-menu) styles',
            /\.omt-cb\s*\{[\s\S]*?\.omt-cb-menu\s*\{/s,
        ],
    ];
    const failures = [];
    for (const [label, re] of checks) {
        if (!re.test(css)) {
            failures.push(`styles.css: missing required ${label}`);
        }
    }
    return failures;
}

const COLOR_RE = /(?<![A-Za-z0-9_-])(?:#(?:[0-9a-fA-F]{3,4}|[0-9a-fA-F]{6}|[0-9a-fA-F]{8})\b|rgba?\([^)]*\)|hsla?\([^)]*\))/g;

function countCssHardcodedColors(css) {
    const cleaned = stripBlockCommentsPreserveLines(css);
    const lines = cleaned.split('\n');
    const hits = [];
    let braceDepth = 0;
    let inTokenBlockDepth = null;
    for (let i = 0; i < lines.length; i += 1) {
        const line = lines[i];
        const trimmed = line.trim();
        if (inTokenBlockDepth === null && /^(?::root|body\.theme-light)\s*\{/.test(trimmed)) {
            inTokenBlockDepth = braceDepth;
        }
        const opens = (line.match(/\{/g) || []).length;
        const closes = (line.match(/\}/g) || []).length;
        if (inTokenBlockDepth === null && !trimmed.startsWith('--')) {
            // Strip fallback colors inside `var(--omt-*, #...)` so semantic token
            // fallbacks are allowed while standalone hardcoded colors are caught.
            const withoutVarFallbacks = line.replace(/var\(\s*--[A-Za-z0-9_-]+\s*,\s*[^)]+\)/g, 'var(--tok)');
            const matches = [...withoutVarFallbacks.matchAll(COLOR_RE)];
            for (const m of matches) {
                hits.push({ line: i + 1, token: m[0], text: trimmed.slice(0, 110) });
            }
        }
        braceDepth += opens - closes;
        if (inTokenBlockDepth !== null && braceDepth <= inTokenBlockDepth) {
            inTokenBlockDepth = null;
        }
    }
    return hits;
}

function countJsHardcodedColors(src) {
    const cleaned = stripBlockCommentsPreserveLines(src);
    const lines = cleaned.split('\n');
    const hits = [];
    for (let i = 0; i < lines.length; i += 1) {
        const raw = lines[i];
        const trimmed = raw.trim();
        if (!trimmed || trimmed.startsWith('//') || trimmed.startsWith('*')) continue;
        // Only flag inline style/CSS color literals (not URL hash fragments or regexes)
        const withoutComments = raw.replace(/\/\/.*$/, '');
        if (!/(?:style|color|background|border|fill|stroke)/i.test(withoutComments)) continue;
        const withoutVarFallbacks = withoutComments.replace(/var\(\s*--[A-Za-z0-9_-]+\s*,\s*[^)]+\)/g, 'var(--tok)');
        const matches = [...withoutVarFallbacks.matchAll(COLOR_RE)];
        for (const m of matches) {
            hits.push({ line: i + 1, token: m[0], text: trimmed.slice(0, 110) });
        }
    }
    return hits;
}

function collectHardcodedColorCounts(files) {
    const byFile = {};
    for (const full of files) {
        const rel = path.relative(WEB_SRC, full).replace(/\\/g, '/');
        if (rel === 'styles.css') {
            byFile[rel] = countCssHardcodedColors(fs.readFileSync(full, 'utf8'));
        } else if (rel.startsWith('js/') && /\.(js|mjs)$/.test(rel) && !JS_COLOR_EXEMPT_FILES.has(rel)) {
            const hits = countJsHardcodedColors(fs.readFileSync(full, 'utf8'));
            if (hits.length > 0) byFile[rel] = hits;
        }
    }
    return byFile;
}

function main() {
    const files = walkFiles(WEB_SRC).sort();
    const errors = [];

    errors.push(...checkSelectControls(files));
    errors.push(...checkCssBaseline());

    const colorHitsByFile = collectHardcodedColorCounts(files);
    const currentCounts = {};
    for (const [rel, hits] of Object.entries(colorHitsByFile).sort(([a], [b]) => a.localeCompare(b))) {
        if (hits.length > 0) currentCounts[rel] = hits.length;
    }

    if (UPDATE_BASELINE) {
        fs.writeFileSync(
            BASELINE_PATH,
            JSON.stringify({
                _note: 'Ratchet baseline for scripts/check-ui-theme-guard.mjs — counts may only decrease. Never add hardcoded colors; use var(--omt-*) tokens.',
                maxHardcodedColorCountByFile: currentCounts,
            }, null, 2) + '\n',
            'utf8',
        );
        console.log(`ui-theme-guard: updated baseline (${Object.keys(currentCounts).length} files) -> ${path.relative(ROOT, BASELINE_PATH)}`);
    } else {
        if (!fs.existsSync(BASELINE_PATH)) {
            errors.push(`missing baseline file: ${path.relative(ROOT, BASELINE_PATH)}`);
        } else {
            const baseline = JSON.parse(fs.readFileSync(BASELINE_PATH, 'utf8'));
            const limits = baseline.maxHardcodedColorCountByFile || {};
            for (const [rel, count] of Object.entries(currentCounts)) {
                const limit = Number(limits[rel] || 0);
                if (count > limit) {
                    const sample = colorHitsByFile[rel]
                        .slice(-5)
                        .map((h) => `    ${rel}:${h.line} (${h.token}) ${h.text}`)
                        .join('\n');
                    errors.push(
                        `${rel}: hardcoded color count increased (${count} > baseline ${limit}). Use var(--omt-*) tokens instead:\n${sample}`,
                    );
                }
            }
        }
    }

    if (errors.length > 0) {
        console.error('ui-theme-guard: FAILED');
        for (const err of errors) console.error(`  - ${err}`);
        process.exit(1);
    }
    console.log('ui-theme-guard: ok (0 unenhanced <select>, CSS baseline intact, hardcoded color ratchet passed)');
}

main();
