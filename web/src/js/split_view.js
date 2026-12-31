    _splitViewportGeometry() {
        const root = document.documentElement;
        if (!this._splitInsetProbe) {
            this._splitInsetProbe = this._splitElement('div', 'split-inset-probe');
            this._splitInsetProbe.setAttribute('aria-hidden', 'true');
            document.body.append(this._splitInsetProbe);
        }
        const probe = getComputedStyle(this._splitInsetProbe);
        const dockEl = document.body.classList.contains('agent-docked') ? document.getElementById('agentView') : null;
        const dockWidth = dockEl
            ? (dockEl.offsetWidth || parseFloat(getComputedStyle(document.body).getPropertyValue('--osan-dock-width')) || 0)
            : 0;
        const width = Math.max(0, root.clientWidth - dockWidth);
        const height = root.dataset.omtImeVisible === '1'
            ? Math.max(root.clientHeight, this._splitView?.geometry?.viewportHeight || 0)
            : root.clientHeight;
        const safe = {
            left: parseFloat(probe.paddingLeft) || 0, top: parseFloat(probe.paddingTop) || 0,
            right: width - (parseFloat(probe.paddingRight) || 0),
            bottom: height - (parseFloat(probe.paddingBottom) || 0),
        };
        // A viewport segment is one continuous usable surface. Keep the
        // toolbar, rectangular grid and floating tools on the same segment.
        const segments = window.viewport?.segments;
        const candidates = segments?.length > 1
            ? segments.map(segment => ({
                left: Math.max(safe.left, segment.left), top: Math.max(safe.top, segment.top),
                right: Math.min(safe.right, segment.right), bottom: Math.min(safe.bottom, segment.bottom),
            }))
            : [safe];
        const font = this._splitDefaultFontSize;
        const cellWidth = Math.ceil(12 * font * .65) + 12;
        const gap = 3;
        const usable = candidates.map(bounds => {
            const width = bounds.right - bounds.left;
            const height = bounds.bottom - bounds.top;
            const compact = width <= 640;
            const cellHeight = Math.ceil(4 * font * 1.3) + (compact ? 54 : 32);
            return {
                ...bounds, width, height, compact, cellHeight,
                columns: Math.floor((width - gap) / (cellWidth + gap)),
                rows: Math.floor((height - 41) / (cellHeight + gap)),
            };
        }).filter(bounds => bounds.width >= 260 && bounds.rows >= 1 && bounds.columns * bounds.rows >= 2)
            .sort((a, b) => b.width * b.height - a.width * a.height)[0];
        if (!usable) return null;
        return {
            viewportHeight: height, compact: usable.compact,
            margin: [usable.top, width - usable.right, height - usable.bottom, usable.left].map(px => px + 'px').join(' '),
            cellWidth, cellHeight: usable.cellHeight, gap, columns: usable.columns, rows: usable.rows,
        };
    }

    _canEnterSplitView() {
        return this._shellInfo?.split_view === true
            && !!this._splitViewportGeometry();
    }

    _syncSplitEntryPoint() {
        const button = document.getElementById('splitViewMenuItem');
        const geometry = this._shellInfo?.split_view === true ? this._splitViewportGeometry() : null;
        if (button) button.hidden = !geometry
            || (!!this._splitView && !this._shellInfo?.split_windows);
        this._splitSyncNormalGrid(geometry);
        const view = this._splitView;
        if (!view) return;
        if (!this._splitDesktopWindow && !geometry && !this._splitMobileViews) {
            this._leaveSplitView();
        } else if (geometry) this._splitApplyGeometry(view, geometry);
    }

    _splitSyncNormalGrid(geometry) {
        const container = document.getElementById('normalGridControls');
        if (!container) return;
        container.hidden = !geometry || !!this._splitView || !!this.isNarrowViewport?.();
        if (container.hidden) return;
        if (!this._splitNormalSelects) {
            this._splitNormalSelects = this._splitGridSelects(container, { columns: 1, rows: 1 }, (key, next, select) => {
                select.value = '1';
                if (next === 1 || !this._canEnterSplitView()) return;
                const id = this._shellInfo?.split_windows ? this._splitNewLayoutId() : null;
                if (this._enterSplitView(null, id, { inPlace: true, columns: 1, rows: 1, [key]: next }) && id) {
                    this._splitSetStartupLayout(id)?.catch(() => {});
                }
            }, this._toolbarPosition() !== 'bottom');
            window.__omtDropdowns.mountOmtDropdownsIn(container);
            this._splitAddGridIcons(this._splitNormalSelects);
        }
        this._splitSyncGridSelects(this._splitNormalSelects, geometry);
    }

    async _openSplitView(sessionId) {
        if (!this._canEnterSplitView()) return;
        const desktop = this._shellInfo.desktop_shell === true;
        const multiple = this._shellInfo.split_windows === true;
        let layout;
        if (sessionId) {
            if (!this._splitSession(sessionId)) return;
            // Use the same layout record the destination window reads during resume.
            const createdAt = Date.now();
            const geometry = this._splitViewportGeometry();
            layout = {
                ...this._splitDefaultGrid(geometry), active: sessionId, createdAt, updatedAt: createdAt,
                positions: [{ sid: sessionId, col: 0, row: 0, width: 1, height: 1 }],
            };
            if (!desktop || !multiple) {
                if (this._splitView) this._splitConnectSelection(sessionId);
                else {
                    const owner = this._splitViewForSession(sessionId);
                    if (owner) {
                        if (this._splitSwitchMobileView(owner)) this._splitConnectSelection(sessionId);
                    } else this._enterSplitView(layout, this._splitUsesMobileViews() ? this._splitNewLayoutId() : null);
                }
                return;
            }
        }
        if (!layout && this._splitDesktopWindow && !this._splitView) {
            await this._startSplitView();
            return;
        }
        if (desktop && (multiple || !this._splitDesktopWindow)) {
            let layoutId;
            let storageKey;
            if (layout) {
                layoutId = this._splitNewLayoutId();
                storageKey = this._splitLayoutKey(layoutId);
                if (!storageKey) return;
                try {
                    localStorage.setItem(storageKey, JSON.stringify({ ...layout, opening: true }));
                } catch (_) {
                    this.showToast(this.t('settings_local_save_failed'));
                    return;
                }
            } else if (multiple) {
                if (this._splitLayoutDialog) return;
                const accountKey = this._splitLayoutKey();
                const openIds = new Set();
                if (this._shellInfo.split_window_restore) {
                    try {
                        const state = await window.__omtShellBridge.invokeCommand(window)('split_window_state');
                        for (const id of state?.current || []) openIds.add(id);
                    } catch (_) { /* The current view can still be excluded without native state. */ }
                }
                if (this._splitLayoutDialog || this._splitLayoutKey() !== accountKey) return;
                if (this._splitView) openIds.add(this._splitView.layoutId || 'legacy');
                const layouts = this._splitSavedLayouts(accountKey, true)
                    .filter(({ id }) => !openIds.has(id)).slice(0, 10);
                const chosen = layouts.length ? await this._splitChooseLayout(layouts) : 'new';
                if (!chosen || this._splitLayoutKey() !== accountKey) return;
                layoutId = chosen === 'new'
                    ? this._splitNewLayoutId()
                    : chosen.id;
            }
            try {
                if (await window.__omtShellBridge.openSplitWindow(window, this._shellInfo, layoutId)) return;
            } catch (_) { /* The shell could not open the window. */ }
            if (storageKey) {
                try { localStorage.removeItem(storageKey); } catch (_) {}
            }
            this.showToast(this.t('new_window_upgrade_required'), 3200);
            return;
        }
        await this._startSplitView();
    }

    _splitUsesMobileViews() {
        return this._shellInfo?.mobile_shell === true && this._shellInfo?.desktop_shell !== true;
    }

    _splitViewForSession(sid) {
        const current = this._splitView;
        if (current?.panes.has(sid)) return current;
        for (const view of this._splitMobileViews?.values() || []) {
            if (view.panes.has(sid)) return view;
        }
        return null;
    }

    _splitPane(sid) {
        return this._splitViewForSession(sid)?.panes.get(sid);
    }

    _splitLayoutKey(id) {
        let scope;
        // The token-scoped snapshot can identify a layout, never authenticate a connection.
        const snapshot = this._primarySnapshot;
        const userId = this._userId ?? (this._workspacePrimaryOffline && snapshot
            && this._sessionSnapshotKeys().get('') === snapshot.key ? snapshot.layoutUserId : null);
        if (userId != null) {
            scope = [this._serverUrl || this._deducedPrefix(), userId];
        } else if (this._workspacePrimaryOffline && snapshot) {
            return null;
        } else if (this._shellInfo?.profile?.direct
            || this._workspaceProfiles?.length) {
            scope = ['local', this._shellInfo?.profile?.id || 'workspace'];
        } else {
            return null;
        }
        const base = 'omt_split_layout:' + JSON.stringify(scope);
        return id && id !== 'legacy' ? base + ':' + id : base;
    }

    _splitReadLayout(storageKey) {
        try {
            const saved = storageKey && JSON.parse(localStorage.getItem(storageKey));
            return Array.isArray(saved?.positions) ? saved : null;
        } catch (_) {
            return null;
        }
    }

    _splitNewLayoutId() {
        return Array.from(crypto.getRandomValues(new Uint8Array(16)), byte => byte.toString(16).padStart(2, '0')).join('');
    }

    _splitRestoreOnLoginEnabled() {
        const key = this._splitLayoutKey();
        try { return !!key && localStorage.getItem('omt_split_layout:auto:' + key) === '1'; }
        catch (_) { return false; }
    }

    _setSplitRestoreOnLogin(input) {
        const key = this._splitLayoutKey();
        if (!key) return;
        try {
            if (input.value === 'split') localStorage.setItem('omt_split_layout:auto:' + key, '1');
            else localStorage.removeItem('omt_split_layout:auto:' + key);
        } catch (_) {
            input.value = this._splitRestoreOnLoginEnabled() ? 'split' : 'normal';
            this.showToast(this.t('settings_local_save_failed'));
        }
    }

    _toolbarPosition() {
        try {
            const stored = localStorage.getItem('omt_toolbar_position');
            if (stored === 'bottom') return 'bottom';
            if (stored === 'top') return 'top';
        } catch (_) {}
        return (this.isMobile || this.isNarrowViewport?.()) ? 'bottom' : 'top';
    }

    _setToolbarPosition(input) {
        try { localStorage.setItem('omt_toolbar_position', input.value); }
        catch (_) {
            input.value = this._toolbarPosition();
            this.showToast(this.t('settings_local_save_failed'));
            return;
        }
        this._syncToolbarPosition();
    }

    _syncToolbarPosition() {
        const bottom = this._toolbarPosition() === 'bottom';
        const header = document.getElementById('header');
        document.body.classList.toggle('omt-toolbar-bottom', bottom);
        this._syncSidebarDrawerOrder?.();
        if (header) {
            const app = header.parentElement;
            const keyboard = this._floatingKeyboard?.home || document.getElementById('softKeyboard');
            if (bottom && header.nextSibling !== keyboard) keyboard?.before(header);
            else if (!bottom && app.firstElementChild !== header) app.prepend(header);
        }
        for (const select of Object.values(this._splitNormalSelects || {})) {
            select.dataset.omtDdPlacement = bottom ? 'above' : 'below';
        }
        this.closeNavDropdown();
        this.closeMenu();
        this._hideNormalSessionName();
        window.__omtDropdowns.closeAll();
        this._splitCloseControlPopup();
        const view = this._splitView;
        if (!view) return;
        this._splitCloseMinimized();
        this._splitPlaceToolbar(view);
        this._splitApplyGeometry(view, view.geometry);
    }

    _splitPlaceToolbar(view) {
        const root = document.getElementById('terminal');
        view.toolbarAtBottom = this._toolbarPosition() === 'bottom';
        root.parentElement.classList.toggle('split-toolbar-bottom', view.toolbarAtBottom);
        if (view.toolbarAtBottom) root.after(view.toolbar);
        else root.before(view.toolbar);
        for (const select of Object.values(view.selects || {})) {
            select.dataset.omtDdPlacement = view.toolbarAtBottom ? 'above' : 'below';
        }
    }

    _splitSetStartupLayout(id) {
        if (!this._shellInfo?.split_window_restore) return;
        return window.__omtShellBridge.invokeCommand(window)('split_window_state', { startupLayout: id });
    }

    _splitHasCachedSessions() {
        return !!this._splitLayoutKey() && !!this.sessions?.some(row => row._cachedAt);
    }

    async _splitRestoreOnLogin(sessionsRequest) {
        if (!this._canEnterSplitView()) return;
        const key = this._splitLayoutKey();
        const current = () => this._splitLayoutKey() === key && this._splitRestoreOnLoginEnabled()
            && document.getElementById('terminalView').style.display !== 'none'
            && !this._splitView && !this._splitLayoutDialog && !this._settingsActive;
        if (!current()) return;
        if (this._shellInfo.desktop_shell && (this._shellInfo.split_window_restore || this._shellInfo.split_windows)) {
            if (sessionsRequest && !this._splitHasCachedSessions() && !await sessionsRequest) {
                if (current() && !this._workspacePrimaryOffline) {
                    this._pendingSplitRestoreKey = key;
                    this.showToast(this.t('split_layout_session_list_unavailable'), 3200);
                }
                return;
            }
            if (!current()) return;
            const bridge = window.__omtShellBridge;
            let view;
            try {
                const state = this._shellInfo.split_window_restore
                    ? await bridge.invokeCommand(window)('split_window_state', { restore: true })
                    : { previous: this._splitSavedLayouts(key, true).slice(0, 1).map(layout => layout.id), current: [] };
                if (!current() || (!state?.startup_layout && !Array.isArray(state?.previous))) return;
                const layouts = [...new Set(state.previous || [])].filter(id => !state.current.includes(id)
                    && this._splitReadLayout(this._splitLayoutKey(id)));
                if (state.startup_layout_supported) {
                    const startup = state.startup_layout && this._splitReadLayout(this._splitLayoutKey(state.startup_layout))
                        ? state.startup_layout : null;
                    let id = startup;
                    if (!id && state.restored_window_state && (state.restored_main_layout || state.current.length)) {
                        const primary = state.restored_main_layout;
                        if (primary && !state.current.includes(primary)
                            && this._splitReadLayout(this._splitLayoutKey(primary))) {
                            id = primary;
                            const index = layouts.indexOf(primary);
                            if (index >= 0) layouts.splice(index, 1);
                        }
                    } else if (!id) {
                        id = layouts.shift() || (!state.current.length && this._splitNewLayoutId());
                    }
                    if (id) {
                        const saved = this._splitReadLayout(this._splitLayoutKey(id));
                        if (!current() || !this._canEnterSplitView()) return;
                        this._splitDesktopWindow = true;
                        if (!this._enterSplitView(saved, id, { inPlace: true })) {
                            this._splitDesktopWindow = false;
                            return;
                        }
                        view = this._splitView;
                        if (!startup) {
                            await this._splitSetStartupLayout(id);
                        }
                    }
                } else if (!layouts.length && !state.current.length) layouts.push(this._splitNewLayoutId());
                let failed = false;
                const stillRestoring = () => view ? this._splitView === view : current();
                for (const id of layouts) {
                    if (!stillRestoring()) break;
                    try {
                        if (!await bridge.openSplitWindow(window, this._shellInfo, id)) failed = true;
                    } catch (_) { failed = true; }
                }
                if (failed && stillRestoring()) this.showToast(this.t('split_layout_auto_restore_failed'), 3200);
            } catch (_) {
                if (view && this._splitView === view) {
                    this._splitDesktopWindow = false;
                    this._leaveSplitView();
                }
                if (current()) this.showToast(this.t('split_layout_auto_restore_failed'), 3200);
            }
            return;
        }
        // Older desktop shells have no way to request a specific saved layout
        // in a new window. Resume in place, as on tablets.
        const mobile = this._splitUsesMobileViews();
        const workspace = mobile ? this._splitReadMobileWorkspace() : null;
        const saved = mobile
            ? this._splitSavedLayouts(key, true)[0]
            : this._splitReadLayout(key);
        if ((workspace?.ids.length || saved) && !this._splitHasCachedSessions() && !await sessionsRequest) {
            if (current()) this.showToast(this.t('split_layout_session_list_unavailable'), 3200);
            return;
        }
        if (!current()) return;
        if (mobile ? this._splitRestoreMobileWorkspace(workspace) || this._enterSplitView(saved?.saved, saved?.id)
            : this._enterSplitView(saved)) this._hideStartupLoading();
    }

    _splitSavedLayouts(base, multiple, opening = false) {
        if (!base) return [];
        const keys = [base];
        if (multiple) {
            try {
                for (let index = 0; index < localStorage.length; index++) {
                    const key = localStorage.key(index);
                    if (key?.startsWith(base + ':') && /^[a-f\d]{32}$/i.test(key.slice(base.length + 1))) keys.push(key);
                }
            } catch (_) { /* Keep the legacy key when enumeration is unavailable. */ }
        }
        return keys.map(storageKey => ({
            storageKey, id: storageKey === base ? 'legacy' : storageKey.slice(base.length + 1),
            saved: this._splitReadLayout(storageKey),
        })).filter(({ saved }) => saved && Boolean(saved.opening) === opening && (saved.updatedAt || saved.positions.length
            || saved.columns !== 2 || saved.rows !== 2))
            .sort((a, b) => (b.saved.updatedAt || 0) - (a.saved.updatedAt || 0));
    }

    async _startSplitView(sessionsReady = false) {
        if (this._splitView || this._splitLayoutDialog || this._splitRestoringLayout) return false;
        const base = this._splitLayoutKey();
        const requested = this._splitDesktopWindow && this._shellInfo?.split_windows
            ? new URLSearchParams(location.search).get('splitLayout') : null;
        let layoutId = requested === 'legacy' || /^[a-f\d]{32}$/i.test(requested || '') ? requested : null;
        let saved;
        if (layoutId) {
            saved = this._splitReadLayout(this._splitLayoutKey(layoutId));
        } else {
            const layouts = this._splitSavedLayouts(base, this._splitUsesMobileViews())
                .filter(({ id }) => !this._splitMobileViews?.has(id)).slice(0, 10);
            if (!layouts.length) return this._enterSplitView();
            const chosen = await this._splitChooseLayout(layouts);
            if (!chosen || this._splitLayoutKey() !== base) return false;
            if (chosen === 'new') return this._enterSplitView();
            saved = chosen.saved;
            if (this._splitUsesMobileViews()) layoutId = chosen.id;
        }
        // A failed request must not turn a saved layout into an empty one.
        this._splitRestoringLayout = true;
        try {
            if (saved && !sessionsReady && !this._splitHasCachedSessions() && !await this.fetchSessions()) {
                this.showToast(this.t('split_layout_session_list_unavailable'), 3200);
                return false;
            }
            if (this._splitLayoutKey() !== base) return false;
            return this._enterSplitView(saved, layoutId);
        } finally {
            this._splitRestoringLayout = false;
        }
    }

    async _splitChooseLayout(layouts, history = null) {
        const dialog = this._splitLayoutDialog = this._splitElement('dialog', 'modal-content split-layout-dialog');
        const title = this._splitElement('h3', '', this.t(history ? 'split_history' : 'split_layout_prompt'));
        title.id = 'splitLayoutTitle';
        dialog.setAttribute('aria-labelledby', title.id);
        const header = this._splitElement('div', 'split-layout-header');
        header.append(title, this._splitToolbarIconButton('close', 'cancel', () => dialog.close(), 'split-layout-dismiss'));
        let choice = null;
        const choose = value => { choice = value; dialog.close(); };
        const list = this._splitElement('div', 'split-layout-list');
        if (history) dialog.classList.add('split-history-dialog');
        let selected = layouts[0] || null;
        const accountKey = this._splitLayoutKey();
        const rowsByLayout = new Map();
        const select = layout => {
            selected = layout;
            for (const [item, row] of rowsByLayout) row.setAttribute('aria-pressed', String(item === layout));
            resume.disabled = !layout;
        };
        for (const layout of layouts) {
            const { saved, storageKey } = layout;
            const row = this._splitButton('', () => select(layout), 'split-layout-row');
            rowsByLayout.set(layout, row);
            row.setAttribute('aria-pressed', String(layout === selected));
            const preview = this._splitElement('span', 'split-layout-preview');
            preview.setAttribute('aria-hidden', 'true');
            const columns = this._splitGridSize(saved.columns);
            const rows = this._splitGridSize(saved.rows);
            preview.style.gridTemplateColumns = this._splitTrackTemplate(this._splitTrackWeights(saved.columnWeights, columns), '0px');
            preview.style.gridTemplateRows = this._splitTrackTemplate(this._splitTrackWeights(saved.rowWeights, rows), '0px');
            for (const p of saved.positions.slice(0, 36)) {
                if (!p || p.minimized || ![p.col, p.row, p.width, p.height].every(Number.isInteger)
                    || p.col < 0 || p.row < 0 || p.width < 1 || p.height < 1
                    || p.col + p.width > columns || p.row + p.height > rows) continue;
                const tile = this._splitElement('span', p.sid === saved.active ? 'active' : '');
                tile.style.gridColumn = `${p.col + 1} / span ${p.width}`;
                tile.style.gridRow = `${p.row + 1} / span ${p.height}`;
                preview.append(tile);
            }
            const text = this._splitElement('span', 'split-layout-text');
            const date = new Date(saved.updatedAt || 0);
            const time = saved.updatedAt && Number.isFinite(date.getTime())
                ? date.toLocaleString(document.documentElement.lang || undefined, { dateStyle: 'medium', timeStyle: history ? 'medium' : 'short' })
                : this.t('split_layout_time_unknown');
            const name = this._splitLayoutName(saved.name, saved.createdAt ?? saved.updatedAt);
            text.append(this._splitElement('strong', '', name),
                this._splitElement('span', '', `${columns} × ${rows} · ${this.t('split_history_count', { count: saved.positions.length })} · ${time}`));
            row.append(preview, text);
            if (history) {
                const names = saved.positions.map(p => this.sessions?.find(s => s.id === p.sid)?.name).filter(Boolean);
                if (names.length) text.append(this._splitElement('span', '', names.join(' · ')));
                list.append(row);
                continue;
            }
            const item = this._splitElement('div', 'split-layout-item');
            const remove = this._splitToolbarIconButton('close', 'delete', async () => {
                if (!await this._splitConfirmLayoutDelete(name) || this._splitLayoutKey() !== accountKey) return;
                try {
                    this._splitArchiveLegacy(accountKey, layout.id, this._splitReadLayout(storageKey));
                    localStorage.removeItem(storageKey);
                } catch (_) {
                    this.showToast(this.t('settings_local_save_failed'));
                    return;
                }
                rowsByLayout.delete(layout);
                item.remove();
                if (selected === layout) select(rowsByLayout.keys().next().value || null);
                (rowsByLayout.get(selected) || fresh).focus();
            }, 'split-layout-remove');
            remove.title = this.t('split_layout_delete', { name });
            remove.setAttribute('aria-label', remove.title);
            item.append(row, remove);
            list.append(item);
        }
        const actions = this._splitElement('div', 'modal-actions');
        const fresh = this._splitElement('button', 'modal-btn', this.t('split_layout_new'));
        fresh.type = 'button';
        fresh.addEventListener('click', () => choose('new'));
        const resume = this._splitElement('button', 'modal-btn primary', this.t(history ? 'split_history_restore' : 'split_layout_resume'));
        resume.type = 'button';
        resume.autofocus = true;
        resume.disabled = !selected;
        resume.addEventListener('click', () => choose(selected));
        if (history) {
            if (history.newer) actions.append(this._splitButton(this.t('split_history_newer'), () => choose('newer'), 'modal-btn'));
            if (history.older) actions.append(this._splitButton(this.t('split_history_older'), () => choose('older'), 'modal-btn'));
            dialog.append(header, this._splitElement('p', 'st-row-desc', this.t('split_history_hint')));
        } else {
            actions.append(fresh);
            dialog.append(header);
        }
        actions.append(resume);
        dialog.append(list, actions);
        dialog.addEventListener('click', event => {
            if (event.target !== dialog) return;
            const { left, right, top, bottom } = dialog.getBoundingClientRect();
            if (event.clientX < left || event.clientX > right || event.clientY < top || event.clientY > bottom) {
                dialog.close();
            }
        });
        this._dismissTransientMenusForDialog();
        document.body.append(dialog);
        const unregister = this._registerPopupEscape(dialog, () => dialog.close());
        try {
            await new Promise(resolve => {
                dialog.addEventListener('close', resolve, { once: true });
                dialog.showModal();
            });
            return choice;
        } finally {
            unregister();
            dialog.remove();
            this._splitLayoutDialog = null;
        }
    }

    async _splitConfirmLayoutDelete(name) {
        const dialog = this._splitElement('dialog', 'modal-content split-layout-dialog');
        const title = this._splitElement('h3', '', this.t('split_layout_delete', { name }));
        title.id = 'splitLayoutDeleteTitle';
        dialog.setAttribute('aria-labelledby', title.id);
        const actions = this._splitElement('div', 'modal-actions');
        const cancel = this._splitElement('button', 'modal-btn', this.t('cancel'));
        cancel.autofocus = true;
        cancel.addEventListener('click', () => dialog.close());
        const confirm = this._splitElement('button', 'modal-btn danger-solid', this.t('delete'));
        confirm.addEventListener('click', () => dialog.close('delete'));
        actions.append(cancel, confirm);
        dialog.append(title, this._splitElement('p', '', this.t('split_layout_delete_body')), actions);
        document.body.append(dialog);
        const unregister = this._registerPopupEscape(dialog, () => dialog.close());
        try {
            await new Promise(resolve => {
                dialog.addEventListener('close', resolve, { once: true });
                dialog.showModal();
            });
            return dialog.returnValue === 'delete';
        } finally {
            unregister();
            dialog.remove();
        }
    }

    _splitRestorePendingPanes() {
        const view = this._splitView;
        if (!view?.pendingPositions?.size || view.swap || view.createSlot
            || !view.storageKey || view.storageKey !== this._splitLayoutKey(view.layoutId)) return;
        const added = [];
        for (const [sid, position] of view.pendingPositions) {
            if (!this._splitSession(sid)) continue;
            if (this._splitAddPane(sid, position, false)) added.push(view.panes.get(sid));
        }
        if (!added.length) return;
        this._splitRenderGrid();
        if (!this.currentSessionId) this._splitActivate(this._splitNextVisible());
        if (!view.connection.live && !view.connection.releasing) view.connection.live = this.currentSessionId;
        for (const pane of added) this._splitOpen(pane);
        this._splitSaveLayout(view);
    }

    _splitHistoryWarning() {
        if (this._splitHistoryWarned) return;
        this._splitHistoryWarned = true;
        this.showToast(this.t('split_history_failed'), 6000);
    }

    _splitHistoryTransaction(mode, start) {
        return new Promise((resolve, reject) => {
            const request = indexedDB.open('omt_split_history_v1', 1);
            request.onupgradeneeded = () => request.result.createObjectStore('layouts');
            request.onerror = () => reject(request.error);
            request.onblocked = () => reject(new Error('Split history database blocked'));
            request.onsuccess = () => {
                const db = request.result;
                try {
                    const tx = db.transaction('layouts', mode);
                    tx.oncomplete = () => resolve();
                    tx.onabort = () => reject(tx.error);
                    start(tx.objectStore('layouts'));
                } catch (error) {
                    reject(error);
                } finally {
                    db.close();
                }
            };
        });
    }

    _splitHistoryValid(saved) {
        return Array.isArray(saved?.positions) && saved.positions.length > 0
            && saved.columns === this._splitGridSize(saved.columns)
            && saved.rows === this._splitGridSize(saved.rows)
            && saved.positions.every(p => typeof p?.sid === 'string' && p.sid
                && (p.minimized || this._splitWithinGrid(p, saved.columns, saved.rows)));
    }

    _splitArchiveLegacy(scope, id, saved) {
        if (!saved || saved.revision || saved.opening) return;
        const updatedAt = Number.isFinite(saved.updatedAt) ? saved.updatedAt : 0;
        return this._splitArchive(scope, id, { ...saved, updatedAt, revision: 'legacy-' + id + '-' + updatedAt });
    }

    _splitArchive(scope, id, saved) {
        if (!this._splitHistoryValid(saved)) return;
        const storageKey = scope + ':pending:' + saved.revision;
        const record = { id, saved };
        localStorage.setItem(storageKey, JSON.stringify(record));
        return this._splitCommitArchive(scope, storageKey, record);
    }

    async _splitCommitArchive(scope, storageKey, record) {
        const { updatedAt, revision } = record.saved;
        try {
            await this._splitHistoryTransaction('readwrite', store => {
                const key = [scope, updatedAt, revision];
                const existing = store.getKey(key);
                existing.onsuccess = () => {
                    if (existing.result === undefined) store.add(record, key);
                };
            });
            localStorage.removeItem(storageKey);
        } catch (_) {
            this._splitHistoryWarning();
        }
    }

    _splitPendingArchives(scope) {
        const records = [];
        for (const storageKey of Object.keys(localStorage)) {
            if (!storageKey.startsWith(scope + ':pending:')) continue;
            try {
                const record = JSON.parse(localStorage.getItem(storageKey));
                if (this._splitHistoryValid(record?.saved)) records.push({ storageKey, record });
            } catch (_) { this._splitHistoryWarning(); }
        }
        return records;
    }

    async _splitRecoverArchives() {
        const scope = this._splitLayoutKey();
        if (!scope) return;
        try {
            const pending = this._splitPendingArchives(scope).map(({ storageKey, record }) =>
                this._splitCommitArchive(scope, storageKey, record));
            for (const { id, saved } of this._splitSavedLayouts(scope, true)) {
                if (!saved.revision) pending.push(this._splitArchiveLegacy(scope, id, saved));
            }
            await Promise.all(pending);
        } catch (_) { this._splitHistoryWarning(); }
    }

    async _splitHistoryPage(scope, before) {
        const records = new Map();
        const collect = record => {
            const saved = record?.saved;
            if (!this._splitHistoryValid(saved) || !Number.isFinite(saved.updatedAt) || typeof saved.revision !== 'string') return;
            if (before && (saved.updatedAt > before.updatedAt
                || (saved.updatedAt === before.updatedAt && saved.revision >= before.revision))) return;
            records.set(saved.revision, record);
        };
        try {
            for (const { record } of this._splitPendingArchives(scope)) collect(record);
            const range = IDBKeyRange.bound([scope], before
                ? [scope, before.updatedAt, before.revision] : [scope, []], false, true);
            await this._splitHistoryTransaction('readonly', store => {
                let count = 0;
                const request = store.openCursor(range, 'prev');
                request.onsuccess = () => {
                    const cursor = request.result;
                    if (!cursor) return;
                    collect(cursor.value);
                    if (this._splitHistoryValid(cursor.value?.saved)) count++;
                    if (count < 31) cursor.continue();
                };
            });
        } catch (_) { this._splitHistoryWarning(); }
        return [...records.values()].sort(({ saved: a }, { saved: b }) =>
            b.updatedAt - a.updatedAt || (a.revision < b.revision ? 1 : -1)).slice(0, 31);
    }

    async _splitOpenHistory() {
        const scope = this._splitLayoutKey();
        if (!scope || this._splitLayoutDialog) return;
        let before;
        const pages = [];
        while (this._splitLayoutKey() === scope) {
            const records = await this._splitHistoryPage(scope, before);
            if (this._splitLayoutKey() !== scope || this._splitLayoutDialog) return;
            if (!records.length) return this.showToast(this.t(this._splitHistoryWarned ? 'split_history_failed' : 'split_history_empty'), 3200);
            const choice = await this._splitChooseLayout(records.slice(0, 30),
                { older: records.length > 30, newer: pages.length > 0 });
            if (!choice || this._splitLayoutKey() !== scope) return;
            if (choice === 'older') {
                pages.push(before);
                before = records[29].saved;
            } else if (choice === 'newer') {
                before = pages.pop();
            } else {
                return this._splitRestoreCopy(choice.saved);
            }
        }
    }

    async _splitRestoreCopy(saved) {
        const id = this._splitNewLayoutId();
        const storageKey = this._splitLayoutKey(id);
        const now = Date.now();
        const copy = { ...saved, createdAt: now, updatedAt: now, revision: this._splitNewLayoutId() };
        try {
            this._splitArchive(this._splitLayoutKey(), id, copy);
            localStorage.setItem(storageKey, JSON.stringify(copy));
        } catch (_) {
            this._splitHistoryWarning();
            return;
        }
        if (this._shellInfo.split_windows) {
            try {
                if (await window.__omtShellBridge.openSplitWindow(window, this._shellInfo, id)) return;
            } catch (_) { /* The copy remains available in the layout picker. */ }
            this.showToast(this.t('split_history_copy_saved'), 4000);
            return;
        }
        if (this._settingsActive) this.toggleSettings();
        if (this._settingsActive) return;
        if (this._splitMobileViews && this._splitUsesMobileViews()) {
            if (this._splitCreateMobileView(copy, id)) return;
        } else if (!this._splitView && this._enterSplitView(copy, id)) return;
        this.showToast(this.t('split_history_copy_saved'), 4000);
    }

    _splitSaveLayout(view = this._splitView, { opening = false } = {}) {
        if (view?.swap || !view?.storageKey || view.storageKey !== this._splitLayoutKey(view.layoutId)) return;
        const { columns, rows, columnWeights, rowWeights, panes, name, createdAt } = view;
        const positions = Array.from(panes.values(), ({ sid, col, row, width, height, minimized }) => {
            const sess = Array.isArray(this.sessions) ? this._splitSession(sid) : null;
            const entry = { sid, col, row, width, height, minimized };
            const paneName = (sess && typeof this._splitName === 'function' && typeof this._sessionBaseName === 'function')
                ? this._splitName(sid)
                : (sess?.name || '');
            if (paneName) entry.name = paneName;
            if (sess?.session_kind) entry.kind = sess.session_kind;
            if (sess?.session_kind === 'page' && sess?.url) entry.url = sess.url;
            return entry;
        });
        for (const [sid, position] of view.pendingPositions || []) {
            if (panes.has(sid) || (!position.minimized && (this._splitOccupant(view, position)
                || !this._splitWithinGrid(position, columns, rows)))) {
                view.pendingPositions.delete(sid);
            } else positions.push(position);
        }
        const active = view === this._splitView ? this.currentSessionId : view.activeSessionId;
        const resumeSlots = Array.from(view.resumeSlots?.values() || []);
        const layout = { columns, rows, columnWeights, rowWeights, positions, resumeSlots, active, name, createdAt };
        const content = JSON.stringify(layout);
        if (content === view.lastSaved) return;
        const structure = JSON.stringify({
            ...layout, active: undefined,
            positions: positions.map(({ sid, col, row, width, height, minimized }) =>
                [sid, col, row, width, height, !!minimized]).sort((a, b) => String(a[0]).localeCompare(String(b[0]))),
        });
        if (structure === view.openingStructure) return;
        try {
            if (opening) {
                view.openingStructure = structure;
                if (view.layoutId && !this._splitReadLayout(view.storageKey)) {
                    localStorage.setItem(view.storageKey, JSON.stringify({ ...layout, opening: true, updatedAt: Date.now() }));
                }
                if (view.layoutId) void this._splitPruneRecentLayouts(view, true);
                return;
            }
            // A saved view can be deleted from another window while still open here.
            if (view.lastSaved != null && localStorage.getItem(view.storageKey) == null) {
                view.storageKey = null;
                return;
            }
            const scope = this._splitLayoutKey();
            const id = view.layoutId || 'legacy';
            const previous = this._splitReadLayout(view.storageKey);
            this._splitArchiveLegacy(scope, id, previous);
            const changed = structure !== view.savedStructure || previous?.revision !== view.revision;
            const revision = changed ? this._splitNewLayoutId() : view.revision;
            const saved = { ...layout, revision, updatedAt: Date.now() };
            if (changed) this._splitArchive(scope, id, saved);
            localStorage.setItem(view.storageKey, JSON.stringify(saved));
            view.revision = revision;
            view.savedStructure = structure;
            view.lastSaved = content;
            view.openingStructure = null;
            if (this._splitMobileViews || ((this._splitDesktopWindow || view.inPlace) && this._shellInfo?.split_windows)) {
                void this._splitPruneRecentLayouts(view);
            }
        } catch (_) { this._splitHistoryWarning(); }
    }

    async _splitPruneRecentLayouts(view, opening = false) {
        const older = this._splitSavedLayouts(this._splitLayoutKey(), true, opening)
            .filter(({ storageKey }) => storageKey !== view.storageKey).slice(9);
        if (!older.length) return;
        try {
            const state = this._shellInfo.split_window_restore
                ? await window.__omtShellBridge.invokeCommand(window)('split_window_state') : null;
            const live = new Set([...(state?.current || []), ...(this._splitMobileViews?.keys() || [])]);
            for (const { id, storageKey, saved } of older) {
                const current = this._splitReadLayout(storageKey);
                if (!live.has(id) && this._splitLayoutKey(view.layoutId) === view.storageKey
                    && current && Boolean(current.opening) === opening && current.revision === saved.revision
                    && current.updatedAt === saved.updatedAt) {
                    this._splitArchiveLegacy(this._splitLayoutKey(), id, saved);
                    localStorage.removeItem(storageKey);
                }
            }
        } catch (_) { /* Keep the layouts if the open windows cannot be determined. */ }
    }

    _splitLayoutName(name, createdAt) {
        if (typeof name === 'string' && name.trim()) return name.trim().slice(0, 60);
        const date = new Date(createdAt);
        if (!Number.isFinite(createdAt) || !Number.isFinite(date.getTime())) return 'Split View';
        const pad = value => String(value).padStart(2, '0');
        const day = [date.getFullYear() % 100, date.getMonth() + 1, date.getDate()].map(pad).join('-');
        const time = [date.getHours(), date.getMinutes(), date.getSeconds()].map(pad).join(':');
        return `Split View #${day} ${time}`;
    }

    _splitDefaultGrid(geometry) {
        const rows = Math.min(2, geometry.rows);
        const columns = geometry.compact && rows > 1 ? 1 : Math.min(2, geometry.columns);
        return { columns, rows };
    }

    _splitGridSize(size) {
        return Number.isInteger(size) && size >= 1 && size <= 6 ? size : 2;
    }

    _splitTrackWeights(values, count) {
        return Array.isArray(values) && values.length === count
            && values.every(weight => Number.isFinite(weight) && weight > 0 && weight <= 6)
            ? values.slice() : Array(count).fill(1);
    }

    _splitTrackTemplate(weights, minimum) {
        return weights.map(weight => `minmax(${minimum}, ${weight}fr)`).join(' ');
    }

    _splitElement(tag, className, text) {
        const element = document.createElement(tag);
        element.className = className;
        if (text != null) element.textContent = text;
        return element;
    }

    _splitButton(label, click, className = '') {
        const button = this._splitElement('button', 'split-button ' + className, label);
        button.type = 'button';
        button.addEventListener('click', click);
        return button;
    }

    _enterSplitView(saved = null, layoutId = null, { inPlace = false, columns: initialColumns, rows: initialRows } = {}) {
        if (this._splitView) return false;
        const geometry = this._splitViewportGeometry();
        if (!geometry) return false;
        const root = document.getElementById('terminal');
        const area = document.getElementById('terminalArea');
        const previous = this.currentSessionId;
        const live = Object.keys(this.terminals).find(sid =>
            this.terminals[sid]?.ws?.readyState <= WebSocket.OPEN);
        const mobile = this._splitUsesMobileViews();
        const parked = mobile && this._splitMobileViews?.get(layoutId);
        if (parked) return this._splitSwitchMobileView(parked);
        if (mobile && this._splitMobileViews?.size >= 10) {
            this.showToast(this.t('split_views_limit'));
            return false;
        }
        const otherView = this._splitMobileViews?.values().next().value;
        if (mobile) layoutId ||= saved ? 'legacy' : this._splitNewLayoutId();
        const storageKey = this._splitLayoutKey(layoutId);
        const defaults = this._splitDefaultGrid(geometry);
        const columns = this._splitGridSize(saved?.columns ?? initialColumns ?? defaults.columns);
        const rows = this._splitGridSize(saved?.rows ?? initialRows ?? defaults.rows);
        if (!saved && (columns > geometry.columns || rows > geometry.rows)) {
            this.showToast(this.t('split_viewport_too_small'), 3200);
            return false;
        }
        if (mobile && (!otherView || this._splitNormalView?.visible)) this._splitParkNormalView();
        const savedTime = saved?.createdAt ?? saved?.updatedAt;
        const createdAt = Number.isFinite(savedTime) ? savedTime : Date.now();
        this._hideOverlay();
        this.closeFilesPanel?.();
        this._unmountFloatingKeyboard?.();
        const view = this._splitView = {
            columns, rows, layoutId, inPlace, createdAt, name: this._splitLayoutName(saved?.name, createdAt),
            columnWeights: this._splitTrackWeights(saved?.columnWeights, columns),
            rowWeights: this._splitTrackWeights(saved?.rowWeights, rows),
            dividers: [],
            panes: new Map(), empty: new Map(), filePanels: new Map(), subTermPanels: new Map(), resumeSlots: new Map(), storageKey: null, previous,
            filesLayer: this._splitElement('div', 'split-files-layer'),
            connection: otherView?.connection || {
                restricted: this._shellBillingActive && this._billingTierUnderQuota(),
                live: live || previous,
            },
            grid: this._splitElement('div', 'split-grid'),
            toolbar: this._splitElement('div', 'split-toolbar'),
        };
        if (mobile) {
            this._splitMobileViews ||= new Map();
            this._splitMobileViews.set(layoutId, view);
        }
        if (this._frozen) this._unfreeze();
        this._hideTerminalSelectionOverlay?.();
        this.switchView('terminal');
        document.body.classList.add('omt-split-active');
        root.style.display = 'block';
        this._splitPlaceToolbar(view);
        area.append(view.filesLayer);
        root.append(view.grid);
        view.sidebar = document.getElementById('sidebar');
        view.sidebar.classList.remove('collapsed');
        this._splitBuildToolbar(view);
        this._splitBuildSessions(view, area);
        this.closeMenu();
        this._syncSplitEntryPoint();
        this.setSessionLabel('');
        this._splitApplyGeometry(view, geometry);
        if (Array.isArray(saved?.resumeSlots)) {
            for (const slot of saved.resumeSlots.slice(0, 36)) {
                if (slot && this._splitSession(slot.sid) && this._splitWithinGrid(slot, columns, rows)) {
                    view.resumeSlots.set(slot.row + ':' + slot.col, slot);
                }
            }
        }
        if (Array.isArray(saved?.positions)) {
            for (const position of saved.positions.slice(0, 36)) {
                if (!position?.sid) continue;
                if (!this._splitSession(position.sid)) {
                    (view.pendingPositions ||= new Map()).set(position.sid, position);
                } else this._splitAddPane(position.sid, position, false);
            }
        }
        if (!saved && previous && !view.panes.has(previous)) {
            const slot = this._splitFirstSlot(1, 1);
            if (slot) this._splitAddPane(previous, slot, false);
        }
        if (!otherView && view.connection.restricted && live && !view.panes.has(live)
            && live !== this._splitNormalView?.activeSessionId) {
            const slot = saved ? null : this._splitFirstSlot(1, 1);
            this._splitAddPane(live, slot || { col: 0, row: 0, width: 1, height: 1, minimized: true }, false);
        }
        for (const dialog of document.body.querySelectorAll(':scope > [data-session-dialog-id]')) {
            dialog._closeSessionPopup?.();
        }
        if (!otherView) {
            for (const sid of Object.keys(this.terminals)) {
                if (!view.panes.has(sid) && sid !== this._splitNormalView?.activeSessionId) this._splitDetach(sid);
            }
        }
        const connection = view.connection;
        if (!this._splitViewForSession(connection.live) && connection.live !== this._splitNormalView?.activeSessionId) {
            connection.live = null;
        }
        if (connection.restricted) {
            if (!connection.releasing) connection.live ||= view.panes.keys().next().value || null;
            for (const sid of view.panes.keys()) {
                if (sid !== connection.live) this._splitDetach(sid);
            }
        }
        this._splitRenderGrid();
        const active = view.panes.get(saved?.active);
        this._splitActivate(active && !active.minimized ? active.sid : this._splitNextVisible());
        for (const pane of view.panes.values()) this._splitOpen(pane);
        this._updateP2pRelayBlockedBanner?.();
        this._updateOutputWatchdogBanner?.();
        this._splitObserveWindowSize(view);
        if (this._shellInfo?.mobile_shell && this._splitKeyboardEnabled()) this._splitToggleKeyboard();
        view.storageKey = storageKey;
        this._splitSaveLayout(view, { opening: true });
        this._splitSaveMobileWorkspace();
        return true;
    }

    _splitParkNormalView() {
        let normal = this._splitNormalView;
        if (!normal) {
            normal = this._splitNormalView = { visible: true };
            normal.viewsToggle = this._splitButton(this.t('split_views') + ' ▾',
                event => this._splitOpenMobileViewMenu(normal, event), 'split-views-toggle normal-views-toggle');
            normal.viewsToggle.setAttribute('aria-expanded', 'false');
            normal.viewsToggle.hidden = true;
            normal.viewsList = this._splitElement('div', 'split-active-views');
            document.getElementById('headerControls').append(normal.viewsToggle, normal.viewsList);
        }
        normal.activeSessionId = this.currentSessionId;
        normal.activeFilesPage = this._getFilesInstance?.(normal.activeSessionId)?.activeView === 'files';
        normal.visible = false;
        normal.viewsToggle.hidden = true;
        normal.closeControlPopup?.();
        const root = document.getElementById('terminal');
        const parkedEntry = this.terminals?.[normal.activeSessionId];
        if (parkedEntry?.el && parkedEntry.el.parentNode === root) {
            parkedEntry.el.style.display = 'none';
        }
        this._saveInputboxDraft?.(normal.activeSessionId);
        this._saveInputboxState?.(normal.activeSessionId);
        if (this._filesPanelOpen) this._hideFilesPanelForSessionSwitch();
        else if (this._activeFilesSessionId) this._deactivateFilesInstance();
        const connection = this._splitMobileViews?.values().next().value?.connection;
        if (connection?.restricted) {
            const live = Object.keys(this.terminals).find(sid => this.terminals[sid]?.ws?.readyState <= WebSocket.OPEN);
            connection.live = live || (this.terminals[connection.live]?.userDetached ? null : connection.live);
        }
        this.cancelKeyboardHolds?.();
    }

    _splitMountNormalView(connection, sessionId) {
        const normal = this._splitNormalView;
        const sid = sessionId || normal.activeSessionId;
        normal.visible = true;
        normal.viewsToggle.hidden = !this._splitMobileViews.size;
        this._splitRestoreNormalChrome();
        const files = this._getFilesInstance?.(sid);
        if (files && sid === normal.activeSessionId) files.activeView = normal.activeFilesPage ? 'files' : 'terminal';
        this._splitRestoreNormalSession(sid, { attach: !!sessionId || !connection.restricted
            || this._liveTerminalStreams(sid) === 0 });
        this._splitSaveMobileWorkspace();
    }

    _splitDiscardNormalView() {
        const normal = this._splitNormalView;
        normal?.closeControlPopup?.();
        normal?.viewsToggle.remove();
        normal?.viewsList.remove();
        this._splitNormalView = null;
    }

    _splitReadMobileWorkspace() {
        const storageKey = this._splitLayoutKey('workspace');
        if (!storageKey) return null;
        try {
            const state = JSON.parse(localStorage.getItem(storageKey));
            if (!Array.isArray(state?.ids)) return null;
            const ids = [...new Set(state.ids.filter(id => id === 'legacy'
                || (typeof id === 'string' && /^[a-f\d]{32}$/i.test(id))))].slice(0, 10);
            return ids.length ? { ids, active: state.active, normal: state.normal } : null;
        } catch (_) {
            return null;
        }
    }

    _splitSaveMobileWorkspace() {
        const storageKey = this._splitLayoutKey('workspace');
        if (!storageKey || !this._splitMobileViews) return;
        try {
            const ids = Array.from(this._splitMobileViews.keys());
            const normal = this._splitNormalView;
            if (ids.length) localStorage.setItem(storageKey, JSON.stringify({
                ids, active: normal?.visible ? 'normal' : this._splitView?.layoutId,
                normal: normal?.visible ? this.currentSessionId : normal?.activeSessionId,
            }));
            else localStorage.removeItem(storageKey);
        } catch (_) { /* Layouts remain usable without local storage. */ }
    }

    _splitRestoreMobileWorkspace(state) {
        if (!this._splitUsesMobileViews() || !Array.isArray(state?.ids)) return false;
        const records = state.ids.slice(0, 10).map(id => {
            if (id !== 'legacy' && !(typeof id === 'string' && /^[a-f\d]{32}$/i.test(id))) return null;
            const saved = this._splitReadLayout(this._splitLayoutKey(id));
            return saved && { id, saved };
        }).filter(Boolean);
        const first = records.find(record => record.id === state.active) || records[0];
        if (!first || !this._enterSplitView(first.saved, first.id)) return false;
        if (this._splitNormalView && typeof state.normal === 'string' && this._splitSession(state.normal)) {
            this._splitNormalView.activeSessionId = state.normal;
        }
        const initial = this._splitView;
        for (const record of records) {
            if (record !== first && !this._splitMobileViews.has(record.id)) this._splitCreateMobileView(record.saved, record.id);
        }
        if (this._splitView !== initial) this._splitSwitchMobileView(initial);
        if (state.active === 'normal' && this._splitNormalView) this._splitSwitchMobileView(this._splitNormalView);
        this._splitSaveMobileWorkspace();
        return true;
    }

    _splitParkMobileView(view) {
        this._splitSaveLayout(view);
        view.activeSessionId = this.currentSessionId;
        view.activeFilesId = this._activeFilesSessionId;
        view.cancelPaneDrag?.();
        view.cancelDividerDrag?.();
        this._splitEndPaneExpansion(view, false);
        this._splitCloseControlPopup();
        this._splitCloseMinimized();
        this._splitSetSessionsOpen(view, false);
        this._splitCancelCellPick(view, false);
        this.closeNavDropdown();
        this.closeMenu();
        this._closeContextMenu?.();
        this._hideFileDriveMenu?.();
        this._hideTerminalSelectionOverlay?.();
        this.cancelKeyboardHolds?.();
        view.broadcast?.close();
        this._closePageCreateDialog?.();
        view.titleTooltip?.remove();
        view.flights?.forEach(flight => flight.cancel());
        view.pulse?.cancel();
        // These controls are shared by every view. The grids and Files
        // windows stay mounted, including pending transfer and trust UI.
        view.showKeyboardOnReturn = this._floatingKeyboard?.view === view;
        if (view.showKeyboardOnReturn) this._unmountFloatingKeyboard();
        document.getElementById('sidebarResizeHandle').before(view.sidebar);
        view.gearHome.append(view.gear);
        view.toolbar.remove();
        view.gearLayout.remove();
        view.sessionsWindow.remove();
        view.cellPrompt.remove();
        view.grid.hidden = true;
        view.filesLayer.hidden = true;
        this._activeFilesSessionId = null;
        this.currentSessionId = null;
        this.term = null;
        this.fitAddon = null;
        this._splitView = null;
    }

    _splitMountMobileView(view) {
        const fromNormal = this._splitNormalView?.visible;
        if (fromNormal) {
            this._splitParkNormalView();
            this._hideOverlay();
        }
        this._splitView = view;
        document.body.classList.add('omt-split-active');
        const root = document.getElementById('terminal');
        const area = root.parentElement;
        root.style.display = 'block';
        if (fromNormal) this.switchView('terminal');
        this._splitPlaceToolbar(view);
        area.append(view.sessionsWindow, view.cellPrompt);
        view.sessionsWindow.insertBefore(view.sidebar, view.sessionsWindow.lastElementChild);
        view.toolbar.append(view.gear);
        document.getElementById('menuSessionInfo').before(view.gearLayout);
        view.grid.hidden = false;
        view.filesLayer.hidden = false;
        this._unmountFloatingKeyboard?.();
        for (const pane of view.panes.values()) {
            const entry = this.terminals[pane.sid];
            if (!entry?.el) continue;
            if (entry.el.parentNode !== pane.terminal) pane.terminal.append(entry.el);
            entry.el.style.display = '';
            this.applyFontSettings(pane.sid);
        }
        for (const panel of view.filePanels.values()) {
            if (panel.files.root.parentNode === panel.body) continue;
            this._splitFilesControlIds(panel.files.root, panel.controlIdPrefix);
            panel.body.append(panel.files.root);
        }
        this._activeFilesSessionId = view.filePanels.has(view.activeFilesId)
            ? view.activeFilesId : Array.from(view.filePanels.keys()).at(-1) || null;
        document.title = view.name;
        this._splitApplyGeometry(view, this._splitViewportGeometry() || view.geometry);
        this._splitActivate(view.panes.get(view.activeSessionId)?.minimized === false
            ? view.activeSessionId : this._splitNextVisible());
        if (fromNormal) this._splitRefreshEntitlement();
        this._splitRenderGrid();
        if (view.showKeyboardOnReturn) this._splitToggleKeyboard();
        for (const pane of view.panes.values()) {
            if (!pane.minimized) this._requestTerminalFit(pane.sid, 'split-view-visible');
        }
        this._updateP2pRelayBlockedBanner?.();
        this._updateOutputWatchdogBanner?.();
        this._splitSaveMobileWorkspace();
    }

    _splitSwitchMobileView(view, sessionId) {
        const current = this._splitView;
        if (view === current || view?.visible) {
            this._splitCloseControlPopup();
            return true;
        }
        const normal = view === this._splitNormalView;
        if ((!normal && !this._splitMobileViews?.has(view.layoutId)) || !this._splitCanSwitchMobileView()) return false;
        if (current) this._splitParkMobileView(current);
        if (normal) this._splitMountNormalView(current.connection, sessionId);
        else this._splitMountMobileView(view);
        return true;
    }

    _splitCanSwitchMobileView() {
        const view = this._splitView;
        return view ? !view.expandedPane && !view.createSlot && !view.connection.transferring
            : !!this._splitNormalView?.visible;
    }

    _splitCreateMobileView(saved = null, id = null) {
        const current = this._splitView;
        if (!this._splitCanSwitchMobileView() || this._splitMobileViews.size >= 10) return false;
        if (current) this._splitParkMobileView(current);
        if (this._enterSplitView(saved, id)) return true;
        if (current) this._splitMountMobileView(current);
        return false;
    }

    _splitCloseMobileView() {
        const current = this._splitView;
        const normal = this._splitNormalView;
        if (!normal) {
            this._leaveSplitView();
            return;
        }
        if (!this._splitCanSwitchMobileView()) return;
        this._splitParkMobileView(current);
        this._splitDisposeView(current, normal.activeSessionId);
        this._splitMobileViews.delete(current.layoutId);
        const next = Array.from(this._splitMobileViews.values()).at(-1);
        if (next) this._splitMountMobileView(next);
        else {
            this._splitMountNormalView(current.connection);
            this._splitMobileViews = null;
            this._splitDiscardNormalView();
        }
    }

    _splitOpenMobileViewMenu(view, event) {
        const splitViews = Array.from(this._splitMobileViews.values());
        const views = this._splitNormalView ? [this._splitNormalView, ...splitViews] : splitViews;
        const canSwitch = this._splitCanSwitchMobileView();
        view.viewsList.replaceChildren(...views.map(item => {
            const name = item === this._splitNormalView ? this.t('split_startup_normal_view') : item.name;
            const button = this._splitButton(name, () => {
                if (this._splitSwitchMobileView(item)) item.viewsToggle.focus({ preventScroll: true });
            }, 'split-layout-row');
            button.title = name;
            button.setAttribute('aria-current', String(item === view));
            button.disabled = item !== view && !canSwitch;
            return button;
        }));
        const atLimit = splitViews.length >= 10;
        const add = this._splitButton(this.t('split_layout_add_view'), () => {
            if (this._splitCreateMobileView()) this._splitView.viewsToggle.focus({ preventScroll: true });
        }, 'split-view-add');
        add.disabled = atLimit || !canSwitch;
        view.viewsList.append(add);
        if (atLimit) view.viewsList.append(this._splitElement('small', 'split-view-limit', this.t('split_views_limit')));
        this._splitToggleControlPopup(event, view.viewsList, view);
    }

    _leaveSplitView({ restore = true, sessionId } = {}) {
        const view = this._splitView;
        if (!view) {
            if (this._splitMobileViews) {
                for (const item of this._splitMobileViews.values()) this._splitDisposeView(item, restore ? this.currentSessionId : null);
                this._splitMobileViews = null;
                this._splitDiscardNormalView();
            }
            return;
        }
        this._splitEndPaneExpansion(view, false);
        this._splitSaveLayout();
        const active = this.currentSessionId;
        const sid = restore ? (sessionId || (view.connection.restricted ? view.connection.live : active || view.previous)) : null;
        this.closeNavDropdown();
        this._splitCloseControlPopup();
        window.__omtDropdowns.closeAll();
        this.closeMenu();
        this._splitCancelCellPick(view, false);
        this._splitSetSessionsOpen(view, false);
        if (view.createSlot) this.closeNewSessionDialog();
        document.getElementById('sidebarResizeHandle').before(view.sidebar);
        view.sidebar.classList.toggle('collapsed', this.sidebarCollapsed);
        view.sessionsWindow.remove();
        view.cellPrompt.remove();
        view.gearLayout.remove();
        view.gearHome.append(view.gear);
        this.cancelKeyboardHolds?.();
        if (this._floatingKeyboard?.view === view) this._unmountFloatingKeyboard();
        for (const item of this._splitMobileViews?.values() || [view]) this._splitDisposeView(item, sid);
        this._splitMobileViews = null;
        this._splitDiscardNormalView();
        this._splitView = null;
        if (view.inPlace) {
            this._splitDesktopWindow = false;
            if (restore && view.layoutId) this._splitSetStartupLayout('')?.catch(() => {});
        }
        this._splitRestoreNormalChrome();
        this._splitRestoreNormalSession(sid);
    }

    _splitRestoreNormalChrome() {
        const root = document.getElementById('terminal');
        root.parentElement.style.removeProperty('--split-toolbar-height');
        root.parentElement.classList.remove('split-compact', 'split-toolbar-bottom');
        document.getElementById('mainArea').style.removeProperty('--split-safe-margin');
        document.body.classList.remove('omt-split-active');
        if (!this.isNarrowViewport?.()) {
            this.sidebarCollapsed = false;
        }
        const sidebar = document.getElementById('sidebar');
        sidebar.classList.toggle('collapsed', this.sidebarCollapsed);
        this._syncSplitEntryPoint();
    }

    _splitRestoreNormalSession(sid, { attach = true } = {}) {
        const root = document.getElementById('terminal');
        this.currentSessionId = null;
        this.term = null;
        this.fitAddon = null;
        if (sid && this._splitSession(sid)) {
            const entry = this.terminals[sid];
            if (entry?.el) root.append(entry.el);
            this._splitThaw(entry);
            this.connectTerminal(sid, { attach });
        }
        else {
            document.getElementById('terminalPlaceholder').style.display = '';
            root.style.display = 'none';
            this.setSessionLabel('');
            this.setConnected(false);
        }
        this._updateP2pRelayBlockedBanner?.();
        this._updateOutputWatchdogBanner?.();
        this._updateSoftKeyboardVisibility?.();
        this._syncAllInputModes?.();
        if (sid || !this._splitMobileViews?.size) this.applyFontSettings(sid || undefined);
    }

    _splitDisposeView(view, sid = null) {
        view.cancelPaneDrag?.();
        view.cancelDividerDrag?.();
        view.resizeObserver?.disconnect();
        clearTimeout(view.resizeTimer);
        view.broadcast?.close();
        this._closePageCreateDialog?.();
        for (const sid of Array.from(view.filePanels.keys())) this._closeSplitFilesPanel(sid);
        for (const sid of Array.from(view.subTermPanels?.keys() || [])) this._closeSplitSubTermPanel(sid);
        view.filesLayer.remove();
        view.listeners.abort();
        view.flights?.forEach(flight => flight.cancel());
        view.pulse?.cancel();
        const root = document.getElementById('terminal');
        for (const pane of view.panes.values()) {
            this._splitHideStatusOverlay(pane.sid);
            for (const dialog of pane.terminal.querySelectorAll('[data-session-dialog-id]')) {
                if (pane.sid === sid) this._placeSessionDialog(dialog, document.body);
                else dialog._closeSessionPopup?.();
            }
            if (pane.sid === sid && this._downloadTasks?.get(sid)?.modal) this._downloadModalSessionId = sid;
            const entry = this.terminals[pane.sid];
            if (entry?.el?.parentNode === pane.terminal) {
                this._splitThaw(entry);
                entry.el.style.display = 'none';
                root.append(entry.el);
            }
            if (pane.sid !== sid) {
                if (view.connection.live === pane.sid) {
                    if (view.connection.restricted) this._splitTrackRelease(view, entry?.ws);
                    view.connection.live = null;
                }
                this._splitDetach(pane.sid);
            }
        }
        view.grid.remove();
        view.toolbar.remove();
    }

    _syncSplitWorkspaceTabs() {
        const view = this._splitView;
        if (!view?.sessionsWindow) return;
        view.workspaceToggle.setAttribute('aria-expanded', String(!view.sessionsWindow.hidden));
        for (const [tab, button] of Object.entries(view.workspaceButtons)) {
            button.setAttribute('aria-expanded', String(!view.sessionsWindow.hidden && this._activeTab === tab));
        }
        this._syncPeerUnreadBadges?.();
    }

    _splitSetSessionsOpen(view, open, slot = null) {
        if (open && view.expandedPane) return;
        const wasHidden = view.sessionsWindow.hidden;
        view.sessionsWindow.hidden = !open;
        view.sessionSlot = open ? slot : null;
        if (!view.sessionSlot) view.sessionPickerPosition = null;
        view.sessionsTitle.textContent = slot ? this.t('split_add_session_cell', this._splitCellLabel(slot))
            : this.t('split_sessions_window');
        this._syncSplitWorkspaceTabs();
        view.sessionsEscape?.();
        view.sessionsEscape = null;
        if (!open) {
            this.hideContextMenu();
            this.hideDeviceContextMenu();
            this._peerClosePopup?.();
            this._schedulePageBoundsSync?.();
            return;
        }
        if (wasHidden && !slot && this._activeTab === 'peers') this.openPeersTab?.();
        this._hideTerminalSelectionOverlay?.();
        this.cancelKeyboardHolds?.();
        this.closeMenu();
        this._splitPositionSessions(view);
        this._schedulePageBoundsSync?.();
        view.sessionsEscape = this._registerPopupEscape(view.sessionsWindow, () => {
            if (this._activeTab === 'peers' && this._peerMode === 'workspace' && this._peerView === 'session') {
                this.peerBackToRoster();
            } else {
                this._splitSetSessionsOpen(view, false);
                const trigger = view.geometry.compact ? view.workspaceToggle : view.workspaceButtons[this._activeTab];
                trigger?.focus({ preventScroll: true });
            }
        });
    }

    _splitBuildToolbar(view) {
        const workspaceTabs = this._splitElement('div', 'split-workspace-tabs');
        workspaceTabs.setAttribute('role', 'group');
        workspaceTabs.setAttribute('aria-label', this.t('split_sessions_window'));
        view.workspaceButtons = this._buildWorkspaceShortcutButtons(workspaceTabs, 'splitSessionsWindow',
            'split-button split-icon-button', tab => {
                if (!view.sessionsWindow.hidden && !view.sessionSlot && this._activeTab === tab) {
                    this._splitSetSessionsOpen(view, false);
                    return;
                }
                if (view.cellPick) {
                    this._splitCancelCellPick(view, false);
                    this._splitRenderGrid();
                }
                if (this._activeTab !== tab) this.switchTab(tab);
                this._splitSetSessionsOpen(view, true);
            });
        view.workspaceToggle = this._splitToolbarIconButton('workspace', 'split_sessions_window',
            () => this.toggleSidebar(), 'split-workspace-toggle');
        view.workspaceToggle.setAttribute('aria-controls', 'splitSessionsWindow');
        view.workspaceToggle.setAttribute('aria-expanded', 'false');
        view.gear = document.getElementById('headerMenu').parentElement;
        view.gearHome = view.gear.parentElement;
        const label = this._splitElement('div', 'split-workspace-label');
        const heading = this._splitElement('strong', 'split-workspace-name', view.name);
        const edit = this._splitToolbarIconButton('edit', 'split_layout_rename', () => {
            input.value = view.name;
            syncInputSize();
            form.hidden = false;
            label.classList.add('split-workspace-renaming');
            edit.disabled = true;
            input.focus({ preventScroll: true });
            input.select();
        });
        label.append(heading, edit);
        const form = this._splitElement('form', 'split-workspace-editor');
        form.hidden = true;
        const input = this._splitElement('input', 'file-path-input');
        input.type = 'text';
        input.size = 1;
        input.maxLength = 60;
        input.autocomplete = 'off';
        input.setAttribute('aria-label', this.t('split_layout_name'));
        const field = this._splitElement('div', 'split-workspace-field');
        const measure = this._splitElement('span', 'split-workspace-input-size');
        measure.setAttribute('aria-hidden', 'true');
        const syncInputSize = () => { measure.textContent = input.value + '\u00a0'; };
        input.addEventListener('input', syncInputSize);
        field.append(measure, input);
        const done = (focus = true) => {
            form.hidden = true;
            label.classList.remove('split-workspace-renaming');
            edit.disabled = false;
            if (focus) edit.focus({ preventScroll: true });
        };
        view.cancelRename = () => done(false);
        const save = this._splitToolbarIconButton('save', 'save', () => form.requestSubmit());
        const cancel = this._splitToolbarIconButton('close', 'cancel', () => done());
        form.append(field, save, cancel);
        form.addEventListener('submit', event => {
            event.preventDefault();
            view.name = this._splitLayoutName(input.value, view.createdAt);
            heading.textContent = view.name;
            document.title = view.name;
            this._splitSaveLayout();
            done();
        });
        form.addEventListener('keydown', event => {
            if (event.key !== 'Escape' || event.isComposing) return;
            event.preventDefault();
            event.stopPropagation();
            done();
        });
        view.target = this._splitElement('strong', 'split-target');
        view.identity = this._splitElement('div', 'split-workspace');
        view.layoutName = this._splitElement('div', 'split-workspace-layout');
        view.layoutName.append(label, form);
        view.identity.append(view.layoutName, view.target);
        view.gearLayout = this._splitElement('div', 'menu-section split-gear-layout');
        view.gearLayout.hidden = true;
        view.gearLayoutRow = this._splitElement('div', 'menu-item menu-readonly split-gear-layout-row');
        view.gearLayoutRow.title = this.t('split_view');
        const icon = this._splitElement('span', 'menu-check');
        icon.append(document.getElementById('splitToolbarIcons').content.querySelector('[data-icon="view"]').cloneNode(true));
        view.gearLayoutRow.append(icon);
        view.gearLayout.append(view.gearLayoutRow);
        document.getElementById('menuSessionInfo').before(view.gearLayout);
        view.quota = this._splitElement('span', 'split-quota');
        const options = this._splitElement('div', 'split-options');
        const gridOptions = this._splitElement('div', 'split-grid-options');
        view.gridTrigger = this._splitButton('', event => this._splitToggleControlPopup(event, gridOptions),
            'split-grid-trigger');
        view.gridTrigger.setAttribute('aria-expanded', 'false');
        options.append(view.gridTrigger, gridOptions);
        view.selects = this._splitGridSelects(gridOptions, view, (key, next, select) => {
            void this._splitResizeGrid(view, key, next, select);
        }, !view.toolbarAtBottom);
        const icons = document.getElementById('splitToolbarIcons').content;
        const control = (icon, label, click) => {
            const button = this._splitButton('', click, 'split-toolbar-control');
            button.title = this.t(label);
            button.setAttribute('aria-label', button.title);
            button.append(icons.querySelector(`[data-icon="${icon}"]`).cloneNode(true),
                this._splitElement('span', 'split-control-label', button.title));
            return button;
        };
        view.keyboardToggle = this._splitToolbarIconButton('keyboard', 'settings_softkb_tab',
            () => this._splitToggleKeyboard(), 'split-keyboard-toggle');
        view.clipboardToggle = this._splitToolbarIconButton('clipboard', 'kb_clipboard_title',
            () => this._splitOpenClipboard(), 'split-clipboard-toggle');
        view.minimizedToggle = control('minimized', 'split_minimized', () => {
            view.minimizedMenu.hidden = !view.minimizedMenu.hidden;
            view.minimizedToggle.setAttribute('aria-expanded', String(!view.minimizedMenu.hidden));
        });
        view.minimizedLabel = view.minimizedToggle.querySelector('.split-control-label');
        view.minimizedCount = this._splitElement('span', 'split-minimized-count');
        view.minimizedCount.setAttribute('aria-hidden', 'true');
        view.minimizedToggle.append(view.minimizedCount, this._splitElement('span', '', '▾'));
        view.minimizedToggle.classList.add('split-minimized-toggle');
        view.minimizedToggle.setAttribute('aria-expanded', 'false');
        const minimized = this._splitElement('div', 'split-minimized');
        view.minimizedMenu = this._splitElement('div', 'split-minimized-menu');
        view.minimizedMenu.hidden = true;
        minimized.append(view.minimizedToggle, view.minimizedMenu);
        view.broadcastToggle = control('broadcast', 'split_broadcast', () => this._splitOpenBroadcast());
        view.broadcastToggle.classList.add('split-broadcast-toggle');
        view.broadcastToggle.setAttribute('aria-expanded', 'false');
        view.agentToggle = control('agent', 'agent_tab_label', () => this._toggleOsanFromSplitView?.());
        view.agentToggle.classList.add('split-agent-toggle');
        view.agentToggle.title = this.t('agent_tab_title');
        view.agentToggle.setAttribute('aria-label', this.t('agent_tab_title'));
        view.agentToggle.setAttribute('aria-pressed', String(!!this._agentDocked));
        if (this._agentDocked) view.agentToggle.classList.add('is-docked');
        view.agentToggle.hidden = !this._agentEnabled?.();
        options.append(view.keyboardToggle, view.clipboardToggle, minimized, view.broadcastToggle, view.agentToggle);
        if (this._splitMobileViews) {
            view.viewsToggle = this._splitButton(this.t('split_views') + ' ▾', event => this._splitOpenMobileViewMenu(view, event),
                'split-views-toggle');
            view.viewsToggle.setAttribute('aria-expanded', 'false');
            view.viewsList = this._splitElement('div', 'split-active-views');
            options.append(view.viewsToggle, view.viewsList);
        } else if (this._shellInfo?.desktop_shell && this._shellInfo?.split_windows) {
            const addView = control('new', 'split_layout_add_view', () => this._openSplitView());
            addView.title = this.t('split_layout_prompt');
            options.append(addView);
        }
        if (!this._splitDesktopWindow) {
            options.append(control('close', this._splitMobileViews ? 'split_close_view' : 'close',
                () => this._splitMobileViews ? this._splitCloseMobileView() : this._leaveSplitView()));
        }
        if (document.documentElement.classList.contains('omt-mac-overlay')) {
            view.toolbar.setAttribute('data-tauri-drag-region', '');
            view.identity.setAttribute('data-tauri-drag-region', '');
        }
        view.toolbar.append(workspaceTabs, view.workspaceToggle, view.identity, view.quota, options, view.gear);
        window.__omtDropdowns.mountOmtDropdownsIn(options);
        this._splitAddGridIcons(view.selects);
        const closeMenu = event => {
            if (!this._splitView || this._splitView !== view) return;
            if (!minimized.contains(event.target)) this._splitCloseMinimized();
        };
        const listeners = new AbortController();
        view.listeners = listeners;
        document.addEventListener('pointerdown', closeMenu, { signal: listeners.signal });
        document.addEventListener('keydown', event => {
            if (event.key !== 'Escape' || this._splitView !== view || view.minimizedMenu.hidden) return;
            event.preventDefault();
            this._splitCloseMinimized();
            view.minimizedToggle.focus({ preventScroll: true });
        }, { signal: listeners.signal });
    }

    _splitToolbarIconButton(icon, label, click, className = '') {
        const button = this._splitButton('', click, 'split-icon-button split-toolbar-icon ' + className);
        const icons = document.getElementById('splitToolbarIcons').content;
        button.append(icons.querySelector(`[data-icon="${icon}"]`).cloneNode(true));
        button.title = this.t(label);
        button.setAttribute('aria-label', button.title);
        return button;
    }

    _splitToggleControlPopup(event, content, view = this._splitView) {
        const anchor = event.currentTarget;
        const wasOpen = view.controlPopupAnchor === anchor;
        this._splitCloseControlPopup();
        if (wasOpen) return;
        this.closeNavDropdown();
        const parent = content.parentNode;
        const next = content.nextSibling;
        const popup = this._splitElement('div', 'split-control-popup');
        popup.append(content);
        document.body.append(popup);
        anchor.setAttribute('aria-expanded', 'true');
        view.controlPopupAnchor = anchor;
        window.__omtDropdowns.placeMenu(popup, anchor, { placement: this._toolbarPosition() === 'bottom' ? 'above' : 'auto' });
        const listeners = new AbortController();
        const unregister = this._registerPopupEscape(popup, () => {
            this._splitCloseControlPopup();
            anchor.focus({ preventScroll: true });
        });
        view.closeControlPopup = () => {
            listeners.abort();
            unregister();
            window.__omtDropdowns.closeAll();
            parent.insertBefore(content, next);
            popup.remove();
            anchor.setAttribute('aria-expanded', 'false');
            view.controlPopupAnchor = null;
            view.closeControlPopup = null;
            this._schedulePageBoundsSync?.();
        };
        this._schedulePageBoundsSync?.();
        document.addEventListener('pointerdown', event => {
            const dropdown = event.target.closest('.omt-dd-menu');
            if (popup.contains(event.target) || anchor.contains(event.target)
                || (dropdown?._omtDdBtn && popup.contains(dropdown._omtDdBtn))) return;
            this._splitCloseControlPopup();
        }, { capture: true, signal: listeners.signal });
        view.grid?.parentElement?.addEventListener('scroll', () => this._splitCloseControlPopup(),
            { passive: true, signal: listeners.signal });
        window.addEventListener('resize', () => this._splitCloseControlPopup(), { signal: listeners.signal });
        window.visualViewport?.addEventListener('resize', () => this._splitCloseControlPopup(), { signal: listeners.signal });
        window.visualViewport?.addEventListener('scroll', () => this._splitCloseControlPopup(), { signal: listeners.signal });
        if (event.detail === 0) popup.querySelector('button:not(:disabled)')?.focus({ preventScroll: true });
    }

    _splitCloseControlPopup(within) {
        const view = this._splitView || this._splitNormalView;
        if (view?.closeControlPopup && (!within || within.contains(view.controlPopupAnchor))) {
            view.closeControlPopup();
        }
    }

    _splitApplyGeometry(view, geometry) {
        view.toolbar.parentElement.classList.toggle('split-compact', geometry.compact);
        if (view.geometry?.compact !== geometry.compact) {
            this._splitCloseControlPopup();
            view.cancelRename();
            view.gearLayout.hidden = !geometry.compact;
            if (geometry.compact) {
                this._splitEndPaneExpansion(view);
                view.gearLayoutRow.append(view.layoutName);
                view.gearLayout.append(view.quota);
            } else {
                view.identity.prepend(view.layoutName);
                view.gridTrigger.parentElement.before(view.quota);
            }
        }
        view.geometry = geometry;
        document.getElementById('mainArea').style.setProperty('--split-safe-margin', geometry.margin);
        if (view.toolbar.offsetHeight) {
            view.toolbar.parentElement.style.setProperty('--split-toolbar-height', view.toolbar.offsetHeight + 'px');
        }
        view.grid.style.setProperty('--split-grid-gap', geometry.gap + 'px');
        view.grid.style.setProperty('--split-cell-width', geometry.cellWidth + 'px');
        view.grid.style.setProperty('--split-cell-height', geometry.cellHeight + 'px');
        this._splitSyncGridSelects(view.selects, geometry);
        for (const panel of view.filePanels.values()) this._clampFilesPanelPosition(panel);
        for (const panel of (view.subTermPanels?.values() || [])) {
            this._clampSubTermPanelPosition(panel);
            this._scheduleSubTermFit?.(panel.sid);
        }
        this._splitPositionSessions(view);
        this._positionFloatingKeyboard?.();
    }

    _splitObserveWindowSize(view) {
        let width = view.grid.clientWidth;
        let height = view.grid.clientHeight;
        const schedule = () => {
            clearTimeout(view.resizeTimer);
            view.resizeTimer = setTimeout(() => {
                if (this._splitView !== view || document.hidden) return;
                view.resizeTimer = null;
                // A pane may already have fitted locally while the window was resizing.
                // Reassert the final dimensions on each visible pane's PTY.
                for (const pane of view.panes.values()) {
                    if (!pane.minimized) this._requestTerminalFit(pane.sid, 'split-window-resize', { forceResize: true });
                }
            }, 200);
        };
        view.resizeObserver = new ResizeObserver(() => {
            const nextWidth = view.grid.clientWidth;
            const nextHeight = view.grid.clientHeight;
            if (!nextWidth || !nextHeight || (nextWidth === width && nextHeight === height)) return;
            width = nextWidth;
            height = nextHeight;
            view.cancelDividerDrag?.();
            schedule();
        });
        view.resizeObserver.observe(view.grid);
        document.addEventListener('visibilitychange', () => {
            if (!document.hidden && view.resizeTimer != null) schedule();
        }, { signal: view.listeners.signal });
    }

    _splitGridSelects(container, sizes, onChange, below = true) {
        const selects = {};
        for (const key of ['columns', 'rows']) {
            const label = this._splitElement('label');
            const caption = this.t('split_' + key);
            const select = this._splitElement('select', 'omt-dd');
            select.setAttribute('aria-label', caption);
            select.dataset.omtDdPlacement = below ? 'below' : 'above';
            for (let count = 1; count <= 6; count++) select.append(new Option(count, count));
            select.value = sizes[key];
            select.addEventListener('change', () => onChange(key, Number(select.value), select));
            label.append(this._splitElement('span', 'split-grid-label', caption), select);
            container.append(label);
            selects[key] = select;
        }
        return selects;
    }

    _splitEnsureSlotForPane(view = this._splitView) {
        if (!view) return null;
        const existing = this._splitFirstSlot?.(1, 1);
        if (existing) return existing;
        const geom = view.geometry || this._splitViewportGeometry?.();
        if (!geom) return null;
        const maxCols = Math.max(view.columns, Math.min(6, geom.columns || view.columns));
        const maxRows = Math.max(view.rows, Math.min(6, geom.rows || view.rows));
        if (view.columns < maxCols && (view.columns <= view.rows || view.rows >= maxRows)) {
            this._splitSetTrackCount(view, 'columns', view.columns + 1);
            if (view.selects?.columns) view.selects.columns.value = String(view.columns);
            this._splitSyncGridSelects?.(view.selects, geom);
            this._splitRenderGrid();
        } else if (view.rows < maxRows) {
            this._splitSetTrackCount(view, 'rows', view.rows + 1);
            if (view.selects?.rows) view.selects.rows.value = String(view.rows);
            this._splitSyncGridSelects?.(view.selects, geom);
            this._splitRenderGrid();
        } else {
            return null;
        }
        return this._splitFirstSlot?.(1, 1) || null;
    }

    _splitSetTrackCount(view, key, count) {
        const field = key === 'columns' ? 'columnWeights' : 'rowWeights';
        const retained = view[field].slice(0, count);
        const average = retained.reduce((sum, weight) => sum + weight, 0) / retained.length;
        while (retained.length < count) retained.push(average);
        const total = retained.reduce((sum, weight) => sum + weight, 0);
        view[field] = retained.map(weight => weight * count / total);
        view[key] = count;
    }

    _splitEmptyTracks(view, key) {
        const count = view[key];
        const posField = key === 'columns' ? 'col' : 'row';
        const spanField = key === 'columns' ? 'width' : 'height';
        const occupied = new Set();
        for (const pane of view.panes.values()) {
            if (pane.minimized) continue;
            const start = pane[posField];
            const span = Math.max(1, pane[spanField] || 1);
            for (let i = start; i < start + span; i += 1) {
                occupied.add(i);
            }
        }
        const empty = [];
        for (let i = 0; i < count; i += 1) {
            if (!occupied.has(i)) empty.push(i);
        }
        return empty;
    }

    _splitRemoveTracks(view, key, indicesToRemove) {
        const dropSet = new Set(indicesToRemove);
        const dropSorted = Array.from(dropSet).sort((a, b) => a - b);
        if (!dropSorted.length) return;
        const field = key === 'columns' ? 'columnWeights' : 'rowWeights';
        const posField = key === 'columns' ? 'col' : 'row';
        const nextCount = view[key] - dropSorted.length;
        const retained = view[field].filter((_, idx) => !dropSet.has(idx));
        const total = retained.reduce((sum, w) => sum + w, 0) || nextCount;
        view[field] = retained.map(w => w * nextCount / total);
        view[key] = nextCount;
        for (const pane of view.panes.values()) {
            if (pane.minimized) continue;
            let shift = 0;
            for (const removedIdx of dropSorted) {
                if (removedIdx < pane[posField]) shift += 1;
            }
            if (shift > 0) pane[posField] -= shift;
        }
    }

    _splitPickEmptyTracks(view, key, emptyTracks, dropCount) {
        return new Promise((resolve) => {
            const isRow = key === 'rows';
            const single = dropCount === 1;
            const overlay = document.createElement('div');
            overlay.className = 'modal-overlay';
            overlay.style.display = 'flex';
            const card = document.createElement('div');
            card.className = 'modal-content split-empty-track-modal';
            card.setAttribute('role', 'dialog');
            card.setAttribute('aria-modal', 'true');

            const title = document.createElement('h3');
            title.textContent = this.t(isRow ? 'split_layout_pick_empty_rows_title' : 'split_layout_pick_empty_cols_title');
            const desc = document.createElement('p');
            desc.className = 'modal-desc';
            desc.textContent = this.t(
                isRow ? 'split_layout_pick_empty_rows_desc' : 'split_layout_pick_empty_cols_desc',
                { count: dropCount },
            );

            // Default-select the bottom-most / right-most `dropCount` empty tracks.
            const selected = new Set(emptyTracks.slice(-dropCount));
            const list = document.createElement('div');
            list.className = 'split-empty-track-list';
            const inputs = [];
            const confirmBtn = document.createElement('button');
            confirmBtn.type = 'button';
            confirmBtn.className = 'modal-btn primary';
            confirmBtn.textContent = this.t('split_layout_shrink');

            const syncState = () => {
                confirmBtn.disabled = selected.size !== dropCount;
            };

            const radioName = 'omtSplitEmptyTrack_' + Date.now().toString(36);
            for (const trackIdx of emptyTracks) {
                const label = document.createElement('label');
                label.className = 'split-empty-track-option';
                const input = document.createElement('input');
                input.type = single ? 'radio' : 'checkbox';
                if (single) input.name = radioName;
                input.value = String(trackIdx);
                input.checked = selected.has(trackIdx);
                input.addEventListener('change', () => {
                    if (single) {
                        selected.clear();
                        if (input.checked) selected.add(trackIdx);
                    } else if (input.checked) {
                        selected.add(trackIdx);
                    } else {
                        selected.delete(trackIdx);
                    }
                    syncState();
                });
                const text = document.createElement('span');
                text.textContent = this.t(
                    isRow ? 'split_layout_empty_row_item' : 'split_layout_empty_col_item',
                    { index: trackIdx + 1 },
                );
                label.append(input, text);
                list.appendChild(label);
                inputs.push(input);
            }

            const actions = document.createElement('div');
            actions.className = 'modal-actions';
            const cancelBtn = document.createElement('button');
            cancelBtn.type = 'button';
            cancelBtn.className = 'modal-btn';
            cancelBtn.textContent = this.t('cancel');
            actions.append(cancelBtn, confirmBtn);
            card.append(title, desc, list, actions);
            overlay.appendChild(card);

            let settled = false;
            const finish = (result) => {
                if (settled) return;
                settled = true;
                unreg();
                untrap();
                overlay.remove();
                resolve(result);
            };
            const unreg = typeof this._registerPopupEscape === 'function'
                ? this._registerPopupEscape(overlay, () => finish(null))
                : () => {};
            const untrap = typeof this._trapModalFocus === 'function'
                ? this._trapModalFocus(overlay)
                : () => {};
            cancelBtn.addEventListener('click', () => finish(null));
            overlay.addEventListener('click', (ev) => {
                if (ev.target === overlay) finish(null);
            });
            confirmBtn.addEventListener('click', () => {
                if (selected.size !== dropCount) return;
                finish(Array.from(selected).sort((a, b) => a - b));
            });

            syncState();
            document.body.appendChild(overlay);
            confirmBtn.focus?.({ preventScroll: true });
        });
    }

    async _splitResizeGrid(view, key, next, select) {
        const current = view[key];
        select.value = String(current);
        if (view.gridConfirmOpen || next === current || next > Math.max(view.geometry[key], current)) return;
        if (next > current) {
            this._splitSetTrackCount(view, key, next);
            select.value = String(next);
            this._splitSyncGridSelects(view.selects, view.geometry);
            this._splitRenderGrid();
            return;
        }
        if (view.createSlot || view.cellPick) {
            this.showToast(this.t('split_layout_finish_placement'));
            return;
        }
        const dropCount = current - next;
        const emptyTracks = this._splitEmptyTracks(view, key);
        if (emptyTracks.length >= dropCount) {
            view.cancelPaneDrag?.();
            view.cancelDividerDrag?.();
            this._splitCloseControlPopup();
            let chosen = emptyTracks;
            if (emptyTracks.length > dropCount) {
                view.gridConfirmOpen = true;
                try {
                    chosen = await this._splitPickEmptyTracks(view, key, emptyTracks, dropCount);
                } finally {
                    view.gridConfirmOpen = false;
                }
                if (!chosen || chosen.length !== dropCount || this._splitView !== view) return;
                if (view.createSlot || view.cellPick) return;
                // Re-verify chosen tracks are still empty in case panes changed while modal was open.
                const freshEmpty = new Set(this._splitEmptyTracks(view, key));
                if (chosen.some((idx) => !freshEmpty.has(idx))) return;
            }
            if (view.sessionSlot) this._splitSetSessionsOpen(view, false);
            this._splitRemoveTracks(view, key, chosen);
            select.value = String(next);
            this._splitSyncGridSelects(view.selects, view.geometry);
            this._splitRenderGrid();
            return;
        }
        const columns = key === 'columns' ? next : view.columns;
        const rows = key === 'rows' ? next : view.rows;
        const cells = columns * rows;
        const visible = () => Array.from(view.panes.values()).filter(pane => !pane.minimized);
        const sessions = visible().length;
        const overflow = Math.max(0, sessions - cells);
        const message = this.t(overflow ? 'split_layout_shrink_overflow' : 'split_layout_shrink_fit',
            { columns, rows, cells, sessions, overflow }) + ' ' + this.t('split_layout_shrink_reflow');
        view.cancelPaneDrag?.();
        view.cancelDividerDrag?.();
        this._splitCloseControlPopup();
        view.gridConfirmOpen = true;
        let accepted;
        try {
            accepted = await this.showConfirm(this.t('split_layout_shrink_title'), message, this.t('split_layout_shrink'));
        } finally {
            view.gridConfirmOpen = false;
        }
        if (!accepted || this._splitView !== view) return;
        const panes = visible().sort((a, b) => a.col - b.col || a.row - b.row);
        if (panes.length > sessions || view.createSlot || view.cellPick) return;
        if (view.sessionSlot) this._splitSetSessionsOpen(view, false);
        const closing = panes.slice(cells).map(pane => {
            const origin = pane.header.getBoundingClientRect();
            this._splitMarkMinimized(view, pane);
            return { origin, name: this._splitName(pane.sid) };
        });
        for (const [index, pane] of panes.slice(0, cells).entries()) {
            Object.assign(pane, { col: Math.floor(index / rows), row: index % rows, width: 1, height: 1 });
        }
        this._splitSetTrackCount(view, key, next);
        select.value = String(next);
        this._splitSyncGridSelects(view.selects, view.geometry);
        if (closing.length) {
            this._splitCloseMinimized();
            if (view.panes.get(this.currentSessionId)?.minimized) this._splitActivate(this._splitNextVisible());
        }
        this._splitRenderGrid();
        this._splitAnimateMinimize(view, closing);
    }

    _splitAddGridIcons(selects) {
        const icons = document.getElementById('normalGridIcons').content;
        for (const [axis, select] of Object.entries(selects)) {
            const button = select.nextElementSibling;
            button.title = select.getAttribute('aria-label');
            button.prepend(icons.querySelector(`[data-axis="${axis}"]`).cloneNode(true));
        }
    }

    _splitSyncGridSelects(selects, geometry) {
        for (const [key, select] of Object.entries(selects)) {
            const limit = Math.max(geometry[key], Number(select.value));
            for (const option of select.options) {
                option.disabled = Number(option.value) > limit;
            }
        }
    }

    _splitWithinGrid({ col, row, width, height }, columns, rows) {
        return [col, row, width, height].every(Number.isInteger)
            && col >= 0 && row >= 0 && width > 0 && height > 0
            && col + width <= columns && row + height <= rows;
    }

    _splitOverlaps(a, b) {
        return a.col < b.col + b.width && a.col + a.width > b.col
            && a.row < b.row + b.height && a.row + a.height > b.row;
    }

    _splitValidPlacement(position) {
        const view = this._splitView;
        return this._splitWithinGrid(position, view.columns, view.rows)
            && !(view.createSlot && this._splitOverlaps(position, view.createSlot))
            && !this._splitOccupant(view, position);
    }

    _splitOccupant(view, position) {
        for (const pane of view.panes.values()) {
            if (pane.sid !== position.sid && !pane.minimized && this._splitOverlaps(position, pane)) return pane;
        }
        return null;
    }

    _splitPaneMoveTargets(view, pane, target) {
        if (!this._splitWithinGrid(target, view.columns, view.rows)
            || (view.createSlot && this._splitOverlaps(target, view.createSlot))) return null;
        const occupants = [];
        let area = 0;
        for (const candidate of view.panes.values()) {
            if (candidate === pane || candidate.minimized || !this._splitOverlaps(target, candidate)) continue;
            const { col, row, width, height } = candidate;
            if (!this._splitWithinGrid({ col: col - target.col, row: row - target.row, width, height },
                target.width, target.height)) return null;
            occupants.push(candidate);
            area += width * height;
        }
        return !occupants.length || area === target.width * target.height ? occupants : null;
    }

    _splitFirstSlot(width, height, sid) {
        const { columns, rows } = this._splitView;
        for (let row = 0; row < rows; row++) {
            for (let col = 0; col < columns; col++) {
                const slot = { col, row, width, height, sid };
                if (this._splitValidPlacement(slot)) return slot;
            }
        }
        return null;
    }

    _splitSession(sid) {
        return this.sessions.find(session => session.id === sid);
    }

    _splitIconButton(sourceId, titleKey, click, selector = '') {
        const button = this._splitButton('', click, 'split-icon-button');
        const source = document.getElementById(sourceId);
        const icon = (selector ? source?.querySelector(selector) : source)?.querySelector('svg');
        if (icon) button.append(icon.cloneNode(true));
        button.title = this.t(titleKey);
        button.setAttribute('aria-label', button.title);
        return button;
    }

    _splitName(sid) {
        const session = this._splitSession(sid);
        return session ? this._sessionBaseName(session) : sid;
    }

    _splitShowPaneLabel(view, pane) {
        view.titleTooltip?.remove();
        clearTimeout(view.titleTooltipTimer);
        const tip = view.titleTooltip = this._sessionNameTooltip(pane.title, pane.name.textContent, view.expandedLayer || view.grid);
        view.titleTooltipTimer = setTimeout(() => tip.remove(), 3000);
    }

    _splitAddPane(sid, position, start = true) {
        const view = this._splitView;
        if (!sid || this._splitViewForSession(sid) || !this._splitSession(sid)) return false;
        const pane = {
            sid, col: position.col, row: position.row, width: position.width, height: position.height,
            minimized: position.minimized === true,
        };
        if (!pane.minimized && !this._splitValidPlacement(pane)) return false;
        if (pane.minimized && ![pane.col, pane.row, pane.width, pane.height].every(Number.isInteger)) return false;
        pane.element = this._splitElement('section', 'split-pane');
        pane.element.dataset.sessionId = sid;
        pane.header = this._splitElement('header', 'split-pane-header');
        pane.title = this._splitElement('button', 'split-pane-title');
        pane.title.type = 'button';
        const grip = this._splitElement('span', 'split-pane-grip');
        grip.setAttribute('aria-hidden', 'true');
        for (let dot = 0; dot < 6; dot++) grip.append(document.createElement('span'));
        pane.name = this._splitElement('span', 'split-pane-name');
        pane.badges = this._splitElement('span', 'split-pane-badges');
        pane.title.append(grip, pane.name, pane.badges);
        pane.title.addEventListener('click', event => {
            this._splitActivate(sid, true);
            const touch = event.pointerType === 'touch'
                || (!event.pointerType && event.detail && matchMedia('(hover: none)').matches);
            if (touch && pane.name.scrollWidth > pane.name.clientWidth) this._splitShowPaneLabel(view, pane);
        });
        pane.title.addEventListener('contextmenu', event => {
            event.preventDefault();
            if (pane.element.classList.contains('dragging')) return;
            const anchor = pane.title.getBoundingClientRect();
            this.showContextMenu(sid, event.clientX || anchor.left, event.clientY || anchor.bottom, pane.title);
        });
        pane.title.addEventListener('touchstart', event => this._startLongPress(event, sid, pane.title));
        for (const type of ['touchmove', 'touchend', 'touchcancel']) {
            pane.title.addEventListener(type, () => this._cancelLongPress());
        }
        const drag = (event, resize) => this._splitDragPane(event, pane, resize);
        pane.title.addEventListener('pointerdown', event => drag(event, false));
        const minimize = this._splitButton('', event => this._splitMinimize(pane, event),
            'split-icon-button split-pane-minimize');
        minimize.title = this.t('split_minimize');
        minimize.setAttribute('aria-label', minimize.title);
        pane.expand = this._splitToolbarIconButton('expand-pane', 'split_expand_pane',
            () => this._splitTogglePaneExpansion(pane), 'split-pane-expand');
        pane.expand.setAttribute('aria-expanded', 'false');
        pane.expand.append(document.getElementById('splitToolbarIcons').content
            .querySelector('[data-icon="restore-pane"]').cloneNode(true));
        const close = this._splitIconButton('filesPanelHeader', 'split_detach', () => this._splitConfirmPaneDetach(view, pane),
            '[data-act="files-panel-close"]');
        close.classList.add('split-pane-close');
        pane.subTerm = this._splitIconButton('viewTabSubTerm', 'sub_term_toggle', (ev) => this._splitOpenSubTerm(sid, ev?.currentTarget || pane.subTerm));
        pane.subTerm.classList.add('split-pane-subterm');
        pane.pageStatusDot = this._splitElement('span', 'split-pane-page-dot');
        pane.pageStatusDot.hidden = true;
        pane.pageYolo = this._splitButton('YOLO', () => {
            const rec = this._getPageSessionRec?.(sid);
            if (rec && typeof this._pageSetYolo === 'function') {
                void this._pageSetYolo(sid, !rec.yolo);
            }
        }, 'split-pane-page-yolo acp-perm-badge acp-yolo-badge');
        pane.pageYolo.hidden = true;
        pane.pageLocalBadge = this._splitElement('span', 'split-pane-page-local');
        pane.pageLocalBadge.hidden = true;
        pane.files = this._splitIconButton('viewTabFiles', 'files', () => this._splitOpenFiles(sid));
        pane.files.classList.add('split-pane-files');
        pane.freeze = this._splitButton('', () => this._splitToggleFreeze(sid), 'split-icon-button freeze-btn');
        pane.nav = this._splitIconButton('desktopNavBtn', 'nav_terminal',
            event => this.toggleNavDropdown(event.currentTarget, sid, event.detail === 0));
        pane.nav.setAttribute('aria-expanded', 'false');
        pane.nav.setAttribute('aria-controls', 'navDropdown');
        pane.font = document.querySelector('#navDropdown .session-font-actions').cloneNode(true);
        for (const button of pane.font.querySelectorAll('button')) {
            button.removeAttribute('data-act');
            button.addEventListener('click', () => this._changeSessionFont(sid, Number(button.dataset.adjust)));
        }
        pane.fontToggle = this._splitButton('', event => this._splitToggleControlPopup(event, pane.font),
            'split-pane-font-toggle');
        pane.fontToggle.title = this.t('split_session_font');
        pane.fontToggle.setAttribute('aria-label', pane.fontToggle.title);
        pane.fontToggle.setAttribute('aria-expanded', 'false');
        const actions = this._splitElement('div', 'split-pane-actions');
        actions.append(pane.subTerm, pane.pageStatusDot, pane.pageYolo, pane.pageLocalBadge, pane.files, pane.freeze, pane.nav, pane.fontToggle, pane.font);
        const windowActions = this._splitElement('div', 'split-pane-window-actions');
        windowActions.append(minimize, pane.expand, close);
        pane.header.append(pane.title, actions, windowActions);
        pane.terminal = this._splitElement('div', 'split-terminal');
        pane.frozenBadge = this._splitElement('span', 'split-frozen-badge', this.t('frozen'));
        pane.frozenBadge.title = this.t('split_frozen_hint');
        pane.frozenBadge.setAttribute('role', 'status');
        pane.frozenBadge.hidden = true;
        pane.terminal.append(pane.frozenBadge);
        const activate = () => {
            if (this.currentSessionId !== sid) this._splitActivate(sid);
        };
        pane.terminal.addEventListener('focusin', activate);
        pane.terminal.addEventListener('pointerdown', activate, true);
        pane.element.addEventListener('wheel', event => this._splitActivateFromWheel(sid, event.target), { capture: true, passive: true });
        pane.preview = this._splitElement('div', 'split-preview');
        pane.preview.addEventListener('pointerdown', activate, true);
        pane.previewMessage = this._splitElement('div', '', this.t('split_preview'));
        pane.transfer = this._splitButton(this.t('split_make_live'), () => this._splitTransfer(sid));
        pane.locate = this._splitButton(this.t('split_locate_window'), async () => {
            try {
                await window.__omtShellBridge.invokeCommand(window)('open_terminal_window', { sessionId: sid, locate: true });
            } catch (_) {
                this.showToast(this.t('split_retry_available'));
            }
        });
        pane.retry = this._splitButton(this.t('retry'), () => {
            if (!this._splitMayOpen(sid)) return;
            this._splitOpen(pane);
            this._renderSplitChrome();
        });
        pane.preview.append(pane.previewMessage, pane.transfer, pane.locate, pane.retry);
        const resize = this._splitButton('', () => {}, 'split-pane-resize');
        const resizeMark = this._splitElement('span', 'split-pane-resize-mark', '◢');
        resizeMark.setAttribute('aria-hidden', 'true');
        resize.append(resizeMark);
        resize.title = this.t('split_resize');
        resize.addEventListener('pointerdown', event => drag(event, true));
        pane.element.append(pane.header, pane.terminal, pane.preview, resize);
        view.panes.set(sid, pane);
        view.pendingPositions?.delete(sid);
        for (const [key, slot] of view.resumeSlots || []) {
            if (slot.sid === sid) view.resumeSlots.delete(key);
        }
        view.grid.append(pane.element);
        for (const dialog of document.body.querySelectorAll(':scope > [data-session-dialog-id]')) {
            if (dialog.dataset.sessionDialogId === sid) this._placeSessionDialog(dialog, this._splitOverlayHost(sid, pane));
        }
        const entry = this.terminals[sid];
        if (entry?.el) {
            pane.terminal.append(entry.el);
            entry.el.style.display = '';
        }
        if (start) {
            this._splitRenderGrid();
            this._splitActivate(sid);
            if (!view.connection.live && !view.connection.releasing) view.connection.live = sid;
            this._splitOpen(pane);
            const releasing = view.connection.releasing;
            if (view.connection.restricted && releasing) {
                void releasing.then(() => {
                    if (this._splitView !== view || this.currentSessionId !== sid || view.panes.get(sid) !== pane
                        || view.connection.live || view.connection.releasing) return;
                    view.connection.live = sid;
                    this._splitOpen(pane);
                    this._renderSplitChrome();
                });
            }
            this._updateP2pRelayBlockedBanner?.();
            this._updateOutputWatchdogBanner?.();
        }
        return true;
    }

    _splitPlace(element, { col, row, width, height }) {
        element.style.gridArea = (row + 1) + ' / ' + (col + 1) + ' / span ' + height + ' / span ' + width;
    }

    _splitApplyTrackTemplate(view) {
        view.grid.style.gridTemplateColumns = this._splitTrackTemplate(view.columnWeights, 'var(--split-cell-width)');
        view.grid.style.gridTemplateRows = this._splitTrackTemplate(view.rowWeights, 'var(--split-cell-height)');
    }

    _splitRenderGrid() {
        const view = this._splitView;
        view.cancelPaneDrag?.();
        view.cancelDividerDrag?.();
        view.gridTrigger.textContent = view.columns + '×' + view.rows;
        view.gridTrigger.title = this.t('split_grid_dimensions', { columns: view.columns, rows: view.rows });
        view.gridTrigger.setAttribute('aria-label', view.gridTrigger.title);
        this._splitApplyTrackTemplate(view);
        for (const button of view.empty.values()) button.remove();
        view.empty.clear();
        for (const pane of view.panes.values()) {
            pane.element.hidden = pane.minimized;
            if (view.expandedPane !== pane) this._splitPlace(pane.element, pane);
        }
        for (let row = 0; row < view.rows; row++) {
            for (let col = 0; col < view.columns; col++) {
                const slot = { col, row, width: 1, height: 1 };
                const occupant = this._splitOccupant(view, slot);
                if (view.createSlot && this._splitOverlaps(slot, view.createSlot)) {
                    if (occupant) continue;
                    const pending = this._splitElement('div', 'split-cell-pending', this.t('split_creating_session'));
                    this._splitPlace(pending, slot);
                    view.grid.append(pending);
                    view.empty.set(row * view.columns + col, pending);
                    continue;
                }
                const replacing = occupant && view.cellPick?.allowReplacement;
                if (!replacing && !this._splitValidPlacement(slot)) continue;
                const label = replacing ? this.t('split_replace_cell', { name: this._splitName(occupant.sid) })
                    : this.t(view.cellPick ? 'split_use_cell' : 'split_add_session');
                const empty = this._splitButton(label, event => this._splitPick(replacing ? { ...slot, replace: true } : slot, event),
                    replacing ? 'split-empty split-cell-replace' : 'split-empty');
                if (view.cellPick) {
                    empty.classList.add('split-cell-target');
                    empty.setAttribute('aria-label', label + ' · ' + this.t('split_cell_location', this._splitCellLabel(slot)));
                }
                const previous = !view.cellPick && view.resumeSlots?.get(row + ':' + col);
                const previousSession = previous && this._splitSession(previous.sid);
                const stalePending = !view.cellPick && !previousSession
                    ? Array.from(view.pendingPositions?.values() || []).find(p =>
                        p && !p.minimized && p.col === col && p.row === row && !this._splitSession(p.sid))
                    : null;
                let cell = empty;
                if (previousSession && !this._splitViewForSession(previous.sid)) {
                    const name = this._splitName(previous.sid);
                    const device = previousSession.device_id && this.getDeviceName(previousSession.device_id);
                    const resumeLabel = this.t('split_resume_session', { name: device ? name + ' [' + device + ']' : name });
                    const resume = this._splitButton(resumeLabel, () => {
                        if (this._splitView !== view || view.cellPick
                            || view.resumeSlots.get(row + ':' + col) !== previous) return;
                        const target = this._splitValidPlacement(previous) ? previous : slot;
                        if (!this._splitAddPane(previous.sid, target)) {
                            this.showToast(this.t('split_restore_space'));
                            this._splitRenderGrid();
                        }
                    }, 'split-cell-resume');
                    resume.title = resumeLabel;
                    cell = this._splitElement('div', 'split-empty-actions');
                    cell.append(empty, resume);
                } else if (stalePending) {
                    cell = this._splitElement('div', 'split-empty-actions split-cell-stale');
                    const staleTitle = this._splitElement(
                        'div',
                        'split-cell-stale-note',
                        this.t('split_stale_session_notice', { name: stalePending.name || stalePending.sid }),
                    );
                    cell.append(staleTitle);
                    if (stalePending.kind === 'page' && stalePending.url && typeof this.createPageSession === 'function') {
                        const reopenBtn = this._splitButton(this.t('split_stale_reopen_page'), async () => {
                            const url = stalePending.url;
                            const name = stalePending.name || '';
                            view.pendingPositions?.delete(stalePending.sid);
                            const created = await this.createPageSession({ url, name, visible: true });
                            if (created?.id && this._splitView === view) {
                                const target = this._splitValidPlacement(stalePending) ? stalePending : slot;
                                this._splitAddPane(created.id, target);
                                this._splitRenderGrid();
                            }
                        }, 'split-cell-resume');
                        cell.append(reopenBtn);
                    }
                    const dismissBtn = this._splitButton(this.t('split_stale_dismiss'), () => {
                        view.pendingPositions?.delete(stalePending.sid);
                        this._splitRenderGrid();
                    }, 'split-cell-dismiss');
                    cell.append(empty, dismissBtn);
                }
                this._splitPlace(cell, slot);
                view.grid.append(cell);
                view.empty.set(row * view.columns + col, cell);
            }
        }
        this._splitRenderDividers(view);
        this._renderSplitChrome();
        this._splitSaveLayout();
        this._schedulePageBoundsSync?.();
    }

    _renderSplitChrome() {
        const view = this._splitView;
        if (!view?.target) return;
        const current = this.currentSessionId;
        view.target.textContent = current ? this._splitName(current) : '';
        document.getElementById('menuSessionLabel').textContent = view.target.textContent || '—';
        view.quota.hidden = !view.connection.restricted;
        view.quota.textContent = view.connection.restricted ? this.t('split_quota', { count: view.connection.live ? 1 : 0 }) : '';
        for (const pane of view.panes.values()) {
            const entry = this.terminals[pane.sid];
            const name = this._splitName(pane.sid);
            const session = this._splitSession(pane.sid);
            const device = session?.device_id && this.getDeviceName(session.device_id);
            const label = device ? name + ' [' + device + ']' : name;
            pane.name.textContent = label;
            const expanded = view.expandedPane === pane;
            pane.title.title = expanded ? label : label + '\n' + this.t('split_move');
            pane.title.setAttribute('aria-label', label);
            pane.expand.title = this.t(expanded ? 'split_restore_pane_size' : 'split_expand_pane');
            pane.expand.setAttribute('aria-label', pane.expand.title);
            const badges = this._sessionStatusBadges(session);
            if (pane.badgesHtml !== badges) {
                pane.badges.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(badges);
                pane.badgesHtml = badges;
            }
            const isPage = !!this._isPageSession?.(pane.sid);
            const preview = !isPage && view.connection.restricted && view.connection.live !== pane.sid;
            const conflict = entry?.splitConflict === true;
            if (preview || conflict || entry?.ended || entry?.e2eStatus === 'rejected') {
                this._splitClearReconnect(pane.sid);
            }
            pane.element.classList.toggle('active', pane.sid === current);
            const unavailable = Boolean(
                conflict
                || entry?.ended
                || entry?.e2eStatus === 'rejected'
                || ['exited', 'lost', 'error', 'offline'].includes(session?.status)
                || (!isPage && session?.device_online === false)
            );
            pane.element.classList.toggle('is-unavailable', unavailable);
            pane.files.setAttribute('aria-pressed', String(view.filePanels.has(pane.sid)));
            pane.terminal.hidden = preview || conflict;
            pane.preview.hidden = !preview && !conflict;
            pane.previewMessage.textContent = this.t(conflict ? 'split_session_in_use'
                : entry?.quotaBlocked ? 'split_wait_connection' : 'split_preview');
            pane.locate.hidden = !conflict;
            pane.retry.hidden = !conflict;
            pane.transfer.hidden = conflict;
            pane.transfer.disabled = !!view.connection.transferring;
            const isAcp = !!this._isAcpSession?.(pane.sid);
            pane.element.classList.toggle('is-page-pane', isPage);
            if (pane.subTerm) {
                pane.subTerm.hidden = !isAcp;
                pane.subTerm.disabled = !isAcp || preview || entry?.ws?.readyState !== WebSocket.OPEN;
                pane.subTerm.setAttribute('aria-pressed', String(Boolean(view.subTermPanels?.has(pane.sid))));
            }
            if (pane.pageStatusDot) {
                pane.pageStatusDot.hidden = !isPage;
                if (isPage) {
                    const pRec = this._getPageSessionRec?.(pane.sid) || session;
                    const st = pRec?.page_state || 'idle';
                    pane.pageStatusDot.className = 'split-pane-page-dot state-' + st;
                    const stKey = (st === 'awaiting_approval' || st === 'awaiting_user_input') ? 'page_state_approval'
                        : st === 'thinking' ? 'page_state_thinking'
                            : st === 'login_required' ? 'page_state_login' : 'page_state_idle';
                    const stLabel = st === 'failed'
                        ? (pRec?.failure_reason || pRec?.failure_code || 'failed')
                        : (st === 'awaiting_user_input' && pRec?.waiting_summary ? pRec.waiting_summary : this.t(stKey));
                    pane.pageStatusDot.title = stLabel;
                    pane.pageStatusDot.setAttribute('aria-label', stLabel);
                }
            }
            if (pane.pageYolo) {
                // YOLO capsule now lives solely on `.page-session-bar` (aligned with
                // ACP session's `.acp-header` row) so there is only one control.
                pane.pageYolo.hidden = true;
            }
            if (pane.pageLocalBadge) {
                pane.pageLocalBadge.hidden = !isPage;
                if (isPage) {
                    pane.pageLocalBadge.textContent = this.t('page_local_label');
                    pane.pageLocalBadge.title = this._pageLocalBadgeTooltip?.() || this.t('page_local_badge_tooltip');
                }
            }
            if (pane.files) pane.files.hidden = isPage;
            if (pane.nav) pane.nav.hidden = isPage;
            if (pane.fontToggle) pane.fontToggle.hidden = false;
            if (pane.font) pane.font.hidden = false;
            pane.freeze.hidden = isAcp;
            if (isPage) pane.freeze.hidden = true;
            pane.freeze.disabled = isAcp || isPage || preview || conflict || !entry;
            if (!isAcp && !isPage) this._syncFreezeButton(pane.freeze, !!entry?.splitFrozen);
            const cached = entry?.frozenView?.state === 'done';
            pane.frozenBadge.hidden = isAcp || isPage || (!entry?.splitFrozen && !cached);
            pane.frozenBadge.title = this.t(cached ? 'overlay_session_frozen_title' : 'split_frozen_hint');
            pane.nav.disabled = preview || conflict || !entry;
            pane.files.disabled = preview || entry?.ws?.readyState !== WebSocket.OPEN;
            this._syncSessionFontControl(pane.font, pane.sid);
            pane.fontToggle.textContent = pane.font.querySelector('[data-adjust="0"]').textContent;
        }
        const minimized = Array.from(view.panes.values()).filter(pane => pane.minimized).reverse();
        view.minimizedToggle.disabled = minimized.length === 0;
        const minimizedLabel = this.t('split_minimized', { count: minimized.length });
        view.minimizedToggle.title = minimizedLabel;
        view.minimizedToggle.setAttribute('aria-label', minimizedLabel);
        view.minimizedLabel.textContent = minimizedLabel;
        view.minimizedCount.textContent = minimized.length;
        if (!minimized.length) this._splitCloseMinimized();
        if (!view.draggingMinimized) view.minimizedMenu.replaceChildren(...minimized.map(pane => {
            const session = this._splitSession(pane.sid);
            const name = this._splitName(pane.sid);
            const device = session ? this.getDeviceName(session.device_id) : '';
            const label = device ? name + ' [' + device + ']' : name;
            const row = this._splitElement('div', 'split-minimized-row');
            const grip = this._splitButton('', event => {
                if (event.detail === 0) this._splitRestore(pane);
            }, 'split-minimized-grip');
            grip.title = this.t('split_minimized_drag_hint');
            grip.setAttribute('aria-label', this.t('split_minimized_drag_label', { name: label }));
            grip.append(pane.title.querySelector('.split-pane-grip').cloneNode(true));
            grip.addEventListener('pointerdown', event => this._splitDragMinimized(event, view, pane));
            const restore = this._splitButton(label, () => this._splitRestore(pane), 'split-minimized-restore');
            restore.title = label;
            const detach = async event => {
                if (this._splitView !== view || view.panes.get(pane.sid) !== pane || !pane.minimized) return;
                this._splitCloseMinimized();
                if (!event.ctrlKey && !await this.showConfirm(this.t('split_minimized_detach_label', { name }),
                    this.t('split_minimized_detach_confirm'))) return;
                if (this._splitView === view && view.panes.get(pane.sid) === pane && pane.minimized) {
                    this._splitRemovePane(pane.sid);
                }
            };
            const close = this._splitButton('×', detach, 'split-minimized-close');
            // macOS WebViews can deliver Ctrl+click as a context menu.
            close.addEventListener('contextmenu', event => {
                if (!event.ctrlKey) return;
                event.preventDefault();
                void detach(event);
            });
            close.title = this.t('split_minimized_detach_hint');
            close.setAttribute('aria-label', this.t('split_minimized_detach_label', { name: label }));
            row.append(grip, restore, close);
            return row;
        }));
        view.broadcastToggle.disabled = view.panes.size === 0 && !view.broadcast?.open;
        view.refreshBroadcast?.();
        view.keyboardToggle.disabled = !current || (view.connection.restricted && current !== view.connection.live);
        if (view.clipboardToggle) view.clipboardToggle.disabled = view.keyboardToggle.disabled;
        this._splitSyncFiles?.();
        this._syncNavDropdown();
        this._splitSyncKeyboardMode();
    }

    _splitCloseMinimized() {
        const view = this._splitView;
        if (view.draggingMinimized) view.cancelPaneDrag?.();
        view.minimizedMenu.hidden = true;
        view.minimizedToggle.setAttribute('aria-expanded', 'false');
    }

    _splitNextVisible() {
        return Array.from(this._splitView.panes.values()).filter(pane => !pane.minimized)
            .sort((a, b) => a.row - b.row || a.col - b.col)[0]?.sid || null;
    }

    _splitActivateFromWheel(sid, target) {
        if (target?.closest?.('.acp-popup')) return;
        const view = this._splitView;
        if (!view) return;
        const focusedTerminal = document.activeElement?.closest('.split-terminal');
        const focus = this._shellInfo?.desktop_shell || !!focusedTerminal;
        if (sid !== this.currentSessionId
            || (focus && this.terminals[sid] && focusedTerminal !== view.panes.get(sid)?.terminal)) {
            this._splitActivate(sid, focus);
        }
    }

    _splitActivate(sid, focus = false) {
        const view = this._splitView;
        if (view.expandedPane && sid !== view.expandedPane.sid) return;
        if (sid && view.panes.get(sid)?.minimized !== false) return;
        const entry = sid && this.terminals[sid];
        let recentChanged = false;
        if (this.currentSessionId !== sid) {
            this.cancelKeyboardHolds?.();
            this._hideTerminalSelectionOverlay?.();
            recentChanged = this._noteRecentSessionUse?.(sid);
        }
        this.currentSessionId = sid;
        this.term = entry?.term || null;
        this.fitAddon = entry?.fitAddon || null;
        this._autoScrollToBottom = entry?.scrollState?.autoFollow ?? true;
        this._syncAllInputModes?.();
        this._splitSaveLayout();
        if (recentChanged && this._recentSessionSortEnabled()) this.renderSessionList();
        else this._renderSplitChrome();
        if (focus && entry && (!view.connection.restricted || sid === view.connection.live)) entry.term.focus();
    }

    _splitCanResize(sid, cols, rows) {
        return this._splitView.panes.get(sid)?.minimized === false
            && cols >= 12 && rows >= 4 && !document.hidden;
    }

    _splitRenderSessionBanner(pane, template, visible) {
        let banner = pane.terminal.querySelector('[data-pane-banner="' + template.id + '"]');
        if (!banner && visible) {
            banner = template.cloneNode(true);
            banner.dataset.paneBanner = template.id;
            banner.dataset.paneSession = pane.sid;
            banner.removeAttribute('id');
            for (const child of banner.querySelectorAll('[id]')) child.removeAttribute('id');
            let layer = pane.terminal.querySelector('.split-session-banners');
            if (!layer) {
                layer = this._splitElement('div', 'split-session-banners');
                pane.terminal.append(layer);
            }
            layer.append(banner);
        }
        if (banner) banner.style.display = visible ? '' : 'none';
        return banner;
    }

    _splitOverlayHost(sid, pane) {
        const entry = this.terminals?.[sid];
        if (entry?.isPage) {
            const vp = entry.pageView?.viewport || entry.el?.querySelector?.('.page-session-viewport');
            if (vp) return vp;
        }
        return pane?.terminal || null;
    }

    _splitShowStatusOverlay(sid, mode, copy) {
        const pane = this._splitViewForSession(sid)?.panes.get(sid);
        if (!pane) return null;
        const overlayHost = this._splitOverlayHost(sid, pane) || pane.terminal;
        if (!pane.reconnectOverlay) {
            const overlay = document.getElementById('disconnectedOverlay').cloneNode(true);
            const capsule = document.getElementById('reconnectCapsule').cloneNode(true);
            const reconnect = overlay.querySelector('#overlayReconnectNowBtn');
            const retry = overlay.querySelector('#overlayRetryLoadingBtn');
            const collapse = overlay.querySelector('#overlayCollapseBtn');
            for (const element of [overlay, capsule]) {
                element.removeAttribute('id');
                for (const child of element.querySelectorAll('[id]')) child.removeAttribute('id');
            }
            for (const element of [capsule, reconnect, retry, collapse]) element.removeAttribute('data-act');
            overlay.dataset.paneSession = sid;
            reconnect.addEventListener('click', () => this.reconnectNow(sid));
            retry.addEventListener('click', () => this.retrySessionLoading(sid));
            const setCollapsed = collapsed => {
                if (!this._reconnectOverlayCollapsibleModes.has(overlay.dataset.mode)) return;
                pane.reconnectCollapsed = collapsed;
                capsule.style.display = collapsed ? 'flex' : 'none';
                overlay.style.display = collapsed ? 'none' : 'flex';
                const entry = this.terminals[sid];
                if (entry?.reconnectRetryAt) this._renderReconnectCountdown(sid, entry);
            };
            collapse.addEventListener('click', () => setCollapsed(true));
            capsule.addEventListener('click', () => setCollapsed(false));
            capsule.setAttribute('role', 'button');
            capsule.tabIndex = 0;
            capsule.addEventListener('keydown', event => {
                if (event.key !== 'Enter' && event.key !== ' ') return;
                event.preventDefault();
                setCollapsed(false);
            });
            overlay.classList.add('split-reconnect-overlay');
            capsule.classList.add('split-reconnect-capsule');
            pane.reconnectOverlay = overlay;
            pane.reconnectCapsule = capsule;
            overlayHost.append(overlay, capsule);
        } else if (pane.reconnectOverlay.parentNode !== overlayHost) {
            overlayHost.append(pane.reconnectOverlay, pane.reconnectCapsule);
        }
        const overlay = pane.reconnectOverlay;
        if (!this._reconnectOverlayCollapsibleModes.has(mode)) {
            pane.reconnectCollapsed = false;
            this._stopReconnectCountdownTicker(sid);
        }
        pane.reconnectCapsule.style.display = pane.reconnectCollapsed ? 'flex' : 'none';
        overlay.dataset.mode = mode;
        this._setOverlayCopy(copy, overlay);
        overlay.style.display = pane.reconnectCollapsed ? 'none' : 'flex';
        return overlay;
    }

    _splitClearReconnect(sid) {
        const entry = this.terminals?.[sid];
        if (entry?.isAcp) {
            this._stopReconnectCountdownTicker?.(sid);
            this._syncAcpReconnectBar?.(sid, null);
        }
        const mode = this._splitViewForSession(sid)?.panes.get(sid)?.reconnectOverlay?.dataset.mode;
        if (mode && this._reconnectOverlayCollapsibleModes.has(mode)) this._splitHideStatusOverlay(sid);
    }

    _splitHideStatusOverlay(sid) {
        const entry = this.terminals?.[sid];
        if (entry?.isAcp) {
            this._syncAcpReconnectBar?.(sid, null);
        }
        const pane = this._splitViewForSession(sid)?.panes.get(sid);
        if (!pane?.reconnectOverlay) return;
        this._stopReconnectCountdownTicker(sid);
        pane.reconnectCollapsed = false;
        pane.reconnectCapsule.style.display = 'none';
        pane.reconnectOverlay.style.display = 'none';
        delete pane.reconnectOverlay.dataset.mode;
    }

    _splitOpen(pane) {
        const view = this._splitViewForSession(pane.sid);
        if (!view || (view.connection.restricted && view.connection.live !== pane.sid)) return;
        let entry;
        try {
            entry = this._getOrCreateTerminal(pane.sid);
        } catch (error) {
            this._showTerminalStartFailure(pane.sid, error);
            return;
        }
        this.applyFontSettings(pane.sid);
        entry.splitConflict = false;
        if (entry.el.parentNode !== pane.terminal) {
            pane.terminal.append(entry.el);
            entry.el.style.display = entry.isPage ? 'flex' : '';
        }
        if (entry.isPage) {
            this._splitHideStatusOverlay?.(pane.sid);
            this._schedulePageBoundsSync?.();
            if (this.currentSessionId === pane.sid) this._splitActivate(pane.sid);
            return;
        }
        entry.userDetached = false;
        entry.paywallDetached = false;
        entry.quotaBlocked = false;
        const session = this._splitSession(pane.sid);
        if (session?._cachedAt && !entry.ws) {
            this._openSessionWS(pane.sid);
            return;
        }
        this._persistDeadSessionState(entry, session);
        if (this._showDeadSessionOverlay(pane.sid, entry, session)) {
            this._renderSplitChrome();
            void this._tryFrozenLastPage(pane.sid, entry, session);
            return;
        }
        entry.humanAttachPending = true;
        this._openSessionWS(pane.sid);
        if (!pane.reconnectOverlay && entry.e2eStatus === 'rejected') {
            this._showE2eFailureOverlay(pane.sid);
        }
        if (this.currentSessionId === pane.sid) this._splitActivate(pane.sid);
    }

    _splitDetach(sid) {
        const entry = this.terminals[sid];
        if (!entry) return null;
        entry.userDetached = true;
        const ws = entry.ws;
        this._detachSession(sid);
        this._splitThaw(entry);
        this._splitHideStatusOverlay(sid);
        return ws;
    }

    _splitPreserveReadingPosition(pane, update) {
        const acp = this.terminals[pane.sid]?.acpView;
        if (acp) acp._withHistoryAnchor(update);
        else update();
    }

    _splitTogglePaneExpansion(pane) {
        const view = this._splitView;
        if (view?.panes.get(pane.sid) !== pane) return;
        if (view.expandedPane === pane) {
            this._splitEndPaneExpansion(view);
        } else {
            if (view.geometry.compact || view.expandedPane || pane.minimized
                || view.cellPick || view.createSlot) return;
            view.cancelPaneDrag?.();
            view.cancelDividerDrag?.();
            this.closeMenu();
            this.closeNavDropdown();
            this._splitCloseControlPopup();
            this._splitCloseMinimized();
            this._splitSetSessionsOpen(view, false);
            view.titleTooltip?.remove();
            this._hideTerminalSelectionOverlay?.();
            this._closeContextMenu?.();
            this._hideFileDriveMenu?.();
            window.__omtDropdowns.closeAll();

            const layer = view.expandedLayer = this._splitElement('div', 'split-expanded-layer');
            view.expandedPane = pane;
            // Move the existing pane and xterm instance so the grid position,
            // WebSocket and terminal state survive both size changes.
            this._splitPreserveReadingPosition(pane, () => {
                view.toolbar.parentElement.append(layer);
                pane.element.style.removeProperty('grid-area');
                layer.append(pane.element);
                this._splitMountExpandedResizeHandles(view, pane);
                view.grid.inert = true;
                view.toolbar.inert = true;
                pane.expand.setAttribute('aria-expanded', 'true');
                const files = view.filePanels.get(pane.sid);
                if (files) this._focusSplitFilesPanel(files);
                const subTerm = view.subTermPanels?.get(pane.sid);
                if (subTerm) this._focusSplitSubTermPanel(subTerm);
                this._splitActivate(pane.sid);
                this.applyFontSettings(pane.sid, 'split-pane-expand');
            });
        }
        pane.expand.focus({ preventScroll: true });
    }

    _splitMountExpandedResizeHandles(view, pane) {
        this._splitUnmountExpandedResizeHandles(pane);
        const handles = [];
        for (const edge of ['e', 'w', 'n', 's', 'se', 'sw']) {
            const handle = this._splitElement('div', `split-expanded-resize-handle split-expanded-resize-${edge}`);
            handle.dataset.expandResize = edge;
            handle.setAttribute('aria-hidden', 'true');
            handle.addEventListener('pointerdown', event => this._splitDragExpandedResize(event, view, pane, edge));
            handle.addEventListener('dblclick', event => {
                event.preventDefault();
                event.stopPropagation();
                pane.element.style.removeProperty('width');
                pane.element.style.removeProperty('height');
                this._requestTerminalFit?.(pane.sid, 'split-pane-expand-resize');
            });
            pane.element.append(handle);
            handles.push(handle);
        }
        pane.expandedResizeHandles = handles;
    }

    _splitUnmountExpandedResizeHandles(pane) {
        pane.cancelExpandedResize?.();
        pane.cancelExpandedResize = null;
        if (Array.isArray(pane.expandedResizeHandles)) {
            for (const h of pane.expandedResizeHandles) h.remove();
            pane.expandedResizeHandles = null;
        }
        pane.element?.style.removeProperty('width');
        pane.element?.style.removeProperty('height');
        pane.element?.classList.remove('is-expanded-resizing');
    }

    _splitDragExpandedResize(event, view, pane, edge) {
        if (event.button !== 0 || view.expandedPane !== pane || !view.expandedLayer) return;
        event.preventDefault();
        event.stopPropagation();
        pane.cancelExpandedResize?.();
        const layerRect = view.expandedLayer.getBoundingClientRect();
        const startRect = pane.element.getBoundingClientRect();
        const startX = event.clientX;
        const startY = event.clientY;
        const startW = startRect.width;
        const startH = startRect.height;
        const maxW = Math.max(360, Math.floor(layerRect.width - 16));
        const maxH = Math.max(260, Math.floor(layerRect.height - 16));
        const minW = Math.min(360, maxW);
        const minH = Math.min(260, maxH);
        const horizontal = edge.includes('e') ? 1 : edge.includes('w') ? -1 : 0;
        const vertical = edge.includes('s') ? 1 : edge.includes('n') ? -1 : 0;
        const badge = this._splitElement('div', 'split-expanded-size-badge');
        const updateBadge = (w, h) => { badge.textContent = `${Math.round(w)} × ${Math.round(h)}`; };
        updateBadge(startW, startH);
        pane.element.classList.add('is-expanded-resizing');
        pane.element.append(badge);
        let fitRaf = 0;
        const onMove = moveEvent => {
            // Because .split-expanded-layer centers the pane horizontally and vertically,
            // changing width/height by 2 * delta keeps the dragged edge locked to the
            // pointer while the window stays symmetrically centered.
            let nextW = startW;
            let nextH = startH;
            if (horizontal) {
                const dx = (moveEvent.clientX - startX) * horizontal;
                nextW = Math.min(maxW, Math.max(minW, Math.round(startW + dx * 2)));
                pane.element.style.width = `${nextW}px`;
            }
            if (vertical) {
                const dy = (moveEvent.clientY - startY) * vertical;
                nextH = Math.min(maxH, Math.max(minH, Math.round(startH + dy * 2)));
                pane.element.style.height = `${nextH}px`;
            }
            updateBadge(nextW, nextH);
            if (!fitRaf) {
                fitRaf = requestAnimationFrame(() => {
                    fitRaf = 0;
                    this._requestTerminalFit?.(pane.sid, 'split-pane-expand-resize');
                });
            }
        };
        const cleanup = (refit = true) => {
            window.removeEventListener('pointermove', onMove, true);
            window.removeEventListener('pointerup', onUp, true);
            window.removeEventListener('pointercancel', onUp, true);
            if (fitRaf) {
                cancelAnimationFrame(fitRaf);
                fitRaf = 0;
            }
            badge.remove();
            pane.element.classList.remove('is-expanded-resizing');
            pane.cancelExpandedResize = null;
            if (refit) this._requestTerminalFit?.(pane.sid, 'split-pane-expand-resize');
        };
        const onUp = () => cleanup(true);
        pane.cancelExpandedResize = () => cleanup(false);
        window.addEventListener('pointermove', onMove, true);
        window.addEventListener('pointerup', onUp, true);
        window.addEventListener('pointercancel', onUp, true);
    }

    _splitEndPaneExpansion(view, fit = true) {
        const pane = view.expandedPane;
        if (!pane) return;
        this._splitCloseControlPopup(pane.element);
        if (this._navSessionId === pane.sid) this.closeNavDropdown();
        this._splitPreserveReadingPosition(pane, () => {
            view.expandedPane = null;
            this._splitUnmountExpandedResizeHandles(pane);
            this._splitPlace(pane.element, pane);
            view.grid.append(pane.element);
            view.expandedLayer.remove();
            view.expandedLayer = null;
            view.grid.inert = false;
            view.toolbar.inert = false;
            pane.expand.setAttribute('aria-expanded', 'false');
            this.applyFontSettings(pane.sid, fit ? 'split-pane-restore' : null);
            if (fit) {
                this._renderSplitChrome();
            }
            this._schedulePageBoundsSync?.();
        });
    }

    async _splitConfirmPaneDetach(view, pane) {
        if (pane.confirmingDetach) return;
        pane.confirmingDetach = true;
        const session = this._splitSession(pane.sid);
        const ended = ['exited', 'lost', 'error'].includes(session?.status);
        try {
            const result = await this.showConfirm(
                this.t('split_minimized_detach_label', { name: this._splitName(pane.sid) }),
                this.t(ended ? 'split_detach_ended_body' : 'split_detach_confirm_body'),
                this.t('split_detach_confirm_action'), null, pane.sid, {
                    label: this.t(ended ? 'split_delete_session_action' : 'split_close_session_action'),
                    confirmLabel: this.t(ended ? 'split_delete_session_action' : 'split_close_session_action'),
                    message: this.t(ended ? 'session_delete_confirm' : 'session_close_confirm'),
                });
            if (!result || this._splitView !== view || view.panes.get(pane.sid) !== pane) return;
            if (result === 'alternative') await this.deleteSession(pane.sid);
            else this._splitRemovePane(pane.sid, { remember: true });
        } finally {
            pane.confirmingDetach = false;
        }
    }

    _splitRemovePane(sid, { remember = false } = {}) {
        const view = this._splitViewForSession(sid);
        const pane = view?.panes.get(sid);
        if (!pane) return;
        if (remember) {
            const { col, row, width, height } = pane;
            view.resumeSlots.set(row + ':' + col, { sid, col, row, width, height });
        }
        if (view.expandedPane === pane) this._splitEndPaneExpansion(view, false);
        this._splitCloseControlPopup(pane.element);
        if (this._navSessionId === sid) this.closeNavDropdown();
        this._closeSplitFilesPanel(sid);
        for (const dialog of pane.terminal.querySelectorAll('[data-session-dialog-id]')) {
            dialog._closeSessionPopup?.();
        }
        if (view.connection.restricted && view.connection.live === sid) this._splitTrackRelease(view, this.terminals[sid]?.ws);
        this._splitDetach(sid);
        const entry = this.terminals[sid];
        if (entry?.el) {
            entry.el.style.display = 'none';
            document.getElementById('terminal').append(entry.el);
        }
        if (entry?.isPage) {
            this._schedulePageBoundsSync?.();
        }
        view.panes.delete(sid);
        pane.element.remove();
        if (view.connection.live === sid) view.connection.live = null;
        if (view === this._splitView) {
            if (this.currentSessionId === sid) this._splitActivate(this._splitNextVisible());
            this._splitRenderGrid();
        } else {
            if (view.activeSessionId === sid) view.activeSessionId = null;
            this._splitSaveLayout(view);
        }
    }

    _splitMinimize(pane, event) {
        const view = this._splitView;
        const origin = event.currentTarget.getBoundingClientRect();
        this._splitMarkMinimized(view, pane);
        this._splitCloseMinimized();
        if (this.currentSessionId === pane.sid) this._splitActivate(this._splitNextVisible());
        this._splitRenderGrid();
        if (event.detail === 0) view.minimizedToggle.focus({ preventScroll: true });
        this._splitAnimateMinimize(view, [{ origin, name: this._splitName(pane.sid) }]);
    }

    _splitMarkMinimized(view, pane) {
        if (view.expandedPane === pane) this._splitEndPaneExpansion(view, false);
        if (pane.element) this._splitCloseControlPopup(pane.element);
        if (this._navSessionId === pane.sid) this.closeNavDropdown();
        pane.minimized = true;
        view.panes.delete(pane.sid);
        view.panes.set(pane.sid, pane);
    }

    _splitAnimateMinimize(view, closing) {
        if (!closing.length || window.matchMedia('(prefers-reduced-motion: reduce)').matches) return null;
        view.pulse?.cancel();
        const duration = 280;
        const flights = (view.flights ||= new Set());
        const target = view.minimizedToggle.getBoundingClientRect();
        const finished = closing.map(({ origin, name }) => {
            const chip = this._splitElement('span', 'split-flight', name);
            chip.setAttribute('aria-hidden', 'true');
            view.toolbar.parentElement.append(chip);
            const parent = chip.offsetParent.getBoundingClientRect();
            const move = (bounds, scale) => {
                const x = bounds.left + (bounds.width - chip.offsetWidth) / 2 - parent.left;
                const y = bounds.top + (bounds.height - chip.offsetHeight) / 2 - parent.top;
                return 'translate(' + x + 'px,' + y + 'px) scale(' + scale + ')';
            };
            const flight = chip.animate([
                { transform: move(origin, 1), opacity: 1 },
                { transform: move(target, .25), opacity: 0 },
            ], { duration, easing: 'ease-in-out' });
            flights.add(flight);
            const cleanup = () => { flights.delete(flight); chip.remove(); };
            return flight.finished.then(cleanup, cleanup);
        });
        view.pulse = view.minimizedToggle.animate([
            { boxShadow: '0 0 0 0 transparent' },
            { boxShadow: '0 0 0 1px var(--omt-accent), 0 0 8px 1px var(--omt-accent)' },
            { boxShadow: '0 0 0 0 transparent' },
        ], { delay: duration, duration: 480, iterations: 3, easing: 'ease-in-out' });
        return Promise.all(finished);
    }

    _splitReplacePanes(view, position, reveal) {
        const closing = [];
        for (const pane of Array.from(view.panes.values())) {
            if (pane.minimized || !this._splitOverlaps(position, pane)) continue;
            closing.push({ origin: pane.header.getBoundingClientRect(), name: this._splitName(pane.sid) });
            this._splitMarkMinimized(view, pane);
        }
        const pane = reveal();
        if (!pane && view.panes.get(this.currentSessionId)?.minimized) this._splitActivate(this._splitNextVisible());
        this._splitAnimateMinimize(view, closing);
        if (pane && !window.matchMedia('(prefers-reduced-motion: reduce)').matches) {
            pane.element.animate([{ opacity: 0, transform: 'scale(.97)' }, { opacity: 1, transform: 'none' }],
                { duration: 180, easing: 'ease-out' });
        }
    }

    _splitRestore(pane, slot = null) {
        const view = this._splitView;
        const position = slot ? { col: slot.col, row: slot.row, width: slot.width, height: slot.height, sid: pane.sid } : pane;
        const columns = slot ? view.columns : Math.max(view.columns, pane.col + pane.width);
        const rows = slot ? view.rows : Math.max(view.rows, pane.row + pane.height);
        if (view.createSlot || view.cellPick
            || columns > Math.max(view.columns, Math.min(6, view.geometry.columns))
            || rows > Math.max(view.rows, Math.min(6, view.geometry.rows))
            || !this._splitWithinGrid(position, columns, rows)
            || (slot && !slot.replace && !this._splitValidPlacement(position))) {
            this.showToast(this.t('split_restore_space'));
            return false;
        }
        this._splitCloseMinimized();
        this._splitReplacePanes(view, position, () => {
            if (view.panes.get(pane.sid) !== pane) {
                this._splitRenderGrid();
                return null;
            }
            view.columns = Math.max(view.columns, columns);
            view.rows = Math.max(view.rows, rows);
            view.selects.columns.value = String(view.columns);
            view.selects.rows.value = String(view.rows);
            Object.assign(pane, position, { minimized: false });
            this._splitRenderGrid();
            this._splitActivate(pane.sid, true);
            this._requestTerminalFit(pane.sid, 'session-visible');
            return pane;
        });
        return true;
    }

    _splitTrackMetrics(view, axis) {
        const columns = axis === 'columns';
        const style = getComputedStyle(view.grid);
        const sizes = (columns ? style.gridTemplateColumns : style.gridTemplateRows)
            .trim().split(/\s+/).map(value => parseFloat(value));
        if (sizes.length !== view[axis] || sizes.some(size => !Number.isFinite(size) || size <= 0)) return null;
        const gap = parseFloat(columns ? style.columnGap : style.rowGap) || 0;
        let position = 0;
        const starts = sizes.map(size => {
            const start = position;
            position += size + gap;
            return start;
        });
        return {
            sizes, gap, starts,
            ends: starts.map((start, index) => start + sizes[index]),
            minimum: columns ? view.geometry.cellWidth : view.geometry.cellHeight,
        };
    }

    _splitRenderDividers(view) {
        for (const divider of view.dividers) divider.remove();
        view.dividers = [];
        if (view.cellPick || view.createSlot) return;
        const panes = [...view.panes.values()].filter(pane => !pane.minimized);
        for (const axis of ['columns', 'rows']) {
            const vertical = axis === 'columns';
            const segments = vertical ? view.rows : view.columns;
            for (let index = 0; index < view[axis] - 1; index++) {
                // A spanning pane has no seam where it straddles the boundary.
                const covered = Array(segments).fill(false);
                for (const pane of panes) {
                    const start = vertical ? pane.col : pane.row;
                    const size = vertical ? pane.width : pane.height;
                    if (start > index || start + size <= index + 1) continue;
                    const from = vertical ? pane.row : pane.col;
                    const length = vertical ? pane.height : pane.width;
                    covered.fill(true, from, from + length);
                }
                let first = true;
                for (let from = 0; from < segments;) {
                    if (covered[from]) {
                        from++;
                        continue;
                    }
                    let to = from + 1;
                    while (to < segments && !covered[to]) to++;
                    const divider = this._splitElement('div', 'split-grid-divider');
                    divider.dataset.axis = axis;
                    divider.dataset.index = index;
                    divider.setAttribute('role', 'separator');
                    divider.setAttribute('aria-orientation', vertical ? 'vertical' : 'horizontal');
                    divider.setAttribute('aria-label', this.t(vertical ? 'split_column_divider' : 'split_row_divider',
                        { number: index + 1 }));
                    divider.tabIndex = first ? 0 : -1;
                    this._splitUpdateDividerValue(view, divider);
                    this._splitPlace(divider, vertical
                        ? { col: index, row: from, width: 1, height: to - from }
                        : { col: from, row: index, width: to - from, height: 1 });
                    divider.addEventListener('pointerdown', event => this._splitDragDivider(event, view, axis, index));
                    divider.addEventListener('keydown', event => {
                        const backward = vertical ? 'ArrowLeft' : 'ArrowUp';
                        const forward = vertical ? 'ArrowRight' : 'ArrowDown';
                        if (event.key !== backward && event.key !== forward) return;
                        event.preventDefault();
                        event.stopPropagation();
                        if (view.cancelDividerDrag || view.cancelPaneDrag) return;
                        const metrics = this._splitTrackMetrics(view, axis);
                        if (metrics) this._splitCommitDivider(view, axis, index, metrics, event.key === backward ? -16 : 16);
                    });
                    view.grid.append(divider);
                    view.dividers.push(divider);
                    first = false;
                    from = to;
                }
            }
        }
    }

    _splitUpdateDividerValue(view, divider) {
        const weights = divider.dataset.axis === 'columns' ? view.columnWeights : view.rowWeights;
        const index = Number(divider.dataset.index);
        divider.setAttribute('aria-valuenow', String(Math.round(100 * weights[index] / (weights[index] + weights[index + 1]))));
    }

    _splitClampDividerDelta(metrics, index, delta) {
        const before = metrics.sizes[index];
        const after = metrics.sizes[index + 1];
        return Math.min(Math.max(0, after - metrics.minimum),
            Math.max(Math.min(0, metrics.minimum - before), delta));
    }

    _splitCommitDivider(view, axis, index, metrics, delta) {
        const moved = this._splitClampDividerDelta(metrics, index, delta);
        if (this._splitView !== view || !moved) return;
        const sizes = metrics.sizes.slice();
        sizes[index] += moved;
        sizes[index + 1] -= moved;
        const total = sizes.reduce((sum, size) => sum + size, 0);
        const field = axis === 'columns' ? 'columnWeights' : 'rowWeights';
        view[field] = sizes.map(size => Number((size * sizes.length / total).toFixed(6)));
        this._splitApplyTrackTemplate(view);
        for (const divider of view.dividers) {
            if (divider.dataset.axis === axis) this._splitUpdateDividerValue(view, divider);
        }
        const vertical = axis === 'columns';
        for (const pane of view.panes.values()) {
            if (pane.minimized) continue;
            const start = vertical ? pane.col : pane.row;
            const span = vertical ? pane.width : pane.height;
            if (start === index + 1 || start + span === index + 1) {
                this._requestTerminalFit(pane.sid, 'split-divider-resize');
            }
        }
        this._splitSaveLayout();
        this._schedulePageBoundsSync?.();
    }

    _splitDragDivider(event, view, axis, index) {
        if (event.button !== 0 || view.cancelDividerDrag || view.cancelPaneDrag) return;
        const metrics = this._splitTrackMetrics(view, axis);
        if (!metrics) return;
        const minDelta = this._splitClampDividerDelta(metrics, index, -Infinity);
        const maxDelta = this._splitClampDividerDelta(metrics, index, Infinity);
        if (maxDelta - minDelta < 1) return;
        event.preventDefault();
        const handle = event.currentTarget;
        const { pointerId } = event;
        const vertical = axis === 'columns';
        const coordinate = pointer => vertical ? pointer.clientX : pointer.clientY;
        const start = coordinate(event);
        const line = this._splitElement('div', 'split-divider-preview');
        line.dataset.axis = axis;
        const hint = this._splitElement('div', 'split-divider-drag-hint', this.t('split_divider_drag_hint'));
        hint.setAttribute('role', 'tooltip');
        view.grid.append(line, hint);
        view.grid.dataset.dividerDrag = axis;
        const bounds = view.grid.getBoundingClientRect();
        const origin = metrics.ends[index] + metrics.gap / 2;
        const listeners = new AbortController();
        handle.setPointerCapture(pointerId);
        const cancel = view.cancelDividerDrag = () => {
            listeners.abort();
            unregister();
            line.remove();
            hint.remove();
            delete view.grid.dataset.dividerDrag;
            view.cancelDividerDrag = null;
            if (handle.hasPointerCapture(pointerId)) handle.releasePointerCapture(pointerId);
            this._schedulePageBoundsSync?.();
        };
        this._schedulePageBoundsSync?.();
        const unregister = this._registerPopupEscape(line, cancel);
        const preview = pointer => {
            if (pointer.pointerId !== pointerId) return;
            const edge = origin + this._splitClampDividerDelta(metrics, index, coordinate(pointer) - start);
            line.style[vertical ? 'left' : 'top'] = edge + 'px';
            const x = vertical ? edge : pointer.clientX - bounds.left;
            const y = vertical ? pointer.clientY - bounds.top : edge;
            hint.style.left = Math.max(4, Math.min(x + 12, bounds.width - hint.offsetWidth - 4)) + 'px';
            hint.style.top = Math.max(4, Math.min(y + 12, bounds.height - hint.offsetHeight - 4)) + 'px';
        };
        preview(event);
        handle.addEventListener('pointermove', preview, { signal: listeners.signal });
        for (const type of ['pointerup', 'pointercancel', 'lostpointercapture']) {
            handle.addEventListener(type, pointer => {
                if (pointer.pointerId !== pointerId) return;
                cancel();
                if (type === 'pointerup') this._splitCommitDivider(view, axis, index, metrics, coordinate(pointer) - start);
            }, { signal: listeners.signal });
        }
        window.addEventListener('blur', cancel, { signal: listeners.signal });
    }

    _splitDragPane(event, pane, resize) {
        const view = this._splitView;
        if (event.button !== 0 || view.expandedPane || view.cancelPaneDrag || view.cancelDividerDrag) return;
        const horizontal = this._splitTrackMetrics(view, 'columns');
        const vertical = this._splitTrackMetrics(view, 'rows');
        if (!horizontal || !vertical) return;
        const handle = event.currentTarget;
        const { pointerId } = event;
        const startX = event.clientX;
        const startY = event.clientY;
        const { col, row, width, height, sid } = pane;
        const dropTargets = position => resize
            ? (this._splitValidPlacement(position) ? [] : null)
            : this._splitPaneMoveTargets(view, pane, position);
        const closest = (points, first, last, target) => {
            for (let index = first; index < last; index++) {
                if (target < (points[index] + points[index + 1]) / 2) return index;
            }
            return last;
        };
        const ghost = this._splitElement('div', 'split-ghost');
        const listeners = new AbortController();
        let next = null;
        handle.setPointerCapture(pointerId);
        view.cancelPaneDrag = () => {
            listeners.abort();
            ghost.remove();
            pane.element.classList.remove('dragging');
            pane.element.style.removeProperty('translate');
            view.cancelPaneDrag = null;
            if (handle.hasPointerCapture(pointerId)) handle.releasePointerCapture(pointerId);
            this._schedulePageBoundsSync?.();
        };
        let dragHiddenPages = false;
        const drag = move => {
            if (move.pointerId !== pointerId) return;
            const dx = move.clientX - startX;
            const dy = move.clientY - startY;
            const { starts: columns, ends: rightEdges } = horizontal;
            const { starts: rows, ends: bottomEdges } = vertical;
            const right = col + width - 1;
            const bottom = row + height - 1;
            const x = resize
                ? closest(rightEdges, col, view.columns - 1, rightEdges[right] + dx)
                : closest(columns, 0, view.columns - width, columns[col] + dx);
            const y = resize
                ? closest(bottomEdges, row, view.rows - 1, bottomEdges[bottom] + dy)
                : closest(rows, 0, view.rows - height, rows[row] + dy);
            if (!next && (resize ? x === right && y === bottom : Math.max(Math.abs(dx), Math.abs(dy)) < 4)) return;
            if (!dragHiddenPages) {
                dragHiddenPages = true;
                this._schedulePageBoundsSync?.();
            }
            next = resize
                ? { sid, col, row, width: x - col + 1, height: y - row + 1 }
                : { sid, col: x, row: y, width, height };
            if (!resize) {
                const left = Math.max(-columns[col], Math.min(dx, columns[view.columns - width] - columns[col]));
                const top = Math.max(-rows[row], Math.min(dy, rows[view.rows - height] - rows[row]));
                pane.element.classList.add('dragging');
                pane.element.style.translate = `${left}px ${top}px`;
            }
            if (!ghost.isConnected) view.grid.append(ghost);
            ghost.classList.toggle('invalid', dropTargets(next) === null);
            this._splitPlace(ghost, this._splitWithinGrid(next, view.columns, view.rows) ? next : pane);
        };
        const finish = end => {
            if (end.pointerId !== pointerId) return;
            const dropped = end.type === 'pointerup' && this._splitView === view;
            if (dropped) drag(end);
            view.cancelPaneDrag();
            if (!next || !dropped) return;
            const occupants = dropTargets(next);
            if (occupants === null) {
                this.showToast(this.t('split_layout_occupied'));
                return;
            }
            for (const occupant of occupants) {
                occupant.col += col - next.col;
                occupant.row += row - next.row;
            }
            Object.assign(pane, next);
            this._splitRenderGrid();
        };
        handle.addEventListener('pointermove', drag, { signal: listeners.signal });
        for (const type of ['pointerup', 'pointercancel', 'lostpointercapture']) {
            handle.addEventListener(type, finish, { signal: listeners.signal });
        }
    }

    _splitDragMinimized(event, view, pane) {
        if (event.button !== 0 || event.isPrimary === false || !pane.minimized
            || view.expandedPane || view.createSlot || view.cellPick
            || view.cancelPaneDrag || view.cancelDividerDrag) return;
        const horizontal = this._splitTrackMetrics(view, 'columns');
        const vertical = this._splitTrackMetrics(view, 'rows');
        if (!horizontal || !vertical) return;
        const handle = event.currentTarget;
        const { pointerId } = event;
        const ghost = this._splitElement('div', 'split-ghost split-minimized-drop');
        const listeners = new AbortController();
        const options = { signal: listeners.signal };
        let target;
        const cellAt = (offset, { starts, ends }) =>
            starts.findIndex((start, index) => offset >= start && offset < ends[index]);
        const cancel = view.cancelPaneDrag = () => {
            listeners.abort();
            ghost.remove();
            view.draggingMinimized = false;
            view.cancelPaneDrag = null;
            handle.classList.remove('dragging');
            if (handle.hasPointerCapture(pointerId)) handle.releasePointerCapture(pointerId);
            this._schedulePageBoundsSync?.();
        };
        const preview = pointer => {
            if (pointer.pointerId !== pointerId) return;
            const bounds = view.grid.getBoundingClientRect();
            const col = cellAt(pointer.clientX - bounds.left, horizontal);
            const row = cellAt(pointer.clientY - bounds.top, vertical);
            target = col < 0 || row < 0 ? null : { col, row, width: 1, height: 1, replace: true };
            if (!target) {
                ghost.remove();
                return;
            }
            const occupant = this._splitOccupant(view, target);
            ghost.classList.toggle('replacing', !!occupant);
            ghost.textContent = occupant ? this.t('split_replace_cell', { name: this._splitName(occupant.sid) })
                : this.t('split_use_cell');
            this._splitPlace(ghost, target);
            if (!ghost.isConnected) view.grid.append(ghost);
        };
        const finish = pointer => {
            if (pointer.pointerId !== pointerId) return;
            const dropped = pointer.type === 'pointerup' && this._splitView === view;
            if (dropped) preview(pointer);
            cancel();
            if (dropped && target && view.panes.get(pane.sid) === pane && this._splitRestore(pane, target)) return;
            this._renderSplitChrome();
        };
        event.preventDefault();
        view.draggingMinimized = true;
        this._schedulePageBoundsSync?.();
        handle.classList.add('dragging');
        handle.setPointerCapture(pointerId);
        handle.addEventListener('pointermove', preview, options);
        for (const type of ['pointerup', 'pointercancel', 'lostpointercapture']) {
            handle.addEventListener(type, finish, options);
        }
        window.addEventListener('blur', cancel, options);
    }

    _splitToggleInputbox(sid) {
        const view = this._splitView;
        const pane = view?.panes.get(sid);
        if (!pane || pane.minimized || pane.terminal.hidden || !this._inputboxAvailable(sid)) return;
        if (pane.inputbox && !pane.inputbox.hidden) {
            pane.inputbox.hidden = true;
            if (this.currentSessionId === sid) this.term?.focus();
            return;
        }
        this._splitActivate(sid);
        if (!pane.inputbox) this._splitBuildInputbox(view, pane);
        pane.inputbox.hidden = false;
        pane.inputbox.querySelector('textarea').focus({ preventScroll: true });
    }

    _splitBuildInputbox(view, pane) {
        const panel = pane.inputbox = this._splitElement('form', 'split-inputbox');
        const header = this._splitElement('header', 'split-inputbox-header');
        const name = this.t('nav_inputbox');
        const close = this._splitButton('×', () => this._splitToggleInputbox(pane.sid), 'split-inputbox-close');
        close.title = this.t('close');
        close.setAttribute('aria-label', close.title);
        header.append(this._splitElement('span', '', name), close);
        const text = this._splitElement('textarea', 'split-inputbox-text');
        const binding = this._shortcutBindings().toggle_inputbox;
        text.placeholder = this.t(this.isMobile ? 'inputbox_placeholder' : 'inputbox_placeholder_desktop', { shortcut: binding });
        text.setAttribute('aria-label', name);
        text.value = this._inputboxDrafts[pane.sid] || '';
        const footer = this._splitElement('footer', 'split-inputbox-footer');
        const vibe = document.createElement('input');
        vibe.type = 'checkbox';
        vibe.checked = !!document.getElementById('oiVibeMode')?.checked;
        const vibeLabel = this._splitElement('label', 'split-broadcast-vibe');
        vibeLabel.title = this.t('inputbox_vibe_hint');
        vibeLabel.append(vibe, this._splitElement('span', '', this.t('inputbox_vibe')));
        const status = this._splitElement('span', 'split-inputbox-status');
        status.setAttribute('role', 'status');
        const send = this._splitElement('button', 'split-button split-inputbox-send', this.t('inputbox_send'));
        send.type = 'submit';
        const resize = this._splitButton('◢', () => {}, 'split-inputbox-resize');
        resize.title = this.t('split_inputbox_resize');
        resize.setAttribute('aria-label', resize.title);
        footer.append(vibeLabel, status, send, resize);
        panel.append(header, text, footer);
        pane.terminal.append(panel);
        const update = () => {
            this._inputboxDrafts[pane.sid] = text.value;
            send.disabled = busy || !text.value;
        };
        let busy = false;
        update();
        text.addEventListener('input', () => {
            status.textContent = '';
            update();
        });
        panel.addEventListener('keydown', event => {
            if (event.isComposing || event.keyCode === 229) return;
            if (event.key === 'Escape') {
                event.preventDefault();
                event.stopPropagation();
                this._splitToggleInputbox(pane.sid);
            } else if (event.key === 'Enter' && event.target === text && !event.shiftKey
                && (event.ctrlKey || event.metaKey || event.altKey)) {
                event.preventDefault();
                event.stopPropagation();
                panel.requestSubmit();
            }
        });
        panel.addEventListener('submit', async event => {
            event.preventDefault();
            if (busy || !text.value || view.panes.get(pane.sid) !== pane || this._splitView !== view) return;
            const message = text.value;
            const entry = this.terminals[pane.sid];
            const ws = entry?.ws;
            const canSend = () => this._splitView === view && view.panes.get(pane.sid) === pane && !pane.minimized
                && this.terminals[pane.sid] === entry && entry?.ws === ws && !this._splitBroadcastUnavailable(pane.sid);
            const sendFrame = data => new Promise(resolve => {
                if (!canSend() || !this._sendTerminalInputFrame(pane.sid, data, ws, resolve)) resolve(false);
            });
            const { payload } = this._inputboxPayload(entry, message, vibe.checked);
            const submit = vibe.checked;
            busy = true;
            status.textContent = '';
            update();
            const sent = await sendFrame(payload);
            const complete = sent && (!submit || await sendFrame('\r'));
            if (sent && text.value === message) text.value = '';
            if (!complete) status.textContent = this.t(sent ? 'split_inputbox_submit_failed' : 'split_inputbox_send_failed');
            busy = false;
            if (view.panes.get(pane.sid) === pane) update();
        });
        const set = (key, value) => panel.style.setProperty('--split-inputbox-' + key, value + 'px');
        this._dragFloatingPanel(header, panel, ({ x, y }, _, origin) => {
            const area = pane.terminal;
            set('x', Math.max(0, Math.min(x, area.clientWidth - origin.width)));
            set('y', Math.max(0, Math.min(y, area.clientHeight - origin.height)));
        });
        this._dragFloatingPanel(resize, panel, (_, size, origin) => {
            const maxWidth = pane.terminal.clientWidth - origin.left;
            const maxHeight = pane.terminal.clientHeight - origin.top;
            set('x', origin.left);
            set('y', origin.top);
            set('w', Math.min(maxWidth, Math.max(180, size.width)));
            set('h', Math.min(maxHeight, Math.max(100, size.height)));
        });
    }

    _splitBroadcastUnavailable(sid) {
        if (!this._splitMayOpen(sid)) return 'split_preview';
        const entry = this.terminals[sid];
        if (entry?.splitFrozen || entry?.frozenView) return 'frozen';
        const direct = this._p2pDataPlaneAlive(sid);
        if (!entry?.e2eReady || entry.ended || entry.userDetached || entry.splitConflict || (!direct
            && (entry.ws?.readyState !== WebSocket.OPEN || entry.observer?.helloPending
                || (entry.observer?.resumeResult === 'replay' && entry.observer.replayDone !== true)
                || this._p2p?.wsRelayBlocked(sid)))) {
            return 'split_broadcast_unavailable';
        }
        return null;
    }

    async _splitBroadcastTo(view, sid, text, vibe) {
        const entry = this.terminals[sid];
        const ws = entry?.ws;
        const send = data => new Promise(resolve => {
            if (this._splitView !== view || !view.broadcast?.open || this.terminals[sid] !== entry
                || entry?.ws !== ws || this._splitBroadcastUnavailable(sid)
                || !this._sendTerminalInputFrame(sid, data, ws, resolve)) resolve(false);
        });
        const { payload } = this._inputboxPayload(entry, text, vibe);
        if (!await send(payload)) return false;
        return !vibe || await send('\r');
    }

    _splitOpenBroadcast() {
        const view = this._splitView;
        if (view.broadcast?.open) {
            view.broadcast.querySelector('textarea').focus({ preventScroll: true });
            return;
        }
        if (!view.panes.size) return;
        const dialog = view.broadcast = this._splitElement('dialog', 'split-picker split-broadcast split-broadcast-window');
        const header = this._splitElement('header', 'split-broadcast-header');
        const title = this._splitElement('h3', '', this.t('split_broadcast'));
        title.id = 'splitBroadcastTitle';
        dialog.setAttribute('aria-labelledby', title.id);
        const dismiss = this._splitButton('×', () => dialog.close(), 'split-inputbox-close');
        dismiss.title = this.t('close');
        dismiss.setAttribute('aria-label', dismiss.title);
        header.append(title, dismiss);
        const form = document.createElement('form');
        const text = this._splitElement('textarea', 'split-broadcast-text');
        text.rows = 5;
        text.autofocus = true;
        text.setAttribute('aria-label', this.t('split_broadcast_text'));
        text.placeholder = this.t('split_broadcast_text');
        const list = this._splitElement('fieldset', 'split-broadcast-targets');
        list.append(this._splitElement('legend', '', this.t('sessions')));
        let rows = [];
        const refreshTargets = (initial = false) => {
            const current = new Map(rows.map(row => [row.pane, row]));
            const changed = current.size !== view.panes.size || [...view.panes.values()].some(pane => !current.has(pane));
            if (changed) {
                rows = Array.from(view.panes.values(), pane => {
                    if (current.has(pane)) return current.get(pane);
                    const sid = pane.sid;
                    const session = this._splitSession(sid);
                    const name = this._splitName(sid);
                    const label = this._splitElement('label', 'split-broadcast-target');
                    const checkbox = document.createElement('input');
                    checkbox.type = 'checkbox';
                    const caption = session ? name + ' · ' + this.getDeviceName(session.device_id) : name;
                    const status = this._splitElement('small', 'split-broadcast-target-state');
                    label.append(checkbox, this._splitElement('span', '', caption), status);
                    return { pane, sid, caption, checkbox, status, label };
                });
                list.replaceChildren(list.firstElementChild, ...rows.map(row => row.label));
            }
            for (const { pane, sid, checkbox, status } of rows) {
                const reason = this._splitBroadcastUnavailable(sid);
                checkbox.disabled = !!reason;
                if (initial) checkbox.checked = !reason && !pane.minimized;
                if (reason) checkbox.checked = false;
                status.textContent = [pane.minimized && this.t('split_broadcast_minimized'), reason && this.t(reason)]
                    .filter(Boolean).join(' · ');
            }
        };
        refreshTargets(true);
        const vibeLabel = this._splitElement('label', 'split-broadcast-vibe');
        const vibe = document.createElement('input');
        vibe.type = 'checkbox';
        vibe.checked = !!document.getElementById('oiVibeMode')?.checked;
        vibeLabel.append(vibe, this._splitElement('span', '', this.t('inputbox_vibe')));
        const vibeHelp = this._splitElement('div', 'split-broadcast-vibe-help');
        const helpText = this._splitElement('span', 'split-broadcast-vibe-tip', this.t('split_broadcast_vibe_hint'));
        helpText.id = 'splitBroadcastVibeTip';
        helpText.setAttribute('role', 'tooltip');
        const help = this._splitButton('?', () => help.focus(), 'split-broadcast-vibe-trigger');
        help.setAttribute('aria-label', this.t('split_broadcast_vibe_help'));
        help.setAttribute('aria-describedby', helpText.id);
        vibeHelp.append(vibeLabel, help, helpText);
        const warning = this._splitElement('p', 'split-broadcast-warning');
        warning.setAttribute('aria-live', 'polite');
        const status = this._splitElement('p', 'split-broadcast-status');
        status.setAttribute('role', 'status');
        const actions = this._splitElement('div', 'split-broadcast-actions');
        const cancel = this._splitElement('button', 'modal-btn', this.t('close'));
        cancel.type = 'button';
        cancel.addEventListener('click', () => dialog.close());
        const send = this._splitElement('button', 'modal-btn primary', this.t('inputbox_send'));
        send.type = 'submit';
        send.addEventListener('mousedown', event => event.preventDefault());
        actions.append(vibeHelp, cancel, send);
        form.append(text, list, warning, status, actions);
        dialog.append(header, form);

        let sending = false;
        const updateSend = () => {
            send.disabled = sending || !text.value || !rows.some(({ checkbox }) => checkbox.checked);
            const excluded = rows.filter(({ pane, checkbox }) => pane.minimized && !checkbox.checked).length;
            warning.hidden = !excluded;
            warning.textContent = excluded ? this.t('split_broadcast_minimized_warning', { count: excluded }) : '';
        };
        form.addEventListener('input', updateSend);
        text.addEventListener('keydown', event => {
            if (event.key !== 'Enter' || event.isComposing || event.keyCode === 229
                || !(event.ctrlKey || event.metaKey || event.altKey)) return;
            event.preventDefault();
            event.stopPropagation();
            form.requestSubmit();
        });
        form.addEventListener('submit', async event => {
            event.preventDefault();
            if (sending || !text.value || this._splitView !== view || !dialog.open) return;
            refreshTargets();
            const targets = rows.filter(({ checkbox }) => checkbox.checked);
            if (!targets.length) {
                updateSend();
                return;
            }
            const message = text.value;
            sending = true;
            dismiss.disabled = cancel.disabled = vibe.disabled = list.disabled = true;
            status.textContent = '';
            updateSend();
            const result = await Promise.allSettled(targets.map(({ sid }) =>
                this._splitBroadcastTo(view, sid, message, vibe.checked)));
            if (!dialog.open || this._splitView !== view) return;
            const failed = targets.filter((_, i) => result[i].status !== 'fulfilled' || !result[i].value);
            if (failed.length === 0) {
                if (text.value === message) text.value = '';
                status.textContent = this.t('split_broadcast_sent', { count: targets.length });
            } else {
                // A partial retry must not send the same input again to panes that received it.
                if (text.value === message) {
                    for (const row of targets) row.checkbox.checked = failed.includes(row);
                }
                status.textContent = this.t('split_broadcast_incomplete', {
                    sessions: failed.map(({ caption }) => caption).join(' · '),
                });
            }
            refreshTargets();
            sending = false;
            dismiss.disabled = cancel.disabled = vibe.disabled = list.disabled = false;
            updateSend();
        });
        const viewport = window.visualViewport;
        const events = new AbortController();
        const options = { signal: events.signal };
        const place = (x, y) => {
            const left = viewport?.offsetLeft || 0;
            const top = viewport?.offsetTop || 0;
            const width = viewport?.width || window.innerWidth;
            const height = viewport?.height || window.innerHeight;
            dialog.style.maxWidth = Math.max(0, width - 16) + 'px';
            dialog.style.maxHeight = Math.max(0, height - 16) + 'px';
            const clamp = (position, origin, available, size) =>
                Math.max(origin + 8, Math.min(position, origin + available - size - 8));
            const rect = dialog.getBoundingClientRect();
            dialog.style.left = clamp(x ?? left + (width - rect.width) / 2, left, width, rect.width) + 'px';
            dialog.style.top = clamp(y ?? top + (height - rect.height) / 2, top, height, rect.height) + 'px';
        };
        const reposition = () => place(view.broadcastPosition?.x, view.broadcastPosition?.y);
        this._dragFloatingPanel(header, dialog, ({ x, y }) => {
            const bounds = dialog.parentElement.getBoundingClientRect();
            view.broadcastPosition = { x: x + bounds.left, y: y + bounds.top };
            place(view.broadcastPosition.x, view.broadcastPosition.y);
        }, () => {
            const { left: x, top: y } = dialog.getBoundingClientRect();
            view.broadcastPosition = { x, y };
        });
        dialog.addEventListener('keydown', event => {
            if (event.key !== 'Escape' || event.isComposing) return;
            event.preventDefault();
            event.stopPropagation();
            if (!sending) dialog.close();
        });
        dialog.addEventListener('close', () => {
            events.abort();
            if (view.broadcast === dialog) {
                view.broadcast = null;
                view.refreshBroadcast = null;
                view.broadcastToggle.setAttribute('aria-expanded', 'false');
                view.broadcastToggle.disabled = view.panes.size === 0;
            }
            dialog.remove();
        }, { once: true });
        this._splitCloseMinimized();
        this._dismissTransientMenusForDialog();
        updateSend();
        document.body.append(dialog);
        dialog.show();
        reposition();
        window.addEventListener('resize', reposition, options);
        viewport?.addEventListener('resize', reposition, options);
        viewport?.addEventListener('scroll', reposition, options);
        view.broadcastToggle.setAttribute('aria-expanded', 'true');
        view.refreshBroadcast = () => {
            refreshTargets();
            updateSend();
        };
    }

    _splitBuildSessions(view, area) {
        const panel = view.sessionsWindow = this._splitElement('section', 'split-sessions-window');
        panel.id = 'splitSessionsWindow';
        panel.hidden = true;
        const header = this._splitElement('header', 'files-panel-header');
        const title = view.sessionsTitle = this._splitElement('span', 'files-panel-title', this.t('split_sessions_window'));
        title.id = 'splitSessionsTitle';
        panel.setAttribute('aria-labelledby', title.id);
        const close = this._splitButton('×', () => {
            this._splitSetSessionsOpen(view, false);
            view.workspaceButtons[this._activeTab]?.focus({ preventScroll: true });
        }, 'files-panel-btn');
        close.title = this.t('close');
        close.setAttribute('aria-label', close.title);
        header.append(title, this._splitElement('span', 'files-panel-header-spacer'), close);
        const grip = this._splitElement('div', 'files-panel-resize-grip');
        grip.setAttribute('aria-hidden', 'true');
        panel.append(header, view.sidebar, grip);
        this._dragFloatingPanel(header, panel, position => {
            if (view.sessionSlot) view.sessionPickerPosition = position;
            else view.sessionsPosition = position;
            this._splitPositionSessions(view);
        });
        this._dragFloatingPanel(grip, panel, (_, size) => {
            view.sessionsSize = {
                width: Math.min(Math.max(280, size.width), area.clientWidth - panel.offsetLeft),
                height: Math.min(Math.max(180, size.height), area.clientHeight - panel.offsetTop),
            };
            this._splitPositionSessions(view);
        });

        const prompt = view.cellPrompt = this._splitElement('div', 'split-cell-prompt');
        prompt.hidden = true;
        const label = view.cellPromptLabel = this._splitElement('div');
        label.setAttribute('role', 'status');
        const cancel = this._splitButton(this.t('cancel'), () => this._splitCancelCellPick(view));
        prompt.append(label, cancel);
        area.append(panel, prompt);
    }

    _splitPositionSessions(view) {
        const panel = view.sessionsWindow;
        if (!panel || panel.hidden) return;
        const area = panel.parentElement;
        const toolbarHeight = view.toolbar.offsetHeight;
        const top = view.toolbarAtBottom ? 5 : toolbarHeight + 5;
        const bottom = area.clientHeight - (view.toolbarAtBottom ? toolbarHeight + 5 : 0);
        const height = Math.max(0, bottom - top);
        panel.style.maxHeight = height + 'px';
        if (view.sessionsSize) {
            panel.style.width = Math.min(view.sessionsSize.width, area.clientWidth) + 'px';
            panel.style.height = Math.min(view.sessionsSize.height, height) + 'px';
        }
        const maxLeft = Math.max(0, area.clientWidth - panel.offsetWidth);
        const maxTop = Math.max(top, bottom - panel.offsetHeight);
        const position = view.sessionSlot ? view.sessionPickerPosition : view.sessionsPosition;
        panel.style.left = Math.min(maxLeft, Math.max(0, position?.x ?? 5)) + 'px';
        panel.style.top = Math.min(maxTop, Math.max(top, position?.y ?? (view.toolbarAtBottom ? maxTop : top))) + 'px';
    }

    _splitCellLabel({ row, col }) {
        return { row: row + 1, column: col + 1 };
    }

    _splitPick(slot, event) {
        const view = this._splitView;
        if (view.cellPick) {
            this._splitFinishCellPick(view, slot);
            return;
        }
        const area = view.sessionsWindow.parentElement.getBoundingClientRect();
        const cell = event.currentTarget.getBoundingClientRect();
        view.sessionPickerPosition = {
            x: (event.detail ? event.clientX : cell.left + cell.width / 2) - area.left,
            y: (event.detail ? event.clientY : cell.top + cell.height / 2) - area.top,
        };
        this.switchTab('sessions');
        this._splitSetSessionsOpen(view, true, slot);
    }

    _splitChooseCreateCell(view, anchor) {
        this._splitEndPaneExpansion(view);
        const allowReplacement = !this._splitFirstSlot(1, 1);
        const reopen = !view.sessionsWindow.hidden;
        this._splitSetSessionsOpen(view, false);
        view.cellPromptLabel.textContent = this.t(allowReplacement ? 'split_create_no_space' : 'split_choose_create_cell');
        const prompt = view.cellPrompt;
        prompt.hidden = false;
        for (const property of ['--split-pick-x', '--split-pick-y', '--split-pick-shift']) {
            prompt.style.removeProperty(property);
        }
        const effectiveAnchor = anchor
            || (this._lastPointerAnchor && (Date.now() - this._lastPointerAnchor.at) <= 15000
                ? { x: this._lastPointerAnchor.x, y: this._lastPointerAnchor.y }
                : null);
        if (effectiveAnchor) {
            const margin = 8;
            const grid = view.grid.parentElement.getBoundingClientRect();
            const width = prompt.offsetWidth || 260;
            const height = prompt.offsetHeight || 42;
            const x = Math.max(margin,
                Math.min(effectiveAnchor.x - width / 2, window.innerWidth - width - margin));
            const y = Math.max(grid.top + margin,
                Math.min(effectiveAnchor.y + 14, grid.bottom - height - margin));
            prompt.style.setProperty('--split-pick-x', Math.round(x) + 'px');
            prompt.style.setProperty('--split-pick-y', Math.round(y) + 'px');
            prompt.style.setProperty('--split-pick-shift', '0px');
        }
        return new Promise(resolve => {
            const unregister = this._registerPopupEscape(view.cellPrompt, () => this._splitCancelCellPick(view));
            view.cellPick = { resolve, unregister, reopen, allowReplacement };
            this._splitRenderGrid();
            view.empty.values().next().value?.focus({ preventScroll: true });
        });
    }

    _splitFinishCellPick(view, slot, reopen = true) {
        const pick = view.cellPick;
        if (!pick) return;
        pick.unregister();
        view.cellPick = null;
        view.cellPrompt.hidden = true;
        pick.resolve(slot);
        if (!slot && reopen) {
            if (pick.reopen) {
                this._splitSetSessionsOpen(view, true);
                view.sessionsWindow.querySelector('#newSessionBtn')?.focus({ preventScroll: true });
            }
            this._splitRenderGrid();
        }
    }

    _splitCancelCellPick(view, reopen = true) {
        this._splitFinishCellPick(view, null, reopen);
    }

    async _splitReserveCreateSlot(view, origin = view.sessionSlot, anchor) {
        if (view !== this._splitView || view.cellPick || view.createSlot) return null;
        const target = origin || await this._splitChooseCreateCell(view, anchor);
        if (!target || this._splitView !== view || view.createSlot) return null;
        if (!this._splitWithinGrid(target, view.columns, view.rows)
            || (!target.replace && !this._splitValidPlacement(target))) {
            this.showToast(this.t('split_layout_occupied'));
            this._splitRenderGrid();
            return null;
        }
        const slot = view.createSlot = { ...target };
        this._splitSetSessionsOpen(view, false);
        this._splitRenderGrid();
        return slot;
    }

    _splitReleaseCreateSlot(view, slot) {
        if (view === this._splitView && view.createSlot === slot) {
            view.createSlot = null;
            this._splitRenderGrid();
        }
    }

    async _splitPlaceCreated(view, slot, session) {
        if (view !== this._splitView || view.createSlot !== slot) return;
        if (!this._splitSession(session.id)) this.sessions.push(session);
        this._splitReplacePanes(view, slot, () => {
            view.createSlot = null;
            if (this._splitAddPane(session.id, slot)) return view.panes.get(session.id);
            this._splitRenderGrid();
            return null;
        });
    }

    _splitConnectSelection(sid) {
        const owner = this._splitViewForSession(sid);
        if (owner && owner !== this._splitView && !this._splitSwitchMobileView(owner)) return;
        const view = this._splitView;
        if (view.expandedPane && sid !== view.expandedPane.sid) return;
        const pane = view.panes.get(sid);
        const slot = view.sessionSlot;
        if (pane?.minimized) {
            if (!this._splitRestore(pane, slot)) return;
        } else if (pane) {
            this._splitActivate(sid, true);
        } else {
            const target = slot || this._splitFirstSlot(1, 1);
            if (!target || !this._splitAddPane(sid, target)) {
                this.showToast(this.t('split_restore_space'));
                return;
            }
        }
        this._splitSetSessionsOpen(view, false);
    }

    _splitMayOpen(sid) {
        const connection = this._splitViewForSession(sid)?.connection
            || (sid === this._splitNormalView?.activeSessionId ? this._splitView?.connection : null);
        return !!connection && (!connection.restricted || connection.live === sid);
    }

    _splitQuotaRejected(sid) {
        const view = this._splitViewForSession(sid)
            || (sid === this._splitNormalView?.activeSessionId ? this._splitView : null);
        if (!view) return;
        view.connection.restricted = true;
        if (view.connection.live === sid) view.connection.live = null;
        this._closeSplitFilesPanel(sid);
        this._renderSplitChrome();
    }

    _splitTrackRelease(view, socket) {
        if (!socket || socket.readyState === WebSocket.CLOSED) return;
        const connection = view.connection;
        const released = new Promise(resolve => socket.addEventListener('close', resolve, { once: true }));
        connection.releasing = released;
        void released.then(() => {
            if (connection.releasing === released) connection.releasing = null;
        });
    }

    _splitRefreshEntitlement() {
        const view = this._splitView;
        const restricted = this._shellBillingActive && this._billingTierUnderQuota();
        if (view.connection.restricted === restricted) return;
        view.connection.restricted = restricted;
        const panes = Array.from(this._splitMobileViews?.values() || [view]).flatMap(item => Array.from(item.panes.values()));
        if (restricted) {
            const sessions = new Set(panes.map(pane => pane.sid));
            if (this._splitNormalView?.activeSessionId) sessions.add(this._splitNormalView.activeSessionId);
            const running = [...sessions].filter(sid => this.terminals[sid]?.ws?.readyState <= WebSocket.OPEN);
            view.connection.live = running.includes(this.currentSessionId) ? this.currentSessionId : running[0] || null;
            for (const sid of sessions) {
                if (sid === view.connection.live) continue;
                this._closeSplitFilesPanel(sid);
                this._splitDetach(sid);
            }
        } else {
            for (const pane of panes) this._splitOpen(pane);
        }
        this._renderSplitChrome();
    }

    async _splitTransfer(sid) {
        const view = this._splitView;
        if (!view.connection.restricted || view.connection.live === sid || view.connection.transferring) return;
        view.connection.transferring = true;
        this._renderSplitChrome();
        try {
            const previous = view.connection.live;
            if (previous && !await this.showConfirm(this.t('split_make_live'),
                this.t('split_switch_live', { from: this._splitName(previous), to: this._splitName(sid) }))) return;
            if (this._splitView !== view || !view.connection.restricted || !view.panes.has(sid)) return;

            if (previous && view.connection.live === previous) {
                this._splitTrackRelease(view, this.terminals[previous]?.ws);
                this._closeSplitFilesPanel(previous);
                view.connection.live = null;
                this._splitDetach(previous);
            }
            if (view.connection.releasing) {
                let timer;
                const released = await Promise.race([
                    view.connection.releasing.then(() => true),
                    new Promise(resolve => { timer = setTimeout(() => resolve(false), 3000); }),
                ]);
                clearTimeout(timer);
                if (this._splitView !== view) return;
                if (!released) {
                    this.showToast(this.t('split_wait_connection'));
                    return;
                }
                view.connection.releasing = null;
            }
            if (!view.connection.restricted || !view.panes.has(sid)) return;
            view.connection.live = sid;
            this._splitActivate(sid);
            this._splitOpen(view.panes.get(sid));
        } finally {
            view.connection.transferring = false;
            if (this._splitView === view) this._renderSplitChrome();
        }
    }

    _splitToggleFreeze(sid) {
        const entry = this.terminals[sid];
        if (!entry || !this._splitMayOpen(sid)) return;
        if (entry.splitFrozen) this._splitThaw(entry);
        else entry.splitFrozen = true;
        if (entry.splitFrozen) {
            if (this.currentSessionId === sid) this.cancelKeyboardHolds?.();
        }
        this._syncAllInputModes?.();
        this._renderSplitChrome();
    }

    _splitThaw(entry) {
        if (!entry?.splitFrozen) return;
        entry.splitFrozen = false;
        if (entry.isAcp) {
            const queued = entry.acpFrozenBuffer;
            entry.acpFrozenBuffer = [];
            if (Array.isArray(queued)) {
                for (const chunk of queued) {
                    entry.acpView?.handleRawOutput?.(chunk);
                }
            }
            entry.acpView?._syncActionButton?.();
            return;
        }
        entry.snapshotReplay?.onUnfreeze?.();
        entry.snapshotV2?.onUnfreeze?.();
        this._flushRenderBuffer(entry.term, entry);
    }

    _splitOpenFiles(sid) {
        if (!this._splitMayOpen(sid)) return;
        const panel = this._splitFilePanel(sid);
        if (panel && this._activeFilesSessionId === sid) this._closeSplitFilesPanel(sid);
        else this.openFilesPanel({ sessionId: sid });
        this._renderSplitChrome();
    }

    _splitSyncFiles() {
        const view = this._splitView;
        const locateIcon = '<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M4 9V6a2 2 0 0 1 2-2h3M15 4h3a2 2 0 0 1 2 2v3M20 15v3a2 2 0 0 1-2 2h-3M9 20H6a2 2 0 0 1-2-2v-3"/><circle cx="12" cy="12" r="2.5"/></svg>';
        const restoreIcon = '<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><rect x="4" y="4" width="16" height="16" rx="2"/><path d="M9 15l6-6M10 9h5v5"/></svg>';
        const applyLocate = (locate, pane, sid) => {
            locate.hidden = false;
            locate.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(pane.minimized ? restoreIcon : locateIcon);
            locate.title = this.t(pane.minimized ? 'split_restore' : 'split_locate');
            locate.setAttribute('aria-label', locate.title);
            locate.onclick = () => {
                if (pane.minimized) this._splitRestore(pane);
                else this._splitActivate(sid, true);
            };
        };
        for (const [sid, panel] of view.filePanels) {
            panel.panel.inert = !!view.expandedPane && view.expandedPane.sid !== sid;
            const pane = view.panes.get(sid);
            const locate = panel.header.querySelector('.split-files-locate');
            if (!pane || !locate) continue;
            this._updateFilesPanelTitle(panel);
            applyLocate(locate, pane, sid);
        }
        for (const [sid, panel] of (view.subTermPanels || [])) {
            panel.panel.inert = !!view.expandedPane && view.expandedPane.sid !== sid;
            const pane = view.panes.get(sid);
            const locate = panel.header.querySelector('.split-subterm-locate');
            if (!pane || !locate) continue;
            this._updateSubTermPanelTitle(panel, sid);
            applyLocate(locate, pane, sid);
        }
    }

    _splitKeyboardEnabled() {
        return this._shellInfo?.desktop_shell === true
            || (this._shellInfo?.mobile_shell === true
                && this._shellInfo.soft_keyboard_capable === true && this._softKbAutoShow());
    }

    _splitToggleKeyboard() {
        const view = this._splitView;
        if (this._floatingKeyboard?.view === view) this._unmountFloatingKeyboard();
        else if (this._splitKeyboardEnabled()) this._mountFloatingKeyboard(view);
        this._splitSyncKeyboardMode();
    }

    _splitOpenClipboard() {
        const view = this._splitView;
        if (!view || view.keyboardToggle.disabled || !this._splitKeyboardEnabled()) return;
        if (this._floatingKeyboard?.view !== view) this._splitToggleKeyboard();
        if (this._floatingKeyboard?.view === view && !this._floatingKeyboard.panel.hidden) {
            this._kb?.showClipboardPanel();
        }
    }

    _splitSyncKeyboardMode() {
        const view = this._splitView;
        if (!view) return;
        const enabled = this._splitKeyboardEnabled();
        const mounted = this._floatingKeyboard?.view === view;
        const visible = enabled && mounted && !view.keyboardToggle.disabled;
        view.keyboardToggle.hidden = !enabled;
        if (view.clipboardToggle) view.clipboardToggle.hidden = !enabled;
        view.keyboardToggle.setAttribute('aria-pressed', String(visible));
        if (mounted) this._setFloatingKeyboardVisible(visible);
        for (const [sid, entry] of Object.entries(this.terminals)) {
            if (entry?.isAcp) {
                const subInput = entry._subTerm?.termInner?.querySelector?.('textarea');
                if (subInput) {
                    if (sid !== this._activeSubTermInputSessionId?.()) subInput.setAttribute('inputmode', 'none');
                    else if (this.isMobile) this._syncInputMode(subInput);
                    else subInput.removeAttribute('inputmode');
                }
                continue;
            }
            const input = entry.el?.querySelector('textarea');
            if (!input) continue;
            if (sid !== this.currentSessionId) input.setAttribute('inputmode', 'none');
            else if (this.isMobile) this._syncInputMode(input);
            else input.removeAttribute('inputmode');
        }
    }

    _dragFloatingPanel(handle, panel, onMove, onEnd) {
        handle.addEventListener('pointerdown', event => {
            const button = event.target.closest('button');
            if (event.button !== 0 || event.isPrimary === false || (button && button !== handle)) return;
            const area = panel.parentElement;
            const bounds = area.getBoundingClientRect();
            const rect = panel.getBoundingClientRect();
            const dx = event.clientX - rect.left;
            const dy = event.clientY - rect.top;
            const origin = {
                left: rect.left - bounds.left, right: rect.right - bounds.left,
                top: rect.top - bounds.top, width: rect.width, height: rect.height,
            };
            handle.setPointerCapture(event.pointerId);
            let moved = false;
            const move = next => {
                if (next.pointerId !== event.pointerId) return;
                moved = true;
                onMove({ x: next.clientX - dx - bounds.left, y: next.clientY - dy - bounds.top }, {
                    width: rect.width + next.clientX - event.clientX,
                    height: rect.height + next.clientY - event.clientY,
                }, origin);
            };
            handle.addEventListener('pointermove', move);
            handle.addEventListener('lostpointercapture', () => {
                handle.removeEventListener('pointermove', move);
                if (moved) onEnd?.();
            }, { once: true });
            event.preventDefault();
        });
    }
