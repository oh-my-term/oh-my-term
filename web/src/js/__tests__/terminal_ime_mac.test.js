// @vitest-environment jsdom
import { describe, expect, it, vi } from 'vitest';
import { readSource } from './helpers/source.js';

const terminalSource = readSource('js/terminal.js');

function loadApp({ shellInfo = { platform: 'macos', desktop_shell: true, contract_version: 1 } } = {}) {
    const src = `
        class Harness {
            constructor(shellInfo) {
                this.isMobile = false;
                this.modifiers = { ctrl: false, alt: false, shift: false, fn: false, caps: false };
                this._shellInfo = shellInfo;
                this.currentSessionId = 'sess-1';
            }
            _syncInputMode() {}
            _sendInput() {}
            clearModifiers() {}
            _showTerminalPathMenu() {}
            _terminalTHtml(key) { return key; }
            escHtml(s) { return String(s); }
            ${terminalSource}
        }
        return new Harness(arguments[0]);
    `;
    return new Function(src)(shellInfo);
}

function makeDataTerm() {
    const listeners = [];
    return {
        select() {},
        buffer: { active: { getLine() { return { translateToString() { return ''; } }; } } },
        onData(callback) {
            listeners.push(callback);
            return { dispose() {} };
        },
        emitData(data) {
            for (const callback of listeners) callback(data);
        },
    };
}

describe('mac desktop IME cleanup', () => {
    it('clears the xterm textarea after composition ends on mac desktop shells', async () => {
        vi.useFakeTimers();
        const app = loadApp();
        const textarea = document.createElement('textarea');
        const entry = {
            term: {
                select() {},
                buffer: { active: { getLine() { return { translateToString() { return ''; } }; } } },
            },
            el: document.createElement('div'),
        };
        entry.el.appendChild(textarea);

        app._afterTerminalRuntimeOpen(entry);

        textarea.value = '：';
        textarea.dispatchEvent(new CompositionEvent('compositionstart'));
        textarea.dispatchEvent(new CompositionEvent('compositionend'));
        vi.advanceTimersByTime(60);
        await Promise.resolve();

        expect(textarea.value).toBe('');
        vi.useRealTimers();
    });

    it('does not eagerly clear direct non-composition input on mac desktop shells', async () => {
        vi.useFakeTimers();
        const app = loadApp();
        const textarea = document.createElement('textarea');
        const entry = {
            term: {
                select() {},
                buffer: { active: { getLine() { return { translateToString() { return ''; } }; } } },
            },
            el: document.createElement('div'),
        };
        entry.el.appendChild(textarea);

        app._afterTerminalRuntimeOpen(entry);

        textarea.value = ':';
        textarea.dispatchEvent(new Event('input'));
        vi.advanceTimersByTime(1);
        await Promise.resolve();

        expect(textarea.value).toBe(':');
        vi.useRealTimers();
    });

    it('sends compositionend.data directly and clears textarea synchronously on mac desktop', () => {
        // xterm's CompositionHelper reads textarea.value in a deferred setTimeout(0);
        // on macOS WebKit the first composition after direct input can read empty and
        // drop the char. The mac shell must send compositionend.data itself and clear
        // the textarea so xterm's deferred read does not double-send.
        const app = loadApp();
        const handleSpy = vi.fn();
        app._handleTerminalData = handleSpy;
        const textarea = document.createElement('textarea');
        const entry = {
            sessionId: 'sess-1',
            term: {
                select() {},
                buffer: { active: { getLine() { return { translateToString() { return ''; } }; } } },
            },
            el: document.createElement('div'),
        };
        entry.el.appendChild(textarea);

        app._afterTerminalRuntimeOpen(entry);

        textarea.value = '你';
        textarea.dispatchEvent(new CompositionEvent('compositionend', { data: '你' }));

        expect(handleSpy).toHaveBeenCalledWith('sess-1', '你', entry);
        expect(textarea.value).toBe('');
    });

    it('does not send directly when compositionend.data is empty (lets xterm read textarea.value)', () => {
        const app = loadApp();
        const handleSpy = vi.fn();
        app._handleTerminalData = handleSpy;
        const textarea = document.createElement('textarea');
        const entry = {
            sessionId: 'sess-1',
            term: {
                select() {},
                buffer: { active: { getLine() { return { translateToString() { return ''; } }; } } },
            },
            el: document.createElement('div'),
        };
        entry.el.appendChild(textarea);

        app._afterTerminalRuntimeOpen(entry);

        textarea.value = '你';
        textarea.dispatchEvent(new CompositionEvent('compositionend')); // no data

        expect(handleSpy).not.toHaveBeenCalled();
        // Not cleared synchronously; falls through to the deferred 50ms clear.
        expect(textarea.value).toBe('你');
    });

    it('sends beforeinput(insertText) directly and cancels insertion on mac desktop', () => {
        // macOS WebKit fires IME direct commits (shift+' → “) as
        // beforeinput(insertText) BEFORE the keydown(229) xterm keys on; the
        // mac shell must send event.data and preventDefault so xterm's
        // textarea-diff does not drop the first commit.
        const app = loadApp();
        const handleSpy = vi.fn();
        app._handleTerminalData = handleSpy;
        const textarea = document.createElement('textarea');
        const entry = {
            sessionId: 'sess-1',
            term: {
                select() {},
                buffer: { active: { getLine() { return { translateToString() { return ''; } }; } } },
            },
            el: document.createElement('div'),
        };
        entry.el.appendChild(textarea);

        app._afterTerminalRuntimeOpen(entry);

        const ev = new InputEvent('beforeinput', { inputType: 'insertText', data: '“', cancelable: true, bubbles: true });
        textarea.dispatchEvent(ev);

        expect(handleSpy).toHaveBeenCalledWith('sess-1', '“', entry);
        expect(ev.defaultPrevented).toBe(true);
    });

    it('does not resend uppercase xterm key data from beforeinput', () => {
        const data = 'A';
        const app = loadApp();
        const handleSpy = vi.fn();
        app._handleTerminalData = handleSpy;
        const textarea = document.createElement('textarea');
        const term = makeDataTerm();
        const entry = {
            sessionId: 'sess-1',
            term,
            el: document.createElement('div'),
            disposables: [],
        };
        entry.el.appendChild(textarea);
        term.onData((value) => app._handleTerminalData(entry.sessionId, value, entry));
        textarea.addEventListener('keypress', () => term.emitData(data));
        app._afterTerminalRuntimeOpen(entry);

        textarea.dispatchEvent(new KeyboardEvent('keydown', { key: data, bubbles: true }));
        textarea.dispatchEvent(new KeyboardEvent('keypress', { key: data, bubbles: true }));
        const ev = new InputEvent('beforeinput', {
            inputType: 'insertText', data, cancelable: true, bubbles: true,
        });
        textarea.dispatchEvent(ev);

        expect(handleSpy).toHaveBeenCalledTimes(1);
        expect(handleSpy).toHaveBeenCalledWith('sess-1', data, entry);
        expect(ev.defaultPrevented).toBe(true);
    });

    it('tracks space emitted by xterm during its earlier textarea keydown listener', () => {
        const data = ' ';
        const app = loadApp();
        const handleSpy = vi.fn();
        app._handleTerminalData = handleSpy;
        const textarea = document.createElement('textarea');
        const term = makeDataTerm();
        const entry = {
            sessionId: 'sess-1',
            term,
            el: document.createElement('div'),
            disposables: [],
        };
        entry.el.appendChild(textarea);
        term.onData((value) => app._handleTerminalData(entry.sessionId, value, entry));
        textarea.addEventListener('keydown', () => term.emitData(data), true);
        app._afterTerminalRuntimeOpen(entry);

        textarea.dispatchEvent(new KeyboardEvent('keydown', { key: data, bubbles: true }));
        const ev = new InputEvent('beforeinput', {
            inputType: 'insertText', data, cancelable: true, bubbles: true,
        });
        textarea.dispatchEvent(ev);

        expect(handleSpy).toHaveBeenCalledTimes(1);
        expect(handleSpy).toHaveBeenCalledWith('sess-1', data, entry);
        expect(ev.defaultPrevented).toBe(true);
    });

    it('does not intercept composition (insertCompositionText) beforeinput on mac desktop', () => {
        const app = loadApp();
        const handleSpy = vi.fn();
        app._handleTerminalData = handleSpy;
        const textarea = document.createElement('textarea');
        const entry = {
            sessionId: 'sess-1',
            term: {
                select() {},
                buffer: { active: { getLine() { return { translateToString() { return ''; } }; } } },
            },
            el: document.createElement('div'),
        };
        entry.el.appendChild(textarea);

        app._afterTerminalRuntimeOpen(entry);

        const ev = new InputEvent('beforeinput', { inputType: 'insertCompositionText', data: '你', cancelable: true, bubbles: true });
        textarea.dispatchEvent(ev);

        expect(handleSpy).not.toHaveBeenCalled();
        expect(ev.defaultPrevented).toBe(false);
    });

    it.each([
        ['browser', null],
        ['non-mac desktop', { platform: 'windows', desktop_shell: true, contract_version: 1 }],
    ])('does not install the beforeinput fallback for %s terminals', (_label, shellInfo) => {
        const app = loadApp({ shellInfo });
        const handleSpy = vi.fn();
        app._handleTerminalData = handleSpy;
        const textarea = document.createElement('textarea');
        const entry = {
            sessionId: 'sess-1',
            term: makeDataTerm(),
            el: document.createElement('div'),
            disposables: [],
        };
        entry.el.appendChild(textarea);

        app._afterTerminalRuntimeOpen(entry);

        const ev = new InputEvent('beforeinput', {
            inputType: 'insertText', data: 'A', cancelable: true, bubbles: true,
        });
        textarea.dispatchEvent(ev);

        expect(handleSpy).not.toHaveBeenCalled();
        expect(ev.defaultPrevented).toBe(false);
        // The stable window-capture contextmenu listener is the only runtime
        // disposable here; no mac-only beforeinput fallback was added.
        expect(entry.disposables).toEqual([
            { dispose: entry._disposeDesktopSelectionMenu },
            // The keyboard-event forensics onData subscription (gitea #10)
            // installs unconditionally — a late shell injection must not
            // leave the trace without xterm output.
            expect.objectContaining({ dispose: expect.any(Function) }),
        ]);
        entry._disposeDesktopSelectionMenu();
    });

    it('treats option as meta for macOS browser terminals', () => {
        Object.defineProperty(window.navigator, 'userAgent', {
            configurable: true,
            value: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/149.0.0.0 Safari/537.36',
        });
        const app = loadApp({ shellInfo: null });

        expect(app._terminalOptions().macOptionIsMeta).toBe(true);
    });
});
