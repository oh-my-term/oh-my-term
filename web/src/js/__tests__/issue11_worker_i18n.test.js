import { describe, it, expect, afterEach } from 'vitest';
import { readFileSync } from 'node:fs';
import { resolve, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';
import { createRequire } from 'node:module';
const root = resolve(dirname(fileURLToPath(import.meta.url)), '../../../..');
const require = createRequire(import.meta.url);
const { BrowserWorker } = require('./helpers/node-browser-worker.cjs');
const read = (path) => readFileSync(resolve(root, path), 'utf8');
const full = new Function(read('web/src/js/i18n.js').replace(/^export\s+/gm, '') + '\nreturn OMT_I18N_DICTIONARIES;')();
const dictionary = Object.assign({}, ...Object.values(full));

describe('issue11 standalone worker and translations', () => {
    afterEach(() => { delete globalThis.Worker; delete globalThis.document; });
    it('runs the assembled pinned OPAQUE module in isolated workers, serialized with cleanup', async () => {
        const html = read('web/static/terminal.html');
        const source = html.match(/<script[^>]*id="omt-pake-source"[^>]*>([\s\S]*?)<\/script>/)[1];
        expect(html).toContain('type="text/plain"');
        globalThis.document = { getElementById: () => ({ textContent: source }) };
        let active = 0, peak = 0, stopped = 0;
        globalThis.Worker = class extends BrowserWorker {
            constructor(url) { super(url); peak = Math.max(peak, ++active); }
            terminate() { super.terminate(); active--; stopped++; }
        };
        const app = new Function(`class App { ${read('web/src/js/e2e.js')} } return new App();`)();
        // Responsiveness is asserted by thread ownership (peak === 1 means the
        // work ran off the main thread and was serialized), not by counting
        // main-thread timer ticks: a busy-wait inside _pakeClientStart would
        // still let accumulated ticks pass.
        const starts = await Promise.all([app._pakeClientStart('test-pass-1'), app._pakeClientStart('test-pass-2')]);
        expect(starts.every((result) => result.ke1.length > 0 && result.stateBlob.length > result.ke1.length)).toBe(true);
        expect(peak).toBe(1);
        expect(stopped).toBe(2);
        expect(active).toBe(0);
        expect(globalThis.__omtPakeLoad).toBeUndefined();
    });

    it('keeps both languages and dynamic native confirmation keys with substantial size reduction', () => {
        for (const page of ['index', 'onboarding', 'admin', 'trusted-devices', 'native-confirm', 'native-ssh-creds']) {
            const source = read(`web/src/${page}.html`);
            const html = read(`web/static/${page}.html`);
            const tokens = new Set(source.match(/[A-Za-z_][A-Za-z_0-9]*/g));
            const script = [...html.matchAll(/<script[^>]*>([\s\S]*?)<\/script>/g)].map((m) => m[1]).find((s) => s.includes('OMT_I18N_DICTIONARIES'));
            const win = {};
            new Function('window', script)(win);
            const pruned = Object.assign({}, ...Object.values(win.__omtI18n.OMT_I18N_DICTIONARIES));
            for (const [key, value] of Object.entries(dictionary)) {
                if (tokens.has(key) || (page === 'native-confirm' && /^(nc_|native_confirm_|settings_identity_import_)/.test(key)) || (page === 'native-ssh-creds' && key.startsWith('ssh_creds_'))) {
                    expect(pruned[key], `${page}: ${key}`).toEqual(value);
                }
            }
            expect(JSON.stringify(pruned).length).toBeLessThan(JSON.stringify(dictionary).length / 3);
        }
    });
});
