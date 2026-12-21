// @vitest-environment jsdom
import { describe, it, expect, beforeEach, vi } from 'vitest';
import { readSource } from './helpers/source.js';
import { File as NodeFile } from 'node:buffer';
import { fileApp, driveDownload, downloadSettled, mockBrowserDownload } from './helpers/file_transfer.js';

new Function(readSource('js/proto_gen.js'))();
globalThis.$root = globalThis.protobuf.roots.default;

function loadApp() {
    const app = fileApp();
    app._activeFilesSessionId = app.currentSessionId;
    app._errorCodeLine = (_nameOrCode, message) => message;
    return app;
}

describe('media/pdf preview via chunked fetch', () => {
    let clickSpy;
    beforeEach(() => {
        clickSpy = mockBrowserDownload();
        document.body.innerHTML = `
            <div id="fileBreadcrumb"></div>
            <div id="fileToolbar"></div>
            <div id="fileList"></div>
            <div id="fileEditor"></div>
            <button id="fileEditorToggleView"></button>
            <button id="fileEditorSaveBtn"></button>
            <span id="fileEditorEncoding"></span>
            <span id="fileEditorStatus"></span>
            <span id="fileEditorMeta"></span>
            <textarea id="fileEditorContent"></textarea>
            <div id="fileViewContent"></div>
        `;
    });

    it('_fetchFileBytes assembles chunks in order and reports progress', async () => {
        const app = loadApp();
        const seen = [];
        const promise = app._fetchFileBytes('/tmp/a.bin', {
            onProgress: (pct, got, total) => seen.push([pct, got, total]),
        });
        driveDownload(app);
        const result = await promise;
        expect(result.error).toBeUndefined();
        expect(Array.from(result.bytes)).toEqual([1, 2, 3, 4, 5]);
        expect(result.name).toBe('photo.jpg');
        expect(result.totalSize).toBe(5);
        expect(seen[0]).toEqual([50, 3, 5]);
        expect(seen[1]).toEqual([100, 5, 5]);
    });

    it('_fetchFileBytes resolves {error} on start error without bytes', async () => {
        const app = loadApp();
        const promise = app._fetchFileBytes('/tmp/missing.bin');
        driveDownload(app, { error: 'cannot stat' });
        const result = await promise;
        expect(result.error).toContain('cannot stat');
        expect(result.bytes).toBeUndefined();
        // Cancel frame sent so omtc aborts the transfer.
        expect(app.sentFrames.some(f => f.kind === 'cancel')).toBe(true);
    });

    it('_fetchFileBytes ignores the retired global transfer lock (mutex moved to the entry points)', async () => {
        const app = loadApp();
        // An upload on another session must not block a direct pull.
        app._pendingTransfer = { kind: 'upload', sessionId: 'sess-other' };
        const promise = app._fetchFileBytes('/tmp/a.bin');
        expect(app.sentFrames.filter(f => f.kind === 'start')).toHaveLength(1);
        driveDownload(app);
        const result = await promise;
        expect(result.error).toBeUndefined();
    });

    it('media preview shows progress until the image renders', async () => {
        const app = loadApp();
        const load = vi.spyOn(app, '_loadPreviewBytes');
        app.fileOpen('/tmp/photo.jpg');
        const statusEl = document.getElementById('fileEditorStatus');
        expect(document.querySelector('[data-file-preview-progress]')).not.toBeNull();
        driveDownload(app);
        await load.mock.results[0].value;

        const img = document.querySelector('#fileViewContent img.file-media-preview');
        expect(img).toBeTruthy();
        expect(img.getAttribute('src')).toBe('blob:mock');
        expect(statusEl.textContent).toBe('');
        expect(app.sentFrames.filter(f => f.kind === 'start')).toHaveLength(1);
    });

    it('media preview surfaces fetch errors in the status line', async () => {
        const app = loadApp();
        const load = vi.spyOn(app, '_loadPreviewBytes');
        app.fileOpen('/tmp/photo.jpg');
        const statusEl = document.getElementById('fileEditorStatus');

        driveDownload(app, { error: 'file exceeds 10MB limit' });
        await load.mock.results[0].value;

        expect(statusEl.textContent).toContain('10MB');
        expect(statusEl.style.color).toBe('var(--omt-danger)');
        expect(document.querySelector('#fileViewContent img.file-media-preview')).toBeNull();
    });

    it('stale preview results are dropped after the user navigates back', async () => {
        const app = loadApp();
        const load = vi.spyOn(app, '_loadPreviewBytes');
        app.fileOpen('/tmp/photo.jpg');
        app.fileEditorBack();
        driveDownload(app);
        await load.mock.results[0].value;
        // Render must not happen for the abandoned fetch.
        expect(document.querySelector('#fileViewContent img.file-media-preview')).toBeNull();
    });

    it('fileDownload keeps the completion notice open and the name out of its text', async () => {
        const app = loadApp();
        await app.fileDownload('/tmp/photo.jpg');
        driveDownload(app);
        await downloadSettled(app);

        expect(clickSpy).toHaveBeenCalled();
        expect(app.lastProgressHandle.done).toHaveBeenCalledTimes(1);
        const [doneText, doneOpts] = app.lastProgressHandle.done.mock.calls[0];
        // Name and size stay in the modal header.
        expect(doneText).toBe(app._fileT('files_download_browser_started'));
        expect(doneText).not.toContain('photo.jpg');
        expect(doneOpts).toEqual({ sticky: true });
    });
});

describe('unknown-kind preview probe', () => {
    beforeEach(() => {
        document.body.innerHTML = `
            <div id="fileBreadcrumb"></div>
            <div id="fileToolbar"></div>
            <div id="fileList"></div>
            <div id="fileEditor"></div>
            <button id="fileEditorToggleView"></button>
            <button id="fileEditorSaveBtn"></button>
            <button id="fileEditorWrapBtn"></button>
            <span id="fileEditorEncoding"></span>
            <span id="fileEditorStatus"></span>
            <span id="fileEditorMeta"></span>
            <textarea id="fileEditorContent"></textarea>
            <div id="fileViewContent"></div>
        `;
    });

    it('keeps unsupported binaries in Files and only downloads on request', () => {
        const app = loadApp();
        app._fileSend = vi.fn((msg, cb) => cb(msg.type === 'file_probe'
            ? { data: 'application/octet-stream' }
            : { data: JSON.stringify([{ name: 'bundle.apk', size: 2048 }]) }));
        app.showConfirm = vi.fn();
        app.fileDownload = vi.fn();
        app.fileOpen('/tmp/bundle.apk');
        const card = document.querySelector('.file-download-card');
        expect(card.textContent).toContain('bundle.apk');
        expect(card.textContent).toContain('2.0 KB');
        expect(card.querySelector('.file-download-icon.package').textContent).toBe('APK');
        expect(app.showConfirm).not.toHaveBeenCalled();
        expect(app.fileDownload).not.toHaveBeenCalled();
        card.querySelector('button').click();
        expect(app.fileDownload).toHaveBeenCalledWith('/tmp/bundle.apk');
        expect(card.isConnected).toBe(true);
        expect(app._fileSend.mock.calls.map(([msg]) => msg.type)).toEqual(['file_probe', 'file_list']);
    });

    it('surfaces a failed probe as an error instead of an unsupported-type prompt', () => {
        const app = loadApp();
        app._fileSend = vi.fn((msg, cb) => cb({ error: 'No such file or directory (os error 2)' }));
        app._renderUnsupportedFile = vi.fn();

        app.fileOpen('/tmp/missing.bin');

        expect(app._fileSend).toHaveBeenCalledWith(
            expect.objectContaining({ type: 'file_probe', cwd: '/tmp/missing.bin' }),
            expect.any(Function),
        );
        expect(app._renderUnsupportedFile).not.toHaveBeenCalled();
        expect(app.showMessage).toHaveBeenCalledWith(
            expect.any(String),
            'No such file or directory (os error 2)',
        );
    });

    it('still opens the preview when the probe resolves a supported kind', () => {
        const app = loadApp();
        app._fileSend = vi.fn((msg, cb) => {
            if (msg.type === 'file_probe') cb({ data: 'application/json' });
            else cb({ data: 'e30=' });
        });

        app.fileOpen('/tmp/thing.unknownext');

        expect(app.fileManagerEditing).toBe('/tmp/thing.unknownext');
        expect(app._fileViewerKind).toBe('text');
        expect(app.showMessage).not.toHaveBeenCalled();
    });
});


describe('upload storage errors', () => {
    it.each([
        ['write error: Quota exceeded (os error 122)', /storage quota.*\/mnt\/uploads.*different drive/i],
        ['fsync error: No space left on device (os error 28)', /drive.*\/mnt\/uploads.*full.*free up space/i],
        ['upload quota exceeded for this account', /^Upload failed: upload quota exceeded for this account$/],
    ])('shows the appropriate error for %s', async (error, expected) => {
        const app = loadApp();
        const file = new NodeFile(['test data'], 'note.txt');
        app._sendUploadChunk = (_sid, transferId) => {
            app._uploadAckCallbacks[transferId]({ error });
            return true;
        };
        expect(await app._fileUploadOne(file, { destDir: '/mnt/uploads' })).toBe(false);
        expect(app.lastProgressHandle.error).toHaveBeenCalledWith(expect.stringMatching(expected));
        expect(app.sentFrames).toContainEqual(expect.objectContaining({ kind: 'cancel', reason: error }));
        expect(app._uploadAckCallbacks).toEqual({});
    });
});

describe('issue11 chunked editor save', () => {
    it('uses bounded protobuf upload chunks and retains the original path write semantics', async () => {
        const app = loadApp();
        vi.stubGlobal('File', NodeFile);
        document.body.innerHTML = '<textarea id="fileEditorContent"></textarea><span id="fileEditorStatus"></span>';
        const content = '编辑后的中文内容\n'.repeat(100_000);
        document.getElementById('fileEditorContent').value = content;
        app.fileManagerEditing = '/notes/large.txt';
        app.terminals = { 'sess-1': { ws: app.ws, fileEditorWriteWs: app.ws } };
        const chunks = [];
        const requests = [];
        app._sendFrame = (_ws, header, body) => {
            expect(header.type).toBe(app._Proto.MsgType.TYPE_FILE_UPLOAD_CHUNK);
            expect(body.length).toBeLessThan(600000);
            const chunk = app._Proto.FileUploadChunkBody.decode(body);
            requests.push(chunk);
            chunks.push(chunk.data);
            queueMicrotask(() => app._uploadAckCallbacks[chunk.transferId]({ chunkIdx: chunk.chunkIdx, done: chunk.isFinal }));
            return true;
        };
        try { await app.fileEditorSave(); }
        finally { vi.unstubAllGlobals(); }
        expect(requests.length).toBeGreaterThan(2);
        expect(requests[0].writeInPlace).toBe(true);
        expect(requests[0].path).toBe('/notes');
        expect(requests[0].name).toBe('large.txt');
        expect(requests.at(-1).isFinal).toBe(true);
        expect(Buffer.compare(Buffer.concat(chunks.map((c) => Buffer.from(c))), Buffer.from(content))).toBe(0);
        expect(app._fileRawContent).toBe(content);
        expect(app._pendingTransfer).toBeNull();
    });
});


describe('issue11 editor compatibility', () => {
    it('keeps small saves on the legacy operation until the current transport proves support', async () => {
        const app = loadApp();
        document.body.innerHTML = '<textarea id="fileEditorContent">small</textarea><span id="fileEditorStatus"></span>';
        app.fileManagerEditing = '/notes/small.txt';
        app._fileUploadOne = vi.fn();
        app._fileSend = vi.fn((_request, reply) => { reply({ status: 'ok' }); return true; });
        await app.fileEditorSave();
        expect(app._fileUploadOne).not.toHaveBeenCalled();
        expect(app._fileSend).toHaveBeenCalledWith(expect.objectContaining({ type: 'file_write', cwd: '/notes/small.txt' }), expect.any(Function), app.ws);
        expect(app._fileRawContent).toBe('small');
    });
});
