// @vitest-environment jsdom
import { describe, it, expect, beforeEach, vi } from 'vitest';
import { readSource } from './helpers/source.js';

const filesSource = readSource('js/files.js');

function loadApp() {
    globalThis.window = globalThis;
    globalThis.URL.createObjectURL = vi.fn(() => 'blob:preview');
    globalThis.URL.revokeObjectURL = vi.fn();
    const src = `
        class Harness {
            constructor() {
                this.currentSessionId = 'sid-1';
                this._activeFilesSessionId = 'sid-1';
                this.fileManagerPath = '/tmp';
                this.downloaded = [];
                this.sent = [];
            }
            escHtml(s) { return String(s).replace(/[&<>"']/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c])); }
            escAttr(s) { return this.escHtml(s); }
            _renderBreadcrumb() {}
            showConfirm() { return Promise.resolve(false); }
            showMessage() {}
            showPrompt() { return Promise.resolve('b.txt'); }
            fileDownload(path) { this.downloaded.push(path); }
            ${filesSource}
        }
        const app = new Harness();
        app._fileSend = function(msg, cb) {
            this.sent.push(msg);
            cb({ data: 'aGVsbG8gdGV4dA==', env: 'UTF-8' });
        };
        app._fetchFileBytes = async function(path) {
            this.sent.push({ type: 'fetch_chunks', cwd: path });
            return { bytes: new Uint8Array([0x89, 0x50, 0x4e, 0x47]), name: this._fileBaseName(path), totalSize: 123456 };
        };
        return app;
    `;
    return new Function(src)();
}

const TOOLBAR_BTN_IDS = [
    'fileEditorRefreshBtn',
    'fileEditorDownloadBtn',
    'fileEditorInfoBtn',
    'fileEditorRenameBtn',
    'fileEditorDeleteBtn',
];

function setupDom() {
    document.body.innerHTML = `
        <div id="filesView" style="display:none"></div>
        <div id="fileBreadcrumb"></div>
        <div id="fileToolbar"></div>
        <div id="fileList"></div>
        <div id="fileEditor"></div>
        <div id="fileEditorToolbar">
            <button id="fileEditorBackBtn" type="button" class="header-btn file-editor-back-btn" data-act="file-editor-back"><span>←</span> <span class="file-editor-back-label" data-i18n="files_back">Back</span></button>
            <button id="fileEditorToggleView"></button>
            <button id="fileCopyText"><span></span></button>
            <button id="fileCopyRich"></button>
            <button id="fileMarkdownToggle"></button>
            <button id="fileEditorWrapBtn" style="display:none"></button>
            <button id="fileEditorSaveBtn" style="display:none"></button>
            <button id="fileEditorRefreshBtn"></button>
            <button id="fileEditorDownloadBtn"></button>
            <button id="fileEditorInfoBtn"></button>
            <button id="fileEditorRenameBtn"></button>
            <button id="fileEditorDeleteBtn"></button>
            <span id="fileEditorMeta" style="display:none"></span>
            <span id="fileEditorEncoding" style="display:none"></span>
            <span id="fileEditorStatus"></span>
        </div>
        <textarea id="fileEditorContent"></textarea>
        <div id="fileViewContent"></div>
    `;
}

describe('preview toolbar', () => {
    beforeEach(() => {
        vi.useRealTimers();
        localStorage.clear();
        setupDom();
    });

    it('copies original text, updates translations on edit and hides actions during another read', async () => {
        const app = loadApp();
        app._filesDomAlive = () => true;
        app.showToast = vi.fn();
        app._fileT = key => ({files_edit: '编辑', files_view: '查看'}[key] || key);
        const writeClipboardText = vi.fn();
        vi.stubGlobal('__omtShellBridge', {writeClipboardText});
        try {
            app.fileOpen('/tmp/note.txt');
            const plain = document.getElementById('fileCopyText');
            const toggle = document.getElementById('fileEditorToggleView');
            expect(plain.style.display).toBe('');
            expect(document.getElementById('fileCopyRich').style.display).toBe('none');
            await app.fileCopyContent(false);
            expect(writeClipboardText.mock.calls[0][2]).toEqual({text: 'hello text'});
            app.fileEditorToggleView();
            expect(toggle.textContent).toBe('查看');
            expect(toggle.dataset.i18n).toBe('files_view');
            expect(plain.style.display).toBe('none');
            document.getElementById('fileEditorContent').value = 'new draft';
            app.fileEditorToggleView();
            expect(toggle.textContent).toBe('编辑');
            await app.fileCopyContent(false);
            expect(writeClipboardText.mock.calls[1][2].text).toBe('new draft');
            app._fileSend = (_, reply) => reply({error: 'offline'});
            app.fileOpen('/tmp/other.txt');
            expect(plain.style.display).toBe('none');
            await app.fileCopyContent(false);
            expect(writeClipboardText).toHaveBeenCalledTimes(2);
        } finally {
            vi.unstubAllGlobals();
        }
    });

    it('switches Markdown locally and copies sanitized rich text from source mode', async () => {
        const app = loadApp();
        app._filesDomAlive = () => true;
        app.showToast = vi.fn();
        const raw = '# Title\n\n**Bold** <button data-act="file-editor-delete">bad</button>';
        const writeRichClipboard = vi.fn().mockResolvedValue(true);
        vi.stubGlobal('marked', (await import('marked')).marked);
        vi.stubGlobal('DOMPurify', (await import('dompurify')).default(window));
        vi.stubGlobal('__omtAcpView', {AcpSessionView: {writeRichClipboard}});
        try {
            app._fileSend = vi.fn((_, reply) => reply({data: btoa(raw)}));
            app.fileOpen('/tmp/readme.md');
            const view = document.getElementById('fileViewContent');
            expect(view.querySelector('strong').textContent).toBe('Bold');
            expect(document.getElementById('fileCopyRich').style.display).toBe('');
            app.fileToggleMarkdown();
            expect(view.textContent).toBe(raw);
            expect(view.querySelector('button')).toBeNull();
            await app.fileCopyContent(true);
            const [, html, source] = writeRichClipboard.mock.calls[0];
            expect(source).toBe(raw);
            expect(html).toContain('<strong>Bold</strong>');
            expect(html).not.toContain('data-act');
            app.fileToggleMarkdown();
            expect(view.querySelector('h1').textContent).toBe('Title');
            expect(app._fileSend).toHaveBeenCalledTimes(1);
        } finally {
            vi.unstubAllGlobals();
        }
    });

    it('shows action buttons in view mode and hides them in edit mode', () => {
        const app = loadApp();
        app.fileOpen('/tmp/note.txt');

        // View mode: all preview actions visible, save hidden.
        for (const id of TOOLBAR_BTN_IDS) {
            expect(document.getElementById(id).style.display).toBe('');
        }
        expect(document.getElementById('fileEditorSaveBtn').style.display).toBe('none');

        // Edit mode: preview actions hidden, save visible.
        app.fileEditorToggleView();
        for (const id of TOOLBAR_BTN_IDS) {
            expect(document.getElementById(id).style.display).toBe('none');
        }
        expect(document.getElementById('fileEditorSaveBtn').style.display).toBe('');
    });

    it('shows the wrap toggle only for text previews', async () => {
        const app = loadApp();
        app.fileOpen('/tmp/note.txt');
        expect(document.getElementById('fileEditorWrapBtn').style.display).toBe('');

        app.fileOpen('/tmp/photo.jpg');
        await new Promise(r => setTimeout(r, 0));
        expect(document.getElementById('fileEditorWrapBtn').style.display).toBe('none');
    });

    it('hides redundant editor meta for images and shows size-only meta for text files', async () => {
        const app = loadApp();
        app.fileOpen('/tmp/photo.jpg');
        await new Promise(r => setTimeout(r, 0));
        const meta = document.getElementById('fileEditorMeta');
        expect(meta.style.display).toBe('none');

        app.fileOpen('/tmp/note.txt');
        expect(meta.style.display).toBe('');
        expect(meta.textContent).toBe('120.6 KB');
    });

    it('wrap toggle flips the no-wrap class and persists to localStorage', () => {
        const app = loadApp();
        app.fileOpen('/tmp/note.txt');
        const viewEl = document.getElementById('fileViewContent');
        const wrapBtn = document.getElementById('fileEditorWrapBtn');

        expect(viewEl.classList.contains('no-wrap')).toBe(false);
        expect(wrapBtn.getAttribute('aria-pressed')).toBe('true');

        app.fileEditorToggleWrap();
        expect(viewEl.classList.contains('no-wrap')).toBe(true);
        expect(wrapBtn.getAttribute('aria-pressed')).toBe('false');
        expect(localStorage.getItem('files_view_wrap')).toBe('0');

        app.fileEditorToggleWrap();
        expect(viewEl.classList.contains('no-wrap')).toBe(false);
        expect(localStorage.getItem('files_view_wrap')).toBeNull();
    });

    it('wrap preference is restored on the next open', () => {
        localStorage.setItem('files_view_wrap', '0');
        const app = loadApp();
        app.fileOpen('/tmp/note.txt');
        expect(document.getElementById('fileViewContent').classList.contains('no-wrap')).toBe(true);
    });

    it('rename while previewing reopens the file at the new path after the listing refresh', async () => {
        const app = loadApp();
        app.fileOpen('/tmp/a.txt');
        // The real fileListDir nulls fileManagerEditing and closes the editor
        // — the follow-open must therefore run AFTER it (regression: the
        // original ordering let the listing refresh undo the follow).
        const calls = [];
        const origListDir = app.fileListDir.bind(app);
        app.fileListDir = vi.fn((...a) => { calls.push('list'); return origListDir(...a); });
        app.fileOpen = vi.fn(() => { calls.push('open'); });
        await app.fileRename('/tmp/a.txt');
        expect(calls).toEqual(['list', 'open']);
        expect(app.fileOpen).toHaveBeenCalledWith('/tmp/b.txt', false);
    });

    it('preview reload re-opens the current file through the chunked path', async () => {
        const app = loadApp();
        app.fileOpen('/tmp/photo.jpg');
        await new Promise(r => setTimeout(r, 0));
        app.sent.length = 0;
        app.filePreviewReload();
        await new Promise(r => setTimeout(r, 0));
        expect(app.sent.map(m => m.type)).toEqual(['fetch_chunks']);
    });

    it('download action forwards to fileDownload with the open path', () => {
        const app = loadApp();
        app.fileDownload = vi.fn(); // instance override beats the class stub
        app.fileOpen('/tmp/photo.jpg');
        app.fileEditorDownload();
        expect(app.fileDownload).toHaveBeenCalledWith('/tmp/photo.jpg');
    });

    it('text file_read timeout surfaces an error instead of hanging forever', async () => {
        vi.useFakeTimers();
        const app = loadApp();
        app._fileSend = function(msg) { this.sent.push(msg); }; // never responds
        // The timeout write is gated on an ACTIVE Files surface (read
        // responses are bound to their owning instance) — mount one.
        app.sessions = [];
        app.terminals = { 'sid-1': { files: null } };
        app._filesPanelOpen = false;
        app._activateFilesInstance('sid-1');
        app.fileOpen('/tmp/note.txt');
        await vi.advanceTimersByTimeAsync(20000);
        const statusEl = document.getElementById('fileEditorStatus');
        expect(statusEl.textContent).toContain('timed out');
        expect(statusEl.style.color).toBe('var(--omt-danger)');
        vi.useRealTimers();
    });

    it('a timely file_read response clears the timeout', async () => {
        vi.useFakeTimers();
        const app = loadApp();
        app.fileOpen('/tmp/note.txt');
        await vi.advanceTimersByTimeAsync(25000);
        const statusEl = document.getElementById('fileEditorStatus');
        expect(statusEl.textContent).not.toContain('timed out');
        vi.useRealTimers();
    });
});

describe('image zoom', () => {
    beforeEach(() => {
        localStorage.clear();
        setupDom();
    });

    function openImage(app, naturalWidth = 1600) {
        app.fileOpen('/tmp/photo.jpg');
        return new Promise(r => setTimeout(r, 0)).then(() => {
            const img = document.querySelector('#fileViewContent img.file-media-preview');
            // jsdom reports clientWidth 0 — emulate the fit width explicitly.
            Object.defineProperty(img, 'clientWidth', { configurable: true, value: 1600 });
            Object.defineProperty(img, 'naturalWidth', { configurable: true, value: naturalWidth });
            Object.defineProperty(img, 'naturalHeight', { configurable: true, value: 900 });
            img.dispatchEvent(new Event('load'));
            return img;
        });
    }

    it('zoom in sets inline width and the is-zoomed class; reset restores fit', async () => {
        const app = loadApp();
        const img = await openImage(app);
        // jsdom reports clientWidth 0, so the zoom basis falls back to naturalWidth.
        document.querySelector('[data-file-media-action="zoom-in"]').click();
        expect(img.classList.contains('is-zoomed')).toBe(true);
        expect(img.style.width).toBe('2000px');
        expect(img.style.maxWidth).toBe('none');
        expect(document.querySelector('.file-media-zoom-label').textContent).toBe('125%');

        document.querySelector('[data-file-media-action="zoom-reset"]').click();
        expect(img.classList.contains('is-zoomed')).toBe(false);
        expect(img.style.width).toBe('');
        expect(document.querySelector('.file-media-zoom-label').textContent).toBe('100%');
    });

    it('zoom is clamped to [0.2, 10]', async () => {
        const app = loadApp();
        const img = await openImage(app);
        app._setImageZoom(50);
        expect(app._fileImageZoom).toBe(10);
        app._setImageZoom(0.01);
        expect(app._fileImageZoom).toBe(0.2);
        expect(img).toBeTruthy();
    });

    it('double-click toggles between fit and 1:1', async () => {
        const app = loadApp();
        // 3200px native vs 1600px fit basis → 1:1 factor of 2.
        const img = await openImage(app, 3200);
        img.dispatchEvent(new Event('dblclick'));
        expect(app._fileImageZoom).toBe(2);
        img.dispatchEvent(new Event('dblclick'));
        expect(app._fileImageZoom).toBe(1);
    });

    it('zoom state resets when a new image is rendered', async () => {
        const app = loadApp();
        const img = await openImage(app);
        app._setImageZoom(2);
        expect(img.style.width).not.toBe('');
        const img2 = await openImage(app);
        expect(app._fileImageZoom).toBe(1);
        expect(img2.style.width).toBe('');
    });
});

// Pan regression (device-verified 2026-09-22): the stage is a ROW flex box,
// so a zoomed img stays a shrinkable flex item — min-width:auto clamps it to
// its intrinsic size no matter what width the zoom applied, scrollHeight
// never exceeds clientHeight, and vertical panning is impossible (zoom label
// 596% on a real device while the stage reported zero vertical overflow).
// The stylesheet must opt the zoomed img out of flex shrinking.
describe('zoomed stage CSS keeps the zoomed image scrollable', () => {
    const stylesSource = readSource('styles.css');

    it('is-zoomed img opts out of flex shrinking (flex: none)', () => {
        expect(stylesSource).toMatch(/\.file-media-stage\.is-zoomed img\.file-media-preview\s*{\s*flex:\s*none;/);
    });

    it('media preview uses the full pane (no text paddings, stage-relative fit height)', () => {
        // #fileViewContent carries an inline `padding:12px 20px` for TEXT —
        // the media view must zero it (small screens lose ~88px horizontally
        // to stacked paddings) and fit the image to the stage box instead of
        // a vh cap (a 60vh ceiling narrows portrait images).
        const mediaView = stylesSource.match(/\[data-file-id="fileViewContent"\]\)\.file-media-view\s*{[^}]*}/);
        expect(mediaView).toBeTruthy();
        expect(mediaView[0]).toMatch(/padding:\s*0\s*!important/);
        const preview = stylesSource.match(/\.file-media-preview\s*{[^}]*max-width:\s*100%[^}]*}/);
        expect(preview).toBeTruthy();
        expect(preview[0]).toMatch(/max-height:\s*100%/);
        expect(preview[0]).not.toMatch(/max-height:\s*\d+vh/);
    });

    it('stage is a fixed-height scroll container, not min-height (content must not stretch it)', () => {
        // The SHELL is the flex parent whose height must be fixed: with
        // min-height the zoomed image stretches it and the stage never
        // gains a vertical scroll range.
        const shell = stylesSource.match(/\.file-media-shell\s*{[^}]*}/);
        expect(shell).toBeTruthy();
        expect(shell[0]).toMatch(/height:\s*100%/);
        expect(shell[0]).not.toMatch(/min-height:\s*100%/);
        // The stage keeps a bounded scroll box (anchored on the layout rule,
        // not the theme color overrides).
        const stage = stylesSource.match(/\.file-media-stage\s*{[^}]*overflow:\s*auto;[^}]*}/);
        expect(stage).toBeTruthy();
        expect(stage[0]).toMatch(/overflow:\s*auto/);
    });
});

describe('file viewer back navigation for uploaded attachments and session file links', () => {
    beforeEach(() => {
        vi.useRealTimers();
        localStorage.clear();
        setupDom();
    });

    it('shows Back to session and returns straight to terminal when opened from a session', () => {
        const app = loadApp();
        app._fileT = key => ({ files_back: '返回', files_back_to_session: '返回会话' }[key] || key);
        app.switchView = vi.fn();
        app.fileListDir = vi.fn();

        app._fileState()._openedFromSession = true;
        app.fileOpen('/tmp/omtc/user/upload.png');

        const backBtn = document.getElementById('fileEditorBackBtn');
        expect(backBtn.classList.contains('is-session-return')).toBe(true);
        expect(backBtn.querySelector('.file-editor-back-label').textContent).toBe('返回会话');

        app.fileEditorBack();
        expect(app.switchView).toHaveBeenCalledWith('terminal');
        expect(app.fileListDir).not.toHaveBeenCalled();
        expect(app._fileState()._openedFromSession).toBe(false);
        expect(backBtn.classList.contains('is-session-return')).toBe(false);
        expect(backBtn.querySelector('.file-editor-back-label').textContent).toBe('返回');
    });

    it('returns to the parent directory list when opened normally from Files', () => {
        const app = loadApp();
        app._fileT = key => ({ files_back: '返回', files_back_to_session: '返回会话' }[key] || key);
        app.switchView = vi.fn();
        app.fileListDir = vi.fn();

        app.fileOpen('/tmp/note.txt');
        const backBtn = document.getElementById('fileEditorBackBtn');
        expect(backBtn.classList.contains('is-session-return')).toBe(false);
        expect(backBtn.querySelector('.file-editor-back-label').textContent).toBe('返回');

        app.fileEditorBack();
        expect(app.switchView).not.toHaveBeenCalled();
        expect(app.fileListDir).toHaveBeenCalledWith('/tmp', 'note.txt');
    });

    it('wires ACP local attachment preview modal back button and popup-escape fallback for Android back', async () => {
        const { AcpSessionView } = await import('../acp_view.js');
        const host = document.createElement('div');
        document.body.appendChild(host);
        let escapeHandler = null;
        const unregister = vi.fn();
        const view = new AcpSessionView(host, {
            sessionId: 's-1',
            session: { id: 's-1', agent_id: 'codex' },
            t: (k) => ({ files_back: '返回', close: '关闭' }[k] || k),
            registerTaskPopup: (_el, onDismiss) => {
                escapeHandler = onDismiss;
                return unregister;
            },
        });

        await view._openLocalAttachmentPreview({
            name: 'homework.jpg',
            kind: 'image',
            mime_type: 'image/jpeg',
            previewUrl: 'data:image/jpeg;base64,AA==',
        });

        const modal = host.querySelector('.acp-attach-modal');
        expect(modal).toBeTruthy();
        const backBtn = modal.querySelector('.acp-attach-modal-back');
        expect(backBtn).toBeTruthy();
        expect(backBtn.textContent).toContain('返回');
        expect(escapeHandler).toBeTypeOf('function');

        // System back / Escape closes the preview cleanly
        escapeHandler();
        expect(host.querySelector('.acp-attach-modal')).toBeNull();
        expect(unregister).toHaveBeenCalledTimes(1);

        // Re-open and close via the top-left Back button
        await view._openLocalAttachmentPreview({
            name: 'homework.jpg',
            kind: 'image',
            mime_type: 'image/jpeg',
            previewUrl: 'data:image/jpeg;base64,AA==',
        });
        host.querySelector('.acp-attach-modal-back').click();
        expect(host.querySelector('.acp-attach-modal')).toBeNull();
        view.destroy();
    });
});
