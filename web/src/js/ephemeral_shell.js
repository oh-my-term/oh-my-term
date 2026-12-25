// Mobile Ephemeral Local Shell + Temporary SSH Overlay (omtn-android / iOS).
//
// Matches the main app's visual theme and reuses the native Soft Keyboard v3,
// while staying clearly distinct from persistent `omtc` sessions via a dashed
// sandbox frame, non-persistence notice strip, and temporary status pill.
// Never creates entries in the persistent Sessions or Devices lists.
// Communicates exclusively via Tauri v2 `Channel` (`ephemeral_shell_*`).

function b64EncodeUtf8(str) {
    const bytes = new TextEncoder().encode(str);
    let bin = '';
    for (let i = 0; i < bytes.length; i++) bin += String.fromCharCode(bytes[i]);
    return btoa(bin);
}

function b64DecodeBytes(b64) {
    const bin = atob(String(b64 || ''));
    const out = new Uint8Array(bin.length);
    for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
    return out;
}

export function buildQuickSshCommand(targetRaw, portRaw) {
    const target = String(targetRaw || '').trim();
    if (!target) return '';
    // Reject shell metacharacters so Quick SSH can never inject extra commands.
    if (/[\s;&|`$<>\\'"\r\n]/.test(target)) return '';
    const portStr = String(portRaw || '').trim();
    if (portStr && !/^\d{1,5}$/.test(portStr)) return '';
    const portNum = portStr ? Number(portStr) : 22;
    if (!Number.isInteger(portNum) || portNum < 1 || portNum > 65535) return '';
    return portNum !== 22 ? `ssh -p ${portNum} ${target}` : `ssh ${target}`;
}

export class EphemeralShellController {
    constructor(win, app) {
        this.win = win || globalThis.window;
        this.doc = this.win?.document;
        this.app = app || null;
        this.overlay = null;
        this.pill = null;
        this.termHost = null;
        this.badgeEl = null;
        this.quickBar = null;
        this.quickTargetInput = null;
        this.quickPortInput = null;
        this.term = null;
        this.fitAddon = null;
        this.resizeObserver = null;
        this.sessionId = null;
        this.mode = 'local';
        this.sshTarget = null;
        this._open = false;
        this._minimized = false;
        this._exited = false;
        this._kbRestoreAnchor = null;
    }

    _t(key, fallback, vars) {
        const val = this.app?.t?.(key, vars);
        return val && val !== key ? val : fallback;
    }

    _invoke() {
        return this.win?.__omtShellBridge?.invokeCommand?.(this.win)
            || this.win?.__TAURI__?.core?.invoke
            || null;
    }

    _makeChannel() {
        const Ctor = this.win?.__TAURI__?.core?.Channel;
        if (typeof Ctor === 'function') return new Ctor();
        return null;
    }

    isAvailable() {
        const info = this.app?._shellInfo || this.win?.__omtShellBridge?.readShellInfo?.(this.win);
        return info?.ephemeral_shell === true && typeof this._invoke() === 'function';
    }

    isOpen() {
        return Boolean(this._open);
    }

    isActive() {
        return Boolean(this.sessionId && !this._exited);
    }

    getTextarea() {
        return this.termHost?.querySelector?.('textarea') || null;
    }

    sendInput(seq) {
        if (!seq || !this.isActive()) return false;
        this._sendRaw(seq);
        return true;
    }

    pasteText(text) {
        if (!text || !this.isActive()) return false;
        this._sendRaw(text);
        return true;
    }

    _termTheme() {
        if (typeof this.app?._activeTerminalTheme === 'function') {
            try {
                const theme = this.app._activeTerminalTheme();
                if (theme && typeof theme === 'object') return theme;
            } catch (_) {}
        }
        const light = this.doc?.body?.classList?.contains('theme-light');
        if (light) {
            return {
                background: '#f8fafc',
                foreground: '#1e293b',
                cursor: '#2563eb',
                selectionBackground: 'rgba(37, 99, 235, 0.2)',
            };
        }
        return {
            background: '#0f172a',
            foreground: '#e2e8f0',
            cursor: '#60a5fa',
            selectionBackground: 'rgba(96, 165, 250, 0.28)',
        };
    }

    syncTheme() {
        const theme = this._termTheme();
        if (this.overlay && theme?.background) {
            this.overlay.style.setProperty('--es-term-bg', theme.background);
        }
        if (this.term) {
            try { this.term.options.theme = theme; } catch (_) {}
            if (typeof this.app?._terminalContrastRatio === 'function') {
                try { this.term.options.minimumContrastRatio = this.app._terminalContrastRatio(); } catch (_) {}
            }
        }
    }

    _ensureDom() {
        if (this.overlay || !this.doc) return;
        const d = this.doc;
        const el = d.createElement('div');
        el.id = 'omtEphemeralShell';
        el.className = 'omt-ephemeral-shell';
        el.setAttribute('role', 'dialog');
        el.setAttribute('aria-modal', 'true');
        el.setAttribute('aria-label', this._t('ephemeral_shell_title', 'Temporary Local Shell / SSH'));
        el.hidden = true;

        const trusted = globalThis.__omtTrustedHtml || ((v) => v);
        el.innerHTML = trusted(`
            <div class="es-header">
                <div class="es-title-wrap">
                    <span class="es-live-dot" aria-hidden="true"></span>
                    <span class="es-badge" data-es-badge></span>
                </div>
                <div class="es-actions">
                    <button type="button" class="es-btn es-btn-ssh" data-es-act="toggle-quick-ssh"></button>
                    <button type="button" class="es-btn" data-es-act="minimize"></button>
                    <button type="button" class="es-btn es-btn-discard" data-es-act="discard"></button>
                </div>
            </div>
            <div class="es-warning-strip" role="note">
                <span class="es-warning-icon" aria-hidden="true">⏱</span>
                <span class="es-warning-text" data-es-warning></span>
            </div>
            <div class="es-quick-ssh" data-es-quick-bar hidden>
                <input type="text" class="es-quick-input" data-es-ssh-target autocomplete="off" autocapitalize="off" autocorrect="off" spellcheck="false" />
                <input type="text" inputmode="numeric" class="es-quick-port" data-es-ssh-port value="22" maxlength="5" autocomplete="off" />
                <button type="button" class="es-btn es-btn-connect" data-es-act="connect-quick-ssh"></button>
            </div>
            <div class="es-canvas-frame">
                <div class="es-terminal-host" data-es-term-host></div>
            </div>
        `);

        // Mount inside `#app` right above `#softKeyboard` when present so the
        // existing Soft Keyboard v3 sits directly underneath and shares all
        // native IME / safe-area / layout logic with normal terminals.
        const appEl = d.getElementById('app');
        const softKb = d.getElementById('softKeyboard');
        if (appEl) {
            if (softKb && softKb.parentNode === appEl) {
                appEl.insertBefore(el, softKb);
            } else {
                appEl.appendChild(el);
            }
        } else {
            (d.body || d.documentElement).appendChild(el);
        }

        this.overlay = el;
        this.badgeEl = el.querySelector('[data-es-badge]');
        this.termHost = el.querySelector('[data-es-term-host]');
        this.quickBar = el.querySelector('[data-es-quick-bar]');
        this.quickTargetInput = el.querySelector('[data-es-ssh-target]');
        this.quickPortInput = el.querySelector('[data-es-ssh-port]');

        // Floating pill shown only while minimized with an active temporary session.
        const pill = d.createElement('button');
        pill.type = 'button';
        pill.id = 'omtEphemeralPill';
        pill.className = 'omt-ephemeral-pill';
        pill.hidden = true;
        pill.innerHTML = trusted('<span class="es-live-dot" aria-hidden="true"></span><span data-es-pill-text></span>');
        pill.addEventListener('click', () => this.open());
        (d.body || d.documentElement).appendChild(pill);
        this.pill = pill;

        this._populateLabels();

        el.querySelector('[data-es-act="toggle-quick-ssh"]').addEventListener('click', () => {
            this.quickBar.hidden = !this.quickBar.hidden;
            if (!this.quickBar.hidden) {
                this.quickTargetInput.focus();
            } else {
                this.term?.focus?.();
            }
            this._scheduleFit();
        });
        el.querySelector('[data-es-act="minimize"]').addEventListener('click', () => this.minimize());
        el.querySelector('[data-es-act="discard"]').addEventListener('click', () => void this.discard());
        el.querySelector('[data-es-act="connect-quick-ssh"]').addEventListener('click', () => this._submitQuickSsh());
        const onQuickEnter = (ev) => {
            if (ev.key === 'Enter') {
                ev.preventDefault();
                this._submitQuickSsh();
            } else if (ev.key === 'Escape') {
                this.quickBar.hidden = true;
                this.term?.focus?.();
                this._scheduleFit();
            }
        };
        this.quickTargetInput.addEventListener('keydown', onQuickEnter);
        this.quickPortInput.addEventListener('keydown', onQuickEnter);
    }

    _dockSoftKeyboard() {
        if (!this.doc) return;
        const appEl = this.doc.getElementById('app');
        const softKb = this.doc.getElementById('softKeyboard');
        if (!appEl || !softKb) return;
        if (softKb.parentNode !== appEl) {
            this._kbRestoreAnchor = {
                parent: softKb.parentNode,
                nextSibling: softKb.nextSibling,
            };
            appEl.appendChild(softKb);
        }
    }

    _restoreSoftKeyboard() {
        const anchor = this._kbRestoreAnchor;
        this._kbRestoreAnchor = null;
        if (!anchor || !this.doc) return;
        const softKb = this.doc.getElementById('softKeyboard');
        if (!softKb || !anchor.parent) return;
        try {
            if (anchor.nextSibling && anchor.nextSibling.parentNode === anchor.parent) {
                anchor.parent.insertBefore(softKb, anchor.nextSibling);
            } else {
                anchor.parent.appendChild(softKb);
            }
        } catch (_) {}
    }

    _populateLabels() {
        if (!this.overlay) return;
        this.overlay.querySelector('[data-es-act="toggle-quick-ssh"]').textContent =
            this._t('ephemeral_shell_quick_ssh', 'Quick SSH');
        this.overlay.querySelector('[data-es-act="minimize"]').textContent =
            this._t('ephemeral_shell_minimize', 'Minimize');
        this.overlay.querySelector('[data-es-act="discard"]').textContent =
            this._t('ephemeral_shell_discard', 'End & Discard');
        this.overlay.querySelector('[data-es-act="connect-quick-ssh"]').textContent =
            this._t('ephemeral_shell_connect', 'Connect');
        this.overlay.querySelector('[data-es-warning]').textContent =
            this._t(
                'ephemeral_shell_warning',
                'Temporary local shell — terminates immediately when the app closes. Not synced or persisted like omtc sessions.',
            );
        this.quickTargetInput.placeholder =
            this._t('ephemeral_shell_ssh_placeholder', 'user@host (e.g. root@192.0.2.10)');
        this._syncModeBadge();
    }

    _syncModeBadge() {
        if (!this.badgeEl) return;
        const isSsh = this.mode === 'ssh' && this.sshTarget;
        this.overlay?.classList.toggle('is-ssh', Boolean(isSsh));
        this.badgeEl.textContent = isSsh
            ? this._t('ephemeral_shell_badge_ssh', 'TEMP SSH · {target}', { target: this.sshTarget })
            : this._t('ephemeral_shell_badge_local', 'TEMP · NON-PERSISTENT');
        const pillText = this.pill?.querySelector('[data-es-pill-text]');
        if (pillText) {
            pillText.textContent = isSsh
                ? this._t('ephemeral_shell_pill_ssh', 'Temp SSH: {target}', { target: this.sshTarget })
                : this._t('ephemeral_shell_pill_local', 'Temp Shell Active');
        }
    }

    _submitQuickSsh() {
        const cmd = buildQuickSshCommand(this.quickTargetInput?.value, this.quickPortInput?.value);
        if (!cmd) {
            this.app?.showToast?.(this._t('ephemeral_shell_ssh_invalid', 'Enter a valid user@host and port (1–65535).'));
            return;
        }
        this.quickBar.hidden = true;
        this._sendRaw(cmd + '\r');
        this.term?.focus?.();
        this._scheduleFit();
    }

    _sendRaw(data) {
        if (!data || !this.sessionId || this._exited) return;
        const invoke = this._invoke();
        if (!invoke) return;
        void invoke('ephemeral_shell_input', {
            sessionId: this.sessionId,
            dataB64: b64EncodeUtf8(String(data)),
        }).catch(() => {});
    }

    _scheduleFit() {
        if (!this.fitAddon || !this.term || !this._open) return;
        const run = () => {
            if (!this._open || !this.fitAddon || !this.term) return;
            try {
                this.fitAddon.fit();
                if (this.sessionId && !this._exited) {
                    const invoke = this._invoke();
                    void invoke?.('ephemeral_shell_resize', {
                        sessionId: this.sessionId,
                        cols: this.term.cols || 80,
                        rows: this.term.rows || 24,
                    })?.catch(() => {});
                }
            } catch (_) {}
        };
        if (typeof this.win?.requestAnimationFrame === 'function') {
            this.win.requestAnimationFrame(run);
        } else {
            run();
        }
    }

    _ensureTerminal() {
        if (this.term || !this.termHost) return;
        const TerminalCtor = this.win?.Terminal || globalThis.Terminal;
        const FitCtor = this.win?.FitAddon?.FitAddon || globalThis.FitAddon?.FitAddon;
        if (typeof TerminalCtor !== 'function') return;
        const fontOpts = (typeof this.app?._readFontSettings === 'function' && this.app._readFontSettings()) || {
            fontSize: 13,
            fontFamily: 'ui-monospace, SFMono-Regular, Menlo, Consolas, monospace',
        };
        const contrastRatio = typeof this.app?._terminalContrastRatio === 'function'
            ? this.app._terminalContrastRatio()
            : undefined;
        const theme = this._termTheme();
        this.termHost.textContent = '';
        this.term = new TerminalCtor({
            cols: 80,
            rows: 24,
            cursorBlink: true,
            allowTransparency: true,
            ...fontOpts,
            ...(contrastRatio !== undefined ? { minimumContrastRatio: contrastRatio } : {}),
            theme,
            scrollback: 2000,
            convertEol: false,
        });
        if (typeof FitCtor === 'function') {
            this.fitAddon = new FitCtor();
            this.term.loadAddon(this.fitAddon);
        }
        this.term.open(this.termHost);
        // Let Soft Keyboard v3 manage `inputmode` consistently across Android
        // & iOS, while keeping autocapitalize/autocorrect/spellcheck off.
        const ta = this.getTextarea();
        if (ta) {
            ta.setAttribute('autocapitalize', 'off');
            ta.setAttribute('autocorrect', 'off');
            ta.setAttribute('spellcheck', 'false');
        }
        this.term.onData((data) => this._sendRaw(data));
        if (typeof this.win?.ResizeObserver === 'function') {
            this.resizeObserver = new this.win.ResizeObserver(() => this._scheduleFit());
            this.resizeObserver.observe(this.termHost);
        }
    }

    async open() {
        if (!this.isAvailable()) {
            this.app?.showToast?.(this._t('ephemeral_shell_unavailable', 'Temporary local shell is available on mobile apps only.'));
            return false;
        }
        this._ensureDom();
        this._populateLabels();
        this._dockSoftKeyboard();
        this.overlay.hidden = false;
        this.pill.hidden = true;
        this._open = true;
        this._minimized = false;
        this.doc?.body?.classList?.add('ephemeral-shell-open');
        this._ensureTerminal();
        this.syncTheme();
        this.app?.cancelKeyboardHolds?.();
        this.app?._updateSoftKeyboardVisibility?.();
        this.app?._syncAllInputModes?.();
        this._scheduleFit();

        if (!this.sessionId || this._exited) {
            this._exited = false;
            this.mode = 'local';
            this.sshTarget = null;
            this._syncModeBadge();
            this.term?.reset?.();
            const welcome = this._t(
                'ephemeral_shell_welcome',
                'Quick start: ssh user@host [-p 22] · curl · nc · dns · ls · help · exit',
            );
            this.term?.write?.(`${welcome}\r\n\r\n`);
            await this._startBackendSession();
        }
        this.term?.focus?.();
        return true;
    }

    async _startBackendSession() {
        const invoke = this._invoke();
        const channel = this._makeChannel();
        if (!invoke || !channel) return;
        channel.onmessage = (ev) => {
            if (!ev || typeof ev !== 'object') return;
            if (ev.type === 'output' && ev.data_b64) {
                try {
                    this.term?.write?.(b64DecodeBytes(ev.data_b64));
                } catch (_) {}
            } else if (ev.type === 'mode') {
                this.mode = ev.mode || 'local';
                this.sshTarget = ev.target || null;
                this._syncModeBadge();
            } else if (ev.type === 'exit') {
                this._exited = true;
                this.sessionId = null;
                this.mode = 'local';
                this.sshTarget = null;
                this._syncModeBadge();
                if (this._minimized) {
                    this.pill.hidden = true;
                    this._minimized = false;
                } else {
                    this.term?.write?.('\r\n[Temporary shell ended — close or reopen to start a fresh sandbox]\r\n');
                }
            }
        };
        try {
            const res = await invoke('ephemeral_shell_open', {
                cols: this.term?.cols || 80,
                rows: this.term?.rows || 24,
                onEvent: channel,
            });
            this.sessionId = res?.session_id || null;
        } catch (err) {
            this._exited = true;
            this.term?.write?.(`\r\n\x1b[31mFailed to start temporary shell: ${err?.message || err}\x1b[0m\r\n`);
        }
    }

    minimize() {
        if (!this.overlay) return;
        this.overlay.hidden = true;
        this._open = false;
        this.doc?.body?.classList?.remove('ephemeral-shell-open');
        this._restoreSoftKeyboard();
        this.app?.cancelKeyboardHolds?.();
        this.app?._updateSoftKeyboardVisibility?.();
        this.app?._syncAllInputModes?.();
        if (this.isActive()) {
            this._minimized = true;
            this.pill.hidden = false;
            this._syncModeBadge();
        } else {
            this._minimized = false;
            this.pill.hidden = true;
        }
    }

    async discard() {
        const sid = this.sessionId;
        this.sessionId = null;
        this._exited = true;
        this._open = false;
        this._minimized = false;
        this.mode = 'local';
        this.sshTarget = null;
        this.doc?.body?.classList?.remove('ephemeral-shell-open');
        this._restoreSoftKeyboard();
        if (this.overlay) this.overlay.hidden = true;
        if (this.pill) this.pill.hidden = true;
        if (this.quickBar) this.quickBar.hidden = true;
        if (this.resizeObserver) {
            this.resizeObserver.disconnect();
            this.resizeObserver = null;
        }
        if (this.term) {
            try { this.term.dispose(); } catch (_) {}
            this.term = null;
            this.fitAddon = null;
        }
        this.app?.cancelKeyboardHolds?.();
        this.app?._updateSoftKeyboardVisibility?.();
        this.app?._syncAllInputModes?.();
        if (sid) {
            const invoke = this._invoke();
            try { await invoke?.('ephemeral_shell_close', { sessionId: sid }); } catch (_) {}
        }
    }
}
