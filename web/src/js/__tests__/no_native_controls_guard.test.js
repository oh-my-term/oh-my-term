import { describe, it, expect } from 'vitest';
import fs from 'node:fs';
import path from 'node:path';

const WEB_SRC = path.resolve(__dirname, '../..');
const read = (rel) => fs.readFileSync(path.join(WEB_SRC, rel), 'utf8');

describe('AGENTS.md UI guard — no raw native controls or unstyled submenus', () => {
    it('styles.css provides themed appearance:none baseline for inputs, textareas, number spinners, checkbox, radio, range, and select', () => {
        const css = read('styles.css');
        expect(css).toMatch(/:where\(\s*input:not\(\[type="checkbox"\]\)[\s\S]*?textarea:not\(\[hidden\]\)\s*\)\s*\{[^}]*appearance:\s*none[^}]*border:\s*1px solid var\(--omt-border\)/s);
        expect(css).toMatch(/input\[type="number"\][^{]*::-webkit-inner-spin-button[^{]*\{[^}]*-webkit-appearance:\s*none/s);
        expect(css).toMatch(/input\[type="checkbox"\][^{]*\{[^}]*appearance:\s*none/s);
        expect(css).toMatch(/input\[type="radio"\][^{]*\{[^}]*appearance:\s*none/s);
        expect(css).toMatch(/input\[type="range"\][^{]*\{[^}]*appearance:\s*none/s);
        expect(css).toMatch(/select:not\(\[hidden\]\)\s*\{[^}]*appearance:\s*none/s);
        expect(css).toMatch(/button\.ctx-item\s*\{[^}]*border:\s*0[^}]*background:\s*transparent/s);
    });

    it('all HTML and JS files in web/src have no unenhanced <select> without omt-dd class', () => {
        const walk = (dir, out = []) => {
            for (const ent of fs.readdirSync(dir, { withFileTypes: true })) {
                const p = path.join(dir, ent.name);
                if (ent.isDirectory()) {
                    if (ent.name === '__tests__' || ent.name === 'vendor') continue;
                    walk(p, out);
                } else if (/\.(html|js|mjs)$/.test(ent.name) && ent.name !== 'proto_gen.js') {
                    out.push(p);
                }
            }
            return out;
        };
        let totalSelects = 0;
        for (const file of walk(WEB_SRC)) {
            const rel = path.relative(WEB_SRC, file);
            const cleaned = fs.readFileSync(file, 'utf8').replace(/<!--[\s\S]*?-->|\/\*[\s\S]*?\*\//g, (m) => m.replace(/[^\n]/g, ' '));
            const lines = cleaned.split('\n');
            lines.forEach((line, idx) => {
                const t = line.trim();
                if (t.startsWith('//') || t.startsWith('*')) return;
                const code = line.replace(/\/\/.*$/, '');
                for (const m of code.matchAll(/<select\b[^>]*>/gi)) {
                    totalSelects += 1;
                    expect(m[0], `Unenhanced native <select> in ${rel}:${idx + 1}: ${m[0]}`).toMatch(/\bomt-dd\b/);
                }
                if (/createElement\(\s*['"]select['"]\s*\)/.test(code)) {
                    totalSelects += 1;
                    const snippet = lines.slice(idx, idx + 10).join('\n');
                    expect(snippet, `createElement('select') missing omt-dd in ${rel}:${idx + 1}`).toMatch(/\bomt-dd\b/);
                }
            });
        }
        expect(totalSelects).toBeGreaterThan(0);
    });

    it('context submenus use .ctx-submenu instead of mismatched .omt-dd-menu', () => {
        const sessionsJs = read('js/sessions.js');
        expect(sessionsJs).toContain("menu.className = 'ctx-submenu ctx-agent-submenu'");
        expect(sessionsJs).toContain("menu.className = 'ctx-submenu session-color-menu'");
        expect(sessionsJs).not.toMatch(/omt-dd-menu\s+ctx-agent-submenu/);
        expect(sessionsJs).not.toMatch(/omt-dd-menu\s+session-color-menu/);
    });

    it('new session kind tabs only offer Terminal and Agent without Files tab or (ACP) suffix', () => {
        const html = read('body.html');
        expect(html).not.toMatch(/data-session-kind="files"/);
        expect(html).not.toMatch(/>Agent \(ACP\)</);
        const i18n = read('js/i18n.js');
        expect(i18n).toMatch(/new_session_kind_acp:\s*\{\s*en:\s*'Agent',\s*zh:\s*'Agent'\s*\}/);
    });

    it('all session and device context menu items have icon definitions', () => {
        const html = read('body.html');
        expect(html).toContain('data-icon="ctx-new-agent-submenu"');
        expect(html).toContain('<template id="deviceContextIcons">');
        for (const act of [
            'ctx-device-trust',
            'ctx-device-new-session',
            'ctx-device-new-agent-submenu',
            'ctx-device-rename',
            'ctx-device-authorize',
            'ctx-device-move-to-group',
            'ctx-device-info',
            'ctx-device-settings',
            'ctx-device-resume',
            'ctx-device-revoke',
            'ctx-device-delete',
        ]) {
            expect(html, `Missing device context icon for ${act}`).toContain(`data-icon="${act}"`);
        }
    });
});
