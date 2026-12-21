import { describe, it, expect } from 'vitest';
import fs from 'node:fs';
import path from 'node:path';

const WEB_SRC = path.resolve(__dirname, '../..');
const read = (rel) => fs.readFileSync(path.join(WEB_SRC, rel), 'utf8');

describe('AGENTS.md UI guard — no raw native controls or unstyled submenus', () => {
    it('styles.css provides themed appearance:none baseline for checkbox, radio, range, and select', () => {
        const css = read('styles.css');
        expect(css).toMatch(/input\[type="checkbox"\][^{]*\{[^}]*appearance:\s*none/s);
        expect(css).toMatch(/input\[type="radio"\][^{]*\{[^}]*appearance:\s*none/s);
        expect(css).toMatch(/input\[type="range"\][^{]*\{[^}]*appearance:\s*none/s);
        expect(css).toMatch(/select:not\(\[hidden\]\)\s*\{[^}]*appearance:\s*none/s);
        expect(css).toMatch(/button\.ctx-item\s*\{[^}]*border:\s*0[^}]*background:\s*transparent/s);
    });

    it('body.html has no unenhanced <select> without omt-dd class', () => {
        const html = read('body.html').replace(/<!--[\s\S]*?-->/g, '');
        const selects = [...html.matchAll(/<select\b[^>]*>/gi)].map(m => m[0]);
        expect(selects.length).toBeGreaterThan(0);
        for (const tag of selects) {
            expect(tag, `Unenhanced native <select> in body.html: ${tag}`).toMatch(/\bclass="[^"]*\bomt-dd\b/);
        }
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
