    // --- Keyboard shortcuts (in-app bindings + omtn global hotkey) ---------
    //
    // Policy lives here (omta): default bindings, user overrides, and the
    // opt-in global show/hide hotkey default OFF. Mechanism stays native:
    // `set_global_shortcut` in omtn registers the accelerator with the OS and
    // toggles the main window — this fragment only pushes the effective
    // string (empty = unregister).

    _shortcutDefaults() {
        return {
            toggle_inputbox: 'Ctrl+Alt+I',
            switch_terminal: 'Ctrl+Alt+T',
            switch_files: 'Ctrl+Alt+F',
            new_session: 'Ctrl+Alt+N',
            copy: 'Ctrl+Shift+C',
            paste: 'Ctrl+Shift+V',
        };
    }

    _shortcutActionIds() {
        return [
            'toggle_inputbox',
            'switch_terminal',
            'switch_files',
            'new_session',
            'copy',
            'paste',
        ];
    }

    _shortcutActionLabels() {
        return {
            toggle_inputbox: 'shortcuts_action_inputbox',
            switch_terminal: 'shortcuts_action_terminal',
            switch_files: 'shortcuts_action_files',
            new_session: 'shortcuts_action_new_session',
            copy: 'shortcuts_action_copy',
            paste: 'shortcuts_action_paste',
        };
    }

    // The other action (if any) whose CURRENT binding equals `binding`.
    // One combination must trigger exactly one action — a silent duplicate
    // would shadow whichever action loses the object-order race.
    _shortcutConflictFor(actionId, binding) {
        if (!this._shortcutParseable(binding)) return null;
        for (const [id, value] of Object.entries(this._shortcutBindings())) {
            if (id !== actionId && value === binding) {
                return { id, label: this._shortcutActionLabels()[id] || id };
            }
        }
        return null;
    }

    _shortcutBindings() {
        const defaults = this._shortcutDefaults();
        let stored = {};
        try {
            stored = JSON.parse(localStorage.getItem('omt_shortcuts') || '{}');
        } catch (e) { /* malformed overrides — fall back to defaults */ }
        const out = {};
        for (const id of this._shortcutActionIds()) {
            const value = stored[id];
            out[id] = (typeof value === 'string' && this._shortcutParseable(value))
                ? value
                : defaults[id];
        }
        return out;
    }

    _shortcutSetBinding(actionId, binding) {
        if (!this._shortcutActionIds().includes(actionId)) return;
        const defaults = this._shortcutDefaults();
        const stored = this._shortcutStoredOverrides();
        if (!binding || binding === defaults[actionId]) delete stored[actionId];
        else stored[actionId] = binding;
        this._shortcutSaveOverrides(stored);
    }

    _shortcutStoredOverrides() {
        try {
            const parsed = JSON.parse(localStorage.getItem('omt_shortcuts') || '{}');
            return (parsed && typeof parsed === 'object') ? parsed : {};
        } catch (e) { return {}; }
    }

    _shortcutSaveOverrides(stored) {
        try {
            const hasKeys = Object.keys(stored).length > 0;
            if (hasKeys) localStorage.setItem('omt_shortcuts', JSON.stringify(stored));
            else localStorage.removeItem('omt_shortcuts');
        } catch (e) { /* best-effort */ }
        this._shortcutRefreshHints();
        this._refreshInputboxPlaceholder?.();
    }

    // "Ctrl+Alt+O" → { ctrl: true, alt: true, shift: false, meta: false, key: 'o' }
    _shortcutParseParts(binding) {
        const parts = String(binding || '')
            .split('+')
            .map((s) => s.trim().toLowerCase())
            .filter(Boolean);
        if (parts.length < 2) return null;
        const key = parts[parts.length - 1];
        if (key.length !== 1 || !/[a-z0-9]/.test(key)) return null;
        const mods = parts.slice(0, -1);
        const known = ['ctrl', 'alt', 'shift', 'meta', 'cmd', 'super', 'option'];
        if (!mods.every((m) => known.includes(m))) return null;
        return {
            ctrl: mods.includes('ctrl'),
            alt: mods.includes('alt') || mods.includes('option'),
            shift: mods.includes('shift'),
            meta: mods.includes('meta') || mods.includes('cmd') || mods.includes('super'),
            key,
        };
    }

    _shortcutParseable(binding) {
        return this._shortcutParseParts(binding) !== null;
    }

    _shortcutEventMatches(ev, binding) {
        const parts = this._shortcutParseParts(binding);
        if (!parts) return false;
        if (ev.ctrlKey !== parts.ctrl) return false;
        if (ev.altKey !== parts.alt) return false;
        if (ev.shiftKey !== parts.shift) return false;
        if (ev.metaKey !== parts.meta) return false;
        if (String(ev.key || '').toLowerCase() === parts.key) return true;
        // macOS Option composes the letter into a special character (Ctrl+
        // Option+I reports ev.key 'ˆ') — fall back to the physical key code.
        return typeof ev.code === 'string'
            && parts.key.length === 1
            && ev.code === 'Key' + parts.key.toUpperCase();
    }

    // An in-app shortcut must not fire while the user is typing in a form —
    // with two exceptions: copy/paste belong to the terminal (xterm keeps a
    // hidden focused textarea), and closing the inputbox from inside it is
    // the natural escape.
    _shortcutTargetEditable(ev, actionId) {
        const target = ev.target;
        if (!target || !target.tagName) return false;
        const tag = target.tagName.toLowerCase();
        const editable = tag === 'input' || tag === 'textarea' || tag === 'select'
            || target.isContentEditable === true;
        if (!editable) return false;
        if (actionId === 'toggle_inputbox') return false;
        if (actionId === 'copy' || actionId === 'paste') {
            return !target.classList.contains('xterm-helper-textarea');
        }
        return true;
    }

    _installShortcutDispatcher() {
        if (this._shortcutDispatcher) return;
        this._shortcutDispatcher = (ev) => {
            // Recorder has priority: the settings page is capturing the next
            // combination for a binding slot.
            if (this._shortcutRecorder) {
                this._shortcutRecorderOnKey(ev);
                return;
            }
            if (ev.repeat) return;
            const bindings = this._shortcutBindings();
            for (const [actionId, binding] of Object.entries(bindings)) {
                if (!this._shortcutEventMatches(ev, binding)) continue;
                if (this._shortcutTargetEditable(ev, actionId)) return;
                if (this._shortcutRunAction(actionId)) {
                    ev.preventDefault();
                    ev.stopPropagation();
                }
                return;
            }
        };
        window.addEventListener('keydown', this._shortcutDispatcher, true);
    }

    _shortcutRunAction(actionId) {
        switch (actionId) {
            case 'toggle_inputbox':
                this.toggleInputbox?.();
                return true;
            case 'switch_terminal':
                this.switchView?.('terminal');
                return true;
            case 'switch_files': {
                const filesTab = document.getElementById('viewTabFiles');
                if (!filesTab || filesTab.disabled) return false;
                // Desktop shells host Files in the floating panel (same gate
                // as the app.js switch-view handler — keep the two in sync).
                if (this._filesPanelAvailable?.()) {
                    this.toggleFilesPanel?.();
                    return true;
                }
                this.switchView?.('files');
                return true;
            }
            case 'new_session':
                this.openNewSessionDialog?.();
                return true;
            case 'copy': {
                const entry = this.terminals && this.currentSessionId
                    ? this.terminals[this.currentSessionId] : null;
                if (!entry || !entry.term) return false;
                try {
                    if (typeof entry.term.hasSelection === 'function' && !entry.term.hasSelection()) {
                        return false;
                    }
                } catch (e) { /* fall through to the copy helper's own checks */ }
                void this._copyTerminalSelection(entry);
                return true;
            }
            case 'paste': {
                const entry = this.terminals && this.currentSessionId
                    ? this.terminals[this.currentSessionId] : null;
                if (!entry || !entry.term) return false;
                const read = navigator.clipboard && navigator.clipboard.readText
                    ? navigator.clipboard.readText() : Promise.reject(new Error('no clipboard'));
                // term.paste() runs xterm's own paste path — it wraps the
                // payload in bracketed-paste markers so a multi-line paste
                // does not execute line by line inside the shell.
                void read.then((text) => {
                    if (text) entry.term.paste(text);
                }).catch(() => {});
                return true;
            }
            default:
                return false;
        }
    }

    // Show the effective binding on the controls that open the same feature
    // with a pointer (nav dropdown items, the + Session button).
    _shortcutRefreshHints() {
        const bindings = this._shortcutBindings();
        const setHint = (id, label, binding) => {
            const el = document.getElementById(id);
            if (el) el.setAttribute('title', label + ' (' + binding + ')');
        };
        setHint('navInputboxItem', this.t('nav_inputbox'), bindings.toggle_inputbox);
        setHint('newSessionBtn', this.t('new_session'), bindings.new_session);
    }

    // --- Global (OS-level) show/hide hotkey — omtn only --------------------

    _shortcutGlobalAvailable() {
        return !!(this._shellInfo && this._shellInfo.global_shortcut === true
            && typeof this._hostInvoke === 'function');
    }

    _shortcutGlobalBinding() {
        try {
            const raw = localStorage.getItem('omt_global_shortcut');
            if (!raw) return '';
            return this._shortcutParseable(raw) ? raw : '';
        } catch (e) { return ''; }
    }

    // Persist only after the native registration succeeded — otherwise the
    // settings page would show an ON state the OS just refused (a settings
    // lie). The init-time re-apply keeps its stored value so a conflict that
    // went away is picked up on the next launch.
    async _shortcutSetGlobalBinding(binding) {
        const normalized = this._shortcutParseable(binding) ? binding : '';
        const applied = await this._shortcutApplyGlobalBinding(normalized);
        if (applied) {
            try {
                if (normalized) localStorage.setItem('omt_global_shortcut', normalized);
                else localStorage.removeItem('omt_global_shortcut');
            } catch (e) { /* best-effort */ }
        }
        return applied;
    }

    async _shortcutApplyGlobalBinding(binding = this._shortcutGlobalBinding()) {
        if (!this._shortcutGlobalAvailable()) return false;
        try {
            await this._hostInvoke('set_global_shortcut', { accelerator: binding || null });
            return true;
        } catch (e) {
            // Registration failure (accelerator taken by another app, OS
            // denial) must surface.
            this.showMessage?.(this.t('error_title'), this.t('shortcuts_global_register_failed', { message: e }), 'error');
            return false;
        }
    }

    // --- Settings page ------------------------------------------------------

    _renderShortcutsSettings(el) {
        if (!el) return;
        el.textContent = '';
        el.className = 'shortcuts-settings';
        const intro = document.createElement('div');
        intro.className = 'agent-settings-intro';
        const title = document.createElement('h3');
        title.textContent = this.t('shortcuts_title');
        intro.appendChild(title);
        const desc = document.createElement('p');
        desc.textContent = this.t('shortcuts_desc');
        intro.appendChild(desc);
        el.appendChild(intro);

        const section = document.createElement('section');
        section.id = 'settShortcutsInApp';
        section.className = 'agent-settings-section';
        const header = document.createElement('div');
        header.className = 'agent-settings-section-header';
        const h4 = document.createElement('h4');
        h4.textContent = this.t('shortcuts_in_app_title');
        header.appendChild(h4);
        const hint = document.createElement('p');
        hint.textContent = this.t('shortcuts_in_app_desc');
        header.appendChild(hint);
        section.appendChild(header);

        const labels = this._shortcutActionLabels();
        const defaults = this._shortcutDefaults();
        const bindings = this._shortcutBindings();
        for (const id of this._shortcutActionIds()) {
            const row = document.createElement('div');
            row.className = 'shortcut-row';
            const label = document.createElement('span');
            label.className = 'shortcut-row-label';
            label.textContent = this.t(labels[id]);
            row.appendChild(label);
            const binding = document.createElement('button');
            binding.type = 'button';
            binding.className = 'shortcut-binding-btn';
            binding.dataset.actionId = id;
            binding.textContent = bindings[id];
            binding.addEventListener('click', () => this._shortcutStartRecording(binding));
            row.appendChild(binding);
            const reset = document.createElement('button');
            reset.type = 'button';
            reset.className = 'shortcut-reset-btn';
            reset.textContent = this.t('shortcuts_reset');
            reset.disabled = bindings[id] === defaults[id];
            reset.addEventListener('click', () => {
                this._shortcutSetBinding(id, '');
                this._renderShortcutsSettings(el);
            });
            row.appendChild(reset);
            section.appendChild(row);
        }
        el.appendChild(section);

        const globalSection = document.createElement('section');
        globalSection.id = 'settShortcutsGlobal';
        globalSection.className = 'agent-settings-section';
        const gHeader = document.createElement('div');
        gHeader.className = 'agent-settings-section-header';
        const gH4 = document.createElement('h4');
        gH4.textContent = this.t('shortcuts_global_title');
        gHeader.appendChild(gH4);
        const gHint = document.createElement('p');
        gHint.textContent = this._shortcutGlobalAvailable()
            ? this.t('shortcuts_global_desc')
            : this.t('shortcuts_global_unavailable');
        gHeader.appendChild(gHint);
        globalSection.appendChild(gHeader);

        const row = document.createElement('div');
        row.className = 'shortcut-row';
        const label = document.createElement('span');
        label.className = 'shortcut-row-label';
        label.textContent = this.t('shortcuts_global_toggle');
        row.appendChild(label);
        const binding = document.createElement('button');
        binding.type = 'button';
        binding.className = 'shortcut-binding-btn';
        binding.dataset.shortcutGlobal = '1';
        binding.disabled = !this._shortcutGlobalAvailable();
        binding.textContent = this._shortcutGlobalBinding() || this.t('shortcuts_off');
        binding.addEventListener('click', () => {
            if (this._shortcutGlobalBinding()) {
                this._shortcutSetGlobalBinding('');
                this._renderShortcutsSettings(el);
            } else {
                this._shortcutStartRecording(binding, true);
            }
        });
        row.appendChild(binding);
        globalSection.appendChild(row);
        el.appendChild(globalSection);
    }

    _shortcutStartRecording(button, isGlobal = false) {
        this._shortcutCancelRecording();
        this._shortcutRecorder = { button, isGlobal };
        button.textContent = this.t('shortcuts_recording');
        button.classList.add('recording');
    }

    _shortcutCancelRecording() {
        const recorder = this._shortcutRecorder;
        this._shortcutRecorder = null;
        if (!recorder) return;
        recorder.button.classList.remove('recording');
    }

    _shortcutRecorderOnKey(ev) {
        let recorder = this._shortcutRecorder;
        if (!recorder) return;
        // The settings page re-rendered or navigated away — drop the stale
        // recorder instead of swallowing keys into a dead binding slot.
        if (!recorder.button || !recorder.button.isConnected) {
            this._shortcutRecorder = null;
            return;
        }
        // Popup-ESC router: with a popup open (async showMessage over the
        // settings page etc.), ESC belongs to the popup — this window-
        // capture dispatcher sits AHEAD of the router. The yield must happen
        // BEFORE consuming the event: preventDefault/stopPropagation here
        // would keep the document router from ever seeing it (codex round-2
        // #11).
        if (ev.key === 'Escape'
            && typeof this._popupEscapeTopLive === 'function'
            && this._popupEscapeTopLive()) {
            return;
        }
        ev.preventDefault();
        ev.stopPropagation();
        if (ev.key === 'Escape') {
            this._shortcutCancelRecording();
            this._renderShortcutsSettings(document.getElementById('settingsContent'));
            return;
        }
        const mods = [ev.ctrlKey && 'Ctrl', ev.altKey && 'Alt', ev.shiftKey && 'Shift', ev.metaKey && 'Meta']
            .filter(Boolean);
        // macOS Option composes letters into special characters; prefer the
        // physical ev.code so Ctrl+Option+O records as O, not ø.
        let key = String(ev.key || '');
        if (!/^[a-z0-9]$/i.test(key) && typeof ev.code === 'string') {
            const m = ev.code.match(/^Key([A-Z])$/);
            if (m) key = m[1];
        }
        // Wait for a full combination: at least one modifier plus a letter
        // or digit. Bare modifier presses keep waiting.
        if (!mods.length || !/^[a-z0-9]$/i.test(key)) return;
        const binding = mods.concat([key.toUpperCase()]).join('+');
        if (!this._shortcutParseable(binding)) return;
        const host = recorder.button.closest('.shortcuts-settings') || document.getElementById('settingsContent');
        if (!recorder.isGlobal) {
            const conflict = this._shortcutConflictFor(recorder.button.dataset.actionId, binding);
            if (conflict) {
                // Refuse the write and say which action owns the combination;
                // restore the row after a beat.
                this._shortcutCancelRecording();
                recorder.button.classList.add('conflict');
                recorder.button.textContent = this.t('shortcuts_conflict', { action: this.t(conflict.label) });
                setTimeout(() => {
                    if (!recorder.button.isConnected) return;
                    recorder.button.classList.remove('conflict');
                    recorder.button.textContent = this._shortcutBindings()[recorder.button.dataset.actionId] || '';
                }, 1800);
                return;
            }
        }
        if (recorder.isGlobal) {
            void this._shortcutSetGlobalBinding(binding).then(() => {
                this._shortcutCancelRecording();
                this._renderShortcutsSettings(host);
            });
        } else {
            this._shortcutSetBinding(recorder.button.dataset.actionId, binding);
            this._shortcutCancelRecording();
            this._renderShortcutsSettings(host);
        }
    }
