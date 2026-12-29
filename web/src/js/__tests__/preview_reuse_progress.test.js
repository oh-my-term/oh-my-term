// @vitest-environment jsdom
import { describe, it, expect, beforeEach, vi } from 'vitest';
import { readSource } from './helpers/source.js';
import { fileApp, mockBrowserDownload, downloadSettled } from './helpers/file_transfer.js';
import { createOmtI18n, OMT_I18N_DICTIONARIES } from '../i18n.js';

const shellBridgeSource = readSource('js/shell_bridge.js');
const stylesSource = readSource('styles.css');
const i18nSource = readSource('js/i18n.js');

let clickSpy;
beforeEach(() => {
    document.body.replaceChildren();
    clickSpy = mockBrowserDownload();
});

function loadApp() {
    return Object.assign(fileApp(), {
        _currentFileItems: {},
        _activeFilesSessionId: 'sess-1',
        fileManagerEditing: null,
    });
}

function mountEditorDom() {
    document.body.innerHTML = `
        <div id="fileEditor">
            <span id="fileEditorMeta" style="display:none"></span>
            <span id="fileEditorStatus"></span>
            <span id="fileEditorEncoding" style="display:none"></span>
            <textarea id="fileEditorContent"></textarea>
            <div id="fileViewContent"></div>
        </div>`;
}

// Feed one chunked transfer to completion (single final chunk).
function completeChunkedTransfer(app, bytes) {
    const startCb = Object.values(app._downloadStartCallbacks)[0];
    startCb({ totalSize: bytes.length, totalChunks: 1, name: 'x' });
    const chunkCb = Object.values(app._downloadChunkCallbacks)[0];
    chunkCb({ chunkIdx: 0, data: bytes, isFinal: true });
}

describe('preview download reuse (omta#2a)', () => {
    // Seed a cache entry the way the real fetch paths do, plus a matching
    // file-list entry — reuse requires the list to vouch for the file.
    function seedPreview(app, path, bytes, meta = {}) {
        app._rememberPreviewBytes('sess-1', path, bytes, {
            size: meta.size !== undefined ? meta.size : bytes.length,
            modTime: meta.modTime !== undefined ? meta.modTime : '2026-09-22T00:00:00Z',
        });
        if (!meta.noItem) {
            app._currentFileItems[path] = {
                size: meta.listSize !== undefined ? meta.listSize : bytes.length,
                mod_time: meta.listModTime !== undefined ? meta.listModTime : '2026-09-22T00:00:00Z',
            };
        }
    }

    it('fileDownload reuses the preview cache without a device transfer', async () => {
        const app = loadApp();
        const cached = new Uint8Array([1, 2, 3, 4]);
        seedPreview(app, '/tmp/foo.bin', cached);

        app.fileDownload('/tmp/foo.bin');
        await downloadSettled(app);

        expect(app.sentFrames).toEqual([]);
        expect(clickSpy).toHaveBeenCalledTimes(1);
        expect(app.lastProgressHandle.done).toHaveBeenCalled();
    });

    it('fileDownload re-fetches when the file-list size disagrees with the cache', async () => {
        const app = loadApp();
        seedPreview(app, '/tmp/foo.bin', new Uint8Array([1, 2, 3]), { listSize: 9 });

        await app.fileDownload('/tmp/foo.bin');
        expect(app.sentFrames[0].kind).toBe('start');
        completeChunkedTransfer(app, new Uint8Array([1, 2, 3, 4, 5, 6, 7, 8, 9]));
        await downloadSettled(app);
        expect(app.lastProgressHandle.done).toHaveBeenCalled();
    });

    it('fileDownload re-fetches for another path or session', async () => {
        const app = loadApp();
        seedPreview(app, '/tmp/foo.bin', new Uint8Array([1]));

        expect(app._getPreviewBytes('sess-1', '/tmp/other.bin')).toBeNull();
        expect(app._getPreviewBytes('sess-2', '/tmp/foo.bin')).toBeNull();
        expect(app._getPreviewBytes('sess-1', '/tmp/foo.bin')).not.toBeNull();

        await app.fileDownload('/tmp/other.bin');
        expect(app.sentFrames[0].kind).toBe('start');
        completeChunkedTransfer(app, new Uint8Array([1, 2]));
        await downloadSettled(app);
    });

    it('editor save clears the cache', async () => {
        const app = loadApp();
        app.fileManagerEditing = '/tmp/foo.txt';
        mountEditorDom();
        seedPreview(app, '/tmp/foo.txt', new Uint8Array([1]));
        app._fileSend = (frame, cb) => { app.sentFrames.push(frame); cb({ status: 'ok' }); };
        await app.fileEditorSave();
        expect(app._getPreviewBytes('sess-1', '/tmp/foo.txt')).toBeNull();
    });

    it('no reuse without a vouching list entry or on a mod_time change', () => {
        const app = loadApp();
        seedPreview(app, '/tmp/foo.bin', new Uint8Array([1]), { noItem: true });
        // The list never vouched for the file — bytes must be re-fetched.
        expect(app._getPreviewBytes('sess-1', '/tmp/foo.bin')).toBeNull();

        seedPreview(app, '/tmp/bar.bin', new Uint8Array([1]));
        app._currentFileItems['/tmp/bar.bin'].mod_time = '2026-09-22T09:99:00Z';
        expect(app._getPreviewBytes('sess-1', '/tmp/bar.bin')).toBeNull();
    });

    it('a late preview landing after a session switch is not cached for the new session', async () => {
        const app = loadApp();
        mountEditorDom();
        app.fileManagerEditing = '/tmp/x.pdf';
        const fetch = Promise.withResolvers();
        app._fetchFileBytes = () => fetch.promise;
        const promise = app._loadPreviewBytes('/tmp/x.pdf', 'x.pdf', 'pdf', null);
        app.currentSessionId = 'sess-2';
        fetch.resolve({ bytes: new Uint8Array([9]), name: 'x.pdf', totalSize: 1 });
        await promise;
        expect(app._getPreviewBytes('sess-1', '/tmp/x.pdf')).toBeNull();
        expect(app._getPreviewBytes('sess-2', '/tmp/x.pdf')).toBeNull();
    });
});

describe('shell save bridge routing (oh-my-term#30)', () => {
    function bridgeHarness(capabilities, onWrite) {
        const app = loadApp();
        app.showToast = vi.fn();
        // t/tHtml come from the i18n bootstrap, not the class fragments — the
        // saved-modal render and its toasts only need key echo in these tests.
        app.tHtml = (key) => key;
        app.t = (key) => key;
        app._shellInfo = { ...(capabilities || {}) };
        const calls = [];
        app._shellDownloadInvoke = () => (cmd, args) => {
            calls.push({ cmd, args });
            if (cmd === 'save_file_begin') return Promise.resolve('sf-7');
            if (cmd === 'save_file_commit') return Promise.resolve('Download/shot.png');
            if (cmd === 'save_file_write' && onWrite) return onWrite(app, calls);
            return Promise.resolve();
        };
        return { app, calls };
    }

    it('routes a mobile download through begin/write/commit and shows the saved modal', async () => {
        const { app, calls } = bridgeHarness({ mobile_shell: true, files_save: true });
        const bytes = new Uint8Array(1024);
        app._rememberPreviewBytes('sess-1', '/tmp/shot.png', bytes, { size: bytes.length, modTime: null });
        app._currentFileItems['/tmp/shot.png'] = { size: bytes.length, mod_time: '2026-09-22T00:00:00Z' };

        app.fileDownload('/tmp/shot.png');
        await downloadSettled(app);

        const cmds = calls.map(c => c.cmd);
        expect(cmds).toEqual(['save_file_begin', 'save_file_write', 'save_file_commit']);
        expect(document.querySelector('[data-file-saved-modal]')).not.toBeNull();
        // The sticky progress window is CLOSED before the saved modal —
        // exactly one completion surface (oh-my-term#30 review finding).
        expect(app.lastProgressHandle.close).toHaveBeenCalled();
        expect(app.lastProgressHandle.done).not.toHaveBeenCalled();
    });

    it('files_save survives the real readShellInfo allowlist', () => {
        // Regression: readShellInfo field-whitelists the shell report — a
        // dropped files_save key silently disabled the whole bridge.
        const win = { __OMT_SHELL__: { contract_version: 5, omtn_version: '4.2.13', platform: 'android', mobile_shell: true, files_save: true } };
        const fn = new Function(`${shellBridgeSource.replace(/^export /gm, '')}; return readShellInfo;`)();
        const info = fn(win);
        expect(info.files_save).toBe(true);
    });

    it.each(['cancel', 'write error'])('aborts staging on %s during transfer', async reason => {
        let writes = 0;
        const { app, calls } = bridgeHarness({ mobile_shell: true, files_save: true }, async app => {
            writes++;
            if (reason === 'cancel') app._downloadTasks.get('sess-1').controller.abort();
            else if (writes === 2) throw new Error('write boom');
        });
        const bytes = new Uint8Array(768 * 1024 + 1);
        app._rememberPreviewBytes('sess-1', '/tmp/shot.png', bytes, { size: bytes.length, modTime: null });
        app._currentFileItems['/tmp/shot.png'] = { size: bytes.length, mod_time: '2026-09-22T00:00:00Z' };
        await app.fileDownload('/tmp/shot.png');
        await downloadSettled(app);
        const cmds = calls.map(c => c.cmd);
        expect(writes).toBe(reason === 'cancel' ? 1 : 2);
        expect(cmds).not.toContain('save_file_commit');
        expect(cmds.at(-1)).toBe('save_file_abort');
        expect(app.lastProgressHandle.error).toHaveBeenCalled();
        expect(document.querySelector('[data-file-saved-modal]')).toBeNull();
    });

    it('sends ≤1 MiB base64 chunks and preserves bytes across boundaries', async () => {
        const { app, calls } = bridgeHarness({});
        const bytes = new Uint8Array(768 * 1024 * 2 + 11);
        bytes.set([13, 56, 179], 768 * 1024 - 1);
        bytes[bytes.length - 1] = 255;
        await app._saveFileViaBridge(app._shellDownloadInvoke(), bytes, 'payload.bin');
        const chunks = calls.filter(c => c.cmd === 'save_file_write').map(c => c.args.chunkB64);
        expect(chunks.length).toBeGreaterThan(2);
        for (const chunk of chunks) expect(chunk.length).toBeLessThanOrEqual(1024 * 1024);
        const restored = Buffer.concat(chunks.map(chunk => Buffer.from(chunk, 'base64')));
        expect(restored.equals(bytes)).toBe(true);
    });

    it('an old mobile shell without the bit gets an explicit error, not a silent drop', async () => {
        const { app } = bridgeHarness({ mobile_shell: true });
        await app.fileDownload('/tmp/foo.bin');
        expect(app._runDownloadTask).not.toHaveBeenCalled();
        expect(app.sentFrames).toEqual([]);
        expect(app.showMessage).toHaveBeenCalled();
        expect(clickSpy).not.toHaveBeenCalled();
    });

    it('a bridge-less desktop shell keeps the browser blob download', async () => {
        const { app } = bridgeHarness({ desktop_shell: true });
        await app.fileDownload('/tmp/foo.bin');
        completeChunkedTransfer(app, new Uint8Array([1, 2]));
        await downloadSettled(app);
        expect(clickSpy).toHaveBeenCalledTimes(1);
    });

    // issue #16 W5-07: the desktop shell refuses to OPEN saved file types
    // the system would run as code; the rejection carries the stable prefix
    // `save_file_open_blocked`. The file IS saved by then, so the toast must
    // say that and point at the folder — not the generic "action failed".
    function savedModalHarness(openRejection) {
        const { app } = bridgeHarness({ desktop_shell: true, files_save: true });
        app._shellDownloadInvoke = () => (cmd) => (cmd === 'save_file_open'
            ? Promise.reject(openRejection)
            : Promise.resolve());
        app._showFileSavedModal('sf-7', '/home/u/Downloads/evil.bat', 'evil.bat', 10);
        return app;
    }

    it.each([
        ['save_file_open_blocked: bat', 'files_saved_open_blocked'],
        [new Error('save_file_open_blocked: html'), 'files_saved_open_blocked'],
        ['cannot open file: not found', 'files_saved_action_failed'],
    ])('reports saved-file open failure %s', async (error, key) => {
        const app = savedModalHarness(error);
        document.querySelector('[data-file-saved-open]').click();
        await Promise.resolve();
        expect(app.showToast).toHaveBeenCalledTimes(1);
        expect(app.showToast).toHaveBeenCalledWith(key);
        expect(document.querySelector('[data-file-saved-modal]')).toBeNull();
    });

    it('reveal is untouched — the folder action stays available for every file type', async () => {
        const { app } = bridgeHarness({ desktop_shell: true, files_save: true });
        const calls = [];
        app._shellDownloadInvoke = () => (cmd) => {
            calls.push(cmd);
            return Promise.resolve('/home/u/Downloads');
        };
        app._showFileSavedModal('sf-7', '/home/u/Downloads/evil.bat', 'evil.bat', 10);
        document.querySelector('[data-file-saved-reveal]').click();
        await Promise.resolve();
        expect(calls).toEqual(['save_file_reveal']);
        expect(app.showToast).not.toHaveBeenCalled();
    });

    it('the blocked wording exists in both languages', () => {
        for (const lang of ['en', 'zh']) {
            const i18n = createOmtI18n(OMT_I18N_DICTIONARIES, {
                storage: null,
                navigator: { language: lang },
            });
            i18n.setLanguage(lang);
            const text = i18n.t('files_saved_open_blocked');
            expect(text, `${lang}:files_saved_open_blocked`).not.toBe('files_saved_open_blocked');
            // It must say the file was saved — the whole point of the wording.
            expect(text).toContain(lang === 'zh' ? '已经保存' : 'has been saved');
        }
    });
});

describe('in-preview loading progress (omta#2b)', () => {
    it('renders progress in the preview area during fetch, removes it after', async () => {
        const app = loadApp();
        mountEditorDom();
        app.fileManagerEditing = '/tmp/x.pdf';
        app._currentFileItems['/tmp/x.pdf'] = { size: 100, mod_time: '2026-09-22T00:00:00Z' };
        const viewEl = document.getElementById('fileViewContent');
        const fetch = Promise.withResolvers();
        app._fetchFileBytes = vi.fn(() => fetch.promise);
        app._renderPdfContent = vi.fn();

        const promise = app._loadPreviewBytes('/tmp/x.pdf', 'x.pdf', 'pdf', null);
        const [, { onProgress }] = app._fetchFileBytes.mock.calls[0];
        onProgress(50, 50, 100);
        const wrap = viewEl.querySelector('[data-file-preview-progress]');
        expect(wrap).not.toBeNull();
        const meta = wrap.querySelector('[data-file-preview-meta]').textContent;
        expect(meta).toContain('50 B / 100 B');
        expect(meta).toContain('50%');
        expect(wrap.querySelector('[data-file-preview-bytes]').textContent).toBe('50 B / 100 B');
        expect(wrap.querySelector('[data-file-preview-pct]').textContent).toBe('50%');
        expect(document.getElementById('fileEditorStatus').textContent).toBe('');
        expect(wrap.querySelector('[data-file-preview-fill]').style.width).toBe('50%');

        fetch.resolve({ bytes: new Uint8Array([37]), name: 'x.pdf', totalSize: 100 });
        await promise;
        expect(viewEl.querySelector('[data-file-preview-progress]')).toBeNull();
        expect(app._renderPdfContent).toHaveBeenCalledTimes(1);
        expect(app._getPreviewBytes('sess-1', '/tmp/x.pdf')).not.toBeNull();
    });

    it('a stale load completion keeps a newer load progress block', async () => {
        const app = loadApp();
        mountEditorDom();
        app._renderPreviewProgress(1);
        app._renderPreviewProgress(2);
        app._removePreviewProgress(1);
        const viewEl = document.getElementById('fileViewContent');
        expect(viewEl.querySelector('[data-file-preview-progress]')).not.toBeNull();
        app._removePreviewProgress(2);
        expect(viewEl.querySelector('[data-file-preview-progress]')).toBeNull();
    });

    it('indeterminate bar runs before totalSize is known', () => {
        const app = loadApp();
        mountEditorDom();
        app._renderPreviewProgress(1);
        app._updatePreviewProgress(1, 0, 0, 0);
        const fill = document.querySelector('[data-file-preview-fill]');
        expect(fill.classList.contains('indeterminate')).toBe(true);
        app._updatePreviewProgress(1, 25, 25, 100);
        expect(fill.classList.contains('indeterminate')).toBe(false);
    });
});

describe('preview progress surface styling', () => {
    it('styles exist for dark and light themes', () => {
        for (const cls of ['file-preview-progress', 'file-preview-progress-bar', 'file-preview-progress-fill', 'file-preview-progress-meta']) {
            expect(stylesSource).toMatch(new RegExp('\\.' + cls + '\\s'));
            expect(stylesSource).toMatch(new RegExp('theme-light \\.' + cls));
        }
        for (const key of ['files_fetching_preview', 'files_fetching_preview_meta', 'files_fetching_preview_speed']) {
            expect(i18nSource).toContain(key + ':');
        }
    });
});
