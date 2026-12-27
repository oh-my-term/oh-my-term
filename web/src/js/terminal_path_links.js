// Boundary set for terminal path links. xterm-style ASCII whitespace and
// punctuation, extended with the CJK counterparts (same ranges the URL link
// regex uses, see terminal_runtime.js): the General Punctuation run
// –-… (en/em dash — incl. the Chinese em dash ——, curly quotes,
// ellipsis …), CJK punctuation （。，「」【】), and fullwidth ASCII （）：！～
// (U+FF01–FF5E is exactly the ASCII set shifted). CJK ideographs stay allowed
// so Chinese paths (/home/用户/配置.json) still match in full.
const CJK_BOUNDARY = '\\u2013-\\u2026\\u3000-\\u303F\\uFF01-\\uFF5E';
const PATH_BOUNDARY_BODY = '\\s"\'`<>(){}\\[\\]\\u2500-\\u257F' + CJK_BOUNDARY;
const PATH_BOUNDARY = new RegExp('[' + PATH_BOUNDARY_BODY + ']');
const PATH_TOKEN = new RegExp('[^' + PATH_BOUNDARY_BODY + ']+', 'g');

// Explicitly-anchored paths: absolute, home-relative, explicit relative.
const EXPLICIT_PATH_PREFIX = /^(?:\/|\\\\|(?:~|\.\.?)[\\/])/;
const WINDOWS_DRIVE_ABSOLUTE = /^[A-Za-z]:[\\/]/;

export function pathAnchoredOrShaped(candidate) {
    if (!candidate) return false;
    if (WINDOWS_DRIVE_ABSOLUTE.test(candidate)) return true;
    if (/^[a-z][a-z0-9+.-]*:/i.test(candidate)) return false;
    if (EXPLICIT_PATH_PREFIX.test(candidate)) return true;
    // Require a letter to exclude dates/versions and skip common prose
    // tokens. A directory separator or a filename extension is enough.
    if (!/\p{L}/u.test(candidate) || /^(?:and\/or|tcp\/ip)$/i.test(candidate)) return false;
    return /[\\/]/.test(candidate) || /\.[\p{L}_][\p{L}\p{N}_-]*$/u.test(candidate);
}

function pathTokenMatch(text) {
    let candidate = text.replace(/(?::\d+)*[,:;.]*$/, '');
    let offset = 0;
    if (candidate.startsWith('@') && candidate.length > 2) {
        const rest = candidate.slice(1);
        if (EXPLICIT_PATH_PREFIX.test(rest) || WINDOWS_DRIVE_ABSOLUTE.test(rest)) {
            candidate = rest;
            offset = 1;
        }
    }
    return pathAnchoredOrShaped(candidate) ? { path: candidate, offset } : null;
}

function pathToken(text) {
    return pathTokenMatch(text)?.path || null;
}

export function* terminalPathTokens(text) {
    for (const { 0: token, index } of text.matchAll(PATH_TOKEN)) {
        const match = pathTokenMatch(token);
        if (match) yield { path: match.path, token, index: index + match.offset };
    }
}

export function pathAtLineColumn(lineText, col) {
    if (!lineText || col < 0 || col >= lineText.length || PATH_BOUNDARY.test(lineText[col])) return null;
    let start = col;
    while (start > 0 && !PATH_BOUNDARY.test(lineText[start - 1])) start--;
    let end = col + 1;
    while (end < lineText.length && !PATH_BOUNDARY.test(lineText[end])) end++;
    const match = pathTokenMatch(lineText.slice(start, end));
    if (!match) return null;
    const matchStart = start + match.offset;
    return { path: match.path, start: matchStart, end: matchStart + match.path.length };
}

export function resolveFilesPath(path, cwd) {
    if (!path || path === '~' || /^(?:\/|\\\\|~[\\/])/.test(path)
        || WINDOWS_DRIVE_ABSOLUTE.test(path)) return path;
    if (path === '.') return cwd;
    // Windows paths may carry either separator. A single leading backslash
    // is rooted on the current drive.
    const drive = cwd.match(/^([A-Za-z]:)(?:[\\/]|$)/)?.[1];
    if (drive && path.startsWith('\\')) return drive + path;
    const sep = drive ? '\\' : '/';
    const base = drive ? cwd.replace(/[\\/]+$/, '') : cwd.replace(/\/+$/, '');
    const relative = path.replace(drive ? /^\.[\\/]/ : /^\.\//, '');
    return base + sep + relative;
}

export function normalizeTerminalPath(app, path, sid = app.currentSessionId) {
    const session = (app.sessions || []).find(s => s.id === sid) || {};
    const fallback = app._splitView ? app._getFilesInstance?.(sid)?.fileManagerPath : app.fileManagerPath;
    return resolveFilesPath(path, session.cwd || fallback || '~');
}

export function terminalFileLinkPath(uri) {
    if (typeof uri !== 'string') return null;
    try {
        if (/^file:\/\//i.test(uri)) {
            const url = new URL(uri);
            if ((url.hostname && url.hostname !== 'localhost') || url.search) return null;
            const path = decodeURIComponent(url.pathname).replace(/^\/(?=[A-Za-z]:\/)/, '');
            return path && !/[\u0000-\u001f\u007f]/.test(path) ? path : null;
        }
        if (/^sandbox:/i.test(uri)) {
            let rest = uri.slice('sandbox:'.length);
            if (rest.startsWith('///')) rest = rest.slice(2);
            else if (/^\/\/localhost\//i.test(rest)) rest = rest.slice('//localhost'.length);
            else if (rest.startsWith('//')) return null;
            if (!rest.startsWith('/')) return null;
            const path = decodeURIComponent(rest.split('#')[0]).replace(/^\/(?=[A-Za-z]:\/)/, '');
            return path && !/[\u0000-\u001f\u007f]/.test(path) ? path : null;
        }
        const path = decodeURIComponent(uri);
        return pathAnchoredOrShaped(path) && !/[\u0000-\u001f\u007f]/.test(path) ? path : null;
    } catch (_) { return null; }
}

// #223: does a COMPLETED selection name a single path? Blank rows are
// dropped (a wrapped path is one real line plus spill rows), every other
// row but one disqualifies the selection (two content lines are prose, and
// folding them into one token would fabricate a path), then the survivor is
// trimmed with the same boundary family pathAtLineColumn uses.
export function pathLikeSelectionText(text) {
    if (!text) return null;
    const rows = String(text).split(/\r?\n/)
        .map((row) => row.trim())
        .filter((row) => row.length > 0);
    if (rows.length !== 1) return null;
    const tokens = [...rows[0].matchAll(PATH_TOKEN)];
    return tokens.length === 1 ? pathToken(tokens[0][0]) : null;
}

// Wide glyphs (CJK, emoji) occupy two buffer cells but a single string unit
// in translateToString(), so string indexes and cell columns diverge by one
// per wide glyph. Link ranges and click lookups must convert between the two
// (same walk xterm's own web-links addon does in _mapStrIdx).
export function cellIndexAtStringIndex(bufferLine, strIdx) {
    let chars = 0;
    for (let x = 0; ; x++) {
        if (chars >= strIdx) return x;
        const cell = bufferLine.getCell(x);
        if (!cell) return x;
        if (cell.getWidth() > 0) chars += cell.getChars().length || 1;
    }
}

export function stringIndexAtCell(bufferLine, cellIdx) {
    let chars = 0;
    for (let x = 0; x < cellIdx; x++) {
        const cell = bufferLine.getCell(x);
        if (!cell) break;
        if (cell.getWidth() > 0) chars += cell.getChars().length || 1;
    }
    return chars;
}

// Map a string-index range (e.g. word bounds from walkWordBounds over
// translateToString output) to the cell range that term.select() and the
// drag handles need. endCell is an EXCLUSIVE boundary: when the last glyph
// of the range is wide, cellIndexAtStringIndex(strEnd) lands on its
// continuation cell (width 0) — the boundary is one past it.
export function cellRangeForStringRange(bufferLine, strStart, strEnd) {
    let startCell = cellIndexAtStringIndex(bufferLine, strStart);
    // Symmetric continuation fix on the start side: when strStart directly
    // follows a wide glyph (e.g. a U+3000 wide space — both wide AND a
    // word separator), cellIndexAtStringIndex lands on that glyph's
    // continuation cell instead of the word's lead cell.
    const head = bufferLine.getCell(startCell);
    if (head && head.getWidth() === 0) startCell += 1;
    let endCell = cellIndexAtStringIndex(bufferLine, strEnd);
    const tail = bufferLine.getCell(endCell);
    if (tail && tail.getWidth() === 0) endCell += 1;
    return { startCell, endCell };
}

const pendingTerminalPaths = new WeakMap();

export function navigateTerminalPath(app, path, sid = app.currentSessionId, { live = false, line = null, endLine = null } = {}) {
    const previous = pendingTerminalPaths.get(app);
    previous?.dialog?.close();
    pendingTerminalPaths.delete(app);
    if (!path) return false;
    const jumpOpts = (line || endLine) ? { line, endLine } : undefined;
    if (resolveFilesPath(path, '') === path) return openTerminalPath(app, path, sid, jumpOpts);
    if (!sid) return false;
    const view = app._splitView;
    const pane = view?.panes.get(sid);
    const request = {};
    pendingTerminalPaths.set(app, request);
    const stillCurrent = () => pendingTerminalPaths.get(app) === request
        && app._splitView === view
        && (pane ? view.panes.get(sid) === pane : app.currentSessionId === sid);
    void (async () => {
        const result = await resolveTerminalPathOnDevice(app, sid, path);
        if (!stillCurrent()) return;
        const matches = result?.matches || [];
        const match = matches.length === 1 && matches[0];
        const target = match && match.foreground && result.complete && live
            ? match.path : await chooseTerminalPath(app, sid, path, matches, request);
        if (target && stillCurrent()) openTerminalPath(app, target, sid, jumpOpts);
    })().finally(() => {
        if (pendingTerminalPaths.get(app) === request) pendingTerminalPaths.delete(app);
    });
    return true;
}

function resolveTerminalPathOnDevice(app, sid, path) {
    const conn = app._fileSurfaceWs?.(sid);
    if (!conn || conn.readyState !== WebSocket.OPEN) return null;
    return new Promise(resolve => {
        const timer = setTimeout(() => resolve(null), 2500);
        const sent = app._fileSend({ type: 'file_resolve_terminal_path', session_id: sid, cwd: path }, reply => {
            clearTimeout(timer);
            try {
                const result = JSON.parse(reply.data);
                const matches = result.matches.filter(item => item && typeof item.path === 'string'
                    && item.path.startsWith('/') && !/[\u0000-\u001f\u007f]/.test(item.path)).slice(0, 24);
                resolve({ matches, complete: result.complete === true });
            } catch (_) { resolve(null); }
        }, conn);
        if (sent === false) {
            clearTimeout(timer);
            resolve(null);
        }
    });
}

function chooseTerminalPath(app, sid, path, matches, request) {
    const make = (tag, text) => {
        const element = document.createElement(tag);
        if (text) element.textContent = text;
        return element;
    };
    const dialog = request.dialog = make('dialog');
    dialog.className = 'modal-content terminal-path-dialog';
    const title = app.t('terminal_path_choose', { path });
    dialog.setAttribute('aria-label', title);
    const candidates = make('div');
    candidates.className = 'terminal-path-candidates';
    let chosen;
    const choose = target => {
        chosen = target;
        dialog.close();
    };
    for (const match of matches) {
        const button = make('button');
        button.className = 'modal-btn terminal-path-candidate';
        button.append(make('span', match.path), make('small',
            app.t(match.foreground ? 'terminal_path_foreground' : 'terminal_path_background',
                { process: typeof match.process === 'string' ? match.process : '' })));
        button.addEventListener('click', () => choose(match.path));
        candidates.append(button);
    }
    const form = make('form');
    const label = make('label', app.t('terminal_path_base'));
    const input = make('input');
    input.type = 'text';
    input.value = normalizeTerminalPath(app, '.', sid);
    input.spellcheck = false;
    label.append(input);
    const output = make('output');
    const actions = make('div');
    actions.className = 'modal-actions';
    const cancel = make('button', app.t('cancel'));
    cancel.className = 'modal-btn';
    cancel.type = 'button';
    cancel.autofocus = true;
    cancel.addEventListener('click', () => dialog.close());
    const open = make('button', app.t('files_open'));
    open.type = 'submit';
    open.className = 'modal-btn primary';
    const sync = () => {
        const base = input.value.trim();
        open.disabled = !base || resolveFilesPath(base, '') !== base;
        output.textContent = open.disabled ? '' : resolveFilesPath(path, base);
    };
    input.addEventListener('input', sync);
    form.addEventListener('submit', event => {
        event.preventDefault();
        if (!open.disabled) choose(output.textContent);
    });
    sync();
    actions.append(cancel, open);
    form.append(label, output, actions);
    dialog.append(make('h3', title), candidates, form);
    document.body.append(dialog);
    const unregister = app._registerPopupEscape?.(dialog, () => dialog.close());
    return new Promise(resolve => {
        dialog.addEventListener('close', () => {
            unregister?.();
            dialog.remove();
            request.dialog = null;
            resolve(chosen);
        }, { once: true });
        dialog.showModal();
    });
}

function openTerminalPath(app, path, sid, jumpOpts) {
    // Desktop shells use the floating Files panel.
    if (sid && app._filesPanelAvailable?.()) {
        const opened = app._splitView
            ? app.openFilesPanel({ skipSeed: true, sessionId: sid })
            : app.openFilesPanel({ skipSeed: true });
        if (opened === false) return true;
        app._renderSplitChrome?.();
    } else {
        app.switchView('files');
        const state = app._fileState?.();
        if (state) state._openedFromSession = true;
    }
    return navigateFilesPath(app, path, jumpOpts);
}

export function navigateFilesPath(app, path, jumpOpts) {
    // Pin the session THIS click belongs to: the async probe below must
    // never land its callback on a DIFFERENT session than the one whose
    // terminal the path was read from.
    const currentFilesSession = () => app._fileSurfaceSessionId?.() || app.currentSessionId;
    const sid = currentFilesSession();

    // Navigation sequence: bump on EVERY accepted navigation (the dir /
    // cached-hit branches included) — a newer click must supersede any
    // in-flight probe, whose callback compares against this counter.
    // Closing/deactivating the Files surface bumps it too (files.js).
    const state = app._fileState?.() || app;
    const navSeq = state._filesPathNavSeq = (state._filesPathNavSeq || 0) + 1;

    // A trailing separator names a directory; otherwise a cached item or
    // a one-shot file_list probe distinguishes directories from files.
    if (path.endsWith('/') || (WINDOWS_DRIVE_ABSOLUTE.test(path) && path.endsWith('\\'))) {
        // Preserve Windows drive roots: "C:" alone names the current drive directory.
        app.fileListDir(/^[A-Za-z]:[\\/]$/.test(path) ? path : path.replace(/\/+$/, '') || '/');
    } else {
        const item = state._currentFileItems?.[path];
        if (item) {
            if (app._fileItemActsAsDir?.(item) ?? item.is_dir) app.fileListDir(path);
            else if (jumpOpts) app.fileOpen(path, false, jumpOpts);
            else app.fileOpen(path);
        } else if (typeof app._fileSend === 'function' && sid) {
            app._fileSend({ type: 'file_list', session_id: sid, cwd: path }, (msg) => {
                if (currentFilesSession() !== sid || navSeq !== state._filesPathNavSeq) return;
                if (msg && !msg.error) app.fileListDir(path);
                else if (jumpOpts) app.fileOpen(path, false, jumpOpts);
                else app.fileOpen(path);
            });
        } else if (jumpOpts) {
            app.fileOpen(path, false, jumpOpts);
        } else {
            app.fileOpen(path);
        }
    }
    return true;
}

export function terminalPathLinkProvider(app, term, sessionId) {
    return {
        provideLinks(line, callback) {
            const bufferLine = term.buffer.active.getLine(line - 1);
            const text = bufferLine ? bufferLine.translateToString(true) : '';
            const links = [];
            for (const { path, index } of terminalPathTokens(text)) {
                // String indexes → cell columns: xterm link ranges are cell
                // based, and wide glyphs shift the two by one cell each.
                const { startCell, endCell } =
                    cellRangeForStringRange(bufferLine, index, index + path.length);
                links.push({
                    text: path,
                    range: {
                        start: { x: startCell + 1, y: line },
                        end: { x: endCell, y: line },
                    },
                    activate(event) {
                        if (!event || event.ctrlKey || event.metaKey) {
                            const buffer = term.buffer.active;
                            const live = buffer.type === 'normal' && buffer.viewportY === buffer.baseY
                                && line - 1 >= buffer.baseY && line - 1 <= buffer.baseY + buffer.cursorY;
                            navigateTerminalPath(app, path, app._splitView ? sessionId : app.currentSessionId, { live });
                        }
                    },
                });
            }
            callback(links);
        },
    };
}
