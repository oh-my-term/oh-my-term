import { beforeEach, describe, expect, it, vi } from 'vitest';
import { readSource } from './helpers/source.js';
import { JSDOM } from 'jsdom';

const utilsSource = readSource('js/utils.js');
const settingsSource = readSource('js/settings.js');

let app;

function makeApp() {
    const src = `
        class SettingsApp {
            constructor() {
                this._setMenuAnchor = () => {}; this._clearMenuAnchor = () => {};
                this.doLogout = vi.fn();
            }
            t(key) { return key; }
            tHtml(key) { return key; }
            ${utilsSource}
            ${settingsSource}
        }
        return new SettingsApp();
    `;
    return new Function('vi', src)(vi);
}

beforeEach(() => {
    const dom = new JSDOM('<!doctype html><html><body><div id="settingsContent"></div></body></html>', {
        url: 'https://example.test/',
    });
    globalThis.window = dom.window;
    globalThis.document = dom.window.document;
    globalThis.localStorage = dom.window.localStorage;
    globalThis.sessionStorage = dom.window.sessionStorage;
    app = makeApp();
    globalThis.app = app;
});

describe('Settings logout all devices', () => {
    it('renders a distinct destructive action in Security settings', async () => {
        app._loadTotpStatus = vi.fn();
        await app._renderSecuritySettings(document.getElementById('settingsContent'));

        const button = document.querySelector('[data-settings-logout-all]');
        expect(button).not.toBeNull();
        expect(button.classList.contains('settings-danger-btn')).toBe(true);
        expect(document.getElementById('settingsContent').textContent).toContain(
            'Ends every active sign-in for this account',
        );
    });

    it('uses the shared sign-out flow for the all-devices action', async () => {
        const button = document.createElement('button');
        await app.logoutAllDevices(button);
        expect(app.doLogout).toHaveBeenCalledExactlyOnceWith(true);
    });
});
