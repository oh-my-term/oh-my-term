// @vitest-environment jsdom
import { describe, it, expect, beforeEach, vi } from 'vitest';
import { readFileSync } from 'fs';
import { join, dirname } from 'path';
import { fileURLToPath } from 'url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const JS_DIR = join(__dirname, '..', '..');

function loadMixinClass(filename) {
    const src = readFileSync(join(JS_DIR, filename), 'utf-8');
    return new Function(`return class Mixin {\n${src}\n};`)();
}

function loadAppClass() {
    const appSrc = readFileSync(join(JS_DIR, 'app.js'), 'utf-8');
    // Extract only the prototype methods we need from TerminalApp cleanly via
    // a lightweight class wrapper around the method bodies in app.js/sidebar.js/terminal.js.
    const sidebarSrc = readFileSync(join(JS_DIR, 'sidebar.js'), 'utf-8');
    const terminalSrc = readFileSync(join(JS_DIR, 'terminal.js'), 'utf-8');
    const pageSrc = readFileSync(join(JS_DIR, 'page_sessions.js'), 'utf-8');
    return {
        appSrc,
        SidebarMixin: new Function(`return class SidebarMixin {\n${sidebarSrc}\n};`)(),
        TerminalMixin: new Function(`return class TerminalMixin {\n${terminalSrc}\n};`)(),
        PageMixin: new Function(`return class PageMixin {\n${pageSrc}\n};`)(),
    };
}

function extractMethod(src, methodName) {
    const start = src.indexOf(`    ${methodName}(`);
    if (start === -1) throw new Error(`method ${methodName} not found`);
    let parenDepth = 0;
    let bodyStart = -1;
    for (let i = src.indexOf('(', start); i < src.length; i += 1) {
        const ch = src[i];
        if (ch === '(') parenDepth += 1;
        else if (ch === ')') {
            parenDepth -= 1;
            if (parenDepth === 0) {
                bodyStart = src.indexOf('{', i);
                break;
            }
        }
    }
    if (bodyStart === -1) throw new Error(`method body for ${methodName} not found`);
    let depth = 0;
    for (let i = bodyStart; i < src.length; i += 1) {
        const ch = src[i];
        if (ch === '{') depth += 1;
        else if (ch === '}') {
            depth -= 1;
            if (depth === 0) {
                return src.slice(start, i + 1);
            }
        }
    }
    throw new Error(`unclosed method ${methodName}`);
}

describe('Mobile Page Session UX, keyboard hiding, and occlusion', () => {
    const { appSrc, SidebarMixin, TerminalMixin, PageMixin } = loadAppClass();
    const AppMethods = new Function(
        `return class AppMethods {\n${extractMethod(appSrc, '_updateSoftKeyboardVisibility')}\n${extractMethod(appSrc, '_syncMobileLandscapeHeader')}\n};`
    )();

    beforeEach(() => {
        localStorage.clear();
        sessionStorage.clear();
        document.body.className = '';
        document.body.innerHTML = `
            <div id="header">
                <span id="sessionLabel"></span>
                <span id="sessionLabelMobile"></span>
                <div id="headerControls">
                    <div id="desktopChordShortcuts"></div>
                    <button id="freezeBtn"></button>
                    <button id="desktopNavBtn"></button>
                    <button id="viewTabTerminal">
                        <span class="view-tab-icon-term"></span>
                        <span class="view-tab-icon-agent"></span>
                        <span class="view-tab-label"></span>
                    </button>
                    <button id="viewTabSubTerm"></button>
                    <button id="viewTabFiles"></button>
                </div>
            </div>
            <div id="terminalView" style="display:flex">
                <div id="terminalArea"><div id="terminal"></div></div>
            </div>
            <div id="settingsView" style="display:none"></div>
            <div id="helpView" style="display:none"></div>
            <div id="loginView" style="display:none"></div>
            <div id="filesView" style="display:none"></div>
            <div id="softKeyboard" style="display:block"></div>
            <div id="frozenBadge" style="display:none"></div>
        `;
    });

    it('hides terminal soft keyboard and terminal-only header buttons when a Page Session is active on mobile', () => {
        const app = new AppMethods();
        app.isMobile = true;
        app._hasTauriHost = true;
        app._shellInfo = { mobile_shell: true, desktop_shell: false, page_sessions: true, soft_keyboard_capable: true };
        app.isNarrowViewport = () => true;
        app._syncTerminalAreaGeometry = vi.fn();
        app._syncNormalWorkspaceTabs = vi.fn();
        app._clampSessionLabelMobile = vi.fn();
        app._isAcpSession = () => false;
        app._isPageSession = (sid) => sid === 'page_mobile_1';
        app.terminals = {
            page_mobile_1: { isPage: true, hasConnected: true },
            pty_1: { isPage: false, isAcp: false, hasConnected: true },
        };

        window.__omtShellBridge = { softKeyboardCapable: () => true };

        // Active Page Session -> soft keyboard & terminal-only buttons hidden.
        app.currentSessionId = 'page_mobile_1';
        app._updateSoftKeyboardVisibility();

        expect(document.getElementById('softKeyboard').style.display).toBe('none');
        expect(document.getElementById('freezeBtn').hidden).toBe(true);
        expect(document.getElementById('desktopNavBtn').hidden).toBe(true);
        expect(document.getElementById('viewTabFiles').hidden).toBe(true);
        expect(document.getElementById('viewTabTerminal').hidden).toBe(true);

        // Inputbox is also disabled for Page Sessions.
        expect(TerminalMixin.prototype._inputboxAvailable.call(app, 'page_mobile_1')).toBe(false);
        expect(TerminalMixin.prototype._inputboxAvailable.call(app, 'pty_1')).toBe(true);

        // Sidebar _updateFreezeUI keeps freezeBtn and frozenBadge hidden on Page Sessions.
        app._frozen = true;
        app._syncFreezeButton = vi.fn();
        app._syncNavDropdown = vi.fn();
        SidebarMixin.prototype._updateFreezeUI.call(app);
        expect(document.getElementById('freezeBtn').hidden).toBe(true);
        expect(document.getElementById('frozenBadge').style.display).toBe('none');

        // Switching to a PTY session restores soft keyboard & buttons.
        app.currentSessionId = 'pty_1';
        app._updateSoftKeyboardVisibility();
        expect(document.getElementById('softKeyboard').style.display).toBe('block');
        expect(document.getElementById('freezeBtn').hidden).toBe(false);
        expect(document.getElementById('desktopNavBtn').hidden).toBe(false);
        expect(document.getElementById('viewTabFiles').hidden).toBe(false);
    });

    it('treats mobile drawer, fullscreen Osan, settings, and modal overlays as immediate viewport occlusion', () => {
        const app = new PageMixin();
        app._shellInfo = { mobile_shell: true, desktop_shell: false, page_sessions: true };

        const vp = document.createElement('div');
        vp.getBoundingClientRect = () => ({ left: 0, top: 80, width: 390, height: 600, right: 390, bottom: 680 });
        document.getElementById('terminal').appendChild(vp);
        document.elementFromPoint = () => vp;

        expect(app._isPageViewportOccluded(vp)).toBe(false);

        document.body.classList.add('mobile-sidebar-open');
        expect(app._isPageViewportOccluded(vp)).toBe(true);
        document.body.classList.remove('mobile-sidebar-open');

        document.body.classList.add('agent-mode');
        expect(app._isPageViewportOccluded(vp)).toBe(true);
        document.body.classList.remove('agent-mode');

        document.getElementById('settingsView').style.display = 'flex';
        expect(app._isPageViewportOccluded(vp)).toBe(true);
        document.getElementById('settingsView').style.display = 'none';

        const modal = document.createElement('div');
        modal.className = 'modal-overlay';
        modal.style.display = 'flex';
        document.body.appendChild(modal);
        expect(app._isPageViewportOccluded(vp)).toBe(true);
        modal.remove();

        expect(app._isPageViewportOccluded(vp)).toBe(false);
    });

    it('hides popout button and never falls back to standalone window on mobile_shell', async () => {
        const app = new PageMixin();
        app._shellInfo = { mobile_shell: true, desktop_shell: false, page_sessions: true };
        app._pageT = (k) => k;
        app.terminals = {};
        app.sessions = [];
        app._pageNativeOpen = new Set();
        app._pageLastBounds = new Map();
        app._pageSessionsById = new Map();
        app.renderSessionList = vi.fn();
        app._syncPageRowInSessions = vi.fn();
        app._upsertLocalPageSession = vi.fn();
        app._openPageStandaloneWindow = vi.fn(async () => ({ ok: true, display_mode: 'standalone_window' }));
        app._syncPageSessionsBounds = vi.fn(async () => {});
        app._schedulePageBoundsSync = vi.fn();
        app.switchAgentView = vi.fn();
        app.connectTerminal = vi.fn((sid) => {
            app.currentSessionId = sid;
            app._createPageTerminalEntry(sid);
        });

        const sid = 'page_mobile_gemini';
        app._pageSessionsById.set(sid, {
            id: sid,
            name: 'Gemini',
            url: 'https://gemini.google.com/app',
            preset: 'gemini',
            yolo: false,
            state: 'idle',
            background: false,
        });

        document.body.classList.add('agent-mode');
        const res = await app.showPageSession(sid, { openInSplit: false, focus: true });

        expect(app.switchAgentView).toHaveBeenCalledWith(false);
        expect(app._openPageStandaloneWindow).not.toHaveBeenCalled();
        expect(res.ok).toBe(true);
        expect(res.display_mode).toBe('terminal_pane');

        const entry = app.terminals[sid];
        expect(entry).toBeTruthy();
        expect(entry.pageView.popoutBtn.hidden).toBe(true);
    });

    it('keeps ACP composer touch-scrollable and scrolls caret into view after pasting long text + typing', () => {
        const css = readFileSync(join(JS_DIR, '..', 'styles.css'), 'utf-8');
        const composerBlock = css.match(/\n\.acp-composer\s*\{[^}]*\}/)?.[0] || '';
        const composerBoxBlock = css.match(/\n\.acp-composer-box\s*\{[^}]*\}/)?.[0] || '';
        const editorBlock = css.match(/\n\.acp-composer-editor\s*\{[^}]*\}/)?.[0] || '';
        const inputBlock = css.match(/\n\.acp-composer-input\s*\{[^}]*\}/)?.[0] || '';
        const footerBlock = css.match(/\n\.acp-composer-footer\s*\{[^}]*\}/)?.[0] || '';

        // Ancestor `.acp-composer` must allow `pan-y` so Chromium's touch-action
        // intersection never zeroes out vertical scrolling on `.acp-composer-input`.
        expect(composerBlock).toMatch(/touch-action:\s*pan-y/);
        expect(composerBlock).not.toMatch(/touch-action:\s*none/);
        // `.acp-composer-box` must NOT clip upward-opening footer popovers
        // (`.acp-model-ctx-popover`, `.acp-attach-menu`, `.acp-mode-menu`).
        expect(composerBoxBlock).not.toMatch(/overflow(?:-[xy])?:\s*(?:hidden|auto|scroll|clip)/);
        expect(editorBlock).toMatch(/overflow:\s*hidden/);
        expect(editorBlock).not.toMatch(/overflow-y:\s*auto/);
        expect(inputBlock).toMatch(/flex:\s*0 1 auto/);
        expect(inputBlock).toMatch(/touch-action:\s*pan-y/);
        expect(footerBlock).toMatch(/touch-action:\s*none/);

        // Simulate pasting long text into an empty textarea (clientHeight=36,
        // scrollHeight jumps to 480, prevScrollTop=0 -> atBottom was false)
        // followed by a blank line + typing at the end.
        const acpSrc = readFileSync(join(JS_DIR, 'acp_view.js'), 'utf-8');
        const AutoResizeHarness = new Function(
            `return class AutoResizeHarness {\n${extractMethod(acpSrc, '_autoResizeTextarea')}\n${extractMethod(acpSrc, '_scrollTextareaCaretIntoView')}\n};`
        )();
        const view = new AutoResizeHarness();
        const ta = document.createElement('textarea');
        document.body.appendChild(ta);
        ta.value = 'line\n'.repeat(25) + '\ntyped after blank line';
        ta.selectionStart = ta.selectionEnd = ta.value.length;
        Object.defineProperty(ta, 'clientHeight', { configurable: true, value: 36 });
        Object.defineProperty(ta, 'scrollHeight', { configurable: true, value: 480 });
        ta.getBoundingClientRect = () => ({ width: 340, height: 36 });
        ta.scrollTop = 0;
        view.textarea = ta;
        view.composerFullscreen = false;

        view._autoResizeTextarea({ keepCaretVisible: true });
        expect(ta.scrollTop).toBe(480);
    });

    it('ignores split-pane corner resize grip in occlusion check while hiding native webview for overlapping floating popovers', () => {
        const app = new PageMixin();
        app._shellInfo = { desktop_shell: true, mobile_shell: false, page_sessions: true };

        const pane = document.createElement('div');
        pane.className = 'split-pane';
        const vp = document.createElement('div');
        vp.className = 'page-session-viewport';
        vp.getBoundingClientRect = () => ({ left: 20, top: 80, width: 600, height: 500, right: 620, bottom: 580 });
        const resizeBtn = document.createElement('button');
        resizeBtn.className = 'split-pane-resize';
        const resizeMark = document.createElement('span');
        resizeMark.className = 'split-pane-resize-mark';
        resizeBtn.appendChild(resizeMark);
        pane.append(vp, resizeBtn);
        document.getElementById('terminal').appendChild(pane);

        // Simulate bottom-right probe point landing on `.split-pane-resize-mark`
        document.elementFromPoint = (x, y) => (x > 590 && y > 550 ? resizeMark : vp);
        expect(app._isPageViewportOccluded(vp)).toBe(false);

        // Floating page info popover overlapping viewport must hide native webview
        const popover = document.createElement('div');
        popover.className = 'page-info-popover';
        popover.getBoundingClientRect = () => ({ left: 28, top: 90, width: 320, height: 180, right: 348, bottom: 270 });
        document.body.appendChild(popover);
        expect(app._isPageViewportOccluded(vp)).toBe(true);

        popover.hidden = true;
        expect(app._isPageViewportOccluded(vp)).toBe(false);
        popover.remove();

        // Session context menu (#contextMenu) overlapping viewport must also occlude
        const ctxMenu = document.createElement('div');
        ctxMenu.id = 'contextMenu';
        ctxMenu.style.display = 'block';
        ctxMenu.getBoundingClientRect = () => ({ left: 160, top: 60, width: 180, height: 140, right: 340, bottom: 200 });
        document.body.appendChild(ctxMenu);
        expect(app._isPageViewportOccluded(vp)).toBe(true);
        ctxMenu.style.display = 'none';
        expect(app._isPageViewportOccluded(vp)).toBe(false);
        ctxMenu.remove();

        // Floating New Page Session window (.page-create-window) overlapping viewport must occlude
        const createWin = document.createElement('section');
        createWin.className = 'page-create-window';
        createWin.getBoundingClientRect = () => ({ left: 400, top: 120, width: 420, height: 360, right: 820, bottom: 480 });
        document.body.appendChild(createWin);
        expect(app._isPageViewportOccluded(vp)).toBe(true);
        // Moving the floating window completely outside viewport restores live webview
        createWin.getBoundingClientRect = () => ({ left: 700, top: 120, width: 420, height: 360, right: 1120, bottom: 480 });
        expect(app._isPageViewportOccluded(vp)).toBe(false);
        createWin.remove();
    });

    it('captures and shows live backdrop image before hiding native webview behind a popup, then clears on restore', async () => {
        const app = new PageMixin();
        app._shellInfo = { desktop_shell: true, mobile_shell: false, page_sessions: true };
        app._pageSessionsSupported = () => true;
        app._schedulePageBoundsSync = () => {};
        app._pageT = (k) => k;
        app.terminals = {};
        app.sessions = [];
        app._pageNativeOpen = new Set(['page_snap_1']);
        app._pageLastBounds = new Map([['page_snap_1', { x: 20, y: 80, width: 600, height: 500, visible: true, standalone: false, focus: false }]]);
        app._pageSessionsById = new Map([['page_snap_1', {
            id: 'page_snap_1',
            name: 'Gemini',
            url: 'https://gemini.google.com/app',
            preset: 'gemini',
            yolo: false,
            state: 'idle',
            background: false,
        }]]);

        const entry = app._createPageTerminalEntry('page_snap_1');
        const vp = entry.pageView.viewport;
        vp.getBoundingClientRect = () => ({ left: 20, top: 80, width: 600, height: 500, right: 620, bottom: 580 });
        document.elementFromPoint = () => vp;

        const order = [];
        app._pageInvoke = vi.fn(async (cmd, args) => {
            order.push(cmd === 'page_session_set_bounds' ? `bounds:${args.bounds.visible}` : cmd);
            if (cmd === 'page_session_capture_backdrop') return 'data:image/jpeg;base64,AAAA';
            return { ok: true };
        });

        // Open floating info popover over viewport -> captures backdrop BEFORE hiding native webview
        const popover = entry.pageView.infoPopover;
        popover.getBoundingClientRect = () => ({ left: 24, top: 88, width: 320, height: 180, right: 344, bottom: 268 });
        entry.pageView.infoBtn.click();
        await app._syncPageSessionsBounds();

        expect(order).toEqual(['page_session_capture_backdrop', 'bounds:false']);
        expect(entry.pageView.backdropImg.hidden).toBe(false);
        expect(entry.pageView.backdropImg.src).toContain('data:image/jpeg;base64,AAAA');

        // Close popover -> restores live native webview and hides backdrop
        entry.pageView.infoBtn.click();
        await app._syncPageSessionsBounds();
        expect(order).toEqual(['page_session_capture_backdrop', 'bounds:false', 'bounds:true']);
        expect(entry.pageView.backdropImg.hidden).toBe(true);
    });

    it('opens standalone Page Session in dedicated desktop window with control bar and applies font zoom with CSS fallback', async () => {
        const app = new PageMixin();
        app._shellInfo = { desktop_shell: true, mobile_shell: false, page_sessions: true };
        app._pageT = (k) => k;
        app.terminals = {};
        app.sessions = [];
        app._pageNativeOpen = new Set(['page_pop_1']);
        app._pageLastBounds = new Map();
        app._pageSessionsById = new Map([['page_pop_1', {
            id: 'page_pop_1',
            name: 'Gemini',
            url: 'https://gemini.google.com/app',
            preset: 'gemini',
            yolo: false,
            state: 'idle',
            background: false,
        }]]);
        app.renderSessionList = vi.fn();
        app._renderSplitChrome = vi.fn();
        app._syncPageRowInSessions = vi.fn();
        app._upsertLocalPageSession = vi.fn();
        app._splitViewForSession = vi.fn(() => true);
        app._splitRemovePane = vi.fn();
        const invoked = [];
        app._pageInvoke = vi.fn(async (cmd, args) => {
            invoked.push({ cmd, args });
            if (cmd === 'page_session_set_zoom') throw new Error('unknown command');
            return { ok: true };
        });
        app._pageRunAction = vi.fn(async (sid, action, payload) => {
            invoked.push({ cmd: 'action:' + action, sid, payload });
            return { ok: true };
        });

        const desktopInvoke = vi.fn(async (cmd, args) => {
            invoked.push({ cmd, args });
            return null;
        });
        const prevBridge = window.__omtShellBridge;
        window.__omtShellBridge = { invokeCommand: () => desktopInvoke };
        try {
            const res = await app.showPageSession('page_pop_1', { forceStandalone: true, focus: true });
            expect(res.ok).toBe(true);
            expect(res.display_mode).toBe('standalone_window');
            expect(app._splitRemovePane).toHaveBeenCalledWith('page_pop_1');
            expect(invoked.some((c) => c.cmd === 'page_session_close' && c.args.pageId === 'page_pop_1')).toBe(true);
            expect(invoked.some((c) => c.cmd === 'open_terminal_window' && c.args.sessionId === 'page_pop_1')).toBe(true);

            // Font zoom tries native `page_session_set_zoom`, then falls back to CSS zoom eval on older shells.
            app._pageNativeOpen.add('page_pop_1');
            const zoom = await app._applyPageSessionFontSize('page_pop_1', 18);
            expect(zoom).toBeCloseTo(18 / 14, 2);
            expect(invoked.some((c) => c.cmd === 'page_session_set_zoom')).toBe(true);
            expect(invoked.some((c) => c.cmd === 'action:eval' && c.payload?.code?.includes('style.zoom'))).toBe(true);
        } finally {
            window.__omtShellBridge = prevBridge;
        }
    });

    it('renders dedicated Pages tab with group create/rename/delete/collapse/move and filters page sessions out of Sessions tab', async () => {
        document.body.innerHTML = `
            <div id="sidebar">
                <div id="sidebarHeader">
                    <button id="tabSessions" class="header-btn tab-active"></button>
                    <button id="tabPages" class="header-btn"></button>
                    <button id="tabDevices" class="header-btn"></button>
                    <button id="tabPeers" class="header-btn" style="display:none"></button>
                </div>
                <div id="sessionsPanel"><div id="sessionList"></div></div>
                <div id="pagesPanel" style="display:none">
                    <input id="pageSearchInput" value="">
                    <button id="pageSearchClear" hidden></button>
                    <div id="pageList"></div>
                </div>
                <div id="devicesPanel" style="display:none"><div id="deviceList"></div></div>
                <div id="peersPanel" style="display:none"></div>
            </div>
            <div id="contextMenu"></div>
            <div id="moveGroupMenu"></div>
            <div id="groupContextMenu"></div>
        `;
        localStorage.removeItem('omt_page_sessions_v1');
        localStorage.removeItem('omt_page_groups_v1');

        const SidebarMixin = loadMixinClass('sidebar.js');
        const SessionsMixin = loadMixinClass('sessions.js');
        const app = new PageMixin();
        app.switchTab = SidebarMixin.prototype.switchTab;
        app._syncNormalWorkspaceTabs = () => {};
        app._emitCdpEvent = () => {};
        app.fetchAllDevices = () => {};
        app.openPeersTab = () => {};
        app._filterSessionRows = SessionsMixin.prototype._filterSessionRows;
        app._pageT = (k) => k;
        app._shellInfo = { desktop_shell: true, page_sessions: false };
        app.terminals = {};
        app.sessions = [{ id: 'dev1~term1', name: 'Shell', session_kind: 'terminal', device_id: 'dev1' }];
        app._initPageSessions();

        // Create page sessions across groups + an empty custom group
        app._ensurePageGroupExists('Work');
        const p1 = await app.createPageSession({ url: 'https://gemini.google.com/app', name: 'Gemini', group_name: 'Work', open: false });
        const p2 = await app.createPageSession({ url: 'https://chatgpt.com', name: 'ChatGPT', group_name: '', open: false });

        // Sessions tab filter must exclude local page sessions while keeping remote sessions
        const sessionsTabRows = app._filterSessionRows(false, null);
        expect(sessionsTabRows.map(s => s.id)).toEqual(['dev1~term1']);

        // Switching to Pages tab displays #pagesPanel and renders both Work and Default groups
        app.switchTab('pages');
        expect(document.getElementById('pagesPanel').style.display).toBe('flex');
        expect(document.getElementById('sessionsPanel').style.display).toBe('none');
        expect(document.getElementById('tabPages').classList.contains('tab-active')).toBe(true);

        const headers = Array.from(document.querySelectorAll('#pageList .page-group-header')).map(h => h.dataset.pageGroup);
        expect(headers).toEqual(['Work', '']);
        expect(document.querySelectorAll('#pageList .session-item').length).toBe(2);

        // Move p2 into Work, rename Work -> AI, then delete AI -> both return to Default
        expect(app._movePageSessionToGroup(p2.id, 'Work')).toBe(true);
        expect(app._getPageSessionRec(p2.id).group_name).toBe('Work');

        expect(app._renamePageGroup('Work', 'AI')).toBe(true);
        expect(app._getPageSessionRec(p1.id).group_name).toBe('AI');
        expect(app._getPageSessionRec(p2.id).group_name).toBe('AI');

        // Collapse AI group hides its rows
        app._togglePageGroupCollapse('AI');
        expect(document.querySelectorAll('#pageList .session-item').length).toBe(0);
        app._togglePageGroupCollapse('AI');
        expect(document.querySelectorAll('#pageList .session-item').length).toBe(2);

        // Delete AI group moves pages back to Default ('') without deleting pages
        expect(app._deletePageGroup('AI')).toBe(true);
        expect(app._getPageSessionRec(p1.id).group_name).toBe('');
        expect(app._getPageSessionRec(p2.id).group_name).toBe('');
        expect(document.querySelectorAll('#pageList .session-item').length).toBe(2);
    });

    it('unwraps directed native omt-page-event wrapper, rewrites address bar on Gemini /app/<id> SPA navigation, and persists URL for reopen', async () => {
        localStorage.removeItem('omt_page_sessions_v1');
        let capturedListener = null;
        const prevListen = window.__omtListenEvent;
        const prevShell = window.__OMT_SHELL__;
        window.__OMT_SHELL__ = { desktop_shell: true, directed_events: true };
        window.__omtListenEvent = (name, fn) => {
            if (name === 'omt-page-event') capturedListener = fn;
            return () => {};
        };
        try {
            const app = new PageMixin();
            app._shellInfo = { desktop_shell: true, page_sessions: true };
            app._pageT = (k) => k;
            app.terminals = {};
            app.sessions = [];
            app.renderSessionList = vi.fn();
            app._renderSplitChrome = vi.fn();
            app._schedulePageBoundsSync = vi.fn();
            app._initPageSessions();

            const created = await app.createPageSession({
                url: 'https://gemini.google.com/app',
                name: 'Gemini (Carbon)',
                open: false,
            });
            const entry = app._createPageTerminalEntry(created.id);
            expect(entry.pageView.urlInput.value).toBe('https://gemini.google.com/app');
            expect(typeof capturedListener).toBe('function');

            // Simulate desktop `window.__omtDispatchNativeEvent('omt-page-event', ...)`
            // which delivers `{ event, id, payload: { page_id, kind, payload } }`.
            const convUrl = 'https://gemini.google.com/app/83fad6c96bb14d5d';
            capturedListener({
                event: 'omt-page-event',
                id: 0,
                payload: {
                    page_id: created.id,
                    kind: 'navigated',
                    payload: {
                        url: convUrl,
                        title: 'GitHub 代码审查请求 - Gemini',
                        host: 'gemini.google.com',
                    },
                },
            });

            // Address bar & local record must update immediately
            expect(entry.pageView.urlInput.value).toBe(convUrl);
            expect(app._getPageSessionRec(created.id).url).toBe(convUrl);

            // Reopening in a fresh window after restart must restore the exact conversation URL
            const stored = JSON.parse(localStorage.getItem('omt_page_sessions_v1') || '[]');
            expect(stored.find((p) => p.id === created.id)?.url).toBe(convUrl);
        } finally {
            window.__omtListenEvent = prevListen;
            window.__OMT_SHELL__ = prevShell;
        }
    });

    it('never enters terminal WS reconnect loop for local Page Sessions and mounts pane overlays inside .page-session-viewport without covering the address bar', () => {
        const termSrc = readFileSync(join(JS_DIR, 'terminal.js'), 'utf-8');
        const appSrc = readFileSync(join(JS_DIR, 'app.js'), 'utf-8');
        const splitSrc = readFileSync(join(JS_DIR, 'split_view.js'), 'utf-8');

        const TermHarness = new Function(
            `return class TermHarness {
                ${extractMethod(termSrc, '_openSessionWS')}
                ${extractMethod(termSrc, '_attachSession')}
                ${extractMethod(termSrc, '_scheduleReconnect')}
                ${extractMethod(termSrc, 'reconnectNow')}
            };`
        )();
        const tApp = new TermHarness();
        const pageSid = 'page_my7bzp38_gtpfj';
        tApp.terminals = { [pageSid]: { isPage: true, ws: null, ended: false } };
        tApp._isPageSession = (id) => id === pageSid;
        tApp._mobilePaused = false;
        tApp._splitView = true;
        tApp._splitHideStatusOverlay = vi.fn();
        tApp._schedulePageBoundsSync = vi.fn();
        tApp._startReconnectAttempt = vi.fn();
        tApp._updateHeaderReconnectBtn = vi.fn();
        tApp._getOrCreateTerminal = vi.fn(() => { throw new Error('must not create WS terminal for page'); });

        // None of the WS / reconnect entry points may touch a Page Session
        tApp._openSessionWS(pageSid);
        tApp._attachSession(pageSid);
        tApp._scheduleReconnect(pageSid);
        tApp.reconnectNow(pageSid);
        expect(tApp._getOrCreateTerminal).not.toHaveBeenCalled();
        expect(tApp._startReconnectAttempt).not.toHaveBeenCalled();
        expect(tApp._splitHideStatusOverlay).toHaveBeenCalledWith(pageSid);
        expect(tApp._schedulePageBoundsSync).toHaveBeenCalled();

        // Sleep/wake _mobileTransition must also skip local Page Sessions
        expect(extractMethod(appSrc, '_mobileTransition')).toMatch(/entry\.isPage\s*\|\|\s*this\._isPageSession\?\.\(sid\)/);

        // Split View status overlay must mount inside .page-session-viewport (below .page-session-bar), not pane.terminal
        const SplitHarness = new Function(
            `return class SplitHarness {
                ${extractMethod(splitSrc, '_splitOverlayHost')}
                ${extractMethod(splitSrc, '_splitShowStatusOverlay')}
            };`
        )();
        const sApp = new SplitHarness();
        const paneTerm = document.createElement('div');
        const pageRoot = document.createElement('div');
        const bar = document.createElement('div');
        bar.className = 'page-session-bar';
        const viewport = document.createElement('div');
        viewport.className = 'page-session-viewport';
        pageRoot.append(bar, viewport);
        paneTerm.appendChild(pageRoot);

        // Minimal template nodes expected by _splitShowStatusOverlay
        const tplOverlay = document.createElement('div');
        tplOverlay.id = 'disconnectedOverlay';
        tplOverlay.innerHTML = '<button id="overlayReconnectNowBtn"></button><button id="overlayRetryLoadingBtn"></button><button id="overlayCollapseBtn"></button>';
        const tplCapsule = document.createElement('div');
        tplCapsule.id = 'reconnectCapsule';
        document.body.append(tplOverlay, tplCapsule);

        const pane = { sid: pageSid, terminal: paneTerm, reconnectCollapsed: false };
        sApp.terminals = { [pageSid]: { isPage: true, el: pageRoot, pageView: { viewport } } };
        sApp._splitViewForSession = () => ({ panes: new Map([[pageSid, pane]]) });
        sApp._reconnectOverlayCollapsibleModes = new Set(['reconnecting', 'disconnected']);
        sApp._stopReconnectCountdownTicker = vi.fn();
        sApp._setOverlayCopy = vi.fn();

        const overlay = sApp._splitShowStatusOverlay(pageSid, 'disconnected', { title: 'Test' });
        expect(overlay.parentNode).toBe(viewport);
        expect(bar.contains(overlay)).toBe(false);
        tplOverlay.remove();
        tplCapsule.remove();
    });

    it('gates Page Session YOLO toggle to supported scenes (Gemini/ChatGPT/Claude) across toolbar, context menu, and create modal', () => {
        const app = new PageMixin();
        app._shellInfo = { desktop_shell: true, page_sessions: true };
        app._pageT = (k) => k;
        app.terminals = {};
        app.sessions = [];
        app._pageSessionsById = new Map();
        app._pageNativeOpen = new Set();
        app._pageLastBounds = new Map();
        app._schedulePageBoundsSync = vi.fn();

        // 1. Scene detection & _pageSupportsYolo rules.
        expect(app._pageSupportsYolo('https://github.com/oh-my-term/oh-my-term')).toBe(false);
        expect(app._pageSupportsYolo('https://gemini.google.com/app')).toBe(true);
        expect(app._pageSupportsYolo('https://chatgpt.com/')).toBe(true);
        expect(app._pageSupportsYolo('https://claude.ai/new')).toBe(true);
        expect(app._pageSupportsYolo({ url: 'https://github.com/', yolo: false })).toBe(false);
        // Active YOLO or explicit rules stay visible so the user can manage/disable them.
        expect(app._pageSupportsYolo({ url: 'https://github.com/', yolo: true })).toBe(true);
        expect(app._pageSupportsYolo({ url: 'https://github.com/', yolo: false, rules: { click: 'allow' } })).toBe(true);

        // 2. Toolbar inline YOLO button toggles visibility with URL scene.
        const rec = {
            id: 'page_gh_1',
            title: 'GitHub',
            url: 'https://github.com/oh-my-term/oh-my-term',
            preset: 'custom',
            yolo: false,
            displayMode: 'docked',
        };
        app._pageSessionsById.set(rec.id, rec);
        const entry = app._createPageTerminalEntry(rec.id);
        expect(entry.pageView.inlineYoloBtn.hidden).toBe(true);

        // Context menu on GitHub omits toggle-yolo.
        const menu = document.createElement('div');
        menu.id = 'contextMenu';
        document.body.appendChild(menu);
        app.showPageContextMenu(rec.id, 10, 10, null);
        expect(menu.querySelector('[data-page-act="toggle-yolo"]')).toBeNull();

        // Navigating to Gemini reveals toolbar YOLO and context-menu toggle-yolo.
        rec.url = 'https://gemini.google.com/app';
        rec.preset = app._detectPageSceneFromUrl(rec.url);
        app._updatePageViewChrome(rec.id);
        expect(entry.pageView.inlineYoloBtn.hidden).toBe(false);

        app.showPageContextMenu(rec.id, 10, 10, null);
        expect(menu.querySelector('[data-page-act="toggle-yolo"]')).not.toBeNull();
        menu.remove();

        // 3. Create Page Session dialog hides YOLO checkbox for ordinary sites and reveals it for Gemini.
        app._getPageGroupSuggestions = () => [];
        app.openNewPageSessionDialog();
        const dialogBody = document.querySelector('.page-create-body');
        expect(dialogBody).not.toBeNull();
        const urlInput = dialogBody.querySelector('input[type="url"]');
        const yoloRow = dialogBody.querySelector('.page-yolo-checkbox');
        const yoloInput = yoloRow.querySelector('input[type="checkbox"]');

        // Default preset is Gemini -> YOLO option visible.
        expect(yoloRow.hidden).toBe(false);
        yoloInput.checked = true;

        // Typing an ordinary URL hides and unchecks YOLO.
        urlInput.value = 'https://github.com/oh-my-term/oh-my-term';
        urlInput.dispatchEvent(new Event('input', { bubbles: true }));
        expect(yoloRow.hidden).toBe(true);
        expect(yoloInput.checked).toBe(false);

        // Switching back to Gemini reveals YOLO again.
        urlInput.value = 'https://gemini.google.com/app';
        urlInput.dispatchEvent(new Event('input', { bubbles: true }));
        expect(yoloRow.hidden).toBe(false);

        dialogBody.closest('.modal-overlay, .page-create-window')?.remove();
    });

    it('serializes overlapping bounds syncs, retries on transient errors, clears stuck backdrops, and forces resync on focus', async () => {
        const app = new PageMixin();
        app._shellInfo = { desktop_shell: true, page_sessions: true };
        app._pageSessionsSupported = () => true;
        app._pageT = (k) => k;
        app.terminals = {};
        app.sessions = [];
        app._pageSessionsById = new Map([['page_race_1', {
            id: 'page_race_1',
            name: 'GitHub',
            url: 'https://github.com/oh-my-term/oh-my-term/issues/11',
            preset: 'custom',
            yolo: false,
            state: 'idle',
            background: false,
        }]]);
        app._pageNativeOpen = new Set(['page_race_1']);
        app._pageLastBounds = new Map();

        const entry = app._createPageTerminalEntry('page_race_1');
        const vp = entry.pageView.viewport;
        let currentRect = { left: 9, top: 100, width: 450, height: 309, right: 459, bottom: 409 };
        vp.getBoundingClientRect = () => currentRect;
        document.elementFromPoint = () => vp;

        // 1. Overlapping syncs: first sync is slow (450x309); while in flight the pane
        // resizes to 450x504 and triggers a second sync. Single-flight serialization must
        // deliver 450x309 THEN 450x504 strictly in order (never overwriting 504 with 309).
        const applied = [];
        let releaseFirst;
        let callNum = 0;
        app._pageInvoke = vi.fn(async (cmd, args) => {
            if (cmd !== 'page_session_set_bounds') return { ok: true };
            const n = ++callNum;
            if (n === 1) {
                await new Promise((r) => { releaseFirst = r; });
            }
            applied.push({ width: args.bounds.width, height: args.bounds.height, visible: args.bounds.visible });
            return { ok: true };
        });

        const sync1 = app._syncPageSessionsBounds();
        // Wait a microtask so sync1 enters page_session_set_bounds with 450x309.
        await Promise.resolve();
        currentRect = { left: 469, top: 100, width: 450, height: 504, right: 919, bottom: 604 };
        const sync2 = app._syncPageSessionsBounds();
        releaseFirst();
        await Promise.all([sync1, sync2]);

        expect(applied).toEqual([
            { width: 450, height: 309, visible: true },
            { width: 450, height: 504, visible: true },
        ]);
        expect(app._pageLastBounds.get('page_race_1')).toMatchObject({ width: 450, height: 504, visible: true });

        // 2. Stuck backdrop self-healing: even on a dedupe hit (same bounds), a visible
        // unoccluded viewport must clear any leftover frozen backdrop image.
        entry.pageView.backdropImg.hidden = false;
        await app._syncPageSessionsBounds();
        expect(entry.pageView.backdropImg.hidden).toBe(true);
        expect(applied).toHaveLength(2); // deduped IPC call

        // 3. Forced resync (e.g. window focus / Space return) bypasses dedupe.
        await app._syncPageSessionsBounds({ force: true });
        expect(applied).toHaveLength(3);

        // 4. Transient set_bounds failure does NOT poison _pageLastBounds; next sync retries.
        currentRect = { left: 469, top: 100, width: 450, height: 600, right: 919, bottom: 700 };
        let failOnce = true;
        app._pageInvoke = vi.fn(async (cmd, args) => {
            if (cmd === 'page_session_set_bounds' && failOnce) {
                failOnce = false;
                throw new Error('transient ipc failure');
            }
            if (cmd === 'page_session_set_bounds') {
                applied.push({ width: args.bounds.width, height: args.bounds.height, visible: args.bounds.visible });
            }
            return { ok: true };
        });
        await app._syncPageSessionsBounds();
        expect(app._pageLastBounds.has('page_race_1')).toBe(false);
        await app._syncPageSessionsBounds();
        expect(app._pageLastBounds.get('page_race_1')).toMatchObject({ width: 450, height: 600 });
        expect(applied[applied.length - 1]).toEqual({ width: 450, height: 600, visible: true });
    });

    it('targets focused window for multi-window handoff and clears foreign window state on ownership claim', async () => {
        const winA = new PageMixin();
        const winB = new PageMixin();
        const agent = new PageMixin();
        for (const w of [winA, winB, agent]) {
            w._shellInfo = { desktop_shell: true, page_sessions: true };
            w._pageT = (k) => k;
            w.terminals = {};
            w.sessions = [];
            w._pageSessionsById = new Map();
            w._pageNativeOpen = new Set();
            w._pageLastBounds = new Map();
            w._isAgentOnlyWindow = () => w === agent;
        }
        winA._pageWindowId = 'win_A';
        winB._pageWindowId = 'win_B';
        winA._splitView = { panes: new Map() };
        winB._splitView = { panes: new Map() };

        // WinB is focused and writes heartbeat; WinA (unfocused) must not clobber it.
        const hasFocusSpy = vi.spyOn(document, 'hasFocus');
        hasFocusSpy.mockReturnValue(true);
        winB._writeMainWindowPageHeartbeat();
        hasFocusSpy.mockReturnValue(false);
        winA._writeMainWindowPageHeartbeat();
        const hb = JSON.parse(localStorage.getItem(winA._pageHandoffKeys().heartbeat));
        expect(hb.window_id).toBe('win_B');
        expect(hb.focused).toBe(true);

        // Handoff request targets win_B: win_A must decline during the 400ms grace window.
        localStorage.setItem(winA._pageHandoffKeys().request, JSON.stringify({
            id: 'hoff_target_1',
            type: 'open_in_main',
            session_id: 'page_multi_1',
            target_window_id: 'win_B',
            open_in_split: true,
            focus: true,
            requested_at: Date.now(),
        }));
        winA.showPageSession = vi.fn(async () => ({ ok: true, display_mode: 'split_pane' }));
        winB.showPageSession = vi.fn(async () => ({ ok: true, display_mode: 'split_pane' }));

        expect(await winA._consumePendingPageHandoff()).toBe(false);
        expect(winA.showPageSession).not.toHaveBeenCalled();

        expect(await winB._consumePendingPageHandoff()).toBe(true);
        expect(winB.showPageSession).toHaveBeenCalledOnce();
        // Shared request key was cleared upon claim so win_A never double-mounts.
        expect(localStorage.getItem(winA._pageHandoffKeys().request)).toBeNull();

        // Ownership claim from win_B cleans up win_A's stale native handle, backdrop, and split pane.
        const removed = [];
        winA._pageNativeOpen.add('page_multi_1');
        winA._pageLastBounds.set('page_multi_1', { x: 0, y: 0, width: 450, height: 309, visible: true });
        winA.terminals.page_multi_1 = {
            isPage: true,
            pageView: { backdropImg: Object.assign(document.createElement('img'), { hidden: false, src: 'data:image/jpeg;base64,AA' }) },
        };
        winA._splitViewForSession = (sid) => (sid === 'page_multi_1' ? winA._splitView : null);
        winA._splitRemovePane = (sid) => removed.push(sid);

        winA._handleForeignPageOwnershipClaim('page_multi_1', 'win_B');
        expect(winA._pageNativeOpen.has('page_multi_1')).toBe(false);
        expect(winA._pageLastBounds.has('page_multi_1')).toBe(false);
        expect(winA.terminals.page_multi_1.pageView.backdropImg.hidden).toBe(true);
        expect(removed).toEqual(['page_multi_1']);

        hasFocusSpy.mockRestore();
    });

    it('renderPageList does not set HTML5 draggable on rows (avoiding Android long-press ghost) and handles context menu cleanly', async () => {
        localStorage.removeItem('omt_page_sessions_v1');
        localStorage.removeItem('omt_page_groups_v1');
        document.body.innerHTML = `
            <div id="pageList"></div>
            <div id="contextMenu" style="display:none"></div>
            <div id="moveGroupMenu" style="display:none"></div>
        `;
        const app = new PageMixin();
        app._shellInfo = { mobile_shell: true, workspace_first: true };
        app._pageT = (k) => k;
        app.escHtml = (s) => String(s ?? '');
        app.escAttr = (s) => String(s ?? '');
        app.terminals = {};
        app.sessions = [];
        app.renderSessionList = vi.fn();
        app._renderSplitChrome = vi.fn();
        app._schedulePageBoundsSync = vi.fn();
        app._cancelLongPress = vi.fn();
        app._setMenuAnchor = vi.fn();
        app._clearMenuAnchor = vi.fn();
        app.hideContextMenu = vi.fn();
        app._hideGroupContextMenu = vi.fn();
        app._initPageSessions();

        const created = await app.createPageSession({
            url: 'https://example.test/app',
            name: 'Example Page',
            open: false,
        });
        app.renderPageList();

        const item = document.querySelector(`#pageList .session-item[data-session-id="${created.id}"]`);
        expect(item).toBeTruthy();
        expect(item.getAttribute('draggable')).toBeNull();

        item.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true, clientX: 80, clientY: 120 }));
        const menu = document.getElementById('contextMenu');
        expect(menu.style.display).toBe('block');
        expect(app._cancelLongPress).toHaveBeenCalled();
        expect(menu.querySelector('[data-page-act="copy-url"]')).toBeTruthy();
    });
});
