import { describe, it, expect, beforeEach, vi } from 'vitest';
import { readSource } from './helpers/source.js';
import { JSDOM } from 'jsdom';

const utilsSource = readSource('js/utils.js');
const settingsSource = readSource('js/settings.js');

let dom;
let app;

function makeApp() {
    const src = `
        class SettingsApp {
            constructor() {
                this._setMenuAnchor = () => {}; this._clearMenuAnchor = () => {};
                this._isTauri = false;
                this.api = vi.fn();
                this.settingsTab = vi.fn();
                this.showPrompt = vi.fn();
                this.showConfirm = vi.fn(async () => true);
                this.showMessage = vi.fn();
                this.escHtml = (s) => String(s).replace(/[&<>"]/g, c => ({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;'}[c]));
                this.escAttr = this.escHtml;
                this.jsArg = (s) => this.escAttr(JSON.stringify(String(s ?? '')));
            }
            ${utilsSource}
            ${settingsSource}
        }
        return new SettingsApp();
    `;
    return new Function('vi', src)(vi);
}

beforeEach(() => {
    dom = new JSDOM('<!doctype html><html><body><div id="settingsContent"></div></body></html>', { url: 'https://example.com' });
    globalThis.window = dom.window;
    globalThis.document = dom.window.document;
    app = makeApp();
    globalThis.app = app;
});

describe('Settings Trusted User Devices rename', () => {
    it('renders display_name and falls back to user_agent_summary', async () => {
        app.api.mockResolvedValueOnce([
            {
                id: 1,
                display_name: 'Office laptop',
                user_agent_summary: 'Firefox on Linux',
                ip: '10.0.0.8',
                created_at: '2026-04-01T00:00:00Z',
                last_used_at: '2026-04-28T00:00:00Z',
                expires_at: '2026-05-01T00:00:00Z',
            },
            {
                id: 2,
                display_name: '',
                user_agent_summary: 'Safari on iOS',
                ip: '10.0.0.9',
                created_at: '2026-04-02T00:00:00Z',
                last_used_at: '2026-04-29T00:00:00Z',
                expires_at: '2026-05-02T00:00:00Z',
            },
        ]);

        await app._renderTrustedSettings(document.getElementById('settingsContent'));

        const text = document.getElementById('settingsContent').textContent;
        expect(text).toContain('Office laptop');
        expect(text).toContain('Safari on iOS');
        expect(text).toContain('10.0.0.8');
        expect(text).toContain('Rename');
    });

    it('PATCHes display_name when a trusted browser is renamed', async () => {
        app.showPrompt.mockResolvedValueOnce('Desk browser');
        app.api.mockResolvedValueOnce({});

        await app.renameTrustedDevice('7', 'Old browser');

        expect(app.api).toHaveBeenCalledWith('PATCH', '/api/v1/user/trusted-devices/7', {
            display_name: 'Desk browser',
        });
        expect(app.settingsTab).toHaveBeenCalledWith('trusted');
    });
});
