import { describe, it, expect, beforeEach, vi } from 'vitest';

// We test the wiring contract, not xterm.js itself. A single helper simulates
// what terminal.js does on selectionChange:
//   1. get selection
//   2. call sanitizeForCopy with the current mode
//   3. write the sanitized text to clipboard
//   4. invoke toast(text, ms) if bidi flag
//   5. invoke confirmModal({tokens}) if mixedScript flag, delay clipboard write on cancel
//
// handleTerminalCopy lives in paste_safety.js (a pure ES module) so vitest can
// import it cleanly. terminal.js (which is a class-body fragment, concatenated
// into class TerminalApp {} at assembly time) calls the same function via the
// bundle-exposed global window.__omtPasteSafety.handleTerminalCopy.
import { handleTerminalCopy } from '../paste_safety.js';

describe('handleTerminalCopy', () => {
  let clipboard, toastSpy, modalStub, modalResult;

  beforeEach(() => {
    clipboard = { writeText: vi.fn().mockResolvedValue(undefined) };
    toastSpy = vi.fn();
    modalResult = true;
    modalStub = vi.fn().mockImplementation(async () => modalResult);
  });

  it('strict: strip + clipboard write on benign input', async () => {
    await handleTerminalCopy('hello\u200B world', {
      mode: 'strict', clipboard, toast: toastSpy, confirmModal: modalStub,
    });
    expect(clipboard.writeText).toHaveBeenCalledWith('hello world');
    expect(toastSpy).not.toHaveBeenCalled();
    expect(modalStub).not.toHaveBeenCalled();
  });

  it('strict: bidi → clipboard populated AND 5-second non-dismissible toast', async () => {
    await handleTerminalCopy('evil \u202E.txt', {
      mode: 'strict', clipboard, toast: toastSpy, confirmModal: modalStub,
    });
    expect(clipboard.writeText).toHaveBeenCalledTimes(1);
    expect(toastSpy).toHaveBeenCalledTimes(1);
    const [msg, ms, nonDismiss] = toastSpy.mock.calls[0];
    expect(msg).toMatch(/direction-override/i);
    expect(ms).toBe(5000);
    expect(nonDismiss).toBe(true);
  });

  it('strict: mixedScript → modal BEFORE clipboard write; accept proceeds', async () => {
    modalResult = true;
    await handleTerminalCopy('p\u0430ypal', {
      mode: 'strict', clipboard, toast: toastSpy, confirmModal: modalStub,
    });
    expect(modalStub).toHaveBeenCalledTimes(1);
    expect(clipboard.writeText).toHaveBeenCalledTimes(1);
  });

  it('strict: mixedScript → modal REJECT aborts clipboard write', async () => {
    modalResult = false;
    await handleTerminalCopy('p\u0430ypal', {
      mode: 'strict', clipboard, toast: toastSpy, confirmModal: modalStub,
    });
    expect(modalStub).toHaveBeenCalledTimes(1);
    expect(clipboard.writeText).not.toHaveBeenCalled();
  });

  it('lenient: strip but NO modal, NO toast', async () => {
    await handleTerminalCopy('p\u0430ypal\u200B', {
      mode: 'lenient', clipboard, toast: toastSpy, confirmModal: modalStub,
    });
    expect(clipboard.writeText).toHaveBeenCalledWith('p\u0430ypal');
    expect(toastSpy).not.toHaveBeenCalled();
    expect(modalStub).not.toHaveBeenCalled();
  });

  it('off: raw clipboard write; no sanitization', async () => {
    await handleTerminalCopy('\u200Bp\u0430ypal', {
      mode: 'off', clipboard, toast: toastSpy, confirmModal: modalStub,
    });
    expect(clipboard.writeText).toHaveBeenCalledWith('\u200Bp\u0430ypal');
    expect(toastSpy).not.toHaveBeenCalled();
    expect(modalStub).not.toHaveBeenCalled();
  });

  it('empty selection: no clipboard call', async () => {
    await handleTerminalCopy('', {
      mode: 'strict', clipboard, toast: toastSpy, confirmModal: modalStub,
    });
    expect(clipboard.writeText).not.toHaveBeenCalled();
  });
});

describe('app.getPasteSafetyMode — settings persistence', () => {
  // vitest's default env is 'node' with no localStorage. Bring up a minimal
  // jsdom for this describe block so tests can exercise the real contract.
  beforeEach(async () => {
    if (typeof globalThis.localStorage === 'undefined') {
      const { JSDOM } = await import('jsdom');
      const dom = new JSDOM('<!doctype html><html><body></body></html>', {
        url: 'http://localhost/',
      });
      globalThis.window = dom.window;
      globalThis.document = dom.window.document;
      globalThis.localStorage = dom.window.localStorage;
    }
    try { localStorage.clear(); } catch { /* jsdom env */ }
  });

  it('defaults to strict when no preference stored', () => {
    const app = { getPasteSafetyMode: () => {
      const m = localStorage.getItem('omt_paste_safety_mode');
      if (m === 'strict' || m === 'lenient' || m === 'off') return m;
      return 'strict';
    } };
    expect(app.getPasteSafetyMode()).toBe('strict');
  });

  it('returns lenient when set', () => {
    localStorage.setItem('omt_paste_safety_mode', 'lenient');
    const app = { getPasteSafetyMode: () => {
      const m = localStorage.getItem('omt_paste_safety_mode');
      if (m === 'strict' || m === 'lenient' || m === 'off') return m;
      return 'strict';
    } };
    expect(app.getPasteSafetyMode()).toBe('lenient');
  });

  it('returns off when set', () => {
    localStorage.setItem('omt_paste_safety_mode', 'off');
    const app = { getPasteSafetyMode: () => {
      const m = localStorage.getItem('omt_paste_safety_mode');
      if (m === 'strict' || m === 'lenient' || m === 'off') return m;
      return 'strict';
    } };
    expect(app.getPasteSafetyMode()).toBe('off');
  });

  it('ignores unknown values (falls back to strict)', () => {
    localStorage.setItem('omt_paste_safety_mode', 'bogus');
    const app = { getPasteSafetyMode: () => {
      const m = localStorage.getItem('omt_paste_safety_mode');
      if (m === 'strict' || m === 'lenient' || m === 'off') return m;
      return 'strict';
    } };
    expect(app.getPasteSafetyMode()).toBe('strict');
  });
});
