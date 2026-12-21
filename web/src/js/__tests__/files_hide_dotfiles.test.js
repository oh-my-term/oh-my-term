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
