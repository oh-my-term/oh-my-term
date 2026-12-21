// @vitest-environment jsdom
import { describe, it, expect, beforeEach, vi } from 'vitest';
import { readSource } from './helpers/source.js';

const filesSource = readSource('js/files.js');

function setupDom() {
    // Full Files template element set: the file-manager DOM lives inside the
    // ACTIVE instance root, which _activateFilesInstance mounts into
    // #filesView (adopted from the same template).
    document.body.innerHTML = `
        <div id="filesView">
            <div id="fileBreadcrumb"></div>
            <div id="fileToolbar"></div>
            <button id="filesHideDotfilesToggle"></button>
            <input id="fileUploadInput">
            <div id="fileList"></div>
            <div id="fileEditor" style="display:none"></div>
            <div id="fileEditorStatus"></div>
            <textarea id="fileEditorContent"></textarea>
            <div id="fileViewContent"></div>
            <div id="fileContextMenu"></div>
            <div id="fileDriveMenu"></div>
        </div>
    `;
}

function loadApp() {
    const src = `
        class Harness {
            constructor() {
                this.fileManagerPath = '/';
                this.currentSessionId = 'sess-1';
                this._currentFileItems = {};
                this._fileCallbacks = {};
                this.sessions = [{ id: 'sess-1', cwd: '' }];
                this.terminals = { 'sess-1': { files: null } };
                this._filesPanelOpen = false;
                this._fileListPendingPathBySession = {};
                this.fileManagerEditing = null;
                this._fileViewMode = 'view';
                this._fileRawContent = null;
            }
            escHtml(s) { return String(s).replace(/[&<>"']/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c])); }
            escAttr(s) { return this.escHtml(s); }
            _syncFilesHideDotfilesControl() {}
            _broadcastFilesCwd() {}
            _fileT(key) { return key; }
            _fileTHtml(key) { return key; }
            showMessage() {}
            fileOpen() {}
            ${filesSource}
        }
        return new Harness();
    `;
    return new Function(src)();
}

describe('files tab stale list responses', () => {
    beforeEach(() => {
        setupDom();
        localStorage.clear();
    });

    it('ignores an older file_list response after a newer path request has been made', () => {
        const app = loadApp();
        const requests = [];
        app._broadcastFilesCwd = vi.fn();
        app._fileSend = vi.fn((msg, cb) => {
            requests.push({ msg, cb });
        });

        // In production every list request runs against an ACTIVATED surface
        // (full-page Files view or the floating panel); activate here so the
        // response's DOM writes have a live instance root to land in.
        app._activateFilesInstance('sess-1');

        app.fileListDir('~');
        app.fileListDir('/tmp/omt-e2e');

        expect(requests).toHaveLength(2);

        requests[1].cb({
            status: 'ok',
            cwd: '/tmp/omt-e2e',
            data: JSON.stringify([
                { name: 'wanted.bin', is_dir: false, size: 7, mod_time: '' },
            ]),
        });

        requests[0].cb({
            status: 'ok',
            cwd: '/home/tester',
            data: JSON.stringify([
                { name: 'stale.bin', is_dir: false, size: 9, mod_time: '' },
            ]),
        });

        expect(app.fileManagerPath).toBe('/tmp/omt-e2e');
        expect(app._currentFileItems).toHaveProperty('/tmp/omt-e2e/wanted.bin');
        expect(app._currentFileItems).not.toHaveProperty('/home/tester/stale.bin');
        expect(document.getElementById('fileList').textContent).toContain('wanted.bin');
        expect(document.getElementById('fileList').textContent).not.toContain('stale.bin');
    });

    it('does not fall back to a different callback when req_id is present but unmatched', () => {
        const app = loadApp();
        const first = vi.fn();
        const second = vi.fn();
        app._fileCallbacks.file_list_resp = {
            req_old: first,
            req_new: second,
        };

        const handled = app._handleFileMessage({
            type: 'file_list_resp',
            _req_id: 'req_missing',
            status: 'ok',
            data: '[]',
        });

        expect(handled).toBe(false);
        expect(first).not.toHaveBeenCalled();
        expect(second).not.toHaveBeenCalled();
    });

    it('only uses the legacy no-req_id fallback when exactly one callback is pending', () => {
        const app = loadApp();
        const only = vi.fn();
        app._fileCallbacks.file_list_resp = { req_only: only };

        const handled = app._handleFileMessage({
            type: 'file_list_resp',
            status: 'ok',
            data: '[]',
        });

        expect(handled).toBe(true);
        expect(only).toHaveBeenCalledTimes(1);

        const appTwo = loadApp();
        const first = vi.fn();
        const second = vi.fn();
        appTwo._fileCallbacks.file_list_resp = {
            req_one: first,
            req_two: second,
        };

        const handledTwo = appTwo._handleFileMessage({
            type: 'file_list_resp',
            status: 'ok',
            data: '[]',
        });

        expect(handledTwo).toBe(false);
        expect(first).not.toHaveBeenCalled();
        expect(second).not.toHaveBeenCalled();
    });

    it('ignores a stale files_cwd broadcast while a newer local browse is pending', () => {
        const app = loadApp();
        app.fileManagerPath = '/tmp/omt-e2e';
        app._fileListPendingPathBySession = { 'sess-1': '/tmp/omt-e2e' };
        app.fileListDir = vi.fn();
        document.getElementById('filesView').style.display = 'flex';

        app._handleFilesCwd({
            session_id: 'sess-1',
            cwd: '/home/tester',
        });

        expect(app.fileManagerPath).toBe('/tmp/omt-e2e');
        expect(app.fileListDir).not.toHaveBeenCalled();
    });
});
