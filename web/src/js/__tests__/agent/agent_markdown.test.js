import { describe, it, expect } from 'vitest';
import { renderMarkdownToHtml } from '../../agent/markdown.js';

describe('renderMarkdownToHtml — escaping (security model)', () => {
    it('never lets model output become markup', () => {
        const html = renderMarkdownToHtml('<script>alert(1)</script>');
        expect(html).not.toContain('<script>');
        expect(html).toContain('&lt;script&gt;');
    });

    it('escapes attribute-breakout attempts in link URLs', () => {
        const html = renderMarkdownToHtml('[x](https://a/" onmouseover="alert(1))');
        expect(html).not.toContain('onmouseover="alert');
        expect(html).not.toContain('<a href="https://a/"');
    });

    it('rejects javascript:/data:/vbscript: schemes and case variants', () => {
        for (const url of ['javascript:alert(1)', 'JaVaScRiPt:alert(1)', 'data:text/html,<b>x', 'vbscript:msgbox']) {
            const html = renderMarkdownToHtml('[click](' + url + ')');
            expect(html).not.toMatch(/href=".*script|href="data:/i);
            expect(html).not.toContain('href="javascript');
        }
    });

    it('an embedded raw tab breaks the link syntax entirely (no href emitted)', () => {
        // the URL capture excludes whitespace, so java\tscript: never forms
        // a link — the raw text stays escaped
        const html = renderMarkdownToHtml('[click](java\tscript:alert(1))');
        expect(html).not.toContain('href=');
        expect(html).toContain('click');
    });

    it('keeps http(s) and relative links, forcing a safe target', () => {
        const html = renderMarkdownToHtml('[a](https://x.example/p) and [b](/rel/path)');
        expect(html).toContain('href="https://x.example/p"');
        expect(html).toContain('target="_blank" rel="noopener noreferrer"');
        expect(html).toContain('href="/rel/path"');
    });

    it('does not double-escape ampersands in link URLs', () => {
        // the source text is HTML-escaped before inline rendering; the URL
        // must be unescaped once and re-escaped once — not stacked
        const html = renderMarkdownToHtml('[x](https://ex.example/p?a=1&b=2)');
        expect(html).toContain('href="https://ex.example/p?a=1&amp;b=2"');
        expect(html).not.toContain('amp;amp;');
    });

    it('never emits an img tag — images become placeholders', () => {
        const html = renderMarkdownToHtml('![logo](https://evil.example/i.png)');
        expect(html).not.toContain('<img');
        expect(html).toContain('md-img-blocked');
        expect(html).toContain('https://evil.example/i.png');
    });
});

describe('renderMarkdownToHtml — blocks', () => {
    it('renders fenced code blocks with escaped content', () => {
        const html = renderMarkdownToHtml('before\n```js\nconst a = "<b>";\n```\nafter');
        expect(html).toContain('<pre><code>');
        expect(html).toContain('const a = &quot;&lt;b&gt;&quot;');
        expect(html).toContain('<p>before</p>');
        expect(html).toContain('<p>after</p>');
    });

    it('degrades an unclosed fence to end of input', () => {
        const html = renderMarkdownToHtml('```\nnever closed');
        expect(html).toContain('never closed');
        expect(html).toContain('<pre><code>');
    });

    it('accepts non-word fence info strings (c++, objective-c)', () => {
        const html = renderMarkdownToHtml('```c++\nint x;\n```');
        expect(html).toContain('<pre><code>int x;</code></pre>');
        expect(html).not.toContain('<p>');
    });

    it('renders headings, lists, blockquote, hr', () => {
        const html = renderMarkdownToHtml('# Title\n\n- one\n- two\n\n> quoted\n\n---');
        expect(html).toContain('<h1>');
        expect(html).toContain('<ul><li>one</li><li>two</li></ul>');
        expect(html).toContain('<blockquote>');
        expect(html).toContain('<hr>');
    });

    it('renders ordered lists', () => {
        const html = renderMarkdownToHtml('1. first\n2. second');
        expect(html).toContain('<ol><li>first</li><li>second</li></ol>');
    });

    it('preserves ordered list numbering across nested sublists and supports 4-level indentation', () => {
        const md = [
            '1. First',
            '   - Level 2A',
            '     - Level 3A',
            '       - Level 4A',
            '   - Level 2B',
            '',
            '2. Second',
            '   1. Sub 1',
            '   2. Sub 2',
        ].join('\n');
        const html = renderMarkdownToHtml(md);
        expect(html.match(/<ol>/g)).toHaveLength(2); // outer <ol> + nested <ol>, NOT split per item
        expect(html).toContain('<li>First<ul><li>Level 2A<ul><li>Level 3A<ul><li>Level 4A</li></ul></li></ul></li><li>Level 2B</li></ul></li><li>Second<ol><li>Sub 1</li><li>Sub 2</li></ol></li>');
    });

    it('renders tables with a separator row', () => {
        const html = renderMarkdownToHtml('| a | b |\n|---|---|\n| 1 | 2 |');
        expect(html).toContain('<table>');
        expect(html).toContain('<th>a</th>');
        expect(html).toContain('<td>1</td>');
    });

    it('renders tables immediately after a paragraph line without a blank line and preserves inline-code pipes', () => {
        const html = renderMarkdownToHtml('**验证结果**\n| 方向 | 结果 |\n|---|:---:|\n| a -> b | `x | y` |\n\n后续说明');
        expect(html).toContain('<p><strong>验证结果</strong></p>');
        expect(html).toContain('<table><thead><tr><th>方向</th><th style="text-align:center">结果</th></tr></thead>');
        expect(html).toContain('<td style="text-align:center"><code>x | y</code></td>');
        expect(html).toContain('<p>后续说明</p>');
    });

    it('treats pipe lines without a separator as a paragraph', () => {
        const html = renderMarkdownToHtml('| a | b |');
        expect(html).toContain('<p>');
        expect(html).not.toContain('<table>');
    });

    it('renders inline bold/italic/code inside paragraphs', () => {
        const html = renderMarkdownToHtml('**bold** and *it* and `x < y`');
        expect(html).toContain('<strong>bold</strong>');
        expect(html).toContain('<em>it</em>');
        expect(html).toContain('<code>x &lt; y</code>');
    });

    it('soft line breaks become <br> (LLM single-newline habit)', () => {
        const html = renderMarkdownToHtml('line one\nline two');
        expect(html).toContain('line one<br>line two');
    });
});
