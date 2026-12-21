// @vitest-environment jsdom
import { describe, it, expect, beforeEach, vi } from 'vitest';
import { readSource } from './helpers/source.js';
import { SignedMetaCache } from '../signed_meta_cache.js';

const sessionsSource = readSource('js/sessions.js');
const terminalSource = readSource('js/terminal.js');
const stylesSource = readSource('styles.css');
const appSource = readSource('js/app.js');
const setSessionLabelSource = appSource.match(/^    setSessionLabel\(text\) \{[\s\S]*?^    \}/m)[0];

function setupDom() {
    document.body.innerHTML = `
        <div id="sessionList"></div>
        <div id="terminal"></div>
        <div id="terminalPlaceholder"></div>
        <div id="disconnectedOverlay"></div>
        <span id="sessionLabel"></span>
        <span id="sessionLabelMobile"></span>
        <span id="menuSessionLabel"></span>
    `;
    document.title = 'before';
}

function loadApp() {
    globalThis.window = globalThis;
    globalThis.WebSocket = { OPEN: 1 };
    const src = `
        class Harness {
            isNarrowViewport() { return false; }

            constructor() {
                this._setMenuAnchor = () => {}; this._clearMenuAnchor = () => {};
                this.sessions = [{
                    id: 'sess-1',
                    name: 'build shell',
                    device_name: 'Alpha',
                    group_name: '',
                    cmd: 'bash',
                    cwd: '/work',
                    pid: 123,
                    status: 'running',
                }];
                this.devices = [];
                this.currentSessionId = null;
                this.terminals = {};
                this.term = null;
                this.fitAddon = null;
                this.connected = false;
                this.sidebarCollapsed = true;
                this.isMobile = false;
                this._showAttachedOnlySessions = false;
                this._frozen = false;
                this._frozenBuffer = [];
                this._activeTab = 'sessions';
                this._currentFileItems = {};
                this.fileManagerPath = '/';
                this.fileManagerEditing = null;
                this._fileViewMode = 'view';
                this._fileRawContent = null;
            }
            escHtml(s) { return String(s).replace(/[&<>\"']/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '\"': '&quot;', \"'\": '&#39;' }[c])); }
            escAttr(s) { return this.escHtml(s); }
            jsArg(v) { return JSON.stringify(v); }
            setConnected(v) { this.connected = v; }
            ${setSessionLabelSource}
            _loadGroupOrder() { return []; }
            _loadSessionOrder() { return []; }
            _syncAttachedOnlyButton() {}
            _setupDragDrop() {}
            _setupTouchDragDrop() {}
            _deactivateFilesInstance() {}
            _updateFreezeUI() {}
            _updateAutoScrollIndicator() {}
            _showE2eFailureOverlay() {}
            _updateInputboxVisibility() {}
            _shouldShowSessionLoading() { return false; }
            _beginSessionLoading() {}
            _resetSessionLoading() {}
            _getFilesInstance() { return null; }
            switchView(view) { this._activeTab = view; }
            _requestTerminalFit() {}
            _hideOverlay() {}
            _syncSessionLoadingVisibility() {}
            sendResize() {}
            _emitCdpEvent() {}
            _openSessionWS() {}
            _getOrCreateTerminal(sessionId) {
                if (!this.terminals[sessionId]) {
                    const el = document.createElement('div');
                    el.style.display = 'none';
                    this.terminals[sessionId] = {
                        ws: { readyState: WebSocket.OPEN },
                        wsConfirmed: true,
                        el,
                        term: { cols: 80, rows: 24, focus() {} },
                        fitAddon: {},
                    };
                }
                return this.terminals[sessionId];
            }
            ${sessionsSource}
            ${terminalSource}
        }
        return new Harness();
    `;
    const app = new Function(src)();
    app.setConnected = (value) => {
        app.connected = value;
    };
    app.sendResize = () => {};
    app._sendResize = () => {};
    app._getOrCreateTerminal = (sessionId) => {
        if (!app.terminals[sessionId]) {
            const el = document.createElement('div');
            el.style.display = 'none';
            app.terminals[sessionId] = {
                ws: { readyState: WebSocket.OPEN },
                wsConfirmed: true,
                el,
                term: { cols: 80, rows: 24, focus() {} },
                fitAddon: {},
            };
        }
        return app.terminals[sessionId];
    };
    return app;
}

describe('session display names', () => {
    beforeEach(() => {
        setupDom();
    });

    it('renders the stored base name with the current device name in the session list', () => {
        const app = loadApp();

        app.renderSessionList();

        expect(document.getElementById('sessionList').textContent).toContain('build shell [Alpha]');
    });

    it('uses the derived display name for the active session header and browser title', () => {
        const app = loadApp();

        app.connectTerminal('sess-1');

        expect(document.getElementById('sessionLabel').textContent).toBe('build shell [Alpha]');
        expect(document.getElementById('sessionLabelMobile').textContent).toBe('build shell [Alpha]');
        expect(document.getElementById('menuSessionLabel').textContent).toBe('build shell [Alpha]');
        expect(document.title).toBe('build shell [Alpha]');
    });

    it('keeps the split layout as the title when the active session label refreshes', () => {
        const app = loadApp();
        app.currentSessionId = 'sess-1';
        app._splitView = { name: 'Ops' };

        app._syncCurrentSessionDisplayName();

        expect(document.getElementById('sessionLabel').textContent).toBe('build shell [Alpha]');
        expect(document.title).toBe('Ops');

        app._splitView = null;
        app.setSessionLabel('');
        expect(document.title).toBe('before');
    });

    it('prefers the signed session name and marks an unverified one with a ❔ badge (R13d)', () => {
        const app = loadApp();
        app._signedMetaCache = new SignedMetaCache();
        app._signedMetaCache.seedRecord({
            scope: 'session',
            scope_id: 'sess-1',
            field: 'name',
            value: 'phished name',
            rev: 2,
            signer_fp: 'SHA256:alpha',
            state: 'unverified',
            reason: 'no_tofu',
        });

        app.renderSessionList();

        // Signed value wins over the plain name, badge flags it unverified.
        expect(document.getElementById('sessionList').textContent).toContain('phished name');
        const badge = document.querySelector('.session-name-unverified');
        expect(badge).not.toBeNull();
        expect(badge.textContent).toBe(''); // icon-only badge (svg child, no text glyph)
        expect(badge.querySelector('svg.unverified-badge-icon')).not.toBeNull();
        expect(badge.getAttribute('data-act')).toBe('session-unverified-info');
        expect(badge.getAttribute('title')).toContain("has not yet confirmed this machine's public key");
        // Header/title stay plain text (no markup), using the same base name.
        app.connectTerminal('sess-1');
        expect(document.getElementById('sessionLabel').textContent).toBe('phished name [Alpha]');
    });

    it('shows no badge when the signed session name is verified or absent', () => {
        const app = loadApp();
        app._signedMetaCache = new SignedMetaCache();
        app._signedMetaCache.seedRecord({
            scope: 'session',
            scope_id: 'sess-1',
            field: 'name',
            value: 'build shell',
            rev: 3,
            signer_fp: 'SHA256:alpha',
            state: 'verified',
        });

        app.renderSessionList();
        expect(document.querySelector('.session-name-unverified')).toBeNull();
        expect(document.getElementById('sessionList').textContent).toContain('build shell [Alpha]');

        // No record at all → plain name, no badge.
        app._signedMetaCache = null;
        app.renderSessionList();
        expect(document.querySelector('.session-name-unverified')).toBeNull();
        expect(document.getElementById('sessionList').textContent).toContain('build shell [Alpha]');
    });

    it('styles the unverified session-name badge theme-aware (R13d)', () => {
        expect(stylesSource).toMatch(/\.session-name-unverified\s*\{/);
        expect(stylesSource).toMatch(/body\.theme-light \.session-name-unverified\s*\{/);
    });
});
