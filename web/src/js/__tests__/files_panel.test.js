// @vitest-environment jsdom
// Floating Files panel (desktop shells): panel lifecycle over the shared
// per-session Files instance machinery — mount migration, surface-closed
// request callbacks, session-switch follow, insert-path-into-terminal
// guards, and the hard rule that the panel never triggers a terminal fit.

import { describe, it, expect, vi, beforeEach } from 'vitest';
import { readSource } from './helpers/source.js';

const filesSrc = readSource('js/files.js');
const panelSrc = readSource('js/files_panel.js');
const appSrc = readSource('js/app.js');
const terminalSrc = readSource('js/terminal.js');
const shortcutsSrc = readSource('js/shortcuts.js');
const pathLinksSrc = readSource('js/terminal_path_links.js');
const protoSrc = readSource('js/proto.js');
const e2eSrc = readSource('js/e2e.js');
const stylesSrc = readSource('styles.css');
const bodySrc = readSource('body.html');
const i18nSrc = readSource('js/i18n.js');

function buildHarnessClass() {
    const stubs = `
        constructor() {
            this._fileCallbacks = {};
            this._fileListReqSeqBySession = {};
            this._fileListPendingPathBySession = {};
            this.currentSessionId = null;
            this.sessions = [];
            this.terminals = {};
            this.fileManagerPath = '/';
            this.fileManagerEditing = null;
            this._fileViewMode = 'view';
            this._fileRawContent = null;
            this._currentFileItems = {};
            this._shellInfo = { desktop_shell: true };
            this._filesPanelOpen = false;
            this.MsgType = { TYPE_FILES_CWD: 999 };
            this.ws = { readyState: WebSocket.OPEN };
            this.fitCalls = [];
            this.sentInput = [];
            this._sendInputResult = true;
            this.toasts = [];
            this._sendFrame = () => true;
            this._fileSend = (msg, cb) => {
                this.lastFileSend = msg;
                this.pendingFileCb = cb;
                // The real _fileSend callback clears the pending-path marker
                // when the response settles; the stub settles synchronously.
                if (msg.session_id) delete this._fileListPendingPathBySession[msg.session_id];
                return 'req';
            };
            this._requestTerminalFit = (sid, reason) => { this.fitCalls.push(reason); };
            this._sendInput = (sid, data, ws) => {
                this.sentInput.push({ sid, data });
                return this._sendInputResult;
            };
            this._ensurePasteDevicesLoaded = async () => {};
            this._deviceOsKindForSession = () => 'linux';
            this._sessionDisplayName = (s) => (s && s.name) || 'sess';
            this.showMessage = (title, msg, type) => { this.toasts.push({ title, msg, type }); };
            this.showToast = (text, ms) => { this.toasts.push({ title: '', msg: text, type: 'toast' }); };
            // Real impl pins to #terminalArea top-center; the stub keeps the
            // toast-log shape the assertions read.
            this.showTermToast = (text, ms) => { this.toasts.push({ title: '', msg: text, type: 'toast' }); };
            this.confirms = [];
            this.confirmAnswer = false;
            this.showConfirm = (title, msg, label, cancelLabel) => {
                this.confirms.push({ title, msg, label, cancelLabel });
                return Promise.resolve(this.confirmAnswer);
            };
            this.escHtml = (s) => String(s);
            this.escAttr = (s) => String(s);
        }
        makeEntry(wsState = WebSocket.OPEN) {
            return { ws: { readyState: wsState }, el: { style: {} }, files: null };
        }
        addSession(id, cwd) {
            this.sessions.push({ id, name: 'name-' + id, cwd: cwd || '' });
            this.terminals[id] = this.makeEntry();
            return this.terminals[id];
        }
    `;
    // eslint-disable-next-line no-new-func
    return new Function(`return (class Harness {\n${stubs}\n${filesSrc}\n${panelSrc}\n});`)();
}

function setupDom() {
    document.body.innerHTML = `
        <div id="terminalArea"></div>
        <div id="terminal"></div>
        <div id="terminalPlaceholder"></div>
        <button id="viewTabTerminal"></button>
        <button id="viewTabFiles"></button>
        <div id="filesView" style="display:none">
            <div id="fileBreadcrumb"></div>
            <div id="fileToolbar">
                <button id="filesFilterToggle" class="files-filter-toggle" data-act="files-filter-toggle" aria-expanded="false" aria-controls="fileFilterInput"></button>
                <input id="fileFilterInput">
            </div>
            <button id="filesHideDotfilesToggle"></button>
            <input id="fileUploadInput">
            <div id="fileList"></div>
            <div id="fileEditor" style="display:none"></div>
            <div id="fileEditorStatus"></div>
            <span id="fileEditorEncoding" style="display:none"></span>
            <button id="fileEditorToggleView"></button>
            <textarea id="fileEditorContent"></textarea>
            <div id="fileViewContent"></div>
            <div id="fileContextMenu" style="display:none"></div>
            <div id="fileDriveMenu" style="display:none"></div>
        </div>
        <div id="filesPanel" style="display:none">
            <div id="filesPanelHeader" class="files-panel-header">
                <span id="filesPanelTitle" class="files-panel-title"></span>
                <button data-act="files-panel-maximize" aria-expanded="false" aria-label="Maximize"></button>
                <button data-act="files-panel-collapse"></button>
                <button data-act="files-panel-close"></button>
            </div>
            <div id="filesPanelBody" class="files-panel-body"></div>
            <div class="files-panel-resize-grip"></div>
        </div>
    `;
}

const Harness = buildHarnessClass();

function makeApp() {
    const app = new Harness();
    app.currentSessionId = 's1';
    app.addSession('s1', '/home/u');
    return app;
}

describe('Split View Files windows', () => {
    beforeEach(setupDom);

    it('keeps a background listing in its own window when requests complete out of order', () => {
        const app = makeApp();
        app.addSession('s2', '/other');
        app._splitMayOpen = () => true;
        app._splitName = sid => sid;
        app.getDeviceName = () => 'Device';
        const area = document.getElementById('terminalArea');
        const filesLayer = document.createElement('div');
        const toolbar = document.createElement('div');
        area.append(toolbar, filesLayer);
        app._splitView = {
            filePanels: new Map(), filesLayer, toolbar, rows: 1,
            panes: new Map(['s1', 's2'].map(sid => [sid, { header: document.createElement('header') }])),
        };
        app.MsgType.TYPE_FILE_OP = 100;
        app._Proto = { FileOpBody: { create: value => value, encode: value => ({ finish: () => value }) } };
        app._fileSend = Harness.prototype._fileSend;
        const pending = [];
        app._sendFrame = (ws, header, body) => {
            if (header.type === 100) pending.push({ ws, header, body });
            return true;
        };
        expect(app.openFilesPanel({ sessionId: 's1' })).toBe(true);
        expect(app.openFilesPanel({ sessionId: 's2' })).toBe(true);
        const reply = ({ ws, header, body }) => {
            expect(ws).toBe(app.terminals[header.sid].ws);
            app._handleFileMessage({
                type: 'file_list_resp', _req_id: header.reqId, session_id: header.sid, cwd: body.path,
                data: JSON.stringify([{ name: header.sid + '.txt', size: 42 }]),
            });
        };
        pending.reverse().forEach(reply);
        expect(app._activeFilesSessionId).toBe('s2');
        expect(filesLayer.children).toHaveLength(2);
        for (const [sid, dir] of [['s1', '/home/u'], ['s2', '/other']]) {
            const root = app.terminals[sid].files.root;
            expect(root.querySelector('.fi-name').textContent).toBe(sid + '.txt');
            expect(root.querySelector('.file-breadcrumb, [data-file-id="fileBreadcrumb"]').dataset.dir).toBe(dir);
        }
        app.closeFilesPanel('s1');
        expect(filesLayer.children).toHaveLength(1);
        expect(filesLayer.textContent).toContain('s2.txt');
    });
});

describe('files panel lifecycle (shared Files instance)', () => {
    beforeEach(() => {
        setupDom();
        localStorage.clear();
    });

    it('panel-first open still captures the template from #filesView (never the empty panel body)', () => {
        const app = makeApp();
        expect(app.openFilesPanel({})).toBe(true);
        expect(app._filesPanelOpen).toBe(true);
        // Template came from #filesView: the mounted root carries the
        // file-manager DOM ids and is reachable inside the panel body.
        expect(app._filesTemplateRoot).toBeTruthy();
        expect(document.getElementById('filesPanelBody').contains(document.getElementById('fileList'))).toBe(true);
        expect(document.getElementById('fileList')).not.toBeNull();
        const inst = app._getFilesInstance('s1');
        expect(inst.root.parentNode).toBe(document.getElementById('filesPanelBody'));
        expect(app.fitCalls).toEqual([]);
    });

    it('open seeds cwd from the session and initializes once', () => {
        const app = makeApp();
        app.openFilesPanel({});
        expect(app.fileManagerPath).toBe('/home/u');
        expect(app._getFilesInstance('s1').initialized).toBe(true);
        expect(app.lastFileSend.type).toBe('file_list');
    });

    it('close detaches the root, syncs state into entry.files and hides the panel', () => {
        const app = makeApp();
        app.openFilesPanel({});
        app.fileManagerPath = '/var/log';
        app.closeFilesPanel();
        expect(app._filesPanelOpen).toBe(false);
        expect(document.getElementById('filesPanel').style.display).toBe('none');
        const inst = app._getFilesInstance('s1');
        expect(inst.root.parentNode).toBeNull();
        expect(inst.fileManagerPath).toBe('/var/log');
        // Document-wide id lookups must not resolve into the detached root.
        expect(app._filesDomAlive()).toBe(false);
    });

    it('same-session reopen migrates the root back into the panel', () => {
        const app = makeApp();
        app.openFilesPanel({});
        app.closeFilesPanel();
        expect(app.openFilesPanel({})).toBe(true);
        const inst = app._getFilesInstance('s1');
        expect(inst.root.parentNode).toBe(document.getElementById('filesPanelBody'));
    });

    it('session switch with the panel open mounts the new instance into the panel', () => {
        const app = makeApp();
        app.openFilesPanel({});
        app.fileManagerPath = '/on-s1';
        app.addSession('s2');
        app.currentSessionId = 's2';
        app._activateFilesInstance('s2');
        app._updateFilesPanelTitle();
        const s2 = app._getFilesInstance('s2');
        expect(s2.root.parentNode).toBe(document.getElementById('filesPanelBody'));
        expect(s2.root.dataset.sessionId).toBe('s2');
        // s1 state stayed in s1's entry.
        expect(app._getFilesInstance('s1').fileManagerPath).toBe('/on-s1');
        // Title follows the new session.
        expect(document.getElementById('filesPanelTitle').textContent).toContain('name-s2');
    });

    it('a request settling after the surface closed updates state only and marks needsRefresh', () => {
        const app = makeApp();
        app.openFilesPanel({});
        app.fileListDir('/tmp');
        app.closeFilesPanel();
        const items = JSON.stringify([{ name: 'a.txt', is_dir: false }]);
        expect(() => app.pendingFileCb({ data: items, cwd: '/tmp' })).not.toThrow();
        const inst = app._getFilesInstance('s1');
        expect(inst.needsRefresh).toBe(true);
        expect(inst.currentFileItems['/tmp/a.txt']).toBeTruthy();
        // Reopen refreshes instead of showing the stale loading state.
        app.openFilesPanel({});
        expect(inst.needsRefresh).toBe(false);
        expect(app.lastFileSend.cwd).toBe('/tmp');
    });

    it('cross-observer CWD updates write the instance state and refresh only a visible surface', () => {
        const app = makeApp();
        // No instance yet (surface never opened): only the mirror moves — the
        // first open seeds from it.
        app._handleFilesCwd({ session_id: 's1', cwd: '/from/observer' });
        expect(app.fileManagerPath).toBe('/from/observer');
        // Instance exists but its surface is closed: state written, refresh
        // deferred.
        app._activateFilesInstance('s1');
        app.closeFilesPanel();
        app._handleFilesCwd({ session_id: 's1', cwd: '/from/observer2' });
        let inst = app._getFilesInstance('s1');
        expect(inst.fileManagerPath).toBe('/from/observer2');
        expect(inst.needsRefresh).toBe(true);
        // Open surface: refresh runs immediately.
        app.openFilesPanel({});
        app._handleFilesCwd({ session_id: 's1', cwd: '/from/observer3' });
        expect(app.lastFileSend.cwd).toBe('/from/observer3');
        inst = app._getFilesInstance('s1');
        expect(inst.fileManagerPath).toBe('/from/observer3');
        expect(app._suppressCwdBroadcast).toBe(true);
    });

    it('destroying the active session closes an open panel', () => {
        const app = makeApp();
        app.openFilesPanel({});
        app._removeFilesInstance('s1');
        expect(app._filesPanelOpen).toBe(false);
        expect(document.getElementById('filesPanel').style.display).toBe('none');
    });

    it('switchView(files) folds an open panel away instead of stranding the root', () => {
        const app = makeApp();
        app.openFilesPanel({});
        app.switchView('files');
        expect(app._filesPanelOpen).toBe(false);
        expect(app._isFilesViewActive('s1')).toBe(true);
        const inst = app._getFilesInstance('s1');
        expect(inst.root.parentNode).toBe(document.getElementById('filesView'));
    });

    it('non-desktop shells cannot open the panel', () => {
        const app = makeApp();
        app._shellInfo = { mobile_shell: true };
        expect(app.openFilesPanel({})).toBe(false);
        expect(app._filesPanelOpen).toBe(false);
    });

    it('open/close/collapse never schedule a terminal fit', () => {
        const app = makeApp();
        app.openFilesPanel({});
        app.toggleFilesPanelCollapse();
        app.toggleFilesPanelCollapse();
        app.closeFilesPanel();
        expect(app.fitCalls).toEqual([]);
    });

    // Regression (desktop field report 2026-09-22): the resize grip persists
    // its height as an INLINE style, which outranks the collapsed rule's
    // `height: auto` — a resized panel "collapsed" into an empty box of the
    // same height (body hidden, frame still standing). Collapse must stash
    // the inline height away; expand and close-while-collapsed restore it.
    it('collapse clears a resized inline height; expand and close restore it', () => {
        const app = makeApp();
        app.openFilesPanel({});
        const panel = document.getElementById('filesPanel');
        panel.style.height = '480px'; // the resize grip's persistence

        app.toggleFilesPanelCollapse();
        expect(panel.classList.contains('collapsed')).toBe(true);
        expect(panel.style.height).toBe(''); // CSS height:auto can act again

        app.toggleFilesPanelCollapse();
        expect(panel.style.height).toBe('480px'); // user's size survives

        app.toggleFilesPanelCollapse();
        app.closeFilesPanel(); // close while collapsed
        expect(panel.style.height).toBe('480px');
        expect(app._filesPanelPreCollapseHeight).toBeNull();
    });

    it('collapse toggles the class; drag clamps inside #terminalArea', () => {
        const app = makeApp();
        app.openFilesPanel({});
        app.toggleFilesPanelCollapse();
        expect(document.getElementById('filesPanel').classList.contains('collapsed')).toBe(true);
        app.toggleFilesPanelCollapse();
        expect(document.getElementById('filesPanel').classList.contains('collapsed')).toBe(false);
        // Drag: pointer events with layout stubs (jsdom has no layout). The
        // area origin is NON-zero on purpose: style.left/top are relative to
        // #terminalArea while pointer events report viewport coordinates —
        // the two origins must not be conflated.
        const panel = document.getElementById('filesPanel');
        const header = document.getElementById('filesPanelHeader');
        const area = document.getElementById('terminalArea');
        panel.getBoundingClientRect = () => ({ left: 300, top: 0, width: 200, height: 100 });
        area.getBoundingClientRect = () => ({ left: 260, top: 50, width: 800, height: 600 });
        const down = new MouseEvent('pointerdown', { button: 0, clientX: 320, clientY: 60, bubbles: true });
        Object.defineProperty(down, 'pointerId', { value: 1 });
        header.dispatchEvent(down);
        const move = new MouseEvent('pointermove', { clientX: 5000, clientY: -50, bubbles: true });
        header.dispatchEvent(move);
        expect(panel.style.left).toBe('600px'); // clamp(5000-260-20) → area width - panel width
        expect(panel.style.top).toBe('0px');    // clamp(-50-50-60) → 0
        const up = new MouseEvent('pointerup', { bubbles: true });
        header.dispatchEvent(up);
        expect(panel.classList.contains('dragging')).toBe(false);
    });
});

describe('insert path into terminal', () => {
    beforeEach(() => {
        setupDom();
        localStorage.clear();
    });

    it('inserts paths literally into the owning ACP draft without sending', async () => {
        const app = makeApp();
        const textarea = document.createElement('textarea');
        textarea.value = 'before X after';
        textarea.setSelectionRange(7, 8);
        const changed = vi.fn();
        textarea.oninput = changed;
        app.terminals.other = { isAcp: true, acpView: { textarea } };
        app.currentSessionId = 'other';
        app._shellInfo = null;
        app.showFileContextMenu({clientX: 1, clientY: 1, preventDefault() {}, stopPropagation() {}}, '/a b/$test');
        expect(document.querySelector('[data-act="file-ctx-insertpath"]')).not.toBeNull();
        expect(document.getElementById('fileContextMenu').dataset.insertOwner).toBe('other');
        app.currentSessionId = 's1';
        await app.insertFilePath('/a b/$test', 'other');
        expect(textarea.value).toBe('before /a b/$test after');
        expect(changed).toHaveBeenCalledOnce();
        expect(app.sentInput).toHaveLength(0);
    });

    function pasteStub(payload) {
        window.__omtPasteFile = { buildPasteInjection: vi.fn(() => payload) };
    }

    it('happy path: quoted, bracketed-paste injection on the pinned session transport, no newline', async () => {
        const app = makeApp();
        pasteStub('PAYLOAD');
        app.openFilesPanel({});
        app.sentInput.length = 0;
        await app.insertFilePath('/tmp/a.txt');
        expect(window.__omtPasteFile.buildPasteInjection).toHaveBeenCalledWith(['/tmp/a.txt'], 'linux', false);
        expect(app.sentInput).toEqual([{ sid: 's1', data: 'PAYLOAD' }]);
        expect(app.sentInput[0].data.endsWith('\n')).toBe(false);
        // Success surfaces as a non-blocking toast naming the path — never
        // the blocking showMessage modal (it would gate the terminal).
        expect(app.toasts.at(-1).type).toBe('toast');
        expect(app.toasts.at(-1).msg).toContain('/tmp/a.txt');
        delete window.__omtPasteFile;
    });

    it('refuses control characters in the path', async () => {
        const app = makeApp();
        pasteStub('PAYLOAD');
        await app.insertFilePath('/tmp/a\nb.txt');
        expect(app.sentInput).toEqual([]);
        expect(app.toasts.at(-1).type).toBe('error');
        expect(app.toasts.at(-1).msg).toContain('Cannot insert:');
        delete window.__omtPasteFile;
    });

    it('refuses when the device OS is unknown (no quoting model)', async () => {
        const app = makeApp();
        pasteStub('PAYLOAD');
        app._deviceOsKindForSession = () => null;
        await app.insertFilePath('/tmp/a.txt');
        expect(app.sentInput).toEqual([]);
        expect(app.toasts.at(-1).type).toBe('error');
        expect(app.toasts.at(-1).msg).toContain('Cannot insert:');
        delete window.__omtPasteFile;
    });

    it('alt-screen TUI without bracketed paste: dialog + clipboard copy, raw insert only on explicit confirm', async () => {
        const app = makeApp();
        pasteStub('PAYLOAD');
        const writeText = vi.fn().mockResolvedValue(undefined);
        Object.defineProperty(navigator, 'clipboard', { value: { writeText }, configurable: true });
        app.openFilesPanel({});
        const entry = app.terminals.s1;
        const altBuffer = {};
        entry.term = { buffer: { active: altBuffer, alternate: altBuffer }, modes: { bracketedPaste: false } };

        // Default dismiss ("close"): nothing sent, no error toast — but the
        // dialog carried the full path and the clipboard copy happened.
        await app.insertFilePath('/tmp/a b.txt');
        expect(app.sentInput).toEqual([]);
        expect(app.toasts).toEqual([]);
        expect(app.confirms).toHaveLength(1);
        expect(app.confirms[0].msg).toContain('/tmp/a b.txt');
        expect(app.confirms[0].msg).toContain('copied to the clipboard');
        expect(writeText).toHaveBeenCalledWith('/tmp/a b.txt');

        // "Insert now" falls through to the raw (unbracketed) injection.
        app.confirmAnswer = true;
        await app.insertFilePath('/tmp/a b.txt');
        expect(app.sentInput).toHaveLength(1);
        expect(window.__omtPasteFile.buildPasteInjection).toHaveBeenLastCalledWith(['/tmp/a b.txt'], 'linux', false);
        delete window.__omtPasteFile;
    });

    it('alt-screen confirm still names the full path when the clipboard copy fails', async () => {
        const app = makeApp();
        pasteStub('PAYLOAD');
        Object.defineProperty(navigator, 'clipboard', {
            value: { writeText: vi.fn().mockRejectedValue(new Error('denied')) },
            configurable: true,
        });
        app.openFilesPanel({});
        const entry = app.terminals.s1;
        const altBuffer = {};
        entry.term = { buffer: { active: altBuffer, alternate: altBuffer }, modes: { bracketedPaste: false } };
        await app.insertFilePath('/tmp/x.txt');
        expect(app.sentInput).toEqual([]);
        expect(app.confirms).toHaveLength(1);
        expect(app.confirms[0].msg).toContain('/tmp/x.txt');
        expect(app.confirms[0].msg).not.toContain('copied to the clipboard');
        delete window.__omtPasteFile;
    });

    it('a refused queue (_sendInput false) is an error, never a success toast', async () => {
        const app = makeApp();
        pasteStub('PAYLOAD');
        app._sendInputResult = false;
        await app.insertFilePath('/tmp/a.txt');
        expect(app.toasts.at(-1).type).toBe('error');
        delete window.__omtPasteFile;
    });

    it('each refusal path names its own reason — the shared generic message is gone', () => {
        // One blanket message made a real omtn-mac failure impossible to
        // diagnose; every refusal now carries a distinct i18n key.
        for (const key of [
            'files_insert_path_ctrl_chars',
            'files_insert_path_unknown_os',
            'files_insert_path_metachars',
            'files_insert_path_tui_confirm_title',
            'files_insert_path_tui_confirm_yes',
        ]) {
            expect(filesSrc).toContain(key);
            expect(i18nSrc).toContain(key);
        }
        expect(filesSrc).not.toContain('files_insert_path_unsupported');
        expect(i18nSrc).not.toContain('files_insert_path_unsupported');
    });

    it('the context menu offers insert on desktop AND mobile shells with an open relay', () => {
        const app = makeApp();
        app._currentFileItems['/tmp/a.txt'] = { name: 'a.txt', is_dir: false };
        const ev = { clientX: 10, clientY: 10, preventDefault() {}, stopPropagation() {} };
        app.showFileContextMenu(ev, '/tmp/a.txt');
        expect(document.getElementById('fileContextMenu').innerHTML).toContain('file-ctx-insertpath');
        // Mobile shells get it too — a successful insert jumps back to the
        // terminal view (see insertFilePath).
        app._shellInfo = { mobile_shell: true };
        app.showFileContextMenu(ev, '/tmp/a.txt');
        expect(document.getElementById('fileContextMenu').innerHTML).toContain('file-ctx-insertpath');
        // No shell info at all (standalone fragment / not connected): no item.
        app._shellInfo = null;
        app.showFileContextMenu(ev, '/tmp/a.txt');
        expect(document.getElementById('fileContextMenu').innerHTML).not.toContain('file-ctx-insertpath');
    });

    it('a mobile insert jumps back to the terminal view after sending', async () => {
        const app = makeApp();
        pasteStub('PAYLOAD');
        const switches = [];
        app.switchView = (v) => { switches.push(v); };
        app._shellInfo = { mobile_shell: true };
        await app.insertFilePath('/tmp/a.txt');
        expect(app.sentInput).toHaveLength(1);
        expect(switches).toEqual(['terminal']);
        // Desktop: no view switch (the floating panel never covers the terminal).
        const app2 = makeApp();
        pasteStub('PAYLOAD');
        app2.switchView = (v) => { switches.push('desktop-' + v); };
        await app2.insertFilePath('/tmp/b.txt');
        expect(app2.sentInput).toHaveLength(1);
        expect(switches).toEqual(['terminal']);
    });
});

describe('review round-1 fixes', () => {
    beforeEach(() => {
        setupDom();
        localStorage.clear();
    });

    function prepEditorStubs(app) {
        // Instance overrides for editor helpers whose DOM the read-binding
        // tests don't exercise (prototype methods stay loaded and real).
        app._updateFileEditorMeta = () => {};
        app._applyTextWrap = () => {};
        app._applyFileViewMode = () => {};
        app._revokeFilePreviewUrl = () => {};
        app._renderViewContent = () => {};
    }

    it('refuses Windows paths carrying shell metachars (double quotes are not a literal)', async () => {
        const app = makeApp();
        window.__omtPasteFile = {
            buildPasteInjection: vi.fn(() => 'PAYLOAD'),
            dirNeedsLiteralCheck: (k) => k === 'windows',
            dirHasShellMetachars: (s) => /[%$`!]/.test(String(s)),
        };
        app._deviceOsKindForSession = () => 'windows';
        await app.insertFilePath('C:\\tmp\\$(evil).txt');
        expect(app.sentInput).toEqual([]);
        expect(app.toasts.at(-1).type).toBe('error');
        expect(app.toasts.at(-1).msg).toContain('Cannot insert:');
        await app.insertFilePath('C:\\tmp\\plain.txt');
        expect(app.sentInput).toHaveLength(1);
        delete window.__omtPasteFile;
    });

    it('a read response settling after the surface closed arms pendingReadPath and re-reads on reopen', async () => {
        const app = makeApp();
        prepEditorStubs(app);
        let cb;
        app._fileSend = (msg, fn) => { cb = fn; return 'req'; };
        app.openFilesPanel({});
        app.fileOpen('/tmp/a.txt');
        app.closeFilesPanel();
        expect(() => cb({ data: btoa('hello'), env: 'UTF-8' })).not.toThrow();
        // The stale content must not land in the owning instance — but the
        // dropped read is remembered (bound to its exact path) and re-issued
        // on the next activation.
        expect(app._getFilesInstance('s1').fileRawContent ?? null).toBe(null);
        expect(app._getFilesInstance('s1').pendingReadPath).toBe('/tmp/a.txt');
        const sent = [];
        app._fileSend = (msg) => { sent.push(msg); return 'req'; };
        app.openFilesPanel({});
        expect(sent.some(m => m.type === 'file_read' && m.cwd === '/tmp/a.txt')).toBe(true);
        expect(app._getFilesInstance('s1').pendingReadPath ?? null).toBe(null);
    });

    it('a superseded read (user opened another file) does NOT arm the stale path', async () => {
        const app = makeApp();
        prepEditorStubs(app);
        const cbs = {};
        app._fileSend = (msg, fn) => { cbs[msg.cwd] = fn; return 'req'; };
        app.openFilesPanel({});
        app.fileOpen('/tmp/a.txt');
        app.fileOpen('/tmp/b.txt'); // supersedes A in the live mirror
        cbs['/tmp/a.txt']({ data: btoa('AAA'), env: 'UTF-8' }); // late, dropped
        expect(app._getFilesInstance('s1').pendingReadPath ?? null).toBe(null);
    });

    it('codex r3: a background session\'s stale read never arms from ANOTHER session\'s mirror', async () => {
        const app = makeApp();
        prepEditorStubs(app);
        let cb;
        app.addSession('s2', '/home/u');
        app.currentSessionId = 's1';
        app.openFilesPanel({});
        app._fileSend = (msg, fn) => { cb = fn; return 'req'; };
        app.fileOpen('/tmp/a.txt'); // s1 reads A (in flight)
        // User moves to s2 and opens the SAME path there (unsaved draft).
        app.currentSessionId = 's2';
        app.fileManagerEditing = '/tmp/a.txt';
        // s1's stale response lands: the live mirror (s2) matches the path,
        // but s1's own instance state (last synced with B open) must decide.
        app._getFilesInstance('s1').fileManagerEditing = '/tmp/b.txt';
        cb({});
        expect(app._getFilesInstance('s1').pendingReadPath ?? null).toBe(null);
        // Background sessions decide from the OWNING instance's state: s1
        // still has A open (a stuck editor), so returning to s1 must
        // re-read it — even though the live mirror now shows s2's file.
        let cb2;
        app._fileSend = (msg, fn) => { cb2 = fn; return 'req'; };
        app.currentSessionId = 's1';
        app.fileManagerEditing = '/tmp/a.txt';
        app.fileOpen('/tmp/a.txt');
        app.currentSessionId = 's2';
        app._syncCurrentFilesInstance(); // s1's instance keeps A on deactivate
        app.fileManagerEditing = '/tmp/other.txt'; // s2 opens something else
        cb2({});
        expect(app._getFilesInstance('s1').pendingReadPath).toBe('/tmp/a.txt');
    });

    it('a read TIMEOUT while the surface is closed arms pendingReadPath too', async () => {
        vi.useFakeTimers();
        const app = makeApp();
        prepEditorStubs(app);
        app._fileSend = function (msg) { return 'req'; }; // never responds
        app.openFilesPanel({});
        app.fileOpen('/tmp/a.txt');
        app.closeFilesPanel();
        await vi.advanceTimersByTimeAsync(20000);
        expect(app._getFilesInstance('s1').pendingReadPath).toBe('/tmp/a.txt');
        const sent = [];
        app._fileSend = (msg) => { sent.push(msg); return 'req'; };
        app.openFilesPanel({});
        expect(sent.some(m => m.type === 'file_read' && m.cwd === '/tmp/a.txt')).toBe(true);
        vi.useRealTimers();
    });

    it('a dropped list send (no E2E key) keeps needsRefresh instead of sticking empty', () => {
        const app = makeApp();
        app._fileSend = () => false; // _sendFrame dropped the frame
        app.openFilesPanel({ skipSeed: true });
        const inst = app._getFilesInstance('s1');
        // Fresh instance whose first list send is dropped: stays
        // uninitialized + flagged, so a later ready point retries.
        app._seedFilesInstanceCwd(inst);
        expect(inst.needsRefresh).toBe(true);
        expect(inst.initialized ?? false).toBe(false);
        // A marked-stale instance whose retry send is dropped: flag survives.
        inst.initialized = true;
        inst.needsRefresh = true;
        app._seedFilesInstanceCwd(inst);
        expect(inst.needsRefresh).toBe(true);
        expect(inst.initialized).toBe(true);
    });

    it('codex r3: a seed retry that gets its list out completes initialization', () => {
        const app = makeApp();
        let drop = true;
        app._fileSend = () => (drop ? false : 'req');
        app.openFilesPanel({ skipSeed: true });
        const inst = app._getFilesInstance('s1');
        app._seedFilesInstanceCwd(inst); // first seeding loses its frame
        expect(inst.needsRefresh).toBe(true);
        expect(inst.initialized ?? false).toBe(false);
        drop = false; // E2E keys arrive; the ready point re-seeds
        app._seedFilesInstanceCwd(inst);
        expect(inst.needsRefresh).toBe(false);
        // initialized now: the next open must not re-run the first-open
        // flow (it would reload the listing and drop the editor).
        expect(inst.initialized).toBe(true);
    });

    it('codex r3: a pending read survives a seeding whose list frame is dropped', () => {
        const app = makeApp();
        const opens = [];
        app.fileOpen = (p) => { opens.push(p); };
        let drop = true;
        app._fileSend = () => (drop ? false : 'req');
        app.openFilesPanel({ skipSeed: true });
        const inst = app._getFilesInstance('s1');
        inst.pendingReadPath = '/tmp/a.txt';
        app._seedFilesInstanceCwd(inst); // list frame dropped too
        // The read stays pending — a re-issue would be dropped as well.
        expect(inst.pendingReadPath).toBe('/tmp/a.txt');
        expect(opens).toEqual([]);
        drop = false;
        app._seedFilesInstanceCwd(inst); // ready point: list gets out
        expect(inst.pendingReadPath ?? null).toBe(null);
        expect(opens).toEqual(['/tmp/a.txt']);
    });

    it('_seedActiveFilesPanel only acts on the open panel of the active session', () => {
        const app = makeApp();
        app._seedActiveFilesPanel('s1'); // panel closed: no-op
        expect(app._fileListPendingPathBySession.s1 ?? null).toBe(null);
        app.openFilesPanel({ skipSeed: true });
        app.currentSessionId = 's2';
        app._seedActiveFilesPanel('s2'); // different session: no-op
        app.currentSessionId = 's1';
        let seeded = 0;
        app._seedFilesInstanceCwd = () => { seeded += 1; };
        app._seedActiveFilesPanel('s1');
        expect(seeded).toBe(1);
    });

    it('a superseded read response (another file opened) never overwrites the editor', async () => {
        const app = makeApp();
        prepEditorStubs(app);
        const cbs = {};
        app._fileSend = (msg, fn) => { cbs[msg.cwd] = fn; return 'req'; };
        app.openFilesPanel({});
        app.fileOpen('/tmp/a.txt');
        app.fileOpen('/tmp/b.txt');
        cbs['/tmp/a.txt']({ data: btoa('AAA'), env: 'UTF-8' });
        expect(document.getElementById('fileEditorContent').value).toBe('');
        cbs['/tmp/b.txt']({ data: btoa('BBB'), env: 'UTF-8' });
        expect(document.getElementById('fileEditorContent').value).toBe('BBB');
    });

    it('a live read response fills the editor (binding happy path)', async () => {
        const app = makeApp();
        prepEditorStubs(app);
        let cb;
        app._fileSend = (msg, fn) => { cb = fn; return 'req'; };
        app.openFilesPanel({});
        app.fileOpen('/tmp/a.txt');
        cb({ data: btoa('hello'), env: 'UTF-8' });
        expect(document.getElementById('fileEditorContent').value).toBe('hello');
        expect(app._fileRawContent).toBe('hello');
    });

    it('a list response for a background session lands in its own instance, never the active mirror', () => {
        const app = makeApp();
        app._fileSend = (msg, cb) => { app.pendingFileCb = cb; return 'req'; };
        app.openFilesPanel({});
        app.fileListDir('/tmp');
        app.addSession('s2');
        app.currentSessionId = 's2';
        app._activateFilesInstance('s2');
        app.pendingFileCb({ data: JSON.stringify([{ name: 'bg.txt', is_dir: false }]), cwd: '/tmp' });
        const s1 = app._getFilesInstance('s1');
        expect(s1.currentFileItems['/tmp/bg.txt']).toBeTruthy();
        expect(s1.fileManagerPath).toBe('/tmp');
        expect(s1.needsRefresh).toBe(true);
        // s2 is the active surface: its mirror/instance stay untouched.
        expect(app._currentFileItems['/tmp/bg.txt']).toBeUndefined();
        expect(app._getFilesInstance('s2').currentFileItems['/tmp/bg.txt']).toBeUndefined();
        expect(app._fileListPendingPathBySession.s1).toBeUndefined();
    });

    it('a CWD broadcast for a background session records into its instance', () => {
        const app = makeApp();
        app.addSession('s2');
        app._activateFilesInstance('s2');
        app._activateFilesInstance('s1'); // back to s1 as the active surface
        app._handleFilesCwd({ session_id: 's2', cwd: '/moved' });
        const s2 = app._getFilesInstance('s2');
        expect(s2.fileManagerPath).toBe('/moved');
        expect(s2.needsRefresh).toBe(true);
        expect(app.fileManagerPath).not.toBe('/moved');
    });

    it('narrow windows fall back to the full-page Files view', () => {
        const app = makeApp();
        const orig = window.innerWidth;
        Object.defineProperty(window, 'innerWidth', { configurable: true, value: 800 });
        try {
            expect(app._filesPanelAvailable()).toBe(false);
            expect(app.openFilesPanel({})).toBe(false);
        } finally {
            Object.defineProperty(window, 'innerWidth', { configurable: true, value: orig });
        }
    });

    it('resizing below the threshold folds an open panel away', () => {
        const app = makeApp();
        app.openFilesPanel({});
        expect(app._filesPanelOpen).toBe(true);
        const orig = window.innerWidth;
        Object.defineProperty(window, 'innerWidth', { configurable: true, value: 700 });
        try {
            window.dispatchEvent(new Event('resize'));
            expect(app._filesPanelOpen).toBe(false);
        } finally {
            Object.defineProperty(window, 'innerWidth', { configurable: true, value: orig });
        }
    });
});

describe('review round-1 source contracts', () => {
    it('navigation seq bumps at entry, before any routing branch', () => {
        const bumpAt = pathLinksSrc.indexOf('const navSeq = state._filesPathNavSeq');
        expect(bumpAt).toBeGreaterThan(-1);
        expect(bumpAt).toBeLessThan(pathLinksSrc.indexOf("if (path.endsWith('/')"));
    });

    it('closing the Files surface invalidates in-flight path probes', () => {
        expect(filesSrc).toMatch(/_deactivateFilesInstance\(\) \{[\s\S]*?_filesPathNavSeq/);
    });

    it('the panel seed is deferred until the data plane is ready (both auth paths)', () => {
        expect(terminalSrc).toContain('_seedFilesInstanceCwd(panelFiles)');
        expect(terminalSrc).toContain('this._seedActiveFilesPanel?.(sessionId)');
        expect(e2eSrc).toContain('this._seedActiveFilesPanel?.(sessionId)');
    });

    it('the disconnected overlay covers the panel', () => {
        const overlayZ = parseInt(stylesSrc.match(/\.connection-overlay \{[\s\S]*?z-index: (\d+)/)[1], 10);
        const panelZ = parseInt(stylesSrc.match(/\.files-panel \{[\s\S]*?z-index: (\d+)/)[1], 10);
        expect(panelZ).toBeLessThan(overlayZ);
    });

    it('the insert-path menu item gates on the shell directly (files.js stays standalone-loadable)', () => {
        const gateAt = filesSrc.indexOf('file-ctx-insertpath');
        const before = filesSrc.slice(gateAt - 600, gateAt);
        expect(before).toContain('this._shellInfo?.desktop_shell === true');
        expect(before).not.toContain('this._filesPanelAvailable()');
    });
});

describe('source contracts', () => {
    it('switch-view routes files to the panel on desktop shells only', () => {
        expect(appSrc).toContain("if (view === 'files' && this._filesPanelAvailable())");
        expect(appSrc).toContain('this.toggleFilesPanel()');
    });

    it('the Ctrl+Alt+F shortcut applies the same gate', () => {
        expect(shortcutsSrc).toContain("case 'switch_files':");
        expect(shortcutsSrc).toContain('this._filesPanelAvailable?.()');
    });

    it('connectTerminal mounts the panel instance before restoring the terminal view', () => {
        expect(terminalSrc).toContain('if (this._filesPanelOpen) {');
        const block = terminalSrc.slice(terminalSrc.indexOf('if (this._filesPanelOpen) {'));
        const activateAt = block.indexOf('this._activateFilesInstance(sessionId)');
        const switchAt = block.indexOf("this.switchView('terminal')");
        expect(activateAt).toBeGreaterThan(-1);
        expect(switchAt).toBeGreaterThan(activateAt);
    });

    it('navigateTerminalPath prefers the panel on desktop and binds probes to {session, nav seq}', () => {
        expect(pathLinksSrc).toContain('app._filesPanelAvailable?.()');
        expect(pathLinksSrc).toContain('app.openFilesPanel({ skipSeed: true })');
        expect(pathLinksSrc).toContain('app.openFilesPanel({ skipSeed: true, sessionId: sid })');
        expect(pathLinksSrc).toContain('app._fileSurfaceSessionId?.() || app.currentSessionId');
        expect(pathLinksSrc).toContain('state._filesPathNavSeq');
        expect(pathLinksSrc).toContain('if (currentFilesSession() !== sid || navSeq !== state._filesPathNavSeq) return;');
    });

    it('the template source is hardcoded to #filesView (a panel-first boot must not adopt the empty panel body)', () => {
        const start = filesSrc.indexOf('_ensureFilesTemplate() {');
        const end = filesSrc.indexOf('_newFilesInstanceRoot()');
        const body = filesSrc.slice(start, end);
        expect(body).toContain("document.getElementById('filesView')");
        expect(body).not.toContain('_filesActiveHost');
    });

    it('activate/deactivate detach roots regardless of host (no stranded hidden root)', () => {
        expect(filesSrc).toContain('if (current?.root?.parentNode) current.root.remove();');
        expect(filesSrc).not.toContain('parentNode === host');
    });

    it('destroying the active session closes the panel', () => {
        expect(filesSrc).toContain('if (this._filesPanelOpen) this.closeFilesPanel();');
    });

    it('the send funnel itself is back to shape-agnostic (no popup guard)', () => {
        expect(protoSrc).not.toContain('filesPopupMode');
    });

    it('popup-only surface is fully gone from omta', () => {
        expect(appSrc).not.toContain('filesPopupMode');
        expect(appSrc).not.toContain('_filesPopupCapable');
        expect(appSrc).not.toContain('_openFilesPopupWindow');
        expect(appSrc).not.toContain('_applyFilesPopupBootMode');
        expect(appSrc).toContain("params.delete('session')");
        expect(appSrc).not.toContain("params.delete('path')");
        expect(stylesSrc).not.toContain('files-popup-mode');
        expect(i18nSrc).not.toContain('files_popup_failed_toast');
    });

    it('markup, styles and i18n carry the panel with theme-light coverage', () => {
        expect(bodySrc).toContain('id="filesPanel"');
        expect(bodySrc).toContain('id="filesPanelBody"');
        expect(bodySrc).toContain('data-act="files-panel-collapse"');
        expect(bodySrc).toContain('data-act="files-panel-close"');
        expect(stylesSrc).toMatch(/\.files-panel \{/);
        expect(stylesSrc).toMatch(/body\.theme-light \.files-panel \{/);
        expect(stylesSrc).toMatch(/body\.theme-light \.files-panel-header \{/);
        expect(stylesSrc).toContain('body.agent-mode .files-panel');
        expect(i18nSrc).toContain("files_insert_path: { en: 'Insert Path…', zh: '插入路径…' }");
        expect(i18nSrc).toContain("files_panel_title: { en: 'Files', zh: '文件' }");
        // The resize grip ships with both themes.
        expect(stylesSrc).toMatch(/\.files-panel-resize-grip \{/);
        expect(stylesSrc).toMatch(/body\.theme-light \.files-panel-resize-grip::after \{/);
    });
});

describe('files panel maximize/restore', () => {
    beforeEach(() => {
        setupDom();
        localStorage.clear();
    });

    it('maximize fills the area; restore brings back the exact prior geometry', () => {
        const app = makeApp();
        app.openFilesPanel({});
        const panel = document.getElementById('filesPanel');
        // Simulate a prior drag + resize.
        panel.style.left = '40px';
        panel.style.top = '30px';
        panel.style.right = 'auto';
        panel.style.width = '500px';
        panel.style.height = '400px';

        app.toggleFilesPanelMaximize();
        expect(panel.classList.contains('maximized')).toBe(true);
        expect(panel.style.width).toBe('100%');
        expect(panel.style.height).toBe('100%');
        expect(panel.style.left).toBe('0px');
        expect(panel.style.bottom).toBe('0px');
        const btn = document.querySelector('#filesPanel [data-act="files-panel-maximize"]');
        expect(btn.getAttribute('aria-expanded')).toBe('true');
        expect(btn.getAttribute('aria-label')).toBe('Restore');

        app.toggleFilesPanelMaximize();
        expect(panel.classList.contains('maximized')).toBe(false);
        expect(panel.style.left).toBe('40px');
        expect(panel.style.top).toBe('30px');
        expect(panel.style.width).toBe('500px');
        expect(panel.style.height).toBe('400px');
        expect(btn.getAttribute('aria-label')).toBe('Maximize');
    });

    it('restore without a prior drag falls back to the CSS default anchor', () => {
        const app = makeApp();
        app.openFilesPanel({});
        const panel = document.getElementById('filesPanel');
        app.toggleFilesPanelMaximize();
        app.toggleFilesPanelMaximize();
        // Empty inline values resume the CSS default (top/right anchor).
        expect(panel.style.left).toBe('');
        expect(panel.style.width).toBe('');
    });

    it('maximize expands a collapsed panel first', () => {
        const app = makeApp();
        app.openFilesPanel({});
        const panel = document.getElementById('filesPanel');
        app.toggleFilesPanelCollapse();
        expect(panel.classList.contains('collapsed')).toBe(true);
        app.toggleFilesPanelMaximize();
        expect(panel.classList.contains('collapsed')).toBe(false);
        expect(panel.classList.contains('maximized')).toBe(true);
    });

    it('close clears the maximized state and the remembered geometry', () => {
        const app = makeApp();
        app.openFilesPanel({});
        const panel = document.getElementById('filesPanel');
        app.toggleFilesPanelMaximize();
        app.closeFilesPanel();
        expect(panel.classList.contains('maximized')).toBe(false);
        app.openFilesPanel({});
        expect(panel.classList.contains('maximized')).toBe(false);
        const btn = document.querySelector('#filesPanel [data-act="files-panel-maximize"]');
        expect(btn.getAttribute('aria-label')).toBe('Maximize');
    });

    it('markup/styles/i18n carry the maximize pair and the themed toast', () => {
        expect(bodySrc).toContain('data-act="files-panel-maximize"');
        expect(stylesSrc).toContain('.files-panel.maximized .files-panel-ico-maximize { display: none !important; }');
        expect(stylesSrc).toContain('.files-panel:not(.maximized) .files-panel-ico-restore { display: none !important; }');
        expect(i18nSrc).toContain("files_panel_maximize: { en: 'Maximize', zh: '最大化' }");
        expect(i18nSrc).toContain("files_panel_restore: { en: 'Restore', zh: '还原' }");
        // The toast colors moved from inline warm/yellow to a themed class.
        expect(stylesSrc).toContain('.omt-toast {');
        expect(stylesSrc).toContain('body.theme-light .omt-toast');
        expect(appSrc).not.toContain('color:var(--omt-warm);border:1px solid var(--omt-warm)');
    });
});

describe('files panel per-session visibility + resize', () => {
    beforeEach(() => {
        setupDom();
        localStorage.clear();
    });

    it('open flags the session; explicit close clears it', () => {
        const app = makeApp();
        app.openFilesPanel({});
        expect(app._filesPanelSessions.has('s1')).toBe(true);
        app.closeFilesPanel();
        expect(app._filesPanelSessions.has('s1')).toBe(false);
    });

    it('switching to an unflagged session hides the panel but keeps the old flag', () => {
        const app = makeApp();
        app.addSession('s2', '/home/u');
        app.openFilesPanel({}); // flagged: s1
        const panel = document.getElementById('filesPanel');
        expect(panel.style.display).toBe('flex');
        app._hideFilesPanelForSessionSwitch();
        expect(app._filesPanelOpen).toBe(false);
        expect(panel.style.display).toBe('none');
        // s1 keeps its flag — switching back must re-show the panel.
        expect(app._filesPanelSessions.has('s1')).toBe(true);
    });

    it('the session-switch branch re-shows a flagged session and skips an unflagged one', () => {
        const switchSrc = terminalSrc.slice(
            terminalSrc.indexOf('if (this._filesPanelOpen) {'),
            terminalSrc.indexOf('// Force synchronous reflow then fit'),
        );
        expect(switchSrc).toContain('this._filesPanelSessions?.has(sessionId)');
        expect(switchSrc).toContain('this._hideFilesPanelForSessionSwitch()');
        // Re-show path goes through openFilesPanel (which re-flags + mounts).
        expect(switchSrc).toContain('this.openFilesPanel()');
    });

    it('resize grip persists size in localStorage and openFilesPanel re-applies it clamped', () => {
        const app = makeApp();
        app.openFilesPanel({});
        const panel = document.getElementById('filesPanel');
        expect(panel.querySelector('.files-panel-resize-grip')).toBeTruthy();
        const area = document.getElementById('terminalArea');
        panel.getBoundingClientRect = () => ({ left: 300, top: 0, right: 740, bottom: 560, width: 440, height: 560 });
        area.getBoundingClientRect = () => ({ left: 260, top: 50, right: 1060, bottom: 650, width: 800, height: 600 });
        const grip = panel.querySelector('.files-panel-resize-grip');
        const down = new MouseEvent('pointerdown', { button: 0, clientX: 740, clientY: 560, bubbles: true });
        Object.defineProperty(down, 'pointerId', { value: 1 });
        grip.dispatchEvent(down);
        grip.dispatchEvent(new MouseEvent('pointermove', { clientX: 800, clientY: 610, bubbles: true }));
        grip.dispatchEvent(new MouseEvent('pointerup', { bubbles: true }));
        // 440+60 x 560+50, persisted
        expect(panel.style.width).toBe('500px');
        expect(panel.style.height).toBe('610px');
        expect(JSON.parse(localStorage.getItem('files_panel_size'))).toEqual({ w: 500, h: 610 });
        // Reopen re-applies the saved size, clamped to the current area.
        app.closeFilesPanel();
        area.getBoundingClientRect = () => ({ left: 0, top: 0, right: 600, bottom: 400, width: 600, height: 400 });
        app.openFilesPanel({});
        expect(panel.style.width).toBe('500px');
        expect(panel.style.height).toBe('376px'); // 400 - 24 clamp
    });

    it('collapse button label follows the state (Collapse ↔ Expand)', () => {
        const app = makeApp();
        const labels = { files_panel_collapse: 'Collapse', files_panel_expand: 'Expand' };
        app._fileT = (key) => labels[key];
        app.openFilesPanel({});
        app.toggleFilesPanelCollapse();
        const btn = document.querySelector('#filesPanel [data-act="files-panel-collapse"]');
        expect(btn.getAttribute('aria-label')).toBe('Expand');
        app.toggleFilesPanelCollapse();
        expect(btn.getAttribute('aria-label')).toBe('Collapse');
    });

    it('collapse/expand icons: CSS-driven visibility, expanded=up chevron, collapsed=down chevron', () => {
        // No inline display:none on either icon (the collapsed side used to
        // stay hidden — a blank button).
        expect(bodySrc).not.toMatch(/files-panel-ico-expand[^>]*style="display:none/);
        expect(bodySrc).toMatch(/files-panel-ico-collapse[^>]*><path d="M18 15l-6-6-6 6"/);
        expect(bodySrc).toMatch(/files-panel-ico-expand[^>]*><path d="M6 9l6 6 6-6"/);
        expect(stylesSrc).toContain('.files-panel.collapsed .files-panel-ico-collapse { display: none !important; }');
        expect(stylesSrc).toContain('.files-panel:not(.collapsed) .files-panel-ico-expand { display: none !important; }');
    });
});

describe('files list name filter', () => {
    beforeEach(() => {
        setupDom();
        localStorage.clear();
    });

    function listApp() {
        const app = makeApp();
        app.openFilesPanel({});
        document.getElementById('fileFilterInput');
        return app;
    }

    it('toolbar input exists in the markup with an i18n placeholder', () => {
        expect(bodySrc).toContain('id="fileFilterInput"');
        expect(bodySrc).toContain('data-i18n-placeholder="files_filter_placeholder"');
        // Mobile: the input collapses behind the magnifier toggle (pure CSS
        // media query; the toggle reuses the themed header-btn dialect).
        expect(bodySrc).toContain('data-act="files-filter-toggle"');
        expect(stylesSrc).toContain('.files-filter-toggle { display: none; }');
        expect(stylesSrc).toContain('flex: 1 1 100%');
        expect(stylesSrc).toMatch(/\.files-filter-open \{\s*flex-wrap: wrap;/);
        expect(i18nSrc).toContain("files_filter_placeholder: { en: 'Filter by name…', zh: '按名称过滤…' }");
        expect(i18nSrc).toContain("files_filter_empty: { en: 'No files match the filter', zh: '没有文件匹配过滤条件' }");
    });

    it('typing filters the current listing without a new round-trip', () => {
        const app = listApp();
        const sends = [];
        app._fileSend = (msg) => { sends.push(msg); return 'req'; };
        app._renderFileList([
            { name: 'alpha.txt', is_dir: false, size: 1 },
            { name: 'beta.log', is_dir: false, size: 2 },
            { name: 'subdir', is_dir: true, size: 0 },
        ], '/tmp');
        expect(document.getElementById('fileList').textContent).toContain('alpha.txt');
        const input = document.getElementById('fileFilterInput');
        input.value = 'ALP'; // case-insensitive substring
        input.dispatchEvent(new Event('input', { bubbles: true }));
        const text = document.getElementById('fileList').textContent;
        expect(text).toContain('alpha.txt');
        expect(text).not.toContain('beta.log');
        expect(sends).toEqual([]); // pure client-side re-render
    });

    it('no match shows the filter-empty message; clearing restores the list', () => {
        const app = listApp();
        app._renderFileList([{ name: 'alpha.txt', is_dir: false, size: 1 }], '/tmp');
        const input = document.getElementById('fileFilterInput');
        input.value = 'zzz';
        input.dispatchEvent(new Event('input', { bubbles: true }));
        expect(document.getElementById('fileList').textContent).toContain('No files match');
        input.value = '';
        input.dispatchEvent(new Event('input', { bubbles: true }));
        expect(document.getElementById('fileList').textContent).toContain('alpha.txt');
    });

    it('navigation clears the filter; a same-path refresh keeps it', () => {
        const app = listApp();
        app._fileSend = () => 'req';
        app.fileManagerPath = '/tmp';
        app._renderFileList([{ name: 'alpha.txt', is_dir: false, size: 1 }], '/tmp'); // binds the listener
        const input = document.getElementById('fileFilterInput');
        input.value = 'alp';
        input.dispatchEvent(new Event('input', { bubbles: true }));
        expect(app._filesFilterText).toBe('alp');
        app.fileListDir('/tmp'); // same path — refresh keeps the filter
        expect(app._filesFilterText).toBe('alp');
        app.fileListDir('/var'); // navigation clears it
        expect(app._filesFilterText).toBe('');
        expect(input.value).toBe('');
    });

    it('the filter binds per session instance — a later session’s input filters too', () => {
        const app = makeApp();
        app.openFilesPanel({});
        // Second session → fresh template clone with its own #fileFilterInput;
        // the old global one-time bind never reached it (the reported bug).
        app.addSession('s2');
        app.currentSessionId = 's2';
        app._activateFilesInstance('s2');
        app._renderFileList([{ name: 'beta.log', is_dir: false, size: 1 }], '/tmp');
        const s2input = app._getFilesInstance('s2').root.querySelector('#fileFilterInput');
        expect(s2input).toBeTruthy();
        s2input.value = 'beta';
        s2input.dispatchEvent(new Event('input', { bubbles: true }));
        const text = document.getElementById('fileList').textContent;
        expect(text).toContain('beta.log');
        expect(app._filesFilterText).toBe('beta');
        // Re-activating s1 restores its own query; s2 keeps its filter.
        app.currentSessionId = 's1';
        app._activateFilesInstance('s1');
        const s1input = app._getFilesInstance('s1').root.querySelector('#fileFilterInput');
        expect(s1input.value).toBe('');
        expect(app._filesFilterText).toBe('');
        app.currentSessionId = 's2';
        app._activateFilesInstance('s2');
        expect(s2input.value).toBe('beta');
        expect(app._filesFilterText).toBe('beta');
    });

    it('mobile magnifier toggle opens the filter bar; closing (or Escape) clears the filter', () => {
        const app = listApp();
        app._renderFileList([{ name: 'alpha.txt', is_dir: false, size: 1 }], '/tmp');
        const toggle = document.getElementById('filesFilterToggle');
        const bar = document.getElementById('fileToolbar');
        const input = document.getElementById('fileFilterInput');

        app.toggleFilesFilterBar(toggle);
        expect(bar.classList.contains('files-filter-open')).toBe(true);
        expect(toggle.getAttribute('aria-expanded')).toBe('true');

        input.value = 'zzz';
        input.dispatchEvent(new Event('input', { bubbles: true }));
        expect(document.getElementById('fileList').textContent).toContain('No files match');

        // Closing empties the query — no invisible filter left narrowing the list.
        app.toggleFilesFilterBar(toggle);
        expect(bar.classList.contains('files-filter-open')).toBe(false);
        expect(toggle.getAttribute('aria-expanded')).toBe('false');
        expect(app._filesFilterText).toBe('');
        expect(document.getElementById('fileList').textContent).toContain('alpha.txt');

        // Escape collapses an open bar too.
        app.toggleFilesFilterBar(toggle);
        input.value = 'alp';
        input.dispatchEvent(new Event('input', { bubbles: true }));
        input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
        expect(bar.classList.contains('files-filter-open')).toBe(false);
        expect(app._filesFilterText).toBe('');
    });
});
