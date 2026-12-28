    // --- Header menu ---
    _sidebarT(key, vars = {}) {
        const mod = globalThis.__omtI18n;
        return mod ? mod.omtModuleT(this, key, vars) : key;
    }

    toggleMenu() {
        // Same as toggleSidebar: tapping chrome UI leaves the selection
        // context — clear any live long-press selection first.
        this._hideTerminalSelectionOverlay?.();
        const menu = document.getElementById('headerMenu');
        const isOpen = menu.classList.contains('open');
        if (isOpen) {
            this.closeMenu();
        } else {
            const split = this._splitView;
            if (split?.sessionsWindow && !split.sessionsWindow.hidden) this._splitSetSessionsOpen(split, false);
            menu.classList.add('open');
            if (split) this._splitGearEscape = this._registerPopupEscape(menu, () => this.closeMenu());
            // Opening the gear menu clears the gear-button dot immediately
            // while keeping the dot on Version / Update inside the menu.
            if (this._omtaUpdateAvailable && !this._omtaUpdateGearDismissed) {
                this._omtaUpdateGearDismissed = true;
            }
            this._syncUpdateBadges?.();
            this._syncRemoteDebugIndicators();
            this._syncPasteFileMenuItem();
            // Billing shells must show the Plan shortcut on the FIRST open
            // too, before any settings tab switch ever ran the sync (the
            // item ships display:none in body.html — gitea #10 codex review).
            this._syncPlanTabVisibility?.();
            // Click-away listener (delayed to avoid catching the current
            // click). Track the arming timer: a close before it fires must
            // cancel the registration, or a fast open→close→open→close
            // cycle stacks a stale listener that no later close can reach
            // (closeMenu removes only the handler the field points at —
            // codex round-2 P2).
            clearTimeout(this._menuClickAwayTimer);
            this._menuClickAwayTimer = setTimeout(() => {
                this._menuClickAwayTimer = null;
                this._menuClickAway = (e) => {
                    const menuEl = document.getElementById('headerMenu');
                    const menuBtn = menuEl ? menuEl.parentElement.querySelector('.menu-btn') : null;
                    // contains(), not identity: the button holds an inline
                    // SVG, so a press on the icon targets the svg/path.
                    if (menuEl && !menuEl.contains(e.target) && !(menuBtn && menuBtn.contains(e.target))) {
                        this.closeMenu();
                    }
                };
                // window-capture pointerdown click-away — see
                // showContextMenu (sessions.js) for the rationale.
                window.addEventListener('pointerdown', this._menuClickAway, true);
            }, 0);
        }
    }

    closeMenu() {
        const menu = document.getElementById('headerMenu');
        menu.classList.remove('open');
        if (this._splitView?.geometry?.compact) this._splitView.cancelRename?.();
        this._splitGearEscape?.();
        this._splitGearEscape = null;
        this._syncUpdateBadges?.();
        this._syncRemoteDebugIndicators();
        this._syncPasteFileMenuItem();
        if (this._menuClickAwayTimer) {
            clearTimeout(this._menuClickAwayTimer);
            this._menuClickAwayTimer = null;
        }
        if (this._menuClickAway) {
            window.removeEventListener('pointerdown', this._menuClickAway, true);
            this._menuClickAway = null;
        }
    }

    setOmtaUpdateAvailable(status, { silentGear = false } = {}) {
        const state = String(status?.state || '');
        if (status && (state === 'available' || state === 'update_ready')) {
            const nextVersion = String(status.latest_version || status.current_version || '');
            const prevVersion = this._omtaUpdateAvailable?.version || '';
            if (!silentGear && (!this._omtaUpdateAvailable || (nextVersion && nextVersion !== prevVersion))) {
                this._omtaUpdateGearDismissed = false;
            } else if (silentGear && !this._omtaUpdateAvailable) {
                this._omtaUpdateGearDismissed = true;
            }
            this._omtaUpdateAvailable = { version: nextVersion, state };
        } else {
            this._omtaUpdateAvailable = null;
            this._omtaUpdateGearDismissed = false;
        }
        this._syncUpdateBadges();
    }

    _syncUpdateBadges() {
        const hasUpdate = Boolean(this._omtaUpdateAvailable);
        const showGearDot = hasUpdate && !this._omtaUpdateGearDismissed;
        const menu = document.getElementById('headerMenu');
        const menuBtn = menu?.parentElement?.querySelector('.menu-btn') || document.querySelector('.menu-btn');
        if (menuBtn) menuBtn.classList.toggle('has-update-badge', showGearDot);
        const versionItem = document.getElementById('versionMenuItem')
            || document.querySelector('#headerMenu [data-act="open-version-modal"]');
        if (versionItem) versionItem.classList.toggle('has-update-badge', hasUpdate);
    }

    // "Paste File" is visually disabled while no terminal session is
    // attached and connected. Deliberately NOT the disabled ATTRIBUTE: a
    // disabled button swallows the tap entirely, so the click handler's
    // not-connected toast backstop (terminal.js pasteFileFromMenu) never
    // fired — the first tap after opening a session did nothing until the
    // ws settled and the sync un-disabled it (the "first Paste File tap is
    // ignored" report). aria-disabled + the class keep the same visuals
    // while the click still reaches the handler.
    _syncPasteFileMenuItem() {
        const item = document.getElementById('pasteFileMenuItem');
        if (!item) return;
        const sessionId = this._navSessionId || this.currentSessionId;
        const entry = sessionId && this.terminals && this.terminals[sessionId];
        const connected = !!(entry && entry.ws && entry.ws.readyState === WebSocket.OPEN);
        item.disabled = false;
        item.setAttribute('aria-disabled', connected ? 'false' : 'true');
        item.classList.toggle('menu-item-disabled', !connected);
    }

    async _openMobileProfiles() {
        // Own Back before the native profile query can yield.
        const { actions, close } = this._workspaceChooser(this.t('accounts_modal_title'));
        await this._loadWorkspaceProfiles();
        if (!actions.isConnected) return;
        const runAction = (fn) => Promise.resolve().then(fn).catch(error => {
            if (/cancelled by user|declined/i.test(String(error?.message || error))) return;
            this.showMessage(this.t('accounts_modal_title'), String(error?.message || error), 'error');
        });
        const renderList = () => {
            actions.replaceChildren();
            const profiles = this._workspaceProfiles || [];
            const accounts = profiles.filter(profile => profile.web_base_url);
            const legacy = this._serverUrl ? [{
                id: 'default',
                name: localStorage.getItem('omt_legacy_profile_name') || this._newSessionProfileLabel({}),
                web_base_url: this._serverUrl,
                needs_sign_in: Boolean(
                    this._workspacePrimaryAuthExpired
                    || (this._workspacePrimaryUnavailable && !this._workspacePrimaryOffline)
                ),
            }] : [];
            const allAccounts = legacy.concat(accounts);
            const directDevices = profiles.filter(profile => profile.local_mobile && profile.direct_device);

            const addSectionTitle = (text) => {
                const heading = document.createElement('div');
                heading.className = 'mobile-profile-section-title';
                heading.textContent = text;
                actions.appendChild(heading);
            };
            const addCard = (title, subtitle, buttons) => {
                const card = document.createElement('div');
                card.className = 'mobile-profile-card';
                const meta = document.createElement('div');
                meta.className = 'mobile-profile-meta';
                const nameEl = document.createElement('div');
                nameEl.className = 'mobile-profile-name';
                nameEl.textContent = title;
                meta.appendChild(nameEl);
                if (subtitle) {
                    const subEl = document.createElement('div');
                    subEl.className = 'mobile-profile-sub';
                    subEl.textContent = subtitle;
                    meta.appendChild(subEl);
                }
                const btnRow = document.createElement('div');
                btnRow.className = 'mobile-profile-actions';
                for (const [label, variant, handler] of buttons) {
                    const btn = document.createElement('button');
                    btn.type = 'button';
                    btn.className = 'modal-btn mobile-profile-btn' + (variant ? ' ' + variant : '');
                    btn.textContent = label;
                    btn.addEventListener('click', handler);
                    btnRow.appendChild(btn);
                }
                card.appendChild(meta);
                card.appendChild(btnRow);
                actions.appendChild(card);
            };

            if (allAccounts.length > 0) {
                if (directDevices.length > 0) addSectionTitle(this.t('mobile_accounts_section_accounts'));
                for (const profile of allAccounts) {
                    const sub = (profile.web_base_url || '')
                        + (profile.needs_sign_in ? ' · ' + this.t('profile_needs_sign_in') : '');
                    const btns = [];
                    if (profile.needs_sign_in) {
                        btns.push([this.t('profile_needs_sign_in'), 'primary', () => {
                            close();
                            if (profile.id === 'default') {
                                this.showLogin();
                            } else {
                                void runAction(() => this._hostInvoke('omtn_reconfigure', { profileId: profile.id }));
                            }
                        }]);
                    }
                    btns.push([this.t('device_action_rename'), '', () => {
                        close();
                        void runAction(async () => {
                            const name = await this.showPrompt(this.t('profile_rename'), this.t('nc_profile_name'), { defaultValue: profile.name });
                            if (!name?.trim()) return;
                            if (profile.id === 'default') localStorage.setItem('omt_legacy_profile_name', name.trim());
                            else await this._hostInvoke('mobile_profile_rename', { profileId: profile.id, name: name.trim() });
                            await this._loadWorkspaceProfiles();
                            void this.fetchSessions();
                            if (this._activeTab === 'devices') void this.fetchAllDevices();
                        });
                    }]);
                    btns.push([this.t('delete'), 'danger', () => {
                        void runAction(async () => {
                            await this._hostInvoke('mobile_profile_remove', { profileId: profile.id });
                            close();
                            if (profile.id === 'default') {
                                localStorage.removeItem('omt_server_url');
                                localStorage.removeItem('omt_jwt_token');
                                localStorage.removeItem('omt_legacy_profile_name');
                            }
                            window.location.replace(new URL('terminal.html', location.href).href);
                        });
                    }]);
                    addCard(profile.name, sub, btns);
                }
            }

            if (directDevices.length > 0) {
                addSectionTitle(this.t('mobile_accounts_section_direct'));
                for (const dev of directDevices) {
                    const addr = dev.direct_device?.address || '';
                    addCard(dev.name, addr, [
                        [this.t('delete'), 'danger', () => {
                            void runAction(async () => {
                                await this._hostInvoke('local_direct_device_remove', { id: dev.id });
                                await this._loadWorkspaceProfiles();
                                void this.fetchDevices(false);
                                void this.fetchSessions();
                                if (this._activeTab === 'devices') void this.fetchAllDevices();
                                renderList();
                            });
                        }],
                    ]);
                }
            }

            const addBtn = document.createElement('button');
            addBtn.type = 'button';
            addBtn.className = 'modal-btn primary';
            addBtn.textContent = '+ ' + this.t('add_device_new_account_btn');
            addBtn.addEventListener('click', () => {
                close();
                void runAction(() => this._hostInvoke('omtn_reconfigure', { profileId: '' }));
            });
            actions.appendChild(addBtn);

            const cancelBtn = document.createElement('button');
            cancelBtn.type = 'button';
            cancelBtn.className = 'modal-btn choice-subtle';
            cancelBtn.textContent = this.t('close');
            cancelBtn.addEventListener('click', close);
            actions.appendChild(cancelBtn);
            actions.querySelector('button')?.focus();
        };
        renderList();
    }

    async openAdminWindow() {
        if (this._shellInfo?.mobile_workspace_accounts) {
            const { draw, then, close } = this._workspaceChooser(this.t('admin'));
            const legacy = this._role === 'admin' && !this._workspacePrimaryUnavailable
                ? [[this._newSessionProfileLabel({}), then(() => this._hostInvoke('open_admin_window', { url: '' }))]] : [];
            const accounts = (this._workspaceProfiles || []).filter(profile => profile.role === 'admin' && !profile.needs_sign_in);
            draw([
                ...legacy,
                ...accounts.map(profile => [profile.name, then(() =>
                    this._hostInvoke('mobile_profile_open_admin', { profileId: profile.id }))]),
                [this.t('cancel'), close],
            ]);
            return;
        }

        // omtn opens admin as a LOCAL window (omta-loader/admin.html) — same
        // origin as the main window, so the JWT in localStorage carries over
        // and no URL/credential forwarding is needed. Browser mode still opens
        // the server-served admin page (same origin).
        const shellBridge = window.__omtShellBridge || null;
        if (shellBridge && typeof shellBridge.openAdminWindow === 'function') {
            try {
                await shellBridge.openAdminWindow(window, this._shellInfo);
            } catch (e) {
                console.error('[omt] openAdminWindow failed', e);
            }
            return;
        }
        if (typeof window.open === 'function') {
            const path = '/?page=admin';
            window.open(window.location.origin + this._deducedPrefix() + path, '_blank', 'noopener');
        }
    }

    // Whether this host can open additional terminal windows — omtn-win/mac
    // only (omtn-android has no window concept; browser users open tabs).
    canOpenTerminalWindow() {
        const shellBridge = window.__omtShellBridge || null;
        return !!(this._shellInfo && this._shellInfo.desktop_shell === true
            && shellBridge && typeof shellBridge.openTerminalWindow === 'function');
    }

    // Open a new terminal window; an optional sessionId deep-links it to that
    // session (?session=<id>, consumed after the first session fetch).
    // Only reachable on omtn-win/mac — the menu entries are gated behind
    // canOpenTerminalWindow().
    async openNewTerminalWindow(sessionId) {
        const shellBridge = window.__omtShellBridge || null;
        try {
            const opened = await shellBridge.openTerminalWindow(
                window, this._shellInfo, sessionId ? { sessionId } : {});
            if (opened) return;
        } catch (e) {
            // Older omtn-desktop lacks the open_terminal_window command —
            // surface an upgrade hint instead of failing silently.
            console.error('[omt] openTerminalWindow failed', e);
            this.showToast(this.t('new_window_upgrade_required'));
            return;
        }
        this.showToast(this.t('new_window_upgrade_required'));
    }

    // Issue #18: multi-profile shells expose their own (trusted, native)
    // switcher. The business page only shows its own profile and asks the
    // shell to open that surface — it never enumerates other profiles.
    canSwitchServerProfile() {
        const shellBridge = window.__omtShellBridge || null;
        return !!(this._shellInfo && this._shellInfo.multi_profile === true
            && shellBridge && typeof shellBridge.openProfileSwitcher === 'function');
    }

    async openProfileSwitcher(startWith) {
        const shellBridge = window.__omtShellBridge || null;
        if (!shellBridge || typeof shellBridge.openProfileSwitcher !== 'function') return;
        try {
            await shellBridge.openProfileSwitcher(window, this._shellInfo, startWith);
        } catch (e) {
            console.error('[omt] openProfileSwitcher failed', e);
        }
    }

    openSessionInNormalView() {
        this.hideContextMenu();
        const sessionId = this.contextSessionId;
        if (!sessionId) return;
        if (this.canOpenTerminalWindow()) return this.openNewTerminalWindow(sessionId);
        if (this._splitView && this._splitNormalView) return this._splitSwitchMobileView(this._splitNormalView, sessionId);
        if (this._splitView) this._leaveSplitView({ sessionId });
    }

    // --- Theme ---
    _getThemePref() {
        return localStorage.getItem('theme') || 'system';
    }

    _setThemePref(pref) {
        localStorage.setItem('theme', pref);
    }

    applyTheme() {
        const pref = this._getThemePref();
        let isDark;
        if (pref === 'dark') {
            isDark = true;
        } else if (pref === 'light') {
            isDark = false;
        } else {
            isDark = window.matchMedia('(prefers-color-scheme: dark)').matches;
        }
        document.body.classList.toggle('theme-light', !isDark);
        window.__omtTheme?.apply();
        // Push palette into live xterm instances (canvas/webgl isn't styled by CSS).
        if (typeof this.applyTerminalTheme === 'function') {
            try { this.applyTerminalTheme(); } catch (e) {}
        }
        // Update menu label
        const labelMap = {
            dark: this._sidebarT('theme_dark'),
            light: this._sidebarT('theme_light'),
            system: this._sidebarT('theme_system'),
        };
        const iconMap = {
            dark: '<path d="M20.5 13A8.5 8.5 0 0 1 11 3.5 8.5 8.5 0 1 0 20.5 13Z"/>',
            light: '<circle cx="12" cy="12" r="4"/><path d="M12 2v2m0 16v2M2 12h2m16 0h2M5 5l1.5 1.5m11 11L19 19M5 19l1.5-1.5m11-11L19 5"/>',
            system: '<rect x="3" y="4" width="18" height="13" rx="2"/><path d="M8 21h8m-4-4v4"/>',
        };
        const label = document.getElementById('themeLabel');
        const icon = document.getElementById('themeIcon');
        if (label) {
            label.dataset.i18n = 'theme_' + (Object.hasOwn(labelMap, pref) ? pref : 'system');
            label.textContent = labelMap[pref] || this._sidebarT('theme_system');
        }
        // The paths are fixed local artwork; no external data enters this markup.
        if (icon) icon.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))('<svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" aria-hidden="true">' + (iconMap[pref] || iconMap.system) + '</svg>');
        this._syncThemeSettings?.();
        this._ephemeralShell?.syncTheme?.();
        if (this._helpActive) this._updateHelpTopbarControls?.();
    }

    cycleTheme() {
        const order = ['system', 'dark', 'light'];
        const cur = this._getThemePref();
        const idx = order.indexOf(cur);
        const next = order[(idx + 1) % order.length];
        this._setThemePref(next);
        this.applyTheme();
    }

    // --- Mobile / Desktop layout mode toggle (mobile gear menu) ---
    applyLayoutMode({ syncSidebar = false } = {}) {
        const pref = this._getLayoutModePref?.() || null;
        document.body.classList.toggle('omt-layout-mobile', pref === 'mobile');
        document.body.classList.toggle('omt-layout-desktop', pref === 'desktop');
        const effectiveNarrow = typeof this.isNarrowViewport === 'function'
            ? this.isNarrowViewport()
            : pref === 'mobile';
        const showToggle = Boolean(this.isMobile || this._shellInfo?.mobile_shell === true);
        const item = document.getElementById('layoutModeMenuItem');
        if (item) item.hidden = !showToggle;
        const label = document.getElementById('layoutModeLabel');
        const icon = document.getElementById('layoutModeIcon');
        const modeKey = effectiveNarrow ? 'layout_mode_mobile' : 'layout_mode_desktop';
        if (label) {
            label.dataset.i18n = modeKey;
            label.textContent = this._sidebarT(modeKey);
        }
        if (icon) {
            const svg = effectiveNarrow
                ? '<rect x="4.5" y="2" width="7" height="12" rx="1.5"/><path d="M7 11.5h2"/>'
                : '<rect x="2" y="3" width="12" height="8.5" rx="1.5"/><path d="M5.5 13.5h5M8 11.5v2"/>';
            icon.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(
                '<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" aria-hidden="true">' + svg + '</svg>',
            );
        }
        if (!syncSidebar) return;
        const sidebar = document.getElementById('sidebar');
        if (!this._splitView) {
            if (!effectiveNarrow) {
                this.sidebarCollapsed = false;
                sidebar?.classList.remove('collapsed');
                document.body.classList.remove('mobile-sidebar-open');
                this._loadSidebarWidth?.();
            } else {
                this.sidebarCollapsed = Boolean(this.currentSessionId);
                sidebar?.classList.toggle('collapsed', this.sidebarCollapsed);
                document.body.classList.toggle('mobile-sidebar-open', !this.sidebarCollapsed);
            }
        }
        this._syncSidebarDrawerOrder?.();
        this._syncNormalWorkspaceTabs?.();
        this._syncMobileLandscapeHeader?.();
        this._syncSplitEntryPoint?.();
        this._syncTerminalAreaGeometry?.();
        setTimeout(() => {
            this._syncTerminalAreaGeometry?.();
            this._requestTerminalFit?.(this.currentSessionId, 'layout-mode');
        }, 120);
    }

    toggleLayoutMode() {
        const next = this.isNarrowViewport?.() ? 'desktop' : 'mobile';
        this._setLayoutModePref?.(next);
        this.applyLayoutMode({ syncSidebar: true });
    }

    // --- Debug mode ---
    _setDebugMode(enabled, { log = false } = {}) {
        this._debugMode = enabled === true;
        this._terminalOperationHistory?.setEnabled?.(this._debugMode);
        if (log && this._debugMode) {
            console.log('[DEBUG] Debug mode enabled');
        }
    }

    _enableRemoteDebugHistory() {
        this._setDebugMode(true);
    }

    _restoreRemoteDebugHistory() {
        this._remoteDebugPreviousDebugMode = undefined;
        this._setDebugMode(false);
    }

    async startRemoteDebug() {
        const remoteDebug = window.__omtRemoteDebug;
        if (!remoteDebug || typeof remoteDebug.startRemoteDebugPageSession !== 'function') {
            this._remoteDebugUi = {
                status: this._sidebarT('remote_debug_status_unavailable'),
                message: this._sidebarT('remote_debug_unavailable'),
                isError: true,
            };
            this._showRemoteDebugModal({
                ...this._remoteDebugUi,
            });
            return;
        }
        this._remoteDebugUi = this._remoteDebugUi || { status: this._sidebarT('remote_debug_status_idle') };
        if (!this._remoteDebugSession || this._remoteDebugSession.closed) {
            this._remoteDebugUi = {
                ...this._remoteDebugUi,
                status: this._sidebarT('remote_debug_status_idle'),
                connectionState: 'idle',
                allowWrite: false,
                capabilities: { write: false },
            };
        }
        this._showRemoteDebugModal(this._remoteDebugUi);
    }

    _remoteDebugProfiles() {
        const others = (this._workspaceProfiles || []).filter(profile =>
            !profile.direct_device && !profile.needs_sign_in && profile.web_base_url?.startsWith('https:'));
        if (this._serverUrl?.startsWith('https:') && this._jwtToken && !this._workspacePrimaryUnavailable) {
            return [{ id: '', name: this._newSessionProfileLabel({}), web_base_url: this._serverUrl }, ...others];
        }
        return others;
    }

    _remoteDebugRelay(profile) {
        const root = profile.web_base_url.replace(/\/+$/, '');
        if (!profile.id) return { address: root };
        return {
            address: root,
            request: async (path, options) => {
                const reply = await this._hostInvoke('profile_workspace_request', {
                    profileId: profile.id, method: options.method, path,
                    body: options.body ? JSON.parse(options.body) : null,
                });
                return { ok: reply.status >= 200 && reply.status < 300, status: reply.status, json: async () => reply.data };
            },
            wsUrl: (path, node) => root.replace(/^https:/, 'wss:') + (node ? '/n' + node : '') + path,
            WebSocketCtor: function (url, protocols) {
                return window.__omtNewWebSocket(url, protocols, null, profile.id);
            },
        };
    }

    async _startRemoteDebugSessionFromModal(triggerBtn, allowWriteOverride) {
        const remoteDebug = window.__omtRemoteDebug;
        if (!remoteDebug || typeof remoteDebug.startRemoteDebugPageSession !== 'function') {
            this._updateRemoteDebugUi({
                status: this._sidebarT('remote_debug_status_unavailable'),
                message: this._sidebarT('remote_debug_unavailable'),
                isError: true,
            });
            return;
        }
        return this._runExclusiveUiAction('remoteDebug:start', {
            button: triggerBtn || '[data-remote-debug-start]',
        }, async () => {
            try {
                if (this._remoteDebugSession && !this._remoteDebugSession.closed) {
                    // Same as Stop, but awaited: wait for the old relay
                    // session's DELETE to finish before creating the
                    // replacement, so a restart cannot race its own freed
                    // quota slot into a transient 429.
                    if (typeof this._remoteDebugSession.release === 'function') {
                        await this._remoteDebugSession.release();
                    } else {
                        this._remoteDebugSession.close();
                    }
                    this._restoreRemoteDebugHistory();
                }
                this._remoteDebugAutoCopiedCode = null;
                const checkbox = triggerBtn?.closest?.('[data-remote-debug-modal]')
                    ?.querySelector?.('[data-remote-debug-allow-write]');
                const allowWrite = typeof allowWriteOverride === 'boolean'
                    ? allowWriteOverride
                    : checkbox?.checked === true;
                const writeSessionId = allowWrite && this._shellInfo?.remote_debug_direct ? this.currentSessionId : null;
                if (allowWrite && this._shellInfo?.remote_debug_direct && !writeSessionId) {
                    throw new Error(this._sidebarT('remote_debug_choose_write_session'));
                }
                const writeSessionName = writeSessionId && this._sessionDisplayName(
                    this.sessions.find(item => item.id === writeSessionId) || { id: writeSessionId });
                this._updateRemoteDebugUi({
                    writeSessionName,
                    status: this._sidebarT('remote_debug_status_creating'),
                    message: '',
                    isError: false,
                    allowWrite,
                    capabilities: { write: allowWrite },
                });
                this._enableRemoteDebugHistory();
                let direct = null;
                let relay = null;
                if (this._shellInfo?.remote_debug_direct) {
                    const route = this._remoteDebugRoute || {};
                    if (route.mode === 'relay') {
                        const profile = this._remoteDebugProfiles().find(account => account.id === route.profileId);
                        if (!profile) throw new Error(this._sidebarT('remote_debug_select_relay'));
                        relay = this._remoteDebugRelay(profile);
                    } else {
                        const port = Number(route.port ?? 42043);
                        if (!Number.isInteger(port) || port < 1 || port > 65535) {
                            throw new Error(this._sidebarT('remote_debug_invalid_port'));
                        }
                        direct = await remoteDebug.openNativeRemoteDebugTransport(
                            this._hostInvoke, route.ip || '127.0.0.1', port,
                            window.__TAURI__.core.Channel,
                        );
                    }
                }
                const session = await remoteDebug.startRemoteDebugPageSession({
                    app: this,
                    allowWrite,
                    ...(writeSessionId ? { writeSessionId } : {}),
                    ...(direct ? { direct } : {}),
                    ...(relay ? { relay } : {}),
                    onStatus: (status) => this._updateRemoteDebugStatus(status),
                    // #3 review fix 1: this lane used to open a NATIVE
                    // WebSocket, silently bypassing the Tauri ws_proxy (and
                    // any per-device proxy). Route it through the same shim
                    // the relay lane uses; no device binding here (the page
                    // debug leg follows the GLOBAL proxy = null override).
                    WebSocketCtor: (typeof window !== 'undefined' && window.__omtNewWebSocket)
                        || WebSocket,
                });
                this._remoteDebugSession = session;
                this._updateRemoteDebugUi({
                    status: this._remoteDebugStatusLabel(session.connectionState || 'connecting'),
                    connectionState: session.connectionState || 'connecting',
                    code: session.code,
                    address: session.address,
                    ttlSeconds: session.ttlSeconds,
                    expiresAtMs: session.expiresAtMs,
                    allowWrite: session.allowWrite === true,
                    capabilities: session.capabilities || { write: session.allowWrite === true },
                });
            } catch (e) {
                this._restoreRemoteDebugHistory();
                this._updateRemoteDebugUi({
                    status: this._sidebarT('remote_debug_status_error'),
                    message: e?.message || String(e),
                    isError: true,
                    allowWrite: false,
                    capabilities: { write: false },
                });
            }
        });
    }

    _updateRemoteDebugStatus(status) {
        const patch = {
            status: this._remoteDebugStatusLabel(status),
            connectionState: status,
        };
        if ((status === 'connected' || status === 'ready') && this._remoteDebugSession) {
            patch.code = this._remoteDebugSession.code;
            patch.ttlSeconds = this._remoteDebugSession.ttlSeconds;
            patch.expiresAtMs = this._remoteDebugSession.expiresAtMs;
            patch.message = '';
            patch.isError = false;
        } else if (status === 'blocked') {
            patch.message = this._sidebarT('remote_debug_blocked');
            patch.isError = true;
        } else if (status === 'error') {
            patch.message = this._sidebarT('remote_debug_ws_error');
            patch.isError = true;
        } else if (status === 'closed') {
            patch.message = this._sidebarT('remote_debug_ws_closed');
            patch.isError = true;
        } else if (status === 'ready') {
            patch.message = '';
            patch.isError = false;
        }
        if (status === 'blocked' || status === 'closed') {
            this._restoreRemoteDebugHistory();
            patch.allowWrite = false;
            patch.capabilities = { write: false };
        }
        this._updateRemoteDebugUi(patch);
    }

    _remoteDebugStatusLabel(status) {
        switch (status) {
            case 'connected': return this._sidebarT('remote_debug_status_connected');
            case 'ready': return this._sidebarT('remote_debug_status_ready');
            case 'blocked': return this._sidebarT('remote_debug_status_blocked');
            case 'closed': return this._sidebarT('remote_debug_status_closed');
            case 'error': return this._sidebarT('remote_debug_status_error');
            case 'connecting': return this._sidebarT('remote_debug_status_connecting');
            case 'idle': return this._sidebarT('remote_debug_status_idle');
            default: return status || this._sidebarT('remote_debug_status_idle');
        }
    }

    _updateRemoteDebugUi(patch) {
        this._remoteDebugUi = { ...(this._remoteDebugUi || { status: this._sidebarT('remote_debug_status_idle') }), ...patch };
        this._syncRemoteDebugIndicators();
        const modal = document.querySelector('.modal-overlay[data-remote-debug-modal]');
        if (modal) this._showRemoteDebugModal(this._remoteDebugUi);
        this._maybeAutoCopyRemoteDebugCode(this._remoteDebugUi?.code, this._remoteDebugUi?.connectionState);
    }

    async _copyRemoteDebugCode(code) {
        if (navigator.clipboard && navigator.clipboard.writeText) {
            await navigator.clipboard.writeText(code);
            return;
        }
        const selection = window.getSelection();
        const range = document.createRange();
        const tmp = document.createElement('code');
        tmp.textContent = code;
        tmp.style.cssText = 'position:fixed;left:-9999px;top:-9999px';
        document.body.appendChild(tmp);
        try {
            range.selectNodeContents(tmp);
            selection.removeAllRanges();
            selection.addRange(range);
            document.execCommand('copy');
            selection.removeAllRanges();
        } finally {
            tmp.remove();
        }
    }

    _maybeAutoCopyRemoteDebugCode(code, connectionState) {
        if (!code || !this._remoteDebugCanExposeCode(connectionState)) return;
        if (this._remoteDebugAutoCopiedCode === code) return;
        this._remoteDebugAutoCopiedCode = code;
        Promise.resolve().then(async () => {
            const toastOwner = (typeof window !== 'undefined' && window.app && typeof window.app.showToast === 'function')
                    ? window.app
                    : (typeof this.showToast === 'function')
                        ? this
                    : null;
            try {
                await this._copyRemoteDebugCode(code);
                if (toastOwner) toastOwner.showToast.call(toastOwner, this._sidebarT('remote_debug_copy_status'), 2500);
            } catch (e) {
                if (toastOwner) toastOwner.showToast.call(toastOwner, this._sidebarT('remote_debug_copy_failed'), 2500);
            }
        });
    }

    _remoteDebugTimeLeftText(expiresAtMs, ttlSeconds) {
        const fallbackMs = Number.isFinite(ttlSeconds) ? ttlSeconds * 1000 : 0;
        const leftMs = Number.isFinite(expiresAtMs) ? expiresAtMs - Date.now() : fallbackMs;
        const total = Math.max(0, Math.ceil(leftMs / 1000));
        const min = Math.floor(total / 60);
        const sec = total % 60;
        return min + ':' + String(sec).padStart(2, '0');
    }

    _remoteDebugCanExposeCode(connectionState) {
        return connectionState === 'connected' || connectionState === 'ready';
    }

    _showRemoteDebugModal({ code, address, ttlSeconds, expiresAtMs, message, writeSessionName, isError = false, status = 'Idle', connectionState = 'idle', allowWrite = false } = {}) {
        document.querySelectorAll('.modal-overlay[data-remote-debug-modal]').forEach((el) => el.remove());
        const overlay = document.createElement('div');
        overlay.className = 'modal-overlay';
        overlay.setAttribute('data-remote-debug-modal', '');

        const content = document.createElement('div');
        content.className = 'modal-content remote-debug-modal';
        overlay.appendChild(content);

        const heading = document.createElement('h3');
        heading.textContent = this._sidebarT('remote_debug');
        content.appendChild(heading);

        if (this._shellInfo?.remote_debug_direct) {
            const route = this._remoteDebugRoute ||= { mode: 'direct', ip: '127.0.0.1', port: 42043 };
            const active = !!(this._remoteDebugSession && !this._remoteDebugSession.closed);
            const scope = document.createElement('p');
            scope.className = 'remote-debug-message';
            scope.textContent = this._sidebarT('remote_debug_workspace_scope');
            content.appendChild(scope);
            if (address && active) {
                const endpoint = document.createElement('code');
                endpoint.className = 'remote-debug-code';
                endpoint.textContent = address;
                content.appendChild(endpoint);
            } else if (status !== this._sidebarT('remote_debug_status_creating')) {
                const layout = document.createElement('div');
                layout.className = 'modal-field remote-debug-transport';
                const modes = document.createElement('select');
                modes.className = 'omt-dd';
                modes.setAttribute('aria-label', this._sidebarT('remote_debug_transport'));
                modes.add(new Option(this._sidebarT('add_device_direct'), 'direct'));
                const accounts = this._remoteDebugProfiles();
                accounts.forEach(account => {
                    modes.add(new Option(this._sidebarT('remote_debug_via_relay', { name: account.name }), 'relay:' + account.id));
                });
                modes.value = route.mode === 'relay' ? 'relay:' + route.profileId : 'direct';
                if (!modes.value) { modes.value = 'direct'; route.mode = 'direct'; }
                layout.appendChild(modes);
                const fields = document.createElement('div');
                fields.className = 'remote-debug-bind';
                for (const [key, label] of [['ip', 'remote_debug_bind_ip'], ['port', 'remote_debug_bind_port']]) {
                    const field = document.createElement('label');
                    field.textContent = this._sidebarT(label);
                    const input = document.createElement('input');
                    input.value = route[key];
                    input.type = key === 'port' ? 'number' : 'text';
                    input.addEventListener('input', () => { route[key] = input.value; });
                    field.appendChild(input);
                    fields.appendChild(field);
                }
                fields.hidden = route.mode === 'relay';
                modes.addEventListener('change', () => {
                    route.mode = modes.value === 'direct' ? 'direct' : 'relay';
                    route.profileId = route.mode === 'relay' ? modes.value.slice(6) : undefined;
                    fields.hidden = route.mode === 'relay';
                });
                layout.appendChild(fields);
                content.appendChild(layout);
                window.__omtDropdowns?.mountOmtDropdownsIn(layout);
            }
        }

        const statusEl = document.createElement('div');
        statusEl.className = 'remote-debug-status';
        statusEl.setAttribute('data-remote-debug-status', '');
        statusEl.textContent = this._sidebarT('remote_debug_status_label', { status });
        content.appendChild(statusEl);

        const writeEnabled = allowWrite === true;
        const writeOption = document.createElement('label');
        writeOption.className = 'remote-debug-write-option';
        const writeCheckbox = document.createElement('input');
        writeCheckbox.type = 'checkbox';
        writeCheckbox.checked = writeEnabled;
        writeCheckbox.setAttribute('data-remote-debug-allow-write', '');
        const writeText = document.createElement('span');
        writeText.textContent = this._sidebarT('remote_debug_allow_write');
        if (this._shellInfo?.remote_debug_direct) {
            const activeSession = this.sessions.find(item => item.id === this.currentSessionId);
            const name = writeSessionName || (activeSession && this._sessionDisplayName(activeSession));
            writeText.textContent = name
                ? this._sidebarT('remote_debug_allow_session_write', { name })
                : this._sidebarT('remote_debug_choose_write_session');
        }
        writeOption.appendChild(writeCheckbox);
        writeOption.appendChild(writeText);
        content.appendChild(writeOption);
        if (writeEnabled) {
            const writeWarning = document.createElement('div');
            writeWarning.className = 'remote-debug-write-warning';
            writeWarning.setAttribute('data-remote-debug-write-warning', '');
            writeWarning.textContent = this._sidebarT('remote_debug_write_enabled');
            content.appendChild(writeWarning);
        }

        const codeVisible = !!(code && this._remoteDebugCanExposeCode(connectionState));
        if (code && !codeVisible && !message) {
            message = this._sidebarT('remote_debug_waiting_ws');
        }

        if (message) {
            const msg = document.createElement('div');
            msg.className = isError ? 'modal-error remote-debug-message' : 'remote-debug-message';
            msg.style.display = 'block';
            msg.textContent = message;
            content.appendChild(msg);
        }

        let extendBtn = null;
        if (codeVisible) {
            const label = document.createElement('div');
            label.className = 'remote-debug-label';
            label.textContent = this._sidebarT('remote_debug_authorization_code');
            content.appendChild(label);

            const codeRow = document.createElement('div');
            codeRow.className = 'remote-debug-code-row';
            const codeEl = document.createElement('code');
            codeEl.className = 'remote-debug-code';
            codeEl.setAttribute('data-remote-debug-code', '');
            codeEl.textContent = code;
            const copyBtn = document.createElement('button');
            copyBtn.type = 'button';
            copyBtn.className = 'modal-btn primary';
            copyBtn.setAttribute('data-remote-debug-copy', '');
            copyBtn.textContent = this._sidebarT('copy');
            codeRow.appendChild(codeEl);
            codeRow.appendChild(copyBtn);
            content.appendChild(codeRow);

            const countdownRow = document.createElement('div');
            countdownRow.className = 'remote-debug-countdown-row';
            const detail = document.createElement('div');
            detail.className = 'remote-debug-detail remote-debug-countdown';
            detail.setAttribute('data-remote-debug-countdown', '');
            detail.textContent = this._sidebarT('remote_debug_expires_in', { time: this._remoteDebugTimeLeftText(expiresAtMs, ttlSeconds) });
            countdownRow.appendChild(detail);

            extendBtn = document.createElement('button');
            extendBtn.type = 'button';
            extendBtn.className = 'modal-btn remote-debug-extend-btn';
            extendBtn.setAttribute('data-remote-debug-extend', '');
            extendBtn.textContent = '+600s';
            extendBtn.addEventListener('click', async () => {
                if (!this._remoteDebugSession || typeof this._remoteDebugSession.extend !== 'function') return;
                await this._runExclusiveUiAction('remoteDebug:extend', {
                    button: extendBtn,
                }, async () => {
                    try {
                        const next = await this._remoteDebugSession.extend();
                        this._updateRemoteDebugUi({
                            ttlSeconds: next.ttlSeconds,
                            expiresAtMs: next.expiresAtMs,
                            message: '',
                            isError: false,
                        });
                    } catch (e) {
                        this._updateRemoteDebugUi({
                            message: e?.message || String(e),
                            isError: true,
                        });
                    }
                });
            });
            countdownRow.appendChild(extendBtn);
            content.appendChild(countdownRow);

            const status = document.createElement('div');
            status.className = 'remote-debug-copy-status';
            status.setAttribute('data-remote-debug-copy-status', '');
            content.appendChild(status);

            copyBtn.addEventListener('click', async () => {
                try {
                    await this._copyRemoteDebugCode(code);
                    status.textContent = this._sidebarT('remote_debug_copy_status');
                } catch (e) {
                    status.textContent = this._sidebarT('remote_debug_copy_failed');
                }
            });
        }

        const actions = document.createElement('div');
        actions.className = 'modal-actions';

        const active = !!(this._remoteDebugSession && !this._remoteDebugSession.closed);
        const startBtn = document.createElement('button');
        startBtn.type = 'button';
        startBtn.className = 'modal-btn primary';
        startBtn.setAttribute('data-remote-debug-start', '');
        startBtn.textContent = active ? this._sidebarT('remote_debug_started') : this._sidebarT('start');
        startBtn.disabled = active || status === this._sidebarT('remote_debug_status_creating');
        writeCheckbox.disabled = active || status === this._sidebarT('remote_debug_status_creating')
            || (this._shellInfo?.remote_debug_direct && !this.currentSessionId);
        actions.appendChild(startBtn);

        const hideBtn = document.createElement('button');
        hideBtn.type = 'button';
        hideBtn.className = 'modal-btn';
        hideBtn.setAttribute('data-remote-debug-hide', '');
        hideBtn.textContent = this._sidebarT('hide');
        hideBtn.disabled = !active;
        actions.appendChild(hideBtn);

        const stopBtn = document.createElement('button');
        stopBtn.type = 'button';
        stopBtn.className = 'modal-btn';
        stopBtn.setAttribute('data-remote-debug-stop', '');
        stopBtn.textContent = this._sidebarT('stop');
        actions.appendChild(stopBtn);
        content.appendChild(actions);

        const onKey = (e) => {
            if (e.key === 'Escape' && overlay.isConnected) hide();
        };
        const removeModal = () => {
            overlay.remove();
            document.removeEventListener('keydown', onKey);
            if (countdownTimer) clearInterval(countdownTimer);
        };
        const hide = () => {
            removeModal();
            this._syncRemoteDebugIndicators();
        };
        startBtn.addEventListener('click', () => this._startRemoteDebugSessionFromModal(startBtn, writeCheckbox.checked === true));
        hideBtn.addEventListener('click', hide);
        stopBtn.addEventListener('click', () => this._stopRemoteDebugSession());
        overlay.addEventListener('click', (e) => {
            if (e.target === overlay) hide();
        });
        document.addEventListener('keydown', onKey);
        document.body.appendChild(overlay);
        const countdownTimer = codeVisible ? setInterval(() => {
            const el = overlay.querySelector('[data-remote-debug-countdown]');
            if (el) el.textContent = this._sidebarT('remote_debug_expires_in', { time: this._remoteDebugTimeLeftText(this._remoteDebugUi?.expiresAtMs, this._remoteDebugUi?.ttlSeconds) });
        }, 1000) : null;
        this._syncRemoteDebugIndicators();
        return overlay;
    }

    _stopRemoteDebugSession() {
        if (this._remoteDebugSession && !this._remoteDebugSession.closed) {
            // Release the server-side relay session at once so Stop stops
            // consuming the per-user quota (the ws close event path also
            // releases; release() is idempotent).
            if (typeof this._remoteDebugSession.release === 'function') {
                this._remoteDebugSession.release();
            } else {
                this._remoteDebugSession.close();
            }
        }
        this._remoteDebugSession = null;
        this._remoteDebugAutoCopiedCode = null;
        this._restoreRemoteDebugHistory();
        this._remoteDebugUi = {
            status: this._sidebarT('remote_debug_status_stopped'),
            connectionState: 'closed',
            allowWrite: false,
            capabilities: { write: false },
        };
        document.querySelectorAll('.modal-overlay[data-remote-debug-modal]').forEach((el) => el.remove());
        this._syncRemoteDebugIndicators();
    }

    _remoteDebugActiveHidden() {
        const active = !!(this._remoteDebugSession && !this._remoteDebugSession.closed);
        const modalOpen = !!document.querySelector('.modal-overlay[data-remote-debug-modal]');
        return active && !modalOpen;
    }

    _remoteDebugOperatorActive() {
        const session = this._remoteDebugSession;
        if (!session || session.closed) return false;
        const sessionState = session.connectionState;
        const uiState = this._remoteDebugUi?.connectionState;
        return session.established === true || sessionState === 'ready' || uiState === 'ready';
    }

    _syncRemoteDebugIndicators() {
        document.querySelectorAll('[data-remote-debug-chip]').forEach((el) => el.remove());
        const activeHidden = this._remoteDebugActiveHidden();
        const operatorActive = activeHidden && this._remoteDebugOperatorActive();
        const writeEnabled = activeHidden && this._remoteDebugSession?.allowWrite === true;
        const menu = document.getElementById('headerMenu');
        const menuOpen = !!(menu && menu.classList.contains('open'));
        const gear = document.querySelector('.menu-btn');
        const menuItem = document.getElementById('remoteDebugMenuItem');
        if (gear) {
            gear.classList.toggle('remote-debug-gear-active', activeHidden && !operatorActive);
            gear.classList.toggle('remote-debug-operator-active', operatorActive);
            gear.classList.toggle('remote-debug-write-enabled', writeEnabled);
            gear.title = writeEnabled
                ? this._sidebarT('remote_debug_write_enabled')
                : this._sidebarT(gear.dataset.i18nTitle || 'menu');
        }
        if (menuItem) {
            menuItem.classList.toggle(
                'remote-debug-operator-active',
                operatorActive && menuOpen,
            );
            menuItem.classList.toggle(
                'remote-debug-menu-attention',
                activeHidden && menuOpen && !operatorActive,
            );
            menuItem.classList.toggle('remote-debug-write-enabled', writeEnabled && menuOpen);
            if (writeEnabled) {
                menuItem.title = this._sidebarT('remote_debug_write_enabled');
            } else {
                menuItem.removeAttribute('title');
            }
        }
    }

    _isAcpSession(sessionId = this.currentSessionId) {
        if (!sessionId) return false;
        const entry = this.terminals?.[sessionId];
        if (entry?.isAcp) return true;
        const listed = this.sessions?.find?.((s) => s && s.id === sessionId);
        if (listed?.session_kind === 'acp') return true;
        const localCreate = typeof this._peekLocalCreate === 'function'
            ? this._peekLocalCreate(sessionId)
            : null;
        if (localCreate?.cmd === '__omt_acp__') return true;
        const agentPending = this._agentPendingCreateFor?.(sessionId);
        return agentPending?.params?.cmd === '__omt_acp__';
    }

    scrollTerminal(action, sessionId = this.currentSessionId) {
        const entry = sessionId && this.terminals[sessionId];
        if (entry?.isAcp && entry.acpView) {
            if (action === 'top') entry.acpView.scrollToTop?.(true);
            else if (action === 'bottom') entry.acpView.scrollToBottom?.(true);
            return;
        }
        if (!entry || !entry.term || !entry.scrollState) return;
        const buffer = entry.term.buffer;
        const active = buffer && buffer.active;
        const hasScrollback = active && active.baseY > 0;
        switch(action) {
            case 'top':    entry.scrollState.scrollToTop(entry.term); break;
            case 'bottom': entry.scrollState.scrollToBottom(entry.term); break;
            case 'pgup':
                if (!hasScrollback) {
                    this._sendNavKey(sessionId, '\x1b[5~');
                } else {
                    entry.scrollState.scrollPages(entry.term, -1);
                }
                break;
            case 'pgdn':
                if (!hasScrollback) {
                    this._sendNavKey(sessionId, '\x1b[6~');
                } else {
                    entry.scrollState.scrollPages(entry.term, 1);
                }
                break;
        }
        this._updateAutoScrollIndicator();
    }

    _updateAutoScrollIndicator() {
        // Auto-scroll state tracked internally; no visual indicator needed after FAB removal
    }

    toggleFreeze() {
        if (this._isAcpSession?.(this.currentSessionId)) return;
        if (this._frozen) {
            this._unfreeze();
        } else {
            this._freeze();
        }
    }

    _freeze() {
        this._frozen = true;
        this._frozenBuffer = [];
        this._updateFreezeUI();
        // Input is refused while frozen — keep the soft keyboard closed too.
        this._syncAllInputModes?.();
    }

    _unfreeze() {
        this._frozen = false;
        // Flush buffered output to terminal (or ACP view)
        const entry = this.currentSessionId && this.terminals[this.currentSessionId];
        if (entry?.isAcp) {
            if (this._frozenBuffer.length > 0) {
                for (const chunk of this._frozenBuffer) {
                    entry.acpView?.handleRawOutput?.(chunk);
                }
            }
            entry.acpView?._syncActionButton?.();
        } else {
            const term = entry && entry.term;
            if (term && this._frozenBuffer.length > 0) {
                for (const chunk of this._frozenBuffer) {
                    if (!entry.renderBuffer) entry.renderBuffer = [];
                    entry.renderBuffer.push(chunk);
                }
                if (!entry.renderFlushPending) {
                    entry.renderFlushPending = true;
                    setTimeout(() => { this._flushRenderBuffer(term, entry); }, 0);
                }
            }
        }
        this._frozenBuffer = [];
        this._updateFreezeUI();
        this._syncAllInputModes?.();
    }

    _syncFreezeButton(button, frozen, showLabel = false) {
        if (!button) return;
        if (button.dataset.freezeState !== String(frozen)) {
            const shape = frozen
                ? '<polygon points="5 3 19 12 5 21 5 3"/>'
                : '<rect x="6" y="4" width="4" height="16"/><rect x="14" y="4" width="4" height="16"/>';
            button.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(
                `<svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true">${shape}</svg>`);
            if (showLabel) button.append(document.createElement('span'));
            button.dataset.freezeState = String(frozen);
            button.classList.toggle('frozen', frozen);
            button.setAttribute('aria-pressed', String(frozen));
        }
        if (showLabel) button.lastElementChild.textContent = this._sidebarT(frozen ? 'unfreeze' : 'freeze');
        button.title = this._sidebarT(frozen ? 'unfreeze_output_title' : 'freeze_output_title');
        button.setAttribute('aria-label', button.title);
    }

    _updateFreezeUI() {
        const isAcp = !!this._isAcpSession?.(this.currentSessionId);
        const isPage = !!(this.currentSessionId && (this.terminals?.[this.currentSessionId]?.isPage || this._isPageSession?.(this.currentSessionId)));
        const freezeBtn = document.getElementById('freezeBtn');
        if (freezeBtn) freezeBtn.hidden = isAcp || isPage;
        this._syncFreezeButton(freezeBtn, this._frozen);
        this._syncNavDropdown();
        // Frozen badge — two independent meanings share one badge: the
        // user froze output (_frozen, toggled), or the CURRENT session is
        // a finalized cached last page (frozenView done — passive hint).
        // The cached page never sets _frozen=true: that flag refuses
        // input and buffers output, both meaningless on a dead entry.
        const badge = document.getElementById('frozenBadge');
        if (badge) {
            const cur = this.currentSessionId && this.terminals[this.currentSessionId];
            const cachedDone = !!(cur && cur.frozenView && cur.frozenView.state === 'done');
            badge.style.display = (!isAcp && !isPage && (this._frozen || cachedDone)) ? 'flex' : 'none';
        }
    }

    initDesktopNavBtn() {
        const btn = document.getElementById('desktopNavBtn');
        if (!btn || btn.dataset.navBound === '1') return;
        btn.dataset.navBound = '1';
        btn.addEventListener('click', event => this.toggleNavDropdown(btn, null, event.detail === 0));
    }

    initMobileNavBtn() {
        return;
    }

    // Shared document-level click-away. Registered once, independent of
    // whether both buttons exist. Pre-Task-4 this lived inside
    // initDesktopNavBtn; hoisted so a mobile-only render still closes on
    // outside tap.
    initNavDropdownClickAway() {
        if (this._navClickAwayBound) return;
        this._navClickAwayBound = true;
        document.addEventListener('click', (e) => {
            const dropdown = document.getElementById('navDropdown');
            if (!dropdown || dropdown.style.display !== 'flex') return;
            if (this._navAnchor?.contains(e.target)) return;
            if (dropdown.contains(e.target)) return;
            if (document.getElementById('moveGroupMenu')?.contains(e.target)
                || document.getElementById('sessionColorMenu')?.contains(e.target)
                || document.getElementById('ctxAgentSubmenu')?.contains(e.target)) return;
            this.closeNavDropdown();
        });
    }

    // Keep the fixed dropdown outside the translated terminal area so an
    // Android IME pan cannot move or clip it a second time.
    toggleNavDropdown(anchorBtn, sessionId = null, focus = false, { subTerm = false } = {}) {
        const dropdown = document.getElementById('navDropdown');
        if (!dropdown) return;
        const anchor = anchorBtn || document.getElementById('desktopNavBtn');
        const wasOpen = dropdown.style.display === 'flex' && this._navAnchor === anchor;
        this.closeNavDropdown();
        if (wasOpen || !anchor) return;
        this._navAnchor = anchor;
        this._navSessionId = sessionId;
        this._navSubTerm = Boolean(subTerm);
        anchor.setAttribute('aria-expanded', 'true');
        document.body.appendChild(dropdown);
        dropdown.style.display = 'flex';
        this._syncNavDropdown();
        const placement = this._toolbarPosition?.() === 'bottom' ? 'above' : 'auto';
        window.__omtDropdowns.placeMenu(dropdown, anchor, { placement, alignEnd: true });
        this._navViewportEvents = new AbortController();
        const events = { signal: this._navViewportEvents.signal };
        window.addEventListener('resize', () => this.closeNavDropdown(), events);
        window.visualViewport?.addEventListener('resize', () => this.closeNavDropdown(), events);
        window.visualViewport?.addEventListener('scroll', () => this.closeNavDropdown(), events);
        this._navEscape = this._registerPopupEscape?.(dropdown, () => {
            this.closeNavDropdown();
            anchor.focus({ preventScroll: true });
        });
        if (focus) dropdown.querySelector('button:not(:disabled)')?.focus({ preventScroll: true });
    }

    _syncSessionFontControl(group, sessionId) {
        if (!group) return;
        const size = sessionId ? this._readSessionFontSize(sessionId) : null;
        for (const button of group.querySelectorAll('button')) {
            button.disabled = size == null;
            if (button.dataset.adjust !== '0') continue;
            button.textContent = size == null ? '—' : size + 'px';
            button.title = size == null ? this._sidebarT('split_session_font')
                : this._sidebarT('split_font_value', { size });
            button.setAttribute('aria-label', button.title);
        }
    }

    _syncNavDropdown() {
        const dropdown = document.getElementById('navDropdown');
        if (dropdown?.style.display !== 'flex') return;
        const sid = this._navSessionId || this.currentSessionId;
        const isSubTerm = Boolean(this._navSubTerm);
        const isAcp = !isSubTerm && !!this._isAcpSession?.(sid);
        const setHidden = (selector, hidden) => {
            const node = dropdown.querySelector(selector);
            if (node) node.hidden = hidden;
        };
        setHidden('[data-arg-where="pgup"]', isAcp);
        setHidden('[data-arg-where="pgdn"]', isAcp);
        setHidden('hr', isAcp);
        setHidden('[data-act="nav-refit"]', isAcp);
        setHidden('.session-font-actions', !sid);
        setHidden('[data-act="nav-session-colors"]', isAcp || !sid);
        setHidden('[data-act="nav-refresh-snapshot"]', isAcp);
        setHidden('[data-act="nav-clear-screen"]', isAcp);
        setHidden('#pasteFileMenuItem', isAcp);
        setHidden('#navDropdownFreezeItem', isAcp);
        const exportBtn = dropdown.querySelector('#navExportAcpHistoryItem');
        if (exportBtn) {
            exportBtn.hidden = !isAcp;
            if (isAcp) {
                const acpView = this.terminals?.[sid]?.acpView;
                exportBtn.disabled = !(acpView && acpView.canExportHistoryArchive?.());
            }
        }
        if (sid) this.contextSessionId = sid;
        const navActions = dropdown.querySelector('#navSessionActions');
        const navActionsSep = dropdown.querySelector('#navSessionActionsSep');
        if (navActions) {
            const count = !isSubTerm && sid && typeof this._renderNavSessionActions === 'function'
                ? this._renderNavSessionActions(navActions, sid, { includeColors: false })
                : 0;
            navActions.hidden = count === 0;
            if (navActionsSep) navActionsSep.hidden = count === 0;
        }
        this._syncSessionFontControl?.(dropdown.querySelector('.session-font-actions'), sid);
        if (isAcp) {
            const inputbox = document.getElementById('navInputboxItem');
            if (inputbox) inputbox.style.display = 'none';
            return;
        }
        if (isSubTerm) {
            const subFrozen = Boolean(this.terminals?.[sid]?._subTerm?.frozen);
            this._syncFreezeButton(document.getElementById('navDropdownFreezeItem'), subFrozen, true);
            this._syncPasteFileMenuItem();
            const inputbox = document.getElementById('navInputboxItem');
            if (inputbox) {
                const wsOpen = this.terminals?.[sid]?.ws?.readyState === WebSocket.OPEN;
                inputbox.style.display = wsOpen ? '' : 'none';
            }
            return;
        }
        const frozen = this._navSessionId ? this.terminals[sid]?.splitFrozen : this._frozen;
        this._syncFreezeButton(document.getElementById('navDropdownFreezeItem'), !!frozen, true);
        this._syncPasteFileMenuItem();
        this._updateInputboxVisibility?.();
    }

    closeNavDropdown() {
        const dropdown = document.getElementById('navDropdown');
        if (dropdown) dropdown.style.display = 'none';
        this._hideMoveGroupMenu?.();
        this._hideSessionColorMenu?.();
        this._hideCtxAgentSubmenu?.();
        this._navViewportEvents?.abort();
        this._navViewportEvents = null;
        this._navAnchor?.setAttribute('aria-expanded', 'false');
        this._navAnchor = null;
        this._navSessionId = null;
        this._navSubTerm = false;
        this._navEscape?.();
        this._navEscape = null;
    }

    refreshTerminalSnapshot(sessionId = this.currentSessionId, maxBytes = 256 * 1024) {
        if (!sessionId) return false;
        const entry = this.terminals[sessionId];
        if (!entry?.ws || entry.ws.readyState !== WebSocket.OPEN) return false;
        entry.fitReplayRefreshPending = false;
        // gitea#8: the nav refresh doubles as the manual resync — a V2
        // session gets a fresh-generation transaction (reset + safe-cut
        // snapshot + explicit mode restore); legacy sessions keep the
        // legacy refresh. A confirmed-V2 session never downgrades.
        // Round-5 S01: _snapshotV2TryRequest is tri-state — 'legacy' is a
        // TRUTHY string, so a boolean `!` never fell through and the nav
        // refresh silently sent nothing for identity-less sessions.
        const v2Outcome = this._snapshotV2TryRequest?.(sessionId, entry, 'manual-refresh', maxBytes);
        if (v2Outcome === 'v2') {
            this._setSnapshotRecoveryStatus(entry, 'snapshot_recovery_refreshing', true);
            return true;
        }
        if (v2Outcome === 'v2-parked' || entry.snapshotV2?.v2Confirmed) return false;
        return this._sendRefresh(sessionId, maxBytes, entry.ws) === true;
    }

    _activateNavTarget(sessionId) {
        if (sessionId && this._splitView && sessionId !== this.currentSessionId) {
            this._splitActivate(sessionId, this._shellInfo?.desktop_shell === true);
        }
    }

    _sendNavKey(sessionId, data) {
        if (!sessionId) return;
        this._activateNavTarget(sessionId);
        this._sendInput(sessionId, data);
    }

    sendCtrlL(sessionId = this.currentSessionId) {
        this._sendNavKey(sessionId, '\x0c');
    }

    refitTerminal(sessionId = this.currentSessionId) {
        this._requestTerminalFit(sessionId, 'manual-refit', { forceResize: true });
        if (!sessionId) return;
        const entry = this.terminals?.[sessionId];
        const wsOpen = typeof WebSocket !== 'undefined' ? WebSocket.OPEN : 1;
        if (!entry || entry.fitReplayRefreshPending !== true || !entry.ws || entry.ws.readyState !== wsOpen) return;
        entry.fitReplayRefreshPending = false;
        this._sendRefresh(sessionId, 256 * 1024, entry.ws);
    }

    _buildWorkspaceShortcutButtons(container, controls, buttonClass, selectTab) {
        const buttons = {};
        for (const icon of document.getElementById('splitWorkspaceIcons').content.children) {
            const tab = icon.dataset.tab;
            const button = document.createElement('button');
            button.className = buttonClass;
            button.type = 'button';
            button.dataset.tab = tab;
            button.dataset.i18nTitle = tab;
            button.setAttribute('data-i18n-aria-label', tab);
            button.title = this.t(tab);
            button.setAttribute('aria-label', button.title);
            button.setAttribute('aria-controls', controls);
            button.setAttribute('aria-expanded', 'false');
            button.hidden = tab === 'peers' && this._shellInfo?.peer_transfer !== true;
            button.addEventListener('click', () => selectTab(tab));
            button.append(icon.cloneNode(true));
            buttons[tab] = button;
            container.append(button);
        }
        return buttons;
    }

    _syncNormalWorkspaceTabs() {
        const container = document.getElementById('normalWorkspaceTabs');
        if (!container) return;
        // Wide/desktop Normal View pins the sidebar permanently; users switch
        // tabs directly inside the sidebar instead of top-left shortcut icons.
        if (!this.isNarrowViewport()) {
            container.hidden = true;
            return;
        }
        container.hidden = false;
        if (!this._normalWorkspaceButtons) {
            this._normalWorkspaceButtons = this._buildWorkspaceShortcutButtons(container, 'sidebar',
                'sidebar-toggle', tab => {
                    if (this._activeTab === tab && !this.sidebarCollapsed) {
                        this.toggleSidebar();
                        return;
                    }
                    if (this._activeTab !== tab) this.switchTab(tab);
                    if (this.sidebarCollapsed) this.toggleSidebar();
                });
        }
        for (const [tab, button] of Object.entries(this._normalWorkspaceButtons)) {
            button.setAttribute('aria-expanded', String(!this.sidebarCollapsed && this._activeTab === tab));
            if (tab === 'peers') button.hidden = this._shellInfo?.peer_transfer !== true;
        }
        this._syncPeerUnreadBadges?.();
    }

    // --- Tab switching ---
    _syncSidebarDrawerOrder() {
        const sidebar = document.getElementById('sidebar');
        if (!sidebar) return;
        const bottom = !this._splitView && this._toolbarPosition() === 'bottom' && this.isNarrowViewport()
            && document.body.classList.contains('mobile-sidebar-open');
        sidebar.classList.toggle('sidebar-bottom-drawer', bottom);
        const tabs = document.getElementById('sidebarHeader');
        const place = (parent, node, last) => {
            if (!parent || !node || node.parentElement !== parent) return;
            if (last && parent.lastElementChild !== node) parent.append(node);
            else if (!last && parent.firstElementChild !== node) parent.prepend(node);
        };
        place(sidebar, tabs, bottom);
        for (const id of ['sessionsPanel', 'pagesPanel', 'devicesPanel']) {
            const panel = document.getElementById(id);
            const controls = panel?.querySelector('.sidebar-panel-controls');
            place(panel, controls, bottom);
            place(controls, controls?.querySelector('.sidebar-search')?.closest('.sidebar-panel-controls > *'), !bottom);
        }
        const roster = sidebar.querySelector('.peers-view-roster');
        place(roster, roster?.querySelector('.peers-roster-body'), !bottom);
        place(roster, roster?.querySelector('.peers-topbar'), bottom);
    }

    _visibleSidebarTabs() {
        const order = [
            ['sessions', 'tabSessions'],
            ['pages', 'tabPages'],
            ['devices', 'tabDevices'],
            ['peers', 'tabPeers'],
        ];
        return order
            .filter(([key, btnId]) => {
                if (key === 'peers' && this._shellInfo?.peer_transfer !== true) {
                    const btn = document.getElementById(btnId);
                    if (!btn || btn.hidden || btn.style.display === 'none') return false;
                }
                const btn = document.getElementById(btnId);
                return Boolean(btn && !btn.hidden && btn.style.display !== 'none');
            })
            .map(([key]) => key);
    }

    initSidebarTabSwipe() {
        const sidebar = document.getElementById('sidebar');
        if (!sidebar || this._sidebarTabSwipeInstalled) return;
        this._sidebarTabSwipeInstalled = true;

        let swipe = null;
        const EDGE_GUARD_PX = 20;
        const MIN_SWIPE_X = 56;
        const MAX_DURATION_MS = 700;

        const isIgnoredTarget = (target) => {
            if (!target || typeof target.closest !== 'function') return false;
            if (target.closest('input, textarea, select, [contenteditable="true"], .drag-handle, [data-act="device-drag-handle"], .sidebar-resize-handle, .device-status-tooltip')) {
                return true;
            }
            let el = target;
            while (el && el !== sidebar) {
                if (el.scrollWidth > el.clientWidth + 2) {
                    const overflowX = typeof getComputedStyle === 'function' ? getComputedStyle(el).overflowX : '';
                    if (overflowX === 'auto' || overflowX === 'scroll') return true;
                }
                el = el.parentElement;
            }
            return false;
        };

        sidebar.addEventListener('touchstart', (e) => {
            if (!e.touches || e.touches.length !== 1) {
                swipe = null;
                return;
            }
            if (sidebar.classList.contains('collapsed') && !document.body.classList.contains('mobile-sidebar-open')) {
                swipe = null;
                return;
            }
            if (document.body.classList.contains('dragging') || document.body.classList.contains('sidebar-resizing')) {
                swipe = null;
                return;
            }
            if (isIgnoredTarget(e.target)) {
                swipe = null;
                return;
            }
            const t = e.touches[0];
            const vw = window.innerWidth || 0;
            if (vw > 0 && (t.clientX < EDGE_GUARD_PX || t.clientX > vw - EDGE_GUARD_PX)) {
                swipe = null;
                return;
            }
            swipe = {
                startX: t.clientX,
                startY: t.clientY,
                startTime: Date.now(),
                cancelled: false,
            };
        }, { passive: true });

        sidebar.addEventListener('touchmove', (e) => {
            if (!swipe) return;
            if (!e.touches || e.touches.length !== 1) {
                swipe.cancelled = true;
                return;
            }
            if (document.body.classList.contains('dragging')) {
                swipe.cancelled = true;
            }
        }, { passive: true });

        const finishSwipe = (e) => {
            const state = swipe;
            swipe = null;
            if (!state || state.cancelled) return;
            const t = e.changedTouches && e.changedTouches[0];
            if (!t) return;
            if (Date.now() - state.startTime > MAX_DURATION_MS) return;
            const dx = t.clientX - state.startX;
            const dy = t.clientY - state.startY;
            if (Math.abs(dx) < MIN_SWIPE_X) return;
            if (Math.abs(dx) <= Math.abs(dy) * 1.4) return;
            const tabs = this._visibleSidebarTabs();
            if (tabs.length < 2) return;
            const cur = this._activeTab || 'sessions';
            const idx = tabs.indexOf(cur);
            if (idx < 0) return;
            const nextIdx = dx < 0 ? idx + 1 : idx - 1;
            if (nextIdx < 0 || nextIdx >= tabs.length) return;
            this.switchTab(tabs[nextIdx]);
        };

        sidebar.addEventListener('touchend', finishSwipe, { passive: true });
        sidebar.addEventListener('touchcancel', () => { swipe = null; }, { passive: true });
    }

    switchTab(tab) {
        const panels = { sessions: 'sessionsPanel', pages: 'pagesPanel', devices: 'devicesPanel', peers: 'peersPanel' };
        const tabs = { sessions: 'tabSessions', pages: 'tabPages', devices: 'tabDevices', peers: 'tabPeers' };

        for (const [key, id] of Object.entries(panels)) {
            const el = document.getElementById(id);
            if (el) el.style.display = key === tab ? 'flex' : 'none';
        }
        for (const [key, id] of Object.entries(tabs)) {
            const el = document.getElementById(id);
            if (el) el.classList.toggle('tab-active', key === tab);
        }

        this._activeTab = tab;
        if (tab !== 'peers') this._peerClosePopup?.();
        this._syncSidebarDrawerOrder?.();
        this._syncNormalWorkspaceTabs();
        this._syncSplitWorkspaceTabs?.();
        this._emitCdpEvent('tab_switched', { tab });
        if (tab === 'pages') this.renderPageList?.();
        if (tab === 'devices') this.fetchAllDevices();
        if (tab === 'peers') this.openPeersTab();
        this._syncPeerUnreadBadges?.();
    }

    // --- Sidebar resize ---
    initSidebarResize() {
        const handle = document.getElementById('sidebarResizeHandle');
        if (!handle) return;
        const sidebar = document.getElementById('sidebar');
        let startX = 0;
        let startWidth = 0;
        let finishTimer = null;

        const onMouseMove = (e) => {
            const newWidth = Math.min(Math.max(startWidth + (e.clientX - startX), 150), window.innerWidth * 0.5);
            sidebar.style.setProperty('--sidebar-width', newWidth + 'px');
            this._requestTerminalFit(this.currentSessionId, 'sidebar-resize-drag', { sendResize: false });
        };

        const onMouseUp = () => {
            document.removeEventListener('mousemove', onMouseMove);
            document.removeEventListener('mouseup', onMouseUp);
            document.body.classList.remove('sidebar-resizing');
            const width = parseInt(getComputedStyle(sidebar).getPropertyValue('width'));
            if (width) localStorage.setItem('sidebar-width', width);
            this._requestTerminalFit(this.currentSessionId, 'sidebar-resize-final', { sendResize: false });
            clearTimeout(finishTimer);
            finishTimer = setTimeout(() => {
                this._suppressTerminalResizeSend = false;
            }, 250);
        };

        handle.addEventListener('mousedown', (e) => {
            if (this.isMobile) return;
            e.preventDefault();
            startX = e.clientX;
            startWidth = sidebar.offsetWidth;
            this._suppressTerminalResizeSend = true;
            clearTimeout(finishTimer);
            document.body.classList.add('sidebar-resizing');
            document.addEventListener('mousemove', onMouseMove);
            document.addEventListener('mouseup', onMouseUp);
        });
    }

    _loadSidebarWidth() {
        if (this.isMobile) return;
        const saved = localStorage.getItem('sidebar-width');
        if (saved) {
            const w = parseInt(saved);
            if (w >= 150 && w <= window.innerWidth * 0.5) {
                document.getElementById('sidebar').style.setProperty('--sidebar-width', w + 'px');
            }
        }
    }
