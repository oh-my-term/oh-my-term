// Per-session download tasks (user feedback 2026-10-19): the Downloading
// modal collapses to a progress indicator on the session row so a large
// download no longer blocks the app. One ACTIVE task per session, sessions
// independent; collapse/X/ESC keep the task running — only the explicit
// "cancel download" stops it.

import { describe, it, expect } from 'vitest';
import { readSource } from './helpers/source.js';

const filesSrc = readSource('js/files.js');
const terminalSrc = readSource('js/terminal.js');
const sessionsSrc = readSource('js/sessions.js');
const appSrc = readSource('js/app.js');
const i18nSrc = readSource('js/i18n.js');
const stylesSrc = readSource('styles.css');

function extractMethod(src, signature) {
    const start = src.indexOf(signature);
    if (start < 0) return null;
    const bodyStart = src.indexOf('{', src.indexOf(')', start));
    let depth = 0;
    for (let i = bodyStart; i < src.length; i++) {
        if (src[i] === '{') depth++;
        else if (src[i] === '}') {
            depth--;
            if (depth === 0) return src.slice(bodyStart, i + 1);
        }
    }
    return null;
}

describe('per-session download tasks (collapse to the session row)', () => {
    it('the task map lives on the app; fileDownload no longer touches the global transfer lock', () => {
        expect(appSrc).toMatch(/this\._downloadTasks = new Map\(\);/);
        const dl = extractMethod(filesSrc, 'async fileDownload(path) {');
        expect(dl).toBeTruthy();
        // One ACTIVE task per session; terminal badges don't hold the slot.
        expect(dl).toMatch(/this\._downloadTasks\.get\(sessionId\)/);
        expect(dl).toMatch(/this\._downloadTaskActive\(existing\)/);
        // Upload/download stay mutually exclusive PER SESSION (the lock
        // records its session) — other sessions download freely.
        expect(dl).toMatch(/this\._pendingTransfer\.sessionId === sessionId/);
        // Downloads never set/clear the global lock themselves.
        expect(dl).not.toMatch(/this\._pendingTransfer = /);
        // Fire-and-forget: the app stays usable while the task drives views.
        expect(dl).toMatch(/this\._runDownloadTask\(task, bridgeInvoke\);/);
        expect(dl).not.toMatch(/await this\._runDownloadTask/);
    });

    it('_fetchFileBytes carries explicit ownership: session-pinned ws, AbortSignal, per-session pull registry, single finish() exit', () => {
        const body = extractMethod(filesSrc, 'async _fetchFileBytes(path, opts = {}) {');
        expect(body).toBeTruthy();
        expect(body).toContain('const sessionId = opts.sessionId || this._fileSurfaceSessionId();');
        expect(body).toContain('opts.ws || (entry && entry.ws)');
        expect(body).toContain('sessionId === this._fileSurfaceSessionId() ? this._fileSurfaceWs() : null');
        expect(body).toContain('opts.signal || null');
        expect(body).toContain('this._filePullsBySession.get(sessionId)');
        // One exit point cleans watchdog + both callbacks + the signal
        // listener + the pull registry, resolves once, and sends the device
        // a transfer cancel on error.
        expect(body).toMatch(/let settled = false;/);
        expect(body).toMatch(/signal\.removeEventListener\('abort', onAbort\)/);
        expect(body).toMatch(/pulls\.delete\(transferId\)/);
        expect(body).toMatch(/this\._sendTransferCancel\(sessionId, transferId/);
        // The global flag and the global lock are gone from the pull path.
        expect(body).not.toMatch(/this._downloadCancelled/);
        expect(body).not.toMatch(/_pendingTransfer/);
    });

    it('chunked replies dispatch BEFORE the current-session filter (a collapsed background download keeps receiving)', () => {
        const dispatch = terminalSrc.indexOf('this._handleChunkedTransferMessage && this._handleChunkedTransferMessage(msg)');
        const filter = terminalSrc.indexOf('if (isCurrent || (this._pasteActiveBySession');
        expect(dispatch).toBeGreaterThan(-1);
        expect(filter).toBeGreaterThan(-1);
        expect(dispatch).toBeLessThan(filter);
    });

    it('disconnect cleanup is session-scoped: pulls abort via their own finish, the upload lock checks ITS session', () => {
        const body = extractMethod(filesSrc, '_abortPendingTransferOnDisconnect(sessionId, reason) {');
        expect(body).toBeTruthy();
        expect(body).toMatch(/this\._filePullsBySession\.get\(sessionId\)/);
        expect(body).toMatch(/pull\.finish\(\{ error: errMsg \}\)/);
        // A background session's disconnect must not abort a foreground
        // upload.
        expect(body).toMatch(/lock\.kind === 'upload' && lock\.sessionId && lock\.sessionId !== sessionId/);
        // Upload locks record their session at both set sites.
        expect(filesSrc).toMatch(/this\._pendingTransfer = \{ kind: 'upload', sessionId: upSid \};/);
        expect(terminalSrc).toMatch(/this\._pendingTransfer = \{ kind: 'upload', sessionId: entry\.sessionId \};/);
        // The ws-closed handler aborts the session's pulls even when it is
        // NOT the current session (background collapse survives on P2P only
        // while that data plane is alive).
        const wsClosed = terminalSrc.indexOf('_abortPendingTransferOnDisconnect(sessionId,');
        expect(wsClosed).toBeGreaterThan(-1);
    });

    it('collapse keeps the task; only the explicit cancel aborts; terminal badges have bounded lifetimes', () => {
        const collapse = extractMethod(filesSrc, '_collapseDownloadTask(task) {');
        expect(collapse).toBeTruthy();
        expect(collapse).toContain('task.modal.close()');
        expect(collapse).toContain('task.collapsed = true');
        expect(collapse).not.toMatch(/abort\(\)/);
        const cancel = extractMethod(filesSrc, '_cancelDownloadTask(task) {');
        expect(cancel).toBeTruthy();
        expect(cancel).toContain('task.controller.abort()');
        const finish = extractMethod(filesSrc, '_finishDownloadTask(task, terminalState, details = {}) {');
        expect(finish).toBeTruthy();
        expect(finish).toMatch(/terminalState === 'done' \? 4000 : terminalState === 'error' \? 8000 : 2000/);
        // A newer task for the same session must not be reaped by an older
        // task's timer.
        expect(finish).toMatch(/this\._downloadTasks\.get\(task\.sessionId\) === task/);
        // The modal's Collapse action (button/X/overlay/ESC) keeps the
        // task; its cancel button is the task cancel; every removal path
        // notifies onClose so task.modal never goes stale (round-1 P2).
        const show = extractMethod(filesSrc, '_showDownloadTaskModal(task) {');
        expect(show).toContain('onCollapse: () => this._collapseDownloadTask(task)');
        expect(show).toContain('onCancel: () => this._cancelDownloadTask(task)');
        expect(show).toMatch(/onClose: \(\) => \{/);
        expect(show).toContain('task.modal = null;');
        // Cancel refuses the uninterruptible commit phase; commit success is
        // never re-labeled cancelled (round-1 P1).
        expect(cancel).toContain("if (task.savePhase === 'committing') return;");
        // Expanding B collapses A: at most one download detail at a time.
        expect(show).toMatch(/this\._downloadModalSessionId !== task\.sessionId/);
    });

    it('the session row renders the indicator from task state; ticks patch it in place; clicking never switches sessions', () => {
        expect(sessionsSrc).toMatch(/\$\{this\._sessionDownloadIndicatorHtml \? this\._sessionDownloadIndicatorHtml\(s\.id\) : ''\}/);
        const acts = extractMethod(sessionsSrc, '_dataActSessions() {');
        expect(acts).toContain("'session-download-open'");
        // Expand, NOT connectTerminal.
        expect(acts).toMatch(/'session-download-open': \(el\) => \{[\s\S]*?_showDownloadTaskModal\(task\);[\s\S]*?\},/);
        expect(acts).not.toMatch(/'session-download-open'[\s\S]{0,120}connectTerminal/);
        // Full-list rebuilds render from state; the fast path throttles DOM
        // writes to 200ms with a trailing flush.
        const paint = extractMethod(filesSrc, '_paintSessionDownloadRow(sessionId, immediate = false) {');
        expect(paint).toBeTruthy();
        expect(paint).toMatch(/< 200/);
        expect(paint).toMatch(/querySelector\(`\.session-item\[data-session-id=/);
        expect(paint).toMatch(/textContent !== p\.value/);
    });

    it('the running task refuses to start over an in-flight preview pull and vice versa (session-scope mutex restored)', () => {
        const dl = extractMethod(filesSrc, 'async fileDownload(path) {');
        expect(dl).toMatch(/this\._filePullsBySession\.has\(sessionId\)/);
        const prev = filesSrc.indexOf('async _loadPreviewBytes(path, name, viewerKind, viewerMime) {');
        expect(prev).toBeGreaterThan(-1);
        const prevBlock = filesSrc.slice(prev, prev + 2600);
        expect(prevBlock).toMatch(/this\._filePullsBySession\.has\(sid\)/);
        expect(prevBlock).toMatch(/this\._downloadTaskActive\(activeDl\)/);
        // round-3/4: the reverse directions too — preview refuses while an
        // upload holds the session lock, and BOTH upload entry points (the
        // files panel batch AND the terminal paste path) refuse while a
        // download task or preview pull is live on the same session. Every
        // entry must enforce the mutex, no bypass.
        expect(prevBlock).toMatch(/this\._pendingTransfer && this\._pendingTransfer\.sessionId === sid/);
        const up = extractMethod(filesSrc, 'async fileUploadFiles(files) {');
        expect(up).toMatch(/this\._downloadTaskActive\(upTask\)/);
        expect(up).toMatch(/this\._filePullsBySession\.has\(upSid\)/);
        const paste = extractMethod(terminalSrc, 'async _uploadPasteFile(entry, dir, name, file, opts = {}) {');
        expect(paste).toMatch(/this\._downloadTaskActive\(pasteTask\)/);
        expect(paste).toMatch(/this\._filePullsBySession\.has\(pasteSid\)/);
        // the paste check must run BEFORE the lock is taken.
        const checkIdx = paste.indexOf('this._filePullsBySession.has(pasteSid)');
        const lockIdx = paste.indexOf('this._pendingTransfer = {');
        expect(checkIdx).toBeGreaterThan(-1);
        expect(checkIdx).toBeLessThan(lockIdx);
    });

    it('the native save phase reports progress and honors the signal between IPC calls', () => {
        const body = extractMethod(filesSrc, 'async _saveFileViaBridge(invoke, bytes, name, opts = {}) {');
        expect(body).toBeTruthy();
        expect(body).toMatch(/signal && signal\.aborted/);
        expect(body).toMatch(/opts\.onProgress\) opts\.onProgress\(saved\)/);
        expect(body).toContain('if (opts.onCommitting) opts.onCommitting();');
        // Commit is the uninterruptible boundary: the last aborted-check
        // runs BEFORE onCommitting.
        const lastCheck = body.lastIndexOf('signal && signal.aborted');
        const commitIdx = body.indexOf('if (opts.onCommitting) opts.onCommitting();');
        expect(lastCheck).toBeLessThan(commitIdx);
    });

    it('a destroyed session cancels its still-running task', () => {
        const body = extractMethod(filesSrc, '_removeFilesInstance(sessionId) {');
        expect(body).toMatch(/task\.controller\.abort\(\)/);
        expect(body).toMatch(/_downloadTaskActive\(task\)/);
    });

    it('i18n keys and row styles exist', () => {
        for (const key of [
            'files_download_row_connecting', 'files_download_row', 'files_download_row_saving',
            'files_download_row_done', 'files_download_row_error', 'files_download_view_progress',
            'files_download_browser_started', 'files_download_background_result',
            'files_saving_percent', 'files_save_committing',
        ]) {
            expect(i18nSrc).toContain(`${key}:`);
        }
        for (const cls of ['.session-download', '.session-download-track', '.session-download-fill']) {
            expect(stylesSrc).toContain(cls);
        }
    });
});
