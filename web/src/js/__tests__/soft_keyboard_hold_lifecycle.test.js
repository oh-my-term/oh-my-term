// @vitest-environment jsdom
//
// Session-switch phantom Enter (2026-09-02): a leaked soft-keyboard hold
// (long-press repeat whose touchend/touchcancel was swallowed by an Android
// system gesture / screen-off / WebView pause) keeps calling btn.click() every
// 80ms, and host.send reads currentSessionId at send time — so switching back
// to a session where a TUI (claude code) is waiting on a confirm prompt
// auto-answers it with the first \r.
//
// Contract pinned here:
//   1. cancelAllHolds() stops repeat sends and invalidates in-flight arms.
//   2. Session switch (connectTerminal isNewSession), soft-keyboard
//      collapse/toggle, whole-panel hide, and page backgrounding all cancel
//      holds.
//   3. Normal taps and normal touchend-driven cancellation are unaffected.
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { readSource } from './helpers/source.js';
import { SoftKeyboard } from '../soft_keyboard.js';

const kbSrc = readSource('js/soft_keyboard.js');
const integrationSrc = readSource('js/keyboard.js');
const appSrc = readSource('js/app.js');
const terminalSrc = readSource('js/terminal.js');
const bodySrc = readSource('body.html');

function keyboardDom() {
    const start = bodySrc.indexOf('<!-- Soft Keyboard v3');
    const end = bodySrc.indexOf('\n\n<!-- FAB removed', start);
    return bodySrc.slice(start, end);
}

function makeHost() {
    return {
        sent: [],
        isMobile: () => true,
        canSend: () => true,
        send(seq) { this.sent.push(seq); },
        requestFit() {},
        syncGeometry() {},
        inputSuppressed: () => false,
        forEachTextarea() {},
        focusTerminal() {},
        jsArg: (v) => JSON.stringify(String(v ?? '')),
    };
}

function touchEvent(type, x = 10, y = 10) {
    const ev = new Event(type, { bubbles: true, cancelable: true });
    ev.touches = [{ clientX: x, clientY: y }];
    ev.changedTouches = ev.touches;
    return ev;
}

function enterKey() {
    const el = document.querySelector('#kbFull .kb-enter');
    expect(el, 'Enter key rendered with kb-enter class').toBeTruthy();
    return el;
}

beforeEach(() => {
    vi.useFakeTimers();
    document.body.innerHTML = keyboardDom();
    localStorage.clear();
});

afterEach(() => {
    vi.useRealTimers();
});

describe('soft keyboard hold lifecycle: leaked repeat must not retarget \\r', () => {
    it('holding Enter commits pending Pinyin once without sending a newline', () => {
        const host = makeHost();
        const kb = new SoftKeyboard(host, () => []);
        kb.setup();
        kb.switchLayout();
        kb.sendSoftKey('n');
        kb.sendSoftKey('i');
        const key = enterKey();
        key.dispatchEvent(touchEvent('touchstart'));
        vi.advanceTimersByTime(1200);
        key.dispatchEvent(touchEvent('touchend'));
        expect(host.sent).toEqual(['ni']);
    });

    it('session cancellation discards pending Pinyin and invalidates its candidate buttons', () => {
        const host = makeHost();
        const kb = new SoftKeyboard(host, () => [{ text: '你', end: 2 }]);
        kb.setup();
        kb.switchLayout();
        kb.sendSoftKey('n');
        kb.sendSoftKey('i');
        const candidate = document.querySelector('.kb-ime-candidates button');
        expect(candidate.textContent).toBe('你');
        kb.cancelAllHolds();
        candidate.click();
        expect(host.sent).toEqual([]);
        expect(document.querySelector('.kb-ime-input').textContent).toBe('');
    });

    it('repeat runs while leaked, stops dead at cancelAllHolds()', () => {
        const host = makeHost();
        const kb = new SoftKeyboard(host);
        kb.setup();
        const key = enterKey();

        // touchstart with NO touchend — the leak (system gesture swallowed it)
        key.dispatchEvent(touchEvent('touchstart'));
        vi.advanceTimersByTime(350 + 50 + 80 * 3);
        const duringLeak = host.sent.filter(s => s === '\r').length;
        expect(duringLeak).toBeGreaterThanOrEqual(3);

        // session switch fires this — no further \r may leave
        kb.cancelAllHolds();
        vi.advanceTimersByTime(80 * 20);
        expect(host.sent.filter(s => s === '\r')).toHaveLength(duringLeak);
    });

    it('cancelAllHolds() before the arm timer fires prevents the repeat entirely', () => {
        const host = makeHost();
        const kb = new SoftKeyboard(host);
        kb.setup();
        const key = enterKey();

        key.dispatchEvent(touchEvent('touchstart'));
        vi.advanceTimersByTime(100); // arm timer still pending
        kb.cancelAllHolds();
        vi.advanceTimersByTime(350 + 50 + 80 * 10);
        expect(host.sent.filter(s => s === '\r')).toHaveLength(0);
    });

    it('page hidden (visibilitychange) cancels a leaked repeat', () => {
        const host = makeHost();
        const kb = new SoftKeyboard(host);
        kb.setup();
        const key = enterKey();

        key.dispatchEvent(touchEvent('touchstart'));
        vi.advanceTimersByTime(350 + 50 + 80);
        const before = host.sent.length;

        Object.defineProperty(document, 'hidden', { configurable: true, get: () => true });
        try {
            document.dispatchEvent(new Event('visibilitychange'));
        } finally {
            Object.defineProperty(document, 'hidden', { configurable: true, get: () => false });
        }
        vi.advanceTimersByTime(80 * 10);
        expect(host.sent.length).toBe(before);
    });

    it('collapseSoftKeyboard() cancels a leaked repeat', () => {
        const host = makeHost();
        const kb = new SoftKeyboard(host);
        kb.setup();
        // The board ships collapsed; expand it the way a user would first.
        kb.toggleSoftKeyboard();
        const key = enterKey();

        key.dispatchEvent(touchEvent('touchstart'));
        vi.advanceTimersByTime(350 + 50 + 80);
        const before = host.sent.filter(s => s === '\r').length;
        expect(before).toBeGreaterThanOrEqual(1);
        kb.collapseSoftKeyboard();
        vi.advanceTimersByTime(80 * 10);
        // The count must not grow after collapse — this is the actual
        // cancellation claim (a bare >=1 would pass even while leaking).
        expect(host.sent.filter(s => s === '\r')).toHaveLength(before);
        expect(kb._activeHolds.size).toBe(0);
    });

    it('late touchend after cancelAllHolds() must not send the final Enter', () => {
        const host = makeHost();
        const kb = new SoftKeyboard(host);
        kb.setup();
        const key = enterKey();

        // touch pressed, session switches mid-touch (cancelAllHolds), the
        // touchend arrives only afterwards — it used to fire btn.click()
        // and send one phantom \r into the newly-selected session.
        key.dispatchEvent(touchEvent('touchstart'));
        kb.cancelAllHolds();
        key.dispatchEvent(touchEvent('touchend'));
        vi.advanceTimersByTime(350 + 50 + 80 * 5);
        expect(host.sent.filter(s => s === '\r')).toHaveLength(0);
    });

    it('late touchend after cancelAllHolds() must not commit an open popup', () => {
        const host = makeHost();
        const kb = new SoftKeyboard(host);
        kb.setup();
        // find a popup-type key (long-press char variants)
        const popupKey = document.querySelector('#kbFull [data-lp="popup"]');
        expect(popupKey, 'a data-lp=popup key exists').toBeTruthy();

        popupKey.dispatchEvent(touchEvent('touchstart'));
        vi.advanceTimersByTime(350 + 80); // arm fires, popup opens
        expect(kb._popup).toBeTruthy();
        kb.cancelAllHolds(); // session switch mid-popup
        popupKey.dispatchEvent(touchEvent('touchend')); // late release
        vi.advanceTimersByTime(80 * 5);
        // No key data may leave after the cancel — not the popup's original
        // char, not a variant selection.
        expect(host.sent.length).toBe(0);
    });

    it('normal short tap still sends exactly one Enter (touchend path intact)', () => {
        const host = makeHost();
        const kb = new SoftKeyboard(host);
        kb.setup();
        const key = enterKey();

        key.dispatchEvent(touchEvent('touchstart'));
        vi.advanceTimersByTime(50); // well under _lpDelay+50
        key.dispatchEvent(touchEvent('touchend'));
        vi.advanceTimersByTime(350 + 50 + 80 * 5);
        expect(host.sent.filter(s => s === '\r')).toHaveLength(1);
    });

    it('normal long-press repeat stops on touchend as before', () => {
        const host = makeHost();
        const kb = new SoftKeyboard(host);
        kb.setup();
        const key = enterKey();

        key.dispatchEvent(touchEvent('touchstart'));
        vi.advanceTimersByTime(350 + 50 + 80 * 2);
        const during = host.sent.filter(s => s === '\r').length;
        expect(during).toBeGreaterThanOrEqual(2);
        key.dispatchEvent(touchEvent('touchend'));
        vi.advanceTimersByTime(80 * 10);
        // touchend itself delivers one final click (repeat keys do not set
        // _lpFired) — repeats + 1 final, then silence.
        expect(host.sent.filter(s => s === '\r')).toHaveLength(during + 1);
        expect(kb._activeHolds.size).toBe(0);
    });

    it('cancelAllHolds() clears the registry (idempotent, no dangling entries)', () => {
        const host = makeHost();
        const kb = new SoftKeyboard(host);
        kb.setup();
        // long-press two different repeat keys (Enter + Backspace)
        const enter = document.querySelector('#kbFull .kb-enter');
        const back = document.querySelector('#kbFull .kb-key[class*="backspace"], #kbFull [data-lp="repeat"]:not(.kb-enter)');
        enter.dispatchEvent(touchEvent('touchstart'));
        if (back) back.dispatchEvent(touchEvent('touchstart', 30, 30));
        expect(kb._activeHolds.size).toBeGreaterThanOrEqual(1);

        kb.cancelAllHolds();
        expect(kb._activeHolds.size).toBe(0);
        kb.cancelAllHolds(); // idempotent
        expect(kb._activeHolds.size).toBe(0);
    });
});

describe('hold-cancel integration contracts (host wiring)', () => {
    it('keyboard.js exposes cancelKeyboardHolds delegating to the component', () => {
        expect(integrationSrc).toContain('cancelKeyboardHolds()');
        expect(integrationSrc).toContain('cancelAllHolds');
    });

    it('terminal.js connectTerminal cancels keyboard holds on session switch', () => {
        const idxSwitch = terminalSrc.indexOf('if (isNewSession) {');
        const idxCall = terminalSrc.indexOf('this.cancelKeyboardHolds?.()');
        expect(idxSwitch).toBeGreaterThan(-1);
        expect(idxCall).toBeGreaterThan(idxSwitch);
        // The call must be inside the isNewSession block (before the next
        // major statement after it), not somewhere unrelated.
        expect(idxCall - idxSwitch).toBeLessThan(400);
    });

    it('app.js cancels keyboard holds when the whole panel is hidden', () => {
        expect(appSrc).toContain('cancelKeyboardHolds');
    });

    it('soft_keyboard.js registers holds for cancellation and gates them by generation', () => {
        expect(kbSrc).toContain('_activeHolds');
        expect(kbSrc).toContain('_holdGen');
        expect(kbSrc).toContain('cancelAllHolds()');
    });
});
