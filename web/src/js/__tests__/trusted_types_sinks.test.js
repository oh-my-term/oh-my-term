// issue #16 W4-06: every DOM sink that consumes a string as HTML or script
// must go through the Trusted Types helpers. This is a source scan, so a new
// bare `innerHTML =` added anywhere under web/src turns this test red before
// it can ship (jsdom cannot enforce Trusted Types, so behaviour tests alone
// would miss it).
import { describe, it, expect } from 'vitest';
import { readFileSync, readdirSync, statSync } from 'fs';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const SRC_DIR = join(__dirname, '..', '..');

const HTML_WRAPPER = '(globalThis.__omtTrustedHtml || ((v) => v))(';
const SRCDOC_WRAPPER = '(globalThis.__omtTrustedSandboxSrcdoc || ((v) => v))(';

function sourceFiles() {
    const out = [];
    const walk = (dir) => {
        for (const name of readdirSync(dir)) {
            const full = join(dir, name);
            if (statSync(full).isDirectory()) {
                if (name === '__tests__' || name === 'vendor') continue;
                walk(full);
            } else if (name.endsWith('.js') || name.endsWith('.html')) {
                out.push(full);
            }
        }
    };
    walk(SRC_DIR);
    return out;
}

/** Skip matches inside a line comment or block comment. */
function inComment(source, pos) {
    let mode = 'code';
    for (let i = 0; i < pos; i++) {
        const c = source[i];
        if (mode === 'code') {
            if (c === '/' && source[i + 1] === '/') {
                const end = source.indexOf('\n', i + 1);
                if (end < 0 || end >= pos) return true;
                i = end;
            } else if (c === '/' && source[i + 1] === '*') {
                const end = source.indexOf('*/', i + 2);
                if (end < 0 || end >= pos) return true;
                i = end + 1;
            } else if (c === "'" || c === '"' || c === '`') {
                mode = c;
            }
        } else if (mode === '`' && c === '$' && source[i + 1] === '{') {
            // Template interpolation is code; the scan only needs to avoid
            // treating comment markers inside the literal as comments.
            i += 1;
        } else if (c === '\\') {
            i += 1;
        } else if (c === mode) {
            mode = 'code';
        }
    }
    return false;
}

function argumentAfter(source, start) {
    let i = start;
    while (i < source.length && /\s/.test(source[i])) i++;
    let depth = 0;
    let quote = null;
    for (; i < source.length; i++) {
        const c = source[i];
        if (quote) {
            if (c === '\\') { i++; continue; }
            if (c === quote) quote = null;
            continue;
        }
        if (c === "'" || c === '"' || c === '`') { quote = c; continue; }
        if (c === '(' || c === '[' || c === '{') depth++;
        else if (c === ')' || c === ']' || c === '}') {
            if (depth === 0) break; // end of the enclosing call
            depth--;
        } else if (c === ',' && depth === 0) break;
        else if (c === ';' && depth === 0) break;
    }
    return source.slice(start, i).trim();
}

function lineOf(source, pos) {
    return source.slice(0, pos).split('\n').length;
}

/** Return human-readable violations for one source text. */
function violations(source, file = '<sample>') {
    const out = [];
    for (const m of source.matchAll(/(?:\.\s*(innerHTML|outerHTML)|\[\s*(['"])(innerHTML|outerHTML)\2\s*\])\s*([+\-*/%&|^?]*=)(?!=|>)/g)) {
        if (inComment(source, m.index)) continue;
        const rhs = argumentAfter(source, m.index + m[0].length);
        const ok = m[4] === '=' && (rhs.startsWith(HTML_WRAPPER)
            // The Markdown preview is the one untrusted-rich-text sink:
            // DOMPurify returns the TrustedHTML itself.
            || (file === 'js/files.js' && rhs.startsWith('DOMPurify.sanitize(')));
        if (!ok) {
            out.push(`${file}:${lineOf(source, m.index)}: ${m[0]} must use omt-html — wrap with (globalThis.__omtTrustedHtml || ((v) => v))(...)`);
        }
    }
    for (const m of source.matchAll(/(?:\.\s*srcdoc|\[\s*(['"])srcdoc\1\s*\])\s*([+\-*/%&|^?]*=)(?!=|>)/g)) {
        if (inComment(source, m.index)) continue;
        const rhs = argumentAfter(source, m.index + m[0].length);
        if (m[2] !== '=' || !rhs.startsWith(SRCDOC_WRAPPER)) {
            out.push(`${file}:${lineOf(source, m.index)}: srcdoc must use the omt-sandbox-srcdoc policy`);
        }
    }
    for (const m of source.matchAll(/\.insertAdjacentHTML\s*\(/g)) {
        if (inComment(source, m.index)) continue;
        out.push(`${file}:${lineOf(source, m.index)}: insertAdjacentHTML must be replaced with a wrapped innerHTML assignment`);
    }
    for (const m of source.matchAll(/new Function\s*\(/g)) {
        if (inComment(source, m.index)) continue;
        const arg = argumentAfter(source, m.index + m[0].length);
        if (!arg.startsWith('(globalThis.__omtTrustedDebugScript || ((v) => v))(')) {
            out.push(`${file}:${lineOf(source, m.index)}: new Function must use the omt-debug-eval policy`);
        }
    }
    for (const m of source.matchAll(/new Worker\s*\(/g)) {
        if (inComment(source, m.index)) continue;
        const arg = argumentAfter(source, m.index + m[0].length);
        const ok = arg.startsWith('(globalThis.__omtTrustedDataWorkerUrl || ((v) => v))(')
            // The agent sandbox's srcdoc frame is a separate document: its
            // bootstrap creates its own omt-sandbox-worker policy.
            || (file === 'js/agent/sandbox.js'
                && arg === 'workerUrlPolicy ? workerUrlPolicy.createScriptURL(workerUrl) : workerUrl')
            || (file === 'js/e2e.js' && arg === 'url'
                && /const url = \(globalThis\.__omtTrustedBlobWorkerUrl[\s\S]*?new Worker\(url\)/.test(source)
                && [...source.matchAll(/new Worker\(url\)/g)].length === 1);
        if (!ok) {
            out.push(`${file}:${lineOf(source, m.index)}: Worker URL must come from the omt-sandbox-worker / omt-blob-worker policy`);
        }
    }
    const forbidden = [
        [/parseFromString\s*\([^)]*['"]text\/html['"]/g, 'DOMParser.parseFromString(…, "text/html") is a Trusted Types sink'],
        [/document\.write\s*\(/g, 'document.write is a Trusted Types sink'],
        [/setHTMLUnsafe\s*\(/g, 'setHTMLUnsafe is a Trusted Types sink'],
        [/createContextualFragment\s*\(/g, 'createContextualFragment is a Trusted Types sink'],
        [/\bscript[A-Za-z0-9_$]*\.src\s*=/g, 'script.src assignment is a Trusted Types sink'],
        [/\bcreateElement\s*\(\s*['"]script['"]\s*\)/gi, 'script element construction requires review of its Trusted Types sinks'],
        [/\bsetAttribute(?:NS)?\s*\(\s*(?:(?:null|['"][^'"]*['"])\s*,\s*)?['"]srcdoc['"]\s*,/gi, 'setAttribute(srcdoc) is a Trusted Types sink'],
        [/importScripts\s*\(/g, 'importScripts(string) is a Trusted Types sink'],
        [/set(?:Timeout|Interval)\s*\(\s*['"`]/g, 'string setTimeout/setInterval is a Trusted Types sink'],
        [/(?<![.\w$])eval\s*\(/g, 'eval() is a Trusted Types sink'],
    ];
    for (const [re, why] of forbidden) {
        for (const m of source.matchAll(re)) {
            if (inComment(source, m.index)) continue;
            out.push(`${file}:${lineOf(source, m.index)}: ${why}`);
        }
    }
    return out;
}

describe('Trusted Types sink inventory (issue #16 W4-06)', () => {
    it('every string-to-markup/script sink in web/src is wrapped', () => {
        const found = [];
        for (const file of sourceFiles()) {
            const rel = file.slice(SRC_DIR.length + 1);
            found.push(...violations(readFileSync(file, 'utf8'), rel));
        }
        expect(found, found.join('\n')).toEqual([]);
    });

    it('the Markdown preview asks DOMPurify for TrustedHTML', () => {
        const src = readFileSync(join(SRC_DIR, 'js', 'files.js'), 'utf8');
        expect(src).toMatch(/RETURN_TRUSTED_TYPE:\s*true/);
        expect(src).toMatch(/innerHTML\s*=\s*DOMPurify\.sanitize\(/);
    });

    it('the scanner catches a bare sink added later (self-test)', () => {
        const bad = violations("const el = document.body;\nel.innerHTML = '<b>' + name + '</b>';\n");
        expect(bad).toHaveLength(1);
        expect(bad[0]).toContain('must use omt-html');
        const good = violations("el.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))('<b></b>');\n");
        expect(good).toEqual([]);
        expect(violations("new Worker(workerPath);\n")).toHaveLength(1);
        expect(violations("new Function('1+1');\n")).toHaveLength(1);
        expect(violations("frame.srcdoc = markup;\n")).toHaveLength(1);
        expect(violations("importScripts(sourceUrl);\n")).toHaveLength(1);
        expect(violations("el['innerHTML'] = markup;")).toHaveLength(1);
        expect(violations("frame['srcdoc'] = markup;")).toHaveLength(1);
        expect(violations("frame.setAttribute('srcdoc', markup);")).toHaveLength(1);
        expect(violations("const node = document.createElement('script'); node.src = localPath;")).toHaveLength(1);
        expect(violations("el.innerHTML += " + HTML_WRAPPER + "markup);")).toHaveLength(1);
        expect(violations("const helper = globalThis.__omtTrustedBlobWorkerUrl; new Worker(url);")).toHaveLength(1);
    });
});
