// os_icons.js: the shared OS glyph helper consumed by the Devices tab rows
// and the new-session picker. Classification aliases, glyph wiring (sprite
// <use> reference, single-color currentColor), and the assembly contract.

import { readSource } from './helpers/source.js';
import { describe, expect, it, vi } from 'vitest';
import { readFileSync } from 'fs';
import { join } from 'path';

const __dirname = import.meta.dirname;
const osIconsSrc = readSource('js/os_icons.js');
const bodyHtml = readSource('body.html');
const makefile = readFileSync(join(__dirname, '..', '..', '..', '..', 'Makefile'), 'utf-8');
const dialogSrc = readSource('js/dialog.js');
const devicesSrc = readSource('js/devices.js');

function install() {
    const src = osIconsSrc.replace(/^export /gm, '');
    new Function(`${src}; globalThis.__icons = { omtOsKind, omtOsIconSvg };`)();
    return globalThis.__icons;
}

describe('omtOsKind', () => {
    const icons = install();
    const cases = [
        ['windows', 'windows'],
        ['Windows 11', 'windows'],
        ['win32', 'windows'],
        ['darwin', 'mac'],
        ['macOS 14.5', 'mac'],
        ['osx', 'mac'],
        ['linux', 'linux'],
        ['ubuntu-24.04', 'linux'],
        ['debian', 'linux'],
        ['', 'unknown'],
        [null, 'unknown'],
        ['sunos', 'unknown'],
        ['android windows-like', 'unknown'],
    ];
    for (const [input, expected] of cases) {
        it(`classifies ${JSON.stringify(input)} → ${expected}`, () => {
            expect(icons.omtOsKind(input)).toBe(expected);
        });
    }
});

describe('omtOsIconSvg', () => {
    const icons = install();

    it('emits a themed single-color wrapper referencing the sprite', () => {
        for (const kind of ['windows', 'mac', 'linux', 'unknown']) {
            const svg = icons.omtOsIconSvg(kind, 'label');
            expect(svg).toContain(`conn-os-icon conn-os-icon-${kind}`);
            expect(svg).toContain(`href="#omt-os-icon-${kind}"`);
            expect(svg).toContain('role="img"');
            expect(svg).toContain('aria-label="label"');
        }
    });

    it('falls back to the unknown glyph for unexpected kinds', () => {
        expect(icons.omtOsIconSvg('beos', '')).toContain('conn-os-icon-unknown');
    });

    it('never inlines a remote reference (CDN ban)', () => {
        for (const kind of ['windows', 'mac', 'linux', 'unknown']) {
            const svg = icons.omtOsIconSvg(kind, '');
            expect(svg).not.toMatch(/https?:\/\//);
            expect(svg).not.toMatch(/<script/i);
        }
    });
});

describe('sprite and assembly contract', () => {
    it('body.html defines one symbol per kind', () => {
        for (const kind of ['windows', 'mac', 'linux', 'unknown']) {
            expect(bodyHtml).toContain(`id="omt-os-icon-${kind}"`);
        }
    });

    it('the Makefile registers window.__omtOsIcons before the TerminalApp class', () => {
        expect(makefile).toContain('window.__omtOsIcons = { omtOsKind, omtOsIconSvg }');
        const helperPos = makefile.indexOf('os_icons.js');
        const classPos = makefile.indexOf('class TerminalApp');
        expect(helperPos).toBeGreaterThan(-1);
        expect(classPos).toBeGreaterThan(helperPos);
    });

    it('both consumers go through the helper (no duplicate glyph sources)', () => {
        expect(dialogSrc).toContain('__omtOsIcons');
        expect(devicesSrc).toContain('__omtOsIcons');
        expect(dialogSrc).not.toContain('tux-body');
    });
});
