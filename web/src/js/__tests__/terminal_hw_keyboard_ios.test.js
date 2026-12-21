// @vitest-environment jsdom
// gitea #10: WKWebView on iOS never fires keypress for hardware keyboards.
// xterm's printable pipeline is keypress-driven and its input-event fallback
// drops a composed insertText after a seen keydown — so a bare SPACE from an
// iPad Bluetooth keyboard produced nothing (IME word-picks worked because
// composition rides its own path). These tests pin the iOS-shell keydown
// fallback installed by _afterTerminalRuntimeOpen: printable keys enter the
// UNIFIED data path (codex r1 P1 — frozen/connection/observer gates and the
// soft-keyboard Ctrl/Alt modifiers live there), xterm's dead-key marker is
// cleared on its behalf, IME composing keys and modifier/special keys stay
// on xterm's own paths, and non-iOS shells get no fallback at all.
import { describe, expect, it } from 'vitest';
import { readSource } from './helpers/source.js';

const terminalSource = readSource('js/terminal.js');

function loadApp(shellInfo) {
    const src = `
        class Harness {
            constructor() {
                this.isMobile = false;
                this.modifiersState = { ctrl: false, alt: false, shift: false, fn: false, caps: false };
                this._shellInfo = ${JSON.stringify(shellInfo)};
                this.currentSessionId = 'sess-1';
                this.sent = [];
                this.handled = [];
            }
            get modifiers() { return this._kb ? this._kb.modifiers : this.modifiersState; }
            _syncInputMode() {}
            _sendInput(sid, data) { this.sent.push([sid, data]); }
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

function makeEntry() {
    const el = document.createElement('div');
    const textarea = document.createElement('textarea');
    el.appendChild(textarea);
    document.body.appendChild(el);
    return {
        sessionId: 's1',
        el,
        term: { attachCustomKeyEventHandler() {}, _core: {} },
    };
}

function press(textarea, props) {
    const ev = new KeyboardEvent('keydown', Object.assign({
        key: ' ', bubbles: true, cancelable: true,
    }, props));
    textarea.dispatchEvent(ev);
    return ev;
}

describe('iOS hardware-keyboard printable fallback (gitea #10)', () => {
    it('routes a bare space through the unified data path and cancels the default insertion', () => {
        const app = loadApp({ mobile_shell: true, platform: 'ios' });
        // Instance override: the injected terminal.js body defines its own
        // _handleTerminalData (frozen/connection/… gates), so a class-body
        // stub would be shadowed — record at the instance level instead.
        app._handleTerminalData = (sid, data) => { app.handled.push([sid, data]); };
        const entry = makeEntry();
        app._afterTerminalRuntimeOpen(entry);
        const ta = entry.el.querySelector('textarea');
        const ev = press(ta, {});
        expect(app.handled).toEqual([['s1', ' ']]);
        expect(app.sent).toEqual([]); // never bypasses _handleTerminalData
        expect(ev.defaultPrevented).toBe(true);
        press(ta, { key: 'A' });
        expect(app.handled.at(-1)).toEqual(['s1', 'A']);
    });

    it('clears xterm’s dead-key marker when taking the composed character', () => {
        const app = loadApp({ mobile_shell: true, platform: 'ios' });
        app._handleTerminalData = (sid, data) => { app.handled.push([sid, data]); };
        const entry = makeEntry();
        entry.term._core._unprocessedDeadKey = true; // a Dead keydown armed it
        app._afterTerminalRuntimeOpen(entry);
        const ta = entry.el.querySelector('textarea');
        press(ta, { key: 'é' });
        expect(entry.term._core._unprocessedDeadKey).toBe(false);
        expect(app.handled.at(-1)).toEqual(['s1', 'é']);
    });

    it('stays out of the way: IME composing keys, other modifiers, and special keys go to xterm', () => {
        const app = loadApp({ mobile_shell: true, platform: 'ios' });
        app._handleTerminalData = (sid, data) => { app.handled.push([sid, data]); };
        const entry = makeEntry();
        app._afterTerminalRuntimeOpen(entry);
        const ta = entry.el.querySelector('textarea');
        press(ta, { isComposing: true });           // IME owns the key
        press(ta, { keyCode: 229, key: 'a' });      // process key (IME cycle; see takeover case)
        press(ta, { key: 'a', metaKey: true });     // cmd shortcuts
        press(ta, { key: 'Enter' });                // special key
        press(ta, { key: 'ArrowLeft' });
        press(ta, { key: 'Process' });
        expect(app.handled).toEqual([]);
    });

    it('gitea #10 r3: Ctrl+C interrupts by SEMANTICS (WebKit sends key="c" with keyCode 13 → xterm emits \\r)', () => {
        const app = loadApp({ mobile_shell: true, platform: 'ios' });
        app._handleTerminalData = (sid, data) => { app.handled.push([sid, data]); };
        const entry = makeEntry();
        app._afterTerminalRuntimeOpen(entry);
        const ta = entry.el.querySelector('textarea');
        // The upstream xterm bug shape (xtermjs/xterm.js#5742): keyCode 13
        // with key "c" + ctrl — xterm maps 13 to \r and submits the line.
        const ev = press(ta, { key: 'c', ctrlKey: true, keyCode: 13 });
        expect(app.handled).toEqual([['s1', '\x03']]);
        expect(ev.defaultPrevented).toBe(true);
        // The well-formed shape (keyCode 67) sends exactly once too — the
        // rescue claims it ahead of xterm either way.
        app.handled.length = 0;
        press(ta, { key: 'c', ctrlKey: true, keyCode: 67 });
        expect(app.handled).toEqual([['s1', '\x03']]);
        // A composing Ctrl+C stays with the IME; Ctrl+Alt/Cmd combos (copy
        // shortcuts, option keys) stay with xterm.
        app.handled.length = 0;
        press(ta, { key: 'c', ctrlKey: true, isComposing: true });
        press(ta, { key: 'c', ctrlKey: true, metaKey: true });
        press(ta, { key: 'c', ctrlKey: true, altKey: true });
        expect(app.handled).toEqual([]);
    });

    it('gitea #10 r3: a candidate-less IME space commits via the 229-cycle takeover', () => {
        const app = loadApp({ mobile_shell: true, platform: 'ios' });
        app._handleTerminalData = (sid, data) => { app.handled.push([sid, data]); };
        const entry = makeEntry();
        app._afterTerminalRuntimeOpen(entry);
        const ta = entry.el.querySelector('textarea');
        // xtermjs/xterm.js#5835: the iOS Chinese IME reports keyCode 229 with
        // isComposing=false for a candidate-less space, then commits via
        // insertText. xterm drops it after the seen keydown.
        press(ta, { keyCode: 229, key: 'Unidentified' });
        expect(app.handled).toEqual([]);
        const bi = new InputEvent('beforeinput', {
            inputType: 'insertText', data: ' ', bubbles: true, cancelable: true,
        });
        ta.dispatchEvent(bi);
        expect(app.handled).toEqual([['s1', ' ']]);
        expect(bi.defaultPrevented).toBe(true);
        // Two consecutive spaces are two independent cycles — no dedup loss.
        press(ta, { keyCode: 229, key: 'Unidentified' });
        const bi2 = new InputEvent('beforeinput', {
            inputType: 'insertText', data: ' ', bubbles: true, cancelable: true,
        });
        ta.dispatchEvent(bi2);
        expect(app.handled).toEqual([['s1', ' '], ['s1', ' ']]);
        // A non-cancelable commit still reaches the PTY (input path).
        press(ta, { keyCode: 229, key: 'Unidentified' });
        const inp = new InputEvent('input', { inputType: 'insertText', data: 'x', bubbles: true });
        ta.dispatchEvent(inp);
        expect(app.handled.at(-1)).toEqual(['s1', 'x']);
    });

    it('gitea #10 r3: Spacebar alias and Unidentified+code=Space still mean space; keyCode 252 stays swallowed', () => {
        const app = loadApp({ mobile_shell: true, platform: 'ios' });
        app._handleTerminalData = (sid, data) => { app.handled.push([sid, data]); };
        const entry = makeEntry();
        app._afterTerminalRuntimeOpen(entry);
        const ta = entry.el.querySelector('textarea');
        press(ta, { key: 'Spacebar' });
        expect(app.handled.at(-1)).toEqual(['s1', ' ']);
        press(ta, { key: 'Unidentified', code: 'Space' });
        expect(app.handled.at(-1)).toEqual(['s1', ' ']);
        // The WeChat-voice process key (keyCode 252 Unidentified) is still
        // swallowed by the narrowed IME guard — default prevented, no send.
        const ev252 = press(ta, { key: 'Unidentified', keyCode: 252 });
        expect(ev252.defaultPrevented).toBe(true);
        expect(app.handled.at(-1)).toEqual(['s1', ' ']);
    });

    it('r1 review: Ctrl+Shift+C (copy) and already-consumed events never SIGINT', () => {
        const app = loadApp({ mobile_shell: true, platform: 'ios' });
        app._handleTerminalData = (sid, data) => { app.handled.push([sid, data]); };
        const entry = makeEntry();
        app._afterTerminalRuntimeOpen(entry);
        const ta = entry.el.querySelector('textarea');
        // With a selection present, Ctrl+Shift+C is the copy combo — the
        // rescue must not layer a SIGINT on top of it.
        press(ta, { key: 'C', ctrlKey: true, shiftKey: true, keyCode: 67 });
        press(ta, { key: 'c', ctrlKey: true, shiftKey: true, keyCode: 13 });
        expect(app.handled).toEqual([]);
        // An earlier same-node handler already consumed the event.
        const consumed = press(ta, { key: ' ', cancelable: true });
        // simulate the copy-handler ordering: dispatch a second event that
        // arrives defaultPrevented (jsdom can't retro-mark, so build it)
        const ev = new KeyboardEvent('keydown', {
            key: ' ', bubbles: true, cancelable: false,
        });
        Object.defineProperty(ev, 'defaultPrevented', { get: () => true });
        ta.dispatchEvent(ev);
        expect(app.handled.filter((h) => h[1] === ' ').length).toBeLessThanOrEqual(1);
        void consumed;
    });

    it('r1 review: a 229 cycle hands back to xterm on compositionstart/keyup; non-cancelable beforeinput keeps ownership', () => {
        const app = loadApp({ mobile_shell: true, platform: 'ios' });
        app._handleTerminalData = (sid, data) => { app.handled.push([sid, data]); };
        const entry = makeEntry();
        app._afterTerminalRuntimeOpen(entry);
        const ta = entry.el.querySelector('textarea');
        // 229 → compositionstart → compositionend → insertText: the cycle
        // belongs to the composition path — the existing compositionend
        // handler sends '你' EXACTLY ONCE (mac/iOS WebKit fix in
        // terminal.js), and our 229 takeover must not add a second send.
        press(ta, { keyCode: 229, key: 'Unidentified' });
        ta.dispatchEvent(new CompositionEvent('compositionstart', { bubbles: true }));
        ta.dispatchEvent(new CompositionEvent('compositionend', { data: '你', bubbles: true }));
        ta.dispatchEvent(new InputEvent('beforeinput', {
            inputType: 'insertText', data: '你', bubbles: true, cancelable: true,
        }));
        expect(app.handled).toEqual([['s1', '你']]);
        // 229 → keyup (no commit): the cycle died; a later plain input is
        // xterm's again — we stay silent (no NEW sends beyond the '你').
        press(ta, { keyCode: 229, key: 'Unidentified' });
        ta.dispatchEvent(new KeyboardEvent('keyup', { key: 'Unidentified', bubbles: true }));
        ta.dispatchEvent(new InputEvent('input', { inputType: 'insertText', data: 'x', bubbles: true }));
        expect(app.handled).toEqual([['s1', '你']]);
        // 229 → NON-cancelable beforeinput → input: ownership survives the
        // uncancelable beforeinput and the input event sends exactly once.
        // With a pre-existing textarea value the browser-visible insertion
        // happens (simulate it), and the takeover must RESTORE the arming
        // baseline so xterm's deferred diff reads zero — no re-send (r2 P1),
        // no DEL from an emptied buffer (r1 P2).
        ta.value = 'old';
        press(ta, { keyCode: 229, key: 'Unidentified' });
        ta.dispatchEvent(new InputEvent('beforeinput', {
            inputType: 'insertText', data: ' ', bubbles: true, cancelable: false,
        }));
        expect(app.handled.length).toBe(1);
        ta.value = 'old '; // what the browser just inserted
        ta.dispatchEvent(new InputEvent('input', { inputType: 'insertText', data: ' ', bubbles: true }));
        expect(app.handled).toEqual([['s1', '你'], ['s1', ' ']]);
        expect(ta.value).toBe('old'); // baseline restored, deferred diff = 0
    });

    it('installs no fallback outside the iOS shell', () => {
        const app = loadApp({ mobile_shell: true, platform: 'android' });
        const entry = makeEntry();
        app._afterTerminalRuntimeOpen(entry);
        const ta = entry.el.querySelector('textarea');
        press(ta, {});
        press(ta, { key: 'c', ctrlKey: true, keyCode: 13 });
        expect(app.handled).toEqual([]);
    });

    it('the REAL unified path applies the soft-keyboard Ctrl modifier (codex r1 P1)', () => {
        // Load the real _handleTerminalData from terminal.js (renamed to
        // avoid clashing with the recording stub in the primary harness).
        const harnessSrc = `
            class Harness2 {
                constructor() { this.modifiersState = { ctrl: true, alt: false, shift: false, fn: false, caps: false }; this.sent = []; }
                get modifiers() { return this.modifiersState; }
                _filterTerminalQueries(d) { return d; }
                _sendInput(sid, data) { this.sent.push([sid, data]); }
                _recordTerminalOutbound() {}
                clearModifiers() { this.modifiersState = { ctrl: false, alt: false, shift: false, fn: false, caps: false }; }
                ${terminalSource.replace(/_handleTerminalData\(sessionId, data, entry\) \{/, '_handleTerminalData_REAL(sessionId, data, entry) {')}
            }
            return new Harness2();
        `;
        const h2 = new Function(harnessSrc)();
        const entry = makeEntry();
        entry.ws = { readyState: WebSocket.OPEN };
        entry.snapshotReplay = { recordOutboundData() {} };
        // Virtual Ctrl from the soft keyboard + hardware 'c' → \x03.
        h2._handleTerminalData_REAL('s1', 'c', entry);
        expect(h2.sent).toEqual([['s1', '\x03']]);
    });
});
