import { beforeEach, describe, expect, it, vi } from 'vitest';
import { readSource } from './helpers/source.js';
import { JSDOM } from 'jsdom';
import { createOmtI18n } from '../i18n.js';

const adminHtml = readSource('admin.html');

// The embedded admin dictionary, evaluated so feishu-gate errors can be
// asserted by their real (interpolated) copy instead of raw i18n keys.
const dictMatch = adminHtml.match(/const adminI18n = window\.__omtI18n\.createOmtI18n\(\{([\s\S]*?)\n\}\);/);
if (!dictMatch) throw new Error('Failed to extract the admin dictionary from admin.html');
const adminDictionaries = new Function(`return {${dictMatch[1]}\n}`)();
function realAdminI18n() {
  return createOmtI18n(adminDictionaries);
}

function buildApp({ url = 'https://localhost/admin.html', prefix = '', i18n = null, shell = false } = {}) {
  // https origin: the implicit main-site browser callback is derived from
  // the page origin and must satisfy the same HTTPS rule the server
  // enforces on stored browser callbacks.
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
  // The omtn-shell flag admin.html computes from window.__OMT_SHELL__ in the
  // top-level script (outside the extracted class fragment); the class body
  // resolves it globally in these tests.
  global.IS_SHELL = shell;
  // Page-level API-base globals the server-callback derivation reads
  // (2026-11-14): default browser mode, no remote API base; shell-mode
  // tests set these the same way the page does.
  global.OMT_SHELL = global.IS_SHELL ? { desktop_shell: true } : null;
  global.USES_BEARER = !!global.IS_SHELL || !!(window.localStorage.getItem('omt_server_url') || '').trim();
  global.SHELL_SERVER_URL = global.USES_BEARER ? (window.localStorage.getItem('omt_server_url') || '').replace(/\/+$/, '') : '';
  global.fetch = vi.fn();
  global.fetchAdmin = (method, path, opts) => global.fetch(global.omtPath(path), opts);
  // saveProvider guards the omtn redirect registration with window.confirm;
  // jsdom leaves it unimplemented (returns undefined). Default to accepting.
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
  // The redirect-registration guard is the in-app confirm modal (native
  // window.confirm is a silent no-op inside the Tauri WebView). jsdom has
  // no user to click it — default to accepting, same as the old
  // window.confirm stub.
  const confirmModalMock = vi.fn().mockResolvedValue(true);
  app.showConfirm = confirmModalMock;
  return { app, window, confirmMock, confirmModalMock };
}

describe('admin oauth provider config_json plumbing', () => {
  beforeEach(() => {
    vi.restoreAllMocks();
  });

  it('uses distinct titles for adding and editing an OAuth sign-in method', () => {
    const { app } = buildApp();
    app.showProviderDialog();
    expect(document.getElementById('providerModalTitle').textContent).toBe('add_oauth_signin_method');

    app.showProviderDialog({
      id: 'github-main',
      display_name: 'GitHub',
      provider_type: 'github',
      app_id: 'client-id',
      redirect_uri: 'https://example.test/callback',
    });
    expect(document.getElementById('providerModalTitle').textContent).toBe('edit_oauth_signin_method');
  });

  it('includes raw config_json in create requests', async () => {
    const { app, window } = buildApp();
    const api = vi.fn().mockResolvedValue({});
    app.api = api;

    app.showProviderDialog();
    document.getElementById('opId').value = 'github-main';
    document.getElementById('opDisplayName').value = 'GitHub';
    document.getElementById('opAppId').value = 'client-id';
    document.getElementById('opAppSecret').value = 'secret';
    document.getElementById('opType').value = 'github';
    document.getElementById('opType').dispatchEvent(new window.Event('change', { bubbles: true }));

    const configEl = document.getElementById('opConfigJson');
    expect(configEl).not.toBeNull();
    configEl.value = '  {"scopes":["read:user"]}  ';

    await app.saveProvider();

    // The browser callback is implicit — derived from this page's origin,
    // never typed (there is no browser-callback input anymore).
    expect(api).toHaveBeenCalledWith('POST', '/api/v1/admin/oauth-providers', expect.objectContaining({
      id: 'github-main',
      config_json: '  {"scopes":["read:user"]}  ',
      redirect_uri: 'https://localhost/oauth-callback/github-main',
      redirect_uris: { browser: ['https://localhost/oauth-callback/github-main'], desktop: [], android: [] },
      native_callback_supported: true,
      native_callback_registered: false,
    }));
  });

  it('submits the implicit main-site browser callback under the page prefix', async () => {
    const { app, window } = buildApp({ url: 'https://example.test/omt-prod/admin', prefix: '/omt-prod' });
    const api = vi.fn().mockResolvedValue({});
    app.api = api;

    app.showProviderDialog();
    document.getElementById('opId').value = 'feishu';
    document.getElementById('opDisplayName').value = 'Feishu';
    document.getElementById('opAppId').value = 'app-id';
    document.getElementById('opAppSecret').value = 'secret';
    document.getElementById('opType').value = 'feishu';
    document.getElementById('opType').dispatchEvent(new window.Event('change', { bubbles: true }));
    document.getElementById('opScopeConfirmed').checked = true;

    await app.saveProvider();

    expect(api).toHaveBeenCalledWith('POST', '/api/v1/admin/oauth-providers', expect.objectContaining({
      redirect_uri: 'https://example.test/omt-prod/oauth-callback/feishu',
      redirect_uris: { browser: ['https://example.test/omt-prod/oauth-callback/feishu'], desktop: [], android: [] },
    }));
  });

  it('shows no editable browser-callback input; stored lists are not echoed', () => {
    const { app } = buildApp();
    app.showProviderDialog({
      id: 'feishu',
      display_name: 'Feishu',
      provider_type: 'feishu',
      app_id: 'app',
      redirect_uri: 'https://main.example.test/cb',
      redirect_uris: {
        browser: ['https://main.example.test/cb', 'https://mirror.example.test/cb'],
      },
    });
    expect(document.getElementById('opRedirectBrowser')).toBeNull();
    expect(document.getElementById('opRedirectNative').value).toBe(
      'https://tauri.localhost/oauth-callback/feishu'
    );
  });

  it('prefills and includes raw config_json in update requests when changed', async () => {
    const { app } = buildApp();
    const api = vi.fn().mockResolvedValue({});
    app.api = api;

    app.showProviderDialog({
      id: 'github-main',
      display_name: 'GitHub',
      provider_type: 'github',
      app_id: 'client-id',
      redirect_uri: 'https://example.test/callback',
      config_json: '{"scopes":["repo"]}',
    });

    const configEl = document.getElementById('opConfigJson');
    expect(configEl).not.toBeNull();
    expect(configEl.value).toBe('{"scopes":["repo"]}');
    configEl.value = '  {"scopes":["read:user","repo"]}  ';

    await app.saveProvider();

    expect(api).toHaveBeenCalledWith('PUT', '/api/v1/admin/oauth-providers/github-main', expect.objectContaining({
      config_json: '  {"scopes":["read:user","repo"]}  ',
    }));
  });

  it('omits config_json from update requests when unchanged', async () => {
    const { app } = buildApp();
    const api = vi.fn().mockResolvedValue({});
    app.api = api;

    app.showProviderDialog({
      id: 'github-main',
      display_name: 'GitHub',
      provider_type: 'github',
      app_id: 'client-id',
      redirect_uri: 'https://example.test/callback',
      config_json: '  {"legacy": invalid-json }  ',
    });

    const configEl = document.getElementById('opConfigJson');
    expect(configEl).not.toBeNull();
    expect(configEl.value).toBe('  {"legacy": invalid-json }  ');
    document.getElementById('opDisplayName').value = 'GitHub Enterprise';

    await app.saveProvider();

    expect(api).toHaveBeenCalledWith('PUT', '/api/v1/admin/oauth-providers/github-main', expect.not.objectContaining({
      config_json: expect.anything(),
    }));
    expect(api).toHaveBeenCalledWith('PUT', '/api/v1/admin/oauth-providers/github-main', expect.objectContaining({
      display_name: 'GitHub Enterprise',
    }));
  });

  it('turns off GitHub auto-registration without losing the existing allowlist', async () => {
    const { app } = buildApp({ i18n: realAdminI18n() });
    const api = vi.fn().mockResolvedValue({});
    app.api = api;
    app.showProviderDialog({
      id: 'github-main',
      display_name: 'GitHub',
      provider_type: 'github',
      app_id: 'client-id',
      native_callback_registered: true,
      config_json: '{"allowed_users":[{"type":"id","value":"42"}],"auto_create_user":true}',
    });
    const toggle = document.getElementById('opAutoCreateUser');
    expect(toggle.checked).toBe(true);
    expect(document.getElementById('opAutoCreateUserHint').textContent).toContain('user:email');
    toggle.checked = false;
    await app.saveProvider();
    expect(api).toHaveBeenCalledWith('PUT', '/api/v1/admin/oauth-providers/github-main', expect.objectContaining({
      config_json: '{"allowed_users":[{"type":"id","value":"42"}]}',
    }));
  });

  it('auto-generates the shared and fixed native callback URLs', () => {
    const { app, window } = buildApp({
      url: 'https://example.test/omt-prod/admin',
      prefix: '/omt-prod',
    });

    app.showProviderDialog();

    const typeSelect = document.getElementById('opType');
    const idInput = document.getElementById('opId');
    const nativeInput = document.getElementById('opRedirectNative');

    typeSelect.value = 'github';
    typeSelect.dispatchEvent(new window.Event('change', { bubbles: true }));
    expect(nativeInput.value).toBe('https://tauri.localhost/oauth-callback/github');

    idInput.value = 'github-main';
    idInput.dispatchEvent(new window.Event('input', { bubbles: true }));
    expect(nativeInput.value).toBe('https://tauri.localhost/oauth-callback/github-main');

    idInput.value = 'github-enterprise';
    idInput.dispatchEvent(new window.Event('input', { bubbles: true }));
    expect(nativeInput.value).toBe('https://tauri.localhost/oauth-callback/github-enterprise');
  });

  it('shows github helper UI with docs link and copy action only for github type', async () => {
    const { app, window } = buildApp({
      url: 'https://example.test/omt-prod/admin',
      prefix: '/omt-prod',
    });

    app.showProviderDialog();

    const typeSelect = document.getElementById('opType');
    const idInput = document.getElementById('opId');

    expect(document.getElementById('opGithubHelper')).toBeNull();

    typeSelect.value = 'github';
    typeSelect.dispatchEvent(new window.Event('change', { bubbles: true }));

    const helper = document.getElementById('opGithubHelper');
    expect(helper).not.toBeNull();
    expect(helper.classList.contains('admin-oauth-helper')).toBe(true);
    expect(helper.getAttribute('style') || '').not.toContain('background:#0f0f18');
    const description = document.getElementById('providerCallbackDescription');
    expect(description.textContent).toContain('oauth_callback_hint');
    expect(helper.previousElementSibling).toBe(description);
    expect(document.getElementById('opNativeCopyBtn').parentElement.contains(helper)).toBe(false);

    const docsLink = document.getElementById('opGithubDocsLink');
    expect(docsLink).not.toBeNull();
    expect(docsLink.href).toBe('https://github.com/settings/developers');
    expect(docsLink.textContent).toBe('github_docs');

    const copyButton = document.getElementById('opCopyCallbackBtn');
    expect(copyButton).not.toBeNull();
    expect(copyButton.textContent).toBe('copy_callback_url');

    idInput.value = 'github-main';
    idInput.dispatchEvent(new window.Event('input', { bubbles: true }));

    await app._copyProviderCallbackUrls();
    expect(window.navigator.clipboard.writeText).toHaveBeenCalledWith(
      'https://example.test/omt-prod/oauth-callback/github-main'
    );
    expect(app.toast).toHaveBeenCalledWith('callback_url_copied');

    typeSelect.value = 'google';
    typeSelect.dispatchEvent(new window.Event('change', { bubbles: true }));
    expect(document.getElementById('opGithubHelper')).toBeNull();
  });

  it('shows an error toast if copying the github callback URL fails', async () => {
    const { app, window } = buildApp({
      url: 'https://example.test/omt-prod/admin',
      prefix: '/omt-prod',
    });

    window.navigator.clipboard.writeText.mockRejectedValueOnce(new Error('denied'));
    app.showProviderDialog();

    const typeSelect = document.getElementById('opType');
    const idInput = document.getElementById('opId');
    typeSelect.value = 'github';
    typeSelect.dispatchEvent(new window.Event('change', { bubbles: true }));
    idInput.value = 'github-main';
    idInput.dispatchEvent(new window.Event('input', { bubbles: true }));

    await app._copyProviderCallbackUrls();

    expect(app.toast).toHaveBeenCalledWith('callback_url_copy_failed', 'error');
  });

  it('renders and saves all system settings', async () => {
    const { app, window } = buildApp();
    const api = vi.fn()
      .mockResolvedValueOnce({
        open_registration: true,
        p2p_relay_enabled: true,
      })
      .mockResolvedValueOnce({ ok: true });
    app.api = api;
    const content = document.createElement('div');
    content.id = 'adminContent';
    document.body.appendChild(content);

    await app.renderSettings(content);

    expect(document.getElementById('settAllowedOrigins')).toBeNull();
    expect(document.querySelector('label[for="settOpenReg"]')).not.toBeNull();
    expect(document.getElementById('settPasswordLogin').checked).toBe(true);
    expect(document.getElementById('settRegistrationApproval').checked).toBe(false);
    expect(document.getElementById('settPasswordRegistration').checked).toBe(false);
    expect(document.getElementById('settProviderRegistration').checked).toBe(false);
    expect(document.getElementById('sysSettResetBtn').disabled).toBe(true);

    document.getElementById('settPasswordLogin').checked = false;
    document.getElementById('settRegistrationApproval').checked = true;
    document.getElementById('settProviderRegistration').checked = true;
    document.getElementById('settProviderRegistration').dispatchEvent(new window.Event('change', { bubbles: true }));
    expect(document.getElementById('sysSettResetBtn').disabled).toBe(false);

    await app.saveSettings();

    // P2P relay fields live on the P2P Data Plane tab now (saveP2p);
    // file_transfer_relay_bps (0 = unlimited) belongs to the settings
    // save since the file-transfer limits feature.
    expect(api).toHaveBeenLastCalledWith('PUT', '/api/v1/admin/settings', {
      open_registration: true,
      password_login_enabled: false,
      registration_approval_required: true,
      provider_registration_enabled: true,
      file_transfer_relay_bps: 0,
    });
    expect(document.getElementById('sysSettMsg').className).toContain('success');
    expect(document.getElementById('sysSettResetBtn').disabled).toBe(true);
  });

  it('discards system setting edits', async () => {
    const { app, window } = buildApp();
    const api = vi.fn().mockResolvedValue({
      open_registration: false,
    });
    app.api = api;
    const content = document.createElement('div');
    content.id = 'adminContent';
    document.body.appendChild(content);
    await app.renderSettings(content);

    document.getElementById('settOpenReg').checked = true;
    app.resetSettings();
    expect(document.getElementById('settOpenReg').checked).toBe(false);
    expect(document.getElementById('sysSettMsg').textContent).toBe('');
  });

  it('validates provider ids and callback URLs before submitting', async () => {
    const { app, window } = buildApp();
    const api = vi.fn().mockResolvedValue({});
    app.api = api;
    app.showProviderDialog();
    document.getElementById('opId').value = 'bad id';
    document.getElementById('opDisplayName').value = 'Provider';
    document.getElementById('opAppId').value = 'client-id';
    document.getElementById('opAppSecret').value = 'secret';
    document.getElementById('opType').value = 'github';
    document.getElementById('opType').dispatchEvent(new window.Event('change', { bubbles: true }));

    await app.saveProvider();
    // The mirror-preview GET on /admin/settings is expected; no provider
    // write may go out for an invalid form.
    expect(api.mock.calls.filter(([method]) => method === 'POST' || method === 'PUT')).toEqual([]);
    expect(document.getElementById('opError').textContent).toBe('provider_id_invalid');

    // With a valid id the (implicit, always-well-formed) form saves.
    document.getElementById('opId').value = 'github-main';
    await app.saveProvider();
    expect(api.mock.calls.filter(([method]) => method === 'POST' || method === 'PUT')).toHaveLength(1);
  });

  it('does not expose an existing client secret and blocks closing while saving', async () => {
    const { app } = buildApp();
    let resolveSave;
    const savePromise = new Promise(resolve => { resolveSave = resolve; });
    app.api = vi.fn().mockReturnValue(savePromise);
    app.showProviderDialog({
      id: 'github-main',
      display_name: 'GitHub',
      provider_type: 'github',
      app_id: 'client-id',
      redirect_uri: 'https://example.test/callback',
      app_secret_encrypted: 'encrypted-value',
    });

    expect(document.getElementById('opAppSecret').value).toBe('');
    expect(document.getElementById('providerModal').textContent).not.toContain('encrypted-value');

    const pending = app.saveProvider();
    await Promise.resolve();
    expect(document.getElementById('opSaveBtn').disabled).toBe(true);
    expect(document.querySelector('[data-act="admin-close-provider"]').disabled).toBe(true);
    app.closeProviderDialog();
    expect(document.getElementById('providerModal')).not.toBeNull();

    resolveSave({ ok: true });
    await pending;
    expect(document.getElementById('providerModal')).toBeNull();
  });
});

describe('admin feishu provider form', () => {
  beforeEach(() => {
    vi.restoreAllMocks();
  });

  function openFeishuDialog(app, window) {
    app.showProviderDialog();
    document.getElementById('opId').value = 'feishu-main';
    document.getElementById('opDisplayName').value = 'Feishu';
    document.getElementById('opAppId').value = 'cli_123';
    document.getElementById('opAppSecret').value = 'secret';
    document.getElementById('opType').value = 'feishu';
    document.getElementById('opType').dispatchEvent(new window.Event('change', { bubbles: true }));
  }

  const writeCalls = (api) => api.mock.calls.filter(([method]) => method === 'POST' || method === 'PUT');

  it('blocks saving until the scope ceremony checkbox is confirmed, with the console steps in the error', async () => {
    const { app, window } = buildApp({ i18n: realAdminI18n() });
    const api = vi.fn().mockResolvedValue({});
    app.api = api;
    openFeishuDialog(app, window);
    // opScopeConfirmed left unchecked

    await app.saveProvider();

    expect(writeCalls(api)).toEqual([]);
    const error = document.getElementById('opError').textContent;
    expect(error).toContain('contact:user.base:readonly');
    expect(error).toContain('https://open.feishu.cn/app/cli_123/auth');
  });

  it('asks for confirmation when the omtn redirect URL is not confirmed registered', async () => {
    const { app, window, confirmModalMock } = buildApp({ i18n: realAdminI18n() });
    const api = vi.fn().mockResolvedValue({});
    app.api = api;
    openFeishuDialog(app, window);
    document.getElementById('opScopeConfirmed').checked = true;
    // opNativeRegistered left unchecked

    confirmModalMock.mockResolvedValueOnce(false);
    await app.saveProvider();
    expect(writeCalls(api)).toEqual([]);
    expect(confirmModalMock).toHaveBeenCalledWith(expect.any(String), expect.stringContaining('https://tauri.localhost/oauth-callback/feishu-main'));

    confirmModalMock.mockResolvedValueOnce(true);
    await app.saveProvider();
    expect(api).toHaveBeenCalledWith('POST', '/api/v1/admin/oauth-providers', expect.objectContaining({
      native_callback_supported: true,
      native_callback_registered: false,
    }));
  });

  it('always submits the implicit main-site browser callback', async () => {
    const { app, window } = buildApp();
    const api = vi.fn().mockResolvedValue({});
    app.api = api;
    openFeishuDialog(app, window);
    document.getElementById('opScopeConfirmed').checked = true;

    await app.saveProvider();

    expect(api).toHaveBeenCalledWith('POST', '/api/v1/admin/oauth-providers', expect.objectContaining({
      redirect_uri: 'https://localhost/oauth-callback/feishu-main',
      redirect_uris: { browser: ['https://localhost/oauth-callback/feishu-main'], desktop: [], android: [] },
    }));
    expect(document.getElementById('providerModal')).toBeNull();
  });

  it('keeps the feishu console guide links and native echo in sync with the form', () => {
    const { app, window } = buildApp();
    app.showProviderDialog();
    // feishu is the default type for a fresh dialog — the guide and the
    // permissions section start visible.
    expect(document.getElementById('feishuRedirectGuide').hidden).toBe(false);
    expect(document.getElementById('providerPermsSection').hidden).toBe(false);
    expect(document.getElementById('feishuSafeLink').hasAttribute('href')).toBe(false);

    const typeSelect = document.getElementById('opType');
    typeSelect.value = 'github';
    typeSelect.dispatchEvent(new window.Event('change', { bubbles: true }));
    expect(document.getElementById('feishuRedirectGuide').hidden).toBe(true);
    expect(document.getElementById('feishuScopeCard').hidden).toBe(true);
    expect(document.getElementById('providerPermsSection').hidden).toBe(false);

    typeSelect.value = 'feishu';
    typeSelect.dispatchEvent(new window.Event('change', { bubbles: true }));
    document.getElementById('opId').value = 'feishu-main';
    document.getElementById('opId').dispatchEvent(new window.Event('input', { bubbles: true }));
    const appIdInput = document.getElementById('opAppId');
    appIdInput.value = 'cli_123';
    appIdInput.dispatchEvent(new window.Event('input', { bubbles: true }));

    expect(document.getElementById('feishuSafeLink').getAttribute('href')).toBe('https://open.feishu.cn/app/cli_123/safe');
    expect(document.getElementById('feishuSafeLink').textContent).toBe('open.feishu.cn/app/cli_123/safe');
    expect(document.getElementById('feishuAuthLink').getAttribute('href')).toBe('https://open.feishu.cn/app/cli_123/auth');
    expect(document.getElementById('opRedirectNative').value).toBe('https://tauri.localhost/oauth-callback/feishu-main');
  });
});

describe('admin dingtalk provider form', () => {
  beforeEach(() => {
    vi.restoreAllMocks();
  });

  const writeCalls = (api) => api.mock.calls.filter(([method]) => method === 'POST' || method === 'PUT');

  function openDingtalkDialog(app, window) {
    app.showProviderDialog();
    document.getElementById('opId').value = 'dt-main';
    document.getElementById('opDisplayName').value = 'DingTalk';
    document.getElementById('opAppId').value = 'ding123';
    document.getElementById('opAppSecret').value = 'secret';
    const typeSelect = document.getElementById('opType');
    typeSelect.value = 'dingtalk';
    typeSelect.dispatchEvent(new window.Event('change', { bubbles: true }));
  }

  it('lists dingtalk as a supported type and shows its guides, scope card and auto-create card', () => {
    const { app, window } = buildApp();
    app.showProviderDialog();
    const typeSelect = document.getElementById('opType');
    expect([...typeSelect.options].some(o => o.value === 'dingtalk')).toBe(true);

    typeSelect.value = 'dingtalk';
    typeSelect.dispatchEvent(new window.Event('change', { bubbles: true }));
    expect(document.getElementById('dingtalkRedirectGuide').hidden).toBe(false);
    expect(document.getElementById('dingtalkRedirectGuide').querySelector('a').getAttribute('href')).toBe('https://open-dev.dingtalk.com/fe/app');
    expect(document.getElementById('providerPermsSection').hidden).toBe(false);
    expect(document.getElementById('dingtalkScopeGuide').hidden).toBe(false);
    expect(document.getElementById('dingtalkScopeGuide').textContent).toContain('Contact.User.Read');
    expect(document.getElementById('dingtalkScopeGuide').textContent).toContain('qyapi_get_member');
    expect(document.getElementById('dingtalkScopeGuide').textContent).toContain('fieldEmail');
    expect(document.getElementById('dingtalkScopeCard').hidden).toBe(false);
    expect(document.getElementById('opAutoCreateUserCard').hidden).toBe(false);
    expect(document.getElementById('feishuRedirectGuide').hidden).toBe(true);
    expect(document.getElementById('feishuScopeCard').hidden).toBe(true);

    typeSelect.value = 'github';
    typeSelect.dispatchEvent(new window.Event('change', { bubbles: true }));
    expect(document.getElementById('providerPermsSection').hidden).toBe(false);
    expect(document.getElementById('opAutoCreateUserCard').hidden).toBe(false);
    expect(document.getElementById('dingtalkScopeCard').hidden).toBe(true);
  });

  it('builds dingtalk console deep links from the client id, falling back to the app list', () => {
    const { app, window } = buildApp();
    app.showProviderDialog();
    const typeSelect = document.getElementById('opType');
    typeSelect.value = 'dingtalk';
    typeSelect.dispatchEvent(new window.Event('change', { bubbles: true }));

    const consoleLink = document.getElementById('dingtalkConsoleLink');
    const permLink = document.getElementById('dingtalkPermLink');

    // No client id yet: both guides stay on the plain app list.
    expect(consoleLink.getAttribute('href')).toBe('https://open-dev.dingtalk.com/fe/app');
    expect(permLink.getAttribute('href')).toBe('https://open-dev.dingtalk.com/fe/app');

    const appIdInput = document.getElementById('opAppId');
    appIdInput.value = 'ding123';
    appIdInput.dispatchEvent(new window.Event('input', { bubbles: true }));
    expect(consoleLink.getAttribute('href')).toBe('https://open-dev.dingtalk.com/fe/app/ding123/security');
    expect(permLink.getAttribute('href')).toBe('https://open-dev.dingtalk.com/fe/app/ding123');

    appIdInput.value = '';
    appIdInput.dispatchEvent(new window.Event('input', { bubbles: true }));
    expect(consoleLink.getAttribute('href')).toBe('https://open-dev.dingtalk.com/fe/app');
    expect(permLink.getAttribute('href')).toBe('https://open-dev.dingtalk.com/fe/app');
  });

  it('shows the dingtalk client-id hint (AppKey) only for the dingtalk type', () => {
    const { app, window } = buildApp({ i18n: realAdminI18n() });
    app.showProviderDialog();
    const typeSelect = document.getElementById('opType');
    typeSelect.value = 'dingtalk';
    typeSelect.dispatchEvent(new window.Event('change', { bubbles: true }));
    expect(document.getElementById('opAppIdHint').textContent).toContain('AppKey');

    typeSelect.value = 'feishu';
    typeSelect.dispatchEvent(new window.Event('change', { bubbles: true }));
    expect(document.getElementById('opAppIdHint').textContent).not.toContain('AppKey');
  });

  it('blocks saving until the dingtalk scope ceremony checkbox is confirmed', async () => {
    const { app, window } = buildApp({ i18n: realAdminI18n() });
    const api = vi.fn().mockResolvedValue({});
    app.api = api;
    openDingtalkDialog(app, window);
    // opScopeConfirmedDt left unchecked

    await app.saveProvider();

    expect(writeCalls(api)).toEqual([]);
    expect(document.getElementById('opError').textContent).toContain('Enable the permissions first');
  });

  it('merges the auto-create flag into config_json on create', async () => {
    const { app, window } = buildApp({ i18n: realAdminI18n() });
    const api = vi.fn().mockResolvedValue({});
    app.api = api;
    openDingtalkDialog(app, window);
    document.getElementById('opScopeConfirmedDt').checked = true;
    document.getElementById('opNativeRegistered').checked = true;

    // Checked + pre-existing config content: flag merges into the object.
    document.getElementById('opAutoCreateUser').checked = true;
    document.getElementById('opConfigJson').value = '{"legacy":1}';
    await app.saveProvider();
    expect(api).toHaveBeenCalledWith('POST', '/api/v1/admin/oauth-providers', expect.objectContaining({
      provider_type: 'dingtalk',
      native_scope_confirmed: true,
      config_json: '{"legacy":1,"auto_create_user":true}',
    }));

    // Unchecked with empty config: serializes to {} (flag off). The modal
    // is torn down after a successful save, so open a fresh one.
    api.mockClear();
    openDingtalkDialog(app, window);
    document.getElementById('opScopeConfirmedDt').checked = true;
    document.getElementById('opNativeRegistered').checked = true;
    document.getElementById('opAutoCreateUser').checked = false;
    document.getElementById('opConfigJson').value = '';
    await app.saveProvider();
    expect(api).toHaveBeenCalledWith('POST', '/api/v1/admin/oauth-providers', expect.objectContaining({
      config_json: '{}',
    }));
  });

  it('echoes the auto-create flag from stored config_json and persists unchecking', async () => {
    const { app } = buildApp();
    const api = vi.fn().mockResolvedValue({});
    app.api = api;
    app.showProviderDialog({
      id: 'dt-main',
      display_name: 'DingTalk',
      provider_type: 'dingtalk',
      app_id: 'ding123',
      redirect_uri: 'https://localhost/oauth-callback/dt-main',
      config_json: '{"auto_create_user":true}',
      native_scope_confirmed: true,
      native_callback_registered: true,
    });
    expect(document.getElementById('opAutoCreateUser').checked).toBe(true);

    // Edit echo also deep-links from the stored client id.
    expect(document.getElementById('dingtalkConsoleLink').getAttribute('href'))
      .toBe('https://open-dev.dingtalk.com/fe/app/ding123/security');
    expect(document.getElementById('dingtalkPermLink').getAttribute('href'))
      .toBe('https://open-dev.dingtalk.com/fe/app/ding123');
    // The stored scope confirmation is pre-checked (nothing changed yet).
    expect(document.getElementById('opScopeConfirmedDt').checked).toBe(true);

    document.getElementById('opAutoCreateUser').checked = false;
    await app.saveProvider();
    expect(api).toHaveBeenCalledWith('PUT', '/api/v1/admin/oauth-providers/dt-main', expect.objectContaining({
      config_json: '{}',
    }));
  });

  it('resets the scope confirmation when type or app id changes and restores it on revert', () => {
    const { app, window } = buildApp();
    app.showProviderDialog({
      id: 'feishu-main',
      display_name: 'Feishu',
      provider_type: 'feishu',
      app_id: 'cli_123',
      redirect_uri: 'https://localhost/oauth-callback/feishu-main',
      native_scope_confirmed: true,
      native_callback_registered: true,
    });
    expect(document.getElementById('opScopeConfirmed').checked).toBe(true);

    const typeSelect = document.getElementById('opType');
    typeSelect.value = 'dingtalk';
    typeSelect.dispatchEvent(new window.Event('change', { bubbles: true }));
    expect(document.getElementById('opScopeConfirmed').checked).toBe(false);
    expect(document.getElementById('opScopeConfirmedDt').checked).toBe(false);

    // Reverting the type restores the saved confirmation.
    typeSelect.value = 'feishu';
    typeSelect.dispatchEvent(new window.Event('change', { bubbles: true }));
    expect(document.getElementById('opScopeConfirmed').checked).toBe(true);

    // Editing the app id resets it; reverting the value restores it.
    const appIdInput = document.getElementById('opAppId');
    appIdInput.value = 'other-app';
    appIdInput.dispatchEvent(new window.Event('input', { bubbles: true }));
    expect(document.getElementById('opScopeConfirmed').checked).toBe(false);
    appIdInput.value = 'cli_123';
    appIdInput.dispatchEvent(new window.Event('input', { bubbles: true }));
    expect(document.getElementById('opScopeConfirmed').checked).toBe(true);
  });

  it('rejects malformed or non-object dingtalk config_json payloads', async () => {
    const { app, window } = buildApp({ i18n: realAdminI18n() });
    const api = vi.fn().mockResolvedValue({});
    app.api = api;
    openDingtalkDialog(app, window);
    document.getElementById('opScopeConfirmedDt').checked = true;
    document.getElementById('opNativeRegistered').checked = true;
    document.getElementById('opConfigJson').value = '[1,2,3]';

    await app.saveProvider();

    expect(writeCalls(api)).toEqual([]);
    expect(document.getElementById('opError').textContent).toContain('must be valid JSON');
  });

  it('omtn shell with NO configured server cannot derive a browser callback and submits none (degenerate case)', async () => {
    const { app, window } = buildApp({ url: 'http://tauri.localhost/admin.html', shell: true });
    const api = vi.fn().mockResolvedValue({});
    app.api = api;
    openDingtalkDialog(app, window);
    document.getElementById('opScopeConfirmedDt').checked = true;
    document.getElementById('opNativeRegistered').checked = true;

    await app.saveProvider();

    // Degenerate shell (no omt_server_url): the derivation yields nothing —
    // the local origin must never leak in as a bogus callback. DingTalk is
    // exempt from the server's browser-callback gate, so the save proceeds
    // with an empty list. The with-base derivation is covered by
    // admin_oauth_server_callback.test.js.
    expect(api).toHaveBeenCalledWith('POST', '/api/v1/admin/oauth-providers', expect.objectContaining({
      redirect_uri: '',
      redirect_uris: { browser: [], desktop: [], android: [] },
      native_callback_supported: true,
    }));
  });
});

// issue #16 W4-03: the server stores provider_type as-is (only the id is
// charset-checked), and the page's click dispatcher acts on any [data-act]
// element. Two spots wrote server-provided strings into innerHTML unescaped.
describe('admin page escapes server-provided strings (W4-03)', () => {
  beforeEach(() => {
    vi.restoreAllMocks();
  });

  it('lists a stored provider type that carries markup as one inert option', () => {
    const { app } = buildApp();
    // Closes the type <select> and plants a delete button in the dialog.
    const payload = '"></option></select><button class="admin-btn danger" data-act="admin-delete-provider" data-arg-id="legacy">Delete me</button><option value="';
    app.showProviderDialog({
      id: 'legacy',
      display_name: 'Legacy',
      provider_type: payload,
      app_id: 'client-id',
    });

    const modal = document.getElementById('providerModal');
    // The dialog's own buttons carry other data-act values; nothing here
    // may act on the planted provider id, and no select was closed early.
    expect(modal.querySelectorAll('[data-act="admin-delete-provider"], [data-arg-id="legacy"]')).toHaveLength(0);
    expect(modal.querySelectorAll('select')).toHaveLength(1);
    const select = modal.querySelector('select#opType');
    // Four supported types, the stored one, then the custom entry.
    expect(select.options).toHaveLength(6);
    expect(select.options[4].value).toBe(payload);
    expect(select.options[4].textContent).toBe(payload);
    expect(select.options[5].value).toBe('_custom');
  });

  it('shows a failed startup check as text in the shell, not as markup', async () => {
    const { app, window } = buildApp({ shell: true });
    document.body.innerHTML = '<nav id="adminTabs"></nav><main id="adminContent"></main>';
    // Page-level helper the class resolves as a global in shell mode.
    global.SHELL_JWT = () => 'test-token';
    fetch.mockRejectedValue(new Error('auth status <img src=x onerror="window.__pwned=1">'));

    await app.init();

    const box = document.querySelector('.admin-shell-error');
    expect(box).not.toBeNull();
    expect(box.querySelector('img')).toBeNull();
    expect(window.__pwned).toBeUndefined();
    expect(document.getElementById('adminTabs').hidden).toBe(true);
    expect(box.textContent).toBe('auth status <img src=x onerror="window.__pwned=1">');
  });
});
