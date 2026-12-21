// @vitest-environment jsdom
import { describe, it, expect, afterEach, beforeEach, vi } from 'vitest';
import { readSource } from './helpers/source.js';
import { loginApp } from './helpers/login.js';

const stylesSource = readSource('styles.css');

function setupDom(url) {
    document.body.innerHTML = `
        <div id="terminalView" style="display:flex"></div>
        <div id="settingsView" style="display:none"></div>
        <div id="loginView" style="display:none"></div>
    `;
    window.history.replaceState(null, '', url);
}

describe('server origin display (R1-ui)', () => {
    afterEach(() => vi.unstubAllGlobals());
    beforeEach(() => {
        localStorage.clear();
        setupDom('/');
    });

    it('browser mode: page origin + deduced URL prefix', () => {
        setupDom('/omt-prod/');
        const app = loginApp();
        expect(app._serverOriginDisplay()).toBe(window.location.origin + '/omt-prod');
    });

    it('browser mode without a prefix: bare origin', () => {
        setupDom('/');
        const app = loginApp();
        expect(app._serverOriginDisplay()).toBe(window.location.origin);
    });

    it('remote-API mode: the configured omts URL wins over the page origin', () => {
        setupDom('/');
        const app = loginApp();
        app._hasTauriHost = true;
        app._serverUrl = 'https://api.example.com/omt-x';
        expect(app._serverOriginDisplay()).toBe('https://api.example.com/omt-x');
    });

    it('login form carries a permanent origin footer', () => {
        setupDom('/omt-prod/');
        const app = loginApp();
        app._fetchProviders = vi.fn();

        app._renderLoginForm();

        const footer = document.querySelector('#loginView .server-origin-footer');
        expect(footer).toBeTruthy();
        expect(footer.textContent).toContain('Server:');
        expect(footer.textContent).toContain(window.location.origin + '/omt-prod');
    });

    it('settings profile pane carries a permanent origin footer', async () => {
        setupDom('/');
        const app = loginApp();
        app.api = vi.fn(async () => ({ display_name: '', email: '' }));
        const el = document.createElement('div');

        await app._renderProfileSettings(el);

        const footer = el.querySelector('.server-origin-footer');
        expect(footer).toBeTruthy();
        expect(footer.textContent).toContain(window.location.origin);
    });

    it('footer style is theme-aware', () => {
        expect(stylesSource).toMatch(/\.server-origin-footer\s*\{/);
        expect(stylesSource).toMatch(/body\.theme-light \.server-origin-footer\s*\{/);
    });
});
