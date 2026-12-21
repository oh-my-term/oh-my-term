// @vitest-environment jsdom
import { describe, it, expect, vi } from 'vitest';
import { readSource } from './helpers/source.js';

const utilsSource = readSource('js/utils.js');

function loadApp() {
    const src = `
        class Harness {
            escHtml(s) { return String(s).replace(/[&<>"']/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c])); }
            escAttr(s) { return this.escHtml(s); }
            _emitCdpEvent() {}
            ${utilsSource}
        }
        return new Harness();
    `;
    return new Function(src)();
}

describe('Prompt clear action', () => {
    it('renders an optional clear button that empties and refocuses the prompt input', async () => {
        vi.useFakeTimers();
        const app = loadApp();
        const promise = app.showPrompt('Rename', 'Rename to:', {
            defaultValue: 'old-name.txt',
            clearable: true,
        });
        const input = document.getElementById('_promptInput');
        const clear = document.getElementById('_promptClear');
        expect(input.value).toBe('old-name.txt');
        expect(clear).toBeTruthy();

        clear.click();

        expect(input.value).toBe('');
        expect(document.activeElement).toBe(input);
        document.getElementById('_promptCancel').click();
        await expect(promise).resolves.toBeNull();
        vi.useRealTimers();
    });

    it('places the caret at the end of a prefilled input after focus', async () => {
        vi.useFakeTimers();
        const app = loadApp();
        const promise = app.showPrompt('Rename', 'Rename to:', { defaultValue: 'fpilot-authz' });
        const input = document.getElementById('_promptInput');
        vi.advanceTimersByTime(100);

        expect(document.activeElement).toBe(input);
        expect(input.selectionStart).toBe('fpilot-authz'.length);
        expect(input.selectionEnd).toBe('fpilot-authz'.length);

        document.getElementById('_promptCancel').click();
        await expect(promise).resolves.toBeNull();
        vi.useRealTimers();
    });
});

describe('Prompt IME Enter guard', () => {
    function openPrompt(app) {
        const promise = app.showPrompt('Rename', 'Rename to:', { defaultValue: 'fpilot-authz' });
        const input = document.getElementById('_promptInput');
        return { promise, input };
    }

    function keydown(input, init = {}) {
        const event = new KeyboardEvent('keydown', {
            key: 'Enter', bubbles: true, cancelable: true,
        });
        // jsdom cannot set these via the constructor — assign directly.
        if (init.isComposing !== undefined) {
            Object.defineProperty(event, 'isComposing', { value: init.isComposing });
        }
        if (init.keyCode !== undefined) {
            Object.defineProperty(event, 'keyCode', { value: init.keyCode });
        }
        input.dispatchEvent(event);
        return event;
    }

    it('ignores the Enter that commits an IME composition and submits the next one', async () => {
        vi.useFakeTimers();
        const app = loadApp();
        const { promise, input } = openPrompt(app);
        vi.advanceTimersByTime(100);

        // Safari/WebKit order: compositionend lands BEFORE the keydown, so
        // isComposing is already false on the committing Enter.
        input.dispatchEvent(new Event('compositionend'));
        keydown(input, { isComposing: false });
        await expect(Promise.race([promise, 'pending'])).resolves.toBe('pending');

        // The next, deliberate Enter (past the commit window) submits.
        vi.advanceTimersByTime(150);
        keydown(input);
        await expect(promise).resolves.toBe('fpilot-authz');
        vi.useRealTimers();
    });

    it('ignores composing keydowns (keyCode 229) outright', async () => {
        vi.useFakeTimers();
        const app = loadApp();
        const { promise, input } = openPrompt(app);
        vi.advanceTimersByTime(100);

        keydown(input, { isComposing: true });
        keydown(input, { keyCode: 229 });
        await expect(Promise.race([promise, 'pending'])).resolves.toBe('pending');

        vi.advanceTimersByTime(150);
        keydown(input);
        await expect(promise).resolves.toBe('fpilot-authz');
        vi.useRealTimers();
    });
});

describe('Prompt keyboard interaction (tab order + Enter routing)', () => {
    function enterKeydown(el, init = {}) {
        const event = new KeyboardEvent('keydown', {
            key: 'Enter', bubbles: true, cancelable: true,
        });
        if (init.isComposing !== undefined) {
            Object.defineProperty(event, 'isComposing', { value: init.isComposing });
        }
        el.dispatchEvent(event);
        return event;
    }

    it('tabs input → OK when there is no checkbox (device rename shape)', async () => {
        vi.useFakeTimers();
        const app = loadApp();
        const promise = app.showPrompt('Rename', 'Rename to:', {});
        const input = document.getElementById('_promptInput');
        const ok = document.getElementById('_promptOk');
        const cancel = document.getElementById('_promptCancel');
        expect(input.tabIndex).toBe(1);
        expect(ok.tabIndex).toBe(2);
        // cancel keeps DOM-order tabbing (tabIndex 0 = after positive path)
        expect(cancel.tabIndex).toBeFalsy();
        document.getElementById('_promptCancel').click();
        await expect(promise).resolves.toBeNull();
        vi.useRealTimers();
    });

    it('tabs input → checkbox → OK when a checkbox row exists (session rename shape)', async () => {
        vi.useFakeTimers();
        const app = loadApp();
        const opts = { checkbox: { labelHtml: 'also send /rename', checked: false } };
        const promise = app.showPrompt('Rename', 'Rename to:', opts);
        const input = document.getElementById('_promptInput');
        const checkbox = document.getElementById('_promptCheckbox');
        const ok = document.getElementById('_promptOk');
        expect(input.tabIndex).toBe(1);
        expect(checkbox.tabIndex).toBe(2);
        expect(ok.tabIndex).toBe(3);
        expect(input.tabIndex < checkbox.tabIndex).toBe(true);
        expect(checkbox.tabIndex < ok.tabIndex).toBe(true);
        document.getElementById('_promptCancel').click();
        await expect(promise).resolves.toBeNull();
        vi.useRealTimers();
    });

    it('Enter on the focused checkbox submits OK', async () => {
        vi.useFakeTimers();
        const app = loadApp();
        const opts = { checkbox: { labelHtml: 'also send /rename', checked: false } };
        const promise = app.showPrompt('Rename', 'Rename to:', opts);
        const input = document.getElementById('_promptInput');
        input.value = 'new-name';
        const checkbox = document.getElementById('_promptCheckbox');
        checkbox.focus();
        enterKeydown(checkbox);
        await expect(promise).resolves.toBe('new-name');
        expect(opts.checkbox.checked).toBe(false);
        vi.useRealTimers();
    });

    it('Enter on a focused button is left to the button itself (no modal steal)', async () => {
        vi.useFakeTimers();
        const app = loadApp();
        const promise = app.showPrompt('Rename', 'Rename to:', {});
        const input = document.getElementById('_promptInput');
        input.value = 'new-name';
        const cancel = document.getElementById('_promptCancel');
        enterKeydown(cancel);
        await expect(Promise.race([promise, 'pending'])).resolves.toBe('pending');
        document.getElementById('_promptCancel').click();
        await expect(promise).resolves.toBeNull();
        vi.useRealTimers();
    });
});

describe('Prompt focus trap (rename popup)', () => {
    // jsdom has no layout: every box measures 0×0, which the trap reads as
    // hidden. Give the dialog's controls a fake size.
    function makeVisible(root) {
        root.querySelectorAll('*').forEach((el) => {
            Object.defineProperty(el, 'offsetWidth', { value: 10, configurable: true });
            Object.defineProperty(el, 'offsetHeight', { value: 10, configurable: true });
        });
    }

    function tabKeydown(el, init = {}) {
        const event = new KeyboardEvent('keydown', {
            key: 'Tab', bubbles: true, cancelable: true, ...init,
        });
        el.dispatchEvent(event);
        return event;
    }

    it('Tab wraps inside the dialog instead of walking into the page behind it', async () => {
        const app = loadApp();
        const promise = app.showPrompt('Rename', 'Rename to:', {});
        const modal = document.querySelector('.modal-overlay');
        makeVisible(modal);
        // A page control BEHIND the overlay, like the terminal or sidebar.
        const behind = document.createElement('button');
        document.body.appendChild(behind);
        behind.focus();

        // Focus outside the dialog: the trap pulls it back to the first stop.
        tabKeydown(behind);
        expect(document.activeElement).toBe(document.getElementById('_promptInput'));

        // From the last stop (Cancel, tabindex 0 in DOM order) → first stop.
        const cancel = document.getElementById('_promptCancel');
        cancel.focus();
        tabKeydown(cancel);
        expect(document.activeElement).toBe(document.getElementById('_promptInput'));

        document.getElementById('_promptCancel').click();
        await expect(promise).resolves.toBeNull();
        behind.remove();
    });

    it('Shift+Tab from the first stop wraps to the last', async () => {
        const app = loadApp();
        const promise = app.showPrompt('Rename', 'Rename to:', {});
        const modal = document.querySelector('.modal-overlay');
        makeVisible(modal);
        const input = document.getElementById('_promptInput');
        input.focus();
        tabKeydown(input, { shiftKey: true });
        expect(modal.contains(document.activeElement)).toBe(true);
        expect(document.activeElement).not.toBe(input);
        document.getElementById('_promptCancel').click();
        await expect(promise).resolves.toBeNull();
    });
});

describe('Prompt CDP history redaction (#227)', () => {
    function cdpStub() {
        return { history: [], pending: null, _dismiss: null, _modalQueue: [], _modalWaiters: [] };
    }

    it('records [redacted] for password prompts in cdp history and events', async () => {
        const app = loadApp();
        const events = [];
        app._emitCdpEvent = (name, payload) => events.push([name, payload]);
        window.__omt_cdp = cdpStub();

        const promise = app.showPrompt('Unlock Connection Key', 'body', { type: 'password' });
        document.getElementById('_promptInput').value = 'super-secret';
        document.getElementById('_promptOk').click();
        await expect(promise).resolves.toBe('super-secret');

        expect(window.__omt_cdp.history[0].response).toBe('[redacted]');
        const dismissed = events.find(([name]) => name === 'modal_dismissed');
        expect(dismissed[1].response).toBe('[redacted]');
        delete window.__omt_cdp;
    });

    it('records the raw response for non-password prompts', async () => {
        const app = loadApp();
        window.__omt_cdp = cdpStub();

        const promise = app.showPrompt('Comment', 'comment:', {});
        document.getElementById('_promptInput').value = 'plain-value';
        document.getElementById('_promptOk').click();
        await expect(promise).resolves.toBe('plain-value');

        expect(window.__omt_cdp.history[0].response).toBe('plain-value');
        delete window.__omt_cdp;
    });
});
