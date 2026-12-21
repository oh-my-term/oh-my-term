import { describe, it, expect } from 'vitest';
import { terminal } from './helpers/terminal.js';

const ANSI_KEYS = [
    'black', 'red', 'green', 'yellow', 'blue', 'magenta', 'cyan', 'white',
    'brightBlack', 'brightRed', 'brightGreen', 'brightYellow', 'brightBlue',
    'brightMagenta', 'brightCyan', 'brightWhite',
];

const themes = [terminal._terminalThemeDark(), terminal._terminalThemeLight()];

function makeOptions({ contrastRatio = 4.5 } = {}) {
    return terminal._terminalOptions.call({
        _readFontSettings: () => ({ fontFamily: 'monospace', fontSize: 14 }),
        _activeTerminalTheme: terminal._terminalThemeDark,
        _terminalContrastRatio: () => contrastRatio,
        _shellInfo: null,
        isMobile: false,
    });
}

function rgb(hex) {
    return [1, 3, 5].map(index => parseInt(hex.slice(index, index + 2), 16));
}

function relativeLuminance(channels) {
    return channels
        .map(channel => channel / 255)
        .map(channel => channel <= 0.03928
            ? channel / 12.92
            : ((channel + 0.055) / 1.055) ** 2.4)
        .reduce((sum, channel, index) => sum + channel * [0.2126, 0.7152, 0.0722][index], 0);
}

function contrastRatio(foreground, background) {
    const fgLuminance = relativeLuminance(rgb(foreground));
    const bgLuminance = relativeLuminance(rgb(background));
    return (Math.max(fgLuminance, bgLuminance) + 0.05)
        / (Math.min(fgLuminance, bgLuminance) + 0.05);
}

function blend(foreground, background, opacity) {
    return foreground.map((channel, index) =>
        Math.round(background[index] + (channel - background[index]) * opacity));
}

describe('terminal theme contrast', () => {
    it('keeps default and named ANSI foregrounds at WCAG AA contrast', () => {
        for (const theme of themes) {
            expect(contrastRatio(theme.foreground, theme.background)).toBeGreaterThanOrEqual(4.5);
            for (const key of ANSI_KEYS) {
                expect(
                    contrastRatio(theme[key], theme.background),
                    `${key} in ${theme.background}`,
                ).toBeGreaterThanOrEqual(4.5);
            }
        }
    });

    it('keeps xterm dim text distinguishable after its 50% foreground blend', () => {
        for (const theme of themes) {
            const background = rgb(theme.background);
            for (const key of ['foreground', ...ANSI_KEYS]) {
                const dimmed = blend(rgb(theme[key]), background, 0.5);
                const dimmedHex = '#' + dimmed
                    .map(channel => channel.toString(16).padStart(2, '0'))
                    .join('');
                // xterm intentionally halves dim contrast. 2.5:1 keeps the
                // muted CLI status/help rows readable without pretending
                // that the dim treatment is normal body text.
                expect(
                    contrastRatio(dimmedHex, theme.background),
                    `${key} in ${theme.background}`,
                ).toBeGreaterThanOrEqual(2.5);
            }
        }
    });

    it('uses an explicit selection foreground that survives xterm selection blending', () => {
        for (const theme of themes) {
            expect(theme.selectionForeground).toBeTruthy();
            expect(
                contrastRatio(theme.selectionForeground, theme.selectionBackground),
                `selection in ${theme.background}`,
            ).toBeGreaterThanOrEqual(4.5);
        }
    });

    it('per-cell contrast correction rides the settings toggle (default faithful)', () => {
        // 2026-10-06: minimumContrastRatio 4.5 rewrote truecolor design
        // colours (claude's dark purples lit up "strange purple" on the
        // dark theme). Faithful rendering is now the default; the boost is
        // the colour-scheme toggle (see terminal_contrast_boost.test.js).
        expect(makeOptions({ contrastRatio: 1 }).minimumContrastRatio).toBe(1);
        expect(makeOptions({ contrastRatio: 4.5 }).minimumContrastRatio).toBe(4.5);
        // extendedAnsi would replace the same palette used for ANSI
        // backgrounds. Keep 256-colour background attributes supplied by a
        // TUI intact; xterm performs foreground correction per cell instead.
        expect(makeOptions().theme).not.toHaveProperty('extendedAnsi');
    });
});
