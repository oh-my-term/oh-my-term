    // --- Sidebar ---
    toggleSidebar() {
        const split = this._splitView;
        if (split) {
            if (split.cellPick) this._splitCancelCellPick(split);
            else this._splitSetSessionsOpen(split, split.sessionsWindow.hidden);
            return;
        }
        // Desktop / wide Normal View keeps the sidebar permanently pinned open.
        if (!this.isNarrowViewport()) {
            this.sidebarCollapsed = false;
            document.getElementById('sidebar')?.classList.remove('collapsed');
            return;
        }
        // Opening the drawer moves focus off the terminal: any live
        // long-press selection (and its handles/menu) must go with it.
        this._hideTerminalSelectionOverlay?.();
        // 移动端侧栏全屏遮盖也会 CSS 隐藏软键盘 — 按键 hold 一并终止,
        // 防止泄漏的 repeat 把 \r 打进之后切回的 session。
        this.cancelKeyboardHolds?.();
        this.sidebarCollapsed = !this.sidebarCollapsed;
        document.getElementById('sidebar').classList.toggle('collapsed', this.sidebarCollapsed);
        this._syncNormalWorkspaceTabs?.();
        if (this.isNarrowViewport()) {
            // Full-width drawer: toggle terminal visibility via body class
            document.body.classList.toggle('mobile-sidebar-open', !this.sidebarCollapsed);
        } else {
            // Desktop: show/hide backdrop
            document.getElementById('sidebarBackdrop').style.display = 'none';
            // Restore saved width when expanding
            if (!this.sidebarCollapsed) this._loadSidebarWidth();
        }
        this._syncSidebarDrawerOrder?.();
        if (this.sidebarCollapsed) this._peerClosePopup?.();
        else if (this._activeTab === 'peers') this.openPeersTab?.();
        // Refit terminal after sidebar toggle
        setTimeout(() => {
            this._syncTerminalAreaGeometry?.();
            this._requestTerminalFit(this.currentSessionId, 'sidebar-toggle');
        }, 250);
    }

    // --- Mobile keys / Soft Keyboard v3 ---
    // 键盘实现是独立组件 soft_keyboard.js(window.__omtSoftKeyboard,host 契约
    // 见该文件头);这里只做 TerminalApp 集成:host 适配器 + 外部入口委托。
    // standalone 迭代用 make kb-harness 生成的单页(同源切片,无需完整环境)。
    _kb = null;

    _kbHost() {
        return {
            isMobile: () => this.isMobile,
            t: this.t?.bind(this),
            canSend: () => {
                if (this._ephemeralShell?.isOpen?.()) return this._ephemeralShell.isActive();
                const subSid = this._activeSubTermInputSessionId?.();
                if (subSid) {
                    const entry = this.terminals?.[subSid];
                    const inst = entry?._subTerm;
                    return !!(entry?.ws && entry.ws.readyState === WebSocket.OPEN && inst?.ready && !inst.exited);
                }
                return !!(this.ws && this.ws.readyState === WebSocket.OPEN)
                    && !this.terminals[this.currentSessionId]?.isAcp;
            },
            send: (seq) => {
                if (this._ephemeralShell?.isOpen?.()) return this._ephemeralShell.sendInput(seq);
                const subSid = this._activeSubTermInputSessionId?.();
                if (subSid) return this._sendSubTermInput?.(subSid, seq);
                return this._sendInput(this.currentSessionId, seq);
            },
            clipboardPasteTarget: () => {
                if (this._ephemeralShell?.isOpen?.()) {
                    return text => Boolean(this._ephemeralShell?.pasteText?.(text));
                }
                const subSid = this._activeSubTermInputSessionId?.();
                if (subSid) {
                    return text => Boolean(this._pasteToSubTerm?.(subSid, text));
                }
                const sid = this.currentSessionId;
                const entry = this.terminals[sid];
                const ws = entry?.ws;
                return text => {
                    if (!entry?.term?.paste || !ws || ws.readyState !== WebSocket.OPEN
                        || sid !== this.currentSessionId || this.terminals[sid] !== entry || entry.ws !== ws) return false;
                    entry.term.paste(text);
                    return true;
                };
            },
            registerPopupEscape: (popup, close) => this._registerPopupEscape(popup, close),
            isFloatingKeyboard: () => !!this._floatingKeyboard,
            normalFloatingKeyboardMode: () => this._splitView ? null : this._normalKeyboardFloats(),
            toggleNormalFloatingKeyboard: () => this._toggleNormalFloatingKeyboard(),
            keyboardExpansionChanged: expanded => this._rememberKeyboardExpansion(expanded),
            readClipboardText: () => {
                const bridge = globalThis.__omtShellBridge;
                if (bridge?.isShellMode?.(this._shellInfo)) return bridge.readClipboardText?.(window, this._shellInfo);
            },
            confirmClearClipboard: () => this.showConfirm(
                this.t('kb_clipboard_clear_title'), this.t('kb_clipboard_clear_body'), this.t('clear')),
            requestFit: (reason) => {
                if (this._ephemeralShell?.isOpen?.()) {
                    this._ephemeralShell._scheduleFit?.();
                    return;
                }
                const subSid = this._activeSubTermInputSessionId?.();
                if (subSid) {
                    if (this._floatingKeyboard && reason === 'soft-keyboard') this._positionFloatingKeyboard();
                    else this._scheduleSubTermFit?.(subSid);
                    return;
                }
                if (this._floatingKeyboard && reason === 'soft-keyboard') this._positionFloatingKeyboard();
                else this._requestTerminalFit(this.currentSessionId, reason);
            },
            syncGeometry: () => this._syncTerminalAreaGeometry?.(),
            syncNativeViewport: () => this._syncNativeKeyboardViewport(),
            inputSuppressed: () => {
                if (this._ephemeralShell?.isOpen?.()) return false;
                // Reason, not boolean: 'freeze' may collapse an open IME,
                // 'selection' must not (see soft_keyboard.js _syncInputMode).
                const subSid = this._activeSubTermInputSessionId?.();
                if (subSid && this.terminals?.[subSid]?._subTerm?.frozen) return 'freeze';
                if (!subSid && (this._frozen || this.terminals[this.currentSessionId]?.splitFrozen)) return 'freeze';
                if (this._longPressSelecting === true
                    || document.getElementById('terminalSelectionMenu')
                    // The menu's X hides the menu but keeps the selection
                    // handles and the output freeze; input must stay
                    // suppressed until that selection is cleared.
                    || document.querySelector('.term-sel-handle')
                    || document.querySelector('[data-terminal-link-chooser]')) return 'selection';
                return false;
            },
            forEachTextarea: (fn) => {
                if (this._ephemeralShell?.isOpen?.()) {
                    const ephTa = this._ephemeralShell.getTextarea?.();
                    if (ephTa) fn(ephTa);
                    return;
                }
                Object.entries(this.terminals).forEach(([sid, entry]) => {
                    if (entry?.isAcp) {
                        const subTa = entry._subTerm?.termInner?.querySelector?.('textarea');
                        if (subTa) fn(subTa);
                        return;
                    }
                    if (this._splitView && sid !== this.currentSessionId) return;
                    const ta = entry.el && entry.el.querySelector('textarea');
                    if (ta) fn(ta);
                });
            },
            focusTerminal: () => {
                if (this._ephemeralShell?.isOpen?.()) {
                    this._ephemeralShell.term?.focus?.();
                    return;
                }
                const subSid = this._activeSubTermInputSessionId?.();
                if (subSid) {
                    this.terminals?.[subSid]?._subTerm?.term?.focus?.();
                    return;
                }
                if (this.term) this.term.focus();
            },
            // scrub 量化单位:真实 cell 像素宽(与 long_press_helpers 同源
            // 的 dimensions 链,逐级回退;全失败 → undefined,组件回退 22px)
            cursorCellWidth: () => {
                const subSid = this._activeSubTermInputSessionId?.();
                const targetTerm = this._ephemeralShell?.isOpen?.()
                    ? this._ephemeralShell.term
                    : (subSid ? this.terminals?.[subSid]?._subTerm?.term : this.term);
                const d = targetTerm?._core?._renderService?.dimensions;
                const w = d?.css?.cell?.width ?? d?.actualCellWidth ?? d?.cellWidth;
                return (typeof w === 'number' && w > 0) ? w : undefined;
            },
            // ▲ 展开键"系统键盘"动作(短按默认或长按二选一):收起软键盘并
            // 聚焦 textarea 唤起原生 IME
            switchToNativeKeyboard: () => this.switchToNativeKeyboard(),
            confirmDeletePinyinPhrase: (phrase) => this.showConfirm(
                this.t('kb_ime_delete_title'), this.t('kb_ime_delete_message', { phrase }), this.t('delete')),
            jsArg: (v) => this.jsArg(v),
        };
    }

    setupMobileKeys(floating = false) {
        const { SoftKeyboard, lookupPinyin } = globalThis.__omtSoftKeyboard || {};
        if (!SoftKeyboard) return;
        if (!this._kb) this._kb = new SoftKeyboard(this._kbHost(), lookupPinyin);
        this._kb.setup({ floating });
    }

    _normalKeyboardFloats() {
        if (this._normalKeyboardFloating != null) return this._normalKeyboardFloating;
        try { return localStorage.getItem('omt_normal_keyboard_floating') === '1'; }
        catch (_) { return false; }
    }

    _toggleNormalFloatingKeyboard() {
        if (this._splitView) return;
        this._setNormalFloatingKeyboard(!this._normalKeyboardFloats());
    }

    _setNormalFloatingKeyboard(floating) {
        this._normalKeyboardFloating = floating;
        try {
            if (floating) localStorage.setItem('omt_normal_keyboard_floating', '1');
            else localStorage.removeItem('omt_normal_keyboard_floating');
        } catch (_) {}
        for (const control of document.querySelectorAll('[data-act="set-normal-floating-keyboard"]')) {
            control.checked = floating;
        }
        if (this._splitView) return;
        this._updateSoftKeyboardVisibility();
        if (this._lastAndroidInsets) this._applyAndroidInsets(this._lastAndroidInsets);
        this._requestTerminalFit(this.currentSessionId, 'keyboard-mode');
    }

    _syncNormalFloatingKeyboard(show) {
        if (this._splitView) return;
        if (!this._normalKeyboardFloats()) {
            this._unmountFloatingKeyboard(false);
            if (show) {
                let expanded = false;
                try { expanded = localStorage.getItem('omt_docked_keyboard_expanded') === '1'; } catch (_) {}
                if (expanded) this._kb?.expandSoftKeyboard();
                else this.collapseSoftKeyboard();
            }
            return;
        }
        if (show && !this._floatingKeyboard) this._mountFloatingKeyboard();
        this._setFloatingKeyboardVisible(show);
    }

    _readFloatingKeyboardState() {
        try {
            const saved = JSON.parse(localStorage.getItem('omt_floating_keyboard'));
            const { x, y } = saved?.position || {};
            const { width, keyHeight } = saved?.size || {};
            return {
                expanded: saved?.expanded === true,
                position: Number.isFinite(x) && Number.isFinite(y) ? { x, y } : null,
                size: Number.isFinite(width) && width > 0 && Number.isFinite(keyHeight)
                    ? { width, keyHeight: Math.max(22, Math.min(54, keyHeight)) } : null,
            };
        } catch (_) {
            return { expanded: false };
        }
    }

    _saveFloatingKeyboardState(state) {
        try { localStorage.setItem('omt_floating_keyboard', JSON.stringify(state)); } catch (_) {}
    }

    _rememberKeyboardExpansion(expanded) {
        const floating = this._floatingKeyboard;
        if (!floating) {
            if (!this._splitView) {
                try { localStorage.setItem('omt_docked_keyboard_expanded', expanded ? '1' : '0'); } catch (_) {}
            }
            return;
        }
        if (floating.panel.hidden || floating.state.expanded === expanded) return;
        floating.state.expanded = expanded;
        this._saveFloatingKeyboardState(floating.state);
        if (!floating.view && this._lastAndroidInsets?.imeVisible) this._applyAndroidInsets(this._lastAndroidInsets);
    }

    _mountFloatingKeyboard(view = null) {
        if (this._floatingKeyboard) return;
        const keyboard = document.getElementById('softKeyboard');
        const area = document.getElementById('terminalArea');
        if (!keyboard || !area) return;
        this.setupMobileKeys(true);
        const state = view ? (view.keyboardState ||= this._readFloatingKeyboardState())
            : this._readFloatingKeyboardState();
        const home = document.createComment('docked keyboard');
        keyboard.before(home);
        const panel = this._splitElement('section', 'floating-keyboard');
        panel.hidden = true;
        panel.setAttribute('aria-label', this.t('settings_softkb_tab'));
        const grip = this._splitToolbarIconButton('drag', 'split_keyboard_drag', () => {},
            'floating-keyboard-control floating-keyboard-grip');
        const close = this._splitToolbarIconButton('close', view ? 'close' : 'kb_dock_keyboard',
            () => view ? this._splitToggleKeyboard() : this._toggleNormalFloatingKeyboard(),
            'floating-keyboard-control floating-keyboard-close');
        close.addEventListener('touchend', event => {
            const touch = event.changedTouches[0];
            if (event.touches.length || !touch || !close.contains(document.elementFromPoint(touch.clientX, touch.clientY))) return;
            event.preventDefault();
            close.click();
        }, { passive: false });
        panel.append(keyboard, grip, close);
        area.append(panel);
        const observer = new ResizeObserver(() => this._positionFloatingKeyboard());
        this._floatingKeyboard = { view, state, panel, home, observer };
        this.collapseSoftKeyboard();
        observer.observe(panel);
        const save = () => this._saveFloatingKeyboardState(state);
        this._dragFloatingPanel(grip, panel, position => {
            state.position = position;
            this._positionFloatingKeyboard();
        }, save);
        for (const edge of ['left', 'right']) {
            const handle = this._splitElement('div', 'floating-keyboard-resize');
            handle.dataset.edge = edge;
            handle.title = this.t('split_keyboard_resize');
            panel.append(handle);
            let startKeyHeight;
            let keyRows;
            handle.addEventListener('pointerdown', () => {
                startKeyHeight = state.size?.keyHeight ?? 30;
                keyRows = Math.max(1, Math.round(keyboard.scrollHeight / (startKeyHeight + 2)));
            });
            this._dragFloatingPanel(handle, panel, (_, size, origin) => {
                const bounds = this._floatingKeyboardBounds(view, panel);
                const fromLeft = edge === 'left';
                const delta = size.width - origin.width;
                const width = origin.width + (fromLeft ? -delta : delta);
                const limit = fromLeft ? origin.right - (bounds.left + bounds.gap)
                    : bounds.right - bounds.gap - origin.left;
                const keyHeight = startKeyHeight + (size.height - origin.height) / keyRows;
                state.size = {
                    width: Math.min(limit, Math.max(220, width)),
                    keyHeight: Math.max(22, Math.min(54, keyHeight)),
                };
                this._positionFloatingKeyboard({ ...origin, fromLeft });
            }, save);
        }
    }

    _unmountFloatingKeyboard(collapse = true) {
        const floating = this._floatingKeyboard;
        if (!floating) return;
        if (!floating.panel.hidden) this._saveFloatingKeyboardState(floating.state);
        floating.panel.hidden = true;
        floating.observer.disconnect();
        this.cancelKeyboardHolds();
        if (collapse) this.collapseSoftKeyboard();
        this._floatingKeyboard = null;
        const keyboard = document.getElementById('softKeyboard');
        keyboard.classList.remove('is-ime-docked');
        floating.home.replaceWith(keyboard);
        floating.panel.remove();
    }

    _setFloatingKeyboardVisible(visible) {
        const floating = this._floatingKeyboard;
        if (!floating) return;
        const wasHidden = floating.panel.hidden;
        floating.panel.hidden = !visible;
        if (!visible && !wasHidden) {
            this.cancelKeyboardHolds();
            this.collapseSoftKeyboard();
        } else if (visible && wasHidden && floating.state.expanded) {
            this._kb?.expandSoftKeyboard();
        }
        this._syncFloatingKeyboardIme(this._lastAndroidInsets?.imeVisible);
        this._positionFloatingKeyboard();
    }

    _syncFloatingKeyboardIme(imeVisible) {
        const floating = this._floatingKeyboard;
        if (!floating || floating.view) return false;
        const docked = this._shellInfo?.platform === 'android'
            && imeVisible === true && !floating.state.expanded && !floating.panel.hidden;
        if (docked === !!floating.dockedForIme) return docked;
        const keyboard = document.getElementById('softKeyboard');
        floating.dockedForIme = docked;
        floating.panel.classList.toggle('is-ime-docked', docked);
        keyboard.classList.toggle('is-ime-docked', docked);
        if (docked) floating.home.after(keyboard);
        else floating.panel.prepend(keyboard);
        return docked;
    }

    _floatingKeyboardBounds(view, panel) {
        const area = panel.parentElement.getBoundingClientRect();
        const content = view ? view.grid.parentElement.getBoundingClientRect() : area;
        const viewport = window.visualViewport;
        const offsetX = viewport?.offsetLeft || 0;
        const offsetY = viewport?.offsetTop || 0;
        const imeBottom = parseFloat(getComputedStyle(document.documentElement)
            .getPropertyValue('--omt-ime-bottom')) || 0;
        return {
            left: Math.max(area.left, offsetX) - area.left,
            right: Math.min(area.right, offsetX + (viewport?.width || window.innerWidth)) - area.left,
            top: Math.max(content.top, offsetY) - area.top + 29,
            bottom: Math.min(content.bottom, offsetY + (viewport?.height || window.innerHeight),
                window.innerHeight - imeBottom) - area.top - 16,
            gap: 8,
        };
    }

    _positionFloatingKeyboard(anchor) {
        const floating = this._floatingKeyboard;
        if (!floating || floating.panel.hidden || floating.dockedForIme) return;
        const { view, state, panel } = floating;
        const bounds = this._floatingKeyboardBounds(view, panel);
        const { top, bottom, gap } = bounds;
        const availableWidth = bounds.right - bounds.left - 2 * gap;
        const fits = availableWidth >= 180 && bottom - top >= 60;
        panel.style.visibility = fits ? '' : 'hidden';
        if (!fits) return;
        const defaultWidth = Math.min(560, Math.round(availableWidth * .9));
        const width = state.size?.width ?? defaultWidth;
        const compact = view ? view.geometry.compact : window.innerWidth <= 640;
        const fullWidth = compact && width >= availableWidth - 1;
        const inset = fullWidth ? 0 : gap;
        const left = bounds.left + inset;
        const right = bounds.right - inset;
        panel.classList.toggle('edge-to-edge', fullWidth);
        panel.style.width = (fullWidth ? right - left : Math.min(availableWidth, width)) + 'px';
        panel.style.maxHeight = (bottom - top) + 'px';
        panel.style.setProperty('--soft-key-height', (state.size?.keyHeight ?? 30) + 'px');
        const maxX = right - panel.offsetWidth;
        const maxY = bottom - panel.offsetHeight;
        const anchoredX = anchor?.fromLeft ? anchor.right - panel.offsetWidth : anchor?.left;
        const x = Math.max(left, Math.min(maxX, anchoredX ?? state.position?.x ?? maxX));
        const y = Math.max(top, Math.min(maxY, anchor?.top ?? state.position?.y ?? maxY));
        if (anchor) state.position = { x, y };
        panel.style.left = x + 'px';
        panel.style.top = y + 'px';
        panel.style.right = 'auto';
        panel.style.bottom = 'auto';
    }

    adjustMobileFont() {
        if (!this.isMobile || !this.term) return;
        // Window resize also fires for the IME on some Android WebViews.
        // Keep the user's font size so that notification cannot resize PTY.
        const fontSize = this._readSessionFontSize?.(this.currentSessionId) ?? this._readFontSettings().fontSize;
        if (this.term.options.fontSize !== fontSize) {
            this.term.options.fontSize = fontSize;
            this._requestTerminalFit(this.currentSessionId, 'mobile-font');
        }
    }

    // modifiers 状态由组件持有;terminal.js 等读 this.modifiers.* 保持不变
    get modifiers() {
        return this._kb ? this._kb.modifiers : { ctrl: false, alt: false, shift: false, fn: false, caps: false };
    }

    // --- 委托:body.html 静态按钮 / 其他 fragment 调用的键盘入口 ---
    sendSoftKey(key) { this._kb?.sendSoftKey(key); }
    sendCtrlKey(key) { this._kb?.sendCtrlKey(key); }
    toggleModifier(mod) { this._kb?.toggleModifier(mod); }
    toggleSoftKeyboard() { this._kb?.toggleSoftKeyboard(); }
    // ▲ 展开键短按入口:按键盘设置(_expandNative)分流软键盘/系统键盘
    expandKeyAction() { this._kb?.expandKeyAction(); }
    collapseSoftKeyboard() { this._kb?.collapseSoftKeyboard(); }
    // 切 session/隐藏键盘时清除待选拼音和按键连发，避免旧输入落到新会话。
    cancelKeyboardHolds() { this._kb?.cancelAllHolds?.(); }
    toggleSymbolLayer() { this._kb?.toggleSymbolLayer(); }
    toggleSettingsPanel() { this._kb?.toggleSettingsPanel(); }
    clearModifiers() { this._kb?.clearModifiers(); }
    _syncAllInputModes() { this._kb?._syncAllInputModes(); }
    // terminal.js 的 composition-cleanup 路径按 textarea 粒度同步(移动端/mac 桌面)
    _syncInputMode(textarea) { this._kb?._syncInputMode(textarea); }
    _terminalSoftInputSuppressed() { return this._kb ? this._kb._terminalSoftInputSuppressed() : false; }

    // Collapse the soft keyboard and open the system keyboard.
    switchToNativeKeyboard() {
        this._kb?.collapseSoftKeyboard();
        // Remove inputmode block and focus textarea to trigger Android KB.
        // readOnly must go too: a leftover readOnly=true from soft-input
        // suppression keeps the IME closed even with inputmode cleared.
        const ta = this._ephemeralShell?.isOpen?.()
            ? this._ephemeralShell.getTextarea?.()
            : (this.term && this.terminals[this.currentSessionId]?.el?.querySelector('textarea'));
        if (ta) {
            if (ta.readOnly) ta.readOnly = false;
            ta.setAttribute('inputmode', '');
            // preventScroll (xterm's own term.focus() does this too):
            // a bare focus() can make WKWebView scroll the input into
            // view on its own — a second, unsynchronized layout actor
            // during keyboard shows (gitea #10).
            ta.focus({ preventScroll: true });
        }
    }

    // --- Snippet Panel 入口(静态按钮与动态渲染的 onclick 都走这里) ---
    toggleSnippetPanel() { this._kb?.toggleSnippetPanel(); }
    toggleSortMode() { this._kb?.toggleSortMode(); }
    startAddSnippet() { this._kb?.startAddSnippet(); }
    startEditSnippet(id) { this._kb?.startEditSnippet(id); }
    saveSnippet() { this._kb?.saveSnippet(); }
    cancelSnippetForm() { this._kb?.cancelSnippetForm(); }
    deleteSnippet(id) { this._kb?.deleteSnippet(id); }
    pinSnippet(id) { this._kb?.pinSnippet(id); }
    sendSnippet(id) { this._kb?.sendSnippet(id); }
    insertSnippetChar(text) { this._kb?.insertSnippetChar(text); }
    setFlickGesture(on) { this._kb?.setFlickGesture(on); }
    setHaptic(on) { this._kb?.setHaptic(on); }
    setExpandNative(on) { this._kb?.setExpandNative(on); }
    setLpDelay(ms) { this._kb?.setLpDelay(ms); }
    setScrubGain(gain) { this._kb?.setScrubGain(gain); }
    setSlopGain(gain) { this._kb?.setSlopGain(gain); }

    // data-act handlers for the snippet panel rendered by soft_keyboard.js.
    // Registered from app.js _dataActTables(); lives next to the _kb
    // delegators above. data-arg-id is re-coerced with Number() so a
    // hostile stored id cannot smuggle attributes (R13b).
    _dataActSoftKeyboard() {
        return {
            click: {
                'snippet-send': (el) => this.sendSnippet(Number(el.getAttribute('data-arg-id'))),
                'snippet-pin': (el) => this.pinSnippet(Number(el.getAttribute('data-arg-id'))),
                'snippet-edit': (el) => this.startEditSnippet(Number(el.getAttribute('data-arg-id'))),
                'snippet-delete': (el) => this.deleteSnippet(Number(el.getAttribute('data-arg-id'))),
                // 键盘设置面板的分段选项(kbSettingsPanel,body.html 静态标记)
                'set-lp-delay': (el) => this.setLpDelay(Number(el.getAttribute('data-arg-ms'))),
                'set-scrub-speed': (el) => this.setScrubGain(Number(el.getAttribute('data-arg-scale'))),
                'set-scrub-slop': (el) => this.setSlopGain(Number(el.getAttribute('data-arg-gain'))),
            },
            change: {
                'set-haptic': (el) => this.setHaptic(el.checked),
                'set-expand-native': (el) => this.setExpandNative(el.checked),
                'set-normal-floating-keyboard': (el) => this._setNormalFloatingKeyboard(el.checked),
            },
            contextmenu: {
                'snippet-handle': (el, ev) => { ev.preventDefault(); ev.stopPropagation(); },
            },
        };
    }
