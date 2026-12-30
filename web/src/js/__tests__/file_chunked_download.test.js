// @vitest-environment jsdom
import { describe, it, expect, vi } from 'vitest';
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

    it('streams directly to native save_file_write via raw binary IPC, sends window acks, and commits without a second save pass', async () => {
        const app = fileApp();
        app._shellInfo = { desktop_shell: true, files_save: true, files_save_raw: true };
        app._showFileSavedModal = vi.fn();
        const writes = [];
        const calls = [];
        const invoke = vi.fn(async (cmd, payload) => {
            calls.push(cmd);
            if (cmd === 'save_file_begin') return 'sf-raw-1';
            if (cmd === 'save_file_write') {
                expect(payload).toBeInstanceOf(Uint8Array);
                const hLen = (payload[0] << 8) | payload[1];
                const handle = new TextDecoder().decode(payload.subarray(2, 2 + hLen));
                expect(handle).toBe('sf-raw-1');
                writes.push(payload.slice(2 + hLen));
                return null;
            }
            if (cmd === 'save_file_commit') return '/Users/me/Downloads/big.bin';
            return null;
        });
        app._shellDownloadInvoke = () => invoke;

        await app.fileDownload('/tmp/big.bin');
        const start = app.sentFrames[0];
        expect(start.kind).toBe('start');
        expect(start.opts.windowBytes).toBe(16 * 1024 * 1024);

        // 6 chunks x 256 KiB = 1.5 MiB with 4 MiB active window (ackStep = 1 MiB).
        const chunkSize = 256 * 1024;
        const totalSize = chunkSize * 6;
        app._downloadStartCallbacks[start.xfer]({
            transferId: start.xfer,
            totalSize,
            totalChunks: 6,
            name: 'big.bin',
            error: '',
            windowBytes: 4 * 1024 * 1024,
        });

        // Push first 4 chunks (1 MiB) — writer should flush concurrently BEFORE final chunk arrives!
        for (let i = 0; i < 4; i++) {
            const buf = new Uint8Array(chunkSize);
            buf.fill(i + 1);
            app._downloadChunkCallbacks[start.xfer]({
                transferId: start.xfer,
                chunkIdx: i,
                isFinal: false,
                data: buf,
            });
        }
        await new Promise((r) => setTimeout(r, 20));
        expect(writes.length).toBeGreaterThanOrEqual(1);
        const acksMid = app.sentFrames.filter((f) => f.kind === 'ack');
        expect(acksMid.length).toBeGreaterThanOrEqual(1);
        expect(acksMid[0].ackedBytes).toBeGreaterThanOrEqual(1024 * 1024);

        // Push remaining 2 chunks (final).
        for (let i = 4; i < 6; i++) {
            const buf = new Uint8Array(chunkSize);
            buf.fill(i + 1);
            app._downloadChunkCallbacks[start.xfer]({
                transferId: start.xfer,
                chunkIdx: i,
                isFinal: i === 5,
                data: buf,
            });
        }
        await downloadSettled(app);

        const totalWritten = writes.reduce((sum, b) => sum + b.length, 0);
        expect(totalWritten).toBe(totalSize);
        expect(calls[0]).toBe('save_file_begin');
        expect(calls[calls.length - 1]).toBe('save_file_commit');
        expect(app._showFileSavedModal).toHaveBeenCalledWith('sf-raw-1', '/Users/me/Downloads/big.bin', 'big.bin', totalSize, 'sess-1');
    });

    it('falls back to legacy Base64 save_file_write on older omtn without files_save_raw and supports streamed resume', async () => {
        const app = fileApp();
        app._shellInfo = { desktop_shell: true, files_save: true, files_save_raw: false };
        app._showFileSavedModal = vi.fn();
        const writtenByHandle = new Map();
        const aborted = [];
        let seq = 0;
        const invoke = vi.fn(async (cmd, payload) => {
            if (cmd === 'save_file_begin') {
                const h = `sf-b64-${++seq}`;
                writtenByHandle.set(h, []);
                return h;
            }
            if (cmd === 'save_file_write') {
                expect(typeof payload.chunkB64).toBe('string');
                const bin = atob(payload.chunkB64);
                const bytes = Uint8Array.from(bin, (ch) => ch.charCodeAt(0));
                writtenByHandle.get(payload.handle).push(bytes);
                return null;
            }
            if (cmd === 'save_file_commit') return `/tmp/${payload.handle}.bin`;
            if (cmd === 'save_file_abort') {
                aborted.push(payload.handle);
                return null;
            }
            return null;
        });
        app._shellDownloadInvoke = () => invoke;

        // Start a 3-chunk download where chunks 0..1 (512 KiB) flush before disconnect.
        await app.fileDownload('/tmp/legacy.bin');
        const firstStart = app.sentFrames[0];
        const half = 256 * 1024;
        const totalSize = half * 3;
        app._downloadStartCallbacks[firstStart.xfer]({
            transferId: firstStart.xfer,
            totalSize,
            totalChunks: 3,
            name: 'legacy.bin',
            error: '',
            windowBytes: 0, // older omtc omits windowBytes -> zero acks sent
        });
        for (let i = 0; i < 2; i++) {
            const b = new Uint8Array(half);
            b.fill(10 + i);
            app._downloadChunkCallbacks[firstStart.xfer]({
                transferId: firstStart.xfer,
                chunkIdx: i,
                isFinal: false,
                data: b,
            });
        }
        await new Promise((r) => setTimeout(r, 20));
        expect(app.sentFrames.filter((f) => f.kind === 'ack')).toHaveLength(0);

        // Disconnect mid-download -> preserves staged handle in partial.
        app._abortPendingTransferOnDisconnect('sess-1', 'network drop');
        await app._runDownloadTask.mock.results[0].value;
        const failed = app._downloadTasks.get('sess-1');
        expect(failed.terminalState).toBe('error');
        expect(failed.partial).toMatchObject({ streamed: true, saveHandle: 'sf-b64-1', receivedBytes: half * 2 });
        expect(aborted).toHaveLength(0);

        // Resume -> reuses sf-b64-1 without creating a new handle and finishes cleanly.
        app._resumeDownloadTask(failed, false);
        const resumeStart = app.sentFrames.filter((f) => f.kind === 'start')[1];
        expect(resumeStart.opts.offset).toBe(half * 2);
        app._downloadStartCallbacks[resumeStart.xfer]({
            transferId: resumeStart.xfer,
            totalSize,
            totalChunks: 3,
            name: 'legacy.bin',
            error: '',
            resumeOffset: half * 2,
        });
        const tail = new Uint8Array(half);
        tail.fill(12);
        app._downloadChunkCallbacks[resumeStart.xfer]({
            transferId: resumeStart.xfer,
            chunkIdx: 2,
            isFinal: true,
            data: tail,
        });
        await app._runDownloadTask.mock.results[1].value;

        expect(seq).toBe(1);
        const totalBytes = writtenByHandle.get('sf-b64-1').reduce((s, b) => s + b.length, 0);
        expect(totalBytes).toBe(totalSize);
        expect(app._downloadTasks.get('sess-1').terminalState).toBe('done');
    });

    it('never sends raw Uint8Array on mobile_shell (Android Tauri postMessage) and preserves streamed resume on disconnect', async () => {
        const app = fileApp();
        // Even if an older Android shell mistakenly advertised files_save_raw: true,
        // mobile_shell must force Base64 JSON because Tauri Android uses postMessage.
        app._shellInfo = { mobile_shell: true, desktop_shell: false, files_save: true, files_save_raw: true };
        expect(app._saveFileRawSupported()).toBe(false);
        app._showFileSavedModal = vi.fn();

        const writes = [];
        const invoke = vi.fn(async (cmd, payload) => {
            if (cmd === 'save_file_begin') return 'sf-android-1';
            if (cmd === 'save_file_write') {
                expect(payload).not.toBeInstanceOf(Uint8Array);
                expect(payload.handle).toBe('sf-android-1');
                expect(typeof payload.chunkB64).toBe('string');
                writes.push(payload.chunkB64);
                return null;
            }
            if (cmd === 'save_file_commit') return 'Download/video.mp4';
            return null;
        });
        app._shellDownloadInvoke = () => invoke;

        await app.fileDownload('/tmp/video.mp4');
        const start = app.sentFrames[0];
        const chunk = 256 * 1024;
        app._downloadStartCallbacks[start.xfer]({
            transferId: start.xfer,
            totalSize: chunk * 4,
            totalChunks: 4,
            name: 'video.mp4',
            error: '',
            windowBytes: 8 * 1024 * 1024,
        });
        for (let i = 0; i < 2; i++) {
            app._downloadChunkCallbacks[start.xfer]({
                transferId: start.xfer,
                chunkIdx: i,
                isFinal: false,
                data: new Uint8Array(chunk).fill(i + 1),
            });
        }
        await new Promise((r) => setTimeout(r, 20));
        expect(writes.length).toBeGreaterThanOrEqual(1);

        // Simulate disconnect mid-download -> Resume button must be offered with flushedBytes.
        app._abortPendingTransferOnDisconnect('sess-1', 'network drop');
        await app._runDownloadTask.mock.results[0].value;
        const failed = app._downloadTasks.get('sess-1');
        expect(failed.terminalState).toBe('error');
        expect(failed.partial).toMatchObject({ streamed: true, saveHandle: 'sf-android-1', receivedBytes: chunk * 2 });
        expect(app.lastProgressHandle.error).toHaveBeenCalledWith(
            expect.any(String),
            expect.objectContaining({
                actions: expect.arrayContaining([
                    expect.objectContaining({ attr: 'data-progress-resume' }),
                ]),
            }),
        );
    });

    it('throttles speed display updates to ~800ms and patches the file-window download bar in place without rebuilding buttons', async () => {
        const app = fileApp();
        const root = document.createElement('div');
        const dlBar = document.createElement('div');
        dlBar.id = 'fileDownloadBar';
        dlBar.hidden = true;
        root.appendChild(dlBar);
        document.body.appendChild(root);
        app._getFilesInstance = (sid) => (sid === 'sess-1' ? { root } : null);

        await app.fileDownload('/tmp/fast.bin');
        const task = app._downloadTasks.get('sess-1');
        task.state = 'pulling';
        task.totalBytes = 100 * 1024 * 1024;

        // First non-zero sample publishes immediately at t=1200ms.
        app._recordDownloadSpeedSample(task, 0, 1000);
        app._recordDownloadSpeedSample(task, 2 * 1024 * 1024, 1200);
        const firstSpeed = app._downloadSpeedText(task);
        expect(firstSpeed).toContain('MB/s');

        // Rapid ticks inside the 800ms window keep the displayed speed stable.
        app._recordDownloadSpeedSample(task, 20 * 1024 * 1024, 1400);
        app._recordDownloadSpeedSample(task, 50 * 1024 * 1024, 1700);
        expect(app._downloadSpeedText(task)).toBe(firstSpeed);

        // Once >= 800ms elapses (t=2050ms), displayed speed refreshes cleanly.
        app._recordDownloadSpeedSample(task, 80 * 1024 * 1024, 2050);
        expect(app._downloadSpeedText(task)).not.toBe(firstSpeed);

        // In-place download bar patch keeps the exact button DOM node alive across ticks.
        task.receivedBytes = 10 * 1024 * 1024;
        app._paintFileWindowDownloadBar('sess-1');
        const restoreBtnBefore = dlBar.querySelector('[data-file-dl-restore]');
        const cancelBtnBefore = dlBar.querySelector('[data-file-dl-cancel]');
        task.receivedBytes = 40 * 1024 * 1024;
        app._paintFileWindowDownloadBar('sess-1');
        expect(dlBar.querySelector('[data-file-dl-restore]')).toBe(restoreBtnBefore);
        expect(dlBar.querySelector('[data-file-dl-cancel]')).toBe(cancelBtnBefore);
        expect(dlBar.querySelector('.files-download-bar-fill').style.width).toBe('40%');

        app._cancelDownloadTask(task);
        await app._runDownloadTask.mock.results[0].value;
        root.remove();
    });
});
