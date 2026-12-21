// @vitest-environment jsdom
import { describe, it, expect, beforeEach, vi } from 'vitest';
import { readSource } from './helpers/source.js';

const filesSource = readSource('js/files.js');
const terminalSource = readSource('js/terminal.js');

function setupDom() {
    document.body.innerHTML = `
        <div id="terminal"></div>
        <div id="terminalPlaceholder"></div>
        <button id="viewTabTerminal"></button>
        <button id="viewTabFiles"></button>
        <div id="filesView" style="display:none">
            <div id="fileBreadcrumb"></div>
            <div id="fileToolbar"></div>
            <div id="fileList"></div>
            <div id="fileEditor" style="display:none"></div>
            <textarea id="fileEditorContent"></textarea>
            <div id="fileViewContent"></div>
            <button id="fileEditorSaveBtn"></button>
            <button id="fileEditorToggleView"></button>
            <span id="fileEditorEncoding"></span>
            <span id="fileEditorStatus"></span>
        </div>
    `;
}

function loadApp() {
    globalThis.window = globalThis;
    globalThis.WebSocket = { OPEN: 1 };
    const src = `
        class Harness {
            isNarrowViewport() { return false; }

            constructor() {
                this.currentSessionId = null;
                this.sessions = [
                    { id: 's1', name: 'one', cwd: '/home/one' },
                    { id: 's2', name: 'two', cwd: '/home/two' },
                    { id: 's3', name: 'three', cwd: '/home/three' },
                ];
                this.terminals = {};
                this.fileManagerPath = '/';
                this.fileManagerEditing = null;
                this._fileViewMode = 'view';
                this._fileRawContent = null;
                this._currentFileItems = {};
                this._fileCallbacks = {};
                this.MsgType = { TYPE_FILES_CWD: 1 };
            }
            get ws() {
                return this.currentSessionId && this.terminals[this.currentSessionId]
                    ? this.terminals[this.currentSessionId].ws
                    : null;
            }
            set ws(value) {
                if (this.currentSessionId && this.terminals[this.currentSessionId]) {
                    this.terminals[this.currentSessionId].ws = value;
                }
            }
            escHtml(s) { return String(s).replace(/[&<>"']/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c])); }
            escAttr(s) { return this.escHtml(s); }
            setConnected() {}
            setSessionLabel() {}
            renderSessionList() {}
            sendResize() {}
            _emitCdpEvent() {}
            _hideOverlay() {}
            _requestTerminalFit() {}
            _updateAutoScrollIndicator() {}
            _syncFilesHideDotfilesControl() {}
            _sendFrame() {}
            _openSessionWS() {}
            _detachSession() {}
            _e2eCleanup() {}
            ${filesSource}
            ${terminalSource}
        }
        return new Harness();
    `;
    const app = new Function(src)();
    app.setConnected = (value) => { app.connected = value; };
    app.sendResize = vi.fn();
    app._getOrCreateTerminal = (sessionId) => {
        if (!app.terminals[sessionId]) {
            app.terminals[sessionId] = {
                sessionId,
                ws: { readyState: WebSocket.OPEN, close: vi.fn() },
                wsConfirmed: true,
                el: document.createElement('div'),
                term: { cols: 80, rows: 24, focus: vi.fn() },
                fitAddon: {},
                dispose: vi.fn(),
            };
        }
        return app.terminals[sessionId];
    };
    app.fileListDir = vi.fn((path) => { app.fileManagerPath = path; });
    return app;
}

describe('terminal/files session state', () => {
    beforeEach(() => {
        setupDom();
    });

    it('restores the files tab editor state when switching away from a session and back', () => {
        const app = loadApp();
        app._getOrCreateTerminal('s1');
        app._getOrCreateTerminal('s2');
        app.currentSessionId = 's1';
        app.switchView('files');
        app.fileListDir.mockClear();
        app.fileManagerPath = '/work';
        app.fileManagerEditing = '/work/readme.md';
        app._fileViewMode = 'view';
        app._fileRawContent = 'hello';

        document.getElementById('filesView').style.display = 'flex';
        document.getElementById('terminal').style.display = 'none';
        document.getElementById('fileEditor').style.display = 'flex';
        document.getElementById('fileList').style.display = 'none';
        document.getElementById('fileBreadcrumb').innerHTML = '<span class="fb-file">readme.md</span>';
        document.getElementById('fileViewContent').innerHTML = '<pre>hello</pre>';
        document.getElementById('fileViewContent').scrollTop = 64;

        app.connectTerminal('s2');
        app.connectTerminal('s1');

        expect(document.getElementById('filesView').style.display).toBe('flex');
        expect(document.getElementById('terminal').style.display).toBe('none');
        expect(app.fileManagerPath).toBe('/work');
        expect(app.fileManagerEditing).toBe('/work/readme.md');
        expect(document.getElementById('fileEditor').style.display).toBe('flex');
        expect(document.getElementById('fileList').style.display).toBe('none');
        expect(document.getElementById('fileBreadcrumb').innerHTML).toContain('readme.md');
        expect(document.getElementById('fileViewContent').innerHTML).toBe('<pre>hello</pre>');
        expect(document.getElementById('fileViewContent').scrollTop).toBe(64);
        expect(app.fileListDir).not.toHaveBeenCalledWith('/home/one');
    });

    it('does not reload the directory when returning from terminal to an open file', () => {
        const app = loadApp();
        app._getOrCreateTerminal('s1');
        app.currentSessionId = 's1';
        app.switchView('files');
        app.fileListDir.mockClear();
        app.fileManagerPath = '/work';
        app.fileManagerEditing = '/work/readme.md';
        document.getElementById('fileEditor').style.display = 'flex';
        document.getElementById('fileList').style.display = 'none';

        app.switchView('terminal');
        app.switchView('files');

        expect(document.getElementById('filesView').style.display).toBe('flex');
        expect(document.getElementById('fileEditor').style.display).toBe('flex');
        expect(app.fileManagerPath).toBe('/work');
        expect(app.fileListDir).not.toHaveBeenCalled();
    });

    it('still initializes files from session cwd the first time a session opens files', () => {
        const app = loadApp();
        app.connectTerminal('s2');

        app.switchView('files');

        expect(app.fileListDir).toHaveBeenCalledWith('/home/two');
    });

    it('does not mark a terminal-only session as having initialized files state', () => {
        const app = loadApp();
        app.connectTerminal('s1');
        app.connectTerminal('s2');
        app.connectTerminal('s1');

        app.switchView('files');

        expect(app.fileListDir).toHaveBeenCalledWith('/home/one');
    });

    it('preserves files state across a three-session rotation', () => {
        const app = loadApp();
        app.connectTerminal('s1');
        app.switchView('files');
        app.fileManagerPath = '/alpha';
        document.getElementById('fileList').innerHTML = '<div>alpha</div>';
        app.fileListDir.mockClear();

        app.connectTerminal('s2');
        app.switchView('files');
        app.fileManagerPath = '/beta';
        document.getElementById('fileList').innerHTML = '<div>beta</div>';

        app.connectTerminal('s3');
        app.switchView('files');
        app.fileManagerPath = '/gamma';
        document.getElementById('fileList').innerHTML = '<div>gamma</div>';

        app.connectTerminal('s1');

        expect(document.getElementById('filesView').style.display).toBe('flex');
        expect(app.fileManagerPath).toBe('/alpha');
        expect(document.getElementById('fileList').innerHTML).toBe('<div>alpha</div>');
        expect(document.querySelectorAll('#fileList')).toHaveLength(1);
    });

    it('removes a session files instance when the session is destroyed', () => {
        const app = loadApp();
        app.connectTerminal('s1');
        app.switchView('files');
        const root = app.terminals.s1.files.root;

        app._destroyTerminal('s1');

        expect(root.parentNode).toBe(null);
        expect(app._activeFilesSessionId).toBe(null);
        expect(app.terminals.s1).toBeUndefined();
    });

    // Regression: _showSession leaves the session's terminal element
    // display:none when the session is entered while parked in files view.
    // The Terminal tab click runs only switchView('terminal'), so it must
    // restore that element itself — otherwise the term area renders
    // completely blank (no rows, no cursor) until the next _showSession.
    it('shows the current session terminal again after re-entering it in files view and switching to the terminal tab', () => {
        const app = loadApp();
        app.connectTerminal('s1');
        app.switchView('files');
        // Park s1 in files view, work in s2, come back to s1.
        app.connectTerminal('s2');
        app.connectTerminal('s1');
        expect(document.getElementById('filesView').style.display).toBe('flex');
        expect(app.terminals.s1.el.style.display).toBe('none');

        app.switchView('terminal');

        expect(document.getElementById('terminal').style.display).not.toBe('none');
        expect(document.getElementById('filesView').style.display).toBe('none');
        expect(app.terminals.s1.el.style.display).not.toBe('none');
    });
});
