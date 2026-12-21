// @vitest-environment jsdom
import { describe, it, expect, beforeEach, vi } from 'vitest';
import { readSource } from './helpers/source.js';

const filesSource = readSource('js/files.js');
const css = readSource('styles.css');

function setupDom() {
    document.body.innerHTML = `
        <div id="filesView">
            <button id="filesHideDotfilesToggle"></button>
            <div id="fileBreadcrumb"></div>
            <div id="fileList"></div>
            <div id="fileContextMenu"></div>
            <div id="fileDriveMenu"></div>
            <div id="fileEditor" style="display:none"></div>
            <div id="fileViewContent"></div>
            <textarea id="fileEditorContent"></textarea>
            <button id="fileEditorSaveBtn"></button>
            <button id="fileEditorToggleView"></button>
            <span id="fileEditorEncoding"></span>
            <span id="fileEditorStatus"></span>
        </div>
    `;
}

function loadApp() {
    globalThis.window = globalThis;
    const src = `
        class Harness {
            constructor() {
                this.fileManagerPath = '/tmp';
                this.currentSessionId = 's1';
                this._currentFileItems = {};
                this._fileCallbacks = {};
            }
            escHtml(s) { return String(s).replace(/[&<>"']/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c])); }
            escAttr(s) { return this.escHtml(s); }
            _syncFilesHideDotfilesControl() {}
            showMessage() {}
            showPrompt() {}
            _closeContextMenu() {}
            fileListDir(path) { this.lastDir = path; }
            fileOpen(path, edit) { this.lastOpen = { path, edit: !!edit }; }
            fileDownload(path) { this.lastDownload = path; }
            ${filesSource}
        }
        return new Harness();
    `;
    const app = new Function(src)();
    globalThis.app = app;
    return app;
}

describe('files tab symlink behavior', () => {
    beforeEach(() => {
        setupDom();
        localStorage.clear();
    });

    it('renders directory symlinks with directory navigation and a link overlay marker', () => {
        const app = loadApp();

        app._renderFileList([
            { name: 'linked-dir', is_dir: true, is_symlink: true, symlink_target_is_dir: true, symlink_target: '/srv/share', symlink_broken: false, size: 0, mod_time: '' },
            { name: 'plain-file.txt', is_dir: false, is_symlink: false, size: 10, mod_time: '' },
        ], '/tmp');

        const rows = Array.from(document.querySelectorAll('#fileList .file-item'));
        const linkedDir = rows.find((row) => row.textContent.includes('linked-dir'));
        expect(linkedDir).toBeTruthy();
        expect(linkedDir.className).toContain('is-dir');
        expect(linkedDir.getAttribute('data-act')).toBe('file-item');
        expect(linkedDir.getAttribute('data-kind')).toBe('dir');
        expect(linkedDir.querySelector('.fi-icon-link-badge')).toBeTruthy();
    });

    it('shows symlink target path and type in the info popup', () => {
        const app = loadApp();
        app._currentFileItems['/tmp/share'] = {
            name: 'share',
            is_dir: true,
            is_symlink: true,
            symlink_target: '/home/user/share-target',
            symlink_target_is_dir: true,
            symlink_broken: false,
            size: 0,
            mod_time: '2026-05-28T00:00:00Z',
            mode: 'lrwxrwxrwx',
        };

        app.showFileInfo('/tmp/share');

        const popup = document.getElementById('fileInfoPopup');
        expect(popup.textContent).toContain('Target');
        expect(popup.textContent).toContain('/home/user/share-target');
        expect(document.getElementById('fileInfoType').textContent).toContain('Symbolic link to directory');
    });

    it('omits target-following actions for broken symlinks', () => {
        const app = loadApp();
        app._currentFileItems['/tmp/broken'] = {
            name: 'broken',
            is_dir: false,
            is_symlink: true,
            symlink_target: '/tmp/missing',
            symlink_target_is_dir: false,
            symlink_broken: true,
            size: 0,
            mod_time: '',
            mode: 'lrwxrwxrwx',
        };

        app.showFileContextMenu({ clientX: 10, clientY: 20, preventDefault() {}, stopPropagation() {} }, '/tmp/broken');

        const menuText = document.getElementById('fileContextMenu').textContent;
        expect(menuText).not.toContain('View');
        expect(menuText).not.toContain('Edit');
        expect(menuText).not.toContain('Download');
        expect(menuText).toContain('Rename');
        expect(menuText).toContain('Move');
        expect(menuText).toContain('Info');
        expect(menuText).toContain('Delete');
    });

    it('defines theme-aware link overlay styles for file icons', () => {
        expect(css).toMatch(/\.fi-icon-wrap/);
        expect(css).toMatch(/\.fi-icon-link-badge/);
        expect(css).toMatch(/body\.theme-light .*\.fi-icon-link-badge/);
    });
});
