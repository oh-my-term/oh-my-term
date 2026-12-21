// @vitest-environment jsdom
import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import { installDebugConsole } from '../debug_console.js';

describe('installDebugConsole', () => {
    let api;
    beforeEach(() => {
        api = installDebugConsole(window);
    });
    afterEach(() => {
        if (api) api.restore();
        const el = document.getElementById('omtDebugConsole');
        if (el && el.parentNode) el.parentNode.removeChild(el);
    });

    it('installs window.__omtDebug and returns it', () => {
        expect(api).toBeTruthy();
        expect(window.__omtDebug).toBe(api);
        expect(api._installed).toBe(true);
    });

    it('is idempotent — a second install returns the same api', () => {
        expect(installDebugConsole(window)).toBe(api);
    });

    it('captures console.warn into the buffer with level + stringified payload', () => {
        console.warn('hello-debug', { a: 1 });
        const last = api.entries[api.entries.length - 1];
        expect(last.level).toBe('warn');
        expect(last.text).toContain('hello-debug');
        expect(last.text).toContain('"a":1');
    });

    it('stringifies Error payloads with the stack/message', () => {
        console.error(new Error('boom'));
        const last = api.entries[api.entries.length - 1];
        expect(last.level).toBe('error');
        expect(last.text).toContain('boom');
    });

    it('captures window error events (filename + lineno)', () => {
        window.dispatchEvent(new ErrorEvent('error', { message: 'kaboom', filename: 'a.js', lineno: 7, colno: 3 }));
        const last = api.entries[api.entries.length - 1];
        expect(last.level).toBe('error');
        expect(last.text).toContain('kaboom');
        expect(last.text).toContain('a.js:7:3');
    });

    it('capture path used by unhandledrejection (push with reason)', () => {
        // jsdom lacks PromiseRejectionEvent; onRejection reduces to this push.
        api.push('error', '[unhandledrejection]', new Error('rejected-reason'));
        const last = api.entries[api.entries.length - 1];
        expect(last.level).toBe('error');
        expect(last.text).toContain('unhandledrejection');
        expect(last.text).toContain('rejected-reason');
    });

    it('ring buffer caps at MAX_ENTRIES (500)', () => {
        for (let i = 0; i < 600; i++) console.info('fill-' + i);
        expect(api.entries.length).toBeLessThanOrEqual(500);
        expect(api.entries[api.entries.length - 1].text).toContain('fill-599');
    });

    it('show() builds the panel and removes omt-debug-hidden; hide() re-adds it', () => {
        api.show();
        const panel = document.getElementById('omtDebugConsole');
        expect(panel).toBeTruthy();
        expect(panel.classList.contains('omt-debug-hidden')).toBe(false);
        api.hide();
        expect(panel.classList.contains('omt-debug-hidden')).toBe(true);
    });

    it('Ctrl+Shift+D capture-phase keydown toggles the panel open', () => {
        document.dispatchEvent(new KeyboardEvent('keydown', {
            key: 'D', ctrlKey: true, shiftKey: true, bubbles: true, cancelable: true,
        }));
        const panel = document.getElementById('omtDebugConsole');
        expect(panel).toBeTruthy();
        expect(panel.classList.contains('omt-debug-hidden')).toBe(false);
    });

    it('plain "d" without modifiers does not open the panel', () => {
        document.dispatchEvent(new KeyboardEvent('keydown', { key: 'd', bubbles: true }));
        expect(document.getElementById('omtDebugConsole')).toBeNull();
    });

    it('formatAll renders timestamped lines', () => {
        console.warn('line-1');
        const out = api.formatAll();
        expect(out).toContain('WARN');
        expect(out).toContain('line-1');
    });

    it('restore() unwires overrides and listeners', () => {
        expect(api._installed).toBe(true);
        api.restore();
        expect(window.__omtDebug).toBeUndefined();
        // console.warn works again without throwing
        expect(() => console.warn('after-restore')).not.toThrow();
    });
});

describe('debug console log tools', () => {
    let api;
    beforeEach(() => {
        api = installDebugConsole(window);
        api.show();
    });
    afterEach(() => {
        if (api) api.restore();
        const el = document.getElementById('omtDebugConsole');
        if (el && el.parentNode) el.parentNode.removeChild(el);
        delete window.__omtShellBridge;
    });

    function rows() {
        return Array.from(document.querySelectorAll('.omt-debug-line'));
    }
    function fillFilter(value) {
        const f = document.querySelector('.omt-debug-filter');
        f.value = value;
        f.dispatchEvent(new Event('input', { bubbles: true }));
    }

    it('pause freezes rendering while still buffering, and resume catches up', async () => {
        console.warn('before-pause');
        document.querySelector('[data-act="pause"]').click();
        // Pause snaps the DOM to the frozen snapshot (a rAF queued before
        // the click must not leave the screen one frame behind).
        expect(rows().length).toBe(1);
        console.warn('while-paused-1');
        console.warn('while-paused-2');
        // No further renders while paused — the selection survives.
        expect(rows().length).toBe(1);
        // But the entries are still recorded (nothing is lost).
        expect(api.entries.some((e) => e.text.includes('while-paused-1'))).toBe(true);
        expect(document.querySelector('.omt-debug-count').textContent).toContain('paused');

        // Copy/Export must see the FROZEN view, not lines that arrived
        // after the pause (otherwise “pause to copy what I see” copies more).
        const copied = [];
        window.__omtShellBridge = {
            writeClipboardText: async (_win, _info, { text }) => { copied.push(text); },
        };
        document.querySelector('[data-act="copy"]').click();
        await new Promise((resolve) => setTimeout(resolve, 0));
        expect(copied[0]).toContain('before-pause');
        expect(copied[0]).not.toContain('while-paused-1');

        // Filtering while paused also operates on the frozen view.
        fillFilter('while-paused');
        expect(rows().length).toBe(0);
        fillFilter('');

        document.querySelector('[data-act="pause"]').click();
        expect(rows().some((r) => r.textContent.includes('while-paused-2'))).toBe(true);
    });

    it('public clear() while paused keeps the frozen view empty', async () => {
        document.querySelector('[data-act="pause"]').click();
        console.warn('after-pause');
        expect(document.querySelector('.omt-debug-count').textContent).toContain('paused +1');
        api.clear();
        // A line arriving after the Clear is buffered but must NOT reappear
        // in the frozen view (screen, filter, Copy, Export).
        console.warn('after-clear');
        const text = document.querySelector('.omt-debug-count').textContent;
        expect(text).toContain('0/0');
        expect(api.entries.some((e) => e.text.includes('after-clear'))).toBe(true);
        fillFilter('after-clear');
        expect(rows().length).toBe(0);
        const copied = [];
        window.__omtShellBridge = {
            writeClipboardText: async (_win, _info, { text: value }) => { copied.push(value); },
        };
        document.querySelector('[data-act="copy"]').click();
        await new Promise((resolve) => setTimeout(resolve, 0));
        expect(copied.length).toBe(0); // nothing visible → no clipboard write
        fillFilter('');
    });

    it('filter keeps only matching lines and restores when cleared', () => {
        console.warn('alpha-line');
        console.warn('beta-line');
        fillFilter('beta');
        const filtered = rows().map((r) => r.textContent);
        expect(filtered.some((t) => t.includes('beta-line'))).toBe(true);
        expect(filtered.some((t) => t.includes('alpha-line'))).toBe(false);
        fillFilter('');
        expect(rows().length).toBeGreaterThanOrEqual(2);
    });

    it('Copy goes through the shell bridge (WKWebView clipboard can hang)', async () => {
        const copied = [];
        window.__omtShellBridge = {
            writeClipboardText: async (_win, _info, { text }) => { copied.push(text); },
        };
        console.warn('copy-me-line');
        document.querySelector('[data-act="copy"]').click();
        await new Promise((resolve) => setTimeout(resolve, 0));
        expect(copied.length).toBe(1);
        expect(copied[0]).toContain('copy-me-line');
    });

    it('Copy honours the active filter', async () => {
        const copied = [];
        window.__omtShellBridge = {
            writeClipboardText: async (_win, _info, { text }) => { copied.push(text); },
        };
        console.warn('keep-me');
        console.warn('drop-me');
        fillFilter('keep-me');
        document.querySelector('[data-act="copy"]').click();
        await new Promise((resolve) => setTimeout(resolve, 0));
        expect(copied[0]).toContain('keep-me');
        expect(copied[0]).not.toContain('drop-me');
    });

    it('Export downloads the visible lines as a .log file', async () => {
        const createObjectURL = URL.createObjectURL;
        const revokeObjectURL = URL.revokeObjectURL;
        const click = HTMLAnchorElement.prototype.click;
        const downloads = [];
        URL.createObjectURL = () => 'blob:fake';
        URL.revokeObjectURL = () => {};
        HTMLAnchorElement.prototype.click = function () { downloads.push(this.download); };
        try {
            console.warn('export-me-line');
            document.querySelector('[data-act="export"]').click();
            document.querySelector('[data-export="save"]').click();
            await new Promise((resolve) => setTimeout(resolve, 0));
            expect(downloads.length).toBe(1);
            expect(downloads[0]).toMatch(/^omt-debug-.*\.log$/);
        } finally {
            URL.createObjectURL = createObjectURL;
            URL.revokeObjectURL = revokeObjectURL;
            HTMLAnchorElement.prototype.click = click;
        }
    });
});

describe('debug console input line', () => {
    let api;
    beforeEach(() => {
        api = installDebugConsole(window);
        api.show();
    });
    afterEach(() => {
        if (api) api.restore();
        const el = document.getElementById('omtDebugConsole');
        if (el && el.parentNode) el.parentNode.removeChild(el);
        delete window.app;
    });

    function inputLine() {
        return document.querySelector('.omt-debug-input');
    }

    function submit(line) {
        const input = inputLine();
        input.value = line;
        input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
    }

    it('runs a built-in command from the input line and logs the echo', () => {
        window.app = { terminals: {}, sessions: [], devices: [] };
        submit('devices');
        const texts = api.entries.map((e) => e.text);
        expect(texts).toContain('> devices');
        // empty device list surfaces the explicit warn, not a crash
        expect(texts.some((t) => t.includes('no devices'))).toBe(true);
    });

    it('reports unknown commands instead of staying silent', () => {
        submit('bogus');
        const last = api.entries[api.entries.length - 1];
        expect(last.level).toBe('error');
        expect(last.text).toContain('unknown command: bogus');
    });

    it('sel reports selection liveness for the first terminal entry', () => {
        window.app = {
            terminals: { s1: { sessionId: 's1abc', term: {
                hasSelection: () => true,
                getSelection: () => 'picked words',
                getSelectionPosition: () => ({ start: { x: 2, y: 3 }, end: { x: 9, y: 3 } }),
            } } },
        };
        submit('sel');
        const last = api.entries[api.entries.length - 1];
        expect(last.level).toBe('info');
        expect(last.text).toContain('"hasSelection":true');
        expect(last.text).toContain('picked words');
    });

    it('declines dynamic evaluation on bundled pages', () => {
        const meta = document.createElement('meta');
        meta.httpEquiv = 'Content-Security-Policy';
        meta.content = "script-src 'self'";
        document.head.append(meta);
        try {
            submit('js 1 + 2');
            expect(api.entries.at(-1).text).toContain('Dynamic evaluation is disabled');
        } finally {
            meta.remove();
        }
    });

    it('js evaluates an expression and logs the result', async () => {
        submit('js 1 + 2');
        await new Promise((r) => setTimeout(r, 0));
        const last = api.entries[api.entries.length - 1];
        expect(last.level).toBe('info');
        expect(last.text).toBe('3');
    });

    it('js logs evaluation errors as errors', async () => {
        submit('js nonexistentReference');
        await new Promise((r) => setTimeout(r, 0));
        const last = api.entries[api.entries.length - 1];
        expect(last.level).toBe('error');
    });

    it('ArrowUp recalls the previous command', () => {
        const input = inputLine();
        submit('ver');
        input.dispatchEvent(new KeyboardEvent('keyup', { key: 'ArrowUp', bubbles: true }));
        expect(input.value).toBe('ver');
    });

    it('typing in the input does not leak keydown to page bubble listeners', () => {
        // stopPropagation cannot stop document-CAPTURE listeners (they run on
        // the way down); the contract is that bubble-phase listeners never see
        // the console's keystrokes.
        let leaked = false;
        document.addEventListener('keydown', () => { leaked = true; });
        inputLine().dispatchEvent(new KeyboardEvent('keydown', { key: 'x', bubbles: true }));
        expect(leaked).toBe(false);
    });
});
