// @vitest-environment jsdom
import { describe, it, expect, beforeEach } from 'vitest';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const WEB_SRC = path.resolve(__dirname, '../..');

function extractMethod(fileRel, name) {
    const src = fs.readFileSync(path.join(WEB_SRC, fileRel), 'utf8');
    const re = new RegExp(`(?:async\\s+)?${name}\\s*\\([^)]*\\)\\s*\\{`);
    const m = re.exec(src);
    if (!m) throw new Error(`method ${name} not found in ${fileRel}`);
    let i = m.index + m[0].length - 1;
    let depth = 0;
    let inStr = null;
    let esc = false;
    for (; i < src.length; i++) {
        const ch = src[i];
        if (esc) { esc = false; continue; }
        if (inStr) {
            if (ch === '\\') { esc = true; continue; }
            if (ch === inStr) inStr = null;
            continue;
        }
        if (ch === '\'' || ch === '"' || ch === '`') { inStr = ch; continue; }
        if (ch === '{') depth++;
        else if (ch === '}') {
            depth--;
            if (depth === 0) {
                const body = src.slice(m.index, i + 1);
                return new Function(`return ({ ${body} }).${name};`)();
            }
        }
    }
    throw new Error(`unterminated method ${name} in ${fileRel}`);
}

describe('v5.4.0 polish contracts', () => {
    beforeEach(() => {
        localStorage.clear();
        document.body.innerHTML = '';
    });

    it('keeps recent session order stable across account additions and never promotes newly seen remote sessions', () => {
        const ctx = {
            _shellInfo: { workspace_first: true },
            _splitLayoutKey: () => 'omt_split_layout:["local","workspace"]',
            _sessionSearchableText: (s) => String(s.name || '').toLowerCase(),
            _sessionT: (k) => k,
        };
        ctx._recentSessionKey = extractMethod('js/sessions.js', '_recentSessionKey');
        ctx._loadRecentSessionOrder = extractMethod('js/sessions.js', '_loadRecentSessionOrder');
        ctx._loadSessionFirstSeenOrder = extractMethod('js/sessions.js', '_loadSessionFirstSeenOrder');
        ctx._noteSessionFirstSeen = extractMethod('js/sessions.js', '_noteSessionFirstSeen');
        ctx._noteRecentSessionUse = extractMethod('js/sessions.js', '_noteRecentSessionUse');
        ctx._recentSessionRows = extractMethod('js/sessions.js', '_recentSessionRows');

        // Seed legacy scoped key before adding an account
        localStorage.setItem('omt_session_recent:omt_split_layout:["local","workspace"]', JSON.stringify(['local-2', 'local-1']));
        ctx._noteSessionFirstSeen([{ id: 'local-1' }, { id: 'local-2' }, { id: 'local-3' }]);

        // Simulate adding a new account (changes _splitLayoutKey and introduces brand-new remote sessions)
        ctx._splitLayoutKey = () => 'omt_split_layout:["https://omts.example",42]';
        ctx._noteSessionFirstSeen([{ id: 'acct2-new-a' }, { id: 'acct2-new-b' }]);

        const sorted = ctx._recentSessionRows([
            { id: 'acct2-new-a', name: 'A' },
            { id: 'local-3', name: 'L3' },
            { id: 'local-1', name: 'L1' },
            { id: 'acct2-new-b', name: 'B' },
            { id: 'local-2', name: 'L2' },
        ], '');
        expect(sorted.map(s => s.id)).toEqual([
            'local-2',
            'local-1',
            'local-3',
            'acct2-new-a',
            'acct2-new-b',
        ]);
    });

    it('clamps submenus inside narrow mobile viewports', () => {
        const positionSubmenu = extractMethod('js/sessions.js', '_positionSubmenu');
        const menu = document.createElement('div');
        document.body.appendChild(menu);
        Object.defineProperty(window, 'innerWidth', { value: 360, configurable: true });
        Object.defineProperty(window, 'innerHeight', { value: 640, configurable: true });
        menu.getBoundingClientRect = () => ({ width: 220, height: 180, left: 0, top: 0, right: 220, bottom: 180 });
        positionSubmenu.call({}, menu, { left: 160, right: 340, top: 520, bottom: 600 });
        const left = parseInt(menu.style.left, 10);
        const top = parseInt(menu.style.top, 10);
        expect(left).toBeGreaterThanOrEqual(8);
        expect(left + 220).toBeLessThanOrEqual(360 - 8);
        expect(top).toBeGreaterThanOrEqual(8);
        expect(top + 180).toBeLessThanOrEqual(640 - 8);
    });

    it('collapses long install commands inline and copies full command without toggle label', async () => {
        const el = document.createElement('code');
        el.id = 'setupLinuxCmd';
        document.body.appendChild(el);
        const btn = document.createElement('button');
        btn.textContent = 'Copy';
        let copied = '';
        Object.defineProperty(navigator, 'clipboard', {
            value: { writeText: async (text) => { copied = text; } },
            configurable: true,
        });
        const ctx = { t: (k) => ({ install_cmd_expand: 'Expand', install_cmd_collapse: 'Collapse', copied: 'Copied' }[k] || k) };
        ctx._setInstallCmdBox = extractMethod('js/dialog.js', '_setInstallCmdBox');
        ctx._toggleInstallCmdCollapse = extractMethod('js/dialog.js', '_toggleInstallCmdCollapse');
        ctx._renderInstallCmdBox = extractMethod('js/dialog.js', '_renderInstallCmdBox');
        ctx.copyInstallCmd = extractMethod('js/dialog.js', 'copyInstallCmd');

        const fullCmd = 'curl -fsSL https://example.com/install-v3.sh | OMT_SETUP_TOKEN=tok123 OMT_SERVER_URL=https://example.com OMT_AUTHORIZED_PUBKEY=ssh-ed25519_AAAAC3NzaC1lZDI1NTE5 bash';
        ctx._setInstallCmdBox('setupLinuxCmd', fullCmd);
        expect(el.dataset.expanded).toBe('0');
        expect(el.querySelector('.setup-cmd-inline-toggle')?.textContent).toBe('Expand');
        expect(el.querySelector('.setup-cmd-tail')?.hidden).toBe(true);
        expect(el.querySelector('.setup-cmd-ellipsis')?.hidden).toBe(false);

        ctx.copyInstallCmd('setupLinuxCmd', btn);
        await Promise.resolve();
        expect(copied).toBe(fullCmd);

        ctx._toggleInstallCmdCollapse('setupLinuxCmd');
        expect(el.dataset.expanded).toBe('1');
        expect(el.querySelector('.setup-cmd-inline-toggle')?.textContent).toBe('Collapse');
        expect(el.querySelector('.setup-cmd-tail')?.hidden).toBe(false);
        expect(el.querySelector('.setup-cmd-ellipsis')?.hidden).toBe(true);
    });

    it('hides custom soft keyboard when active session is ACP', () => {
        const softKb = document.createElement('div');
        softKb.id = 'softKeyboard';
        softKb.style.display = 'block';
        const terminalView = document.createElement('div');
        terminalView.id = 'terminalView';
        document.body.append(softKb, terminalView);

        const updateKb = extractMethod('js/app.js', '_updateSoftKeyboardVisibility');
        const ctx = {
            isMobile: true,
            _hasTauriHost: false,
            _splitView: null,
            currentSessionId: 'dev1~acp-1',
            terminals: { 'dev1~acp-1': { isAcp: true } },
            _syncTerminalAreaGeometry() {},
            _syncMobileLandscapeHeader() {},
        };
        updateKb.call(ctx);
        expect(softKb.style.display).toBe('none');

        ctx.terminals['dev1~acp-1'].isAcp = false;
        updateKb.call(ctx);
        expect(softKb.style.display).toBe('block');
    });

    it('fixes narrow-screen New Session modal z-index and header IME lift CSS contract', () => {
        const css = fs.readFileSync(path.join(WEB_SRC, 'styles.css'), 'utf8');
        expect(css).toContain('body.omt-toolbar-bottom:not(.omt-split-active) .modal-overlay { z-index: 80; }');
        expect(css).toContain('body.omt-new-session-open.omt-toolbar-bottom #header { transform: none !important; }');
    });
});
