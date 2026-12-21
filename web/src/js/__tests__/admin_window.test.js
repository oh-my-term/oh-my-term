// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { readSource } from './helpers/source.js';
import { openAdminWindow as bridgeOpenAdminWindow } from '../shell_bridge.js';

const bodyHtml = readSource('body.html');
const appSource = readSource('js/app.js');
const sidebarSource = readSource('js/sidebar.js');

function loadApp() {
    const src = `
        class App {
            constructor() {
                this._shellInfo = { contract_version: 1, platform: 'macos', desktop_shell: true };
            }
            _deducedPrefix() { return '/omt4280'; }
            closeMenu() {}
            ${sidebarSource}
        }
        return new App();
    `;
    return new Function(src)();
}

describe('admin window opening', () => {
    beforeEach(() => {
        document.body.innerHTML = '<div id="headerMenu"></div>';
        globalThis.window = globalThis;
    });

    it('routes the gear admin item through app.openAdminWindow', () => {
        expect(bodyHtml).toContain('data-act="open-admin-window"');
        expect(appSource).toContain("'open-admin-window': menuThen(() => this.openAdminWindow())");
    });

    it('shell mode: sidebar invokes the bridge with (win, info) only', async () => {
        const app = loadApp();
        const openAdminWindow = vi.fn(async () => undefined);
        window.__omtShellBridge = { openAdminWindow };
        window.open = vi.fn();

        await app.openAdminWindow();

        // omtn opens admin as a LOCAL window (omta-loader/admin.html); sidebar
        // passes no url/jwt — same origin shares localStorage.
        expect(openAdminWindow).toHaveBeenCalledWith(window, app._shellInfo);
        expect(window.open).not.toHaveBeenCalled();
    });

    it('shell_bridge forwards a url so older shells (<=3.45.3) still work', async () => {
        // Regression: omta 3.45.4 loads local admin.html (shell >= 3.45.4 ignores
        // the arg), but shells <= 3.45.3 require a url arg. Pass it for compat
        // so the gear → Admin menu is not a silent no-op on old shells.
        const invoke = vi.fn(async () => undefined);
        window.__OMT_SHELL_INVOKE__ = invoke;
        window.__OMT_SHELL__ = { contract_version: 5, desktop_shell: true };
        window.localStorage.setItem('omt_server_url', 'https://server.example/omt');
        try {
            await bridgeOpenAdminWindow(window);
        } finally {
            delete window.__OMT_SHELL_INVOKE__;
            delete window.__OMT_SHELL__;
        }
        expect(invoke).toHaveBeenCalledWith('open_admin_window', {
            url: 'https://server.example/omt/?page=admin',
        });
    });

    it('mobile shell (omtn-android) routes through invoke, not window.open', async () => {
        // Regression (omtn-android 3.45.7, issue: admin page blank): the gear →
        // Admin menu was a silent no-op because openAdminWindow only checked
        // desktop_shell. omtn-android advertises mobile_shell=true and no
        // desktop_shell, so the invoke branch was skipped and code fell through
        // to window.open('/?page=admin'), which the Android WebView swallows.
        // Must route mobile_shell through the native open_admin_window command.
        const invoke = vi.fn(async () => undefined);
        window.__OMT_SHELL_INVOKE__ = invoke;
        window.__OMT_SHELL__ = { contract_version: 5, mobile_shell: true };
        window.open = vi.fn();
        try {
            await bridgeOpenAdminWindow(window);
        } finally {
            delete window.__OMT_SHELL_INVOKE__;
            delete window.__OMT_SHELL__;
        }
        expect(invoke).toHaveBeenCalledWith('open_admin_window', expect.objectContaining({
            url: expect.stringContaining('/?page=admin'),
        }));
        expect(window.open).not.toHaveBeenCalled();
    });

    it('falls back to browser window.open with the server admin URL', async () => {
        const app = loadApp();
        window.__omtShellBridge = null;
        window.open = vi.fn();

        await app.openAdminWindow();

        const expected = window.location.origin + '/omt4280/?page=admin';
        expect(window.open).toHaveBeenCalledWith(expected, '_blank', 'noopener');
    });

    it('swallows a shell-bridge rejection and logs instead of throwing silently', async () => {
        const app = loadApp();
        const openAdminWindow = vi.fn(async () => { throw new Error('open_admin_window rejected'); });
        window.__omtShellBridge = { openAdminWindow };
        const errSpy = vi.spyOn(console, 'error').mockImplementation(() => {});

        await expect(app.openAdminWindow()).resolves.toBeUndefined();
        expect(errSpy).toHaveBeenCalled();

        errSpy.mockRestore();
    });
});
