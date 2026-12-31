    constructor({ authRequestTimeoutMs = 10000 } = {}) {
        if (window.__OMT_MAC_OVERLAY__) {
            document.documentElement.classList.add('omt-mac-overlay');
            document.getElementById('header')?.setAttribute('data-tauri-drag-region', '');
            document.getElementById('settingsNav')?.setAttribute('data-tauri-drag-region', '');
        }
        this._authRequestTimeoutMs = authRequestTimeoutMs;
        this.sessions = [];
        this._initPageSessions?.();
        this.devices = [];
        // Per-session download tasks (user feedback 2026-10-19): downloads
        // collapse to the session row, one ACTIVE task per session, sessions
        // independent. sessionId -> task; the task outlives its modal view.
        this._downloadTasks = new Map();
        // The sessionId whose download detail modal is currently EXPANDED
        // (at most one; collapsing or finishing releases it).
        this._downloadModalSessionId = null;
        this.currentSessionId = null;
        this.terminals = {}; // sessionId -> { term, fitAddon, el, disposables, ws, ... }
        this.term = null;     // shortcut to current session's terminal
        this.fitAddon = null; // shortcut to current session's fitAddon
        this.connected = false;
        this._p2p = null;
        this.refreshTimer = null;
        this.sidebarCollapsed = true;
        this.isMobile = false;
        this._showAttachedOnlySessions = false;
        this._suppressTerminalResizeSend = false;
        this.contextSessionId = null;
        // modifiers 由软键盘组件持有(keyboard.js 的 get modifiers 委托),
        // 这里不能赋值 —— getter-only 属性赋值会抛 TypeError。
        this._longPressTimer = null;
        // Set when a context menu opens via touch long-press; the next click
        // (the one iOS synthesizes on finger-lift) is swallowed — see
        // _installDataActDelegation.
        this._longPressClickPending = false;
        this.fileManagerPath = '/';
        this.fileManagerEditing = null;
        this._fileCallbacks = {};
        // Chunked file transfer (sprint: file-transfer-chunking) — per-
        // transfer-id callbacks for the new MsgTypes. _handleChunkedTransferMessage
        // (in files.js) reads these maps; upload/download driver code (Tasks
        // 9-10) writes them.
        this._uploadAckCallbacks = {};
        this._downloadStartCallbacks = {};
        this._downloadChunkCallbacks = {};
        this._activeTab = 'sessions';
        this._frozen = false;
        this._frozenBuffer = [];
        const shellBridge = window.__omtShellBridge || null;
        this._shellInfo = shellBridge && typeof shellBridge.readShellInfo === 'function'
            ? shellBridge.readShellInfo(window)
            : null;
        this._hasTauriHost = shellBridge && typeof shellBridge.detectTauriHost === 'function'
            ? shellBridge.detectTauriHost(window)
            : (!!(window.__TAURI_INTERNALS__ || window.__TAURI__)
                || location.hostname === 'tauri.localhost'
                || location.protocol === 'tauri:');
        this._shellMode = shellBridge && typeof shellBridge.isShellMode === 'function'
            ? shellBridge.isShellMode(this._shellInfo)
            : false;
        this._localAssets = !!(this._shellInfo && this._shellInfo.local_assets === true);
        this._hostInvoke = shellBridge && typeof shellBridge.invokeCommand === 'function'
            ? shellBridge.invokeCommand(window)
            : ((window.__TAURI__ && window.__TAURI__.core && typeof window.__TAURI__.core.invoke === 'function')
                ? window.__TAURI__.core.invoke.bind(window.__TAURI__.core)
                : null);
        this._nativeIdentityBridge = shellBridge && typeof shellBridge.nativeIdentityBridgeAvailable === 'function'
            ? shellBridge.nativeIdentityBridgeAvailable(window, this._shellInfo)
            : false;
        this._disposeWindowTitleSync = shellBridge && typeof shellBridge.installWindowTitleSync === 'function'
            ? shellBridge.installWindowTitleSync(window, this._shellInfo)
            : null;
        // Legacy Tauri mode keeps native identity/JWT/OAuth bridges.
        // Versioned shell mode keeps only host capabilities.
        this._isTauri = this._hasTauriHost && !this._shellMode;
        this._serverUrl = (localStorage.getItem('omt_server_url') || '').trim();
        this._jwtToken = null;
        // The code is exchanged from this trusted local runtime; credentials
        // never pass through the shared static callback page.
        const oauthReturn = shellBridge && typeof shellBridge.consumeOauthReturnHash === 'function'
            ? shellBridge.consumeOauthReturnHash(window)
            : null;
        if (this._usesNativeJwtAuth()) {
            this._jwtToken = localStorage.getItem('omt_jwt_token') || null;
        } else {
            try {
                this._jwtToken = sessionStorage.getItem('omt_oauth_jwt_token') || null;
            } catch (_) {}
        }
        this._pendingOauthError = (oauthReturn && oauthReturn.error) || null;
        // The error text of an OAuth return fragment is only ours to show
        // inside a shell, where omtn writes that fragment itself (bundled
        // page on the tauri.localhost origin). On the public web the same
        // #message= / #code= / #oauth_error= fragment is just part of a link
        // anyone can send, and would land verbatim in the real login card
        // (issue #16 B4-01) — remember its origin so the login view can
        // swap in a fixed notice unless the page is shell-hosted.
        this._pendingOauthErrorFromUrl = !!this._pendingOauthError;
        this._pendingNativeOAuthCallback = oauthReturn && oauthReturn.code ? oauthReturn : null;
        this._debug = false;
        this._debugMode = false;
        this._terminalOperationHistory = window.__omtTerminalOperationHistory
            ? window.__omtTerminalOperationHistory.createTerminalOperationHistory()
            : null;
        this._i18n = window.__omtI18n
            ? window.__omtI18n.createOmtI18n(window.__omtI18n.OMT_I18N_DICTIONARIES)
            : null;
        this._ready = false;
        this._startupLoadingActive = false;
        this._pendingOAuthReturnState = null;
        this._pendingLinkedAccountsBanner = oauthReturn && oauthReturn.linked
            ? 'oauth_linked'
            : null;
        // Per-session liveness detector. Driven ONLY by client-decrypted E2E
        // frame arrivals (including TypeHeartbeat). MUST NOT be bumped by any
        // server-reported status — a compromised omts must not silence this.
        this.stallDetector = new StallDetector({ timeoutMs: 30000 });
    }

    // --- data-act delegation (CSP: no inline event handlers) --------------
    // The page CSP ships script-src WITHOUT 'unsafe-inline', so inline
    // onclick/onchange/... attributes never run. Elements declare intent via
    // data-act="<name>" (+ data-arg-* attributes for arguments, attribute-
    // escaped with escAttr); each module registers a handler table
    // (_dataAct<App|Body|Sessions|...>) mapping action names to closures.
    // One delegated listener per event type on document covers both the
    // static body.html DOM and innerHTML-rendered lists (the listener sits
    // on the stable ancestor, so re-renders cannot lose bindings). Dispatch
    // resolves the NEAREST [data-act] ancestor, mirroring how an inline
    // handler on an inner element used to shadow the outer one (e.g. the
    // session drag-handle guard).
    _dataActTables() {
        if (this._dataActCache) return this._dataActCache;
        const merged = {
            click: {}, change: {}, input: {}, dblclick: {},
            contextmenu: {}, mousedown: {}, touchstart: {}, touchmove: {}, touchend: {},
        };
        for (const registrar of [this._dataActApp(), this._dataActBody(), this._dataActSessions(), this._dataActFiles(), this._dataActDevices(), this._dataActDialog(), this._dataActSoftKeyboard(), this._dataActAgent?.() || {}, this._dataActSettings()]) {
            for (const type of Object.keys(registrar)) Object.assign(merged[type], registrar[type]);
        }
        this._dataActCache = merged;
        return merged;
    }

    _installDataActDelegation() {
        if (this._dataActInstalled) return;
        this._dataActInstalled = true;
        // iOS WebKit synthesizes a click when the finger lifts after a
        // long-press (Chromium cancels the tap once contextmenu fires, iOS
        // does not). That click lands on the row under the just-opened
        // context menu and both dismisses it (the capture click-away) and
        // fires the row's tap action — connectTerminal then collapses the
        // mobile sidebar, taking the menu's target with it. Long-press
        // openers arm _longPressClickPending; this capture listener (bound
        // before any dynamic click-away) eats exactly that one click. Any
        // later interaction starts with a touchstart, which disarms first,
        // so real taps are never swallowed.
        document.addEventListener('click', (ev) => {
            if (!this._longPressClickPending) return;
            this._longPressClickPending = false;
            ev.preventDefault();
            ev.stopImmediatePropagation();
        }, true);
        document.addEventListener('touchstart', () => {
            this._longPressClickPending = false;
        }, true);
        const dispatch = (ev) => {
            const target = ev.target;
            if (!target || typeof target.closest !== 'function') return;
            const el = target.closest('[data-act]');
            if (!el) return;
            const table = this._dataActTables()[ev.type];
            const name = el.getAttribute('data-act');
            const handler = table && Object.prototype.hasOwnProperty.call(table, name)
                ? table[name] : null;
            if (handler) handler(el, ev);
        };
        for (const type of ['click', 'change', 'input', 'dblclick', 'contextmenu', 'mousedown']) {
            document.addEventListener(type, dispatch);
        }
        // Chromium registers document-level touch listeners as passive by
        // default; delegated handlers may still call preventDefault (context
        // menus, long-press guards), so opt out explicitly.
        for (const type of ['touchstart', 'touchmove', 'touchend']) {
            document.addEventListener(type, dispatch, { passive: false });
        }
    }

    // Handlers for templates rendered by app.js itself (login/server-URL
    // views). Body.html's static markup is registered in _dataActBody.
    _dataActApp() {
        return {
            click: {
                'server-url-save': () => this._saveServerUrl(),
                'server-url-reset': () => this._resetServerUrl(),
                'retry-startup-auth': () => this._retryStartupAuth(),
                'login-submit': () => this.handleLogin(),
                'show-register': (el, ev) => { ev.preventDefault(); this.showRegisterForm(); },
                'totp-submit': () => this.handleTotpVerify(),
                'show-login': (el, ev) => { ev.preventDefault(); this.showLoginStep(); },
                'register-submit': () => this.handleRegister(),
                'show-server-config': (el, ev) => { ev.preventDefault(); this._showServerUrlConfig({ fromLogin: true }); },
                'server-url-help': (el, ev) => {
                    const bridge = window.__omtShellBridge;
                    if (!this._shellMode || !bridge || ev.defaultPrevented) return;
                    ev.preventDefault();
                    void bridge.openExternalUrl(window, this._shellInfo, { url: el.href });
                },
            },
        };
    }

    // Handlers for body.html's static markup (the page skeleton). Method
    // bodies live across the class files; only the mapping lives here.
    _dataActBody() {
        const paneSession = el => el.closest('[data-pane-session]')?.dataset.paneSession;
        const overlaySession = el => paneSession(el) || this.currentSessionId;
        const menuThen = (fn) => (el, ev) => { fn(el, ev); this.closeMenu(); };
        const navThen = (fn) => (el) => {
            const sid = this._navSessionId || this.currentSessionId;
            const isSubTerm = Boolean(this._navSubTerm);
            fn(el, sid, isSubTerm);
            this.closeNavDropdown();
        };
        return {
            click: {
                'unlock': () => this.handleUnlock(),
                'reset-identity': (el, ev) => { ev.preventDefault(); ev.stopPropagation(); this.resetIdentity(); },
                'goto-login': (el, ev) => {
                    ev.preventDefault(); ev.stopPropagation();
                    window.__omtReloadDiag?.navIntent('goto-login', '/login');
                    window.location = (this._deducedPrefix ? this._deducedPrefix() : '') + '/login';
                },
                'toggle-sidebar': () => this.toggleSidebar(),
                'reconnect-now': () => this.reconnectNow(),
                'reload-terminal-window': () => location.reload(),
                // Desktop shells host Files in the floating panel (shared app
                // instance, terminal stays interactive); everywhere else the
                // Files tab swaps the main pane as before. The panel/collapse/
                // close buttons route through their own data-act entries in
                // files_panel.js. shortcuts.js `switch_files` (Ctrl+Alt+F)
                // applies the same gate — keep the two entries in sync.
                'switch-view': (el) => {
                    const view = el.getAttribute('data-arg-view');
                    if (view === 'files' && this._filesPanelAvailable()) {
                        this.toggleFilesPanel();
                        return;
                    }
                    this.switchView(view);
                },
                'send-ctrl-key': (el) => this.sendCtrlKey(el.getAttribute('data-arg-key')),
                'toggle-freeze': () => this.toggleFreeze(),
                'toggle-menu': () => this.toggleMenu(),
                // Lives in the nav dropdown (#235) — close that, not the gear menu.
                'paste-file': navThen((_, sid, isSubTerm) => {
                    if (isSubTerm) {
                        this.pasteFileFromMenu(sid, { subTerm: true });
                        return;
                    }
                    this._activateNavTarget(sid);
                    this.pasteFileFromMenu();
                }),
                'new-terminal-window': menuThen(() => this.openNewTerminalWindow()),
                'open-split-view': menuThen(() => this._openSplitView()),
                'session-font': (el) => this._changeSessionFont(this._navSessionId || this.currentSessionId, Number(el.dataset.adjust)),
                'nav-session-colors': () => {
                    const sid = this._navSessionId || this.currentSessionId;
                    const anchor = this._navAnchor;
                    this.closeNavDropdown();
                    this.showSessionTerminalColors(sid, anchor);
                },
                'add-profile': menuThen(() => this._openProfileSetup()),
                'cancel-profile-login': () => this._cancelMobileProfileLogin(),
                'open-settings': menuThen(() => this.toggleSettings()),
                // Billing entry (gitea #10): once the paywall is muted with
                // "don't ask today", the settings Plan tab was the only
                // purchase path left, two levels deep. The gear menu item
                // opens Settings straight on the Plan tab (openSettingsTab
                // handles the closed/open + agent-return cases); hidden on
                // non-billing shells via _syncPlanTabVisibility.
                'open-plan-tab': menuThen(() => this.openSettingsTab('plan')),
                'open-admin-window': menuThen(() => this.openAdminWindow()),
                'cycle-theme': menuThen(() => this.cycleTheme()),
                'toggle-layout-mode': menuThen(() => this.toggleLayoutMode()),
                'start-remote-debug': menuThen(() => this.startRemoteDebug()),
                'open-version-modal': menuThen(() => this.openVersionModal()),
                'open-help': menuThen(() => this.openHelp()),
                'open-ephemeral-shell': menuThen(() => this.openEphemeralShell()),
                'open-debug-console': menuThen(() => window.__omtDebug?.toggle()),
                'logout': menuThen(() => this.doLogout()),
                'switch-tab': (el) => this.switchTab(el.getAttribute('data-arg-tab')),
                'add-account-direct-device': () => this.addAccountDirectDevice(),
                'add-local-direct-device': () => this.addLocalDirectDevice(),
                'open-new-session-dialog': () => this.openNewSessionDialog(),
                'open-new-page-session-dialog': () => this.openNewPageSessionDialog(),
                'create-page-group': () => this.createPageGroup?.(),
                'clear-page-search': () => {
                    const el = document.getElementById('pageSearchInput');
                    if (el) { el.value = ''; el.focus(); }
                    this.renderPageList?.();
                },
                'toggle-attached-only': () => this.toggleAttachedOnlySessions(),
                'toggle-recent-sessions': () => this.toggleRecentSessions(),
                'toggle-done-only': () => this.toggleSessionListFilter('done'),
                'toggle-pending-only': () => this.toggleSessionListFilter('pending'),
                'open-add-client': () => this.openAddClient(),
                'peer-connect-lan': (el) => this.peerConnectLan(el.dataset.argInstance),
                'peer-connect-paired': (el) => this.peerConnectPaired(el.dataset.argPubkey),
                'peer-send-text': (el) => this.peerSendText(el.getAttribute('data-arg-id')),
                'peer-send-file': (el) => this.peerSendFile(el.getAttribute('data-arg-id')),
                'peer-disconnect': (el) => this.peerDisconnect(el.getAttribute('data-arg-id')),
                'peer-unpair': (el) => this.peerUnpair(el.getAttribute('data-arg-pubkey')),
                'peer-copy-addr': (el) => this.peerCopyAddr(el.getAttribute('data-arg-addr')),
                'peer-retry-start': () => this.peerRetryStart(),
                'peer-go-online': () => this.peerToggleOnline(true),
                'peer-toggle-local': () => this.peerToggleLocal(),
                'peer-toggle-paired': () => this.peerTogglePaired(),
                'peer-open-connect': () => this.peerOpenConnectModal(),
                'peer-open-session': (el) => this.peerOpenSession(el.getAttribute('data-arg-id')),
                'peer-back-roster': () => this.peerBackToRoster(),
                'peer-close-session': (el) => this.peerCloseEndedSession(el.getAttribute('data-arg-id')),
                'peer-open-verify': (el) => this.peerOpenVerifyModal(el.getAttribute('data-arg-id')),
                'peer-dismiss-pair-banner': () => this.peerDismissPairBanner(),
                'peer-paired-menu': (el) => this.peerOpenPairedMenu(el.getAttribute('data-arg-pubkey'), el),
                'peer-session-menu': (el) => this.peerOpenSessionMenu(el.getAttribute('data-arg-id'), el),
                'peer-open-history': (el) => this.peerOpenHistory(el.dataset.argPubkey),
                'peer-toggle-auto-receive': (el) => this.peerToggleAutoReceive(el.dataset.argPubkey),
                'peer-connection-help': (el) => this.peerShowConnectionHelp(el),
                'peer-connect-modal-cancel': () => this.peerCancelConnectModal(),
                'peer-scan-qr': () => this.peerScanQr(),
                'peer-cancel-scan': () => this.peerCancelScan(),
                'peer-dismiss-error': () => this._setPeerError(),
                'peer-retry-text': (el) => this.peerRetryText(el.dataset.argId, el.dataset.argMsg),
                'peer-verify-modal-close': () => this.peerCloseVerifyModal(),
                'peer-copy-fp': (el) => this.peerCopyFingerprint(el.getAttribute('data-arg-fp')),
                'peer-copy-msg': (el) => this.peerCopyMessage(el.getAttribute('data-arg-id'), el.getAttribute('data-arg-msg')),
                'peer-clear-messages': (el) => this.peerClearMessages(el.getAttribute('data-arg-id')),
                'nav-scroll': navThen((el, sid, isSubTerm) => isSubTerm
                    ? this.scrollSubTerm(el.getAttribute('data-arg-where'), sid)
                    : this.scrollTerminal(el.getAttribute('data-arg-where'), sid)),
                'nav-refit': navThen((_, sid, isSubTerm) => isSubTerm
                    ? this.reassertSubTermSize(sid)
                    : this.refitTerminal(sid)),
                'nav-refresh-snapshot': navThen((_, sid, isSubTerm) => isSubTerm
                    ? this.refreshSubTermSnapshot(sid)
                    : this.refreshTerminalSnapshot(sid)),
                'nav-clear-screen': navThen((_, sid, isSubTerm) => isSubTerm
                    ? this.sendSubTermCtrlL(sid)
                    : this.sendCtrlL(sid)),
                'nav-freeze': navThen((_, sid, isSubTerm) => isSubTerm
                    ? this.toggleSubTermFreeze(sid)
                    : (this._navSessionId ? this._splitToggleFreeze(sid) : this.toggleFreeze())),
                'nav-export-acp-history': navThen((_, sid) => this.exportAcpHistory(sid)),
                'toggle-inputbox': () => {
                    if (this._navSubTerm) {
                        const sid = this._navSessionId || this.currentSessionId;
                        this.closeNavDropdown();
                        this.toggleSubTermInputbox(sid);
                        return;
                    }
                    this.toggleInputbox(this._navSessionId || this.currentSessionId);
                },
                'files-mkdir': (el) => this.fileMkdir(el.closest('.files-panel')),
                'files-new-file': (el) => this.fileNewFile(el.closest('.files-panel')),
                'files-upload-pick': () => this._filesElement('fileUploadInput')?.click(),
                'files-toggle-dotfiles': () => this.toggleFilesHideDotfiles(),
                'files-refresh': () => this.refreshFiles(),
                'file-editor-back': () => this.fileEditorBack(),
                'file-editor-toggle-view': () => this.fileEditorToggleView(),
                'file-editor-markdown': () => this.fileToggleMarkdown(),
                'file-editor-copy': () => this.fileCopyContent(false),
                'file-editor-copy-rich': () => this.fileCopyContent(true),
                'file-editor-toggle-wrap': () => this.fileEditorToggleWrap(),
                'file-editor-save': () => this.fileEditorSave(),
                'file-preview-reload': () => this.filePreviewReload(),
                'file-editor-download': () => this.fileEditorDownload(),
                'file-editor-show-info': () => this.fileEditorShowInfo(),
                'file-editor-rename': () => this.fileEditorRename(),
                'file-editor-delete': () => this.fileEditorDelete(),
                'output-watchdog-resume': el => this.resumeOutputWatchdog(paneSession(el)),
                'acp-install-create-session': () => { void this._createSessionFromCompletedInstall(); },
                'acp-install-cancel': () => { this._cancelActiveAcpInstallJob(); },
                'acp-install-retry': () => { this._retryAcpInstallJob(); },
                'acp-install-toggle-mirror': () => { this._toggleAcpInstallMirrorPicker(); },
                'acp-install-pick-mirror': (el) => { this._pickAcpInstallMirrorCandidate(el.getAttribute('data-arg-url') || ''); },
                'acp-install-apply-mirror': () => { this._applyAcpInstallMirrorAndRetry(); },
                'acp-install-edit': () => { void this._editAcpInstallCommand(); },
                'acp-install-recheck': () => { void this._recheckActiveAcpInstallJob(); },
                'acp-install-dismiss': () => { this._dismissActiveAcpInstallBar(); },
                'collapse-reconnect-overlay': () => this.collapseReconnectOverlay(),
                'close-overlay': el => this.closeOverlay(overlaySession(el)),
                'overlay-new-session': el => {
                    const sid = overlaySession(el);
                    const pane = this._splitView?.panes.get(sid);
                    this.closeOverlay(sid);
                    // A replacement keeps the pane's complete footprint.
                    const slot = pane && { col: pane.col, row: pane.row, width: pane.width, height: pane.height, replace: true };
                    void this.createSessionOnDeviceOf(sid, undefined, slot);
                },
                'retry-session-loading': () => this.retrySessionLoading(),
                'retry-e2e': el => this.retryE2E(overlaySession(el)),
                'open-e2e-identity-settings': () => this._openE2eIdentitySettings(),
                'expand-reconnect-overlay': () => this.expandReconnectOverlay(),
                'inputbox-send': () => this.sendInputbox(),
                'close-help': () => this.closeHelp(),
                'help-toggle-lang': () => this._helpToggleLanguage(),
                'help-toggle-theme': () => this._helpToggleTheme(),
                'toggle-settings': () => this.toggleSettings(),
                'settings-mobile-menu': (el, ev) => this.toggleSettingsMobileMenu(ev),
                'settings-tab': (el) => this.settingsTab(el.getAttribute('data-arg-tab'), el.getAttribute('data-arg-mobile') === '1'),
                'soft-key': (el) => this.sendSoftKey(el.getAttribute('data-arg-key')),
                'toggle-modifier': (el) => this.toggleModifier(el.getAttribute('data-arg-mod')),
                'toggle-snippet-panel': () => this.toggleSnippetPanel(),
                'toggle-clipboard-panel': () => this._kb?.toggleClipboardPanel(),
                'expand-soft-keyboard': () => this.expandKeyAction(),
                'collapse-soft-keyboard': () => this.collapseSoftKeyboard(),
                'toggle-settings-panel': () => this.toggleSettingsPanel(),
                'toggle-symbol-layer': () => this.toggleSymbolLayer(),
                'start-add-snippet': () => this.startAddSnippet(),
                'toggle-sort-mode': () => this.toggleSortMode(),
                // Attribute payloads stay printable: control characters use
                // symbolic names instead of JS string escapes.
                'insert-snippet-char': (el) => this.insertSnippetChar({ nl: '\n', tab: '\t', esc: '\x1b' }[el.getAttribute('data-arg-char')]),
                'save-snippet': () => this.saveSnippet(),
                'cancel-snippet-form': () => this.cancelSnippetForm(),
                // Modal overlays close only on direct backdrop clicks —
                // ev.target === el keeps inner-widget clicks inert, exactly
                // like the former `if(event.target===this)` inline guard.
                'close-new-session-dialog': (el, ev) => { if (ev.target === el) this.closeNewSessionDialog(); },
                'new-session-cancel': () => this.closeNewSessionDialog(),
                'new-session-create': (el) => this.createSession(el),
                'close-add-client': (el, ev) => { if (ev.target === el) this.closeAddClient(); },
                'switch-setup-method': (el) => this.switchSetupMethod(el.getAttribute('data-arg-method')),
                'switch-setup-tab': (el) => this.switchSetupOs(el.getAttribute('data-arg-tab')),
                'ssh-probe': () => this.sshProbe(),
                'ssh-run': () => this.sshRun(),
                'ssh-cancel': () => this.sshCancel(),
                'copy-install-cmd': (el) => this.copyInstallCmd(el.getAttribute('data-arg-id'), el),
                'toggle-install-cmd': (el) => this._toggleInstallCmdCollapse?.(el.getAttribute('data-arg-id')),
                'relogin-expired-account': (el) => this._handleExpiredAccountRelogin?.(el.getAttribute('data-arg-profile') || 'default'),
                'goto-devices-tab': () => this.switchSidebarTab?.('devices'),
                'setup-regenerate': () => this._setupRegenerate(),
                'setup-create-session': () => this._setupCreateSession(),
                'close-setup-success': () => this.closeSetupSuccess(),
                'close-setup-success-backdrop': (el, ev) => { if (ev.target === el) this.closeSetupSuccess(); },
                'add-client-close': () => this.closeAddClient(),
                'group-move': () => this.showGroupMoveMenu(),
                'group-move-pos': (el) => this._moveGroupToPosition(el.getAttribute('data-arg-pos')),
                'group-rename': () => this.renameGroup(),
                'group-delete': () => this.deleteGroup(),
            },
            change: {
                'files-upload-input': (el) => this.fileUploadFiles(el.files),
                'set-flick-gesture': (el) => this.setFlickGesture(el.checked),
                'toggle-ns-acp-install-mirror': (el) => this._toggleNewSessionAcpInstallMirror?.(Boolean(el.checked)),
                'render-new-session-connections': () => this.renderNewSessionConnections(),
            },
            input: {
                'render-device-list': () => this.renderDeviceList(),
                'render-session-list': () => this.renderSessionList(),
                'render-page-list': () => this.renderPageList?.(),
                'render-new-session-connections': () => this.renderNewSessionConnections(),
            },
        };
    }

    // Keep the session labels and the desktop title bridge in sync.
    setSessionLabel(text) {
        const s = text == null ? '' : String(text);
        for (const id of ['sessionLabel', 'sessionLabelMobile']) {
            const label = document.getElementById(id);
            if (!label) continue;
            const sid = this.currentSessionId || '';
            if (label.textContent !== s || label.dataset.sessionId !== sid) this._hideNormalSessionName?.();
            label.dataset.sessionId = sid;
            label.textContent = s;
            label.tabIndex = s ? 0 : -1;
        }
        const mirror = document.getElementById('menuSessionLabel');
        if (mirror) mirror.textContent = s || '—';
        if (!this._defaultDocumentTitle) {
            this._defaultDocumentTitle = document.title || 'Oh My Term';
        }
        document.title = this._splitView?.name || s || this._defaultDocumentTitle;
        this._syncMobileLandscapeHeader?.();
    }

    _sessionNameTooltip(anchor, text, host = document.body, actions = []) {
        const tooltip = document.createElement('div');
        tooltip.className = 'session-name-tooltip';
        if (actions.length) {
            tooltip.classList.add('interactive');
            tooltip.setAttribute('role', 'group');
            tooltip.setAttribute('aria-label', text);
            const name = document.createElement('span');
            name.textContent = text;
            tooltip.append(name);
            for (const [label, path, activate] of actions) {
                const button = document.createElement('button');
                button.type = 'button';
                button.title = label;
                button.setAttribute('aria-label', label);
                const icon = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
                icon.setAttribute('viewBox', '0 0 18 18');
                icon.setAttribute('width', '16');
                icon.setAttribute('height', '16');
                icon.setAttribute('aria-hidden', 'true');
                const shape = document.createElementNS(icon.namespaceURI, 'path');
                shape.setAttribute('d', path);
                icon.append(shape);
                button.append(icon);
                button.addEventListener('click', () => activate(button));
                tooltip.append(button);
            }
        } else {
            tooltip.setAttribute('role', 'tooltip');
            tooltip.textContent = text;
        }
        host.append(tooltip);
        const rect = anchor.getBoundingClientRect();
        const height = window.visualViewport?.height || window.innerHeight;
        const y = rect.bottom + 4 + tooltip.offsetHeight <= height - 8
            ? rect.bottom + 4 : rect.top - tooltip.offsetHeight - 4;
        tooltip.style.left = Math.max(8, Math.min(rect.left, window.innerWidth - tooltip.offsetWidth - 8)) + 'px';
        tooltip.style.top = Math.max(8, y) + 'px';
        return tooltip;
    }

    _hideNormalSessionName() {
        this._normalSessionNameEscape?.();
        this._normalSessionNameEscape = null;
        this._normalSessionNameTooltip?.remove();
        this._normalSessionNameTooltip = null;
        this._normalSessionNameAnchor?.setAttribute('aria-expanded', 'false');
        this._normalSessionNameAnchor = null;
    }

    _initNormalSessionLabel() {
        for (const label of document.querySelectorAll('.session-label-trigger')) {
            label.setAttribute('aria-expanded', 'false');
            const showPassive = () => {
                if (!this.currentSessionId || !label.textContent || this._normalSessionNameAnchor) return;
                this._hideNormalSessionName();
                this._normalSessionNameTooltip = this._sessionNameTooltip(label, label.textContent);
            };
            const hidePassive = () => {
                if (!this._normalSessionNameAnchor) this._hideNormalSessionName();
            };
            label.addEventListener('pointerenter', event => {
                if (event.pointerType === 'mouse') showPassive();
            });
            label.addEventListener('pointerleave', event => {
                if (event.pointerType === 'mouse') hidePassive();
            });
            label.addEventListener('pointerdown', event => {
                // Keep the terminal's native input connection during a
                // touch press. Preventing the later click is too late to
                // stop the synthesized mouse press from taking focus.
                if (event.pointerType === 'touch' && this.isNarrowViewport()
                    && document.activeElement?.classList.contains('xterm-helper-textarea')) {
                    event.preventDefault();
                }
            });
            label.addEventListener('focus', () => {
                if (label.matches(':focus-visible')) showPassive();
            });
            label.addEventListener('blur', hidePassive);
            label.addEventListener('click', event => {
                const sid = this.currentSessionId;
                if (!sid || !label.textContent) return;
                if (this._normalSessionNameAnchor === label) {
                    this._hideNormalSessionName();
                    return;
                }
                this._hideNormalSessionName();
                const dismiss = () => {
                    const restoreFocus = this._normalSessionNameTooltip?.contains(document.activeElement);
                    if (restoreFocus) label.focus();
                    this._hideNormalSessionName();
                };
                this._normalSessionNameAnchor = label;
                label.setAttribute('aria-expanded', 'true');
                const tooltip = this._normalSessionNameTooltip = this._sessionNameTooltip(label, label.textContent, document.body, [
                    [this.t('session_name_actions'), 'M4 9h.1m4.9 0h.1m4.9 0h.1', button => {
                        const rect = button.getBoundingClientRect();
                        dismiss();
                        if (sid === this.currentSessionId) this.showContextMenu(sid, rect.left, rect.bottom, label);
                    }],
                    [this.t('close'), 'm5 5 8 8m0-8-8 8', dismiss],
                ]);
                this._normalSessionNameEscape = this._registerPopupEscape(tooltip, dismiss);
                if (event.detail === 0) tooltip.querySelector('button').focus();
            });
            label.addEventListener('contextmenu', event => {
                if (!this.currentSessionId) return;
                event.preventDefault();
                this._hideNormalSessionName();
                const rect = label.getBoundingClientRect();
                this.showContextMenu(this.currentSessionId, event.clientX || rect.left, event.clientY || rect.bottom, label);
            });
            label.addEventListener('touchstart', event => {
                if (!this.currentSessionId) return;
                if (!this._normalSessionNameAnchor) this._hideNormalSessionName();
                this._startLongPress(event, this.currentSessionId, label);
            });
            for (const type of ['touchmove', 'touchend', 'touchcancel']) {
                label.addEventListener(type, () => this._cancelLongPress());
            }
        }
        document.addEventListener('pointerdown', event => {
            const anchor = this._normalSessionNameAnchor;
            if (anchor && !anchor.contains(event.target) && !this._normalSessionNameTooltip?.contains(event.target)) {
                this._hideNormalSessionName();
            }
        });
    }

    _dbg(msg) {
        if (!this._debug) return;
        console.log('[OMT]', msg);
        this._dbgLog = (this._dbgLog || '') + msg + '\n';
        let el = document.getElementById('_dbg');
        if (!el) { el = document.createElement('div'); el.id = '_dbg'; el.style.cssText = 'position:fixed;top:0;left:0;right:0;z-index:99999;background:var(--omt-surface-raised);color:var(--omt-danger);font-size:14px;padding:8px;font-family:monospace;white-space:pre-wrap'; document.body.prepend(el); }
        el.textContent = this._dbgLog;
    }

    _applyI18n(root) {
        try { this._i18n?.apply(root || document); } catch (e) {}
        this.applyTheme?.();
    }

    _installChromeContextMenuGuards() {
        if (this._chromeContextMenuGuardsInstalled) return;
        document.addEventListener('contextmenu', (event) => {
            const target = event.target;
            if (!(target instanceof Element)) return;
            if (!target.closest('button, .header-btn, .view-tab, .setup-tab')) return;
            event.preventDefault();
        });
        this._chromeContextMenuGuardsInstalled = true;
    }

    _initCdpApi() {
        const self = this;
        const cdp = {
            pending: null,
            _modalQueue: [],
            _modalWaiters: [],
            respond(value) {
                if (!cdp.pending) return;
                if (cdp.pending.type === 'confirm' && typeof value !== 'boolean') {
                    console.warn('__omt_cdp.respond: expected boolean for confirm modal, got', typeof value);
                }
                if (cdp.pending.type === 'prompt' && value !== null && typeof value !== 'string') {
                    console.warn('__omt_cdp.respond: expected string|null for prompt modal, got', typeof value);
                }
                if (cdp._dismiss) {
                    cdp._dismiss(value);
                }
            },
            waitForModal(timeoutMs = 5000) {
                if (cdp.pending) return Promise.resolve(cdp.pending);
                return new Promise((resolve, reject) => {
                    const timer = setTimeout(() => {
                        const idx = cdp._modalWaiters.indexOf(waiter);
                        if (idx >= 0) cdp._modalWaiters.splice(idx, 1);
                        reject(new Error('timeout'));
                    }, timeoutMs);
                    const waiter = { resolve, timer };
                    cdp._modalWaiters.push(waiter);
                });
            },
            history: [],
            events: [],
            _eventWaiters: [],
            waitForEvent(name, timeoutMs = 5000) {
                return new Promise((resolve, reject) => {
                    const timer = setTimeout(() => {
                        const idx = cdp._eventWaiters.indexOf(waiter);
                        if (idx >= 0) cdp._eventWaiters.splice(idx, 1);
                        reject(new Error('timeout'));
                    }, timeoutMs);
                    const waiter = { name, resolve, timer };
                    cdp._eventWaiters.push(waiter);
                });
            },
            state() {
                const sid = self.currentSessionId;
                const entry = sid && self.terminals[sid];
                const ws = entry && entry.ws;
                return {
                    activeTab: self._activeTab,
                    currentSessionId: sid,
                    sessions: (self.sessions || []).map(s => ({
                        id: s.id,
                        name: s.name,
                        status: s.status,
                        hasTerminal: !!self.terminals[s.id],
                    })),
                    wsConnected: !!(ws && ws.readyState === 1),
                    ready: self._ready,
                };
            },
        };
        window.__omt_cdp = cdp;
    }

    _emitCdpEvent(name, data = {}) {
        const cdp = window.__omt_cdp;
        if (!cdp) return;
        const entry = { name, data, timestamp: Date.now() };
        cdp.events.push(entry);
        if (cdp.events.length > 1000) {
            cdp.events.splice(0, cdp.events.length - 1000);
        }
        const remaining = [];
        for (const waiter of cdp._eventWaiters) {
            if (waiter.name === name) {
                clearTimeout(waiter.timer);
                waiter.resolve(data);
            } else {
                remaining.push(waiter);
            }
        }
        cdp._eventWaiters = remaining;
    }

    // Runtime prefix detection: when the HTML is served from
    // /omt-prod/ui/terminal.abc.html, the prefix is /omt-prod.
    // When served from /terminal.html (no prefix), returns ''.
    // Cached on first call. Tauri mode uses explicit _serverUrl instead.
    _deducedPrefix() {
        if (this._cachedPrefix !== undefined) return this._cachedPrefix;
        const segments = window.location.pathname.split('/').filter(Boolean);
        // First segment is a prefix if it has no '.' (distinguishes paths like
        // "/omt" from file names like "terminal.html"). Walk segments until we
        // hit one containing '.' or run out — everything before is the prefix.
        const prefixParts = [];
        for (const seg of segments) {
            if (seg.includes('.')) break;
            prefixParts.push(seg);
        }
        // Drop a trailing "ui" segment if present (our layout is
        // "/<prefix>/ui/<file>" — the prefix does not include "ui").
        if (prefixParts.length > 0 && prefixParts[prefixParts.length - 1] === 'ui') {
            prefixParts.pop();
        }
        this._cachedPrefix = prefixParts.length ? '/' + prefixParts.join('/') : '';
        return this._cachedPrefix;
    }


    // __TEST_EXPORT_BEGIN _warnLegacyKnownHosts
    _warnLegacyKnownHosts() {
        let hosts;
        try {
            hosts = JSON.parse(localStorage.getItem('omt_known_hosts') || '{}');
        } catch { return 0; }
        const stale = Object.entries(hosts || {})
            .filter(([, v]) => !v || !v.pubkey_raw_b64)
            .map(([k]) => k);
        if (stale.length === 0) return 0;
        const msg = `${stale.length} trusted device(s) need re-pairing after the `
                  + `zero-trust upgrade (#54). Open Trusted User Devices to refresh.`;
        if (typeof this._showBanner === 'function') this._showBanner(msg, 'warning');
        else if (typeof console !== 'undefined') console.warn('OMT:', msg);
        return stale.length;
    }
    // __TEST_EXPORT_END _warnLegacyKnownHosts

    // Build a full URL for API calls (adds server URL prefix in Tauri mode,
    // or derives the path prefix from the current location in browser mode).
    _url(path) {
        if (this._serverUrl) return this._serverUrl + path;
        return this._deducedPrefix() + path;
    }

    // Build a WebSocket URL for the given path. `nodeId` (multi-node #197
    // §3) inserts the /n<id>/ segment between the deployment prefix and the
    // path — the segment is derived per connection from server responses
    // and NEVER persisted.
    _wsUrl(path, nodeId) {
        const seg = nodeId ? `/n${nodeId}` : '';
        if (this._serverUrl) {
            const url = new URL(this._serverUrl);
            const proto = url.protocol === 'https:' ? 'wss:' : 'ws:';
            const basePath = url.pathname.replace(/\/$/, '');
            return `${proto}//${url.host}${basePath}${seg}${path}`;
        }
        const proto = location.protocol === 'https:' ? 'wss:' : 'ws:';
        return `${proto}//${location.host}${this._deducedPrefix()}${seg}${path}`;
    }

    _usesNativeJwtAuth() {
        if (this._isTauri || this._serverUrl || (this._hasTauriHost && this._localAssets)) return true;
        try {
            return !!this._jwtToken
                && sessionStorage.getItem('omt_oauth_jwt_token') === this._jwtToken;
        } catch (_) {
            return false;
        }
    }

    // WebSocket subprotocols for auth. Desktop/mobile Tauri cannot set
    // Authorization headers on a native WebSocket, so JWT travels as a
    // Sec-WebSocket-Protocol subprotocol instead of a query param.
    _wsProtocols() {
        if (this._usesNativeJwtAuth() && this._jwtToken) {
            // Issue #182: the leading "omt" sentinel lets a newer omts settle
            // the handshake on it instead of echoing the JWT back in the 101
            // response headers. omts-side JWT extraction is prefix-based
            // (finds jwt-bearer. wherever it sits), so the position is safe
            // against old servers too, and they echo the first offered
            // protocol ("omt") — no credential in the response either.
            return ['omt', 'jwt-bearer.' + this._jwtToken];
        }
        return undefined;
    }

    _isLocalShellOrigin() {
        try {
            const loc = globalThis.location;
            if (!loc) return false;
            if (loc.protocol === 'tauri:' || loc.protocol === 'file:') return true;
            return /^https?:\/\/tauri\.localhost(?::\d+)?$/i.test(String(loc.origin || ''));
        } catch (_) {
            return false;
        }
    }

    _hasPrimaryAccount() {
        if (this._shellInfo?.profile?.direct) return false;
        if (this._workspacePrimaryUnavailable) return false;
        if (this._isLocalShellOrigin()) {
            const probe = typeof this._url === 'function' ? this._url('/api/v1/user/profile') : (this._serverUrl || '');
            if (!/^https?:\/\//i.test(String(probe || ''))) return false;
        }
        return true;
    }

    async _fetch(path, opts = {}) {
        if (this._shellInfo?.profile?.direct) return new Response(null, { status: 404 });
        const url = this._url(path);
        if (this._isLocalShellOrigin() && !/^https?:\/\//i.test(url)) {
            return new Response(
                JSON.stringify({ error: this.t?.('profile_sign_in_required') || 'Not signed in to a primary server' }),
                { status: 503, headers: { 'Content-Type': 'application/json' } }
            );
        }
        const token = this._jwtToken;
        const account = this._identityAccountCtxGen;
        const request = { ...opts };
        if (token && this._usesNativeJwtAuth()) {
            request.headers = new Headers(opts.headers);
            request.headers.set('Authorization', 'Bearer ' + token);
            // Even a same-origin redirect can move to another profile's mount.
            request.redirect ??= 'error';
        }
        if (!this._isTauri) request.credentials ??= 'same-origin';
        const res = await fetch(url, request);
        if (res.status !== 421 || opts.__omtNodeRetry) return res;
        let nodeId;
        try {
            nodeId = Number((await res.clone().json())?.node_id);
        } catch (_) { return res; }
        if (!Number.isSafeInteger(nodeId) || nodeId <= 0 || opts.signal?.aborted
            || account !== this._identityAccountCtxGen || token !== this._jwtToken || url !== this._url(path)) {
            return res;
        }
        return this._fetch(`/n${nodeId}${path}`, { ...opts, __omtNodeRetry: true });
    }

    _rememberServerRoot(url) {
        const stored = (localStorage.getItem('omt_server_url') || '').replace(/\/+$/, '');
        if (this._mobileProfileDraft || stored !== url || (this._serverUrl && this._serverUrl !== url)) {
            this._jwtToken = null;
        }
        if (!this._mobileProfileDraft) {
            if (stored !== url) {
                localStorage.removeItem('omt_jwt_token');
                sessionStorage.removeItem('omt_oauth_jwt_token');
            }
            localStorage.setItem('omt_server_url', url);
        }
        const serverChanged = this._serverUrl !== url;
        this._serverUrl = url;
        if (serverChanged) this._invalidatePrimarySessionMetadata?.();
    }

    _persistPrimaryToken(token) {
        if (this._mobileProfileDraft) return;
        // A different tab may already have switched this browser to another server.
        const stored = (localStorage.getItem('omt_server_url') || '').replace(/\/+$/, '');
        if (stored && stored !== this._serverUrl) return;
        localStorage.setItem('omt_jwt_token', token);
    }

    _storeToken(data) {
        if (this._usesNativeJwtAuth() && data?.token) {
            this._jwtToken = data.token;
            this._persistPrimaryToken(data.token);
        }
    }

    // ws getter/setter: delegates to the current session's WS connection.
    // This keeps all existing this.ws references working transparently.
    get ws() {
        const entry = this.currentSessionId && this.terminals[this.currentSessionId];
        return entry ? entry.ws : null;
    }
    set ws(val) {
        const entry = this.currentSessionId && this.terminals[this.currentSessionId];
        if (entry) entry.ws = val;
    }

    // Spec §13 / #12: mobile soft keyboard is only useful when the user is
    // actually looking at the terminal. Any other view (login, server-url
    // config, settings) hides it. Single source of truth so scattered
    // show/hide sites in older code collapse to one call.
    _updateSoftKeyboardVisibility() {
        const softKb = document.getElementById('softKeyboard');
        if (!softKb) return;
        const terminalView = document.getElementById('terminalView');
        const settingsView = document.getElementById('settingsView');
        const loginView    = document.getElementById('loginView');
        const terminalVisible = terminalView && terminalView.style.display !== 'none';
        const settingsOpen    = settingsView && settingsView.style.display !== 'none';
        const loginShown      = loginView    && loginView.style.display    !== 'none';
        const shellBridge = window.__omtShellBridge || null;
        const softKeyboardCapable = shellBridge && typeof shellBridge.softKeyboardCapable === 'function'
            ? shellBridge.softKeyboardCapable(window, this._shellInfo)
            : !this._hasTauriHost;
        // Auto-show can be switched off in Settings → Terminal (tablets with a
        // physical keyboard are the audience; phones have no other input
        // surface). Anything but the stored '0' keeps the default: auto-show.
        let autoShow = true;
        try { autoShow = localStorage.getItem('omt_soft_kb_auto') !== '0'; } catch (_) {}
        const ephemeralOpen = Boolean(this._ephemeralShell?.isOpen?.());
        const activeIsAcp = !ephemeralOpen && !this._splitView && !!(this.currentSessionId && this.terminals?.[this.currentSessionId]?.isAcp) && !this._subTermPanelOpen;
        const activeIsPage = !ephemeralOpen && !this._splitView && !!(this.currentSessionId && (this.terminals?.[this.currentSessionId]?.isPage || this._isPageSession?.(this.currentSessionId)));
        const show = this.isMobile && autoShow && softKeyboardCapable && (ephemeralOpen || (terminalVisible && !settingsOpen && !loginShown && !activeIsAcp && !activeIsPage));
        const wasShown = softKb.style.display === 'block';
        softKb.style.display = show ? 'block' : 'none';
        // 整板隐藏(切 view/登录/设置)时按键 touch 流一并被吞 — 清掉 hold,
        // 防止泄漏的 repeat 把 \r 打进此后切回的 session。
        if (!show && wasShown) this.cancelKeyboardHolds?.();
        // Restore the keyboard before opening or refocusing a session.
        this._syncNormalFloatingKeyboard?.(show);
        if (show !== wasShown && !this._splitView) this._syncAllInputModes?.();
        this._splitSyncKeyboardMode?.();
        this._syncTerminalAreaGeometry();
        this._syncMobileLandscapeHeader();
    }

    _syncTerminalAreaGeometry() {
        const root = document.documentElement;
        const terminalArea = document.getElementById('terminalArea');
        if (!root || !terminalArea) return;
        const rect = terminalArea.getBoundingClientRect();
        const left = Math.max(0, Math.round(rect.left));
        const width = Math.max(0, Math.round(rect.width));
        if (width <= 0) return;
        root.style.setProperty('--omt-terminal-area-left', left + 'px');
        root.style.setProperty('--omt-terminal-area-width', width + 'px');
    }

    _syncMobileLandscapeHeader() {
        this._syncNormalWorkspaceTabs?.();
        const landscapeMobile = this.isMobile && window.innerWidth > window.innerHeight;
        const hasSession = !!this.currentSessionId;
        const headerControls = document.getElementById('headerControls');
        if (headerControls) headerControls.style.display = 'flex';
        const sessionLabel = document.getElementById('sessionLabel');
        if (sessionLabel) sessionLabel.style.display = landscapeMobile ? 'none' : '';
        const sessionLabelMobile = document.getElementById('sessionLabelMobile');
        if (sessionLabelMobile) sessionLabelMobile.style.display = landscapeMobile ? 'inline-block' : '';
        const desktopChordShortcuts = document.getElementById('desktopChordShortcuts');
        const nativeDesktopShortcuts = !!(
            this._shellInfo
            && this._shellInfo.desktop_shell === true
            && this._shellInfo.native_shortcut_bridge === true
        );
        if (desktopChordShortcuts) {
            desktopChordShortcuts.style.display = (this.isMobile || nativeDesktopShortcuts) ? 'none' : 'flex';
        }
        const freezeBtn = document.getElementById('freezeBtn');
        const isAcp = !!this._isAcpSession?.(this.currentSessionId);
        const isPage = !!(this.currentSessionId && (this.terminals?.[this.currentSessionId]?.isPage || this._isPageSession?.(this.currentSessionId)));
        if (freezeBtn) {
            freezeBtn.disabled = !hasSession || isPage;
            freezeBtn.hidden = isAcp || isPage;
        }
        const navBtn = document.getElementById('desktopNavBtn');
        if (navBtn) {
            navBtn.disabled = !hasSession || isPage;
            navBtn.hidden = isPage;
        }
        const terminalTab = document.getElementById('viewTabTerminal');
        const subTermTab = document.getElementById('viewTabSubTerm');
        const filesTab = document.getElementById('viewTabFiles');
        const pageFilesOpen = document.getElementById('filesView')?.style.display === 'flex';
        const narrow = this.isNarrowViewport();
        if (subTermTab) {
            const subOpen = Boolean(this._subTermPanelOpen && this._activeSubTermSessionId === this.currentSessionId);
            subTermTab.hidden = !isAcp || isPage || (narrow && pageFilesOpen);
            subTermTab.setAttribute('aria-pressed', String(subOpen));
            subTermTab.classList.toggle('active', subOpen);
        }
        if (terminalTab) {
            terminalTab.hidden = isPage || (!pageFilesOpen && (narrow || !!this._filesPanelAvailable?.()));
            const termIcon = terminalTab.querySelector('.view-tab-icon-term');
            const agentIcon = terminalTab.querySelector('.view-tab-icon-agent');
            const tabLabel = terminalTab.querySelector('.view-tab-label');
            if (termIcon) termIcon.hidden = isAcp;
            if (agentIcon) agentIcon.hidden = !isAcp;
            const labelKey = isAcp ? 'acp_view_tab_label' : 'terminal';
            const labelText = typeof this.t === 'function' ? this.t(labelKey) : (isAcp ? 'Agent' : 'Terminal');
            if (tabLabel) tabLabel.textContent = labelText;
            terminalTab.title = labelText;
            terminalTab.setAttribute('aria-label', labelText);
        }
        if (filesTab) filesTab.hidden = isPage || (narrow && pageFilesOpen);
        if (pageFilesOpen) this._updateFilesNavBack?.();
        this._clampSessionLabelMobile?.();
    }

    exportAcpHistory(sessionId = this.currentSessionId) {
        const entry = sessionId && this.terminals?.[sessionId];
        if (!entry?.acpView?.exportHistoryArchive) return;
        void entry.acpView.exportHistoryArchive();
    }

    // Keep the header gear on-screen on narrow screens: clamp the mobile
    // session label to the space actually left of the right header group
    // (view tabs + gear menu). A static vw cap alone can still overflow,
    // because the left chrome (sidebar toggle, conn dot, reconnect button)
    // and the tab strip each take a fixed bite — so measure dynamically.
    _clampSessionLabelMobile() {
        const label = document.getElementById('sessionLabelMobile');
        const header = document.getElementById('header');
        if (!label || !header) return;
        if (getComputedStyle(label).display === 'none') return;
        const right = header.lastElementChild;
        if (!right) return;
        // Collapse the label first so the right group reports its natural
        // (un-shifted) position, then grant the label everything to its left.
        label.style.maxWidth = '0px';
        const labelLeft = label.getBoundingClientRect().left;
        const rightLeft = right.getBoundingClientRect().left;
        const avail = Math.floor(rightLeft - labelLeft - 8); // header gap
        label.style.maxWidth = Math.max(48, avail) + 'px';
    }

    _refreshShellRuntimeState() {
        const shellBridge = window.__omtShellBridge || null;
        this._shellInfo = shellBridge && typeof shellBridge.readShellInfo === 'function'
            ? shellBridge.readShellInfo(window)
            : null;
        // gitea #10: the billing listener must exist from the FIRST
        // shell-info refresh (init + the late-injection re-check) — it
        // used to install only when the plan page rendered, so a purchase
        // straight from the paywall modal left the entitlement event with
        // no listener and the quota-blocked session stayed parked. The
        // chained fetch backfills the tier for quota checks that run
        // before any event lands; both steps stay non-blocking.
        if (this._shellInfo && typeof this._ensureBillingListener === 'function') {
            void this._ensureBillingListener().then((subscribed) => {
                if (subscribed && typeof this._refreshBillingEntitlement === 'function') {
                    return this._refreshBillingEntitlement();
                }
            }).catch(() => { /* a later refresh call retries the install */ });
        }
        if (this._shellInfo && this._shellInfo.mobile_shell === true
            && (this._shellInfo.platform === 'android' || this._shellInfo.platform === 'ios')) {
            // Scopes the custom terminal-selection CSS (selection-handle
            // suppression on the helper textarea etc.) to the mobile shells:
            // omtn-android AND omtn-ios. Lives here (not the constructor)
            // because __OMT_SHELL__ arrives after the constructor on cold
            // start — this refresh runs at init before login/onboarding logic
            // and again whenever shell state is re-checked.
            document.body.classList.add('android-shell');
        }
        this._hasTauriHost = shellBridge && typeof shellBridge.detectTauriHost === 'function'
            ? shellBridge.detectTauriHost(window)
            : (!!(window.__TAURI_INTERNALS__ || window.__TAURI__)
                || location.hostname === 'tauri.localhost'
                || location.protocol === 'tauri:');
        this._shellMode = shellBridge && typeof shellBridge.isShellMode === 'function'
            ? shellBridge.isShellMode(this._shellInfo)
            : false;
        this._localAssets = !!(this._shellInfo && this._shellInfo.local_assets === true);
        this._hostInvoke = shellBridge && typeof shellBridge.invokeCommand === 'function'
            ? shellBridge.invokeCommand(window)
            : ((window.__TAURI__ && window.__TAURI__.core && typeof window.__TAURI__.core.invoke === 'function')
                ? window.__TAURI__.core.invoke.bind(window.__TAURI__.core)
                : null);
        this._nativeIdentityBridge = shellBridge && typeof shellBridge.nativeIdentityBridgeAvailable === 'function'
            ? shellBridge.nativeIdentityBridgeAvailable(window, this._shellInfo)
            : false;
        this._isTauri = this._hasTauriHost && !this._shellMode;
        if (this._shellInfo?.peer_transfer === true) {
            this._initPeersTab?.();
        }
        if (this._disposeWindowTitleSync) {
            try { this._disposeWindowTitleSync(); } catch (_) {}
            this._disposeWindowTitleSync = null;
        }
        this._disposeWindowTitleSync = shellBridge && typeof shellBridge.installWindowTitleSync === 'function'
            ? shellBridge.installWindowTitleSync(window, this._shellInfo)
            : null;
        // omtn-desktop's init script checks this synchronous handler on
        // macOS Cmd+R: when present it hands the reload to the page, which
        // confirms the page-state loss first instead of hard-reloading.
        // Defined HERE (not the constructor) because __OMT_SHELL__ can be
        // injected after the constructor on cold start — this refresh runs at
        // init and on every shell-state re-check; the assignment is
        // idempotent. Shell mode only — in a browser Cmd+R is the browser's
        // own. Old omtn builds see no handler and reload directly.
        if (this._shellMode) {
            window.__omtHandleShellReload = () => {
                void this._reloadAppPage();
                return true;
            };
        }
        // omtn desktop shells: suppress the WebView's native context menu on
        // bare page areas — its Reload row sits right where users click and
        // hard-reloads away session state. omta's own menus (terminal
        // selection, Files context menu) are unaffected: they listen for
        // contextmenu themselves and preventDefault either way. Plain
        // browsers keep their native menu.
        if (this._shellMode && this._shellInfo?.desktop_shell === true
            && !this._nativeCtxMenuSuppressed) {
            this._nativeCtxMenuSuppressed = true;
            document.addEventListener('contextmenu', (e) => e.preventDefault());
        }
        // __OMT_SHELL__ can arrive after init on cold start — the iOS IME
        // viewport bridge is platform-gated on that info, so re-arm it here
        // (idempotent) whenever shell state refreshes.
        this._installIosImeViewportBridge();
        this._installModalKeyboardAvoidance();
        this._installViewportScrollGuard();
        this.installIosTrackpadInput();
    }

    _showStartupLoading(copyKey = 'loading') {
        const loadingView = document.getElementById('loadingView');
        if (!loadingView) return;
        const copy = document.getElementById('startupLoadingCopy');
        if (copy) {
            copy.dataset.i18n = copyKey;
            copy.textContent = this.t(copyKey);
        }
        const unavailable = copyKey === 'startup_auth_unavailable';
        const spinner = document.getElementById('startupLoadingSpinner');
        const retry = document.getElementById('startupAuthRetryBtn');
        if (spinner) spinner.hidden = unavailable;
        if (retry) retry.hidden = !unavailable;
        loadingView.style.display = 'flex';
        this._startupLoadingActive = true;
        if (unavailable) retry?.focus();
    }

    _hideStartupLoading() {
        const loadingView = document.getElementById('loadingView');
        if (!loadingView) return;
        loadingView.style.display = 'none';
        this._startupLoadingActive = false;
    }

    _applyAndroidInsets(payload) {
        if (!payload || typeof payload !== 'object') return;
        if (this._kb?.syncLibraryEditorViewport?.(payload)) return;
        this._androidInsetsApply(payload, false);
    }

    _androidInsetsApply(payload, forceResize) {
        const root = document.documentElement;
        if (!root) return;
        const safeTop = Number(payload.safeTop) || 0;
        const safeLeft = Number(payload.safeLeft) || 0;
        const safeRight = Number(payload.safeRight) || 0;
        const safeBottom = Number(payload.safeBottom) || 0;
        const imeBottom = Number(payload.imeBottom) || 0;
        const imeVisible = !!payload.imeVisible;
        // A declined lift stays in resize mode until the keyboard closes.
        if (!imeVisible) this._imePanDeclinedIme = false;
        const panMode = !forceResize && !this._imePanDeclinedIme && !!this._imePanLiftEnabled?.();
        const vvH = (window.visualViewport && Math.round(window.visualViewport.height)) || window.innerHeight;
        const appEl = document.getElementById('app');
        // Holding the pre-keyboard height prevents xterm and the remote PTY from reflowing.
        if (appEl && this._shellInfo?.platform === 'android') {
            appEl.style.height = (panMode ? window.innerHeight : vvH) + 'px';
        }
        // Android can report zero safe-area padding as soon as the IME opens.
        const keyboardEl = document.getElementById('softKeyboard');
        const hiddenKeyboardViewport = this._imeHiddenKeyboardViewport;
        if (!imeVisible && keyboardEl && vvH >= window.innerHeight
            && (!hiddenKeyboardViewport || hiddenKeyboardViewport.width !== window.innerWidth
                || hiddenKeyboardViewport.safeBottom !== safeBottom)) {
            // Read the ordinary hidden-IME style, before reinstating pan mode.
            document.body.classList.remove('ime-pan-lift');
            root.dataset.omtImeVisible = '0';
            root.style.setProperty('--omt-ime-hidden-keyboard-padding',
                getComputedStyle(keyboardEl).paddingBottom);
            this._imeHiddenKeyboardViewport = { width: window.innerWidth, safeBottom };
        }
        let terminalBottomGap = Number(payload.terminalBottomGap) || 0;
        if (!imeVisible) {
            this._imeHiddenGap = terminalBottomGap;
            const termEl = document.getElementById('terminalArea');
            if (termEl) this._imeHiddenTermH = Math.round(termEl.getBoundingClientRect().height);
        }
        if (panMode) {
            terminalBottomGap = imeVisible ? (this._imeHiddenGap ?? (payload.isLandscape ? 0 : safeBottom)) : terminalBottomGap;
        } else if (imeVisible && imeBottom > 0) {
            // WebKit can shrink visualViewport while the app keeps its full height.
            const layoutH = Math.round(appEl?.getBoundingClientRect().height || 0)
                || Math.min(window.innerHeight, vvH);
            const vvDeficit = Math.max(0, window.innerHeight - layoutH);
            // The Android IME inset already includes the system bar. A
            // WebView whose viewport ends at the IME needs zero extra room.
            const minimumGap = this._shellInfo?.platform === 'android' ? 0 : safeBottom;
            terminalBottomGap = Math.max(minimumGap, imeBottom - vvDeficit);
        }
        // Leave unspecified iOS edges bound to CSS env() so they follow rotation.
        if (payload.safeTop !== undefined) root.style.setProperty('--omt-safe-top', safeTop + 'px');
        if (payload.safeLeft !== undefined) root.style.setProperty('--omt-safe-left', safeLeft + 'px');
        if (payload.safeRight !== undefined) root.style.setProperty('--omt-safe-right', safeRight + 'px');
        if (payload.safeBottom !== undefined) root.style.setProperty('--omt-safe-bottom', safeBottom + 'px');
        root.style.setProperty('--omt-ime-bottom', imeBottom + 'px');
        this._splitViewportListener?.();
        root.style.setProperty('--omt-terminal-bottom-gap', terminalBottomGap + 'px');
        root.dataset.omtImeVisible = imeVisible ? '1' : '0';
        root.dataset.omtLandscape = payload.isLandscape ? '1' : '0';
        root.dataset.omtImmersiveLandscape = payload.immersiveLandscape ? '1' : '0';
        document.body.classList.toggle('ime-pan-lift', panMode);
        const dockedFloatingKeyboard = this._syncFloatingKeyboardIme?.(imeVisible);
        // The shell forces zero bottom padding in immersive landscape.
        if (appEl) {
            if (!panMode && imeVisible && imeBottom > 0 && terminalBottomGap > 0) {
                appEl.style.setProperty('padding-bottom', terminalBottomGap + 'px', 'important');
            } else {
                appEl.style.removeProperty('padding-bottom');
            }
        }
        // Read after removing the previous resize padding. Rects include any active translation.
        {
            // The shortcut bar is a sibling of #mainArea. In landscape it
            // is fixed, so its displacement must be measured independently.
            const keyboardRect = this._floatingKeyboard && !dockedFloatingKeyboard
                ? null : keyboardEl?.getBoundingClientRect();
            const keyboardH = keyboardRect?.height || 0;
            // The preserved safe-area padding lies underneath the system
            // keyboard. Align the visible key rows, keeping the layout box.
            const keyboardHiddenPad = panMode && imeVisible && keyboardEl
                ? Math.max(0, (parseFloat(getComputedStyle(keyboardEl).paddingBottom) || 0) - 2) : 0;
            const keyboardTop = window.innerHeight - imeBottom;
            const keyboardLiftNow = panMode && imeVisible
                ? parseFloat(root.style.getPropertyValue('--omt-ime-keyboard-lift')) || 0 : 0;
            const toolbarRect = document.querySelector('body.omt-toolbar-bottom:not(.omt-split-active) #header')
                ?.getBoundingClientRect();
            const pinnedToIme = dockedFloatingKeyboard && panMode;
            const chromeBottom = keyboardH && !pinnedToIme
                ? keyboardRect.bottom - keyboardHiddenPad : toolbarRect?.bottom;
            const chromeTarget = pinnedToIme ? keyboardTop - keyboardH : keyboardTop;
            root.style.setProperty('--omt-ime-keyboard-lift', imeVisible && chromeBottom != null
                ? Math.max(0, Math.round(chromeBottom + keyboardLiftNow - chromeTarget)) + 'px' : '0px');
            const termEl = document.getElementById('terminalArea');
            const rect = termEl ? termEl.getBoundingClientRect() : null;
            const rectH = rect ? Math.round(rect.height) : 0;
            if (rect && rectH > 0) {
                const liftNow = this._imePanLiftOffset?.() || 0;
                const unliftedBottom = Math.round(rect.top) + liftNow + rectH;
                const terminalBottom = keyboardTop - (imeVisible ? keyboardH - keyboardHiddenPad + (toolbarRect?.height || 0) : 0);
                root.style.setProperty('--omt-ime-lift', Math.max(0, unliftedBottom - Math.round(terminalBottom)) + 'px');
            } else {
                // Detached DOM (jsdom): fall back to the IME-hidden cache
                // with the legacy overflow formula.
                const panTermH = this._imeHiddenTermH || 0;
                const panVisH = Math.max(0, window.innerHeight - imeBottom);
                root.style.setProperty('--omt-ime-lift', Math.max(0, Math.round(panTermH - panVisH)) + 'px');
            }
        }
        // A late WebView resize can cover the last rows. Only the current layout may
        // schedule a second measurement or release the foreground fit hold.
        const epoch = (this._androidInsetsEpoch = (this._androidInsetsEpoch || 0) + 1);
        this._androidInsetsCompArmed = 0;
        if (!panMode && imeVisible && imeBottom > 0 && appEl && window.visualViewport) {
            const vv = window.visualViewport;
            this._androidInsetsCompArmed = 2;
            const measureAndCompensate = () => {
                if (this._androidInsetsEpoch !== epoch) return; // superseded
                if (--this._androidInsetsCompArmed > 0) requestAnimationFrame(measureAndCompensate);
                if (typeof document !== 'undefined' && document.visibilityState === 'hidden') return;
                if (!Number.isFinite(vv.height) || !(vv.height > 0)) return;
                const termMeasure = document.getElementById('terminalArea');
                const acpComposer = document.querySelector('.acp-view:not([hidden]) .acp-composer');
                let targetBottom = 0;
                if (termMeasure) {
                    const r = termMeasure.getBoundingClientRect();
                    if (r.height > 0) targetBottom = Math.max(targetBottom, r.bottom);
                }
                if (acpComposer) {
                    const cr = acpComposer.getBoundingClientRect();
                    if (cr.height > 0) targetBottom = Math.max(targetBottom, cr.bottom);
                }
                if (targetBottom <= 0) return;
                const visibleBottom = (vv.offsetTop || 0) + vv.height;
                const shortfall = Math.round(targetBottom - visibleBottom);
                // The measured rect includes any padding applied by the first frame.
                if (shortfall <= 1) return;
                const current = Number.parseFloat(appEl.style.paddingBottom);
                const base = Number.isFinite(current) ? current : terminalBottomGap;
                const target = Math.min(
                    terminalBottomGap + imeBottom,
                    Math.max(terminalBottomGap, Math.round(base + shortfall)));
                appEl.style.setProperty('padding-bottom', target + 'px', 'important');
                this._androidInsetsCompWrites = (this._androidInsetsCompWrites || 0) + 1;
                if (this._shellInfo?.platform === 'ios') {
                    this._kbTracePush?.('comp', {
                        shortfall, cur: current, target,
                        vh: Math.round(vv.height), ot: Math.round(vv.offsetTop || 0),
                        rb: Math.round(targetBottom), ep: epoch,
                    });
                }
            };
            requestAnimationFrame(measureAndCompensate);
        }
        const panLiftPx = this._imePanLiftOffset?.() || 0;
        if (this._imePanApplied !== panLiftPx) {
            this._imePanApplied = panLiftPx;
            this._dismissPanSensitiveOverlays?.();
        }
        this._syncTerminalAreaGeometry();
        // Native keyboard insets may arrive before the visual viewport resizes.
        this._lastAndroidInsets = payload;
        this._syncFormViewport?.();
        this._positionFloatingKeyboard?.();
        this._clampAndroidVisualViewportScroll?.();
        if (!this._vvResizeHooked && window.visualViewport) {
            this._vvResizeHooked = true;
            window.visualViewport.addEventListener('resize', () => {
                if (this._lastAndroidInsets) {
                    this._applyAndroidInsets(this._lastAndroidInsets);
                }
            });
            if (!this._vvScrollClampHooked) {
                this._vvScrollClampHooked = true;
                window.visualViewport.addEventListener('scroll', () => {
                    this._clampAndroidVisualViewportScroll?.();
                });
            }
        }
        if (imeVisible && panMode && panLiftPx > 0 && !this._imePanCursorSurvivesLift(panLiftPx)) {
            this._imePanDeclinedIme = true;
            this._androidInsetsApply(payload, true);
        }
    }

    _canAncestorScrollVertically(target, dy) {
        let el = target && target.nodeType === 1 ? target : target?.parentElement || null;
        while (el && el !== document.body && el !== document.documentElement) {
            const sh = Number(el.scrollHeight) || 0;
            const ch = Number(el.clientHeight) || 0;
            if (sh > ch + 1) {
                const tag = el.tagName;
                const isNativeInputScroll = tag === 'TEXTAREA' || tag === 'SELECT';
                let overflowY = '';
                if (!isNativeInputScroll) {
                    try { overflowY = getComputedStyle(el).overflowY || ''; } catch (_) {}
                }
                if (isNativeInputScroll || /^(auto|scroll|overlay)$/.test(overflowY)) {
                    if (dy < 0) {
                        if ((Number(el.scrollTop) || 0) + ch < sh - 1) return true;
                    } else if (dy > 0) {
                        if ((Number(el.scrollTop) || 0) > 1) return true;
                    } else {
                        return true;
                    }
                }
            }
            el = el.parentElement;
        }
        return false;
    }

    _installViewportScrollGuard() {
        if (this._vpScrollGuardInstalled) return;
        this._vpScrollGuardInstalled = true;
        this._vpGuardTouch = null;

        document.addEventListener('touchstart', (e) => {
            if (!e.touches || e.touches.length !== 1) {
                this._vpGuardTouch = null;
                return;
            }
            const t = e.touches[0];
            this._vpGuardTouch = {
                startX: t.clientX,
                startY: t.clientY,
                lastX: t.clientX,
                lastY: t.clientY,
            };
        }, { passive: true });

        const clearGuardTouch = () => { this._vpGuardTouch = null; };
        document.addEventListener('touchend', clearGuardTouch, { passive: true });
        document.addEventListener('touchcancel', clearGuardTouch, { passive: true });

        // Prevent Blink/WebKit from panning the root visualViewport (which leaves a
        // stuck blank gap above the system keyboard when the user drags on an empty
        // or non-scrollable area such as an empty ACP view or scroll boundary).
        document.addEventListener('touchmove', (e) => {
            if (e.defaultPrevented || !e.cancelable) return;
            if (!e.touches || e.touches.length !== 1 || !this._vpGuardTouch) return;
            const vv = window.visualViewport;
            const scale = Number(vv?.scale) || 1;
            if (scale < 0.99 || scale > 1.01) return;
            const imeOpen = document.documentElement?.dataset?.omtImeVisible === '1';
            const vvShrunk = Boolean(
                vv && Number.isFinite(vv.height) && vv.height > 0
                && window.innerHeight - vv.height > 1,
            );
            const vvPanned = Boolean(vv && (Number(vv.offsetTop) || 0) > 0);
            if (!imeOpen && !vvShrunk && !vvPanned) return;

            const t = e.touches[0];
            const stepX = t.clientX - this._vpGuardTouch.lastX;
            const stepY = t.clientY - this._vpGuardTouch.lastY;
            const totalX = t.clientX - this._vpGuardTouch.startX;
            const totalY = t.clientY - this._vpGuardTouch.startY;
            this._vpGuardTouch.lastX = t.clientX;
            this._vpGuardTouch.lastY = t.clientY;

            const dx = stepX !== 0 ? stepX : totalX;
            const dy = stepY !== 0 ? stepY : totalY;
            if (Math.abs(dy) < Math.abs(dx)) return;

            if (!this._canAncestorScrollVertically(e.target, dy)) {
                e.preventDefault();
            }
        }, { passive: false });

        if (!this._vvScrollClampHooked
            && window.visualViewport
            && typeof window.visualViewport.addEventListener === 'function') {
            this._vvScrollClampHooked = true;
            window.visualViewport.addEventListener('scroll', () => {
                this._clampAndroidVisualViewportScroll?.();
            });
        }
    }

    _ensureViewportTopAnchor() {
        let anchor = document.getElementById('omtViewportTopAnchor');
        if (!anchor && document.body) {
            anchor = document.createElement('div');
            anchor.id = 'omtViewportTopAnchor';
            anchor.setAttribute('aria-hidden', 'true');
            anchor.style.cssText = 'position:absolute;top:0;left:0;width:1px;height:1px;pointer-events:none;opacity:0;';
            document.body.prepend(anchor);
        }
        return anchor;
    }

    _clampAndroidVisualViewportScroll(retry = false) {
        if (this._shellInfo?.platform === 'ios') return false;
        const vv = window.visualViewport;
        const scale = Number(vv?.scale) || 1;
        if (scale < 0.99 || scale > 1.01) return false;
        const offsetTop = Number(vv?.offsetTop) || 0;
        const scrollY = Number(window.scrollY) || 0;
        if (offsetTop <= 0 && scrollY <= 0) return false;
        const hasOpenModal = Boolean(document.querySelector(
            '.modal-overlay.show, .modal-overlay.active, .modal-overlay:not([hidden])[style*="flex"]',
        ));
        if (hasOpenModal) return false;
        try {
            window.scrollTo(0, 0);
        } catch (_) {}
        if (offsetTop > 0) {
            // In Chromium/Blink, window.scrollTo(0, 0) is a no-op for visualViewport.offsetTop
            // when body has overflow:hidden and window.scrollY is already 0. Calling
            // scrollIntoView on a document-origin (0,0) anchor forces VisualViewport::ScrollRectToVisible
            // to pull offsetTop back to 0.
            try {
                const anchor = this._ensureViewportTopAnchor();
                if (anchor && typeof anchor.scrollIntoView === 'function') {
                    anchor.scrollIntoView({ block: 'start', inline: 'nearest' });
                }
            } catch (_) {}
            if (!retry && !this._vvClampRaf && typeof requestAnimationFrame === 'function') {
                this._vvClampRaf = requestAnimationFrame(() => {
                    this._vvClampRaf = 0;
                    if ((Number(window.visualViewport?.offsetTop) || 0) > 0) {
                        this._clampAndroidVisualViewportScroll(true);
                    }
                });
            }
        }
        return true;
    }

    _syncNativeKeyboardViewport() {
        if (this._shellInfo?.platform !== 'android') return false;
        const payload = window.__OMT_ANDROID_INSETS__ || this._lastAndroidInsets || this._loadNativeAndroidInsets();
        if (!payload) return false;
        this._applyAndroidInsets(payload);
        return true;
    }

    _imePanCursorSurvivesLift(liftPx) {
        if (!(liftPx > 0)) return true;
        const term = this.terminals?.[this.currentSessionId]?.term;
        if (!term?.element || !Number.isInteger(term.rows) || term.rows <= 0) return false;
        const screen = term.element.querySelector('.xterm-screen')?.getBoundingClientRect();
        if (!(screen?.height > 0)) return false;
        const buffer = term.buffer?.active;
        if (!buffer) return false;
        const row = buffer.cursorY + buffer.baseY - buffer.viewportY;
        if (!Number.isInteger(row) || row < 0 || row >= term.rows) return false;

        // Scrolling back puts the cursor below the viewport. The fixed toolbar clips its top.
        const clip = document.getElementById('mainArea')?.getBoundingClientRect().top || 0;
        const top = screen.top + this._imePanLiftOffset() - liftPx + row * screen.height / term.rows;
        return top >= Math.max(0, clip) - 1;
    }

    _imePanLiftOffset() {
        const root = document.documentElement;
        if (root.dataset.omtImeVisible !== '1' || !document.body.classList.contains('ime-pan-lift')) return 0;
        return parseFloat(root.style.getPropertyValue('--omt-ime-lift')) || 0;
    }

    _dismissPanSensitiveOverlays() {
        // clear:false — the SELECTION itself moved with the translated
        // canvas and stays valid; only the viewport-anchored chrome around
        // it is invalidated.
        try { this._hideTerminalSelectionOverlay?.({ clear: false }); } catch { /* optional */ }
        try { this._hideSelectionMagnifier?.(); } catch { /* optional */ }
        try { this._removeSelectionHandles?.(); } catch { /* optional */ }
    }

    _loadNativeAndroidInsets() {
        try {
            const bridge = window.__OMT_ANDROID_NATIVE_INSETS__;
            if (!bridge || typeof bridge.readInsets !== 'function') return null;
            const raw = bridge.readInsets();
            return raw ? JSON.parse(String(raw)) : null;
        } catch (_) {
            return null;
        }
    }

    _installAndroidInsetsBridge() {
        window.addEventListener('omt:android-insets', (event) => {
            this._applyAndroidInsets(event?.detail || null);
        });
        this._applyAndroidInsets(window.__OMT_ANDROID_INSETS__ || this._loadNativeAndroidInsets());
    }

    // iOS shell keyboard geometry (omtn#2, 2026-09-29 iPad-sim forensics):
    // WKWebView shrinks visualViewport by the keyboard height (1088→600 on
    // iPad Pro 11) while the 100dvh layout stays at innerHeight. With no
    // native insets bridge the terminal never reflows — its bottom rows sit
    // behind the keyboard, the user types blind, and UIKit's focus-reveal
    // then scrolls the whole page up (the field-reported "app lifted, dead
    // band above the keyboard"). WKWebView does expose the one signal we
    // need — the vv deficit — so synthesize the SAME payload the Android
    // shell dispatches and route it through _applyAndroidInsets: resize/pan
    // modes, rows reflow and the occlusion pass all keep one pipeline.
    // Safe-area top/left/right stay with the stylesheet's env(); the payload
    // carries only the probed safeBottom (see _synthesizeIosImeInsets —
    // computed custom properties do not resolve env() on WebKit).
    _installIosImeViewportBridge() {
        const si = this._shellInfo;
        if (!si || si.mobile_shell !== true || si.platform !== 'ios') return;
        if (this._iosImeViewportBridgeInstalled) return;
        // The Android bridge stays the single owner where it exists.
        if (window.__OMT_ANDROID_INSETS__ || window.__OMT_ANDROID_NATIVE_INSETS__) return;
        const vv = window.visualViewport;
        if (!vv || typeof vv.addEventListener !== 'function') return;
        this._iosImeViewportBridgeInstalled = true;
        // Review P2 (omtn#2): _applyAndroidInsets arms a vv-resize replay of
        // the last payload; with this bridge owning the pipeline the replay
        // is one stale sync apply racing every fresh rAF synth (a visible
        // flicker while the keyboard settles). Pre-arm the flag so the hook
        // never installs — the bridge's own vv listeners re-run the synthesis.
        this._vvResizeHooked = true;
        let raf = 0;
        const schedule = () => {
            if (raf) return;
            const run = () => {
            raf = 0;
            this._kbTracePush?.('vv', {
                ih: window.innerHeight, vh: Math.round(vv.height),
                ot: Math.round(vv.offsetTop || 0), sc: Number(vv.scale) || 1,
                scrollY: Number(window.scrollY) || 0,
                pageTop: Number(vv.pageTop) || 0,
            });
            this._synthesizeIosImeInsets();
        };
            if (typeof requestAnimationFrame === 'function') raf = requestAnimationFrame(run);
            else run();
        };
        vv.addEventListener('resize', schedule);
        vv.addEventListener('scroll', schedule);
        window.addEventListener('orientationchange', schedule);
        window.addEventListener('resize', schedule);
        // iOS Chinese/CJK IMEs (e.g. 9-key Pinyin with candidate bar + accessory
        // bar) can settle their final visualViewport height after focusin without
        // firing a trailing resize event (until switching keyboards). Re-sample
        // across the keyboard animation window on focusin/focusout so the composer
        // is never left buried behind the IME.
        let focusTimers = [];
        const clearFocusTimers = () => {
            for (const id of focusTimers) clearTimeout(id);
            focusTimers = [];
        };
        document.addEventListener('focusin', (ev) => {
            const t = ev?.target;
            if (!t || !(/^(INPUT|TEXTAREA|SELECT)$/.test(t.tagName) || t.isContentEditable === true)) return;
            schedule();
            clearFocusTimers();
            focusTimers.push(setTimeout(schedule, 140));
            focusTimers.push(setTimeout(schedule, 360));
        });
        document.addEventListener('focusout', () => {
            clearFocusTimers();
            focusTimers.push(setTimeout(schedule, 140));
        });
        this._synthesizeIosImeInsets();
        // WKWebView viewport-stall watchdog (2026-09-30, live squash
        // reports): on older iPads the visualViewport can MISS its restore
        // update after the keyboard dismisses (or after a rotation) —
        // layout DOM stays full-height while the RENDER window stays
        // clamped to the stale vv, so the bottom of the screen renders as
        // bare background (IMG_0492/0493; reproduced on an iPad-9 sim with
        // vv stuck at 624 of 1080 while every rect measured 1080). The
        // IME bridge state is already correct in that state (vis 0, no
        // padding); this is purely a WebKit update loss, healed here.
        this._iosViewportStallTimer = setInterval(() => this._healIosViewportStall(), 1000);
        // Lock-screen lifecycle (gitea #10, iPad unlock field report): a
        // suspension freezes timers mid-confirmation and hands the resume
        // garbage geometry. Background kills pending work and invalidates
        // the measurement epoch; foreground drops stale clamps/half-confirmed
        // flips and re-samples (see _iosForegroundResync) — the resume does
        // NOT depend on a vv resize firing, because on unlock it may not.
        document.addEventListener('visibilitychange', () => {
            if (document.visibilityState === 'hidden') {
                this._iosImeEpoch = (this._iosImeEpoch || 0) + 1;
                // Frames queued before suspension may resume against stale geometry.
                this._androidInsetsEpoch = (this._androidInsetsEpoch || 0) + 1;
                this._androidInsetsCompArmed = 0;
                this._iosResumeFitHold = true;
                if (raf && typeof cancelAnimationFrame === 'function') cancelAnimationFrame(raf);
                raf = 0;
                clearTimeout(this._iosImeVisibleConfirmTimer);
                this._iosImeVisibleConfirmTimer = null;
                this._iosImePendingImeVisible = undefined;
                this._kbTracePush?.('vis', Object.assign(
                    { why: 'hidden', ep: this._iosImeEpoch },
                    this._iosKbSnapshot(), { hidden: true }));
                return;
            }
            if (document.visibilityState === 'visible') this._iosForegroundResync('visible');
        });
        window.addEventListener('pageshow', (e) => {
            if (e.persisted) this._iosForegroundResync('pageshow');
        });
    }

    // One traceable snapshot of the layout state the lock/unlock forensics
    // need (gitea #10): geometry + focus + the two style writes whose
    // persistence squeezed the terminal flat (IMG_0008).
    _iosKbSnapshot() {
        const out = {
            ih: Number(window.innerHeight) || 0,
            vh: 0, ot: 0, sc: 1, pageTop: 0,
            scrollY: Number(window.scrollY) || 0,
            focusInText: false, clamped: this._iosViewportClamped === true,
        };
        try {
            // Each origin coordinate is read independently — cross-derived
            // values would hide exactly the disagreement under diagnosis.
            out.scrollTop = Number(document.scrollingElement?.scrollTop) || 0;
            const vv = window.visualViewport;
            if (vv) {
                out.vh = Math.round(vv.height) || 0;
                out.ot = Math.round(vv.offsetTop || 0);
                out.sc = Number(vv.scale) || 1;
                out.pageTop = Number(vv.pageTop) || 0;
            }
            const el = document.activeElement;
            out.focusInText = !!el
                && (/^(INPUT|TEXTAREA|SELECT)$/.test(el.tagName) || el.isContentEditable === true);
            const appEl = document.getElementById('app');
            if (appEl) {
                out.pad = parseInt(appEl.style.paddingBottom, 10) || 0;
                out.appMax = appEl.style.maxHeight || '';
                const rect = appEl.getBoundingClientRect();
                out.appH = Math.round(rect.height) || 0;
                out.appTop = Math.round(rect.top);
                out.appBot = Math.round(rect.bottom);
            }
            const ta = document.getElementById('terminalArea');
            if (ta) {
                const rect = ta.getBoundingClientRect();
                out.taH = Math.round(rect.height) || 0;
                out.taTop = Math.round(rect.top);
                out.taBot = Math.round(rect.bottom);
            }
        } catch (_) { /* diagnostics only */ }
        return out;
    }

    // Foreground/restore (gitea #10): drop everything the suspension may
    // have left half-decided, then re-sample until the LAYOUT CONVERGES —
    // never on a fixed sample count (review r2: the last sample can be
    // garbage or land before its compensation frames ran). Completion
    // requires two consecutive ticks where geometry is valid, no IME flip
    // confirmation is pending, and the synth + its compensation frames
    // (which land within one 100ms tick) left the layout fingerprint
    // untouched. Degenerate samples never complete the round; after enough
    // of them the resume [done] callbacks are released WITHOUT releasing
    // the fit hold (a garbage layout must not be fitted) and sampling
    // continues at a slower cadence — this loop is the only actor that
    // re-synthesizes without a vv event, and the field failure was exactly
    // a stale pad that outlived the last event. The hold releases when the
    // layout finally converges (or a hard tick cap gives up on a
    // permanently oscillating layout and restores interaction).
    _iosForegroundResync(why, done) {
        const si = this._shellInfo;
        if (!si || si.mobile_shell !== true || si.platform !== 'ios') {
            if (typeof done === 'function') done();
            return;
        }
        // Foreground fires this from two listeners (bridge lifecycle +
        // terminal resume chain) in unknowable registration order; a later
        // round invalidates an earlier one's epoch. Queue [done] callbacks
        // so whichever round finishes LAST runs them all, exactly once —
        // the terminal's refit/repaint pass can never be stranded.
        if (typeof done === 'function') (this._iosFgResyncDones ||= []).push(done);
        const flushDones = (reason, keepHold) => {
            if (!keepHold) this._iosResumeFitHold = false;
            const ds = this._iosFgResyncDones || [];
            if (!ds.length && keepHold) return;
            if (reason) {
                this._kbTracePush?.('vis', {
                    why: reason, ep: this._iosImeEpoch || 0 });
            }
            this._iosFgResyncDones = [];
            ds.forEach((d) => {
                try { d(); } catch (e) {
                    // Never strand the remaining dones, never swallow the
                    // failure silently (review C): trace it.
                    this._kbTracePush?.('vis', {
                        why: 'done-error', msg: String((e && e.message) || e) });
                }
            });
        };
        // Trace the PRE-resync state first (review D): the clamp/padding we
        // are about to drop is exactly the forensics the field report needs.
        const epoch = (this._iosImeEpoch = (this._iosImeEpoch || 0) + 1);
        this._kbTracePush?.('vis', Object.assign(
            { why: typeof why === 'string' ? why : 'visible', ep: epoch },
            this._iosKbSnapshot()));
        // Hold PTY resizes until the post-unlock layout has settled.
        this._androidInsetsEpoch = (this._androidInsetsEpoch || 0) + 1;
        this._androidInsetsCompArmed = 0;
        this._iosResumeFitHold = true;
        if (this._iosViewportClamped) this._unclampIosViewport();
        this._iosImePendingImeVisible = undefined;
        clearTimeout(this._iosImeVisibleConfirmTimer);
        this._iosImeVisibleConfirmTimer = null;
        const MAX_INVALID = 30;  // ~3s of junk → release resume, keep hold, slow down
        const MAX_TICKS = 60;    // ~6s hard cap on a never-converging layout
        const fingerprint = () => {
            // Inputs AND outputs (review r4): a completion decision made on
            // outputs alone blesses a layout whose inputs just moved without
            // an event (vv recovered, terminal rect shifted) — the needed
            // re-apply never happens and the pad goes stale forever. The
            // input half forces one more synth round behind any change.
            const appEl = document.getElementById('app');
            const vv = window.visualViewport;
            const ta = document.getElementById('terminalArea');
            const out = appEl ? `${appEl.style.paddingBottom}|${appEl.style.maxHeight}` : '';
            let inGeo = '';
            try {
                inGeo = `#${vv ? `${Math.round(vv.height)}/${Math.round(vv.offsetTop || 0)}` : ''}`
                    + `/${Math.round(window.innerHeight)}`
                    + `/y${Math.round(window.scrollY || 0)}`
                    + (ta ? `@${Math.round(ta.getBoundingClientRect().bottom)}` : '');
            } catch (e) { /* rect read is best-effort */ }
            return out + inGeo;
        };
        let invalid = 0;
        let stable = 0;
        let lastFp = null;
        let ticks = 0;
        const tick = () => {
            if ((this._iosImeEpoch || 0) !== epoch) return; // superseded/hidden
            if (document.visibilityState === 'hidden') return; // next visible restarts
            const vv = window.visualViewport;
            const geometryOk = !!vv && Number.isFinite(vv.height) && vv.height > 0
                && Number.isFinite(window.innerHeight) && window.innerHeight > 0;
            if (!geometryOk) {
                // Degenerate geometry NEVER completes the round (review r2:
                // the old settle step flushed done on a vv.height=0 sample)
                // and INTERRUPTS any stable run (review r3: valid→valid→
                // invalid→valid must not complete on the first valid tick).
                stable = 0;
                lastFp = null;
                // Invalid ticks do NOT count toward MAX_TICKS (review r3):
                // that cap is for a valid-but-never-converging layout; junk
                // geometry has its own cadence and must keep sampling.
                if (++invalid === MAX_INVALID) {
                    // Release the resume timers (repaint/selection are safe;
                    // doRefit's requestFit stays held by the scheduler), but
                    // do NOT bless the layout: keep the fit hold and KEEP
                    // sampling — when the viewport finally recovers without
                    // any event, this loop still clears the stale pad.
                    flushDones('dones-giveup', true);
                }
                setTimeout(tick, invalid >= MAX_INVALID ? 500 : 100);
                return;
            }
            invalid = 0;
            // Armed-gate FIRST (review r3): every keyboard-up apply arms a
            // compensation chain, so "armed > 0" cannot itself block
            // completion (a live keyboard would never converge). Instead,
            // wait for ALL armed frames to land, THEN compare fingerprints —
            // the comparison then sees everything those frames wrote.
            if ((this._androidInsetsCompArmed || 0) > 0) {
                setTimeout(tick, 50); // fast re-poll: rAF lands in ~16ms
                return;
            }
            const compWritesAtEntry = this._iosResyncLastCompWrites;
            ticks += 1; // comparison ticks only (valid, all frames landed)
            if (ticks > MAX_TICKS) {
                // A valid-but-never-converging layout is a disaster scene
                // already; restore interaction (fits allowed) rather than
                // freeze the terminal forever. Trace why we gave up.
                this._kbTracePush?.('vis', Object.assign(
                    { why: 'dones-timeout', ep: epoch }, this._iosKbSnapshot()));
                flushDones(null, false);
                return;
            }
            // Layout is quiet RIGHT NOW: convergence is TWO consecutive
            // quiet comparisons, with no IME flip confirmation pending (its
            // callback re-applies and can move the layout after it fires).
            // IMG_0009: an origin drift must ALSO break the streak — a
            // layout can be perfectly quiet while scrolled (att20: sY=199
            // stable through all five POST samples). Re-kicked every tick
            // until the origin actually reads clean.
            const originKicked = this._restoreIosViewportOrigin('resync');
            const now = fingerprint();
            const writesNow = this._androidInsetsCompWrites || 0;
            // A compensation write BETWEEN comparison points means the
            // layout is still moving even if the fingerprint happens to
            // read the same (the synth/compensation oscillation reads a
            // constant value at comparison time). The baseline spans the
            // previous comparison, not this tick's entry — gate re-polls
            // must not reset it.
            const compWrote = writesNow !== compWritesAtEntry;
            this._iosResyncLastCompWrites = writesNow;
            if (originKicked || now !== lastFp || compWrote || this._iosImeVisibleConfirmTimer) {
                stable = 0;
            } else {
                stable += 1;
            }
            lastFp = now;
            if (stable >= 2 && !this._iosImeVisibleConfirmTimer) {
                this._kbTracePush?.('vis', Object.assign(
                    { why: 'resync-done', ep: epoch }, this._iosKbSnapshot()));
                flushDones(null, false);
                return;
            }
            // Not converged yet: apply once more (this may arm a new
            // compensation chain / confirmation — the next tick's armed gate
            // waits for them to land before comparing again).
            this._synthesizeIosImeInsets();
            setTimeout(tick, 100);
        };
        tick();
    }

    // Origin restore (gitea #10 IMG_0009, att20 replay): WebKit can leave
    // the page SCROLLED after the unlock window restores — scrollY 199 held
    // for 5.5s+ with the header pushed off-screen (appTop −199) while the
    // resync had already completed and the pad cleared, because the old
    // correction was gated on imeVisible and the IME flag was gone. The app
    // is a full-viewport fixed layout (body overflow hidden; the terminal
    // scrolls itself with touch-action none) — window.scrollY is never
    // legitimately non-zero except under pinch zoom, where the user owns
    // the pan. Returns true when an offset was found and a scrollTo(0,0)
    // attempted; an attempt is NOT proof WebKit settled, so callers treat
    // true as "origin not yet clean".
    _restoreIosViewportOrigin(why) {
        const si = this._shellInfo;
        const vv = window.visualViewport;
        if (!vv || !si || si.mobile_shell !== true || si.platform !== 'ios') return false;
        if (typeof document !== 'undefined' && document.visibilityState === 'hidden') return false;
        if (!Number.isFinite(vv.height) || !(vv.height > 0)) return false;
        if (!Number.isFinite(window.innerHeight) || !(window.innerHeight > 0)) return false;
        const scale = Number(vv.scale) || 1;
        if (!(scale > 0.99 && scale < 1.01)) return false;
        const scrollY = Number(window.scrollY) || 0;
        const offsetTop = Number(vv.offsetTop) || 0;
        if (!(scrollY > 0 || offsetTop > 0)) return false;
        this._kbTracePush?.('kick', Object.assign({ why }, this._iosKbSnapshot()));
        try { window.scrollTo(0, 0); } catch (_) { /* unavailable */ }
        return true;
    }

    // Detect "keyboard provably absent but vv far below innerHeight" and
    // kick WebKit into recomputing the visual viewport. Escalation:
    //   1. scrollTo(0,0) + a transient html-height override are the
    //      community-verified ways to force a vv resize event;
    //   2. if two heal rounds don't move vv, clamp #app to the stale vv so
    //      the whole (smaller) window is at least coherent content instead
    //      of dead background — unclamped the moment vv heals.
    _healIosViewportStall() {
        const vv = window.visualViewport;
        const si = this._shellInfo;
        if (!vv || !si || si.mobile_shell !== true || si.platform !== 'ios') return;
        // A hidden page or degenerate viewport (lock/unlock window, gitea
        // #10) must neither burn heal rounds nor CLAMP the app to a stale
        // vv height — that clamp survived unlock in the field (IMG_0008).
        if (typeof document !== 'undefined' && document.visibilityState === 'hidden') return;
        if (!Number.isFinite(vv.height) || !(vv.height > 0)) return;
        if (!Number.isFinite(window.innerHeight) || !(window.innerHeight > 0)) return;
        // Origin drift check (IMG_0009) runs BEFORE the deficit math:
        // att20's POST state (ih 635 < vh 703) maxes the deficit to 0 and
        // bails at the early return below, letting a scroll residue survive
        // every watchdog pass. The zoom guard also covers the legacy
        // height-restore branch further down, which had none of its own. A
        // corrected origin restarts with fresh geometry THIS round — no
        // heal rounds, no html-height nudge, no clamp.
        const originScale = Number(vv.scale) || 1;
        if (!(originScale > 0.99 && originScale < 1.01)) return;
        if (this._restoreIosViewportOrigin('watchdog')) {
            this._synthesizeIosImeInsets();
            return;
        }
        const deficit = Math.max(0, Math.round(window.innerHeight - vv.height));
        if (deficit < 120) {
            if (this._iosViewportClamped) this._unclampIosViewport();
            // Residual-keyboard sweep (gitea #10 r2): with the viewport fully
            // restored, an APPLIED keyboard layout is stale — the unlock
            // no-event loss that can outlive even the resync loop. The
            // hide flip applies immediately on a settled deficit of ~0.
            if (this._iosImeAppliedImeVisible === true) this._synthesizeIosImeInsets();
            return;
        }
        // Release a clamp the viewport has outgrown BEFORE the focus gate
        // (gitea #10 review P2): the clamp froze the app at the stall-time
        // vv height; if vv has since grown past it, the clamp is stale no
        // matter who holds focus — without this a focused editable kept the
        // app locked at 100px while vv had already recovered to 700.
        if (this._iosViewportClamped
            && Math.round(vv.height) > (this._iosViewportClampHeight || 0) + 120) {
            this._unclampIosViewport();
        }
        // Keyboard provably absent: no editable focus (the focus cross-check
        // invariant — the system keyboard cannot exist without focus).
        // Conversely, if editable focus IS held and visualViewport shrunk for an
        // IME (e.g. Chinese 9-key IME opened without a trailing vv resize) while
        // the applied state missed it or drifted from the live deficit, re-run
        // synthesis immediately instead of silently leaving the input buried.
        const el = document.activeElement;
        const focusInText = !!el && (/^(INPUT|TEXTAREA|SELECT)$/.test(el.tagName) || el.isContentEditable === true);
        if (focusInText) {
            const appliedBottom = Number(this._lastAndroidInsets?.imeBottom) || 0;
            if (this._iosImeAppliedImeVisible !== true || Math.abs(deficit - appliedBottom) > 8) {
                this._synthesizeIosImeInsets();
            }
            return;
        }
        this._iosViewportHealRounds = (this._iosViewportHealRounds || 0) + 1;
        try { window.scrollTo(0, 0); } catch (_) {}
        try {
            document.documentElement.style.height = window.innerHeight + 'px';
            requestAnimationFrame(() => {
                try { document.documentElement.style.height = ''; } catch (_) {}
            });
        } catch (_) {}
        if (this._iosViewportHealRounds >= 2 && !this._iosViewportClamped) {
            this._iosViewportClamped = true;
            this._iosViewportClampHeight = Math.round(vv.height);
            const appEl = document.getElementById('app');
            if (appEl) {
                appEl.style.maxHeight = Math.round(vv.height) + 'px';
                appEl.style.overflow = 'hidden';
            }
        }
    }

    _unclampIosViewport() {
        this._iosViewportClamped = false;
        this._iosViewportClampHeight = 0;
        this._iosViewportHealRounds = 0;
        const appEl = document.getElementById('app');
        if (appEl) {
            appEl.style.maxHeight = '';
            appEl.style.overflow = '';
        }
    }

    // Real env() px through a throwaway probe (same technique as
    // _probeSafeAreaFallback): computed CUSTOM properties return the literal
    // "env(...)" token on WebKit, but computed real properties like
    // padding-bottom resolve env() to px. Re-probed on every synthesis, so
    // the value follows rotation.
    _measureSafeBottomPx() {
        try {
            const probe = document.createElement('div');
            probe.style.cssText = 'position:absolute;visibility:hidden;pointer-events:none;'
                + 'padding-bottom:env(safe-area-inset-bottom, 0px)';
            (document.body || document.documentElement).appendChild(probe);
            const v = parseFloat(getComputedStyle(probe).paddingBottom);
            probe.remove();
            return Number.isFinite(v) && v > 0 ? Math.round(v) : 0;
        } catch (_) {
            return 0;
        }
    }

    // Keyboard-geometry trace (gitea #10 hide-gap forensics): a small
    // in-memory ring covering one keyboard show/hide sequence — vv
    // observations, visibility decisions, applies and occlusion
    // compensations on one timeline. Exported through the remote-debug
    // dumpTerminalDiagnostics (`iosKbTrace`); the next live repro of the
    // post-dismiss accessory-bar gap decides whether the page-side
    // signals can tell a real keyboard from the floating input bar.
    _kbTracePush(kind, fields) {
        const arr = (this._iosKbTrace ||= []);
        // Skip a repeat vv observation with identical geometry BEFORE
        // pushing/capping (r3 review: dedup-after-trim dropped the oldest
        // record on a full ring). Compares against the NEAREST previous
        // vv record — an apply wedged between two identical vv
        // observations does not make the second one informative.
        if (kind === 'vv') {
            for (let i = arr.length - 1; i >= 0; i--) {
                const b = arr[i];
                if (b.k !== 'vv') continue;
                if (b.ih === fields.ih && b.vh === fields.vh
                    && b.ot === fields.ot && b.sc === fields.sc
                    && b.scrollY === fields.scrollY && b.pageTop === fields.pageTop) return;
                break;
            }
        }
        // Codex review P2: a full show (20 vv frames) + dismiss (20) +
        // accessory bar cycle (40) emits ~160 records — a 64-cap ring
        // evicted the SHOW decision before the forensically interesting
        // part even started. 512 holds the whole sequence with room to
        // spare.
        arr.push(Object.assign({
            t: Math.round((performance.now ? performance.now() : Date.now())),
            k: kind,
        }, fields));
        while (arr.length > 512) arr.shift();
    }

    _dumpIosKbTrace() {
        // snapshot (IMG_0009): over a long quiet stretch the ring's last
        // entry is stale — carry the CURRENT state so a post-mortem from a
        // no-event scene still shows the live coordinates.
        return {
            cap: 512,
            snapshot: this._iosKbSnapshot(),
            entries: (this._iosKbTrace || []).slice(),
        };
    }

    _synthesizeIosImeInsets() {
        const vv = window.visualViewport;
        const root = document.documentElement;
        if (!vv || !root) return;
        // IMG_0009 (att20): restore the layout origin BEFORE any geometry
        // is read. The old correction sat after the IME-flip return and
        // behind an imeVisible gate, so a post-unlock residue (scrollY 199,
        // IME flag already cleared) never got corrected; at the top the
        // corrected origin also feeds the rawDelta math below.
        this._restoreIosViewportOrigin('synth');
        // Lock-screen discipline (gitea #10, iPad unlock IMG_0008): around
        // the unlock WebKit can hand the page hidden frames or a degenerate
        // visualViewport (height 0 / non-finite), and innerHeight − 0 mints
        // a full-height "keyboard" — the padding that squeezed the terminal
        // flat and lifted the quick bar into the header. A hidden document
        // or non-positive geometry NEVER becomes a layout: keep the
        // currently applied one and let the foreground resync decide.
        if (typeof document !== 'undefined' && document.visibilityState === 'hidden') return;
        if (!Number.isFinite(vv.height) || !(vv.height > 0)) return;
        if (!Number.isFinite(window.innerHeight) || !(window.innerHeight > 0)) return;
        // Pinch-zoom shrinks vv as well; only a 1:1 viewport counts as
        // keyboard state. The 80px floor ignores sub-pixel jitter and tiny
        // accessory bars while still catching every real keyboard (the
        // shortest system keyboard is ~150px even on phones).
        const scale = Number(vv.scale) || 1;
        // Keep the SIGNED delta: rotation updates innerHeight and vv.height
        // a frame apart, and the wrong-order frame (fresh innerHeight, stale
        // vv) reads vv.height > innerHeight — clamping that to 0 would let a
        // rotation ghost pose as a "fully restored viewport" (codex review).
        const rawDelta = Math.round(window.innerHeight - vv.height);
        const deficit = Math.max(0, rawDelta);
        // innerHeight itself moving = a rotation/resize in flight; geometry
        // is still settling, so never fast-apply a hide on such frames.
        const innerChanged = this._iosKbLastInnerH !== undefined
            && Math.abs(window.innerHeight - this._iosKbLastInnerH) > 1;
        this._iosKbLastInnerH = window.innerHeight;
        // Focus cross-check (4.2.35 regression: sign-out → sign-in left the
        // home view squashed): the iOS system keyboard strictly follows a
        // focused input — if nothing editable holds focus there IS no
        // keyboard, no matter what innerHeight/vv claim. WebKit can leave
        // innerHeight clamped after a keyboard dismiss that coincides with
        // a view swap (login → home), which parks the deficit above the
        // floor forever and the padding never clears; the focus check
        // breaks that deadlock from first principles.
        const el = document.activeElement;
        const focusInText = !!el && (/^(INPUT|TEXTAREA|SELECT)$/.test(el.tagName) || el.isContentEditable === true);
        // Accessory-bar exclusion (gitea #10, codex r3–r5): after a
        // CONFIRMED keyboard dismissal, the floating input bar lingers
        // while focus stays — its vv deficit (~147 CSS on the iPad Pro
        // 11, ≈30% of that keyboard's 488) is not bottom occlusion, and
        // padding for it lifted the quick bar into a blank band that
        // PERSISTED until focus left (field report: it only went away on
        // a screen tap — not on its own).
        // Scoped to the post-dismiss state so animation frames can never
        // trip it (r3 P2-1): applies ONLY while the applied state is
        // hidden. The line is a pure session ratio — 35% of the last
        // confirmed keyboard (r5: an absolute floor like 240 excluded a
        // shorter-but-real keyboard forever after a tall one; the bar
        // runs ≈30% of its keyboard, so 35% splits bar from any keyboard
        // meaningfully shorter than its predecessor). The failure modes
        // are deliberately asymmetric: a line set LOW merely admits the
        // occasional bar as a small blank band; a line set HIGH kills a
        // real keyboard (content under keys) — so 35% sits low-side. In
        // a session whose keyboard is itself bar-scale the exclusion
        // disarms (accLine stays at/below the 80px keyboard floor — the
        // ratio cannot separate them; showing the padding is the safer
        // miss). No page-side signal does better — the
        // shell's native keyboard state (scheme B) is the real fix.
        const accLine = Math.round((this._iosKbLastBottom || 0) * 0.35);
        const looksAccessory = this._iosImeAppliedImeVisible === false
            && accLine > 80 && deficit < accLine && !innerChanged;
        const imeVisible = focusInText && scale > 0.99 && scale < 1.01 && deficit >= 80 && !looksAccessory;
        // Review P2 (omtn#2): on rotation innerHeight and vv.height can
        // update a frame apart — a keyboard-less spin then reads as a 278px
        // deficit and would flash-shrink the terminal (plus a PTY resize)
        // for one frame. Gate any VISIBILITY FLIP on two consecutive
        // observations (keyboard animations always fire several vv events)
        // with a 120ms confirmation timer as the backstop.
        if (imeVisible !== this._iosImeAppliedImeVisible) {
            // Asymmetric confirm (gitea #10 hide-gap, codex 2026-10-27):
            // a HIDE flip observed with the viewport fully restored is
            // unambiguous — rotation artifacts read false-HIGH deficits
            // (innerHeight/vv one frame apart), never a false deficit of
            // ~0, and a live keyboard keeps the deficit at its own height.
            // Apply it on the first observation instead of holding the
            // stale full-keyboard padding through the two-observation/
            // 120ms confirm (the recorded ~150ms blank band on dismiss).
            // Show flips and mid-animation hides keep the confirm.
            const hideSettled = !imeVisible && Math.abs(rawDelta) <= 1 && !innerChanged;
            if (!hideSettled && this._iosImePendingImeVisible !== imeVisible) {
                this._iosImePendingImeVisible = imeVisible;
                clearTimeout(this._iosImeVisibleConfirmTimer);
                this._iosImeVisibleConfirmTimer = setTimeout(() => {
                    this._iosImeVisibleConfirmTimer = null;
                    this._synthesizeIosImeInsets();
                }, 120);
                return;
            }
            clearTimeout(this._iosImeVisibleConfirmTimer);
            this._iosImeVisibleConfirmTimer = null;
            this._iosImeAppliedImeVisible = imeVisible;
            // Remeasure on every confirmed show (r5: a monotonic-only
            // reference never fell back, so switching to a SHORTER
            // keyboard left the stale 488 reference and the >=240 guard
            // permanently excluded the shorter keyboard's re-opens).
            // Clearing here lets the rising frames of THIS keyboard
            // repopulate the reference; the dismiss animation's falling
            // frames still cannot touch it (r4).
            if (imeVisible) this._iosKbLastBottom = 0;
            this._kbTracePush?.('syn', {
                vis: imeVisible, applied: true, deficit, hideSettled, acc: looksAccessory,
            });
        }
        this._iosImePendingImeVisible = imeVisible;
        const imeBottom = imeVisible ? deficit : 0;
        // Review P1 (omtn#2): do NOT round-trip --omt-safe-* from computed
        // style — WebKit hands back the unresolved "env(...)" token there.
        // top/left/right stay owned by the stylesheet's env(); only the
        // probed safeBottom rides the payload (it feeds the gap math).
        const safeBottom = this._measureSafeBottomPx();
        this._applyAndroidInsets({
            safeBottom,
            imeBottom,
            imeVisible,
            terminalBottomGap: imeVisible ? 0 : safeBottom,
            isLandscape: !!(window.matchMedia && window.matchMedia('(orientation: landscape)').matches),
            immersiveLandscape: false,
        });
        this._kbTracePush?.('apply', { imeBottom, safeBottom, vis: imeVisible });
        // Keyboard-height reference for the accessory-bar exclusion above:
        // per-keyboard monotonic-up — each confirmed show resets it (see
        // the flip block) and the rising frames repopulate it with THIS
        // keyboard's own height. Dismiss-animation falling frames never
        // drag it down (r4: 488→…→100→0→147 used to restore the 147px
        // padding because the guard read 100). A session whose keyboard
        // stays under 240 never arms the exclusion at all (the guard
        // below) — mistaking a short keyboard's accessory bar for the
        // bar is the worse failure.
        if (imeVisible && deficit >= (this._iosKbLastBottom || 0)) {
            this._iosKbLastBottom = deficit;
        }
    }

    // iOS (and plain browsers) have no native insets bridge: safe-area values
    // ride CSS env() via viewport-fit=cover. A page assembled from a STALE
    // stylesheet whose :root still defaults --omt-safe-* to 0px would render
    // the header/login view under the status bar. Measure env() through a
    // throwaway probe and, where the platform reports a real inset the
    // stylesheet failed to pick up, write it inline — the same channel
    // _applyAndroidInsets uses — so every existing --omt-safe-* consumer
    // heals. Stylesheets already wired to env() (token contains "env(") are
    // left alone: env() tracks rotation on its own, a frozen inline copy
    // would not.
    _probeSafeAreaFallback() {
        const si = this._shellInfo;
        if (!si || si.mobile_shell !== true || si.platform === 'android') return;
        try {
            const probe = document.createElement('div');
            probe.style.cssText = 'position:absolute;visibility:hidden;pointer-events:none;'
                + 'padding:env(safe-area-inset-top, 0px) env(safe-area-inset-right, 0px)'
                + ' env(safe-area-inset-bottom, 0px) env(safe-area-inset-left, 0px)';
            document.body.appendChild(probe);
            const pcs = getComputedStyle(probe);
            const measured = {
                top: parseFloat(pcs.paddingTop) || 0,
                right: parseFloat(pcs.paddingRight) || 0,
                bottom: parseFloat(pcs.paddingBottom) || 0,
                left: parseFloat(pcs.paddingLeft) || 0,
            };
            probe.remove();
            const root = document.documentElement;
            const rootStyle = getComputedStyle(root);
            const overridden = [];
            for (const edge of Object.keys(measured)) {
                const px = measured[edge];
                if (px <= 0) continue;
                const token = rootStyle.getPropertyValue(`--omt-safe-${edge}`).trim();
                if (token.includes('env(')) continue;
                if (parseFloat(token) || 0) continue;
                root.style.setProperty(`--omt-safe-${edge}`, px + 'px');
                overridden.push(`${edge}=${px}px`);
            }
            if (overridden.length) {
                this._dbg(`safe-area fallback applied (stale stylesheet): ${overridden.join(' ')}`);
            }
        } catch (_) {}
    }

    async init() {
        window.addEventListener('storage', (event) => {
            if (event.key !== 'omt_browser_identity_reset' || !event.newValue) return;
            if (localStorage.getItem('omt_browser_identity_reset') !== event.newValue) return;
            const hadBrowserIdentity = !!this._identity;
            this._loginFlowSeq = (this._loginFlowSeq || 0) + 1;
            this._resetBrowserIdentity();
            this._retireAgentLocalData?.();
            if (hadBrowserIdentity) this.disconnectTerminal();
        });
        this._dbg(`[1] isTauri=${this._isTauri} shellMode=${this._shellMode} host=${location.hostname} proto=${location.protocol}`);
        // Recover from a stalled bridge or origin probe. Auth verification
        // has its own timeout and is the only path that can prompt sign-in.
        setTimeout(() => {
            const loadingView = document.getElementById('loadingView');
            if (loadingView && loadingView.style.display !== 'none' && !this._startupAuthReady) {
                this._showStartupLoading('startup_auth_unavailable');
            }
        }, 12000);
        this._installDataActDelegation();
        if (!this._lastPointerAnchorInstalled && typeof window !== 'undefined') {
            this._lastPointerAnchorInstalled = true;
            window.addEventListener('pointerdown', (ev) => {
                if (Number.isFinite(ev.clientX) && Number.isFinite(ev.clientY) && (ev.clientX || ev.clientY)) {
                    this._lastPointerAnchor = { x: ev.clientX, y: ev.clientY, at: Date.now() };
                }
            }, { capture: true, passive: true });
        }
        this._initNormalSessionLabel();
        this._installPopupEscapeRouter();
        this._initPeersTab();
        // Android shell back channel: the shell asks the page FIRST whether
        // the back gesture is consumed here (2026-10-31 report: back on
        // Settings offered "exit the app?" instead of closing Settings).
        // Popups first, then the full-screen views and sidebar navigation.
        // At the terminal root the shell handles history or exit.
        if (typeof window !== 'undefined' && !window.__omtShellBack) {
            window.__omtShellBack = () => {
                try {
                    const top = this._popupEscapeTopLive && this._popupEscapeTopLive();
                    if (top) {
                        if (top.onEscape) top.onEscape();
                        return true;
                    }
                    if (this._ephemeralShell?.isOpen?.()) {
                        this._ephemeralShell.minimize();
                        return true;
                    }
                    const back = document.getElementById('serverUrlBack');
                    if (back?.getClientRects().length) {
                        back.click();
                        return true;
                    }
                    if (this._settingsActive && typeof this.toggleSettings === 'function') {
                        // No-arg close runs the unsaved-changes confirm when
                        // needed (its dialog then owns the next back via the
                        // popup stack); toggleSettings(true) would SKIP it.
                        this.toggleSettings();
                        return true;
                    }
                    if (this._helpActive && typeof this.closeHelp === 'function') {
                        this.closeHelp();
                        return true;
                    }
                    if (this.sidebarCollapsed === false && document.getElementById('sidebar')?.getClientRects().length) {
                        if (this._activeTab === 'peers' && this._peerMode === 'workspace' && this._peerView === 'session') {
                            this.peerBackToRoster();
                            return true;
                        }
                        if (this.isNarrowViewport()) {
                            this.toggleSidebar();
                            return true;
                        }
                    }
                    const filesViewVisible = Boolean(document.getElementById('filesView')?.getClientRects().length);
                    const filesPanelVisible = Boolean(
                        this._filesPanelOpen && document.getElementById('filesPanel')?.getClientRects().length
                    );
                    if (filesViewVisible || filesPanelVisible) {
                        if (this._fileState?.()?.fileManagerEditing && typeof this.fileEditorBack === 'function') {
                            this.fileEditorBack({ forceList: true });
                            return true;
                        }
                        if (this.isNarrowViewport() && filesViewVisible) {
                            this.switchView('terminal');
                            return true;
                        }
                    }
                } catch (_) { /* fall through to the shell */ }
                return false;
            };
        }
        // Styled dropdown menus join the shared popup-ESC router; the
        // module's standalone ESC listener steps aside (admin pages without
        // a registrar keep it).
        if (window.__omtDropdowns && typeof window.__omtDropdowns.setPopupRegistrar === 'function') {
            window.__omtDropdowns.setPopupRegistrar((el, onEscape) => this._registerPopupEscape(el, onEscape));
        }
        this._applyI18n(document);
        // #3: pull the shell's global egress state before the first session
        // can negotiate P2P (the relay-only gate needs it for devices without
        // an override). Fire-and-forget: a slow/failed invoke degrades to
        // "no global proxy", never blocks boot.
        Promise.resolve(window.__omtProxyPolicy?.refreshGlobalProxy?.())
            .then(() => this._reconcileDerpMuxP2pPolicy?.())
            .catch(() => {});
        this._initNetworkHandover?.();
        this._initP2p?.();
        this._installAndroidInsetsBridge();
        this._installIosImeViewportBridge();
        this._installModalKeyboardAvoidance();
        this._installViewportScrollGuard();
        this._probeSafeAreaFallback();
        this._installChromeContextMenuGuards();
        // Spec §6 B5 follow-up: signed_meta cache wired from ws_relay broadcasts
        // so device UI reading device names sees the Ed25519-signed source of
        // truth. Dispatch arm is in terminal.js
        // (entry.ws.onmessage). This field must be set before any WS attaches.
        if (window.__omtSignedMetaCache && window.__omtSignedMetaCache.SignedMetaCache) {
            this._signedMetaCache = new window.__omtSignedMetaCache.SignedMetaCache();
            // Persist the highest verified rev per record (IndexedDB). This is
            // the floor that flags a name whose signed record VANISHED
            // server-side (record_missing badge) — without it, a compromised
            // relay could delete the record and rename silently (#178).
            const sm = window.__omtSignedMeta;
            if (sm && typeof sm.MaxRevStore === 'function' && typeof indexedDB !== 'undefined') {
                sm.MaxRevStore.open().then(store => {
                    if (this._signedMetaCache) this._signedMetaCache.setMaxRevStore(store);
                }).catch(e => console.warn('signed_meta: max_rev store unavailable:', e));
            }
        }

        // When a signed_meta broadcast lands, re-render the Devices tab
        // so the new name appears without page refresh.
        if (this._signedMetaCache) {
            this._signedMetaCache.subscribe(() => {
                if (typeof this.renderDeviceList === 'function' && this.allDevices) {
                    this.renderDeviceList();
                }
            });
        }

        // TOFU pubkey bridge: given a signer_fp, return the 32-byte Ed25519
        // verifying key from the TOFU known_hosts. Falsy return → unverified.
        this._tofuPubkey = async (signerFp) => {
            if (!signerFp) return null;
            try {
                const raw = localStorage.getItem('omt_known_hosts') || '{}';
                const hosts = JSON.parse(raw);
                for (const did of Object.keys(hosts)) {
                    if (hosts[did].fingerprint === signerFp && hosts[did].pubkey_raw_b64) {
                        return Uint8Array.from(atob(hosts[did].pubkey_raw_b64), c => c.charCodeAt(0));
                    }
                }
            } catch { /* malformed store → null */ }
            return null;
        };
        // Re-check shell host state at init time so late-injected Tauri bridges
        // are visible before login or onboarding logic runs.
        const hadTauriHost = this._hasTauriHost;
        this._refreshShellRuntimeState();
        // Late-injection watcher: the omtn-android WebView injects
        // __OMT_SHELL__ at an unpredictable moment — when that lands after
        // this init, nothing else re-ran the refresh, and every
        // shell-derived state (body.android-shell CSS scope, soft-keyboard
        // capabilities, long-press selection gating) stayed dead for the
        // whole session. Poll briefly and refresh once it appears.
        if (!this._shellInfo) {
            let shellWatchTries = 0;
            const shellWatch = setInterval(() => {
                shellWatchTries += 1;
                if (window.__OMT_SHELL__ || shellWatchTries > 120) { // 250ms × 120 = 30s
                    clearInterval(shellWatch);
                    if (window.__OMT_SHELL__) this._refreshShellRuntimeState();
                }
            }, 250);
        }
        if (!hadTauriHost && this._isTauri) {
            this._serverUrl = localStorage.getItem('omt_server_url') || '';
        }
        if (window.__OMT_NORMAL_WINDOW__ === 'main' && this._hostInvoke && !this._shellInfo?.profile) {
            try {
                const profile = await this._hostInvoke('profile_current');
                if (profile?.direct_device) {
                    const device = profile.direct_device;
                    const info = { ...profile, direct: {
                        device_id: this._directEndpointWireId(device),
                        fingerprint: device.fingerprint || '',
                        ws_url: this._directEndpointWsUrl(device),
                        tailscale: device.tailscale || null,
                    }};
                    this._shellInfo = { ...this._shellInfo, profile: info };
                } else if (profile) {
                    this._shellInfo = { ...this._shellInfo, profile: { ...profile } };
                }
            } catch (_) {}
        }
        if (this._isTauri || (this._hasTauriHost && this._localAssets)) {
            this._jwtToken = localStorage.getItem('omt_jwt_token') || null;
        }
        this._mobileProfileDraft = this._shellInfo?.workspace_first && this._shellInfo?.mobile_shell
            ? new URLSearchParams(location.search).get('profileDraft') : null;
        if (this._mobileProfileDraft || window.__OMT_NEW_PROFILE__) this._jwtToken = null;
        this._dbg(`[2] isTauri=${this._isTauri} shellMode=${this._shellMode} url='${this._serverUrl}' __TAURI__=${!!window.__TAURI__}`);
        // In Tauri mode, onboarding_get_server_url (backed by EncryptedSharedPreferences
        // on Android) is the source of truth for the server URL. The JWT lives
        // in localStorage and is populated by the server's login form; we do NOT
        // persist the JWT natively any more — onboarding only collects the URL.
        if (this._hasTauriHost && this._hostInvoke && !this._shellInfo?.profile?.direct) {
            try {
                const url = await this._hostInvoke('onboarding_get_server_url');
                if (url) {
                    this._rememberServerRoot(String(url).replace(/\/+$/, ''));
                } else {
                    // desktop.json has no URL — check localStorage for migration
                    const lsUrl = localStorage.getItem('omt_server_url');
                    if (lsUrl) {
                        // Migrate: persist existing URL to desktop.json
                        try {
                            await this._hostInvoke('onboarding_validate_server_url', { url: lsUrl });
                            this._serverUrl = lsUrl;
                        } catch (e) {
                            if (/^omts version endpoint (?:connection error:|returned (?:429|5\d\d)\b)/i.test(String(e))) {
                                this._showStartupLoading('startup_auth_unavailable');
                                return;
                            }
                            this._serverUrl = '';
                            this._jwtToken = null;
                            localStorage.removeItem('omt_server_url');
                            localStorage.removeItem('omt_jwt_token');
                        }
                    } else {
                        this._serverUrl = '';
                        this._jwtToken = null;
                    }
                }
            } catch (e) {
                // A transient IPC failure (e.g. a cold-start bridge timing race)
                // must NOT wipe the cached URL — that would force the user to
                // re-enter it on every restart. Fall back to the last-known URL
                // from localStorage; only an explicit native "URL invalid"
                // verdict (onboarding_validate_server_url rejection) clears it.
                this._serverUrl = localStorage.getItem('omt_server_url') || '';
            }
        }
        if (this._shellInfo?.mobile_workspace_accounts && !this._mobileProfileDraft && this._serverUrl) {
            try {
                if (!this._jwtToken) {
                    const restored = await this._hostInvoke('mobile_profile_restore_legacy_auth', { acknowledged: false });
                    if (restored) {
                        localStorage.setItem('omt_jwt_token', restored);
                        this._jwtToken = restored;
                    }
                }
                if (this._jwtToken) await this._hostInvoke('mobile_profile_restore_legacy_auth', { acknowledged: true });
            } catch (_) {}
        }
        this._dbg(`[3] after cfg: url='${this._serverUrl}'`);
        this._consumeOAuthReturnUrlState();
        // CDP Debug API activation
        const urlCdp = new URLSearchParams(location.search).has('cdp');
        if (this._debug || urlCdp) {
            this._initCdpApi();
        }
        this._warnLegacyKnownHosts();
        this._storeWorkspaceTrust?.();
        if ((window.__OMT_NORMAL_WINDOW__ === 'main'
            || (this._shellInfo?.desktop_shell && this._shellInfo?.multi_profile))
            && this._hostInvoke) {
            await this._loadWorkspaceProfiles();
            this._workspaceProfileUnlisten = window.__omtListenEvent?.('workspace-profiles-changed', async () => {
                await this._syncOwnShellProfile();
                await this._loadWorkspaceProfiles();
                if (this._untrustedCatalogDeviceIds?.size) {
                    const liveProfiles = new Set((this._workspaceProfiles || []).map(p => p?.id).filter(Boolean));
                    let pruned = false;
                    for (const id of Array.from(this._untrustedCatalogDeviceIds)) {
                        const tilde = id.indexOf('~');
                        if (tilde > 0 && !liveProfiles.has(id.slice(0, tilde))) {
                            this._untrustedCatalogDeviceIds.delete(id);
                            pruned = true;
                        }
                    }
                    if (pruned) this.renderSessionList?.();
                }
                this._updateWorkspaceAccountMenu();
                this._refreshAddDeviceAccountsIfOpen?.();
                if (document.getElementById('terminalView')?.style.display === 'block') {
                    void this.fetchDevices(false);
                    void this.fetchSessions();
                    void this.fetchAllDevices();
                }
            });
        }
        if (this._shellInfo?.local_direct_devices) {
            await this._loadWorkspaceProfiles();
        }
        const localOnly = !this._serverUrl && !this._shellInfo?.profile?.direct
            && (this._shellInfo?.workspace_first
                || this._workspaceProfiles?.some(item => item.direct_device));
        // In Tauri mode, prompt for server URL if no connection is configured.
        if (this._isTauri && !localOnly && !this._serverUrl && !this._shellInfo?.profile?.direct) {
            this._dbg('[4] showing server URL config');
            this._hideStartupLoading();
            this._showServerUrlConfig();
            return;
        }
        if (localOnly || this._shellInfo?.profile?.direct) {
            this._workspacePrimaryUnavailable = !!localOnly;
            this._cryptoReady = true;
            this._startupAuthReady = true;
            this.showTerminal();
        } else {
            await this._completePendingNativeOAuthCallback();
            await this._prepareSessionSnapshot?.();
            this._startupAuthReady = true;
            await this._verifyStartupAuth();
        }
        // Finalize soft-keyboard state at end of init (defensive — the
        // showTerminal / showLogin calls above already invoke this helper,
        // but doing it here too ensures we never leak the bar across a
        // reload path that bypasses both).
        this._updateSoftKeyboardVisibility();
        // Agent is experimental and disabled until opted in from Settings →
        // Agent; reflect that in the header entry (optional-call: harnesses
        // may load app.js without agent_panel.js).
        this._updateAgentEntryVisibility?.();
        // In-app shortcut dispatcher + effective-binding hints + the omtn
        // global show/hide hotkey push (all optional-call for harnesses).
        this._installShortcutDispatcher?.();
        this._shortcutRefreshHints?.();
        void this._shortcutApplyGlobalBinding?.();
        // Restore vibe mode preference + auto-grow the inputbox textarea
        const vibeCb = document.getElementById('oiVibeMode');
        if (vibeCb) {
            vibeCb.checked = localStorage.getItem('vibeMode') === '1';
            vibeCb.addEventListener('change', () => {
                localStorage.setItem('vibeMode', vibeCb.checked ? '1' : '0');
            });
        }
        const oiTa = document.getElementById('oiTextarea');
        if (oiTa) {
            oiTa.addEventListener('input', () => this._resizeInputbox?.());
            // Enter stays a plain newline inside the textarea; the explicit
            // send chords are Ctrl+Enter and Alt+Enter (both, since Alt is
            // easier on macOS keyboards without a right Ctrl).
            oiTa.addEventListener('keydown', (ev) => {
                if (ev.key !== 'Enter' || !(ev.ctrlKey || ev.metaKey || ev.altKey)) return;
                if (ev.shiftKey) return;
                ev.preventDefault();
                this.sendInputbox();
            });
            this._resizeInputbox?.();
            this._refreshInputboxPlaceholder?.();
        }
    }

    _retryStartupAuth() {
        if (this._startupAuthReady) return this._verifyStartupAuth();
        window.location.reload();
    }

    _clearStartupAuthRetry() {
        this._startupAuthPendingRetry = false;
        this._startupAuthRetryCount = 0;
        if (this._startupAuthRetryTimer) {
            clearTimeout(this._startupAuthRetryTimer);
            this._startupAuthRetryTimer = null;
        }
    }

    _scheduleStartupAuthRetry() {
        this._installNetworkRecoveryListeners();
        this._startupAuthPendingRetry = true;
        if (this._mobilePaused || this._startupAuthRetryTimer) return;
        const delays = [5000, 10000, 20000, 30000];
        const idx = Math.min(this._startupAuthRetryCount || 0, delays.length - 1);
        this._startupAuthRetryCount = (this._startupAuthRetryCount || 0) + 1;
        this._startupAuthRetryTimer = setTimeout(() => {
            this._startupAuthRetryTimer = null;
            if (!this._startupAuthPendingRetry) return;
            void this._verifyStartupAuth();
        }, delays[idx]);
    }

    _clearPrimaryAccountRecovery() {
        this._workspacePrimaryOffline = false;
        this._primaryRecoveryCount = 0;
        if (this._primaryRecoveryTimer) {
            clearTimeout(this._primaryRecoveryTimer);
            this._primaryRecoveryTimer = null;
        }
    }

    _schedulePrimaryAccountRecovery() {
        this._installNetworkRecoveryListeners();
        if (!this._workspacePrimaryOffline || !this._serverUrl) return;
        if (this._mobilePaused || this._primaryRecoveryTimer) return;
        const delays = [5000, 10000, 20000, 30000];
        const idx = Math.min(this._primaryRecoveryCount || 0, delays.length - 1);
        this._primaryRecoveryCount = (this._primaryRecoveryCount || 0) + 1;
        this._primaryRecoveryTimer = setTimeout(() => {
            this._primaryRecoveryTimer = null;
            void this._attemptPrimaryAccountRecovery();
        }, delays[idx]);
        this._refreshSnapshotNotices?.();
    }

    _offlineRecoveryCatalogsSettled() {
        // Wait until no device catalog is currently failing before committing
        // a split-layout restore that would prune panes whose devices have not
        // yet reconnected to the relay.
        return !(this._deviceCatalogFailed && this._deviceCatalogFailed.size > 0);
    }

    _tryReplayPendingOfflineRecovery() {
        const pending = this._pendingOfflineRecovery;
        if (!pending) return;
        if (this.currentSessionId || this._splitView) {
            this._pendingOfflineRecovery = null;
            return;
        }
        if (pending.splitWindow) {
            if (!this._offlineRecoveryCatalogsSettled()) return;
            this._pendingOfflineRecovery = null;
            void this._startSplitView?.(true);
            return;
        }
        if (pending.deepLinkSid) {
            if (this.sessions.some(s => s.id === pending.deepLinkSid)) {
                this._pendingOfflineRecovery = null;
                this.connectTerminal(pending.deepLinkSid);
            }
            return;
        }
        // Take the deferred reload workspace NOW that primary auth & _userId
        // are valid, so the account-scoped layout key matches.
        if (pending.deferReloadWorkspace && !pending.reloadWorkspace) {
            pending.deferReloadWorkspace = false;
            pending.reloadWorkspace = this._takeWorkspaceForReload?.() || null;
        }
        if (pending.reloadWorkspace?.mode === 'normal'
            && pending.reloadWorkspace.scope === this._splitLayoutKey?.()) {
            if (this.sessions.some(s => s.id === pending.reloadWorkspace.sid)) {
                this._pendingOfflineRecovery = null;
                this.connectTerminal(pending.reloadWorkspace.sid);
            }
            return;
        }
        if (pending.reloadWorkspace?.mode === 'split'
            && pending.reloadWorkspace.scope === this._splitLayoutKey?.()
            && this._canEnterSplitView?.()) {
            if (!this._offlineRecoveryCatalogsSettled()) return;
            const id = pending.reloadWorkspace.layoutId;
            if (this._splitRestoreMobileWorkspace?.({
                ids: pending.reloadWorkspace.mobileViews,
                active: id,
                normal: pending.reloadWorkspace.normal,
            })) {
                this._pendingOfflineRecovery = null;
                return;
            }
            if (id === 'normal') {
                if (this._splitSession?.(pending.reloadWorkspace.normal)) {
                    this._pendingOfflineRecovery = null;
                    this.connectTerminal(pending.reloadWorkspace.normal);
                }
                return;
            }
            const saved = this._splitReadLayout?.(this._splitLayoutKey(id));
            if (saved) {
                this._pendingOfflineRecovery = null;
                this._enterSplitView(saved, id, { inPlace: pending.reloadWorkspace.inPlace === true });
            }
            return;
        }
        if (pending.wantNormalRestore) {
            if (pending.restoring || !this._offlineRecoveryCatalogsSettled()) return;
            pending.restoring = true;
            const splitRestored = !pending.restoredNormal
                ? this._splitRestoreOnLogin?.(Promise.resolve(true))
                : null;
            Promise.resolve(splitRestored).then(() => {
                pending.restoring = false;
                if (pending !== this._pendingOfflineRecovery) return;
                if (this._splitView || this.currentSessionId) {
                    this._pendingOfflineRecovery = null;
                    return;
                }
                const key = this._normalSessionStorageKey?.();
                if (key) {
                    this._restoreRememberedNormalSession(key);
                    if (this.currentSessionId) this._pendingOfflineRecovery = null;
                }
            });
        }
    }

    async _attemptPrimaryAccountRecovery() {
        if (!this._workspacePrimaryOffline || !this._serverUrl || this._primaryRecoveryInFlight) return;
        if (this._primaryRecoveryTimer) {
            clearTimeout(this._primaryRecoveryTimer);
            this._primaryRecoveryTimer = null;
        }
        this._primaryRecoveryInFlight = true;
        this._refreshSnapshotNotices?.();
        const ac = new AbortController();
        let timeout;
        let valid = null;
        try {
            valid = await Promise.race([
                this.testAuth(() => this._workspacePrimaryOffline === true && !ac.signal.aborted,
                    { signal: ac.signal, retryUnavailable: true }),
                new Promise(resolve => {
                    timeout = setTimeout(() => {
                        ac.abort();
                        resolve(null);
                    }, 8000);
                }),
            ]);
        } catch (_) {
            valid = null;
        } finally {
            clearTimeout(timeout);
            this._primaryRecoveryInFlight = false;
            this._refreshSnapshotNotices?.();
        }
        if (valid === true) {
            this._clearPrimaryAccountRecovery?.();
            this._workspacePrimaryUnavailable = false;
            this._deviceCatalogBackoff?.clear();
            this._expireAllDeviceMuxCatalogs?.();
            this._updateWorkspaceAccountMenu?.();
            this._syncPrefsFromServer?.({ force: true });
            this._startPrimaryJwtRenewLoop?.();
            if (document.getElementById('terminalView')?.style.display === 'block') {
                // Older snapshots learn the layout scope only after authentication.
                if (this._splitHasCachedSessions?.()) this._tryReplayPendingOfflineRecovery?.();
                // Once auth identifies the account, a normal mobile workspace
                // can display its cached session while other devices connect.
                const pending = this._pendingOfflineRecovery;
                if (this._shellInfo?.mobile_shell && pending?.wantNormalRestore
                    && !this._splitRestoreOnLoginEnabled?.() && !this.currentSessionId && !this._splitView) {
                    try {
                        const normalSessionKey = this._normalSessionStorageKey();
                        const sid = normalSessionKey && localStorage.getItem(normalSessionKey);
                        if (sid && !sessionStorage.getItem('omt_workspace_reload')
                            && this.sessions.some(s => s.id === sid && s._cachedAt)) {
                            this._resumeWindowSession({ sid, scope: this._splitLayoutKey() });
                        }
                    } catch (_) { /* Storage can be unavailable in a WebView. */ }
                }
                // fetchAllDevices updates both device lists. Don't wait for
                // signed name verification to resume a ready session.
                void this.fetchAllDevices();
                void this.fetchSessions().then(sessionsOk => {
                    if (sessionsOk) this._tryReplayPendingOfflineRecovery?.();
                });
            }
            return;
        }
        if (valid === false) {
            this._sessionsRequestSeq = (this._sessionsRequestSeq || 0) + 1;
            this._forgetPrimarySnapshot?.();
            this._workspacePrimaryAuthExpired = true;
            this.disconnectPrimaryProfileTerminals?.();
            this.renderSessionList?.();
            this.renderDeviceList?.();
            // Definitive 401/logged-out — stop auto-retrying until the user signs in.
            this._clearPrimaryAccountRecovery?.();
            this._workspacePrimaryUnavailable = true;
            this._syncWorkspaceAuth(null);
            this._updateWorkspaceAccountMenu?.();
            return;
        }
        if (this._workspacePrimaryOffline) {
            this._schedulePrimaryAccountRecovery();
        }
    }

    _mobileShell() {
        return ['ios', 'android'].includes(this._shellInfo?.platform);
    }

    // Park transports without sending a detach, cancel or close-session request.
    _mobileTransition() {
        if (!this._mobileShell()) return;
        const hidden = document.hidden || this._nativeStopped === true;
        const offline = navigator.onLine === false;
        const phase = offline ? 'offline' : hidden ? 'hidden' : 'visible';
        if (phase === this._mobilePhase) return;
        const initial = !this._mobilePhase;
        this._mobilePhase = phase;
        const epoch = this._mobileEpoch = (this._mobileEpoch || 0) + 1;
        clearTimeout(this._mobileParkTimer);
        this._mobilePaused = phase !== 'visible';
        if (this._mobilePaused) {
            clearInterval(this.refreshTimer);
            clearInterval(this._primaryJwtRenewTimer);
            this.refreshTimer = this._primaryJwtRenewTimer = null;
            clearTimeout(this._startupAuthRetryTimer);
            clearTimeout(this._primaryRecoveryTimer);
            this._startupAuthRetryTimer = this._primaryRecoveryTimer = null;
            for (const [sid, entry] of Object.entries(this.terminals || {})) {
                this._stopNodeRequery?.(entry);
                this._stopReconnectCountdownTicker?.(sid, entry);
                clearTimeout(entry.reconnectTimer);
                entry.reconnectTimer = null;
                entry._relayPathProbe?.cancel();
            }
            const park = () => {
                if (epoch !== this._mobileEpoch || !this._mobilePaused) return;
                // Don't interrupt a user-initiated transfer for the grace timer.
                if (!offline && this._mobileTransferActive()) {
                    this._mobileParkAfterTransfer = park;
                    return;
                }
                this._mobileParkAfterTransfer = null;
                this._closeAllDeviceMuxes?.('mobile sleep');
                for (const entry of Object.values(this.terminals || {})) {
                    if (entry.ws && entry.ws.readyState < 2) {
                        try { entry.ws.close(1000, 'mobile sleep'); } catch (_) {}
                    }
                }
            };
            if (offline || this._shellInfo.platform === 'ios') park();
            else this._mobileParkTimer = setTimeout(park, 30000);
            return;
        }
        this._mobileParkAfterTransfer = null;
        if (initial) return; // Normal startup owns the initial attach and refresh.
        if (this._mobileRefresh && this._userId) {
            this.refreshTimer ||= setInterval(this._mobileRefresh, 5000);
            this._startPrimaryJwtRenewLoop?.();
        }
        const entries = Object.entries(this.terminals || {});
        let delay = 0;
        let hasPageEntry = false;
        for (const [sid, entry] of entries) {
            if (!entry) continue;
            if (entry.isPage || this._isPageSession?.(sid)) {
                hasPageEntry = true;
                continue;
            }
            const resume = () => {
                if (epoch !== this._mobileEpoch || this.terminals?.[sid] !== entry
                    || entry.ended || entry.detaching || entry.userDetached || entry.paywallDetached
                    || entry.quotaBlocked || entry.snapshotPreview || entry.ws || entry.reconnectTimer) return;
                this._startReconnectAttempt(sid, entry);
                this._attachSession(sid);
            };
            if (this.currentSessionId === sid || this._splitPane?.(sid)) resume();
            else setTimeout(resume, Math.min(3000, delay += 200));
        }
        if (hasPageEntry) this._schedulePageBoundsSync?.();
    }

    _mobileTransferActive() {
        return !!this._mobileUploads || Array.from(this._downloadTasks?.values() || []).some(t => !t.terminalState);
    }


    _installNetworkRecoveryListeners() {
        if (this._networkRecoveryInstalled || typeof window === 'undefined') return;
        this._networkRecoveryInstalled = true;
        const onRecover = (reason) => {
            this._mobileTransition?.();
            if (this._mobilePaused) return;
            if (reason === 'visible' && typeof document !== 'undefined' && document.hidden) {
                this._shortenIdleDeviceMuxes?.();
                return;
            }
            this._deviceCatalogBackoff?.clear();
            this._expireAllDeviceMuxCatalogs?.();
            this._resumePeerKeepalive?.();
            if (this._startupAuthPendingRetry) {
                if (this._startupAuthRetryTimer) {
                    clearTimeout(this._startupAuthRetryTimer);
                    this._startupAuthRetryTimer = null;
                }
                this._startupAuthRetryCount = 0;
                void this._verifyStartupAuth();
                return;
            }
            if (this._workspacePrimaryOffline) {
                this._primaryRecoveryCount = 0;
                void this._attemptPrimaryAccountRecovery();
                // Independent accounts can refresh while primary auth is pending.
                if (!this._workspaceProfiles?.length) return;
            }
            if (document.getElementById('terminalView')?.style.display === 'block') {
                void this._maybeRenewPrimaryJwt?.();
                void this.fetchSessions();
                void this.fetchAllDevices();
            }
        };
        window.addEventListener('online', () => onRecover('online'));
        window.addEventListener('offline', () => this._mobileTransition?.());
        window.addEventListener('omt:mobile-visible', ev => {
            this._nativeStopped = !ev.detail;
            if (ev.detail && this._mobilePaused) onRecover('resume');
            else this._mobileTransition?.();
        });
        if (typeof document !== 'undefined') {
            document.addEventListener('visibilitychange', () => onRecover('visible'));
        }
    }

    async _verifyStartupAuth() {
        if (this._startupAuthAttempt) return;
        const profileLogin = new URLSearchParams(location.search).has('profileLogin');
        const restoredSnapshot = !profileLogin && this._primarySnapshot
            && this._restoreSessionSnapshot?.();
        // On workspace-first mobile shells, never block startup behind the full-screen
        // login spinner while verifying auth: enter the workspace immediately so the
        // last cached session or Agent view restores first, and verify auth async.
        const asyncMobileWorkspace = !profileLogin && this._shellInfo?.workspace_first === true
            && (this._shellInfo?.mobile_shell === true
                || Boolean(this._jwtToken)
                || Boolean(this._workspaceProfiles?.length)
                || Boolean(this._agentReadUiState?.()?.open));
        if (restoredSnapshot || asyncMobileWorkspace) {
            if (!restoredSnapshot) this._restoreSessionSnapshot?.();
            // Reuse offline startup recovery. Only a verified account can
            // fetch remote rows or attach a primary session.
            this._workspacePrimaryOffline = this._workspacePrimaryUnavailable = true;
            this._cryptoReady = true;
            this._installNetworkRecoveryListeners();
            this.showTerminal();
            void this._attemptPrimaryAccountRecovery();
            return;
        }
        const attempt = this._startupAuthAttempt = new AbortController();
        this._showStartupLoading();
        let timeout;
        let valid;
        try {
            valid = await Promise.race([
                this.testAuth(() => this._startupAuthAttempt === attempt && !attempt.signal.aborted,
                    { signal: attempt.signal, retryUnavailable: true }),
                new Promise(resolve => {
                    timeout = setTimeout(() => {
                        attempt.abort();
                        resolve(null);
                    }, 10000);
                }),
            ]);
        } finally {
            clearTimeout(timeout);
            this._startupAuthAttempt = null;
        }
        if (!valid && !new URLSearchParams(location.search).has('profileLogin')
            && (this._shellInfo?.workspace_first || this._workspaceProfiles?.length)) {
            if (valid === false) {
                this._clearPrimaryAccountRecovery?.();
                this._syncWorkspaceAuth(null);
                this._workspacePrimaryAuthExpired = true;
            } else if (this._serverUrl) {
                this._workspacePrimaryOffline = true;
                this._schedulePrimaryAccountRecovery();
            }
            this._clearStartupAuthRetry();
            this._workspacePrimaryUnavailable = true;
            this._cryptoReady = true;
            this.showTerminal();
            return;
        }
        this._clearPrimaryAccountRecovery?.();
        this._workspacePrimaryUnavailable = false;
        this._workspacePrimaryAuthExpired = false;
        if (valid === null || attempt.signal.aborted) {
            this._showStartupLoading('startup_auth_unavailable');
            this._scheduleStartupAuthRetry();
            return;
        }
        this._clearStartupAuthRetry();
        if (!valid) {
            this.showLogin();
            return;
        }
        if (!this._nativeIdentityBridge && !this._isTauri && !this.cryptoReady && localStorage.getItem('omt_identity')) {
            if (this._isIdentityEncrypted()) {
                this._hideStartupLoading();
                document.getElementById('unlockView').style.display = 'flex';
                this._bindLoginInput('unlockPassword', 'unlockBtn');
                return;
            }
            this._loadIdentity();
        } else if (this._isTauri || this._nativeIdentityBridge) {
            this._cryptoReady = true;
        }
        this.showTerminal();
    }

    async testAuth(guard = null, { signal, retryUnavailable = false } = {}) {
        const account = this._identityAccountCtxGen;
        const server = this._serverUrl;
        const token = this._jwtToken;
        const current = () => !signal?.aborted && (!guard || guard())
            && account === this._identityAccountCtxGen && server === this._serverUrl && token === this._jwtToken;
        try {
            const resp = await this._fetch('/auth/status', { signal });
            if (!current()) return false;
            if (!resp.ok) {
                if (retryUnavailable && resp.status !== 401) return null;
                this._clearVerifiedAccountContext?.();
                return false;
            }
            const data = await resp.json();
            if (!current()) return false;
            if (retryUnavailable && data?.user_id == null) return null;
            this._userId = data.user_id;
            this._username = data.username;
            this._role = data.role;
            if (data.user_id == null) {
                this._clearVerifiedAccountContext?.();
            } else {
                this._workspacePrimaryUnavailable = false;
                this._workspacePrimaryAuthExpired = false;
                this._setVerifiedAccountContext?.(data.user_id);
                if (this._jwtToken && this._primarySnapshot?.token !== this._jwtToken) await this._prepareSessionSnapshot?.();
                if (this._jwtToken) this._syncWorkspaceAuth(this._jwtToken);
            }
            return true;
        } catch {
            if (!current()) return false;
            if (retryUnavailable) return null;
            this._clearVerifiedAccountContext?.();
            return false;
        }
    }

    _startPrimaryJwtRenewLoop() {
        if (this._mobilePaused) return;
        if (!this._primaryJwtRenewTimer) {
            this._primaryJwtRenewTimer = setInterval(() => {
                void this._maybeRenewPrimaryJwt();
            }, 12 * 3600 * 1000);
        }
        void this._maybeRenewPrimaryJwt();
    }

    async _maybeRenewPrimaryJwt({ force = false } = {}) {
        if (this._primaryJwtRenewInFlight) return;
        if (this._mobileProfileDraft || this._workspacePrimaryUnavailable || !this._userId) return;
        if (this._shellInfo?.profile?.direct) return;
        const now = Date.now();
        const minIntervalMs = 6 * 3600 * 1000;
        if (!force && this._lastPrimaryJwtRenewAt && (now - this._lastPrimaryJwtRenewAt) < minIntervalMs) {
            return;
        }
        this._primaryJwtRenewInFlight = true;
        this._lastPrimaryJwtRenewAt = now;
        const ctxGen = this._identityAccountCtxGen || 0;
        const prevToken = this._jwtToken;
        // Only an answer from the server earns the 6h throttle. A resume
        // usually fires before the network is back; stamping that failure
        // would skip every later resume until the app is closed again.
        let answered = false;
        try {
            if (this._usesNativeJwtAuth?.()) {
                if (!prevToken) { answered = true; return; }
                const resp = await this._fetch('/api/v1/auth/renew', { method: 'POST' });
                if (!resp.ok) return;
                answered = true;
                const data = await resp.json().catch(() => null);
                if ((this._identityAccountCtxGen || 0) !== ctxGen || this._jwtToken !== prevToken) return;
                if (typeof data?.token === 'string' && data.token) {
                    this._jwtToken = data.token;
                    let isSessionOauth = false;
                    try {
                        isSessionOauth = Boolean(sessionStorage.getItem('omt_oauth_jwt_token') === prevToken);
                    } catch (_) {}
                    try {
                        if (isSessionOauth) {
                            sessionStorage.setItem('omt_oauth_jwt_token', data.token);
                        } else {
                            this._persistPrimaryToken(data.token);
                        }
                    } catch (_) {}
                    this._syncWorkspaceAuth(data.token);
                    const storageKey = this._primarySnapshot?.key;
                    await this._prepareSessionSnapshot?.();
                    if (this._primarySnapshot && storageKey !== this._primarySnapshot.key) {
                        this._migrateAcpDraftScope?.(storageKey, this._primarySnapshot.key);
                        this._saveSessionSnapshot?.();
                        if (storageKey) localStorage.removeItem(storageKey);
                    }
                }
            } else {
                // Cookie sessions renew via HttpOnly Set-Cookie on /auth/status.
                answered = await this.testAuth(() => (this._identityAccountCtxGen || 0) === ctxGen) === true;
            }
        } catch (_) {
            // Best-effort renewal; next foreground resume or interval will retry.
        } finally {
            this._primaryJwtRenewInFlight = false;
            // Failed: allow a retry after one minute instead of six hours.
            if (!answered && this._lastPrimaryJwtRenewAt === now) {
                this._lastPrimaryJwtRenewAt = now - minIntervalMs + 60 * 1000;
            }
        }
    }

    _handleExpiredAccountRelogin(profileId = 'default') {
        if (!profileId || profileId === 'default') {
            this.showLogin();
            return;
        }
        if (this._shellInfo?.mobile_workspace_accounts) {
            void this._hostInvoke('omtn_reconfigure', { profileId }).catch((err) => {
                if (!/cancelled by user|declined/i.test(String(err?.message || err))) {
                    this.showMessage(this.t('accounts_modal_title'), String(err?.message || err), 'error');
                }
            });
            return;
        }
        if (this._shellInfo?.desktop_shell) {
            void this._hostInvoke('open_profile_switcher').catch(() => {});
            return;
        }
        this.showLogin();
    }

    // Drop a plain-browser remote-API config and reload into same-origin
    // mode (fresh constructor + probe). Escape hatch for a mis-set URL.
    _resetServerUrl() {
        this._serverUrlProbe?.abort();
        this._forgetLoginMethods();
        this._jwtToken = null;
        this._clearVerifiedAccountContext?.();
        localStorage.removeItem('omt_server_url');
        localStorage.removeItem('omt_jwt_token');
        sessionStorage.removeItem('omt_oauth_jwt_token');
        window.__omtReloadDiag?.navIntent('reset-server-url', '/');
        window.location.replace((this._deducedPrefix() || '') + '/');
    }

    _serverUrlHelpLink() {
        return `<a class="server-url-help" href="https://ohmyterm.com/getting-started.html#server"
            target="_blank" rel="noopener noreferrer" data-act="server-url-help">${this.tHtml('server_url_help')} <span aria-hidden="true">↗</span></a>`;
    }

    _showServerUrlConfig({ fromLogin = false } = {}) {
        if (fromLogin && this._mobileProfileDraft) return this._openProfileSetup('account');
        if (fromLogin) this._retireLogin();
        const username = document.getElementById('loginUsername')?.value;
        document.getElementById('terminalView').style.display = 'none';
        const settingsView = document.getElementById('settingsView');
        const mainArea = document.getElementById('mainArea');
        const helpView = document.getElementById('helpView');
        this._agentSettingsCancelProbe?.();
        if (settingsView) settingsView.style.display = 'none';
        if (mainArea) mainArea.style.display = 'none';
        if (helpView) helpView.style.display = 'none';
        this._settingsActive = false;
        this._helpActive = false;
        this._hideStartupLoading();
        const container = document.getElementById('loginView');
        container.style.display = 'flex';
        this._updateSoftKeyboardVisibility();
        container.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`<div class="login-box server-config-box">
            <h2>Oh My Term</h2>
            <p>${this.tHtml('tauri_connect_desc')}</p>
            <div class="server-config-field">
                <div class="server-config-heading">
                    <label for="serverUrlInput">${this.tHtml('tauri_server_url')}</label>
                    ${this._serverUrlHelpLink()}
                </div>
                <input id="serverUrlInput" type="url" inputmode="url" autocapitalize="none" spellcheck="false" autocorrect="off" placeholder="https://example.org"
                    class="login-input" aria-describedby="serverUrlHint"
                    value="${this.escAttr(this._serverUrl || localStorage.getItem('omt_server_url') || '')}">
                <div class="server-config-actions">
                    <button id="serverUrlBtn" class="login-btn" data-act="server-url-save">${this.tHtml('tauri_connect')}</button>
                    ${fromLogin ? `<button type="button" class="login-btn secondary" id="serverUrlBack">${this.tHtml('back_to_login')}</button>` : ''}
                </div>
                <div id="serverUrlError" class="server-config-error" role="alert" style="display:none"></div>
                <div id="serverUrlHint" class="server-url-hint">${this.tHtml('server_url_help_hint')}</div>
            </div>
            ${(!this._hasTauriHost && localStorage.getItem('omt_server_url')) ? `<button type="button" class="login-btn secondary" data-act="server-url-reset">${this.tHtml('server_config_use_same_origin')}</button>` : ''}
        </div>`);
        const back = document.getElementById('serverUrlBack');
        if (back) {
            back.onclick = () => {
                this._serverUrlProbe?.abort();
                this.showLogin();
                if (username) document.getElementById('loginUsername').value = username;
                container.querySelector('.login-server-config')?.focus();
            };
            back.closest('.login-box').onkeydown = event => {
                if (event.key !== 'Escape' || event.isComposing || event.keyCode === 229) return;
                event.preventDefault();
                back.click();
            };
        }
        this._bindLoginInput('serverUrlInput', 'serverUrlBtn');
        document.getElementById('serverUrlInput').focus();
    }

    async _probeLoginServer(url, input) {
        const check = new AbortController();
        this._serverUrlProbe = check;
        const cancel = () => check.abort();
        const timedOut = () => new Error(this.t('server_probe_timeout', { seconds: this._authRequestTimeoutMs / 1000 }));
        input.addEventListener('input', cancel, { once: true });
        const timer = setTimeout(cancel, this._authRequestTimeoutMs);
        try {
            const resp = await fetch(url + '/api/v1/version', {
                cache: 'no-store', credentials: 'omit', signal: check.signal,
            });
            if (!resp.ok) throw new Error(this.t('tauri_server_returned', { status: resp.status }));
            const version = await resp.json().catch(() => null);
            if (check.signal.aborted) throw timedOut();
            if (typeof version?.project_version !== 'string' || typeof version.protocol_version !== 'string') {
                throw new Error(this.t('server_version_invalid'));
            }
        } catch (error) {
            if (check.signal.aborted) throw timedOut();
            throw error;
        } finally {
            input.removeEventListener('input', cancel);
            clearTimeout(timer);
            if (this._serverUrlProbe === check) this._serverUrlProbe = null;
        }
    }

    async _saveServerUrl() {
        const btn = document.getElementById('serverUrlBtn');
        if (!btn || btn.disabled) return;
        const input = document.getElementById('serverUrlInput');
        const errEl = document.getElementById('serverUrlError');
        const raw = input.value;
        const showError = message => {
            errEl.textContent = message;
            errEl.style.display = 'block';
            errEl.scrollIntoView?.({ block: 'nearest' });
        };
        if (!raw.trim()) return showError(this.t('tauri_server_url_required'));
        let root;
        try { root = new URL(raw.trim()); } catch { return showError(this.t('server_address_invalid')); }
        if (!/^https?:$/.test(root.protocol)) return showError(this.t('server_address_invalid'));
        if (root.username || root.password) return showError(this.t('native_error_server_url_has_credentials'));
        if (root.href.includes('#')) return showError(this.t('native_error_server_url_has_fragment'));
        if (root.href.includes('?')) return showError(this.t('native_error_server_url_has_query'));
        let url = root.href.replace(/\/+$/, '');
        const controls = input.closest('.login-box')?.querySelectorAll('input, button') || [btn];
        const lock = busy => { for (const control of controls) control.disabled = busy; };
        btn.disabled = true;
        btn.textContent = this.t('tauri_connecting');
        errEl.style.display = 'none';
        try {
            if (this._hasTauriHost && this._hostInvoke) {
                lock(true);
                await this._hostInvoke('onboarding_validate_server_url', { url });
                if (this._shellMode) {
                    const savedUrl = await this._hostInvoke('onboarding_get_server_url');
                    if (savedUrl) url = String(savedUrl).replace(/\/+$/, '');
                }
            } else {
                await this._probeLoginServer(url, input);
                if (!btn.isConnected) return;
                lock(true);
            }
            this._rememberServerRoot(url);
            this._clearVerifiedAccountContext?.();
            this._forgetLoginMethods();
            btn.textContent = this.t('tauri_connected');
            if (this._shellMode) {
                // Reload local assets to pin connect-src to the new server.
                if (this._localAssets) window.location.reload();
                else window.location.replace(url);
                return;
            }
            const check = new AbortController();
            const timer = setTimeout(() => check.abort(), this._authRequestTimeoutMs);
            const active = () => btn.isConnected && this._serverUrl === url;
            const valid = await this.testAuth(active, { signal: check.signal }).finally(() => clearTimeout(timer));
            if (!active()) return;
            if (valid) {
                if (this._isTauri) this._cryptoReady = true;
                document.getElementById('loginView').style.display = 'none';
                this.showTerminal();
            } else {
                this.showLogin();
            }
        } catch (error) {
            if (!btn.isConnected) return;
            if (raw === input.value) showError(this.t('tauri_cannot_reach_server', { message: error.message || String(error) }));
            lock(false);
            btn.textContent = this.t('tauri_connect');
        }
    }

    // Layout predicate for sidebar decisions (omtn#1 bug 2): MUST stay in
    // lockstep with the CSS drawer breakpoints (`@media (max-width: 640px)`
    // and `@media (max-height: 500px) and (orientation: landscape)` in
    // styles.css). `isMobile` additionally covers wide touch shells (iPad /
    // Android tablets / foldables) whose sidebar is a side-by-side panel,
    // not a drawer — auto-collapse and drawer body-class bookkeeping key on
    // THIS instead, leaving the wide-shell sidebar to the user while ensuring
    // phones in landscape also default to a hidden drawer toggled by the
    // hamburger button. matchMedia shares the exact media query with the CSS,
    // so scrollbar-width deltas that would skew an innerWidth compare cannot
    // split JS from CSS.
    // Lives in app.js (the class root) so every test Harness that loads the
    // app source gets it for free.
    _narrowViewportQuery() {
        return '(max-width: 640px), (max-height: 500px) and (orientation: landscape)';
    }

    _getLayoutModePref() {
        try {
            const val = localStorage.getItem('omt_layout_mode');
            if (val === 'mobile' || val === 'desktop') return val;
        } catch (_) {}
        return null;
    }

    _setLayoutModePref(mode) {
        try {
            if (mode === 'mobile' || mode === 'desktop') localStorage.setItem('omt_layout_mode', mode);
            else localStorage.removeItem('omt_layout_mode');
        } catch (_) {}
    }

    _autoNarrowViewport() {
        try {
            const mq = window.matchMedia(this._narrowViewportQuery());
            if (mq && typeof mq.matches === 'boolean') return mq.matches;
        } catch (_) { /* fall through to the dimension compare */ }
        // Fallback for engines without matchMedia (and jsdom test rigs):
        // the same breakpoint as a width/height compare.
        return window.innerWidth <= 640
            || (window.innerHeight > 0 && window.innerHeight <= 500 && window.innerWidth > window.innerHeight);
    }

    isNarrowViewport() {
        const pref = this._getLayoutModePref?.();
        if (pref === 'mobile') return true;
        if (pref === 'desktop') return false;
        return this._autoNarrowViewport();
    }

    async _openProfileSetup(startWith) {
        try {
            if (this._shellInfo?.mobile_workspace_accounts && startWith === 'account') {
                await this._hostInvoke('omtn_reconfigure', { profileId: '' });
            } else if (this._shellInfo?.mobile_workspace_accounts && !startWith) {
                await this._openMobileProfiles();
            } else if (this.canSwitchServerProfile?.()) {
                await this.openProfileSwitcher(startWith);
            } else {
                await this._hostInvoke('omtn_reconfigure');
            }
        } catch (error) {
            this.showToast(String(error?.message || error));
        }
    }

    async _cancelMobileProfileLogin() {
        if (this._mobileProfileFinishing) return;
        try {
            this._loginFlowSeq = (this._loginFlowSeq || 0) + 1;
            if (this._mobileProfileDraft) {
                await this._hostInvoke('mobile_profile_finish', { draftId: this._mobileProfileDraft, ...(this._shellInfo.mobile_workspace_accounts ? { token: null } : { signedIn: false }) });
            }
            window.location.replace(new URL('terminal.html', location.href).href);
        } catch (error) {
            this._showLoginError(String(error?.message || error));
        }
    }

    async _finishMobileProfileLogin() {
        if (!this._shellInfo?.workspace_first || !this._shellInfo?.mobile_shell) return;
        if (this._mobileProfileDraft) {
            const button = document.querySelector('[data-act="cancel-profile-login"]');
            const token = this._jwtToken;
            const server = this._serverUrl;
            this._mobileProfileFinishing = true;
            if (button) button.disabled = true;
            try {
                const scoped = this._shellInfo.mobile_workspace_accounts;
                const args = { draftId: this._mobileProfileDraft, ...(scoped ? { token } : { signedIn: true }) };
                await this._hostInvoke('mobile_profile_finish', args);
                if (scoped) {
                    window.location.replace(new URL('terminal.html', location.href).href);
                    return true;
                }
                this._mobileProfileDraft = null;
                localStorage.setItem('omt_server_url', server);
                localStorage.setItem('omt_jwt_token', token);
            } finally {
                this._mobileProfileFinishing = false;
                if (button) button.disabled = false;
            }
        }
        if (new URLSearchParams(location.search).has('profileLogin')) {
            history.replaceState(null, '', 'terminal.html');
        }
    }

    showLogin() {
        this._invalidatePrimarySessionMetadata?.();
        if (this._splitView || this._splitMobileViews) this._leaveSplitView({ restore: false });
        this._cancelLogoutChoice?.();
        this._clearVerifiedAccountContext?.();
        document.getElementById('terminalView').style.display = 'none';
        // The settings/help panes live INSIDE terminalView: signing out from
        // the settings pane leaves it mounted, and the next sign-in's
        // showTerminal() re-shows terminalView + mainArea while the stale
        // pane still stacks in the flex column — half terminal, half
        // settings (2026-11-15 sg field report). Tear them down here.
        const settingsView = document.getElementById('settingsView');
        const helpView = document.getElementById('helpView');
        this._agentSettingsCancelProbe?.();
        if (settingsView) settingsView.style.display = 'none';
        if (helpView) helpView.style.display = 'none';
        this._settingsActive = false;
        this._helpActive = false;
        this._hideStartupLoading();
        this._updateSoftKeyboardVisibility();
        // A remotely hosted page needs an omts address before sign-in.
        if ((this._isTauri) && !this._serverUrl) {
            document.getElementById('loginView').style.display = 'flex';
            this._showServerUrlConfig();
            return;
        }
        document.getElementById('loginView').style.display = 'flex';
        this._renderLoginForm();
        void this._consumeLoginUrlStateAndShowOauthNotice();
    }

    _consumeOAuthReturnUrlState() {
        if (this._isTauri) return;
        if (this._pendingOAuthReturnState) return this._pendingOAuthReturnState;
        const params = new URLSearchParams(location.search);
        const oauthNotice = params.get('oauth_notice');
        const settings = params.get('settings');
        if (!oauthNotice && !settings) return null;

        params.delete('oauth_notice');
        params.delete('settings');
        const nextSearch = params.toString();
        const nextUrl = location.pathname + (nextSearch ? '?' + nextSearch : '') + (location.hash || '');
        history.replaceState(null, '', nextUrl);
        this._pendingOAuthReturnState = { oauthNotice, settings };
        return this._pendingOAuthReturnState;
    }

    async _consumeLoginUrlStateAndShowOauthNotice() {
        if (this._pendingOauthError) {
            // Error text taken from the URL is attacker-writable unless the
            // page runs inside a shell (see the constructor): show a fixed
            // notice there instead of the fragment's own words.
            const fromUntrustedUrl = this._pendingOauthErrorFromUrl && !this._hasTauriHost;
            this._pendingOauthErrorFromUrl = false;
            this._showLoginError(fromUntrustedUrl ? this.t('oauth_return_untrusted') : this._pendingOauthError);
            this._pendingOauthError = null;
            return;
        }
        const pending = this._consumeOAuthReturnUrlState();
        if (!pending) return;
        if (pending.oauthNotice === 'github_not_linked') {
            this._showGithubNotLinkedOauthNotice();
            return;
        }
        // Redirected back from oauth-callback.html with a stored link
        // ticket: show the sign-in-and-auto-link guidance right away.
        if (pending.oauthNotice === 'oauth_not_linked'
            && this._peekPendingOAuthLinkTicket()) {
            const stored = this._peekPendingOAuthLinkTicket();
            // Best effort: wait for the provider list so the notice can use
            // the display name; failures fall back to the raw provider id.
            try { if (this._oauthProvidersPromise) await this._oauthProvidersPromise; } catch (_) {}
            this._showOAuthNotLinkedNotice(this._oauthDisplayName(stored.provider_id));
            return;
        }
        // gitea#24 S1: omts withheld the claimable ticket from an already-
        // authenticated browser — point the user at the manual link flow.
        if (pending.oauthNotice === 'oauth_link_via_settings') {
            this.showToast(this.t('oauth_link_via_settings_toast'), 8000);
        }
    }

    _handleOAuthReturnNotice() {
        const pending = this._pendingOAuthReturnState;
        if (!pending || !pending.oauthNotice) return;
        this._pendingOAuthReturnState = null;

        if (!['github_linked', 'oauth_linked'].includes(pending.oauthNotice)) {
            if (pending.oauthNotice === 'oauth_link_via_settings') {
                // gitea#24 S1: an already-authenticated browser exchanged an
                // unlinked identity — omts withheld the claimable ticket and
                // the user is sent through the settings-page link flow.
                this.showToast(this.t('oauth_link_via_settings_toast'), 8000);
                return;
            }
            return;
        }

        this._pendingLinkedAccountsBanner = pending.oauthNotice;
        this.showToast(this.t(pending.oauthNotice === 'github_linked'
            ? 'oauth_notice_github_linked_toast'
            : 'oauth_notice_linked_toast'), 3500);

        if (pending.settings === 'linked') {
            const settingsView = document.getElementById('settingsView');
            if (settingsView && settingsView.style.display === 'none') {
                const mainArea = document.getElementById('mainArea');
                const helpView = document.getElementById('helpView');
                if (mainArea) mainArea.style.display = 'none';
                if (helpView) helpView.style.display = 'none';
                settingsView.style.display = 'flex';
                this._settingsActive = true;
                this._helpActive = false;
                this._emitCdpEvent('navigation', { view: 'settings' });
                this._updateSoftKeyboardVisibility();
            }
            this.settingsTab('linked');
        }
    }

    _showGithubNotLinkedOauthNotice() {
        const existing = document.getElementById('oauthNoticeModal');
        if (existing) existing.remove();

        const modal = document.createElement('div');
        modal.id = 'oauthNoticeModal';
        modal.className = 'modal-overlay';
        modal.style.display = 'flex';
        modal.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`<div class="modal-content oauth-notice-modal" role="dialog" aria-modal="true">
            <h3>${this.tHtml('oauth_notice_github_not_linked_title')}</h3>
            <p class="oauth-notice-summary">${this.tHtml('oauth_notice_github_not_linked_summary')}</p>
            <ol class="oauth-notice-steps">
                <li>${this.tHtml('oauth_notice_github_not_linked_step_sign_in')}</li>
                <li>${this.tHtml('oauth_notice_github_not_linked_step_open_settings')}</li>
                <li>${this.tHtml('oauth_notice_github_not_linked_step_link_github')}</li>
                <li>${this.tHtml('oauth_notice_github_not_linked_step_try_again')}</li>
            </ol>
            <div class="oauth-notice-actions">
                <button class="modal-btn" id="oauthNoticeDismiss" type="button">${this.tHtml('oauth_notice_ok')}</button>
                <button class="modal-btn primary" id="oauthNoticePrimary" type="button">${this.tHtml('oauth_notice_go_to_sign_in')}</button>
            </div>
        </div>`);
        document.body.appendChild(modal);

        const dismiss = () => {
            modal.remove();
        };
        const focusLogin = () => {
            dismiss();
            document.getElementById('loginUsername')?.focus();
        };

        modal.querySelector('#oauthNoticeDismiss').onclick = dismiss;
        modal.querySelector('#oauthNoticePrimary').onclick = focusLogin;
        modal.querySelector('#oauthNoticePrimary')?.focus();
    }

    // One-shot link ticket issued when an OAuth login exchange verified the
    // identity but found no linked account. Survives the redirect back to
    // the sign-in page in sessionStorage; claimed automatically once the
    // visitor is authenticated (login, sign-up, or an already-valid session).
    _oauthLinkTicketKey(serverBase) {
        return 'omt_oauth_link_ticket:' + (serverBase || '').replace(/\/+$/, '');
    }

    // Per-flow nonce (gitea#24 S1 + residual R): keyed by the OAuth STATE,
    // not by the site. The callback page derives the same key from the state
    // in its URL, so it can only pick up a nonce that THIS tab stored for
    // THIS flow — a stale nonce from an abandoned flow can no longer be
    // attached to an attacker-initiated callback (site-keyed storage let it).
    _oauthFlowNonceKey(state) {
        const serverBase = this._serverUrl || window.location.origin;
        return 'omt_oauth_flow_nonce:' + serverBase.replace(/\/+$/, '') + ':' + (state || '');
    }

    _storeOAuthFlowNonce(state) {
        try {
            // Hygiene only: drop EXPIRED per-state entries for this
            // deployment. A concurrent flow's fresh entry must survive —
            // provider buttons are not globally disabled until the first
            // await resolves, so a second flow can legitimately start while
            // the first is still mid-flight (codex r2 P2-1).
            this._sweepOAuthFlowNonces();
            sessionStorage.setItem(this._oauthFlowNonceKey(state), JSON.stringify({
                nonce: this._oauthStateNonce(),
                saved_at: Date.now(),
            }));
        } catch (_) { /* storage unavailable — the flow still works, the
                         ticket it mints just cannot be claimed (fail-closed) */ }
    }

    // Lifetime of a per-flow nonce entry: 35 minutes on this page AND on
    // oauth-callback.html. It must cover omts's OAuth init state (1800s,
    // main.rs oauth_init_state_store) plus the init round-trip — a shorter
    // nonce (it was 15min, issue #16 codex r2) turned a consent that took
    // 16..30 minutes into "state known, nonce gone" and the sealed state was
    // refused. Still bounded: a stale entry is swept after that.
    _readOAuthFlowNonce(state) {
        try {
            const raw = sessionStorage.getItem(this._oauthFlowNonceKey(state));
            if (!raw) return '';
            const parsed = JSON.parse(raw);
            if (!parsed || typeof parsed.nonce !== 'string' || !parsed.nonce) return '';
            if (typeof parsed.saved_at === 'number' && Date.now() - parsed.saved_at > 35 * 60 * 1000) return '';
            return parsed.nonce;
        } catch (_) {
            return '';
        }
    }

    _clearOAuthFlowNonce(state) {
        try {
            if (state) sessionStorage.removeItem(this._oauthFlowNonceKey(state));
            else this._sweepOAuthFlowNonces();
        } catch (_) {}
    }

    _sweepOAuthFlowNonces() {
        // Expired entries only — the server's state nonce is one-shot, so a
        // stale entry can never be redeemed; fresh entries belong to flows
        // that may still complete and must not be touched.
        try {
            const serverBase = (this._serverUrl || window.location.origin).replace(/\/+$/, '');
            const prefix = 'omt_oauth_flow_nonce:' + serverBase + ':';
            for (let i = sessionStorage.length - 1; i >= 0; i--) {
                const key = sessionStorage.key(i);
                if (typeof key !== 'string' || !key.startsWith(prefix)) continue;
                try {
                    const parsed = JSON.parse(sessionStorage.getItem(key) || 'null');
                    const expired = !parsed
                        || typeof parsed.saved_at !== 'number'
                        || Date.now() - parsed.saved_at > 35 * 60 * 1000;
                    if (expired) sessionStorage.removeItem(key);
                } catch (_) {
                    sessionStorage.removeItem(key);
                }
            }
        } catch (_) { /* storage unavailable — nothing to sweep */ }
    }

    _storePendingOAuthLinkTicket(providerId, ticket, externalUsername, flowNonce = '') {
        const serverBase = this._serverUrl || window.location.origin;
        try {
            sessionStorage.setItem(this._oauthLinkTicketKey(serverBase), JSON.stringify({
                provider_id: providerId,
                ticket,
                external_username: typeof externalUsername === 'string' ? externalUsername : '',
                // The nonce that sealed THIS flow's state — the claim reads
                // it back from the blob (per-state keys are gone once the
                // callback page consumed them).
                flow_nonce: typeof flowNonce === 'string' ? flowNonce : '',
                saved_at: Date.now(),
            }));
        } catch (_) { /* storage unavailable — manual linking still works */ }
    }

    _peekPendingOAuthLinkTicket() {
        const serverBase = this._serverUrl || window.location.origin;
        try {
            const raw = sessionStorage.getItem(this._oauthLinkTicketKey(serverBase));
            if (!raw) return null;
            const parsed = JSON.parse(raw);
            if (!parsed || typeof parsed.ticket !== 'string' || !parsed.ticket) return null;
            if (typeof parsed.saved_at === 'number' && Date.now() - parsed.saved_at > 15 * 60 * 1000) return null;
            return parsed;
        } catch (_) {
            return null;
        }
    }

    _takePendingOAuthLinkTicket() {
        const serverBase = this._serverUrl || window.location.origin;
        try {
            const raw = sessionStorage.getItem(this._oauthLinkTicketKey(serverBase));
            if (!raw) return null;
            sessionStorage.removeItem(this._oauthLinkTicketKey(serverBase));
            const parsed = JSON.parse(raw);
            if (!parsed || typeof parsed.ticket !== 'string' || !parsed.ticket) return null;
            // Guard against stale tickets long after their server-side TTL.
            if (typeof parsed.saved_at === 'number' && Date.now() - parsed.saved_at > 15 * 60 * 1000) return null;
            return parsed;
        } catch (_) {
            return null;
        }
    }

    // Prefer the admin-facing display name ("GitHub Mock") over the raw
    // provider id ("github-mock") in user-visible notices and toasts. The
    // provider list is only cached after the login page fetched it, so a
    // claim that lands on an already-authenticated session (no login render)
    // still has the id as a safe fallback.
    _oauthDisplayName(providerId) {
        const hit = (this._oauthProviders || []).find(p => p && p.id === providerId);
        return (hit && hit.display_name) || providerId || '';
    }

    // Called from the single authenticated-exit point (showTerminal): covers
    // a fresh login, a sign-up, AND an already-valid session where the user
    // merely poked an OAuth button while logged out flows redirected back.
    async _maybeClaimPendingOAuthLink() {
        const pending = this._takePendingOAuthLinkTicket();
        if (!pending) return;
        // An already-authenticated session skipped the login page, so the
        // provider list (display names) may never have been fetched. One
        // best-effort pull so the toast reads "GitHub Mock", not the id.
        if (!this._oauthProviders) {
            try { await this._fetchProviders(); } catch (_) {}
        }
        const providerName = this._oauthDisplayName(pending.provider_id);
        // gitea#24 S1: claiming binds the OAuth identity to THIS account —
        // that must never happen silently. An explicit confirmation shows
        // exactly which provider identity would be linked, so a ticket that
        // arrived through a phished callback cannot ride an auto-claim.
        const externalName = typeof pending.external_username === 'string' ? pending.external_username : '';
        const accountName = this._username || '';
        const confirmed = await this.showConfirm(
            this.t('oauth_claim_confirm_title', { provider: providerName }),
            this.t('oauth_claim_confirm_body', {
                provider: providerName,
                username: externalName || providerName,
                account: accountName || this.t('oauth_claim_confirm_account_unknown'),
            }),
            this.t('oauth_claim_confirm_ok'),
            this.t('oauth_claim_confirm_cancel'),
        );
        if (!confirmed) {
            this._clearOAuthFlowNonce();
            return;
        }
        // R (2026-09-18 live-fire): the nonce rides INSIDE the ticket blob
        // the callback page wrote — it is the exact value that sealed the
        // state at exchange time, so the claim presents what this tab's flow
        // actually used, never a stale site-keyed pickup.
        const flowNonce = typeof pending.flow_nonce === 'string' ? pending.flow_nonce : '';
        try {
            const response = await this._fetch('/api/v1/user/oauth-links/claim', {
                method: 'POST',
                headers: { 'Content-Type': 'application/json' },
                body: JSON.stringify({
                    link_ticket: pending.ticket,
                    ...(flowNonce ? { flow_nonce: flowNonce } : {}),
                    // gitea#24 S1 (codex review): bind the claim to the
                    // account the user actually confirmed — if the session
                    // switched accounts (shared cookie, second tab) between
                    // the modal and the click, the server refuses instead of
                    // silently binding to a different account.
                    ...(accountName ? { expected_account: accountName } : {}),
                }),
            });
            if (response.ok) {
                this._clearOAuthFlowNonce();
                this.showToast(this.t('oauth_claim_success_toast', { provider: providerName }), 4000);
                const settingsContent = document.getElementById('settingsContent');
                if (settingsContent && settingsContent.dataset.settingsTab === 'linked') {
                    await this._renderLinkedSettings(settingsContent);
                }
                return;
            }
            if (response.status === 409) {
                this._clearOAuthFlowNonce();
                this.showToast(this.t('oauth_claim_conflict_toast', { provider: providerName }), 6000);
                return;
            }
        } catch (_) { /* network hiccup — fall through to the manual hint */ }
        this._clearOAuthFlowNonce();
        this.showToast(this.t('oauth_claim_failed_toast', { provider: providerName }), 6000);
    }

    _showOAuthNotLinkedNotice(providerName) {
        const existing = document.getElementById('oauthNoticeModal');
        if (existing) existing.remove();

        const allowSignup = this._oauthOpenRegistration === true;
        const modal = document.createElement('div');
        modal.id = 'oauthNoticeModal';
        modal.className = 'modal-overlay';
        modal.style.display = 'flex';
        modal.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`<div class="modal-content oauth-notice-modal" role="dialog" aria-modal="true">
            <h3>${this.tHtml('oauth_not_linked_title')}</h3>
            <p class="oauth-notice-summary">${this.tHtml(allowSignup ? 'oauth_not_linked_summary' : 'oauth_not_linked_summary_no_signup', { provider: providerName })}</p>
            <div class="oauth-notice-actions">
                <button class="modal-btn" id="oauthNoticeDismiss" type="button">${this.tHtml('oauth_notice_ok')}</button>
                <button class="modal-btn primary" id="oauthNoticePrimary" type="button">${this.tHtml('oauth_notice_go_to_sign_in')}</button>
            </div>
        </div>`);
        document.body.appendChild(modal);

        const dismiss = () => { modal.remove(); };
        const focusLogin = () => {
            dismiss();
            const loginView = document.getElementById('loginView');
            if (loginView) loginView.style.display = 'flex';
            document.getElementById('loginUsername')?.focus();
        };

        modal.querySelector('#oauthNoticeDismiss').onclick = dismiss;
        modal.querySelector('#oauthNoticePrimary').onclick = focusLogin;
        modal.querySelector('#oauthNoticePrimary')?.focus();
    }

    async _loginSuccess() {
        // Completing a login ends the flow: any still-in-flight ticket
        // refresh from THIS flow must not apply its result afterwards,
        // and the flow's transient credentials (ticket + pending
        // password) die with it.
        this._loginFlowSeq = (this._loginFlowSeq || 0) + 1;
        // Post-bump ownership: the async waits below still belong to THIS
        // completion — a newer flow starting during them (e.g. an OAuth
        // sign-in) must not have its profile read or terminal painted over
        // by this one (codex r4).
        const mine = this._loginFlowSeq;
        this._loginTicket = null;
        this._pendingPassword = null;
        if (this._usesNativeJwtAuth() || this._nativeIdentityBridge) {
            this._cryptoReady = true;
            // The native path skips the page reload the browser path relies on
            // to re-run init → testAuth, and /auth/login returns only a token
            // — without this fetch, _username/_role stay undefined: the
            // settings profile shows a blank username and a "user" badge for
            // an admin, and showTerminal() hides the admin menu (observed on
            // omtn-win after the feishu not-linked → password sign-in flow).
            const verified = await this.testAuth(() => (this._loginFlowSeq || 0) === mine);
            if ((this._loginFlowSeq || 0) !== mine) return;
            if (this._mobileProfileDraft && (!verified || this._userId == null)) throw new Error(this.t('login_failed'));
            if (await this._finishMobileProfileLogin()) return;
            this.showTerminal();
            return;
        }
        // Post-login: go to the prefix root; index.html redirector will load the terminal UI.
        window.__omtReloadDiag?.navIntent('post-login', '/');
        window.location.href = (this._deducedPrefix() || '') + '/';
    }

    async handleUnlock() {
        const password = document.getElementById('unlockPassword').value;
        if (!password) return;
        const btn = document.getElementById('unlockBtn');
        btn.disabled = true;
        btn.textContent = this.t('unlocking');
        try {
            await this._initCrypto(password);
            document.getElementById('unlockView').style.display = 'none';
            this.showTerminal();
        } catch (e) {
            const el = document.getElementById('unlockError');
            el.textContent = this.t('wrong_password_or_corrupted');
            el.style.display = 'block';
            btn.disabled = false;
            btn.textContent = this.t('unlock');
        }
    }

    // Escape hatch: drop the encrypted identity + session state and bounce
    // to login. Lets users recover when they're stuck at the unlock screen
    // with a password mismatch (happens after server-side password rotation
    // while a stale encrypted identity remains in localStorage).
    resetIdentity() {
        if (!confirm(this.t('reset_identity_confirm'))) return;
        try { localStorage.removeItem('omt_identity'); } catch (_) {}
        try { sessionStorage.removeItem('omt_crypto_ready'); } catch (_) {}
        try { localStorage.removeItem('omt_known_hosts'); } catch (_) {}
        // Reload to the prefix root so index.html → login view.
        window.__omtReloadDiag?.navIntent('reset-identity', '/');
        window.location.href = (this._deducedPrefix() || '') + '/';
    }

    _bindLoginInput(id, nextId) {
        const input = document.getElementById(id);
        const next = document.getElementById(nextId);
        const advance = next.tagName === 'INPUT';
        input.enterKeyHint = advance ? 'next' : 'go';
        let lastCommit = 0;
        input.addEventListener('compositionend', () => { lastCommit = Date.now(); });
        input.onkeydown = (event) => {
            if (event.key !== 'Enter' || event.isComposing || event.keyCode === 229 || event.repeat) return;
            if (lastCommit && Date.now() - lastCommit < 100) return;
            event.preventDefault();
            if (advance) next.focus();
            else next.click();
        };
    }

    _renderLoginForm() {
        const container = document.getElementById('loginView');
        const serverOrigin = this._serverOriginDisplay();
        container.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`
            <div class="login-box" id="loginBox">
                <h2>Oh My Term</h2>
                <p>${this.tHtml('login_auth_required')}</p>
                <div class="login-server">
                    ${serverOrigin ? `<div class="server-origin-footer">${this.tHtml('server_origin_label')} <span>${this.escHtml(serverOrigin)}</span></div>` : ''}
                    <div class="login-server-actions">
                        <button type="button" class="login-server-config" data-act="show-server-config">
                            <svg viewBox="0 0 24 24" aria-hidden="true" focusable="false"><rect x="4" y="4" width="16" height="7" rx="1.5"/><rect x="4" y="13" width="16" height="7" rx="1.5"/><path d="M8 7.5h.01M8 16.5h.01"/></svg>
                            ${this.tHtml('configure_server_url')}
                        </button>
                        ${this._serverUrlHelpLink()}
                    </div>
                </div>
                <div id="loginError" class="login-error" role="alert"></div>
                <div id="loginTabs" class="login-tabs" role="tablist" aria-label="${this.escAttr(this.t('login_auth_required'))}" hidden>
                    <button type="button" id="loginTab" role="tab" aria-selected="true" aria-controls="loginFormStep" data-act="show-login">${this.tHtml('sign_in')}</button>
                    <button type="button" id="registerTab" role="tab" aria-selected="false" aria-controls="registerStep" tabindex="-1" data-act="show-register">${this.tHtml('register')}</button>
                </div>
                <div id="loginFormStep" role="tabpanel" aria-labelledby="loginTab">
                    <div id="passwordLoginFields" hidden>
                        <input class="login-input" type="text" id="loginUsername" autocapitalize="none" spellcheck="false" placeholder="${this.escAttr(this.t('login_username'))}" autocomplete="username">
                        <input class="login-input" type="password" id="loginPassword" placeholder="${this.escAttr(this.t('login_password'))}" autocomplete="current-password">
                        <button class="login-btn" id="loginSubmitBtn" data-act="login-submit">${this.tHtml('sign_in')}</button>
                    </div>
                    <div id="loginDivider" style="display:none;text-align:center;color:var(--omt-subtle);font-size:12px;margin:16px 0">— or —</div>
                    <div id="oauthProviders" style="display:none"></div>
                </div>
                <!-- TOTP step (hidden by default) -->
                <div id="totpStep" style="display:none">
                    <p style="font-size:12px;color:var(--omt-muted);margin-bottom:12px">${this.tHtml('totp_prompt')}</p>
                    <input class="login-input" type="text" id="totpCode" inputmode="numeric" placeholder="000000" maxlength="6" autocomplete="one-time-code" style="text-align:center;letter-spacing:8px;font-size:20px">
                    <div style="display:flex;align-items:center;gap:8px;margin-bottom:12px">
                        <input type="checkbox" id="totpRemember" style="accent-color:var(--omt-accent)">
                        <label for="totpRemember" style="font-size:12px;color:var(--omt-muted)">${this.tHtml('remember_device_for')}</label>
                        <select id="totpRememberDays" class="omt-dd" aria-label="${this.escAttr(this.t('remember_device_for'))}">
                            <option value="30">30 days</option>
                            <option value="60">60 days</option>
                            <option value="90">90 days</option>
                        </select>
                    </div>
                    <button class="login-btn" id="totpSubmitBtn" data-act="totp-submit">${this.tHtml('verify')}</button>
                    <div style="text-align:center;margin-top:8px">
                        <a href="#" data-act="show-login" style="color:var(--omt-subtle);font-size:11px;text-decoration:none">${this.tHtml('back_to_login')}</a>
                    </div>
                </div>
                <!-- Register step (hidden by default) -->
                <div id="registerStep" role="tabpanel" aria-labelledby="registerTab" style="display:none">
                    <input class="login-input" type="text" id="regUsername" autocapitalize="none" spellcheck="false" placeholder="${this.escAttr(this.t('login_username'))}" autocomplete="username">
                    <input class="login-input" type="password" id="regPassword" placeholder="${this.escAttr(this.t('login_password'))}" autocomplete="new-password">
                    <input class="login-input" type="password" id="regPasswordConfirm" placeholder="${this.escAttr(this.t('login_confirm_password'))}" autocomplete="new-password">
                    <button type="button" class="login-btn" id="registerSubmitBtn" data-act="register-submit">${this.tHtml('register')}</button>
                </div>
                <div class="login-utility-actions">
                    ${this._shellInfo?.mobile_shell && new URLSearchParams(location.search).has('profileLogin')
                        ? `<button type="button" class="login-utility-btn" data-act="cancel-profile-login">${this.tHtml('cancel')}</button>` : ''}
                    <button type="button" class="login-utility-btn" data-act="open-help">${this.tHtml('help')}</button>
                    <button type="button" class="login-utility-btn" data-login-download data-act="open-version-modal">${this.tHtml('download_clients_menu')}</button>
                </div>
            </div>
        `);
        window.__omtDropdowns?.mountOmtDropdownsIn(container);
        this._bindLoginInput('loginUsername', 'loginPassword');
        this._bindLoginInput('loginPassword', 'loginSubmitBtn');
        this._bindLoginInput('regUsername', 'regPassword');
        this._bindLoginInput('regPassword', 'regPasswordConfirm');
        this._bindLoginInput('regPasswordConfirm', 'registerSubmitBtn');
        this._bindLoginInput('totpCode', 'totpSubmitBtn');
        document.getElementById('loginTabs').addEventListener('keydown', (e) => {
            if (!['ArrowLeft', 'ArrowRight', 'Home', 'End'].includes(e.key)) return;
            e.preventDefault();
            const selectRegister = e.key === 'End' || (e.key !== 'Home' && e.target.id === 'loginTab');
            if (selectRegister) this.showRegisterForm();
            else this.showLoginStep();
            document.getElementById(selectRegister ? 'registerTab' : 'loginTab').focus();
        });
        // Fetch providers
        this._fetchProviders();
    }

    _forgetLoginMethods() {
        this._providerCheck?.abort();
        this._providerCheck = null;
        this._oauthProvidersPromise = null;
        this._oauthProviders = null;
        this._oauthOpenRegistration = undefined;
        this._passwordLoginEnabled = undefined;
    }

    _fetchProviders() {
        if (this._oauthProviders) {
            // showLogin() may have replaced the form since the providers were cached.
            this._renderLoginMethods();
            return Promise.resolve();
        }
        if (!this._oauthProvidersPromise) {
            this._oauthProvidersPromise = this._fetchProvidersOnce();
        }
        return this._oauthProvidersPromise;
    }

    _renderProviderButtons() {
        const providers = this._oauthProviders || [];
        if (providers.length === 0) return;
        const container = document.getElementById('oauthProviders');
        if (!container) return;
        document.getElementById('loginDivider').style.display = this._passwordLoginEnabled === false ? 'none' : 'block';
        container.style.display = 'flex';
        container.style.flexDirection = 'column';
        container.style.gap = '8px';
        container.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(providers.map(p =>
            `<button class="login-btn" data-provider-id="${this.escAttr(p.id)}" data-provider-type="${this.escAttr(p.provider_type)}" data-provider-name="${this.escAttr(p.display_name)}" data-native-supported="${p.native_callback_supported === true}" data-native-registered="${p.native_callback_registered === true}">${this.tHtml('sign_in_with', { provider: p.display_name })}</button>`
        ).join(''));
        container.querySelectorAll('button[data-provider-id]').forEach(btn => {
            btn.addEventListener('click', () => {
                // Double-clicks would open several authorize windows;
                // disable until the flow hands control back.
                if (btn.disabled) return;
                btn.disabled = true;
                this._oauthLogin({
                    id: btn.dataset.providerId,
                    provider_type: btn.dataset.providerType,
                    display_name: btn.dataset.providerName,
                    native_callback_supported: btn.dataset.nativeSupported === 'true',
                    native_callback_registered: btn.dataset.nativeRegistered === 'true',
                }).finally(() => { btn.disabled = false; });
            });
        });
    }

    async _fetchProvidersOnce() {
        const check = new AbortController();
        this._providerCheck = check;
        const timer = setTimeout(() => check.abort(), this._authRequestTimeoutMs);
        try {
            const resp = await this._fetch('/auth/providers', { signal: check.signal });
            if (!resp.ok) return;
            const data = await resp.json();
            if (check.signal.aborted || !data || !Array.isArray(data.providers ?? [])) return;
            this._passwordLoginEnabled = data.password_login_enabled !== false;
            this._oauthOpenRegistration = this._passwordLoginEnabled && data.open_registration === true;
            this._oauthProviders = data.providers ?? [];
        } catch {} finally {
            clearTimeout(timer);
            if (this._providerCheck === check) {
                this._providerCheck = null;
                this._oauthProvidersPromise = null;
                this._renderLoginMethods();
            }
        }
    }

    _renderLoginMethods() {
        const passwordFields = document.getElementById('passwordLoginFields');
        if (passwordFields) passwordFields.hidden = this._passwordLoginEnabled === false;
        const loginTabs = document.getElementById('loginTabs');
        if (loginTabs) {
            loginTabs.hidden = this._oauthOpenRegistration !== true
                || document.getElementById('totpStep').style.display === 'block';
        }
        this._renderProviderButtons();
    }

    _oauthCallbackTarget() {
        if (this._shellInfo && this._shellInfo.mobile_shell) {
            // One mobile crate, two platforms (omtn shell_config
            // mobile_shell_info): iOS keeps its own target label so
            // server-side callback selection and origin binding can tell the
            // tauri://localhost origin from Android's, even though both ride
            // the same webview-callback mechanics.
            return this._shellInfo.platform === 'ios' ? 'ios' : 'android';
        }
        if (this._isTauri || (this._shellInfo && this._shellInfo.desktop_shell)) return 'desktop';
        return 'browser';
    }

    // Show which omts receives the credentials. The WebView's local document
    // origin is independent of the server configured in the native shell.
    _serverOriginDisplay() {
        if (this._hasTauriHost) return this._serverUrl;
        return window.location.origin + (this._deducedPrefix() || '');
    }

    // __TEST_EXPORT_BEGIN _oauthCallbackBase
    _oauthCallbackBase = function(target, serverUrl, pageBase) {
        if (target === 'browser') return pageBase;
        return serverUrl ? serverUrl.replace(/\/+$/, '') : pageBase;
    };
    // __TEST_EXPORT_END _oauthCallbackBase

    _oauthCallbackUrl(target, provider) {
        const pageBase = location.origin + this._deducedPrefix();
        if (target !== 'browser'
            && provider.native_callback_supported === true
            && provider.native_callback_registered === true) {
            return 'https://tauri.localhost/oauth-callback/' + encodeURIComponent(provider.id);
        }
        const base = this._oauthCallbackBase(target, this._serverUrl, pageBase);
        return base + '/oauth-callback/' + encodeURIComponent(provider.id);
    }

    _oauthLegacyBrowserCallbackUrl(providerId) {
        // Browser-target legacy path — same page-origin rule as above.
        const base = location.origin + this._deducedPrefix();
        return base + '/oauth-callback/browser/' + encodeURIComponent(providerId);
    }

    _oauthStateNonce() {
        const bytes = new Uint8Array(32);
        crypto.getRandomValues(bytes);
        return Array.from(bytes, b => b.toString(16).padStart(2, '0')).join('');
    }

    // omts classifies provider-side failures with a stable
    // `provider:kind:` prefix (see OAuthProviderImpl::exchange_code). Map
    // the known kinds to guidance a user can act on, with the raw detail
    // appended so an admin can still see the upstream cause (e.g. the
    // DingTalk errcode/errmsg). Unknown shapes return '' → caller keeps
    // its generic text.
    _oauthProviderFailureMessage(rawError) {
        const detail = String(rawError || '').trim();
        if (!detail) return '';
        const m = detail.match(/^(dingtalk|google):(code|permission|upstream):/);
        if (!m) return '';
        const key = {
            code: `oauth_error_${m[1]}_code`,
            permission: `oauth_error_${m[1]}_permission`,
            upstream: `oauth_error_${m[1]}_upstream`,
        }[m[2]];
        return this.t(key) + ' ' + this.t('error_backend_detail', { detail });
    }

    async _exchangeOAuthCallback(providerId, purpose, payload, activate = true, providerNameForError = '', boundLoginFlow = null, flowAlive = null, reauthResolver = null) {
        if (!payload || payload.error) {
            throw new Error((payload && payload.message) || (payload && payload.error) || this.t('login_failed'));
        }
        if (!payload.code || payload.code.length > 4096
            || !/^[0-9a-fA-F]{64}$/.test(payload.state || '')) {
            throw new Error(this.t('oauth_invalid_configuration'));
        }
        // gitea#24 S1 (codex review): in-shell callbacks exchange HERE, not
        // on oauth-callback.html — present the per-flow nonce too, or a
        // nonce-sealed state could never be redeemed inside the shell.
        const flowNonce = this._readOAuthFlowNonce(payload.state);
        // Cross-method isolation (codex r4/r5): a login-purpose exchange is
        // owned by the login flow bound at OAuth INITIATION when the caller
        // has it (desktop popup, system-browser poll); the remaining caller
        // (the mobile return-hash exchange at page bootstrap) binds here at
        // exchange start — no password flow can predate that page load.
        // Link/reauth purposes keep their own independent lifecycles
        // (null = unbound).
        const loginFlow = boundLoginFlow !== null
            ? boundLoginFlow
            : (purpose === 'login' ? (this._loginFlowSeq || 0) : null);
        // codex r5 P1-2: EVERY exit below — error bodies, the not-linked
        // notice, pending link tickets, throws — belongs to the owning
        // flow. A superseded flow returns silently; its late failure must
        // not clear the newer flow's password (via _showLoginError) or
        // park stale tickets on a login that never sees them claimed.
        // codex r7 P1-1: `flowAlive` extends the fence past the login-flow
        // number — two OAuth flows share one number, so a displaced DESKTOP
        // flow (a newer registration bumped its group generation) must also
        // be superseded here, not only at result-apply time.
        const superseded = () =>
            (loginFlow !== null && (this._loginFlowSeq || 0) !== loginFlow)
            || (flowAlive !== null && !flowAlive());
        let response;
        try {
            response = await this._fetch('/api/v1/auth/oauth/exchange', {
                method: 'POST',
                headers: { 'Content-Type': 'application/json' },
                body: JSON.stringify({
                    provider_id: providerId,
                    code: payload.code,
                    state: payload.state,
                    ...(flowNonce ? { flow_nonce: flowNonce } : {}),
                    // issue #16 W1-01 step 2: a shell exchange also presents the
                    // poll token of ITS flow — omts answers the callback page
                    // with "handoff required" and redeems nobody else. Set only
                    // by the system-browser handoff path, from that flow's own
                    // init response; never read off a callback payload.
                    ...(payload.poll_token ? { poll_token: payload.poll_token } : {}),
                }),
            });
        } catch (e) {
            if (superseded()) return;
            throw e;
        }
        if (!response.ok) {
            let body = null;
            try { body = await response.json(); } catch (_) { /* non-JSON error body */ }
            if (superseded()) return;
            const errorCode = body && typeof body.error === 'string' ? body.error : '';
            // omts sends the provider-classified string (dingtalk:code /
            // permission / upstream + extracted upstream fields) as `detail`;
            // the bare `error` is a stable coarse code ("provider
            // misconfigured", ...). Detail first — it is the actionable one.
            const providerFailure = this._oauthProviderFailureMessage(
                (body && typeof body.detail === 'string' && body.detail) || errorCode);
            if (errorCode === 'account not linked') {
                if (superseded()) return;
                // The OAuth identity itself verified — hand the one-shot
                // ticket to the sign-in flow: after the user logs in (or
                // signs up) the link is claimed automatically, no second
                // provider round trip needed.
                if (body.link_ticket) {
                    // A shell exchange is handed the nonce its ticket was
                    // recorded with — that flow has none of its own (issue
                    // #16 W1-01 step 2); every other shape uses the flow's.
                    const ticketNonce = typeof body.flow_nonce === 'string' && body.flow_nonce
                        ? body.flow_nonce
                        : flowNonce;
                    this._storePendingOAuthLinkTicket(providerId, body.link_ticket,
                        typeof body.external_username === 'string' ? body.external_username : '',
                        ticketNonce);
                }
                const providerName = (typeof providerNameForError === 'string' && providerNameForError)
                    || providerId;
                this._showOAuthNotLinkedNotice(providerName);
                return;
            }
            if (errorCode === 'account not allowed') {
                throw new Error(this.t('oauth_account_not_allowed', { provider: providerId }));
            }
            if (errorCode === 'account disabled') {
                throw new Error(this.t('oauth_account_disabled'));
            }
            throw new Error(providerFailure || this.t('login_failed'));
        }
        let result;
        try {
            result = await response.json();
        } catch (e) {
            if (superseded()) return;
            throw e;
        }
        if (superseded()) return;
        if (typeof purpose === 'string' && purpose.startsWith('reauth:')) {
            // Sensitive-operation reauth (#215-3): the exchange response
            // carries the one-shot grant. Hand it to whichever settings flow
            // started the challenge and stop — this is not a sign-in.
            if (!result || typeof result.reauth_grant !== 'string' || !result.reauth_grant) {
                throw new Error(this.t('login_failed'));
            }
            // Deliver strictly to the purpose-matched resolver and clear only
            // that one — a concurrent flow waiting on the other purpose stays
            // pending on its own lifecycle, and a grant whose flow is gone is
            // dropped (fail-closed; mirrors the server-side kind split,
            // codex impl r1 P2-1). The resolver is the one BOUND to this
            // flow at initiation when the caller has it (`reauthResolver`);
            // the global slot is only cleared while it still holds THAT
            // resolver — a newer flow may have replaced the slot in the
            // meantime, and clearing blindly would cancel it (codex r7 P2).
            const isSetPassword = purpose.endsWith('set-password');
            const resolver = reauthResolver !== null
                ? reauthResolver
                : (isSetPassword
                    ? this._pendingOauthSetPasswordResolve
                    : this._pendingDeleteReauthResolve);
            if (isSetPassword) {
                if (this._pendingOauthSetPasswordResolve === resolver) {
                    this._pendingOauthSetPasswordResolve = null;
                }
            } else if (this._pendingDeleteReauthResolve === resolver) {
                this._pendingDeleteReauthResolve = null;
            }
            if (resolver) resolver(result.reauth_grant);
            return;
        }
        if (purpose === 'link') {
            await this._applyOAuthLinkResult(result);
            return;
        }
        if (!result || typeof result.jwt_token !== 'string' || !result.jwt_token) {
            throw new Error(this.t('login_failed'));
        }
        await this._applyOAuthLoginResult(result, activate, flowAlive, loginFlow);
    }

    // Shared link tail (callback page exchange + system-browser poll claim):
    // surface the linked-accounts banner and refresh the settings pane the
    // flow was started from.
    async _applyOAuthLinkResult(result) {
        if (!result || result.linked !== true) {
            // A system-browser link is committed by the poll (issue #16
            // W1-01): the exchange in the other browser already said
            // "return to the app", so a refusal only shows up here.
            const reason = result && typeof result.reason === 'string' ? result.reason : '';
            if (reason === 'session_revoked') throw new Error(this.t('oauth_link_claim_revoked'));
            if (reason === 'provider_unavailable') throw new Error(this.t('oauth_link_claim_provider_gone'));
            if (reason === 'already_linked') {
                throw new Error(this.t('oauth_claim_conflict_toast', {
                    provider: this._oauthDisplayName(result.provider_id),
                }));
            }
            throw new Error(this.t('login_failed'));
        }
        this._pendingLinkedAccountsBanner = 'oauth_linked';
        const settingsContent = document.getElementById('settingsContent');
        if (settingsContent) await this._renderLinkedSettings(settingsContent);
    }

    // Shared sign-in tail for every delivery shape (callback page exchange,
    // shell callback event, system-browser poll claim): persist the JWT and,
    // unless activate=false (the pending-callback flow defers activation),
    // verify it and enter the terminal view.
    //
    // `isCurrent` (codex r4 #1): when provided, the flow identity is
    // re-checked around every await, and a superseded flow never touches
    // session state — in particular its verification failure must not
    // delete a newer sign-in's token.
    async _applyOAuthLoginResult(result, activate = true, isCurrent = null, boundLoginFlow = null) {
        if (!result || typeof result.jwt_token !== 'string' || !result.jwt_token) {
            throw new Error(this.t('login_failed'));
        }
        // Cross-method isolation (codex r3/r5): this OAuth result belongs
        // to the login flow that owned it — bound at INITIATION when the
        // delivery path knows it (desktop popup, system-browser poll),
        // else captured here at arrival. A password sign-in that started
        // meanwhile bumps _loginFlowSeq — then a late OAuth completion
        // must not overwrite the newer token, profile or forms.
        // handleLogin also bumps _oauthPollGeneration, so the OAuth
        // flow's own isCurrent usually dies first; this is the belt to
        // that braces.
        const loginFlow = boundLoginFlow ?? (this._loginFlowSeq || 0);
        const flowCurrent = () =>
            (this._loginFlowSeq || 0) === loginFlow && (!isCurrent || isCurrent());
        if (!flowCurrent()) return;
        this._jwtToken = result.jwt_token;
        this._persistPrimaryToken(result.jwt_token);
        if (!activate) return;
        if (await this.testAuth(flowCurrent)) {
            if (!flowCurrent()) return;
            if (this._mobileProfileDraft && this._userId == null) throw new Error(this.t('login_failed'));
            if (await this._finishMobileProfileLogin()) return;
            if (!flowCurrent()) return;
            this._cryptoReady = true;
            // A completed OAuth login ends any password/TOTP flow in
            // flight: stale ticket refreshes must not revive credentials
            // after this (codex r2 — OAuth used to bypass the flow fence).
            this._loginFlowSeq = (this._loginFlowSeq || 0) + 1;
            this._loginTicket = null;
            this._pendingPassword = null;
            this.showTerminal();
        } else {
            if (!flowCurrent()) return;
            // Only unwind what THIS flow wrote: a newer sign-in (any kind —
            // including a plain password login, which bumps no OAuth
            // generation) may have replaced the token while verification was
            // in flight — its session must survive this flow's failure
            // (codex r6).
            if (this._jwtToken === result.jwt_token) {
                this._jwtToken = null;
                if (!this._mobileProfileDraft && localStorage.getItem('omt_jwt_token') === result.jwt_token) {
                    localStorage.removeItem('omt_jwt_token');
                }
            }
            throw new Error(this.t('login_failed'));
        }
    }

    async _completePendingNativeOAuthCallback() {
        const pending = this._pendingNativeOAuthCallback;
        if (!pending) return;
        this._pendingNativeOAuthCallback = null;
        try {
            await this._exchangeOAuthCallback(
                pending.provider,
                pending.purpose || 'login',
                pending,
                false,
                pending.provider_name || ''
            );
        } catch (e) {
            this._pendingOauthError = String(e.message || e);
        }
    }

    async _oauthLogin(provider, purpose = 'login') {
        // codex r7 P2: bind the reauth resolver at the very TOP, before any
        // early return — the entry-guard rejection below must still settle
        // THIS request's waiter (r8 F1). The displaced-flow cancellation and
        // the grant delivery act on THIS flow's waiter; reading the global
        // slot later can hit a newer flow's resolver and cancel it instead
        // (and clearing the slot blindly can orphan a live waiter).
        const isReauthPurpose = typeof purpose === 'string' && purpose.startsWith('reauth:');
        // ONE completion per flow (codex r10 F1): wrap the bound resolver so
        // a successful grant delivery and any later cancellation/cleanup
        // share the same once-flag — a settings UI callback is NOT a Promise
        // settle, and a late null after a delivered grant cleared the
        // just-verified state (four replay paths, incl. the
        // deliver-then-displaced window between the exchange and the
        // listener tail). The global slot holds the WRAPPER, so the
        // ownership compare below and the exchange's delivery/clear all
        // target the same reference.
        const rawReauthResolver = isReauthPurpose
            ? (purpose.endsWith('set-password')
                ? (this._pendingOauthSetPasswordResolve ?? null)
                : (this._pendingDeleteReauthResolve ?? null))
            : null;
        let reauthCompleted = false;
        const myReauthResolver = rawReauthResolver
            ? ((value) => {
                if (reauthCompleted) return;
                reauthCompleted = true;
                rawReauthResolver(value);
            })
            : null;
        if (myReauthResolver) {
            if (purpose.endsWith('set-password')) {
                this._pendingOauthSetPasswordResolve = myReauthResolver;
            } else {
                this._pendingDeleteReauthResolve = myReauthResolver;
            }
        }
        // Settle THIS flow's reauth waiter with a cancelled result, clearing
        // the global slot only while it still holds OUR resolver (a newer
        // flow may have replaced it — clearing blindly would cancel the
        // new waiter instead, codex r7 P2). Safe to call from every failure
        // exit: the wrapper drops the call once the flow already completed.
        const settleReauthFailure = () => {
            if (!isReauthPurpose) return;
            if (purpose.endsWith('set-password')) {
                if (this._pendingOauthSetPasswordResolve === myReauthResolver) {
                    this._pendingOauthSetPasswordResolve = null;
                }
            } else if (this._pendingDeleteReauthResolve === myReauthResolver) {
                this._pendingDeleteReauthResolve = null;
            }
            if (myReauthResolver) myReauthResolver(null);
        };
        // A desktop popup flow stays "open" long after open_oauth_window
        // returns (the result arrives via event listeners). A second click
        // during that window used to register a second listener pair, so one
        // callback fired two exchanges (the second fails: the state nonce is
        // one-shot on omts). Guard with an expiry so an abandoned popup can
        // never wedge sign-in permanently. A rejected SETTINGS flow must not
        // clear the password login's staged credentials via _showLoginError
        // (r8 F1) — it settles its own waiter and toasts instead.
        if ((this._oauthFlowGuardUntil || 0) > Date.now()) {
            if (purpose === 'login') {
                this._showLoginError(this.t('oauth_flow_in_progress'));
            } else {
                settleReauthFailure();
                this.showToast(this.t('oauth_flow_in_progress'), 6000);
            }
            return;
        }
        // Cross-method isolation (codex r5 P1-1): login ownership binds at
        // INITIATION, not at exchange time. The provider round-trip (popup,
        // system-browser poll) can outlast a password sign-in that starts
        // meanwhile; an exchange that captured the flow only when the
        // callback arrived would adopt the newer generation and let the
        // late result clobber it. Link/reauth purposes keep their own
        // independent lifecycles (null = unbound).
        const boundLoginFlow = purpose === 'login' ? (this._loginFlowSeq || 0) : null;
        // Desktop ownership handles, filled in by the popup branch. Kept at
        // function scope so flowDead and the outer catch can see them.
        let desktopGroupCurrent = null;
        let cleanupDesktopStartup = null;
        // codex r6 P1-1: INITIATION itself can be outlived. Every await
        // below (init fetch, trust confirmation, host calls) can return
        // after a password sign-in took over (login-flow bump) or another
        // OAuth flow started (flow guard taken) — a late initiation must
        // not register listeners, open the shared popup window, or paint
        // errors over the new flow. The guard leg is what catches the
        // OAuth→OAuth case: a second OAuth does NOT bump the login flow,
        // so the sequence number alone cannot see it. r7 P2: once the
        // desktop branch has armed its OWN guard, that guard must not read
        // as a foreign takeover while this flow's listener group is still
        // current — otherwise our own startup failure (open/listen
        // rejected) would be swallowed and the guard would wedge sign-in
        // for two minutes.
        const flowDead = () =>
            (purpose === 'login' && (this._loginFlowSeq || 0) !== boundLoginFlow)
            // Once OUR desktop group exists, a mismatched group is terminal
            // by itself (codex r9 N4): judging retirement by the guard
            // alone let a superseded flow's startup error resurface as a
            // toast the moment the displacing flow finished and released
            // its guard.
            || (desktopGroupCurrent !== null && !desktopGroupCurrent())
            || ((this._oauthFlowGuardUntil || 0) > Date.now()
                && !(desktopGroupCurrent && desktopGroupCurrent()));
        try {
            const target = this._oauthCallbackTarget();
            // Google on mobile shells (plan B): Google's embedded-UA policy
            // blocks webview sign-ins, so the consent page must run in the
            // real system browser. The shell hands the authorize URL to
            // open_external_url and claims the result afterwards by polling
            // omts (login and link — the server rejects reauth for this
            // target). Feishu rides the same flow for BOTH purposes: in a
            // WKWebView the authorize page is trapped (universal links are
            // dead in embedded webviews), so the native Feishu app could
            // never be pulled up — that killed the in-WebView LINK flow on
            // iOS too (2026-11-14 sg field report: settings link opened the
            // consent page in the app webview, unclosable, provider app
            // unwakeable). GitHub too: the in-webview callback leaves the
            // user on the provider page inside the app with no way back (no
            // sheet, no close button — TestFlight 3.86.27 field report),
            // while the system-container path presents the closable in-app
            // sheet. DingTalk keeps the in-webview callback.
            const useSystemBrowser = (target === 'android' || target === 'ios')
                && (purpose === 'login' || purpose === 'link')
                && (provider.provider_type === 'google'
                    || provider.provider_type === 'feishu'
                    || provider.provider_type === 'github');
            // issue #16 W1-01 step 2: with a shell that can hand the result
            // back (the `oauth_handoff` capability bit), ask omts to keep the
            // redemption for this page: the callback page then only returns
            // code + state to the shell, and the exchange below carries the
            // poll token. Probed BEFORE init — an older shell answers "no"
            // here and the flow stays the plain poll, unchanged.
            const handoffBridge = window.__omtShellBridge
                && typeof window.__omtShellBridge.oauthHandoffCapable === 'function'
                ? window.__omtShellBridge
                : null;
            const handoffCapable = useSystemBrowser
                && !!handoffBridge
                && handoffBridge.oauthHandoffCapable(window, this._shellInfo);
            let androidDev = false;
            if (handoffCapable && this._shellInfo?.android_oauth_profile === true) {
                androidDev = await this._hostInvoke('android_oauth_dev');
                if (flowDead()) { settleReauthFailure(); return; }
                if (typeof androidDev !== 'boolean') {
                    throw new Error(this.t('oauth_invalid_configuration'));
                }
            }
            const initTarget = useSystemBrowser ? 'system-browser' : target;
            const state = this._oauthStateNonce();
            let callbackUrl = this._oauthCallbackUrl(target, provider);
            // reauth:<purpose> flows mint a one-shot grant for a sensitive
            // account operation (delete account / set first password,
            // #215-3) instead of signing in or linking.
            const isReauth = typeof purpose === 'string' && purpose.startsWith('reauth:');
            const initPath = isReauth
                ? '/api/v1/user/oauth/reauth-init'
                : purpose === 'link'
                    ? '/api/v1/user/oauth-links/init'
                    : '/api/v1/auth/oauth/init';
            // gitea#24 S1 (codex review): mint the per-flow nonce BEFORE init
            // and send it along, so the server seals its digest into the OAuth
            // state. The later exchange must present the same nonce — a
            // callback URL replayed into another tab carries that tab's nonce
            // and is refused before the provider code is even spent. The
            // system-browser flow parks its result behind the poll credential
            // instead and never claims tickets, so it needs no nonce.
            // Link flows seal too (issue #16 W1-02): a sealed link state is
            // redeemed on the nonce alone, so the callback page does not
            // depend on the session cookie (mirror mode drops it).
            let flowNonce = '';
            if ((purpose === 'login' || purpose === 'link') && !useSystemBrowser) {
                this._storeOAuthFlowNonce(state);
                flowNonce = this._readOAuthFlowNonce(state);
            }
            const response = await this._fetch(initPath, {
                method: 'POST',
                headers: { 'Content-Type': 'application/json' },
                body: JSON.stringify(isReauth
                    ? {
                        provider_id: provider.id,
                        purpose: purpose.slice('reauth:'.length),
                        callback_target: initTarget,
                        state,
                    }
                    : {
                        provider_id: provider.id,
                        callback_target: initTarget,
                        // The system-browser state is server-minted: the poll
                        // claim credential seals it, so a client-chosen state
                        // would let a state-replaying attacker mint one
                        // (codex r1 P1-1). The server rejects a supplied one.
                        ...(useSystemBrowser ? {} : { state }),
                        ...(flowNonce ? { flow_nonce: flowNonce } : {}),
                        ...(handoffCapable ? { exchange_mode: 'shell' } : {}),
                        ...(androidDev ? { android_dev: true } : {}),
                    }),
            });
            if (!response.ok) throw new Error(this.t('oauth_invalid_configuration'));
            const init = await response.json();
            if (flowDead()) { settleReauthFailure(); return; }
            const stateNonce = useSystemBrowser ? init.state : state;
            if (init.state !== stateNonce || init.callback_target !== initTarget
                || !/^[0-9a-fA-F]{64}$/.test(stateNonce || '')) {
                throw new Error(this.t('oauth_invalid_configuration'));
            }
            if (useSystemBrowser && (typeof init.poll_token !== 'string' || !init.poll_token)) {
                // Older omts without poll support would strand the flow (no
                // way to reclaim the browser-side result) — fail fast.
                throw new Error(this.t('oauth_invalid_configuration'));
            }
            // The go signal: omts only recorded the shell exchange if it said
            // so. A server without the field (or one that kept the
            // callback-page exchange) omits it, and this flow keeps polling.
            const shellHandoff = handoffCapable && init.exchange_mode === 'shell';
            if (androidDev && (init.android_dev !== true || !shellHandoff)) {
                throw new Error(this.t('oauth_android_dev_unsupported'));
            }
            const usesNativeCallback = initTarget !== 'browser'
                && provider.native_callback_supported === true
                && provider.native_callback_registered === true;
            if (useSystemBrowser) {
                // The system browser loads the callback page and that page
                // exchanges against its own origin — it must be THIS API
                // deployment, or the parked grant would land somewhere the
                // poll can never reach (codex r1 P2-5).
                let returnedCallback;
                let serverBase;
                try {
                    returnedCallback = new URL(init.callback_url);
                    serverBase = new URL(this._serverUrl.replace(/\/+$/, ''));
                } catch (_) {
                    throw new Error(this.t('oauth_invalid_configuration'));
                }
                if (returnedCallback.protocol !== 'https:'
                    || returnedCallback.origin !== serverBase.origin) {
                    throw new Error(this.t('oauth_invalid_configuration'));
                }
                callbackUrl = init.callback_url;
            } else if (initTarget === 'browser') {
                const legacyBrowserCallback = this._oauthLegacyBrowserCallbackUrl(provider.id);
                if (init.callback_url !== callbackUrl && init.callback_url !== legacyBrowserCallback) {
                    // The server returned the default callback (first
                    // registered candidate), i.e. this page's origin has no
                    // registered candidate — say so instead of a vague error.
                    throw new Error(this.t('oauth_site_callback_unregistered'));
                }
                callbackUrl = init.callback_url;
            } else if (usesNativeCallback) {
                if (init.callback_url !== callbackUrl) {
                    throw new Error(this.t('oauth_invalid_configuration'));
                }
            } else {
                let returnedCallback;
                let serverBase;
                try {
                    returnedCallback = new URL(init.callback_url);
                    serverBase = new URL(this._serverUrl.replace(/\/+$/, ''));
                } catch (_) {
                    throw new Error(this.t('oauth_invalid_configuration'));
                }
                if (returnedCallback.protocol !== 'https:'
                    || returnedCallback.origin !== serverBase.origin
                    || returnedCallback.username || returnedCallback.password
                    || returnedCallback.search || returnedCallback.hash) {
                    throw new Error(this.t('oauth_invalid_configuration'));
                }
                callbackUrl = returnedCallback.href;
            }
            const trust = window.__omtOAuthTrust;
            if (!trust) throw new Error(this.t('oauth_invalid_configuration'));
            const descriptor = trust.validateOAuthAuthorizeUrl(init.authorize_url, {
                providerId: provider.id,
                providerType: provider.provider_type,
                callbackUrl,
                state: stateNonce,
            });
            const serverBase = this._serverUrl
                ? this._serverUrl.replace(/\/+$/, '')
                : location.origin + this._deducedPrefix();
            const storageKey = trust.oauthTrustStorageKey(serverBase, provider.id);
            let stored = null;
            try { stored = JSON.parse(localStorage.getItem(storageKey) || 'null'); } catch (_) {}
            if (trust.requiresOAuthTrustConfirmation(stored, descriptor)) {
                const accepted = await this.showConfirm(
                    this.t('oauth_first_use_title'),
                    this.t('oauth_first_use_message', { host: descriptor.authorizationHost }),
                    this.t('oauth_continue_remember')
                );
                if (!accepted) { settleReauthFailure(); return; }
                if (flowDead()) { settleReauthFailure(); return; }
                localStorage.setItem(
                    storageKey,
                    JSON.stringify(trust.oauthTrustFingerprint(descriptor))
                );
            }

            if (flowDead()) { settleReauthFailure(); return; }
            // A fresh sign-in with the same provider supersedes its earlier
            // unlinked result. Keep other providers' tickets so users can
            // still sign in another way and explicitly confirm that link.
            if (purpose === 'login' && this._peekPendingOAuthLinkTicket()?.provider_id === provider.id) {
                this._takePendingOAuthLinkTicket();
            }
            if (useSystemBrowser) {
                await this._runSystemBrowserOAuth(init, stateNonce, descriptor.authorizeUrl, boundLoginFlow, {
                    handoff: shellHandoff, provider, purpose,
                });
                return;
            }

            if (target === 'browser') {
                location.assign(descriptor.authorizeUrl);
                return;
            }

            if (target === 'android' || target === 'ios') {
                // Both mobile shells ride the same webview-callback mechanics
                // (one mobile crate, two platforms). Without this arm the
                // iOS label would fall through to the desktop popup branch,
                // which no mobile shell implements (codex r1 P1-3).
                if (!this._hostInvoke) throw new Error(this.t('oauth_invalid_configuration'));
                await this._hostInvoke('prepare_oauth_callback', {
                    callbackUrl,
                    providerId: provider.id,
                    stateNonce,
                    purpose,
                });
                if (flowDead()) { settleReauthFailure(); return; }
                location.assign(descriptor.authorizeUrl);
                return;
            }

            let unlistenError = null;
            let unlistenSuccess = null;
            // The flow is live from here until a result listener fires (or the
            // guard expires). _oauthLogin's entry guard rejects overlapping
            // attempts in this window.
            this._oauthFlowGuardUntil = Date.now() + 120000;
            // Listener-group ownership (codex r5 P2-3 / r6 P2): two fences.
            // The ALL-FLOWS generation is bumped by every registration (any
            // purpose) and the state check below matches the event to this
            // popup — events broadcast to every registered listener, so a
            // foreign or displaced callback must not be exchanged here (the
            // double exchange's loser failed the one-shot state on omts and
            // then wrecked the live flow's UI). The LOGIN generation is
            // bumped by login registrations and by handleLogin: a password
            // sign-in retires only LOGIN groups — link/reauth flows keep
            // their own settings-side lifecycles, and retiring those from
            // under a password sign-in wedged their waiters forever (r6
            // P2); their cancellation is explicit (resolver(null) below)
            // and only happens when a NEW registration displaces them.
            const isLoginPurpose = purpose === 'login';
            const listenerGen = (this._oauthDesktopGen = (this._oauthDesktopGen || 0) + 1);
            const loginGen = isLoginPurpose
                ? (this._oauthDesktopLoginGen = (this._oauthDesktopLoginGen || 0) + 1)
                : 0;
            const groupCurrent = () => (this._oauthDesktopGen || 0) === listenerGen
                && (!isLoginPurpose || (this._oauthDesktopLoginGen || 0) === loginGen);
            desktopGroupCurrent = groupCurrent;
            // Deliver a cancelled result to THIS flow's settings-side
            // waiter (r6 P2); the initiation-bound helper also guards the
            // global slot against cancelling a newer flow's waiter (r7 P2).
            const cancelDisplacedReauth = settleReauthFailure;
            // Startup ownership (codex r7 P2): every native await below can
            // return after a takeover. A displaced startup must NOT open the
            // popup — the native open targets the fixed "oauth" window label
            // and REPLACES whatever newer flow is showing there. (flowDead
            // cannot be used here: our own armed guard would read as a
            // takeover while our group is still current.)
            const startupDead = () => !groupCurrent()
                || (isLoginPurpose && (this._loginFlowSeq || 0) !== boundLoginFlow);
            const deregisterListeners = () => {
                if (unlistenSuccess) unlistenSuccess();
                if (unlistenError) unlistenError();
            };
            // Failure of OUR OWN startup: show the error (r7 P2 — the outer
            // catch used to swallow it via flowDead's guard leg), release our
            // lock and settle any reauth waiter.
            cleanupDesktopStartup = () => {
                cancelDisplacedReauth();
                deregisterListeners();
                if (groupCurrent()) this._oauthFlowGuardUntil = 0;
            };
            const listenAppEvent = typeof omtResolveTauriListen === 'function'
                ? omtResolveTauriListen(window)
                : null;
            unlistenSuccess = await listenAppEvent('oauth-callback', async (event) => {
                const payload = event.payload || {};
                if (!groupCurrent()) {
                    // Retired: cancel any settings-side waiter, deregister
                    // and stay silent.
                    cancelDisplacedReauth();
                    deregisterListeners();
                    return;
                }
                if (typeof payload.state !== 'string' || payload.state !== stateNonce) {
                    // A foreign flow's callback — not ours to exchange.
                    return;
                }
                deregisterListeners();
                // Activity lease (codex r7 P1-1): the popup wait may have
                // outlived the 120 s guard (user sitting on the provider
                // page), and a mid-exchange takeover let the OLD account win
                // over the user's latest choice. Re-arm the guard for the
                // exchange+verification window so no new OAuth can start
                // while this one commits; it releases below when the flow
                // fully ends.
                this._oauthFlowGuardUntil = Date.now() + 90000;
                try {
                    await this._exchangeOAuthCallback(
                        provider.id, purpose, payload, true, provider.display_name,
                        boundLoginFlow, groupCurrent, myReauthResolver);
                } catch (e) {
                    // The exchange swallows superseded-flow errors itself
                    // (r5/r7); reaching here means this flow still owns the
                    // desktop. A LOGIN failure is ours to show on the login
                    // form; link/reauth failures must NOT go through
                    // _showLoginError — it clears the password login's
                    // staged credentials (r7 P1-3) — they resolve their own
                    // waiter and toast instead.
                    if (isLoginPurpose) {
                        this._showLoginError(String(e.message || e));
                    } else {
                        cancelDisplacedReauth();
                        this.showToast(String(e.message || e), 6000);
                    }
                }
                if (!groupCurrent()) {
                    // Displaced MID-EXCHANGE: the result (success or the
                    // fence's silent drop above) belongs to nobody now.
                    // These listeners are already deregistered, so no later
                    // event will run the retirement path — settle our own
                    // reauth waiter HERE or it never settles (r8 F3).
                    settleReauthFailure();
                    return;
                }
                // Close and release only while we still own the desktop
                // flow, re-checked AFTER the close await: a takeover during
                // the close IPC means the guard now belongs to the newer
                // flow and must survive (r7 P1-2). The native close targets
                // the fixed "oauth" window label, which a newer flow's
                // popup may own.
                if (groupCurrent()) {
                    try { await window.__TAURI__.core.invoke('close_oauth_window'); } catch (_) {}
                    if (groupCurrent()) this._oauthFlowGuardUntil = 0;
                }
            }, { target: window.__omtEventTarget && window.__omtEventTarget() });
            if (startupDead()) {
                cleanupDesktopStartup();
                return;
            }
            unlistenError = await listenAppEvent('oauth-error', async (event) => {
                if (!groupCurrent()) {
                    cancelDisplacedReauth();
                    deregisterListeners();
                    return;
                }
                deregisterListeners();
                const payload = event.payload || {};
                const msg = typeof payload.message === 'string' && payload.message
                    ? payload.message
                    : ((this.t && this.t('login_failed')) || 'Sign-in failed.');
                if (isLoginPurpose) {
                    this._showLoginError(msg);
                } else {
                    // Settings flows never touch the login form's staged
                    // credentials (r7 P1-3); settle their waiter and toast.
                    cancelDisplacedReauth();
                    this.showToast(String(msg), 6000);
                }
                // Guard releases only with ownership retained (r6 P1-2),
                // re-checked after the close await (r7 P1-2).
                if (groupCurrent()) {
                    try { await window.__TAURI__.core.invoke('close_oauth_window'); } catch (_) {}
                    if (groupCurrent()) this._oauthFlowGuardUntil = 0;
                }
            }, { target: window.__omtEventTarget && window.__omtEventTarget() });
            if (startupDead()) {
                cleanupDesktopStartup();
                return;
            }
            // Install both listeners before the popup opens. A local mock (or
            // an already-authorized provider) can complete quickly enough to
            // emit the result during open_oauth_window.
            await window.__TAURI__.core.invoke('open_oauth_window', {
                url: descriptor.authorizeUrl,
                callbackUrl,
                state: stateNonce,
            });
            if (startupDead()) {
                // The popup may have replaced a newer flow's window before
                // this returned; at least do not keep armed listeners or the
                // opening hint around for a dead flow.
                cleanupDesktopStartup();
                return;
            }

            this._showLoginHint(this.t('tauri_oauth_popup_hint'));
        } catch (e) {
            // Unwind OUR OWN desktop resources on EVERY failure exit — even
            // a superseded flow's rejected listen/open would otherwise leak
            // its already-registered listeners and leave its reauth waiter
            // pending forever (r8 F4). The guard clear inside is still
            // ownership-checked; the error DISPLAY below is what goes
            // silent for a superseded flow.
            // Snapshot BEFORE cleanup (r11 N1): cleanup settles the reauth
            // waiter, which flips the once-flag — judging by the LIVE flag
            // right after would swallow the CURRENT flow's own first
            // startup failure (silent dead click on a settings flow).
            const reauthCompletedBeforeCleanup = reauthCompleted;
            if (cleanupDesktopStartup) cleanupDesktopStartup();
            // A superseded initiation ends silently (r6 P1-1): its failure
            // must not clear the newer flow's password via _showLoginError,
            // nor paint errors over the live UI. (flowDead exempts our own
            // armed guard while our group is current, so a genuine startup
            // failure of OURS falls through to the reporting below.) The
            // reauth settle is idempotent with the cleanup above and covers
            // the pre-desktop exits where no cleanup was installed (r9 N3).
            if (flowDead()) { settleReauthFailure(); return; }
            if (purpose === 'login') {
                this._showLoginError(String(e.message || e));
            } else if (!reauthCompletedBeforeCleanup) {
                // Link/reauth failures never touch the login form's staged
                // credentials (r7 P1-3): settle the bound waiter and toast.
                // A reauth flow whose grant was ALREADY delivered stays
                // successful — its late startup unwind (e.g. a rejected
                // open after the callback landed) must not repaint failure
                // over the verified state (r10 F1).
                settleReauthFailure();
                this.showToast(String(e.message || e), 6000);
            }
        }
    }

    // Waiting-state copy for an in-flight OAuth flow. Re-reads #loginError
    // here: this branch also runs from the settings tab where the element
    // does not exist at all (omtn main UI) — there a toast stands in, since
    // a silent hint reads as "nothing happened" (field-found on omtn-win).
    // onAction renders an inline "cancel" affordance next to the copy: the
    // system-browser flow holds the flow guard for its whole (now 30-minute)
    // window, and without an explicit cancel a user who abandoned the sheet
    // would be locked out of every sign-in button until it expires.
    _showLoginHint(hint, { onAction, actionLabel } = {}) {
        const errEl = document.getElementById('loginError');
        if (errEl) {
            errEl.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))('');
            errEl.style.display = 'block';
            errEl.style.color = 'var(--omt-muted)';
            const hintP = document.createElement('p');
            hintP.style.fontSize = '13px';
            hintP.textContent = hint;
            errEl.appendChild(hintP);
            if (onAction && actionLabel) {
                const cancel = document.createElement('button');
                cancel.type = 'button';
                cancel.className = 'modal-btn';
                cancel.style.marginTop = '6px';
                cancel.textContent = actionLabel;
                cancel.addEventListener('click', () => {
                    errEl.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))('');
                    errEl.style.display = 'none';
                    onAction();
                });
                errEl.appendChild(cancel);
            }
        } else {
            this.showToast(hint, 4000);
        }
    }

    // Abort an in-flight system-browser flow: bump the poll generation (the
    // loop self-terminates on the next isCurrent() check and its abort
    // controller kills the in-flight request) and release the flow guard so
    // the sign-in buttons are immediately clickable again.
    _cancelSystemBrowserOAuth() {
        this._oauthPollGeneration = (this._oauthPollGeneration || 0) + 1;
        if (this._oauthPollAbort) { try { this._oauthPollAbort.abort(); } catch (_) {} }
        this._oauthPollAbort = null;
        // The shell handoff listener of the cancelled flow goes with it
        // (its promise settles with nothing, which the flow ignores).
        this._disposeOAuthHandoff();
        this._oauthFlowGuardUntil = 0;
    }

    // Drop the current flow's shell handoff listener (issue #16 W1-01 step
    // 2). Idempotent; settles the waiting flow with "nothing handed back".
    _disposeOAuthHandoff() {
        const dispose = this._oauthHandoffDispose;
        this._oauthHandoffDispose = null;
        if (typeof dispose === 'function') { try { dispose(); } catch (_) {} }
    }

    // issue #16 W1-01 step 2: listen for the shell handing back the OAuth
    // result ({ code, state } — see shell_bridge.js onOAuthHandoff) BEFORE
    // the consent surface opens, so a result can never arrive early.
    //
    // The fence mirrors the desktop popup listener group: a result is only
    // ours if THIS flow is still current (its poll generation — bumped by
    // any newer flow, the cancel button and handleLogin) AND its state is
    // exactly this flow's server-minted state. The state never leaves this
    // flow: it travels only through the provider's redirect into whoever's
    // browser finished the consent, and comes back through the shell link.
    // Anything else — a stale flow's late result, a link crafted with another
    // state (any app or web page can fire the omt-oauth scheme) — is not
    // exchanged and not even reported.
    //
    // Resolves to { promise, dispose }, or null when the shell advertised
    // the capability but has no working channel (fail closed: without the
    // handoff there is nothing to redeem, since omts parked nothing).
    async _armOAuthHandoff(state, isCurrent) {
        const bridge = window.__omtShellBridge;
        if (!bridge || typeof bridge.onOAuthHandoff !== 'function') return null;
        let deliver;
        const promise = new Promise(resolve => { deliver = resolve; });
        let unsubscribe = null;
        let done = false;
        const dispose = () => {
            if (done) return;
            done = true;
            if (this._oauthHandoffDispose === dispose) this._oauthHandoffDispose = null;
            if (unsubscribe) { try { unsubscribe(); } catch (_) {} }
            deliver(null);
        };
        this._oauthHandoffDispose = dispose;
        let un;
        try {
            un = await bridge.onOAuthHandoff(window, this._shellInfo, (result) => {
                if (done) return;
                if (!isCurrent() || !result) { dispose(); return; }
                // Another flow's state: not ours to exchange. Keep listening.
                if (result.state !== state) return;
                deliver(result);
                dispose();
            });
        } catch (_) {
            un = false;
        }
        if (!un) { dispose(); return null; }
        unsubscribe = un;
        if (done) { try { un(); } catch (_) {} return null; }
        return { promise, dispose };
    }

    // Open the OAuth consent surface in the system browser.
    //
    // Shells advertising oauth_session open the consent surface via
    // ASWebAuthenticationSession (iOS) — the callback page's scheme
    // hop collapses it automatically once the exchange lands; plain
    // SFSafariViewController has no dismissal API and needed a
    // manual Done tap (3.86.28 field report). Older shells keep the
    // plain open and the manual return.
    async _openSystemBrowserOAuth(authorizeUrl) {
        if (this._shellInfo && this._shellInfo.oauth_session === true) {
            await this._hostInvoke('open_oauth_session', { url: authorizeUrl });
        } else {
            await this._hostInvoke('open_external_url', { url: authorizeUrl });
        }
    }

    // issue #16 W1-01 step 2: the system-browser flow where the SHELL
    // redeems the state. Nothing is parked for a poll — omts only answers
    // the exchange that carries this flow's poll token — so the flow waits
    // for the shell to hand back the code, then exchanges right here. The
    // wait is bounded like the poll (omts's init-state TTL); the listener is
    // disposed by the caller whichever way this returns.
    async _awaitShellHandoff(init, state, authorizeUrl, handoff, isCurrent, boundLoginFlow, provider, purpose) {
        await this._openSystemBrowserOAuth(authorizeUrl);
        if (!isCurrent()) return;
        this._showLoginHint(this.t('oauth_system_browser_hint'), {
            actionLabel: this.t('oauth_flow_cancel'),
            onAction: () => this._cancelSystemBrowserOAuth(),
        });
        let timer;
        const timeout = new Promise((_, reject) => {
            timer = setTimeout(() => reject(new Error(this.t('oauth_poll_timeout'))), 1800000);
        });
        let result = null;
        try {
            result = await Promise.race([handoff.promise, timeout]);
        } finally {
            clearTimeout(timer);
        }
        // Handed back nothing: cancelled or superseded while waiting.
        if (!isCurrent() || !result) return;
        await this._exchangeOAuthCallback(
            provider.id, purpose, { code: result.code, state, poll_token: init.poll_token },
            true, provider.display_name, boundLoginFlow, isCurrent);
        if (isCurrent()) this._oauthFlowGuardUntil = 0;
    }

    // Plan B (Google on mobile shells): the consent page lives in the system
    // browser, so nothing navigates this webview. Hand the authorize URL to
    // the shell, then poll omts until the browser-side exchange parks the
    // one-shot result. 204 = keep waiting, 200 = claim delivered, 429 =
    // back off (per-IP poll bucket is shared with other shells behind the
    // same NAT), anything else = the flow cannot recover by waiting. The
    // open is invoked STRICTLY (openExternalUrl's fallback would swallow a
    // failed open and leave this loop waiting for a browser that never
    // opened), each request is abort-bounded, and a superseding flow
    // invalidates this loop's generation. Every exit resets the flow guard
    // so the next attempt starts clean; a user who simply never comes back
    // is unblocked by the guard's own expiry.
    //
    // `options.handoff` (issue #16 W1-01 step 2) is the shell-exchange form:
    // the page already made omts record that mode for this state (init
    // echoed `exchange_mode: "shell"`), so there is nothing to poll — the
    // flow waits for the shell's handoff instead (_awaitShellHandoff).
    // Without it this is the callback-page exchange plus the poll loop.
    async _runSystemBrowserOAuth(init, state, authorizeUrl, boundLoginFlow = null, { handoff = false, provider = null, purpose = 'login' } = {}) {
        const generation = (this._oauthPollGeneration = (this._oauthPollGeneration || 0) + 1);
        // A superseding flow aborts the previous flow's in-flight request
        // immediately. Controllers are PER REQUEST (codex r4 #3): an abort
        // poisons its signal forever, so reusing one across retries would
        // turn a single timeout into a permanently failing loop.
        if (this._oauthPollAbort) { try { this._oauthPollAbort.abort(); } catch (_) {} }
        // …and takes over the shell handoff listener slot the same way.
        this._disposeOAuthHandoff();
        const isCurrent = () => generation === this._oauthPollGeneration;
        // Poll/flow window must match omts's oauth init-state TTL (1800s):
        // a REAL first-time device sign-in (account chooser + password/2FA +
        // consent in the system sheet) routinely exceeds 5 minutes, and a
        // dead poll means the parked grant is never claimed (TestFlight
        // 3.86.27 field report). The server holds the grant itself for 2x
        // this window.
        this._oauthFlowGuardUntil = Date.now() + 1800000;
        try {
            if (!this._hostInvoke) throw new Error(this.t('oauth_invalid_configuration'));
            const handoffArmed = handoff ? await this._armOAuthHandoff(state, isCurrent) : null;
            if (handoff && !handoffArmed) {
                // Superseded while the listener was being armed: the newer
                // flow owns the slot — end silently, like the poll path.
                if (!isCurrent()) return;
                throw new Error(this.t('oauth_handoff_unavailable'));
            }
            if (handoffArmed) {
                try {
                    await this._awaitShellHandoff(
                        init, state, authorizeUrl, handoffArmed, isCurrent, boundLoginFlow, provider, purpose);
                } finally {
                    handoffArmed.dispose();
                }
                return;
            }
            await this._openSystemBrowserOAuth(authorizeUrl);
            if (!isCurrent()) return;
            this._showLoginHint(this.t('oauth_system_browser_hint'), {
                actionLabel: this.t('oauth_flow_cancel'),
                onAction: () => this._cancelSystemBrowserOAuth(),
            });
            const deadline = Date.now() + 1800000;
            let waitMs = 1500;
            while (Date.now() < deadline) {
                if (!isCurrent()) return;
                let response = null;
                let result = null;
                try {
                    // The abort budget covers headers AND body read: a stalled
                    // body must not extend past the deadline either (codex r3
                    // P2-3).
                    const controller = new AbortController();
                    this._oauthPollAbort = controller;
                    const remaining = Math.max(deadline - Date.now(), 0);
                    const abortTimer = setTimeout(
                        () => controller.abort(), Math.min(30000, remaining));
                    try {
                        response = await this._fetch('/api/v1/auth/oauth/poll', {
                            method: 'POST',
                            headers: { 'Content-Type': 'application/json' },
                            body: JSON.stringify({ state, poll_token: init.poll_token }),
                            signal: controller.signal,
                        });
                        // Superseded flows must not even read the body —
                        // their result can never be applied.
                        if (!isCurrent()) return;
                        if (response.status === 200) {
                            result = await response.json();
                        }
                    } finally {
                        clearTimeout(abortTimer);
                    }
                } catch (_) {
                    // Network hiccup or aborted slow request: keep waiting
                    // within the overall deadline. The NEXT request gets a
                    // fresh, un-aborted controller.
                    response = null;
                }
                if (response && response.status === 200) {
                    // Re-check after every await: a stale loop must never
                    // apply its (possibly different-account) result over the
                    // current flow (codex r3 P1-1).
                    if (!isCurrent()) return;
                    if (Date.now() >= deadline) throw new Error(this.t('oauth_poll_timeout'));
                    // The parked outcome is purpose-discriminated: a link
                    // flow claims {purpose:'link', linked:true} (settings
                    // refresh) instead of a login JWT.
                    if (result && result.purpose === 'link') {
                        await this._applyOAuthLinkResult(result);
                        if (isCurrent()) this._oauthFlowGuardUntil = 0;
                        return;
                    }
                    // Not-linked sign-in: omts parked a claimable link
                    // ticket (with its flow nonce) for THIS shell — the
                    // poll credential is the delivery channel, so the
                    // ticket is as bound to this flow as the SPA popup's.
                    // Store it, surface the sign-in notice, and stay on the
                    // login page: the user signs in with username/password
                    // and the ticket is claimed automatically (with an
                    // explicit confirm) at showTerminal time.
                    if (result && result.purpose === 'login_not_linked'
                        && typeof result.link_ticket === 'string' && result.link_ticket) {
                        this._storePendingOAuthLinkTicket(
                            result.provider_id, result.link_ticket,
                            result.external_username, result.flow_nonce);
                        try {
                            if (this._oauthProvidersPromise) await this._oauthProvidersPromise;
                        } catch (_) {}
                        this._showOAuthNotLinkedNotice(this._oauthDisplayName(result.provider_id));
                        if (isCurrent()) this._oauthFlowGuardUntil = 0;
                        return;
                    }
                    // The guard stays UP through verification (codex r4 #1):
                    // a superseding sign-in must not interleave while this
                    // flow's testAuth is in flight. Ownership binds at
                    // initiation (codex r5 P1-1): the poll generation dies
                    // with the FIRST superseding password submit, but the
                    // login-flow binding also fences results arriving after
                    // a takeover that the generation alone missed.
                    await this._applyOAuthLoginResult(result, true, isCurrent, boundLoginFlow);
                    if (isCurrent()) this._oauthFlowGuardUntil = 0;
                    return;
                }
                if (response && response.status === 429) {
                    waitMs = Math.min(waitMs * 2, 15000);
                } else if (response && response.status !== 204) {
                    // issue #16 W1-01: omts pins the parked result to the
                    // network the exchange ran on. A refusal for another
                    // network is not a transient glitch — tell the user
                    // what happened instead of the generic "retry".
                    if (response.status === 403) {
                        const body = await response.json().catch(() => null);
                        if (body && body.error === 'poll origin mismatch') {
                            throw new Error(this.t('oauth_poll_origin_mismatch'));
                        }
                        if (body && body.error === 'account disabled') {
                            throw new Error(this.t('oauth_account_disabled'));
                        }
                    }
                    throw new Error(this.t('oauth_poll_failed'));
                } else if (response) {
                    waitMs = 1500;
                }
                if (!isCurrent()) return;
                await new Promise(resolve => setTimeout(resolve, waitMs));
            }
            throw new Error(this.t('oauth_poll_timeout'));
        } catch (e) {
            // Only the CURRENT flow may release the guard — a stale loop's
            // late exception would unblock sign-in while the new flow is
            // still waiting (codex r3 P1-1).
            if (isCurrent()) this._oauthFlowGuardUntil = 0;
            throw e;
        }
    }

    _showLoginError(msg) {
        this._pendingPassword = null;
        const el = document.getElementById('loginError');
        // The settings view can report OAuth errors while the login form is hidden.
        for (let parent = el?.parentElement; parent; parent = parent.parentElement) {
            if (parent.style.display === 'none') return this.showToast(String(msg), 6000);
        }
        if (el) {
            el.textContent = msg;
            el.style.display = 'block';
            el.scrollIntoView?.({ block: 'nearest' });
            return;
        }
        this.showToast(String(msg), 6000);
    }

    _hideLoginError() {
        const el = document.getElementById('loginError');
        if (el) el.style.display = 'none';
    }

    _retireLogin() {
        this._loginFlowSeq = (this._loginFlowSeq || 0) + 1;
        this._loginTicket = null;
        this._pendingPassword = null;
        this._oauthPollGeneration = (this._oauthPollGeneration || 0) + 1;
        this._disposeOAuthHandoff();
        // Leave the separate settings link and reauthentication listeners active.
        this._oauthDesktopLoginGen = (this._oauthDesktopLoginGen || 0) + 1;
        this._oauthFlowGuardUntil = 0;
    }

    async handleLogin() {
        this._retireLogin();
        const flow = this._loginFlowSeq;
        this._hideLoginError();
        const username = document.getElementById('loginUsername').value.trim();
        const password = document.getElementById('loginPassword').value;
        if (!username || !password) {
            this._showLoginError(this.t('login_required_fields'));
            return;
        }
        const btn = document.getElementById('loginSubmitBtn');
        btn.disabled = true;
        btn.textContent = this.t('signing_in');
        try {
            const resp = await this._fetch('/auth/login', {
                method: 'POST',
                headers: { 'Content-Type': 'application/json' },
                body: JSON.stringify({ username, password }),
            });
            const data = await resp.json();
            // A newer submission (or going back) ended this flow: applying
            // the stale response would overwrite its ticket/password or
            // paint its forms with this flow's error (codex r2 P1).
            if ((this._loginFlowSeq || 0) !== flow) return;
            if (resp.ok) {
                this._storeToken(data);
                if (data.requires_totp) {
                    this._loginTicket = data.login_ticket;
                    this._pendingPassword = password;
                    document.getElementById('loginFormStep').style.display = 'none';
                    const loginTabs = document.getElementById('loginTabs');
                    if (loginTabs) loginTabs.hidden = true;
                    document.getElementById('totpStep').style.display = 'block';
                    document.getElementById('totpCode').focus();
                    // A previous flow's hung submit may have left the
                    // button disabled (codex r3).
                    const tbtn = document.getElementById('totpSubmitBtn');
                    if (tbtn) { tbtn.disabled = false; tbtn.textContent = this.t('verify'); }
                } else {
                    await this._finishLoginFlow(data, password, flow);
                }
            } else {
                // Server errors carry a stable code (OMT-...) since 3.86.29;
                // surface it so the user can look the scenario up in Help.
                // Older servers send no code — display stays message-only.
                const summary = window.__omtErrorLookup && data.code
                    ? window.__omtErrorLookup.formatErrorCode(data.code, this._i18n?.getLanguage?.() || 'en')
                    : null;
                // Same missing-entry degradation as _errorCodeLine: a t() that
                // returns the key must never replace the server's own message.
                let loginError = data.error || this.t('login_failed');
                if (data.error === 'account disabled') loginError = this.t('oauth_account_disabled');
                // issue #16 W1-03: the per-network ATTEMPT limit (Retry-After
                // 300) carries a stable reason so this page shows its own
                // localized copy — the server text is English and the code's
                // summary is shared with the 15-minute failure limit.
                if (resp.status === 429 && data.reason === 'ip_login_attempts') {
                    const localized = this.t('login_error_network_attempts_limited');
                    if (localized !== 'login_error_network_attempts_limited') loginError = localized;
                }
                if (summary) {
                    const rendered = this.t('login_error_with_code', { message: loginError, code: summary });
                    loginError = rendered === 'login_error_with_code'
                        ? loginError + ' (' + summary + ')'
                        : rendered;
                }
                this._showLoginError(loginError);
            }
        } catch (e) {
            if ((this._loginFlowSeq || 0) === flow) {
                this._showLoginError(this.t('login_network_error', { message: e.message }));
            }
        } finally {
            btn.disabled = false;
            btn.textContent = this.t('sign_in');
        }
    }

    async handleTotpVerify() {
        // Submit lock, keyed by flow: Enter and the button both land here,
        // and two concurrent submits race on the single-use ticket (one
        // consumes it, the other's failure prefetches credentials back
        // after the first already logged in). Keying by flow keeps an
        // ABANDONED flow's hung request from blocking a fresh login's
        // TOTP submit forever — its finally only clears its own lock.
        const flow = this._loginFlowSeq || 0;
        if (this._totpVerifyInFlight === flow) return;
        this._hideLoginError();
        const code = document.getElementById('totpCode').value.trim();
        if (!code || code.length !== 6) {
            this._showLoginError(this.t('settings_totp_code_required'));
            return;
        }
        const remember = document.getElementById('totpRemember').checked;
        const days = parseInt(document.getElementById('totpRememberDays').value) || 30;
        const btn = document.getElementById('totpSubmitBtn');
        this._totpVerifyInFlight = flow;
        btn.disabled = true;
        btn.textContent = this.t('verify') + '...';
        try {
            // The server consumes the login ticket before checking the code,
            // so a missing ticket (page reload, previous failed attempt)
            // dooms this submit to "invalid or expired login ticket". Get a
            // fresh one first; on failure the user is already back on the
            // password step and this submit is abandoned.
            if (!this._loginTicket) {
                const refreshed = await this._refreshLoginTicket();
                if (refreshed !== 'ticket') return;
            }
            const resp = await this._fetch('/auth/totp-verify', {
                method: 'POST',
                headers: { 'Content-Type': 'application/json' },
                body: JSON.stringify({
                    login_ticket: this._loginTicket,
                    code,
                    remember_device: remember,
                    remember_days: remember ? days : 0,
                }),
            });
            const data = await resp.json();
            if ((this._loginFlowSeq || 0) !== flow) return; // flow moved on mid-flight
            if (resp.ok) {
                await this._finishLoginFlow(data, this._pendingPassword, flow);
            } else {
                // The failed attempt already consumed the ticket (server
                // consumes before validating), so a retry with a new code
                // needs a fresh one. Prefetch it silently — a /auth/login
                // that passes the rate limiter and the password check is
                // refunded, so it costs no budget. Skip the prefetch on 429
                // (account or IP budget drained — it would just 429 too and
                // bounce the user to the password step); the next submit
                // then ends this flow on the password form with a visible
                // reason, because the stored password was cleared along
                // with the error below.
                this._loginTicket = null;
                // Launch BEFORE _showLoginError clears the stored password:
                // the refresh must capture it while the flow is still alive.
                if (resp.status !== 429) void this._refreshLoginTicket();
                this._showLoginError(data.error || this.t('login_verification_failed'));
            }
        } catch (e) {
            // Network error: the request may or may not have reached the
            // server. Treat the ticket as burned, but don't prefetch — we
            // can't know whether the password stage would race a submit
            // that actually went through. A stale flow's error must not
            // clear the CURRENT flow's password via _showLoginError
            // (codex r2 P1) — guard the whole display.
            if ((this._loginFlowSeq || 0) === flow) {
                this._loginTicket = null;
                this._showLoginError(this.t('login_network_error', { message: e.message }));
            }
        } finally {
            // Only the flow that owns the lock also restores the button:
            // a superseded request must not re-enable/re-label under a
            // newer flow that reset it (codex r3).
            if (this._totpVerifyInFlight === flow) {
                this._totpVerifyInFlight = null;
                btn.disabled = false;
                btn.textContent = this.t('verify');
            }
        }
    }

    // Single-flight wrapper around the ticket refresh, keyed by login flow:
    // within one flow, the prefetch launched by a failed attempt and an
    // eager re-submit share ONE password-stage run (_showLoginError cleared
    // the stored password, so a second flight could not capture it). A
    // DIFFERENT flow must never join an older flow's flight — that request
    // resolves 'stale' and would strand the new flow without a refresh
    // (codex r2). An old flight's finally only clears its own record.
    _refreshLoginTicket() {
        const flow = this._loginFlowSeq || 0;
        if (this._loginTicketRefresh && this._loginTicketRefresh.flow === flow) {
            return this._loginTicketRefresh.promise;
        }
        const promise = this._doRefreshLoginTicket().finally(() => {
            if (this._loginTicketRefresh && this._loginTicketRefresh.promise === promise) {
                this._loginTicketRefresh = null;
            }
        });
        this._loginTicketRefresh = { flow, promise };
        return promise;
    }

    // Re-run the password stage to obtain a fresh single-use login ticket
    // after totp-verify consumed the previous one. Returns one of:
    //   'ticket'   — fresh ticket stored, caller may submit the code
    //   'loggedin' — the response was a FULL login success (TOTP disabled
    //                server-side since the first stage, or a trusted-device
    //                cookie satisfied it); login completed, caller abandons
    //   'stale'    — the login flow moved on while this was in flight
    //                (user went back / logged in / completed login); no
    //                state was touched
    //   'failed'   — password rejected, rate-limited or network error; the
    //                user is on the password step with the reason shown
    async _doRefreshLoginTicket() {
        const flow = this._loginFlowSeq || 0;
        const usernameEl = document.getElementById('loginUsername');
        const username = usernameEl ? usernameEl.value.trim() : '';
        const password = this._pendingPassword;
        if (!username || !password) {
            this.showLoginStep();
            // Same as the failure path below: never bounce to the password
            // form without saying why (codex r2 — this branch is the
            // 429/network-error aftermath, the password died with the
            // error that cleared it).
            this._showLoginError(this.t('login_reauth_prompt'));
            return 'failed';
        }
        let resp = null;
        let data = null;
        try {
            resp = await this._fetch('/auth/login', {
                method: 'POST',
                headers: { 'Content-Type': 'application/json' },
                body: JSON.stringify({ username, password }),
            });
            data = await resp.json();
        } catch (e) {
            resp = null;
        }
        // Applying a stale response would overwrite the new flow's
        // ticket/password or yank its forms (codex review P1: account A's
        // late refresh clobbering account B's fresh login).
        if ((this._loginFlowSeq || 0) !== flow) return 'stale';
        if (resp && resp.ok && data) {
            if (data.requires_totp) {
                this._loginTicket = data.login_ticket;
                // Keep the flow alive: _showLoginError cleared the field
                // after the failure that triggered this refresh, but later
                // wrong codes will need to re-run the password stage too.
                this._pendingPassword = password;
                return 'ticket';
            }
            // Full login (TOTP disabled server-side since the first
            // stage, or a trusted-device cookie satisfied it): complete
            // it instead of discarding a valid session. The helper keeps
            // a background `void` caller rejection-safe and drops
            // superseded-flow failures as 'stale' (codex r2/r3).
            return await this._finishLoginFlow(data, password, flow);
        }
        this._loginTicket = null;
        this.showLoginStep();
        // showLoginStep just hid the previous error; explain why the user
        // is back on the password form instead of silently swapping it.
        const reason = resp
            ? ((data && data.error) ? data.error : ('HTTP ' + resp.status))
            : 'network error';
        this._showLoginError(this.t('login_reauth_prompt') + ': ' + reason);
        return 'failed';
    }

    // Completion phase shared by every login path (password, TOTP,
    // refreshed full login): store the token, initialize crypto — which
    // can wait on the identity-protection prompt for minutes — then
    // finish. Phase-1 (store + crypto) failures of a SUPERSEDED flow are
    // dropped as 'stale': a late crypto rejection must not clear the
    // newer flow's credentials or paint its forms (codex r3). Phase 2
    // (`_loginSuccess`) bumps the flow itself, so its failures are
    // reported for the current state with credentials cleaned.
    async _finishLoginFlow(data, password, flow) {
        try {
            this._storeToken(data);
            if (!this._isTauri && !this._nativeIdentityBridge) {
                await this._initCrypto(password, () => (this._loginFlowSeq || 0) !== flow);
            }
            if ((this._loginFlowSeq || 0) !== flow) return 'stale';
        } catch (e) {
            if ((this._loginFlowSeq || 0) !== flow) return 'stale';
            this._loginTicket = null;
            this._pendingPassword = null;
            // Back to the password form: with the ticket AND password
            // cleared, staying on the TOTP step wedges the next submit on
            // the no-password bounce (codex r4 P2).
            this.showLoginStep();
            this._showLoginError(this.t('login_failed_detail', { message: e && e.message ? e.message : e }));
            return 'failed';
        }
        const genAtCompletion = this._loginFlowSeq || 0;
        try {
            await this._loginSuccess();
        } catch (e) {
            // _loginSuccess bumps the flow itself, so the completing
            // generation is genAtCompletion + 1; a LATER value means a
            // newer flow took over mid-completion — its credentials must
            // survive this failure (codex r4).
            if ((this._loginFlowSeq || 0) > genAtCompletion + 1) return 'stale';
            this._loginTicket = null;
            this._pendingPassword = null;
            this._showLoginError(this.t('login_failed_detail', { message: e && e.message ? e.message : e }));
            return 'failed';
        }
        return 'loggedin';
    }

    showLoginStep() {
        // Going back to the password form ends the current login flow: a
        // still-in-flight ticket refresh must not apply its result to it,
        // and the held ticket/password are invalidated with the flow —
        // keeping them lets a stale refresh revive credentials for a
        // flow the user already abandoned (codex r2).
        this._loginFlowSeq = (this._loginFlowSeq || 0) + 1;
        this._loginTicket = null;
        this._pendingPassword = null;
        this._hideLoginError();
        document.getElementById('loginFormStep').style.display = 'block';
        document.getElementById('totpStep').style.display = 'none';
        document.getElementById('registerStep').style.display = 'none';
        this._selectLoginTab('loginTab');
        const loginTabs = document.getElementById('loginTabs');
        if (loginTabs) loginTabs.hidden = this._oauthOpenRegistration !== true;
        // The TOTP submit button is shared across flows; a hung request
        // from the abandoned flow leaves it disabled, wedging the NEXT
        // flow's submit UI (codex r3). Its finally only re-enables when
        // it still owns the flow, so reset here too.
        const tbtn = document.getElementById('totpSubmitBtn');
        if (tbtn) { tbtn.disabled = false; tbtn.textContent = this.t('verify'); }
    }

    showRegisterForm() {
        if (this._oauthOpenRegistration !== true) return;
        this.showLoginStep();
        document.getElementById('loginFormStep').style.display = 'none';
        document.getElementById('registerStep').style.display = 'block';
        this._selectLoginTab('registerTab');
        document.getElementById('regUsername').focus();
    }

    _selectLoginTab(selectedId) {
        for (const id of ['loginTab', 'registerTab']) {
            const tab = document.getElementById(id);
            if (!tab) continue;
            tab.setAttribute('aria-selected', String(id === selectedId));
            tab.tabIndex = id === selectedId ? 0 : -1;
        }
    }

    async handleRegister() {
        const button = document.getElementById('registerSubmitBtn');
        if (this._oauthOpenRegistration !== true || !button || button.disabled) return;
        this._hideLoginError();
        const username = document.getElementById('regUsername').value.trim();
        const password = document.getElementById('regPassword').value;
        const confirm = document.getElementById('regPasswordConfirm').value;
        if (!username || !password) {
            this._showLoginError(this.t('login_required_fields'));
            return;
        }
        if (password !== confirm) {
            this._showLoginError(this.t('identity_protect_mismatch'));
            return;
        }
        const flow = this._loginFlowSeq;
        button.disabled = true;
        try {
            const resp = await this._fetch('/auth/register', {
                method: 'POST',
                headers: { 'Content-Type': 'application/json' },
                body: JSON.stringify({ username, password, display_name: username }),
            });
            const data = await resp.json();
            if (this._loginFlowSeq !== flow || !button.isConnected) return;
            if (resp.ok) {
                document.getElementById('regPassword').value = '';
                document.getElementById('regPasswordConfirm').value = '';
                this.showLoginStep();
                document.getElementById('loginUsername').value = username;
                if (data.approval_required === true) {
                    this._showLoginHint(this.t('registration_awaiting_approval'));
                    return;
                }
                document.getElementById('loginPassword').value = password;
                await this.handleLogin();
            } else {
                this._showLoginError(data.error || this.t('registration_failed'));
            }
        } catch (e) {
            if (this._loginFlowSeq === flow && button.isConnected) {
                this._showLoginError(this.t('login_network_error', { message: e.message }));
            }
        } finally {
            button.disabled = false;
        }
    }

    // #28 (inactivity lifecycle): on every authenticated entry, (a) show
    // the account-retention policy once per browser session when this
    // server enforces it, and (b) claim the one-shot recovery hint —
    // devices that were offline when an auto-disabled account got
    // reactivated and may need `omtc resume`. Best-effort: never blocks
    // and never errors the boot.
    async _inactivityNotice(versionInfo) {
        try {
            const policy = versionInfo && versionInfo.inactivity_policy;
            if (policy && policy.enabled && !sessionStorage.getItem('omt_inactivity_notice')) {
                sessionStorage.setItem('omt_inactivity_notice', '1');
                this.showToast(this.t('inactivity_policy_notice', {
                    days: policy.disable_days, deleteDays: policy.delete_days,
                }), 9000);
            }
            const hint = await this.api('GET', '/api/v1/user/recovery-hint');
            const devices = (hint && hint.devices) || [];
            if (devices.length) {
                const names = devices.map(d => d.device_name || (d.device_id || '').slice(0, 8)).join(', ');
                this.showMessage(this.t('inactivity_recovery_title'),
                    this.t('inactivity_recovery_body', { devices: names }), 'info');
            }
        } catch (e) { /* best-effort notice */ }
    }

    _saveWorkspaceForReload() {
        try {
            const scope = this._splitLayoutKey();
            const split = this._splitView;
            const mobileViews = this._splitMobileViews;
            if (scope && document.getElementById('terminalView')?.style.display !== 'none'
                && (split || this.currentSessionId || mobileViews?.size)) {
                let state = { scope, mode: 'normal', sid: this.currentSessionId };
                if (split || mobileViews?.size) {
                    state = { scope, mode: 'split', layoutId: split?.layoutId || 'normal', inPlace: split?.inPlace };
                    if (mobileViews) {
                        state.mobileViews = Array.from(mobileViews.keys());
                        state.normal = split ? this._splitNormalView?.activeSessionId : this.currentSessionId;
                    }
                }
                sessionStorage.setItem('omt_workspace_reload', JSON.stringify(state));
            } else {
                sessionStorage.removeItem('omt_workspace_reload');
            }
        } catch (_) { /* Session storage may be disabled. */ }
    }

    _takeWorkspaceForReload() {
        try {
            const state = JSON.parse(sessionStorage.getItem('omt_workspace_reload') || 'null');
            sessionStorage.removeItem('omt_workspace_reload');
            if (state?.scope && state.scope === this._splitLayoutKey()) return state;
        } catch (_) {}
        return null;
    }

    _normalSessionStorageKey() {
        const scope = this._shellInfo?.mobile_shell ? 'mobile' : window.__OMT_NORMAL_WINDOW__;
        if (!scope) return null;
        const account = this._splitLayoutKey();
        return account ? 'omt_normal_session:' + account + ':' + scope : null;
    }

    _rememberNormalSession(sid) {
        const normalSessionKey = this._normalSessionStorageKey();
        if (!normalSessionKey || !sid) return;
        try { localStorage.setItem(normalSessionKey, sid); } catch (_) {}
    }

    _restoreRememberedNormalSession(normalSessionKey) {
        if (normalSessionKey === this._pendingNormalSessionKey) this._pendingNormalSessionKey = null;
        if (!normalSessionKey || normalSessionKey !== this._normalSessionStorageKey() || this.currentSessionId || this._splitView
            || document.getElementById('terminalView')?.style.display === 'none') return;
        try {
            const sid = localStorage.getItem(normalSessionKey);
            if (sid) this._resumeWindowSession({ sid, scope: this._splitLayoutKey() });
        } catch (error) {
            console.warn('[omt] could not restore the last normal session:', error);
        }
    }

    // The first fetch can be superseded or contain only part of the device
    // catalog. Keep the request until the target arrives or the user moves on.
    _resumeWindowSession(target = this._pendingWindowSession) {
        if (!target) return;
        this._pendingWindowSession = null;
        if (this.currentSessionId || this._splitView || target.scope !== this._splitLayoutKey()
            || document.getElementById('terminalView')?.style.display === 'none') return;
        if (!this.sessions.some(s => s.id === target.sid)) {
            this._pendingWindowSession = target;
            return;
        }
        this.connectTerminal(target.sid);
    }

    _consumeSessionDeepLink() {
        try {
            const params = new URLSearchParams(window.location.search);
            const sid = params.get('session');
            if (!sid) return;
            params.delete('session');
            const search = params.toString();
            window.history.replaceState(null, '',
                window.location.pathname + (search ? '?' + search : '') + (window.location.hash || ''));
            if (!this._workspacePrimaryOffline) {
                this._resumeWindowSession({ sid, scope: this._splitLayoutKey() });
            }
        } catch (e) {
            console.warn('[omt] session deep-link failed:', e);
        }
    }

    // The main pane (sidebar + terminal area) is hidden inline by the
    // views that replace it wholesale (_showServerUrlConfig, the
    // settings=linked OAuth notice). The server-url retry path re-renders
    // the login form WITHOUT restoring the pane, so the first sign-in of
    // such a session landed on a terminal view with header + collapsed
    // soft keyboard only — the whole main pane stayed display:none
    // (3.86.29 TestFlight field report; restart "fixed" it because a cold
    // start never passes through the config form). Every entry into the
    // terminal hands the pane's display back to the stylesheet — idempotent.
    _restoreMainPane() {
        const mainArea = document.getElementById('mainArea');
        if (mainArea) mainArea.style.display = '';
    }

    _updateWorkspaceAccountMenu() {
        const admin = document.getElementById('adminMenuItem');
        const activeAccount = Boolean(this._serverUrl && this._jwtToken && !this._workspacePrimaryUnavailable);
        const hasAccount = activeAccount || this._workspaceProfiles?.some(profile =>
            !profile.direct_device);
        if (admin) {
            const picker = this._shellInfo?.admin_profile_picker === true;
            const mobileAdmin = this._shellInfo?.mobile_workspace_accounts
                && this._workspaceProfiles?.some(profile => profile.role === 'admin' && !profile.needs_sign_in);
            const visible = mobileAdmin || picker && (!this._shellInfo?.workspace_first || hasAccount)
                || this._role === 'admin' && (!this._shellInfo?.workspace_first || activeAccount);
            admin.style.display = visible ? '' : 'none';
        }
        const logout = document.getElementById('logoutMenuItem');
        if (logout) logout.hidden = this._shellInfo?.workspace_first === true && !activeAccount;
    }

    showTerminal() {
        // The native login window closes after committing the verified account.
        if (this._shellInfo?.desktop_shell && new URLSearchParams(location.search).has('profileLogin')) {
            return;
        }
        // A pending OAuth link ticket (verified identity, no account link
        // yet) is claimed as soon as the user is actually authenticated —
        // whether they just signed in, signed up, or had a valid session
        // all along.
        void this._maybeClaimPendingOAuthLink();
        this._restoreMainPane();
        if (!this._shellInfo?.workspace_first) {
            this._showStartupLoading();
        }
        document.getElementById('loginView').style.display = 'none';
        document.getElementById('terminalView').style.display = 'block';
        this._updateWorkspaceAccountMenu();
        this._startPrimaryJwtRenewLoop?.();
        // Additional terminal windows exist only on omtn-win/mac.
        const newWindowMenuItem = document.getElementById('newWindowMenuItem');
        if (newWindowMenuItem) {
            newWindowMenuItem.style.display = this.canOpenTerminalWindow() ? '' : 'none';
        }
        this._syncToolbarPosition?.();
        if (this._syncSplitEntryPoint) this._syncSplitEntryPoint();
        if (this._syncSplitEntryPoint && !this._splitViewportListener) {
            this._splitViewportListener = () => {
                clearTimeout(this._splitViewportTimer);
                this._splitViewportTimer = setTimeout(() => this._syncSplitEntryPoint(), 180);
            };
            window.addEventListener('resize', this._splitViewportListener);
            window.visualViewport?.addEventListener('resize', () => this._positionFloatingKeyboard());
            window.visualViewport?.addEventListener('scroll', () => this._positionFloatingKeyboard());
            window.addEventListener('storage', event => {
                if (event.key === 'omt_toolbar_position') this._syncToolbarPosition();
                if (event.key === 'omt_layout_mode') this.applyLayoutMode?.({ syncSidebar: true });
                if (event.key === 'omt_session_sort_recent'
                    || (event.key && event.key === this._recentSessionKey() && this._recentSessionSortEnabled())) {
                    this.renderSessionList();
                }
                if (event.key?.startsWith('term_session_font:')) {
                    this.applyFontSettings();
                    this._renderSplitChrome();
                    this._syncNavDropdown();
                }
            });
        }
        const profilesEntry = document.getElementById('addProfileMenuItem');
        if (profilesEntry) profilesEntry.hidden = !this._shellInfo?.workspace_first && !this.canSwitchServerProfile?.();
        const ephemeralShellEntry = document.getElementById('ephemeralShellMenuItem');
        if (ephemeralShellEntry) ephemeralShellEntry.hidden = this._shellInfo?.ephemeral_shell !== true;

        // Load omts version details and surface the first-run trust-boundary
        // dialog. Both are best-effort UX — failures here MUST NOT
        // block the terminal from opening (user might still need it to debug).
        if (!this._workspacePrimaryUnavailable) try {
            const serverOrigin = this._serverUrl || window.location.origin;
            // Surface the URL mount prefix in both badges and the dialog so the
            // user can tell sibling instances apart (example.com/omt-prod vs
            // example.com/other). codePath comes from the current page path;
            // serverPath comes from _serverUrl when set (Tauri), else same.
            const prefix = this._deducedPrefix();
            const codePath = prefix;
            const serverPath = this._serverUrl
                ? new URL(this._serverUrl).pathname.replace(/\/$/, '')
                : prefix;
            // Fetch version once for settings; the Version popup refreshes it
            // on demand when opened.
            // Use _fetch so the URL prefix (e.g. /omt-prod) flows through —
            // otherwise this 404s on mount-prefixed deployments.
            this._fetch('/api/v1/version').then(r => r.ok ? r.json() : null).then(info => {
                if (!info || !info.project_version) return;
                this._serverVersion = info.project_version;
                // #28: explain the inactivity lifecycle (and any parked
                // devices) right after every authenticated entry.
                this._inactivityNotice(info);
            }).catch(() => {});
            // First-run onboarding — never block the main UI thread.
            if (!this._shellInfo?.profile?.direct
                && localStorage.getItem('omt_onboarding_confirmed') !== '1') {
                this.showOnboardingDialog(document, {
                    codeOrigin: window.location.origin,
                    serverOrigin: serverOrigin,
                    codePath, serverPath,
                }).then(() => {
                    localStorage.setItem('omt_onboarding_confirmed', '1');
                }).catch(() => {});
            }
        } catch (e) {
            console.warn('[trust] failed to load version / onboarding:', e);
        } else if (typeof this._fetchOmtsVersion === 'function') {
            void this._fetchOmtsVersion().catch(() => {});
        }
        this.isMobile = (this._shellInfo && this._shellInfo.mobile_shell === true) || window.innerWidth <= 640;
        this.applyLayoutMode?.();
        this._syncToolbarPosition?.();
        this._debugMode = false;
        this.applyTheme();
        window.addEventListener('omt-colors-changed', () => this.applyTheme());
        window.addEventListener('storage', event => {
            if (event.key === 'omt_terminal_color_presets_v1'
                || event.key === null || event.key.startsWith(this._terminalColorKeyPrefix)) this.applyTerminalTheme();
        });
        // Listen for system theme changes
        window.matchMedia('(prefers-color-scheme: dark)').addEventListener('change', () => {
            if (this._getThemePref() === 'system') this.applyTheme();
        });
        // Publish the configured terminal font as CSS vars up front so DOM
        // widgets (Files tab, file editor) render with the right font before
        // any xterm instance is created.
        try { this['applyFontSettings'](); } catch (e) {}
        this.initTerminal();
        this.initDesktopNavBtn();
        this.initMobileNavBtn();
        this.initNavDropdownClickAway();
        const params = new URLSearchParams(location.search);
        const splitWindow = this._shellInfo?.split_view && this._shellInfo.desktop_shell && params.get('split') === '1';
        const agentWindow = params.get('agent') === '1' && (this._shellInfo?.desktop_shell
            || (!this._shellInfo?.mobile_shell && this._agentEnabled?.() === true));
        if (!this._workspaceReloadHook) {
            this._workspaceReloadHook = true;
            window.addEventListener('pagehide', () => this._saveWorkspaceForReload());
        }
        this._pendingNormalSessionKey = null;
        this._pendingSplitRestoreKey = null;
        this._pendingWindowSession = null;
        const hasRemoteSessions = () => (this.sessions || []).some(
            s => s && !s.is_local_page && s.session_kind !== 'page',
        );
        const restoredSnapshotInShow = !hasRemoteSessions() && !!this._restoreSessionSnapshot?.();
        if (this._shellInfo?.workspace_first === true
            || restoredSnapshotInShow
            || this.sessions?.some(s => s._cachedAt)
            || this._workspacePrimaryOffline) {
            this.renderSessionList();
            this.renderDeviceList();
            this._hideStartupLoading();
            if (!agentWindow && this._agentReadUiState?.()?.open) {
                this._agentMaybeRestoreOpenOnStartup?.();
            }
        }
        const cachedLayout = this._splitHasCachedSessions?.();
        const deferWorkspace = this._workspacePrimaryOffline && !cachedLayout;
        const workspace = deferWorkspace ? null : this._takeWorkspaceForReload();
        const reloadWorkspace = params.has('session') ? null : workspace;
        if (deferWorkspace || (this._workspacePrimaryOffline && params.has('session'))) {
            const restoredNormal = params.get('restoreNormal') === '1';
            const normalWindow = window.__OMT_NORMAL_WINDOW__;
            this._pendingOfflineRecovery = {
                splitWindow,
                deepLinkSid: params.get('session') || null,
                reloadWorkspace,
                deferReloadWorkspace: !splitWindow && !params.has('session'),
                restoredNormal,
                wantNormalRestore: !splitWindow && !params.has('session')
                    && (!normalWindow || normalWindow === 'main' || restoredNormal),
            };
        } else {
            this._pendingOfflineRecovery = null;
        }
        const linkedId = params.get('session');
        const linkedIsPage = !splitWindow && !agentWindow && !!linkedId && !!this._isPageSession?.(linkedId);
        if (linkedIsPage) {
            this._pageStandaloneHostSessionId = linkedId;
            this._mergeLocalPageSessions?.();
            this._hideStartupLoading();
            this.connectTerminal(linkedId);
        } else if (!splitWindow && !agentWindow && linkedId && this.sessions?.some(s => s.id === linkedId && s._cachedAt)) {
            this._resumeWindowSession({ sid: linkedId, scope: this._splitLayoutKey() });
        }
        void this._splitRecoverArchives?.();
        const startupSessions = this.fetchSessions();
        const layoutSessions = cachedLayout ? Promise.resolve(true) : startupSessions;
        let startupRestore;
        if (agentWindow) {
            this._agentDesktopWindow = true;
            this._hideStartupLoading();
            this.switchAgentView?.(true);
            if (!this._agentWindowShowListener && typeof window.__omtListenEvent === 'function') {
                this._agentWindowShowListener = window.__omtListenEvent('omt-show-agent', () => {
                    this.switchAgentView?.(true);
                });
            }
            void startupSessions;
        } else if (splitWindow) {
            this._splitDesktopWindow = true;
            startupRestore = layoutSessions.then(ready => {
                if (document.getElementById('terminalView').style.display === 'none') return;
                this._hideStartupLoading();
                if (this._workspacePrimaryOffline && !cachedLayout) return;
                return this._startSplitView(ready === true);
            });
        } else if (reloadWorkspace?.mode === 'normal') {
            startupRestore = layoutSessions.then(() => this._resumeWindowSession(reloadWorkspace));
        } else if (reloadWorkspace?.mode === 'split') {
            startupRestore = layoutSessions.then(ready => {
                if (!ready || this._splitView || reloadWorkspace.scope !== this._splitLayoutKey()
                    || !this._canEnterSplitView()) return;
                const id = reloadWorkspace.layoutId;
                if (this._splitRestoreMobileWorkspace?.({ ids: reloadWorkspace.mobileViews, active: id, normal: reloadWorkspace.normal })) return;
                if (id === 'normal') {
                    if (this._splitSession(reloadWorkspace.normal)) this.connectTerminal(reloadWorkspace.normal);
                    return;
                }
                const saved = this._splitReadLayout(this._splitLayoutKey(id));
                if (saved) this._enterSplitView(saved, id, { inPlace: reloadWorkspace.inPlace === true });
            });
        } else if (!params.has('session')) {
            const restoredNormal = params.get('restoreNormal') === '1';
            const normalWindow = window.__OMT_NORMAL_WINDOW__;
            const key = !normalWindow || normalWindow === 'main' || restoredNormal
                ? this._normalSessionStorageKey?.() : null;
            const splitRestore = restoredNormal ? null : this._splitRestoreOnLogin?.(startupSessions);
            startupRestore = Promise.resolve(splitRestore).then(async () => {
                if (!key || this._pendingSplitRestoreKey || this._splitView || this.currentSessionId || key !== this._normalSessionStorageKey()) return;
                if (await layoutSessions || this.sessions.length) this._restoreRememberedNormalSession(key);
                else this._pendingNormalSessionKey = key;
            });
        }
        const startupLoadingTimeout = setTimeout(() => this._hideStartupLoading(), 12000);
        Promise.all([startupSessions, this.fetchDevices(false), startupRestore]).then(([, devicesOk]) => {
            // An empty device list means there is nothing to connect to yet —
            // default to the Devices tab so the add-device guide is the first
            // thing a new user sees. Guarded by devicesOk: a FAILED fetch
            // leaves this.devices at its initial [] and must not read as
            // "server has no devices". Devices present (even all offline)
            // keeps the Sessions default: historical sessions still have
            // review value. Seed the confirmed empty list into allDevices and
            // render NOW so the guide card is visible before the tab's own
            // fetchAllDevices round-trip resolves.
            if (!splitWindow && !this._splitView && devicesOk === true && (this.devices || []).length === 0) {
                this.allDevices = [];
                this.renderDeviceList();
                this.switchTab('devices');
            }
        }).finally(() => {
            clearTimeout(startupLoadingTimeout);
            this._hideStartupLoading();
            if (!splitWindow) this._consumeSessionDeepLink();
            if (!agentWindow) this._agentMaybeRestoreOpenOnStartup?.();
        });
        this._ready = true;
        this._emitCdpEvent('ready', {});
        this.setupMobileKeys();
        // Sidebar: collapsed on narrow drawers (unless no session), open on
        // wide layouts. Wide touch shells (tablets / foldables) share the
        // desktop side-by-side layout — leave their sidebar open unless the
        // user collapses it (omtn#1 bug 2).
        const narrowLayout = this.isNarrowViewport();
        if (this._pageStandaloneHostSessionId) {
            this.sidebarCollapsed = true;
        } else if (narrowLayout && !this.currentSessionId) {
            this.sidebarCollapsed = false;
        } else {
            this.sidebarCollapsed = narrowLayout;
        }
        document.getElementById('sidebar').classList.toggle('collapsed', this.sidebarCollapsed);
        // Sidebar resize (desktop only)
        this._loadSidebarWidth();
        this.initSidebarResize();
        this.initSidebarTabSwipe?.();
        this.initGestures();
        // Default to Sessions tab active
        document.getElementById('tabSessions').classList.add('tab-active');
        if (!this.sidebarCollapsed && this.isNarrowViewport()) {
            document.body.classList.add('mobile-sidebar-open');
        }
        this._syncSidebarDrawerOrder?.();
        // Crossing the 640px breakpoint (rotation, split view, fold/unfold)
        // swaps drawer ↔ side-by-side layout. The drawer's terminal-hiding
        // CSS keys on body.mobile-sidebar-open, which no media query adds or
        // removes on its own — resync it so a wide-open sidebar rotated into
        // a narrow viewport hides the terminal area, and a drawer opened
        // across a rotation into a wide layout drops the class instead of
        // keeping the terminal hidden (omtn#1 bug 2, codex review P2).
        try {
            // Register once per app instance: shells re-enter showTerminal
            // on re-login without a page reload, and a listener per entry
            // would pile up (codex review P3).
            if (!this._narrowMqListenerInstalled) {
                this._narrowMqListenerInstalled = true;
                const narrowMq = window.matchMedia(this._narrowViewportQuery());
                const syncDrawerClass = () => {
                    const narrow = this.isNarrowViewport();
                    if (!narrow && !this._splitView) {
                        this.sidebarCollapsed = false;
                        document.getElementById('sidebar')?.classList.remove('collapsed');
                        this._loadSidebarWidth?.();
                    } else if (narrow && !this._splitView && this.currentSessionId && !this.sidebarCollapsed) {
                        this.sidebarCollapsed = true;
                        document.getElementById('sidebar')?.classList.add('collapsed');
                    }
                    document.body.classList.toggle('mobile-sidebar-open',
                        !this.sidebarCollapsed && narrow);
                    this.applyLayoutMode?.();
                    this._syncSidebarDrawerOrder?.();
                    this._syncNormalWorkspaceTabs?.();
                };
                if (typeof narrowMq.addEventListener === 'function') {
                    narrowMq.addEventListener('change', syncDrawerClass);
                } else if (typeof narrowMq.addListener === 'function') {
                    narrowMq.addListener(syncDrawerClass); // old WebKit
                }
            }
        } catch (_) { /* matchMedia unavailable: layout stays at boot state */ }
        this._syncTerminalAreaGeometry();
        this._installNetworkRecoveryListeners();
        // Refresh active tab data every 5s
        this._mobileRefresh = () => {
            if (this._mobilePaused) return;
            if (this._activeTab === 'sessions') this.fetchSessions();
            else if (this._activeTab === 'devices') this.fetchAllDevices();
            // Pref re-seed backstop (~60s): the prefs_changed WS hint only
            // reaches pages with an open terminal socket — a page sitting on
            // a tab without one converges here instead of rolling another
            // client's pref write back with its stale doc.
            this._prefReSeedTicks = (this._prefReSeedTicks || 0) + 1;
            if (this._prefReSeedTicks >= 12) {
                this._prefReSeedTicks = 0;
                this._syncPrefsFromServer({ force: true });
            }
        };
        clearInterval(this.refreshTimer);
        this.refreshTimer = null;
        this._mobileTransition?.();
        if (!this._mobilePaused) this.refreshTimer ||= setInterval(this._mobileRefresh, 5000);
        // The toolbar menu can follow its anchor when the IME changes the
        // viewport. List menus still close when their rows move.
        const repositionContextMenu = event => {
            // Output in a sibling split pane scrolls its own viewport, not the menu anchor.
            const scroller = event?.target;
            if (scroller && scroller !== window && scroller !== document
                && (!this._menuAnchorEl || !scroller.contains?.(this._menuAnchorEl))) return;
            if (this._positionToolbarSessionMenu()) return;
            this.hideContextMenu();
            this._hideGroupContextMenu();
        };
        window.addEventListener('scroll', repositionContextMenu, true);
        window.visualViewport?.addEventListener('resize', () => this._positionToolbarSessionMenu());
        window.visualViewport?.addEventListener('scroll', () => this._positionToolbarSessionMenu());
        window.addEventListener('resize', () => {
            this.isMobile = (this._shellInfo && this._shellInfo.mobile_shell === true) || window.innerWidth <= 640;
            this._syncToolbarPosition?.();
            this._syncTerminalAreaGeometry();
            this._syncMobileLandscapeHeader();
            this._clampSessionLabelMobile();
            repositionContextMenu();
            // Rotation can cross the mobile threshold — re-evaluate the
            // soft keyboard against the auto-show setting.
            this._updateSoftKeyboardVisibility();
        });
        // Inputbox: Ctrl+Enter sends the current text.
        document.getElementById('oiTextarea').addEventListener('keydown', (e) => {
            if (e.key === 'Enter' && (e.ctrlKey || e.metaKey)) {
                e.preventDefault();
                this.sendInputbox();
            }
        });
        this._handleOAuthReturnNotice();
        void this._resumeNativeIdentityImport?.();
        this._updateInputboxVisibility();
        this._updateSoftKeyboardVisibility();
        this._syncMobileLandscapeHeader();
    }

    // What to tell a user whose sign-out was not confirmed, worded for how
    // this page authenticates: a browser drops its cookies, a shell holds a
    // bearer token that no cookie advice applies to.
    _logoutUnconfirmedText(key, status) {
        const advice = this._usesNativeJwtAuth() ? 'logout_advice_native' : 'logout_advice';
        return `${this.t(key, { status })} ${this.t(advice)}`;
    }

    // Ask BEFORE the logout request is sent. Two explicit choices plus a
    // cancel (Esc / close / outside click) that keeps the session as-is.
    // Nothing has a default: focus starts on the dialog itself, so Enter
    // cannot pick a side for the user (only an explicitly focused button
    // activates on Enter).
    _confirmLogoutChoice(allDevices) {
        return new Promise((resolve) => {
            const focusBefore = document.activeElement;
            const titleKey = allDevices ? 'settings_logout_all_confirm_title' : 'logout_choice_title';
            const bodyKey = allDevices ? 'settings_logout_all_confirm' : 'logout_choice_body';
            const clearKey = this._workspaceProfiles?.length
                ? 'logout_choice_clear_workspace_desc'
                : (this._shellMode || this._isTauri || this._nativeIdentityBridge
                    ? 'logout_choice_clear_shell_desc' : 'logout_choice_clear_desc');
            const modal = document.createElement('div');
            modal.className = 'modal-overlay';
            modal.style.display = 'flex';
            modal.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`<div class="modal-content" role="dialog" aria-modal="true" tabindex="-1" aria-labelledby="_logoutChoiceTitle" aria-describedby="_logoutChoiceBody" style="padding:24px;max-width:520px">
                <h3 id="_logoutChoiceTitle" style="color:var(--omt-accent);font-size:16px;margin:0 0 12px 0">${this.escHtml(this.t(titleKey))}</h3>
                <p id="_logoutChoiceBody" style="font-size:13px;color:var(--omt-muted);margin:0 0 12px 0;line-height:1.5">${this.escHtml(this.t(bodyKey))}</p>
                <p style="font-size:13px;color:var(--omt-muted);margin:0 0 8px 0;line-height:1.5">${this.escHtml(this.t(clearKey))}</p>
                <p style="font-size:13px;color:var(--omt-muted);margin:0 0 18px 0;line-height:1.5">${this.escHtml(this.t('logout_choice_keep_desc'))}</p>
                <div style="display:flex;gap:8px;justify-content:flex-end;flex-wrap:wrap">
                    <button class="modal-btn" id="_logoutChoiceCancel">${this.escHtml(this.t('cancel'))}</button>
                    <button class="modal-btn" id="_logoutChoiceKeep">${this.escHtml(this.t('logout_choice_keep'))}</button>
                    <button class="modal-btn danger-solid" id="_logoutChoiceClear">${this.escHtml(this.t('logout_choice_clear'))}</button>
                </div>
            </div>`);
            if (typeof this._dismissTransientMenusForDialog === 'function') this._dismissTransientMenusForDialog();
            document.body.appendChild(modal);
            const dialog = modal.querySelector('.modal-content');
            let dismissed = false;
            let untrap = () => {};
            const unreg = (typeof this._registerPopupEscape === 'function')
                ? this._registerPopupEscape(modal, () => dismiss(null))
                : () => {};
            const dismiss = (choice) => {
                if (dismissed) return;
                dismissed = true;
                this._cancelLogoutChoice = null;
                unreg();
                untrap();
                modal.remove();
                if (focusBefore && focusBefore.isConnected) focusBefore.focus?.({ preventScroll: true });
                resolve(choice);
            };
            this._cancelLogoutChoice = () => dismiss(null);
            modal.querySelector('#_logoutChoiceClear').onclick = () => dismiss('clear');
            modal.querySelector('#_logoutChoiceKeep').onclick = () => dismiss('keep');
            modal.querySelector('#_logoutChoiceCancel').onclick = () => dismiss(null);
            modal.onclick = (e) => { if (e.target === modal) dismiss(null); };
            // Enter is not a choice: the dialog body holds focus, and only a
            // button the user tabbed to reacts to Enter/Space.
            modal.addEventListener('keydown', (event) => {
                if (event.key === 'Escape') { event.preventDefault(); dismiss(null); return; }
                if (event.key !== 'Enter') return;
                if (event.target && event.target.tagName === 'BUTTON') return;
                event.preventDefault();
            });
            if (typeof this._trapModalFocus === 'function') untrap = this._trapModalFocus(modal);
            dialog.focus?.({ preventScroll: true });
        });
    }

    async doLogout(allDevices = false) {
        // issue #16 B1-04: the server answers 403 and keeps the session when a
        // logout carried the session cookie from an Origin it does not
        // recognise. Tearing the interface down then would put the login
        // screen over a session that is still signed in — the next person at
        // a shared device refreshes and is back in the account. Only a logout
        // the server accepted gets the teardown; anything else is reported
        // where the user can see it (a toast on the body — `showModalError`
        // writes into the new-session dialog, which is hidden here).
        //
        // issue #16 B4-05: the user must decide what happens to the data this
        // browser stored before the session ends. A cancel stops here — no
        // request, no teardown. `_logoutInFlight` spans the dialog too, so a
        // second click while the dialog is open does not open another one.
        if (this._logoutInFlight) return;
        this._logoutInFlight = true;
        try {
            let choice;
            try { choice = await this._confirmLogoutChoice(allDevices); } catch (_) { return; }
            if (!choice) return;
            let res;
            try {
                const path = allDevices ? '/api/v1/user/logout-all' : '/auth/logout';
                res = await this._fetch(path, { method: 'POST' });
            } catch (_) {
                // Not delivered — or the answer was lost. The server may have
                // seen the request; only its answer could tell.
                this.showToast(this._logoutUnconfirmedText('logout_unreached'), 15000);
                return;
            }
            if (!res.ok) {
                // 15 s: long enough to read two sentences.
                this.showToast(this._logoutUnconfirmedText('logout_unconfirmed', res.status), 15000);
                return;
            }
            this._forgetPrimarySnapshot?.();
            const keepOtherProfiles = this._shellInfo?.workspace_first || !!this._workspaceProfiles?.length;
            this._invalidatePrimarySessionMetadata?.();
            this._sessionsRequestSeq = (this._sessionsRequestSeq || 0) + 1;
            this._loginFlowSeq = (this._loginFlowSeq || 0) + 1;
            this._clearVerifiedAccountContext?.();
            if (keepOtherProfiles) {
                this._clearPrimaryAccountRecovery?.();
                this._workspacePrimaryUnavailable = true;
                this.disconnectPrimaryProfileTerminals();
                if (this._deviceMuxMap) {
                    for (const [devId, mux] of Array.from(this._deviceMuxMap.entries())) {
                        if (!mux?.target?.profileId) this._closeDeviceMux(devId, 'logout');
                    }
                }
            } else {
                this._clearPrimaryAccountRecovery?.();
                this._closeAllDeviceMuxes?.('logout');
                this.disconnectTerminal();
                if (this.refreshTimer) {
                    clearInterval(this.refreshTimer);
                    this.refreshTimer = null;
                }
            }
            let storageCleared = true;
            const nativeJwtAuth = this._usesNativeJwtAuth();
            this._jwtToken = null;
            this._syncWorkspaceAuth(null);
            this._updateWorkspaceAccountMenu();
            if (nativeJwtAuth) {
                try { localStorage.removeItem('omt_jwt_token'); } catch (_) { storageCleared = false; }
            }
            try {
                sessionStorage.removeItem('omt_oauth_jwt_token');
                sessionStorage.removeItem(this._oauthLinkTicketKey(this._serverUrl || window.location.origin));
                const noncePrefix = this._oauthFlowNonceKey('');
                for (let i = sessionStorage.length - 1; i >= 0; i--) {
                    const key = sessionStorage.key(i);
                    if (key?.startsWith(noncePrefix)) sessionStorage.removeItem(key);
                }
            } catch (_) { storageCleared = false; }
            this._forgetLoginMethods();
            // #28: the inactivity-policy notice dedup key must not outlive the
            // login it belongs to — next login shows it again.
            try { sessionStorage.removeItem('omt_inactivity_notice'); } catch (_) {}
            if (choice === 'clear' && keepOtherProfiles) {
                try {
                    const hosts = Object.entries(this._knownHostsLoad());
                    this._knownHostsSave(Object.fromEntries(hosts.filter(([id]) => id.includes('~'))));
                } catch (_) { storageCleared = false; }
                if (this._shellInfo?.multi_profile && this._hostInvoke) {
                    try {
                        await this._hostInvoke('profile_workspace_clear_trust', {});
                    } catch (_) { storageCleared = false; }
                }
            } else if (choice === 'clear') {
                this._retireAgentLocalData?.();
                const indexedDataCleared = this._clearOmtaIndexedDB();
                try {
                    const cleared = await this._withBrowserIdentityLock(() => {
                        const identityCleared = this._resetBrowserIdentity();
                        const localDataCleared = this._clearOmtaLocalStorage();
                        // Readers seeing the new version must already see
                        // the retired record gone from shared storage.
                        const notified = localStorage.getItem('omt_identity') === null
                            && this._publishBrowserIdentityReset();
                        return notified && identityCleared && localDataCleared;
                    });
                    storageCleared = storageCleared && cleared;
                } catch (_) {
                    this._resetBrowserIdentity();
                    storageCleared = false;
                }
                storageCleared = (await indexedDataCleared) && storageCleared;
                if (!this._shellMode && !this._isTauri && !this._nativeIdentityBridge) this._serverUrl = '';
            }
            if (keepOtherProfiles) {
                void this.fetchDevices(false);
                void this.fetchSessions();
                if (this._activeTab === 'devices') void this.fetchAllDevices();
                this.showToast(this.t('profile_sign_in_required'), 5000);
            } else {
                this.showLogin();
            }
            if (!storageCleared) this.showToast(this.t('logout_choice_clear_failed'), 15000);
        } finally {
            this._logoutInFlight = false;
        }
    }

    // --- API helpers ---
    _localizeBackendError(raw, status) {
        const detail = String(raw || '').trim();
        const lower = detail.toLowerCase();
        let backendCode = null;
        let key = null;

        if (status === 401) {
            backendCode = 'unauthorized';
            key = 'error_unauthorized';
        } else if (status === 403) {
            backendCode = 'forbidden';
            key = 'error_forbidden';
        } else if (status === 429 || lower.includes('rate limit') || lower.includes('too many requests')) {
            backendCode = 'rate_limited';
            key = 'error_rate_limited';
        } else if (lower.includes('authorized_keys') || lower.includes('not in authorized keys') || lower.includes('not authorized on device')) {
            backendCode = 'authorized_keys_missing';
            key = 'error_authorized_keys_missing';
        } else if (lower.includes('browser signature') || lower.includes('signature verification failed') || lower.includes('signature mismatch')) {
            backendCode = 'browser_signature_failed';
            key = 'error_browser_signature_failed';
        } else if (lower.includes('device offline') || lower.includes('offline')) {
            backendCode = 'device_offline';
            key = 'error_device_offline';
        } else if (lower.includes('stale') || lower.includes('revision') || lower.includes('signed_meta')) {
            backendCode = 'stale_revision';
            key = 'error_stale_revision';
        }

        const message = key
            ? this.t(key)
            : (detail ? this.t('error_backend_detail', { detail }) : this.t('error_title'));
        return { message, backendCode, raw: detail };
    }

    async api(method, path, body) {
        if (method !== 'GET') this._directoryReads?.clear();
        if (method !== 'GET' && path.startsWith('/api/v1/user/devices/')) {
            const id = decodeURIComponent(path.slice('/api/v1/user/devices/'.length).split('/')[0]);
            if (this.devices?.some(d => d.id === id && d._cachedAt)) {
                throw new Error(this._sessionT('catalog_account_offline'));
            }
        }
        if (method !== 'GET' && path.startsWith('/api/v1/terminal/sessions')) {
            const id = decodeURIComponent(path.slice('/api/v1/terminal/sessions/'.length).split('/')[0]);
            const deviceId = body?.device_id || this.sessions?.find(s => s.id === id)?.device_id;
            const reason = deviceId && this._cachedSessionReason?.(deviceId);
            if (reason) throw new Error(reason);
        }
        const own = () => this._ownProfileApi(method, path, body);
        return this._workspacePrimaryUnavailable || this._workspaceProfiles?.length
            ? this._workspaceApi(method, path, body, own) : own();
    }

    async _syncOwnShellProfile() {
        if (!this._shellInfo?.desktop_shell || !this._hostInvoke) return;
        try {
            const current = await this._hostInvoke('profile_current');
            if (!current) {
                const wasAccount = this._shellInfo.profile
                    && !this._shellInfo.profile.direct;
                if (wasAccount) this._forgetPrimarySnapshot?.();
                this._shellInfo = { ...this._shellInfo, profile: null };
                if (wasAccount) {
                    this._serverUrl = '';
                    this._jwtToken = null;
                }
                this._clearPrimaryAccountRecovery?.();
                this._workspacePrimaryUnavailable = true;
            } else if (current.direct_device) {
                const device = current.direct_device;
                const info = {
                    ...current,
                    direct: {
                        device_id: this._directEndpointWireId(device),
                        fingerprint: device.fingerprint || '',
                        ws_url: this._directEndpointWsUrl(device),
                        tailscale: device.tailscale || null,
                    },
                };
                this._shellInfo = { ...this._shellInfo, profile: info };
                this._workspacePrimaryUnavailable = false;
            } else {
                this._shellInfo = { ...this._shellInfo, profile: { ...current } };
            }
        } catch (_) {}
    }

    async _loadWorkspaceProfiles() {
        const generation = this._workspaceProfileGeneration = (this._workspaceProfileGeneration || 0) + 1;
        try {
            let profiles;
            if (this._shellInfo?.local_direct_devices) {
                const [devices, accounts] = await Promise.all([
                    this._hostInvoke('local_direct_device_list'),
                    this._shellInfo.mobile_workspace_accounts && !this._mobileProfileDraft
                        ? this._hostInvoke('profile_workspace_list') : [],
                ]);
                profiles = devices.map(item => ({
                    id: item.id, name: item.name, direct_device: item.direct_endpoint, local_mobile: true,
                })).concat(accounts);
            } else {
                profiles = await this._hostInvoke('profile_workspace_list');
            }
            if (this._workspaceProfileGeneration === generation) {
                this._workspaceProfiles = profiles;
                this._pruneSessionMetadataEdits?.();
            }
        } catch (_) {}
    }

    _syncWorkspaceAuth(token) {
        if (!this._shellInfo?.desktop_shell || !this._shellInfo.profile || this._shellInfo.profile.direct
            || !this._hostInvoke || this._workspaceSyncedToken === token) return;
        this._workspaceSyncedToken = token;
        const sync = Promise.resolve(this._hostInvoke('profile_workspace_sync', { token }));
        sync.catch(error => {
            if (this._workspaceSyncedToken === token) this._workspaceSyncedToken = undefined;
            if (new URLSearchParams(location.search).has('profileLogin')) this._showLoginError(String(error));
        });
        return sync;
    }

    async _ownProfileApi(method, path, body) {
        if (this._shellInfo?.profile?.direct) return this._directDeviceApi(method, path, body);
        if (method === 'GET' && /^\/api\/v1\/devices(?:\?|$)/.test(path)) {
            return this._accountDevices(path === '/api/v1/devices'
                ? await this._readDeviceDirectory() : await this._serverApi(method, path, body));
        }
        if (path === '/api/v1/terminal/clients' || path.startsWith('/api/v1/terminal/sessions')) {
            return this._serverDeviceSessions(method, path, body);
        }
        return this._serverApi(method, path, body);
    }

    async _serverApi(method, path, body) {
        const opts = {
            method,
            headers: {
                'Content-Type': 'application/json'
            }
        };
        if (body) opts.body = JSON.stringify(body);
        const scope = this._sessionMetadataScope?.();
        const token = this._jwtToken;
        const res = await this._fetch(path, opts);
        if (res.status === 401 && scope === this._sessionMetadataScope?.() && token === this._jwtToken) {
            if (this._shellInfo?.workspace_first || this._workspaceProfiles?.length) {
                this._workspacePrimaryUnavailable = true;
                const error = new Error(this.t('profile_sign_in_required'));
                error.status = 401;
                throw error;
            }
            // A stray 401 while the login form is already on screen must not
            // re-render it — the innerHTML rebuild wipes whatever the user is
            // typing (omtn#1 bug 1-a; the race was already known to
            // _fetchProviders, see the memo note there). Explicit showLogin()
            // callers (logout, server-url switch) still get a full render;
            // only this implicit path is suppressed when the form is live.
            const loginEl = document.getElementById('loginView');
            const formLive = loginEl
                && loginEl.style.display === 'flex'
                && document.getElementById('loginUsername');
            if (!formLive) this.showLogin();
            return;
        }
        if (!res.ok) {
            const text = await res.text();
            // omts error bodies are additive JSON `{"error": …, "code": …}`
            // (crates/omts/src/error_codes.rs); older endpoints reply with a
            // plain-text body. Parse defensively — anything that is not a
            // JSON object with a string `error` falls back to the legacy
            // raw-text path below, so no failure mode can hide the real
            // error that is about to be thrown.
            let parsed = null;
            const raw = String(text || '').trim();
            if (raw.startsWith('{') && raw.endsWith('}')) {
                try { parsed = JSON.parse(raw); } catch (e) { parsed = null; }
                if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) parsed = null;
            }
            const detail = (parsed && typeof parsed.error === 'string' && parsed.error.trim())
                || text || res.statusText;
            const localized = this._localizeBackendError(detail, res.status);
            const err = new Error(localized.message);
            err.status = res.status;
            err.backendCode = localized.backendCode;
            // Matching surface stays the FULL body: fragments match markers
            // against [rawMessage, backendCode, message] (device-rename stale
            // revision retry, session rename rev extraction).
            err.rawMessage = text || res.statusText;
            // Server-emitted scenario code (gitea#30 batch 2). Well-formed
            // but unknown codes are kept — display resolves them generically
            // so an older omta never drops a newer server's code. Only
            // malformed/empty values are ignored.
            if (typeof parsed?.code === 'string' && /^OMT-[A-Z][0-9]{3}$/.test(parsed.code)) {
                err.omtCode = parsed.code;
            }
            throw err;
        }
        return res.json();
    }

    // Scenario error code (gitea#30 batch 2): append the registry's one-line
    // "OMT-XXX — summary" to a message about to be shown, so the user can
    // look the code up in Help. `nameOrCode` is either a registry scenario NAME
    // ('FILES_OP_FAILED' — resolved through the assembled page's
    // window.__omtErrorCodes bridge, so no code literal is hardcoded here)
    // or a code string the server already sent (err.omtCode). Everything
    // degrades to the plain message: a missing bridge (test harness / older
    // page), an unknown name or a malformed code must never break an error
    // path that is already failing.
    _errorCodeLine(nameOrCode, message) {
        const text = String(message ?? '');
        try {
            const code = (typeof nameOrCode === 'string' && /^OMT-[A-Z][0-9]{3}$/.test(nameOrCode))
                ? nameOrCode
                : ((window.__omtErrorCodes || []).find((e) => e && e.name === nameOrCode) || {}).code;
            const lookup = window.__omtErrorLookup;
            if (!code || !lookup || typeof lookup.formatErrorCode !== 'function'
                || typeof this.t !== 'function') return text;
            const line = lookup.formatErrorCode(code, this._i18n?.getLanguage?.() || 'en');
            if (!line) return text;
            const rendered = this.t('error_with_code', { message: text, code: line });
            // t() degrades to the KEY itself when the i18n bridge is absent
            // (this._i18n === null) or the entry is missing — an error path
            // that is already failing must not surface a bare
            // "error_with_code" and drop the original text. ASCII parens:
            // this degraded path has no locale to honor.
            return rendered === 'error_with_code' ? text + ' (' + line + ')' : rendered;
        } catch (e) {
            return text;
        }
    }

    // --- Paste-safety helpers (P1-C §6.7) ---

    getPasteSafetyMode() {
        const m = localStorage.getItem('omt_paste_safety_mode');
        if (m === 'strict' || m === 'lenient' || m === 'off') return m;
        return 'strict';
    }

    showToast(text, ms = 3200, opts = false) {
        // Lightweight toast. Renders bottom-center, auto-hides after ms.
        // Supports optional Undo/action button via opts = { nonDismissible, actionLabel, onAction }.
        const options = (opts && typeof opts === 'object') ? opts : { nonDismissible: !!opts };
        const nonDismissible = !!options.nonDismissible;
        const duration = typeof ms === 'number' && ms > 0 ? ms : 3200;
        const el = document.createElement('div');
        el.className = 'omt-toast'
            + (nonDismissible ? ' omt-toast-locked' : '')
            + (options.actionLabel ? ' omt-toast-has-action' : '');
        const msg = document.createElement('span');
        msg.className = 'omt-toast-text';
        msg.textContent = text;
        el.appendChild(msg);
        let timer = null;
        const dismiss = () => {
            if (timer) { clearTimeout(timer); timer = null; }
            if (!el.isConnected) return;
            const hadFocus = el.contains(document.activeElement);
            el.remove();
            options.onDismiss?.(hadFocus);
        };
        if (options.actionLabel && typeof options.onAction === 'function') {
            const btn = document.createElement('button');
            btn.type = 'button';
            btn.className = 'omt-toast-action';
            btn.textContent = options.actionLabel;
            let acted = false;
            btn.addEventListener('click', (event) => {
                event.stopPropagation();
                if (acted) return;
                acted = true;
                dismiss();
                Promise.resolve(options.onAction()).catch(() => {});
            });
            el.appendChild(btn);
            el.addEventListener('keydown', event => {
                if (event.key !== 'Escape') return;
                event.stopPropagation();
                event.preventDefault();
                dismiss();
            });
        }
        if (!nonDismissible) {
            el.addEventListener('click', dismiss);
            if (options.actionLabel) {
                const closeBtn = document.createElement('button');
                closeBtn.type = 'button';
                closeBtn.className = 'omt-toast-close';
                closeBtn.textContent = '×';
                const closeLabel = typeof this.t === 'function' ? this.t('close') : 'Close';
                closeBtn.setAttribute('aria-label', closeLabel && closeLabel !== 'close' ? closeLabel : 'Close');
                closeBtn.title = closeBtn.getAttribute('aria-label');
                closeBtn.addEventListener('click', (event) => {
                    event.stopPropagation();
                    dismiss();
                });
                el.appendChild(closeBtn);
            }
        }
        msg.setAttribute('role', 'status');
        el.style.cssText = 'position:fixed;left:50%;bottom:calc(24px + max(var(--omt-safe-bottom, 0px), var(--omt-ime-bottom, 0px)));transform:translateX(-50%);'
            + 'z-index:99999;font-size:13px;max-width:min(640px,calc(100vw - 24px));'
            + (nonDismissible ? '' : 'cursor:pointer;')
            + 'pointer-events:' + (nonDismissible && !options.actionLabel ? 'none' : 'auto');
        if (options.aboveAction) {
            const action = document.querySelector('.omt-toast-has-action');
            if (action) el.style.bottom = `calc(${action.offsetHeight + 32}px + max(var(--omt-safe-bottom, 0px), var(--omt-ime-bottom, 0px)))`;
        }
        document.body.appendChild(el);
        const stop = () => {
            if (timer) { clearTimeout(timer); timer = null; }
        };
        const arm = () => {
            stop();
            if (!options.actionLabel || !el.matches(':hover, :focus-within')) timer = setTimeout(dismiss, duration);
        };
        if (options.actionLabel) {
            el.addEventListener('mouseenter', stop);
            el.addEventListener('mouseleave', arm);
            el.addEventListener('focusin', stop);
            el.addEventListener('focusout', () => queueMicrotask(() => { if (el.isConnected) arm(); }));
        }
        if (options.focusAction) el.querySelector('.omt-toast-action')?.focus({ preventScroll: true });
        arm();
        return dismiss;
    }

    // Terminal-workflow feedback (File Paste, Insert Path): the bottom-center
    // toast hides under the mobile soft keyboard and covers the inputbox, so
    // these render at the TOP-CENTER of #terminalArea — same band as
    // #frozenBadge. Styling stays the shared .omt-toast class; falls back to
    // the bottom toast when the area is absent (settings/profile views).
    // Purely informational: never intercepts taps.
    showTermToast(text, ms) {
        const host = arguments[2] || null;
        const area = (host && host.isConnected) ? host : document.getElementById('terminalArea');
        if (!area) {
            this.showToast(text, ms);
            return;
        }
        const el = document.createElement('div');
        el.className = 'omt-toast';
        el.textContent = text;
        el.style.cssText = 'position:absolute;top:8px;left:50%;transform:translateX(-50%);'
            + 'z-index:99999;font-size:13px;max-width:min(640px,calc(100% - 16px));'
            + 'pointer-events:none';
        area.appendChild(el);
        setTimeout(() => { el.remove(); }, ms);
    }

    openEphemeralShell() {
        if (!this._ephemeralShell) {
            const Ctor = window.__omtEphemeralShell?.EphemeralShellController;
            if (typeof Ctor !== 'function') {
                this.showToast(this.t('ephemeral_shell_unavailable'));
                return;
            }
            this._ephemeralShell = new Ctor(window, this);
        }
        void this._ephemeralShell.open();
    }

    async showMixedScriptModal(tokens) {
        const list = tokens.map(t => '  • ' + t).join('\n');
        const msg = this.t('mixed_script_warning_body', { tokens: list });
        if (typeof this.showConfirm === 'function') {
            return await this.showConfirm(this.t('mixed_script_warning_title'), msg);
        }
        return window.confirm(msg);
    }
