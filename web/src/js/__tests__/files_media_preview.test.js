// @vitest-environment jsdom
import { describe, it, expect, beforeEach, vi } from 'vitest';
import { readSource } from './helpers/source.js';

const filesSource = readSource('js/files.js');

function loadApp() {
    globalThis.window = globalThis;
    globalThis.window.open = vi.fn();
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
            _applyFileViewMode() {}
            showConfirm() { return Promise.resolve(false); }
            showMessage() {}
            fileDownload(path) { this.downloaded.push(path); }
            ${filesSource}
        }
        const app = new Harness();
        app._fileSend = function(msg, cb) {
            this.sent.push(msg);
            cb({ data: 'iVBORw0KGgo=', env: 'binary' });
        };
        // Media/pdf previews fetch bytes through the chunked channel now.
        app._fetchFileBytes = async function(path) {
            this.sent.push({ type: 'fetch_chunks', cwd: path });
            return { bytes: new Uint8Array([0x89, 0x50, 0x4e, 0x47]), name: this._fileBaseName(path), totalSize: 4 };
        };
        return app;
    `;
    return new Function(src)();
}

describe('Files media preview', () => {
    beforeEach(() => {
        vi.useRealTimers();
        document.body.innerHTML = `
            <div id="filesView">
                <div id="fileBreadcrumb"></div>
                <div id="fileToolbar"></div>
                <div id="fileList"></div>
                <div id="fileEditor"></div>
                <button id="fileEditorToggleView"></button>
                <button id="fileEditorSaveBtn"></button>
                <span id="fileEditorEncoding"></span>
                <span id="fileEditorStatus"></span>
                <textarea id="fileEditorContent"></textarea>
                <div id="fileViewContent"></div>
            </div>
        `;
    });

    it('opens common image files as inline previews instead of downloading', async () => {
        const app = loadApp();
        app.fileOpen('/tmp/photo.jpg');
        await new Promise(r => setTimeout(r, 0));
        expect(app.downloaded).toEqual([]);
        // Media bytes come through the chunked channel, never file_read.
        expect(app.sent.map(m => m.type)).toEqual(['fetch_chunks']);
        const img = document.querySelector('#fileViewContent img.file-media-preview');
        expect(img).toBeTruthy();
        expect(img.getAttribute('src')).toBe('blob:preview');
        expect(document.getElementById('fileEditorToggleView').style.display).toBe('none');
    });

    it('renders image previews inside a viewer shell with actions and metadata', async () => {
        const app = loadApp();
        app.fileDownload = function(path) { this.downloaded.push(path); };

        app.fileOpen('/tmp/photo.jpg');
        await new Promise(r => setTimeout(r, 0));

        const shell = document.querySelector('#fileViewContent .file-media-shell');
        const toolbar = document.querySelector('#fileViewContent .file-media-toolbar');
        const stage = document.querySelector('#fileViewContent .file-media-stage');
        const meta = document.querySelector('#fileViewContent .file-media-meta');
        const img = document.querySelector('#fileViewContent img.file-media-preview');
        const openBtn = document.querySelector('[data-file-media-action="open"]');
        const downloadBtn = document.querySelector('[data-file-media-action="download"]');

        expect(shell).toBeTruthy();
        expect(shell.className).toContain('file-media-shell-image');
        expect(toolbar).toBeTruthy();
        expect(stage).toBeTruthy();
        expect(meta).toBeTruthy();
        // Filename lives in the breadcrumb; image toolbar metadata shows dimensions & size without duplicating filename.
        expect(meta.textContent).not.toContain('photo.jpg');
        expect(meta.textContent).toContain('4 B');
        expect(openBtn?.textContent).toBe('Open');
        expect(downloadBtn?.textContent).toBe('Download');
        // Zoom & fullscreen controls
        expect(document.querySelector('[data-file-media-action="zoom-in"]')).toBeTruthy();
        expect(document.querySelector('[data-file-media-action="zoom-out"]')).toBeTruthy();
        expect(document.querySelector('[data-file-media-action="zoom-reset"]')).toBeTruthy();
        const fsBtn = document.querySelector('[data-file-media-action="fullscreen"]');
        expect(fsBtn).toBeTruthy();
        expect(document.querySelector('.file-media-zoom-label')?.textContent).toBe('100%');

        // Fullscreen lightbox opens on click and closes on Escape
        fsBtn.click();
        expect(document.querySelector('.file-image-fullscreen-overlay')).toBeTruthy();
        document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
        expect(document.querySelector('.file-image-fullscreen-overlay')).toBeNull();

        Object.defineProperty(img, 'naturalWidth', { configurable: true, value: 1600 });
        Object.defineProperty(img, 'naturalHeight', { configurable: true, value: 900 });
        img.dispatchEvent(new Event('load'));
        expect(meta.textContent).toContain('1600');
        expect(meta.textContent).toContain('900');
        expect(meta.textContent).toContain('4 B');

        openBtn.click();
        expect(globalThis.window.open).toHaveBeenCalledWith('blob:preview', '_blank', 'noopener');

        downloadBtn.click();
        expect(app.downloaded).toEqual(['/tmp/photo.jpg']);
    });

    it('can preview media from raw chunked bytes without corrupting binary data', async () => {
        const app = loadApp();
        app._fetchFileBytes = async function(path) {
            this.sent.push({ type: 'fetch_chunks', cwd: path });
            return { bytes: new Uint8Array([0x89, 0x50, 0x4e, 0x47]), name: 'photo.png', totalSize: 4 };
        };

        app.fileOpen('/tmp/photo.png');
        await new Promise(r => setTimeout(r, 0));

        const img = document.querySelector('#fileViewContent img.file-media-preview');
        expect(img).toBeTruthy();
        expect(globalThis.URL.createObjectURL).toHaveBeenCalledTimes(1);
        const blob = globalThis.URL.createObjectURL.mock.calls[0][0];
        expect(blob.type).toBe('image/png');
        expect(img.getAttribute('src')).toBe('blob:preview');
    });

    it('opens pdf files as inline previews instead of downloading', async () => {
        const app = loadApp();

        app.fileOpen('/tmp/manual.pdf');
        await new Promise(r => setTimeout(r, 0));

        expect(app.downloaded).toEqual([]);
        expect(app.sent.map(m => m.type)).toEqual(['fetch_chunks']);
        const frame = document.querySelector('#fileViewContent iframe.file-pdf-preview');
        expect(frame).toBeTruthy();
        expect(frame.getAttribute('src')).toBe('blob:preview');
        expect(document.getElementById('fileEditorToggleView').style.display).toBe('none');
    });

    it('opens probed pdf files as inline previews', async () => {
        const app = loadApp();
        app._fileSend = function(msg, cb) {
            this.sent.push(msg);
            if (msg.type === 'file_probe') {
                cb({ data: 'application/pdf' });
            }
        };

        app.fileOpen('/tmp/manual.unknown');
        await new Promise(r => setTimeout(r, 0));

        expect(app.downloaded).toEqual([]);
        expect(app.sent.map(msg => msg.type)).toEqual(['file_probe', 'fetch_chunks']);
        expect(document.querySelector('#fileViewContent iframe.file-pdf-preview')).toBeTruthy();
    });

    it('opens probed media files as inline previews', async () => {
        const app = loadApp();
        app._fetchFileBytes = async function(path, opts) {
            this.sent.push({ type: 'fetch_chunks', cwd: path });
            return { bytes: new Uint8Array([1]), name: 'photo.unknown', totalSize: 1 };
        };
        app._fileSend = function(msg, cb) {
            this.sent.push(msg);
            if (msg.type === 'file_probe') {
                cb({ data: 'image/png' });
            }
        };

        app.fileOpen('/tmp/photo.unknown');
        await new Promise(r => setTimeout(r, 0));

        expect(app.sent.map(msg => msg.type)).toEqual(['file_probe', 'fetch_chunks']);
        const img = document.querySelector('#fileViewContent img.file-media-preview');
        expect(img).toBeTruthy();
        const blob = globalThis.URL.createObjectURL.mock.calls.at(-1)[0];
        expect(blob.type).toBe('image/png');
    });

    it('opens probed text files in the editor view', () => {
        const app = loadApp();
        app.showConfirm = vi.fn(async () => false);
        app._fileSend = function(msg, cb) {
            this.sent.push(msg);
            if (msg.type === 'file_probe') {
                cb({ data: 'text/plain; charset=utf-8' });
                return;
            }
            cb({ data: 'aGVsbG8gdGV4dA==', env: 'UTF-8' });
        };

        // Read responses are bound to their owning instance — mount an
        // ACTIVE Files surface first (same setup as files_preview_toolbar).
        app.sessions = [];
        app.terminals = { 'sid-1': { files: null } };
        app._activateFilesInstance('sid-1');
        app.fileOpen('/tmp/note.unknown');

        expect(app.sent.map(msg => msg.type)).toEqual(['file_probe', 'file_read']);
        expect(document.getElementById('fileEditorContent').value).toBe('hello text');
        expect(app.showConfirm).not.toHaveBeenCalled();
    });

    it('shows cached metadata with no dialog and keeps the card after a cancelled save', () => {
        const app = loadApp();
        app.showConfirm = vi.fn();
        app.fileDownload = vi.fn(async () => false);
        app._currentFileItems = { '/tmp/archive.zip': { size: 0, mod_time: '2026-12-01T00:00:00Z' } };
        app._fileSend = vi.fn((msg, cb) => cb({ data: 'application/octet-stream' }));
        app.fileOpen('/tmp/archive.zip');
        const card = document.querySelector('.file-download-card');
        expect(card.querySelector('.archive').textContent).toBe('ZIP');
        expect(card.textContent).toContain('0 B');
        expect(card.textContent).toContain('2026');
        expect(app._fileSend).toHaveBeenCalledTimes(1);
        expect(app.showConfirm).not.toHaveBeenCalled();
        expect(app.fileDownload).not.toHaveBeenCalled();
        card.querySelector('button').click();
        expect(app.fileDownload).toHaveBeenCalledWith('/tmp/archive.zip');
        expect(card.isConnected).toBe(true);
    });

    it('ignores late metadata and stale download buttons after opening another file', () => {
        const app = loadApp();
        const pending = [];
        app.fileDownload = vi.fn();
        app._fileSend = (msg, cb) => msg.type === 'file_probe'
            ? cb({ data: 'application/octet-stream' }) : pending.push(cb);
        app.fileOpen('/tmp/old.zip');
        const stale = document.querySelector('.file-download-card button');
        app.fileOpen('/tmp/new.bin');
        pending[0]({ data: JSON.stringify([{ name: 'old.zip', size: 1024 }]) });
        stale.click();
        expect(app.fileDownload).not.toHaveBeenCalled();
        expect(document.querySelector('.file-download-card').textContent).not.toContain('1.0 KB');
        expect(app.fileManagerEditing).toBe('/tmp/new.bin');
    });

    it('revokes the previous preview blob URL before rendering a new preview', async () => {
        const app = loadApp();
        globalThis.URL.createObjectURL = vi
            .fn()
            .mockReturnValueOnce('blob:preview-1')
            .mockReturnValueOnce('blob:preview-2');
        globalThis.URL.revokeObjectURL = vi.fn();

        app.fileOpen('/tmp/manual.pdf');
        await new Promise(r => setTimeout(r, 0));
        app.fileOpen('/tmp/manual.pdf');
        await new Promise(r => setTimeout(r, 0));

        expect(globalThis.URL.revokeObjectURL).toHaveBeenCalledWith('blob:preview-1');
    });

    it('shows a download card when file_probe does not answer before the fallback timeout', async () => {
        vi.useFakeTimers();
        const app = loadApp();
        app.showConfirm = vi.fn(async () => false);
        app._fileSend = function(msg) {
            this.sent.push(msg);
        };

        app.fileOpen('/tmp/archive.bin');
        await vi.advanceTimersByTimeAsync(1500);

        expect(app.sent.map(msg => msg.type)).toEqual(['file_probe', 'file_list']);
        expect(app.showConfirm).not.toHaveBeenCalled();
        expect(document.querySelector('.file-download-card').textContent).toContain('archive.bin');
    });
    it('issue11 reconstructs large text across chunk and UTF-8 boundaries before displaying it', () => {
        const app = loadApp();
        app.sessions = [];
        app.terminals = { 'sid-1': { files: null } };
        app._activateFilesInstance('sid-1');
        const text = '你好世界\n'.repeat(100_000);
        const bytes = new TextEncoder().encode(text);
        app._fileSend = (request, reply) => {
            expect(request.data).toBe('chunked-v1');
            for (let offset = 0; offset < bytes.length; offset += 131072) {
                const end = Math.min(bytes.length, offset + 131072);
                reply({ data: app._bytesToBase64(bytes.subarray(offset, end)), env: 'GBK', status: end === bytes.length ? 'ok' : 'more' });
                if (end < bytes.length) expect(document.getElementById('fileEditorContent').value).toBe('');
            }
        };
        app.fileOpen('/tmp/large.txt', true);
        expect(document.getElementById('fileEditorContent').value).toBe(text);
        expect(document.getElementById('fileEditorEncoding').textContent).toBe('GBK');
    });

    it('renders a full-featured video player with play/pause, seek, speed, zoom/fit, mute, and fullscreen', async () => {
        const app = loadApp();
        app._fetchFileBytes = async function(path) {
            this.sent.push({ type: 'fetch_chunks', cwd: path });
            return { bytes: new Uint8Array([0x00, 0x00, 0x00, 0x18]), name: 'clip.mp4', totalSize: 4 };
        };

        app.fileOpen('/tmp/clip.mp4');
        await new Promise(r => setTimeout(r, 0));

        const shell = document.querySelector('[data-file-video-shell]');
        const video = document.querySelector('#fileViewContent video.file-media-preview');
        expect(shell).toBeTruthy();
        expect(video).toBeTruthy();
        expect(video.getAttribute('src')).toBe('blob:preview');

        // Mock HTMLMediaElement properties/methods for jsdom
        let paused = true;
        let currentTime = 20;
        Object.defineProperty(video, 'paused', { configurable: true, get: () => paused });
        Object.defineProperty(video, 'duration', { configurable: true, value: 120 });
        Object.defineProperty(video, 'currentTime', {
            configurable: true,
            get: () => currentTime,
            set: (v) => { currentTime = v; },
        });
        video.play = vi.fn(() => {
            paused = false;
            video.dispatchEvent(new Event('play'));
            return Promise.resolve();
        });
        video.pause = vi.fn(() => {
            paused = true;
            video.dispatchEvent(new Event('pause'));
        });
        video.dispatchEvent(new Event('loadedmetadata'));
        expect(document.querySelector('[data-video-time-dur]').textContent).toBe('2:00');
        expect(document.querySelector('[data-video-time-cur]').textContent).toBe('0:20');

        // Play / Pause
        document.querySelector('[data-video-play-btn]').click();
        expect(video.play).toHaveBeenCalledTimes(1);
        expect(shell.classList.contains('is-playing')).toBe(true);
        document.querySelector('[data-video-play-btn]').click();
        expect(video.pause).toHaveBeenCalledTimes(1);
        expect(shell.classList.contains('is-playing')).toBe(false);

        // Seek -10s / +10s
        document.querySelector('[data-video-act="seek-fwd"]').click();
        expect(currentTime).toBe(30);
        document.querySelector('[data-video-act="seek-back"]').click();
        expect(currentTime).toBe(20);

        // Timeline range scrubber
        const seekInput = document.querySelector('[data-video-seek]');
        seekInput.value = '500';
        seekInput.dispatchEvent(new Event('input'));
        expect(currentTime).toBe(60);
        expect(document.querySelector('[data-video-time-cur]').textContent).toBe('1:00');

        // Playback speed menu
        const speedMenu = document.querySelector('[data-video-speed-menu]');
        expect(speedMenu.hidden).toBe(true);
        document.querySelector('[data-video-act="speed-toggle"]').click();
        expect(speedMenu.hidden).toBe(false);
        document.querySelector('[data-video-rate="1.5"]').click();
        expect(video.playbackRate).toBe(1.5);
        expect(document.querySelector('[data-video-act="speed-toggle"]').textContent).toBe('1.5×');
        expect(speedMenu.hidden).toBe(true);

        // Zoom in / reset + fit/fill toggle
        document.querySelector('[data-video-act="zoom-in"]').click();
        expect(document.querySelector('[data-video-act="zoom-reset"]').textContent).toBe('125%');
        expect(video.style.transform).toContain('scale(1.250)');
        document.querySelector('[data-video-act="zoom-reset"]').click();
        expect(document.querySelector('[data-video-act="zoom-reset"]').textContent).toBe('100%');
        expect(video.style.transform).toBe('');

        document.querySelector('[data-video-act="fit-toggle"]').click();
        expect(video.classList.contains('is-cover')).toBe(true);
        document.querySelector('[data-video-act="fit-toggle"]').click();
        expect(video.classList.contains('is-cover')).toBe(false);

        // Mute toggle
        expect(video.muted).toBe(false);
        document.querySelector('[data-video-act="mute"]').click();
        expect(video.muted).toBe(true);

        // Fullscreen toggle + Escape exit
        document.querySelector('[data-video-fs-btn]').click();
        expect(shell.classList.contains('is-pseudo-fullscreen')).toBe(true);
        document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
        expect(shell.classList.contains('is-pseudo-fullscreen')).toBe(false);

        // Teardown on revoke exits fullscreen cleanly
        document.querySelector('[data-video-fs-btn]').click();
        expect(shell.classList.contains('is-pseudo-fullscreen')).toBe(true);
        app._revokeFilePreviewUrl();
        expect(shell.classList.contains('is-pseudo-fullscreen')).toBe(false);
    });

});
