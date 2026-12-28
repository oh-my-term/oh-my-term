// @vitest-environment jsdom
import { describe, it, expect, beforeEach } from 'vitest';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const WEB_SRC = path.resolve(__dirname, '../..');

function extractMethod(fileRel, name) {
    const src = fs.readFileSync(path.join(WEB_SRC, fileRel), 'utf8');
    const re = new RegExp(`(?:async\\s+)?${name}\\s*\\([^)]*\\)\\s*\\{`);
    const m = re.exec(src);
    if (!m) throw new Error(`method ${name} not found in ${fileRel}`);
    let i = m.index + m[0].length - 1;
    let depth = 0;
    let inStr = null;
    let esc = false;
    for (; i < src.length; i++) {
        const ch = src[i];
        if (esc) { esc = false; continue; }
        if (inStr) {
            if (ch === '\\') { esc = true; continue; }
            if (ch === inStr) inStr = null;
            continue;
        }
        if (ch === '\'' || ch === '"' || ch === '`') { inStr = ch; continue; }
        if (ch === '{') depth++;
        else if (ch === '}') {
            depth--;
            if (depth === 0) {
                const body = src.slice(m.index, i + 1);
                return new Function(`return ({ ${body} }).${name};`)();
            }
        }
    }
    throw new Error(`unterminated method ${name} in ${fileRel}`);
}

describe('v5.4.0 polish contracts', () => {
    beforeEach(() => {
        localStorage.clear();
        document.body.innerHTML = '';
    });

    it('keeps recent session order stable across account additions and never promotes newly seen remote sessions', () => {
        const ctx = {
            _shellInfo: { workspace_first: true },
            _splitLayoutKey: () => 'omt_split_layout:["local","workspace"]',
            _sessionSearchableText: (s) => String(s.name || '').toLowerCase(),
            _sessionT: (k) => k,
        };
        ctx._recentSessionKey = extractMethod('js/sessions.js', '_recentSessionKey');
        ctx._loadRecentSessionOrder = extractMethod('js/sessions.js', '_loadRecentSessionOrder');
        ctx._loadSessionFirstSeenOrder = extractMethod('js/sessions.js', '_loadSessionFirstSeenOrder');
        ctx._noteSessionFirstSeen = extractMethod('js/sessions.js', '_noteSessionFirstSeen');
        ctx._noteRecentSessionUse = extractMethod('js/sessions.js', '_noteRecentSessionUse');
        ctx._recentSessionRows = extractMethod('js/sessions.js', '_recentSessionRows');

        // Seed legacy scoped key before adding an account
        localStorage.setItem('omt_session_recent:omt_split_layout:["local","workspace"]', JSON.stringify(['local-2', 'local-1']));
        ctx._noteSessionFirstSeen([{ id: 'local-1' }, { id: 'local-2' }, { id: 'local-3' }]);

        // Simulate adding a new account (changes _splitLayoutKey and introduces brand-new remote sessions)
        ctx._splitLayoutKey = () => 'omt_split_layout:["https://omts.example",42]';
        ctx._noteSessionFirstSeen([{ id: 'acct2-new-a' }, { id: 'acct2-new-b' }]);

        const sorted = ctx._recentSessionRows([
            { id: 'acct2-new-a', name: 'A' },
            { id: 'local-3', name: 'L3' },
            { id: 'local-1', name: 'L1' },
            { id: 'acct2-new-b', name: 'B' },
            { id: 'local-2', name: 'L2' },
        ], '');
        expect(sorted.map(s => s.id)).toEqual([
            'local-2',
            'local-1',
            'local-3',
            'acct2-new-a',
            'acct2-new-b',
        ]);
    });

    it('clamps submenus inside narrow mobile viewports', () => {
        const positionSubmenu = extractMethod('js/sessions.js', '_positionSubmenu');
        const menu = document.createElement('div');
        document.body.appendChild(menu);
        Object.defineProperty(window, 'innerWidth', { value: 360, configurable: true });
        Object.defineProperty(window, 'innerHeight', { value: 640, configurable: true });
        menu.getBoundingClientRect = () => ({ width: 220, height: 180, left: 0, top: 0, right: 220, bottom: 180 });
        positionSubmenu.call({}, menu, { left: 160, right: 340, top: 520, bottom: 600 });
        const left = parseInt(menu.style.left, 10);
        const top = parseInt(menu.style.top, 10);
        expect(left).toBeGreaterThanOrEqual(8);
        expect(left + 220).toBeLessThanOrEqual(360 - 8);
        expect(top).toBeGreaterThanOrEqual(8);
        expect(top + 180).toBeLessThanOrEqual(640 - 8);
    });

    it('collapses long install commands inline and copies full command without toggle label', async () => {
        const el = document.createElement('code');
        el.id = 'setupLinuxCmd';
        document.body.appendChild(el);
        const btn = document.createElement('button');
        btn.textContent = 'Copy';
        let copied = '';
        Object.defineProperty(navigator, 'clipboard', {
            value: { writeText: async (text) => { copied = text; } },
            configurable: true,
        });
        const ctx = { t: (k) => ({ install_cmd_expand: 'Expand', install_cmd_collapse: 'Collapse', copied: 'Copied' }[k] || k) };
        ctx._setInstallCmdBox = extractMethod('js/dialog.js', '_setInstallCmdBox');
        ctx._toggleInstallCmdCollapse = extractMethod('js/dialog.js', '_toggleInstallCmdCollapse');
        ctx._renderInstallCmdBox = extractMethod('js/dialog.js', '_renderInstallCmdBox');
        ctx.copyInstallCmd = extractMethod('js/dialog.js', 'copyInstallCmd');

        const fullCmd = 'curl -fsSL https://example.com/install-v3.sh | OMT_SETUP_TOKEN=tok123 OMT_SERVER_URL=https://example.com OMT_AUTHORIZED_PUBKEY=ssh-ed25519_AAAAC3NzaC1lZDI1NTE5 bash';
        ctx._setInstallCmdBox('setupLinuxCmd', fullCmd);
        expect(el.dataset.expanded).toBe('0');
        expect(el.querySelector('.setup-cmd-inline-toggle')?.textContent).toBe('Expand');
        expect(el.querySelector('.setup-cmd-tail')?.hidden).toBe(true);
        expect(el.querySelector('.setup-cmd-ellipsis')?.hidden).toBe(false);

        ctx.copyInstallCmd('setupLinuxCmd', btn);
        await Promise.resolve();
        expect(copied).toBe(fullCmd);

        ctx._toggleInstallCmdCollapse('setupLinuxCmd');
        expect(el.dataset.expanded).toBe('1');
        expect(el.querySelector('.setup-cmd-inline-toggle')?.textContent).toBe('Collapse');
        expect(el.querySelector('.setup-cmd-tail')?.hidden).toBe(false);
        expect(el.querySelector('.setup-cmd-ellipsis')?.hidden).toBe(true);
    });

    it('hides custom soft keyboard when active session is ACP', () => {
        const softKb = document.createElement('div');
        softKb.id = 'softKeyboard';
        softKb.style.display = 'block';
        const terminalView = document.createElement('div');
        terminalView.id = 'terminalView';
        document.body.append(softKb, terminalView);

        const updateKb = extractMethod('js/app.js', '_updateSoftKeyboardVisibility');
        const ctx = {
            isMobile: true,
            _hasTauriHost: false,
            _splitView: null,
            currentSessionId: 'dev1~acp-1',
            terminals: { 'dev1~acp-1': { isAcp: true } },
            _syncTerminalAreaGeometry() {},
            _syncMobileLandscapeHeader() {},
        };
        updateKb.call(ctx);
        expect(softKb.style.display).toBe('none');

        ctx.terminals['dev1~acp-1'].isAcp = false;
        updateKb.call(ctx);
        expect(softKb.style.display).toBe('block');
    });

    it('fixes narrow-screen New Session modal z-index and header IME lift CSS contract', () => {
        const css = fs.readFileSync(path.join(WEB_SRC, 'styles.css'), 'utf8');
        expect(css).toContain('body.omt-toolbar-bottom:not(.omt-split-active) .modal-overlay { z-index: 80; }');
        expect(css).toContain('body.omt-split-active .modal-overlay { z-index: 80; }');
        expect(css).toContain('body.omt-new-session-open.omt-toolbar-bottom #header { transform: none !important; }');
        expect(css).toContain('html[data-omt-immersive-landscape="1"] body.omt-split-active #header,');
        expect(css).toContain('body.omt-split-active #terminal > .omt-acp-session-host,');
        expect(css).toContain('body.omt-split-active #terminal > .terminal-instance,');
    });

    it('hides parked normal-view ACP session host when entering Split View so empty slots never overlap', () => {
        const terminalRoot = document.createElement('div');
        terminalRoot.id = 'terminal';
        const acpHost = document.createElement('div');
        acpHost.className = 'terminal-instance omt-acp-session-host';
        acpHost.style.display = 'block';
        terminalRoot.appendChild(acpHost);
        const headerControls = document.createElement('div');
        headerControls.id = 'headerControls';
        document.body.append(terminalRoot, headerControls);

        const parkNormal = extractMethod('js/split_view.js', '_splitParkNormalView');
        const ctx = {
            currentSessionId: 'dev1~acp-qoder',
            terminals: { 'dev1~acp-qoder': { el: acpHost, isAcp: true } },
            t: (k) => k,
            _splitButton: () => document.createElement('button'),
            _splitElement: (tag, cls) => {
                const el = document.createElement(tag);
                if (cls) el.className = cls;
                return el;
            },
        };
        parkNormal.call(ctx);
        expect(acpHost.style.display).toBe('none');
    });

    it('treats phone landscape viewports as narrow drawer layouts while keeping tablets side-by-side and supports gear menu Mobile/Desktop override', () => {
        const narrowQuery = extractMethod('js/app.js', '_narrowViewportQuery');
        const getPref = extractMethod('js/app.js', '_getLayoutModePref');
        const setPref = extractMethod('js/app.js', '_setLayoutModePref');
        const autoNarrow = extractMethod('js/app.js', '_autoNarrowViewport');
        const isNarrow = extractMethod('js/app.js', 'isNarrowViewport');
        const applyLayoutMode = extractMethod('js/sidebar.js', 'applyLayoutMode');
        const toggleLayoutMode = extractMethod('js/sidebar.js', 'toggleLayoutMode');

        document.body.innerHTML = `
            <div id="sidebar"></div>
            <button id="layoutModeMenuItem" hidden>
                <span id="layoutModeIcon"></span>
                <span id="layoutModeLabel"></span>
            </button>
        `;
        localStorage.removeItem('omt_layout_mode');

        const ctx = {
            isMobile: true,
            _shellInfo: { mobile_shell: true },
            currentSessionId: 'dev1~s1',
            sidebarCollapsed: true,
            _narrowViewportQuery: narrowQuery,
            _getLayoutModePref: getPref,
            _setLayoutModePref: setPref,
            _autoNarrowViewport: autoNarrow,
            isNarrowViewport: isNarrow,
            applyLayoutMode,
            toggleLayoutMode,
            _sidebarT: (k) => k,
        };
        const prevMatchMedia = window.matchMedia;
        const prevW = window.innerWidth;
        const prevH = window.innerHeight;
        try {
            window.matchMedia = undefined;
            const setSize = (w, h) => {
                Object.defineProperty(window, 'innerWidth', { value: w, configurable: true });
                Object.defineProperty(window, 'innerHeight', { value: h, configurable: true });
            };
            // Phone portrait -> narrow drawer
            setSize(424, 924);
            expect(ctx.isNarrowViewport()).toBe(true);
            // Phone landscape (OnePlus 15 / iPhone Pro Max) -> narrow drawer
            setSize(924, 424);
            expect(ctx.isNarrowViewport()).toBe(true);
            // Tablet / iPad landscape -> side-by-side sidebar
            setSize(1133, 744);
            expect(ctx.isNarrowViewport()).toBe(false);
            // Desktop -> side-by-side sidebar
            setSize(1440, 900);
            expect(ctx.isNarrowViewport()).toBe(false);

            // Gear menu Mobile/Desktop override on phone landscape
            setSize(924, 424);
            ctx.applyLayoutMode();
            expect(document.getElementById('layoutModeMenuItem').hidden).toBe(false);
            expect(document.getElementById('layoutModeLabel').textContent).toBe('layout_mode_mobile');

            // Toggle Mobile -> Desktop forces side-by-side even on phone landscape
            ctx.toggleLayoutMode();
            expect(localStorage.getItem('omt_layout_mode')).toBe('desktop');
            expect(ctx.isNarrowViewport()).toBe(false);
            expect(document.body.classList.contains('omt-layout-desktop')).toBe(true);
            expect(ctx.sidebarCollapsed).toBe(false);
            expect(document.getElementById('layoutModeLabel').textContent).toBe('layout_mode_desktop');

            // Toggle Desktop -> Mobile forces hidden drawer even on tablet dimensions
            setSize(1133, 744);
            ctx.toggleLayoutMode();
            expect(localStorage.getItem('omt_layout_mode')).toBe('mobile');
            expect(ctx.isNarrowViewport()).toBe(true);
            expect(document.body.classList.contains('omt-layout-mobile')).toBe(true);
            expect(ctx.sidebarCollapsed).toBe(true);
            expect(document.getElementById('sidebar').classList.contains('collapsed')).toBe(true);
            expect(document.getElementById('layoutModeLabel').textContent).toBe('layout_mode_mobile');
        } finally {
            localStorage.removeItem('omt_layout_mode');
            window.matchMedia = prevMatchMedia;
            Object.defineProperty(window, 'innerWidth', { value: prevW, configurable: true });
            Object.defineProperty(window, 'innerHeight', { value: prevH, configurable: true });
        }

        const css = fs.readFileSync(path.join(WEB_SRC, 'styles.css'), 'utf8');
        expect(css).toContain('@media (min-width: 641px) and (min-height: 501px) {\n            /* Wide/desktop Normal View pins the sidebar permanently');
        expect(css).toContain('@media (max-height: 500px) and (orientation: landscape) {');
        expect(css).toContain('body.omt-layout-mobile:not(.split-view) .normal-sidebar-toggle { display: flex !important; }');
        expect(css).toContain('body.omt-layout-desktop:not(.split-view) .normal-sidebar-toggle { display: none !important; }');
        const mainActivity = fs.readFileSync(
            path.resolve(WEB_SRC, '../../crates/omtn-android/gen/android/app/src/main/java/com/ohmyterm/mobile/MainActivity.kt'),
            'utf8',
        );
        expect(mainActivity).toContain('@media (min-width: 641px) and (min-height: 501px)');
        expect(mainActivity).toContain(':not(.omt-layout-mobile)');
        expect(mainActivity).toContain('getInsetsIgnoringVisibility(WindowInsetsCompat.Type.navigationBars())');
        expect(mainActivity).toContain('padding-left:calc(12px + var(--omt-safe-left, 0px))!important');
        expect(css).toContain('--omt-landscape-edge-left: calc(12px + var(--omt-safe-left, 0px));');
        expect(css).toContain('--omt-landscape-edge-right: calc(12px + var(--omt-safe-right, 0px));');
    });

    it('embeds git commit hash in Android dev APK versionName via packaging/native.mk and build.gradle.kts', () => {
        const nativeMk = fs.readFileSync(path.resolve(WEB_SRC, '../../packaging/native.mk'), 'utf8');
        const gradle = fs.readFileSync(
            path.resolve(WEB_SRC, '../../crates/omtn-android/gen/android/app/build.gradle.kts'),
            'utf8',
        );
        expect(nativeMk).toContain('DEV_GIT_SHA="$$(git rev-parse --short=7 HEAD');
        expect(nativeMk).toContain('OMT_ANDROID_VERSION_NAME="$$EXPECT_ANDROID_VERSION"');
        expect(nativeMk).toContain('--expect-version "$$EXPECT_ANDROID_VERSION"');
        expect(gradle).toContain('providers.environmentVariable("OMT_ANDROID_VERSION_NAME")');
    });

    it('surfaces the saved-file modal on native ACP history export and integrates session actions into navDropdown', () => {
        const terminalSrc = fs.readFileSync(path.join(WEB_SRC, 'js/terminal.js'), 'utf8');
        expect(terminalSrc).toContain('this._showFileSavedModal(saved.handle, saved.path, name, bytes.length)');

        const renderNavActions = extractMethod('js/sessions.js', '_renderNavSessionActions');
        const syncNav = extractMethod('js/sidebar.js', '_syncNavDropdown');
        document.body.innerHTML = `
            <div id="navDropdown" style="display:flex">
                <button data-act="nav-scroll" data-arg-where="top"></button>
                <button data-act="nav-scroll" data-arg-where="pgup"></button>
                <button data-act="nav-scroll" data-arg-where="pgdn"></button>
                <button data-act="nav-scroll" data-arg-where="bottom"></button>
                <hr>
                <button data-act="nav-refit"></button>
                <div class="session-font-actions"></div>
                <button data-act="nav-session-colors"></button>
                <button data-act="nav-refresh-snapshot"></button>
                <button data-act="nav-clear-screen"></button>
                <button id="pasteFileMenuItem"></button>
                <button id="navDropdownFreezeItem"></button>
                <button id="navExportAcpHistoryItem" hidden></button>
                <button id="navInputboxItem"></button>
                <hr id="navSessionActionsSep" hidden>
                <div id="navSessionActions" hidden></div>
            </div>
        `;
        const ctx = {
            currentSessionId: 'dev1~acp-1',
            _navSessionId: null,
            sessions: [{
                id: 'dev1~acp-1',
                device_id: 'dev1',
                name: 'Agent Task',
                status: 'running',
                session_kind: 'acp',
                keep_alive: true,
                pending: false,
            }],
            terminals: {
                'dev1~acp-1': {
                    ws: { readyState: 1 },
                    acpView: { canExportHistoryArchive: () => true },
                },
            },
            _isAcpSession: () => true,
            _sessionT: (k) => k,
            _sessionTHtml: (k) => k,
            escAttr: (v) => String(v),
            _canEnterSplitView: () => true,
            _renderNavSessionActions: renderNavActions,
        };
        syncNav.call(ctx);
        const actions = document.getElementById('navSessionActions');
        expect(actions.hidden).toBe(false);
        expect(document.getElementById('navSessionActionsSep').hidden).toBe(false);
        expect(document.querySelector('#navDropdown .session-font-actions').hidden).toBe(false);
        expect(actions.querySelector('[data-act="ctx-rename-session"]')).not.toBeNull();
        expect(actions.querySelector('[data-act="ctx-toggle-pending"]')).not.toBeNull();
        expect(actions.querySelector('[data-act="ctx-toggle-acp-keep-alive"]')).not.toBeNull();
        expect(actions.querySelector('[data-act="ctx-session-info"]')).not.toBeNull();
        expect(actions.querySelector('[data-act="ctx-close-session"]')).not.toBeNull();
    });

    it('hides freeze button on ACP Split View panes and supports centered manual resize on expanded panes', () => {
        const splitSrc = fs.readFileSync(path.join(WEB_SRC, 'js/split_view.js'), 'utf8');
        expect(splitSrc).toContain('pane.freeze.hidden = isAcp;');

        const mountHandles = extractMethod('js/split_view.js', '_splitMountExpandedResizeHandles');
        const unmountHandles = extractMethod('js/split_view.js', '_splitUnmountExpandedResizeHandles');
        const dragResize = extractMethod('js/split_view.js', '_splitDragExpandedResize');

        const layer = document.createElement('div');
        layer.className = 'split-expanded-layer';
        layer.getBoundingClientRect = () => ({ width: 1200, height: 900, left: 0, top: 0 });
        const paneEl = document.createElement('div');
        paneEl.className = 'split-pane';
        paneEl.getBoundingClientRect = () => ({ width: 1080, height: 810, left: 60, top: 45 });
        layer.appendChild(paneEl);
        document.body.appendChild(layer);

        const pane = { sid: 'dev1~acp-1', element: paneEl };
        const view = { expandedLayer: layer, expandedPane: pane };
        const fitCalls = [];
        const ctx = {
            _splitElement: (tag, cls) => {
                const el = document.createElement(tag);
                if (cls) el.className = cls;
                return el;
            },
            _splitMountExpandedResizeHandles: mountHandles,
            _splitUnmountExpandedResizeHandles: unmountHandles,
            _splitDragExpandedResize: dragResize,
            _requestTerminalFit: (sid, reason) => fitCalls.push({ sid, reason }),
        };

        ctx._splitMountExpandedResizeHandles(view, pane);
        const east = paneEl.querySelector('[data-expand-resize="e"]');
        expect(east).not.toBeNull();

        // Drag right edge inward by 100px -> centered width shrinks by 200px (1080 -> 880)
        const down = new MouseEvent('pointerdown', { button: 0, clientX: 1140, clientY: 450, bubbles: true });
        east.dispatchEvent(down);
        window.dispatchEvent(new MouseEvent('pointermove', { clientX: 1040, clientY: 450 }));
        expect(paneEl.style.width).toBe('880px');
        window.dispatchEvent(new MouseEvent('pointerup', { clientX: 1040, clientY: 450 }));
        expect(fitCalls.some(c => c.reason === 'split-pane-expand-resize')).toBe(true);

        // Double-click resets width/height back to CSS default
        east.dispatchEvent(new MouseEvent('dblclick', { bubbles: true }));
        expect(paneEl.style.width).toBe('');

        ctx._splitUnmountExpandedResizeHandles(pane);
        expect(paneEl.querySelector('[data-expand-resize="e"]')).toBeNull();
    });
});
