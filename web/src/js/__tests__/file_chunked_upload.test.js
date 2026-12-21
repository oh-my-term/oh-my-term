// @vitest-environment jsdom
import { describe, it, expect, beforeEach, vi } from 'vitest';
import { fileApp } from './helpers/file_transfer.js';

function loadApp({ ackDelay = 0, error = '', onChunk } = {}) {
    const app = fileApp();
    app.fileListDir = vi.fn();
    app._sendUploadChunk = (sid, xfer, idx, isFinal, total, name, path, data, ws) => {
        app.sentFrames.push({ kind: 'chunk', sid, xfer, idx, isFinal, total, name, path, data, ws });
        onChunk?.(idx);
        setTimeout(() => {
            app._uploadAckCallbacks[xfer]?.({ transferId: xfer, chunkIdx: idx, error, done: isFinal });
        }, ackDelay);
    };
    return app;
}

function makeFile(bytes, name = 'test.bin') {
    return new File([bytes], name);
}

describe('chunked fileUpload', () => {
    beforeEach(() => {
        document.body.innerHTML = '<input id="fileUploadInput" type="file" />';
        localStorage.clear();
        return () => vi.useRealTimers();
    });

    it('single small file sends one chunk with is_final=true', async () => {
        const app = loadApp();
        const data = new Uint8Array([1, 2, 3, 4, 5]);
        await app.fileUpload(makeFile(data, 'small.bin'));
        const chunks = app.sentFrames.filter(f => f.kind === 'chunk');
        expect(chunks.length).toBe(1);
        expect(chunks[0].idx).toBe(0);
        expect(chunks[0].isFinal).toBe(true);
        expect(chunks[0].name).toBe('small.bin');
        expect(Array.from(chunks[0].data)).toEqual([1, 2, 3, 4, 5]);
        expect(app.fileListDir).toHaveBeenCalled();
    });

    it('empty file sends one zero-byte chunk', async () => {
        const app = loadApp();
        await app.fileUpload(makeFile(new Uint8Array(0), 'empty.txt'));
        const chunks = app.sentFrames.filter(f => f.kind === 'chunk');
        expect(chunks.length).toBe(1);
        expect(chunks[0].isFinal).toBe(true);
        expect(chunks[0].data.length).toBe(0);
    });

    it('large file starts with 256 KiB chunks, awaits ack between each', async () => {
        const app = loadApp();
        const CHUNK = 256 * 1024;
        const data = new Uint8Array(CHUNK * 2 + 100);
        for (let i = 0; i < data.length; i++) data[i] = i & 0xff;
        await app.fileUpload(makeFile(data, 'big.bin'));
        const chunks = app.sentFrames.filter(f => f.kind === 'chunk');
        expect(chunks.length).toBeGreaterThan(1);
        expect(chunks[0].idx).toBe(0);
        expect(chunks[0].isFinal).toBe(false);
        expect(chunks[0].data.length).toBe(CHUNK);
        expect(chunks[0].name).toBe('big.bin');
        expect(chunks[1].idx).toBe(1);
        expect(chunks[1].name).toBe('');  // only chunk 0 carries name
        expect(chunks[chunks.length - 1].isFinal).toBe(true);
    });

    it('accepts multiple files from the upload picker and uploads them sequentially', async () => {
        const app = loadApp();
        await app.fileUploadFiles([
            makeFile(new Uint8Array([1, 2]), 'one.txt'),
            makeFile(new Uint8Array([3, 4, 5]), 'two.txt'),
        ]);
        const chunks = app.sentFrames.filter(f => f.kind === 'chunk');
        expect(chunks.map(c => c.name).filter(Boolean)).toEqual(['one.txt', 'two.txt']);
        expect(app.fileListDir).toHaveBeenCalledTimes(1);
    });

    it('continues an upload on the original session websocket after switching sessions', async () => {
        const app = loadApp({
            onChunk(idx) {
                if (idx === 0) app.currentSessionId = 'sess-2';
            },
        });
        app.terminals = {
            'sess-1': { ws: { readyState: 1, label: 'original' } },
            'sess-2': { ws: { readyState: 1, label: 'other' } },
        };
        await app.fileUpload(makeFile(new Uint8Array(300 * 1024), 'switch.bin'));
        const chunks = app.sentFrames.filter(f => f.kind === 'chunk');
        expect(chunks.length).toBeGreaterThan(1);
        expect(chunks.every(c => c.sid === 'sess-1')).toBe(true);
        expect(chunks.every(c => c.ws === app.terminals['sess-1'].ws)).toBe(true);
    });

    it.each([
        ['fast', 10, 1024, 512],
        ['slow', 2500, 700, 128],
    ])('%s acknowledgements (%d ms) adjust the chunk size', async (speed, ackDelay, sizeKiB, nextKiB) => {
        vi.useFakeTimers();
        const app = loadApp({ ackDelay });
        const promise = app.fileUpload(makeFile(new Uint8Array(sizeKiB * 1024), speed + '.bin'));
        await vi.runAllTimersAsync();
        await promise;
        const sizes = app.sentFrames.filter(f => f.kind === 'chunk').map(f => f.data.length);
        expect(sizes[0]).toBe(256 * 1024);
        // The final partial chunk can be small even if no adjustment happened.
        expect(sizes[1]).toBe(nextKiB * 1024);
    });

    it('reports upload progress as a percentage with two decimals', async () => {
        const app = loadApp();
        await app.fileUpload(makeFile(new Uint8Array(300 * 1024), 'percent.bin'));
        const labels = app.lastProgressHandle.update.mock.calls.map(call => call[1]);
        expect(labels.some(text => /Uploaded \d+\.\d{2}%/.test(text))).toBe(true);
    });

    it('error ack aborts and surfaces error via progress.error', async () => {
        const app = loadApp({ error: 'disk full' });
        const data = new Uint8Array(256 * 1024 + 10);
        await app.fileUpload(makeFile(data, 'fail.bin'));
        const chunks = app.sentFrames.filter(f => f.kind === 'chunk');
        expect(chunks.length).toBe(1);  // aborted after first ack
        expect(app.lastProgressHandle.error).toHaveBeenCalled();
        const errMsg = app.lastProgressHandle.error.mock.calls[0][0];
        expect(errMsg).toContain('disk full');
    });

    it('no browser-side size ceiling: an oversized file starts uploading and the device limit rejects at chunk 0', async () => {
        const app = loadApp({ error: 'file exceeds device limit' });
        const big = makeFile(new Uint8Array(1), 'big.bin');
        Object.defineProperty(big, 'size', { value: 51 * 1024 * 1024 });
        await app.fileUpload(big);
        const starts = app.sentFrames.filter(f => f.kind === 'chunk');
        expect(starts).toHaveLength(1);
        expect(starts[0]).toMatchObject({ idx: 0, total: big.size, isFinal: false });
        expect(app.lastProgressHandle.error).toHaveBeenCalledWith(expect.stringContaining('device limit'));
    });
});
