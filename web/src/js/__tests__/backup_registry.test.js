// @vitest-environment jsdom
// The configuration backup registry (#222) is only as good as its coverage:
// a new localStorage key that nobody classified would silently miss the
// backup, and a credential-shaped key that nobody classified could silently
// enter it. This test scans every localStorage call site in web/src and fails
// on an unclassified key, in the style of the kb-harness manifest check.
//
// Resolution rules, in order:
//   - a string literal first argument IS the key;
//   - a template literal classifies by its static prefix (`omt_pref_sync_pending_${key}`);
//   - a bare identifier resolves through a one-level `const X = <literal|template>`
//     declaration in the same file;
//   - anything else must be declared in `_configBackupIndirectKeys()`, whose
//     `keys` must themselves be classified AND whose `files` must name the
//     call site — a variable-shaped call in any other file stays unresolved.
//
// Writes through a non-localStorage alias (the import path in backup.js uses a
// `storage` handle) are deliberately out of scope: the import filter only ever
// writes whitelisted keys, pinned by backup_export_import.test.js.
//
// Writes through a non-localStorage alias (the import path in backup.js uses a
// `storage` handle) are deliberately out of scope: the import filter only ever
// writes whitelisted keys, pinned by backup_export_import.test.js.
import { describe, expect, it } from 'vitest';
import { readFileSync, readdirSync, statSync } from 'fs';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';
import { OMT_I18N_DICTIONARIES } from '../i18n.js';

const __dirname = dirname(fileURLToPath(import.meta.url));
const SRC_DIR = join(__dirname, '..', '..');
const JS_DIR = join(SRC_DIR, 'js');
const backupSource = readFileSync(join(JS_DIR, 'backup.js'), 'utf8');

const CALL_RE = /localStorage\??\.(?:setItem|getItem|removeItem)\(/g;

function makeRegistry() {
    // No collaborators needed: only the registry methods are exercised.
    return new Function(`return new class { ${backupSource} };`)();
}

function sourceFiles() {
    const out = [];
    const walk = (dir) => {
        for (const name of readdirSync(dir)) {
            const full = join(dir, name);
            if (statSync(full).isDirectory()) {
                if (name === '__tests__' || name === 'vendor') continue;
                walk(full);
            } else if (name.endsWith('.js')) {
                out.push(full);
            }
        }
    };
    walk(JS_DIR);
    for (const name of readdirSync(SRC_DIR)) {
        if (name.endsWith('.html')) out.push(join(SRC_DIR, name));
    }
    return out;
}

// First argument of every localStorage call, as source text. The scanner walks
// brackets and string literals so a comma inside an argument cannot truncate it.
function callArguments(source) {
    const args = [];
    CALL_RE.lastIndex = 0;
    let match = CALL_RE.exec(source);
    while (match) {
        const start = match.index + match[0].length;
        let depth = 0;
        let quote = null;
        let end = start;
        for (; end < source.length; end++) {
            const ch = source[end];
            if (quote) {
                if (ch === '\\') { end++; continue; }
                if (ch === quote) quote = null;
                continue;
            }
            if (ch === "'" || ch === '"' || ch === '`') { quote = ch; continue; }
            if ('([{'.includes(ch)) depth++;
            else if (')]}'.includes(ch)) { if (depth === 0) break; depth--; }
            else if (ch === ',' && depth === 0) break;
        }
        args.push(source.slice(start, end).trim());
        match = CALL_RE.exec(source);
    }
    return args;
}

// `'key'` | `"key"` → the key. `` `prefix_${x}` `` → the static prefix.
function staticKey(expression) {
    const literal = expression.match(/^'([^']*)'$/) || expression.match(/^"([^"]*)"$/);
    if (literal) return { kind: 'literal', value: literal[1] };
    if (expression.startsWith('`')) {
        const cut = expression.indexOf('${', 1);
        const prefix = expression.slice(1, cut === -1 ? undefined : cut).replace(/`$/, '');
        return { kind: 'prefix', value: prefix };
    }
    // `'groupCollapsed_' + displayName` — concatenation off a literal prefix.
    const concat = expression.match(/^'([^']*)'\s*\+/) || expression.match(/^"([^"]*)"\s*\+/);
    if (concat) return { kind: 'prefix', value: concat[1] };
    return null;
}

// One-level `const X = <literal|template>;` lookup inside the same file.
function resolveIdentifier(source, expression) {
    if (!/^[A-Za-z_$][\w$]*$/.test(expression)) return null;
    const declaration = new RegExp(
        `(?:const|let|var)\\s+${expression}\\s*=\\s*(\`[^\`]*\`|'[^']*'|"[^"]*")`, 'm');
    const found = source.match(declaration);
    return found ? staticKey(found[1]) : null;
}

describe('configuration backup registry (#222)', () => {
    const app = makeRegistry();
    const whitelist = app._configBackupWhitelist();
    const excluded = app._configBackupExcluded();
    const prefixes = app._configBackupExcludedPrefixes();
    const indirect = app._configBackupIndirectKeys();

    const dynamicSections = app._configBackupSections().filter((section) => section.dynamicPrefix);

    const classify = (key) => {
        if (whitelist.has(key)) return 'export';
        if (dynamicSections.some((section) => key.startsWith(section.dynamicPrefix))) return 'export-dynamic';
        if (Object.prototype.hasOwnProperty.call(excluded, key)) return 'excluded';
        if (prefixes.some((rule) => key.startsWith(rule.prefix))) return 'excluded-prefix';
        return null;
    };

    it('every localStorage key in web/src is either exported or excluded', () => {
        const unclassified = [];
        const unresolvedExpressions = [];
        for (const file of sourceFiles()) {
            const base = file.split('/').pop();
            const source = readFileSync(file, 'utf8');
            for (const expression of callArguments(source)) {
                const resolved = staticKey(expression) || resolveIdentifier(source, expression);
                if (!resolved) {
                    // An indirect expression only exempts the files it was
                    // declared for: a NEW call site in some other file that
                    // happens to use a variable named `key` must surface as
                    // unresolved, not ride an unrelated entry's waiver
                    // (codex review round-1).
                    if (!indirect.some((entry) => entry.expression === expression
                        && Array.isArray(entry.files) && entry.files.includes(base))) {
                        unresolvedExpressions.push(`${file}: ${expression}`);
                    }
                    continue;
                }
                if (!classify(resolved.value)) {
                    unclassified.push(`${file}: ${resolved.value} (${expression})`);
                }
            }
        }
        expect(unresolvedExpressions).toEqual([]);
        expect(unclassified).toEqual([]);
    });

    it('indirect keys (computed expressions) are themselves classified', () => {
        const unclassified = [];
        for (const entry of indirect) {
            for (const key of entry.keys) {
                if (!classify(key)) unclassified.push(`${entry.expression}: ${key}`);
            }
            // Each computed key family needs exactly one owner, either a
            // backup section or a documented local-only exclusion.
            for (const prefix of entry.dynamicPrefixes || []) {
                const owners = dynamicSections.filter((section) => prefix.startsWith(section.dynamicPrefix));
                const exclusions = prefixes.filter((rule) => prefix.startsWith(rule.prefix));
                if (owners.length + exclusions.length !== 1) unclassified.push(`${entry.expression}: ${prefix}`);
            }
        }
        expect(unclassified).toEqual([]);
    });

    it('a key may not be exported and excluded at the same time', () => {
        const both = [...whitelist.keys()].filter(
            (key) => Object.prototype.hasOwnProperty.call(excluded, key)
                || prefixes.some((rule) => key.startsWith(rule.prefix)));
        expect(both).toEqual([]);
    });

    it('a key belongs to exactly one export section', () => {
        const seen = new Map();
        const duplicates = [];
        for (const section of app._configBackupSections()) {
            for (const key of section.keys) {
                if (seen.has(key)) duplicates.push(`${key}: ${seen.get(key)} + ${section.id}`);
                seen.set(key, section.id);
            }
        }
        expect(duplicates).toEqual([]);
    });

    it('the secret blocklist is present', () => {
        for (const key of ['omt_identity', 'omt_jwt_token']) {
            expect(excluded[key], key).toBeTruthy();
            expect(whitelist.has(key), key).toBe(false);
        }
    });

    it('device pins are exported, but only through the pin gate', () => {
        expect(whitelist.get('omt_known_hosts')).toBe('devices');
        expect(excluded.omt_known_hosts).toBeUndefined();
        expect(app._configBackupGatedKeys()).toContain('omt_known_hosts');
    });

    it('every gated key is an exported key and exists in exactly one section', () => {
        for (const key of app._configBackupGatedKeys()) {
            expect(whitelist.has(key), key).toBe(true);
        }
    });

    it('every section has an i18n label in the shared dictionary', () => {
        const keys = new Set();
        Object.values(OMT_I18N_DICTIONARIES).forEach((group) => {
            Object.keys(group || {}).forEach((key) => keys.add(key));
        });
        const missing = app._configBackupSections()
            .map((section) => `settings_backup_section_${section.id}`)
            .filter((key) => !keys.has(key));
        expect(missing).toEqual([]);
    });

    it('every export section owns keys or a dynamic family, and only string keys', () => {
        for (const section of app._configBackupSections()) {
            const hasKeys = Array.isArray(section.keys) && section.keys.length > 0;
            const hasFamily = typeof section.dynamicPrefix === 'string' && section.dynamicPrefix.length > 0;
            expect(hasKeys || hasFamily, section.id).toBe(true);
            for (const key of section.keys) expect(typeof key, section.id).toBe('string');
        }
    });

    it('a dynamic family prefix belongs to exactly one section', () => {
        const seen = new Map();
        const duplicates = [];
        for (const section of dynamicSections) {
            if (seen.has(section.dynamicPrefix)) duplicates.push(section.dynamicPrefix);
            seen.set(section.dynamicPrefix, section.id);
        }
        expect(duplicates).toEqual([]);
    });
});

// codex review round-3 #9: classification alone is not enough — the two omtc
// keys are per-deployment trust material (they feed the Add-Device command's
// release host and pin), so pin their exact exclusion reason and that they
// never sit in the export whitelist.
describe('omtc source keys are environment, not preferences (sources rewrite)', () => {
    const app = makeRegistry();

    it('omt_omtc_source / omt_omtc_pubkey are excluded as environment', () => {
        const excluded = app._configBackupExcluded();
        expect(excluded.omt_omtc_source).toBe('environment');
        expect(excluded.omt_omtc_pubkey).toBe('environment');
        expect(app._configBackupWhitelist().has('omt_omtc_source')).toBe(false);
        expect(app._configBackupWhitelist().has('omt_omtc_pubkey')).toBe(false);
    });

    it('the retired omt_install_source stays excluded as retired-key-cleanup', () => {
        expect(app._configBackupExcluded().omt_install_source).toBe('retired-key-cleanup');
    });
});

// issue #16 W8-06: the plugin enablement table records which workspace's
// plugin.js the user agreed to run (keyed by workspace root id, valued by
// content hash). That is trust in code on disk: carried to another browser it
// would switch on whatever same-named plugin sits there.
describe('agent plugin enablement is derived trust, not a preference (issue #16 W8-06)', () => {
    const app = makeRegistry();

    it('omt_agent_plugins is excluded as derived-trust and sits in no export section', () => {
        expect(app._configBackupExcluded().omt_agent_plugins).toBe('derived-trust');
        expect(app._configBackupWhitelist().has('omt_agent_plugins')).toBe(false);
        expect(app._configBackupSections().some((section) => (section.keys || []).includes('omt_agent_plugins'))).toBe(false);
    });
});
