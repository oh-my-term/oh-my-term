// @vitest-environment jsdom
import { describe, it, expect, beforeEach, vi } from 'vitest';
import { readSource } from './helpers/source.js';

const filesSource = readSource('js/files.js');
const bodySource = readSource('body.html');

function loadApp() {
    globalThis.window = globalThis;
    const src = `
        class Harness {
            constructor() {
                this._currentFileItems = {};
                this.fileManagerPath = '/tmp';
            }
            escHtml(s) { return String(s).replace(/[&<>"']/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c])); }
            escAttr(s) { return this.escHtml(s); }
            _formatSize(bytes) { return bytes + ' B'; }
            _formatTime() { return ''; }
            fileListDir(path) { this.lastRefresh = path; }
            ${filesSource}
        }
        return new Harness();
    `;
    return new Function(src)();
}

describe('Files dotfile visibility preference', () => {
    beforeEach(() => {
        localStorage.clear();
        document.body.innerHTML = '<div id="fileList"></div><button id="filesHideDotfilesToggle"></button>';
    });

    it('hides dotfiles when the saved preference is enabled', () => {
        localStorage.setItem('files_hide_dotfiles', '1');
        const app = loadApp();
        app._renderFileList([
            { name: '.env', is_dir: false, size: 1 },
            { name: 'visible.txt', is_dir: false, size: 2 },
        ], '/tmp');
        expect(document.getElementById('fileList').textContent).not.toContain('.env');
        expect(document.getElementById('fileList').textContent).toContain('visible.txt');
    });

    it('temporarily reveals matching dotfiles in a split window and restores hiding on clear', () => {
        localStorage.setItem('files_hide_dotfiles', '1');
        const app = loadApp();
        document.body.insertAdjacentHTML('beforeend', '<input data-file-id="fileFilterInput">');
        const input = document.querySelector('input');
        app._initFilesFilterOnce(document.body);
        app._renderFileList([{ name: '.config', is_dir: true }, { name: '.env' }], '/tmp');
        const list = document.getElementById('fileList');
        for (const query of ['.con', 'CONFIG']) {
            input.value = query;
            input.dispatchEvent(new Event('input'));
            expect(list.textContent).toContain('.config');
            expect(list.textContent).not.toContain('.env');
        }
        input.value = '';
        input.dispatchEvent(new Event('input'));
        expect(list.textContent).not.toContain('.config');
        expect(localStorage.getItem('files_hide_dotfiles')).toBe('1');
    });

    it('shows local date and clock separately, with a single placeholder for invalid timestamps', () => {
        loadApp()._renderFileList([
            { name: 'a', mod_time: '2026-01-02T13:14:15' }, { name: 'b', mod_time: 'bad' },
        ], '/tmp');
        const times = document.querySelectorAll('.fi-time');
        expect(times[0].children).toHaveLength(2);
        expect(times[0].lastElementChild.textContent).toBe('13:14:15');
        expect(times[1].textContent).toBe('—');
    });

    it('expands the remote Unix home while preserving subsequent typing and ignoring stale replies', () => {
        document.body.innerHTML += '<form hidden id="filePathEditor"><input id="filePathInput"></form>'
            + '<div id="fileBreadcrumb"></div><button id="filePathEdit"></button>';
        const app = loadApp();
        app.currentSessionId = 'unix';
        app._fileSend = vi.fn();
        const input = document.querySelector('input');
        const type = value => {
            input.value = value;
            input.dispatchEvent(new Event('input', { bubbles: true }));
        };
        app._editFilesPath();
        type('~/');
        type('~/.config');
        expect(app._fileSend).toHaveBeenCalledTimes(1);
        const [req, reply] = app._fileSend.mock.calls[0];
        expect(req).toMatchObject({ type: 'file_list', session_id: 'unix', cwd: '~' });
        reply({ cwd: '/home/remote' });
        expect(input.value).toBe('/home/remote/.config');
        expect(input.selectionStart).toBe(input.value.length);
        app._closeFilesPathEditor();
        app.fileManagerPath = 'D:\\work';
        app._editFilesPath();
        type('~/other');
        reply({ cwd: '/home/previous' });
        expect(input.value).toBe('~/other');
        expect(app._fileSend).toHaveBeenCalledTimes(1);
    });

    it('persists toggle changes and refreshes the current directory', () => {
        const app = loadApp();
        app.fileListDir = (path) => { app.lastRefresh = path; };
        app.toggleFilesHideDotfiles();
        expect(localStorage.getItem('files_hide_dotfiles')).toBe('1');
        expect(app.lastRefresh).toBe('/tmp');
        expect(document.getElementById('filesHideDotfilesToggle').getAttribute('aria-pressed')).toBe('true');
    });

    it('skips entries with non-string names instead of throwing mid-render (R13c)', () => {
        const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});
        try {
            const app = loadApp();
            expect(() => app._renderFileList([
                { name: 'ok.txt', is_dir: false, size: 1 },
                { name: 12345, is_dir: false, size: 2 },
                { is_dir: false, size: 3 },
                null,
                { name: 'also-ok.md', is_dir: false, size: 4 },
            ], '/tmp')).not.toThrow();
            const text = document.getElementById('fileList').textContent;
            expect(text).toContain('ok.txt');
            expect(text).toContain('also-ok.md');
            expect(text).not.toContain('12345');
            expect(warn).toHaveBeenCalledTimes(3);
        } finally {
            warn.mockRestore();
        }
    });
});
