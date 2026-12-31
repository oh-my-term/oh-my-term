// @vitest-environment jsdom
import { describe, it, expect, beforeEach, vi } from 'vitest';
import { readSource } from './helpers/source.js';

const filesSource = readSource('js/files.js');
const stylesSource = readSource('styles.css');

function createApp(overrides = {}) {
    globalThis.window = globalThis;
    globalThis.URL.createObjectURL = vi.fn(() => 'blob:video-test');
    globalThis.URL.revokeObjectURL = vi.fn();
    const src = `
        class Harness {
            constructor() {
                this.currentSessionId = 'sid-1';
                this._activeFilesSessionId = 'sid-1';
                this.fileManagerPath = '/videos';
                this.fileManagerEditing = '/videos/clip.mp4';
                this.downloaded = [];
                this.retried = 0;
            }
            escHtml(s) { return String(s).replace(/[&<>"']/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c])); }
            escAttr(s) { return this.escHtml(s); }
            _fileT(k) { return k; }
            _applyTextWrap() {}
            _renderBreadcrumb() {}
            _updateFileEditorMeta() {}
            _applyFileViewMode() {}
            showMessage() {}
            ${filesSource}
        }
        return new Harness();
    `;
    const app = new Function(src)();
    app.fileDownload = function(path) { this.downloaded.push(path); };
    Object.assign(app, overrides);
    return app;
}

describe('Files video player UX, error diagnostics, shrink zoom, and video-only rotation', () => {
    beforeEach(() => {
        vi.useRealTimers();
        document.body.innerHTML = `
            <div id="filesView">
                <div id="fileBreadcrumb"></div>
                <div id="fileToolbar"></div>
                <div id="fileList"></div>
                <div id="fileEditor">
                    <div id="fileEditorToolbar"></div>
                    <textarea id="fileEditorContent"></textarea>
                    <span id="fileEditorEncoding"></span>
                    <span id="fileEditorStatus"></span>
                    <div id="fileViewContent"></div>
                </div>
            </div>
        `;
    });

    it('shows loading spinner initially, hides it on loadedmetadata, and renders structured error UI with retry and download actions', () => {
        const app = createApp();
        const viewEl = document.getElementById('fileViewContent');
        const onRetry = vi.fn();
        app._mountVideoPlayer(viewEl, {
            src: 'http://127.0.0.1:9999/media/test',
            name: 'clip.mp4',
            path: '/videos/clip.mp4',
            mime: 'video/mp4',
            isStream: true,
            onRetry,
        });

        expect(viewEl.classList.contains('file-video-view')).toBe(true);
        const shell = viewEl.querySelector('[data-file-video-shell]');
        const video = viewEl.querySelector('video.file-media-preview');
        const loading = viewEl.querySelector('[data-file-video-loading]');
        const errorBox = viewEl.querySelector('[data-file-video-error]');
        const errorDetail = viewEl.querySelector('[data-file-video-error-detail]');

        expect(shell.classList.contains('is-loading')).toBe(true);
        expect(loading.hidden).toBe(false);
        expect(errorBox.hidden).toBe(true);

        // Simulate browser reporting unsupported codec (MEDIA_ERR_SRC_NOT_SUPPORTED = 4).
        Object.defineProperty(video, 'error', {
            configurable: true,
            value: { code: 4, message: 'DEMUXER_ERROR_NO_SUPPORTED_STREAMS' },
        });
        video.dispatchEvent(new Event('error'));

        expect(shell.classList.contains('is-loading')).toBe(false);
        expect(shell.classList.contains('is-error')).toBe(true);
        expect(loading.hidden).toBe(true);
        expect(errorBox.hidden).toBe(false);
        expect(errorDetail.textContent).toContain('MEDIA_ERR_SRC_NOT_SUPPORTED');
        expect(errorDetail.textContent).toContain('video/mp4');

        viewEl.querySelector('[data-video-act="retry"]').click();
        expect(onRetry).toHaveBeenCalledTimes(1);

        viewEl.querySelector('[data-video-act="download"]').click();
        expect(app.downloaded).toEqual(['/videos/clip.mp4']);
    });

    it('clears loading overlay once loadedmetadata fires', () => {
        const app = createApp();
        const viewEl = document.getElementById('fileViewContent');
        app._mountVideoPlayer(viewEl, { src: 'blob:ok', name: 'ok.mp4', mime: 'video/mp4', isStream: false });

        const shell = viewEl.querySelector('[data-file-video-shell]');
        const video = viewEl.querySelector('video.file-media-preview');
        const loading = viewEl.querySelector('[data-file-video-loading]');
        expect(loading.hidden).toBe(false);

        video.dispatchEvent(new Event('loadedmetadata'));
        expect(shell.classList.contains('is-loading')).toBe(false);
        expect(loading.hidden).toBe(true);
    });

    it('skips full-file RAM fallback on codec error for large streamed videos (>32 MiB)', async () => {
        const app = createApp();
        const invoke = vi.fn(async (cmd) => {
            if (cmd === 'media_stream_open') {
                return { stream_id: 'stream-big-1', url: 'http://127.0.0.1:4242/media/stream-big-1' };
            }
            return null;
        });
        app._mediaStreamBridge = () => ({ invoke, listen: vi.fn(async () => () => {}) });
        app._omtcSupportsFileReadRange = () => true;
        app._fileReadRange = vi.fn(async () => ({ ok: true, totalSize: 64 * 1024 * 1024, bytes: new Uint8Array([0]) }));
        app._loadPreviewBytes = vi.fn();
        app._fileSurfaceSessionId = () => 'sid-1';
        app._fileState()._filePreviewSeq = 1;
        app._fileState().fileManagerEditing = '/videos/hevc_big.mp4';

        const ok = await app._tryOpenMediaStreamPreview({
            sid: 'sid-1',
            ws: {},
            scope: null,
            seq: 1,
            path: '/videos/hevc_big.mp4',
            name: 'hevc_big.mp4',
            mime: 'video/mp4',
            statusEl: document.getElementById('fileEditorStatus'),
        });
        expect(ok).toBe(true);

        const video = document.querySelector('#fileViewContent video.file-media-preview');
        Object.defineProperty(video, 'error', { configurable: true, value: { code: 4, message: 'Codec not supported' } });
        video.dispatchEvent(new Event('error'));

        expect(app._loadPreviewBytes).not.toHaveBeenCalled();
        expect(document.querySelector('[data-file-video-error]').hidden).toBe(false);
    });

    it('allows shrinking video below 100% down to 50% and resetting back to 100%', () => {
        const app = createApp();
        const viewEl = document.getElementById('fileViewContent');
        app._mountVideoPlayer(viewEl, { src: 'blob:zoom', name: 'zoom.mp4', mime: 'video/mp4', isStream: false });

        const video = viewEl.querySelector('video.file-media-preview');
        const zoomOut = viewEl.querySelector('[data-video-act="zoom-out"]');
        const zoomReset = viewEl.querySelector('[data-video-act="zoom-reset"]');

        zoomOut.click();
        expect(zoomReset.textContent).toBe('80%');
        expect(video.style.transform).toContain('scale(0.800)');

        // Clicking zoom-out repeatedly clamps at 50% (0.5).
        zoomOut.click();
        zoomOut.click();
        zoomOut.click();
        expect(zoomReset.textContent).toBe('50%');
        expect(video.style.transform).toContain('scale(0.500)');

        zoomReset.click();
        expect(zoomReset.textContent).toBe('100%');
        expect(video.style.transform).toBe('');
    });

    it('rotates only the video area in both inline and fullscreen modes, and maps rotated fullscreen scrubber to clientY', () => {
        const app = createApp();
        const viewEl = document.getElementById('fileViewContent');
        app._mountVideoPlayer(viewEl, { src: 'blob:rot', name: 'rot.mp4', mime: 'video/mp4', isStream: false });

        const shell = viewEl.querySelector('[data-file-video-shell]');
        const stage = viewEl.querySelector('[data-file-video-stage]');
        const video = viewEl.querySelector('video.file-media-preview');
        const rotateBtn = viewEl.querySelector('[data-video-rotate-btn]');
        const fsBtn = viewEl.querySelector('[data-video-fs-btn]');
        const scrubber = viewEl.querySelector('[data-video-scrubber]');

        Object.defineProperty(stage, 'clientWidth', { configurable: true, value: 360 });
        Object.defineProperty(stage, 'clientHeight', { configurable: true, value: 240 });
        Object.defineProperty(video, 'duration', { configurable: true, value: 100 });

        // Inline rotation rotates only the video inside the stage, leaving app & controls untouched.
        rotateBtn.click();
        expect(stage.classList.contains('is-inline-rotated')).toBe(true);
        expect(shell.classList.contains('is-rotated')).toBe(false);
        expect(rotateBtn.getAttribute('aria-pressed')).toBe('true');
        expect(stage.style.getPropertyValue('--video-rot-w')).toBe('240px');
        expect(stage.style.getPropertyValue('--video-rot-h')).toBe('360px');
        expect(video.style.transform).toContain('rotate(90deg)');

        // Entering fullscreen transfers rotation cleanly to the fullscreen video shell.
        fsBtn.click();
        expect(shell.classList.contains('is-pseudo-fullscreen')).toBe(true);
        expect(shell.classList.contains('is-rotated')).toBe(true);
        expect(stage.classList.contains('is-inline-rotated')).toBe(false);
        expect(video.style.transform).not.toContain('rotate(90deg)');

        // In rotated fullscreen, scrubbing maps vertically along clientY.
        scrubber.getBoundingClientRect = () => ({ left: 10, right: 34, width: 24, top: 100, bottom: 500, height: 400 });
        scrubber.dispatchEvent(new MouseEvent('click', { clientX: 20, clientY: 300, bubbles: true }));
        expect(video.currentTime).toBeCloseTo(50, 2);

        // Exiting fullscreen restores inline video rotation.
        fsBtn.click();
        expect(shell.classList.contains('is-rotated')).toBe(false);
        expect(stage.classList.contains('is-inline-rotated')).toBe(true);

        // Toggling rotate off clears inline rotation completely.
        rotateBtn.click();
        expect(stage.classList.contains('is-inline-rotated')).toBe(false);
        expect(rotateBtn.getAttribute('aria-pressed')).toBe('false');
        expect(video.style.transform).toBe('');
    });

    it('maps video/quicktime to video/mp4 when the browser rejects quicktime but supports mp4', () => {
        const app = createApp();
        const origCreate = document.createElement.bind(document);
        const spy = vi.spyOn(document, 'createElement').mockImplementation((tag, opts) => {
            const el = origCreate(tag, opts);
            if (tag === 'video') {
                el.canPlayType = (type) => (type === 'video/mp4' ? 'probably' : '');
            }
            return el;
        });
        try {
            expect(app._resolvePlayableVideoMime('video/quicktime')).toBe('video/mp4');
            expect(app._mediaMimeType('sample.m4v')).toBe('video/mp4');
        } finally {
            spy.mockRestore();
        }
    });

    it('keeps video view non-scrolling with flex min-height: 0 and compact landscape rules in CSS', () => {
        expect(stylesSource).toMatch(/\.file-video-view\s*\{[^}]*overflow:\s*hidden\s*!important/s);
        expect(stylesSource).toMatch(/\.file-video-stage\s*\{[^}]*flex:\s*1\s+1\s+0;[^}]*min-height:\s*0;/s);
        expect(stylesSource).toMatch(/@media\s*\(max-width:\s*640px\),\s*\(max-height:\s*520px\)\s*\{[^}]*#filesView\s*\{[^}]*padding-block:\s*2px\s*!important/s);
        expect(stylesSource).toMatch(/\.file-video-shell\.is-pseudo-fullscreen\.is-rotated\s*\{[^}]*rotate\(90deg\)/s);
    });
});
