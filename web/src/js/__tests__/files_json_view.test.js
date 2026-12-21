// @vitest-environment jsdom
// Behavioral tests for the Files JSON view renderer (_highlightJson in
// files.js). Regression: keys and string values were highlighted in two
// serial replace passes, so the string pass re-matched the injected
// class="json-key" attribute and the literal text "json-key" leaked into
// the rendered view for every object key.
import { describe, it, expect } from 'vitest';
import { readSource } from './helpers/source.js';

const filesSrc = readSource('js/files.js');

// Match the DEFINITION (signature followed by " {"), not call sites. The
// body brace is located AFTER the parameter list's closing paren so default
// parameters containing object literals (opts = {}) do not confuse the scan.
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

const highlightJson = new Function(
    'json',
    extractMethod(filesSrc, '_highlightJson(json) {'),
);

function render(obj) {
    return highlightJson(JSON.stringify(obj, null, 2));
}

function renderToDom(obj) {
    const el = document.createElement('div');
    el.innerHTML = render(obj);
    return el;
}

describe('files JSON view highlighting', () => {
    it('keeps visible text identical to the formatted JSON (no markup leak)', () => {
        const obj = {
            name: 'omt',
            'a$&b': 'x',
            'q"uo"te': 'back\\slash',
            port: 8080,
            ok: true,
            none: null,
            tags: ['a', 'b'],
            nested: { deep: 'v' },
        };
        const el = renderToDom(obj);
        expect(el.textContent).toBe(JSON.stringify(obj, null, 2));
    });

    it('wraps keys in .json-key and string values in .json-str', () => {
        const html = render({ name: 'omt' });
        expect(html).toContain('<span class="json-key">"name"</span>:');
        expect(html).toContain('<span class="json-str">"omt"</span>');
    });

    it('highlights numbers, booleans and null', () => {
        const html = render({ n: 8080, ok: true, none: null });
        expect(html).toContain('<span class="json-num">8080</span>');
        expect(html).toContain('<span class="json-bool">true</span>');
        expect(html).toContain('<span class="json-null">null</span>');
    });

    it('escapes html-special characters in keys and values', () => {
        const obj = { '<script>x</script>': '<img src=x onerror=alert(1)>' };
        const el = renderToDom(obj);
        expect(el.querySelectorAll('script, img').length).toBe(0);
        expect(el.textContent).toBe(JSON.stringify(obj, null, 2));
    });
});
