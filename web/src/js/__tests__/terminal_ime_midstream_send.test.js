// @vitest-environment jsdom
import { describe, expect, it } from 'vitest';
import { readSource } from './helpers/source.js';

const terminalSource = readSource('js/terminal.js');

function loadApp() {
    const src = `
        class Harness {
            constructor() {
                this.isMobile = false;
                this.modifiers = { ctrl: false, alt: false, shift: false, fn: false, caps: false };
                this._shellInfo = null;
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
        return new Harness();
    `;
    return new Function(src)();
}

// A faithful-enough mirror of xterm's CompositionHelper send behavior (see the
// @xterm/xterm lib: _finalizeComposition), so the test pins the interaction
// between omta's bookkeeping patch and xterm's real flow: the mid-stream
// synchronous send must be recorded, the deferred compositionend send must
// start after it.
function makeXtermishEntry() {
    const textarea = document.createElement('textarea');
    const calls = [];
    const helper = {
        _isComposing: true,
        _dataAlreadySent: '',
        _compositionPosition: { start: 0, end: 0 },
        _finalizeComposition(propagate) {
            this._isComposing = false;
            if (propagate) {
                const pos = {
                    start: this._compositionPosition.start,
                    end: this._compositionPosition.end,
                };
                // xterm defers the read to a macrotask; mirror that here.
                setTimeout(() => {
                    pos.start += this._dataAlreadySent.length;
                    const data = textarea.value.substring(pos.start);
                    if (data) calls.push({ when: 'end', data });
                }, 0);
            } else {
                const data = textarea.value.substring(
                    this._compositionPosition.start,
                    this._compositionPosition.end,
                );
                if (data) calls.push({ when: 'mid', data });
            }
        },
    };
    const entry = {
        sessionId: 'sess-1',
        term: { _core: { _compositionHelper: helper } },
        el: document.createElement('div'),
        disposables: [],
    };
    entry.el.appendChild(textarea);
    return { textarea, entry, helper, calls };
}

describe('xterm mid-composition send bookkeeping (WeChat voice double-send)', () => {
    it('records a mid-stream finalize send so compositionend only sends the remainder', async () => {
        // Live omtn-win chain: one long streaming composition; the IME confirms
        // each phrase with an unrecognized keydown (kc 252), xterm
        // _finalizeComposition(false)-es the snapshot "今天天气不错，挺风和" to
        // the PTY without bookkeeping, then the real compositionend re-sent the
        // WHOLE text — the prefix landed twice.
        const app = loadApp();
        const { textarea, entry, helper, calls } = makeXtermishEntry();

        app._afterTerminalRuntimeOpen(entry);
        expect(helper.__omtBookkeepsMidStreamSend).toBe(true);

        // Phrase 1 finalized mid-stream (composition still streaming).
        textarea.value = '今天天气不错，挺风和';
        helper._compositionPosition = { start: 0, end: 10 };
        helper._finalizeComposition(false);
        expect(calls).toEqual([{ when: 'mid', data: '今天天气不错，挺风和' }]);
        expect(helper._dataAlreadySent).toBe('今天天气不错，挺风和');

        // Streaming continues; the real compositionend commits the full text.
        textarea.value = '今天天气不错，挺风和日丽的。';
        helper._compositionPosition = { start: 0, end: 14 };
        helper._finalizeComposition(true);
        await new Promise((r) => setTimeout(r, 0));

        expect(calls).toEqual([
            { when: 'mid', data: '今天天气不错，挺风和' },
            { when: 'end', data: '日丽的。' },
        ]);
        // The PTY saw the sentence exactly once, in order.
        expect(calls.map((c) => c.data).join('')).toBe('今天天气不错，挺风和日丽的。');
    });

    it('leaves a helper that is not mid-composition untouched', () => {
        const app = loadApp();
        const { textarea, entry, helper } = makeXtermishEntry();
        app._afterTerminalRuntimeOpen(entry);

        helper._isComposing = false;
        helper._dataAlreadySent = 'keep';
        textarea.value = 'whatever';
        helper._finalizeComposition(false);
        expect(helper._dataAlreadySent).toBe('keep');
    });

    it('skips the patch silently when xterm internals are absent', () => {
        const app = loadApp();
        const textarea = document.createElement('textarea');
        const entry = {
            sessionId: 'sess-1',
            term: {},
            el: document.createElement('div'),
            disposables: [],
        };
        entry.el.appendChild(textarea);
        expect(() => app._afterTerminalRuntimeOpen(entry)).not.toThrow();
    });
});

describe('Chromium IME process-key interception', () => {
    function makePlainEntry() {
        const textarea = document.createElement('textarea');
        const entry = {
            sessionId: 'sess-1',
            term: {},
            el: document.createElement('div'),
            disposables: [],
        };
        entry.el.appendChild(textarea);
        return { textarea, entry };
    }

    function keydown(key, keyCode) {
        return new KeyboardEvent('keydown', {
            key, keyCode, which: keyCode, bubbles: true, cancelable: true,
        });
    }

    it('swallows Unidentified process keys before xterm sees them', () => {
        const app = loadApp();
        const { textarea, entry } = makePlainEntry();
        app._afterTerminalRuntimeOpen(entry);

        let seenByXterm = 0;
        textarea.addEventListener('keydown', () => { seenByXterm += 1; });

        const ev = keydown('Unidentified', 252);
        textarea.dispatchEvent(ev);

        expect(seenByXterm).toBe(0);
        expect(ev.defaultPrevented).toBe(true);
    });

    it('leaves 229 and ordinary keys untouched', () => {
        const app = loadApp();
        const { textarea, entry } = makePlainEntry();
        app._afterTerminalRuntimeOpen(entry);

        let seenByXterm = 0;
        textarea.addEventListener('keydown', () => { seenByXterm += 1; });

        textarea.dispatchEvent(keydown('Process', 229));
        textarea.dispatchEvent(keydown('a', 65));

        expect(seenByXterm).toBe(2);
    });
});
