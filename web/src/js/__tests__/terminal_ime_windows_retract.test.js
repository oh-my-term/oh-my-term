// @vitest-environment jsdom
import { describe, expect, it, vi, beforeEach, afterEach } from 'vitest';
import { readFileSync } from 'fs';
import { dirname, join } from 'path';
import { fileURLToPath } from 'url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const terminalSource = readFileSync(join(__dirname, '..', 'terminal.js'), 'utf-8');

function loadApp({ shellInfo = null } = {}) {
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

const WINDOWS_UA = 'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 '
    + '(KHTML, like Gecko) Chrome/140.0.0.0 Safari/537.36';
const MAC_UA = 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 '
    + '(KHTML, like Gecko) Chrome/149.0.0.0 Safari/537.36';

function makeEntry() {
    const textarea = document.createElement('textarea');
    const entry = {
        sessionId: 'sess-1',
        term: {
            select() {},
            buffer: { active: { getLine() { return { translateToString() { return ''; } }; } } },
        },
        el: document.createElement('div'),
        disposables: [],
    };
    entry.el.appendChild(textarea);
    return { textarea, entry };
}

function retractEvent() {
    return new InputEvent('beforeinput', {
        inputType: 'deleteContentBackward', data: null, cancelable: true, bubbles: true,
    });
}

describe('Windows IME voice retraction', () => {
    const realUserAgent = window.navigator.userAgent;

    beforeEach(() => {
        Object.defineProperty(window.navigator, 'userAgent', {
            configurable: true,
            value: WINDOWS_UA,
        });
    });

    afterEach(() => {
        Object.defineProperty(window.navigator, 'userAgent', {
            configurable: true,
            value: realUserAgent,
        });
    });

    it('forwards the voice-input retraction as DEL so the interim transcript is erased', () => {
        // WeChat voice input on Windows really commits the interim transcript,
        // then retracts it (beforeinput deleteContentBackward) and re-inserts
        // the final text. omta must forward the retraction as DEL, otherwise
        // the PTY keeps the interim text and the final text lands after it
        // (every dictated sentence appears twice).
        const app = loadApp();
        const sendSpy = vi.fn();
        app._handleTerminalData = sendSpy;
        const { textarea, entry } = makeEntry();

        app._afterTerminalRuntimeOpen(entry);

        // Phase 1: interim transcript committed into the textarea.
        textarea.value = '今天天气不错我们出去玩吧';
        textarea.dispatchEvent(new CompositionEvent('compositionstart'));
        textarea.dispatchEvent(new CompositionEvent('compositionend'));

        // Phase 2: the IME retracts the committed text.
        const ev = retractEvent();
        textarea.dispatchEvent(ev);

        expect(sendSpy).toHaveBeenCalledTimes(1);
        expect(sendSpy).toHaveBeenCalledWith('sess-1', '\x7f'.repeat(12), entry);
        // The IME owns the textarea edit: we must not cancel it.
        expect(ev.defaultPrevented).toBe(false);
    });

    it('never retracts more than the committed transcript length', () => {
        const app = loadApp();
        const sendSpy = vi.fn();
        app._handleTerminalData = sendSpy;
        const { textarea, entry } = makeEntry();

        app._afterTerminalRuntimeOpen(entry);

        textarea.value = '今天天气不错我们出去玩吧';
        textarea.dispatchEvent(new CompositionEvent('compositionstart'));
        textarea.dispatchEvent(new CompositionEvent('compositionend'));
        // Whatever else is in the textarea at retract time, only the
        // committed transcript may be erased.
        textarea.value = 'leftover 今天天气不错我们出去玩吧';

        textarea.dispatchEvent(retractEvent());

        expect(sendSpy).toHaveBeenCalledWith('sess-1', '\x7f'.repeat(12), entry);
    });

    it('caps the retraction at e.data when the textarea holds earlier input', () => {
        // The Windows textarea accumulates across compositions and is never
        // cleared, so the retraction cap must key on this commit (e.data),
        // not on the whole value — otherwise one retraction could erase text
        // typed before the commit.
        const app = loadApp();
        const sendSpy = vi.fn();
        app._handleTerminalData = sendSpy;
        const { textarea, entry } = makeEntry();

        app._afterTerminalRuntimeOpen(entry);

        textarea.value = '之前敲的';
        textarea.dispatchEvent(new CompositionEvent('compositionstart'));
        textarea.value = '之前敲的今天天气';
        textarea.dispatchEvent(new CompositionEvent('compositionend', { data: '今天天气' }));

        textarea.dispatchEvent(retractEvent());

        expect(sendSpy).toHaveBeenCalledTimes(1);
        expect(sendSpy).toHaveBeenCalledWith('sess-1', '\x7f'.repeat(4), entry);
    });

    it('clears the textarea once the deferred send has read it', async () => {
        // The Windows textarea used to accumulate forever; residue left in it
        // was re-sent by xterm's textarea-diff path when a later IME event
        // tripped it (users saw stale history commands appear on their line,
        // then the line repaint over the dictated text). After the deferred
        // send window the buffer must be empty again.
        vi.useFakeTimers();
        try {
            const app = loadApp();
            const sendSpy = vi.fn();
            app._handleTerminalData = sendSpy;
            const { textarea, entry } = makeEntry();

            app._afterTerminalRuntimeOpen(entry);

            textarea.value = '语音说一句。';
            textarea.dispatchEvent(new CompositionEvent('compositionstart'));
            textarea.dispatchEvent(new CompositionEvent('compositionend'));
            expect(textarea.value).toBe('语音说一句。');

            vi.advanceTimersByTime(60);
            expect(textarea.value).toBe('');
        } finally {
            vi.useRealTimers();
        }
    });

    it('keeps the textarea when a new composition starts inside the clear window', () => {
        vi.useFakeTimers();
        try {
            const app = loadApp();
            const sendSpy = vi.fn();
            app._handleTerminalData = sendSpy;
            const { textarea, entry } = makeEntry();

            app._afterTerminalRuntimeOpen(entry);

            textarea.value = '第一句';
            textarea.dispatchEvent(new CompositionEvent('compositionstart'));
            textarea.dispatchEvent(new CompositionEvent('compositionend'));
            // A new composition begins before the clear window elapses: the
            // buffer belongs to the IME again and must be left alone.
            textarea.dispatchEvent(new CompositionEvent('compositionstart'));
            textarea.value = '第一句新的';

            vi.advanceTimersByTime(60);
            expect(textarea.value).toBe('第一句新的');
        } finally {
            vi.useRealTimers();
        }
    });

    it('ignores deleteContentBackward while a composition is in progress', () => {
        // Mid-composition edits (pinyin corrections) are IME-internal and must
        // not reach the PTY as backspaces.
        const app = loadApp();
        const sendSpy = vi.fn();
        app._handleTerminalData = sendSpy;
        const { textarea, entry } = makeEntry();

        app._afterTerminalRuntimeOpen(entry);

        textarea.dispatchEvent(new CompositionEvent('compositionstart'));
        textarea.value = 'zhongwen';
        textarea.dispatchEvent(retractEvent());

        expect(sendSpy).not.toHaveBeenCalled();
    });

    it('sends nothing when there is no committed text to retract', () => {
        const app = loadApp();
        const sendSpy = vi.fn();
        app._handleTerminalData = sendSpy;
        const { textarea, entry } = makeEntry();

        app._afterTerminalRuntimeOpen(entry);

        textarea.dispatchEvent(retractEvent());

        expect(sendSpy).not.toHaveBeenCalled();
    });

    it('also applies on plain Windows browsers, not only omtn-win', () => {
        // the UI in a Windows browser shares the same TSF event chain.
        const app = loadApp({ shellInfo: null });
        const sendSpy = vi.fn();
        app._handleTerminalData = sendSpy;
        const { textarea, entry } = makeEntry();

        app._afterTerminalRuntimeOpen(entry);

        textarea.value = '语音输入';
        textarea.dispatchEvent(new CompositionEvent('compositionstart'));
        textarea.dispatchEvent(new CompositionEvent('compositionend'));
        textarea.dispatchEvent(retractEvent());

        expect(sendSpy).toHaveBeenCalledWith('sess-1', '\x7f'.repeat(4), entry);
    });

    it('does not forward retraction on macOS shells (their own cleanup clears the textarea)', () => {
        Object.defineProperty(window.navigator, 'userAgent', {
            configurable: true,
            value: MAC_UA,
        });
        const app = loadApp({ shellInfo: { platform: 'macos', desktop_shell: true, contract_version: 1 } });
        const sendSpy = vi.fn();
        app._handleTerminalData = sendSpy;
        const { textarea, entry } = makeEntry();

        app._afterTerminalRuntimeOpen(entry);

        textarea.value = '语音输入';
        textarea.dispatchEvent(new CompositionEvent('compositionstart'));
        textarea.dispatchEvent(new CompositionEvent('compositionend'));
        // The mac branch cleared the textarea synchronously, so there is
        // nothing to retract — and none of our DELs should be sent.
        textarea.dispatchEvent(retractEvent());

        expect(sendSpy).not.toHaveBeenCalled();
    });

    it('does not install the retraction listener on non-Windows hosts', () => {
        Object.defineProperty(window.navigator, 'userAgent', {
            configurable: true,
            value: MAC_UA,
        });
        const app = loadApp({ shellInfo: null });
        const sendSpy = vi.fn();
        app._handleTerminalData = sendSpy;
        const { textarea, entry } = makeEntry();

        app._afterTerminalRuntimeOpen(entry);

        textarea.value = 'abc';
        textarea.dispatchEvent(retractEvent());

        expect(sendSpy).not.toHaveBeenCalled();
    });

    it('ignores the retraction once the pairing window has expired', () => {
        vi.useFakeTimers();
        const app = loadApp();
        const sendSpy = vi.fn();
        app._handleTerminalData = sendSpy;
        const { textarea, entry } = makeEntry();

        app._afterTerminalRuntimeOpen(entry);

        textarea.value = '语音输入';
        textarea.dispatchEvent(new CompositionEvent('compositionstart'));
        textarea.dispatchEvent(new CompositionEvent('compositionend'));
        vi.advanceTimersByTime(3000);
        textarea.dispatchEvent(retractEvent());

        expect(sendSpy).not.toHaveBeenCalled();
        vi.useRealTimers();
    });

    it('keeps the Windows path (not the mobile one) in a narrow omtn-win window', () => {
        // isMobile also tracks the responsive width; a narrow omtn-win window
        // must keep the Windows retraction handler and must NOT double-send
        // through the mobile soft-keyboard backspace handler.
        const app = loadApp();
        app.isMobile = true;
        const sendSpy = vi.fn();
        app._handleTerminalData = sendSpy;
        const { textarea, entry } = makeEntry();

        app._afterTerminalRuntimeOpen(entry);

        textarea.value = '语音输入';
        textarea.dispatchEvent(new CompositionEvent('compositionstart'));
        textarea.dispatchEvent(new CompositionEvent('compositionend'));
        textarea.dispatchEvent(retractEvent());

        expect(sendSpy).toHaveBeenCalledTimes(1);
        expect(sendSpy).toHaveBeenCalledWith('sess-1', '\x7f'.repeat(4), entry);
    });
});
