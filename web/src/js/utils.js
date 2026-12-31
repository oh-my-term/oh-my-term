    // --- Utility ---
    escHtml(s) {
        if (s == null) return '';
        const d = document.createElement('div');
        d.textContent = String(s);
        return d.innerHTML;
    }

    escAttr(s) {
        if (s == null) return '';
        return String(s).replace(/&/g, '&amp;').replace(/"/g, '&quot;').replace(/'/g, '&#39;').replace(/</g, '&lt;').replace(/>/g, '&gt;');
    }

    jsArg(s) {
        return this.escAttr(JSON.stringify(String(s ?? '')));
    }

    // Shared icon hydrator for ALL right-click / long-press context menus.
    // Every `.ctx-item` must render with an icon + label; callers register
    // icons in <template> registries (sessionContextIcons, deviceContextIcons,
    // terminalSelectionIcons, commonContextIcons) and invoke this helper so
    // newly added menu entries cannot silently ship without an icon.
    _lookupContextMenuIcon(iconKey, templateIds) {
        if (!iconKey || typeof document === 'undefined') return null;
        const ids = Array.isArray(templateIds) && templateIds.length
            ? templateIds
            : ['sessionContextIcons', 'deviceContextIcons', 'terminalSelectionIcons', 'commonContextIcons'];
        for (const tplId of ids) {
            const content = document.getElementById(tplId)?.content;
            const icon = content?.querySelector(`[data-icon="${iconKey}"]`);
            if (icon) return icon.cloneNode(true);
        }
        return null;
    }

    _hydrateContextMenuIcons(menu, templateIds) {
        if (!menu || typeof menu.querySelectorAll !== 'function') return;
        for (const item of menu.querySelectorAll('.ctx-item')) {
            if (item.querySelector('svg')) continue;
            const key = item.dataset.iconKey || item.dataset.act || item.id || '';
            let icon = this._lookupContextMenuIcon(key, templateIds);
            if (!icon) {
                if (globalThis.__OMT_STRICT_CTX_ICONS__ === true) {
                    throw new Error(`Context menu item missing icon: "${key}" (${item.textContent?.trim() || ''})`);
                }
                icon = this._lookupContextMenuIcon('ctx-default', ['commonContextIcons']);
            }
            if (icon) item.prepend(icon);
        }
    }

    _resolveActionButtons(target) {
        if (!target) return [];
        const value = typeof target === 'function' ? target.call(this) : target;
        if (!value) return [];
        if (typeof value === 'string') return [...document.querySelectorAll(value)];
        if (Array.isArray(value)) return value.filter(Boolean);
        if (typeof value.length === 'number' && typeof value !== 'string') return [...value].filter(Boolean);
        if (typeof value === 'object' && 'disabled' in value) return [value];
        return [];
    }

    async _runExclusiveUiAction(key, options, fn) {
        if (typeof options === 'function') {
            fn = options;
            options = {};
        }
        if (!key || typeof fn !== 'function') return undefined;
        if (!this._uiActionPending) this._uiActionPending = new Map();
        const existing = this._uiActionPending.get(key);
        if (existing) return existing;

        const buttons = this._resolveActionButtons(options && options.button);
        const restore = buttons.map((btn) => ({
            btn,
            disabled: !!btn.disabled,
        }));
        restore.forEach(({ btn }) => {
            btn.disabled = true;
        });

        const pending = (async () => {
            try {
                return await fn();
            } finally {
                this._uiActionPending.delete(key);
                restore.forEach(({ btn, disabled }) => {
                    btn.disabled = disabled;
                });
            }
        })();
        this._uiActionPending.set(key, pending);
        return pending;
    }

    // ── Popup ESC router ────────────────────────────────────────────
    // User feedback (2026-10-19): with a popup open (e.g. the paste-file
    // dialog) ESC must close the popup, not fall through to the terminal
    // (xterm forwards \x1b to the PTY / eats it as selection-clear).
    // Popups REGISTER themselves while shown; one document-level CAPTURE
    // listener routes ESC to the topmost live registration. Capture beats
    // xterm's textarea handlers, and stopImmediatePropagation beats the
    // other capture listeners already on document (dropdown menus, the
    // terminal selection menu before its migration) — plain
    // stopPropagation cannot stop same-node listeners.
    _installPopupEscapeRouter() {
        if (this._popupEscapeRouterInstalled) return;
        this._popupEscapeRouterInstalled = true;
        this._popupStack = [];
        this._popupEscSwallowed = false;
        document.addEventListener('keydown', (event) => {
            if (event.key !== 'Escape') return;
            // One press, one popup: after consuming an ESC, keep swallowing
            // auto-repeat/held-key re-fires until the matching keyup, so a
            // long press cannot walk down the whole popup stack.
            if (this._popupEscSwallowed) {
                event.preventDefault();
                event.stopImmediatePropagation();
                return;
            }
            const popup = this._popupEscapeTopLive();
            if (!popup) return;
            this._popupEscSwallowed = true;
            // Consume BEFORE the callback: a callback that synchronously
            // closes the dialog and refocuses the terminal must not let
            // this same ESC continue into xterm.
            event.preventDefault();
            event.stopImmediatePropagation();
            if (popup.onEscape) popup.onEscape();
            // No onEscape: swallow only — the popup stays open (e.g. a
            // transfer in progress that ESC must not disturb).
        }, true);
        document.addEventListener('keyup', (event) => {
            if (event.key === 'Escape') this._popupEscSwallowed = false;
        }, true);
        // A swallowed ESC whose keyup happened outside the page (switch
        // apps mid-press, release there) would keep eating later ESCs —
        // blur ends the key cycle unconditionally.
        window.addEventListener('blur', () => { this._popupEscSwallowed = false; });
    }

    // Live-popup query for OTHER capture-phase consumers (the shortcut
    // recorder sits on window capture, ahead of this router): with a popup
    // open, ESC belongs to the popup, not to the recorder.
    _popupEscapeTopLive() {
        if (!this._popupStack || !this._popupStack.length) return null;
        const alive = this._popupStack.filter(p => p.element && p.element.isConnected);
        this._popupStack = alive;
        for (let i = alive.length - 1; i >= 0; i--) {
            const { element } = alive[i];
            const pane = element.closest?.('.split-pane');
            if (!pane || (pane.dataset.sessionId === this.currentSessionId && !element.closest('[hidden], [inert]'))) {
                return alive[i];
            }
        }
        return null;
    }

    // Register a SHOWN popup for ESC routing. The element only needs to be
    // the popup's root (used for liveness); visual stacking is NOT managed
    // here — the existing per-family z-index dialect stays as it is.
    // Returns an idempotent unregister every close path should call.
    _registerPopupEscape(element, onEscape) {
        this._popupStack = this._popupStack || [];
        const entry = { element, onEscape: onEscape || null };
        this._popupStack.push(entry);
        let unregistered = false;
        return () => {
            if (unregistered) return;
            unregistered = true;
            const i = this._popupStack.indexOf(entry);
            if (i >= 0) this._popupStack.splice(i, 1);
        };
    }

    // Keep Tab INSIDE an open dialog. Without this, Tab walks into the page
    // behind the overlay: the caret disappears and the dialog looks broken
    // (rename-popup report, 2026-11-16 — the page under the overlay is
    // visually covered but every control in it stays focusable).
    //
    // Order mirrors the browser's own rule — positive tabindex ascending,
    // then tabindex=0 in DOM order — so a dialog that reorders its controls
    // with explicit tabindex gets a matching trap. The listener is on
    // document (capture) because focus may already be OUTSIDE the dialog
    // when Tab is pressed (nothing focused yet); that Tab pulls it back in.
    _trapModalFocus(modal) {
        const SELECTOR = 'button:not([disabled]), input:not([disabled]), ' +
            'select:not([disabled]), textarea:not([disabled]), a[href], ' +
            '[tabindex]:not([tabindex="-1"])';
        const visible = (el) => !!(el.offsetWidth || el.offsetHeight ||
            el.getClientRects().length);
        const ordered = () => {
            const els = [...modal.querySelectorAll(SELECTOR)].filter(visible);
            const positive = els.filter((e) => e.tabIndex > 0)
                .sort((a, b) => a.tabIndex - b.tabIndex);
            const zero = els.filter((e) => e.tabIndex === 0);
            return [...positive, ...zero];
        };
        const isOpen = () => modal.isConnected && modal.style.display !== 'none';
        const onKey = (event) => {
            if (event.key !== 'Tab' || !isOpen()) return;
            const els = ordered();
            if (!els.length) return;
            const index = els.indexOf(document.activeElement);
            if (index < 0) {
                event.preventDefault();
                els[0].focus();
                return;
            }
            if (!event.shiftKey && index === els.length - 1) {
                event.preventDefault();
                els[0].focus();
            } else if (event.shiftKey && index === 0) {
                event.preventDefault();
                els[els.length - 1].focus();
            }
        };
        document.addEventListener('keydown', onKey, true);
        return () => document.removeEventListener('keydown', onKey, true);
    }

    // Transient menus (terminal selection menu z≈10010, styled dropdowns
    // z≈60) visually float ABOVE a dialog (z≈50) that opens later — the ESC
    // registry would then route to the wrong layer. A dialog opening closes
    // them first, keeping "topmost registration == topmost visual" true
    // without a full stacking-context manager.
    _dismissTransientMenusForDialog() {
        this._hideTerminalSelectionOverlay?.();
        this.closeNavDropdown?.();
        if (window.__omtDropdowns && typeof window.__omtDropdowns.closeAll === 'function') {
            window.__omtDropdowns.closeAll();
        }
    }

    _mountSessionPopup(overlay, sessionId, dialogHost) {
        if (sessionId) overlay.dataset.sessionDialogId = sessionId;
        const host = dialogHost || (sessionId && (this._splitView || sessionId !== this.currentSessionId)
            ? this._splitPane?.(sessionId)?.terminal : null);
        if (host) {
            this._placeSessionDialog(overlay, host);
        } else {
            if (sessionId && this._splitView) return false;
            this._dismissTransientMenusForDialog?.();
            document.body.appendChild(overlay);
        }
        return true;
    }

    showMessage(title, message, type = 'info', sessionId, dialogHost) {
        const ownsFocus = !sessionId || !this._splitView || this.currentSessionId === sessionId;
        const previousFocus = ownsFocus && document.activeElement;
        if (typeof this.tHtml !== 'function') {
            this.tHtml = (key) => ({
                ok: 'OK',
                cancel: 'Cancel',
                confirm: 'Confirm',
                clear: 'Clear',
                cancelled: 'Cancelled',
                progress_starting: 'Starting...',
                progress_done: 'Done',
            }[key] || key);
        }
        return new Promise(resolve => {
            const modal = document.createElement('div');
            modal.className = 'modal-overlay';
            modal.style.display = 'flex';
            const color = type === 'error' ? 'var(--omt-danger)' : type === 'success' ? 'var(--omt-accent)' : 'var(--omt-text)';
            modal.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`<div class="modal-content" role="dialog" aria-modal="true" aria-label="${this.escAttr(title)}" style="padding:24px;max-width:440px">
                <h3 style="color:${color};font-size:16px;margin:0 0 12px 0">${this.escHtml(title)}</h3>
                <p style="font-size:13px;color:var(--omt-muted);margin:0 0 16px 0">${this.escHtml(message)}</p>
                <div style="display:flex;justify-content:flex-end"><button class="modal-btn primary" id="_msgOk">${this.tHtml('ok')}</button></div>
            </div>`);
            if (sessionId && this._mountSessionPopup) {
                if (!this._mountSessionPopup(modal, sessionId, dialogHost)) return resolve(undefined);
            } else {
                if (typeof this._dismissTransientMenusForDialog === 'function') this._dismissTransientMenusForDialog();
                document.body.appendChild(modal);
            }
            // ESC closes like the OK button (popup-ESC router).
            const unreg = (typeof this._registerPopupEscape === 'function')
                ? this._registerPopupEscape(modal, () => dismiss(undefined))
                : () => {};  // bare-app rig (CDP harness): no ESC router, pre-router behavior

            let dismissed = false;
            const dismiss = (response) => {
                if (dismissed) return;
                dismissed = true;
                unreg();
                modal.remove();
                if (previousFocus?.isConnected) previousFocus.focus?.({ preventScroll: true });
                resolve(response);
                const cdp = window.__omt_cdp;
                if (cdp) {
                    if (!cdpRegistered) {
                        // Queued-but-dismissed (ESC can close a dialog whose
                        // CDP descriptor never became pending): leave the
                        // CURRENT pending alone, drop our queued registration.
                        const qi = cdp._modalQueue ? cdp._modalQueue.indexOf(cdpRegister) : -1;
                        if (qi >= 0) cdp._modalQueue.splice(qi, 1);
                    } else {
                        cdp.history.push({ type: 'message', title, message, messageType: type, response, timestamp: Date.now() });
                        if (cdp.history.length > 1000) cdp.history.splice(0, cdp.history.length - 1000);
                        cdp._dismiss = null;
                        cdp.pending = null;
                        this._emitCdpEvent('modal_dismissed', { type: 'message', title, response });
                        if (cdp._modalQueue.length > 0) {
                            const next = cdp._modalQueue.shift();
                            next();
                        }
                    }
                }
            };

            modal._closeSessionPopup = () => dismiss(undefined);
            const okBtn = modal.querySelector('#_msgOk');
            okBtn.onclick = () => dismiss(undefined);
            modal.onclick = (e) => { if (e.target === modal) dismiss(undefined); };
            modal.addEventListener?.('keydown', (event) => {
                if (event.key !== 'Tab') return;
                const buttons = [...modal.querySelectorAll('button:not([disabled])')];
                const first = buttons[0];
                const last = buttons[buttons.length - 1];
                const active = document.activeElement;
                if (event.shiftKey && (active === first || !modal.contains(active))) {
                    event.preventDefault();
                    last?.focus();
                } else if (!event.shiftKey && (active === last || !modal.contains(active))) {
                    event.preventDefault();
                    first?.focus();
                }
            });
            if (ownsFocus) okBtn.focus?.({ preventScroll: true });

            const cdpHost = window.__omt_cdp;
            let cdpRegistered = false;
            const cdpRegister = () => {
                cdpRegistered = true;
                const cdp = window.__omt_cdp;
                if (!cdp) return;
                    const descriptor = { type: 'message', title, message, messageType: type, timestamp: Date.now() };
                    cdp.pending = descriptor;
                    cdp._dismiss = dismiss;
                    this._emitCdpEvent('modal_shown', { type: 'message', title });
                    for (const waiter of cdp._modalWaiters.splice(0)) {
                        clearTimeout(waiter.timer);
                        waiter.resolve(descriptor);
                    }
            };
            if (cdpHost) {
                if (cdpHost.pending) {
                    cdpHost._modalQueue.push(cdpRegister);
                } else {
                    cdpRegister();
                }
            }
        });
    }

    // #178 R13d follow-up: the ❔ unverified-name badge opens this dialog
    // instead of triggering the row's attach. The primary action lets the
    // user confirm the current name is genuine, which re-commits it through
    // the signed-rename path so omtc signs it into signed_meta.
    showUnverifiedNameDialog(scope, reason, name) {
        const previousFocus = document.activeElement;
        return new Promise(resolve => {
            const t = (k) => (typeof this.t === 'function' ? this.t(k) : k);
            const tHtml = (k) => (typeof this.tHtml === 'function' ? this.tHtml(k) : k);
            const escAttr = (v) => (typeof this.escAttr === 'function' ? this.escAttr(v) : this.escHtml(v));
            const title = t(scope === 'session' ? 'unverified_name_title_session' : 'unverified_name_title_device');
            const detail = reason === 'no_tofu'
                ? t('device_name_unverified_no_tofu')
                : reason === 'bad_sig'
                ? t('device_name_unverified_bad_sig')
                : reason === 'record_missing'
                ? t('device_name_unverified_missing')
                : t('device_name_unverified');
            const nameRow = name
                ? `<p class="unverified-dialog-name">${this.escHtml(t('unverified_name_current_label'))}${this.escHtml(name)}</p>`
                : '';
            const modal = document.createElement('div');
            modal.className = 'modal-overlay';
            modal.style.display = 'flex';
            modal.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`<div class="modal-content" role="dialog" aria-modal="true" aria-label="${escAttr(title)}" style="padding:24px;max-width:460px">
                <h3 class="unverified-dialog-title">${this.escHtml(title)}</h3>
                ${nameRow}
                <p class="unverified-dialog-body">${this.escHtml(t('unverified_name_body'))}</p>
                <p class="unverified-dialog-detail">${this.escHtml(detail)}</p>
                <div style="display:flex;gap:8px;justify-content:flex-end">
                    <button class="modal-btn" id="_uvCancel">${tHtml('cancel')}</button>
                    <button class="modal-btn primary" id="_uvConfirm">${this.escHtml(t('unverified_name_confirm'))}</button>
                </div>
            </div>`);
            if (typeof this._dismissTransientMenusForDialog === 'function') this._dismissTransientMenusForDialog();
            document.body.appendChild(modal);

            // ESC cancels like the cancel button (popup-ESC router; codex
            // round-3 A — this family was missing from the registration).
            const unreg = (typeof this._registerPopupEscape === 'function')
                ? this._registerPopupEscape(modal, () => dismiss(null))
                : () => {};  // bare-app rig (CDP harness): no ESC router

            let dismissed = false;
            const dismiss = (response) => {
                if (dismissed) return;
                dismissed = true;
                unreg();
                modal.remove();
                if (previousFocus?.isConnected) previousFocus.focus?.({ preventScroll: true });
                resolve(response);
                const cdp = window.__omt_cdp;
                if (cdp) {
                    if (!cdpRegistered) {
                        // Queued-but-dismissed (ESC can close a dialog whose
                        // CDP descriptor never became pending): leave the
                        // CURRENT pending alone, drop our queued registration.
                        const qi = cdp._modalQueue ? cdp._modalQueue.indexOf(cdpRegister) : -1;
                        if (qi >= 0) cdp._modalQueue.splice(qi, 1);
                    } else {
                        cdp.history.push({ type: 'confirm', title, response, timestamp: Date.now() });
                        if (cdp.history.length > 1000) cdp.history.splice(0, cdp.history.length - 1000);
                        cdp._dismiss = null;
                        cdp.pending = null;
                        this._emitCdpEvent('modal_dismissed', { type: 'confirm', title, response });
                        if (cdp._modalQueue.length > 0) {
                            const next = cdp._modalQueue.shift();
                            next();
                        }
                    }
                }
            };

            modal.querySelector('#_uvConfirm').onclick = () => dismiss('confirm');
            const cancelBtn = modal.querySelector('#_uvCancel');
            cancelBtn.onclick = () => dismiss(null);
            modal.onclick = (e) => { if (e.target === modal) dismiss(null); };
            modal.addEventListener?.('keydown', (event) => {
                if (event.key !== 'Tab') return;
                const buttons = [...modal.querySelectorAll('button:not([disabled])')];
                const first = buttons[0];
                const last = buttons[buttons.length - 1];
                const active = document.activeElement;
                if (event.shiftKey && (active === first || !modal.contains(active))) {
                    event.preventDefault();
                    last?.focus();
                } else if (!event.shiftKey && (active === last || !modal.contains(active))) {
                    event.preventDefault();
                    first?.focus();
                }
            });
            cancelBtn.focus?.({ preventScroll: true });

            const cdpHost = window.__omt_cdp;
            let cdpRegistered = false;
            const cdpRegister = () => {
                cdpRegistered = true;
                const cdp = window.__omt_cdp;
                if (!cdp) return;
                    const descriptor = { type: 'confirm', title, timestamp: Date.now() };
                    cdp.pending = descriptor;
                    cdp._dismiss = dismiss;
                    this._emitCdpEvent('modal_shown', { type: 'confirm', title });
                    for (const waiter of cdp._modalWaiters.splice(0)) {
                        clearTimeout(waiter.timer);
                        waiter.resolve(descriptor);
                    }
            };
            if (cdpHost) {
                if (cdpHost.pending) {
                    cdpHost._modalQueue.push(cdpRegister);
                } else {
                    cdpRegister();
                }
            }
        });
    }

    _normalizeChangelog(raw) {
        if (!raw) return null;
        if (typeof raw === 'string') {
            const text = raw.trim();
            return text ? { zh: text, en: '' } : null;
        }
        if (typeof raw !== 'object') return null;
        const zh = typeof raw.zh === 'string' ? raw.zh.trim() : '';
        const en = typeof raw.en === 'string' ? raw.en.trim() : '';
        return (zh || en) ? { zh, en } : null;
    }

    _buildChangelogElement(raw, { version = '' } = {}) {
        const cl = this._normalizeChangelog(raw);
        if (!cl) return null;
        const tr = (key, vars) => (typeof this.t === 'function' ? this.t(key, vars) : key);
        const activeUiLang = String(this._i18n?.getLanguage?.() || this.lang || 'en').toLowerCase();
        const preferZh = activeUiLang.startsWith('zh');
        let activeLang = preferZh ? (cl.zh ? 'zh' : 'en') : (cl.en ? 'en' : 'zh');
        const hasBoth = Boolean(cl.zh && cl.en);

        const box = document.createElement('div');
        box.className = 'update-changelog';
        box.setAttribute('data-update-changelog', '1');
        box.dataset.changelogLang = activeLang;

        const header = document.createElement('div');
        header.className = 'update-changelog-header';
        const title = document.createElement('span');
        title.className = 'update-changelog-title';
        title.textContent = version
            ? tr('changelog_version_label', { version })
            : tr('changelog_heading');
        header.appendChild(title);

        const bodyWrap = document.createElement('div');
        bodyWrap.className = 'update-changelog-content';
        const renderContent = (lang) => {
            activeLang = lang;
            box.dataset.changelogLang = lang;
            bodyWrap.textContent = '';
            const text = (lang === 'zh' ? cl.zh : cl.en) || cl.zh || cl.en;
            const lines = text.split(/\r?\n/).map(l => l.trim()).filter(Boolean);
            const allBullets = lines.length > 0 && lines.every(l => /^[-*•]\s+/.test(l));
            if (allBullets) {
                const ul = document.createElement('ul');
                ul.className = 'update-changelog-list';
                for (const line of lines) {
                    const li = document.createElement('li');
                    li.textContent = line.replace(/^[-*•]\s+/, '');
                    ul.appendChild(li);
                }
                bodyWrap.appendChild(ul);
            } else {
                const pre = document.createElement('div');
                pre.className = 'update-changelog-body';
                pre.textContent = text;
                bodyWrap.appendChild(pre);
            }
            for (const btn of header.querySelectorAll('[data-changelog-lang]')) {
                const on = btn.dataset.changelogLang === lang;
                btn.classList.toggle('is-active', on);
                btn.setAttribute('aria-pressed', String(on));
            }
        };

        if (hasBoth) {
            const toggle = document.createElement('div');
            toggle.className = 'update-changelog-lang-toggle';
            toggle.setAttribute('role', 'group');
            for (const code of ['zh', 'en']) {
                const btn = document.createElement('button');
                btn.type = 'button';
                btn.className = 'update-changelog-lang-btn';
                btn.dataset.changelogLang = code;
                btn.textContent = tr(code === 'zh' ? 'changelog_lang_zh' : 'changelog_lang_en');
                btn.addEventListener('click', (ev) => {
                    ev.preventDefault();
                    ev.stopPropagation();
                    renderContent(code);
                });
                toggle.appendChild(btn);
            }
            header.appendChild(toggle);
        }
        box.append(header, bodyWrap);
        renderContent(activeLang);
        return box;
    }

    showConfirm(title, message, confirmLabel, cancelLabel, sessionId, alternative, dialogHost) {
        const ownsFocus = !sessionId || !this._splitView || this.currentSessionId === sessionId;
        const previousFocus = ownsFocus && document.activeElement;
        if (typeof this.tHtml !== 'function') {
            this.tHtml = (key) => ({
                ok: 'OK',
                cancel: 'Cancel',
                confirm: 'Confirm',
                clear: 'Clear',
                cancelled: 'Cancelled',
                progress_starting: 'Starting...',
                progress_done: 'Done',
            }[key] || key);
        }
        return new Promise(resolve => {
            const modal = document.createElement('div');
            modal.className = 'modal-overlay';
            modal.style.display = 'flex';
            modal.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`<div class="modal-content" role="dialog" aria-modal="true" aria-label="${this.escAttr(title)}" style="padding:24px;max-width:440px">
                <h3 style="color:var(--omt-accent);font-size:16px;margin:0 0 12px 0">${this.escHtml(title)}</h3>
                <p data-confirm-message style="font-size:13px;color:var(--omt-muted);margin:0 0 16px 0">${this.escHtml(message)}</p>
                <div style="display:flex;gap:8px;justify-content:flex-end">
                    <button class="modal-btn" id="_cfmNo">${cancelLabel ? this.escHtml(cancelLabel) : this.tHtml('cancel')}</button>
                    <button class="modal-btn danger-solid" id="_cfmYes">${confirmLabel ? this.escHtml(confirmLabel) : this.tHtml('confirm')}</button>
                </div>
            </div>`);
            if (sessionId && this._mountSessionPopup) {
                if (!this._mountSessionPopup(modal, sessionId, dialogHost)) return resolve(false);
            } else {
                if (typeof this._dismissTransientMenusForDialog === 'function') this._dismissTransientMenusForDialog();
                document.body.appendChild(modal);
            }
            // ESC declines like the cancel button (popup-ESC router).
            const unreg = (typeof this._registerPopupEscape === 'function')
                ? this._registerPopupEscape(modal, () => dismiss(false))
                : () => {};  // bare-app rig (CDP harness): no ESC router, pre-router behavior

            let dismissed = false;
            const dismiss = (response) => {
                if (dismissed) return;
                dismissed = true;
                unreg();
                modal.remove();
                if (previousFocus?.isConnected) previousFocus.focus?.({ preventScroll: true });
                resolve(response);
                const cdp = window.__omt_cdp;
                if (cdp) {
                    if (!cdpRegistered) {
                        // Queued-but-dismissed (ESC can close a dialog whose
                        // CDP descriptor never became pending): leave the
                        // CURRENT pending alone, drop our queued registration.
                        const qi = cdp._modalQueue ? cdp._modalQueue.indexOf(cdpRegister) : -1;
                        if (qi >= 0) cdp._modalQueue.splice(qi, 1);
                    } else {
                        cdp.history.push({ type: 'confirm', title, message, response, timestamp: Date.now() });
                        if (cdp.history.length > 1000) cdp.history.splice(0, cdp.history.length - 1000);
                        cdp._dismiss = null;
                        cdp.pending = null;
                        this._emitCdpEvent('modal_dismissed', { type: 'confirm', title, response });
                        if (cdp._modalQueue.length > 0) {
                            const next = cdp._modalQueue.shift();
                            next();
                        }
                    }
                }
            };

            modal._closeSessionPopup = () => dismiss(false);
            const confirm = modal.querySelector('#_cfmYes');
            if (alternative && alternative.extraEl) {
                const copy = modal.querySelector('[data-confirm-message]');
                if (copy) copy.after(alternative.extraEl);
                if (alternative.primaryConfirm) confirm.classList.replace('danger-solid', 'primary');
            }
            if (alternative && alternative.label) {
                const label = document.createElement('label');
                label.className = 'modal-confirm-option';
                const checkbox = document.createElement('input');
                checkbox.type = 'checkbox';
                label.append(checkbox, alternative.label);
                const copy = modal.querySelector('[data-confirm-message]');
                copy.after(label);
                confirm.classList.replace('danger-solid', 'primary');
                checkbox.addEventListener('change', () => {
                    confirm.classList.toggle('danger-solid', checkbox.checked);
                    confirm.classList.toggle('primary', !checkbox.checked);
                    confirm.textContent = checkbox.checked ? alternative.confirmLabel : confirmLabel;
                    copy.textContent = checkbox.checked ? alternative.message : message;
                });
                confirm.onclick = () => dismiss(checkbox.checked ? 'alternative' : true);
            } else {
                confirm.onclick = () => dismiss(true);
            }
            modal.querySelector('#_cfmNo').onclick = () => dismiss(false);
            modal.onclick = (e) => { if (e.target === modal) dismiss(false); };
            modal.addEventListener?.('keydown', (event) => {
                if (event.key !== 'Tab') return;
                const buttons = [...modal.querySelectorAll('button:not([disabled]), input[type="checkbox"]:not([disabled])')];
                const first = buttons[0];
                const last = buttons[buttons.length - 1];
                const active = document.activeElement;
                if (event.shiftKey && (active === first || !modal.contains(active))) {
                    event.preventDefault();
                    last?.focus();
                } else if (!event.shiftKey && (active === last || !modal.contains(active))) {
                    event.preventDefault();
                    first?.focus();
                }
            });
            // Destructive confirmation is never the default keyboard action.
            if (ownsFocus) modal.querySelector('#_cfmNo').focus?.({ preventScroll: true });

            const cdpHost = window.__omt_cdp;
            let cdpRegistered = false;
            const cdpRegister = () => {
                cdpRegistered = true;
                const cdp = window.__omt_cdp;
                if (!cdp) return;
                    const descriptor = { type: 'confirm', title, message, timestamp: Date.now() };
                    cdp.pending = descriptor;
                    cdp._dismiss = dismiss;
                    this._emitCdpEvent('modal_shown', { type: 'confirm', title });
                    for (const waiter of cdp._modalWaiters.splice(0)) {
                        clearTimeout(waiter.timer);
                        waiter.resolve(descriptor);
                    }
            };
            if (cdpHost) {
                if (cdpHost.pending) {
                    cdpHost._modalQueue.push(cdpRegister);
                } else {
                    cdpRegister();
                }
            }
        });
    }

    showPrompt(title, message, options = {}) {
        if (typeof this.tHtml !== 'function') {
            this.tHtml = (key) => ({
                ok: 'OK',
                cancel: 'Cancel',
                confirm: 'Confirm',
                clear: 'Clear',
                cancelled: 'Cancelled',
                progress_starting: 'Starting...',
                progress_done: 'Done',
            }[key] || key);
        }
        return new Promise(resolve => {
            const modal = document.createElement('div');
            modal.className = 'modal-overlay';
            modal.style.display = 'flex';
            const inputType = options.type || 'text';
            const placeholder = options.placeholder || '';
            const defaultValue = options.defaultValue || '';
            const clearButton = options.clearable ? `<button class="modal-btn" id="_promptClear" type="button">${this.tHtml('clear')}</button>` : '';
            // Optional single checkbox under the input (e.g. the rename
            // prompt's "also send /rename to the session"). The final state
            // is written back into options.checkbox.checked on every dismiss
            // path so the caller reads it after the await — resolve's string
            // contract stays unchanged for every existing caller. An optional
            // helpHtml renders a "?" toggle with a click popover explaining
            // what the box is for; checkbox.disabled grays it out. The label
            // text wraps, so the box aligns with the FIRST line (fixed
            // 2px top offset — a plain vertical center only works single-line).
            const checkbox = (options.checkbox && typeof options.checkbox.labelHtml === 'string')
                ? options.checkbox : null;
            const checkboxHelp = checkbox && typeof checkbox.helpHtml === 'string'
                ? `<button type="button" id="_promptCheckboxHelp" aria-label="?" style="flex:none;width:16px;height:16px;margin-top:2px;border-radius:50%;border:1px solid var(--omt-muted);background:transparent;color:var(--omt-muted);font-size:11px;line-height:14px;cursor:help;padding:0;font-family:inherit">?</button>`
                : '';
            const checkboxRow = checkbox
                ? `<div id="_promptCheckboxRow" style="display:flex;align-items:flex-start;gap:8px;margin:12px 0 0 0;font-size:13px;line-height:1.5;color:var(--omt-muted)"><label for="_promptCheckbox" style="display:flex;align-items:flex-start;cursor:${checkbox.disabled ? 'default' : 'pointer'};user-select:none;opacity:${checkbox.disabled ? 0.55 : 1}"><input type="checkbox" id="_promptCheckbox" tabindex="2"${checkbox.checked ? ' checked' : ''}${checkbox.disabled ? ' disabled' : ''} style="flex:none;width:14px;height:14px;margin:3px 8px 0 0">${checkbox.labelHtml}</label>${checkboxHelp}</div>`
                : '';
            // Tab order is explicit: input → (checkbox) → OK. The remaining
            // buttons (help/clear/cancel) keep DOM-order tab stops AFTER the
            // positive path — visual layout ([clear] Cancel OK) is unchanged.
            modal.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`<div class="modal-content" style="padding:24px;max-width:440px">
                <h3 style="color:var(--omt-accent);font-size:16px;margin:0 0 12px 0">${this.escHtml(title)}</h3>
                <p style="font-size:13px;color:var(--omt-muted);margin:0 0 12px 0;white-space:pre-line">${this.escHtml(message)}</p>
                <div class="modal-field"><input id="_promptInput" type="${inputType}" placeholder="${this.escAttr(placeholder)}" value="${this.escAttr(defaultValue)}" tabindex="1" autofocus></div>
                ${checkboxRow}
                <div style="display:flex;gap:8px;justify-content:flex-end">
                    ${clearButton}
                    <button class="modal-btn" id="_promptCancel">${this.tHtml('cancel')}</button>
                    <button class="modal-btn primary" id="_promptOk" tabindex="${checkbox ? 3 : 2}">${this.tHtml('ok')}</button>
                </div>
            </div>`);
            if (typeof this._dismissTransientMenusForDialog === 'function') this._dismissTransientMenusForDialog();
            if (options.dialogHost) this._placeSessionDialog(modal, options.dialogHost);
            else document.body.appendChild(modal);
            const input = modal.querySelector('#_promptInput');
            const anchor = options.anchor;
            const centerWithin = options.dialogHost ? null : options.centerWithin;
            let anchorListeners;
            if (anchor || centerWithin) {
                modal.classList.add('prompt-anchored');
                const card = modal.querySelector('.modal-content');
                const viewport = window.visualViewport;
                const position = () => {
                    const left = viewport?.offsetLeft ?? 0;
                    const top = viewport?.offsetTop ?? 0;
                    const width = viewport?.width || window.innerWidth;
                    const height = Math.min(viewport?.height || window.innerHeight,
                        (modal.clientHeight || window.innerHeight) - top);
                    const margin = Math.min(12, Math.max(0, (height - 48) / 2));
                    const bounds = centerWithin?.getBoundingClientRect();
                    const availableWidth = bounds?.width || width;
                    card.style.width = Math.min(440, Math.min(width, availableWidth) - margin * 2) + 'px';
                    card.style.maxHeight = height - margin * 2 + 'px';
                    const maxX = left + width - card.offsetWidth - margin;
                    const maxY = top + height - card.offsetHeight - margin;
                    const centeredX = bounds ? bounds.left + (bounds.width - card.offsetWidth) / 2 : left + (width - card.offsetWidth) / 2;
                    const centeredY = bounds ? bounds.top + (bounds.height - card.offsetHeight) / 2 : top + (height - card.offsetHeight) / 2;
                    const below = anchor ? anchor.y + 8 : centeredY;
                    const y = anchor && below > maxY ? anchor.y - card.offsetHeight - 8 : below;
                    card.style.left = Math.max(left + margin, Math.min(anchor?.x ?? centeredX, maxX)) + 'px';
                    card.style.top = Math.max(top + margin, Math.min(y, maxY)) + 'px';
                };
                position();
                anchorListeners = new window.AbortController();
                const config = { signal: anchorListeners.signal };
                window.addEventListener('resize', position, config);
                viewport?.addEventListener('resize', position, config);
                viewport?.addEventListener('scroll', position, config);
                // Edge-to-edge Android reports keyboard insets without resizing visualViewport.
                if (window.ResizeObserver) {
                    const observer = new ResizeObserver(() => {
                        position();
                        if (input === document.activeElement) input.scrollIntoView({ block: 'nearest' });
                    });
                    observer.observe(modal);
                    config.signal.addEventListener('abort', () => observer.disconnect());
                }
            }
            // ESC cancels like the cancel button (popup-ESC router).
            const unreg = (typeof this._registerPopupEscape === 'function')
                ? this._registerPopupEscape(modal, () => dismiss(null))
                : () => {};  // bare-app rig (CDP harness): no ESC router, pre-router behavior
            // Tab stays in the dialog (never walks into the page underneath).
            const untrap = (typeof this._trapModalFocus === 'function')
                ? this._trapModalFocus(modal)
                : () => {};

            const dismiss = (response) => {
                unreg();
                untrap();
                anchorListeners?.abort();
                modal.remove();
                if (checkbox) {
                    // modal is detached but still queryable — snapshot the
                    // final state before any later reuse of options.
                    const checkboxEl = modal.querySelector('#_promptCheckbox');
                    checkbox.checked = !!(checkboxEl && checkboxEl.checked);
                }
                resolve(response);
                const cdp = window.__omt_cdp;
                if (cdp) {
                    if (!cdpRegistered) {
                        // Queued-but-dismissed (ESC can close a dialog whose
                        // CDP descriptor never became pending): leave the
                        // CURRENT pending alone, drop our queued registration.
                        const qi = cdp._modalQueue ? cdp._modalQueue.indexOf(cdpRegister) : -1;
                        if (qi >= 0) cdp._modalQueue.splice(qi, 1);
                    } else {
                        // Issue #227: password inputs never reach the CDP debug
                        // history or modal_dismissed events — placeholder only.
                        const recorded = (inputType === 'password') ? '[redacted]' : response;
                        const checkboxEl = checkbox && modal.querySelector('#_promptCheckbox');
                        cdp.history.push({ type: 'prompt', title, message, response: recorded, timestamp: Date.now(),
                            ...(checkbox ? { checkbox: !!(checkboxEl && checkboxEl.checked) } : {}) });
                        if (cdp.history.length > 1000) cdp.history.splice(0, cdp.history.length - 1000);
                        cdp._dismiss = null;
                        cdp.pending = null;
                        this._emitCdpEvent('modal_dismissed', { type: 'prompt', title, response: recorded });
                        if (cdp._modalQueue.length > 0) {
                            const next = cdp._modalQueue.shift();
                            next();
                        }
                    }
                }
            };

            // Enter submits from anywhere in the card (input, checkbox,
            // labels) — EXCEPT a focused button, whose own Enter activation
            // keeps its per-button semantics (OK/Cancel/Clear/Help). The
            // Enter that COMMITS an IME composition must not submit (mac +
            // Chinese IME: that Enter belongs to the IME): house idiom from
            // terminal.js, plus a short compositionend window — macOS WebKit
            // fires compositionend BEFORE the keydown, so isComposing is
            // already false on the committing Enter.
            modal._closeSessionPopup = () => dismiss(null);
            let lastCompositionEnd = 0;
            input.addEventListener('compositionend', () => { lastCompositionEnd = Date.now(); });
            modal.addEventListener('keydown', (e) => {
                if (e.key !== 'Enter') return;
                if (e.target.closest && e.target.closest('button')) return;
                if (e.isComposing || e.keyCode === 229) return;
                if (lastCompositionEnd && Date.now() - lastCompositionEnd < 100) return;
                e.preventDefault();
                dismiss(input.value);
            });
            const clear = modal.querySelector('#_promptClear');
            if (clear) clear.onclick = () => { input.value = ''; input.focus(); };
            const helpBtn = modal.querySelector('#_promptCheckboxHelp');
            if (helpBtn && checkbox && typeof checkbox.helpHtml === 'string') {
                const closeHelp = () => {
                    const existing = modal.querySelector('#_promptCheckboxHelpPop');
                    if (existing) existing.remove();
                };
                const toggleHelp = () => {
                    if (modal.querySelector('#_promptCheckboxHelpPop')) { closeHelp(); return; }
                    const pop = document.createElement('div');
                    pop.id = '_promptCheckboxHelpPop';
                    // FIXED positioning: the modal card scrolls (overflow-y)
                    // and clips absolutely-positioned children, so the popover
                    // lives on the modal but is placed against the viewport —
                    // clamped inside it so the text is always fully readable.
                    pop.style.cssText = 'position:fixed;z-index:1000;box-sizing:border-box;width:min(320px, calc(100vw - 32px));padding:12px 14px;border-radius:8px;background:var(--omt-surface,#22272e);border:1px solid var(--omt-border,#3a4150);color:var(--omt-fg,#e6edf3);font-size:12.5px;line-height:1.6;box-shadow:0 8px 28px rgba(0,0,0,.4)';
                    pop.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(checkbox.helpHtml);
                    modal.appendChild(pop);
                    const rect = helpBtn.getBoundingClientRect();
                    const viewW = window.innerWidth || document.documentElement.clientWidth;
                    const viewH = window.innerHeight || document.documentElement.clientHeight;
                    let left = Math.min(Math.max(16, rect.right - pop.offsetWidth), viewW - pop.offsetWidth - 16);
                    let top = rect.bottom + 8;
                    if (top + pop.offsetHeight > viewH - 12) top = Math.max(12, rect.top - pop.offsetHeight - 8);
                    pop.style.left = left + 'px';
                    pop.style.top = top + 'px';
                };
                helpBtn.onclick = (e) => { e.preventDefault(); e.stopPropagation(); toggleHelp(); };
                // Any click outside the popover collapses it (the help button
                // itself re-toggles above; stopPropagation keeps it out of here).
                modal.addEventListener('click', (e) => {
                    const pop = modal.querySelector('#_promptCheckboxHelpPop');
                    if (!pop) return;
                    if (pop.contains(e.target) || helpBtn.contains(e.target)) return;
                    closeHelp();
                });
            }
            modal.querySelector('#_promptOk').onclick = () => dismiss(input.value);
            modal.querySelector('#_promptCancel').onclick = () => dismiss(null);
            modal.onclick = (e) => { if (e.target === modal) dismiss(null); };
            setTimeout(() => {
                input.focus();
                // WebKit drops the caret at 0 on a prefilled input; place it
                // at the end (some engines throw for password-type inputs).
                try {
                    const end = input.value.length;
                    input.setSelectionRange(end, end);
                } catch (_) {}
            }, 100);

            const cdpHost = window.__omt_cdp;
            let cdpRegistered = false;
            const cdpRegister = () => {
                cdpRegistered = true;
                const cdp = window.__omt_cdp;
                if (!cdp) return;
                    const descriptor = { type: 'prompt', title, message, timestamp: Date.now() };
                    cdp.pending = descriptor;
                    cdp._dismiss = dismiss;
                    this._emitCdpEvent('modal_shown', { type: 'prompt', title });
                    for (const waiter of cdp._modalWaiters.splice(0)) {
                        clearTimeout(waiter.timer);
                        waiter.resolve(descriptor);
                    }
            };
            if (cdpHost) {
                if (cdpHost.pending) {
                    cdpHost._modalQueue.push(cdpRegister);
                } else {
                    cdpRegister();
                }
            }
        });
    }

    // Destructive-irreversible confirm: the danger button stays disabled
    // until the trimmed input equals `expectedText` (e.g. the device name).
    // Same modal skeleton / CDP plumbing as showConfirm + showPrompt.
    showTypeToConfirm(title, message, expectedText, options = {}) {
        if (typeof this.tHtml !== 'function') {
            this.tHtml = (key) => ({
                ok: 'OK',
                cancel: 'Cancel',
                confirm: 'Confirm',
                cancelled: 'Cancelled',
            }[key] || key);
        }
        return new Promise(resolve => {
            const modal = document.createElement('div');
            modal.className = 'modal-overlay';
            modal.style.display = 'flex';
            modal.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`<div class="modal-content" style="padding:24px;max-width:440px">
                <h3 style="color:var(--omt-danger);font-size:16px;margin:0 0 12px 0">${this.escHtml(title)}</h3>
                <p style="font-size:13px;color:var(--omt-muted);margin:0 0 12px 0;white-space:pre-line">${this.escHtml(message)}</p>
                <div class="modal-field"><input id="_typeConfirmInput" type="text" autocomplete="off" spellcheck="false" autofocus></div>
                <div style="display:flex;gap:8px;justify-content:flex-end">
                    <button class="modal-btn" id="_typeConfirmNo">${this.tHtml('cancel')}</button>
                    <button class="modal-btn danger-solid" id="_typeConfirmYes" disabled>${this.escHtml(options.confirmLabel || this.tHtml('confirm'))}</button>
                </div>
            </div>`);
            if (typeof this._dismissTransientMenusForDialog === 'function') this._dismissTransientMenusForDialog();
            document.body.appendChild(modal);
            const input = modal.querySelector('#_typeConfirmInput');
            const okBtn = modal.querySelector('#_typeConfirmYes');
            const expected = String(expectedText == null ? '' : expectedText);

            const syncState = () => {
                okBtn.disabled = input.value.trim() !== expected || expected === '';
            };
            input.addEventListener('input', syncState);
            syncState();

            // ESC cancels like the cancel button (popup-ESC router; codex
            // round-3 A — this family was missing from the registration).
            const unreg = (typeof this._registerPopupEscape === 'function')
                ? this._registerPopupEscape(modal, () => dismiss(false))
                : () => {};  // bare-app rig (CDP harness): no ESC router

            const dismiss = (response) => {
                unreg();
                modal.remove();
                resolve(response);
                const cdp = window.__omt_cdp;
                if (cdp) {
                    if (!cdpRegistered) {
                        // Queued-but-dismissed: leave the CURRENT pending
                        // alone, drop our queued registration.
                        const qi = cdp._modalQueue ? cdp._modalQueue.indexOf(cdpRegister) : -1;
                        if (qi >= 0) cdp._modalQueue.splice(qi, 1);
                    } else {
                                    if (cdp) {
                    cdp.history.push({ type: 'type_to_confirm', title, message, response, timestamp: Date.now() });
                    if (cdp.history.length > 1000) cdp.history.splice(0, cdp.history.length - 1000);
                    cdp._dismiss = null;
                    cdp.pending = null;
                    this._emitCdpEvent('modal_dismissed', { type: 'type_to_confirm', title, response });
                    if (cdp._modalQueue.length > 0) {
                        const next = cdp._modalQueue.shift();
                        next();
                    }
                }
                    }
                }
            };

            // Same IME-commit guard as showPrompt: the Enter that finishes a
            // composition must not submit (mac + Chinese IME).
            let lastCompositionEnd = 0;
            input.addEventListener('compositionend', () => { lastCompositionEnd = Date.now(); });
            input.addEventListener('keydown', (e) => {
                if (e.isComposing || e.keyCode === 229) return;
                if (lastCompositionEnd && Date.now() - lastCompositionEnd < 100) return;
                if (e.key === 'Enter' && !okBtn.disabled) dismiss(true);
            });
            modal.querySelector('#_typeConfirmYes').onclick = () => dismiss(true);
            modal.querySelector('#_typeConfirmNo').onclick = () => dismiss(false);
            modal.onclick = (e) => { if (e.target === modal) dismiss(false); };
            setTimeout(() => input.focus(), 100);

            const cdpHost = window.__omt_cdp;
            let cdpRegistered = false;
            const cdpRegister = () => {
                cdpRegistered = true;
                const cdp = window.__omt_cdp;
                if (!cdp) return;
                    const descriptor = { type: 'type_to_confirm', title, message, timestamp: Date.now() };
                    cdp.pending = descriptor;
                    cdp._dismiss = dismiss;
                    this._emitCdpEvent('modal_shown', { type: 'type_to_confirm', title });
                    for (const waiter of cdp._modalWaiters.splice(0)) {
                        clearTimeout(waiter.timer);
                        waiter.resolve(descriptor);
                    }
            };
            if (cdpHost) {
                if (cdpHost.pending) {
                    cdpHost._modalQueue.push(cdpRegister);
                } else {
                    cdpRegister();
                }
            }
        });
    }

    showProgress(title, opts = {}) {
        if (typeof this.tHtml !== 'function') {
            this.tHtml = (key) => ({
                ok: 'OK',
                cancel: 'Cancel',
                close: 'Close',
                confirm: 'Confirm',
                clear: 'Clear',
                cancelled: 'Cancelled',
                progress_starting: 'Starting...',
                progress_done: 'Done',
            }[key] || key);
        }
        const filename = opts.filename || '';
        const totalBytes = opts.totalBytes || 0;
        const onCancel = opts.onCancel || null;
        // onCollapse: shows a dedicated Collapse action (and makes X /
        // overlay-click collapse) — for task-backed downloads where the
        // modal is one VIEW of a running task. Without it (uploads), X /
        // overlay keep the old cancel semantics... no: without onCollapse
        // X/overlay do nothing and only the cancel button acts, exactly as
        // before.
        const onCollapse = opts.onCollapse || null;
        // onClose: fires on EVERY removal path (X, ESC, sticky close,
        // cancel, done's auto-dismiss, close()) so a task owning this view
        // can drop its stale reference.
        const onClose = opts.onClose || null;
        // stickyDone: keep the modal open after done() with an explicit close
        // button (used for downloads so completion is clearly acknowledged).
        const stickyDone = !!opts.stickyDone;
        const cancelledLabel = this.tHtml('cancelled');
        const modal = document.createElement('div');
        modal.className = 'modal-overlay';
        modal.style.display = 'flex';
        modal.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`<div class="modal-content" style="padding:24px;max-width:440px">
            <h3 style="color:var(--omt-accent);font-size:16px;margin:0 0 12px 0">${this.escHtml(title)}</h3>
            <p style="font-size:13px;color:var(--omt-muted);margin:0 0 12px 0;overflow-wrap:anywhere;text-wrap:pretty">${this.escHtml(filename)}</p>
            <div style="background:var(--omt-surface-raised);border:1px solid var(--omt-border);height:8px;border-radius:4px;overflow:hidden;margin-bottom:8px">
                <div data-progress-bar style="width:0%;height:100%;background:var(--omt-accent);transition:width 120ms linear"></div>
            </div>
            <div style="display:flex;justify-content:space-between;font-size:12px;color:var(--omt-muted);margin-bottom:6px;font-variant-numeric:tabular-nums">
                <span data-progress-status>${this.tHtml('progress_starting')}</span>
                <span data-progress-amount>${this._formatAmount(0, totalBytes)}</span>
            </div>
            <div data-progress-speed style="font-size:11.5px;color:var(--omt-subtle);margin:0 0 12px 0;min-height:14px;font-variant-numeric:tabular-nums" hidden></div>
            <div data-progress-actions style="display:flex;justify-content:flex-end;gap:8px;flex-wrap:wrap">
                ${onCollapse ? `<button class="modal-btn" data-progress-collapse>${this.tHtml('collapse')}</button>` : ''}
                <button class="modal-btn" data-progress-cancel>${this.tHtml('cancel')}</button>
            </div>
        </div>`);
        if (opts.sessionId && this._mountSessionPopup) {
            this._mountSessionPopup(modal, opts.sessionId, opts.dialogHost || this._fileDialogHost?.(opts.sessionId));
        } else {
            this._dismissTransientMenusForDialog?.();
            document.body.appendChild(modal);
        }

        const bar = modal.querySelector('[data-progress-bar]');
        const statusEl = modal.querySelector('[data-progress-status]');
        const amountEl = modal.querySelector('[data-progress-amount]');
        const speedEl = modal.querySelector('[data-progress-speed]');
        let lastTotal = totalBytes;
        const actionsEl = modal.querySelector('[data-progress-actions]');
        const cancelBtn = modal.querySelector('[data-progress-cancel]');
        const collapseBtn = modal.querySelector('[data-progress-collapse]');
        // Popup-ESC router: after done()/error() ESC closes the result view;
        // while RUNNING, ESC either collapses (downloads) or is swallowed —
        // a stray ESC must never fall through to the terminal under a live
        // transfer, nor silently cancel it.
        let finished = false;
        let closed = false;
        const collapse = () => {
            if (closed) return;
            unreg();
            closed = true;
            modal.remove();
            if (onCollapse) onCollapse();
            if (onClose) onClose();
        };
        const close = () => {
            if (closed) return;
            unreg();
            closed = true;
            modal.remove();
            if (onClose) onClose();
        };
        const unreg = (typeof this._registerPopupEscape === 'function')
            ? this._registerPopupEscape(modal, () => {
            if (finished) { close(); return; }
            if (onCollapse) { collapse(); return; }
            // No collapse semantics: swallow only (never cancel a live
            // transfer by stray ESC).
        })
            : () => {};  // bare-app rig (CDP harness)
        if (onCollapse) {
            // X-equivalent and overlay-click both COLLAPSE for task-backed
            // downloads — closing the view must not stop the task.
            collapseBtn.onclick = () => collapse();
            modal.addEventListener('click', (e) => { if (e.target === modal) collapse(); });
        }
        modal._closeSessionPopup = onCollapse ? () => {
            if (finished) close();
            else collapse();
        } : close;
        cancelBtn.onclick = () => {
            modal.dataset.cancelledLabel = cancelledLabel;
            if (onCancel) onCancel();
            close();
        };

        return {
            update: (percent, statusText, bytes, extra) => {
                const p = Math.max(0, Math.min(100, Number(percent) || 0));
                const label = (Math.round((p + Number.EPSILON) * 100) / 100).toFixed(2) + '%';
                bar.style.width = label;
                if (bytes !== undefined && bytes !== null) {
                    lastTotal = Math.max(lastTotal, Number(bytes.total) || 0);
                    amountEl.textContent = this._formatAmount(bytes.transferred, bytes.total);
                }
                if (statusText !== undefined) statusEl.textContent = statusText;
                if (speedEl) {
                    const speedText = extra && typeof extra.speedText === 'string' ? extra.speedText : '';
                    speedEl.textContent = speedText;
                    speedEl.hidden = !speedText;
                }
            },
            done: (text, doneOpts = {}) => {
                finished = true;
                bar.style.width = '100%';
                amountEl.textContent = this._formatAmount(lastTotal, lastTotal);
                statusEl.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(text == null ? this.tHtml('progress_done') : this.escHtml(text));
                if (speedEl) { speedEl.textContent = ''; speedEl.hidden = true; }
                if (stickyDone || doneOpts.sticky) {
                    actionsEl.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`<button class="modal-btn primary" data-progress-ok>${this.tHtml('close')}</button>`);
                    actionsEl.querySelector('[data-progress-ok]').onclick = () => close();
                    return;
                }
                actionsEl.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))('');
                setTimeout(() => close(), 600);
            },
            error: (message, errorOpts = null) => {
                finished = true;
                // omta#1 B3: semantic tone class instead of an inline color write
                statusEl.classList.add('omt-msg-error');
                statusEl.textContent = message;
                if (speedEl) { speedEl.textContent = ''; speedEl.hidden = true; }
                const customActions = errorOpts && Array.isArray(errorOpts.actions) && errorOpts.actions.length
                    ? errorOpts.actions : null;
                if (customActions) {
                    actionsEl.replaceChildren();
                    for (const act of customActions) {
                        const btn = document.createElement('button');
                        btn.type = 'button';
                        btn.className = 'modal-btn' + (act.kind ? ' ' + act.kind : '');
                        if (act.attr) btn.setAttribute(act.attr, '1');
                        btn.textContent = act.label;
                        btn.onclick = () => {
                            if (act.close !== false) close();
                            if (typeof act.onClick === 'function') act.onClick();
                        };
                        actionsEl.appendChild(btn);
                    }
                    return;
                }
                actionsEl.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`<button class="modal-btn primary" data-progress-ok>${this.tHtml('ok')}</button>`);
                actionsEl.querySelector('[data-progress-ok]').onclick = () => close();
            },
            // Uninterruptible phase (native save commit): the CANCEL action
            // goes away — a commit that already left cannot be reported as
            // cancelled afterwards. Collapse stays live (it never stops the
            // task).
            disableCancel: () => {
                if (cancelBtn.parentNode) cancelBtn.disabled = true;
            },
            close,
        };
    }

    _formatBytes(n) {
        if (n < 1024) return n + ' B';
        if (n < 1024 * 1024) return (n / 1024).toFixed(1) + ' KB';
        if (n < 1024 * 1024 * 1024) return (n / (1024 * 1024)).toFixed(2) + ' MB';
        if (n < 1024 * 1024 * 1024 * 1024) return (n / (1024 * 1024 * 1024)).toFixed(2) + ' GB';
        return (n / (1024 * 1024 * 1024 * 1024)).toFixed(2) + ' TB';
    }

    _formatSpeed(bps) {
        const v = Math.max(0, Number(bps) || 0);
        if (!Number.isFinite(v) || v <= 0) return '0 B/s';
        return this._formatBytes(v) + '/s';
    }

    _formatAmount(transferred, total) {
        const t = Math.max(0, Number(total) || 0);
        const s = this._formatBytes(Math.max(0, Number(transferred) || 0));
        return t > 0 ? `${s} / ${this._formatBytes(t)}` : s;
    }
