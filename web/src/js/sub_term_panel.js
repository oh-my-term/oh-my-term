    // --- Companion Terminal panel for Agent (ACP) sessions ---
    //
    // Rides directly on the parent Agent session's already-authenticated E2EE
    // transport (`sub_term_*` JSON commands over ACP input + seq=0 ephemeral
    // events over ACP output), so opening is instant with zero re-auth and zero
    // main-sidebar / Split-View-cell pollution. Wide/Split views render a
    // draggable/resizable floating panel (mirroring files_panel.js); narrow
    // viewports switch cleanly into a full-pane overlay with a back button.

    _ensureSubTermClientId() {
        if (!this._subTermClientId) {
            this._subTermClientId = 'st-' + Math.random().toString(36).slice(2, 10);
        }
        return this._subTermClientId;
    }

    _subTermPanelAvailable() {
        if (this._splitView) return true;
        if (this._shellInfo?.desktop_shell === false && this.isNarrowViewport?.()) return false;
        try {
            return window.innerWidth >= 1024 && window.innerHeight >= 600;
        } catch (e) {
            return true;
        }
    }

    _splitSubTermPanel(sid = this._activeSubTermSessionId) {
        const view = this._splitView;
        if (!view?.subTermPanels) return null;
        return sid ? view.subTermPanels.get(sid) || null : null;
    }

    _subTermSessionFromEl(el) {
        if (this._splitView && el) {
            for (const [k, els] of (this._splitView.subTermPanels || [])) {
                if (els.panel?.contains(el)) return k;
            }
        }
        return this._activeSubTermSessionId || this.currentSessionId;
    }

    _subTermDialogHost(sid = this._activeSubTermSessionId) {
        const inst = this.terminals?.[sid]?._subTerm;
        return inst?.root?.isConnected && inst.root.closest('.sub-term-panel-body') ? inst.root : null;
    }

    _subTermPanelEls(sid = this._activeSubTermSessionId) {
        if (this._splitView) return this._splitSubTermPanel(sid) || null;
        const panel = document.getElementById('subTermPanel');
        const body = document.getElementById('subTermPanelBody');
        if (!panel || !body) return null;
        return {
            panel,
            body,
            header: document.getElementById('subTermPanelHeader'),
            title: document.getElementById('subTermPanelTitle'),
        };
    }

    _subTermT(key, fallback, vars) {
        if (typeof this.t === 'function') {
            const val = this.t(key, vars);
            if (val && val !== key) return val;
        }
        if (!fallback) return key;
        if (!vars) return fallback;
        return String(fallback).replace(/\{(\w+)\}/g, (_, k) => (k in vars ? String(vars[k]) : `{${k}}`));
    }

    _subTermEncodeBase64(str) {
        const bytes = new TextEncoder().encode(String(str || ''));
        let bin = '';
        for (let i = 0; i < bytes.length; i++) bin += String.fromCharCode(bytes[i]);
        return btoa(bin);
    }

    _subTermDecodeBase64(b64) {
        if (!b64) return new Uint8Array(0);
        try {
            const bin = atob(b64);
            const out = new Uint8Array(bin.length);
            for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
            return out;
        } catch (_) {
            return new Uint8Array(0);
        }
    }

    _activeSubTermInputSessionId() {
        if (this._splitView) {
            const sid = this._activeSubTermSessionId;
            if (!sid || !this._splitView.subTermPanels?.has(sid)) return null;
            const front = this._splitView.subTermPanels.get(sid);
            if (front?.panel?.classList.contains('files-panel-front')) return sid;
            return null;
        }
        if (this._subTermPanelOpen && this._activeSubTermSessionId
            && this._activeSubTermSessionId === this.currentSessionId
            && this._isAcpSession?.(this.currentSessionId)) {
            return this._activeSubTermSessionId;
        }
        return null;
    }

    _sendSubTermCommand(sessionId, cmd) {
        const entry = this.terminals?.[sessionId];
        if (!entry?.acpView || typeof entry.acpView.sendCommand !== 'function') return false;
        return entry.acpView.sendCommand(cmd);
    }

    _sendSubTermInput(sessionId, text) {
        if (!text) return false;
        return this._sendSubTermCommand(sessionId, {
            op: 'sub_term_input',
            data_b64: this._subTermEncodeBase64(text),
        });
    }

    _pasteToSubTerm(sessionId, text) {
        const entry = this.terminals?.[sessionId];
        const inst = entry?._subTerm;
        if (!inst || !inst.ready || inst.exited || entry?.ws?.readyState !== WebSocket.OPEN) return false;
        const str = String(text || '');
        if (!str) return false;
        const isMultiline = /[\r\n]/.test(str);
        const bracketed = Boolean(inst.term?.modes?.bracketedPasteMode);
        const payload = isMultiline && bracketed ? `\x1b[200~${str}\x1b[201~` : str;
        return this._sendSubTermInput(sessionId, payload) !== false;
    }

    _getOrCreateSubTermInstance(sessionId) {
        const entry = this.terminals?.[sessionId];
        if (!entry) return null;
        if (entry._subTerm) return entry._subTerm;

        const root = document.createElement('div');
        root.className = 'sub-term-instance';

        const termWrap = document.createElement('div');
        termWrap.className = 'sub-term-xterm';

        const termInner = document.createElement('div');
        termInner.className = 'sub-term-xterm-inner';
        termWrap.appendChild(termInner);

        const frozenBadge = document.createElement('span');
        frozenBadge.className = 'split-frozen-badge';
        frozenBadge.textContent = this._subTermT('frozen', 'Frozen');
        frozenBadge.title = this._subTermT('split_frozen_hint', 'Output frozen — click Freeze again to resume');
        frozenBadge.setAttribute('role', 'status');
        frozenBadge.hidden = true;
        termWrap.appendChild(frozenBadge);

        const mismatchBtn = document.createElement('button');
        mismatchBtn.type = 'button';
        mismatchBtn.className = 'term-size-sync-btn';
        mismatchBtn.style.cssText = 'position:absolute;top:8px;right:8px;z-index:60;display:none;align-items:center;gap:4px;pointer-events:auto;';
        mismatchBtn.setAttribute('data-i18n-title', 'term_size_sync_btn_title');
        mismatchBtn.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(
            '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" style="width:12px;height:12px;vertical-align:middle"><path d="M21 12a9 9 0 01-15.5 6.2"/><path d="M3 12a9 9 0 0115.5-6.2"/><path d="M18 2v4h-4"/><path d="M6 22v-4h4"/></svg><span data-i18n="term_size_sync_btn_label"></span>'
        );
        termWrap.appendChild(mismatchBtn);
        this._applyI18n?.(mismatchBtn);
        mismatchBtn.addEventListener('click', () => this.reassertSubTermSize(sessionId));

        const exitBar = document.createElement('div');
        exitBar.className = 'sub-term-exit-bar';
        exitBar.hidden = true;
        const exitMsg = document.createElement('span');
        exitMsg.className = 'sub-term-exit-msg';
        const restartBtn = document.createElement('button');
        restartBtn.type = 'button';
        restartBtn.className = 'header-btn sub-term-exit-restart-btn';
        restartBtn.textContent = this._subTermT('sub_term_restart', 'Restart Shell');
        restartBtn.addEventListener('click', () => this.restartSubTerm(sessionId));
        exitBar.append(exitMsg, restartBtn);

        root.append(termWrap, exitBar);

        const inst = {
            sid: sessionId,
            root,
            termWrap,
            termInner,
            frozenBadge,
            mismatchBtn,
            exitBar,
            exitMsg,
            term: null,
            fitAddon: null,
            canvasAddon: null,
            rendererKind: 'dom',
            resizeObserver: null,
            fitRaf: 0,
            layoutWaitRaf: 0,
            openedOnce: false,
            opening: false,
            needsResync: false,
            openWatchdog: null,
            openHintTimer: null,
            openRetryCount: 0,
            ready: false,
            exited: false,
            hasReceivedOutput: false,
            pendingText: null,
            pendingSubmit: false,
            pendingTimer: null,
            lastCols: 0,
            lastRows: 0,
            remoteCols: 0,
            remoteRows: 0,
            frozen: false,
            frozenBuffer: [],
            inputbox: null,
            inputboxDraft: '',
            _selectionEntry: null,
            _linkDisposables: [],
            cwd: entry.acpView?.cwd || '',
        };

        const TermCtor = typeof Terminal === 'function' ? Terminal : (typeof window !== 'undefined' && window.Terminal);
        const FitCtor = (typeof FitAddon !== 'undefined' && FitAddon?.FitAddon)
            || (typeof window !== 'undefined' && window.FitAddon?.FitAddon)
            || null;
        const WebLinksCtor = (typeof WebLinksAddon !== 'undefined' && WebLinksAddon?.WebLinksAddon)
            || (typeof window !== 'undefined' && window.WebLinksAddon?.WebLinksAddon)
            || null;

        if (TermCtor) {
            const opts = typeof this._terminalOptions === 'function'
                ? this._terminalOptions(sessionId)
                : { cursorBlink: true, fontSize: 13 };
            const fontSize = typeof this._readSessionFontSize === 'function'
                ? this._readSessionFontSize(sessionId, opts.fontSize)
                : opts.fontSize;
            if (opts.theme?.background) {
                termWrap.style.setProperty('--term-instance-background', opts.theme.background);
            }
            const openExternal = (uri) => {
                const sb = window.__omtShellBridge;
                if (sb && typeof sb.openExternalUrl === 'function') {
                    sb.openExternalUrl(window, this._shellInfo, { url: uri });
                } else if (typeof window.open === 'function') {
                    window.open(uri, '_blank', 'noopener');
                }
            };
            const pathLinks = typeof window !== 'undefined' && window.__omtTerminalPathLinks;
            const openTerminalFileLink = (uri) => {
                const path = pathLinks?.terminalFileLinkPath?.(uri);
                if (path) pathLinks.navigateTerminalPath(this, path, sessionId);
            };
            const term = new TermCtor({
                ...opts,
                fontSize: fontSize || opts.fontSize || 13,
                scrollback: Math.min(Number(opts.scrollback) || 2000, 3000),
                // Route OSC 8 hyperlinks through the same shell bridge / path handler
                // as the main terminal; otherwise xterm's default window.open() is
                // swallowed by omtn's navigation guard.
                linkHandler: {
                    allowNonHttpProtocols: true,
                    activate: (event, uri) => {
                        if (event && (event.ctrlKey || event.metaKey)) {
                            if (/^https?:/i.test(uri)) openExternal(uri);
                            else openTerminalFileLink(uri);
                        }
                    },
                },
            });
            let fitAddon = null;
            if (FitCtor) {
                fitAddon = new FitCtor();
                term.loadAddon(fitAddon);
            }
            const urlRegex = window.__omtTerminalRuntime?.WEB_LINKS_URL_REGEX;
            const selectionText = typeof window !== 'undefined' && window.__omtTerminalSelectionText;
            if (selectionText && typeof term.registerLinkProvider === 'function') {
                try {
                    const disp = term.registerLinkProvider(selectionText.terminalSelectionLinkProvider(term, () => ({
                        paragraphWrap: false,
                        ...(urlRegex ? { urlRegex } : {}),
                    }), openExternal));
                    if (disp) inst._linkDisposables.push(disp);
                } catch (_) {}
            } else if (WebLinksCtor) {
                try {
                    term.loadAddon(new WebLinksCtor((ev, uri) => {
                        if (!ev || ev.ctrlKey || ev.metaKey) openExternal(uri);
                    }, urlRegex ? { urlRegex } : undefined));
                } catch (_) {}
            }
            if (pathLinks?.terminalPathLinkProvider && typeof term.registerLinkProvider === 'function') {
                try {
                    const disp = term.registerLinkProvider(pathLinks.terminalPathLinkProvider(this, term, sessionId));
                    if (disp) inst._linkDisposables.push(disp);
                } catch (_) {}
            }
            term.onData((data) => {
                if (!inst.ready || inst.exited || inst.frozen) return;
                this._sendSubTermInput(sessionId, data);
            });
            inst.term = term;
            inst.fitAddon = fitAddon;
        }

        if (typeof ResizeObserver === 'function') {
            inst.resizeObserver = new ResizeObserver(() => {
                this._scheduleSubTermFit(sessionId);
            });
            inst.resizeObserver.observe(termInner);
        }

        entry._subTerm = inst;
        return inst;
    }

    _mountSubTermTerminal(inst) {
        if (!inst?.term) return;
        if (!inst._xtermOpened) {
            void inst.termInner.offsetHeight;
            inst.term.open(inst.termInner);
            inst._xtermOpened = true;
            const browserCaps = window.__omtTerminalBrowser;
            const CanvasCtor = window.CanvasAddon?.CanvasAddon || null;
            const selected = browserCaps?.chooseTerminalRenderer
                ? browserCaps.chooseTerminalRenderer({
                    userAgent: (typeof navigator !== 'undefined' && navigator.userAgent) || '',
                    hasCanvasAddon: Boolean(CanvasCtor),
                    isSoftwareGpu: Boolean(browserCaps.detectSoftwareGpu?.()),
                    shellInfo: this._shellInfo || null,
                })
                : { rendererKind: 'dom', useCanvasAddon: false };
            inst.rendererKind = selected.rendererKind;
            if (selected.useCanvasAddon && CanvasCtor) {
                try {
                    inst.canvasAddon = new CanvasCtor();
                    inst.term.loadAddon(inst.canvasAddon);
                } catch (_) {
                    try { inst.canvasAddon?.dispose(); } catch (__) {}
                    inst.canvasAddon = null;
                    inst.rendererKind = 'dom';
                }
            }
            this._wireSubTermInteractions(inst);
        } else {
            this._restoreSubTermRenderer(inst);
        }
    }

    _wireSubTermInteractions(inst) {
        if (!inst?.term || inst._interactionsWired) return;
        inst._interactionsWired = true;
        const sid = inst.sid;
        const app = this;
        const parentEntry = () => app.terminals?.[sid];
        const subEntry = {
            sessionId: sid,
            isSubTerm: true,
            term: inst.term,
            el: inst.termInner,
            get ws() { return parentEntry()?.ws || null; },
            get ended() { return Boolean(parentEntry()?.ended); },
            get userDetached() { return Boolean(parentEntry()?.userDetached); },
            get paywallDetached() { return Boolean(parentEntry()?.paywallDetached); },
            get e2eReady() { return Boolean(parentEntry()?.e2eReady); },
            get wsConfirmed() { return Boolean(parentEntry()?.wsConfirmed); },
            get deviceOffline() { return Boolean(parentEntry()?.deviceOffline); },
            get splitFrozen() { return inst.frozen; },
            set splitFrozen(v) { inst.frozen = Boolean(v); },
        };
        inst._selectionEntry = subEntry;
        this._patchDomRendererSelectionClear?.(inst.term);
        this._initLongPressSelection?.(subEntry);
        this._initDesktopSelectionMenu?.(subEntry);
        this._initSelectionCopyKeys?.(subEntry);
        const pasteFile = typeof window !== 'undefined' && window.__omtPasteFile;
        const hostClipboardTakeover = typeof pasteFile?.needsPasteKeydownTakeover === 'function'
            && pasteFile.needsPasteKeydownTakeover((typeof navigator !== 'undefined' && navigator.userAgent) || '');
        let hostPastePending = false;
        inst.termInner.addEventListener('paste', (e) => {
            const pEntry = parentEntry();
            if (!pEntry) return;
            if (this._handleTerminalPasteFiles?.(sid, pEntry, e.clipboardData, { subTerm: true })) {
                e.preventDefault();
                e.stopPropagation();
            } else if (hostClipboardTakeover && e.isTrusted
                && typeof window.__omtReadClipboardImage === 'function'
                && !e.clipboardData?.getData('text/plain')
                && this._pasteFileEnabledForSession?.(sid)) {
                if (hostPastePending) return;
                hostPastePending = true;
                Promise.resolve(this._pasteFilesFromHostClipboard?.(pEntry, { subTerm: true }))
                    .finally(() => { hostPastePending = false; });
            }
        }, true);
    }

    _syncSubTermFreezeUi(sessionId = this._activeSubTermSessionId) {
        const inst = this.terminals?.[sessionId]?._subTerm;
        const frozen = Boolean(inst?.frozen);
        if (inst?.frozenBadge) {
            inst.frozenBadge.textContent = this._subTermT('frozen', 'Frozen');
            inst.frozenBadge.hidden = !frozen;
        }
        const els = this._subTermPanelEls(sessionId);
        const btn = els?.header?.querySelector('.sub-term-freeze-btn');
        if (btn) {
            this._syncFreezeButton?.(btn, frozen);
        }
        if (this._navSubTerm && (this._navSessionId || this.currentSessionId) === sessionId) {
            this._syncNavDropdown?.();
        }
    }

    _flushSubTermFrozenBuffer(sessionId) {
        const inst = this.terminals?.[sessionId]?._subTerm;
        if (!inst || inst.frozen || inst._selectionEntry?.selectionFrozen) return;
        if (!inst.frozenBuffer?.length) return;
        const buffered = inst.frozenBuffer;
        inst.frozenBuffer = [];
        for (const chunk of buffered) {
            try { inst.term?.write(chunk); } catch (_) {}
        }
        const rows = inst.term?.rows;
        if (Number.isFinite(rows) && rows > 0) {
            try { inst.term.refresh(0, rows - 1); } catch (_) {}
        }
        try { inst.term?.scrollToBottom?.(); } catch (_) {}
    }

    toggleSubTermFreeze(sessionId = this._activeSubTermSessionId || this.currentSessionId) {
        const sid = sessionId || this.currentSessionId;
        const inst = this.terminals?.[sid]?._subTerm;
        if (!inst) return false;
        inst.frozen = !inst.frozen;
        if (!inst.frozen) {
            if (inst._selectionEntry?.selectionFrozen) {
                this._setTerminalSelectionFrozen?.(inst._selectionEntry, false);
            }
            this._flushSubTermFrozenBuffer(sid);
        }
        this._syncSubTermFreezeUi(sid);
        this._syncAllInputModes?.();
        return inst.frozen;
    }

    toggleSubTermInputbox(sessionId = this._activeSubTermSessionId || this.currentSessionId) {
        const sid = sessionId || this.currentSessionId;
        const inst = this.terminals?.[sid]?._subTerm;
        if (!inst) return false;
        if (inst.inputbox && !inst.inputbox.hidden) {
            inst.inputbox.hidden = true;
            this._scheduleSubTermFit(sid);
            try { inst.term?.focus(); } catch (_) {}
            return false;
        }
        if (!inst.inputbox) {
            const form = document.createElement('form');
            form.className = 'sub-term-inputbox';
            const header = document.createElement('div');
            header.className = 'sub-term-inputbox-header';
            const title = document.createElement('span');
            title.textContent = this._subTermT('nav_inputbox', 'Inputbox');
            const closeBtn = document.createElement('button');
            closeBtn.type = 'button';
            closeBtn.className = 'files-panel-btn';
            closeBtn.textContent = '×';
            closeBtn.setAttribute('aria-label', this._subTermT('close', 'Close'));
            closeBtn.addEventListener('click', () => this.toggleSubTermInputbox(sid));
            header.append(title, closeBtn);

            const ta = document.createElement('textarea');
            ta.className = 'sub-term-inputbox-text';
            ta.placeholder = this._subTermT(
                this.isMobile ? 'inputbox_placeholder' : 'inputbox_placeholder_desktop',
                'Type command or multiline text…',
                { shortcut: this._shortcutBindings?.()?.toggle_inputbox || 'Ctrl+Alt+I' },
            );
            ta.value = inst.inputboxDraft || '';

            const footer = document.createElement('div');
            footer.className = 'sub-term-inputbox-footer';
            const vibeLabel = document.createElement('label');
            vibeLabel.className = 'sub-term-inputbox-vibe';
            const vibe = document.createElement('input');
            vibe.type = 'checkbox';
            vibe.checked = Boolean(document.getElementById('oiVibeMode')?.checked);
            const vibeSpan = document.createElement('span');
            vibeSpan.textContent = this._subTermT('inputbox_vibe', 'Vibe (auto Enter)');
            vibeLabel.append(vibe, vibeSpan);

            const sendBtn = document.createElement('button');
            sendBtn.type = 'submit';
            sendBtn.className = 'header-btn action-btn';
            sendBtn.textContent = this._subTermT('inputbox_send', 'Send');
            footer.append(vibeLabel, sendBtn);

            const resizeTa = () => {
                ta.style.height = 'auto';
                ta.style.height = Math.min(118, Math.max(48, ta.scrollHeight || 48)) + 'px';
            };
            ta.addEventListener('input', () => {
                inst.inputboxDraft = ta.value;
                resizeTa();
            });
            ta.addEventListener('keydown', (ev) => {
                if (ev.isComposing || ev.keyCode === 229) return;
                if (ev.key === 'Escape') {
                    ev.preventDefault();
                    ev.stopPropagation();
                    this.toggleSubTermInputbox(sid);
                } else if (ev.key === 'Enter' && !ev.shiftKey && (ev.ctrlKey || ev.metaKey || ev.altKey)) {
                    ev.preventDefault();
                    ev.stopPropagation();
                    form.requestSubmit();
                }
            });
            form.addEventListener('submit', (ev) => {
                ev.preventDefault();
                const text = ta.value;
                if (!text || !inst.ready || inst.exited) return;
                const { payload, bracketed } = typeof this._inputboxPayload === 'function'
                    ? this._inputboxPayload({ term: inst.term }, text, vibe.checked)
                    : { payload: text, bracketed: false };
                this._sendSubTermInput(sid, payload);
                if (bracketed || vibe.checked) this._sendSubTermInput(sid, '\r');
                ta.value = '';
                inst.inputboxDraft = '';
                resizeTa();
                try { inst.term?.focus(); } catch (_) {}
            });

            form.append(header, ta, footer);
            inst.exitBar.before(form);
            inst.inputbox = form;
            inst._inputboxTa = ta;
        }
        inst.inputbox.hidden = false;
        this._scheduleSubTermFit(sid);
        inst._inputboxTa?.focus({ preventScroll: true });
        return true;
    }

    _restoreSubTermRenderer(inst) {
        if (!inst?.term || !inst._xtermOpened) return;
        const CanvasCtor = window.CanvasAddon?.CanvasAddon || null;
        if (inst.rendererKind === 'canvas' && inst.canvasAddon && CanvasCtor) {
            try { inst.canvasAddon.dispose(); } catch (_) {}
            try {
                inst.canvasAddon = new CanvasCtor();
                inst.term.loadAddon(inst.canvasAddon);
            } catch (_) {
                try { inst.canvasAddon?.dispose(); } catch (__) {}
                inst.canvasAddon = null;
                inst.rendererKind = 'dom';
            }
        }
        const rows = inst.term.rows;
        if (Number.isFinite(rows) && rows > 0) {
            try { inst.term.refresh(0, rows - 1); } catch (_) {}
        }
        try { inst.term.scrollToBottom?.(); } catch (_) {}
    }

    _syncSubTermMismatchUi(inst) {
        if (!inst?.mismatchBtn || !inst.term) return;
        if (!inst.remoteCols || !inst.remoteRows || !inst.fitAddon?.proposeDimensions) {
            inst.mismatchBtn.style.display = 'none';
            return;
        }
        let proposed = null;
        try { proposed = inst.fitAddon.proposeDimensions(); } catch (_) {}
        if (!proposed || !proposed.cols || !proposed.rows) {
            inst.mismatchBtn.style.display = 'none';
            return;
        }
        const localCols = Math.max(20, Math.min(400, Number(proposed.cols) || 80));
        const localRows = Math.max(6, Math.min(200, Number(proposed.rows) || 24));
        const differs = Math.abs(localCols - inst.remoteCols) >= 1 || Math.abs(localRows - inst.remoteRows) >= 1;
        inst.mismatchBtn.style.display = differs ? 'inline-flex' : 'none';
    }

    _scheduleSubTermFit(sessionId, { forceLocal = false } = {}) {
        const inst = this.terminals?.[sessionId]?._subTerm;
        if (!inst || !inst.term || !inst._xtermOpened) return;
        if (forceLocal) inst._pendingForceLocalFit = true;
        if (inst.fitRaf) cancelAnimationFrame(inst.fitRaf);
        inst.fitRaf = requestAnimationFrame(() => {
            inst.fitRaf = 0;
            const force = Boolean(inst._pendingForceLocalFit);
            inst._pendingForceLocalFit = false;
            this._fitSubTermNow(sessionId, { forceLocal: force });
        });
    }

    _fitSubTermNow(sessionId, { forceLocal = false } = {}) {
        const inst = this.terminals?.[sessionId]?._subTerm;
        if (!inst || !inst.term || !inst._xtermOpened) return { cols: 80, rows: 24, measured: false };
        if (inst.termInner.offsetWidth <= 0 || inst.termInner.offsetHeight <= 0) {
            return { cols: inst.lastCols || 80, rows: inst.lastRows || 24, measured: false };
        }
        // When another window/device currently owns a foreign size, keep the
        // remote geometry so its output wraps cleanly until the user clicks
        // "Sync window size" or explicitly resizes this panel.
        if (inst.remoteCols && inst.remoteRows && !forceLocal) {
            this._syncSubTermMismatchUi(inst);
            return { cols: inst.remoteCols, rows: inst.remoteRows, measured: true };
        }
        if (forceLocal) {
            inst.remoteCols = 0;
            inst.remoteRows = 0;
            if (inst.mismatchBtn) inst.mismatchBtn.style.display = 'none';
        }
        try {
            inst.fitAddon?.fit();
        } catch (_) {}
        const cols = Math.max(20, Math.min(400, Number(inst.term.cols) || 80));
        const rows = Math.max(6, Math.min(200, Number(inst.term.rows) || 24));
        if (inst.ready && !inst.exited && (cols !== inst.lastCols || rows !== inst.lastRows)) {
            inst.lastCols = cols;
            inst.lastRows = rows;
            this._sendSubTermCommand(sessionId, {
                op: 'sub_term_resize',
                cols,
                rows,
                sender_id: this._ensureSubTermClientId(),
            });
        }
        return { cols, rows, measured: true };
    }

    reassertSubTermSize(sessionId = this._activeSubTermSessionId || this.currentSessionId) {
        const sid = sessionId || this.currentSessionId;
        const inst = this.terminals?.[sid]?._subTerm;
        if (!inst) return false;
        inst.remoteCols = 0;
        inst.remoteRows = 0;
        if (inst.mismatchBtn) inst.mismatchBtn.style.display = 'none';
        const dims = this._fitSubTermNow(sid, { forceLocal: true });
        if (inst.ready && !inst.exited) {
            inst.lastCols = dims.cols;
            inst.lastRows = dims.rows;
            this._sendSubTermCommand(sid, {
                op: 'sub_term_resize',
                cols: dims.cols,
                rows: dims.rows,
                sender_id: this._ensureSubTermClientId(),
            });
            this.refreshSubTermSnapshot(sid);
        }
        try { inst.term?.focus(); } catch (_) {}
        return true;
    }

    refreshSubTermSnapshot(sessionId = this._activeSubTermSessionId || this.currentSessionId) {
        const sid = sessionId || this.currentSessionId;
        const entry = this.terminals?.[sid];
        const inst = entry?._subTerm;
        if (!entry || !inst || entry.ws?.readyState !== WebSocket.OPEN) return false;
        const dims = this._fitSubTermNow(sid);
        inst.lastCols = dims.cols;
        inst.lastRows = dims.rows;
        this._sendSubTermCommand(sid, {
            op: 'sub_term_open',
            cols: dims.cols,
            rows: dims.rows,
            cwd: entry.acpView?.cwd || undefined,
            restart: false,
            sender_id: this._ensureSubTermClientId(),
        });
        return true;
    }

    scrollSubTerm(action, sessionId = this._activeSubTermSessionId || this.currentSessionId) {
        const sid = sessionId || this.currentSessionId;
        const inst = this.terminals?.[sid]?._subTerm;
        if (!inst?.term) return;
        const active = inst.term.buffer?.active;
        const hasScrollback = Boolean(active && active.baseY > 0);
        switch (action) {
            case 'top':
                inst.term.scrollToTop?.();
                break;
            case 'bottom':
                inst.term.scrollToBottom?.();
                break;
            case 'pgup':
                if (!hasScrollback) this._sendSubTermInput(sid, '\x1b[5~');
                else inst.term.scrollPages?.(-1);
                break;
            case 'pgdn':
                if (!hasScrollback) this._sendSubTermInput(sid, '\x1b[6~');
                else inst.term.scrollPages?.(1);
                break;
        }
    }

    sendSubTermCtrlL(sessionId = this._activeSubTermSessionId || this.currentSessionId) {
        const sid = sessionId || this.currentSessionId;
        if (!sid) return;
        this._sendSubTermInput(sid, '\x0c');
    }

    openSubTermNavDropdown(anchorEl, sessionId = null) {
        let sid = sessionId;
        if (!sid && this._splitView && anchorEl) {
            for (const [k, els] of (this._splitView.subTermPanels || [])) {
                if (els.panel?.contains(anchorEl)) {
                    sid = k;
                    break;
                }
            }
        }
        sid = sid || this._activeSubTermSessionId || this.currentSessionId;
        if (!sid) return;
        this.toggleNavDropdown?.(anchorEl, sid, false, { subTerm: true });
    }

    _flushPendingSubTermText(inst) {
        if (!inst || !inst.pendingText || !inst.ready || inst.exited) return;
        const text = inst.pendingText;
        const submit = Boolean(inst.pendingSubmit);
        inst.pendingText = null;
        inst.pendingSubmit = false;
        if (inst.pendingTimer) {
            clearTimeout(inst.pendingTimer);
            inst.pendingTimer = null;
        }
        this._pasteToSubTerm(inst.sid, text);
        if (submit) {
            this._sendSubTermInput(inst.sid, '\r');
        }
        try { inst.term?.focus(); } catch (_) {}
    }

    _showSubTermAnchorNotice(anchor, message) {
        this._hideSubTermAnchorNotice?.();
        let rect = null;
        if (anchor && typeof anchor.getBoundingClientRect === 'function') {
            const r = anchor.getBoundingClientRect();
            if (r && (r.width > 0 || r.height > 0)) rect = r;
        } else if (anchor && Number.isFinite(anchor.left) && Number.isFinite(anchor.top)) {
            rect = anchor;
        }
        if (!rect || !document.body) {
            this.showToast?.(message, 3000);
            return;
        }
        const tip = document.createElement('div');
        tip.className = 'sub-term-anchor-tip';
        tip.setAttribute('role', 'status');
        tip.textContent = message;
        document.body.appendChild(tip);
        const pad = 8;
        const tipW = tip.offsetWidth || 220;
        const tipH = tip.offsetHeight || 34;
        const vw = window.innerWidth || 1024;
        const vh = window.innerHeight || 768;
        let left = rect.left + (rect.width || 0) / 2 - tipW / 2;
        left = Math.min(Math.max(pad, left), Math.max(pad, vw - tipW - pad));
        let top = (rect.bottom ?? rect.top) + 6;
        if (top + tipH > vh - pad) {
            top = Math.max(pad, rect.top - tipH - 6);
        }
        tip.style.left = Math.round(left) + 'px';
        tip.style.top = Math.round(top) + 'px';
        const dismiss = () => this._hideSubTermAnchorNotice?.();
        const onKey = (ev) => { if (ev.key === 'Escape') dismiss(); };
        const onDown = (ev) => { if (!tip.contains(ev.target)) dismiss(); };
        const timer = setTimeout(dismiss, 3200);
        this._subTermAnchorTipCleanup = () => {
            clearTimeout(timer);
            document.removeEventListener('pointerdown', onDown, true);
            document.removeEventListener('keydown', onKey, true);
            tip.remove();
            this._subTermAnchorTipCleanup = null;
        };
        document.addEventListener('pointerdown', onDown, true);
        document.addEventListener('keydown', onKey, true);
    }

    _hideSubTermAnchorNotice() {
        if (typeof this._subTermAnchorTipCleanup === 'function') {
            this._subTermAnchorTipCleanup();
        }
    }

    _isSubTermVisible(sessionId) {
        if (this._splitView) return Boolean(this._splitView.subTermPanels?.has(sessionId));
        return Boolean(this._subTermPanelOpen && this._activeSubTermSessionId === sessionId);
    }

    _clearSubTermOpenTimers(inst) {
        if (!inst) return;
        if (inst.openWatchdog) {
            clearTimeout(inst.openWatchdog);
            inst.openWatchdog = null;
        }
        if (inst.openHintTimer) {
            clearTimeout(inst.openHintTimer);
            inst.openHintTimer = null;
        }
        if (inst.layoutWaitRaf) {
            cancelAnimationFrame(inst.layoutWaitRaf);
            inst.layoutWaitRaf = 0;
        }
    }

    _requestSubTermOpen(sessionId, { restart = false, attempt = 0, layoutWait = 0 } = {}) {
        const entry = this.terminals?.[sessionId];
        const inst = entry?._subTerm;
        if (!entry || !inst) return false;
        this._clearSubTermOpenTimers(inst);

        // Wait up to 3 animation frames if the panel has not laid out yet so the
        // PTY spawns at the true viewport size instead of 80x24 -> resize flash.
        const dims = this._fitSubTermNow(sessionId);
        if (!dims.measured && layoutWait < 3 && typeof requestAnimationFrame === 'function'
            && inst.termInner.isConnected && this._isSubTermVisible(sessionId)) {
            inst.layoutWaitRaf = requestAnimationFrame(() => {
                inst.layoutWaitRaf = 0;
                this._requestSubTermOpen(sessionId, { restart, attempt, layoutWait: layoutWait + 1 });
            });
            return true;
        }

        // Record the initial open geometry immediately so ResizeObserver / rAF
        // does not fire a redundant sub_term_resize while zsh is still printing
        // its initial prompt.
        inst.lastCols = dims.cols;
        inst.lastRows = dims.rows;
        inst.remoteCols = 0;
        inst.remoteRows = 0;
        if (inst.mismatchBtn) inst.mismatchBtn.style.display = 'none';

        inst.opening = true;
        inst.needsResync = false;
        inst.openRetryCount = attempt;
        if (restart) {
            inst.ready = false;
            inst.exited = false;
            inst.hasReceivedOutput = false;
            inst.exitBar.hidden = true;
            try { inst.term?.reset(); } catch (_) {}
        } else if (inst.exited) {
            inst.ready = false;
            inst.exited = false;
            inst.exitBar.hidden = true;
        }
        if (!inst.ready) {
            inst.openHintTimer = setTimeout(() => {
                inst.openHintTimer = null;
                if (inst.opening && !inst.ready && !inst.exited) {
                    inst.exitMsg.textContent = this._subTermT('sub_term_starting', 'Starting shell…');
                    inst.exitBar.hidden = false;
                }
            }, 400);
        }
        const scheduleRetry = (delayMs, maxAttempts) => {
            this._clearSubTermOpenTimers(inst);
            if (!inst.opening || inst.ready || inst.exited) return;
            if (attempt + 1 < maxAttempts && this._isSubTermVisible(sessionId)) {
                inst.openWatchdog = setTimeout(() => {
                    inst.openWatchdog = null;
                    if (!inst.ready && !inst.exited && this._isSubTermVisible(sessionId)) {
                        this._requestSubTermOpen(sessionId, { restart: false, attempt: attempt + 1 });
                    }
                }, delayMs);
            } else {
                inst.opening = false;
                inst.exitMsg.textContent = this._subTermT('sub_term_error', 'Failed to start companion terminal');
                inst.exitBar.hidden = false;
            }
        };
        const sent = this._sendSubTermCommand(sessionId, {
            op: 'sub_term_open',
            cols: dims.cols,
            rows: dims.rows,
            cwd: entry.acpView?.cwd || undefined,
            restart: Boolean(restart),
            sender_id: this._ensureSubTermClientId(),
        });
        if (sent === false) {
            scheduleRetry(500, 6);
            return false;
        }
        inst.openWatchdog = setTimeout(() => {
            inst.openWatchdog = null;
            if (inst.opening && !inst.ready && !inst.exited) {
                scheduleRetry(1500, 4);
            }
        }, 2500);
        if (sent && typeof sent.then === 'function') {
            sent.then((ok) => {
                if (ok === false && inst.opening && !inst.ready && !inst.exited) {
                    scheduleRetry(500, 6);
                }
            }).catch(() => {
                if (inst.opening && !inst.ready && !inst.exited) {
                    scheduleRetry(500, 6);
                }
            });
        }
        return true;
    }

    toggleSubTermPanel(sessionId = this.currentSessionId, anchor = null) {
        const sid = sessionId || this.currentSessionId;
        if (this._splitView) {
            this._splitOpenSubTerm(sid, anchor);
            return;
        }
        if (this._subTermPanelOpen && this._activeSubTermSessionId === sid) {
            this.closeSubTermPanel(sid);
        } else {
            this.openSubTermPanel({ sessionId: sid, focus: true, anchor });
        }
    }

    openSubTermPanel(opts = {}) {
        const sid = opts.sessionId || this.currentSessionId;
        if (!sid || !this._isAcpSession?.(sid)) return false;
        const entry = this.terminals?.[sid];
        if (!entry || entry.ws?.readyState !== WebSocket.OPEN) return false;
        if (entry.acpView?._omtcCapabilitiesKnown && !entry.acpView?.omtcCapabilities?.subTerm) {
            this._showSubTermAnchorNotice(
                opts.anchor || document.getElementById('viewTabSubTerm'),
                this._subTermT(
                    'sub_term_upgrade_omtc',
                    'Upgrade omtc on this device to use the companion terminal'
                ),
            );
            return false;
        }
        if (this._splitView) {
            return this._openSplitSubTermPanel(sid, opts);
        }
        const els = this._subTermPanelEls(sid);
        if (!els) return false;
        const inst = this._getOrCreateSubTermInstance(sid);
        if (!inst) return false;

        this._subTermPanelOpen = true;
        this._activeSubTermSessionId = sid;
        if (inst.root.parentNode !== els.body) {
            els.body.replaceChildren(inst.root);
        }
        const narrow = !this._subTermPanelAvailable();
        els.panel.classList.toggle('narrow-fullscreen', narrow);
        els.panel.style.display = 'flex';
        if (narrow) {
            els.panel.classList.remove('maximized');
            els.panel.style.left = '';
            els.panel.style.top = '';
            els.panel.style.right = '';
            els.panel.style.bottom = '';
            els.panel.style.width = '';
            els.panel.style.height = '';
        } else {
            this._initSubTermPanelDragOnce(els);
            this._initSubTermPanelResizeOnce(els);
            this._applySubTermPanelSize(els);
            this._clampSubTermPanelPosition(els);
        }
        this._syncSubTermMaximizeLabel(els);
        this._syncSubTermFreezeUi(sid);
        this._updateSubTermPanelTitle(els, sid);
        this._mountSubTermTerminal(inst);

        if (!this._subTermPanelSessions) this._subTermPanelSessions = new Set();
        this._subTermPanelSessions.add(sid);

        if (!inst.ready || inst.exited || inst.needsResync || opts.restart) {
            this._requestSubTermOpen(sid, { restart: Boolean(opts.restart) });
        } else {
            this._fitSubTermNow(sid);
            this._restoreSubTermRenderer(inst);
        }
        if (opts.focus !== false) {
            requestAnimationFrame(() => {
                this._fitSubTermNow(sid);
                try { inst.term?.focus(); } catch (_) {}
            });
        }
        this._syncViewTabs?.();
        this._updateSoftKeyboardVisibility?.();
        return true;
    }

    _openSplitSubTermPanel(sid, opts = {}) {
        const view = this._splitView;
        if (!view?.filesLayer || !this._splitMayOpen?.(sid) || this.terminals?.[sid]?.ws?.readyState !== WebSocket.OPEN) {
            return false;
        }
        if (!view.subTermPanels) view.subTermPanels = new Map();
        const existing = view.subTermPanels.get(sid);
        const inst = this._getOrCreateSubTermInstance(sid);
        if (!inst) return false;

        if (existing) {
            this._focusSplitSubTermPanel(existing);
            if (!inst.ready || inst.exited || inst.needsResync || opts.restart) {
                this._requestSubTermOpen(sid, { restart: Boolean(opts.restart) });
            } else {
                this._fitSubTermNow(sid);
                this._restoreSubTermRenderer(inst);
            }
            if (opts.focus !== false) {
                requestAnimationFrame(() => {
                    this._fitSubTermNow(sid);
                    try { inst.term?.focus(); } catch (_) {}
                });
            }
            this._splitSyncKeyboardMode?.();
            return true;
        }

        const template = document.getElementById('subTermPanel');
        if (!template) return false;
        const panel = template.cloneNode(true);
        panel.removeAttribute('id');
        panel.classList.remove('narrow-fullscreen');
        for (const el of panel.querySelectorAll('[id]')) el.removeAttribute('id');
        const els = {
            sid,
            inst,
            panel,
            body: panel.querySelector('.files-panel-body'),
            header: panel.querySelector('.files-panel-header'),
            title: panel.querySelector('.files-panel-title'),
        };
        els.body.replaceChildren(inst.root);
        view.filesLayer.append(panel);
        view.subTermPanels.set(sid, els);
        panel.style.display = 'flex';
        this._focusSplitSubTermPanel(els);
        this._updateSubTermPanelTitle(els, sid);
        this._syncSubTermFreezeUi(sid);
        this._initSubTermPanelDragOnce(els);
        this._initSubTermPanelResizeOnce(els);
        this._applySubTermPanelSize(els);

        const bounds = panel.parentElement.getBoundingClientRect();
        const paneHeaderHeight = view.panes.get(sid)?.header?.offsetHeight || 32;
        if (!panel.style.height && view.rows > 1) {
            const rowHeight = view.grid.clientHeight / view.rows;
            panel.style.height = Math.min(panel.offsetHeight || 360, Math.max(200, rowHeight - paneHeaderHeight - 12)) + 'px';
        }
        const offset = (((view.filePanels?.size || 0) + view.subTermPanels.size - 1) % 5) * 28;
        const width = Math.min(panel.offsetWidth || 520, Math.max(0, bounds.width - 10));
        panel.style.left = Math.max(5, bounds.width - width - 12 - offset) + 'px';
        panel.style.top = (paneHeaderHeight + 5 + offset) + 'px';
        panel.style.right = 'auto';
        this._clampSubTermPanelPosition(els);

        for (const event of ['pointerdown', 'contextmenu', 'focusin', 'wheel', 'dblclick', 'click', 'input', 'change']) {
            panel.addEventListener(event, () => this._focusSplitSubTermPanel(els), true);
        }

        this._mountSubTermTerminal(inst);
        if (!inst.ready || inst.exited || inst.needsResync || opts.restart) {
            this._requestSubTermOpen(sid, { restart: Boolean(opts.restart) });
        } else {
            this._fitSubTermNow(sid);
            this._restoreSubTermRenderer(inst);
        }
        if (opts.focus !== false) {
            requestAnimationFrame(() => {
                this._fitSubTermNow(sid);
                try { inst.term?.focus(); } catch (_) {}
            });
        }
        this._renderSplitChrome?.();
        this._splitSyncKeyboardMode?.();
        return true;
    }

    _focusSplitSubTermPanel(els) {
        const view = this._splitView;
        if (!view?.subTermPanels || view.subTermPanels.get(els.sid) !== els) return;
        this._activeSubTermSessionId = els.sid;
        view.subTermPanels.delete(els.sid);
        view.subTermPanels.set(els.sid, els);
        let order = 1;
        for (const item of (view.filePanels?.values() || [])) {
            item.panel.style.zIndex = String(order++);
            item.panel.classList.remove('files-panel-front');
        }
        for (const item of view.subTermPanels.values()) {
            item.panel.style.zIndex = String(order++);
            item.panel.classList.toggle('files-panel-front', item === els);
        }
    }

    _closeSplitSubTermPanel(sid) {
        const view = this._splitViewForSession?.(sid) || this._splitView;
        const els = view?.subTermPanels?.get(sid);
        if (!els) return;
        view.subTermPanels.delete(sid);
        if (els.inst?.root?.parentNode === els.body) {
            this._closeFileDialogs?.(els.inst.root);
            els.inst.root.remove();
        }
        els.panel.remove();
        if (this._splitView && this._activeSubTermSessionId === sid) {
            this._activeSubTermSessionId = null;
            const next = Array.from(view.subTermPanels.values()).at(-1);
            if (next) this._focusSplitSubTermPanel(next);
        }
        this._splitSyncKeyboardMode?.();
    }

    closeSubTermPanel(sessionId = this._activeSubTermSessionId) {
        if (this._navSubTerm) this.closeNavDropdown?.();
        if (this._splitView?.filesLayer) {
            this._closeSplitSubTermPanel(sessionId);
            this._renderSplitChrome?.();
            return;
        }
        const sid = sessionId || this._activeSubTermSessionId;
        this._subTermPanelOpen = false;
        if (sid && this._subTermPanelSessions) {
            this._subTermPanelSessions.delete(sid);
        }
        this._subTermPanelPreMaxGeom = null;
        const panel = document.getElementById('subTermPanel');
        const body = document.getElementById('subTermPanelBody');
        const inst = sid ? this.terminals?.[sid]?._subTerm : null;
        if (inst?.root) this._closeFileDialogs?.(inst.root);
        if (body) body.replaceChildren();
        if (panel) {
            panel.style.display = 'none';
            panel.classList.remove('maximized', 'narrow-fullscreen');
        }
        this._syncViewTabs?.();
        this._updateSoftKeyboardVisibility?.();
    }

    _hideSubTermPanelForSessionSwitch() {
        if (this._navSubTerm) this.closeNavDropdown?.();
        this._subTermPanelOpen = false;
        this._subTermPanelPreMaxGeom = null;
        const panel = document.getElementById('subTermPanel');
        const body = document.getElementById('subTermPanelBody');
        if (body) body.replaceChildren();
        if (panel) {
            panel.style.display = 'none';
            panel.classList.remove('maximized', 'narrow-fullscreen');
        }
        this._updateSoftKeyboardVisibility?.();
    }

    restartSubTerm(sessionId = this._activeSubTermSessionId || this.currentSessionId) {
        const sid = sessionId || this.currentSessionId;
        if (!sid) return;
        this.openSubTermPanel({ sessionId: sid, restart: true, focus: true });
    }

    _finalizeSubTermClosed(sid) {
        const inst = this.terminals?.[sid]?._subTerm;
        if (inst) {
            this._clearSubTermOpenTimers(inst);
            if (inst.closeWatchdog) {
                clearTimeout(inst.closeWatchdog);
                inst.closeWatchdog = null;
            }
            inst.closing = false;
            inst.openedOnce = false;
            inst.opening = false;
            inst.needsResync = false;
            inst.ready = false;
            inst.exited = false;
            inst.hasReceivedOutput = false;
            inst.pendingText = null;
            inst.pendingSubmit = false;
            inst.lastCols = 0;
            inst.lastRows = 0;
            inst.remoteCols = 0;
            inst.remoteRows = 0;
            if (inst.mismatchBtn) inst.mismatchBtn.style.display = 'none';
            if (inst._selectionEntry?.selectionFrozen) {
                this._setTerminalSelectionFrozen?.(inst._selectionEntry, false);
            }
            inst.frozen = false;
            inst.frozenBuffer = [];
            if (inst.frozenBadge) inst.frozenBadge.hidden = true;
            inst.exitBar.hidden = true;
            try { inst.term?.reset(); } catch (_) {}
        }
        this.closeSubTermPanel(sid);
    }

    stopSubTerm(sessionId = this._activeSubTermSessionId || this.currentSessionId, { force = false } = {}) {
        const sid = sessionId || this.currentSessionId;
        if (!sid) return;
        const entry = this.terminals?.[sid];
        const inst = entry?._subTerm;
        const wsOpen = entry?.ws?.readyState === WebSocket.OPEN;
        if (!force && wsOpen && inst?.ready && !inst?.exited) {
            // Optimistically close the UI immediately so network RTT never
            // delays clicking X; omtc tears down the PTY asynchronously (or
            // replies `sub_term_close_confirm` if child processes are running).
            this._sendSubTermCommand(sid, { op: 'sub_term_close', force: false });
            this._finalizeSubTermClosed(sid);
            return;
        }
        this._sendSubTermCommand(sid, { op: 'sub_term_close', force: true });
        this._finalizeSubTermClosed(sid);
    }

    _splitOpenSubTerm(sid, anchor = null) {
        if (!this._splitMayOpen?.(sid)) return;
        const panel = this._splitSubTermPanel(sid);
        if (panel && this._activeSubTermSessionId === sid) {
            this._closeSplitSubTermPanel(sid);
        } else {
            this.openSubTermPanel({ sessionId: sid, focus: true, anchor: anchor || this._splitView?.panes?.get(sid)?.subTerm });
        }
        this._renderSplitChrome?.();
    }

    _onSubTermEvent(sessionId, ev) {
        const inst = this.terminals?.[sessionId]?._subTerm;
        if (!inst || !ev) return;
        switch (ev.type) {
            case 'sub_term_transport_ready': {
                if (this._isSubTermVisible(sessionId)) {
                    if (!inst.ready || inst.needsResync) {
                        this._requestSubTermOpen(sessionId, { restart: false });
                    }
                } else if (inst.ready) {
                    inst.needsResync = true;
                }
                break;
            }
            case 'sub_term_ready': {
                this._clearSubTermOpenTimers(inst);
                inst.openedOnce = true;
                inst.opening = false;
                inst.needsResync = false;
                inst.ready = true;
                inst.exited = false;
                inst.exitBar.hidden = true;
                if (typeof ev.cwd === 'string' && ev.cwd) inst.cwd = ev.cwd;
                const evCols = Number(ev.cols) || 0;
                const evRows = Number(ev.rows) || 0;
                if (evCols > 0 && evRows > 0) {
                    inst.lastCols = evCols;
                    inst.lastRows = evRows;
                    if (inst.term && (inst.term.cols !== evCols || inst.term.rows !== evRows)) {
                        try { inst.term.resize(evCols, evRows); } catch (_) {}
                    }
                }
                const els = this._subTermPanelEls(sessionId);
                if (els) this._updateSubTermPanelTitle(els, sessionId);
                if (ev.replay_b64 && (ev.snapshot === true || ev.reused || !inst.hasReceivedOutput)) {
                    const bytes = this._subTermDecodeBase64(ev.replay_b64);
                    if (bytes.length) {
                        inst.hasReceivedOutput = true;
                        try { inst.term?.reset(); } catch (_) {}
                        inst.term?.write(bytes, () => {
                            const rows = inst.term?.rows;
                            if (Number.isFinite(rows) && rows > 0) {
                                try { inst.term.refresh(0, rows - 1); } catch (_) {}
                            }
                            try { inst.term?.scrollToBottom?.(); } catch (_) {}
                        });
                    }
                }
                if (inst.pendingText) {
                    if (ev.reused) {
                        this._flushPendingSubTermText(inst);
                    } else {
                        if (inst.pendingTimer) clearTimeout(inst.pendingTimer);
                        inst.pendingTimer = setTimeout(() => this._flushPendingSubTermText(inst), 180);
                    }
                }
                break;
            }
            case 'sub_term_resized': {
                const cols = Number(ev.cols) || 0;
                const rows = Number(ev.rows) || 0;
                if (cols <= 0 || rows <= 0) break;
                const isSelf = Boolean(ev.sender_id && ev.sender_id === this._ensureSubTermClientId());
                inst.lastCols = cols;
                inst.lastRows = rows;
                if (isSelf) {
                    inst.remoteCols = 0;
                    inst.remoteRows = 0;
                    if (inst.mismatchBtn) inst.mismatchBtn.style.display = 'none';
                    break;
                }
                inst.remoteCols = cols;
                inst.remoteRows = rows;
                if (inst.term && (inst.term.cols !== cols || inst.term.rows !== rows)) {
                    try { inst.term.resize(cols, rows); } catch (_) {}
                    try { inst.term.refresh(0, Math.max(0, rows - 1)); } catch (_) {}
                }
                this._syncSubTermMismatchUi(inst);
                break;
            }
            case 'sub_term_output': {
                if (ev.data_b64) {
                    const bytes = this._subTermDecodeBase64(ev.data_b64);
                    if (bytes.length) {
                        inst.hasReceivedOutput = true;
                        if (inst.frozen || inst._selectionEntry?.selectionFrozen) {
                            if (inst.frozenBuffer.length < 4096) inst.frozenBuffer.push(bytes);
                        } else {
                            inst.term?.write(bytes);
                        }
                    }
                }
                if (inst.pendingText && inst.ready && !inst.frozen && !inst._selectionEntry?.selectionFrozen) {
                    if (inst.pendingTimer) clearTimeout(inst.pendingTimer);
                    inst.pendingTimer = setTimeout(() => this._flushPendingSubTermText(inst), 40);
                }
                break;
            }
            case 'sub_term_close_confirm': {
                if (inst.closeWatchdog) {
                    clearTimeout(inst.closeWatchdog);
                    inst.closeWatchdog = null;
                }
                inst.closing = false;
                const procs = Array.isArray(ev.children) && ev.children.length
                    ? ev.children.join(', ')
                    : 'process';
                const title = this._subTermT('sub_term_close_confirm_title', 'Close Side Terminal?');
                const body = this._subTermT(
                    'sub_term_close_confirm_body',
                    'Running process(es) detected in this terminal ({procs}). Closing will terminate them. Continue?',
                    { procs },
                );
                const confirmBtn = this._subTermT('sub_term_stop', 'Close Terminal');
                const dialogHost = this._subTermDialogHost(sessionId);
                const ask = typeof this.showConfirm === 'function'
                    ? this.showConfirm(title, body, confirmBtn, undefined, sessionId, undefined, dialogHost)
                    : Promise.resolve(true);
                Promise.resolve(ask).then((confirmed) => {
                    if (confirmed) {
                        this.stopSubTerm(sessionId, { force: true });
                    } else if (this.terminals?.[sessionId]) {
                        this.openSubTermPanel({ sessionId, focus: true });
                    }
                });
                break;
            }
            case 'sub_term_exited': {
                this._clearSubTermOpenTimers(inst);
                inst.opening = false;
                inst.exited = true;
                inst.ready = false;
                const code = typeof ev.code === 'number' ? ev.code : 0;
                inst.exitMsg.textContent = this._subTermT('sub_term_exited_code', 'Shell exited (code {code})', { code });
                inst.exitBar.hidden = false;
                break;
            }
            case 'sub_term_closed': {
                this._finalizeSubTermClosed(sessionId);
                break;
            }
            case 'sub_term_error': {
                this._clearSubTermOpenTimers(inst);
                inst.openedOnce = false;
                inst.opening = false;
                inst.ready = false;
                inst.exitMsg.textContent = String(ev.message || this._subTermT('sub_term_error', 'Failed to start companion terminal'));
                inst.exitBar.hidden = false;
                break;
            }
        }
    }

    sendTextToSubTerm(sessionId, rawText, anchor = null, opts = null) {
        const sid = sessionId || this.currentSessionId;
        const cleaned = String(rawText || '').replace(/[\r\n]+$/, '');
        if (!sid || !cleaned) return false;
        const ok = this.openSubTermPanel({ sessionId: sid, focus: true, anchor });
        if (!ok) return false;
        const inst = this.terminals?.[sid]?._subTerm;
        if (!inst) return false;
        const submit = Boolean(opts?.submit);
        if (inst.ready && !inst.exited) {
            inst.pendingText = cleaned;
            inst.pendingSubmit = submit;
            this._flushPendingSubTermText(inst);
        } else {
            inst.pendingText = cleaned;
            inst.pendingSubmit = submit;
        }
        return true;
    }

    _removeSubTermInstance(sessionId) {
        this._closeSplitSubTermPanel?.(sessionId);
        if (this._activeSubTermSessionId === sessionId && this._subTermPanelOpen) {
            this.closeSubTermPanel(sessionId);
        }
        this._subTermPanelSessions?.delete(sessionId);
        const entry = this.terminals?.[sessionId];
        const inst = entry?._subTerm;
        if (!inst) return;
        this._clearSubTermOpenTimers(inst);
        if (inst.fitRaf) cancelAnimationFrame(inst.fitRaf);
        if (inst.pendingTimer) clearTimeout(inst.pendingTimer);
        try { inst.resizeObserver?.disconnect(); } catch (_) {}
        for (const d of (inst._linkDisposables || [])) {
            try { d?.dispose?.(); } catch (_) {}
        }
        try { inst.canvasAddon?.dispose(); } catch (_) {}
        try { inst.term?.dispose(); } catch (_) {}
        inst.root.remove();
        delete entry._subTerm;
    }

    toggleSubTermPanelMaximize() {
        const els = this._subTermPanelEls();
        const panel = els?.panel;
        if (!panel || panel.classList.contains('narrow-fullscreen')) return;
        const state = els.sid ? els : this;
        const maximizing = !panel.classList.contains('maximized');
        if (maximizing) {
            state._subTermPanelPreMaxGeom = {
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
            const g = state._subTermPanelPreMaxGeom || {};
            panel.style.left = g.left;
            panel.style.top = g.top;
            panel.style.right = g.right;
            panel.style.bottom = g.bottom;
            panel.style.width = g.width;
            panel.style.height = g.height;
            state._subTermPanelPreMaxGeom = null;
        }
        panel.classList.toggle('maximized', maximizing);
        if (!maximizing) this._clampSubTermPanelPosition(els);
        this._syncSubTermMaximizeLabel(els);
        this._scheduleSubTermFit(els.sid || this._activeSubTermSessionId, { forceLocal: true });
    }

    _syncSubTermMaximizeLabel(els = this._subTermPanelEls()) {
        const panel = els?.panel;
        const btn = panel?.querySelector('[data-act="sub-term-maximize"]');
        if (!btn) return;
        const maximized = !!(panel && panel.classList.contains('maximized'));
        const label = this._subTermT(maximized ? 'files_panel_restore' : 'files_panel_maximize', maximized ? 'Restore' : 'Maximize');
        btn.setAttribute('aria-label', label);
        btn.setAttribute('title', label);
        btn.setAttribute('aria-expanded', maximized ? 'true' : 'false');
    }

    _initSubTermPanelDragOnce(els) {
        if (!els?.sid && this._subTermPanelDragBound) return;
        if (!els?.panel || !els?.header) return;
        if (!els.sid) this._subTermPanelDragBound = true;
        els.header.addEventListener('pointerdown', (e) => {
            if (e.button !== 0 || e.target.closest('button')) return;
            if (els.panel.classList.contains('maximized') || els.panel.classList.contains('narrow-fullscreen')) return;
            const area = els.sid ? els.panel.parentElement : document.getElementById('terminalArea');
            if (!area) return;
            const areaRect = area.getBoundingClientRect();
            const rect = els.panel.getBoundingClientRect();
            const startX = e.clientX;
            const startY = e.clientY;
            const origLeft = rect.left - areaRect.left;
            const origTop = rect.top - areaRect.top;
            els.panel.style.left = origLeft + 'px';
            els.panel.style.top = origTop + 'px';
            els.panel.style.right = 'auto';
            els.panel.classList.add('dragging');
            try { els.header.setPointerCapture(e.pointerId); } catch (_) {}
            const move = (ev) => {
                const maxLeft = Math.max(0, areaRect.width - rect.width);
                const maxTop = Math.max(0, areaRect.height - Math.min(rect.height, 44));
                els.panel.style.left = Math.min(Math.max(0, origLeft + (ev.clientX - startX)), maxLeft) + 'px';
                els.panel.style.top = Math.min(Math.max(0, origTop + (ev.clientY - startY)), maxTop) + 'px';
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
    }

    _initSubTermPanelResizeOnce(els) {
        if (!els?.sid && this._subTermPanelResizeBound) return;
        if (!els?.panel) return;
        const grip = els.panel.querySelector('.files-panel-resize-grip');
        if (!grip) return;
        if (!els.sid) this._subTermPanelResizeBound = true;
        grip.addEventListener('pointerdown', (e) => {
            if (e.button !== 0 || els.panel.classList.contains('maximized') || els.panel.classList.contains('narrow-fullscreen')) return;
            const area = els.sid ? els.panel.parentElement : document.getElementById('terminalArea');
            if (!area) return;
            const areaRect = area.getBoundingClientRect();
            const rect = els.panel.getBoundingClientRect();
            els.panel.style.left = (rect.left - areaRect.left) + 'px';
            els.panel.style.top = (rect.top - areaRect.top) + 'px';
            els.panel.style.right = 'auto';
            const startX = e.clientX;
            const startY = e.clientY;
            const startW = rect.width;
            const startH = rect.height;
            els.panel.classList.add('resizing');
            try { grip.setPointerCapture(e.pointerId); } catch (_) {}
            const move = (ev) => {
                const maxW = Math.max(areaRect.right - rect.left, 320);
                const maxH = Math.max(areaRect.bottom - rect.top, 200);
                els.panel.style.width = Math.min(Math.max(startW + (ev.clientX - startX), 320), maxW) + 'px';
                els.panel.style.height = Math.min(Math.max(startH + (ev.clientY - startY), 200), maxH) + 'px';
            };
            const up = () => {
                els.panel.classList.remove('resizing');
                grip.removeEventListener('pointermove', move);
                grip.removeEventListener('pointerup', up);
                grip.removeEventListener('pointercancel', up);
                try {
                    localStorage.setItem('sub_term_panel_size', JSON.stringify({
                        w: parseFloat(els.panel.style.width) || 0,
                        h: parseFloat(els.panel.style.height) || 0,
                    }));
                } catch (_) {}
                this._scheduleSubTermFit(els.sid || this._activeSubTermSessionId, { forceLocal: true });
            };
            grip.addEventListener('pointermove', move);
            grip.addEventListener('pointerup', up);
            grip.addEventListener('pointercancel', up);
            e.preventDefault();
        });
    }

    _applySubTermPanelSize(els) {
        if (!els?.panel) return;
        let saved = null;
        try { saved = JSON.parse(localStorage.getItem('sub_term_panel_size') || 'null'); } catch (_) {}
        if (!saved || !Number.isFinite(saved.w) || !Number.isFinite(saved.h)) return;
        const area = els.sid ? els.panel.parentElement : document.getElementById('terminalArea');
        if (!area) return;
        const areaRect = area.getBoundingClientRect();
        const w = Math.min(Math.max(saved.w, 320), Math.max(areaRect.width - 24, 320));
        const h = Math.min(Math.max(saved.h, 200), Math.max(areaRect.height - 24, 200));
        els.panel.style.width = w + 'px';
        els.panel.style.height = h + 'px';
    }

    _clampSubTermPanelPosition(els = this._subTermPanelEls()) {
        if (!els?.panel || els.panel.classList.contains('maximized') || els.panel.classList.contains('narrow-fullscreen')) return;
        const area = els.sid ? els.panel.parentElement : document.getElementById('terminalArea');
        if (!area) return;
        const areaRect = area.getBoundingClientRect();
        const rect = els.panel.getBoundingClientRect();
        if (areaRect.width <= 0 || areaRect.height <= 0) return;
        const left = parseFloat(els.panel.style.left);
        const top = parseFloat(els.panel.style.top);
        if (Number.isFinite(left)) {
            els.panel.style.left = Math.min(Math.max(0, left), Math.max(0, areaRect.width - rect.width)) + 'px';
        }
        if (Number.isFinite(top)) {
            els.panel.style.top = Math.min(Math.max(0, top), Math.max(0, areaRect.height - Math.min(rect.height, 44))) + 'px';
        }
    }

    _updateSubTermPanelTitle(els = this._subTermPanelEls(), sessionId = els?.sid || this._activeSubTermSessionId) {
        if (!els?.title) return;
        const session = (this.sessions || []).find(s => s.id === sessionId);
        const name = this._splitView && session ? this._splitName(sessionId) : session
            ? (typeof this._sessionDisplayName === 'function'
                ? this._sessionDisplayName(session)
                : (session.name || session.cmd || ''))
            : '';
        const device = this._splitView && session ? ' · ' + this.getDeviceName(session.device_id) : '';
        const label = this._subTermT('sub_term_panel_title', 'Terminal') + (name ? ' — ' + name : '') + device;
        els.title.textContent = label;
        els.title.title = label;
        els.panel.setAttribute('aria-label', label);
    }
