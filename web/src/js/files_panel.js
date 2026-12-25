    // --- Files floating panel (desktop shells) ---
    //
    // The desktop Files surface is an absolutely-positioned panel INSIDE
    // #terminalArea: it overlays the terminal without changing any flex box,
    // so no ResizeObserver fires, no fit is scheduled and the PTY geometry
    // stays untouched (the #reconnectCapsule precedent). The panel reuses the
    // per-session Files instance machinery from files.js — it only decides
    // WHERE the instance root is mounted (_filesActiveHost) and owns the
    // panel chrome (drag / collapse / close).
    //
    // Lifecycle order matters (codex review 2026-09-13):
    //   open  : gate → _filesPanelOpen = true (mount-target selection) →
    //           _activateFilesInstance (mounts into the panel body) → seed
    //   close : _deactivateFilesInstance (syncs mirror → entry.files, then
    //           detaches the root from wherever it is) → _filesPanelOpen =
    //           false → hide chrome
    _filesPanelAvailable() {
        if (this._splitView) return true;
        if (this._shellInfo?.desktop_shell !== true) return false;
        // Narrow/portrait windows keep the full-page Files view: the panel
        // needs room to coexist with a usable terminal underneath.
        try {
            return window.innerWidth >= 1024 && window.innerHeight >= 600;
        } catch (e) {
            return true;
        }
    }

    // Data-plane-ready hook for the floating panel: fires wherever a
    // session's file traffic becomes possible (fresh E2E auth completion,
    // observer resume promotion) and seeds a deferred session switch.
    _seedActiveFilesPanel(sessionId) {
        const scope = this._splitFilePanel(sessionId);
        if (!scope && (!this._filesPanelOpen || this._activeFilesSessionId !== sessionId)) return;
        const files = this._getFilesInstance(sessionId);
        if (!files || (!files.needsRefresh && files.initialized)) return;
        const entry = this.terminals?.[sessionId];
        if (!entry?.ws || entry.ws.readyState !== WebSocket.OPEN) return;
        this._withFilesScope(scope, () => this._seedFilesInstanceCwd(files));
    }

    _filesPanelEls() {
        if (this._splitView) return this._splitFilePanel() || null;
        const panel = document.getElementById('filesPanel');
        const body = document.getElementById('filesPanelBody');
        if (!panel || !body) return null;
        return {
            panel,
            body,
            header: document.getElementById('filesPanelHeader'),
            title: document.getElementById('filesPanelTitle'),
        };
    }

    toggleFilesPanel() {
        if (this._splitView) this._splitOpenFiles(this.currentSessionId);
        else if (this._filesPanelOpen) this.closeFilesPanel();
        else this.openFilesPanel();
    }

    // opts.skipSeed: the caller (navigateTerminalPath) routes an explicit
    // path right after the open — the default cwd first-load would race it.
    // Returns false when the panel could not open (non-desktop shell, no
    // session, relay not open) — same precondition switchView('files')
    // enforces, because file ops ride the current session's transport and
    // fileListDir would otherwise hang on its loading state forever.
    openFilesPanel(opts = {}) {
        if (!this._filesPanelAvailable()) return false;
        if (this._splitView) return this._openSplitFilesPanel(opts.sessionId || this.currentSessionId, opts.skipSeed);
        const els = this._filesPanelEls();
        if (!els) return false;
        const sessionId = this.currentSessionId;
        const entry = this.terminals?.[sessionId];
        if (!entry || entry.ws?.readyState !== WebSocket.OPEN) return false;
        this._filesPanelOpen = true;
        const files = this._activateFilesInstance(sessionId);
        if (!files) {
            this._filesPanelOpen = false;
            return false;
        }
        files.activeView = 'terminal';
        this._syncCurrentFilesInstance();
        this._updateFilesNavBack?.();
        if (opts.skipSeed) {
            this._syncFilesHideDotfilesControl();
        } else {
            this._seedFilesInstanceCwd(files);
        }
        els.panel.style.display = 'flex';
        els.panel.classList.remove('collapsed');
        this._filesPanelCollapsed = false;
        this._syncCollapseButtonLabel();
        this._updateFilesPanelTitle();
        this._initFilesPanelDragOnce();
        this._initFilesPanelResizeOnce();
        this._applyFilesPanelSize();
        this._clampFilesPanelPosition();
        // Per-session visibility (the terminal-area precedent): the panel
        // belongs to the session it was opened for; a session switch hides
        // it and switching back re-shows it. Only an explicit close clears
        // the flag.
        if (!this._filesPanelSessions) this._filesPanelSessions = new Set();
        this._filesPanelSessions.add(sessionId);
        return true;
    }

    _openSplitFilesPanel(sid, skipSeed) {
        const view = this._splitView;
        if (!this._splitMayOpen(sid) || this.terminals?.[sid]?.ws?.readyState !== WebSocket.OPEN) return false;
        const existing = this._splitFilePanel(sid);
        if (existing) {
            this._focusSplitFilesPanel(existing);
            if (!skipSeed) this._seedActiveFilesPanel(sid);
            return true;
        }
        this._ensureFilesTemplate();
        const files = this._getOrCreateFilesInstance(sid);
        const template = document.getElementById('filesPanel');
        if (!files || !template) return false;
        const panel = template.cloneNode(true);
        panel.removeAttribute('id');
        for (const el of panel.querySelectorAll('[id]')) el.removeAttribute('id');
        const els = { sid, files, panel, body: panel.querySelector('.files-panel-body'),
            header: panel.querySelector('.files-panel-header'), title: panel.querySelector('.files-panel-title'),
            controlIdPrefix: 'split-file-' + (this._splitFilesId = (this._splitFilesId || 0) + 1) + '-' };
        files.activeView = 'terminal';
        files._fileViewMode = files.fileViewMode ?? 'view';
        files._fileRawContent = files.fileRawContent ?? null;
        files._currentFileItems = files.currentFileItems ?? {};
        files._filesFilterText = files.root.querySelector('#fileFilterInput')?.value || '';
        this._splitFilesControlIds(files.root, els.controlIdPrefix);
        els.body.append(files.root);
        view.filesLayer.append(panel);
        view.filePanels.set(sid, els);
        panel.style.display = 'flex';
        this._focusSplitFilesPanel(els);
        this._updateFilesPanelTitle(els);
        this._initFilesPanelDragOnce(els);
        this._initFilesPanelResizeOnce(els);
        this._applyFilesPanelSize(els);
        const bounds = panel.parentElement.getBoundingClientRect();
        const paneHeaderHeight = view.panes.get(sid).header.offsetHeight;
        if (!panel.style.height && view.rows > 1) {
            const rowHeight = view.grid.clientHeight / view.rows;
            panel.style.height = Math.min(panel.offsetHeight, Math.max(180, rowHeight - paneHeaderHeight - 12)) + 'px';
        }
        const offset = ((view.filePanels.size - 1) % 5) * 28;
        const width = Math.min(panel.offsetWidth, Math.max(0, bounds.width - 10));
        panel.style.left = Math.max(5, bounds.width - width - 12 - offset) + 'px';
        panel.style.top = (paneHeaderHeight + 5 + offset) + 'px';
        panel.style.right = 'auto';
        this._clampFilesPanelPosition(els);
        for (const event of ['pointerdown', 'contextmenu', 'focusin', 'wheel', 'dblclick', 'click', 'input', 'change', 'submit']) {
            panel.addEventListener(event, () => this._focusSplitFilesPanel(els), true);
        }
        this._withFilesScope(els, () => {
            this._updateFilesNavBack();
            if (skipSeed) this._syncFilesHideDotfilesControl();
            else if (files.initialized && !files.needsRefresh && files._lastFileListItems) {
                this._renderFileList(files._lastFileListItems, files._lastFileListPath);
                if (!files.fileManagerEditing) this._renderBreadcrumb(files.fileManagerPath);
            } else {
                this._seedFilesInstanceCwd(files);
            }
        });
        return true;
    }

    _splitFilesControlIds(root, prefix = '') {
        for (const el of root.querySelectorAll('[id]')) {
            const key = el.dataset.fileId || el.id;
            el.dataset.fileId = key;
            el.id = prefix + key;
        }
        const filter = root.querySelector('[data-file-id="filesFilterToggle"]');
        if (filter) filter.setAttribute('aria-controls', prefix + 'fileFilterInput');
    }

    _focusSplitFilesPanel(els) {
        const view = this._splitView;
        if (view?.filePanels?.get(els.sid) !== els || this._activeFilesSessionId === els.sid) return;
        this._cancelFileLongPress?.();
        this._closeContextMenu?.();
        this._hideFileDriveMenu?.();
        this._activeFilesSessionId = els.sid;
        view.filePanels.delete(els.sid);
        view.filePanels.set(els.sid, els);
        let order = 1;
        for (const item of (view.subTermPanels?.values() || [])) {
            item.panel.style.zIndex = String(order++);
            item.panel.classList.remove('files-panel-front');
        }
        for (const item of view.filePanels.values()) {
            item.panel.style.zIndex = String(order++);
            item.panel.classList.toggle('files-panel-front', item === els);
        }
    }

    _closeSplitFilesPanel(sid) {
        const view = this._splitViewForSession?.(sid) || this._splitView;
        const els = view?.filePanels?.get(sid);
        if (!els) return;
        this._withFilesScope(els, () => {
            if (this._activeFilesSessionId === sid) this._cancelFileLongPress?.();
            this._closeFilesPathEditor();
            this._fileState()._filesPathNavSeq = (this._fileState()._filesPathNavSeq || 0) + 1;
            if (this._fileListPendingPathBySession?.[sid]) {
                els.files.needsRefresh = true;
                this._fileListReqSeqBySession[sid]++;
                delete this._fileListPendingPathBySession[sid];
            }
            this._syncCurrentFilesInstance();
        });
        this._closeFileDialogs(els.files.root);
        view.filePanels.delete(sid);
        if (els.files.root.parentNode === els.body) {
            els.files.root.remove();
            this._splitFilesControlIds(els.files.root);
        }
        els.panel.remove();
        if (this._splitView && this._activeFilesSessionId === sid) {
            this._activeFilesSessionId = null;
            const next = Array.from(view.filePanels.values()).at(-1);
            if (next) this._focusSplitFilesPanel(next);
        }
    }

    closeFilesPanel(sessionId = this._activeFilesSessionId) {
        if (this._splitView?.filesLayer) {
            this._closeSplitFilesPanel(sessionId);
            this._renderSplitChrome?.();
            return;
        }
        this._filesPanelOpen = false;
        // Explicit close clears the per-session flag: switching away and
        // back must NOT resurrect a panel the user closed.
        if (this._activeFilesSessionId && this._filesPanelSessions) {
            this._filesPanelSessions.delete(this._activeFilesSessionId);
        }
        // Deactivate syncs the global mirrors back into entry.files and
        // detaches the root from whichever host it is in (panel body or
        // #filesView).
        this._deactivateFilesInstance();
        this._filesPanelCollapsed = false;
        this._filesPanelPreMaxGeom = null;
        this._restoreFilesPanelCollapseHeight();
        const panel = document.getElementById('filesPanel');
        if (panel) {
            panel.style.display = 'none';
            panel.classList.remove('collapsed');
            panel.classList.remove('maximized');
        }
        this._syncMaximizeButtonLabel();
        this._renderSplitChrome?.();
    }

    // Restore the resize height stashed by toggleFilesPanelCollapse — called
    // from every close-like path so closing while collapsed keeps the user's
    // saved panel size for the next open.
    _restoreFilesPanelCollapseHeight() {
        const els = this._filesPanelEls();
        const panel = els?.panel;
        const state = els?.sid ? els : this;
        if (!state._filesPanelPreCollapseHeight) return;
        if (panel) panel.style.height = state._filesPanelPreCollapseHeight;
        state._filesPanelPreCollapseHeight = null;
    }

    toggleFilesPanelCollapse() {
        const els = this._filesPanelEls();
        const panel = els?.panel;
        const state = els?.sid ? els : this;
        if (!panel) return;
        state._filesPanelCollapsed = !state._filesPanelCollapsed;
        panel.classList.toggle('collapsed', state._filesPanelCollapsed);
        if (state._filesPanelCollapsed) {
            // The resize grip persists its height as an INLINE style, which
            // outranks the collapsed rule's `height: auto` — a resized panel
            // "collapsed" into an empty box of the same height (only the
            // body hid, the frame stayed). Stash the inline height for the
            // expand path instead of fighting it with !important.
            if (panel.style.height) {
                state._filesPanelPreCollapseHeight = panel.style.height;
                panel.style.height = '';
            }
        } else {
            panel.style.height = state._filesPanelPreCollapseHeight || '';
            state._filesPanelPreCollapseHeight = null;
            this._clampFilesPanelPosition();
        }
        this._syncCollapseButtonLabel();
    }

    // Maximize fills #terminalArea; Restore brings back the exact geometry
    // (drag position and/or resized size) the panel had before, falling back
    // to the CSS default anchor when the panel was never moved or resized.
    // Session-level on purpose: a saved maximized geometry would fight the
    // next window size, unlike the persisted resize size.
    toggleFilesPanelMaximize() {
        const els = this._filesPanelEls();
        const panel = els?.panel;
        const state = els?.sid ? els : this;
        if (!panel) return;
        if (panel.classList.contains('collapsed')) this.toggleFilesPanelCollapse();
        const maximizing = !panel.classList.contains('maximized');
        if (maximizing) {
            state._filesPanelPreMaxGeom = {
                left: panel.style.left || '',
                top: panel.style.top || '',
                right: panel.style.right || '',
                bottom: panel.style.bottom || '',
                width: panel.style.width || '',
                height: panel.style.height || '',
            };
            panel.style.left = '0px';
            panel.style.top = '0px';
            panel.style.right = 'auto';
            panel.style.bottom = '0px';
            panel.style.width = '100%';
            panel.style.height = '100%';
        } else {
            const g = state._filesPanelPreMaxGeom || {};
            panel.style.left = g.left;
            panel.style.top = g.top;
            panel.style.right = g.right;
            panel.style.bottom = g.bottom;
            panel.style.width = g.width;
            panel.style.height = g.height;
            state._filesPanelPreMaxGeom = null;
        }
        panel.classList.toggle('maximized', maximizing);
        if (!maximizing) this._clampFilesPanelPosition();
        this._syncMaximizeButtonLabel();
    }

    // Same label-follows-state dialect as the collapse pair: the icons swap
    // via CSS, the a11y label follows the state here.
    _syncMaximizeButtonLabel() {
        const panel = this._filesPanelEls()?.panel;
        const btn = panel?.querySelector('[data-act="files-panel-maximize"]');
        if (!btn) return;
        const maximized = !!(panel && panel.classList.contains('maximized'));
        const label = this._fileT(maximized ? 'files_panel_restore' : 'files_panel_maximize');
        btn.setAttribute('aria-label', label);
        btn.setAttribute('title', label);
        btn.setAttribute('aria-expanded', maximized ? 'true' : 'false');
    }

    // The button's label follows the state: expanded → "Collapse",
    // collapsed → "Expand" (the icons swap with it via CSS).
    _syncCollapseButtonLabel() {
        const els = this._filesPanelEls();
        const btn = els?.panel.querySelector('[data-act="files-panel-collapse"]');
        if (!btn) return;
        const state = els.sid ? els : this;
        const key = state._filesPanelCollapsed ? 'files_panel_expand' : 'files_panel_collapse';
        const label = this._fileT(key);
        btn.setAttribute('aria-label', label);
        btn.setAttribute('title', label);
    }

    // Session-switch hide: same chrome teardown as closeFilesPanel but the
    // per-session flag survives, so switching back re-shows the panel via
    // openFilesPanel (see the switch branch in terminal.js setCurrentSession).
    _hideFilesPanelForSessionSwitch() {
        this._filesPanelOpen = false;
        this._deactivateFilesInstance();
        this._filesPanelCollapsed = false;
        this._filesPanelPreMaxGeom = null;
        this._restoreFilesPanelCollapseHeight();
        const panel = document.getElementById('filesPanel');
        if (panel) {
            panel.style.display = 'none';
            panel.classList.remove('collapsed');
            panel.classList.remove('maximized');
        }
        this._syncMaximizeButtonLabel();
    }

    // --- Panel resize (bottom-right grip) ---
    // Same pointer-capture dialect as the header drag. Size persists in
    // localStorage and is re-clamped against #terminalArea on open — the
    // preview needs more room than the default 440x560 sometimes.
    _initFilesPanelResizeOnce(els = this._filesPanelEls()) {
        if (!els?.sid && this._filesPanelResizeBound) return;
        if (!els || !els.panel) return;
        const grip = els.panel.querySelector('.files-panel-resize-grip');
        if (!grip) return;
        if (!els.sid) this._filesPanelResizeBound = true;
        grip.addEventListener('pointerdown', (e) => {
            if (e.button !== 0) return;
            if (els.panel.classList.contains('maximized')) return; // grip is CSS-hidden anyway
            const area = els.sid ? els.panel.parentElement : document.getElementById('terminalArea');
            if (!area) return;
            const areaRect = area.getBoundingClientRect();
            const rect = els.panel.getBoundingClientRect();
            // Anchor the top-left corner explicitly first: the CSS default
            // anchors the panel by its RIGHT edge, which would turn a
            // south-east grip drag into a left-edge drag.
            els.panel.style.left = (rect.left - areaRect.left) + 'px';
            els.panel.style.top = (rect.top - areaRect.top) + 'px';
            els.panel.style.right = 'auto';
            const startX = e.clientX;
            const startY = e.clientY;
            const startW = rect.width;
            const startH = rect.height;
            els.panel.classList.add('resizing');
            try { grip.setPointerCapture(e.pointerId); } catch (err) { /* best-effort */ }
            const move = (ev) => {
                const maxW = Math.max(areaRect.right - rect.left, 280);
                const maxH = Math.max(areaRect.bottom - rect.top, 180);
                const w = Math.min(Math.max(startW + (ev.clientX - startX), 280), maxW);
                const h = Math.min(Math.max(startH + (ev.clientY - startY), 180), maxH);
                els.panel.style.width = w + 'px';
                els.panel.style.height = h + 'px';
            };
            const up = () => {
                els.panel.classList.remove('resizing');
                grip.removeEventListener('pointermove', move);
                grip.removeEventListener('pointerup', up);
                grip.removeEventListener('pointercancel', up);
                try { localStorage.setItem('files_panel_size', JSON.stringify({
                    w: parseFloat(els.panel.style.width) || 0,
                    h: parseFloat(els.panel.style.height) || 0,
                })); } catch (err) { /* storage unavailable — size is session-only */ }
            };
            grip.addEventListener('pointermove', move);
            grip.addEventListener('pointerup', up);
            grip.addEventListener('pointercancel', up);
            e.preventDefault();
        });
    }

    _applyFilesPanelSize(els = this._filesPanelEls()) {
        if (!els || !els.panel) return;
        let saved = null;
        try { saved = JSON.parse(localStorage.getItem('files_panel_size') || 'null'); } catch (e) { /* ignore */ }
        if (!saved || !Number.isFinite(saved.w) || !Number.isFinite(saved.h)) return;
        const area = els.sid ? els.panel.parentElement : document.getElementById('terminalArea');
        if (!area) return;
        const areaRect = area.getBoundingClientRect();
        // Re-clamp against the CURRENT area — a saved size from a bigger
        // window must not overflow it (overflow:hidden would crop the grip).
        const w = Math.min(Math.max(saved.w, 280), Math.max(areaRect.width - 24, 280));
        const h = Math.min(Math.max(saved.h, 180), Math.max(areaRect.height - 24, 180));
        els.panel.style.width = w + 'px';
        els.panel.style.height = h + 'px';
    }

    _updateFilesPanelTitle(els = this._filesPanelEls()) {
        if (!els || !els.title) return;
        const sessionId = els.sid || this.currentSessionId;
        const session = (this.sessions || []).find(s => s.id === sessionId);
        const name = this._splitView && session ? this._splitName(sessionId) : session
            ? (typeof this._sessionDisplayName === 'function'
                ? this._sessionDisplayName(session)
                : (session.name || session.cmd || ''))
            : '';
        const device = this._splitView && session ? ' · ' + this.getDeviceName(session.device_id) : '';
        els.title.textContent = this._fileT('files_panel_title') + (name ? ' — ' + name : '') + device;
        els.title.title = els.title.textContent;
        els.panel.setAttribute('aria-label', els.title.textContent);
    }

    // Drag by the header (pointer events + setPointerCapture, the file
    // preview pan precedent). Coordinates are clamped to #terminalArea —
    // the panel lives inside it and overflow:hidden would clip it anyway.
    _initFilesPanelDragOnce(els = this._filesPanelEls()) {
        if (!els?.sid && this._filesPanelDragBound) return;
        if (!els || !els.header) return;
        if (!els.sid) this._filesPanelDragBound = true;
        els.header.addEventListener('pointerdown', (e) => {
            if (e.button !== 0) return;
            if (e.target.closest('button')) return; // collapse/close stay clickable
            if (els.panel.classList.contains('maximized')) return; // fixed: fills the area
            const area = els.sid ? els.panel.parentElement : document.getElementById('terminalArea');
            if (!area) return;
            const areaRect = area.getBoundingClientRect();
            const rect = els.panel.getBoundingClientRect();
            const offsetX = e.clientX - rect.left;
            const offsetY = e.clientY - rect.top;
            els.panel.classList.add('dragging');
            try { els.header.setPointerCapture(e.pointerId); } catch (err) { /* best-effort */ }
            const move = (ev) => {
                const maxLeft = Math.max(areaRect.width - rect.width, 0);
                const maxTop = Math.max(areaRect.height - rect.height, 0);
                // clientX/Y are viewport coordinates; style.left/top are
                // relative to the offset parent (#terminalArea) — translate
                // before clamping or the panel jumps by the page chrome.
                const left = Math.min(Math.max(ev.clientX - areaRect.left - offsetX, 0), maxLeft);
                const top = Math.max(0, Math.min(ev.clientY - areaRect.top - offsetY, maxTop));
                els.panel.style.left = left + 'px';
                els.panel.style.top = top + 'px';
                els.panel.style.right = 'auto';
            };
            const up = () => {
                els.panel.classList.remove('dragging');
                els.header.removeEventListener('pointermove', move);
                els.header.removeEventListener('pointerup', up);
                els.header.removeEventListener('pointercancel', up);
            };
            els.header.addEventListener('pointermove', move);
            els.header.addEventListener('pointerup', up);
            els.header.addEventListener('pointercancel', up);
            e.preventDefault();
        });
        // A window resize can shrink #terminalArea out from under a dragged
        // position — re-clamp instead of letting overflow:hidden crop the
        // header out of reach. Crossing below the panel size threshold folds
        // the panel away: narrow windows use the full-page Files view.
        if (els.sid) return;
        window.addEventListener('resize', () => {
            if (this._filesPanelOpen && !this._filesPanelAvailable()) {
                this.closeFilesPanel();
                return;
            }
            this._clampFilesPanelPosition();
        });
    }

    _clampFilesPanelPosition(els = this._filesPanelEls()) {
        if (!els || els.panel.style.display === 'none' || els.panel.classList.contains('maximized')) return;
        if (!els.panel.style.left) return; // CSS default anchor — nothing to clamp
        const area = els.sid ? els.panel.parentElement : document.getElementById('terminalArea');
        if (!area) return;
        const areaRect = area.getBoundingClientRect();
        const rect = els.panel.getBoundingClientRect();
        if (rect.width === 0 || rect.height === 0) return;
        const maxLeft = Math.max(areaRect.width - rect.width, 0);
        const maxTop = Math.max(areaRect.height - rect.height, 0);
        const left = Math.min(Math.max(parseFloat(els.panel.style.left) || 0, 0), maxLeft);
        const top = Math.max(0, Math.min(parseFloat(els.panel.style.top) || 0, maxTop));
        els.panel.style.left = left + 'px';
        els.panel.style.top = top + 'px';
    }
