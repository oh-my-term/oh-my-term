// @vitest-environment jsdom
import { describe, expect, it, vi } from 'vitest';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

import {
  consumeOauthReturnHash,
  detectTauriHost,
  invokeCommand,
  installWindowTitleSync,
  isLegacyTauriBusinessMode,
  isShellMode,
  nativeIdentityBridgeAvailable,
  notifyOmtaReady,
  openExternalUrl,
  openSplitWindow,
  readShellInfo,
  runOmtaStartupUpdatePolicy,
  softKeyboardCapable,
} from '../shell_bridge.js';

describe('shell bridge contract', () => {
  it('feature-detects native Split View restoration separately from multiple windows', () => {
    const raw = { desktop_shell: true, split_view: true, split_windows: true };
    expect(readShellInfo({ __OMT_SHELL__: raw }).shared_device_mux).toBe(false);
    expect(readShellInfo({ __OMT_SHELL__: { ...raw, shared_device_mux: true } }).shared_device_mux).toBe(true);
    expect(readShellInfo({ __OMT_SHELL__: raw }).split_window_restore).toBe(false);
    expect(readShellInfo({ __OMT_SHELL__: { ...raw, split_window_restore: true } }).split_window_restore).toBe(true);
  });
  it('allows the in-page Split View on older iPad and Android shells', () => {
    for (const platform of ['ios', 'android']) {
      const raw = { platform, mobile_shell: true };
      expect(readShellInfo({ __OMT_SHELL__: raw }).split_view).toBe(true);
      expect(readShellInfo({ __OMT_SHELL__: { ...raw, split_view: false } }).split_view).toBe(false);
    }
    expect(readShellInfo({ __OMT_SHELL__: { platform: 'macos', desktop_shell: true } }).split_view).toBe(false);
  });

  it('passes the layout ID only to a desktop shell with multiple Split View windows', async () => {
    const invoke = vi.fn().mockResolvedValue(undefined);
    const win = { __OMT_SHELL_INVOKE__: invoke,
      __OMT_SHELL__: { desktop_shell: true, split_view: true, split_windows: true } };
    const layoutId = 'a'.repeat(32);
    await expect(openSplitWindow(win, readShellInfo(win), layoutId)).resolves.toBe(true);
    expect(invoke).toHaveBeenLastCalledWith('open_terminal_window', {
      sessionId: null, split: true, splitLayout: layoutId,
    });
    delete win.__OMT_SHELL__.split_windows;
    await expect(openSplitWindow(win, readShellInfo(win), layoutId)).resolves.toBe(true);
    expect(invoke).toHaveBeenLastCalledWith('open_terminal_window', { sessionId: null, split: true });
  });

  it('consumes only a complete native OAuth code return', () => {
    const replaceState = vi.fn();
    const state = 'a'.repeat(64);
    const win = {
      location: {
        hash: `#oauth_code=provider-code&oauth_state=${state}&oauth_provider=github&oauth_purpose=login`,
        pathname: '/terminal.html',
        search: '',
      },
      history: { replaceState },
    };
    expect(consumeOauthReturnHash(win)).toEqual({
      code: 'provider-code',
      state,
      provider: 'github',
      purpose: 'login',
    });
    expect(replaceState).toHaveBeenCalledWith(null, '', '/terminal.html');
  });

  it('does not accept a JWT fragment from a remote callback', () => {
    const win = {
      location: { hash: '#token=attacker.jwt', pathname: '/terminal.html', search: '' },
      history: { replaceState: vi.fn() },
    };
    expect(consumeOauthReturnHash(win)).toBeNull();
  });

  it('treats versioned __OMT_SHELL__ as shell mode instead of legacy tauri mode', () => {
    const win = {
      __TAURI__: { core: {} },
      __OMT_SHELL__: {
        contract_version: 2,
        platform: 'android',
        mobile_shell: true,
        local_assets: true,
        soft_keyboard_capable: true,
        ws_proxy_available: true,
      },
      location: { hostname: 'example.com', protocol: 'https:' },
    };

    const info = readShellInfo(win);
    expect(detectTauriHost(win)).toBe(true);
    expect(isShellMode(info)).toBe(true);
    expect(isLegacyTauriBusinessMode(win, info)).toBe(false);
    expect(softKeyboardCapable(win, info)).toBe(true);
    expect(info.local_assets).toBe(true);
    // No agent bits injected (older omtn) → null, not a partial object.
    expect(info.agent).toBe(null);
  });

  it('maps the omt agent capability bits through to shell info', () => {
    const win = {
      __OMT_SHELL__: {
        contract_version: 2,
        platform: 'android',
        mobile_shell: true,
        agent: { secrets: true, http: true, http_cancel: true, fs: true, mcp: 'yes' /* non-bool → false */ },
      },
      location: { hostname: 'example.com', protocol: 'https:' },
    };
    const info = readShellInfo(win);
    expect(info.agent).toEqual({ secrets: true, http: true, http_cancel: true, fs: true, mcp: false, bash: false });
  });

  it('strictly allowlists the ephemeral_shell mobile capability bit', () => {
    expect(readShellInfo({ __OMT_SHELL__: { mobile_shell: true } }).ephemeral_shell).toBe(false);
    expect(readShellInfo({ __OMT_SHELL__: { mobile_shell: true, ephemeral_shell: 'yes' } }).ephemeral_shell).toBe(false);
    expect(readShellInfo({ __OMT_SHELL__: { mobile_shell: true, ephemeral_shell: true } }).ephemeral_shell).toBe(true);
  });

  it('maps the global_shortcut capability bit (absent on older omtn/mobile)', () => {
    // Desktop omtn advertises OS-level shortcut registration; without this
    // mapping the whole shortcuts-global row reads "unavailable" even though
    // the native command exists.
    const desktop = readShellInfo({
      __OMT_SHELL__: { contract_version: 4, platform: 'windows', desktop_shell: true, global_shortcut: true },
      location: { hostname: 'example.com', protocol: 'https:' },
    });
    expect(desktop.global_shortcut).toBe(true);
    const mobile = readShellInfo({
      __OMT_SHELL__: { contract_version: 4, platform: 'android', mobile_shell: true },
      location: { hostname: 'example.com', protocol: 'https:' },
    });
    expect(mobile.global_shortcut).toBe(false);
  });

  it('maps the installer_channel capability bit (Channel progress transport)', () => {
    const desktop = readShellInfo({
      __OMT_SHELL__: { contract_version: 4, platform: 'windows', desktop_shell: true, installer_channel: true },
      location: { hostname: 'example.com', protocol: 'https:' },
    });
    expect(desktop.installer_channel).toBe(true);
    const older = readShellInfo({
      __OMT_SHELL__: { contract_version: 4, platform: 'macos', desktop_shell: true },
      location: { hostname: 'example.com', protocol: 'https:' },
    });
    expect(older.installer_channel).toBe(false);
  });

  it('maps the installer_apk and installer_reveal capability bits', () => {
    const androidApk = readShellInfo({
      __OMT_SHELL__: { contract_version: 5, platform: 'android', mobile_shell: true, installer_apk: true, installer_channel: true },
      location: { hostname: 'example.com', protocol: 'https:' },
    });
    expect(androidApk.installer_apk).toBe(true);
    expect(androidApk.installer_reveal).toBe(false);
    const desktopReveal = readShellInfo({
      __OMT_SHELL__: { contract_version: 5, platform: 'windows', desktop_shell: true, installer_channel: true, installer_reveal: true },
      location: { hostname: 'example.com', protocol: 'https:' },
    });
    expect(desktopReveal.installer_apk).toBe(false);
    expect(desktopReveal.installer_reveal).toBe(true);
    // Older omtn injects neither field — both bits default false.
    const older = readShellInfo({
      __OMT_SHELL__: { contract_version: 4, platform: 'windows', desktop_shell: true },
      location: { hostname: 'example.com', protocol: 'https:' },
    });
    expect(older.installer_apk).toBe(false);
    expect(older.installer_reveal).toBe(false);
  });

  it('maps the oauth_session capability bit (auto-return consent surface)', () => {
    // omtn-android/omtn-ios advertise the ASWebAuthenticationSession /
    // intent-filter surface; omta routes the authorize handoff through
    // open_oauth_session only when this bit is set.
    const mobile = readShellInfo({
      __OMT_SHELL__: { contract_version: 6, platform: 'ios', mobile_shell: true, oauth_session: true },
      location: { hostname: 'example.com', protocol: 'https:' },
    });
    expect(mobile.oauth_session).toBe(true);
    // Desktop shells keep the tauri.localhost navigation hijack as their
    // return path and never advertise the bit.
    const desktop = readShellInfo({
      __OMT_SHELL__: { contract_version: 6, platform: 'windows', desktop_shell: true },
      location: { hostname: 'example.com', protocol: 'https:' },
    });
    expect(desktop.oauth_session).toBe(false);
    // Older omtn injects neither field — bit defaults false (manual Done).
    const older = readShellInfo({
      __OMT_SHELL__: { contract_version: 5, platform: 'android', mobile_shell: true },
      location: { hostname: 'example.com', protocol: 'https:' },
    });
    expect(older.oauth_session).toBe(false);
  });

  it('falls back to legacy business-tauri mode when no shell contract is injected', () => {
    const win = {
      __TAURI__: { core: {} },
      location: { hostname: 'tauri.localhost', protocol: 'tauri:' },
    };

    const info = readShellInfo(win);
    expect(info).toBeNull();
    expect(detectTauriHost(win)).toBe(true);
    expect(isLegacyTauriBusinessMode(win, info)).toBe(true);
    expect(softKeyboardCapable(win, info)).toBe(false);
  });

  it('keeps browser mobile soft keyboard enabled without any tauri host', () => {
    const win = {
      location: { hostname: 'example.com', protocol: 'https:' },
    };

    expect(detectTauriHost(win)).toBe(false);
    expect(softKeyboardCapable(win, null)).toBe(true);
  });

  it('forwards desktop shell title changes to the native window title bridge', async () => {
    document.head.innerHTML = '<title>Oh My Term</title>';
    document.title = 'Oh My Term';
    const invoke = vi.fn(async () => undefined);
    const win = {
      __TAURI__: { core: { invoke } },
      __OMT_SHELL__: {
        contract_version: 1,
        platform: 'windows',
        desktop_shell: true,
      },
      document,
      location: { hostname: 'tauri.localhost', protocol: 'tauri:' },
      MutationObserver,
      setTimeout,
      clearTimeout,
    };

    const dispose = installWindowTitleSync(win);
    document.title = 'build shell [Alpha]';
    await new Promise((resolve) => setTimeout(resolve, 0));
    dispose?.();

    expect(invoke).toHaveBeenCalledWith('shell_set_window_title', {
      title: 'build shell [Alpha]',
    });
  });

  it('exposes the native identity bridge for desktop and mobile tauri shells', () => {
    const desktopWin = {
      __TAURI__: { core: { invoke: vi.fn() } },
      __OMT_SHELL__: {
        contract_version: 1,
        platform: 'macos',
        desktop_shell: true,
      },
      location: { hostname: 'tauri.localhost', protocol: 'tauri:' },
    };
    const androidWin = {
      __TAURI__: { core: { invoke: vi.fn() } },
      __OMT_SHELL__: {
        contract_version: 1,
        platform: 'android',
        mobile_shell: true,
      },
      location: { hostname: 'tauri.localhost', protocol: 'tauri:' },
    };

    expect(nativeIdentityBridgeAvailable(desktopWin, readShellInfo(desktopWin))).toBe(true);
    expect(nativeIdentityBridgeAvailable(androidWin, readShellInfo(androidWin))).toBe(true);
    expect(nativeIdentityBridgeAvailable({
      __TAURI__: { core: { invoke: vi.fn() } },
      location: { hostname: 'tauri.localhost', protocol: 'tauri:' },
    }, null)).toBe(true);
  });

  it('does not claim a native identity bridge when a shell has no invoke bridge', () => {
    const androidWin = {
      __OMT_SHELL__: {
        contract_version: 1,
        platform: 'android',
        mobile_shell: true,
      },
      location: { hostname: 'tauri.localhost', protocol: 'tauri:' },
    };

    expect(nativeIdentityBridgeAvailable(androidWin, readShellInfo(androidWin))).toBe(false);
  });

  it('uses the injected shell invoke bridge on remote desktop shell pages', async () => {
    const invoke = vi.fn(async () => undefined);
    const remoteShellWin = {
      __OMT_SHELL__: {
        contract_version: 1,
        platform: 'macos',
        desktop_shell: true,
      },
      __OMT_SHELL_INVOKE__: invoke,
      location: { hostname: 'example.com', protocol: 'https:' },
    };

    expect(detectTauriHost(remoteShellWin)).toBe(true);
    expect(nativeIdentityBridgeAvailable(remoteShellWin, readShellInfo(remoteShellWin))).toBe(true);
    expect(invokeCommand(remoteShellWin)).toBe(invoke);
  });

  it('reports a successfully initialized omta version to omtn', async () => {
    const invoke = vi.fn(async () => undefined);
    const win = {
      __OMT_SHELL__: { contract_version: 2, local_assets: true },
      __OMT_SHELL_INVOKE__: invoke,
      __OMT_WEB_ASSETS_VERSION__: '3.41.3',
    };

    await notifyOmtaReady(win);

    expect(invoke).toHaveBeenCalledWith('omta_ready', { version: '3.41.3' });
  });

  it('falls back to omta_update_get_status when no version global was injected', async () => {
    // Real shells never inject __OMT_WEB_ASSETS_VERSION__ (only onboarding's
    // two-step pattern worked). Depending on the global alone made
    // omta_ready report failure forever → native watchdog rollback+reload
    // every 30s (observed on omtn-ios simulator, 2026-08-31).
    let commands = [];
    const invoke = vi.fn(async (cmd, args) => {
      commands.push([cmd, args]);
      if (cmd === 'omta_update_get_status') return { current_version: '3.52.42' };
      return undefined;
    });
    const win = {
      __OMT_SHELL__: { contract_version: 5, local_assets: true },
      __OMT_SHELL_INVOKE__: invoke,
    };

    const ready = await notifyOmtaReady(win);

    expect(ready).toBe(true);
    expect(commands).toContainEqual(['omta_update_get_status', undefined]);
    expect(invoke).toHaveBeenCalledWith('omta_ready', { version: '3.52.42' });
  });

  it('stays silent when the status fallback yields no version', async () => {
    // Old omtn builds may reject omta_update_get_status, and a status without
    // a semver current_version is not trustworthy either — both must not
    // produce an omta_ready call with a bogus version.
    const invoke = vi.fn(async (cmd) => {
      if (cmd === 'omta_update_get_status') return { current_version: '' };
      return undefined;
    });
    const win = {
      __OMT_SHELL__: { contract_version: 5, local_assets: true },
      __OMT_SHELL_INVOKE__: invoke,
    };

    const ready = await notifyOmtaReady(win);

    expect(ready).toBe(false);
    expect(invoke).not.toHaveBeenCalledWith('omta_ready', expect.anything());
  });

  it('trusts omta_update_get_status over a stale injected version global (gitea#19)', async () => {
    // omtn-android 3.86.25 injects __OMT_WEB_ASSETS_VERSION__ at BUILD time;
    // after an OTA activates a newer page the global still carries the OLD
    // version, so reporting it made mark_ready version-mismatch forever and
    // the watchdog quarantined every OTA (measured on emulator, 2026-09-17).
    // The updater's own status is the only authority; the global is a
    // fallback for shells without the get_status command.
    const invoke = vi.fn(async (cmd) => {
      if (cmd === 'omta_update_get_status') return { current_version: '3.72.20' };
      return undefined;
    });
    const win = {
      __OMT_SHELL__: { contract_version: 5, local_assets: true },
      __OMT_SHELL_INVOKE__: invoke,
      __OMT_WEB_ASSETS_VERSION__: '3.72.18', // stale build-time injection
    };

    const ready = await notifyOmtaReady(win);

    expect(ready).toBe(true);
    expect(invoke).toHaveBeenCalledWith('omta_ready', { version: '3.72.20' });
    expect(invoke).not.toHaveBeenCalledWith('omta_ready', { version: '3.72.18' });
  });

  it('re-sends omta_ready while the shell reports it was not committed', async () => {
    // Hot-swap lock window: the shell answers false (mark_ready try_lock lost
    // the race). The page must re-send with backoff instead of giving up —
    // a dropped ready means a good bundle gets watchdog-quarantined.
    vi.useFakeTimers();
    try {
      let readySends = 0;
      const invoke = vi.fn(async (cmd) => {
        if (cmd !== 'omta_ready') return {}; // omta_update_get_status etc.
        readySends += 1;
        return readySends < 3 ? false : true;
      });
      const win = {
        __OMT_SHELL__: { contract_version: 5, local_assets: true },
        __OMT_SHELL_INVOKE__: invoke,
        __OMT_WEB_ASSETS_VERSION__: '3.41.3',
      };

      const ready = notifyOmtaReady(win);
      await vi.advanceTimersByTimeAsync(400);
      // Still inside the first backoff (500ms) — only one send so far.
      expect(readySends).toBe(1);
      await vi.advanceTimersByTimeAsync(4000);
      await expect(ready).resolves.toBe(true);

      expect(readySends).toBe(3);
    } finally {
      vi.useRealTimers();
    }
  });

  it('gives up re-sending after the bounded retry budget', async () => {
    vi.useFakeTimers();
    try {
      let readySends = 0;
      const invoke = vi.fn(async (cmd) => {
        if (cmd !== 'omta_ready') return {}; // omta_update_get_status etc.
        readySends += 1;
        return false;
      });
      const win = {
        __OMT_SHELL__: { contract_version: 5, local_assets: true },
        __OMT_SHELL_INVOKE__: invoke,
        __OMT_WEB_ASSETS_VERSION__: '3.41.3',
      };

      const ready = notifyOmtaReady(win);
      await vi.advanceTimersByTimeAsync(20000);
      await expect(ready).resolves.toBe(false);

      expect(readySends).toBe(5);
    } finally {
      vi.useRealTimers();
    }
  });

  it('does not report readiness outside a local omtn runtime', async () => {
    const invoke = vi.fn(async () => undefined);
    const win = {
      __OMT_SHELL__: { contract_version: 2, local_assets: false },
      __OMT_SHELL_INVOKE__: invoke,
      __OMT_WEB_ASSETS_VERSION__: '3.41.3',
    };

    await notifyOmtaReady(win);

    expect(invoke).not.toHaveBeenCalled();
  });

  it('waits for the native bridge to be injected on cold start before reporting readiness', async () => {
    // cold-start 桥竞态：invoke 在 DOMContentLoaded 时尚未注入，ready 应短轮询
    // 等它就绪，而不是立即放弃（否则好版本会被假阳性拉黑）。
    vi.useFakeTimers();
    try {
      const invoke = vi.fn(async () => undefined);
      const win = {
        __OMT_SHELL__: { contract_version: 2, local_assets: true },
        __OMT_WEB_ASSETS_VERSION__: '3.41.3',
      };

      const ready = notifyOmtaReady(win);
      // 桥还没就绪时，轮询不应触发 omta_ready。
      await vi.advanceTimersByTimeAsync(120);
      expect(invoke).not.toHaveBeenCalled();
      // 桥就绪后，下一轮轮询发出 omta_ready。
      win.__OMT_SHELL_INVOKE__ = invoke;
      await vi.advanceTimersByTimeAsync(60);
      await ready;

      expect(invoke).toHaveBeenCalledWith('omta_ready', { version: '3.41.3' });
    } finally {
      vi.useRealTimers();
    }
  });

  it('gives up after the bridge poll deadline without throwing', async () => {
    vi.useFakeTimers();
    try {
      const invoke = vi.fn(async () => undefined);
      const win = {
        __OMT_SHELL__: { contract_version: 2, local_assets: true },
        __OMT_WEB_ASSETS_VERSION__: '3.41.3',
      };

      const ready = notifyOmtaReady(win);
      await vi.advanceTimersByTimeAsync(5000);
      await expect(ready).resolves.toBe(false);

      expect(invoke).not.toHaveBeenCalled();
    } finally {
      vi.useRealTimers();
    }
  });

  it('strictly allowlists official_mirror_auto capability bit', () => {
    expect(readShellInfo({ __OMT_SHELL__: { mobile_shell: true } }).official_mirror_auto).toBe(false);
    expect(readShellInfo({ __OMT_SHELL__: { mobile_shell: true, official_mirror_auto: 'yes' } }).official_mirror_auto).toBe(false);
    expect(readShellInfo({ __OMT_SHELL__: { mobile_shell: true, official_mirror_auto: true } }).official_mirror_auto).toBe(true);
  });

  it('runs a daily startup update probe by default (once per local day) on contract 4 shells', async () => {
    const invoke = vi.fn(async () => ({ state: 'available', latest_version: '5.12.0' }));
    const storage = new Map();
    const session = new Map();
    const makeWin = () => ({
      __OMT_SHELL__: { contract_version: 4, local_assets: true },
      __OMT_SHELL_INVOKE__: invoke,
      localStorage: {
        getItem: (key) => storage.get(key) ?? null,
        setItem: (key, value) => storage.set(key, String(value)),
      },
      sessionStorage: {
        getItem: (key) => session.get(key) ?? null,
        setItem: (key, value) => session.set(key, String(value)),
      },
    });

    // Absent preference => enabled by default; probes via omta_update_probe.
    expect(await runOmtaStartupUpdatePolicy(makeWin())).toEqual({ state: 'available', latest_version: '5.12.0' });
    expect(invoke).toHaveBeenCalledTimes(1);
    expect(invoke).toHaveBeenCalledWith('omta_update_probe');

    // Second launch on the SAME day (even with fresh sessionStorage) skips.
    session.clear();
    expect(await runOmtaStartupUpdatePolicy(makeWin())).toBeNull();
    expect(invoke).toHaveBeenCalledTimes(1);

    // Next day (stored day is stale) runs again.
    storage.set('omt_omta_auto_check_last_day', '2000-01-01');
    expect(await runOmtaStartupUpdatePolicy(makeWin())).toEqual({ state: 'available', latest_version: '5.12.0' });
    expect(invoke).toHaveBeenCalledTimes(2);
  });

  it('supports Auto mirror selection during daily startup check when official_mirror_auto is set', async () => {
    const calls = [];
    const invoke = vi.fn(async (cmd, args) => {
      calls.push([cmd, args]);
      if (cmd === 'omta_update_channel_validate') {
        if (String(args?.manifestUrl || '').includes('gitee.com')) {
          return { latest_version: '5.12.0', pubkey_fingerprint: 'fp' };
        }
        throw new Error('github unreachable');
      }
      if (cmd === 'omta_update_get_config') {
        return {
          update_enabled: true,
          manifest_url: 'https://github.com/oh-my-term/release-omta/releases/latest/download/omta-update.json',
          allow_http: false,
        };
      }
      if (cmd === 'omta_update_set_config') return { update_enabled: true };
      if (cmd === 'omta_update_probe') return { state: 'available', latest_version: '5.12.0' };
      return null;
    });
    const storage = new Map();
    const session = new Map();
    const win = {
      __OMT_SHELL__: { contract_version: 4, local_assets: true, official_mirror_auto: true },
      __OMT_SHELL_INVOKE__: invoke,
      localStorage: {
        getItem: (key) => storage.get(key) ?? null,
        setItem: (key, value) => storage.set(key, String(value)),
      },
      sessionStorage: {
        getItem: (key) => session.get(key) ?? null,
        setItem: (key, value) => session.set(key, String(value)),
      },
    };

    const status = await runOmtaStartupUpdatePolicy(win);
    expect(status).toEqual({ state: 'available', latest_version: '5.12.0' });
    expect(storage.get('omt_auto_mirror_resolved')).toBe('builtin:gitee');
    const setCfg = calls.find(([c]) => c === 'omta_update_set_config');
    expect(setCfg?.[1]?.config?.manifest_url).toBe('https://gitee.com/oh-my-term/release-omta/releases/download/latest/omta-update.json');
    expect(calls.some(([c]) => c === 'omta_update_probe')).toBe(true);
  });

  it('skips the startup auto-check on an explicit opt-out value', async () => {
    const invoke = vi.fn();
    const win = {
      __OMT_SHELL__: { contract_version: 4, local_assets: true },
      __OMT_SHELL_INVOKE__: invoke,
      localStorage: { getItem: (key) => (key === 'omt_omta_auto_check_enabled' ? '0' : null) },
      sessionStorage: { getItem: () => null, setItem: vi.fn() },
    };

    expect(await runOmtaStartupUpdatePolicy(win)).toBeNull();
    expect(invoke).not.toHaveBeenCalled();
  });

  it('does not burn the daily auto-check on a failed attempt', async () => {
    const invoke = vi.fn()
      .mockRejectedValueOnce(new Error('manifest unreachable'))
      .mockResolvedValueOnce({ state: 'up_to_date' });
    const storage = new Map();
    const session = new Map();
    const win = {
      __OMT_SHELL__: { contract_version: 4, local_assets: true },
      __OMT_SHELL_INVOKE__: invoke,
      localStorage: {
        getItem: (key) => storage.get(key) ?? null,
        setItem: (key, value) => storage.set(key, String(value)),
      },
      sessionStorage: {
        getItem: (key) => session.get(key) ?? null,
        setItem: (key, value) => session.set(key, String(value)),
      },
    };

    expect(await runOmtaStartupUpdatePolicy(win)).toBeNull();
    expect(storage.get('omt_omta_auto_check_last_day')).toBeUndefined();
    expect(await runOmtaStartupUpdatePolicy(win)).toEqual({ state: 'up_to_date' });
    expect(storage.get('omt_omta_auto_check_last_day')).toMatch(/^\d{4}-\d{2}-\d{2}$/);
    expect(await runOmtaStartupUpdatePolicy(win)).toBeNull();
    expect(invoke).toHaveBeenCalledTimes(2);
  });

  it('leaves startup update policy to legacy omtn when contract is below 4', async () => {
    const invoke = vi.fn();
    const win = {
      __OMT_SHELL__: { contract_version: 3, local_assets: true },
      __OMT_SHELL_INVOKE__: invoke,
      localStorage: { getItem: () => '1' },
      sessionStorage: { getItem: () => null, setItem: vi.fn() },
    };

    expect(await runOmtaStartupUpdatePolicy(win)).toBeNull();
    expect(invoke).not.toHaveBeenCalled();
  });

  it('routes mobile shell external URLs through open_external_url when the omtn build has it', async () => {
    const invoke = vi.fn(async () => undefined);
    const win = {
      __OMT_SHELL__: { contract_version: 4, mobile_shell: true },
      __OMT_SHELL_INVOKE__: invoke,
      open: vi.fn(),
    };

    await openExternalUrl(win, readShellInfo(win), { url: 'https://example.com/dist/app.apk' });

    expect(invoke).toHaveBeenCalledWith('open_external_url', {
      url: 'https://example.com/dist/app.apk',
    });
    expect(win.open).not.toHaveBeenCalled();
  });

  it('falls back to window.open when the omtn build lacks open_external_url (invoke rejects)', async () => {
    const invoke = vi.fn(async () => { throw new Error('command open_external_url not found'); });
    const win = {
      __OMT_SHELL__: { contract_version: 4, mobile_shell: true },
      __OMT_SHELL_INVOKE__: invoke,
      open: vi.fn(),
    };

    await openExternalUrl(win, readShellInfo(win), { url: 'https://example.com/dist/app.apk' });

    expect(invoke).toHaveBeenCalledWith('open_external_url', {
      url: 'https://example.com/dist/app.apk',
    });
    expect(win.open).toHaveBeenCalledWith('https://example.com/dist/app.apk', '_blank', 'noopener');
  });

  it('routes desktop shells through the native command', async () => {
    const invoke = vi.fn(async () => undefined);
    const win = {
      __OMT_SHELL__: { contract_version: 1, desktop_shell: true },
      __OMT_SHELL_INVOKE__: invoke,
      open: vi.fn(),
    };

    await openExternalUrl(win, readShellInfo(win), { url: 'https://example.com/dist/app.zip' });

    expect(invoke).toHaveBeenCalledWith('open_external_url', {
      url: 'https://example.com/dist/app.zip',
    });
  });
});

describe('Split View startup restoration', () => {
  const split = readFileSync(join(dirname(fileURLToPath(import.meta.url)), '..', 'split_view.js'), 'utf8');

  function setupSplit(options) {
    localStorage.clear();
    document.body.innerHTML = '<div id="terminalView"></div>';
    const App = new Function(`return class { ${split} }`)();
    return Object.assign(new App(), {
      _userId: 18,
      _serverUrl: 'https://omt.example',
      _canEnterSplitView: () => true,
      showToast: vi.fn(),
      t: key => key,
      ...options,
    });
  }

  it('offers both split axes on a phone and keeps a wider layout when the viewport narrows', () => {
    const root = document.documentElement;
    const width = vi.spyOn(root, 'clientWidth', 'get').mockReturnValue(320);
    const height = vi.spyOn(root, 'clientHeight', 'get').mockReturnValue(568);
    const app = setupSplit({
      _shellInfo: { split_view: true },
      _splitDefaultFontSize: 11,
      _splitView: { columns: 4, rows: 2 },
      _splitApplyGeometry: vi.fn(),
      _leaveSplitView: vi.fn(),
    });
    try {
      app._syncSplitEntryPoint();
      expect(app._splitApplyGeometry).toHaveBeenCalledWith(app._splitView,
        expect.objectContaining({ columns: 3, rows: 4, compact: true }));
      expect(app._splitDefaultGrid(app._splitViewportGeometry())).toEqual({ columns: 1, rows: 2 });
      expect(app._leaveSplitView).not.toHaveBeenCalled();
    } finally {
      width.mockRestore();
      height.mockRestore();
    }
  });

  it('offers manual Split View keyboard access on desktop and respects the mobile setting', () => {
    const app = setupSplit({
      _shellInfo: { desktop_shell: true, soft_keyboard_capable: false },
      _softKbAutoShow: vi.fn(() => false),
    });
    expect(app._splitKeyboardEnabled()).toBe(true);
    app._shellInfo = { mobile_shell: true, soft_keyboard_capable: true };
    expect(app._splitKeyboardEnabled()).toBe(false);
    app._softKbAutoShow.mockReturnValue(true);
    expect(app._splitKeyboardEnabled()).toBe(true);
  });

  it('confirms pane detach and offers resume alongside Add Session at its old cell', async () => {
    const pane = { sid: 'session', col: 0, row: 0, width: 2, height: 1,
      terminal: document.createElement('div'), element: document.createElement('section') };
    const view = { columns: 2, rows: 1, columnWeights: [1, 1], rowWeights: [1], panes: new Map([[pane.sid, pane]]),
      resumeSlots: new Map(), empty: new Map(), connection: { live: pane.sid },
      grid: document.createElement('div'), gridTrigger: document.createElement('button') };
    const app = setupSplit({
      _splitView: view, terminals: {}, sessions: [{ id: pane.sid, name: pane.sid, device_id: 'remote-device' }],
      getDeviceName: () => 'build-host',
      t: (key, params) => params?.name ? key + ' ' + params.name : key,
      showConfirm: vi.fn().mockResolvedValueOnce(false).mockResolvedValueOnce(true)
        .mockResolvedValueOnce('alternative'),
      deleteSession: vi.fn(), _splitCloseControlPopup: vi.fn(), _closeSplitFilesPanel: vi.fn(),
      _splitDetach: vi.fn(), _splitRenderDividers: vi.fn(), _renderSplitChrome: vi.fn(),
      _splitAddPane: vi.fn(() => true), _splitName: sid => sid,
    });
    await app._splitConfirmPaneDetach(view, pane);
    expect(view.panes.has(pane.sid)).toBe(true);
    expect(view.resumeSlots.size).toBe(0);
    await app._splitConfirmPaneDetach(view, pane);
    expect(view.panes.has(pane.sid)).toBe(false);
    expect(view.grid.querySelector('.split-empty-actions .split-empty')).not.toBeNull();
    const resume = view.grid.querySelector('.split-cell-resume');
    expect(resume.textContent).toBe('split_resume_session session [build-host]');
    expect(resume.title).toBe(resume.textContent);
    resume.click();
    expect(app._splitAddPane).toHaveBeenCalledWith(pane.sid,
      expect.objectContaining({ col: 0, row: 0, width: 2, height: 1 }));
    expect(app.deleteSession).not.toHaveBeenCalled();
    view.panes.set(pane.sid, pane);
    await app._splitConfirmPaneDetach(view, pane);
    expect(app.deleteSession).toHaveBeenCalledWith(pane.sid);
  });

  it('switches between a live Normal View and a parked mobile split without disposing it', () => {
    const view = { layoutId: 'legacy', connection: { restricted: false }, panes: new Map() };
    const app = setupSplit({
      _splitView: view, _splitMobileViews: new Map([[view.layoutId, view]]),
      currentSessionId: 'original',
      _splitParkMobileView: vi.fn(() => { app._splitView = null; app.currentSessionId = null; }),
      _splitMountMobileView: vi.fn(() => { app._splitView = view; app._splitNormalView.visible = false; }),
      _splitRestoreNormalChrome: vi.fn(),
      _splitRestoreNormalSession: vi.fn(sid => { app.currentSessionId = sid; }),
      _splitDisposeView: vi.fn(),
      _splitToggleControlPopup: vi.fn(),
    });
    const controls = document.createElement('div');
    controls.id = 'headerControls';
    document.body.append(controls);
    app._splitParkNormalView();
    const normal = app._splitNormalView;
    view.viewsList = document.createElement('div');
    app._splitOpenMobileViewMenu(view, {});
    const normalRow = view.viewsList.querySelector('button');
    expect(normalRow.textContent).toBe('split_startup_normal_view');
    normalRow.click();
    expect(app._splitRestoreNormalSession).toHaveBeenCalledWith('original', { attach: true });
    expect(normal.viewsToggle.hidden).toBe(false);
    expect(app._splitReadMobileWorkspace()).toEqual({ ids: ['legacy'], active: 'normal', normal: 'original' });
    expect(app._splitSwitchMobileView(view)).toBe(true);
    expect(app._splitView).toBe(view);
    expect(app._splitDisposeView).not.toHaveBeenCalled();
  });

  it('previews a shrink, preserves cancelled layouts, and minimizes only the overflow', async () => {
    const placed = (sid, col, row, width = 1) => ({
      sid, col, row, width, height: 1, header: document.createElement('header'),
    });
    const overflow = placed('right', 2, 0);
    const bottom = placed('bottom', 0, 1);
    const top = placed('top', 0, 0, 2);
    const minimized = { ...placed('minimized', 2, 1), minimized: true };
    const view = {
      columns: 3, rows: 2, geometry: { columns: 3, rows: 2 },
      columnWeights: [0.5, 1.5, 1], rowWeights: [0.75, 1.25],
      panes: new Map([overflow, bottom, minimized, top].map(pane => [pane.sid, pane])),
    };
    const app = setupSplit({
      _splitView: view, currentSessionId: overflow.sid,
      t: (key, values) => values ? [key, values.columns, values.rows, values.cells, values.sessions, values.overflow].join(' ') : key,
      showConfirm: vi.fn().mockResolvedValueOnce(false).mockResolvedValueOnce(true),
      _splitSyncGridSelects: vi.fn(), _splitRenderGrid: vi.fn(),
      _splitCloseMinimized: vi.fn(), _splitAnimateMinimize: vi.fn(),
      _splitActivate: vi.fn(), _splitNextVisible: () => top.sid, _splitName: sid => sid,
    });
    const select = { value: '1' };
    await app._splitResizeGrid(view, 'columns', 1, select);
    expect(app.showConfirm).toHaveBeenCalledWith('split_layout_shrink_title',
      'split_layout_shrink_overflow 1 2 2 3 1 split_layout_shrink_reflow', 'split_layout_shrink');
    expect(select.value).toBe('3');
    expect(view.columns).toBe(3);
    expect(top.width).toBe(2);
    expect(app._splitRenderGrid).not.toHaveBeenCalled();

    await app._splitResizeGrid(view, 'columns', 1, select);
    expect(select.value).toBe('1');
    expect(view.columns).toBe(1);
    expect(view.columnWeights).toEqual([1]);
    expect(view.rowWeights).toEqual([0.75, 1.25]);
    expect(top).toMatchObject({ col: 0, row: 0, width: 1, height: 1 });
    expect(bottom).toMatchObject({ col: 0, row: 1, width: 1, height: 1 });
    expect(overflow).toMatchObject({ col: 2, row: 0, minimized: true });
    expect(minimized).toMatchObject({ col: 2, row: 1, minimized: true });
    expect(app._splitActivate).toHaveBeenCalledWith(top.sid);
    expect(app._splitRenderGrid).toHaveBeenCalledOnce();
  });

  it('auto-drops an exact empty row or column without prompting and preserves pane spans', async () => {
    const placed = (sid, col, row, width = 1, height = 1) => ({
      sid, col, row, width, height, header: document.createElement('header'),
    });
    // 4x3 -> 4x2 with Row 3 (index 2) completely empty and Col 0 spanning height 2.
    const tall = placed('tall', 0, 0, 1, 2);
    const r0c1 = placed('r0c1', 1, 0);
    const r0c2 = placed('r0c2', 2, 0);
    const r0c3 = placed('r0c3', 3, 0);
    const r1c1 = placed('r1c1', 1, 1);
    const r1c2 = placed('r1c2', 2, 1);
    const view = {
      columns: 4, rows: 3, geometry: { columns: 4, rows: 3 },
      columnWeights: [1, 1, 1, 1], rowWeights: [1, 1, 1],
      panes: new Map([tall, r0c1, r0c2, r0c3, r1c1, r1c2].map(p => [p.sid, p])),
    };
    const app = setupSplit({
      _splitView: view,
      showConfirm: vi.fn(),
      _splitSyncGridSelects: vi.fn(),
      _splitRenderGrid: vi.fn(),
    });
    const rowSelect = { value: '2' };
    await app._splitResizeGrid(view, 'rows', 2, rowSelect);

    expect(app.showConfirm).not.toHaveBeenCalled();
    expect(rowSelect.value).toBe('2');
    expect(view.rows).toBe(2);
    expect(view.rowWeights).toEqual([1, 1]);
    expect(tall).toMatchObject({ col: 0, row: 0, width: 1, height: 2 });
    expect(r1c2).toMatchObject({ col: 2, row: 1, width: 1, height: 1 });
    expect(app._splitRenderGrid).toHaveBeenCalledOnce();

    // 2x3 -> 1x3 with Col 0 completely empty: drops Col 0 and shifts Col 1 panes to Col 0.
    const rightTop = placed('rt', 1, 0);
    const rightBottom = placed('rb', 1, 2);
    const colView = {
      columns: 2, rows: 3, geometry: { columns: 2, rows: 3 },
      columnWeights: [0.5, 1.5], rowWeights: [1, 1, 1],
      panes: new Map([rightTop, rightBottom].map(p => [p.sid, p])),
    };
    app._splitView = colView;
    const colSelect = { value: '1' };
    await app._splitResizeGrid(colView, 'columns', 1, colSelect);

    expect(app.showConfirm).not.toHaveBeenCalled();
    expect(colSelect.value).toBe('1');
    expect(colView.columns).toBe(1);
    expect(colView.columnWeights).toEqual([1]);
    expect(rightTop).toMatchObject({ col: 0, row: 0, width: 1, height: 1 });
    expect(rightBottom).toMatchObject({ col: 0, row: 2, width: 1, height: 1 });
  });

  it('prompts the user to pick which empty row to drop when multiple empty rows exist', async () => {
    const mid = { sid: 'mid', col: 1, row: 1, width: 1, height: 1, header: document.createElement('header') };
    const view = {
      columns: 4, rows: 3, geometry: { columns: 4, rows: 3 },
      columnWeights: [1, 1, 1, 1], rowWeights: [1, 1, 1],
      panes: new Map([[mid.sid, mid]]),
    };
    const app = setupSplit({
      _splitView: view,
      t: (key, vars) => (vars ? `${key}:${JSON.stringify(vars)}` : key),
      showConfirm: vi.fn(),
      _splitSyncGridSelects: vi.fn(),
      _splitRenderGrid: vi.fn(),
    });
    const select = { value: '2' };
    const pending = app._splitResizeGrid(view, 'rows', 2, select);

    const modal = document.querySelector('.split-empty-track-modal');
    expect(modal).not.toBeNull();
    const radios = Array.from(modal.querySelectorAll('input[type="radio"]'));
    expect(radios.map(r => r.value)).toEqual(['0', '2']);
    // Bottom-most empty row (index 2) is pre-selected by default.
    expect(radios[0].checked).toBe(false);
    expect(radios[1].checked).toBe(true);

    // User chooses Row 1 (index 0) and confirms.
    radios[0].checked = true;
    radios[0].dispatchEvent(new Event('change', { bubbles: true }));
    modal.querySelector('.modal-btn.primary').click();
    await pending;

    expect(app.showConfirm).not.toHaveBeenCalled();
    expect(document.querySelector('.split-empty-track-modal')).toBeNull();
    expect(select.value).toBe('2');
    expect(view.rows).toBe(2);
    expect(mid).toMatchObject({ col: 1, row: 0, width: 1, height: 1 });
    expect(app._splitRenderGrid).toHaveBeenCalledOnce();
  });

  it('changes only the adjacent tracks and fits only the panes bordering a committed divider', () => {
    const panes = [
      { sid: 'before', col: 0, width: 1 },
      { sid: 'after', col: 1, width: 1 },
      { sid: 'spans-both', col: 0, width: 2 },
      { sid: 'other', col: 2, width: 1 },
      { sid: 'minimized', col: 1, width: 1, minimized: true },
    ];
    const view = {
      grid: document.createElement('div'),
      columnWeights: [1, 1, 1], rowWeights: [1], dividers: [],
      panes: new Map(panes.map(pane => [pane.sid, pane])),
    };
    const app = setupSplit({
      _splitView: view, _requestTerminalFit: vi.fn(), _splitSaveLayout: vi.fn(),
    });
    app._splitCommitDivider(view, 'columns', 0, { sizes: [250, 250, 250], minimum: 108 }, 999);
    expect(view.columnWeights).toEqual([1.568, 0.432, 1]);
    expect(view.rowWeights).toEqual([1]);
    expect(app._requestTerminalFit.mock.calls).toEqual([
      ['before', 'split-divider-resize'],
      ['after', 'split-divider-resize'],
    ]);
    expect(app._splitSaveLayout).toHaveBeenCalledOnce();
    expect(app._splitTrackWeights(undefined, 3)).toEqual([1, 1, 1]);
    expect(app._splitTrackWeights([NaN, 0, 3], 3)).toEqual([1, 1, 1]);
  });

  it('hands the selected session to a new desktop Split View and drops the seed on open failure', async () => {
    const layoutIds = ['a'.repeat(32), 'b'.repeat(32)];
    const app = setupSplit({
      _shellInfo: { split_view: true, desktop_shell: true, split_windows: true },
      sessions: [{ id: 'selected' }, { id: 'other' }],
      _splitViewportGeometry: () => ({ columns: 3, rows: 4 }),
      _splitNewLayoutId: vi.fn(() => layoutIds.shift()),
    });
    const previousBridge = window.__omtShellBridge;
    const open = vi.fn(async (_win, _shell, layoutId) => {
      expect(app._splitReadLayout(app._splitLayoutKey(layoutId))).toMatchObject({
        active: 'selected', positions: [{ sid: 'selected', col: 0, row: 0, width: 1, height: 1 }],
      });
      return layoutId.startsWith('a');
    });
    window.__omtShellBridge = { openSplitWindow: open };
    try {
      await app._openSplitView('selected');
      await app._openSplitView('selected');
      expect(open).toHaveBeenCalledTimes(2);
      expect(app._splitReadLayout(app._splitLayoutKey('a'.repeat(32)))).not.toBeNull();
      expect(app._splitReadLayout(app._splitLayoutKey('b'.repeat(32)))).toBeNull();
      expect(app.showToast).toHaveBeenCalledWith('new_window_upgrade_required', 3200);
    } finally {
      window.__omtShellBridge = previousBridge;
    }
  });

  it('offers closed desktop layouts even if the newest ten are already open', async () => {
    const current = Array.from({ length: 10 }, (_, i) => i.toString(16).repeat(32));
    const closed = 'a'.repeat(32);
    const fresh = 'b'.repeat(32);
    const app = setupSplit({
      _shellInfo: { split_view: true, split_windows: true, desktop_shell: true, split_window_restore: true },
      _splitView: { layoutId: 'legacy', inPlace: true },
      _splitChooseLayout: vi.fn(async layouts => layouts[0]),
      _splitNewLayoutId: () => fresh,
    });
    for (const id of [...current, 'legacy', closed]) {
      localStorage.setItem(app._splitLayoutKey(id), JSON.stringify({ positions: [], updatedAt: id === closed ? 1 : 2 }));
    }
    const previousBridge = window.__omtShellBridge;
    const invoke = vi.fn().mockResolvedValue({ current, previous: [closed] });
    const open = vi.fn().mockResolvedValue(true);
    window.__omtShellBridge = { invokeCommand: () => invoke, openSplitWindow: open };
    try {
      await app._openSplitView();
      expect(invoke).toHaveBeenCalledWith('split_window_state');
      expect(app._splitChooseLayout).toHaveBeenCalledWith([expect.objectContaining({ id: closed })]);
      expect(open).toHaveBeenLastCalledWith(window, app._shellInfo, closed);
      current.push(closed);
      await app._openSplitView();
      expect(app._splitChooseLayout).toHaveBeenCalledOnce();
      expect(open).toHaveBeenLastCalledWith(window, app._shellInfo, fresh);
    } finally {
      window.__omtShellBridge = previousBridge;
    }
  });

  it('excludes parked mobile views from the layouts offered in Normal View', async () => {
    const closed = 'a'.repeat(32);
    const saved = { positions: [], updatedAt: 1 };
    const app = setupSplit({
      _shellInfo: { split_view: true, mobile_shell: true },
      _splitMobileViews: new Map([['legacy', {}]]),
      _splitChooseLayout: vi.fn(async layouts => layouts[0]),
      _enterSplitView: vi.fn(() => true),
    });
    localStorage.setItem(app._splitLayoutKey(), JSON.stringify({ ...saved, updatedAt: 2 }));
    localStorage.setItem(app._splitLayoutKey(closed), JSON.stringify(saved));
    await app._startSplitView(true);
    expect(app._splitChooseLayout).toHaveBeenCalledWith([expect.objectContaining({ id: closed })]);
    expect(app._enterSplitView).toHaveBeenCalledWith(saved, closed);
  });

  it('honors opt-in and restores only previously open windows from this account', async () => {
    const app = setupSplit({
      _shellInfo: { split_view: true, split_windows: true, desktop_shell: true, split_window_restore: true },
    });
    const [first, live, closed, otherAccount] = ['a', 'b', 'c', 'd'].map(c => c.repeat(32));
    const layout = JSON.stringify({ positions: [], updatedAt: 1 });
    for (const id of [first, live, closed]) localStorage.setItem(app._splitLayoutKey(id), layout);
    app._userId = 19;
    localStorage.setItem(app._splitLayoutKey(otherAccount), layout);
    app._userId = 18;
    const previousBridge = window.__omtShellBridge;
    const previousInvoke = window.__OMT_SHELL_INVOKE__;
    const invoke = vi.fn().mockResolvedValue({ current: [live], previous: [first, live, otherAccount] });
    window.__OMT_SHELL_INVOKE__ = invoke;
    window.__omtShellBridge = { invokeCommand: () => invoke, openSplitWindow };
    try {
      await app._splitRestoreOnLogin();
      expect(invoke).not.toHaveBeenCalled();
      app._setSplitRestoreOnLogin({ value: 'split' });
      await app._splitRestoreOnLogin();
      expect(invoke.mock.calls).toEqual([
        ['split_window_state', { restore: true }],
        ['open_terminal_window', { sessionId: null, split: true, splitLayout: first }],
      ]);
    } finally {
      window.__omtShellBridge = previousBridge;
      window.__OMT_SHELL_INVOKE__ = previousInvoke;
    }
  });

  it('keeps delayed panes on disk and restores them without moving focus', () => {
    const app = setupSplit({
      _shellInfo: { desktop_shell: true }, sessions: [], currentSessionId: 'live',
      _splitOpen: vi.fn(), _splitRenderGrid: vi.fn(), _splitActivate: vi.fn(),
      _splitAddPane(sid, pos) {
        this._splitView.panes.set(sid, pos);
        this._splitView.pendingPositions.delete(sid);
        return true;
      },
    });
    const pos = { sid: 'late', col: 1, row: 0, width: 1, height: 1 };
    const view = app._splitView = { storageKey: app._splitLayoutKey(), columns: 2, rows: 1,
      panes: new Map(), pendingPositions: new Map([['late', pos]]), connection: { live: 'live' } };
    app._splitSaveLayout();
    expect(JSON.parse(localStorage.getItem(view.storageKey)).positions).toEqual([pos]);
    app.sessions.push({ id: 'late' });
    app._splitRestorePendingPanes();
    app._splitRestorePendingPanes();
    expect(app._splitOpen).toHaveBeenCalledTimes(1);
    expect(app._splitActivate).not.toHaveBeenCalled();
    expect(view.pendingPositions.size).toBe(0);
  });

  it('opens cached panes before the catalog resolves and keeps them after a failed refresh', async () => {
    const app = setupSplit({
      _shellInfo: { split_view: true, desktop_shell: true, split_window_restore: true },
      _workspacePrimaryOffline: true,
      sessions: [{ id: 'd~s', _cachedAt: 123 }],
      _enterSplitView: vi.fn(function () { this._splitView = {}; return true; }),
    });
    const id = 'a'.repeat(32);
    const layout = { columns: 2, rows: 1, positions: [{ sid: 'd~s' }, { sid: 'pending' }] };
    localStorage.setItem(app._splitLayoutKey(id), JSON.stringify(layout));
    app._setSplitRestoreOnLogin({ value: 'split' });
    const previousBridge = window.__omtShellBridge;
    const invoke = vi.fn().mockResolvedValue({ startup_layout_supported: true, startup_layout: id, current: [] });
    window.__omtShellBridge = { invokeCommand: () => invoke };
    let finish;
    const catalog = new Promise(resolve => { finish = resolve; });
    try {
      const restore = app._splitRestoreOnLogin(catalog);
      await Promise.resolve();
      expect(app._enterSplitView).toHaveBeenCalledWith(layout, id, { inPlace: true });
      finish(false);
      await restore;
      expect(app._enterSplitView).toHaveBeenCalledTimes(1);
      expect(app.showToast).not.toHaveBeenCalled();
    } finally {
      finish(false);
      window.__omtShellBridge = previousBridge;
    }
  });

  it('uses the cached catalog for a named secondary window without another fetch', async () => {
    const app = setupSplit({
      _shellInfo: { split_windows: true, desktop_shell: true },
      _splitDesktopWindow: true,
      sessions: [{ id: 'd~s', _cachedAt: 123 }],
      fetchSessions: vi.fn().mockResolvedValue(false),
      _enterSplitView: vi.fn().mockReturnValue(true),
    });
    const id = 'b'.repeat(32);
    const layout = { positions: [{ sid: 'd~s' }] };
    localStorage.setItem(app._splitLayoutKey(id), JSON.stringify(layout));
    const url = location.href;
    try {
      history.replaceState(null, '', '?split=1&splitLayout=' + id);
      expect(await app._startSplitView()).toBe(true);
      expect(app._enterSplitView).toHaveBeenCalledWith(layout, id);
      expect(app.fetchSessions).not.toHaveBeenCalled();
      expect(app.showToast).not.toHaveBeenCalled();
    } finally {
      history.replaceState(null, '', url);
    }
  });

  it('restores the first saved layout in the current window and only opens the remaining layouts', async () => {
    const app = setupSplit({
      _shellInfo: { split_view: true, split_windows: true, desktop_shell: true, split_window_restore: true },
      _enterSplitView: vi.fn(function () {
        this._splitView = {};
        return true;
      }),
    });
    const [first, second] = ['a', 'b'].map(c => c.repeat(32));
    const layout = { columns: 3, rows: 2, positions: [], updatedAt: 1 };
    for (const id of [first, second]) localStorage.setItem(app._splitLayoutKey(id), JSON.stringify(layout));
    const previousBridge = window.__omtShellBridge;
    const previousInvoke = window.__OMT_SHELL_INVOKE__;
    const invoke = vi.fn().mockResolvedValue({ current: [], previous: [first, second], startup_layout_supported: true });
    window.__OMT_SHELL_INVOKE__ = invoke;
    window.__omtShellBridge = { invokeCommand: () => invoke, openSplitWindow };
    try {
      app._setSplitRestoreOnLogin({ value: 'split' });
      await app._splitRestoreOnLogin(Promise.resolve(false));
      expect(invoke).not.toHaveBeenCalled();
      expect(app._pendingSplitRestoreKey).toBe(app._splitLayoutKey());
      await app._splitRestoreOnLogin(Promise.resolve(true));
      expect(app._enterSplitView).toHaveBeenCalledWith(layout, first, { inPlace: true });
      expect(invoke.mock.calls).toEqual([
        ['split_window_state', { restore: true }],
        ['split_window_state', { startupLayout: first }],
        ['open_terminal_window', { sessionId: null, split: true, splitLayout: second }],
      ]);
    } finally {
      window.__omtShellBridge = previousBridge;
      window.__OMT_SHELL_INVOKE__ = previousInvoke;
    }
  });

  it.each([true, false])('honors the restored Mac primary window mode (split=%s)', async split => {
    const app = setupSplit({
      _shellInfo: { split_view: true, split_windows: true, desktop_shell: true, split_window_restore: true },
      _enterSplitView: vi.fn(function () {
        this._splitView = {};
        return true;
      }),
    });
    const [secondary, primary] = ['a', 'b'].map(c => c.repeat(32));
    const layout = { columns: 3, rows: 2, positions: [], updatedAt: 1 };
    for (const id of [secondary, primary]) localStorage.setItem(app._splitLayoutKey(id), JSON.stringify(layout));
    const previousBridge = window.__omtShellBridge;
    const invoke = vi.fn().mockResolvedValue({
      current: [secondary], previous: [secondary], startup_layout_supported: true,
      restored_window_state: true, restored_main_layout: split ? primary : null,
    });
    window.__omtShellBridge = { invokeCommand: () => invoke, openSplitWindow };
    try {
      app._setSplitRestoreOnLogin({ value: 'split' });
      await app._splitRestoreOnLogin(Promise.resolve(true));
      if (split) {
        expect(app._enterSplitView).toHaveBeenCalledWith(layout, primary, { inPlace: true });
        expect(invoke).toHaveBeenCalledWith('split_window_state', { startupLayout: primary });
      } else {
        expect(app._enterSplitView).not.toHaveBeenCalled();
      }
      expect(invoke.mock.calls.some(([cmd]) => cmd === 'open_terminal_window')).toBe(false);
    } finally {
      window.__omtShellBridge = previousBridge;
    }
  });

  it.each([
    { split_view: true, mobile_shell: true },
    { split_view: true, desktop_shell: true },
  ])('enters the saved layout in place on %j and preserves it after a failed fetch', async shellInfo => {
    const app = setupSplit({
      _shellInfo: shellInfo,
      _enterSplitView: vi.fn(() => true),
      _hideStartupLoading: vi.fn(),
    });
    const saved = { positions: [{ sid: 'saved' }] };
    localStorage.setItem(app._splitLayoutKey(), JSON.stringify(saved));
    app._setSplitRestoreOnLogin({ value: 'split' });

    await app._splitRestoreOnLogin(Promise.resolve(false));
    expect(app._enterSplitView).not.toHaveBeenCalled();
    expect(app._splitReadLayout(app._splitLayoutKey())).toEqual(saved);
    await app._splitRestoreOnLogin(Promise.resolve(true));
    expect(app._enterSplitView).toHaveBeenCalledWith(...(shellInfo.mobile_shell ? [saved, 'legacy'] : [saved]));
    expect(app._hideStartupLoading).toHaveBeenCalledOnce();
    app._enterSplitView.mockClear();
    app._setSplitRestoreOnLogin({ value: 'normal' });
    await app._splitRestoreOnLogin(Promise.resolve(true));
    expect(app._enterSplitView).not.toHaveBeenCalled();
  });

  it('replaces a cell immediately while animating the outgoing and incoming panes', () => {
    const position = { col: 0, row: 0, width: 2, height: 1 };
    const panes = ['first', 'second'].map((sid, col) => ({
      sid, col, row: 0, width: 1, height: 1, minimized: false,
      header: document.createElement('header'),
    }));
    const view = { panes: new Map(panes.map(pane => [pane.sid, pane])) };
    const incoming = { element: { animate: vi.fn() } };
    const reveal = vi.fn(() => {
      expect(panes.every(pane => pane.minimized)).toBe(true);
      return incoming;
    });
    const app = setupSplit({
      _splitView: view,
      _splitName: sid => sid,
      _splitAnimateMinimize: vi.fn(),
    });
    vi.stubGlobal('matchMedia', () => ({ matches: false }));
    try {
      app._splitReplacePanes(view, position, reveal);
    } finally {
      vi.unstubAllGlobals();
    }
    expect(reveal).toHaveBeenCalledOnce();
    expect(app._splitAnimateMinimize).toHaveBeenCalledWith(view, [
      expect.objectContaining({ name: 'first' }),
      expect.objectContaining({ name: 'second' }),
    ]);
    expect(incoming.element.animate).toHaveBeenCalledOnce();
  });

  it.each([
    ['same-sized pane', [[0, 2]], true],
    ['two smaller panes', [[0, 1], [1, 1]], true],
    ['partly empty target', [[0, 1]], false],
    ['pane crossing the target edge', [[1, 2]], false],
  ])('moves a 1×2 pane over %s only when the occupied region fits', (_name, cells, fits) => {
    const grid = document.createElement('div');
    const handle = document.createElement('button');
    handle.setPointerCapture = vi.fn();
    handle.hasPointerCapture = () => false;
    const pane = { sid: 'moving', col: 0, row: 0, width: 1, height: 2, element: handle };
    const occupants = cells.map(([row, height], index) => ({ sid: 'target-' + index, col: 2, row, width: 1, height }));
    const view = { columns: 4, rows: 3, grid, panes: new Map([pane, ...occupants].map(p => [p.sid, p])) };
    const app = setupSplit({
      _splitView: view,
      _splitTrackMetrics: () => ({ starts: [0, 100, 200, 300], ends: [100, 200, 300, 400] }),
      _splitRenderGrid: vi.fn(),
    });
    document.body.append(grid);
    grid.append(handle);
    app._splitDragPane({ button: 0, currentTarget: handle, pointerId: 1, clientX: 0, clientY: 0 }, pane, false);
    for (const type of ['pointermove', 'pointerup']) {
      const event = new MouseEvent(type, { clientX: 200, clientY: 0 });
      Object.defineProperty(event, 'pointerId', { value: 1 });
      handle.dispatchEvent(event);
      if (type === 'pointermove') expect(grid.querySelector('.split-ghost').classList.contains('invalid')).toBe(!fits);
    }
    expect(pane.col).toBe(fits ? 2 : 0);
    expect(occupants.map(p => [p.col, p.row, p.height])).toEqual(cells.map(([row, height]) => [fits ? 0 : 2, row, height]));
    expect(app._splitRenderGrid).toHaveBeenCalledTimes(fits ? 1 : 0);
  });
});

// 4.2.35 miss (custom-mirror entry never rendered on real devices): the
// shell shipped the omta_channel_validate bit and the settings gate read
// it, but readShellInfo's WHITELIST never listed it — the bit was dropped
// in the extraction layer. These tests pin both layers.
describe('capability-bit whitelist (4.2.35 regression)', () => {
  it('readShellInfo passes omta_channel_validate through', () => {
    const win = { __OMT_SHELL__: {
      contract_version: 7, platform: 'ios', mobile_shell: true,
      local_assets: true, omta_channel_validate: true,
    } };
    expect(readShellInfo(win).omta_channel_validate).toBe(true);
    const old = { ...win.__OMT_SHELL__, omta_channel_validate: undefined };
    expect(readShellInfo({ __OMT_SHELL__: old }).omta_channel_validate).toBe(false);
  });

  it('every capability bit the settings gate consumes is whitelisted in readShellInfo', async () => {
    const { readFileSync } = await import('fs');
    const { join, dirname } = await import('path');
    const { fileURLToPath } = await import('url');
    const base = dirname(fileURLToPath(import.meta.url));
    const settingsSrc = readFileSync(join(base, '..', 'settings.js'), 'utf-8');
    const bridgeSrc = readFileSync(join(base, '..', 'shell_bridge.js'), 'utf-8');
    // The gate reads capability bits off the shellInfo object as
    // `info.<bit>` / `this._shellInfo?.<bit>` — every one of those must be
    // a key the real readShellInfo produces, or the gate dead-ends exactly
    // the way the 4.2.35 add form did.
    const consumed = new Set();
    for (const m of settingsSrc.matchAll(/(?:info|_shellInfo)\?\.([a-z_]+)/g)) consumed.add(m[1]);
    const whitelist = new Set(['contract_version', 'platform', 'omtn_version']);
    for (const m of bridgeSrc.matchAll(/^\s{8}([a-z_]+):\s*raw\./gm)) whitelist.add(m[1]);
    const missing = [...consumed].filter((bit) => !whitelist.has(bit));
    expect(missing).toEqual([]);
  });

  it('readShellInfo preserves EVERY Rust ShellInfo and AgentCaps field from omtn-desktop shell_config.rs and passes through future bool bits safely', async () => {
    const { readFileSync } = await import('fs');
    const { join, dirname } = await import('path');
    const { fileURLToPath } = await import('url');
    const base = dirname(fileURLToPath(import.meta.url));
    const rustSrc = readFileSync(join(base, '..', '..', '..', '..', 'crates', 'omtn-desktop', 'src', 'shell_config.rs'), 'utf-8');

    const agentBlock = rustSrc.match(/pub struct AgentCaps\s*\{([\s\S]*?)\}/);
    expect(agentBlock).toBeTruthy();
    const rustAgentBits = [...agentBlock[1].matchAll(/pub\s+([a-z_]+)\s*:\s*bool/g)].map((m) => m[1]);
    expect(rustAgentBits.length).toBeGreaterThanOrEqual(6);

    const shellBlock = rustSrc.match(/pub struct ShellInfo\s*\{([\s\S]*?)^\}/m);
    expect(shellBlock).toBeTruthy();
    const rustShellFields = [...shellBlock[1].matchAll(/pub\s+([a-z_]+)\s*:\s*([^,\n]+)/g)]
      .map((m) => ({ name: m[1], ty: m[2].trim() }));
    expect(rustShellFields.length).toBeGreaterThanOrEqual(30);

    const rawAgent = Object.fromEntries(rustAgentBits.map((k) => [k, true]));
    const rawShell = {
      contract_version: 7,
      omtn_version: '5.12.2-beta.4',
      platform: 'macos',
      desktop_shell: true,
      agent: rawAgent,
      profile: { id: 'default', name: 'Local', color: '#0ea5e9', host: '127.0.0.1:8080', direct: null },
      // Forward-compatible future bool capability bit + denylisted secret key
      future_native_feature: true,
      token: 'should-never-pass',
      secret: true,
    };
    for (const f of rustShellFields) {
      if (f.name in rawShell) continue;
      if (f.ty === 'bool') rawShell[f.name] = true;
      else if (f.ty === 'u32') rawShell[f.name] = 2;
      else if (f.ty === 'String') rawShell[f.name] = 'test';
    }

    const parsed = readShellInfo({ __OMT_SHELL__: rawShell });
    expect(parsed.omtn_version).toBe('5.12.2-beta.4');
    for (const f of rustShellFields) {
      if (f.ty === 'bool') {
        expect(parsed[f.name], `readShellInfo dropped ShellInfo.${f.name}`).toBe(true);
      } else if (f.ty === 'u32') {
        expect(parsed[f.name], `readShellInfo dropped ShellInfo.${f.name}`).toBeGreaterThan(0);
      } else if (f.ty === 'String') {
        expect(typeof parsed[f.name], `readShellInfo dropped ShellInfo.${f.name}`).toBe('string');
      } else {
        expect(parsed[f.name], `readShellInfo dropped ShellInfo.${f.name}`).toBeTruthy();
      }
    }
    for (const bit of rustAgentBits) {
      expect(parsed.agent[bit], `readShellInfo dropped AgentCaps.${bit}`).toBe(true);
    }
    expect(parsed.future_native_feature).toBe(true);
    expect(parsed.token).toBeUndefined();
    expect(parsed.secret).toBeUndefined();
  });
});
