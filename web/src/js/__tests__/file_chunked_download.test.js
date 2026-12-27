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

    it('tracks real-time and average speeds, shows file-window restore bar after collapse, and reopens modal on re-download', async () => {
        const app = fileApp();
        const root = document.createElement('div');
        const dlBar = document.createElement('div');
        dlBar.id = 'fileDownloadBar';
        dlBar.hidden = true;
        root.appendChild(dlBar);
        document.body.appendChild(root);
        app._getFilesInstance = (sid) => (sid === 'sess-1' ? { root } : null);

        await app.fileDownload('/tmp/movie.mp4');
        const task = app._downloadTasks.get('sess-1');
        const { xfer } = app.sentFrames[0];
        app._downloadStartCallbacks[xfer]({ transferId: xfer, totalSize: 1024 * 1024, totalChunks: 4, name: 'movie.mp4', error: '' });
        app._recordDownloadSpeedSample(task, 0, 1000);
        app._recordDownloadSpeedSample(task, 1024 * 1024, 1500);
        app._recordDownloadSpeedSample(task, 3 * 1024 * 1024, 2000);
        task.state = 'pulling';
        task.receivedBytes = 3 * 1024 * 1024;
        task.totalBytes = 4 * 1024 * 1024;
        app._updateDownloadModal(task, true);

        const speedText = app._downloadSpeedText(task);
        expect(speedText).toContain('MB/s');
        expect(app.lastProgressHandle.update).toHaveBeenLastCalledWith(
            expect.any(Number),
            expect.any(String),
            expect.objectContaining({ transferred: 3 * 1024 * 1024, total: 4 * 1024 * 1024 }),
            expect.objectContaining({ speedText }),
        );

        // Collapse modal -> File Window download bar stays visible with restore button.
        app._collapseDownloadTask(task);
        expect(task.modal).toBeNull();
        expect(task.collapsed).toBe(true);
        expect(dlBar.hidden).toBe(false);
        const restoreBtn = dlBar.querySelector('[data-file-dl-restore]');
        expect(restoreBtn).not.toBeNull();

        // Clicking Download while collapsed restores the progress modal instead of dead-ending on busy error.
        await app.fileDownload('/tmp/movie.mp4');
        expect(task.modal).not.toBeNull();
        expect(task.collapsed).toBe(false);
        expect(app.showMessage).not.toHaveBeenCalled();

        // Collapse again and click the File Window bar's restore button.
        app._collapseDownloadTask(task);
        restoreBtn.click();
        expect(task.modal).not.toBeNull();

        // Clean up active transfer.
        app._cancelDownloadTask(task);
        await app._runDownloadTask.mock.results[0].value;
        root.remove();
    });

    it('preserves partial chunks on failure and resumes from offset via FileDownloadStartBody', async () => {
        const app = fileApp();
        const click = mockBrowserDownload();
        const root = document.createElement('div');
        const dlBar = document.createElement('div');
        dlBar.id = 'fileDownloadBar';
        dlBar.hidden = true;
        root.appendChild(dlBar);
        document.body.appendChild(root);
        app._getFilesInstance = (sid) => (sid === 'sess-1' ? { root } : null);

        await app.fileDownload('/tmp/big.bin');
        const firstStart = app.sentFrames[0];
        app._downloadStartCallbacks[firstStart.xfer]({
            transferId: firstStart.xfer,
            totalSize: 8,
            totalChunks: 2,
            name: 'big.bin',
            error: '',
        });
        // Receive chunk 0 (4 bytes), then disconnect mid-download.
        app._downloadChunkCallbacks[firstStart.xfer]({
            transferId: firstStart.xfer,
            chunkIdx: 0,
            isFinal: false,
            data: new Uint8Array([10, 20, 30, 40]),
        });
        app._abortPendingTransferOnDisconnect('sess-1', 'network drop');
        await app._runDownloadTask.mock.results[0].value;

        const failedTask = app._downloadTasks.get('sess-1');
        expect(failedTask.terminalState).toBe('error');
        expect(failedTask.partial?.receivedBytes).toBe(4);
        expect(dlBar.hidden).toBe(false);
        const resumeBtn = dlBar.querySelector('[data-file-dl-resume]');
        expect(resumeBtn).not.toBeNull();
        expect(app.lastProgressHandle.error).toHaveBeenCalledWith(
            expect.any(String),
            expect.objectContaining({
                actions: expect.arrayContaining([
                    expect.objectContaining({ attr: 'data-progress-resume' }),
                ]),
            }),
        );

        // Resume from offset=4; omtc honors resumeOffset=4 and streams chunk 1 only.
        resumeBtn.click();
        const resumeStart = app.sentFrames.filter(f => f.kind === 'start')[1];
        expect(resumeStart.opts).toEqual({ offset: 4, expectedSize: 8 });
        app._downloadStartCallbacks[resumeStart.xfer]({
            transferId: resumeStart.xfer,
            totalSize: 8,
            totalChunks: 2,
            name: 'big.bin',
            error: '',
            resumeOffset: 4,
        });
        app._downloadChunkCallbacks[resumeStart.xfer]({
            transferId: resumeStart.xfer,
            chunkIdx: 1,
            isFinal: true,
            data: new Uint8Array([50, 60, 70, 80]),
        });
        await app._runDownloadTask.mock.results[1].value;

        expect(app._downloadTasks.get('sess-1').terminalState).toBe('done');
        expect(click).toHaveBeenCalledOnce();
        root.remove();
    });
});
