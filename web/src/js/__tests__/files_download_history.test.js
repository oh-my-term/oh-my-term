// @vitest-environment jsdom
import { describe, it, expect, vi, beforeEach } from 'vitest';
import { appDom } from './helpers/app_dom.js';

describe('file download history and redownload prompt', () => {
    let app, doc, win;

    beforeEach(() => {
        ({ app, document: doc, window: win } = appDom('https://server.example', { lang: 'zh' }));
        app.currentSessionId = 'dev-1~sess-1';
        app.sessions = [{ id: 'dev-1~sess-1', device_id: 'dev-1', name: 'Work', status: 'running' }];
        app.terminals = { 'dev-1~sess-1': { ws: { readyState: WebSocket.OPEN } } };
        app._fileState('dev-1~sess-1')._currentFileItems = {
            '/tmp/report.pdf': { name: 'report.pdf', size: 1024, mod_time: '2027-01-01T00:00:00Z' },
        };
    });

    it('records a native download and prompts open/reveal/redownload on repeat click', async () => {
        const calls = [];
        app._shellInfo = { files_save: true };
        app._shellDownloadInvoke = () => async (cmd, args) => {
            calls.push({ cmd, args });
            return null;
        };
        app._recordDownloadedFile({
            sessionId: 'dev-1~sess-1',
            path: '/tmp/report.pdf',
            name: 'report.pdf',
            savedPath: '/home/user/Downloads/report.pdf',
            handle: 'sf-42',
            size: 1024,
        });

        const runSpy = vi.spyOn(app, '_runDownloadTask').mockImplementation(() => {});
        await app.fileDownload('/tmp/report.pdf');
        expect(runSpy).not.toHaveBeenCalled();

        const modal = doc.querySelector('[data-file-redownload-modal="1"]');
        expect(modal).toBeTruthy();
        expect(modal.textContent).toContain('文件已下载过');
        expect(modal.textContent).toContain('/home/user/Downloads/report.pdf');
        expect(modal.querySelector('[data-file-redownload-open]')?.classList.contains('primary')).toBe(true);
        expect(modal.querySelector('[data-file-redownload-reveal]')).toBeTruthy();

        // Click Open file -> invokes save_file_open
        modal.querySelector('[data-file-redownload-open]').click();
        await vi.waitFor(() => expect(calls).toEqual([{ cmd: 'save_file_open', args: { handle: 'sf-42' } }]));
        expect(doc.querySelector('[data-file-redownload-modal="1"]')).toBeNull();

        // Click again -> Open folder invokes save_file_reveal
        await app.fileDownload('/tmp/report.pdf');
        doc.querySelector('[data-file-redownload-reveal]').click();
        await vi.waitFor(() => expect(calls).toContainEqual({ cmd: 'save_file_reveal', args: { handle: 'sf-42' } }));

        // Click again -> Download again bypasses prompt and runs download task
        await app.fileDownload('/tmp/report.pdf');
        doc.querySelector('[data-file-redownload-again]').click();
        expect(runSpy).toHaveBeenCalledTimes(1);
    });

    it('highlights remote file change and promotes Download again', async () => {
        app._shellInfo = { files_save: true };
        app._shellDownloadInvoke = () => async () => null;
        app._recordDownloadedFile({
            sessionId: 'dev-1~sess-1',
            path: '/tmp/report.pdf',
            name: 'report.pdf',
            savedPath: '/home/user/Downloads/report.pdf',
            handle: 'sf-9',
            size: 1024,
            modTime: '2027-01-01T00:00:00Z',
        });
        // Remote file updated
        app._fileState('dev-1~sess-1')._currentFileItems['/tmp/report.pdf'] = {
            name: 'report.pdf',
            size: 2048,
            mod_time: '2027-01-01T01:00:00Z',
        };
        const runSpy = vi.spyOn(app, '_runDownloadTask').mockImplementation(() => {});
        await app.fileDownload('/tmp/report.pdf');
        expect(runSpy).not.toHaveBeenCalled();

        const modal = doc.querySelector('[data-file-redownload-modal="1"]');
        expect(modal.querySelector('.download-complete-warn')?.textContent).toContain('远程文件较上次下载已有变化');
        expect(modal.querySelector('[data-file-redownload-again]')?.classList.contains('primary')).toBe(true);
    });

    it('persists record across restart without stale handle and offers redownload + copy path', async () => {
        app._shellInfo = { files_save: true };
        app._shellDownloadInvoke = () => async () => null;
        app._recordDownloadedFile({
            sessionId: 'dev-1~sess-1',
            path: '/tmp/report.pdf',
            name: 'report.pdf',
            savedPath: '/home/user/Downloads/report.pdf',
            handle: 'sf-1',
            size: 1024,
        });
        // Simulate app restart: in-memory handles cleared, localStorage kept
        app._downloadSavedHandles.clear();
        expect(win.localStorage.getItem('omt_file_downloads_v1')).toBeTruthy();

        const runSpy = vi.spyOn(app, '_runDownloadTask').mockImplementation(() => {});
        await app.fileDownload('/tmp/report.pdf');
        expect(runSpy).not.toHaveBeenCalled();

        const modal = doc.querySelector('[data-file-redownload-modal="1"]');
        expect(modal).toBeTruthy();
        expect(modal.querySelector('[data-file-redownload-open]')).toBeNull();
        expect(modal.querySelector('[data-file-redownload-copy]')).toBeTruthy();
        expect(modal.querySelector('[data-file-redownload-again]')?.classList.contains('primary')).toBe(true);
        expect(modal.querySelector('.download-complete-hint')).toBeTruthy();
    });

    it('uses save_file_exists across restarts to offer Reveal on desktop, Open+Reveal on Android, and auto-redownload when deleted', async () => {
        const calls = [];
        let mockStatus = { exists: true, can_open: false, can_reveal: true, path: '/home/user/Downloads/report.pdf' };
        app._shellInfo = { files_save: true, files_save_exists: true };
        app._shellDownloadInvoke = () => async (cmd, args) => {
            calls.push({ cmd, args });
            if (cmd === 'save_file_exists') return mockStatus;
            return null;
        };
        app._recordDownloadedFile({
            sessionId: 'dev-1~sess-1',
            path: '/tmp/report.pdf',
            name: 'report.pdf',
            savedPath: '/home/user/Downloads/report.pdf',
            handle: 'sf-persisted-1',
            size: 1024,
        });
        // Simulate app restart: in-memory handles cleared, localStorage retains handle.
        app._downloadSavedHandles.clear();
        const runSpy = vi.spyOn(app, '_runDownloadTask').mockImplementation(() => {});

        // Desktop post-restart: reveal allowed (primary), direct open omitted (W5-07).
        await app.fileDownload('/tmp/report.pdf');
        expect(runSpy).not.toHaveBeenCalled();
        let modal = doc.querySelector('[data-file-redownload-modal="1"]');
        expect(modal.querySelector('[data-file-redownload-open]')).toBeNull();
        expect(modal.querySelector('[data-file-redownload-reveal]')?.classList.contains('primary')).toBe(true);
        modal.querySelector('[data-file-redownload-reveal]').click();
        await vi.waitFor(() => expect(calls).toContainEqual({ cmd: 'save_file_reveal', args: { handle: 'sf-persisted-1' } }));

        // Android post-restart: both open (system ACTION_VIEW) and reveal (Downloads) offered.
        mockStatus = { exists: true, can_open: true, can_reveal: true, path: 'Download/report.pdf' };
        await app.fileDownload('/tmp/report.pdf');
        modal = doc.querySelector('[data-file-redownload-modal="1"]');
        expect(modal.querySelector('[data-file-redownload-open]')?.classList.contains('primary')).toBe(true);
        expect(modal.querySelector('[data-file-redownload-reveal]')).toBeTruthy();
        modal.querySelector('[data-file-redownload-cancel]').click();

        // Deleted on disk: save_file_exists -> false -> prunes record and starts download directly.
        mockStatus = { exists: false, can_open: false, can_reveal: false };
        await app.fileDownload('/tmp/report.pdf');
        expect(doc.querySelector('[data-file-redownload-modal="1"]')).toBeNull();
        expect(runSpy).toHaveBeenCalledTimes(1);
        expect(app._findDownloadedFile('dev-1~sess-1', '/tmp/report.pdf')).toBeNull();
    });
});
