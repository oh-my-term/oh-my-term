// @vitest-environment jsdom
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { readSource, fragmentClass } from './helpers/source.js';

const filesSrc = readSource('js/files.js');
const App = fragmentClass(filesSrc);

function createApp({ deviceVersion = '5.13.3', tauri = null } = {}) {
    document.body.innerHTML = `
        <div id="filesView">
            <div id="fileEditor">
                <span id="fileEditorStatus"></span>
                <span id="fileEditorEncoding"></span>
                <textarea id="fileEditorContent"></textarea>
                <div id="fileViewContent"></div>
            </div>
        </div>
    `;
    if (tauri) window.__TAURI__ = tauri;
    else delete window.__TAURI__;

    const app = new App();
    app._activeFilesSessionId = 's1';
    app.currentSessionId = 's1';
    app.fileManagerEditing = '/tmp/demo.mp4';
    app._fileCallbacks = {};
    app._currentFileItems = { '/tmp/demo.mp4': { name: 'demo.mp4', size: 2_000_000, is_dir: false } };
    app.terminals = { s1: { ws: { readyState: 1 }, deviceId: 'dev-1' } };
    app.sessions = [{ id: 's1', device_id: 'dev-1' }];
    app._deviceOmtcVersion = () => deviceVersion;
    app._fileT = (k) => k;
    app._fileTHtml = (k) => k;
    app.escAttr = (s) => String(s ?? '').replace(/"/g, '&quot;');
    app.escHtml = (s) => String(s ?? '');
    app._splitFilePanel = () => null;
    app._withFilesScope = (_scope, fn) => fn();
    app._fileState = () => app;
    app._filesElement = (id) => document.getElementById(id);
    app._fileSurfaceSessionId = () => 's1';
    app._fileSurfaceWs = () => app.terminals.s1.ws;
    app._filesDomAlive = () => true;
    app._updateFileEditorMeta = () => {};
    app._rememberPreviewBytes = vi.fn();
    app._renderMediaContent = vi.fn();
    app._fetchFileBytes = vi.fn(async () => ({ bytes: new Uint8Array([1, 2, 3]), totalSize: 3 }));
    return app;
}

describe('Streaming media preview (omt-media://) & backward-compatible fallback', () => {
    beforeEach(() => {
        delete window.__TAURI__;
    });
    afterEach(() => {
        delete window.__TAURI__;
        document.body.innerHTML = '';
    });

    it('streams video via omt-media://, answers range requests over file_read_range, and closes on revoke', async () => {
        let rangeHandler = null;
        const invoke = vi.fn(async (cmd, args) => {
            if (cmd === 'media_stream_open') {
                return {
                    stream_id: '0123456789abcdef0123456789abcdef',
                    url: 'omt-media://localhost/0123456789abcdef0123456789abcdef',
                    mime: args.mime,
                    total_size: args.totalSize,
                };
            }
            return null;
        });
        const listen = vi.fn(async (_event, cb) => {
            rangeHandler = cb;
            return () => {};
        });
        const app = createApp({ deviceVersion: '5.13.3', tauri: { core: { invoke }, event: { listen } } });
        app._fileSend = vi.fn((msg, cb) => {
            const req = JSON.parse(msg.data);
            setTimeout(() => cb({
                type: 'file_read_range_resp',
                status: 'ok',
                data: btoa('ABCD'),
                env: JSON.stringify({ offset: req.offset, length: 4, total_size: 2_000_000 }),
            }), 0);
            return true;
        });

        await app._loadPreviewBytes('/tmp/demo.mp4', 'demo.mp4', 'media', 'video/mp4');

        expect(app._fetchFileBytes).not.toHaveBeenCalled();
        const video = document.querySelector('#fileViewContent video.file-media-preview');
        expect(video).toBeTruthy();
        expect(video.getAttribute('src')).toBe('omt-media://localhost/0123456789abcdef0123456789abcdef');
        expect(invoke).toHaveBeenCalledWith('media_stream_open', { totalSize: 2_000_000, mime: 'video/mp4' });

        // Simulate native omt-media Range request arriving via Tauri event.
        expect(typeof rangeHandler).toBe('function');
        rangeHandler({
            payload: {
                stream_id: '0123456789abcdef0123456789abcdef',
                req_id: 'req-1',
                offset: 524288,
                length: 524288,
            },
        });
        await new Promise((r) => setTimeout(r, 20));
        expect(invoke).toHaveBeenCalledWith('media_stream_respond', {
            streamId: '0123456789abcdef0123456789abcdef',
            reqId: 'req-1',
            dataB64: btoa('ABCD'),
            error: null,
        });

        // Revoking preview closes the native stream cleanly.
        app._revokeFilePreviewUrl();
        expect(invoke).toHaveBeenCalledWith('media_stream_close', {
            streamId: '0123456789abcdef0123456789abcdef',
        });
    });

    it('falls back immediately to full-file preview in plain web browsers (no Tauri bridge)', async () => {
        const app = createApp({ deviceVersion: '5.13.3', tauri: null });
        app._fileSend = vi.fn();
        await app._loadPreviewBytes('/tmp/demo.mp4', 'demo.mp4', 'media', 'video/mp4');
        expect(app._fileSend).not.toHaveBeenCalled();
        expect(app._fetchFileBytes).toHaveBeenCalledTimes(1);
        expect(app._renderMediaContent).toHaveBeenCalledTimes(1);
    });

    it('falls back immediately with zero probe delay when remote omtc is older than 5.13.3', async () => {
        const invoke = vi.fn();
        const listen = vi.fn();
        const app = createApp({ deviceVersion: '5.13.2', tauri: { core: { invoke }, event: { listen } } });
        app._fileSend = vi.fn();
        await app._loadPreviewBytes('/tmp/demo.mp4', 'demo.mp4', 'media', 'video/mp4');
        expect(app._fileSend).not.toHaveBeenCalled();
        expect(invoke).not.toHaveBeenCalled();
        expect(app._fetchFileBytes).toHaveBeenCalledTimes(1);
    });

    it('falls back cleanly when running inside an older omtn shell without media_stream_open', async () => {
        const invoke = vi.fn(async () => { throw new Error('Command media_stream_open not found'); });
        const listen = vi.fn(async () => () => {});
        const app = createApp({ deviceVersion: '5.13.3', tauri: { core: { invoke }, event: { listen } } });
        app._fileSend = vi.fn((msg, cb) => {
            setTimeout(() => cb({
                type: 'file_read_range_resp',
                status: 'ok',
                data: btoa('A'),
                env: JSON.stringify({ offset: 0, length: 1, total_size: 2_000_000 }),
            }), 0);
            return true;
        });

        await app._loadPreviewBytes('/tmp/demo.mp4', 'demo.mp4', 'media', 'video/mp4');
        expect(invoke).toHaveBeenCalledWith('media_stream_open', { totalSize: 2_000_000, mime: 'video/mp4' });
        expect(app._fetchFileBytes).toHaveBeenCalledTimes(1);
        expect(app._renderMediaContent).toHaveBeenCalledTimes(1);
    });

    it('falls back to full-file preview if the video element errors before loadedmetadata', async () => {
        const invoke = vi.fn(async (cmd, args) => {
            if (cmd === 'media_stream_open') {
                return {
                    stream_id: 'abcdefabcdefabcdefabcdefabcdefab',
                    url: 'omt-media://localhost/abcdefabcdefabcdefabcdefabcdefab',
                    mime: args.mime,
                    total_size: args.totalSize,
                };
            }
            return null;
        });
        const listen = vi.fn(async () => () => {});
        const app = createApp({ deviceVersion: '5.13.3', tauri: { core: { invoke }, event: { listen } } });
        app._fileSend = vi.fn((msg, cb) => {
            setTimeout(() => cb({
                type: 'file_read_range_resp',
                status: 'ok',
                data: btoa('A'),
                env: JSON.stringify({ offset: 0, length: 1, total_size: 2_000_000 }),
            }), 0);
            return true;
        });

        await app._loadPreviewBytes('/tmp/demo.mp4', 'demo.mp4', 'media', 'video/mp4');
        const video = document.querySelector('#fileViewContent video.file-media-preview');
        expect(video).toBeTruthy();
        video.dispatchEvent(new Event('error'));
        await new Promise((r) => setTimeout(r, 20));
        expect(invoke).toHaveBeenCalledWith('media_stream_close', {
            streamId: 'abcdefabcdefabcdefabcdefabcdefab',
        });
        expect(app._fetchFileBytes).toHaveBeenCalledTimes(1);
    });

    it('renders a draggable thumb on the video scrubber and seeks on direct click or pointer drag', () => {
        const app = createApp();
        const viewEl = document.getElementById('fileViewContent');
        app._mountVideoPlayer(viewEl, { src: 'blob:demo', name: 'demo.mp4', mime: 'video/mp4', isStream: false });

        const video = viewEl.querySelector('video.file-media-preview');
        const scrubber = viewEl.querySelector('[data-video-scrubber]');
        const thumb = viewEl.querySelector('[data-video-thumb]');
        const played = viewEl.querySelector('[data-video-played]');
        const seekInput = viewEl.querySelector('[data-video-seek]');
        expect(scrubber).toBeTruthy();
        expect(thumb).toBeTruthy();

        Object.defineProperty(video, 'duration', { configurable: true, value: 120 });
        scrubber.getBoundingClientRect = () => ({ left: 100, right: 300, width: 200, top: 0, bottom: 24, height: 24 });

        // Direct click at 50% (clientX = 200) seeks to 60s and updates played bar + thumb.
        scrubber.dispatchEvent(new MouseEvent('click', { clientX: 200, bubbles: true }));
        expect(video.currentTime).toBeCloseTo(60, 2);
        expect(parseFloat(played.style.width)).toBe(50);
        expect(parseFloat(thumb.style.left)).toBe(50);
        expect(seekInput.value).toBe('500');

        // Pointer drag from 25% (150) to 75% (250) moves thumb and currentTime live.
        const downEv = new MouseEvent('pointerdown', { clientX: 150, button: 0, bubbles: true, cancelable: true });
        scrubber.dispatchEvent(downEv);
        expect(scrubber.classList.contains('is-scrubbing')).toBe(true);
        expect(video.currentTime).toBeCloseTo(30, 2);
        expect(parseFloat(thumb.style.left)).toBe(25);

        const moveEv = new MouseEvent('pointermove', { clientX: 250, bubbles: true });
        scrubber.dispatchEvent(moveEv);
        expect(video.currentTime).toBeCloseTo(90, 2);
        expect(parseFloat(thumb.style.left)).toBe(75);

        scrubber.dispatchEvent(new MouseEvent('pointerup', { clientX: 250, bubbles: true }));
        expect(scrubber.classList.contains('is-scrubbing')).toBe(false);
    });
});
