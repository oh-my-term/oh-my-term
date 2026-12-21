// Assemble-integrity guard (#232 codex round-2): every export of
// paste_file.js must appear in the Makefile's window.__omtPasteFile list.
// The assembled terminal.html has no module system — a missing name here is
// a runtime TypeError inside the paste dialog that vitest cannot see (its
// harness imports the module directly).
import { describe, it, expect } from 'vitest';
import { readFileSync } from 'fs';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';
import * as pasteFile from '../paste_file.js';

const __dirname = dirname(fileURLToPath(import.meta.url));

describe('window.__omtPasteFile export list', () => {
    it('covers every paste_file.js export', () => {
        const makefile = readFileSync(join(__dirname, '..', '..', '..', '..', 'Makefile'), 'utf-8');
        const m = makefile.match(/window\.__omtPasteFile = \{([^}]+)\}/);
        expect(m, 'Makefile must define window.__omtPasteFile').toBeTruthy();
        const listed = new Set(m[1].split(',').map((s) => s.trim()).filter(Boolean));
        const exported = Object.keys(pasteFile).filter((k) => pasteFile[k] instanceof Function);
        for (const name of exported) {
            expect(listed.has(name), `export '${name}' missing from the Makefile window.__omtPasteFile list`).toBe(true);
        }
    });
});
