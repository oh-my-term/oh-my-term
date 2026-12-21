// @vitest-environment jsdom
// omtn#2 (2026-09-29, iPad field report): WeChat IME on iOS — the pinyin
// interim leaks to the PTY, gets retracted, but the committed candidate
// never lands. iOS WKWebView shares the mac desktop composition shape
// (xterm's deferred textarea read races the IME's interim retraction), so
// the iOS mobile shell now takes the mac branch: compositionend.data is
// sent directly and the textarea is cleared synchronously. These tests pin
// that wiring — including on a WIDE iPad window where the responsive
// isMobile flag is false.
import { describe, expect, it, vi } from 'vitest';
import { readSource } from './helpers/source.js';

const terminalSource = readSource('js/terminal.js');

const IOS_SHELL = { platform: 'ios', mobile_shell: true, contract_version: 5 };

function loadApp({ shellInfo = IOS_SHELL, isMobile = false } = {}) {
    const src = `
        class Harness {
            constructor(shellInfo, isMobile) {
                this.isMobile = isMobile;
                this.sent = [];
                // Own property, NOT a class-body method: terminal.js defines
                // its own _handleTerminalData in the same class body and a
                // later duplicate method would silently win.
                this._handleTerminalData = (sessionId, data) => { this.sent.push([sessionId, data]); };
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
        return new Harness(arguments[0], arguments[1]);
    `;
    // eslint-disable-next-line no-new-func
    return new Function(src)(shellInfo, isMobile);
}

function makeEntry() {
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
    return { entry, textarea };
}

describe('iOS mobile-shell IME composition (omtn#2)', () => {
    it('sends compositionend.data directly and clears the textarea (mac-style)', async () => {
        vi.useFakeTimers();
        const app = loadApp();
        const { entry, textarea } = makeEntry();
        app._afterTerminalRuntimeOpen(entry);

        textarea.value = 'nihao';
        textarea.dispatchEvent(new CompositionEvent('compositionstart'));
        // Candidate picked: the committed text rides compositionend.data.
        textarea.dispatchEvent(new CompositionEvent('compositionend', { data: '你好' }));
        await Promise.resolve();

        expect(app.sent).toEqual([['sess-1', '你好']]);
        expect(textarea.value).toBe('');
        vi.useRealTimers();
    });

    it('installs the cleanup on shell identity even when isMobile is false (shell info late / non-shell width)', async () => {
        vi.useFakeTimers();
        const app = loadApp({ isMobile: false });
        const { entry, textarea } = makeEntry();
        app._afterTerminalRuntimeOpen(entry);

        textarea.dispatchEvent(new CompositionEvent('compositionend', { data: '好' }));
        await Promise.resolve();
        expect(app.sent).toEqual([['sess-1', '好']]);
        vi.useRealTimers();
    });

    it('a compositionend without data falls through to the plain mobile cleanup (no send)', async () => {
        vi.useFakeTimers();
        const app = loadApp();
        const { entry, textarea } = makeEntry();
        app._afterTerminalRuntimeOpen(entry);

        textarea.value = 'x';
        textarea.dispatchEvent(new CompositionEvent('compositionstart'));
        textarea.dispatchEvent(new CompositionEvent('compositionend', { data: '' }));
        await Promise.resolve();
        expect(app.sent).toEqual([]);
        vi.advanceTimersByTime(60);
        expect(textarea.value).toBe('');
        vi.useRealTimers();
    });

    it('android mobile shells keep the legacy branch (no direct send)', async () => {
        vi.useFakeTimers();
        const app = loadApp({ shellInfo: { platform: 'android', mobile_shell: true, contract_version: 5 }, isMobile: true });
        const { entry, textarea } = makeEntry();
        app._afterTerminalRuntimeOpen(entry);

        textarea.dispatchEvent(new CompositionEvent('compositionend', { data: '好' }));
        await Promise.resolve();
        expect(app.sent).toEqual([]);
        vi.useRealTimers();
    });
});
