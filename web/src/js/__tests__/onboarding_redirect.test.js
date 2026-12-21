// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { readFileSync } from 'node:fs';
import { readSource } from './helpers/source.js';
import { OMT_I18N_DICTIONARIES } from '../i18n.js';

describe('onboarding.html bundled terminal navigation', () => {
  let replaceSpy;
  let invokeMock;
  let fetchMock;
  let configured;
  const pageSource = readSource('onboarding.html');
  const body = pageSource.replace(/<script[^>]*>[\s\S]*?<\/script>/g, '').match(/<body>([\s\S]*?)<\/body>/)[1];
  const loadPage = new Function(pageSource.match(/<script>([\s\S]*?)<\/script>/)[1]);
  const settle = () => vi.advanceTimersByTimeAsync(0);

  beforeEach(() => {
    vi.useFakeTimers();
    replaceSpy = vi.fn();
    configured = false;
    fetchMock = vi.fn(async () => ({
      ok: true,
      status: 200,
      json: async () => ({
        project_version: '3.40.1',
        protocol_version: '2.0.0',
      }),
    }));
    vi.stubGlobal('fetch', fetchMock);
    invokeMock = vi.fn(async (cmd, args) => {
      if (cmd === 'onboarding_get_server_url') {
        return configured ? 'https://example.com/omt4280/' : null;
      }
      if (cmd === 'onboarding_validate_server_url') {
        configured = true;
        return undefined;
      }
      throw new Error(`unexpected invoke: ${cmd} ${JSON.stringify(args || {})}`);
    });

    delete window.location;
    window.location = {
      href: 'tauri://localhost/onboarding.html',
      replace: replaceSpy,
    };
    window.__OMT_SHELL__ = {
      contract_version: 2,
      platform: 'android',
      mobile_shell: true,
      desktop_shell: false,
      local_assets: true,
    };
    window.__TAURI__ = { core: { invoke: invokeMock } };
  });

  afterEach(() => {
    delete window.__OMT_SHELL__;
    delete window.__OMT_SHELL_INVOKE__;
    delete window.__TAURI__;
    localStorage.removeItem('omt_lang');
    sessionStorage.clear();
    vi.unstubAllGlobals();
    vi.useRealTimers();
  });

  function runScript() {
    document.body.innerHTML = body;
    loadPage();
    return settle();
  }

  async function connect(url = 'https://example.com/omt4280/') {
    document.getElementById('server_url').value = url;
    document.getElementById('btn-omts').click();
    await settle();
  }

  function expectVersionProbe() {
    expect(fetchMock).toHaveBeenCalledWith(
      'https://example.com/omt4280/api/v1/version',
      { cache: 'no-store', signal: expect.any(AbortSignal) },
    );
  }

  it('opens the bundled terminal after validating the remote API root', async () => {
    await runScript();
    await connect();

    expect(invokeMock).toHaveBeenCalledWith('onboarding_validate_server_url', {
      url: 'https://example.com/omt4280/',
    });
    expectVersionProbe();
    expect(invokeMock).toHaveBeenCalledWith('onboarding_get_server_url');
    expect(replaceSpy).toHaveBeenCalledWith('tauri://localhost/terminal.html');
  });

  it('returns to an editable form when the version check stalls', async () => {
    fetchMock.mockImplementationOnce((_, { signal }) => new Promise((_, reject) => {
      signal.addEventListener('abort', () => reject(signal.reason));
    }));
    await runScript();
    await connect();
    expect(document.querySelector('#btn-omts').disabled).toBe(true);
    await vi.advanceTimersByTimeAsync(10000);
    expect(document.querySelector('#err-omts').textContent).toContain('10');
    expect(document.querySelector('#btn-omts').disabled).toBe(false);
    expect(invokeMock).not.toHaveBeenCalledWith('onboarding_validate_server_url', expect.anything());
    expect(replaceSpy).not.toHaveBeenCalled();
    await connect();
    expect(replaceSpy).toHaveBeenCalledOnce();
    expect(vi.getTimerCount()).toBe(0);
  });

  it.each(['server_url', 'account_alias'])('cancels a stale probe on %s edits even if its reply arrives late', async id => {
    let finish;
    fetchMock.mockImplementationOnce(() => new Promise(resolve => { finish = resolve; }));
    await runScript();
    await connect('https://previous.example.org/');
    const field = document.getElementById(id);
    field.value = id === 'server_url' ? 'https://example.com/omt4280/' : 'New name';
    field.dispatchEvent(new Event('input', { bubbles: true }));
    expect(fetchMock.mock.calls[0][1].signal.aborted).toBe(true);
    expect(document.querySelector('#btn-omts').disabled).toBe(false);
    await connect();
    finish({ ok: true, json: async () => ({ project_version: '1', protocol_version: '2' }) });
    await settle();
    expect(invokeMock.mock.calls.filter(([cmd]) => cmd === 'onboarding_validate_server_url'))
      .toEqual([['onboarding_validate_server_url', {
        url: 'https://example.com/omt4280/', ...(id === 'account_alias' && { alias: 'New name' }),
      }]]);
    expect(replaceSpy).toHaveBeenCalledOnce();
    expect(document.querySelector('#err-omts').textContent).toBe('');
    expect(vi.getTimerCount()).toBe(0);
  });

  it('prevents an overlapping handoff while saving, and unlocks every action on failure', async () => {
    window.location.search = '?edit=1';
    window.__OMT_SHELL__.local_direct_devices = true;
    await runScript();
    let fail;
    invokeMock.mockImplementationOnce(() => new Promise((_, reject) => { fail = reject; }));
    await connect();
    const controls = [...document.querySelectorAll('#step-omts input, #step-omts button')];
    expect(controls.every(field => field.disabled)).toBe(true);
    document.querySelector('#btn-return-workspace').click();
    document.querySelector('#btn-direct').click();
    expect(document.querySelector('#direct-device-form').hidden).toBe(true);
    fail(new Error('save failed'));
    await settle();
    expect(controls.every(field => !field.disabled)).toBe(true);
    expect(document.querySelector('#err-omts').textContent).toBe('save failed');
    expect(replaceSpy).not.toHaveBeenCalled();
  });

  it('stops a pending server check when the user adds a direct device instead', async () => {
    window.__OMT_SHELL__.local_direct_devices = true;
    fetchMock.mockImplementationOnce((_, { signal }) => new Promise((_, reject) => {
      signal.addEventListener('abort', () => reject(signal.reason));
    }));
    invokeMock.mockImplementation(async cmd => cmd === 'local_direct_device_list' ? [] : null);
    await runScript();
    await connect();
    document.querySelector('#btn-direct').click();
    await settle();
    expect(document.activeElement.id).toBe('direct-name');
    expect(document.querySelector('#err-omts').textContent).toBe('');
    expect(document.querySelector('#btn-omts').disabled).toBe(false);
    expect(invokeMock).not.toHaveBeenCalledWith('onboarding_validate_server_url', expect.anything());
    expect(replaceSpy).not.toHaveBeenCalled();
    expect(vi.getTimerCount()).toBe(0);
  });

  it.each([null, {}, { project_version: '1' }, { project_version: 1, protocol_version: 2 }])(
    'rejects an unexpected version response before saving %j', async value => {
      fetchMock.mockResolvedValueOnce({ ok: true, json: async () => value });
      await runScript();
      await connect();
      expect(document.querySelector('#err-omts').textContent).toContain('cannot be used');
      expect(document.querySelector('#btn-omts').disabled).toBe(false);
      expect(invokeMock).not.toHaveBeenCalledWith('onboarding_validate_server_url', expect.anything());
      expect(replaceSpy).not.toHaveBeenCalled();
    });

  it('keeps malformed input editable without calling the server or saving it', async () => {
    await runScript();
    await connect('https://');
    expect(document.querySelector('#err-omts').textContent).not.toBe('');
    expect(document.querySelector('#btn-omts').disabled).toBe(false);
    expect(fetchMock).not.toHaveBeenCalled();
    expect(invokeMock).not.toHaveBeenCalledWith('onboarding_validate_server_url', expect.anything());
  });

  it('keeps a typed address if the saved address arrives while editing', async () => {
    let finish;
    invokeMock.mockImplementation(cmd => cmd === 'onboarding_get_server_url'
      ? new Promise(resolve => { finish = resolve; }) : Promise.resolve(null));
    await runScript();
    const input = document.getElementById('server_url');
    input.value = 'https://edited.example.org/';
    finish('https://previous.example.org/');
    await settle();
    expect(input.value).toBe('https://edited.example.org/');
    expect(replaceSpy).not.toHaveBeenCalled();
    expect(fetchMock).not.toHaveBeenCalled();
  });

  it('does not navigate or reload over an edited desktop form', async () => {
    window.__OMT_SHELL__ = { desktop_shell: true };
    let finish;
    window.location.reload = vi.fn();
    invokeMock.mockImplementation(cmd => {
      if (cmd === 'onboarding_is_complete') return Promise.resolve(true);
      if (cmd === 'onboarding_get_server_url') return new Promise(resolve => { finish = resolve; });
      return Promise.resolve(null);
    });
    await runScript();
    document.getElementById('account_alias').dispatchEvent(new Event('input', { bubbles: true }));
    finish('https://previous.example.org/');
    await vi.advanceTimersByTimeAsync(8000);
    expect(replaceSpy).not.toHaveBeenCalled();
    expect(window.location.reload).not.toHaveBeenCalled();
    expect(document.getElementById('boot-status').classList.contains('visible')).toBe(false);
  });

  it('leaves the address out of the terminal URL while preserving unrelated query parameters', async () => {
    window.location.search = '?edit=1&account=https%3A%2F%2Fexample.com%2Fomt4280%2F&cdp=1';
    await runScript();
    expect(document.getElementById('server_url').value).toBe('https://example.com/omt4280/');
    document.getElementById('btn-omts').click();
    await settle();
    expect(replaceSpy).toHaveBeenCalledWith('tauri://localhost/terminal.html?cdp=1');
  });

  it('submits an alias only after composition is committed', async () => {
    await runScript();
    document.getElementById('server_url').value = 'https://example.com/omt4280/';
    const alias = document.getElementById('account_alias');
    alias.value = '  工作  ';
    const enter = () => alias.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter' }));
    alias.dispatchEvent(new Event('compositionend'));
    enter();
    expect(fetchMock).not.toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(101);
    enter();
    enter();
    await settle();
    expect(fetchMock).toHaveBeenCalledOnce();
    expect(invokeMock).toHaveBeenCalledWith('onboarding_validate_server_url', {
      url: 'https://example.com/omt4280/', alias: '工作',
    });
    expect(replaceSpy).toHaveBeenCalledOnce();
    localStorage.removeItem('omt_legacy_profile_name');
  });

  it('does not persist a server URL when the WebView cannot validate its API', async () => {
    fetchMock.mockResolvedValue({ ok: false, status: 502 });

    await runScript();
    await connect();

    expect(invokeMock).not.toHaveBeenCalledWith(
      'onboarding_validate_server_url',
      expect.anything(),
    );
    expect(document.getElementById('err-omts').textContent).toContain('502');
  });

  it('skips onboarding into the bundled terminal when a saved API root exists', async () => {
    invokeMock.mockImplementation(async (cmd) => {
      if (cmd === 'onboarding_get_server_url') return 'https://example.com/omt4280/';
      throw new Error(`unexpected invoke: ${cmd}`);
    });

    await runScript();

    expect(replaceSpy).toHaveBeenCalledWith('tauri://localhost/terminal.html');
    expect(invokeMock).not.toHaveBeenCalledWith('onboarding_is_complete');
    expect(
      invokeMock.mock.calls.filter(([cmd]) => cmd === 'onboarding_get_server_url'),
    ).toHaveLength(1);
  });

  it('reopens local direct devices after a cold start with no omts URL', async () => {
    window.__OMT_SHELL__.local_direct_devices = true;
    invokeMock.mockImplementation(async (cmd) => {
      if (cmd === 'onboarding_get_server_url') return null;
      if (cmd === 'local_direct_device_list') return [{ id: 'local_test' }];
      throw new Error(`unexpected invoke: ${cmd}`);
    });

    await runScript();

    expect(replaceSpy).toHaveBeenCalledWith('tauri://localhost/terminal.html');
    expect(fetchMock).not.toHaveBeenCalled();
  });

  it('preserves the current query string when opening the bundled terminal', async () => {
    window.location = {
      href: 'tauri://localhost/onboarding.html?cdp=1',
      search: '?cdp=1',
      replace: replaceSpy,
    };
    invokeMock.mockImplementation(async (cmd) => {
      if (cmd === 'onboarding_get_server_url') return 'https://example.com/omt4280/';
      throw new Error(`unexpected invoke: ${cmd}`);
    });

    await runScript();

    expect(replaceSpy).toHaveBeenCalledWith('tauri://localhost/terminal.html?cdp=1');
  });

  it('keeps the desktop shell on onboarding when its saved URL fails validation', async () => {
    window.__OMT_SHELL__ = {
      contract_version: 2,
      platform: 'linux',
      mobile_shell: false,
      desktop_shell: true,
      local_assets: true,
    };
    invokeMock.mockImplementation(async (cmd) => {
      if (cmd === 'onboarding_is_complete') return false;
      if (cmd === 'onboarding_get_server_url') return 'https://stale.example/omt4280/';
      throw new Error(`unexpected invoke: ${cmd}`);
    });
    fetchMock.mockRejectedValue(new TypeError('fetch network error'));

    await runScript();

    // The saved URL is auto-probed; the failure must surface its reason and
    // leave a usable Connect button instead of an idle prefilled form.
    expect(replaceSpy).not.toHaveBeenCalled();
    expect(document.getElementById('server_url').value)
      .toBe('https://stale.example/omt4280/');
    expect(document.getElementById('err-omts').textContent).toContain('fetch network error');
    expect(document.getElementById('btn-omts').disabled).toBe(false);
    expect(document.getElementById('boot-status').classList.contains('visible')).toBe(false);
  });

  it('auto-connects through the saved URL when the saved check fails', async () => {
    window.__OMT_SHELL__ = {
      contract_version: 2,
      platform: 'linux',
      mobile_shell: false,
      desktop_shell: true,
      local_assets: true,
    };
    invokeMock.mockImplementation(async (cmd) => {
      if (cmd === 'onboarding_is_complete') return false;
      if (cmd === 'onboarding_get_server_url') return 'https://example.com/omt4280/';
      if (cmd === 'onboarding_validate_server_url') return undefined;
      throw new Error(`unexpected invoke: ${cmd}`);
    });

    await runScript();

    expectVersionProbe();
    expect(invokeMock).toHaveBeenCalledWith('onboarding_validate_server_url', {
      url: 'https://example.com/omt4280/',
    });
    expect(replaceSpy).toHaveBeenCalledWith('tauri://localhost/terminal.html');
    expect(sessionStorage.omtOnboardingBootReloads).toBeUndefined();
  });

  it('reloads when a boot invoke never settles (cold-start dropped return)', async () => {
    // Sibling of loader issue #100 on Windows WebView2: right after
    // document.write swaps the business page in, an early invoke's return can
    // be dropped and the promise never settles. The guarded boot must time
    // out and reload instead of silently stalling on the onboarding form.
    window.__OMT_SHELL__ = {
      contract_version: 2,
      platform: 'windows',
      mobile_shell: false,
      desktop_shell: true,
      local_assets: true,
    };
    const reloadSpy = vi.fn();
    window.location.reload = reloadSpy;
    invokeMock.mockImplementation((cmd) => {
      if (cmd === 'onboarding_is_complete') return new Promise(() => {});
      if (cmd === 'onboarding_get_server_url') return Promise.resolve(null);
      if (cmd === 'storage_consume_notice') return Promise.resolve(null);
      if (cmd === 'omta_update_get_status') return Promise.resolve({});
      throw new Error(`unexpected invoke: ${cmd}`);
    });

    await runScript();
    // Not settled yet — no navigation, no reload before the guard fires.
    expect(replaceSpy).not.toHaveBeenCalled();
    expect(reloadSpy).not.toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(8000);

    expect(reloadSpy).toHaveBeenCalledTimes(1);
    expect(sessionStorage.omtOnboardingBootReloads).toBe('1');
    expect(replaceSpy).not.toHaveBeenCalled();
  });

  it('shows a one-time storage recovery notice before the user reconnects', async () => {
    invokeMock.mockImplementation(async (cmd) => {
      if (cmd === 'onboarding_is_complete') return false;
      if (cmd === 'onboarding_get_server_url') return null;
      if (cmd === 'storage_consume_notice') return 'secure_storage_reset';
      throw new Error(`unexpected invoke: ${cmd}`);
    });

    await runScript();

    expect(invokeMock).toHaveBeenCalledWith('storage_consume_notice');
    expect(document.getElementById('err-omts').textContent).toMatch(/secure|storage|reset/i);
  });

  it('uses the shell invoke bridge when legacy Tauri globals are unavailable', async () => {
    delete window.__TAURI__;
    window.__OMT_SHELL_INVOKE__ = invokeMock;

    await runScript();

    expect(invokeMock).toHaveBeenCalledWith('storage_consume_notice');
    expect(invokeMock).toHaveBeenCalledWith('onboarding_get_server_url');
    expect(invokeMock).not.toHaveBeenCalledWith('onboarding_is_complete');
  });

  it('stays on the entry form with the cached URL pre-filled when ?edit=1 (mobile)', async () => {
    window.location = {
      href: 'tauri://localhost/onboarding.html?edit=1',
      search: '?edit=1',
      replace: replaceSpy,
    };
    invokeMock.mockImplementation(async (cmd) => {
      if (cmd === 'onboarding_get_server_url') return 'https://example.com/omt4280/';
      throw new Error(`unexpected invoke: ${cmd}`);
    });

    await runScript();

    // ?edit=1 must NOT redirect to terminal, must NOT clear storage, and must
    // pre-fill the cached URL so the user can adjust it without re-typing.
    expect(replaceSpy).not.toHaveBeenCalled();
    expect(invokeMock).not.toHaveBeenCalledWith('storage_remove', expect.anything());
    expect(document.getElementById('server_url').value).toBe('https://example.com/omt4280/');
  });

  it('stays pre-filled on ?edit=1 even when onboarding is already complete (desktop)', async () => {
    window.__OMT_SHELL__ = {
      contract_version: 2,
      platform: 'linux',
      mobile_shell: false,
      desktop_shell: true,
      local_assets: true,
    };
    window.location = {
      href: 'tauri://localhost/onboarding.html?edit=1',
      search: '?edit=1',
      replace: replaceSpy,
    };
    invokeMock.mockImplementation(async (cmd) => {
      if (cmd === 'onboarding_is_complete') return true;
      if (cmd === 'onboarding_get_server_url') return 'https://example.com/omt4280/';
      throw new Error(`unexpected invoke: ${cmd}`);
    });

    await runScript();

    // Without ?edit=1 the desktop path re-opens the bundled terminal when
    // complete; ?edit=1 overrides that so the user actually reaches the form.
    expect(replaceSpy).not.toHaveBeenCalled();
    expect(invokeMock).not.toHaveBeenCalledWith('storage_remove', expect.anything());
    expect(document.getElementById('server_url').value).toBe('https://example.com/omt4280/');
  });

  describe('native refusals of the server root are shown translated', () => {
    const CODES = {
      server_url_has_query: 'native_error_server_url_has_query',
      server_url_has_fragment: 'native_error_server_url_has_fragment',
      server_url_has_credentials: 'native_error_server_url_has_credentials',
    };
    const dictionary = Object.assign({}, ...Object.values(OMT_I18N_DICTIONARIES));

    // The page's own generic hint for a known code without its sentence
    // (read from the page source, so the copy is not pinned here).
    function genericHint(lang) {
      const match = pageSource.match(/server_url_rejected:\s*\{\s*en:\s*'([^']*)',\s*zh:\s*'([^']*)'/);
      expect(match, 'the page carries a generic refusal hint in both languages').not.toBeNull();
      return lang === 'zh' ? match[2] : match[1];
    }

    async function bootToForm() {
      invokeMock.mockImplementation(async (cmd) => {
        if (cmd === 'onboarding_get_server_url' || cmd === 'onboarding_get_pending_server_url') {
          return null;
        }
        throw new Error(`unexpected invoke: ${cmd}`);
      });
      await runScript();
    }

    // The user typed a clean address, the WebView probe passed, and native
    // then refused to save it with `code: detail`.
    async function connectRefusedBy(code) {
      await bootToForm();
      invokeMock.mockImplementation(async (cmd, args) => {
        if (cmd === 'onboarding_validate_server_url') {
          throw new Error(`${code}: the server address must not carry a query string`);
        }
        throw new Error(`unexpected invoke: ${cmd} ${JSON.stringify(args || {})}`);
      });
      await connect();
      expect(invokeMock).toHaveBeenCalledWith('onboarding_validate_server_url', {
        url: 'https://example.com/omt4280/',
      });
      return document.getElementById('err-omts').textContent;
    }

    for (const lang of ['zh', 'en']) {
      for (const [code, key] of Object.entries(CODES)) {
        it(`${lang}: ${code} shows its sentence, not the key name`, async () => {
          localStorage.setItem('omt_lang', lang);
          const shown = await connectRefusedBy(code);
          expect(shown).toBe(dictionary[key][lang]);
          expect(shown).not.toContain('native_error_');
        });
      }
    }

    it('translates a native refusal after saving when opening the terminal fails', async () => {
      await bootToForm();
      invokeMock.mockImplementation(async cmd => {
        if (cmd === 'onboarding_get_server_url') throw new Error('server_url_has_query: detail');
      });
      await connect();
      expectVersionProbe();
      expect(invokeMock).toHaveBeenCalledWith('onboarding_validate_server_url', expect.anything());
      expect(document.querySelector('#err-omts').textContent).toBe(dictionary[CODES.server_url_has_query].en);
      expect(document.querySelector('#btn-omts').disabled).toBe(false);
      expect(replaceSpy).not.toHaveBeenCalled();
    });

    it('a refusal that is not a known code is shown as it came', async () => {
      const shown = await connectRefusedBy('some other error');
      expect(shown).toBe('some other error: the server address must not carry a query string');
    });

    it('a known code without its sentence shows the generic hint in the page language, never the key name', async () => {
      const runtime = window.__omtI18n;
      // A build whose inlined dictionary lacks the entry.
      const lacking = {};
      for (const [group, entries] of Object.entries(runtime.OMT_I18N_DICTIONARIES)) {
        lacking[group] = Object.fromEntries(
          Object.entries(entries).filter(([name]) => name !== CODES.server_url_has_query));
      }
      window.__omtI18n = { ...runtime, OMT_I18N_DICTIONARIES: lacking };
      try {
        for (const lang of ['zh', 'en']) {
          localStorage.setItem('omt_lang', lang);
          const shown = await connectRefusedBy('server_url_has_query');
          expect(shown, lang).toBe(genericHint(lang));
          expect(shown).not.toContain('native_error_');
        }
      } finally {
        window.__omtI18n = runtime;
      }
    });

    it('a page loaded without the shared runtime at all still shows the generic hint', async () => {
      const runtime = window.__omtI18n;
      delete window.__omtI18n;
      try {
        for (const lang of ['zh', 'en']) {
          localStorage.setItem('omt_lang', lang);
          const shown = await connectRefusedBy('server_url_has_credentials');
          expect(shown, lang).toBe(genericHint(lang));
        }
      } finally {
        window.__omtI18n = runtime;
      }
    });

    it('an address with embedded credentials is refused on the page, in its language, before any request', async () => {
      for (const lang of ['zh', 'en']) {
        localStorage.setItem('omt_lang', lang);
        await bootToForm();
        await connect('https://user:pw@example.com/omt4280/');

        expect(document.getElementById('err-omts').textContent)
          .toBe(dictionary[CODES.server_url_has_credentials][lang]);
        expect(document.getElementById('btn-omts').disabled).toBe(false);
      }
      // Neither the WebView probe nor native ever saw the address.
      expect(fetchMock).not.toHaveBeenCalled();
      expect(invokeMock).not.toHaveBeenCalledWith('onboarding_validate_server_url', expect.anything());
    });

    it('the built page keeps the three sentences through the dictionary pruning', () => {
      // scripts/render-i18n-html.py inlines only the dictionary entries a
      // page NAMES, so a literal dropped from the page would silently take
      // its sentence with it. Needs `make assemble`, like the CSP meta test.
      const built = readFileSync('static/onboarding.html', 'utf8');
      for (const key of Object.values(CODES)) {
        expect(built, `${key}.zh`).toContain(dictionary[key].zh);
        expect(built, `${key}.en`).toContain(dictionary[key].en);
      }
    });
  });
});
