// @vitest-environment jsdom
import { describe, it, expect, beforeAll, vi } from 'vitest';
import { readSource } from './helpers/source.js';

const utilsSource = readSource('js/utils.js');
const sessionsSource = readSource('js/sessions.js');
const softKeyboardSource = readSource('js/soft_keyboard.js');
const keyboardSource = readSource('js/keyboard.js');

let app;

beforeAll(() => {
    const src = `
        class Harness {
            ${utilsSource}
        }
        return new Harness();
    `;
    app = new Function(src)();
});

function runParsedOnclick() {
    const handler = document.getElementById('b').getAttribute('onclick');
    new Function(handler)();
}

describe('jsArg', () => {
    it('survives inline handler parsing without executing payload syntax', () => {
        const payload = String.raw`x\');window.__pwned=1;//`;
        window.__got = null;
        window.__pwned = 0;
        document.body.innerHTML = `<button id="b" onclick="window.__got=${app.jsArg(payload)}">run</button>`;

        runParsedOnclick();

        expect(window.__got).toBe(payload);
        expect(window.__pwned).toBe(0);
    });

    it('does not emit raw quotes that break double-quoted HTML attributes', () => {
        const encoded = app.jsArg(`a"b'c`);
        expect(encoded).toContain('&quot;');
        expect(encoded).not.toContain('"');
        expect(encoded).not.toContain("'");
    });

    it('keeps old alert-style payloads inert when parsed as an event handler', () => {
        const alertSpy = vi.spyOn(window, 'alert').mockImplementation(() => {});
        const payload = `x');alert('owned');//`;
        window.__got = null;
        document.body.innerHTML = `<button id="b" onclick="window.__got=${app.jsArg(payload)}">run</button>`;

        runParsedOnclick();

        expect(window.__got).toBe(payload);
        expect(alertSpy).not.toHaveBeenCalled();
        alertSpy.mockRestore();
    });

    it('keeps session ids and snippet ids inert through data-arg attributes', () => {
        // Inline handlers are gone; hostile ids now travel as escAttr-escaped
        // data-arg-id attributes and are re-coerced at dispatch (R13b).
        expect(sessionsSource).toContain('data-act="session-item" data-arg-id="${id}"');
        expect(sessionsSource).not.toContain('data-arg-id="${s.id}"');
        expect(sessionsSource).not.toContain('onclick=');

        expect(softKeyboardSource).toContain('data-arg-id="${idAttr}"');
        expect(softKeyboardSource).toContain('const idAttr = this._escHtml(String(Number(s.id)));');
        expect(softKeyboardSource).not.toContain('onclick=');
        expect(keyboardSource).toContain('this.sendSnippet(Number(el.getAttribute(\'data-arg-id\')))');
        expect(keyboardSource).toContain('this.deleteSnippet(Number(el.getAttribute(\'data-arg-id\')))');
    });
});
