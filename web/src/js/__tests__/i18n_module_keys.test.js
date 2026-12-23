import { describe, it, expect } from 'vitest';
import { readFileSync } from 'fs';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';
import { OMT_I18N_DICTIONARIES } from '../i18n.js';

const __dirname = dirname(fileURLToPath(import.meta.url));

// Fragments whose `_xxxT` wrappers resolve through the shared central
// dictionary (omtModuleT in i18n.js). Every key they request must exist
// there, otherwise the degraded (non-app-i18n) path would echo the raw key.
const FRAGMENTS = [
    'files.js',
    'files_panel.js',
    'devices.js',
    'sessions.js',
    'sidebar.js',
    'terminal.js',
    'keyboard.js',
    'soft_keyboard.js',
    'e2e.js',
    'help.js',
    'settings.js',
    'backup.js',
    'agent_panel.js',
    'peers.js',
];

// `this.t('key')` (TerminalApp's real translator) is scanned everywhere so
// fragments like e2e.js/agent_panel.js that call it directly — instead of
// through a `_xxxT` wrapper — cannot regress to raw keys either.
const WRAPPER_NAMES = [
    '_fileT', '_fileTHtml',
    '_deviceT',
    '_sessionT', '_sessionTHtml',
    '_sidebarT',
    '_terminalT', '_terminalTHtml',
    '_keyboardT', '_keyboardTHtml',
    '_e2eT',
    '_helpT', '_helpTHtml',
    '_agentT',
    '_peerT',
    't', 'tHtml',
];

function centralKeys() {
    const keys = new Set();
    Object.values(OMT_I18N_DICTIONARIES).forEach(group => {
        Object.keys(group || {}).forEach(k => keys.add(k));
    });
    return keys;
}

describe('module i18n fallback convergence', () => {
    it('every key requested through module translators exists in the central dictionary', () => {
        const central = centralKeys();
        const wrapperRe = new RegExp('this\\.(' + WRAPPER_NAMES.join('|') + ')\\(\\s*\'([a-z0-9_]+)\'', 'g');
        const missing = [];
        for (const name of FRAGMENTS) {
            const src = readFileSync(join(__dirname, '..', name), 'utf-8');
            for (const m of src.matchAll(wrapperRe)) {
                // Trailing-underscore literals are concatenation prefixes
                // (agent_panel.js `agent_strip_` + kind), not keys themselves.
                if (m[2].endsWith('_')) continue;
                if (!central.has(m[2])) missing.push(`${name}: ${m[1]}('${m[2]}')`);
            }
        }
        expect(missing).toEqual([]);
    });

    it('no fragment embeds its own i18n fallback dictionary anymore', () => {
        for (const name of FRAGMENTS) {
            const src = readFileSync(join(__dirname, '..', name), 'utf-8');
            // The old wrappers each declared `const fallback = { <key>: 'text', ... }`
            // with i18n keys. (Unrelated "fallback" uses elsewhere are fine.)
            const i18nDict = /const fallback = \{\s*(?:[a-z0-9_]+:\s*['"`][^'"`]*['"`],?\s*)+\};/;
            expect(src, name).not.toMatch(i18nDict);
        }
    });

    it('assembled runtime exposes the shared module translators on window.__omtI18n', () => {
        const terminalHtml = readFileSync(join(__dirname, '..', '..', '..', 'static', 'terminal.html'), 'utf-8');
        // Whitespace-tolerant: make assemble minifies the assembled page
        // (spaces collapse, shorthand property lists stay intact).
        expect(terminalHtml).toMatch(/omtModuleT\(this,\s*key,\s*vars\)/);
        expect(terminalHtml).toMatch(
            /window\.__omtI18n\s*=\s*\{\s*createOmtI18n,\s*escapeHtml,\s*OMT_I18N_DICTIONARIES,\s*omtFallbackT,\s*omtModuleT,\s*omtModuleTHtml\s*\}/,
        );
    });
});
