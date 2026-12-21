import { beforeEach, describe, expect, it, vi } from 'vitest';
import { readSource } from './helpers/source.js';
import { JSDOM } from 'jsdom';

const adminHtml = readSource('admin.html');

// The provider dialog must ALWAYS submit the server's own https callback
// (derived from the API base, not the page origin). The 2026-11-14 sg
// incident: an omtn-shell admin saved a feishu provider with an empty
// browser list (the old implicit derivation yields nothing in shell mode)
// and every mobile login died at the authorize step with a generic
// "unsafe or invalid configuration" error.

function buildApp({ serverUrl = 'https://sg.example.com', shell = true } = {}) {
    const dom = new JSDOM('<!DOCTYPE html><html><body></body></html>', {
        url: shell ? 'https://tauri.localhost/admin.html' : 'https://sg.example.com/admin.html',
    });
    const { window } = dom;

    global.document = window.document;
    global.window = window;
    global.localStorage = window.localStorage;
    global.location = window.location;
    global.history = window.history;

    if (serverUrl) localStorage.setItem('omt_server_url', serverUrl);

    const classMatch = adminHtml.match(/class AdminApp \{[\s\S]*?\n\}\n\nconst adminApp = new AdminApp\(\);/);
    if (!classMatch) throw new Error('Failed to extract AdminApp from admin.html');

    global.adminI18n = { t: (key) => key, tHtml: (key) => key, apply: () => {} };
    global.OMT_PREFIX = '';
    // Shell mode mirrors the page's own globals: USES_BEARER derives from
    // OMT_SHELL / omt_server_url exactly as the source does.
    global.OMT_SHELL = shell ? { mobile_shell: true } : null;
    global.IS_SHELL = !!shell;
    const usesBearer = !!shell || !!(serverUrl || '').trim();
    global.USES_BEARER = usesBearer;
    global.SHELL_SERVER_URL = usesBearer ? (serverUrl || '').replace(/\/+$/, '') : '';
    global.omtPath = (path) => (usesBearer ? SHELL_SERVER_URL + path : OMT_PREFIX + path);
    global.fetch = vi.fn();
    Object.defineProperty(window.navigator, 'clipboard', {
        configurable: true,
        value: { writeText: vi.fn().mockResolvedValue() },
    });
    Object.defineProperty(globalThis, 'navigator', {
        configurable: true,
        value: window.navigator,
    });

    const factory = new Function(`${classMatch[0]}\nreturn new AdminApp();`);
    const app = factory();
    app.toast = vi.fn();
    app.switchTab = vi.fn();
    app.showConfirm = vi.fn().mockResolvedValue(true);
    return { app, window };
}

function fillProviderForm(app, window, { id = 'feishu-main', type = 'feishu' } = {}) {
    app.showProviderDialog();
    document.getElementById('opId').value = id;
    document.getElementById('opDisplayName').value = 'Feishu';
    document.getElementById('opAppId').value = 'cli_x';
    document.getElementById('opAppSecret').value = 'secret';
    const typeEl = document.getElementById('opType');
    typeEl.value = type;
    typeEl.dispatchEvent(new window.Event('change', { bubbles: true }));
    document.getElementById('opScopeConfirmed').checked = true;
}

describe('admin provider server callback URL (2026-11-14 sg incident)', () => {
    beforeEach(() => {
        vi.restoreAllMocks();
    });

    it('shows the server callback row derived from the API base, not the page origin', () => {
        const { app } = buildApp({ shell: true, serverUrl: 'https://sg.example.com' });
        app.showProviderDialog();
        document.getElementById('opId').value = 'feishu-main';
        app._syncProviderRedirectUris();
        // tauri.localhost page origin must NOT leak into the server row.
        expect(document.getElementById('opRedirectServer').value)
            .toBe('https://sg.example.com/oauth-callback/feishu-main');
    });

    it('submits the server callback as the browser redirect on save (shell mode)', async () => {
        const { app, window } = buildApp({ shell: true, serverUrl: 'https://sg.example.com' });
        const api = vi.fn().mockResolvedValue({});
        app.api = api;

        fillProviderForm(app, window);
        await app.saveProvider();

        expect(api).toHaveBeenCalledWith('POST', '/api/v1/admin/oauth-providers', expect.objectContaining({
            redirect_uris: expect.objectContaining({
                browser: ['https://sg.example.com/oauth-callback/feishu-main'],
            }),
            redirect_uri: 'https://sg.example.com/oauth-callback/feishu-main',
        }));
    });

    it('derives from the page origin for browser-hosted admin (no remote base)', async () => {
        const { app, window } = buildApp({ shell: false, serverUrl: '' });
        const api = vi.fn().mockResolvedValue({});
        app.api = api;

        fillProviderForm(app, window);
        await app.saveProvider();

        expect(api).toHaveBeenCalledWith('POST', '/api/v1/admin/oauth-providers', expect.objectContaining({
            redirect_uri: 'https://sg.example.com/oauth-callback/feishu-main',
        }));
    });

    it('renders per-row copy buttons for the server and native callbacks', () => {
        const { app } = buildApp({ shell: true, serverUrl: 'https://sg.example.com' });
        app.showProviderDialog();
        document.getElementById('opId').value = 'feishu-main';
        app._syncProviderRedirectUris();

        const serverBtn = document.getElementById('opServerCopyBtn');
        expect(serverBtn).toBeTruthy();
        expect(serverBtn.getAttribute('data-arg-value'))
            .toBe('https://sg.example.com/oauth-callback/feishu-main');
    });

    it('keeps the native copy button in sync while the provider id is typed (codex review 2026-11-14)', () => {
        const { app } = buildApp({ shell: true, serverUrl: 'https://sg.example.com' });
        app.showProviderDialog();
        const idInput = document.getElementById('opId');
        idInput.value = 'github-omt';
        idInput.dispatchEvent(new window.Event('input', { bubbles: true }));

        // The readonly input AND its copy button must agree — a stale
        // data-arg-value silently copies the wrong URL.
        const nativeUrl = document.getElementById('opRedirectNative').value;
        expect(nativeUrl).toBe('https://tauri.localhost/oauth-callback/github-omt');
        expect(document.getElementById('opNativeCopyBtn').getAttribute('data-arg-value'))
            .toBe(nativeUrl);
        expect(document.getElementById('opServerCopyBtn').getAttribute('data-arg-value'))
            .toBe('https://sg.example.com/oauth-callback/github-omt');
    });

    it('copies a row value through the clipboard with a toast', async () => {
        const { app } = buildApp({ shell: true, serverUrl: 'https://sg.example.com' });
        await app._copyValueToClipboard('contact:user.base:readonly');
        expect(navigator.clipboard.writeText).toHaveBeenCalledWith('contact:user.base:readonly');
        expect(app.toast).toHaveBeenCalledWith('value_copied');
    });
});
