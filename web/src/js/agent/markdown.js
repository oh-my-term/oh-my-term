// omt agent — markdown renderer for assistant output (P5, R3c).
//
// Zero dependencies (omta red line: no frameworks, no CDN). Security model
// is stricter than sanitize-after-render: every piece of TEXT is escaped
// BEFORE any tag is built, so no model output can ever reach the DOM as
// markup — the only tags in the output come from this file's own
// whitelist. URLs additionally pass a `new URL()` protocol check
// (`java\tscript:` and case variants normalize to javascript: and are
// rejected). Remote images render as a placeholder, not an <img>: rendering
// one would exfiltrate data to the host on sight (prompt-injection
// channel — same decision as AgentBase's md-img-blocked).
//
// Coverage is deliberately the LLM-common subset: fenced code, headings,
// lists (one level), blockquote, tables, hr, paragraphs, inline
// bold/italic/code/links. Anything else degrades to plain paragraphs.

import { renderLatexToMathML, findNextInlineMath, matchDisplayMathBlock } from '../math_render.js';

function escapeHtml(s) {
    return String(s)
        .replace(/&/g, '&amp;')
        .replace(/</g, '&lt;')
        .replace(/>/g, '&gt;')
        .replace(/"/g, '&quot;')
        .replace(/'/g, '&#39;');
}

function escapeAttr(s) {
    return escapeHtml(s);
}

// http(s) or relative only. A URL that HAS a scheme must be http/https;
// anything with embedded control characters is refused outright (browsers
// strip them from schemes, so `java\tscript:` must not slip through as a
// "relative" path). No `new URL` here: its parse-failure branch would have
// to guess relative-vs-garbage, and guessing is the vulnerability.
function safeUrl(url) {
    const raw = String(url).trim();
    const scheme = /^([a-zA-Z][a-zA-Z0-9+.-]*):/.exec(raw);
    if (scheme) {
        return (scheme[1].toLowerCase() === 'http' || scheme[1].toLowerCase() === 'https')
            ? raw : null;
    }
    if (/[\x00-\x20]/.test(raw)) return null;
    return raw; // relative path, #anchor, ?query, or //host
}

// Inline rendering for already-escaped text: code spans are extracted first
// (their content must not see the em/strong/link rewrites), then bold,
// italic, links and image placeholders. Stray NULs are stripped up front so
// model output can never forge the placeholder markers.
function renderInline(text) {
    const codes = [];
    const maths = [];
    const unescapeEntities = (s) => s
        .replace(/&amp;/g, '&').replace(/&lt;/g, '<').replace(/&gt;/g, '>')
        .replace(/&quot;/g, '"').replace(/&#39;/g, '\'');
    let s = text.replace(/\x00/g, '').replace(/`([^`\n]+)`/g, (m, code) => {
        codes.push('<code>' + code + '</code>');
        return '\x00C' + (codes.length - 1) + '\x00';
    });
    if (s.includes('$') || s.includes('\\(') || s.includes('\\[')) {
        let out = '';
        let cursor = 0;
        while (cursor < s.length) {
            const hit = findNextInlineMath(s, cursor);
            if (!hit) {
                out += s.slice(cursor);
                break;
            }
            out += s.slice(cursor, hit.start);
            const rawTex = unescapeEntities(hit.tex);
            maths.push(renderLatexToMathML(rawTex, { displayMode: !!hit.displayMode }));
            out += '\x00M' + (maths.length - 1) + '\x00';
            cursor = hit.end;
        }
        s = out;
    }
    // images BEFORE links: `![alt](url)` contains `[alt](url)` and would
    // otherwise be half-consumed by the link rewrite. Captured URLs arrive
    // HTML-escaped (the source text was) — unescape once before the scheme
    // check and re-escape for the attribute, so `?a=1&b=2` survives instead
    // of becoming `&amp;amp;` (double-escape bug caught in review).
    s = s.replace(/!\[([^\]\n]*)\]\(([^)\s]+)\)/g, (m, alt, url) => {
        const shown = unescapeEntities(url);
        return '<span class="md-img-blocked">[' + (alt || 'image') + ': ' + escapeHtml(shown) + ']</span>';
    });
    s = s.replace(/\[([^\]\n]*)\]\(([^)\s]+)(?:\s+&quot;[^)]*&quot;)?\)/g, (m, label, url) => {
        const href = safeUrl(unescapeEntities(url));
        if (href === null) return label || escapeHtml(url);
        return '<a href="' + escapeAttr(href) + '" target="_blank" rel="noopener noreferrer">' + (label || escapeHtml(href)) + '</a>';
    });
    s = s.replace(/\*\*([^*\n]+)\*\*/g, '<strong>$1</strong>');
    s = s.replace(/(^|[^*])\*([^*\n]+)\*(?!\*)/g, '$1<em>$2</em>');
    s = s.replace(/\x00([CM])(\d+)\x00/g, (m, kind, i) => (kind === 'C' ? codes[Number(i)] : maths[Number(i)]) || '');
    return s;
}

function splitTableRow(line) {
    let s = String(line || '').trim();
    if (s.startsWith('|')) s = s.slice(1);
    if (s.endsWith('|') && !s.endsWith('\\|')) s = s.slice(0, -1);
    const cells = [];
    let cur = '';
    let inCode = false;
    let tickLen = 0;
    for (let k = 0; k < s.length; k += 1) {
        const ch = s[k];
        if (!inCode && ch === '\\' && k + 1 < s.length && s[k + 1] === '|') {
            cur += '|';
            k += 1;
            continue;
        }
        if (ch === '`') {
            let run = 1;
            while (k + run < s.length && s[k + run] === '`') run += 1;
            if (!inCode) {
                inCode = true;
                tickLen = run;
            } else if (run === tickLen) {
                inCode = false;
                tickLen = 0;
            }
            cur += s.slice(k, k + run);
            k += run - 1;
            continue;
        }
        if (!inCode && ch === '|') {
            cells.push(cur.trim());
            cur = '';
            continue;
        }
        cur += ch;
    }
    cells.push(cur.trim());
    return cells;
}

function parseTableAlignments(sepLine) {
    const trimmed = String(sepLine || '').trim();
    if (!trimmed || !trimmed.includes('-')) return null;
    const cells = splitTableRow(trimmed);
    if (cells.length === 0) return null;
    if (cells.length === 1 && !(trimmed.startsWith('|') && trimmed.endsWith('|'))) return null;
    const aligns = [];
    for (const c of cells) {
        if (!/^:?-{1,}:?$/.test(c)) return null;
        if (c.startsWith(':') && c.endsWith(':')) aligns.push('center');
        else if (c.endsWith(':')) aligns.push('right');
        else if (c.startsWith(':')) aligns.push('left');
        else aligns.push('');
    }
    return aligns;
}

function isTableStartAt(lines, idx) {
    if (idx + 1 >= lines.length) return false;
    const headerLine = lines[idx];
    if (!headerLine || !headerLine.includes('|')) return false;
    const aligns = parseTableAlignments(lines[idx + 1]);
    if (!aligns) return false;
    return splitTableRow(headerLine).length === aligns.length;
}

export function renderMarkdownToHtml(md) {
    const src = String(md || '').replace(/\r\n/g, '\n');
    const lines = src.split('\n');
    const out = [];
    let i = 0;

    const measureIndent = (line) => {
        let cols = 0;
        for (let k = 0; k < line.length; k += 1) {
            if (line[k] === ' ') cols += 1;
            else if (line[k] === '\t') cols += 4 - (cols % 4);
            else break;
        }
        return cols;
    };

    const isHr = (line) => /^\s*([-*_])(?:\s*\1){2,}\s*$/.test(line);

    const parseListLine = (line) => {
        if (isHr(line)) return null;
        const ul = /^([ \t]*)([-*+])\s+(.*)$/.exec(line);
        if (ul) return { indent: measureIndent(ul[1]), ordered: false, start: 1, text: ul[3].trim() };
        const ol = /^([ \t]*)(\d{1,9})\.\s+(.*)$/.exec(line);
        if (ol) return { indent: measureIndent(ol[1]), ordered: true, start: Number(ol[2]), text: ol[3].trim() };
        return null;
    };

    const parseListHtml = (baseIndent, ordered, firstStart, depth = 0) => {
        const items = [];
        while (i < lines.length) {
            let look = i;
            while (look < lines.length && /^\s*$/.test(lines[look])) look += 1;
            if (look >= lines.length) break;
            const next = parseListLine(lines[look]);
            if (!next || next.indent !== baseIndent || next.ordered !== ordered) break;
            i = look + 1;
            let itemHtml = renderInline(escapeHtml(next.text));
            while (i < lines.length) {
                let cLook = i;
                while (cLook < lines.length && /^\s*$/.test(lines[cLook])) cLook += 1;
                if (cLook >= lines.length) break;
                const childLine = lines[cLook];
                const child = parseListLine(childLine);
                if (child) {
                    if (child.indent > baseIndent) {
                        i = cLook;
                        if (depth < 8) {
                            itemHtml += parseListHtml(child.indent, child.ordered, child.start, depth + 1);
                        } else {
                            itemHtml += '<br>' + renderInline(escapeHtml(child.text));
                            i += 1;
                        }
                        continue;
                    }
                    break;
                }
                const childIndent = measureIndent(childLine);
                if (childIndent >= baseIndent + 2 && /^```([^\s`]*)\s*$/.test(childLine.trimStart())) {
                    i = cLook + 1;
                    const body = [];
                    while (i < lines.length && !/^```\s*$/.test(lines[i].trimStart())) {
                        body.push(lines[i]);
                        i += 1;
                    }
                    if (i < lines.length) i += 1;
                    itemHtml += '<pre><code>' + escapeHtml(body.join('\n')) + '</code></pre>';
                    continue;
                }
                if (cLook === i
                    && !/^```/.test(childLine.trimStart())
                    && !/^(#{1,6})\s+/.test(childLine.trimStart())
                    && !/^\s*>/.test(childLine)
                    && !isHr(childLine)) {
                    itemHtml += '<br>' + renderInline(escapeHtml(childLine.trim()));
                    i = cLook + 1;
                    continue;
                }
                break;
            }
            items.push('<li>' + itemHtml + '</li>');
        }
        if (ordered) {
            const open = firstStart !== 1 ? '<ol start="' + firstStart + '">' : '<ol>';
            return open + items.join('') + '</ol>';
        }
        return '<ul>' + items.join('') + '</ul>';
    };

    const flushPara = (buffer) => {
        if (!buffer.length) return;
        // soft line breaks inside a paragraph render as <br> (LLM output
        // uses single newlines as visual line breaks)
        out.push('<p>' + buffer.map(renderInline).join('<br>') + '</p>');
    };

    while (i < lines.length) {
        const line = lines[i];

        // fenced code block (unclosed fence degrades to end-of-input). Info
        // strings may hold any non-space run — `c++`, `objective-c`,
        // `shell-session` are all legal and must not break the fence.
        const fence = /^```([^\s`]*)\s*$/.exec(line);
        if (fence) {
            const body = [];
            i += 1;
            while (i < lines.length && !/^```\s*$/.test(lines[i])) {
                body.push(lines[i]);
                i += 1;
            }
            i += 1; // skip the closing fence if present
            if (String(fence[1] || '').toLowerCase() === 'math') {
                const tex = body.join('\n').trim();
                if (tex) out.push('<div class="omt-math-block">' + renderLatexToMathML(tex, { displayMode: true }) + '</div>');
            } else {
                out.push('<pre><code>' + escapeHtml(body.join('\n')) + '</code></pre>');
            }
            continue;
        }

        const displayMath = matchDisplayMathBlock(lines, i);
        if (displayMath) {
            out.push('<div class="omt-math-block">' + renderLatexToMathML(displayMath.tex, { displayMode: true }) + '</div>');
            i = displayMath.nextIndex;
            continue;
        }

        if (/^\s*$/.test(line)) { i += 1; continue; }

        if (/^(-{3,}|\*{3,})\s*$/.test(line)) {
            out.push('<hr>');
            i += 1;
            continue;
        }

        const heading = /^(#{1,6})\s+(.*)$/.exec(line);
        if (heading) {
            const level = heading[1].length;
            out.push('<h' + level + '>' + renderInline(escapeHtml(heading[2].trim())) + '</h' + level + '>');
            i += 1;
            continue;
        }

        // blockquote: consecutive '>' lines, collapsed
        if (/^\s*>/.test(line)) {
            const body = [];
            while (i < lines.length && /^\s*>/.test(lines[i])) {
                body.push(lines[i].replace(/^\s*>\s?/, ''));
                i += 1;
            }
            out.push('<blockquote>' + body.map((l) => renderInline(escapeHtml(l))).join('<br>') + '</blockquote>');
            continue;
        }

        // table: header row + |---|---| separator
        if (isTableStartAt(lines, i)) {
            const head = splitTableRow(line);
            const aligns = parseTableAlignments(lines[i + 1]) || [];
            i += 2;
            const rows = [];
            while (
                i < lines.length
                && lines[i].trim()
                && lines[i].includes('|')
                && !/^```/.test(lines[i])
                && !/^(#{1,6})\s+/.test(lines[i])
                && !/^\s*>/.test(lines[i])
                && !isHr(lines[i])
                && !parseListLine(lines[i])
            ) {
                rows.push(splitTableRow(lines[i]));
                i += 1;
            }
            let html = '<table><thead><tr>';
            for (let c = 0; c < head.length; c += 1) {
                const alignAttr = aligns[c] ? ' style="text-align:' + aligns[c] + '"' : '';
                html += '<th' + alignAttr + '>' + renderInline(escapeHtml(head[c])) + '</th>';
            }
            html += '</tr></thead><tbody>';
            for (const row of rows) {
                html += '<tr>';
                for (let c = 0; c < head.length; c += 1) {
                    const alignAttr = aligns[c] ? ' style="text-align:' + aligns[c] + '"' : '';
                    html += '<td' + alignAttr + '>' + renderInline(escapeHtml(row[c] || '')) + '</td>';
                }
                html += '</tr>';
            }
            html += '</tbody></table>';
            out.push(html);
            continue;
        }

        // nested lists (arbitrary depth): consecutive -/*/+ or N. items
        const listItem = parseListLine(line);
        if (listItem) {
            out.push(parseListHtml(listItem.indent, listItem.ordered, listItem.start, 0));
            continue;
        }

        // paragraph: accumulate until a blank line or another block opener
        const buffer = [escapeHtml(line)];
        i += 1;
        while (i < lines.length) {
            const next = lines[i];
            if (/^\s*$/.test(next)
                || /^```/.test(next)
                || matchDisplayMathBlock(lines, i)
                || /^(#{1,6})\s+/.test(next)
                || /^\s*>/.test(next)
                || /^\s*[-*]\s+/.test(next)
                || /^\s*\d+\.\s+/.test(next)
                || /^(-{3,}|\*{3,})\s*$/.test(next)
                || isTableStartAt(lines, i)) break;
            buffer.push(escapeHtml(next));
            i += 1;
        }
        flushPara(buffer);
    }
    return out.join('\n');
}
