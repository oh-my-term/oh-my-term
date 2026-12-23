// @vitest-environment jsdom
import { describe, it, expect, vi } from 'vitest';
import { readFileSync } from 'node:fs';
import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import { dirname, resolve } from 'node:path';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '../../../..') + '/';
const css = readFileSync(root + 'web/src/styles.css', 'utf8');
const sidebar = readFileSync(root + 'web/src/js/sidebar.js', 'utf8');
function contrast(a, b) {
    const luminance = hex => {
        const rgb = hex.match(/\w\w/g).map(v => parseInt(v, 16) / 255)
            .map(v => v <= .04045 ? v / 12.92 : ((v + .055) / 1.055) ** 2.4);
        return rgb[0] * .2126 + rgb[1] * .7152 + rgb[2] * .0722;
    };
    const values = [luminance(a), luminance(b)].sort((x, y) => y - x);
    return (values[0] + .05) / (values[1] + .05);
}
describe('shared omta UI foundation', () => {
    it('applies shared light and dark colors to the assembled profile-switcher page without legacy beige hex', () => {
        const html = readFileSync(root + 'web/static/profile-switcher.html', 'utf8');
        const src = readFileSync(root + 'web/src/profile-switcher.html', 'utf8');
        const page = new DOMParser().parseFromString(html, 'text/html');
        expect(page.querySelector('#omt-ui-foundation')).not.toBeNull();
        expect(page.querySelector('#omt-color-theme')).not.toBeNull();
        expect(src).not.toContain('#17140f');
        expect(src).not.toContain('#f7f0dc');
        expect(src).not.toContain("zh: 'Profile'");
        expect(src).not.toContain("zh: '服务器'");
        // Every account / direct device (including the legacy default) must expose Delete.
        expect(src).not.toContain('if (!profile.is_builtin)');
    });

    it('applies shared light and dark colors to the assembled native SSH credentials page', () => {
        const html = readFileSync(root + 'web/static/native-ssh-creds.html', 'utf8');
        const page = new DOMParser().parseFromString(html, 'text/html');
        expect(page.querySelector('#omt-ui-foundation')).not.toBeNull();
        const runtime = page.querySelector('#omt-color-theme');
        expect(runtime).not.toBeNull();
        const saved = localStorage.getItem('theme');
        try {
            localStorage.setItem('theme', 'light');
            new Function('window', 'document', 'localStorage', 'Event', runtime.textContent)(window, page, localStorage, Event);
            expect(page.body.classList.contains('theme-light')).toBe(true);
            const lightBg = page.body.style.getPropertyValue('--omt-bg');
            localStorage.setItem('theme', 'dark');
            window.__omtTheme.apply();
            expect(page.body.classList.contains('theme-light')).toBe(false);
            expect(page.body.style.getPropertyValue('--omt-bg')).not.toBe(lightBg);
            expect(readFileSync(root + 'web/src/native-ssh-creds.html', 'utf8')).not.toContain('--omt-bg:');
        } finally {
            if (saved === null) localStorage.removeItem('theme');
            else localStorage.setItem('theme', saved);
        }
    });

    it('keeps hidden actions out of the layout until explicitly revealed', () => {
        const style = document.createElement('style');
        style.textContent = css.slice(0, css.indexOf('/* OMT_UI_FOUNDATION_END */'));
        document.head.appendChild(style);
        try {
            document.body.innerHTML = '<div hidden style="display:flex"><button>Approve</button></div>';
            const actions = document.body.firstElementChild;
            expect(getComputedStyle(actions).display).toBe('none');
            actions.hidden = false;
            expect(getComputedStyle(actions).display).toBe('flex');
        } finally { style.remove(); }
    });
    it('keeps normal, muted and accent text readable in both themes', () => {
        for (const selector of [':root', 'body.theme-light']) {
            const block = css.slice(css.indexOf(selector + ' {')).split('}')[0];
            const tokens = Object.fromEntries([...block.matchAll(/--omt-([\w-]+):\s*#([a-f0-9]{6});/g)].map(m => [m[1], m[2]]));
            for (const bg of ['bg', 'surface', 'surface-raised']) {
                for (const fg of ['text', 'muted', 'subtle', 'accent']) {
                    expect(contrast(tokens[fg], tokens[bg]), `${selector}: ${fg}/${bg}`).toBeGreaterThanOrEqual(4.5);
                }
            }
            expect(contrast(tokens['accent-ink'], tokens.accent)).toBeGreaterThanOrEqual(4.5);
        }
    });
    it('uses the accent ink, not literal white, for text on accent fills', () => {
        // Dark-theme --omt-accent is a light mint: white on it is about 1.6:1.
        const white = /(?:^|[;\s])color:\s*(?:#fff(?:fff)?|white)\b/i;
        const offenders = [...css.matchAll(/([^{}]+)\{([^{}]*)\}/g)]
            .filter(m => /background(?:-color)?:\s*var\(--omt-accent\)/.test(m[2]) && white.test(m[2]))
            .map(m => m[1].trim());
        expect(offenders).toEqual([]);
        // The file-list checkmark sets its ink on the base rule and the fill on .is-checked.
        const check = css.slice(css.indexOf('.fi-check {')).split('}')[0];
        expect(check).toContain('color: var(--omt-accent-ink)');
    });
    it('embeds standalone styles once before overrides without external requests', () => {
        const script = `import importlib.util
spec = importlib.util.spec_from_file_location('foundation', 'scripts/inject-ui-foundation.py')
m = importlib.util.module_from_spec(spec)
spec.loader.exec_module(m)
page = '<title>Setup</title><style>main { padding: 1rem; }</style><main>Confirm</main>'
first = m.inject(page, ':root { --omt-bg: #000; }')
assert m.inject(first, ':root { --omt-bg: #000; }') == first
assert first.count('id="omt-ui-foundation"') == 1
assert first.index('omt-ui-foundation') < first.index('main {')
assert '<main>Confirm</main>' in first
assert '<link' not in first
`;
        expect(() => execFileSync('python3', ['-c', script], { cwd: root })).not.toThrow();
    });
    it('boots saved colors before visible content in every omta entry', () => {
        const script = `import importlib.util
from pathlib import Path
from tempfile import TemporaryDirectory
spec = importlib.util.spec_from_file_location('foundation', 'scripts/inject-ui-foundation.py')
m = importlib.util.module_from_spec(spec)
spec.loader.exec_module(m)
with TemporaryDirectory() as tmp:
    m.ROOT = Path(tmp)
    (m.ROOT / 'web/src/js').mkdir(parents=True)
    (m.ROOT / 'web/static').mkdir(parents=True)
    m.CSS = m.ROOT / 'web/src/styles.css'
    m.CSS.write_text('/* OMT_UI_FOUNDATION_START */ :root {} /* OMT_UI_FOUNDATION_END */')
    (m.ROOT / 'web/src/js/color_theme.js').write_text('window.__omtTheme = {};')
    # issue #16 W4-06: the same injector installs the Trusted Types policies.
    (m.ROOT / 'web/src/js/trusted.js').write_text('export function installTrustedTypes() {}')
    for name in m.PAGES:
        (m.ROOT / 'web/static' / (name + '.html')).write_text('<html><head><title>Theme</title></head><body><main>Ready</main></body></html>')
    m.main()
    first = {name: (m.ROOT / 'web/static' / (name + '.html')).read_text() for name in m.PAGES}
    m.main()
    for name, html in first.items():
        assert (m.ROOT / 'web/static' / (name + '.html')).read_text() == html
        assert html.count('id="omt-color-theme"') == 1
        assert html.count('id="omt-trusted-types"') == 1
        assert html.index('<body>') < html.index('id="omt-color-theme"') < html.index('<main>')
        assert html.index('id="omt-trusted-types"') < html.index('<main>')
        assert 'window.__omtTheme = {};' in html
        assert 'installTrustedTypes()' in html
`;
        expect(() => execFileSync('python3', ['-c', script], { cwd: root })).not.toThrow();
    });
    it('theme changes preserve labels, update xterm and use accessible local icons', () => {
        document.body.innerHTML = '<span id="themeLabel"></span><span id="themeIcon"></span>';
        const app = new Function(`return new class { ${sidebar} }`)();
        app._sidebarT = key => key;
        let applied = 0;
        app.applyTerminalTheme = () => applied++;
        for (const theme of ['dark', 'light']) {
            localStorage.setItem('theme', theme);
            app.applyTheme();
            expect(document.body.classList.contains('theme-light')).toBe(theme === 'light');
            expect(document.querySelector('#themeLabel').textContent).toBe('theme_' + theme);
            expect(document.querySelector('#themeIcon svg').getAttribute('aria-hidden')).toBe('true');
        }
        expect(applied).toBe(2);
        localStorage.removeItem('theme');
    });
    it('header actions can be reached and activated with a keyboard', () => {
        document.body.innerHTML = readFileSync(root + 'web/src/body.html', 'utf8');
        for (const control of document.querySelectorAll('#headerMenu [data-act]')) {
            expect(control.tagName).toBe('BUTTON');
            expect(control.type).toBe('button');
        }
    });
});

describe('settings navigation ownership', () => {
    function navigationApp() {
        document.body.innerHTML = readFileSync(root + 'web/src/body.html', 'utf8');
        const settings = readFileSync(root + 'web/src/js/settings.js', 'utf8');
        const app = new Function(`return new class { ${settings} }`)();
        app.escHtml = value => String(value);
        app.escAttr = app.escHtml;
        app._readFontSettings = () => ({ fontFamily: 'monospace', fontSize: 14 });
        app._settingsActive = true;
        app.showConfirm = vi.fn(async () => false);
        return app;
    }

    it('keeps the edited page on cancel and leaves only after explicit discard', async () => {
        const app = navigationApp();
        app.settingsTab('terminal');
        document.getElementById('termFontSize').value = '18';
        await app.settingsTab('language');
        expect(app._settingsTab).toBe('terminal');
        expect(document.getElementById('termFontSize').value).toBe('18');
        app.showConfirm.mockResolvedValueOnce(true);
        await app.settingsTab('language');
        expect(app._settingsTab).toBe('language');
        expect(document.querySelector('#settingsNav [data-tab="language"]').getAttribute('aria-current')).toBe('page');
    });

    it('does not ask to discard edits after saving terminal settings', async () => {
        const app = navigationApp();
        app._writeFontSettings = vi.fn();
        app.settingsTab('terminal');
        document.getElementById('termFontSize').value = '18';
        app._terminalSettingsSave();
        await app.settingsTab('language');
        expect(app._writeFontSettings).toHaveBeenCalledWith({ fontFamily: 'monospace', fontSize: 18 });
        expect(app.showConfirm).not.toHaveBeenCalled();
        expect(app._settingsTab).toBe('language');
    });

    it('supports arrow navigation and Escape in the mobile section picker', () => {
        const app = navigationApp();
        app.settingsTab('terminal');
        app.toggleSettingsMobileMenu();
        const menu = document.getElementById('settingsMobileMenu');
        // 初始焦点给搜索框（delta#5：正向 Tab 可达性——它在所有选项之前）；
        // 选项导航从 menuitem 上起测（jsdom 不模拟 Tab 的默认焦点转移）。
        expect(document.activeElement.className).toContain('settings-search-input');
        menu.querySelector('button[data-tab="terminal"]').focus();
        menu.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true }));
        // Session (new-session defaults), Soft keyboard and Color scheme sit
        // between Terminal and Shortcuts.
        expect(document.activeElement.dataset.tab).toBe('session');
        menu.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
        expect(menu.hidden).toBe(true);
        expect(document.activeElement.id).toBe('settingsMobileTrigger');
    });

    it.each(['Profile', 'Linked', 'Trusted'])('ignores stale %s responses and errors after navigating away', async name => {
        const settings = readFileSync(root + 'web/src/js/settings.js', 'utf8');
        for (const reject of [false, true]) {
            document.body.innerHTML = '<div id="settingsContent"></div>';
            const app = new Function(`return new class { ${settings} }`)();
            app._identityRenderToken = 1;
            app.tHtml = value => value;
            let finish;
            const pending = new Promise((resolve, fail) => { finish = reject ? fail : resolve; });
            app.api = () => pending;
            app._fetch = () => pending.then(() => ({ json: async () => ({ providers: [] }) }));
            const el = document.getElementById('settingsContent');
            const render = app['_render' + name + 'Settings'](el);
            app._identityRenderToken++;
            el.textContent = 'Terminal settings';
            finish(reject ? new Error('late request') : []);
            await render;
            expect(el.textContent).toBe('Terminal settings');
        }
    });
});
