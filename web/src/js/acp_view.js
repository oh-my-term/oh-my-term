import { AcpHistoryCache, AcpDraftAttachmentStore, getAcpDraftStore, removeAcpDraftAttachments, ACP_HISTORY_PAGE_SIZE, acpHistoryMissing } from './acp_history_cache.js';
export { AcpHistoryCache, AcpDraftAttachmentStore, getAcpDraftStore, removeAcpDraftAttachments, ACP_HISTORY_PAGE_SIZE, acpHistorySummary } from './acp_history_cache.js';
import { AcpHistoryReader, isContiguousPage } from './acp_history.js';
import { AcpTranscript } from './acp_transcript.js';
import { makeAgentLogoSvg, resolveBuiltinAcpAgent } from './acp_agents.js';
import { renderLatexToMathNode, findNextInlineMath, matchDisplayMathBlock } from './math_render.js';

const ACP_OLDER_VISIBLE_TARGET = 6;
const ACP_OLDER_MAX_PAGES = 12;

// ACP (Agent Client Protocol) interactive session view for omta.
// Exported for Vitest; Makefile wraps it into window.__omtAcpView on assemble.

export function extractGoalMarkers(rawText) {
    const src = String(rawText || '');
    if (!src.includes('GOAL_COMPLETE') && !src.includes('GOAL_CANCELLED')) {
        return { text: src, markers: [], lastMarker: null };
    }
    const markers = [];
    const seen = new Set();
    let lastMarker = null;
    const outLines = [];
    let fence = null;
    for (const line of src.split('\n')) {
        const trimmed = line.trimStart();
        const fenceMatch = trimmed.match(/^(`{3,}|~{3,})/);
        if (fenceMatch) {
            const token = fenceMatch[1];
            if (!fence) fence = { ch: token[0], len: token.length };
            else if (fence.ch === token[0] && token.length >= fence.len && trimmed.slice(token.length).trim() === '') fence = null;
            outLines.push(line);
            continue;
        }
        if (fence) {
            outLines.push(line);
            continue;
        }
        let inInlineCode = false;
        let inlineTicks = 0;
        let out = '';
        let i = 0;
        let strippedAny = false;
        while (i < line.length) {
            if (line[i] === '`') {
                let j = i;
                while (j < line.length && line[j] === '`') j++;
                const count = j - i;
                if (!inInlineCode) {
                    inInlineCode = true;
                    inlineTicks = count;
                } else if (count === inlineTicks) {
                    inInlineCode = false;
                    inlineTicks = 0;
                }
                out += line.slice(i, j);
                i = j;
                continue;
            }
            if (!inInlineCode && line[i] === '<') {
                const sub = line.slice(i);
                const m = sub.match(/^<!--\s*(GOAL_COMPLETE|GOAL_CANCELLED)\s*-->/);
                if (m) {
                    const kind = m[1] === 'GOAL_COMPLETE' ? 'complete' : 'cancelled';
                    lastMarker = kind;
                    if (!seen.has(kind)) {
                        seen.add(kind);
                        markers.push(kind);
                    }
                    strippedAny = true;
                    i += m[0].length;
                    continue;
                }
            }
            out += line[i];
            i++;
        }
        if (strippedAny && out.trim() === '') continue;
        outLines.push(strippedAny ? out.replace(/[ \t]+$/, '') : out);
    }
    const text = outLines.join('\n').replace(/\n+$/, '');
    return { text, markers, lastMarker };
}

export function getAcpEnterMode() {
    try {
        return typeof localStorage !== 'undefined' && localStorage.getItem('omt_acp_enter_mode') === 'newline'
            ? 'newline'
            : 'send';
    } catch (_) {
        return 'send';
    }
}

export function setAcpEnterMode(mode) {
    const normalized = mode === 'newline' ? 'newline' : 'send';
    try {
        if (typeof localStorage !== 'undefined') {
            if (normalized === 'send') localStorage.removeItem('omt_acp_enter_mode');
            else localStorage.setItem('omt_acp_enter_mode', 'newline');
        }
    } catch (_) {}
    AcpSessionView.setEnterModeAll(normalized);
    return normalized;
}

export function isSafeExternalUrl(raw) {
    try {
        const u = new URL(String(raw || '').trim());
        return u.protocol === 'http:' || u.protocol === 'https:';
    } catch (_) {
        return false;
    }
}

export function parseSafeFileUrl(raw, allowPath = false) {
    const s = String(raw || '').trim();
    const isFile = /^file:\/\//i.test(s);
    const isSandbox = /^sandbox:/i.test(s);
    if (!isFile && !isSandbox && !allowPath) return null;
    try {
        let path = '';
        let hash = '';
        if (isFile) {
            const u = new URL(s);
            if (u.protocol !== 'file:') return null;
            if (u.hostname && u.hostname !== 'localhost') return null;
            path = decodeURIComponent(u.pathname || '');
            hash = String(u.hash || '');
        } else if (!isSandbox) {
            // Explicit Markdown destinations only. Never reinterpret a URL,
            // protocol-relative host or encoded scheme as a device file.
            const index = s.indexOf('#');
            hash = index < 0 ? '' : s.slice(index);
            path = decodeURIComponent(index < 0 ? s : s.slice(0, index));
            if (/^(?:[\\/]{2}|[a-z][a-z0-9+.-]*:)/i.test(path) || path.includes('?')) return null;
            if (!/^(?:\/|~\/|\.\.?\/)/.test(path)
                && !/^[^:/\\]+(?:\/[^:/\\]+)*\.[\p{L}_][\p{L}\p{N}_-]*(?::\d+(?::\d+)?(?:-\d+)?)?$/u.test(path)) return null;
        } else {
            // Codex / ChatGPT sandbox convention: sandbox:/mnt/data/foo.apk or sandbox:///path#L10-L20
            let rest = s.slice('sandbox:'.length);
            if (rest.startsWith('//')) {
                const afterSlashes = rest.slice(2);
                if (afterSlashes.startsWith('/')) {
                    rest = afterSlashes;
                } else if (/^localhost\//i.test(afterSlashes)) {
                    rest = afterSlashes.slice('localhost'.length);
                } else {
                    return null;
                }
            }
            if (!rest.startsWith('/')) return null;
            const hashIdx = rest.indexOf('#');
            const rawPath = hashIdx >= 0 ? rest.slice(0, hashIdx) : rest;
            hash = hashIdx >= 0 ? rest.slice(hashIdx) : '';
            path = decodeURIComponent(rawPath);
        }
        // Handle Windows /C:/...
        if (/^\/[A-Za-z]:\//.test(path)) path = path.slice(1);
        let line = null;
        let endLine = null;
        const hashMatch = hash.match(/^#L(\d+)(?:-L?(\d+))?/i);
        if (hashMatch) {
            line = Number(hashMatch[1]);
            endLine = hashMatch[2] ? Number(hashMatch[2]) : null;
        } else {
            const colonMatch = path.match(/:(\d+)(?::\d+)?(?:-(\d+))?$/);
            if (colonMatch) {
                line = Number(colonMatch[1]);
                endLine = colonMatch[2] ? Number(colonMatch[2]) : null;
                path = path.slice(0, colonMatch.index);
            }
        }
        if (!path || /[\u0000-\u001f\u007f]/.test(path)) return null;
        return { path, line, endLine, raw: s };
    } catch (_) {
        return null;
    }
}

const ACP_SEL_BOUNDARY_CHARS = '\\s"\'`<>(){}\\[\\]\\u2013-\\u2026\\u3000-\\u303F\\uFF01-\\uFF5E';
const ACP_SEL_BOUNDARY = new RegExp('[' + ACP_SEL_BOUNDARY_CHARS + ']');
const ACP_SEL_TOKEN_RE = new RegExp('[^' + ACP_SEL_BOUNDARY_CHARS + ']+', 'g');
const ACP_SEL_BLOCK_SELECTOR = 'code, pre, p, li, td, th, blockquote, h1, h2, h3, h4, h5, h6, .acp-assistant-body, .acp-user-body, .acp-user-bubble, .acp-tool-body';
const ACP_HTTP_URL_RE = /https?:\/\/[^\s<>"'[\]{}`\u2000-\u206F\u3000-\u303F\uFF00-\uFFEF]+/gi;
const ACP_WEB_TLD_RE = /\.(?:com|org|net|cn|io|dev|app|ai|edu|gov|co|me|cc|tv|gg|xyz|info|biz|uk|jp|de|fr|ru|hk|tw|sg)$/i;
const ACP_EMAIL_RE = /^[^/\\]+@[^/\\]+\.[^/\\]+$/;

function trimUrlTrailingPunct(url) {
    let out = String(url || '');
    while (out.length > 0) {
        const last = out[out.length - 1];
        if ('.,;:!?'.includes(last)) {
            out = out.slice(0, -1);
            continue;
        }
        if (last === ')') {
            const opens = (out.match(/\(/g) || []).length;
            const closes = (out.match(/\)/g) || []).length;
            if (closes > opens) {
                out = out.slice(0, -1);
                continue;
            }
        }
        if (last === ']') {
            const opens = (out.match(/\[/g) || []).length;
            const closes = (out.match(/\]/g) || []).length;
            if (closes > opens) {
                out = out.slice(0, -1);
                continue;
            }
        }
        break;
    }
    return out;
}

function parseAcpPathCandidate(rawToken) {
    let token = String(rawToken || '').trim().replace(/^["'`(<[]+|["'`>),.;\]]+$/g, '');
    if (!token) return null;
    // Strip leading CJK prose glued directly before an explicit path/mention prefix (e.g. "看看@~/.config/a.ini" or "查看~/a.ini").
    token = token.replace(/^[\u4E00-\u9FFF\u3400-\u4DBF]+(?=(?:@?(?:~\/|\.\.?\/)|@\/))/, '');
    if (/^(?:https?|mailto|javascript|data):/i.test(token)) return null;
    if (/^(?:file:\/\/|sandbox:)/i.test(token)) {
        const parsed = parseSafeFileUrl(token);
        return parsed ? { path: parsed.path, line: parsed.line, endLine: parsed.endLine, explicit: true, raw: token } : null;
    }
    if (ACP_EMAIL_RE.test(token)) return null;
    let hadAtMention = false;
    if (token.startsWith('@') && token.length >= 3) {
        const rest = token.slice(1);
        if (/^(?:~\/|\/|\.\.?\/|[A-Za-z]:[\\/])/.test(rest)
            || (/[\\/]/.test(rest) && /\p{L}/u.test(rest))
            || (!ACP_WEB_TLD_RE.test(rest) && /^[^/\\@]+\.[a-z][a-z0-9_-]{0,15}(?::\d+(?::\d+)?(?:-\d+)?|#L\d+(?:-L?\d+)?)?$/i.test(rest))) {
            token = rest;
            hadAtMention = true;
        }
    }
    let pathPart = token;
    let line = null;
    let endLine = null;
    const hashM = pathPart.match(/#L(\d+)(?:-L?(\d+))?$/i);
    if (hashM) {
        line = parseInt(hashM[1], 10);
        endLine = hashM[2] ? parseInt(hashM[2], 10) : null;
        pathPart = pathPart.slice(0, hashM.index);
    } else {
        const colonM = pathPart.match(/:(\d+)(?::\d+)?(?:-(\d+))?$/);
        if (colonM) {
            line = parseInt(colonM[1], 10);
            endLine = colonM[2] ? parseInt(colonM[2], 10) : null;
            pathPart = pathPart.slice(0, colonM.index);
        }
    }
    pathPart = pathPart.replace(/[,:;]+$/, '');
    if (!pathPart || /[\u0000-\u001f\u007f]/.test(pathPart)) return null;
    if (/^\/\//.test(pathPart)) return null;
    if (/^[a-z][a-z0-9+.-]*:/i.test(pathPart) && !/^[A-Za-z]:[\\/]/.test(pathPart)) return null;
    if (pathPart === '/' || pathPart === '~' || pathPart === '.' || pathPart === '..') return null;
    if (/^(?:and\/or|tcp\/ip|n\/a|w\/o|i\/o)$/i.test(pathPart)) return null;
    const anchored = /^(?:\/|~\/|\.\.?\/|[A-Za-z]:[\\/])/.test(pathPart);
    const hasSlash = /[\\/]/.test(pathPart);
    const hasExt = /\.[a-z][a-z0-9_-]{0,15}$/i.test(pathPart) && !ACP_WEB_TLD_RE.test(pathPart);
    if (!anchored && !(/\p{L}/u.test(pathPart) && (hasSlash || hasExt))) return null;
    return { path: pathPart, line, endLine, explicit: false, anchored, hasExt, hadAtMention, raw: rawToken };
}

export function extractAcpPathsFromText(text, excludedSpans = []) {
    const src = String(text || '');
    if (!src) return [];
    const out = [];
    const seen = new Set();
    const re = new RegExp(ACP_SEL_TOKEN_RE.source, 'g');
    let m;
    while ((m = re.exec(src)) !== null) {
        const tStart = m.index;
        const tEnd = tStart + m[0].length;
        if (excludedSpans.some(([s, e]) => tEnd > s && tStart < e)) continue;
        const cand = parseAcpPathCandidate(m[0]);
        if (!cand) continue;
        const key = `${cand.path}|${cand.line ?? ''}|${cand.endLine ?? ''}`;
        if (seen.has(key)) continue;
        seen.add(key);
        out.push(cand);
    }
    return out;
}

function collectOverlappingHttpUrls(lineText, rangeStart, rangeEnd) {
    const urls = [];
    const spans = [];
    const urlRe = new RegExp(ACP_HTTP_URL_RE.source, 'gi');
    let m;
    while ((m = urlRe.exec(lineText)) !== null) {
        const cleaned = trimUrlTrailingPunct(m[0]);
        if (!cleaned || !isSafeExternalUrl(cleaned)) continue;
        const uStart = m.index;
        const uEnd = uStart + cleaned.length;
        spans.push([uStart, uEnd]);
        if (uEnd > rangeStart && uStart < rangeEnd) {
            urls.push(cleaned);
        }
    }
    return { urls, spans };
}

export function extractAcpSelectionContext(sel, rootEl) {
    const empty = {
        text: '',
        expandedText: '',
        lineText: '',
        overlappingUrls: [],
        fileCandidates: [],
        linkHref: '',
        linkFilePath: '',
        linkFileLine: null,
        linkFileEndLine: null,
    };
    if (!sel || !rootEl) return empty;
    const text = String(sel.toString() || '').trim();
    if (!text) return empty;

    let linkHref = '';
    let linkFilePath = '';
    let linkFileLine = null;
    let linkFileEndLine = null;
    const nodeToElement = (node) => (node && node.nodeType === 1 ? node : node?.parentElement || null);
    const overlappingUrls = [];
    const fileCandidates = [];
    const seenFileKeys = new Set();
    const addFileCandidate = (cand) => {
        if (!cand?.path) return;
        const key = `${cand.path}|${cand.line ?? ''}|${cand.endLine ?? ''}`;
        if (seenFileKeys.has(key)) return;
        seenFileKeys.add(key);
        fileCandidates.push(cand);
    };
    const recordLinkEl = (el) => {
        if (!el || !rootEl.contains(el)) return;
        if (el.dataset?.filePath) {
            const line = el.dataset.fileLine ? Number(el.dataset.fileLine) : null;
            const endLine = el.dataset.fileEndLine ? Number(el.dataset.fileEndLine) : null;
            if (!linkFilePath) {
                linkFilePath = el.dataset.filePath;
                linkFileLine = line;
                linkFileEndLine = endLine;
            }
            addFileCandidate({ path: el.dataset.filePath, line, endLine, explicit: true });
        } else if (el.tagName === 'A') {
            const href = el.getAttribute('href') || '';
            if (isSafeExternalUrl(href)) {
                if (!linkHref) linkHref = href;
                overlappingUrls.push(href);
            }
        }
    };

    const anchorEl = nodeToElement(sel.anchorNode)?.closest?.('a, [data-file-path]');
    const focusEl = nodeToElement(sel.focusNode)?.closest?.('a, [data-file-path]');
    if (anchorEl && rootEl.contains(anchorEl) && (!focusEl || focusEl === anchorEl)) {
        recordLinkEl(anchorEl);
    } else if (focusEl && rootEl.contains(focusEl) && !anchorEl) {
        recordLinkEl(focusEl);
    } else {
        if (anchorEl) recordLinkEl(anchorEl);
        if (focusEl && focusEl !== anchorEl) recordLinkEl(focusEl);
    }

    let expandedText = '';
    let lineText = '';

    try {
        if (sel.rangeCount > 0) {
            const range = sel.getRangeAt(0);
            const commonEl = nodeToElement(range.commonAncestorContainer);
            if (commonEl && rootEl.contains(commonEl) && typeof range.intersectsNode === 'function') {
                const nested = commonEl.querySelectorAll?.('a, [data-file-path]') || [];
                const limit = Math.min(nested.length, 64);
                for (let idx = 0; idx < limit; idx++) {
                    const el = nested[idx];
                    try {
                        if (range.intersectsNode(el)) recordLinkEl(el);
                    } catch (_) {}
                }
            }
            const block = commonEl?.closest?.(ACP_SEL_BLOCK_SELECTOR);
            const container = (block && rootEl.contains(block)) ? block : commonEl;
            if (container && rootEl.contains(container)) {
                const blockText = container.textContent || '';
                const doc = container.ownerDocument || document;
                const preRange = doc.createRange();
                preRange.selectNodeContents(container);
                preRange.setEnd(range.startContainer, range.startOffset);
                const selStart = preRange.toString().length;
                const rawRangeStr = range.toString();
                const selEnd = selStart + rawRangeStr.length;

                let lineStart = selStart;
                while (lineStart > 0 && blockText[lineStart - 1] !== '\n') lineStart--;
                let lineEnd = selEnd;
                while (lineEnd < blockText.length && blockText[lineEnd] !== '\n') lineEnd++;
                lineText = blockText.slice(lineStart, lineEnd);
                const localStart = Math.max(0, selStart - lineStart);
                const localEnd = Math.min(lineText.length, selEnd - lineStart);

                let spanStart = localStart;
                while (spanStart > 0 && !ACP_SEL_BOUNDARY.test(lineText[spanStart - 1])) spanStart--;
                let spanEnd = localEnd;
                while (spanEnd < lineText.length && !ACP_SEL_BOUNDARY.test(lineText[spanEnd])) spanEnd++;

                if (!rawRangeStr.includes('\n') && !/\s/.test(text)) {
                    expandedText = lineText.slice(spanStart, spanEnd).trim();
                }

                const { urls, spans } = collectOverlappingHttpUrls(lineText, localStart, localEnd);
                for (const u of urls) overlappingUrls.push(u);

                const sliceText = lineText.slice(spanStart, spanEnd);
                const relSpans = spans
                    .filter(([s, e]) => e > spanStart && s < spanEnd)
                    .map(([s, e]) => [Math.max(0, s - spanStart), Math.min(sliceText.length, e - spanStart)]);
                for (const cand of extractAcpPathsFromText(sliceText, relSpans)) {
                    addFileCandidate(cand);
                }
            }
        }
    } catch (_) {
        // Fallback to raw selected text when DOM range cannot be measured
    }

    if (!fileCandidates.length || text.includes('\n')) {
        const { urls, spans } = collectOverlappingHttpUrls(text, 0, text.length);
        for (const u of urls) overlappingUrls.push(u);
        for (const cand of extractAcpPathsFromText(text, spans)) {
            addFileCandidate(cand);
        }
    }

    return {
        text,
        expandedText,
        lineText,
        overlappingUrls: Array.from(new Set(overlappingUrls)),
        fileCandidates,
        linkHref,
        linkFilePath,
        linkFileLine,
        linkFileEndLine,
    };
}

export function extractAcpPointContext(target, clientX, clientY, rootEl) {
    if (!rootEl) return null;
    const targetEl = target && target.nodeType === 1 ? target : target?.parentElement || null;
    if (!targetEl || !rootEl.contains(targetEl)) return null;
    const doc = rootEl.ownerDocument || document;
    const pointRect = { top: clientY, bottom: clientY, left: clientX, right: clientX };
    const rectOf = (el) => {
        try {
            const r = el?.getBoundingClientRect?.();
            if (r && (r.width > 0 || r.height > 0)) {
                return { top: r.top, bottom: r.bottom, left: r.left, right: r.right };
            }
        } catch (_) {}
        return pointRect;
    };

    const linkEl = targetEl.closest?.('a, [data-file-path]');
    if (linkEl && rootEl.contains(linkEl)) {
        if (linkEl.dataset?.filePath) {
            const path = linkEl.dataset.filePath;
            const line = linkEl.dataset.fileLine ? Number(linkEl.dataset.fileLine) : null;
            const endLine = linkEl.dataset.fileEndLine ? Number(linkEl.dataset.fileEndLine) : null;
            return {
                text: path,
                expandedText: path,
                lineText: '',
                overlappingUrls: [],
                fileCandidates: [{ path, line, endLine, explicit: true }],
                linkHref: '',
                linkFilePath: path,
                linkFileLine: line,
                linkFileEndLine: endLine,
                hitRect: rectOf(linkEl),
            };
        }
        if (linkEl.tagName === 'A') {
            const href = linkEl.getAttribute('href') || '';
            if (isSafeExternalUrl(href)) {
                return {
                    text: href,
                    expandedText: href,
                    lineText: '',
                    overlappingUrls: [href],
                    fileCandidates: [],
                    linkHref: href,
                    linkFilePath: '',
                    linkFileLine: null,
                    linkFileEndLine: null,
                    hitRect: rectOf(linkEl),
                };
            }
        }
    }

    let caretNode = null;
    let caretOffset = -1;
    let caretRect = null;
    try {
        if (typeof doc.caretPositionFromPoint === 'function') {
            const pos = doc.caretPositionFromPoint(clientX, clientY);
            if (pos?.offsetNode) {
                caretNode = pos.offsetNode;
                caretOffset = pos.offset;
            }
        } else if (typeof doc.caretRangeFromPoint === 'function') {
            const r = doc.caretRangeFromPoint(clientX, clientY);
            if (r?.startContainer) {
                caretNode = r.startContainer;
                caretOffset = r.startOffset;
                const rr = r.getBoundingClientRect?.();
                if (rr && (rr.width > 0 || rr.height > 0)) {
                    caretRect = { top: rr.top, bottom: rr.bottom, left: rr.left, right: rr.right };
                }
            }
        }
    } catch (_) {}

    if (caretNode && rootEl.contains(caretNode)) {
        try {
            const caretEl = caretNode.nodeType === 1 ? caretNode : caretNode.parentElement;
            const block = caretEl?.closest?.(ACP_SEL_BLOCK_SELECTOR);
            const container = (block && rootEl.contains(block)) ? block : caretEl;
            if (container && rootEl.contains(container)) {
                const blockText = container.textContent || '';
                const preRange = doc.createRange();
                preRange.selectNodeContents(container);
                preRange.setEnd(caretNode, Math.max(0, caretOffset));
                const pos = preRange.toString().length;

                let lineStart = pos;
                while (lineStart > 0 && blockText[lineStart - 1] !== '\n') lineStart--;
                let lineEnd = pos;
                while (lineEnd < blockText.length && blockText[lineEnd] !== '\n') lineEnd++;
                const lineText = blockText.slice(lineStart, lineEnd);
                const localPos = Math.max(0, Math.min(lineText.length, pos - lineStart));
                const probeStart = localPos > 0 && (localPos >= lineText.length || ACP_SEL_BOUNDARY.test(lineText[localPos]))
                    ? localPos - 1 : localPos;
                if (probeStart >= 0 && probeStart < lineText.length && !ACP_SEL_BOUNDARY.test(lineText[probeStart])) {
                    const { urls } = collectOverlappingHttpUrls(lineText, probeStart, probeStart + 1);
                    if (urls.length) {
                        return {
                            text: urls[0],
                            expandedText: urls[0],
                            lineText,
                            overlappingUrls: [urls[0]],
                            fileCandidates: [],
                            linkHref: urls[0],
                            linkFilePath: '',
                            linkFileLine: null,
                            linkFileEndLine: null,
                            hitRect: caretRect || rectOf(caretEl),
                        };
                    }
                    let tStart = probeStart;
                    while (tStart > 0 && !ACP_SEL_BOUNDARY.test(lineText[tStart - 1])) tStart--;
                    let tEnd = probeStart + 1;
                    while (tEnd < lineText.length && !ACP_SEL_BOUNDARY.test(lineText[tEnd])) tEnd++;
                    const token = lineText.slice(tStart, tEnd).trim();
                    const cand = parseAcpPathCandidate(token);
                    if (cand && (cand.explicit || cand.anchored || cand.hasExt || cand.hadAtMention)) {
                        return {
                            text: cand.path,
                            expandedText: token,
                            lineText,
                            overlappingUrls: [],
                            fileCandidates: [cand],
                            linkHref: '',
                            linkFilePath: '',
                            linkFileLine: null,
                            linkFileEndLine: null,
                            hitRect: caretRect || rectOf(caretEl),
                        };
                    }
                }
            }
        } catch (_) {}
    }

    // Fallback for compact inline elements (e.g. <code>, .acp-diff-path) when caret APIs are unavailable.
    const compactEl = targetEl.closest?.('code, .acp-diff-path');
    if (compactEl && rootEl.contains(compactEl)) {
        const raw = String(compactEl.textContent || '').trim();
        if (raw && !raw.includes('\n')) {
            const { urls, spans } = collectOverlappingHttpUrls(raw, 0, raw.length);
            if (urls.length === 1 && !/\s/.test(raw)) {
                return {
                    text: urls[0],
                    expandedText: urls[0],
                    lineText: raw,
                    overlappingUrls: [urls[0]],
                    fileCandidates: [],
                    linkHref: urls[0],
                    linkFilePath: '',
                    linkFileLine: null,
                    linkFileEndLine: null,
                    hitRect: rectOf(compactEl),
                };
            }
            const paths = extractAcpPathsFromText(raw, spans);
            if (paths.length === 1 && !/\s/.test(raw)) {
                const cand = paths[0];
                if (cand.explicit || cand.anchored || cand.hasExt || cand.hadAtMention) {
                    return {
                        text: cand.path,
                        expandedText: raw,
                        lineText: raw,
                        overlappingUrls: [],
                        fileCandidates: [cand],
                        linkHref: '',
                        linkFilePath: '',
                        linkFileLine: null,
                        linkFileEndLine: null,
                        hitRect: rectOf(compactEl),
                    };
                }
            }
        }
    }

    return null;
}

/**
 * Compute a compact line-level unified diff using Myers/LCS DP (bounded for huge files).
 * Returns { added, removed, isNewFile, lines: [{ type: 'ctx'|'add'|'del'|'skip', oldLine, newLine, text }] }.
 */
export function computeUnifiedDiff(oldText, newText, contextLines = 3) {
    const isNewFile = oldText === null || oldText === undefined;
    const newLines = String(newText ?? '').replace(/\r\n/g, '\n').split('\n');
    if (newLines.length > 0 && newLines[newLines.length - 1] === '') newLines.pop();
    if (isNewFile) {
        return {
            isNewFile: true,
            added: newLines.length,
            removed: 0,
            lines: newLines.map((text, idx) => ({
                type: 'add',
                oldLine: null,
                newLine: idx + 1,
                text,
            })),
        };
    }
    const oldLines = String(oldText).replace(/\r\n/g, '\n').split('\n');
    if (oldLines.length > 0 && oldLines[oldLines.length - 1] === '') oldLines.pop();

    const n = oldLines.length;
    const m = newLines.length;
    let ops;
    if (n * m <= 160000) {
        const dp = new Uint32Array((n + 1) * (m + 1));
        const stride = m + 1;
        for (let i = n - 1; i >= 0; i--) {
            for (let j = m - 1; j >= 0; j--) {
                if (oldLines[i] === newLines[j]) {
                    dp[i * stride + j] = dp[(i + 1) * stride + (j + 1)] + 1;
                } else {
                    const down = dp[(i + 1) * stride + j];
                    const right = dp[i * stride + (j + 1)];
                    dp[i * stride + j] = down >= right ? down : right;
                }
            }
        }
        ops = [];
        let i = 0;
        let j = 0;
        while (i < n && j < m) {
            if (oldLines[i] === newLines[j]) {
                ops.push({ type: 'ctx', oldLine: i + 1, newLine: j + 1, text: oldLines[i] });
                i++;
                j++;
            } else if (dp[(i + 1) * stride + j] >= dp[i * stride + (j + 1)]) {
                ops.push({ type: 'del', oldLine: i + 1, newLine: null, text: oldLines[i] });
                i++;
            } else {
                ops.push({ type: 'add', oldLine: null, newLine: j + 1, text: newLines[j] });
                j++;
            }
        }
        while (i < n) {
            ops.push({ type: 'del', oldLine: i + 1, newLine: null, text: oldLines[i] });
            i++;
        }
        while (j < m) {
            ops.push({ type: 'add', oldLine: null, newLine: j + 1, text: newLines[j] });
            j++;
        }
    } else {
        let p = 0;
        while (p < n && p < m && oldLines[p] === newLines[p]) p++;
        let s = 0;
        while (s < (n - p) && s < (m - p) && oldLines[n - 1 - s] === newLines[m - 1 - s]) s++;
        ops = [];
        for (let i = 0; i < p; i++) ops.push({ type: 'ctx', oldLine: i + 1, newLine: i + 1, text: oldLines[i] });
        for (let i = p; i < n - s; i++) ops.push({ type: 'del', oldLine: i + 1, newLine: null, text: oldLines[i] });
        for (let j = p; j < m - s; j++) ops.push({ type: 'add', oldLine: null, newLine: j + 1, text: newLines[j] });
        for (let k = 0; k < s; k++) {
            ops.push({
                type: 'ctx',
                oldLine: n - s + k + 1,
                newLine: m - s + k + 1,
                text: oldLines[n - s + k],
            });
        }
    }

    let added = 0;
    let removed = 0;
    const changed = new Uint8Array(ops.length);
    for (let idx = 0; idx < ops.length; idx++) {
        if (ops[idx].type === 'add') {
            added++;
            changed[idx] = 1;
        } else if (ops[idx].type === 'del') {
            removed++;
            changed[idx] = 1;
        }
    }

    const keep = new Uint8Array(ops.length);
    for (let idx = 0; idx < ops.length; idx++) {
        if (!changed[idx]) continue;
        const lo = Math.max(0, idx - contextLines);
        const hi = Math.min(ops.length - 1, idx + contextLines);
        for (let k = lo; k <= hi; k++) keep[k] = 1;
    }

    const lines = [];
    let skipped = 0;
    for (let idx = 0; idx < ops.length; idx++) {
        if (keep[idx] || (added === 0 && removed === 0 && idx < 12)) {
            if (skipped > 0) {
                lines.push({ type: 'skip', oldLine: null, newLine: null, text: `… ${skipped} unchanged lines …` });
                skipped = 0;
            }
            lines.push(ops[idx]);
        } else {
            skipped++;
        }
    }
    if (skipped > 0) {
        lines.push({ type: 'skip', oldLine: null, newLine: null, text: `… ${skipped} unchanged lines …` });
    }
    return { isNewFile: false, added, removed, lines };
}

/**
 * Pure DOM CSP-safe Markdown renderer (zero innerHTML on untrusted content).
 * Recognizes `[label](url)`, `(label)[file:///path]` / `(label)[https://...]`,
 * and bare `http(s)://` / `file:///` links.
 */
export function renderSafeMarkdown(text, options = {}) {
    const doc = options.doc || document;
    const openExternalUrl = options.openExternalUrl || null;
    const openFilePath = options.openFilePath || null;
    const copyText = options.copyText || null;
    const sendToTerminal = typeof options.sendToTerminal === 'function' ? options.sendToTerminal : null;
    const t = options.t || ((k, fb) => fb || k);
    const frag = doc.createDocumentFragment();
    const lines = String(text || '').replace(/\r\n/g, '\n').split('\n');

    const appendLinkNode = (parent, label, href, rawToken, depth = 0, tokens = null) => {
        const fileInfo = parseSafeFileUrl(href, rawToken.startsWith('['));
        if (fileInfo) {
            const a = doc.createElement('a');
            a.className = 'acp-link acp-file-link';
            a.href = '#';
            a.dataset.filePath = fileInfo.path;
            if (fileInfo.line) a.dataset.fileLine = String(fileInfo.line);
            if (fileInfo.endLine) a.dataset.fileEndLine = String(fileInfo.endLine);
            a.title = fileInfo.line
                ? (fileInfo.endLine ? `${fileInfo.path}:${fileInfo.line}-${fileInfo.endLine}` : `${fileInfo.path}:${fileInfo.line}`)
                : fileInfo.path;
            if (label && label !== href && depth < 4) appendInline(a, label, depth + 1, tokens);
            else a.textContent = label || fileInfo.path;
            a.addEventListener('click', (ev) => {
                ev.preventDefault();
                if (openFilePath) openFilePath(fileInfo.path, fileInfo.line, fileInfo.endLine);
            });
            parent.appendChild(a);
            return;
        }
        if (isSafeExternalUrl(href)) {
            const a = doc.createElement('a');
            a.className = 'acp-link';
            a.href = href;
            a.target = '_blank';
            a.rel = 'noopener noreferrer';
            if (label && label !== href && depth < 4) appendInline(a, label, depth + 1, tokens);
            else a.textContent = label || href;
            if (openExternalUrl) {
                a.addEventListener('click', (ev) => {
                    ev.preventDefault();
                    openExternalUrl(href);
                });
            }
            parent.appendChild(a);
            return;
        }
        if (tokens && rawToken.includes('\x00')) {
            appendInline(parent, rawToken, depth + 1, tokens);
        } else {
            parent.appendChild(doc.createTextNode(rawToken));
        }
    };

    const appendInline = (parent, raw, depth = 0, tokens = null) => {
        if (depth > 4) {
            parent.appendChild(doc.createTextNode(raw));
            return;
        }
        // Protect inline code spans first, then inline math ($...$ / \(...\)),
        // so markdown emphasis/links never mangle LaTeX operators like `*` or `_`.
        const activeTokens = tokens || { codes: [], maths: [] };
        let source = String(raw || '');
        if (!tokens) {
            source = source.replace(/\x00/g, '').replace(/`([^`\n]+)`/g, (_, codeText) => {
                const idx = activeTokens.codes.length;
                activeTokens.codes.push(codeText);
                return `\x00C${idx}\x00`;
            });
            if (source.includes('$') || source.includes('\\(') || source.includes('\\[')) {
                let protectedStr = '';
                let cursor = 0;
                while (cursor < source.length) {
                    const hit = findNextInlineMath(source, cursor);
                    if (!hit) {
                        protectedStr += source.slice(cursor);
                        break;
                    }
                    protectedStr += source.slice(cursor, hit.start);
                    const idx = activeTokens.maths.length;
                    activeTokens.maths.push(hit);
                    protectedStr += `\x00M${idx}\x00`;
                    cursor = hit.end;
                }
                source = protectedStr;
            }
        }
        const appendPlainWithTokens = (target, chunk) => {
            if (!chunk.includes('\x00')) {
                target.appendChild(doc.createTextNode(chunk));
                return;
            }
            const tokRe = /\x00([CM])(\d+)\x00/g;
            let pos = 0;
            let tm;
            while ((tm = tokRe.exec(chunk)) !== null) {
                if (tm.index > pos) {
                    target.appendChild(doc.createTextNode(chunk.slice(pos, tm.index)));
                }
                const idx = Number(tm[2]);
                if (tm[1] === 'C') {
                    const code = doc.createElement('code');
                    code.className = 'acp-inline-code';
                    code.textContent = activeTokens.codes[idx] ?? '';
                    target.appendChild(code);
                } else {
                    const hit = activeTokens.maths[idx];
                    if (hit) {
                        target.appendChild(renderLatexToMathNode(hit.tex, {
                            displayMode: !!hit.displayMode,
                            doc,
                        }));
                    }
                }
                pos = tm.index + tm[0].length;
            }
            if (pos < chunk.length) {
                target.appendChild(doc.createTextNode(chunk.slice(pos)));
            }
        };

        // Tokenize:
        // 1: [label](href)  (2=label, 3=href)
        // 4: (label)[href]  (5=label, 6=href) - reversed agent link syntax
        // 7: bare https:// / http:// / file:/// / sandbox:/ URL
        // 8: **bold** (9)
        // 10: *italic* (11)
        // 12: ~~del~~ (13)
        const pattern = /(\[([^\]]+)\]\([^\S\r\n]*(<[^<>\r\n]+>|[^\s()<>]+)[^\S\r\n]*\))|(\(([^()\n]+)\)\[((?:https?:\/\/|file:\/\/|sandbox:\/)[^\]\s]+)\])|((?:https?:\/\/|file:\/\/\/|sandbox:\/)[^\s<>"'[\]{}`\x00\u2000-\u206F\u3000-\u303F\uFF00-\uFFEF]+)|(\*\*((?:(?!\*\*|\n).)+)\*\*)|(\*(?!\s)([^*\n]+?)(?<!\s)\*)|(~~([^~\n]+)~~)/g;
        let last = 0;
        let match;
        while ((match = pattern.exec(source)) !== null) {
            if (match.index > last) {
                appendPlainWithTokens(parent, source.slice(last, match.index));
            }
            if (match[1]) {
                const dest = match[3];
                const href = dest.startsWith('<') ? dest.slice(1, -1).trim() : dest;
                appendLinkNode(parent, match[2], href, match[0], depth, activeTokens);
            } else if (match[4]) {
                appendLinkNode(parent, match[5], match[6], match[0], depth, activeTokens);
            } else if (match[7]) {
                let rawUrl = match[7];
                let trailing = '';
                while (rawUrl.length) {
                    const ch = rawUrl.slice(-1);
                    if (/[.,;:!?]/.test(ch)) {
                        trailing = ch + trailing;
                        rawUrl = rawUrl.slice(0, -1);
                        continue;
                    }
                    if (ch === ')') {
                        const opens = (rawUrl.match(/\(/g) || []).length;
                        const closes = (rawUrl.match(/\)/g) || []).length;
                        if (closes > opens) {
                            trailing = ch + trailing;
                            rawUrl = rawUrl.slice(0, -1);
                            continue;
                        }
                    }
                    break;
                }
                appendLinkNode(parent, rawUrl, rawUrl, rawUrl, depth, activeTokens);
                if (trailing) appendPlainWithTokens(parent, trailing);
            } else if (match[8]) {
                const strong = doc.createElement('strong');
                appendInline(strong, match[9], depth + 1, activeTokens);
                parent.appendChild(strong);
            } else if (match[10]) {
                const em = doc.createElement('em');
                appendInline(em, match[11], depth + 1, activeTokens);
                parent.appendChild(em);
            } else if (match[12]) {
                const del = doc.createElement('del');
                appendInline(del, match[13], depth + 1, activeTokens);
                parent.appendChild(del);
            }
            last = match.index + match[0].length;
        }
        if (last < source.length) {
            appendPlainWithTokens(parent, source.slice(last));
        }
    };

    const measureIndent = (line) => {
        let cols = 0;
        for (let k = 0; k < line.length; k++) {
            const ch = line[k];
            if (ch === ' ') cols += 1;
            else if (ch === '\t') cols += 4 - (cols % 4);
            else break;
        }
        return cols;
    };

    const stripIndent = (line, cols) => {
        let seen = 0;
        let idx = 0;
        while (idx < line.length && seen < cols) {
            if (line[idx] === ' ') { seen += 1; idx += 1; }
            else if (line[idx] === '\t') { seen += 4 - (seen % 4); idx += 1; }
            else break;
        }
        return line.slice(idx);
    };

    const isHorizontalRule = (line) => /^\s*([-*_])(?:\s*\1){2,}\s*$/.test(line);

    const parseListLine = (line) => {
        if (isHorizontalRule(line)) return null;
        const ul = /^([ \t]*)([-*+])\s+(.+)$/.exec(line);
        if (ul) {
            return { indent: measureIndent(ul[1]), ordered: false, start: 1, text: ul[3] };
        }
        const ol = /^([ \t]*)(\d{1,9})\.\s+(.+)$/.exec(line);
        if (ol) {
            return { indent: measureIndent(ol[1]), ordered: true, start: Number(ol[2]), text: ol[3] };
        }
        return null;
    };

    const matchFenceOpen = (line) => {
        const trimmed = line.trimStart();
        const m = /^(```+|~~~+)([\w.+-]*)\s*$/.exec(trimmed);
        return m ? { marker: m[1], lang: m[2] || '', indent: measureIndent(line) } : null;
    };

    const SHELL_CODE_LANG_RE = /^(?:sh|bash|zsh|shell|console|fish|ksh|dash|ash|powershell|pwsh|ps1|cmd|bat|dos)$/i;

    const buildCodeBlock = (lang, codeContent) => {
        const wrap = doc.createElement('div');
        wrap.className = 'acp-code-block';
        const bar = doc.createElement('div');
        bar.className = 'acp-code-header';
        const langEl = doc.createElement('span');
        langEl.className = 'acp-code-lang';
        langEl.textContent = lang || 'code';
        const actions = doc.createElement('div');
        actions.className = 'acp-code-actions';
        if (sendToTerminal && SHELL_CODE_LANG_RE.test(String(lang || '').trim()) && String(codeContent || '').trim()) {
            const sendBtn = doc.createElement('button');
            sendBtn.type = 'button';
            sendBtn.className = 'acp-code-send-btn';
            sendBtn.title = t('sub_term_send', 'Send to Terminal');
            sendBtn.textContent = '>_ ' + t('sub_term_send', 'Send to Terminal');
            sendBtn.addEventListener('click', (ev) => {
                sendToTerminal(codeContent, ev.currentTarget);
            });
            actions.appendChild(sendBtn);
        }
        const copyBtn = doc.createElement('button');
        copyBtn.type = 'button';
        copyBtn.className = 'acp-code-copy-btn';
        copyBtn.textContent = t('copy', 'Copy');
        copyBtn.addEventListener('click', () => {
            const done = () => {
                copyBtn.textContent = t('copied', 'Copied');
                setTimeout(() => { copyBtn.textContent = t('copy', 'Copy'); }, 1500);
            };
            if (copyText) {
                Promise.resolve(copyText(codeContent)).then((ok) => { if (ok !== false) done(); }).catch(() => {});
            } else if (navigator.clipboard?.writeText) {
                navigator.clipboard.writeText(codeContent).then(done).catch(() => {});
            }
        });
        actions.appendChild(copyBtn);
        bar.appendChild(langEl);
        bar.appendChild(actions);
        const pre = doc.createElement('pre');
        const code = doc.createElement('code');
        code.textContent = codeContent;
        pre.appendChild(code);
        wrap.appendChild(bar);
        wrap.appendChild(pre);
        return wrap;
    };

    let i = 0;

    const buildMathBlock = (tex) => {
        const wrap = doc.createElement('div');
        wrap.className = 'omt-math-block';
        wrap.appendChild(renderLatexToMathNode(tex, { displayMode: true, doc }));
        return wrap;
    };

    const consumeCodeBlock = (fenceInfo) => {
        const closeRe = new RegExp(`^${fenceInfo.marker[0]}{${fenceInfo.marker.length},}\\s*$`);
        const codeLines = [];
        i++;
        while (i < lines.length && !closeRe.test(lines[i].trimStart())) {
            codeLines.push(fenceInfo.indent > 0 ? stripIndent(lines[i], fenceInfo.indent) : lines[i]);
            i++;
        }
        if (i < lines.length) i++;
        if (String(fenceInfo.lang || '').toLowerCase() === 'math') {
            return buildMathBlock(codeLines.join('\n').trim());
        }
        return buildCodeBlock(fenceInfo.lang, codeLines.join('\n'));
    };

    const isBlockBoundary = (line, idx = -1) => {
        const trimmed = line.trimStart();
        return Boolean(
            !trimmed
            || matchFenceOpen(line)
            || (idx >= 0 && matchDisplayMathBlock(lines, idx))
            || /^#{1,6}\s+/.test(trimmed)
            || trimmed.startsWith('>')
            || isHorizontalRule(line)
            || parseListLine(line)
        );
    };

    const parseList = (baseIndent, ordered, firstStart, depth = 0) => {
        const list = doc.createElement(ordered ? 'ol' : 'ul');
        list.className = depth > 0 ? 'acp-md-list acp-md-list-nested' : 'acp-md-list';
        if (ordered && firstStart !== 1) list.start = firstStart;

        while (i < lines.length) {
            let look = i;
            while (look < lines.length && !lines[look].trim()) look++;
            if (look >= lines.length) break;
            const nextItem = parseListLine(lines[look]);
            if (!nextItem || nextItem.indent !== baseIndent || nextItem.ordered !== ordered) break;

            i = look + 1;
            const li = doc.createElement('li');
            const task = !ordered && nextItem.text.match(/^\[([ xX])\]\s+(.+)$/);
            if (task) {
                const box = doc.createElement('span');
                box.className = task[1] !== ' ' ? 'acp-task-box done' : 'acp-task-box';
                box.textContent = task[1] !== ' ' ? '✓' : '○';
                li.appendChild(box);
                appendInline(li, task[2]);
            } else {
                appendInline(li, nextItem.text);
            }

            while (i < lines.length) {
                let cLook = i;
                while (cLook < lines.length && !lines[cLook].trim()) cLook++;
                if (cLook >= lines.length) break;
                const childLine = lines[cLook];
                const childIndent = measureIndent(childLine);
                const childItem = parseListLine(childLine);

                if (childItem) {
                    if (childItem.indent > baseIndent) {
                        i = cLook;
                        if (depth < 8) {
                            li.appendChild(parseList(childItem.indent, childItem.ordered, childItem.start, depth + 1));
                        } else {
                            li.appendChild(doc.createElement('br'));
                            appendInline(li, childItem.text);
                            i++;
                        }
                        continue;
                    }
                    break;
                }

                const childFence = childIndent >= baseIndent + 2 ? matchFenceOpen(childLine) : null;
                if (childFence) {
                    i = cLook;
                    li.appendChild(consumeCodeBlock(childFence));
                    continue;
                }

                if (isBlockBoundary(childLine, cLook)) break;

                if (cLook === i) {
                    li.appendChild(doc.createElement('br'));
                    appendInline(li, childLine.trim());
                    i = cLook + 1;
                    continue;
                }

                if (childIndent >= baseIndent + 2) {
                    const p = doc.createElement('p');
                    p.className = 'acp-md-p';
                    appendInline(p, childLine.trim());
                    li.appendChild(p);
                    i = cLook + 1;
                    continue;
                }
                break;
            }
            list.appendChild(li);
        }
        return list;
    };

    const splitTableRow = (row) => {
        let s = String(row || '').trim();
        if (s.startsWith('|')) s = s.slice(1);
        if (s.endsWith('|') && !s.endsWith('\\|')) s = s.slice(0, -1);
        const cells = [];
        let cur = '';
        let inCode = false;
        let tickLen = 0;
        for (let k = 0; k < s.length; k++) {
            const ch = s[k];
            if (!inCode && ch === '\\' && k + 1 < s.length && s[k + 1] === '|') {
                cur += '|';
                k++;
                continue;
            }
            if (ch === '`') {
                let run = 1;
                while (k + run < s.length && s[k + run] === '`') run++;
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
    };

    const parseTableAlignments = (sepLine) => {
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
    };

    const isTableStart = (idx) => {
        if (idx + 1 >= lines.length) return false;
        const headerLine = lines[idx];
        if (!headerLine || !headerLine.includes('|')) return false;
        const aligns = parseTableAlignments(lines[idx + 1]);
        if (!aligns) return false;
        const headers = splitTableRow(headerLine);
        return headers.length === aligns.length;
    };

    while (i < lines.length) {
        const line = lines[i];

        // Fenced code block (and ```math blocks)
        const fence = matchFenceOpen(line);
        if (fence) {
            frag.appendChild(consumeCodeBlock(fence));
            continue;
        }

        // Display math block ($$ ... $$ or \[ ... \])
        const displayMath = matchDisplayMathBlock(lines, i);
        if (displayMath) {
            frag.appendChild(buildMathBlock(displayMath.tex));
            i = displayMath.nextIndex;
            continue;
        }

        if (!line.trim()) {
            i++;
            continue;
        }

        const heading = line.match(/^(#{1,6})\s+(.+)$/);
        if (heading) {
            const level = Math.min(6, heading[1].length);
            const h = doc.createElement(`h${Math.min(6, level + 1)}`);
            h.className = `acp-md-h acp-md-h${Math.min(4, level)}`;
            appendInline(h, heading[2]);
            frag.appendChild(h);
            i++;
            continue;
        }

        if (isHorizontalRule(line)) {
            const hr = doc.createElement('hr');
            hr.className = 'acp-md-hr';
            frag.appendChild(hr);
            i++;
            continue;
        }

        if (line.startsWith('>')) {
            const bq = doc.createElement('blockquote');
            bq.className = 'acp-md-quote';
            const qLines = [];
            while (i < lines.length && lines[i].startsWith('>')) {
                qLines.push(lines[i].replace(/^>\s?/, ''));
                i++;
            }
            appendInline(bq, qLines.join('\n'));
            frag.appendChild(bq);
            continue;
        }

        if (isTableStart(i)) {
            const headers = splitTableRow(lines[i]);
            const aligns = parseTableAlignments(lines[i + 1]) || [];
            i += 2;
            const tableWrap = doc.createElement('div');
            tableWrap.className = 'acp-md-table-wrap';
            const table = doc.createElement('table');
            table.className = 'acp-md-table';
            const thead = doc.createElement('thead');
            const htr = doc.createElement('tr');
            headers.forEach((hText, colIdx) => {
                const th = doc.createElement('th');
                if (aligns[colIdx]) th.style.textAlign = aligns[colIdx];
                appendInline(th, hText);
                htr.appendChild(th);
            });
            thead.appendChild(htr);
            table.appendChild(thead);
            const tbody = doc.createElement('tbody');
            while (
                i < lines.length
                && lines[i].trim()
                && lines[i].includes('|')
                && !matchFenceOpen(lines[i])
                && !lines[i].startsWith('>')
                && !/^#{1,6}\s+/.test(lines[i])
                && !isHorizontalRule(lines[i])
                && !parseListLine(lines[i])
            ) {
                const tr = doc.createElement('tr');
                const cells = splitTableRow(lines[i]);
                for (let colIdx = 0; colIdx < headers.length; colIdx++) {
                    const td = doc.createElement('td');
                    if (aligns[colIdx]) td.style.textAlign = aligns[colIdx];
                    appendInline(td, cells[colIdx] ?? '');
                    tr.appendChild(td);
                }
                tbody.appendChild(tr);
                i++;
            }
            table.appendChild(tbody);
            tableWrap.appendChild(table);
            frag.appendChild(tableWrap);
            continue;
        }

        const listItem = parseListLine(line);
        if (listItem) {
            frag.appendChild(parseList(listItem.indent, listItem.ordered, listItem.start, 0));
            continue;
        }

        const pLines = [];
        const startIdx = i;
        while (
            i < lines.length
            && lines[i].trim()
            && !matchFenceOpen(lines[i])
            && !matchDisplayMathBlock(lines, i)
            && !lines[i].startsWith('>')
            && !/^#{1,6}\s+/.test(lines[i])
            && !parseListLine(lines[i])
            && !isHorizontalRule(lines[i])
            && !isTableStart(i)
        ) {
            pLines.push(lines[i]);
            i++;
        }
        if (i === startIdx && i < lines.length) {
            pLines.push(lines[i]);
            i++;
        }
        const p = doc.createElement('p');
        p.className = 'acp-md-p';
        pLines.forEach((pl, idx) => {
            if (idx > 0) p.appendChild(doc.createElement('br'));
            appendInline(p, pl);
        });
        frag.appendChild(p);
    }

    return frag;
}

const TOOL_KIND_META = {
    read: { icon: '📄', label: 'Read' },
    edit: { icon: '✏️', label: 'Edit' },
    delete: { icon: '🗑️', label: 'Delete' },
    move: { icon: '📦', label: 'Move' },
    search: { icon: '🔍', label: 'Search' },
    execute: { icon: '⚡', label: 'Run' },
    think: { icon: '💭', label: 'Think' },
    fetch: { icon: '🌐', label: 'Fetch' },
    other: { icon: '🔧', label: 'Tool' },
};

export function formatAcpClockTime(ms) {
    const n = Number(ms);
    if (!Number.isFinite(n) || n <= 0) return '';
    const dt = new Date(n);
    const pad = (v) => String(v).padStart(2, '0');
    return `${dt.getFullYear()}-${pad(dt.getMonth() + 1)}-${pad(dt.getDate())} ${pad(dt.getHours())}:${pad(dt.getMinutes())}:${pad(dt.getSeconds())}`;
}

export function formatAcpDuration(ms) {
    const n = Number(ms);
    if (!Number.isFinite(n) || n < 0) return '';
    if (n < 1000) return `${Math.round(n)}ms`;
    const totalSec = n / 1000;
    if (totalSec < 60) return `${totalSec.toFixed(1)}s`;
    const whole = Math.round(totalSec);
    const days = Math.floor(whole / 86400);
    const hours = Math.floor((whole % 86400) / 3600);
    const mins = Math.floor((whole % 3600) / 60);
    const secs = whole % 60;
    const parts = [];
    if (days > 0) parts.push(`${days}d`);
    if (hours > 0 || days > 0) parts.push(`${hours}h`);
    if (mins > 0 || hours > 0 || days > 0) parts.push(`${mins}m`);
    parts.push(`${secs}s`);
    return parts.join(' ');
}

export function formatTokenCount(n) {
    const v = Number(n);
    if (!Number.isFinite(v) || v < 0) return '';
    if (v >= 1_000_000) {
        const m = v / 1_000_000;
        return (m >= 10 ? Math.round(m) : Number(m.toFixed(1))) + 'M';
    }
    if (v >= 1000) {
        const k = v / 1000;
        return (k >= 100 ? Math.round(k) : Number(k.toFixed(1))) + 'k';
    }
    return String(Math.round(v));
}

function isQuestionToolTitle(title) {
    return /\b(ask_question|askuserquestion|ask_user|request_user_input|ask_questions|user_question)\b/i.test(String(title || ''));
}

/**
 * Normalize structured question payloads from Antigravity (`ask_question`),
 * Claude Code (`AskUserQuestion`), Codex (`request_user_input`), Pi (`ask_user`), etc.
 */
export function extractStructuredQuestions(rawInput) {
    if (!rawInput || typeof rawInput !== 'object') return null;
    const list = Array.isArray(rawInput.questions)
        ? rawInput.questions
        : (rawInput.question && Array.isArray(rawInput.options) ? [rawInput] : null);
    if (!list || !list.length) return null;
    const out = [];
    for (const q of list) {
        if (!q || typeof q !== 'object') continue;
        const prompt = String(q.question || q.prompt || q.title || q.text || '').trim();
        const rawOpts = Array.isArray(q.options)
            ? q.options
            : (Array.isArray(q.choices) ? q.choices : []);
        if (!prompt || !rawOpts.length) continue;
        const options = rawOpts.map((opt) => {
            if (typeof opt === 'string') {
                const recommended = /\(recommended\)/i.test(opt);
                const label = opt.replace(/^\s*\(recommended\)\s*/i, '').trim();
                return { label: label || opt, description: '', recommended };
            }
            if (opt && typeof opt === 'object') {
                const rawLbl = String(opt.label || opt.name || opt.value || opt.text || '').trim();
                const recommended = Boolean(opt.recommended) || /\(recommended\)/i.test(rawLbl);
                const label = rawLbl.replace(/^\s*\(recommended\)\s*/i, '').trim();
                return {
                    label: label || rawLbl,
                    description: String(opt.description || ''),
                    recommended,
                };
            }
            return null;
        }).filter(Boolean);
        if (!options.length) continue;
        out.push({
            header: String(q.header || q.short_label || '').trim(),
            question: prompt,
            multiSelect: Boolean(q.is_multi_select || q.multiSelect || q.multi_select),
            options,
        });
    }
    return out.length ? out : null;
}

/**
 * Fallback parser for Antigravity's text-rendered `ask_question` output:
 *   Question line?
 *   - [1] (Recommended) Option A
 *   - [2] Option B
 */
export function parseTextAskQuestions(text) {
    const lines = String(text || '').replace(/\r\n/g, '\n').split('\n');
    const questions = [];
    let current = null;
    for (const rawLine of lines) {
        const line = rawLine.trim();
        if (!line) continue;
        const optMatch = line.match(/^(?:[-*+•]\s*)?\[(\d+)\]\s*(.+)$/);
        if (optMatch) {
            if (!current) continue;
            const body = optMatch[2].trim();
            const recommended = /\(recommended\)/i.test(body);
            const label = body.replace(/^\s*\(recommended\)\s*/i, '').trim();
            current.options.push({ label: label || body, description: '', recommended });
        } else {
            if (current && current.options.length > 0) {
                questions.push(current);
                current = null;
            }
            // Start a candidate question heading
            const cleaned = line.replace(/^#{1,4}\s+/, '').replace(/^\*\*|\*\*$/g, '').trim();
            if (cleaned) {
                current = {
                    header: '',
                    question: cleaned,
                    multiSelect: /多选|multiple|select all/i.test(cleaned),
                    options: [],
                };
            }
        }
    }
    if (current && current.options.length > 0) {
        questions.push(current);
    }
    return questions.length ? questions : null;
}

function normalizeQuestionMatchText(s) {
    return String(s || '')
        .replace(/^\s*#{1,4}\s+/, '')
        .replace(/^\s*(?:[-*+•]\s*)?(?:\[\d+\]|\d+[.)])\s*/, '')
        .replace(/\(recommended\)/gi, '')
        .replace(/\s*[(（](?:select all that apply|multiple(?:\s+choice)?|多选|可多选)[)）]\s*$/i, '')
        .replace(/\*\*|__/g, '')
        .replace(/\s+/g, ' ')
        .replace(/[?？:：。.\s]+$/, '')
        .trim()
        .toLowerCase();
}

/**
 * Detect whether an assistant text message right after a structured `ask_question`
 * tool call is just the Agent's plain-text echo of those exact same questions/options.
 */
export function isDuplicateQuestionReplyText(text, structuredQuestions, streaming = false) {
    const lines = String(text || '')
        .replace(/\r\n/g, '\n')
        .split('\n')
        .map((line) => line.trim())
        .filter(Boolean);
    if (!lines.length || !Array.isArray(structuredQuestions) || !structuredQuestions.length) {
        return false;
    }
    const expected = [];
    for (const q of structuredQuestions) {
        const qNorm = normalizeQuestionMatchText(q?.question);
        if (qNorm) expected.push({ kind: 'question', text: qNorm });
        for (const opt of (q?.options || [])) {
            const labelNorm = normalizeQuestionMatchText(opt?.label);
            if (labelNorm) expected.push({ kind: 'option', text: labelNorm });
            if (opt?.description) {
                const descNorm = normalizeQuestionMatchText(opt.description);
                if (descNorm) expected.push({ kind: 'desc', text: descNorm });
                if (labelNorm && descNorm) {
                    expected.push({ kind: 'option', text: `${labelNorm} ${descNorm}` });
                    expected.push({ kind: 'option', text: `${labelNorm}: ${descNorm}` });
                    expected.push({ kind: 'option', text: `${labelNorm} - ${descNorm}` });
                    expected.push({ kind: 'option', text: `${labelNorm} — ${descNorm}` });
                }
            }
        }
    }
    if (!expected.length) return false;
    let matchedQuestion = false;
    let matchedOption = false;
    for (let idx = 0; idx < lines.length; idx++) {
        const norm = normalizeQuestionMatchText(lines[idx]);
        if (!norm) continue;
        const isLast = idx === lines.length - 1;
        const hit = expected.find((entry) => (
            entry.text === norm
            || (streaming && isLast && entry.text.startsWith(norm))
        ));
        if (!hit) return false;
        if (hit.kind === 'question') matchedQuestion = true;
        if (hit.kind === 'option') matchedOption = true;
    }
    return streaming ? (matchedQuestion || matchedOption) : (matchedQuestion && matchedOption);
}

function makeSvgIcon(doc, viewBox, paths, size = 15) {
    const NS = 'http://www.w3.org/2000/svg';
    const svg = doc.createElementNS(NS, 'svg');
    svg.setAttribute('viewBox', viewBox);
    svg.setAttribute('width', String(size));
    svg.setAttribute('height', String(size));
    svg.setAttribute('fill', 'none');
    svg.setAttribute('stroke', 'currentColor');
    svg.setAttribute('stroke-width', '1.85');
    svg.setAttribute('stroke-linecap', 'round');
    svg.setAttribute('stroke-linejoin', 'round');
    svg.setAttribute('aria-hidden', 'true');
    for (const spec of paths) {
        const el = doc.createElementNS(NS, spec.tag || 'path');
        for (const [k, v] of Object.entries(spec)) {
            if (k === 'tag') continue;
            el.setAttribute(k, String(v));
        }
        svg.appendChild(el);
    }
    return svg;
}

function makeCopyIconSvg(doc, size = 13) {
    return makeSvgIcon(doc, '0 0 24 24', [
        { tag: 'rect', x: '9', y: '9', width: '11', height: '11', rx: '2' },
        { d: 'M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1' },
    ], size);
}

function makeCopyPlainTextIconSvg(doc, size = 13) {
    return makeSvgIcon(doc, '0 0 24 24', [
        { tag: 'rect', x: '9', y: '8', width: '11', height: '13', rx: '2' },
        { d: 'M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1' },
        { d: 'M12 12.5h5' },
        { d: 'M12 16h3.5' },
    ], size);
}

function makeCopyRichTextIconSvg(doc, size = 13) {
    // MS Word / formatted document style icon with a clear bold "W" monogram.
    return makeSvgIcon(doc, '0 0 24 24', [
        { d: 'M14 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8z' },
        { d: 'M14 2v6h6' },
        { d: 'M7.2 12l1.6 6.2L10.9 13l2.1 5.2L14.6 12', strokeWidth: '2.1' },
    ], size);
}

function makeEditPencilIconSvg(doc, size = 13) {
    return makeSvgIcon(doc, '0 0 24 24', [
        { d: 'M12 20h9' },
        { d: 'M16.5 3.5a2.12 2.12 0 0 1 3 3L7 19l-4 1 1-4Z' },
    ], size);
}

function makeCheckIconSvg(doc, size = 13) {
    return makeSvgIcon(doc, '0 0 24 24', [
        { d: 'M20 6 9 17l-5-5' },
    ], size);
}

function makeHistoryClockIconSvg(doc, size = 14) {
    // Unmistakable clock-dial + hands history icon (never confused with refresh).
    return makeSvgIcon(doc, '0 0 24 24', [
        { d: 'M3 12a9 9 0 1 0 3-6.7L3 8' },
        { d: 'M3 3v5h5' },
        { d: 'M12 7v5l3.5 2' },
    ], size);
}

function makeMenuIconSvg(doc, kind, size = 14) {
    switch (kind) {
        case 'ask':
            return makeSvgIcon(doc, '0 0 24 24', [
                { d: 'M12 3 4 7v5c0 5 3.4 8.7 8 10 4.6-1.3 8-5 8-10V7l-8-4Z' },
                { d: 'M9.8 9.8a2.3 2.3 0 0 1 4.4.8c0 1.4-2.2 1.8-2.2 3M12 17h.01' },
            ], size);
        case 'auto_edit':
        case 'edit':
            return makeSvgIcon(doc, '0 0 24 24', [
                { d: 'M12 20h9' },
                { d: 'M16.5 3.5a2.1 2.1 0 0 1 3 3L7 19l-4 1 1-4Z' },
            ], size);
        case 'yolo':
        case 'speed':
            return makeSvgIcon(doc, '0 0 24 24', [
                { d: 'M13 2 4 14h7l-1 8 9-12h-7l1-8Z' },
            ], size);
        case 'mode':
            return makeSvgIcon(doc, '0 0 24 24', [
                { d: 'M4 6h16M4 12h16M4 18h16' },
                { tag: 'circle', cx: '9', cy: '6', r: '2', fill: 'currentColor' },
                { tag: 'circle', cx: '15', cy: '12', r: '2', fill: 'currentColor' },
                { tag: 'circle', cx: '11', cy: '18', r: '2', fill: 'currentColor' },
            ], size);
        case 'model':
            return makeSvgIcon(doc, '0 0 24 24', [
                { tag: 'rect', x: '4', y: '4', width: '16', height: '16', rx: '3' },
                { d: 'M9 9h6v6H9zM9 2v2M15 2v2M9 20v2M15 20v2M2 9h2M2 15h2M20 9h2M20 15h2' },
            ], size);
        case 'thinking':
            return makeSvgIcon(doc, '0 0 24 24', [
                { d: 'M12 2a7 7 0 0 0-4 12.7V17a1 1 0 0 0 1 1h6a1 1 0 0 0 1-1v-2.3A7 7 0 0 0 12 2Z' },
                { d: 'M9 21h6' },
            ], size);
        case 'provider':
            return makeSvgIcon(doc, '0 0 24 24', [
                { tag: 'rect', x: '3', y: '4', width: '18', height: '6', rx: '2' },
                { tag: 'rect', x: '3', y: '14', width: '18', height: '6', rx: '2' },
                { d: 'M7 7h.01M7 17h.01' },
            ], size);
        case 'plus':
            return makeSvgIcon(doc, '0 0 24 24', [
                { d: 'M12 5v14M5 12h14' },
            ], size);
        case 'pin':
            return makeSvgIcon(doc, '0 0 24 24', [
                { d: 'M8 3h8l-1.2 6.5 2.7 2.7V14H6.5v-1.8l2.7-2.7Z' },
                { d: 'M12 14v7' },
            ], size);
        case 'unpin':
            return makeSvgIcon(doc, '0 0 24 24', [
                { d: 'M8 3h8l-.9 5m1.3 3.4 1.1.8V14H6.5v-1.8l2.7-2.7-.4-2.1' },
                { d: 'M12 14v7' },
                { d: 'M3 3l18 18' },
            ], size);
        default:
            return makeSvgIcon(doc, '0 0 24 24', [
                { tag: 'circle', cx: '12', cy: '12', r: '4' },
            ], size);
    }
}

function makeExpandIconSvg(doc, fullscreen) {
    if (fullscreen) {
        return makeSvgIcon(doc, '0 0 24 24', [
            { d: 'M4 14h6v6M20 10h-6V4M14 10l7-7M10 14l-7 7' },
        ], 15);
    }
    return makeSvgIcon(doc, '0 0 24 24', [
        { d: 'M15 3h6v6M9 21H3v-6M21 3l-7 7M3 21l7-7' },
    ], 15);
}

function makeAttachIconSvg(doc) {
    return makeSvgIcon(doc, '0 0 24 24', [
        { d: 'm21.44 11.05-9.19 9.19a6 6 0 0 1-8.49-8.49l8.57-8.57A4 4 0 1 1 18 8.84l-8.59 8.57a2 2 0 0 1-2.83-2.83l8.49-8.48' },
    ], 15);
}

function compactTailPath(rawPath) {
    const p = String(rawPath || '').trim().replace(/\/+$/, '');
    if (!p) return '';
    const parts = p.split(/[\\/]/).filter(Boolean);
    if (parts.length <= 2) return p;
    return '…/' + parts.slice(-2).join('/');
}

function compactFileDisplay(title, locations) {
    const loc = Array.isArray(locations) && locations.length ? locations[0] : null;
    if (!loc || !loc.path) return { primary: title, secondary: '' };
    const clean = String(loc.path).replace(/\/+$/, '');
    const parts = clean.split(/[\\/]/).filter(Boolean);
    const base = parts[parts.length - 1] || clean;
    const parent = parts.length > 1 ? parts.slice(Math.max(0, parts.length - 3), -1).join('/') : '';
    const lineSuffix = loc.line ? `:${loc.line}` : '';
    return {
        primary: `${base}${lineSuffix}`,
        secondary: parent,
        fullPath: loc.line ? `${clean}:${loc.line}` : clean,
    };
}

function fuzzyScore(query, target) {
    const q = String(query || '').toLowerCase();
    const s = String(target || '').toLowerCase();
    if (!q) return 100;
    if (s === q) return 1000;
    if (s.startsWith(q)) return 800 - (s.length - q.length);
    const idx = s.indexOf(q);
    if (idx !== -1) return 600 - idx * 2 - (s.length - q.length);
    let qi = 0;
    let score = 300;
    let consecutive = 0;
    for (let si = 0; si < s.length && qi < q.length; si++) {
        if (s[si] === q[qi]) {
            qi++;
            consecutive++;
            score += consecutive * 12;
        } else {
            consecutive = 0;
            score -= 1;
        }
    }
    return qi === q.length ? Math.max(1, score) : 0;
}

export const ACP_FOLD_PAGE_SIZE = 20;
export const ACP_TOOL_PREVIEW_MAX_CHARS = 1024;
export const ACP_TOOL_PREVIEW_MAX_LINES = 24;
export const ACP_DIFF_PREVIEW_MAX_LINES = 120;
const ACP_AT_DIR_CACHE_TTL_MS = 15000;

function formatCompactFileSize(bytes) {
    const n = Number(bytes);
    if (!Number.isFinite(n) || n < 0) return '';
    if (n < 1024) return `${n} B`;
    if (n < 1024 * 1024) return `${(n / 1024).toFixed(n < 10240 ? 1 : 0)} KB`;
    if (n < 1024 * 1024 * 1024) return `${(n / (1024 * 1024)).toFixed(1)} MB`;
    return `${(n / (1024 * 1024 * 1024)).toFixed(1)} GB`;
}

function isWindowsPathLike(path) {
    const s = String(path || '');
    return /^[A-Za-z]:[\\/]/.test(s) || /^\\\\/.test(s);
}

export function resolveRelativeDirPath(baseCwd, relDir, preferredSep = null) {
    const base = String(baseCwd || '').trim();
    const rel = String(relDir || '').trim();
    const winBase = isWindowsPathLike(base);
    const sep = preferredSep || (winBase && !base.includes('/') ? '\\' : '/');

    if (!base) {
        return rel || '~';
    }
    if (!rel || rel === '.') {
        return base;
    }

    // Parse root prefix cleanly for POSIX, Windows drive, and Windows UNC.
    let root = '';
    let restBase = base;
    let outSep = sep;
    const driveMatch = base.match(/^([A-Za-z]:)([\\/]?)(.*)$/);
    const uncMatch = base.match(/^(\\\\[^\\/]+[\\/][^\\/]+)([\\/]?)(.*)$/);
    if (driveMatch) {
        outSep = preferredSep || (base.includes('/') && !base.includes('\\') ? '/' : '\\');
        root = driveMatch[1] + outSep;
        restBase = driveMatch[3] || '';
    } else if (uncMatch) {
        outSep = '\\';
        root = uncMatch[1] + '\\';
        restBase = uncMatch[3] || '';
    } else if (base.startsWith('/')) {
        outSep = '/';
        root = '/';
        restBase = base.slice(1);
    } else if (base === '~' || base.startsWith('~/') || base.startsWith('~\\')) {
        outSep = base.startsWith('~\\') ? '\\' : '/';
        root = '~' + outSep;
        restBase = base.length > 2 ? base.slice(2) : '';
    }

    const parts = restBase.split(/[\\/]+/).filter(Boolean);
    for (const seg of rel.split(/[\\/]+/)) {
        if (!seg || seg === '.') continue;
        if (seg === '..') {
            if (parts.length > 0) parts.pop();
        } else {
            parts.push(seg);
        }
    }
    if (!root) return parts.join(outSep) || '.';
    return parts.length ? (root + parts.join(outSep)) : root;
}

export function parseAtFileQuery(rawQuery, sessionCwd = '') {
    const raw = String(rawQuery ?? '');
    const baseCwd = String(sessionCwd || '').trim();
    const winCwd = isWindowsPathLike(baseCwd);

    // 1. Unix / cross-OS tilde home path (`~`, `~/...`, `~\...`)
    if (raw === '~') {
        const sep = winCwd && !baseCwd.includes('/') ? '\\' : '/';
        return {
            dirToQuery: '~',
            displayDirPrefix: '~' + sep,
            filter: '',
            sep,
        };
    }
    if (raw.startsWith('~/') || raw.startsWith('~\\')) {
        const sep = raw[1];
        const lastSep = Math.max(raw.lastIndexOf('/'), raw.lastIndexOf('\\'));
        const dirPart = lastSep <= 1 ? '~' : raw.slice(0, lastSep);
        const filter = raw.slice(lastSep + 1);
        return {
            dirToQuery: dirPart,
            displayDirPrefix: raw.slice(0, lastSep + 1),
            filter,
            sep,
        };
    }

    // 2. Windows UNC path (`\\server\share\...`)
    if (raw.startsWith('\\\\')) {
        const parts = raw.slice(2).split('\\');
        if (parts.length < 3 || !parts[0] || !parts[1]) {
            return null;
        }
        const lastSep = raw.lastIndexOf('\\');
        const dirPart = raw.slice(0, lastSep);
        const filter = raw.slice(lastSep + 1);
        const rootOnly = parts.length === 3;
        return {
            dirToQuery: rootOnly ? dirPart + '\\' : dirPart,
            displayDirPrefix: raw.slice(0, lastSep + 1),
            filter,
            sep: '\\',
        };
    }

    // 3. Windows drive absolute path (`C:`, `C:\...`, `C:/...`)
    const driveMatch = raw.match(/^([A-Za-z]:)([\\/]?)(.*)$/);
    if (driveMatch) {
        const drive = driveMatch[1];
        const firstSep = driveMatch[2];
        const sep = firstSep || (raw.includes('/') && !raw.includes('\\') ? '/' : '\\');
        if (!firstSep) {
            if (driveMatch[3]) return null; // drive-relative `C:foo` ambiguous; wait for slash
            return {
                dirToQuery: drive + sep,
                displayDirPrefix: drive + sep,
                filter: '',
                sep,
            };
        }
        const lastSep = Math.max(raw.lastIndexOf('/'), raw.lastIndexOf('\\'));
        const dirPart = lastSep === 2 ? drive + sep : raw.slice(0, lastSep);
        const filter = raw.slice(lastSep + 1);
        return {
            dirToQuery: dirPart,
            displayDirPrefix: raw.slice(0, lastSep + 1),
            filter,
            sep: raw[lastSep] || sep,
        };
    }

    // 4. POSIX absolute path (`/...`)
    if (raw.startsWith('/')) {
        const lastSlash = raw.lastIndexOf('/');
        const dirPart = lastSlash === 0 ? '/' : raw.slice(0, lastSlash);
        const filter = raw.slice(lastSlash + 1);
        return {
            dirToQuery: dirPart,
            displayDirPrefix: raw.slice(0, lastSlash + 1),
            filter,
            sep: '/',
        };
    }

    // 5. Relative path (`""`, `"src/a"`, `"./foo"`, `"../bar"`, `"src\\a"`)
    const hasBackslash = raw.includes('\\');
    const hasSlash = raw.includes('/');
    const sep = hasBackslash && !hasSlash
        ? '\\'
        : (hasSlash ? '/' : (winCwd && !baseCwd.includes('/') ? '\\' : '/'));
    const lastSep = Math.max(raw.lastIndexOf('/'), raw.lastIndexOf('\\'));
    const relDir = lastSep >= 0 ? raw.slice(0, lastSep) : '';
    const displayDirPrefix = lastSep >= 0 ? raw.slice(0, lastSep + 1) : '';
    const filter = lastSep >= 0 ? raw.slice(lastSep + 1) : raw;
    return {
        dirToQuery: resolveRelativeDirPath(baseCwd, relDir, sep),
        displayDirPrefix,
        filter,
        sep,
    };
}

export function rewriteCodexSlashSkills(text, commands) {
    const raw = String(text ?? '');
    if (!raw || !Array.isArray(commands) || !commands.length) return raw;
    const skillNames = new Set();
    const commandNames = new Set();
    for (const cmd of commands) {
        if (typeof cmd?.name !== 'string' || !cmd.name) continue;
        if (cmd.name.startsWith('$')) {
            const clean = cmd.name.slice(1);
            if (clean && !/[\s/$]/.test(clean)) skillNames.add(clean);
        } else {
            const clean = cmd.name.replace(/^\//, '');
            if (clean && !/[\s/$]/.test(clean)) commandNames.add(clean);
        }
    }
    if (!skillNames.size) return raw;
    return raw.replace(/(^|[\s,.;!?()[\]{}<\u2000-\u206F\u3000-\u303F\uFF00-\uFFEF])\/([\p{L}\p{N}._:-]+)(?=$|[\s,.;:!?()[\]{}>\u2000-\u206F\u3000-\u303F\uFF00-\uFFEF])/gu, (match, lead, name, offset) => {
        if (!skillNames.has(name)) return match;
        // Built-in command wins over a same-named skill at prompt start.
        if (commandNames.has(name) && offset === 0 && lead === '') return match;
        return `${lead}$${name}`;
    });
}

let _defaultAcpHistoryCache = null;
const _liveAcpViews = new Set();
let _acpWipeChannel = null;
function ensureAcpWipeChannel() {
    if (_acpWipeChannel || typeof BroadcastChannel === 'undefined') return _acpWipeChannel;
    try {
        _acpWipeChannel = new BroadcastChannel('omt_acp_history_wipe');
        _acpWipeChannel.onmessage = (ev) => {
            if (ev && ev.data && ev.data.type === 'wipe_all') {
                AcpSessionView.disableAllCacheWritesAndClose(false).catch(() => {});
            }
        };
    } catch (_) {
        _acpWipeChannel = null;
    }
    return _acpWipeChannel;
}
function getDefaultAcpHistoryCache() {
    if (!_defaultAcpHistoryCache) {
        _defaultAcpHistoryCache = new AcpHistoryCache(globalThis.indexedDB, () => {
            AcpSessionView.disableAllCacheWritesAndClose(false).catch(() => {});
        });
    }
    return _defaultAcpHistoryCache;
}

export class AcpSessionView {
    static deleteCachedHistory(sessionId) {
        return getDefaultAcpHistoryCache().remove(sessionId);
    }

    static closeHistoryCache() {
        return _defaultAcpHistoryCache ? _defaultAcpHistoryCache.close() : Promise.resolve();
    }

    static async disableAllCacheWritesAndClose(broadcast = true) {
        if (broadcast) {
            try {
                const ch = ensureAcpWipeChannel();
                if (ch) ch.postMessage({ type: 'wipe_all' });
            } catch (_) {}
        }
        const waits = [];
        for (const view of _liveAcpViews) {
            try {
                const p = view.disableCacheWrites();
                if (p && typeof p.then === 'function') waits.push(p);
            } catch (_) {}
        }
        if (waits.length) await Promise.allSettled(waits);
        if (_defaultAcpHistoryCache) {
            await _defaultAcpHistoryCache.close();
        }
    }

    static setEnterModeAll(mode) {
        const normalized = mode === 'newline' ? 'newline' : 'send';
        for (const view of _liveAcpViews) {
            view._enterMode = normalized;
            view._syncActionButton();
        }
    }

    constructor(hostEl, options = {}) {
        _liveAcpViews.add(this);
        ensureAcpWipeChannel();
        this.hostEl = hostEl;
        this.doc = hostEl.ownerDocument || document;
        this.sessionId = options.sessionId || '';
        this._loginStorageKey = 'omt:login:' + this.sessionId;
        this.session = options.session || {};
        this._draftKey = options.draftKey;
        this._draftStore = options.draftStore === undefined ? getAcpDraftStore() : options.draftStore;
        this._draftAttachRev = 0;
        this._savedDraftAttachSig = '';
        this._onLiveState = options.onLiveState;
        this._savedDraft = '';
        this.keepAlive = Boolean(options.session?.keep_alive);
        this.autoRetryLimit = typeof options.session?.auto_retry_limit === 'number'
            ? options.session.auto_retry_limit
            : null;
        this.autoRetryStatus = null;
        this._retryCountdownTimer = null;
        this.canEditLastMessage = false;
        this.editLastMessageMode = '';
        this.editingLastMessage = null;
        this._editForkConfirmOpen = false;
        this.stateReason = '';
        this.sendCommand = options.sendCommand || (() => false);
        this.isFrozen = options.isFrozen || (() => false);
        this.openExternalUrl = options.openExternalUrl || null;
        this.openFilePath = options.openFilePath || null;
        this.listFiles = typeof options.listFiles === 'function' ? options.listFiles : null;
        this.openAgentResources = options.openAgentResources;
        this.openCodexHandoff = options.openCodexHandoff;
        this.openAddProvider = typeof options.openAddProvider === 'function' ? options.openAddProvider : null;
        this.openEditProvider = typeof options.openEditProvider === 'function' ? options.openEditProvider : null;
        this.openResetTerminal = typeof options.openResetTerminal === 'function' ? options.openResetTerminal : null;
        this.registerTaskPopup = options.registerTaskPopup;
        this.repairAdapter = options.repairAdapter || null;
        this.installAdapter = typeof options.installAdapter === 'function' ? options.installAdapter : null;

        this.onBrowseDir = typeof options.onBrowseDir === 'function' ? options.onBrowseDir : null;
        this.onCwdChanged = typeof options.onCwdChanged === 'function' ? options.onCwdChanged : null;
        this.onSessionNameChanged = typeof options.onSessionNameChanged === 'function' ? options.onSessionNameChanged : null;
        this.uploadAttachment = options.uploadAttachment || null;
        this.saveHistoryArchive = options.saveHistoryArchive || null;
        this.showToast = typeof options.showToast === 'function' ? options.showToast : null;
        this.onSelectionContextMenu = options.onSelectionContextMenu || null;
        this.onImageContextMenu = options.onImageContextMenu || null;
        this.onSubTermEvent = typeof options.onSubTermEvent === 'function' ? options.onSubTermEvent : null;
        this.onSendToSubTerm = typeof options.onSendToSubTerm === 'function' ? options.onSendToSubTerm : null;
        this.onAgentSelectionChange = typeof options.onAgentSelectionChange === 'function' ? options.onAgentSelectionChange : null;
        this.onSyncStalled = typeof options.onSyncStalled === 'function' ? options.onSyncStalled : null;
        this.registerPopupEscape = typeof options.registerPopupEscape === 'function'
            ? options.registerPopupEscape
            : (typeof options.registerTaskPopup === 'function' ? options.registerTaskPopup : null);
        this.copyText = options.copyText || null;
        this.isMobile = !!options.isMobile;
        this.t = options.t || ((key, varsOrFb) => (typeof varsOrFb === 'string' ? varsOrFb : key));

        this.lastSeq = 0;
        this.historyEpoch = '';
        this.inSnapshot = false;
        this.agentId = this.session.agent_id || '';
        this.agentName = this.session.agent_name || this.session.name || 'Agent';
        this.agentVersion = '';
        this.acpSessionId = this.session.acp_session_id || '';
        this.cwd = this.session.cwd || '';
        this.permissionMode = this.session.permission_mode
            || (this.session.yolo ? 'yolo' : 'ask');
        this.yolo = this.permissionMode === 'yolo';
        this.providerId = this.session.provider_id || '';
        this.availableProviders = Array.isArray(options.availableProviders)
            ? options.availableProviders.slice()
            : [];
        this.selectedModelId = '';
        this._historyCache = options.historyCache !== undefined
            ? options.historyCache
            : getDefaultAcpHistoryCache();
        this._history = new AcpHistoryReader(this.sessionId, this._historyCache, this.sendCommand, ACP_HISTORY_PAGE_SIZE,
            events => this._saveHistory(events, true));
        this._pageJob = null;
        this._pageError = false;
        this._prefetchBudget = 4;
        this._touchStartY = null;
        this._previousScrollTop = 0;
        this._cacheQueue = [];
        this._cacheWrites = new Set();
        this._cacheWriteTail = Promise.resolve();
        this._cacheWriteState = null;
        this._cacheDisabled = false;
        this._destroyed = false;
        this._cacheFlushTimer = null;
        this._cacheHydrated = false;
        this._cachePreviewIncomplete = false;
        this._cacheIssue = '';
        this._knownCacheMissing = [];
        this._knownCacheMissingDetails = [];
        this._pendingHistorySync = null;
        this._historySyncCounter = 0;
        this._syncWatchdogTimer = null;
        this._syncWatchdogAttempt = 0;
        this._snapshotStallTimer = null;
        this._snapshotStallCount = 0;
        this._transientProbeTimer = null;
        this._transientProbeAttempt = 0;
        this._syncingFromCachePreview = false;
        this._omtcCapabilitiesKnown = false;
        this._snapshotCache = null;
        this._unconfirmedHistory = false;
        this._ignoreSnapshot = false;
        this._archiveState = {};
        this._archiveExport = null;
        this._hydrationPromise = null;
        this._historyAttached = false;
        this._historyRecovering = false;
        this._preserveHistoryAnchor = false;
        this._snapshotExpectedSeq = 0;
        this._snapshotGapDetected = false;
        this._snapshotContinuesHistory = false;
        this.agentState = this.session.agent_state || 'starting';
        this.exitCode = this.agentState === 'exited' ? this.session.exit_code ?? null : null;
        this.startupPhase = this.agentState === 'starting' || this.agentState === 'resuming' ? 'connect' : 'ready';
        this.startupDetail = '';
        this.startupStartedAt = Date.now();
        this._startupTimer = null;
        this.modes = [];
        this.currentMode = '';
        this.modeConfigId = '';
        this._popup = null;
        this.configOptions = [];
        this.models = null; // { currentModelId, availableModels }
        this.usage = null; // { used, size, cost }
        this.subscriptionQuota = null;
        this._quotaRefreshing = false;
        this._quotaRefreshTimer = null;
        this._bankedResetBusy = false;
        this._bankedResetFeedback = null;
        this.promptCapabilities = null;
        this.commands = [];
        this.planEntries = [];
        this.planExpanded = false;
        this.activeGoal = null;
        this._goalRev = 0;
        this._activeTurnGoalRev = 0;
        this.goalMinimized = false;
        this.goalExpanded = false;
        this.goalEditing = false;
        this.goalConfirmingClear = false;
        this._goalDraft = '';
        this._clearedGoalUndo = null;
        this._goalUndoTimer = null;
        this._openSubmenuKey = '';
        this._submenuPinnedKey = '';
        this._submenuOpenedByHover = '';
        this._submenuCloseTimer = null;
        this._copyTooltipTimer = null;
        this._copyTooltipEl = null;
        this._enterMode = options.enterMode || getAcpEnterMode();
        this.cwdBrowserOpen = false;
        this.cwdBrowserLoading = false;
        this.cwdBrowserError = '';
        this.cwdBrowserPath = '';
        this.cwdBrowserParent = null;
        this.cwdBrowserEntries = [];
        this.cwdBrowserGen = 0;
        this.historyLoading = false;
        this.historyAppending = false;
        this.historyError = '';
        this.historyItems = [];
        this.historyNextCursor = null;
        this.historyFilterText = '';
        this.historyFilterCurCwd = false;
        this.historyActiveIdx = 0;
        this._autoAgentReloadedSids = new Set();
        this._autoAgentReloadInFlight = false;
        this._autoAgentReloadTimer = null;
        this.sessionCapabilities = { load: true, list: true, fork: false };
        this.composerFullscreen = false;
        this.pendingAttachments = []; // [{ id, kind, name, path, mime_type, data_b64, previewUrl, file, size }]
        this._attachPreviewModal = null;
        this._attachPreviewObjectUrl = null;
        this._attachPreviewReturnFocus = null;
        this._uploadingBatch = false;
        this._uploadBarState = null;
        this._sentInlinePreviews = new Map();
        this._queuedDrafts = new Map(); // client_req_id -> { text, attachments }
        this._inflightPromptDrafts = new Map(); // client_req_id -> { text, attachments, editingLast }
        this._sendingPrompt = null; // { reqId, text, sentAttachmentIds, isQueue, prevQueueLen, timer }
        this.queuedPrompts = []; // [{ queue_id, text, full_text, attachments, attachments_count, created_at_ms }]
        this.restartPromptState = null; // { targetMode, reason }
        this.reconnectState = null; // { status, message, countdownSec, onRetry }

        this.transcript = new AcpTranscript(this._tr.bind(this));
        this._messageRows = new WeakMap();
        this._auxItemRows = new WeakMap();
        this._foldGroupRows = new Map();
        this._workingSlotSig = '';
        this._planBarSig = '';
        this.expandedGroups = new Set(); // groupKey -> user expanded folded activity/tool chain
        this.foldPages = new Map(); // Only older pages are pinned. Otherwise follow the last page.
        this._unreadNewCount = 0;
        this._atDirCache = new Map(); // dirPath -> { ts, cwd, entries }
        this._atFetchTimer = null;
        this._atFetchSeq = 0;
        this._atSelectedIndex = 0;
        this._atMatches = [];
        this._atMatchRange = null;
        this._atParsed = null;
        this.questionStates = new Map(); // wizardKey -> { activeTab, answers, customText, submitted, expandedAfterSubmit }
        this.omtcCapabilities = { attachments: false, queue: false };
        this.autoFollow = true;
        this._composerComposing = false;
        this._slashSelectedIndex = 0;
        this._slashMatchRange = null;
        this._renderScheduled = false;
        this._resyncTimer = null;
        this._decoder = new TextDecoder();

        this._buildDom();
        if (this._savedDraft) this._autoResizeTextarea();
        this._renderHeader();
        this._renderEmptyState();
    }

    _tr(key, fallback, vars) {
        let out = '';
        try {
            out = vars ? this.t(key, vars) : this.t(key);
        } catch (_) {
            out = '';
        }
        if (!out || out === key) out = fallback;
        if (vars && typeof out === 'string') {
            for (const [k, v] of Object.entries(vars)) {
                out = out.replace(new RegExp(`\\{${k}\\}`, 'g'), String(v));
            }
        }
        return out;
    }

    setReconnectState(state) {
        if (state && !this._history.waiting) {
            this._pendingHistorySync = null;
            this._clearSyncWatchdog();
            this._clearSnapshotStallWatchdog();
            this._clearTransientStateProbe();
            this._syncWatchdogAttempt = 0;
            this._snapshotStallCount = 0;
            this._history.disconnect();
            this._ignoreSnapshot = false;
            this._discardIncompleteSnapshot();
            this._pageJob = null;
            this._pageError = false;
            this._historyRecovering = true;
            this.inSnapshot = false;
            this._scheduleCacheFlush(true);
            this._scheduleRender();
        }
        const changed = !!state !== !!this.reconnectState;
        this.reconnectState = state || null;
        if (changed) {
            this.streamStage.querySelectorAll('.acp-auth-guidance button').forEach(btn => {
                btn.disabled = !!state;
            });
            this._footerState = null;
            this._renderComposerFooter();
        }
        this._renderReconnectBar();
        if (!state) {
            this._autoResizeTextarea();
            if (this._pendingTextareaResize && typeof requestAnimationFrame === 'function') {
                requestAnimationFrame(() => {
                    if (!this._destroyed) this._autoResizeTextarea();
                });
            }
        }
        if (!state && this._historyAttached && (this.agentState === 'starting' || this.agentState === 'resuming')) {
            this._armTransientStateProbe();
        }
    }

    flushDraft() {
        if (!this.textarea || !this._draftKey || this._cacheDisabled) return;
        const draft = this.textarea.value;
        if (draft !== this._savedDraft) {
            try {
                if (draft) localStorage.setItem(this._draftKey, draft);
                else if (localStorage.getItem(this._draftKey) === this._savedDraft) localStorage.removeItem(this._draftKey);
                this._savedDraft = draft;
            } catch (_) { /* ignore */ }
        }
        this._persistDraftAttachments();
    }

    setDraftKey(nextKey) {
        const normalized = nextKey || null;
        if (normalized === this._draftKey) return;
        const currentText = this.textarea ? this.textarea.value : '';
        this._draftKey = normalized;
        if (!normalized) return;
        if (currentText) {
            // Preserve active in-progress text under the newly available/rotated key.
            try {
                localStorage.setItem(normalized, currentText);
                this._savedDraft = currentText;
            } catch (_) { /* ignore */ }
            this._persistDraftAttachments();
            return;
        }
        // Input is empty: restore any previously saved draft for this key.
        try {
            const restored = localStorage.getItem(normalized) || '';
            this._savedDraft = restored;
            if (restored && this.textarea) {
                this.textarea.value = restored;
                this._autoResizeTextarea();
                this._syncActionButton();
            }
        } catch (_) { /* ignore */ }
        void this._restoreDraftAttachments();
    }

    scrollToTop(smooth = true) {
        if (!this.streamWrap) return;
        this.streamStage.scrollIntoView?.({ block: 'nearest' });
        this.autoFollow = false;
        this._syncJumpBottomButton();
        try {
            if (smooth && typeof this.streamWrap.scrollTo === 'function') {
                this.streamWrap.scrollTo({ top: 0, behavior: 'smooth' });
            } else {
                this.streamWrap.scrollTop = 0;
            }
        } catch (_) {
            this.streamWrap.scrollTop = 0;
        }
    }

    scrollToBottom(smooth = true) {
        this.streamStage.scrollIntoView?.({ block: 'nearest' });
        this.autoFollow = true;
        this._unreadNewCount = 0;
        this._syncJumpBottomButton();
        this._scrollToBottom(smooth);
    }

    _syncJumpBottomButton() {
        if (!this.jumpBtn) return;
        if (this.autoFollow) {
            this._unreadNewCount = 0;
            this.jumpBtn.hidden = true;
            this.jumpBtn.classList.remove('has-unread');
            this.jumpBtn.textContent = this._tr('acp_jump_bottom', '↓ Latest');
            return;
        }
        this.jumpBtn.hidden = false;
        if (this._unreadNewCount > 0) {
            this.jumpBtn.classList.add('has-unread');
            this.jumpBtn.textContent = this._tr(
                'acp_jump_bottom_unread',
                '↓ Latest (+{n})',
                { n: this._unreadNewCount },
            );
        } else {
            this.jumpBtn.classList.remove('has-unread');
            this.jumpBtn.textContent = this._tr('acp_jump_bottom', '↓ Latest');
        }
    }

    _node(tag, className, text) {
        const node = this.doc.createElement(tag);
        if (tag === 'button') node.type = 'button';
        if (className) node.className = className;
        if (text != null) node.textContent = text;
        return node;
    }

    _bindPopup(panel, role, render, ...triggers) {
        panel.classList.add('acp-popup');
        panel.setAttribute('role', role);
        panel.hidden = true;
        for (const trigger of triggers) {
            trigger.setAttribute('aria-haspopup', role);
            trigger.setAttribute('aria-expanded', 'false');
            trigger.addEventListener('click', () => {
                const opening = panel.hidden;
                this._closePopup();
                if (!opening) return;
                this._popup = { panel, triggers, trigger };
                panel.hidden = false;
                for (const el of triggers) el.setAttribute('aria-expanded', 'true');
                render?.call(this);
                panel.scrollTop = 0;
                for (const type of ['click', 'focusin', 'keydown']) {
                    this.doc.addEventListener(type, this._handlePopupEvent, true);
                }
            });
        }
    }

    _handlePopupEvent = (ev) => {
        const { panel, trigger, triggers } = this._popup;
        if (ev.type !== 'keydown') {
            if (!panel.contains(ev.target) && !triggers.some(el => el.contains(ev.target))) this._closePopup();
        } else if (ev.key === 'Escape' && !ev.isComposing) {
            ev.preventDefault();
            ev.stopPropagation();
            this._closePopup();
            trigger.focus({ preventScroll: true });
        }
    };

    _closePopup() {
        if (!this._popup) return;
        const { panel, triggers } = this._popup;
        if (panel === this.cwdPopover) {
            this.cwdBrowserGen++;
            this.cwdBrowserLoading = false;
        }
        this._modelSizeObserver?.disconnect();
        this._modelSizeObserver = null;
        panel.hidden = true;
        this._openSubmenuKey = '';
        this._submenuPinnedKey = '';
        this._submenuOpenedByHover = '';
        if (this._submenuCloseTimer) {
            clearTimeout(this._submenuCloseTimer);
            this._submenuCloseTimer = null;
        }
        for (const el of triggers) el.setAttribute('aria-expanded', 'false');
        for (const type of ['click', 'focusin', 'keydown']) {
            this.doc.removeEventListener(type, this._handlePopupEvent, true);
        }
        this._popup = null;
    }

    async _copyWithFeedback(text, anchorEl, successMessage = null) {
        const value = String(text ?? '');
        if (!value) return;
        const win = this.doc.defaultView || (typeof window !== 'undefined' ? window : null);
        let ok = false;
        try {
            if (typeof this.copyText === 'function') {
                const res = await Promise.resolve(this.copyText(value));
                ok = res !== false;
            } else if (win?.navigator?.clipboard?.writeText) {
                await win.navigator.clipboard.writeText(value);
                ok = true;
            }
        } catch (_) {
            ok = false;
        }
        if (ok) {
            this._showCopyTooltip(anchorEl, successMessage);
        } else {
            this._showCopyTooltip(anchorEl, this._tr('copy_failed', 'Copy failed'), false);
        }
    }

    static async writeRichClipboard(doc, htmlStr, plainStr) {
        const win = doc.defaultView || (typeof window !== 'undefined' ? window : null);
        let ok = false;
        // 1. Modern Clipboard API with text/html + text/plain
        try {
            const ClipItem = win?.ClipboardItem || (typeof ClipboardItem === 'function' ? ClipboardItem : null);
            const BlobCtor = win?.Blob || (typeof Blob === 'function' ? Blob : null);
            if (htmlStr && win?.navigator?.clipboard?.write && ClipItem && BlobCtor) {
                const item = new ClipItem({
                    'text/html': new BlobCtor([htmlStr], { type: 'text/html' }),
                    'text/plain': new BlobCtor([plainStr || htmlStr], { type: 'text/plain' }),
                });
                await win.navigator.clipboard.write([item]);
                ok = true;
            }
        } catch (_) {
            ok = false;
        }
        // 2. Fallback via offscreen DOM selection + execCommand('copy') (Android WebView / WKWebView)
        if (!ok && htmlStr && doc?.body && typeof doc.createRange === 'function') {
            let probe = null;
            const sel = win?.getSelection?.();
            const savedRanges = [];
            try {
                if (sel) {
                    for (let i = 0; i < sel.rangeCount; i++) {
                        savedRanges.push(sel.getRangeAt(i).cloneRange());
                    }
                }
                probe = doc.createElement('div');
                probe.setAttribute('contenteditable', 'true');
                probe.style.cssText = 'position:fixed;left:-99999px;top:0;opacity:0;pointer-events:none;user-select:text;-webkit-user-select:text;';
                probe.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(htmlStr);
                doc.body.appendChild(probe);
                const range = doc.createRange();
                range.selectNodeContents(probe);
                if (sel) {
                    sel.removeAllRanges();
                    sel.addRange(range);
                }
                if (typeof doc.execCommand === 'function') {
                    ok = Boolean(doc.execCommand('copy'));
                }
            } catch (_) {
                ok = false;
            } finally {
                if (probe) probe.remove();
                if (sel) {
                    try {
                        sel.removeAllRanges();
                        for (const r of savedRanges) sel.addRange(r);
                    } catch (_) {}
                }
            }
        }
        return ok;
    }

    async _copyRichTextWithFeedback(html, plainText, anchorEl, successMessage = null) {
        const htmlStr = String(html ?? '');
        const plainStr = String(plainText ?? '');
        if (!htmlStr && !plainStr) return;
        const win = this.doc.defaultView || globalThis.window;
        let ok = await AcpSessionView.writeRichClipboard(this.doc, htmlStr, plainStr);
        // 3. Last-resort fallback to plain text copy
        if (!ok && plainStr) {
            try {
                if (typeof this.copyText === 'function') {
                    const res = await Promise.resolve(this.copyText(plainStr));
                    ok = res !== false;
                } else if (win?.navigator?.clipboard?.writeText) {
                    await win.navigator.clipboard.writeText(plainStr);
                    ok = true;
                }
            } catch (_) {
                ok = false;
            }
        }
        if (ok) {
            this._showCopyTooltip(anchorEl, successMessage || this._tr('acp_copied_rich_text', 'Copied rich text'));
        } else {
            this._showCopyTooltip(anchorEl, this._tr('copy_failed', 'Copy failed'), false);
        }
    }

    _bindActionButtonTooltip(btn, label) {
        if (!btn || !label) return;
        btn.title = label;
        btn.setAttribute('aria-label', label);
        let hoverTimer = null;
        let longPressTimer = null;
        let suppressedClick = false;
        const hideTip = () => {
            if (hoverTimer) {
                clearTimeout(hoverTimer);
                hoverTimer = null;
            }
            if (longPressTimer) {
                clearTimeout(longPressTimer);
                longPressTimer = null;
            }
            if (this._copyTooltipEl && !btn.classList.contains('is-copied')) {
                this._copyTooltipEl.remove();
                this._copyTooltipEl = null;
                if (this._copyTooltipTimer) {
                    clearTimeout(this._copyTooltipTimer);
                    this._copyTooltipTimer = null;
                }
            }
        };
        btn.addEventListener('mouseenter', () => {
            if (this.isMobile) return;
            hoverTimer = setTimeout(() => {
                hoverTimer = null;
                if (btn.isConnected && !btn.classList.contains('is-copied')) {
                    this._showCopyTooltip(btn, label, false);
                }
            }, 220);
        });
        btn.addEventListener('mouseleave', hideTip);
        btn.addEventListener('blur', hideTip);
        btn.addEventListener('pointerdown', (ev) => {
            if (ev.pointerType === 'mouse' && ev.button !== 0) return;
            suppressedClick = false;
            longPressTimer = setTimeout(() => {
                longPressTimer = null;
                suppressedClick = true;
                if (btn.isConnected) {
                    this._showCopyTooltip(btn, label, false);
                }
            }, 450);
        });
        const cancelLongPress = () => {
            if (longPressTimer) {
                clearTimeout(longPressTimer);
                longPressTimer = null;
            }
        };
        btn.addEventListener('pointerup', cancelLongPress);
        btn.addEventListener('pointercancel', cancelLongPress);
        btn.addEventListener('pointermove', cancelLongPress);
        btn._consumeLongPressClick = () => {
            if (!suppressedClick) return false;
            suppressedClick = false;
            return true;
        };
    }

    _messageBody(item, text) {
        const body = this._node('div', item.kind === 'assistant' ? 'acp-assistant-body' : 'acp-user-body');
        const render = () => renderSafeMarkdown(text, {
            doc: this.doc,
            openExternalUrl: this.openExternalUrl,
            openFilePath: this.openFilePath,
            copyText: this.copyText,
            sendToTerminal: this.onSendToSubTerm,
            t: (k, fb) => this._tr(k, fb),
        });
        const raw = () => item.showSource ?? (item.kind === 'user');
        const update = () => {
            body.classList.toggle('acp-md-source', raw());
            body.replaceChildren(raw() ? text : render());
        };
        update();
        const toggle = this._node('button', 'acp-copy-btn acp-bubble-copy-btn acp-toggle-markdown');
        toggle.type = 'button';
        const refresh = () => {
            const label = raw() ? this._tr('acp_show_rendered', 'Show rendered Markdown')
                : this._tr('acp_show_source', 'Show Markdown source');
            toggle.title = label;
            toggle.setAttribute('aria-label', label);
            toggle.replaceChildren(makeSvgIcon(this.doc, '0 0 24 24', raw() ? [
                { d: 'M2 12s4-7 10-7 10 7 10 7-4 7-10 7-10-7-10-7Z' },
                { tag: 'circle', cx: '12', cy: '12', r: '3' },
            ] : [{ d: 'M7 6 1 12l6 6M17 6l6 6-6 6M14 3l-4 18' }], 14));
        };
        refresh();
        toggle.addEventListener('click', ev => {
            ev.stopPropagation();
            this._withHistoryAnchor(() => {
                item.showSource = !raw();
                update();
                refresh();
            });
        });
        const getHtml = () => {
            if (!raw()) return this._extractCleanRichHtml(body);
            if (item.kind === 'user') return this._plainTextToRichHtml(text);
            const formatted = this._node('div', '');
            formatted.appendChild(render());
            return this._extractCleanRichHtml(formatted);
        };
        return { body, toggle, getHtml };
    }

    _makeBubbleCopyActions({ getHtml, getPlain, onEdit = null, toggle = null }) {
        const group = this._node('div', 'acp-bubble-copy-actions');
        if (typeof onEdit === 'function') {
            const editLabel = this._tr('acp_edit_last_msg', 'Edit & resend last message');
            const editBtn = this._node('button', 'acp-copy-btn acp-bubble-copy-btn acp-bubble-edit-btn');
            editBtn.type = 'button';
            editBtn.dataset.actionMode = 'edit-last';
            editBtn.appendChild(makeEditPencilIconSvg(this.doc, 13));
            this._bindActionButtonTooltip(editBtn, editLabel);
            editBtn.addEventListener('click', (ev) => {
                ev.preventDefault();
                ev.stopPropagation();
                if (editBtn._consumeLongPressClick?.()) return;
                onEdit();
            });
            group.appendChild(editBtn);
        }

        const richLabel = this._tr('acp_copy_rich_text', 'Copy rich text (Word / formatted)');
        const richBtn = this._node('button', 'acp-copy-btn acp-bubble-copy-btn acp-bubble-copy-rich');
        richBtn.type = 'button';
        richBtn.dataset.copyMode = 'rich';
        richBtn.appendChild(makeCopyRichTextIconSvg(this.doc, 13));
        this._bindActionButtonTooltip(richBtn, richLabel);
        richBtn.addEventListener('click', (ev) => {
            ev.preventDefault();
            ev.stopPropagation();
            if (richBtn._consumeLongPressClick?.()) return;
            const html = typeof getHtml === 'function' ? getHtml() : getHtml;
            const plain = typeof getPlain === 'function' ? getPlain() : getPlain;
            void this._copyRichTextWithFeedback(
                html,
                plain,
                richBtn,
                this._tr('acp_copied_rich_text', 'Copied rich text'),
            );
        });

        const plainLabel = this._tr('acp_copy_plain_text', 'Copy plain text (Markdown)');
        const plainBtn = this._node('button', 'acp-copy-btn acp-bubble-copy-btn acp-bubble-copy-plain');
        plainBtn.type = 'button';
        plainBtn.dataset.copyMode = 'plain';
        plainBtn.appendChild(makeCopyPlainTextIconSvg(this.doc, 13));
        this._bindActionButtonTooltip(plainBtn, plainLabel);
        plainBtn.addEventListener('click', (ev) => {
            ev.preventDefault();
            ev.stopPropagation();
            if (plainBtn._consumeLongPressClick?.()) return;
            const plain = typeof getPlain === 'function' ? getPlain() : getPlain;
            void this._copyWithFeedback(
                plain,
                plainBtn,
                this._tr('acp_copied_plain_text', 'Copied plain text'),
            );
        });

        if (toggle) group.appendChild(toggle);
        group.append(richBtn, plainBtn);
        return group;
    }

    _extractCleanRichHtml(containerEl) {
        if (!containerEl) return '';
        const clone = containerEl.cloneNode(true);
        for (const el of clone.querySelectorAll('.acp-code-copy-btn, .acp-code-send-btn, .acp-copy-btn, .acp-bubble-copy-actions')) {
            el.remove();
        }
        return clone.innerHTML;
    }

    _plainTextToRichHtml(text) {
        const s = String(text ?? '');
        if (!s) return '';
        const esc = (v) => v
            .replace(/&/g, '&amp;')
            .replace(/</g, '&lt;')
            .replace(/>/g, '&gt;');
        return s.split(/\n{2,}/).map((para) => `<p>${esc(para).replace(/\n/g, '<br>')}</p>`).join('');
    }

    _showCopyTooltip(anchorEl, message = null, markCopied = true) {
        if (!anchorEl) return;
        const tipText = message || this._tr('copied_to_clipboard', 'Copied to clipboard');
        if (this._copyTooltipTimer) {
            clearTimeout(this._copyTooltipTimer);
            this._copyTooltipTimer = null;
        }
        if (this._copyTooltipEl) {
            this._copyTooltipEl.remove();
            this._copyTooltipEl = null;
        }
        const tip = this._node('div', 'acp-copy-tooltip', tipText);
        tip.setAttribute('role', 'status');
        tip.setAttribute('aria-live', 'polite');
        const host = this.root || this.doc.body;
        host.appendChild(tip);
        this._copyTooltipEl = tip;
        try {
            const rect = anchorEl.getBoundingClientRect();
            const tipW = tip.offsetWidth || 120;
            const tipH = tip.offsetHeight || 26;
            const vw = (typeof window !== 'undefined' && window.innerWidth) || (host.getBoundingClientRect().width) || 320;
            const rawLeft = rect.left + rect.width / 2 - tipW / 2;
            const maxLeft = Math.max(8, vw - tipW - 8);
            const rawTop = rect.top - tipH - 6;
            tip.style.left = `${Math.round(Math.max(8, Math.min(rawLeft, maxLeft)))}px`;
            tip.style.top = `${Math.round(rawTop >= 8 ? rawTop : rect.bottom + 6)}px`;
        } catch (_) {}
        const prevSvg = markCopied ? anchorEl.firstChild : null;
        if (markCopied) {
            anchorEl.classList.add('is-copied');
            const checkSvg = makeCheckIconSvg(this.doc, Number(prevSvg?.getAttribute?.('width')) || 13);
            if (prevSvg) anchorEl.replaceChildren(checkSvg);
        }
        this._copyTooltipTimer = setTimeout(() => {
            this._copyTooltipTimer = null;
            if (this._copyTooltipEl === tip) {
                tip.remove();
                this._copyTooltipEl = null;
            }
            anchorEl.classList.remove('is-copied');
            if (prevSvg && anchorEl.isConnected) anchorEl.replaceChildren(prevSvg);
        }, 1600);
    }

    _makeCopyButton(getText, { label, className = 'acp-copy-btn', size = 13 } = {}) {
        const title = label || this._tr('copy', 'Copy');
        const btn = this._node('button', className);
        btn.title = title;
        btn.setAttribute('aria-label', title);
        btn.appendChild(makeCopyIconSvg(this.doc, size));
        btn.addEventListener('click', (ev) => {
            ev.preventDefault();
            ev.stopPropagation();
            const value = typeof getText === 'function' ? getText() : getText;
            this._copyWithFeedback(value, btn);
        });
        return btn;
    }

    _buildDom() {
        const d = this.doc;
        this.hostEl.classList.add('omt-acp-session-host');
        this.hostEl.textContent = '';

        this.root = this._node('div', 'acp-view' + (this.isMobile ? ' is-mobile' : ''));
        this.header = this._node('div', 'acp-header');
        this.headerLeft = this._node('div', 'acp-header-left');
        this.agentWrap = this._node('div', 'acp-agent-wrap');
        this.agentLogoBtn = this._node('button', 'acp-agent-logo-btn');
        this.agentLogoIcon = this._node('span', 'acp-agent-logo-icon');
        this.agentBadge = this._node('span', 'acp-agent-badge');
        this.agentLogoBtn.append(this.agentLogoIcon, this.agentBadge);
        this.agentInfoCard = this._node('div', 'acp-agent-info-card');
        this._bindPopup(this.agentInfoCard, 'dialog', this._renderHeader, this.agentLogoBtn);
        this.agentWrap.append(this.agentLogoBtn, this.agentInfoCard);
        this.versionEl = this._node('span', 'acp-agent-version');
        this.cwdWrap = this._node('div', 'acp-cwd-wrap');
        this.cwdEl = this._node('button', 'acp-cwd-chip is-interactive');
        this.cwdPopover = this._node('div', 'acp-cwd-popover');
        this._bindPopup(this.cwdPopover, 'dialog', () => {
            this.cwdInput.value = this.cwd || '';
            this.cwdBrowserOpen = false;
            this.cwdBrowserError = '';
            this._renderCwdPopover();
            setTimeout(() => this.cwdInput?.focus?.({ preventScroll: true }), 0);
        }, this.cwdEl);
        const cwdHead = this._node('div', 'acp-popover-head');
        this.cwdPopTitle = this._node('span', 'acp-popover-title');
        const closeCwd = this._node('button', 'acp-cwd-close');
        closeCwd.title = this._tr('close', 'Close');
        closeCwd.setAttribute('aria-label', closeCwd.title);
        closeCwd.append(makeSvgIcon(d, '0 0 24 24', [{ d: 'M6 6l12 12M18 6L6 18' }], 16));
        closeCwd.onclick = () => this._closePopup();
        cwdHead.append(this.cwdPopTitle, closeCwd);
        this.cwdBusyNote = this._node('div', 'acp-provider-busy-note');
        this.cwdBusyNote.hidden = true;
        const cwdRow = this._node('div', 'acp-cwd-input-row');
        this.cwdInput = d.createElement('input');
        this.cwdInput.type = 'text';
        this.cwdInput.className = 'acp-cwd-input';
        this.cwdInput.addEventListener('input', () => {
            if (!this.cwdBrowserOpen) return;
            this.cwdBrowserGen++;
            this.cwdBrowserLoading = this.cwdBrowserOpen = false;
            this._renderCwdPopover();
        });
        this.cwdInput.addEventListener('keydown', (ev) => {
            if (ev.key === 'Enter') {
                ev.preventDefault();
                this._submitCwdChange();
            }
        });
        this.cwdBrowseBtn = this._node('button', 'acp-popover-btn');
        this.cwdBrowseBtn.addEventListener('click', () => {
            this.cwdBrowserOpen = !this.cwdBrowserOpen;
            if (!this.cwdBrowserOpen) {
                this.cwdBrowserGen++;
                this.cwdBrowserLoading = false;
            }
            this._renderCwdPopover();
            if (this.cwdBrowserOpen) {
                void this._loadCwdBrowser(this.cwdInput.value.trim() || this.cwd || '');
            }
        });
        this.cwdApplyBtn = this._node('button', 'acp-popover-btn is-primary');
        this.cwdApplyBtn.addEventListener('click', () => this._submitCwdChange());
        cwdRow.append(this.cwdInput, this.cwdBrowseBtn, this.cwdApplyBtn);
        this.cwdBrowserBox = this._node('div', 'acp-cwd-browser');
        this.cwdBrowserBox.hidden = true;
        const cwdBrowserBar = this._node('div', 'acp-cwd-browser-bar');
        this.cwdBrowserUpBtn = this._node('button', 'acp-popover-btn acp-cwd-up-btn', '↑');
        this.cwdBrowserUpBtn.title = this._tr('cwd_browser_up', 'Up');
        this.cwdBrowserUpBtn.setAttribute('aria-label', this.cwdBrowserUpBtn.title);
        this.cwdBrowserUpBtn.addEventListener('click', () => {
            if (this.cwdBrowserParent) void this._loadCwdBrowser(this.cwdBrowserParent);
        });
        this.cwdBrowserPathEl = this._node('span', 'acp-cwd-browser-path');
        cwdBrowserBar.append(this.cwdBrowserUpBtn, this.cwdBrowserPathEl);
        this.cwdBrowserStatus = this._node('div', 'acp-popover-status');
        this.cwdBrowserStatus.hidden = true;
        this.cwdBrowserList = this._node('div', 'acp-cwd-browser-list');
        this.cwdBrowserBox.append(cwdBrowserBar, this.cwdBrowserStatus, this.cwdBrowserList);
        this.cwdPopover.append(cwdHead, this.cwdBusyNote, cwdRow, this.cwdBrowserBox);
        this.cwdWrap.append(this.cwdEl, this.cwdPopover);

        this.providerBadge = this._node('button', 'acp-provider-badge');
        this.headerLeft.append(this.agentWrap, this.versionEl, this.cwdWrap, this.providerBadge);

        this.headerRight = this._node('div', 'acp-header-right');
        this.newSessionWrap = this._node('div', 'acp-new-session-wrap');
        this.newSessionBtn = this._node('button', 'acp-new-session-btn', '+');
        this.newSessionBtn.type = 'button';
        this.newSessionPopover = this._node('div', 'acp-new-session-popover acp-popup');
        this.newSessionPopover.hidden = true;
        this.newSessionPopover.setAttribute('role', 'dialog');
        this.newSessionBtn.addEventListener('click', (ev) => {
            if (this._newSessionRequest) return;
            if (!this._canStartNewSession()) {
                ev.stopPropagation();
                this._toggleNewSessionBlockedPopover();
                return;
            }
            this._closePopup();
            const pending = setTimeout(() => this._finishNewSessionRequest(pending), 15000);
            this._newSessionRequest = pending;
            this.newSessionBtn.disabled = true;
            this._syncActionButton();
            Promise.resolve(this.sendCommand({ op: 'new_session' })).catch(() => false).then(ok => {
                if (ok === false) this._finishNewSessionRequest(pending);
            });
        });
        this.newSessionWrap.append(this.newSessionBtn, this.newSessionPopover);
        this.historyWrap = this._node('div', 'acp-history-wrap');
        this.historyBtn = this._node('button', 'acp-history-btn');
        this.historyPopover = this._node('div', 'acp-history-popover');
        this._bindPopup(this.historyPopover, 'dialog', () => {
            this.historyActiveIdx = 0;
            this._requestHistorySessions({ append: false });
            setTimeout(() => this.historyFilterInput?.focus?.({ preventScroll: true }), 0);
        }, this.historyBtn);
        const histHead = this._node('div', 'acp-popover-head');
        this.historyTitleEl = this._node('span', 'acp-popover-title');
        const histHeadBtns = this._node('div', 'acp-popover-head-btns');
        this.historyCwdToggleBtn = this._node('button', 'acp-popover-chip-btn');
        this.historyCwdToggleBtn.addEventListener('click', () => {
            this.historyFilterCurCwd = !this.historyFilterCurCwd;
            this._requestHistorySessions({ append: false });
        });
        this.historyRefreshBtn = this._node('button', 'acp-popover-btn');
        this.historyRefreshBtn.addEventListener('click', () => {
            this._requestHistorySessions({ append: false });
        });
        histHeadBtns.append(this.historyCwdToggleBtn, this.historyRefreshBtn);
        histHead.append(this.historyTitleEl, histHeadBtns);
        this.historyBusyNote = this._node('div', 'acp-provider-busy-note');
        this.historyBusyNote.hidden = true;
        const histSearchRow = this._node('div', 'acp-history-search-row');
        this.historyFilterInput = d.createElement('input');
        this.historyFilterInput.type = 'text';
        this.historyFilterInput.className = 'acp-history-filter-input';
        this.historyFilterInput.addEventListener('input', () => {
            this.historyFilterText = this.historyFilterInput.value || '';
            this.historyActiveIdx = 0;
            this._renderHistoryPopover();
        });
        this.historyFilterInput.addEventListener('keydown', (ev) => {
            const list = this._filteredHistoryItems();
            if ((ev.key === 'ArrowDown' || ev.key === 'ArrowUp') && list.length) {
                ev.preventDefault();
                const step = ev.key === 'ArrowDown' ? 1 : -1;
                this.historyActiveIdx = (this.historyActiveIdx + step + list.length) % list.length;
                this._renderHistoryPopover();
                this.historyListEl.querySelector('.is-focused')?.scrollIntoView?.({ block: 'nearest' });
            } else if (ev.key === 'Enter') {
                ev.preventDefault();
                const picked = list[this.historyActiveIdx] || list[0];
                if (picked) {
                    if (picked.session_id !== this.acpSessionId) {
                        this._triggerLoadExternalSession(
                            picked.session_id,
                            picked.cwd || '',
                            false,
                            this._sanitizeHistoricalSessionTitle(picked.title),
                        );
                    }
                } else {
                    const sid = String(this.historyFilterText || '').trim();
                    if (sid) this._triggerLoadExternalSession(sid, '', false);
                }
            }
        });
        histSearchRow.appendChild(this.historyFilterInput);
        this.historyStatusEl = this._node('div', 'acp-popover-status');
        this.historyStatusEl.hidden = true;
        this.historyListEl = this._node('div', 'acp-history-list');
        this.historyListEl.setAttribute('role', 'listbox');
        const histFoot = this._node('div', 'acp-history-foot');
        this.historyMoreBtn = this._node('button', 'acp-popover-btn');
        this.historyMoreBtn.hidden = true;
        this.historyMoreBtn.addEventListener('click', () => {
            if (this.historyNextCursor && !this.historyLoading) {
                this._requestHistorySessions({ append: true });
            }
        });
        this.historyManualBtn = this._node('button', 'acp-popover-btn is-primary');
        this.historyManualBtn.hidden = true;
        this.historyManualBtn.addEventListener('click', () => {
            const sid = String(this.historyFilterText || '').trim();
            if (sid) this._triggerLoadExternalSession(sid, '', false);
        });
        histFoot.append(this.historyMoreBtn, this.historyManualBtn);
        this.historyPopover.append(
            histHead,
            this.historyBusyNote,
            histSearchRow,
            this.historyStatusEl,
            this.historyListEl,
            histFoot,
        );
        this.historyWrap.append(this.historyBtn, this.historyPopover);

        this.permPicker = this._node('div', 'acp-perm-picker');
        this.yoloBadge = this._node('button', 'acp-perm-badge acp-yolo-badge acp-mode-btn');
        this.permMenu = this._node('div', 'acp-mode-menu acp-perm-menu');
        this._bindPopup(this.permMenu, 'menu', this._renderMenu, this.yoloBadge);
        this.permPicker.append(this.yoloBadge, this.permMenu);

        this.keepAliveBtn = this._node('button', 'acp-keep-alive-btn');
        this.keepAliveBtn.addEventListener('click', () => {
            const next = !this.keepAlive;
            this.keepAlive = next;
            this._renderHeader();
            void this.sendCommand({ op: 'set_keep_alive', keep_alive: next });
            this._showCopyTooltip(
                this.keepAliveBtn,
                next
                    ? this._tr('acp_keep_alive_enabled_toast', 'Session pinned (exempt from auto-sleep)')
                    : this._tr('acp_keep_alive_disabled_toast', 'Session unpinned (auto-sleep re-enabled)'),
                false,
            );
        });

        this.backgroundTasks = [];
        this.statusPill = this._node('button', 'acp-status-pill');
        this.statusPill.type = 'button';
        this.statusPill.onclick = () => this._openTasks(true);
        const read = this._node('button', 'acp-read-only');
        read.title = this._tr('acp_read_only', 'Read conversation');
        read.setAttribute('aria-label', read.title);
        read.prepend(makeSvgIcon(this.doc, '0 0 24 24', [
            { d: 'M3 9V3h6M15 3h6v6M21 15v6h-6M9 21H3v-6' },
        ], 18));
        read.onclick = () => this._setReading(true);
        this.headerRight.append(this.newSessionWrap, this.historyWrap, this.permPicker, this.keepAliveBtn, this.statusPill, read);
        this.header.append(this.headerLeft, this.headerRight);

        // Non-blocking Reconnect Banner
        this.reconnectBar = this._node('div', 'acp-reconnect-bar');
        this.reconnectBar.hidden = true;
        this.reconnectRow = this._node('div', 'acp-reconnect-row');
        this.reconnectBar.appendChild(this.reconnectRow);

        // Restart-and-continue confirmation banner (when live mode switch needs restart)
        this.restartBar = this._node('div', 'acp-restart-bar');
        this.restartBar.hidden = true;
        this.legacyAdapterBar = this._node('div', 'acp-restart-bar acp-legacy-adapter-bar');
        this.legacyAdapterBar.hidden = true;
        this.loginPanel = this._node('div', 'acp-restart-bar acp-login-panel');
        this.loginPanel.hidden = true;

        // Sticky plan strip
        this.planBar = this._node('div', 'acp-plan-bar');
        this.planBar.hidden = true;

        this.cacheNotice = this._node('div', 'acp-system-banner acp-history-cache-notice');
        this.cacheNotice.hidden = true;
        this.cacheNotice.setAttribute('role', 'status');

        // Scrollable stream stage (hosts jumpBtn cleanly inside viewport!)
        this.streamStage = this._node('div', 'acp-stream-stage');
        this.streamWrap = this._node('div', 'acp-stream-wrap');
        this.stream = this._node('div', 'acp-stream');
        this.historyFloorNote = this._node('div', 'acp-history-floor-note');
        this.historyFloorNote.hidden = true;
        this.historyMore = this._node('button', 'acp-history-more');
        this.historyMore.hidden = true;
        this.historyMore.addEventListener('click', () => this._loadOlder(true));
        this.streamWrap.append(this.historyFloorNote, this.historyMore, this.stream);
        this.streamWrap.addEventListener('scroll', () => {
            const { scrollHeight, scrollTop, clientHeight } = this.streamWrap;
            this.autoFollow = scrollHeight - scrollTop - clientHeight < 48;
            if (this.autoFollow) this._unreadNewCount = 0;
            this._syncJumpBottomButton();
            if (scrollTop <= 48 || scrollTop < this._previousScrollTop) {
                this._maybeLoadOlderFromTop(false);
            }
            this._previousScrollTop = scrollTop;
        });
        this.streamWrap.addEventListener('wheel', (ev) => {
            if (ev.deltaY < 0 && this.streamWrap.scrollTop <= 48) {
                this._maybeLoadOlderFromTop(true);
            }
        }, { passive: true });
        this._pointLongPressTimer = null;
        this._pointLongPressOpenedAt = 0;
        this._suppressPointClickUntil = 0;
        const cancelPointLongPress = () => {
            if (this._pointLongPressTimer) {
                clearTimeout(this._pointLongPressTimer);
                this._pointLongPressTimer = null;
            }
        };
        const openStreamContextMenu = (target, clientX, clientY, { desktop, fromLongPress = false } = {}) => {
            if (typeof this.onSelectionContextMenu !== 'function') return false;
            const win = this.doc.defaultView || (typeof window !== 'undefined' ? window : null);
            const sel = win?.getSelection?.();
            const selText = sel ? String(sel.toString() || '').trim() : '';
            const anchorIn = Boolean(sel?.anchorNode && this.streamWrap.contains(sel.anchorNode));
            const focusIn = Boolean(sel?.focusNode && this.streamWrap.contains(sel.focusNode));
            let useSelection = Boolean(selText && (anchorIn || focusIn));
            let selectionRect = null;
            if (useSelection && sel.rangeCount > 0) {
                const range = sel.getRangeAt(0);
                const r = range.getBoundingClientRect?.();
                if (r && (r.width > 0 || r.height > 0)) {
                    selectionRect = { top: r.top, bottom: r.bottom, left: r.left, right: r.right };
                    const clickedLink = (target?.nodeType === 1 ? target : target?.parentElement)?.closest?.('a, [data-file-path]');
                    if (clickedLink && this.streamWrap.contains(clickedLink)
                        && typeof range.intersectsNode === 'function'
                        && !range.intersectsNode(clickedLink)) {
                        useSelection = false;
                    }
                }
            }
            if (useSelection) {
                const ctx = extractAcpSelectionContext(sel, this.streamWrap);
                this.onSelectionContextMenu(selText, clientX, clientY, {
                    desktop,
                    selectionRect,
                    expandedText: ctx.expandedText,
                    lineText: ctx.lineText,
                    overlappingUrls: ctx.overlappingUrls,
                    fileCandidates: ctx.fileCandidates,
                    linkHref: ctx.linkHref,
                    linkFilePath: ctx.linkFilePath,
                    linkFileLine: ctx.linkFileLine,
                    linkFileEndLine: ctx.linkFileEndLine,
                });
                return true;
            }
            const pointCtx = extractAcpPointContext(target, clientX, clientY, this.streamWrap);
            if (!pointCtx) return false;
            if (fromLongPress) this._pointLongPressOpenedAt = Date.now();
            this.onSelectionContextMenu(pointCtx.text, clientX, clientY, {
                desktop,
                selectionRect: pointCtx.hitRect,
                expandedText: pointCtx.expandedText,
                lineText: pointCtx.lineText,
                overlappingUrls: pointCtx.overlappingUrls,
                fileCandidates: pointCtx.fileCandidates,
                linkHref: pointCtx.linkHref,
                linkFilePath: pointCtx.linkFilePath,
                linkFileLine: pointCtx.linkFileLine,
                linkFileEndLine: pointCtx.linkFileEndLine,
                fromPoint: true,
            });
            return true;
        };
        this.streamWrap.addEventListener('touchstart', (ev) => {
            const touch = ev.touches?.[0];
            this._touchStartY = touch?.clientY ?? null;
            this._touchStartX = touch?.clientX ?? null;
            cancelPointLongPress();
            if (!touch || ev.touches.length !== 1 || typeof this.onSelectionContextMenu !== 'function') return;
            const targetEl = ev.target?.nodeType === 1 ? ev.target : ev.target?.parentElement;
            if (targetEl?.closest?.('input, textarea, select, .acp-copy-btn, .acp-bubble-copy-btn')) return;
            // Only arm long-press when the touched point is a link or file path so
            // native OS text selection handles on normal prose remain untouched.
            if (!extractAcpPointContext(ev.target, touch.clientX, touch.clientY, this.streamWrap)) return;
            const startTarget = ev.target;
            const startX = touch.clientX;
            const startY = touch.clientY;
            this._pointLongPressTimer = setTimeout(() => {
                this._pointLongPressTimer = null;
                if (this._destroyed) return;
                if (openStreamContextMenu(startTarget, startX, startY, { desktop: false, fromLongPress: true })) {
                    this._suppressPointClickUntil = Date.now() + 800;
                }
            }, 500);
        }, { passive: true });
        this.streamWrap.addEventListener('touchmove', (ev) => {
            const touch = ev.touches?.[0];
            const y = touch?.clientY;
            const x = touch?.clientX;
            if (this._pointLongPressTimer && typeof x === 'number' && typeof y === 'number'
                && typeof this._touchStartX === 'number' && typeof this._touchStartY === 'number'
                && Math.hypot(x - this._touchStartX, y - this._touchStartY) > 10) {
                cancelPointLongPress();
            }
            if (typeof y === 'number' && typeof this._touchStartY === 'number'
                && y - this._touchStartY > 24 && this.streamWrap.scrollTop <= 8) {
                this._maybeLoadOlderFromTop(true);
            }
        }, { passive: true });
        this.streamWrap.addEventListener('touchend', cancelPointLongPress, { passive: true });
        this.streamWrap.addEventListener('touchcancel', cancelPointLongPress, { passive: true });
        this.streamWrap.addEventListener('click', (ev) => {
            if (Date.now() < this._suppressPointClickUntil) {
                ev.preventDefault();
                ev.stopPropagation();
            }
        }, true);
        this.streamWrap.addEventListener('contextmenu', (ev) => {
            cancelPointLongPress();
            if (Date.now() - this._pointLongPressOpenedAt < 450) {
                ev.preventDefault();
                ev.stopPropagation();
                return;
            }
            if (openStreamContextMenu(ev.target, ev.clientX, ev.clientY, { desktop: !this.isMobile })) {
                ev.preventDefault();
                ev.stopPropagation();
            }
        });

        this.jumpBtn = this._node('button', 'acp-jump-bottom-btn', this._tr('acp_jump_bottom', '↓ Latest'));
        this.jumpBtn.hidden = true;
        this.jumpBtn.addEventListener('click', () => this.scrollToBottom(true));
        this.restoreControls = this._node('button', 'acp-restore-controls');
        this.restoreControls.title = this._tr('acp_restore_controls', 'Show session controls');
        this.restoreControls.setAttribute('aria-label', this.restoreControls.title);
        this.restoreControls.append(makeSvgIcon(this.doc, '0 0 24 24', [
            { d: 'M3 9h6V3M15 3v6h6M21 15h-6v6M9 21v-6H3' },
        ], 18));
        this.restoreControls.onclick = () => this._setReading(false);
        this.workingSlot = this._node('div', 'acp-working-slot');
        this.streamStage.append(this.streamWrap, this.jumpBtn, this.restoreControls, this.workingSlot);

        // Sticky pending permission alert bar
        this.permTray = this._node('div', 'acp-perm-tray');
        this.permTray.hidden = true;

        // Queued prompts strip
        this.queueBar = this._node('div', 'acp-queue-bar');
        this.queueBar.hidden = true;

        // Active /goal block (displayed right above composer input)
        this.goalBar = this._node('div', 'acp-goal-bar');
        this.goalBar.hidden = true;

        // Attachment upload progress block (displayed above composer input while sending)
        this.uploadBar = this._node('div', 'acp-upload-bar');
        this.uploadBar.hidden = true;

        // Auto-retry backoff bar (displayed above composer while waiting for auto-retry)
        this.retryBar = this._node('div', 'acp-retry-bar');
        this.retryBar.hidden = true;

        // Exited session recovery bar (resume or fork historical Agent session in place)
        this.exitedBar = this._node('div', 'acp-exited-bar');
        this.exitedBar.hidden = true;

        // Edit-last-message indicator bar (displayed above composer while editing previous message)
        this.editLastBar = this._node('div', 'acp-edit-last-bar');
        this.editLastBar.hidden = true;

        // Slash command autocomplete popup
        this.slashPopup = this._node('div', 'acp-slash-popup');
        this.slashPopup.hidden = true;

        // @ file mention autocomplete popup
        this.atPopup = this._node('div', 'acp-slash-popup acp-at-popup');
        this.atPopup.hidden = true;

        // Composer
        this.composer = this._node('div', 'acp-composer');
        this.composerFsHeader = this._node('div', 'acp-composer-fs-header');
        this.composerFsHeader.hidden = true;
        const fsTitle = this._node('span', 'acp-composer-fs-title');
        fsTitle.textContent = this._tr('acp_composer_fullscreen_title', 'Edit prompt');
        this.composerFsCloseBtn = this._node('button', 'acp-composer-fs-close');
        this.composerFsCloseBtn.textContent = this._tr('acp_composer_exit_fullscreen', 'Exit fullscreen');
        this.composerFsCloseBtn.addEventListener('click', () => this._setComposerFullscreen(false));
        this.composerFsHeader.append(fsTitle, this.composerFsCloseBtn);

        this.composerInner = this._node('div', 'acp-composer-box');

        // Attachment preview chips inside composer
        this.attachPreview = this._node('div', 'acp-attach-preview');
        this.attachPreview.hidden = true;

        // Hidden file & camera inputs
        this.fileInput = d.createElement('input');
        this.fileInput.type = 'file';
        this.fileInput.multiple = true;
        this.fileInput.hidden = true;
        this.fileInput.addEventListener('change', () => {
            if (this.fileInput.files?.length) {
                void this._handlePickedFiles(Array.from(this.fileInput.files));
            }
            this.fileInput.value = '';
        });
        this.cameraInput = d.createElement('input');
        this.cameraInput.type = 'file';
        this.cameraInput.accept = 'image/*';
        this.cameraInput.setAttribute('capture', 'environment');
        this.cameraInput.hidden = true;
        this.cameraInput.addEventListener('change', () => {
            if (this.cameraInput.files?.length) {
                void this._handlePickedFiles(Array.from(this.cameraInput.files));
            }
            this.cameraInput.value = '';
        });

        this.textarea = this._node('textarea', 'acp-composer-input');
        this.textarea.rows = 2;
        if (this._draftKey) {
            try {
                this._savedDraft = localStorage.getItem(this._draftKey) || '';
                this.textarea.value = this._savedDraft;
            } catch (_) { /* Storage may be disabled. */ }
            void this._restoreDraftAttachments();
        }
        this._setComposerAgent(this.agentId);
        this.textarea.addEventListener('compositionstart', () => {
            this._composerComposing = true;
            this.slashPopup.hidden = true;
            this._hideAtPopup();
            this._syncActionButton();
        });
        this.textarea.addEventListener('compositionend', () => {
            this._composerComposing = false;
            this._autoResizeTextarea({ keepCaretVisible: true });
            this._updateComposerPopups();
            this._syncActionButton();
        });
        this.textarea.addEventListener('input', () => {
            this._autoResizeTextarea({ keepCaretVisible: true });
            this._slashSelectedIndex = 0;
            this._atSelectedIndex = 0;
            this._updateComposerPopups();
            this._syncActionButton();
        });
        this.textarea.addEventListener('click', () => this._updateComposerPopups());
        this.textarea.addEventListener('focus', () => {
            if (this._pendingTextareaResize || this.textarea.style.height === '0px') {
                this._autoResizeTextarea();
            }
        });
        this.textarea.addEventListener('blur', () => this.flushDraft());
        this.textarea.addEventListener('keydown', (ev) => this._onComposerKeyDown(ev));
        this.textarea.addEventListener('paste', (ev) => {
            const files = Array.from(ev.clipboardData?.files || []);
            if (files.length) {
                ev.preventDefault();
                void this._handlePickedFiles(files);
            }
        });

        // Bottom composer footer: left = model & ctx card trigger; right = attach + expand + stop + send
        this.composerFooter = this._node('div', 'acp-composer-footer');

        this.modelWrap = this._node('div', 'acp-model-ctx-wrap');
        this.modelCtxBtn = this._node('button', 'acp-model-ctx-btn');
        this.modelQuotaRingEl = this._node('span', 'acp-quota-ring');
        this.modelQuotaRingEl.hidden = true;
        this.modelNameEl = this._node('span', 'acp-model-ctx-name');
        this.modelThoughtEl = this._node('span', 'acp-model-ctx-thought');
        this.modelThoughtEl.hidden = true;
        this.modelUsageEl = this._node('span', 'acp-model-ctx-usage');
        this.modelCtxBtn.append(this.modelQuotaRingEl, this.modelNameEl, this.modelThoughtEl, this.modelUsageEl);
        this.modelPopover = this._node('div', 'acp-model-ctx-popover');
        this._bindPopup(this.modelPopover, 'dialog', this._openModelPicker, this.modelCtxBtn, this.providerBadge);
        this.fastModeBtn = this._node('button', 'acp-fast-mode-btn');
        this.fastModeBtn.type = 'button';
        this.fastModeBtn.hidden = true;
        this.fastModeBtn.addEventListener('click', (ev) => {
            ev.stopPropagation();
            this._onQuickFastModeClick();
        });
        this.modelWrap.append(this.modelCtxBtn, this.fastModeBtn, this.modelPopover);

        this.composerActions = this._node('div', 'acp-composer-actions');
        this.attachWrap = this._node('div', 'acp-attach-wrap');
        this.attachBtn = this._node('button', 'acp-composer-icon-btn acp-attach-btn');
        this.attachBtn.title = this._tr('acp_attach_title', 'Attach file or photo');
        this.attachBtn.setAttribute('aria-label', this.attachBtn.title);
        this.attachBtn.appendChild(makeAttachIconSvg(d));
        this.attachMenu = this._node('div', 'acp-attach-menu');
        this._bindPopup(this.attachMenu, 'menu', null, this.attachBtn);
        for (const [input, label] of [
            [this.fileInput, this._tr('acp_attach_file', '📎 File / Image')],
            [this.cameraInput, this._tr('acp_attach_camera', '📷 Take Photo')],
        ]) {
            const item = this._node('button', 'acp-mode-option', label);
            item.setAttribute('role', 'menuitem');
            item.addEventListener('click', () => {
                this._closePopup();
                input.click();
            });
            this.attachMenu.appendChild(item);
        }
        this.attachWrap.append(this.attachBtn, this.attachMenu);

        this.expandBtn = this._node('button', 'acp-composer-icon-btn acp-composer-expand-btn');
        this.expandBtn.title = this._tr('acp_composer_fullscreen', 'Expand editor');
        this.expandBtn.setAttribute('aria-label', this._tr('acp_composer_fullscreen', 'Expand editor'));
        this.expandBtn.appendChild(makeExpandIconSvg(d, false));
        this.expandBtn.addEventListener('click', () => this._setComposerFullscreen(!this.composerFullscreen));

        this.stopBtn = this._node('button', 'acp-stop-btn', this._tr('acp_stop', 'Stop'));
        this.stopBtn.type = 'button';
        this.stopBtn.title = this._tr('acp_stop_turn', 'Stop current turn');
        this.stopBtn.hidden = true;
        this.stopBtn.addEventListener('click', () => {
            if (this._stopPendingTimer) {
                clearTimeout(this._stopPendingTimer);
                this._stopPendingTimer = null;
            }
            this._stopPending = true;
            this._syncActionButton();
            this._stopPendingTimer = setTimeout(() => {
                this._stopPendingTimer = null;
                if (this._stopPending) {
                    this._stopPending = false;
                    this._syncActionButton();
                }
            }, 4000);
            Promise.resolve(this.sendCommand({ op: 'cancel' })).then((sent) => {
                if (sent === false) {
                    if (this._stopPendingTimer) {
                        clearTimeout(this._stopPendingTimer);
                        this._stopPendingTimer = null;
                    }
                    this._stopPending = false;
                    this._syncActionButton();
                    this.showToast?.(
                        this._tr('acp_stop_failed', 'Could not send stop request (session disconnected or read-only).'),
                        3000,
                    );
                }
            }).catch(() => {});
        });

        this.actionBtn = this._node('button', 'acp-send-btn', this._tr('acp_send', 'Send'));
        this.actionBtn.addEventListener('click', () => this._submitPrompt());

        this.composerActions.append(this.attachWrap, this.expandBtn, this.stopBtn, this.actionBtn);
        this.composerFooter.append(this.modelWrap, this.composerActions);

        const editor = this._node('div', 'acp-composer-editor');
        editor.append(this.attachPreview, this.textarea);
        this.composerInner.append(editor, this.composerFooter);
        this.sidePanel = this._node('section', 'acp-side-panel acp-popup');
        this.sidePanel.hidden = true;
        this.sidePanel.setAttribute('aria-live', 'polite');
        this.composer.append(
            this.sidePanel,
            this.slashPopup,
            this.atPopup,
            this.composerFsHeader,
            this.composerInner,
            this.fileInput,
            this.cameraInput,
        );

        this.returnPreviousBtn = this._node('button', 'acp-restart-btn acp-return-previous');
        this.returnPreviousBtn.type = 'button';
        this.returnPreviousBtn.hidden = true;
        this.returnPreviousBtn.addEventListener('click', () => {
            const previous = this._childReturn || this.previousConversation;
            if (previous && this._canStartNewSession() && this.sessionCapabilities.load) {
                this._triggerLoadExternalSession(previous.session_id, previous.cwd, false);
            }
        });
        const content = this._node('div', 'acp-session-content');
        content.append(
            this.reconnectBar,
            this.restartBar,
            this.legacyAdapterBar,
            this.loginPanel,
            this.planBar,
            this.streamStage,
            this.returnPreviousBtn,
            this.cacheNotice,
            this.permTray,
            this.exitedBar,
            this.retryBar,
            this.queueBar,
            this.goalBar,
            this.editLastBar,
            this.uploadBar,
        );
        this.root.append(this.header, content, this.composer);
        this.hostEl.appendChild(this.root);
        if (typeof ResizeObserver === 'function' && this.root) {
            let lastRootH = 0;
            this._composerResizeObserver = new ResizeObserver((entries) => {
                if (this._destroyed || !this.textarea) return;
                const rect = entries && entries[0] && entries[0].contentRect;
                if (!rect || rect.width <= 0 || rect.height <= 0) return;
                const hChanged = Math.abs(rect.height - lastRootH) > 12;
                lastRootH = rect.height;
                if (this._pendingTextareaResize || this.textarea.style.height === '0px' || (hChanged && this.textarea.value)) {
                    this._autoResizeTextarea();
                }
            });
            try { this._composerResizeObserver.observe(this.root); } catch (_) {}
        }
        this._renderComposerFooter();
        this._syncActionButton();
    }

    _setReading(enabled) {
        this._withHistoryAnchor(() => {
            this._closePopup();
            if (enabled) this.textarea.blur();
            this.root.classList.toggle('is-reading', enabled);
            (enabled ? this.restoreControls : this.agentLogoBtn).focus({ preventScroll: true });
        });
        this._syncJumpBottomButton();
    }

    focusComposer() {
        if (!this.isMobile && this.textarea && !this.textarea.disabled) {
            try { this.textarea.focus(); } catch (_) {}
        }
    }

    _setComposerFullscreen(enabled) {
        this.composerFullscreen = Boolean(enabled);
        this.root?.classList.toggle('is-composer-fullscreen', this.composerFullscreen);
        if (this.composerFsHeader) this.composerFsHeader.hidden = !this.composerFullscreen;
        if (this.expandBtn) {
            this.expandBtn.textContent = '';
            this.expandBtn.appendChild(makeExpandIconSvg(this.doc, this.composerFullscreen));
            const lbl = this.composerFullscreen
                ? this._tr('acp_composer_exit_fullscreen', 'Exit fullscreen')
                : this._tr('acp_composer_fullscreen', 'Expand editor');
            this.expandBtn.title = lbl;
            this.expandBtn.setAttribute('aria-label', lbl);
        }
        this._autoResizeTextarea();
        if (this.textarea && !this.textarea.disabled) {
            try { this.textarea.focus(); } catch (_) {}
        }
    }

    _autoResizeTextarea({ keepCaretVisible = false } = {}) {
        const input = this.textarea;
        if (!input) return;
        if (this.composerFullscreen) {
            input.style.height = '';
            this._pendingTextareaResize = false;
            if (keepCaretVisible) this._scrollTextareaCaretIntoView(input);
            return;
        }
        // When hidden (e.g. .catalog-preview display:none or detached mount),
        // scrollHeight collapses to 0. Never stamp inline height:0px; clear it
        // and defer re-measurement until the composer is visible again.
        const hidden = !input.isConnected
            || (typeof input.getBoundingClientRect === 'function'
                && input.getBoundingClientRect().width === 0
                && input.offsetParent === null);
        if (hidden) {
            input.style.height = '';
            this._pendingTextareaResize = true;
            return;
        }
        const prevScrollTop = input.scrollTop;
        const atBottom = input.scrollHeight - input.clientHeight - prevScrollTop <= 4;
        const caretAtEnd = typeof input.selectionEnd === 'number' && input.selectionEnd >= input.value.length;
        input.style.height = 'auto';
        const sh = input.scrollHeight;
        if (sh > 0) {
            const cs = typeof window !== 'undefined' && window.getComputedStyle ? window.getComputedStyle(input) : null;
            const cssMax = cs ? parseFloat(cs.maxHeight) : NaN;
            let targetH = Number.isFinite(cssMax) && cssMax > 0 ? Math.min(sh, cssMax) : sh;
            // When attachments + short mobile IME viewport squeeze `.acp-composer-box`,
            // cap textarea height cleanly to the box's available editor height so the
            // textarea itself owns the single scrollbar and never clips under the footer.
            if (this.composer && this.composerFooter && typeof this.composer.getBoundingClientRect === 'function') {
                const viewH = this.root?.getBoundingClientRect?.().height || 0;
                if (viewH > 120) {
                    const maxComposerH = Math.floor(viewH * 0.56);
                    const footerH = this.composerFooter.getBoundingClientRect().height || 40;
                    const attachH = (this.attachPreview && !this.attachPreview.hidden)
                        ? (this.attachPreview.getBoundingClientRect().height || 0)
                        : 0;
                    const availH = Math.max(40, maxComposerH - footerH - attachH - 28);
                    targetH = Math.min(targetH, availH);
                }
            }
            input.style.height = targetH + 'px';
            this._pendingTextareaResize = false;
        } else {
            input.style.height = '';
            this._pendingTextareaResize = true;
        }
        if (caretAtEnd && (atBottom || keepCaretVisible)) {
            input.scrollTop = input.scrollHeight;
            if (keepCaretVisible && typeof requestAnimationFrame === 'function') {
                requestAnimationFrame(() => {
                    if (this._destroyed || this.textarea !== input) return;
                    if (typeof input.selectionEnd === 'number' && input.selectionEnd >= input.value.length) {
                        input.scrollTop = input.scrollHeight;
                    }
                });
            }
        } else if (keepCaretVisible) {
            this._scrollTextareaCaretIntoView(input);
        } else if (prevScrollTop > 0 && input.scrollTop !== prevScrollTop) {
            input.scrollTop = prevScrollTop;
        }
    }

    _scrollTextareaCaretIntoView(ta) {
        if (!ta) return;
        const caret = typeof ta.selectionEnd === 'number' ? ta.selectionEnd : ta.value.length;
        if (caret >= ta.value.length) {
            ta.scrollTop = ta.scrollHeight;
            return;
        }
        const cs = typeof window !== 'undefined' && window.getComputedStyle ? window.getComputedStyle(ta) : null;
        const lineHeight = parseFloat(cs?.lineHeight) || (parseFloat(cs?.fontSize) * 1.45) || 20;
        const padTop = parseFloat(cs?.paddingTop) || 0;
        const padBottom = parseFloat(cs?.paddingBottom) || 0;
        const beforeLines = ta.value.slice(0, caret).split('\n').length;
        const totalLines = Math.max(1, ta.value.split('\n').length);
        const contentH = Math.max(ta.scrollHeight - padTop - padBottom, totalLines * lineHeight);
        const approxBottom = padTop + (beforeLines / totalLines) * contentH;
        const approxTop = Math.max(0, approxBottom - lineHeight);
        if (approxBottom > ta.scrollTop + ta.clientHeight) {
            ta.scrollTop = Math.max(0, approxBottom - ta.clientHeight + padBottom);
        } else if (approxTop < ta.scrollTop) {
            ta.scrollTop = approxTop;
        }
    }

    _isRunningTurn() {
        return this.agentState === 'thinking'
            || this.agentState === 'resuming'
            || this.agentState === 'running_tool'
            || this.agentState === 'awaiting_permission';
    }

    _syncActionButton() {
        if (!this.actionBtn) return;
        // All composer edits, including inserted paths, sent and rejected prompts,
        // converge here. An unrelated repaint must not overwrite another window.
        const draft = this.textarea.value;
        if (this._draftKey && !this._destroyed && !this._cacheDisabled && draft !== this._savedDraft) {
            try {
                if (draft) localStorage.setItem(this._draftKey, draft);
                else if (localStorage.getItem(this._draftKey) === this._savedDraft) localStorage.removeItem(this._draftKey);
                this._savedDraft = draft;
            } catch (_) { /* Quota errors must not block typing or sending. */ }
        }
        const running = this._isRunningTurn();
        const starting = this.agentState === 'starting';
        const exited = this.agentState === 'exited';
        const uploadingAny = this._uploadingBatch || this.pendingAttachments.some(a => a.uploading || a.reading);
        const sending = Boolean(this._sendingPrompt);
        const sendingUi = sending || uploadingAny;
        const hasDraft = Boolean(this.textarea.value.trim() || this.pendingAttachments.length > 0);
        if (!running && this._stopPending) {
            this._stopPending = false;
            if (this._stopPendingTimer) {
                clearTimeout(this._stopPendingTimer);
                this._stopPendingTimer = null;
            }
        }
        if (this.stopBtn) {
            this.stopBtn.hidden = !running;
            this.stopBtn.disabled = !running;
            this.stopBtn.textContent = this._stopPending
                ? this._tr('acp_stopping', 'Stopping…')
                : this._tr('acp_stop', 'Stop');
            this.stopBtn.classList.toggle('is-stopping', Boolean(running && this._stopPending));
            if (this._taskPanel && (this._taskPanel.dirty || this._taskPanel.running !== running)) {
                this._taskPanel.dirty = false;
                this._taskPanel.running = running;
                this._taskPanel.render();
            }
        }
        if (this.composerInner) {
            this.composerInner.classList.toggle('is-sending', sendingUi);
        }
        if (this.attachBtn) this.attachBtn.disabled = exited || sendingUi;
        if (this.expandBtn) this.expandBtn.disabled = exited || sendingUi;
        const syncingPreview = this._syncingFromCachePreview && !this._historyAttached && !this._omtcCapabilitiesKnown;
        const queueBlocked = running && !syncingPreview && !this.omtcCapabilities?.queue;
        this.actionBtn.className = 'acp-send-btn'
            + (running ? ' is-queue' : '')
            + (sendingUi ? ' is-sending' : '');
        if (sendingUi) {
            const spinner = this.doc.createElement('span');
            spinner.className = 'acp-send-spinner';
            spinner.setAttribute('aria-hidden', 'true');
            const label = this.doc.createElement('span');
            label.textContent = this._tr('acp_sending', 'Sending…');
            this.actionBtn.replaceChildren(spinner, label);
        } else {
            this.actionBtn.textContent = this.editingLastMessage
                ? this._tr('acp_edit_last_submit', 'Update & Send')
                : (running
                    ? this._tr('acp_send_queue', 'Send')
                    : this._tr('acp_send', 'Send'));
            if (this.agentState === 'resuming' && this.stateReason !== 'new_session') {
                this.actionBtn.textContent = this._stateLabel('resuming');
            }
        }
        this.actionBtn.disabled = Boolean(this._newSessionRequest) || exited || starting || this.agentState === 'resuming' || this._composerComposing || sendingUi || queueBlocked || (running && syncingPreview) || !hasDraft;
        const enterMode = this._enterMode || getAcpEnterMode();
        this.actionBtn.title = sendingUi
            ? this._tr('acp_sending', 'Sending…')
            : (starting
                ? this._tr('acp_state_starting', 'Starting…')
                : (running
                    ? (syncingPreview
                        ? this._tr('acp_history_connecting', 'Connecting to device…')
                        : (queueBlocked
                            ? this._tr('acp_queue_unsupported_hint', 'Upgrade omtc on this device to queue messages while running')
                            : this._tr('acp_send_while_running_hint', 'Send follow-up (queues for next turn)')))
                    : (enterMode === 'newline'
                        ? this._tr('acp_send_shortcut_newline', 'Send (Ctrl/Cmd/Alt+Enter · Enter for newline)')
                        : this._tr('acp_send_shortcut_send', 'Send (Enter · Alt/Ctrl/Cmd+Enter for newline)'))));
        this.textarea.disabled = exited || sendingUi;
    }

    _clearSendingPromptState() {
        const cur = this._sendingPrompt;
        if (cur?.timer) clearTimeout(cur.timer);
        this._sendingPrompt = null;
        this.composerInner?.classList.remove('is-sending');
        return cur;
    }

    _ackSendingPrompt(reqId = null) {
        const cur = this._sendingPrompt;
        if (!cur) return false;
        if (reqId && cur.reqId !== reqId) return false;
        this._clearSendingPromptState();
        this._inflightPromptDrafts.delete(cur.reqId);
        if (this.textarea && this.textarea.value.trim() === cur.text) {
            this.textarea.value = '';
        }
        if (cur.sentAttachmentIds && cur.sentAttachmentIds.size > 0) {
            for (const att of this.pendingAttachments) {
                if (cur.sentAttachmentIds.has(att.id)) this._rememberSentInlinePreview(att);
            }
            this.pendingAttachments = this.pendingAttachments.filter(a => !cur.sentAttachmentIds.has(a.id));
        }
        this._renderAttachmentPreview();
        this._persistDraftAttachments();
        this._slashMatchRange = null;
        if (this.slashPopup) this.slashPopup.hidden = true;
        this._hideAtPopup();
        if (this.editingLastMessage) {
            this.editingLastMessage = null;
            this._renderEditLastBar();
        }
        if (this.composerFullscreen) this._setComposerFullscreen(false);
        this._autoResizeTextarea();
        this._syncActionButton();
        this.autoFollow = true;
        this._unreadNewCount = 0;
        this._syncJumpBottomButton();
        this._scrollToBottom(true);
        return true;
    }

    _failSendingPrompt(reqId = null, { errorMsg = null, toastMsg = null } = {}) {
        const cur = this._sendingPrompt;
        if (!cur) return false;
        if (reqId && cur.reqId !== reqId) return false;
        this._clearSendingPromptState();
        this._inflightPromptDrafts.delete(cur.reqId);
        this._queuedDrafts.delete(cur.reqId);
        this._syncActionButton();
        if (errorMsg) this.showError(errorMsg);
        if (toastMsg) this.showToast?.(toastMsg);
        return true;
    }

    async _readFileAsDataUrl(file) {
        return new Promise((resolve, reject) => {
            const reader = new FileReader();
            reader.onload = () => resolve(String(reader.result || ''));
            reader.onerror = () => reject(reader.error || new Error('read failed'));
            reader.readAsDataURL(file);
        });
    }

    async _createImageThumbnailDataUrl(file, maxDim = 96) {
        if (!file || !this.doc || typeof this.doc.createElement !== 'function') return null;
        const canvas = this.doc.createElement('canvas');
        if (!canvas || typeof canvas.getContext !== 'function') return null;
        let ctx = null;
        try {
            ctx = canvas.getContext('2d');
        } catch (_) {
            ctx = null;
        }
        if (!ctx || typeof ctx.drawImage !== 'function' || typeof canvas.toDataURL !== 'function') {
            return null;
        }

        const outMime = String(file.type || '').toLowerCase() === 'image/png' ? 'image/png' : 'image/jpeg';
        const encodeSource = (source, srcW, srcH) => {
            if (!(srcW > 0) || !(srcH > 0)) return null;
            const scale = Math.min(1, maxDim / Math.max(srcW, srcH));
            const dstW = Math.max(1, Math.round(srcW * scale));
            const dstH = Math.max(1, Math.round(srcH * scale));
            canvas.width = dstW;
            canvas.height = dstH;
            ctx.drawImage(source, 0, 0, dstW, dstH);
            const url = outMime === 'image/jpeg'
                ? canvas.toDataURL('image/jpeg', 0.78)
                : canvas.toDataURL('image/png');
            return typeof url === 'string' && url.startsWith('data:image/') ? url : null;
        };

        try {
            if (typeof createImageBitmap === 'function') {
                let bitmap = null;
                try {
                    try {
                        bitmap = await createImageBitmap(file, {
                            resizeWidth: maxDim,
                            resizeQuality: 'medium',
                        });
                    } catch (_) {
                        bitmap = await createImageBitmap(file);
                    }
                    return encodeSource(bitmap, Number(bitmap?.width) || 0, Number(bitmap?.height) || 0);
                } finally {
                    try { bitmap?.close?.(); } catch (_) {}
                }
            }

            if (typeof URL !== 'undefined' && typeof URL.createObjectURL === 'function' && typeof Image === 'function') {
                const objUrl = URL.createObjectURL(file);
                try {
                    const img = await new Promise((resolve, reject) => {
                        const el = new Image();
                        el.decoding = 'async';
                        el.onload = () => resolve(el);
                        el.onerror = () => reject(new Error('image decode failed'));
                        el.src = objUrl;
                    });
                    return encodeSource(
                        img,
                        Number(img.naturalWidth || img.width) || 0,
                        Number(img.naturalHeight || img.height) || 0,
                    );
                } finally {
                    try { URL.revokeObjectURL(objUrl); } catch (_) {}
                }
            }
            return null;
        } catch (_) {
            return null;
        } finally {
            try {
                canvas.width = 0;
                canvas.height = 0;
            } catch (_) {}
        }
    }

    async _handlePickedFiles(files) {
        const list = files.slice(0, Math.max(0, 8 - this.pendingAttachments.length));
        if (!list.length) return;
        // Stage attachments locally first; remote upload runs only when the user sends.
        // Mark `reading: true` for images while generating a small local thumbnail (and
        // inline base64 fallback only for small images <= 384 KiB). Never store full-size
        // multi-megabyte data URLs in previewUrl — Android WebView decodes them into large
        // GPU/RAM bitmaps that trigger lmkd kills when the system file picker opens again.
        const entries = list.map((file) => {
            const isImg = String(file.type || '').startsWith('image/');
            const item = {
                id: 'att-' + Math.random().toString(36).slice(2, 9),
                kind: isImg ? 'image' : 'file',
                name: file.name || (isImg ? 'photo.png' : 'file'),
                mime_type: file.type || 'application/octet-stream',
                size: Number(file.size) || 0,
                file,
                path: null,
                data_b64: null,
                previewUrl: null,
                reading: isImg && file.size <= 16 * 1024 * 1024,
                uploading: false,
            };
            this.pendingAttachments.push(item);
            return { file, isImg, item };
        });
        this._renderAttachmentPreview();
        this._syncActionButton();
        this._persistDraftAttachments();

        for (const { file, isImg, item } of entries) {
            if (!item.reading) continue;
            try {
                if (this._destroyed || !this.pendingAttachments.some(a => a.id === item.id)) continue;
                const thumbUrl = await this._createImageThumbnailDataUrl(file);
                if (thumbUrl) {
                    item.previewUrl = thumbUrl;
                }
                // Keep inline base64 strictly below the 2 MiB WS frame budget (384 KiB raw -> ~512 KiB b64).
                // Used only as fallback when remote upload is unavailable; otherwise uploaded on Send.
                const canInlineImage = isImg && file.size <= 384 * 1024;
                if (canInlineImage) {
                    const dataUrl = await this._readFileAsDataUrl(file);
                    const comma = dataUrl.indexOf(',');
                    if (comma > 0) {
                        item.data_b64 = dataUrl.slice(comma + 1);
                        if (!item.previewUrl) {
                            item.previewUrl = dataUrl;
                        }
                    }
                }
            } catch (_) {
            } finally {
                item.reading = false;
                if (!this._destroyed) {
                    this._renderAttachmentPreview();
                    this._syncActionButton();
                    this._persistDraftAttachments();
                }
            }
        }
    }

    _draftAttachmentsSignature() {
        return this.pendingAttachments
            .map((a) => `${a.id}|${a.kind}|${a.name}|${a.size}|${a.path || ''}|${a.previewUrl ? 1 : 0}|${a.data_b64 ? 1 : 0}|${a.file ? 1 : 0}`)
            .join(';');
    }

    _persistDraftAttachments() {
        this._draftAttachRev += 1;
        if (!this._draftKey || !this._draftStore || this._destroyed || this._cacheDisabled) return;
        const sig = this._draftAttachmentsSignature();
        if (sig === this._savedDraftAttachSig) return;
        this._savedDraftAttachSig = sig;
        const snapshot = this.pendingAttachments.map((a) => ({ ...a }));
        if (!snapshot.length) {
            void this._draftStore.remove(this._draftKey);
        } else {
            void this._draftStore.save(this._draftKey, snapshot);
        }
    }

    async _restoreDraftAttachments() {
        if (!this._draftKey || !this._draftStore || this._destroyed || this._cacheDisabled) return;
        const rev = this._draftAttachRev;
        let restored = [];
        try {
            restored = await this._draftStore.load(this._draftKey);
        } catch (_) {
            return;
        }
        if (this._destroyed || this._cacheDisabled || rev !== this._draftAttachRev || this.pendingAttachments.length > 0) return;
        if (!restored.length) return;
        this.pendingAttachments.push(...restored);
        this._savedDraftAttachSig = this._draftAttachmentsSignature();
        this._renderAttachmentPreview();
        this._syncActionButton();
        for (const item of restored) {
            if (item.kind === 'image' && !item.previewUrl && item.file && item.size <= 16 * 1024 * 1024) {
                try {
                    const thumb = await this._createImageThumbnailDataUrl(item.file);
                    if (thumb && !this._destroyed && this.pendingAttachments.some(a => a.id === item.id)) {
                        item.previewUrl = thumb;
                        this._renderAttachmentPreview();
                        this._persistDraftAttachments();
                    }
                } catch (_) {}
            }
        }
    }

    _renderUploadBar() {
        if (!this.uploadBar) return;
        const st = this._uploadBarState;
        if (!st) {
            this.uploadBar.hidden = true;
            this.uploadBar.className = 'acp-upload-bar';
            this.uploadBar.textContent = '';
            return;
        }
        this.uploadBar.hidden = false;
        this.uploadBar.className = 'acp-upload-bar' + (st.isError ? ' is-error' : '');
        const pct = Math.max(0, Math.min(100, Number(st.percent) || 0));
        const head = this._node('div', 'acp-upload-head');
        const title = this._node(
            'span',
            'acp-upload-title',
            this._tr('acp_upload_progress_title', 'Uploading attachments ({current}/{total})', {
                current: st.current,
                total: st.total,
            }),
        );
        const meta = this._node('div', 'acp-upload-meta');
        const sizeParts = [];
        if (st.totalBytes > 0) {
            const txStr = this._formatAttachSize(st.transferred || 0) || '0 B';
            const totStr = this._formatAttachSize(st.totalBytes);
            sizeParts.push(`${txStr} / ${totStr}`);
        }
        if (!st.isError) sizeParts.push(`${Math.round(pct)}%`);
        if (sizeParts.length) {
            meta.appendChild(this._node('span', 'acp-upload-bytes', sizeParts.join(' · ')));
        }
        const cancelBtn = this._node(
            'button',
            'acp-upload-cancel-btn',
            st.isError ? this._tr('close', 'Close') : this._tr('cancel', 'Cancel'),
        );
        cancelBtn.disabled = Boolean(!st.isError && st.cancelled);
        cancelBtn.addEventListener('click', () => {
            if (st.isError) {
                this._uploadBarState = null;
                this._renderUploadBar();
                return;
            }
            st.cancelled = true;
            st.status = this._tr('acp_upload_cancelling', 'Cancelling…');
            this._renderUploadBar();
            try { st.cancelFn?.(); } catch (_) {}
        });
        meta.appendChild(cancelBtn);
        head.append(title, meta);

        const fileEl = this._node('div', 'acp-upload-file', st.filename || '');
        fileEl.title = st.filename || '';

        const track = this._node('div', 'acp-upload-track');
        const fill = this._node('div', 'acp-upload-fill');
        fill.style.width = `${pct}%`;
        track.appendChild(fill);

        const children = [head, fileEl, track];
        if (st.status) {
            children.push(this._node('div', 'acp-upload-status', st.status));
        }
        this.uploadBar.replaceChildren(...children);
    }

    async _uploadPendingAttachmentsBeforeSend(items) {
        this._uploadingBatch = true;
        this._syncActionButton();
        const total = items.length;
        try {
            for (let i = 0; i < total; i++) {
                const att = items[i];
                if (!this.pendingAttachments.some(a => a.id === att.id)) continue;
                att.uploading = true;
                this._renderAttachmentPreview();
                let uploadErrMsg = '';
                const state = {
                    current: i + 1,
                    total,
                    filename: att.name,
                    percent: 0,
                    transferred: 0,
                    totalBytes: att.size || att.file?.size || 0,
                    status: this._tr('acp_upload_reading', 'Reading file…'),
                    isError: false,
                    cancelFn: null,
                    cancelled: false,
                };
                this._uploadBarState = state;
                this._renderUploadBar();

                let remotePath = null;
                try {
                    remotePath = await this.uploadAttachment(att.file, {
                        createProgress: ({ filename, totalBytes, onCancel } = {}) => {
                            if (filename) state.filename = att.name || filename;
                            if (Number.isFinite(totalBytes)) state.totalBytes = totalBytes;
                            state.cancelFn = typeof onCancel === 'function' ? onCancel : null;
                            this._renderUploadBar();
                            return {
                                update: (percent, status, meta) => {
                                    if (this._uploadBarState !== state) return;
                                    if (Number.isFinite(percent)) state.percent = percent;
                                    if (status != null) state.status = String(status);
                                    if (meta && Number.isFinite(meta.transferred)) state.transferred = meta.transferred;
                                    if (meta && Number.isFinite(meta.total)) state.totalBytes = meta.total;
                                    this._renderUploadBar();
                                },
                                error: (msg) => {
                                    uploadErrMsg = String(msg || '');
                                },
                                done: () => {
                                    if (this._uploadBarState !== state) return;
                                    state.percent = 100;
                                    if (state.totalBytes > 0) state.transferred = state.totalBytes;
                                    this._renderUploadBar();
                                },
                                close: () => {},
                            };
                        },
                        onBusy: (msg) => {
                            uploadErrMsg = String(msg || '');
                        },
                    });
                } catch (err) {
                    uploadErrMsg = err?.message || String(err || '');
                } finally {
                    att.uploading = false;
                    this._renderAttachmentPreview();
                }

                if (state.cancelled) {
                    this._uploadBarState = null;
                    this._renderUploadBar();
                    return false;
                }
                if (remotePath) {
                    att.path = remotePath;
                    // Prefer device-side file path over inline base64 to keep WS frames tiny.
                    att.data_b64 = null;
                    continue;
                }
                if (att.data_b64 && this.omtcCapabilities?.attachments) {
                    continue;
                }
                state.isError = true;
                state.status = uploadErrMsg
                    ? this._tr('acp_upload_failed_retry', 'Upload failed: {message}', { message: uploadErrMsg })
                    : this._tr('acp_attach_upload_failed', 'Failed to upload attachment: {name}', { name: att.name });
                this._renderUploadBar();
                return false;
            }
            this._uploadBarState = null;
            this._renderUploadBar();
            return true;
        } finally {
            this._uploadingBatch = false;
            this._renderAttachmentPreview();
            this._syncActionButton();
        }
    }

    _renderAttachmentPreview() {
        if (!this.attachPreview) return;
        if (!this.pendingAttachments.length) {
            this.attachPreview.hidden = true;
            this.attachPreview.textContent = '';
            this._autoResizeTextarea();
            return;
        }
        this.attachPreview.hidden = false;
        this.attachPreview.textContent = '';
        for (const att of this.pendingAttachments) {
            const chip = this._node('div', 'acp-attach-chip' + (att.uploading ? ' is-uploading' : ''));
            const openBtn = this._node('button', 'acp-attach-open');
            openBtn.title = this._tr('acp_attach_preview_local', 'Click to preview locally');
            openBtn.setAttribute('aria-label', `${att.name} — ${openBtn.title}`);
            if (att.previewUrl) {
                const img = this._node('img', 'acp-attach-thumb');
                img.decoding = 'async';
                img.src = att.previewUrl;
                img.alt = att.name;
                openBtn.appendChild(img);
            } else {
                const ic = this._node('span', '', att.kind === 'image' ? '🖼' : '📎');
                openBtn.appendChild(ic);
            }
            const nameEl = this._node('span', 'acp-attach-name', att.uploading ? `${att.name}…` : att.name);
            openBtn.appendChild(nameEl);
            openBtn.addEventListener('click', () => {
                void this._openLocalAttachmentPreview(att, openBtn);
            });
            const rm = this._node('button', 'acp-attach-remove', '×');
            rm.setAttribute('aria-label', this._tr('remove', 'Remove'));
            rm.addEventListener('click', (ev) => {
                ev.stopPropagation();
                this.pendingAttachments = this.pendingAttachments.filter(a => a.id !== att.id);
                this._renderAttachmentPreview();
                this._syncActionButton();
                this._persistDraftAttachments();
            });
            chip.append(openBtn, rm);
            this.attachPreview.appendChild(chip);
        }
        this._autoResizeTextarea();
    }

    _formatAttachSize(bytes) {
        const n = Number(bytes);
        if (!Number.isFinite(n) || n <= 0) return '';
        if (n < 1024) return `${n} B`;
        if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
        return `${(n / (1024 * 1024)).toFixed(1)} MB`;
    }

    _isLocalTextPreviewable(att) {
        const mime = String(att?.mime_type || '').toLowerCase();
        if (mime.startsWith('text/') || mime === 'application/json' || mime === 'application/xml'
            || mime === 'application/javascript' || mime === 'application/x-yaml' || mime === 'application/toml') {
            return true;
        }
        const name = String(att?.name || '').toLowerCase();
        return /\.(txt|md|markdown|json|jsonl|yaml|yml|toml|ini|conf|cfg|log|csv|tsv|xml|html|htm|css|scss|js|mjs|cjs|ts|tsx|jsx|py|rs|go|java|kt|c|cc|cpp|h|hpp|sh|bash|zsh|fish|sql|rb|php|swift|dart|dockerfile|env|gitignore)$/.test(name);
    }

    _isLocalPdfAttachment(att) {
        const mime = String(att?.mime_type || att?.file?.type || '').toLowerCase();
        const name = String(att?.name || '').toLowerCase();
        return mime === 'application/pdf' || ((!mime || mime === 'application/octet-stream') && name.endsWith('.pdf'));
    }

    _canPreviewLocally(att) {
        if (!att) return false;
        const mime = String(att.mime_type || '').toLowerCase();
        const isImg = att.kind === 'image' || mime.startsWith('image/');
        if (isImg) return Boolean(att.previewUrl || att.file);
        if (this._isLocalPdfAttachment(att)) return Boolean(att.file);
        if (this._isLocalTextPreviewable(att)) return Boolean(att.file);
        return false;
    }

    _rememberSentInlinePreview(att) {
        if (!att || !this._canPreviewLocally(att)) return;
        const key = (typeof att.path === 'string' && att.path.trim()) ? att.path.trim() : att.name;
        if (!key) return;
        const existing = this._sentInlinePreviews.get(key);
        if (existing?._thumbObjectUrl) {
            try { URL.revokeObjectURL(existing._thumbObjectUrl); } catch (_) {}
            existing._thumbObjectUrl = null;
        }
        this._sentInlinePreviews.delete(key);
        this._sentInlinePreviews.set(key, {
            kind: att.kind || 'file',
            name: att.name || key,
            mime_type: att.mime_type || 'application/octet-stream',
            size: att.size || att.file?.size || 0,
            previewUrl: att.previewUrl || null,
            file: att.file || null,
            path: att.path || null,
        });
        while (this._sentInlinePreviews.size > 24) {
            const oldestKey = this._sentInlinePreviews.keys().next().value;
            const oldestVal = this._sentInlinePreviews.get(oldestKey);
            if (oldestVal?._thumbObjectUrl) {
                try { URL.revokeObjectURL(oldestVal._thumbObjectUrl); } catch (_) {}
                oldestVal._thumbObjectUrl = null;
            }
            this._sentInlinePreviews.delete(oldestKey);
        }
    }

    _closeLocalAttachmentPreview() {
        if (this._attachPreviewEscapeUnreg) {
            try { this._attachPreviewEscapeUnreg(); } catch (_) {}
            this._attachPreviewEscapeUnreg = null;
        }
        if (this._attachPreviewKeyHandler) {
            this.doc.removeEventListener('keydown', this._attachPreviewKeyHandler, true);
            this._attachPreviewKeyHandler = null;
        }
        if (this._attachPreviewObjectUrl) {
            try { URL.revokeObjectURL(this._attachPreviewObjectUrl); } catch (_) {}
            this._attachPreviewObjectUrl = null;
        }
        if (this._attachPreviewModal) {
            this._attachPreviewModal.remove();
            this._attachPreviewModal = null;
        }
        const prevFocus = this._attachPreviewReturnFocus;
        this._attachPreviewReturnFocus = null;
        if (prevFocus && prevFocus.isConnected && typeof prevFocus.focus === 'function') {
            try { prevFocus.focus(); } catch (_) {}
        }
    }

    async _openLocalAttachmentPreview(att, triggerEl = null) {
        if (!att) return;
        this._closeLocalAttachmentPreview();
        this._attachPreviewReturnFocus = triggerEl || this.doc.activeElement || null;

        const backdrop = this._node('div', 'acp-attach-modal-backdrop');
        const dialog = this._node('div', 'acp-attach-modal');
        dialog.setAttribute('role', 'dialog');
        dialog.setAttribute('aria-modal', 'true');
        dialog.setAttribute('aria-label', att.name || 'Attachment preview');

        const header = this._node('div', 'acp-attach-modal-header');
        const backBtn = this._node('button', 'acp-attach-modal-back', `← ${this._tr('files_back', 'Back')}`);
        backBtn.setAttribute('aria-label', this._tr('files_back', 'Back'));
        backBtn.addEventListener('click', () => this._closeLocalAttachmentPreview());
        const titleWrap = this._node('div', 'acp-attach-modal-title-wrap');
        const titleEl = this._node('div', 'acp-attach-modal-title', att.name || 'file');
        const metaParts = [];
        const sizeLabel = this._formatAttachSize(att.size || att.file?.size);
        if (sizeLabel) metaParts.push(sizeLabel);
        if (att.mime_type) metaParts.push(att.mime_type);
        if (att.uploading) metaParts.push(this._tr('acp_attach_uploading', 'Uploading…'));
        const metaEl = this._node('div', 'acp-attach-modal-meta', metaParts.join(' · '));
        titleWrap.append(titleEl, metaEl);

        const actions = this._node('div', 'acp-attach-modal-actions');
        if (att.path && typeof this.openFilePath === 'function') {
            const filesBtn = this._node('button', 'acp-popover-btn', this._tr('acp_attach_open_files_btn', 'Open in Files'));
            filesBtn.addEventListener('click', () => {
                const remotePath = att.path;
                this._closeLocalAttachmentPreview();
                this.openFilePath(remotePath);
            });
            actions.appendChild(filesBtn);
        }
        const closeBtn = this._node('button', 'acp-attach-modal-close', '×');
        closeBtn.setAttribute('aria-label', this._tr('close', 'Close'));
        closeBtn.addEventListener('click', () => this._closeLocalAttachmentPreview());
        actions.appendChild(closeBtn);
        header.append(backBtn, titleWrap, actions);

        const body = this._node('div', 'acp-attach-modal-body');
        const mime = String(att.mime_type || '').toLowerCase();
        const isImg = att.kind === 'image' || mime.startsWith('image/');

        if (isImg) {
            // Prefer an on-demand object URL for the original file so the modal displays
            // full resolution while keeping composer/bubble thumbnails downscaled; the URL
            // is revoked in _closeLocalAttachmentPreview().
            let src = '';
            if (att.file && typeof URL !== 'undefined' && typeof URL.createObjectURL === 'function') {
                try {
                    src = URL.createObjectURL(att.file) || '';
                    if (src) this._attachPreviewObjectUrl = src;
                } catch (_) {
                    src = '';
                }
            }
            if (!src) {
                src = att.previewUrl || '';
            }
            if (src) {
                const img = this._node('img', 'acp-attach-modal-img');
                img.src = src;
                img.alt = att.name || 'image';
                img.addEventListener('contextmenu', (ev) => {
                    if (typeof this.onImageContextMenu !== 'function') return;
                    ev.preventDefault();
                    ev.stopPropagation();
                    this.onImageContextMenu({
                        img,
                        x: ev.clientX,
                        y: ev.clientY,
                        name: att.name || 'image.png',
                        mime: att.mime_type || att.file?.type || 'image/png',
                        file: att.file || null,
                        src,
                    });
                });
                body.appendChild(img);
            } else {
                body.appendChild(this._node('div', 'acp-attach-modal-empty',
                    this._tr('acp_attach_preview_unavailable', 'Local preview is unavailable for this file.')));
            }
        } else if (this._isLocalPdfAttachment(att) && att.file
            && typeof URL !== 'undefined' && typeof URL.createObjectURL === 'function') {
            // Re-wrap with explicit application/pdf MIME so a spoofed file named
            // `.pdf` can never render as active same-origin HTML/SVG in the iframe.
            const pdfBlob = new Blob([att.file], { type: 'application/pdf' });
            const src = URL.createObjectURL(pdfBlob);
            this._attachPreviewObjectUrl = src;
            const frame = this._node('iframe', 'acp-attach-modal-frame');
            frame.src = src;
            frame.title = att.name || 'PDF preview';
            body.appendChild(frame);
        } else if (this._isLocalTextPreviewable(att) && att.file) {
            const loading = this._node('div', 'acp-attach-modal-empty', this._tr('loading', 'Loading…'));
            body.appendChild(loading);
            const maxBytes = 512 * 1024;
            const blob = typeof att.file.slice === 'function' ? att.file.slice(0, maxBytes) : att.file;
            const readText = typeof blob.text === 'function'
                ? blob.text()
                : new Promise((resolve, reject) => {
                    const reader = new FileReader();
                    reader.onload = () => resolve(String(reader.result || ''));
                    reader.onerror = () => reject(reader.error || new Error('read failed'));
                    reader.readAsText(blob);
                });
            readText.then((content) => {
                if (this._attachPreviewModal !== backdrop) return;
                body.replaceChildren();
                const pre = this._node('pre', 'acp-attach-modal-text', content);
                body.appendChild(pre);
                if ((att.file.size || 0) > maxBytes) {
                    body.appendChild(this._node('div', 'acp-attach-modal-note',
                        this._tr('acp_attach_preview_truncated', 'Showing first 512 KB of local file.')));
                }
            }).catch(() => {
                if (this._attachPreviewModal !== backdrop) return;
                body.replaceChildren(this._node('div', 'acp-attach-modal-empty',
                    this._tr('acp_attach_preview_unavailable', 'Local preview is unavailable for this file.')));
            });
        } else {
            const card = this._node('div', 'acp-attach-modal-card');
            card.appendChild(this._node('div', 'acp-attach-modal-card-icon', '📎'));
            card.appendChild(this._node('div', 'acp-attach-modal-card-name', att.name || 'file'));
            if (att.path) {
                card.appendChild(this._node('div', 'acp-attach-modal-card-path', att.path));
            }
            card.appendChild(this._node('div', 'acp-attach-modal-empty',
                this._tr('acp_attach_preview_binary', 'Binary file cannot be rendered inline before sending.')));
            body.appendChild(card);
        }

        dialog.append(header, body);
        backdrop.appendChild(dialog);
        backdrop.addEventListener('click', (ev) => {
            if (ev.target === backdrop) this._closeLocalAttachmentPreview();
        });
        this.root.appendChild(backdrop);
        this._attachPreviewModal = backdrop;
        if (this.registerPopupEscape) {
            this._attachPreviewEscapeUnreg = this.registerPopupEscape(backdrop, () => this._closeLocalAttachmentPreview());
        } else {
            this._attachPreviewKeyHandler = (ev) => {
                if (ev.key === 'Escape') {
                    ev.preventDefault();
                    ev.stopPropagation();
                    this._closeLocalAttachmentPreview();
                }
            };
            this.doc.addEventListener('keydown', this._attachPreviewKeyHandler, true);
        }
        closeBtn.focus?.();
    }

    _onComposerKeyDown(ev) {
        if (this._composerComposing || ev.isComposing || ev.keyCode === 229) return;
        if (!this.atPopup.hidden && ['ArrowDown', 'ArrowUp', 'Escape', 'Tab', 'Enter'].includes(ev.key)) {
            const matches = this._atMatches || [];
            if (matches.length && (ev.key === 'ArrowDown' || ev.key === 'ArrowUp')) {
                ev.preventDefault();
                const step = ev.key === 'ArrowDown' ? 1 : -1;
                this._atSelectedIndex = (this._atSelectedIndex + step + matches.length) % matches.length;
                this._renderAtPopup({ entries: matches });
                this.atPopup.querySelector('.active')?.scrollIntoView?.({ block: 'nearest' });
                return;
            }
            if (ev.key === 'Escape') {
                ev.preventDefault();
                this._hideAtPopup();
                return;
            }
            if (!ev.shiftKey && (ev.key === 'Tab' || ev.key === 'Enter') && matches[this._atSelectedIndex]) {
                ev.preventDefault();
                this._applyAtEntry(matches[this._atSelectedIndex]);
                return;
            }
        }
        if (!this.slashPopup.hidden && ['ArrowDown', 'ArrowUp', 'Escape', 'Tab', 'Enter'].includes(ev.key)) {
            const matches = this._filteredSlashCommands();
            if (matches.length && (ev.key === 'ArrowDown' || ev.key === 'ArrowUp')) {
                ev.preventDefault();
                const step = ev.key === 'ArrowDown' ? 1 : -1;
                this._slashSelectedIndex = (this._slashSelectedIndex + step + matches.length) % matches.length;
                this._updateSlashPopup(matches);
                this.slashPopup.querySelector('.active')?.scrollIntoView?.({ block: 'nearest' });
                return;
            }
            if (ev.key === 'Escape') {
                ev.preventDefault();
                this._slashMatchRange = null;
                this.slashPopup.hidden = true;
                return;
            }
            if (!ev.shiftKey && (ev.key === 'Tab' || ev.key === 'Enter') && matches[this._slashSelectedIndex]) {
                ev.preventDefault();
                this._applySlashCommand(matches[this._slashSelectedIndex]);
                return;
            }
        }
        if (ev.key === 'Escape' && !this.sidePanel.hidden) {
            ev.preventDefault();
            this._closeSidePanel();
            return;
        }
        if (ev.key === 'Escape' && this.editingLastMessage) {
            ev.preventDefault();
            this._cancelEditLastMessage();
            return;
        }
        if (ev.key === 'Escape' && this.composerFullscreen) {
            ev.preventDefault();
            this._setComposerFullscreen(false);
            return;
        }
        const isEnterKey = ev.key === 'Enter' || ev.code === 'Enter' || ev.code === 'NumpadEnter';
        if (isEnterKey && !this.composerFullscreen && this._isHardwareKeyboardEnter(ev)) {
            const enterMode = this._enterMode || getAcpEnterMode();
            const hasAccel = Boolean(ev.altKey || ev.ctrlKey || ev.metaKey);
            if (enterMode === 'newline') {
                if (hasAccel) {
                    ev.preventDefault();
                    this._submitPrompt();
                }
            } else if (hasAccel) {
                ev.preventDefault();
                this._insertNewlineAtCaret(this.textarea);
            } else if (!ev.shiftKey) {
                ev.preventDefault();
                this._submitPrompt();
            }
        }
    }

    _isVirtualKeyboardVisible() {
        const root = this.doc?.documentElement;
        if (root?.dataset?.omtImeVisible === '1') return true;
        const win = this.doc?.defaultView || (typeof window !== 'undefined' ? window : null);
        const vv = win?.visualViewport;
        if (vv && Number.isFinite(vv.height) && Number.isFinite(win.innerHeight) && win.innerHeight > 0) {
            const scale = Number(vv.scale) || 1;
            if (Math.abs(scale - 1) < 0.05 && (win.innerHeight - vv.height) >= 120) {
                return true;
            }
        }
        return false;
    }

    _isHardwareKeyboardEnter(ev) {
        if (!this.isMobile) return true;
        // Modifier combos (Cmd/Option/Ctrl+Enter) come from a hardware keyboard.
        if (ev.altKey || ev.ctrlKey || ev.metaKey) return true;
        // When an on-screen virtual keyboard is visible, keep bare Enter as newline.
        if (this._isVirtualKeyboardVisible()) return false;
        // Physical Return / NumpadEnter set ev.code on iPadOS/iOS/Android hardware keyboards,
        // whereas touch virtual keyboards leave ev.code empty or 'Unidentified'.
        return ev.code === 'Enter' || ev.code === 'NumpadEnter';
    }

    _insertNewlineAtCaret(ta) {
        if (!ta) return;
        const start = typeof ta.selectionStart === 'number' ? ta.selectionStart : ta.value.length;
        const end = typeof ta.selectionEnd === 'number' ? ta.selectionEnd : start;
        const before = ta.value;
        let inserted = false;
        if (typeof document !== 'undefined' && document.activeElement === ta && typeof document.execCommand === 'function') {
            try {
                inserted = document.execCommand('insertText', false, '\n') && ta.value !== before;
            } catch (_) {
                inserted = false;
            }
        }
        if (!inserted) {
            ta.value = before.slice(0, start) + '\n' + before.slice(end);
            try {
                ta.selectionStart = ta.selectionEnd = start + 1;
            } catch (_) {}
        }
        this._autoResizeTextarea();
        this._scrollTextareaCaretIntoView(ta);
        this._syncActionButton();
    }

    _setComposerAgent(id) {
        if (this.agentId && this.agentId !== id) {
            this.commands = [];
            this.slashPopup.hidden = true;
            this._hideAtPopup();
        }
        this.agentId = id;
        const hint = id === 'codex'
            ? this._tr('acp_codex_composer_placeholder', 'Type / for commands & skills, $ for skills, @ for files')
            : this._tr('acp_composer_placeholder', 'Ask the agent anything… (/ commands, @ files)');
        this.textarea.placeholder = hint;
        this.textarea.setAttribute('aria-label', hint);
    }

    _updateComposerPopups() {
        const atHit = this.listFiles ? this._extractAtFileQuery() : null;
        if (atHit) {
            this._slashMatchRange = null;
            this.slashPopup.hidden = true;
            this._updateAtPopup(atHit);
            return;
        }
        this._hideAtPopup();
        this._updateSlashPopup();
    }

    _extractAtFileQuery() {
        const { value, selectionStart: pos, selectionEnd } = this.textarea;
        if (this._composerComposing || pos !== selectionEnd) return null;
        const before = value.slice(0, pos);
        const quotedMatch = before.match(/(?:^|[\s,.;!?()[\]{}<\u2000-\u206F\u3000-\u303F\uFF00-\uFFEF])@"([^"\r\n]*)$/);
        if (quotedMatch) {
            const rawQuery = quotedMatch[1];
            const start = pos - rawQuery.length - 2; // @"
            return { start, end: pos, rawQuery, quoted: true };
        }
        const plainMatch = before.match(/(?:^|[\s,.;!?()[\]{}<\u2000-\u206F\u3000-\u303F\uFF00-\uFFEF])@([^\s@"(),;!?[\]{}\u2000-\u206F\u3000-\u303F\uFF00-\uFFEF]*)$/);
        if (!plainMatch) return null;
        const rawQuery = plainMatch[1];
        const start = pos - rawQuery.length - 1; // @
        return { start, end: pos, rawQuery, quoted: false };
    }

    _hideAtPopup() {
        if (this._atFetchTimer) {
            clearTimeout(this._atFetchTimer);
            this._atFetchTimer = null;
        }
        this._atFetchSeq++;
        this._atMatchRange = null;
        this._atParsed = null;
        this._atMatches = [];
        if (this.atPopup) this.atPopup.hidden = true;
    }

    _filterAtEntries(entries, filter) {
        const q = String(filter || '');
        const wantHidden = q.startsWith('.');
        const scored = [];
        for (const entry of entries || []) {
            const name = typeof entry?.name === 'string' ? entry.name : '';
            if (!name || name === '.' || name === '..') continue;
            const hidden = name.startsWith('.');
            const score = q ? fuzzyScore(q, name) : (hidden ? 50 : 100);
            if (score <= 0) continue;
            scored.push({
                name,
                is_dir: Boolean(entry.is_dir),
                size: entry.size,
                hidden,
                score,
            });
        }
        scored.sort((a, b) => {
            if (!q) {
                if (a.hidden !== b.hidden) return a.hidden ? 1 : -1;
                if (a.is_dir !== b.is_dir) return a.is_dir ? -1 : 1;
                return a.name.localeCompare(b.name);
            }
            if (wantHidden !== (a.hidden && !b.hidden) && a.hidden !== b.hidden && !wantHidden && b.score === a.score) {
                return a.hidden ? 1 : -1;
            }
            if (b.score !== a.score) return b.score - a.score;
            if (a.is_dir !== b.is_dir) return a.is_dir ? -1 : 1;
            return a.name.localeCompare(b.name);
        });
        return scored.slice(0, 40);
    }

    _updateAtPopup(hit = this._extractAtFileQuery()) {
        if (!this.listFiles || !hit) {
            this._hideAtPopup();
            return;
        }
        const parsed = parseAtFileQuery(hit.rawQuery, this.cwd);
        if (!parsed) {
            this._hideAtPopup();
            return;
        }
        this._atMatchRange = hit;
        this._atParsed = parsed;
        const dirKey = parsed.dirToQuery;
        const cached = this._atDirCache.get(dirKey);
        const now = Date.now();
        if (cached && (now - cached.ts) < ACP_AT_DIR_CACHE_TTL_MS) {
            if (this._atFetchTimer) {
                clearTimeout(this._atFetchTimer);
                this._atFetchTimer = null;
            }
            const filtered = this._filterAtEntries(cached.entries, parsed.filter);
            this._atMatches = filtered;
            this._renderAtPopup({ entries: filtered, resolvedCwd: cached.cwd || dirKey });
            return;
        }

        const seq = ++this._atFetchSeq;
        if (this._atFetchTimer) clearTimeout(this._atFetchTimer);
        this._renderAtPopup({ loading: true, resolvedCwd: dirKey });
        const runFetch = () => {
            this._atFetchTimer = null;
            Promise.resolve(this.listFiles(dirKey)).then((res) => {
                if (this._destroyed || seq !== this._atFetchSeq) return;
                const entries = Array.isArray(res?.entries) ? res.entries : [];
                const resolvedCwd = String(res?.cwd || dirKey || '');
                if (!res?.error) {
                    this._atDirCache.set(dirKey, { ts: Date.now(), cwd: resolvedCwd, entries });
                    if (this._atDirCache.size > 64) {
                        const oldest = this._atDirCache.keys().next().value;
                        this._atDirCache.delete(oldest);
                    }
                }
                const latestHit = this._extractAtFileQuery();
                if (!latestHit) {
                    this._hideAtPopup();
                    return;
                }
                const latestParsed = parseAtFileQuery(latestHit.rawQuery, this.cwd);
                if (!latestParsed || latestParsed.dirToQuery !== dirKey) return;
                this._atMatchRange = latestHit;
                this._atParsed = latestParsed;
                const filtered = this._filterAtEntries(entries, latestParsed.filter);
                this._atMatches = filtered;
                this._atSelectedIndex = 0;
                this._renderAtPopup({ entries: filtered, resolvedCwd });
            }).catch(() => {
                if (this._destroyed || seq !== this._atFetchSeq) return;
                this._atMatches = [];
                this._renderAtPopup({ entries: [], resolvedCwd: dirKey });
            });
        };
        // Avoid latency on direct trigger / directory drill-down; debounce rapid typing slightly.
        if (!parsed.filter) {
            runFetch();
        } else {
            this._atFetchTimer = setTimeout(runFetch, 80);
        }
    }

    _renderAtPopup({ entries = [], loading = false, resolvedCwd = '' } = {}) {
        const parsed = this._atParsed;
        if (!parsed) {
            this.atPopup.hidden = true;
            return;
        }
        this.atPopup.textContent = '';
        const header = this._node('div', 'acp-at-header');
        header.textContent = `📁 ${resolvedCwd || parsed.dirToQuery}`;
        this.atPopup.appendChild(header);

        if (loading) {
            const status = this._node('div', 'acp-at-status', this._tr('acp_at_loading', 'Loading files…'));
            this.atPopup.appendChild(status);
            this.atPopup.hidden = false;
            return;
        }
        if (!entries.length) {
            const empty = this._node('div', 'acp-at-status', this._tr('acp_at_empty', 'No matching files'));
            this.atPopup.appendChild(empty);
            this.atPopup.hidden = false;
            return;
        }
        this._atSelectedIndex = Math.min(Math.max(0, this._atSelectedIndex), entries.length - 1);
        entries.forEach((entry, idx) => {
            const btn = this._node(
                'button',
                'acp-slash-item acp-at-item'
                    + (entry.is_dir ? ' is-dir' : '')
                    + (idx === this._atSelectedIndex ? ' active' : ''),
            );
            const icon = this._node('span', 'acp-at-icon', entry.is_dir ? '📁' : '📄');
            const nameEl = this._node('span', 'acp-slash-name', entry.name + (entry.is_dir ? parsed.sep : ''));
            const metaText = entry.is_dir
                ? this._tr('acp_at_dir_badge', 'dir')
                : formatCompactFileSize(entry.size);
            const metaEl = this._node('span', 'acp-at-meta', metaText);
            btn.append(icon, nameEl, metaEl);
            btn.addEventListener('click', () => this._applyAtEntry(entry));
            this.atPopup.appendChild(btn);
        });
        this.atPopup.hidden = false;
    }

    _applyAtEntry(entry) {
        const range = this._extractAtFileQuery();
        const parsed = range ? parseAtFileQuery(range.rawQuery, this.cwd) : null;
        if (!range || !parsed || !entry?.name) return;

        const val = this.textarea.value;
        let suffix = val.slice(range.end);
        if (range.quoted && suffix.startsWith('"')) {
            suffix = suffix.slice(1);
        }
        const pathCore = parsed.displayDirPrefix + entry.name + (entry.is_dir ? parsed.sep : '');
        const needsQuote = range.quoted || /\s/.test(pathCore);

        if (entry.is_dir) {
            const inserted = (needsQuote ? '@"' : '@') + pathCore;
            this.textarea.value = val.slice(0, range.start) + inserted + suffix;
            const caret = range.start + inserted.length;
            this.textarea.setSelectionRange(caret, caret);
            this._atSelectedIndex = 0;
            this._autoResizeTextarea();
            this._syncActionButton();
            this.textarea.focus();
            this._updateAtPopup();
            return;
        }

        const inserted = needsQuote ? `@"${pathCore}"` : `@${pathCore}`;
        if (!/^\s/.test(suffix)) suffix = ' ' + suffix;
        this.textarea.value = val.slice(0, range.start) + inserted + suffix;
        const caret = range.start + inserted.length + (suffix.startsWith(' ') ? 1 : 0);
        this.textarea.setSelectionRange(caret, caret);
        this._hideAtPopup();
        this._autoResizeTextarea();
        this._syncActionButton();
        this.textarea.focus();
    }

    _setCommands(commands) {
        if (!Array.isArray(commands)) return;
        this.commands = commands;
        // 用户开始输入后，适配器才可能返回技能列表。
        if (this._slashMatchRange) this._updateSlashPopup();
    }

    _extractSlashQuery() {
        const { value, selectionStart: pos, selectionEnd } = this.textarea;
        if (this._composerComposing || pos !== selectionEnd) return null;
        const before = value.slice(0, pos);
        if (this.agentId === 'codex') {
            const startSlash = before.match(/^\s*(\/)([^\s/$]*)$/);
            if (startSlash) {
                const [, prefix, query] = startSlash;
                return { prefix, query, start: pos - query.length - 1, end: pos, atStart: true };
            }
            const midSlash = before.match(/(?:^|[\s,.;!?()[\]{}<\u2000-\u206F\u3000-\u303F\uFF00-\uFFEF])(\/)([\p{L}\p{N}._:-]*)$/u);
            if (midSlash) {
                const [, prefix, query] = midSlash;
                return { prefix, query, start: pos - query.length - 1, end: pos, atStart: false };
            }
            const dollarMatch = before.match(/(?:^|[\s,.;!?()[\]{}<\u2000-\u206F\u3000-\u303F\uFF00-\uFFEF])(\$)([\p{L}\p{N}._:-]*)$/u);
            if (dollarMatch) {
                const [, prefix, query] = dollarMatch;
                return { prefix, query, start: pos - query.length - 1, end: pos, atStart: false };
            }
            return null;
        }
        const match = before.match(/(?:^|[\s,.;!?()[\]{}<\u2000-\u206F\u3000-\u303F\uFF00-\uFFEF])(\/)([^\s/\u2000-\u206F\u3000-\u303F\uFF00-\uFFEF]*)$/);
        if (!match) return null;
        const [, prefix, query] = match;
        const start = pos - query.length - 1;
        return { prefix, query, start, end: pos, atStart: false };
    }

    _filteredSlashCommands() {
        const hit = this._extractSlashQuery();
        this._slashMatchRange = hit;
        if (!hit) return [];
        const matches = [];
        const codex = this.agentId === 'codex';
        const candidates = this.commands.filter(c => c?.input_hint !== 'omt:side-question');
        if (hit.prefix === '/' && !this.textarea.value.slice(0, hit.start).trim() && this.acpSessionId) {
            if (this.sessionCapabilities.fork && !candidates.some(c => c?.name === 'fork')) {
                candidates.unshift({ name: 'fork', description: this._tr('acp_fork_desc', 'Branch this conversation and continue here') });
            }
            if (this._hasSideQuestion()) {
                candidates.unshift({ name: 'btw', description: this._tr('acp_btw_desc', 'Ask privately without interrupting this turn') });
            }
        }
        for (const cmd of candidates) {
            if (typeof cmd?.name !== 'string' || !cmd.name) continue;
            const skill = codex && cmd.name.startsWith('$');
            if (codex) {
                if (hit.prefix === '$' && !skill) continue;
                // Codex built-in slash commands only work at prompt start; skills work anywhere via `/` or `$`.
                if (hit.prefix === '/' && !hit.atStart && !skill) continue;
            }
            const name = codex ? cmd.name.replace(/^[/$]/, '') : cmd.name;
            if (!name || (codex && /[\s/$]/.test(name))) continue;
            const description = codex && cmd.input_hint
                ? [cmd.input_hint, cmd.description].filter(Boolean).join(' · ')
                : String(cmd.description || '');
            const score = Math.max(fuzzyScore(hit.query, name), Math.floor(fuzzyScore(hit.query, description) * 0.4));
            if (score > 0) {
                matches.push({
                    label: hit.prefix + name,
                    kind: codex ? (skill ? 'skill' : 'command') : '',
                    wireLabel: codex && skill && hit.prefix === '/' ? '$' + name : '',
                    description,
                    score,
                });
            }
        }
        // Expose `/fast` in slash autocomplete whenever the session advertises
        // a `fast-mode` speed config option (e.g. Codex Fast mode) and the agent
        // did not already publish a `/fast` command.
        const fastOpt = this._getSpeedConfigOptions().find(o => o.id === 'fast-mode' || o.id === 'fast')
            || this._getSpeedConfigOptions()[0] || null;
        if (fastOpt && hit.prefix === '/' && hit.atStart
            && !matches.some(m => m.label.toLowerCase() === '/fast')) {
            const desc = this._tr('acp_fast_slash_desc', 'Toggle Fast mode (on / off)');
            const score = Math.max(fuzzyScore(hit.query, 'fast'), Math.floor(fuzzyScore(hit.query, desc) * 0.4));
            if (score > 0) {
                matches.push({
                    label: '/fast',
                    kind: codex ? 'command' : '',
                    wireLabel: '',
                    description: desc,
                    score,
                });
            }
        }
        return matches.sort((a, b) => {
            if (b.score !== a.score) return b.score - a.score;
            if (a.kind !== b.kind) return a.kind === 'command' ? -1 : 1;
            return a.label.localeCompare(b.label);
        }).slice(0, 30);
    }

    _applySlashCommand(cmd) {
        const range = this._extractSlashQuery();
        if (!range || !cmd.label.startsWith(range.prefix)) return;
        const val = this.textarea.value;
        const remaining = cmd.label.slice(range.query.length + 1);
        let suffix = val.slice(range.end);
        if (remaining && suffix.startsWith(remaining)) suffix = suffix.slice(remaining.length);
        if (!/^\s/.test(suffix)) suffix = ' ' + suffix;
        this.textarea.value = val.slice(0, range.start) + cmd.label + suffix;
        const caret = range.start + cmd.label.length + (suffix.startsWith(' ') ? 1 : 0);
        this.textarea.setSelectionRange(caret, caret);
        this._slashMatchRange = null;
        this.slashPopup.hidden = true;
        this._autoResizeTextarea();
        this._syncActionButton();
        this.textarea.focus();
    }

    _updateSlashPopup(matches = this._filteredSlashCommands()) {
        if (!matches.length) {
            this.slashPopup.hidden = true;
            return;
        }
        this._slashSelectedIndex = Math.min(this._slashSelectedIndex, matches.length - 1);
        this.slashPopup.textContent = '';
        matches.forEach((cmd, idx) => {
            const btn = this._node('button', 'acp-slash-item' + (idx === this._slashSelectedIndex ? ' active' : ''));
            if (cmd.kind) btn.dataset.cmdKind = cmd.kind;
            const nameEl = this._node('span', 'acp-slash-name', cmd.label);
            btn.appendChild(nameEl);
            if (cmd.kind === 'command' || cmd.kind === 'skill') {
                const badgeText = cmd.kind === 'skill'
                    ? this._tr('acp_slash_kind_skill', 'SKILL')
                    : this._tr('acp_slash_kind_command', 'CMD');
                const kindEl = this._node('span', `acp-slash-kind is-${cmd.kind}`, badgeText);
                if (cmd.wireLabel) kindEl.title = `→ ${cmd.wireLabel}`;
                btn.appendChild(kindEl);
            }
            const descEl = this._node('span', 'acp-slash-desc', cmd.description || '');
            btn.appendChild(descEl);
            btn.addEventListener('click', () => this._applySlashCommand(cmd));
            this.slashPopup.appendChild(btn);
        });
        this.slashPopup.hidden = false;
    }

    _hasSideQuestion() {
        return this.agentId === 'claude' && this.commands.some(c => c?.name === 'btw' && c.input_hint === 'omt:side-question');
    }

    _closeSidePanel() {
        clearTimeout(this._sideTimer);
        this._sideRequest = null;
        this._editForkConfirmOpen = false;
        this.sidePanel.hidden = true;
        this.sidePanel.onkeydown = null;
        this.sidePanel.replaceChildren();
    }

    _sideAnswer(ev) {
        if (!this._sideRequest || ev.request_id !== this._sideRequest) return;
        clearTimeout(this._sideTimer);
        this._sideRequest = null;
        const body = this.sidePanel.querySelector('.acp-side-body');
        if (/<\s*[|｜]?\s*DSML\s*[|｜]/i.test(ev.answer || ev.error || '')
            || ev.error?.includes('The model returned a tool request instead of an answer.')) {
            body.textContent = this._tr('acp_side_tool_reply', 'The model tried to use a tool. Side questions can only use existing conversation context.');
        } else if (ev.error) {
            body.textContent = ev.error;
        } else {
            body.replaceChildren(renderSafeMarkdown(ev.answer || '', {
                doc: this.doc, openExternalUrl: this.openExternalUrl, openFilePath: this.openFilePath,
                copyText: this.copyText, t: (k, fb) => this._tr(k, fb),
            }));
        }
        body.scrollTop = 0;
    }

    _sessionAction(text, fork, question) {
        if ((this.agentId === 'pi' || this.agentId === 'claude') && !this._history.hasOlder
            && !this.items.some(item => item.kind === 'user' || item.kind === 'assistant')) {
            this.showToast?.(this._tr('acp_action_empty', 'Send a message first.'));
            return false;
        }
        if (fork && question) {
            this.showToast?.(this._tr('acp_fork_usage', 'Send /fork on its own, then type in the new branch.'));
            return false;
        }
        if (this._sideRequest || this.isFrozen() || !this.acpSessionId || this.pendingAttachments.length
            || this.editingLastMessage || (fork && this._isTurnBusy())) {
            this.showToast?.(this._tr('acp_action_blocked', 'Wait for pending work and send the command separately without attachments.'));
            return false;
        }
        if (!fork && !question) {
            this.showToast?.(this._tr('acp_btw_usage', 'Type a question after /btw'));
            this.textarea.focus();
            return false;
        }
        const sid = this.acpSessionId;
        const panel = this.sidePanel;
        const title = this._node('strong', '', fork ? this._tr('acp_resume_mode_fork', 'Fork') : '/btw');
        const close = this._node('button', 'acp-popover-btn', '×');
        close.setAttribute('aria-label', this._tr('close', 'Close'));
        close.onclick = () => this._closeSidePanel();
        panel.onkeydown = e => {
            if (e.key === 'Escape') {
                e.stopPropagation();
                this._closeSidePanel();
                this.textarea.focus();
            }
        };
        const body = this._node('div', 'acp-side-body acp-assistant-body', fork
            ? this._tr('acp_fork_confirm', 'Continue in a branch here. The original remains available in History.')
            : this._tr('acp_btw_wait', 'Asking separately…'));
        panel.replaceChildren(title, close, body);
        panel.hidden = false;
        this.slashPopup.hidden = true;
        const submit = async () => {
            if (sid !== this.acpSessionId || this.isFrozen() || (fork && (this._isTurnBusy()
                || this.textarea.value.trim() !== text || this.pendingAttachments.length))) {
                this._closeSidePanel();
                return false;
            }
            const id = 'side-' + Date.now() + '-' + Math.random().toString(36).slice(2);
            this._sideRequest = id;
            const cmd = fork ? { op: 'load_session', session_id: sid, cwd: this.cwd || '', fork: true }
                : { op: 'side_question', session_id: sid, request_id: id, question };
            try {
                if (await this.sendCommand(cmd) === false) throw new Error();
            } catch {
                if (this._sideRequest === id) this._sideAnswer({ request_id: id, error: this._tr('acp_side_failed', 'Could not send. Try again.') });
                return false;
            }
            if (this._destroyed) return false;
            if (this.textarea.value.trim() === text) {
                this.textarea.value = '';
                this._autoResizeTextarea();
                this._syncActionButton();
            }
            if (this.composerFullscreen) this._setComposerFullscreen(false);
            if (this._sideRequest !== id) return true;
            if (fork) this._closeSidePanel();
            else this._sideTimer = setTimeout(() => this._sideAnswer({ request_id: id,
                error: this._tr('acp_side_timeout', 'Side question timed out. Try again.') }), 100000);
            return true;
        };
        if (!fork) {
            title.textContent = '/btw · ' + question;
            return submit();
        }
        const confirm = this._node('button', 'acp-popover-btn primary', this._tr('acp_exited_fork_current', 'Fork session'));
        confirm.onclick = async () => {
            confirm.disabled = true;
            if (!await submit()) confirm.disabled = false;
        };
        panel.append(confirm);
        close.focus();
        return false;
    }

    _confirmForkEditLastMessage() {
        if (!this.editingLastMessage || this._isRunningTurn() || this.isFrozen()) return false;
        const panel = this.sidePanel;
        const title = this._node('strong', '', this._tr('acp_edit_fork_confirm_title', 'Branch to edit previous message'));
        const close = this._node('button', 'acp-popover-btn', '×');
        close.type = 'button';
        close.setAttribute('aria-label', this._tr('close', 'Close'));
        close.onclick = () => {
            this._closeSidePanel();
            this.textarea.focus();
        };
        panel.onkeydown = e => {
            if (e.key === 'Escape') {
                e.stopPropagation();
                this._closeSidePanel();
                this.textarea.focus();
            }
        };
        const body = this._node('div', 'acp-side-body acp-assistant-body', this._tr(
            'acp_edit_fork_confirm_body',
            'Editing the previous message will branch into a new session from before that turn. The original session remains in History, and local file edits will not be reverted automatically.'
        ));
        const cancelBtn = this._node('button', 'acp-popover-btn', this._tr('cancel', 'Cancel'));
        cancelBtn.type = 'button';
        cancelBtn.onclick = () => {
            this._closeSidePanel();
            this.textarea.focus();
        };
        const confirmBtn = this._node('button', 'acp-popover-btn primary acp-edit-fork-confirm-btn', this._tr('acp_edit_fork_confirm_btn', 'Branch & Send'));
        confirmBtn.type = 'button';
        confirmBtn.onclick = () => {
            this._closeSidePanel();
            void this._submitPrompt(null, null, true);
        };
        panel.replaceChildren(title, close, body, cancelBtn, confirmBtn);
        panel.hidden = false;
        this._editForkConfirmOpen = true;
        this.slashPopup.hidden = true;
        confirmBtn.focus();
        return false;
    }

    _submitPrompt(overrideText = null, deliveryOverride = null, confirmFork = false) {
        if (this._newSessionRequest || this.agentState === 'resuming') return false;
        if (overrideText === null && this._sendingPrompt) return false;
        const text = overrideText !== null ? String(overrideText).trim() : this.textarea.value.trim();
        if (overrideText === null && (this._uploadingBatch || this.pendingAttachments.some(a => a.uploading || a.reading))) {
            return false;
        }
        if (this.agentState === 'exited' || this.agentState === 'starting') return false;
        const action = overrideText === null && /^\/(btw|fork)(?:\s+([\s\S]*))?$/.exec(text);
        if (action) {
            const fork = action[1] === 'fork';
            if (fork ? this.sessionCapabilities.fork : this._hasSideQuestion()) {
                return this._sessionAction(text, fork, action[2] || '');
            }
            if (!this.commands.some(c => c?.name === action[1])) {
                this.showToast?.(this._tr('acp_action_missing', 'This session does not offer that command.'));
                return false;
            }
        }
        if (this._isRunningTurn() && !this.omtcCapabilities?.queue) {
            if (this._syncingFromCachePreview && !this._historyAttached && !this._omtcCapabilitiesKnown) {
                this.scheduleHistorySync(0);
                this.showToast?.(this._tr('acp_history_connecting', 'Connecting to device…'));
                return false;
            }
            this.showError(this._tr('acp_queue_unsupported_hint', 'Upgrade omtc on this device to queue messages while running'));
            return false;
        }
        if (overrideText === null && Boolean(this.editingLastMessage) && !this._isRunningTurn()
            && this.editLastMessageMode === 'fork' && !confirmFork
            && (text || this.pendingAttachments.length > 0)) {
            return this._confirmForkEditLastMessage();
        }
        if (overrideText === null && this.pendingAttachments.length > 0) {
            const needUpload = this.pendingAttachments.filter(a => !a.path && a.file);
            if (needUpload.length > 0) {
                if (typeof this.uploadAttachment === 'function') {
                    return this._uploadPendingAttachmentsBeforeSend(needUpload).then((ok) => {
                        if (!ok) return false;
                        return this._submitPromptAfterUploads(overrideText, deliveryOverride, confirmFork);
                    });
                }
                const unsupported = needUpload.find(a => !a.data_b64);
                if (unsupported) {
                    this.showError(this._tr('acp_attach_upload_failed', 'Failed to upload attachment: {name}', { name: unsupported.name }));
                    return false;
                }
            }
        }
        return this._submitPromptAfterUploads(overrideText, deliveryOverride, confirmFork);
    }

    _submitPromptAfterUploads(overrideText = null, deliveryOverride = null, confirmFork = false) {
        if (this._newSessionRequest || this.agentState === 'resuming') return false;
        if (overrideText === null && this._sendingPrompt) return false;
        const text = overrideText !== null ? String(overrideText).trim() : this.textarea.value.trim();
        const selectedAttachments = overrideText !== null
            ? []
            : this.pendingAttachments.filter(a => !a.uploading && (a.path || a.data_b64));
        const sentAttachmentIds = new Set(selectedAttachments.map(a => a.id));
        const readyAttachments = selectedAttachments.map(a => ({
            kind: a.kind,
            name: a.name,
            path: a.path || undefined,
            mime_type: a.mime_type || undefined,
            data_b64: a.path ? undefined : (a.data_b64 || undefined),
        }));
        if ((!text && !readyAttachments.length) || this.agentState === 'exited' || this.agentState === 'starting') return false;
        if (this._isRunningTurn() && !this.omtcCapabilities?.queue) {
            if (this._syncingFromCachePreview && !this._historyAttached && !this._omtcCapabilitiesKnown) {
                this.scheduleHistorySync(0);
                this.showToast?.(this._tr('acp_history_connecting', 'Connecting to device…'));
                return false;
            }
            this.showError(this._tr('acp_queue_unsupported_hint', 'Upgrade omtc on this device to queue messages while running'));
            return false;
        }
        // Handle `/fast`, `/fast on`, `/fast off` directly via ACP `set_config`
        // whenever the session exposes a `fast-mode` speed config option.
        if (!readyAttachments.length && /^\/fast(?:\s+(on|off))?$/i.test(text)) {
            const fastOpt = this._getSpeedConfigOptions().find(o => o.id === 'fast-mode' || o.id === 'fast')
                || this._getSpeedConfigOptions()[0] || null;
            if (fastOpt) {
                const arg = text.split(/\s+/)[1]?.toLowerCase() || '';
                const forceEnable = arg === 'on' ? true : (arg === 'off' ? false : null);
                this._toggleSpeedConfigOption(fastOpt, forceEnable);
                if (overrideText === null) {
                    this.textarea.value = '';
                    this._autoResizeTextarea();
                    this._hideAtPopup();
                    this.slashPopup.hidden = true;
                    this._syncActionButton();
                }
                return true;
            }
        }

        let finalText = this.agentId === 'codex'
            ? rewriteCodexSlashSkills(text, this.commands)
            : text;
        const isEditingLast = overrideText === null && Boolean(this.editingLastMessage) && !this._isRunningTurn();
        if (isEditingLast && this.editLastMessageMode === 'fork' && !confirmFork) {
            return this._confirmForkEditLastMessage();
        }
        const uiReqId = 'ui-' + Date.now().toString(36) + '-' + Math.random().toString(36).slice(2, 8);
        const payload = isEditingLast
            ? {
                op: 'edit_last_message',
                text: finalText,
                client_req_id: uiReqId,
                ...(this.editLastMessageMode === 'fork' ? { confirm_fork: true } : {}),
            }
            : { op: 'prompt', text: finalText, client_req_id: uiReqId };
        if (readyAttachments.length) {
            if (this.omtcCapabilities?.attachments) {
                payload.attachments = readyAttachments;
            } else {
                // Backward compatibility with pre-5.5.0 omtc that only reads `text`:
                // EVERY attachment must have an uploaded device path so we never
                // drop inline images or wipe unsent attachments from the draft.
                const missingUpload = readyAttachments.find(a => !a.path);
                if (missingUpload) {
                    this.showError(this._tr(
                        'acp_attach_upload_required',
                        'Attachment "{name}" must be uploaded before sending to this device.',
                        { name: missingUpload.name }
                    ));
                    return false;
                }
                const pathLines = readyAttachments.map(a => `[Attached ${a.kind}: ${a.path}]`);
                finalText = [finalText, ...pathLines].filter(Boolean).join('\n');
                payload.text = finalText;
            }
        }
        if (!isEditingLast) {
            if (deliveryOverride) {
                payload.delivery = deliveryOverride;
            } else if (this._isRunningTurn()) {
                payload.delivery = 'queue';
            }
        }
        if (payload.delivery === 'queue') {
            this._queuedDrafts.set(uiReqId, {
                text: finalText,
                attachments: selectedAttachments.map((att) => ({ ...att, uploading: false })),
            });
            while (this._queuedDrafts.size > 32) {
                const oldestKey = this._queuedDrafts.keys().next().value;
                this._queuedDrafts.delete(oldestKey);
            }
        }
        if (overrideText === null) {
            this._inflightPromptDrafts.set(uiReqId, {
                text,
                attachments: selectedAttachments.map((att) => ({ ...att, uploading: false })),
                editingLast: isEditingLast ? { ...this.editingLastMessage } : null,
            });
            while (this._inflightPromptDrafts.size > 32) {
                const oldestKey = this._inflightPromptDrafts.keys().next().value;
                this._inflightPromptDrafts.delete(oldestKey);
            }
        }

        // Enforce strict serialized payload budget well below the 2 MiB v3 WS frame limit.
        const serializedBytes = new TextEncoder().encode(JSON.stringify(payload)).length;
        if (serializedBytes > 1_500_000) {
            this._inflightPromptDrafts.delete(uiReqId);
            this._queuedDrafts.delete(uiReqId);
            this.showError(this._tr(
                'acp_payload_too_large',
                'Message with inline attachments exceeds transport size limit; remove some attachments or retry upload.'
            ));
            return false;
        }

        if (overrideText === null) {
            const prevQueueLen = (this.queuedPrompts || []).length;
            const timer = setTimeout(() => {
                if (this._destroyed || this._sendingPrompt?.reqId !== uiReqId) return;
                this._failSendingPrompt(uiReqId, {
                    toastMsg: this._tr('acp_send_timeout', 'No confirmation received yet; your message is still in the input box.'),
                });
            }, 20_000);
            this._sendingPrompt = {
                reqId: uiReqId,
                text,
                sentAttachmentIds,
                isQueue: payload.delivery === 'queue',
                prevQueueLen,
                timer,
            };
            this._syncActionButton();
        }

        const result = this.sendCommand(payload);
        const onTransportSent = () => {
            this.autoFollow = true;
            this._unreadNewCount = 0;
            this._syncJumpBottomButton();
            this._scrollToBottom(true);
        };
        const onTransportFailed = () => {
            const errMsg = this._tr('acp_send_failed', 'Failed to send message; connection may be offline.');
            if (overrideText === null) {
                this._failSendingPrompt(uiReqId, { errorMsg: errMsg });
            } else {
                this._inflightPromptDrafts.delete(uiReqId);
                this._queuedDrafts.delete(uiReqId);
                this.showError(errMsg);
            }
        };
        if (result === false) {
            onTransportFailed();
            return false;
        }
        if (result && typeof result.then === 'function') {
            return result.then((ok) => {
                if (ok === false) {
                    onTransportFailed();
                    return false;
                }
                onTransportSent();
                return true;
            }).catch(() => {
                onTransportFailed();
                return false;
            });
        }
        onTransportSent();
        return true;
    }

    _applyConfigOptions(opts) {
        if (!Array.isArray(opts)) return;
        this.configOptions = opts;
        const mode = opts.find(o => o?.category === 'mode' && Array.isArray(o.options));
        const modes = [];
        for (const item of mode?.options || []) {
            const grouped = Array.isArray(item?.options);
            const group = grouped && (item.name || item.group);
            for (const opt of grouped ? item.options : [item]) {
                const id = String(opt?.value ?? opt?.id ?? '');
                if (!id) continue;
                const name = String(opt.name || opt.label || id);
                modes.push({ id, name: group ? `${group} / ${name}` : name, description: String(opt.description || '') });
            }
        }
        if (modes.length) {
            this.modeConfigId = String(mode.id || '');
            this.modes = modes;
            const cur = mode.currentValue ?? mode.current_value;
            if (typeof cur === 'string' && cur) this.currentMode = cur;
        } else if (this.modeConfigId) {
            this.modeConfigId = '';
            this.modes = [];
            this.currentMode = '';
            if (!this.permMenu.hidden) this._renderMenu();
        }
    }

    _activeProviderLabel() {
        if (!this.providerId) return '';
        const prov = (this.availableProviders || []).find(p => p && String(p.id || '') === this.providerId);
        return String((prov && prov.name) || this.providerId || '').trim();
    }

    _formatModelDisplayName(rawName, providerLabel = this._activeProviderLabel()) {
        const text = String(rawName || '').trim();
        if (!text) return '';
        // Replace internal omtc local-proxy provider identifiers (`omt-proxy`
        // for Pi/OpenCode/Qoder/Antigravity, `omt_proxy` for Codex) with the
        // user-visible provider display name, keeping the underlying model ID
        // intact for protocol commands.
        const prefixed = text.match(/^omt[-_]proxy\s*\/\s*(.+)$/i);
        if (prefixed) {
            const rest = prefixed[1].trim();
            return providerLabel ? `${providerLabel} / ${rest}` : rest;
        }
        if (/^omt[-_]proxy$/i.test(text)) {
            return providerLabel || text;
        }
        if (/\(\s*omt[-_]proxy\s*\)$/i.test(text)) {
            return providerLabel
                ? text.replace(/\(\s*omt[-_]proxy\s*\)$/i, `(${providerLabel})`)
                : text.replace(/\s*\(\s*omt[-_]proxy\s*\)$/i, '').trim();
        }
        return text;
    }

    _getModelSummary() {
        const cfg = this.configOptions.find(o => o && (o.category === 'model' || o.id === 'model'));
        const models = this.models;
        const id = String(this.selectedModelId || (cfg
            ? cfg.currentValue || cfg.current_value
            : models?.currentModelId || models?.current_model_id) || '');
        const list = cfg ? cfg.options
            : (Array.isArray(models?.availableModels) ? models.availableModels : models?.available_models);
        const providerLabel = this._activeProviderLabel();
        const rawFallback = id || (cfg || models ? '' : providerLabel || this.agentName || 'Agent');
        const fallback = this._formatModelDisplayName(rawFallback, providerLabel);
        const claude = this.agentId === 'claude' && !this.providerId;
        const actual = claude ? this._responseModel || '' : '';
        const cached = this._modelSummary;
        if (cached && cached.actual === actual && cached.claude === claude && cached.list === list
            && cached.cfg === cfg && cached.id === id && cached.fallback === fallback
            && cached.providerLabel === providerLabel) {
            return cached;
        }
        const options = Array.isArray(list) ? list.map(o => {
            const value = String((cfg ? o?.value ?? o?.id : o?.modelId || o?.id) ?? '');
            let name = String(o?.name || (cfg && o?.label) || value);
            if (claude) {
                // Keep the selectable alias intact. The SDK often puts the version only in description.
                const reported = value === id && actual.match(/^claude-([a-z]+)-(\d+)[.-](\d+)(?:-|$)/i);
                const version = reported
                    ? reported[1][0].toUpperCase() + reported[1].slice(1) + ' ' + reported[2] + '.' + reported[3]
                    : String(o?.description || '').match(/\b(?:Opus|Sonnet|Haiku|Fable) \d+(?:\.\d+)?\b/i)?.[0];
                if (value === 'default' && version) name = version + ' · ' + this._tr('acp_model_default', 'Default');
                else if (version && /^(Opus|Sonnet|Haiku|Fable)(?:\s|$)/i.test(name)) {
                    name = name.replace(/^[a-z]+(?: \d+(?:\.\d+)?)?/i, version);
                }
            }
            name = this._formatModelDisplayName(name, providerLabel);
            return { id: value, name };
        }).filter(o => o.id) : [];
        const name = options.find(o => o.id === id)?.name || fallback;
        this._modelSummary = { id, name, options, actual, claude, providerLabel, configId: cfg ? String(cfg.id || 'model') : '', list, cfg, fallback };
        return this._modelSummary;
    }

    isCacheHydrated() {
        return !!this._cacheHydrated;
    }

    getDeltaSyncCursor() {
        return {
            afterSeq: Number(this.lastSeq || 0),
            historyEpoch: this.historyEpoch || '',
        };
    }

    hasSettledHistory() {
        return this._historyAttached;
    }

    needsHistorySync() {
        return Boolean(this._history?.waiting || this._historyRecovering || this._pendingHistorySync);
    }

    _clearTransientStateProbe() {
        if (this._transientProbeTimer) {
            clearTimeout(this._transientProbeTimer);
            this._transientProbeTimer = null;
        }
    }

    _armTransientStateProbe() {
        this._clearTransientStateProbe();
        if (this._destroyed || this.inSnapshot || this.reconnectState
            || this._pendingHistorySync || this._resyncTimer
            || (this.agentState !== 'starting' && this.agentState !== 'resuming')) {
            return;
        }
        const delayMs = Math.min(Math.round(12000 * Math.pow(1.5, this._transientProbeAttempt)), 30000);
        this._transientProbeTimer = setTimeout(() => {
            this._transientProbeTimer = null;
            if (this._destroyed || this.inSnapshot || this.reconnectState
                || this._pendingHistorySync || this._resyncTimer
                || (this.agentState !== 'starting' && this.agentState !== 'resuming')) {
                return;
            }
            this._transientProbeAttempt = Math.min(this._transientProbeAttempt + 1, 4);
            this.scheduleHistorySync(0);
        }, delayMs);
    }

    _clearSyncWatchdog() {
        if (this._syncWatchdogTimer) {
            clearTimeout(this._syncWatchdogTimer);
            this._syncWatchdogTimer = null;
        }
    }

    _armSyncWatchdog(ticket) {
        this._clearSyncWatchdog();
        const delayMs = Math.min(Math.round(4000 * Math.pow(1.5, this._syncWatchdogAttempt)), 15000);
        this._syncWatchdogTimer = setTimeout(() => {
            this._syncWatchdogTimer = null;
            if (this._destroyed || this.inSnapshot || this.reconnectState || this._pendingHistorySync !== ticket) {
                return;
            }
            this._syncWatchdogAttempt = Math.min(this._syncWatchdogAttempt + 1, 5);
            this._pendingHistorySync = null;
            if ((this._syncWatchdogAttempt === 2 || this._syncWatchdogAttempt === 5)
                && this.onSyncStalled?.() === true) {
                return;
            }
            this.scheduleHistorySync(0);
        }, delayMs);
    }

    _clearSnapshotStallWatchdog() {
        if (this._snapshotStallTimer) {
            clearTimeout(this._snapshotStallTimer);
            this._snapshotStallTimer = null;
        }
    }

    _armSnapshotStallWatchdog() {
        this._clearSnapshotStallWatchdog();
        this._snapshotStallTimer = setTimeout(() => {
            this._snapshotStallTimer = null;
            if (this._destroyed || !this.inSnapshot) return;
            this.inSnapshot = false;
            this._snapshotContinuesHistory = false;
            this._snapshotExpectedSeq = 0;
            this._snapshotGapDetected = false;
            this._discardIncompleteSnapshot();
            this._scheduleCacheFlush(true);
            this._snapshotStallCount = Math.min(this._snapshotStallCount + 1, 5);
            if ((this._snapshotStallCount === 2 || this._snapshotStallCount === 5)
                && this.onSyncStalled?.() === true) {
                return;
            }
            this.scheduleHistorySync(250);
        }, 10000);
    }

    getHistorySyncCommand() {
        const after = this._unconfirmedHistory || (!this._historyAttached && this._cachePreviewIncomplete) ? 0 : this.lastSeq;
        const cmd = { op: 'sync', after_seq: after, history_page_size: ACP_HISTORY_PAGE_SIZE };
        if (this.historyEpoch) cmd.history_epoch = this.historyEpoch;
        if (this._historyAttached && cmd.after_seq && cmd.history_epoch) cmd.resume_history = true;
        return cmd;
    }

    ensureCacheHydrated() {
        if (this._cacheHydrated) return Promise.resolve(true);
        if (this._hydrationPromise) return this._hydrationPromise;
        const generation = this._history.generation;
        const hydrate = async () => {
            if (!this._historyCache || !this.sessionId) return false;
            const apply = rec => {
                if (generation !== this._history.generation || this._cacheDisabled || this._destroyed) return false;
                if (rec) this._rememberArchiveState(rec);
                return this._showCachePreview(rec);
            };
            const rec = await this._historyCache.load(this.sessionId);
            const shown = apply(rec);
            if (rec?.legacyArchive) {
                void this._historyCache.migrateLegacy(this.sessionId).then(async archive => {
                    if (!archive || this._cacheDisabled || this._destroyed) return;
                    this._rememberArchiveState(archive);
                    if (!shown && generation === this._history.generation) apply(await this._historyCache.load(this.sessionId));
                }).catch(() => {});
            }
            return shown;
        };
        this._hydrationPromise = hydrate().catch(() => false).finally(() => {
            this._cacheHydrated = true;
        });
        return this._hydrationPromise;
    }

    async sendHistorySync(send = this.sendCommand) {
        if (this._resyncTimer) {
            clearTimeout(this._resyncTimer);
            this._resyncTimer = null;
        }
        const ticket = { id: String(++this._historySyncCounter), checkpoint: undefined };
        this._pendingHistorySync = ticket;
        this._clearSyncWatchdog();
        if (!this._cacheDisabled && this._historyCache) {
            // IndexedDB cache is purely an accelerator; cap checkpoint wait so storage contention never blocks live sync.
            let ckptTimer = null;
            const timedOut = Symbol('ckpt-timeout');
            const res = await Promise.race([
                this._historyCache.subscriptionCheckpoint(this.sessionId).catch(() => undefined),
                new Promise((resolve) => {
                    ckptTimer = setTimeout(() => resolve(timedOut), 150);
                }),
            ]);
            if (ckptTimer) clearTimeout(ckptTimer);
            if (res === timedOut) {
                ticket.checkpoint = undefined;
                ticket.checkpointTimedOut = true;
            } else {
                ticket.checkpoint = res;
            }
        }
        if (this._destroyed || this._pendingHistorySync !== ticket) return true;
        const sent = await send({ ...this.getHistorySyncCommand(), sync_request_id: ticket.id });
        if (sent === false && this._pendingHistorySync === ticket) {
            this._pendingHistorySync = null;
        } else if (!this._destroyed && this._pendingHistorySync === ticket && !this.inSnapshot && !this.reconnectState) {
            this._armSyncWatchdog(ticket);
        }
        return sent;
    }

    _showCachePreview(rec) {
        if (this.lastSeq || this.inSnapshot || !rec?.historyEpoch) return false;
        this._knownCacheMissing = rec.missingRanges || [];
        this._knownCacheMissingDetails = rec.missingDetails || [];
        this._setCacheIssue(rec.cacheIssue, this._knownCacheMissing, this._knownCacheMissingDetails);
        if (!isContiguousPage(rec.events, rec.lastSeq + 1, ACP_HISTORY_PAGE_SIZE)) return false;
        this._cachePreviewIncomplete = rec.unsavedThrough > rec.lastSeq;
        this._syncingFromCachePreview = true;
        this.historyEpoch = this._history.epoch = rec.historyEpoch;
        this._history.localFloor = rec.localFloor || rec.events[0].seq;
        if (Number.isSafeInteger(rec.historyFloor) && rec.historyFloor > 0) {
            this._history.remoteFloor = Math.max(this._history.remoteFloor, rec.historyFloor);
        }
        this.inSnapshot = true;
        try {
            for (const env of rec.events) this._applyWireEvent(env, true);
        } finally {
            this.inSnapshot = false;
        }
        this.pendingPerms.clear();
        this.render();
        return true;
    }

    disableCacheWrites() {
        this._cacheDisabled = true;
        this._history.cancel();
        this._history.cache = null;
        this._pageJob = null;
        this._cacheQueue.length = 0;
        this._cacheWriteState = null;
        this._unsavedArchiveRetries = [];
        this._archiveExport?.abort();
        clearTimeout(this._cacheFlushTimer);
        this._cacheFlushTimer = null;
        return Promise.allSettled(this._cacheWrites);
    }

    _historyNotice(el, message, details, dismiss) {
        const label = this._node('span', 'acp-notice-label', message);
        const info = this._node('button', 'acp-notice-info', '?');
        const close = this._node('button', 'acp-notice-close', '×');
        info.type = close.type = 'button';
        info.setAttribute('aria-label', this._tr('acp_history_explain', 'History details'));
        close.setAttribute('aria-label', this._tr('close', 'Close'));
        const body = this._node('div', 'acp-notice-details', details);
        body.hidden = true;
        info.setAttribute('aria-expanded', 'false');
        info.onclick = () => this._withHistoryAnchor(() => {
            body.hidden = !body.hidden;
            info.setAttribute('aria-expanded', String(!body.hidden));
        });
        close.onclick = () => this._withHistoryAnchor(() => {
            el.hidden = true;
            dismiss();
        });
        el.replaceChildren(label, info, close, body);
        el.hidden = false;
    }

    _setCacheIssue(issue = '', missing = [], missingDetails = []) {
        this._cacheIssue = issue || (missing.length || missingDetails.length ? 'missing' : '');
        const kind = issue || (missing.length ? 'messages' : missingDetails.length ? 'details' : '');
        const status = issue === 'capacity'
            ? this._tr('acp_history_cache_full', 'Local history storage is full. New messages may be unavailable offline.')
            : issue ? this._tr('acp_history_cache_failed', 'History could not be saved locally. You can keep chatting.')
            : missing.length ? this._tr('acp_history_messages_offline', 'Some messages may be unavailable offline.')
            : this._tr('acp_history_details_offline', 'Some tool results or thoughts may be unavailable offline.');
        const describe = (ranges, key, fallback) => {
            if (!ranges.length) return '';
            const display = ranges.slice(0, 6).map(({ from, to }) => from === to ? String(from) : `${from}–${to}`);
            if (ranges.length > display.length) display.push('…');
            return this._tr(key, fallback, { ranges: display.join(', ') });
        };
        const el = this.cacheNotice;
        if (!kind) this._dismissedCacheIssue = null;
        const key = kind && JSON.stringify([this.historyEpoch, kind]);
        if (!key || key === this._dismissedCacheIssue) {
            if (!el.hidden) this._withHistoryAnchor(() => { el.hidden = true; });
            return;
        }
        const details = [
            this._tr('acp_history_local_help', 'This affects the copy on this device. Reconnect to load history still available on the remote device.'),
            describe(missing, 'acp_history_cache_missing', 'Missing records: {ranges}.'),
            describe(missingDetails, 'acp_history_cache_missing_details', 'Missing details: {ranges}.'),
        ].filter(Boolean).join(' ');
        if (!el.hidden && el.dataset.issue === key) {
            const body = el.querySelector('.acp-notice-details');
            if (body.textContent !== details) body.textContent = details;
            return;
        }
        this._withHistoryAnchor(() => {
            el.dataset.issue = key;
            this._historyNotice(el, status, details, () => { this._dismissedCacheIssue = key; });
        });
    }

    canExportHistoryArchive() {
        if (!this.saveHistoryArchive || this._cacheDisabled || this._destroyed) return false;
        const { archiveAvailable, cacheAvailable } = this._archiveState || {};
        return Boolean(
            archiveAvailable
            || cacheAvailable
            || this._cacheWriteState?.retry?.length
            || this._unsavedArchiveRetries?.length
            || this.lastSeq > 0
            || this.items.length > 0,
        );
    }

    exportHistoryArchive() {
        return this._exportHistoryArchive(true);
    }

    async _exportHistoryArchive(includeCurrent = false) {
        if (!this.saveHistoryArchive || this._archiveExport || this._cacheDisabled || this._destroyed) return false;
        const request = new AbortController();
        this._archiveExport = request;
        try {
            // Flush queued live events and wait for in-flight IDB writes so freshly received turns are included.
            this._scheduleCacheFlush(true);
            if (this._cacheWrites.size) {
                await Promise.allSettled(Array.from(this._cacheWrites));
            }
            if (request.signal.aborted) return false;
            const state = this._cacheWriteState;
            const pending = state?.retry.slice() || [];
            const previousPending = (this._unsavedArchiveRetries || []).slice();
            const saved = this._historyCache
                ? await this._historyCache.exportArchives(this.sessionId, Boolean(includeCurrent || this._cacheIssue))
                : null;
            if (request.signal.aborted) return false;
            if (!saved && !pending.length && !previousPending.length) {
                const archive = this._historyCache ? await this._historyCache.archiveState(this.sessionId) : null;
                if (request.signal.aborted) return false;
                if (archive) this._rememberArchiveState(archive);
                throw new Error('history_unavailable');
            }
            const archive = saved || { version: 1, sessionId: this.sessionId, archives: [] };
            for (const prev of previousPending) {
                if (prev.events?.length) {
                    archive.archives.push({
                        source: 'unsaved_previous_epoch',
                        historyEpoch: prev.epoch,
                        missingRanges: prev.missing || [],
                        events: prev.events,
                    });
                }
            }
            if (pending.length) {
                archive.archives.push({ source: 'unsaved_current_epoch', historyEpoch: state.epoch,
                    missingRanges: state.missing, events: pending });
            }
            await this.saveHistoryArchive(JSON.stringify(archive), 'agent-local-history.json', request.signal);
            if (!request.signal.aborted) {
                const okMsg = this._tr('acp_history_archive_saved', 'Export started.');
                this.showToast?.(okMsg);
            }
            return true;
        } catch {
            if (!request.signal.aborted) {
                const failMsg = this._tr('acp_history_archive_failed', 'Could not export local history.');
                this.showToast?.(failMsg, true);
            }
            return false;
        } finally {
            this._archiveExport = null;
        }
    }

    _rememberArchiveState(archive) {
        if (!this.saveHistoryArchive) return;
        this._archiveState = { archiveAvailable: archive.archiveAvailable, cacheAvailable: archive.cacheAvailable };
    }

    _saveHistory(events, detailsOnly = false, subscription) {
        if (this._cacheDisabled || !this._historyCache || !this.sessionId || !this.historyEpoch) return;
        const historyEpoch = this.historyEpoch;
        if (this._cacheWriteState?.epoch !== historyEpoch) {
            const previous = this._cacheWriteState;
            this._cacheWriteState = { epoch: historyEpoch, retry: [], missing: [], previous };
        }
        const state = this._cacheWriteState;
        if (subscription) state.subscription = subscription;
        const record = { historyEpoch, historyFloor: this._history.remoteFloor, lastSeq: this.lastSeq,
            restoredHistory: this._history.restoredHistory, events };
        const write = this._cacheWriteTail.then(() => {
            if (this._cacheDisabled) return false;
            return this._writeHistory(record, state, detailsOnly);
        }).catch(() => ({ error: 'storage' }));
        this._cacheWriteTail = write;
        this._cacheWrites.add(write);
        write.then(saved => {
            this._cacheWrites.delete(write);
            if (historyEpoch !== this.historyEpoch || this._cacheDisabled || this._destroyed) return;
            if (!saved) {
                if (subscription && !subscription.checkpointTimedOut) this.scheduleHistorySync();
                return;
            }
            if (saved.archiveAvailable !== undefined) this._rememberArchiveState(saved);
            if (saved.missingRanges) this._knownCacheMissing = saved.missingRanges;
            if (saved.missingDetails) this._knownCacheMissingDetails = saved.missingDetails;
            this._setCacheIssue(saved.error || saved.cacheIssue, acpHistoryMissing([...this._knownCacheMissing, ...state.missing]),
                this._knownCacheMissingDetails);
            if (saved.error) return;
            this._history.localFloor = saved.localFloor || this._history.localFloor;
            this._renderHistoryButton();
        });
    }

    async _writeHistory(record, state, detailsOnly) {
        if (state.previous) {
            state.previousIncomplete = Boolean(state.previous.retry.length || state.previous.missing.length);
            if (state.previous.retry.length) {
                this._unsavedArchiveRetries = (this._unsavedArchiveRetries || [])
                    .filter(entry => entry.epoch !== state.previous.epoch);
                this._unsavedArchiveRetries.push({
                    epoch: state.previous.epoch,
                    missing: state.previous.missing.slice(),
                    events: state.previous.retry.slice(),
                });
                if (this._unsavedArchiveRetries.length > 4) {
                    this._unsavedArchiveRetries.splice(0, this._unsavedArchiveRetries.length - 4);
                }
            }
            state.previous = null;
        }
        const events = new Map(state.retry.map(row => [row.seq, row]));
        for (const row of record.events) {
            if (row.event.detail_deferred && events.has(row.seq)) continue;
            events.set(row.seq, row);
        }
        const batch = [...events.values()].sort((a, b) => a.seq - b.seq);
        const next = { ...record, events: batch, missingRanges: state.missing, previousCacheIncomplete: state.previousIncomplete };
        const activation = state.subscription;
        const saved = activation
            ? await this._historyCache.confirmSubscription(this.sessionId, activation.checkpoint, next)
            : detailsOnly && !state.retry.length
                ? await this._historyCache.saveDetails(this.sessionId, record.historyEpoch, batch)
                : await this._historyCache.save(this.sessionId, next);
        if (saved && !saved.error) {
            if (state.subscription === activation) state.subscription = null;
        }
        if (!saved) {
            // Preserve unpersisted rows when subscription confirmation loses a cross-tab race so a refreshed checkpoint can commit them.
            if (activation && batch.length) {
                const encoder = new TextEncoder();
                let bytesLeft = 4 * 1024 * 1024;
                const preserved = [];
                for (const row of batch) {
                    const bytes = encoder.encode(JSON.stringify(row)).length;
                    if (preserved.length < ACP_HISTORY_PAGE_SIZE && bytes <= bytesLeft) {
                        preserved.push(row);
                        bytesLeft -= bytes;
                    }
                }
                state.retry = preserved;
            }
            return saved;
        }
        if (saved.missingRanges) state.missing = [];
        const rejected = saved.unsaved ? new Set(saved.unsaved) : null;
        const encoder = new TextEncoder();
        const missing = [];
        let bytesLeft = 4 * 1024 * 1024;
        state.retry = [];
        for (const row of batch) {
            if (rejected ? !rejected.has(row.seq) : !saved.error) continue;
            const bytes = encoder.encode(JSON.stringify(row)).length;
            if (state.retry.length < ACP_HISTORY_PAGE_SIZE && bytes <= bytesLeft) {
                state.retry.push(row);
                bytesLeft -= bytes;
            } else if (!rejected) {
                missing.push(row.seq);
            }
        }
        state.missing = acpHistoryMissing(state.missing, missing);
        return saved;
    }

    _scheduleCacheFlush(immediate = false) {
        if (this._snapshotCache?.hold || !this._cacheQueue.length || !this.historyEpoch) return;
        if (immediate) {
            clearTimeout(this._cacheFlushTimer);
            this._cacheFlushTimer = null;
            this._saveHistory(this._cacheQueue);
            this._cacheQueue = [];
            return;
        }
        if (!this._cacheFlushTimer) {
            this._cacheFlushTimer = setTimeout(() => this._scheduleCacheFlush(true), this._cacheIssue ? 1000 : 250);
        }
    }

    get _pageLoading() { return this._pageJob !== null; }

    _withHistoryAnchor(update, preserveDistanceFromBottom = false) {
        const wrap = this.streamWrap;
        const scrollTop = wrap.scrollTop;
        const bottom = wrap.scrollHeight - scrollTop;
        const edge = wrap.getBoundingClientRect().top;
        const active = this.doc.activeElement;
        let pin = null;
        if (!this.autoFollow) {
            if (this.stream.contains(active) && active.dataset.detailKey && active.getBoundingClientRect().top >= edge) {
                pin = active;
            } else {
                const children = Array.from(this.stream.children);
                pin = children.find(node => {
                    const rect = node.getBoundingClientRect();
                    return (rect.height > 0 || rect.bottom > rect.top) && rect.bottom > edge + 1;
                }) || children.find(node => node.getBoundingClientRect().top >= edge) || null;
            }
        }
        const pinKey = pin?.dataset?.anchorKey || '';
        const pinOffset = pin ? pin.getBoundingClientRect().top - edge : null;
        update();
        if (this.autoFollow) {
            this._scrollToBottom(false);
        } else {
            let target = pin === active ? this.doc.activeElement : pin;
            if ((!target?.isConnected || !this.stream.contains(target)) && pinKey) {
                target = Array.from(this.stream.children).find(n => n.dataset?.anchorKey === pinKey) || null;
            }
            if (target?.isConnected && this.stream.contains(target) && pinOffset !== null) {
                const newEdge = wrap.getBoundingClientRect().top;
                const delta = (target.getBoundingClientRect().top - newEdge) - pinOffset;
                if (Math.abs(delta) > 0.5) {
                    wrap.scrollTop += delta;
                }
            } else {
                wrap.scrollTop = preserveDistanceFromBottom ? Math.max(0, wrap.scrollHeight - bottom) : scrollTop;
            }
        }
        this._previousScrollTop = wrap.scrollTop;
    }

    _updateHistoryLayout(preserveDistanceFromBottom = true) {
        this._withHistoryAnchor(() => {
            this._renderHistoryButton();
            this._renderStream();
        }, preserveDistanceFromBottom);
    }

    _clearAutoAgentReload() {
        this._autoAgentReloadInFlight = false;
        if (this._autoAgentReloadTimer) {
            clearTimeout(this._autoAgentReloadTimer);
            this._autoAgentReloadTimer = null;
        }
    }

    _maybeAutoReloadHistoryFromAgent() {
        if (this._destroyed || this.inSnapshot || this._autoAgentReloadInFlight || this._pageError) return false;
        if (!this._historyAttached || this._history.waiting || !this._history.remote) return false;
        if (this._history.hasOlder || this._history.first <= 1 || !this.items.length) return false;
        if (!this.acpSessionId || !this.sessionCapabilities?.load) return false;
        if (this._isTurnBusy() || this.isFrozen()) return false;
        const sid = String(this.acpSessionId).trim();
        if (!sid || this._autoAgentReloadedSids.has(sid)) return false;
        this._autoAgentReloadedSids.add(sid);
        this._autoAgentReloadInFlight = true;
        if (this._autoAgentReloadTimer) clearTimeout(this._autoAgentReloadTimer);
        this._autoAgentReloadTimer = setTimeout(() => {
            this._autoAgentReloadTimer = null;
            if (this._autoAgentReloadInFlight) {
                this._autoAgentReloadInFlight = false;
                this._renderHistoryButton();
            }
        }, 12_000);
        const cmd = {
            op: 'load_session',
            session_id: sid,
            fork: false,
            silent: true,
        };
        if (this.cwd && String(this.cwd).trim()) {
            cmd.cwd = String(this.cwd).trim();
        }
        void this.sendCommand(cmd);
        return true;
    }

    _renderHistoryButton() {
        const button = this.historyMore;
        const floorNote = this.historyFloorNote;
        if (floorNote) {
            floorNote.hidden = true;
        }
        this._maybeAutoReloadHistoryFromAgent();
        const loadingOlder = this._pageLoading || this._autoAgentReloadInFlight;
        button.hidden = !this._history.hasOlder && !this._pageError && !this._autoAgentReloadInFlight;
        if (button.hidden) return;
        button.setAttribute('aria-busy', String(loadingOlder));
        if (this._pageError === 'history_connecting') {
            button.textContent = this._tr('acp_history_connecting', 'Connecting to device…');
            return;
        }
        button.textContent = loadingOlder
            ? this._tr('acp_history_loading', 'Loading earlier messages…')
            : this._pageError
                ? this._tr('acp_history_retry', 'Could not load earlier messages. Retry')
                : this._tr('acp_history_more', 'Load earlier messages');
    }

    _maybeLoadOlderFromTop(force = false) {
        if (!this._history.hasOlder || this._pageLoading || this._pageError) return;
        if (this._history.missingBefore === this._history.first) return;
        const { scrollTop, clientHeight, scrollHeight } = this.streamWrap;
        const nearTop = scrollTop <= Math.max(480, clientHeight * 1.5);
        if (!nearTop) return;
        if (force || !this.autoFollow || scrollTop <= 48 || scrollHeight <= clientHeight + 64) {
            void this._loadOlder();
        }
    }

    _primeHistory() {
        const { clientHeight, scrollHeight, scrollTop } = this.streamWrap;
        if (!this._history.hasOlder || this._pageLoading || this._pageError || !this._prefetchBudget
            || this._history.missingBefore === this._history.first
            || !clientHeight || scrollHeight >= 2 * clientHeight) return;
        if (!this.autoFollow && scrollTop > 48) return;
        this._prefetchBudget--;
        void this._loadOlder();
    }

    _loadOlder(manual = false, options = {}) {
        const targetVisible = Number.isInteger(options.targetVisible) && options.targetVisible > 0
            ? options.targetVisible
            : ACP_OLDER_VISIBLE_TARGET;
        const maxPages = Number.isInteger(options.maxPages) && options.maxPages > 0
            ? options.maxPages
            : ACP_OLDER_MAX_PAGES;
        if (this._pageJob) {
            this._pageJob.manual ||= manual;
            this._pageJob.targetVisible = Math.max(this._pageJob.targetVisible, targetVisible);
            this._pageJob.maxPages = Math.max(this._pageJob.maxPages, maxPages);
            return this._pageJob.promise;
        }
        if (this.inSnapshot || this._destroyed) return;
        if (manual && (!this._history.remote || this._pageError === 'history_unavailable')) {
            this._pageError = false;
            this._renderHistoryButton();
            this.scheduleHistorySync(0);
            return;
        }
        if (!this._history.hasOlder) return;
        const before = this._history.first;
        if (!manual && this._history.missingBefore === before) return;
        const job = {
            generation: this._history.generation,
            manual,
            targetVisible,
            maxPages,
            promise: null,
        };
        this._pageJob = job;
        job.promise = this._readPreviousPage(job);
        this._renderHistoryButton();
        return job.promise;
    }

    async _readPreviousPage(job) {
        const { generation } = job;
        const isCurrent = expectedBefore => !this._destroyed && !this.inSnapshot
            && this._pageJob === job && generation === this._history.generation
            && expectedBefore === this._history.first;
        this._pageError = false;
        // Count net visible display nodes added by each prepended page so every
        // collapsed fold_group counts as 1 message rather than N raw wire events.
        let addedVisible = 0;
        let pagesLoaded = 0;
        try {
            while (pagesLoaded < job.maxPages && this._history.hasOlder) {
                const before = this._history.first;
                if (!isCurrent(before)) return;
                if (!job.manual && this._history.missingBefore === before) break;
                const remoteFloor = this._history.remoteFloor;
                const { events, local, legacy, gap } = await this._history.before(before);
                if (!isCurrent(before)) return;
                if (local && this._history.remoteFloor > remoteFloor) this._saveHistory([]);
                if (!events.length || (gap && (!job.manual || pagesLoaded > 0))) break;
                if (!local) this._saveHistory(events);
                if (legacy) this._history.legacy.length -= events.length;
                const nextFirst = events[0].seq;
                if (before > 0 && nextFirst >= before) break;
                this._history.first = nextFirst;
                const beforeNodes = this._buildDisplayNodes().length;
                this.transcript = this.transcript.prepend(events, gap);
                const afterNodes = this._buildDisplayNodes().length;
                addedVisible += afterNodes - beforeNodes;
                pagesLoaded++;
                this._updateHistoryLayout();
                if (gap) break;
                if (addedVisible >= job.targetVisible) break;
                if (this._history.missingBefore === this._history.first) break;
            }
        } catch (e) {
            if (this._pageJob !== job || generation !== this._history.generation) return;
            this._pageError = e.message;
            if (e.message === 'history_epoch_mismatch') this.scheduleHistorySync();
        } finally {
            if (this._pageJob === job) {
                this._pageJob = null;
                this._renderHistoryButton();
                this._primeHistory();
            }
        }
    }

    _needsEarlierDetail(item) {
        return !item.afterHistoryGap && this._history.missingBefore !== this._history.first
            && (item.missingStart || (item.kind === 'thought' && this.items[0] === item))
            && this._history.first > 1 && (this._history.hasOlder || this._history.waiting);
    }

    async _loadDetails(item) {
        if (this.inSnapshot) return;
        const generation = this._history.generation;
        if (item.reading === generation) return;
        item.reading = generation;
        this._scheduleCacheFlush(true);
        try {
            while (this._needsEarlierDetail(item)) {
                const before = this._history.first;
                await this._loadOlder(false, { targetVisible: 1, maxPages: 1 });
                if (generation !== this._history.generation || !item.expanded) return;
                if (before === this._history.first && this._needsEarlierDetail(item)) {
                    throw new Error(this._history.waiting ? 'history_connecting' : 'history_unavailable');
                }
            }
            while (item.parts) {
                const parts = item.parts;
                await this._history.details(parts);
                if (generation !== this._history.generation || !item.expanded) return;
                if (item.parts !== parts) continue;
                this.transcript.restoreDetails(item);
                break;
            }
        } catch (e) {
            if (generation !== this._history.generation) return;
            item.detailError = e.message;
            if (e.message === 'history_epoch_mismatch') this.scheduleHistorySync();
        } finally {
            if (generation === this._history.generation) {
                delete item.reading;
                if (item.expanded) this._updateHistoryLayout();
            }
        }
    }

    _displayDetailStatus(item, wrap) {
        if (item.detailExpired) {
            wrap.appendChild(this._node('div', 'acp-detail-loading',
                this._tr('acp_detail_expired', 'Some older details were removed to keep more messages.')));
        }
        if (!item.parts && !this._needsEarlierDetail(item)) return false;
        if (item.detailError === 'history_connecting') {
            wrap.appendChild(this._node('div', 'acp-detail-loading', this._tr('acp_history_connecting', 'Connecting to device…')));
            return true;
        }
        if (item.detailError) {
            const retry = this._node('button', 'acp-detail-retry', item.detailError === 'history_unavailable'
                ? this._tr('acp_detail_unavailable', 'Details unavailable. Retry')
                : this._tr('acp_detail_retry', 'Could not load details. Retry'));
            retry.addEventListener('click', () => {
                delete item.detailError;
                this._renderStream();
            });
            wrap.appendChild(retry);
            return true;
        }
        const loading = this._node('div', 'acp-detail-loading', this._tr('acp_detail_loading', 'Loading details…'));
        loading.setAttribute('role', 'status');
        wrap.appendChild(loading);
        void this._loadDetails(item);
        return true;
    }

    scheduleHistorySync(delayMs = 120) {
        if (this._destroyed || this._resyncTimer) return;
        this._historyRecovering = true;
        this._scheduleRender();
        this._resyncTimer = setTimeout(() => {
            this._resyncTimer = null;
            const retry = () => this.scheduleHistorySync(Math.min(delayMs * 2, 2000));
            this.sendHistorySync().then(ok => { if (ok === false) retry(); }).catch(retry);
        }, delayMs);
    }

    handleRawOutput(rawBytes, frozenBuffer) {
        if (!rawBytes?.length || this._destroyed) return;
        if (frozenBuffer && !this._history.pending.size) {
            frozenBuffer.push(rawBytes);
            return;
        }
        const text = typeof rawBytes === 'string' ? rawBytes : this._decoder.decode(rawBytes);
        for (const line of text.split('\n')) {
            const trimmed = line.trim();
            if (!trimmed) continue;
            try {
                const payload = JSON.parse(trimmed);
                const type = payload.event?.type;
                if (frozenBuffer && type !== 'history_page' && type !== 'history_detail') frozenBuffer.push(trimmed);
                else this.handleWireEvent(payload);
            } catch (_) {
                // Ignore non-JSON noise
            }
        }
    }

    _discardIncompleteSnapshot() {
        const snapshot = this._snapshotCache;
        this._snapshotCache = null;
        if (!snapshot?.hold) return;
        this._cacheQueue = [];
        const preview = snapshot.preview;
        if (!preview) return;
        this.transcript = preview.transcript;
        this.pendingPerms.clear();
        this.historyEpoch = this._history.epoch = preview.epoch;
        this._unconfirmedHistory = false;
        this.lastSeq = preview.last;
        this._history.first = preview.first;
        this._history.localFloor = preview.floor;
        this._history.remoteFloor = this._history.confirmedFloor = 0;
        if (!this._historyAttached && !this._omtcCapabilitiesKnown) {
            this._syncingFromCachePreview = true;
        }
    }

    handleWireEvent(envelope) {
        this._applyWireEvent(envelope, false);
    }

    _applyWireEvent(envelope, fromCache) {
        if (this._destroyed || !envelope || typeof envelope !== 'object') return;
        const seq = Number(envelope.seq || 0);
        const ev = envelope.event;
        if (!ev || typeof ev !== 'object') return;

        if (ev.type === 'subagents') {
            if (!seq && !fromCache && ev.session_id === this.acpSessionId) this._taskPanel?.receive(ev);
            return;
        }
        if (ev.type === 'background_tasks' || ev.type === 'task_stop_result') {
            if (seq || fromCache || ev.session_id !== this.acpSessionId) return;
            if (ev.type === 'task_stop_result') {
                this.showToast?.(ev.ok ? this._tr('ar_stopSent', 'Stop requested')
                    : this._tr('ar_stopFailed', 'Could not stop this task. Check its status.'));
            } else {
                this.backgroundTasks = Array.isArray(ev.tasks) ? ev.tasks : [];
                if (this._taskPanel) this._taskPanel.dirty = true;
                this._scheduleRender();
            }
            return;
        }
        if (ev.type === 'side_answer') {
            if (!seq && !fromCache) this._sideAnswer(ev);
            return;
        }
        if ((ev.type === 'session_ready' || ev.type === 'snapshot_begin') && ev.acp_session_id && ev.acp_session_id !== this.acpSessionId) {
            this._closeSidePanel();
            this._taskPanel?.dismiss();
            this.backgroundTasks = [];
            if (this._childReturn?.id !== ev.acp_session_id) this._childReturn = null;
        }
        if (!fromCache && !this.inSnapshot && ev.inline_login && ev.login_resume === true) {
            this._loginResumable = true;
        }
        if (ev.type === 'agent_login') {
            if (!seq && !fromCache) this._loginEvent(ev);
            return;
        }
        if (ev.type === 'sub_term_ready' || ev.type === 'sub_term_output'
            || ev.type === 'sub_term_resized' || ev.type === 'sub_term_close_confirm'
            || ev.type === 'sub_term_exited' || ev.type === 'sub_term_closed'
            || ev.type === 'sub_term_error') {
            if (!seq && !fromCache) this.onSubTermEvent?.(ev);
            return;
        }
        if (ev.type === 'history_page' || ev.type === 'history_detail') {
            if (!seq) this._history.receive(ev);
            return;
        }
        if (ev.type === 'snapshot_begin') {
            const ticket = this._pendingHistorySync;
            if (ev.sync_request_id && ev.sync_request_id !== ticket?.id) {
                this._ignoreSnapshot = true;
                this._discardIncompleteSnapshot();
                this.inSnapshot = false;
                return;
            }
            this._ignoreSnapshot = false;
            this._pendingHistorySync = null;
            this._clearSyncWatchdog();
            this._clearTransientStateProbe();
            this._syncWatchdogAttempt = 0;
            this._syncingFromCachePreview = false;
            this._discardIncompleteSnapshot();
            clearTimeout(this._resyncTimer);
            this._resyncTimer = null;
            this._scheduleCacheFlush(true);
            this._clearInsertChoice();
            this.inSnapshot = true;
            this._armSnapshotStallWatchdog();
            this._pageJob = null;
            this._pageError = false;
            const afterSeq = Number(ev.after_seq || 0);
            this._snapshotGapDetected = afterSeq > this.lastSeq
                || (afterSeq > 0 && !!ev.history_epoch && ev.history_epoch !== this.historyEpoch);
            this._snapshotContinuesHistory = afterSeq > 0 && !this._snapshotGapDetected;
            if (this._snapshotGapDetected) {
                this._history.cancel();
                return;
            }
            const changing = ev.history_epoch && ev.history_epoch !== this.historyEpoch;
            const preview = afterSeq === 0 && this.historyEpoch && !this._unconfirmedHistory
                ? { transcript: this.transcript, epoch: this.historyEpoch, last: this.lastSeq,
                    first: this._history.first, floor: this._history.localFloor }
                : null;
            this._snapshotCache = { hold: afterSeq === 0, changing, preview, id: ev.sync_request_id,
                checkpoint: ticket ? ticket.checkpoint : null,
                checkpointTimedOut: Boolean(ticket?.checkpointTimedOut),
                latest: ev.latest_seq };
            this._history.begin(ev);
            if (changing) {
                this.historyEpoch = ev.history_epoch;
                this._unconfirmedHistory = true;
            }
            this._snapshotExpectedSeq = afterSeq > 0 ? this.lastSeq + 1 : Number(ev.first_seq || 0);
            if (afterSeq === 0) {
                this.transcript = new AcpTranscript(this._tr.bind(this));
                this._foldGroupRows.clear();
                this.expandedGroups.clear();
                this.foldPages.clear();
                this._unreadNewCount = 0;
                this._syncJumpBottomButton();
                this.questionStates.clear();
                this.planEntries = [];
                this.queuedPrompts = [];
                this.modes = [];
                this.currentMode = '';
                this.modeConfigId = '';
                this.configOptions = [];
                this.models = null;
                this._responseModel = '';
                this.selectedModelId = '';
                this.providerId = '';
                this.usage = null;
                this.commands = [];
                this.slashPopup.hidden = true;
                this.promptCapabilities = null;
                this.restartPromptState = null;
                this.activeGoal = null;
                this.goalMinimized = false;
                this.goalExpanded = false;
                this.goalEditing = false;
                this._clearedGoalUndo = null;
                this.lastSeq = 0;
                this._cacheQueue = [];
                this._prefetchBudget = 2;
                this._legacyCutoff = ev.history_paged ? 0 : Math.max(0, Number(ev.latest_seq) - ACP_HISTORY_PAGE_SIZE);
                this._legacyPermissions = new Map();
            } else {
                for (const item of this.items) delete item.detailError;
            }
            if (ev.agent_id && ev.agent_id !== this.agentId) this._setComposerAgent(ev.agent_id);
            if (ev.agent_name) this.agentName = ev.agent_name;
            if (!fromCache && this._adapterRestarting) {
                this._adapterRestarting = false;
            }
            this._snapshotHasAuthoritativeLegacy = !fromCache && Object.prototype.hasOwnProperty.call(ev, 'legacy_adapter');
            if (ev.legacy_adapter && typeof ev.legacy_adapter === 'object') {
                this._updateLegacyAdapterBanner(ev.legacy_adapter);
            } else if (this._snapshotHasAuthoritativeLegacy) {
                this._updateLegacyAdapterBanner(null);
            }
            if (ev.acp_session_id) this.acpSessionId = ev.acp_session_id;
            if (ev.cwd && ev.cwd !== this.cwd) {
                this.cwd = ev.cwd;
                this.onCwdChanged?.(this.cwd);
            } else if (ev.cwd) {
                this.cwd = ev.cwd;
            }
            if (ev.capabilities && typeof ev.capabilities === 'object') {
                this.omtcCapabilities = {
                    attachments: Boolean(ev.capabilities.attachments),
                    queue: Boolean(ev.capabilities.queue),
                    subagents: ev.capabilities.subagents === true,
                    subTerm: ev.capabilities.sub_term === true,
                    newSession: ev.capabilities.new_session === true,
                };
                this._omtcCapabilitiesKnown = true;
                if ('load_session' in ev.capabilities || 'list_sessions' in ev.capabilities || 'fork_session' in ev.capabilities) {
                    this.sessionCapabilities = {
                        load: ev.capabilities.load_session !== false,
                        list: ev.capabilities.list_sessions !== false,
                        fork: ev.capabilities.fork_session === true,
                    };
                }
            }
            this.backgroundTasks = !fromCache && Array.isArray(ev.background_tasks) ? ev.background_tasks : [];
            if (this._taskPanel) this._taskPanel.dirty = true;
            if (!fromCache) this._loginResumable = ev.capabilities?.login_resume === true;
            this.previousConversation = ev.previous_conversation?.session_id
                && ev.previous_conversation.session_id !== this.acpSessionId ? ev.previous_conversation : null;
            if (ev.session_capabilities && typeof ev.session_capabilities === 'object') {
                this.sessionCapabilities = {
                    load: ev.session_capabilities.load !== false,
                    list: ev.session_capabilities.list !== false,
                    fork: ev.session_capabilities.fork === true,
                };
            }
            if ('active_goal' in ev) {
                this.activeGoal = ev.active_goal && typeof ev.active_goal === 'object' && ev.active_goal.objective
                    ? { ...ev.active_goal }
                    : null;
            }
            if (typeof ev.permission_mode === 'string') {
                this.permissionMode = ev.permission_mode;
                this.yolo = ev.permission_mode === 'yolo';
            } else if (typeof ev.yolo === 'boolean') {
                this.yolo = ev.yolo;
                this.permissionMode = ev.yolo ? 'yolo' : 'ask';
            }
            if (ev.provider_id === null || typeof ev.provider_id === 'string') {
                if (this.providerId !== (ev.provider_id || '')) this.usage = null;
                this.providerId = ev.provider_id || '';
            }
            if (Array.isArray(ev.available_providers)) {
                this.availableProviders = ev.available_providers.slice();
            }
            if (ev.selected_model_id === null) {
                this.selectedModelId = '';
            } else if (typeof ev.selected_model_id === 'string') {
                this.selectedModelId = ev.selected_model_id;
            }
            if (ev.prompt_capabilities && typeof ev.prompt_capabilities === 'object') {
                this.promptCapabilities = ev.prompt_capabilities;
            }
            if (ev.state) {
                this.agentState = ev.state;
                if (ev.state !== 'resuming' && ev.state !== 'sleeping') {
                    this.stateReason = '';
                }
            }
            if ((this.agentState === 'starting' || this.agentState === 'resuming') && this.startupPhase === 'connect') {
                this.startupPhase = 'spawning';
            }
            this._scheduleRender();
            return;
        }
        if (this._ignoreSnapshot) {
            if (ev.type === 'snapshot_end') this._ignoreSnapshot = false;
            return;
        }
        if (ev.type === 'resync_required') {
            this._clearTransientStateProbe();
            this.scheduleHistorySync();
            return;
        }

        if (ev.type === 'snapshot_end') {
            if (!this.inSnapshot) return;
            this._clearSnapshotStallWatchdog();
            this._snapshotStallCount = 0;
            const snapshot = this._snapshotCache;
            const continued = this._snapshotContinuesHistory;
            const snapSeq = Number(ev.latest_seq || 0);
            const hadGap = this._snapshotGapDetected || (!!ev.history_epoch && ev.history_epoch !== this.historyEpoch)
                || (snapshot && (snapshot.id !== ev.sync_request_id
                    || (snapshot.latest !== undefined && Number(snapshot.latest) !== snapSeq)));
            this.inSnapshot = false;
            this._snapshotContinuesHistory = false;
            this._snapshotExpectedSeq = 0;
            this._snapshotGapDetected = false;
            if (hadGap || snapSeq !== this.lastSeq) {
                this._discardIncompleteSnapshot();
                this._scheduleCacheFlush(true);
                this.scheduleHistorySync();
                return;
            }
            this._snapshotCache = null;
            this._unconfirmedHistory = false;
            if (!fromCache) this.onSubTermEvent?.({ type: 'sub_term_transport_ready' });
            if (snapshot && this.historyEpoch) {
                clearTimeout(this._cacheFlushTimer);
                this._cacheFlushTimer = null;
                const batch = this._cacheQueue;
                this._cacheQueue = [];
                if (snapshot.changing) {
                    this._knownCacheMissing = [];
                    this._knownCacheMissingDetails = [];
                    this._setCacheIssue();
                }
                this._saveHistory(batch, false, snapshot);
            }
            if (this._legacyPermissions?.size) {
                for (const request of this._legacyPermissions.values()) {
                    this.transcript.append({ ...request, seq: 0 });
                }
                this._legacyPermissions.clear();
            }
            if (snapSeq >= this.lastSeq) {
                if (ev.state) {
                    this.agentState = ev.state;
                    if (ev.state !== 'resuming' && ev.state !== 'sleeping') {
                        this.stateReason = '';
                    }
                }
                if (Array.isArray(ev.pending_permission_ids)) {
                    const pending = new Set(ev.pending_permission_ids);
                    for (const [id, item] of this.pendingPerms) {
                        if (pending.has(id)) item.submitting = false;
                        else this.pendingPerms.delete(id);
                    }
                }
            }
            this._historyAttached = true;
            if (!fromCache) void this._restoreRunningTools();
            this._historyRecovering = false;
            this._syncingFromCachePreview = false;
            this._omtcCapabilitiesKnown = true;
            this._clearAutoAgentReload();
            this._preserveHistoryAnchor = continued;
            if (!fromCache && this._loginResumable) this._resumeLogin();
            if (!fromCache && this._sendingPrompt) {
                // Still awaiting ACK after post-reconnect snapshot replay: the prompt
                // was lost before reaching omtc. Unlock the composer (the text and
                // attachments are still intact in place) instead of duplicating them.
                this._failSendingPrompt(this._sendingPrompt.reqId, {
                    toastMsg: this._tr('acp_prompt_restored_to_input', 'Message was not sent and has been restored to the input box.'),
                });
            }
            if (!fromCache && this._inflightPromptDrafts.size > 0) {
                // Any prompt sent right before a disconnect that never showed up as
                // user_message / queue_update in the post-reconnect snapshot was
                // lost in flight: restore it to the composer so user typing is never dropped.
                const unacked = Array.from(this._inflightPromptDrafts.values());
                this._inflightPromptDrafts.clear();
                for (const draft of unacked) {
                    this._restoreDraftToComposer(draft);
                }
            }
            if (!fromCache) this._onLiveState?.(this.agentState, this.exitCode);
            if (!fromCache) {
                if (this.agentState === 'starting' || this.agentState === 'resuming') {
                    this._armTransientStateProbe();
                } else {
                    this._clearTransientStateProbe();
                    this._transientProbeAttempt = 0;
                }
            }
            this._scheduleRender();
            return;
        }

        if (!fromCache && this.inSnapshot) {
            this._armSnapshotStallWatchdog();
            if (this._snapshotGapDetected) return;
        }
        if (seq > 0) {
            if (seq <= this.lastSeq) return;
            if (!fromCache && this.inSnapshot) {
                if (this._snapshotExpectedSeq && seq !== this._snapshotExpectedSeq) {
                    this._snapshotGapDetected = true;
                    return;
                }
                this._snapshotExpectedSeq = seq + 1;
            } else if (!fromCache && !this.inSnapshot && this.lastSeq > 0 && seq > this.lastSeq + 1) {
                this.scheduleHistorySync();
                return;
            }
            this.lastSeq = seq;
            if (!fromCache && !this.inSnapshot) {
                this._history.advanceLiveFloor(envelope.history_epoch, envelope.history_floor, seq);
            }
            if (!fromCache && this._historyCache && !this._cacheDisabled && this.sessionId && this.historyEpoch) {
                this._cacheQueue.push(envelope);
                if (this._cacheQueue.length >= ACP_HISTORY_PAGE_SIZE) this._scheduleCacheFlush(true);
                else if (!this.inSnapshot) this._scheduleCacheFlush(false);
            }
        }

        const rawTs = Number(envelope.ts);
        const ts = ev.timestamp_unknown === true
            ? 0
            : (Number.isFinite(rawTs) && rawTs > 0 ? rawTs : (envelope.ts === 0 ? 0 : Date.now()));
        const legacyPrefix = this.inSnapshot && seq > 0 && !fromCache && seq <= this._legacyCutoff;
        if (legacyPrefix) {
            this._history.legacy.push(envelope);
            if (ev.type === 'permission_request') this._legacyPermissions.set(ev.request_id, envelope);
        } else {
            if (seq && !this._history.first) this._history.first = seq;
            const prevItemCount = this.transcript.items.length;
            if (ev.type === 'system_banner' && ev.reason === 'missing_history') {
                this.transcript.append({ seq, ts, event: { ...ev, text: this._tr('acp_missing_history', ev.text) } });
            } else {
                this.transcript.append({ seq, ts, event: ev });
            }
            if (this._taskPanel && ['user_message', 'tool_call', 'tool_call_update', 'turn_done', 'turn_error', 'turn_rewound'].includes(ev.type)) {
                this._taskPanel.dirty = true;
            }
            if (!this.autoFollow && !fromCache && !this.inSnapshot && seq > 0 && this.transcript.items.length > prevItemCount) {
                let added = 0;
                for (let idx = prevItemCount; idx < this.transcript.items.length; idx++) {
                    if (this.transcript.items[idx]?.kind !== 'history_gap') added++;
                }
                if (added > 0) {
                    this._unreadNewCount += added;
                    this._syncJumpBottomButton();
                }
            }
        }
        if (this._newSessionRequest && !fromCache && !this.inSnapshot
            && ['agent_status', 'turn_error', 'session_ready'].includes(ev.type)) {
            this._finishNewSessionRequest(this._newSessionRequest);
        }
        if (ev.type === 'permission_resolved') this._legacyPermissions?.delete(ev.request_id);
        switch (ev.type) {
            case 'startup_step':
                if (typeof ev.phase === 'string' && ev.phase) {
                    this.startupPhase = ev.phase;
                }
                if (typeof ev.detail === 'string') {
                    this.startupDetail = ev.detail;
                }
                if (!fromCache && !this.inSnapshot && (this.agentState === 'starting' || this.agentState === 'resuming')) {
                    this._transientProbeAttempt = 0;
                    this._armTransientStateProbe();
                }
                break;

            case 'response_model':
                if (this.agentId === 'claude' && !this.providerId && typeof ev.model_id === 'string') {
                    this._responseModel = ev.model_id;
                }
                break;
            case 'session_ready': {
                this._responseModel = '';
                const completedLogin = !fromCache && !this.inSnapshot && this._loginActive;
                const livePostLoginReady = !fromCache && !this.inSnapshot && seq > 0
                    && this.transcript.items.some(item => item.inlineLogin);
                if (!fromCache && !this.inSnapshot) {
                    this._loginResumable ||= ev.capabilities?.login_resume === true;
                    if (completedLogin) {
                        for (const item of this.transcript.items) {
                            if (item.authIssue) item.loginResolved = true;
                        }
                    }
                    this._loginEvent({ state: 'ready' });
                    this.loginPanel.hidden = true;
                    if (completedLogin) {
                        this.streamStage.querySelectorAll('.acp-auth-guidance').forEach(el => {
                            el.querySelectorAll('button').forEach(btn => btn.remove());
                        });
                    }
                    if (completedLogin || seq > 0) {
                        this.streamStage.querySelectorAll('.acp-auth-guidance[data-inline-login="1"]').forEach(el => { el.hidden = true; });
                    }
                }
                this.startupPhase = 'ready';
                this.startupDetail = '';
                this._stopStartupTimer();
                if (ev.agent_id && ev.agent_id !== this.agentId) this._setComposerAgent(ev.agent_id);
                if (ev.agent_name) this.agentName = ev.agent_name;
                if (ev.agent_version) this.agentVersion = ev.agent_version;
                if (!this.inSnapshot) this._adapterRestarting = false;
                if (!(this.inSnapshot && this._snapshotHasAuthoritativeLegacy)) {
                    this._syncLegacyAdapterFromReady(ev);
                }
                if (ev.acp_session_id) this.acpSessionId = ev.acp_session_id;
                if (typeof ev.session_name === 'string' && ev.session_name.trim()) {
                    this.onSessionNameChanged?.(ev.session_name.trim());
                }
                if (ev.cwd && ev.cwd !== this.cwd) {
                    this.cwd = ev.cwd;
                    this.onCwdChanged?.(this.cwd);
                } else if (ev.cwd) {
                    this.cwd = ev.cwd;
                }
                if (Array.isArray(ev.modes) && ev.modes.length) {
                    this.modeConfigId = '';
                    this.modes = ev.modes;
                }
                if (ev.models && typeof ev.models === 'object') this.models = ev.models;
                if (ev.prompt_capabilities && typeof ev.prompt_capabilities === 'object') {
                    this.promptCapabilities = ev.prompt_capabilities;
                }
                if (ev.capabilities && typeof ev.capabilities === 'object') {
                    this.omtcCapabilities = {
                        attachments: Boolean(ev.capabilities.attachments),
                        queue: Boolean(ev.capabilities.queue),
                        subagents: ev.capabilities.subagents === true,
                        subTerm: ev.capabilities.sub_term ?? this.omtcCapabilities.subTerm,
                        newSession: ev.capabilities.new_session ?? this.omtcCapabilities.newSession,
                    };
                    this._omtcCapabilitiesKnown = true;
                    if ('load_session' in ev.capabilities || 'list_sessions' in ev.capabilities || 'fork_session' in ev.capabilities) {
                        this.sessionCapabilities = {
                            load: ev.capabilities.load_session !== false,
                            list: ev.capabilities.list_sessions !== false,
                            fork: ev.capabilities.fork_session === true,
                        };
                    }
                }
                if (this.agentState === 'resuming' || this.agentState === 'exited'
                    || ((this.agentState === 'starting' || this.agentState === 'error')
                        && (completedLogin || livePostLoginReady))) {
                    this.agentState = 'idle';
                    this.stateReason = '';
                    this.exitCode = null;
                    if (!fromCache && !this.inSnapshot) {
                        this._onLiveState?.('idle', null);
                    }
                }
                if (!fromCache) {
                    if (this.agentState === 'starting' || this.agentState === 'resuming') {
                        if (!this.inSnapshot) this._armTransientStateProbe();
                    } else {
                        this._clearTransientStateProbe();
                        this._transientProbeAttempt = 0;
                    }
                }
                if (typeof ev.current_mode === 'string' && ev.current_mode) this.currentMode = ev.current_mode;
                if (Array.isArray(ev.config_options)) this._applyConfigOptions(ev.config_options);
                this._setCommands(ev.commands);
                break;
            }

            case 'agent_status':
                if (ev.state === 'exited' || ev.state === 'sleeping') this.backgroundTasks = [];
                if (ev.state === 'exited' && this._sendingPrompt) {
                    this._failSendingPrompt(this._sendingPrompt.reqId);
                }
                if (ev.state) {
                    this.agentState = ev.state;
                    if (['idle', 'error', 'exited', 'sleeping'].includes(ev.state)) this._clearInsertChoice();
                    this.stateReason = String(ev.reason || '');
                    this.exitCode = ev.state === 'exited' && typeof ev.exit_code === 'number'
                        ? ev.exit_code
                        : null;
                    if (!fromCache && !this.inSnapshot) {
                        this._onLiveState?.(ev.state, this.exitCode);
                        if (ev.state === 'starting' || ev.state === 'resuming') {
                            this._transientProbeAttempt = 0;
                            this._armTransientStateProbe();
                        } else {
                            this._clearTransientStateProbe();
                            this._transientProbeAttempt = 0;
                            if (this._adapterRestarting && ['ready', 'idle', 'sleeping', 'error', 'exited'].includes(ev.state)) {
                                this._adapterRestarting = false;
                                if (this._legacyAdapterInfo) {
                                    this._updateLegacyAdapterBanner(this._legacyAdapterInfo);
                                }
                            }
                        }
                    }
                }
                if (ev.agent_id && ev.agent_id !== this.agentId) this._setComposerAgent(ev.agent_id);
                if (ev.agent_name) this.agentName = ev.agent_name;
                if (ev.cwd && ev.cwd !== this.cwd) {
                    this.cwd = ev.cwd;
                    this.onCwdChanged?.(this.cwd);
                } else if (ev.cwd) {
                    this.cwd = ev.cwd;
                }
                if (typeof ev.permission_mode === 'string') {
                    this.permissionMode = ev.permission_mode;
                    this.yolo = ev.permission_mode === 'yolo';
                } else if (typeof ev.yolo === 'boolean') {
                    this.yolo = ev.yolo;
                    this.permissionMode = ev.yolo ? 'yolo' : 'ask';
                }
                if (typeof ev.provider_id === 'string' && this.providerId !== ev.provider_id) {
                    this.usage = null;
                    this.providerId = ev.provider_id;
                }
                break;

            case 'session_name_update':
                if (typeof ev.name === 'string' && ev.name.trim()) {
                    this.onSessionNameChanged?.(ev.name.trim());
                }
                break;

            case 'keep_alive_update':
                this.keepAlive = Boolean(ev.keep_alive);
                this._renderHeader();
                return;

            case 'auto_retry_update':
                if (ev.auto_retry_limit === null || typeof ev.auto_retry_limit === 'number') {
                    this.autoRetryLimit = ev.auto_retry_limit;
                }
                this.autoRetryStatus = ev.pending && ev.status ? ev.status : null;
                this._renderRetryBar();
                return;

            case 'turn_rewound':
                if (typeof ev.acp_session_id === 'string' && ev.acp_session_id) {
                    this.acpSessionId = ev.acp_session_id;
                }
                break;

            case 'edit_capability_update':
                this.canEditLastMessage = Boolean(ev.can_edit_last_message);
                this.editLastMessageMode = typeof ev.edit_mode === 'string'
                    ? ev.edit_mode
                    : (this.canEditLastMessage ? 'rewind' : '');
                if (!this.canEditLastMessage && this._editForkConfirmOpen) {
                    this._closeSidePanel();
                }
                this._renderEditLastBar();
                this._renderStream();
                return;

            case 'permission_mode_update': {
                if (typeof ev.permission_mode === 'string') {
                    this.permissionMode = ev.permission_mode;
                    this.yolo = ev.permission_mode === 'yolo';
                    this.restartPromptState = null;
                    this._renderHeader();
                    this._renderRestartBar();
                }
                break;
            }

            case 'permission_mode_restart_required': {
                this.restartPromptState = {
                    targetMode: String(ev.target_mode || 'yolo'),
                    reason: String(ev.reason || ''),
                };
                this._renderRestartBar();
                break;
            }

            case 'plan':
                if (Array.isArray(ev.entries)) {
                    this.planEntries = ev.entries;
                }
                break;

            case 'available_commands':
                if (ev.commands_omitted) break;
                this._setCommands(ev.commands);
                if (Array.isArray(ev.commands) && ev.commands.some(c => {
                    const n = String(c?.name || '').replace(/^\//, '').toLowerCase();
                    return n === 'undo' || n === 'rewind';
                })) {
                    this.canEditLastMessage = true;
                    if (!this.editLastMessageMode) this.editLastMessageMode = 'slash_undo';
                }
                break;

            case 'mode_update':
                if (typeof ev.mode_id === 'string') {
                    this.currentMode = ev.mode_id;
                }
                break;

            case 'models_update':
                if (ev.models && typeof ev.models === 'object') {
                    const nextId = ev.models.currentModelId || ev.models.current_model_id;
                    if (this._responseModel && nextId && nextId !== this._getModelSummary().id) this._responseModel = '';
                    this.models = ev.models;
                    if (!fromCache && Array.isArray(ev.models.availableModels) && ev.models.availableModels.length) {
                        this.onAgentSelectionChange?.({ availableModels: ev.models.availableModels });
                    }
                }
                break;

            case 'model_update':
            case 'provider_update': {
                const isProvider = ev.type === 'provider_update';
                const nextPid = isProvider ? (ev.provider_id || '') : this.providerId;
                const changedProvider = nextPid !== this.providerId;
                const hasModel = ev.model_id === null || typeof ev.model_id === 'string';
                const nextModel = hasModel ? ev.model_id || '' : this.selectedModelId;
                const changedModel = nextModel !== this.selectedModelId;
                if (changedProvider || changedModel) {
                    this.usage = null;
                    this._responseModel = '';
                }
                this.providerId = nextPid;
                if (hasModel) {
                    this.selectedModelId = nextModel;
                    if (nextModel) {
                        this.models = { ...(this.models || { availableModels: [] }), currentModelId: nextModel };
                    } else {
                        // A provider may report no model. Clear both ACP representations.
                        if (this.models) {
                            delete this.models.currentModelId;
                            delete this.models.current_model_id;
                        }
                        this.configOptions = this.configOptions.map(o => o && (o.category === 'model' || o.id === 'model')
                            ? { ...o, currentValue: '', current_value: '' } : o);
                    }
                }
                // Older omtc versions echo the previous provider on rollback.
                if (!fromCache && !this.inSnapshot && (changedProvider || changedModel)) {
                    this.onAgentSelectionChange?.({
                        provider_id: nextPid,
                        ...(hasModel ? { model_id: nextModel } : {}),
                    });
                    if (changedProvider) {
                        if (!nextPid && this._supportsSubscriptionQuota()) {
                            void this.sendCommand?.({ op: 'refresh_quota', force: false });
                        }
                        this.transcript.append({ ts, seq: 0, event: {
                            type: 'system_banner',
                            level: 'muted',
                            text: nextPid
                                ? this._tr('acp_provider_switched', 'Switched LLM provider to {name}.', { name: nextPid })
                                : this._tr('acp_provider_switched_default', 'Switched LLM provider back to device default.'),
                        } });
                    }
                }
                if (!fromCache) this._scheduleCacheFlush(false);
                break;
            }

            case 'usage_update': {
                // Native agy reports Gemini occupancy, even when the provider
                // has a different tokenizer and a different context limit.
                if (this._usesAntigravityRoute() && ev.usage_source !== 'provider') {
                    this.usage = null;
                    break;
                }
                const prev = this.usage || {};
                const pickNum = (val, fb) => (typeof val === 'number' && Number.isFinite(val) ? val : (fb ?? null));
                const next = {
                    usage_source: ev.usage_source,
                    used: pickNum(ev.used, prev.used),
                    size: pickNum(ev.size, prev.size),
                    total_tokens: pickNum(ev.total_tokens ?? ev.totalTokens, prev.total_tokens),
                    input_tokens: pickNum(ev.input_tokens ?? ev.inputTokens, prev.input_tokens),
                    output_tokens: pickNum(ev.output_tokens ?? ev.outputTokens, prev.output_tokens),
                    cached_read_tokens: pickNum(ev.cached_read_tokens ?? ev.cachedReadTokens, prev.cached_read_tokens),
                    cached_write_tokens: pickNum(ev.cached_write_tokens ?? ev.cachedWriteTokens, prev.cached_write_tokens),
                    thought_tokens: pickNum(ev.thought_tokens ?? ev.thoughtTokens, prev.thought_tokens),
                    session_total_tokens: pickNum(ev.session_total_tokens, prev.session_total_tokens),
                    session_input_tokens: pickNum(ev.session_input_tokens, prev.session_input_tokens),
                    session_output_tokens: pickNum(ev.session_output_tokens, prev.session_output_tokens),
                    session_cached_read_tokens: pickNum(ev.session_cached_read_tokens, prev.session_cached_read_tokens),
                    session_cached_write_tokens: pickNum(ev.session_cached_write_tokens, prev.session_cached_write_tokens),
                    session_thought_tokens: pickNum(ev.session_thought_tokens, prev.session_thought_tokens),
                    cost: ev.cost ?? prev.cost ?? null,
                };
                this.usage = next;
                break;
            }

            case 'subscription_quota': {
                this.subscriptionQuota = (ev.quota && typeof ev.quota === 'object') ? ev.quota : null;
                this._quotaRefreshing = false;
                clearTimeout(this._quotaRefreshTimer);
                this._quotaRefreshTimer = null;
                break;
            }

            case 'subscription_quota_refresh_done': {
                this._quotaRefreshing = false;
                clearTimeout(this._quotaRefreshTimer);
                this._quotaRefreshTimer = null;
                this._footerState = null;
                this._renderComposerFooter();
                break;
            }

            case 'banked_reset_result': {
                this._bankedResetBusy = false;
                const outcome = String(ev.outcome || '').trim();
                let text = '';
                if (outcome === 'reset') {
                    text = this._tr('acp_quota_banked_reset_ok', 'Rate-limit windows reset. Refreshing quota…');
                } else if (outcome === 'alreadyRedeemed') {
                    text = this._tr('acp_quota_banked_reset_already', 'This reset was already redeemed.');
                } else if (outcome === 'nothingToReset') {
                    text = this._tr('acp_quota_banked_reset_nothing', 'No rate-limit window is currently eligible for reset.');
                } else if (outcome === 'noCredit') {
                    text = this._tr('acp_quota_banked_reset_no_credit', 'No banked reset credits available.');
                } else if (outcome === 'cooldown') {
                    text = this._tr('acp_quota_banked_reset_cooldown', 'A reset was just used; please wait before trying again.');
                } else if (outcome === 'rate_limited') {
                    text = this._tr('acp_quota_banked_reset_rate_limited', 'Too many reset requests. Please try again in a moment.');
                } else if (outcome === 'auth_error') {
                    text = this._tr('acp_quota_banked_reset_auth_error', 'OAuth sign-in required or expired. Please sign in again.');
                } else {
                    text = this._tr('acp_quota_banked_reset_failed', 'Failed to redeem reset: {msg}', {
                        msg: String(ev.message || outcome || 'error'),
                    });
                }
                this._bankedResetFeedback = { ok: Boolean(ev.ok), text };
                this._footerState = null;
                this._renderComposerFooter();
                break;
            }

            case 'queue_update':
                this.queuedPrompts = Array.isArray(ev.items) ? ev.items : [];
                if (!fromCache && (!this.inSnapshot || !seq)) this._syncInsertChoice(ev.interrupt);
                for (const q of this.queuedPrompts) {
                    if (q?.client_req_id) this._inflightPromptDrafts.delete(q.client_req_id);
                }
                if (this._sendingPrompt) {
                    const matchedById = this.queuedPrompts.some(q => q?.client_req_id === this._sendingPrompt.reqId);
                    const matchedLegacy = this._sendingPrompt.isQueue
                        && !this.queuedPrompts.some(q => q?.client_req_id)
                        && this.queuedPrompts.length > this._sendingPrompt.prevQueueLen;
                    if (matchedById || matchedLegacy) {
                        this._ackSendingPrompt(this._sendingPrompt.reqId);
                    }
                }
                break;

            case 'config_update':
                if (Array.isArray(ev.config_options)) {
                    this._applyConfigOptions(ev.config_options);
                }
                break;

            case 'user_message': {
                this.previousConversation = null;
                if (typeof ev.client_req_id === 'string' && ev.client_req_id) {
                    this._inflightPromptDrafts.delete(ev.client_req_id);
                }
                if (this._sendingPrompt && (!ev.client_req_id || ev.client_req_id === this._sendingPrompt.reqId)) {
                    this._ackSendingPrompt(this._sendingPrompt.reqId);
                }
                this._activeTurnGoalRev = Number.isSafeInteger(ev.goal_rev) ? ev.goal_rev : this._goalRev;
                break;
            }

            case 'turn_error': {
                if (!fromCache && this._sendingPrompt && (!ev.client_req_id || ev.client_req_id === this._sendingPrompt.reqId)) {
                    this._failSendingPrompt(this._sendingPrompt.reqId);
                } else if (!fromCache && typeof ev.client_req_id === 'string' && ev.client_req_id) {
                    const rejectedDraft = this._inflightPromptDrafts.get(ev.client_req_id);
                    if (rejectedDraft) {
                        this._inflightPromptDrafts.delete(ev.client_req_id);
                        this._queuedDrafts.delete(ev.client_req_id);
                        this._restoreDraftToComposer(rejectedDraft);
                    }
                }
                if (!fromCache && !this.inSnapshot && this._adapterRestarting) {
                    this._adapterRestarting = false;
                    this._updateLegacyAdapterBanner(this._legacyAdapterInfo);
                }
                break;
            }

            case 'goal_update': {
                const nextGoal = ev.goal && typeof ev.goal === 'object' && ev.goal.objective
                    ? { ...ev.goal }
                    : null;
                this.activeGoal = nextGoal;
                this._goalRev = Number.isSafeInteger(ev.goal_rev) ? ev.goal_rev : (this._goalRev + 1);
                this.goalConfirmingClear = false;
                if (nextGoal) {
                    this._clearedGoalUndo = null;
                    if (this._goalUndoTimer) {
                        clearTimeout(this._goalUndoTimer);
                        this._goalUndoTimer = null;
                    }
                } else {
                    this.goalEditing = false;
                    this.goalMinimized = false;
                    this.goalExpanded = false;
                }
                if (!fromCache && !this.inSnapshot && this._sendingPrompt
                    && /^\/goal(?:\s|$)/i.test(String(this._sendingPrompt.text || '').trim())) {
                    this._ackSendingPrompt(this._sendingPrompt.reqId);
                }
                break;
            }

            case 'turn_done': {
                this._clearInsertChoice();
                if (this._activeTurnGoalRev === this._goalRev
                    && this.activeGoal?.objective && this.activeGoal.status === 'active') {
                    for (let i = this.items.length - 1; i >= 0; i--) {
                        const it = this.items[i];
                        if (it.kind === 'user') break;
                        if (it.kind === 'assistant' && it.text) {
                            const { lastMarker } = extractGoalMarkers(it.text);
                            if (lastMarker) {
                                this.activeGoal = {
                                    ...this.activeGoal,
                                    status: lastMarker,
                                    updated_at_ms: ts,
                                };
                                break;
                            }
                        }
                    }
                }
                break;
            }

            case 'session_list_result': {
                this.historyLoading = false;
                if (typeof ev.error === 'string' && ev.error) {
                    this.historyError = ev.error;
                    this.historyAppending = false;
                } else {
                    this.historyError = '';
                    const incoming = Array.isArray(ev.sessions) ? ev.sessions : [];
                    if (this.historyAppending) {
                        const seen = new Set(this.historyItems.map(s => s.session_id));
                        for (const item of incoming) {
                            if (item?.session_id && !seen.has(item.session_id)) {
                                seen.add(item.session_id);
                                this.historyItems.push(item);
                            }
                        }
                    } else {
                        this.historyItems = incoming.slice();
                    }
                    this.historyAppending = false;
                    this.historyNextCursor = typeof ev.next_cursor === 'string' && ev.next_cursor ? ev.next_cursor : null;
                    if ('supports_list' in ev || 'supports_load' in ev || 'supports_fork' in ev) {
                        this.sessionCapabilities = {
                            load: ev.supports_load !== false,
                            list: ev.supports_list !== false,
                            fork: ev.supports_fork === true,
                        };
                    }
                }
                this._renderHistoryPopover();
                return;
            }

            default:
                break;
        }

        this._scheduleRender();
    }

    get items() { return this.transcript.items; }

    get pendingPerms() { return this.transcript.pendingPerms; }

    showError(message) {
        if (!message) return;
        this.transcript.append({
            seq: 0, ts: Date.now(), event: { type: 'system_banner', level: 'error', text: String(message) },
        });
        this._scheduleRender();
    }

    _scheduleRender() {
        if (this._destroyed || this.inSnapshot || this._renderScheduled) return;
        this._renderScheduled = true;
        const flush = () => {
            this._renderScheduled = false;
            if (!this._destroyed && !this.inSnapshot) this.render();
        };
        if (typeof requestAnimationFrame === 'function') {
            requestAnimationFrame(flush);
        } else {
            flush();
        }
    }

    render() {
        this._renderHeader();
        this.returnPreviousBtn.hidden = !(this._childReturn || this.previousConversation) || !this.sessionCapabilities.load
            || !this._canStartNewSession();
        this.returnPreviousBtn.textContent = this._childReturn ? this._tr('ar_parent', 'Back to parent') : this._tr('acp_return_previous', 'Resume previous conversation');
        this._renderReconnectBar();
        this._renderRestartBar();
        if (!this.autoFollow) {
            this._withHistoryAnchor(() => {
                this._renderPlanBar();
                this._renderHistoryButton();
                this._renderStream();
            }, false);
        } else {
            this._renderPlanBar();
            this._renderHistoryButton();
            this._renderStream();
        }
        this._updateTaskClock();
        this._preserveHistoryAnchor = false;
        this._renderPermTray();
        this._renderExitedBar();
        this._renderQueueBar();
        this._renderGoalBar();
        this._renderComposerFooter();
        this._syncActionButton();
        this._syncJumpBottomButton();
        if (this.autoFollow) {
            this._scrollToBottom(false);
            this._previousScrollTop = this.streamWrap.scrollTop;
            this._primeHistory();
        }
    }

    _updateTaskClock() {
        const clock = (this.workingSlot || this.stream).querySelector('.acp-task-clock');
        if (!clock) {
            clearInterval(this._taskClock);
            this._taskClock = null;
            return;
        }
        clock.textContent = formatAcpDuration(Math.max(0, Date.now() - Number(clock.dataset.start)));
        if (!this._taskClock) this._taskClock = setInterval(() => this._updateTaskClock(), 1000);
    }

    _stateLabel(state) {
        if (state === 'resuming' && this.stateReason === 'new_session') {
            return this._tr('acp_state_new_session', 'Starting new conversation…');
        }
        const stateLabels = {
            starting: this._tr('acp_state_starting', 'Starting…'),
            idle: this._tr('acp_state_idle', 'Ready'),
            sleeping: this._tr('acp_state_sleeping', 'Sleeping'),
            resuming: this.stateReason === 'provider_switch'
                ? this._tr('acp_state_switching_provider', 'Switching provider…')
                : this._tr('acp_state_resuming', 'Resuming…'),
            thinking: this._tr('acp_state_thinking', 'Thinking…'),
            running_tool: this._tr('acp_state_running_tool', 'Running tool…'),
            awaiting_permission: this._tr('acp_state_awaiting_permission', 'Approval needed'),
            error: this._tr('acp_state_error', 'Error'),
            exited: this._tr('acp_state_exited', 'Exited'),
        };
        return stateLabels[state] || state || 'idle';
    }

    _permissionLabel(mode) {
        if (mode === 'yolo') return this._tr('acp_perm_mode_yolo', 'Full auto (YOLO)');
        if (mode === 'auto_edit') return this._tr('acp_perm_mode_auto_edit', 'Auto-edit (workspace files)');
        return this._tr('acp_perm_mode_ask', 'Ask every time');
    }

    _renderHeader() {
        if (this._logoId !== this.agentId || !this.agentLogoIcon.firstChild) {
            this._logoId = this.agentId;
            this.agentLogoIcon.replaceChildren(makeAgentLogoSvg(this.doc, this.agentId));
        }
        const displayName = this.agentName || this.agentId || 'Agent';
        const status = this._stateLabel(this.agentState);
        const pm = this.permissionMode || (this.yolo ? 'yolo' : 'ask');
        this.agentBadge.textContent = displayName;
        this.agentLogoBtn.title = [
            displayName + (this.agentVersion ? ` v${this.agentVersion}` : ''),
            this.cwd ? `${this._tr('working_dir', 'Directory')}: ${this.cwd}` : '',
            `${this._tr('status', 'Status')}: ${status}`,
        ].filter(Boolean).join('\n');
        this.agentLogoBtn.setAttribute('aria-label', displayName);
        this.versionEl.textContent = this.agentVersion ? `v${this.agentVersion}` : '';
        this.versionEl.hidden = !this.agentVersion;
        this.cwdEl.textContent = this.isMobile ? compactTailPath(this.cwd) : (this.cwd || '');
        const cwdHint = this._tr('acp_cwd_click_hint', 'Click to switch working directory');
        this.cwdEl.title = this.cwd ? `${this.cwd}\n${cwdHint}` : cwdHint;
        this.cwdEl.hidden = !this.cwd;
        if (!this.cwdPopover.hidden) this._renderCwdPopover();
        if (this.historyBtn) {
            this.newSessionWrap.hidden = !this.omtcCapabilities.newSession;
            this.newSessionBtn.hidden = !this.omtcCapabilities.newSession;
            const blocker = this._newSessionBlocker();
            this.newSessionBtn.disabled = Boolean(this._newSessionRequest);
            this.newSessionBtn.classList.toggle('is-blocked', Boolean(blocker && !this._newSessionRequest));
            if (blocker) this.newSessionBtn.setAttribute('aria-disabled', 'true');
            else this.newSessionBtn.removeAttribute('aria-disabled');
            const baseLabel = this._tr('acp_new_session', 'New agent conversation');
            this.newSessionBtn.title = blocker ? blocker.reason : baseLabel;
            this.newSessionBtn.setAttribute('aria-label', baseLabel);
            if (!blocker && this.newSessionPopover && !this.newSessionPopover.hidden) {
                this._closePopup();
            }
            const histLabel = this._tr('acp_history_btn', 'History');
            const icon = makeHistoryClockIconSvg(this.doc, 14);
            icon.classList.add('acp-history-btn-icon');
            this.historyBtn.replaceChildren(icon);
            if (!this.isMobile) {
                const textSpan = this._node('span', 'acp-history-btn-label', histLabel);
                this.historyBtn.appendChild(textSpan);
            }
            this.historyBtn.title = this._tr('acp_history_title', 'Historical sessions');
            this.historyBtn.setAttribute('aria-label', this._tr('acp_history_title', 'Historical sessions'));
        }
        if (!this.historyPopover.hidden) this._renderHistoryPopover();
        this.providerBadge.textContent = this._activeProviderLabel();
        this.providerBadge.hidden = !this.providerId;
        this._activeTools = this._currentTools();
        const [first] = this._activeTools;
        this.statusPill.className = 'acp-status-pill state-' + (first ? 'running_tool' : this.agentState || 'idle');
        const liveBackground = this.backgroundTasks.filter(task => ['started', 'running'].includes(task.state));
        const liveChildren = liveBackground.filter(task => task.kind === 'child');
        const liveBg = liveBackground.filter(task => task.kind !== 'child');
        const liveBgToolIds = new Set(liveBackground.map(t => t.tool_call_id).filter(Boolean));
        const isChildTool = item => {
            const input = item.rawInput || {};
            const output = item.rawOutput || {};
            const tool = String(input.tool_name || item.title || '');
            return Boolean(
                input.subagent_type || input.agent_type || output.agent_id || output.agentId
                || /^(?:Run )?(?:invoke_subagent|spawn_agent|subagent|task|agent|delegate_task|launch_agent)(?:\b|:)/i.test(tool)
            );
        };
        const activeChildTools = this._activeTools.filter(it => !liveBgToolIds.has(it.toolCallId) && isChildTool(it));
        const activeFgTools = this._activeTools.filter(it => !liveBgToolIds.has(it.toolCallId) && !isChildTool(it));
        const activeChildCount = liveChildren.length + activeChildTools.length;
        const activeBgCount = liveBg.length;

        const pillParts = [];
        if (activeChildCount > 0) {
            pillParts.push(this._tr('ar_liveSubagents', '{n} subagent(s)', { n: activeChildCount }));
        }
        if (activeBgCount > 0) {
            pillParts.push(this._tr('ar_liveBackground', '{n} in background', { n: activeBgCount }));
        }
        if (this.agentState === 'sleeping' && this.stateReason === 'memory_pressure') {
            pillParts.push(this._tr('acp_state_sleeping_memory', 'Sleeping (RAM)'));
        } else if (activeFgTools.length > 0) {
            const runningLabel = this._tr('ar_progress', 'In progress');
            pillParts.push(activeFgTools.length > 1 ? `${runningLabel} · ${activeFgTools.length}` : runningLabel);
        } else if (!pillParts.length || (this.agentState && !['idle', 'running_tool'].includes(this.agentState))) {
            pillParts.push(status);
        }
        this.statusPill.textContent = pillParts.join(' · ');
        this.statusPill.title = [this._tr('ar_tasks', 'Session tasks'), ...this._activeTools.map(item => this._toolLabel(item))].join('\n');
        this.statusPill.setAttribute('aria-label', this.statusPill.textContent + ' · ' + this.statusPill.title);
        if (this.keepAliveBtn) {
            this.keepAliveBtn.hidden = Boolean(this.isMobile);
            this.keepAliveBtn.classList.toggle('is-active', Boolean(this.keepAlive));
            this.keepAliveBtn.setAttribute('aria-pressed', this.keepAlive ? 'true' : 'false');
            const kaTitle = this.keepAlive
                ? this._tr('acp_keep_alive_on_hint', 'Pinned: exempt from idle sleep & memory eviction (click to release)')
                : this._tr('acp_keep_alive_off_hint', 'Pin session to prevent automatic sleep & memory eviction');
            this.keepAliveBtn.title = kaTitle;
            this.keepAliveBtn.setAttribute('aria-label', kaTitle);
            this.keepAliveBtn.replaceChildren(makeMenuIconSvg(this.doc, this.keepAlive ? 'pin' : 'pin', 13));
            if (this.keepAlive) {
                this.keepAliveBtn.appendChild(this._node('span', 'acp-keep-alive-label', this._tr('acp_keep_alive_short', 'Pinned')));
            }
        }

        this.yoloBadge.classList.toggle('is-auto-edit', pm === 'auto_edit');
        this.yoloBadge.classList.toggle('is-yolo', pm === 'yolo');
        const permShort = pm === 'yolo' ? 'YOLO' : (pm === 'auto_edit'
            ? this._tr('acp_perm_short_auto_edit', 'Auto-Edit')
            : this._tr('acp_perm_short_ask', 'Ask'));
        const activeMode = this.modes.find(m => m.id === this.currentMode) || this.modes[0];
        const modeShort = activeMode ? (activeMode.name || activeMode.id) : '';
        this.yoloBadge.textContent = permShort;
        if (!this.isMobile && modeShort) {
            this.yoloBadge.appendChild(this._node('span', 'acp-perm-mode-detail', ' · ' + modeShort));
        }
        this.yoloBadge.append(' ▾');
        this.yoloBadge.title = modeShort
            ? `${this._permissionLabel(pm)} · ${modeShort}`
            : this._permissionLabel(pm);
        if (!this.permMenu.hidden) this._renderMenu();

        if (this.agentInfoCard.hidden) return;
        // Streaming updates must not detach a focused or pressed control.
        if (!this._agentInfoRows) {
            const info = this._agentInfoRows = this._node('div', 'acp-agent-info-rows');
            const title = this._node('div', 'acp-agent-info-title');
            this._infoName = this._node('strong', '');
            this._infoVersion = this._node('span', 'acp-info-ver');
            this._infoStatus = this._node('span', '');
            title.append(this._infoName, this._infoVersion, this._infoStatus);
            info.append(title);
            this.agentInfoCard.prepend(info);
            this._infoFields = new Map();
        }
        const shortName = displayName.startsWith('@') && resolveBuiltinAcpAgent(this.agentId)?.displayName;
        this._infoName.title = displayName;
        this._infoName.textContent = shortName || displayName;
        this._infoVersion.hidden = !this.agentVersion;
        this._infoVersion.textContent = this.versionEl.textContent;
        this._infoStatus.className = this.statusPill.className;
        this._infoStatus.textContent = this.statusPill.textContent;
        const model = this._getModelSummary();
        for (const [index, [key, value, copyOpts, directory]] of [
            [this._tr('acp_info_model', 'Model'), model.id && (model.name || model.id), null],
            [this._tr('acp_info_perm', 'Permission'), this.yoloBadge.title, null],
            [this._tr('acp_info_provider', 'Provider'), this._activeProviderLabel(), null],
            [this._tr('working_dir', 'Directory'), this.cwd, null, true],
            [this._tr('acp_info_session_id', 'Agent Session ID'), this.acpSessionId, {
                label: this._tr('acp_copy_session_id', 'Copy Agent session ID'),
                className: 'acp-copy-btn acp-sid-copy-btn',
            }],
            [this._tr('session_info_id', 'OMT Session ID'), this.sessionId || this.session?.id, {
                label: this._tr('acp_copy_omt_session_id', 'Copy OMT session ID'),
                className: 'acp-copy-btn acp-omt-sid-copy-btn',
            }],
        ].entries()) {
            const prev = this._infoFields.get(index);
            if (prev && prev.value === value && prev.key === key && prev.label === copyOpts?.label) continue;
            if (!value) {
                prev?.row.remove();
                this._infoFields.delete(index);
                continue;
            }
            const row = this._node('div', 'acp-agent-info-row');
            const valWrap = this._node('span', 'acp-agent-info-v-wrap');
            const text = this._node(copyOpts || directory ? 'button' : 'span', 'acp-agent-info-v', value);
            text.title = value;
            valWrap.appendChild(text);
            if (directory) {
                text.classList.add('acp-info-directory');
                text.title = this.cwdEl.title;
                text.onclick = () => this.cwdEl.click();
            }
            if (copyOpts) {
                row.classList.add('acp-info-id');
                text.type = 'button';
                const expandedIds = this._expandedInfoIds ||= new Set();
                const toggle = expanded => {
                    if (expanded) expandedIds.add(value);
                    else expandedIds.delete(value);
                    text.setAttribute('aria-expanded', String(expanded));
                    text.textContent = expanded || value.length <= 17 ? value : value.slice(0, 8) + '…' + value.slice(-6);
                };
                toggle(expandedIds.has(value));
                text.onclick = () => toggle(text.getAttribute('aria-expanded') !== 'true');
                valWrap.appendChild(this._makeCopyButton(value, {
                    label: copyOpts.label,
                    className: copyOpts.className,
                    size: 12,
                }));
            }
            row.append(this._node('span', 'acp-agent-info-k', key), valWrap);
            if (prev) prev.row.replaceWith(row);
            else {
                const next = [...this._infoFields.keys()].filter(i => i > index).sort((a, b) => a - b)[0];
                this._agentInfoRows.insertBefore(row, this._infoFields.get(next)?.row || null);
            }
            this._infoFields.set(index, { row, value, key, label: copyOpts?.label });
        }
        if (this._agentActions?.dataset.agent === this.agentId) return;
        this._agentActions?.remove();
        const actions = this._agentActions = this._node('div', 'ar-line ar-task-actions');
        actions.dataset.agent = this.agentId;
        this.agentInfoCard.appendChild(actions);
        const tasks = this._node('button', 'modal-btn', this._tr('ar_tasks', 'Session tasks'));
        tasks.onclick = () => this._openTasks();
        actions.appendChild(tasks);
        if (this.openAgentResources && ['codex', 'claude', 'pi', 'opencode', 'qoder', 'antigravity'].includes(this.agentId)) {
            for (const kind of ['skills', 'mcp']) {
                const b = this._node('button', 'modal-btn', kind === 'skills' ? 'Skills' : 'MCP');
                b.onclick = () => {
                    this._closePopup();
                    this.openAgentResources(this.agentId, this.cwd, kind);
                };
                actions.appendChild(b);
            }
        }
    }

    _toolLabel(item, compact = false) {
        const input = item.rawInput || {};
        const command = input.CommandLine || input.command || input.cmd;
        const summary = input.toolSummary || input.description || item.toolSummary;
        const file = input.Path || input.file_path || input.path || item.locations?.[0]?.path;
        const title = String(item.title || item.toolKind || 'Tool').replace(/^Run /, '');
        const words = typeof command === 'string' ? command.trim().split(/\s+/, 2) : [];
        const rawProgram = words[0]?.split('/').pop();
        const shellBoilerplate = /^(?:set|cd|export|if|for|while|env|true|false|sleep|\{|\()$/.test(rawProgram || '');
        const program = shellBoilerplate && summary ? '' : rawProgram;
        const script = /^(?:python[\d.]*|node|bash|sh|ruby)$/.test(program) && words[1] && !words[1].startsWith('-');
        const executable = script ? words[1].split('/').pop() : program;
        const label = executable || (file ? item.toolKind : (shellBoilerplate && summary ? '' : title));
        const detail = summary || file || command;
        if (title === 'invoke_subagent') return [title,input.Role,input.TypeName].filter(Boolean).join(' · ');
        if (input.Action && ['manage_task','manage_subagents'].includes(title)) return [title, input.Action, input.TaskId].filter(Boolean).join(' · ');
        if (!label && detail) return String(detail).replace(/\s+/g, ' ').trim().slice(0, 160);
        if (!detail || detail === label) return String(label).slice(0, 160);
        const short = String(detail).replace(/\s+/g, ' ').trim().slice(0, 160);
        if (compact && executable) return executable;
        return label + ' · ' + short;
    }

    async _restoreRunningTools() {
        const transcript = this.transcript;
        const tools = this._currentTools().filter(item => item.parts);
        if (!tools.length) return;
        try {
            await this._history.details(tools.flatMap(item => item.parts));
            if (this._destroyed || transcript !== this.transcript) return;
            for (const item of tools) if (item.parts) transcript.restoreDetails(item);
            if (this._taskPanel) this._taskPanel.dirty = true;
            this._scheduleRender();
        } catch {
            // The title remains available offline. Opening the task retries detail loading.
        }
    }

    _currentTools() {
        if (!['thinking', 'running_tool'].includes(this.agentState)) return [];
        const result = [];
        for (let i = this.items.length - 1; i >= 0; --i) {
            const item = this.items[i];
            if ((item.kind === 'user' && !item.steering) || item.kind === 'history_gap') break;
            if (item.kind === 'tool' && ['pending', 'in_progress'].includes(item.status)) result.push(item);
        }
        return result;
    }

    _taskState(state) {
        return ({started:'progress', running:'progress', completed:'ended', idle:'idle',
            cancelled:'taskCancelled', stopped:'taskCancelled', failed:'failed'})[state] || 'unknown';
    }

    _taskRecords() {
        const rows = [];
        const active = new Set(this._currentTools());
        const unmatched = new Set(this.backgroundTasks);
        const managed = new Set();
        for (const item of Array.from(this.transcript.toolMap.values()).reverse()) {
            const input = item.rawInput || {};
            const output = item.rawOutput || {};
            const tool = String(input.tool_name || item.title || '');
            if (this.agentId === 'antigravity' && /^(Run )?manage_task$/.test(tool)
                && typeof input.TaskId === 'string' && /^[a-zA-Z0-9_./-]{1,256}$/.test(input.TaskId)
                && !active.has(item)) {
                if (!managed.has(input.TaskId)) {
                    managed.add(input.TaskId);
                    rows.push({item,id:input.TaskId,type:'background',state:'unknown',managed:true});
                }
                continue;
            }
            const child = input.subagent_type || input.agent_type || output.agent_id || output.agentId
                || /^(?:Run )?(?:invoke_subagent|spawn_agent|subagent|task|agent|delegate_task|launch_agent)(?:\b|:)/i.test(tool);
            const background = input.run_in_background === true || input.background === true
                || output.backgroundTaskId || output.background_task_id || output.shell_id
                || /^(?:background_task|background command|run_in_background)\b/i.test(tool);
            const id = output.agent_id || output.agentId || output.backgroundTaskId || output.background_task_id
                || output.task_id || output.taskId || output.shell_id;
            const task = this.backgroundTasks.find(task => task.tool_call_id
                ? task.tool_call_id === item.toolCallId : id && task.id === id);
            if (task) unmatched.delete(task);
            const command = item.toolKind === 'execute' || input.command || input.CommandLine;
            const asyncCommand = this.agentId === 'antigravity' && input.CommandLine
                && Number.isFinite(input.WaitMsBeforeAsync) && input.WaitMsBeforeAsync >= 0
                && (item.endedAt || Date.now()) - item.ts > input.WaitMsBeforeAsync;
            const type = child || task?.kind === 'child' ? 'child' : background || asyncCommand || task ? 'background' : command ? 'command' : 'tool';
            const detached = background || (child && (id || /^(?:Run )?(?:invoke_subagent|spawn_agent)\b/i.test(tool)));
            let state = ({ completed: detached ? 'submitted' : 'ended', failed: 'failed', pending: 'taskPending',
                cancelled: 'taskCancelled', canceled: 'taskCancelled', in_progress: 'progress' })[item.status] || 'unknown';
            if (['progress', 'taskPending'].includes(state) && !active.has(item)) state = 'unknown';
            rows.push({item, id: task?.id || id, type, state, task});
        }
        for (const task of unmatched) {
            const item = {toolCallId: 'task:' + task.id, title: task.id, ts: task.ts};
            rows.push({item, id: task.id, type: task.kind === 'child' ? 'child' : 'background', task});
        }
        for (const row of rows) {
            if (row.task) row.state = this._taskState(row.task.state);
        }
        const rank = row => ['progress','taskPending'].includes(row.state) ? 0 : 1;
        return rows.sort((a,b) => rank(a) - rank(b) || b.item.ts - a.item.ts);
    }

    _cleanPermTitle(raw, singleLine = false) {
        let s = String(raw || '').trim();
        if (s.length >= 2 && s.startsWith('`') && s.endsWith('`') && !s.startsWith('```')) {
            s = s.slice(1, -1).trim();
        }
        return singleLine ? s.replace(/\s+/g, ' ').trim() : s;
    }

    _inferSubagentToolKind(name) {
        const lower = String(name || '').toLowerCase();
        if (/(?:bash|exec|command|shell|terminal)/.test(lower)) return 'execute';
        if (/(?:write|edit|patch|replace)/.test(lower)) return 'edit';
        if (/(?:grep|search|glob|find)/.test(lower)) return 'search';
        if (/(?:read|view|list)/.test(lower)) return 'read';
        return 'other';
    }

    _renderSubagentToolCard(toolItem, onToggle) {
        const meta = TOOL_KIND_META[toolItem.toolKind] || TOOL_KIND_META.other;
        const card = this._node('div', `acp-tool-card status-${toolItem.status || 'completed'}${toolItem.expanded ? ' expanded' : ''}`);
        const head = this._node('button', 'acp-tool-header');
        head.type = 'button';
        const icon = this._node('span', 'acp-tool-icon', meta.icon);
        const title = this._node('span', 'acp-tool-title', toolItem.title);
        title.title = toolItem.title;
        const badge = this._node('span', `acp-tool-status status-${toolItem.status || 'completed'}`);
        badge.textContent = toolItem.status === 'completed' ? '✓' : toolItem.status === 'failed' ? '✕' : '⋯';
        const hasBody = toolItem.rawInput != null || (typeof toolItem.rawOutput === 'string' && toolItem.rawOutput.length > 0);
        head.append(icon, title, badge);
        if (hasBody) {
            head.appendChild(this._node('span', 'acp-tool-caret', toolItem.expanded ? '▾' : '▸'));
            head.onclick = onToggle;
        } else {
            head.disabled = true;
        }
        card.appendChild(head);
        if (hasBody && toolItem.expanded) {
            const body = this._node('div', 'acp-tool-body');
            if (toolItem.rawInput != null) {
                const rawText = typeof toolItem.rawInput === 'string'
                    ? toolItem.rawInput
                    : JSON.stringify(toolItem.rawInput, null, 2);
                body.appendChild(this._node('pre', 'acp-tool-pre', rawText));
            }
            if (typeof toolItem.rawOutput === 'string' && toolItem.rawOutput.length > 0) {
                body.appendChild(this._node('pre', 'acp-tool-pre acp-tool-output', toolItem.rawOutput));
            }
            card.appendChild(body);
        }
        return card;
    }

    _openTasks(focusActive = false) {
        this._closePopup();
        if (this._taskPanel) return;
        const t = (key, vars) => this._tr(`ar_${key}`, key, vars);
        const overlay = this._node('div', 'modal-overlay ar-overlay');
        const panel = this._node('div', 'modal-content ar-panel ar-tasks-panel');
        panel.setAttribute('role', 'dialog');
        panel.setAttribute('aria-label', t('tasks'));
        overlay.appendChild(panel);
        this.doc.body.appendChild(overlay);
        const header = this._node('div', 'ar-line');
        const iconButton = (label, path) => {
            const button = this._node('button', 'ar-task-icon');
            button.type = 'button';
            button.title = label;
            button.setAttribute('aria-label', label);
            button.appendChild(makeSvgIcon(this.doc, '0 0 24 24', [{ d: path }], 18));
            return button;
        };
        const close = iconButton(t('close'), 'M6 6l12 12M6 18L18 6');
        const refresh = iconButton(t('taskRefresh'), 'M20 4v6h-6M20 10a8 8 0 1 0-.6 6');
        const count = this._node('span', 'ar-task-count');
        const heading = this._node('strong', 'ar-grow', t('tasks'));
        heading.appendChild(count);
        header.append(heading, refresh, close);

        const tabsBar = this._node('div', 'ar-tabs');
        tabsBar.setAttribute('role', 'tablist');
        const makeTab = (tabId, label) => {
            const btn = this._node('button', 'ar-tab');
            btn.type = 'button';
            btn.dataset.tab = tabId;
            btn.setAttribute('role', 'tab');
            const dot = this._node('span', 'ar-tab-dot');
            dot.hidden = true;
            const text = this._node('span', '', label);
            const badge = this._node('span', 'ar-tab-count', '0');
            btn.append(dot, text, badge);
            return { btn, dot, badge };
        };
        const subagentTab = makeTab('subagents', t('subagents'));
        const bgTab = makeTab('background', t('bgTasksTab'));
        tabsBar.append(subagentTab.btn, bgTab.btn);

        const filterBar = this._node('div', 'ar-filter-bar');
        const kindPills = this._node('div', 'ar-filter-pills');
        const filterRight = this._node('div', 'ar-filter-right');
        const activeToggle = this._node('button', 'ar-active-toggle');
        activeToggle.type = 'button';
        const draftAction = (label, prompt) => {
            const ask = this._node('button', 'modal-btn', t(label));
            ask.type = 'button';
            ask.title = t('askTasksHint');
            ask.onclick = () => {
                if (this.isFrozen() || this.editingLastMessage || this.textarea.value || this.pendingAttachments.length) {
                    this.showToast?.(t('taskDraftBusy'));
                    return;
                }
                dismiss();
                this.textarea.value = prompt;
                this.textarea.dispatchEvent(new this.doc.defaultView.Event('input', {bubbles:true}));
                this.textarea.focus();
            };
            return ask;
        };
        const askTasksBtn = this.agentId === 'antigravity' ? draftAction('askTasks', t('taskListPrompt')) : null;
        filterRight.appendChild(activeToggle);
        if (askTasksBtn) filterRight.appendChild(askTasksBtn);
        filterBar.append(kindPills, filterRight);

        const body = this._node('div', 'ar-body');
        const stop = this._node('button', 'modal-btn danger', t('taskCancel'));
        const footer = this._node('div', 'ar-line ar-footer');
        const warning = this._node('span', 'ar-grow', t('taskConfirm'));
        const back = this._node('button', 'modal-btn', t('back'));
        let confirmingTurn;
        const reset = () => { warning.hidden = back.hidden = true; confirmingTurn = null; };
        back.onclick = reset;
        reset();
        footer.append(warning, back, stop);
        const hint = this._node('div', 'ar-note', this.agentId === 'antigravity' ? t('agyHint') : t('taskHint'));
        const sid = this.acpSessionId;
        const agent = this.agentId;
        const childBar = this._node('div', 'ar-child-bar');
        const up = this._node('button', 'modal-btn', t('back'));
        up.type = 'button';
        const picker = this._node('select', 'ar-grow');
        picker.setAttribute('aria-label', t('child'));
        const childStatusBadge = this._node('span', 'ar-state');
        const childIdBtn = this._node('button', 'ar-child-id-chip');
        childIdBtn.type = 'button';
        childBar.append(up, picker, childStatusBadge, childIdBtn);
        const composer = this._node('div', 'ar-controls');
        const message = this._node('textarea', 'ar-child-input');
        message.placeholder = t('childMessage');
        message.setAttribute('aria-label', message.placeholder);
        const actions = this._node('div','ar-line');
        const relay = this._node('button','modal-btn', t('relay'));
        const terminate = this._node('button','modal-btn danger',t('childStop'));
        const enter = this._node('button','modal-btn',t('enterChild'));
        const notice = this._node('div','ar-note');
        actions.append(relay, enter, terminate);
        composer.append(message, actions, notice);
        panel.append(header, tabsBar, filterBar, childBar, body, hint, footer, composer);

        const drafts = new Map();
        const childExpandedGroups = new Set();
        const childCollapsedGroups = new Set();
        const childExpandedTools = new Set();
        let selected = '', requestId, timer, confirmId, pending, unavailable;
        let children = [];
        let activeTab = null;
        let userPickedTab = false;
        let bgKind = 'all';
        let activeOnly = false;
        const valid = () => overlay.isConnected && sid === this.acpSessionId && !this.isFrozen();
        const query = () => {
            if (!valid() || !sid || !this.omtcCapabilities.subagents || !['codex','antigravity','opencode','claude','qoder'].includes(agent)) return;
            clearTimeout(timer);
            requestId = Math.random().toString(36).slice(2);
            timer = setTimeout(query, 10000);
            void this.sendCommand({op:'list_subagents', session_id:sid, request_id:requestId, child_id:selected || null});
        };
        const receive = ev => {
            if (ev.request_id !== requestId || !requestId || !valid()) return;
            clearTimeout(timer);
            unavailable = !Array.isArray(ev.rows);
            const next = ev.rows || [];
            if (JSON.stringify(children) !== JSON.stringify(next) || unavailable || hint.textContent === t('childMissing')) {
                children = next;
                render();
            }
            timer = setTimeout(query, selected ? 3000 : 6000);
        };
        const switchChild = id => {
            if (selected) drafts.set(selected, message.value);
            selected = id;
            message.value = drafts.get(id) || '';
            notice.textContent = '';
            confirmId = null;
            render();
            body.scrollTop = id ? body.scrollHeight : 0;
            query();
        };
        up.onclick = () => switchChild('');
        picker.onchange = () => switchChild(picker.value);
        subagentTab.btn.onclick = () => { activeTab = 'subagents'; userPickedTab = true; render(); };
        bgTab.btn.onclick = () => { activeTab = 'background'; userPickedTab = true; render(); };
        activeToggle.onclick = () => { activeOnly = !activeOnly; render(); };
        const cleanChildName = task => {
            const raw = task.teammate || task.role || task.description || t('child');
            return String(raw).replace(/^Resuming agent\s+[0-9a-f]+\b[:\s-]*/i, '').trim() || String(raw);
        };
        const childTitle = task => [cleanChildName(task), task.id.slice(0, 10)].join(' · ');
        const childTasks = () => {
            const byId = new Map(children.map(row => [row.id, row]));
            for (const task of this.backgroundTasks) {
                if (task.kind === 'child') {
                    const prev = byId.get(task.id);
                    const merged = { ...prev, ...task };
                    // Preserve richer meta description over transient "Resuming agent xxx" text.
                    if (prev?.description && /^Resuming agent\b/i.test(String(task.description || ''))) {
                        merged.description = prev.description;
                    }
                    byId.set(task.id, merged);
                }
            }
            const list = [...byId.values()];
            const rank = row => ['progress', 'taskPending'].includes(this._taskState(row.state)) ? 0 : 1;
            return list.sort((a, b) => rank(a) - rank(b) || (b.ts || 0) - (a.ts || 0));
        };
        const current = () => childTasks().find(task => task.id === selected);
        const operate = async stopChild => {
            const task = current();
            const id = selected;
            if (!valid() || !task || pending || !id || (!stopChild && !message.value.trim())) return;
            if (stopChild ? terminate.hidden : relay.hidden) return;
            if (stopChild && confirmId !== id) {
                confirmId = id;
                notice.textContent = (agent === 'antigravity' ? t('killWarning') : t('confirmStopTask')) + ' · ' + id;
                terminate.textContent = t('confirmStopTask');
                return;
            }
            const text = message.value;
            const direct = stopChild && task.can_stop;
            const target = id.replace(/:generation:\d+$/, '');
            let command;
            if (agent === 'antigravity') {
                command = stopChild ? 'manage_subagents ' + JSON.stringify({Action:'kill',ConversationIds:[id]})
                    : 'send_message ' + JSON.stringify({Recipient:id,Message:text});
            } else if (agent === 'codex') {
                command = stopChild ? 'interrupt_agent ' + JSON.stringify({target})
                    : (task.state === 'completed' ? 'followup_task ' : 'send_message ') + JSON.stringify({target,message:text});
            } else if (agent === 'qoder' && task.teammate) {
                command = 'SendMessage ' + JSON.stringify({to:task.teammate,
                    message:stopChild ? {type:'shutdown_request'} : text});
            } else if (agent === 'claude' && !stopChild) {
                command = 'SendMessage ' + JSON.stringify({to:id,message:text});
            }
            if (!direct && !command) return;
            pending = id;
            confirmId = null;
            render();
            try {
                const ok = direct
                    ? await this.sendCommand({op:'stop_background_task',session_id:sid,task_id:id})
                    : await this._submitPrompt(t('relayPrompt') + ' ' + command);
                if (ok !== false && !stopChild) {
                    if (drafts.get(id) === text) drafts.delete(id);
                    if (selected === id && message.value === text) message.value = '';
                }
                if (selected === id) notice.textContent = ok === false ? t('childFailed') : direct ? '' : t('relayQueued');
            } finally {
                pending = null;
                if (valid()) render();
            }
        };
        relay.onclick = () => operate(false);
        terminate.onclick = () => operate(true);
        enter.onclick = () => {
            if (!valid() || !current() || !this._canStartNewSession()) return;
            this._childReturn = {id:selected,session_id:sid,cwd:this.cwd};
            dismiss();
            this._triggerLoadExternalSession(selected,this.cwd,false);
        };
        const renderChildFoldGroup = (groupKey, mode, toolItems, defaultExpanded = false) => {
            const expanded = defaultExpanded
                ? !childCollapsedGroups.has(groupKey)
                : childExpandedGroups.has(groupKey);
            const wrap = this._node('div', `acp-fold-group mode-${mode}${expanded ? ' expanded' : ''}`);
            const hasRunning = toolItems.some(it => it.status === 'in_progress' || it.status === 'pending');
            const hasFailed = toolItems.some(it => it.status === 'failed');
            const lastTool = toolItems[toolItems.length - 1];
            const headerBtn = this._node('button', 'acp-fold-toggle');
            headerBtn.type = 'button';
            headerBtn.setAttribute('aria-expanded', expanded ? 'true' : 'false');
            const caret = this._node('span', 'acp-fold-caret', expanded ? '▾' : '▸');
            const lead = this._node('span', 'acp-fold-lead', mode === 'turn_summary'
                ? this._tr('acp_fold_process_label', 'Process')
                : (hasRunning
                    ? this._tr('acp_fold_running_tools', 'Running tools')
                    : this._tr('acp_fold_tool_chain', 'Tool steps')));
            const detail = this._node('span', 'acp-fold-detail',
                this._tr('acp_fold_tools', '{n} tool(s)', { n: toolItems.length })
                + (mode === 'tool_chain' && lastTool?.title ? ` · ${lastTool.title}` : ''));
            const statusDot = this._node('span', 'acp-fold-status ' + (hasFailed ? 'failed' : hasRunning ? 'running' : 'done'),
                hasFailed ? '✕' : hasRunning ? '⋯' : '✓');
            headerBtn.append(caret, lead, detail, statusDot);
            headerBtn.onclick = () => {
                if (defaultExpanded) {
                    if (expanded) childCollapsedGroups.add(groupKey);
                    else childCollapsedGroups.delete(groupKey);
                } else {
                    if (expanded) childExpandedGroups.delete(groupKey);
                    else childExpandedGroups.add(groupKey);
                }
                render();
            };
            wrap.appendChild(headerBtn);
            if (expanded) {
                const foldBody = this._node('div', 'acp-fold-body');
                for (const toolItem of toolItems) {
                    foldBody.appendChild(this._renderSubagentToolCard(toolItem, () => {
                        if (childExpandedTools.has(toolItem.key)) childExpandedTools.delete(toolItem.key);
                        else childExpandedTools.add(toolItem.key);
                        render();
                    }));
                }
                wrap.appendChild(foldBody);
            }
            return wrap;
        };
        const renderChild = tasks => {
            const task = current();
            const bottom = body.scrollHeight - body.scrollTop - body.clientHeight < 40;
            const scroll = body.scrollTop;
            picker.replaceChildren();
            for (const row of tasks) {
                const opt = this._node('option', '', childTitle(row));
                opt.value = row.id;
                picker.appendChild(opt);
            }
            picker.value = selected;
            body.replaceChildren();
            if (!task) {
                childStatusBadge.hidden = childIdBtn.hidden = true;
                composer.hidden = true;
                body.appendChild(this._node('p', 'ar-empty-state', t('childMissing')));
                return;
            }
            const state = this._taskState(task.state);
            childStatusBadge.hidden = false;
            childStatusBadge.className = 'ar-state ar-' + state;
            childStatusBadge.textContent = t(state);
            childIdBtn.hidden = false;
            childIdBtn.textContent = task.id.slice(0, 10);
            childIdBtn.title = t('copyId') + ': ' + task.id;
            childIdBtn.onclick = () => this._copyWithFeedback(task.id, childIdBtn);

            if (confirmId && !['progress','idle'].includes(state)) {
                confirmId = null;
                notice.textContent = '';
            }
            const active = state === 'progress';
            const writable = valid() && !['taskCancelled','failed'].includes(state);
            const mediated = writable && (agent === 'antigravity' && ['idle','progress'].includes(state) || (agent === 'codex' && ['ended','progress'].includes(state))
                || (agent === 'claude' && active) || (agent === 'qoder' && Boolean(task.teammate)));
            message.hidden = relay.hidden = !mediated;
            enter.hidden = agent !== 'opencode' || !this.sessionCapabilities.load || !this._canStartNewSession();
            terminate.hidden = !writable || !(task.can_stop && active || agent === 'antigravity' && ['idle','progress'].includes(state)
                || agent === 'codex' && active || agent === 'qoder' && task.teammate);
            relay.disabled = terminate.disabled = Boolean(pending);
            terminate.textContent = confirmId ? t('confirmStopTask') : task.can_stop ? t('childStop')
                : agent === 'qoder' ? t('shutdownRequest') : t('relayStop');
            composer.hidden = relay.hidden && enter.hidden && terminate.hidden;
            hint.textContent = mediated ? t('relayHint') : t('childRead');

            const stream = this._node('div', 'ar-child-stream acp-stream');
            const rawMsgs = Array.isArray(task.messages) ? task.messages : [];
            const normalized = rawMsgs.map((msg, idx) => {
                if (msg.role === 'tool') {
                    const toolKey = `${task.id}:tool:${idx}:${msg.tool_call_id || msg.text || ''}`;
                    return {
                        kind: 'tool',
                        key: toolKey,
                        toolCallId: msg.tool_call_id || toolKey,
                        toolKind: msg.kind || this._inferSubagentToolKind(msg.text || msg.title || ''),
                        title: this._cleanPermTitle(msg.title || msg.text || 'Tool', true),
                        status: msg.status || 'completed',
                        rawInput: msg.raw_input ?? null,
                        rawOutput: msg.raw_output ?? null,
                        expanded: childExpandedTools.has(toolKey),
                        ts: msg.ts || 0,
                    };
                }
                return {
                    kind: msg.role === 'user' ? 'user' : 'assistant',
                    key: `${task.id}:msg:${idx}`,
                    text: msg.text || '',
                    ts: msg.ts || 0,
                };
            });
            if (task.summary) {
                const lastAsst = normalized.findLast(m => m.kind === 'assistant');
                if (!lastAsst || lastAsst.text.trim() !== String(task.summary).trim()) {
                    normalized.push({ kind: 'assistant', key: `${task.id}:summary`, text: String(task.summary), ts: 0 });
                }
            }
            if (task.messages === null || !normalized.length) {
                stream.appendChild(this._node('p', 'ar-empty-state', task.messages === null ? t('childMissing') : task.description || t('childMissing')));
            } else {
                const hasAssistantText = normalized.some(m => m.kind === 'assistant' && String(m.text || '').trim());
                let idx = 0;
                while (idx < normalized.length) {
                    const cur = normalized[idx];
                    if (cur.kind === 'tool') {
                        const start = idx;
                        while (idx < normalized.length && normalized[idx].kind === 'tool') idx++;
                        const group = normalized.slice(start, idx);
                        const followedByAssistant = normalized[idx]?.kind === 'assistant';
                        const isLastGroup = idx >= normalized.length;
                        if (followedByAssistant) {
                            stream.appendChild(renderChildFoldGroup(`${task.id}:fold:${start}`, 'turn_summary', group, false));
                        } else if (group.length >= 2) {
                            stream.appendChild(renderChildFoldGroup(
                                `${task.id}:chain:${start}`,
                                'tool_chain',
                                group,
                                isLastGroup && !hasAssistantText,
                            ));
                        } else {
                            const single = group[0];
                            stream.appendChild(this._renderSubagentToolCard(single, () => {
                                if (childExpandedTools.has(single.key)) childExpandedTools.delete(single.key);
                                else childExpandedTools.add(single.key);
                                render();
                            }));
                        }
                        continue;
                    }
                    if (cur.kind === 'user') {
                        const bubble = this._renderUserBubble({ text: cur.text, attachments: [] }, false);
                        bubble.classList.add('ar-child-msg', 'ar-child-user');
                        if (cur.ts) bubble.appendChild(this._node('div', 'ar-child-msg-time', new Date(cur.ts).toLocaleTimeString()));
                        stream.appendChild(bubble);
                    } else {
                        const card = this._node('div', 'acp-assistant-card ar-child-msg');
                        const msgBody = cur.text.trim() ? this._messageBody(cur, cur.text) : null;
                        if (msgBody) card.appendChild(msgBody.body);
                        else card.textContent = cur.text;
                        if (cur.ts) card.appendChild(this._node('div', 'ar-child-msg-time', new Date(cur.ts).toLocaleTimeString()));
                        stream.appendChild(card);
                    }
                    idx++;
                }
            }
            body.appendChild(stream);
            body.scrollTop = bottom ? body.scrollHeight : scroll;
        };
        const render = () => {
            const tasks = childTasks();
            const isChildView = Boolean(selected);
            childBar.hidden = !isChildView;
            tabsBar.hidden = isChildView;
            filterBar.hidden = isChildView;
            if (isChildView) {
                footer.hidden = true;
                count.textContent = tasks.length;
                renderChild(tasks);
                return;
            }
            composer.hidden = true;
            hint.textContent = unavailable ? t('childMissing') : agent === 'antigravity' ? t('agyHint') : t('taskHint');
            const expanded = new Set(Array.from(body.querySelectorAll('details[open]'), el => el.dataset.key));
            const scroll = body.scrollTop;

            const rawRecords = this._taskRecords();
            const subagentRows = tasks.map(task => ({
                task,
                type: 'child',
                state: this._taskState(task.state),
                id: task.id,
                inspectable: true,
                item: { toolCallId: 'child:' + task.id, ts: task.ts || 0 },
            }));
            const bgRows = [];
            for (const rec of rawRecords) {
                if (rec.type === 'child') {
                    const matched = rec.task?.kind === 'child'
                        || tasks.some(row => (row.tool_call_id && row.tool_call_id === rec.item.toolCallId) || (rec.id && row.id === rec.id));
                    if (matched) continue;
                    if (children.length && /^(Run )?invoke_subagent$/.test(rec.item.title) && rec.state === 'submitted') continue;
                    subagentRows.push({ ...rec, inspectable: false });
                } else {
                    bgRows.push(rec);
                }
            }

            const isActiveState = state => ['progress', 'taskPending'].includes(state);
            const activeSubagents = subagentRows.filter(r => isActiveState(r.state)).length;
            const activeBg = bgRows.filter(r => isActiveState(r.state)).length;

            if (!userPickedTab) {
                if (focusActive && activeBg > 0) activeTab = 'background';
                else if (subagentRows.length > 0 && (activeSubagents > 0 || activeBg === 0)) activeTab = 'subagents';
                else if (bgRows.length > 0) activeTab = 'background';
                else activeTab = (this.omtcCapabilities.subagents && ['codex','antigravity','opencode','claude','qoder'].includes(agent))
                    ? 'subagents'
                    : 'background';
            }

            subagentTab.badge.textContent = subagentRows.length;
            subagentTab.dot.hidden = activeSubagents === 0;
            subagentTab.btn.classList.toggle('is-active', activeTab === 'subagents');
            subagentTab.btn.setAttribute('aria-selected', String(activeTab === 'subagents'));

            bgTab.badge.textContent = bgRows.length;
            bgTab.dot.hidden = activeBg === 0;
            bgTab.btn.classList.toggle('is-active', activeTab === 'background');
            bgTab.btn.setAttribute('aria-selected', String(activeTab === 'background'));

            count.textContent = subagentRows.length + bgRows.length;

            const currentTabRows = activeTab === 'subagents' ? subagentRows : bgRows;
            const currentTabActive = activeTab === 'subagents' ? activeSubagents : activeBg;

            // Orthogonal kind pills only in Background tasks tab (never mixed with status!).
            kindPills.replaceChildren();
            if (activeTab === 'background') {
                const kindCounts = {
                    all: bgRows.length,
                    background: bgRows.filter(r => r.type === 'background').length,
                    command: bgRows.filter(r => r.type === 'command').length,
                    tool: bgRows.filter(r => r.type === 'tool').length,
                };
                if (bgKind !== 'all' && kindCounts[bgKind] === 0) bgKind = 'all';
                const kindDefs = [
                    ['all', t('allKinds'), kindCounts.all],
                    ['background', t('background'), kindCounts.background],
                    ['command', t('command'), kindCounts.command],
                    ['tool', t('tool'), kindCounts.tool],
                ];
                for (const [k, label, n] of kindDefs) {
                    if (k !== 'all' && n === 0) continue;
                    const pill = this._node('button', 'ar-filter-pill' + (bgKind === k ? ' is-active' : ''));
                    pill.type = 'button';
                    pill.dataset.kind = k;
                    pill.append(this._node('span', '', label), this._node('span', 'ar-pill-count', String(n)));
                    pill.onclick = () => { bgKind = k; render(); };
                    kindPills.appendChild(pill);
                }
            }
            kindPills.hidden = activeTab !== 'background' || kindPills.childElementCount <= 1;

            activeToggle.classList.toggle('is-active', activeOnly);
            activeToggle.setAttribute('aria-pressed', String(activeOnly));
            activeToggle.textContent = currentTabActive > 0
                ? `${t('activeOnly')} · ${currentTabActive}`
                : t('activeOnly');
            if (askTasksBtn) askTasksBtn.hidden = activeTab !== 'background';

            body.replaceChildren();
            const filtered = currentTabRows.filter(row => {
                if (activeOnly && !isActiveState(row.state)) return false;
                if (activeTab === 'background' && bgKind !== 'all' && row.type !== bgKind) return false;
                return true;
            });

            for (const {item, id, type, state, task, managed, inspectable} of filtered) {
                const active = isActiveState(state);
                if (activeTab === 'subagents' && inspectable && task) {
                    const open = this._node('button', 'ar-child-open');
                    open.type = 'button';
                    const cardHead = this._node('div', 'ar-child-card-head');
                    cardHead.append(
                        this._node('span', 'ar-state ar-' + state, t(state)),
                        this._node('span', 'ar-child-card-title', cleanChildName(task)),
                        this._node('span', 'ar-child-chevron', '›'),
                    );
                    const cardSub = this._node('div', 'ar-child-card-sub');
                    cardSub.appendChild(this._node('span', 'ar-child-id-chip', task.id.slice(0, 10)));
                    if (task.ts) cardSub.appendChild(this._node('time', '', new Date(task.ts).toLocaleTimeString()));
                    open.append(cardHead, cardSub);
                    if (task.summary) {
                        open.appendChild(this._node('div', 'ar-child-card-summary', String(task.summary)));
                    }
                    open.onclick = () => switchChild(id);
                    body.appendChild(open);
                    continue;
                }

                const row = this._node('details', 'ar-task');
                row.dataset.key = item.toolCallId;
                const summary = this._node('summary', '');
                const meta = this._node('span', 'ar-task-meta');
                meta.append(
                    this._node('span', 'ar-task-kind-tag', t(type)),
                    this._node('span', 'ar-state ar-' + state, t(state)),
                );
                if (item.ts) {
                    const timeEl = this._node('time', '', new Date(item.ts).toLocaleTimeString());
                    if (item.endedAt >= item.ts) {
                        timeEl.textContent += ' · ' + formatAcpDuration(item.endedAt - item.ts);
                    }
                    meta.appendChild(timeEl);
                }
                const title = this._toolLabel(item);
                summary.append(meta, this._node('span', 'ar-task-title', title));
                row.appendChild(summary);

                const detailBody = this._node('div', 'ar-task-detail-body');
                if (id) detailBody.appendChild(this._node('div', 'ar-muted', t('taskId') + ' · ' + id));
                const btnRow = this._node('div', 'ar-task-btn-row');
                const command = item.rawInput?.CommandLine || item.rawInput?.command;
                if (typeof command === 'string' || id) {
                    const copy = this._node('button', 'modal-btn', t(command ? 'copyCommand' : 'copyTaskId'));
                    copy.type = 'button';
                    copy.onclick = () => this._copyWithFeedback(command || id, copy);
                    btnRow.appendChild(copy);
                }
                if (managed) {
                    btnRow.appendChild(draftAction('askStatus', t('taskStatusPrompt', {id})));
                    if (item.rawInput.Action !== 'kill') {
                        btnRow.appendChild(draftAction('askStop', t('taskStopPrompt', {id})));
                    }
                }
                if (task?.can_stop && active && !this.isFrozen()) {
                    const sid = this.acpSessionId;
                    const cancel = this._node('button', 'modal-btn danger', t('stopTask'));
                    cancel.type = 'button';
                    cancel.onclick = async () => {
                        if (sid !== this.acpSessionId || !this.backgroundTasks.includes(task) || this.isFrozen()) return;
                        if (!cancel.dataset.confirm) {
                            cancel.dataset.confirm = '1';
                            cancel.textContent = t('confirmStopTask');
                            return;
                        }
                        cancel.disabled = true;
                        const sent = await this.sendCommand({ op:'stop_background_task', session_id:sid, task_id:id });
                        if (sent === false) this.showToast?.(t('stopFailed'));
                        cancel.disabled = false;
                        delete cancel.dataset.confirm;
                        cancel.textContent = t('stopTask');
                    };
                    btnRow.appendChild(cancel);
                }
                if (btnRow.childElementCount) detailBody.appendChild(btnRow);
                row.appendChild(detailBody);

                row.ontoggle = async () => {
                    if (!row.open || detailBody.querySelector('pre')) return;
                    detailBody.querySelector('.ar-detail-error')?.remove();
                    if (item.parts) {
                        const parts = item.parts;
                        try {
                            await this._history.details(parts);
                            if (item.parts === parts && this.transcript.restoreDetails(item)) {
                                if (row.isConnected) render();
                                return;
                            }
                        } catch {
                            detailBody.appendChild(this._node('p','ar-muted ar-detail-error',t('detailFailed')));
                            return;
                        }
                    }
                    const input = item.rawInput;
                    const command = input?.CommandLine || input?.command;
                    const output = (item.content || []).map(c => c.text).filter(Boolean);
                    for (const val of [command || input, ...output, item.rawOutput]) {
                        if (val != null) detailBody.appendChild(this._node('pre', 'ar-preview', typeof val === 'string' ? val : JSON.stringify(val, null, 2)));
                    }
                };
                row.open = expanded.has(item.toolCallId) || (focusActive && active && !body.childElementCount);
                body.appendChild(row);
            }
            focusActive = false;
            if (!body.childElementCount) {
                body.appendChild(this._node('p', 'ar-empty-state',
                    activeTab === 'subagents' ? t('subagentEmpty') : t('bgEmpty')));
            }
            body.scrollTop = scroll;
            footer.hidden = this.stopBtn.hidden || this.stopBtn.disabled;
            const currentUser = this.items.findLast(item => item.kind === 'user');
            if (footer.hidden || confirmingTurn !== currentUser) reset();
        };
        const dismiss = () => {
            unregister?.();
            overlay.remove();
            clearTimeout(timer);
            this._taskPanel = null;
        };
        const unregister = this.registerTaskPopup?.(overlay, dismiss);
        close.onclick = dismiss;
        overlay.onkeydown = e => { if (e.key === 'Escape') dismiss(); };
        stop.onclick = () => {
            if (this.stopBtn.hidden || this.stopBtn.disabled) return;
            const currentUser = this.items.findLast(item => item.kind === 'user');
            if (warning.hidden || confirmingTurn !== currentUser) {
                confirmingTurn = currentUser;
                warning.hidden = back.hidden = false;
                back.focus();
                return;
            }
            this.stopBtn.click();
            dismiss();
        };
        refresh.onclick = () => { if (!selected) this.scheduleHistorySync(0); query(); render(); };
        this._taskPanel = { render, dismiss, receive };
        query();
        render();
        close.focus();
    }

    _finishNewSessionRequest(pending) {
        if (!pending || pending !== this._newSessionRequest) return;
        clearTimeout(pending);
        this._newSessionRequest = null;
        this._scheduleRender();
    }

    _newSessionBlocker() {
        if (this._canStartNewSession()) return null;
        if (this._newSessionRequest) {
            return {
                kind: 'pending',
                reason: this._tr('acp_state_new_session', 'Starting new conversation…'),
            };
        }
        const activeBg = this.backgroundTasks.filter(task => ['started', 'running'].includes(task.state)).length;
        if (activeBg > 0) {
            return {
                kind: 'background_tasks',
                reason: this._tr(
                    'acp_new_session_blocked_bg',
                    '{count} background task(s) still running — open the background tasks badge to stop them first.',
                    { count: activeBg },
                ),
                actionLabel: this._tr('acp_new_session_action_bg', 'View / stop background tasks'),
                onAction: () => {
                    this._closePopup();
                    this._openTasks(true);
                },
            };
        }
        if (this.queuedPrompts.length > 0) {
            return {
                kind: 'queue',
                reason: this._tr('acp_new_session_blocked_queue', 'Wait for queued prompts to finish or clear them first.'),
                actionLabel: this._tr('acp_new_session_action_queue', 'View queued messages'),
                onAction: () => {
                    this._closePopup();
                    this.queueBar?.scrollIntoView?.({ block: 'nearest', behavior: 'smooth' });
                },
            };
        }
        if (!['idle', 'sleeping'].includes(this.agentState)) {
            return {
                kind: 'busy',
                reason: this._tr('acp_new_session_blocked_busy', 'Wait for the current turn to finish or stop it first.'),
                actionLabel: this._isRunningTurn() ? this._tr('acp_new_session_action_stop', 'Stop current turn') : '',
                onAction: this._isRunningTurn() ? () => {
                    this._closePopup();
                    this.sendCommand({ op: 'cancel' });
                } : null,
            };
        }
        if (this.inSnapshot || this._historyRecovering || this._syncingFromCachePreview) {
            return {
                kind: 'syncing',
                reason: this._tr('acp_new_session_blocked_syncing', 'Waiting for the session to finish syncing.'),
            };
        }
        return {
            kind: 'unavailable',
            reason: this._tr('acp_new_session_blocked_generic', 'Cannot start a new conversation right now.'),
        };
    }

    _toggleNewSessionBlockedPopover() {
        const pop = this.newSessionPopover;
        if (!pop) return;
        const wasOpen = !pop.hidden;
        this._closePopup();
        if (wasOpen) return;
        const blocker = this._newSessionBlocker();
        if (!blocker) return;
        pop.textContent = '';
        const title = this._node('div', 'acp-new-session-pop-title', this._tr('acp_new_session_blocked_title', 'Cannot start new conversation'));
        const body = this._node('div', 'acp-new-session-pop-body', blocker.reason);
        pop.append(title, body);
        if (blocker.actionLabel && typeof blocker.onAction === 'function') {
            const actions = this._node('div', 'acp-new-session-pop-actions');
            const cta = this._node('button', 'acp-popover-btn acp-new-session-pop-cta', blocker.actionLabel);
            cta.type = 'button';
            cta.addEventListener('click', () => blocker.onAction());
            actions.appendChild(cta);
            pop.appendChild(actions);
        }
        this._popup = { panel: pop, triggers: [this.newSessionBtn], trigger: this.newSessionBtn };
        pop.hidden = false;
        this.newSessionBtn.setAttribute('aria-expanded', 'true');
        for (const type of ['click', 'focusin', 'keydown']) {
            this.doc.addEventListener(type, this._handlePopupEvent, true);
        }
    }

    _canStartNewSession() {
        return !this._newSessionRequest && this.omtcCapabilities.newSession && !this.isFrozen() && !this.inSnapshot
            && !this.backgroundTasks.some(task => ['started','running'].includes(task.state))
            && !this._historyRecovering && !this._syncingFromCachePreview
            && ['idle', 'sleeping'].includes(this.agentState) && !this.queuedPrompts.length;
    }

    _isTurnBusy() {
        return this.agentState === 'thinking'
            || this.agentState === 'running_tool'
            || this.agentState === 'awaiting_permission'
            || this.agentState === 'resuming';
    }

    _submitCwdChange() {
        if (this._isTurnBusy() || this.isFrozen()) return;
        const nextCwd = String(this.cwdInput?.value || '').trim();
        if (!nextCwd) return;
        this.cwdBrowserOpen = false;
        this._closePopup();
        void this.sendCommand({ op: 'set_cwd', cwd: nextCwd });
    }

    async _loadCwdBrowser(path = '') {
        if (!this.onBrowseDir) return;
        const gen = ++this.cwdBrowserGen;
        this.cwdBrowserLoading = true;
        this.cwdBrowserError = '';
        this._renderCwdPopover();
        try {
            const listing = await this.onBrowseDir(path);
            if (this.cwdBrowserGen !== gen) return;
            this.cwdBrowserLoading = false;
            this.cwdBrowserPath = String(listing?.path || listing?.cwd || path || '');
            this.cwdBrowserParent = typeof listing?.parent === 'string' && listing.parent ? listing.parent : null;
            this.cwdBrowserEntries = Array.isArray(listing?.entries)
                ? listing.entries.filter(e => e && e.is_dir !== false)
                : [];
            if (this.cwdBrowserPath && this.cwdInput) {
                this.cwdInput.value = this.cwdBrowserPath;
            }
        } catch (err) {
            if (this.cwdBrowserGen !== gen) return;
            this.cwdBrowserLoading = false;
            this.cwdBrowserError = err?.message || this._tr('cwd_browser_unsupported', 'Failed to list directory.');
        }
        this._renderCwdPopover();
    }

    _renderCwdPopover() {
        if (!this.cwdPopover || this.cwdPopover.hidden) return;
        const d = this.doc;
        const busy = this._isTurnBusy() || this.isFrozen();
        this.cwdPopTitle.textContent = this._tr('acp_cwd_switch_title', 'Switch working directory');
        this.cwdInput.placeholder = this._tr('acp_cwd_switch_placeholder', '/path/to/workspace');
        this.cwdInput.disabled = busy;
        this.cwdBrowseBtn.hidden = !this.onBrowseDir;
        this.cwdBrowseBtn.textContent = this._tr('cwd_browser_btn', 'Browse');
        this.cwdBrowseBtn.disabled = busy;
        this.cwdBrowseBtn.setAttribute('aria-expanded', String(this.cwdBrowserOpen));
        this.cwdApplyBtn.textContent = this._tr('acp_cwd_switch_apply', 'Switch');
        this.cwdApplyBtn.disabled = busy;
        this.cwdBusyNote.hidden = !busy;
        if (busy) {
            this.cwdBusyNote.textContent = this._tr('acp_cwd_busy_hint', 'Finish or stop the current turn before switching directory.');
        }
        this.cwdBrowserBox.hidden = !this.cwdBrowserOpen || !this.onBrowseDir;
        if (!this.cwdBrowserBox.hidden) {
            this.cwdBrowserUpBtn.disabled = !this.cwdBrowserParent || this.cwdBrowserLoading;
            this.cwdBrowserPathEl.textContent = this.cwdBrowserPath || this.cwd || '';
            this.cwdBrowserPathEl.title = this.cwdBrowserPath || this.cwd || '';
            if (this.cwdBrowserLoading) {
                this.cwdBrowserStatus.textContent = this._tr('loading', 'Loading…');
                this.cwdBrowserStatus.className = 'acp-popover-status';
                this.cwdBrowserStatus.hidden = false;
            } else if (this.cwdBrowserError) {
                this.cwdBrowserStatus.textContent = this.cwdBrowserError;
                this.cwdBrowserStatus.className = 'acp-popover-status is-error';
                this.cwdBrowserStatus.hidden = false;
            } else {
                this.cwdBrowserStatus.hidden = true;
            }
            this.cwdBrowserList.textContent = '';
            if (!this.cwdBrowserLoading && !this.cwdBrowserError) {
                if (!this.cwdBrowserEntries.length) {
                    const empty = d.createElement('div');
                    empty.className = 'acp-popover-empty';
                    empty.textContent = this._tr('cwd_browser_no_subdirs', 'No subdirectories');
                    this.cwdBrowserList.appendChild(empty);
                } else {
                    for (const entry of this.cwdBrowserEntries) {
                        const btn = this._node('button', 'acp-cwd-dir-btn');
                        btn.append(makeSvgIcon(d, '0 0 24 24', [
                            { d: 'M3 6a2 2 0 0 1 2-2h5l3 3h6a2 2 0 0 1 2 2v9a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2Z' },
                        ], 16), this._node('span', '', entry.name));
                        btn.title = String(entry.path || '');
                        btn.addEventListener('click', () => {
                            if (entry.path) void this._loadCwdBrowser(entry.path);
                        });
                        this.cwdBrowserList.appendChild(btn);
                    }
                }
            }
        }
    }

    _requestHistorySessions({ append = false } = {}) {
        if (this.isFrozen()) return;
        this.historyLoading = true;
        this.historyAppending = Boolean(append);
        this.historyError = '';
        if (!append) {
            this.historyNextCursor = null;
        }
        this._renderHistoryPopover();
        const cmd = { op: 'list_sessions' };
        if (this.historyFilterCurCwd && this.cwd) {
            cmd.cwd = this.cwd;
        }
        if (append && this.historyNextCursor) {
            cmd.cursor = this.historyNextCursor;
        }
        void this.sendCommand(cmd);
    }

    _triggerLoadExternalSession(sessionId, cwd, fork, title = '') {
        if (this._isTurnBusy() || this.isFrozen() || !sessionId) return;
        this._closePopup();
        const sid = String(sessionId);
        const cmd = {
            op: 'load_session',
            session_id: sid,
            fork: Boolean(fork),
        };
        if (cwd && String(cwd).trim()) {
            cmd.cwd = String(cwd).trim();
        }
        let cleanTitle = this._sanitizeHistoricalSessionTitle(title);
        if (!cleanTitle && Array.isArray(this.historyItems)) {
            const matched = this.historyItems.find(s => s && s.session_id === sid);
            if (matched && matched.title) {
                cleanTitle = this._sanitizeHistoricalSessionTitle(matched.title);
            }
        }
        if (cleanTitle) {
            cmd.title = cleanTitle;
        }
        void this.sendCommand(cmd);
    }

    _filteredHistoryItems() {
        const q = String(this.historyFilterText || '').trim().toLowerCase();
        return q
            ? this.historyItems.filter(s => `${s.title || ''} ${s.cwd || ''} ${s.session_id || ''}`.toLowerCase().includes(q))
            : this.historyItems;
    }

    _sanitizeHistoricalSessionTitle(raw) {
        const s = String(raw || '').trim();
        if (!s) return '';
        let droppedTrailing = false;
        const cleaned = s.replace(/\uFFFD+([.\u2026\s]*)$/u, (_, tail) => {
            droppedTrailing = true;
            return tail;
        }).replace(/\uFFFD+/gu, '').trim();
        if (droppedTrailing && cleaned && !cleaned.endsWith('...') && !cleaned.endsWith('…')) {
            return `${cleaned}…`;
        }
        return cleaned;
    }

    _formatHistoryRelTime(iso) {
        if (!iso) return '';
        const ms = Date.parse(iso);
        if (!Number.isFinite(ms)) return '';
        const diffSec = Math.max(0, Math.floor((Date.now() - ms) / 1000));
        if (diffSec < 60) return '<1m';
        if (diffSec < 3600) return `${Math.floor(diffSec / 60)}m`;
        if (diffSec < 86400) return `${Math.floor(diffSec / 3600)}h`;
        if (diffSec < 86400 * 30) return `${Math.floor(diffSec / 86400)}d`;
        return iso.slice(0, 10);
    }

    _renderHistoryPopover() {
        if (!this.historyPopover || this.historyPopover.hidden) return;
        const d = this.doc;
        const busy = this._isTurnBusy() || this.isFrozen();
        this.historyTitleEl.textContent = this._tr('acp_history_title', 'Historical sessions');
        this.historyCwdToggleBtn.textContent = this._tr('acp_history_cur_cwd_only', 'Current dir');
        this.historyCwdToggleBtn.classList.toggle('active', Boolean(this.historyFilterCurCwd));
        this.historyCwdToggleBtn.setAttribute('aria-pressed', this.historyFilterCurCwd ? 'true' : 'false');
        this.historyRefreshBtn.textContent = this._tr('refresh', 'Refresh');
        this.historyRefreshBtn.disabled = this.historyLoading;
        this.historyFilterInput.placeholder = this._tr('acp_resume_filter_placeholder', 'Filter by title, path, or paste Agent session ID…');
        this.historyBusyNote.hidden = !busy;
        if (busy) {
            this.historyBusyNote.textContent = this._tr('acp_history_busy_hint', 'Finish or stop the current turn before switching sessions.');
        }

        if (this.historyLoading) {
            this.historyStatusEl.textContent = this._tr('acp_resume_loading', 'Loading historical sessions…');
            this.historyStatusEl.className = 'acp-popover-status';
            this.historyStatusEl.hidden = false;
        } else if (this.historyError) {
            this.historyStatusEl.textContent = this.historyError;
            this.historyStatusEl.className = 'acp-popover-status is-error';
            this.historyStatusEl.hidden = false;
        } else {
            this.historyStatusEl.hidden = true;
        }

        const filtered = this._filteredHistoryItems();
        if (this.historyActiveIdx >= filtered.length) this.historyActiveIdx = 0;

        this.historyListEl.textContent = '';
        if (!this.historyLoading && !this.historyError && !filtered.length) {
            const empty = d.createElement('div');
            empty.className = 'acp-popover-empty';
            empty.textContent = this._tr('acp_resume_empty', 'No historical sessions found for this agent.');
            this.historyListEl.appendChild(empty);
        } else {
            const canFork = this.sessionCapabilities?.fork !== false;
            filtered.forEach((item, idx) => {
                const isCurrent = Boolean(this.acpSessionId && item.session_id === this.acpSessionId);
                const row = this._node(
                    'div',
                    'acp-history-item' + (isCurrent ? ' is-current' : '') + (idx === this.historyActiveIdx ? ' is-focused' : ''),
                );
                row.setAttribute('role', 'option');
                row.setAttribute('aria-selected', isCurrent ? 'true' : 'false');

                const main = this._node('div', 'acp-history-item-main');
                const top = this._node('div', 'acp-history-item-top');
                const cleanTitle = this._sanitizeHistoricalSessionTitle(item.title);
                const title = this._node('span', 'acp-history-item-title', cleanTitle || this._tr('acp_history_untitled', 'Untitled session'));
                title.title = `${cleanTitle || item.session_id}\n${item.session_id}`;
                top.appendChild(title);
                if (isCurrent) {
                    top.appendChild(this._node('span', 'acp-history-cur-badge', this._tr('acp_resume_current_badge', 'Current')));
                }
                const rel = this._formatHistoryRelTime(item.updated_at);
                if (rel) top.appendChild(this._node('span', 'acp-history-item-time', rel));
                const sub = this._node('div', 'acp-history-item-sub', item.cwd || item.session_id);
                sub.title = item.cwd || item.session_id;
                const sidRow = this._node('div', 'acp-history-item-sid-row');
                const sidText = this._node('span', 'acp-history-item-sid', item.session_id);
                sidText.title = item.session_id;
                const sidCopy = this._makeCopyButton(item.session_id, {
                    label: this._tr('acp_copy_session_id', 'Copy Agent session ID'),
                    className: 'acp-copy-btn acp-sid-copy-btn',
                    size: 12,
                });
                sidRow.append(sidText, sidCopy);
                main.append(top, sub, sidRow);

                const acts = this._node('div', 'acp-history-item-acts');
                const resumeBtn = this._node('button', 'acp-popover-btn is-primary', this._tr('acp_resume_mode_resume', 'Resume'));
                resumeBtn.disabled = busy || (isCurrent && this.agentState !== 'exited');
                resumeBtn.addEventListener('click', () => {
                    this._triggerLoadExternalSession(item.session_id, item.cwd || '', false, cleanTitle);
                });
                acts.appendChild(resumeBtn);
                if (canFork) {
                    const forkBtn = this._node('button', 'acp-popover-btn', this._tr('acp_resume_mode_fork', 'Fork'));
                    forkBtn.disabled = busy;
                    forkBtn.addEventListener('click', () => {
                        this._triggerLoadExternalSession(item.session_id, item.cwd || '', true, cleanTitle);
                    });
                    acts.appendChild(forkBtn);
                }
                row.append(main, acts);
                this.historyListEl.appendChild(row);
            });
        }

        this.historyMoreBtn.textContent = this._tr('acp_resume_load_more', 'Load more');
        this.historyMoreBtn.hidden = !this.historyNextCursor || this.historyLoading;
        const rawFilter = String(this.historyFilterText || '').trim();
        this.historyManualBtn.textContent = this._tr('acp_resume_use_manual_id', 'Use entered ID');
        this.historyManualBtn.disabled = busy;
        this.historyManualBtn.hidden = !rawFilter || filtered.some(s => s.session_id === rawFilter);
    }

    _goalStatusLabel(status) {
        if (status === 'paused') return this._tr('acp_goal_status_paused', 'Paused');
        if (status === 'complete') return this._tr('acp_goal_status_complete', 'Done');
        if (status === 'cancelled') return this._tr('acp_goal_status_cancelled', 'Cancelled');
        if (status === 'blocked') return this._tr('acp_goal_status_blocked', 'Blocked');
        if (status === 'limited') return this._tr('acp_goal_status_limited', 'Limited');
        return '';
    }

    _measureGoalOverflow(bodyEl, text) {
        if (bodyEl && bodyEl.clientHeight > 0) {
            return bodyEl.scrollHeight > bodyEl.clientHeight + 2;
        }
        const raw = String(text || '');
        return raw.split('\n').length > 3 || raw.length > 180;
    }

    _submitGoalEdit(nextText) {
        const trimmed = String(nextText ?? this._goalDraft ?? '').trim();
        if (!trimmed || this.isFrozen()) return;
        this.goalEditing = false;
        this.goalMinimized = false;
        this.goalExpanded = false;
        this.goalConfirmingClear = false;
        this._clearedGoalUndo = null;
        this.activeGoal = {
            ...(this.activeGoal || {}),
            objective: trimmed,
            status: 'active',
            updated_at_ms: Date.now(),
        };
        this._goalRev++;
        this._withHistoryAnchor(() => this._renderGoalBar(), true);
        void this.sendCommand({ op: 'set_goal', goal: trimmed });
    }

    _clearActiveGoal() {
        if (!this.activeGoal || this.isFrozen()) return;
        const prev = { ...this.activeGoal };
        this.activeGoal = null;
        this.goalMinimized = false;
        this.goalExpanded = false;
        this.goalEditing = false;
        this.goalConfirmingClear = false;
        this._clearedGoalUndo = prev;
        if (this._goalUndoTimer) clearTimeout(this._goalUndoTimer);
        this._goalUndoTimer = setTimeout(() => {
            this._goalUndoTimer = null;
            this._clearedGoalUndo = null;
            this._withHistoryAnchor(() => this._renderGoalBar(), true);
        }, 10000);
        this._withHistoryAnchor(() => this._renderGoalBar(), true);
        void this.sendCommand({ op: 'set_goal', action: 'clear', goal: '' });
    }

    _undoClearedGoal() {
        if (!this._clearedGoalUndo || this.isFrozen()) return;
        const restore = this._clearedGoalUndo.objective;
        this._clearedGoalUndo = null;
        if (this._goalUndoTimer) {
            clearTimeout(this._goalUndoTimer);
            this._goalUndoTimer = null;
        }
        this._submitGoalEdit(restore);
    }

    _renderGoalBar() {
        if (!this.goalBar) return;
        // Streaming output must not reset the reader's scroll or keyboard focus.
        const state = [this.activeGoal?.objective, this.activeGoal?.status, this.goalMinimized,
            this.goalExpanded, this.goalEditing, this.goalConfirmingClear, this._clearedGoalUndo,
            this._tr('acp_goal_label', 'Goal')];
        if (this._goalRenderState && state.every((v, i) => v === this._goalRenderState[i])) return;
        this._goalRenderState = state;
        this._goalObserver?.disconnect();
        this._goalObserver = null;
        if (!this.activeGoal?.objective) {
            if (!this._clearedGoalUndo) {
                this.goalBar.hidden = true;
                this.goalBar.textContent = '';
                return;
            }
            this.goalBar.hidden = false;
            this.goalBar.className = 'acp-goal-bar is-undo';
            const msg = this._node('span', 'acp-goal-undo-text', this._tr('acp_goal_cleared_undo', 'Goal cleared.'));
            const undoBtn = this._node('button', 'acp-goal-action-btn is-primary', this._tr('acp_undo', 'Undo'));
            undoBtn.addEventListener('click', () => this._undoClearedGoal());
            const dismissBtn = this._node('button', 'acp-goal-action-btn', '×');
            dismissBtn.setAttribute('aria-label', this._tr('close', 'Close'));
            dismissBtn.addEventListener('click', () => {
                this._clearedGoalUndo = null;
                if (this._goalUndoTimer) {
                    clearTimeout(this._goalUndoTimer);
                    this._goalUndoTimer = null;
                }
                this._withHistoryAnchor(() => this._renderGoalBar(), true);
            });
            const acts = this._node('div', 'acp-goal-actions');
            acts.append(undoBtn, dismissBtn);
            this.goalBar.replaceChildren(msg, acts);
            return;
        }

        const goal = this.activeGoal;
        this.goalBar.hidden = false;
        this.goalBar.className = 'acp-goal-bar'
            + (this.goalExpanded ? ' is-expanded' : '')
            + (this.goalEditing ? ' is-editing' : '')
            + (this.goalConfirmingClear ? ' is-confirming-clear' : '');

        const head = this._node('div', 'acp-goal-head');
        const labelWrap = this._node('div', 'acp-goal-label-wrap');
        labelWrap.appendChild(this._node('span', 'acp-goal-badge', this._tr('acp_goal_label', 'Goal')));
        const statusText = this._goalStatusLabel(goal.status);
        if (statusText) {
            labelWrap.appendChild(this._node('span', `acp-goal-status status-${goal.status}`, statusText));
        }

        const minimize = this._node('button', 'acp-goal-action-btn',
            this.goalMinimized ? this._tr('acp_goal_restore', 'Restore') : this._tr('acp_goal_minimize', 'Minimize'));
        minimize.dataset.goalAction = this.goalMinimized ? 'restore' : 'minimize';
        const toggleSize = () => {
            this.goalMinimized = !this.goalMinimized;
            this.goalExpanded = false;
            this._withHistoryAnchor(() => this._renderGoalBar(), true);
        };
        minimize.addEventListener('click', toggleSize);
        if (this.goalMinimized) {
            this.goalBar.classList.add('is-minimized');
            const preview = this._node('button', 'acp-goal-preview', goal.objective);
            preview.addEventListener('click', toggleSize);
            labelWrap.appendChild(preview);
            head.append(labelWrap, minimize);
            this.goalBar.replaceChildren(head);
            return;
        }

        const actions = this._node('div', 'acp-goal-actions');
        if (this.goalEditing) {
            const cancelBtn = this._node('button', 'acp-goal-action-btn', this._tr('acp_goal_cancel_edit', 'Cancel'));
            cancelBtn.addEventListener('click', () => {
                this.goalEditing = false;
                this._withHistoryAnchor(() => this._renderGoalBar(), true);
            });
            const sendBtn = this._node('button', 'acp-goal-action-btn is-primary', this._tr('acp_goal_send_replace', 'Send & replace goal'));
            sendBtn.addEventListener('click', () => this._submitGoalEdit());
            actions.append(cancelBtn, sendBtn);
        } else if (this.goalConfirmingClear) {
            const promptEl = this._node('span', 'acp-goal-confirm-text', this._tr('acp_goal_clear_confirm_prompt', 'Clear goal?'));
            const confirmBtn = this._node('button', 'acp-goal-action-btn is-danger', this._tr('acp_goal_clear_confirm', 'Confirm clear'));
            confirmBtn.dataset.goalAction = 'confirm-clear';
            confirmBtn.addEventListener('click', () => this._clearActiveGoal());
            const cancelBtn = this._node('button', 'acp-goal-action-btn', this._tr('acp_goal_cancel_edit', 'Cancel'));
            cancelBtn.dataset.goalAction = 'cancel-clear';
            cancelBtn.addEventListener('click', () => {
                this.goalConfirmingClear = false;
                this._withHistoryAnchor(() => this._renderGoalBar(), true);
            });
            actions.append(promptEl, confirmBtn, cancelBtn);
        } else {
            const editBtn = this._node('button', 'acp-goal-action-btn', this._tr('acp_goal_edit', 'Edit'));
            editBtn.dataset.goalAction = 'edit';
            editBtn.addEventListener('click', () => {
                this.goalEditing = true;
                this.goalConfirmingClear = false;
                this._goalDraft = goal.objective;
                this._withHistoryAnchor(() => this._renderGoalBar(), true);
                const ta = this.goalBar.querySelector('.acp-goal-editor');
                if (ta) {
                    ta.focus({ preventScroll: true });
                    try { ta.setSelectionRange(ta.value.length, ta.value.length); } catch (_) {}
                }
            });
            const clearBtn = this._node('button', 'acp-goal-action-btn', this._tr('acp_goal_clear', 'Clear'));
            clearBtn.dataset.goalAction = 'clear';
            clearBtn.addEventListener('click', () => {
                this.goalConfirmingClear = true;
                this._withHistoryAnchor(() => this._renderGoalBar(), true);
            });
            actions.append(editBtn, clearBtn, minimize);
        }
        head.append(labelWrap, actions);

        if (this.goalEditing) {
            const existingEditor = this.goalBar.querySelector('.acp-goal-editor');
            if (existingEditor) {
                const existingHead = this.goalBar.querySelector('.acp-goal-head');
                if (existingHead) existingHead.replaceWith(head);
                return;
            }
            const editor = this._node('textarea', 'acp-goal-editor');
            editor.rows = 3;
            editor.value = this._goalDraft;
            editor.placeholder = this._tr('acp_goal_editor_placeholder', 'Edit the session goal and send to replace…');
            editor.addEventListener('input', () => {
                this._goalDraft = editor.value;
            });
            editor.addEventListener('keydown', (ev) => {
                if (ev.key === 'Escape') {
                    ev.preventDefault();
                    ev.stopPropagation();
                    this.goalEditing = false;
                    this._withHistoryAnchor(() => this._renderGoalBar(), true);
                } else if (ev.key === 'Enter' && (ev.ctrlKey || ev.metaKey)) {
                    ev.preventDefault();
                    this._submitGoalEdit(editor.value);
                }
            });
            this.goalBar.replaceChildren(head, editor);
            return;
        }

        const body = this._node('div', 'acp-goal-text' + (this.goalExpanded ? ' is-expanded' : ' is-clamped'), goal.objective);
        const detail = this._node('div', 'acp-goal-detail');
        detail.appendChild(body);
        this.goalBar.replaceChildren(head, detail);
        if (this.goalConfirmingClear) return;

        const toggle = this._node('button', 'acp-goal-toggle', this.goalExpanded
            ? this._tr('acp_goal_collapse', 'Collapse') : this._tr('acp_goal_expand', 'Expand'));
        toggle.dataset.goalAction = this.goalExpanded ? 'collapse' : 'expand';
        toggle.setAttribute('aria-expanded', String(this.goalExpanded));
        const toggleDetail = () => {
            this.goalExpanded = !this.goalExpanded;
            this._withHistoryAnchor(() => this._renderGoalBar(), true);
        };
        toggle.addEventListener('click', toggleDetail);
        if (this.goalExpanded) {
            detail.appendChild(toggle);
            return;
        }
        const measure = () => {
            const overflow = this._measureGoalOverflow(body, goal.objective);
            if (overflow && !toggle.parentNode) detail.appendChild(toggle);
            if (!overflow) toggle.remove();
            body.classList.toggle('is-expandable', overflow);
        };
        measure();
        body.addEventListener('click', () => { if (toggle.parentNode) toggleDetail(); });
        const Observer = this.doc.defaultView?.ResizeObserver;
        if (Observer) {
            this._goalObserver = new Observer(measure);
            this._goalObserver.observe(body);
        }
    }

    _buildMenuOption({ label, iconKind = '', active = false, role = 'menuitemradio', onSelect, className = 'acp-mode-option', suffixText = '', title = '' }) {
        const option = this._node('button', className + (active ? ' active' : ''));
        option.setAttribute('role', role);
        option.setAttribute(
            (role === 'menuitemradio' || role === 'menuitemcheckbox') ? 'aria-checked' : 'aria-pressed',
            String(active),
        );
        if (title) option.title = title;
        if (iconKind) {
            const iconSpan = this._node('span', 'acp-menu-icon');
            iconSpan.appendChild(makeMenuIconSvg(this.doc, iconKind, 14));
            option.appendChild(iconSpan);
        }
        const textSpan = this._node('span', 'acp-menu-label', label);
        option.appendChild(textSpan);
        if (suffixText) {
            option.appendChild(this._node('span', 'acp-menu-meta', suffixText));
        }
        const check = this._node('span', 'acp-menu-check', active ? '✓' : '');
        check.setAttribute('aria-hidden', 'true');
        option.appendChild(check);
        option.addEventListener('click', (ev) => {
            ev.stopPropagation();
            onSelect?.();
        });
        return option;
    }

    _renderMenu() {
        const menu = this.permMenu;
        const previous = this._menuState;
        if (previous?.menu === menu && previous.modes === this.modes
            && previous.current === this.currentMode && previous.permission === this.permissionMode
            && previous.keepAlive === Boolean(this.keepAlive)) return;
        this._menuState = {
            menu,
            modes: this.modes,
            current: this.currentMode,
            permission: this.permissionMode,
            keepAlive: Boolean(this.keepAlive),
        };
        menu.replaceChildren();
        menu.appendChild(this._node('div', 'acp-menu-section-title', this._tr('acp_perm_menu_heading', 'Permission mode')));
        for (const mode of ['ask', 'auto_edit', 'yolo']) {
            const active = this.permissionMode === mode;
            const option = this._buildMenuOption({
                label: this._permissionLabel(mode),
                iconKind: mode,
                active,
                role: 'menuitemradio',
                onSelect: () => {
                    this._closePopup();
                    if (!active) this.sendCommand({ op: 'set_permission_mode', mode });
                },
            });
            option.dataset.permMode = mode;
            menu.appendChild(option);
        }
        if (this.modes.length) {
            menu.append(
                this._node('div', 'acp-menu-sep'),
                this._node('div', 'acp-menu-section-title', this._tr('acp_agent_mode_heading', 'Agent mode')),
            );
            for (const { id, name } of this.modes) {
                const active = id === this.currentMode;
                const option = this._buildMenuOption({
                    label: name || id,
                    iconKind: 'mode',
                    active,
                    role: 'menuitemradio',
                    onSelect: () => {
                        this._closePopup();
                        if (!active) {
                            this.sendCommand(this.modeConfigId
                                ? { op: 'set_config', config_id: this.modeConfigId, value: id }
                                : { op: 'set_mode', mode_id: id });
                        }
                    },
                });
                option.dataset.modeId = id;
                menu.appendChild(option);
            }
        }
        menu.append(
            this._node('div', 'acp-menu-sep'),
            this._buildMenuOption({
                label: this.keepAlive
                    ? this._tr('acp_keep_alive_menu_label', 'Pinned (no auto-sleep)')
                    : this._tr('acp_keep_alive_unpin_menu_label', 'Not pinned (auto-sleep)'),
                iconKind: this.keepAlive ? 'pin' : 'unpin',
                title: this.keepAlive
                    ? this._tr('acp_keep_alive_on_hint', 'Pinned: exempt from idle sleep & memory eviction (click to release)')
                    : this._tr('acp_keep_alive_off_hint', 'Pin session to prevent automatic sleep & memory eviction'),
                active: Boolean(this.keepAlive),
                role: 'menuitemcheckbox',
                onSelect: () => {
                    this._closePopup();
                    const next = !this.keepAlive;
                    this.keepAlive = next;
                    this._renderHeader();
                    void this.sendCommand({ op: 'set_keep_alive', keep_alive: next });
                    this._showCopyTooltip(
                        this.yoloBadge,
                        next
                            ? this._tr('acp_keep_alive_enabled_toast', 'Session pinned (exempt from auto-sleep)')
                            : this._tr('acp_keep_alive_disabled_toast', 'Session unpinned (auto-sleep re-enabled)'),
                        false,
                    );
                },
            }),
            this._node('div', 'acp-menu-sep'),
            this._buildAutoRetryMenuRow(),
        );
    }

    _formatAutoRetryLabel(limit) {
        if (limit === null || limit === undefined) return this._tr('acp_auto_retry_inherit', 'Device default');
        if (limit === 0) return this._tr('acp_auto_retry_off', 'Off');
        if (limit < 0) return this._tr('acp_auto_retry_unlimited', 'Unlimited');
        return this._tr('acp_auto_retry_times', '{n} times', { n: limit });
    }

    _buildAutoRetryMenuRow() {
        const row = this._node('div', 'acp-retry-menu-row');
        row.appendChild(this._node('span', 'acp-retry-menu-label', this._tr('acp_auto_retry_menu_title', 'Auto-retry')));
        const choices = [
            { value: null, label: this._tr('acp_auto_retry_inherit', 'Device default') },
            { value: 0, label: this._tr('acp_auto_retry_off', 'Off') },
            { value: 10, label: '10' },
            { value: 30, label: '30' },
            { value: -1, label: '∞' },
        ];
        for (const ch of choices) {
            const active = (this.autoRetryLimit ?? null) === ch.value;
            const btn = this._node('button', 'acp-retry-chip' + (active ? ' active' : ''), ch.label);
            btn.type = 'button';
            btn.dataset.retryLimit = ch.value === null ? 'inherit' : String(ch.value);
            btn.addEventListener('click', () => {
                this._closePopup();
                this.autoRetryLimit = ch.value;
                void this.sendCommand({ op: 'set_auto_retry_limit', limit: ch.value });
                const label = this._formatAutoRetryLabel(ch.value);
                this._showCopyTooltip(
                    this.yoloBadge,
                    this._tr('acp_auto_retry_saved_toast', 'Session auto-retry set to: {label}', { label }),
                    false,
                );
            });
            row.appendChild(btn);
        }
        return row;
    }

    _renderExitedBar() {
        if (!this.exitedBar) return;
        if (this.agentState !== 'exited' || this.isFrozen()) {
            this.exitedBar.hidden = true;
            this.exitedBar.textContent = '';
            return;
        }
        this.exitedBar.hidden = false;
        this.exitedBar.textContent = '';
        const text = typeof this.exitCode === 'number'
            ? this._tr(
                'acp_exited_recovery_banner_code',
                'Agent exited (code {code}). Resume or fork a historical session to continue here.',
                { code: this.exitCode },
            )
            : this._tr(
                'acp_exited_recovery_banner',
                'Agent exited unexpectedly. Resume or fork a historical session to continue here.',
            );
        const textEl = this._node('span', 'acp-exited-bar-text', text);
        const actions = this._node('div', 'acp-exited-bar-actions');
        const canFork = this.sessionCapabilities?.fork !== false;
        if (this.acpSessionId) {
            const resumeBtn = this._node(
                'button',
                'acp-exited-resume-btn',
                this._tr('acp_exited_resume_current', 'Resume session'),
            );
            resumeBtn.type = 'button';
            resumeBtn.addEventListener('click', () => {
                this._triggerLoadExternalSession(this.acpSessionId, this.cwd || '', false);
            });
            actions.appendChild(resumeBtn);
            if (canFork) {
                const forkBtn = this._node(
                    'button',
                    'acp-exited-fork-btn',
                    this._tr('acp_exited_fork_current', 'Fork session'),
                );
                forkBtn.type = 'button';
                forkBtn.addEventListener('click', () => {
                    this._triggerLoadExternalSession(this.acpSessionId, this.cwd || '', true);
                });
                actions.appendChild(forkBtn);
            }
        }
        const historyBtn = this._node(
            'button',
            'acp-exited-history-btn',
            this._tr('acp_exited_pick_history', 'From history…'),
        );
        historyBtn.type = 'button';
        historyBtn.addEventListener('click', (e) => {
            e.stopPropagation();
            if (this.historyBtn) {
                if (this.historyPopover && !this.historyPopover.hidden) {
                    this._requestHistorySessions({ append: false });
                } else {
                    this.historyBtn.click();
                }
            }
        });
        actions.appendChild(historyBtn);
        this.exitedBar.append(textEl, actions);
    }

    _renderRetryBar() {
        if (!this.retryBar) return;
        if (this._retryCountdownTimer) {
            clearInterval(this._retryCountdownTimer);
            this._retryCountdownTimer = null;
        }
        const st = this.autoRetryStatus;
        if (!st) {
            this.retryBar.hidden = true;
            this.retryBar.textContent = '';
            return;
        }
        this.retryBar.hidden = false;
        this.retryBar.textContent = '';
        const textEl = this._node('span', 'acp-retry-bar-text');
        const fmtSec = (ms) => {
            const s = Math.max(0, Math.ceil(ms / 1000));
            if (s >= 60) {
                const m = Math.floor(s / 60);
                const rem = s % 60;
                return rem ? `${m}m${rem}s` : `${m}m`;
            }
            return `${s}s`;
        };
        const progress = Number(st.max_attempts) < 0
            ? `${st.attempt || 1}/∞`
            : `${st.attempt || 1}/${st.max_attempts || 10}`;
        const updateText = () => {
            const remMs = typeof st.retry_at_ms === 'number'
                ? Math.max(0, st.retry_at_ms - Date.now())
                : Number(st.delay_ms || 0);
            textEl.textContent = this._tr(
                'acp_auto_retry_banner',
                'Transient error ({reason}) · retrying in {delay} ({progress})',
                { reason: st.reason || 'error', delay: fmtSec(remMs), progress },
            );
        };
        updateText();
        if (typeof st.retry_at_ms === 'number' && st.retry_at_ms > Date.now() + 1000) {
            this._retryCountdownTimer = setInterval(() => {
                if (this._destroyed || !this.autoRetryStatus) {
                    clearInterval(this._retryCountdownTimer);
                    this._retryCountdownTimer = null;
                    return;
                }
                updateText();
            }, 1000);
        }
        const actions = this._node('div', 'acp-retry-bar-actions');
        const nowBtn = this._node('button', 'acp-retry-now-btn', this._tr('acp_auto_retry_now', 'Retry now'));
        nowBtn.type = 'button';
        nowBtn.addEventListener('click', () => {
            void this.sendCommand({ op: 'retry_now' });
        });
        const cancelBtn = this._node('button', 'acp-retry-cancel-btn', this._tr('acp_auto_retry_cancel', 'Cancel retry'));
        cancelBtn.type = 'button';
        cancelBtn.addEventListener('click', () => {
            void this.sendCommand({ op: 'cancel' });
        });
        actions.append(nowBtn, cancelBtn);
        this.retryBar.append(textEl, actions);
    }

    _startEditLastMessage(item) {
        if (!item || this._isRunningTurn() || !this.canEditLastMessage) return;
        const savedDraft = this.editingLastMessage ? this.editingLastMessage.savedDraft : this.textarea.value;
        this.editingLastMessage = {
            originalText: String(item.text || ''),
            savedDraft,
        };
        this.textarea.value = String(item.text || '');
        this._renderEditLastBar();
        this._autoResizeTextarea();
        this._syncActionButton();
        this.textarea.focus();
        try {
            const len = this.textarea.value.length;
            this.textarea.setSelectionRange(len, len);
        } catch (_) {}
    }

    _cancelEditLastMessage() {
        if (!this.editingLastMessage) return;
        const restore = this.editingLastMessage.savedDraft || '';
        this.editingLastMessage = null;
        if (this._editForkConfirmOpen) this._closeSidePanel();
        this.textarea.value = restore;
        this._renderEditLastBar();
        this._autoResizeTextarea();
        this._syncActionButton();
        this.textarea.focus();
    }

    _renderEditLastBar() {
        if (!this.editLastBar) return;
        if (!this.editingLastMessage) {
            this.editLastBar.hidden = true;
            this.editLastBar.textContent = '';
            return;
        }
        this.editLastBar.hidden = false;
        this.editLastBar.textContent = '';
        const bannerText = this.editLastMessageMode === 'fork'
            ? this._tr('acp_editing_last_fork_banner', 'Editing previous message (will branch into a new session)')
            : this._tr('acp_editing_last_banner', 'Editing previous message');
        const txt = this._node('span', 'acp-edit-last-text', bannerText);
        const cancelBtn = this._node('button', 'acp-edit-last-cancel-btn', this._tr('cancel', 'Cancel'));
        cancelBtn.type = 'button';
        cancelBtn.addEventListener('click', () => this._cancelEditLastMessage());
        this.editLastBar.append(txt, cancelBtn);
    }

    _renderReconnectBar() {
        if (!this.reconnectBar) return;
        const st = this.reconnectState;
        if (!st) {
            this.reconnectBar.hidden = true;
            this.reconnectBar.querySelector('.public-stun-hint')?.remove();
            return;
        }
        const d = this.doc;
        if (this._loginActive && !this._loginTicket) this._loginEvent({ state: 'cancelled' });
        if (this._loginTicket) this.loginPanel.hidden = true;
        this.reconnectBar.hidden = false;
        this.reconnectRow.textContent = '';
        const left = this._node('span', 'acp-reconnect-left');
        const dot = this._node('span', 'acp-reconnect-dot');
        const msg = d.createElement('span');
        const baseMsg = st.message || this._tr('reconnecting', 'Reconnecting…');
        msg.textContent = (typeof st.countdownSec === 'number' && st.countdownSec > 0)
            ? `${baseMsg} (${st.countdownSec}s)`
            : baseMsg;
        left.append(dot, msg);
        this.reconnectRow.appendChild(left);
        if (typeof st.onRetry === 'function') {
            const btn = this._node('button', 'acp-reconnect-retry-btn', this._tr('reconnect', 'Reconnect'));
            btn.addEventListener('click', () => st.onRetry());
            this.reconnectRow.appendChild(btn);
        }
    }

    _renderRestartBar() {
        if (!this.restartBar) return;
        const st = this.restartPromptState;
        if (!st) {
            this.restartBar.hidden = true;
            this.restartBar.textContent = '';
            return;
        }
        this.restartBar.hidden = false;
        this.restartBar.textContent = '';
        const text = this._node('span', 'acp-restart-text');
        text.textContent = this._tr(
            'acp_mode_restart_prompt',
            'This agent cannot switch to {mode} while running. Restart agent and continue? (Briefly interrupts current turn)',
            { mode: st.targetMode },
        );
        const actions = this._node('div', 'acp-restart-actions');
        const cancelBtn = this._node('button', 'acp-restart-btn', this._tr('cancel', 'Cancel'));
        cancelBtn.addEventListener('click', () => {
            this.restartPromptState = null;
            this._renderRestartBar();
        });
        const confirmBtn = this._node('button', 'acp-restart-btn primary');
        confirmBtn.textContent = this._tr('acp_mode_restart_confirm', 'Restart & Continue');
        confirmBtn.addEventListener('click', () => {
            const mode = st.targetMode;
            this.restartPromptState = null;
            this._renderRestartBar();
            this.sendCommand({
                op: 'restart_and_continue',
                mode,
                continue_prompt: this._tr('acp_mode_restart_continue_msg', 'Continue the previous unfinished task.'),
            });
        });
        actions.append(cancelBtn, confirmBtn);
        this.restartBar.append(text, actions);
    }

    _recallQueuedPrompt(q) {
        if (!q || !q.queue_id) return;
        const cached = q.client_req_id ? this._queuedDrafts.get(q.client_req_id) : null;
        if (q.client_req_id) this._queuedDrafts.delete(q.client_req_id);
        const recalledText = cached && typeof cached.text === 'string'
            ? cached.text
            : (typeof q.full_text === 'string' && q.full_text.length > 0 ? q.full_text : String(q.text || ''));
        const recalledAttachments = cached && Array.isArray(cached.attachments) && cached.attachments.length
            ? cached.attachments.map((att) => ({
                ...att,
                id: 'att-' + Date.now().toString(36) + '-' + Math.random().toString(36).slice(2, 6),
                uploading: false,
            }))
            : (Array.isArray(q.attachments) ? q.attachments.map((att) => ({
                id: 'att-' + Date.now().toString(36) + '-' + Math.random().toString(36).slice(2, 6),
                kind: att.kind || 'file',
                name: att.name || 'file',
                path: att.path || '',
                mime_type: att.mime_type || '',
                uploading: false,
            })) : []);

        this.sendCommand({ op: 'cancel_queued', queue_id: q.queue_id });
        this.queuedPrompts = (this.queuedPrompts || []).filter((item) => item.queue_id !== q.queue_id);
        this._renderQueueBar();

        if (this.textarea) {
            const existing = this.textarea.value || '';
            this.textarea.value = existing.trim()
                ? (recalledText ? `${recalledText}\n\n${existing}` : existing)
                : recalledText;
            this.textarea.focus();
            const end = this.textarea.value.length;
            try { this.textarea.setSelectionRange(end, end); } catch (_) {}
        }
        if (recalledAttachments.length) {
            this.pendingAttachments.push(...recalledAttachments);
            this._renderAttachmentPreview();
            this._persistDraftAttachments();
        }
        this._autoResizeTextarea();
        this._syncActionButton();
    }

    _restoreDraftToComposer(draft) {
        if (!draft || this._destroyed) return;
        const restoredText = typeof draft.text === 'string' ? draft.text : '';
        const restoredAttachments = Array.isArray(draft.attachments)
            ? draft.attachments.map((att) => ({
                ...att,
                id: 'att-' + Date.now().toString(36) + '-' + Math.random().toString(36).slice(2, 6),
                uploading: false,
            }))
            : [];
        if (this.textarea) {
            const existing = this.textarea.value || '';
            if (restoredText) {
                this.textarea.value = existing.trim()
                    ? `${restoredText}\n\n${existing}`
                    : restoredText;
            }
            this.textarea.focus();
            const end = this.textarea.value.length;
            try { this.textarea.setSelectionRange(end, end); } catch (_) {}
        }
        if (restoredAttachments.length) {
            this.pendingAttachments.push(...restoredAttachments);
            this._renderAttachmentPreview();
            this._persistDraftAttachments();
        }
        if (draft.editingLast && !this.editingLastMessage && !this._isRunningTurn()) {
            this.editingLastMessage = { ...draft.editingLast };
            this._renderEditLastBar();
        }
        this._autoResizeTextarea();
        this._syncActionButton();
        this.showToast?.(this._tr('acp_prompt_restored_to_input', 'Message was not sent and has been restored to the input box.'));
    }

    async _requestInsert(q) {
        if (this.isFrozen()) return;
        if (q?.prioritized && this._interruptOffer?.queue_id === q.queue_id) {
            this._showInsertChoice(q);
            return;
        }
        const attempt = q ? { id: q.queue_id } : { merged: this.queuedPrompts.filter(item => !item.delivery_unknown).map(item => item.queue_id) };
        this._insertAttempt = attempt;
        try {
            const sent = await this.sendCommand(q ? { op: 'send_queued_now', queue_id: q.queue_id } : { op: 'promote_all_queued' });
            if (sent === false) throw new Error();
        } catch {
            if (this._insertAttempt === attempt) this._insertAttempt = null;
            this.showToast?.(this._tr('acp_side_failed', 'Could not send. Try again.'));
        }
    }

    _clearInsertChoice() {
        this._insertAttempt = null;
        this._interruptOffer = null;
        this._insertDialog?.remove();
        this._insertDialog = null;
    }

    _syncInsertChoice(offer) {
        const previous = this._interruptOffer;
        if (previous && (previous.queue_id !== offer?.queue_id || previous.turn_id !== offer.turn_id
            || previous.child_gen !== offer.child_gen)) {
            this._insertDialog?.remove();
            this._insertDialog = null;
        }
        this._interruptOffer = offer;
        const attempt = this._insertAttempt;
        if (!attempt) return;
        const items = this.queuedPrompts;
        if (attempt.merged) {
            if (items.some(item => attempt.merged.includes(item.queue_id))) return;
            attempt.id = items.find(item => !item.delivery_unknown)?.queue_id;
            delete attempt.merged;
        }
        const item = items.find(q => q.queue_id === attempt.id);
        if (item && !item.prioritized && !item.delivery_unknown) return;
        this._insertAttempt = null;
        if (item?.prioritized && offer?.queue_id === item.queue_id) this._showInsertChoice(item);
    }

    _showInsertChoice(q) {
        if (this._insertDialog || this.isFrozen()) return;
        const offer = this._interruptOffer;
        const backdrop = this._node('div', 'acp-attach-modal-backdrop acp-popup');
        const dialog = this._node('div', 'acp-attach-modal acp-insert-choice');
        const title = this._tr('acp_insert_choice', 'This agent cannot insert a message mid-turn');
        dialog.setAttribute('role', 'alertdialog');
        dialog.setAttribute('aria-modal', 'true');
        dialog.setAttribute('aria-label', title);
        const actions = this._node('div', 'acp-insert-actions');
        const wait = this._node('button', 'acp-restart-btn primary', this._tr('acp_insert_wait', 'Wait until this turn ends'));
        const stop = this._node('button', 'acp-stop-btn', this._tr('acp_insert_stop', 'Interrupt and send'));
        const close = () => {
            backdrop.remove();
            this._insertDialog = null;
        };
        wait.onclick = close;
        stop.onclick = async () => {
            if (this._insertDialog !== backdrop || this.isFrozen() || stop.disabled) return;
            stop.disabled = true;
            try {
                const sent = await this.sendCommand({ op: 'interrupt_queued', queue_id: q.queue_id,
                    turn_id: offer.turn_id, child_gen: offer.child_gen });
                if (sent === false) throw new Error();
                if (this._insertDialog === backdrop) close();
            } catch {
                stop.disabled = false;
                this.showToast?.(this._tr('acp_side_failed', 'Could not send. Try again.'));
            }
        };
        backdrop.onclick = e => { if (e.target === backdrop) close(); };
        dialog.onkeydown = e => {
            if (e.key === 'Escape') { e.stopPropagation(); close(); }
            if (e.key === 'Tab') {
                e.preventDefault();
                (e.target === wait && !stop.disabled ? stop : wait).focus();
            }
        };
        actions.append(wait, stop);
        dialog.append(this._node('strong', '', title), this._node('div', 'acp-queue-text', q.text),
            this._node('div', '', this._tr('acp_insert_warning',
                'Waiting sends this message first after the current turn. Interrupting may also stop subagents and background tasks.')), actions);
        backdrop.append(dialog);
        this._insertDialog = backdrop;
        this.root.append(backdrop);
        wait.focus({ preventScroll: true });
    }

    _renderQueueBar() {
        if (!this.queueBar) return;
        if (!this.queuedPrompts || !this.queuedPrompts.length) {
            this.queueBar.hidden = true;
            this.queueBar.textContent = '';
            return;
        }
        this.queueBar.hidden = false;
        this.queueBar.textContent = '';
        const normalQueued = this.queuedPrompts.filter((q) => q && q.delivery_unknown !== true);
        if (normalQueued.length >= 2) {
            const hdr = this._node('div', 'acp-queue-header');
            hdr.appendChild(this._node(
                'span',
                'acp-queue-header-title',
                this._tr('acp_queue_header', 'Queued ({n})', { n: normalQueued.length }),
            ));
            const insertAllBtn = this._node(
                'button',
                'acp-queue-insert-all-btn',
                this._tr('acp_queue_insert_all', 'Merge & Insert'),
            );
            insertAllBtn.type = 'button';
            insertAllBtn.title = this._tr(
                'acp_queue_insert_all_hint',
                'Merge and insert now if supported, otherwise choose whether to wait or interrupt',
            );
            insertAllBtn.addEventListener('click', () => {
                void this._requestInsert();
            });
            hdr.appendChild(insertAllBtn);
            this.queueBar.appendChild(hdr);
        }
        if (!this._expandedQueuedIds) this._expandedQueuedIds = new Set();
        const activeIds = new Set(this.queuedPrompts.map((q) => q && q.queue_id).filter(Boolean));
        for (const id of Array.from(this._expandedQueuedIds)) {
            if (!activeIds.has(id)) this._expandedQueuedIds.delete(id);
        }
        for (const q of this.queuedPrompts) {
            const row = this._node('div', 'acp-queue-row');
            const main = this._node('div', 'acp-queue-main');
            const badge = this._node('span', 'acp-queue-badge');
            const unknown = q.delivery_unknown === true;
            badge.textContent = unknown
                ? this._tr('acp_queue_delivery_unknown', 'Delivery unconfirmed')
                : q.inserting ? this._tr('acp_inserting', 'Inserting…')
                : q.prioritized ? this._tr('acp_prioritized', 'Next after this turn')
                : this._tr('acp_queued_badge', 'Queued');
            const displayText = q.text || `[${q.attachments_count || 1} attachment(s)]`;
            const fullText = String(q.full_text || displayText);
            const isExpanded = this._expandedQueuedIds.has(q.queue_id);
            const canExpand = fullText.length > 36 || fullText.includes('\n') || fullText !== displayText;
            const txt = this._node('span', 'acp-queue-text');
            txt.textContent = displayText;
            const expandBtn = canExpand ? this._node('button', 'acp-queue-expand-btn') : null;
            if (expandBtn) {
                expandBtn.type = 'button';
                expandBtn.textContent = isExpanded
                    ? this._tr('acp_queue_collapse', 'Collapse')
                    : this._tr('acp_queue_expand', 'Expand');
                expandBtn.setAttribute('aria-expanded', isExpanded ? 'true' : 'false');
                expandBtn.addEventListener('click', () => {
                    if (this._expandedQueuedIds.has(q.queue_id)) this._expandedQueuedIds.delete(q.queue_id);
                    else this._expandedQueuedIds.add(q.queue_id);
                    this._renderQueueBar();
                });
            }
            const editBtn = this._node('button', 'acp-queue-edit-btn');
            editBtn.textContent = this._tr('acp_queue_edit', 'Edit');
            editBtn.title = this._tr('acp_queue_edit_hint', 'Withdraw from queue and edit in input');
            editBtn.addEventListener('click', () => {
                this._recallQueuedPrompt(q);
            });
            const nowBtn = this._node('button', 'acp-queue-now-btn');
            nowBtn.textContent = unknown
                ? this._tr('acp_queue_resend', 'Resend')
                : this._tr('acp_send_now', 'Insert');
            nowBtn.addEventListener('click', () => {
                if (unknown) this.sendCommand({ op: 'resend_queued', queue_id: q.queue_id });
                else void this._requestInsert(q);
            });
            const rmBtn = this._node('button', 'acp-queue-cancel-btn', '×');
            const remove = unknown
                ? this._tr('acp_queue_remove_unknown', 'Remove unconfirmed prompt')
                : this._tr('cancel', 'Cancel');
            rmBtn.setAttribute('aria-label', remove);
            if (unknown) rmBtn.title = remove;
            rmBtn.addEventListener('click', () => {
                if (q.client_req_id) this._queuedDrafts.delete(q.client_req_id);
                this._expandedQueuedIds.delete(q.queue_id);
                this.sendCommand({ op: 'cancel_queued', queue_id: q.queue_id });
            });
            txt.title = fullText;
            if (q.inserting) editBtn.disabled = nowBtn.disabled = rmBtn.disabled = true;
            if (q.prioritized) {
                nowBtn.hidden = this._interruptOffer?.queue_id !== q.queue_id;
                nowBtn.textContent = this._tr('acp_insert_change', 'Options');
            }
            main.append(badge, txt);
            if (expandBtn) main.append(expandBtn);
            main.append(editBtn, nowBtn, rmBtn);
            row.append(main);
            if (isExpanded && canExpand) {
                row.classList.add('is-expanded');
                const detail = this._node('pre', 'acp-queue-detail');
                detail.textContent = fullText;
                row.append(detail);
            }
            this.queueBar.appendChild(row);
        }
    }

    _usesAntigravityRoute() {
        return !!this.providerId && /^(antigravity|agy)$/i.test(this.agentId || '');
    }

    _resolveContextWindow(modelId) {
        // Provider sessions use the configured working window. Some agents
        // report the model's native capacity even after applying a lower limit.
        const provider = (this.availableProviders || []).find(p => p?.id && p.id === this.providerId);
        const clean = id => String(id || '').replace(/^omt[-_]proxy\//i, '').replace(/\[\d+[km]\]$/i, '');
        const model = provider?.models?.find(m => clean(m.id) === clean(modelId || provider.default_model));
        const limit = model?.effective_context_window || provider?.max_context_window;
        const native = model?.context_window;
        const reported = this._usesAntigravityRoute() ? null : this.usage?.size;
        const windows = [limit, native, reported].filter(n => Number.isFinite(n) && n > 0);
        if (windows.length) return { size: Math.min(...windows), estimated: false };
        if (this._usesAntigravityRoute()) return { size: null, estimated: false };
        const m = String(modelId || '').toLowerCase();
        if (!m) return { size: null, estimated: false };
        if (/gemini/.test(m)) return { size: 1000000, estimated: true };
        if (/claude/.test(m)) return { size: 200000, estimated: true };
        if (/gpt-5|codex|o3|o4/.test(m)) return { size: 200000, estimated: true };
        if (/gpt-4|deepseek|qwen|glm/.test(m)) return { size: 128000, estimated: true };
        return { size: null, estimated: false };
    }

    _supportsSubscriptionQuota() {
        if (this.providerId) return false;
        if (this.subscriptionQuota && this.subscriptionQuota.supported === true) return true;
        if (this.subscriptionQuota && this.subscriptionQuota.supported === false) return false;
        const hint = `${this.agentId || ''} ${this.agentName || ''}`.toLowerCase();
        return /\b(claude|codex|antigravity|agy)\b/.test(hint);
    }

    _openModelPicker() {
        const title = this._tr('acp_model_ctx_title', 'Model & Context');
        this.modelPopover.setAttribute('aria-label', title);
        this.contextMeter = this._node('div', 'acp-ctx-meter');
        this.quotaSection = this._node('div', 'acp-quota-section');
        this.quotaSection.hidden = true;
        this.modelMenuList = this._node('div', 'acp-popover-menu-list');
        if (this._supportsSubscriptionQuota()) {
            void this.sendCommand?.({ op: 'refresh_quota', force: false });
        }
        this._openSubmenuKey = '';
        this._submenuPinnedKey = '';
        this._submenuOpenedByHover = '';
        this._submenuRegistry = new Map();

        this.modelOptions = this._node('div', 'acp-popover-opt-list');
        const form = this._node('form', 'acp-custom-model-row');
        const input = this.customModelInput = this._node('input', 'acp-custom-model-input');
        input.placeholder = this._tr('acp_custom_model_placeholder', 'Custom model ID…');
        input.setAttribute('aria-label', input.placeholder);
        const submit = this._node('button', 'acp-custom-model-apply', this._tr('acp_custom_model_apply', 'Apply'));
        submit.type = 'submit';
        form.addEventListener('submit', (ev) => {
            ev.preventDefault();
            const modelId = input.value.trim();
            if (!modelId) return;
            this._closePopup();
            this.sendCommand({ op: 'set_model', model_id: modelId });
        });
        form.append(input, submit);
        this._modelSubmenuItem = this._buildSubmenuItem({
            key: 'model',
            iconKind: 'model',
            label: this._tr('acp_select_model', 'Model'),
            valueText: '',
            populate: (panel) => {
                panel.append(this.modelOptions, form);
            },
        });

        this.thoughtOptions = this._node('div', 'acp-popover-opt-list');
        this._thoughtSubmenuItem = this._buildSubmenuItem({
            key: 'thinking',
            iconKind: 'thinking',
            label: this._tr('acp_thinking_level', 'Thinking level'),
            valueText: '',
            valueClass: 'acp-thinking-current',
            populate: (panel) => {
                panel.appendChild(this.thoughtOptions);
            },
        });
        this._thoughtSubmenuItem.hidden = true;

        this.speedMenuWrap = this._node('div', 'acp-speed-menu-wrap');
        this.speedMenuWrap.hidden = true;

        this.providerOptions = this._node('div', 'acp-popover-opt-list');
        this._providerSubmenuItem = this._buildSubmenuItem({
            key: 'provider',
            iconKind: 'provider',
            label: this._tr('acp_info_provider', 'Provider'),
            valueText: '',
            populate: (panel) => {
                panel.appendChild(this.providerOptions);
            },
        });
        this._providerSubmenuItem.hidden = true;

        this._providerLogin = this._buildMenuOption({
            label: this._tr('acp_login_provider_action', 'Sign in to a provider'),
            iconKind: 'provider',
            onSelect: () => { this._closePopup(); this._beginLogin(); },
        });
        this._providerLogin.hidden = true;
        this.modelMenuList.append(
            this._modelSubmenuItem,
            this._thoughtSubmenuItem,
            this.speedMenuWrap,
            this._providerSubmenuItem,
            this._providerLogin,
        );
        const content = this._node('div', 'acp-model-ctx-content');
        this.modelPopover.replaceChildren(content);
        content.append(
            this._node('div', 'acp-popover-title', title),
            this.contextMeter,
            this.quotaSection,
            this._node('div', 'acp-menu-sep'),
            this.modelMenuList,
        );
        this._footerState = null;
        this._renderComposerFooter();

        // Desktop flyouts need visible overflow, but only when the whole
        // menu fits above the trigger. Quota rows can arrive after opening.
        const panel = this.modelPopover;
        const fit = () => {
            if (panel.hidden) return;
            const top = Math.max(0, this.root.getBoundingClientRect().top);
            const room = Math.floor(this.modelWrap.getBoundingClientRect().top - top - 16);
            panel.style.maxHeight = room > 0 ? room + 'px' : '';
            const style = this.doc.defaultView.getComputedStyle(panel);
            const padding = parseFloat(style.paddingTop) + parseFloat(style.paddingBottom);
            panel.classList.toggle('is-constrained', content.offsetHeight + padding > panel.clientHeight);
        };
        fit();
        const Observer = this.doc.defaultView?.ResizeObserver;
        if (Observer) {
            const observer = this._modelSizeObserver = new Observer(fit);
            for (const el of [this.root, this.modelWrap, content]) observer.observe(el);
        }
    }

    _setOpenSubmenu(key) {
        if (this._submenuCloseTimer) {
            clearTimeout(this._submenuCloseTimer);
            this._submenuCloseTimer = null;
        }
        this._openSubmenuKey = key || '';
        if (!this._submenuRegistry) return;
        for (const [k, entry] of this._submenuRegistry.entries()) {
            const open = k === this._openSubmenuKey;
            entry.wrap.classList.toggle('is-open', open);
            entry.panel.hidden = !open;
            entry.trigger.setAttribute('aria-expanded', String(open));
        }
    }

    _scheduleSubmenuClose(key) {
        if (this._submenuCloseTimer) clearTimeout(this._submenuCloseTimer);
        this._submenuCloseTimer = setTimeout(() => {
            this._submenuCloseTimer = null;
            const entry = this._submenuRegistry?.get(key);
            if (entry && entry.panel.contains(this.doc.activeElement)) return;
            if (this._openSubmenuKey === key) this._setOpenSubmenu('');
        }, 180);
    }

    _buildSubmenuItem({ key, iconKind, label, valueText, valueClass = '', populate }) {
        const wrap = this._node('div', 'acp-submenu-wrap');
        wrap.dataset.submenu = key;
        const trigger = this._node('button', 'acp-mode-option acp-submenu-trigger');
        trigger.setAttribute('aria-haspopup', 'menu');
        trigger.setAttribute('aria-expanded', 'false');
        const iconSpan = this._node('span', 'acp-menu-icon');
        iconSpan.appendChild(makeMenuIconSvg(this.doc, iconKind, 14));
        const labelSpan = this._node('span', 'acp-menu-label', label);
        const valSpan = this._node('span', 'acp-submenu-value' + (valueClass ? ' ' + valueClass : ''), valueText || '');
        valSpan.title = valueText || '';
        const arrow = this._node('span', 'acp-submenu-arrow', '›');
        arrow.setAttribute('aria-hidden', 'true');
        trigger.append(iconSpan, labelSpan, valSpan, arrow);

        const panel = this._node('div', 'ctx-submenu acp-submenu');
        panel.setAttribute('role', 'menu');
        panel.dataset.submenuPanel = key;
        panel.hidden = true;
        populate(panel);

        const isDesktopHover = () => {
            if (this.isMobile || this.modelPopover.classList.contains('is-constrained')) return false;
            const containerW = this.root?.clientWidth || 0;
            if (containerW > 0) return containerW > 760;
            const win = this.doc.defaultView || (typeof window !== 'undefined' ? window : null);
            return !win || (win.innerWidth || 1024) > 760;
        };
        wrap.addEventListener('mouseenter', () => {
            if (!isDesktopHover()) return;
            const openEntry = this._openSubmenuKey && this._submenuRegistry?.get(this._openSubmenuKey);
            if (openEntry && openEntry.panel.contains(this.doc.activeElement)) return;
            this._submenuOpenedByHover = key;
            this._setOpenSubmenu(key);
        });
        wrap.addEventListener('mouseleave', () => {
            if (!isDesktopHover()) return;
            if (this._submenuPinnedKey === key) return;
            this._scheduleSubmenuClose(key);
        });
        trigger.addEventListener('click', (ev) => {
            ev.stopPropagation();
            if (this._openSubmenuKey === key && this._submenuOpenedByHover === key && this._submenuPinnedKey !== key) {
                this._submenuPinnedKey = key;
                this._submenuOpenedByHover = '';
                return;
            }
            const nextOpen = this._openSubmenuKey === key ? '' : key;
            this._submenuOpenedByHover = '';
            this._submenuPinnedKey = nextOpen;
            this._setOpenSubmenu(nextOpen);
        });
        trigger.addEventListener('keydown', (ev) => {
            if (ev.key === 'ArrowRight') {
                ev.preventDefault();
                this._setOpenSubmenu(key);
            } else if (ev.key === 'ArrowLeft' && this._openSubmenuKey === key) {
                ev.preventDefault();
                this._setOpenSubmenu('');
            }
        });
        wrap.append(trigger, panel);
        this._submenuRegistry?.set(key, { wrap, trigger, panel });
        return wrap;
    }

    setAvailableProviders(providers) {
        // Catalog pushes also arrive for unrelated session activity. Avoid
        // rebuilding an open menu unless this agent's choices actually changed.
        if (JSON.stringify(this.availableProviders) === JSON.stringify(providers)) return;
        this.availableProviders = providers;
        if (this.providerId) this._renderHeader();
        this._renderComposerFooter();
    }

    _renderComposerFooter() {
        const model = this._getModelSummary();
        const prev = this._footerState;
        const busy = this.agentState === 'thinking' || this.agentState === 'running_tool'
            || this.agentState === 'awaiting_permission';
        const choicesChanged = !prev || prev.model !== model || prev.providers !== this.availableProviders
            || prev.provider !== this.providerId || prev.config !== this.configOptions;
        if (!choicesChanged && prev.busy === busy && prev.usage === this.usage
            && prev.subscriptionQuota === this.subscriptionQuota) return;
        this._footerState = { model, providers: this.availableProviders, provider: this.providerId,
            config: this.configOptions, usage: this.usage, subscriptionQuota: this.subscriptionQuota, busy };

        const u = this.usage || {};
        const tokens = key => typeof u[key] === 'number' ? u[key] : u['session_' + key];
        const total = tokens('total_tokens');
        const used = typeof u.used === 'number' && (!this._usesAntigravityRoute() || u.usage_source === 'provider')
            ? u.used : null;
        const { size, estimated } = this._resolveContextWindow(model.id);
        const pct = used !== null && size ? Math.min(100, Math.round(used / size * 100)) : null;
        const level = pct >= 90 ? ' is-danger' : pct >= 75 ? ' is-warn' : '';
        const usage = pct !== null ? `${formatTokenCount(used)}/${formatTokenCount(size)} (${pct}%)`
            : (typeof total === 'number' ? `${formatTokenCount(total)} tok` : '');
        const name = model.name || this.agentName || this._tr('acp_info_model', 'Model');
        const thought = this._getThoughtLevelSummary();
        const thoughtLabel = thought?.currentLabel || '';
        const speedOpts = this._getSpeedConfigOptions();
        const activeSpeed = speedOpts.find(o => o.enabled) || null;
        const primarySpeed = activeSpeed || speedOpts.find(o => o.id === 'fast-mode' || o.id === 'fast') || speedOpts[0] || null;
        const quotaSummary = this._resolveSubscriptionQuotaSummary(model);
        this._renderQuotaRing(quotaSummary);
        const titleParts = [name];
        if (model.actual && model.actual !== name) titleParts.push(model.actual);
        if (thoughtLabel) titleParts.push(`${thought.name}: ${thoughtLabel}`);
        if (activeSpeed) titleParts.push(`${activeSpeed.name}: ${this._tr('acp_speed_on', 'On')}`);
        if (quotaSummary?.primaryWindow) {
            const winList = quotaSummary.secondaryWindow
                ? [quotaSummary.primaryWindow, quotaSummary.secondaryWindow]
                : (quotaSummary.activeGroup?.windows || [quotaSummary.primaryWindow]);
            const winText = winList
                .map((w) => `${this._quotaWindowLabel(w.window)} ${Math.max(0, Math.min(100, Math.round(w.remaining_pct)))}%`)
                .join(' · ');
            titleParts.push(`${this._tr('acp_quota_title', 'Subscription quota')}: ${winText}`);
        }
        if (usage) titleParts.push(usage);
        this.modelCtxBtn.title = titleParts.join(' · ');
        this.modelNameEl.textContent = name;
        this.modelThoughtEl.hidden = !thoughtLabel;
        this.modelThoughtEl.textContent = thoughtLabel;
        this.modelThoughtEl.title = thoughtLabel ? `${thought.name}: ${thoughtLabel}` : '';
        this.modelUsageEl.hidden = !usage;
        this.modelUsageEl.className = 'acp-model-ctx-usage' + level;
        this.modelUsageEl.textContent = usage;
        this.modelUsageEl.dataset.compact = pct !== null ? `${pct}%` : usage;

        if (this.fastModeBtn) {
            if (primarySpeed) {
                const on = Boolean(primarySpeed.enabled);
                this.fastModeBtn.hidden = false;
                this.fastModeBtn.classList.toggle('is-active', on);
                this.fastModeBtn.setAttribute('aria-pressed', on ? 'true' : 'false');
                this.fastModeBtn.replaceChildren(
                    makeMenuIconSvg(this.doc, 'speed', 16),
                );
                const statusWord = on
                    ? this._tr('acp_speed_on', 'On')
                    : this._tr('acp_speed_off', 'Off');
                this.fastModeBtn.title = primarySpeed.description
                    ? `${primarySpeed.name} (${statusWord}) · ${primarySpeed.description}`
                    : `${primarySpeed.name} (${statusWord})`;
                this.fastModeBtn.setAttribute('aria-label', this.fastModeBtn.title);
            } else {
                this.fastModeBtn.hidden = true;
            }
        }

        if (this.modelPopover.hidden) return;
        if (choicesChanged || prev.usage !== this.usage) {
            this._renderContextMeter({ tokens, total, used, size, estimated, pct, level });
        }
        if (choicesChanged || prev.subscriptionQuota !== this.subscriptionQuota) {
            this._renderSubscriptionQuota(quotaSummary);
        }
        if (choicesChanged || prev.busy !== busy) {
            this._renderModelMenu(model, busy);
        }
    }

    _quotaWindowLabel(win) {
        switch (String(win || '').toLowerCase()) {
            case '5h': return this._tr('acp_quota_window_5h', '5h left');
            case 'daily': return this._tr('acp_quota_window_daily', 'Daily left');
            case 'weekly': return this._tr('acp_quota_window_weekly', 'Weekly left');
            case 'monthly': return this._tr('acp_quota_window_monthly', 'Monthly left');
            default: return String(win || '');
        }
    }

    _formatShortLocalTime(targetMs) {
        if (!Number.isFinite(targetMs)) return '';
        const d = new Date(targetMs);
        if (Number.isNaN(d.getTime())) return '';
        const pad = (n) => String(n).padStart(2, '0');
        const now = new Date();
        const sameDay = d.getFullYear() === now.getFullYear()
            && d.getMonth() === now.getMonth()
            && d.getDate() === now.getDate();
        const hm = `${pad(d.getHours())}:${pad(d.getMinutes())}`;
        if (sameDay) return hm;
        return `${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${hm}`;
    }

    _formatQuotaReset(win) {
        let targetMs = typeof win?.resets_at_ms === 'number' && Number.isFinite(win.resets_at_ms)
            ? win.resets_at_ms : null;
        if (targetMs === null && typeof win?.resets_at === 'string' && win.resets_at) {
            const parsed = Date.parse(win.resets_at);
            if (Number.isFinite(parsed)) targetMs = parsed;
        }
        if (targetMs === null) return '';
        const clock = this._formatShortLocalTime(targetMs);
        const diffSec = Math.max(0, Math.floor((targetMs - Date.now()) / 1000));
        if (diffSec < 60) {
            return clock
                ? this._tr('acp_quota_resets_at_soon', 'Resets {at}', { at: clock })
                : this._tr('acp_quota_resets_soon', 'Resets soon');
        }
        const days = Math.floor(diffSec / 86400);
        const hours = Math.floor((diffSec % 86400) / 3600);
        const mins = Math.floor((diffSec % 3600) / 60);
        let dur;
        if (days > 0) dur = hours > 0 ? `${days}d ${hours}h` : `${days}d`;
        else if (hours > 0) dur = mins > 0 ? `${hours}h ${mins}m` : `${hours}h`;
        else dur = `${mins}m`;
        if (clock) {
            return this._tr('acp_quota_resets_at', 'Resets {at} ({time})', { at: clock, time: dur });
        }
        return this._tr('acp_quota_resets_in', 'Resets in {time}', { time: dur });
    }

    _resolveSubscriptionQuotaSummary(model) {
        if (this.providerId) return null;
        const q = this.subscriptionQuota;
        if (!q) return null;
        const bankedResets = Array.isArray(q.banked_resets) ? q.banked_resets : [];
        const rawGroups = Array.isArray(q.groups) ? q.groups : [];
        const validGroups = rawGroups
            .filter((g) => g && Array.isArray(g.windows) && g.windows.length)
            .map((g) => ({
                ...g,
                windows: g.windows
                    .filter((w) => w && typeof w.remaining_pct === 'number')
                    .slice()
                    .sort((a, b) => (a.window_minutes || 10080) - (b.window_minutes || 10080)),
            }))
            .filter((g) => g.windows.length);
        if (!validGroups.length && !bankedResets.length) return null;
        const modelText = `${model?.id || ''} ${model?.name || ''}`.toLowerCase();
        let activeGroup = validGroups[0] || null;
        if (validGroups.length > 1 && modelText.trim()) {
            const scoreGroup = (g) => {
                const hay = `${g.name || ''} ${g.models_hint || ''}`.toLowerCase();
                if (model?.name && hay.includes(String(model.name).toLowerCase())) return 3;
                if (model?.id && hay.includes(String(model.id).toLowerCase())) return 3;
                if (/gemini|neon|carbon|hydrogen|argon/.test(modelText) && /gemini/.test(hay)) return 2;
                if (/opus/.test(modelText) && /opus/.test(hay)) return 2;
                if (/sonnet/.test(modelText) && /sonnet/.test(hay)) return 2;
                if (/claude|gpt/.test(modelText) && /claude|gpt/.test(hay)) return 1;
                return 0;
            };
            let bestScore = 0;
            for (const g of validGroups) {
                const score = scoreGroup(g);
                if (score > bestScore) {
                    bestScore = score;
                    activeGroup = g;
                }
            }
        }
        const orderedGroups = activeGroup
            ? [activeGroup, ...validGroups.filter((g) => g !== activeGroup)]
            : [];
        const activeWindows = activeGroup?.windows || [];
        let primaryWindow = activeWindows[0] || null;
        let secondaryWindow = activeWindows.length >= 2
            ? (activeWindows.find((w, idx) => idx > 0 && String(w.window || '').toLowerCase() === 'weekly') || activeWindows[1])
            : null;
        if (activeGroup && !secondaryWindow && primaryWindow && activeGroup.models_hint) {
            const sharedGroup = validGroups.find((g) => g !== activeGroup && !g.models_hint);
            const sharedShort = sharedGroup?.windows?.find(
                (w) => (w.window_minutes || 10080) < (primaryWindow.window_minutes || 10080),
            );
            if (sharedShort) {
                secondaryWindow = primaryWindow;
                primaryWindow = sharedShort;
            }
        }
        return {
            agentId: String(q.agent_id || this.agentId || '').toLowerCase(),
            plan: q.plan || '',
            updatedAtMs: typeof q.updated_at_ms === 'number' && Number.isFinite(q.updated_at_ms) ? q.updated_at_ms : 0,
            activeGroup,
            primaryWindow,
            secondaryWindow,
            groups: orderedGroups,
            bankedResets,
        };
    }

    _formatQuotaUpdatedAt(updatedAtMs) {
        if (!updatedAtMs || !Number.isFinite(updatedAtMs) || updatedAtMs <= 0) return '';
        const diffMs = Date.now() - updatedAtMs;
        if (diffMs < 60_000) {
            return this._tr('acp_quota_updated_just_now', 'Updated just now');
        }
        const mins = Math.floor(diffMs / 60_000);
        if (mins < 60) {
            return this._tr('acp_quota_updated_ago', 'Updated {time} ago', { time: `${mins}m` });
        }
        const hours = Math.floor(mins / 60);
        if (hours < 24) {
            const remMins = mins % 60;
            const dur = remMins > 0 ? `${hours}h ${remMins}m` : `${hours}h`;
            return this._tr('acp_quota_updated_ago', 'Updated {time} ago', { time: dur });
        }
        const clock = this._formatShortLocalTime(updatedAtMs);
        return clock
            ? this._tr('acp_quota_updated_at', 'Updated {at}', { at: clock })
            : '';
    }

    _quotaPctLevelClass(pct) {
        return pct <= 10 ? ' is-danger' : pct <= 25 ? ' is-warn' : '';
    }

    _renderQuotaRing(summary) {
        const host = this.modelQuotaRingEl;
        if (!host) return;
        const primary = summary?.primaryWindow;
        if (!primary) {
            host.hidden = true;
            delete host.dataset.window;
            delete host.dataset.remainingPct;
            delete host.dataset.secondaryWindow;
            delete host.dataset.secondaryRemainingPct;
            host.replaceChildren();
            return;
        }
        const secondary = summary?.secondaryWindow || null;
        const clampPct = (v) => Math.max(0, Math.min(100, Math.round(v)));
        const pct = clampPct(primary.remaining_pct);
        const secPct = secondary ? clampPct(secondary.remaining_pct) : null;
        const worstPct = secPct !== null ? Math.min(pct, secPct) : pct;
        const levelClass = this._quotaPctLevelClass(worstPct);
        host.hidden = false;
        host.className = 'acp-quota-ring' + (secondary ? ' is-dual' : '') + levelClass;
        host.dataset.remainingPct = String(pct);
        host.dataset.window = String(primary.window || '');
        const labelParts = [`${this._quotaWindowLabel(primary.window)} ${pct}%`];
        if (secondary) {
            host.dataset.secondaryWindow = String(secondary.window || '');
            host.dataset.secondaryRemainingPct = String(secPct);
            labelParts.push(`${this._quotaWindowLabel(secondary.window)} ${secPct}%`);
        } else {
            delete host.dataset.secondaryWindow;
            delete host.dataset.secondaryRemainingPct;
        }
        host.setAttribute('aria-label', labelParts.join(' · '));

        const svgNs = 'http://www.w3.org/2000/svg';
        const svg = this.doc.createElementNS(svgNs, 'svg');
        const appendRing = (cx, cy, r, ringPct, win, extraClass) => {
            const circ = +(2 * Math.PI * r).toFixed(2);
            const offset = +(circ * (1 - ringPct / 100)).toFixed(2);
            const track = this.doc.createElementNS(svgNs, 'circle');
            track.setAttribute('class', 'acp-quota-ring-track' + (extraClass ? ` ${extraClass}` : ''));
            track.setAttribute('cx', String(cx));
            track.setAttribute('cy', String(cy));
            track.setAttribute('r', String(r));
            const arc = this.doc.createElementNS(svgNs, 'circle');
            const arcLevel = this._quotaPctLevelClass(ringPct);
            const emptyClass = ringPct <= 0 ? ' is-empty' : '';
            arc.setAttribute('class', 'acp-quota-ring-arc' + (extraClass ? ` ${extraClass}` : '') + arcLevel + emptyClass);
            arc.setAttribute('cx', String(cx));
            arc.setAttribute('cy', String(cy));
            arc.setAttribute('r', String(r));
            arc.setAttribute('stroke-dasharray', String(circ));
            arc.setAttribute('stroke-dashoffset', String(offset));
            arc.dataset.window = String(win || '');
            arc.dataset.remainingPct = String(ringPct);
            svg.append(track, arc);
        };

        if (secondary) {
            svg.setAttribute('viewBox', '0 0 20 20');
            svg.setAttribute('width', '18');
            svg.setAttribute('height', '18');
            svg.setAttribute('aria-hidden', 'true');
            appendRing(10, 10, 8.1, pct, primary.window, 'acp-quota-ring-outer');
            appendRing(10, 10, 4.4, secPct, secondary.window, 'acp-quota-ring-inner');
        } else {
            svg.setAttribute('viewBox', '0 0 16 16');
            svg.setAttribute('width', '15');
            svg.setAttribute('height', '15');
            svg.setAttribute('aria-hidden', 'true');
            appendRing(8, 8, 6, pct, primary.window, '');
        }
        host.replaceChildren(svg);
    }

    _renderSubscriptionQuota(summary) {
        const el = this.quotaSection;
        if (!el) return;
        if (!summary) {
            el.hidden = true;
            el.replaceChildren();
            return;
        }
        el.hidden = false;
        const head = this._node('div', 'acp-quota-head');
        const left = this._node('div', 'acp-quota-head-left');
        left.appendChild(this._node('span', 'acp-quota-title', this._tr('acp_quota_title', 'Subscription quota')));
        if (summary.plan) {
            left.appendChild(this._node('span', 'acp-quota-plan', summary.plan));
        }
        const headRight = this._node('div', 'acp-quota-head-right');
        const updatedText = this._quotaRefreshing
            ? this._tr('acp_quota_refreshing', 'Refreshing…')
            : this._formatQuotaUpdatedAt(summary.updatedAtMs);
        if (updatedText) {
            const updEl = this._node('span', 'acp-quota-updated', updatedText);
            if (summary.updatedAtMs) {
                const exact = this._formatShortLocalTime(summary.updatedAtMs);
                if (exact) updEl.title = exact;
            }
            headRight.appendChild(updEl);
        }
        const refreshBtn = this._node('button', 'acp-quota-refresh-btn' + (this._quotaRefreshing ? ' is-spinning' : ''), '↻');
        refreshBtn.type = 'button';
        refreshBtn.disabled = this._quotaRefreshing;
        refreshBtn.title = this._quotaRefreshing
            ? this._tr('acp_quota_refreshing', 'Refreshing…')
            : this._tr('acp_quota_refresh', 'Refresh quota');
        refreshBtn.setAttribute('aria-label', refreshBtn.title);
        refreshBtn.addEventListener('click', (ev) => {
            ev.stopPropagation();
            if (this._quotaRefreshing) return;
            this._quotaRefreshing = true;
            clearTimeout(this._quotaRefreshTimer);
            this._quotaRefreshTimer = setTimeout(() => {
                this._quotaRefreshing = false;
                this._quotaRefreshTimer = null;
                this._footerState = null;
                this._renderComposerFooter();
            }, 25_000);
            this._footerState = null;
            this._renderComposerFooter();
            void this.sendCommand?.({ op: 'refresh_quota', force: true });
        });
        headRight.appendChild(refreshBtn);
        head.append(left, headRight);

        const list = this._node('div', 'acp-quota-groups');
        const showGroupNames = summary.groups.length > 1;
        for (const group of summary.groups) {
            const gEl = this._node('div', 'acp-quota-group' + (group === summary.activeGroup ? ' is-active-group' : ''));
            if (showGroupNames) {
                gEl.appendChild(this._node('div', 'acp-quota-group-name', group.name));
            }
            for (const win of group.windows) {
                const pct = Math.max(0, Math.min(100, Math.round(win.remaining_pct)));
                const level = pct <= 10 ? ' is-danger' : pct <= 25 ? ' is-warn' : '';
                const row = this._node('div', 'acp-quota-row');
                const meta = this._node('div', 'acp-quota-row-head');
                const label = this._node('span', 'acp-quota-win-label', this._quotaWindowLabel(win.window));
                const right = this._node('span', 'acp-quota-win-right');
                const resetText = this._formatQuotaReset(win);
                if (resetText) right.appendChild(this._node('span', 'acp-quota-reset', resetText));
                right.appendChild(this._node('span', 'acp-quota-pct' + level, `${pct}%`));
                meta.append(label, right);
                const track = this._node('div', 'acp-quota-track');
                const isSecondaryBar = Boolean(summary.secondaryWindow) && win === summary.secondaryWindow;
                const fill = this._node('div', 'acp-quota-fill' + (isSecondaryBar ? ' is-secondary' : '') + level);
                fill.style.width = `${pct}%`;
                track.appendChild(fill);
                row.append(meta, track);
                gEl.appendChild(row);
            }
            list.appendChild(gEl);
        }
        const children = [head, list];
        const banked = Array.isArray(summary.bankedResets) ? summary.bankedResets : [];
        const normAgent = String(summary.agentId || this.agentId || '').toLowerCase();
        const isAntigravity = normAgent === 'antigravity';
        const isCodex = normAgent === 'codex';
        const isClaude = normAgent === 'claude' || normAgent === 'claude-code';
        if (banked.length > 0 || isAntigravity || isCodex || isClaude) {
            const totalBanked = banked.reduce((acc, r) => acc + Math.max(0, Number(r?.remaining_count) || 0), 0);
            const bankedBox = this._node('div', 'acp-quota-banked');
            const bankedHead = this._node('div', 'acp-quota-banked-head');
            bankedHead.appendChild(this._node('span', 'acp-quota-banked-title', this._tr('acp_quota_banked_resets_title', 'Banked Resets')));
            bankedHead.appendChild(this._node(
                'span',
                'acp-quota-banked-count' + (totalBanked > 0 ? ' has-count' : ''),
                totalBanked > 0
                    ? this._tr('acp_quota_banked_resets_count', '{n} available', { n: totalBanked })
                    : this._tr('acp_quota_banked_resets_none', '0 available'),
            ));
            bankedBox.appendChild(bankedHead);
            if (banked.length > 0) {
                const hintBox = this._node('div', 'acp-quota-banked-hint');
                hintBox.hidden = true;
                const cliCmd = isClaude ? 'claude' : 'agy';
                const cliSessionName = isClaude ? 'Claude Limit Reset' : 'Antigravity Usage';
                const hintMsg = isClaude
                    ? this._tr('acp_quota_banked_reset_claude_cli_hint', 'Claude banked resets are redeemed in the official Claude Code CLI. Open a terminal running `claude` and enter `/limit-reset`.')
                    : this._tr('acp_quota_banked_reset_cli_hint', 'agy CLI currently supports claiming banked resets only in its interactive /usage view. Run `agy` in a terminal on this device and enter `/usage`.');
                const hintText = this._node('div', 'acp-quota-banked-hint-text', hintMsg);
                const hintActions = this._node('div', 'acp-quota-banked-hint-actions');
                if (this.openResetTerminal) {
                    const launchLabel = isClaude
                        ? this._tr('acp_quota_banked_reset_open_claude_term', 'Open `claude` terminal')
                        : this._tr('acp_quota_banked_reset_open_agy_term', 'Open `agy` terminal');
                    const openTermBtn = this._node('button', 'acp-quota-banked-use-btn is-primary acp-quota-banked-open-term-btn', launchLabel);
                    openTermBtn.type = 'button';
                    openTermBtn.addEventListener('click', (ev) => {
                        ev.stopPropagation();
                        this._closePopup();
                        void this.openResetTerminal({
                            agentId: isClaude ? 'claude' : 'antigravity',
                            command: cliCmd,
                            sessionName: cliSessionName,
                        });
                    });
                    hintActions.appendChild(openTermBtn);
                }
                const copyLabel = isClaude
                    ? this._tr('acp_quota_banked_reset_copy_claude_cmd', 'Copy `claude`')
                    : this._tr('acp_quota_banked_reset_copy_cmd', 'Copy `agy`');
                const hintCopyBtn = this._node('button', 'acp-quota-banked-copy-btn', copyLabel);
                hintCopyBtn.type = 'button';
                hintCopyBtn.addEventListener('click', (ev) => {
                    ev.stopPropagation();
                    void this._copyWithFeedback(cliCmd, hintCopyBtn);
                });
                hintActions.appendChild(hintCopyBtn);
                hintBox.append(hintText, hintActions);

                let pendingConfirmResetId = null;
                const confirmBox = this._node('div', 'acp-quota-banked-confirm');
                confirmBox.hidden = true;
                const confirmText = this._node('div', 'acp-quota-banked-hint-text',
                    this._tr('acp_quota_banked_reset_confirm_msg', 'Consume 1 banked reset to clear eligible rate-limit windows now?'));
                const confirmActions = this._node('div', 'acp-quota-banked-confirm-actions');
                const confirmCancelBtn = this._node('button', 'acp-quota-banked-copy-btn',
                    this._tr('cancel', 'Cancel'));
                confirmCancelBtn.type = 'button';
                confirmCancelBtn.addEventListener('click', (ev) => {
                    ev.stopPropagation();
                    pendingConfirmResetId = null;
                    confirmBox.hidden = true;
                });
                const confirmOkBtn = this._node('button', 'acp-quota-banked-use-btn is-primary',
                    this._tr('acp_quota_banked_reset_confirm_ok', 'Confirm Reset'));
                confirmOkBtn.type = 'button';
                confirmOkBtn.addEventListener('click', (ev) => {
                    ev.stopPropagation();
                    if (this._bankedResetBusy) return;
                    this._bankedResetBusy = true;
                    this._bankedResetFeedback = null;
                    confirmBox.hidden = true;
                    const rid = pendingConfirmResetId || undefined;
                    pendingConfirmResetId = null;
                    this._footerState = null;
                    this._renderComposerFooter();
                    void this.sendCommand(rid
                        ? { op: 'consume_banked_reset', reset_id: rid }
                        : { op: 'consume_banked_reset' });
                });
                confirmActions.append(confirmCancelBtn, confirmOkBtn);
                confirmBox.append(confirmText, confirmActions);

                for (const item of banked) {
                    const row = this._node('div', 'acp-quota-banked-item');
                    const info = this._node('div', 'acp-quota-banked-info');
                    const name = item.display_label || item.reset_id || this._tr('acp_quota_banked_resets_title', 'Banked Resets');
                    const cnt = Math.max(0, Number(item.remaining_count) || 0);
                    info.appendChild(this._node('span', 'acp-quota-banked-label', `${name}${cnt > 0 ? ` ×${cnt}` : ''}`));
                    const expMsRaw = typeof item.expire_time_ms === 'number' && Number.isFinite(item.expire_time_ms)
                        ? item.expire_time_ms
                        : (item.expire_time ? Date.parse(item.expire_time) : NaN);
                    const formatIneligibleReason = (raw) => {
                        const r = String(raw || '').trim();
                        if (!r) return '';
                        if (r === 'not_limited') return this._tr('acp_quota_banked_reset_needs_limit', 'Available once a limit is reached');
                        if (r === 'paused') return this._tr('acp_quota_banked_reset_paused', 'Currently paused');
                        return r;
                    };
                    const reasonText = !item.claimable ? formatIneligibleReason(item.ineligible_reason) : '';
                    const metaParts = [];
                    if (Number.isFinite(expMsRaw)) {
                        const expStr = this._formatShortLocalTime(expMsRaw);
                        metaParts.push(this._tr('acp_quota_banked_reset_expires', 'Expires {at}', { at: expStr }));
                    } else if (item.expire_time) {
                        metaParts.push(this._tr('acp_quota_banked_reset_expires', 'Expires {at}', { at: item.expire_time }));
                    }
                    if (reasonText) {
                        metaParts.push(reasonText);
                    }
                    if (metaParts.length > 0) {
                        info.appendChild(this._node('span', 'acp-quota-banked-exp', metaParts.join(' · ')));
                    }
                    const canDirect = Boolean(item.direct_consume || isCodex);
                    const useBtn = this._node('button', 'acp-quota-banked-use-btn',
                        this._bankedResetBusy && canDirect
                            ? this._tr('acp_quota_banked_reset_using', 'Resetting…')
                            : this._tr('acp_quota_banked_reset_use', 'Use Reset'));
                    useBtn.type = 'button';
                    useBtn.dataset.resetId = item.reset_id || '';
                    if (!item.claimable || cnt <= 0 || (this._bankedResetBusy && canDirect)) {
                        useBtn.disabled = true;
                        if (reasonText || item.ineligible_reason) useBtn.title = reasonText || item.ineligible_reason;
                    } else {
                        useBtn.addEventListener('click', (ev) => {
                            ev.stopPropagation();
                            if (canDirect) {
                                hintBox.hidden = true;
                                pendingConfirmResetId = item.reset_id || '';
                                confirmBox.hidden = !confirmBox.hidden;
                            } else {
                                confirmBox.hidden = true;
                                hintBox.hidden = !hintBox.hidden;
                            }
                        });
                    }
                    row.append(info, useBtn);
                    bankedBox.appendChild(row);
                }
                bankedBox.append(confirmBox, hintBox);
            }
            if (this._bankedResetFeedback?.text) {
                const fb = this._node(
                    'div',
                    'acp-quota-banked-feedback ' + (this._bankedResetFeedback.ok ? 'is-ok' : 'is-err'),
                    this._bankedResetFeedback.text,
                );
                bankedBox.appendChild(fb);
            }
            children.push(bankedBox);
        }
        el.replaceChildren(...children);
    }

    _renderContextMeter({ tokens, total, used, size, estimated, pct, level }) {
        const meter = this.contextMeter;
        const row = (key, value) => {
            const item = this._node('div', 'acp-ctx-meter-row');
            item.append(this._node('span', '', key), this._node('span', 'acp-ctx-meter-val', value));
            return item;
        };
        const fmt = n => typeof n === 'number' ? formatTokenCount(n) : '—';
        const title = this._tr('acp_ctx_window', 'Context window')
            + (estimated ? ` (${this._tr('acp_ctx_window_est', 'est.')})` : '');
        const value = used !== null || size ? `${fmt(used)} / ${fmt(size)}` : '—';
        if (this._usesAntigravityRoute() && used === null) {
            const info = this._node('details', 'acp-ctx-limit');
            const summary = this._node('summary', '');
            summary.append(this._node('span', '', size ? this._tr('acp_ctx_limit', 'Context limit') : title));
            if (size) summary.append(this._node('strong', '', fmt(size)));
            summary.append(this._node('span', 'acp-ctx-unreported', this._tr('acp_ctx_unreported', 'Usage unavailable')));
            const help = this._node('span', 'acp-ctx-help', '?');
            help.setAttribute('aria-hidden', 'true');
            summary.append(help);
            info.open = !!meter.querySelector('.acp-ctx-limit[open]');
            info.append(summary, this._node('div', 'acp-ctx-empty-note',
                this._tr('acp_ctx_provider_unavailable', 'The provider has not reported context usage.')));
            meter.replaceChildren(info);
            return;
        }
        const track = this._node('div', 'acp-ctx-track');
        const fill = this._node('div', 'acp-ctx-fill' + level);
        fill.style.width = `${pct ?? 0}%`;
        track.appendChild(fill);
        meter.replaceChildren(row(title, value + (pct !== null ? ` (${pct}%)` : '')), track);

        const input = tokens('input_tokens');
        const read = tokens('cached_read_tokens');
        const output = tokens('output_tokens');
        const write = tokens('cached_write_tokens');
        const thought = tokens('thought_tokens');
        if ([total, input, read, output, write, thought].some(n => typeof n === 'number')) {
            const grid = this._node('div', 'acp-ctx-breakdown-grid');
            const stat = (key, count, suffix) => {
                const cell = this._node('div', 'acp-ctx-stat');
                const number = this._node('span', 'acp-ctx-stat-v', fmt(count));
                if (suffix) number.appendChild(this._node('span', 'acp-ctx-stat-sub', suffix));
                cell.append(this._node('span', 'acp-ctx-stat-k', key), number);
                grid.appendChild(cell);
            };
            const ratio = typeof read === 'number' && typeof input === 'number' && input + read > 0
                ? ` ${Math.round(read / (input + read) * 100)}%` : '';
            stat(this._tr('acp_ctx_total', 'Total tokens'), total);
            stat(this._tr('acp_ctx_input', 'Input'), input);
            stat(this._tr('acp_ctx_cache_read', 'Cache read'), read, ratio);
            stat(this._tr('acp_ctx_output', 'Output'), output);
            if (write > 0) stat(this._tr('acp_ctx_cache_write', 'Cache write'), write);
            if (thought > 0) stat(this._tr('acp_ctx_thought', 'Reasoning'), thought);
            meter.appendChild(grid);
        } else {
            meter.appendChild(this._node('div', 'acp-ctx-empty-note',
                this._tr('acp_ctx_no_data', 'Waiting for agent token usage report…')));
        }
        const cost = this.usage?.cost;
        const amount = typeof cost === 'number' ? cost : cost?.amount;
        if (typeof amount === 'number') {
            const cur = cost.currency || 'USD';
            const text = cur === 'USD' ? `$${amount.toFixed(4)}` : `${amount.toFixed(4)} ${cur}`;
            meter.appendChild(row(this._tr('acp_ctx_cost', 'Estimated cost'), text));
        }
    }

    _thoughtLevelLabel(value, rawName) {
        const key = String(value || '').trim().toLowerCase();
        const raw = String(rawName || '').trim();
        const rawLower = raw.toLowerCase();
        const generic = !raw || rawLower === key || rawLower === 'off' || rawLower === 'none'
            || rawLower === 'minimal' || rawLower === 'low' || rawLower === 'medium'
            || rawLower === 'high' || rawLower === 'xhigh' || rawLower === 'extra high'
            || rawLower === 'extra' || rawLower === 'max';
        if (!generic) return raw;
        const map = {
            default: ['acp_model_default', 'Default'],
            off: ['acp_thought_level_off', 'Off'],
            none: ['acp_thought_level_off', 'Off'],
            minimal: ['acp_thought_level_minimal', 'Minimal'],
            low: ['acp_thought_level_low', 'Low'],
            medium: ['acp_thought_level_medium', 'Medium'],
            high: ['acp_thought_level_high', 'High'],
            xhigh: ['acp_thought_level_xhigh', 'Extra high'],
            max: ['acp_thought_level_max', 'Max'],
        };
        const entry = map[key];
        return entry ? this._tr(entry[0], entry[1]) : (raw || String(value || ''));
    }

    _skippedLegacyAdapterSessions() {
        const g = typeof window !== 'undefined' ? window : globalThis;
        if (!(g.__omtSkippedLegacyAdapterSessions instanceof Set)) {
            g.__omtSkippedLegacyAdapterSessions = new Set();
        }
        return g.__omtSkippedLegacyAdapterSessions;
    }

    _syncLegacyAdapterFromReady(ev) {
        if (ev?.legacy_adapter && typeof ev.legacy_adapter === 'object') {
            this._updateLegacyAdapterBanner(ev.legacy_adapter);
            return;
        }
        const agentId = String(ev?.agent_id || this.agentId || '').trim().toLowerCase();
        const name = String(ev?.agent_name || this.agentName || '').trim().toLowerCase();
        const ver = String(ev?.agent_version || this.agentVersion || '').trim();
        if (agentId === 'claude') {
            if (name.includes('claude-code-acp') || /^0\.16\./.test(ver)) {
                this._updateLegacyAdapterBanner({
                    agent_id: 'claude',
                    legacy_package: '@zed-industries/claude-code-acp',
                    recommended_package: '@agentclientprotocol/claude-agent-acp',
                    agent_version: ver,
                });
                return;
            }
            if (name.includes('claude-agent-acp') || (ver && !/^0\.16\./.test(ver))) {
                this._updateLegacyAdapterBanner(null);
            }
            return;
        }
        if (agentId === 'codex') {
            const major = Number((ver.match(/^v?(\d+)\./) || [])[1]);
            if (Number.isFinite(major) && major < 2) {
                this._updateLegacyAdapterBanner({
                    agent_id: 'codex',
                    legacy_package: '@agentclientprotocol/codex-acp',
                    recommended_package: '@agentclientprotocol/codex-acp',
                    agent_version: ver,
                });
                return;
            }
            if (Number.isFinite(major) && major >= 2) {
                this._updateLegacyAdapterBanner(null);
            }
            return;
        }
        if (agentId === 'pi') {
            const m = ver.match(/^v?(\d+)\.(\d+)\.(\d+)/);
            const oldPi = m && (Number(m[1]) === 0 && (Number(m[2]) < 1 || (Number(m[2]) === 1 && Number(m[3]) < 9)));
            if (name === 'pi-acp' || oldPi) {
                this._updateLegacyAdapterBanner({
                    agent_id: 'pi',
                    legacy_package: name === 'pi-acp' ? 'pi-acp' : '@openma/pi-acp',
                    recommended_package: '@openma/pi-acp',
                    agent_version: ver,
                });
                return;
            }
            if (ver && !oldPi && name !== 'pi-acp') {
                this._updateLegacyAdapterBanner(null);
            }
            return;
        }
        this._updateLegacyAdapterBanner(null);
    }

    _npmMirrorPresets() {
        return [
            {
                id: 'official',
                label: this._tr('acp_install_mirror_official', 'Official npm'),
                region: this._tr('acp_install_mirror_region_global', 'Global default'),
                url: 'https://registry.npmjs.org',
            },
            {
                id: 'npmmirror',
                label: this._tr('acp_install_mirror_npmmirror', 'npmmirror (Aliyun)'),
                region: this._tr('acp_install_mirror_region_cn', 'China mainland'),
                url: 'https://registry.npmmirror.com',
            },
            {
                id: 'tencent',
                label: this._tr('acp_install_mirror_tencent', 'Tencent Cloud'),
                region: this._tr('acp_install_mirror_region_cn', 'China mainland'),
                url: 'https://mirrors.cloud.tencent.com/npm/',
            },
            {
                id: 'huawei',
                label: this._tr('acp_install_mirror_huawei', 'Huawei Cloud'),
                region: this._tr('acp_install_mirror_region_cn', 'China mainland'),
                url: 'https://repo.huaweicloud.com/repository/npm/',
            },
        ];
    }

    _validateNpmRegistryUrl(raw) {
        const clean = String(raw || '').trim();
        if (!clean) return { ok: true, url: '' };
        if (clean.length > 256) return { ok: false, url: '' };
        if (!/^https?:\/\/[^\s@?#]+$/i.test(clean)) return { ok: false, url: '' };
        try {
            const parsed = new URL(clean);
            if (!parsed.hostname || parsed.username || parsed.password || parsed.search || parsed.hash) {
                return { ok: false, url: '' };
            }
            if (/^registry\.npmjs\.org$/i.test(parsed.hostname)) {
                return { ok: true, url: '' };
            }
            return { ok: true, url: clean.replace(/\/+$/, '') };
        } catch (_) {
            return { ok: false, url: '' };
        }
    }

    _createInlineNpmMirrorPicker({ confirmLabel, onConfirm, onCancel } = {}) {
        const presets = this._npmMirrorPresets();
        let saved = '';
        try {
            saved = String(localStorage.getItem('omt_acp_install_npm_registry') || '').trim();
        } catch (_) {}
        const initialUrl = saved || 'https://registry.npmmirror.com';

        const wrap = this._node('div', 'omt-npm-mirror-picker');
        const header = this._node('div', 'omt-npm-mirror-header', this._tr('acp_install_npm_mirror', 'Registry mirror'));
        const chips = this._node('div', 'acp-install-mirror-candidates');
        chips.setAttribute('role', 'listbox');
        chips.setAttribute('aria-label', this._tr('acp_install_mirror_candidates_label', 'Registry mirrors'));

        const row = this._node('div', 'acp-install-mirror-row');
        const input = document.createElement('input');
        input.type = 'url';
        input.className = 'acp-install-mirror-input';
        input.autocomplete = 'off';
        input.spellcheck = false;
        input.value = initialUrl;
        input.placeholder = this._tr('acp_install_mirror_placeholder', 'Custom npm registry URL (e.g. https://registry.npmmirror.com)');
        input.setAttribute('aria-label', this._tr('acp_install_mirror_custom_label', 'Custom registry URL'));

        const errEl = this._node('div', 'omt-npm-mirror-error');
        errEl.hidden = true;

        const norm = (u) => String(u || '').trim().replace(/\/+$/, '').toLowerCase();
        const chipBtns = presets.map((item) => {
            const btn = document.createElement('button');
            btn.type = 'button';
            btn.className = 'acp-install-mirror-chip';
            btn.dataset.mirrorUrl = item.url;
            btn.setAttribute('role', 'option');
            const nameSpan = this._node('span', '', item.label);
            const regionSpan = this._node('span', 'omt-npm-mirror-region', item.region);
            btn.append(nameSpan, regionSpan);
            btn.addEventListener('click', () => {
                input.value = item.url;
                errEl.hidden = true;
                syncActive();
                input.focus();
            });
            chips.appendChild(btn);
            return btn;
        });

        const syncActive = () => {
            const cur = norm(input.value);
            for (const btn of chipBtns) {
                const active = norm(btn.dataset.mirrorUrl) === cur;
                btn.classList.toggle('is-active', active);
                btn.setAttribute('aria-selected', String(active));
            }
        };
        syncActive();
        input.addEventListener('input', () => {
            errEl.hidden = true;
            syncActive();
        });

        const submit = () => {
            const check = this._validateNpmRegistryUrl(input.value);
            if (!check.ok) {
                errEl.textContent = this._tr(
                    'acp_install_mirror_invalid',
                    'Please enter a valid https:// or http:// registry URL without credentials or query parameters.',
                );
                errEl.hidden = false;
                input.focus();
                return;
            }
            const persisted = check.url || 'https://registry.npmjs.org';
            try {
                localStorage.setItem('omt_acp_install_npm_registry', persisted);
                localStorage.setItem('omt_acp_install_npmmirror', check.url ? '1' : '0');
            } catch (_) {}
            onConfirm?.(check.url);
        };

        input.addEventListener('keydown', (ev) => {
            if (ev.key === 'Enter' && !ev.isComposing) {
                ev.preventDefault();
                submit();
            }
        });

        const applyBtn = this._node('button', 'acp-restart-btn primary', confirmLabel || this._tr('acp_legacy_adapter_upgrade_with_mirror', 'Upgrade with selected mirror'));
        applyBtn.type = 'button';
        applyBtn.addEventListener('click', submit);
        row.append(input, applyBtn);
        if (typeof onCancel === 'function') {
            const cancelBtn = this._node('button', 'acp-restart-btn', this._tr('cancel', 'Cancel'));
            cancelBtn.type = 'button';
            cancelBtn.addEventListener('click', onCancel);
            row.append(cancelBtn);
        }

        wrap.append(header, chips, row, errEl);
        return { el: wrap, input };
    }

    setLegacyAdapterUpgradeState(state) {
        if (!this.legacyAdapterBar) return;
        const sid = String(this.session?.id || '');
        if (state === 'running') {
            this._legacyUpgradeRunning = true;
            this.legacyAdapterBar.hidden = true;
            return;
        }
        if (state === 'succeeded') {
            this._legacyUpgradeRunning = false;
            this._legacyAdapterInfo = null;
            if (sid) this._skippedLegacyAdapterSessions().add(sid);
            this.legacyAdapterBar.hidden = true;
            this.legacyAdapterBar.replaceChildren();
            return;
        }
        if (state === 'dismissed_incomplete') {
            this._legacyUpgradeRunning = false;
            if (this._legacyAdapterInfo && !this.isFrozen() && !(sid && this._skippedLegacyAdapterSessions().has(sid))) {
                this._updateLegacyAdapterBanner(this._legacyAdapterInfo);
            }
        }
    }

    restartAdapter() {
        if (this._destroyed || this.isFrozen() || this._adapterRestarting) return false;
        this._adapterRestarting = true;
        if (this._legacyAdapterInfo) {
            this._updateLegacyAdapterBanner(this._legacyAdapterInfo);
        }
        return this.sendCommand({ op: 'restart_adapter' });
    }

    _updateLegacyAdapterBanner(info) {
        this._legacyAdapterInfo = info && typeof info === 'object' ? info : null;
        if (!this.legacyAdapterBar) return;
        const sid = String(this.session?.id || '');
        if (!this._legacyAdapterInfo || this._legacyUpgradeRunning || this.isFrozen() || (sid && this._skippedLegacyAdapterSessions().has(sid))) {
            this.legacyAdapterBar.hidden = true;
            this.legacyAdapterBar.replaceChildren();
            return;
        }
        const pkg = String(this._legacyAdapterInfo.legacy_package || '@zed-industries/claude-code-acp');
        const ver = String(this._legacyAdapterInfo.agent_version || '').trim();
        const pkgDisplay = ver ? `${pkg}@${ver}` : pkg;
        const recommended = String(this._legacyAdapterInfo.recommended_package || '@agentclientprotocol/claude-agent-acp');
        const installedReady = this._legacyAdapterInfo.installed_ready === true;
        const agentLabel = this.agentId === 'codex'
            ? 'Codex'
            : (this.agentId === 'pi' ? 'Pi' : 'Claude');
        this.legacyAdapterBar.replaceChildren();
        const msg = this._node('span', 'acp-legacy-adapter-text', installedReady
            ? this._tr(
                'acp_legacy_adapter_installed_banner',
                'Updated {agent} ACP adapter ({recommended}) is already installed, while this session is still running the old process ({pkg}). Restart this session to switch over.',
                { agent: agentLabel, pkg: pkgDisplay, recommended },
            )
            : this._tr(
                'acp_legacy_adapter_banner',
                'Outdated {agent} ACP adapter ({pkg}) detected. Upgrade to {recommended} for fuller native capabilities (quota tracking, rewind, async tasks, and live subagents).',
                { agent: agentLabel, pkg: pkgDisplay, recommended },
            ));
        const actions = this._node('div', 'acp-legacy-adapter-actions');
        let mirrorPickerEl = null;
        if (installedReady) {
            const restartBtn = this._node(
                'button',
                'acp-restart-btn primary',
                this._adapterRestarting
                    ? this._tr('acp_adapter_restarting', 'Restarting session…')
                    : this._tr('acp_adapter_restart_now', 'Restart session to apply'),
            );
            restartBtn.type = 'button';
            restartBtn.disabled = Boolean(this._adapterRestarting);
            restartBtn.addEventListener('click', () => {
                if (this._destroyed || this.isFrozen() || this._adapterRestarting) return;
                void this.restartAdapter();
            });
            actions.append(restartBtn);
        } else if (typeof this.installAdapter === 'function') {
            const upgradeBtn = this._node('button', 'acp-restart-btn primary', this._tr('acp_legacy_adapter_upgrade', 'Upgrade adapter'));
            upgradeBtn.type = 'button';
            upgradeBtn.addEventListener('click', () => {
                if (this._destroyed || this.isFrozen()) return;
                void this.installAdapter({ useMirror: false, registry: '', fromLegacyBanner: true });
            });
            const mirrorBtn = this._node('button', 'acp-restart-btn', this._tr('acp_legacy_adapter_upgrade_mirror', 'Upgrade via mirror…'));
            mirrorBtn.type = 'button';
            mirrorBtn.setAttribute('aria-expanded', 'false');
            mirrorBtn.addEventListener('click', () => {
                if (this._destroyed || this.isFrozen()) return;
                if (mirrorPickerEl) {
                    mirrorPickerEl.remove();
                    mirrorPickerEl = null;
                    mirrorBtn.setAttribute('aria-expanded', 'false');
                    return;
                }
                const picker = this._createInlineNpmMirrorPicker({
                    confirmLabel: this._tr('acp_legacy_adapter_upgrade_with_mirror', 'Upgrade with selected mirror'),
                    onConfirm: (registry) => {
                        if (this._destroyed || this.isFrozen()) return;
                        void this.installAdapter({ useMirror: Boolean(registry), registry, fromLegacyBanner: true });
                    },
                    onCancel: () => {
                        mirrorPickerEl?.remove();
                        mirrorPickerEl = null;
                        mirrorBtn.setAttribute('aria-expanded', 'false');
                    },
                });
                mirrorPickerEl = picker.el;
                this.legacyAdapterBar.appendChild(mirrorPickerEl);
                mirrorBtn.setAttribute('aria-expanded', 'true');
                picker.input.focus();
            });
            actions.append(upgradeBtn, mirrorBtn);
        }
        const skipBtn = this._node('button', 'acp-restart-btn acp-legacy-adapter-skip', this._tr('acp_legacy_adapter_skip', 'Skip for now'));
        skipBtn.type = 'button';
        skipBtn.addEventListener('click', () => {
            if (sid) this._skippedLegacyAdapterSessions().add(sid);
            this.legacyAdapterBar.hidden = true;
            this.legacyAdapterBar.replaceChildren();
        });
        actions.append(skipBtn);
        this.legacyAdapterBar.append(msg, actions);
        this.legacyAdapterBar.hidden = false;
    }

    _getThoughtLevelSummary() {
        if (this._usesAntigravityRoute()) return null;
        const thought = (this.configOptions || []).find(
            o => o && (o.category === 'thought_level' || o.id === 'thought_level') && Array.isArray(o.options),
        );
        if (!thought) return null;
        const options = [];
        for (const item of thought.options) {
            const grouped = Array.isArray(item?.options);
            const group = grouped && (item.name || item.group);
            for (const opt of grouped ? item.options : [item]) {
                const value = String(opt?.value ?? opt?.id ?? '');
                if (!value) continue;
                const rawLabel = String(opt?.name || opt?.label || value);
                const label = this._thoughtLevelLabel(value, rawLabel);
                options.push({ value, rawName: rawLabel, name: group ? `${group} / ${label}` : label });
            }
        }
        if (!options.length) return null;
        const currentRaw = String(thought.currentValue ?? thought.current_value ?? thought.value ?? '').trim();
        const exact = options.find(o => o.value === currentRaw);
        const ci = exact || (currentRaw
            ? options.find(o => o.value.toLowerCase() === currentRaw.toLowerCase()
                || o.rawName.toLowerCase() === currentRaw.toLowerCase()
                || o.name.toLowerCase() === currentRaw.toLowerCase())
            : null);
        const rawTitle = String(thought.name || '').trim();
        const normalizedTitle = rawTitle.toLowerCase();
        const isGenericTitle = !rawTitle || normalizedTitle === 'thinking'
            || normalizedTitle === 'thinking level' || normalizedTitle === 'thought level'
            || normalizedTitle === 'reasoning' || normalizedTitle === 'reasoning effort'
            || normalizedTitle === 'effort';
        return {
            id: String(thought.id || 'thought_level'),
            name: isGenericTitle ? this._tr('acp_thinking_level', 'Thinking level') : rawTitle,
            current: ci ? ci.value : currentRaw,
            currentLabel: ci ? ci.name : this._thoughtLevelLabel(currentRaw, currentRaw),
            options,
        };
    }

    _getSpeedConfigOptions() {
        const out = [];
        for (const opt of this.configOptions || []) {
            if (!opt || typeof opt !== 'object') continue;
            const id = String(opt.id || '').trim();
            const cat = String(opt.category || '').trim().toLowerCase();
            const idLow = id.toLowerCase();
            if (cat !== 'speed' && idLow !== 'fast-mode' && idLow !== 'fast' && idLow !== 'ultrafast-mode') continue;
            const rawVal = opt.currentValue ?? opt.current_value ?? opt.value;
            const isBoolean = String(opt.type || '').toLowerCase() === 'boolean' || typeof rawVal === 'boolean';
            const enabled = typeof rawVal === 'boolean'
                ? rawVal
                : ['on', 'true', 'fast', 'ultrafast'].includes(String(rawVal || '').trim().toLowerCase());
            const isUltra = idLow === 'ultrafast-mode' || rawVal === 'ultrafast';
            const values = Array.isArray(opt.options) ? opt.options.map(choice => choice?.value ?? choice) : null;
            const tier = isUltra ? 'ultrafast' : 'fast';
            const onValue = isBoolean ? true : values
                ? [tier, 'on', 'true'].find(key => values.includes(key)) : 'on';
            const offValue = isBoolean ? false : values
                ? ['off', 'false'].find(key => values.includes(key)) : 'off';
            if (onValue == null || offValue == null) continue;
            const name = isUltra
                ? this._tr('acp_ultrafast_mode', 'Ultrafast mode')
                : ((idLow === 'fast-mode' || idLow === 'fast')
                    ? this._tr('acp_fast_mode', 'Fast mode')
                    : String(opt.name || id));
            const shortName = isUltra
                ? this._tr('acp_ultrafast_short', 'Ultrafast')
                : this._tr('acp_fast_short', 'Fast');
            const description = String(opt.description || '').trim()
                || ((idLow === 'fast-mode' || idLow === 'fast')
                    ? this._tr('acp_fast_mode_desc', '1.5x speed, increased usage')
                    : '');
            out.push({
                id: id || 'fast-mode',
                name,
                shortName,
                description,
                enabled,
                onValue,
                offValue,
            });
        }
        return out;
    }

    _toggleSpeedConfigOption(opt, forceEnable = null) {
        if (!opt || !opt.id) return;
        const nextEnabled = forceEnable === null ? !opt.enabled : Boolean(forceEnable);
        const nextValue = nextEnabled ? opt.onValue : opt.offValue;
        if (nextValue == null) return;
        this.sendCommand({ op: 'set_config', config_id: opt.id, value: nextValue });
    }

    _getWorkflowToggleConfigOptions() {
        const out = [];
        for (const opt of this.configOptions || []) {
            if (!opt || typeof opt !== 'object') continue;
            const id = String(opt.id || '').trim();
            if (id.toLowerCase() !== 'ultracode') continue;
            const rawVal = opt.currentValue ?? opt.current_value ?? opt.value;
            const isBoolean = String(opt.type || '').toLowerCase() === 'boolean' || typeof rawVal === 'boolean';
            const enabled = typeof rawVal === 'boolean'
                ? rawVal
                : ['on', 'true'].includes(String(rawVal || '').trim().toLowerCase());
            const values = Array.isArray(opt.options) ? opt.options.map(choice => choice?.value ?? choice) : null;
            const onValue = isBoolean ? true : values ? ['on', 'true'].find(key => values.includes(key)) : 'on';
            const offValue = isBoolean ? false : values ? ['off', 'false'].find(key => values.includes(key)) : 'off';
            if (onValue == null || offValue == null) continue;
            out.push({
                id,
                name: this._tr('acp_ultracode_mode', 'Ultracode'),
                shortName: 'Ultracode',
                description: this._tr('acp_ultracode_mode_desc', 'Dynamic workflows on every task, at any effort level'),
                enabled,
                onValue,
                offValue,
            });
        }
        return out;
    }

    _onQuickFastModeClick() {
        const opts = this._getSpeedConfigOptions();
        if (!opts.length) return;
        const active = opts.find(o => o.enabled);
        const target = active || opts.find(o => o.id === 'fast-mode' || o.id === 'fast') || opts[0];
        this._toggleSpeedConfigOption(target, null);
    }

    _setOptimisticConfigOption(configId, value) {
        if (!Array.isArray(this.configOptions) || !configId) return;
        this.configOptions = this.configOptions.map((opt) => {
            if (!opt || String(opt.id || opt.category || '') !== configId) return opt;
            return { ...opt, currentValue: value, current_value: value };
        });
        this._footerState = null;
        this._renderComposerFooter();
    }

    _renderModelMenu(model, busy) {
        if (!this.modelMenuList) return;
        const isQoder = this.agentId === 'qoder';
        const canManualLogin = isQoder
            ? (!!this.sessionCapabilities.load && !!this.acpSessionId)
            : (['pi', 'opencode'].includes(this.agentId)
                && !this.providerId && !!this.sessionCapabilities.load && !!this.acpSessionId);
        this._providerLogin.hidden = !canManualLogin;
        const loginLabelEl = this._providerLogin.querySelector('.acp-menu-label');
        if (loginLabelEl) {
            loginLabelEl.textContent = isQoder
                ? this._tr('acp_login_account_action', 'Sign in / Switch account')
                : this._tr('acp_login_provider_action', 'Sign in to a provider');
        }
        this._providerLogin.disabled = !!this.reconnectState || busy || this.isFrozen() || this._loginActive === true;

        // Update Model submenu in place without recreating customModelInput (preserves user focus/selection).
        const currentModelLabel = model.name || model.id || this._tr('acp_model_default', 'Default');
        const modelVal = this._modelSubmenuItem?.querySelector('.acp-submenu-value');
        if (modelVal) {
            modelVal.textContent = currentModelLabel;
            modelVal.title = currentModelLabel;
        }
        this.modelOptions.replaceChildren();
        this.modelOptions.hidden = !model.options.length;
        for (const { id, name } of model.options) {
            const active = id === model.id;
            const opt = this._buildMenuOption({
                label: name,
                iconKind: 'model',
                active,
                role: 'menuitemradio',
                onSelect: () => {
                    this._closePopup();
                    if (!active) this.sendCommand({ op: 'set_model', model_id: id });
                },
            });
            opt.dataset.modelId = id;
            if (active && model.actual) opt.title = model.actual;
            this.modelOptions.appendChild(opt);
        }
        const input = this.customModelInput;
        if (input?.form) input.form.hidden = this._usesAntigravityRoute();
        if (input && input.value === input.defaultValue) {
            input.value = input.defaultValue = model.options.some(o => o.id === model.id) ? '' : (model.id || '');
        }

        // Update Thinking level submenu in place.
        const thought = this._getThoughtLevelSummary();
        this._thoughtSubmenuItem.hidden = !thought;
        this.thoughtOptions.replaceChildren();
        if (thought) {
            const thoughtLbl = this._thoughtSubmenuItem.querySelector('.acp-menu-label');
            const thoughtVal = this._thoughtSubmenuItem.querySelector('.acp-submenu-value');
            if (thoughtLbl) thoughtLbl.textContent = thought.name;
            if (thoughtVal) {
                thoughtVal.textContent = thought.currentLabel || this._tr('acp_model_default', 'Default');
                thoughtVal.title = thoughtVal.textContent;
            }
            for (const opt of thought.options) {
                const active = opt.value === thought.current;
                const btn = this._buildMenuOption({
                    label: opt.name,
                    iconKind: 'thinking',
                    active,
                    role: 'menuitemradio',
                    className: 'acp-mode-option acp-thought-option',
                    onSelect: () => {
                        this._closePopup();
                        if (!active) {
                            this._setOptimisticConfigOption(thought.id, opt.value);
                            this.sendCommand({ op: 'set_config', config_id: thought.id, value: opt.value });
                        }
                    },
                });
                btn.dataset.thoughtValue = opt.value;
                this.thoughtOptions.appendChild(btn);
            }
        } else if (this._openSubmenuKey === 'thinking') {
            this._setOpenSubmenu('');
        }

        // Update Speed / Fast mode & Ultracode toggle rows in place.
        if (this.speedMenuWrap) {
            const speedOpts = [
                ...this._getSpeedConfigOptions(),
                ...this._getWorkflowToggleConfigOptions(),
            ];
            this.speedMenuWrap.hidden = !speedOpts.length;
            this.speedMenuWrap.replaceChildren();
            for (const sp of speedOpts) {
                const row = this._node('button', 'acp-mode-option acp-speed-option' + (sp.enabled ? ' is-active' : ''));
                row.type = 'button';
                row.setAttribute('role', 'menuitemcheckbox');
                row.setAttribute('aria-checked', sp.enabled ? 'true' : 'false');
                row.dataset.speedId = sp.id;
                if (sp.description) row.title = sp.description;
                const iconSpan = this._node('span', 'acp-menu-icon');
                iconSpan.appendChild(makeMenuIconSvg(this.doc, 'speed', 14));
                const textWrap = this._node('span', 'acp-speed-option-text');
                textWrap.appendChild(this._node('span', 'acp-menu-label', sp.name));
                if (sp.description) {
                    textWrap.appendChild(this._node('span', 'acp-speed-option-desc', sp.description));
                }
                const pill = this._node(
                    'span',
                    'acp-speed-state-pill' + (sp.enabled ? ' is-on' : ''),
                    sp.enabled ? this._tr('acp_speed_on', 'On') : this._tr('acp_speed_off', 'Off'),
                );
                row.append(iconSpan, textWrap, pill);
                row.addEventListener('click', (ev) => {
                    ev.stopPropagation();
                    this._toggleSpeedConfigOption(sp, null);
                });
                this.speedMenuWrap.appendChild(row);
            }
        }

        // Update LLM Provider submenu in place.
        const providers = this.availableProviders.filter(Boolean);
        if (this.providerId && !providers.some(p => p.id === this.providerId)) {
            providers.unshift({ id: this.providerId, name: this.providerId });
        }
        const canAddProvider = Boolean(this.openAddProvider) && !this.isFrozen();
        const canEditProvider = Boolean(this.openEditProvider) && !this.isFrozen();
        this._providerSubmenuItem.hidden = !providers.length && !canAddProvider;
        this.providerOptions.replaceChildren();
        if (providers.length || canAddProvider) {
            const allProviders = [
                { id: '', name: this._tr('acp_provider_default', 'Default (device environment)') },
                ...providers,
            ];
            const activeProv = allProviders.find(p => String(p.id || '') === this.providerId) || allProviders[0];
            const provVal = this._providerSubmenuItem.querySelector('.acp-submenu-value');
            if (provVal) {
                provVal.textContent = activeProv?.name || this.providerId || this._tr('acp_provider_default', 'Default');
                provVal.title = provVal.textContent;
            }
            if (busy && providers.length) {
                this.providerOptions.appendChild(this._node('div', 'acp-provider-busy-note',
                    this._tr('acp_provider_busy_hint', 'Finish or stop the current turn before switching provider.')));
            }
            for (const prov of allProviders) {
                const id = String(prov.id || '');
                const active = this.providerId === id;
                const opt = this._buildMenuOption({
                    label: prov.name || id,
                    iconKind: 'provider',
                    active,
                    role: 'menuitemradio',
                    className: 'acp-mode-option acp-provider-opt',
                    onSelect: () => {
                        this._closePopup();
                        if (active) return;
                        if (this.agentId === 'codex' && Boolean(this.providerId) !== Boolean(id)) {
                            this.openCodexHandoff?.(this, id, prov.name || id);
                            return;
                        }
                        this.sendCommand({ op: 'set_provider', provider_id: id || null });
                    },
                });
                opt.dataset.providerId = id;
                opt.disabled = busy && !active;
                const checkEl = opt.querySelector('.acp-menu-check');
                if (prov.default_model) {
                    opt.insertBefore(this._node('span', 'acp-provider-model-hint', prov.default_model), checkEl);
                }
                if (id && canEditProvider) {
                    const row = this._node('div', 'acp-provider-row' + (active ? ' is-active' : ''));
                    const editBtn = this._node('button', 'acp-provider-edit-btn');
                    editBtn.type = 'button';
                    editBtn.dataset.providerEdit = id;
                    const editLabel = this._tr('acp_provider_edit_action', 'Edit model provider');
                    editBtn.title = editLabel;
                    editBtn.setAttribute('aria-label', `${editLabel}: ${prov.name || id}`);
                    editBtn.appendChild(makeMenuIconSvg(this.doc, 'edit', 13));
                    editBtn.addEventListener('click', (ev) => {
                        ev.stopPropagation();
                        this._closePopup();
                        this.openEditProvider?.(id);
                    });
                    row.append(opt, editBtn);
                    this.providerOptions.appendChild(row);
                } else {
                    this.providerOptions.appendChild(opt);
                }
            }
            if (canAddProvider) {
                this.providerOptions.appendChild(this._node('div', 'acp-provider-add-divider'));
                const addOpt = this._buildMenuOption({
                    label: this._tr('acp_provider_add_action', 'Add model provider…'),
                    iconKind: 'plus',
                    active: false,
                    role: 'menuitem',
                    className: 'acp-mode-option acp-provider-opt acp-provider-add-opt',
                    onSelect: () => {
                        this._closePopup();
                        this.openAddProvider?.();
                    },
                });
                addOpt.dataset.providerAdd = '1';
                this.providerOptions.appendChild(addOpt);
            }
        } else if (this._openSubmenuKey === 'provider') {
            this._setOpenSubmenu('');
        }
    }

    _renderPlanBar() {
        if (!this.planEntries || !this.planEntries.length) {
            this._planBarSig = '';
            this.planBar.hidden = true;
            return;
        }
        const sig = `${this.planExpanded ? 1 : 0}|` + this.planEntries
            .map(e => `${e.status || 'pending'}:${e.content || ''}`).join('\n');
        if (this._planBarSig === sig && !this.planBar.hidden && this.planBar.firstChild) {
            return;
        }
        this._planBarSig = sig;
        this.planBar.hidden = false;
        const doneCount = this.planEntries.filter(e => e.status === 'completed').length;
        const total = this.planEntries.length;
        this.planBar.textContent = '';

        const summaryBtn = this._node('button', 'acp-plan-summary');
        const title = this._node('span', 'acp-plan-title');
        title.textContent = this._tr('acp_plan_progress', 'Plan · {done}/{total}', { done: doneCount, total });
        const barTrack = this._node('span', 'acp-plan-track');
        const barFill = this._node('span', 'acp-plan-fill');
        barFill.style.width = `${Math.round((doneCount / Math.max(1, total)) * 100)}%`;
        barTrack.appendChild(barFill);
        const caret = this._node('span', 'acp-plan-caret', this.planExpanded ? '▾' : '▸');
        summaryBtn.append(title, barTrack, caret);
        summaryBtn.addEventListener('click', () => {
            this.planExpanded = !this.planExpanded;
            this._renderPlanBar();
        });
        this.planBar.appendChild(summaryBtn);

        if (this.planExpanded) {
            const list = this._node('ul', 'acp-plan-list');
            for (const entry of this.planEntries) {
                const li = this._node('li', `acp-plan-item status-${entry.status || 'pending'}`);
                const icon = this._node('span', 'acp-plan-icon');
                icon.textContent = entry.status === 'completed' ? '✓' : entry.status === 'in_progress' ? '◐' : '○';
                const text = this._node('span', '', entry.content || '');
                li.append(icon, text);
                list.appendChild(li);
            }
            this.planBar.appendChild(list);
        }
    }

    _ensureStartupTimer() {
        if (this._startupTimer) return;
        this._startupTimer = setInterval(() => {
            if (this.items.length > 0 || (this.agentState !== 'starting' && this.agentState !== 'resuming')) {
                this._stopStartupTimer();
                return;
            }
            const el = this.stream?.querySelector('.acp-startup-elapsed');
            if (el) {
                const sec = Math.max(0, Math.floor((Date.now() - this.startupStartedAt) / 1000));
                el.textContent = `${sec}s`;
            }
        }, 1000);
    }

    _stopStartupTimer() {
        if (this._startupTimer) {
            clearInterval(this._startupTimer);
            this._startupTimer = null;
        }
    }

    _renderEmptyState() {
        const d = this.doc;
        this.stream.textContent = '';
        const box = this._node('div', 'acp-empty-state');
        const isBooting = this.agentState === 'starting' || this.agentState === 'resuming';
        if (isBooting) {
            this._ensureStartupTimer();
            const card = this._node('div', 'acp-startup-card');
            const top = this._node('div', 'acp-startup-head');
            const spinWrap = this._node('span', 'acp-startup-spinner');
            spinWrap.setAttribute('aria-hidden', 'true');
            const titleWrap = this._node('div', 'acp-startup-title-wrap');
            const title = this._node('div', 'acp-startup-title');
            title.textContent = this.agentState === 'resuming'
                ? this._tr('acp_empty_resuming', 'Waking ACP agent session…')
                : this._tr('acp_empty_starting', 'Starting ACP agent session…');
            const sub = this._node('div', 'acp-startup-sub');
            sub.textContent = `${this.agentName || 'Agent'}${this.cwd ? ' · ' + compactTailPath(this.cwd) : ''}`;
            titleWrap.append(title, sub);
            const elapsed = this._node('span', 'acp-startup-elapsed');
            elapsed.textContent = `${Math.max(0, Math.floor((Date.now() - this.startupStartedAt) / 1000))}s`;
            top.append(spinWrap, titleWrap, elapsed);
            card.appendChild(top);

            const steps = [
                { id: 'connect', label: this._tr('acp_startup_step_connect', 'Encrypted channel connected') },
                { id: 'spawning', label: this._tr('acp_startup_step_spawning', 'Launching agent process / adapter') },
                { id: 'initializing', label: this._tr('acp_startup_step_initializing', 'ACP protocol handshake') },
                { id: 'opening_session', label: this._tr('acp_startup_step_opening', 'Opening / restoring conversation') },
                { id: 'ready', label: this._tr('acp_startup_step_ready', 'Agent ready') },
            ];
            const order = steps.map(s => s.id);
            const curIdx = Math.max(0, order.indexOf(this.startupPhase || 'connect'));
            const list = this._node('ol', 'acp-startup-steps');
            for (let i = 0; i < steps.length; i++) {
                const st = steps[i];
                const li = d.createElement('li');
                const cls = i < curIdx ? 'is-done' : (i === curIdx ? 'is-active' : 'is-pending');
                li.className = `acp-startup-step ${cls}`;
                li.dataset.phase = st.id;
                const dot = this._node('span', 'acp-startup-step-icon');
                dot.textContent = i < curIdx ? '✓' : (i === curIdx ? '◌' : '○');
                const lbl = this._node('span', 'acp-startup-step-label', st.label);
                li.append(dot, lbl);
                list.appendChild(li);
            }
            card.appendChild(list);
            if (this.startupDetail) {
                const detail = this._node('div', 'acp-startup-detail', this.startupDetail);
                card.appendChild(detail);
            }
            if (this.agentId === 'opencode' && this.startupPhase === 'opening_session') {
                card.appendChild(this._node('div', 'acp-startup-tip', this._tr('acp_startup_opencode_mcp',
                    'OpenCode may wait about a minute for remote MCP servers. If startup keeps timing out, check them with opencode mcp list.')));
                if (this.openAgentResources) {
                    const mcp = this._node('button', 'acp-restart-btn', this._tr('ar_manage_mcp', 'Manage MCP'));
                    mcp.onclick = () => this.openAgentResources(this.agentId, this.cwd, 'mcp');
                    card.appendChild(mcp);
                }
            } else if (this.agentId !== 'opencode' && ['spawning', 'initializing'].includes(this.startupPhase)) {
                card.appendChild(this._node('div', 'acp-startup-tip', this._tr('acp_startup_first_run_tip',
                    'First launch via npx may take 20–60s while downloading the adapter package.')));
            }
            box.appendChild(card);
            this.stream.appendChild(box);
            return;
        }
        this._stopStartupTimer();
        const icon = this._node('div', 'acp-empty-icon');
        icon.appendChild(makeAgentLogoSvg(d, this.agentId));
        const title = this._node('div', 'acp-empty-title', this.agentName || 'Agent');
        const sub = this._node('div', 'acp-empty-sub');
        sub.textContent = this.agentState === 'sleeping'
            ? this._tr('acp_empty_sleeping', 'Session hibernated to save memory. Type a prompt to resume seamlessly.')
            : this._tr('acp_empty_ready', 'Type a prompt below to start working with this agent.');
        box.append(icon, title, sub);
        this.stream.appendChild(box);
    }

    _buildDisplayNodes() {
        const items = this.items;
        const nodes = [];
        const consumed = new Set();
        const wizards = new Map();
        let nextAssistant = -1;
        let answeredByUser = false;
        let beforeGap = false;
        for (let i = items.length - 1; i >= 0; i--) {
            const item = items[i];
            if (item.kind === 'history_gap') {
                beforeGap = true;
                answeredByUser = false;
                nextAssistant = -1;
            } else if (item.kind === 'user') {
                answeredByUser = true;
                nextAssistant = -1;
            } else if (item.kind === 'assistant' && !item.turnId?.startsWith('background-')) {
                nextAssistant = i;
            } else if (item.kind === 'tool' && isQuestionToolTitle(item.title)) {
                const structured = extractStructuredQuestions(item.rawInput);
                const candidateReply = nextAssistant >= 0 && !consumed.has(nextAssistant)
                    ? items[nextAssistant]
                    : null;
                const reply = structured
                    ? (candidateReply && isDuplicateQuestionReplyText(candidateReply.text, structured, !candidateReply.completedAt)
                        ? candidateReply
                        : null)
                    : candidateReply;
                const questions = structured || (reply && parseTextAskQuestions(reply.text));
                if (!questions?.length || (beforeGap && !answeredByUser)) continue;
                if (reply) consumed.add(nextAssistant);
                wizards.set(i, {
                    type: 'question_wizard', key: `q-${item.key}`,
                    toolItem: item, questions, answeredByUser, meta: reply || item,
                    fromReplyText: !structured,
                });
            }
        }
        // Collapse interleaved thoughts, tool calls, and resolved approvals while keeping assistant prose expanded.
        const isBackgroundResult = item => item?.kind === 'assistant' && Boolean(item.turnId?.startsWith('background-'));
        const AUTO_RETRY_CONTINUE_TEXT = 'Continue from where you left off (the previous turn was interrupted by a transient error).';
        const isRetryScheduleNotice = item =>
            item?.kind === 'system' && item.level === 'muted'
            && /^Transient error \(.+\); automatically retrying in \S+ \(\d+\/(?:\d+|∞)\)[….]/i.test(item.text || '');
        const isRetryTerminalNotice = item =>
            item?.kind === 'system' && item.level === 'muted' && (
                item.autoRetry === true
                || /^Auto-retry (?:cancelled|exhausted\b)/i.test(item.text || '')
            );
        const isRetryUser = (item, origUser, sawSchedule) => {
            if (item?.kind !== 'user') return false;
            if (item.autoRetryAttempt > 0 || item.autoRetryContinuation) return true;
            if (!sawSchedule) return false;
            const trimmed = (item.text || '').trim();
            if (trimmed === AUTO_RETRY_CONTINUE_TEXT) return true;
            return Boolean(origUser && trimmed === (origUser.text || '').trim());
        };
        const intermediate = idx => !wizards.has(idx) && (
            items[idx].kind === 'thought'
            || items[idx].kind === 'tool'
            || (items[idx].kind === 'permission' && items[idx].resolved)
        );
        const scanAutoRetryRun = (startIdx, origUser) => {
            let j = startIdx;
            let sawSchedule = false;
            let retryCount = 0;
            let lastBoundary = -1;
            let cancelled = false;
            let exhausted = false;
            while (j < items.length) {
                const it = items[j];
                if (it.kind === 'history_gap') break;
                if (it.kind === 'assistant') break;
                if (it.kind === 'user') {
                    if (isRetryUser(it, origUser, sawSchedule)) {
                        retryCount++;
                        sawSchedule = false;
                        j++;
                        lastBoundary = j;
                        continue;
                    }
                    break;
                }
                if (isRetryScheduleNotice(it)) {
                    sawSchedule = true;
                    j++;
                    lastBoundary = j;
                    continue;
                }
                if (isRetryTerminalNotice(it)) {
                    if (/cancelled/i.test(it.text || '')) cancelled = true;
                    if (/exhausted/i.test(it.text || '')) exhausted = true;
                    j++;
                    lastBoundary = j;
                    continue;
                }
                if (it.kind === 'thought' || it.kind === 'tool'
                    || (it.kind === 'permission' && it.resolved)
                    || (it.kind === 'system' && it.level === 'error')) {
                    j++;
                    if (retryCount > 0 && it.kind === 'system' && it.level === 'error') {
                        lastBoundary = j;
                    }
                    continue;
                }
                break;
            }
            if (retryCount < 1 || lastBoundary <= startIdx) return null;
            const slice = items.slice(startIdx, lastBoundary);
            let look = lastBoundary;
            while (look < items.length && (consumed.has(look) || intermediate(look))) look++;
            const recovered = items[look]?.kind === 'assistant' && !items[look].turnId?.startsWith('background-');
            return { endIdx: lastBoundary, slice, retryCount, recovered, cancelled, exhausted };
        };
        let i = 0;
        while (i < items.length) {
            if (!intermediate(i)) {
                if (!consumed.has(i) && items[i].kind === 'user') {
                    const origUser = items[i];
                    nodes.push({ type: 'item', item: origUser });
                    i++;
                    const retryRun = scanAutoRetryRun(i, origUser);
                    if (retryRun) {
                        const { endIdx, slice, retryCount, recovered, cancelled, exhausted } = retryRun;
                        let trailingErr = null;
                        if (!recovered) {
                            for (let k = slice.length - 1; k >= 0; k--) {
                                if (slice[k].kind === 'system' && slice[k].level === 'error') {
                                    trailingErr = slice[k];
                                    break;
                                }
                            }
                        }
                        let attemptSeq = 0;
                        const folded = [];
                        for (const it of slice) {
                            if (it === trailingErr) continue;
                            if (it.kind === 'user') {
                                attemptSeq++;
                                folded.push({
                                    kind: 'retry_attempt',
                                    key: it.key || `retry-${attemptSeq}`,
                                    attempt: it.autoRetryAttempt || attemptSeq,
                                    continuation: Boolean(it.autoRetryContinuation || (it.text || '').trim() === AUTO_RETRY_CONTINUE_TEXT),
                                    ts: it.completedAt || it.ts,
                                });
                            } else {
                                folded.push(it);
                            }
                        }
                        if (folded.length) {
                            nodes.push({
                                type: 'fold_group',
                                mode: 'auto_retry',
                                key: 'retry-' + (slice[0].key || i),
                                items: folded,
                                retryCount,
                                recovered,
                                cancelled,
                                exhausted,
                            });
                        }
                        if (trailingErr) {
                            nodes.push({ type: 'item', item: trailingErr });
                        }
                        i = endIdx;
                    }
                    continue;
                }
                if (!consumed.has(i) && isBackgroundResult(items[i])) {
                    const start = i;
                    while (i < items.length && !consumed.has(i) && isBackgroundResult(items[i])) i++;
                    const block = items.slice(start, i);
                    if (block.length >= 2) {
                        nodes.push({
                            type: 'fold_group',
                            mode: 'background_results',
                            key: 'bg-' + (block[0].key || start),
                            items: block,
                        });
                    } else {
                        nodes.push({ type: 'item', item: block[0] });
                    }
                    continue;
                }
                if (!consumed.has(i)) nodes.push(wizards.get(i) || { type: 'item', item: items[i] });
                i++;
                continue;
            }
            const start = i;
            while (i < items.length && intermediate(i)) i++;
            const block = items.slice(start, i);
            let next = i;
            while (consumed.has(next)) next++;
            const followedByAssistant = items[next]?.kind === 'assistant';
            const following = items[next];
            const turnFailed = following?.kind === 'system' && following.level === 'error'
                && !!following.turnId && block.some(item => item.turnId === following.turnId);
            if (followedByAssistant || turnFailed) {
                nodes.push({
                    type: 'fold_group',
                    mode: 'turn_summary',
                    turnFailed,
                    key: 'turn-' + (block.at(-1).key || start),
                    items: block,
                });
            } else {
                const toolCount = block.filter(x => x.kind === 'tool').length;
                const thoughtCount = block.filter(x => x.kind === 'thought').length;
                const permCount = block.filter(x => x.kind === 'permission' && x.resolved).length;
                if (toolCount >= 2 || thoughtCount >= 2 || permCount >= 2) {
                    nodes.push({
                        type: 'fold_group',
                        mode: 'tool_chain',
                        key: 'tools-' + (block[0].key || start),
                        items: block,
                    });
                } else {
                    for (const single of block) {
                        nodes.push({ type: 'item', item: single });
                    }
                }
            }
        }
        return nodes;
    }

    _renderWorkingSlot() {
        if (!this.workingSlot) return;
        if (this._isRunningTurn() && this.pendingPerms.size === 0) {
            const [first] = this._activeTools || [];
            const label = this.agentState === 'resuming'
                ? this._stateLabel('resuming')
                : this.agentState === 'running_tool'
                    ? this._tr('acp_working_tool', 'Executing tool…')
                    : this._tr('acp_working_thinking', 'Agent is thinking…');
            const description = first ? this._toolLabel(first) : label;
            const extra = this._activeTools?.length > 1 ? ' +' + (this._activeTools.length - 1) : '';
            const title = this.statusPill.title || (description + extra);
            const sig = `1|${description}|${extra}|${title}|${first?.ts || ''}`;
            if (this._workingSlotSig === sig && this.workingSlot.firstElementChild) return;
            this._workingSlotSig = sig;
            const typing = this._node('button', 'acp-working-indicator');
            typing.type = 'button';
            typing.onclick = () => this._openTasks(true);
            typing.append(this._node('span', 'acp-pulse-dot'), this._node('span', 'acp-working-label', description + extra));
            typing.title = title;
            if (first?.ts) {
                const clock = this._node('time', 'acp-task-clock');
                clock.dataset.start = first.ts;
                typing.appendChild(clock);
            }
            this.workingSlot.replaceChildren(typing);
        } else {
            if (this._workingSlotSig === '0' && !this.workingSlot.firstChild) return;
            this._workingSlotSig = '0';
            this.workingSlot.replaceChildren();
        }
    }

    _renderStream() {
        const focused = this.doc.activeElement;
        const focusKey = this.stream.contains(focused) && focused.dataset?.detailKey;
        if (!this.items.length) {
            this._renderEmptyState();
            this._renderWorkingSlot();
            return;
        }
        const nextRows = [];
        for (const node of this._buildDisplayNodes()) {
            let el;
            let anchorKey = '';
            if (node.type === 'question_wizard') {
                el = this._renderQuestionWizard(node);
                anchorKey = `wizard:${node.key || ''}`;
            } else if (node.type === 'fold_group') {
                el = this._renderFoldGroup(node);
                anchorKey = `fold:${node.key || ''}`;
            } else {
                el = this._renderSingleItem(node.item);
                anchorKey = `item:${node.item?.key || ''}`;
            }
            if (el && anchorKey && el.dataset) el.dataset.anchorKey = anchorKey;
            if (el) nextRows.push(el);
        }
        const nextSet = new Set(nextRows);
        let cursor = this.stream.firstChild;
        for (const row of nextRows) {
            while (cursor && cursor !== row && !nextSet.has(cursor)) {
                const next = cursor.nextSibling;
                cursor.remove();
                cursor = next;
            }
            if (!cursor) {
                this.stream.appendChild(row);
            } else if (cursor === row) {
                cursor = cursor.nextSibling;
            } else {
                this.stream.insertBefore(row, cursor);
            }
        }
        while (cursor) {
            const next = cursor.nextSibling;
            cursor.remove();
            cursor = next;
        }
        this._renderWorkingSlot();
        if (focusKey && !focused.isConnected) {
            for (const button of this.stream.querySelectorAll('[data-detail-key]')) {
                if (button.dataset.detailKey === focusKey) {
                    button.focus({ preventScroll: true });
                    break;
                }
            }
        }
    }

    _renderSingleItem(item) {
        if (item.kind === 'history_gap') {
            const { from, to } = item.gap;
            const range = from === to ? String(from) : `${from}–${to}`;
            const el = this._node('div', 'acp-system-banner acp-history-gap');
            const key = JSON.stringify([this.historyEpoch, from, to]);
            this._dismissedHistoryGaps ??= new Set();
            if (this._dismissedHistoryGaps.has(key)) el.hidden = true;
            else this._historyNotice(el,
                this._tr('acp_history_gap_label', 'Some messages are unavailable here. The conversation continues below.'),
                this._tr('acp_history_gap', 'Some history is unavailable (records {range}).', { range }),
                () => this._dismissedHistoryGaps.add(key));
            return el;
        }
        if (item.kind === 'user' || item.kind === 'assistant') {
            const cached = this._messageRows.get(item);
            const { text, completedAt, durationMs } = item;
            let canEdit = false;
            if (item.kind === 'user' && this.canEditLastMessage && !this._isRunningTurn()) {
                for (let idx = this.items.length - 1; idx >= 0; idx--) {
                    if (this.items[idx].kind === 'user') {
                        canEdit = this.items[idx] === item;
                        break;
                    }
                }
            }
            if (cached && text === cached.text && completedAt === cached.completedAt && durationMs === cached.durationMs && canEdit === Boolean(cached.canEdit)) {
                return cached.row;
            }
            const isBackground = item.kind === 'assistant' && Boolean(item.turnId?.startsWith('background-'));
            const row = this._node('div', `acp-msg-row acp-msg-${item.kind}${isBackground ? ' is-background' : ''}`);
            row.appendChild(item.kind === 'user' ? this._renderUserBubble(item, canEdit) : this._renderAssistantCard(item));
            const meta = this._renderMsgMeta(completedAt || item.ts, durationMs);
            if (meta) row.appendChild(meta);
            this._messageRows.set(item, { row, text, completedAt, durationMs, canEdit });
            return row;
        }
        if (item.kind === 'retry_attempt') {
            const row = this._node('div', 'acp-retry-attempt-row');
            row.appendChild(this._node('span', 'acp-retry-attempt-label',
                this._tr('acp_retry_attempt_label', 'Auto-retry attempt #{n}', { n: item.attempt || 1 })));
            const clock = formatAcpClockTime(item.ts);
            if (clock) row.appendChild(this._node('span', 'acp-retry-attempt-time', clock.split(' ')[1] || clock));
            return row;
        }
        if (item.kind === 'thought') {
            const sig = `t|${item.expanded ? 1 : 0}|${item.sealed ? 1 : 0}|${item.endSeq || 0}|${item.text?.length || 0}|${item.detailLoading ? 1 : 0}|${item.detailError || ''}|${item.detailExpired ? 1 : 0}|${item.parts ? 1 : 0}`;
            const cached = this._auxItemRows.get(item);
            if (cached && cached.sig === sig) return cached.row;
            const row = this._renderThoughtItem(item);
            this._auxItemRows.set(item, { sig, row });
            return row;
        }
        if (item.kind === 'tool') {
            const sig = `k|${item.status || ''}|${item.expanded ? 1 : 0}|${item.endSeq || 0}|${item.title || ''}|${item.toolKind || ''}|${item.locations?.length || 0}|${item.content?.length || 0}|${item.rawInput != null ? 1 : 0}|${item.rawOutput != null ? 1 : 0}|${item.detailLoading ? 1 : 0}|${item.detailError || ''}|${item.detailExpired ? 1 : 0}|${item.parts ? 1 : 0}`;
            const cached = this._auxItemRows.get(item);
            if (cached && cached.sig === sig) return cached.row;
            const row = this._renderToolItem(item);
            this._auxItemRows.set(item, { sig, row });
            return row;
        }
        if (item.kind === 'permission') {
            const sig = `p|${item.resolved ? 1 : 0}|${item.expanded ? 1 : 0}|${item.submitting ? 1 : 0}|${item.outcome || ''}|${item.optionId || ''}|${item.optionName || ''}|${item.autoApproved ? 1 : 0}|${item.autoApprovedMode || ''}|${item.rejected ? 1 : 0}|${this.inSnapshot ? 1 : 0}|${this._historyRecovering ? 1 : 0}|${this.pendingPerms.get(item.requestId) === item ? 1 : 0}`;
            const cached = this._auxItemRows.get(item);
            if (cached && cached.sig === sig) return cached.row;
            const row = this._renderPermissionItem(item);
            this._auxItemRows.set(item, { sig, row });
            return row;
        }
        const pi = this.session?.agent_id === 'pi' && item.level === 'error'
            && String(item.text).match(/\bPi (\d+\.\d+\.\d+) is incompatible with openma-pi-acp \(requires ([\d. <>=^~|]+)\)/);
        const qoderQuota = this.session?.agent_id === 'qoder'
            && item.level === 'error'
            && !item.authIssue
            && /(?:credit usage limit|usage limit|quota exceeded|upgrade your subscription)/i.test(String(item.text || ''));
        const plainSystem = !pi && !qoderQuota && !item.authIssue && !item.dependencyIssue && !item.prevCwd && !item.inlineLogin;
        if (plainSystem) {
            const sig = `s|${item.level || ''}|${item.text || ''}|${item.completedAt || item.ts || 0}|${item.durationMs ?? ''}`;
            const cached = this._auxItemRows.get(item);
            if (cached && cached.sig === sig) return cached.row;
            const el = this._node('div', `acp-system-banner level-${item.level || 'muted'}`);
            el.appendChild(this._node('span', '', item.text));
            const metaEl = this._renderMsgMeta(item.completedAt || item.ts, item.durationMs);
            if (metaEl) el.appendChild(metaEl);
            this._auxItemRows.set(item, { sig, row: el });
            return el;
        }
        const el = this._node('div', `acp-system-banner level-${item.level || 'muted'}`);
        if (pi) {
            this._renderPiVersionIssue(el, pi[1], pi[2]);
        } else {
            if (!item.inlineLogin) el.appendChild(this._node('span', '', item.text));
            if (item.dependencyIssue) this._renderDependencyIssue(el, item);
        }
        if (item.authIssue) this._renderAuthIssue(el, item);
        if (qoderQuota && !this.isFrozen()) {
            const switchBtn = this._node('button', 'acp-restart-btn primary acp-qoder-switch-account-btn',
                this._tr('acp_login_switch_account', 'Sign in / Switch account'));
            switchBtn.type = 'button';
            switchBtn.disabled = !!this.reconnectState;
            switchBtn.addEventListener('click', () => this._beginLogin());
            el.appendChild(switchBtn);
        }
        if (item.prevCwd && item.prevCwd !== this.cwd) {
            const undoBtn = this._node('button', 'acp-banner-undo-btn', this._tr('acp_undo', 'Undo'));
            undoBtn.title = item.prevCwd;
            undoBtn.addEventListener('click', () => {
                if (!this._isTurnBusy() && !this.isFrozen()) {
                    void this.sendCommand({ op: 'set_cwd', cwd: item.prevCwd });
                }
            });
            el.appendChild(undoBtn);
        }
        const metaEl = this._renderMsgMeta(item.completedAt || item.ts, item.durationMs);
        if (metaEl) el.appendChild(metaEl);
        return el;
    }

    _renderPiVersionIssue(el, version, range) {
        el.classList.add('acp-dependency');
        el.appendChild(this._node('span', '', this._tr('acp_pi_version_error',
            'Pi {version} is incompatible. The adapter requires {range}.', { version, range })));
        if (range !== '>=1.3.0 <2') return;
        el.appendChild(this._node('code', 'acp-dependency-hint', 'npm install -g @earendil-works/pi-coding-agent@1 @openma/pi-acp'));
        el.appendChild(this._node('div', 'acp-dependency-hint', this._tr('acp_pi_upgrade_hint',
            'This device will install Pi 1.x and its adapter globally via npm. After installation, start a new Pi session.')));
        if (this.installAdapter && !this.isFrozen()) {
            const button = this._node('button', 'acp-restart-btn primary', this._tr('acp_pi_upgrade', 'Upgrade Pi and adapter'));
            button.type = 'button';
            button.addEventListener('click', async () => {
                if (this._destroyed || this.isFrozen() || button.disabled) return;
                button.disabled = true;
                try {
                    await this.installAdapter({ upgradePi: true });
                } catch (error) {
                    this.showError(error.message || String(error));
                } finally {
                    button.disabled = false;
                }
            });
            el.appendChild(button);
        }
    }

    _renderDependencyIssue(el, item) {
        const isNpxAdapter = ['claude', 'codex', 'pi'].includes(this.session.agent_id);
        const isTimeout = item.dependencyIssue === 'npx_timeout' || item.dependencyIssue === 'legacy_timeout';
        if (item.dependencyIssue === 'legacy_timeout' && !isNpxAdapter) return;
        const canInstall = isNpxAdapter && Boolean(this.installAdapter) && !this.isFrozen();
        const versionMissing = item.dependencyIssue === 'npx_version_unavailable';
        if (isTimeout || versionMissing) {
            el.classList.add('acp-dependency');
            el.appendChild(this._node(
                'div',
                'acp-dependency-hint',
                versionMissing ? this._tr('acp_dependency_npx_version', 'npm could not find the required adapter version. Retry or install the adapter from another registry.') : this._tr(
                    'acp_dependency_npx_timeout',
                    'The npx adapter timed out while downloading or upgrading npm dependencies (often due to a slow connection to the npm registry). Install the adapter globally with real-time progress and mirror switching so future sessions start locally.'
                ),
            ));
            if (!canInstall) return;
            const actions = this._node('div', 'acp-dependency-actions');
            const installBtn = this._node('button', 'acp-restart-btn primary', this._tr('acp_install_adapter_action', 'Install adapter globally'));
            installBtn.type = 'button';
            installBtn.addEventListener('click', () => {
                if (this._destroyed || this.isFrozen()) return;
                void this.installAdapter({ useMirror: false, registry: '' });
            });
            let mirrorPickerEl = null;
            const mirrorBtn = this._node('button', 'acp-restart-btn', this._tr('acp_install_adapter_mirror_action', 'Install via mirror…'));
            mirrorBtn.type = 'button';
            mirrorBtn.setAttribute('aria-expanded', 'false');
            mirrorBtn.addEventListener('click', () => {
                if (this._destroyed || this.isFrozen()) return;
                if (mirrorPickerEl) {
                    mirrorPickerEl.remove();
                    mirrorPickerEl = null;
                    mirrorBtn.setAttribute('aria-expanded', 'false');
                    return;
                }
                const picker = this._createInlineNpmMirrorPicker({
                    confirmLabel: this._tr('acp_install_adapter_with_mirror', 'Install with selected mirror'),
                    onConfirm: (registry) => {
                        if (this._destroyed || this.isFrozen()) return;
                        void this.installAdapter({ useMirror: Boolean(registry), registry });
                    },
                    onCancel: () => {
                        mirrorPickerEl?.remove();
                        mirrorPickerEl = null;
                        mirrorBtn.setAttribute('aria-expanded', 'false');
                    },
                });
                mirrorPickerEl = picker.el;
                el.appendChild(mirrorPickerEl);
                mirrorBtn.setAttribute('aria-expanded', 'true');
                picker.input.focus();
            });
            actions.append(installBtn, mirrorBtn);
            el.appendChild(actions);
            return;
        }
        const canRepair = ['npx_incomplete', 'npx', 'legacy'].includes(item.dependencyIssue)
            && isNpxAdapter
            && this.repairAdapter && !this.isFrozen();
        const hint = canRepair && item.dependencyIssue === 'npx_incomplete'
            ? this._tr('acp_dependency_incomplete', 'The npx cache is missing required dependency files. Rebuild the adapter and verify startup before backing up and replacing the original.')
            : canRepair
                ? this._tr('acp_dependency_npx', 'A dependency failed to load during startup. Check the npx cache and rebuild only an incomplete adapter. The original is backed up after verification.')
                : this._tr('acp_dependency_manual', 'A dependency failed to load during startup. Check Node.js and reinstall the adapter with its original package manager.');
        el.classList.add('acp-dependency');
        el.appendChild(this._node('div', 'acp-dependency-hint', hint));
        if (!canRepair && !canInstall) return;
        const status = item.repairStatus;
        const messages = {
            running: ['acp_repair_running', 'Checking the cache and verifying ACP startup…'],
            repaired: ['acp_repair_done', 'Adapter repaired. Start a new Agent session.'],
            unconfirmed: ['acp_repair_unconfirmed', 'No incomplete cache confirmed. Retry startup or check the adapter installation.'],
            unsupported: ['acp_repair_unsupported', 'Check the omtc version and the built-in npx adapter configuration.'],
            busy: ['acp_repair_busy', 'A repair is running. Retry later.'],
            failed: ['acp_repair_failed', 'Repair failed. Check npm connectivity and cache permissions, then retry.'],
            unreachable: ['acp_repair_unreachable', 'Could not confirm the result. Check the device connection and omtc version.'],
        };
        if (status) {
            const note = this._node('div', 'acp-dependency-hint', this._tr(...messages[status]));
            note.setAttribute('role', 'status');
            el.appendChild(note);
        }
        if (status === 'repaired' || status === 'running') return;
        const actions = this._node('div', 'acp-dependency-actions');
        if (canRepair) {
            const button = this._node('button', 'acp-restart-btn primary', this._tr('acp_repair_action', 'Check and repair'));
            button.type = 'button';
            button.addEventListener('click', async () => {
                if (this._destroyed || this.isFrozen() || item.repairStatus === 'running' || !this.items.includes(item)) return;
                item.repairStatus = 'running';
                this._renderStream();
                try {
                    const result = await this.repairAdapter();
                    item.repairStatus = Object.hasOwn(messages, result) && result !== 'running' ? result : 'unreachable';
                } catch {
                    item.repairStatus = 'unreachable';
                }
                if (!this._destroyed && this.items.includes(item)) this._renderStream();
            });
            actions.appendChild(button);
        }
        if (canInstall) {
            const installBtn = this._node(
                'button',
                canRepair ? 'acp-restart-btn' : 'acp-restart-btn primary',
                this._tr('acp_install_adapter_action', 'Install adapter globally'),
            );
            installBtn.type = 'button';
            installBtn.addEventListener('click', () => {
                if (this._destroyed || this.isFrozen()) return;
                void this.installAdapter({ useMirror: false });
            });
            actions.appendChild(installBtn);
        }
        if (actions.childNodes.length) el.appendChild(actions);
    }

    _renderAuthIssue(el, item) {
        el.classList.add('acp-auth-guidance');
        if (item.inlineLogin) el.dataset.inlineLogin = '1';
        const name = this.session?.agent_name || this.agentName || this.agentId;
        const keychainConflict = item.authIssue === 'claude_macos_keychain_conflict';
        const keychainLocked = item.authIssue === 'claude_macos_keychain_locked';
        const hint = keychainConflict
            ? this._tr('acp_auth_claude_keychain_conflict', 'A stale Claude login entry in macOS Keychain is overriding ~/.claude/.credentials.json (common after signing in over SSH). Clear the stale Keychain entry to resume without signing in again.')
            : keychainLocked
                ? this._tr('acp_auth_claude_keychain_locked', 'macOS Keychain is locked, so Claude Code cannot read your saved login credentials (you are still signed in). Unlock Keychain here with your Mac login password to resume automatically without opening a terminal.')
                : item.authIssue === 'qoder_login_with_provider'
                    ? this._tr('acp_auth_qoder_with_provider', 'Qoder requires sign-in even when using a custom provider.')
                    : this._tr('acp_auth_required', 'Sign in to {name} to continue.', { name });
        el.appendChild(this._node('div', 'acp-dependency-hint', hint));
        const supportsInlineLogin = item.inlineLogin
            || ['claude', 'codex', 'antigravity', 'pi', 'opencode', 'qoder'].includes(this.agentId);
        if (!supportsInlineLogin) {
            el.appendChild(this._node('div', 'acp-dependency-hint',
                this._tr('acp_auth_upgrade', 'Update omtc and start a new session to sign in here.')));
            return;
        }
        if (keychainLocked && !item.loginResolved && !this.isFrozen()) {
            const unlockBtn = this._node('button', 'acp-restart-btn primary acp-unlock-keychain-btn',
                this._tr('acp_login_unlock_keychain', 'Unlock Keychain & retry'));
            unlockBtn.type = 'button';
            unlockBtn.disabled = !!this.reconnectState;
            unlockBtn.onclick = () => this._openKeychainUnlockPrompt();
            el.appendChild(unlockBtn);
            const retryBtn = this._node('button', 'acp-restart-btn',
                this._tr('acp_login_unlocked_external', 'Already unlocked · Retry'));
            retryBtn.type = 'button';
            retryBtn.disabled = !!this.reconnectState;
            retryBtn.onclick = () => {
                if (this.reconnectState || this._loginActive || this._destroyed || this.isFrozen() || this._isRunningTurn()) return;
                this._loginActive = true;
                this._loginEvent({ state: 'restarting' });
                this._loginCommand('retry');
            };
            el.appendChild(retryBtn);
            const reloginBtn = this._node('button', 'acp-restart-btn',
                this._tr('acp_login_relogin', 'Sign in again'));
            reloginBtn.type = 'button';
            reloginBtn.disabled = !!this.reconnectState;
            reloginBtn.addEventListener('click', () => this._beginLogin());
            el.appendChild(reloginBtn);
        } else if (keychainConflict && !item.loginResolved && !this.isFrozen()) {
            const clearBtn = this._node('button', 'acp-restart-btn primary',
                this._tr('acp_login_clear_keychain', 'Clear stale Keychain & retry'));
            clearBtn.type = 'button';
            clearBtn.disabled = !!this.reconnectState;
            clearBtn.onclick = () => {
                if (this.reconnectState || this._loginActive || this._destroyed || this.isFrozen() || this._isRunningTurn()) return;
                this._loginActive = true;
                this._loginEvent({ state: 'restarting' });
                this._loginCommand('clear_keychain');
            };
            el.appendChild(clearBtn);
            const reloginBtn = this._node('button', 'acp-restart-btn',
                this._tr('acp_login_relogin', 'Sign in again'));
            reloginBtn.type = 'button';
            reloginBtn.disabled = !!this.reconnectState;
            reloginBtn.addEventListener('click', () => this._beginLogin());
            el.appendChild(reloginBtn);
        } else {
            const btn = this._node('button', 'acp-restart-btn primary', this._tr('acp_auth_login_action', 'Sign in'));
            btn.type = 'button';
            btn.disabled = !!this.reconnectState;
            btn.addEventListener('click', () => this._beginLogin());
            if (!item.loginResolved && !this.isFrozen()) el.appendChild(btn);
            if (!item.loginResolved && !this.isFrozen() && ['claude', 'qoder'].includes(this.agentId) && (this._loginResumable || !item.inlineLogin)) {
                const retry = this._node('button', 'acp-restart-btn', this._tr('acp_login_external', 'Already signed in on device · Retry'));
                retry.type = 'button';
                retry.disabled = !!this.reconnectState;
                retry.onclick = () => {
                    if (this.reconnectState || this._loginActive || this._destroyed || this.isFrozen() || this._isRunningTurn()) return;
                    this._loginActive = true;
                    this._loginEvent({state:'restarting'});
                    this._loginCommand('retry');
                };
                el.appendChild(retry);
            }
        }
        if (item.loginResolved && item.inlineLogin) el.hidden = true;
    }

    _openKeychainUnlockPrompt() {
        if (this.reconnectState || this._destroyed || this.isFrozen() || this._loginActive || this._isRunningTurn()) return;
        const panel = this.loginPanel;
        panel.replaceChildren();
        panel.hidden = false;
        panel.appendChild(this._node('span', '',
            this._tr('acp_login_unlock_keychain_title', 'Enter your Mac login password to unlock Keychain and resume Claude Code. The password is sent directly over the encrypted channel and is never stored.')));
        const input = this._node('input', 'acp-keychain-password-input');
        input.type = 'password';
        input.autocomplete = 'off';
        input.placeholder = this._tr('acp_login_unlock_keychain_placeholder', 'Mac login password');
        input.setAttribute('aria-label', input.placeholder);
        const submit = () => {
            const pw = input.value;
            if (!pw || this.reconnectState || this._loginActive || this._destroyed || this.isFrozen() || this._isRunningTurn()) return;
            input.value = '';
            this._loginActive = true;
            this._loginEvent({ state: 'restarting' });
            this._loginCommand('unlock_keychain', pw);
        };
        const submitBtn = this._node('button', 'acp-restart-btn primary acp-keychain-unlock-submit',
            this._tr('acp_login_unlock_keychain_submit', 'Unlock & Resume'));
        submitBtn.type = 'button';
        submitBtn.disabled = true;
        submitBtn.addEventListener('click', submit);
        input.addEventListener('input', () => { submitBtn.disabled = !input.value; });
        input.addEventListener('keydown', e => {
            e.stopPropagation();
            if (e.key === 'Enter' && !e.isComposing) { e.preventDefault(); submit(); }
            if (e.key === 'Escape') { e.preventDefault(); input.value = ''; panel.hidden = true; }
        });
        const cancelBtn = this._node('button', 'acp-restart-btn', this._tr('cancel', 'Cancel'));
        cancelBtn.type = 'button';
        cancelBtn.addEventListener('click', () => {
            input.value = '';
            panel.hidden = true;
        });
        panel.append(input, submitBtn, cancelBtn);
        input.focus();
    }

    _beginLogin() {
        if (this.reconnectState || this._destroyed || this.isFrozen() || this._loginActive || this._isRunningTurn()) return;
        this._loginActive = true;
        this._loginOutput = '';
        this._loginStep = '';
        this.loginPanel.hidden = false;
        if (this.agentId === 'opencode') {
            const providers = [
                ['opencode', 'OpenCode'], ['openai', 'OpenAI'], ['github-copilot', 'GitHub Copilot'],
                ['google', 'Google'], ['anthropic', 'Anthropic'], ['deepseek', 'DeepSeek'],
                ['openrouter', 'OpenRouter'], ['zai-coding-plan', 'Z.AI Coding Plan'],
            ];
            this._loginChoices(providers, id => this._startLogin(id), true);
        } else {
            this._startLogin();
        }
    }

    // Only the random recovery key and UI phase survive a reload in this tab.
    // Neither CLI output nor user input belongs in history or browser storage.
    _saveLoginTicket(ticket) {
        this._loginTicket = ticket;
        try {
            const storage = this.doc.defaultView.sessionStorage;
            if (ticket) storage.setItem(this._loginStorageKey, JSON.stringify(ticket));
            else storage.removeItem(this._loginStorageKey);
        } catch { /* In-memory reconnect still works when storage is disabled. */ }
    }

    _resumeLogin() {
        let ticket = this._loginTicket;
        if (!ticket) {
            try { ticket = JSON.parse(this.doc.defaultView.sessionStorage.getItem(this._loginStorageKey)); }
            catch { return; }
        }
        if (!ticket) return;
        if (ticket.agent !== this.agentId || !/^[a-f0-9]{64}$/.test(ticket.key) || !(ticket.until > Date.now())) {
            this._saveLoginTicket(null);
            return;
        }
        if (this._loginActive && !this.loginPanel.hidden) return;
        this._loginTicket = ticket;
        this._loginActive = true;
        this._loginStep = ticket.step;
        clearTimeout(this._loginTimer);
        this._loginTimer = setTimeout(() => this._loginEvent({state:'timeout'}), ticket.until - Date.now());
        this._loginCommand('resume');
    }

    _startLogin(provider) {
        this._loginStep = this.agentId === 'pi' ? 'pi-list' : '';
        this._loginEvent({ state: 'starting' });
        if (this._loginResumable && this.sessionId && globalThis.crypto?.getRandomValues) {
            const bytes = globalThis.crypto.getRandomValues(new Uint8Array(32));
            const key = Array.from(bytes, b => b.toString(16).padStart(2, '0')).join('');
            this._saveLoginTicket({key, agent:this.agentId, step:this._loginStep, until:Date.now() + 610000});
        }
        this._loginTimer = setTimeout(() => this._loginEvent({ state: 'timeout' }), 610000);
        this._loginCommand('start', provider);
    }

    _loginChoices(choices, select, allowOther = false, methods = false) {
        const panel = this.loginPanel;
        panel.replaceChildren();
        const title = methods ? this._tr('acp_login_method', 'Choose a sign-in method')
            : this._tr('acp_login_provider', 'Choose a provider');
        panel.appendChild(this._node('strong', '', title));
        const cancel = this._node('button', 'acp-restart-btn', this._tr('cancel', 'Cancel'));
        cancel.type = 'button';
        cancel.onclick = () => allowOther ? this._loginEvent({ state: 'cancelled' }) : this._loginCommand('cancel');
        panel.appendChild(cancel);
        const search = this._node('input', 'acp-login-search');
        search.type = 'search';
        search.placeholder = allowOther ? this._tr('acp_login_other', 'Search or enter a provider ID')
            : this._tr('acp_login_search', 'Search providers');
        search.setAttribute('aria-label', search.placeholder);
        search.addEventListener('keydown', e => e.stopPropagation());
        if (!methods) panel.appendChild(search);
        const list = this._node('div', 'acp-login-choices');
        const normalize = value => value.toLowerCase().replace(/[\s()_.-]/g, '');
        const filter = () => {
            list.replaceChildren();
            const query = search.value.trim();
            const add = (id, label) => {
                const btn = this._node('button', 'acp-restart-btn', label);
                btn.type = 'button';
                btn.onclick = () => select(id);
                list.appendChild(btn);
            };
            for (const [id, label] of choices) {
                const alias = /google.*ai ultra/i.test(label) ? 'google-ai-ultra' : '';
                if (normalize(label + ' ' + alias + ' ' + id).includes(normalize(query))) add(id, label);
            }
            if (allowOther && /^[a-z0-9][\w.-]{0,99}$/i.test(query) && !choices.some(([id]) => id === query)) {
                add(query, this._tr('acp_login_other_id', 'Use provider {id}', { id: query }));
            }
            if (!list.childElementCount) list.textContent = this._tr('acp_login_no_match', 'No matching provider');
        };
        search.addEventListener('input', filter);
        filter();
        panel.appendChild(list);
    }

    _loginOptionsFromOutput(text) {
        if (this._loginStep === 'pi-list') {
            const prompt = text.match(/Login method \[1-(\d+)\]:/);
            if (!prompt) return true;
            const options = [...text.matchAll(/^\s*(\d+)\)\s+(.+)$/gm)].map(m => [m[1], m[2]]);
            if (options.length !== Number(prompt[1])) return false;
            this._loginChoices(options, id => {
                this._loginStep = 'selected';
                this._loginOutput = '';
                this._loginEvent({ state: 'starting' });
                this._loginCommand('reply', id);
            });
            return true;
        }
        if (this.agentId === 'opencode' && text.includes('◆') && /[●○]/.test(text.split('◆').pop())) {
            const lines = text.split('◆').pop();
            if (!lines.includes('└')) return true;
            const options = [...lines.matchAll(/[●○]\s+([^\n]+)/g)].map((m, i) => [String(i), m[1].trim()]);
            if (!options.length) return false;
            this._loginChoices(options, id => {
                this._loginOutput = '';
                this._loginEvent({ state: 'starting' });
                this._loginCommand('choose', id);
            }, false, true);
            return true;
        }
        return false;
    }

    _loginCommand(action, reply) {
        const cmd = { op: 'agent_login', action };
        const previousTicket = this._loginTicket;
        if (this._loginTicket) {
            if (action === 'start' || action === 'resume') cmd.resume_key = this._loginTicket.key;
            if (action === 'reply' || action === 'choose') this._saveLoginTicket({...this._loginTicket, step:this._loginStep});
        }
        if (reply !== undefined) cmd.reply = reply;
        // A dropped frame says nothing about the CLI or provider. Never replay
        // a private reply. A resume request can safely recover the last prompt.
        const attempt = this._loginAttempt = {};
        const notSent = () => {
            if (attempt !== this._loginAttempt || !this._loginActive || this._destroyed) return;
            if (previousTicket && action !== 'start' && this.reconnectState) {
                this._saveLoginTicket(previousTicket);
                this.loginPanel.hidden = true;
                return;
            }
            this._loginEvent({ state: 'not_sent' });
        };
        try {
            Promise.resolve(this.sendCommand(cmd)).then(ok => { if (ok === false) notSent(); }, notSent);
        } catch { notSent(); }
    }

    _showCodexDeviceCode(output, text) {
        const link = Array.from(output.querySelectorAll('a')).find(a =>
            a.href === 'https://auth.openai.com/codex/device');
        const code = text.match(/^[ \t]*([A-Z0-9]{4}-[A-Z0-9]{5})[ \t]*$/m)?.[1];
        if (!link || !code) return;
        const panel = this.loginPanel;
        const current = panel.querySelector('.acp-device-code');
        if (current) {
            current.textContent = code;
            return;
        }
        const row = this._node('div', 'acp-device-auth');
        const value = this._node('code', 'acp-device-code', code);
        const copy = this._node('button', 'acp-restart-btn', this._tr('copy', 'Copy'));
        copy.type = 'button';
        copy.addEventListener('click', () => this._copyWithFeedback(value.textContent, copy));
        row.append(value, copy, ...this._loginLink(link.href));
        const hint = panel.querySelector('span');
        hint.textContent = this._tr('acp_login_device_hint', 'Enter this code on the OpenAI sign-in page. Do not share it. This session will resume automatically.');
        const details = this._node('details', 'acp-login-details');
        details.appendChild(this._node('summary', '', this._tr('acp_login_details', 'Show CLI output')));
        panel.prepend(row);
        panel.appendChild(details);
        details.appendChild(output);
        panel.scrollTop = 0;
    }

    _showQoderDeviceLogin(output) {
        const links = Array.from(output.querySelectorAll('a'));
        const link = links.find(a => {
            try {
                const u = new URL(a.href);
                return /(?:^|\.)qoder\.(?:com|cn)$/i.test(u.hostname) || u.pathname.includes('/device');
            } catch {
                return false;
            }
        }) || links[0];
        if (!link || !isSafeExternalUrl(link.href)) return;
        const panel = this.loginPanel;
        const existing = panel.querySelector('.acp-device-auth');
        if (existing) {
            if (existing.dataset.loginUrl !== link.href) {
                existing.dataset.loginUrl = link.href;
                existing.replaceChildren(...this._loginLink(link.href));
            }
            return;
        }
        const row = this._node('div', 'acp-device-auth');
        row.dataset.loginUrl = link.href;
        row.append(...this._loginLink(link.href));
        const hint = panel.querySelector('span');
        if (hint) {
            hint.textContent = this._tr('acp_login_qoder_hint', 'Open the Qoder sign-in page in your browser to authorize this device. This session will resume automatically.');
        }
        const details = this._node('details', 'acp-login-details');
        details.appendChild(this._node('summary', '', this._tr('acp_login_details', 'Show CLI output')));
        panel.prepend(row);
        panel.appendChild(details);
        details.appendChild(output);
        panel.scrollTop = 0;
    }

    _loginLink(url) {
        const link = this._node('a', 'acp-link', this._tr('acp_login_browser', 'Open sign-in page') + ' ↗');
        link.title = new URL(url).hostname;
        link.href = url;
        link.target = '_blank';
        link.rel = 'noopener noreferrer';
        if (this.openExternalUrl) link.addEventListener('click', e => {
            e.preventDefault();
            this.openExternalUrl(url);
        });
        const copy = this._makeCopyButton(url, { label: this._tr('acp_login_copy_link', 'Copy sign-in link'), size: 16 });
        copy.type = 'button';
        return [link, copy];
    }

    _showAntigravityLogin(text) {
        const url = text.match(/https:\/\/[^\s<>"'\x1b]+(?=\s)/)?.[0];
        if (!url || !isSafeExternalUrl(url)) return;
        const panel = this.loginPanel;
        const row = panel.querySelector('.acp-login-link');
        if (!row || row.querySelector('a') || this._loginStep === 'verifying') return;
        row.replaceChildren(...this._loginLink(url));
        panel.querySelector('input').disabled = false;
    }

    _antigravityFailure() {
        const output = this._loginOutput.replace(/https?:\/\/\S+/g, '');
        if (/malformed auth code/i.test(output)) return this._tr('acp_login_malformed', 'Google rejected the code format. Retry with the full code or redirect URL.');
        if (/invalid_grant|invalid.*state|state mismatch/i.test(output)) return this._tr('acp_login_invalid', 'Authorization is invalid or expired. Retry with a new code from this session.');
        if (/access_denied|access denied/i.test(output)) return this._tr('acp_login_denied', 'Google denied access. Check the account and permissions.');
        if (/dial tcp|lookup .*host|timeout|timed out|certificate|connection (?:refused|reset)|network is unreachable|unexpected EOF/i.test(output)) return this._tr('acp_login_network', 'The device could not connect to Google. Check its network and proxy.');
        if (/token exchange failed/i.test(output)) return this._tr('acp_login_exchange', 'Google token exchange failed. Retry with a new code.');
        return '';
    }

    _loginEvent(ev) {
        const panel = this.loginPanel;
        if (this._destroyed || !panel || !this._loginActive) return;
        const state = ev.state;
        const agy = this.agentId === 'antigravity';
        if (state === 'resumed') {
            if (!this._loginTicket) return;
            panel.replaceChildren();
            this._loginOutput = '';
            this._loginEvent({state:'starting'});
            if (ev.text) this._loginEvent({state:'output', text:ev.text});
            return;
        }
        if (state === 'starting' && panel.querySelector('pre, .acp-login-link')) return;
        if (state === 'output') {
            this._loginOutput = (this._loginOutput + String(ev.text || '')).slice(-65536);
            const text = this._loginOutput.replace(/\x1b\[[0-?]*[ -/]*[@-~]/g, '').replace(/\r/g, '');
            if (agy) return this._showAntigravityLogin(text);
            if (this._loginOptionsFromOutput(text)) return;
            const output = panel.querySelector('pre');
            if (!output) return;
            output.replaceChildren();
            const interactive = ['pi', 'opencode'].includes(this.agentId);
            if (interactive) {
                const needsInput = /(?:enter|paste|provide|input|type|◆).*(?:key|code|token|url|secret|domain)|(?:api key|authorization code|redirect url)\s*:/i.test(text);
                const input = panel.querySelector('input');
                if (input) {
                    input.hidden = !needsInput;
                    input.nextElementSibling.hidden = !needsInput;
                    if (needsInput) {
                        input.placeholder = this._tr('acp_login_value', 'Enter the requested value');
                        input.setAttribute('aria-label', input.placeholder);
                    }
                }
                panel.querySelector('span').textContent = needsInput
                    ? this._tr('acp_login_prompt', 'Follow the provider instructions below.')
                    : this._tr('acp_login_hint', 'Follow the sign-in link. This session will resume automatically.');
            }
            for (const part of text.split(/(https:\/\/[^\s<>"'\x1b]+)/g)) {
                if (!part.startsWith('https://') || !isSafeExternalUrl(part)) {
                    output.append(part);
                    continue;
                }
                output.append(...this._loginLink(part));
            }
            if (this.agentId === 'codex') this._showCodexDeviceCode(output, text);
            if (this.agentId === 'qoder') this._showQoderDeviceLogin(output);
            return;
        }
        panel.replaceChildren();
        panel.hidden = false;
        const button = (text, fn) => {
            const btn = this._node('button', 'acp-restart-btn', text);
            btn.type = 'button';
            btn.addEventListener('click', fn);
            panel.appendChild(btn);
        };
        if (state !== 'starting') {
            this._loginAttempt = null;
            const reason = agy && state === 'failed' && this._antigravityFailure();
            const expired = state === 'unavailable' && this._loginTicket;
            this._loginOutput = '';
            if (this._loginTicket) this._saveLoginTicket(null);
            if (state !== 'restarting') clearTimeout(this._loginTimer);
            this._loginActive = state === 'restarting';
            if (state === 'cancelled' || state === 'ready') {
                panel.hidden = true;
                return;
            }
            const message = {
                not_sent: this._tr('acp_login_not_sent', 'Sign-in request not sent. Check the device connection and try again.'),
                restarting: this._tr('acp_login_restart', 'Starting the agent…'),
                reopen_failed: this._tr('acp_login_reopen_failed', 'Sign-in completed, but the agent could not reopen the session. Start a new session.'),
                timeout: this._tr('acp_login_timeout', 'Sign-in timed out. Try again.'),
                busy: this._tr('acp_login_busy', 'Sign-in already started.'),
                keychain_locked: this._tr('acp_login_keychain_locked', 'macOS Keychain is locked, so the stale entry could not be cleared automatically. Unlock the Mac screen and retry, or sign in again.'),
                keychain_failed: this._tr('acp_login_keychain_failed', 'Could not clear the stale macOS Keychain entry automatically. Run `security delete-generic-password -s "Claude Code-credentials"` on the device, or sign in again.'),
                keychain_wrong_password: this._tr('acp_login_keychain_wrong_password', 'Incorrect macOS Keychain password. Please try again.'),
                keychain_unlock_failed: this._tr('acp_login_keychain_unlock_failed', 'Could not unlock macOS Keychain automatically. Unlock the Mac screen or run `security unlock-keychain` in a terminal, then retry.'),
                unavailable: expired ? this._tr('acp_login_timeout', 'Sign-in timed out. Try again.') : this._tr('acp_auth_upgrade', 'Update omtc and start a new session to sign in here.'),
            }[state] || this._tr('acp_login_failed', 'Sign-in failed. Check the CLI and network, then retry.');
            panel.appendChild(this._node('span', '', reason || message));
            if (['antigravity', 'codex', 'qoder'].includes(this.agentId) && ['failed', 'timeout'].includes(state)) {
                button(this._tr('retry', 'Retry'), () => this._beginLogin());
            }
            if (['keychain_locked', 'keychain_failed'].includes(state)) button(this._tr('acp_login_relogin', 'Sign in again'), () => this._beginLogin());
            if (['keychain_locked', 'keychain_wrong_password', 'keychain_unlock_failed'].includes(state)) {
                button(this._tr('acp_login_unlock_keychain', 'Unlock Keychain & retry'), () => this._openKeychainUnlockPrompt());
            }
            if (state === 'keychain_unlock_failed') {
                button(this._tr('acp_login_unlocked_external', 'Already unlocked · Retry'), () => {
                    if (this.reconnectState || this._loginActive || this._destroyed || this.isFrozen() || this._isRunningTurn()) return;
                    this._loginActive = true;
                    this._loginEvent({ state: 'restarting' });
                    this._loginCommand('retry');
                });
            }
            if (!this._loginActive) button(this._tr('close', 'Close'), () => { panel.hidden = true; });
            return;
        }
        const interactive = ['pi', 'opencode'].includes(this.agentId);
        if (agy) {
            const row = this._node('div', 'acp-login-link', this._tr('acp_login_wait_link', 'Preparing sign-in link…'));
            row.setAttribute('role', 'status');
            panel.appendChild(row);
        } else {
            panel.appendChild(this._node('span', '', interactive ? this._tr('acp_login_loading', 'Loading sign-in options…')
                : this._tr('acp_login_hint', 'Follow the sign-in link. This session will resume automatically.')));
            panel.appendChild(this._node('pre', 'acp-login-output'));
        }
        if (!['codex', 'qoder'].includes(this.agentId)) {
            const input = this._node('input', '');
            input.type = 'password';
            input.autocomplete = 'off';
            input.disabled = agy;
            input.placeholder = agy ? this._tr('acp_login_redirect', 'Code or redirect URL')
                : this._tr('acp_login_code', 'Authorization code, if requested');
            input.setAttribute('aria-label', input.placeholder);
            const submit = () => {
                const value = input.value.trim();
                if (!value || input.disabled) return;
                input.value = '';
                if (agy) {
                    input.disabled = true;
                    input.nextElementSibling.disabled = true;
                    this._loginStep = 'verifying';
                    panel.querySelector('.acp-login-link').textContent = this._tr('acp_login_verifying', 'Verifying authorization…');
                }
                this._loginCommand('reply', value);
            };
            input.addEventListener('keydown', e => {
                e.stopPropagation();
                if (e.key === 'Enter' && !e.isComposing) { e.preventDefault(); submit(); }
            });
            panel.appendChild(input);
            button(interactive ? this._tr('acp_login_continue', 'Continue') : this._tr('acp_login_submit', 'Submit code'), submit);
            if (agy) {
                input.nextElementSibling.disabled = true;
                input.addEventListener('input', () => { input.nextElementSibling.disabled = !input.value.trim(); });
            }
            if (interactive) {
                input.hidden = true;
                input.nextElementSibling.hidden = true;
            }
        }
        button(this._tr('cancel', 'Cancel'), () => this._loginCommand('cancel'));
    }

    _backgroundGroupSummary(items) {
        const firstClock = formatAcpClockTime(items[0]?.completedAt || items[0]?.ts);
        const lastItem = items[items.length - 1];
        const lastClock = formatAcpClockTime(lastItem?.completedAt || lastItem?.ts);
        let timeRange = '';
        if (firstClock && lastClock) {
            const [d1, t1] = firstClock.split(' ');
            const [d2, t2] = lastClock.split(' ');
            if (d1 && t1 && d1 === d2) {
                timeRange = t1 === t2 ? t1 : `${t1}–${t2}`;
            } else {
                timeRange = `${firstClock}–${lastClock}`;
            }
        } else {
            const single = lastClock || firstClock;
            timeRange = single ? (single.split(' ')[1] || single) : '';
        }
        let preview = '';
        for (let idx = items.length - 1; idx >= 0; idx--) {
            const raw = extractGoalMarkers(items[idx]?.text || '').text;
            const line = raw.split('\n').map(s => s.replace(/`/g, '').trim()).find(Boolean);
            if (line) {
                preview = line.length > 80 ? line.slice(0, 79) + '…' : line;
                break;
            }
        }
        return { timeRange, preview };
    }

    _foldGroupSignature(group, expanded, start) {
        const items = group.items;
        if (!expanded) {
            if (group.mode === 'background_results') {
                const { timeRange, preview } = this._backgroundGroupSummary(items);
                return `c|${group.mode}|${items.length}|${timeRange}|${preview}`;
            }
            if (group.mode === 'auto_retry') {
                const { timeRange } = this._backgroundGroupSummary(items);
                return `c|${group.mode}|${items.length}|${group.retryCount || 0}|${group.recovered ? 1 : 0}|${group.cancelled ? 1 : 0}|${group.exhausted ? 1 : 0}|${timeRange}`;
            }
            let thoughts = 0;
            let tools = 0;
            let perms = 0;
            let notes = 0;
            let hasRunning = false;
            let hasFailed = false;
            let lastToolSig = '';
            let lastPermSig = '';
            let allAutoPerms = true;
            for (const it of items) {
                if (it.kind === 'thought') thoughts++;
                else if (it.kind === 'tool') {
                    tools++;
                    if (it.status === 'in_progress' || it.status === 'pending') hasRunning = true;
                    if (it.status === 'failed') hasFailed = true;
                    lastToolSig = `${it.title || ''}|${it.locations?.[0]?.path || ''}`;
                } else if (it.kind === 'permission') {
                    perms++;
                    if (!it.autoApproved) allAutoPerms = false;
                    lastPermSig = it.title || '';
                } else if (it.kind === 'assistant') notes++;
            }
            return `c|${group.mode}|${thoughts}|${tools}|${perms}|${notes}|${hasRunning ? 1 : 0}|${hasFailed ? 1 : 0}|${allAutoPerms ? 1 : 0}|${lastToolSig}|${lastPermSig}`;
        }
        const parts = [`e|${group.mode}|${start}|${items.length}`];
        const cap = Math.min(items.length, start + ACP_FOLD_PAGE_SIZE);
        for (let i = start; i < cap; i++) {
            const it = items[i];
            parts.push(`${it.key || i}:${it.kind}:${it.status || ''}:${it.expanded ? 1 : 0}:${it.sealed ? 1 : 0}:${it.resolved ? 1 : 0}:${it.text?.length || 0}:${it.content?.length || 0}:${it.parts?.length || 0}:${it.detailLoading ? 1 : 0}:${it.detailError || ''}:${it.rawOutput != null ? 1 : 0}`);
        }
        return parts.join(';');
    }

    _renderFoldGroup(group) {
        const expanded = this.expandedGroups.has(group.key);
        const totalItems = group.items.length;
        const pages = Math.ceil(totalItems / ACP_FOLD_PAGE_SIZE);
        const page = Math.min(this.foldPages.get(group.key) ?? pages, pages);
        const start = (page - 1) * ACP_FOLD_PAGE_SIZE;
        const sig = (group.turnFailed ? 'failed|' : '') + this._foldGroupSignature(group, expanded, start);
        const cached = this._foldGroupRows.get(group.key);
        if (cached && cached.sig === sig) {
            return cached.el;
        }
        const wrap = this._node('div', `acp-fold-group mode-${group.mode}${expanded ? ' expanded' : ''}`);
        wrap.dataset.foldKey = group.key;

        const thoughts = group.items.filter(it => it.kind === 'thought').length;
        const tools = group.items.filter(it => it.kind === 'tool');
        const permItems = group.items.filter(it => it.kind === 'permission');
        const perms = permItems.length;
        const notes = group.items.filter(it => it.kind === 'assistant').length;
        const hasRunning = tools.some(t => t.status === 'in_progress' || t.status === 'pending');
        const hasFailed = group.turnFailed || tools.some(t => t.status === 'failed');

        const summaryParts = [];
        if (thoughts > 0) summaryParts.push(this._tr('acp_fold_thoughts', '{n} thought(s)', { n: thoughts }));
        if (tools.length > 0) summaryParts.push(this._tr('acp_fold_tools', '{n} tool(s)', { n: tools.length }));
        if (notes > 0) summaryParts.push(this._tr('acp_fold_notes', '{n} note(s)', { n: notes }));
        if (perms > 0) summaryParts.push(this._tr('acp_fold_perms', '{n} approval(s)', { n: perms }));
        const lastTool = tools[tools.length - 1];
        const lastPerm = permItems[permItems.length - 1];
        const lastToolTitle = lastTool
            ? (compactFileDisplay(lastTool.title, lastTool.locations).primary || lastTool.title)
            : (lastPerm ? this._cleanPermTitle(lastPerm.title, true).slice(0, 72) : '');

        const headerBtn = this._node('button', 'acp-fold-toggle');
        headerBtn.setAttribute('aria-expanded', expanded ? 'true' : 'false');
        headerBtn.dataset.detailKey = group.key;
        const caret = this._node('span', 'acp-fold-caret', expanded ? '▾' : '▸');
        const lead = this._node('span', 'acp-fold-lead');
        const detail = this._node('span', 'acp-fold-detail');
        if (group.mode === 'background_results') {
            lead.textContent = this._tr('acp_fold_background_results', 'Background task results');
            const { timeRange, preview } = this._backgroundGroupSummary(group.items);
            const bgParts = [this._tr('acp_fold_background_count', '{n} updates', { n: group.items.length })];
            if (timeRange) bgParts.push(timeRange);
            if (preview) bgParts.push(preview);
            detail.textContent = bgParts.join(' · ');
            headerBtn.append(caret, lead, detail);
        } else if (group.mode === 'auto_retry') {
            const count = group.retryCount || 1;
            lead.textContent = group.recovered
                ? this._tr('acp_fold_auto_retry_recovered', 'Recovered after {n} retries', { n: count })
                : this._tr('acp_fold_auto_retry', 'Auto-retry');
            const { timeRange } = this._backgroundGroupSummary(group.items);
            const retryParts = [];
            if (!group.recovered) {
                let label = this._tr('acp_fold_auto_retry_count', 'Retried {n} time(s)', { n: count });
                if (group.cancelled) label += ` (${this._tr('acp_fold_auto_retry_cancelled', 'cancelled')})`;
                else if (group.exhausted) label += ` (${this._tr('acp_fold_auto_retry_exhausted', 'exhausted')})`;
                retryParts.push(label);
            }
            if (timeRange) retryParts.push(timeRange);
            detail.textContent = retryParts.join(' · ');
            const statusDot = this._node('span', 'acp-fold-status ' + (group.recovered ? 'done' : 'failed'));
            statusDot.textContent = group.recovered ? '✓' : '!';
            headerBtn.append(caret, lead, detail, statusDot);
        } else {
            const permOnly = tools.length === 0 && thoughts === 0 && perms > 0;
            lead.textContent = group.mode === 'turn_summary'
                ? this._tr('acp_fold_process_label', 'Process')
                : (permOnly
                    ? (permItems.every(p => p.autoApproved)
                        ? this._tr('acp_fold_auto_approvals', 'Auto-approved')
                        : this._tr('acp_fold_approvals', 'Approvals'))
                    : (hasRunning
                        ? this._tr('acp_fold_running_tools', 'Running tools')
                        : this._tr('acp_fold_tool_chain', 'Tool steps')));
            detail.textContent = summaryParts.join(' · ')
                + (group.mode === 'tool_chain' && lastToolTitle ? ` · ${lastToolTitle}` : '');
            const statusDot = this._node('span', 'acp-fold-status ' + (hasFailed ? 'failed' : hasRunning ? 'running' : 'done'));
            statusDot.textContent = hasFailed ? '✕' : hasRunning ? '⋯' : '✓';
            headerBtn.append(caret, lead, detail, statusDot);
        }
        headerBtn.addEventListener('click', () => {
            if (expanded) {
                this.expandedGroups.delete(group.key);
                this.foldPages.delete(group.key);
            } else {
                this.expandedGroups.add(group.key);
            }
            this._withHistoryAnchor(() => this._renderStream(), false);
        });
        wrap.appendChild(headerBtn);

        if (expanded) {
            const body = this._node('div', 'acp-fold-body');
            const footerActions = this._node('div', 'acp-fold-footer-actions');
            if (pages > 1) {
                const go = next => {
                    if (next === page || next < 1 || next > pages) return;
                    if (next === pages) this.foldPages.delete(group.key);
                    else this.foldPages.set(group.key, next);
                    this.autoFollow = false;
                    this._withHistoryAnchor(() => this._renderStream(), false);
                    const row = this._foldGroupRows.get(group.key)?.el;
                    if (!row) return;
                    // Keep the start of the replacement page visible even when
                    // navigating from the footer of a much longer page.
                    const offset = row.getBoundingClientRect().top - this.streamWrap.getBoundingClientRect().top;
                    if (offset < 0) this.streamWrap.scrollTop += offset;
                    this._previousScrollTop = this.streamWrap.scrollTop;
                    this._syncJumpBottomButton();
                };
                const pager = position => {
                    const bar = this._node('div', 'acp-fold-pager');
                    const arrow = (direction, label, glyph, target) => {
                        const btn = this._node('button', 'acp-fold-' + direction, glyph);
                        btn.type = 'button';
                        btn.title = label;
                        btn.setAttribute('aria-label', label);
                        btn.dataset.detailKey = group.key + ':' + position + ':' + direction;
                        btn.disabled = target < 1 || target > pages;
                        btn.addEventListener('click', () => go(target));
                        return btn;
                    };
                    const select = this._node('select', 'acp-fold-page');
                    select.setAttribute('aria-label', this._tr('acp_fold_page', 'Choose page'));
                    select.dataset.detailKey = group.key + ':' + position + ':page';
                    for (let i = 1; i <= pages; i++) {
                        const option = this._node('option', '', i + ' / ' + pages);
                        option.value = String(i);
                        select.appendChild(option);
                    }
                    select.value = String(page);
                    select.addEventListener('change', () => go(Number(select.value)));
                    bar.append(
                        arrow('prev', this._tr('acp_fold_prev', 'Previous page'), '‹', page - 1),
                        select,
                        arrow('next', this._tr('acp_fold_next', 'Next page'), '›', page + 1),
                    );
                    return bar;
                };
                body.appendChild(pager('top'));
                footerActions.appendChild(pager('bottom'));
                let origin;
                body.addEventListener('touchstart', e => {
                    origin = null;
                    if (e.touches.length !== 1 || e.target.closest('select, input, textarea, a, .acp-fold-pager')) return;
                    for (let el = e.target; el && el !== body; el = el.parentElement) {
                        if (el.scrollWidth > el.clientWidth && /auto|scroll/.test(getComputedStyle(el).overflowX)) return;
                    }
                    origin = e.touches[0];
                }, { passive: true });
                body.addEventListener('touchend', e => {
                    if (!origin || e.touches.length || this.doc.getSelection()?.isCollapsed === false) return;
                    const dx = e.changedTouches[0].clientX - origin.clientX;
                    const dy = e.changedTouches[0].clientY - origin.clientY;
                    origin = null;
                    if (Math.abs(dx) >= 50 && Math.abs(dx) > 2 * Math.abs(dy)) go(page + (dx < 0 ? 1 : -1));
                }, { passive: true });
            }
            for (const sub of group.items.slice(start, start + ACP_FOLD_PAGE_SIZE)) {
                body.appendChild(this._renderSingleItem(sub));
            }
            const collapseFoot = this._node('button', 'acp-fold-collapse-btn');
            collapseFoot.textContent = this._tr('acp_fold_collapse', '▴ Collapse details');
            collapseFoot.addEventListener('click', () => {
                this.expandedGroups.delete(group.key);
                this.foldPages.delete(group.key);
                this._withHistoryAnchor(() => this._renderStream(), false);
            });
            footerActions.appendChild(collapseFoot);
            body.appendChild(footerActions);
            wrap.appendChild(body);
        }
        this._foldGroupRows.set(group.key, { sig, el: wrap });
        return wrap;
    }

    _renderQuestionWizard(node) {
        const d = this.doc;
        let st = this.questionStates.get(node.key);
        if (!st) {
            st = {
                activeTab: 0,
                answers: new Map(), // qIdx -> Set<string>
                customText: new Map(), // qIdx -> string
                customSelected: new Set(), // qIdx where custom option is chosen
                submitted: Boolean(node.answeredByUser),
                expandedAfterSubmit: false,
            };
            this.questionStates.set(node.key, st);
        } else if (node.answeredByUser && !st.submitted) {
            st.submitted = true;
        }

        const source = node.toolItem.rawInput;
        const { durationMs } = node.meta;
        const text = node.fromReplyText ? node.meta.text : undefined;
        const time = node.meta.completedAt || node.meta.ts;
        const sameQuestions = st.source === source || (st.card &&
            JSON.stringify(st.questions) === JSON.stringify(node.questions));
        if (st.card && sameQuestions && st.text === text && st.answered === node.answeredByUser) {
            st.source = source;
            if (st.time !== time || st.durationMs !== durationMs) {
                st.card.querySelector('.acp-msg-meta')?.remove();
                const meta = this._renderMsgMeta(time, durationMs);
                if (meta && (!st.submitted || st.expandedAfterSubmit)) st.card.appendChild(meta);
                Object.assign(st, { time, durationMs });
            }
            return st.card;
        }
        const refresh = () => {
            st.card = null;
            this.render();
        };
        const qs = node.questions;
        const singleQuestion = qs.length === 1;
        const submitTabIdx = qs.length;
        if (singleQuestion) st.activeTab = 0;

        const card = this._node('div', 'acp-q-wizard' + (st.submitted ? ' is-submitted' : '') + (singleQuestion ? ' is-single' : ''));
        card.dataset.wizardKey = node.key;
        Object.assign(st, { card, source, questions: qs, text, time, durationMs, answered: node.answeredByUser });

        if (st.submitted && !st.expandedAfterSubmit) {
            const sumBtn = this._node('button', 'acp-fold-toggle');
            const caret = this._node('span', '', '▸');
            const lbl = this._node('span', 'acp-fold-lead');
            lbl.textContent = this._tr('acp_q_answered_summary', 'Questions answered ({n})', { n: qs.length });
            const ok = this._node('span', 'acp-fold-status done', '✓');
            sumBtn.append(caret, lbl, ok);
            sumBtn.addEventListener('click', () => {
                st.expandedAfterSubmit = true;
                refresh();
            });
            card.appendChild(sumBtn);
            return card;
        }

        const getAnswerText = (qIdx) => {
            const picked = Array.from(st.answers.get(qIdx) || []);
            const customVal = (st.customText.get(qIdx) || '').trim();
            if (st.customSelected.has(qIdx) && customVal) picked.push(customVal);
            return picked.join('; ');
        };

        const submitAnswers = async (submitBtn) => {
            if (st.submitted) return;
            const lines = qs.map((q, idx) => {
                const ans = getAnswerText(idx);
                return ans ? `${idx + 1}. ${q.question}\n   -> ${ans}` : null;
            }).filter(Boolean);
            if (!lines.length) return;
            if (submitBtn) submitBtn.disabled = true;
            const ok = await Promise.resolve(this._submitPrompt(lines.join('\n')));
            if (ok) {
                st.submitted = true;
                st.expandedAfterSubmit = false;
                refresh();
            } else if (submitBtn) {
                submitBtn.disabled = false;
            }
        };

        if (!singleQuestion) {
            // Top tab bar: Q1, Q2, ..., Submit (multi-question only)
            const tabBar = this._node('div', 'acp-q-tabs');
            tabBar.setAttribute('role', 'tablist');

            qs.forEach((q, idx) => {
                const tab = d.createElement('button');
                tab.type = 'button';
                tab.role = 'tab';
                const answered = Boolean(getAnswerText(idx));
                tab.className = 'acp-q-tab'
                    + (st.activeTab === idx ? ' active' : '')
                    + (answered ? ' answered' : '');
                tab.setAttribute('aria-selected', st.activeTab === idx ? 'true' : 'false');
                tab.textContent = (answered ? '✓ ' : '') + (q.header || `Q${idx + 1}`);
                tab.addEventListener('click', () => {
                    st.activeTab = idx;
                    refresh();
                });
                tabBar.appendChild(tab);
            });

            const subTab = d.createElement('button');
            subTab.type = 'button';
            subTab.role = 'tab';
            subTab.className = 'acp-q-tab acp-q-tab-submit' + (st.activeTab === submitTabIdx ? ' active' : '');
            subTab.setAttribute('aria-selected', st.activeTab === submitTabIdx ? 'true' : 'false');
            subTab.textContent = this._tr('acp_q_submit_tab', 'Submit');
            subTab.addEventListener('click', () => {
                st.activeTab = submitTabIdx;
                refresh();
            });
            tabBar.appendChild(subTab);

            if (st.submitted) {
                const hideBtn = this._node('button', 'acp-q-collapse-btn', '▾');
                hideBtn.addEventListener('click', () => {
                    st.expandedAfterSubmit = false;
                    refresh();
                });
                tabBar.appendChild(hideBtn);
            }
            card.appendChild(tabBar);
        } else if (st.submitted) {
            const tabBar = this._node('div', 'acp-q-tabs');
            const hideBtn = this._node('button', 'acp-q-collapse-btn', '▾');
            hideBtn.addEventListener('click', () => {
                st.expandedAfterSubmit = false;
                refresh();
            });
            tabBar.appendChild(hideBtn);
            card.appendChild(tabBar);
        }

        const body = this._node('div', 'acp-q-body');

        if (st.activeTab < qs.length) {
            const qIdx = st.activeTab;
            const q = qs[qIdx];
            const heading = this._node('div', 'acp-q-question', q.question);
            if (q.multiSelect) {
                const tag = this._node('span', 'acp-q-multi-tag', this._tr('acp_q_multi_select', 'Multi-select'));
                heading.appendChild(tag);
            }
            body.appendChild(heading);

            const optList = this._node('div', 'acp-q-options');
            const chosenSet = st.answers.get(qIdx) || new Set();
            let singleSubmitBtn = null;

            q.options.forEach((opt) => {
                const isPicked = chosenSet.has(opt.label);
                const optBtn = this._node('button', 'acp-q-option' + (isPicked ? ' selected' : ''));
                optBtn.disabled = st.submitted;

                const topLine = this._node('div', 'acp-q-option-top');
                const marker = this._node('span', 'acp-q-marker');
                marker.textContent = q.multiSelect ? (isPicked ? '☑' : '☐') : (isPicked ? '●' : '○');
                const lbl = this._node('span', 'acp-q-option-label', opt.label);
                topLine.append(marker, lbl);
                if (opt.recommended) {
                    const rec = this._node('span', 'acp-q-rec-badge');
                    rec.textContent = this._tr('acp_q_recommended', 'Recommended');
                    topLine.appendChild(rec);
                }
                optBtn.appendChild(topLine);
                if (opt.description) {
                    const desc = this._node('div', 'acp-q-option-desc');
                    desc.textContent = opt.description;
                    optBtn.appendChild(desc);
                }

                optBtn.addEventListener('click', () => {
                    if (st.submitted) return;
                    const nextSet = new Set(st.answers.get(qIdx) || []);
                    if (q.multiSelect) {
                        if (nextSet.has(opt.label)) nextSet.delete(opt.label);
                        else nextSet.add(opt.label);
                        st.answers.set(qIdx, nextSet);
                    } else {
                        st.answers.set(qIdx, new Set([opt.label]));
                        st.customSelected.delete(qIdx);
                        if (!singleQuestion) {
                            st.activeTab = Math.min(submitTabIdx, qIdx + 1);
                        }
                    }
                    refresh();
                });
                optList.appendChild(optBtn);
            });

            // Extra custom-input option
            const customCard = d.createElement('div');
            const isCustom = st.customSelected.has(qIdx);
            customCard.className = 'acp-q-option acp-q-custom' + (isCustom ? ' selected' : '');
            const customHead = this._node('button', 'acp-q-custom-toggle');
            customHead.disabled = st.submitted;
            const cMarker = this._node('span', 'acp-q-marker');
            cMarker.textContent = q.multiSelect ? (isCustom ? '☑' : '☐') : (isCustom ? '●' : '○');
            const cLbl = this._node('span', '', this._tr('acp_q_other_option', 'Other (custom input)'));
            customHead.append(cMarker, cLbl);
            customHead.addEventListener('click', () => {
                if (st.submitted) return;
                if (q.multiSelect) {
                    if (st.customSelected.has(qIdx)) st.customSelected.delete(qIdx);
                    else st.customSelected.add(qIdx);
                } else {
                    st.answers.set(qIdx, new Set());
                    st.customSelected.add(qIdx);
                }
                refresh();
            });
            customCard.appendChild(customHead);

            if (isCustom || (st.customText.get(qIdx) || '').trim()) {
                const inp = d.createElement('input');
                inp.type = 'text';
                inp.className = 'acp-q-custom-input';
                inp.disabled = st.submitted;
                inp.value = st.customText.get(qIdx) || '';
                inp.placeholder = this._tr('acp_q_custom_placeholder', 'Type your custom answer…');
                inp.addEventListener('input', () => {
                    st.customText.set(qIdx, inp.value);
                    if (inp.value.trim()) {
                        if (!q.multiSelect) st.answers.set(qIdx, new Set());
                        st.customSelected.add(qIdx);
                    }
                    if (singleSubmitBtn) {
                        singleSubmitBtn.disabled = !getAnswerText(qIdx);
                    }
                });
                inp.addEventListener('keydown', (ev) => {
                    if (ev.key === 'Enter' && !ev.isComposing && ev.keyCode !== 229 && inp.value.trim()) {
                        ev.preventDefault();
                        if (singleQuestion) {
                            void submitAnswers(singleSubmitBtn);
                        } else {
                            st.activeTab = Math.min(submitTabIdx, qIdx + 1);
                            refresh();
                        }
                    }
                });
                customCard.appendChild(inp);
            }
            optList.appendChild(customCard);
            body.appendChild(optList);

            if (singleQuestion) {
                if (!st.submitted) {
                    const nav = this._node('div', 'acp-q-nav');
                    singleSubmitBtn = this._node('button', 'acp-q-nav-btn primary');
                    singleSubmitBtn.disabled = !getAnswerText(qIdx);
                    singleSubmitBtn.textContent = this._tr('acp_q_submit_btn', 'Submit answers');
                    singleSubmitBtn.addEventListener('click', () => void submitAnswers(singleSubmitBtn));
                    nav.appendChild(singleSubmitBtn);
                    body.appendChild(nav);
                }
            } else {
                // Footer Next/Prev nav inside multi-question tab
                const nav = this._node('div', 'acp-q-nav');
                if (qIdx > 0) {
                    const prevBtn = this._node('button', 'acp-q-nav-btn', this._tr('acp_q_prev', 'Previous'));
                    prevBtn.addEventListener('click', () => {
                        st.activeTab = qIdx - 1;
                        refresh();
                    });
                    nav.appendChild(prevBtn);
                }
                const nextBtn = this._node('button', 'acp-q-nav-btn primary');
                nextBtn.textContent = qIdx === qs.length - 1
                    ? this._tr('acp_q_review_submit', 'Review & Submit')
                    : this._tr('next', 'Next');
                nextBtn.addEventListener('click', () => {
                    st.activeTab = Math.min(submitTabIdx, qIdx + 1);
                    refresh();
                });
                nav.appendChild(nextBtn);
                body.appendChild(nav);
            }
        } else {
            // Submit review tab (multi-question only)
            const heading = this._node('div', 'acp-q-question');
            heading.textContent = this._tr('acp_q_review_title', 'Review your answers');
            body.appendChild(heading);

            const summaryList = this._node('div', 'acp-q-summary-list');
            let answeredCount = 0;
            qs.forEach((q, idx) => {
                const ans = getAnswerText(idx);
                if (ans) answeredCount++;
                const row = this._node('button', 'acp-q-summary-row');
                const qEl = this._node('div', 'acp-q-summary-q', `${idx + 1}. ${q.question}`);
                const aEl = this._node('div', 'acp-q-summary-a' + (ans ? '' : ' is-missing'));
                aEl.textContent = ans || this._tr('acp_q_unanswered', 'Not answered yet (tap to select)');
                row.append(qEl, aEl);
                row.addEventListener('click', () => {
                    st.activeTab = idx;
                    refresh();
                });
                summaryList.appendChild(row);
            });
            body.appendChild(summaryList);

            if (!st.submitted) {
                const nav = this._node('div', 'acp-q-nav');
                const backBtn = this._node('button', 'acp-q-nav-btn', this._tr('acp_q_prev', 'Previous'));
                backBtn.addEventListener('click', () => {
                    st.activeTab = Math.max(0, qs.length - 1);
                    refresh();
                });
                const submitBtn = this._node('button', 'acp-q-nav-btn primary');
                submitBtn.disabled = answeredCount === 0;
                submitBtn.textContent = this._tr('acp_q_submit_btn', 'Submit answers');
                submitBtn.addEventListener('click', () => void submitAnswers(submitBtn));
                nav.append(backBtn, submitBtn);
                body.appendChild(nav);
            }
        }

        card.appendChild(body);
        const metaEl = this._renderMsgMeta(time, durationMs);
        if (metaEl) card.appendChild(metaEl);
        return card;
    }

    _renderMsgMeta(completedAt, durationMs) {
        const parts = [];
        const clock = formatAcpClockTime(completedAt);
        if (clock) parts.push(clock);
        if (typeof durationMs === 'number' && Number.isFinite(durationMs)) {
            const dur = formatAcpDuration(durationMs);
            if (dur) {
                parts.push(this._tr('acp_msg_elapsed', '⏱ {duration}', { duration: dur }));
            }
        }
        if (!parts.length) return null;
        return this._node('div', 'acp-msg-meta', parts.join(' · '));
    }

    _renderUserBubble(item, canEdit = false) {
        const bubble = this._node('div', 'acp-user-bubble');
        const message = item.text ? this._messageBody(item, item.text) : null;
        if (message) bubble.appendChild(message.body);
        if (Array.isArray(item.attachments) && item.attachments.length) {
            const list = this._node('div', 'acp-user-attachments');
            for (const att of item.attachments) {
                const isImg = att.kind === 'image' || String(att.mime_type || '').toLowerCase().startsWith('image/');
                const remotePath = typeof att.path === 'string' && att.path.trim() ? att.path.trim() : '';
                const localCached = remotePath
                    ? (this._sentInlinePreviews.get(remotePath) || null)
                    : ((att.name && this._sentInlinePreviews.get(att.name)) || null);
                const canLocal = Boolean(localCached && this._canPreviewLocally(localCached));
                const canRemote = Boolean(remotePath && typeof this.openFilePath === 'function');
                let thumbSrc = '';
                if (isImg && canLocal) {
                    // Only render small pre-generated thumbnails in chat bubbles; never bind a
                    // raw full-resolution file via createObjectURL into a 40x40 bubble img.
                    thumbSrc = localCached.previewUrl || localCached._thumbObjectUrl || '';
                }
                const btn = this._node(
                    'button',
                    'acp-user-attach-chip '
                    + (canLocal || canRemote ? 'is-clickable' : 'is-unavailable')
                    + (thumbSrc ? ' has-thumb' : ''),
                );
                if (remotePath) btn.dataset.attachPath = remotePath;
                if (thumbSrc) {
                    const thumb = this._node('img', 'acp-user-attach-thumb');
                    thumb.decoding = 'async';
                    thumb.src = thumbSrc;
                    thumb.alt = att.name || 'image';
                    btn.appendChild(thumb);
                    btn.appendChild(this._node('span', 'acp-attach-name', att.name || att.path || 'image'));
                } else {
                    const label = (isImg ? '🖼 ' : '📎 ') + (att.name || att.path || 'file');
                    btn.appendChild(this._node('span', 'acp-attach-name', label));
                }
                if (canLocal) {
                    btn.title = canRemote
                        ? this._tr('acp_attach_preview_local_or_files', 'Click to preview locally (or open in Files)')
                        : this._tr('acp_attach_preview_local', 'Click to preview locally');
                    btn.addEventListener('click', () => {
                        void this._openLocalAttachmentPreview({ ...localCached, path: remotePath || localCached.path || null }, btn);
                    });
                } else if (canRemote) {
                    btn.title = this._tr('acp_attach_open_in_files', 'Preview in Files: {path}', { path: remotePath });
                    btn.addEventListener('click', () => {
                        this.openFilePath(remotePath);
                    });
                } else {
                    btn.title = this._tr('acp_attach_path_unavailable', 'Attachment cannot be previewed locally or via Files');
                    btn.addEventListener('click', () => {
                        this.showError(this._tr(
                            'acp_attach_preview_missing_remote',
                            'Cannot preview "{name}": no local copy is available and the device file path is unavailable.',
                            { name: att.name || 'file' },
                        ));
                    });
                }
                list.appendChild(btn);
            }
            bubble.appendChild(list);
        }
        if (item.text) {
            bubble.appendChild(this._makeBubbleCopyActions({
                toggle: message.toggle,
                getHtml: message.getHtml,
                getPlain: () => item.text,
                onEdit: canEdit ? () => this._startEditLastMessage(item) : null,
            }));
        }
        return bubble;
    }

    _bindDetailToggle(button, item) {
        button.setAttribute('aria-expanded', String(item.expanded));
        button.dataset.detailKey = item.key;
        button.addEventListener('click', () => {
            item.userToggled = true;
            item.expanded = !item.expanded;
            delete item.detailError;
            this._renderStream();
        });
    }

    _renderTruncatableTextBlock(text, tag, className, item, partKey, opts = null) {
        const full = String(text ?? '');
        const maxChars = (opts && Number.isFinite(opts.maxChars)) ? opts.maxChars : ACP_TOOL_PREVIEW_MAX_CHARS;
        const maxLines = (opts && Number.isFinite(opts.maxLines)) ? opts.maxLines : ACP_TOOL_PREVIEW_MAX_LINES;
        const expandedParts = item._expandedParts || (item._expandedParts = Object.create(null));
        const lines = full.split('\n');
        const tooLong = full.length > maxChars || lines.length > maxLines;
        if (!tooLong) {
            const el = this._node(tag, className);
            el.textContent = full;
            return el;
        }
        let preview = lines.slice(0, maxLines).join('\n');
        if (preview.length > maxChars) {
            preview = preview.slice(0, maxChars);
        }
        const wrap = this._node('div', 'acp-tool-pre-wrap');
        const el = this._node(tag, className);
        const expandLabel = this._tr('acp_tool_show_full', 'Show full content ({lines} lines · {size})', {
            lines: lines.length,
            size: formatCompactFileSize(full.length),
        });
        const collapseLabel = this._tr('acp_tool_collapse', 'Collapse');
        let toggleBtn = null;
        const syncState = () => {
            const expanded = Boolean(expandedParts[partKey]);
            el.textContent = expanded ? full : (preview + '\n…');
            el.classList.toggle('is-expanded', expanded);
            if (toggleBtn) toggleBtn.remove();
            toggleBtn = this._node(
                'button',
                expanded ? 'acp-tool-collapse-btn' : 'acp-tool-expand-more-btn',
                expanded ? collapseLabel : expandLabel,
            );
            toggleBtn.type = 'button';
            toggleBtn.addEventListener('click', () => {
                expandedParts[partKey] = !expandedParts[partKey];
                syncState();
            });
            wrap.appendChild(toggleBtn);
        };
        wrap.appendChild(el);
        syncState();
        return wrap;
    }

    _renderThoughtItem(item) {
        const d = this.doc;
        const wrap = this._node('div', 'acp-thought-block' + (item.expanded ? ' expanded' : ''));
        const toggle = this._node('button', 'acp-thought-toggle');
        const caret = this._node('span', '', item.expanded ? '▾' : '▸');
        const label = d.createElement('span');
        label.textContent = item.sealed
            ? this._tr('acp_thought_done', 'Reasoning')
            : this._tr('acp_thought_live', 'Thinking…');
        toggle.append(caret, label);
        this._bindDetailToggle(toggle, item);
        wrap.appendChild(toggle);
        if (item.expanded && !this._displayDetailStatus(item, wrap)) {
            wrap.appendChild(this._renderTruncatableTextBlock(item.text, 'div', 'acp-thought-body', item, 'thought'));
        }
        return wrap;
    }

    _renderAssistantCard(item) {
        const isBackground = Boolean(item.turnId?.startsWith('background-'));
        const card = this._node('div', `acp-assistant-card${isBackground ? ' is-background' : ''}`);
        if (isBackground) {
            card.appendChild(this._node('div', 'acp-msg-meta acp-bg-result-label', this._tr('acp_background_result', 'Background task result')));
        }
        const { text: cleanText, markers } = extractGoalMarkers(item.text || '');
        const message = cleanText.trim() ? this._messageBody(item, cleanText) : null;
        if (message) card.appendChild(message.body);
        if (markers.length) {
            const markerRow = this._node('div', 'acp-goal-marker-row');
            for (const kind of markers) {
                const isDone = kind === 'complete';
                const badge = this._node(
                    'span',
                    `acp-goal-marker-badge ${isDone ? 'is-complete' : 'is-cancelled'}`,
                    isDone
                        ? `✓ ${this._tr('acp_goal_marker_complete', 'Goal complete')}`
                        : `✕ ${this._tr('acp_goal_marker_cancelled', 'Goal cancelled')}`,
                );
                badge.dataset.goalMarker = kind;
                markerRow.appendChild(badge);
            }
            card.appendChild(markerRow);
        }
        const copySource = cleanText.trim() || String(item.text || '').trim();
        if (copySource) {
            card.appendChild(this._makeBubbleCopyActions({
                toggle: message?.toggle,
                getHtml: () => message?.getHtml() || this._plainTextToRichHtml(copySource),
                getPlain: () => copySource,
            }));
        }
        return card;
    }

    _renderDiffBlock(diffItem, hostItem = null, partKey = '') {
        const diff = computeUnifiedDiff(diffItem.old_text, diffItem.new_text);
        const box = this._node('div', 'acp-diff-card');
        const head = this._node('div', 'acp-diff-header');
        const pathEl = this._node('span', 'acp-diff-path', diffItem.path || 'file');
        if (diffItem.path) pathEl.dataset.filePath = diffItem.path;
        const stats = this._node('span', 'acp-diff-stats');
        if (diff.isNewFile) {
            const badge = this._node('span', 'acp-diff-new-badge', this._tr('acp_diff_new_badge', 'NEW'));
            stats.appendChild(badge);
        }
        if (diff.added > 0) {
            const a = this._node('span', 'acp-diff-stat-add');
            a.textContent = `+${diff.added}`;
            stats.appendChild(a);
        }
        if (diff.removed > 0) {
            const r = this._node('span', 'acp-diff-stat-del');
            r.textContent = `-${diff.removed}`;
            stats.appendChild(r);
        }
        head.append(pathEl, stats);
        box.appendChild(head);

        const body = this._node('div', 'acp-diff-lines');
        const expandedParts = hostItem ? (hostItem._expandedParts || (hostItem._expandedParts = Object.create(null))) : null;
        const truncated = Boolean(expandedParts && partKey && !expandedParts[partKey] && diff.lines.length > ACP_DIFF_PREVIEW_MAX_LINES);
        const renderRow = (row) => {
            const lineEl = this._node('div', `acp-diff-line type-${row.type}`);
            if (row.type === 'skip') {
                lineEl.textContent = row.text;
            } else {
                const gutter = this._node('span', 'acp-diff-gutter');
                gutter.textContent = row.type === 'add' ? '+' : row.type === 'del' ? '-' : ' ';
                const code = this._node('span', 'acp-diff-text', row.text);
                lineEl.append(gutter, code);
            }
            return lineEl;
        };
        const visibleRows = truncated ? diff.lines.slice(0, ACP_DIFF_PREVIEW_MAX_LINES) : diff.lines;
        for (const row of visibleRows) {
            body.appendChild(renderRow(row));
        }
        box.appendChild(body);
        if (truncated) {
            const remaining = diff.lines.length - ACP_DIFF_PREVIEW_MAX_LINES;
            const moreBtn = this._node(
                'button',
                'acp-tool-expand-more-btn',
                this._tr('acp_diff_show_full', 'Show full diff ({remaining} more lines)', { remaining }),
            );
            moreBtn.addEventListener('click', () => {
                expandedParts[partKey] = true;
                for (const row of diff.lines.slice(ACP_DIFF_PREVIEW_MAX_LINES)) {
                    body.appendChild(renderRow(row));
                }
                moreBtn.remove();
            });
            box.appendChild(moreBtn);
        }
        return box;
    }

    _renderToolItem(item) {
        const meta = TOOL_KIND_META[item.toolKind] || TOOL_KIND_META.other;
        const card = this._node('div', `acp-tool-card status-${item.status || 'in_progress'}${item.expanded ? ' expanded' : ''}`);

        const head = this._node('button', 'acp-tool-header');
        const icon = this._node('span', 'acp-tool-icon');
        icon.textContent = meta.icon;

        const hasLoc = Array.isArray(item.locations) && item.locations.length > 0 && item.locations[0].path;
        const isFileTool = hasLoc && ['read', 'edit', 'delete', 'move'].includes(item.toolKind);

        const title = this._node('span', 'acp-tool-title');
        if (isFileTool) {
            const fileDisp = compactFileDisplay(item.title, item.locations);
            title.textContent = fileDisp.primary;
            title.title = fileDisp.fullPath || item.title;
            head.append(icon, title);
            if (fileDisp.secondary) {
                const locEl = this._node('span', 'acp-tool-loc', fileDisp.secondary);
                locEl.title = fileDisp.fullPath || '';
                head.appendChild(locEl);
            }
        } else {
            title.textContent = item.title;
            head.append(icon, title);
            if (hasLoc) {
                const loc = item.locations[0];
                const locEl = this._node('span', 'acp-tool-loc');
                locEl.textContent = compactTailPath(loc.path) + (loc.line ? `:${loc.line}` : '');
                locEl.title = loc.line ? `${loc.path}:${loc.line}` : loc.path;
                head.appendChild(locEl);
            }
        }

        const badge = this._node('span', `acp-tool-status status-${item.status || 'in_progress'}`);
        badge.textContent = item.status === 'completed' ? '✓'
            : item.status === 'failed' ? '✕'
                : '⋯';
        const caret = this._node('span', 'acp-tool-caret', item.expanded ? '▾' : '▸');
        head.append(badge, caret);
        this._bindDetailToggle(head, item);
        card.appendChild(head);

        if (item.expanded && !this._displayDetailStatus(item, card)) {
            const body = this._node('div', 'acp-tool-body');
            if (hasLoc) {
                const locRow = this._node('div', 'acp-tool-full-locs');
                for (const loc of item.locations) {
                    const chip = this._node('button', 'acp-tool-loc-btn');
                    chip.textContent = loc.line ? `${loc.path}:${loc.line}` : loc.path;
                    if (loc.path) chip.dataset.filePath = loc.path;
                    if (loc.line) chip.dataset.fileLine = String(loc.line);
                    chip.addEventListener('click', () => {
                        if (this.openFilePath && loc.path) this.openFilePath(loc.path, loc.line || null);
                    });
                    locRow.appendChild(chip);
                }
                body.appendChild(locRow);
            }
            if (item.rawInput !== null && item.rawInput !== undefined) {
                const rawInputText = typeof item.rawInput === 'string'
                    ? item.rawInput
                    : JSON.stringify(item.rawInput, null, 2);
                body.appendChild(this._renderTruncatableTextBlock(rawInputText, 'pre', 'acp-tool-pre', item, 'input'));
            }
            (item.content || []).forEach((c, idx) => {
                if (c.type === 'diff') {
                    body.appendChild(this._renderDiffBlock(c, item, `diff-${idx}`));
                } else if (c.type === 'text' && c.text) {
                    body.appendChild(this._renderTruncatableTextBlock(c.text, 'pre', 'acp-tool-pre acp-tool-output', item, `content-${idx}`));
                }
            });
            if (item.rawOutput !== null && item.rawOutput !== undefined && (!item.content || !item.content.length)) {
                const rawOutputText = typeof item.rawOutput === 'string'
                    ? item.rawOutput
                    : JSON.stringify(item.rawOutput, null, 2);
                body.appendChild(this._renderTruncatableTextBlock(rawOutputText, 'pre', 'acp-tool-pre acp-tool-output', item, 'output'));
            }
            if (body.childNodes.length > 0) card.appendChild(body);
        }
        return card;
    }

    _sendPermissionDecision(item, optionId, cancelled) {
        if (item.resolved || item.submitting || this.inSnapshot || this._historyRecovering
            || this.pendingPerms.get(item.requestId) !== item) return;
        item.submitting = true;
        this.render();
        const res = this.sendCommand({
            op: 'permission',
            request_id: item.requestId,
            option_id: optionId || null,
            cancelled: !!cancelled,
        });
        const unlockOnFail = () => {
            if (!item.resolved && this.pendingPerms.get(item.requestId) === item) {
                item.submitting = false;
                this.showError(this._tr('acp_send_failed', 'Failed to send response; try again once reconnected.'));
                this.render();
            }
        };
        if (res === false) {
            unlockOnFail();
        } else if (res && typeof res.then === 'function') {
            res.then(ok => { if (ok === false) unlockOnFail(); }).catch(unlockOnFail);
        }
    }

    _renderPermissionItem(item) {
        const d = this.doc;
        if (!item.resolved && this.pendingPerms.get(item.requestId) !== item) {
            return this._node('div', 'acp-perm-card resolved', item.title);
        }
        const collapsed = Boolean(item.resolved && !item.expanded);
        const card = d.createElement('div');
        card.className = 'acp-perm-card'
            + (item.resolved ? ' resolved' : ' pending')
            + (collapsed ? ' collapsed' : '');
        card.dataset.requestId = item.requestId;

        const badgeText = item.resolved
            ? (item.outcome === 'selected'
                ? (item.rejected
                    ? this._tr('acp_perm_rejected', 'Rejected')
                    : (item.autoApproved
                        ? (item.autoApprovedMode === 'auto_edit'
                            ? this._tr('acp_perm_auto_edit_approved', 'Auto-approved (Auto-Edit)')
                            : this._tr('acp_perm_yolo_approved', 'YOLO approved'))
                        : this._tr('acp_perm_approved', 'Approved')))
                : this._tr('acp_perm_cancelled', 'Cancelled'))
            : this._tr('acp_perm_needed', 'Approval required');

        if (collapsed) {
            const summaryBtn = this._node('button', 'acp-perm-summary-row');
            const badge = this._node('span', 'acp-perm-badge');
            badge.textContent = badgeText;
            const title = this._node('span', 'acp-perm-title');
            title.textContent = this._cleanPermTitle(item.title, true);
            const note = this._node('span', 'acp-perm-resolved-note', item.optionName || '');
            const caret = this._node('span', 'acp-tool-caret', '▸');
            summaryBtn.append(badge, title);
            if (item.optionName) summaryBtn.appendChild(note);
            summaryBtn.appendChild(caret);
            summaryBtn.addEventListener('click', () => {
                item.expanded = true;
                this.render();
            });
            card.appendChild(summaryBtn);
            return card;
        }

        const head = d.createElement(item.resolved ? 'button' : 'div');
        if (item.resolved) {
            head.type = 'button';
            head.className = 'acp-perm-header acp-perm-header-btn';
            head.addEventListener('click', () => {
                item.expanded = false;
                this.render();
            });
        } else {
            head.className = 'acp-perm-header';
        }
        const badge = this._node('span', 'acp-perm-badge');
        badge.textContent = badgeText;
        const cleanTitle = this._cleanPermTitle(item.title, false);
        const titleLines = cleanTitle.split('\n');
        const titleIsLong = titleLines.length > 3 || cleanTitle.length > 220;
        const title = this._node('span', titleIsLong ? 'acp-perm-title is-clamped' : 'acp-perm-title');
        title.textContent = titleIsLong ? this._cleanPermTitle(item.title, true) : cleanTitle;
        head.append(badge, title);
        if (item.resolved) {
            const caret = this._node('span', 'acp-tool-caret');
            caret.style.marginLeft = 'auto';
            caret.textContent = '▾';
            head.appendChild(caret);
        }
        card.appendChild(head);

        if (item.locations && item.locations.length) {
            const locs = this._node('div', 'acp-perm-locs');
            for (const loc of item.locations) {
                const chip = this._node('span', 'acp-tool-loc', loc.line ? `${loc.path}:${loc.line}` : loc.path);
                locs.appendChild(chip);
            }
            card.appendChild(locs);
        }

        const rawInputText = (item.rawInput !== null && item.rawInput !== undefined)
            ? (typeof item.rawInput === 'string'
                ? item.rawInput
                : JSON.stringify(item.rawInput, null, 2))
            : null;
        const permPreviewOpts = { maxLines: 8, maxChars: 512 };
        if (titleIsLong && (!rawInputText || !rawInputText.includes(cleanTitle.slice(0, 80)))) {
            card.appendChild(this._renderTruncatableTextBlock(cleanTitle, 'pre', 'acp-tool-pre acp-perm-pre', item, 'perm-title', permPreviewOpts));
        }

        if (rawInputText !== null) {
            card.appendChild(this._renderTruncatableTextBlock(rawInputText, 'pre', 'acp-tool-pre acp-perm-pre', item, 'perm-input', permPreviewOpts));
        }

        for (let idx = 0; idx < (item.content || []).length; idx++) {
            const c = item.content[idx];
            if (c.type === 'diff') {
                card.appendChild(this._renderDiffBlock(c));
            } else if (c.type === 'text' && c.text) {
                card.appendChild(this._renderTruncatableTextBlock(c.text, 'pre', 'acp-tool-pre acp-perm-pre', item, `perm-content-${idx}`, permPreviewOpts));
            }
        }

        if (item.resolved) {
            const foot = this._node('div', 'acp-perm-resolved-note');
            foot.textContent = item.optionName
                ? `${badge.textContent}: ${item.optionName}`
                : badge.textContent;
            card.appendChild(foot);
        } else {
            const actions = this._node('div', 'acp-perm-actions');
            for (const opt of item.options || []) {
                const btn = d.createElement('button');
                btn.type = 'button';
                const isAllow = String(opt.kind || '').startsWith('allow');
                const isAlways = String(opt.kind || '').includes('always');
                btn.className = 'acp-perm-btn ' + (isAllow ? (isAlways ? 'allow-always' : 'allow') : 'reject');
                btn.textContent = opt.name || opt.option_id;
                btn.disabled = item.submitting || this.inSnapshot || this._historyRecovering;
                btn.addEventListener('click', () => this._sendPermissionDecision(item, opt.option_id, false));
                actions.appendChild(btn);
            }
            if (!item.options || !item.options.length) {
                const cancelBtn = this._node('button', 'acp-perm-btn reject', this._tr('cancel', 'Cancel'));
                cancelBtn.disabled = item.submitting || this.inSnapshot || this._historyRecovering;
                cancelBtn.addEventListener('click', () => this._sendPermissionDecision(item, null, true));
                actions.appendChild(cancelBtn);
            }
            card.appendChild(actions);
        }
        return card;
    }

    _renderPermTray() {
        if (this.pendingPerms.size === 0) {
            this.permTray.hidden = true;
            return;
        }
        this.permTray.hidden = false;
        const first = this.pendingPerms.values().next().value;
        this.permTray.textContent = '';
        const cleanTitle = this._cleanPermTitle(first.title, true);
        const displayTitle = cleanTitle.length > 240 ? `${cleanTitle.slice(0, 240)}…` : cleanTitle;
        const text = this._node('span', 'acp-perm-tray-text');
        text.textContent = this._tr('acp_perm_tray_label', 'Approval needed: {title}', { title: displayTitle });
        if (cleanTitle) text.title = cleanTitle;
        const jumpBtn = this._node('button', 'acp-perm-tray-btn', this._tr('acp_perm_review', 'Review'));
        jumpBtn.addEventListener('click', () => {
            const card = this.stream.querySelector(`.acp-perm-card[data-request-id="${CSS.escape ? CSS.escape(first.requestId) : first.requestId}"]`);
            if (card && typeof card.scrollIntoView === 'function') {
                card.scrollIntoView({ behavior: 'smooth', block: 'center' });
            } else {
                this._scrollToBottom(true);
            }
        });
        this.permTray.append(text, jumpBtn);
    }

    _scrollToBottom(smooth) {
        if (!this.streamWrap) return;
        try {
            if (smooth && typeof this.streamWrap.scrollTo === 'function') {
                this.streamWrap.scrollTo({ top: this.streamWrap.scrollHeight, behavior: 'smooth' });
            } else {
                this.streamWrap.scrollTop = this.streamWrap.scrollHeight;
            }
        } catch (_) {
            this.streamWrap.scrollTop = this.streamWrap.scrollHeight;
        }
    }

    destroy() {
        this.flushDraft();
        this._clearSendingPromptState();
        this._composerResizeObserver?.disconnect();
        this._composerResizeObserver = null;
        this._closeSidePanel();
        this._goalObserver?.disconnect();
        if (this._loginActive && !this._loginTicket) this._loginCommand('cancel');
        clearTimeout(this._loginTimer);
        this._loginOutput = '';
        this.loginPanel.replaceChildren();
        clearInterval(this._taskClock);
        this._taskPanel?.dismiss();
        clearTimeout(this._newSessionRequest);
        clearTimeout(this._quotaRefreshTimer);
        clearTimeout(this._pointLongPressTimer);
        this._pointLongPressTimer = null;
        this._destroyed = true;
        this._clearInsertChoice();
        this._archiveExport?.abort();
        this._history.cancel();
        this._clearSyncWatchdog();
        this._clearSnapshotStallWatchdog();
        this._clearTransientStateProbe();
        this._clearAutoAgentReload();
        _liveAcpViews.delete(this);
        this._stopStartupTimer();
        if (!this._cacheDisabled) {
            this._discardIncompleteSnapshot();
            this._scheduleCacheFlush(true);
        }
        if (this._cacheFlushTimer) {
            clearTimeout(this._cacheFlushTimer);
            this._cacheFlushTimer = null;
        }
        if (this._resyncTimer) {
            clearTimeout(this._resyncTimer);
            this._resyncTimer = null;
        }
        if (this._goalUndoTimer) {
            clearTimeout(this._goalUndoTimer);
            this._goalUndoTimer = null;
        }
        if (this._submenuCloseTimer) {
            clearTimeout(this._submenuCloseTimer);
            this._submenuCloseTimer = null;
        }
        if (this._copyTooltipTimer) {
            clearTimeout(this._copyTooltipTimer);
            this._copyTooltipTimer = null;
        }
        if (this._copyTooltipEl) {
            this._copyTooltipEl.remove();
            this._copyTooltipEl = null;
        }
        if (this._retryCountdownTimer) {
            clearInterval(this._retryCountdownTimer);
            this._retryCountdownTimer = null;
        }
        if (this._stopPendingTimer) {
            clearTimeout(this._stopPendingTimer);
            this._stopPendingTimer = null;
        }
        this._hideAtPopup();
        this._atDirCache.clear();
        this._closeLocalAttachmentPreview();
        for (const cached of this._sentInlinePreviews.values()) {
            if (cached?._thumbObjectUrl) {
                try { URL.revokeObjectURL(cached._thumbObjectUrl); } catch (_) {}
                cached._thumbObjectUrl = null;
            }
        }
        this._closePopup();
        this.hostEl.textContent = '';
        this.hostEl.remove?.();
    }
}
