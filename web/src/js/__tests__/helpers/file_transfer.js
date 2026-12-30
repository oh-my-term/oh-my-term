import { expect, onTestFinished, vi } from 'vitest';
import { fragmentClass, readSource } from './source.js';

const FileApp = fragmentClass(
    readSource('js/proto.js'),
    readSource('js/files.js'),
    readSource('js/downloads.js'),
    readSource('js/utils.js'),
);

export function fileApp() {
    const app = Object.assign(new FileApp(), {
        _uploadAckCallbacks: {},
        _downloadStartCallbacks: {},
        _downloadChunkCallbacks: {},
        _fileCallbacks: {},
        sentFrames: [],
        currentSessionId: 'sess-1',
        fileManagerPath: '/tmp',
        ws: { readyState: WebSocket.OPEN },
        showMessage: vi.fn(),
        showProgress() {
            const handle = { update: vi.fn(), done: vi.fn(), error: vi.fn(), close: vi.fn() };
            this.lastProgressHandle = handle;
            return handle;
        },
        _sendDownloadStart(sid, xfer, path, _ws, opts = {}) {
            this.sentFrames.push({ kind: 'start', sid, xfer, path, opts });
        },
        _sendTransferCancel(sid, xfer, reason) {
            this.sentFrames.push({ kind: 'cancel', sid, xfer, reason });
        },
        _sendDownloadAck(sid, xfer, ackedBytes) {
            this.sentFrames.push({ kind: 'ack', sid, xfer, ackedBytes });
        },
    });
    vi.spyOn(app, '_runDownloadTask');
    onTestFinished(() => {
        for (const task of app._downloadTasks?.values() || []) {
            clearTimeout(task.paintTimer);
            clearTimeout(task.modalPaintTimer);
            clearTimeout(task.clearTimer);
        }
    });
    return app;
}

export function mockBrowserDownload() {
    const click = vi.spyOn(HTMLAnchorElement.prototype, 'click').mockImplementation(() => {});
    vi.stubGlobal('URL', class extends URL {
        static createObjectURL = () => 'blob:mock';
        static revokeObjectURL = vi.fn();
    });
    onTestFinished(() => {
        click.mockRestore();
        vi.unstubAllGlobals();
    });
    return click;
}

// fileDownload starts a background task. Await that task, including the save step.
export async function downloadSettled(app) {
    expect(app._runDownloadTask).toHaveBeenCalledOnce();
    await app._runDownloadTask.mock.results[0].value;
    expect(app._downloadTasks.get('sess-1').terminalState).toBeTruthy();
}

export function driveDownload(app, {
    name = 'photo.jpg', totalSize = 5, chunks = [[1, 2, 3], [4, 5]], error = '',
} = {}) {
    const { xfer } = app.sentFrames.find(f => f.kind === 'start');
    app._downloadStartCallbacks[xfer]({ transferId: xfer, totalSize, totalChunks: chunks.length, name, error });
    if (error) return;
    chunks.forEach((data, i) => {
        app._downloadChunkCallbacks[xfer]({
            transferId: xfer,
            chunkIdx: i,
            isFinal: i === chunks.length - 1,
            data: new Uint8Array(data),
        });
    });
}
