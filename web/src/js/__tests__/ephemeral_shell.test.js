// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from 'vitest';
import { EphemeralShellController, buildQuickSshCommand } from '../ephemeral_shell.js';

function b64(text) {
  return Buffer.from(text, 'utf8').toString('base64');
}

function unb64(dataB64) {
  return Buffer.from(dataB64, 'base64').toString('utf8');
}

class FakeChannel {
  constructor() {
    this.onmessage = null;
  }
}

class FakeTerminal {
  constructor(opts) {
    this.options = { ...opts };
    this.cols = opts.cols || 80;
    this.rows = opts.rows || 24;
    this.writes = [];
    this._onData = null;
    this.disposed = false;
    this.focused = false;
    this.resetCount = 0;
  }
  loadAddon(addon) { this._addon = addon; }
  open(host) {
    const ta = host.ownerDocument.createElement('textarea');
    host.appendChild(ta);
  }
  onData(cb) { this._onData = cb; }
  emitData(str) { this._onData?.(str); }
  write(data) {
    if (data instanceof Uint8Array) {
      this.writes.push(Buffer.from(data).toString('utf8'));
    } else {
      this.writes.push(String(data));
    }
  }
  focus() { this.focused = true; }
  reset() { this.resetCount += 1; }
  dispose() { this.disposed = true; }
}

class FakeFitAddon {
  constructor() { this.fitCount = 0; }
  fit() { this.fitCount += 1; }
}

afterEach(() => {
  document.body.innerHTML = '';
  document.body.className = '';
});

describe('buildQuickSshCommand', () => {
  it('formats standard and custom-port SSH commands safely', () => {
    expect(buildQuickSshCommand('root@192.0.2.10', '22')).toBe('ssh root@192.0.2.10');
    expect(buildQuickSshCommand('admin@host.example', '')).toBe('ssh admin@host.example');
    expect(buildQuickSshCommand('root@192.0.2.10', '2222')).toBe('ssh -p 2222 root@192.0.2.10');
  });

  it('rejects empty inputs, shell metacharacters, and invalid ports', () => {
    expect(buildQuickSshCommand('', '22')).toBe('');
    expect(buildQuickSshCommand('root@192.0.2.10; id', '22')).toBe('');
    expect(buildQuickSshCommand('root@192.0.2.10 $(whoami)', '22')).toBe('');
    expect(buildQuickSshCommand('root@192.0.2.10', '0')).toBe('');
    expect(buildQuickSshCommand('root@192.0.2.10', '70000')).toBe('');
    expect(buildQuickSshCommand('root@192.0.2.10', '22;ls')).toBe('');
  });
});

describe('EphemeralShellController', () => {
  function setup({ available = true } = {}) {
    let lastChannel = null;
    const invoke = vi.fn(async (cmd, args) => {
      if (cmd === 'ephemeral_shell_open') {
        lastChannel = args.onEvent;
        return { session_id: 'eph-1' };
      }
      return undefined;
    });
    const toasts = [];
    const app = {
      _shellInfo: { mobile_shell: true, ephemeral_shell: available },
      t: (k, vars) => {
        if (k === 'ephemeral_shell_badge_ssh') return `TEMP SSH · ${vars.target}`;
        if (k === 'ephemeral_shell_pill_ssh') return `Temp SSH: ${vars.target}`;
        return k;
      },
      showToast: (msg) => toasts.push(msg),
    };
    const win = {
      document,
      Terminal: FakeTerminal,
      FitAddon: { FitAddon: FakeFitAddon },
      __TAURI__: { core: { invoke, Channel: FakeChannel } },
      __omtShellBridge: {
        invokeCommand: () => invoke,
        readShellInfo: () => app._shellInfo,
      },
      requestAnimationFrame: (fn) => fn(),
    };
    const ctrl = new EphemeralShellController(win, app);
    return { ctrl, invoke, toasts, getChannel: () => lastChannel };
  }

  it('refuses to open when the mobile ephemeral_shell capability is absent', async () => {
    const { ctrl, invoke, toasts } = setup({ available: false });
    expect(ctrl.isAvailable()).toBe(false);
    await expect(ctrl.open()).resolves.toBe(false);
    expect(invoke).not.toHaveBeenCalled();
    expect(toasts.length).toBe(1);
  });

  it('opens an unmistakably temporary shell, handles SSH mode, minimize pill, and discard', async () => {
    const { ctrl, invoke, getChannel } = setup();
    await expect(ctrl.open()).resolves.toBe(true);

    const overlay = document.getElementById('omtEphemeralShell');
    const pill = document.getElementById('omtEphemeralPill');
    expect(overlay).not.toBeNull();
    expect(overlay.hidden).toBe(false);
    expect(pill.hidden).toBe(true);

    // Non-persistence warning strip & local temporary badge are rendered.
    expect(overlay.querySelector('[data-es-warning]').textContent).toBeTruthy();
    expect(overlay.querySelector('[data-es-badge]').textContent).toContain('TEMP');
    expect(overlay.querySelector('.es-canvas-frame')).not.toBeNull();

    // Backend open call succeeded and wired Channel output to xterm.
    expect(invoke).toHaveBeenCalledWith('ephemeral_shell_open', expect.objectContaining({
      cols: 80,
      rows: 24,
    }));
    const ch = getChannel();
    ch.onmessage({ type: 'output', data_b64: b64('temp-sh$ ') });
    expect(ctrl.term.writes.at(-1)).toBe('temp-sh$ ');

    // Quick SSH submits a sanitized ssh command to ephemeral_shell_input.
    overlay.querySelector('[data-es-act="toggle-quick-ssh"]').click();
    expect(overlay.querySelector('[data-es-quick-bar]').hidden).toBe(false);
    overlay.querySelector('[data-es-ssh-target]').value = 'root@192.0.2.10';
    overlay.querySelector('[data-es-ssh-port]').value = '2222';
    overlay.querySelector('[data-es-act="connect-quick-ssh"]').click();

    const inputCall = invoke.mock.calls.find(([c]) => c === 'ephemeral_shell_input');
    expect(inputCall).toBeTruthy();
    expect(inputCall[1].sessionId).toBe('eph-1');
    expect(unb64(inputCall[1].dataB64)).toBe('ssh -p 2222 root@192.0.2.10\r');

    // Mode event switches header badge and minimized pill to TEMP SSH.
    ch.onmessage({ type: 'mode', mode: 'ssh', target: 'root@192.0.2.10' });
    expect(overlay.classList.contains('is-ssh')).toBe(true);
    expect(overlay.querySelector('[data-es-badge]').textContent).toBe('TEMP SSH · root@192.0.2.10');

    // Main theme integration + Soft Keyboard reuse (no duplicate quick-keys bar).
    expect(overlay.querySelector('.es-quick-keys')).toBeNull();
    expect(ctrl.isOpen()).toBe(true);
    expect(document.body.classList.contains('ephemeral-shell-open')).toBe(true);
    expect(ctrl.sendInput('\x03')).toBe(true);
    const lastInput = invoke.mock.calls.filter(([c]) => c === 'ephemeral_shell_input').at(-1);
    expect(unb64(lastInput[1].dataB64)).toBe('\x03');
    expect(ctrl.pasteText('uptime\r')).toBe(true);
    const pasteInput = invoke.mock.calls.filter(([c]) => c === 'ephemeral_shell_input').at(-1);
    expect(unb64(pasteInput[1].dataB64)).toBe('uptime\r');

    // Minimize hides overlay, removes body class, and shows floating pill; clicking pill reopens.
    ctrl.minimize();
    expect(overlay.hidden).toBe(true);
    expect(ctrl.isOpen()).toBe(false);
    expect(document.body.classList.contains('ephemeral-shell-open')).toBe(false);
    expect(pill.hidden).toBe(false);
    expect(pill.textContent).toContain('root@192.0.2.10');

    pill.click();
    await Promise.resolve();
    expect(overlay.hidden).toBe(false);
    expect(pill.hidden).toBe(true);

    // Discard terminates backend session and cleans up UI + terminal.
    const termRef = ctrl.term;
    await ctrl.discard();
    expect(termRef.disposed).toBe(true);
    expect(overlay.hidden).toBe(true);
    expect(pill.hidden).toBe(true);
    expect(ctrl.isActive()).toBe(false);
    expect(invoke).toHaveBeenCalledWith('ephemeral_shell_close', { sessionId: 'eph-1' });
  });
});
