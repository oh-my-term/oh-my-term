// @vitest-environment jsdom
import { describe, it, expect } from 'vitest';
import { fileApp, mockBrowserDownload, driveDownload, downloadSettled } from './helpers/file_transfer.js';

describe('chunked fileDownload', () => {
    it('sends start, accumulates chunks, builds blob on final', async () => {
        const app = fileApp();
        const click = mockBrowserDownload();
        await app.fileDownload('/tmp/foo.bin');
        expect(app.sentFrames[0].kind).toBe('start');
        driveDownload(app, { name: 'foo.bin' });
        await downloadSettled(app);
        expect(click).toHaveBeenCalledOnce();
        expect(click.mock.instances[0].download).toBe('foo.bin');
    });

    it('start error surfaces progress.error and aborts', async () => {
        const app = fileApp();
        await app.fileDownload('/tmp/missing.bin');
        driveDownload(app, { name: '', totalSize: 0, chunks: [], error: 'cannot stat: file not found' });
        await downloadSettled(app);
        expect(app.lastProgressHandle.error).toHaveBeenCalled();
        expect(app.lastProgressHandle.error.mock.calls[0][0]).toContain('cannot stat');
    });

    it('size mismatch on final triggers progress.error and skips anchor click', async () => {
        const app = fileApp();
        const click = mockBrowserDownload();
        await app.fileDownload('/tmp/x.bin');
        driveDownload(app, { name: 'x.bin', totalSize: 100, chunks: [new Uint8Array(50)] });
        await downloadSettled(app);
        expect(app.lastProgressHandle.error).toHaveBeenCalled();
        expect(app.lastProgressHandle.error.mock.calls[0][0]).toContain('Size mismatch');
        expect(click).not.toHaveBeenCalled();
    });
});
