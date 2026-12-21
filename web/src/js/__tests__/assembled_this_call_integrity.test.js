// @vitest-environment node
// Assembled-class integrity: every `this._foo(...)` CALL made from a
// TerminalApp class-body fragment must resolve to a member the assembled
// class actually has (a method definition or a `this._foo =` assignment
// somewhere in the fragments).
//
// Motivated by two real incidents that vitest could not see because
// fragment tests never instantiate the assembled page:
//   2026-08-22a: `get modifiers()` (keyboard.js) vs `this.modifiers = {...}`
//               (app.js constructor) — killed the TerminalApp constructor.
//   2026-08-22b: terminal.js called `this._syncInputMode(textarea)`, a method
//               that had moved into the SoftKeyboard component with no
//               TerminalApp delegation — TypeError on every mobile attach,
//               WebSocket never opened ("tap does nothing" on phones).
import { describe, it, expect } from 'vitest';
import { readFileSync, readdirSync } from 'fs';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const srcDir = join(__dirname, '..');

// soft_keyboard.js is a standalone IIFE component (not part of the
// TerminalApp class body); __tests__ obviously excluded.
const FRAGMENTS = readdirSync(srcDir)
    .filter((f) => f.endsWith('.js') && f !== 'soft_keyboard.js')
    .map((f) => ({ name: f, src: readFileSync(join(srcDir, f), 'utf-8') }));

const METHOD_DEF = /^[ \t]*(?:async )?([A-Za-z_][A-Za-z0-9_]*)\s*\(/gm;

function memberNames(src) {
    const names = new Set();
    for (const m of src.matchAll(METHOD_DEF)) names.add(m[1]);
    for (const m of src.matchAll(/this\.([A-Za-z_][A-Za-z0-9_]*)\s*=[^=]/g)) names.add(m[1]);
    // class-field style: `    _name = function(...) {` / `    _name = (...) =>`
    for (const m of src.matchAll(/^[ \t]+(_[A-Za-z0-9_]*)\s*=/gm)) names.add(m[1]);
    return names;
}

function thisCalls(src) {
    // Only hard calls count: `this._foo(` — optional calls `this._foo?.(`
    // are deliberately allowed to dangle by design, and so are calls
    // guarded by `typeof this._foo === 'function'` style checks.
    const calls = [];
    let lastIdx = 0;
    let line = 1;
    for (const m of src.matchAll(/this\.([A-Za-z_][A-Za-z0-9_]*)\(/g)) {
        for (let i = lastIdx; i < m.index; i++) {
            if (src.charCodeAt(i) === 10) line++;
        }
        lastIdx = m.index;
        const before = src.slice(Math.max(0, m.index - 2), m.index);
        if (before.endsWith('?.')) continue;
        const guard = src.slice(Math.max(0, m.index - 60), m.index);
        if (guard.includes(`typeof this.${m[1]}`)) continue;
        calls.push({ name: m[1], line });
    }
    return calls;
}

describe('assembled TerminalApp this-call integrity', () => {
    it('has at least the core fragments loaded', () => {
        const names = FRAGMENTS.map((f) => f.name);
        for (const core of ['app.js', 'terminal.js', 'keyboard.js', 'sessions.js']) {
            expect(names).toContain(core);
        }
    });

    it('every hard this._x(...) call resolves to a defined member', () => {
        const defined = new Set();
        for (const f of FRAGMENTS) memberNames(f.src).forEach((n) => defined.add(n));
        const missing = [];
        for (const f of FRAGMENTS) {
            for (const call of thisCalls(f.src)) {
                if (!call.name.startsWith('_')) continue;
                if (!defined.has(call.name)) missing.push(`${f.name}:${call.line} this.${call.name}()`);
            }
        }
        expect(missing, `undefined members called:\n  ${missing.join('\n  ')}`).toEqual([]);
    });

    it('regression: terminal.js composition-cleanup path reaches a delegated _syncInputMode', () => {
        const kb = FRAGMENTS.find((f) => f.name === 'keyboard.js');
        const term = FRAGMENTS.find((f) => f.name === 'terminal.js');
        expect(term.src).toMatch(/this\._syncInputMode\(textarea\)/);
        expect(kb.src).toMatch(/_syncInputMode\(textarea\)\s*\{\s*this\._kb\?\._syncInputMode\(textarea\)/);
    });
});
