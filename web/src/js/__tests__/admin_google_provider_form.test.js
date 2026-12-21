import { beforeEach, describe, expect, it, vi } from 'vitest';
import { readSource } from './helpers/source.js';
import { JSDOM } from 'jsdom';
import { createOmtI18n } from '../i18n.js';

const adminHtml = readSource('admin.html');

// The embedded admin dictionary, evaluated so the google scope-gate error
// can be asserted by its real (interpolated) copy instead of a raw key.
const dictMatch = adminHtml.match(/const adminI18n = window\.__omtI18n\.createOmtI18n\(\{([\s\S]*?)\n\}\);/);
if (!dictMatch) throw new Error('Failed to extract the admin dictionary from admin.html');
const adminDictionaries = new Function(`return {${dictMatch[1]}\n}`)();
function realAdminI18n() {
  return createOmtI18n(adminDictionaries);
}

function buildApp({ url = 'https://localhost/admin.html', prefix = '', i18n = null } = {}) {
  const dom = new JSDOM('<!DOCTYPE html><html><body></body></html>', { url });
  const { window } = dom;

  global.document = window.document;
  global.window = window;
  global.localStorage = window.localStorage;
  global.location = window.location;
  global.history = window.history;

  const classMatch = adminHtml.match(/class AdminApp \{[\s\S]*?\n\}\n\nconst adminApp = new AdminApp\(\);/);
  if (!classMatch) throw new Error('Failed to extract AdminApp from admin.html');

  global.adminI18n = i18n || {
    t: (key) => key,
    tHtml: (key) => key,
    apply: () => {},
  };
  global.OMT_PREFIX = prefix;
  global.omtPath = (path) => prefix + path;
  global.IS_SHELL = false;
  // Page-level API-base globals the server-callback derivation reads
  // (2026-11-14): browser-hosted admin page, no remote API base.
  global.OMT_SHELL = null;
  global.USES_BEARER = false;
  global.SHELL_SERVER_URL = '';
  global.fetch = vi.fn();
  const confirmMock = vi.fn(() => true);
  window.confirm = confirmMock;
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
  const confirmModalMock = vi.fn().mockResolvedValue(true);
  app.showConfirm = confirmModalMock;
  return { app, window, confirmMock, confirmModalMock };
}

function fillProviderForm(app, window, overrides = {}) {
  app.showProviderDialog();
  document.getElementById('opId').value = overrides.id || 'google-main';
  document.getElementById('opDisplayName').value = overrides.displayName || 'Google';
  document.getElementById('opAppId').value = overrides.appId || 'google-client';
  document.getElementById('opAppSecret').value = overrides.secret || 'secret';
  const typeEl = document.getElementById('opType');
  typeEl.value = overrides.type || 'google';
  typeEl.dispatchEvent(new window.Event('change', { bubbles: true }));
}

describe('admin google provider form', () => {
  beforeEach(() => {
    vi.restoreAllMocks();
  });

  it('offers google as a supported provider type', () => {
    const { app } = buildApp();
    app.showProviderDialog();
    const options = [...document.getElementById('opType').options].map((o) => o.value);
    expect(options).toContain('google');
  });

  it('shows the google guides, scope card, and auto-create card on type change', () => {
    const { app, window } = buildApp();
    fillProviderForm(app, window);

    expect(document.getElementById('googleRedirectGuide').hidden).toBe(false);
    expect(document.getElementById('googleScopeGuide').hidden).toBe(false);
    expect(document.getElementById('googleScopeCard').hidden).toBe(false);
    expect(document.getElementById('opAutoCreateUserCard').hidden).toBe(false);
    // The other providers' cards stay hidden.
    expect(document.getElementById('feishuScopeCard').hidden).toBe(true);
    expect(document.getElementById('dingtalkScopeCard').hidden).toBe(true);
    expect(document.getElementById('feishuRedirectGuide').hidden).toBe(true);
    expect(document.getElementById('dingtalkRedirectGuide').hidden).toBe(true);
  });

  it('warns that google cannot register the omtn native callback host', () => {
    const { app, window } = buildApp();
    fillProviderForm(app, window);

    expect(document.getElementById('opRedirectNativeHint').textContent)
      .toBe('redirect_uri_native_hint_google');

    // Switching back to a provider that can register it restores the hint.
    const typeEl = document.getElementById('opType');
    typeEl.value = 'feishu';
    typeEl.dispatchEvent(new window.Event('change', { bubbles: true }));
    expect(document.getElementById('opRedirectNativeHint').textContent)
      .toBe('redirect_uri_native_hint');
  });

  it('submits auto_create_user merged into config_json for google', async () => {
    const { app, window } = buildApp();
    const api = vi.fn().mockResolvedValue({});
    app.api = api;

    fillProviderForm(app, window);
    document.getElementById('opScopeConfirmedG').checked = true;
    document.getElementById('opAutoCreateUser').checked = true;
    const configEl = document.getElementById('opConfigJson');
    configEl.value = '{"allowed_domains":["corp.test"]}';

    await app.saveProvider();

    expect(api).toHaveBeenCalledWith('POST', '/api/v1/admin/oauth-providers', expect.objectContaining({
      provider_type: 'google',
      config_json: '{"allowed_domains":["corp.test"],"auto_create_user":true}',
      native_scope_confirmed: true,
    }));
  });

  it('drops auto_create_user from config_json when the checkbox is off', async () => {
    const { app, window } = buildApp();
    const api = vi.fn().mockResolvedValue({});
    app.api = api;

    fillProviderForm(app, window);
    document.getElementById('opScopeConfirmedG').checked = true;
    const configEl = document.getElementById('opConfigJson');
    configEl.value = '{"auto_create_user":true}';

    await app.saveProvider();

    expect(api).toHaveBeenCalledWith('POST', '/api/v1/admin/oauth-providers', expect.objectContaining({
      config_json: '{}',
    }));
  });

  it('blocks saving google without the consent-screen confirmation', async () => {
    const { app, window } = buildApp({ i18n: realAdminI18n() });
    const api = vi.fn();
    app.api = api;

    fillProviderForm(app, window);
    // Scope checkbox intentionally left unchecked.

    const saved = await app.saveProvider();

    expect(saved).toBe(false);
    // The mirror-preview fetch fires, but no provider is ever created.
    expect(api).not.toHaveBeenCalledWith('POST', expect.anything(), expect.anything());
    const errText = document.getElementById('opError').textContent;
    expect(errText).toContain('OAuth consent screen');
  });

  it('never pops the tauri.localhost registration confirm for google', async () => {
    const { app, window, confirmModalMock } = buildApp();
    const api = vi.fn().mockResolvedValue({});
    app.api = api;

    fillProviderForm(app, window);
    document.getElementById('opScopeConfirmedG').checked = true;

    await app.saveProvider();

    // The native-registered checkbox is (correctly) unchecked for google —
    // that must not trigger the "register the redirect URL" ceremony that
    // dingtalk/feishu get (review P1-2).
    expect(confirmModalMock).not.toHaveBeenCalled();
  });

  it('re-submits the stored desktop/android callbacks when editing', async () => {
    const { app } = buildApp();
    const api = vi.fn().mockResolvedValue({});
    app.api = api;

    app.showProviderDialog({
      id: 'google-main',
      display_name: 'Google',
      provider_type: 'google',
      app_id: 'google-client',
      redirect_uri: 'https://ui.example.test/oauth-callback/google-main',
      redirect_uris: {
        browser: ['https://ui.example.test/oauth-callback/google-main'],
        desktop: ['https://api.example.test/oauth-callback/google-main'],
        android: ['https://api.example.test/oauth-callback/google-main'],
      },
    });
    document.getElementById('opScopeConfirmedG').checked = true;

    await app.saveProvider();

    expect(api).toHaveBeenCalledWith('PUT', '/api/v1/admin/oauth-providers/google-main', expect.objectContaining({
      redirect_uris: expect.objectContaining({
        desktop: ['https://api.example.test/oauth-callback/google-main'],
        android: ['https://api.example.test/oauth-callback/google-main'],
      }),
    }));
  });
});
