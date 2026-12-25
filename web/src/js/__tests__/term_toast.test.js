// @vitest-environment jsdom
// Placement contract for showTermToast (File Paste / Insert Path notices):
// pinned to the TOP-CENTER of #terminalArea — the bottom-center band belongs
// to the inputbox / mobile soft keyboard, and the toast must not cover it.
// Falls back to the bottom toast when the area is absent. The real
// implementations are extracted from app.js the same way the other harness
// tests extract their methods.
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { readSource } from './helpers/source.js';

const appSrc = readSource('js/app.js');

// Match the DEFINITION (signature followed by " {"), not call sites — same
// scanner contract as paste_file_bridge.test.js.
function extractMethod(src, signature) {
    const start = src.indexOf(signature);
    if (start === -1) throw new Error('method not found: ' + signature);
    const bodyStart = src.indexOf(') {', start) + 3;
    let depth = 0;
    for (let i = bodyStart - 1; i < src.length; i++) {
        if (src[i] === '{') depth++;
        if (src[i] === '}') {
            depth--;
            if (depth === 0) return src.slice(bodyStart, i);
        }
    }
    throw new Error('method not closed: ' + signature);
}

function makeHarness() {
    const harness = {};
    harness.showToast = new Function(
        'text', 'ms', 'opts',
        extractMethod(appSrc, 'showToast(text, ms = 3200, opts = false) {'),
    ).bind(harness);
    harness.showTermToast = new Function(
        'text', 'ms',
        extractMethod(appSrc, 'showTermToast(text, ms) {'),
    ).bind(harness);
    return harness;
}

beforeEach(() => {
    document.body.innerHTML = '<div id="terminalArea"></div>';
});

afterEach(() => {
    vi.useRealTimers();
});

describe('showTermToast placement', () => {
    it('pins the toast to the top-center of #terminalArea, not the viewport bottom', () => {
        const app = makeHarness();
        app.showTermToast('pasted: /tmp/a.txt', 4000);
        const el = document.querySelector('#terminalArea .omt-toast');
        expect(el).not.toBeNull();
        expect(el.textContent).toBe('pasted: /tmp/a.txt');
        expect(el.style.position).toBe('absolute');
        expect(el.style.top).toBe('8px');
        expect(el.style.left).toBe('50%');
        expect(el.style.pointerEvents).toBe('none');
        // The bottom band is the inputbox/keyboard's — never render there.
        expect(el.style.bottom).toBe('');
    });

    it('falls back to the bottom-center toast when #terminalArea is absent', () => {
        document.getElementById('terminalArea').remove();
        const app = makeHarness();
        app.showTermToast('no area', 4000);
        const el = document.body.querySelector('.omt-toast');
        expect(el).not.toBeNull();
        expect(el.style.position).toBe('fixed');
        expect(el.style.bottom).toBe('calc(24px + max(var(--omt-safe-bottom, 0px), var(--omt-ime-bottom, 0px)))');
    });

    it('auto-removes after ms', () => {
        vi.useFakeTimers();
        const app = makeHarness();
        app.showTermToast('bye', 4000);
        expect(document.querySelector('.omt-toast')).not.toBeNull();
        vi.advanceTimersByTime(3999);
        expect(document.querySelector('.omt-toast')).not.toBeNull();
        vi.advanceTimersByTime(1);
        expect(document.querySelector('.omt-toast')).toBeNull();
    });

    it('dismisses normal toasts on click and provides a close button on action toasts', () => {
        const app = makeHarness();
        app.showToast('simple notice', 5000);
        const simple = document.querySelector('.omt-toast');
        expect(simple).not.toBeNull();
        expect(simple.querySelector('.omt-toast-close')).toBeNull();
        simple.click();
        expect(document.querySelector('.omt-toast')).toBeNull();

        const onAction = vi.fn();
        const onDismiss = vi.fn();
        app.showToast('moved group', 4000, { actionLabel: 'Undo', onAction, onDismiss });
        const actionToast = document.querySelector('.omt-toast.omt-toast-has-action');
        expect(actionToast).not.toBeNull();
        const closeBtn = actionToast.querySelector('.omt-toast-close');
        expect(closeBtn).not.toBeNull();
        closeBtn.click();
        expect(document.querySelector('.omt-toast')).toBeNull();
        expect(onAction).not.toHaveBeenCalled();
        expect(onDismiss).toHaveBeenCalledTimes(1);

        // Non-dismissible toasts ignore clicks and omit the close button.
        app.showToast('locked notice', 5000, { nonDismissible: true });
        const locked = document.querySelector('.omt-toast.omt-toast-locked');
        expect(locked).not.toBeNull();
        expect(locked.querySelector('.omt-toast-close')).toBeNull();
        locked.click();
        expect(document.querySelector('.omt-toast.omt-toast-locked')).not.toBeNull();
    });
});
