// @vitest-environment jsdom
import { describe, it, expect, beforeEach, vi } from 'vitest';
import { readFileSync } from 'fs';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const filesSource = readFileSync(join(__dirname, '..', 'files.js'), 'utf-8');

function setupDom() {
    document.body.innerHTML = `
        <div id="filesView">
            <div id="fileBreadcrumb"></div>
            <button id="filesParentDir" data-act="files-parent"></button>
            <button id="filesHideDotfilesToggle"></button>
            <div id="fileList"></div>
            <div id="fileContextMenu"></div>
            <div id="fileDriveMenu"></div>
            <div id="fileEditor" style="display:none"></div>
        </div>
    `;
}

function loadApp() {
    const src = `
        class Harness {
            constructor() {
                this.fileManagerPath = '/';
                this.currentSessionId = 's1';
                this._currentFileItems = {};
                this._fileCallbacks = {};
            }
            escHtml(s) { return String(s).replace(/[&<>"']/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c])); }
            escAttr(s) { return this.escHtml(s); }
            _syncFilesHideDotfilesControl() {}
            showMessage() {}
            showPrompt() {}
            fileListDir(path) { this.fileManagerPath = path; }
            fileOpen() {}
            ${filesSource}
        }
        return new Harness();
    `;
    return new Function(src)();
}

describe('files tab Windows paths', () => {
    beforeEach(() => {
        setupDom();
        localStorage.clear();
    });

    it('builds Windows parent and child paths without mixing slash styles', () => {
        const app = loadApp();

        app._renderFileList([
            { name: 'Temp', is_dir: true, size: 0, mod_time: '' },
            { name: 'note.txt', is_dir: false, size: 3, mod_time: '' },
        ], 'C:\\Users');

        const html = document.getElementById('fileList').innerHTML;
        app._renderBreadcrumb('C:\\Users');
        const parent = document.getElementById('filesParentDir');
        expect(parent.dataset.path).toBe('C:\\');
        expect(parent.disabled).toBe(false);
        app._renderBreadcrumb('C:\\');
        expect(parent.disabled).toBe(true);
        expect(html).toContain('data-path="C:\\Users\\Temp"');
        expect(html).toContain('data-kind="open" data-path="C:\\Users\\note.txt"');
        expect(html).not.toContain('C:\\Users/');
    });

    it('queries omtc for available drives and shows a drive picker menu', async () => {
        const app = loadApp();
        app.fileManagerPath = 'C:\\Users\\Alice';
        app._fileSend = vi.fn((msg, cb) => cb({
            status: 'ok',
            data: JSON.stringify(['D:\\', 'C:\\', 'Z:\\']),
        }));

        app._renderBreadcrumb('C:\\Users\\Alice');
        const anchor = document.querySelector('#fileBreadcrumb a');

        await app.fileSwitchWindowsDrive(anchor, { preventDefault() {}, stopPropagation() {} });

        expect(app._fileSend).toHaveBeenCalledWith({
            type: 'file_list_drives',
            session_id: 's1',
            cwd: 'C:\\Users\\Alice',
        }, expect.any(Function));
        const menu = document.getElementById('fileDriveMenu');
        expect(menu.style.display).toBe('block');
        expect(menu.textContent).toContain('C:');
        expect(menu.textContent).toContain('D:');
        expect(menu.textContent).toContain('Z:');
    });

    it('switching to a listed drive navigates to that drive root', async () => {
        const app = loadApp();
        app.fileManagerPath = 'C:\\Users\\Alice';
        app.fileListDir = vi.fn();
        app._fileSend = vi.fn((msg, cb) => cb({
            status: 'ok',
            data: JSON.stringify(['D:\\', 'C:\\']),
        }));

        app._renderBreadcrumb('C:\\Users\\Alice');
        const anchor = document.querySelector('#fileBreadcrumb a');

        await app.fileSwitchWindowsDrive(anchor, { preventDefault() {}, stopPropagation() {} });

        const target = Array.from(document.querySelectorAll('#fileDriveMenu .ctx-item'))
            .find(el => el.textContent.includes('D:'));
        expect(target).toBeTruthy();
        target.click();

        expect(app.fileListDir).toHaveBeenCalledWith('D:\\');
    });
});
