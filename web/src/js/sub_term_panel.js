    // --- Companion Terminal panel for Agent (ACP) sessions ---
    //
    // Rides directly on the parent Agent session's already-authenticated E2EE
    // transport (`sub_term_*` JSON commands over ACP input + seq=0 ephemeral
    // events over ACP output), so opening is instant with zero re-auth and zero
    // main-sidebar / Split-View-cell pollution. Wide/Split views render a
    // draggable/resizable floating panel (mirroring files_panel.js); narrow
    // viewports switch cleanly into a full-pane overlay with a back button.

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

    _getOrCreateSubTermInstance(sessionId) {
        const entry = this.terminals?.[sessionId];
        if (!entry) return null;
        if (entry._subTerm) return entry._subTerm;

        const root = document.createElement('div');
        root.className = 'sub-term-instance';

        const termWrap = document.createElement('div');
        termWrap.className = 'sub-term-xterm';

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
            exitBar,
            exitMsg,
            term: null,
            fitAddon: null,
            resizeObserver: null,
            fitRaf: 0,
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
            pendingTimer: null,
            lastCols: 0,
            lastRows: 0,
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
            const term = new TermCtor({
                ...opts,
                fontSize: fontSize || opts.fontSize || 13,
                scrollback: Math.min(Number(opts.scrollback) || 2000, 3000),
            });
            let fitAddon = null;
            if (FitCtor) {
                fitAddon = new FitCtor();
                term.loadAddon(fitAddon);
            }
            if (WebLinksCtor) {
                try {
                    term.loadAddon(new WebLinksCtor((_ev, uri) => {
                        const sb = window.__omtShellBridge;
                        if (sb && typeof sb.openExternalUrl === 'function') {
                            sb.openExternalUrl(window, this._shellInfo, { url: uri });
                        } else if (typeof window.open === 'function') {
                            window.open(uri, '_blank', 'noopener');
                        }
                    }));
                } catch (_) {}
            }
            term.onData((data) => {
                if (!inst.ready || inst.exited) return;
                this._sendSubTermInput(sessionId, data);
            });
            inst.term = term;
            inst.fitAddon = fitAddon;
        }

        if (typeof ResizeObserver === 'function') {
            inst.resizeObserver = new ResizeObserver(() => {
                this._scheduleSubTermFit(sessionId);
            });
            inst.resizeObserver.observe(termWrap);
        }

        entry._subTerm = inst;
        return inst;
    }

    _mountSubTermTerminal(inst) {
        if (!inst?.term || inst._xtermOpened) return;
        inst.term.open(inst.termWrap);
        inst._xtermOpened = true;
    }

    _scheduleSubTermFit(sessionId) {
        const inst = this.terminals?.[sessionId]?._subTerm;
        if (!inst || !inst.term || !inst._xtermOpened) return;
        if (inst.fitRaf) cancelAnimationFrame(inst.fitRaf);
        inst.fitRaf = requestAnimationFrame(() => {
            inst.fitRaf = 0;
            this._fitSubTermNow(sessionId);
        });
    }

    _fitSubTermNow(sessionId) {
        const inst = this.terminals?.[sessionId]?._subTerm;
        if (!inst || !inst.term || !inst._xtermOpened) return { cols: 80, rows: 24 };
        if (inst.termWrap.offsetWidth <= 0 || inst.termWrap.offsetHeight <= 0) {
            return { cols: inst.lastCols || 80, rows: inst.lastRows || 24 };
        }
        try {
            inst.fitAddon?.fit();
        } catch (_) {}
        const cols = Math.max(20, Math.min(400, Number(inst.term.cols) || 80));
        const rows = Math.max(6, Math.min(200, Number(inst.term.rows) || 24));
        if (inst.ready && !inst.exited && (cols !== inst.lastCols || rows !== inst.lastRows)) {
            inst.lastCols = cols;
            inst.lastRows = rows;
            this._sendSubTermCommand(sessionId, { op: 'sub_term_resize', cols, rows });
        }
        return { cols, rows };
    }

    _flushPendingSubTermText(inst) {
        if (!inst || !inst.pendingText || !inst.ready || inst.exited) return;
        const text = inst.pendingText;
        inst.pendingText = null;
        if (inst.pendingTimer) {
            clearTimeout(inst.pendingTimer);
            inst.pendingTimer = null;
        }
        const isMultiline = /[\r\n]/.test(text);
        const bracketed = Boolean(inst.term?.modes?.bracketedPasteMode);
        const payload = isMultiline && bracketed ? `\x1b[200~${text}\x1b[201~` : text;
        this._sendSubTermInput(inst.sid, payload);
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
    }

    _requestSubTermOpen(sessionId, { restart = false, attempt = 0 } = {}) {
        const entry = this.terminals?.[sessionId];
        const inst = entry?._subTerm;
        if (!entry || !inst) return false;
        this._clearSubTermOpenTimers(inst);
        const dims = this._fitSubTermNow(sessionId);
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
        els.panel.classList.remove('collapsed');
        this._subTermPanelCollapsed = false;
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
        this._syncSubTermCollapseLabel(els);
        this._syncSubTermMaximizeLabel(els);
        this._updateSubTermPanelTitle(els, sid);
        this._mountSubTermTerminal(inst);

        if (!this._subTermPanelSessions) this._subTermPanelSessions = new Set();
        this._subTermPanelSessions.add(sid);

        if (!inst.ready || inst.exited || inst.needsResync || opts.restart) {
            this._requestSubTermOpen(sid, { restart: Boolean(opts.restart) });
        } else {
            this._fitSubTermNow(sid);
        }
        if (opts.focus !== false) {
            requestAnimationFrame(() => {
                this._fitSubTermNow(sid);
                try { inst.term?.focus(); } catch (_) {}
            });
        }
        this._syncViewTabs?.();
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
            }
            if (opts.focus !== false) {
                requestAnimationFrame(() => {
                    this._fitSubTermNow(sid);
                    try { inst.term?.focus(); } catch (_) {}
                });
            }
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
        }
        if (opts.focus !== false) {
            requestAnimationFrame(() => {
                this._fitSubTermNow(sid);
                try { inst.term?.focus(); } catch (_) {}
            });
        }
        this._renderSplitChrome?.();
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
            els.inst.root.remove();
        }
        els.panel.remove();
        if (this._splitView && this._activeSubTermSessionId === sid) {
            this._activeSubTermSessionId = null;
            const next = Array.from(view.subTermPanels.values()).at(-1);
            if (next) this._focusSplitSubTermPanel(next);
        }
    }

    closeSubTermPanel(sessionId = this._activeSubTermSessionId) {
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
        this._subTermPanelCollapsed = false;
        this._subTermPanelPreMaxGeom = null;
        this._restoreSubTermCollapseHeight();
        const panel = document.getElementById('subTermPanel');
        const body = document.getElementById('subTermPanelBody');
        if (body) body.replaceChildren();
        if (panel) {
            panel.style.display = 'none';
            panel.classList.remove('collapsed', 'maximized', 'narrow-fullscreen');
        }
        this._syncViewTabs?.();
    }

    _hideSubTermPanelForSessionSwitch() {
        this._subTermPanelOpen = false;
        this._subTermPanelCollapsed = false;
        this._subTermPanelPreMaxGeom = null;
        this._restoreSubTermCollapseHeight();
        const panel = document.getElementById('subTermPanel');
        const body = document.getElementById('subTermPanelBody');
        if (body) body.replaceChildren();
        if (panel) {
            panel.style.display = 'none';
            panel.classList.remove('collapsed', 'maximized', 'narrow-fullscreen');
        }
    }

    restartSubTerm(sessionId = this._activeSubTermSessionId || this.currentSessionId) {
        const sid = sessionId || this.currentSessionId;
        if (!sid) return;
        this.openSubTermPanel({ sessionId: sid, restart: true, focus: true });
    }

    stopSubTerm(sessionId = this._activeSubTermSessionId || this.currentSessionId) {
        const sid = sessionId || this.currentSessionId;
        if (!sid) return;
        this._sendSubTermCommand(sid, { op: 'sub_term_close' });
        const inst = this.terminals?.[sid]?._subTerm;
        if (inst) {
            this._clearSubTermOpenTimers(inst);
            inst.openedOnce = false;
            inst.opening = false;
            inst.needsResync = false;
            inst.ready = false;
            inst.exited = false;
            inst.hasReceivedOutput = false;
            inst.pendingText = null;
            inst.exitBar.hidden = true;
            try { inst.term?.reset(); } catch (_) {}
        }
        this.closeSubTermPanel(sid);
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
                const els = this._subTermPanelEls(sessionId);
                if (els) this._updateSubTermPanelTitle(els, sessionId);
                if (ev.replay_b64 && !inst.hasReceivedOutput) {
                    const bytes = this._subTermDecodeBase64(ev.replay_b64);
                    if (bytes.length) {
                        inst.hasReceivedOutput = true;
                        inst.term?.write(bytes);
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
            case 'sub_term_output': {
                if (ev.data_b64) {
                    const bytes = this._subTermDecodeBase64(ev.data_b64);
                    if (bytes.length) {
                        inst.hasReceivedOutput = true;
                        inst.term?.write(bytes);
                    }
                }
                if (inst.pendingText && inst.ready) {
                    if (inst.pendingTimer) clearTimeout(inst.pendingTimer);
                    inst.pendingTimer = setTimeout(() => this._flushPendingSubTermText(inst), 40);
                }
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
                this._clearSubTermOpenTimers(inst);
                inst.openedOnce = false;
                inst.opening = false;
                inst.needsResync = false;
                inst.ready = false;
                inst.exited = false;
                inst.hasReceivedOutput = false;
                inst.pendingText = null;
                inst.exitBar.hidden = true;
                try { inst.term?.reset(); } catch (_) {}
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

    sendTextToSubTerm(sessionId, rawText, anchor = null) {
        const sid = sessionId || this.currentSessionId;
        const cleaned = String(rawText || '').replace(/[\r\n]+$/, '');
        if (!sid || !cleaned) return false;
        const ok = this.openSubTermPanel({ sessionId: sid, focus: true, anchor });
        if (!ok) return false;
        const inst = this.terminals?.[sid]?._subTerm;
        if (!inst) return false;
        if (inst.ready && !inst.exited) {
            inst.pendingText = cleaned;
            this._flushPendingSubTermText(inst);
        } else {
            inst.pendingText = cleaned;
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
        try { inst.term?.dispose(); } catch (_) {}
        inst.root.remove();
        delete entry._subTerm;
    }

    _restoreSubTermCollapseHeight(els = this._subTermPanelEls()) {
        const panel = els?.panel;
        const state = els?.sid ? els : this;
        if (!state._subTermPanelPreCollapseHeight) return;
        if (panel) panel.style.height = state._subTermPanelPreCollapseHeight;
        state._subTermPanelPreCollapseHeight = null;
    }

    toggleSubTermPanelCollapse() {
        const els = this._subTermPanelEls();
        const panel = els?.panel;
        if (!panel || panel.classList.contains('narrow-fullscreen')) return;
        const state = els.sid ? els : this;
        state._subTermPanelCollapsed = !state._subTermPanelCollapsed;
        panel.classList.toggle('collapsed', state._subTermPanelCollapsed);
        if (state._subTermPanelCollapsed) {
            if (panel.style.height) {
                state._subTermPanelPreCollapseHeight = panel.style.height;
                panel.style.height = '';
            }
        } else {
            panel.style.height = state._subTermPanelPreCollapseHeight || '';
            state._subTermPanelPreCollapseHeight = null;
            this._clampSubTermPanelPosition(els);
            this._scheduleSubTermFit(els.sid || this._activeSubTermSessionId);
        }
        this._syncSubTermCollapseLabel(els);
    }

    toggleSubTermPanelMaximize() {
        const els = this._subTermPanelEls();
        const panel = els?.panel;
        if (!panel || panel.classList.contains('narrow-fullscreen')) return;
        const state = els.sid ? els : this;
        if (panel.classList.contains('collapsed')) this.toggleSubTermPanelCollapse();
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
        this._scheduleSubTermFit(els.sid || this._activeSubTermSessionId);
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

    _syncSubTermCollapseLabel(els = this._subTermPanelEls()) {
        const btn = els?.panel?.querySelector('[data-act="sub-term-collapse"]');
        if (!btn) return;
        const state = els.sid ? els : this;
        const key = state._subTermPanelCollapsed ? 'files_panel_expand' : 'files_panel_collapse';
        const label = this._subTermT(key, state._subTermPanelCollapsed ? 'Expand' : 'Collapse');
        btn.setAttribute('aria-label', label);
        btn.setAttribute('title', label);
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
                this._scheduleSubTermFit(els.sid || this._activeSubTermSessionId);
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
