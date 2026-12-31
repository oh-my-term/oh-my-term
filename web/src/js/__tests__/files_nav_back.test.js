// @vitest-environment jsdom
import { describe, it, expect, beforeEach, vi } from 'vitest';
import { readSource } from './helpers/source.js';
import * as pathLinks from '../terminal_path_links.js';

const filesSource = readSource('js/files.js');
const bodySource = readSource('body.html');

function setupDom() {
    document.body.innerHTML = `
        <div id="filesView">
            <div id="fileBreadcrumb"></div>
            <button id="filesNavBack" style="display:none"></button>
            <button id="filesHideDotfilesToggle"></button>
            <div id="fileToolbar" style="display:flex;gap:6px"></div>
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
                this._navLog = [];
                this._fileSend = (msg, cb) => {
                    this._navLog.push(msg.cwd);
                    if (cb) cb({ error: null, data: '[]', cwd: msg.cwd });
                };
            }
            escHtml(s) { return String(s).replace(/[&<>"']/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c])); }
            escAttr(s) { return this.escHtml(s); }
            _syncFilesHideDotfilesControl() {}
            _clearFilesFilter() {}
            _filesDomAlive() { return true; }
            _fileT(key) { return key; }
            showMessage() {}
            showPrompt() {}
            fileOpen(path) { this.fileManagerEditing = path; }
            ${filesSource}
        }
        return new Harness();
    `;
    return new Function(src)();
}

describe('files tab home-relative breadcrumbs', () => {
    beforeEach(() => setupDom());

    // 2026-10-09 report: ctrl+click on "~/tmp/copied.txt" showed "/ ~ / tmp /
    // copied.txt" and parent navigation errorred — the breadcrumb split the
    // "~" prefix into a literal "/~" directory that never exists.
    it('anchors a ~/ file view on ~ and builds ~-relative goto targets', () => {
        const app = loadApp();
        app._renderBreadcrumb('~/tmp', 'copied.txt');
        const html = document.getElementById('fileBreadcrumb').innerHTML;
        expect(html).toContain('data-act="files-goto" data-path="~"');
        expect(html).toContain('data-act="files-goto" data-path="~/tmp"');
        expect(html).not.toContain('/~');
        expect(html).toContain('<span class="fb-file">copied.txt</span>');
    });

    it('keeps absolute paths rooted on / exactly as before', () => {
        const app = loadApp();
        app._renderBreadcrumb('/var/log', 'syslog');
        const html = document.getElementById('fileBreadcrumb').innerHTML;
        expect(html).toContain('data-path="/"');
        expect(html).toContain('data-path="/var/log"');
        expect(html).not.toContain('~');
    });
});

describe('files tab back button', () => {
    beforeEach(() => {
        setupDom();
        localStorage.clear();
    });

    it('keeps Back visible and disabled on a narrow Files page without history', () => {
        const app = loadApp();
        app.isNarrowViewport = () => true;
        app.fileManagerPath = '/a';
        const button = document.getElementById('filesNavBack');
        app._renderBreadcrumb('/a');
        expect(button.style.display).toBe('');
        expect(button.disabled).toBe(true);
        app.fileListDir('/b');
        expect(button.disabled).toBe(false);
        app._filesNavBack();
        expect(app.fileManagerPath).toBe('/a');
        expect(button.style.display).toBe('');
        expect(button.disabled).toBe(true);
    });

    it('returns a direct preview to its parent and reveals the matching file', () => {
        const app = loadApp();
        app._activeFilesSessionId = 's1';
        app._filesDomAlive = () => true;
        app._broadcastFilesCwd = vi.fn();
        app.fileManagerPath = '/elsewhere';
        app.fileManagerEditing = '/tmp/image.png';
        app._fileSend = (msg, cb) => cb({ cwd: msg.cwd, data: JSON.stringify([{ name: 'image.png', size: 12 }]) });
        app._filesNavBack();
        expect(app.fileManagerPath).toBe('/tmp');
        expect(document.querySelector('.file-item.is-revealed')?.dataset.path).toBe('/tmp/image.png');
    });

    it('appears after a navigation and replays the outgoing directory', () => {
        const app = loadApp();
        app.fileManagerPath = '/home/u/a';
        app._renderBreadcrumb('/home/u/a');
        const button = document.getElementById('filesNavBack');
        expect(button.style.display).toBe('none');

        app.fileListDir('/home/u/b');
        expect(button.style.display).toBe('');
        expect(app.fileManagerPath).toBe('/home/u/b');

        app._filesNavBack();
        expect(app.fileManagerPath).toBe('/home/u/a');
        expect(app._filesNavHistoryBySession?.s1 ?? []).toHaveLength(0);
        expect(button.style.display).toBe('none');
    });

    it('returns from a file view to the directory it was opened from', () => {
        const app = loadApp();
        app.fileManagerPath = '/home/u/a';
        app.fileListDir('/home/u/b');
        app._doFileOpen = path => { app.fileManagerEditing = path; };  // view layer only; the push under test lives in fileOpen's entry
        app.fileOpen('/home/u/b/copied.txt');
        expect(app.fileManagerEditing).toBe('/home/u/b/copied.txt');

        app._filesNavBack();
        expect(app.fileManagerEditing).toBeNull();
        expect(app.fileManagerPath).toBe('/home/u/b');
    });

    // 2026-10-10 report: opening a file hides #fileToolbar (file view), but
    // only fileEditorBack restored it — leaving a file view through the
    // nav-back button (or a breadcrumb goto) routed through fileListDir,
    // which never brought the toolbar and the filter input back.
    it('restores the directory toolbar when back leaves a file view', () => {
        const app = loadApp();
        // Instance-level: the class-body stub below is overwritten by the
        // real _filesDomAlive from the injected files source (this case is
        // the first in the file to assert DOM view-switching at all).
        app._filesDomAlive = () => true;
        app.fileListDir('/home/u/b');
        const toolbar = document.getElementById('fileToolbar');
        expect(toolbar.style.display).toBe('flex');

        // fileOpen's entry side effects: the outgoing directory is pushed
        // onto the stack, then the view switches (the fetch leg is stubbed
        // away in this harness).
        app._pushFilesNavHistory();
        app.fileManagerEditing = '/home/u/b/copied.txt';
        toolbar.style.display = 'none';
        document.getElementById('fileList').style.display = 'none';
        document.getElementById('fileEditor').style.display = 'flex';

        app._filesNavBack();
        expect(app.fileManagerEditing).toBeNull();
        expect(app.fileManagerPath).toBe('/home/u/b');
        expect(toolbar.style.display).toBe('flex');
        expect(document.getElementById('fileList').style.display).toBe('block');
        expect(document.getElementById('fileEditor').style.display).toBe('none');
    });

    it('does not record same-path refreshes or replays as history', () => {
        const app = loadApp();
        app.fileManagerPath = '/home/u/a';
        app.fileListDir('/home/u/a');           // same-path refresh
        expect(app._filesNavHistoryBySession?.s1 ?? []).toHaveLength(0);
        app.fileListDir('/home/u/b');
        app.fileListDir('/home/u/b');           // refresh again
        expect(app._filesNavHistoryBySession.s1).toHaveLength(1);
        app._filesNavBack();                    // replay must not push
        expect(app._filesNavHistoryBySession?.s1 ?? []).toHaveLength(0);
    });
});

describe('new file post-create behavior', () => {
    it('does not create a folder after the prompt directory has changed', async () => {
        const app = loadApp();
        app.fileManagerPath = '/notes';
        app._filesPathNavSeq = 1;
        app._fileSend = vi.fn();
        app.showPrompt = async () => {
            app.fileManagerPath = '/work';
            app._filesPathNavSeq++;
            return 'archive';
        };
        await app.fileMkdir();
        expect(app._fileSend).not.toHaveBeenCalled();
    });

    it('does not replace the new Files view when a folder-create reply arrives', async () => {
        const app = loadApp();
        app.fileManagerPath = '/notes';
        app._filesPathNavSeq = 1;
        app.showPrompt = async () => 'archive';
        app.fileListDir = vi.fn();
        app._markFilesNeedsRefresh = vi.fn();
        let reply;
        app._fileSend = (request, callback) => {
            expect(request.cwd).toBe('/notes/archive');
            reply = callback;
        };
        await app.fileMkdir();
        app._filesPathNavSeq++;
        reply({});
        expect(app.fileListDir).not.toHaveBeenCalled();
        expect(app._markFilesNeedsRefresh).toHaveBeenCalledWith('s1');
    });

    it.each([true, false])('opens the editor after creation only when checked (%s)', async (checked) => {
        const app = loadApp();
        app.fileManagerPath = '/notes';
        app._fileSurfaceContext = () => ({ sessionId: 's1', stillCurrent: () => true });
        app.showPrompt = vi.fn(async (_title, _label, { checkbox }) => {
            expect(checkbox.checked).toBe(true);
            checkbox.checked = checked;
            return 'today.txt';
        });
        app.fileOpen = vi.fn();
        app.fileListDir = vi.fn();
        await app.fileNewFile();
        expect(app._navLog).toEqual(['/notes/today.txt']);
        if (checked) {
            expect(app.fileOpen).toHaveBeenCalledWith('/notes/today.txt', true);
            expect(app.fileListDir).not.toHaveBeenCalled();
        } else {
            expect(app.fileOpen).not.toHaveBeenCalled();
            expect(app.fileListDir).toHaveBeenCalledWith('/notes');
        }
    });

    it('does not open the editor when navigating away during file creation', async () => {
        const app = loadApp();
        app._filesPathNavSeq = 1;
        app._fileSurfaceContext = () => ({ sessionId: 's1', stillCurrent: () => true });
        app.showPrompt = async () => 'today.txt';
        app.fileOpen = vi.fn();
        app._markFilesNeedsRefresh = vi.fn();
        let reply;
        app._fileSend = (_request, cb) => { reply = cb; };
        await app.fileNewFile();
        app._filesPathNavSeq++;
        reply({});
        expect(app.fileOpen).not.toHaveBeenCalled();
        expect(app._markFilesNeedsRefresh).toHaveBeenCalledWith('s1');
    });
});

describe('Files breadcrumb path editor', () => {
    function setupEditor() {
        setupDom();
        const page = new DOMParser().parseFromString(bodySource, 'text/html');
        const breadcrumb = document.getElementById('fileBreadcrumb');
        breadcrumb.after(page.getElementById('filePathEdit'), page.getElementById('filePathEditor'));
        const app = loadApp();
        app._filesDomAlive = () => true;
        app._activeFilesSessionId = 's1';
        app._broadcastFilesCwd = vi.fn();
        app.fileManagerPath = '/work';
        app._renderBreadcrumb('/work');
        window.__omtTerminalPathLinks = pathLinks;
        const actions = app._dataActFiles().click;
        const editor = document.getElementById('filePathEditor');
        const input = document.getElementById('filePathInput');
        return { app, actions, breadcrumb, editor, input };
    }

    it('prefills the visible path and cancels a draft without sending a request', () => {
        const { app, actions, breadcrumb, editor, input } = setupEditor();
        app._renderBreadcrumb('/work/src', 'app.js');
        actions['files-edit-path']();
        expect(input.value).toBe('/work/src/app.js');
        expect(document.activeElement).toBe(input);
        expect(breadcrumb.hidden).toBe(true);
        input.value = '/elsewhere';
        actions['files-cancel-edit-path']();
        expect(editor.hidden).toBe(true);
        expect(breadcrumb.hidden).toBe(false);
        expect(app._navLog).toEqual([]);
        actions['files-edit-path']();
        expect(input.value).toBe('/work/src/app.js');
    });

    it('uses the displayed directory as the base and opens a file or directory', () => {
        const { app, actions, breadcrumb, editor, input } = setupEditor();
        app._doFileOpen = vi.fn();
        app._fileSend = vi.fn((msg, cb) => cb(msg.cwd.endsWith('notes.txt')
            ? { error: 'Not a directory' }
            : { error: null, data: '[]', cwd: msg.cwd }));
        app._renderBreadcrumb('/work/src', 'app.js');
        actions['files-edit-path']();
        input.value = 'notes.txt';
        editor.requestSubmit();
        expect(app._doFileOpen).toHaveBeenCalledWith('/work/src/notes.txt', false, 'text', '');
        expect(editor.hidden).toBe(true);

        actions['files-edit-path']();
        input.value = '/tmp/project files/';
        editor.requestSubmit();
        expect(app.fileManagerPath).toBe('/tmp/project files');
        expect(breadcrumb.dataset.path).toBe('/tmp/project files');
    });

    it('ignores a path probe after newer breadcrumb navigation', () => {
        const { app, actions, editor, input } = setupEditor();
        let finishProbe;
        app._fileSend = (msg, cb) => {
            if (msg.cwd === '/work/src') finishProbe = cb;
            else cb({ data: '[]', cwd: msg.cwd });
        };
        actions['files-edit-path']();
        input.value = 'src';
        editor.requestSubmit();
        app.fileListDir('/work/docs');
        finishProbe({ data: '[]', cwd: '/work/src' });
        expect(app.fileManagerPath).toBe('/work/docs');
    });
});

describe('Files window per-session local state cache & Back-to-list', () => {
    function buildCacheHarness() {
        document.body.innerHTML = `
            <div id="filesView">
                <div id="fileToolbar" style="display:flex">
                    <button id="filesNavBack"></button>
                    <div id="fileBreadcrumb"></div>
                    <form id="filePathEditor" hidden><input id="filePathInput"></form>
                    <button id="filePathEdit"></button>
                    <input id="fileFilterInput">
                </div>
                <div id="fileList"></div>
                <div id="fileEditor" style="display:none">
                    <button id="fileEditorBackBtn"><span class="file-editor-back-label">Back</span></button>
                    <button id="fileEditorToggleView"></button>
                    <button id="fileEditorSaveBtn"></button>
                    <span id="fileEditorEncoding"></span>
                    <span id="fileEditorMeta"></span>
                    <span id="fileEditorStatus"></span>
                    <div id="fileViewContent"></div>
                    <textarea id="fileEditorContent"></textarea>
                </div>
            </div>
        `;
        const factory = new Function(`
            class Harness {
                constructor() {
                    this.currentSessionId = 's1';
                    this._activeFilesSessionId = 's1';
                    this.sessions = [{ id: 's1', cwd: '/home/u/work' }];
                    this.terminals = { s1: { ws: { readyState: 1 } } };
                    this.ws = this.terminals.s1.ws;
                    this._fileCallbacks = {};
                    this.fileManagerPath = '/';
                    this.fileManagerEditing = null;
                    this._fileViewMode = 'view';
                    this._currentFileItems = {};
                    this.sent = [];
                }
                escHtml(s) { return String(s ?? '').replace(/[&<>"']/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c])); }
                escAttr(s) { return this.escHtml(s); }
                showMessage() {}
                showConfirm() { return Promise.resolve(true); }
                switchView(v) { this.lastSwitchedView = v; }
                ${filesSource}
                _syncFilesHideDotfilesControl() {}
                _paintFileWindowDownloadBar() {}
                _broadcastFilesCwd() {}
                _renderBreadcrumb() {}
                _renderFilesBulkBar() {}
                _applyFileViewMode() {}
                _updateFileEditorMeta() {}
                _syncFileTextActions() {}
                _fileSend(msg, cb) {
                    this.sent.push({ msg, cb });
                    return 'req_' + this.sent.length;
                }
            }
            return new Harness();
        `);
        const app = factory();
        app._ensureFilesTemplate();
        app._activateFilesInstance('s1');
        return app;
    }

    it('caches directory and open file per session and restores both on cold first open', () => {
        localStorage.clear();
        const app1 = buildCacheHarness();
        app1.fileListDir('/home/u/videos');
        app1.sent.at(-1).cb({ cwd: '/home/u/videos', data: JSON.stringify([{ name: 'clip.mp4', is_dir: false, size: 42 }]) });
        expect(app1._readCachedFilesSessionState('s1')).toEqual({ dir: '/home/u/videos', file: null });

        app1._loadPreviewBytes = vi.fn();
        app1.fileOpen('/home/u/videos/clip.mp4');
        expect(app1._readCachedFilesSessionState('s1')).toEqual({
            dir: '/home/u/videos',
            file: '/home/u/videos/clip.mp4',
        });

        const app2 = buildCacheHarness();
        app2._loadPreviewBytes = vi.fn();
        const files = app2._getOrCreateFilesInstance('s1');
        app2._seedFilesInstanceCwd(files);

        expect(app2.sent[0].msg).toMatchObject({ type: 'file_list', cwd: '/home/u/videos' });
        expect(app2.fileManagerEditing).toBe('/home/u/videos/clip.mp4');
        expect(app2._loadPreviewBytes).toHaveBeenCalledWith(
            '/home/u/videos/clip.mp4',
            'clip.mp4',
            'media',
            '',
            { fromRestore: true },
        );
    });

    it('falls back cleanly to session cwd when a cached directory no longer exists', () => {
        localStorage.clear();
        localStorage.setItem('omt_files_session_state_v1', JSON.stringify({
            s1: { dir: '/home/u/deleted-dir', file: null, ts: Date.now() },
        }));
        const app = buildCacheHarness();
        const files = app._getOrCreateFilesInstance('s1');
        app._seedFilesInstanceCwd(files);

        expect(app.sent[0].msg).toMatchObject({ type: 'file_list', cwd: '/home/u/deleted-dir' });
        app.sent[0].cb({ error: 'no such file or directory' });

        expect(app._readCachedFilesSessionState('s1')).toBeNull();
        expect(app.sent[1].msg).toMatchObject({ type: 'file_list', cwd: '/home/u/work' });
    });

    it('fileEditorBack({ forceList: true }) returns to list revealing the file and clears cached file', () => {
        localStorage.clear();
        const app = buildCacheHarness();
        app._loadPreviewBytes = vi.fn();
        app._openedFromSession = true;
        app.fileOpen('/home/u/videos/demo.mp4');
        expect(app._readCachedFilesSessionState('s1')?.file).toBe('/home/u/videos/demo.mp4');

        app.fileEditorBack({ forceList: true });

        expect(app.lastSwitchedView).toBeUndefined();
        expect(app.fileManagerEditing).toBeNull();
        expect(app._readCachedFilesSessionState('s1')).toEqual({
            dir: '/home/u/videos',
            file: null,
        });
        const listReq = app.sent.at(-1);
        expect(listReq.msg).toMatchObject({ type: 'file_list', cwd: '/home/u/videos' });
        listReq.cb({
            cwd: '/home/u/videos',
            data: JSON.stringify([
                { name: 'a.mp4', is_dir: false, size: 10 },
                { name: 'demo.mp4', is_dir: false, size: 20 },
            ]),
        });
        const revealed = document.querySelector('.file-item.is-revealed');
        expect(revealed?.getAttribute('data-path')).toBe('/home/u/videos/demo.mp4');
    });

    it('bounds cached sessions to 64 LRU entries', () => {
        localStorage.clear();
        const app = buildCacheHarness();
        const base = Date.now() - 100000;
        const seed = {};
        for (let i = 0; i < 65; i++) {
            seed['sess-' + i] = { dir: '/d/' + i, file: null, ts: base + i };
        }
        localStorage.setItem('omt_files_session_state_v1', JSON.stringify(seed));
        app._saveCachedFilesSessionState('sess-new', { dir: '/d/new', file: null });
        const stored = JSON.parse(localStorage.getItem('omt_files_session_state_v1'));
        expect(Object.keys(stored)).toHaveLength(64);
        expect(stored['sess-0']).toBeUndefined();
        expect(stored['sess-1']).toBeUndefined();
        expect(stored['sess-new']).toBeTruthy();
    });
});
