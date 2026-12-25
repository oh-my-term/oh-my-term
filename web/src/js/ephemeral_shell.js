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

const SSH_HISTORY_STORAGE_KEY = 'omt_ephemeral_ssh_history_v1';
const SSH_HISTORY_MAX = 12;

export function parseSshTargetLabel(raw) {
    const s = String(raw || '').trim();
    if (!s || /[\s;&|`$<>\\'"\r\n]/.test(s)) return null;
    // Handle `user@[ipv6]:port` or `[ipv6]:port`
    const bracketed = s.match(/^([^@\s]+@)?(\[[^\]]+\])(?::(\d{1,5}))?$/);
    if (bracketed) {
        const port = bracketed[3] ? Number(bracketed[3]) : 22;
        if (!Number.isInteger(port) || port < 1 || port > 65535) return null;
        return { target: `${bracketed[1] || ''}${bracketed[2]}`, port };
    }
    const lastColon = s.lastIndexOf(':');
    const atIdx = s.indexOf('@');
    if (lastColon > atIdx && lastColon > 0) {
        const maybePort = s.slice(lastColon + 1);
        if (/^\d{1,5}$/.test(maybePort)) {
            const port = Number(maybePort);
            const target = s.slice(0, lastColon);
            if (!target || !Number.isInteger(port) || port < 1 || port > 65535) return null;
            return { target, port };
        }
    }
    return { target: s, port: 22 };
}

export function buildQuickSshCommand(targetRaw, portRaw) {
    const rawTarget = String(targetRaw || '').trim();
    if (!rawTarget) return '';
    // Reject shell metacharacters so Quick SSH can never inject extra commands.
    if (/[\s;&|`$<>\\'"\r\n]/.test(rawTarget)) return '';
    const portStr = String(portRaw || '').trim();
    if (portStr && !/^\d{1,5}$/.test(portStr)) return '';
    let target = rawTarget;
    let portNum = portStr ? Number(portStr) : 22;
    // Allow pasting `user@host:2222` directly into the target box when port is default/empty.
    if (!portStr || portNum === 22) {
        const parsed = parseSshTargetLabel(rawTarget);
        if (parsed && parsed.port !== 22) {
            target = parsed.target;
            portNum = parsed.port;
        }
    }
    if (!Number.isInteger(portNum) || portNum < 1 || portNum > 65535) return '';
    return portNum !== 22 ? `ssh -p ${portNum} ${target}` : `ssh ${target}`;
}

export function formatSshHistoryLabel(entry) {
    if (!entry?.target) return '';
    const port = Number(entry.port) || 22;
    return port !== 22 ? `${entry.target}:${port}` : entry.target;
}

export function recordSshHistoryEntry(list, rawTarget, rawPort) {
    const parsed = parseSshTargetLabel(rawTarget);
    if (!parsed) return Array.isArray(list) ? list : [];
    const explicitPort = rawPort !== undefined && rawPort !== null && String(rawPort).trim() !== ''
        ? Number(String(rawPort).trim())
        : null;
    const port = (explicitPort && Number.isInteger(explicitPort) && explicitPort >= 1 && explicitPort <= 65535)
        ? (explicitPort !== 22 || parsed.port === 22 ? explicitPort : parsed.port)
        : parsed.port;
    const next = { target: parsed.target, port };
    const key = `${next.target}:${next.port}`;
    const prev = Array.isArray(list) ? list : [];
    const filtered = prev.filter((item) => item && `${item.target}:${Number(item.port) || 22}` !== key);
    return [next, ...filtered].slice(0, SSH_HISTORY_MAX);
}

export class EphemeralShellController {
    constructor(win, app) {
        this.win = win || globalThis.window;
        this.doc = this.win?.document;
        this.app = app || null;
        this.overlay = null;
        this.termHost = null;
        this.badgeEl = null;
        this.quickBar = null;
        this.quickTargetInput = null;
        this.quickPortInput = null;
        this.quickHistoryEl = null;
        this._selectedHistoryKey = null;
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
                <div class="es-quick-row">
                    <input type="text" class="es-quick-input" data-es-ssh-target autocomplete="off" autocapitalize="off" autocorrect="off" spellcheck="false" />
                    <input type="text" inputmode="numeric" class="es-quick-port" data-es-ssh-port value="22" maxlength="5" autocomplete="off" />
                    <button type="button" class="es-btn es-btn-connect" data-es-act="connect-quick-ssh"></button>
                </div>
                <div class="es-ssh-history" data-es-ssh-history hidden></div>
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
        this.quickHistoryEl = el.querySelector('[data-es-ssh-history]');

        this._populateLabels();

        el.querySelector('[data-es-act="toggle-quick-ssh"]').addEventListener('click', () => {
            this.quickBar.hidden = !this.quickBar.hidden;
            if (!this.quickBar.hidden) {
                this._renderSshHistory();
                this.quickTargetInput.focus();
            } else {
                this._selectedHistoryKey = null;
                this.term?.focus?.();
            }
            this._scheduleFit();
        });
        const onQuickInputChange = () => {
            this._selectedHistoryKey = null;
            this._syncHistorySelection();
        };
        this.quickTargetInput.addEventListener('input', onQuickInputChange);
        this.quickPortInput.addEventListener('input', onQuickInputChange);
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
        this._syncGearIndicators();
    }

    _syncGearIndicators() {
        if (!this.doc) return;
        const running = this.isActive();
        const menu = this.doc.getElementById('headerMenu');
        const menuBtn = menu?.parentElement?.querySelector('.menu-btn') || this.doc.querySelector('.menu-btn');
        if (menuBtn) {
            menuBtn.classList.toggle('has-ephemeral-active', running);
        }
        const menuItem = this.doc.getElementById('ephemeralShellMenuItem');
        if (menuItem) {
            menuItem.classList.toggle('has-ephemeral-active', running);
        }
    }

    _readSshHistory() {
        try {
            const raw = this.win?.localStorage?.getItem?.(SSH_HISTORY_STORAGE_KEY);
            if (!raw) return [];
            const arr = JSON.parse(raw);
            if (!Array.isArray(arr)) return [];
            return arr
                .filter((x) => x && typeof x.target === 'string' && x.target.trim())
                .map((x) => ({ target: x.target.trim(), port: Number(x.port) || 22 }))
                .slice(0, SSH_HISTORY_MAX);
        } catch (_) {
            return [];
        }
    }

    _writeSshHistory(list) {
        try {
            this.win?.localStorage?.setItem?.(SSH_HISTORY_STORAGE_KEY, JSON.stringify(list.slice(0, SSH_HISTORY_MAX)));
        } catch (_) {}
    }

    _rememberSshTarget(rawTarget, rawPort) {
        const next = recordSshHistoryEntry(this._readSshHistory(), rawTarget, rawPort);
        this._writeSshHistory(next);
        this._renderSshHistory();
    }

    _removeSshHistoryEntry(key) {
        const next = this._readSshHistory().filter((item) => `${item.target}:${Number(item.port) || 22}` !== key);
        if (this._selectedHistoryKey === key) this._selectedHistoryKey = null;
        this._writeSshHistory(next);
        this._renderSshHistory();
        this._scheduleFit();
    }

    _syncHistorySelection() {
        if (!this.quickHistoryEl) return;
        for (const chip of this.quickHistoryEl.querySelectorAll('.es-ssh-chip')) {
            chip.classList.toggle('is-selected', chip.dataset.esKey === this._selectedHistoryKey);
        }
    }

    _renderSshHistory() {
        if (!this.quickHistoryEl || !this.doc) return;
        const list = this._readSshHistory();
        this.quickHistoryEl.textContent = '';
        if (!list.length) {
            this.quickHistoryEl.hidden = true;
            return;
        }
        this.quickHistoryEl.hidden = false;
        const label = this.doc.createElement('span');
        label.className = 'es-ssh-history-label';
        label.textContent = this._t('ephemeral_shell_recent_ssh', 'Recent');
        this.quickHistoryEl.appendChild(label);

        const removeTitle = this._t('ephemeral_shell_remove_history', 'Remove from history');
        for (const item of list) {
            const key = `${item.target}:${item.port}`;
            const chip = this.doc.createElement('span');
            chip.className = 'es-ssh-chip' + (this._selectedHistoryKey === key ? ' is-selected' : '');
            chip.dataset.esKey = key;

            const pickBtn = this.doc.createElement('button');
            pickBtn.type = 'button';
            pickBtn.className = 'es-ssh-chip-pick';
            pickBtn.textContent = formatSshHistoryLabel(item);
            pickBtn.addEventListener('click', () => {
                const alreadySelected = this._selectedHistoryKey === key
                    && this.quickTargetInput?.value?.trim() === item.target
                    && String(this.quickPortInput?.value || '22').trim() === String(item.port);
                if (this.quickTargetInput) this.quickTargetInput.value = item.target;
                if (this.quickPortInput) this.quickPortInput.value = String(item.port);
                this._selectedHistoryKey = key;
                this._syncHistorySelection();
                if (alreadySelected) {
                    this._submitQuickSsh();
                } else {
                    this.quickTargetInput?.focus?.();
                }
            });

            const delBtn = this.doc.createElement('button');
            delBtn.type = 'button';
            delBtn.className = 'es-ssh-chip-del';
            delBtn.textContent = '×';
            delBtn.setAttribute('aria-label', removeTitle);
            delBtn.title = removeTitle;
            delBtn.addEventListener('click', (ev) => {
                ev.stopPropagation();
                this._removeSshHistoryEntry(key);
            });

            chip.appendChild(pickBtn);
            chip.appendChild(delBtn);
            this.quickHistoryEl.appendChild(chip);
        }
    }

    _submitQuickSsh() {
        const rawTarget = this.quickTargetInput?.value;
        const rawPort = this.quickPortInput?.value;
        const cmd = buildQuickSshCommand(rawTarget, rawPort);
        if (!cmd) {
            this.app?.showToast?.(this._t('ephemeral_shell_ssh_invalid', 'Enter a valid user@host and port (1–65535).'));
            return;
        }
        this._rememberSshTarget(rawTarget, rawPort);
        this._selectedHistoryKey = null;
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
                if (this.mode === 'ssh' && this.sshTarget) {
                    this._rememberSshTarget(this.sshTarget);
                }
                this._syncModeBadge();
            } else if (ev.type === 'exit') {
                this._exited = true;
                this.sessionId = null;
                this.mode = 'local';
                this.sshTarget = null;
                this._syncModeBadge();
                if (this._minimized) {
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
            this._syncGearIndicators();
        } catch (err) {
            this._exited = true;
            this._syncGearIndicators();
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
        this._minimized = this.isActive();
        this._syncGearIndicators();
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
        this._syncGearIndicators();
        this.app?.cancelKeyboardHolds?.();
        this.app?._updateSoftKeyboardVisibility?.();
        this.app?._syncAllInputModes?.();
        if (sid) {
            const invoke = this._invoke();
            try { await invoke?.('ephemeral_shell_close', { sessionId: sid }); } catch (_) {}
        }
    }
}
