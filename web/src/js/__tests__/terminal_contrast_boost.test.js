// @vitest-environment jsdom
// Regression (2026-10-06): omta shipped xterm minimumContrastRatio 4.5, and
// the per-cell brightening rewrote claude's dark-purple truecolor design
// colours on the dark theme into a "strange purple" (the colour mode read as
// broken). The fix turns the boost OFF by default and moves it behind the
// colour-scheme toggle "contrast boost" (omt_terminal_contrast_boost).
import { describe, it, expect, beforeEach } from 'vitest';
import { readSource } from './helpers/source.js';

const terminalSrc = readSource('js/terminal.js');
const settingsSrc = readSource('js/settings.js');
const backupSrc = readSource('js/backup.js');

// terminal.js is a class fragment (indented methods, assembled into
// TerminalApp); wrap it into a class to drive the real methods.
function makeApp() {
    const TermApp = new Function('return class TermApp {' + terminalSrc + '\n}')();
    return new TermApp();
}

beforeEach(() => {
    localStorage.clear();
});

describe('minimumContrastRatio: default OFF, toggle opts in', () => {
    it('default (no stored key): ratio 1 — truecolor design colours render as-is', () => {
        const app = makeApp();
        expect(app._terminalContrastRatio()).toBe(1);
        expect(app._terminalOptions().minimumContrastRatio).toBe(1);
    });

    it("stored '1' opts into 4.5; any other value stays faithful", () => {
        localStorage.setItem('omt_terminal_contrast_boost', '1');
        const app = makeApp();
        expect(app._terminalContrastRatio()).toBe(4.5);
        expect(app._terminalOptions().minimumContrastRatio).toBe(4.5);

        localStorage.setItem('omt_terminal_contrast_boost', '0');
        expect(app._terminalContrastRatio()).toBe(1);
    });

    it('applyTerminalTheme pushes the ratio live to every open term', () => {
        const app = makeApp();
        const terms = [{ options: {} }, { options: {} }];
        app.terminals = { s1: { term: terms[0] }, s2: { term: terms[1] } };
        app.applyTerminalTheme();
        expect(terms.map(t => t.options.minimumContrastRatio)).toEqual([1, 1]);

        localStorage.setItem('omt_terminal_contrast_boost', '1');
        app.applyTerminalTheme();
        expect(terms.map(t => t.options.minimumContrastRatio)).toEqual([4.5, 4.5]);
        // theme palette rides the same push (existing behaviour kept)
        expect(terms[0].options.theme).toBeTruthy();
    });

    it('source contract: no hardcoded 4.5 left in the options table', () => {
        expect(terminalSrc).toContain('minimumContrastRatio: this._terminalContrastRatio()');
        expect(terminalSrc).not.toMatch(/minimumContrastRatio:\s*4\.5/);
        expect(terminalSrc).toContain("localStorage.getItem('omt_terminal_contrast_boost') === '1'");
    });
});

describe('colour-scheme toggle wiring', () => {
    it('settings renders the checkbox and applies live on change', () => {
        expect(settingsSrc).toContain('id="settThemeContrastBoost"');
        expect(settingsSrc).toContain("localStorage.setItem('omt_terminal_contrast_boost'");
        // The change handler must live-push via applyTerminalTheme, not
        // wait for a terminal rebuild.
        const handler = settingsSrc.match(
            /querySelector\('#settThemeContrastBoost'\)[\s\S]{0,400}?applyTerminalTheme/
        );
        expect(handler).toBeTruthy();
    });

    it('the key is registered in the backup appearance section', () => {
        expect(backupSrc).toContain("'omt_terminal_contrast_boost'");
    });
});
