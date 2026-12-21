import { describe, it, expect } from 'vitest';
import { readFileSync } from 'fs';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const e2eSrc = readFileSync(join(__dirname, '..', 'e2e.js'), 'utf-8');

describe('_knownHostsCheck re-attaches session after bootstrap verify (spec item #4)', () => {
    it('captures currentSessionId before showing the bootstrap tofu modal', () => {
        const fn = e2eSrc.indexOf('_knownHostsCheck(');
        expect(fn).toBeGreaterThan(-1);
        const firstSeenIdx = e2eSrc.indexOf("decision.action === 'first_seen'", fn);
        expect(firstSeenIdx).toBeGreaterThan(-1);
        // End of the first_seen block — right before the `action === 'changed'` branch.
        const endIdx = e2eSrc.indexOf("// action === 'changed'", firstSeenIdx);
        expect(endIdx).toBeGreaterThan(firstSeenIdx);
        const block = e2eSrc.slice(firstSeenIdx, endIdx);
        // Must capture the sid at prompt-time — const/let binding whose
        // initializer reads this.currentSessionId.
        expect(block).toMatch(/(?:const|let)\s+\w+\s*=\s*this\.currentSessionId/);
    });

    it('reattaches only through a same-session guard after successful verify', () => {
        const firstSeenIdx = e2eSrc.indexOf("decision.action === 'first_seen'");
        const successIdx = e2eSrc.indexOf("result === true || result === 'skipped'", firstSeenIdx);
        expect(successIdx).toBeGreaterThan(-1);
        const endIdx = e2eSrc.indexOf("return true;", successIdx);
        expect(endIdx).toBeGreaterThan(successIdx);
        const block = e2eSrc.slice(successIdx, endIdx);
        expect(block).toMatch(/this\.currentSessionId/);
        expect(block).toMatch(/connectTerminal\(/);
    });
});
