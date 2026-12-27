import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import { JSDOM } from 'jsdom';
import { marked } from 'marked';
import createPurify from 'dompurify';
import fs from 'node:fs';
import path from 'node:path';
import vm from 'node:vm';
import {
    renderLatexToMathML,
    renderLatexToMathNode,
    findNextInlineMath,
    matchDisplayMathBlock,
    renderMarkdownWithMath,
} from '../math_render.js';
import { renderSafeMarkdown } from '../acp_view.js';
import { renderMarkdownToHtml } from '../agent/markdown.js';

function loadFilesMethod(name) {
    const src = fs.readFileSync(path.resolve(import.meta.dirname, '..', 'files.js'), 'utf8');
    const cls = vm.runInThisContext(`(class FilesHarness {\n${src}\n})`);
    return cls.prototype[name];
}

describe('math_render — LaTeX to native MathML', () => {
    it('renders arithmetic formulas from real ACP output (screenshot cases)', () => {
        const html1 = renderLatexToMathML('10\\times10');
        expect(html1).toContain('<math>');
        expect(html1).toContain('<mn>10</mn>');
        expect(html1).toContain('<mo>×</mo>');

        const html2 = renderLatexToMathML('20\\times40=800');
        expect(html2).toContain('<mn>20</mn><mo>×</mo><mn>40</mn><mo>=</mo><mn>800</mn>');

        const html3 = renderLatexToMathML('2080');
        expect(html3).toContain('<mn>2080</mn>');
    });

    it('renders fractions, roots, scripts, limits, Greek letters, matrices, and text', () => {
        const quad = renderLatexToMathML('x = \\frac{-b \\pm \\sqrt{b^2 - 4ac}}{2a}', { displayMode: true });
        expect(quad).toContain('<math display="block">');
        expect(quad).toContain('<mfrac>');
        expect(quad).toContain('<msqrt>');
        expect(quad).toContain('<msup><mi>b</mi><mn>2</mn></msup>');
        expect(quad).toContain('<mo>±</mo>');

        const cubeRoot = renderLatexToMathML('\\sqrt[3]{8} = 2');
        expect(cubeRoot).toContain('<mroot><mn>8</mn><mn>3</mn></mroot>');

        const sum = renderLatexToMathML('\\sum_{i=1}^{n} \\alpha_i \\in \\mathbb{R}', { displayMode: true });
        expect(sum).toContain('<munderover>');
        expect(sum).toContain('<mo>∑</mo>');
        expect(sum).toContain('<mi>α</mi>');
        expect(sum).toContain('<mo>∈</mo>');
        expect(sum).toContain('ℝ');

        const mat = renderLatexToMathML('\\begin{pmatrix} 1 & 2 \\\\ 3 & 4 \\end{pmatrix}', { displayMode: true });
        expect(mat).toContain('<mtable>');
        expect(mat).toContain('<mtr><mtd><mn>1</mn></mtd><mtd><mn>2</mn></mtd></mtr>');
        expect(mat).toContain('<mo stretchy="true">(</mo>');
        expect(mat).toContain('<mo stretchy="true">)</mo>');

        const cases = renderLatexToMathML('f(x) = \\begin{cases} 1 & \\text{if } x > 0 \\\\ 0 & \\text{else} \\end{cases}', { displayMode: true });
        expect(cases).toContain('<mtable>');
        expect(cases).toContain('<mtext>');
    });

    it('avoids false positives on currency prose and escaped dollars while keeping valid inline math', () => {
        expect(findNextInlineMath('It costs $10 to $20 per month.')).toBeNull();
        expect(findNextInlineMath('Range is $5-$10 or $10/$20.')).toBeNull();
        expect(findNextInlineMath('Escaped \\$100 and \\$200.')).toBeNull();
        expect(findNextInlineMath('Identifier foo$bar$baz')).toBeNull();

        expect(findNextInlineMath('实际是 $2080$，由 $104\\times20$ 得到')).toEqual({
            start: 4,
            end: 10,
            tex: '2080',
            displayMode: false,
        });
        expect(findNextInlineMath('结果范围在 $20\\times40=800$ 到 $29\\times49=1421$ 之间')).toEqual({
            start: 6,
            end: 22,
            tex: '20\\times40=800',
            displayMode: false,
        });
        expect(findNextInlineMath('Inline \\(a^2 + b^2\\) works')).toEqual({
            start: 7,
            end: 20,
            tex: 'a^2 + b^2',
            displayMode: false,
        });
    });

    it('matches single-line and multi-line display math blocks', () => {
        expect(matchDisplayMathBlock(['$$E = mc^2$$'], 0)).toEqual({ tex: 'E = mc^2', nextIndex: 1 });
        expect(matchDisplayMathBlock(['$$', 'a + b', '= c', '$$'], 0)).toEqual({ tex: 'a + b\n= c', nextIndex: 4 });
        expect(matchDisplayMathBlock(['\\[x^2 + 1\\]'], 0)).toEqual({ tex: 'x^2 + 1', nextIndex: 1 });
        expect(matchDisplayMathBlock(['\\[', '\\frac{1}{2}', '\\]'], 0)).toEqual({ tex: '\\frac{1}{2}', nextIndex: 3 });
    });

    it('escapes untrusted HTML inside LaTeX so XSS cannot inject markup', () => {
        const html = renderLatexToMathML('\\text{<img src=x onerror=alert(1)>} + <script>alert(1)</script>');
        expect(html).not.toContain('<img');
        expect(html).not.toContain('<script');
        expect(html).toContain('&lt;img');
    });
});

describe('Markdown math rendering across all 3 engines (ACP, Osan, File Tab)', () => {
    let dom;

    beforeEach(() => {
        dom = new JSDOM('<!doctype html><html><body><div id="host"></div></body></html>');
        globalThis.document = dom.window.document;
        globalThis.window = dom.window;
    });

    afterEach(() => {
        delete globalThis.__omtMathRender;
        delete globalThis.marked;
        delete globalThis.DOMPurify;
    });

    const sampleMd = [
        '4. **D** — 正确（结果范围在 $20\\times40=800$ 到 $29\\times49=1421$ 之间）',
        '5. **A** — 正确（实际是 $2080$，由 $104\\times20$ 得到，代码 `$10\\times10$` 不应渲染）',
        '',
        '$$',
        'x = \\frac{-b \\pm \\sqrt{b^2 - 4ac}}{2a}',
        '$$',
        '',
        '价格在 $10 到 $20 之间，且 \\(E = mc^2\\) 成立。',
        '',
        '```math',
        '\\sum_{i=1}^n i = \\frac{n(n+1)}{2}',
        '```',
    ].join('\n');

    it('1) ACP renderSafeMarkdown builds native MathML DOM nodes without mangling code or currency', () => {
        const frag = renderSafeMarkdown(sampleMd, { doc: dom.window.document });
        const host = dom.window.document.getElementById('host');
        host.appendChild(frag);

        const maths = host.querySelectorAll('math');
        expect(maths.length).toBe(7); // 4 inline in items 4-5 + 1 display $$ + 1 inline \(...\) + 1 ```math
        expect(host.querySelectorAll('math[display="block"]').length).toBe(2);
        expect(host.querySelector('math mfrac')).toBeTruthy();
        expect(host.querySelector('math msqrt')).toBeTruthy();
        // Code span stays literal code
        expect(host.querySelector('code').textContent).toBe('$10\\times10$');
        // Currency prose stays plain text (not converted to <math>)
        expect(host.textContent).toContain('价格在 $10 到 $20 之间');
        // Rendered × symbol present instead of raw \times
        expect(host.textContent).toContain('20×40=800');
        expect(host.textContent).toContain('29×49=1421');
        expect(Array.from(maths).map((m) => m.textContent).join(' ')).not.toContain('\\times');
    });

    it('2) Osan renderMarkdownToHtml renders inline and display math safely', () => {
        const html = renderMarkdownToHtml(sampleMd);
        const host = dom.window.document.getElementById('host');
        host.innerHTML = html;

        const maths = host.querySelectorAll('math');
        expect(maths.length).toBe(7);
        expect(host.querySelectorAll('math[display="block"]').length).toBe(2);
        expect(host.querySelector('code').textContent).toBe('$10\\times10$');
        expect(host.textContent).toContain('价格在 $10 到 $20 之间');
        expect(host.textContent).toContain('20×40=800');
        expect(Array.from(maths).map((m) => m.textContent).join(' ')).not.toContain('\\times');

        // XSS inside LaTeX is escaped in Osan too
        const xssHtml = renderMarkdownToHtml('$\\text{<script>alert(1)</script>}$');
        expect(xssHtml).not.toContain('<script>');
    });

    it('3) File Tab _renderFileMarkdown renders MathML through marked + strict DOMPurify', () => {
        const DOMPurify = createPurify(dom.window);
        globalThis.marked = marked;
        globalThis.DOMPurify = DOMPurify;
        globalThis.__omtMathRender = {
            renderLatexToMathML,
            renderLatexToMathNode,
            findNextInlineMath,
            matchDisplayMathBlock,
            renderMarkdownWithMath,
        };

        const renderFileMarkdown = loadFilesMethod('_renderFileMarkdown');
        const viewEl = dom.window.document.getElementById('host');
        renderFileMarkdown.call({ escHtml: (s) => s }, viewEl, sampleMd);

        const maths = viewEl.querySelectorAll('math');
        expect(maths.length).toBe(7);
        expect(viewEl.querySelectorAll('math[display="block"]').length).toBe(2);
        expect(viewEl.querySelector('math mfrac')).toBeTruthy();
        expect(viewEl.querySelector('math msqrt')).toBeTruthy();
        expect(viewEl.querySelector('code').textContent).toBe('$10\\times10$');
        expect(viewEl.textContent).toContain('价格在 $10 到 $20 之间');
        expect(viewEl.textContent).toContain('20×40=800');
        expect(Array.from(maths).map((m) => m.textContent).join(' ')).not.toContain('\\times');

        // Strict DOMPurify contract still blocks HTML injection alongside math
        renderFileMarkdown.call(
            { escHtml: (s) => s },
            viewEl,
            '$a+b$ <script>alert(1)</script><form><input></form><style>body{display:none}</style>',
        );
        expect(viewEl.querySelector('math')).toBeTruthy();
        expect(viewEl.querySelector('script, form, input, style')).toBeNull();
    });
});
