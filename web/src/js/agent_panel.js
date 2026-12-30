    // --- omt agent panel (P1a) ------------------------------------------------
    //
    // UI shell for the agent harness (docs/contracts/agent-harness.md §12).
    // The loop/provider/tools live in the independent modules exported on
    // window.__omtAgent*; this fragment only wires them into TerminalApp and
    // renders. Rendering rule: user text and tool payloads are ALWAYS
    // textContent; assistant text goes through the whitelisted markdown
    // renderer (__omtAgentMarkdown — the only innerHTML path, fed solely by
    // tags this repo generates; OWASP LLM05 browser variant).

    _agentT(key, vars = {}) {
        const mod = globalThis.__omtI18n;
        return mod ? mod.omtModuleT(this, key, vars) : key;
    }

    // --- Experimental master switch -------------------------------------
    // The agent is experimental: it is disabled until the user opts in from
    // Settings → Agent. '1' = enabled; anything else (including missing) =
    // disabled — the safe default must be "off", unlike omt_soft_kb_auto
    // which stores the "off" value instead.
    _agentEnabled() {
        try { return localStorage.getItem('omt_agent_enabled') === '1'; } catch (e) { return false; }
    }

    _setAgentEnabled(on) {
        try {
            if (on) localStorage.setItem('omt_agent_enabled', '1');
            else localStorage.removeItem('omt_agent_enabled');
        } catch (e) { /* best-effort */ }
        this._updateAgentEntryVisibility();
    }

    _updateAgentEntryVisibility() {
        const tab = document.getElementById('viewTabAgent');
        if (!tab && !this._splitView?.agentToggle) return;
        const enabled = this._agentEnabled();
        if (tab) tab.style.display = enabled ? '' : 'none';
        if (this._splitView?.agentToggle) {
            this._splitView.agentToggle.hidden = !enabled;
        }
        // Osan's own window may ask this page to take a chat back.
        if (enabled) { this._agentOpenChannel(); this._agentStartScheduler(); }
        else this._agentStopScheduler();
        if (!enabled && (document.body.classList.contains('agent-mode') || this._agentDocked)) {
            this.switchAgentView(false);
        }
    }

    _agentMods() {
        return {
            provider: window.__omtAgentProvider,
            core: window.__omtAgentCore,
            memory: window.__omtAgentMemory,
            schedule: window.__omtAgentSchedule,
            tools: window.__omtAgentTools,
            store: window.__omtAgentStore,
            perm: window.__omtAgentPerm,
            workspace: window.__omtAgentWorkspace,
            mcp: window.__omtAgentMcp,
            markdown: window.__omtAgentMarkdown,
        };
    }

    // #211: pending agent creations + create-ack resolution. Both delegate to
    // the tools module (owner of the materialization logic); called from
    // e2e.js / terminal.js via the `?.` hooks.
    _agentPendingCreateFor(sessionId) {
        const tools = this._agentMods().tools;
        return (tools && tools.agentPendingCreateFor)
            ? tools.agentPendingCreateFor(this, sessionId) : null;
    }

    _agentCreateAbandoned(sessionId) {
        const tools = this._agentMods().tools;
        return (tools && tools.isCreateAbandoned)
            ? tools.isCreateAbandoned(this, sessionId) === true : false;
    }

    // #239 R2: a refused TYPE_CREATE (approved device ≠ authenticated peer)
    // must kill the attempt so a later attach can never materialize it.
    _agentMarkCreateAbandoned(sessionId) {
        const tools = this._agentMods().tools;
        if (tools && tools.markCreateAbandoned) tools.markCreateAbandoned(this, sessionId);
    }

    // #239 R2 round 2: pin the ceremony-confirmed key into the live pending
    // (see tools.js freezeApprovedPubkey) once the send gate accepted an
    // unpinned-at-approval target over a fresh TOFU ceremony.
    _agentFreezeApprovedPubkey(sessionId, pubkeyB64) {
        const tools = this._agentMods().tools;
        if (tools && tools.freezeApprovedPubkey) tools.freezeApprovedPubkey(this, sessionId, pubkeyB64);
    }

    _agentHandleCreateAck(sessionId, msg) {
        const tools = this._agentMods().tools;
        if (tools && tools.handleAgentCreateAck) tools.handleAgentCreateAck(this, sessionId, msg);
    }

    _agentCaps() {
        const info = this._shellInfo;
        const agent = info && info.agent;
        return {
            secrets: !!(agent && agent.secrets),
            http: !!(agent && agent.http),
            http_cancel: !!(agent && agent.http_cancel),
            fs: !!(agent && agent.fs),
            mcp: !!(agent && agent.mcp),
        };
    }

    _agentListen() {
        // Prefer the dual resolver: it also registers the per-window
        // CustomEvent transport the native side uses for sensitive
        // agent payloads (issue #18). Tauri `emit_to` alone would inject
        // the payload into every WebView that registered the event name.
        if (typeof omtResolveTauriListen === 'function') {
            const listen = omtResolveTauriListen(window);
            if (typeof listen === 'function') return listen;
        }
        const tauri = window.__TAURI__;
        if (tauri && tauri.event && typeof tauri.event.listen === 'function') {
            const target = typeof window.__omtEventTarget === 'function'
                ? window.__omtEventTarget()
                : undefined;
            return (name, cb) => tauri.event.listen(name, cb, target ? { target } : undefined);
        }
        return null;
    }

    _agentEnsureInited() {
        if (this._agentState) return true;
        const mods = this._agentMods();
        if (!mods.provider || !mods.core || !mods.tools || !mods.store || !mods.perm
            || !mods.workspace || !mods.mcp) return false;
        // MCP manager is shared across agent chats (processes are expensive).
        if (!this._agentMcp && this._agentCaps().mcp && typeof this._hostInvoke === 'function') {
            this._agentMcp = new mods.mcp.McpManager({
                invoke: this._hostInvoke,
                listen: this._agentListen(),
                storage: localStorage,
                // §6 rug-pull: a changed tool fingerprint withdraws remembered
                // grants for that server — in the active chat's rules, or in
                // storage when no chat is open. Its answer (true once the
                // grants are gone) decides whether the client may publish the
                // new fingerprint; otherwise the withdrawal stays owed.
                onFingerprintChanged: (server, stillOwed, debtKey) => this._agentOnMcpFingerprintChanged(server, stillOwed, debtKey),
            });
            this._agentSettleMcpRevocations();
            // M-2: processes and listeners must not outlive the page.
            window.addEventListener('pagehide', () => {
                if (this._agentMcp) this._agentMcp.closeAll();
            });
        }
        window.addEventListener('pagehide', () => {
            this._agentSettingsCancelProbe();
            this._agentPersistOnExit();
        });
        // Another window turned auto-approve off: so is it here. Turning it
        // on stays with the window (and the dialog) it was confirmed in.
        window.addEventListener('storage', (event) => {
            if (event.key !== null && event.key !== 'omt_agent_yolo') return;
            const perm = this._agentMods().perm;
            if (perm && perm.loadYolo && !perm.loadYolo(localStorage)) this._agentSyncYolo(false);
        });
        // Snapshot persisted per-window UI state BEFORE _agentState is created
        // so synchronous _agentSaveUiState() calls during switchAgentView /
        // _agentShowDocked never clobber lastSessionId before async restore runs.
        this._agentPendingRestoreUi = this._agentReadUiState();
        this._agentState = {
            inited: true,
            harness: null,
            sessionId: null,
            sessions: [],
            sessionMeta: null,
            draftMeta: null,
            plan: [],
            running: false,
            renderLog: [],
            // Files and images staged in the composer for the next message.
            attachments: [],
            // Remembered (provider, model) selection from the last visit.
            activeProfileId: (() => {
                try { return localStorage.getItem('omt_agent_active_profile'); } catch (e) { return null; }
            })(),
        };
        this._agentActivityTools = new Map();
        this._agentBuildDom();
        // Show the first-use state immediately; an empty draft is created
        // only when the user starts typing or explicitly opens a new chat.
        this._agentRenderTranscript([]);
        this._agentRenderPlan([]);
        this._agentRenderGoal(null);
        this._agentUpdateChatTitle(null);
        this._agentRenderProfiles();
        void Promise.resolve(this._agentRefreshSessionList()).then(() => this._agentRestoreSessionOnInit());
        this._agentUpdateStatus();
        this._agentOpenChannel();
        if (this._agentInOwnWindow()) this._agentPost({ type: 'ready' });
        return true;
    }

    switchAgentView(show) {
        if (show && !this._agentEnsureInited()) return;
        // Docked: Osan sits beside the terminal instead of replacing it, so
        // none of the full-page bookkeeping below applies.
        if (show && this._agentDockWanted()) { this._agentShowDocked(); return; }
        if (this._agentDocked) {
            // Closing the dock — or the window became too narrow for it and
            // the view opens full page instead.
            this._agentHideDocked();
            if (!show) return;
        }
        this.switchAgentViewFullPage(show);
        if (show) {
            if (this._agentState) this._agentSaveUiState();
            this._agentRenderPlacement();
        } else if (this._agentState) {
            this._agentSaveUiState();
        }
    }

    // Osan as the whole page: the terminal chrome stays mounted underneath
    // and comes back exactly as it was.
    switchAgentViewFullPage(show) {
        const agentView = document.getElementById('agentView');
        const terminalView = document.getElementById('terminalView');
        const mainArea = document.getElementById('mainArea');
        const termEl = document.getElementById('terminal');
        const placeholder = document.getElementById('terminalPlaceholder');
        const filesView = document.getElementById('filesView');
        const loginView = document.getElementById('loginView');
        const loadingView = document.getElementById('loadingView');
        const helpView = document.getElementById('helpView');
        const settingsView = document.getElementById('settingsView');
        const softKeyboard = document.getElementById('softKeyboard');
        const tabs = {
            terminal: document.getElementById('viewTabTerminal'),
            files: document.getElementById('viewTabFiles'),
            agent: document.getElementById('viewTabAgent'),
        };
        for (const [name, el] of Object.entries(tabs)) {
            if (el) el.classList.toggle('active', show ? name === 'agent' : name === 'terminal');
        }
        if (show) {
            this._agentSettingsCancelProbe();
            // Agent is a separate full-page workspace. Keep the old inline
            // display values so returning to OMT does not lose an unconnected
            // placeholder or the Files view the user had open.
            if (!this._agentViewSnapshot) {
                this._agentViewSnapshot = {
                    terminalView: terminalView && terminalView.style.display,
                    mainArea: mainArea && mainArea.style.display,
                    terminal: termEl && termEl.style.display,
                    placeholder: placeholder && placeholder.style.display,
                    files: filesView && filesView.style.display,
                    login: loginView && loginView.style.display,
                    loading: loadingView && loadingView.style.display,
                    help: helpView && helpView.style.display,
                    settings: settingsView && settingsView.style.display,
                    softKeyboard: softKeyboard && softKeyboard.style.display,
                    terminalTab: tabs.terminal && tabs.terminal.classList.contains('active'),
                    filesTab: tabs.files && tabs.files.classList.contains('active'),
                };
            }
            if (terminalView && terminalView.style.display === 'none') terminalView.style.display = 'block';
            if (mainArea && mainArea.style.display === 'none') mainArea.style.display = 'flex';
            for (const view of [loginView, loadingView, helpView, settingsView]) {
                if (view) view.style.display = 'none';
            }
            this._settingsActive = false;
            this._helpActive = false;
            if (softKeyboard) softKeyboard.style.display = 'none';
            if (this._agentInOwnWindow()) document.body.classList.add('omt-agent-own-window');
            document.body.classList.add('agent-mode');
            if (agentView) agentView.style.display = 'flex';
            if (this._agentState) this._agentRenderSessionList();
            this._agentScrollTranscript(true);
        } else {
            if (agentView) agentView.style.display = 'none';
            document.body.classList.remove('agent-mode');
            const snapshot = this._agentViewSnapshot;
            this._agentViewSnapshot = null;
            if (snapshot) {
                if (terminalView) terminalView.style.display = snapshot.terminalView;
                if (mainArea) mainArea.style.display = snapshot.mainArea;
                if (termEl) termEl.style.display = this._splitView ? 'block' : snapshot.terminal;
                if (placeholder) placeholder.style.display = this._splitView ? 'none' : snapshot.placeholder;
                if (filesView) filesView.style.display = snapshot.files;
                if (loginView) loginView.style.display = snapshot.login;
                if (loadingView) loadingView.style.display = snapshot.loading;
                if (helpView) helpView.style.display = snapshot.help;
                if (settingsView) settingsView.style.display = snapshot.settings;
                if (softKeyboard) softKeyboard.style.display = snapshot.softKeyboard;
                if (tabs.terminal) tabs.terminal.classList.toggle('active', !!snapshot.terminalTab);
                if (tabs.files) tabs.files.classList.toggle('active', !!snapshot.filesTab);
            } else if (termEl && placeholder) {
                termEl.style.display = '';
                placeholder.style.display = 'flex';
            }
        }
    }

    _agentBuildDom() {
        const root = document.getElementById('agentView');
        if (!root) return;
        root.textContent = '';
        root.className = 'agent-view agent-shell';

        const header = document.createElement('header');
        header.className = 'agent-header';
        const headerStart = document.createElement('div');
        headerStart.className = 'agent-header-start';
        const mobileMenu = document.createElement('button');
        mobileMenu.type = 'button';
        mobileMenu.id = 'agentSidebarToggle';
        mobileMenu.className = 'agent-icon-btn agent-mobile-only';
        mobileMenu.setAttribute('aria-label', this._agentT('agent_open_chats'));
        mobileMenu.setAttribute('aria-expanded', 'false');
        mobileMenu.textContent = '☰';
        // No-arg toggle: on narrow screens tapping the button again must
        // collapse the chat list instead of re-opening it.
        mobileMenu.addEventListener('click', () => this._agentToggleSessionSidebar());
        headerStart.appendChild(mobileMenu);
        const brand = document.createElement('span');
        brand.className = 'agent-brand';
        const brandMark = document.createElement('span');
        brandMark.className = 'brand-mark agent-brand-mark';
        brandMark.setAttribute('aria-hidden', 'true');
        brandMark.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))('<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z"/><path d="M12 6.5l1.1 2.4 2.4 1.1-2.4 1.1L12 13.5l-1.1-2.4-2.4-1.1 2.4-1.1z"/></svg>');
        brand.appendChild(brandMark);
        const brandText = document.createElement('span');
        brandText.className = 'agent-brand-copy';
        brandText.textContent = this._agentT('agent_tab_label');
        brand.appendChild(brandText);
        headerStart.appendChild(brand);
        header.appendChild(headerStart);

        const headerActions = document.createElement('div');
        headerActions.className = 'agent-header-actions';
        const topNew = document.createElement('button');
        topNew.type = 'button';
        topNew.id = 'agentNewSessionBtn';
        topNew.className = 'agent-header-btn agent-new-btn';
        const topNewMark = document.createElement('span');
        topNewMark.className = 'agent-new-mark';
        topNewMark.setAttribute('aria-hidden', 'true');
        topNewMark.textContent = '＋';
        topNew.appendChild(topNewMark);
        const topNewLabel = document.createElement('span');
        topNewLabel.textContent = this._agentT('agent_new_chat');
        topNew.appendChild(topNewLabel);
        topNew.addEventListener('click', () => { void this._agentNewSession(); });
        headerActions.appendChild(topNew);
        // Where Osan lives: beside the terminal, the whole page, or a
        // window of its own.
        const placement = document.createElement('div');
        placement.id = 'agentPlacement';
        placement.className = 'agent-placement';
        placement.setAttribute('role', 'group');
        placement.setAttribute('aria-label', this._agentT('agent_placement'));
        const shapes = {
            dock: '<rect x="3" y="4" width="18" height="16" rx="2"/><path d="M14 4v16"/>',
            page: '<rect x="3" y="4" width="18" height="16" rx="2"/>',
            window: '<path d="M14 4h6v6M20 4l-8 8M18 14v4a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h4"/>',
        };
        for (const name of ['dock', 'page', 'window']) {
            const btn = document.createElement('button');
            btn.type = 'button';
            btn.dataset.placement = name;
            btn.className = 'agent-placement-btn';
            btn.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))('<svg viewBox="0 0 24 24" width="15" height="15" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">' + shapes[name] + '</svg>');
            btn.addEventListener('click', () => { void this._agentSetPlacement(name); });
            placement.appendChild(btn);
        }
        headerActions.appendChild(placement);
        const back = document.createElement('button');
        back.type = 'button';
        back.id = 'agentBackBtn';
        back.className = 'agent-header-btn';
        back.textContent = this._agentT('agent_back_omt');
        back.addEventListener('click', () => this.switchAgentView(false));
        headerActions.appendChild(back);
        header.appendChild(headerActions);
        if (document.documentElement.classList.contains('omt-mac-overlay') || window.__OMT_MAC_OVERLAY__) {
            for (const el of [header, headerStart, brand, brandMark, brandText, headerActions]) {
                el.setAttribute('data-tauri-drag-region', '');
            }
        }
        root.appendChild(header);

        const layout = document.createElement('div');
        layout.className = 'agent-layout';
        const backdrop = document.createElement('div');
        backdrop.id = 'agentSidebarBackdrop';
        backdrop.className = 'agent-sidebar-backdrop';
        backdrop.addEventListener('click', () => this._agentToggleSessionSidebar(false));
        layout.appendChild(backdrop);

        const sidebar = document.createElement('aside');
        sidebar.id = 'agentSessionSidebar';
        sidebar.className = 'agent-session-sidebar';
        const sidebarHead = document.createElement('div');
        sidebarHead.className = 'agent-session-sidebar-head';
        const sidebarTabs = document.createElement('div');
        sidebarTabs.className = 'agent-sidebar-tabs';
        sidebarTabs.setAttribute('role', 'tablist');
        const tabSessions = document.createElement('button');
        tabSessions.type = 'button';
        tabSessions.id = 'agentSidebarTabSessions';
        tabSessions.className = 'agent-sidebar-tab is-active';
        tabSessions.dataset.sidebarTab = 'sessions';
        tabSessions.setAttribute('role', 'tab');
        tabSessions.setAttribute('aria-selected', 'true');
        tabSessions.textContent = this._agentT('agent_sidebar_tab_chats');
        const tabSchedules = document.createElement('button');
        tabSchedules.type = 'button';
        tabSchedules.id = 'agentSidebarTabSchedules';
        tabSchedules.className = 'agent-sidebar-tab';
        tabSchedules.dataset.sidebarTab = 'schedules';
        tabSchedules.setAttribute('role', 'tab');
        tabSchedules.setAttribute('aria-selected', 'false');
        const tabSchedLabel = document.createElement('span');
        tabSchedLabel.textContent = this._agentT('agent_schedule_tab');
        const tabSchedBadge = document.createElement('span');
        tabSchedBadge.id = 'agentScheduleTabBadge';
        tabSchedBadge.className = 'agent-sidebar-tab-badge';
        tabSchedBadge.hidden = true;
        tabSchedules.append(tabSchedLabel, tabSchedBadge);
        tabSessions.addEventListener('click', () => this._agentSwitchSidebarTab('sessions'));
        tabSchedules.addEventListener('click', () => this._agentSwitchSidebarTab('schedules'));
        sidebarTabs.append(tabSessions, tabSchedules);
        sidebarHead.appendChild(sidebarTabs);
        const search = document.createElement('input');
        search.id = 'agentSessionSearch';
        search.className = 'agent-session-search';
        search.type = 'search';
        search.autocomplete = 'off';
        search.placeholder = this._agentT('agent_search_chats');
        search.setAttribute('aria-label', this._agentT('agent_search_chats'));
        search.addEventListener('input', () => {
            this._agentRenderSessionList();
            this._agentQueueTranscriptSearch();
        });
        sidebarHead.appendChild(search);
        sidebar.appendChild(sidebarHead);
        const sessionList = document.createElement('div');
        sessionList.id = 'agentSessionList';
        sessionList.className = 'agent-session-list';
        sessionList.setAttribute('role', 'list');
        sidebar.appendChild(sessionList);
        const schedulePane = document.createElement('div');
        schedulePane.id = 'agentSchedulePane';
        schedulePane.className = 'agent-schedule-pane';
        schedulePane.hidden = true;
        sidebar.appendChild(schedulePane);
        const sidebarFoot = document.createElement('div');
        sidebarFoot.className = 'agent-session-sidebar-foot';
        const settingsBtn = document.createElement('button');
        settingsBtn.type = 'button';
        settingsBtn.className = 'agent-sidebar-foot-btn';
        settingsBtn.textContent = this._agentT('agent_settings');
        settingsBtn.addEventListener('click', () => this.openSettingsTab('agent'));
        sidebarFoot.appendChild(settingsBtn);
        const footBack = document.createElement('button');
        footBack.type = 'button';
        footBack.id = 'agentSidebarBackBtn';
        footBack.className = 'agent-sidebar-foot-btn';
        footBack.textContent = this._agentT('agent_back_omt');
        footBack.addEventListener('click', () => this.switchAgentView(false));
        sidebarFoot.appendChild(footBack);
        sidebar.appendChild(sidebarFoot);
        layout.appendChild(sidebar);

        const chat = document.createElement('main');
        chat.id = 'agentChatMain';
        chat.className = 'agent-chat-main';
        const chatHeader = document.createElement('div');
        chatHeader.className = 'agent-chat-header';
        const infoBtn = document.createElement('button');
        infoBtn.type = 'button';
        infoBtn.id = 'agentInfoBtn';
        infoBtn.className = 'agent-info-btn';
        infoBtn.title = this._agentT('agent_chat_info_btn');
        infoBtn.setAttribute('aria-label', this._agentT('agent_chat_info_btn'));
        infoBtn.setAttribute('aria-haspopup', 'dialog');
        infoBtn.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))('<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><circle cx="12" cy="12" r="9"/><path d="M12 16v-4"/><path d="M12 8h.01"/></svg>');
        infoBtn.addEventListener('click', () => this._agentOpenChatInfoPopover(infoBtn));
        chatHeader.appendChild(infoBtn);
        const chatTitle = document.createElement('h1');
        chatTitle.id = 'agentChatTitle';
        chatHeader.appendChild(chatTitle);
        const permBtn = document.createElement('button');
        permBtn.type = 'button';
        permBtn.id = 'agentPermBtn';
        permBtn.className = 'osan-scope-btn agent-perm-pill';
        permBtn.setAttribute('aria-haspopup', 'menu');
        permBtn.addEventListener('click', () => this._agentOpenPermMenu(permBtn));
        chatHeader.appendChild(permBtn);
        const scopeBtn = document.createElement('button');
        scopeBtn.type = 'button';
        scopeBtn.id = 'agentScopeBtn';
        scopeBtn.className = 'osan-scope-btn';
        scopeBtn.addEventListener('click', () => { void this._agentOpenScopeDialog(); });
        chatHeader.appendChild(scopeBtn);
        const watchBtn = document.createElement('button');
        watchBtn.type = 'button';
        watchBtn.id = 'agentWatchBtn';
        watchBtn.className = 'osan-scope-btn agent-watch-btn';
        watchBtn.hidden = true;
        watchBtn.setAttribute('aria-haspopup', 'dialog');
        watchBtn.addEventListener('click', () => this._agentOpenWatchPopover(watchBtn));
        chatHeader.appendChild(watchBtn);
        const status = document.createElement('span');
        status.id = 'agentStatus';
        status.className = 'agent-status';
        status.hidden = true;
        chatHeader.appendChild(status);
        chat.appendChild(chatHeader);

        const plan = document.createElement('div');
        plan.id = 'agentPlan';
        plan.className = 'agent-plan';
        plan.style.display = 'none';
        chat.appendChild(plan);
        const goal = document.createElement('div');
        goal.id = 'agentGoal';
        goal.className = 'agent-goal';
        goal.style.display = 'none';
        chat.appendChild(goal);
        const transcript = document.createElement('div');
        transcript.id = 'agentTranscript';
        transcript.className = 'agent-transcript';
        transcript.addEventListener('scroll', () => {
            const nearBottom = transcript.scrollTop + transcript.clientHeight
                >= transcript.scrollHeight - 36;
            this._agentTranscriptUserScrolledUp = !nearBottom;
            const bottomBtn = document.getElementById('agentScrollBottom');
            if (bottomBtn) bottomBtn.hidden = nearBottom;
        });
        const transcriptWrap = document.createElement('div');
        transcriptWrap.className = 'agent-transcript-wrap';
        transcriptWrap.appendChild(transcript);
        const activity = document.createElement('div');
        activity.id = 'agentActivity';
        activity.className = 'agent-activity';
        activity.hidden = true;
        activity.setAttribute('role', 'status');
        activity.setAttribute('aria-live', 'polite');
        const activitySpinner = document.createElement('span');
        activitySpinner.className = 'agent-activity-spinner';
        activitySpinner.setAttribute('aria-hidden', 'true');
        activity.appendChild(activitySpinner);
        const activityText = document.createElement('span');
        activityText.className = 'agent-activity-text';
        activity.appendChild(activityText);
        transcript.appendChild(activity);
        const bottomBtn = document.createElement('button');
        bottomBtn.type = 'button';
        bottomBtn.id = 'agentScrollBottom';
        bottomBtn.className = 'agent-scroll-bottom';
        bottomBtn.hidden = true;
        bottomBtn.textContent = '↓ ' + this._agentT('agent_scroll_bottom');
        bottomBtn.addEventListener('click', () => this._agentScrollTranscript(true));
        transcriptWrap.appendChild(bottomBtn);
        chat.appendChild(transcriptWrap);

        const composer = document.createElement('div');
        composer.className = 'agent-composer';
        const composerBox = document.createElement('div');
        composerBox.className = 'agent-composer-box';
        composerBox.id = 'agentComposerBox';
        const slashMenu = document.createElement('div');
        slashMenu.id = 'agentSlashMenu';
        slashMenu.className = 'agent-slash-menu';
        slashMenu.hidden = true;
        slashMenu.setAttribute('role', 'listbox');
        composerBox.appendChild(slashMenu);
        const attachRow = document.createElement('div');
        attachRow.id = 'agentAttachments';
        attachRow.className = 'agent-attachments';
        attachRow.hidden = true;
        composerBox.appendChild(attachRow);
        const input = document.createElement('textarea');
        input.id = 'agentInput';
        input.rows = 2;
        input.placeholder = this._agentT('agent_input_placeholder');
        input.setAttribute('aria-label', this._agentT('agent_input_placeholder'));
        input.addEventListener('input', () => {
            this._agentResizeInput(input, { keepCaretVisible: true });
            this._agentUpdateSlashMenu();
            this._agentScheduleSaveDraft();
        });
        // Files on the clipboard (a screenshot, a copied file) attach
        // instead of pasting their name as text.
        input.addEventListener('paste', (ev) => {
            const files = ev.clipboardData && ev.clipboardData.files;
            if (!files || !files.length) return;
            ev.preventDefault();
            void this._agentAddFiles(files);
        });
        composerBox.addEventListener('dragover', (ev) => {
            if (!ev.dataTransfer || !Array.from(ev.dataTransfer.types || []).includes('Files')) return;
            ev.preventDefault();
            composerBox.classList.add('is-drop-target');
        });
        composerBox.addEventListener('dragleave', () => composerBox.classList.remove('is-drop-target'));
        composerBox.addEventListener('drop', (ev) => {
            composerBox.classList.remove('is-drop-target');
            const files = ev.dataTransfer && ev.dataTransfer.files;
            if (!files || !files.length) return;
            ev.preventDefault();
            void this._agentAddFiles(files);
        });
        input.addEventListener('keydown', (ev) => {
            if (this._agentSlashMenuKey(ev)) return;
            if (ev.key !== 'Enter' || ev.isComposing || ev.keyCode === 229) return;
            // Mobile keyboards use Enter for a line break; Ctrl/Meta+Enter
            // remains an explicit send shortcut on every platform.
            if ((ev.ctrlKey || ev.metaKey) || (!this.isMobile && !ev.shiftKey)) {
                ev.preventDefault();
                void this._agentSend();
            }
        });
        composerBox.appendChild(input);
        // Footer row under the input: hint on the left; controls on the right
        // in ACP order: [Model ▾] → [ctx %] → [📎] → [Send / Stop].
        const footer = document.createElement('div');
        footer.className = 'agent-composer-footer';
        const inputHint = document.createElement('div');
        inputHint.className = 'agent-input-hint';
        inputHint.textContent = this._agentT('agent_input_hint');
        footer.appendChild(inputHint);
        const controls = document.createElement('div');
        controls.className = 'agent-composer-controls';
        const modelSelect = document.createElement('select');
        modelSelect.id = 'agentModelSelect';
        modelSelect.className = 'agent-composer-model agent-select omt-dd';
        modelSelect.setAttribute('aria-label', this._agentT('agent_profile_default_model'));
        modelSelect.addEventListener('change', () => this._agentOnModelChanged());
        controls.appendChild(modelSelect);
        controls.appendChild(this._agentBuildComposerTools());
        const composerActions = document.createElement('div');
        composerActions.className = 'agent-composer-actions';
        const sendBtn = document.createElement('button');
        sendBtn.id = 'agentSendBtn';
        sendBtn.className = 'modal-btn primary';
        sendBtn.textContent = this._agentT('agent_send');
        sendBtn.addEventListener('click', () => { void this._agentSend(); });
        composerActions.appendChild(sendBtn);
        const stopBtn = document.createElement('button');
        stopBtn.id = 'agentStopBtn';
        stopBtn.className = 'modal-btn danger';
        stopBtn.hidden = true;
        stopBtn.textContent = this._agentT('agent_stop');
        stopBtn.addEventListener('click', () => this._agentStop());
        composerActions.appendChild(stopBtn);
        controls.appendChild(composerActions);
        footer.appendChild(controls);
        composerBox.appendChild(footer);
        const queueStatus = document.createElement('div');
        queueStatus.id = 'agentQueueStatus';
        queueStatus.className = 'acp-queue-bar agent-queue-bar';
        queueStatus.hidden = true;
        composer.appendChild(queueStatus);
        composer.appendChild(composerBox);
        chat.appendChild(composer);
        layout.appendChild(chat);
        root.appendChild(layout);

        const modalHost = document.createElement('div');
        modalHost.id = 'agentModalHost';
        modalHost.hidden = true;
        modalHost.className = 'agent-modal-host';
        root.appendChild(modalHost);
        this._agentRenderScopeBadge({ mode: 'scoped', deviceIds: [], sessionIds: [] });
        this._agentBindEscapeHandler();
        this._agentResizeInput(input);
        window.__omtDropdowns?.mountOmtDropdownsIn(controls);
        this._agentRenderPlacement();
        this._agentRenderPermPill();
        this._agentRenderContextMeter();
        this._agentRenderWatchBadge();
    }

    _agentModalHost() {
        const agentMode = typeof document !== 'undefined' && document.body
            && document.body.classList.contains('agent-mode');
        const settingsView = document.getElementById('settingsView');
        const settingsVisible = !agentMode && this._settingsActive === true
            && (!settingsView || settingsView.style.display !== 'none');
        const settingsHost = document.getElementById('agentSettingsModalHost');
        if (settingsHost && settingsVisible) return settingsHost;
        let host = document.getElementById('agentModalHost');
        if (!host) {
            const root = document.getElementById('agentView');
            if (root) {
                host = document.createElement('div');
                host.id = 'agentModalHost';
                host.hidden = true;
                host.className = 'agent-modal-host';
                root.appendChild(host);
            }
        }
        return host;
    }

    _agentAbortError() {
        const error = new Error(this._agentT('agent_cancelled'));
        error.name = 'AbortError';
        return error;
    }

    _agentModal(title, bodyNodes, buttons, options = {}) {
        const signal = options && options.signal;
        if (signal && signal.aborted) return Promise.reject(this._agentAbortError());
        // Serialize concurrent modals so a second dialog (e.g. rename/delete)
        // never clobbers an active permission confirmation and orphans its promise.
        const showNow = () => {
            const host = this._agentModalHost();
            if (!host) return Promise.reject(this._agentAbortError());
            if (signal && signal.aborted) return Promise.reject(this._agentAbortError());
            host.textContent = '';
            const panel = document.createElement('div');
            panel.className = 'agent-modal' + (options && options.className ? ' ' + options.className : '');
            panel.setAttribute('role', 'dialog');
            panel.setAttribute('aria-modal', 'true');
            const h = document.createElement('h3');
            h.textContent = title;
            h.id = 'agentModalTitle';
            panel.setAttribute('aria-labelledby', h.id);
            panel.appendChild(h);
            for (const node of bodyNodes || []) panel.appendChild(node);
            const row = document.createElement('div');
            row.className = 'agent-modal-row';
            const btnList = buttons || [];
            const cancelBtn = btnList.find((b) => b && (b.cancel === true || b.value === null || b.value === false || (b.value && b.value.cancelled)))
                || btnList[btnList.length - 1];
            const result = new Promise((resolve, reject) => {
                let settled = false;
                const cleanup = () => {
                    if (signal) signal.removeEventListener('abort', onAbort);
                    if (this._agentActiveModalCancel === onEscapeCancel) {
                        this._agentActiveModalCancel = null;
                    }
                };
                const finish = (fn, value) => {
                    if (settled) return;
                    settled = true;
                    cleanup();
                    window.__omtDropdowns?.closeAll?.();
                    row.querySelectorAll('button').forEach((button) => { button.disabled = true; });
                    host.hidden = true;
                    host.style.display = 'none';
                    // Drop the body now that the answer is in: a permission dialog
                    // can carry megabytes of argument text, and a hidden node kept
                    // in the DOM still holds it plus every listener closure
                    // (issue #16 review).
                    host.textContent = '';
                    fn(value);
                };
                const onAbort = () => finish(reject, this._agentAbortError());
                const onEscapeCancel = () => {
                    if (cancelBtn) finish(resolve, cancelBtn.value);
                    else onAbort();
                };
                this._agentActiveModalCancel = onEscapeCancel;
                for (const btn of btnList) {
                    const el = document.createElement('button');
                    el.type = 'button';
                    el.className = 'modal-btn ' + (btn.kind || '');
                    el.textContent = btn.label;
                    if (btn.id) el.id = btn.id;
                    el.addEventListener('click', () => finish(resolve, btn.value));
                    row.appendChild(el);
                }
                if (signal) signal.addEventListener('abort', onAbort, { once: true });
                if (options && typeof options.onMount === 'function') {
                    options.onMount((value) => finish(resolve, value), panel);
                }
            });
            panel.appendChild(row);
            host.appendChild(panel);
            host.hidden = false;
            host.style.display = 'flex';
            window.__omtDropdowns?.mountOmtDropdownsIn(panel);
            const focusable = panel.querySelector('input, select:not(.omt-dd-native), textarea, button');
            if (focusable) focusable.focus();
            return result;
        };
        if (!this._agentModalBusy) {
            this._agentModalBusy = true;
            const p = showNow();
            const release = () => {
                this._agentModalBusy = false;
                if (this._agentModalQueue && this._agentModalQueue.length) {
                    const next = this._agentModalQueue.shift();
                    next();
                }
            };
            p.then(release, release);
            return p;
        }
        if (!this._agentModalQueue) this._agentModalQueue = [];
        return new Promise((resolve, reject) => {
            let removed = false;
            const onQueuedAbort = () => {
                if (removed) return;
                removed = true;
                const idx = this._agentModalQueue.indexOf(start);
                if (idx >= 0) this._agentModalQueue.splice(idx, 1);
                reject(this._agentAbortError());
            };
            const start = () => {
                if (removed) return;
                removed = true;
                if (signal) signal.removeEventListener('abort', onQueuedAbort);
                this._agentModalBusy = true;
                const p = showNow();
                const release = () => {
                    this._agentModalBusy = false;
                    if (this._agentModalQueue && this._agentModalQueue.length) {
                        const next = this._agentModalQueue.shift();
                        next();
                    }
                };
                p.then((v) => { release(); resolve(v); }, (e) => { release(); reject(e); });
            };
            if (signal) signal.addEventListener('abort', onQueuedAbort, { once: true });
            this._agentModalQueue.push(start);
        });
    }

    async _agentAskPermission(info = {}) {
        const { toolName, risk, args, detail, signal } = info;
        const nodes = [];
        const p = document.createElement('p');
        p.textContent = this._agentT('agent_perm_prompt', { tool: toolName, risk });
        nodes.push(p);
        if (toolName === 'session_create') {
            // The generic line above only says "run session_create". The real
            // grant is bigger: once the session exists, terminal_write into it
            // is not asked again (perm.js agentCreatedSession) — i.e. any
            // command on that device. Say so, and show the target in terms the
            // user can recognize instead of bare ids (issue #16 W8-01).
            const warning = document.createElement('p');
            warning.className = 'agent-modal-status warning';
            warning.textContent = this._agentT('agent_perm_session_create_consequence');
            nodes.push(warning);
            const a = args || {};
            // this.devices is omts Device {id, name} as fetchDevices() stored
            // it; resolve the name the way the device list does, and keep the
            // full id next to it — the id is the authoritative selector.
            const deviceId = String(a.device_id || '');
            const device = (Array.isArray(this.devices) ? this.devices : [])
                .find((d) => d && d.id === deviceId);
            const deviceLabel = this._agentPermDeviceLabel(device);
            // A name that did not pass signature verification is just a name
            // the server sent: the device list marks it (devices.js
            // _deviceSignedState), and so must the approval target. It then
            // shows the bare id and says why (issue #16, review round 2).
            // A name with no signature record at all is no more than that
            // either, and gets the same treatment (review round 3 ⑤).
            const unverifiedName = this._agentPermUnverifiedName(device);
            const targetText = this._agentT('agent_perm_session_create_target', {
                device: unverifiedName ? deviceId
                    : (deviceLabel ? deviceLabel + ' (' + deviceId + ')' : (deviceId || '—')),
                cmd: String(a.cmd || '—'),
                cwd: String(a.cwd || '—'),
            });
            if (targetText.length > 2000) {
                nodes.push(...this._agentPermTextNodes(targetText, { className: 'agent-perm-target agent-perm-args-review' }));
            } else {
                const target = document.createElement('p');
                target.className = 'agent-perm-target';
                target.textContent = targetText;
                nodes.push(target);
            }
            if (unverifiedName) {
                const unverified = document.createElement('p');
                unverified.className = 'agent-modal-status warning';
                unverified.textContent = unverifiedName;
                nodes.push(unverified);
            }
        }
        if (detail) {
            if (detail.length > 2000) {
                // js_run code: no size cap, so it may fold (see _agentPermTextNodes).
                nodes.push(...this._agentPermTextNodes(detail));
            } else {
                const target = document.createElement('p');
                target.className = 'agent-perm-target';
                target.textContent = detail;
                nodes.push(target);
            }
        }
        const targetInfo = info.target;
        if (targetInfo && targetInfo.unverifiedName) {
            // The terminal's session name did not pass signature
            // verification (sessions.js _sessionSignedNameState). core.js
            // leaves it out of the target line — which shows the id instead —
            // because here it would read like the real terminal; say why.
            const unverified = document.createElement('p');
            unverified.className = 'agent-modal-status warning';
            unverified.textContent = this._agentT('agent_perm_session_name_unverified', {
                name: targetInfo.unverifiedName,
                reason: this._agentSessionUnverifiedTitle(targetInfo.reason),
            });
            nodes.push(unverified);
        }
        if (targetInfo && targetInfo.unverifiedDeviceName) {
            // Likewise the device the terminal sits on: its part of the
            // target line is the device id unless the device list holds a
            // verified signed name for it (issue #16, review round 3 ⑤).
            const unverified = document.createElement('p');
            unverified.className = 'agent-modal-status warning';
            unverified.textContent = this._agentT('agent_perm_device_name_unverified', {
                name: targetInfo.unverifiedDeviceName,
                reason: this._agentSessionUnverifiedTitle(targetInfo.deviceReason),
            });
            nodes.push(unverified);
        }
        const mcpServer = (toolName === 'mcp_call' || toolName === 'mcp_list_tools') && args && args.server
            ? String(args.server) : '';
        if (mcpServer) {
            // MCP grants are per server (core.js _permNameFor): an answer
            // remembered here covers launching the server and every tool on
            // it. Say so, and say when the call itself launches a process
            // (issue #16 W8-08).
            if (toolName === 'mcp_list_tools') {
                const start = document.createElement('p');
                start.className = 'agent-modal-status warning';
                start.textContent = this._agentT('agent_perm_mcp_start', { server: mcpServer });
                nodes.push(start);
            }
            const scope = document.createElement('p');
            scope.className = 'agent-perm-scope';
            scope.textContent = this._agentT('agent_perm_mcp_server_scope', { server: mcpServer });
            nodes.push(scope);
        }
        if (toolName === 'terminal_write' || toolName === 'terminal_key') {
            const scope = document.createElement('p');
            scope.className = 'agent-perm-scope';
            scope.textContent = this._agentT('agent_perm_scope_target', { target: detail || '—' });
            nodes.push(scope);
        }
        const argsText = String(JSON.stringify(args || {}, null, 2));
        if (argsText.length > 2000) {
            nodes.push(...this._agentPermTextNodes(argsText));
        } else {
            const pre = document.createElement('pre');
            pre.className = 'agent-perm-args';
            pre.textContent = argsText;
            nodes.push(pre);
        }
        const buttons = [
            { label: this._agentT('agent_perm_once'), value: { allowed: true, remember: 'once' }, kind: 'primary' },
        ];
        // dangerous tools get no memory in any form (perm.recordDecision
        // enforces the same rule) — every call asks again.
        if (risk !== 'dangerous') {
            const targetScope = toolName === 'terminal_write' || toolName === 'terminal_key';
            buttons.push({
                label: this._agentT(targetScope ? 'agent_perm_session_target' : 'agent_perm_session'),
                value: { allowed: true, remember: 'session' },
            });
            // Chat-scoped grants get no "always" button: one session_create
            // approval is a shell the agent can type into unasked, so it is
            // never pre-approved for later chats (issue #16 W8-02).
            // perm.recordDecision degrades a stray "always" to chat memory.
            if (!this._agentPermIsChatScoped(toolName)) {
                buttons.push({
                    label: this._agentT(targetScope ? 'agent_perm_always_target' : 'agent_perm_always'),
                    value: { allowed: true, remember: 'always' },
                });
            }
        }
        buttons.push({ label: this._agentT('agent_perm_deny'), value: { allowed: false, remember: 'once' }, kind: 'danger' });
        buttons.push({ label: this._agentT('agent_cancel'), value: { allowed: false, remember: 'once', cancelled: true } });
        return await this._agentModal(this._agentT('agent_perm_title'), nodes, buttons, { signal });
    }

    _agentPermDeviceLabel(device) {
        if (!device) return '';
        // Same resolution as the sidebar device list (signed name first).
        const name = typeof this._deviceDisplayNameOf === 'function'
            ? this._deviceDisplayNameOf(device) : (device.name || '');
        return String(name || '').trim();
    }

    // '' when the device's name is backed by a verified signature record, or
    // when this page has no signed name state to read, or when the device has
    // no name to pass off; otherwise the sentence shown next to the bare
    // device id. Uses the device list's own state and wording, so the
    // approval target and the sidebar never disagree about a name.
    //
    // The list helpers call a name with no record at all "verified" (nothing
    // to flag in a list), but here the name is what the user is asked to
    // approve against, and without a record it is only what the server sent
    // (issue #16, review round 3 ⑤).
    _agentPermUnverifiedName(device) {
        if (!device || typeof this._deviceSignedState !== 'function'
            || typeof this._deviceUnverifiedNameTitle !== 'function') return '';
        const signed = this._deviceSignedState(device);
        if (signed && signed.verified === true && typeof signed.value === 'string' && signed.value.trim() !== '') return '';
        const name = String((signed && signed.value) || device.name || '').trim();
        if (!name) return '';
        const reason = signed && signed.verified !== true
            ? this._deviceUnverifiedNameTitle(signed.reason)
            : this._agentT('agent_perm_name_unsigned_reason');
        return this._agentT('agent_perm_device_name_unverified', { name, reason });
    }

    // The session list's own explanation for a session name that did not pass
    // verification — the same choice of text sessions.js shows next to it.
    _agentSessionUnverifiedTitle(reason) {
        if (reason === 'unsigned') return this._agentT('agent_perm_name_unsigned_reason');
        if (reason === 'no_tofu') return this._agentT('device_name_unverified_no_tofu');
        if (reason === 'bad_sig') return this._agentT('device_name_unverified_bad_sig');
        if (reason === 'record_missing') return this._agentT('device_name_unverified_missing');
        return this._agentT('device_name_unverified');
    }

    // A grant the engine refuses to honor from the persisted list is
    // chat-scoped (perm.js: "always allow session_create" from an older build
    // must not pre-approve it), so the dialog must not offer an "always"
    // button the engine would not keep. Asking the engine through its
    // exported decide() keeps one source of truth and needs no extra name on
    // window.__omtAgentPerm — the Makefile lists those exports by hand.
    _agentPermIsChatScoped(toolName) {
        const decide = this._agentMods().perm && this._agentMods().perm.decide;
        // Without the engine: offer no persisted grant (the harness never runs
        // without it — see _agentActivate).
        if (typeof decide !== 'function') return true;
        return decide({
            toolName, risk: 'mutating', rules: { allow: [toolName], deny: [], sessionAllow: [] }, ctx: {},
        }) !== 'allow';
    }

    // Text the user is about to approve is never cut silently (issue #16
    // W8-03): the dialog used to keep the first 2000 chars of the argument
    // JSON, so a terminal_write whose payload sat past that point — or most
    // of any file_write — was approved unseen. Up to FULL chars the text is
    // rendered in full in a scrollable block with a note saying how long it
    // is (terminal_write tops out at 4096 bytes, so its text is never
    // hidden). Beyond FULL (file_write accepts 4 MiB) the middle is folded
    // behind a marker that states how many chars are hidden, above a warning
    // that this is not the complete content. "Show full content" then pages
    // the text in — one PAGE-sized slice laid out at a time, because a 4 MiB
    // block in a single pre-wrap element costs ~0.6 s of main thread and
    // several hundred MB — and the note follows the page on screen, so a
    // partial view is never presented as the whole content.
    _agentPermTextNodes(text, { className = 'agent-perm-args agent-perm-args-review' } = {}) {
        const FULL = 20000;
        const EDGE = 2000;
        const PAGE = 40000;
        const nodes = [];
        const pre = document.createElement('pre');
        pre.className = className;
        if (text.length > FULL) {
            const total = text.length;
            const note = document.createElement('p');
            note.className = 'agent-modal-status warning';
            note.textContent = this._agentT('agent_perm_args_folded', { total, n: total - 2 * EDGE });
            pre.textContent = text.slice(0, EDGE)
                + '\n' + this._agentT('agent_perm_args_omitted', { n: total - 2 * EDGE }) + '\n'
                + text.slice(-EDGE);
            const button = (key) => {
                const el = document.createElement('button');
                el.type = 'button';
                el.className = 'modal-btn';
                el.textContent = this._agentT(key);
                return el;
            };
            const nav = document.createElement('div');
            nav.className = 'agent-perm-pager';
            const show = button('agent_perm_args_show_full');
            const prev = button('agent_perm_args_prev');
            const next = button('agent_perm_args_next');
            let page = -1; // -1 = the folded head/tail preview
            const pages = Math.ceil(total / PAGE);
            const render = () => {
                const start = page * PAGE;
                const last = start + PAGE >= total;
                pre.textContent = text.slice(start, start + PAGE);
                // The block scrolls on its own: a new page starts at its
                // first line, not wherever the previous one was scrolled to.
                pre.scrollTop = 0;
                pre.scrollLeft = 0;
                note.className = 'agent-perm-scope';
                note.textContent = last
                    ? this._agentT('agent_perm_args_last_part', { total })
                    : this._agentT('agent_perm_args_part', { page: page + 1, pages, total });
                prev.hidden = page === 0;
                next.hidden = last;
            };
            show.addEventListener('click', () => { show.hidden = true; page = 0; render(); });
            prev.addEventListener('click', () => { if (page > 0) { page -= 1; render(); } });
            next.addEventListener('click', () => { if ((page + 1) * PAGE < total) { page += 1; render(); } });
            prev.hidden = true;
            next.hidden = true;
            nav.append(show, prev, next);
            nodes.push(note, pre, nav);
        } else {
            if (text.length > 2000) {
                const note = document.createElement('p');
                note.className = 'agent-perm-scope';
                note.textContent = this._agentT('agent_perm_args_long', { n: text.length });
                nodes.push(note);
            }
            pre.textContent = text;
            nodes.push(pre);
        }
        return nodes;
    }

    async _agentAskUser(info = {}) {
        const { question, options, signal } = info;
        const optList = Array.isArray(options) ? options.map((o) => String(o)).filter(Boolean) : [];
        const bodyNodes = [];

        const qWrap = document.createElement('div');
        qWrap.className = 'agent-ask-question';
        this._agentMarkdownRender(qWrap, String(question || ''));
        bodyNodes.push(qWrap);

        let resolveDirect = null;
        if (optList.length) {
            const optGroup = document.createElement('div');
            optGroup.className = 'agent-ask-options';
            optGroup.setAttribute('role', 'group');
            optList.forEach((optText, idx) => {
                const btn = document.createElement('button');
                btn.type = 'button';
                btn.className = 'agent-ask-option';
                const num = document.createElement('span');
                num.className = 'agent-ask-option-num';
                num.textContent = String(idx + 1);
                const lbl = document.createElement('span');
                lbl.className = 'agent-ask-option-text';
                lbl.textContent = optText;
                const arrow = document.createElement('span');
                arrow.className = 'agent-ask-option-arrow';
                arrow.setAttribute('aria-hidden', 'true');
                arrow.textContent = '↵';
                btn.append(num, lbl, arrow);
                btn.addEventListener('click', () => {
                    if (typeof resolveDirect === 'function') resolveDirect({ __opt: optText });
                });
                optGroup.appendChild(btn);
            });
            bodyNodes.push(optGroup);
        }

        const replyWrap = document.createElement('div');
        replyWrap.className = 'agent-ask-reply-wrap';
        if (optList.length) {
            const replyLbl = document.createElement('label');
            replyLbl.className = 'agent-ask-reply-label';
            replyLbl.textContent = this._agentT('agent_ask_custom_label');
            replyWrap.appendChild(replyLbl);
        }
        const input = document.createElement('textarea');
        input.rows = 2;
        input.className = 'agent-ask-textarea';
        input.placeholder = this._agentT('agent_ask_input_placeholder');
        input.addEventListener('keydown', (ev) => {
            if (ev.key === 'Enter' && !ev.isComposing && ev.keyCode !== 229) {
                if ((ev.ctrlKey || ev.metaKey) || (!this.isMobile && !ev.shiftKey)) {
                    ev.preventDefault();
                    if (typeof resolveDirect === 'function') resolveDirect('__submit__');
                }
            }
        });
        replyWrap.appendChild(input);
        bodyNodes.push(replyWrap);

        const buttons = [
            {
                label: this._agentT('agent_cancel'),
                value: { answer: null, declined: true, cancelled: true },
                id: 'agentAskCancel',
                cancel: true,
            },
            { label: this._agentT('agent_ask_submit'), value: '__submit__', kind: 'primary' },
        ];
        const chosen = await this._agentModal(this._agentT('agent_ask_title'), bodyNodes, buttons, {
            signal,
            className: 'agent-ask-modal',
            onMount: (finish, box) => {
                resolveDirect = finish;
                if (box) box.classList.add('agent-ask-modal');
                setTimeout(() => { try { input.focus(); } catch (_) {} }, 10);
            },
        });
        if (chosen === '__submit__') return { answer: input.value };
        if (chosen && typeof chosen === 'object' && '__opt' in chosen) return { answer: chosen.__opt };
        return chosen || { answer: null, declined: true, cancelled: true };
    }

    _agentBindEscapeHandler() {
        if (this._agentEscapeHandler || typeof window === 'undefined') return;
        this._agentEscapeHandler = (ev) => {
            if (ev.key !== 'Escape') return;
            if (this._agentAttachPreviewModal) {
                ev.preventDefault();
                ev.stopPropagation();
                this._agentCloseAttachmentPreview();
                return;
            }
            const modal = this._agentModalHost();
            if (modal && !modal.hidden && modal.style.display !== 'none') {
                if (typeof this._agentActiveModalCancel === 'function') {
                    this._agentActiveModalCancel();
                    return;
                }
                const harness = this._agentCurrentHarness();
                if (harness && typeof harness.requestStop === 'function') harness.requestStop();
                return;
            }
            if (this._agentClosePopover()) return;
            const sidebar = document.getElementById('agentSessionSidebar');
            if (sidebar && sidebar.classList.contains('is-open')) {
                this._agentToggleSessionSidebar(false);
            }
        };
        window.addEventListener('keydown', this._agentEscapeHandler);
    }

    _agentToggleSessionSidebar(open) {
        const sidebar = document.getElementById('agentSessionSidebar');
        const backdrop = document.getElementById('agentSidebarBackdrop');
        const toggle = document.getElementById('agentSidebarToggle');
        if (!sidebar) return;
        const next = open === undefined
            ? !sidebar.classList.contains('is-open') : !!open;
        sidebar.classList.toggle('is-open', next);
        if (backdrop) backdrop.classList.toggle('is-visible', next);
        if (toggle) toggle.setAttribute('aria-expanded', next ? 'true' : 'false');
        sidebar.setAttribute('aria-hidden', this._agentCompactLayout() && !next ? 'true' : 'false');
    }

    // Auto-grow between 2 rows (~56px) and 5 rows (~118px) at the current
    // 13px/1.45 typography — the composer owns the exact bounds so the
    // textarea never crowds out the transcript on short viewports.
    _agentResizeInput(input, { keepCaretVisible = false } = {}) {
        if (!input) return;
        const prevScrollTop = input.scrollTop || 0;
        const atBottom = (input.scrollHeight || 0) - (input.clientHeight || 0) - prevScrollTop <= 4;
        const caretAtEnd = typeof input.selectionEnd === 'number' && input.selectionEnd >= input.value.length;
        input.style.height = 'auto';
        const min = 56;
        const max = 118;
        const measured = Math.max(input.scrollHeight || min, min);
        input.style.height = Math.min(measured, max) + 'px';
        input.style.overflowY = measured > max ? 'auto' : 'hidden';
        if (caretAtEnd && (atBottom || keepCaretVisible)) {
            input.scrollTop = input.scrollHeight;
        } else if (prevScrollTop > 0 && input.scrollTop !== prevScrollTop) {
            input.scrollTop = prevScrollTop;
        }
    }

    _agentSetQueueStatus(count) {
        const bar = document.getElementById('agentQueueStatus');
        if (!bar) return;
        const harness = this._agentCurrentHarness ? this._agentCurrentHarness() : null;
        let items = [];
        if (harness && typeof harness.listSteerQueue === 'function') {
            items = harness.listSteerQueue();
        } else if (harness && Array.isArray(harness._steerQueue)) {
            items = harness._steerQueue.map((entry, idx) => {
                const full = typeof entry === 'object' && entry ? String(entry.text || '') : String(entry || '');
                const atts = typeof entry === 'object' && entry && Array.isArray(entry.attachments) ? entry.attachments.length : 0;
                return {
                    queue_id: (entry && entry.queue_id) || ('sq-idx-' + idx),
                    text: full.replace(/\s+/g, ' ').trim() || (atts ? `[${atts} attachment(s)]` : ''),
                    full_text: full,
                    attachments: (entry && entry.attachments) || null,
                    attachments_count: atts,
                    prioritized: !!(entry && entry.prioritized),
                };
            });
        }
        const n = items.length || Number(count) || 0;
        if (!n) {
            this._agentClearInsertChoice?.();
            bar.hidden = true;
            bar.textContent = '';
            return;
        }
        bar.hidden = false;
        bar.textContent = '';
        bar.classList.add('acp-queue-bar', 'agent-queue-bar');

        if (!items.length) {
            // Fallback when tests invoke _agentSetQueueStatus(n) directly without a populated _steerQueue.
            const row = document.createElement('div');
            row.className = 'acp-queue-row';
            const main = document.createElement('div');
            main.className = 'acp-queue-main';
            const badge = document.createElement('span');
            badge.className = 'acp-queue-badge';
            badge.textContent = this._agentT('acp_queued_badge');
            const txt = document.createElement('span');
            txt.className = 'acp-queue-text';
            txt.textContent = this._agentT('agent_queue_status', { n });
            main.append(badge, txt);
            row.appendChild(main);
            bar.appendChild(row);
            return;
        }

        if (items.length >= 2) {
            const hdr = document.createElement('div');
            hdr.className = 'acp-queue-header';
            const title = document.createElement('span');
            title.className = 'acp-queue-header-title';
            title.textContent = this._agentT('acp_queue_header', { n: items.length });
            const mergeBtn = document.createElement('button');
            mergeBtn.type = 'button';
            mergeBtn.className = 'acp-queue-insert-all-btn';
            mergeBtn.textContent = this._agentT('acp_queue_insert_all');
            mergeBtn.title = this._agentT('acp_queue_insert_all_hint');
            mergeBtn.addEventListener('click', () => {
                this._agentRequestQueueInsert(harness, null, { mergeAll: true });
            });
            hdr.append(title, mergeBtn);
            bar.appendChild(hdr);
        }

        if (!this._agentExpandedQueueIds) this._agentExpandedQueueIds = new Set();
        const activeIds = new Set(items.map((q) => q.queue_id));
        for (const id of Array.from(this._agentExpandedQueueIds)) {
            if (!activeIds.has(id)) this._agentExpandedQueueIds.delete(id);
        }

        for (const q of items) {
            const row = document.createElement('div');
            row.className = 'acp-queue-row';
            row.dataset.queueId = q.queue_id;
            const main = document.createElement('div');
            main.className = 'acp-queue-main';

            const badge = document.createElement('span');
            badge.className = 'acp-queue-badge';
            badge.textContent = q.prioritized
                ? this._agentT('acp_prioritized')
                : this._agentT('acp_queued_badge');

            const displayText = q.text || `[${q.attachments_count || 1} attachment(s)]`;
            const fullText = String(q.full_text || displayText);
            const isExpanded = this._agentExpandedQueueIds.has(q.queue_id);
            const canExpand = fullText.length > 36 || fullText.includes('\n') || fullText !== displayText;

            const txt = document.createElement('span');
            txt.className = 'acp-queue-text';
            txt.textContent = displayText;
            txt.title = fullText;

            const expandBtn = canExpand ? document.createElement('button') : null;
            if (expandBtn) {
                expandBtn.type = 'button';
                expandBtn.className = 'acp-queue-expand-btn';
                expandBtn.textContent = this._agentT(isExpanded ? 'acp_queue_collapse' : 'acp_queue_expand');
                expandBtn.setAttribute('aria-expanded', isExpanded ? 'true' : 'false');
                expandBtn.addEventListener('click', () => {
                    if (this._agentExpandedQueueIds.has(q.queue_id)) this._agentExpandedQueueIds.delete(q.queue_id);
                    else this._agentExpandedQueueIds.add(q.queue_id);
                    this._agentSetQueueStatus();
                });
            }

            const editBtn = document.createElement('button');
            editBtn.type = 'button';
            editBtn.className = 'acp-queue-edit-btn';
            editBtn.textContent = this._agentT('acp_queue_edit');
            editBtn.title = this._agentT('acp_queue_edit_hint');
            editBtn.addEventListener('click', () => {
                const removed = harness?.removeSteerItem?.(q.queue_id);
                this._agentExpandedQueueIds.delete(q.queue_id);
                const recalled = (removed && typeof removed === 'object') ? removed.text : (removed || fullText);
                this._agentRecallMessageToComposer(recalled);
                if (removed && typeof removed === 'object' && Array.isArray(removed.attachments) && removed.attachments.length && this._agentState) {
                    this._agentState.attachments = (this._agentState.attachments || []).concat(removed.attachments);
                    this._agentRenderAttachments?.();
                }
                this._agentSetQueueStatus();
            });

            const nowBtn = document.createElement('button');
            nowBtn.type = 'button';
            nowBtn.className = 'acp-queue-now-btn';
            nowBtn.textContent = q.prioritized
                ? this._agentT('acp_insert_change')
                : this._agentT('acp_send_now');
            nowBtn.addEventListener('click', () => {
                this._agentRequestQueueInsert(harness, q, { mergeAll: false });
            });

            const rmBtn = document.createElement('button');
            rmBtn.type = 'button';
            rmBtn.className = 'acp-queue-cancel-btn';
            rmBtn.textContent = '×';
            rmBtn.setAttribute('aria-label', this._agentT('cancel'));
            rmBtn.addEventListener('click', () => {
                harness?.removeSteerItem?.(q.queue_id);
                this._agentExpandedQueueIds.delete(q.queue_id);
                this._agentSetQueueStatus();
            });

            main.append(badge, txt);
            if (expandBtn) main.appendChild(expandBtn);
            main.append(editBtn, nowBtn, rmBtn);
            row.appendChild(main);
            if (isExpanded && canExpand) {
                row.classList.add('is-expanded');
                const detail = document.createElement('pre');
                detail.className = 'acp-queue-detail';
                detail.textContent = fullText;
                row.appendChild(detail);
            }
            bar.appendChild(row);
        }
    }

    _agentClearInsertChoice() {
        if (this._agentInsertDialog) {
            this._agentInsertDialog.remove();
            this._agentInsertDialog = null;
        }
    }

    _agentShowInsertChoice(harness, q, { mergeAll = false } = {}) {
        if (!harness || !q) return;
        this._agentClearInsertChoice();
        const host = document.getElementById('agentView') || document.body;
        if (!host) return;
        const backdrop = document.createElement('div');
        backdrop.className = 'acp-attach-modal-backdrop acp-popup agent-insert-choice-backdrop';
        const dialog = document.createElement('div');
        dialog.className = 'acp-attach-modal acp-insert-choice';
        const title = this._agentT('acp_insert_choice');
        dialog.setAttribute('role', 'alertdialog');
        dialog.setAttribute('aria-modal', 'true');
        dialog.setAttribute('aria-label', title);

        const titleEl = document.createElement('strong');
        titleEl.textContent = title;
        const previewEl = document.createElement('div');
        previewEl.className = 'acp-queue-text';
        previewEl.textContent = q.text || q.full_text || '';
        const warnEl = document.createElement('div');
        warnEl.textContent = this._agentT('acp_insert_warning');

        const actions = document.createElement('div');
        actions.className = 'acp-insert-actions';
        const waitBtn = document.createElement('button');
        waitBtn.type = 'button';
        waitBtn.className = 'acp-restart-btn primary';
        waitBtn.textContent = this._agentT('acp_insert_wait');
        const stopBtn = document.createElement('button');
        stopBtn.type = 'button';
        stopBtn.className = 'acp-stop-btn';
        stopBtn.textContent = this._agentT('acp_insert_stop');

        const close = () => {
            if (this._agentInsertDialog === backdrop) this._agentInsertDialog = null;
            backdrop.remove();
        };
        waitBtn.addEventListener('click', close);
        stopBtn.addEventListener('click', () => {
            if (stopBtn.disabled) return;
            stopBtn.disabled = true;
            close();
            if (!harness.state || !harness.state.running) {
                this._agentDrainAndDispatchSteer(harness, { mode: mergeAll ? 'all' : 'head' });
                return;
            }
            harness._drainQueuedOnStop = mergeAll ? 'all' : 'head';
            this._agentSetActivity?.('agent_activity_stopping');
            harness.requestStop();
        });
        backdrop.addEventListener('click', (e) => { if (e.target === backdrop) close(); });
        dialog.addEventListener('keydown', (e) => {
            if (e.key === 'Escape') { e.stopPropagation(); close(); }
            if (e.key === 'Tab') {
                e.preventDefault();
                (e.target === waitBtn && !stopBtn.disabled ? stopBtn : waitBtn).focus();
            }
        });
        actions.append(waitBtn, stopBtn);
        dialog.append(titleEl, previewEl, warnEl, actions);
        backdrop.appendChild(dialog);
        this._agentInsertDialog = backdrop;
        host.appendChild(backdrop);
        try { waitBtn.focus({ preventScroll: true }); } catch (_) {}
    }

    _agentRequestQueueInsert(harness, q, { mergeAll = false } = {}) {
        if (!harness) return;
        const isRunning = !!(harness.state && harness.state.running);
        if (mergeAll) {
            harness.prioritizeSteerItem?.(null, { mergeAll: true });
        } else if (q && q.queue_id) {
            harness.prioritizeSteerItem?.(q.queue_id);
        }
        this._agentSetQueueStatus();
        if (!isRunning) {
            // When idle/stopped, clicking Insert sends the queued message right
            // away instead of forcing the user to click Edit and re-send.
            if (typeof harness.sendUserMessage === 'function') {
                this._agentDrainAndDispatchSteer(harness, { mode: mergeAll ? 'all' : 'head' });
            }
            return;
        }
        const items = typeof harness.listSteerQueue === 'function' ? harness.listSteerQueue() : [];
        const target = items[0] || q;
        if (target) {
            this._agentShowInsertChoice(harness, target, { mergeAll });
        }
    }

    _agentDrainAndDispatchSteer(harness, { mode = 'all' } = {}) {
        if (!harness || (harness.state && harness.state.running)) return false;
        const mergeAll = mode !== 'head';
        let next = null;
        if (typeof harness.drainSteerQueue === 'function') {
            next = harness.drainSteerQueue({ mergeAll });
        } else if (Array.isArray(harness._steerQueue) && harness._steerQueue.length) {
            if (mergeAll && harness._steerQueue.length >= 2) {
                const texts = [];
                const atts = [];
                for (const entry of harness._steerQueue) {
                    if (entry && typeof entry === 'object') {
                        if (entry.text) texts.push(String(entry.text));
                        if (Array.isArray(entry.attachments)) atts.push(...entry.attachments);
                    } else if (entry) {
                        texts.push(String(entry));
                    }
                }
                harness._steerQueue = [];
                next = { text: texts.join('\n\n'), attachments: atts.length ? atts : null };
            } else {
                const raw = harness._steerQueue.shift();
                next = (raw && typeof raw === 'object')
                    ? { text: String(raw.text || ''), attachments: raw.attachments || null }
                    : { text: String(raw || ''), attachments: null };
            }
        }
        this._agentSetQueueStatus();
        if (!next || (!next.text && !(next.attachments && next.attachments.length))) return false;
        const blocked = typeof harness.imageBlocker === 'function' && next.attachments
            ? harness.imageBlocker(next.attachments) : null;
        if (blocked) {
            this._agentRecallMessageToComposer?.(next.text);
            if (Array.isArray(next.attachments) && next.attachments.length && this._agentState) {
                this._agentState.attachments = (this._agentState.attachments || []).concat(next.attachments);
                this._agentRenderAttachments?.();
            }
            this._agentShowImageRefusal?.(blocked);
            return false;
        }
        let turn;
        try {
            turn = next.attachments
                ? harness.sendUserMessage(next.text, { attachments: next.attachments })
                : harness.sendUserMessage(next.text);
        } catch (e) {
            this._agentRecallMessageToComposer?.(next.text);
            this.showMessageGuard?.(String((e && e.message) || e));
            return false;
        }
        harness._agentPanelTurnPromise = turn;
        Promise.resolve(turn).then(() => {
            if (harness._agentPanelTurnPromise === turn) harness._agentPanelTurnPromise = null;
        }, (e) => {
            if (harness._agentPanelTurnPromise === turn) harness._agentPanelTurnPromise = null;
            if (this._agentCurrentHarness && this._agentCurrentHarness() !== harness) return;
            if (this._agentActivityTools) this._agentActivityTools.clear();
            this._agentSetActivity?.(null);
            this._agentRecallMessageToComposer?.(next.text);
            if (Array.isArray(next.attachments) && next.attachments.length && this._agentState) {
                this._agentState.attachments = (this._agentState.attachments || []).concat(next.attachments);
                this._agentRenderAttachments?.();
            }
            this.showMessageGuard?.(String((e && e.message) || e));
        });
        return true;
    }

    // Keep the activity indicator driven by harness lifecycle events. The
    // label describes the operation that is actually in progress; it is not a
    // timer pretending to know what the provider is doing internally.
    _agentSetActivity(key, vars = {}) {
        const el = document.getElementById('agentActivity');
        if (!el) return;
        const text = el.querySelector('.agent-activity-text');
        if (!key) {
            el.hidden = true;
            delete el.dataset.stage;
            if (text) text.textContent = '';
            return;
        }
        // A stop request can race with provider/tool callbacks that were
        // already queued. Keep the visible state on "stopping" until the
        // turn-end callback clears it, so late deltas or tool completions do
        // not make a cancelled run look active again.
        const harness = this._agentCurrentHarness();
        if (harness && harness.state && harness.state.stopRequested
            && key !== 'agent_activity_stopping') {
            key = 'agent_activity_stopping';
            vars = {};
        }
        if (text) text.textContent = this._agentT(key, vars);
        el.dataset.stage = key;
        el.hidden = false;
    }

    _agentTrackActivityTool(call) {
        if (!call || call.id === undefined || call.id === null) return;
        if (!this._agentActivityTools) this._agentActivityTools = new Map();
        const name = call.name ? String(call.name) : this._agentT('agent_tool_unknown');
        this._agentActivityTools.set(String(call.id), name);
    }

    _agentUntrackActivityTool(call) {
        if (!this._agentActivityTools || !call
            || call.id === undefined || call.id === null) return;
        this._agentActivityTools.delete(String(call.id));
    }

    _agentShowActiveToolActivity() {
        const tools = this._agentActivityTools;
        if (!tools || !tools.size) return false;
        if (tools.size === 1) {
            this._agentSetActivity('agent_activity_tool', { tool: tools.values().next().value });
        } else {
            this._agentSetActivity('agent_activity_tools', { n: tools.size });
        }
        return true;
    }

    _agentAppendTranscriptNode(transcript, node) {
        if (!transcript || !node) return;
        const activity = transcript.querySelector('#agentActivity');
        if (activity) transcript.insertBefore(node, activity);
        else transcript.appendChild(node);
    }

    _agentCurrentTitle(meta) {
        if (!meta) return this._agentT('agent_new_chat');
        return String(meta.title || meta.preview || this._agentT('agent_new_chat'))
            .replace(/\s+/g, ' ').trim() || this._agentT('agent_new_chat');
    }

    _agentSeedTitle(text) {
        const oneLine = String(text || '').replace(/\s+/g, ' ').trim();
        if (!oneLine) return this._agentT('agent_new_chat');
        return oneLine.length > 56 ? oneLine.slice(0, 55) + '…' : oneLine;
    }

    _agentMetaPreview(text) {
        const oneLine = String(text || '').replace(/\s+/g, ' ').trim();
        return oneLine.length > 120 ? oneLine.slice(0, 119) + '…' : oneLine;
    }

    _agentUpdateChatTitle(meta) {
        const title = document.getElementById('agentChatTitle');
        if (title) title.textContent = this._agentCurrentTitle(meta);
    }

    _agentMakeButton(label, className, onClick, title) {
        const button = document.createElement('button');
        button.type = 'button';
        button.className = className || '';
        button.textContent = label;
        if (title) {
            button.title = title;
            button.setAttribute('aria-label', title);
        }
        button.addEventListener('click', (ev) => {
            ev.stopPropagation();
            onClick(ev);
        });
        return button;
    }

    _agentSettingsDraftSnapshot() {
        const name = document.getElementById('agentProfileName');
        if (!name) return null;
        const read = (id) => {
            const el = document.getElementById(id);
            return el ? String(el.value || '').trim() : '';
        };
        const models = [];
        const rows = document.querySelectorAll('#agentModelRows .agent-model-row');
        for (const row of rows) {
            const inputs = row.querySelectorAll('input');
            if (inputs.length < 4) continue;
            models.push({
                id: String(inputs[0].value || '').trim(),
                display_name: String(inputs[1].value || '').trim(),
                max_context: String(inputs[2].value || '').trim(),
                max_output: String(inputs[3].value || '').trim(),
            });
        }
        return JSON.stringify({
            provider: {
                profile_id: this._agentSettingsNewProfile ? null : this._agentEditingId(),
                name: read('agentProfileName'),
                base_url: read('agentProfileBaseUrl'),
                protocol: read('agentProfileProtocol'),
                model: read('agentProfileModel'),
                secret_scheme: read('agentProfileScheme'),
                extra_headers: read('agentProfileExtraHeaders'),
                prompt_cache: document.getElementById('agentProfilePromptCache')
                    ? document.getElementById('agentProfilePromptCache').checked !== false
                    : true,
                // Keep the draft guard aware of a typed key without ever
                // retaining the key itself in the snapshot.
                api_key_pending: !!read('agentProfileApiKey'),
                models,
            },
            // MCP fields are a local, not-yet-registered draft. Include them
            // in the leave-settings guard so switching tabs does not silently
            // throw away a command the user has entered.
            mcp: ['agentMcpName', 'agentMcpCommand', 'agentMcpArgs', 'agentMcpEnv']
                .map((id) => [id, read(id)])
                .reduce((out, [id, value]) => { out[id] = value; return out; }, {}),
        });
    }

    _agentSettingsHasUnsavedChanges() {
        const current = this._agentSettingsDraftSnapshot();
        return !!(current && this._agentSettingsSnapshot && current !== this._agentSettingsSnapshot);
    }

    _agentSettingsMarkClean(scope = 'all') {
        // codex delta#5 P1：方法级守卫（挡住包括 _agentLoadProfileForm 在
        // 内的一切收割路径调用）——快照读真实页面 DOM，收割期间重置会把
        // 未保存的 agent 设置标成干净。
        if (this._settingsHarvestMode) return;
        const current = this._agentSettingsDraftSnapshot();
        if (current && (scope === 'provider' || scope === 'mcp') && this._agentSettingsSnapshot) {
            try {
                const previous = JSON.parse(this._agentSettingsSnapshot);
                const next = JSON.parse(current);
                previous[scope] = next[scope];
                this._agentSettingsSnapshot = JSON.stringify(previous);
            } catch (e) {
                this._agentSettingsSnapshot = current;
            }
        } else if (current) {
            this._agentSettingsSnapshot = current;
        }
        this._agentSettingsUpdateStatus();
    }

    _agentSetTestResult(text, kind) {
        const box = document.getElementById('agentProfileTestResult');
        if (!box) return;
        if (!text) {
            box.textContent = '';
            box.className = 'agent-test-result';
            box.hidden = true;
            return;
        }
        box.textContent = text;
        box.className = 'agent-test-result' + (kind ? ' is-' + kind : '');
        box.hidden = false;
    }

    _agentSettingsUpdateStatus(text, kind) {
        if (this._agentTestResultActive && text !== undefined) {
            this._agentSetTestResult(text, kind);
        }
        const status = document.getElementById('agentSettingsStatus');
        if (!status) return;
        if (text !== undefined) {
            status.textContent = text || '';
            status.className = 'agent-settings-status' + (kind ? ' ' + kind : '');
            return;
        }
        if (this._agentSettingsBusy) return;
        status.className = 'agent-settings-status';
        status.textContent = this._agentSettingsHasUnsavedChanges()
            ? this._agentT('agent_settings_unsaved') : '';
    }

    _agentSettingsSetBusy(busy, text, kind) {
        if (busy) this._agentSettingsCancelProbe();
        this._agentSettingsBusy = !!busy;
        const root = document.querySelector('.agent-settings');
        if (root) {
            root.querySelectorAll('[data-agent-settings-control]').forEach((el) => {
                el.disabled = !!busy;
            });
        }
        this._agentSettingsUpdateProfileActions();
        if (text !== undefined) this._agentSettingsUpdateStatus(text, kind);
        else if (!busy) this._agentSettingsUpdateStatus();
    }

    _agentSettingsBindDirtyEvents(root, form) {
        const onEdit = (ev) => {
            this._agentSettingsCancelProbe();
            if (ev?.target?.id === 'agentProfileBaseUrl') {
                void this._agentRefreshKeyState();
            }
        };
        // Delegate inside the form so newly added model rows are included.
        form.addEventListener('input', onEdit);
        form.addEventListener('change', onEdit);
        root.querySelectorAll('input, textarea, select').forEach((el) => {
            if (form.contains(el)) return;
            el.addEventListener('input', onEdit);
            el.addEventListener('change', onEdit);
        });
    }

    _agentSettingsCancelProbe() {
        const probe = this._agentSettingsProbe;
        this._agentSettingsProbe = null;
        this._agentTestResultActive = false;
        this._agentSetTestResult('');
        probe?.abort();
        this._agentSettingsUpdateStatus();
    }

    _agentSettingsSyncProfilePicker() {
        const picker = document.getElementById('agentProfilePicker');
        if (!picker) return;
        picker.value = this._agentSettingsNewProfile ? '__new__' : (this._agentEditingId() || '__new__');
        this._agentSettingsRenderProfileCards?.(this._agentProfiles());
    }

    _agentEditingId() {
        return document.getElementById('agentProfilePicker')?.dataset.editId || this._agentState?.activeProfileId;
    }

    _agentSettingsRenderProfileCards(profiles) {
        const host = document.getElementById('agentProfileCards');
        if (!host) return;
        host.textContent = '';
        const activeId = this._agentSettingsNewProfile ? '__new__'
            : ((this._agentState && this._agentState.activeProfileId) || '__new__');
        const picker = document.getElementById('agentProfilePicker');
        for (const profile of profiles || []) {
            const card = document.createElement('button');
            card.type = 'button';
            card.className = 'osan-provider-card' + (activeId === profile.id ? ' is-active' : '');
            card.dataset.profileId = profile.id;
            const head = document.createElement('div');
            head.className = 'osan-provider-card-head';
            const name = document.createElement('span');
            name.className = 'osan-provider-card-name';
            name.textContent = profile.name || profile.id;
            const badge = document.createElement('span');
            badge.className = 'osan-provider-proto-badge';
            badge.textContent = profile.protocol === 'anthropic' ? 'Anthropic' : 'OpenAI';
            head.append(name, badge);
            const sub = document.createElement('div');
            sub.className = 'osan-provider-card-sub';
            const count = Array.isArray(profile.models) ? profile.models.length : 0;
            sub.textContent = (profile.model || '—') + (count > 1 ? ` · ${count} models` : '');
            card.append(head, sub);
            card.addEventListener('click', () => {
                picker?.openEditor(profile.id);
            });
            host.appendChild(card);
        }
        const addCard = document.createElement('button');
        addCard.type = 'button';
        addCard.className = 'osan-provider-card is-new' + (activeId === '__new__' ? ' is-active' : '');
        addCard.textContent = '＋ ' + this._agentT('agent_profile_new');
        addCard.addEventListener('click', () => picker?.openEditor('__new__'));
        host.appendChild(addCard);
    }

    _agentSettingsRenderProfilePicker(profiles) {
        const picker = document.getElementById('agentProfilePicker');
        if (!picker) return;
        picker.textContent = '';
        for (const profile of profiles || []) {
            const option = document.createElement('option');
            option.value = profile.id;
            option.textContent = profile.name || profile.id;
            picker.appendChild(option);
        }
        const newOption = document.createElement('option');
        newOption.value = '__new__';
        newOption.textContent = this._agentT('agent_profile_new');
        picker.appendChild(newOption);
        this._agentSettingsSyncProfilePicker();
    }

    async _agentSettingsConfirmSwitch() {
        const p = document.createElement('p');
        p.textContent = this._agentT('agent_settings_unsaved_body');
        return await this._agentModal(this._agentT('agent_settings_unsaved_title'), [p], [
            { label: this._agentT('agent_settings_save_first'), value: 'save', kind: 'primary' },
            { label: this._agentT('agent_settings_discard'), value: 'discard', kind: 'danger' },
            { label: this._agentT('agent_settings_keep_editing'), value: 'cancel' },
        ]);
    }

    _agentSettingsApplyProfileSelection(id) {
        this._agentSettingsNewProfile = id === '__new__';
        if (this._agentState) this._agentState.activeProfileId = this._agentSettingsNewProfile ? null : id;
        if (!this._agentSettingsNewProfile) this._agentPersistSelection();
        this._agentRenderModels();
        this._agentLoadProfileForm();
        this._agentRefreshKeyState();
        this._agentUpdateStatus();
        this._agentSettingsSyncProfilePicker();
    }

    async _agentSettingsSelectProfile(id, picker) {
        const current = this._agentSettingsNewProfile ? '__new__'
            : ((this._agentState && this._agentState.activeProfileId) || '__new__');
        if (id === current) return true;
        this._agentSettingsCancelProbe();
        if (this._agentSettingsHasUnsavedChanges()) {
            const choice = await this._agentSettingsConfirmSwitch();
            if (choice === 'save') {
                const saved = this._agentSaveProfile();
                if (!saved || this._agentSettingsBusy) {
                    if (picker) picker.value = current;
                    return false;
                }
                // Provider saving cannot commit the separate MCP draft. Keep
                // the current profile selected until that draft is added or
                // cleared explicitly.
                if (this._agentSettingsHasUnsavedChanges()) {
                    if (picker) picker.value = current;
                    return false;
                }
            } else if (choice !== 'discard') {
                if (picker) picker.value = current;
                return false;
            }
        }
        this._agentSettingsApplyProfileSelection(id);
        return true;
    }

    _agentSettingsStartNewProfile() {
        const picker = document.getElementById('agentProfilePicker');
        if (picker) picker.value = '__new__';
        void this._agentSettingsSelectProfile('__new__', picker);
    }

    _agentProviderPresets() {
        // Quick provider presets bar (sourced from verified endpoints; uncertain
        // model limits default to 262144 / 65536).
        const DEFAULT_CTX = 262144;
        const DEFAULT_OUT = 65536;
        const list = [
            { label: 'DeepSeek', name: 'DeepSeek', keys: 'https://platform.deepseek.com/api_keys', url: 'https://api.deepseek.com/v1', protocol: 'openai', alias: 'deepseek 深度求索', models: [
                { id: 'deepseek-v4.1-flash', ctx: DEFAULT_CTX, out: DEFAULT_OUT },
                { id: 'deepseek-v4-flash', ctx: DEFAULT_CTX, out: DEFAULT_OUT },
                { id: 'deepseek-reasoner', ctx: 128000, out: 65536 },
            ] },
            { label: 'Anthropic Claude', name: 'Anthropic', keys: 'https://console.anthropic.com/settings/keys', url: 'https://api.anthropic.com', protocol: 'anthropic', alias: 'claude 克劳德', models: [
                { id: 'claude-sonnet-5-6', ctx: 200000, out: 64000, vision: true },
                { id: 'claude-opus-5-6', ctx: 200000, out: 64000, vision: true },
                { id: 'claude-haiku-5-5', ctx: 200000, out: 64000, vision: true },
            ] },
            { label: 'OpenAI', name: 'OpenAI', keys: 'https://platform.openai.com/api-keys', url: 'https://api.openai.com/v1', protocol: 'openai', alias: 'openai gpt', models: [
                { id: 'gpt-6.1-sol', ctx: DEFAULT_CTX, out: DEFAULT_OUT },
                { id: 'gpt-6-sol', ctx: DEFAULT_CTX, out: DEFAULT_OUT },
            ] },
            { label: 'Google Gemini', name: 'Google Gemini', keys: 'https://aistudio.google.com/apikey', url: 'https://generativelanguage.googleapis.com/v1beta/openai', protocol: 'openai', alias: 'gemini 谷歌', models: [
                { id: 'gemini-3.8-flash', ctx: 1048576, out: 65536 },
                { id: 'gemini-flash-latest', ctx: 1048576, out: 65536 },
            ] },
            { label: 'xAI Grok', name: 'xAI Grok', keys: 'https://console.x.ai', url: 'https://api.x.ai/v1', protocol: 'openai', alias: 'grok 马斯克', models: [
                { id: 'grok-4.7', ctx: DEFAULT_CTX, out: DEFAULT_OUT },
                { id: 'grok-4.6', ctx: DEFAULT_CTX, out: DEFAULT_OUT },
            ] },
            { label: 'OpenRouter', name: 'OpenRouter', keys: 'https://openrouter.ai/settings/keys', url: 'https://openrouter.ai/api/v1', protocol: 'openai', alias: 'openrouter 聚合', models: [
                { id: 'openai/gpt-6.1-sol', ctx: DEFAULT_CTX, out: DEFAULT_OUT },
                { id: 'anthropic/claude-sonnet-5-5', ctx: 200000, out: 64000 },
            ] },
            { label: 'OpenCode', name: 'OpenCode', keys: 'https://opencode.ai/auth', url: 'https://opencode.ai/inference/anthropic', protocol: 'anthropic', alias: 'opencode zen inference 聚合', models: [
                { id: 'claude-sonnet-4-6', ctx: 1000000, out: 64000, vision: true },
                { id: 'claude-opus-4-6', ctx: 1000000, out: 64000, vision: true },
                { id: 'deepseek-v4.1-flash', ctx: DEFAULT_CTX, out: DEFAULT_OUT },
            ] },
            { label: 'OpenCode Go', name: 'OpenCode Go', keys: 'https://opencode.ai/auth', url: 'https://opencode.ai/inference/go/anthropic', protocol: 'anthropic', alias: 'opencode go zen inference coding', models: [
                { id: 'deepseek-v4.1-flash', ctx: DEFAULT_CTX, out: DEFAULT_OUT },
                { id: 'glm-5.3-flash', ctx: DEFAULT_CTX, out: DEFAULT_OUT },
                { id: 'kimi-k3', ctx: DEFAULT_CTX, out: DEFAULT_OUT },
                { id: 'mimo-v2.6-pro', ctx: DEFAULT_CTX, out: DEFAULT_OUT },
            ] },
            { label: '智谱（bigmodel.cn）', name: '智谱', keys: 'https://open.bigmodel.cn/usercenter/apikeys', url: 'https://open.bigmodel.cn/api/paas/v4', protocol: 'openai', alias: 'zhipu 智谱 glm bigmodel', models: [
                { id: 'glm-5.3-flashx', ctx: DEFAULT_CTX, out: DEFAULT_OUT },
                { id: 'glm-5.3-flash', ctx: DEFAULT_CTX, out: DEFAULT_OUT },
            ] },
            { label: '智谱 Coding Plan', name: '智谱 Coding Plan', url: 'https://open.bigmodel.cn/api/coding/paas/v4', protocol: 'openai', alias: 'zhipu 智谱 coding glm', models: [
                { id: 'glm-5.3-flash', ctx: DEFAULT_CTX, out: DEFAULT_OUT },
                { id: 'glm-5.3-highspeed', ctx: DEFAULT_CTX, out: DEFAULT_OUT },
            ] },
            { label: 'z.ai（API）', name: 'z.ai', url: 'https://api.z.ai/api/paas/v4', protocol: 'openai', alias: 'zai 智谱国际 glm', models: [
                { id: 'glm-5.3-flashx', ctx: DEFAULT_CTX, out: DEFAULT_OUT },
                { id: 'glm-5.3-flash', ctx: DEFAULT_CTX, out: DEFAULT_OUT },
            ] },
            { label: 'z.ai（Coding Plan）', name: 'z.ai Coding Plan', url: 'https://api.z.ai/api/coding/paas/v4', protocol: 'openai', alias: 'zai 智谱国际 coding glm', models: [
                { id: 'glm-5.3-flash', ctx: DEFAULT_CTX, out: DEFAULT_OUT },
                { id: 'glm-5.3-highspeed', ctx: DEFAULT_CTX, out: DEFAULT_OUT },
            ] },
            { label: 'Kimi（Moonshot）', name: 'Kimi', keys: 'https://platform.moonshot.cn/console/api-keys', url: 'https://api.moonshot.cn/v1', protocol: 'openai', alias: 'kimi moonshot 月之暗面', models: [
                { id: 'kimi-k3', ctx: 262144, out: DEFAULT_OUT },
                { id: 'kimi-k2.7-code-highspeed', ctx: 262144, out: DEFAULT_OUT },
            ] },
            { label: 'Kimi Coding', name: 'Kimi Coding', url: 'https://api.kimi.com/coding/v1', protocol: 'openai', alias: 'kimi coding 月之暗面', models: [
                { id: 'kimi-for-coding', ctx: 262144, out: DEFAULT_OUT },
                { id: 'k3-256k', ctx: 262144, out: DEFAULT_OUT },
            ] },
            { label: 'MiniMax', name: 'MiniMax', url: 'https://api.minimax.cn/anthropic/v1', protocol: 'anthropic', alias: 'minimax 海螺', models: [
                { id: 'MiniMax-M3', ctx: DEFAULT_CTX, out: DEFAULT_OUT },
                { id: 'MiniMax-M2.7-highspeed', ctx: DEFAULT_CTX, out: DEFAULT_OUT },
            ] },
            { label: '阿里云百炼', name: '阿里云百炼', keys: 'https://bailian.console.aliyun.com', url: 'https://dashscope.aliyuncs.com/compatible-mode/v1', protocol: 'openai', alias: 'dashscope qwen 通义 阿里', models: [
                { id: 'qwen3.8-flash', ctx: DEFAULT_CTX, out: DEFAULT_OUT },
                { id: 'qwen3.7-plus', ctx: DEFAULT_CTX, out: DEFAULT_OUT },
            ] },
            { label: '阿里云百炼（Coding）', name: '阿里云百炼 Coding', url: 'https://coding.dashscope.aliyuncs.com/v1', protocol: 'openai', alias: 'dashscope qwen 通义 coding 阿里', models: [
                { id: 'qwen3.7-plus', ctx: DEFAULT_CTX, out: DEFAULT_OUT },
                { id: 'qwen3.6-plus', ctx: DEFAULT_CTX, out: DEFAULT_OUT },
            ] },
            { label: '腾讯云 TokenHub', name: '腾讯云 TokenHub', url: 'https://tokenhub.tencentmaas.com/v1', protocol: 'openai', alias: 'tencent 腾讯 混元 hunyuan', models: [
                { id: 'hy4-preview', ctx: DEFAULT_CTX, out: DEFAULT_OUT },
                { id: 'hy3', ctx: DEFAULT_CTX, out: DEFAULT_OUT },
            ] },
            { label: '腾讯云 Coding Plan', name: '腾讯云 Coding Plan', url: 'https://api.lkeap.cloud.tencent.com/coding/v3', protocol: 'openai', alias: 'tencent 腾讯 coding 混元', models: [
                { id: 'tc-code-latest', ctx: DEFAULT_CTX, out: DEFAULT_OUT },
                { id: 'hunyuan-turbos', ctx: DEFAULT_CTX, out: DEFAULT_OUT },
            ] },
            { label: '字节火山方舟', name: '火山方舟', url: 'https://ark.cn-beijing.volces.com/api/v3', protocol: 'openai', alias: 'volcengine 火山 豆包 doubao 字节', models: [
                { id: 'doubao-seed-1-6', ctx: 262144, out: DEFAULT_OUT },
                { id: 'deepseek-v3-1-terminus', ctx: 131072, out: DEFAULT_OUT },
            ] },
            { label: '字节火山方舟（Coding）', name: '火山方舟 Coding', url: 'https://ark.cn-beijing.volces.com/api/coding/v3', protocol: 'openai', alias: 'volcengine 火山 豆包 coding 字节', models: [
                { id: 'doubao-seed-code-1-6', ctx: 262144, out: DEFAULT_OUT },
                { id: 'klm-r-11b', ctx: DEFAULT_CTX, out: DEFAULT_OUT },
            ] },
            { label: '小米 MiMo', name: '小米 MiMo', url: 'https://api.xiaomimimo.com/v1', protocol: 'openai', alias: 'xiaomi mimo 小米', models: [
                { id: 'mimo-v2.6-pro', ctx: DEFAULT_CTX, out: DEFAULT_OUT },
                { id: 'mimo-v2.6-flash', ctx: DEFAULT_CTX, out: DEFAULT_OUT },
            ] },
            { label: '小米 MiMo（Token Plan）', name: '小米 MiMo Token', url: 'https://token-plan-cn.xiaomimimo.com/v1', protocol: 'openai', alias: 'xiaomi mimo 小米 token', models: [
                { id: 'mimo-v2.6-pro', ctx: DEFAULT_CTX, out: DEFAULT_OUT },
                { id: 'mimo-v2.6-flash', ctx: DEFAULT_CTX, out: DEFAULT_OUT },
            ] },
            { label: 'SiliconFlow 硅基流动', name: 'SiliconFlow', keys: 'https://cloud.siliconflow.cn/account/ak', url: 'https://api.siliconflow.cn/v1', protocol: 'openai', alias: 'siliconflow 硅基 聚合', models: [
                { id: 'zai-org/GLM-5.2', ctx: DEFAULT_CTX, out: DEFAULT_OUT },
                { id: 'deepseek-ai/DeepSeek-V4-Pro', ctx: DEFAULT_CTX, out: DEFAULT_OUT },
            ] },
            { label: '阶跃星辰 StepFun', name: 'StepFun', url: 'https://api.stepfun.com/v1', protocol: 'openai', alias: 'stepfun 阶跃', models: [
                { id: 'step-5-preview', ctx: DEFAULT_CTX, out: DEFAULT_OUT },
                { id: 'step-3.7-flash', ctx: DEFAULT_CTX, out: DEFAULT_OUT },
            ] },
            { label: 'Mistral', name: 'Mistral', keys: 'https://console.mistral.ai/api-keys', url: 'https://api.mistral.ai/v1', protocol: 'openai', alias: 'mistral 法国', models: [
                { id: 'mistral-large-latest', ctx: 131072, out: DEFAULT_OUT },
            ] },
            { label: 'Groq', name: 'Groq', keys: 'https://console.groq.com/keys', url: 'https://api.groq.com/openai/v1', protocol: 'openai', alias: 'groq llama', models: [
                { id: 'llama-3.3-70b-versatile', ctx: 131072, out: 32768 },
            ] },
            { label: 'Perplexity', name: 'Perplexity', url: 'https://api.perplexity.ai', protocol: 'openai', alias: 'perplexity 搜索', models: [
                { id: 'sonar-pro', ctx: 200000, out: DEFAULT_OUT },
            ] },
            { label: 'Together', name: 'Together', url: 'https://api.together.xyz/v1', protocol: 'openai', alias: 'together 聚合', models: [
                { id: 'meta-llama/Llama-4-Maverick-17B-128E-Instruct-FP8', ctx: DEFAULT_CTX, out: DEFAULT_OUT },
            ] },
            { label: 'Fireworks', name: 'Fireworks', url: 'https://api.fireworks.ai/inference/v1', protocol: 'openai', alias: 'fireworks 聚合', models: [
                { id: 'accounts/fireworks/models/kimi-k2-instruct', ctx: 131072, out: DEFAULT_OUT },
            ] },
            { label: '讯飞星火 SenseNova', name: 'SenseNova', url: 'https://token.sensenova.cn/v1', protocol: 'openai', alias: '讯飞 iflytek sensenova 星火', models: [
                { id: 'sensenova-6.8-flash-lite', ctx: DEFAULT_CTX, out: DEFAULT_OUT },
                { id: 'deepseek-v4-pro', ctx: DEFAULT_CTX, out: DEFAULT_OUT },
            ] },
            { label: '魔搭 ModelScope', name: 'ModelScope', url: 'https://api-inference.modelscope.cn/v1', protocol: 'openai', alias: 'modelscope 魔搭 阿里 免费', models: [
                { id: 'ZhipuAI/GLM-4.6', ctx: DEFAULT_CTX, out: DEFAULT_OUT },
                { id: 'Qwen/Qwen3-Coder-30B-A3B-Instruct', ctx: DEFAULT_CTX, out: DEFAULT_OUT },
            ] },
        ];
        return { DEFAULT_CTX, DEFAULT_OUT, list };
    }

    _agentRenderAgentSettingsInto(el) {
        if (!el) return;
        // Entering from the Settings page (agent panel never opened) must
        // still work: the form reads _agentState.activeProfileId and the
        // yolo/grants rows refresh harness state — ensure the runtime exists
        // first (idempotent; caught on a real device where the tab rendered
        // half the form and died on _agentState being undefined).
        this._agentEnsureInited();
        if (!this._agentState) this._agentState = { activeProfileId: null };
        const profiles = this._agentProfiles();
        if (this._agentSettingsNewProfile === undefined) {
            this._agentSettingsNewProfile = !profiles.length;
        }
        if (!this._agentSettingsNewProfile && profiles.length
            && !profiles.some((p) => p.id === this._agentState.activeProfileId)) {
            this._agentState.activeProfileId = profiles[0].id;
        }
        el.textContent = '';
        el.className = 'agent-settings';
        delete el.dataset.editor;
        const mountEditor = (kind, section, editor, list, save) => {
            const back = document.createElement('button');
            back.type = 'button';
            back.className = 'modal-btn osan-back';
            back.textContent = '← ' + this._agentT('osan_back_list');
            const heading = document.createElement('strong');
            const bar = document.createElement('div');
            bar.className = 'osan-editor-head';
            bar.append(back, heading);
            editor.prepend(bar);
            editor.hidden = true;
            const changeLevel = title => {
                editor.hidden = !title;
                for (const node of list) node.hidden = !!title;
                section.classList.toggle('osan-editing', !!title);
                if (title) {
                    el.dataset.editor = kind;
                    heading.textContent = this._agentT(title);
                } else delete el.dataset.editor;
                section.scrollIntoView?.({block: 'nearest'});
            };
            back.onclick = async () => {
                if (this._agentSettingsBusy) return;
                if (this._agentSettingsHasUnsavedChanges()) {
                    const choice = await this._agentSettingsConfirmSwitch();
                    if (choice === 'save') { await save(); return; }
                    if (choice !== 'discard') return;
                }
                editor.closeEditor();
            };
            return changeLevel;
        };

        const intro = document.createElement('div');
        intro.className = 'agent-settings-intro';
        const title = document.createElement('h3');
        title.textContent = this._agentT('agent_settings_title');
        intro.appendChild(title);
        const description = document.createElement('p');
        description.textContent = this._agentT('agent_settings_description');
        intro.appendChild(description);
        const status = document.createElement('div');
        status.id = 'agentSettingsStatus';
        status.className = 'agent-settings-status';
        status.setAttribute('role', 'status');
        intro.appendChild(status);
        el.appendChild(intro);

        // --- Tabbed Osan Settings Shell + Cross-Tab Search -------------------
        const TAB_DEFS = [
            { id: 'basic', labelKey: 'osan_settings_tab_basic' },
            { id: 'tools', labelKey: 'osan_settings_tab_tools' },
            { id: 'workspace', labelKey: 'osan_settings_tab_workspace' },
            { id: 'automation', labelKey: 'osan_settings_tab_automation' },
            { id: 'appearance', labelKey: 'osan_settings_tab_appearance' },
            { id: 'diagnostics', labelKey: 'osan_settings_tab_diagnostics' },
        ];
        const validTabIds = new Set(TAB_DEFS.map((t) => t.id));
        const readInitialTab = () => {
            if (this._agentSettingsActiveTab && validTabIds.has(this._agentSettingsActiveTab)) {
                return this._agentSettingsActiveTab;
            }
            try {
                const stored = sessionStorage.getItem('omt_agent_settings_tab');
                if (stored && validTabIds.has(stored)) return stored;
            } catch (_) { /* ignore */ }
            return 'basic';
        };
        let activeTabId = readInitialTab();
        this._agentSettingsActiveTab = activeTabId;

        const navWrap = document.createElement('div');
        navWrap.className = 'osan-settings-nav-wrap';

        const searchWrap = document.createElement('div');
        searchWrap.className = 'osan-settings-search-wrap';
        const searchInput = document.createElement('input');
        searchInput.type = 'search';
        searchInput.id = 'agentSettingsSearch';
        searchInput.className = 'agent-text-input osan-settings-search-input';
        searchInput.placeholder = this._agentT('osan_settings_search_placeholder');
        searchInput.setAttribute('aria-label', this._agentT('osan_settings_search_placeholder'));
        const searchClear = document.createElement('button');
        searchClear.type = 'button';
        searchClear.className = 'osan-settings-search-clear';
        searchClear.textContent = '×';
        searchClear.title = this._agentT('clear');
        searchClear.setAttribute('aria-label', this._agentT('clear'));
        searchClear.hidden = true;
        const searchMeta = document.createElement('div');
        searchMeta.id = 'agentSettingsSearchMeta';
        searchMeta.className = 'osan-settings-search-meta';
        searchMeta.setAttribute('role', 'status');
        searchMeta.hidden = true;
        searchWrap.append(searchInput, searchClear);

        const tabBar = document.createElement('div');
        tabBar.className = 'osan-settings-tabs';
        tabBar.setAttribute('role', 'tablist');
        tabBar.setAttribute('aria-label', this._agentT('agent_settings_title'));

        const panesHost = document.createElement('div');
        panesHost.className = 'osan-settings-panes';
        const tabButtons = new Map();
        const tabPanes = new Map();
        for (const def of TAB_DEFS) {
            const btn = document.createElement('button');
            btn.type = 'button';
            btn.className = 'osan-settings-tab-btn';
            btn.setAttribute('role', 'tab');
            btn.dataset.osanSettingsTab = def.id;
            btn.setAttribute('aria-controls', 'osan-settings-tab-' + def.id);
            btn.textContent = this._agentT(def.labelKey);
            tabBar.appendChild(btn);
            tabButtons.set(def.id, btn);

            const pane = document.createElement('div');
            pane.className = 'agent-settings-tab-pane';
            pane.id = 'osan-settings-tab-' + def.id;
            pane.dataset.osanTabPane = def.id;
            pane.setAttribute('role', 'tabpanel');
            panesHost.appendChild(pane);
            tabPanes.set(def.id, pane);
        }
        navWrap.append(searchWrap, searchMeta, tabBar);
        el.appendChild(navWrap);
        el.appendChild(panesHost);

        const paneBasic = tabPanes.get('basic');
        const paneTools = tabPanes.get('tools');
        const paneWorkspace = tabPanes.get('workspace');
        const paneAutomation = tabPanes.get('automation');
        const paneAppearance = tabPanes.get('appearance');
        const paneDiagnostics = tabPanes.get('diagnostics');

        const activateSettingsTab = (tabId, { focus = false } = {}) => {
            if (!validTabIds.has(tabId)) return;
            activeTabId = tabId;
            this._agentSettingsActiveTab = tabId;
            try { sessionStorage.setItem('omt_agent_settings_tab', tabId); } catch (_) { /* ignore */ }
            const harvesting = !!this._settingsHarvestMode;
            const searching = !harvesting && searchInput.value.trim().length > 0;
            for (const [id, btn] of tabButtons) {
                const selected = id === tabId;
                btn.classList.toggle('is-active', selected && !searching);
                btn.setAttribute('aria-selected', selected ? 'true' : 'false');
            }
            if (!searching) {
                for (const [id, pane] of tabPanes) {
                    pane.hidden = !harvesting && id !== tabId;
                    pane.querySelectorAll('.agent-settings-section').forEach((sec) => { sec.hidden = false; });
                }
            }
            if (focus) tabButtons.get(tabId)?.focus();
        };

        for (const [id, btn] of tabButtons) {
            btn.addEventListener('click', () => {
                if (searchInput.value.trim()) {
                    searchInput.value = '';
                    applySettingsSearch();
                }
                activateSettingsTab(id);
            });
        }

        const applySettingsSearch = () => {
            const q = searchInput.value.trim().toLowerCase();
            searchClear.hidden = !q;
            if (!q) {
                searchMeta.hidden = true;
                searchMeta.textContent = '';
                panesHost.querySelectorAll('.agent-tool-item-row.is-search-hit').forEach((r) => r.classList.remove('is-search-hit'));
                panesHost.querySelectorAll('.agent-tool-item-row').forEach((r) => { r.hidden = false; });
                panesHost.querySelectorAll('.agent-tool-group').forEach((d) => { d.hidden = false; });
                activateSettingsTab(activeTabId);
                return;
            }
            let matchedSections = 0;
            for (const [, btn] of tabButtons) btn.classList.remove('is-active');
            for (const [, pane] of tabPanes) {
                let paneHits = 0;
                const sections = pane.querySelectorAll(':scope > .agent-settings-section');
                for (const sec of sections) {
                    let secHit = (sec.textContent || '').toLowerCase().includes(q);
                    if (!secHit) {
                        for (const inp of sec.querySelectorAll('input, textarea, select')) {
                            if ((inp.placeholder || '').toLowerCase().includes(q)
                                || (inp.id || '').toLowerCase().includes(q)) {
                                secHit = true;
                                break;
                            }
                        }
                    }
                    // Narrow individual tool rows inside the tools section when searching.
                    if (sec.classList.contains('agent-tools-section')) {
                        let anyToolHit = false;
                        sec.querySelectorAll('.agent-tool-group').forEach((grp) => {
                            let grpHit = false;
                            grp.querySelectorAll('.agent-tool-item-row').forEach((row) => {
                                const rowHit = (row.textContent || '').toLowerCase().includes(q);
                                row.hidden = !rowHit;
                                row.classList.toggle('is-search-hit', rowHit);
                                if (rowHit) grpHit = true;
                            });
                            const headHit = (grp.querySelector('summary')?.textContent || '').toLowerCase().includes(q);
                            if (headHit && !grpHit) {
                                grp.querySelectorAll('.agent-tool-item-row').forEach((row) => { row.hidden = false; });
                                grpHit = true;
                            }
                            grp.hidden = !grpHit;
                            if (grpHit) { grp.open = true; anyToolHit = true; }
                        });
                        secHit = anyToolHit || secHit;
                    }
                    sec.hidden = !secHit;
                    if (secHit) { paneHits += 1; matchedSections += 1; }
                }
                pane.hidden = paneHits === 0;
            }
            searchMeta.hidden = false;
            searchMeta.textContent = matchedSections > 0
                ? this._agentT('osan_settings_search_matches', { count: matchedSections })
                : this._agentT('osan_settings_search_empty');
        };
        searchInput.addEventListener('input', applySettingsSearch);
        searchClear.addEventListener('click', () => {
            searchInput.value = '';
            applySettingsSearch();
            searchInput.focus();
        });

        const addRiskBadge = (headingEl, labelKey) => {
            if (!headingEl) return;
            const badge = document.createElement('span');
            badge.className = 'osan-risk-badge';
            badge.textContent = this._agentT(labelKey);
            headingEl.appendChild(badge);
        };

        // Master switch — experimental opt-in, applies immediately and is
        // deliberately NOT part of the unsaved-changes draft (the rest of the
        // form must stay reachable so the user can configure providers before
        // flipping the entry on).
        const switchSection = document.createElement('section');
        switchSection.className = 'agent-settings-section agent-enable-section';
        const switchRow = document.createElement('label');
        switchRow.className = 'st-toggle agent-enable-toggle';
        const switchBox = document.createElement('input');
        switchBox.type = 'checkbox';
        switchBox.id = 'agentEnableToggle';
        switchBox.checked = this._agentEnabled();
        switchBox.addEventListener('change', () => {
            this._setAgentEnabled(switchBox.checked);
        });
        switchRow.appendChild(switchBox);
        const switchText = document.createElement('span');
        switchText.textContent = this._agentT('agent_enable_label');
        switchRow.appendChild(switchText);
        switchSection.appendChild(switchRow);
        const switchHint = document.createElement('div');
        switchHint.className = 'agent-field-hint';
        switchHint.textContent = this._agentT('agent_enable_hint');
        switchSection.appendChild(switchHint);
        paneBasic.appendChild(switchSection);

        const profileSection = document.createElement('section');
        profileSection.className = 'agent-settings-section agent-provider-section';
        const profileHeader = document.createElement('div');
        profileHeader.className = 'agent-settings-section-header';
        const profileTitle = document.createElement('h4');
        profileTitle.textContent = this._agentT('agent_profiles');
        profileHeader.appendChild(profileTitle);
        const profileHint = document.createElement('p');
        profileHint.textContent = this._agentT('agent_profiles_hint');
        profileHeader.appendChild(profileHint);
        profileSection.appendChild(profileHeader);

        const cardsHost = document.createElement('div');
        cardsHost.id = 'agentProfileCards';
        cardsHost.className = 'osan-provider-cards';
        profileSection.appendChild(cardsHost);

        const pickerRow = document.createElement('div');
        pickerRow.className = 'agent-profile-picker-row';
        const pickerField = document.createElement('div');
        pickerField.className = 'agent-field agent-profile-picker-field';
        const pickerLabel = document.createElement('label');
        pickerLabel.className = 'agent-field-label';
        pickerLabel.setAttribute('for', 'agentProfilePicker');
        pickerLabel.textContent = this._agentT('agent_profile_selected');
        pickerField.appendChild(pickerLabel);
        const picker = document.createElement('select');
        picker.id = 'agentProfilePicker';
        picker.className = 'agent-select agent-settings-select omt-dd';
        picker.setAttribute('data-agent-settings-control', 'true');
        for (const profile of profiles) {
            const option = document.createElement('option');
            option.value = profile.id;
            option.textContent = profile.name || profile.id;
            picker.appendChild(option);
        }
        const newOption = document.createElement('option');
        newOption.value = '__new__';
        newOption.textContent = this._agentT('agent_profile_new');
        picker.appendChild(newOption);
        picker.addEventListener('change', () => {
            void this._agentSettingsSelectProfile(picker.value, picker);
        });
        pickerField.appendChild(picker);
        pickerRow.appendChild(pickerField);
        const newProfileBtn = document.createElement('button');
        newProfileBtn.type = 'button';
        newProfileBtn.className = 'modal-btn';
        newProfileBtn.setAttribute('data-agent-settings-control', 'true');
        newProfileBtn.textContent = this._agentT('agent_profile_new');
        newProfileBtn.addEventListener('click', () => this._agentSettingsStartNewProfile());
        pickerRow.appendChild(newProfileBtn);
        pickerRow.hidden = true;
        profileSection.appendChild(pickerRow);

        const form = document.createElement('div');
        form.className = 'agent-settings-form';

        const { DEFAULT_CTX, DEFAULT_OUT, list: OSAN_PRESETS } = this._agentProviderPresets();
        const presetWrap = document.createElement('details');
        const summary = document.createElement('summary');
        summary.textContent = this._agentT('osan_select_template');
        presetWrap.appendChild(summary);
        presetWrap.className = 'osan-preset-section';
        const presetHeader = document.createElement('div');
        presetHeader.className = 'osan-preset-head';
        const presetLbl = document.createElement('span');
        presetLbl.className = 'osan-preset-label';
        presetLbl.textContent = this._agentT('osan_preset_label');
        const presetSearch = document.createElement('input');
        presetSearch.type = 'search';
        presetSearch.id = 'agentPresetSearch';
        presetSearch.className = 'osan-preset-search';
        presetSearch.autocomplete = 'off';
        presetSearch.placeholder = this._agentT('osan_preset_search_placeholder');
        presetSearch.setAttribute('aria-label', this._agentT('osan_preset_search_placeholder'));
        presetHeader.append(presetLbl, presetSearch);
        presetWrap.appendChild(presetHeader);
        const presetChips = document.createElement('div');
        presetChips.className = 'osan-preset-bar';
        const applyPreset = (preset) => {
            this._agentSettingsCancelProbe();
            const nameEl = document.getElementById('agentProfileName');
            const urlEl = document.getElementById('agentProfileBaseUrl');
            const protoEl = document.getElementById('agentProfileProtocol');
            const keyEl = document.getElementById('agentProfileApiKey');
            let prevOrigin = '';
            let nextOrigin = '';
            try { if (urlEl && urlEl.value.trim()) prevOrigin = new URL(urlEl.value.trim()).origin; } catch (_) {}
            try { nextOrigin = new URL(preset.url).origin; } catch (_) {}
            // Clear typed API key when switching to a different origin so one
            // provider's credential can never be sent to another provider.
            if (keyEl && keyEl.value && (prevOrigin !== nextOrigin || (this._agentKeyBoundOrigin && this._agentKeyBoundOrigin !== nextOrigin))) {
                keyEl.value = '';
                this._agentKeyBoundOrigin = '';
            }
            if (nameEl) nameEl.value = preset.name;
            if (urlEl) urlEl.value = preset.url;
            if (protoEl) protoEl.value = preset.protocol;
            const schemeEl = document.getElementById('agentProfileScheme');
            if (schemeEl) schemeEl.value = '';
            const headersEl = document.getElementById('agentProfileExtraHeaders');
            if (headersEl) headersEl.value = '';
            const rows = document.getElementById('agentModelRows');
            if (rows) {
                rows.textContent = '';
                const modelList = Array.isArray(preset.models) ? preset.models : [];
                for (const m of modelList) {
                    this._agentAppendModelRow({
                        id: m.id,
                        display_name: m.id,
                        max_context: m.ctx || DEFAULT_CTX,
                        max_output: m.out || DEFAULT_OUT,
                        ...(typeof m.vision === 'boolean' ? { vision: m.vision } : {}),
                    });
                }
                if (modelList[0]) this._agentSettingsRefreshModelChoice(modelList[0].id);
            }
            this._agentResetModelCatalog();
            this._agentRenderProviderTarget();
            this._agentSettingsUpdateStatus(this._agentT('agent_settings_unsaved'), 'dirty');
        };
        form.applyPreset = (name) => {
            const preset = OSAN_PRESETS.find((p) => p.name === name);
            if (!preset) return false;
            applyPreset(preset);
            summary.textContent = preset.label;
            presetWrap.open = false;
            return true;
        };
        const renderPresetChips = () => {
            const q = presetSearch.value.trim().toLowerCase();
            presetChips.textContent = '';
            const filtered = q
                ? OSAN_PRESETS.filter((p) => {
                    const hay = [p.label, p.name, p.alias || '', p.url, ...(p.models || []).map((m) => m.id)]
                        .join(' ').toLowerCase();
                    return hay.includes(q);
                })
                : OSAN_PRESETS;
            if (!filtered.length) {
                const empty = document.createElement('span');
                empty.className = 'osan-preset-empty';
                empty.textContent = this._agentT('osan_preset_no_match');
                presetChips.appendChild(empty);
                return;
            }
            for (const preset of filtered) {
                const chip = document.createElement('button');
                chip.type = 'button';
                chip.className = 'osan-preset-chip';
                chip.setAttribute('data-agent-settings-control', 'true');
                chip.textContent = preset.label;
                chip.title = `${preset.url} · ${(preset.models || []).map((m) => m.id).join(', ')}`;
                chip.addEventListener('click', () => {
                    form.applyPreset(preset.name);
                    document.getElementById('agentProfileApiKey')?.focus();
                });
                presetChips.appendChild(chip);
            }
            const custom = document.createElement('button');
            custom.type = 'button';
            custom.className = 'osan-preset-chip is-custom';
            custom.setAttribute('data-agent-settings-control', 'true');
            custom.textContent = this._agentT('osan_preset_custom');
            custom.addEventListener('click', () => {
                summary.textContent = this._agentT('osan_preset_custom');
                presetWrap.open = false;
                advanced.open = true;
                document.getElementById('agentProfileBaseUrl')?.focus();
            });
            presetChips.appendChild(custom);
        };
        // What a preset fills in and few people need to touch. Everything
        // appended here still sits in the same form.
        const advanced = document.createElement('details');
        advanced.id = 'agentProfileAdvanced';
        advanced.className = 'agent-provider-advanced';
        const advancedSummary = document.createElement('summary');
        advancedSummary.textContent = this._agentT('agent_provider_advanced');
        advanced.appendChild(advancedSummary);
        presetSearch.addEventListener('input', renderPresetChips);
        renderPresetChips();
        presetWrap.appendChild(presetChips);
        form.appendChild(presetWrap);
        const addField = (id, key, options = {}) => {
            const field = document.createElement('div');
            field.className = 'agent-field';
            const label = document.createElement('label');
            label.className = 'agent-field-label';
            label.setAttribute('for', id);
            label.textContent = this._agentT(key);
            field.appendChild(label);
            const input = document.createElement(options.multiline ? 'textarea' : 'input');
            input.id = id;
            input.className = 'agent-text-input';
            input.setAttribute('data-agent-settings-control', 'true');
            if (!options.multiline) input.type = options.type || 'text';
            if (options.placeholder) input.placeholder = this._agentT(options.placeholder, options.vars);
            if (options.autocomplete) input.autocomplete = options.autocomplete;
            if (options.spellcheck !== undefined) input.spellcheck = options.spellcheck;
            if (options.inputMode) input.inputMode = options.inputMode;
            if (options.rows) input.rows = options.rows;
            field.appendChild(input);
            if (options.hint) {
                const hint = document.createElement('div');
                hint.className = 'agent-field-hint';
                hint.textContent = this._agentT(options.hint, options.vars);
                field.appendChild(hint);
            }
            advanced.appendChild(field);
            return input;
        };
        addField('agentProfileName', 'agent_profile_name', {
            placeholder: 'agent_profile_name_placeholder',
            hint: 'agent_profile_name_hint',
        });
        const baseUrlInput = addField('agentProfileBaseUrl', 'agent_profile_base_url', {
            type: 'url',
            placeholder: 'agent_profile_base_url_placeholder',
            hint: 'agent_profile_base_url_hint',
            spellcheck: false,
        });
        baseUrlInput.addEventListener('input', () => {
            this._agentRenderProviderTarget();
            const keyEl = document.getElementById('agentProfileApiKey');
            if (!keyEl || !keyEl.value || !this._agentKeyBoundOrigin) return;
            try {
                const nextOrigin = new URL(baseUrlInput.value.trim()).origin;
                if (nextOrigin !== this._agentKeyBoundOrigin) {
                    keyEl.value = '';
                    this._agentKeyBoundOrigin = '';
                }
            } catch (_) {
                // While the user is still typing a URL, keep checking once valid.
            }
        });

        const protoField = document.createElement('div');
        protoField.className = 'agent-field';
        const protoLabel = document.createElement('label');
        protoLabel.className = 'agent-field-label';
        protoLabel.setAttribute('for', 'agentProfileProtocol');
        protoLabel.textContent = this._agentT('agent_profile_protocol');
        protoField.appendChild(protoLabel);
        const protoSelect = document.createElement('select');
        protoSelect.id = 'agentProfileProtocol';
        protoSelect.className = 'agent-select agent-settings-select omt-dd';
        protoSelect.setAttribute('data-agent-settings-control', 'true');
        for (const [value, labelKey] of [
            ['openai', 'agent_profile_protocol_openai'],
            ['anthropic', 'agent_profile_protocol_anthropic'],
        ]) {
            const opt = document.createElement('option');
            opt.value = value;
            opt.textContent = this._agentT(labelKey);
            protoSelect.appendChild(opt);
        }
        protoField.appendChild(protoSelect);
        const protoHint = document.createElement('div');
        protoHint.className = 'agent-field-hint';
        protoHint.textContent = this._agentT('agent_profile_protocol_hint');
        protoField.appendChild(protoHint);
        advanced.appendChild(protoField);

        const modelsField = document.createElement('div');
        modelsField.className = 'agent-field agent-models-field';
        const modelsLabel = document.createElement('div');
        modelsLabel.className = 'agent-field-label';
        modelsLabel.textContent = this._agentT('agent_profile_models');
        modelsField.appendChild(modelsLabel);
        const modelsHint = document.createElement('div');
        modelsHint.className = 'agent-field-hint';
        modelsHint.textContent = this._agentT('agent_profile_models_hint');
        modelsField.appendChild(modelsHint);
        const modelsWrap = document.createElement('div');
        modelsWrap.className = 'agent-model-table agent-model-cards';
        const modelsBody = document.createElement('div');
        modelsBody.id = 'agentModelRows';
        modelsWrap.appendChild(modelsBody);
        const addModelBtn = document.createElement('button');
        addModelBtn.type = 'button';
        addModelBtn.className = 'modal-btn';
        addModelBtn.id = 'agentModelAdd';
        addModelBtn.setAttribute('data-agent-settings-control', 'true');
        addModelBtn.textContent = '+ ' + this._agentT('agent_model_add');
        addModelBtn.addEventListener('click', () => {
            this._agentAppendModelRow();
            this._agentSettingsCancelProbe();
        });
        modelsWrap.appendChild(addModelBtn);
        modelsField.appendChild(modelsWrap);
        advanced.appendChild(modelsField);

        const modelField = document.createElement('div');
        modelField.className = 'agent-field';
        const modelLabel = document.createElement('label');
        modelLabel.className = 'agent-field-label';
        modelLabel.setAttribute('for', 'agentProfileModel');
        modelLabel.textContent = this._agentT('agent_profile_default_model');
        modelField.appendChild(modelLabel);
        const modelSelect = document.createElement('select');
        modelSelect.id = 'agentProfileModel';
        modelSelect.className = 'agent-select agent-settings-select omt-dd';
        modelSelect.setAttribute('data-agent-settings-control', 'true');
        modelField.appendChild(modelSelect);
        const modelHint = document.createElement('div');
        modelHint.className = 'agent-field-hint';
        modelHint.textContent = this._agentT('agent_profile_default_model_hint');
        modelField.appendChild(modelHint);
        const fetchRow = document.createElement('div');
        fetchRow.className = 'agent-model-fetch-row';
        const fetchBtn = document.createElement('button');
        fetchBtn.type = 'button';
        fetchBtn.id = 'agentModelFetch';
        fetchBtn.className = 'modal-btn';
        fetchBtn.setAttribute('data-agent-settings-control', 'true');
        fetchBtn.textContent = this._agentT('agent_model_fetch');
        fetchBtn.addEventListener('click', () => { void this._agentFetchModels(); });
        fetchRow.appendChild(fetchBtn);
        modelField.appendChild(fetchRow);
        const catalog = document.createElement('div');
        catalog.id = 'agentModelCatalog';
        catalog.className = 'agent-model-catalog';
        catalog.hidden = true;
        modelField.appendChild(catalog);

        const keyField = document.createElement('div');
        keyField.className = 'agent-field agent-secret-field';
        const keyLabel = document.createElement('label');
        keyLabel.className = 'agent-field-label';
        keyLabel.setAttribute('for', 'agentProfileApiKey');
        keyLabel.textContent = this._agentT('agent_profile_api_key');
        keyField.appendChild(keyLabel);
        const keyRow = document.createElement('div');
        keyRow.className = 'agent-input-action-row';
        const keyInput = document.createElement('input');
        keyInput.type = 'password';
        keyInput.id = 'agentProfileApiKey';
        keyInput.className = 'agent-text-input';
        keyInput.autocomplete = 'off';
        keyInput.setAttribute('data-agent-settings-control', 'true');
        keyInput.placeholder = this._agentT('agent_profile_api_key_placeholder');
        keyInput.addEventListener('input', () => {
            const urlEl = document.getElementById('agentProfileBaseUrl');
            try {
                this._agentKeyBoundOrigin = urlEl && urlEl.value.trim() ? new URL(urlEl.value.trim()).origin : '';
            } catch (_) {
                this._agentKeyBoundOrigin = '';
            }
        });
        keyRow.appendChild(keyInput);
        const keyToggle = document.createElement('button');
        keyToggle.type = 'button';
        keyToggle.className = 'agent-inline-action';
        keyToggle.setAttribute('data-agent-settings-control', 'true');
        keyToggle.setAttribute('aria-controls', keyInput.id);
        keyToggle.textContent = this._agentT('agent_profile_api_key_show');
        keyToggle.addEventListener('click', () => {
            const visible = keyInput.type === 'text';
            keyInput.type = visible ? 'password' : 'text';
            keyToggle.textContent = this._agentT(visible
                ? 'agent_profile_api_key_show' : 'agent_profile_api_key_hide');
        });
        keyRow.appendChild(keyToggle);
        keyField.appendChild(keyRow);
        const keyHint = document.createElement('div');
        keyHint.className = 'agent-field-hint';
        keyHint.textContent = this._agentT('agent_profile_api_key_hint');
        keyField.appendChild(keyHint);
        const keyState = document.createElement('div');
        keyState.id = 'agentKeyState';
        keyState.className = 'agent-caps';
        keyState.setAttribute('role', 'status');
        keyField.appendChild(keyState);
        const keyLink = document.createElement('a');
        keyLink.id = 'agentKeyLink';
        keyLink.className = 'agent-key-link';
        keyLink.target = '_blank';
        keyLink.rel = 'noopener noreferrer';
        keyLink.textContent = this._agentT('agent_key_get') + ' ↗';
        keyLink.hidden = true;
        keyField.appendChild(keyLink);
        if (!this._agentCanUseNativeProvider()) {
            keyHint.textContent = this._agentT('agent_key_browser_hint');
            const keep = document.createElement('label');
            keep.className = 'agent-key-keep';
            const keepBox = document.createElement('input');
            keepBox.type = 'checkbox';
            keepBox.id = 'agentKeyKeepTab';
            const keepText = document.createElement('span');
            keepText.textContent = this._agentT('agent_key_keep_tab');
            keep.appendChild(keepBox);
            keep.appendChild(keepText);
            keyField.appendChild(keep);
        }
        const target = document.createElement('div');
        target.id = 'agentProviderTarget';
        target.className = 'agent-field-hint';
        keyField.appendChild(target);
        form.appendChild(keyField);
        form.appendChild(modelField);
        form.appendChild(advanced);

        const schemeField = document.createElement('div');
        schemeField.className = 'agent-field';
        const schemeLabel = document.createElement('label');
        schemeLabel.className = 'agent-field-label';
        schemeLabel.setAttribute('for', 'agentProfileScheme');
        schemeLabel.textContent = this._agentT('agent_profile_scheme');
        schemeField.appendChild(schemeLabel);
        const schemeSelect = document.createElement('select');
        schemeSelect.id = 'agentProfileScheme';
        schemeSelect.className = 'agent-select agent-settings-select omt-dd';
        schemeSelect.setAttribute('data-agent-settings-control', 'true');
        for (const [value, labelKey] of [
            ['', 'agent_profile_scheme_auto'],
            ['bearer', 'agent_profile_scheme_bearer'],
            ['x-api-key', 'agent_profile_scheme_x_api_key'],
        ]) {
            const opt = document.createElement('option');
            opt.value = value;
            opt.textContent = this._agentT(labelKey);
            schemeSelect.appendChild(opt);
        }
        schemeField.appendChild(schemeSelect);
        const schemeHint = document.createElement('div');
        schemeHint.className = 'agent-field-hint';
        schemeHint.textContent = this._agentT('agent_profile_scheme_hint');
        schemeField.appendChild(schemeHint);
        advanced.appendChild(schemeField);

        addField('agentProfileExtraHeaders', 'agent_profile_extra_headers', {
            multiline: true,
            rows: 3,
            placeholder: 'agent_profile_extra_headers_placeholder',
            hint: 'agent_profile_extra_headers_hint',
            vars: { template: '{{session_id}}' },
            spellcheck: false,
        });

        const cacheField = document.createElement('div');
        cacheField.className = 'agent-field';
        const cacheLabel = document.createElement('label');
        cacheLabel.className = 'agent-enable-toggle';
        const cacheBox = document.createElement('input');
        cacheBox.type = 'checkbox';
        cacheBox.id = 'agentProfilePromptCache';
        cacheBox.checked = true;
        cacheBox.setAttribute('data-agent-settings-control', 'true');
        const cacheText = document.createElement('span');
        cacheText.textContent = this._agentT('agent_profile_prompt_cache');
        cacheLabel.append(cacheBox, cacheText);
        cacheField.appendChild(cacheLabel);
        const cacheHint = document.createElement('div');
        cacheHint.className = 'agent-field-hint';
        cacheHint.textContent = this._agentT('agent_profile_prompt_cache_hint');
        cacheField.appendChild(cacheHint);
        advanced.appendChild(cacheField);

        const actions = document.createElement('div');
        actions.className = 'agent-settings-actions';
        const saveBtn = document.createElement('button');
        saveBtn.type = 'button';
        saveBtn.className = 'modal-btn primary';
        saveBtn.setAttribute('data-agent-settings-control', 'true');
        saveBtn.textContent = this._agentT('agent_profile_save');
        saveBtn.addEventListener('click', () => this._agentSaveProfile());
        actions.appendChild(saveBtn);
        const testBtn = document.createElement('button');
        testBtn.type = 'button';
        testBtn.id = 'agentProfileTestBtn';
        testBtn.className = 'modal-btn';
        testBtn.setAttribute('data-agent-settings-control', 'true');
        testBtn.textContent = this._agentT('osan_test_connection');
        testBtn.addEventListener('click', () => { void this._agentTestProfileConnection(); });
        actions.appendChild(testBtn);
        const delBtn = document.createElement('button');
        delBtn.type = 'button';
        delBtn.className = 'modal-btn danger';
        delBtn.setAttribute('data-agent-settings-control', 'true');
        delBtn.id = 'agentProfileDelete';
        delBtn.textContent = this._agentT('agent_profile_delete');
        delBtn.addEventListener('click', () => { void this._agentDeleteProfile(); });
        actions.appendChild(delBtn);
        const clearKeyBtn = document.createElement('button');
        clearKeyBtn.type = 'button';
        clearKeyBtn.className = 'modal-btn';
        clearKeyBtn.setAttribute('data-agent-settings-control', 'true');
        clearKeyBtn.id = 'agentProfileKeyClear';
        clearKeyBtn.textContent = this._agentT('agent_profile_key_clear');
        clearKeyBtn.addEventListener('click', () => { void this._agentClearProviderSecret(); });
        actions.appendChild(clearKeyBtn);
        form.appendChild(actions);
        const testResult = document.createElement('div');
        testResult.id = 'agentProfileTestResult';
        testResult.className = 'agent-test-result';
        testResult.setAttribute('role', 'status');
        testResult.hidden = true;
        form.appendChild(testResult);
        const providerLevel = mountEditor('provider', profileSection, form,
            [profileHeader, cardsHost], () => this._agentSaveProfile());
        picker.openEditor = id => {
            if (this._agentSettingsBusy) return;
            const fresh = id === '__new__';
            this._agentSettingsNewProfile = fresh;
            picker.dataset.editId = id;
            presetWrap.hidden = !fresh;
            presetWrap.open = fresh;
            advanced.open = false;
            summary.textContent = this._agentT('osan_select_template');
            presetSearch.value = '';
            presetSearch.dispatchEvent(new window.Event('input'));
            providerLevel(fresh ? 'agent_profile_new' : 'osan_edit_provider');
            this._agentLoadProfileForm();
            void this._agentRefreshKeyState();
        };
        form.closeEditor = () => {
            if (form.hidden) return;
            delete picker.dataset.editId;
            this._agentSettingsNewProfile = !this._agentProfiles().length;
            providerLevel(null);
            this._agentLoadProfileForm();
        };
        profileSection.appendChild(form);
        paneBasic.appendChild(profileSection);
        this._agentLoadProfileForm();
        this._agentSettingsRenderProfileCards(profiles);
        this._agentRefreshKeyState();
        // Came here from the setup card with a provider already picked.
        const pending = this._agentPendingPreset;
        if (pending && !this._settingsHarvestMode) {
            this._agentPendingPreset = null;
            picker.value = '__new__';
            picker.openEditor('__new__');
            if (!form.applyPreset(pending)) presetWrap.open = true;
        }

        // yolo mode (§8.0) — double-confirm on enable, instant off. The
        // toggle lives in the settings page now, so it must read/write the
        // persisted flag directly (a harness only exists once a chat is
        // activated); an active harness is synced best-effort.
        const yoloSection = document.createElement('section');
        yoloSection.className = 'agent-settings-section agent-permission-section osan-danger-section';
        const yoloTitle = document.createElement('h4');
        yoloTitle.textContent = this._agentT('agent_yolo_title');
        addRiskBadge(yoloTitle, 'osan_risk_high_auto_approve');
        yoloSection.appendChild(yoloTitle);
        const yoloDescription = document.createElement('p');
        yoloDescription.className = 'agent-settings-section-description';
        yoloDescription.textContent = this._agentT('agent_yolo_desc');
        yoloSection.appendChild(yoloDescription);
        const yoloLabel = document.createElement('label');
        yoloLabel.className = 'agent-yolo-row';
        const yoloCheck = document.createElement('input');
        yoloCheck.type = 'checkbox';
        yoloCheck.id = 'agentYoloCheck';
        yoloCheck.setAttribute('data-agent-settings-control', 'true');
        const permMods = window.__omtAgentPerm;
        yoloCheck.checked = !!(permMods && permMods.loadYolo && permMods.loadYolo(localStorage));
        yoloCheck.addEventListener('change', async () => {
            const perm = window.__omtAgentPerm;
            if (!perm || !perm.saveYolo) { yoloCheck.checked = false; return; }
            yoloCheck.disabled = true;
            if (yoloCheck.checked) {
                const okYolo = await this._agentModal(
                    this._agentT('agent_yolo_confirm_title'),
                    [Object.assign(document.createElement('p'), {
                        textContent: this._agentT('agent_yolo_confirm_body'),
                    })],
                    [
                        { label: this._agentT('agent_yolo_confirm_yes'), value: true, kind: 'danger' },
                        { label: this._agentT('agent_yolo_confirm_no'), value: false, kind: 'primary' },
                    ],
                );
                if (!okYolo) {
                    yoloCheck.checked = false;
                    yoloCheck.disabled = false;
                    return;
                }
            }
            perm.saveYolo(localStorage, yoloCheck.checked);
            this._agentSyncYolo(yoloCheck.checked);
            yoloCheck.disabled = false;
            this._agentSettingsUpdateStatus(this._agentT('agent_settings_saved'), 'success');
            this._agentUpdateStatus();
        });
        yoloLabel.appendChild(yoloCheck);
        const yoloText = document.createElement('span');
        yoloText.textContent = this._agentT('agent_yolo_label');
        yoloLabel.appendChild(yoloText);
        yoloSection.appendChild(yoloLabel);
        paneBasic.appendChild(yoloSection);

        this._agentRenderBehaviorSection(paneAutomation);
        this._agentRenderToolsSection(paneTools);
        this._agentRenderMemorySection(paneAutomation);

        // Schedules shortcut card inside Automation tab (actual schedules live
        // in the sidebar Schedules tab so session history stays uncluttered).
        const schedCard = document.createElement('section');
        schedCard.className = 'agent-settings-section agent-schedule-link-section';
        const schedTitle = document.createElement('h4');
        schedTitle.textContent = this._agentT('agent_schedule_title');
        schedCard.appendChild(schedTitle);
        const schedDesc = document.createElement('p');
        schedDesc.className = 'agent-settings-section-description';
        schedDesc.textContent = this._agentT('osan_settings_schedules_card_desc');
        schedCard.appendChild(schedDesc);
        const schedActions = document.createElement('div');
        schedActions.className = 'agent-settings-actions';
        const openSchedBtn = document.createElement('button');
        openSchedBtn.type = 'button';
        openSchedBtn.className = 'modal-btn';
        openSchedBtn.textContent = this._agentT('osan_settings_open_schedules');
        openSchedBtn.addEventListener('click', () => {
            if (this._settingsActive) this.toggleSettings(true);
            this.switchAgentView?.(true);
            this._agentSwitchSidebarTab?.('schedules');
        });
        schedActions.appendChild(openSchedBtn);
        schedCard.appendChild(schedActions);
        paneAutomation.appendChild(schedCard);

        // workspace grants (P2): desktop shells expose list + add + remove,
        // while mobile shells expose only their built-in app-private grant.
        // Custom grants and removal are not supported on mobile.
        const caps = this._agentCaps();
        const mobileShell = !!(this._shellInfo && this._shellInfo.mobile_shell === true);
        const wsSection = document.createElement('section');
        wsSection.className = 'agent-settings-section osan-danger-section';
        const wsTitle = document.createElement('h4');
        wsTitle.textContent = this._agentT('agent_ws_title');
        addRiskBadge(wsTitle, 'osan_risk_high_fs_access');
        wsSection.appendChild(wsTitle);
        const wsDescription = document.createElement('p');
        wsDescription.className = 'agent-settings-section-description';
        wsDescription.textContent = this._agentT('agent_ws_desc');
        wsSection.appendChild(wsDescription);
        if (mobileShell && caps.fs) {
            const builtinDescription = document.createElement('p');
            builtinDescription.className = 'agent-settings-section-description';
            builtinDescription.textContent = this._agentT('agent_ws_mobile_builtin_desc');
            wsSection.appendChild(builtinDescription);
        }
        const wsBox = document.createElement('div');
        wsBox.id = 'agentWsBox';
        wsBox.className = 'agent-caps agent-settings-list';
        wsBox.setAttribute('role', 'status');
        wsSection.appendChild(wsBox);
        const wsStatus = document.createElement('div');
        wsStatus.id = 'agentWsStatus';
        wsStatus.className = 'agent-settings-status';
        wsStatus.setAttribute('role', 'status');
        wsSection.appendChild(wsStatus);
        if (caps.fs && !mobileShell) {
            const wsRow = document.createElement('div');
            wsRow.className = 'agent-settings-actions';
            const wsAddBtn = document.createElement('button');
            wsAddBtn.type = 'button';
            wsAddBtn.className = 'modal-btn primary';
            wsAddBtn.id = 'agentWsAdd';
            wsAddBtn.setAttribute('data-agent-settings-control', 'true');
            wsAddBtn.textContent = this._agentT('agent_ws_add');
            wsAddBtn.addEventListener('click', () => { void this._agentAddGrant(); });
            wsRow.appendChild(wsAddBtn);
            wsSection.appendChild(wsRow);
        }
        paneWorkspace.appendChild(wsSection);
        void this._agentRenderGrants();

        // MCP servers (P4): registry entries the NATIVE side confirms before
        // storing (agent-mcp-server sensitive-confirm kind).
        const mcpSection = document.createElement('section');
        mcpSection.className = 'agent-settings-section';
        const mcpTitle = document.createElement('h4');
        mcpTitle.textContent = this._agentT('agent_mcp_title');
        mcpSection.appendChild(mcpTitle);
        const mcpDescription = document.createElement('p');
        mcpDescription.className = 'agent-settings-section-description';
        mcpDescription.textContent = this._agentT('agent_mcp_desc');
        mcpSection.appendChild(mcpDescription);
        const mcpBox = document.createElement('div');
        mcpBox.id = 'agentMcpBox';
        mcpBox.className = 'agent-caps agent-settings-list';
        mcpBox.setAttribute('role', 'status');
        mcpSection.appendChild(mcpBox);
        const mcpForm = document.createElement('div');
        mcpForm.className = 'agent-settings-form agent-mcp-form';
        const createServer = document.createElement('button');
        createServer.type = 'button';
        createServer.className = 'modal-btn osan-add-server';
        createServer.textContent = '＋ ' + this._agentT('agent_mcp_add');
        if (caps.mcp) mcpSection.appendChild(createServer);
        const addMcpField = (id, labelKey, options = {}) => {
            const field = document.createElement('div');
            field.className = 'agent-field';
            const label = document.createElement('label');
            label.className = 'agent-field-label';
            label.setAttribute('for', id);
            label.textContent = this._agentT(labelKey);
            field.appendChild(label);
            const input = document.createElement(options.multiline ? 'textarea' : 'input');
            input.id = id;
            input.className = 'agent-text-input';
            input.setAttribute('data-agent-settings-control', 'true');
            if (!options.multiline) input.type = 'text';
            if (options.placeholder) input.placeholder = this._agentT(options.placeholder);
            if (options.spellcheck !== undefined) input.spellcheck = options.spellcheck;
            if (options.rows) input.rows = options.rows;
            field.appendChild(input);
            if (options.hint) {
                const hint = document.createElement('div');
                hint.className = 'agent-field-hint';
                hint.textContent = this._agentT(options.hint);
                field.appendChild(hint);
            }
            mcpForm.appendChild(field);
        };
        addMcpField('agentMcpName', 'agent_mcp_name', {
            placeholder: 'agent_mcp_name_placeholder',
        });
        addMcpField('agentMcpCommand', 'agent_mcp_command', {
            placeholder: 'agent_mcp_command_placeholder',
            hint: 'agent_mcp_command_hint',
            spellcheck: false,
        });
        addMcpField('agentMcpArgs', 'agent_mcp_args', {
            placeholder: 'agent_mcp_args_placeholder',
            hint: 'osan_mcp_json_args',
            spellcheck: false,
        });
        addMcpField('agentMcpEnv', 'agent_mcp_env', {
            multiline: true,
            rows: 3,
            placeholder: 'agent_mcp_env_placeholder',
            hint: 'agent_mcp_env_hint',
            spellcheck: false,
        });
        const mcpStatus = document.createElement('div');
        mcpStatus.id = 'agentMcpStatus';
        mcpStatus.className = 'agent-settings-status';
        mcpStatus.setAttribute('role', 'status');
        mcpSection.appendChild(mcpStatus);
        const mcpRow = document.createElement('div');
        mcpRow.className = 'agent-settings-actions';
        const mcpAddBtn = document.createElement('button');
        mcpAddBtn.type = 'button';
        mcpAddBtn.className = 'modal-btn primary';
        mcpAddBtn.setAttribute('data-agent-settings-control', 'true');
        mcpAddBtn.textContent = this._agentT('agent_mcp_add');
        mcpAddBtn.addEventListener('click', () => { void this._agentAddMcpServer(); });
        mcpRow.appendChild(mcpAddBtn);
        mcpForm.appendChild(mcpRow);
        const mcpLevel = mountEditor('mcp', mcpSection, mcpForm,
            [mcpTitle, mcpDescription, mcpBox, createServer], () => this._agentAddMcpServer());
        const fillServer = server => {
            const name = mcpForm.querySelector('#agentMcpName');
            name.value = server?.name || '';
            name.readOnly = !!server;
            mcpForm.querySelector('#agentMcpCommand').value = server?.command || '';
            mcpForm.querySelector('#agentMcpArgs').value = server ? JSON.stringify(server.args || []) : '';
            mcpForm.querySelector('#agentMcpEnv').value = server ? JSON.stringify(server.env || {}, null, 2) : '';
            mcpForm.cwd = server?.cwd;
            this._agentSettingsMarkClean('mcp');
        };
        mcpBox.openEditor = server => {
            if (this._agentSettingsBusy) return;
            mcpStatus.textContent = '';
            fillServer(server);
            mcpAddBtn.textContent = this._agentT(server ? 'save' : 'agent_mcp_add');
            mcpLevel(server ? 'osan_edit_mcp' : 'agent_mcp_add');
        };
        createServer.onclick = () => mcpBox.openEditor(null);
        mcpForm.closeEditor = () => { fillServer(null); mcpLevel(null); };
        mcpSection.appendChild(mcpForm);
        paneTools.appendChild(mcpSection);
        void this._agentRenderMcpServers();

        // Plugins (P3 §10.3): enable/disable per name; source viewing before
        // trusting. Enablement takes effect on the NEXT chat activation.
        const pluginSection = document.createElement('section');
        pluginSection.className = 'agent-settings-section';
        const pluginTitle = document.createElement('h4');
        pluginTitle.textContent = this._agentT('agent_plugins_title');
        pluginSection.appendChild(pluginTitle);
        const pluginBox = document.createElement('div');
        pluginBox.id = 'agentPluginBox';
        pluginBox.className = 'agent-caps agent-settings-list';
        pluginSection.appendChild(pluginBox);
        paneTools.appendChild(pluginSection);
        void this._agentRenderPlugins(pluginBox);

        // --- Appearance & Interaction Tab ------------------------------------
        const appearSection = document.createElement('section');
        appearSection.className = 'agent-settings-section';
        const appearTitle = document.createElement('h4');
        appearTitle.textContent = this._agentT('osan_settings_appearance_title');
        appearSection.appendChild(appearTitle);
        const appearDesc = document.createElement('p');
        appearDesc.className = 'agent-settings-section-description';
        appearDesc.textContent = this._agentT('osan_settings_appearance_desc');
        appearSection.appendChild(appearDesc);

        const placeField = document.createElement('div');
        placeField.className = 'agent-field';
        const placeLabel = document.createElement('label');
        placeLabel.className = 'agent-field-label';
        placeLabel.setAttribute('for', 'agentDefaultPlacement');
        placeLabel.textContent = this._agentT('osan_settings_default_placement');
        const placeSelect = document.createElement('select');
        placeSelect.id = 'agentDefaultPlacement';
        placeSelect.className = 'agent-select agent-settings-select omt-dd';
        for (const [val, key] of [
            ['window', 'agent_place_window'],
            ['dock', 'agent_place_dock'],
            ['page', 'agent_place_page'],
        ]) {
            const opt = document.createElement('option');
            opt.value = val;
            opt.textContent = this._agentT(key);
            if (!this._agentPlacementAllowed(val)) opt.disabled = true;
            placeSelect.appendChild(opt);
        }
        placeSelect.value = this._agentPlacement();
        placeSelect.addEventListener('change', () => {
            this._agentStorePlacement(placeSelect.value);
            this._agentSettingsUpdateStatus(this._agentT('agent_settings_saved'), 'success');
        });
        placeField.append(placeLabel, placeSelect);
        appearSection.appendChild(placeField);

        const dockWidthField = document.createElement('div');
        dockWidthField.className = 'agent-field';
        const dockWidthLabel = document.createElement('label');
        dockWidthLabel.className = 'agent-field-label';
        dockWidthLabel.setAttribute('for', 'agentSettingsDockWidth');
        dockWidthLabel.textContent = this._agentT('osan_settings_dock_width');
        const dockWidthInput = document.createElement('input');
        dockWidthInput.type = 'number';
        dockWidthInput.id = 'agentSettingsDockWidth';
        dockWidthInput.className = 'agent-text-input';
        dockWidthInput.min = '340';
        dockWidthInput.max = '1200';
        dockWidthInput.step = '20';
        dockWidthInput.value = String((() => {
            try { return Number(localStorage.getItem('omt_agent_dock_width')) || 440; } catch (_) { return 440; }
        })());
        dockWidthInput.addEventListener('change', () => {
            const px = Math.min(1200, Math.max(340, Math.floor(Number(dockWidthInput.value)) || 440));
            dockWidthInput.value = String(px);
            try { localStorage.setItem('omt_agent_dock_width', String(px)); } catch (_) { /* ignore */ }
            if (this._agentDocked) this._agentApplyDockWidth(px);
            this._agentSettingsUpdateStatus(this._agentT('agent_settings_saved'), 'success');
        });
        dockWidthField.append(dockWidthLabel, dockWidthInput);
        appearSection.appendChild(dockWidthField);

        const interactHint = document.createElement('p');
        interactHint.className = 'agent-settings-section-description';
        interactHint.textContent = this._agentT('osan_settings_interaction_hint');
        appearSection.appendChild(interactHint);
        paneAppearance.appendChild(appearSection);

        // --- Advanced & Diagnostics Tab --------------------------------------
        const diagSection = document.createElement('section');
        diagSection.className = 'agent-settings-section osan-diag-section';
        const diagTitle = document.createElement('h4');
        diagTitle.textContent = this._agentT('osan_settings_diag_title');
        diagSection.appendChild(diagTitle);
        const diagDesc = document.createElement('p');
        diagDesc.className = 'agent-settings-section-description';
        diagDesc.textContent = this._agentT('osan_settings_diag_desc');
        diagSection.appendChild(diagDesc);

        const shell = this._shellInfo || {};
        const baselineVer = (typeof globalThis !== 'undefined' && globalThis.__OMT_WEB_ASSETS_VERSION__) || '—';
        const omtnVer = shell.omtn_version || '—';
        const omtaVer = this._omtaCurrentVersion
            || (typeof globalThis !== 'undefined' && globalThis.__OMT_OMTA_CURRENT_VERSION__)
            || '—';
        const webSource = this._omtaSource
            || (typeof globalThis !== 'undefined' && globalThis.__OMT_WEB_ASSETS_SOURCE__)
            || (shell.desktop_shell || shell.mobile_shell
                ? (omtaVer !== '—' && baselineVer !== '—' && omtaVer !== baselineVer ? 'ota' : 'bundled')
                : 'web');
        const ringCount = (typeof window !== 'undefined' && window.__omtDebugLog && typeof window.__omtDebugLog.getRecent === 'function')
            ? (window.__omtDebugLog.getRecent(1000)?.totalEntries || 0)
            : 0;
        const diagGrid = document.createElement('div');
        diagGrid.className = 'osan-diag-grid';
        const addDiagRow = (label, value, note = '') => {
            const row = document.createElement('div');
            row.className = 'osan-diag-row';
            const k = document.createElement('span');
            k.className = 'osan-diag-key';
            k.textContent = label;
            const v = document.createElement('code');
            v.className = 'osan-diag-val';
            v.textContent = String(value);
            row.append(k, v);
            if (note) {
                const n = document.createElement('span');
                n.className = 'osan-diag-note';
                n.textContent = note;
                row.appendChild(n);
            }
            diagGrid.appendChild(row);
        };
        addDiagRow('omtn_version', omtnVer, shell.platform ? `(${shell.platform})` : '');
        addDiagRow('web_assets_baseline', baselineVer, this._agentT('osan_settings_baseline_note'));
        addDiagRow('web_assets_source', webSource);
        if (omtaVer && omtaVer !== '—') addDiagRow('omta_version', omtaVer);
        addDiagRow(
            this._agentT('osan_settings_diag_caps'),
            Object.entries({
                secrets: !!caps.secrets,
                http: !!caps.http,
                fs: !!caps.fs,
                mcp: !!caps.mcp,
                bash: !!caps.bash,
                page_sessions: !!(shell.page_sessions === true),
            }).map(([k, v]) => `${k}:${v ? '✓' : '✗'}`).join('  '),
        );
        addDiagRow(this._agentT('osan_settings_diag_ring_buffer'), String(ringCount));
        addDiagRow(this._agentT('osan_settings_diag_window_key'), this._agentWindowStateKey());
        diagSection.appendChild(diagGrid);

        const diagActions = document.createElement('div');
        diagActions.className = 'agent-settings-actions';
        const copyDiagBtn = document.createElement('button');
        copyDiagBtn.type = 'button';
        copyDiagBtn.className = 'modal-btn';
        copyDiagBtn.textContent = this._agentT('osan_settings_diag_copy');
        copyDiagBtn.addEventListener('click', async () => {
            const summary = JSON.stringify({
                omtn_version: omtnVer,
                web_assets_baseline: baselineVer,
                web_assets_source: webSource,
                omta_version: omtaVer,
                platform: shell.platform || null,
                window_key: this._agentWindowStateKey(),
                capabilities: {
                    secrets: !!caps.secrets,
                    http: !!caps.http,
                    fs: !!caps.fs,
                    mcp: !!caps.mcp,
                    bash: !!caps.bash,
                    page_sessions: !!(shell.page_sessions === true),
                },
                ring_buffer_entries: ringCount,
            }, null, 2);
            try {
                await navigator.clipboard.writeText(summary);
                this._agentSettingsUpdateStatus(this._agentT('copied'), 'success');
            } catch (_) {
                this._agentSettingsUpdateStatus(summary, 'info');
            }
        });
        diagActions.appendChild(copyDiagBtn);
        if (typeof this.settingsTab === 'function') {
            const otaBtn = document.createElement('button');
            otaBtn.type = 'button';
            otaBtn.className = 'modal-btn';
            otaBtn.textContent = this._agentT('osan_settings_open_ota');
            otaBtn.addEventListener('click', () => { this.settingsTab('updates'); });
            diagActions.appendChild(otaBtn);
        }
        diagSection.appendChild(diagActions);
        paneDiagnostics.appendChild(diagSection);

        activateSettingsTab(activeTabId);

        // Settings is layered above the hidden agent view, so confirmations
        // opened from this page need a host inside the visible settings tree.
        const settingsModalHost = document.createElement('div');
        settingsModalHost.id = 'agentSettingsModalHost';
        settingsModalHost.className = 'agent-modal-host agent-settings-modal-host';
        settingsModalHost.style.display = 'none';
        el.appendChild(settingsModalHost);

        this._agentSettingsSyncProfilePicker();
        this._agentSettingsBindDirtyEvents(el, form);
        // codex delta#4 P1：收割（搜索索引离屏渲染）时不得 MarkClean——
        // 快照读的是真实页面 DOM，重置会把用户未保存的 agent 设置标成
        // 干净（离开确认失效 + 收割后误判触发重放）。
        if (!this._settingsHarvestMode) this._agentSettingsMarkClean();
        this._agentSettingsUpdateProfileActions();
        window.__omtDropdowns?.mountOmtDropdownsIn(el);
    }

    _agentProfiles() {
        const mods = this._agentMods();
        return mods.store && typeof mods.store.loadProfiles === 'function'
            ? mods.store.loadProfiles(localStorage) : [];
    }

    _agentRenderProfiles() {
        const select = document.getElementById('agentProviderSelect');
        const profiles = this._agentProfiles();
        // Settings can be opened before the agent toolbar has been built.
        // Keep its provider picker and form in sync after a save/delete too.
        if (!select) {
            if (this._agentState && profiles.length && !this._agentState.activeProfileId) {
                this._agentState.activeProfileId = profiles[0].id;
            }
            this._agentRenderModels();
            if (document.getElementById('agentProfilePicker')) {
                this._agentSettingsRenderProfilePicker(profiles);
                this._agentLoadProfileForm();
            }
            return;
        }
        if (!this._agentSettingsNewProfile && profiles.length
            && (!this._agentState.activeProfileId
                || !profiles.some((p) => p.id === this._agentState.activeProfileId))) {
            this._agentState.activeProfileId = profiles[0].id;
        }
        const currentId = this._agentState.activeProfileId
            || (profiles[0] && profiles[0].id) || '';
        select.textContent = '';
        if (!profiles.length) {
            const opt = document.createElement('option');
            opt.value = '';
            opt.textContent = this._agentT('agent_no_profile');
            select.appendChild(opt);
            if (document.getElementById('agentProfilePicker')) {
                this._agentSettingsNewProfile = true;
                this._agentSettingsRenderProfilePicker(profiles);
                this._agentLoadProfileForm();
            }
            return;
        }
        for (const p of profiles) {
            const opt = document.createElement('option');
            opt.value = p.id;
            opt.textContent = p.name;
            select.appendChild(opt);
        }
        select.value = currentId;
        this._agentRenderModels();
        if (document.getElementById('agentProfilePicker')) {
            this._agentSettingsRenderProfilePicker(profiles);
            this._agentLoadProfileForm();
        }
    }

    // The (provider, model) pair in the toolbar. The model list comes from
    // the active profile; the selection is remembered on the profile and
    // restored across restarts (localStorage round-trips via the profiles
    // array + the remembered active profile id).
    //
    // The picker lists every model of EVERY configured provider, so a chat
    // can move to another provider from the composer — it used to list the
    // active provider's models only, and changing provider meant a trip to
    // Settings. An option's value carries both halves (see
    // _agentModelOptionValue).
    _agentRenderModels() {
        const select = document.getElementById('agentModelSelect');
        if (!select) return;
        const active = this._agentActiveProfile();
        select.textContent = '';
        if (!active) return;
        for (const profile of this._agentProfiles()) {
            const models = profile.models && profile.models.length ? profile.models : [profile.model];
            const providerName = (profile.name || profile.id || '').trim();
            for (const m of models) {
                const opt = document.createElement('option');
                const id = typeof m === 'string' ? m : m.id;
                if (!id) continue;
                // $provider/$model: unambiguous when several providers
                // expose the same model id.
                opt.value = this._agentModelOptionValue(profile.id, id);
                opt.textContent = providerName ? (providerName + '/' + id) : id;
                select.appendChild(opt);
            }
        }
        select.value = this._agentModelOptionValue(active.id, active.model);
    }

    _agentModelOptionValue(profileId, modelId) {
        return String(profileId) + '\u001f' + String(modelId);
    }

    _agentSelectedModel() {
        const select = document.getElementById('agentModelSelect');
        if (select && select.value) {
            const parts = String(select.value).split('\u001f');
            return parts.length > 1 ? parts.slice(1).join('\u001f') : parts[0];
        }
        const profile = this._agentActiveProfile();
        return profile ? profile.model : '';
    }

    _agentSelectedProfileId() {
        const select = document.getElementById('agentModelSelect');
        const parts = select && select.value ? String(select.value).split('\u001f') : [];
        return parts.length > 1 ? parts[0] : (this._agentState && this._agentState.activeProfileId) || '';
    }

    // The provider entry a stored chat belongs to, with that chat's model
    // selected again when the provider still lists it.
    _agentProfileForMeta(meta) {
        const mods = this._agentMods();
        const profiles = this._agentProfiles();
        const entry = meta ? profiles.find((p) => p.id === meta.provider) : null;
        if (!entry) return null;
        const wanted = meta.model ? String(meta.model) : '';
        const listed = wanted && (entry.models || []).some((m) => (typeof m === 'string' ? m : m && m.id) === wanted);
        if (listed && entry.model !== wanted) {
            entry.model = wanted;
            try { mods.store.saveProfiles(localStorage, profiles); } catch (e) { /* selection only */ }
        }
        return entry;
    }

    _agentOnModelChanged() {
        const model = this._agentSelectedModel();
        const profileId = this._agentSelectedProfileId();
        const current = this._agentActiveProfile();
        if (!model || !current) return;
        if (current.id === profileId && current.model === model) return;
        const mods = this._agentMods();
        const profiles = this._agentProfiles();
        const entry = profiles.find((p) => p.id === profileId);
        if (!entry) { this._agentRenderModels(); return; }
        entry.model = model;
        mods.store.saveProfiles(localStorage, profiles);
        const providerChanged = current.id !== entry.id;
        this._agentState.activeProfileId = entry.id;
        this._agentPersistSelection();
        // The open chat follows at its next model call, and remembers the
        // pair so reopening it comes back to the same provider and model.
        const harness = this._agentCurrentHarness();
        if (harness) {
            this._agentApplyProfile(harness, entry);
        }
        void this._agentPatchCurrentMeta({ provider: entry.id, model });
        if (providerChanged) {
            if (document.getElementById('agentProfilePicker')) {
                this._agentSettingsRenderProfilePicker(profiles);
                this._agentLoadProfileForm();
            }
            void this._agentRefreshKeyState();
        }
        this._agentRenderContextMeter();
        this._agentUpdateStatus();
    }

    // Remember (provider, model) across restarts.
    _agentPersistSelection() {
        const profile = this._agentActiveProfile();
        if (!profile) return;
        try {
            localStorage.setItem('omt_agent_active_profile', profile.id);
        } catch (e) { /* best-effort */ }
    }

    _agentSettingsUpdateProfileActions() {
        const profile = this._agentState ? this._agentActiveProfile() : null;
        const canUseProfile = !!profile && !this._agentSettingsNewProfile;
        const deleteEl = document.getElementById('agentProfileDelete');
        if (deleteEl) deleteEl.disabled = !canUseProfile || !!this._agentSettingsBusy;
        const caps = this._agentCaps();
        const clearEl = document.getElementById('agentProfileKeyClear');
        if (clearEl) {
            clearEl.disabled = !canUseProfile || !caps.secrets
                || typeof this._hostInvoke !== 'function' || !!this._agentSettingsBusy;
        }
    }

    _agentSettingsRefreshModelChoice(preferred) {
        const select = document.getElementById('agentProfileModel');
        if (!select) return;
        const current = preferred !== undefined ? String(preferred || '') : select.value;
        const ids = [];
        for (const row of document.querySelectorAll('#agentModelRows .agent-model-row')) {
            const input = row.querySelector('input');
            const id = input && input.value.trim();
            if (id) ids.push(id);
        }
        select.textContent = '';
        if (!ids.length) {
            const opt = document.createElement('option');
            opt.value = '';
            opt.textContent = this._agentT('agent_profile_no_models');
            select.appendChild(opt);
            return;
        }
        for (const id of ids) {
            const opt = document.createElement('option');
            opt.value = id;
            opt.textContent = id;
            select.appendChild(opt);
        }
        select.value = ids.includes(current) ? current : ids[0];
    }

    // One structured model card in the settings form. `entry` may be null
    // (the "add model" case) — the inputs start empty.
    _agentAppendModelRow(entry) {
        const body = document.getElementById('agentModelRows');
        if (!body) return;
        const row = document.createElement('div');
        row.className = 'agent-model-row agent-model-card';
        const cardHead = document.createElement('div');
        cardHead.className = 'agent-model-card-head';
        const cardTitle = document.createElement('strong');
        cardTitle.className = 'agent-model-card-title';
        cardTitle.textContent = this._agentT('agent_model_card_title');
        cardHead.appendChild(cardTitle);
        const rm = document.createElement('button');
        rm.type = 'button';
        rm.className = 'modal-btn danger agent-model-rm';
        rm.setAttribute('data-agent-settings-control', 'true');
        rm.setAttribute('aria-label', this._agentT('agent_model_remove'));
        rm.textContent = this._agentT('agent_model_remove');
        rm.addEventListener('click', () => {
            row.remove();
            this._agentSettingsRefreshModelChoice();
            this._agentSettingsCancelProbe();
        });
        cardHead.appendChild(rm);
        row.appendChild(cardHead);
        const fields = [
            ['agent_model_id', 'text', entry && entry.id, ''],
            ['agent_model_display', 'text', entry && entry.display_name, ''],
            ['agent_model_ctx', 'number', (entry && entry.max_context) || '', this._agentT('agent_model_auto')],
            ['agent_model_out', 'number', (entry && entry.max_output) || '', this._agentT('agent_model_auto')],
        ];
        const cardFields = document.createElement('div');
        cardFields.className = 'agent-model-card-fields';
        for (const [labelKey, kind, value, placeholder] of fields) {
            const field = document.createElement('label');
            field.className = 'agent-model-field';
            const label = document.createElement('span');
            label.className = 'agent-model-field-label';
            label.textContent = this._agentT(labelKey);
            field.appendChild(label);
            const input = document.createElement('input');
            input.type = kind;
            input.className = kind === 'number' ? 'agent-model-num' : 'agent-model-input';
            input.value = value === undefined || value === null ? '' : String(value);
            if (placeholder) input.placeholder = placeholder;
            input.setAttribute('data-agent-settings-control', 'true');
            if (kind === 'number') {
                input.min = '0';
                input.step = '1';
                input.inputMode = 'numeric';
            }
            input.addEventListener('input', () => {
                this._agentSettingsRefreshModelChoice();
                this._agentSettingsUpdateStatus();
            });
            field.appendChild(input);
            cardFields.appendChild(field);
        }
        const visionField = document.createElement('label');
        visionField.className = 'agent-model-field';
        const visionLabel = document.createElement('span');
        visionLabel.className = 'agent-model-field-label';
        visionLabel.textContent = this._agentT('agent_model_vision');
        const vision = document.createElement('select');
        vision.className = 'agent-select agent-model-vision omt-dd';
        vision.setAttribute('data-agent-settings-control', 'true');
        for (const value of ['auto', 'yes', 'no']) {
            const option = document.createElement('option');
            option.value = value;
            option.textContent = this._agentT('agent_model_vision_' + value);
            vision.appendChild(option);
        }
        vision.value = entry && typeof entry.vision === 'boolean' ? (entry.vision ? 'yes' : 'no') : 'auto';
        vision.addEventListener('change', () => this._agentSettingsUpdateStatus());
        visionField.appendChild(visionLabel);
        visionField.appendChild(vision);
        cardFields.appendChild(visionField);
        row.appendChild(cardFields);
        body.appendChild(row);
        window.__omtDropdowns?.mountOmtDropdownsIn?.(row);
        this._agentSettingsRefreshModelChoice();
    }

    // Read the model cards back into model entries. Returns null + reports the
    // first problem (missing/duplicate id) — normalizeProfile would silently
    // dedupe, which hides typos from the user (R4: the id IS the unique key).
    _agentReadModelRows(report = true) {
        const body = document.getElementById('agentModelRows');
        if (!body) return [];
        const out = [];
        const seen = new Set();
        for (const row of body.querySelectorAll('.agent-model-row')) {
            const inputs = row.querySelectorAll('input');
            if (inputs.length < 4) continue;
            const id = inputs[0].value.trim();
            if (!id) {
                if (report) {
                    this._agentOpenAdvanced();
                    this.showMessageGuard(this._agentT('agent_model_need_id'));
                }
                return null;
            }
            if (seen.has(id)) {
                if (report) {
                    this._agentOpenAdvanced();
                    this.showMessageGuard(this._agentT('agent_model_dup_id', { id }));
                }
                return null;
            }
            seen.add(id);
            const vision = (row.querySelector('select.agent-model-vision') || {}).value;
            out.push({
                id,
                ...(vision === 'yes' || vision === 'no' ? { vision: vision === 'yes' } : {}),
                display_name: inputs[1].value.trim() || id,
                max_context: Math.max(0, Number(inputs[2].value) || 0),
                max_output: Math.max(0, Number(inputs[3].value) || 0),
            });
        }
        return out;
    }

    _agentLoadProfileForm() {
        // codex delta#5 P1：收割（搜索索引离屏渲染）时短路——本函数经全
        // 局 DOM ID 重填的是**真实页面**的表单（收割渲染的 el 是离屏容
        // 器，getElementById 找到的是真身），会把用户未保存的 profile 输
        // 入覆盖回已存值，末尾的 MarkClean('provider') 再把它标干净。
        if (this._settingsHarvestMode) return;
        this._agentSettingsCancelProbe();
        const profiles = this._agentProfiles();
        const id = this._agentSettingsNewProfile
            ? null : (this._agentEditingId() || (profiles[0] && profiles[0].id));
        const profile = profiles.find((p) => p.id === id) || null;
        const set = (fieldId, value) => {
            const el = document.getElementById(fieldId);
            if (el) el.value = value || '';
        };
        set('agentProfileName', profile && profile.name);
        set('agentProfileBaseUrl', profile && profile.base_url);
        const mods = this._agentMods();
        const rows = document.getElementById('agentModelRows');
        if (rows) {
            rows.textContent = '';
            const models = profile ? (profile.models || [profile.model]) : [];
            const normalized = models
                .map((m) => mods.store.normalizeModelEntry(typeof m === 'string' ? m : m))
                .filter(Boolean);
            for (const entry of normalized) this._agentAppendModelRow(entry);
            if (!normalized.length) this._agentAppendModelRow();
        }
        this._agentSettingsRefreshModelChoice(profile && profile.model);
        const keyEl = document.getElementById('agentProfileApiKey');
        if (keyEl) keyEl.value = '';
        this._agentKeyBoundOrigin = '';
        const proto = document.getElementById('agentProfileProtocol');
        if (proto) proto.value = (profile && profile.protocol) || 'openai';
        const scheme = document.getElementById('agentProfileScheme');
        if (scheme) {
            const value = profile?.secret_scheme || '';
            scheme.querySelector('[data-agent-custom-scheme]')?.remove();
            if (value && !Array.from(scheme.options).some(option => option.value === value)) {
                const option = document.createElement('option');
                option.dataset.agentCustomScheme = '';
                option.value = value;
                option.textContent = value;
                scheme.appendChild(option);
            }
            scheme.value = value;
        }
        set('agentProfileExtraHeaders', mods.store.formatExtraHeaders(profile?.extra_headers));
        const cacheEl = document.getElementById('agentProfilePromptCache');
        if (cacheEl) cacheEl.checked = profile?.prompt_cache !== false;
        if (profile && !document.getElementById('agentProfilePicker')?.dataset.editId) this._agentState.activeProfileId = profile.id;
        this._agentSettingsSyncProfilePicker();
        this._agentSettingsUpdateProfileActions();
        this._agentResetModelCatalog();
        this._agentRenderProviderTarget();
        this._agentSettingsMarkClean('provider');
    }

    _agentOpenAdvanced() {
        const advanced = document.getElementById('agentProfileAdvanced');
        if (advanced) advanced.open = true;
    }

    // Where the key will go, and where to get one: the address itself sits
    // under Advanced.
    _agentRenderProviderTarget() {
        const target = document.getElementById('agentProviderTarget');
        const link = document.getElementById('agentKeyLink');
        const raw = String((document.getElementById('agentProfileBaseUrl') || {}).value || '').trim();
        let origin = '';
        try { origin = new URL(raw).origin; } catch (e) { /* still typing */ }
        if (target) target.textContent = origin ? this._agentT('agent_provider_target', { origin }) : '';
        if (link) {
            const preset = origin && this._agentProviderPresets().list
                .find((p) => p.keys && new URL(p.url).origin === origin);
            link.hidden = !preset;
            if (preset) link.href = preset.keys;
        }
    }

    // --- the provider's own model list -------------------------------------

    _agentResetModelCatalog() {
        this._agentModelCatalog = null;
        const host = document.getElementById('agentModelCatalog');
        if (host) { host.textContent = ''; host.hidden = true; }
    }

    async _agentFetchModels() {
        await this._agentRunProviderProbe(async ({ draft, transport, directApiKey, signal, isCurrent }) => {
            this._agentSettingsUpdateStatus(this._agentT('agent_model_fetching'), 'info');
            const models = await this._agentMods().provider.listModels({
                profile: draft, transport, directApiKey, sessionId: 'osan', signal,
            });
            if (!isCurrent()) return;
            this._agentModelCatalog = models;
            this._agentRenderModelCatalog();
            this._agentSettingsUpdateStatus(this._agentT(models.length
                ? 'agent_model_fetched' : 'agent_model_fetched_none', { n: models.length }), 'info');
        });
    }

    // Tick a model to offer it in the composer; its limits come along where
    // the provider states them.
    _agentRenderModelCatalog() {
        const host = document.getElementById('agentModelCatalog');
        const models = this._agentModelCatalog;
        if (!host || !models) return;
        host.textContent = '';
        host.hidden = !models.length;
        const search = document.createElement('input');
        search.type = 'search';
        search.className = 'osan-preset-search';
        search.placeholder = this._agentT('agent_model_filter');
        search.setAttribute('aria-label', this._agentT('agent_model_filter'));
        const list = document.createElement('div');
        list.className = 'agent-model-catalog-list';
        const rowFor = (id) => [...document.querySelectorAll('#agentModelRows .agent-model-row')]
            .find((row) => row.querySelector('input').value.trim() === id);
        const draw = () => {
            const q = search.value.trim().toLowerCase();
            list.textContent = '';
            const hits = models.filter((m) => !q || (m.id + ' ' + m.display_name).toLowerCase().includes(q));
            for (const model of hits.slice(0, 100)) {
                const label = document.createElement('label');
                label.className = 'agent-model-catalog-item';
                const box = document.createElement('input');
                box.type = 'checkbox';
                box.value = model.id;
                box.checked = !!rowFor(model.id);
                box.addEventListener('change', () => {
                    if (box.checked) {
                        const blank = rowFor('');
                        if (blank) blank.remove();
                        this._agentAppendModelRow(model);
                    } else {
                        const row = rowFor(model.id);
                        if (row) row.remove();
                    }
                    this._agentSettingsRefreshModelChoice();
                    this._agentSettingsUpdateStatus();
                });
                const name = document.createElement('span');
                name.textContent = model.id
                    + (model.max_context ? ' · ' + this._agentFmtTokens(model.max_context) : '')
                    + (model.vision === true ? ' · 🖼' : '');
                label.appendChild(box);
                label.appendChild(name);
                list.appendChild(label);
            }
            if (hits.length > 100) {
                const more = document.createElement('div');
                more.className = 'agent-field-hint';
                more.textContent = this._agentT('agent_model_filter_more', { n: hits.length - 100 });
                list.appendChild(more);
            }
        };
        search.addEventListener('input', draw);
        draw();
        host.appendChild(search);
        host.appendChild(list);
    }

    // --- keys where nothing can store them ---------------------------------

    // Without the native shell there is no key store. A key typed here lives
    // in this page's memory; only on the user's say-so also in the tab's
    // sessionStorage, which a reload keeps and closing the tab drops. It is
    // bound to the provider's origin and never sent anywhere else.
    _agentTabKeys() {
        if (!this._agentTabKeyMap) {
            this._agentTabKeyMap = {};
            try {
                const kept = JSON.parse(sessionStorage.getItem('omt_agent_tab_keys') || '{}');
                if (kept && typeof kept === 'object') {
                    for (const [id, item] of Object.entries(kept)) {
                        if (item && item.key && item.origin) this._agentTabKeyMap[id] = { ...item, kept: true };
                    }
                }
            } catch (e) { /* memory only */ }
        }
        return this._agentTabKeyMap;
    }

    _agentSetTabKey(profileId, key, origin, keep) {
        const keys = this._agentTabKeys();
        if (key) keys[profileId] = { key: String(key), origin, kept: keep === true };
        else delete keys[profileId];
        try {
            const kept = Object.fromEntries(Object.entries(keys).filter(([, item]) => item.kept)
                .map(([id, item]) => [id, { key: item.key, origin: item.origin }]));
            if (Object.keys(kept).length) sessionStorage.setItem('omt_agent_tab_keys', JSON.stringify(kept));
            else sessionStorage.removeItem('omt_agent_tab_keys');
        } catch (e) { /* memory only */ }
        for (const harness of this._agentLiveHarnesses()) {
            if (harness.profile && harness.profile.id === profileId) {
                harness._directApiKey = this._agentDirectKeyFor(harness.profile);
            }
        }
    }

    _agentDirectKeyFor(profile) {
        const item = profile && this._agentTabKeys()[profile.id];
        if (!item) return null;
        try { return new URL(profile.base_url).origin === item.origin ? item.key : null; } catch (e) { return null; }
    }

    // Profile and key change together: a key must never go out with another
    // provider's request.
    _agentApplyProfile(harness, profile) {
        harness._directApiKey = this._agentDirectKeyFor(profile);
        if (typeof harness.setProfile === 'function') harness.setProfile(profile);
        else harness.profile = profile;
    }

    _agentHeaderErrorMessage(error) {
        return error.headerError
            ? this._agentT('agent_header_' + error.headerError, { line: error.line, max: error.max })
            : String(error.message);
    }

    _agentReportProfileError(error) {
        const message = this._agentHeaderErrorMessage(error);
        this._agentSettingsUpdateStatus(message, 'error');
        if (!error.headerError) return this.showMessageGuard(message);
        if (error.headerError === 'scheme') document.getElementById('agentProfileScheme')?.focus();
        if (error.headerError === 'api_key_value') document.getElementById('agentProfileApiKey')?.focus();
        this._agentOpenAdvanced();
        const field = document.getElementById('agentProfileExtraHeaders');
        if (!field || !error.line) return;
        const lines = field.value.split('\n');
        const start = lines.slice(0, error.line - 1).join('\n').length + (error.line > 1 ? 1 : 0);
        field.focus();
        field.setSelectionRange(start, start + (lines[error.line - 1] || '').length);
    }

    _agentSaveProfile() {
        if (this._agentSettingsBusy) return false;
        this._agentSettingsCancelProbe();
        const mods = this._agentMods();
        const models = this._agentReadModelRows();
        if (models === null) { // reported (missing/duplicate id)
            this._agentSettingsUpdateStatus(this._agentT('agent_settings_fix_errors'), 'error');
            return false;
        }
        if (!models.length) {
            this._agentOpenAdvanced();
            this.showMessageGuard(this._agentT('agent_model_need_one'));
            this._agentSettingsUpdateStatus(this._agentT('agent_model_need_one'), 'error');
            return false;
        }
        const nameEl = document.getElementById('agentProfileName');
        const baseUrlEl = document.getElementById('agentProfileBaseUrl');
        const protocolEl = document.getElementById('agentProfileProtocol');
        if (!nameEl || !baseUrlEl || !protocolEl || !mods.store) return false;
        const baseUrlValue = baseUrlEl.value.trim();
        let parsedBaseUrl;
        let normalizedBaseUrl;
        try {
            normalizedBaseUrl = mods.store.normalizeProviderBaseUrl(baseUrlValue);
            parsedBaseUrl = new URL(normalizedBaseUrl);
        } catch (e) {
            this._agentOpenAdvanced();
            this.showMessageGuard(this._agentT('agent_profile_bad_url'));
            this._agentSettingsUpdateStatus(this._agentT('agent_profile_bad_url'), 'error');
            return false;
        }
        const modelEl = document.getElementById('agentProfileModel');
        let profile;
        try {
            profile = mods.store.normalizeProfile({
                id: this._agentSettingsNewProfile ? undefined : this._agentEditingId() || undefined,
                name: nameEl.value.trim(),
                protocol: protocolEl.value,
                base_url: normalizedBaseUrl,
                models,
                model: (modelEl && modelEl.value) || undefined,
                secret_scheme: (document.getElementById('agentProfileScheme') || {}).value || null,
                extra_headers: (document.getElementById('agentProfileExtraHeaders') || {}).value || '',
                prompt_cache: document.getElementById('agentProfilePromptCache')
                    ? document.getElementById('agentProfilePromptCache').checked !== false
                    : true,
            }, { transportKind: this._agentCanUseNativeProvider() ? 'omtn' : 'direct' });
        } catch (e) {
            this._agentReportProfileError(e);
            return false;
        }
        // Read the typed key BEFORE any re-render: _agentRenderProfiles
        // reloads the form and clears the input (caught on a real device —
        // the secret step silently never ran).
        const keyEl = document.getElementById('agentProfileApiKey');
        let keyValue = keyEl ? keyEl.value : '';
        // Refuse to re-bind a typed API key if the user changed Base URL to a
        // different origin (even after an earlier failed/cancelled native save).
        if (keyValue && this._agentKeyBoundOrigin && this._agentKeyBoundOrigin !== parsedBaseUrl.origin) {
            keyValue = '';
            if (keyEl) keyEl.value = '';
            this._agentKeyBoundOrigin = '';
            this.showMessageGuard('Provider origin changed; please re-enter the API key for the new endpoint.');
            this._agentSettingsUpdateStatus(
                this._agentT('osan_test_failed', { error: 'Provider origin changed; re-enter API key.' }),
                'error',
            );
            return false;
        }
        // 1) Persist the provider definition FIRST — pure localStorage, no
        //    confirmation, survives the android confirm navigation below.
        const profiles = this._agentProfiles().filter((p) => p.id !== profile.id);
        profiles.push(profile);
        mods.store.saveProfiles(localStorage, profiles);
        this._agentState.activeProfileId = profile.id;
        const editing = document.getElementById('agentProfilePicker');
        if (editing?.dataset.editId) editing.dataset.editId = profile.id;
        this._agentSettingsNewProfile = false;
        this._agentPersistSelection();
        this._agentRenderProfiles();
        this._agentUpdateStatus();

        // 2) If the user typed an API key, store it natively. The allowed
        //    origin is DERIVED from the base url — the secret can only ever
        //    be spent on this provider's endpoint.
        const editor = document.getElementById('agentProfileName')?.closest('.agent-settings-form');
        if (!keyValue) {
            editor?.closeEditor?.();
            this._agentSettingsSetBusy(false);
            this._agentSettingsUpdateStatus(this._agentT('agent_settings_saved'), 'success');
            void this._agentRefreshKeyState();
            return true;
        }
        let origin = null;
        try {
            origin = new URL(profile.base_url).origin;
        } catch (e) {
            this.showMessageGuard(this._agentT('agent_profile_bad_url'));
            this._agentSettingsUpdateStatus(this._agentT('agent_profile_bad_url'), 'error');
            return false;
        }
        // Keep the one-time key in this form while the native confirmation is
        // pending. Only its presence is recorded in the dirty snapshot; the
        // actual key is cleared only after the native write succeeds.
        const keyValueForRetry = keyValue;
        const restoredKeyEl = document.getElementById('agentProfileApiKey');
        if (restoredKeyEl) {
            restoredKeyEl.value = keyValueForRetry;
            this._agentKeyBoundOrigin = origin;
        }
        this._agentSettingsSetBusy(true, this._agentT('agent_profile_key_saving'), 'pending');
        this._agentSaveProviderSecret(profile, keyValue, origin).then((stored) => {
            this._agentSettingsSetBusy(false);
            if (stored && restoredKeyEl) {
                restoredKeyEl.value = '';
                if (editor?.isConnected) editor.closeEditor?.();
                this._agentKeyBoundOrigin = '';
                this._agentSettingsUpdateStatus(this._agentT('agent_settings_saved'), 'success');
            } else if (this._agentSettingsSecretPending) {
                this._agentSettingsUpdateStatus(this._agentT('agent_profile_key_confirmation_pending'), 'pending');
            } else {
                this._agentSettingsUpdateStatus(this._agentT('agent_profile_key_save_failed'), 'error');
            }
            this._agentRefreshKeyState();
        });
        return true;
    }

    // Store a provider's API key natively. Returns true when applied. Current
    // omtn-android keeps this page alive while its system dialog confirms the
    // write. Older omtn builds may navigate to a confirmation page; save the
    // provider definition first so that configuration survives that navigation.
    async _agentSaveProviderSecret(profile, value, origin) {
        const invoke = this._hostInvoke;
        const caps = this._agentCaps();
        if (typeof invoke !== 'function' || !caps.secrets) {
            this._agentSettingsSecretPending = false;
            this._agentSetTabKey(profile.id, value, origin,
                !!(document.getElementById('agentKeyKeepTab') || {}).checked);
            return true;
        }
        try {
            this._agentSettingsSecretPending = false;
            await invoke('agent_secret_set', {
                name: profile.secret_name,
                value,
                allowed_origins: [origin],
            });
            if (typeof this.showMessage === 'function') {
                this.showMessage(this._agentT('agent_secret_stored'), profile.name, 'info');
            }
            return true;
        } catch (e) {
            const msg = String((e && e.message) || e);
            if (msg.includes('confirmation required')) {
                // Native confirmation is a one-shot arm/retry flow. Do not
                // retry here; the user approves it and explicitly saves once
                // more, which keeps the sensitive operation user-initiated.
                this._agentSettingsSecretPending = true;
                return false;
            }
            this._agentSettingsSecretPending = false;
            this.showMessageGuard(msg);
            return false;
        }
    }

    async _agentClearProviderSecret() {
        const profile = this._agentProfiles().find(p => p.id === this._agentEditingId());
        const invoke = this._hostInvoke;
        if (profile && this._agentTabKeys()[profile.id]) {
            this._agentSetTabKey(profile.id, null);
            if (typeof invoke !== 'function' || !this._agentCaps().secrets) {
                this._agentSettingsUpdateStatus(this._agentT('agent_profile_key_removed'), 'success');
                this._agentRefreshKeyState();
                return true;
            }
        }
        if (!profile || typeof invoke !== 'function' || this._agentSettingsBusy) return false;
        this._agentSettingsCancelProbe();
        this._agentSettingsSetBusy(true);
        this._agentSettingsUpdateStatus(this._agentT('agent_profile_key_removing'), 'pending');
        try {
            await invoke('agent_secret_remove', { name: profile.secret_name }); // native confirm
        } catch (e) {
            const msg = String((e && e.message) || e);
            this._agentSettingsSetBusy(false);
            if (msg.includes('confirmation required')) {
                this._agentSettingsUpdateStatus(this._agentT('agent_settings_confirmation_pending'), 'pending');
                return false;
            }
            this.showMessageGuard(msg);
            this._agentSettingsUpdateStatus(msg, 'error');
            return false;
        }
        this._agentSettingsSetBusy(false);
        this._agentSettingsUpdateStatus(this._agentT('agent_profile_key_removed'), 'success');
        this._agentRefreshKeyState();
        return true;
    }

    async _agentNativeSecretNames({ signal, timeoutMs = 5000 } = {}) {
        const call = Promise.resolve(this._hostInvoke('agent_secret_list', {})).then(
            result => (Array.isArray(result) ? result : (result?.names || [])),
        );
        return this._agentAwaitBounded(call, { signal, timeoutMs, timeoutMessage: 'agent_secret_list timeout' });
    }

    async _agentNativeSecretStatus(secretName, origin, { signal, timeoutMs = 5000, savedBaseUrl = '' } = {}) {
        try {
            const call = Promise.resolve(this._hostInvoke('agent_secret_status', {
                name: secretName,
                origin,
            }));
            const status = await this._agentAwaitBounded(call, {
                signal,
                timeoutMs,
                timeoutMessage: 'agent_secret_status timeout',
            });
            if (status === 'allowed' || status === 'origin_mismatch' || status === 'absent') {
                return status;
            }
        } catch (err) {
            if (err?.name === 'AbortError' || err?.code === 'timeout') throw err;
            // Older omtn builds lack `agent_secret_status`: fall back to `agent_secret_list` + saved URL origin check.
        }
        const names = await this._agentNativeSecretNames({ signal, timeoutMs });
        if (!names.includes(secretName)) return 'absent';
        if (savedBaseUrl) {
            try {
                if (new URL(savedBaseUrl).origin !== origin) return 'origin_mismatch';
            } catch (_) {
                return 'origin_mismatch';
            }
        }
        return 'allowed';
    }

    _agentAwaitBounded(promise, { signal, timeoutMs = 5000, timeoutMessage = 'timeout' } = {}) {
        return new Promise((resolve, reject) => {
            if (signal?.aborted) {
                reject(this._agentAbortError());
                return;
            }
            let settled = false;
            const finish = (fn, val) => {
                if (settled) return;
                settled = true;
                clearTimeout(timer);
                if (signal) signal.removeEventListener('abort', onAbort);
                fn(val);
            };
            const onAbort = () => finish(reject, this._agentAbortError());
            const timer = setTimeout(() => {
                const err = new Error(timeoutMessage);
                err.code = 'timeout';
                finish(reject, err);
            }, timeoutMs);
            if (signal) signal.addEventListener('abort', onAbort, { once: true });
            Promise.resolve(promise).then(
                (v) => finish(resolve, v),
                (e) => finish(reject, e),
            );
        });
    }

    async _agentRefreshKeyState() {
        const stateEl = document.getElementById('agentKeyState');
        if (!stateEl) return;
        const profileId = this._agentSettingsNewProfile ? null : this._agentEditingId();
        const profile = profileId && this._agentProfiles().find(item => item.id === profileId);
        const invoke = this._hostInvoke;
        const caps = this._agentCaps();
        const urlEl = document.getElementById('agentProfileBaseUrl');
        const rawUrl = String((urlEl ? urlEl.value : profile?.base_url) || '').trim();
        let currentOrigin = '';
        try {
            const parsed = new URL(rawUrl);
            if (['http:', 'https:'].includes(parsed.protocol) && !parsed.username && !parsed.password) {
                currentOrigin = parsed.origin;
            }
        } catch (_) { /* invalid or incomplete URL while typing */ }
        const lookup = profile?.secret_name && typeof invoke === 'function' && caps.secrets
            ? (currentOrigin
                ? this._agentNativeSecretStatus(profile.secret_name, currentOrigin, { savedBaseUrl: profile.base_url })
                : this._agentNativeSecretNames().then(names => (names.includes(profile.secret_name) ? 'origin_mismatch' : 'absent')))
            : null;
        this._agentKeyStateLookup = lookup;
        stateEl.textContent = '';
        if (!lookup) {
            const item = profile && this._agentTabKeys()[profile.id];
            if (item) {
                stateEl.textContent = this._agentT(item.origin !== currentOrigin ? 'agent_profile_key_origin_mismatch'
                    : item.kept ? 'agent_key_in_tab' : 'agent_key_in_memory');
            }
            return;
        }
        try {
            const status = await lookup;
            if (this._agentKeyStateLookup !== lookup || this._agentSettingsNewProfile
                || this._agentEditingId() !== profileId
                || this._settingsActive === false || document.getElementById('agentKeyState') !== stateEl) return;
            if (status === 'allowed') {
                stateEl.textContent = this._agentT('agent_profile_key_stored');
            } else if (status === 'origin_mismatch') {
                stateEl.textContent = this._agentT('agent_profile_key_origin_mismatch');
            } else {
                stateEl.textContent = this._agentT('agent_profile_key_absent');
            }
        } catch (_) { /* No verified key status. */ }
    }

    async _agentDeleteProfile() {
        if (this._agentSettingsBusy) return false;
        const current = this._agentProfiles().find(p => p.id === this._agentEditingId());
        if (!current || this._agentSettingsNewProfile) return false;
        this._agentSettingsCancelProbe();
        const p = document.createElement('p');
        p.textContent = this._agentT('agent_profile_delete_confirm', { name: current.name || current.id });
        const confirmed = await this._agentModal(this._agentT('agent_profile_delete_title'), [p], [
            { label: this._agentT('agent_profile_delete_confirm_button'), value: true, kind: 'danger' },
            { label: this._agentT('agent_settings_keep_editing'), value: false, kind: 'primary' },
        ]);
        if (confirmed !== true) return false;
        const mods = this._agentMods();
        const profiles = this._agentProfiles().filter((p) => p.id !== current.id);
        mods.store.saveProfiles(localStorage, profiles);
        this._agentSetTabKey(current.id, null);
        if (this._agentState.activeProfileId === current.id) this._agentState.activeProfileId = profiles[0]?.id;
        delete document.getElementById('agentProfilePicker')?.dataset.editId;
        this._agentSettingsNewProfile = !profiles.length;
        if (!this._agentState.activeProfileId) {
            try { localStorage.removeItem('omt_agent_active_profile'); } catch (e) { /* best-effort */ }
        }
        this._agentRenderProfiles();
        this._agentUpdateStatus();
        document.getElementById('agentProfileName')?.closest('.agent-settings-form')?.closeEditor?.();
        this._agentSettingsUpdateStatus(this._agentT('agent_profile_deleted'), 'success');
        void this._agentRefreshKeyState();
        return true;
    }

    showMessageGuard(msg) {
        if (typeof this.showMessage === 'function') {
            this.showMessage(this._agentT('agent_error'), msg, 'error');
        }
    }

    _agentCanUseNativeProvider(caps = this._agentCaps(), listen = this._agentListen()) {
        return caps.http && caps.secrets && typeof this._hostInvoke === 'function' && !!listen;
    }

    _agentTransportFor(profile) {
        const mods = this._agentMods();
        const caps = this._agentCaps();
        const invoke = this._hostInvoke || null;
        const listen = this._agentListen();
        if (!this._agentOmtnTransport) {
            this._agentOmtnTransport = (invoke && listen)
                ? mods.provider.createOmtnTransport(invoke, listen, {
                    canCancel: caps.http_cancel === true,
                }) : null;
            this._agentDirectTransport = mods.provider.createDirectTransport();
        }
        const transport = profile.secret_name && this._agentCanUseNativeProvider(caps, listen)
            ? this._agentOmtnTransport : this._agentDirectTransport;
        return {
            kind: transport.kind,
            headerErrorMessage: error => this._agentHeaderErrorMessage(error),
            get: transport.get,
            postStream: this._shellInfo?.app_store_managed ? async (request) => {
                await this._agentConfirmProviderSend(profile, request);
                return transport.postStream({ ...request, rejectRedirects: true });
            } : transport.postStream,
        };
    }

    async _agentConfirmProviderSend(profile, { url, signal, probe }) {
        if (signal?.aborted) throw this._agentAbortError();
        const endpoint = new URL(url);
        const approvals = this._agentProviderApprovals ||= new Set();
        const approvalKey = JSON.stringify([profile.id, endpoint.href]);
        if (approvals.has(approvalKey)) return;
        const host = this._agentModalHost();
        if (this._agentProviderConsentPending || !host || (!host.hidden && host.style.display !== 'none')) {
            const busyErr = new Error('consent_busy');
            busyErr.code = 'consent_busy';
            throw busyErr;
        }
        const notice = document.createElement('p');
        notice.textContent = this._agentT(
            probe ? 'osan_test_consent_notice' : 'agent_provider_consent_notice',
            { origin: endpoint.origin },
        );
        const duration = document.createElement('p');
        duration.textContent = this._agentT('agent_provider_consent_duration');
        this._agentProviderConsentPending = true;
        try {
            const allowed = await this._agentModal(this._agentT('agent_provider_consent_title'), [notice, duration], [
                { label: this._agentT('agent_cancel'), value: false },
                { label: this._agentT('agent_provider_consent_allow'), value: true, kind: 'primary' },
            ], { signal });
            if (signal?.aborted || this._agentProviderApprovals !== approvals) {
                throw this._agentAbortError();
            }
            if (allowed !== true) {
                const cancelErr = new Error('consent_cancelled');
                cancelErr.code = 'consent_cancelled';
                throw cancelErr;
            }
            approvals.add(approvalKey);
        } finally {
            this._agentProviderConsentPending = false;
        }
    }

    // What to do about a provider error, in the user's words.
    _agentProviderAdvice(error) {
        const provider = this._agentMods().provider;
        const cls = provider && typeof provider.classifyProviderError === 'function'
            ? provider.classifyProviderError(error) : '';
        if (cls === 'quota_exceeded') return this._agentT('agent_advice_quota');
        const status = (error && error.status) || Number((/HTTP (\d{3})/.exec(String((error && error.message) || error)) || [])[1]);
        const key = status === 401 || status === 403 ? 'agent_advice_key'
            : status === 402 || status === 429 ? 'agent_advice_quota'
            : status === 404 ? 'agent_advice_not_found'
            : !status && /Failed to fetch|NetworkError|Load failed/i.test(String((error && error.message) || error))
                && !this._agentCanUseNativeProvider() ? 'agent_advice_cors' : '';
        return key ? this._agentT(key) : '';
    }

    // Two questions, answered apart: is the address right and the key
    // accepted (the model list), and does the selected model answer.
    async _agentTestProfileConnection() {
        await this._agentRunProviderProbe(async ({ url, headers, draft, transport, directApiKey, signal, saved, isCurrent, allow }) => {
            this._agentSettingsUpdateStatus(this._agentT('osan_test_running'), 'info');
            let startedAt = Date.now();
            const { status } = await transport.get({
                url, headers, signal, headersOnly: true,
                secretName: draft.secret_name, secretScheme: draft.secret_name
                    ? (draft.secret_scheme || (draft.protocol === 'anthropic' ? 'x-api-key' : 'bearer')) : null,
            });
            if (!isCurrent()) return;
            const ms = Date.now() - startedAt;
            const reached = status >= 200 && status < 300;
            const noList = status === 404 || status === 405;
            if (!reached && !noList) {
                throw Object.assign(new Error(`HTTP ${status} (${ms} ms)`), { status });
            }
            const first = this._agentT(reached ? 'osan_test_ok' : 'osan_test_endpoint_unsupported', { status, ms });
            if (!draft.model) {
                this._agentSettingsUpdateStatus(first, reached ? 'saved' : 'info');
                return;
            }
            this._agentSettingsUpdateStatus((reached ? first + ' ' : '')
                + this._agentT('osan_test_model_running', { model: draft.model }), 'info');
            await allow(this._agentMods().provider.joinEndpoint(draft.base_url,
                draft.protocol === 'anthropic' ? '/v1/messages' : '/v1/chat/completions'), saved);
            startedAt = Date.now();
            // The first sign of an answer is enough; the rest is not paid for.
            const answered = new AbortController();
            const stop = () => answered.abort();
            signal.addEventListener('abort', stop, { once: true });
            let heard = false;
            const hear = () => { heard = true; answered.abort(); };
            try {
                await this._agentMods().provider.streamCompletion({
                    profile: draft, transport, directApiKey, sessionId: 'osan', signal: answered.signal,
                    system: '', tools: [], onDelta: hear, onThinking: hear,
                    messages: [{ role: 'user', blocks: [{ type: 'text', text: 'Reply with: ok' }] }],
                });
            } catch (error) {
                if (!heard) throw error;
            } finally {
                signal.removeEventListener('abort', stop);
            }
            if (!isCurrent()) return;
            this._agentSettingsUpdateStatus((reached ? first + ' ' : '')
                + this._agentT('osan_test_model_ok', { model: draft.model, ms: Date.now() - startedAt }), 'saved');
        });
    }

    // Runs `run` against the provider as the form describes it, saved or
    // not: checks the address, the key and its origin, asks for consent where
    // the build requires it, and reports what went wrong.
    async _agentRunProviderProbe(run) {
        if (this._agentSettingsBusy) return;
        this._agentSettingsCancelProbe();
        this._agentTestResultActive = true;
        const urlInput = document.getElementById('agentProfileBaseUrl');
        const protoInput = document.getElementById('agentProfileProtocol');
        const keyInput = document.getElementById('agentProfileApiKey');
        const rawUrl = String(urlInput?.value || '').trim();
        const { store, provider } = this._agentMods();
        let normalizedBase;
        let endpoint;
        let url;
        try {
            normalizedBase = store.normalizeProviderBaseUrl(rawUrl);
            if (normalizedBase) {
                endpoint = new URL(normalizedBase);
                url = provider.joinEndpoint(normalizedBase, '/v1/models');
            }
        } catch (_) { /* reported below */ }
        if (!endpoint || !url) {
            this._agentSettingsUpdateStatus(this._agentT('osan_test_need_url'), 'error');
            this._agentTestResultActive = false;
            return;
        }
        const key = String(keyInput?.value || '').trim();
        if (key && this._agentKeyBoundOrigin && this._agentKeyBoundOrigin !== endpoint.origin) {
            keyInput.value = '';
            this._agentKeyBoundOrigin = '';
            this._agentSettingsUpdateStatus(this._agentT('agent_profile_origin_changed'), 'error');
            this._agentTestResultActive = false;
            return;
        }
        const nativeAvailable = this._agentCanUseNativeProvider();
        const nativeHttpAvailable = !!(this._agentCaps().http && typeof this._hostInvoke === 'function' && this._agentListen());
        const profileId = this._agentSettingsNewProfile ? null : this._agentEditingId();
        const saved = !key && nativeAvailable && profileId
            ? this._agentProfiles().find(profile => profile.id === profileId) : null;
        const useNativePublicProbe = !saved && nativeHttpAvailable;
        const tabKey = !saved && profileId
            ? this._agentDirectKeyFor({ id: profileId, base_url: normalizedBase }) : null;
        const protocol = protoInput?.value === 'anthropic' ? 'anthropic' : 'openai';
        const secretScheme = document.getElementById('agentProfileScheme').value;
        const extra = document.getElementById('agentProfileExtraHeaders').value;
        let headers;
        try {
            if (nativeAvailable && !saved && !useNativePublicProbe) {
                store.parseExtraHeaders(extra, { protocol, secretScheme, transportKind: 'omtn' });
            }
            headers = provider.providerHeaders({
                protocol, secret_scheme: secretScheme, extra_headers: extra,
            }, {
                directApiKey: key || tabKey,
                sessionId: 'osan',
                transportKind: (saved || useNativePublicProbe) ? 'omtn' : 'direct',
                includeDirectKey: useNativePublicProbe,
            });
        } catch (error) {
            this._agentReportProfileError(error);
            this._agentTestResultActive = false;
            return;
        }
        const controller = new AbortController();
        this._agentSettingsProbe = controller;
        const { signal } = controller;
        let timer;
        let timedOut = false;
        this._agentSettingsUpdateStatus(this._agentT('osan_test_running'), 'info');
        try {
            if (saved) {
                if (!saved.secret_name) {
                    this._agentSettingsUpdateStatus(this._agentT('osan_test_need_key'), 'error');
                    return;
                }
                const keyStatus = await this._agentNativeSecretStatus(saved.secret_name, endpoint.origin, {
                    signal,
                    timeoutMs: 5000,
                    savedBaseUrl: saved.base_url,
                });
                if (this._agentSettingsProbe !== controller) return;
                if (keyStatus === 'origin_mismatch') {
                    this._agentSettingsUpdateStatus(this._agentT('agent_profile_origin_changed'), 'error');
                    return;
                }
                if (keyStatus !== 'allowed') {
                    this._agentSettingsUpdateStatus(this._agentT('osan_test_need_key'), 'error');
                    return;
                }
            }
            if (this._shellInfo?.app_store_managed) {
                await this._agentConfirmProviderSend({ id: profileId }, { url, signal, probe: true });
            }
            if (this._agentSettingsProbe !== controller) return;
            const arm = () => {
                clearTimeout(timer);
                timer = setTimeout(() => {
                    timedOut = true;
                    controller.abort();
                }, 20000);
            };
            arm();
            const modelEl = document.getElementById('agentProfileModel');
            const transport = saved
                ? this._agentTransportFor(saved)
                : useNativePublicProbe
                    ? provider.createOmtnTransport(this._hostInvoke, this._agentListen(), {
                        canCancel: this._agentCaps().http_cancel === true,
                        publicFetch: true,
                    })
                    : provider.createDirectTransport();
            await run({
                url, headers, signal, saved, transport, directApiKey: key || tabKey,
                draft: {
                    id: profileId || 'draft', protocol, base_url: normalizedBase,
                    secret_scheme: secretScheme || null, extra_headers: extra,
                    secret_name: saved ? saved.secret_name : null,
                    model: (modelEl && modelEl.value) || '',
                    models: this._agentReadModelRows(false) || [],
                },
                isCurrent: () => this._agentSettingsProbe === controller,
                // A chat request is a new address for the consent rule. For
                // a saved profile its transport asks, in the words used for
                // chats; a test's consent never stands in for that one.
                allow: async (chatUrl, viaTransport) => {
                    if (this._shellInfo?.app_store_managed) {
                        clearTimeout(timer);
                        if (viaTransport) return;
                        await this._agentConfirmProviderSend({ id: 'probe:' + profileId }, { url: chatUrl, signal, probe: true });
                    }
                    arm();
                },
            });
        } catch (error) {
            if (this._agentSettingsProbe === controller) {
                if (error?.code === 'consent_cancelled') {
                    this._agentSettingsUpdateStatus(this._agentT('osan_test_consent_cancelled'), 'info');
                } else if (error?.code === 'consent_busy') {
                    this._agentSettingsUpdateStatus(this._agentT('osan_test_consent_busy'), 'info');
                } else if (timedOut || error?.code === 'timeout') {
                    this._agentSettingsUpdateStatus(this._agentT('osan_test_timeout'), 'error');
                } else {
                    const advice = this._agentProviderAdvice(error);
                    this._agentSettingsUpdateStatus(
                        this._agentT('osan_test_failed', { error: String(error?.message || error) })
                            + (advice ? ' ' + advice : ''),
                        'error',
                    );
                }
            }
        } finally {
            clearTimeout(timer);
            if (this._agentSettingsProbe === controller) this._agentSettingsProbe = null;
            this._agentTestResultActive = false;
        }
    }

    _agentActiveProfile() {
        const profiles = this._agentProfiles();
        return profiles.find((p) => p.id === this._agentState.activeProfileId) || profiles[0] || null;
    }

    async _agentRefreshSessionList() {
        const mods = this._agentMods();
        const list = document.getElementById('agentSessionList');
        if (!list) return;
        let metas = [];
        try {
            if (!this._agentDb) this._agentDb = await mods.store.openAgentDb();
            const store = new mods.store.AgentStore(this._agentDb);
            this._agentStore = store;
            metas = await store.listMetas();
        } catch (e) {
            this._agentUpdateStatus('storage-error');
            return;
        }
        this._agentState.sessions = metas.slice();
        this._agentRenderSessionList();
    }

    _agentSwitchSidebarTab(tab) {
        const next = tab === 'schedules' ? 'schedules' : 'sessions';
        if (this._agentState) this._agentState.sidebarTab = next;
        this._agentSaveUiState();
        const tabSessions = document.getElementById('agentSidebarTabSessions');
        const tabSchedules = document.getElementById('agentSidebarTabSchedules');
        const search = document.getElementById('agentSessionSearch');
        const sessionList = document.getElementById('agentSessionList');
        const schedulePane = document.getElementById('agentSchedulePane');
        if (tabSessions) {
            tabSessions.classList.toggle('is-active', next === 'sessions');
            tabSessions.setAttribute('aria-selected', next === 'sessions' ? 'true' : 'false');
        }
        if (tabSchedules) {
            tabSchedules.classList.toggle('is-active', next === 'schedules');
            tabSchedules.setAttribute('aria-selected', next === 'schedules' ? 'true' : 'false');
        }
        if (search) search.hidden = next !== 'sessions';
        if (sessionList) sessionList.hidden = next !== 'sessions';
        if (schedulePane) {
            schedulePane.hidden = next !== 'schedules';
            if (next === 'schedules') {
                schedulePane.textContent = '';
                this._agentRenderScheduleSection(schedulePane, { compact: true });
            }
        }
    }

    _agentRefreshScheduleBadge() {
        const badge = document.getElementById('agentScheduleTabBadge');
        if (!badge) return;
        const mod = this._agentMods().schedule;
        if (!mod) { badge.hidden = true; return; }
        let all = [];
        try { all = mod.loadSchedules(localStorage); } catch (_) { all = []; }
        const count = all.length;
        badge.hidden = !count;
        if (count) badge.textContent = String(count);
    }

    _agentRefreshScheduleUi() {
        this._agentRefreshScheduleBadge();
        const pane = document.getElementById('agentSchedulePane');
        if (pane && !pane.hidden && !pane.querySelector('#agentScheduleFormActive')) {
            pane.textContent = '';
            this._agentRenderScheduleSection(pane, { compact: true });
        }
    }

    _agentRenderSessionList() {
        const list = document.getElementById('agentSessionList');
        if (!list) return;
        const state = this._agentState || {};
        this._agentRefreshScheduleBadge();
        const search = String((document.getElementById('agentSessionSearch') || {}).value || '')
            .trim().toLocaleLowerCase();
        // Exclude unadopted scheduled runs from the Chats list — they are grouped
        // under their owning schedule in the Schedules tab (once the user replies
        // in a scheduled run, schedule_id is cleared and it joins Chats normally).
        const metas = (state.sessions || []).filter((m) => m && (!m.schedule_id || m.pinned));
        if (state.draftMeta && !metas.some((m) => m.id === state.draftMeta.id)) {
            metas.unshift(state.draftMeta);
        }
        metas.sort((a, b) => {
            if (!!a.pinned !== !!b.pinned) return a.pinned ? -1 : 1;
            return (b.updated_at || b.created_at || 0) - (a.updated_at || a.created_at || 0);
        });
        // Text found inside conversations (see _agentQueueTranscriptSearch),
        // for the query the box holds right now.
        const hits = search && state.searchHits
            && String(state.searchHits.query || '').toLocaleLowerCase() === search
            ? state.searchHits.byId : null;
        const matching = metas.filter((meta) => {
            if (!search) return true;
            const hay = [meta.title, meta.preview, meta.model, meta.provider]
                .filter(Boolean).join(' ').toLocaleLowerCase();
            return hay.includes(search) || !!(hits && hits.has(meta.id));
        });
        const limit = Math.max(50, Number(state.sessionListLimit) || 50);
        const visible = matching.slice(0, limit);
        list.textContent = '';
        if (!visible.length) {
            const empty = document.createElement('div');
            empty.className = 'agent-session-list-empty';
            empty.textContent = search ? this._agentT('agent_no_matching_chats') : this._agentT('agent_no_saved_chats');
            list.appendChild(empty);
            return;
        }
        const nowDate = new Date();
        const todayStart = new Date(nowDate.getFullYear(), nowDate.getMonth(), nowDate.getDate()).getTime();
        const yesterdayStart = todayStart - 86400000;
        const bucketFor = (meta) => {
            if (meta.pinned) return 'pinned';
            const ts = meta.updated_at || meta.created_at || 0;
            if (ts >= todayStart) return 'today';
            if (ts >= yesterdayStart) return 'yesterday';
            return 'earlier';
        };
        const bucketLabels = {
            pinned: 'osan_group_pinned',
            today: 'osan_group_today',
            yesterday: 'osan_group_yesterday',
            earlier: 'osan_group_earlier',
        };
        let lastBucket = '';
        for (const meta of visible) {
            const bucket = bucketFor(meta);
            if (bucket !== lastBucket) {
                lastBucket = bucket;
                const grpHead = document.createElement('div');
                grpHead.className = 'osan-session-group-head';
                grpHead.textContent = this._agentT(bucketLabels[bucket]);
                list.appendChild(grpHead);
            }
            const row = document.createElement('div');
            row.className = 'agent-session-row';
            row.setAttribute('role', 'listitem');
            row.dataset.sessionId = meta.id;
            if (state.sessionId === meta.id) row.classList.add('is-active');
            const open = document.createElement('button');
            open.type = 'button';
            open.className = 'agent-session-open';
            open.setAttribute('aria-label', this._agentCurrentTitle(meta));
            const title = document.createElement('strong');
            title.className = 'agent-session-title';
            const chatStatus = this._agentChatStatus(meta.id);
            if (chatStatus) {
                const dot = document.createElement('span');
                dot.className = chatStatus === 'running' ? 'osan-session-running' : 'osan-session-status is-' + chatStatus;
                const label = this._agentT('agent_chat_status_' + chatStatus);
                dot.title = label;
                dot.setAttribute('aria-label', label);
                if (chatStatus !== 'running') dot.textContent = label;
                title.appendChild(dot);
                row.classList.add('is-' + chatStatus);
            }
            title.appendChild(document.createTextNode(this._agentCurrentTitle(meta)));
            open.appendChild(title);
            const preview = document.createElement('span');
            preview.className = 'agent-session-preview';
            const hit = hits && hits.get(meta.id);
            if (hit) {
                preview.classList.add('is-search-hit');
                preview.textContent = hit;
            } else {
                preview.textContent = meta.preview && meta.title ? String(meta.preview) : '';
            }
            open.appendChild(preview);
            const metaLine = document.createElement('div');
            metaLine.className = 'osan-session-meta-line';
            const when = document.createElement('time');
            when.className = 'agent-session-time';
            const stamp = meta.updated_at || meta.created_at;
            if (stamp) {
                when.dateTime = new Date(stamp).toISOString();
                when.textContent = this._agentRelativeSessionTime(stamp);
            }
            metaLine.appendChild(when);
            if (meta.model) {
                const mChip = document.createElement('span');
                mChip.className = 'osan-session-chip';
                mChip.textContent = String(meta.model);
                metaLine.appendChild(mChip);
            }
            if (meta.origin === 'schedule') {
                const rChip = document.createElement('span');
                rChip.className = 'osan-session-chip';
                rChip.textContent = this._agentT('agent_schedule_chip');
                metaLine.appendChild(rChip);
            }
            if (meta.scope && meta.scope.mode === 'scoped') {
                const sChip = document.createElement('span');
                sChip.className = 'osan-session-chip is-scoped';
                const dc = (meta.scope.deviceIds || []).length;
                const sc = (meta.scope.sessionIds || []).length;
                sChip.textContent = `🔒 ${dc}/${sc}`;
                metaLine.appendChild(sChip);
            }
            if (meta.yolo === true) {
                const aChip = document.createElement('span');
                aChip.className = 'osan-session-chip is-auto';
                aChip.textContent = this._agentT('agent_perm_mode_chat');
                metaLine.appendChild(aChip);
            }
            open.appendChild(metaLine);
            open.addEventListener('click', () => { void this._agentSwitchSession(meta.id); });
            row.appendChild(open);
            const actions = document.createElement('div');
            actions.className = 'agent-session-actions';
            // Pin: filled accent pin when pinned, muted outline pin when not —
            // distinguishable at a glance. (The old star/favorite pair was
            // replaced by the single pin per product decision.)
            const pin = this._agentMakeButton('', 'agent-session-action'
                + (meta.pinned ? ' is-pinned' : ''),
                () => { void this._agentToggleMetaFlag(meta, 'pinned'); },
                this._agentT(meta.pinned ? 'agent_unpin_chat' : 'agent_pin_chat'));
            pin.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))('<svg viewBox="0 0 24 24" fill="' + (meta.pinned ? 'currentColor' : 'none')
                + '" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">'
                + '<path d="M12 17v5"/>'
                + '<path d="M9 10.76a2 2 0 0 1-1.11 1.79l-1.78.9A2 2 0 0 0 5 15.24V16a1 1 0 0 0 1 1h12a1 1 0 0 0 1-1v-.76a2 2 0 0 0-1.11-1.79l-1.78-.9A2 2 0 0 1 15 10.76V6h1a2 2 0 0 0 0-4H8a2 2 0 0 0 0 4h1z"/>'
                + '</svg>');
            pin.setAttribute('aria-pressed', meta.pinned ? 'true' : 'false');
            actions.appendChild(pin);
            actions.appendChild(this._agentMakeButton('⋯', 'agent-session-action',
                () => { void this._agentRenameSession(meta.id); }, this._agentT('agent_rename_chat')));
            actions.appendChild(this._agentMakeButton('×', 'agent-session-action danger',
                () => { void this._agentDeleteSession(meta.id); }, this._agentT('agent_delete_chat')));
            row.appendChild(actions);
            list.appendChild(row);
        }
        if (matching.length > visible.length) {
            const more = document.createElement('button');
            more.type = 'button';
            more.className = 'agent-session-more';
            more.textContent = this._agentT('agent_show_more_chats', { n: matching.length - visible.length });
            more.addEventListener('click', () => {
                state.sessionListLimit = limit + 50;
                this._agentRenderSessionList();
            });
            list.appendChild(more);
        }
    }

    _agentRelativeSessionTime(ts) {
        const d = new Date(ts);
        if (isNaN(d.getTime())) return '';
        const now = Date.now();
        const delta = Math.max(0, now - d.getTime());
        if (delta < 60000) return this._agentT('agent_time_just_now');
        if (delta < 3600000) return this._agentT('agent_time_minutes', { n: Math.floor(delta / 60000) });
        if (delta < 86400000) return this._agentT('agent_time_hours', { n: Math.floor(delta / 3600000) });
        return d.toLocaleDateString();
    }

    async _agentUpdateMeta(id, patch) {
        if (!this._agentStore || !id) return null;
        if (typeof this._agentStore.updateMeta === 'function') {
            const updated = await this._agentStore.updateMeta(id, patch || {});
            if (!updated) return null;
            const index = (this._agentState.sessions || []).findIndex((m) => m.id === id);
            if (index >= 0) this._agentState.sessions[index] = updated;
            if (this._agentState.sessionMeta && this._agentState.sessionMeta.id === id) {
                this._agentState.sessionMeta = updated;
            }
            if (this._agentState.draftMeta && this._agentState.draftMeta.id === id) {
                this._agentState.draftMeta = updated;
            }
            return updated;
        }
        const current = await this._agentStore.getMeta(id);
        if (!current) return null;
        const updated = Object.assign({}, current, patch || {});
        await this._agentStore.putMeta(updated);
        return updated;
    }

    async _agentToggleMetaFlag(meta, key) {
        if (!meta || !meta.id) return;
        try {
            const isDraft = this._agentState && this._agentState.draftMeta && this._agentState.draftMeta.id === meta.id;
            if (isDraft) {
                this._agentState.draftMeta = Object.assign({}, this._agentState.draftMeta, {
                    [key]: !meta[key],
                    updated_at: Date.now(),
                });
                if (this._agentState.sessionMeta && this._agentState.sessionMeta.id === meta.id) {
                    this._agentState.sessionMeta = Object.assign({}, this._agentState.draftMeta);
                }
                this._agentRenderSessionList();
                return;
            }
            if (!this._agentStore) return;
            const updated = await this._agentUpdateMeta(meta.id, {
                [key]: !meta[key],
                updated_at: Date.now(),
            });
            if (updated) this._agentRenderSessionList();
        } catch (e) {
            this.showMessageGuard?.(String((e && e.message) || e));
        }
    }

    _agentTextModal(title, initial, confirmKey = 'agent_save') {
        const input = document.createElement('input');
        input.type = 'text';
        input.className = 'agent-text-input';
        input.value = initial || '';
        input.maxLength = 120;
        input.setAttribute('aria-label', title);
        return this._agentModal(title, [input], [
            { label: this._agentT(confirmKey), value: '__submit__', kind: 'primary' },
            { label: this._agentT('agent_cancel'), value: null, cancel: true },
        ]).then((value) => value === '__submit__' ? input.value.trim() : null);
    }

    async _agentRenameSession(id) {
        const meta = (this._agentState.sessions || []).find((m) => m.id === id)
            || (this._agentState.draftMeta && this._agentState.draftMeta.id === id && this._agentState.draftMeta)
            || (this._agentState.sessionMeta && this._agentState.sessionMeta.id === id && this._agentState.sessionMeta);
        if (!meta) return false;
        try {
            const title = await this._agentTextModal(this._agentT('agent_rename_chat_title'), meta.title || meta.preview || '');
            if (title === null || !title) return false;
            const isDraft = this._agentState && this._agentState.draftMeta && this._agentState.draftMeta.id === id;
            let updated;
            if (isDraft) {
                updated = Object.assign({}, this._agentState.draftMeta, {
                    title,
                    title_source: 'manual',
                    updated_at: Date.now(),
                });
                this._agentState.draftMeta = updated;
                if (this._agentState.sessionMeta && this._agentState.sessionMeta.id === id) {
                    this._agentState.sessionMeta = Object.assign({}, updated);
                }
            } else {
                updated = await this._agentUpdateMeta(id, {
                    title,
                    title_source: 'manual',
                    updated_at: Date.now(),
                });
            }
            if (!updated) return false;
            if (this._agentState && this._agentState.sessionId === id) {
                this._agentUpdateChatTitle(updated);
            }
            this._agentRenderSessionList();
            return true;
        } catch (e) {
            if (e && e.name === 'AbortError') return false;
            this.showMessageGuard?.(String((e && e.message) || e));
            return false;
        }
    }

    _agentWithSessionOperation(operation) {
        const previous = this._agentSessionOperation || Promise.resolve();
        const current = previous.catch(() => {}).then(operation);
        // Keep a resolved tail so a rejected operation cannot block the next
        // UI action. The returned promise still preserves the original error
        // for the caller that owns the operation.
        this._agentSessionOperation = current.catch(() => {});
        return current;
    }

    async _agentNewSession() {
        return await this._agentWithSessionOperation(() => this._agentNewSessionUnlocked());
    }

    async _agentDeleteSession(id) {
        return await this._agentWithSessionOperation(() => this._agentDeleteSessionUnlocked(id));
    }

    async _agentDeleteSessionUnlocked(id) {
        const meta = (this._agentState.sessions || []).find((m) => m.id === id)
            || (this._agentState.draftMeta && this._agentState.draftMeta.id === id && this._agentState.draftMeta);
        if (!meta) return false;
        const p = document.createElement('p');
        p.textContent = this._agentT('agent_delete_chat_body', { name: this._agentCurrentTitle(meta) });
        const confirmed = await this._agentModal(this._agentT('agent_delete_chat_title'), [p], [
            { label: this._agentT('agent_delete_chat_confirm'), value: true, kind: 'danger' },
            { label: this._agentT('agent_cancel'), value: false },
        ]);
        if (confirmed !== true) return false;
        const run = this._agentRunMap().get(id);
        if (run) await this._agentStopRun(run);
        this._agentClearWatchersForChat(id);
        this._agentClearSessionCronsForChat(id);
        this._agentFinishedMap().delete(id);
        this._agentRenderAttention();
        if (id === this._agentState.sessionId) await this._agentStopCurrentHarness();
        const isDraft = this._agentState.draftMeta && this._agentState.draftMeta.id === id;
        if (!isDraft && this._agentStore) {
            const deleted = await this._agentDeletePersistedSession(id);
            if (!deleted) {
                // Re-activate the existing session so a failed delete never leaves
                // a scoped chat without a harness (which would otherwise open a new
                // unrestricted `all`-scope session on the next send).
                if (id === this._agentState.sessionId && this._agentState.sessionMeta) {
                    await this._agentActivate(id, this._agentState.sessionMeta);
                }
                return false;
            }
        }
        this._agentState.sessions = (this._agentState.sessions || []).filter((m) => m.id !== id);
        if (isDraft) this._agentState.draftMeta = null;
        if (id === this._agentState.sessionId) {
            this._agentState.harness = null;
            this._agentState.sessionId = null;
            this._agentState.sessionMeta = null;
            this._agentSetLocked(null);
            this._agentRenderTranscript([]);
            this._agentRenderPlan([]);
            this._agentRenderGoal(null);
            this._agentUpdateChatTitle(null);
            this._agentRenderScopeBadge({ mode: 'scoped', deviceIds: [], sessionIds: [] });
        }
        this._agentRenderSessionList();
        return true;
    }

    // Deleting an inactive chat still mutates its shared transcript. Probe
    // the same per-chat Web Lock used by harness activation immediately
    // before the delete, and refuse the mutation when another tab owns it.
    async _agentDeletePersistedSession(id) {
        const locks = typeof navigator !== 'undefined' && navigator.locks;
        if (!locks || typeof locks.request !== 'function') {
            this._agentLockUnsupported = true;
            this._agentUpdateStatus('lock-unsupported');
            this.showMessageGuard(this._agentT('agent_lock_unsupported'));
            return false;
        }
        this._agentLockUnsupported = false;
        let callbackInvoked = false;
        try {
            const result = await locks.request(
                'omt-agent-session-' + id,
                { mode: 'exclusive', ifAvailable: true },
                async (lock) => {
                    callbackInvoked = true;
                    if (!lock) return { available: false };
                    return {
                        available: true,
                        value: await this._agentStore.deleteSession(id),
                    };
                },
            );
            if (!result || !result.available) {
                this._agentUpdateStatus('lock-unavailable');
                this.showMessageGuard(this._agentT('agent_lock_unavailable'));
                return false;
            }
            return true;
        } catch (error) {
            // Preserve storage errors for the existing caller/UI handling.
            // Only an API failure before the callback ran is a lock probe
            // failure; refusing the delete keeps the transcript safe.
            if (callbackInvoked) throw error;
            this._agentUpdateStatus('lock-unavailable');
            this.showMessageGuard(this._agentT('agent_lock_unavailable'));
            return false;
        }
    }

    _agentResolveHarnessTurn(harness, outcome) {
        if (!harness || !harness._agentPanelTurnWaiters) return;
        const waiters = harness._agentPanelTurnWaiters.splice(0);
        for (const resolve of waiters) {
            try { resolve(outcome); } catch (e) { /* waiter cleanup only */ }
        }
    }

    _agentWaitForHarnessTurn(harness) {
        if (!harness) return Promise.resolve();
        if (harness._agentPanelTurnPromise) return harness._agentPanelTurnPromise;
        if (!harness.state || !harness.state.running) return Promise.resolve();
        if (!harness._agentPanelTurnWaiters) harness._agentPanelTurnWaiters = [];
        return new Promise((resolve) => harness._agentPanelTurnWaiters.push(resolve));
    }

    _agentReleaseSessionLock() {
        if (this._agentLockRelease) {
            try { this._agentLockRelease(); } catch (e) { /* release is best effort */ }
            this._agentLockRelease = null;
        }
        this._agentLockName = null;
        this._agentLockHeld = false;
    }

    // --- chats that keep running off screen ----------------------------------
    //
    // One chat is on screen: _agentState.harness. A chat that is still
    // working when the user leaves it moves to _agentRuns with its harness
    // and its lock, and comes back from there when it is opened again. Its
    // callbacks stop drawing (they check `current()`), its questions wait
    // here, and when its run ends it is let go: the transcript is stored.

    _agentRunMap() {
        if (!this._agentRuns) this._agentRuns = new Map();
        return this._agentRuns;
    }

    // Outcomes of background runs the user has not looked at yet.
    _agentFinishedMap() {
        if (!this._agentFinished) this._agentFinished = new Map();
        return this._agentFinished;
    }

    _agentLiveHarnesses() {
        const current = this._agentCurrentHarness();
        return [...(current ? [current] : []), ...[...this._agentRunMap().values()].map((run) => run.harness)];
    }

    _agentIsRunning(harness) {
        return !!(harness && (harness._agentPanelTurnPromise || (harness.state && harness.state.running)));
    }

    _agentRunningCount() {
        return this._agentLiveHarnesses().filter((harness) => this._agentIsRunning(harness)).length;
    }

    _agentParallelLimit() {
        let n = 0;
        try { n = Number(localStorage.getItem('omt_agent_max_parallel')) || 0; } catch (e) { /* default */ }
        return n >= 1 && n <= 6 ? Math.floor(n) : 3;
    }

    // Take the chat off the screen: keep it if it is working, else let go.
    async _agentDetachForeground() {
        const harness = this._agentCurrentHarness();
        if (!this._agentIsRunning(harness)) {
            await this._agentStopCurrentHarness();
            return;
        }
        const state = this._agentState;
        this._agentRunMap().set(state.sessionId, {
            id: state.sessionId,
            harness,
            meta: state.sessionMeta,
            pendingAsks: [],
            lock: { release: this._agentLockRelease, name: this._agentLockName, held: this._agentLockHeld },
        });
        this._agentLockRelease = null;
        this._agentLockName = null;
        this._agentLockHeld = false;
        state.harness = null;
        state.draftMeta = null;
        state.running = false;
        this._agentLeaveTranscript();
    }

    // What belongs to the transcript on screen, not to a chat.
    _agentLeaveTranscript() {
        if (this._agentActivityTools) this._agentActivityTools.clear();
        this._agentSetActivity(null);
        const ui = this._agentUi;
        if (ui) {
            if (ui.deltaTimer) clearTimeout(ui.deltaTimer);
            ui.deltaTimer = null;
            ui.deltaNode = null;
            ui.deltaMsg = null;
            ui.deltaRaw = '';
        }
        this._agentTurnTools = [];
    }

    // Bring a running chat back on screen, with whatever it is waiting for.
    _agentAttachRun(run) {
        this._agentRunMap().delete(run.id);
        const state = this._agentState;
        this._agentLockRelease = run.lock.release;
        this._agentLockName = run.lock.name;
        this._agentLockHeld = run.lock.held;
        const harness = run.harness;
        state.harness = harness;
        state.sessionId = run.id;
        state.sessionMeta = (state.sessions || []).find((m) => m.id === run.id) || run.meta;
        state.activeProfileId = harness.profile ? harness.profile.id : state.activeProfileId;
        this._agentShowActiveChat(harness, state.sessionMeta);
        if (harness._partialText) this._agentAppendDelta(harness._partialText);
        this._agentSetRunning(this._agentIsRunning(harness));
        this._agentSetActivity('agent_activity_waiting');
        for (const ask of run.pendingAsks.splice(0)) ask.show();
        return true;
    }

    // A background run is over: its locks and plugins go, its result waits
    // for the user.
    _agentFinishRun(id, harness, outcome) {
        const run = this._agentRunMap().get(id);
        if (!run || run.harness !== harness) return;
        const settle = async () => {
            try { await harness._agentPanelTurnPromise; } catch (e) { /* the outcome says it */ }
            // Opened again in the meantime: it is the chat on screen now.
            if (this._agentRunMap().get(id) !== run) return;
            this._agentDisposeRun(run);
            const stillWaiting = this._agentListWatchers(id).length > 0 || this._agentListSessionCrons(id).length > 0;
            if (!stillWaiting) {
                this._agentFinishedMap().set(id, outcome || { status: 'done' });
            }
            this._agentSaveRecoverySnapshot();
            this._agentRenderSessionList();
            this._agentRenderAttention();
            if (harness._agentScheduleId || stillWaiting) return;
            const name = this._agentCurrentTitle((this._agentState.sessions || []).find((m) => m.id === id) || run.meta);
            if (!outcome || outcome.status !== 'stopped') {
                this._agentNotifyBackground(id, this._agentT(outcome && outcome.status !== 'done'
                    ? 'agent_bg_failed' : 'agent_bg_done', { name }));
            }
        };
        void settle();
    }

    _agentDisposeRun(run) {
        run.harness._agentUiDetached = true;
        for (const ask of run.pendingAsks.splice(0)) ask.cancel();
        this._agentUnloadPlugins(run.harness, { retire: true });
        if (run.lock.release) { try { run.lock.release(); } catch (e) { /* best effort */ } }
        this._agentRunMap().delete(run.id);
    }

    async _agentStopRun(run) {
        run.harness.requestStop();
        await this._agentWaitForHarnessTurn(run.harness).catch(() => {});
        if (this._agentRunMap().get(run.id) === run) this._agentDisposeRun(run);
    }

    // A question from a chat that is not on screen. It is neither answered
    // nor refused for the user: it waits until the chat is opened, or until
    // the run is stopped.
    _agentParkAsk(id, harness, kind, info, open) {
        const run = this._agentRunMap().get(id);
        const signal = info && info.signal;
        if (!run || run.harness !== harness || (signal && signal.aborted)) {
            return Promise.reject(this._agentAbortError());
        }
        return new Promise((resolve, reject) => {
            const drop = () => {
                if (signal) signal.removeEventListener('abort', cancel);
                run.pendingAsks = run.pendingAsks.filter((entry) => entry !== ask);
                this._agentRenderSessionList();
                this._agentRenderAttention();
            };
            const cancel = () => { drop(); reject(this._agentAbortError()); };
            const ask = {
                kind,
                show: () => {
                    if (signal) signal.removeEventListener('abort', cancel);
                    this._agentRenderAttention();
                    Promise.resolve().then(() => open(info)).then(resolve, reject);
                },
                cancel,
            };
            if (signal) signal.addEventListener('abort', cancel, { once: true });
            run.pendingAsks.push(ask);
            this._agentRenderSessionList();
            this._agentRenderAttention();
            this._agentNotifyBackground(id, this._agentT(kind === 'user' ? 'agent_bg_question' : 'agent_bg_approval',
                { name: this._agentCurrentTitle((this._agentState.sessions || []).find((m) => m.id === id) || run.meta) }));
        });
    }

    _agentNotifyBackground(id, text) {
        if (typeof this.showTermToast === 'function') this.showTermToast(text, 6000);
    }

    // What a chat is doing, for the list. First match wins.
    _agentChatStatus(id) {
        const run = this._agentRunMap().get(id);
        if (run && run.pendingAsks.some((ask) => ask.kind !== 'user')) return 'approval';
        if (run && run.pendingAsks.length) return 'question';
        if (run) return 'running';
        if (this._agentState.sessionId === id && this._agentState.running) return 'running';
        if (this._agentListWatchers(id).length > 0 || this._agentListSessionCrons(id).length > 0) return 'waiting';
        const outcome = this._agentFinishedMap().get(id);
        if (!outcome) return '';
        return outcome.status === 'done' || outcome.status === 'stopped' ? 'finished' : 'failed';
    }

    // How many chats want the user, on the Osan tab.
    _agentRenderAttention() {
        const targets = [document.getElementById('viewTabAgent'), this._splitView?.agentToggle].filter(Boolean);
        if (!targets.length) return;
        const waiting = [...this._agentRunMap().values()].filter((run) => run.pendingAsks.length).length;
        const n = waiting + this._agentFinishedMap().size;
        for (const tab of targets) {
            let badge = tab.querySelector('.agent-tab-badge');
            if (!n) { if (badge) badge.remove(); continue; }
            if (!badge) {
                badge = document.createElement('span');
                badge.className = 'agent-tab-badge';
                tab.appendChild(badge);
            }
            badge.textContent = String(n);
            badge.classList.toggle('is-waiting', waiting > 0);
            badge.setAttribute('aria-label', this._agentT('agent_bg_attention', { n }));
        }
    }

    // One chat works on a session at a time — in this window by the map, in
    // others by a Web Lock of the session's own.
    _agentSessionClaims() {
        if (this._agentClaims) return this._agentClaims;
        const held = new Map();     // session id → { owner, release, ready }
        this._agentClaims = {
            claim: async (sid, owner) => {
                const now = held.get(sid);
                if (now) return now.owner === owner ? await now.ready : false;
                const entry = { owner, release: null, ready: null };
                held.set(sid, entry);
                const locks = typeof navigator !== 'undefined' && navigator.locks;
                entry.ready = !locks || typeof locks.request !== 'function' ? Promise.resolve(true)
                    : new Promise((resolve) => {
                        Promise.resolve(locks.request('omt-agent-term-' + sid, { mode: 'exclusive', ifAvailable: true }, (lock) => {
                            if (!lock) { resolve(false); return undefined; }
                            return new Promise((release) => {
                                entry.release = release;
                                resolve(true);
                                // Let go while the lock was being asked for.
                                if (held.get(sid) !== entry) release();
                            });
                        })).catch(() => resolve(false));
                    });
                const ok = await entry.ready;
                if (!ok && held.get(sid) === entry) held.delete(sid);
                return ok;
            },
            releaseAll: (owner) => {
                for (const [sid, entry] of [...held]) {
                    if (entry.owner !== owner) continue;
                    held.delete(sid);
                    if (entry.release) entry.release();
                }
            },
        };
        return this._agentClaims;
    }

    // The global mode, in every chat this page holds. A copy left behind in
    // a background chat would go on approving after the user turned it off.
    _agentSyncYolo(on) {
        for (const harness of this._agentLiveHarnesses()) {
            if (typeof harness.syncYolo === 'function') harness.syncYolo(on);
            else harness.yolo = on === true;
        }
        this._agentRenderPermPill();
    }

    // Stop an in-flight run and wait for its turn to end. Switching the shared
    // transcript before this promise resolves would let the old loop append
    // into the newly selected chat.
    async _agentStopCurrentHarness() {
        const harness = this._agentCurrentHarness();
        if (!harness) {
            if (this._agentActivityTools) this._agentActivityTools.clear();
            this._agentSetActivity(null);
            return;
        }
        const done = this._agentWaitForHarnessTurn(harness);
        if ((harness._agentPanelTurnPromise || (harness.state && harness.state.running))
            && typeof harness.requestStop === 'function') {
            harness.requestStop();
        }
        await done.catch(() => {});
        if (this._agentActivityTools) this._agentActivityTools.clear();
        this._agentSetActivity(null);
        // The identity guard on every callback makes this explicit before a
        // new harness is installed, including late provider/tool events.
        harness._agentUiDetached = true;
        this._agentUnloadPlugins(harness, { retire: true });
        if (this._agentState && this._agentState.harness === harness) {
            this._agentState.harness = null;
            this._agentState.running = false;
        }
        this._agentReleaseSessionLock();
    }

    async _agentNewSessionUnlocked() {
        await this._agentDetachForeground();
        this._agentSetLocked(null);
        const profile = this._agentActiveProfile();
        if (!profile) {
            this._agentRenderTranscript([]);
            const first = document.querySelector('#agentTranscript .agent-setup-card button');
            if (first) first.focus();
            else this.showMessageGuard(this._agentT('agent_need_profile'));
            return;
        }
        const mods = this._agentMods();
        if (!this._agentStore) {
            if (!this._agentDb) this._agentDb = await mods.store.openAgentDb();
            this._agentStore = new mods.store.AgentStore(this._agentDb);
        }
        const id = 'agent-' + Date.now().toString(36) + '-' + Math.random().toString(36).slice(2, 8);
        const now = Date.now();
        const meta = {
            id, provider: profile.id, model: profile.model, created_at: now,
            updated_at: now, title: '', title_source: '', preview: '',
            scope: { mode: 'scoped', deviceIds: [], sessionIds: [] },
        };
        // Keep a new chat ephemeral. Its first user message creates the
        // metadata row, so opening the Agent view never leaves empty records.
        this._agentState.draftMeta = meta;
        const activated = await this._agentActivate(id, meta, { draft: true });
        if (activated) this._agentRenderSessionList();
        return activated;
    }

    async _agentSwitchSession(id, options) {
        return await this._agentWithSessionOperation(() => this._agentSwitchSessionUnlocked(id, options));
    }

    async _agentSwitchSessionUnlocked(id, options = {}) {
        await this._agentSaveDraftNow();
        if (!id) {
            return await this._agentNewSessionUnlocked();
        }
        // Clicking the chat that is on screen and working must not stop it.
        if (id === this._agentState.sessionId && this._agentIsRunning(this._agentCurrentHarness())) {
            if (this._agentCompactLayout()) this._agentToggleSessionSidebar(false);
            return true;
        }
        await this._agentDetachForeground();
        const run = this._agentRunMap().get(id);
        if (run) return this._agentAttachRun(run);
        if (!this._agentStore) {
            const mods = this._agentMods();
            if (!this._agentDb) this._agentDb = await mods.store.openAgentDb();
            this._agentStore = new mods.store.AgentStore(this._agentDb);
        }
        const meta = await this._agentStore.getMeta(id);
        if (!meta) return false;
        if (options.waitMs) await this._agentWaitForChatLock(id, options.waitMs);
        return await this._agentActivate(id, meta);
    }

    // One harness per chat across tabs. `ifAvailable` is essential: a queued
    // request would make the second tab appear active while it is only waiting
    // to acquire the lock. The lock remains held until activation switches or
    // the current harness is stopped.
    async _agentAcquireSessionLock(id, options = {}) {
        const name = 'omt-agent-session-' + id;
        // A direct reactivation of the already-held chat does not need to
        // release and reacquire its lock.
        if (this._agentLockHeld && this._agentLockName === name) return true;
        const locks = typeof navigator !== 'undefined' && navigator.locks;
        if (!locks || typeof locks.request !== 'function') {
            this._agentLockUnsupported = true;
            this._agentUpdateStatus('lock-unsupported');
            // A fresh random draft is private to this tab until its first
            // message is saved. Existing chats remain read-only when this
            // browser cannot provide cross-tab Web Locks.
            return !!options.draft;
        }
        this._agentLockUnsupported = false;
        // Keep any current lock while probing the target. If acquisition
        // fails, the caller can safely leave the current harness untouched.
        const previousRelease = this._agentLockRelease;
        let resolved = false;
        let acquiredResolve;
        const acquired = new Promise((resolve) => { acquiredResolve = resolve; });
        try {
            const request = locks.request(name, { mode: 'exclusive', ifAvailable: true }, (lock) => {
                if (!lock) {
                    if (!resolved) { resolved = true; acquiredResolve(false); }
                    return undefined;
                }
                this._agentLockName = name;
                this._agentLockHeld = true;
                this._agentLockRelease = null;
                const held = new Promise((release) => {
                    this._agentLockRelease = release;
                });
                if (previousRelease) {
                    try { previousRelease(); } catch (e) { /* release is best effort */ }
                }
                if (!resolved) { resolved = true; acquiredResolve(true); }
                return held;
            });
            Promise.resolve(request).catch(() => {
                if (!resolved) { resolved = true; acquiredResolve(false); }
            });
        } catch (e) {
            if (!resolved) { resolved = true; acquiredResolve(false); }
        }
        return await acquired;
    }

    // The harness of one chat with its tools, plugins and callbacks. It is
    // not on screen yet, and holds no lock of its own.
    async _agentBuildHarness(id, meta, options = {}) {
        const mods = this._agentMods();
        // The chat's own provider AND model: the model used to come from
        // whatever was last selected for that provider in any chat.
        const profile = options.profile || this._agentProfileForMeta(meta) || this._agentActiveProfile();
        const events = options.draft ? [] : await this._agentStore.listEvents(id);
        const restored = mods.store.rebuildTranscript(events);
        const defaultScope = { mode: 'scoped', deviceIds: [], sessionIds: [] };
        const sessionScope = (meta && meta.scope && mods.store && typeof mods.store.normalizeScope === 'function')
            ? mods.store.normalizeScope(meta.scope)
            : defaultScope;
        const sharedState = {
            // sid → approved device_id (issue #210 S2 binding) — see
            // AgentHarness._isAgentCreatedSession.
            createdSessions: new Map(),
            plan: restored.plan || [],
            scope: sessionScope,
            running: false,
            stopRequested: false,
            workspaceCtx: null,
        };
        // m-7: awaited — the first sampling must see the workspace context
        // (AGENTS.md / skills), not a race with it.
        await this._agentLoadWorkspaceContext(sharedState);
        const registry = mods.tools.createBuiltinTools({
            app: this,
            state: sharedState,
        });
        await this._agentLoadPlugins(registry, sharedState);
        // Names only, for the prompt's environment section. Not awaited:
        // a slow native bridge must not hold up opening the chat.
        if (this._agentMcp && typeof this._agentMcp.listRegistry === 'function') {
            Promise.resolve().then(() => this._agentMcp.listRegistry()).then((entries) => {
                sharedState.mcpServers = (Array.isArray(entries) ? entries : [])
                    .map((entry) => entry && entry.name).filter((name) => typeof name === 'string' && name);
            }, () => {});
        }
        let harnessRef = null;
        const current = () => harnessRef && !harnessRef._agentUiDetached
            && this._agentState && this._agentState.harness === harnessRef;
        const ui = {
            onDelta: (detail) => {
                if (!current()) return;
                this._agentSetActivity('agent_activity_generating');
                this._agentAppendDelta(detail && detail.text);
            },
            onUserMessage: (detail) => {
                if (current()) this._agentAppendUserLive(detail && detail.text, detail && detail.blocks);
            },
            onThinking: () => { if (current()) this._agentSetActivity('agent_activity_thinking'); },
            onUsage: () => { if (current()) this._agentRenderContextMeter(); },
            onYoloChanged: () => {
                if (!current()) return;
                this._agentRenderPermPill();
                this._agentUpdateStatus();
            },
            onImagesUnsupported: (detail) => {
                this._agentRememberNoVision(detail && detail.profileId, detail && detail.model);
            },
            onOutputContinued: () => {
                if (current()) this._agentSetActivity('agent_activity_continuing');
            },
            onPruned: (detail) => {
                if (current()) {
                    this._agentAppendNotice(this._agentT('agent_pruned_notice',
                        { n: Number(detail && detail.results) || 0 }));
                }
            },
            onAssistant: (detail) => {
                if (!current()) return;
                const blocks = detail && detail.blocks;
                this._agentAppendAssistant(blocks);
                if ((blocks || []).some((block) => block.type === 'tool_use')) {
                    this._agentSetActivity('agent_activity_tool_prepare');
                }
            },
            onToolStart: (detail) => {
                if (!current()) return;
                const call = detail && detail.call;
                this._agentTrackActivityTool(call);
                const name = call && call.name ? String(call.name) : this._agentT('agent_tool_unknown');
                const decision = detail && detail.decision;
                if (decision === 'ask') {
                    this._agentSetActivity('agent_activity_tool_confirm', { tool: name });
                } else if (decision === 'deny') {
                    this._agentSetActivity('agent_activity_tool_denied', { tool: name });
                } else {
                    this._agentSetActivity('agent_activity_tool_prepare', { tool: name });
                }
                this._agentAppendToolStart(call);
            },
            onToolExecute: (detail) => {
                if (!current()) return;
                this._agentTrackActivityTool(detail && detail.call);
                this._agentShowActiveToolActivity();
            },
            onToolEnd: (detail) => {
                if (!current()) return;
                this._agentUpdateToolEnd(detail && detail.call, detail && detail.block, detail && detail.code, detail);
                this._agentUntrackActivityTool(detail && detail.call);
                if (!this._agentShowActiveToolActivity()) {
                    this._agentSetActivity('agent_activity_tool_done');
                }
            },
            onTurnEnd: (outcome) => {
                this._agentResolveHarnessTurn(harnessRef, outcome);
                if (current()) {
                    this._agentOnTurnEnd(outcome);
                    if (harnessRef.unattended) this._agentAttendChat(id, harnessRef, outcome);
                } else this._agentFinishRun(id, harnessRef, outcome);
                this._agentPost({ type: 'turnEnd', chatId: id });
            },
            onModelRequest: (detail) => {
                if (!current()) return;
                const purpose = detail && detail.purpose;
                this._agentSetActivity(purpose === 'compaction'
                    ? 'agent_activity_compacting'
                    : purpose === 'summary'
                        ? 'agent_activity_summary'
                        : 'agent_activity_waiting');
            },
            onRetryWait: (detail) => {
                if (!current()) return;
                const delayMs = Number(detail && detail.delay_ms) || 0;
                this._agentSetActivity('agent_activity_retry', {
                    attempt: Number(detail && detail.attempt) || 1,
                    max: Number(detail && detail.max_attempts) || 5,
                    seconds: Math.max(1, Math.ceil(delayMs / 1000)),
                });
            },
            onCompactionStart: () => {
                if (current()) this._agentSetActivity('agent_activity_compacting');
            },
            onToolResults: () => {
                if (!current()) return;
                if (this._agentActivityTools) this._agentActivityTools.clear();
                this._agentSetActivity('agent_activity_waiting');
            },
            onCompacted: () => {
                if (!current()) return;
                this._agentSetActivity('agent_activity_waiting');
                this._agentRenderContextMeter();
            },
            onTurnStart: () => {
                if (!current()) return;
                if (this._agentActivityTools) this._agentActivityTools.clear();
                this._agentSetRunning(true);
                this._agentSetActivity('agent_activity_preparing');
            },
            onSteer: (detail) => {
                if (!current()) return;
                // Do not clear `agentInput` here: onSteer fires when queued items drain
                // or change while the user may be typing their next message.
                this._agentSetQueueStatus(detail && detail.queued);
            },
            onPlan: (detail) => { if (current()) this._agentRenderPlan(detail && detail.plan); },
            onGoal: (detail) => { if (current()) this._agentRenderGoal(detail && detail.goal); },
            askPermission: (info) => current()
                ? this._agentAskPermission(info)
                : this._agentParkAsk(id, harnessRef, 'permission', info, (i) => this._agentAskPermission(i)),
            askScopeGrant: (info) => current()
                ? this._agentAskScopeGrant(info)
                : this._agentParkAsk(id, harnessRef, 'scope', info, (i) => this._agentAskScopeGrant(i)),
            onScopeChanged: (detail) => {
                if (!detail || !detail.scope) return;
                if (!current()) {
                    // A background chat's scope is stored like any other.
                    if (this._agentRunMap().get(id)?.harness === harnessRef) {
                        void this._agentUpdateMeta(id, { scope: detail.scope }).catch(() => {});
                    }
                    return;
                }
                const nextScope = detail.scope;
                if (this._agentState.sessionMeta) this._agentState.sessionMeta.scope = nextScope;
                if (this._agentState.draftMeta && this._agentState.draftMeta.id === this._agentState.sessionId) {
                    this._agentState.draftMeta.scope = nextScope;
                } else if (this._agentState.sessionId) {
                    void this._agentUpdateMeta(this._agentState.sessionId, { scope: nextScope }).catch(() => {});
                }
                this._agentRenderScopeBadge(nextScope);
                this._agentRenderSessionList();
            },
            askUser: (info) => current()
                ? this._agentAskUser(info)
                : this._agentParkAsk(id, harnessRef, 'user', info, (i) => this._agentAskUser(i)),
            onPermSaveError: (detail) => {
                if (current()) this._agentNoticePermAnswerNotSaved(detail);
            },
        };
        const harness = new mods.core.AgentHarness({
            app: this,
            registry,
            store: this._agentStore,
            transportFor: (p) => this._agentTransportFor(p),
            profile,
            storage: localStorage,
            config: {
                sessionId: id,
                scope: sessionScope,
                state: sharedState,
                directApiKey: this._agentDirectKeyFor(profile),
                // Auto-approve for this chat only, kept with the chat.
                sessionYolo: !!(meta && meta.yolo === true),
                omitImages: !!(meta && meta.omit_images === true),
                sessionClaims: this._agentSessionClaims(),
                recallNotes: (scope) => this._agentRecallNotes(scope, sharedState),
                unattended: options.unattended || null,
                // Nobody to ask, and no run sets up further runs or timers.
                allowedTools: options.unattended ? registry.defs(null).map((d) => d.name)
                    .filter((name) => name !== 'ask_user' && !/^(?:schedule|cron)_/.test(name)) : null,
                disabledTools: () => (mods.tools && typeof mods.tools.loadDisabledTools === 'function'
                    ? mods.tools.loadDisabledTools(localStorage) : new Set()),
                deferredTools: true,
                coreToolNames: mods.tools && Array.isArray(mods.tools.CORE_TOOL_NAMES)
                    ? mods.tools.CORE_TOOL_NAMES : null,
                toolPacks: mods.tools && Array.isArray(mods.tools.ON_DEMAND_TOOL_PACKS)
                    ? mods.tools.ON_DEMAND_TOOL_PACKS : null,
                maxIterations: options.maxIterations !== undefined
                    ? options.maxIterations : this._agentEffectiveRunLimits(meta).maxIterations,
                maxDurationMs: options.maxDurationMs !== undefined
                    ? options.maxDurationMs : this._agentEffectiveRunLimits(meta).maxDurationMs,
                maxRunTokens: options.maxRunTokens !== undefined
                    ? options.maxRunTokens : this._agentEffectiveRunLimits(meta).maxRunTokens,
                injectClock: this._agentBehavior().injectClock,
                customPrompt: this._agentBehavior().customPrompt,
            },
            ui,
            // What a remembered grant for an MCP server is bound to
            // (issue #16, round 4 ①): the count of tool-set changes on
            // record — raised by whichever page notices a change.
            mcpRevision: (server) => (this._agentMcp && typeof this._agentMcp.serverRevision === 'function'
                ? this._agentMcp.serverRevision(server) : undefined),
        });
        harnessRef = harness;
        harness._agentPanelTurnWaiters = [];
        this._agentRestoreTranscript(harness, restored);
        if (typeof harness.seedDeferredToolsFromTranscript === 'function') {
            const extra = [];
            const watchers = this._agentListWatchers ? this._agentListWatchers(id) : [];
            if (watchers.some((w) => this._isPageSession && this._isPageSession(w.session_id))) {
                const pagePack = mods.tools && Array.isArray(mods.tools.ON_DEMAND_TOOL_PACKS)
                    ? mods.tools.ON_DEMAND_TOOL_PACKS.find((p) => p.id === 'page_sessions') : null;
                if (pagePack) extra.push(...pagePack.tools);
            }
            harness.seedDeferredToolsFromTranscript(extra);
        }
        if (restored.last_usage && restored.last_usage.input_tokens > 0
            && (!restored.last_usage.model || !profile || restored.last_usage.model === profile.model)) {
            harness._lastInputTokens = restored.last_usage.input_tokens;
        }
        harness.sessionId = id;
        if (restored.goal) harness.goal = restored.goal;
        return { harness, profile };
    }

    async _agentActivate(id, meta, options = {}) {
        const lock = await this._agentAcquireSessionLock(id, options);
        if (!lock) {
            const unsupported = !!this._agentLockUnsupported;
            this._agentUpdateStatus(unsupported ? 'lock-unsupported' : 'lock-unavailable');
            if (unsupported) this.showMessageGuard(this._agentT('agent_lock_existing_unsupported'));
            else await this._agentShowLockedChat(id, meta);
            return false;
        }
        if (this._agentActivityTools) this._agentActivityTools.clear();
        this._agentSetActivity(null);
        const mods = this._agentMods();
        try {
            const { harness, profile } = await this._agentBuildHarness(id, meta, options);
            this._agentState.activeProfileId = profile ? profile.id : null;
            this._agentState.harness = harness;
            this._agentState.sessionId = id;
            this._agentState.sessionMeta = Object.assign({}, meta);
            // A withdrawal another page load could not complete is retried
            // now that there is a harness to do it (issue #16, round 3 ①).
            this._agentSettleMcpRevocations();
            if (this._agentState.draftMeta && this._agentState.draftMeta.id !== id) {
                this._agentState.draftMeta = null;
            }
            this._agentShowActiveChat(harness, meta);
            return true;
        } catch (e) {
            if (this._agentActivityTools) this._agentActivityTools.clear();
            this._agentSetActivity(null);
            this._agentReleaseSessionLock();
            this._agentUpdateStatus('storage-error');
            this.showMessageGuard(String((e && e.message) || e));
            return false;
        }
    }

    _agentShowActiveChat(harness, meta) {
        this._agentSetLocked(null);
        // Clear previous chat's composer text & staged attachments before restoring
        // the newly selected chat's draft so drafts never leak across chats/providers.
        const activeInput = document.getElementById('agentInput');
        if (activeInput) {
            activeInput.value = '';
            this._agentResizeInput(activeInput);
        }
        if (this._agentState) {
            this._agentState.attachments = [];
            this._agentRenderAttachments();
        }
        this._agentUpdateChatTitle(meta);
        this._agentRenderScopeBadge(harness.scope);
        this._agentRenderTranscript(harness.messages);
        this._agentRenderPlan(harness.state ? harness.state.plan : []);
        this._agentRenderGoal(harness.goal);
        this._agentUpdateStatus();
        this._agentRenderModels();
        this._agentRenderPermPill();
        this._agentRenderContextMeter();
        this._agentRenderWatchBadge();
        // It ended while another chat was on screen: say how.
        const finished = this._agentFinishedMap().get(harness.sessionId);
        if (finished) {
            this._agentFinishedMap().delete(harness.sessionId);
            this._agentShowOutcome(finished);
        }
        this._agentRenderSessionList();
        this._agentRenderAttention();
        this._agentSaveUiState();
        void this._agentRestoreDraftFor(harness.sessionId);
        const input = document.getElementById('agentInput');
        if (input) input.focus();
        if (this._agentCompactLayout()) this._agentToggleSessionSidebar(false);
    }

    // The transcript a reopened chat starts from. Replay brings results
    // written by older builds; the harness puts them into today's untrusted
    // form (issue #16 W8-05, review). One step of its own, so what a reopen
    // hands the model can be driven without a stored chat.
    _agentRestoreTranscript(harness, restored) {
        harness.messages = harness.adoptRestoredMessages(restored.messages);
        harness._messageSeqs = Array.isArray(restored.message_seqs)
            ? restored.message_seqs.slice() : harness.messages.map(() => null);
    }

    _agentCurrentHarness() {
        return this._agentState && this._agentState.harness;
    }

    // An MCP server's tool set changed. With a chat open its harness
    // withdraws the server's remembered grants and tells the UI. The process
    // outlives chats, though: with no chat open the grants sit in storage and
    // used to stay there for the next chat to load (issue #16, P3 review ⑥)
    // — so they are withdrawn where they live.
    //
    // Answers whether the grant is really gone. The client publishes the new
    // fingerprint only on true; on false (a piece missing, storage refusing
    // the write) the withdrawal stays on record as owed and is retried —
    // here, when a chat is activated, before a turn starts, and the next time
    // the server is used — while nothing runs on that server (issue #16,
    // round 3 ①). Answers once the withdrawal has had its result: it is
    // written under the lock every page shares for the rule table (round 4 ②).
    // `stillOwed` (issue #16, review round 5) comes from the client: whether
    // the withdrawal is still on record as owed. Both paths ask it before
    // anything is dropped and once more under the rules lock, so a debt
    // another page completed meanwhile is not collected a second time.
    // `debtKey` (issue #16, review round 21) names the debt; a note that it
    // was withdrawn already ends the matter (core.js resetServerPermissions,
    // _agentWithdrawServerGrants).
    async _agentOnMcpFingerprintChanged(server, stillOwed = null, debtKey = null) {
        // Every chat this page holds, not only the one on screen: a grant
        // given for this chat alone lives in its harness.
        const harnesses = this._agentLiveHarnesses();
        if (harnesses.length) {
            let done = true;
            for (const harness of harnesses) {
                try {
                    if ((await harness.resetServerPermissions(server, stillOwed, debtKey)) !== true) done = false;
                } catch (e) { done = false; }
            }
            return done;
        }
        return this._agentWithdrawServerGrants(server, stillOwed, debtKey);
    }

    // Completes the withdrawals the MCP client still owes (see mcp.js
    // settlePendingRevocations). Safe at any time: with nothing owed it only
    // reads the fingerprint table. Answers the servers still owed.
    async _agentSettleMcpRevocations() {
        if (!this._agentMcp || typeof this._agentMcp.settlePendingRevocations !== 'function') return [];
        try { return await this._agentMcp.settlePendingRevocations(); } catch (e) { return []; }
    }

    // Withdraw one server's persisted grants without an active harness.
    // Through the engine's own step (read, change, write, read back — the
    // one no other page comes between; issue #16, round 4 ②) and the harness
    // class (static — nothing on window.__omtAgent* beyond what the Makefile
    // lists). Read back: a save that did not land, or a table that cannot be
    // read at all, must not read as done. `debtKey` as in the harness
    // (issue #16, review round 21): a note of that very debt, read under the
    // lock, ends the matter; else the grants are dropped and the note taken
    // once the table has read back. Only on the step that has a lock.
    async _agentWithdrawServerGrants(server, stillOwed = null, debtKey = null) {
        const mods = this._agentMods();
        const perm = mods.perm;
        const Harness = mods.core && mods.core.AgentHarness;
        if (!perm || typeof perm.loadRules !== 'function' || typeof perm.saveRules !== 'function'
            || !Harness || typeof Harness.withdrawServerGrants !== 'function'
            || typeof Harness.serverGrantsWithdrawn !== 'function') return false;
        if (stillOwed && !stillOwed()) return true;
        const notes = !!(debtKey && typeof perm.readWithdrawn === 'function' && typeof perm.noteWithdrawn === 'function');
        let kept = false;
        let inEffect = false;
        const drop = (rules) => {
            if (stillOwed && !stillOwed()) {
                kept = true;
                return null;
            }
            if (notes && perm.readWithdrawn(localStorage)[server] === debtKey) {
                inEffect = true;
                return null;
            }
            return Harness.withdrawServerGrants(rules, server);
        };
        try {
            if (typeof perm.updateRules === 'function') {
                const out = await perm.updateRules(localStorage, drop,
                    // The note is taken only once the table read back shows the
                    // grants gone (issue #16, review round 22): it vouched for
                    // the write before, and a grant still on record left it.
                    notes ? (rules) => {
                        if (Harness.serverGrantsWithdrawn(rules, server) !== true) {
                            throw new Error("the server's grant is still on record after its withdrawal");
                        }
                        perm.noteWithdrawn(localStorage, server, debtKey);
                    } : null);
                return kept || inEffect
                    || (out.ok === true && Harness.serverGrantsWithdrawn(out.rules, server) === true);
            }
            perm.saveRules(localStorage, drop(perm.loadRules(localStorage)));
            return Harness.serverGrantsWithdrawn(perm.loadRules(localStorage), server) === true;
        } catch (e) {
            return false;
        }
    }

    // Load the user-ENABLED workspace plugins (§10.3) into one sandbox — one
    // worker of its own for each enabled plugin — and register their tools
    // (plugin_<name>_<tool>, risk mutating → ask).
    // Plugin prompts land in state.pluginPrompts for the system prompt.
    // Best-effort: a broken plugin skips with a console warning.
    //
    // Every load is numbered, and a newer load — another chat activation, a
    // root change, an unload — makes the earlier ones stale: what they are
    // fetching is for a chat or root that is no longer current, so a stale
    // load registers nothing, and the sandbox it started is ended at once
    // (issue #16, round 4 ⑤: it used to install its sandbox over the current
    // one when its loadPlugins returned last).
    // `via` (issue #16, review round 7): the load a workspace reload claimed
    // before it came here — { ticket, holds }. The reload and the loading are
    // then one load under one number (the loading used to claim a second of
    // its own). `holds` says whether the reload is still the current load of
    // the current chat: a chat closed while its sources are read stops the
    // loading with it.
    // The on-screen chat's plugin sandbox. Each chat has its own.
    get _agentPluginSandbox() {
        const harness = this._agentCurrentHarness();
        return (harness && harness.state && harness.state.pluginSandbox) || null;
    }

    async _agentLoadPlugins(registry, sharedState, via = null) {
        const ticket = via ? via.ticket : (sharedState.pluginLoadSeq = (sharedState.pluginLoadSeq || 0) + 1);
        const stale = () => sharedState.pluginLoadSeq !== ticket || !!(via && via.holds && !via.holds());
        sharedState.pluginPrompts = [];
        const wsMods = window.__omtAgentWorkspace;
        const sbMods = window.__omtAgentSandbox;
        const invoke = this._hostInvoke;
        const caps = this._agentCaps();
        if (!wsMods || !sbMods || typeof invoke !== 'function' || !caps.fs) return;
        if (!sbMods.sandboxSupported()) return;
        let workspace = null;
        // Resolved into a holder of this load's own (issue #16, review round
        // 9): resolveWorkspace writes the cache of the state it is given,
        // and this load may be stale by the time it answers — it used to
        // refresh the chat's cache, the file tools' root, from a load that
        // was already stale. The chat's cache gets the answer below, once
        // the load is still current and nothing refreshed the cache meanwhile.
        const seeded = { workspace: sharedState.workspace, resolvedAt: sharedState.workspaceResolvedAt, seq: sharedState.workspaceResolvedSeq };
        const holder = { workspace: seeded.workspace, workspaceResolvedAt: seeded.resolvedAt, workspaceResolvedSeq: seeded.seq };
        try {
            workspace = await wsMods.resolveWorkspace(invoke, holder);
        } catch (e) {
            // This load's own lookup failed (issue #16, review round 11). It
            // used to be back at once from here — past the look at the cache
            // the load takes just below: a file tool may have refreshed it to
            // the root the chat is on now while the lookup waited, and the
            // plugins of that root were never loaded (the chat was left with
            // none). That the cache was written meanwhile is told by the
            // write number (review round 12); whether the chat is on another
            // root, by the root itself (review round 12: every resolution of
            // the same root used to look like a move — a fresh answer object
            // each time — and a revalidation of the very root this load had
            // asked about sent the loading on against its own failure). The
            // root where it was: the failure stands, and nothing is asked
            // again of the shell that just refused. A load a newer one
            // superseded stops at the next look, as every load does.
            if ((sharedState.workspaceResolvedSeq || 0) === (seeded.seq || 0)) return;
            const startRoot = seeded.workspace ? seeded.workspace.root_id : null;
            const nowRoot = sharedState.workspace ? sharedState.workspace.root_id : null;
            if (nowRoot === startRoot) return;
            workspace = sharedState.workspace;
        }
        if (stale()) return;
        // The load's own answer, and the cache as others left it, are told
        // apart by the write number (issue #16, review round 12): object and
        // time missed a second confirmation of the same root — or of an empty
        // one, in the same clock tick — and it counted as no refresh at all.
        const refreshed = (holder.workspaceResolvedSeq || 0) !== (seeded.seq || 0);
        const cacheMoved = (sharedState.workspaceResolvedSeq || 0) !== (seeded.seq || 0);
        if (refreshed && !cacheMoved) {
            sharedState.workspace = holder.workspace;
            sharedState.workspaceResolvedAt = holder.workspaceResolvedAt;
            sharedState.workspaceResolvedSeq = holder.workspaceResolvedSeq;
        }
        // The root the chat's files are on is the one its cache holds now
        // (issue #16, review round 10). A file tool may have refreshed the
        // cache while this load waited for an answer it had asked for
        // earlier — about grants that were gone by then. The cache keeps
        // that newer root (above), and the load follows it. It used to go on
        // with its own answer: the plugins of a root the chat's files had
        // left were listed, loaded and committed.
        if (cacheMoved) workspace = sharedState.workspace;
        // The root this chat's plugins correspond to once the load for it is
        // complete: those enabled for it, or none. _agentWorkspaceReloaded
        // judges a grant change against this, not against the workspace
        // cache — which a file tool may have refreshed to the new root
        // before it looks (issue #16, round 4 ⑤).
        // Committed with the tools, the prompts and the sandbox (issue #16,
        // review round 9). It used to be written here, before anything was
        // read or loaded: a second reload to the same root then found
        // "nothing moved" and left early — retiring the first load, as every
        // newer load does (round 7) — and the chat was left with no plugins
        // at all.
        const rootId = workspace ? workspace.root_id : null;
        const commit = () => { if (!stale()) sharedState.pluginsRoot = rootId; };
        // Reading and loading takes time, and the chat's root may move on in
        // it — by a file tool's lookup, as above (issue #16, review round
        // 10). Nothing is committed for a root the chat has left by then:
        // such a load is dropped, nothing of it installed or registered, and
        // the loading starts over for the root the chat is on now — under
        // the same number, as it is still the current load. It used to
        // commit what it had read: the plugins, prompts and tools of one
        // root in a chat whose file tools worked on another. "Left" is a
        // change of the cache since this load settled it, to another root:
        // the same root read again is no move.
        const settled = { workspace: sharedState.workspace, resolvedAt: sharedState.workspaceResolvedAt, seq: sharedState.workspaceResolvedSeq };
        const left = () => (sharedState.workspaceResolvedSeq || 0) !== (settled.seq || 0)
            && (sharedState.workspace ? sharedState.workspace.root_id : null) !== rootId;
        const again = (sandbox) => {
            if (sandbox) sandbox.terminate();
            return this._agentLoadPlugins(registry, sharedState, via || { ticket, holds: null });
        };
        const enabled = this._agentPluginTable();
        if (!Object.keys(enabled).length) { commit(); return; }
        if (!workspace) { commit(); return; }
        try {
            const found = await wsMods.listPlugins(invoke, workspace.root_id);
            if (stale()) return;
            if (left()) return again(null);
            const candidates = found.filter((p) => Object.prototype.hasOwnProperty.call(
                enabled, this._agentPluginKey(rootId, p.dir)));
            if (!candidates.length) { commit(); return; }
            // Enabled means "this exact plugin.js": code edited or replaced
            // since (a git pull, a sync) is not what the user enabled, so it
            // stays off until it is enabled again (issue #16 W8-06).
            const sources = [];
            const wanted = [];
            for (const p of candidates) {
                const want = enabled[this._agentPluginKey(rootId, p.dir)];
                // The entry has to be the digest itself (review round 3): a
                // damaged table that holds `null` enables nothing, wherever
                // no hash can be computed included.
                if (!this._agentPluginDigest(want)) continue;
                // One plugin whose plugin.js cannot be read now skips itself;
                // the other enabled plugins still load (review round 3).
                let source;
                try {
                    source = await wsMods.readPluginSource(invoke, rootId, p.dir);
                } catch (e) {
                    console.warn('[agent] plugin source unreadable:', p.dir, e);
                    continue;
                }
                if (await this._agentPluginHash(source) !== want) continue;
                sources.push(source);
                // What a remembered grant for this plugin's tools is bound to
                // (issue #16, round 4 ③): this plugin.js, in this workspace.
                // A tool of the same name in another root, or of edited code,
                // is another implementation and answers to its own grant.
                wanted.push({ manifest: p, grantId: this._agentPluginKey(rootId, p.dir) + '@' + want });
            }
            if (stale()) return;
            if (left()) return again(null);
            if (!wanted.length) { commit(); return; }
            // One sandbox (one isolated frame) for all plugins, with a worker
            // of its own for each: loaded under its grant id, and called by it
            // — a call reaches the code of the plugin the user enabled, and
            // no other's (issue #16, review round 7: every plugin shared one
            // worker and its table on `self`, so any of them could answer for
            // another). The sandbox belongs to this chat, and sdk.call goes
            // through this chat's harness — on screen or not — so that a
            // plugin never acts under another chat's scope and permissions.
            if (sharedState.pluginSandbox) sharedState.pluginSandbox.terminate();
            const sandbox = new sbMods.Sandbox({
                onCall: (tool, args) => {
                    const harness = this._agentLiveHarnesses().find((h) => h.state === sharedState);
                    if (!harness) throw new Error('no active agent chat');
                    // Only an omitted argument is {} (review round 3 ⑥): a bad one must reach the argument check as is.
                    return harness.executeSandboxCall({ name: String(tool), input: args === undefined ? {} : args });
                },
                timeoutMs: 120000,
            });
            // Each enabled plugin loads into a worker of its own, under its
            // grant id. One that fails to load — a file that does not parse,
            // a worker that does not start — skips itself; the others load.
            // Not so one that runs out of time: that ends the whole frame,
            // every worker of it (Sandbox._post), and what the others had
            // loaded died with it. Nothing of a load whose frame ended is
            // installed or registered (issue #16, review round 9: the ones
            // that had loaded were registered on their metadata alone, with
            // no worker left to answer for them). The root is not committed
            // either: the next reload loads again.
            const frame = sandbox.frame();
            const loaded = await Promise.all(wanted.map(async (entry, index) => {
                try {
                    return { entry, defined: await sandbox.loadPlugins([sources[index]], 30000, entry.grantId) };
                } catch (e) {
                    console.warn('[agent] plugin load failed:', entry.manifest.name, e);
                    return { entry, defined: [] };
                }
            }));
            if (stale()) {
                sandbox.terminate();
                return;
            }
            if (left()) return again(sandbox);
            if (sandbox.ended(frame)) {
                console.warn('[agent] plugin load ran out of time: the sandbox ended, nothing of this load is registered');
                sharedState.pluginSandbox = null;
                return;
            }
            sharedState.pluginSandbox = sandbox;
            commit();
            // Register under the MANIFEST name the user enabled — and only
            // if the file defined exactly that name (M-1: a plugin must not
            // be able to hijack another plugin's remembered allow rules by
            // choosing a colliding definePlugin name). The worker hands over
            // no name two of the plugin's files both defined. A file that
            // defined nothing, another name, or more than its own registers
            // nothing: matching by name alone let the file of one enabled
            // plugin run under the name — and the grant id — of another
            // (issue #16, review round 5).
            for (const { entry, defined } of loaded) {
                const plugin = defined.length === 1 ? defined[0] : null;
                if (!plugin || plugin.name !== entry.manifest.name) {
                    console.warn('[agent] plugin.js does not define exactly the plugin it is enabled as — refusing:',
                        entry.manifest.name);
                    continue;
                }
                const manifest = entry.manifest;
                if (plugin.prompt) {
                    sharedState.pluginPrompts.push(String(plugin.prompt).slice(0, 4000));
                }
                for (const tool of plugin.tools || []) {
                    const safeTool = String(tool.name).replace(/[^a-z0-9_]/gi, '');
                    if (!safeTool) continue;
                    const full = 'plugin_' + manifest.name + '_' + safeTool;
                    try {
                        registry.register({
                            name: full,
                            grantId: entry.grantId,
                            description: '[plugin ' + manifest.name + '] ' + String(tool.description || ''),
                            risk: 'mutating', // plugin code is untrusted-by-default
                            timeout_ms: 125000,
                            input_schema: tool.input_schema,
                            // The sandbox that loaded this tool, held on to
                            // (issue #16, review round 5): a tool runs in the
                            // sandbox that registered it, and in no other —
                            // looked up by name at call time it reached
                            // whichever sandbox was installed by then.
                            // Routed by the grant id: to this plugin's worker.
                            run: async (args) => {
                                if (sharedState.pluginSandbox !== sandbox) throw new Error('plugin sandbox gone');
                                return await sandbox.callPlugin(manifest.name, safeTool, args || {}, 120000, entry.grantId);
                            },
                        });
                    } catch (e) {
                        console.warn('[agent] plugin tool collision:', full);
                    }
                }
            }
        } catch (e) {
            // The listing of the root's plugin directory refused, as a rule
            // (issue #16, review round 11) — the root may be gone. The load
            // is not simply off: a file tool may have moved the chat on to
            // another root while it waited, and the plugins of that root are
            // loaded then, as at the other looks above. The root where it
            // was: reported, and nothing more — not asked again. A load a
            // newer one superseded reports nothing (issue #16, review round
            // 12): its directory was refused for a root that is no longer
            // the chat's, and the load that replaced it answers for itself.
            if (!stale() && left()) return again(null);
            if (stale()) return;
            console.warn('[agent] plugin load failed:', e);
        }
    }

    // Plugin enablement is a decision about one source (issue #16 W8-06).
    // localStorage `omt_agent_plugins` maps "<root_id>/<dir>" to the sha256
    // of the plugin.js the user enabled: a plugin of the same name in another
    // workspace has another key, and changed code does not match its own
    // entry. Older builds stored {name: true} with no source at all, which
    // let any workspace's same-named plugin load unasked — such a table
    // names nothing that can be kept, so it reads as empty and the first
    // write replaces it (each plugin is enabled once more by hand).
    _agentPluginTable() {
        try {
            const parsed = JSON.parse(localStorage.getItem('omt_agent_plugins') || 'null');
            if (parsed && parsed.v === 2 && parsed.enabled && typeof parsed.enabled === 'object'
                && !Array.isArray(parsed.enabled)) {
                return parsed.enabled;
            }
        } catch (e) { /* unreadable: start over */ }
        return {};
    }

    // Whether something is on record that _agentPluginTable() cannot use:
    // what an older build wrote ({name: true}) or a damaged record. It
    // enables nothing, and after an update every plugin would be off with no
    // word why — so the settings page says so (review round 3). An empty
    // record, or a readable v2 table even with nothing enabled, is not stale.
    _agentPluginTableIsStale() {
        const raw = localStorage.getItem('omt_agent_plugins');
        if (!raw) return false;
        let parsed = null;
        try {
            parsed = JSON.parse(raw);
        } catch (e) {
            return true;
        }
        if (!parsed || typeof parsed !== 'object' || !Object.keys(parsed).length) return false;
        return !(parsed.v === 2 && parsed.enabled && typeof parsed.enabled === 'object'
            && !Array.isArray(parsed.enabled));
    }

    _agentPluginKey(rootId, dir) {
        return String(rootId) + '/' + String(dir);
    }

    // What an enabled entry is: the sha256 hex of the plugin.js the user
    // enabled. Nothing else counts, so a damaged table enables nothing.
    _agentPluginDigest(value) {
        return typeof value === 'string' && /^[0-9a-f]{64}$/.test(value);
    }

    async _agentPluginHash(text) {
        const subtle = (typeof crypto !== 'undefined' && crypto && crypto.subtle) || null;
        if (!subtle) return null; // cannot vouch for the content → nothing is enabled
        const digest = await subtle.digest('SHA-256', new TextEncoder().encode(String(text)));
        return Array.from(new Uint8Array(digest), (b) => b.toString(16).padStart(2, '0')).join('');
    }

    _agentPluginSetEnabled(rootId, dir, hash) {
        const enabled = this._agentPluginTable();
        const key = this._agentPluginKey(rootId, dir);
        if (hash) enabled[key] = hash;
        else delete enabled[key];
        localStorage.setItem('omt_agent_plugins', JSON.stringify({ v: 2, enabled }));
    }

    // The note about a table an older build left (see _agentPluginTableIsStale)
    // goes with the first write — which is a v2 table — right away: it used
    // to stay until the list was drawn again (issue #16, round 4 ⑥).
    _agentPluginsStaleNoteGone(box) {
        const note = box.querySelector('.agent-plugins-stale-note');
        if (note) note.remove();
    }

    async _agentRenderGrants() {
        const box = document.getElementById('agentWsBox');
        const invoke = this._hostInvoke;
        const caps = this._agentCaps();
        const mobileShell = !!(this._shellInfo && this._shellInfo.mobile_shell === true);
        if (!box) return;
        if (typeof invoke !== 'function' || !caps.fs) {
            box.textContent = this._agentT('agent_ws_need_omtn');
            return;
        }
        box.textContent = this._agentT('agent_settings_loading');
        try {
            const res = await invoke('agent_fs_grant_list', {});
            const grants = Array.isArray(res) ? res : ((res && res.grants) || []);
            box.textContent = '';
            if (!grants.length) {
                box.textContent = this._agentT('agent_ws_none');
                return;
            }
            for (const g of grants) {
                const row = document.createElement('div');
                row.className = 'agent-resource-card';
                const info = document.createElement('div');
                info.className = 'agent-resource-card-main';
                const path = document.createElement('strong');
                path.className = 'agent-resource-card-name';
                path.textContent = g.path || g.root_id || '';
                info.appendChild(path);
                const mode = document.createElement('span');
                mode.className = 'agent-resource-card-detail';
                mode.textContent = g.mode === 'read_write'
                    ? this._agentT('agent_ws_mode_read_write')
                    : this._agentT('agent_ws_mode_read');
                info.appendChild(mode);
                row.appendChild(info);
                if (!mobileShell) {
                    const actions = document.createElement('div');
                    actions.className = 'agent-resource-card-actions';
                    const rm = document.createElement('button');
                    rm.type = 'button';
                    rm.className = 'modal-btn danger';
                    rm.setAttribute('data-agent-settings-control', 'true');
                    rm.setAttribute('aria-label', this._agentT('agent_ws_remove') + ': ' + (g.path || g.root_id));
                    rm.textContent = this._agentT('agent_ws_remove');
                    rm.addEventListener('click', async () => {
                        if (this._agentSettingsBusy) return;
                        const confirmed = await this._agentSettingsConfirmResourceRemoval(
                            g.path || g.root_id, 'agent_ws');
                        if (!confirmed) return;
                        this._agentSettingsSetBusy(true);
                        this._agentSettingsSetSectionStatus('agentWsStatus',
                            this._agentT('agent_settings_waiting_native'), 'pending');
                        try {
                            await invoke('agent_fs_grant_remove', { root_id: g.root_id });
                        } catch (e) {
                            const msg = String((e && e.message) || e);
                            this._agentSettingsSetBusy(false);
                            if (msg.includes('confirmation required')) {
                                this._agentSettingsSetSectionStatus('agentWsStatus',
                                    this._agentT('agent_settings_confirmation_pending'), 'pending');
                                return;
                            }
                            this.showMessageGuard(msg);
                            this._agentSettingsSetSectionStatus('agentWsStatus', msg, 'error');
                            return;
                        }
                        this._agentSettingsSetBusy(false);
                        this._agentSettingsSetSectionStatus('agentWsStatus',
                            this._agentT('agent_settings_saved'), 'success');
                        await this._agentRenderGrants();
                        await this._agentPluginsAfterGrantChange();
                    });
                    actions.appendChild(rm);
                    row.appendChild(actions);
                }
                box.appendChild(row);
            }
        } catch (e) {
            box.textContent = this._agentT('agent_ws_load_failed');
            this._agentSettingsSetSectionStatus('agentWsStatus',
                this._agentT('agent_ws_load_failed'), 'error');
        }
    }

    _agentSettingsSetSectionStatus(id, text, kind) {
        const el = document.getElementById(id);
        if (!el) return;
        el.textContent = text || '';
        el.className = 'agent-settings-status' + (kind ? ' ' + kind : '');
    }

    async _agentSettingsConfirmResourceRemoval(name, kind) {
        const p = document.createElement('p');
        p.textContent = this._agentT('agent_resource_remove_body', { name });
        const result = await this._agentModal(this._agentT(kind === 'agent_mcp'
            ? 'agent_mcp_remove_title' : 'agent_ws_remove_title'), [p], [
            { label: this._agentT('agent_resource_remove_confirm'), value: true, kind: 'danger' },
            { label: this._agentT('agent_settings_keep_editing'), value: false, kind: 'primary' },
        ]);
        return result === true;
    }

    async _agentRenderMcpServers() {
        const box = document.getElementById('agentMcpBox');
        const invoke = this._hostInvoke;
        const caps = this._agentCaps();
        if (!box) return;
        if (typeof invoke !== 'function' || !caps.mcp) {
            box.textContent = this._agentT('agent_mcp_need_omtn');
            return;
        }
        box.textContent = this._agentT('agent_settings_loading');
        const mods = this._agentMods();
        let servers = [];
        try {
            servers = await this._agentMcpList(mods, invoke);
        } catch (e) {
            box.textContent = this._agentT('agent_mcp_load_failed');
            this._agentSettingsSetSectionStatus('agentMcpStatus',
                this._agentT('agent_mcp_load_failed'), 'error');
            return;
        }
        box.textContent = '';
        if (!servers.length) {
            box.textContent = this._agentT('agent_mcp_none');
            return;
        }
        for (const s of servers) {
            const row = document.createElement('div');
            row.className = 'agent-resource-card';
            const info = document.createElement('div');
            info.className = 'agent-resource-card-main';
            const name = document.createElement('strong');
            name.className = 'agent-resource-card-name';
            name.textContent = s.name || '';
            info.appendChild(name);
            const command = document.createElement('code');
            command.className = 'agent-resource-card-detail';
            command.textContent = s.command || '';
            info.appendChild(command);
            row.appendChild(info);
            const actions = document.createElement('div');
            actions.className = 'agent-resource-card-actions';
            const rm = document.createElement('button');
            rm.type = 'button';
            rm.className = 'modal-btn danger';
            rm.setAttribute('data-agent-settings-control', 'true');
            rm.setAttribute('aria-label', this._agentT('agent_ws_remove') + ': ' + (s.name || ''));
            rm.textContent = this._agentT('agent_mcp_remove');
            rm.addEventListener('click', async () => {
                if (this._agentSettingsBusy) return;
                const confirmed = await this._agentSettingsConfirmResourceRemoval(s.name, 'agent_mcp');
                if (!confirmed) return;
                this._agentSettingsSetBusy(true);
                this._agentSettingsSetSectionStatus('agentMcpStatus',
                    this._agentT('agent_settings_waiting_native'), 'pending');
                try {
                    await invoke('agent_mcp_registry_remove', { name: s.name });
                } catch (e) {
                    const msg = String((e && e.message) || e);
                    this._agentSettingsSetBusy(false);
                    if (msg.includes('confirmation required')) {
                        this._agentSettingsSetSectionStatus('agentMcpStatus',
                            this._agentT('agent_settings_confirmation_pending'), 'pending');
                        return;
                    }
                    this.showMessageGuard(msg);
                    this._agentSettingsSetSectionStatus('agentMcpStatus', msg, 'error');
                    return;
                }
                this._agentSettingsSetBusy(false);
                this._agentSettingsSetSectionStatus('agentMcpStatus',
                    this._agentT('agent_settings_saved'), 'success');
                await this._agentRenderMcpServers();
            });
            const edit = document.createElement('button');
            edit.type = 'button';
            edit.className = 'modal-btn osan-edit-server';
            edit.textContent = this._agentT('osan_edit_mcp');
            edit.onclick = () => box.openEditor(s);
            actions.append(edit, rm);
            row.appendChild(actions);
            box.appendChild(row);
        }
    }

    async _agentMcpList(mods, invoke) {
        // Lightweight path that works before any manager exists.
        if (this._agentMcp) return await this._agentMcp.listRegistry();
        const res = await invoke('agent_mcp_registry_list', {});
        return Array.isArray(res) ? res : ((res && res.servers) || []);
    }

    async _agentAddMcpServer() {
        const invoke = this._hostInvoke;
        if (typeof invoke !== 'function') {
            this._agentSettingsSetSectionStatus('agentMcpStatus',
                this._agentT('agent_mcp_need_omtn'), 'error');
            return false;
        }
        if (this._agentSettingsBusy) return false;
        const name = (document.getElementById('agentMcpName').value || '').trim();
        const command = (document.getElementById('agentMcpCommand').value || '').trim();
        const argsRaw = (document.getElementById('agentMcpArgs').value || '').trim();
        const envRaw = (document.getElementById('agentMcpEnv').value || '').trim();
        if (!name || !command) {
            this.showMessageGuard(this._agentT('agent_mcp_need_name_cmd'));
            this._agentSettingsSetSectionStatus('agentMcpStatus',
                this._agentT('agent_mcp_need_name_cmd'), 'error');
            return false;
        }
        const editor = document.getElementById('agentMcpName').closest('.agent-mcp-form');
        let args = argsRaw ? argsRaw.split(/\s+/) : [];
        if (argsRaw.startsWith('[')) {
            try { args = JSON.parse(argsRaw); } catch { args = null; }
            if (!Array.isArray(args) || args.some(arg => typeof arg !== 'string')) {
                this._agentSettingsSetSectionStatus('agentMcpStatus', this._agentT('osan_bad_args'), 'error');
                return false;
            }
        }
        let env = null;
        if (envRaw) {
            try { env = JSON.parse(envRaw); } catch (e) {
                this.showMessageGuard(this._agentT('agent_mcp_bad_env'));
                this._agentSettingsSetSectionStatus('agentMcpStatus',
                    this._agentT('agent_mcp_bad_env'), 'error');
                return false;
            }
            if (!env || typeof env !== 'object' || Array.isArray(env)) {
                this.showMessageGuard(this._agentT('agent_mcp_bad_env'));
                this._agentSettingsSetSectionStatus('agentMcpStatus',
                    this._agentT('agent_mcp_bad_env'), 'error');
                return false;
            }
        }
        this._agentSettingsSetBusy(true);
        this._agentSettingsSetSectionStatus('agentMcpStatus',
            this._agentT('agent_settings_waiting_native'), 'pending');
        try {
            const result = await invoke('agent_mcp_registry_add', { // native confirm
                name,
                command,
                args,
                ...(editor?.cwd != null ? {cwd: editor.cwd} : {}),
                env: env || {},
            });
            if (result && result.error) throw new Error(String(result.error));
        } catch (e) {
            const msg = String((e && e.message) || e);
            this._agentSettingsSetBusy(false);
            if (msg.includes('confirmation required')) {
                // Keep every field intact. Native confirmation is deliberately
                // one-shot; after approval the user presses Add again.
                this._agentSettingsSetSectionStatus('agentMcpStatus',
                    this._agentT('agent_settings_confirmation_pending'), 'pending');
                return false;
            }
            this.showMessageGuard(msg);
            this._agentSettingsSetSectionStatus('agentMcpStatus', msg, 'error');
            return false;
        }
        this._agentSettingsSetBusy(false);
        editor?.closeEditor();
        this._agentSettingsSetSectionStatus('agentMcpStatus',
            this._agentT('agent_settings_saved'), 'success');
        await this._agentRenderMcpServers();
        return true;
    }

    // Whether the list this row was drawn into is gone from the page
    // (issue #16, review round 5). The settings page is drawn again as a
    // whole (see _agentRenderAgentSettingsInto): that leaves the old box out
    // of the document with its checkboxes still in it — "the row is still in
    // the box" then says nothing. Known by the id that page gives the box: a
    // box of that id in the document that is not this one, or none at all
    // any more. A box without that id says nothing.
    _agentPluginBoxGone(box) {
        const live = typeof document !== 'undefined' ? document.getElementById('agentPluginBox') : null;
        if (live) return live !== box;
        return !!(box && box.id === 'agentPluginBox' && !box.isConnected);
    }

    async _agentRenderPlugins(box) {
        const wsMods = window.__omtAgentWorkspace;
        const invoke = this._hostInvoke;
        if (!box) return;
        if (!wsMods || typeof invoke !== 'function' || !this._agentCaps().fs) {
            box.textContent = this._agentT('agent_ws_need_omtn');
            return;
        }
        // Each drawing of this box is numbered (issue #16, review round 5).
        // Two can be under way at once — the workspace moved, the page was
        // drawn again — and each waits for reads and digests; the earlier one
        // used to append its rows, drawn for the root that was current when
        // it started, to the list the later one had just drawn. A drawing a
        // newer one superseded stops where it is, and rows go into the box
        // only once they are all there.
        const ticket = box._agentPluginRender = (box._agentPluginRender || 0) + 1;
        const stale = () => box._agentPluginRender !== ticket;
        let plugins = [];
        let rootId = null;
        try {
            const ws = await wsMods.resolveWorkspace(invoke, null);
            if (ws) {
                rootId = ws.root_id;
                plugins = await wsMods.listPlugins(invoke, rootId);
            }
        } catch (e) { /* fall through to empty list */ }
        if (stale()) return;
        // A record that enables nothing (see _agentPluginTableIsStale) is
        // said here, above the rows; the note goes with the first write.
        const staleTable = this._agentPluginTableIsStale();
        const nodes = [];
        if (staleTable) {
            const note = document.createElement('div');
            note.className = 'agent-field-hint agent-plugins-stale-note';
            note.textContent = this._agentT('agent_plugins_stale');
            nodes.push(note);
        }
        if (!plugins.length) {
            nodes.push(document.createTextNode(this._agentT('agent_plugins_none')));
            box.replaceChildren(...nodes);
            return;
        }
        // Enabled = an entry for THIS workspace and directory whose hash is
        // the plugin.js on disk now (issue #16 W8-06) — so each source is
        // read here to hash it, the same way _agentLoadPlugins decides.
        //
        // One reading per row (issue #16, review round 3 ④): the hash the
        // checkbox stands for and the text "View source" shows are the same
        // content, of the same root and directory the row was drawn for. The
        // view used to resolve the workspace and read the file again, so it
        // could show another file than the one being enabled, and cut long
        // sources without saying so. Enabling re-reads the file and vouches
        // for what is on disk now — only if that is still what the row shows.
        const enabled = this._agentPluginTable();
        for (const p of plugins) {
            const key = this._agentPluginKey(rootId, p.dir);
            const listed = Object.prototype.hasOwnProperty.call(enabled, key);
            let source = null;
            try {
                source = await wsMods.readPluginSource(invoke, rootId, p.dir);
            } catch (e) { source = null; }
            const hash = source === null ? null : await this._agentPluginHash(source);
            if (stale()) return;
            const row = document.createElement('div');
            row.className = 'agent-modal-row';
            const check = document.createElement('input');
            check.type = 'checkbox';
            const current = !!(hash && listed && enabled[key] === hash);
            check.checked = current;
            // What has to still hold when the handler gets round to writing
            // (issue #16, round 4 ⑥ and review round 5): the user has not
            // unchecked again, the row is still in a list that is still on
            // the page and has not been drawn again, and — looked up at that
            // time — the workspace is still the root the row was drawn for.
            const holds = () => !!check.checked && box.contains(check) && !stale() && !this._agentPluginBoxGone(box);
            check.addEventListener('change', async () => {
                if (!check.checked) {
                    this._agentPluginSetEnabled(rootId, p.dir, null);
                    this._agentPluginsStaleNoteGone(box);
                    this._agentFlashNotice(box, this._agentT('agent_plugins_reload_hint'));
                    return;
                }
                if (hash === null || source === null) {
                    // No readable plugin.js to vouch for: nothing can be stored.
                    check.checked = false;
                    this._agentFlashNotice(box, this._agentT('agent_plugins_unreadable'));
                    return;
                }
                let now = null;
                try {
                    now = await wsMods.readPluginSource(invoke, rootId, p.dir);
                } catch (e) { now = null; }
                const nowHash = now === null ? null : await this._agentPluginHash(now);
                // The click was a while ago (issue #16, round 4 ⑥): the user
                // may have unchecked again meanwhile — that later decision
                // stands — or the list was drawn again and this row is gone.
                if (!holds()) return;
                // A grant change may have moved the workspace to another root
                // meanwhile (round 5): the row shows a plugin that is no
                // longer the workspace's. Nothing is written for it; the list
                // is drawn again for the root that is current.
                let nowRoot = null;
                try {
                    nowRoot = (await wsMods.resolveWorkspace(invoke, null) || {}).root_id || null;
                } catch (e) { nowRoot = null; }
                if (!holds()) return;
                if (nowRoot !== rootId) {
                    check.checked = false;
                    await this._agentRenderPlugins(box);
                    return;
                }
                if (nowHash !== hash) {
                    // Changed since this row was drawn: not enabled. The row
                    // is drawn again for the current file, to view and enable.
                    check.checked = false;
                    await this._agentRenderPlugins(box);
                    this._agentFlashNotice(box, this._agentT('agent_plugins_changed'));
                    return;
                }
                this._agentPluginSetEnabled(rootId, p.dir, hash);
                this._agentPluginsStaleNoteGone(box);
                this._agentFlashNotice(box, this._agentT('agent_plugins_reload_hint'));
            });
            // Say why a plugin is off when that needs saying: its code changed
            // since it was enabled, or its plugin.js cannot be checked.
            const note = listed && hash && !current ? 'agent_plugins_changed' : (!hash ? 'agent_plugins_unreadable' : '');
            if (note) {
                const hint = document.createElement('span');
                hint.className = 'agent-field-hint';
                hint.textContent = this._agentT(note);
                row.appendChild(hint);
            }
            row.appendChild(check);
            const label = document.createElement('span');
            label.textContent = p.name + ' — ' + (p.description || '');
            row.appendChild(label);
            const view = document.createElement('button');
            view.className = 'modal-btn';
            view.textContent = this._agentT('agent_plugins_view');
            view.addEventListener('click', () => {
                if (source === null) {
                    this._agentFlashNotice(box, this._agentT('agent_plugins_unreadable'));
                    return;
                }
                // The content this row's checkbox stands for, complete: long
                // sources page through the same review block the permission
                // dialog uses instead of being cut.
                this._agentModal(p.name + ' · plugin.js',
                    this._agentPermTextNodes(source, { className: 'agent-perm-args' }),
                    [{ label: 'OK', value: true, kind: 'primary' }])
                    .catch(() => { /* dismissed with the chat */ });
            });
            row.appendChild(view);
            nodes.push(row);
        }
        if (stale()) return;
        box.replaceChildren(...nodes);
    }

    _agentFlashNotice(box, text) {
        const notice = document.createElement('div');
        notice.className = 'agent-notice';
        notice.textContent = text;
        box.appendChild(notice);
        setTimeout(() => notice.remove(), 4000);
    }

    async _agentAddGrant() {
        const invoke = this._hostInvoke;
        if (typeof invoke !== 'function') {
            this._agentSettingsSetSectionStatus('agentWsStatus',
                this._agentT('agent_ws_need_omtn'), 'error');
            return false;
        }
        if (this._agentSettingsBusy) return false;
        const pathInput = document.createElement('input');
        pathInput.type = 'text';
        pathInput.id = 'agentGrantPathInput';
        pathInput.className = 'agent-text-input';
        pathInput.placeholder = this._agentT('agent_ws_path_placeholder');
        pathInput.autocomplete = 'off';
        pathInput.spellcheck = false;
        if (this._agentGrantDraft) pathInput.value = this._agentGrantDraft.path || '';
        const pathLabel = document.createElement('label');
        pathLabel.className = 'agent-modal-label';
        pathLabel.setAttribute('for', pathInput.id);
        pathLabel.textContent = this._agentT('agent_ws_path_label');
        const pathHint = document.createElement('div');
        pathHint.className = 'agent-field-hint';
        pathHint.textContent = this._agentT('agent_ws_path_hint');
        const modeSelect = document.createElement('select');
        modeSelect.id = 'agentGrantModeInput';
        modeSelect.className = 'agent-select agent-settings-select omt-dd';
        for (const [value, labelKey] of [
            ['read_write', 'agent_ws_mode_read_write'],
            ['read', 'agent_ws_mode_read'],
        ]) {
            const opt = document.createElement('option');
            opt.value = value;
            opt.textContent = this._agentT(labelKey);
            modeSelect.appendChild(opt);
        }
        if (this._agentGrantDraft && this._agentGrantDraft.mode) {
            modeSelect.value = this._agentGrantDraft.mode;
        }
        const modeLabel = document.createElement('label');
        modeLabel.className = 'agent-modal-label';
        modeLabel.setAttribute('for', modeSelect.id);
        modeLabel.textContent = this._agentT('agent_ws_mode_label');
        const answer = await this._agentModal(
            this._agentT('agent_ws_add_title'),
            [pathLabel, pathInput, pathHint, modeLabel, modeSelect],
            [
                { label: this._agentT('agent_ws_add'), value: true, kind: 'primary' },
                { label: this._agentT('agent_settings_keep_editing'), value: false },
            ],
        );
        const path = pathInput.value.trim();
        if (answer !== true || !path) {
            if (answer === true && !path) {
                this._agentGrantDraft = null;
                this._agentSettingsSetSectionStatus('agentWsStatus',
                    this._agentT('agent_ws_path_required'), 'error');
            } else if (answer !== true) {
                this._agentGrantDraft = null;
            }
            return false;
        }
        const mode = modeSelect.value === 'read' ? 'read' : 'read_write';
        this._agentGrantDraft = { path, mode };
        this._agentSettingsSetBusy(true);
        this._agentSettingsSetSectionStatus('agentWsStatus',
            this._agentT('agent_settings_waiting_native'), 'pending');
        try {
            await invoke('agent_fs_grant_add', { path, mode }); // native confirm
        } catch (e) {
            const msg = String((e && e.message) || e);
            this._agentSettingsSetBusy(false);
            if (msg.includes('confirmation required')) {
                this._agentSettingsSetSectionStatus('agentWsStatus',
                    this._agentT('agent_settings_confirmation_pending'), 'pending');
                return false;
            }
            this.showMessageGuard(msg);
            this._agentSettingsSetSectionStatus('agentWsStatus', msg, 'error');
            return false;
        }
        this._agentSettingsSetBusy(false);
        this._agentGrantDraft = null;
        this._agentSettingsSetSectionStatus('agentWsStatus',
            this._agentT('agent_settings_saved'), 'success');
        await this._agentRenderGrants();
        await this._agentPluginsAfterGrantChange();
        return true;
    }

    // After a directory was granted or removed: a chat that is open reloads
    // its plugins if the workspace moved (below). The settings page lists the
    // plugins of the current workspace whoever is open — it used to follow a
    // grant change only with a chat open, while it can be used without one
    // (issue #16, review round 5).
    async _agentPluginsAfterGrantChange() {
        const harnesses = this._agentLiveHarnesses().filter((harness) => harness.state);
        if (harnesses.length) {
            await Promise.all(harnesses.map((harness) => this._agentWorkspaceReloaded(harness)));
            return;
        }
        const box = typeof document !== 'undefined' ? document.getElementById('agentPluginBox') : null;
        if (box) await this._agentRenderPlugins(box);
    }

    // A grant change can move the workspace to another root (the first
    // read-write grant in path order wins). The active chat's plugins belong
    // to the root it was opened with (§10.3), and the workspace context is
    // cached in its state: reloaded on a grant change used to cover AGENTS.md
    // and skills only, while the old root's plugin tools, prompts and sandbox
    // stayed in the chat (issue #16, review round 3 ③). Now a chat that
    // moved to another root drops them and loads what is enabled for the new
    // one. An in-flight turn is not interrupted: its next model request sees
    // the new tool list, and a call to a dropped tool fails as unknown.
    //
    // "Where it was" is the root the plugins were loaded for, as the load
    // recorded it (pluginsRoot) — not the workspace cache, which a file tool
    // may already have refreshed to the new root, making the move invisible
    // here (issue #16, round 4 ⑤).
    async _agentWorkspaceReloaded(harness) {
        const state = harness.state;
        // This reload claims the load sequence at its entry (issue #16,
        // review round 7): every reload is a load of its own — two reloads
        // of one chat used to read the same number and neither retired the
        // other — and one that began earlier stops being current the moment
        // a later one begins, also when that one leaves early because the
        // root did not move. The chat is known by its shared state (one per
        // activation): the reload acts only while a harness with that state
        // is the current one — another chat activated in the meantime, or
        // the chat closed and none at all in between, stops it (it used to
        // go on with no chat open, and to unload and load for a chat that
        // was left).
        const ticket = state.pluginLoadSeq = (state.pluginLoadSeq || 0) + 1;
        const holds = () => {
            return state.pluginLoadSeq === ticket
                && this._agentLiveHarnesses().some((live) => live.state === state);
        };
        if (!holds()) return false;
        const before = state.pluginsRoot === undefined ? null : state.pluginsRoot;
        // Read first, commit after. The context is awaited, and a read that
        // returned late used to write the chat's file-tool root and prompt
        // context back to what it had seen — over a newer reload's result —
        // before anyone looked whether it was still current.
        //
        // The cache is noted when the read begins (issue #16, review round
        // 11). The read asks for the root, then reads that root's files; a
        // file tool's lookup in that wait may refresh the cache — to the root
        // the chat's files are on now — and nothing in that makes this load
        // stale. The read came back with the root it had asked for earlier
        // and was written over it, with a fresh time: the plugins were then
        // loaded for a root the chat's files had left. What the wait
        // refreshed is kept, and the plugins are loaded for that root. The
        // prompt context (AGENTS.md, skills) is what was read, as before.
        const atRead = { workspace: state.workspace, resolvedAt: state.workspaceResolvedAt, seq: state.workspaceResolvedSeq };
        const context = await this._agentReadWorkspaceContext();
        if (!holds()) return false;
        const refreshed = { workspace: state.workspace, resolvedAt: state.workspaceResolvedAt, seq: state.workspaceResolvedSeq };
        // A write of the cache during the wait is told by its number (issue
        // #16, review round 12): object and time said nothing of a second
        // confirmation of the same root — nor of an empty one answered twice
        // within one clock tick — and the answer the read had asked for was
        // written over a newer one all the same.
        const moved = (refreshed.seq || 0) !== (atRead.seq || 0);
        state.workspace = null; // the resolveWorkspace cache, replaced by what was read
        this._agentKeepWorkspaceContext(state, context);
        if (moved) {
            state.workspace = refreshed.workspace;
            state.workspaceResolvedAt = refreshed.resolvedAt;
            state.workspaceResolvedSeq = refreshed.seq;
        }
        const after = state.workspace ? state.workspace.root_id : null;
        if (before === after) return false;
        this._agentUnloadPlugins(harness);
        await this._agentLoadPlugins(harness.registry, state, { ticket, holds });
        // The settings page lists the plugins of the current workspace; it
        // just moved, so the list is redrawn (issue #16, round 4 ⑤).
        const pluginBox = typeof document !== 'undefined' ? document.getElementById('agentPluginBox') : null;
        if (pluginBox) void this._agentRenderPlugins(pluginBox);
        return true;
    }

    // `retire`: the chat is let go, so a load still under way for it finds
    // itself superseded. A reload unloads under its own number instead.
    _agentUnloadPlugins(harness, { retire = false } = {}) {
        if (!harness || !harness.registry || !harness.registry.tools || !harness.state) return;
        if (retire) harness.state.pluginLoadSeq = (harness.state.pluginLoadSeq || 0) + 1;
        for (const name of [...harness.registry.tools.keys()]) {
            if (name.indexOf('plugin_') === 0) harness.registry.tools.delete(name);
        }
        harness.state.pluginPrompts = [];
        harness.state.pluginsRoot = null;
        if (harness.state.pluginSandbox) harness.state.pluginSandbox.terminate();
        harness.state.pluginSandbox = null;
    }

    // Prefetch the workspace context (AGENTS.md + skills layer 1) into the
    // shared state so _systemPrompt can read it synchronously. Best-effort:
    // without omtn/fs the tools are absent and this stays null.
    async _agentLoadWorkspaceContext(sharedState) {
        this._agentKeepWorkspaceContext(sharedState, await this._agentReadWorkspaceContext());
    }

    // The context, read and nothing else: null when there is nothing to read
    // it with (no omtn/fs), so that a caller may commit it only once it is
    // still entitled to (issue #16, review round 7).
    async _agentReadWorkspaceContext() {
        const mods = window.__omtAgentWorkspace;
        const invoke = this._hostInvoke;
        const caps = this._agentCaps();
        if (!mods || typeof invoke !== 'function' || !caps.fs) return null;
        try {
            return await mods.loadWorkspaceContext(invoke);
        } catch (e) {
            return { workspace: null, skills: [], agents_md: null, error: String((e && e.message) || e) };
        }
    }

    _agentKeepWorkspaceContext(sharedState, ctx) {
        if (!ctx) return;
        sharedState.workspaceCtx = ctx;
        sharedState.workspace = ctx.workspace; // tools resolveWorkspace cache
        sharedState.workspaceResolvedAt = Date.now();
        // One numbered write, as every other (issue #16, review round 12):
        // a commit of this answer is seen even where it lands in the same
        // clock tick as the write it follows — the number, not the time,
        // tells the writes apart.
        sharedState.workspaceResolvedSeq = (sharedState.workspaceResolvedSeq || 0) + 1;
    }

    async _agentEnsureSessionPersisted(harness, initialText) {
        const state = this._agentState;
        const id = harness && harness.sessionId;
        if (!state || !harness || !id || !this._agentStore) return false;
        if (harness._agentSessionPersisted) return true;
        const draft = state.draftMeta && state.draftMeta.id === id;
        const now = Date.now();
        if (draft) {
            const meta = Object.assign({}, state.draftMeta, {
                title: state.draftMeta.title || this._agentSeedTitle(initialText),
                title_source: state.draftMeta.title_source || 'seed',
                preview: this._agentMetaPreview(initialText),
                updated_at: now,
            });
            await this._agentStore.putMeta(meta);
            // session_meta is intentionally written with the first message,
            // alongside the first metadata row, so an abandoned draft leaves
            // no persistent chat behind.
            if (typeof harness.startSession === 'function') await harness.startSession(id);
            state.sessionMeta = meta;
            state.draftMeta = null;
            state.sessions = (state.sessions || []).filter((m) => m.id !== id).concat([meta]);
        } else {
            const updated = await this._agentUpdateMeta(id, {
                preview: this._agentMetaPreview(initialText),
                updated_at: now,
                // The user goes on with a scheduled run: it is their chat
                // now, and no longer cleared away with old runs.
                ...(state.sessionMeta && state.sessionMeta.schedule_id ? { schedule_id: null } : {}),
            });
            if (!updated) return false;
            state.sessionMeta = updated;
        }
        harness._agentSessionPersisted = true;
        this._agentUpdateChatTitle(state.sessionMeta || state.draftMeta);
        this._agentRenderSessionList();
        return true;
    }

    // Generate a title after the first completed turn without blocking send.
    async _agentMaybeGenerateTitle(harness, initialText) {
        if (!harness || typeof harness.generateTitle !== 'function' || !this._agentStore) return false;
        const id = harness.sessionId;
        if (!id) return false;
        let meta = await this._agentStore.getMeta(id);
        if (!meta || meta.title_source === 'manual' || meta.title_source === 'auto') return false;
        try {
            const title = await harness.generateTitle({});
            if (!title) return false;
            // Re-read after the independent request: a rename or delete may
            // have happened while the title request was in flight.
            meta = await this._agentStore.getMeta(id);
            if (!meta || meta.title_source === 'manual' || meta.title_source === 'auto') return false;
            const updated = await this._agentUpdateMeta(id, {
                title: String(title).trim().slice(0, 120),
                title_source: 'auto',
                updated_at: Date.now(),
            });
            if (!updated) return false;
            if (this._agentState && this._agentState.sessionId === id) {
                this._agentState.sessionMeta = updated;
                this._agentUpdateChatTitle(updated);
                this._agentRenderSessionList();
            }
            return true;
        } catch (e) {
            // The seed title remains usable when title generation fails or is
            // cancelled. This is a secondary UX improvement, never a turn
            // failure.
            return false;
        }
    }

    async _agentSend() {
        const input = document.getElementById('agentInput');
        if (!input) return;
        const text = input.value.trim();
        const staged = (this._agentState && this._agentState.attachments) || [];
        if ((!text && !staged.length) || this._agentSendBusy) return;
        // A file still being read would be left out of the message silently.
        if (staged.some((item) => item.reading)) {
            this.showMessageGuard(this._agentT('agent_attach_reading'));
            return;
        }
        this._agentCloseSlashMenu();
        this._agentSendBusy = true;
        try {
            return await this._agentWithSessionOperation(() => this._agentSendUnlocked(input, text));
        } catch (e) {
            // Keep the prompt available when activation or another async
            // preflight fails. Do not overwrite text the user typed while
            // the operation was waiting.
            if (this._agentCurrentHarness() && !this._agentCurrentHarness().state?.running) {
                if (this._agentActivityTools) this._agentActivityTools.clear();
                this._agentSetActivity(null);
            }
            if (!input.value.trim()) {
                input.value = text;
                this._agentResizeInput(input);
            }
            this.showMessageGuard(String((e && e.message) || e));
        } finally {
            this._agentSendBusy = false;
        }
    }

    async _agentSendUnlocked(input, text) {
        let harness = this._agentCurrentHarness();
        if (harness && harness.unattended) {
            // Words typed now would be read by a run that cannot ask back.
            this.showMessageGuard(this._agentT('agent_schedule_running_guard'));
            return;
        }
        if (!harness && this._agentState.lockedId) {
            this.showMessageGuard(this._agentT('agent_locked_banner'));
            return;
        }
        if (!harness) {
            const activated = await this._agentNewSessionUnlocked();
            if (!activated) return;
            harness = this._agentCurrentHarness();
            if (!harness) return;
        }
        // Before the model's first tool call: complete what another page
        // load left owed, so no tool of a changed server runs on an old
        // grant (issue #16, round 3 ①).
        this._agentSettleMcpRevocations();
        const clearInput = () => {
            if (input.value.trim() === text) {
                input.value = '';
                this._agentResizeInput(input);
            }
            this._agentClearDraftFor(harness && harness.sessionId);
        };
        // Attachments leave the composer together with the text, and come
        // back with it when the message could not be handed over.
        let attachments = null;
        const takeAttachments = () => {
            const staged = (this._agentState.attachments || []).filter((item) => !item.reading && !item.error);
            attachments = staged.length ? staged.map((item) => (item.kind === 'image'
                ? { kind: 'image', name: item.name, media_type: item.media_type, data: item.data }
                : { kind: 'file', name: item.name, text: item.text })) : null;
            this._agentTakenAttachments = this._agentState.attachments || [];
            this._agentState.attachments = [];
            this._agentRenderAttachments();
        };
        const restoreAttachments = () => {
            const taken = this._agentTakenAttachments;
            this._agentTakenAttachments = null;
            if (taken && taken.length && !(this._agentState.attachments || []).length) {
                this._agentState.attachments = taken;
                this._agentRenderAttachments();
            }
        };
        const restoreInput = () => {
            if (!input.value.trim()) {
                input.value = text;
                this._agentResizeInput(input);
            }
            restoreAttachments();
        };
        // Composer commands that act on the chat instead of going to the
        // model (/compact, /new, /status, /auto, /help).
        if (await this._agentRunSlashCommand(text, harness, clearInput)) return;
        // An ordinary message, written out: every note it leads to still
        // asks for the user's approval.
        if (text === '/memories suggest') {
            input.value = this._agentT('agent_memory_suggest_prompt');
            text = input.value.trim();
        }
        // /goal slash commands (P1b): set + run, pause, or inspect.
        if (text === '/goal stop') {
            clearInput();
            if (harness.state.running) harness.requestStop(); // abort in-flight turn
            try { await harness.pauseGoal(); } catch (e) { restoreInput(); throw e; }
            this._agentRenderGoal(harness.goal);
            return;
        }
        if (text === '/goal clear') {
            clearInput();
            try {
                if (typeof harness.clearGoal === 'function') await harness.clearGoal();
                else harness.goal = null;
            } catch (e) { restoreInput(); throw e; }
            this._agentGoalUi = null;
            this._agentRenderGoal(null);
            return;
        }
        if (text === '/goal pause') {
            clearInput();
            try { await harness.pauseGoal(); } catch (e) { restoreInput(); throw e; }
            this._agentRenderGoal(harness.goal);
            return;
        }
        let goalResume = false;
        if (text === '/goal resume') {
            clearInput();
            if (harness.state && harness.state.running) {
                this._agentRenderGoal(harness.goal, true);
                this.showMessageGuard(this._agentT('agent_goal_resume_unavailable'));
                return;
            }
            let resumed = false;
            try {
                resumed = typeof harness.resumeGoal === 'function' && await harness.resumeGoal();
            } catch (e) {
                restoreInput();
                throw e;
            }
            if (!resumed || !harness.goal || !harness.goal.text) {
                this._agentRenderGoal(harness.goal, true);
                this.showMessageGuard(this._agentT('agent_goal_resume_unavailable'));
                return;
            }
            // Resume sends the persisted goal text as the next user turn. It
            // must never fall through to setGoal('resume').
            goalResume = true;
        }
        if (text === '/goal status') {
            clearInput();
            this._agentRenderGoal(harness.goal, true);
            return;
        }
        let goalStart = null;
        if (!goalResume) {
            const goalMatch = /^\/goal(?:\s+([\s\S]+))$/.exec(text);
            if (goalMatch) {
                goalStart = goalMatch[1].trim();
                if (!goalStart) return;
            }
        }
        // The model about to be used decides whether images may go out, so
        // it is settled before anything leaves the composer.
        const activeProfile = this._agentActiveProfile();
        if (activeProfile && !harness.state.running) {
            this._agentApplyProfile(harness, activeProfile);
        }
        const blocked = typeof harness.imageBlocker === 'function'
            ? harness.imageBlocker(this._agentState.attachments || []) : null;
        if (blocked) {
            restoreInput();
            this._agentShowImageRefusal(blocked);
            return;
        }
        if (harness.state.running) {
            clearInput();
            takeAttachments();
            this._agentTakenAttachments = null;
            if (goalStart) {
                try {
                    await harness.setGoal(goalStart);
                    this._agentGoalUi = { goalText: goalStart, minimized: false, editing: false, confirmingClear: false, expanded: false };
                    this._agentRenderGoal(harness.goal);
                } catch (e) {
                    restoreInput();
                    throw e;
                }
            }
            const steerText = goalStart || text;
            if (attachments) harness.steer(steerText, attachments);
            else harness.steer(steerText);
            this._agentSetQueueStatus((harness._steerQueue || []).length);
            return;
        }
        if (this._agentRunningCount() >= this._agentParallelLimit()) {
            restoreInput();
            this.showMessageGuard(this._agentT('agent_parallel_limit', { n: this._agentParallelLimit() }));
            return;
        }
        const seedText = goalStart || text
            || ((this._agentState.attachments || [])[0] || {}).name || '';
        const firstMessage = !(harness.messages || []).some((message) => {
            return message && message.role === 'user'
                && (message.blocks || []).some((block) => block.type === 'text'
                    && !this._agentSystemStripKind(block.text));
        });
        try {
            const persisted = await this._agentEnsureSessionPersisted(harness, seedText);
            if (!persisted) {
                restoreInput();
                this.showMessageGuard(this._agentT('agent_session_deleted'));
                return;
            }
        } catch (e) {
            restoreInput();
            this.showMessageGuard(String((e && e.message) || e));
            return;
        }
        // Clear only after the transcript metadata is safely persisted. This
        // leaves the original prompt recoverable on storage failure.
        clearInput();
        takeAttachments();
        if (goalStart && !goalResume) {
            await harness.setGoal(goalStart);
            this._agentRenderGoal(harness.goal);
        }
        const turnText = goalResume ? harness.goal.text : (goalStart || text);
        if (goalResume) this._agentRenderGoal(harness.goal);
        let turn;
        try {
            turn = attachments
                ? harness.sendUserMessage(turnText, { attachments })
                : harness.sendUserMessage(turnText);
        } catch (e) {
            restoreInput();
            throw e;
        }
        harness._agentPanelTurnPromise = turn;
        Promise.resolve(turn).then((outcome) => {
            if (harness._agentPanelTurnPromise === turn) harness._agentPanelTurnPromise = null;
            this._agentTakenAttachments = null;
            if (firstMessage && outcome && outcome.status === 'done') {
                void this._agentMaybeGenerateTitle(harness, seedText);
            }
        }, (e) => {
            if (harness._agentPanelTurnPromise === turn) harness._agentPanelTurnPromise = null;
            if (this._agentCurrentHarness() !== harness) return;   // its chat is not on screen
            if (this._agentActivityTools) this._agentActivityTools.clear();
            this._agentSetActivity(null);
            restoreInput();
            this.showMessageGuard(String((e && e.message) || e));
        });
    }

    _retireAgentLocalData() {
        this._agentTabKeyMap = {};
        try { sessionStorage.removeItem('omt_agent_tab_keys'); } catch (e) { /* nothing kept */ }
        this._agentProviderApprovals = null;
        for (const harness of this._agentLiveHarnesses()) {
            harness._agentUiDetached = true;
            harness.requestStop();
            this._agentUnloadPlugins(harness, { retire: true });
        }
        for (const run of [...this._agentRunMap().values()]) this._agentDisposeRun(run);
        this._agentFinishedMap().clear();
        this._agentRenderAttention();
        this._agentReleaseSessionLock();
        this._agentDb?.close();
        this._agentDb = null;
        this._agentStore = null;
        if (!this._agentState) return;
        Object.assign(this._agentState, {
            harness: null,
            sessionId: null,
            sessions: [],
            sessionMeta: null,
            draftMeta: null,
            plan: [],
            running: false,
            renderLog: [],
            attachments: [],
            activeProfileId: null,
        });
        this._agentRenderTranscript([]);
        this._agentRenderPlan([]);
        this._agentRenderGoal(null);
        this._agentUpdateChatTitle(null);
        this._agentRenderSessionList();
    }

    _agentStop() {
        const harness = this._agentCurrentHarness();
        if (harness) {
            if (Array.isArray(harness._steerQueue) && harness._steerQueue.length > 0 && !harness._drainQueuedOnStop) {
                // Match ACP session behavior: stopping the active turn while
                // queued prompts are waiting immediately dispatches them once
                // the cancelled turn finishes (instead of stranding them in the
                // queue bar until the user clicks Edit and re-sends).
                harness._drainQueuedOnStop = 'all';
            }
            this._agentClearInsertChoice?.();
            this._agentSetActivity('agent_activity_stopping');
            harness.requestStop();
        }
    }

    _agentSetRunning(running) {
        if (!this._agentState) return;
        this._agentState.running = running;
        const stopBtn = document.getElementById('agentStopBtn');
        if (stopBtn) stopBtn.hidden = !running;
        // Send and Stop share one slot: while running only Stop shows.
        // Desktop keeps steering via Enter. Mobile keyboards can't send
        // Ctrl/Meta+Enter mid-run, so there the Send button stays visible
        // next to Stop (both render in .agent-composer-actions).
        const sendBtn = document.getElementById('agentSendBtn');
        if (sendBtn) sendBtn.hidden = !!running && !this.isMobile;
        const queue = this._agentCurrentHarness() && this._agentCurrentHarness()._steerQueue;
        this._agentSetQueueStatus(running ? ((queue && queue.length) || 0) : 0);
        this._agentUpdateStatus(running ? 'running' : null);
        // The running mark in the chat list, and the meter after a turn.
        if (document.getElementById('agentSessionList')) this._agentRenderSessionList();
        this._agentRenderContextMeter();
    }

    _agentOnTurnEnd(outcome) {
        this._agentClearInsertChoice?.();
        this._agentSetRunning(false);
        if (this._agentActivityTools) this._agentActivityTools.clear();
        this._agentSetActivity(null);
        // A turn that dies mid-stream (error/stop) never reaches
        // onAssistant — finalize whatever the streaming node holds so it
        // keeps its text, gets a meta line, and survives reload symmetric.
        const finalizedNode = this._agentFinalizeDelta(Date.now());
        if (finalizedNode && this._agentTurnNodes && !this._agentTurnNodes.includes(finalizedNode)) {
            this._agentTurnNodes.push(finalizedNode);
        }
        // Finalize live ACP-style folding for the completed turn.
        this._agentFinalizeTurnFold(outcome);
        this._agentTurnTools = [];
        this._agentTurnNodes = [];
        this._agentLiveFoldGroup = null;
        this._agentShowOutcome(outcome);
        const harness = this._agentCurrentHarness ? this._agentCurrentHarness() : null;
        const drainMode = harness && harness._drainQueuedOnStop ? harness._drainQueuedOnStop : null;
        if (harness) harness._drainQueuedOnStop = null;
        const status = outcome && outcome.status;
        const hasQueued = !!(harness && Array.isArray(harness._steerQueue) && harness._steerQueue.length > 0);
        if (hasQueued && !harness._agentUiDetached && (
            (status === 'stopped' && drainMode)
            || status === 'done'
            || status === 'waiting_event'
        )) {
            this._agentDrainAndDispatchSteer(harness, { mode: drainMode || 'all' });
            return;
        }
        this._agentSetQueueStatus();
        this._agentUpdateStatus();
    }

    // How a run ended, when that is worth a word.
    _agentShowOutcome(outcome) {
        if (outcome && (outcome.status === 'persistence_error'
            || outcome.error_class === 'persistence_error' || outcome.class === 'persistence_error')) {
            this._agentAppendNotice('⚠ ' + this._agentT('agent_persistence_error_notice'));
        } else if (outcome && outcome.status === 'refused') {
            this._agentOnRefused(outcome);
        } else if (outcome && outcome.status === 'iteration_limit') {
            this._agentAppendContinueNotice('agent_iteration_limit_notice');
        } else if (outcome && outcome.status === 'time_limit') {
            this._agentAppendContinueNotice('agent_time_limit_notice');
        } else if (outcome && outcome.status === 'token_limit') {
            this._agentAppendContinueNotice('agent_token_limit_notice');
        } else if (outcome && outcome.status === 'goal_limit_reached') {
            this._agentAppendContinueNotice('agent_goal_limit_notice');
        } else if (outcome && outcome.status === 'waiting_event') {
            // Goal yielded cleanly to an async event watcher — #agentGoal bar reflects waiting state.
        } else if (outcome && outcome.status === 'loop_break') {
            this._agentAppendNotice('⚠ ' + this._agentT('agent_loop_notice'));
        } else if (outcome && outcome.status === 'error') {
            const advice = this._agentProviderAdvice({ message: outcome.error });
            this._agentAppendNotice('⚠ ' + outcome.error + (advice ? '\n' + advice : ''));
        } else if (outcome && outcome.status === 'stopped') {
            this._agentAppendNotice('⏹ ' + this._agentT('agent_stopped_notice'));
        }
    }

    // Complete a still-open streaming node in place (meta line + buffer
    // reset). No-op when nothing is streaming.
    _agentFinalizeDelta(ts) {
        const ui = this._agentUi;
        const delta = ui && ui.deltaNode;
        if (!delta || !delta.isConnected) return;
        if (ui.deltaTimer) { clearTimeout(ui.deltaTimer); ui.deltaTimer = null; }
        const durMs = this._agentTurnUserTs ? ts - this._agentTurnUserTs : 0;
        const node = ui.deltaMsg || delta.closest('.agent-msg');
        if (node) {
            node.dataset.ts = String(ts);
            node._agentRawText = String(ui.deltaRaw || delta.textContent || '');
            node._agentKind = 'assistant';
            this._agentAttachBubbleFooter(node, { ts, durationMs: durMs });
        }
        ui.deltaNode = null;
        ui.deltaRaw = '';
        return node || null;
    }

    // A live user message stamps the turn's duration base (steering input
    // during a run restarts the base — it IS a new interaction).
    _agentAppendUserLive(text, blocks) {
        const transcript = document.getElementById('agentTranscript');
        const empty = transcript && transcript.firstElementChild;
        if (empty && (empty.classList.contains('agent-welcome')
            || empty.classList.contains('agent-empty'))) {
            empty.remove();
        }
        this._agentTurnTools = [];
        this._agentTurnNodes = [];
        this._agentLiveFoldGroup = null;
        const ts = Date.now();
        this._agentTurnUserTs = ts;
        const items = this._agentExtractUserAttachments(blocks);
        if (items.length) {
            if (text) {
                this._agentAppendUserMessageWithAttachments(text, items, { ts });
            } else {
                this._agentAppendUserAttachments(blocks, ts);
            }
            return;
        }
        const sysKind = this._agentSystemStripKind(text);
        if (sysKind) {
            this._agentAppendSystemStrip(sysKind, text, ts);
        } else {
            this._agentAppendMessage('user', text, { ts });
        }
    }

    // The name of the file an attached-file text block carries (the form
    // core.js attachedFileText writes), or null for any other text.
    _agentAttachedFileName(text) {
        const m = typeof text === 'string' ? /^\[attached file: ([^\]\n]*)\] /.exec(text) : null;
        return m ? m[1] : null;
    }

    _agentParseAttachedFile(text) {
        const name = this._agentAttachedFileName(text);
        if (name === null) return null;
        const raw = String(text || '');
        const m = /<attached_file\b[^>]*>\n([\s\S]*)\n<\/attached_file>\s*$/.exec(raw);
        const content = m ? m[1].replace(/<\\(\/?attached_file)/gi, '<$1') : raw;
        return { name, content };
    }

    _agentExtractUserAttachments(blocks) {
        const items = [];
        for (const block of blocks || []) {
            if (!block) continue;
            if (block.type === 'image') {
                const validImage = !!(block.data
                    && /^image\/(png|jpeg|gif|webp)$/.test(String(block.media_type))
                    && !/[^A-Za-z0-9+/=]/.test(block.data));
                items.push({
                    kind: 'image',
                    name: String(block.name || 'image'),
                    media_type: validImage ? String(block.media_type) : '',
                    data: validImage ? block.data : '',
                });
            } else if (block.type === 'text') {
                const parsed = this._agentParseAttachedFile(block.text);
                if (parsed) {
                    items.push({ kind: 'file', name: parsed.name, text: parsed.content });
                }
            }
        }
        return items;
    }

    _agentCloseAttachmentPreview() {
        if (this._agentAttachPreviewEscapeUnreg) {
            try { this._agentAttachPreviewEscapeUnreg(); } catch (_) {}
            this._agentAttachPreviewEscapeUnreg = null;
        }
        if (this._agentAttachPreviewKeyHandler) {
            document.removeEventListener('keydown', this._agentAttachPreviewKeyHandler, true);
            this._agentAttachPreviewKeyHandler = null;
        }
        if (this._agentAttachPreviewModal) {
            this._agentAttachPreviewModal.remove();
            this._agentAttachPreviewModal = null;
        }
        const prev = this._agentAttachPreviewReturnFocus;
        this._agentAttachPreviewReturnFocus = null;
        if (prev && prev.isConnected && typeof prev.focus === 'function') {
            try { prev.focus(); } catch (_) {}
        }
    }

    _agentOpenAttachmentPreview(item, triggerEl = null) {
        if (!item) return;
        this._agentCloseAttachmentPreview();
        this._agentAttachPreviewReturnFocus = triggerEl || document.activeElement || null;

        const backdrop = document.createElement('div');
        backdrop.className = 'acp-attach-modal-backdrop agent-attach-modal-backdrop';
        const dialog = document.createElement('div');
        dialog.className = 'acp-attach-modal agent-attach-modal';
        dialog.setAttribute('role', 'dialog');
        dialog.setAttribute('aria-modal', 'true');
        dialog.setAttribute('aria-label', String(item.name || 'Attachment preview'));

        const header = document.createElement('div');
        header.className = 'acp-attach-modal-header';
        const backBtn = document.createElement('button');
        backBtn.type = 'button';
        backBtn.className = 'acp-attach-modal-back';
        backBtn.textContent = `← ${this._agentT('files_back')}`;
        backBtn.setAttribute('aria-label', this._agentT('files_back'));
        backBtn.addEventListener('click', () => this._agentCloseAttachmentPreview());
        const titleWrap = document.createElement('div');
        titleWrap.className = 'acp-attach-modal-title-wrap';
        const titleEl = document.createElement('div');
        titleEl.className = 'acp-attach-modal-title';
        titleEl.textContent = String(item.name || 'file');
        const metaParts = [];
        const byteSize = Number(item.size)
            || (item.kind === 'image' && item.data ? Math.floor(item.data.length * 0.75) : 0)
            || (typeof item.text === 'string' && item.text.length ? item.text.length : 0);
        if (byteSize > 0) metaParts.push(this._agentFmtBytes(byteSize));
        if (item.media_type) metaParts.push(String(item.media_type));
        else if (item.kind === 'file') metaParts.push('text/plain');
        const metaEl = document.createElement('div');
        metaEl.className = 'acp-attach-modal-meta';
        metaEl.textContent = metaParts.join(' · ');
        titleWrap.append(titleEl, metaEl);

        const actions = document.createElement('div');
        actions.className = 'acp-attach-modal-actions';
        const closeBtn = document.createElement('button');
        closeBtn.type = 'button';
        closeBtn.className = 'acp-attach-modal-close';
        closeBtn.textContent = '×';
        closeBtn.setAttribute('aria-label', this._agentT('close'));
        closeBtn.addEventListener('click', () => this._agentCloseAttachmentPreview());
        actions.appendChild(closeBtn);
        header.append(backBtn, titleWrap, actions);

        const body = document.createElement('div');
        body.className = 'acp-attach-modal-body';
        const validImage = item.kind === 'image' && item.data
            && /^image\/(png|jpeg|gif|webp)$/.test(String(item.media_type))
            && !/[^A-Za-z0-9+/=]/.test(item.data);

        if (validImage) {
            const src = 'data:' + item.media_type + ';base64,' + item.data;
            const img = document.createElement('img');
            img.className = 'acp-attach-modal-img';
            img.src = src;
            img.alt = String(item.name || 'image');
            img.addEventListener('contextmenu', (ev) => {
                if (typeof this._showImageContextMenu !== 'function') return;
                ev.preventDefault();
                ev.stopPropagation();
                this._showImageContextMenu({
                    img,
                    x: ev.clientX,
                    y: ev.clientY,
                    name: String(item.name || 'image.png'),
                    mime: String(item.media_type || 'image/png'),
                    src,
                });
            });
            body.appendChild(img);
        } else if (item.kind === 'file' && typeof item.text === 'string') {
            const pre = document.createElement('pre');
            pre.className = 'acp-attach-modal-text';
            pre.textContent = item.text;
            body.appendChild(pre);
        } else {
            const empty = document.createElement('div');
            empty.className = 'acp-attach-modal-empty';
            empty.textContent = this._agentT('acp_attach_preview_unavailable');
            body.appendChild(empty);
        }

        dialog.append(header, body);
        backdrop.appendChild(dialog);
        backdrop.addEventListener('click', (ev) => {
            if (ev.target === backdrop) this._agentCloseAttachmentPreview();
        });
        const host = document.getElementById('agentView') || document.body;
        host.appendChild(backdrop);
        this._agentAttachPreviewModal = backdrop;
        if (typeof this._registerPopupEscape === 'function') {
            this._agentAttachPreviewEscapeUnreg = this._registerPopupEscape(backdrop, () => this._agentCloseAttachmentPreview());
        } else {
            this._agentAttachPreviewKeyHandler = (ev) => {
                if (ev.key === 'Escape' && this._agentAttachPreviewModal === backdrop) {
                    ev.preventDefault();
                    ev.stopPropagation();
                    this._agentCloseAttachmentPreview();
                }
            };
            document.addEventListener('keydown', this._agentAttachPreviewKeyHandler, true);
        }
        closeBtn.focus?.();
    }

    _agentBuildSentAttachmentChip(item) {
        const hasImage = item.kind === 'image' && item.data
            && /^image\/(png|jpeg|gif|webp)$/.test(String(item.media_type))
            && !/[^A-Za-z0-9+/=]/.test(item.data);
        const canPreview = hasImage || (item.kind === 'file' && typeof item.text === 'string');
        const chip = document.createElement('button');
        chip.type = 'button';
        chip.className = 'agent-attach-chip is-sent is-' + item.kind
            + ' acp-user-attach-chip '
            + (canPreview ? 'is-clickable' : 'is-unavailable')
            + (hasImage ? ' has-thumb' : '');
        if (hasImage) {
            const img = document.createElement('img');
            img.className = 'agent-attach-thumb acp-user-attach-thumb';
            img.decoding = 'async';
            img.alt = item.name;
            img.src = 'data:' + item.media_type + ';base64,' + item.data;
            chip.appendChild(img);
        } else {
            const icon = document.createElement('span');
            icon.className = 'agent-attach-icon';
            icon.setAttribute('aria-hidden', 'true');
            icon.textContent = item.kind === 'image' ? '🖼' : '📎';
            chip.appendChild(icon);
        }
        const label = document.createElement('span');
        label.className = 'agent-attach-name acp-attach-name';
        label.textContent = item.name;
        chip.appendChild(label);
        chip.title = canPreview
            ? `${item.name} — ${this._agentT('acp_attach_preview_local')}`
            : item.name;
        chip.setAttribute('aria-label', chip.title);
        if (canPreview) {
            chip.addEventListener('click', (ev) => {
                ev.stopPropagation();
                this._agentOpenAttachmentPreview(item, chip);
            });
        } else {
            chip.disabled = true;
        }
        return chip;
    }

    _agentAppendUserMessageWithAttachments(text, items, opts = {}) {
        const transcript = document.getElementById('agentTranscript');
        if (!transcript) return null;
        if (this._agentUi && this._agentUi.deltaNode) {
            this._agentUi.deltaNode = null;
            this._agentUi.deltaRaw = '';
        }
        const node = this._agentMessageNode('user', text, opts);
        const body = node.querySelector(':scope > .agent-msg-body');
        const card = document.createElement('div');
        card.className = 'agent-msg-user-card';
        if (body) {
            node.insertBefore(card, body);
            card.appendChild(body);
        } else {
            const footer = node.querySelector(':scope > .agent-msg-footer');
            if (footer) node.insertBefore(card, footer);
            else node.appendChild(card);
        }
        const list = document.createElement('div');
        list.className = 'agent-msg-attachments acp-user-attachments';
        for (const item of items) {
            list.appendChild(this._agentBuildSentAttachmentChip(item));
        }
        card.appendChild(list);
        this._agentAppendTranscriptNode(transcript, node);
        this._agentScrollTranscript();
        return node;
    }

    // Attachments-only user message (no accompanying text): wrapped in the same
    // right-aligned user bubble card as ACP so sent images/files look unified
    // and open the preview modal on click.
    _agentAppendUserAttachments(blocks, ts) {
        const items = this._agentExtractUserAttachments(blocks);
        const transcript = document.getElementById('agentTranscript');
        if (!items.length || !transcript) return false;
        if (this._agentUi && this._agentUi.deltaNode) {
            this._agentUi.deltaNode = null;
            this._agentUi.deltaRaw = '';
        }
        const row = document.createElement('div');
        row.className = 'agent-msg agent-msg-user agent-msg-attachments';
        row._agentKind = 'user';
        row._agentRawText = '';
        if (ts) row.dataset.ts = String(ts);
        const label = document.createElement('span');
        label.className = 'agent-msg-label';
        label.textContent = 'you';
        row.appendChild(label);
        const card = document.createElement('div');
        card.className = 'agent-msg-user-card';
        const list = document.createElement('div');
        list.className = 'agent-msg-attachments acp-user-attachments';
        for (const item of items) {
            list.appendChild(this._agentBuildSentAttachmentChip(item));
        }
        card.appendChild(list);
        row.appendChild(card);
        const meta = this._agentMessageMeta(ts);
        if (meta) {
            const footer = document.createElement('div');
            footer.className = 'agent-msg-footer';
            footer.appendChild(meta);
            row.appendChild(footer);
        }
        this._agentAppendTranscriptNode(transcript, row);
        this._agentScrollTranscript();
        return true;
    }

    // The model's reasoning, folded: there for whoever wants to see how an
    // answer came about, out of the way for everyone else. Plain text — it
    // never goes through the markdown renderer.
    _agentThinkingNode(text) {
        const details = document.createElement('details');
        details.className = 'agent-thinking';
        const summary = document.createElement('summary');
        summary.textContent = this._agentT('agent_thinking_label');
        details.appendChild(summary);
        const body = document.createElement('div');
        body.className = 'agent-thinking-body';
        body.textContent = text;
        details.appendChild(body);
        return details;
    }

    _agentThinkingText(blocks) {
        return (blocks || []).filter((b) => b && b.type === 'thinking' && b.text)
            .map((b) => b.text).join('\n').trim();
    }

    _agentFlashInput() {
        const input = document.getElementById('agentInput');
        if (input) {
            input.value = '';
            input.placeholder = this._agentT('agent_input_placeholder');
        }
    }

    _agentUpdateStatus(modeOverride) {
        const el = document.getElementById('agentStatus');
        if (!el) return;
        const profile = this._agentActiveProfile();
        const caps = this._agentCaps();
        const transport = (caps.http && caps.secrets && profile && profile.secret_name)
            ? 'omtn' : 'direct';
        const running = this._agentState && this._agentState.running;
        // The transport implementation is useful in Settings but adds noise
        // to an idle chat header. Keep the status line for actionable state.
        // Permission mode is already shown in #agentPermBtn right beside this
        // badge, so never duplicate "YOLO" here.
        let text = profile ? (running ? this._agentT('agent_running') : '')
            : this._agentT('agent_no_profile');
        // §12 degradation notice: an omtn-managed secret cannot be used from
        // a plain browser tab — surface it instead of failing opaquely.
        if (profile && profile.secret_name && transport === 'direct') {
            text += (text ? ' · ' : '') + this._agentT('agent_need_omtn');
        }
        if (this._agentLockUnsupported) {
            text += (text ? ' · ' : '') + this._agentT('agent_lock_unsupported');
        }
        if (modeOverride === 'storage-error') text = this._agentT('agent_storage_error');
        if (modeOverride === 'lock-unavailable') text = this._agentT('agent_lock_unavailable');
        if (modeOverride === 'lock-unsupported') text = this._agentT('agent_lock_unsupported');
        el.textContent = text;
        el.hidden = !text;
    }

    // --- transcript rendering ---------------------------------------------------
    //
    // Layout (R3a): user messages are right-aligned bubbles, assistant
    // output runs left at full width. Assistant text renders through the
    // whitelisted markdown renderer (__omtAgentMarkdown — the ONLY innerHTML
    // path, fed exclusively by tags this repo generates); user text and
    // tool payloads stay textContent. System-injected texts (compaction
    // summaries, goal drivers, interrupted markers) render as centered
    // neutral strips instead of user bubbles.

    // Timestamps: full Y-M-D H:M:S (user request; AgentBase shows minute
    // precision, we go to seconds).
    _agentFmtTs(ts) {
        const d = new Date(ts);
        if (!ts || isNaN(d.getTime())) return '';
        const pad = (n) => String(n).padStart(2, '0');
        return d.getFullYear() + '-' + pad(d.getMonth() + 1) + '-' + pad(d.getDate())
            + ' ' + pad(d.getHours()) + ':' + pad(d.getMinutes()) + ':' + pad(d.getSeconds());
    }

    // Self-adaptive duration (AgentBase rules): <100ms suppressed (looks
    // broken), <60s in tenths of a second, <1h in m+s, hours in tenths.
    _agentFmtDuration(ms) {
        if (!ms || ms < 100 || ms > 24 * 3600 * 1000) return '';
        if (ms < 60000) return (ms / 1000).toFixed(1) + 's';
        if (ms < 3600000) return Math.floor(ms / 60000) + 'm' + Math.floor((ms % 60000) / 1000) + 's';
        return (ms / 3600000).toFixed(1) + 'h';
    }

    _agentMarkdownRender(target, raw) {
        const mods = this._agentMods();
        if (target && mods.markdown && typeof mods.markdown.renderMarkdownToHtml === 'function') {
            target.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(mods.markdown.renderMarkdownToHtml(raw));
        } else if (target) {
            target.textContent = raw;
        }
    }

    _agentClearTranscript() {
        const el = document.getElementById('agentTranscript');
        const activity = el && el.querySelector('#agentActivity');
        if (activity) activity.remove();
        if (el) el.textContent = '';
        if (activity && el) el.appendChild(activity);
        this._agentUi = { deltaNode: null, deltaRaw: '' };
        this._agentTurnTools = [];
        this._agentTurnNodes = [];
        this._agentLiveFoldGroup = null;
        this._agentReplayToolBaseTs = 0;
        this._agentTranscriptUserScrolledUp = false;
    }

    // First run: nothing can be asked before there is a provider, so the
    // empty chat starts with choosing one.
    _agentSetupCard() {
        const card = document.createElement('div');
        card.className = 'agent-setup-card';
        const title = document.createElement('strong');
        title.textContent = this._agentT('agent_setup_title');
        const body = document.createElement('p');
        body.textContent = this._agentT('agent_setup_body');
        const chips = document.createElement('div');
        chips.className = 'osan-preset-bar';
        const add = (label, name) => {
            const btn = document.createElement('button');
            btn.type = 'button';
            btn.className = 'osan-preset-chip';
            btn.textContent = label;
            btn.addEventListener('click', () => {
                this._agentPendingPreset = name;
                this.openSettingsTab('agent');
            });
            chips.appendChild(btn);
        };
        const zh = String(document.documentElement.lang || '').startsWith('zh');
        const names = zh ? ['DeepSeek', '智谱', 'Kimi', '阿里云百炼', 'OpenRouter', 'Anthropic']
            : ['DeepSeek', 'Anthropic', 'OpenAI', 'Google Gemini', 'OpenRouter', 'xAI Grok'];
        const presets = this._agentProviderPresets().list;
        for (const name of names) add(presets.find((p) => p.name === name).label, name);
        add(this._agentT('agent_setup_other'), '__other__');
        card.appendChild(title);
        card.appendChild(body);
        card.appendChild(chips);
        return card;
    }

    _agentRenderTranscript(messages) {
        this._agentClearTranscript();
        if (!(messages || []).length) {
            const empty = document.createElement('div');
            empty.className = 'agent-empty agent-welcome';
            const mark = document.createElement('span');
            mark.className = 'brand-mark agent-welcome-mark';
            mark.setAttribute('aria-hidden', 'true');
            mark.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))('<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z"/><path d="M12 6.5l1.1 2.4 2.4 1.1-2.4 1.1L12 13.5l-1.1-2.4-2.4-1.1 2.4-1.1z"/></svg>');
            empty.appendChild(mark);
            const title = document.createElement('h2');
            title.textContent = this._agentT('agent_welcome_title');
            empty.appendChild(title);
            const hint = document.createElement('span');
            hint.className = 'agent-welcome-hint';
            hint.textContent = this._agentT('agent_welcome_body');
            empty.appendChild(hint);
            if (!this._agentActiveProfile()) {
                empty.appendChild(this._agentSetupCard());
                this._agentAppendTranscriptNode(document.getElementById('agentTranscript'), empty);
                return;
            }
            const tasks = document.createElement('div');
            tasks.className = 'agent-welcome-tasks';
            for (const [key, promptKey] of [
                ['agent_welcome_devices', 'agent_welcome_devices_prompt'],
                ['agent_welcome_terminal', 'agent_welcome_terminal_prompt'],
                ['agent_welcome_coordinate', 'agent_welcome_coordinate_prompt'],
            ]) {
                const task = document.createElement('button');
                task.type = 'button';
                task.className = 'agent-welcome-task';
                task.textContent = this._agentT(key);
                task.addEventListener('click', () => {
                    const input = document.getElementById('agentInput');
                    if (!input) return;
                    input.value = this._agentT(promptKey);
                    this._agentResizeInput(input);
                    input.focus();
                });
                tasks.appendChild(task);
            }
            empty.appendChild(tasks);
            const transcript = document.getElementById('agentTranscript');
            this._agentAppendTranscriptNode(transcript, empty);
            this._agentScrollTranscript(true);
            return;
        }
        // Replay: durations come from persisted row timestamps — an
        // assistant's duration is its _ts minus the LAST REAL user message
        // before it (system strips and tool-result rows do not reset the
        // base; missing _ts simply omits the meta line — better absent
        // than wrong). Replay also suppresses _agentTurnTools collection —
        // those ids belong to the replay's own fold batches and must not
        // leak into the next live turnEnd (nested folds; review P1-B).
        this._agentReplaying = true;
        let lastUserTs = 0;
        // Match ACP (`acp_view.js`): fold contiguous tool/thought runs while
        // keeping every assistant prose message expanded at top level.
        let processRun = [];
        const flushProcessRun = (followedByAssistant) => {
            if (!processRun.length) return;
            const live = processRun.filter((n) => n && n.isConnected);
            processRun = [];
            if (!live.length) return;
            if (followedByAssistant) {
                this._agentFoldNodes(live, { mode: 'turn_summary' });
            } else if (live.length >= 2) {
                this._agentFoldNodes(live, { mode: 'tool_chain' });
            }
        };
        const flushTurn = () => flushProcessRun(false);
        try {
            for (const m of messages || []) {
                // Aggregate an assistant message's text blocks into ONE
                // bubble (block-per-bubble duplicated the meta line; review).
                const userAttachments = m.role === 'user' ? this._agentExtractUserAttachments(m.blocks) : [];
                let pendingUserAttachments = userAttachments.length ? userAttachments : null;
                if (m.role === 'assistant') {
                    const text = (m.blocks || []).filter((b) => b.type === 'text').map((b) => b.text).join('');
                    const thinking = this._agentThinkingText(m.blocks);
                    if (thinking) {
                        const thinkEl = this._agentThinkingNode(thinking);
                        this._agentAppendTranscriptNode(document.getElementById('agentTranscript'), thinkEl);
                        processRun.push(thinkEl);
                    }
                    if (text) {
                        flushProcessRun(true);
                        const durMs = (m._ts && lastUserTs && m._ts > lastUserTs) ? m._ts - lastUserTs : 0;
                        this._agentAppendMessage('assistant', text, { ts: m._ts, durationMs: durMs });
                    }
                    if (m._ts) this._agentReplayToolBaseTs = m._ts;
                }
                for (const b of m.blocks || []) {
                    if (b.type === 'text' && m.role === 'user') {
                        // Attached files are drawn as chips inside the user bubble;
                        // a message that was attachments only has no text to show.
                        if (this._agentAttachedFileName(b.text) !== null) continue;
                        if (!b.text && (m.blocks || []).length > 1) continue;
                        flushTurn();
                        const sysKind = !pendingUserAttachments ? this._agentSystemStripKind(b.text) : null;
                        if (sysKind) {
                            this._agentAppendSystemStrip(sysKind, b.text, m._ts);
                        } else if (pendingUserAttachments) {
                            this._agentAppendUserMessageWithAttachments(b.text, pendingUserAttachments, { ts: m._ts });
                            pendingUserAttachments = null;
                            if (m._ts) lastUserTs = m._ts;
                        } else {
                            this._agentAppendMessage('user', b.text, { ts: m._ts });
                            if (m._ts) lastUserTs = m._ts;
                        }
                    } else if (b.type === 'tool_use') {
                        const card = this._agentAppendToolStart(b);
                        if (card) processRun.push(card);
                    } else if (b.type === 'tool_result') {
                        // replayed tool duration ≈ the tool_result row's _ts
                        // minus the owning assistant's _ts (second-precision
                        // approximation, per the finalized plan)
                        this._agentAppendToolResult(b, this._agentReplayToolDur(m));
                    }
                }
                if (pendingUserAttachments) {
                    flushTurn();
                    if (this._agentAppendUserAttachments(m.blocks, m._ts) && m._ts) {
                        lastUserTs = m._ts;
                    }
                }
            }
            flushTurn();
        } finally {
            this._agentReplaying = false;
        }
        this._agentScrollTranscript(true);
    }

    // Duration approximation for replayed tool cards: m is the tool_result
    // message; the owning assistant's ts was stashed when its tool_use cards
    // were rendered.
    _agentReplayToolDur(resultMsg) {
        const base = this._agentReplayToolBaseTs;
        if (base && resultMsg && resultMsg._ts && resultMsg._ts > base) {
            return resultMsg._ts - base;
        }
        return 0;
    }

    _agentMessageNode(kind, text, opts) {
        opts = opts || {};
        const el = document.createElement('div');
        el.className = 'agent-msg agent-msg-' + kind;
        if (opts.ts) el.dataset.ts = String(opts.ts);
        el._agentKind = kind;
        el._agentRawText = String(text || '');
        el._agentShowSource = kind === 'user';
        const label = document.createElement('span');
        label.className = 'agent-msg-label';
        label.textContent = kind === 'user' ? 'you' : 'agent';
        el.appendChild(label);
        const body = document.createElement('div');
        body.className = 'agent-msg-body';
        if (kind === 'assistant') this._agentMarkdownRender(body, el._agentRawText);
        else {
            body.classList.add('agent-md-source');
            body.textContent = el._agentRawText;
        }
        el.appendChild(body);
        if (kind === 'user' || (kind === 'assistant' && !opts.streaming)) {
            this._agentAttachBubbleFooter(el, { ts: opts.ts, durationMs: opts.durationMs });
        }
        return el;
    }

    _agentMessageMeta(ts, durationMs) {
        const timeText = this._agentFmtTs(ts);
        const durText = this._agentFmtDuration(durationMs);
        if (!timeText && !durText) return null;
        const meta = document.createElement('div');
        meta.className = 'agent-msg-meta';
        meta.textContent = durText
            ? (timeText + ' · ' + this._agentT('agent_duration', { t: durText }))
            : timeText;
        return meta;
    }

    // System-injected texts are persisted as user messages but are not the
    // user speaking — classify them so replay can render neutral strips.
    _agentSystemStripKind(text) {
        const t = String(text || '');
        if (t.indexOf('[session history summary]') === 0) return 'compaction';
        if (t.indexOf('[interrupted]') === 0) return 'interrupted';
        if (t.indexOf('[goal continue') === 0) return 'goal';
        if (t.indexOf('[event:') === 0) return 'event';
        if (t.indexOf('[system]') === 0) return 'system';
        return null;
    }

    _agentParseEventStrip(text) {
        const raw = String(text || '');
        const typeMatch = /^\[event:\s*([a-z0-9_.-]+)\]/i.exec(raw);
        const eventType = typeMatch ? typeMatch[1].toLowerCase() : 'event';
        const firstLine = (raw.split('\n')[0] || '').trim();
        const sessMatch = /session "([^"]+)"/.exec(firstLine);
        let sessionName = '';
        let sessionId = '';
        if (sessMatch) {
            const full = sessMatch[1];
            const paren = /^(.*)\s+\(([^)]+)\)$/.exec(full);
            if (paren) {
                sessionName = paren[1].trim();
                sessionId = paren[2].trim();
            } else {
                sessionName = full.trim();
            }
        }
        const devMatch = /on device "([^"]+)"/.exec(firstLine);
        const deviceName = devMatch ? devMatch[1].trim() : '';
        const cronMatch = /In-session timer "([^"]+)" \(([^)]+)\)/.exec(firstLine);
        const cronId = cronMatch ? cronMatch[1].trim() : '';
        const cronSpec = cronMatch ? cronMatch[2].trim() : '';
        const noteMatch = /(?:^|\n)(?:Context note|Reminder \/ instruction):\s*([\s\S]*?)(?=\n<tool_output|$)/.exec(raw);
        const note = noteMatch ? noteMatch[1].trim() : '';
        const payloadMatch = /<tool_output[^>]*>\s*([\s\S]*?)\s*<\/tool_output>/.exec(raw);
        let payload = null;
        let payloadRaw = '';
        if (payloadMatch) {
            payloadRaw = payloadMatch[1].trim();
            try { payload = JSON.parse(payloadRaw); } catch (_) { payload = null; }
        }
        return { eventType, sessionName, sessionId, deviceName, cronId, cronSpec, note, payload, payloadRaw };
    }

    _agentAppendEventCard(text, ts) {
        const transcript = document.getElementById('agentTranscript');
        if (!transcript) return;
        const parsed = this._agentParseEventStrip(text);
        const metaMap = {
            acp_turn_done: ['⚡', 'agent_event_acp_turn_done', 'is-done'],
            acp_permission_needed: ['🔐', 'agent_event_acp_permission_needed', 'is-warn'],
            acp_error: ['⚠', 'agent_event_acp_error', 'is-error'],
            pty_pattern: ['⚡', 'agent_event_pty_pattern', 'is-done'],
            pty_idle: ['💤', 'agent_event_pty_idle', 'is-info'],
            session_ended: ['⏹', 'agent_event_session_ended', 'is-warn'],
            watch_checkin: ['👁', 'agent_event_watch_checkin', 'is-info'],
            watch_timeout: ['⏰', 'agent_event_watch_timeout', 'is-warn'],
            cron_tick: ['⏱', 'agent_event_cron_tick', 'is-cron'],
            session_interrupted_recovery: ['🔄', 'agent_event_interrupted_recovery', 'is-warn'],
        };
        const [icon, labelKey, tone] = metaMap[parsed.eventType] || ['⚡', 'agent_strip_event', 'is-info'];
        const card = document.createElement('div');
        card.className = `agent-event-card ${tone}`;
        card.dataset.eventType = parsed.eventType;
        if (ts) card.dataset.ts = String(ts);

        const head = document.createElement('div');
        head.className = 'agent-event-head';
        const badge = document.createElement('span');
        badge.className = `agent-event-badge ${tone}`;
        badge.textContent = `${icon} ${this._agentT(labelKey)}`;
        head.appendChild(badge);

        const targetText = parsed.sessionName
            ? (parsed.deviceName ? `${parsed.sessionName} · ${parsed.deviceName}` : parsed.sessionName)
            : (parsed.cronSpec || parsed.cronId || '');
        if (targetText) {
            const target = document.createElement('span');
            target.className = 'agent-event-target';
            target.textContent = targetText;
            target.title = parsed.sessionId ? `${targetText} (${parsed.sessionId})` : targetText;
            head.appendChild(target);
        }
        if (parsed.payload && parsed.payload.previous_state && parsed.payload.state) {
            const trans = document.createElement('span');
            trans.className = 'agent-event-trans';
            trans.textContent = `${parsed.payload.previous_state} → ${parsed.payload.state}`;
            head.appendChild(trans);
        }
        const timeText = this._agentFmtTs(ts);
        if (timeText) {
            const timeEl = document.createElement('span');
            timeEl.className = 'agent-event-time';
            timeEl.textContent = timeText;
            head.appendChild(timeEl);
        }
        card.appendChild(head);

        if (parsed.note) {
            const noteEl = document.createElement('div');
            noteEl.className = 'agent-event-note';
            noteEl.textContent = parsed.note;
            card.appendChild(noteEl);
        }

        const detail = document.createElement('details');
        detail.className = 'agent-event-detail';
        const sum = document.createElement('summary');
        sum.textContent = this._agentT('agent_strip_detail');
        detail.appendChild(sum);
        const body = document.createElement('pre');
        body.className = 'agent-tool-args';
        const detailLines = [];
        if (parsed.sessionId) detailLines.push(`session_id: ${parsed.sessionId}`);
        if (parsed.note) detailLines.push(`note: ${parsed.note}`);
        if (parsed.payload) {
            detailLines.push(JSON.stringify(parsed.payload, null, 2));
        } else if (parsed.payloadRaw) {
            detailLines.push(parsed.payloadRaw);
        } else {
            detailLines.push(String(text || ''));
        }
        body.textContent = detailLines.join('\n');
        detail.appendChild(body);
        card.appendChild(detail);

        this._agentAppendTranscriptNode(transcript, card);
        this._agentScrollTranscript();
    }

    _agentAppendSystemStrip(kind, text, ts) {
        if (kind === 'event') {
            this._agentAppendEventCard(text, ts);
            return;
        }
        const transcript = document.getElementById('agentTranscript');
        if (!transcript) return;
        const strip = document.createElement('div');
        strip.className = 'agent-comp';
        if (ts) strip.dataset.ts = String(ts);
        const head = document.createElement('span');
        head.textContent = this._agentT('agent_strip_' + kind);
        strip.appendChild(head);
        const detail = document.createElement('details');
        detail.className = 'agent-comp-detail';
        const sum = document.createElement('summary');
        sum.textContent = this._agentT('agent_strip_detail');
        detail.appendChild(sum);
        const pre = document.createElement('pre');
        pre.className = 'agent-tool-args';
        pre.textContent = kind === 'compaction' ? this._agentSummaryBody(text) : text;
        detail.appendChild(pre);
        strip.appendChild(detail);
        this._agentAppendTranscriptNode(transcript, strip);
        this._agentScrollTranscript();
    }

    // The compaction strip shows the summary itself. The wrapper that tells
    // the model what the text is — model-written notes that grant nothing
    // (core.js summaryText) — is for the model, not for the reader.
    _agentSummaryBody(text) {
        const t = String(text || '');
        const m = /<session_summary>\n([\s\S]*)\n<\/session_summary>$/.exec(t);
        if (!m) return t;
        return m[1].replace(/<\\(\/?session_summary)/gi, '<$1');
    }

    _agentAppendMessage(kind, text, opts) {
        opts = opts || {};
        const transcript = document.getElementById('agentTranscript');
        if (!transcript) return null;
        if (this._agentUi && this._agentUi.deltaNode) {
            this._agentUi.deltaNode = null;
            this._agentUi.deltaRaw = '';
        }
        const node = this._agentMessageNode(kind, text, opts);
        this._agentAppendTranscriptNode(transcript, node);
        this._agentScrollTranscript();
        return node;
    }

    _agentAppendNotice(text) {
        const transcript = document.getElementById('agentTranscript');
        if (!transcript) return;
        const el = document.createElement('div');
        el.className = 'agent-notice';
        el.textContent = text;
        this._agentAppendTranscriptNode(transcript, el);
        this._agentScrollTranscript();
    }

    // A run that ended at its limit, with a button to go on from there.
    _agentAppendContinueNotice(key) {
        const transcript = document.getElementById('agentTranscript');
        if (!transcript) return;
        const box = document.createElement('div');
        box.className = 'agent-notice agent-continue-notice';
        const text = document.createElement('span');
        text.textContent = '⚠ ' + this._agentT(key);
        const btn = document.createElement('button');
        btn.type = 'button';
        btn.className = 'agent-header-btn';
        btn.textContent = this._agentT('agent_continue_button');
        btn.addEventListener('click', () => { btn.disabled = true; void this._agentContinueRun(); });
        box.appendChild(text);
        box.appendChild(btn);
        this._agentAppendTranscriptNode(transcript, box);
        this._agentScrollTranscript();
    }

    // Sends the go-ahead without touching what is being drafted.
    async _agentContinueRun() {
        const harness = this._agentCurrentHarness();
        const input = document.getElementById('agentInput');
        if (!harness || !input || harness.state.running) return;
        const draft = input.value;
        const attachments = this._agentState.attachments || [];
        this._agentState.attachments = [];
        input.value = harness.goal && harness.goal.status === 'limit_reached'
            ? '/goal resume' : this._agentT('agent_continue_message');
        try {
            await this._agentSend();
        } finally {
            input.value = draft;
            this._agentState.attachments = attachments;
            this._agentRenderAttachments();
            this._agentResizeInput(input);
        }
    }

    // --- images a model does not take --------------------------------------

    // Kept on the model's own entry, where Settings shows it and the user
    // can correct it.
    _agentRememberNoVision(profileId, model) {
        const mods = this._agentMods();
        if (!mods.store || !profileId || !model) return;
        try {
            const profiles = mods.store.loadProfiles(localStorage);
            const profile = profiles.find((p) => p.id === profileId);
            const entry = profile && (profile.models || []).find((m) => m && m.id === model);
            if (!entry || entry.vision === false) return;
            entry.vision = false;
            mods.store.saveProfiles(localStorage, profiles);
        } catch (e) { /* the harness still remembers it for this chat */ }
    }

    // The provider refused a message over its images: what was typed and
    // attached goes back to the composer, and the transcript shows the chat
    // as the model has it.
    _agentOnRefused(outcome) {
        const harness = this._agentCurrentHarness();
        const back = Array.isArray(outcome.withdrawn) ? outcome.withdrawn : [];
        if (back.length) {
            if (harness) this._agentRenderTranscript(harness.messages);
            const input = document.getElementById('agentInput');
            if (input) {
                input.value = back.map((item) => item.text).concat(input.value)
                    .filter((text) => String(text || '').trim()).join('\n');
                this._agentResizeInput(input);
            }
            const staged = back.flatMap((item) => item.attachments || []).map((item) => ({
                ...item, id: 'att-' + Math.random().toString(36).slice(2, 10), reading: false,
                size: item.kind === 'image' ? Math.floor(String(item.data || '').length * 0.75) : String(item.text || '').length,
            }));
            this._agentTakenAttachments = null;
            this._agentState.attachments = staged.concat(this._agentState.attachments || []);
            this._agentRenderAttachments();
            this._agentRenderContextMeter();
        }
        this._agentShowImageRefusal(outcome);
    }

    // Why the message was not sent, what can be done about it, and the
    // buttons that do it.
    _agentShowImageRefusal({ reason, where, model, error }) {
        const transcript = document.getElementById('agentTranscript');
        if (!transcript) return;
        transcript.querySelectorAll('.agent-image-refusal').forEach((node) => node.remove());
        const box = document.createElement('div');
        box.className = 'agent-notice agent-image-refusal';
        box.setAttribute('role', 'alert');
        const line = (className, text) => {
            const el = document.createElement('div');
            el.className = className;
            el.textContent = text;
            box.appendChild(el);
        };
        const invalid = reason === 'image_invalid';
        const history = where === 'history';
        line('agent-image-refusal-title', '⚠ ' + this._agentT(invalid
            ? 'agent_image_refused_invalid'
            : history ? 'agent_image_refused_history' : 'agent_image_refused_message', { model }));
        const vision = [];
        if (!invalid) {
            for (const profile of this._agentProfiles()) {
                for (const entry of profile.models || []) {
                    if (entry && entry.vision === true) vision.push(profile.name + '/' + entry.id);
                }
            }
        }
        line('agent-image-refusal-advice', this._agentT(invalid
            ? 'agent_image_advice_invalid'
            : history ? 'agent_image_advice_history' : 'agent_image_advice_message')
            + (vision.length ? ' ' + this._agentT('agent_image_advice_models', { models: vision.slice(0, 4).join(', ') }) : ''));
        if (error) line('agent-image-refusal-detail', this._agentT('agent_image_refused_detail', { error: String(error).slice(0, 300) }));
        const actions = document.createElement('div');
        actions.className = 'agent-image-refusal-actions';
        const action = (name, labelKey, run) => {
            const btn = document.createElement('button');
            btn.type = 'button';
            btn.className = 'agent-header-btn';
            btn.dataset.action = name;
            btn.textContent = this._agentT(labelKey);
            btn.addEventListener('click', run);
            actions.appendChild(btn);
        };
        if (!invalid) {
            action('model', 'agent_image_action_model', () => {
                const select = document.getElementById('agentModelSelect');
                const face = select && select.parentElement
                    && select.parentElement.querySelector('button, [tabindex="0"]');
                if (face || select) (face || select).focus();
            });
        }
        if ((this._agentState.attachments || []).some((item) => item.kind === 'image')) {
            action('remove', 'agent_image_action_remove', () => {
                this._agentState.attachments = this._agentState.attachments.filter((item) => item.kind !== 'image');
                this._agentRenderAttachments();
                if (!history) box.remove();
            });
        }
        if (history && !invalid) {
            action('omit', 'agent_image_action_omit', () => {
                const harness = this._agentCurrentHarness();
                if (harness && typeof harness.setOmitImages === 'function') harness.setOmitImages(true);
                void this._agentPatchCurrentMeta({ omit_images: true });
                box.remove();
                this._agentAppendNotice(this._agentT('agent_image_omitted_notice', { model }));
            });
        }
        box.appendChild(actions);
        this._agentAppendTranscriptNode(transcript, box);
        this._agentScrollTranscript();
    }

    // A permission answer that could not be remembered — the shared table
    // refused the write, or could not be read back after it (issue #16,
    // review round 5). The harness applied it to that call only; the user is
    // told so, in the page language, instead of the engine's English error.
    _agentNoticePermAnswerNotSaved(detail) {
        const call = detail && detail.call;
        const tool = call && call.name ? String(call.name) : this._agentT('agent_tool_unknown');
        const reason = String((detail && detail.error) || '');
        // Written, but not read back: it may well be on record (issue #16,
        // review round 7) — said apart from an answer that never landed.
        const key = detail && detail.written === true
            ? 'agent_perm_answer_unconfirmed' : 'agent_perm_answer_not_saved';
        this._agentAppendNotice('⚠ ' + this._agentT(key, { tool, reason }));
    }

    // Streaming deltas accumulate a RAW buffer; the DOM node is only a
    // render target (re-rendering from raw, never appending to rendered
    // HTML — that was the O(n²) trap AgentBase hit). 150ms throttle during
    // the stream, one precise full render on completion.
    _agentAppendDelta(text) {
        const transcript = document.getElementById('agentTranscript');
        if (!transcript) return;
        if (!this._agentUi) this._agentUi = { deltaNode: null, deltaRaw: '' };
        this._agentUi.deltaRaw = (this._agentUi.deltaRaw || '') + text;
        if (!this._agentUi.deltaNode || !this._agentUi.deltaNode.isConnected) {
            const node = this._agentMessageNode('assistant', '', {});
            this._agentUi.deltaNode = node.querySelector('.agent-msg-body');
            this._agentUi.deltaMsg = node;
            this._agentAppendTranscriptNode(transcript, node);
        }
        const ui = this._agentUi;
        const renderNow = () => {
            ui.deltaLastRender = Date.now();
            if (ui.deltaNode && ui.deltaRaw != null) this._agentMarkdownRender(ui.deltaNode, ui.deltaRaw);
        };
        const now = Date.now();
        if (!ui.deltaLastRender || now - ui.deltaLastRender >= 150) {
            renderNow();
        } else if (!ui.deltaTimer) {
            ui.deltaTimer = setTimeout(() => {
                ui.deltaTimer = null;
                renderNow();
            }, 150);
        }
        this._agentScrollTranscript();
    }

    _agentAppendAssistant(blocks) {
        const text = (blocks || []).filter((b) => b.type === 'text').map((b) => b.text).join('');
        const ui = this._agentUi;
        const delta = ui && ui.deltaNode;
        const ts = Date.now();
        const thinking = this._agentThinkingText(blocks);
        if (thinking) {
            const transcript = document.getElementById('agentTranscript');
            const streamed = delta && delta.isConnected ? delta.closest('.agent-msg') : null;
            const node = this._agentThinkingNode(thinking);
            // Reasoning comes before the reply it led to, also when the
            // reply has already streamed in.
            if (streamed && streamed.parentNode) streamed.parentNode.insertBefore(node, streamed);
            else if (transcript) this._agentAppendTranscriptNode(transcript, node);
            if (!this._agentReplaying && this._agentTurnNodes) this._agentTurnNodes.push(node);
        }
        if (delta && delta.isConnected) {
            // The streaming node already holds the text — finalize it (meta
            // line + buffer reset), then normalize the body to the final
            // blocks with one precise render.
            const msgNode = this._agentFinalizeDelta(ts);
            if (text) {
                this._agentMarkdownRender(delta, text);
                if (msgNode) {
                    msgNode._agentRawText = text;
                    this._agentAttachBubbleFooter(msgNode, {
                        ts,
                        durationMs: this._agentTurnUserTs ? ts - this._agentTurnUserTs : 0,
                    });
                }
                // Match ACP: seal any preceding tool/thought run above this
                // assistant message and keep assistant prose expanded at top level.
                if (!this._agentReplaying) {
                    this._agentSealLiveProcessSegment();
                }
            } else {
                const node = delta.closest('.agent-msg');
                if (node && node.parentNode) node.remove();
            }
            this._agentScrollTranscript();
            return;
        }
        const durMs = this._agentTurnUserTs ? ts - this._agentTurnUserTs : 0;
        if (text) {
            if (!this._agentReplaying) {
                this._agentSealLiveProcessSegment();
            }
            this._agentAppendMessage('assistant', text, { ts, durationMs: durMs });
        }
    }

    _agentToolCardId(callId) {
        return 'agent-tool-' + String(callId).replace(/[^a-zA-Z0-9_-]/g, '');
    }

    _agentToolInputSummary(name, input) {
        if (!input || typeof input !== 'object') return '';
        const clean = (v, max = 72) => {
            const s = String(v ?? '').replace(/\s+/g, ' ').trim();
            if (!s) return '';
            return s.length > max ? s.slice(0, max - 1) + '…' : s;
        };
        const tool = String(name || '');
        if (tool === 'bash' && input.command) return clean(input.command);
        if (tool === 'page_session_control' && input.action) {
            const extra = input.url || input.session_id || (typeof input.value === 'boolean' ? String(input.value) : '');
            return clean(extra ? `${input.action} · ${extra}` : input.action);
        }
        if (tool === 'page_wait_for' && input.condition) {
            const target = input.selector || input.text || '';
            return clean(target ? `${input.condition} · ${target}` : input.condition);
        }
        if (tool === 'watch_subscribe' && Array.isArray(input.events)) {
            const ev = input.events.slice(0, 3).join(',');
            return clean(input.session_id ? `${ev} · ${input.session_id}` : ev);
        }
        if (tool === 'page_eval' && input.code) return clean(input.code);
        const priorityKeys = [
            'path', 'file_path', 'dir', 'url', 'command', 'cmd',
            'selector', 'action', 'condition', 'query', 'pattern',
            'name', 'prompt', 'text', 'session_id', 'device_id',
            'download_id', 'watch_id', 'id',
        ];
        for (const key of priorityKeys) {
            const val = input[key];
            if (typeof val === 'string' && val.trim()) return clean(val);
            if (typeof val === 'number') return clean(val);
        }
        return '';
    }

    // Tool cards are collapsed <details> by default (R3b): the summary
    // shows status icon + name + arg preview + duration, args/result live in the body.
    // The running spinner in the summary is the activity signal.
    _agentAppendToolStart(call) {
        const transcript = document.getElementById('agentTranscript');
        if (!transcript) return null;
        const existing = document.getElementById(this._agentToolCardId(call.id));
        if (existing) {
            // restored from history — already rendered below its result
            return existing;
        }
        const card = document.createElement('details');
        card.className = 'agent-tool';
        card.id = this._agentToolCardId(call.id);
        card.dataset.t0 = String(Date.now());
        const head = document.createElement('summary');
        head.className = 'agent-tool-head';
        const icon = document.createElement('span');
        icon.className = 'agent-tool-icon agent-tool-running';
        icon.textContent = '◐';
        head.appendChild(icon);
        const name = document.createElement('span');
        name.className = 'agent-tool-name';
        name.textContent = call.name;
        head.appendChild(name);
        const summaryText = this._agentToolInputSummary(call.name, call.input);
        if (summaryText) {
            const summary = document.createElement('span');
            summary.className = 'agent-tool-summary';
            summary.textContent = summaryText;
            summary.title = summaryText;
            head.appendChild(summary);
        }
        const meta = document.createElement('span');
        meta.className = 'agent-tool-meta';
        meta.textContent = '…';
        head.appendChild(meta);
        card.appendChild(head);
        const body = document.createElement('div');
        body.className = 'agent-tool-body';
        const args = document.createElement('pre');
        args.className = 'agent-tool-args';
        args.textContent = JSON.stringify(call.input ?? {}, null, 2);
        body.appendChild(args);
        card.appendChild(body);
        this._agentAppendTranscriptNode(transcript, card);
        // Replay batches are folded by _agentRenderTranscript itself — only
        // live turns collect here for live & turnEnd ACP-style folding.
        if (!this._agentReplaying) {
            if (this._agentTurnTools) this._agentTurnTools.push(card.id);
            if (!this._agentTurnNodes) this._agentTurnNodes = [];
            this._agentTurnNodes.push(card);
            this._agentUpdateLiveFoldGroup();
        }
        this._agentScrollTranscript();
        return card;
    }

    // What a tool card shows as a call's result. Errors the harness writes
    // itself — a call refused for its arguments, one not run because the
    // permission rules could not be read, an MCP server or plugin that
    // changed while the call waited or since its instance started, a server
    // whose remembered grants could not be withdrawn — are English for the
    // model, and shown as they were, reached the user in English too (issue
    // #16, review round 4 ⑨). The agent modules carry no translations; the
    // panel is where the user's language comes in. Such an error is
    // recognised by its exact text — as the system strips are by their
    // marker (_agentSystemStripKind) — and shown from the dictionary;
    // anything else is tool output and is shown as it is. Each entry repeats
    // the English text as core.js / mcp.js write it: the transcript tests
    // drive those modules and read what this shows, so a rewording there
    // turns them red instead of quietly showing English again.
    //
    // Who wrote the error decides, not its text alone (issue #16, review
    // round 5): a plugin, or a script the model wrote, can throw the very
    // same words for a call that did run — a card then said of a call that
    // ran that it was not run. Each entry starts with the harness's code for
    // it (core.js HARNESS_ERROR_CODES). Shown live ('live'), the harness's
    // toolEnd event carries that code for a refusal it wrote, and only the
    // entries under that code are looked at — whatever the text; without a
    // code, nothing is. A code may have two sentences: one for a debt known
    // before anything was started, one for a change the listing that started
    // the server found only then (issue #16, review round 10).
    // Replayed ('replay'), the event is long gone: the text is read only for
    // a result that no plugin and no sandboxed script can have written — a
    // bare one (the harness's own tools) or one from an MCP server (a
    // server's own error is its result, not an error block). A result from a
    // plugin or from js_run is shown as it is.
    _agentToolResultText(block, shown = 'replay', code = null) {
        const content = String((block && block.content) || '');
        if (!block || !block.is_error) return content;
        // Results of MCP servers (and of files, terminals, the relay) travel
        // inside the untrusted block of W8-05; a harness error written for
        // such a tool sits in it.
        const wrapped = /^<tool_output source="([A-Za-z0-9_-]+)" untrusted="true">\n([\s\S]*)\n<\/tool_output>$/.exec(content);
        const text = (wrapped ? wrapped[2] : content).replace(/^ERROR: /, '');
        const harnessErrors = [
            ['invalid_json_args',
                'the arguments of this call are not valid JSON, so it was not run — send them as a JSON object',
                'agent_tool_error_invalid_json_args'],
            ['rules_unreadable', /^not run: the permission rules could not be read \((.*)\)$/,
                'agent_tool_error_rules_unreadable', (m) => ({ reason: m[1] })],
            ['stale_call', 'not run: the MCP server or the plugin behind this call changed while the call was waiting'
                + ' — call again to be asked anew', 'agent_tool_error_stale_call'],
            ['stale_target', /^not run: the terminal session this call was approved for is not the same target now \(.*\) — call again to be asked anew$/,
                'agent_tool_error_stale_target'],
            ['allow_withdrawn',
                'not run: the permission that allowed this call was withdrawn while the call was waiting — call again to be asked anew',
                'agent_tool_error_allow_withdrawn'],
            ['mcp_revocation_pending',
                /^MCP server (.+) changed its tools; its remembered grants are not withdrawn yet, so nothing runs on it — it is tried again on the next request$/,
                'agent_tool_error_mcp_revocation_pending', (m) => ({ server: m[1] })],
            // Found by the listing that started the server (issue #16,
            // review round 10): the same code, and the sentence says what did
            // happen on it — started, tools listed, nothing called.
            ['mcp_revocation_pending',
                /^MCP server (.+) changed its tools; its remembered grants are not withdrawn yet\. The server was started and its tools listed for this request, but no tool was called on it and the listing returns nothing — it is tried again on the next request$/,
                'agent_tool_error_mcp_revocation_pending_started', (m) => ({ server: m[1] })],
            // The same two situations of a debt with no change of the tools
            // known — a server seen for the first time (issue #16, review
            // round 11): the sentence does not say the tools changed.
            ['mcp_revocation_pending',
                /^MCP server (.+)'s remembered grants are not withdrawn yet, so nothing runs on it — it is tried again on the next request$/,
                'agent_tool_error_mcp_revocation_pending_no_change_known', (m) => ({ server: m[1] })],
            ['mcp_revocation_pending',
                /^MCP server (.+)'s remembered grants are not withdrawn yet\. The server was started and its tools listed for this request, but no tool was called on it and the listing returns nothing — it is tried again on the next request$/,
                'agent_tool_error_mcp_revocation_pending_no_change_known_started', (m) => ({ server: m[1] })],
            ['mcp_instance_stale', /^MCP server (.+) changed its tools since this instance started — call mcp_list_tools again$/,
                'agent_tool_error_mcp_instance_stale', (m) => ({ server: m[1] })],
            ['mcp_fingerprints_unreadable',
                /^MCP server (.+)'s record of tool sets cannot be read, so nothing runs on it — it is tried again on the next request$/,
                'agent_tool_error_mcp_fingerprints_unreadable', (m) => ({ server: m[1] })],
            // As above (issue #16, review round 10).
            ['mcp_fingerprints_unreadable',
                /^MCP server (.+)'s record of tool sets cannot be read\. The server was started and its tools listed for this request, but no tool was called on it and the listing returns nothing — it is tried again on the next request$/,
                'agent_tool_error_mcp_fingerprints_unreadable_started', (m) => ({ server: m[1] })],
            // A listing of the instance under way and nothing owed (issue
            // #16, review round 21): nothing runs until it has ended.
            ['mcp_relisting', /^MCP server (.+) is having its tools listed right now, so nothing runs on it — it is tried again on the next request$/,
                'agent_tool_error_mcp_relisting', (m) => ({ server: m[1] })],
        ];
        // What earlier builds wrote (issue #16, review round 11), read on
        // replay only — no event of the harness says these to-day. Up to
        // review round 9 the two situations of a code were one sentence; a
        // result stored by such a build does not say whether the server had
        // been started for that request, so neither of the two texts above is
        // put on it: one that gives the reason, and no more. Round 10 had
        // replaced these two matchers by its new sentences, and a replayed
        // card showed the English and the wrapping tag.
        const storedByEarlierBuilds = [
            ['mcp_revocation_pending',
                /^MCP server (.+) changed its tools; its remembered grants are not withdrawn yet, so nothing runs on it$/,
                'agent_tool_error_mcp_revocation_pending_recorded', (m) => ({ server: m[1] })],
            ['mcp_fingerprints_unreadable',
                /^MCP server (.+)'s record of tool sets cannot be read, so nothing runs on it — it is tried again once the record can be read$/,
                'agent_tool_error_mcp_fingerprints_unreadable_recorded', (m) => ({ server: m[1] })],
        ];
        const candidates = shown === 'live'
            ? harnessErrors.filter(([kind]) => kind === code)
            : (!wrapped || wrapped[1] === 'mcp' ? harnessErrors.concat(storedByEarlierBuilds) : []);
        for (const [, match, key, vars] of candidates) {
            const hit = typeof match === 'string' ? text === match : match.exec(text);
            if (hit) return this._agentT(key, vars ? vars(hit) : {});
        }
        return content;
    }

    // durationMs: replay path passes the persisted-timestamp approximation;
    // live calls omit it and the card's own data-t0 clock is used. `shown`
    // and `code` say how an error is read (_agentToolResultText): a replay
    // by default; the live path goes through _agentUpdateToolEnd.
    _agentAppendToolResult(block, durationMs, shown = 'replay', code = null) {
        const card = document.getElementById(this._agentToolCardId(block.tool_use_id));
        if (!card) {
            // History render order: result without a preceding card (compacted
            // history) — render a bare card.
            const transcript = document.getElementById('agentTranscript');
            if (!transcript) return;
            const bare = document.createElement('details');
            bare.className = 'agent-tool';
            bare.id = this._agentToolCardId(block.tool_use_id);
            const head = document.createElement('summary');
            head.className = 'agent-tool-head';
            const icon = document.createElement('span');
            icon.className = 'agent-tool-icon ' + (block.is_error ? 'agent-tool-err' : 'agent-tool-ok');
            icon.textContent = block.is_error ? '✗' : '✓';
            head.appendChild(icon);
            const name = document.createElement('span');
            name.className = 'agent-tool-name';
            name.textContent = 'tool';
            head.appendChild(name);
            bare.appendChild(head);
            const out = document.createElement('pre');
            out.className = 'agent-tool-result';
            out.textContent = this._agentToolResultText(block, shown, code);
            bare.appendChild(out);
            this._agentAppendTranscriptNode(transcript, bare);
            return;
        }
        const head = card.querySelector('.agent-tool-head');
        card.classList.toggle('status-failed', !!block.is_error);
        if (head) {
            const icon = head.querySelector('.agent-tool-icon');
            if (icon) {
                icon.className = 'agent-tool-icon ' + (block.is_error ? 'agent-tool-err' : 'agent-tool-ok');
                icon.textContent = block.is_error ? '✗' : '✓';
            }
            const meta = head.querySelector('.agent-tool-meta');
            if (meta) {
                const t0 = Number(card.dataset.t0) || 0;
                const durMs = (durationMs > 0) ? durationMs : (t0 ? Date.now() - t0 : 0);
                const durText = this._agentFmtDuration(durMs);
                meta.textContent = block.is_error
                    ? (durText ? durText + ' · ' + this._agentT('agent_tool_error') : this._agentT('agent_tool_error'))
                    : durText;
            }
        }
        const out = document.createElement('pre');
        out.className = 'agent-tool-result';
        out.textContent = this._agentToolResultText(block, shown, code);
        const body = card.querySelector('.agent-tool-body');
        (body || card).appendChild(out);
        if (Array.isArray(block.images) && block.images.length) {
            const imgWrap = document.createElement('div');
            imgWrap.className = 'agent-tool-images';
            for (const img of block.images) {
                if (!img || !img.data) continue;
                const fig = document.createElement('figure');
                fig.className = 'agent-tool-image-item';
                const el = document.createElement('img');
                el.className = 'agent-tool-image-thumb is-clickable';
                el.src = 'data:' + (img.media_type || 'image/png') + ';base64,' + img.data;
                el.alt = String(img.name || 'image');
                el.title = this._agentT('acp_attach_preview_local');
                el.addEventListener('click', (ev) => {
                    ev.stopPropagation();
                    this._agentOpenAttachmentPreview({
                        kind: 'image',
                        name: String(img.name || 'image.png'),
                        media_type: String(img.media_type || 'image/png'),
                        data: img.data,
                    }, el);
                });
                fig.appendChild(el);
                if (img.name) {
                    const cap = document.createElement('figcaption');
                    cap.textContent = String(img.name);
                    fig.appendChild(cap);
                }
                imgWrap.appendChild(fig);
            }
            (body || card).appendChild(imgWrap);
        }
        const foldGroup = card.closest('.agent-fold-group');
        if (foldGroup) this._agentRefreshFoldGroup(foldGroup);
        this._agentScrollTranscript();
    }

    // The live path (ui.onToolEnd): `code` is what the harness gave with the
    // event — its own mark on a refusal it wrote, absent for anything a tool
    // reported.
    _agentUpdateToolEnd(call, block, code, timing = null) {
        const durMs = timing && typeof timing.durationMs === 'number' ? timing.durationMs : undefined;
        this._agentAppendToolResult(block, durMs, 'live', code);
    }

    _agentShortId(id) {
        const s = String(id || '').trim();
        if (s.length <= 18) return s;
        return s.slice(0, 8) + '…' + s.slice(-8);
    }

    _agentCreateIdChip(fullId) {
        const id = String(fullId || '').trim();
        const short = this._agentShortId(id);
        const expandable = id.length > 18;
        const chip = document.createElement('button');
        chip.type = 'button';
        chip.className = 'osan-scope-id-chip' + (expandable ? ' is-expandable' : '');
        chip.dataset.fullId = id;
        chip.textContent = short;
        if (expandable) {
            chip.title = this._agentT('osan_scope_id_expand_title');
            chip.setAttribute('aria-expanded', 'false');
            chip.addEventListener('click', (ev) => {
                ev.preventDefault();
                ev.stopPropagation();
                const expanded = chip.classList.toggle('is-expanded');
                chip.textContent = expanded ? id : short;
                chip.title = this._agentT(expanded ? 'osan_scope_id_collapse_title' : 'osan_scope_id_expand_title');
                chip.setAttribute('aria-expanded', expanded ? 'true' : 'false');
            });
        } else {
            chip.disabled = true;
            chip.title = id;
        }
        return chip;
    }

    _agentResolveTargetMeta(deviceId, sessionId) {
        const sid = String(sessionId || '').trim();
        const rawSessions = Array.isArray(this.sessions) ? this.sessions : [];
        const sess = sid ? rawSessions.find((s) => s && (s.id === sid || s.session_id === sid)) : null;
        const pendingName = sid && this._agentPendingCreates && typeof this._agentPendingCreates.get === 'function'
            ? String(this._agentPendingCreates.get(sid)?.params?.name || '').trim()
            : '';
        const tilde = sid.indexOf('~');
        const effectiveDeviceId = String(
            deviceId || (sess && sess.device_id) || (tilde > 0 ? sid.slice(0, tilde) : '')
        ).trim();
        const rawDevices = [
            ...(Array.isArray(this.allDevices) ? this.allDevices : []),
            ...(Array.isArray(this.devices) ? this.devices : []),
            ...(Array.isArray(this.clients) ? this.clients : []),
        ];
        const dev = effectiveDeviceId
            ? rawDevices.find((d) => d && (d.device_id === effectiveDeviceId || d.id === effectiveDeviceId))
            : null;
        const deviceName = String(
            (dev && (this._agentPermDeviceLabel(dev) || dev.device_name || dev.name))
            || (sess && sess.device_name)
            || ''
        ).trim();
        const deviceOs = String((dev && (dev.client_os || dev.platform || dev.os_type || dev.os)) || '').trim();
        const deviceOnline = dev ? (typeof dev.connected === 'boolean' ? dev.connected : dev.online !== false) : null;
        const sessionName = String((sess && sess.name) || pendingName || '').trim();
        const sessionKind = sess
            ? (sess.session_kind === 'acp' ? `ACP · ${sess.agent_id || 'agent'}` : 'PTY')
            : '';
        return {
            sessionId: sid,
            sessionName,
            sessionKind,
            deviceId: effectiveDeviceId,
            deviceName,
            deviceOs,
            deviceOnline,
        };
    }

    _agentBuildTargetCard(rows) {
        const card = document.createElement('div');
        card.className = 'osan-scope-target-card';
        for (const r of rows) {
            if (!r) continue;
            const row = document.createElement('div');
            row.className = 'osan-scope-target-row';
            const label = document.createElement('span');
            label.className = 'osan-scope-target-label';
            label.textContent = r.label;
            const val = document.createElement('div');
            val.className = 'osan-scope-target-value';
            const primary = document.createElement('div');
            primary.className = 'osan-scope-target-primary';
            primary.textContent = r.primary;
            val.appendChild(primary);
            if (r.meta) {
                const meta = document.createElement('span');
                meta.className = 'osan-scope-target-meta';
                meta.textContent = r.meta;
                primary.appendChild(meta);
            }
            if (r.id) {
                val.appendChild(this._agentCreateIdChip(r.id));
            }
            row.append(label, val);
            card.appendChild(row);
        }
        return card;
    }

    _agentSetPillLabel(btn, fullText, compactText) {
        btn.textContent = '';
        const full = document.createElement('span');
        full.className = 'osan-pill-full';
        full.textContent = fullText;
        const compact = document.createElement('span');
        compact.className = 'osan-pill-compact';
        compact.setAttribute('aria-hidden', 'true');
        compact.textContent = compactText;
        btn.append(full, compact);
    }

    _agentRenderScopeBadge(scope) {
        const btn = document.getElementById('agentScopeBtn');
        if (!btn) return;
        const norm = (scope && window.__omtAgentStore && window.__omtAgentStore.normalizeScope)
            ? window.__omtAgentStore.normalizeScope(scope)
            : { mode: 'scoped', deviceIds: [], sessionIds: [] };
        btn.classList.toggle('is-scoped', norm.mode === 'scoped');
        if (norm.mode === 'scoped') {
            const dc = norm.deviceIds.length;
            const sc = norm.sessionIds.length;
            const total = dc + sc;
            const fullText = total === 0
                ? '🔒 ' + this._agentT('osan_scope_pill_empty')
                : '🔒 ' + this._agentT('osan_scope_pill_scoped', { n: total });
            this._agentSetPillLabel(btn, fullText, '🔒 ' + total);
            const fullDetail = total === 0
                ? this._agentT('osan_scope_empty')
                : this._agentT('osan_scope_scoped', { devices: dc, sessions: sc });
            btn.title = fullDetail;
            btn.setAttribute('aria-label', fullDetail);
        } else {
            this._agentSetPillLabel(
                btn,
                '🌐 ' + this._agentT('osan_scope_pill_all'),
                '🌐 ' + this._agentT('osan_scope_pill_all_short'),
            );
            const fullDetail = this._agentT('osan_scope_all');
            btn.title = fullDetail;
            btn.setAttribute('aria-label', fullDetail);
        }
    }

    _agentBuildScopePickers(selectedDevices, selectedSessions, opts = {}) {
        const pickerWrap = document.createElement('div');
        pickerWrap.className = 'osan-scope-picker-wrap';
        const requestedDevices = new Set(opts.requestedDevices || []);
        const requestedSessions = new Set(opts.requestedSessions || []);

        // Build deduplicated device entries (+ any requested/selected IDs missing from cache).
        const rawDevices = [
            ...(Array.isArray(this.allDevices) ? this.allDevices : []),
            ...(Array.isArray(this.devices) ? this.devices : []),
            ...(Array.isArray(this.clients) ? this.clients : []),
        ];
        const devMap = new Map();
        for (const d of rawDevices) {
            const did = String((d && (d.device_id || d.id)) || '').trim();
            if (!did || devMap.has(did)) continue;
            const devOnline = typeof d.connected === 'boolean' ? d.connected : d.online !== false;
            const devOs = String(d.client_os || d.platform || d.os_type || d.os || '').trim();
            devMap.set(did, {
                id: did,
                name: String(d.device_name || d.name || did),
                meta: (devOnline ? 'online' : 'offline') + (devOs ? ` · ${devOs}` : ''),
            });
        }
        for (const did of [...requestedDevices, ...selectedDevices]) {
            if (!did || devMap.has(did)) continue;
            devMap.set(did, {
                id: did,
                name: this._agentT('osan_scope_unknown_device'),
                meta: '',
            });
        }
        const deviceItems = Array.from(devMap.values()).sort((a, b) => {
            const ar = requestedDevices.has(a.id) ? 2 : (selectedDevices.has(a.id) ? 1 : 0);
            const br = requestedDevices.has(b.id) ? 2 : (selectedDevices.has(b.id) ? 1 : 0);
            return br - ar;
        });

        // Build deduplicated session entries (+ any requested/selected IDs missing from cache).
        const rawSessions = Array.isArray(this.sessions) ? this.sessions : [];
        const sessMap = new Map();
        for (const s of rawSessions) {
            const sid = String((s && (s.id || s.session_id)) || '').trim();
            if (!sid || sessMap.has(sid)) continue;
            const meta = this._agentResolveTargetMeta(s.device_id || '', sid);
            const devPart = meta.deviceName || meta.deviceId;
            sessMap.set(sid, {
                id: sid,
                name: String(s.name || meta.sessionName || this._agentT('osan_scope_unnamed_session')),
                rightLabel: devPart || '',
                deviceName: meta.deviceName || '',
                deviceId: meta.deviceId || '',
                meta: s.session_kind === 'acp' ? `ACP · ${s.agent_id || 'agent'}` : 'PTY',
            });
        }
        for (const sid of [...requestedSessions, ...selectedSessions]) {
            if (!sid || sessMap.has(sid)) continue;
            const meta = this._agentResolveTargetMeta('', sid);
            const devPart = meta.deviceName || meta.deviceId;
            sessMap.set(sid, {
                id: sid,
                name: meta.sessionName || this._agentT('osan_scope_unnamed_session'),
                rightLabel: devPart || '',
                deviceName: meta.deviceName || '',
                deviceId: meta.deviceId || '',
                meta: meta.sessionKind || '',
            });
        }
        const sessionItems = Array.from(sessMap.values()).sort((a, b) => {
            const ar = requestedSessions.has(a.id) ? 2 : (selectedSessions.has(a.id) ? 1 : 0);
            const br = requestedSessions.has(b.id) ? 2 : (selectedSessions.has(b.id) ? 1 : 0);
            return br - ar;
        });

        // Two independent tabs: Devices & Sessions.
        let activeTab = opts.initialTab
            || ((requestedSessions.size > 0 || (selectedSessions.size > 0 && selectedDevices.size === 0))
                ? 'sessions' : 'devices');
        const tabBar = document.createElement('div');
        tabBar.className = 'osan-scope-tabs';
        tabBar.setAttribute('role', 'tablist');
        const devTabBtn = document.createElement('button');
        devTabBtn.type = 'button';
        devTabBtn.className = 'osan-scope-tab';
        devTabBtn.dataset.tab = 'devices';
        devTabBtn.setAttribute('role', 'tab');
        const sessTabBtn = document.createElement('button');
        sessTabBtn.type = 'button';
        sessTabBtn.className = 'osan-scope-tab';
        sessTabBtn.dataset.tab = 'sessions';
        sessTabBtn.setAttribute('role', 'tab');
        tabBar.append(devTabBtn, sessTabBtn);
        pickerWrap.appendChild(tabBar);

        // Real-time search input (matches name, ID, device name, metadata).
        const filterInput = document.createElement('input');
        filterInput.type = 'search';
        filterInput.className = 'osan-scope-filter';
        filterInput.placeholder = this._agentT('osan_scope_filter_placeholder');
        filterInput.setAttribute('aria-label', this._agentT('osan_scope_filter_placeholder'));
        pickerWrap.appendChild(filterInput);

        const devList = document.createElement('div');
        devList.className = 'osan-scope-check-list';
        devList.dataset.panel = 'devices';
        const sessList = document.createElement('div');
        sessList.className = 'osan-scope-check-list';
        sessList.dataset.panel = 'sessions';

        const updateTabLabels = () => {
            devTabBtn.textContent = `${this._agentT('osan_scope_tab_devices')} (${selectedDevices.size}/${deviceItems.length})`;
            sessTabBtn.textContent = `${this._agentT('osan_scope_tab_sessions')} (${selectedSessions.size}/${sessionItems.length})`;
            devTabBtn.classList.toggle('is-active', activeTab === 'devices');
            sessTabBtn.classList.toggle('is-active', activeTab === 'sessions');
            devTabBtn.setAttribute('aria-selected', activeTab === 'devices' ? 'true' : 'false');
            sessTabBtn.setAttribute('aria-selected', activeTab === 'sessions' ? 'true' : 'false');
            devList.hidden = activeTab !== 'devices';
            sessList.hidden = activeTab !== 'sessions';
        };

        const renderRows = (container, items, selectedSet, requestedSet, emptyKey) => {
            container.textContent = '';
            const q = String(filterInput.value || '').trim().toLowerCase();
            if (!items.length) {
                const none = document.createElement('div');
                none.className = 'osan-scope-empty';
                none.textContent = this._agentT(emptyKey);
                container.appendChild(none);
                return;
            }
            let shown = 0;
            for (const item of items) {
                if (q) {
                    const hay = `${item.name} ${item.id} ${item.deviceName || ''} ${item.deviceId || ''} ${item.meta || ''}`.toLowerCase();
                    if (!hay.includes(q)) continue;
                }
                shown += 1;
                const row = document.createElement('label');
                row.className = 'osan-scope-check-row' + (requestedSet.has(item.id) ? ' is-requested' : '');
                row.dataset.itemId = item.id;
                const cb = document.createElement('input');
                cb.type = 'checkbox';
                cb.checked = selectedSet.has(item.id);
                cb.addEventListener('change', () => {
                    if (cb.checked) selectedSet.add(item.id);
                    else selectedSet.delete(item.id);
                    updateTabLabels();
                });
                const info = document.createElement('div');
                info.className = 'osan-scope-check-info';
                const top = document.createElement('div');
                top.className = 'osan-scope-check-top';
                const lbl = document.createElement('span');
                lbl.className = 'osan-scope-check-label';
                lbl.textContent = item.name;
                lbl.title = item.name;
                top.appendChild(lbl);
                if (item.rightLabel) {
                    const dev = document.createElement('span');
                    dev.className = 'osan-scope-check-device';
                    dev.textContent = item.rightLabel;
                    dev.title = item.rightLabel;
                    top.appendChild(dev);
                }
                if (requestedSet.has(item.id)) {
                    const badge = document.createElement('span');
                    badge.className = 'osan-scope-req-badge';
                    badge.textContent = this._agentT('osan_scope_requested_badge');
                    top.appendChild(badge);
                }
                const sub = document.createElement('div');
                sub.className = 'osan-scope-check-sub';
                sub.appendChild(this._agentCreateIdChip(item.id));
                if (item.meta) {
                    const meta = document.createElement('span');
                    meta.className = 'osan-scope-check-meta';
                    meta.textContent = item.meta;
                    meta.title = item.meta;
                    sub.appendChild(meta);
                }
                info.append(top, sub);
                row.append(cb, info);
                container.appendChild(row);
            }
            if (!shown) {
                const none = document.createElement('div');
                none.className = 'osan-scope-empty';
                none.textContent = this._agentT('osan_scope_no_match');
                container.appendChild(none);
            }
        };

        const rerender = () => {
            renderRows(devList, deviceItems, selectedDevices, requestedDevices, 'osan_scope_no_devices');
            renderRows(sessList, sessionItems, selectedSessions, requestedSessions, 'osan_scope_no_sessions');
        };
        devTabBtn.addEventListener('click', () => { activeTab = 'devices'; updateTabLabels(); });
        sessTabBtn.addEventListener('click', () => { activeTab = 'sessions'; updateTabLabels(); });
        filterInput.addEventListener('input', rerender);

        pickerWrap.append(devList, sessList);
        rerender();
        updateTabLabels();
        return pickerWrap;
    }

    async _agentAskScopeGrant(info = {}) {
        const { kind, toolName, deviceId, sessionId, signal } = info;
        const nodes = [];
        if (kind === 'device') {
            const meta = this._agentResolveTargetMeta(deviceId, '');
            const devDisplay = meta.deviceName || meta.deviceId || '—';
            const p = document.createElement('p');
            p.textContent = this._agentT('osan_scope_ask_device', { tool: toolName || '', device: devDisplay });
            nodes.push(p);
            const devMetaParts = [];
            if (meta.deviceOnline !== null) devMetaParts.push(meta.deviceOnline ? 'online' : 'offline');
            if (meta.deviceOs) devMetaParts.push(meta.deviceOs);
            nodes.push(this._agentBuildTargetCard([
                {
                    label: this._agentT('osan_scope_field_device'),
                    primary: meta.deviceName || this._agentT('osan_scope_unknown_device'),
                    meta: devMetaParts.join(' · '),
                    id: meta.deviceId,
                },
                toolName ? { label: this._agentT('osan_scope_field_tool'), primary: toolName } : null,
            ]));
            return await this._agentModal(this._agentT('osan_scope_ask_title'), nodes, [
                { label: this._agentT('osan_scope_grant_device'), value: { action: 'grant_device', deviceId: meta.deviceId || deviceId }, kind: 'primary' },
                { label: this._agentT('osan_scope_grant_all'), value: { action: 'grant_all' } },
                { label: this._agentT('osan_scope_deny'), value: { action: 'deny' }, kind: 'danger', cancel: true },
            ], { signal });
        }
        if (kind === 'session') {
            const meta = this._agentResolveTargetMeta(deviceId, sessionId);
            const sessDisplay = meta.sessionName || this._agentShortId(meta.sessionId) || '—';
            const p = document.createElement('p');
            p.textContent = meta.deviceName
                ? this._agentT('osan_scope_ask_session_with_device', {
                    tool: toolName || '', session: sessDisplay, device: meta.deviceName,
                })
                : this._agentT('osan_scope_ask_session', { tool: toolName || '', session: sessDisplay });
            nodes.push(p);
            const devMetaParts = [];
            if (meta.deviceOnline !== null) devMetaParts.push(meta.deviceOnline ? 'online' : 'offline');
            if (meta.deviceOs) devMetaParts.push(meta.deviceOs);
            nodes.push(this._agentBuildTargetCard([
                {
                    label: this._agentT('osan_scope_field_session'),
                    primary: meta.sessionName || this._agentT('osan_scope_unnamed_session'),
                    meta: meta.sessionKind,
                    id: meta.sessionId,
                },
                (meta.deviceName || meta.deviceId) ? {
                    label: this._agentT('osan_scope_field_device'),
                    primary: meta.deviceName || this._agentT('osan_scope_unknown_device'),
                    meta: devMetaParts.join(' · '),
                    id: meta.deviceId,
                } : null,
                toolName ? { label: this._agentT('osan_scope_field_tool'), primary: toolName } : null,
            ]));
            const buttons = [
                { label: this._agentT('osan_scope_grant_session'), value: { action: 'grant_session', sessionId }, kind: 'primary' },
            ];
            if (meta.deviceId) {
                buttons.push({ label: this._agentT('osan_scope_grant_device'), value: { action: 'grant_device', deviceId: meta.deviceId } });
            }
            buttons.push({ label: this._agentT('osan_scope_grant_all'), value: { action: 'grant_all' } });
            buttons.push({ label: this._agentT('osan_scope_deny'), value: { action: 'deny' }, kind: 'danger', cancel: true });
            return await this._agentModal(this._agentT('osan_scope_ask_title'), nodes, buttons, { signal });
        }
        // kind === 'pick': pre-select explicitly requested or user-mentioned targets when available.
        const preDevices = Array.isArray(info.preselectedDeviceIds) ? info.preselectedDeviceIds.filter(Boolean) : [];
        const preSessions = Array.isArray(info.preselectedSessionIds) ? info.preselectedSessionIds.filter(Boolean) : [];
        const hasPreselect = preDevices.length > 0 || preSessions.length > 0;
        const p = document.createElement('p');
        p.textContent = this._agentT(hasPreselect ? 'osan_scope_ask_preselected' : 'osan_scope_ask_pick', { tool: toolName || '' });
        nodes.push(p);
        if (info.reason) {
            const reasonEl = document.createElement('p');
            reasonEl.className = 'osan-scope-notice';
            reasonEl.textContent = String(info.reason);
            nodes.push(reasonEl);
        }
        const selectedDevices = new Set(preDevices);
        const selectedSessions = new Set(preSessions);
        const body = document.createElement('div');
        body.className = 'osan-scope-modal-body';
        body.appendChild(this._agentBuildScopePickers(selectedDevices, selectedSessions, {
            requestedDevices: preDevices,
            requestedSessions: preSessions,
            initialTab: preSessions.length > 0 ? 'sessions' : 'devices',
        }));
        nodes.push(body);
        const choice = await this._agentModal(this._agentT('osan_scope_ask_title'), nodes, [
            { label: this._agentT('osan_scope_grant_selected'), value: 'selected', kind: 'primary' },
            { label: this._agentT('osan_scope_grant_all'), value: 'all' },
            { label: this._agentT('osan_scope_deny'), value: 'deny', kind: 'danger', cancel: true },
        ], { signal });
        if (choice === 'all') return { action: 'grant_all' };
        if (choice === 'selected') {
            return {
                action: 'grant_selected',
                deviceIds: Array.from(selectedDevices),
                sessionIds: Array.from(selectedSessions),
            };
        }
        return { action: 'deny' };
    }

    async _agentOpenScopeDialog() {
        const state = this._agentState;
        const harness = state && state.harness;
        if (!state || !harness) return;
        const normalize = (window.__omtAgentStore && window.__omtAgentStore.normalizeScope)
            || ((s) => s || { mode: 'scoped', deviceIds: [], sessionIds: [] });
        const rawCur = (state.sessionMeta && state.sessionMeta.scope) || harness.scope;
        const cur = rawCur ? normalize(rawCur) : { mode: 'scoped', deviceIds: [], sessionIds: [] };
        let mode = cur.mode;
        const selectedDevices = new Set(cur.deviceIds);
        const selectedSessions = new Set(cur.sessionIds);

        const body = document.createElement('div');
        body.className = 'osan-scope-modal-body';

        const modeRow = document.createElement('div');
        modeRow.className = 'osan-scope-mode-row';
        const makeModeOpt = (val, labelKey) => {
            const btn = document.createElement('button');
            btn.type = 'button';
            btn.className = 'osan-scope-mode-btn' + (mode === val ? ' is-active' : '');
            btn.textContent = this._agentT(labelKey);
            btn.dataset.mode = val;
            btn.addEventListener('click', () => {
                mode = val;
                modeRow.querySelectorAll('.osan-scope-mode-btn').forEach((b) => {
                    b.classList.toggle('is-active', b.dataset.mode === mode);
                });
                pickerWrap.hidden = mode !== 'scoped';
            });
            return btn;
        };
        modeRow.append(
            makeModeOpt('scoped', 'osan_scope_mode_scoped'),
            makeModeOpt('all', 'osan_scope_mode_all'),
        );
        body.appendChild(modeRow);

        const notice = document.createElement('p');
        notice.className = 'osan-scope-notice';
        notice.textContent = this._agentT('osan_scope_notice');
        body.appendChild(notice);

        const pickerWrap = this._agentBuildScopePickers(selectedDevices, selectedSessions);
        pickerWrap.hidden = mode !== 'scoped';
        body.appendChild(pickerWrap);

        const ok = await this._agentModal(this._agentT('osan_scope_title'), [body], [
            { label: this._agentT('agent_cancel'), value: false, cancel: true },
            { label: this._agentT('agent_save'), value: true, kind: 'primary' },
        ]);
        if (!ok) return;
        const nextScope = normalize(mode === 'scoped'
            ? { mode: 'scoped', deviceIds: Array.from(selectedDevices), sessionIds: Array.from(selectedSessions) }
            : { mode: 'all', deviceIds: [], sessionIds: [] });
        harness.setScope(nextScope);
        if (state.sessionMeta) state.sessionMeta.scope = nextScope;
        if (state.draftMeta && state.draftMeta.id === state.sessionId) {
            state.draftMeta.scope = nextScope;
        } else if (state.sessionId) {
            await this._agentUpdateMeta(state.sessionId, { scope: nextScope });
        }
        this._agentPruneRevokedWatchers(state.sessionId, nextScope);
        this._agentRenderScopeBadge(nextScope);
        this._agentRenderSessionList();
    }

    async _agentEnsureStoreHandle() {
        if (this._agentStore) return this._agentStore;
        const mods = this._agentMods && this._agentMods();
        if (!mods || !mods.store || typeof mods.store.openAgentDb !== 'function') return null;
        if (!this._agentDb) this._agentDb = await mods.store.openAgentDb();
        this._agentStore = new mods.store.AgentStore(this._agentDb);
        return this._agentStore;
    }

    _agentApplyExternalScopeUpdate(chatId, nextScope) {
        if (!chatId || !nextScope) return;
        const normalize = (window.__omtAgentStore && window.__omtAgentStore.normalizeScope)
            || ((s) => s || { mode: 'scoped', deviceIds: [], sessionIds: [] });
        const normalized = normalize(nextScope);
        const state = this._agentState;
        const run = this._agentRunMap && this._agentRunMap().get(chatId);
        if (run && run.harness && typeof run.harness.setScope === 'function') {
            run.harness.setScope(normalized);
        }
        if (run && run.meta) run.meta.scope = normalized;
        if (!state) return;
        if (Array.isArray(state.sessions)) {
            const idx = state.sessions.findIndex((m) => m && m.id === chatId);
            if (idx >= 0) state.sessions[idx] = Object.assign({}, state.sessions[idx], { scope: normalized });
        }
        if (state.draftMeta && state.draftMeta.id === chatId) {
            state.draftMeta.scope = normalized;
        }
        if (state.sessionId === chatId) {
            if (state.harness && typeof state.harness.setScope === 'function') {
                state.harness.setScope(normalized);
            }
            if (state.sessionMeta) state.sessionMeta.scope = normalized;
            this._agentRenderScopeBadge?.(normalized);
        }
        this._agentPruneRevokedWatchers(chatId, normalized);
        this._agentRenderSessionList?.();
    }

    async openAgentGrantTargetDialog(target) {
        if (!this._agentEnabled() || !target || !target.id) return false;
        const kind = target.kind === 'device' ? 'device' : 'session';
        const targetId = String(target.id);
        const targetName = String(target.name || targetId);
        const targetDeviceId = kind === 'device' ? targetId : String(target.deviceId || '');
        const targetDeviceName = String(target.deviceName || '');
        const normalize = (window.__omtAgentStore && window.__omtAgentStore.normalizeScope)
            || ((s) => s || { mode: 'scoped', deviceIds: [], sessionIds: [] });

        let store = null;
        let metas = [];
        try {
            store = await this._agentEnsureStoreHandle();
            if (store && typeof store.listMetas === 'function') {
                metas = await store.listMetas();
            }
        } catch (e) {
            this.showToast?.(String(e && e.message || e), 2600);
            return false;
        }
        const byId = new Map();
        for (const m of (metas || [])) {
            if (m && m.id && !m.archived) byId.set(m.id, m);
        }
        if (this._agentState?.draftMeta?.id && !byId.has(this._agentState.draftMeta.id)) {
            byId.set(this._agentState.draftMeta.id, this._agentState.draftMeta);
        }
        const chats = Array.from(byId.values()).sort((a, b) => {
            if (!!a.pinned !== !!b.pinned) return a.pinned ? -1 : 1;
            return (b.updated_at || b.created_at || 0) - (a.updated_at || a.created_at || 0);
        });

        const initialGranted = new Set();
        const allAccessIds = new Set();
        const viaDeviceIds = new Set();
        for (const m of chats) {
            const sc = normalize(m.scope);
            if (sc.mode === 'all') {
                allAccessIds.add(m.id);
            } else if (kind === 'device') {
                if (sc.deviceIds.includes(targetId)) initialGranted.add(m.id);
            } else {
                if (sc.sessionIds.includes(targetId)) initialGranted.add(m.id);
                if (targetDeviceId && sc.deviceIds.includes(targetDeviceId)) viaDeviceIds.add(m.id);
            }
        }
        const selected = new Set(initialGranted);

        const body = document.createElement('div');
        body.className = 'osan-scope-modal-body osan-grant-modal-body';

        const card = document.createElement('div');
        card.className = 'osan-grant-target-card';
        const cardTop = document.createElement('div');
        cardTop.className = 'osan-scope-check-top';
        const kindPill = document.createElement('span');
        kindPill.className = 'osan-grant-kind-pill';
        kindPill.textContent = this._agentT(kind === 'device' ? 'osan_grant_target_device' : 'osan_grant_target_session');
        const nameEl = document.createElement('span');
        nameEl.className = 'osan-scope-check-label';
        nameEl.textContent = targetName;
        nameEl.title = targetName;
        cardTop.append(kindPill, nameEl);
        if (kind === 'session' && targetDeviceName) {
            const devEl = document.createElement('span');
            devEl.className = 'osan-scope-check-device';
            devEl.textContent = targetDeviceName;
            cardTop.appendChild(devEl);
        }
        const cardSub = document.createElement('div');
        cardSub.className = 'osan-scope-check-sub';
        cardSub.appendChild(this._agentCreateIdChip(targetId));
        card.append(cardTop, cardSub);
        body.appendChild(card);

        const hint = document.createElement('p');
        hint.className = 'osan-scope-notice osan-grant-hint';
        hint.textContent = this._agentT('osan_grant_hint');
        body.appendChild(hint);

        const filterInput = document.createElement('input');
        filterInput.type = 'search';
        filterInput.className = 'osan-scope-filter';
        filterInput.placeholder = this._agentT('osan_grant_filter_placeholder');
        filterInput.setAttribute('aria-label', filterInput.placeholder);
        body.appendChild(filterInput);

        const listEl = document.createElement('div');
        listEl.className = 'osan-scope-check-list';
        body.appendChild(listEl);

        const renderChats = () => {
            listEl.textContent = '';
            if (!chats.length) {
                const empty = document.createElement('div');
                empty.className = 'osan-scope-empty';
                empty.textContent = this._agentT('osan_grant_empty_chats');
                listEl.appendChild(empty);
                return;
            }
            const q = String(filterInput.value || '').trim().toLowerCase();
            let shown = 0;
            for (const chat of chats) {
                const title = String(chat.title || this._agentT('acp_history_untitled') || 'Untitled');
                const preview = String(chat.preview || '');
                const model = String(chat.model || '');
                if (q) {
                    const hay = `${title} ${chat.id} ${preview} ${model}`.toLowerCase();
                    if (!hay.includes(q)) continue;
                }
                shown += 1;
                const isAll = allAccessIds.has(chat.id);
                const isChecked = isAll || selected.has(chat.id);
                const row = document.createElement('label');
                row.className = 'osan-scope-check-row' + (isChecked ? ' is-requested' : '');
                row.dataset.chatId = chat.id;
                const cb = document.createElement('input');
                cb.type = 'checkbox';
                cb.checked = isChecked;
                cb.disabled = isAll;
                if (!isAll) {
                    cb.addEventListener('change', () => {
                        if (cb.checked) selected.add(chat.id);
                        else selected.delete(chat.id);
                        row.classList.toggle('is-requested', cb.checked);
                    });
                }
                const info = document.createElement('div');
                info.className = 'osan-scope-check-info';
                const top = document.createElement('div');
                top.className = 'osan-scope-check-top';
                const lbl = document.createElement('span');
                lbl.className = 'osan-scope-check-label';
                lbl.textContent = title;
                lbl.title = title;
                top.appendChild(lbl);
                if (isAll) {
                    const b = document.createElement('span');
                    b.className = 'osan-scope-req-badge';
                    b.textContent = this._agentT('osan_grant_badge_all');
                    top.appendChild(b);
                } else if (viaDeviceIds.has(chat.id)) {
                    const b = document.createElement('span');
                    b.className = 'osan-scope-req-badge';
                    b.textContent = this._agentT('osan_grant_badge_via_device');
                    top.appendChild(b);
                } else if (initialGranted.has(chat.id)) {
                    const b = document.createElement('span');
                    b.className = 'osan-scope-req-badge';
                    b.textContent = this._agentT('osan_grant_badge_granted');
                    top.appendChild(b);
                }
                const ts = chat.updated_at || chat.created_at;
                if (ts) {
                    const fmt = this._agentFmtTs(ts);
                    if (fmt) {
                        const timeEl = document.createElement('span');
                        timeEl.className = 'osan-scope-check-device';
                        timeEl.textContent = fmt;
                        top.appendChild(timeEl);
                    }
                }
                const sub = document.createElement('div');
                sub.className = 'osan-scope-check-sub';
                sub.appendChild(this._agentCreateIdChip(chat.id));
                info.append(top, sub);
                row.append(cb, info);
                listEl.appendChild(row);
            }
            if (!shown) {
                const empty = document.createElement('div');
                empty.className = 'osan-scope-empty';
                empty.textContent = this._agentT('osan_grant_filter_empty');
                listEl.appendChild(empty);
            }
        };
        filterInput.addEventListener('input', renderChats);
        renderChats();

        const ok = await this._agentModal(this._agentT('osan_grant_modal_title'), [body], [
            { label: this._agentT('agent_cancel'), value: false, cancel: true },
            { label: this._agentT('agent_save'), value: true, kind: 'primary' },
        ], {
            onMount: () => { try { filterInput.focus(); } catch (_) {} },
        });
        if (!ok) return false;

        let changedCount = 0;
        for (const chat of chats) {
            if (allAccessIds.has(chat.id)) continue;
            const was = initialGranted.has(chat.id);
            const now = selected.has(chat.id);
            if (was === now) continue;
            const isDraftOnly = this._agentState?.draftMeta?.id === chat.id
                && (!store || !(await store.getMeta(chat.id)));
            const freshMeta = isDraftOnly
                ? this._agentState.draftMeta
                : ((store && await store.getMeta(chat.id)) || chat);
            const cur = normalize(freshMeta.scope);
            if (cur.mode === 'all') continue;
            const devSet = new Set(cur.deviceIds);
            const sessSet = new Set(cur.sessionIds);
            if (kind === 'device') {
                if (now) devSet.add(targetId);
                else devSet.delete(targetId);
            } else {
                if (now) sessSet.add(targetId);
                else sessSet.delete(targetId);
            }
            const nextScope = normalize({
                mode: 'scoped',
                deviceIds: Array.from(devSet),
                sessionIds: Array.from(sessSet),
            });
            if (!isDraftOnly && store && typeof store.updateMeta === 'function') {
                await store.updateMeta(chat.id, { scope: nextScope });
            }
            this._agentApplyExternalScopeUpdate(chat.id, nextScope);
            this._agentPost({ type: 'scopeUpdated', chatId: chat.id, scope: nextScope });
            changedCount += 1;
        }
        if (changedCount > 0) {
            this.showToast?.(this._agentT('osan_grant_saved_toast', { count: changedCount }), 2200);
        } else {
            this.showToast?.(this._agentT('osan_grant_no_change_toast'), 1600);
        }
        return changedCount > 0;
    }

    // ACP-style collapsible process / tool-chain fold group with pagination (20 items/page,
    // defaulting to the latest page, top/bottom pagers, swipe navigation, and scroll anchoring).
    _agentFoldPageSize() {
        return 20;
    }

    _agentScrollFoldIntoView(group) {
        const transcript = document.getElementById('agentTranscript');
        if (!transcript || !group || typeof group.getBoundingClientRect !== 'function') return;
        const offset = group.getBoundingClientRect().top - transcript.getBoundingClientRect().top;
        if (offset < 0) {
            transcript.scrollTop += offset;
        }
    }

    _agentCreateFoldGroup(mode = 'tool_chain') {
        const wrap = document.createElement('div');
        wrap.className = `agent-tool-fold agent-fold-group mode-${mode}`;
        wrap.dataset.foldMode = mode;
        wrap.dataset.folded = '1';
        wrap._foldPinnedPage = null; // null => follow the last page, matching ACP foldPages

        const toggle = document.createElement('button');
        toggle.type = 'button';
        toggle.className = 'agent-fold-toggle';
        toggle.setAttribute('aria-expanded', 'false');
        const caret = document.createElement('span');
        caret.className = 'agent-fold-caret';
        caret.textContent = '▸';
        const lead = document.createElement('span');
        lead.className = 'agent-fold-lead';
        const detail = document.createElement('span');
        detail.className = 'agent-fold-detail';
        const statusDot = document.createElement('span');
        statusDot.className = 'agent-fold-status done';
        statusDot.textContent = '✓';
        toggle.append(caret, lead, detail, statusDot);

        const body = document.createElement('div');
        body.className = 'agent-fold-body';
        body.hidden = true;
        const items = document.createElement('div');
        items.className = 'agent-fold-items';
        const footer = document.createElement('div');
        footer.className = 'agent-fold-footer-actions';
        const collapseBtn = document.createElement('button');
        collapseBtn.type = 'button';
        collapseBtn.className = 'agent-fold-collapse-btn';
        collapseBtn.textContent = this._agentT('acp_fold_collapse');
        footer.appendChild(collapseBtn);
        body.append(items, footer);

        const setExpanded = (expanded, { scrollAnchor = false } = {}) => {
            wrap.classList.toggle('expanded', expanded);
            wrap.dataset.folded = expanded ? '0' : '1';
            body.hidden = !expanded;
            caret.textContent = expanded ? '▾' : '▸';
            toggle.setAttribute('aria-expanded', expanded ? 'true' : 'false');
            if (!expanded) {
                wrap._foldPinnedPage = null;
                this._agentRefreshFoldGroup(wrap);
                if (scrollAnchor) this._agentScrollFoldIntoView(wrap);
            } else {
                this._agentRefreshFoldGroup(wrap);
            }
        };
        toggle.addEventListener('click', () => {
            setExpanded(!wrap.classList.contains('expanded'));
        });
        collapseBtn.addEventListener('click', () => setExpanded(false, { scrollAnchor: true }));

        let touchOrigin = null;
        body.addEventListener('touchstart', (e) => {
            touchOrigin = null;
            if (!e.touches || e.touches.length !== 1) return;
            if (e.target && e.target.closest && e.target.closest('select, input, textarea, a, .agent-fold-pager')) return;
            for (let el = e.target; el && el !== body; el = el.parentElement) {
                if (el.scrollWidth > el.clientWidth && /auto|scroll/.test(getComputedStyle(el).overflowX)) return;
            }
            touchOrigin = e.touches[0];
        }, { passive: true });
        body.addEventListener('touchend', (e) => {
            const sel = typeof window !== 'undefined' && window.getSelection ? window.getSelection() : null;
            if (!touchOrigin || (e.touches && e.touches.length) || (sel && sel.isCollapsed === false)) return;
            const changed = e.changedTouches && e.changedTouches[0];
            if (!changed) { touchOrigin = null; return; }
            const dx = changed.clientX - touchOrigin.clientX;
            const dy = changed.clientY - touchOrigin.clientY;
            touchOrigin = null;
            if (Math.abs(dx) >= 50 && Math.abs(dx) > 2 * Math.abs(dy)) {
                const pageSize = this._agentFoldPageSize();
                const total = items.children.length;
                const pages = Math.max(1, Math.ceil(total / pageSize));
                const cur = Math.min(wrap._foldPinnedPage ?? pages, pages);
                this._agentSetFoldPage(wrap, cur + (dx < 0 ? 1 : -1));
            }
        }, { passive: true });

        wrap.append(toggle, body);
        return wrap;
    }

    _agentSetFoldPage(group, nextPage) {
        if (!group) return;
        const itemsHost = group.querySelector('.agent-fold-items');
        if (!itemsHost) return;
        const pageSize = this._agentFoldPageSize();
        const pages = Math.max(1, Math.ceil(itemsHost.children.length / pageSize));
        const cur = Math.min(group._foldPinnedPage ?? pages, pages);
        if (nextPage === cur || nextPage < 1 || nextPage > pages) return;
        if (nextPage === pages) group._foldPinnedPage = null;
        else group._foldPinnedPage = nextPage;
        this._agentTranscriptUserScrolledUp = true;
        this._agentRefreshFoldGroup(group);
        this._agentScrollFoldIntoView(group);
    }

    _agentBuildFoldPager(group, page, pages, position) {
        const bar = document.createElement('div');
        bar.className = 'agent-fold-pager';
        bar.dataset.pagerPos = position;
        const makeArrow = (direction, labelKey, glyph, target) => {
            const btn = document.createElement('button');
            btn.type = 'button';
            btn.className = 'agent-fold-' + direction;
            btn.textContent = glyph;
            const label = this._agentT(labelKey);
            btn.title = label;
            btn.setAttribute('aria-label', label);
            btn.disabled = target < 1 || target > pages;
            btn.addEventListener('click', () => this._agentSetFoldPage(group, target));
            return btn;
        };
        const select = document.createElement('select');
        select.className = 'omt-dd agent-fold-page';
        select.setAttribute('aria-label', this._agentT('acp_fold_page'));
        for (let i = 1; i <= pages; i += 1) {
            const opt = document.createElement('option');
            opt.value = String(i);
            opt.textContent = `${i} / ${pages}`;
            select.appendChild(opt);
        }
        select.value = String(page);
        select.addEventListener('change', () => this._agentSetFoldPage(group, Number(select.value)));
        bar.append(
            makeArrow('prev', 'acp_fold_prev', '‹', page - 1),
            select,
            makeArrow('next', 'acp_fold_next', '›', page + 1),
        );
        window.__omtDropdowns?.mountOmtDropdownsIn?.(bar);
        return bar;
    }

    _agentRefreshFoldGroup(group) {
        if (!group) return;
        const itemsHost = group.querySelector('.agent-fold-items');
        if (!itemsHost) return;
        const children = Array.from(itemsHost.children);
        const tools = children.filter((c) => c.classList.contains('agent-tool'));
        const thoughts = children.filter((c) => c.classList.contains('agent-thinking'));
        const notes = children.filter((c) => c.classList.contains('agent-msg-assistant'));
        const hasRunning = tools.some((c) => !!c.querySelector('.agent-tool-icon.agent-tool-running'));
        const hasFailed = group.dataset.turnFailed === '1'
            || tools.some((c) => !!c.querySelector('.agent-tool-icon.agent-tool-err'));
        const mode = group.dataset.foldMode || 'tool_chain';

        group.classList.toggle('mode-turn_summary', mode === 'turn_summary');
        group.classList.toggle('mode-tool_chain', mode !== 'turn_summary');
        group.classList.toggle('is-running', hasRunning);

        const lead = group.querySelector('.agent-fold-lead');
        const detail = group.querySelector('.agent-fold-detail');
        const statusDot = group.querySelector('.agent-fold-status');

        if (lead) {
            lead.textContent = mode === 'turn_summary'
                ? this._agentT('acp_fold_process_label')
                : (hasRunning
                    ? this._agentT('acp_fold_running_tools')
                    : this._agentT('acp_fold_tool_chain'));
        }
        const parts = [];
        if (thoughts.length) parts.push(this._agentT('acp_fold_thoughts', { n: thoughts.length }));
        if (tools.length) parts.push(this._agentT('acp_fold_tools', { n: tools.length }));
        if (notes.length) parts.push(this._agentT('acp_fold_notes', { n: notes.length }));
        const lastTool = tools[tools.length - 1];
        const lastToolName = lastTool ? String(lastTool.querySelector('.agent-tool-name')?.textContent || '').trim() : '';
        if (detail) {
            detail.textContent = parts.join(' · ')
                + (mode === 'tool_chain' && lastToolName ? ` · ${lastToolName}` : '');
        }
        if (statusDot) {
            statusDot.className = 'agent-fold-status ' + (hasFailed ? 'failed' : hasRunning ? 'running' : 'done');
            statusDot.textContent = hasFailed ? '✕' : hasRunning ? '⋯' : '✓';
        }

        // Apply ACP-style pagination (20 items/page, default to last page).
        const body = group.querySelector('.agent-fold-body');
        const footer = group.querySelector('.agent-fold-footer-actions');
        if (body && footer) {
            const pageSize = this._agentFoldPageSize();
            const pages = Math.max(1, Math.ceil(children.length / pageSize));
            const page = Math.min(group._foldPinnedPage ?? pages, pages);
            const start = (page - 1) * pageSize;
            const end = start + pageSize;
            const expanded = group.classList.contains('expanded');

            for (let idx = 0; idx < children.length; idx += 1) {
                children[idx].hidden = expanded ? (idx < start || idx >= end) : false;
            }

            const existingTop = body.querySelector(':scope > .agent-fold-pager');
            const existingBottom = footer.querySelector(':scope > .agent-fold-pager');
            if (expanded && pages > 1) {
                const topPager = this._agentBuildFoldPager(group, page, pages, 'top');
                if (existingTop) existingTop.replaceWith(topPager);
                else body.insertBefore(topPager, itemsHost);

                const bottomPager = this._agentBuildFoldPager(group, page, pages, 'bottom');
                if (existingBottom) existingBottom.replaceWith(bottomPager);
                else footer.insertBefore(bottomPager, footer.firstChild);
            } else {
                if (existingTop) existingTop.remove();
                if (existingBottom) existingBottom.remove();
            }
        }
    }

    _agentFoldNodes(nodes, opts = {}) {
        const list = (nodes || []).filter((n) => n && n.isConnected && !n.closest('.agent-fold-group'));
        const mode = opts.mode || 'tool_chain';
        const minCount = mode === 'turn_summary' ? 1 : 2;
        if (list.length < minCount) return null;
        const first = list[0];
        const parent = first && first.parentNode;
        if (!parent) return null;
        const group = this._agentCreateFoldGroup(mode);
        if (opts.turnFailed) group.dataset.turnFailed = '1';
        parent.insertBefore(group, first);
        const itemsHost = group.querySelector('.agent-fold-items');
        for (const node of list) itemsHost.appendChild(node);
        this._agentRefreshFoldGroup(group);
        return group;
    }

    _agentSealLiveProcessSegment(opts = {}) {
        const nodes = (this._agentTurnNodes || []).filter((n) => n && n.isConnected
            && (n.classList.contains('agent-tool') || n.classList.contains('agent-thinking')));
        const group = this._agentLiveFoldGroup && this._agentLiveFoldGroup.isConnected
            ? this._agentLiveFoldGroup : null;
        this._agentTurnNodes = [];
        this._agentLiveFoldGroup = null;
        if (!nodes.length) return;
        const turnFailed = !!opts.turnFailed;
        if (!group) {
            this._agentFoldNodes(nodes, { mode: 'turn_summary', turnFailed });
        } else {
            group.dataset.foldMode = 'turn_summary';
            if (turnFailed) group.dataset.turnFailed = '1';
            const itemsHost = group.querySelector('.agent-fold-items');
            for (const node of nodes) {
                if (node.parentNode !== itemsHost) itemsHost.appendChild(node);
            }
            this._agentRefreshFoldGroup(group);
        }
    }

    _agentUpdateLiveFoldGroup() {
        const nodes = (this._agentTurnNodes || []).filter((n) => n && n.isConnected
            && (n.classList.contains('agent-tool') || n.classList.contains('agent-thinking')));
        if (nodes.length < 2) return;
        let group = this._agentLiveFoldGroup;
        if (!group || !group.isConnected) {
            group = this._agentCreateFoldGroup('tool_chain');
            const first = nodes[0];
            if (!first || !first.parentNode) return;
            first.parentNode.insertBefore(group, first);
            this._agentLiveFoldGroup = group;
        }
        const itemsHost = group.querySelector('.agent-fold-items');
        for (const node of nodes) {
            if (node.parentNode !== itemsHost) itemsHost.appendChild(node);
        }
        this._agentRefreshFoldGroup(group);
    }

    _agentFinalizeTurnFold(outcome) {
        const nodes = (this._agentTurnNodes || []).filter((n) => n && n.isConnected
            && (n.classList.contains('agent-tool') || n.classList.contains('agent-thinking')));
        const turnFailed = !!(outcome && outcome.status === 'error');
        if (!nodes.length) return;
        const group = this._agentLiveFoldGroup && this._agentLiveFoldGroup.isConnected
            ? this._agentLiveFoldGroup : null;
        if (group) {
            if (turnFailed) group.dataset.turnFailed = '1';
            const itemsHost = group.querySelector('.agent-fold-items');
            for (const node of nodes) {
                if (node.parentNode !== itemsHost) itemsHost.appendChild(node);
            }
            this._agentRefreshFoldGroup(group);
        } else if (nodes.length >= 2) {
            this._agentFoldNodes(nodes, { mode: 'tool_chain', turnFailed });
        }
    }

    // Fold a batch of tool cards by DOM id (ACP-style collapsible fold group).
    _agentFoldToolGroup(cardIds, opts = {}) {
        const cards = (cardIds || []).map((id) => document.getElementById(id)).filter(Boolean);
        return this._agentFoldNodes(cards, opts);
    }

    _agentRenderPlan(plan) {
        const el = document.getElementById('agentPlan');
        if (!el) return;
        const steps = Array.isArray(plan) ? plan : [];
        this._agentLastPlan = steps;
        if (!steps.length) {
            this._agentPlanExpanded = false;
            el.style.display = 'none';
            el.textContent = '';
            return;
        }
        const expanded = !!this._agentPlanExpanded;
        const doneCount = steps.filter((s) => s && s.status === 'completed').length;
        const total = steps.length;
        const currentStep = steps.find((s) => s && s.status === 'in_progress')
            || steps.find((s) => s && s.status !== 'completed')
            || steps[steps.length - 1];
        const markFor = (st) => (st === 'completed' ? '☑' : st === 'in_progress' ? '◐' : '☐');

        el.textContent = '';
        el.classList.toggle('is-expanded', expanded);

        const summary = document.createElement('button');
        summary.type = 'button';
        summary.className = 'agent-plan-summary';
        summary.setAttribute('aria-expanded', expanded ? 'true' : 'false');

        const curIcon = document.createElement('span');
        curIcon.className = 'agent-plan-cur-icon' + (currentStep?.status === 'in_progress' ? ' is-active' : '');
        curIcon.textContent = markFor(currentStep?.status);

        const curText = document.createElement('span');
        curText.className = 'agent-plan-cur-text';
        const curLabel = String(currentStep?.step || '');
        curText.textContent = curLabel;
        curText.title = curLabel;

        const progress = document.createElement('span');
        progress.className = 'agent-plan-progress';
        progress.textContent = `${doneCount}/${total}`;

        const caret = document.createElement('span');
        caret.className = 'agent-plan-caret';
        caret.setAttribute('aria-hidden', 'true');
        caret.textContent = expanded ? '▾' : '▸';

        summary.append(curIcon, curText, progress, caret);
        summary.addEventListener('click', () => {
            this._agentPlanExpanded = !this._agentPlanExpanded;
            this._agentRenderPlan(this._agentLastPlan || steps);
        });
        el.appendChild(summary);

        if (expanded) {
            const list = document.createElement('div');
            list.className = 'agent-plan-list';
            for (const step of steps) {
                const row = document.createElement('div');
                row.className = 'agent-plan-step';
                if (step.status === 'completed') row.classList.add('agent-plan-done');
                else if (step.status === 'in_progress') row.classList.add('agent-plan-active');
                const icon = document.createElement('span');
                icon.className = 'agent-plan-step-icon';
                icon.textContent = markFor(step.status);
                const text = document.createElement('span');
                text.className = 'agent-plan-step-text';
                text.textContent = String(step.step || '');
                row.append(icon, text);
                list.appendChild(row);
            }
            el.appendChild(list);
        }
        el.style.display = 'block';
    }

    _agentRenderGoal(goal, forceShow) {
        const el = document.getElementById('agentGoal');
        if (!el) return;
        if (!goal || (!goal.text && goal.status !== 'done')) {
            this._agentGoalUi = null;
            el.style.display = 'none';
            el.textContent = '';
            return;
        }
        if (goal.status === 'done' && !forceShow) {
            el.style.display = 'none';
            return;
        }
        if (!this._agentGoalUi || this._agentGoalUi.goalText !== goal.text) {
            const prev = this._agentGoalUi || {};
            this._agentGoalUi = {
                goalText: goal.text || '',
                minimized: !!prev.minimized,
                editing: false,
                confirmingClear: false,
                expanded: false,
            };
        }
        const ui = this._agentGoalUi;
        const labels = {
            active: '● ' + this._agentT('agent_goal_active'),
            waiting: '⏳ ' + this._agentT('agent_goal_waiting'),
            paused: '⏸ ' + this._agentT('agent_goal_paused'),
            done: '✓ ' + this._agentT('agent_goal_done'),
            limit_reached: '⚠ ' + this._agentT('agent_goal_limit'),
        };
        let statusText = labels[goal.status] || goal.status;
        if (goal.status === 'active' || goal.status === 'waiting' || goal.status === 'limit_reached') {
            statusText += ' · ' + this._agentT('agent_goal_round', { n: goal.rounds || 0 });
        }
        if (goal.status === 'done' && goal.summary) statusText += ' — ' + goal.summary;

        const sendCmd = (cmd) => {
            const input = document.getElementById('agentInput');
            if (!input) return;
            const prev = input.value;
            input.value = cmd;
            void this._agentSend().finally(() => {
                if (!input.value) input.value = prev;
            });
        };
        const rerender = () => this._agentRenderGoal(
            (this._agentCurrentHarness() && this._agentCurrentHarness().goal) || goal,
            forceShow,
        );

        el.textContent = '';
        el.title = goal.text || '';
        el.className = 'agent-goal'
            + (goal.status === 'active' || goal.status === 'waiting' ? ' agent-goal-active' : '')
            + (goal.status === 'done' ? ' agent-goal-done' : '')
            + (ui.minimized ? ' is-minimized' : '')
            + (ui.editing ? ' is-editing' : '');
        el.style.display = 'flex';

        const head = document.createElement('div');
        head.className = 'agent-goal-head';
        const labelWrap = document.createElement('div');
        labelWrap.className = 'agent-goal-label-wrap';
        const badge = document.createElement('span');
        badge.className = 'agent-goal-badge';
        badge.textContent = '🎯 ' + this._agentT('agent_goal_label');
        const statusEl = document.createElement('span');
        statusEl.className = 'agent-goal-status status-' + goal.status;
        statusEl.textContent = statusText;
        labelWrap.append(badge, statusEl);

        if (ui.minimized) {
            const preview = document.createElement('button');
            preview.type = 'button';
            preview.className = 'agent-goal-preview';
            preview.textContent = goal.text || '';
            preview.addEventListener('click', () => { ui.minimized = false; rerender(); });
            labelWrap.appendChild(preview);
            const restoreBtn = document.createElement('button');
            restoreBtn.type = 'button';
            restoreBtn.className = 'agent-goal-btn';
            restoreBtn.dataset.goalAction = 'restore';
            restoreBtn.textContent = this._agentT('agent_goal_btn_restore');
            restoreBtn.addEventListener('click', () => { ui.minimized = false; rerender(); });
            head.append(labelWrap, restoreBtn);
            el.appendChild(head);
            return;
        }

        const actions = document.createElement('div');
        actions.className = 'agent-goal-actions';
        const makeBtn = (labelKey, cls, action, fn) => {
            const b = document.createElement('button');
            b.type = 'button';
            b.className = 'agent-goal-btn' + (cls ? ' ' + cls : '');
            if (action) b.dataset.goalAction = action;
            b.textContent = this._agentT(labelKey);
            b.addEventListener('click', fn);
            return b;
        };

        if (ui.editing) {
            actions.append(
                makeBtn('agent_goal_btn_cancel', '', 'cancel-edit', () => { ui.editing = false; rerender(); }),
                makeBtn('agent_goal_btn_save', 'is-primary', 'save-edit', async () => {
                    const ta = el.querySelector('.agent-goal-editor');
                    const nextText = String(ta ? ta.value : '').trim();
                    if (!nextText) return;
                    const h = this._agentCurrentHarness();
                    ui.editing = false;
                    if (h && typeof h.setGoal === 'function') {
                        await h.setGoal(nextText);
                        this._agentRenderGoal(h.goal, forceShow);
                    } else {
                        goal.text = nextText;
                        this._agentRenderGoal(goal, forceShow);
                    }
                }),
            );
        } else if (ui.confirmingClear) {
            const promptEl = document.createElement('span');
            promptEl.className = 'agent-goal-confirm-text';
            promptEl.textContent = this._agentT('agent_goal_clear_confirm_prompt');
            actions.append(
                promptEl,
                makeBtn('agent_goal_clear_confirm', 'is-danger', 'confirm-clear', async () => {
                    const h = this._agentCurrentHarness();
                    ui.confirmingClear = false;
                    if (h && typeof h.clearGoal === 'function') {
                        await h.clearGoal();
                    } else if (h) {
                        h.goal = null;
                    }
                    this._agentGoalUi = null;
                    this._agentRenderGoal(null);
                }),
                makeBtn('agent_goal_btn_cancel', '', 'cancel-clear', () => { ui.confirmingClear = false; rerender(); }),
            );
        } else {
            if (goal.status === 'active' || goal.status === 'waiting') {
                actions.appendChild(makeBtn('agent_goal_btn_pause', '', 'pause', () => sendCmd('/goal pause')));
            } else if (goal.status === 'paused' || goal.status === 'limit_reached') {
                actions.appendChild(makeBtn('agent_goal_btn_resume', 'is-primary', 'resume', () => sendCmd('/goal resume')));
            }
            actions.appendChild(makeBtn('agent_goal_btn_edit', '', 'edit', () => {
                ui.editing = true;
                ui.confirmingClear = false;
                rerender();
                const ta = el.querySelector('.agent-goal-editor');
                if (ta) { try { ta.focus(); ta.setSelectionRange(ta.value.length, ta.value.length); } catch (_) {} }
            }));
            actions.appendChild(makeBtn('agent_goal_btn_clear', 'is-danger', 'clear', () => {
                ui.confirmingClear = true;
                ui.editing = false;
                rerender();
            }));
            actions.appendChild(makeBtn('agent_goal_btn_minimize', '', 'minimize', () => {
                ui.minimized = true;
                rerender();
            }));
        }
        head.append(labelWrap, actions);
        el.appendChild(head);

        if (ui.editing) {
            const ta = document.createElement('textarea');
            ta.className = 'agent-goal-editor';
            ta.rows = 3;
            ta.value = goal.text || '';
            ta.setAttribute('aria-label', this._agentT('agent_goal_label'));
            ta.addEventListener('keydown', (ev) => {
                if ((ev.metaKey || ev.ctrlKey) && ev.key === 'Enter') {
                    ev.preventDefault();
                    const saveBtn = el.querySelector('[data-goal-action="save-edit"]');
                    if (saveBtn) saveBtn.click();
                } else if (ev.key === 'Escape') {
                    ev.preventDefault();
                    ui.editing = false;
                    rerender();
                }
            });
            el.appendChild(ta);
        } else if (goal.text) {
            const body = document.createElement('div');
            body.className = 'agent-goal-body' + (ui.expanded ? ' is-expanded' : '');
            body.textContent = goal.text;
            body.addEventListener('click', () => {
                ui.expanded = !ui.expanded;
                body.classList.toggle('is-expanded', ui.expanded);
            });
            el.appendChild(body);
        }
    }

    _agentScrollTranscript(force = false) {
        const el = document.getElementById('agentTranscript');
        if (!el) return;
        const nearBottom = el.scrollTop + el.clientHeight >= el.scrollHeight - 36;
        if (force || !this._agentTranscriptUserScrolledUp) {
            el.scrollTop = el.scrollHeight;
            this._agentTranscriptUserScrolledUp = false;
            const bottomBtn = document.getElementById('agentScrollBottom');
            if (bottomBtn) bottomBtn.hidden = true;
        } else if (this._agentTranscriptUserScrolledUp || !nearBottom) {
            const bottomBtn = document.getElementById('agentScrollBottom');
            if (bottomBtn) bottomBtn.hidden = false;
        }
    }

    // =====================================================================
    // Composer toolbar, attachments, permission mode, context meter, slash
    // commands and the docked (split) layout.
    // =====================================================================

    // The chat list collapses into a drawer on a narrow screen — and when
    // Osan is docked beside the terminal, where it is as narrow as a phone.
    _agentCompactLayout() {
        return this._agentDocked === true
            || (typeof this.isNarrowViewport === 'function' && this.isNarrowViewport());
    }

    // --- docked layout: Osan beside the terminal ---------------------------
    //
    // Orchestration is something to watch: the agent types into a terminal
    // and the user wants to see that terminal. Full page hides it. Docked,
    // #agentView becomes a column of #mainArea to the right of the terminal
    // area, which keeps everything it had (sessions, files, split view).

    _agentDockAllowed() {
        if (typeof window === 'undefined' || this.isMobile) return false;
        // Osan's own window is already a separate surface.
        if (this._agentInOwnWindow()) return false;
        return (window.innerWidth || 0) >= 900;
    }

    _agentDockWanted() {
        if (!this._agentDockAllowed()) return false;
        return this._agentDockOnce === true || this._agentPlacement() === 'dock';
    }

    // --- where Osan lives ------------------------------------------------------

    _agentInOwnWindow() {
        if (this._shellInfo && this._shellInfo.mobile_shell === true) return false;
        try {
            return new URLSearchParams(window.location.search).get('agent') === '1';
        } catch (e) { return false; }
    }

    _agentPlacementAllowed(placement) {
        if (placement === 'page') return true;
        if (placement === 'dock') return this._agentDockAllowed();
        if (placement !== 'window' || this.isMobile) return false;
        const info = this._shellInfo || {};
        if (info.mobile_shell === true) return false;
        if (info.desktop_shell === true) return info.agent_window === true;
        return typeof window !== 'undefined' && typeof window.open === 'function';
    }

    _agentPlacement() {
        if (this._agentLocalPlacement && ['dock', 'page'].includes(this._agentLocalPlacement)) {
            return this._agentLocalPlacement;
        }
        const info = this._shellInfo || {};
        const nativeWindow = info.desktop_shell === true && info.agent_window === true;
        let chosen = null;
        try {
            chosen = localStorage.getItem('omt_agent_placement');
            // The earlier on/off switch. Shells with an Osan window never
            // looked at it.
            if (!chosen && !nativeWindow && localStorage.getItem('omt_agent_dock') === '1') chosen = 'dock';
        } catch (e) { /* default */ }
        if (!['dock', 'page', 'window'].includes(chosen)) chosen = nativeWindow ? 'window' : 'page';
        return chosen === 'window' && !this._agentPlacementAllowed('window') ? 'page' : chosen;
    }

    _agentStorePlacement(placement) {
        try {
            localStorage.setItem('omt_agent_placement', placement);
            localStorage.removeItem('omt_agent_dock');
            return true;
        } catch (e) { return false; }
    }

    async _agentSetPlacement(next) {
        if (this._agentInOwnWindow()) {
            if (next !== 'window') await this._agentMoveToMain(next);
            return;
        }
        if (!this._agentPlacementAllowed(next)) {
            this.showMessageGuard(this._agentT(next === 'dock' ? 'agent_dock_unavailable' : 'agent_window_unavailable'));
            return;
        }
        if (next === 'window') {
            // Before anything asynchronous: a browser opens a window only
            // from the click itself.
            if (!this._agentOpenOwnWindow()) return;
            this._agentLocalPlacement = null;
            this._agentStorePlacement(next);
            this._agentDockOnce = false;
            this.switchAgentView(false);
            return;
        }
        // Keep dock/page changes scoped to THIS window (never disturb other open windows).
        this._agentLocalPlacement = next;
        this._agentStorePlacement(next);
        this._agentDockOnce = false;
        // Close in the current layout, reopen in the other one.
        this.switchAgentView(false);
        this.switchAgentView(true);
        this._agentRenderPlacement();
    }

    _toggleOsanFromSplitView() {
        if (this._agentDocked || document.body.classList.contains('agent-mode')) {
            this.switchAgentView(false);
            return;
        }
        if (!this._agentLocalPlacement) {
            this._agentLocalPlacement = this._agentDockAllowed() ? 'dock' : 'page';
        }
        this.switchAgentView(true);
    }

    // The Osan tab, when Osan lives in its own window. False: show it here.
    _agentOpenPreferredWindow() {
        if (this._agentInOwnWindow() || this._agentPlacement() !== 'window') return false;
        return this._agentOpenOwnWindow();
    }

    _agentOpenOwnWindow() {
        this._agentOpenChannel();
        if (this._shellInfo && this._shellInfo.desktop_shell === true) {
            const sb = window.__omtShellBridge;
            if (!sb || typeof sb.openAgentWindow !== 'function') return false;
            Promise.resolve(sb.openAgentWindow(window, this._shellInfo)).catch((err) => {
                console.warn('openAgentWindow failed:', err);
                this.showMessageGuard(String((err && err.message) || err || this._agentT('agent_window_unavailable')));
            });
        } else {
            let own = this._agentOwnWindowRef;
            if (!own || own.closed) {
                try {
                    // An empty address finds a window left open by an earlier
                    // page load without reloading it — and the chats in it.
                    own = window.open('', 'omt-osan', 'popup,width=560,height=860');
                    if (own && !/[?&]agent=1(&|$)/.test(own.location.search || '')) {
                        own.location.replace(window.location.origin + window.location.pathname + '?agent=1');
                    }
                } catch (e) { own = null; }
            }
            if (!own) {
                this.showMessageGuard(this._agentT('agent_window_blocked'));
                return false;
            }
            this._agentOwnWindowRef = own;
            try { own.focus(); } catch (e) { /* the browser decides */ }
        }
        this._agentHandOff();
        return true;
    }

    // The idle chat on screen goes along to the other window. One that is
    // working stays with the page that runs it.
    _agentHandOff() {
        const harness = this._agentCurrentHarness();
        const state = this._agentState;
        if (!harness || this._agentIsRunning(harness) || (state.draftMeta && state.draftMeta.id === state.sessionId)) return;
        const id = state.sessionId;
        void this._agentWithSessionOperation(async () => {
            if (state.sessionId !== id || this._agentIsRunning(this._agentCurrentHarness())) return;
            await this._agentStopCurrentHarness();
            this._agentClearChat();
            this._agentHandoffId = id;
            this._agentPost({ type: 'open', to: 'window', chatId: id });
        });
    }

    _agentClearChat() {
        Object.assign(this._agentState, { harness: null, sessionId: null, sessionMeta: null, draftMeta: null });
        this._agentSetLocked(null);
        this._agentRenderTranscript([]);
        this._agentRenderPlan([]);
        this._agentRenderGoal(null);
        this._agentUpdateChatTitle(null);
        this._agentRenderScopeBadge({ mode: 'scoped', deviceIds: [], sessionIds: [] });
        this._agentRenderSessionList();
    }

    // From Osan's own window back into a page with terminals.
    async _agentMoveToMain(placement) {
        if (this._agentRunningCount() > 0) {
            this.showMessageGuard(this._agentT('agent_move_running'));
            return false;
        }
        const target = await this._agentFindMain();
        if (!target) {
            this.showMessageGuard(this._agentT('agent_move_no_main'));
            return false;
        }
        const state = this._agentState;
        const draft = state.draftMeta && state.draftMeta.id === state.sessionId;
        const id = draft ? null : state.sessionId;
        await this._agentWithSessionOperation(async () => {
            await this._agentStopCurrentHarness();
            this._agentClearChat();
        });
        this._agentStorePlacement(placement);
        this._agentPost({ type: 'open', to: target, chatId: id });
        this.showMessageGuard(this._agentT('agent_move_done'));
        try { window.close(); } catch (e) { /* the notice says it moved */ }
        return true;
    }

    _agentFindMain() {
        if (!this._agentOpenChannel()) return Promise.resolve(null);
        return new Promise((resolve) => {
            const timer = setTimeout(() => { this._agentMainFound = null; resolve(null); }, 500);
            this._agentMainFound = (from) => {
                clearTimeout(timer);
                this._agentMainFound = null;
                resolve(from);
            };
            this._agentPost({ type: 'who' });
        });
    }

    // --- between windows -------------------------------------------------------
    //
    // Messages are hints between pages of one origin. Which page may write a
    // chat is decided by the chat's Web Lock alone.

    _agentOpenChannel() {
        if (this._agentChannel) return true;
        if (typeof window === 'undefined' || typeof window.BroadcastChannel !== 'function') return false;
        try {
            this._agentWindowId = 'w' + Math.random().toString(36).slice(2, 12);
            this._agentChannel = new window.BroadcastChannel('omt_agent_ui');
            this._agentChannel.onmessage = (event) => {
                Promise.resolve(this._agentOnMessage(event && event.data)).catch((e) => console.warn('Osan window message failed:', e));
            };
            return true;
        } catch (e) { this._agentChannel = null; return false; }
    }

    _agentPost(message) {
        if (!this._agentOpenChannel()) return false;
        try {
            this._agentChannel.postMessage({ ...message, from: this._agentWindowId });
            return true;
        } catch (e) { return false; }
    }

    async _agentOnMessage(message) {
        if (!message || typeof message !== 'object' || !this._agentEnabled()) return;
        const chatId = typeof message.chatId === 'string' ? message.chatId : '';
        const own = this._agentInOwnWindow();
        if (message.type === 'who') {
            if (!own) this._agentPost({ type: 'here', to: message.from });
        } else if (message.type === 'here') {
            if (message.to === this._agentWindowId && this._agentMainFound) this._agentMainFound(message.from);
        } else if (message.type === 'ready') {
            if (this._agentHandoffId) this._agentPost({ type: 'open', to: 'window', chatId: this._agentHandoffId });
        } else if (message.type === 'opened') {
            if (chatId && chatId === this._agentHandoffId) this._agentHandoffId = null;
        } else if (message.type === 'open') {
            if (message.to !== this._agentWindowId && !(own && message.to === 'window')) return;
            if (!this._agentEnsureInited()) return;
            if (!own) {
                this._agentDockOnce = false;
                this.switchAgentView(true);
                try { window.focus(); } catch (e) { /* the browser decides */ }
            }
            if (!chatId) return;
            if (own) this._agentPost({ type: 'opened', chatId });
            await this._agentSwitchSession(chatId, { waitMs: 5000 });
        } else if (message.type === 'release') {
            if (chatId && this._agentState) await this._agentYieldChat(chatId);
        } else if (message.type === 'turnEnd') {
            if (!this._agentState) return;
            void this._agentRefreshSessionList();
            if (chatId && this._agentState.lockedId === chatId) await this._agentShowLockedChat(chatId);
        } else if (message.type === 'scopeUpdated') {
            if (chatId && message.scope) this._agentApplyExternalScopeUpdate(chatId, message.scope);
        } else if (message.type === 'deliverEvent') {
            if (chatId && message.promptText) {
                this._agentDeliverEventLocally(
                    chatId,
                    String(message.promptText),
                    String(message.noticeLabel || ''),
                    String(message.eventKind || 'event'),
                    String(message.noticeKey || 'agent_watch_fired_notice'),
                );
            }
        }
    }

    // Another window takes this chat over: the user confirmed it there.
    async _agentYieldChat(id) {
        await this._agentWithSessionOperation(async () => {
            const run = this._agentRunMap().get(id);
            if (run) {
                await this._agentStopRun(run);
                this._agentRenderSessionList();
                this._agentRenderAttention();
                return;
            }
            if (this._agentState.sessionId !== id || !this._agentCurrentHarness()) return;
            await this._agentStopCurrentHarness();
            await this._agentShowLockedChat(id);
        });
    }

    // A chat another window has open: readable here, not writable.
    async _agentShowLockedChat(id, known) {
        const store = this._agentStore;
        if (!store) return;
        const meta = known || await store.getMeta(id);
        const restored = this._agentMods().store.rebuildTranscript(await store.listEvents(id));
        const state = this._agentState;
        // Another chat was opened while this one was being read.
        if (!meta || state.harness) return;
        Object.assign(state, { sessionId: id, sessionMeta: Object.assign({}, meta), draftMeta: null, running: false });
        this._agentSetRunning(false);
        this._agentUpdateChatTitle(meta);
        this._agentRenderScopeBadge(meta.scope || { mode: 'scoped', deviceIds: [], sessionIds: [] });
        this._agentRenderTranscript(restored.messages);
        this._agentRenderPlan(restored.plan || []);
        this._agentRenderGoal(null);
        this._agentSetLocked(id);
        this._agentRenderSessionList();
    }

    _agentSetLocked(id) {
        if (this._agentState) this._agentState.lockedId = id || null;
        const root = document.getElementById('agentView');
        if (root) root.classList.toggle('is-chat-locked', !!id);
        let banner = document.getElementById('agentLockedBanner');
        if (!id) { if (banner) banner.remove(); return; }
        if (banner) return;
        const transcript = document.getElementById('agentTranscript');
        if (!transcript) return;
        banner = document.createElement('div');
        banner.id = 'agentLockedBanner';
        banner.className = 'agent-locked-banner';
        banner.setAttribute('role', 'status');
        const text = document.createElement('span');
        text.textContent = this._agentT('agent_locked_banner');
        banner.appendChild(text);
        const take = document.createElement('button');
        take.type = 'button';
        take.className = 'agent-header-btn';
        take.textContent = this._agentT('agent_takeover');
        take.addEventListener('click', async () => {
            take.disabled = true;
            try { await this._agentTakeOver(this._agentState.lockedId); } finally { take.disabled = false; }
        });
        banner.appendChild(take);
        transcript.parentNode.insertBefore(banner, transcript);
    }

    async _agentTakeOver(id) {
        if (!id) return false;
        // The other window may have let go of it since.
        if (await this._agentSwitchSession(id)) return true;
        if (this._agentState.lockedId !== id) return false;
        const p = document.createElement('p');
        p.textContent = this._agentT('agent_takeover_body');
        const confirmed = await this._agentModal(this._agentT('agent_takeover'), [p], [
            { label: this._agentT('agent_takeover'), value: true, kind: 'primary' },
            { label: this._agentT('agent_cancel'), value: false },
        ]);
        if (confirmed !== true || this._agentState.lockedId !== id) return false;
        this._agentPost({ type: 'release', chatId: id });
        const ok = await this._agentSwitchSession(id, { waitMs: 5000 });
        if (!ok) this.showMessageGuard(this._agentT('agent_takeover_failed'));
        return ok;
    }

    // A window that was asked to let go needs a moment to stop its run.
    async _agentWaitForChatLock(id, waitMs) {
        const until = Date.now() + waitMs;
        while (!await this._agentAcquireSessionLock(id) && !this._agentLockUnsupported && Date.now() < until) {
            await new Promise((resolve) => setTimeout(resolve, 150));
        }
    }

    _agentApplyDockWidth(width) {
        let px = Number(width);
        if (!px) {
            const winState = this._agentReadUiState?.();
            if (winState && Number(winState.dockWidth) > 0) px = Number(winState.dockWidth);
        }
        if (!px) {
            try { px = Number(localStorage.getItem('omt_agent_dock_width')) || 0; } catch (e) { px = 0; }
        }
        const max = Math.max(340, Math.floor((window.innerWidth || 1280) * 0.7));
        px = Math.min(Math.max(px || 440, 340), max);
        document.body.style.setProperty('--osan-dock-width', px + 'px');
        return px;
    }

    _agentShowDocked() {
        const view = document.getElementById('agentView');
        const main = document.getElementById('mainArea');
        if (!view) return;
        // Coming from full page: put the terminal views back first.
        if (document.body.classList.contains('agent-mode')) {
            this._agentDocked = false;
            this.switchAgentViewFullPage(false);
        }
        if (main && view.parentNode !== main) main.appendChild(view);
        this._agentApplyDockWidth();
        this._agentEnsureDockHandle(view);
        document.body.classList.add('agent-docked');
        view.style.display = 'flex';
        this._agentDocked = true;
        const tab = document.getElementById('viewTabAgent');
        if (tab) {
            tab.classList.add('is-docked');
            tab.setAttribute('aria-pressed', 'true');
        }
        if (this._splitView?.agentToggle) {
            this._splitView.agentToggle.classList.add('is-docked');
            this._splitView.agentToggle.setAttribute('aria-pressed', 'true');
        }
        this._agentToggleSessionSidebar(false);
        this._agentRenderPlacement();
        if (this._agentState) {
            this._agentRenderSessionList();
            this._agentSaveUiState();
        }
        this._agentScrollTranscript(true);
        this._agentNotifyLayoutChanged();
    }

    _agentHideDocked() {
        const view = document.getElementById('agentView');
        this._agentClosePopover();
        document.body.classList.remove('agent-docked');
        if (view) view.style.display = 'none';
        this._agentDocked = false;
        this._agentDockOnce = false;
        if (this._agentState) this._agentSaveUiState();
        const tab = document.getElementById('viewTabAgent');
        if (tab) {
            tab.classList.remove('is-docked');
            tab.removeAttribute('aria-pressed');
        }
        if (this._splitView?.agentToggle) {
            this._splitView.agentToggle.classList.remove('is-docked');
            this._splitView.agentToggle.setAttribute('aria-pressed', 'false');
        }
        this._agentNotifyLayoutChanged();
    }

    // The terminal area changed width: let the terminal / Split View refit its grid.
    _agentNotifyLayoutChanged() {
        if (this._splitView && typeof this._splitApplyGeometry === 'function') {
            const geom = this._splitViewportGeometry?.() || this._splitView.geometry;
            if (geom) this._splitApplyGeometry(this._splitView, geom);
        }
        try { window.dispatchEvent(new Event('resize')); } catch (e) { /* best-effort */ }
    }

    _agentRenderPlacement() {
        const group = document.getElementById('agentPlacement');
        if (!group) return;
        const own = this._agentInOwnWindow();
        const now = own ? 'window' : this._agentDocked ? 'dock' : 'page';
        // Standalone Osan windows have no terminal surface to dock into; never
        // offer controls that would hijack another window. On a phone there is
        // only full-page.
        group.hidden = own || (!this._agentPlacementAllowed('window') && !this._agentPlacementAllowed('dock'));
        for (const btn of group.querySelectorAll('button')) {
            const name = btn.dataset.placement;
            const allowed = own || name === now || this._agentPlacementAllowed(name);
            btn.disabled = !allowed;
            btn.hidden = name === 'window' && !allowed;
            btn.setAttribute('aria-pressed', name === now ? 'true' : 'false');
            const label = this._agentT(!allowed ? 'agent_dock_unavailable' : 'agent_place_' + name);
            btn.title = label;
            btn.setAttribute('aria-label', label);
        }
        const back = document.getElementById('agentBackBtn');
        if (back) {
            back.hidden = own;
            back.textContent = this._agentT(this._agentDocked ? 'agent_dock_close' : 'agent_back_omt');
        }
        const footBack = document.getElementById('agentSidebarBackBtn');
        if (footBack) footBack.hidden = own;
    }

    _agentEnsureDockHandle(view) {
        if (!view || view.querySelector('.agent-dock-resize')) return;
        const handle = document.createElement('div');
        handle.className = 'agent-dock-resize';
        handle.setAttribute('role', 'separator');
        handle.setAttribute('aria-orientation', 'vertical');
        handle.setAttribute('aria-label', this._agentT('agent_dock_resize'));
        handle.addEventListener('pointerdown', (down) => {
            if (!this._agentDocked) return;
            down.preventDefault();
            let width = 0;
            const move = (ev) => {
                width = this._agentApplyDockWidth((window.innerWidth || 0) - ev.clientX);
            };
            const up = () => {
                window.removeEventListener('pointermove', move);
                window.removeEventListener('pointerup', up);
                document.body.classList.remove('agent-dock-resizing');
                if (width) {
                    this._agentDockWidthPx = width;
                    try { localStorage.setItem('omt_agent_dock_width', String(width)); } catch (e) { /* preference only */ }
                    this._agentSaveUiState?.();
                }
                this._agentNotifyLayoutChanged();
            };
            document.body.classList.add('agent-dock-resizing');
            window.addEventListener('pointermove', move);
            window.addEventListener('pointerup', up);
        });
        view.appendChild(handle);
    }

    // Whether the session menu offers "Ask Osan": the agent is switched on
    // and lives in this page (the desktop shell's separate Osan window has
    // its own page, which this one cannot hand a session to).
    _agentCanAskFromSession() {
        if (!this._agentEnabled()) return false;
        // Osan's own window cannot show it beside the session.
        return this._agentPlacement() !== 'window';
    }

    // Open Osan beside a session the user picked ("Ask Osan" in the session
    // menu): the session joins the chat's scope — the user named it — and
    // the composer is ready for the question.
    async openAgentForSession(sessionId) {
        const sid = typeof sessionId === 'string' ? sessionId.trim() : '';
        if (!sid || !this._agentEnabled()) return false;
        // Beside the session this once; the preference stays the user's.
        if (this._agentDockAllowed()) this._agentDockOnce = true;
        this.switchAgentView(true);
        if (!this._agentState) return false;
        if (!this._agentCurrentHarness()) {
            await this._agentNewSession();
        }
        const harness = this._agentCurrentHarness();
        if (!harness) return false;
        const scope = harness.scope || { mode: 'scoped', deviceIds: [], sessionIds: [] };
        if (scope.mode === 'scoped' && !scope.sessionIds.includes(sid)) {
            harness.setScope({
                mode: 'scoped',
                deviceIds: scope.deviceIds.slice(),
                sessionIds: scope.sessionIds.concat([sid]),
            });
        }
        const record = (this.sessions || []).find((s) => s && s.id === sid);
        const input = document.getElementById('agentInput');
        if (input && !input.value.trim()) {
            const name = record && record.name ? String(record.name).replace(/\s+/g, ' ').slice(0, 80) : '';
            input.value = this._agentT('agent_ask_session_prefill', { name: name || sid, id: sid });
            this._agentResizeInput(input);
        }
        if (input) input.focus();
        return true;
    }

    // --- composer toolbar ----------------------------------------------------

    _agentBuildComposerTools() {
        const tools = document.createElement('div');
        tools.className = 'agent-composer-tools';
        const fileInput = document.createElement('input');
        fileInput.type = 'file';
        fileInput.id = 'agentFileInput';
        fileInput.multiple = true;
        fileInput.hidden = true;
        fileInput.addEventListener('change', () => {
            const files = Array.from(fileInput.files || []);
            fileInput.value = '';
            void this._agentAddFiles(files);
        });
        tools.appendChild(fileInput);

        const ctx = document.createElement('button');
        ctx.type = 'button';
        ctx.id = 'agentCtxBtn';
        ctx.className = 'agent-tool-btn agent-ctx-btn';
        ctx.setAttribute('aria-haspopup', 'dialog');
        const bar = document.createElement('span');
        bar.className = 'agent-ctx-bar';
        bar.setAttribute('aria-hidden', 'true');
        const fill = document.createElement('span');
        fill.className = 'agent-ctx-fill';
        bar.appendChild(fill);
        ctx.appendChild(bar);
        const ctxText = document.createElement('span');
        ctxText.className = 'agent-ctx-text';
        ctx.appendChild(ctxText);
        ctx.addEventListener('click', () => this._agentOpenContextPopover(ctx));
        tools.appendChild(ctx);

        const attach = document.createElement('button');
        attach.type = 'button';
        attach.id = 'agentAttachBtn';
        attach.className = 'agent-tool-btn agent-attach-btn';
        attach.title = this._agentT('agent_attach_title');
        attach.setAttribute('aria-label', this._agentT('agent_attach_title'));
        attach.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))('<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M21.44 11.05l-9.19 9.19a6 6 0 0 1-8.49-8.49l9.19-9.19a4 4 0 0 1 5.66 5.66l-9.2 9.19a2 2 0 0 1-2.83-2.83l8.49-8.48"/></svg>');
        attach.addEventListener('click', () => fileInput.click());
        tools.appendChild(attach);
        return tools;
    }

    // --- attachments -------------------------------------------------------------

    _agentFmtBytes(n) {
        const bytes = Number(n) || 0;
        if (bytes < 1024) return bytes + ' B';
        if (bytes < 1024 * 1024) return (bytes / 1024).toFixed(bytes < 10240 ? 1 : 0) + ' KB';
        return (bytes / (1024 * 1024)).toFixed(1) + ' MB';
    }

    _agentReadBlob(file, how) {
        return new Promise((resolve, reject) => {
            const reader = new FileReader();
            reader.onload = () => resolve(reader.result);
            reader.onerror = () => reject(reader.error || new Error('read failed'));
            if (how === 'dataUrl') reader.readAsDataURL(file);
            else reader.readAsArrayBuffer(file);
        });
    }

    // Re-encode a large image at no more than `maxEdge` on its long side.
    // Providers scale images down to about this size themselves; sending
    // the original only costs upload time and room in the stored chat.
    _agentDownscaleImage(dataUrl, maxEdge = 1568) {
        return new Promise((resolve, reject) => {
            const img = new Image();
            const timer = setTimeout(() => reject(new Error('image decode timed out')), 8000);
            img.onload = () => {
                clearTimeout(timer);
                try {
                    const longest = Math.max(img.naturalWidth || 0, img.naturalHeight || 0);
                    if (!longest) throw new Error('empty image');
                    const scale = Math.min(1, maxEdge / longest);
                    const canvas = document.createElement('canvas');
                    canvas.width = Math.max(1, Math.round(img.naturalWidth * scale));
                    canvas.height = Math.max(1, Math.round(img.naturalHeight * scale));
                    const ctx = canvas.getContext('2d');
                    if (!ctx) throw new Error('no canvas');
                    // JPEG has no alpha: transparent areas go white, not black.
                    ctx.fillStyle = '#ffffff';
                    ctx.fillRect(0, 0, canvas.width, canvas.height);
                    ctx.drawImage(img, 0, 0, canvas.width, canvas.height);
                    resolve(canvas.toDataURL('image/jpeg', 0.85));
                } catch (e) { reject(e); }
            };
            img.onerror = () => { clearTimeout(timer); reject(new Error('image decode failed')); };
            img.src = dataUrl;
        });
    }

    // One picked file → what the harness takes: an image as base64, anything
    // that decodes as UTF-8 text as text. Throws with a message for the user.
    async _agentReadAttachment(file) {
        const core = this._agentMods().core || {};
        const type = String(file.type || '').toLowerCase();
        if (type.indexOf('image/') === 0) {
            if (!['image/png', 'image/jpeg', 'image/gif', 'image/webp'].includes(type)) {
                throw new Error(this._agentT('agent_attach_image_type'));
            }
            if (file.size > 20 * 1024 * 1024) throw new Error(this._agentT('agent_attach_too_large'));
            let dataUrl = String(await this._agentReadBlob(file, 'dataUrl'));
            // Animated GIFs would lose their frames in a canvas; they go as they are.
            if (file.size > 1200 * 1024 && type !== 'image/gif') {
                try { dataUrl = await this._agentDownscaleImage(dataUrl); } catch (e) { /* send the original */ }
            }
            const comma = dataUrl.indexOf(',');
            const head = /^data:([^;,]+)/.exec(dataUrl.slice(0, Math.max(comma, 0)));
            const data = comma >= 0 ? dataUrl.slice(comma + 1) : '';
            if (!head || !data) throw new Error(this._agentT('agent_attach_unreadable'));
            if (data.length > (core.ATTACHED_IMAGE_MAX_B64 || 5 * 1024 * 1024)) {
                throw new Error(this._agentT('agent_attach_too_large'));
            }
            return { kind: 'image', media_type: head[1].toLowerCase(), data };
        }
        if (file.size > 1024 * 1024) throw new Error(this._agentT('agent_attach_too_large'));
        const bytes = new Uint8Array(await this._agentReadBlob(file, 'buffer'));
        if (bytes.subarray(0, 8192).indexOf(0) !== -1) throw new Error(this._agentT('agent_attach_binary'));
        let text;
        try { text = new TextDecoder('utf-8', { fatal: true }).decode(bytes); }
        catch (e) { throw new Error(this._agentT('agent_attach_binary')); }
        return { kind: 'file', text };
    }

    async _agentAddFiles(fileList) {
        const state = this._agentState;
        if (!state) return;
        const core = this._agentMods().core || {};
        const max = core.MAX_USER_ATTACHMENTS || 8;
        for (const file of Array.from(fileList || [])) {
            if (!file) continue;
            if ((state.attachments || []).length >= max) {
                this.showMessageGuard(this._agentT('agent_attach_too_many', { n: max }));
                break;
            }
            this._agentAttachSeq = (this._agentAttachSeq || 0) + 1;
            const item = {
                id: 'att-' + this._agentAttachSeq,
                name: String(file.name || 'file').slice(0, 200),
                size: Number(file.size) || 0,
                kind: String(file.type || '').indexOf('image/') === 0 ? 'image' : 'file',
                reading: true,
            };
            state.attachments = (state.attachments || []).concat([item]);
            this._agentRenderAttachments();
            try {
                Object.assign(item, await this._agentReadAttachment(file));
                item.reading = false;
            } catch (e) {
                state.attachments = (state.attachments || []).filter((other) => other !== item);
                this.showMessageGuard(this._agentT('agent_attach_failed', {
                    name: item.name, reason: String((e && e.message) || e),
                }));
            }
            this._agentRenderAttachments();
            void this._agentSaveDraftNow();
        }
        const input = document.getElementById('agentInput');
        if (input) input.focus();
    }

    _agentRenderAttachments() {
        const row = document.getElementById('agentAttachments');
        if (!row) return;
        const items = (this._agentState && this._agentState.attachments) || [];
        row.textContent = '';
        row.hidden = !items.length;
        for (const item of items) {
            const chip = document.createElement('span');
            chip.className = 'agent-attach-chip is-' + item.kind + (item.reading ? ' is-reading' : '');
            chip.dataset.attachId = item.id;
            const canPreview = !item.reading && (
                (item.kind === 'image' && item.data)
                || (item.kind === 'file' && typeof item.text === 'string')
            );
            const openBtn = document.createElement('button');
            openBtn.type = 'button';
            openBtn.className = 'agent-attach-open acp-attach-open';
            openBtn.disabled = !canPreview;
            if (canPreview) {
                openBtn.title = `${item.name} — ${this._agentT('acp_attach_preview_local')}`;
                openBtn.setAttribute('aria-label', openBtn.title);
                openBtn.addEventListener('click', () => this._agentOpenAttachmentPreview(item, openBtn));
            }
            if (item.kind === 'image' && item.data) {
                const img = document.createElement('img');
                img.className = 'agent-attach-thumb';
                img.alt = '';
                img.src = 'data:' + item.media_type + ';base64,' + item.data;
                openBtn.appendChild(img);
            } else {
                const icon = document.createElement('span');
                icon.className = 'agent-attach-icon';
                icon.setAttribute('aria-hidden', 'true');
                icon.textContent = item.kind === 'image' ? '🖼' : '📎';
                openBtn.appendChild(icon);
            }
            const name = document.createElement('span');
            name.className = 'agent-attach-name';
            name.textContent = item.name;
            openBtn.appendChild(name);
            const size = document.createElement('span');
            size.className = 'agent-attach-size';
            size.textContent = item.reading ? this._agentT('agent_attach_reading_short') : this._agentFmtBytes(item.size);
            openBtn.appendChild(size);
            chip.appendChild(openBtn);
            const remove = document.createElement('button');
            remove.type = 'button';
            remove.className = 'agent-attach-remove';
            remove.textContent = '×';
            remove.title = this._agentT('agent_attach_remove', { name: item.name });
            remove.setAttribute('aria-label', remove.title);
            remove.addEventListener('click', (ev) => {
                ev.stopPropagation();
                this._agentState.attachments = (this._agentState.attachments || [])
                    .filter((other) => other.id !== item.id);
                this._agentRenderAttachments();
                void this._agentSaveDraftNow();
            });
            chip.appendChild(remove);
            row.appendChild(chip);
        }
    }

    // --- popover (permission menu, context details) -----------------------------

    _agentOpenPopover(anchor, build) {
        const host = document.getElementById('agentView') || document.body;
        if (!host || !anchor) return null;
        const wasOpenFor = this._agentPopoverAnchor;
        this._agentClosePopover();
        if (wasOpenFor === anchor) return null;   // the button toggles
        const pop = document.createElement('div');
        pop.id = 'agentPopover';
        pop.className = 'agent-popover';
        build(pop);
        host.appendChild(pop);
        const anchorRect = anchor.getBoundingClientRect();
        const vw = window.innerWidth || document.documentElement.clientWidth || 1024;
        const vh = window.innerHeight || document.documentElement.clientHeight || 768;
        const rawHostRect = host !== document.body && typeof host.getBoundingClientRect === 'function'
            ? host.getBoundingClientRect()
            : null;
        const hostRect = rawHostRect && rawHostRect.width > 0 && rawHostRect.height > 0
            ? rawHostRect
            : { left: 0, top: 0, right: vw, bottom: vh, width: vw, height: vh };
        const maxPopW = Math.max(180, Math.min(340, Math.round(hostRect.width - 16)));
        pop.style.maxWidth = maxPopW + 'px';
        const openAbove = (anchorRect.top - hostRect.top) > hostRect.height * 0.45;
        if (openAbove) {
            pop.style.top = 'auto';
            pop.style.bottom = Math.max(8, Math.round(vh - anchorRect.top + 6)) + 'px';
        } else {
            pop.style.bottom = 'auto';
            pop.style.top = Math.max(8, Math.round(anchorRect.bottom + 6)) + 'px';
        }
        const popW = Math.min(pop.getBoundingClientRect().width || 240, maxPopW);
        const preferRight = (anchorRect.left - hostRect.left) > hostRect.width * 0.55;
        const rawLeft = preferRight ? (anchorRect.right - popW) : anchorRect.left;
        const minLeft = Math.round(hostRect.left + 8);
        const maxLeft = Math.max(minLeft, Math.round(hostRect.right - popW - 8));
        pop.style.left = Math.max(minLeft, Math.min(Math.round(rawLeft), maxLeft)) + 'px';
        anchor.setAttribute('aria-expanded', 'true');
        this._agentPopoverAnchor = anchor;
        this._agentPopoverOutside = (ev) => {
            if (pop.contains(ev.target) || anchor.contains(ev.target)) return;
            this._agentClosePopover();
        };
        setTimeout(() => {
            if (this._agentPopoverOutside) document.addEventListener('mousedown', this._agentPopoverOutside, true);
        }, 0);
        return pop;
    }

    _agentClosePopover() {
        const pop = document.getElementById('agentPopover');
        if (this._agentPopoverOutside) {
            document.removeEventListener('mousedown', this._agentPopoverOutside, true);
            this._agentPopoverOutside = null;
        }
        if (this._agentPopoverAnchor) {
            this._agentPopoverAnchor.setAttribute('aria-expanded', 'false');
            this._agentPopoverAnchor = null;
        }
        if (!pop) return false;
        pop.remove();
        return true;
    }

    // --- permission mode: ask / auto for this chat / auto for all chats ------------

    _agentPermMode() {
        const harness = this._agentCurrentHarness();
        const perm = this._agentMods().perm;
        const global = harness ? harness.yolo === true
            : !!(perm && perm.loadYolo && perm.loadYolo(localStorage));
        if (global) return 'all';
        return harness && harness.sessionYolo === true ? 'chat' : 'ask';
    }

    _agentRenderPermPill() {
        const btn = document.getElementById('agentPermBtn');
        if (!btn) return;
        const mode = this._agentPermMode();
        const fullText = this._agentT('agent_perm_mode_' + mode);
        const compactText = this._agentT('agent_perm_mode_' + mode + '_short');
        this._agentSetPillLabel(btn, fullText, compactText);
        btn.title = this._agentT('agent_perm_mode_' + mode + '_desc');
        btn.setAttribute('aria-label', this._agentT('agent_perm_mode_title') + ': ' + fullText);
        btn.classList.toggle('is-auto', mode !== 'ask');
        btn.classList.toggle('is-auto-all', mode === 'all');
        btn.dataset.mode = mode;
    }

    _agentOpenPermMenu(anchor) {
        const current = this._agentPermMode();
        this._agentOpenPopover(anchor, (pop) => {
            pop.setAttribute('role', 'menu');
            pop.classList.add('agent-perm-menu');
            const head = document.createElement('div');
            head.className = 'agent-popover-title';
            head.textContent = this._agentT('agent_perm_mode_title');
            pop.appendChild(head);
            for (const mode of ['ask', 'chat', 'all']) {
                const item = document.createElement('button');
                item.type = 'button';
                item.className = 'agent-popover-item' + (mode === current ? ' is-active' : '');
                item.setAttribute('role', 'menuitemradio');
                item.setAttribute('aria-checked', mode === current ? 'true' : 'false');
                item.dataset.mode = mode;
                const label = document.createElement('strong');
                label.textContent = this._agentT('agent_perm_mode_' + mode);
                item.appendChild(label);
                const desc = document.createElement('span');
                desc.textContent = this._agentT('agent_perm_mode_' + mode + '_desc');
                item.appendChild(desc);
                item.addEventListener('click', () => {
                    this._agentClosePopover();
                    void this._agentSetPermMode(mode);
                });
                pop.appendChild(item);
            }
        });
    }

    async _agentSetPermMode(mode) {
        const perm = this._agentMods().perm;
        if (!perm || !['ask', 'chat', 'all'].includes(mode)) return false;
        if (mode === this._agentPermMode()) return true;
        if (mode !== 'ask') {
            // Turning asks off is confirmed every time, for one chat as for all.
            const all = mode === 'all';
            const ok = await this._agentModal(
                this._agentT(all ? 'agent_yolo_confirm_title' : 'agent_yolo_chat_confirm_title'),
                [Object.assign(document.createElement('p'), {
                    textContent: this._agentT(all ? 'agent_yolo_confirm_body' : 'agent_yolo_chat_confirm_body'),
                })],
                [
                    { label: this._agentT('agent_yolo_confirm_yes'), value: true, kind: 'danger' },
                    { label: this._agentT('agent_yolo_confirm_no'), value: false, kind: 'primary' },
                ],
            );
            if (!ok) return false;
        }
        let harness = this._agentCurrentHarness();
        if (mode === 'chat' && !harness) {
            // "This chat" needs a chat to belong to.
            await this._agentNewSession();
            harness = this._agentCurrentHarness();
            if (!harness) return false;
        }
        const wantGlobal = mode === 'all';
        const hadGlobal = !!(perm.loadYolo && perm.loadYolo(localStorage));
        if (hadGlobal !== wantGlobal && perm.saveYolo) perm.saveYolo(localStorage, wantGlobal);
        if (harness) {
            if (harness.yolo !== wantGlobal && typeof harness.setYolo === 'function') harness.setYolo(wantGlobal);
            this._agentSyncYolo(wantGlobal);
            if (typeof harness.setSessionYolo === 'function') harness.setSessionYolo(mode === 'chat');
        }
        await this._agentPatchCurrentMeta({ yolo: mode === 'chat' });
        const check = document.getElementById('agentYoloCheck');
        if (check) check.checked = wantGlobal;
        this._agentRenderPermPill();
        this._agentUpdateStatus();
        return true;
    }

    // A change to the open chat's metadata row — or to the draft that
    // becomes the row with the first message.
    async _agentPatchCurrentMeta(patch) {
        const state = this._agentState;
        const id = state && state.sessionId;
        if (!id) return null;
        if (state.draftMeta && state.draftMeta.id === id) {
            Object.assign(state.draftMeta, patch);
            if (state.sessionMeta && state.sessionMeta.id === id) Object.assign(state.sessionMeta, patch);
            this._agentRenderSessionList();
            return state.draftMeta;
        }
        try {
            const updated = await this._agentUpdateMeta(id, patch);
            this._agentRenderSessionList();
            return updated;
        } catch (e) {
            return null;
        }
    }

    // --- context meter -----------------------------------------------------------

    _agentFmtTokens(n) {
        const v = Number(n) || 0;
        if (v < 1000) return String(v);
        if (v < 1000000) return (v / 1000).toFixed(v < 10000 ? 1 : 0) + 'k';
        return (v / 1000000).toFixed(2) + 'M';
    }

    _agentContextUsage() {
        const harness = this._agentCurrentHarness();
        if (!harness || typeof harness.contextUsage !== 'function') return null;
        try { return harness.contextUsage(); } catch (e) { return null; }
    }

    _agentRenderContextMeter() {
        const btn = document.getElementById('agentCtxBtn');
        if (!btn) return;
        const usage = this._agentContextUsage();
        const hasPct = !!(usage && usage.measured && typeof usage.percent === 'number');
        const pct = hasPct ? usage.percent : null;
        const fill = btn.querySelector('.agent-ctx-fill');
        const text = btn.querySelector('.agent-ctx-text');
        if (fill) fill.style.width = (hasPct ? pct : 0) + '%';
        if (text) text.textContent = hasPct ? (pct + '%') : '—';
        const dangerPct = (usage && typeof usage.compaction_threshold_percent === 'number')
            ? usage.compaction_threshold_percent : 90;
        btn.classList.toggle('is-warn', hasPct && pct >= 70 && pct < dangerPct);
        btn.classList.toggle('is-danger', hasPct && pct >= dangerPct);
        const label = hasPct
            ? this._agentT('agent_ctx_title', {
                used: this._agentFmtTokens(usage.used), limit: this._agentFmtTokens(usage.limit), pct,
            })
            : (usage
                ? this._agentT('agent_ctx_title_unavailable', { limit: this._agentFmtTokens(usage.limit) })
                : this._agentT('agent_ctx_title_empty'));
        btn.title = label;
        btn.setAttribute('aria-label', label);
    }

    _agentOpenChatInfoPopover(anchor) {
        const state = this._agentState || {};
        const meta = state.sessionMeta || state.draftMeta || null;
        const harness = this._agentCurrentHarness();
        const isDraft = !!(state.draftMeta && state.draftMeta.id === state.sessionId);
        const fullTitle = this._agentCurrentTitle(meta);
        const sessionId = String((state.sessionId || (meta && meta.id)) || '');
        const profile = this._agentActiveProfile();
        const modelLabel = (meta && meta.model)
            || (profile && (profile.name ? `${profile.name}/${profile.model || ''}` : profile.model))
            || '—';
        const scope = (meta && meta.scope) || (harness && harness.scope)
            || { mode: 'scoped', deviceIds: [], sessionIds: [] };
        const normScope = (window.__omtAgentStore && window.__omtAgentStore.normalizeScope)
            ? window.__omtAgentStore.normalizeScope(scope)
            : { mode: 'scoped', deviceIds: [], sessionIds: [] };
        const scopeSummary = normScope.mode === 'all'
            ? this._agentT('osan_scope_all')
            : (normScope.deviceIds.length === 0 && normScope.sessionIds.length === 0
                ? this._agentT('osan_scope_empty')
                : this._agentT('osan_scope_scoped', {
                    devices: normScope.deviceIds.length,
                    sessions: normScope.sessionIds.length,
                }));

        this._agentOpenPopover(anchor, (pop) => {
            pop.setAttribute('role', 'dialog');
            pop.classList.add('agent-info-popover');
            const head = document.createElement('div');
            head.className = 'agent-popover-title';
            head.textContent = this._agentT('agent_chat_info_title');
            pop.appendChild(head);

            const addRow = (labelKey, value, { mono = false, copyValue = '', actionBtn = null } = {}) => {
                const row = document.createElement('div');
                row.className = 'agent-info-row';
                const k = document.createElement('span');
                k.className = 'agent-info-key';
                k.textContent = this._agentT(labelKey);
                const valWrap = document.createElement('div');
                valWrap.className = 'agent-info-val-wrap';
                const v = document.createElement('span');
                v.className = 'agent-info-val' + (mono ? ' is-mono' : '');
                v.textContent = value;
                valWrap.appendChild(v);
                if (actionBtn) {
                    valWrap.appendChild(actionBtn);
                }
                if (copyValue) {
                    const copyBtn = document.createElement('button');
                    copyBtn.type = 'button';
                    copyBtn.className = 'agent-info-copy-btn';
                    copyBtn.textContent = this._agentT('agent_chat_info_copy_id');
                    copyBtn.addEventListener('click', () => {
                        const doCopy = async () => {
                            const sb = window.__omtShellBridge;
                            if (sb && typeof sb.writeClipboardText === 'function') {
                                await sb.writeClipboardText(window, this._shellInfo, { text: copyValue });
                                return true;
                            }
                            if (navigator.clipboard && typeof navigator.clipboard.writeText === 'function') {
                                await navigator.clipboard.writeText(copyValue);
                                return true;
                            }
                            const ta = document.createElement('textarea');
                            ta.value = copyValue;
                            ta.setAttribute('readonly', '');
                            ta.style.position = 'fixed';
                            ta.style.opacity = '0';
                            document.body.appendChild(ta);
                            ta.select();
                            try {
                                const ok = typeof document.execCommand === 'function' && document.execCommand('copy');
                                return !!ok;
                            } finally {
                                ta.remove();
                            }
                        };
                        void doCopy().then((ok) => {
                            if (!ok) return;
                            copyBtn.textContent = this._agentT('agent_chat_info_copied');
                            setTimeout(() => { copyBtn.textContent = this._agentT('agent_chat_info_copy_id'); }, 1500);
                        }).catch(() => {});
                    });
                    valWrap.appendChild(copyBtn);
                }
                row.append(k, valWrap);
                pop.appendChild(row);
            };

            let inlineRenameBtn = null;
            if (sessionId) {
                inlineRenameBtn = document.createElement('button');
                inlineRenameBtn.type = 'button';
                inlineRenameBtn.id = 'agentInfoRenameBtn';
                inlineRenameBtn.className = 'agent-info-copy-btn';
                inlineRenameBtn.textContent = this._agentT('agent_chat_info_rename');
                inlineRenameBtn.title = this._agentT('agent_rename_chat');
                inlineRenameBtn.addEventListener('click', () => {
                    this._agentClosePopover();
                    void this._agentRenameSession(sessionId);
                });
            }
            addRow('agent_chat_info_name', fullTitle, { actionBtn: inlineRenameBtn });
            addRow('agent_chat_info_id', isDraft || !sessionId
                ? this._agentT('agent_chat_info_draft')
                : sessionId, { mono: true, copyValue: !isDraft && sessionId ? sessionId : '' });
            addRow('agent_chat_info_model', String(modelLabel));
            addRow('agent_chat_info_scope', scopeSummary);
            if (meta && meta.created_at && !isDraft) {
                addRow('agent_chat_info_created', this._agentFmtTs(meta.created_at), { mono: true });
            }

            // Per-session run limits: explicit Global / Unlimited / Custom switch + help tooltip.
            const behavior = this._agentBehavior();
            const core = this._agentMods().core || {};
            const defaultIter = core.MAX_ITERATIONS || 200;
            const globalStepsVal = behavior.maxIterations !== null ? behavior.maxIterations : defaultIter;
            const fmtGlobalVal = (val, unit) => (val === 0
                ? this._agentT('agent_chat_limits_unlimited')
                : (unit ? `${val}${unit}` : String(val)));

            const limitsBox = document.createElement('div');
            limitsBox.className = 'agent-info-limits';
            const limitsHead = document.createElement('div');
            limitsHead.className = 'agent-info-limits-head';
            const limitsTitle = document.createElement('span');
            limitsTitle.className = 'agent-info-key';
            limitsTitle.textContent = this._agentT('agent_chat_limits_title');
            const helpWrap = document.createElement('span');
            helpWrap.className = 'agent-info-help-wrap';
            const helpBtn = document.createElement('button');
            helpBtn.type = 'button';
            helpBtn.id = 'agentLimitsHelpBtn';
            helpBtn.className = 'agent-info-help-btn';
            helpBtn.textContent = '?';
            helpBtn.setAttribute('aria-label', this._agentT('agent_chat_limits_help_aria'));
            helpBtn.setAttribute('aria-expanded', 'false');
            const helpTip = document.createElement('div');
            helpTip.className = 'agent-info-help-tip';
            helpTip.setAttribute('role', 'tooltip');
            helpTip.textContent = this._agentT('agent_chat_limits_help_tip');
            helpBtn.addEventListener('click', (ev) => {
                ev.preventDefault();
                ev.stopPropagation();
                const open = helpWrap.classList.toggle('is-open');
                helpBtn.setAttribute('aria-expanded', open ? 'true' : 'false');
            });
            helpWrap.append(helpBtn, helpTip);
            limitsHead.append(limitsTitle, helpWrap);
            limitsBox.appendChild(limitsHead);

            const limitsList = document.createElement('div');
            limitsList.className = 'agent-info-limits-list';
            const makeLimitControl = (id, labelKey, rawVal, globalDisplay, placeholderVal) => {
                const parsed = this._agentParseOptionalNonNegInt(rawVal);
                let mode = parsed === null ? 'global' : (parsed === 0 ? 'unlimited' : 'custom');
                let lastCustom = parsed !== null && parsed > 0 ? String(parsed) : '';

                const row = document.createElement('div');
                row.className = 'agent-info-limit-row';
                const rowHead = document.createElement('div');
                rowHead.className = 'agent-info-limit-row-head';
                const lbl = document.createElement('span');
                lbl.className = 'agent-info-limit-label';
                lbl.textContent = this._agentT(labelKey);
                const gHint = document.createElement('span');
                gHint.className = 'agent-info-limit-global';
                gHint.textContent = this._agentT('agent_chat_limits_global_val', { val: globalDisplay });
                rowHead.append(lbl, gHint);

                const controls = document.createElement('div');
                controls.className = 'agent-info-limit-controls';
                const seg = document.createElement('div');
                seg.className = 'agent-limit-seg';
                seg.setAttribute('role', 'radiogroup');
                seg.setAttribute('aria-label', this._agentT(labelKey));

                const inp = document.createElement('input');
                inp.type = 'number';
                inp.id = id;
                inp.className = 'agent-limit-custom-input';
                inp.min = '0';
                inp.step = '1';
                inp.placeholder = String(placeholderVal);
                inp.value = parsed !== null ? String(parsed) : '';
                inp.setAttribute('aria-label', this._agentT(labelKey));

                const modes = [
                    { key: 'global', label: this._agentT('agent_chat_limits_inherit') },
                    { key: 'unlimited', label: this._agentT('agent_chat_limits_unlimited') },
                    { key: 'custom', label: this._agentT('agent_chat_limits_custom') },
                ];
                const buttons = {};
                const syncUi = (nextMode, { focusInput = false } = {}) => {
                    mode = nextMode;
                    for (const m of modes) {
                        const active = m.key === mode;
                        buttons[m.key].classList.toggle('is-active', active);
                        buttons[m.key].setAttribute('aria-checked', active ? 'true' : 'false');
                    }
                    inp.hidden = mode !== 'custom';
                    if (mode === 'global') {
                        inp.value = '';
                    } else if (mode === 'unlimited') {
                        inp.value = '0';
                    } else {
                        inp.value = lastCustom || '';
                        if (focusInput) {
                            try { inp.focus(); } catch (_) { /* noop */ }
                        }
                    }
                };
                for (const m of modes) {
                    const btn = document.createElement('button');
                    btn.type = 'button';
                    btn.className = 'agent-limit-seg-btn';
                    btn.setAttribute('role', 'radio');
                    btn.dataset.limitMode = m.key;
                    btn.textContent = m.label;
                    btn.addEventListener('click', () => {
                        if (mode === 'custom' && inp.value.trim() && Number(inp.value) > 0) {
                            lastCustom = inp.value.trim();
                        }
                        syncUi(m.key, { focusInput: m.key === 'custom' });
                    });
                    buttons[m.key] = btn;
                    seg.appendChild(btn);
                }
                inp.addEventListener('input', () => {
                    const v = this._agentParseOptionalNonNegInt(inp.value);
                    if (v !== null && v > 0) lastCustom = String(v);
                    if (v === 0 && mode === 'custom') {
                        syncUi('unlimited');
                    }
                });
                syncUi(mode);
                controls.append(seg, inp);
                row.append(rowHead, controls);
                return { row, inp, getMode: () => mode };
            };
            const stepsCtrl = makeLimitControl(
                'agentSessionMaxSteps', 'agent_chat_limits_steps',
                meta && meta.max_iterations, fmtGlobalVal(globalStepsVal, ''), defaultIter,
            );
            const durCtrl = makeLimitControl(
                'agentSessionMaxDuration', 'agent_chat_limits_duration',
                meta && meta.max_duration_min, fmtGlobalVal(behavior.maxDurationMin, 'm'), 60,
            );
            const tokCtrl = makeLimitControl(
                'agentSessionMaxTokens', 'agent_chat_limits_tokens',
                meta && meta.max_run_tokens_k, fmtGlobalVal(behavior.maxRunTokensK, 'k'), 500,
            );
            limitsList.append(stepsCtrl.row, durCtrl.row, tokCtrl.row);
            limitsBox.appendChild(limitsList);
            const applyLimitsBtn = document.createElement('button');
            applyLimitsBtn.type = 'button';
            applyLimitsBtn.id = 'agentSessionLimitsApply';
            applyLimitsBtn.className = 'modal-btn';
            applyLimitsBtn.textContent = this._agentT('agent_chat_limits_apply');
            applyLimitsBtn.addEventListener('click', () => {
                void this._agentSaveSessionLimits({
                    maxIterations: stepsCtrl.inp.value,
                    maxDurationMin: durCtrl.inp.value,
                    maxRunTokensK: tokCtrl.inp.value,
                });
                this._agentClosePopover();
            });
            limitsBox.appendChild(applyLimitsBtn);
            pop.appendChild(limitsBox);

            const actions = document.createElement('div');
            actions.className = 'agent-info-actions';
            const exportBtn = document.createElement('button');
            exportBtn.type = 'button';
            exportBtn.id = 'agentExportBtn';
            exportBtn.className = 'modal-btn';
            exportBtn.textContent = this._agentT('agent_export_chat');
            exportBtn.title = this._agentT('agent_export_chat_title');
            exportBtn.disabled = isDraft || !sessionId;
            exportBtn.addEventListener('click', () => {
                this._agentClosePopover();
                void this._agentExportCurrentSession();
            });
            actions.appendChild(exportBtn);
            pop.appendChild(actions);
        });
    }

    _agentOpenContextPopover(anchor) {
        const usage = this._agentContextUsage();
        const harness = this._agentCurrentHarness();
        this._agentOpenPopover(anchor, (pop) => {
            pop.setAttribute('role', 'dialog');
            pop.classList.add('agent-ctx-popover');
            const head = document.createElement('div');
            head.className = 'agent-popover-title';
            head.textContent = this._agentT('agent_ctx_heading');
            pop.appendChild(head);
            const row = (label, value) => {
                const line = document.createElement('div');
                line.className = 'agent-ctx-row';
                const k = document.createElement('span');
                k.textContent = label;
                const v = document.createElement('strong');
                v.textContent = value;
                line.appendChild(k);
                line.appendChild(v);
                pop.appendChild(line);
            };
            if (!usage) {
                const none = document.createElement('p');
                none.className = 'agent-popover-note';
                none.textContent = this._agentT('agent_ctx_title_empty');
                pop.appendChild(none);
                return;
            }
            const hasPct = !!(usage.measured && typeof usage.percent === 'number');
            row(this._agentT('agent_ctx_used'), hasPct
                ? (this._agentFmtTokens(usage.used) + ' / ' + this._agentFmtTokens(usage.limit) + ' (' + usage.percent + '%)')
                : ('— / ' + this._agentFmtTokens(usage.limit)));
            row(this._agentT('agent_ctx_source'), this._agentT(usage.measured
                ? 'agent_ctx_source_measured' : 'agent_ctx_source_unavailable'));
            const totals = usage.totals || {};
            row(this._agentT('agent_ctx_requests'), String(totals.requests || 0));
            row(this._agentT('agent_ctx_tokens_in'), this._agentFmtTokens(totals.input_tokens));
            row(this._agentT('agent_ctx_tokens_out'), this._agentFmtTokens(totals.output_tokens));
            if (totals.cache_read_tokens) {
                row(this._agentT('agent_ctx_tokens_cached'), this._agentFmtTokens(totals.cache_read_tokens));
            }
            const notes = harness && harness._notes;
            if (notes && notes.count) row(this._agentT('agent_memory_title'), String(notes.count));
            const note = document.createElement('p');
            note.className = 'agent-popover-note';
            const threshPct = typeof usage.compaction_threshold_percent === 'number'
                ? usage.compaction_threshold_percent : 90;
            const threshTok = usage.compaction_threshold_tokens
                ? this._agentFmtTokens(usage.compaction_threshold_tokens) : '';
            note.textContent = this._agentT('agent_ctx_note', {
                pct: threshPct,
                tokens: threshTok,
            });
            pop.appendChild(note);
            const compact = document.createElement('button');
            compact.type = 'button';
            compact.id = 'agentCompactBtn';
            compact.className = 'modal-btn';
            compact.textContent = this._agentT('agent_compact_now');
            compact.disabled = !!(harness && harness.state && harness.state.running);
            compact.addEventListener('click', () => { void this._agentCompactNow(); });
            pop.appendChild(compact);
        });
    }

    async _agentCompactNow() {
        const harness = this._agentCurrentHarness();
        this._agentClosePopover();
        if (!harness || typeof harness.compactNow !== 'function') return false;
        this._agentSetActivity('agent_activity_compacting');
        let result;
        try { result = await harness.compactNow(); }
        catch (e) { result = { ok: false, reason: 'failed', error: String((e && e.message) || e) }; }
        if (this._agentCurrentHarness() !== harness) return false;
        if (!(harness.state && harness.state.running)) this._agentSetActivity(null);
        if (result && result.ok) {
            // The summary replaced the older part of the conversation: show
            // what the model now has.
            this._agentRenderTranscript(harness.messages);
            this._agentAppendNotice(this._agentT('agent_compact_done'));
        } else if (result && result.reason === 'running') {
            this._agentAppendNotice(this._agentT('agent_compact_running'));
        } else if (result && result.reason === 'nothing') {
            this._agentAppendNotice(this._agentT('agent_compact_nothing'));
        } else {
            this._agentAppendNotice('⚠ ' + this._agentT('agent_compact_failed',
                { reason: String((result && result.error) || '') }));
        }
        this._agentRenderContextMeter();
        return !!(result && result.ok);
    }

    // --- slash commands ------------------------------------------------------------

    _agentSlashCommands() {
        return [
            { name: '/compact', desc: 'agent_slash_compact' },
            { name: '/new', desc: 'agent_slash_new' },
            { name: '/status', desc: 'agent_slash_status' },
            { name: '/auto', desc: 'agent_slash_auto' },
            { name: '/remember ', desc: 'agent_slash_remember', takesText: true },
            { name: '/memories', desc: 'agent_slash_memories' },
            { name: '/memories suggest', desc: 'agent_slash_memories_suggest' },
            { name: '/goal ', desc: 'agent_slash_goal', takesText: true },
            { name: '/goal status', desc: 'agent_slash_goal_status' },
            { name: '/goal pause', desc: 'agent_slash_goal_pause' },
            { name: '/goal resume', desc: 'agent_slash_goal_resume' },
            { name: '/goal stop', desc: 'agent_slash_goal_stop' },
            { name: '/goal clear', desc: 'agent_slash_goal_clear' },
            { name: '/help', desc: 'agent_slash_help' },
        ];
    }

    _agentSlashMatches() {
        const input = document.getElementById('agentInput');
        const value = input ? String(input.value) : '';
        if (!/^\/[a-z]*( [a-z]*)?$/i.test(value)) return [];
        const typed = value.toLowerCase();
        const all = this._agentSlashCommands();
        // A finished command needs no menu.
        if (all.some((c) => !c.takesText && c.name === typed)) return [];
        return all.filter((c) => c.name.indexOf(typed) === 0 && c.name !== typed);
    }

    _agentUpdateSlashMenu() {
        const menu = document.getElementById('agentSlashMenu');
        if (!menu) return;
        const matches = this._agentSlashMatches();
        menu.textContent = '';
        menu.hidden = !matches.length;
        if (!matches.length) { this._agentSlashIndex = 0; return; }
        this._agentSlashIndex = Math.min(this._agentSlashIndex || 0, matches.length - 1);
        matches.forEach((cmd, index) => {
            const item = document.createElement('button');
            item.type = 'button';
            item.className = 'agent-slash-item' + (index === this._agentSlashIndex ? ' is-active' : '');
            item.setAttribute('role', 'option');
            item.setAttribute('aria-selected', index === this._agentSlashIndex ? 'true' : 'false');
            const name = document.createElement('code');
            name.textContent = cmd.takesText ? cmd.name + '…' : cmd.name;
            item.appendChild(name);
            const desc = document.createElement('span');
            desc.textContent = this._agentT(cmd.desc);
            item.appendChild(desc);
            // mousedown, not click: the textarea must keep its focus.
            item.addEventListener('mousedown', (ev) => {
                ev.preventDefault();
                this._agentApplySlashCommand(cmd);
            });
            menu.appendChild(item);
        });
    }

    _agentCloseSlashMenu() {
        const menu = document.getElementById('agentSlashMenu');
        if (menu) { menu.hidden = true; menu.textContent = ''; }
        this._agentSlashIndex = 0;
    }

    _agentApplySlashCommand(cmd) {
        const input = document.getElementById('agentInput');
        if (!input || !cmd) return;
        input.value = cmd.name;
        this._agentResizeInput(input);
        this._agentCloseSlashMenu();
        input.focus();
        if (!cmd.takesText) void this._agentSend();
    }

    // Keys the open menu takes before the composer sees them. True = handled.
    _agentSlashMenuKey(ev) {
        const menu = document.getElementById('agentSlashMenu');
        if (!menu || menu.hidden || ev.isComposing || ev.keyCode === 229) return false;
        const matches = this._agentSlashMatches();
        if (!matches.length) return false;
        if (ev.key === 'ArrowDown' || ev.key === 'ArrowUp') {
            ev.preventDefault();
            const step = ev.key === 'ArrowDown' ? 1 : -1;
            this._agentSlashIndex = ((this._agentSlashIndex || 0) + step + matches.length) % matches.length;
            this._agentUpdateSlashMenu();
            return true;
        }
        if (ev.key === 'Escape') {
            ev.preventDefault();
            ev.stopPropagation();
            this._agentCloseSlashMenu();
            return true;
        }
        if (ev.key === 'Tab' || (ev.key === 'Enter' && !ev.shiftKey)) {
            ev.preventDefault();
            this._agentApplySlashCommand(matches[this._agentSlashIndex || 0]);
            return true;
        }
        return false;
    }

    // Commands that act on the chat itself. True = handled, nothing is sent
    // to the model. (/goal … stays with _agentSendUnlocked.)
    async _agentRunSlashCommand(text, harness, clearInput) {
        if (text === '/compact') {
            clearInput();
            await this._agentCompactNow();
            return true;
        }
        if (text === '/new') {
            clearInput();
            await this._agentNewSessionUnlocked();
            return true;
        }
        if (text === '/status') {
            clearInput();
            const usage = this._agentContextUsage();
            const profile = harness.profile || {};
            this._agentAppendNotice(this._agentT('agent_status_notice', {
                model: String(profile.name || profile.id || '') + '/' + String(profile.model || ''),
                used: usage ? this._agentFmtTokens(usage.used) : '0',
                limit: usage ? this._agentFmtTokens(usage.limit) : '0',
                pct: usage ? usage.percent : 0,
                mode: this._agentT('agent_perm_mode_' + this._agentPermMode()),
            }));
            return true;
        }
        if (text === '/auto') {
            clearInput();
            // Not awaited: the confirmation must not hold the chat lock.
            void this._agentSetPermMode(this._agentPermMode() === 'ask' ? 'chat' : 'ask');
            return true;
        }
        if (text.startsWith('/remember ')) {
            const memory = this._agentMods().memory;
            try {
                await memory.addMemory(localStorage, { text: text.slice(10), status: 'active', source: 'user', chatId: harness.sessionId });
                clearInput();
                this._agentAppendNotice(this._agentT(memory.memoryEnabled(localStorage) ? 'agent_memory_saved' : 'agent_memory_saved_off'));
            } catch (e) {
                this.showMessageGuard(this._agentMemoryError(e));
            }
            return true;
        }
        if (text === '/memories') {
            clearInput();
            const notes = this._agentMods().memory;
            let lines;
            try {
                lines = notes.loadMemory(localStorage).map((e) => '- ' + e.text
                    + (e.status === 'active' ? '' : ' (' + this._agentT('agent_memory_proposed') + ')'));
            } catch (e) { lines = [this._agentMemoryError(e)]; }
            this._agentAppendNotice((lines.length ? lines.join('\n') : this._agentT('agent_memory_empty'))
                + '\n' + this._agentT('agent_memory_where'));
            return true;
        }
        if (text === '/help') {
            clearInput();
            this._agentAppendNotice(this._agentSlashCommands()
                .map((c) => (c.takesText ? c.name + '…' : c.name) + ' — ' + this._agentT(c.desc)).join('\n'));
            return true;
        }
        return false;
    }

    // --- behaviour settings (Settings → Osan → Behaviour) ----------------------------

    _agentParseOptionalNonNegInt(raw) {
        if (raw === null || raw === undefined) return null;
        const trimmed = String(raw).trim();
        if (!trimmed) return null;
        const n = Number(trimmed);
        if (!Number.isFinite(n) || n < 0) return null;
        return Math.floor(n);
    }

    _agentBehavior() {
        let maxIterations = null;
        let maxDurationMin = 0;
        let maxRunTokensK = 0;
        let injectClock = true;
        let instructions = '';
        try {
            const rawSteps = localStorage.getItem('omt_agent_max_steps');
            maxIterations = this._agentParseOptionalNonNegInt(rawSteps);
            maxDurationMin = this._agentParseOptionalNonNegInt(localStorage.getItem('omt_agent_max_duration_min')) || 0;
            maxRunTokensK = this._agentParseOptionalNonNegInt(localStorage.getItem('omt_agent_max_run_tokens_k')) || 0;
            injectClock = localStorage.getItem('omt_agent_inject_clock') !== '0';
            instructions = String(localStorage.getItem('omt_agent_instructions') || '').trim().slice(0, 4000);
        } catch (e) { /* defaults */ }
        return {
            // null = inherit core.MAX_ITERATIONS (200); 0 = unlimited; >= 1 = exact cap (no 1000 ceiling).
            maxIterations,
            maxDurationMin,
            maxRunTokensK,
            injectClock,
            instructions,
            customPrompt: instructions
                ? 'Standing instructions from the user (Settings → Osan; they apply to every chat):\n' + instructions
                : null,
        };
    }

    _agentEffectiveRunLimits(meta) {
        const behavior = this._agentBehavior();
        const core = this._agentMods().core || {};
        const defaultIter = core.MAX_ITERATIONS || 200;
        const sessSteps = meta ? this._agentParseOptionalNonNegInt(meta.max_iterations) : null;
        const sessDurMin = meta ? this._agentParseOptionalNonNegInt(meta.max_duration_min) : null;
        const sessTokK = meta ? this._agentParseOptionalNonNegInt(meta.max_run_tokens_k) : null;
        const maxIterations = sessSteps !== null
            ? sessSteps
            : (behavior.maxIterations !== null ? behavior.maxIterations : defaultIter);
        const effDurMin = sessDurMin !== null ? sessDurMin : behavior.maxDurationMin;
        const effTokK = sessTokK !== null ? sessTokK : behavior.maxRunTokensK;
        return {
            maxIterations,
            maxDurationMs: effDurMin > 0 ? effDurMin * 60000 : 0,
            maxRunTokens: effTokK > 0 ? effTokK * 1000 : 0,
        };
    }

    async _agentSaveSessionLimits({ maxIterations, maxDurationMin, maxRunTokensK }) {
        const state = this._agentState;
        const harness = state && state.harness;
        if (!state || !harness) return false;
        const patch = {
            max_iterations: this._agentParseOptionalNonNegInt(maxIterations),
            max_duration_min: this._agentParseOptionalNonNegInt(maxDurationMin),
            max_run_tokens_k: this._agentParseOptionalNonNegInt(maxRunTokensK),
        };
        if (state.sessionMeta) Object.assign(state.sessionMeta, patch);
        if (state.draftMeta && state.draftMeta.id === state.sessionId) {
            Object.assign(state.draftMeta, patch);
        }
        const eff = this._agentEffectiveRunLimits(state.sessionMeta || state.draftMeta);
        if (harness.config) {
            harness.config.maxIterations = eff.maxIterations;
            harness.config.maxDurationMs = eff.maxDurationMs;
            harness.config.maxRunTokens = eff.maxRunTokens;
        }
        if (!(state.draftMeta && state.draftMeta.id === state.sessionId) && state.sessionId) {
            await this._agentUpdateMeta(state.sessionId, patch);
        }
        return true;
    }

    _agentSaveBehavior({ steps, durationMin, tokensK, injectClock, instructions }) {
        try {
            if (steps !== undefined) {
                const parsed = this._agentParseOptionalNonNegInt(steps);
                if (parsed !== null) localStorage.setItem('omt_agent_max_steps', String(parsed));
                else localStorage.removeItem('omt_agent_max_steps');
            }
            if (durationMin !== undefined) {
                const parsed = this._agentParseOptionalNonNegInt(durationMin);
                if (parsed !== null && parsed > 0) localStorage.setItem('omt_agent_max_duration_min', String(parsed));
                else localStorage.removeItem('omt_agent_max_duration_min');
            }
            if (tokensK !== undefined) {
                const parsed = this._agentParseOptionalNonNegInt(tokensK);
                if (parsed !== null && parsed > 0) localStorage.setItem('omt_agent_max_run_tokens_k', String(parsed));
                else localStorage.removeItem('omt_agent_max_run_tokens_k');
            }
            if (injectClock !== undefined) {
                if (injectClock) localStorage.removeItem('omt_agent_inject_clock');
                else localStorage.setItem('omt_agent_inject_clock', '0');
            }
            if (instructions !== undefined) {
                const text = String(instructions || '').trim().slice(0, 4000);
                if (text) localStorage.setItem('omt_agent_instructions', text);
                else localStorage.removeItem('omt_agent_instructions');
            }
        } catch (e) {
            return false;
        }
        // Chats already open follow without being reopened (preserving per-session overrides).
        const behavior = this._agentBehavior();
        for (const harness of this._agentLiveHarnesses()) {
            if (!harness.config) continue;
            const meta = (this._agentState && this._agentState.sessionId === harness.sessionId)
                ? (this._agentState.sessionMeta || this._agentState.draftMeta)
                : (this._agentRunMap().get(harness.sessionId)?.meta || null);
            const eff = this._agentEffectiveRunLimits(meta);
            harness.config.maxIterations = eff.maxIterations;
            harness.config.maxDurationMs = eff.maxDurationMs;
            harness.config.maxRunTokens = eff.maxRunTokens;
            harness.config.injectClock = behavior.injectClock;
            harness.config.customPrompt = behavior.customPrompt;
        }
        return true;
    }

    // --- schedules ---------------------------------------------------------------
    //
    // One page of the browser is the scheduler (a Web Lock says which); the
    // others wait for the lock. A run is an ordinary chat in the background,
    // with a harness that refuses whatever it would have to ask for.

    // Whose schedules may run: the account signed in now. Empty: none.
    _agentScheduleAccount() {
        try { return (typeof this._splitLayoutKey === 'function' && this._splitLayoutKey()) || ''; } catch (e) { return ''; }
    }

    _agentSchedulesSupported() {
        const locks = typeof navigator !== 'undefined' && navigator.locks;
        return !!(this._agentMods().schedule && locks && typeof locks.request === 'function');
    }

    _agentStartScheduler() {
        if (this._agentScheduler || !this._agentSchedulesSupported()) return;
        const abort = new AbortController();
        const me = { abort, timer: null };
        this._agentScheduler = me;
        Promise.resolve(navigator.locks.request('omt-agent-scheduler', { mode: 'exclusive', signal: abort.signal }, (lock) => {
            if (!lock || abort.signal.aborted) return undefined;
            const tick = () => { void this._agentScheduleTick().catch((e) => console.warn('Osan schedules:', e)); };
            me.timer = setInterval(tick, 30000);
            tick();
            return new Promise((resolve) => { abort.signal.addEventListener('abort', resolve, { once: true }); });
        })).catch(() => { /* stopped while waiting for the lock */ });
    }

    _agentStopScheduler() {
        const me = this._agentScheduler;
        if (!me) return;
        this._agentScheduler = null;
        if (me.timer) clearInterval(me.timer);
        me.abort.abort();
        for (const harness of this._agentScheduledRuns()) harness.requestStop();
    }

    // Scheduled runs at work, on screen or not.
    _agentScheduledRuns() {
        return this._agentLiveHarnesses().filter((harness) => harness._agentScheduleId && this._agentIsRunning(harness));
    }

    async _agentScheduleTick(now = Date.now()) {
        if (this._agentScheduleTicking) return;
        const account = this._agentScheduleAccount();
        if (!account || !this._agentEnabled()) return;
        this._agentScheduleTicking = true;
        try {
            const mod = this._agentMods().schedule;
            for (const schedule of mod.loadSchedules(localStorage)) {
                if (schedule.account !== account) continue;
                const due = mod.dueSlot(schedule, now);
                if (!due) continue;
                const busy = this._agentScheduledRuns().some((harness) => harness._agentScheduleId === schedule.id);
                // No room yet: the slot stays open and is looked at again.
                if (due.run && !busy && !this._agentScheduleRoom()) continue;
                const claimed = await mod.claimSlot(localStorage, schedule.id, due.slot);
                if (claimed && due.run && !busy) await this._agentRunSchedule(claimed);
            }
        } finally { this._agentScheduleTicking = false; }
    }

    // One place is kept for the user, unless there is only one.
    _agentScheduleRoom() {
        const limit = this._agentParallelLimit();
        return this._agentRunningCount() < limit && this._agentScheduledRuns().length < Math.max(1, limit - 1);
    }

    async _agentRunSchedule(schedule) {
        const mod = this._agentMods().schedule;
        const id = 'agent-' + Date.now().toString(36) + '-' + Math.random().toString(36).slice(2, 8);
        let release = null;
        try {
            if (!this._agentEnsureInited()) throw new Error('Osan is not available on this page');
            // Its own provider and model or none: the task is not sent to
            // whichever other provider happens to be selected.
            const entry = this._agentProfiles().find((p) => p.id === schedule.provider);
            if (!entry) throw new Error(this._agentT('agent_schedule_no_provider'));
            const profile = Object.assign({}, entry, schedule.model ? { model: schedule.model } : {});
            release = await new Promise((resolve, reject) => {
                Promise.resolve(navigator.locks.request('omt-agent-session-' + id, { mode: 'exclusive', ifAvailable: true }, (lock) => {
                    if (!lock) { reject(new Error('chat lock unavailable')); return undefined; }
                    return new Promise((done) => resolve(done));
                })).catch(reject);
            });
            if (!this._agentStore) await this._agentRefreshSessionList();
            const now = Date.now();
            const meta = {
                id, provider: profile.id, model: profile.model, created_at: now, updated_at: now,
                title: schedule.name, title_source: 'manual', preview: this._agentMetaPreview(schedule.prompt),
                scope: schedule.scope, origin: 'schedule', schedule_id: schedule.id,
            };
            const { harness } = await this._agentBuildHarness(id, meta, {
                draft: true, profile, maxIterations: 60, unattended: { approval: schedule.approval },
            });
            harness._agentScheduleId = schedule.id;
            this._agentRunMap().set(id, {
                id, harness, meta, pendingAsks: [], lock: { release, name: 'omt-agent-session-' + id, held: true },
            });
            await this._agentStore.putMeta(meta);
            await harness.startSession(id);
            harness._agentSessionPersisted = true;
            this._agentState.sessions = (this._agentState.sessions || []).concat([meta]);
            let timedOut = false;
            const timer = setTimeout(() => { timedOut = true; harness.requestStop(); }, 15 * 60000);
            const turn = harness.sendUserMessage(schedule.prompt);
            harness._agentPanelTurnPromise = turn;
            this._agentRenderSessionList();
            void (async () => {
                let outcome;
                try { outcome = await turn; } catch (e) { outcome = { status: 'error', error: String((e && e.message) || e) }; }
                clearTimeout(timer);
                harness._agentPanelTurnPromise = null;
                await this._agentScheduleDone(schedule, id, timedOut ? { status: 'timeout' } : outcome, harness.unattendedDenied);
            })().catch((e) => console.warn('Osan schedule record failed:', e));
            return id;
        } catch (e) {
            const run = this._agentRunMap().get(id);
            if (run) this._agentDisposeRun(run);
            else if (release) release();
            await this._agentScheduleDone(schedule, '', { status: 'error', error: String((e && e.message) || e) }, 0);
            return null;
        }
    }

    // Speaks up only when a person has to do something.
    async _agentScheduleDone(schedule, chatId, outcome, denied) {
        const mod = this._agentMods().schedule;
        const status = (outcome && outcome.status) || 'error';
        // Stopped by the user is neither a success nor a failure to count.
        const failed = status !== 'done' && status !== 'stopped';
        const saved = await mod.recordRun(localStorage, schedule.id, {
            at: Date.now(), chat_id: chatId, status, denied, error: (outcome && outcome.error) || '',
        }, { failed });
        const key = saved && saved.paused ? 'agent_schedule_paused' : failed ? 'agent_schedule_failed'
            : denied ? 'agent_schedule_denied' : null;
        if (key) this._agentNotifyBackground(chatId, this._agentT(key, { name: schedule.name, n: denied }));
        await this._agentPruneScheduleChats(schedule.id);
        this._agentRefreshScheduleUi();
    }

    async _agentPruneScheduleChats(scheduleId, keep = 20) {
        const store = this._agentStore;
        if (!store) return;
        const old = (await store.listMetas()).filter((m) => m.schedule_id === scheduleId && !m.pinned)
            .sort((a, b) => b.created_at - a.created_at).slice(keep);
        for (const meta of old) {
            if (this._agentState.sessionId === meta.id || this._agentRunMap().has(meta.id)) continue;
            await navigator.locks.request('omt-agent-session-' + meta.id, { mode: 'exclusive', ifAvailable: true }, async (lock) => {
                if (lock) await store.deleteSession(meta.id);
            });
            this._agentFinishedMap().delete(meta.id);
        }
        if (old.length) await this._agentRefreshSessionList();
    }

    // A scheduled run ended while it was on screen: from here on it is a
    // chat with a user, with the ordinary questions.
    _agentAttendChat(id, harness, outcome) {
        void (async () => {
            try { await harness._agentPanelTurnPromise; } catch (e) { /* the outcome says it */ }
            await this._agentWithSessionOperation(async () => {
                if (this._agentState.harness !== harness) return;
                this._agentFinishedMap().set(id, outcome || { status: 'done' });
                await this._agentStopCurrentHarness();
                const meta = await this._agentStore.getMeta(id);
                if (meta) await this._agentActivate(id, meta);
            });
        })().catch((e) => console.warn('Osan schedule chat failed:', e));
    }

    _agentScheduleError(e) {
        const known = ['interval', 'time', 'days', 'at', 'name', 'prompt', 'prompt_long', 'past', 'full', 'unreadable', 'missing'];
        return known.includes(e && e.code) ? this._agentT('agent_schedule_err_' + e.code) : String((e && e.message) || e);
    }

    _agentScheduleWhen(spec) {
        if (spec.kind === 'interval') {
            return spec.minutes % 60 ? this._agentT('agent_schedule_every_minutes', { n: spec.minutes })
                : this._agentT('agent_schedule_every_hours', { n: spec.minutes / 60 });
        }
        if (spec.kind === 'once') return new Date(spec.at).toLocaleString();
        return (spec.days.length === 7 ? this._agentT('agent_schedule_every_day') : spec.days.map((d) => this._agentDayName(d)).join(', '))
            + ' ' + spec.time;
    }

    _agentDayName(day) {
        const lang = document.documentElement.lang || undefined;
        try { return new Date(2023, 0, 1 + day).toLocaleDateString(lang, { weekday: 'short' }); } catch (e) { return String(day); }
    }

    _agentRenderScheduleSection(el, { compact = false } = {}) {
        const mod = this._agentMods().schedule;
        if (!mod) return;
        const make = (tag, className, text) => {
            const node = document.createElement(tag);
            if (className) node.className = className;
            if (text) node.textContent = text;
            return node;
        };
        const button = (label, fn, kind) => {
            const btn = make('button', 'modal-btn' + (kind ? ' ' + kind : ''), this._agentT(label));
            btn.type = 'button';
            btn.addEventListener('click', fn);
            return btn;
        };
        const section = make('section', 'agent-settings-section agent-schedule-section' + (compact ? ' is-sidebar' : ''));
        section.id = 'agentScheduleSection';
        if (!compact) {
            section.appendChild(make('h4', '', this._agentT('agent_schedule_title')));
        }
        const headBar = make('div', 'agent-schedule-head-bar');
        const desc = make('p', 'agent-settings-section-description', this._agentT('agent_schedule_desc'));
        el.appendChild(section);
        if (!this._agentSchedulesSupported()) {
            section.appendChild(desc);
            section.appendChild(make('p', 'agent-settings-section-description', this._agentT('agent_schedule_unsupported')));
            return;
        }
        const addBtn = button('agent_schedule_add', () => openForm(null), 'primary');
        addBtn.id = 'agentScheduleAdd';
        headBar.appendChild(addBtn);
        section.appendChild(headBar);
        section.appendChild(desc);
        const status = make('span', 'agent-settings-inline-status');
        status.id = 'agentScheduleStatus';
        status.setAttribute('role', 'status');
        const form = make('div', 'agent-schedule-form');
        const list = make('div', 'agent-memory-list agent-schedule-list');
        section.appendChild(form);
        section.appendChild(status);
        section.appendChild(list);

        const expandedRuns = new Set();
        const act = async (fn, done) => {
            try {
                const result = await fn();
                status.textContent = done ? this._agentT(done) : '';
                this._agentRefreshScheduleBadge();
                draw();
                return result === undefined ? true : result;
            } catch (e) {
                status.textContent = this._agentScheduleError(e);
                return false;
            }
        };
        const confirmAuto = () => this._agentModal(this._agentT('agent_schedule_auto_title'),
            [make('p', '', this._agentT('agent_schedule_auto_body'))], [
                { label: this._agentT('agent_schedule_auto_yes'), value: true, kind: 'danger' },
                { label: this._agentT('agent_cancel'), value: false, kind: 'primary' },
            ]);
        const draw = () => {
            list.textContent = '';
            let all;
            try { all = mod.loadSchedules(localStorage); } catch (e) {
                list.appendChild(make('p', 'agent-settings-section-description', this._agentScheduleError(e)));
                return;
            }
            const account = this._agentScheduleAccount();
            const allSessions = (this._agentState && Array.isArray(this._agentState.sessions))
                ? this._agentState.sessions : [];
            if (!all.length) list.appendChild(make('p', 'agent-settings-section-description', this._agentT('agent_schedule_empty')));
            for (const s of all) {
                const row = make('div', 'agent-memory-row agent-schedule-card');
                row.dataset.scheduleId = s.id;
                const rowHead = make('div', 'agent-schedule-card-head');
                rowHead.appendChild(make('strong', 'agent-schedule-card-title', s.name));
                const badgeState = s.paused ? ['is-paused', 'agent_schedule_is_paused']
                    : s.enabled ? ['is-on', 'agent_schedule_ok']
                        : (s.source === 'chat' ? ['is-draft', 'agent_schedule_draft_badge'] : ['is-off', 'agent_schedule_is_off']);
                const pill = make('span', 'agent-schedule-state-pill ' + badgeState[0],
                    s.enabled ? 'ON' : this._agentT(badgeState[1]));
                rowHead.appendChild(pill);
                row.appendChild(rowHead);
                row.appendChild(make('p', 'agent-memory-text agent-schedule-task', s.prompt));
                const other = s.account !== account;
                const next = s.enabled && !other ? mod.nextFireAfter(s.spec, s.since, Date.now()) : null;
                row.appendChild(make('div', 'agent-memory-meta', [
                    this._agentScheduleWhen(s.spec),
                    s.paused ? this._agentT('agent_schedule_is_paused') : s.enabled ? '' : this._agentT('agent_schedule_is_off'),
                    other ? this._agentT('agent_schedule_other_account') : '',
                    next ? this._agentT('agent_schedule_next', { when: new Date(next).toLocaleString() }) : '',
                    s.scope.mode === 'all' ? this._agentT('agent_schedule_all_devices')
                        : this._agentT('agent_schedule_n_devices', { n: s.scope.deviceIds.length + s.scope.sessionIds.length }),
                    s.approval === 'auto' ? this._agentT('agent_schedule_approval_auto') : '',
                ].filter(Boolean).join(' · ')));
                if (s.last_run) {
                    row.appendChild(make('div', 'agent-memory-meta', this._agentT('agent_schedule_last', {
                        when: new Date(s.last_run.at).toLocaleString(),
                        status: this._agentT(s.last_run.status === 'done' ? 'agent_schedule_ok'
                            : s.last_run.status === 'stopped' ? 'agent_schedule_stopped' : 'agent_schedule_not_ok'),
                    }) + (s.last_run.denied ? ' · ' + this._agentT('agent_schedule_n_denied', { n: s.last_run.denied }) : '')
                        + (s.last_run.error ? ' · ' + s.last_run.error : '')));
                }
                const actions = make('div', 'agent-memory-actions');
                if (!other) {
                    actions.appendChild(button(s.enabled ? 'agent_schedule_turn_off' : 'agent_schedule_turn_on', async () => {
                        if (!s.enabled && s.approval === 'auto' && await confirmAuto() !== true) return;
                        await act(() => mod.saveSchedule(localStorage, { ...s, enabled: !s.enabled }));
                    }, s.enabled ? '' : 'primary'));
                    actions.appendChild(button('agent_schedule_run_now', async () => {
                        if (!this._agentScheduleRoom()) {
                            status.textContent = this._agentT('agent_parallel_limit', { n: this._agentParallelLimit() });
                            return;
                        }
                        if (s.approval === 'auto' && await confirmAuto() !== true) return;
                        await act(() => this._agentRunSchedule(s), 'agent_schedule_started');
                    }));
                }
                if (s.last_run && s.last_run.chat_id) {
                    actions.appendChild(button('agent_schedule_open_run', () => {
                        this.switchAgentView(true);
                        void this._agentSwitchSession(s.last_run.chat_id);
                        this._agentToggleSessionSidebar?.(false);
                    }));
                }
                actions.appendChild(button('agent_memory_edit', () => openForm(s)));
                actions.appendChild(button('agent_memory_delete', () => act(() => mod.removeSchedule(localStorage, s.id), 'agent_memory_deleted')));
                row.appendChild(actions);

                // Grouped execution history under this schedule (keeps Chats tab clean).
                const runs = allSessions
                    .filter((m) => m && m.schedule_id === s.id)
                    .sort((a, b) => (b.created_at || 0) - (a.created_at || 0));
                if (runs.length) {
                    const runsWrap = make('div', 'agent-schedule-runs');
                    const isOpen = expandedRuns.has(s.id);
                    const toggleBtn = make('button', 'agent-schedule-runs-toggle',
                        (isOpen ? '▾ ' : '▸ ') + this._agentT('agent_schedule_runs_toggle', { n: runs.length }));
                    toggleBtn.type = 'button';
                    toggleBtn.setAttribute('aria-expanded', isOpen ? 'true' : 'false');
                    toggleBtn.addEventListener('click', () => {
                        if (expandedRuns.has(s.id)) expandedRuns.delete(s.id);
                        else expandedRuns.add(s.id);
                        draw();
                    });
                    runsWrap.appendChild(toggleBtn);
                    if (isOpen) {
                        const runsList = make('div', 'agent-schedule-runs-list');
                        for (const r of runs) {
                            const itemBtn = make('button', 'agent-schedule-run-item'
                                + (this._agentState && this._agentState.sessionId === r.id ? ' is-active' : ''), '');
                            itemBtn.type = 'button';
                            const rTime = make('span', 'agent-schedule-run-time',
                                this._agentRelativeSessionTime ? this._agentRelativeSessionTime(r.updated_at || r.created_at || 0) : '');
                            const rPreview = make('span', 'agent-schedule-run-preview',
                                String(r.preview || r.title || r.id));
                            itemBtn.append(rTime, rPreview);
                            itemBtn.addEventListener('click', () => {
                                this.switchAgentView(true);
                                void this._agentSwitchSession(r.id);
                                this._agentToggleSessionSidebar?.(false);
                            });
                            runsList.appendChild(itemBtn);
                        }
                        runsWrap.appendChild(runsList);
                    }
                    row.appendChild(runsWrap);
                }
                list.appendChild(row);
            }
        };

        const field = (label, node, id) => {
            const wrap = make('label', 'agent-field agent-behavior-field');
            wrap.appendChild(make('span', '', this._agentT(label)));
            node.id = id;
            wrap.appendChild(node);
            form.appendChild(wrap);
            return node;
        };
        const select = (options, value) => {
            const node = make('select', 'agent-select');
            for (const [v, text] of options) {
                const option = make('option', '', text);
                option.value = v;
                node.appendChild(option);
            }
            node.value = value;
            return node;
        };
        const localStamp = (ms) => {
            const d = new Date(ms);
            return new Date(ms - d.getTimezoneOffset() * 60000).toISOString().slice(0, 16);
        };
        const openForm = (s) => {
            form.textContent = '';
            status.textContent = '';
            const marker = make('span');
            marker.id = 'agentScheduleFormActive';
            marker.hidden = true;
            form.appendChild(marker);
            const spec = s ? s.spec : { kind: 'daily', time: '09:00', days: [1, 2, 3, 4, 5] };
            const name = field('agent_schedule_name', make('input'), 'agentScheduleName');
            name.maxLength = mod.SCHEDULE_LIMITS.name;
            name.value = s ? s.name : '';
            const task = field('agent_schedule_task', make('textarea'), 'agentScheduleTask');
            task.rows = 4;
            task.maxLength = mod.SCHEDULE_LIMITS.prompt;
            task.placeholder = this._agentT('agent_schedule_task_placeholder');
            task.value = s ? s.prompt : '';
            const kind = field('agent_schedule_kind', select(['daily', 'interval', 'once']
                .map((k) => [k, this._agentT('agent_schedule_kind_' + k)]), spec.kind), 'agentScheduleKind');
            const time = field('agent_schedule_time', make('input'), 'agentScheduleTime');
            time.type = 'time';
            time.value = spec.time || '09:00';
            const days = make('div', 'agent-schedule-checks');
            days.setAttribute('role', 'group');
            days.setAttribute('aria-label', this._agentT('agent_schedule_days'));
            const check = (parent, text, value, checked) => {
                const label = make('label');
                const box = make('input');
                box.type = 'checkbox';
                box.value = value;
                box.checked = checked;
                label.appendChild(box);
                label.appendChild(document.createTextNode(' ' + text));
                parent.appendChild(label);
                return box;
            };
            const dayBoxes = [1, 2, 3, 4, 5, 6, 0].map((d) => check(days, this._agentDayName(d), String(d), (spec.days || [1, 2, 3, 4, 5]).includes(d)));
            form.appendChild(days);
            const minutes = field('agent_schedule_minutes', make('input'), 'agentScheduleMinutes');
            minutes.type = 'number';
            minutes.min = String(mod.SCHEDULE_LIMITS.minMinutes);
            minutes.max = String(mod.SCHEDULE_LIMITS.maxMinutes);
            minutes.value = String(spec.minutes || 60);
            const at = field('agent_schedule_at', make('input'), 'agentScheduleAt');
            at.type = 'datetime-local';
            at.value = localStamp(spec.at || Date.now() + 3600000);
            const showKind = () => {
                time.parentNode.hidden = days.hidden = kind.value !== 'daily';
                minutes.parentNode.hidden = kind.value !== 'interval';
                at.parentNode.hidden = kind.value !== 'once';
            };
            kind.addEventListener('change', showKind);
            showKind();
            const models = [];
            for (const p of this._agentProfiles()) {
                const ids = (p.models || []).map((m) => (typeof m === 'string' ? m : m && m.id)).filter(Boolean);
                for (const m of new Set([p.model, ...ids].filter(Boolean))) models.push([JSON.stringify([p.id, m]), (p.name || p.id) + ' / ' + m]);
            }
            const active = this._agentState ? this._agentActiveProfile() : this._agentProfiles()[0];
            const model = field('agent_schedule_model', select(models, JSON.stringify(s ? [s.provider, s.model]
                : [active && active.id, active && active.model])), 'agentScheduleModel');
            const scope = s ? s.scope : { mode: 'scoped', deviceIds: [], sessionIds: [] };
            const devices = make('div', 'agent-schedule-checks');
            devices.setAttribute('role', 'group');
            devices.setAttribute('aria-label', this._agentT('agent_schedule_devices'));
            devices.appendChild(make('span', '', this._agentT('agent_schedule_devices')));
            const allBox = check(devices, this._agentT('agent_schedule_all_devices'), '*', scope.mode === 'all');
            const known = new Map((this.devices || []).map((d) => [d.device_id || d.id, d.name || d.hostname || d.device_id || d.id]));
            for (const id of scope.deviceIds) if (!known.has(id)) known.set(id, id);
            const deviceBoxes = [...known].filter(([id]) => id).map(([id, label]) => check(devices, label, id, scope.deviceIds.includes(id)));
            const syncAll = () => { for (const box of deviceBoxes) box.disabled = allBox.checked; };
            allBox.addEventListener('change', syncAll);
            syncAll();
            form.appendChild(devices);
            const approval = field('agent_schedule_approval', select(['deny', 'auto']
                .map((v) => [v, this._agentT('agent_schedule_approval_' + v)]), s ? s.approval : 'deny'), 'agentScheduleApproval');
            form.appendChild(make('p', 'agent-settings-section-description', this._agentT('agent_schedule_approval_hint')));
            const missed = field('agent_schedule_missed', select(['skip', 'run_once']
                .map((v) => [v, this._agentT('agent_schedule_missed_' + v)]), s ? s.missed : 'skip'), 'agentScheduleMissed');
            const actions = make('div', 'agent-memory-actions');
            const save = button('agent_schedule_save', async () => {
                if (approval.value === 'auto' && await confirmAuto() !== true) return;
                const [provider, modelId] = model.value ? JSON.parse(model.value) : ['', ''];
                const saved = await act(() => {
                    if (!provider) throw new Error(this._agentT('agent_schedule_no_provider'));
                    if (!this._agentScheduleAccount()) throw new Error(this._agentT('agent_schedule_signed_out'));
                    return mod.saveSchedule(localStorage, {
                        ...(s || {}),
                        name: name.value, prompt: task.value,
                        spec: kind.value === 'interval' ? { kind: 'interval', minutes: Number(minutes.value) }
                            : kind.value === 'once' ? { kind: 'once', at: new Date(at.value).getTime() }
                                : { kind: 'daily', time: time.value, days: dayBoxes.filter((b) => b.checked).map((b) => Number(b.value)) },
                        scope: allBox.checked ? { mode: 'all' } : {
                            mode: 'scoped', deviceIds: deviceBoxes.filter((b) => b.checked).map((b) => b.value), sessionIds: scope.sessionIds,
                        },
                        provider, model: modelId, approval: approval.value, missed: missed.value,
                        account: this._agentScheduleAccount(), source: 'user', enabled: true,
                    });
                }, 'agent_schedule_saved');
                if (saved) form.textContent = '';
            }, 'primary');
            save.id = 'agentScheduleSave';
            actions.appendChild(save);
            actions.appendChild(button('agent_cancel', () => { form.textContent = ''; }));
            form.appendChild(actions);
            name.focus();
        };
        draw();
    }

    // --- long-term memory ------------------------------------------------------

    _agentRecallNotes(scope, sharedState) {
        const memory = this._agentMods().memory;
        if (!memory || !memory.memoryEnabled(localStorage)) return null;
        return memory.recallMemory(memory.loadMemory(localStorage), memory.memoryScopeFor({
            scope,
            sessions: this.sessions || [],
            workspace: sharedState && sharedState.workspaceCtx && sharedState.workspaceCtx.workspace,
        }));
    }

    _agentMemoryError(e) {
        const known = ['empty', 'too_long', 'control_chars', 'markup', 'secret', 'full', 'unreadable', 'missing'];
        return known.includes(e && e.code) ? this._agentT('agent_memory_err_' + e.code) : String((e && e.message) || e);
    }

    _agentMemoryScopeLabel(scope) {
        if (scope === 'global') return this._agentT('agent_memory_scope_global');
        const id = scope.slice(scope.indexOf(':') + 1);
        if (scope.startsWith('workspace:')) return this._agentT('agent_memory_scope_workspace');
        const device = (this.devices || []).find((d) => d && (d.device_id || d.id) === id);
        return this._agentT('agent_memory_scope_device', { name: (device && (device.name || device.hostname)) || id });
    }

    _agentRenderMemorySection(el) {
        const memory = this._agentMods().memory;
        if (!memory) return;
        const make = (tag, className, text) => {
            const node = document.createElement(tag);
            if (className) node.className = className;
            if (text) node.textContent = text;
            return node;
        };
        const section = make('section', 'agent-settings-section agent-memory-section');
        section.id = 'agentMemorySection';
        section.appendChild(make('h4', '', this._agentT('agent_memory_title')));
        section.appendChild(make('p', 'agent-settings-section-description', this._agentT('agent_memory_desc')));
        const onLabel = make('label', 'agent-yolo-row');
        const on = make('input');
        on.type = 'checkbox';
        on.id = 'agentMemoryOn';
        on.checked = memory.memoryEnabled(localStorage);
        onLabel.appendChild(on);
        onLabel.appendChild(make('span', '', this._agentT('agent_memory_on')));
        section.appendChild(onLabel);

        const add = make('div', 'agent-memory-add');
        const input = make('input');
        input.type = 'text';
        input.id = 'agentMemoryInput';
        input.maxLength = memory.MEMORY_LIMITS.text;
        input.placeholder = this._agentT('agent_memory_add_placeholder');
        input.setAttribute('aria-label', this._agentT('agent_memory_add_placeholder'));
        const addBtn = make('button', 'modal-btn', this._agentT('agent_memory_add'));
        addBtn.type = 'button';
        addBtn.id = 'agentMemoryAdd';
        add.appendChild(input);
        add.appendChild(addBtn);
        section.appendChild(add);
        const filter = make('select', 'agent-select');
        filter.id = 'agentMemoryFilter';
        filter.setAttribute('aria-label', this._agentT('agent_memory_filter'));
        section.appendChild(filter);
        const list = make('div', 'agent-memory-list');
        section.appendChild(list);
        const status = make('span', 'agent-settings-inline-status');
        status.id = 'agentMemoryStatus';
        status.setAttribute('role', 'status');
        section.appendChild(status);

        const act = async (fn, done) => {
            try {
                await fn();
                status.textContent = done || '';
                draw();
                return true;
            } catch (e) {
                status.textContent = this._agentMemoryError(e);
                return false;
            }
        };
        const button = (label, fn, kind) => {
            const btn = make('button', 'modal-btn' + (kind ? ' ' + kind : ''), this._agentT(label));
            btn.type = 'button';
            btn.addEventListener('click', fn);
            return btn;
        };
        const edit = (row, entry) => {
            row.textContent = '';
            const area = make('textarea');
            area.rows = 3;
            area.maxLength = memory.MEMORY_LIMITS.text;
            area.value = entry.text;
            area.setAttribute('aria-label', this._agentT('agent_memory_edit'));
            row.appendChild(area);
            const actions = make('div', 'agent-memory-actions');
            actions.appendChild(button('agent_memory_save', () => act(() => memory.updateMemory(localStorage, entry.id, { text: area.value }))));
            actions.appendChild(button('agent_cancel', () => draw()));
            row.appendChild(actions);
            area.focus();
        };
        const draw = () => {
            list.textContent = '';
            let entries;
            try { entries = memory.loadMemory(localStorage); } catch (e) {
                filter.hidden = true;
                list.appendChild(make('p', 'agent-settings-section-description', this._agentMemoryError(e)));
                return;
            }
            const scopes = [...new Set(entries.map((e) => e.scope))].sort();
            const chosen = scopes.includes(filter.value) ? filter.value : '';
            filter.textContent = '';
            for (const scope of ['', ...scopes]) {
                const option = make('option', '', scope ? this._agentMemoryScopeLabel(scope) : this._agentT('agent_memory_all'));
                option.value = scope;
                filter.appendChild(option);
            }
            filter.value = chosen;
            filter.hidden = scopes.length < 2;
            const shown = entries.filter((e) => !chosen || e.scope === chosen)
                .sort((a, b) => (Number(a.status === 'active') - Number(b.status === 'active'))
                    || (Number(b.pinned) - Number(a.pinned)) || (b.updated_at - a.updated_at));
            if (!shown.length) list.appendChild(make('p', 'agent-settings-section-description', this._agentT('agent_memory_empty')));
            for (const entry of shown) {
                const proposed = entry.status !== 'active';
                const row = make('div', 'agent-memory-row' + (proposed ? ' is-proposed' : ''));
                row.dataset.memoryId = entry.id;
                row.appendChild(make('p', 'agent-memory-text', entry.text));
                row.appendChild(make('span', 'agent-memory-meta', [
                    proposed ? this._agentT('agent_memory_proposed') : '',
                    entry.pinned ? this._agentT('agent_memory_pinned') : '',
                    this._agentMemoryScopeLabel(entry.scope),
                    entry.updated_at ? new Date(entry.updated_at).toLocaleDateString() : '',
                ].filter(Boolean).join(' · ')));
                const actions = make('div', 'agent-memory-actions');
                if (proposed) {
                    actions.appendChild(button('agent_memory_approve', () => act(() => memory.updateMemory(localStorage, entry.id, { status: 'active' })), 'primary'));
                } else {
                    actions.appendChild(button(entry.pinned ? 'agent_memory_unpin' : 'agent_memory_pin',
                        () => act(() => memory.updateMemory(localStorage, entry.id, { pinned: !entry.pinned }))));
                }
                actions.appendChild(button('agent_memory_edit', () => edit(row, entry)));
                actions.appendChild(button(proposed ? 'agent_memory_discard' : 'agent_memory_delete',
                    () => act(() => memory.removeMemory(localStorage, entry.id), this._agentT('agent_memory_deleted'))));
                row.appendChild(actions);
                list.appendChild(row);
            }
        };
        filter.addEventListener('change', draw);
        on.addEventListener('change', () => {
            try {
                if (on.checked) localStorage.removeItem('omt_agent_memory_off');
                else localStorage.setItem('omt_agent_memory_off', '1');
                status.textContent = this._agentT('agent_behavior_saved');
            } catch (e) { status.textContent = this._agentT('agent_storage_error'); }
        });
        const submit = async () => {
            if (await act(() => memory.addMemory(localStorage, { text: input.value, status: 'active', source: 'user' }),
                this._agentT('agent_behavior_saved'))) input.value = '';
        };
        addBtn.addEventListener('click', submit);
        input.addEventListener('keydown', (event) => {
            if (event.key === 'Enter' && !event.isComposing) { event.preventDefault(); void submit(); }
        });
        draw();
        el.appendChild(section);
    }

    _agentRenderBehaviorSection(el) {
        const section = document.createElement('section');
        section.className = 'agent-settings-section agent-behavior-section';
        const title = document.createElement('h4');
        title.textContent = this._agentT('agent_behavior_title');
        section.appendChild(title);
        const description = document.createElement('p');
        description.className = 'agent-settings-section-description';
        description.textContent = this._agentT('agent_behavior_desc');
        section.appendChild(description);
        const behavior = this._agentBehavior();
        const core = this._agentMods().core || {};

        const makeGlobalLimitRow = ({
            id, labelKey, hintText, value, placeholder, step = '1',
            isUnlimited, onToggleUnlimited,
        }) => {
            const field = document.createElement('div');
            field.className = 'agent-field agent-behavior-field';
            const lbl = document.createElement('label');
            lbl.setAttribute('for', id);
            lbl.textContent = this._agentT(labelKey);
            field.appendChild(lbl);
            const row = document.createElement('div');
            row.className = 'agent-behavior-limit-row';
            const inp = document.createElement('input');
            inp.type = 'number';
            inp.id = id;
            inp.min = '0';
            inp.step = step;
            inp.placeholder = String(placeholder);
            inp.value = value;
            const unlimBtn = document.createElement('button');
            unlimBtn.type = 'button';
            unlimBtn.className = 'agent-limit-unlimited-btn';
            unlimBtn.textContent = this._agentT('agent_chat_limits_unlimited');
            const syncUnlim = (active) => {
                unlimBtn.classList.toggle('is-active', active);
                unlimBtn.setAttribute('aria-pressed', active ? 'true' : 'false');
                inp.disabled = active;
            };
            syncUnlim(isUnlimited);
            unlimBtn.addEventListener('click', () => {
                const nextActive = !unlimBtn.classList.contains('is-active');
                onToggleUnlimited(nextActive, inp, syncUnlim);
            });
            row.append(inp, unlimBtn);
            field.appendChild(row);
            section.appendChild(field);
            const hint = document.createElement('p');
            hint.className = 'agent-settings-section-description';
            hint.textContent = hintText;
            section.appendChild(hint);
            return { inp, syncUnlim };
        };

        let triggerBehaviorSave = () => {};
        let lastGlobalSteps = behavior.maxIterations !== null && behavior.maxIterations > 0
            ? String(behavior.maxIterations) : '';
        const stepsCtrl = makeGlobalLimitRow({
            id: 'agentMaxSteps',
            labelKey: 'agent_behavior_steps',
            hintText: this._agentT('agent_behavior_steps_hint', { n: core.MAX_ITERATIONS || 200 }),
            value: behavior.maxIterations !== null ? String(behavior.maxIterations) : '',
            placeholder: String(core.MAX_ITERATIONS || 200),
            isUnlimited: behavior.maxIterations === 0,
            onToggleUnlimited: (active, inp, sync) => {
                if (active) {
                    if (inp.value && Number(inp.value) > 0) lastGlobalSteps = inp.value;
                    inp.value = '0';
                } else {
                    inp.value = lastGlobalSteps || '';
                }
                sync(active);
                if (!active) { try { inp.focus(); } catch (_) { /* noop */ } }
                triggerBehaviorSave();
            },
        });
        const steps = stepsCtrl.inp;

        let lastGlobalDur = behavior.maxDurationMin > 0 ? String(behavior.maxDurationMin) : '';
        const durCtrl = makeGlobalLimitRow({
            id: 'agentMaxDurationMin',
            labelKey: 'agent_behavior_duration',
            hintText: this._agentT('agent_behavior_duration_hint'),
            value: behavior.maxDurationMin ? String(behavior.maxDurationMin) : '',
            placeholder: '60',
            isUnlimited: !behavior.maxDurationMin,
            onToggleUnlimited: (active, inp, sync) => {
                if (active) {
                    if (inp.value && Number(inp.value) > 0) lastGlobalDur = inp.value;
                    inp.value = '';
                } else {
                    inp.value = lastGlobalDur || '60';
                }
                sync(active);
                if (!active) { try { inp.focus(); } catch (_) { /* noop */ } }
                triggerBehaviorSave();
            },
        });
        const durationInput = durCtrl.inp;

        let lastGlobalTok = behavior.maxRunTokensK > 0 ? String(behavior.maxRunTokensK) : '';
        const tokCtrl = makeGlobalLimitRow({
            id: 'agentMaxRunTokensK',
            labelKey: 'agent_behavior_tokens',
            hintText: this._agentT('agent_behavior_tokens_hint'),
            value: behavior.maxRunTokensK ? String(behavior.maxRunTokensK) : '',
            placeholder: '500',
            step: '10',
            isUnlimited: !behavior.maxRunTokensK,
            onToggleUnlimited: (active, inp, sync) => {
                if (active) {
                    if (inp.value && Number(inp.value) > 0) lastGlobalTok = inp.value;
                    inp.value = '';
                } else {
                    inp.value = lastGlobalTok || '500';
                }
                sync(active);
                if (!active) { try { inp.focus(); } catch (_) { /* noop */ } }
                triggerBehaviorSave();
            },
        });
        const tokensInput = tokCtrl.inp;

        const clockField = document.createElement('label');
        clockField.className = 'agent-enable-toggle agent-behavior-field';
        const clockToggle = document.createElement('input');
        clockToggle.type = 'checkbox';
        clockToggle.id = 'agentInjectClock';
        clockToggle.checked = behavior.injectClock !== false;
        const clockCopy = document.createElement('span');
        clockCopy.textContent = this._agentT('agent_behavior_clock');
        clockField.append(clockToggle, clockCopy);
        section.appendChild(clockField);
        const clockHint = document.createElement('p');
        clockHint.className = 'agent-settings-section-description';
        clockHint.textContent = this._agentT('agent_behavior_clock_hint');
        section.appendChild(clockHint);

        const parallelField = document.createElement('label');
        parallelField.className = 'agent-field agent-behavior-field';
        const parallelLabel = document.createElement('span');
        parallelLabel.textContent = this._agentT('agent_behavior_parallel');
        parallelField.appendChild(parallelLabel);
        const parallel = document.createElement('input');
        parallel.type = 'number';
        parallel.id = 'agentMaxParallel';
        parallel.min = '1';
        parallel.max = '6';
        parallel.step = '1';
        parallel.value = String(this._agentParallelLimit());
        parallelField.appendChild(parallel);
        section.appendChild(parallelField);
        parallel.addEventListener('change', () => {
            const n = Math.min(6, Math.max(1, Math.floor(Number(parallel.value)) || 3));
            parallel.value = String(n);
            let ok = true;
            try { localStorage.setItem('omt_agent_max_parallel', String(n)); } catch (e) { ok = false; }
            status.textContent = this._agentT(ok ? 'agent_behavior_saved' : 'agent_storage_error');
        });

        const placeField = document.createElement('label');
        placeField.className = 'agent-field agent-behavior-field';
        const placeLabel = document.createElement('span');
        placeLabel.textContent = this._agentT('agent_placement');
        placeField.appendChild(placeLabel);
        const place = document.createElement('select');
        place.id = 'agentPlacementSelect';
        place.className = 'omt-dd agent-select';
        for (const name of ['dock', 'page', 'window']) {
            if (name === 'window' && !this._agentPlacementAllowed(name)) continue;
            const option = document.createElement('option');
            option.value = name;
            option.textContent = this._agentT('agent_place_' + name);
            place.appendChild(option);
        }
        place.value = this._agentPlacement();
        placeField.appendChild(place);
        if (!this.isMobile) {
            section.appendChild(placeField);
            window.__omtDropdowns?.mountOmtDropdownsIn?.(placeField);
        }
        place.addEventListener('change', () => {
            const ok = this._agentStorePlacement(place.value);
            status.textContent = this._agentT(ok ? 'agent_place_saved' : 'agent_storage_error');
        });

        const instrField = document.createElement('label');
        instrField.className = 'agent-field agent-behavior-field';
        const instrLabel = document.createElement('span');
        instrLabel.textContent = this._agentT('agent_behavior_instructions');
        instrField.appendChild(instrLabel);
        const instructions = document.createElement('textarea');
        instructions.id = 'agentInstructions';
        instructions.rows = 4;
        instructions.maxLength = 4000;
        instructions.placeholder = this._agentT('agent_behavior_instructions_placeholder');
        instructions.value = behavior.instructions;
        instrField.appendChild(instructions);
        section.appendChild(instrField);

        const status = document.createElement('span');
        status.id = 'agentBehaviorStatus';
        status.className = 'agent-settings-inline-status';
        status.setAttribute('role', 'status');
        section.appendChild(status);
        // Applied when a field is left — like the switches above, these are
        // not part of the provider form's unsaved draft.
        const save = () => {
            const parsedSteps = this._agentParseOptionalNonNegInt(steps.value);
            const parsedDur = this._agentParseOptionalNonNegInt(durationInput.value);
            const parsedTok = this._agentParseOptionalNonNegInt(tokensInput.value);
            stepsCtrl.syncUnlim(parsedSteps === 0);
            durCtrl.syncUnlim(!parsedDur);
            tokCtrl.syncUnlim(!parsedTok);
            const ok = this._agentSaveBehavior({
                steps: steps.value,
                durationMin: durationInput.value,
                tokensK: tokensInput.value,
                injectClock: clockToggle.checked,
                instructions: instructions.value,
            });
            status.textContent = this._agentT(ok ? 'agent_behavior_saved' : 'agent_storage_error');
        };
        triggerBehaviorSave = save;
        steps.addEventListener('change', save);
        durationInput.addEventListener('change', save);
        tokensInput.addEventListener('change', save);
        clockToggle.addEventListener('change', save);
        instructions.addEventListener('change', save);
        el.appendChild(section);
    }

    // --- export ------------------------------------------------------------------------

    // The whole stored conversation as Markdown — including what a
    // compaction has since replaced with a summary in the model's context.
    _agentTranscriptMarkdown(meta, events) {
        const lines = ['# ' + this._agentCurrentTitle(meta), ''];
        const fence = (text) => {
            const body = String(text == null ? '' : text);
            const ticks = '`'.repeat(Math.max(3, ((body.match(/`+/g) || []).reduce((m, s) => Math.max(m, s.length), 0)) + 1));
            return ticks + '\n' + body + '\n' + ticks;
        };
        const withdrawn = new Set((events || []).filter((ev) => ev && ev.kind === 'withdrawn')
            .flatMap((ev) => (ev.payload && ev.payload.seqs) || []));
        for (const ev of events || []) {
            if (!ev || ev.kind !== 'message' || !ev.payload || withdrawn.has(ev.seq)) continue;
            const role = ev.payload.role;
            for (const block of ev.payload.blocks || []) {
                if (!block) continue;
                if (block.type === 'text' && block.text) {
                    const fileName = role === 'user' ? this._agentAttachedFileName(block.text) : null;
                    if (fileName !== null) {
                        lines.push('*' + this._agentT('agent_export_attached', { name: fileName }) + '*', '');
                    } else if (role === 'user' && this._agentSystemStripKind(block.text)) {
                        lines.push('> ' + block.text.split('\n')[0].slice(0, 200), '');
                    } else {
                        lines.push('## ' + (role === 'user' ? this._agentT('agent_export_you') : 'Osan')
                            + (ev.ts ? ' · ' + this._agentFmtTs(ev.ts) : ''), '', block.text, '');
                    }
                } else if (block.type === 'image') {
                    lines.push('*' + this._agentT('agent_export_attached', { name: String(block.name || 'image') }) + '*', '');
                } else if (block.type === 'tool_use') {
                    lines.push('**' + String(block.name) + '**', '', fence(JSON.stringify(block.input || {}, null, 2)), '');
                } else if (block.type === 'tool_result') {
                    const content = typeof block.content === 'string' ? block.content : JSON.stringify(block.content);
                    lines.push(fence(content.length > 4000 ? content.slice(0, 4000) + '\n…' : content), '');
                }
            }
        }
        return lines.join('\n');
    }

    // --- event-driven session watchers (zero-polling triggers) ------------------

    _agentWatcherMap() {
        if (!this._agentWatchers) this._agentWatchers = new Map();
        return this._agentWatchers;
    }

    _agentRebuildWatchedSessionIndex() {
        const set = new Set();
        for (const w of this._agentWatcherMap().values()) {
            if (w && w.sessionId) set.add(w.sessionId);
        }
        this._agentWatchedSessions = set;
    }

    _agentStripAnsi(raw) {
        const s = typeof raw === 'string' ? raw
            : (raw instanceof Uint8Array ? new TextDecoder().decode(raw) : String(raw || ''));
        return s.replace(/\x1b\[[0-?]*[ -/]*[@-~]/g, '').replace(/\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)/g, '');
    }

    _agentWatcherSessionSnapshot(watcher) {
        const sid = watcher.sessionId;
        const entry = this.terminals && this.terminals[sid];
        const sess = (Array.isArray(this.sessions) ? this.sessions : []).find((s) => s && s.id === sid);
        const pageRec = this._pageSessionsById && this._pageSessionsById.get(sid);
        const currentState = (pageRec && pageRec.page_state)
            || (entry && entry.acpView && entry.acpView.agentState)
            || (sess && sess.agent_state)
            || (entry && entry.ended ? 'exited' : (sess && sess.status) || watcher.lastState || 'unknown');
        const acpView = entry && entry.acpView;
        const lastAssistant = acpView && acpView.transcript && Array.isArray(acpView.transcript.items)
            ? acpView.transcript.items.slice().reverse().find((it) => it && it.kind === 'assistant' && it.text)
            : null;
        const snap = { current_state: currentState };
        if (pageRec) {
            if (pageRec.url) snap.url = pageRec.url;
            if (pageRec.last_title) snap.last_title = pageRec.last_title;
            if (typeof pageRec.last_quiet_ms === 'number' && pageRec.last_quiet_ms > 0) {
                snap.quiet_ms = pageRec.last_quiet_ms;
            }
            if (pageRec.last_reply) snap.last_reply_snippet = String(pageRec.last_reply).slice(-1200);
        }
        if (lastAssistant) snap.last_reply_snippet = String(lastAssistant.text).slice(-1200);
        if (watcher.recentTail) snap.tail = watcher.recentTail.slice(-1200);
        return snap;
    }

    _agentArmWatcherCheckin(watcher) {
        if (!watcher) return;
        if (watcher.checkinTimer) {
            clearTimeout(watcher.checkinTimer);
            watcher.checkinTimer = null;
        }
        if (!watcher.checkIntervalMs || !this._agentWatcherMap().has(watcher.id)) {
            watcher.nextCheckinAt = 0;
            return;
        }
        const now = Date.now();
        const remaining = watcher.expiresAt - now;
        if (remaining <= 0) {
            watcher.nextCheckinAt = 0;
            return;
        }
        watcher.nextCheckinAt = now + watcher.checkIntervalMs;
        watcher.checkinTimer = setTimeout(() => {
            watcher.checkinTimer = null;
            if (!this._agentWatcherMap().has(watcher.id)) return;
            watcher.checkinCount = (watcher.checkinCount || 0) + 1;
            const firedAt = Date.now();
            const snap = this._agentWatcherSessionSnapshot(watcher);
            this._agentArmWatcherCheckin(watcher);
            this._agentTriggerWatcher(watcher, 'watch_checkin', {
                checkin_count: watcher.checkinCount,
                check_interval_ms: watcher.checkIntervalMs,
                elapsed_ms: Math.max(0, firedAt - watcher.createdAt),
                remaining_ms: Math.max(0, watcher.expiresAt - firedAt),
                ...snap,
            }, { keepAlive: true });
        }, watcher.checkIntervalMs);
    }

    _agentRegisterWatcher({
        chatId, sessionId, events, pattern = '', idleMs, timeoutMs, checkIntervalMs, once = true, note = '',
    } = {}) {
        const sid = String(sessionId || '').trim();
        const cid = String(chatId || (this._agentState && this._agentState.sessionId) || '').trim();
        if (!sid) throw new Error('watch_subscribe: session_id is required');
        if (!cid) throw new Error('watch_subscribe: active Osan conversation is required');
        const allowedEvents = new Set([
            'acp_turn_done', 'acp_permission_needed', 'acp_error',
            'pty_pattern', 'pty_idle', 'session_ended',
            'page_intervention', 'page_dom_idle', 'page_navigation',
            'page_error', 'page_script_event', 'page_yolo_approved', 'page_turn_done', 'page_download', 'page_stalled',
        ]);
        const evList = Array.from(new Set((Array.isArray(events) ? events : []).filter((e) => allowedEvents.has(e))));
        if (!evList.length) throw new Error('watch_subscribe: no valid events requested');
        let compiledPattern = null;
        const patternRaw = String(pattern || '').trim();
        if (evList.includes('pty_pattern')) {
            if (!patternRaw) throw new Error('watch_subscribe: pattern is required for pty_pattern');
            if (patternRaw.length > 256) throw new Error('watch_subscribe: pattern too long (max 256 chars)');
            try {
                compiledPattern = new RegExp(patternRaw, 'm');
            } catch (_) {
                // Fall back to literal substring match if regex syntax is invalid.
                compiledPattern = { test: (txt) => txt.includes(patternRaw) };
            }
        }
        const safeIdleMs = Math.max(500, Math.min(300000, Number(idleMs) || 5000));
        const safeTimeoutMs = Math.max(5000, Math.min(86400000, Number(timeoutMs) || 1800000));
        const entry = this.terminals && this.terminals[sid];
        const sess = (Array.isArray(this.sessions) ? this.sessions : []).find((s) => s && s.id === sid);
        const isPage = !!((sess && sess.session_kind === 'page') || (this._isPageSession && this._isPageSession(sid)));
        const hasExplicitCheck = checkIntervalMs !== undefined && checkIntervalMs !== null && checkIntervalMs !== '';
        const rawCheckMs = hasExplicitCheck ? Number(checkIntervalMs) : NaN;
        let safeCheckIntervalMs = Number.isFinite(rawCheckMs) && rawCheckMs > 0
            ? Math.max(30000, Math.min(86400000, Math.floor(rawCheckMs)))
            : 0;
        // For long-running Page Session watches (>=10m) where the caller omitted
        // check_interval_ms (e.g. after a reload recovery), enable a sensible
        // watchdog check-in so stalled cloud tasks don't silently burn the whole timeout.
        if (!hasExplicitCheck && isPage && safeTimeoutMs >= 600000) {
            safeCheckIntervalMs = Math.max(60000, Math.min(600000, Math.floor(safeTimeoutMs / 3)));
        }
        const pageRec = this._pageSessionsById && this._pageSessionsById.get(sid);
        const currentState = (pageRec && pageRec.page_state)
            || (entry && entry.acpView && entry.acpView.agentState)
            || (sess && sess.agent_state)
            || (entry && entry.ended ? 'exited' : (sess && sess.status) || 'unknown');
        const id = 'watch-' + Date.now().toString(36) + '-' + Math.random().toString(36).slice(2, 7);
        const now = Date.now();
        const watcher = {
            id,
            chatId: cid,
            sessionId: sid,
            events: new Set(evList),
            pattern: compiledPattern,
            patternRaw,
            idleMs: safeIdleMs,
            timeoutMs: safeTimeoutMs,
            checkIntervalMs: safeCheckIntervalMs,
            checkinCount: 0,
            nextCheckinAt: 0,
            once: once !== false,
            note: String(note || '').trim().slice(0, 400),
            createdAt: now,
            expiresAt: now + safeTimeoutMs,
            lastState: currentState,
            recentTail: '',
            idleTimer: null,
            checkinTimer: null,
            expireTimer: null,
        };
        this._agentWatcherMap().set(id, watcher);
        watcher.expireTimer = setTimeout(() => {
            watcher.expireTimer = null;
            if (!this._agentWatcherMap().has(watcher.id)) return;
            const snap = this._agentWatcherSessionSnapshot(watcher);
            this._agentTriggerWatcher(watcher, 'watch_timeout', {
                elapsed_ms: Math.max(0, Date.now() - watcher.createdAt),
                timeout_ms: safeTimeoutMs,
                checkin_count: watcher.checkinCount,
                ...snap,
            }, { forceRemove: true });
        }, safeTimeoutMs);
        if (safeCheckIntervalMs > 0) {
            this._agentArmWatcherCheckin(watcher);
        }
        if (watcher.events.has('pty_idle')) {
            watcher.idleTimer = setTimeout(() => {
                watcher.idleTimer = null;
                this._agentTriggerWatcher(watcher, 'pty_idle', {
                    idle_ms: watcher.idleMs,
                    tail: watcher.recentTail.slice(-1200),
                });
            }, watcher.idleMs);
        }
        this._agentRebuildWatchedSessionIndex();
        this._agentRenderWatchBadge();
        this._agentRenderSessionList();
        this._agentSaveRecoverySnapshot();
        const res = {
            watch_id: id,
            session_id: sid,
            session_kind: (sess && sess.session_kind === 'page') || (this._isPageSession && this._isPageSession(sid))
                ? 'page'
                : ((entry && entry.isAcp) || (sess && sess.session_kind === 'acp') ? 'acp' : 'terminal'),
            current_state: currentState,
            events: evList,
            once: watcher.once,
            timeout_ms: safeTimeoutMs,
            active_watches: this._agentListWatchers(cid).length,
        };
        if (safeCheckIntervalMs > 0) res.check_interval_ms = safeCheckIntervalMs;
        return res;
    }

    _agentUnregisterWatcher(watchId, chatId = null) {
        const map = this._agentWatcherMap();
        const w = map.get(watchId);
        if (!w) return false;
        if (chatId && w.chatId !== chatId) return false;
        if (w.idleTimer) { clearTimeout(w.idleTimer); w.idleTimer = null; }
        if (w.checkinTimer) { clearTimeout(w.checkinTimer); w.checkinTimer = null; }
        if (w.expireTimer) { clearTimeout(w.expireTimer); w.expireTimer = null; }
        map.delete(watchId);
        this._agentRebuildWatchedSessionIndex();
        this._agentRenderWatchBadge();
        this._agentRenderSessionList();
        this._agentSaveRecoverySnapshot();
        return true;
    }

    _agentClearWatchersForChat(chatId) {
        if (!chatId) return 0;
        let removed = 0;
        for (const w of Array.from(this._agentWatcherMap().values())) {
            if (w.chatId === chatId) {
                if (this._agentUnregisterWatcher(w.id)) removed += 1;
            }
        }
        return removed;
    }

    _agentListWatchers(chatId = null) {
        const cid = chatId || (this._agentState && this._agentState.sessionId) || '';
        const now = Date.now();
        const out = [];
        for (const w of this._agentWatcherMap().values()) {
            if (cid && w.chatId !== cid) continue;
            const meta = this._agentResolveTargetMeta('', w.sessionId);
            const item = {
                watch_id: w.id,
                session_id: w.sessionId,
                session_name: meta.sessionName || w.sessionId,
                device_name: meta.deviceName || '',
                events: Array.from(w.events),
                pattern: w.patternRaw || undefined,
                once: w.once,
                note: w.note || undefined,
                expires_in_ms: Math.max(0, w.expiresAt - now),
            };
            if (w.checkIntervalMs > 0) {
                item.check_interval_ms = w.checkIntervalMs;
                if (w.nextCheckinAt > 0) {
                    item.next_checkin_in_ms = Math.max(0, w.nextCheckinAt - now);
                }
            }
            out.push(item);
        }
        return out;
    }

    _agentNotifySessionEvent(kind, sessionId, payload = {}) {
        const watchers = Array.from(this._agentWatcherMap().values())
            .filter((w) => w && w.sessionId === sessionId);
        if (!watchers.length) return;
        const ACP_BUSY = new Set(['thinking', 'running_tool', 'awaiting_permission', 'resuming', 'starting']);
        for (const w of watchers) {
            if (!this._agentWatcherMap().has(w.id)) continue;
            if (kind === 'acp_state') {
                const nextState = String(payload.state || '');
                const prevState = String(w.lastState || '');
                w.lastState = nextState;
                if (!nextState || nextState === prevState) continue;
                const acpView = this.terminals && this.terminals[sessionId] && this.terminals[sessionId].acpView;
                const lastAssistant = acpView && acpView.transcript && Array.isArray(acpView.transcript.items)
                    ? acpView.transcript.items.slice().reverse().find((it) => it && it.kind === 'assistant' && it.text)
                    : null;
                const snippet = lastAssistant ? String(lastAssistant.text).slice(-1200) : '';
                if (nextState === 'idle' && ACP_BUSY.has(prevState) && w.events.has('acp_turn_done')) {
                    this._agentTriggerWatcher(w, 'acp_turn_done', {
                        previous_state: prevState, state: nextState, last_reply_snippet: snippet,
                    });
                } else if (nextState === 'awaiting_permission' && w.events.has('acp_permission_needed')) {
                    this._agentTriggerWatcher(w, 'acp_permission_needed', {
                        previous_state: prevState, state: nextState,
                    });
                } else if (nextState === 'error' && w.events.has('acp_error')) {
                    this._agentTriggerWatcher(w, 'acp_error', {
                        previous_state: prevState, state: nextState,
                    });
                } else if (nextState === 'exited' && w.events.has('session_ended')) {
                    this._agentTriggerWatcher(w, 'session_ended', {
                        previous_state: prevState, state: nextState, exit_code: payload.exitCode ?? null,
                    });
                }
            } else if (kind === 'pty_output') {
                const clean = this._agentStripAnsi(payload.chunk);
                if (clean) {
                    w.recentTail = (w.recentTail + clean).slice(-4096);
                }
                if (w.events.has('pty_idle')) {
                    if (w.idleTimer) clearTimeout(w.idleTimer);
                    w.idleTimer = setTimeout(() => {
                        w.idleTimer = null;
                        this._agentTriggerWatcher(w, 'pty_idle', {
                            idle_ms: w.idleMs,
                            tail: w.recentTail.slice(-1200),
                        });
                    }, w.idleMs);
                }
                if (w.events.has('pty_pattern') && w.pattern && clean && w.pattern.test(w.recentTail)) {
                    const tail = w.recentTail.slice(-1200);
                    w.recentTail = '';
                    this._agentTriggerWatcher(w, 'pty_pattern', { pattern: w.patternRaw, tail });
                }
            } else if (kind === 'session_ended' && w.events.has('session_ended')) {
                this._agentTriggerWatcher(w, 'session_ended', {
                    status: payload.status || 'exited',
                    exit_code: payload.exitCode ?? null,
                    reason: payload.reason || '',
                });
            }
        }
    }

    _agentNotifyPageEvent(pageId, kind, payload = {}) {
        if (!pageId) return;
        const watchers = Array.from(this._agentWatcherMap().values())
            .filter((w) => w && w.sessionId === pageId);
        if (!watchers.length) return;
        const ts = (payload && payload.timestamp) || new Date().toISOString();
        for (const w of watchers) {
            if (!this._agentWatcherMap().has(w.id)) continue;
            if (kind === 'approval_needed' && w.events.has('page_intervention')) {
                this._agentTriggerWatcher(w, 'page_intervention', {
                    ...payload,
                    timestamp: ts,
                });
            } else if (kind === 'dom_idle' && w.events.has('page_dom_idle')) {
                this._agentTriggerWatcher(w, 'page_dom_idle', {
                    ...payload,
                    timestamp: ts,
                });
            } else if (kind === 'turn_done') {
                if (w.events.has('page_turn_done')) {
                    this._agentTriggerWatcher(w, 'page_turn_done', { ...payload, timestamp: ts });
                } else if (w.events.has('page_dom_idle')) {
                    this._agentTriggerWatcher(w, 'page_dom_idle', { ...payload, timestamp: ts });
                }
            } else if (kind === 'navigated' && w.events.has('page_navigation')) {
                this._agentTriggerWatcher(w, 'page_navigation', {
                    url: payload.url || '',
                    title: payload.title || '',
                    host: payload.host || '',
                    timestamp: ts,
                });
            } else if (kind === 'page_error' && w.events.has('page_error')) {
                this._agentTriggerWatcher(w, 'page_error', {
                    ...payload,
                    timestamp: ts,
                });
            } else if (kind === 'script_event' && w.events.has('page_script_event')) {
                this._agentTriggerWatcher(w, 'page_script_event', {
                    event_name: payload.event_name || '',
                    data: payload.data ?? null,
                    url: payload.url || '',
                    title: payload.title || '',
                    timestamp: ts,
                });
            } else if (kind === 'yolo_approved' && w.events.has('page_yolo_approved')) {
                this._agentTriggerWatcher(w, 'page_yolo_approved', {
                    ...payload,
                    timestamp: ts,
                });
            } else if (kind === 'download_finished' && w.events.has('page_download')) {
                this._agentTriggerWatcher(w, 'page_download', {
                    ...payload,
                    timestamp: ts,
                });
            } else if (kind === 'stalled' && w.events.has('page_stalled')) {
                this._agentTriggerWatcher(w, 'page_stalled', {
                    ...payload,
                    timestamp: ts,
                });
            }
        }
    }

    _agentIsSessionAuthorizedForChat(chatId, sessionId, overrideScope = null) {
        if (!chatId || !sessionId) return false;
        const toolsMod = this._agentMods && this._agentMods().tools;
        const checkFn = toolsMod && typeof toolsMod.isSessionInScope === 'function' ? toolsMod.isSessionInScope : null;
        if (!checkFn) return true;
        const run = this._agentRunMap && this._agentRunMap().get(chatId);
        const state = this._agentState;
        const scope = overrideScope
            || (run && run.harness && run.harness.scope)
            || (run && run.meta && run.meta.scope)
            || (state && state.sessionId === chatId && ((state.harness && state.harness.scope) || (state.sessionMeta && state.sessionMeta.scope)))
            || (state && Array.isArray(state.sessions) && (state.sessions.find((m) => m && m.id === chatId) || {}).scope)
            || null;
        if (!scope) return true;
        const rec = (this.sessions || []).find((s) => s && (s.id === sessionId || s.session_id === sessionId));
        const did = (rec && rec.device_id) || (sessionId.includes('~') ? sessionId.split('~')[0] : '');
        const created = run && run.harness && run.harness.state ? run.harness.state.createdSessions : null;
        return checkFn(scope, sessionId, did, created, this);
    }

    _agentPruneRevokedWatchers(chatId, nextScope) {
        if (!chatId || !nextScope || !this._agentWatchers) return;
        for (const w of Array.from(this._agentWatcherMap().values())) {
            if (w.chatId !== chatId) continue;
            if (!this._agentIsSessionAuthorizedForChat(chatId, w.sessionId, nextScope)) {
                this._agentUnregisterWatcher(w.id);
            }
        }
    }

    _agentNeutralizeUntrustedTag(text) {
        return String(text ?? '').replace(/<\/tool_output\b/gi, '<\\/tool_output');
    }

    _agentTriggerWatcher(watcher, eventKind, detail = {}, { keepAlive = false, forceRemove = false } = {}) {
        if (!watcher || !this._agentWatcherMap().has(watcher.id)) return false;
        const chatId = watcher.chatId;
        const sessionId = watcher.sessionId;
        if (!this._agentIsSessionAuthorizedForChat(chatId, sessionId)) {
            this._agentUnregisterWatcher(watcher.id);
            return false;
        }
        const note = watcher.note;
        if (forceRemove || (watcher.once && !keepAlive)) {
            this._agentUnregisterWatcher(watcher.id);
        } else if (!keepAlive && watcher.checkIntervalMs > 0) {
            // Reset periodic watchdog after a real event on a persistent watcher.
            this._agentArmWatcherCheckin(watcher);
        }
        const meta = this._agentResolveTargetMeta('', sessionId);
        const safePayload = {
            session_id: sessionId,
            ...(meta.sessionName ? { session_name: meta.sessionName } : {}),
            ...(meta.deviceName ? { device_name: meta.deviceName } : {}),
            ...(detail && typeof detail === 'object' ? detail : {}),
        };
        const payloadJson = this._agentNeutralizeUntrustedTag(JSON.stringify(safePayload, null, 2));
        const lines = [];
        if (eventKind === 'watch_checkin') {
            const count = detail && detail.checkin_count ? ` #${detail.checkin_count}` : '';
            lines.push(`[event: watch_checkin] Periodic watchdog check-in${count} for watched session "${sessionId}" (watcher remains active).`);
        } else if (eventKind === 'watch_timeout') {
            lines.push(`[event: watch_timeout] Watcher for session "${sessionId}" timed out before target events fired (watcher removed).`);
        } else {
            lines.push(`[event: ${eventKind}] Watched session "${sessionId}" triggered "${eventKind}".`);
        }
        if (note) lines.push(`Context note: ${this._agentNeutralizeUntrustedTag(note)}`);
        lines.push('<tool_output source="event" untrusted="true">');
        lines.push(payloadJson);
        lines.push('</tool_output>');
        if (eventKind === 'watch_checkin') {
            lines.push('Inspect the session (acp_session_read / terminal_read) if needed: if it is stuck, errored, or waiting on an unhandled prompt, nudge or recover; if progress looks healthy, report briefly and end your turn to keep waiting.');
        } else if (eventKind === 'watch_timeout') {
            lines.push('Inspect the session to check whether it finished silently, stalled, or is still making progress; recover if needed or call watch_subscribe again if more time is warranted.');
        } else {
            lines.push('Inspect the session if needed and proceed with the next authorized step.');
        }
        const promptText = lines.join('\n');
        return this._agentDeliverEventPrompt(
            chatId,
            promptText,
            meta.sessionName || this._agentShortId(sessionId),
            eventKind,
            'agent_watch_fired_notice',
        );
    }

    _agentDeliverEventLocally(chatId, promptText, noticeLabel, eventKind, noticeKey = 'agent_watch_fired_notice') {
        const deliver = (harness) => {
            if (!harness) return false;
            // If /goal yielded while waiting for this event/timer, reactivate it
            // so goal progression resumes automatically on wakeup.
            if (harness.goal && harness.goal.status === 'waiting') {
                harness.goal.status = 'active';
                if (typeof harness._persist === 'function') {
                    void harness._persist('goal', { ...harness.goal }).catch(() => {});
                }
                if (this._agentState && this._agentState.sessionId === chatId) {
                    this._agentRenderGoal(harness.goal);
                }
            }
            if (harness.state && harness.state.running) {
                harness.steer(promptText);
                if (this._agentState && this._agentState.sessionId === chatId) {
                    this._agentSetQueueStatus((harness._steerQueue || []).length);
                }
                return true;
            }
            const turn = harness.sendUserMessage(promptText);
            harness._agentPanelTurnPromise = turn;
            Promise.resolve(turn).then(() => {
                if (harness._agentPanelTurnPromise === turn) harness._agentPanelTurnPromise = null;
            }, () => {
                if (harness._agentPanelTurnPromise === turn) harness._agentPanelTurnPromise = null;
            });
            return true;
        };

        // 1. Active chat on screen
        if (this._agentState && this._agentState.sessionId === chatId && this._agentState.harness) {
            return deliver(this._agentState.harness);
        }
        // 2. Background chat already alive in _agentRunMap
        const bgRun = this._agentRunMap().get(chatId);
        if (bgRun && bgRun.harness) {
            deliver(bgRun.harness);
            this._agentNotifyBackground?.(chatId, this._agentT(noticeKey, {
                session: noticeLabel, note: noticeLabel, event: eventKind,
            }));
            return true;
        }
        return false;
    }

    _agentDeliverEventPrompt(chatId, promptText, noticeLabel, eventKind, noticeKey = 'agent_watch_fired_notice') {
        if (this._agentDeliverEventLocally(chatId, promptText, noticeLabel, eventKind, noticeKey)) {
            return true;
        }
        // 3. Inactive chat: wake in background (or forward via BroadcastChannel if another window holds the lock)
        void this._agentWakeChatForEvent(chatId, promptText, noticeLabel, eventKind, noticeKey);
        return true;
    }

    // --- in-session cron triggers (cron_create / cron_list / cron_delete) -------

    _agentSessionCronMap() {
        if (!this._agentSessionCrons) this._agentSessionCrons = new Map();
        return this._agentSessionCrons;
    }

    _agentRegisterSessionCron({
        chatId, delayMs, intervalMs, cronExpr = '', maxRuns, expiresMs, note = '',
    } = {}) {
        const cid = String(chatId || (this._agentState && this._agentState.sessionId) || '').trim();
        if (!cid) throw new Error('cron_create: active Osan conversation is required');
        const cleanNote = String(note || '').trim().slice(0, 600);
        if (!cleanNote) throw new Error('cron_create: note is required');

        const hasDelay = Number.isFinite(Number(delayMs)) && Number(delayMs) > 0;
        const hasInterval = Number.isFinite(Number(intervalMs)) && Number(intervalMs) > 0;
        const cleanCron = String(cronExpr || '').trim();
        const modeCount = (hasDelay ? 1 : 0) + (hasInterval ? 1 : 0) + (cleanCron ? 1 : 0);
        if (modeCount !== 1) {
            throw new Error('cron_create: specify exactly one of delay_ms, interval_ms, or cron');
        }

        const now = Date.now();
        let mode;
        let safeDelayMs = 0;
        let safeIntervalMs = 0;
        let parsedCron = null;
        if (hasDelay) {
            mode = 'delay';
            safeDelayMs = Math.max(10000, Math.min(86400000, Math.floor(Number(delayMs))));
        } else if (hasInterval) {
            mode = 'interval';
            safeIntervalMs = Math.max(30000, Math.min(86400000, Math.floor(Number(intervalMs))));
        } else {
            mode = 'cron';
            const schedMod = this._agentMods().schedule;
            if (!schedMod || typeof schedMod.parseCronExpr !== 'function') {
                throw new Error('cron_create: cron expression parser unavailable');
            }
            parsedCron = schedMod.parseCronExpr(cleanCron);
        }

        const defaultMaxRuns = mode === 'delay' ? 1 : 20;
        const rawMaxRuns = Number(maxRuns);
        // Delay mode is strictly one-shot; repeating reminders must use interval or cron.
        const safeMaxRuns = mode === 'delay'
            ? 1
            : (Number.isInteger(rawMaxRuns) && rawMaxRuns > 0 ? Math.min(100, rawMaxRuns) : defaultMaxRuns);
        const defaultExpiresMs = mode === 'delay' ? safeDelayMs + 60000
            : (mode === 'interval' ? 14400000 : 86400000);
        const rawExpiresMs = Number(expiresMs);
        const safeExpiresMs = Number.isFinite(rawExpiresMs) && rawExpiresMs > 0
            ? Math.max(30000, Math.min(86400000, Math.floor(rawExpiresMs))) : defaultExpiresMs;

        const id = 'cron-' + now.toString(36) + '-' + Math.random().toString(36).slice(2, 7);
        const entry = {
            id,
            chatId: cid,
            mode,
            delayMs: safeDelayMs,
            intervalMs: safeIntervalMs,
            cronRaw: parsedCron ? parsedCron.raw : '',
            parsedCron,
            maxRuns: safeMaxRuns,
            runCount: 0,
            createdAt: now,
            expiresAt: now + safeExpiresMs,
            nextFireAt: 0,
            note: cleanNote,
            timer: null,
        };
        this._agentSessionCronMap().set(id, entry);
        const armed = this._agentArmSessionCron(entry, now);
        if (!armed) {
            this._agentSessionCronMap().delete(id);
            throw new Error('cron_create: no upcoming fire time within expires_ms');
        }
        this._agentRenderWatchBadge();
        this._agentRenderSessionList();
        this._agentSaveRecoverySnapshot();
        return {
            cron_id: id,
            mode,
            delay_ms: safeDelayMs || undefined,
            interval_ms: safeIntervalMs || undefined,
            cron: entry.cronRaw || undefined,
            max_runs: safeMaxRuns,
            next_fire_at: entry.nextFireAt,
            next_fire_in_ms: Math.max(0, entry.nextFireAt - now),
            expires_at: entry.expiresAt,
            note: cleanNote,
            active_crons: this._agentListSessionCrons(cid).length,
        };
    }

    _agentArmSessionCron(entry, fromMs = Date.now()) {
        if (!entry || !this._agentSessionCronMap().has(entry.id)) return false;
        if (entry.timer) { clearTimeout(entry.timer); entry.timer = null; }
        if (entry.runCount >= entry.maxRuns) return false;
        let nextAt = null;
        if (entry.mode === 'delay') {
            nextAt = entry.createdAt + entry.delayMs;
        } else if (entry.mode === 'interval') {
            nextAt = fromMs + entry.intervalMs;
        } else if (entry.mode === 'cron') {
            const schedMod = this._agentMods().schedule;
            nextAt = schedMod && typeof schedMod.nextCronFireAfter === 'function'
                ? schedMod.nextCronFireAfter(entry.parsedCron, fromMs) : null;
        }
        if (!nextAt || nextAt > entry.expiresAt) return false;
        entry.nextFireAt = nextAt;
        const waitMs = Math.max(10, nextAt - Date.now());
        entry.timer = setTimeout(() => {
            entry.timer = null;
            this._agentTriggerSessionCron(entry);
        }, waitMs);
        return true;
    }

    _agentTriggerSessionCron(entry) {
        if (!entry || !this._agentSessionCronMap().has(entry.id)) return false;
        const firedAt = Date.now();
        entry.runCount += 1;
        const stillArmed = this._agentArmSessionCron(entry, firedAt);
        if (!stillArmed) {
            this._agentUnregisterSessionCron(entry.id);
        } else {
            this._agentRenderWatchBadge();
        }
        const remainingRuns = Math.max(0, entry.maxRuns - entry.runCount);
        const specDesc = entry.mode === 'cron' ? `cron "${entry.cronRaw}"`
            : (entry.mode === 'interval' ? `every ${this._agentFormatShortDuration(entry.intervalMs)}`
                : `delay ${this._agentFormatShortDuration(entry.delayMs)}`);
        const payload = {
            cron_id: entry.id,
            mode: entry.mode,
            spec: specDesc,
            run_count: entry.runCount,
            remaining_runs: stillArmed ? remainingRuns : 0,
            active: stillArmed,
            elapsed_ms: Math.max(0, firedAt - entry.createdAt),
            next_fire_in_ms: stillArmed ? Math.max(0, entry.nextFireAt - firedAt) : 0,
            note: entry.note,
        };
        const lines = [
            `[event: cron_tick] In-session timer "${entry.id}" (${specDesc}, run #${entry.runCount}${stillArmed ? `, ${remainingRuns} left` : ', final'}) fired.`,
            `Reminder / instruction: ${entry.note}`,
            '<tool_output source="event" untrusted="true">',
            JSON.stringify(payload, null, 2),
            '</tool_output>',
            'Check the relevant session(s) or task state now and take the appropriate next step (or cancel remaining triggers with cron_delete once the task is complete).',
        ];
        return this._agentDeliverEventPrompt(
            entry.chatId,
            lines.join('\n'),
            entry.note.slice(0, 60),
            'cron_tick',
            'agent_cron_fired_notice',
        );
    }

    _agentUnregisterSessionCron(cronId, chatId = null) {
        const map = this._agentSessionCronMap();
        const entry = map.get(cronId);
        if (!entry) return false;
        if (chatId && entry.chatId !== chatId) return false;
        if (entry.timer) { clearTimeout(entry.timer); entry.timer = null; }
        map.delete(cronId);
        this._agentRenderWatchBadge();
        return true;
    }

    _agentClearSessionCronsForChat(chatId) {
        if (!chatId) return 0;
        let removed = 0;
        for (const entry of Array.from(this._agentSessionCronMap().values())) {
            if (entry.chatId === chatId) {
                if (this._agentUnregisterSessionCron(entry.id)) removed += 1;
            }
        }
        return removed;
    }

    _agentListSessionCrons(chatId = null) {
        const cid = chatId || (this._agentState && this._agentState.sessionId) || '';
        const now = Date.now();
        const out = [];
        for (const e of this._agentSessionCronMap().values()) {
            if (cid && e.chatId !== cid) continue;
            out.push({
                cron_id: e.id,
                mode: e.mode,
                delay_ms: e.delayMs || undefined,
                interval_ms: e.intervalMs || undefined,
                cron: e.cronRaw || undefined,
                run_count: e.runCount,
                remaining_runs: Math.max(0, e.maxRuns - e.runCount),
                next_fire_in_ms: Math.max(0, e.nextFireAt - now),
                expires_in_ms: Math.max(0, e.expiresAt - now),
                note: e.note,
            });
        }
        return out;
    }

    async _agentWakeChatForEvent(chatId, promptText, sessionLabel, eventKind, noticeKey = 'agent_watch_fired_notice') {
        if (!chatId || !this._agentStore) return false;
        let release = null;
        try {
            const meta = (this._agentState && this._agentState.sessions || []).find((m) => m.id === chatId)
                || (await this._agentStore.getMeta(chatId));
            if (!meta) return false;
            const locks = typeof navigator !== 'undefined' && navigator.locks;
            if (locks && typeof locks.request === 'function') {
                release = await new Promise((resolve, reject) => {
                    Promise.resolve(locks.request('omt-agent-session-' + chatId, { mode: 'exclusive', ifAvailable: true }, (lock) => {
                        if (!lock) { reject(new Error('chat lock unavailable')); return undefined; }
                        return new Promise((done) => resolve(done));
                    })).catch(reject);
                });
            }
            const profile = this._agentProfileForMeta(meta) || this._agentActiveProfile();
            if (!profile) { if (release) release(); return false; }
            const { harness } = await this._agentBuildHarness(chatId, meta, { profile });
            const runEntry = {
                id: chatId, harness, meta, pendingAsks: [],
                lock: release ? { release, name: 'omt-agent-session-' + chatId, held: true } : null,
            };
            this._agentRunMap().set(chatId, runEntry);
            const turn = harness.sendUserMessage(promptText);
            harness._agentPanelTurnPromise = turn;
            this._agentRenderSessionList();
            this._agentNotifyBackground?.(chatId, this._agentT(noticeKey, {
                session: sessionLabel, note: sessionLabel, event: eventKind,
            }));
            Promise.resolve(turn).finally(() => {
                if (harness._agentPanelTurnPromise === turn) harness._agentPanelTurnPromise = null;
            });
            return true;
        } catch (e) {
            if (this._agentRunMap && this._agentRunMap().get(chatId)?.lock?.release === release) {
                this._agentRunMap().delete(chatId);
            }
            if (release) release();
            // If another open window currently holds the exclusive Web Lock for
            // this chat, relay the event prompt over BroadcastChannel so the
            // owning window delivers it directly instead of dropping it silently.
            if (e && String(e.message || e).includes('chat lock unavailable')) {
                const relayed = this._agentPost({
                    type: 'deliverEvent',
                    chatId,
                    promptText,
                    noticeLabel: sessionLabel,
                    eventKind,
                    noticeKey,
                });
                if (relayed) return true;
            }
            console.warn('Osan watcher wake failed:', e);
            return false;
        }
    }

    _agentFormatShortDuration(ms) {
        const sec = Math.max(1, Math.round((Number(ms) || 0) / 1000));
        if (sec < 60) return `${sec}s`;
        const min = Math.round(sec / 60);
        if (min < 60) return `${min}m`;
        const h = Math.floor(min / 60);
        const rem = min % 60;
        return rem ? `${h}h${rem}m` : `${h}h`;
    }

    _agentRenderWatchBadge() {
        const btn = document.getElementById('agentWatchBtn');
        if (!btn) return;
        const cid = this._agentState && this._agentState.sessionId;
        const watches = cid ? this._agentListWatchers(cid) : [];
        const crons = cid ? this._agentListSessionCrons(cid) : [];
        const total = watches.length + crons.length;
        btn.hidden = !total;
        if (!total) return;
        const parts = [];
        const compactParts = [];
        if (watches.length) {
            parts.push('👁 ' + this._agentT('agent_watch_badge', { n: watches.length }));
            compactParts.push('👁 ' + watches.length);
        }
        if (crons.length) {
            parts.push('⏱ ' + this._agentT('agent_cron_badge', { n: crons.length }));
            compactParts.push('⏱ ' + crons.length);
        }
        const fullText = parts.join(' · ');
        this._agentSetPillLabel(btn, fullText, compactParts.join(' · '));
        btn.setAttribute('aria-label', fullText);
        const tipLines = [
            ...watches.map((w) => {
                const extra = w.check_interval_ms
                    ? ` (${this._agentT('agent_watch_checkin_every', { t: this._agentFormatShortDuration(w.check_interval_ms) })})`
                    : '';
                return `${w.session_name}: ${w.events.join(', ')}${extra}`;
            }),
            ...crons.map((c) => {
                const spec = c.cron || (c.interval_ms ? `every ${this._agentFormatShortDuration(c.interval_ms)}`
                    : this._agentFormatShortDuration(c.delay_ms));
                return `⏱ ${spec}: ${c.note}`;
            }),
        ];
        btn.title = tipLines.join('\n');
    }

    _agentOpenWatchPopover(anchor) {
        const cid = this._agentState && this._agentState.sessionId;
        const watches = cid ? this._agentListWatchers(cid) : [];
        const crons = cid ? this._agentListSessionCrons(cid) : [];
        this._agentOpenPopover(anchor, (pop) => {
            pop.setAttribute('role', 'dialog');
            if (!watches.length && !crons.length) {
                const head = document.createElement('div');
                head.className = 'agent-popover-title';
                head.textContent = this._agentT('agent_watch_popover_title');
                const empty = document.createElement('p');
                empty.className = 'agent-popover-note';
                empty.textContent = this._agentT('agent_watch_empty');
                pop.append(head, empty);
                return;
            }
            if (watches.length) {
                const head = document.createElement('div');
                head.className = 'agent-popover-title';
                head.textContent = this._agentT('agent_watch_popover_title');
                pop.appendChild(head);
                for (const w of watches) {
                    const row = document.createElement('div');
                    row.className = 'agent-watch-item';
                    const info = document.createElement('div');
                    info.className = 'agent-watch-item-info';
                    const title = document.createElement('div');
                    title.className = 'agent-watch-item-title';
                    title.textContent = w.session_name + (w.device_name ? ` · ${w.device_name}` : '');
                    const meta = document.createElement('div');
                    meta.className = 'agent-watch-item-meta';
                    const metaParts = [w.events.join(', ') + (w.pattern ? ` /${w.pattern}/` : '')];
                    if (w.check_interval_ms) {
                        metaParts.push(this._agentT('agent_watch_checkin_every', {
                            t: this._agentFormatShortDuration(w.check_interval_ms),
                        }));
                    }
                    if (w.expires_in_ms > 0) {
                        metaParts.push(this._agentT('agent_watch_expires_in', {
                            t: this._agentFormatShortDuration(w.expires_in_ms),
                        }));
                    }
                    meta.textContent = metaParts.join(' · ');
                    info.append(title, meta);
                    if (w.note) {
                        const note = document.createElement('div');
                        note.className = 'agent-watch-item-note';
                        note.textContent = w.note;
                        info.appendChild(note);
                    }
                    const cancelBtn = document.createElement('button');
                    cancelBtn.type = 'button';
                    cancelBtn.className = 'agent-watch-item-cancel';
                    cancelBtn.title = this._agentT('agent_watch_cancel');
                    cancelBtn.textContent = '×';
                    cancelBtn.addEventListener('click', () => {
                        this._agentUnregisterWatcher(w.watch_id);
                        this._agentClosePopover();
                    });
                    row.append(info, cancelBtn);
                    pop.appendChild(row);
                }
            }
            if (crons.length) {
                const head = document.createElement('div');
                head.className = 'agent-popover-title';
                head.textContent = this._agentT('agent_cron_popover_title');
                pop.appendChild(head);
                for (const c of crons) {
                    const row = document.createElement('div');
                    row.className = 'agent-watch-item';
                    const info = document.createElement('div');
                    info.className = 'agent-watch-item-info';
                    const title = document.createElement('div');
                    title.className = 'agent-watch-item-title';
                    const specLabel = c.cron
                        ? `cron ${c.cron}`
                        : (c.interval_ms ? `every ${this._agentFormatShortDuration(c.interval_ms)}`
                            : `in ${this._agentFormatShortDuration(c.delay_ms)}`);
                    title.textContent = '⏱ ' + specLabel;
                    const meta = document.createElement('div');
                    meta.className = 'agent-watch-item-meta';
                    meta.textContent = [
                        this._agentT('agent_cron_next_in', { t: this._agentFormatShortDuration(c.next_fire_in_ms) }),
                        this._agentT('agent_cron_runs_left', { n: c.remaining_runs }),
                    ].join(' · ');
                    const note = document.createElement('div');
                    note.className = 'agent-watch-item-note';
                    note.textContent = c.note;
                    info.append(title, meta, note);
                    const cancelBtn = document.createElement('button');
                    cancelBtn.type = 'button';
                    cancelBtn.className = 'agent-watch-item-cancel';
                    cancelBtn.title = this._agentT('agent_cron_cancel');
                    cancelBtn.textContent = '×';
                    cancelBtn.addEventListener('click', () => {
                        this._agentUnregisterSessionCron(c.cron_id);
                        this._agentClosePopover();
                    });
                    row.append(info, cancelBtn);
                    pop.appendChild(row);
                }
            }
            if (watches.length + crons.length > 1) {
                const clearAll = document.createElement('button');
                clearAll.type = 'button';
                clearAll.className = 'modal-btn';
                clearAll.textContent = this._agentT('agent_watch_cancel_all');
                clearAll.addEventListener('click', () => {
                    this._agentClearWatchersForChat(cid);
                    this._agentClearSessionCronsForChat(cid);
                    this._agentClosePopover();
                });
                pop.appendChild(clearAll);
            }
        });
    }

    async _agentExportCurrentSession() {
        const state = this._agentState;
        const id = state && state.sessionId;
        if (!id || !this._agentStore || (state.draftMeta && state.draftMeta.id === id)) {
            this.showMessageGuard(this._agentT('agent_export_empty'));
            return false;
        }
        try {
            const events = await this._agentStore.listEvents(id);
            const meta = state.sessionMeta || (await this._agentStore.getMeta(id));
            const text = this._agentTranscriptMarkdown(meta, events);
            const stem = this._agentCurrentTitle(meta).replace(/[^\p{L}\p{N}._-]+/gu, '-').replace(/^-+|-+$/g, '').slice(0, 60) || 'osan-chat';
            const filename = stem + '.md';
            const invoke = typeof this._fileSaveBridgeInvoke === 'function' ? this._fileSaveBridgeInvoke() : null;
            if (invoke && typeof this._saveFileViaBridge === 'function') {
                const bytes = new TextEncoder().encode(text);
                const saved = await this._saveFileViaBridge(invoke, bytes, filename, { mime: 'text/markdown' });
                if (saved && saved.handle) {
                    const infoNodes = [];
                    const addMeta = (txt) => {
                        const line = document.createElement('div');
                        line.className = 'download-complete-meta';
                        line.textContent = txt;
                        infoNodes.push(line);
                    };
                    addMeta(this._agentT('download_complete_file', { file: filename }));
                    if (typeof this._formatDownloadSize === 'function') {
                        addMeta(this._agentT('download_complete_size', { size: this._formatDownloadSize(bytes.length) }));
                    }
                    if (saved.path) {
                        addMeta(this._agentT('download_complete_path', { path: saved.path }));
                    }
                    const action = await this._agentModal(this._agentT('files_saved_title'), infoNodes, [
                        { label: this._agentT('files_saved_open'), value: 'open', kind: 'primary' },
                        { label: this._agentT('files_saved_reveal'), value: 'reveal' },
                        { label: this._agentT('download_complete_close'), value: 'close', cancel: true },
                    ]);
                    if (action === 'open') {
                        try {
                            await invoke('save_file_open', { handle: saved.handle });
                        } catch (err) {
                            const raw = typeof err === 'string' ? err : String((err && err.message) || err);
                            const blocked = String(raw || '').startsWith('save_file_open_blocked');
                            this.showToast?.(this._agentT(blocked ? 'files_saved_open_blocked' : 'files_saved_action_failed'));
                        }
                    } else if (action === 'reveal') {
                        try {
                            await invoke('save_file_reveal', { handle: saved.handle });
                        } catch (_) {
                            this.showToast?.(this._agentT('files_saved_action_failed'));
                        }
                    }
                    return true;
                }
            }
            const blob = new Blob([text], { type: 'text/markdown' });
            const url = URL.createObjectURL(blob);
            const a = document.createElement('a');
            a.href = url;
            a.download = filename;
            document.body.appendChild(a);
            a.click();
            a.remove();
            setTimeout(() => URL.revokeObjectURL(url), 5000);
            this.showToast?.(this._agentT('agent_export_browser_saved', { file: filename }));
            return true;
        } catch (e) {
            this.showMessageGuard(String((e && e.message) || e));
            return false;
        }
    }

    // --- chat list: search inside conversations -----------------------------------------

    _agentQueueTranscriptSearch() {
        const state = this._agentState;
        if (!state) return;
        const query = String((document.getElementById('agentSessionSearch') || {}).value || '').trim();
        clearTimeout(this._agentSearchTimer);
        if (query.length < 2 || !this._agentStore || typeof this._agentStore.searchMessages !== 'function') {
            state.searchHits = null;
            return;
        }
        this._agentSearchTimer = setTimeout(async () => {
            let hits = [];
            try { hits = await this._agentStore.searchMessages(query); } catch (e) { hits = []; }
            const now = String((document.getElementById('agentSessionSearch') || {}).value || '').trim();
            if (now !== query) return;   // the user kept typing
            state.searchHits = { query, byId: new Map(hits.map((h) => [h.session_id, h.snippet])) };
            this._agentRenderSessionList();
        }, 250);
    }

    _dataActAgent() {
        // Agent panel actions register here. The body.html agent tab routes
        // through the shared `switch-view` action; the panel's inner controls
        // are built dynamically and bind their own listeners (remote-debug
        // modal precedent), so this table is empty for now.
        return { click: {} };
    }

    // --- Bubble actions (edit / markdown source preview / copy rich & plain) ---

    _agentBubbleSvg(paths, size = 13) {
        const ns = 'http://www.w3.org/2000/svg';
        const svg = document.createElementNS(ns, 'svg');
        svg.setAttribute('width', String(size));
        svg.setAttribute('height', String(size));
        svg.setAttribute('viewBox', '0 0 24 24');
        svg.setAttribute('fill', 'none');
        svg.setAttribute('stroke', 'currentColor');
        svg.setAttribute('stroke-width', '2');
        svg.setAttribute('stroke-linecap', 'round');
        svg.setAttribute('stroke-linejoin', 'round');
        svg.setAttribute('aria-hidden', 'true');
        for (const p of paths) {
            const el = document.createElementNS(ns, p.tag || 'path');
            for (const [k, v] of Object.entries(p)) {
                if (k === 'tag') continue;
                el.setAttribute(k, String(v));
            }
            svg.appendChild(el);
        }
        return svg;
    }

    async _agentCopyBubbleText(btn, text, { richHtml = null } = {}) {
        const plain = String(text ?? '');
        let ok = false;
        try {
            if (richHtml && typeof ClipboardItem === 'function' && navigator.clipboard && typeof navigator.clipboard.write === 'function') {
                await navigator.clipboard.write([new ClipboardItem({
                    'text/html': new Blob([richHtml], { type: 'text/html' }),
                    'text/plain': new Blob([plain], { type: 'text/plain' }),
                })]);
                ok = true;
            }
        } catch (_) { /* fall back to plain text */ }
        if (!ok) {
            try {
                const sb = window.__omtShellBridge;
                if (sb && typeof sb.writeClipboardText === 'function') {
                    await sb.writeClipboardText(plain);
                    ok = true;
                } else if (navigator.clipboard && typeof navigator.clipboard.writeText === 'function') {
                    await navigator.clipboard.writeText(plain);
                    ok = true;
                }
            } catch (_) { ok = false; }
        }
        if (ok && btn) {
            const prev = Array.from(btn.childNodes);
            btn.classList.add('is-copied');
            btn.replaceChildren(this._agentBubbleSvg([{ d: 'M20 6 9 17l-5-5' }], 13));
            setTimeout(() => {
                btn.classList.remove('is-copied');
                if (btn.isConnected) btn.replaceChildren(...prev);
            }, 1400);
        }
    }

    _agentAttachBubbleFooter(node, { ts = null, durationMs = 0 } = {}) {
        if (!node) return;
        const oldMeta = node.querySelector(':scope > .agent-msg-meta');
        if (oldMeta) oldMeta.remove();
        let footer = node.querySelector(':scope > .agent-msg-footer');
        if (footer) footer.remove();
        footer = document.createElement('div');
        footer.className = 'agent-msg-footer';

        const meta = this._agentMessageMeta(ts, durationMs);
        if (meta) footer.appendChild(meta);

        const actions = document.createElement('div');
        actions.className = 'agent-bubble-actions';

        const kind = node._agentKind || (node.classList.contains('agent-msg-user') ? 'user' : 'assistant');
        const body = node.querySelector(':scope > .agent-msg-body, :scope > .agent-msg-user-card > .agent-msg-body');
        const getPlain = () => String(node._agentRawText ?? (body ? body.textContent : '') ?? '');

        if (kind === 'user') {
            const editBtn = document.createElement('button');
            editBtn.type = 'button';
            editBtn.className = 'agent-bubble-btn agent-bubble-edit';
            const editLbl = this._agentT('agent_bubble_edit');
            editBtn.title = editLbl;
            editBtn.setAttribute('aria-label', editLbl);
            editBtn.appendChild(this._agentBubbleSvg([
                { d: 'M12 20h9' },
                { d: 'M16.5 3.5a2.121 2.121 0 0 1 3 3L7 19l-4 1 1-4Z' },
            ], 13));
            editBtn.addEventListener('click', (ev) => {
                ev.stopPropagation();
                this._agentRecallMessageToComposer(getPlain());
            });
            actions.appendChild(editBtn);
        }

        if (body) {
            const toggleBtn = document.createElement('button');
            toggleBtn.type = 'button';
            toggleBtn.className = 'agent-bubble-btn agent-bubble-toggle-md';
            const refreshToggle = () => {
                const isSource = !!node._agentShowSource;
                const lbl = this._agentT(isSource ? 'agent_bubble_show_rendered' : 'agent_bubble_show_source');
                toggleBtn.title = lbl;
                toggleBtn.setAttribute('aria-label', lbl);
                toggleBtn.replaceChildren(this._agentBubbleSvg(isSource ? [
                    { d: 'M2 12s4-7 10-7 10 7 10 7-4 7-10 7-10-7-10-7Z' },
                    { tag: 'circle', cx: '12', cy: '12', r: '3' },
                ] : [
                    { d: 'M7 6 1 12l6 6M17 6l6 6-6 6M14 3l-4 18' },
                ], 13));
            };
            refreshToggle();
            toggleBtn.addEventListener('click', (ev) => {
                ev.stopPropagation();
                node._agentShowSource = !node._agentShowSource;
                const rawText = getPlain();
                if (node._agentShowSource) {
                    body.classList.add('agent-md-source');
                    body.textContent = rawText;
                } else {
                    body.classList.remove('agent-md-source');
                    this._agentMarkdownRender(body, rawText);
                }
                refreshToggle();
            });
            actions.appendChild(toggleBtn);
        }

        const richBtn = document.createElement('button');
        richBtn.type = 'button';
        richBtn.className = 'agent-bubble-btn agent-bubble-copy-rich';
        const richLbl = this._agentT('agent_bubble_copy_rich');
        richBtn.title = richLbl;
        richBtn.setAttribute('aria-label', richLbl);
        richBtn.appendChild(this._agentBubbleSvg([
            { tag: 'rect', x: '9', y: '9', width: '13', height: '13', rx: '2' },
            { d: 'M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1' },
            { d: 'M12 13h7M12 16h5M12 19h4' },
        ], 13));
        richBtn.addEventListener('click', (ev) => {
            ev.stopPropagation();
            const plain = getPlain();
            let html = '';
            if (body && !node._agentShowSource) {
                html = body.innerHTML;
            } else {
                const tmp = document.createElement('div');
                this._agentMarkdownRender(tmp, plain);
                html = tmp.innerHTML;
            }
            void this._agentCopyBubbleText(richBtn, plain, { richHtml: html });
        });
        actions.appendChild(richBtn);

        const plainBtn = document.createElement('button');
        plainBtn.type = 'button';
        plainBtn.className = 'agent-bubble-btn agent-bubble-copy-plain';
        const plainLbl = this._agentT('agent_bubble_copy_plain');
        plainBtn.title = plainLbl;
        plainBtn.setAttribute('aria-label', plainLbl);
        plainBtn.appendChild(this._agentBubbleSvg([
            { tag: 'rect', x: '9', y: '9', width: '13', height: '13', rx: '2' },
            { d: 'M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1' },
        ], 13));
        plainBtn.addEventListener('click', (ev) => {
            ev.stopPropagation();
            void this._agentCopyBubbleText(plainBtn, getPlain());
        });
        actions.appendChild(plainBtn);

        footer.appendChild(actions);
        node.appendChild(footer);
    }

    _agentRecallMessageToComposer(text) {
        const input = document.getElementById('agentInput');
        if (!input) return;
        input.value = String(text || '');
        this._agentResizeInput(input);
        this._agentScheduleSaveDraft();
        input.focus();
        try { input.setSelectionRange(input.value.length, input.value.length); } catch (_) {}
    }

    // --- Settings: Tool Groups & Per-Tool Enable/Disable Toggles ---------------

    _agentRenderToolsSection(el) {
        const toolsMod = window.__omtAgentTools;
        if (!toolsMod || !Array.isArray(toolsMod.TOOL_GROUPS)) return;
        const section = document.createElement('section');
        section.className = 'agent-settings-section agent-tools-section';
        const title = document.createElement('h4');
        title.textContent = this._agentT('agent_tools_title');
        section.appendChild(title);
        const desc = document.createElement('p');
        desc.className = 'agent-settings-section-description';
        desc.textContent = this._agentT('agent_tools_desc');
        section.appendChild(desc);

        const dummyReg = (() => {
            try { return toolsMod.createBuiltinTools({ app: this, state: { createdSessions: new Map(), plan: [] } }); }
            catch (_) { return null; }
        })();

        const container = document.createElement('div');
        container.id = 'agentToolsBox';
        container.className = 'agent-tools-groups';

        const renderAll = () => {
            const disabled = toolsMod.loadDisabledTools(localStorage);
            container.textContent = '';
            for (const group of toolsMod.TOOL_GROUPS) {
                const details = document.createElement('details');
                details.className = 'agent-tool-group';
                details.dataset.groupId = group.id;
                if (group.id === 'remote_files' || group.id === 'local_files' || group.id === 'network' || group.id === 'local_utils') {
                    details.open = true;
                }
                const summary = document.createElement('summary');
                summary.className = 'agent-tool-group-head';

                const left = document.createElement('div');
                left.className = 'agent-tool-group-info';
                const gTitle = document.createElement('strong');
                gTitle.textContent = this._agentT(group.titleKey);
                const enabledCount = group.tools.filter((n) => !disabled.has(n)).length;
                const countPill = document.createElement('span');
                countPill.className = 'agent-tool-group-count';
                countPill.textContent = `${enabledCount}/${group.tools.length}`;
                left.append(gTitle, countPill);
                if (group.descKey) {
                    const gDesc = document.createElement('span');
                    gDesc.className = 'agent-tool-group-desc';
                    gDesc.textContent = this._agentT(group.descKey);
                    left.appendChild(gDesc);
                }

                const gToggle = document.createElement('input');
                gToggle.type = 'checkbox';
                gToggle.className = 'agent-tool-toggle';
                gToggle.checked = enabledCount === group.tools.length;
                gToggle.indeterminate = enabledCount > 0 && enabledCount < group.tools.length;
                gToggle.setAttribute('aria-label', this._agentT(group.titleKey));
                gToggle.addEventListener('click', (ev) => ev.stopPropagation());
                gToggle.addEventListener('change', (ev) => {
                    ev.stopPropagation();
                    const next = toolsMod.loadDisabledTools(localStorage);
                    if (gToggle.checked) {
                        for (const t of group.tools) next.delete(t);
                    } else {
                        for (const t of group.tools) next.add(t);
                    }
                    toolsMod.saveDisabledTools(localStorage, next);
                    renderAll();
                });

                summary.append(left, gToggle);
                details.appendChild(summary);

                const list = document.createElement('div');
                list.className = 'agent-tool-group-list';
                const HIGH_RISK_TOOLS = new Set([
                    'bash', 'file_write', 'page_inject_script', 'page_click', 'page_session_control',
                ]);
                for (const toolName of group.tools) {
                    const row = document.createElement('label');
                    row.className = 'agent-tool-item-row'
                        + (HIGH_RISK_TOOLS.has(toolName) ? ' is-danger-tool' : '');
                    const meta = dummyReg && dummyReg.get(toolName);
                    const info = document.createElement('div');
                    info.className = 'agent-tool-item-info';
                    const headLine = document.createElement('div');
                    headLine.className = 'agent-tool-item-head';
                    const code = document.createElement('code');
                    code.textContent = toolName;
                    headLine.appendChild(code);
                    const risk = (meta && meta.risk) || 'readonly';
                    const riskBadge = document.createElement('span');
                    riskBadge.className = 'agent-tool-risk-badge is-' + risk;
                    riskBadge.textContent = this._agentT('agent_tool_risk_' + risk);
                    headLine.appendChild(riskBadge);
                    info.appendChild(headLine);
                    if (meta && meta.description) {
                        const d = document.createElement('span');
                        d.className = 'agent-tool-item-desc';
                        d.textContent = meta.description.slice(0, 140) + (meta.description.length > 140 ? '…' : '');
                        info.appendChild(d);
                    }
                    const chk = document.createElement('input');
                    chk.type = 'checkbox';
                    chk.className = 'agent-tool-toggle';
                    chk.checked = !disabled.has(toolName);
                    chk.dataset.toolName = toolName;
                    chk.addEventListener('change', () => {
                        const next = toolsMod.loadDisabledTools(localStorage);
                        if (chk.checked) next.delete(toolName);
                        else next.add(toolName);
                        toolsMod.saveDisabledTools(localStorage, next);
                        renderAll();
                    });
                    row.append(info, chk);
                    list.appendChild(row);
                }
                details.appendChild(list);
                container.appendChild(details);
            }
        };

        renderAll();
        section.appendChild(container);
        el.appendChild(section);
    }

    // --- Osan self provider/model switching (tool + UI helper) -----------------

    async _agentSwitchProviderModel({ provider = null, model = '', agent = null } = {}) {
        const mods = this._agentMods();
        const profiles = this._agentProfiles();
        if (!profiles.length) throw new Error('osan_switch_model: no provider profiles configured');
        const active = (agent && agent.profile) || this._agentActiveProfile();
        let entry = null;
        if (provider) {
            const lower = String(provider).toLowerCase();
            entry = profiles.find((p) => String(p.id).toLowerCase() === lower
                || String(p.name || '').toLowerCase() === lower) || null;
            if (!entry) {
                throw new Error('osan_switch_model: unknown provider "' + provider + '" — available: '
                    + profiles.map((p) => `${p.name || p.id} (${p.id})`).join(', '));
            }
        } else {
            entry = profiles.find((p) => active && p.id === active.id) || profiles[0];
        }
        const rawModels = Array.isArray(entry.models) && entry.models.length
            ? entry.models.map((m) => (typeof m === 'string' ? m : m && m.id)).filter(Boolean)
            : (entry.model ? [entry.model] : []);
        let targetModel = String(model || '').trim();
        if (!targetModel) targetModel = entry.model || rawModels[0] || '';
        if (rawModels.length && !rawModels.includes(targetModel)) {
            const lowerM = targetModel.toLowerCase();
            const matched = rawModels.find((m) => String(m).toLowerCase() === lowerM);
            if (!matched) {
                throw new Error(`osan_switch_model: model "${targetModel}" is not listed on provider "${entry.name || entry.id}" — available: ${rawModels.join(', ')}`);
            }
            targetModel = matched;
        }
        entry.model = targetModel;
        mods.store.saveProfiles(localStorage, profiles);
        if (this._agentState) this._agentState.activeProfileId = entry.id;
        this._agentPersistSelection();
        const targetHarness = agent || this._agentCurrentHarness();
        if (targetHarness && typeof this._agentApplyProfile === 'function') {
            this._agentApplyProfile(targetHarness, entry);
        }
        if (this._agentState && this._agentState.sessionId === (targetHarness && targetHarness.sessionId)) {
            void this._agentPatchCurrentMeta({ provider: entry.id, model: targetModel });
            this._agentRenderModels();
            this._agentRenderContextMeter();
            this._agentUpdateStatus();
        }
        return {
            switched: true,
            provider_id: entry.id,
            provider_name: entry.name || entry.id,
            model: targetModel,
        };
    }

    // --- Osan composer draft persistence (text + images + attachments) ---------

    _agentDraftKey(chatId) {
        return 'osan:' + String(chatId || '__new__');
    }

    _agentDraftStore() {
        const acpView = typeof window !== 'undefined' ? window.__omtAcpView : null;
        return acpView && typeof acpView.getAcpDraftStore === 'function'
            ? acpView.getAcpDraftStore() : null;
    }

    _agentScheduleSaveDraft() {
        clearTimeout(this._agentDraftTimer);
        this._agentDraftTimer = setTimeout(() => { void this._agentSaveDraftNow(); }, 220);
    }

    async _agentSaveDraftNow(chatIdOverride = null) {
        clearTimeout(this._agentDraftTimer);
        const input = document.getElementById('agentInput');
        if (!input || !this._agentState) return;
        const cid = chatIdOverride || this._agentState.sessionId || '__new__';
        const key = this._agentDraftKey(cid);
        const text = String(input.value || '');
        const attachments = (this._agentState.attachments || [])
            .filter((item) => item && !item.reading && !item.error)
            .map((item) => (item.kind === 'image'
                ? { kind: 'image', id: item.id, name: item.name, size: item.size, media_type: item.media_type, data: item.data }
                : { kind: 'file', id: item.id, name: item.name, size: item.size, text: item.text }));
        try {
            const raw = localStorage.getItem('omt_agent_draft_text_v1');
            const map = raw ? JSON.parse(raw) : {};
            if (text.trim()) map[cid] = { text: text.slice(0, 16000), updatedAt: Date.now() };
            else delete map[cid];
            const keys = Object.keys(map);
            if (keys.length > 20) {
                keys.sort((a, b) => (map[a].updatedAt || 0) - (map[b].updatedAt || 0));
                for (const oldKey of keys.slice(0, keys.length - 20)) delete map[oldKey];
            }
            if (Object.keys(map).length) localStorage.setItem('omt_agent_draft_text_v1', JSON.stringify(map));
            else localStorage.removeItem('omt_agent_draft_text_v1');
        } catch (_) { /* best effort */ }

        const store = this._agentDraftStore();
        if (!store) return;
        try {
            if (!attachments.length) {
                await store.remove(key);
            } else {
                // `getAcpDraftStore().save(key, attachments)` requires an Array and
                // deletes non-array payloads; text is persisted in localStorage above.
                await store.save(key, attachments);
            }
        } catch (_) { /* best effort */ }
    }

    _agentClearDraftFor(chatId) {
        const cid = chatId || '__new__';
        const key = this._agentDraftKey(cid);
        try {
            const raw = localStorage.getItem('omt_agent_draft_text_v1');
            if (raw) {
                const map = JSON.parse(raw);
                delete map[cid];
                if (Object.keys(map).length) localStorage.setItem('omt_agent_draft_text_v1', JSON.stringify(map));
                else localStorage.removeItem('omt_agent_draft_text_v1');
            }
        } catch (_) { /* ignore */ }
        const store = this._agentDraftStore();
        if (store) void store.remove(key).catch(() => {});
    }

    async _agentRestoreDraftFor(chatId) {
        const cid = chatId || '__new__';
        const input = document.getElementById('agentInput');
        if (!input || !this._agentState) return;
        let restoredText = '';
        let restoredAttachments = [];
        const store = this._agentDraftStore();
        if (store) {
            try {
                const snap = await store.load(this._agentDraftKey(cid));
                if (Array.isArray(snap)) {
                    restoredAttachments = snap;
                } else if (snap && typeof snap === 'object') {
                    if (typeof snap.text === 'string') restoredText = snap.text;
                    if (Array.isArray(snap.attachments)) restoredAttachments = snap.attachments;
                }
            } catch (_) { /* fall back to localStorage */ }
        }
        if (!restoredText) {
            try {
                const raw = localStorage.getItem('omt_agent_draft_text_v1');
                const map = raw ? JSON.parse(raw) : {};
                if (map && map[cid] && typeof map[cid].text === 'string') restoredText = map[cid].text;
            } catch (_) { /* ignore */ }
        }
        const currentCid = this._agentState.sessionId || '__new__';
        if (currentCid !== cid) return;
        if (!input.value && restoredText) {
            input.value = restoredText;
            this._agentResizeInput(input);
        }
        if (!(this._agentState.attachments || []).length && restoredAttachments.length) {
            this._agentState.attachments = restoredAttachments.map((item, idx) => ({
                id: item.id || ('att-restored-' + idx),
                name: String(item.name || 'file'),
                size: Number(item.size) || 0,
                kind: item.kind === 'image' ? 'image' : 'file',
                media_type: item.media_type,
                data: item.data,
                text: item.text,
                reading: false,
            }));
            this._agentRenderAttachments();
        }
    }

    // --- Window exit state persistence & interrupted session recovery ----------

    // Stable per-window identity key so multi-window desktop sessions persist
    // and restore Osan state independently per window (never leaking one
    // window's docked/full-page Osan or session binding into every other window).
    _agentWindowStateKey() {
        if (this._agentInOwnWindow()) {
            const pid = (this._shellInfo && this._shellInfo.profile && this._shellInfo.profile.id) || 'default';
            return 'agent:' + String(pid);
        }
        if (this._splitView && this._splitView.layoutId) {
            return 'split:' + String(this._splitView.layoutId);
        }
        try {
            const params = new URLSearchParams(window.location.search || '');
            if (params.get('split') === '1') {
                return 'split:' + String(params.get('splitLayout') || 'legacy');
            }
        } catch (_) { /* ignore */ }
        if (typeof window !== 'undefined' && typeof window.__OMT_WINDOW_LABEL__ === 'string' && window.__OMT_WINDOW_LABEL__) {
            return 'win:' + window.__OMT_WINDOW_LABEL__;
        }
        if (typeof window !== 'undefined' && typeof window.__OMT_NORMAL_WINDOW__ === 'string' && window.__OMT_NORMAL_WINDOW__) {
            return 'win:' + window.__OMT_NORMAL_WINDOW__;
        }
        return 'win:main';
    }

    _agentReadWindowStatesMap() {
        try {
            const raw = localStorage.getItem('omt_agent_window_states_v1');
            const parsed = raw ? JSON.parse(raw) : null;
            return parsed && typeof parsed === 'object' && !Array.isArray(parsed) ? parsed : {};
        } catch (_) {
            return {};
        }
    }

    _agentSaveUiState() {
        if (!this._agentState) return;
        try {
            const isOpen = this._agentInOwnWindow()
                || this._agentDocked === true
                || document.body.classList.contains('agent-mode');
            const key = this._agentWindowStateKey();
            const map = this._agentReadWindowStatesMap();
            const existing = map[key] && typeof map[key] === 'object' ? map[key] : null;
            const preservePendingSession = !this._agentInitRestored && !this._agentState.sessionId;
            const effectiveSessionId = this._agentState.sessionId
                || (preservePendingSession
                    ? (this._agentPendingRestoreUi?.lastSessionId || existing?.lastSessionId || null)
                    : null);
            const activeMeta = effectiveSessionId
                ? (this._agentState.sessions || []).find((m) => m && m.id === effectiveSessionId)
                : null;
            const dockPx = Number(this._agentDockWidthPx)
                || Number(parseInt(document.body.style.getPropertyValue('--osan-dock-width') || '', 10))
                || (existing && Number(existing.dockWidth))
                || null;
            const payload = {
                open: isOpen,
                placement: this._agentInOwnWindow() ? 'window' : (this._agentDocked ? 'dock' : (document.body.classList.contains('agent-mode') ? 'page' : this._agentPlacement())),
                lastSessionId: effectiveSessionId,
                lastSessionTitle: activeMeta && activeMeta.title
                    ? String(activeMeta.title).slice(0, 120)
                    : (effectiveSessionId
                        ? (this._agentPendingRestoreUi?.lastSessionTitle || existing?.lastSessionTitle || null)
                        : null),
                sidebarTab: this._agentState.sidebarTab || 'sessions',
                dockWidth: dockPx,
                updatedAt: Date.now(),
            };
            map[key] = payload;
            // Prune stale window entries (>30d or >32 windows) to keep localStorage bounded.
            const cutoff = Date.now() - 30 * 24 * 60 * 60 * 1000;
            const entries = Object.entries(map)
                .filter(([, v]) => v && typeof v === 'object' && (!v.updatedAt || v.updatedAt >= cutoff))
                .sort((a, b) => (Number(b[1].updatedAt) || 0) - (Number(a[1].updatedAt) || 0))
                .slice(0, 32);
            const compact = Object.fromEntries(entries);
            localStorage.setItem('omt_agent_window_states_v1', JSON.stringify(compact));
            // Keep legacy key in sync only for the primary main window so older
            // tooling/tests reading it still see a well-formed object.
            if (key === 'win:main' || key.startsWith('agent:')) {
                localStorage.setItem('omt_agent_ui_state', JSON.stringify(payload));
            }
        } catch (_) { /* best effort */ }
    }

    _agentReadUiState() {
        try {
            const key = this._agentWindowStateKey();
            const map = this._agentReadWindowStatesMap();
            if (Object.prototype.hasOwnProperty.call(map, key) && map[key] && typeof map[key] === 'object') {
                return map[key];
            }
            // Legacy migration fallback: ONLY apply the old global key to the
            // primary window (`win:main`) or standalone Osan window (`agent:*`)
            // when the per-window map has never been populated yet. Never leak
            // a global open state into secondary/split windows.
            if (Object.keys(map).length === 0 && (key === 'win:main' || key.startsWith('agent:'))) {
                const raw = localStorage.getItem('omt_agent_ui_state');
                const parsed = raw ? JSON.parse(raw) : null;
                return parsed && typeof parsed === 'object' ? parsed : null;
            }
            return null;
        } catch (_) {
            return null;
        }
    }

    _agentMaybeRestoreOpenOnStartup() {
        if (this._agentStartupRestoreRan || this._agentInOwnWindow()) return;
        this._agentStartupRestoreRan = true;
        if (typeof this._agentEnabled === 'function' && !this._agentEnabled()) return;
        const ui = this._agentReadUiState();
        if (!ui || !ui.open) return;
        if (ui.placement === 'dock' || ui.placement === 'page') {
            this._agentLocalPlacement = ui.placement;
            if (ui.dockWidth) this._agentDockWidthPx = Number(ui.dockWidth);
            this.switchAgentView(true);
        }
    }

    _agentSaveRecoverySnapshot() {
        try {
            const byChat = new Map();
            const ensureEntry = (cid) => {
                if (!cid) return null;
                let rec = byChat.get(cid);
                if (!rec) {
                    rec = {
                        chat_id: cid,
                        was_running: false,
                        goal: null,
                        watches: [],
                        crons: [],
                        interrupted_at: Date.now(),
                    };
                    byChat.set(cid, rec);
                }
                return rec;
            };
            const captureHarness = (cid, h, isRunning) => {
                if (!cid || !h) return;
                const goal = h.goal && (h.goal.status === 'active' || h.goal.status === 'waiting') ? h.goal : null;
                if (!isRunning && !goal) return;
                const rec = ensureEntry(cid);
                if (isRunning) rec.was_running = true;
                if (goal) rec.goal = { text: goal.text || goal.objective || '', status: goal.status, started_at: goal.started_at || null };
            };
            if (this._agentState && this._agentState.sessionId && this._agentState.harness) {
                captureHarness(this._agentState.sessionId, this._agentState.harness, !!this._agentState.running);
            }
            for (const [cid, run] of this._agentRunMap().entries()) {
                if (run && run.harness) captureHarness(cid, run.harness, true);
            }
            for (const w of this._agentWatcherMap().values()) {
                if (!w || !w.chatId) continue;
                const rec = ensureEntry(w.chatId);
                const meta = this._agentResolveTargetMeta('', w.sessionId);
                rec.watches.push({
                    watch_id: w.id,
                    session_id: w.sessionId,
                    session_name: meta.sessionName || w.sessionId,
                    device_name: meta.deviceName || '',
                    events: Array.from(w.events || []),
                    pattern: w.patternRaw || undefined,
                    once: !!w.once,
                    check_interval_ms: w.checkIntervalMs || 0,
                    timeout_ms: w.timeoutMs || 0,
                    note: w.note || '',
                });
            }
            for (const c of this._agentSessionCronMap().values()) {
                if (!c || !c.chatId) continue;
                const rec = ensureEntry(c.chatId);
                rec.crons.push({
                    cron_id: c.id,
                    mode: c.mode,
                    cron: c.cronRaw || undefined,
                    interval_ms: c.intervalMs || undefined,
                    delay_ms: c.delayMs || undefined,
                    max_runs: c.maxRuns,
                    run_count: c.runCount,
                    note: c.note || '',
                });
            }
            const entries = Array.from(byChat.values()).filter(
                (e) => e.was_running || e.goal || e.watches.length > 0 || e.crons.length > 0
            );
            const winKey = this._agentWindowStateKey();
            const now = Date.now();
            const maxAgeMs = 24 * 60 * 60 * 1000;
            let byWindow = {};
            try {
                const raw = localStorage.getItem('omt_agent_recovery_v1');
                const prev = raw ? JSON.parse(raw) : null;
                if (prev && prev.by_window && typeof prev.by_window === 'object' && !Array.isArray(prev.by_window)) {
                    for (const [k, slot] of Object.entries(prev.by_window)) {
                        if (slot && Array.isArray(slot.entries) && slot.entries.length
                            && (!slot.updated_at || now - slot.updated_at <= maxAgeMs)) {
                            byWindow[k] = slot;
                        }
                    }
                } else if (prev && Array.isArray(prev.entries) && prev.entries.length
                    && (!prev.updated_at || now - prev.updated_at <= maxAgeMs)) {
                    byWindow.__legacy__ = { updated_at: prev.updated_at || now, entries: prev.entries };
                }
            } catch (_) { byWindow = {}; }

            if (entries.length) {
                byWindow[winKey] = { updated_at: now, entries };
            } else {
                delete byWindow[winKey];
            }

            if (!Object.keys(byWindow).length) {
                localStorage.removeItem('omt_agent_recovery_v1');
            } else {
                localStorage.setItem('omt_agent_recovery_v1', JSON.stringify({
                    version: 2,
                    updated_at: now,
                    by_window: byWindow,
                }));
            }
        } catch (_) { /* best effort */ }
    }

    _agentPersistOnExit() {
        this._agentSaveUiState();
        void this._agentSaveDraftNow();
        this._agentSaveRecoverySnapshot();
    }

    async _agentRestoreSessionOnInit() {
        if (this._agentInitRestored || this._agentInitRestoring) return;
        this._agentInitRestoring = true;
        try {
            const ui = this._agentPendingRestoreUi || this._agentReadUiState();
            this._agentPendingRestoreUi = null;
            if (ui && ui.sidebarTab === 'schedules') {
                this._agentSwitchSidebarTab('schedules');
            }
            const lastId = ui && ui.lastSessionId;
            if (lastId && !this._agentState.sessionId) {
                if ((this._agentState.sessions || []).some((m) => m.id === lastId)) {
                    await this._agentSwitchSession(lastId);
                } else {
                    // Graceful fallback when the previously bound Osan session no
                    // longer exists: keep the window clean instead of hijacking an
                    // unrelated session, and tell the user clearly.
                    await this._agentRestoreDraftFor('__new__');
                    const missingLabel = (ui && ui.lastSessionTitle) || lastId;
                    this._agentInitRestored = true;
                    this._agentSaveUiState();
                    this.showToast?.(
                        this._agentT('agent_session_restore_missing', { name: missingLabel }),
                        5000,
                    );
                }
            } else if (!this._agentState.sessionId) {
                await this._agentRestoreDraftFor('__new__');
            }
        } finally {
            this._agentInitRestored = true;
            this._agentInitRestoring = false;
        }
        setTimeout(() => {
            if (typeof window === 'undefined') return;
            void this._agentRecoverInterruptedSessions();
        }, 1500);
    }

    async _agentRecoverInterruptedSessions() {
        if (this._agentRecoveryAttempted) return;
        this._agentRecoveryAttempted = true;
        if (!this._agentActiveProfile()) return;
        let snap = null;
        try {
            const raw = localStorage.getItem('omt_agent_recovery_v1');
            snap = raw ? JSON.parse(raw) : null;
        } catch (_) { snap = null; }
        if (!snap || typeof snap !== 'object') return;
        const now = Date.now();
        const maxAgeMs = 24 * 60 * 60 * 1000;
        const winKey = this._agentWindowStateKey();
        let rawEntries = [];
        if (snap.by_window && typeof snap.by_window === 'object' && !Array.isArray(snap.by_window)) {
            const remaining = {};
            for (const [k, slot] of Object.entries(snap.by_window)) {
                if (!slot || !Array.isArray(slot.entries) || !slot.entries.length) continue;
                if (slot.updated_at && now - slot.updated_at > maxAgeMs) continue;
                if (k === winKey || k === '__legacy__') {
                    rawEntries.push(...slot.entries);
                } else {
                    remaining[k] = slot;
                }
            }
            try {
                if (Object.keys(remaining).length) {
                    localStorage.setItem('omt_agent_recovery_v1', JSON.stringify({
                        version: 2,
                        updated_at: now,
                        by_window: remaining,
                    }));
                } else {
                    localStorage.removeItem('omt_agent_recovery_v1');
                }
            } catch (_) {}
        } else if (Array.isArray(snap.entries) && snap.entries.length) {
            if (!snap.updated_at || now - snap.updated_at <= maxAgeMs) {
                rawEntries = snap.entries;
            }
            try { localStorage.removeItem('omt_agent_recovery_v1'); } catch (_) {}
        } else {
            return;
        }
        if (!rawEntries.length) return;

        const knownIds = new Set((this._agentState && this._agentState.sessions || []).map((m) => m.id));
        const targets = rawEntries.filter((e) => e && e.chat_id && knownIds.has(e.chat_id));
        if (!targets.length) return;

        for (const rec of targets) {
            const lines = [
                '[event: session_interrupted_recovery] The Oh My Term window restarted or reloaded (omtn launch / omta update) and interrupted this Osan session.',
            ];
            if (rec.interrupted_at) {
                lines.push('Interrupted at: ' + new Date(rec.interrupted_at).toISOString());
            }
            if (rec.was_running) {
                lines.push('Status before interruption: an active turn was in progress and was terminated by the reload.');
            }
            if (rec.goal && rec.goal.text) {
                lines.push('Active /goal before interruption: ' + rec.goal.text);
            }
            const payload = {
                was_running: !!rec.was_running,
                goal: rec.goal || null,
                dropped_watches: rec.watches || [],
                dropped_crons: rec.crons || [],
            };
            lines.push('<tool_output source="event" untrusted="true">');
            lines.push(JSON.stringify(payload, null, 2));
            lines.push('</tool_output>');
            lines.push(
                'In-memory watches and session crons do not survive a reload. Please inspect the current status of the relevant sessions (acp_session_read / terminal_read / page_session_read), re-register any watch_subscribe (preserving events, timeout_ms, and check_interval_ms) or cron_create entries that are still needed, and continue your active goal / interrupted task without repeating completed side effects.'
            );
            const promptText = lines.join('\n');
            if (this._agentState && this._agentState.sessionId === rec.chat_id && this._agentState.harness) {
                this._agentDeliverEventPrompt(rec.chat_id, promptText, rec.chat_id, 'session_interrupted_recovery');
            } else {
                if (this._agentState && !this._agentState.sessionId) {
                    const opened = await this._agentSwitchSession(rec.chat_id);
                    if (opened) {
                        this._agentDeliverEventPrompt(rec.chat_id, promptText, rec.chat_id, 'session_interrupted_recovery');
                    }
                } else {
                    this._agentDeliverEventPrompt(rec.chat_id, promptText, rec.chat_id, 'session_interrupted_recovery');
                }
            }
        }
    }
