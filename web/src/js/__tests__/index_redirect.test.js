// @vitest-environment jsdom
import { describe, it, expect, beforeEach, vi } from 'vitest';

describe('index.html redirect', () => {
  let locationReplaceSpy;
  beforeEach(() => {
    document.body.innerHTML = '<p id="msg">Loading...</p>';
    // jsdom doesn't implement location.replace; stub it.
    locationReplaceSpy = vi.fn();
    delete window.location;
    window.location = {
      href: 'https://x.y/omt-prod/',
      // Derived, not live: the shell probes below read hostname/protocol
      // directly, so the stub must carry them for those tests to be honest.
      hostname: 'x.y',
      protocol: 'https:',
      hash: '',
      replace: locationReplaceSpy,
    };
    window.localStorage.clear();
    for (const flag of ['__TAURI_INTERNALS__', '__TAURI__', '__OMT_SHELL_INVOKE__', '__OMT_SHELL__']) {
      delete window[flag];
    }
    global.fetch = vi.fn();
  });

  async function runScript(route = undefined) {
    if (route !== undefined) {
      window.location.href = 'https://x.y/omt-prod/?page=' + route;
    }
    // Load index.html inline script by loading the file and eval'ing the body.
    const fs = await import('node:fs');
    const html = fs.readFileSync('src/index.html', 'utf8');
    const scriptMatch = html.match(/<script>([\s\S]*?)<\/script>/);
    // The inline script is wrapped in (async () => { ... })(); — extract the
    // inner body so we can await it directly. Otherwise the outer IIFE's
    // returned promise is discarded and the test resumes before fetch resolves.
    const inner = scriptMatch[1].match(/\(async \(\) => \{([\s\S]*)\}\)\(\);/)[1];
    // Execute in the jsdom window context.
    const AsyncFn = Object.getPrototypeOf(async()=>{}).constructor;
    await new AsyncFn(inner)();
  }

  it.each(['terminal', 'admin', 'trusted_devices'])('requires the app for %s', async route => {
    await runScript(route);
    expect(global.fetch).not.toHaveBeenCalled();
    expect(locationReplaceSpy).not.toHaveBeenCalled();
    expect(document.getElementById('msg').textContent).toContain('Oh My Term');
  });

  it('in a shell, routes to terminal.html without touching metainfo', async () => {
    window.__TAURI_INTERNALS__ = { invoke: vi.fn() };
    await runScript();
    expect(global.fetch).not.toHaveBeenCalled();
    expect(locationReplaceSpy).toHaveBeenCalledWith('terminal.html');
  });

  it('in a shell, ?page=admin routes to admin.html', async () => {
    window.__TAURI_INTERNALS__ = { invoke: vi.fn() };
    await runScript('admin');
    expect(global.fetch).not.toHaveBeenCalled();
    expect(locationReplaceSpy).toHaveBeenCalledWith('admin.html');
  });

  it('in a shell, the metainfo trusted_devices key maps to trusted-devices.html', async () => {
    window.__TAURI_INTERNALS__ = { invoke: vi.fn() };
    await runScript('trusted_devices');
    expect(locationReplaceSpy).toHaveBeenCalledWith('trusted-devices.html');
  });

  it('in a shell, extra query params and the hash survive the redirect', async () => {
    window.__TAURI_INTERNALS__ = { invoke: vi.fn() };
    window.location.href = 'https://x.y/omt-prod/?page=admin&foo=bar#sec';
    await runScript();
    expect(locationReplaceSpy).toHaveBeenCalledWith('admin.html?foo=bar#sec');
  });

  it('in a shell, an unknown route still errors without redirecting', async () => {
    window.__TAURI_INTERNALS__ = { invoke: vi.fn() };
    await runScript('unknown_route');
    expect(global.fetch).not.toHaveBeenCalled();
    expect(locationReplaceSpy).not.toHaveBeenCalled();
    expect(document.getElementById('msg').textContent).toContain('Unknown page');
  });

  it.each([
    ['__TAURI__', () => { window.__TAURI__ = { core: { invoke: vi.fn() } }; }],
    ['__OMT_SHELL_INVOKE__', () => { window.__OMT_SHELL_INVOKE__ = vi.fn(); }],
  ])('detects the shell via %s alone', async (_name, plant) => {
    plant();
    await runScript();
    expect(global.fetch).not.toHaveBeenCalled();
    expect(locationReplaceSpy).toHaveBeenCalledWith('terminal.html');
  });

  it.each(['toString', '__proto__'])(
    'in a shell, prototype route %s does not become a redirect target',
    async (route) => {
      window.__TAURI_INTERNALS__ = { invoke: vi.fn() };
      await runScript(route);
      expect(locationReplaceSpy).not.toHaveBeenCalled();
      expect(document.getElementById('msg').textContent).toContain('Unknown page');
    },
  );
});
