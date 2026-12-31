    // --- Terminal ---
    // Inputbox drafts are PER-SESSION: switching sessions must not leak an
    // unsent draft from session A into session B's input box.
    _inputboxDrafts = {};
    _inputboxOpenStates = {};
    _sessionLoadingTimeoutMs = 15000;
    _reconnectAttemptTimeoutMs = 15000;
    _reconnectOverlayGraceMs = 2000;
    // Attach-refresh resize confirmations retry every 1s while waiting for
    // omtc's applied-geometry frame. omtc suppresses the confirmation when
    // the PTY resize fails, so an open-ended retry keeps
    // attachSnapshotRefreshInFlight true forever — the session loading gate
    // never completes and the 15s reconnect-attempt timeout tears the WS
    // down in a loop (issue #93). Cap the wait by retry TICK (successful
    // send or not) instead: after this many ticks give up, unlock the
    // loading gates, pull one refresh-only snapshot, and let the
    // recover-size button (geometry re-anchored by that snapshot's #174
    // confirmation when the holder is new enough) be the manual way out.
    _attachResizeConfirmMaxAttempts = 5;
    // Output watchdog (R10): a runaway output stream (ssh into a hostile
    // host, cat of a huge file) can push bytes far faster than xterm.js can
    // parse, freezing the tab. The trigger is flush-side — bytes actually
    // written to xterm within a rolling window — because enqueue-side
    // accounting would false-positive on background tabs whose flush loop
    // is rAF-throttled while output keeps arriving (a parked `tail -f`).
    // While paused, output keeps enqueueing into the render buffer under a
    // hard memory cap; oldest chunks are dropped with a visible tear line.
    _outputWatchdogWindowMs = 10000;
    _outputWatchdogLimitBytes = 16 * 1024 * 1024;
    _outputWatchdogBufferHardLimitBytes = 64 * 1024 * 1024;
    // Weak reconnect hints (connDot pulse + collapsible popup capsule).
    _connDotReconnectTimer = null;
    _reconnectOverlayCollapsed = null; // null = expanded; else the collapsed overlay mode
    // Only reconnect-family states may be collapsed. Terminal states (ended,
    // E2E failures, identity-missing) require a user decision — hiding them
    // behind a capsule would bury the thing the user must see.
    _reconnectOverlayCollapsibleModes = new Set([
        'loading', 'loading-timeout', 'reconnect-prompt', 'disconnected',
    ]);

    _terminalT(key, vars = {}) {
        const mod = globalThis.__omtI18n;
        return mod ? mod.omtModuleT(this, key, vars) : key;
    }

    _terminalTHtml(key, vars = {}) {
        const mod = globalThis.__omtI18n;
        return mod ? mod.omtModuleTHtml(this, key, vars) : key;
    }

    _terminalThemeDark() {
        return {
            background: '#0c0e14', foreground: '#e0e6ef',
            cursor: '#64e6a2', cursorAccent: '#0c0e14',
            selectionBackground: '#1c4a37',
            // Keep selected cells readable even when Claude Code/Codex leave
            // ANSI attributes on the selected text. xterm otherwise keeps a
            // dark ANSI foreground (notably black/brightBlack) over the
            // selection highlight.
            selectionForeground: '#f0f6fc',
            // The old black (#484f58) and brightBlack (#6e7681) fell below
            // AA on this background. These are intentionally two nearby
            // greys so black remains visually quieter than brightBlack while
            // both stay legible in ordinary and dim output.
            black: '#9299a2', red: '#ff7b72', green: '#3fb950',
            yellow: '#d29922', blue: '#58a6ff', magenta: '#bc8cff',
            cyan: '#39c5cf', white: '#b1bac4',
            brightBlack: '#9da7b3', brightRed: '#ffa198', brightGreen: '#56d364',
            brightYellow: '#e3b341', brightBlue: '#79c0ff', brightMagenta: '#d2a8ff',
            brightCyan: '#56d4dd', brightWhite: '#f0f6fc',
        };
    }

    _terminalThemeLight() {
        // Readable default ANSI colors. The shared color theme supplies
        // surfaces, selection colors and any user overrides at runtime.
        return {
            background: '#f3f5f4', foreground: '#202e27',
            cursor: '#167447', cursorAccent: '#f3f5f4',
            selectionBackground: '#c9e6d5',
            selectionForeground: '#202e27',
            // On paper, dim applies 50% foreground opacity. Slightly deeper
            // ANSI hues keep muted status/help text from washing out while
            // retaining the warm editorial palette.
            black: '#0d0d0d', red: '#7a1313', green: '#145019',
            yellow: '#574000', blue: '#0d469e', magenta: '#6a1088',
            cyan: '#064e52', white: '#474033',
            brightBlack: '#474033', brightRed: '#972424', brightGreen: '#175017',
            brightYellow: '#583e00', brightBlue: '#174490', brightMagenta: '#6e2691',
            brightCyan: '#094e51', brightWhite: '#1a1a1a'
        };
    }

    _terminalColorKeyPrefix = 'term_color_scheme:';

    _terminalColorPreferenceKey(scope, id) {
        if (scope === 'global') return this._terminalColorKeyPrefix + 'global';
        if (!id) return null;
        // Preserve exact existing first segment (`this._serverUrl || this._deducedPrefix()`)
        // including `""` on root-path deployments so logged-in users keep saved preferences.
        const originNs = this._serverUrl || (typeof this._deducedPrefix === 'function' ? this._deducedPrefix() : '');
        const userNs = this._userId != null ? this._userId : 'local';
        return this._terminalColorKeyPrefix
            + JSON.stringify([originNs, userNs, scope, id]);
    }

    _normalizeTerminalColorPreference(preference) {
        const mode = preference?.mode;
        if (mode !== 'light' && mode !== 'dark') return null;
        const config = window.__omtTheme.validate({
            [mode]: { temperature: 70, custom: { terminal: preference.custom ?? {} } },
        });
        return { mode, custom: config[mode].custom.terminal };
    }

    _readTerminalColorPresets() {
        const presets = [
            { id: 'claude-light', name: 'claude-light', builtIn: true, mode: 'light', custom: {
                background: '#f8f3e9', foreground: '#2e2924', cursor: '#a34732', cursorAccent: '#f8f3e9',
                selectionBackground: '#ead2bf', selectionForeground: '#2e2924',
                black: '#342d25', red: '#a0322b', green: '#315c42', yellow: '#78531e',
                blue: '#355688', magenta: '#79426b', cyan: '#27646a', white: '#51473c',
            } },
            { id: 'codex-light', name: 'codex-light', builtIn: true, mode: 'light', custom: {
                background: '#f6f8fc', foreground: '#242b39', cursor: '#375cc5', cursorAccent: '#f6f8fc',
                selectionBackground: '#dbe4fa', selectionForeground: '#242b39',
                black: '#252d3a', red: '#a2293c', green: '#276248', yellow: '#745319',
                blue: '#2e55b3', magenta: '#7546a0', cyan: '#246575', white: '#475168',
            } },
            { id: 'pi-dark', name: 'pi-dark', builtIn: true, mode: 'dark', custom: {
                background: '#151824', foreground: '#e4e6f2', cursor: '#bdabff', cursorAccent: '#151824',
                selectionBackground: '#3d375a', selectionForeground: '#f0ecff',
                black: '#8d96b0', red: '#ff8f9c', green: '#8bd6ab', yellow: '#efc786',
                blue: '#8aaeff', magenta: '#cbadff', cyan: '#88d8e1', white: '#c6cbe2',
            } },
        ];
        try {
            const saved = JSON.parse(localStorage.getItem('omt_terminal_color_presets_v1'));
            for (const entry of Array.isArray(saved) ? saved : []) {
                if (typeof entry?.id !== 'string' || !entry.id.startsWith('custom-')
                    || typeof entry.name !== 'string' || !entry.name.trim() || entry.name.length > 64
                    || presets.some(preset => preset.id === entry.id)) continue;
                try {
                    const normalized = this._normalizeTerminalColorPreference(entry);
                    if (normalized) presets.push({ id: entry.id, name: entry.name, ...normalized });
                } catch (_) {}
            }
        } catch (_) {}
        return presets;
    }

    _saveTerminalColorPreset(name, preference, id) {
        name = name.trim();
        if (!name || name.length > 64) throw new Error(this.t('terminal_colors_preset_name_invalid'));
        const presets = this._readTerminalColorPresets();
        if (presets.some(preset => preset.id !== id && preset.name.toLowerCase() === name.toLowerCase())) {
            throw new Error(this.t('terminal_colors_preset_name_used'));
        }
        const editable = presets.filter(preset => !preset.builtIn);
        if (id && !editable.some(preset => preset.id === id)) {
            throw new Error(this.t('terminal_colors_preset_missing'));
        }
        const colors = this._normalizeTerminalColorPreference({
            mode: preference.mode,
            custom: this._terminalThemeForPreference(preference),
        });
        const preset = { id: id || 'custom-' + crypto.getRandomValues(new Uint32Array(4)).join('-'), name, ...colors };
        const updated = id ? editable.map(item => item.id === id ? preset : item) : [...editable, preset];
        localStorage.setItem('omt_terminal_color_presets_v1', JSON.stringify(updated));
        this.applyTerminalTheme();
        return preset;
    }

    _deleteTerminalColorPreset(id) {
        const editable = this._readTerminalColorPresets().filter(preset => !preset.builtIn);
        localStorage.setItem('omt_terminal_color_presets_v1',
            JSON.stringify(editable.filter(preset => preset.id !== id)));
        this.applyTerminalTheme();
    }

    _resolveSavedColorPreference(saved) {
        if (!saved || typeof saved !== 'object') return null;
        if (typeof saved.preset === 'string') {
            // Synced custom presets carry inline mode + custom colors so every
            // client renders the exact synced version even if another browser
            // restored an older local preset with the same ID.
            if ((saved.mode === 'light' || saved.mode === 'dark')
                && saved.custom && typeof saved.custom === 'object') {
                const normalized = this._normalizeTerminalColorPreference(saved);
                return normalized ? { ...normalized, preset: saved.preset } : null;
            }
            const preset = this._readTerminalColorPresets().find(item => item.id === saved.preset);
            if (preset) return { mode: preset.mode, custom: preset.custom, preset: preset.id };
            // Cross-client synced custom preset: fall back to inline mode/custom colors.
            if (saved.mode === 'light' || saved.mode === 'dark') {
                return this._normalizeTerminalColorPreference(saved);
            }
            return null;
        }
        return this._normalizeTerminalColorPreference(saved);
    }

    _readTerminalColorPreference(scope, id) {
        if (scope === 'session' && id) {
            const session = this.sessions?.find(item => item.id === id);
            if (session?.device_id
                && typeof this._deviceViewerTarget === 'function'
                && this._deviceViewerTarget(session.device_id)) {
                if (session.color_scheme) {
                    const synced = this._resolveSavedColorPreference(session.color_scheme);
                    if (synced) return synced;
                }
                // Only suppress local fallback when omtc explicitly recorded a color
                // mutation/clear for this session (`color_scheme_explicit === true`),
                // preserving pre-5.4.1 browser-local overrides on first upgrade.
                if (session.color_scheme_explicit === true) {
                    return null;
                }
            }
        } else if (scope === 'device' && id && typeof this._deviceViewerTarget === 'function'
            && this._deviceViewerTarget(id)) {
            const syncedRaw = this._deviceSyncedColorSchemes?.get(id);
            if (syncedRaw) {
                const synced = this._resolveSavedColorPreference(syncedRaw);
                if (synced) return synced;
            }
            if (this._deviceSyncedColorSchemeExplicit?.has(id)) {
                return null;
            }
        }
        const colorKey = this._terminalColorPreferenceKey(scope, id);
        if (!colorKey) return null;
        try {
            const saved = JSON.parse(localStorage.getItem(colorKey));
            return this._resolveSavedColorPreference(saved);
        } catch (_) {
            return null;
        }
    }

    _saveTerminalColorPreference(scope, id, preference) {
        const colorKey = this._terminalColorPreferenceKey(scope, id);
        if (!colorKey) throw new Error('Missing terminal color preference scope');
        let savedPayload = null;
        let syncPayload = null;
        if (preference) {
            if (preference.preset) {
                const preset = this._readTerminalColorPresets().find(p => p.id === preference.preset);
                if (!preset) {
                    throw new Error(this.t('terminal_colors_preset_missing'));
                }
                savedPayload = { preset: preset.id };
                // Include inline mode+custom for non-built-in presets so other omta clients
                // without this browser's custom preset ID still render the exact colors.
                syncPayload = preset.builtIn
                    ? { preset: preset.id }
                    : { preset: preset.id, mode: preset.mode, custom: preset.custom };
            } else {
                savedPayload = this._normalizeTerminalColorPreference(preference);
                syncPayload = savedPayload;
            }
        }
        const prevLocalRaw = localStorage.getItem(colorKey);
        if (savedPayload) {
            localStorage.setItem(colorKey, JSON.stringify(savedPayload));
        } else {
            localStorage.removeItem(colorKey);
        }
        let syncPromise = null;
        if (scope === 'session' && id) {
            const session = this.sessions?.find(item => item.id === id);
            if (session?.device_id && typeof this._deviceViewerTarget === 'function'
                && this._deviceViewerTarget(session.device_id)) {
                const syncKey = `session:${id}`;
                const syncStates = (this._colorSyncState ||= new Map());
                let state = syncStates.get(syncKey);
                if (!state) {
                    state = {
                        gen: 0,
                        baselineLocalRaw: prevLocalRaw,
                        baselineScheme: session.color_scheme ?? null,
                        baselineExplicit: Boolean(session.color_scheme_explicit),
                    };
                    syncStates.set(syncKey, state);
                }
                const myGen = ++state.gen;
                session.color_scheme = syncPayload || null;
                session.color_scheme_explicit = true;
                if (typeof this._syncCatalogColorScheme === 'function') {
                    syncPromise = this._syncCatalogColorScheme('session', id, syncPayload).then(() => {
                        if (syncStates.get(syncKey)?.gen === myGen) {
                            syncStates.delete(syncKey);
                        }
                    }, (err) => {
                        const cur = syncStates.get(syncKey);
                        if (cur && cur.gen === myGen) {
                            syncStates.delete(syncKey);
                            if (cur.baselineLocalRaw === null) localStorage.removeItem(colorKey);
                            else localStorage.setItem(colorKey, cur.baselineLocalRaw);
                            session.color_scheme = cur.baselineScheme;
                            session.color_scheme_explicit = cur.baselineExplicit;
                            this.applyTerminalTheme(id);
                        }
                        throw err;
                    });
                } else {
                    syncStates.delete(syncKey);
                }
            }
        } else if (scope === 'device' && id && typeof this._deviceViewerTarget === 'function'
            && this._deviceViewerTarget(id)) {
            const map = (this._deviceSyncedColorSchemes ||= new Map());
            const expSet = (this._deviceSyncedColorSchemeExplicit ||= new Set());
            const syncKey = `device:${id}`;
            const syncStates = (this._colorSyncState ||= new Map());
            let state = syncStates.get(syncKey);
            if (!state) {
                state = {
                    gen: 0,
                    baselineLocalRaw: prevLocalRaw,
                    baselineScheme: map.has(id) ? map.get(id) : undefined,
                    baselineExplicit: expSet.has(id),
                };
                syncStates.set(syncKey, state);
            }
            const myGen = ++state.gen;
            if (syncPayload) map.set(id, syncPayload);
            else map.delete(id);
            expSet.add(id);
            if (typeof this._syncCatalogColorScheme === 'function') {
                syncPromise = this._syncCatalogColorScheme('device', id, syncPayload).then(() => {
                    if (syncStates.get(syncKey)?.gen === myGen) {
                        syncStates.delete(syncKey);
                    }
                }, (err) => {
                    const cur = syncStates.get(syncKey);
                    if (cur && cur.gen === myGen) {
                        syncStates.delete(syncKey);
                        if (cur.baselineLocalRaw === null) localStorage.removeItem(colorKey);
                        else localStorage.setItem(colorKey, cur.baselineLocalRaw);
                        if (cur.baselineScheme === undefined) map.delete(id);
                        else map.set(id, cur.baselineScheme);
                        if (cur.baselineExplicit) expSet.add(id);
                        else expSet.delete(id);
                        for (const s of this.sessions || []) {
                            if (s.device_id === id) this.applyTerminalTheme(s.id);
                        }
                    }
                    throw err;
                });
            } else {
                syncStates.delete(syncKey);
            }
        }
        if (scope === 'global') {
            this.applyTerminalTheme();
        } else if (scope === 'session') {
            this.applyTerminalTheme(id);
        } else {
            for (const session of this.sessions || []) {
                if (session.device_id === id) this.applyTerminalTheme(session.id);
            }
        }
        return syncPromise;
    }

    _activeTerminalTheme(sessionId) {
        const preference = this._readTerminalColorPreference('session', sessionId)
            || this._readSessionDeviceColorPreference(sessionId)
            || this._readTerminalColorPreference('global');
        return this._terminalThemeForPreference(preference);
    }

    _readSessionDeviceColorPreference(sessionId) {
        const session = sessionId && this.sessions?.find(item => item.id === sessionId);
        return this._readTerminalColorPreference('device', session?.device_id);
    }

    _terminalThemeForPreference(preference) {
        const mode = preference?.mode || (document.body.classList.contains('theme-light') ? 'light' : 'dark');
        const base = mode === 'light' ? this._terminalThemeLight() : this._terminalThemeDark();
        if (preference?.preset) return { ...base, ...preference.custom };
        const theme = window.__omtTheme ? window.__omtTheme.terminal(base, mode) : base;
        if (preference) return { ...theme, ...preference.custom };
        // Terminal backdrop = 'ambient' (color scheme setting): the canvas
        // goes fully transparent so the page's ambient backdrop reads
        // uniformly across the terminal area instead of leaking in a frame
        // around an opaque canvas. allowTransparency is always on (see
        // _terminalOptions); solid mode simply keeps the opaque background.
        try {
            if (localStorage.getItem('omt_terminal_backdrop') === 'ambient') {
                theme.background = 'rgba(0, 0, 0, 0)';
            }
        } catch (_) {}
        return theme;
    }

    _terminalOptions(sessionId) {
        const userAgent = (typeof navigator !== 'undefined' && navigator.userAgent) || '';
        const isMacDesktopTerminal = !!(
            this._shellInfo
            && this._shellInfo.desktop_shell === true
            && this._shellInfo.platform === 'macos'
        );
        const isMacBrowserTerminal = !this.isMobile && !this._shellInfo && /Macintosh|Mac OS X/i.test(userAgent);
        return {
            ...this._readFontSettings(),
            theme: this._activeTerminalTheme(sessionId),
            // xterm applies this per rendered cell, after resolving the
            // actual foreground/background pair (16/256-colour ANSI and
            // low-contrast RGB alike). OFF by default (2026-10-06): the
            // brightening rewrote truecolor design colours of TUI apps —
            // claude's dark purples on the dark theme all lit up into a
            // strange purple (colour mode "broken"). The colour-scheme
            // setting "contrast boost" re-enables 4.5 for those who want
            // muddy CLI output readable at that cost.
            minimumContrastRatio: this._terminalContrastRatio(),
            // Always on so the backdrop switch (solid <-> ambient) can flip
            // the theme background live without rebuilding the terminal.
            // Cost: the renderer skips its opaque fast path.
            allowTransparency: true,
            cursorBlink: true,
            scrollback: 10000,
            convertEol: false,
            ...(isMacDesktopTerminal || isMacBrowserTerminal ? { macOptionIsMeta: true } : {}),
        };
    }

    // Low-contrast foreground boost (settings toggle, default OFF):
    // '1' = xterm minimumContrastRatio 4.5, anything else = 1 (faithful).
    _terminalContrastRatio() {
        try {
            if (localStorage.getItem('omt_terminal_contrast_boost') === '1') return 4.5;
        } catch (e) {}
        return 1;
    }

    _restoreCanvasRenderer(entry, { defer = true, reason = 'canvas-restore' } = {}) {
        if (!entry || !entry.term) return false;
        const repaint = () => {
            if (
                entry.rendererKind === 'canvas'
                && entry.canvasAddon
                && window.CanvasAddon
                && window.CanvasAddon.CanvasAddon
            ) {
                try { entry.canvasAddon.dispose(); } catch (e) {}
                try {
                    entry.canvasAddon = new window.CanvasAddon.CanvasAddon();
                    entry.term.loadAddon(entry.canvasAddon);
                } catch (error) {
                    console.warn('[omt] canvas renderer could not resume:', error);
                    try { entry.canvasAddon?.dispose(); } catch (_) {}
                    entry.canvasAddon = null;
                    entry.rendererKind = 'dom';
                }
            }
            if (entry.scheduler && typeof entry.scheduler.flush === 'function') {
                try { entry.scheduler.flush({ sendResize: false }); } catch (e) {}
            }
            const rows = entry.term?.rows;
            if (Number.isFinite(rows) && rows > 0) {
                try { entry.term.refresh(0, entry.term.rows - 1); } catch (e) {}
            }
        };
        if (defer) {
            const raf = typeof requestAnimationFrame === 'function'
                ? requestAnimationFrame
                : (cb) => setTimeout(cb, 0);
            raf(() => repaint(reason));
        } else {
            repaint(reason);
        }
        return true;
    }

    _repaintVisibleTerminals(reason) {
        if (document.hidden) return;
        const entries = this._splitView
            ? Object.values(this.terminals)
            : [this._entryForSession()];
        for (const entry of entries) {
            if (entry?.el?.getClientRects().length) {
                this._restoreCanvasRenderer(entry, { defer: false, reason });
            }
        }
    }

    // Push active theme palette (and the contrast-boost toggle) to every
    // open xterm instance.
    applyTerminalTheme(sessionId) {
        const ratio = this._terminalContrastRatio();
        const entries = sessionId ? [[sessionId, this.terminals?.[sessionId]]]
            : Object.entries(this.terminals || {});
        for (const [sid, entry] of entries) {
            if (!entry) continue;
            const theme = (entry.term || entry._subTerm?.term) ? this._activeTerminalTheme(sid) : null;
            if (entry.term && theme) {
                try {
                    entry.term.options.theme = theme;
                    entry.el?.style.setProperty('--term-instance-background', theme.background);
                } catch (e) {}
                try { entry.term.options.minimumContrastRatio = ratio; } catch (e) {}
            }
            if (entry._subTerm?.term && theme) {
                try {
                    entry._subTerm.term.options.theme = theme;
                    entry._subTerm.termWrap?.style.setProperty('--term-instance-background', theme.background);
                } catch (e) {}
                try { entry._subTerm.term.options.minimumContrastRatio = ratio; } catch (e) {}
            }
        }
        if (!sessionId) this._ephemeralShell?.syncTheme?.();
    }

    // Read persisted font settings from localStorage, clamped/defaulted.
    _readFontSettings() {
        const defaultFamily = "'JetBrains Mono', 'Fira Code', 'Cascadia Code', 'Consolas', monospace";
        const defaultSize = this.isMobile ? 11 : 14;
        let family = defaultFamily;
        let size = defaultSize;
        try {
            const famRaw = localStorage.getItem('term_font_family');
            if (famRaw && famRaw.trim().length > 0) family = famRaw;
            const sizeRaw = localStorage.getItem('term_font_size');
            const n = parseInt(sizeRaw, 10);
            if (Number.isFinite(n)) size = Math.max(10, Math.min(24, n));
        } catch (e) {}
        return { fontFamily: family, fontSize: size };
    }

    _readAcpDefaultFontSize() {
        try {
            const sizeRaw = localStorage.getItem('term_font_size');
            const n = parseInt(sizeRaw, 10);
            if (Number.isFinite(n)) return Math.max(10, Math.min(24, n));
        } catch (_) {}
        return 14;
    }

    _splitDefaultFontSize = 11;

    _sessionUsesSplitFont(sessionId) {
        const view = this._splitView;
        return !!view && (!view.expandedPane || view.expandedPane.sid !== sessionId);
    }

    _readSessionFontSize(sessionId, defaultSize = this._readFontSettings().fontSize) {
        const sessionFontKey = this._sessionFontKey(sessionId);
        if (sessionFontKey) {
            try {
                const size = Number(localStorage.getItem(sessionFontKey));
                if (Number.isInteger(size) && size >= 10 && size <= 24) return size;
            } catch (_) {}
        }
        if (this._isAcpSession?.(sessionId)) {
            return this._readAcpDefaultFontSize();
        }
        if (this._isPageSession?.(sessionId)) {
            return 14;
        }
        return this._sessionUsesSplitFont(sessionId) ? this._splitDefaultFontSize : defaultSize;
    }

    _sessionFontKey(sessionId) {
        if (!sessionId) return null;
        const originNs = this._serverUrl || (typeof this._deducedPrefix === 'function' ? this._deducedPrefix() : '');
        const userNs = this._userId != null ? this._userId : 'local';
        return 'term_session_font:' + JSON.stringify([originNs, userNs, sessionId])
            + (this._sessionUsesSplitFont(sessionId) ? ':split' : '');
    }

    _changeSessionFont(sessionId, adjustment) {
        const sessionFontKey = this._sessionFontKey(sessionId);
        if (!sessionFontKey) return;
        try {
            if (adjustment) {
                const next = this._readSessionFontSize(sessionId) + adjustment;
                localStorage.setItem(sessionFontKey, String(Math.min(24, Math.max(10, next))));
            } else localStorage.removeItem(sessionFontKey);
        } catch (_) { return; }
        this.applyFontSettings(sessionId);
        this._renderSplitChrome?.();
        this._syncNavDropdown?.();
    }

    _readTerminalAdvancedSettings() {
        let renderFlushMs = 5;
        let reconnectOverlayGraceMs = 2000;
        try {
            const raw = localStorage.getItem('term_render_flush_ms');
            const n = parseInt(raw, 10);
            if (Number.isFinite(n)) renderFlushMs = Math.max(0, Math.min(1000, n));

            const reconnectRaw = localStorage.getItem('term_reconnect_overlay_grace_ms');
            const reconnectMs = parseInt(reconnectRaw, 10);
            if (Number.isFinite(reconnectMs)) reconnectOverlayGraceMs = Math.max(0, Math.min(5000, reconnectMs));
        } catch (e) {}
        return { renderFlushMs, reconnectOverlayGraceMs };
    }

    // Persist font settings and apply live to every open terminal.
    _writeFontSettings({ fontFamily, fontSize }) {
        try {
            if (typeof fontFamily === 'string') localStorage.setItem('term_font_family', fontFamily);
            if (Number.isFinite(fontSize)) {
                const clamped = Math.max(10, Math.min(24, Math.round(fontSize)));
                localStorage.setItem('term_font_size', String(clamped));
            }
        } catch (e) { return false; }
        this['applyFontSettings']();
        return true;
    }

    _entryForSession(sessionId = this.currentSessionId) {
        if (!sessionId || !this.terminals) return null;
        return this.terminals[sessionId] || null;
    }

    _recordTerminalOperation(entry, operation, { phase = null, input = null, extra = null } = {}) {
        if (!this._debugMode || !this._terminalOperationHistory || !entry) return;
        this._terminalOperationHistory.record({
            sessionId: entry.sessionId,
            operation,
            phase,
            entry,
            input,
            extra,
        });
    }

    _ensureObserverDiagnosticsPageId() {
        if (!this._observerDiagnosticsPageId) {
            this._observerDiagnosticsPageId = 'page-' + Math.random().toString(36).slice(2, 10);
        }
        return this._observerDiagnosticsPageId;
    }

    _observerDiagnosticState(sessionId, entry, extra = {}) {
        const observer = entry?.observer || {};
        const channelId = typeof observer.channelId === 'string' ? observer.channelId : '';
        return {
            pageInstanceId: this._ensureObserverDiagnosticsPageId(),
            ...extra,
            sessionId: sessionId || null,
            currentSessionId: this.currentSessionId || null,
            terminalCount: Object.keys(this.terminals || {}).length,
            hasChannelId: channelId.length > 0,
            channelIdSuffix: channelId ? channelId.slice(-8) : null,
            hasResumeToken: !!(observer.resumeToken && observer.resumeToken.length > 0),
            lastAckedSeq: Number(observer.lastAckedSeq || 0),
            connectionEpoch: Number(observer.connectionEpoch || 0),
            sessionEpochHint: Number(observer.sessionEpochHint || 0),
            resumeResult: observer.resumeResult || null,
            helloPending: observer.helloPending === true,
            replayDone: observer.replayDone === true,
            reconnectAttempt: Number(entry?.reconnectAttempt || 0),
            reconnectAttemptActive: entry?.reconnectAttemptActive === true,
            wsConfirmed: entry?.wsConfirmed === true,
            e2eStatus: entry?.e2eStatus || null,
            e2eReady: entry?.e2eReady === true,
        };
    }

    _logObserverDiagnostic(eventName, sessionId, entry, extra = {}) {
        if (typeof console === 'undefined' || typeof console.info !== 'function') return;
        console.info('[observer-diag]', this._observerDiagnosticState(sessionId, entry, {
            event: eventName,
            ...extra,
        }));
    }

    _requestTerminalFit(sessionId = this.currentSessionId, reason = 'manual', options = {}) {
        const entry = this._entryForSession(sessionId);
        if (!entry || !entry.scheduler || typeof entry.scheduler.requestFit !== 'function') return false;
        entry.scheduler.requestFit(reason, options);
        return true;
    }

    // Push current font settings to every live xterm and ACP session instance.
    applyFontSettings(onlySessionId, fitReason = 'font-settings') {
        const { fontFamily, fontSize } = this._readFontSettings();
        const acpDefaultSize = this._readAcpDefaultFontSize?.() ?? 14;
        const acpDefaultScale = (acpDefaultSize / 14).toFixed(4);
        // Mirror into CSS custom properties so non-xterm widgets (ACP views,
        // Files tab, file editor, etc.) pick up the same font the user picked.
        try {
            const root = document.documentElement;
            if (root && root.style) {
                root.style.setProperty('--term-font-family', fontFamily);
                root.style.setProperty('--term-font-size', fontSize + 'px');
                root.style.setProperty('--acp-default-font-size', acpDefaultSize + 'px');
                root.style.setProperty('--acp-default-font-scale', acpDefaultScale);
            }
        } catch (e) {}
        for (const sid of onlySessionId ? [onlySessionId] : Object.keys(this.terminals || {})) {
            const entry = this.terminals[sid];
            if (!entry) continue;
            const resolvedSize = this._readSessionFontSize?.(sid, fontSize) ?? fontSize;
            if (entry.isPage) {
                void this._applyPageSessionFontSize?.(sid, resolvedSize);
            } else if (entry.isAcp) {
                const resolvedScale = (resolvedSize / 14).toFixed(4);
                try {
                    entry.el?.style?.setProperty('--acp-font-size', resolvedSize + 'px');
                    entry.el?.style?.setProperty('--acp-font-scale', resolvedScale);
                    entry.acpView?.root?.style?.setProperty('--acp-font-size', resolvedSize + 'px');
                    entry.acpView?.root?.style?.setProperty('--acp-font-scale', resolvedScale);
                    entry.acpView?._autoResizeTextarea?.();
                } catch (e) {}
            } else if (entry.term) {
                try {
                    entry.term.options.fontFamily = fontFamily;
                    entry.term.options.fontSize = resolvedSize;
                    if (fitReason) this._requestTerminalFit(sid, fitReason);
                } catch (e) {}
            }
            if (entry._subTerm?.term) {
                try {
                    entry._subTerm.term.options.fontFamily = fontFamily;
                    entry._subTerm.term.options.fontSize = resolvedSize;
                    if (fitReason) this._scheduleSubTermFit?.(sid);
                } catch (e) {}
            }
        }
    }

    // Long-press text selection on mobile (spec §5).
    //
    // Cross-file invariant: `gestures_methods.js:initGestures` registers
    // capture-phase touchstart/move/end on #terminal and early-returns
    // when `e.touches.length !== 2` *without* calling stopPropagation
    // (gestures_methods.js:24-26). Our bubble-phase listeners below rely
    // on that contract — if a future edit adds stopPropagation to the
    // single-touch path, long-press selection will silently break.
    _initDesktopSelectionMenu(entry) {
        // Desktop (mouse) counterpart of the Android long-press selection
        // menu: right-click over a live selection opens the same overlay
        // (preview / copy / folded copy / open link / cancel) anchored at
        // the pointer; right-click with no selection keeps the native
        // WebView/browser menu (no preventDefault).
        const { term, el } = entry;
        const browser = window.__omtTerminalBrowser;
        const ua = (typeof navigator !== 'undefined' && navigator.userAgent) || '';
        // Triple-gated against touch: the omtn-android WebView fires
        // contextmenu on long-press (must not fight the gesture), Android
        // Chrome keeps its system selection UI, and isMobile closes the
        // cold-start shell-info race for phones. A native desktop shell wins
        // over the responsive width bucket: narrow omtn-win/mac windows are
        // still mouse-driven desktops and need the same TUI arbitration.
        const androidChrome = !!(browser && browser.isAndroidChromeUserAgent
            && browser.isAndroidChromeUserAgent(ua));
        const desktopSelectionEnabled = () => {
            if (this._shellInfo && this._shellInfo.mobile_shell === true
                && (this._shellInfo.platform === 'android' || this._shellInfo.platform === 'ios')) return false;
            if (this._shellInfo?.desktop_shell === true) return !androidChrome;
            if (this.isMobile) return false;
            return !androidChrome;
        };
        const readSelectionSnapshot = () => {
            if (typeof term.hasSelection === 'function' && term.hasSelection()) {
                let pos = null;
                let text = '';
                try { pos = typeof term.getSelectionPosition === 'function'
                    ? term.getSelectionPosition() : null; } catch {}
                try { text = term.getSelection() || ''; } catch {}
                if (text.trim() && pos && pos.start && pos.end) {
                    return {
                        col: pos.start.x,
                        row: pos.start.y,
                        len: (pos.end.y - pos.start.y) * term.cols + pos.end.x - pos.start.x,
                        text,
                        range: {
                            start: { col: pos.start.x, row: pos.start.y },
                            end: { col: pos.end.x, row: pos.end.y },
                        },
                    };
                }
            }

            // WKWebView's DOM renderer can paint a real WebKit selection in
            // xterm's selectable row tree while xterm's own selection model
            // still reports hasSelection() === false. The field trace then
            // showed right mousedown/contextmenu at length 0, followed by
            // xterm's macOS rightClickSelectsWord creating a NEW selection —
            // too late for our old gate, so the native Paste-only menu won.
            // Treat a non-collapsed DOM selection whose BOTH endpoints belong
            // to this terminal as the selection the user actually right-clicked.
            try {
                const nativeSelection = document.getSelection?.();
                if (!nativeSelection || nativeSelection.rangeCount === 0 || nativeSelection.isCollapsed) return null;
                const anchor = nativeSelection.anchorNode;
                const focus = nativeSelection.focusNode;
                if (!anchor || !focus || !el.contains(anchor) || !el.contains(focus)) return null;
                const text = nativeSelection.toString();
                if (!text.trim()) return null;
                // WKWebView paints this selection while xterm's own model
                // stays empty. Recover the cell range from the row DOM so
                // the fold copy works there too; without a range the menu
                // degrades to raw DOM text (line breaks + indentation).
                const selectionText = window.__omtTerminalSelectionText;
                const range = selectionText
                    ? selectionText.domSelectionToRange(term, el, nativeSelection) : null;
                return { text, range, nativeDom: !range };
            } catch {
                return null;
            }
        };
        const openDesktopSelectionMenu = (snap, x, y) => {
            entry._selectionRange = snap.range || null;
            entry._desktopSelectionSnapshotText = snap.text;
            const selectionText = window.__omtTerminalSelectionText;
            entry._desktopSelectionSnapshot = snap.range && selectionText
                ? selectionText.captureTerminalSelection(term, snap.range, {
                    paragraphWrap: false,
                    urlRegex: window.__omtTerminalRuntime?.WEB_LINKS_URL_REGEX,
                }) : null;
            this._showTerminalSelectionOverlay(entry, {
                x, y, desktop: true,
                hasNewSelection: () => {
                    if (!term.hasSelection?.()) return false;
                    const current = readSelectionSnapshot();
                    return !!current && !menuMatchesSnapshot(current);
                },
            });
        };
        // 2026-09-20 stale-menu fix: a completed NEW selection must refresh
        // the open menu (position + snapshot), not be swallowed by an
        // "already open" guard — selecting another block without dismissing
        // the menu used to leave Copy pinned to the OLD selection. The only
        // legitimate skip is the SAME selection (range unchanged), which
        // keeps the menu from flickering on duplicate mouseup/touchend.
        const menuMatchesSnapshot = (snap) => {
            const menu = document.getElementById('terminalSelectionMenu');
            if (!menu || menu.dataset.session !== entry.sessionId) return false;
            const current = this._selectionRangeFingerprint?.(snap?.range || null);
            return menu.dataset.selFingerprint === current
                || (menu.dataset.selFingerprint === 'null' && current == null);
        };

        // A fullscreen TUI enables xterm mouse tracking, which disables
        // xterm's normal drag-to-select path. Without arbitration, an
        // ordinary drag is sent to the TUI: Claude paints its own dark
        // highlight, but term.hasSelection() remains false, so the following
        // right-click can only open the native Paste-only menu.
        //
        // Keep clicks useful to the TUI while making an actual drag a local
        // selection. We must own mousedown at window capture (before xterm),
        // then replay a click-sized press to xterm on mouseup. Once movement
        // crosses the threshold, programmatic selection owns the gesture and
        // no mouse press is sent to the remote program.
        const replayedMouseEvents = new WeakSet();
        let desktopDrag = null;
        const desktopDragSelectionEnabled = () => desktopSelectionEnabled()
            && this._shellInfo?.desktop_shell === true
            && term.modes?.mouseTrackingMode
            && term.modes.mouseTrackingMode !== 'none';
        const replayMouseEvent = (target, type, source, buttons) => {
            const replay = new MouseEvent(type, {
                bubbles: true,
                cancelable: true,
                button: 0,
                buttons,
                clientX: source.clientX,
                clientY: source.clientY,
                screenX: source.screenX,
                screenY: source.screenY,
                ctrlKey: source.ctrlKey,
                shiftKey: source.shiftKey,
                altKey: source.altKey,
                metaKey: source.metaKey,
                detail: source.detail,
            });
            replayedMouseEvents.add(replay);
            target.dispatchEvent(replay);
        };
        const clearDesktopDrag = () => {
            desktopDrag = null;
            window.removeEventListener('mousemove', windowMouseMoveCapture, true);
            window.removeEventListener('mouseup', windowMouseUpCapture, true);
        };
        const windowMouseMoveSelectionGuard = (event) => {
            // A ?1003 fullscreen TUI receives mouse movement even when no
            // button is held. Once a local desktop selection exists, letting
            // those hover reports reach xterm makes the remote TUI redraw the
            // alternate buffer and invalidate the selection before the user
            // can right-click it. Keep hover local until an explicit click,
            // cancel, copy, or terminal scroll dismisses the selection.
            if (desktopDrag || replayedMouseEvents.has(event)) return;
            if (!desktopDragSelectionEnabled() || !el.contains(event.target)) return;
            // A held cmd/ctrl means the user is aiming a link click: xterm's
            // Linkifier needs these moves to keep _currentLink fresh, or the
            // later _linkAtPosition check fails and the click opens nothing.
            if (event.metaKey || event.ctrlKey) return;
            let hasSelection = !!entry._selectionRange;
            if (!hasSelection && typeof term.hasSelection === 'function') {
                try { hasSelection = term.hasSelection(); } catch {}
            }
            if (!hasSelection) return;
            event.preventDefault();
            event.stopImmediatePropagation();
        };
        window.addEventListener('mousemove', windowMouseMoveSelectionGuard, true);
        const windowMouseMoveCapture = (event) => {
            if (!desktopDrag || replayedMouseEvents.has(event)) return;
            const dx = event.clientX - desktopDrag.startX;
            const dy = event.clientY - desktopDrag.startY;
            event.preventDefault();
            event.stopImmediatePropagation();
            if (!desktopDrag.selecting && Math.hypot(dx, dy) < 4) return;
            desktopDrag.selecting = true;
            const point = window.__omtLongPress?.touchToSelectionPoint?.(
                term,
                event.clientX,
                event.clientY,
            );
            if (!point) return;
            desktopDrag.selectionApplied = this._applyTerminalSelectionRange(
                entry,
                desktopDrag.start,
                { col: point.boundaryCol, row: point.row },
                { updateHandles: false },
            ) || desktopDrag.selectionApplied;
        };
        const windowMouseUpCapture = (event) => {
            if (!desktopDrag || replayedMouseEvents.has(event) || event.button !== 0) return;
            const gesture = desktopDrag;
            clearDesktopDrag();
            event.preventDefault();
            event.stopImmediatePropagation();
            if (gesture.selectionApplied) {
                // The drag became a programmatic selection: pop the SAME
                // overlay menu the plain-drag path pops. This call used to be
                // missing here — in a fullscreen TUI (mouse tracking on) the
                // selectionMouseUp path is preempted by this capture, so a
                // completed drag selection ended with NO menu at all
                // (omtn-win/mac field report). Deferred like
                // selectionMouseUp: let xterm finalize the selection first.
                setTimeout(() => {
                    if (typeof term.hasSelection !== 'function' || !term.hasSelection()) return;
                    const snap = readSelectionSnapshot();
                    if (!snap) return;
                    if (menuMatchesSnapshot(snap)) return;
                    openDesktopSelectionMenu(snap, event.clientX, event.clientY);
                }, 0);
                return;
            }
            replayMouseEvent(gesture.target, 'mousedown', gesture.down, 1);
            // xterm installs a document-level mouseup listener from inside the
            // replayed mousedown. WebView2 does not reliably bubble a synthetic
            // release from the canvas to that listener, leaving the remote TUI
            // with a stuck button-down. Dispatch the release at the listener's
            // actual owner in the next task, after xterm completed binding.
            setTimeout(() => replayMouseEvent(document, 'mouseup', event, 0), 0);
        };
        const windowMouseDownCapture = (event) => {
            if (replayedMouseEvents.has(event)) return;
            if (event.button === 2 && desktopSelectionEnabled() && el.contains(event.target)) {
                const snap = readSelectionSnapshot();
                if (!snap) return;
                entry._rightClickSelection = snap;
                entry._desktopLastContextMenuPrevented = false;
                event.preventDefault();
                event.stopImmediatePropagation();
                suppressNextNativeContextMenu();
                openDesktopSelectionMenu(snap, event.clientX, event.clientY);
                return;
            }
            if (event.button !== 0) return;
            if (!desktopDragSelectionEnabled() || !el.contains(event.target)) return;
            // cmd/ctrl+click is the open-link gesture. Resolve the URL from
            // the CLICK COORDINATES directly (the same detector the
            // long-press menu uses) instead of relying on xterm's Linkifier
            // hover state: a mouse resting on a spot the TUI has redrawn
            // leaves _currentLink stale, so the click opened nothing AND the
            // press was forwarded through mouse tracking to the remote
            // program, which tried to open the URL on its own (browserless)
            // side (2026-11-10 field report: codex answering cmd+clicks with
            // "cannot open link"). A hit consumes the event — xterm never
            // sees it, so nothing leaks to the PTY. A miss still lets xterm
            // see the real press so OSC 8 hyperlinks keep their
            // Linkifier-pairing path.
            if (event.metaKey || event.ctrlKey) {
                const runtime = window.__omtTerminalRuntime;
                const linkPoint = window.__omtLongPress?.touchToSelectionPoint?.(
                    term,
                    event.clientX,
                    event.clientY,
                );
                const url = linkPoint && runtime && typeof runtime.terminalHttpUrlAtCell === 'function'
                    ? runtime.terminalHttpUrlAtCell(
                        term.buffer.active,
                        linkPoint.row,
                        linkPoint.hitCol,
                        term.cols,
                        term,
                        false,
                    )
                    : null;
                if (url) {
                    event.preventDefault();
                    event.stopImmediatePropagation();
                    this._openTerminalSelectionUrl(url);
                }
                return;
            }
            const point = window.__omtLongPress?.touchToSelectionPoint?.(
                term,
                event.clientX,
                event.clientY,
            );
            if (!point) return;
            clearDesktopDrag();
            desktopDrag = {
                target: event.target,
                down: event,
                startX: event.clientX,
                startY: event.clientY,
                start: { col: point.boundaryCol, row: point.row },
                selecting: false,
                selectionApplied: false,
            };
            event.preventDefault();
            event.stopImmediatePropagation();
            window.addEventListener('mousemove', windowMouseMoveCapture, true);
            window.addEventListener('mouseup', windowMouseUpCapture, true);
        };
        window.addEventListener('mousedown', windowMouseDownCapture, true);
        // WKWebView decides whether to open its native menu before document
        // capture runs. Keep one window-capture listener installed from
        // terminal initialization, then arm it only after a selected right
        // mousedown. This reaches WebKit early enough while leaving ordinary
        // right-clicks alone. It also covers WebKit retargeting contextmenu
        // away from the terminal container.
        const clearContextMenuSuppressor = () => {
            if (entry._desktopContextMenuSuppressor) {
                entry._desktopContextMenuSuppressor = null;
            }
            if (entry._desktopContextMenuSuppressTimer != null) {
                clearTimeout(entry._desktopContextMenuSuppressTimer);
                entry._desktopContextMenuSuppressTimer = null;
            }
        };
        const suppressNextNativeContextMenu = () => {
            clearContextMenuSuppressor();
            const suppressor = (event) => {
                if (entry._desktopContextMenuSuppressor !== suppressor) return;
                const snap = entry._rightClickSelection;
                entry._rightClickSelection = null;
                event.preventDefault();
                event.stopImmediatePropagation();
                entry._desktopLastContextMenuPrevented = event.defaultPrevented === true;
                if (snap && !snap.nativeDom
                    && typeof term.hasSelection === 'function' && !term.hasSelection()) {
                    try { term.select(snap.col, snap.row, snap.len); } catch {}
                }
                clearContextMenuSuppressor();
            };
            entry._desktopContextMenuSuppressor = suppressor;
            entry._desktopContextMenuSuppressTimer = setTimeout(clearContextMenuSuppressor, 1000);
        };
        const windowContextMenuCapture = (event) => {
            const suppressor = entry._desktopContextMenuSuppressor;
            if (suppressor) {
                suppressor(event);
                return;
            }
            // mac ctrl+click synthesizes contextmenu (secondary-click
            // emulation); that gesture is the open-link click, so keep the
            // native menu out of its way.
            if (event.ctrlKey && desktopSelectionEnabled() && el.contains(event.target)) {
                event.preventDefault();
                event.stopImmediatePropagation();
                return;
            }
            // Some WKWebView paths emit contextmenu without mousedown. Claim
            // that event at the same early window phase, but only when its
            // target and live selection both belong to this terminal.
            if (!desktopSelectionEnabled() || !el.contains(event.target)) return;
            const snap = readSelectionSnapshot();
            if (!snap) return;
            event.preventDefault();
            event.stopImmediatePropagation();
            entry._desktopLastContextMenuPrevented = event.defaultPrevented === true;
            openDesktopSelectionMenu(snap, event.clientX, event.clientY);
        };
        window.addEventListener('contextmenu', windowContextMenuCapture, true);
        // #223: a completed left-button drag selection pops the SAME overlay
        // menu without a right-click. The TUI-tracking drag path (its own
        // replay pipeline) opens the menu itself and is excluded; a deferred
        // read lets xterm finalize the selection on the same mouseup.
        const selectionMouseUp = (e) => {
            if (e.button !== 0) return;
            if (!desktopSelectionEnabled()) return;
            if (entry._rightClickSelection) return;
            if (term.modes && term.modes.mouseTrackingMode && term.modes.mouseTrackingMode !== 'none') return;
            setTimeout(() => {
                if (typeof term.hasSelection !== 'function' || !term.hasSelection()) return;
                const snap = readSelectionSnapshot();
                if (!snap) return;
                if (menuMatchesSnapshot(snap)) return;
                openDesktopSelectionMenu(snap, e.clientX, e.clientY);
            }, 0);
        };
        // Window-capture, not el-scoped: the open selection menu is a fixed
        // overlay, and a fresh drag that ENDS on top of it never bubbles a
        // mouseup through el (xterm still finalizes the selection via its own
        // document-level mouseup). Listening at window capture lets the
        // refresh arbitration run for those releases too. Two skips: a
        // release that IS a menu interaction (the press started inside the
        // menu — clicking Copy is not a selection gesture), and the TUI
        // replay pipeline's synthetic releases (desktopDrag replays the
        // click to xterm via document; those are programmatic, not user
        // releases, and must not run the arbitration a second time).
        const menuInteractionPress = { active: false };
        const selectionMenuPressCapture = (e) => {
            if (e.button !== 0) return;
            const selMenu = document.getElementById('terminalSelectionMenu');
            menuInteractionPress.active = !!(selMenu && selMenu.contains(e.target));
        };
        const selectionMouseUpCapture = (e) => {
            if (replayedMouseEvents.has(e)) return;
            if (menuInteractionPress.active) return;
            if (!el.isConnected) return;
            selectionMouseUp(e);
        };
        window.addEventListener('mousedown', selectionMenuPressCapture, true);
        window.addEventListener('mouseup', selectionMouseUpCapture, true);
        entry._desktopSelectionMenuInitialized = true;
        entry._desktopLastContextMenuPrevented = false;
        entry._clearDesktopContextMenuSuppressor = clearContextMenuSuppressor;
        entry._disposeDesktopSelectionMenu = () => {
            clearDesktopDrag();
            window.removeEventListener('mousedown', windowMouseDownCapture, true);
            window.removeEventListener('mousemove', windowMouseMoveSelectionGuard, true);
            clearContextMenuSuppressor();
            window.removeEventListener('contextmenu', windowContextMenuCapture, true);
            window.removeEventListener('mousedown', selectionMenuPressCapture, true);
            window.removeEventListener('mouseup', selectionMouseUpCapture, true);
        };
        if (entry.disposables) {
            entry.disposables.push({ dispose: entry._disposeDesktopSelectionMenu });
        }
        // Snapshot the selection at right-button MOUSEDOWN: WebView2 (and
        // some browsers) clear the DOM selection before contextmenu fires,
        // leaving the menu handler empty-handed — the selection then died
        // for nothing and the native menu took over.
        el.addEventListener('mousedown', (e) => {
            if (e.button !== 2) return;
            entry._rightClickSelection = null;
            entry._desktopLastContextMenuPrevented = false;
            if (!desktopSelectionEnabled()) return;
            entry._rightClickSelection = readSelectionSnapshot();
            if (entry._rightClickSelection) {
                // Own the selected right-click at the first cancellable event.
                // Besides keeping it out of fullscreen TUI mouse tracking,
                // preventDefault stops xterm/WKWebView from focusing and
                // selecting its helper textarea (the native menu then showed
                // disabled Copy and painted the selection with an ugly dark
                // inactive shade).
                e.preventDefault();
                e.stopPropagation();
                suppressNextNativeContextMenu();
                openDesktopSelectionMenu(entry._rightClickSelection, e.clientX, e.clientY);
            }
        }, true);
        // The menu is position:fixed; once the selected rows scroll away it
        // anchors to nothing. Scroll events do not bubble but do capture-
        // propagate, so capture on el sees .xterm-viewport scrolls.
        // Mid-gesture (press fired, finger still down) a scroll must not tear
        // anything: the gesture owns the UI and its release decides.
        // Mobile shell clears the selection along with the menu: there is no
        // right-click re-open, so keeping the bare xterm highlight strands an
        // ownerless selection that the next tap or drag release would
        // resurrect into a full menu (the "selection without a long press"
        // field report). Desktop keeps the forget semantics — the selection
        // stays copyable via the right-click menu.
        el.addEventListener('scroll', () => {
            if (this._longPressSelecting === true) return;
            const menu = document.getElementById('terminalSelectionMenu');
            if (menu && menu.dataset && menu.dataset.session === entry.sessionId) {
                const si = this._shellInfo;
                const mobileShell = !!(si && si.mobile_shell === true
                    && (si.platform === 'android' || si.platform === 'ios'));
                this._hideTerminalSelectionOverlay(mobileShell
                    ? { clear: true }
                    : { clear: false, forget: true });
            }
        }, true);
    }

    _initSelectionCopyKeys(entry) {
        // Explicit copy chords over a live xterm selection:
        // - Cmd+C on mac (omtn-mac WKWebView + mac browsers): xterm selections
        //   are not native DOM selections, so the WebView's own Cmd+C copies
        //   nothing. Copy explicitly and keep the selection.
        // - Ctrl+Shift+C everywhere (Windows/Linux terminal convention):
        //   desktop copy-on-selection is gone, and plain Ctrl+C must keep
        //   sending SIGINT — this chord is the explicit-copy path alongside
        //   the right-click menu. With no live selection both chords fall
        //   through untouched (Ctrl+Shift+C reaches the shell as-is).
        const ua = (typeof navigator !== 'undefined' && navigator.userAgent) || '';
        const isMac = /Macintosh|Mac OS X/i.test(ua);
        const { term, el } = entry;
        el.addEventListener('keydown', (e) => {
            const key = String(e.key || '').toLowerCase() === 'c';
            if (!key) return;
            if (e.isComposing || e.keyCode === 229) return;
            const macCopy = isMac && e.metaKey && !e.ctrlKey && !e.altKey && !e.shiftKey;
            const chordCopy = e.ctrlKey && e.shiftKey && !e.metaKey && !e.altKey;
            if (!macCopy && !chordCopy) return;
            if (typeof term.hasSelection !== 'function' || !term.hasSelection()) return;
            e.preventDefault();
            e.stopPropagation();
            this._copyTerminalSelection(entry, { keepSelection: true, liveText: term.getSelection() });
        }, true);
    }

    _initLongPressSelection(entry) {
        const { term, el } = entry;
        const browser = window.__omtTerminalBrowser;
        const ua = (typeof navigator !== 'undefined' && navigator.userAgent) || '';
        const helpers = window.__omtLongPress;
        if (!helpers) return;  // Bundle assembly failed to register the module.
        const pathLinks = window.__omtTerminalPathLinks;
        const { touchToSelectionPoint, walkWordBounds } = helpers;
        // Android Chrome browsers keep system text selection, so the custom
        // word selection stays disabled there; the omtn-android WebView opts
        // back in via shell info. overlayMode additionally replaces the silent
        // copy-on-selection with an explicit copy overlay (the WebView's
        // navigator.clipboard is unreliable, and a visible confirmation beats
        // a silent write).
        // Dynamic on purpose: __OMT_SHELL__ is injected by the Android
        // WebView at an unpredictable moment (possibly after
        // DOMContentLoaded). Snapshots taken here, at entry creation,
        // stayed false for the whole session when injection lost that race
        // — long-press produced a bare xterm selection with no handles, no
        // menu, and no dismiss path. this._shellInfo is re-populated by the
        // late-injection watcher in app.js init(); re-read on every use.
        // Mobile-shell gate — omtn-android AND omtn-ios: both run the
        // selection overlay (highlight + drag handles + menu); desktop
        // shells and plain browsers keep native selection.
        const androidShellActive = () => !!(this._shellInfo
            && this._shellInfo.mobile_shell === true
            && (this._shellInfo.platform === 'android' || this._shellInfo.platform === 'ios'));
        const selectionEnabled = () => (browser && typeof browser.shouldEnableLongPressSelection === 'function'
            ? browser.shouldEnableLongPressSelection({ userAgent: ua, shellInfo: this._shellInfo })
            : !(browser && browser.isAndroidChromeUserAgent(ua)));
        const overlayMode = () => androidShellActive() && selectionEnabled();

        // Any tap outside the selection UI (session drawer button, gear
        // menu, page blank) must dismiss the selection itself, not just the
        // copy menu. touchstart ONLY: the selection gesture's touchend
        // opens the menu synchronously and the browser then synthesizes a
        // click on the same spot — a persistent click listener without the
        // menu closer's setTimeout(0) grace would tear that menu straight
        // down. No preventDefault/stopPropagation: the tapped control's own
        // handler must still run (opening the drawer, the gear menu…).
        // Registration must not depend on the late-injected shell state —
        // with no selection UI on screen the listener early-returns, so it
        // is harmless in every environment.
        // One document-capture listener per WINDOW, not per app instance:
        // stacking per-instance listeners (tests build several harnesses per
        // file) made the oldest one dismiss first, so the newest bailed at
        // the nothing-on-screen check and per-entry bookkeeping (the
        // suppress-press flag below) silently never ran. The listener
        // resolves the live app dynamically — the latest _init call wins.
        if (typeof window !== 'undefined' && !window.__omtSelectionDismissBound) {
            window.__omtSelectionDismissBound = true;
            const dismissSelection = (e) => {
                const app = window.__omtSelectionDismissApp;
                if (!app) return;
                // Mid-gesture (word-selection drag or handle adjustment):
                // this touch belongs to the gesture, not a dismiss.
                if (app._longPressSelecting === true) return;
                const entries = app.terminals ? Object.values(app.terminals) : [];
                if (entries.some(en => en && en._selectionHandleDragging === true)) return;
                const t = e.target;
                if (t && t.closest
                    && (t.closest('.term-sel-handle') || t.closest('#terminalSelectionMenu'))) return;
                // Nothing dismissable on screen: bail before hide() walks
                // every terminal (this listener sees every touchstart). Also
                // catch bare/ownerless live selections and stale xterm
                // DomRenderer selection paint left behind without handles/menu.
                const hasAnySelectionUi = !!(document.getElementById('terminalSelectionMenu')
                    || document.querySelector('.term-sel-handle'));
                const hasBareOrStaleSelection = !hasAnySelectionUi && entries.some((en) => {
                    if (!en || !en.term) return false;
                    const liveSel = typeof en.term.hasSelection === 'function' && en.term.hasSelection();
                    return liveSel || app._hasStaleTerminalSelectionPaint?.(en.term);
                });
                if (!hasAnySelectionUi && !hasBareOrStaleSelection) return;
                app._hideTerminalSelectionOverlay();
                // The dismiss gesture must not morph into a fresh press: a
                // slow "tap" (Android single-taps routinely land 400-700ms)
                // would otherwise fire the 500ms press timer on the tap spot
                // and pop a new selection menu right where the user tried to
                // close the old one. Flag ONLY the entry the dismiss landed
                // in — the same event's bubble phase reaches that entry's
                // touchstart handler, which consumes the flag and skips the
                // timer. Taps outside every term area leave no residue, so
                // the next real long-press selects normally.
                if (t && t.closest) {
                    for (const en of entries) {
                        if (en && en.el && en.el.contains(t)) {
                            en._suppressPressOnce = true;
                            break;
                        }
                    }
                }
            };
            document.addEventListener('touchstart', dismissSelection, { capture: true, passive: true });
        }
        if (typeof window !== 'undefined') window.__omtSelectionDismissApp = this;

        // While the Android selection UI is on screen, a mouse (or
        // WebView-synthesized mouse) tap must not move DOM focus: inside the
        // term area xterm's own element mousedown focuses its helper
        // textarea, and an accidental refocus after the suppression
        // attributes have been restored RAISES the soft keyboard; on the
        // selection UI itself (menu items / handles / link chooser) the
        // default focus-follows-mouse blurs the helper textarea and RETRACTS
        // an open keyboard (menu items live outside .xterm). The selection
        // must stay keyboard-neutral in both directions. preventDefault only
        // blocks the focus default; click still dispatches afterwards, so
        // outside-tap dismissal and menu item taps keep working. Menu items
        // and chooser entries activate via onclick; handle drags are pure
        // touch sequences. Overlay-mode gated: desktop right-click menus
        // never see this.
        if (!this._selectionFocusGuardBound) {
            this._selectionFocusGuardBound = true;
            document.addEventListener('mousedown', (e) => {
                const si = this._shellInfo;
                if (!(si && si.mobile_shell === true && (si.platform === 'android' || si.platform === 'ios'))) return;
                if (!document.getElementById('terminalSelectionMenu')
                    && !document.querySelector('.term-sel-handle')
                    && !document.querySelector('[data-terminal-link-chooser]')) return;
                const t = e.target;
                if (!(t && t.closest)) return;
                if (!(t.closest('.xterm')
                    || t.closest('#terminalSelectionMenu')
                    || t.closest('.term-sel-handle')
                    || t.closest('[data-terminal-link-chooser]'))) return;
                e.preventDefault();
            }, { capture: true });
        }

        let pressTimer = null;
        let startX = 0, startY = 0;
        let anchor = null;      // { row, wordStart, wordEnd } — half-open cell boundaries
        let dragging = false;
        // Path presses use handles even in browsers that keep native word selection.
        let pathSelection = false;
        const selectionOverlayActive = () => overlayMode() || pathSelection;
        // Tap-to-focus bookkeeping (see endSelectionGesture): the synthesized
        // tap whose mousedown we swallow no longer focuses the helper
        // textarea, so a plain tap on the term area re-focuses from our own
        // touch stream. These flags distinguish that tap from every gesture
        // that must stay keyboard-neutral.
        let pressFired = false;         // the 500ms press timer ran
        let movedBeyondSlop = false;    // >=6px — the touch became a scroll
        let tapFocusSuppressed = false; // this touch just dismissed the selection UI
        // Release-time veto bookkeeping (see endSelectionGesture): when the
        // press fired and the release proves the gesture was never a
        // long-press intent, what the press built is torn back down.
        let pressFiredAt = 0;           // when the press timer fired
        let postPressMove = 0;          // furthest px the contact strayed
                                        // from the press anchor after the
                                        // press fired (displacement, NOT path
                                        // length — see the touchmove below)

        // Flick-abort: a scroll that started too slowly to cancel the press
        // timer (under 6px for 500ms — hold-then-drag reads do this) still
        // looks like a flick the moment the finger takes off. If the moves
        // right after the press fires are that fast, tear the selection down
        // and hand the gesture back to the touch-scroll shim
        // (entry.touchScrollShim.rebegin) instead of hijacking the scroll.
        // Empirically tuned, one-way by design: an eager selection-extension
        // flick inside the window is sacrificed (re-select) so that every
        // scroll-intent flick survives; a fast move after the window only
        // leaves the selection standing — dismissable via the overlay on
        // release. The 3.52.12 handle-only rework dropped this arbitration
        // along with the direct drag-to-extend, and slow-start scrolls were
        // left hijacked again until the finger lifted.
        const FLICK_ABORT_SPEED = 0.5;      // px per ms (≈500px/s — deliberate
                                            // selection drags stay well below)
        const FLICK_ABORT_SAMPLES = 2;      // consecutive fast moves required
        const FLICK_ABORT_WINDOW_MS = 400;  // only shortly after press fired
        let selectionStartedAt = 0;
        let lastMoveT = 0, lastMoveX = 0, lastMoveY = 0, fastMoveStreak = 0;

        const applySelection = (start, end) => this._applyTerminalSelectionRange(
            entry,
            start,
            end,
            { updateHandles: selectionOverlayActive() },
        );

        const cancelTimer = () => {
            if (pressTimer) { clearTimeout(pressTimer); pressTimer = null; }
        };

        // Stand the PENDING press down (movement cancelled it): timer off,
        // slop latched, the touchstart soft-input arming restored. Exposed on
        // the entry as cancelPendingLongPress because the touch-scroll shim's
        // document-capture stopPropagation (terminal_runtime.js moveTo)
        // severs the el-level touchmove that used to run this — the shim
        // calls it via onGestureEngage when it takes the gesture over, or a
        // 6px-then-hold drag let the 500ms timer fire the selection
        // mid-scroll (codex review P1, 2026-11-10). A press that already
        // fired (dragging) owns its own end paths and is left alone.
        const standDownPendingPress = () => {
            if (dragging) return;
            cancelTimer();
            movedBeyondSlop = true;
            this._longPressSelecting = false;
            this._syncAllInputModes?.();
        };
        entry.cancelPendingLongPress = standDownPendingPress;

        // Pointer events describe the physical contact even when WebView
        // does not deliver its matching touchmove/end (e.g. an IME focus
        // transition). A moved or released contact cannot become a press
        // merely because the touch-only timer is still pending.
        let pressPointerId = null;
        el.addEventListener('pointerdown', (e) => {
            if (e.pointerType === 'touch') pressPointerId = e.pointerId;
        }, { capture: true, passive: true });
        const observePressPointer = (e) => {
            if (e.pointerType !== 'touch' || e.pointerId !== pressPointerId) return;
            const ended = e.type !== 'pointermove';
            if (ended) pressPointerId = null;
            if (!overlayMode() || !pressTimer) return;
            const moved = e.type !== 'pointercancel'
                && Math.hypot(e.clientX - startX, e.clientY - startY) >= 6;
            if (!ended && !moved) return;
            cancelTimer();
            movedBeyondSlop ||= moved;
            if (e.type === 'pointercancel') tapFocusSuppressed = true;
            this._longPressSelecting = false;
            // Do not change the focused textarea during pointerup. WebView
            // is still dispatching the tap; input-connection changes here
            // can consume its touchend and prevent tap-to-focus.
            if (e.type !== 'pointerup') this._syncAllInputModes?.();
        };
        for (const type of ['pointermove', 'pointerup', 'pointercancel']) {
            el.addEventListener(type, observePressPointer, { capture: true, passive: true });
        }

        // Release guard: after the WebView/Chromium fires its own long-press
        // takeover, it can swallow the gesture's release entirely — no
        // touchend/touchcancel reaches the page. Instead a full mouse tap
        // (mousedown → mouseup → click) is synthesized on release: xterm's
        // mousedown handler clears the programmatic selection and the click
        // hits the menu closer, tearing the fresh menu down — highlight +
        // handles stayed, the menu never appeared (confirmed on Chromium
        // touch emulation; the omtn-android WebView shows the same
        // signature). While the press gesture is live, the guard consumes
        // the whole synthesized sequence at document-capture (before xterm's
        // element listeners) and finishes the gesture; a real touchend /
        // touchcancel ends it directly.
        let releaseGuard = null;
        let releaseGuardFallback = null;
        let releaseGuardDeadline = null;
        const removeReleaseGuard = () => {
            if (releaseGuardFallback) { clearTimeout(releaseGuardFallback); releaseGuardFallback = null; }
            if (releaseGuardDeadline) { clearTimeout(releaseGuardDeadline); releaseGuardDeadline = null; }
            if (!releaseGuard) return;
            document.removeEventListener('touchstart', releaseGuard, { capture: true });
            document.removeEventListener('touchend', releaseGuard, { capture: true });
            document.removeEventListener('touchcancel', releaseGuard, { capture: true });
            document.removeEventListener('mousedown', releaseGuard, { capture: true });
            document.removeEventListener('mouseup', releaseGuard, { capture: true });
            document.removeEventListener('click', releaseGuard, { capture: true });
            releaseGuard = null;
        };
        const finishReleaseGuard = (e) => {
            removeReleaseGuard();
            endSelectionGesture(e);
        };
        const installReleaseGuard = () => {
            removeReleaseGuard();
            releaseGuard = (e) => {
                // A handle-adjustment stream is not this gesture's release;
                // the handle's own finish re-opens the menu.
                if (entry._selectionHandleDragging === true) return;
                if (e.type === 'touchstart') {
                    // The original long-press stream has already ended if a
                    // fresh one-finger stream can begin. Its release may have
                    // been swallowed completely by the WebView, leaving this
                    // guard alive. Retire it WITHOUT cancelling the new
                    // touch: that touch may be the user's first tap on Copy,
                    // Open link, Cancel, or a drag handle and must reach its
                    // own touchend/click normally. A second finger added to
                    // the still-live original stream has touches.length > 1
                    // and remains owned by the gesture handlers below.
                    if (!e.touches || e.touches.length === 1) {
                        finishReleaseGuard(null);
                    }
                    return;
                }
                if (e.type === 'mousedown' || e.type === 'mouseup') {
                    // Synthesized tap beginning: swallow it before xterm's
                    // element listeners can clear the selection or steal
                    // focus. The gesture ends on the trailing click (or the
                    // fallback timer, should the click be suppressed).
                    try { e.preventDefault(); e.stopImmediatePropagation(); } catch {}
                    if (e.type === 'mousedown' && !releaseGuardFallback) {
                        releaseGuardFallback = setTimeout(() => {
                            releaseGuardFallback = null;
                            if (releaseGuard) finishReleaseGuard(null);
                        }, 150);
                    }
                    return;
                }
                if (e.type === 'click') {
                    try { e.preventDefault(); e.stopImmediatePropagation(); } catch {}
                }
                finishReleaseGuard(e);
            };
            document.addEventListener('touchstart', releaseGuard, { capture: true, passive: true });
            document.addEventListener('touchend', releaseGuard, { capture: true, passive: false });
            document.addEventListener('touchcancel', releaseGuard, { capture: true, passive: false });
            document.addEventListener('mousedown', releaseGuard, { capture: true, passive: false });
            document.addEventListener('mouseup', releaseGuard, { capture: true, passive: false });
            document.addEventListener('click', releaseGuard, { capture: true, passive: false });
            // No event at all must not wedge _longPressSelecting and its
            // input-mode suppression forever. This is deliberately generous
            // enough for a long hold; an earlier new touch retires the guard
            // synchronously via the branch above.
            releaseGuardDeadline = setTimeout(() => {
                releaseGuardDeadline = null;
                if (releaseGuard) finishReleaseGuard(null);
            }, 10000);
        };

        el.addEventListener('touchstart', (e) => {
            entry._longPressTouchedUrl = null;
            entry._longPressTouchedRange = null;
            if (e.touches.length !== 1) {
                cancelTimer();
                // A multi-touch start is never a press, and the pinch
                // handler (container capture) stops this event before the
                // consume site below — drop any dismiss-suppression flag
                // here or it would silently swallow the next single-touch
                // long-press.
                entry._suppressPressOnce = false;
                // Disarm only the touchstart soft-input arming (the press
                // never fired); a live post-press gesture keeps its own end.
                // The resync matters: the arming flipped the textarea to
                // inputmode=none/readOnly, and the boolean alone does not
                // put those attributes back.
                if (!dragging) {
                    this._longPressSelecting = false;
                    this._syncAllInputModes?.();
                }
                anchor = null;
                dragging = false;
                return;
            }
            startX = e.touches[0].clientX;
            startY = e.touches[0].clientY;
            cancelTimer();
            pressFired = false;
            pathSelection = false;
            movedBeyondSlop = false;
            tapFocusSuppressed = false;
            pressFiredAt = 0;
            postPressMove = 0;
            // Soft-input suppression must be armed from the first frame of
            // the touch, not from the 500ms timer: the WebView's own
            // long-press takeover (and the mouse tap it synthesizes) can
            // focus the helper textarea before the timer fires, and an IME
            // opening mid-press pans/resizes the viewport and scrambles the
            // selection geometry. A quick tap disarms on release before the
            // WebView synthesizes the tap's mouse events, so tap-to-type is
            // unaffected. Scrolling is unaffected too: the touch-scroll shim
            // gates on entry.longPressSelectionDrag, which stays false until
            // the press actually fires.
            if (overlayMode()) {
                this._longPressSelecting = true;
                this._syncAllInputModes?.();
            }
            // This touch just dismissed the selection UI (see dismissSelection
            // in _initLongPressSelection): the gesture's intent is "close",
            // and it must be able to run its course without the 500ms timer
            // popping a new selection under the finger — even when the
            // "tap" is slow (Android single-taps land 400-700ms) or the
            // WebView swallows the release entirely. Single-use flag, set on
            // this entry only; the touchend still restores the input mode.
            if (entry._suppressPressOnce === true) {
                entry._suppressPressOnce = false;
                // No press timer runs, but the WebView can still swallow this
                // gesture's release after its own takeover — without the
                // guard the latched _longPressSelecting would wedge the
                // dismiss path for the rest of the session.
                if (overlayMode()) installReleaseGuard();
                // The dismiss gesture must stay keyboard-neutral (see
                // endSelectionGesture): no tap-to-focus on release.
                tapFocusSuppressed = true;
                return;
            }
            // 500ms: matches native text-selection long-press timing and keeps
            // "touch down, hold while reading, then drag" scrolls from firing
            // the press. Movement cancels the timer (see the touchmove below).
            pressTimer = setTimeout(() => {
                pressTimer = null;
                pressFired = true;
                pressFiredAt = Date.now();
                // Every overlay-mode press arms the release guard, including
                // the bail-out paths below (blank line/word,
                // failed cell mapping): after the WebView's long-press
                // takeover the release may only arrive as a synthesized
                // mouse tap, and without the guard nothing would stand the
                // touchstart soft-input arming back down — _longPressSelecting
                // (and with it the dismiss listeners and the input mode)
                // would wedge for the rest of the session.
                if (overlayMode()) installReleaseGuard();
                const point = touchToSelectionPoint(term, startX, startY);
                if (!point) return;
                const { hitCol, row } = point;
                const line = term.buffer.active.getLine(row);
                const lineText = line ? line.translateToString(true) : '';
                // hitCol is a cell column; wide glyphs make it diverge from the
                // string index pathAtLineColumn expects.
                const firstCell = line?.getCell?.(hitCol)?.getWidth() === 0 ? hitCol - 1 : hitCol;
                const strIdx = line && pathLinks ? pathLinks.stringIndexAtCell(line, firstCell) : hitCol;
                const terminalRuntime = window.__omtTerminalRuntime;
                const touchedUrl = terminalRuntime
                    && typeof terminalRuntime.terminalHttpUrlAtCell === 'function'
                    ? terminalRuntime.terminalHttpUrlAtCell(term.buffer.active, row, hitCol, term.cols,
                        term, false)
                    : null;
                // URL wins over a filesystem-looking continuation such as
                // `/docs/start` on the second physical row of a wrapped URL.
                const pathMatch = !touchedUrl && pathLinks
                    ? pathLinks.pathAtLineColumn(lineText, strIdx)
                    : null;
                if (!pathMatch && !selectionEnabled()) return;
                // A visually blank line has no word to select. Selecting a
                // blank cell leaves handles on screen with no copyable text
                // and no way to dismiss them except starting over.
                if (!lineText || !lineText.trim()) return;
                // Word bounds are string indexes over lineText; term.select()
                // and the drag handles speak cell columns. Convert both ends
                // (wide glyphs make the two diverge) — feeding string indexes
                // to applySelection shifted the selection by one cell per
                // wide glyph before the finger.
                const { start, end } = pathMatch || walkWordBounds(lineText, strIdx);
                // A word range covering only whitespace (the blank tail of a
                // short row — walkWordBounds returns strIdx..strIdx+1 past the
                // trimmed end — or a lone space) has nothing to highlight: it
                // used to leave handles and a menu floating over an invisible
                // selection.
                if (!lineText.slice(start, end).trim()) return;
                pathSelection = !!pathMatch;
                if (pathSelection && !overlayMode()) installReleaseGuard();
                const { startCell, endCell } = line && pathLinks
                    ? pathLinks.cellRangeForStringRange(line, start, end)
                    : { startCell: start, endCell: end };
                anchor = { row, wordStart: startCell, wordEnd: endCell };
                dragging = true;
                selectionStartedAt = Date.now();
                lastMoveT = selectionStartedAt;
                lastMoveX = startX;
                lastMoveY = startY;
                fastMoveStreak = 0;
                if (selectionOverlayActive()) {
                    // Suppress the silent copy-on-selection while the drag is
                    // active and pause the Android touch-scroll shim so the
                    // drag extends the selection instead of scrolling.
                    this._longPressSelecting = true;
                    // Keep soft input from popping over the drag (an IME
                    // opening resizes the viewport and scrambles the selection
                    // geometry). An IME that is ALREADY open is left alone —
                    // see _syncInputMode for why closing it is worse.
                    this._syncAllInputModes?.();
                }
                // BOTH modes pause the touch-scroll shim for the drag.
                // Non-overlay browsers (plain iOS Safari) drive the selection
                // extension directly from el-level touchmove — without the
                // flag the shim's 6px gate engages on the first horizontal
                // move and its stopPropagation severs that path (codex review
                // P2, 2026-11-10: a word selected by long-press could no
                // longer be extended by dragging).
                entry.longPressSelectionDrag = true;
                if (!applySelection(
                    { col: startCell, row },
                    { col: endCell, row },
                )) return;
                if (touchedUrl) {
                    entry._longPressTouchedUrl = touchedUrl;
                    entry._longPressTouchedRange = {
                        start: { ...entry._selectionRange.start },
                        end: { ...entry._selectionRange.end },
                    };
                }
                try { navigator.vibrate?.(15); } catch {}
                // Open the copy menu the moment the selection is established
                // instead of waiting for touchend: after the WebView fires its
                // own long-press takeover (contextmenu), it does not reliably
                // deliver that release to the page — the highlight and handles
                // stayed up with no menu until the user dragged a handle.
                if (selectionOverlayActive()) {
                    // The keyboard (if any) stays open — see
                    // _settleImeThenShowSelectionUi for why closing it was
                    // worse. Only the caret pan is undone and the menu is
                    // clamped above the IME.
                    this._settleImeThenShowSelectionUi(entry, { x: startX, y: startY });
                }
            }, 500);
        }, { passive: true });

        const extendSelectionTo = (clientX, clientY) => {
            if (!dragging || !anchor) return;
            const point = touchToSelectionPoint(term, clientX, clientY);
            if (!point) return;
            const { boundaryCol, row } = point;
            const beforeWord = row < anchor.row
                || (row === anchor.row && boundaryCol < anchor.wordStart);
            const afterWord = row > anchor.row
                || (row === anchor.row && boundaryCol > anchor.wordEnd);
            if (afterWord) {
                if (!applySelection(
                    { col: anchor.wordStart, row: anchor.row },
                    { col: boundaryCol, row },
                )) return;
            } else if (beforeWord) {
                if (!applySelection(
                    { col: boundaryCol, row },
                    { col: anchor.wordEnd, row: anchor.row },
                )) return;
            } else {
                if (!applySelection(
                    { col: anchor.wordStart, row: anchor.row },
                    { col: anchor.wordEnd, row: anchor.row },
                )) return;
            }
        };

        const abortLongPressSelection = (clientY) => {
            // Unreachable today (dragging is only set inside the timer
            // callback, which nulls pressTimer first), but a future path
            // setting dragging outside it must not leave a pending press
            // able to fire mid-scroll.
            cancelTimer();
            dragging = false;
            anchor = null;
            this._longPressSelecting = false;
            entry.longPressSelectionDrag = false;
            entry._selectionRange = null;
            entry._longPressTouchedUrl = null;
            entry._longPressTouchedRange = null;
            try { term.clearSelection(); } catch {}
            // The press already opened the menu (menu-at-press since 3.52.12):
            // take the whole overlay — highlight, handles, menu — straight
            // down. The release guard stays armed: the WebView that fired the
            // long-press takeover can still swallow this gesture's release,
            // and endSelectionGesture exits cleanly through its no-selection
            // branch.
            this._hideTerminalSelectionOverlay();
            this._syncAllInputModes?.();
            // The shim bailed at the selection gate on its last move; restart
            // its tracking from the current finger position so the same
            // gesture continues as a scroll.
            entry.touchScrollShim?.rebegin?.(clientY);
        };

        // xterm's own Viewport registers a touchmove on .xterm that scrolls by
        // setting viewport.scrollTop directly — bypassing scrollLines, the
        // Android touch-scroll shim's selection gate, and preventDefault (it
        // runs on a child element before this el's bubble listeners). During
        // an overlay-mode selection gesture (press fired, finger still down)
        // the move is swallowed in the CAPTURE phase (el is .xterm's parent,
        // so capture runs first): with visible drag handles, adjusting the
        // selection is handle-only, so a drag anywhere in the term area must
        // not reshape the selection — only flick-abort sampling (see the
        // branch below) runs before the swallow.
        el.addEventListener('touchmove', (e) => {
            if (e.touches.length !== 1) { cancelTimer(); dragging = false; return; }
            if (selectionOverlayActive() && dragging) {
                // With visible drag handles, adjusting the selection is
                // handle-only — a drag anywhere in the term area must not
                // reshape it — but the moves are still speed-sampled first:
                // a flick right after the press fired is a slow-start scroll
                // that slipped past the 6px timer cancel, not selection
                // intent, and hands the gesture back to the scroll shim.
                const x = e.touches[0].clientX;
                const y = e.touches[0].clientY;
                const now = Date.now();
                const dt = now - lastMoveT;
                const step = Math.hypot(x - lastMoveX, y - lastMoveY);
                // Displacement from the press anchor, never path length:
                // WKWebView streams touchmoves for a held-still finger
                // (capacitive centroid wobble, sub-px per frame), and summed
                // |Δ| crosses the 6px travel gate within a few hundred ms —
                // every iPad long-press release read as scroll intent and
                // tore the fresh selection down. Wobble oscillates AROUND the
                // anchor, so its displacement stays small; a real slow-start
                // drag strays monotonically and still crosses.
                postPressMove = Math.max(postPressMove,
                    Math.hypot(x - startX, y - startY));
                const speed = dt > 0 ? step / dt : 0;
                fastMoveStreak = speed >= FLICK_ABORT_SPEED ? fastMoveStreak + 1 : 0;
                lastMoveT = now;
                lastMoveX = x;
                lastMoveY = y;
                e.stopPropagation();
                e.preventDefault();
                if (fastMoveStreak >= FLICK_ABORT_SAMPLES
                    && now - selectionStartedAt <= FLICK_ABORT_WINDOW_MS) {
                    abortLongPressSelection(y);
                }
                return;
            }
            if (!dragging) {
                const dx = e.touches[0].clientX - startX;
                const dy = e.touches[0].clientY - startY;
                // 6px matches the mobile touch-scroll shim's engagement
                // threshold (terminal_runtime.js installMobileTouchScroll):
                // any movement that can already have scrolled the viewport must
                // permanently cancel the pending press. The old 10px gap let a
                // slow drift fire the timer mid-scroll, hijacking the gesture.
                if (Math.hypot(dx, dy) >= 6) standDownPendingPress();
                return;
            }
            // Non-overlay browsers keep the direct drag-to-extend gesture:
            // they have no drag handles, so the finger itself is the only
            // adjustment tool.
            extendSelectionTo(e.touches[0].clientX, e.touches[0].clientY);
            // Same shape as the overlay drag branch above: stopPropagation
            // is required — xterm's own Viewport touchmove does
            // scrollTop += deltaY and preventDefault cannot stop another JS
            // listener, so without it the text kept scrolling under the
            // extending selection (codex round-2 P2, real-xterm repro).
            e.stopPropagation();
            e.preventDefault();
        }, { capture: true, passive: false });

        // touchend and touchcancel share one ending. The press itself already
        // opened the copy menu when the selection was established, so a plain
        // release normally has nothing left to build — the fallback show only
        // covers a menu that is gone (dismissed mid-gesture by a second
        // finger). Canceling the event is still required either way: the
        // WebView would otherwise synthesize mousedown/click on the terminal,
        // xterm's mousedown handler clears the programmatic selection, and the
        // synthesized click races the menu closer's setTimeout(0)
        // registration, tearing the fresh menu straight down.
        const endSelectionGesture = (e) => {
            // A drag handle is mid-adjustment: this touchend belongs to a
            // second finger that tapped the terminal, not to the selection
            // gesture. Stand down — resetting the flags or re-showing the
            // overlay here would break the shim gate and un-hide the menu
            // under the user's finger; the handle's own finish re-opens it.
            if (entry._selectionHandleDragging === true) return;
            // Release-time veto for the 500ms press gate (overlay mode only —
            // non-overlay browsers keep the direct drag-to-extend, whose
            // travelled releases ARE deliberate selections). The gate
            // overlaps the Android tap touch-duration distribution (single
            // taps land 400-700ms), so a plain tap arms the press timer and
            // the menu pops while the finger is still down; a slow-start
            // drag (rest >=500ms, then move) fires it mid-gesture with every
            // move swallowed by handle-only arbitration. Both are gestures
            // with no long-press intent: undo what the press built when the
            // release lands <150ms after the press fired (a real long-press
            // holds to read the menu and the haptic) or the finger travelled
            // after the press fired (the selection is handle-only, so any
            // travel is scroll/drag intent). The gesture is then re-owned as
            // a plain tap: pressFired goes false so the tap-to-focus branch
            // below runs, and the touch stream is NOT cancelled — the
            // WebView synthesizes a normal tap, which is exactly what this
            // touch was (swallowed for focus on browsers, delivered to a
            // tracking TUI as the click it asked for).
            if (pressFired && selectionOverlayActive()) {
                // touchcancel is exempt: a SYSTEM interrupt (WebView long-press
                // takeover, gesture recognizer steal) is not a user release,
                // so "released before reading the menu" cannot be inferred
                // from its timing — vetoing on it tore the fresh selection
                // down without the finger ever leaving the glass (codex
                // review P2, 2026-11-14). Real releases arrive as touchend,
                // as the release guard's synthesized click, or as silence
                // (null) — all keep the tap-band check.
                const instantRelease = pressFiredAt > 0
                    && e?.type !== 'touchcancel'
                    && (Date.now() - pressFiredAt) < 150;
                // Coalesced/dropped moves do not make a horizontal swipe a
                // stationary press: the release carries its final position.
                const released = e && e.changedTouches && e.changedTouches[0];
                const releaseDistance = released
                    ? Math.hypot(released.clientX - startX, released.clientY - startY) : 0;
                const travelledAfterPress = postPressMove >= 6 || releaseDistance >= 6;
                if (instantRelease || travelledAfterPress) {
                    // Only the instant (tap-length) release re-owns the tap
                    // semantics: pressFired going false lets the tap-to-focus
                    // branch below run. A travelled release keeps pressFired —
                    // a scroll drag must not pop the keyboard, and its
                    // synthesized mouse sequence is disposed of exactly like
                    // the flick-abort release's (swallowed by the browsers,
                    // delivered to a tracking TUI as the click).
                    if (!travelledAfterPress) pressFired = false;
                    dragging = false;
                    anchor = null;
                    entry.longPressSelectionDrag = false;
                    entry._selectionRange = null;
                    entry._longPressTouchedUrl = null;
                    entry._longPressTouchedRange = null;
                    try { term.clearSelection(); } catch {}
                    this._hideTerminalSelectionOverlay();
                    pathSelection = false;
                    this._longPressSelecting = false;
                    this._syncAllInputModes?.();
                }
            }
            removeReleaseGuard();
            cancelTimer();
            dragging = false;
            this._longPressSelecting = false;
            entry.longPressSelectionDrag = false;
            // Plain-tap native-keyboard focus. Two audiences:
            // 1. omtn-ios — overlayMode() is ACTIVE there (androidShellActive
            //    matches both platforms), but the overlay tap-to-focus below
            //    only fires when the synthesized tap is swallowed; a focus
            //    reached through a WebView-synthesized mouse event also lacks
            //    the touch's user activation on iOS, so the system keyboard
            //    stayed down. With the soft board collapsed the spec hands
            //    the tap to the native keyboard (CJK input).
            // 2. Non-overlay mobile browsers — no re-ownership exists there
            //    at all; this replicates the stock tap-focus.
            // Focusing synchronously INSIDE this touchend keeps the gesture;
            // readOnly/inputmode are normalized like the collapsed bar's
            // switchToNativeKeyboard (a stale suppression readOnly=true keeps
            // the IME closed regardless of focus). Plain taps only — a scroll
            // drag or long-press must not pop the keyboard. Android overlay
            // keeps its exact current behavior: taps are TUI clicks under
            // mouse tracking, and the collapsed-board globe button remains
            // the explicit keyboard switch.
            const isIosShellTap = this._shellInfo
                && this._shellInfo.mobile_shell === true
                && this._shellInfo.platform === 'ios';
            if ((isIosShellTap || !overlayMode())
                && e && e.type === 'touchend'
                && (!e.touches || e.touches.length === 0)
                && !pressFired && !movedBeyondSlop && !tapFocusSuppressed
                && !this._frozen
                && !(this._terminalSoftInputSuppressed && this._terminalSoftInputSuppressed())) {
                const full = document.getElementById('kbFull');
                const boardCollapsed = !full || full.style.display === 'none';
                if (boardCollapsed && !document.querySelector('[data-terminal-link-chooser]')) {
                    const ta = (typeof term.textarea === 'object' && term.textarea)
                        || entry.el.querySelector('textarea');
                    if (ta) {
                        if (ta.readOnly) ta.readOnly = false;
                        if (ta.getAttribute('inputmode') === 'none') ta.setAttribute('inputmode', '');
                        // preventScroll, same rationale as keyboard.js: keep
                        // WKWebView's own input-scrolled layout out of the
                        // keyboard-animation window (gitea #10).
                        try { ta.focus({ preventScroll: true }); } catch {}
                    }
                }
            }
            if (!selectionOverlayActive()) {
                if (e && e.type === 'touchend'
                    && (!e.touches || e.touches.length === 0)
                    && !pressFired && !movedBeyondSlop
                    && this._hasStaleTerminalSelectionPaint?.(term)
                    && !(typeof term.hasSelection === 'function' && term.hasSelection())) {
                    this._forceClearTerminalSelection?.(term);
                }
                return;
            }
            // Tap-to-focus, re-owned from the WebView: the mousedown swallow
            // above also swallowed the synthesized tap's focus side effect.
            // Only a plain tap qualifies — short, still (<6px), never reached
            // the press timer, and not the dismiss tap (keyboard-neutral by
            // design, 3.52.17) nor a gesture over any selection UI. A scroll
            // drag must not pop the keyboard; entering text via the collapsed
            // board's native IME still starts with a plain tap, exactly as
            // before — this only changes WHO focuses the textarea.
            if (e && e.type === 'touchend'
                && (!e.touches || e.touches.length === 0)
                && !pressFired && !movedBeyondSlop && !tapFocusSuppressed
                && synthesizedMouseSwallowed()
                && !this._frozen
                && !document.getElementById('terminalSelectionMenu')
                && !document.querySelector('.term-sel-handle')
                && !document.querySelector('[data-terminal-link-chooser]')) {
                try { term.focus(); } catch {}
            }
            this._hideSelectionMagnifier();
            const hasSel = typeof term.hasSelection === 'function' && term.hasSelection();
            // The selection died mid-gesture (a resize during the drag
            // cleared it): standing down here would strand the stale
            // handles on screen until the next unrelated touch.
            if (!hasSel) { this._hideTerminalSelectionOverlay(); return; }
            // A live xterm selection this overlay does not own is a stray —
            // e.g. the highlight a scroll-dismiss left behind when it dropped
            // overlay ownership (`_selectionRange === null`). Rebuilding the
            // menu for it turned every later tap or drag release into a
            // phantom "selection without a long press": no press timer ran,
            // and nothing vibrated (the press feedback never fires here).
            // Clear it instead; a deliberate re-select is one long-press away.
            if (!entry._selectionRange) {
                if (e && typeof e.preventDefault === 'function') e.preventDefault();
                this._hideTerminalSelectionOverlay();
                return;
            }
            if (e && typeof e.preventDefault === 'function') e.preventDefault();
            const menu = document.getElementById('terminalSelectionMenu');
            // Same-selection skip only (2026-09-20 stale-menu fix): the menu
            // refreshes when the completed gesture selected a DIFFERENT
            // block, instead of leaving Copy pinned to the old selection.
            if (menu && menu.dataset && menu.dataset.session === entry.sessionId
                && menu.dataset.selFingerprint
                    === String(this._selectionRangeFingerprint(entry._selectionRange))) return;
            const t = e && e.changedTouches && e.changedTouches[0];
            this._showTerminalSelectionOverlay(entry, {
                x: t ? t.clientX : startX,
                y: t ? t.clientY : startY,
            });
        };
        el.addEventListener('touchend', endSelectionGesture, { passive: false });
        el.addEventListener('touchcancel', endSelectionGesture, { passive: false });

        // In overlay mode xterm's own SelectionService must never see a
        // touch-synthesized mouse event. Chromium builds the synthesized
        // sequence (mousedown → mousemove → mouseup) for any touch whose
        // stream was not preventDefault'ed before its own ~8px CUMULATIVE
        // slop — and our scroll shim engages preventDefault at 6px
        // PER-EVENT, so a slow drag routinely loses that race: the
        // synthesized mousedown arms xterm's drag-select
        // (handleMouseDown -> _handleSingleClick records selectionStart and
        // binds document mousemove), every synthesized mousemove then
        // extends the highlight, and the mouseup leaves it standing — a
        // bare, haptic-less selection while scrolling, most often right
        // after attach or after the soft keyboard collapses (the moments
        // with the heaviest refit jank and the most coalesced touchmoves).
        // 3.52.35 swallowed only detail >= 2 (double/triple taps); the
        // detail-1 drag start was left through. Now everything synthesized
        // goes: tap-to-focus is re-owned by our own touch stream
        // (endSelectionGesture), and the tap-after-dismiss clearSelection
        // is redundant with our explicit dismiss path. Multi-clicks stay
        // swallowed even with mouse tracking on (unchanged from 3.52.35 —
        // TUIs lose nothing selection-related: tracking mode disables the
        // selection service); detail-1 events keep flowing there because
        // tracking mode IS the touch input path for fullscreen TUIs.
        // Real mice are untouched: Chromium tags touch-synthesized mouse
        // events with sourceCapabilities.firesTouchEvents, with a
        // recent-touchend fallback for engines without it.
        let lastTouchEndAt = 0;
        el.addEventListener('touchend', () => { lastTouchEndAt = Date.now(); }, { capture: true, passive: true });
        el.addEventListener('touchcancel', () => { lastTouchEndAt = Date.now(); }, { capture: true, passive: true });
        // True when the synthesized sequence has no legitimate consumer and
        // must be swallowed wholesale: with mouse tracking off, xterm's
        // selection is overlay-owned and tap-to-focus is re-owned by
        // endSelectionGesture below. With tracking on, synthesized mouse
        // events ARE the touch input path for fullscreen TUIs (and xterm
        // disables its selection service there) — everything stays stock.
        const synthesizedMouseSwallowed = () =>
            ((term.modes && term.modes.mouseTrackingMode) || 'none') === 'none';
        el.addEventListener('mousedown', (e) => {
            if (!overlayMode() || e.button !== 0) return;
            const fromTouch = (e.sourceCapabilities
                && typeof e.sourceCapabilities.firesTouchEvents === 'boolean')
                ? e.sourceCapabilities.firesTouchEvents
                : (lastTouchEndAt > 0 && Date.now() - lastTouchEndAt < 400);
            if (!fromTouch) return;
            if ((e.detail || 0) < 2 && !synthesizedMouseSwallowed()) return;
            try { e.preventDefault(); e.stopImmediatePropagation(); } catch {}
        }, { capture: true });
    }

    _applyTerminalSelectionRange(entry, start, end, { updateHandles = true } = {}) {
        const helpers = window.__omtLongPress;
        const term = entry && entry.term;
        if (!helpers || !term || !start || !end) return false;
        const range = helpers.orderedCellRange(start, end);
        const length = helpers.selectionLength({
            startCol: range.start.col,
            startRow: range.start.row,
            endCol: range.end.col,
            endRow: range.end.row,
            cols: term.cols,
        });
        // A boundary-only hard newline has no highlightable cell. Keep the
        // last visible selection instead of collapsing the handles/menu.
        if (length <= 0) return false;
        // (cols,row) and (0,row+1) share the same linear cell offset. xterm's
        // programmatic selection takes start+length, so normalize only the
        // highlight start while preserving our range for handle/copy affinity.
        const selectStart = range.start.col === term.cols
            ? { col: 0, row: range.start.row + 1 }
            : range.start;
        try { term.select(selectStart.col, selectStart.row, length); } catch { return false; }
        entry._selectionRange = range;
        const touchedRange = entry._longPressTouchedRange;
        if (entry._longPressTouchedUrl && touchedRange
            && (helpers.compareCellBoundaries(range.start, touchedRange.start) !== 0
                || helpers.compareCellBoundaries(range.end, touchedRange.end) !== 0)) {
            entry._longPressTouchedUrl = null;
            entry._longPressTouchedRange = null;
        }
        if (updateHandles) this._updateSelectionHandles(entry);
        return true;
    }

    // Magnifier capsule for selection drags (overlay-mode): text immediately
    // before and after the active boundary, with a colored literal caret glyph
    // occupying its own grid column. The text columns clip only their far
    // edges, so the glyphs next to the caret remain complete.
    _showSelectionMagnifier(entry, { boundaryCol, row, clientX, clientY }) {
        const term = entry && entry.term;
        if (!term) return;
        const helpers = window.__omtLongPress;
        if (!helpers || !helpers.contextTextAtBoundary) return;
        let line = null;
        try {
            line = term.buffer.active.getLine(row);
        } catch { return; }
        const { before, after } = helpers.contextTextAtBoundary(
            line,
            boundaryCol,
            term.cols,
            7,
        );
        let el = document.getElementById('terminalSelectionMagnifier');
        if (!el) {
            el = document.createElement('div');
            el.id = 'terminalSelectionMagnifier';
            el.className = 'term-sel-magnifier';
            el.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))('<span class="ms-line"><span class="ms-side"><span class="ms-text"></span></span><span class="ms-caret-char">│</span><span class="ms-side"><span class="ms-text"></span></span></span>');
            document.body.appendChild(el);
        }
        const texts = el.querySelectorAll('.ms-text');
        texts[0].textContent = before;
        texts[1].textContent = after;
        const w = el.offsetWidth;
        const h = el.offsetHeight;
        let left = (Number.isFinite(clientX) ? clientX : 0) - w / 2;
        let top = (Number.isFinite(clientY) ? clientY : 0) - h - 18;
        if (left + w > window.innerWidth - 4) left = window.innerWidth - w - 4;
        if (left < 4) left = 4;
        if (top < 4) top = (Number.isFinite(clientY) ? clientY : 0) + 24;
        el.style.left = Math.round(left) + 'px';
        el.style.top = Math.round(top) + 'px';
    }

    _hideSelectionMagnifier() {
        const el = document.getElementById('terminalSelectionMagnifier');
        if (el) el.remove();
    }

    // Selection drag handles (overlay-mode only): visible markers at the
    // selection's start/end. Dragging a handle adjusts that endpoint — the
    // same interaction users know from native text selection. Without them
    // there is no visual affordance for "where do I grab to fine-tune", and
    // users re-long-press elsewhere (resetting the selection) by accident.
    _updateSelectionHandles(entry) {
        const helpers = window.__omtLongPress;
        const range = entry && entry._selectionRange;
        if (!helpers || !helpers.boundaryToClient || !range || !entry.term) {
            this._removeSelectionHandles();
            return;
        }
        for (const end of ['start', 'end']) {
            const boundary = range[end];
            let handle = document.querySelector(`.term-sel-handle[data-end="${end}"]`);
            if (!handle) {
                handle = document.createElement('div');
                handle.className = 'term-sel-handle';
                handle.dataset.end = end;
                handle.dataset.session = entry.sessionId;
                document.body.appendChild(handle);
                this._setupSelectionHandleDrag(entry, handle, end);
            }
            const pos = helpers.boundaryToClient(entry.term, boundary.col, boundary.row);
            if (!pos) {
                handle.style.display = 'none';
                continue;
            }
            handle.style.display = '';
            // The caret line and the grab ball are both centered in the
            // 44px-wide container (styles.css .term-sel-handle); align the
            // container's center x with the half-open endpoint boundary. The
            // line height tracks the row height and
            // never exceeds it (a fixed 24px line crossed into the row
            // above on small Android geometries); the container top puts
            // the line's bottom on the row's bottom edge and the ball
            // hangs below as the grab point.
            const caretH = Math.max(1, Math.min(pos.cellH, pos.cellH - 4));
            handle.style.setProperty('--sel-caret-h', caretH + 'px');
            const dpr = Number.isFinite(window.devicePixelRatio) && window.devicePixelRatio > 0
                ? window.devicePixelRatio
                : 1;
            const snap = value => Math.round(value * dpr) / dpr;
            // Snap the 1px line's left edge, then derive the 44px hit target.
            // Snapping only the center can leave the stroke on half a physical
            // pixel at odd DPR values.
            const lineLeft = snap(pos.x - 0.5);
            // A boundary at the screen edge would park half of the 44px hit
            // target — and the grab ball — off-screen, where touching it
            // fires the Android system edge gesture instead of the drag.
            // Pull the container fully inside the viewport and shift the
            // caret line back to the exact boundary column via --sel-caret-dx.
            const EDGE_MARGIN = 12;
            const maxLeft = window.innerWidth - 44 - EDGE_MARGIN;
            let containerLeft = lineLeft - 21.5;
            if (containerLeft > maxLeft) containerLeft = maxLeft;
            if (containerLeft < EDGE_MARGIN) containerLeft = EDGE_MARGIN;
            handle.style.left = containerLeft + 'px';
            handle.style.setProperty(
                '--sel-caret-dx',
                (lineLeft - (containerLeft + 22)) + 'px',
            );
            handle.style.top = snap(pos.y + pos.cellH - caretH) + 'px';
        }
    }

    _removeSelectionHandles() {
        document.querySelectorAll('.term-sel-handle').forEach(h => {
            // A removed handle cannot be mid-drag: if the closer tore the
            // handles down while one was being adjusted and the WebView
            // never delivers the detached node's touchend, finish() would
            // not run and _selectionHandleDragging would stay true forever,
            // permanently standing down endSelectionGesture for the session.
            const sid = h.dataset ? h.dataset.session : '';
            const owner = sid && this.terminals ? this.terminals[sid] : null;
            if (owner) owner._selectionHandleDragging = false;
            h.remove();
        });
    }

    _setupSelectionHandleDrag(entry, handle, endName) {
        const helpers = window.__omtLongPress;
        const { touchToSelectionPoint, boundaryToClient, compareCellBoundaries } = helpers;
        let active = false;
        let grabOffsetX = 0;
        let grabOffsetY = 0;

        const rangeOf = () => entry._selectionRange;
        const setEnd = (boundary) => {
            const r = rangeOf();
            if (!r) return false;
            // Keep each physical handle on its own side. Letting the fixed
            // endName cross and then sorting made the touched handle jump to
            // the opposite endpoint mid-gesture.
            if (endName === 'start') {
                if (compareCellBoundaries(boundary, r.end) >= 0) return false;
                return this._applyTerminalSelectionRange(entry, boundary, r.end);
            }
            if (compareCellBoundaries(r.start, boundary) >= 0) return false;
            return this._applyTerminalSelectionRange(entry, r.start, boundary);
        };

        handle.addEventListener('touchstart', (e) => {
            if (e.touches.length !== 1) return;
            // The handle lives under document.body (not the terminal
            // container), so el's listeners never see this touch anyway; the
            // stopPropagation is defense-in-depth for a future move into the
            // container — reaching the word-selection handler would reset the
            // selection mid-adjust.
            e.stopPropagation();
            e.preventDefault();
            active = true;
            entry._longPressTouchedUrl = null;
            entry._longPressTouchedRange = null;
            // A second finger tapping the terminal mid-adjust lands in
            // endSelectionGesture (el's touchend); that must not tear the
            // adjustment down — this flag makes it stand down.
            entry._selectionHandleDragging = true;
            // Same gesture semantics as a selection drag: no scroll shim, no
            // copy-on-selection, no soft keyboard.
            entry.longPressSelectionDrag = true;
            this._longPressSelecting = true;
            this._syncAllInputModes?.();
            // Hide the overlay while adjusting; it re-opens on release.
            const menu = document.getElementById('terminalSelectionMenu');
            if (menu) menu.style.visibility = 'hidden';
            const boundary = rangeOf() && rangeOf()[endName];
            const pos = boundary && boundaryToClient(entry.term, boundary.col, boundary.row);
            if (boundary && pos) {
                // The finger grabs the ball below the text row. Preserve that
                // offset so an unmoved finger does not map into the next row.
                grabOffsetX = e.touches[0].clientX - pos.x;
                grabOffsetY = e.touches[0].clientY - (pos.y + pos.cellH / 2);
            }
        }, { passive: false });

        handle.addEventListener('touchmove', (e) => {
            if (!active || e.touches.length !== 1) return;
            e.stopPropagation();
            e.preventDefault();
            const point = touchToSelectionPoint(
                entry.term,
                e.touches[0].clientX - grabOffsetX,
                e.touches[0].clientY - grabOffsetY,
            );
            if (!point) return;
            const boundary = { col: point.boundaryCol, row: point.row };
            if (!setEnd(boundary)) return;
            this._showSelectionMagnifier(entry, {
                boundaryCol: boundary.col,
                row: boundary.row,
                clientX: e.touches[0].clientX,
                clientY: e.touches[0].clientY,
            });
        }, { passive: false });

        const finish = (e) => {
            if (!active) return;
            active = false;
            entry._selectionHandleDragging = false;
            entry.longPressSelectionDrag = false;
            this._longPressSelecting = false;
            this._hideSelectionMagnifier();
            const t = e && e.changedTouches && e.changedTouches[0];
            this._showTerminalSelectionOverlay(entry, {
                x: t ? t.clientX : 0,
                y: t ? t.clientY : 0,
            });
            this._healTerminalSelectionPaint(entry);
            this._syncAllInputModes?.();
        };
        handle.addEventListener('touchend', finish);
        handle.addEventListener('touchcancel', finish);
    }

    // Long-press selection UI is placed with whatever IME state the user
    // already had — the keyboard STAYS OPEN. The previous design blurred the
    // focused textarea to close the IME first, but on the edge-to-edge shell
    // every IME visibility flip changes the term area size (the insets'
    // terminalBottomGap goes 0 ↔ safeBottom), so the close itself reflowed
    // the live selection away from its handles — and a menu item tapped
    // while the IME close animation was still running landed on the dying
    // IME window, making every item need two taps. Keeping the IME open
    // changes no geometry at all (_syncInputMode's 'selection' reason
    // already never collapses a live IME); the only thing left to undo is
    // the WebView's caret pan, and the menu placement clamps above the
    // keyboard (--omt-ime-bottom) so it cannot be covered.
    _settleImeThenShowSelectionUi(entry, { x, y }) {
        // Undo the WebView's caret pan: this app is a full-viewport layout,
        // the document scroll is only ever non-zero while a focused editor
        // was panned to reveal its caret. Fixed-position UI does not move
        // with document scroll, but the client geometry the handles anchor
        // to does.
        try { window.scrollTo(0, 0); } catch {}
        if (entry.term.hasSelection?.() === false || !entry._selectionRange) return;
        this._showTerminalSelectionOverlay(entry, { x, y });
        this._healTerminalSelectionPaint(entry);
    }

    // Copy overlay for overlay-mode long-press selection (omtn-android shell).
    // Snapshot the selection when the overlay opens so the copied text always
    // matches what the user saw when confirming.
    // Identity of a selection for menu-refresh arbitration: the cell range
    // the menu was opened against. The menu stores it as a dataset attribute;
    // a completed gesture compares its own range — SAME range keeps the menu
    // (no flicker), a DIFFERENT range rebuilds it (2026-09-20 stale-menu fix:
    // selecting another block with the menu still open used to leave Copy
    // pinned to the old selection).
    _selectionRangeFingerprint(range) {
        if (!range || !range.start || !range.end) return null;
        return [range.start.col, range.start.row, range.end.col, range.end.row].join(',');
    }

    _terminalSelectionLinkKey(url) {
        try {
            return new URL(url).href;
        } catch {
            return null;
        }
    }

    _uniqueTerminalSelectionLinks(urls) {
        const targets = new Set();
        return urls.filter(url => {
            // Compare the browser's destination, preserving the original
            // spelling for display and copying.
            const target = this._terminalSelectionLinkKey(url) ?? url;
            if (targets.has(target)) return false;
            targets.add(target);
            return true;
        });
    }

    _showTerminalSelectionOverlay(entry, { x, y, desktop = false, hasNewSelection }) {
        // A new menu owns the freeze from here; the ×'s one-shot unfreeze
        // must not fire under it.
        this._disarmSelectionUnfreeze();
        const term = entry.term;
        const helpers = window.__omtLongPress;
        const terminalRuntime = window.__omtTerminalRuntime;
        const selectionText = window.__omtTerminalSelectionText;
        const desktopSnapshotText = desktop && typeof entry._desktopSelectionSnapshotText === 'string'
            ? entry._desktopSelectionSnapshotText : null;
        let snapshot = desktop ? entry._desktopSelectionSnapshot : null;
        if (desktop) {
            entry._desktopSelectionSnapshotText = null;
            entry._desktopSelectionSnapshot = null;
        }
        if (!snapshot && entry._selectionRange && selectionText) {
            snapshot = selectionText.captureTerminalSelection(term, entry._selectionRange, {
                paragraphWrap: false, urlRegex: terminalRuntime?.WEB_LINKS_URL_REGEX,
            });
            // A frozen desktop selection cannot be paired with a later paint.
            // Exact match first; a trim comparison additionally accepts the
            // whitespace-serialization drift between the DOM text and the
            // cell reconstruction (the DOM range was reverse-mapped from
            // this very selection, so a boundary-space difference is not
            // staleness — dropping the snapshot here would fall back to raw
            // text and the fold button would stop folding again).
            if (desktopSnapshotText !== null && snapshot
                && snapshot.text !== desktopSnapshotText
                && snapshot.text.trim() !== desktopSnapshotText.trim()) snapshot = null;
        }
        let text = snapshot ? snapshot.text : '';
        let urls = snapshot ? snapshot.urls : [];
        let viewFilesText = snapshot ? snapshot.pathText : null;
        if (!snapshot) {
            // Native DOM selections have no honest cell range. Their text is
            // still copyable; only single-row tokens can be recognized.
            text = desktopSnapshotText !== null ? desktopSnapshotText
                : helpers && entry._selectionRange
                    ? helpers.selectionTextForRange(term.buffer.active, entry._selectionRange, term.cols)
                    : term.hasSelection?.() ? term.getSelection() : '';
            if (!selectionText) {
                // Compatibility for embedders without the selection module.
                const range = helpers?.expandLinkRange && entry._selectionRange
                    ? helpers.expandLinkRange(term.buffer.active, entry._selectionRange, term.cols) : entry._selectionRange;
                const rows = helpers?.linkSelectionRowsForRange && range
                    ? helpers.linkSelectionRowsForRange(term.buffer.active, range, term.cols) : null;
                const touched = entry._longPressTouchedRange;
                const current = entry._selectionRange;
                if (entry._longPressTouchedUrl && touched && current && helpers?.compareCellBoundaries
                    && helpers.compareCellBoundaries(current.start, touched.start) === 0
                    && helpers.compareCellBoundaries(current.end, touched.end) === 0) {
                    urls = [entry._longPressTouchedUrl];
                } else if (rows && terminalRuntime?.extractTerminalHttpUrlsFromRows) {
                    const extracted = terminalRuntime.extractTerminalHttpUrlsFromRows(rows);
                    urls = helpers?.urlsOverlappingSelection
                        ? helpers.urlsOverlappingSelection(extracted, text) : extracted;
                }
                viewFilesText = helpers?.pathCandidateSelectionTextForRange && entry._selectionRange
                    ? helpers.pathCandidateSelectionTextForRange(term.buffer.active, entry._selectionRange, term.cols) : text;
            } else {
                urls = terminalRuntime?.extractTerminalHttpUrls ? terminalRuntime.extractTerminalHttpUrls(text) : [];
                viewFilesText = text;
            }
        }
        if (!text) {
            if (!desktop) {
                entry._pendingSelectionText = null;
                entry._longPressTouchedUrl = null;
                entry._longPressTouchedRange = null;
                entry._selectionRange = null;
                try { term.clearSelection(); } catch {}
                this._hideTerminalSelectionOverlay();
                this._syncAllInputModes?.();
            }
            return;
        }
        entry._pendingSelectionText = text;
        urls = this._uniqueTerminalSelectionLinks(urls);
        const pathLinksModule = window.__omtTerminalPathLinks;
        const viewFilesPath = !urls.length && pathLinksModule?.pathLikeSelectionText
            ? pathLinksModule.pathLikeSelectionText(viewFilesText) : null;
        this._hideTerminalSelectionOverlay({ clear: false });
        // The manual unwrap editor must NOT ride the hide above (a confirm
        // dialog's transient-menu sweep would destroy the user's in-progress
        // joins mid-copy); close it only when a NEW menu is about to open.
        this._hideManualUnwrapDialog?.();
        const menu = document.createElement('div');
        menu.id = 'terminalSelectionMenu';
        menu.className = 'term-sel-menu';
        menu.dataset.session = entry.sessionId;
        menu.dataset.desktop = desktop ? '1' : '0';
        menu.dataset.selFingerprint = String(this._selectionRangeFingerprint(entry._selectionRange));
        const preview = Array.from(text.replace(/\s+/g, ' ').trim());
        const previewText = preview.length > 8
            ? preview.slice(0, 4).join('') + ' … ' + preview.slice(-4).join('')
            : preview.join('');
        menu.innerHTML =
            (globalThis.__omtTrustedHtml || ((v) => v))('<button type="button" class="term-sel-close" id="terminalSelectionClose"'
                + ' aria-label="' + this.escHtml(this._terminalT('cancel')) + '">×</button>' +
            '<div class="term-sel-preview">' + this.escHtml(previewText) + '</div>' +
            '<div class="ctx-sep term-sel-sep"></div>' +
            '<div class="ctx-item" id="terminalSelectionCopy">' + this._terminalTHtml('copy') + '</div>' +
            '<div class="ctx-item" id="terminalSelectionCancel">' + this._terminalTHtml('cancel') + '</div>');
        if (urls.length) {
            const url = urls.length === 1 ? urls[0] : null;
            let linkPreview;
            if (url) {
                const host = terminalRuntime?.terminalHttpUrlHost?.(url) || '';
                const suffix = Array.from(url.replace(/^https?:\/\/[^/?#]*/i, ''));
                linkPreview = host + (suffix.length > 12
                    ? '…' + suffix.slice(-12).join('') : suffix.join(''));
                const target = this._terminalSelectionLinkKey(url) ?? url;
                const isOnlyLink = value => {
                    const trimmed = value?.trim();
                    return trimmed && !/\s/.test(trimmed)
                        && (this._terminalSelectionLinkKey(trimmed) ?? trimmed) === target;
                };
                menu.querySelector('#terminalSelectionCopy').hidden = isOnlyLink(text);
            }
            if (this._canOpenLinkInPageSession()) {
                const openInPage = document.createElement('div');
                openInPage.className = 'ctx-item';
                openInPage.id = 'terminalSelectionOpenLinkInPage';
                openInPage.setAttribute('role', 'button');
                openInPage.tabIndex = 0;
                if (url) {
                    openInPage.textContent = this._terminalT('open_link_page_preview', { preview: linkPreview });
                    openInPage.title = url;
                    openInPage.setAttribute('aria-label', this._terminalT('open_link_page_full', { url }));
                } else {
                    openInPage.textContent = this._terminalT('open_links_page_count', { count: urls.length });
                    openInPage.setAttribute('aria-label', this._terminalT('open_links_page_count', { count: urls.length }));
                }
                menu.querySelector('#terminalSelectionCancel').before(openInPage);
            }
            const openLink = document.createElement('div');
            openLink.className = 'ctx-item';
            openLink.id = 'terminalSelectionOpenLink';
            openLink.setAttribute('role', 'button');
            openLink.tabIndex = 0;
            if (url) {
                openLink.textContent = this._terminalT('open_link_preview', { preview: linkPreview });
                openLink.title = url;
                openLink.setAttribute('aria-label', this._terminalT('open_link_full', { url }));
            } else {
                openLink.textContent = this._terminalT('open_links_count', { count: urls.length });
                openLink.setAttribute('aria-label', this._terminalT('open_links_count', { count: urls.length }));
            }
            // Field report 2026-09-25: besides opening, the recognized link
            // (complete target captured with the selection above) must
            // also be copyable straight from the menu.
            const copyLink = document.createElement('div');
            copyLink.className = 'ctx-item';
            copyLink.id = 'terminalSelectionCopyLink';
            copyLink.setAttribute('role', 'button');
            copyLink.tabIndex = 0;
            if (url) {
                copyLink.textContent = this._terminalT('copy_link_preview', { preview: linkPreview });
                copyLink.title = url;
                copyLink.setAttribute('aria-label', this._terminalT('copy_link_full', { url }));
            } else {
                copyLink.textContent = this._terminalT('copy_links_count', { count: urls.length });
                copyLink.setAttribute('aria-label', this._terminalT('copy_links_count', { count: urls.length }));
            }
            menu.querySelector('#terminalSelectionCancel').before(openLink);
            menu.querySelector('#terminalSelectionCancel').before(copyLink);
            if (this._canSendTextToPeer?.()) {
                const sendLink = document.createElement('div');
                sendLink.className = 'ctx-item';
                sendLink.id = 'terminalSelectionSendLinkToPeer';
                sendLink.setAttribute('role', 'button');
                sendLink.tabIndex = 0;
                if (url) {
                    sendLink.textContent = this._terminalT('send_link_to_device');
                    sendLink.title = url;
                } else {
                    sendLink.textContent = this._terminalT('send_links_to_device_count', { count: urls.length });
                }
                menu.querySelector('#terminalSelectionCancel').before(sendLink);
            }
        }
        if (this._canSendTextToPeer?.() && !menu.querySelector('#terminalSelectionCopy')?.hidden) {
            const sendToPeer = document.createElement('div');
            sendToPeer.className = 'ctx-item';
            sendToPeer.id = 'terminalSelectionSendToPeer';
            sendToPeer.setAttribute('role', 'button');
            sendToPeer.tabIndex = 0;
            sendToPeer.textContent = this._terminalT('send_to_device');
            const activateSendToPeer = () => {
                this._hideTerminalSelectionOverlay();
                this.showSendTextToPeerDialog(text);
            };
            sendToPeer.onclick = activateSendToPeer;
            sendToPeer.onkeydown = (event) => {
                if (event.key !== 'Enter' && event.key !== ' ') return;
                event.preventDefault();
                activateSendToPeer();
            };
            menu.querySelector('#terminalSelectionCopy').after(sendToPeer);
        }
        if (viewFilesPath) {
            const viewInFiles = document.createElement('div');
            viewInFiles.className = 'ctx-item';
            viewInFiles.id = 'terminalSelectionViewFiles';
            viewInFiles.setAttribute('role', 'button');
            viewInFiles.tabIndex = 0;
            viewInFiles.textContent = this._terminalT('view_in_files');
            viewInFiles.title = viewFilesPath;
            const openInFiles = () => {
                const buffer = term.buffer?.active;
                const row = entry._selectionRange?.start?.row ?? term.getSelectionPosition?.()?.start?.y;
                const live = buffer?.type === 'normal' && buffer.viewportY === buffer.baseY
                    && row >= buffer.baseY && row <= buffer.baseY + buffer.cursorY;
                this._hideTerminalSelectionOverlay();
                pathLinksModule.navigateTerminalPath?.(this, viewFilesPath,
                    entry.sessionId || this.currentSessionId, { live });
            };
            viewInFiles.onclick = openInFiles;
            viewInFiles.onkeydown = (event) => {
                if (event.key !== 'Enter' && event.key !== ' ') return;
                event.preventDefault();
                openInFiles();
            };
            menu.querySelector('#terminalSelectionCancel').before(viewInFiles);

            const parentDir = this._parentDirOfAcpPath?.(viewFilesPath);
            if (parentDir) {
                const openDir = document.createElement('div');
                openDir.className = 'ctx-item';
                openDir.id = 'terminalSelectionOpenDir';
                openDir.setAttribute('role', 'button');
                openDir.tabIndex = 0;
                openDir.textContent = this._terminalT('open_dir_preview', { preview: this._previewAcpPath(parentDir) });
                openDir.title = parentDir;
                const activateOpenDir = () => {
                    const buffer = term.buffer?.active;
                    const row = entry._selectionRange?.start?.row ?? term.getSelectionPosition?.()?.start?.y;
                    const live = buffer?.type === 'normal' && buffer.viewportY === buffer.baseY
                        && row >= buffer.baseY && row <= buffer.baseY + buffer.cursorY;
                    this._hideTerminalSelectionOverlay();
                    pathLinksModule.navigateTerminalPath?.(this, parentDir,
                        entry.sessionId || this.currentSessionId, { live });
                };
                openDir.onclick = activateOpenDir;
                openDir.onkeydown = (event) => {
                    if (event.key !== 'Enter' && event.key !== ' ') return;
                    event.preventDefault();
                    activateOpenDir();
                };
                menu.querySelector('#terminalSelectionCancel').before(openDir);
            }
        }
        if (Array.isArray(snapshot?.lines) && snapshot.lines.length > 1) {
            const manualLines = snapshot.lines;
            const manualText = text;
            const manualUnwrap = document.createElement('div');
            manualUnwrap.className = 'ctx-item';
            manualUnwrap.id = 'terminalSelectionManualUnwrap';
            manualUnwrap.setAttribute('role', 'button');
            manualUnwrap.tabIndex = 0;
            manualUnwrap.textContent = this._terminalT('copy_manual_unwrap');
            const activateManualUnwrap = () => {
                // The hide below clears entry._pendingSelectionText — the
                // dialog works off this frozen copy and never re-reads the
                // buffer, so the terminal may scroll on underneath it.
                this._hideTerminalSelectionOverlay();
                this._showManualUnwrapDialog(entry, { lines: manualLines, text: manualText });
            };
            manualUnwrap.onclick = activateManualUnwrap;
            manualUnwrap.onkeydown = event => {
                if (event.key === 'Enter' || event.key === ' ') {
                    event.preventDefault();
                    activateManualUnwrap();
                }
            };
            menu.querySelector('#terminalSelectionCopy').after(manualUnwrap);
        }
        if (typeof this._hydrateContextMenuIcons === 'function') {
            this._hydrateContextMenuIcons(menu, ['terminalSelectionIcons', 'commonContextIcons']);
        } else {
            const icons = document.getElementById('terminalSelectionIcons')?.content;
            for (const item of menu.querySelectorAll('.ctx-item')) {
                const icon = icons?.querySelector(`[data-icon="${item.id}"]`);
                if (icon) item.prepend(icon.cloneNode(true));
            }
        }
        document.body.appendChild(menu);
        const menuW = menu.offsetWidth;
        const menuH = menu.offsetHeight;
        let left = x;
        let top = y;
        // Vertical placement must clear BOTH ends of the selection: drop the
        // menu below the last selected row (past the drag handles), and fall
        // back to above the first row when there is no room below. Anchoring
        // at the raw touch point covered the handles / lower text. Desktop
        // (mouse) mode has no handles and anchors at the pointer instead.
        const range = entry._selectionRange;
        // Edge-to-edge shell: the IME overlays the window and innerHeight
        // does not shrink. The visible band for fixed-position UI is the
        // visual viewport (it excludes the IME); when that is unavailable,
        // fall back to subtracting the insets-reported --omt-ime-bottom.
        let imeBottom = 0;
        let visBottom = window.innerHeight;
        if (!desktop) {
            const rootEl = document.documentElement;
            if (rootEl && rootEl.dataset && rootEl.dataset.omtImeVisible === '1') {
                const px = parseFloat(
                    getComputedStyle(rootEl).getPropertyValue('--omt-ime-bottom'),
                );
                if (Number.isFinite(px) && px > 0) imeBottom = px;
            }
            const vv = window.visualViewport;
            if (vv && Number.isFinite(vv.height) && vv.height > 0) {
                visBottom = vv.pageTop + vv.height;
            } else {
                visBottom = window.innerHeight - imeBottom;
            }
            // Edge-to-edge shells (omtn-android): the IME OVERLAYS the
            // window, so visualViewport stays full-height while the keyboard
            // is up — clamp to the insets-reported IME top or the menu lands
            // behind the keyboard (same source pan mode lifts by).
            if (imeBottom > 0) {
                visBottom = Math.min(visBottom, window.innerHeight - imeBottom);
            }
        }
        if (!desktop && helpers && helpers.boundaryToClient && range) {
            // The handle container is 56px tall and hangs below the row
            // (styles.css .term-sel-handle); the menu must clear its FULL
            // hit rectangle, not just the visible ball — a menu placed
            // inside the rectangle has a dead strip where taps hit the
            // handle instead of the menu item.
            const HANDLE_ZONE = 56;
            const endPos = helpers.boundaryToClient(term, range.end.col, range.end.row);
            if (endPos) {
                const below = endPos.y + endPos.cellH + HANDLE_ZONE;
                if (below + menuH <= visBottom - 8) {
                    top = below;
                } else {
                    const startPos = helpers.boundaryToClient(term, range.start.col, range.start.row);
                    if (startPos) top = Math.max(4, startPos.y - menuH - 8);
                }
            }
        }
        if (left + menuW > window.innerWidth) left = window.innerWidth - menuW - 4;
        if (top + menuH > visBottom - 4) {
            top = Math.max(4, visBottom - menuH - 4);
        }
        menu.style.left = Math.max(4, left) + 'px';
        menu.style.top = Math.max(4, top) + 'px';
        // The overlay being open keeps soft input suppressed (see
        // _terminalSoftInputSuppressed) — sync AFTER the menu is in the DOM,
        // otherwise the suppression probe misses it and the keyboard could
        // pop over the selection. The menu is also what freezes output: from
        // here until dismissal, incoming chunks queue in the render buffer
        // so the selected rows cannot scroll away under the user.
        this._setTerminalSelectionFrozen(entry, true);
        this._syncAllInputModes?.();
        if (!desktop) this._updateSelectionHandles(entry);
        menu.querySelector('#terminalSelectionCopy').onclick = () => {
            this._copyTerminalSelection(entry);
        };
        const openInPage = menu.querySelector('#terminalSelectionOpenLinkInPage');
        if (openInPage) {
            const activatePage = () => {
                if (urls.length === 1) {
                    this._hideTerminalSelectionOverlay();
                    this._openTerminalSelectionUrlInPageSession(urls[0]);
                    return;
                }
                const sessionId = entry.sessionId;
                this._hideTerminalSelectionOverlay();
                this._showTerminalSelectionLinkChooser(sessionId, urls, { target: 'page' });
            };
            openInPage.onclick = activatePage;
            openInPage.onkeydown = (event) => {
                if (event.key !== 'Enter' && event.key !== ' ') return;
                event.preventDefault();
                activatePage();
            };
        }
        const openLink = menu.querySelector('#terminalSelectionOpenLink');
        if (openLink) {
            const activate = () => {
                if (urls.length === 1) {
                    this._hideTerminalSelectionOverlay();
                    this._openTerminalSelectionUrl(urls[0]);
                    return;
                }
                const sessionId = entry.sessionId;
                this._hideTerminalSelectionOverlay();
                this._showTerminalSelectionLinkChooser(sessionId, urls, { target: 'browser' });
            };
            openLink.onclick = activate;
            openLink.onkeydown = (event) => {
                if (event.key !== 'Enter' && event.key !== ' ') return;
                event.preventDefault();
                activate();
            };
        }
        const copyLink = menu.querySelector('#terminalSelectionCopyLink');
        if (copyLink) {
            // The recognized URL(s) are extracted tokens, not pasted text —
            // no paste-safety mixed-script gate applies (same trust level as
            // opening them).
            const writeCopied = (value) => {
                this._hideTerminalSelectionOverlay();
                const bridge = window.__omtShellBridge;
                try {
                    const pending = bridge.writeClipboardText(window, this._shellInfo, { text: value });
                    Promise.resolve(pending)
                        .then(() => this.showToast(this.t('copied')))
                        .catch(() => this.showToast(this._terminalT('open_link_failed')));
                } catch (_) {
                    this.showToast(this._terminalT('open_link_failed'));
                }
            };
            if (urls.length > 1) {
                this._wireTerminalSelectionCopySubmenuTrigger(copyLink, urls, {
                    parentMenu: menu,
                    onCopy: writeCopied,
                });
            } else {
                const activateCopy = () => writeCopied(urls[0]);
                copyLink.onclick = activateCopy;
                copyLink.onkeydown = (event) => {
                    if (event.key !== 'Enter' && event.key !== ' ') return;
                    event.preventDefault();
                    activateCopy();
                };
            }
        }
        const sendLink = menu.querySelector('#terminalSelectionSendLinkToPeer');
        if (sendLink) {
            const sendLinkValue = (value) => {
                this._hideTerminalSelectionOverlay();
                this.showSendTextToPeerDialog?.(value);
            };
            if (urls.length > 1) {
                this._wireTerminalSelectionCopySubmenuTrigger(sendLink, urls, {
                    parentMenu: menu,
                    onCopy: sendLinkValue,
                    allLabelKey: 'send_all_links_to_device_count',
                });
            } else {
                const activateSendLink = () => sendLinkValue(urls[0]);
                sendLink.onclick = activateSendLink;
                sendLink.onkeydown = (event) => {
                    if (event.key !== 'Enter' && event.key !== ' ') return;
                    event.preventDefault();
                    activateSendLink();
                };
            }
        }
        const cancel = () => this._hideTerminalSelectionOverlay();
        menu.querySelector('#terminalSelectionCancel').onclick = cancel;
        // Top-right close: dismiss the menu but keep the highlight, the
        // handles and the output freeze — the frozen frame is what the user
        // wants on screen while presenting/copying elsewhere. A plain tap on
        // the terminal still clears the selection and resumes output.
        menu.querySelector('#terminalSelectionClose').onclick = (event) => {
            if (event) { event.preventDefault(); event.stopPropagation(); }
            this._hideTerminalSelectionOverlay({
                clear: false, keepFrozen: true, keepHandles: true,
            });
        };
        const dismiss = () => this._hideTerminalSelectionOverlay({ clear: false, forget: true });
        const closer = (e) => {
            // While the press gesture is still live, its own release events
            // (including the synthetic click the WebView emits after
            // swallowing the touchend — see the release guard in
            // _initLongPressSelection) must not read as an outside tap.
            if (this._longPressSelecting === true) return;
            // A selected desktop right-click opens the custom menu on
            // mousedown. Its matching contextmenu is swallowed by the
            // armed window-capture listener; if this closer was registered in
            // the meantime it must not tear the freshly opened menu down.
            if (desktop && e.type === 'contextmenu' && entry._desktopContextMenuSuppressor) return;
            // Handles belong to the selection UI: touching one is not an
            // outside tap (the handle's own drag handlers take over).
            const copySub = document.getElementById('terminalSelectionCopySubmenu');
            if (!menu.contains(e.target)
                && !(copySub && copySub.contains(e.target))
                && !(e.target && e.target.closest && e.target.closest('.term-sel-handle'))) {
                if (e.type === 'contextmenu') {
                    dismiss();
                    return;
                }
                // Browsers also emit a click after a drag. Let mouseup
                // refresh the menu when that gesture selected a new range.
                if (e.type === 'click' && e.detail > 0 && entry.el?.contains(e.target)
                    && hasNewSelection?.()) return;
                cancel();
            }
        };
        this._terminalSelectionOverlayCloser = closer;
        const bindCloser = () => {
            // Two quick shows (e.g. two fingers releasing separately) replace
            // the menu before the first closer's timeout runs. Registering a
            // superseded closer anyway leaked it on document forever — it kept
            // tearing down later menus/selections with no pointer to remove it.
            if (this._terminalSelectionOverlayCloser !== closer) return;
            document.addEventListener('click', closer, true);
            document.addEventListener('touchstart', closer, true);
            if (desktop) {
                // A second right-click (incl. one opening a fresh menu) must
                // dismiss this menu first — contextmenu produces no click.
                document.addEventListener('contextmenu', closer, true);
                // Popup-ESC router: ESC dismisses the menu through the
                // shared registration instead of a private capture listener
                // — xterm must not get the \x1b (the echoed output would
                // clear the selection anyway). Bare-host rigs (test
                // harnesses without the router) keep the legacy private
                // listener so ESC still closes the menu there.
                if (typeof this._registerPopupEscape === 'function') {
                    this._terminalSelectionMenuKeydown = this._registerPopupEscape(menu, () => dismiss());
                } else {
                    const escapeClose = (event) => {
                        if (event.key !== 'Escape') return;
                        event.preventDefault();
                        event.stopPropagation();
                        dismiss();
                    };
                    document.addEventListener('keydown', escapeClose, true);
                    this._terminalSelectionMenuKeydown = () => {
                        document.removeEventListener('keydown', escapeClose, true);
                    };
                }
            }
        };
        if (desktop) bindCloser();
        else setTimeout(bindCloser, 0);
    }

    _canOpenLinkInPageSession() {
        const supported = typeof this._pageSessionsSupported === 'function'
            ? this._pageSessionsSupported()
            : Boolean(this._shellInfo?.page_sessions === true);
        return Boolean(supported && typeof this.createPageSession === 'function');
    }

    _openTerminalSelectionUrlInPageSession(url) {
        const runtime = window.__omtTerminalRuntime;
        const host = runtime && typeof runtime.terminalHttpUrlHost === 'function'
            ? runtime.terminalHttpUrlHost(url)
            : '';
        if (!host) return;
        if (typeof this.createPageSession !== 'function') {
            this._openTerminalSelectionUrl(url);
            return;
        }
        try {
            Promise.resolve(this.createPageSession({ url, open: true }))
                .catch(() => this.showToast?.(this._terminalT('open_link_failed')));
        } catch (_) {
            this.showToast?.(this._terminalT('open_link_failed'));
        }
    }

    _hideTerminalSelectionCopySubmenu() {
        if (this._terminalSelectionCopySubmenuTimer) {
            clearTimeout(this._terminalSelectionCopySubmenuTimer);
            this._terminalSelectionCopySubmenuTimer = null;
        }
        const existing = document.getElementById('terminalSelectionCopySubmenu');
        if (existing) {
            if (existing._trigger && existing._trigger.isConnected) {
                existing._trigger.setAttribute('aria-expanded', 'false');
            }
            existing.remove();
        }
    }

    _showTerminalSelectionCopySubmenu(triggerEl, items, { onCopy, parentMenu, allLabelKey = 'copy_all_count' } = {}) {
        if (!triggerEl || !Array.isArray(items) || !items.length || typeof onCopy !== 'function') return null;
        this._hideTerminalSelectionCopySubmenu();
        const sub = document.createElement('div');
        sub.id = 'terminalSelectionCopySubmenu';
        sub.className = 'ctx-submenu term-sel-copy-submenu';
        sub.setAttribute('role', 'menu');
        sub._trigger = triggerEl;

        const allBtn = document.createElement('button');
        allBtn.type = 'button';
        allBtn.className = 'ctx-item term-sel-copy-all';
        allBtn.setAttribute('role', 'menuitem');
        allBtn.setAttribute('data-copy-all', '1');
        const allText = this._terminalT(allLabelKey, { count: items.length });
        allBtn.textContent = allText !== allLabelKey ? allText : `All (${items.length})`;
        allBtn.addEventListener('click', (ev) => {
            ev.preventDefault();
            ev.stopPropagation();
            this._hideTerminalSelectionCopySubmenu();
            onCopy(items.join('\n'));
        });
        sub.appendChild(allBtn);

        const sep = document.createElement('div');
        sep.className = 'ctx-sep';
        sub.appendChild(sep);

        items.forEach((raw, idx) => {
            const val = String(raw ?? '');
            const btn = document.createElement('button');
            btn.type = 'button';
            btn.className = 'ctx-item term-sel-copy-one';
            btn.setAttribute('role', 'menuitem');
            btn.setAttribute('data-copy-item', '1');
            btn.setAttribute('data-copy-index', String(idx));
            btn.title = val;
            const span = document.createElement('span');
            span.className = 'term-sel-copy-one-text';
            span.textContent = val;
            btn.appendChild(span);
            btn.addEventListener('click', (ev) => {
                ev.preventDefault();
                ev.stopPropagation();
                this._hideTerminalSelectionCopySubmenu();
                onCopy(val);
            });
            sub.appendChild(btn);
        });

        sub.addEventListener('mouseenter', () => {
            if (this._terminalSelectionCopySubmenuTimer) {
                clearTimeout(this._terminalSelectionCopySubmenuTimer);
                this._terminalSelectionCopySubmenuTimer = null;
            }
        });
        sub.addEventListener('keydown', (ev) => {
            if (ev.key === 'Escape' || ev.key === 'ArrowLeft') {
                ev.preventDefault();
                ev.stopPropagation();
                this._hideTerminalSelectionCopySubmenu();
                triggerEl.focus?.();
            }
        });

        document.body.appendChild(sub);
        triggerEl.setAttribute('aria-expanded', 'true');

        const rect = triggerEl.getBoundingClientRect?.() || { left: 12, right: 180, top: 12, bottom: 40 };
        const subW = sub.offsetWidth || 240;
        const subH = sub.offsetHeight || 160;
        const vw = window.innerWidth || 1024;
        const vh = window.innerHeight || 768;
        let left = rect.right + 4;
        if (left + subW > vw - 6) {
            const flipLeft = rect.left - subW - 4;
            left = flipLeft >= 6 ? flipLeft : Math.max(6, vw - subW - 6);
        }
        let top = rect.top - 4;
        if (top + subH > vh - 6) {
            top = Math.max(6, vh - subH - 6);
        }
        sub.style.left = Math.round(left) + 'px';
        sub.style.top = Math.round(top) + 'px';

        if (parentMenu && !parentMenu._copySubmenuHoverWired) {
            parentMenu._copySubmenuHoverWired = true;
            parentMenu.addEventListener('mouseover', (ev) => {
                const item = ev.target?.closest?.('.ctx-item');
                if (!item || item.classList.contains('ctx-submenu-trigger')) return;
                if (this._terminalSelectionCopySubmenuTimer) clearTimeout(this._terminalSelectionCopySubmenuTimer);
                this._terminalSelectionCopySubmenuTimer = setTimeout(() => {
                    this._hideTerminalSelectionCopySubmenu();
                }, 120);
            });
        }
        return sub;
    }

    _wireTerminalSelectionCopySubmenuTrigger(triggerEl, items, { onCopy, parentMenu, allLabelKey = 'copy_all_count' } = {}) {
        if (!triggerEl) return;
        triggerEl.classList.add('ctx-submenu-trigger');
        triggerEl.setAttribute('aria-haspopup', 'menu');
        triggerEl.setAttribute('aria-expanded', 'false');
        if (!triggerEl.querySelector('.ctx-submenu-arrow')) {
            const arrow = document.createElement('span');
            arrow.className = 'ctx-submenu-arrow';
            arrow.setAttribute('aria-hidden', 'true');
            arrow.textContent = '›';
            triggerEl.appendChild(arrow);
        }
        const openSub = () => {
            if (this._terminalSelectionCopySubmenuTimer) {
                clearTimeout(this._terminalSelectionCopySubmenuTimer);
                this._terminalSelectionCopySubmenuTimer = null;
            }
            this._showTerminalSelectionCopySubmenu(triggerEl, items, { onCopy, parentMenu, allLabelKey });
        };
        triggerEl.addEventListener('mouseenter', openSub);
        triggerEl.onclick = (ev) => {
            ev?.preventDefault?.();
            ev?.stopPropagation?.();
            const existing = document.getElementById('terminalSelectionCopySubmenu');
            if (existing && existing._trigger === triggerEl) {
                this._hideTerminalSelectionCopySubmenu();
                return;
            }
            openSub();
        };
        triggerEl.onkeydown = (ev) => {
            if (ev.key === 'Enter' || ev.key === ' ' || ev.key === 'ArrowRight') {
                ev.preventDefault();
                ev.stopPropagation();
                const sub = this._showTerminalSelectionCopySubmenu(triggerEl, items, { onCopy, parentMenu, allLabelKey });
                sub?.querySelector('[data-copy-all]')?.focus?.();
            }
        };
    }

    _openTerminalSelectionUrl(url) {
        const runtime = window.__omtTerminalRuntime;
        const host = runtime && typeof runtime.terminalHttpUrlHost === 'function'
            ? runtime.terminalHttpUrlHost(url)
            : '';
        if (!host) return;
        try {
            const bridge = window.__omtShellBridge;
            if (bridge && typeof bridge.openExternalUrl === 'function') {
                // Keep this call directly in the click event stack. Browser
                // fallbacks need the user activation and can be blocked if an
                // unrelated await happens first.
                const pending = bridge.openExternalUrl(window, this._shellInfo, { url });
                if (pending && typeof pending.catch === 'function') {
                    pending.catch(() => this.showToast(this._terminalT('open_link_failed')));
                }
            } else if (typeof window.open === 'function') {
                window.open(url, '_blank', 'noopener');
            }
        } catch (_) {
            this.showToast(this._terminalT('open_link_failed'));
        }
    }

    _showTerminalSelectionLinkChooser(sessionId, urls, { target = 'browser' } = {}) {
        this._hideTerminalSelectionLinkChooser();
        const isPage = target === 'page';
        const overlay = document.createElement('div');
        overlay.className = 'modal-overlay terminal-link-chooser-overlay';
        overlay.setAttribute('data-terminal-link-chooser', '1');
        overlay.dataset.session = sessionId || '';

        const dialog = document.createElement('div');
        dialog.className = 'modal-content terminal-link-chooser';
        dialog.setAttribute('role', 'dialog');
        dialog.setAttribute('aria-modal', 'true');
        dialog.setAttribute('aria-labelledby', 'terminalLinkChooserTitle');

        const title = document.createElement('h3');
        title.id = 'terminalLinkChooserTitle';
        title.textContent = this._terminalT('choose_link_title');
        const hint = document.createElement('p');
        hint.className = 'terminal-link-chooser-hint';
        hint.textContent = this._terminalT(isPage ? 'choose_link_hint_page' : 'choose_link_hint');
        const list = document.createElement('div');
        list.className = 'terminal-link-chooser-list';
        const actions = document.createElement('div');
        actions.className = 'modal-actions';
        const cancel = document.createElement('button');
        cancel.type = 'button';
        cancel.className = 'modal-btn';
        cancel.textContent = this._terminalT('cancel');
        actions.appendChild(cancel);
        dialog.append(title, hint, list, actions);
        overlay.appendChild(dialog);

        let opened = false;
        const close = () => this._hideTerminalSelectionLinkChooser();
        urls.forEach((url) => {
            const button = document.createElement('button');
            button.type = 'button';
            button.className = 'terminal-link-choice';
            button.textContent = url;
            button.title = url;
            button.setAttribute('aria-label', this._terminalT(isPage ? 'open_link_page_full' : 'open_link_full', { url }));
            button.onclick = () => {
                if (opened) return;
                opened = true;
                close();
                if (isPage) this._openTerminalSelectionUrlInPageSession(url);
                else this._openTerminalSelectionUrl(url);
            };
            list.appendChild(button);
        });
        cancel.onclick = close;
        overlay.onclick = event => { if (event.target === overlay) close(); };
        const keydown = event => {
            if (event.key === 'Escape') {
                event.preventDefault();
                close();
                return;
            }
            if (event.key !== 'Tab') return;
            const focusable = [...dialog.querySelectorAll('button:not([disabled])')];
            if (!focusable.length) return;
            const first = focusable[0];
            const last = focusable[focusable.length - 1];
            if (event.shiftKey && (document.activeElement === first || !dialog.contains(document.activeElement))) {
                event.preventDefault();
                last.focus();
            } else if (!event.shiftKey && document.activeElement === last) {
                event.preventDefault();
                first.focus();
            }
        };
        this._terminalSelectionLinkChooserKeydown = keydown;
        document.addEventListener('keydown', keydown);
        document.body.appendChild(overlay);
        this._syncAllInputModes?.();
        // Auto-focus the first choice only when it cannot steal DOM focus
        // from a focused terminal textarea: that blur closes an open IME,
        // the IME-close refit resizes the term area, and (3.52.14+) the
        // selection flow deliberately keeps the keyboard open through the
        // menu — the multi-link chooser must not break that neutrality.
        // Keyboard navigation keeps working via the keydown trap below.
        const terminalTextareaFocused = Object.values(this.terminals || {}).some((en) => {
            if (!en || !en.el || typeof en.el.getElementsByTagName !== 'function') return false;
            const ta = en.el.getElementsByTagName('textarea')[0];
            return !!(ta && document.activeElement === ta);
        });
        if (!terminalTextareaFocused) list.querySelector('.terminal-link-choice')?.focus();
    }

    _hideTerminalSelectionLinkChooser() {
        const keydown = this._terminalSelectionLinkChooserKeydown;
        if (keydown) {
            document.removeEventListener('keydown', keydown);
            this._terminalSelectionLinkChooserKeydown = null;
        }
        const chooser = document.querySelector('[data-terminal-link-chooser]');
        if (chooser) {
            const sessionId = chooser.dataset ? chooser.dataset.session : '';
            chooser.remove();
            const entry = sessionId && this.terminals ? this.terminals[sessionId] : null;
            try { entry && entry.term && entry.term.focus(); } catch {}
        }
        this._syncAllInputModes?.();
    }

    // Manual unwrap: per-line join editor over a frozen selection snapshot.
    // Each row's checkbox marks it a continuation of the row above (TUI
    // hard-wrap only — xterm soft-wraps are already merged into one logical
    // line). The separator at each join comes from the same glue
    // ladder the rule uses (han tight, word boundary spaced, mid-token cut
    // tight), and a joined row is glued with its TUI indent stripped.
    _showManualUnwrapDialog(entry, { lines, text }) {
        this._hideManualUnwrapDialog();
        const display = text.split('\n');
        const overlay = document.createElement('div');
        overlay.className = 'modal-overlay terminal-manual-unwrap-overlay';
        overlay.setAttribute('data-terminal-manual-unwrap', '1');
        overlay.dataset.session = entry ? entry.sessionId || '' : '';

        const dialog = document.createElement('div');
        dialog.className = 'modal-content terminal-manual-unwrap';
        dialog.setAttribute('role', 'dialog');
        dialog.setAttribute('aria-modal', 'true');
        dialog.setAttribute('aria-labelledby', 'terminalManualUnwrapTitle');

        const title = document.createElement('h3');
        title.id = 'terminalManualUnwrapTitle';
        title.textContent = this._terminalT('manual_unwrap_title');
        const hint = document.createElement('p');
        hint.className = 'terminal-manual-unwrap-hint';
        hint.textContent = this._terminalT('manual_unwrap_hint');
        const list = document.createElement('div');
        list.className = 'terminal-manual-unwrap-list';
        // Per-boundary glue override: the snapshot's suggestion (tight for a
        // filename split, space for a prose word boundary) is only a
        // default; the user can flip it without leaving the dialog.
        const glues = display.map((_, i) => (lines[i] && lines[i].glue) || '');
        let refreshPreview = null;
        const boxes = display.map((line, i) => {
            const rowLabel = document.createElement('label');
            rowLabel.className = 'terminal-manual-unwrap-row';
            const box = document.createElement('input');
            box.type = 'checkbox';
            box.dataset.line = String(i);
            if (i === 0) box.disabled = true; // no line above the first
            else box.checked = false;
            const rowText = document.createElement('span');
            rowText.className = 'terminal-manual-unwrap-text';
            // Long rows are clipped (overflow hidden): the join decision
            // lives at the row's head, its tail does not matter here.
            rowText.textContent = line;
            rowText.title = line;
            rowLabel.append(box, rowText);
            let glueBtn = null;
            if (i > 0) {
                glueBtn = document.createElement('button');
                glueBtn.type = 'button';
                glueBtn.className = 'terminal-manual-unwrap-glue';
                glueBtn.dataset.line = String(i);
                glueBtn.hidden = !box.checked;
                const paintGlue = () => {
                    glueBtn.textContent = this._terminalT(glues[i] === ' '
                        ? 'manual_unwrap_glue_space' : 'manual_unwrap_glue_tight');
                };
                paintGlue();
                glueBtn.onclick = (event) => {
                    event.preventDefault();
                    event.stopPropagation();
                    glues[i] = glues[i] === ' ' ? '' : ' ';
                    editedText = null;
                    paintGlue();
                    refreshPreview?.();
                };
                rowLabel.append(glueBtn);
            }
            box.onchange = () => {
                if (glueBtn) glueBtn.hidden = !box.checked;
                editedText = null;
                refreshPreview?.();
            };
            list.appendChild(rowLabel);
            return box;
        });
        // Editable preview: the join rules get the boundary right most of
        // the time, but a stray space or a manually re-broken line still
        // needs a final hand. The textarea is the clipboard payload when it
        // is on screen; copying re-runs the paste-safety gate.
        const preview = document.createElement('textarea');
        preview.className = 'terminal-manual-unwrap-preview';
        preview.rows = 6;
        preview.spellcheck = false;
        preview.autocapitalize = 'off';
        preview.autocomplete = 'off';
        preview.setAttribute('autocorrect', 'off');
        preview.hidden = true;
        let editedText = null;
        const linkBox = document.createElement('ul');
        linkBox.className = 'terminal-manual-unwrap-links';
        linkBox.hidden = true;
        const actions = document.createElement('div');
        actions.className = 'modal-actions';
        const previewBtn = document.createElement('button');
        previewBtn.type = 'button';
        previewBtn.className = 'modal-btn';
        previewBtn.textContent = this._terminalT('manual_unwrap_preview');
        const copyBtn = document.createElement('button');
        copyBtn.type = 'button';
        copyBtn.className = 'modal-btn primary';
        copyBtn.textContent = this._terminalT('copy');
        // An explicit close that never copies: the editor is a dead end on
        // touch otherwise (overlay taps are easy to miss while the IME is up).
        const cancelBtn = document.createElement('button');
        cancelBtn.type = 'button';
        cancelBtn.className = 'modal-btn';
        cancelBtn.textContent = this._terminalT('cancel');
        actions.append(previewBtn, copyBtn, cancelBtn);
        dialog.append(title, hint, list, preview, linkBox, actions);
        overlay.appendChild(dialog);

        const buildResult = () => {
            let out = display[0];
            for (let i = 1; i < display.length; i++) {
                if (boxes[i].checked) {
                    let separator = glues[i] || '';
                    if (separator === ' ' && /\s$/.test(out)) separator = '';
                    out += separator + ((lines[i] && lines[i].join) ?? display[i]);
                } else out += '\n' + display[i];
            }
            return out;
        };
        // Preview the exact clipboard text: paste safety NFC-normalizes and
        // strips zero-width chars before writing, so the raw join result and
        // the clipboard can differ.
        const previewText = () => {
            const sanitizer = window.__omtPasteSafety && window.__omtPasteSafety.sanitizeForCopy;
            return typeof sanitizer === 'function'
                ? sanitizer(buildResult(), this.getPasteSafetyMode()).text : buildResult();
        };
        // Plain-text URL extraction cannot see when the wrap rule declined
        // a filename split. While such a
        // seam is still two lines ("…/file." / "foo"), the prefix is NOT a
        // link: the automatic pass suppressed it, and the dialog must not
        // publish it again just because it re-scanned the text. Joining the
        // rows (or editing the text) is what makes it one.
        const splitPrefixes = (text) => {
            const prefixes = new Set();
            const rows = text.split('\n');
            for (let i = 0; i + 1 < rows.length; i++) {
                const tail = /(\S*\.)$/.exec(rows[i]);
                if (!tail) continue;
                const indentOf = (s) => (/^\s*/.exec(s) || [''])[0];
                if (indentOf(rows[i]) !== indentOf(rows[i + 1])) continue;
                if (!/^[A-Za-z0-9]{1,8}(?:\.[A-Za-z0-9]{1,8})?$/.test(rows[i + 1].trim())) continue;
                if (!/^https?:\/\/\S*\.$/i.test(tail[1])
                    && !/^(?:\/|~\/|\.\.?\/|[A-Za-z]:[\\/])\S*\.$/.test(tail[1])) continue;
                prefixes.add(tail[1].slice(0, -1));
            }
            return prefixes;
        };
        const linkButton = (label, accessibleLabel, icon) => {
            const button = document.createElement('button');
            button.type = 'button';
            button.className = 'terminal-manual-unwrap-link-action';
            button.title = this._terminalT(label);
            button.setAttribute('aria-label', accessibleLabel);
            button.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(
                '<svg viewBox="0 0 24 24" aria-hidden="true">' + icon + '</svg>');
            return button;
        };
        const renderLinks = (safeText) => {
            const runtime = window.__omtTerminalRuntime;
            const split = splitPrefixes(safeText);
            const urls = this._uniqueTerminalSelectionLinks((runtime && typeof runtime.extractTerminalHttpUrls === 'function'
                ? runtime.extractTerminalHttpUrls(safeText) : [])
                .filter(url => !split.has(url)));
            linkBox.replaceChildren();
            linkBox.hidden = urls.length === 0;
            copyBtn.hidden = urls.length === 1 && safeText.trim() === urls[0];
            for (const url of urls) {
                const row = document.createElement('li');
                row.className = 'terminal-manual-unwrap-link';
                const address = document.createElement('span');
                address.dir = 'ltr';
                address.textContent = url;
                const copy = linkButton('copy_link', this._terminalT('copy_link_full', { url }),
                    '<rect x="8" y="8" width="12" height="12" rx="2"/><path d="M16 4H6a2 2 0 0 0-2 2v10"/>');
                copy.onclick = async () => {
                    if (copy.disabled) return;
                    copy.disabled = true;
                    try {
                        const ok = await this._copyTerminalTextSafe(url);
                        if (ok) this.showToast(this.t('copied'));
                    } finally {
                        if (copy.isConnected) copy.disabled = false;
                    }
                };
                const open = linkButton('open_link', this._terminalT('open_link_full', { url }),
                    '<path d="M14 4h6v6M20 4l-9 9M11 5H6a2 2 0 0 0-2 2v11a2 2 0 0 0 2 2h11a2 2 0 0 0 2-2v-5"/>');
                open.onclick = () => this._openTerminalSelectionUrl(url);
                row.append(address, copy, open);
                linkBox.appendChild(row);
            }
        };
        refreshPreview = () => {
            const result = editedText ?? previewText();
            if (!preview.hidden) preview.value = result;
            renderLinks(result);
        };
        preview.oninput = () => {
            editedText = preview.value;
            renderLinks(editedText);
        };
        const showEditor = () => {
            preview.hidden = true;
            list.hidden = hint.hidden = false;
            previewBtn.textContent = this._terminalT('manual_unwrap_preview');
        };
        previewBtn.onclick = () => {
            if (!preview.hidden) { showEditor(); return; }
            preview.hidden = false;
            list.hidden = hint.hidden = true;
            previewBtn.textContent = this._terminalT('back');
            refreshPreview();
        };
        cancelBtn.onclick = () => close();
        copyBtn.onclick = async () => {
            if (copyBtn.disabled) return;
            copyBtn.disabled = true;
            // The edited preview wins when it is on screen; going back to the
            // editor keeps the edits until a join decision changes.
            const manual = !preview.hidden ? preview.value : (editedText ?? buildResult());
            const ok = await this._copyTerminalSelection(entry, { manualText: manual });
            // Close only THIS dialog instance: a newer one may have opened
            // while the clipboard write was in flight.
            if (ok === false) {
                // Clipboard refused: keep the dialog open for a retry. A
                // confirm chain may already have destroyed it (transient-menu
                // sweep) — reviving a detached button would be a no-op.
                if (!closed) copyBtn.disabled = false;
                return;
            }
            close();
        };
        let closed = false;
        const close = () => {
            if (closed) return;
            closed = true;
            // Only clear the global handle while it is still OURS — a newer
            // dialog may have replaced it while this one was closing.
            if (this._terminalManualUnwrapClose === close) this._terminalManualUnwrapClose = null;
            const keyHandler = this._terminalManualUnwrapKeydown;
            if (keyHandler) {
                document.removeEventListener('keydown', keyHandler, true);
                this._terminalManualUnwrapKeydown = null;
            }
            overlay.remove();
            try { entry && entry.term && entry.term.focus(); } catch {}
            this._syncAllInputModes?.();
        };
        this._terminalManualUnwrapClose = close;
        overlay.onclick = event => { if (event.target === overlay) this._hideManualUnwrapDialog(); };
        const keydown = event => {
            if (event.key === 'Escape') {
                event.preventDefault();
                event.stopPropagation();
                close();
                return;
            }
            if (event.key !== 'Tab') return;
            // Focus trap over the dialog's VISIBLE buttons, checkboxes and
            // the editable preview (preview mode hides the editor controls).
            const focusable = [...dialog.querySelectorAll(
                'button:not([disabled]), input[type="checkbox"]:not([disabled]), textarea:not([disabled])'
            )].filter(el => !el.closest('[hidden]'));
            if (!focusable.length) return;
            const first = focusable[0];
            const last = focusable[focusable.length - 1];
            const inside = dialog.contains(document.activeElement);
            // Focus is still in the terminal textarea: xterm would turn the
            // Tab into PTY bytes, so take it and enter the dialog.
            if (!inside) {
                event.preventDefault();
                event.stopPropagation();
                (event.shiftKey ? last : first).focus();
                return;
            }
            // Wrap only at the ends; everywhere else the browser's own Tab
            // order must run (preventDefault here used to freeze the focus
            // on any middle control).
            if (event.shiftKey && document.activeElement === first) {
                event.preventDefault();
                event.stopPropagation();
                last.focus();
            } else if (!event.shiftKey && document.activeElement === last) {
                event.preventDefault();
                event.stopPropagation();
                first.focus();
            }
        };
        // Capture phase: the terminal textarea keeps DOM focus (IME-neutral
        // open), and xterm listens for keydown there in capture too — the
        // document capture listener runs FIRST and stops the event before
        // xterm turns Escape/Tab into PTY bytes.
        this._terminalManualUnwrapKeydown = keydown;
        document.addEventListener('keydown', keydown, true);
        refreshPreview();
        document.body.appendChild(overlay);
        this._syncAllInputModes?.();
        // No autofocus: focusing a control here would blur the terminal
        // textarea and close an open IME (same neutrality the link chooser
        // keeps); keyboard users reach the dialog via Tab from the trap.
    }

    _hideManualUnwrapDialog() {
        const close = this._terminalManualUnwrapClose;
        if (close) close();
    }

    // The WebView's own long-press takeover can leave a NATIVE DOM selection
    // on the selectable xterm rows (xterm.css user-select: text) that
    // outlives xterm's selection model — a highlight with no handles, no
    // menu, and no way to dismiss it. When xterm reports no selection, any
    // leftover native selection inside a terminal must go with it.
    _sweepNativeTerminalSelection() {
        try {
            const sel = document.getSelection();
            if (!sel || sel.rangeCount === 0 || sel.isCollapsed) return;
            const node = sel.anchorNode;
            if (!node) return;
            for (const entry of Object.values(this.terminals || {})) {
                if (entry && entry.el && entry.el.contains(node)) {
                    sel.removeAllRanges();
                    return;
                }
            }
        } catch {}
    }

    // Android field report: the copy menu and handles are up but the selected
    // text lost its highlight. Two shapes fit — a late IME-inset refit that
    // drops xterm's selection model right after release (hasSelection()
    // false), and a renderer miss where the model is intact but the selection
    // layer never repaints across the keyboard's inset animation. Re-assert
    // the stored range when the model lost it, then force one repaint either
    // way on the next frame. No-op unless the overlay UI is alive; mid-gesture
    // it retries for a bounded frame budget instead of acting, so drags keep
    // driving their own selection while the press tail gets healed right
    // after the finger lifts — EXCEPT that a swallowed release latches the
    // gesture flag, in which case the exhausted budget heals anyway rather
    // than going silent for the rest of the overlay's life.
    _healTerminalSelectionPaint(entry) {
        // Arm the inset hook on EVERY entry point — including the press one,
        // where _longPressSelecting is still true below. Arming must never be
        // gated by those guards: until 3.52.19's first cut fixed this, the
        // hook was installed only from paths that ran post-release, so the
        // primary press→menu path left the listener dead and no inset event
        // ever triggered a heal (device fault-injection NOT_HEALED 4/4).
        this._hookTerminalSelectionInsetHeal();
        const term = entry && entry.term;
        if (!term || !entry._selectionRange) return;
        // 24 frames ≈ 400ms@60Hz / 200ms@120Hz — one press-release tail.
        const attempt = (triesLeft) => {
            requestAnimationFrame(() => {
                try {
                    if (!entry._selectionRange) return;
                    const alive = document.querySelector('.term-sel-handle')
                        || document.getElementById('terminalSelectionMenu');
                    if (!alive) return;
                    // A handle adjustment is reshaping the selection right now:
                    // never fight it, and its finish re-opens the overlay.
                    if (entry._selectionHandleDragging === true) {
                        if (triesLeft > 0) attempt(triesLeft - 1);
                        return;
                    }
                    // A genuine press keeps _longPressSelecting true only while
                    // the finger is down: retry through that tail. But a
                    // WebView long-press takeover can swallow the release,
                    // latching the flag until the next touch or the release
                    // guard's deadline — when the frame budget runs out, heal
                    // anyway instead of going silently dead behind the stale
                    // latch (device repro: injected insets during the latch
                    // left no highlight until the next touch).
                    if (this._longPressSelecting === true && triesLeft > 0) {
                        attempt(triesLeft - 1);
                        return;
                    }
                    if (typeof term.hasSelection !== 'function' || !term.hasSelection()) {
                        const helpers = window.__omtLongPress;
                        const range = entry._selectionRange;
                        const len = helpers && helpers.selectionLength
                            ? helpers.selectionLength({
                                startCol: range.start.col,
                                startRow: range.start.row,
                                endCol: range.end.col,
                                endRow: range.end.row,
                                cols: term.cols,
                            })
                            : 0;
                        if (len > 0) {
                            const selStart = range.start.col === term.cols
                                ? { col: 0, row: range.start.row + 1 }
                                : range.start;
                            term.select(selStart.col, selStart.row, len);
                        }
                    }
                    // The repaint also covers the paint-miss shape with an
                    // intact model; refresh is what redraws xterm's
                    // selection layer.
                    term.refresh(0, term.rows - 1);
                } catch {}
            });
        };
        attempt(24);
    }

    // Inset events land while the keyboard is still animating — potentially
    // after the release — so re-run the heal on each of them for whichever
    // session owns the live overlay.
    _hookTerminalSelectionInsetHeal() {
        if (this._selectionInsetHealHooked) return;
        this._selectionInsetHealHooked = true;
        window.addEventListener('omt:android-insets', () => {
            requestAnimationFrame(() => {
                try {
                    const menu = document.getElementById('terminalSelectionMenu');
                    const handles = document.querySelector('.term-sel-handle');
                    if (!menu && !handles) return;
                    const sessionId = menu && menu.dataset ? menu.dataset.session : '';
                    const entry = (sessionId && this.terminals && this.terminals[sessionId]) || null;
                    if (entry) this._healTerminalSelectionPaint(entry);
                } catch {}
            });
        });
    }

    // Selection freeze (#13): while the selection menu is up, hold every
    // output chunk in the render buffer so the highlighted rows cannot
    // scroll away, and show a badge saying so. Clearing the selection (menu
    // dismiss in any shape) drains the buffer and output resumes.
    _setTerminalSelectionFrozen(entry, frozen) {
        if (!entry || !entry.el) return;
        if (frozen) {
            if (entry.selectionFrozen) return;
            entry.selectionFrozen = true;
            const badge = document.createElement('div');
            badge.className = 'term-sel-freeze-badge';
            badge.textContent = this._terminalT('selection_freeze_badge');
            entry.el.appendChild(badge);
            return;
        }
        if (!entry.selectionFrozen) return;
        entry.selectionFrozen = false;
        const badge = entry.el.querySelector(':scope > .term-sel-freeze-badge');
        if (badge) badge.remove();
        // Drain what queued while frozen — same bounded flush the output
        // watchdog's resume path uses.
        // gitea#8 round-4 Q05: a snapshot candidate that exhausted its
        // passive freeze budget gets woken by the USER's unfreeze.
        entry.snapshotReplay?.onUnfreeze?.();
        // M5 (code review P2-10): the V2 arbiter gets the SAME immediate
        // wake FIRST — a transaction parked on the freeze gate rechecks
        // now instead of merging into the next poll.
        entry.snapshotV2?.onUnfreeze?.();
        // Round-5 obs-1: a confirmed V2 session whose transaction died in
        // the freeze hold gets a user-grade retry here too (the passive
        // backoff alone burns budget while the user holds a selection).
        // P2-10: only when recovery is actually NEEDED — a healthy
        // idle/clean session must not fire a pointless snapshot request
        // every time the user closes the selection menu.
        // NOTE: no sid in scope (the menu is global) — the arbiter owns it.
        const v2 = entry.snapshotV2;
        if (v2?.v2Confirmed && v2.state !== 'idle') {
            this._snapshotV2TryRequest?.(v2.sessionId, entry, 'manual-refresh');
        }
        if (entry.isSubTerm) {
            this._flushSubTermFrozenBuffer?.(entry.sessionId);
        }
        if (entry.renderBuffer && entry.renderBuffer.length > 0 && !entry.renderFlushPending) {
            entry.renderFlushPending = true;
            const renderFlushMs = this._readTerminalAdvancedSettings().renderFlushMs;
            entry.renderFlushTimer = setTimeout(() => {
                entry.renderFlushTimer = null;
                this._flushRenderBuffer(entry.term, entry);
            }, renderFlushMs);
        }
    }

    // The menu is global (one at a time), so one hide releases every entry.
    _clearTerminalSelectionFreeze() {
        if (!this.terminals) return;
        for (const entry of Object.values(this.terminals)) {
            if (entry && entry.selectionFrozen) this._setTerminalSelectionFrozen(entry, false);
            const subSel = entry?._subTerm?._selectionEntry;
            if (subSel && subSel.selectionFrozen) this._setTerminalSelectionFrozen(subSel, false);
        }
    }

    // Armed by the menu's ×: the frozen frame has no menu left to dismiss
    // it, so the next plain press (desktop has no handles to catch) is the
    // dismissal — clear the selection (xterm model AND any native DOM range)
    // and let output flow again. Without this the desktop X left the pane
    // frozen with no way back short of opening a new menu.
    _armSelectionUnfreezeOnNextPress() {
        if (this._selectionUnfreeze) return;
        const release = (event) => {
            if (event && typeof event.button === 'number' && event.button !== 0) return;
            // A new menu/handles took over the freeze meanwhile.
            if (document.getElementById('terminalSelectionMenu')) return;
            if (document.querySelector('.term-sel-handle')) return;
            this._disarmSelectionUnfreeze();
            this._hideTerminalSelectionOverlay();
        };
        this._selectionUnfreeze = release;
        document.addEventListener('mousedown', release, true);
        document.addEventListener('touchstart', release, true);
    }

    _disarmSelectionUnfreeze() {
        const release = this._selectionUnfreeze;
        if (!release) return;
        this._selectionUnfreeze = null;
        document.removeEventListener('mousedown', release, true);
        document.removeEventListener('touchstart', release, true);
    }

    _hideTerminalSelectionOverlay({ clear = true, forget = false, keepFrozen = false, keepHandles = false } = {}) {
        // forget: desktop dismissals (right-click / Escape / scroll) drop the
        // menu and the per-entry snapshot WITHOUT clearing the xterm selection
        // — unlike clear, it also never sweeps other sessions.
        this._disarmSelectionUnfreeze();
        this._hideTerminalSelectionCopySubmenu();
        this._hideTerminalSelectionLinkChooser();
        const closer = this._terminalSelectionOverlayCloser;
        if (closer) {
            document.removeEventListener('click', closer, true);
            document.removeEventListener('touchstart', closer, true);
            document.removeEventListener('contextmenu', closer, true);
            this._terminalSelectionOverlayCloser = null;
        }
        const keydownCloser = this._terminalSelectionMenuKeydown;
        if (keydownCloser) {
            // Popup-ESC registration: the stored handle is the unregister
            // function (call it; removeEventListener on it is a no-op).
            try { keydownCloser(); } catch (_) { /* already unregistered */ }
            this._terminalSelectionMenuKeydown = null;
        }
        if (!keepHandles) this._removeSelectionHandles();
        this._hideSelectionMagnifier();
        const menu = document.getElementById('terminalSelectionMenu');
        if (menu) {
            const sid = menu.dataset ? menu.dataset.session : '';
            if (typeof menu._cleanup === 'function') {
                try { menu._cleanup(); } catch (_) {}
                menu._cleanup = null;
            }
            menu.remove();
            if ((clear || forget) && sid && this.terminals) {
                const entry = this.terminals[sid];
                if (entry) {
                    entry._pendingSelectionText = null;
                    entry._longPressTouchedUrl = null;
                    entry._longPressTouchedRange = null;
                    entry._selectionRange = null;
                    if (clear && entry.term) {
                        if (typeof this._forceClearTerminalSelection === 'function') this._forceClearTerminalSelection(entry.term);
                        else { try { entry.term.clearSelection(); } catch {} }
                    }
                    const subSel = entry._subTerm?._selectionEntry;
                    if (subSel) {
                        subSel._pendingSelectionText = null;
                        subSel._longPressTouchedUrl = null;
                        subSel._longPressTouchedRange = null;
                        subSel._selectionRange = null;
                        if (clear && entry._subTerm?.term) {
                            if (typeof this._forceClearTerminalSelection === 'function') this._forceClearTerminalSelection(entry._subTerm.term);
                            else { try { entry._subTerm.term.clearSelection(); } catch {} }
                        }
                    }
                }
            }
        } else if (clear && this.terminals) {
            // No menu on screen (e.g. the WebView dropped the touchend that
            // would have opened one, or xterm's DomRenderer resurrected a
            // cleared selection from its stale _selectionRenderModel): the
            // selection and any stale DOM highlight must both go.
            for (const entry of Object.values(this.terminals)) {
                if (!entry) continue;
                const targets = [entry, entry._subTerm?._selectionEntry].filter(Boolean);
                for (const target of targets) {
                    const has = !!(target.term
                        && typeof target.term.hasSelection === 'function'
                        && target.term.hasSelection());
                    const hasStalePaint = !!(target.term && this._hasStaleTerminalSelectionPaint?.(target.term));
                    if (!has && !hasStalePaint && !target._selectionRange
                        && !target._pendingSelectionText) continue;
                    target._pendingSelectionText = null;
                    target._longPressTouchedUrl = null;
                    target._longPressTouchedRange = null;
                    target._selectionRange = null;
                    if (has || hasStalePaint) {
                        if (typeof this._forceClearTerminalSelection === 'function') this._forceClearTerminalSelection(target.term);
                        else if (has) { try { target.term.clearSelection(); } catch {} }
                    }
                }
            }
        }
        // Overlay gone: the freeze goes with it (desktop "forget" dismissals
        // keep the xterm selection but hand control back to it — xterm clears
        // that selection on the next mousedown, so output must flow again).
        // keepFrozen is the menu's X: the frame stays on screen until the
        // selection is cleared (tap / new selection), then resumes.
        if (!keepFrozen) this._clearTerminalSelectionFreeze();
        else this._armSelectionUnfreezeOnNextPress();
        // Typing is useful again.
        this._syncAllInputModes?.();
        if (clear) this._sweepNativeTerminalSelection();
    }

    // Clipboard gate for text that may have been edited by hand (the
    // manual-unwrap links): same sanitize + mixed-script confirm as a
    // regular selection copy, but WITHOUT teardown — the dialog stays open.
    // Returns whether anything was actually written (a declined confirm is
    // not a copy).
    async _copyTerminalTextSafe(text) {
        const bridge = window.__omtShellBridge;
        const write = value => {
            const pending = bridge.writeClipboardText(window, this._shellInfo, { text: value });
            if (this._kb) void pending.then(() => this._kb.rememberClipboardText(value), () => {});
            return pending;
        };
        const ps = window.__omtPasteSafety;
        let written = false;
        try {
            if (!ps || typeof ps.handleTerminalCopy !== 'function') {
                await write(text);
                return true;
            }
            await ps.handleTerminalCopy(text, {
                mode: this.getPasteSafetyMode(),
                clipboard: {
                    writeText: async (value) => {
                        await write(value);
                        written = true;
                    },
                },
                toast: (msg, ms, nonDismissible) => this.showToast(msg, ms, nonDismissible),
                confirmModal: async ({ tokens }) => this.showMixedScriptModal(tokens),
            });
            return written;
        } catch (e) {
            console.warn('terminal link copy failed:', e);
            this.showToast(this.t('copy_failed'));
            return false;
        }
    }

    async _copyTerminalSelection(entry, { keepSelection = false, liveText = null, manualText = null } = {}) {
        // liveText: copy what is highlighted NOW (mac Cmd+C) — menu snapshots
        // can be stale from a previous desktop menu session.
        // manualText: the manual unwrap dialog's own join result — bypasses
        // every snapshot branch (its data is a frozen copy already) but keeps
        // the paste-safety gate below.
        // An explicit manualText (even '') is the dialog's final answer —
        // empty included; never fall back to stale pending/live text.
        const hasManualText = typeof manualText === 'string';
        let text;
        if (hasManualText) text = manualText;
        else text = typeof liveText === 'string' ? liveText : entry._pendingSelectionText;
        if (!text && hasManualText) {
            // The dialog's final answer is empty — nothing to copy, and no
            // fallback may substitute other text for it.
            this._hideTerminalSelectionOverlay();
            return false;
        }
        if (!text) {
            try {
                text = (typeof entry.term.hasSelection === 'function' && entry.term.hasSelection())
                    ? entry.term.getSelection() : '';
            } catch {}
        }
        if (!text) {
            this._hideTerminalSelectionOverlay();
            return false;
        }
        const teardown = () => this._hideTerminalSelectionOverlay(keepSelection
            ? { clear: false, forget: true } : {});
        const bridge = window.__omtShellBridge;
        const write = value => {
            const pending = bridge.writeClipboardText(window, this._shellInfo, { text: value });
            if (this._kb) void pending.then(() => this._kb.rememberClipboardText(value), () => {});
            return pending;
        };
        const ps = window.__omtPasteSafety;
        try {
            if (!ps || typeof ps.handleTerminalCopy !== 'function') {
                await write(text);
                this.showToast(this.t('copied'));
                teardown();
                return true;
            }
            let written = false;
            await ps.handleTerminalCopy(text, {
                mode: this.getPasteSafetyMode(),
                clipboard: {
                    writeText: async (value) => {
                        await write(value);
                        written = true;
                    },
                },
                toast: (msg, ms, nonDismissible) => this.showToast(msg, ms, nonDismissible),
                confirmModal: async ({ tokens }) => this.showMixedScriptModal(tokens),
            });
            if (written) this.showToast(this.t('copied'));
            // Declining the mixed-script confirm writes nothing — close
            // silently either way; only a failure keeps the overlay for retry.
            teardown();
            return true;
        } catch (e) {
            console.warn('terminal selection copy failed:', e);
            this.showToast(this.t('copy_failed'));
            return false;
        }
    }

    // --- Clipboard-file paste bridge ---
    //
    // Agent CLIs (claude, codex, …) read clipboard files by shelling out on
    // the device they run on; a file in the BROWSER clipboard can never
    // reach them. Bridge it: claim the terminal's paste event when it carries
    // files (and no plain text), confirm with the user (the dialog also lets
    // them retarget the directory / rename), upload through the chunked
    // file-transfer channel into the device's paste drop dir (the
    // file_paste_dir op → <tmp>/omtc/<user>), then inject the absolute paths
    // into the PTY — to the CLI it looks exactly like dragged-in file paths.
    // Real keystrokes reach that event only because the Ctrl+V hand-back
    // below stops xterm from swallowing the key (^V + cancel of the default
    // paste); see attachCustomKeyEventHandler in _afterTerminalRuntimeOpen.
    _pasteDirsBySession = null;

    _handleTerminalPasteFiles(sessionId, entry, clipboardData, opts = {}) {
        const pi = window.__omtPasteFile;
        if (!pi || typeof pi.pickClipboardFiles !== 'function') return false;
        const picked = pi.pickClipboardFiles(clipboardData);
        if (!picked) return false;
        // Per-device gate (default ON, off-list in devices.js): files only
        // leave the browser when the DESTINATION device has file paste
        // enabled (the upload lands on that host's disk) and its omtc is
        // new enough. Absent device/session defaults to OFF — native ^V
        // passthrough stays the baseline. An UNLOADED device list must not
        // read as "off": this.allDevices only fills when the Devices tab is
        // opened, so kick a load and re-enter once it lands (paste handlers
        // cannot await).
        const forward = () => (opts?.subTerm
            ? this._pasteClipboardFiles(entry, picked, opts)
            : this._pasteClipboardFiles(entry, picked));
        if (!this._pasteFileEnabledForSession(sessionId)) {
            if (!Array.isArray(this.allDevices) && sessionId) {
                this._ensurePasteDevicesLoaded().then(() => {
                    if (this._pasteFileEnabledForSession(sessionId)) {
                        forward();
                    }
                }).catch(() => {
                    // Device list unloadable — fall through to the paste
                    // flow anyway so _confirmAndPasteFiles surfaces the
                    // dedicated "device list unavailable" message instead of
                    // the paste silently doing nothing.
                    forward();
                });
                return true;
            }
            return false;
        }
        forward();
        return true;
    }

    // Load the device list on demand for the paste flow. The gate
    // (_pasteFileEnabledForSession) and the injection-OS lookup both read
    // this.allDevices, which only fills when the Devices tab is opened — a
    // page that never visited it would fail every paste with "unknown
    // device OS". Fetches at most once; later calls reuse the list.
    async _ensurePasteDevicesLoaded() {
        if (Array.isArray(this.allDevices)) return;
        // fetchAllDevices swallows API errors (console-only) to keep the
        // Devices tab render resilient; the paste flow NEEDS the list, so a
        // silent failure would surface as the misleading "unknown device
        // OS". Reject so the caller can say the load itself failed.
        try {
            await this.fetchAllDevices();
        } finally {
            if (!Array.isArray(this.allDevices)) {
                throw new Error('device list unavailable');
            }
        }
    }

    /**
     * May this session's clipboard files be uploaded to its device? Reads
     * the synced per-device state (devices.js _pasteFileEnabledForDevice:
     * capability + the synced off-list). Unknown session/device defaults
     * to false (injection never happens by accident).
     */
    _pasteFileEnabledForSession(sessionId) {
        if (!sessionId || !this.sessions || typeof this.sessions.find !== 'function') return false;
        const session = this.sessions.find((s) => s && s.id === sessionId);
        if (!session || !session.device_id) return false;
        return typeof this._pasteFileEnabledForDevice === 'function'
            && this._pasteFileEnabledForDevice(session.device_id);
    }

    // Shared tail of the clipboard paste entry points (paste event, keydown
    // takeover). The header-menu entry goes straight to _confirmAndPasteFiles
    // instead: an explicit file-picker gesture is its own consent and must
    // not be blocked by the per-device clipboard gate.
    _pasteClipboardFiles(entry, files, opts = {}) {
        if (opts.gated !== false) {
            // Late re-check: the host-clipboard path awaited reads between the
            // first gate and here — the device toggle may have flipped meanwhile.
            if (!this._pasteFileEnabledForSession(entry.sessionId)) return;
        }
        // Register the session as paste-active: file-op responses for it must
        // dispatch even when the user switches to another session mid-flow.
        if (!this._pasteActiveBySession) this._pasteActiveBySession = new Set();
        const toastHost = opts.subTerm ? this._subTermDialogHost?.(entry.sessionId) : null;
        const toast = (msg, ms) => (toastHost ? this.showTermToast(msg, ms, toastHost) : this.showTermToast(msg, ms));
        if (this._pasteActiveBySession.has(entry.sessionId)) {
            toast(this._fileT('files_transfer_busy'), 4000);
            return;
        }
        this._pasteActiveBySession.add(entry.sessionId);
        this._confirmAndPasteFiles(entry, files, opts)
            .catch((e) => {
                if (e && e.omtCancelled) return; // user closed the dialog / declined mkdir
                console.warn('clipboard file paste failed:', e);
                toast(
                    this._terminalT('paste_file_failed', { message: e && e.message ? e.message : String(e) }),
                    6000,
                );
            })
            .finally(() => this._pasteActiveBySession.delete(entry.sessionId));
    }

    // The confirm dialog is the security boundary (a hostile app can plant
    // files in the clipboard — nothing uploads silently) and the retargeting
    // point: directory + per-file names are editable, Browse… opens the
    // device-side directory picker (files.js pickDirectory). Everything here
    // stays pinned to `entry` — a session switch while the dialog or an
    // upload is in flight must never retarget the upload onto another
    // session's (let alone another device's) transport.
    async _confirmAndPasteFiles(entry, files, opts = {}) {
        let ws = await this._waitForPasteConnection(entry);
        if (!ws) return;
        const pi = window.__omtPasteFile;
        // Quoting needs the device OS; make sure the device list is actually
        // loaded before concluding it is unknown (see _ensurePasteDevicesLoaded).
        try {
            await this._ensurePasteDevicesLoaded();
        } catch (e) {
            // fetchAllDevices failure used to fall through to the generic
            // "unknown device OS" paranoia message, hiding the real cause
            // (2026-09-18 iOS field report). Say what actually broke.
            throw new Error(this._terminalT('paste_file_devices_unavailable',
                { message: e && e.message ? e.message : String(e) }));
        }
        const osKind = this._deviceOsKindForSession(entry.sessionId);
        if (!osKind) {
            // An unknown device never reaches this flow through the gates, so
            // this is paranoia — but name the offending value so a field
            // report pins the unrecognized client_os immediately.
            const session = (this.sessions || []).find((s) => s && s.id === entry.sessionId);
            const device = session && (this.allDevices || []).find((d) => d && d.id === session.device_id);
            throw new Error(this._terminalT('paste_file_unknown_os',
                { os: (device && device.client_os) || '<missing>' }));
        }
        let defaultDir;
        while (!defaultDir) {
            try {
                defaultDir = await this._requestPasteDir(entry.sessionId, ws);
            } catch (error) {
                if (!error.pasteDisconnected) throw error;
                const previous = ws;
                ws = await this._waitForPasteConnection(entry);
                if (!ws) return;
                if (previous === ws && !await this.showConfirm(
                    this._terminalT('paste_file_dialog_title'), this._terminalT('paste_file_retry_connection'),
                    this._terminalT('retry'), undefined, entry.sessionId)) return;
            }
        }
        const dialogHost = opts.subTerm ? this._subTermDialogHost?.(entry.sessionId) : null;
        const plan = await this._showPasteFileDialog(entry, files, defaultDir, osKind, dialogHost);
        if (!plan) {
            const cancelled = new Error('file paste cancelled');
            cancelled.omtCancelled = true;
            throw cancelled;
        }
        if (opts.gated !== false && this._pasteFileEnabledForSession
            && !this._pasteFileEnabledForSession(entry.sessionId)) {
            return;
        }
        const paths = [];
        for (const item of plan.entries) {
            let uploaded;
            do {
                if (!await this._waitForPasteConnection(entry)) return;
                uploaded = await this._uploadPasteFile(
                    entry, plan.dir, item.name, item.file,
                    dialogHost ? { dialogHost } : undefined,
                );
            } while (uploaded === 'connection_lost');
            if (uploaded === false) return;
            paths.push(pi.joinPastePath(plan.dir, item.name, osKind));
        }
        ws = await this._waitForPasteConnection(entry);
        if (!ws) return;
        const targetTerm = opts.subTerm ? entry._subTerm?.term : entry.term;
        const bracketed = !!targetTerm?.modes?.bracketedPasteMode;
        // Same refusal rule as insertFilePath (files.js): without bracketed
        // paste, the injected path lands as raw keystrokes — into an
        // alt-screen app (vim/less) those run as commands. Ask first
        // (2026-09-18 audit A3: the paste-file path only looked at
        // bracketedPaste and missed the alt-screen half).
        const altScreen = !!(targetTerm && targetTerm.buffer
            && targetTerm.buffer.active === targetTerm.buffer.alternate);
        if (!bracketed && altScreen) {
            if (!(await this._confirmRawKeystrokeInsert(paths.join(' '), entry.sessionId))) return;
        }
        const injected = entry.ws === ws && await new Promise(resolve => {
            const data = pi.buildPasteInjection(paths, osKind, bracketed);
            if (opts.subTerm) {
                resolve(this._sendSubTermInput?.(entry.sessionId, data) !== false);
                return;
            }
            if (this._sendInput(entry.sessionId, data, ws, resolve) === false) resolve(false);
        });
        const doneToast = (msg, ms) => (dialogHost ? this.showTermToast(msg, ms, dialogHost) : this.showTermToast(msg, ms));
        if (!injected) {
            doneToast(this._terminalT('paste_file_paths_ready', { paths: paths.join(' ') }), 6000);
            return;
        }
        // The upload dialog held the focus for a while — hand it back so
        // the next keystroke lands in the shell (field report 2026-11-12:
        // paste-file finishes, typing goes nowhere).
        if (opts.subTerm || this.currentSessionId === entry.sessionId) {
            try { targetTerm && targetTerm.focus(); } catch {}
        }
        doneToast(this._terminalT('paste_file_uploaded', { paths: paths.join(' ') }), 6000);
    }

    async _waitForPasteConnection(entry, active = () => true, ask = true) {
        const sid = entry.sessionId;
        const eligible = () => active() && this.terminals[sid] === entry && !entry.ended
            && !entry.userDetached && !entry.paywallDetached && (!this._splitView || this._splitMayOpen(sid));
        const ready = () => entry.ws?.readyState === WebSocket.OPEN
            && entry.e2eReady && entry.wsConfirmed
            && (!entry.deviceOffline || this._p2pDataPlaneAlive?.(sid)) && entry.ws;
        while (eligible()) {
            if (ready()) return ready();
            this.showTermToast(this._terminalT('paste_file_reconnecting'), 3500);
            if (!entry.reconnectAttemptActive && entry.ws?.readyState !== WebSocket.CONNECTING
                && entry.ws?.readyState !== WebSocket.OPEN) this.reconnectNow(sid);
            const deadline = Date.now() + 12000;
            while (eligible() && !ready() && entry.e2eStatus !== 'rejected' && Date.now() < deadline) {
                await new Promise(resolve => setTimeout(resolve, 150));
            }
            if (!eligible()) return null;
            if (ready()) return ready();
            if (!ask || entry.e2eStatus === 'rejected' || !await this.showConfirm(
                this._terminalT('paste_file_dialog_title'), this._terminalT('paste_file_retry_connection'),
                this._terminalT('retry'), undefined, sid)) return null;
        }
        return null;
    }

    _sendPasteFileRequest(message, ws) {
        return new Promise(resolve => {
            const sid = message.session_id;
            const connectionChanged = () => {
                const entry = this.terminals[sid];
                return entry && (entry.ws !== ws || (entry.deviceOffline && !this._p2pDataPlaneAlive?.(sid)));
            };
            const disconnected = () => finish({ disconnected: true });
            const finish = result => {
                clearTimeout(timer);
                ws?.removeEventListener?.('close', disconnected);
                resolve(connectionChanged() ? { disconnected: true } : result);
            };
            const timer = setTimeout(() => finish({ timedOut: true }), 10000);
            ws?.addEventListener?.('close', disconnected, { once: true });
            if (this._fileSend(message, finish, ws, {
                quiet: true,
                onSettled: sent => { if (!sent) disconnected(); },
            }) === false) disconnected();
        });
    }

    async _pasteFileDialogRequest(entry, message, active) {
        for (let attempt = 0; attempt < 2; attempt++) {
            const ws = await this._waitForPasteConnection(entry, active, false);
            if (!ws) break;
            const reply = await this._sendPasteFileRequest(message, ws);
            if (!reply.disconnected && entry.ws === ws) return reply;
        }
        return { disconnected: true };
    }

    // Device OS kind for injection quoting: session → device → normalized
    // 'windows' | 'mac' | 'linux' (os_icons dialect). Unknown when the
    // device is not in the list — callers refuse to inject then.
    _deviceOsKindForSession(sessionId) {
        if (!sessionId || !this.sessions || typeof this.sessions.find !== 'function') return null;
        const session = this.sessions.find((s) => s && s.id === sessionId);
        if (!session || !session.device_id) return null;
        const device = (this.allDevices || []).find((d) => d && d.id === session.device_id);
        if (!device) return null;
        const os = String(device.client_os || '');
        const icons = window.__omtOsIcons;
        if (icons && typeof icons.omtOsKind === 'function') {
            const kind = icons.omtOsKind(os);
            return kind === 'unknown' ? null : kind;
        }
        if (/^windows/i.test(os)) return 'windows';
        if (/^(darwin|mac)/i.test(os)) return 'mac';
        if (/^linux/i.test(os)) return 'linux';
        return null;
    }

    // Modal asking the user to confirm (and adjust) where the pasted files
    // land. Resolves { dir, entries: [{ file, name }] } or null on cancel.
    // Confirm-time order matters: names are sanitized/deduped and WRITTEN
    // BACK to the inputs first (the user sees exactly what will land), then
    // the directory is checked — a missing/unusable dir asks before mkdir,
    // and declining KEEPS THE DIALOG OPEN so the edit state survives. The
    // omtc-side sweep only cleans the default drop directory.
    // All device messages are pinned to
    // sessionId — the Files panel may be looking at a different session.
    _showPasteFileDialog(entry, pickedFiles, defaultDir, osKind, dialogHost = null) {
        const pi = window.__omtPasteFile;
        const sessionId = entry.sessionId;
        return new Promise((resolve) => {
            const overlay = document.createElement('div');
            overlay.className = 'modal-overlay';
            overlay.style.display = 'flex';
            const now = Date.now();
            const rowsHtml = pickedFiles.map((p, i) => {
                const initial = pi.pasteTargetName(p.file, p.mime, now);
                const kind = String(initial.includes('.') ? initial.split('.').pop() : p.mime || '?').toUpperCase();
                const size = this._formatSize(p.file && p.file.size);
                return '<div class="paste-file-row">'
                    + '<span class="paste-file-meta">' + this.escHtml(kind) + ' · ' + this.escHtml(size) + '</span>'
                    + '<input class="paste-file-name-input" data-pf-index="' + i + '" value="' + this.escAttr(initial) + '" spellcheck="false">'
                    + '</div>';
            }).join('');
            overlay.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))('<div class="modal-content paste-file-dialog">'
                + '<h3>' + this.escHtml(this._terminalT('paste_file_dialog_title')) + '</h3>'
                + '<div class="paste-file-list">' + rowsHtml + '</div>'
                + '<div class="paste-file-dir-label">' + this.escHtml(this._terminalT('paste_file_dir_label')) + '</div>'
                + '<div class="paste-file-dir-line">'
                + '<input id="pasteFileDirInput" class="paste-file-dir-input" value="' + this.escAttr(defaultDir || '') + '" spellcheck="false">'
                + '<button type="button" class="modal-btn" data-pf-browse>' + this.escHtml(this._terminalT('paste_file_browse')) + '</button>'
                + '</div>'
                + '<div class="paste-file-cleanup-hint" data-pf-hint></div>'
                + '<div class="paste-file-dir-error" data-pf-dir-error hidden></div>'
                + '<div class="paste-file-actions">'
                + '<button type="button" class="modal-btn" data-pf-cancel>' + this.escHtml(this._terminalT('cancel')) + '</button>'
                + '<button type="button" class="modal-btn primary" data-pf-confirm>' + this.escHtml(this._terminalT('paste_file_confirm')) + '</button>'
                + '</div>'
                + '</div>');
            if (this._mountSessionPopup) {
                if (!this._mountSessionPopup(overlay, sessionId, dialogHost)) return resolve(null);
            } else document.body.appendChild(overlay);
            const dirInput = overlay.querySelector('#pasteFileDirInput');
            const hint = overlay.querySelector('[data-pf-hint]');
            const sameDir = (a, b) => a.replace(/[\\/]+$/, '') === b.replace(/[\\/]+$/, '');
            const syncHint = () => {
                hint.textContent = this._terminalT(sameDir(dirInput.value.trim(), defaultDir)
                    ? 'paste_file_default_cleanup_hint' : 'paste_file_cleanup_hint');
            };
            dirInput.addEventListener('input', syncHint);
            syncHint();
            const close = (value) => { unreg(); overlay.remove(); resolve(value); };
            // Popup-ESC router: ESC cancels the paste dialog like the cancel
            // button instead of falling through to the terminal (the
            // reported case — xterm ate it as \x1b).
            const unreg = (typeof this._registerPopupEscape === 'function')
                ? this._registerPopupEscape(overlay, () => close(null))
                : () => {};  // bare-app rig: no ESC router, pre-router behavior
            overlay._closeSessionPopup = () => close(null);
            overlay.querySelector('[data-pf-cancel]').addEventListener('click', () => close(null));
            overlay.addEventListener('click', (e) => { if (e.target === overlay) close(null); });
            overlay.querySelector('[data-pf-browse]').addEventListener('click', async () => {
                const start = dirInput.value.trim() || defaultDir;
                const ws = await this._waitForPasteConnection(entry, () => overlay.isConnected, false);
                if (!overlay.isConnected) return;
                if (!ws) {
                    setDirError(this._terminalT('paste_file_retry_connection'));
                    return;
                }
                const dir = await this.pickDirectory(start, sessionId, ws, dialogHost);
                if (dir) {
                    dirInput.value = dir;
                    syncHint();
                }
            });
            const dirError = overlay.querySelector('[data-pf-dir-error]');
            const confirmBtn = overlay.querySelector('[data-pf-confirm]');
            const setDirError = (text) => { dirError.textContent = text || ''; dirError.hidden = !text; };
            confirmBtn.addEventListener('click', async () => {
                let dir = dirInput.value.trim();
                if (!dir) {
                    dirInput.classList.add('paste-file-input-invalid');
                    dirInput.focus();
                    return;
                }
                const nameInputs = Array.from(overlay.querySelectorAll('.paste-file-name-input'));
                // Re-sanitize whatever the user typed and write the final
                // names BACK, so what will land on the device is exactly
                // what stays visible in the dialog. Junk falls back to the
                // generated name.
                const names = pi.dedupePasteNames(nameInputs.map((inp, i) => {
                    const cleaned = pi.sanitizePasteFilename(inp.value);
                    return cleaned || pi.generatedPasteFilename(pickedFiles[i].mime, now);
                }));
                nameInputs.forEach((inp, i) => { inp.value = names[i]; });
                const proceed = () => close({
                    dir,
                    entries: pickedFiles.map((p, i) => ({ file: p.file, name: names[i] })),
                });
                // Windows quoting is not literal: a dir carrying cmd /
                // PowerShell metachars would inject expanded — refuse it.
                if (pi.dirNeedsLiteralCheck(osKind) && pi.dirHasShellMetachars(dir)) {
                    setDirError(this._terminalT('paste_file_dir_unsupported', { dir }));
                    return;
                }
                // Directory must exist before uploads: probe with a cheap
                // listing pinned to this session's transport. Unusable or
                // missing → ask before creating (never a silent
                // create_dir_all); declining keeps the dialog open in its
                // edited state.
                confirmBtn.disabled = true;
                setDirError('');
                const active = () => overlay.isConnected;
                try {
                    const msg = await this._pasteFileDialogRequest(entry,
                        { type: 'file_list', session_id: sessionId, cwd: dir }, active);
                    if (!overlay.isConnected) return;
                    if (msg.disconnected || msg.timedOut) {
                        setDirError(this._terminalT('paste_file_retry_connection'));
                        return;
                    }
                    if (!msg.error) {
                        // Adopt the device-resolved path (~ expansion, dir
                        // symlinks) so upload and injected path agree, and
                        // show it in the input.
                        const resolved = msg.cwd || dir;
                        if (resolved !== dir) {
                            dir = resolved;
                            dirInput.value = dir;
                            syncHint();
                        }
                        proceed();
                        return;
                    }
                    const ok = await this.showConfirm(
                        this._terminalT('paste_file_mkdir_title'),
                        this._terminalT('paste_file_mkdir_desc', { dir, message: msg.error }),
                        undefined, undefined, sessionId, undefined, dialogHost,
                    );
                    if (!ok || !active()) return;
                    const mkdir = await this._pasteFileDialogRequest(entry,
                        { type: 'file_mkdir', session_id: sessionId, cwd: dir }, active);
                    if (!active()) return;
                    if (mkdir.disconnected || mkdir.timedOut) {
                        setDirError(this._terminalT('paste_file_retry_connection'));
                    } else if (mkdir.error) {
                        setDirError(this._terminalT('paste_file_mkdir_failed', { message: mkdir.error }));
                    } else {
                        proceed();
                    }
                } catch (error) {
                    if (active()) setDirError(error.message);
                } finally {
                    confirmBtn.disabled = false;
                }
            });
        });
    }

    // Header-menu "Paste File": an explicit gesture, so the per-device
    // clipboard gate does not apply — but the device still needs an omtc
    // with the file_paste_dir op. The system file picker is also the ONLY
    // reliable file source on omtn-android / omtn-ios, whose WebViews cannot
    // hand clipboard files to web content at all.
    async pasteFileFromMenu(targetSessionId = null, opts = {}) {
        const sessionId = targetSessionId || this.currentSessionId;
        const entry = sessionId && this.terminals && this.terminals[sessionId];
        const toastHost = opts.subTerm ? this._subTermDialogHost?.(sessionId) : null;
        const toast = (msg, ms) => (toastHost ? this.showTermToast(msg, ms, toastHost) : this.showTermToast(msg, ms));
        if (!entry || entry.ended || entry.userDetached || entry.paywallDetached) {
            toast(this._terminalT('paste_file_not_connected'), 4000);
            return;
        }
        // The file picker MUST open inside the user gesture: WebKit (omtn
        // WKWebView) silently drops input.click() once the transient
        // activation expires, and awaiting the device-list load here is a
        // network round trip on first use — the recurring "first Paste
        // File click does nothing, later clicks work" report. Only a
        // device list that is ALREADY loaded may gate the picker; otherwise
        // kick the load and run the support check after files arrive.
        const devicesReady = this._ensurePasteDevicesLoaded().catch(() => null);
        const supportToast = () => {
            const session = (this.sessions || []).find((s) => s && s.id === sessionId);
            const device = session && this.allDevices && this.allDevices.find((d) => d && d.id === session.device_id);
            if (device && typeof this._deviceSupportsPasteImage === 'function' && !this._deviceSupportsPasteImage(device)) {
                toast(
                    this._terminalT('paste_file_unsupported', {
                        version: String(device.client_version || '').trim() || this._terminalT('device_settings_paste_version_unknown'),
                    }),
                    6000,
                );
                return true;
            }
            return false;
        };
        if (Array.isArray(this.allDevices) && supportToast()) return;
        const input = document.createElement('input');
        input.type = 'file';
        input.multiple = true;
        input.style.display = 'none';
        document.body.appendChild(input);
        input.addEventListener('change', async () => {
            const files = Array.from(input.files || []).map(
                (f) => ({ file: f, mime: f.type || 'application/octet-stream' }),
            );
            input.remove();
            if (!files.length) return;
            await devicesReady;
            if (supportToast()) return;
            const pasteOpts = opts?.subTerm ? { gated: false, subTerm: true } : { gated: false };
            this._pasteClipboardFiles(entry, files, pasteOpts);
        });
        // A cancelled picker fires no change — drop the hidden input then.
        input.addEventListener('cancel', () => input.remove());
        input.click();
    }

    // WebKitGTK-side companion to the Ctrl+V hand-back above: the native
    // paste event there carries no image data (WebKit bug 218519), so read
    // the clipboard ourselves. Text-bearing clipboards are left to the
    // native paste (the text-deferral rule — same as pickClipboardFiles);
    // image-only ones go through the confirm+upload bridge. Only IMAGES can
    // come back from this path (omtn's native reader is clipboard_read_image)
    // — non-image files reach the device via the header-menu entry instead.
    async _pasteFilesFromHostClipboard(entry, opts = {}) {
        let text = '';
        try {
            if (navigator.clipboard && typeof navigator.clipboard.readText === 'function') {
                text = (await navigator.clipboard.readText()) || '';
            }
        } catch (_) { /* denied — the image read below still applies */ }
        if (text) return; // native paste owns text-bearing clipboards
        if (!this._pasteFileEnabledForSession(entry.sessionId)) return; // per-device gate
        const file = await this._readClipboardImageFile();
        if (!file) return;
        if (opts?.subTerm) {
            this._pasteClipboardFiles(entry, [{ file, mime: file.type || 'image/png' }], opts);
        } else {
            this._pasteClipboardFiles(entry, [{ file, mime: file.type || 'image/png' }]);
        }
    }

    // Clipboard image readers, best-effort: the standard async clipboard API
    // first (Chromium-shaped hosts, and future WebKitGTK once it can hand
    // image data to web content), then omtn's native clipboard reader, which
    // exists exactly because current WebKitGTK cannot.
    async _readClipboardImageFile() {
        try {
            if (navigator.clipboard && typeof navigator.clipboard.read === 'function') {
                const items = await navigator.clipboard.read();
                for (const item of items || []) {
                    const type = (item.types || []).find((t) => String(t).startsWith('image/'));
                    if (!type) continue;
                    const blob = await item.getType(type);
                    return new File([blob], 'clipboard', { type });
                }
            }
        } catch (_) { /* no web-API image support — try the native reader */ }
        try {
            const invoke = window.__TAURI__ && window.__TAURI__.core && window.__TAURI__.core.invoke;
            if (invoke) {
                // The shell-injected reader coordinates the paste report.
                // Current Linux shells ask for native approval before reading.
                const reader = window.__omtReadClipboardImage;
                const img = await (typeof reader === 'function' ? reader() : invoke('clipboard_read_image'));
                if (img && img.mime && img.data_base64) {
                    const bytes = Uint8Array.from(atob(img.data_base64), (c) => c.charCodeAt(0));
                    return new File([bytes], 'clipboard', { type: img.mime });
                }
            }
        } catch (_) { /* native reader unavailable or declined */ }
        return null;
    }

    // One paste-dir request per session (per device); the device answers with
    // its absolute `<tmp>/omtc/<user>` drop dir via file_paste_dir_resp.
    async _requestPasteDir(sessionId, ws) {
        if (!this._pasteDirsBySession) this._pasteDirsBySession = new Map();
        const cached = this._pasteDirsBySession.get(sessionId);
        if (cached) return cached;
        const resp = await this._sendPasteFileRequest({ type: 'file_paste_dir', session_id: sessionId }, ws);
        if (resp.disconnected) {
            throw Object.assign(new Error(this._terminalT('paste_file_not_connected')), { pasteDisconnected: true });
        }
        if (resp.timedOut) throw new Error(this._terminalT('paste_file_dir_timeout'));
        if (resp.status === 'error' || resp.error) throw new Error(resp.error || resp.data || 'file_paste_dir failed');
        let dir;
        try { dir = JSON.parse(resp.data).dir; }
        catch (_) { /* reported below */ }
        if (!dir) throw new Error('malformed file_paste_dir_resp');
        this._pasteDirsBySession.set(sessionId, dir);
        return dir;
    }

    // Pinned to `entry`: _fileUploadOne would otherwise read
    // currentSessionId and ride a DIFFERENT session's transport when the
    // user switches sessions mid-dialog / mid-upload — the file would land
    // on another device while the path still injects here.
    async _uploadPasteFile(entry, dir, name, file, opts = {}) {
        // No client-side size ceiling: the device's client.conf limit
        // (file_max_upload_size) rejects chunk 0 with a typed error — see
        // _fileUploadOne.
        if (this._pendingTransfer) {
            if (!opts.createProgress) this.showTermToast(this._fileT('files_transfer_busy'), 4000);
            else opts.onBusy?.(this._fileT('files_transfer_busy'));
            return false;
        }
        // Same-session transfer mutex (codex round-4 B): a download task or
        // preview pull still running on THIS session means busy — the files
        // panel entry points enforce the same, the paste path must not be
        // the bypass.
        const pasteSid = entry.sessionId;
        const pasteTask = this._downloadTasks && this._downloadTasks.get(pasteSid);
        if ((pasteTask && this._downloadTaskActive(pasteTask))
            || (this._filePullsBySession && this._filePullsBySession.has(pasteSid))) {
            if (!opts.createProgress) this.showTermToast(this._fileT('files_transfer_busy'), 4000);
            else opts.onBusy?.(this._fileT('files_transfer_busy'));
            return false;
        }
        this._pendingTransfer = { kind: 'upload', sessionId: entry.sessionId };
        try {
            // Re-wrap under the paste filename so the shared chunk engine
            // uploads under the name we just injected into the PTY path.
            const renamed = new File([file], name, { type: file.type || 'application/octet-stream' });
            return await this._fileUploadOne(renamed, {
                refreshAfter: false,
                destDir: dir,
                sessionId: entry.sessionId,
                ws: entry.ws,
                retryOnDisconnect: true,
                createProgress: opts.createProgress,
                dialogHost: opts.dialogHost,
            });
        } finally {
            this._pendingTransfer = null;
        }
    }

    // Upstream xterm.js DomRenderer.handleSelectionChanged returns early on
    // `if (!e || !t) return;` BEFORE calling `this._selectionRenderModel.clear()`,
    // leaving stale selectionStart/selectionEnd coordinates on the render model.
    // Any subsequent DomRenderer.handleResize() then repaints that dead ghost
    // highlight while term.hasSelection() stays false, making taps unable to
    // dismiss it. Patch the renderer method once and provide a force-clear helper.
    _patchDomRendererSelectionClear(term) {
        try {
            const renderer = term?._core?._renderService?._renderer?.value;
            if (!renderer || renderer.__omtSelectionClearPatched
                || typeof renderer.handleSelectionChanged !== 'function'
                || !renderer._selectionRenderModel
                || typeof renderer._selectionRenderModel.clear !== 'function') {
                return;
            }
            const orig = renderer.handleSelectionChanged.bind(renderer);
            renderer.handleSelectionChanged = function (start, end, columnSelectMode) {
                if (!start || !end) {
                    try { renderer._selectionRenderModel.clear(); } catch {}
                }
                return orig(start, end, columnSelectMode);
            };
            renderer.__omtSelectionClearPatched = true;
        } catch {}
    }

    _hasStaleTerminalSelectionPaint(term) {
        try {
            const renderer = term?._core?._renderService?._renderer?.value;
            if (!renderer) return false;
            const model = renderer._selectionRenderModel;
            const rowFactory = renderer._rowFactory;
            const container = renderer._selectionContainer;
            return !!(
                (container && container.childElementCount > 0)
                || (rowFactory && (rowFactory._selectionStart || rowFactory._selectionEnd))
                || (model && (model.hasSelection || model.selectionStart || model.selectionEnd))
            );
        } catch {
            return false;
        }
    }

    _clearDomRendererSelectionModel(term) {
        try {
            const renderer = term?._core?._renderService?._renderer?.value;
            if (!renderer) return false;
            const model = renderer._selectionRenderModel;
            const hadModel = !!(model && (model.hasSelection || model.selectionStart || model.selectionEnd));
            if (model && typeof model.clear === 'function') model.clear();
            const rowFactory = renderer._rowFactory;
            const hadFactory = !!(rowFactory && (rowFactory._selectionStart || rowFactory._selectionEnd));
            const container = renderer._selectionContainer;
            const hadDom = !!(container && container.childElementCount > 0);
            if (!hadModel && !hadFactory && !hadDom) return false;
            if (container && typeof container.replaceChildren === 'function') container.replaceChildren();
            if (rowFactory && typeof rowFactory.handleSelectionChanged === 'function') {
                rowFactory.handleSelectionChanged(undefined, undefined, false);
            }
            if ((hadFactory || hadDom) && typeof term.refresh === 'function') {
                term.refresh(0, Math.max(0, (term.rows || 1) - 1));
            }
            return true;
        } catch {
            return false;
        }
    }

    _forceClearTerminalSelection(term) {
        if (!term) return;
        try {
            if (typeof term.clearSelection === 'function') term.clearSelection();
        } catch {}
        this._clearDomRendererSelectionModel(term);
    }

    _afterTerminalRuntimeOpen(entry) {
        const { term, el } = entry;
        this._patchDomRendererSelectionClear?.(term);
        const pasteFile = window.__omtPasteFile;
        const hostClipboardTakeover = typeof pasteFile?.needsPasteKeydownTakeover === 'function'
            && pasteFile.needsPasteKeydownTakeover(navigator.userAgent);
        let hostPastePending = false;
        const pasteFromHost = async () => {
            if (hostPastePending) return;
            hostPastePending = true;
            try { await this._pasteFilesFromHostClipboard(entry); }
            finally { hostPastePending = false; }
        };
        this._initLongPressSelection(entry);
        this._initDesktopSelectionMenu(entry);
        this._initSelectionCopyKeys(entry);
        // Clipboard-file paste bridge: capture phase on the terminal
        // container, ahead of xterm's own textarea paste listener. Claims the
        // event only for file-carrying, text-free clipboards (after the
        // confirm dialog); text pastes flow untouched.
        el.addEventListener('paste', (e) => {
            if (this._handleTerminalPasteFiles(entry.sessionId, entry, e.clipboardData)) {
                e.preventDefault();
                e.stopPropagation();
            } else if (hostClipboardTakeover && e.isTrusted
                && typeof window.__omtReadClipboardImage === 'function'
                && !e.clipboardData?.getData('text/plain')
                && this._pasteFileEnabledForSession(entry.sessionId)) {
                void pasteFromHost();
            }
        }, true);
        // Real Ctrl+V / Cmd+V: xterm's keydown path maps Ctrl+V to a literal
        // ^V (0x16), sends it to the PTY, and cancels the browser paste — so
        // the paste-event bridge above never sees a real keystroke on any
        // platform. When file-paste injection is ENABLED FOR THIS SESSION'S
        // DEVICE, hand the key back: xterm skips it, the browser's native
        // paste fires, and the bridge uploads the clipboard files into the
        // device's drop dir and injects the paths (the cross-device path — a
        // CLI on the remote host cannot read this machine's clipboard). When
        // it is off (user turned the device off), let xterm keep the key: the
        // ^V reaches the CLI untouched, and clipboard-aware CLIs running on
        // THIS host (claude code et al) offer their native "[Image #1]"
        // attachment flow — identical to pasting in a local terminal. On
        // WebKitGTK hosts the native paste carries no image data (WebKit bug
        // 218519), so the takeover below reads the image from the host side
        // (injection mode only).
        if (typeof term.attachCustomKeyEventHandler === 'function') {
            term.attachCustomKeyEventHandler((e) => {
                if (e.type !== 'keydown') return true;
                if (!(e.ctrlKey || e.metaKey) || e.altKey
                    || (e.ctrlKey && e.shiftKey && !hostClipboardTakeover)) return true;
                if ((e.key || '').toLowerCase() !== 'v') return true;
                if (!this._pasteFileEnabledForSession(entry.sessionId)) return true;
                if (hostClipboardTakeover) void pasteFromHost();
                return false;
            });
        }
        const textarea = el.querySelector('textarea');
        if (!textarea) return;
        const mobileTerminalEvent = (event) => {
            const info = this._shellInfo;
            return info?.mobile_shell === true && (info.platform === 'android' || info.platform === 'ios')
                && event.target === textarea && entry.sessionId === this.currentSessionId;
        };
        const softKeyboardKey = (event) => {
            if (!event.defaultPrevented && mobileTerminalEvent(event) && this._kb?.handlePhysicalKey(event)) {
                event.preventDefault();
                event.stopImmediatePropagation();
            }
        };
        el.addEventListener('keydown', softKeyboardKey, true);
        el.addEventListener('keyup', softKeyboardKey, true);
        el.addEventListener('compositionstart', (event) => {
            if (mobileTerminalEvent(event)) this._kb?.startNativeComposition();
        }, true);
        // Chromium IME process keys (live WeChat voice on Windows: keyCode 252
        // "Unidentified", alongside the standard 229) must not reach xterm's
        // keydown guard. The first one lands on _finalizeComposition(false),
        // which tears the composition down mid-stream; every later phrase
        // update is then misread as ordinary keyboard input while the IME is
        // still composing — duplicate whole-text sends via the textarea-diff
        // path and stray control sequences on the PTY. Swallow them on the
        // container's capture phase, ahead of xterm's textarea listeners, so
        // the composition survives until the real compositionend commits it
        // exactly once. 229 (Process) and the standard modifiers stay
        // untouched: xterm's own guard handles those.
        // IME mid-stream protection (WeChat voice on Windows): swallow the
        // UNRECOGNIZED process keydown (keyCode 252 "Unidentified") that
        // would tear a live composition down inside xterm. Deliberately
        // NARROW (codex plan): it used to eat every "Unidentified" on every
        // platform, which on iOS hardware keyboards would also eat keys our
        // semantic rescue below needs to see. 229 and the standard modifier
        // keys stay untouched — xterm's own guard handles those.
        el.addEventListener('keydown', (e) => {
            if (e.keyCode !== 252 || e.key !== 'Unidentified') return;
            e.preventDefault();
            e.stopImmediatePropagation();
        }, true);
        // ── WKWebView iOS hardware-keyboard semantic rescue (gitea #10) ──
        // One listener, installed unconditionally; the platform gate reads
        // the LIVE shell info per event (a late shell injection used to
        // skip installation entirely — the gear-menu cold-start bug was the
        // same class). What it fixes, with the field reports it explains:
        //  - Ctrl+C submits the line instead of interrupting: WebKit sends
        //    key="c" with keyCode=13 and xterm maps 13 → \r (upstream
        //    xtermjs/xterm.js#5742). Intercept by SEMANTICS ahead of xterm.
        //  - A candidate-less SPACE from the iOS Chinese IME arrives as
        //    keyCode=229, isComposing=false, committing via insertText
        //    (xtermjs/xterm.js#5835): our old rescue skipped 229 and xterm
        //    drops the input after a seen keydown. Track the 229 cycle and
        //    take the committed text from beforeinput/input ourselves.
        //  - keypress never fires for hardware keyboards on WKWebView, so
        //    xterm's printable pipeline is dead here; some builds report
        //    key="Spacebar" or "Unidentified" (code="Space") instead.
        // All sends go through _handleTerminalData (the unified path xterm's
        // onData feeds: frozen view, connection, observer gates, soft-keyboard
        // Ctrl/Alt modifiers, auditing).
        let kb229Pending = false; // a 229 keydown whose committed text we own
        let kb229Baseline = '';   // textarea.value at the arming 229 keydown
        const kb229Drop = () => { kb229Pending = false; };
        const iosShellEvent = (e) => {
            const info = this._shellInfo;
            if (!info || info.mobile_shell !== true || info.platform !== 'ios') return;
            // Never double-claim an event an earlier same-node handler already
            // consumed (the selection-copy path preventDefaults its combos).
            if (e.defaultPrevented) return;
            if (e.ctrlKey && !e.altKey && !e.metaKey && !e.shiftKey && !e.isComposing
                && (e.key || '').toLowerCase() === 'c' && e.keyCode !== 229) {
                e.preventDefault();
                e.stopPropagation();
                this._handleTerminalData?.(entry.sessionId, '\x03', entry);
                return;
            }
            if (e.isComposing) return; // a live composition owns the key
            if (e.keyCode === 229) {
                kb229Pending = true;
                try { kb229Baseline = entry.el.querySelector('textarea').value; } catch (_) {}
                return;
            }
            if (e.ctrlKey || e.metaKey || e.altKey) return; // xterm's keydown path
            let ch = null;
            if (e.key === ' ' || e.key === 'Spacebar') ch = ' ';
            else if (e.key === 'Unidentified' && e.code === 'Space') ch = ' ';
            else if (e.key && e.key.length === 1) ch = e.key;
            if (ch === null) return;
            e.preventDefault();
            e.stopPropagation();
            // Clear xterm's dead-key marker on its behalf (a Dead keydown
            // arms it; the follow-up composed char normally clears it in
            // _keyPress/_inputEvent, which we replace here). Feature-detected.
            const core = entry.term && entry.term._core;
            if (core && core._unprocessedDeadKey === true) core._unprocessedDeadKey = false;
            this._handleTerminalData?.(entry.sessionId, ch, entry);
        };
        el.addEventListener('keydown', iosShellEvent, true);
        // The 229 cycle OWNSHIP has a full lifecycle (r1 P1: a bare pending
        // flag leaked across cycle ends and double-sent or swallowed):
        //  - 229 keydown arms it;
        //  - a following compositionstart means the IME actually started a
        //    composition (the 229 was its opening) — hand the cycle BACK to
        //    xterm's composition path;
        //  - keyup / blur / focus loss with no committed text ends the cycle
        //    (xterm's keyup resets _keyDownSeen, so a later plain input is
        //    xterm's to send again);
        //  - insertCompositionText is never ours.
        el.addEventListener('compositionstart', kb229Drop, true);
        el.addEventListener('keyup', kb229Drop, true);
        el.addEventListener('blur', kb229Drop, true);
        // The 229-commit takeover. Cancelable beforeinput: send the text and
        // cancel the insertion (no textarea mutation, no input event — no
        // second sender). Non-cancelable beforeinput: KEEP the pending flag —
        // the following input event is still ours to consume (r1 P1: clearing
        // early left the commit with no sender at all). On the input path the
        // insertion already happened — xterm's _inputEvent drops it (the 229
        // keydown set _keyDownSeen before its keyup reset) — and the textarea
        // keeps its value (r1 P2: clearing it made xterm's pending diff see
        // a SHORTER buffer and emit DEL). Per-CYCLE, not per-character:
        // consecutive spaces are separate 229 cycles.
        const kb229Commit = (e) => {
            const info = this._shellInfo;
            if (!info || info.mobile_shell !== true || info.platform !== 'ios') return;
            if (!kb229Pending || e.isComposing) return;
            if ((e.inputType || '') !== 'insertText') return;
            const data = e.data;
            if (!data) return;
            if (e.type === 'beforeinput') {
                if (!e.cancelable) return; // the input event right after owns it
                kb229Pending = false;
                e.preventDefault();
                this._handleTerminalData?.(entry.sessionId, data, entry);
            } else {
                kb229Pending = false;
                this._handleTerminalData?.(entry.sessionId, data, entry);
                // Restore the textarea to its arming-time baseline. xterm's
                // CompositionHelper has a DEFERRED diff scheduled at the 229
                // keydown (setTimeout(0)); against the inserted text it would
                // re-send the character (r2 P1), and against an emptied
                // textarea it would emit DEL (r1 P2). The baseline makes the
                // diff read zero. Programmatic writes fire no input event.
                try { entry.el.querySelector('textarea').value = kb229Baseline; } catch (_) {}
            }
        };
        el.addEventListener('beforeinput', kb229Commit, true);
        el.addEventListener('input', kb229Commit, true);
        // ── keyboard-event forensics (gitea #10; codex plan step 1) ──
        // Enable with localStorage.setItem('omt_kbtrace','1') (debug console
        // or a remote-debug eval), export via dumpTerminalDiagnostics
        // (kbEventTrace). Rings the last 300 events across the WHOLE chain:
        // raw DOM events on the terminal textarea (capture) + xterm's onData
        // output + the unified-path input, so a misbehaving key can be
        // attributed to a layer in one dump. defaultPrevented is read in a
        // microtask so the record shows the post-listener state.
        const kbTraceOn = () => {
            try { return localStorage.getItem('omt_kbtrace') === '1'; } catch (_) { return false; }
        };
        const kbRec = (fields) => {
            if (!kbTraceOn()) return;
            const arr = (this._kbEventTrace ||= []);
            arr.push(Object.assign({ t: Math.round(performance.now()) }, fields));
            while (arr.length > 300) arr.shift();
        };
        this._dumpKbEventTrace = () => ({ cap: 300, entries: (this._kbEventTrace || []).slice() });
        const kbEvRec = (e) => {
            if (!kbTraceOn()) return;
            kbRec({
                k: e.type, key: e.key, code: e.code, kc: e.keyCode, cc: e.charCode,
                c: e.ctrlKey ? 1 : 0, a: e.altKey ? 1 : 0, m: e.metaKey ? 1 : 0,
                comp: e.isComposing === true ? 1 : 0, it: e.inputType, d: e.data,
                ta: (entry.el.querySelector('textarea') || {}).value || '',
            });
            queueMicrotask(() => kbRec({ k: e.type + ':after', prev: e.defaultPrevented ? 1 : 0 }));
        };
        for (const ty of ['keydown', 'keypress', 'keyup', 'beforeinput', 'input',
            'compositionstart', 'compositionupdate', 'compositionend']) {
            el.addEventListener(ty, kbEvRec, true);
        }
        // (Unconditional: the platform can arrive LATE (shell injection) —
        // a conditional subscription left the trace without xterm output
        // exactly in the cold-start case it exists for (r1 P2). The callback
        // itself checks the switch, so the cost off-iOS is one no-op.)
        if (term && typeof term.onData === 'function') {
            entry.disposables.push(term.onData((d) => kbRec({
                k: 'onData', d,
                hex: Array.from(d, (ch) => ch.charCodeAt(0).toString(16).padStart(2, '0')).join(' '),
            })));
        }
        this._kbHandleDataProbe = (sid, data) => kbRec({
            k: 'unified',
            hex: Array.from(String(data), (ch) => ch.charCodeAt(0).toString(16).padStart(2, '0')).join(' '),
        });
        // xterm.js CompositionHelper bookkeeping gap, observed live on omtn-win
        // with WeChat voice input: the IME streams one long composition and
        // confirms each phrase with an unrecognized mid-composition keydown
        // (keyCode 252 "Unidentified"), which reaches the helper's keydown
        // guard and triggers _finalizeComposition(false). That path
        // synchronously sends the current composition snapshot to the PTY but
        // never records it in _dataAlreadySent, so the real compositionend
        // recomputes from the composition start offset and re-sends the WHOLE
        // text — every mid-stream finalized phrase lands twice on the PTY
        // (prefix double-send), plus a second composition-view flash. Bookkeep
        // on its behalf: record what the synchronous send emitted so the
        // deferred compositionend send starts after it. Platform-neutral — any
        // Chromium IME emitting an unrecognized mid-composition key takes the
        // same path. Feature-detected: a future xterm that renames these
        // internals skips the patch and keeps today's behavior.
        const compositionHelper = term && term._core && term._core._compositionHelper;
        if (compositionHelper
            && typeof compositionHelper._finalizeComposition === 'function'
            && compositionHelper._compositionPosition
            && typeof compositionHelper._compositionPosition.start === 'number'
            && typeof compositionHelper._compositionPosition.end === 'number'
            && !compositionHelper.__omtBookkeepsMidStreamSend) {
            compositionHelper.__omtBookkeepsMidStreamSend = true;
            const finalizeComposition = compositionHelper._finalizeComposition
                .bind(compositionHelper);
            compositionHelper._finalizeComposition = (propagate) => {
                if (!propagate && compositionHelper._isComposing) {
                    const sent = textarea.value.substring(
                        compositionHelper._compositionPosition.start,
                        compositionHelper._compositionPosition.end,
                    );
                    if (sent) compositionHelper._dataAlreadySent = sent;
                }
                finalizeComposition(propagate);
            };
        }
        const isMacDesktopShell = !!(this._shellInfo
            && this._shellInfo.desktop_shell === true
            && this._shellInfo.platform === 'macos');
        // omtn#2 (2026-09-29, iPad field report): the iOS WKWebView shows the
        // same WebKit composition shape as mac desktop — when a candidate is
        // picked, xterm's deferred textarea read races the IME's interim
        // retraction, so the pinyin leaks to the PTY, gets retracted, but the
        // committed candidate never lands. compositionend.data carries the
        // commit reliably on WebKit: send it directly and clear the textarea
        // synchronously (same reasoning as the mac branch, same race, same
        // fix). The retraction itself already reaches the PTY through xterm's
        // own textarea-diff path (the field report shows the pinyin being
        // recalled), so no extra DEL forwarding is wired here.
        const isIosMobileShell = !!(this._shellInfo
            && this._shellInfo.mobile_shell === true
            && this._shellInfo.platform === 'ios');
        // Windows hosts share one TSF event chain in WebView2:
        // IMEs like WeChat voice really commit the interim transcript and then
        // retract it, so the retraction forwarding below applies wherever the
        // browser runs on Windows (not just inside the desktop shell). Deliber-
        // ately NOT gated on isMobile — that also tracks the responsive layout
        // width, and a narrow omtn-win window must keep the Windows path.
        const isWindowsHost = /Windows/i.test(navigator.userAgent);
        // isIosMobileShell is named explicitly even though isMobile is
        // already true on the shell (app.js derives it from mobile_shell):
        // shell info can arrive AFTER this point on a cold start, and the
        // composition branch below keys on the shell identity, not on the
        // responsive width.
        const needsCompositionCleanup = this.isMobile || isMacDesktopShell || isWindowsHost
            || isIosMobileShell;
        if (!needsCompositionCleanup) return;

        this._syncInputMode(textarea);
        let isComposing = false;
        let suppressNextBackspace = false;
        // Windows: an IME that really commits its interim text (e.g. WeChat
        // voice input on Windows) leaves it in the textarea — xterm forwards
        // it to the PTY but nothing clears the textarea. If the IME then
        // RETRACTS that text (beforeinput deleteContentBackward) and
        // re-inserts the final text, the retraction must be forwarded as DEL
        // or the PTY keeps the interim transcript and the final text lands
        // after it. (Live omtn-win telemetry, 2026-09: WeChat voice does NOT
        // take this path — it streams one long composition and never retracts;
        // its double-send is the xterm bookkeeping gap patched above. This
        // handler stays as the net for IMEs that do retract.)
        // The pending state only arms a short window after the commit: a
        // deleteContentBackward outside it is NOT ours to interpret (physical
        // backspaces never produce one — xterm's keydown handler cancels them
        // — but touch/assistive edits might), so it is ignored outright.
        let pendingCommittedCodePoints = 0;
        let pendingCommittedUntil = 0;
        const PENDING_RETRACT_WINDOW_MS = 2000;
        textarea.addEventListener('compositionstart', () => {
            isComposing = true;
            pendingCommittedCodePoints = 0;
            pendingCommittedUntil = 0;
        });
        textarea.addEventListener('compositionend', (e) => {
            isComposing = false;
            if (isMacDesktopShell || isIosMobileShell) {
                // xterm's CompositionHelper reads textarea.value in a deferred
                // setTimeout(0). On macOS WebKit the first composition after
                // direct (English) input can leave textarea.value empty/stale
                // at that read, dropping the committed char. compositionend.data
                // carries the committed text reliably on WebKit, so send it
                // directly and clear the textarea synchronously so xterm's
                // deferred read does not double-send or read a stale value.
                const composed = e.data || '';
                if (composed) {
                    this._handleTerminalData?.(entry.sessionId, composed, entry);
                    textarea.value = '';
                    return;
                }
                if (isIosMobileShell && !isMacDesktopShell) {
                    // Empty-data commit (review P3): fall through to the
                    // 50ms clear below WITHOUT the else-branch's backspace
                    // suppression — keep the legacy mobile safety net armed
                    // so a follow-up deleteContentBackward from the IME is
                    // not forwarded raw.
                    suppressNextBackspace = true;
                    setTimeout(() => { suppressNextBackspace = false; }, 0);
                }
            } else if (isWindowsHost) {
                // Cap the retraction at the commit itself (e.data), NOT the
                // textarea value: the value accumulates across compositions on
                // Windows and is never cleared, so keying the cap on it would
                // let one retraction erase text typed before this commit. The
                // value fallback covers events synthesized without data.
                pendingCommittedCodePoints = [...(e.data || textarea.value)].length;
                pendingCommittedUntil = Date.now() + PENDING_RETRACT_WINDOW_MS;
                // Live telemetry: the Windows textarea previously
                // accumulated forever, with xterm keying its sends on that
                // value (_compositionPosition/_dataAlreadySent). Residue left
                // in it was a landmine — one IME event tripping xterm's
                // textarea-diff path re-sent whole stale lines to the PTY
                // (users saw old history commands appear mid-typing, then the
                // line repaint over their dictated text). Clear the buffer
                // once xterm's deferred compositionend send has read it (that
                // send runs in a setTimeout(0), so 50ms is safely later — the
                // same cadence the other platforms use) and reset the
                // bookkeeping so the next composition starts from a clean
                // slate. Skip the clear when a new composition already began
                // inside the window.
                setTimeout(() => {
                    if (isComposing) return;
                    textarea.value = '';
                    if (compositionHelper && compositionHelper._compositionPosition) {
                        compositionHelper._compositionPosition.start = 0;
                        compositionHelper._compositionPosition.end = 0;
                        compositionHelper._dataAlreadySent = '';
                    }
                }, 50);
                return;
            } else {
                suppressNextBackspace = true;
                setTimeout(() => { suppressNextBackspace = false; }, 0);
            }
            setTimeout(() => { textarea.value = ''; }, 50);
        });
        if (!isMacDesktopShell && !isWindowsHost) {
            textarea.addEventListener('input', () => {
                if (!isComposing) {
                    setTimeout(() => { textarea.value = ''; }, 0);
                }
            });
        }
        if (isMacDesktopShell) {
            // WebKit may emit beforeinput(insertText) even after xterm already
            // handled the physical key and emitted onData. Track xterm output
            // within the active keydown cycle so beforeinput can distinguish
            // that ordinary-key path from an IME direct commit.
            let keydownActive = false;
            let xtermDataDuringKeydown = '';
            // Listen on the parent capture phase. xterm registered its own
            // textarea capture listener during term.open(), so a listener on
            // the same target would run too late for synchronously emitted
            // keys such as space.
            el.addEventListener('keydown', () => {
                keydownActive = true;
                xtermDataDuringKeydown = '';
            }, true);
            const clearKeydownData = () => {
                keydownActive = false;
                xtermDataDuringKeydown = '';
            };
            el.addEventListener('keyup', clearKeydownData, true);
            el.addEventListener('blur', clearKeydownData, true);
            try {
                const disposable = term.onData((data) => {
                    if (keydownActive) xtermDataDuringKeydown += data;
                });
                if (entry.disposables) entry.disposables.push(disposable);
            } catch (_) {}

            // macOS WebKit fires IME direct commits (shift+' → “, shift+[ → 「)
            // as beforeinput(insertText) BEFORE the keydown(229) that xterm's
            // _handleAnyTextareaChanges keys on. By the time that keydown fires
            // the char is already in textarea.value, so xterm's deferred diff
            // snapshots the wrong oldValue and drops the first commit (only the
            // second lands in its setTimeout window — the "first lost, second
            // works" symptom). Send the committed text here and cancel the
            // insertion so xterm's textarea-diff stays empty and consistent,
            // preventing both the loss and any double-send.
            //
            // insertText only: compositions arrive as insertCompositionText
            // and are handled by the compositionend branch above. Ordinary
            // keys that also reach here are ignored when the onData observer
            // proves xterm already sent the same data in this keydown cycle.
            textarea.addEventListener('beforeinput', (e) => {
                if (isComposing) return;
                if (e.inputType !== 'insertText') return;
                const data = e.data;
                if (typeof data !== 'string' || data.length === 0) return;
                e.preventDefault();
                const alreadySentByXterm = keydownActive && xtermDataDuringKeydown === data;
                xtermDataDuringKeydown = '';
                if (alreadySentByXterm) return;
                this._handleTerminalData?.(entry.sessionId, data, entry);
            }, true);
        }
        if (isWindowsHost) {
            // Forward an IME-driven retraction as DEL so the committed interim
            // transcript is erased on the PTY before the re-inserted final
            // text arrives. A deleteContentBackward is only ever interpreted
            // while a retraction is pending (armed by the compositionend
            // above, for a short window): anything else — including unpaired
            // touch/assistive edits — is ignored outright. The final
            // re-inserted text itself is left to xterm's own input-event path
            // (it sends it exactly once).
            textarea.addEventListener('beforeinput', (e) => {
                if (e.inputType !== 'deleteContentBackward') return;
                if (isComposing) return;
                if (pendingCommittedCodePoints <= 0
                    || Date.now() > pendingCommittedUntil) {
                    pendingCommittedCodePoints = 0;
                    return;
                }
                // The retraction targets the just-committed transcript; never
                // delete more than that, whatever else is sitting in the
                // textarea.
                const n = Math.min(
                    [...textarea.value].length,
                    pendingCommittedCodePoints,
                );
                pendingCommittedCodePoints = 0;
                if (n > 0) {
                    // Same gate as xterm's onData path (connection checks,
                    // observer replay, this entry's socket) — NOT _sendInput,
                    // which would bypass them.
                    this._handleTerminalData?.(entry.sessionId, '\x7f'.repeat(n), entry);
                }
                // No preventDefault: the IME owns this edit and must still
                // clear the DOM textarea, and xterm's input handler ignores
                // deleteContentBackward on its own.
            }, true);
        }
        // The mobile soft-keyboard path and the Windows retraction path are
        // mutually exclusive: a narrow omtn-win window trips isMobile's width
        // heuristic and must keep the Windows handler (the mobile one would
        // swallow the retraction and double-delete).
        if (!this.isMobile || isWindowsHost) return;
        textarea.addEventListener('beforeinput', (e) => {
            if (e.inputType !== 'deleteContentBackward') return;
            if (suppressNextBackspace) {
                suppressNextBackspace = false;
                e.preventDefault();
                e.stopImmediatePropagation();
                return;
            }
            let bs = '\x7f';
            if (this.modifiers.ctrl) { bs = '\x08'; this.clearModifiers(); }
            else if (this.modifiers.alt) { bs = '\x1b\x7f'; this.clearModifiers(); }
            this._sendInput(this.currentSessionId, bs);
            e.preventDefault();
            e.stopImmediatePropagation();
        }, true);
    }

    _handleTerminalResize(entry) {
        // Terminal geometry changed (soft keyboard show/hide refit, sidebar
        // toggle, window resize): the long-press selection's cell
        // coordinates no longer match the screen and its fixed-positioned
        // handles would float over the wrong rows. Clear it — except
        // mid-drag, where the gesture's own release re-positions the
        // overlay with fresh geometry.
        // The link chooser is NOT a geometry-coupled UI: it is a plain
        // string list whose lifecycle is user-driven, and it never coexists
        // with a live menu/handles (opening it dismisses those first).
        // Sweeping it here deleted it milliseconds after creation whenever
        // opening it blurred the terminal textarea and closed an open IME —
        // the resulting refit landed back in this handler.
        if (this._longPressSelecting === true) return;
        if (entry && entry._selectionHandleDragging === true) return;
        // A mobile-shell selection with no overlay left (scroll-dismissed
        // highlight) has no probe above — check the xterm model directly, or
        // the stray survives the refit and the first touch after it pops the
        // selection UI out of nowhere. Desktop is excluded: its keep-selection
        // semantics (right-click re-open, drag-select across resizes) rely on
        // a bare xterm selection surviving. A standalone link chooser is
        // excluded too: it is not geometry-coupled, and no sweep may clear
        // the selection behind it (terminal_selection_links.test.js).
        const si = this._shellInfo;
        const mobileShell = !!(si && si.mobile_shell === true
            && (si.platform === 'android' || si.platform === 'ios'));
        if ((entry && entry._selectionRange)
            || document.querySelector('.term-sel-handle')
            || document.getElementById('terminalSelectionMenu')
            || (mobileShell
                && !document.querySelector('[data-terminal-link-chooser]')
                && entry && entry.term
                && typeof entry.term.hasSelection === 'function'
                && entry.term.hasSelection())) {
            this._hideTerminalSelectionOverlay();
        }
    }

    _handleTerminalSelectionChange(entry) {
        // While an overlay-mode long-press drag is active, selection changes
        // are driven by our own touch handling; the user copies explicitly
        // from the overlay. Only ever true inside the omtn-android shell, so
        // every other path keeps the silent copy-on-selection behavior.
        if (this._longPressSelecting === true) return;
        const selection = entry.term.getSelection();
        if (!selection) {
            this._clearDomRendererSelectionModel?.(entry.term);
            const menu = document.getElementById('terminalSelectionMenu');
            if (menu && menu.dataset && menu.dataset.desktop === '1'
                && menu.dataset.session === entry.sessionId) {
                // In a fullscreen alternate buffer, output can invalidate the
                // highlight immediately after the custom menu opens. Desktop
                // actions operate on the mousedown snapshot, so keep that menu
                // stable until an explicit dismissal (copy/cancel/outside/
                // Escape/scroll) instead of flashing it away and exposing the
                // native context menu underneath.
                return;
            }
            // xterm dropped the selection on its own (typically after a
            // resize). Our overlay UI is geometry-stale at that point —
            // tear it down instead of leaving orphaned handles. hide()
            // itself lands here again after its own clearSelection, but by
            // then the UI is already gone and the guard below stays false.
            // The link chooser is deliberately absent from this probe: it
            // has no geometry coupling (see _handleTerminalResize) and is
            // torn down with the menu it belongs to, never standalone.
            if (entry._selectionRange
                || document.querySelector('.term-sel-handle')
                || document.getElementById('terminalSelectionMenu')) {
                entry._selectionRange = null;
                entry._pendingSelectionText = null;
                entry._longPressTouchedUrl = null;
                entry._longPressTouchedRange = null;
                this._hideTerminalSelectionOverlay();
            }
            return;
        }
        // Desktop (omtn-win/mac, desktop browsers): selecting must not touch
        // the clipboard. Copy-on-selection fights fullscreen TUIs (claude,
        // vim): xterm clears the selection on the next keypress, on entering
        // or leaving the alt screen, and when the alt buffer scrolls — so the
        // silent write captured a mid-flight snapshot, and the user's later
        // explicit copy landed on an already-dead selection (mac: WKWebView
        // default Cmd+C copies nothing; win: Ctrl+C delivers SIGINT to the
        // TUI). Mixed-script confirm modals popping over the TUI on a mere
        // selection were part of the same mess. Desktop copies explicitly:
        // Cmd+C / Ctrl+Shift+C / the right-click menu. Mobile keeps the
        // silent copy — there is no keyboard shortcut to copy with.
        // Responsive layout can put a narrow omtn-win/mac window in the
        // mobile bucket. Native desktop capability is authoritative here:
        // selection-change must not start the mobile auto-copy bridge, whose
        // async clipboard round-trip can steal focus and drop the selection
        // as the physical mouse button is released.
        if (this._shellInfo?.desktop_shell === true || !this.isMobile) return;
        const mode = (window.app && typeof window.app.getPasteSafetyMode === 'function')
            ? window.app.getPasteSafetyMode()
            : 'strict';
        const ps = (typeof window !== 'undefined' && window.__omtPasteSafety) || {};
        if (typeof ps.handleTerminalCopy !== 'function') {
            navigator.clipboard.writeText(selection).catch(() => {});
            return;
        }
        ps.handleTerminalCopy(selection, {
            mode,
            clipboard: navigator.clipboard,
            toast: (msg, ms, nonDismissible) => window.app && window.app.showToast
                ? window.app.showToast(msg, ms, nonDismissible)
                : console.warn('OMT paste-safety:', msg),
            confirmModal: async ({ tokens }) => {
                if (window.app && typeof window.app.showMixedScriptModal === 'function') {
                    return await window.app.showMixedScriptModal(tokens);
                }
                return window.confirm(
                    (window.app && typeof window.app.t === 'function')
                        ? window.app.t('mixed_script_fallback_confirm', { tokens: tokens.join(', ') })
                        : 'Selection contains mixed-script tokens that can mimic safe identifiers: '
                            + tokens.join(', ') + '\n\nCopy anyway?',
                );
            },
        }).catch((e) => console.warn('handleTerminalCopy error:', e));
    }

    _terminalInputPath(sessionId, entry) {
        if (!entry || entry.ended || entry.frozenView || entry.splitFrozen) return null;
        // A healthy direct path carries input while the relay reconnects.
        if (this._p2pDataPlaneAlive?.(sessionId)) return this._p2p?.transport?.(sessionId) || 'p2p';
        if (entry.ws?.readyState !== WebSocket.OPEN || entry.observer?.helloPending) return null;
        if (entry.observer?.resumeResult === 'replay' && entry.observer?.replayDone !== true) return null;
        return 'ws';
    }

    _noteNetworkInputAvailable(sessionId, entry = this.terminals?.[sessionId]) {
        const diagnostics = window.__omtNetworkDiagnostics;
        if (!diagnostics || !this._e2e?.[sessionId]?.currentKey) return;
        const transport = this._terminalInputPath(sessionId, entry);
        if (transport) diagnostics.recordOnce('input_available', sessionId, { transport });
    }

    _handleTerminalData(sessionId, data, entry) {
        if (this._splitView && (this.currentSessionId !== sessionId || entry?.splitFrozen)) return;
        if (entry?.frozenView) return;
        this._kbHandleDataProbe?.(sessionId, data);
        const transport = this._terminalInputPath(sessionId, entry);
        if (!transport) return;
        const snapshotPhase = entry?.snapshotReplay?.phase || 'live';
        const filtered = this._filterTerminalQueries(data, {
            allowResponses: snapshotPhase === 'live',
        });
        if (!filtered) {
            entry.snapshotReplay?.recordOutboundData?.(data, { filtered: null, sent: false });
            return;
        }
        let modified = filtered;
        if (this.modifiers.ctrl || this.modifiers.alt) {
            if (filtered.length === 1 && filtered.charCodeAt(0) >= 32) {
                let ch = filtered;
                if (this.modifiers.ctrl && ch.toLowerCase() >= 'a' && ch.toLowerCase() <= 'z') {
                    modified = String.fromCharCode(ch.toUpperCase().charCodeAt(0) - 64);
                }
                if (this.modifiers.alt) {
                    modified = '\x1b' + modified;
                }
                this.clearModifiers();
            }
        }
        entry.snapshotReplay?.recordOutboundData?.(data, { filtered, sentData: modified, sent: true });
        // Debug-mode counterpart of terminal-message-output: records what the
        // page actually sent to the PTY (IME commits, retraction DELs, keys —
        // after query filtering and modifier handling). Without this the
        // operation history is half-blind: screen-level writes are visible
        // but there is no way to correlate them with what the user's input
        // produced, which is exactly what IME debugging needs.
        this._recordTerminalOperation(entry, 'terminal-message-input', {
            phase: 'send',
            input: modified,
        });
        if (this._sendInput(sessionId, modified, entry.ws) !== false) {
            window.__omtNetworkDiagnostics?.recordOnce('first_input', sessionId, { transport });
        }
    }

    _resolveAcpCreateMeta(sessionId) {
        const localCreate = typeof this._peekLocalCreate === 'function'
            ? this._peekLocalCreate(sessionId)
            : (this._localCreates?.[sessionId] || null);
        const agentPending = this._agentPendingCreateFor?.(sessionId) || null;
        return { localCreate, agentPending };
    }

    _sessionNeedsAcpView(sessionId) {
        if (!sessionId) return false;
        const session = (this.sessions || []).find(s => s && s.id === sessionId);
        if (session?.session_kind === 'acp') return true;
        const { localCreate, agentPending } = this._resolveAcpCreateMeta(sessionId);
        return localCreate?.cmd === '__omt_acp__'
            || agentPending?.params?.cmd === '__omt_acp__';
    }

    _buildAcpSessionSeed(sessionId, session, localCreate, agentPending) {
        if (session) return session;
        const rawArgs = localCreate?.args || agentPending?.params?.args || '';
        let parsed = null;
        if (typeof rawArgs === 'string' && rawArgs.trim().startsWith('{')) {
            try { parsed = JSON.parse(rawArgs); } catch (_) { parsed = null; }
        }
        const deviceId = localCreate?.deviceId || agentPending?.deviceId || '';
        const seed = {
            id: sessionId,
            session_kind: 'acp',
        };
        if (deviceId) seed.device_id = deviceId;
        if (localCreate?.name || agentPending?.params?.name) {
            seed.name = localCreate?.name || agentPending?.params?.name;
        }
        if (localCreate?.cwd || agentPending?.params?.cwd) {
            seed.cwd = localCreate?.cwd || agentPending?.params?.cwd;
        }
        if (parsed && typeof parsed === 'object') {
            if (parsed.agent_id) seed.agent_id = String(parsed.agent_id);
            if (parsed.permission_mode) seed.permission_mode = String(parsed.permission_mode);
            if (typeof parsed.yolo === 'boolean') seed.yolo = parsed.yolo;
            if (parsed.provider_id) seed.provider_id = String(parsed.provider_id);
        }
        return seed;
    }

    _reconcileAcpTerminalEntry(sessionId) {
        const entry = this.terminals?.[sessionId];
        if (!entry || entry.isAcp) return false;
        if (!this._sessionNeedsAcpView(sessionId) || !window.__omtAcpView?.AcpSessionView) {
            return false;
        }
        const splitPane = this._splitPane?.(sessionId) || null;
        const isCurrent = this.currentSessionId === sessionId && !this._splitView;
        const hadLiveTransport = Boolean(
            entry.ws && (entry.ws.readyState === WebSocket.OPEN || entry.ws.readyState === WebSocket.CONNECTING)
        ) || Boolean(entry.reconnectTimer);
        this._destroyTerminal(sessionId);
        if (splitPane) {
            this._splitOpen?.(splitPane);
            return true;
        }
        if (isCurrent) {
            if (typeof this.connectTerminal === 'function') {
                this.connectTerminal(sessionId);
            } else {
                const next = this._getOrCreateTerminal(sessionId);
                this.term = next.term;
                this.fitAddon = next.fitAddon;
                if (next.el) next.el.style.display = 'block';
                this._updateInputboxVisibility?.();
                this._updateFreezeUI?.();
                this._updateSoftKeyboardVisibility?.();
                if (hadLiveTransport) this._openSessionWS?.(sessionId);
            }
            return true;
        }
        return true;
    }

    // Create or retrieve a per-session terminal instance
    _getOrCreateTerminal(sessionId) {
        const existing = this.terminals[sessionId];
        const session = (this.sessions || []).find(s => s && s.id === sessionId);
        if (session?.session_kind === 'page' || this._isPageSession?.(sessionId)) {
            if (existing?.isPage) return existing;
            if (existing) this._destroyTerminal(sessionId);
            return this._createPageTerminalEntry(sessionId);
        }
        const { localCreate, agentPending } = this._resolveAcpCreateMeta(sessionId);
        const isAcp = session?.session_kind === 'acp'
            || localCreate?.cmd === '__omt_acp__'
            || agentPending?.params?.cmd === '__omt_acp__';
        if (existing) {
            if (!existing.isAcp && isAcp && window.__omtAcpView?.AcpSessionView) {
                this._destroyTerminal(sessionId);
            } else {
                return existing;
            }
        }
        if (isAcp && window.__omtAcpView?.AcpSessionView) {
            const acpSession = this._buildAcpSessionSeed(sessionId, session, localCreate, agentPending);
            const terminalRoot = this._splitPane?.(sessionId)?.terminal || document.getElementById('terminal');
            const el = document.createElement('div');
            el.className = 'terminal-instance omt-acp-session-host';
            el.style.width = '100%';
            el.style.height = '100%';
            if (terminalRoot) terminalRoot.appendChild(el);
            let acpView = null;
            const entry = {
                sessionId,
                el,
                isAcp: true,
                acpView: null,
                ws: null,
                wsConfirmed: false,
                e2eReady: false,
                hasConnected: false,
                ended: false,
                term: {
                    cols: 80,
                    rows: 24,
                    options: {},
                    buffer: { active: { viewportY: 0, baseY: 0, length: 0 } },
                    unicode: {},
                    focus: () => acpView?.focusComposer?.(),
                    blur: () => {},
                    write: () => {},
                    clear: () => {},
                    reset: () => {},
                    resize: () => {},
                    scrollToBottom: () => acpView?._scrollToBottom?.(false),
                    dispose: () => acpView?.destroy?.(),
                },
                fitAddon: {
                    fit: () => {},
                    proposeDimensions: () => ({ cols: 80, rows: 24 }),
                },
                scrollState: { autoFollow: true, dispose: () => {} },
                sendResize: () => false,
                appendLiveOutput: (chunk) => acpView?.handleRawOutput?.(chunk),
                clearRenderFlushTimer: () => {},
                dispose: () => acpView?.destroy?.(),
            };
            const sessionDevice = (this.allDevices || this.devices || []).find(
                (d) => d && (d.id === acpSession?.device_id || d.device_id === acpSession?.device_id)
            );
            const mapProviders = acpSession?.device_id
                ? this._deviceLlmProviders?.get?.(acpSession.device_id)
                : null;
            const rawDeviceProviders = Array.isArray(mapProviders)
                ? mapProviders
                : (Array.isArray(sessionDevice?.llm_providers) ? sessionDevice.llm_providers : []);
            const deviceProviders = acpSession?.agent_id && typeof this._llmProviderMatchesAgent === 'function'
                ? rawDeviceProviders.filter((p) => this._llmProviderMatchesAgent(p, acpSession.agent_id))
                : rawDeviceProviders;
            acpView = new window.__omtAcpView.AcpSessionView(el, {
                sessionId,
                session: acpSession || {},
                draftKey: this._acpDraftKey?.(sessionId, session || acpSession),
                onLiveState: (state, code) => this._cacheAgentState?.(sessionId, state, code),
                availableProviders: deviceProviders,
                openCodexHandoff: (view, id, name) => this._openCodexHandoff(view, id, name),
                openAddProvider: acpSession?.device_id
                    ? () => this.showDeviceSettingsModal?.(acpSession.device_id, {
                        initialTab: 'agent',
                        agentSubTab: 'providers',
                        openAddProvider: true,
                        agentId: acpSession.agent_id || '',
                    })
                    : null,
                openEditProvider: acpSession?.device_id
                    ? (providerId) => this.showDeviceSettingsModal?.(acpSession.device_id, {
                        initialTab: 'agent',
                        agentSubTab: 'providers',
                        editProviderId: String(providerId || '').trim(),
                        agentId: acpSession.agent_id || '',
                    })
                    : null,
                openResetTerminal: acpSession?.device_id
                    ? ({ agentId, command, sessionName } = {}) => {
                        const cmdText = String(command || '').trim();
                        const canUseSubTerm = Boolean(
                            cmdText
                            && typeof this.sendTextToSubTerm === 'function'
                            && (!acpView?._omtcCapabilitiesKnown || acpView?.omtcCapabilities?.subTerm)
                        );
                        if (canUseSubTerm && this.sendTextToSubTerm(sessionId, cmdText, null, { submit: true })) {
                            return;
                        }
                        return this._launchAcpHelperTerminal?.({
                            deviceId: acpSession.device_id,
                            agentId: agentId || acpSession.agent_id,
                            agentName: acpSession.agent_name || agentId || acpSession.agent_id,
                            rawCmd: command,
                            sessionName: sessionName || `${acpSession.agent_name || acpSession.agent_id} Reset`,
                            cwd: acpSession.cwd || '',
                        });
                    }
                    : null,
                openAgentResources: (agent, cwd, kind) => this.openAgentResources(acpSession.device_id, agent, cwd, kind),
                registerTaskPopup: (el, close) => {
                    const unreg = this._registerPopupEscape?.(el, close);
                    const untrap = this._trapModalFocus?.(el);
                    return () => { untrap?.(); unreg?.(); };
                },
                isMobile: !!this.isMobile,
                t: (k, v) => this.t(k, v),
                openExternalUrl: (url) => {
                    const sb = window.__omtShellBridge;
                    if (sb && typeof sb.openExternalUrl === 'function') {
                        sb.openExternalUrl(window, this._shellInfo, { url });
                    } else if (typeof window.open === 'function') {
                        window.open(url, '_blank', 'noopener');
                    }
                },
                openFilePath: (path, line, endLine) => this._openAcpFileLink(sessionId, path, line, endLine),
                listFiles: (dirPath) => this._listAcpDirectoryFiles(sessionId, dirPath),
                repairAdapter: acpSession?.device_id && acpSession.agent_id
                    ? async () => {
                        const target = this._deviceViewerTarget(acpSession.device_id);
                        if (!target) return 'unreachable';
                        const reply = await this._requestDeviceCatalog(target, {
                            op: 'repair_acp_adapter', agent_id: acpSession.agent_id,
                        });
                        return reply?.acp_repair || 'unsupported';
                    }
                    : null,
                installAdapter: acpSession?.device_id && ['claude', 'codex', 'pi'].includes(acpSession.agent_id)
                    ? ({ useMirror = false, registry = '', upgradePi = false, fromLegacyBanner = false } = {}) => this._launchAcpAdapterInstallerFromSession?.({
                        upgradePi,
                        host: acpView?.loginPanel?.parentElement,
                        deviceId: acpSession.device_id,
                        agentId: acpSession.agent_id,
                        agentName: acpSession.agent_name || acpSession.agent_id,
                        useMirror: Boolean(useMirror),
                        registry: String(registry || '').trim(),
                        fromLegacyBanner: Boolean(fromLegacyBanner),
                        onStateChange: fromLegacyBanner
                            ? (state) => acpView?.setLegacyAdapterUpgradeState?.(state)
                            : null,
                        onRestartAdapter: fromLegacyBanner
                            ? () => acpView?.restartAdapter?.()
                            : null,
                        cwd: acpSession.cwd || '',
                    })
                    : null,
                onBrowseDir: acpSession?.device_id
                    ? (path) => this._listDeviceDirectory(acpSession.device_id, path)
                    : null,
                onCwdChanged: (newCwd) => {
                    if (!newCwd) return;
                    if (session) session.cwd = newCwd;
                    const listed = (this.sessions || []).find(s => s && s.id === sessionId);
                    if (listed) listed.cwd = newCwd;
                    this.renderSessionList?.();
                },
                onSessionNameChanged: (newName) => {
                    const clean = String(newName || '').trim();
                    if (!clean) return;
                    if (session) session.name = clean;
                    const listed = (this.sessions || []).find(s => s && s.id === sessionId);
                    if (listed) listed.name = clean;
                    if (this.currentSessionId === sessionId) {
                        const target = listed || session;
                        const label = target && typeof this._sessionDisplayName === 'function'
                            ? this._sessionDisplayName(target)
                            : clean;
                        this.setSessionLabel?.(label);
                    }
                    this.renderSessionList?.();
                },
                uploadAttachment: (file, opts) => this._uploadAcpAttachment(sessionId, file, opts),
                showToast: (msg, isError) => this.showToast?.(msg, isError ? 3000 : 1800),
                copyText: (text) => this._copyTextRaw?.(text),
                saveHistoryArchive: async (text, name, signal) => {
                    const invoke = this._fileSaveBridgeInvoke();
                    if (invoke) {
                        const bytes = new TextEncoder().encode(text);
                        const saved = await this._saveFileViaBridge(invoke, bytes, name,
                            { mime: 'application/json', signal });
                        if (!signal?.aborted && typeof this._showFileSavedModal === 'function') {
                            this._showFileSavedModal(saved.handle, saved.path, name, bytes.length);
                        }
                        return saved;
                    }
                    if (this._shellInfo?.platform === 'android' || this._shellInfo?.platform === 'ios') {
                        throw new Error('history_export_unavailable');
                    }
                    return this._configBackupSaveText(text, name);
                },
                onSelectionContextMenu: (text, x, y, opts) => this._showAcpSelectionMenu(sessionId, text, x, y, opts),
                onImageContextMenu: (opts) => this._showImageContextMenu?.(opts),
                onSubTermEvent: (ev) => this._onSubTermEvent?.(sessionId, ev),
                onSendToSubTerm: (cmd, anchorEl) => this.sendTextToSubTerm?.(sessionId, cmd, anchorEl),
                onAgentSelectionChange: (change) => {
                    const sess = (this.sessions || []).find(s => s.id === sessionId);
                    const devId = sess?.device_id || '';
                    const agId = sess?.agent_id || '';
                    if (!devId || !agId) return;
                    if (Array.isArray(change?.availableModels)) {
                        this.recordDeviceAcpKnownModels?.(devId, agId, change.availableModels);
                    }
                    if (change && ('provider_id' in change || 'model_id' in change)) {
                        this.recordDeviceAcpLastSelection?.(devId, agId, change);
                    }
                },
                onSyncStalled: () => this._recoverStalledAcpSession?.(sessionId) === true,
                registerPopupEscape: (el, onEscape) => this._registerPopupEscape?.(el, onEscape),
                isFrozen: () => false,
                sendCommand: (cmd) => {
                    const readOnly = [
                        'sync', 'history_page', 'history_detail', 'refresh_quota',
                        'sub_term_open', 'sub_term_input', 'sub_term_resize', 'sub_term_close',
                    ].includes(cmd?.op);
                    if (!readOnly && this._splitView && this.currentSessionId !== sessionId
                        && this._splitView.panes.get(sessionId)?.minimized === false
                        && this._splitMayOpen?.(sessionId) && !entry.splitFrozen) {
                        this._splitActivate?.(sessionId);
                    }
                    const payload = JSON.stringify(cmd);
                    return new Promise((resolve) => {
                        const queued = readOnly
                            ? this._sendTerminalInputFrame(sessionId, payload, entry.ws, (ok) => resolve(ok !== false))
                            : this._sendInput(sessionId, payload, entry.ws, (ok) => resolve(ok !== false));
                        if (queued === false) resolve(false);
                    });
                },
            });
            entry.acpView = acpView;
            this.terminals[sessionId] = entry;
            this.applyFontSettings?.(sessionId, null);
            if (!localCreate && !agentPending) void acpView.ensureCacheHydrated();
            return entry;
        }
        const runtime = window.__omtTerminalRuntime;
        const browser = window.__omtTerminalBrowser;
        const scroll = window.__omtTerminalScroll;
        const render = window.__omtTerminalRender;
        const snapshot = window.__omtTerminalSnapshot;
        const snapshotV2 = (typeof window !== 'undefined' && window.__omtSnapshotV2) || null;
        const pathLinks = window.__omtTerminalPathLinks;
        if (this._isSoftwareGpu === undefined) {
            this._isSoftwareGpu = browser.detectSoftwareGpu();
        }
        const entry = runtime.createTerminalSessionRuntime({
            app: this,
            sessionId,
            deps: {
                TerminalCtor: Terminal,
                FitAddonCtor: FitAddon.FitAddon,
                WebLinksAddonCtor: WebLinksAddon.WebLinksAddon,
                openExternalUrl: (url) => {
                    const sb = window.__omtShellBridge;
                    if (sb && typeof sb.openExternalUrl === 'function') {
                        sb.openExternalUrl(window, this._shellInfo, { url });
                    } else if (typeof window.open === 'function') {
                        window.open(url, '_blank', 'noopener');
                    }
                },
                CanvasAddonCtor: window.CanvasAddon && window.CanvasAddon.CanvasAddon,
                chooseRenderer: browser.chooseTerminalRenderer,
                navigatorUserAgent: (typeof navigator !== 'undefined' && navigator.userAgent) || '',
                navigatorMaxTouchPoints: (typeof navigator !== 'undefined') ? navigator.maxTouchPoints : undefined,
                isSoftwareGpu: this._isSoftwareGpu,
                createElement: (tag) => document.createElement(tag),
                terminalRoot: this._splitPane?.(sessionId)?.terminal || document.getElementById('terminal'),
                ResizeObserverCtor: ResizeObserver,
                createScrollState: (runtimeEntry) => new scroll.TerminalScrollState({
                    sessionId: runtimeEntry.sessionId,
                    onChange: () => {
                        if (this.currentSessionId !== runtimeEntry.sessionId) return;
                        this._autoScrollToBottom = runtimeEntry.scrollState.autoFollow;
                        this._updateAutoScrollIndicator();
                    },
                }),
                createScheduler: (runtimeEntry) => new render.TerminalRenderScheduler(runtimeEntry),
                createSnapshotReplay: (runtimeEntry) => new snapshot.TerminalSnapshotReplay(runtimeEntry),
                createSnapshotV2: snapshotV2 ? (runtimeEntry) => new snapshotV2.SnapshotV2Client(runtimeEntry.sessionId, {
                    wireSessionId: () => runtimeEntry.wireSessionId || runtimeEntry.sessionId,
                    getEntry: () => (this.terminals?.[runtimeEntry.sessionId] === runtimeEntry ? runtimeEntry : null),
                    viewerId: () => this._snapshotV2ViewerId(runtimeEntry.sessionId),
                    sourceId: () => this._snapshotV2SourceId(runtimeEntry.sessionId),
                    connGen: () => this._snapshotV2ConnGen(runtimeEntry),
                    sendRequest: (maxBytes, viewerId, connGen, reqId, onSettled) =>
                        this._sendSnapshotRequestV2(runtimeEntry.sessionId, maxBytes, viewerId, connGen, reqId, runtimeEntry.ws, onSettled) === true,
                    onPartialShown: (meta) => this._onSnapshotV2PartialShown(runtimeEntry.sessionId, runtimeEntry, meta),
                    onApplied: (meta) => this._onSnapshotV2Applied(runtimeEntry.sessionId, runtimeEntry, meta),
                    onConnectionLost: () => runtimeEntry.el.querySelector('.terminal-recovery-popup')?.remove(),
                    // Issue #8 fix: post-Applied end-state verification
                    // (same restore the legacy trailing confirm runs).
                    verifyModesRestore: (modes) => this._snapshotModesVerifyRestore(runtimeEntry, runtimeEntry.term, modes),
                    // gitea#8 M4: a failed V2 request while the capability
                    // is still UNCONFIRMED (X3 window) — the attach
                    // lifecycle must not wait on a dead negotiation.
                    onV2Unanswered: (why) => this._onSnapshotV2Unanswered(runtimeEntry.sessionId, runtimeEntry, why),
                    onFormatDowngrade: (why) => this._onSnapshotV2FormatDowngrade(runtimeEntry.sessionId, runtimeEntry, why),
                    appendLive: (chunk) => this._appendLiveOutput(runtimeEntry, chunk),
                    // The event NAME rides along in extra — without it the
                    // history rows were anonymous ({reasons:…} with no
                    // way to tell v2-request from v2-partial-shown).
                    record: (event, extra) => this._recordTerminalOperation(runtimeEntry, 'snapshot-v2', { extra: { ...(extra || {}), event } }),
                }) : null,
                createPathLinkProvider: pathLinks && pathLinks.terminalPathLinkProvider,
                openTerminalFileLink: (uri) => {
                    const path = pathLinks?.terminalFileLinkPath?.(uri);
                    if (path) pathLinks.navigateTerminalPath(this, path, sessionId);
                },
                afterOpen: (runtimeEntry) => this._afterTerminalRuntimeOpen(runtimeEntry),
            },
        });
        entry.sendResize = (cols, rows) => {
            if (this._splitView && !this._splitCanResize(sessionId, cols, rows)) return false;
            if (!entry.ws || entry.ws.readyState !== WebSocket.OPEN) return false;
            return this._sendResize(sessionId, cols, rows, entry.ws) === true;
        };
        entry.appendLiveOutput = (chunk) => this._appendLiveOutput(entry, chunk);
        entry.clearRenderFlushTimer = () => this._clearRenderFlushTimer(entry);
        this.terminals[sessionId] = entry;
        return entry;
    }

    // Destroy a per-session terminal
    _destroyTerminal(sessionId) {
        const entry = this.terminals[sessionId];
        if (!entry) return;
        entry._disposeDesktopSelectionMenu?.();
        // Drop a copy overlay pointing at this session before the term goes.
        const menu = document.getElementById('terminalSelectionMenu');
        const chooser = document.querySelector('[data-terminal-link-chooser]');
        if ((menu && menu.dataset && menu.dataset.session === sessionId)
            || (chooser && chooser.dataset && chooser.dataset.session === sessionId)) {
            this._hideTerminalSelectionOverlay({ clear: false });
        }
        entry._longPressTouchedUrl = null;
        entry._longPressTouchedRange = null;
        this._logObserverDiagnostic('destroy_terminal', sessionId, entry);
        this._detachSession(sessionId);
        if (entry.isPage) {
            void this._closeNativePageSession?.(sessionId);
        }
        if (entry.dispose) {
            entry.dispose();
        } else {
            entry.disposables?.forEach(d => d.dispose());
            if (entry.resizeObserver) entry.resizeObserver.disconnect();
            entry.term?.dispose?.();
            entry.el?.remove?.();
        }
        this._removeFilesInstance(sessionId);
        this._removeSubTermInstance?.(sessionId);
        delete this.terminals[sessionId];
        delete this._inputboxDrafts[sessionId];
        delete this._inputboxOpenStates[sessionId];
        if (this._pasteDirsBySession) this._pasteDirsBySession.delete(sessionId);
        // Real session end: the instability history dies with it (WS
        // reconnects do NOT come through here — only teardown does).
        if (this._p2pProbeTimers) {
            clearTimeout(this._p2pProbeTimers[sessionId]);
            delete this._p2pProbeTimers[sessionId];
        }
        clearTimeout(entry._p2pUnstableToastReset);
        if (this._p2p) this._p2p.disposePolicy(sessionId);
    }

    initTerminal() {
        if (this._globalListenersSet) return;
        this._globalListenersSet = true;
        this._logObserverDiagnostic('page_boot', null, null, {
            hidden: typeof document !== 'undefined' ? document.hidden === true : false,
        });

        // Make #terminal a positioning context for absolute-positioned per-session divs
        document.getElementById('terminal').style.position = 'relative';

        // Intercept browser shortcuts at window level (capture phase).
        // In desktop (Tauri) mode, F5/Ctrl+R must not refresh the page —
        // they should be forwarded to the terminal instead.
        window.addEventListener('keydown', (e) => {
            // Desktop mode: block browser refresh (F5, Ctrl+R)
            if (this._hasTauriHost) {
                if (e.key === 'F5' || (e.ctrlKey && e.key === 'r')) {
                    e.preventDefault();
                    e.stopPropagation();
                    if (this.connected) {
                        const seq = e.key === 'F5' ? '\x1b[15~' : '\x12';
                        this._sendInput(this.currentSessionId, seq);
                    }
                    return;
                }
            }
            if (!this.connected) return;
            if (e.ctrlKey && e.key === 'w') {
                e.preventDefault();
                e.stopPropagation();
                this._sendInput(this.currentSessionId, '\x17');
            }
            // Ctrl+Shift+F: refit terminal
            if (e.ctrlKey && e.shiftKey && e.key === 'F') {
                e.preventDefault();
                e.stopPropagation();
                this.refitTerminal();
            }
        }, true);

        // Warn before leaving while connected — BROWSERS ONLY. Native shells
        // must never arm this: the shell owns leave/exit semantics (Android's
        // back handling + exit confirm, the desktop window close), and the
        // WebView's beforeunload dialog stacked on top shows a system
        // "Leave this site?" box on every back-gesture history pop (Android
        // predictive back; the shell then reloads the page after "Leave",
        // re-arming the dialog — reported as repeated prompts). WKWebView
        // never implements the dialog, so iOS was never affected.
        const inNativeShell = () => !!(this._shellInfo
            && (this._shellInfo.mobile_shell === true
                || this._shellInfo.desktop_shell === true));
        window.addEventListener('beforeunload', (e) => {
            const osanWorking = !!this._agentState && this._agentRunningCount() > 0;
            if ((this.connected || osanWorking) && !inNativeShell()) {
                e.preventDefault();
                e.returnValue = '';
            }
        });

        // Handle resize after the Normal View viewport settles. Native window
        // chrome does not deliver a DOM pointerup.
        let resizeTimeout;
        const doRefit = () => {
            this._requestTerminalFit(this.currentSessionId, 'window-resize');
            if (this.isMobile) this.adjustMobileFont();
        };
        window.addEventListener('resize', () => {
            if (!this._splitView) this._normalWindowResizePending = true;
            clearTimeout(resizeTimeout);
            resizeTimeout = setTimeout(() => {
                this._normalWindowResizePending = false;
                doRefit();
            }, 200);
        });
        // Mobile browsers can drop both the visible canvas backing AND the
        // CanvasAddon's offscreen texture atlas while the tab is backgrounded.
        // term.refresh alone marks rows dirty but the redraw blits cached
        // glyphs from a (possibly zeroed) atlas → still blank. Nuke the
        // CanvasAddon entirely and reload it: that recreates the canvas
        // element AND a fresh atlas, then mark every row dirty for redraw.
        const repaintVisible = () => {
            requestAnimationFrame(() => this._repaintVisibleTerminals('visibility-return'));
        };
        // Moving a fullscreen Space between displays can leave the viewport
        // exactly the same size. Wait one frame for the new screen's backing
        // surface before repainting every visible terminal in this window.
        let screenTransitionFrame;
        window.addEventListener('omt:mac-screen-transition', () => {
            cancelAnimationFrame(screenTransitionFrame);
            screenTransitionFrame = requestAnimationFrame(() => {
                this._repaintVisibleTerminals('mac-screen-transition');
            });
        });
        // Returning from an external app (link opened in the browser) can
        // desynchronize the selection state: the WebView pause/resume plus
        // the return refit can tear the fixed-position handles/menu down
        // (viewport scroll fires the clear-keeping dismiss) while xterm's
        // selection survives — or leave a stray NATIVE selection with no
        // xterm selection behind it. Reconcile both directions.
        const reconcileSelectionUi = () => {
            // Overlay-mode (omtn-android) concern only: the desktop menu is
            // pointer-anchored and its dismissals keep the selection by
            // design — restoring handles there would be a new invention.
            const browser = window.__omtTerminalBrowser;
            const ua = (typeof navigator !== 'undefined' && navigator.userAgent) || '';
            const overlay = !!(this._shellInfo
                && this._shellInfo.mobile_shell === true
                && (this._shellInfo.platform === 'android' || this._shellInfo.platform === 'ios')
                && browser && typeof browser.shouldEnableLongPressSelection === 'function'
                && browser.shouldEnableLongPressSelection({ userAgent: ua, shellInfo: this._shellInfo }));
            if (!overlay) return;
            const entry = this.currentSessionId && this.terminals[this.currentSessionId];
            if (!entry || !entry.term) return;
            const hasSel = typeof entry.term.hasSelection === 'function' && entry.term.hasSelection();
            if (hasSel) {
                // The scroll-dismiss path (forget) drops the range while
                // keeping the xterm selection — rebuild it from the live
                // selection so the UI can come back.
                if (!entry._selectionRange) {
                    try {
                        const pos = typeof entry.term.getSelectionPosition === 'function'
                            ? entry.term.getSelectionPosition() : null;
                        entry._selectionRange = pos && pos.start && pos.end
                            ? { start: { col: pos.start.x, row: pos.start.y }, end: { col: pos.end.x, row: pos.end.y } }
                            : null;
                    } catch {}
                }
                if (entry._selectionRange) {
                    this._updateSelectionHandles(entry);
                    if (!document.getElementById('terminalSelectionMenu')) {
                        this._showTerminalSelectionOverlay(entry, { x: 0, y: 0 });
                    }
                    return;
                }
            }
            this._sweepNativeTerminalSelection();
            if (document.querySelector('.term-sel-handle')
                || document.getElementById('terminalSelectionMenu')) {
                this._hideTerminalSelectionOverlay({ clear: false });
            }
        };
        // Lock/unlock resume (gitea #10, iPad unlock): the fixed 100/120ms
        // timers refit INTO whatever layout the unlock left behind — a stale
        // keyboard padding or app clamp minted from suspension garbage gets
        // measured as fact and repainted. On the iOS shell run the IME
        // bridge's foreground resync first (drops stale clamp/confirmations,
        // re-samples geometry across frames, re-synthesizes insets without
        // waiting for a vv resize), then refit/repaint/selection on settled
        // layout. Non-iOS (or bridge absent) is a passthrough.
        const resumeAfterLayoutSettles = () => {
            const runResumeTimers = () => {
                // The resume timers can straddle the NEXT suspension (gitea
                // #10 review P2): a refit/repaint that fires after the page
                // went hidden again (or after a newer resync superseded this
                // one) acts on superseded layout. Capture the resync epoch
                // at run time and re-check it (and visibility) per callback.
                const epoch = this._iosImeEpoch || 0;
                const stillLive = () => (this._iosImeEpoch || 0) === epoch && !document.hidden;
                const guarded = (fn) => () => { if (stillLive()) fn(); };
                setTimeout(guarded(doRefit), 100);
                setTimeout(guarded(repaintVisible), 120);
                setTimeout(guarded(reconcileSelectionUi), 160);
            };
            if (typeof this._iosForegroundResync === 'function') {
                this._iosForegroundResync('resume', runResumeTimers);
            } else {
                runResumeTimers();
            }
        };
        document.addEventListener('visibilitychange', () => {
            this._logObserverDiagnostic('visibility_change', this.currentSessionId, this._entryForSession(), {
                hidden: document.hidden === true,
            });
            if (!document.hidden) {
                resumeAfterLayoutSettles();
            }
        });
        // iOS Safari bfcache restore — visibilitychange does not always fire.
        window.addEventListener('pageshow', (e) => {
            this._logObserverDiagnostic('page_show', this.currentSessionId, this._entryForSession(), {
                persisted: e.persisted === true,
            });
            if (e.persisted) {
                resumeAfterLayoutSettles();
            }
        });
        if (screen.orientation) {
            screen.orientation.addEventListener('change', () => setTimeout(doRefit, 300));
        }
    }

    connectTerminal(sessionId, options) {
        this._pendingWindowSession = null;
        this._pendingNormalSessionKey = null;
        if (this._splitView) {
            this._splitConnectSelection(sessionId);
            return;
        }
        const attach = options?.attach !== false;
        // A human landing on the session is the "re-attach" that lifts the
        // parking flags — the paywall auto-detach parking (see
        // _detachOtherLiveStreams) and the manual-detach parking (see
        // detachSession / _disconnectWS). Until then the session must NOT
        // be reconnected by any automatic path (reconnect scheduler,
        // recovery swap, device-reconnected reattach, frozen-view resume).
        const parkedEntry = this.terminals[sessionId];
        if (parkedEntry) {
            parkedEntry.paywallDetached = false;
            parkedEntry.userDetached = false;
            // The "later"/pre-check parking too (codex review round-2): a
            // HUMAN click is an explicit re-entry into the quota choice —
            // the connect pre-check re-offers the paywall modal (continue
            // free = detach others) instead of silently blocking. Only the
            // automatic re-entry paths must honor the parked flag.
            parkedEntry.quotaBlocked = false;
            // A stale in-flight attempt flag (parked mid-reconnect) must
            // not resurrect attempt UI around the fresh attach (codex
            // review round-3).
            if (parkedEntry.reconnectAttemptActive) {
                this._finishReconnectAttempt(sessionId, parkedEntry);
            }
        }
        // Clicking a session marks completed output as read across devices,
        // including the already-connected early-return path below.
        void this._acknowledgeSessionActivity?.(sessionId);
        const recentChanged = this._noteRecentSessionUse?.(sessionId);
        // Close the drawer on any tap — current or different session. Narrow
        // viewport only: wide shells (tablets / foldables) use a side-by-side
        // sidebar and keep it open unless the user collapses it (omtn#1 bug 2).
        if (this.isNarrowViewport() && !this.sidebarCollapsed) {
            this.toggleSidebar();
        }
        // A copy overlay from the previous session must not outlive the switch.
        this._hideTerminalSelectionOverlay?.();
        // If already connected to this session, just ensure visibility.
        // Dead rows are exempt (feature train 2026-10): an exited row's
        // leftover live-attach WS can still be OPEN here (the exit flow
        // does not close it), and the early return would strand the user
        // on the stale view — falling through reaches the dead-session
        // branch and its frozen last-page load, which closes the WS as
        // part of its fresh handshake.
        const existingEntry = this.terminals[sessionId];
        const listedNow = this.sessions?.find?.((s) => s && s.id === sessionId);
        const rowIsDead = !!listedNow
            && ['exited', 'lost', 'error'].includes(listedNow.status);
        const needsAcpUpgrade = !!existingEntry && !existingEntry.isAcp
            && !!this._sessionNeedsAcpView?.(sessionId)
            && !!window.__omtAcpView?.AcpSessionView;
        if (this.currentSessionId === sessionId && existingEntry && !rowIsDead && !needsAcpUpgrade
            && existingEntry.ws && existingEntry.ws.readyState === WebSocket.OPEN) {
            if (recentChanged && this._recentSessionSortEnabled()) this.renderSessionList();
            this._updateInputboxVisibility();
            this._updateSoftKeyboardVisibility?.();
            if (existingEntry.sessionLoading?.active) this._showSessionLoading(sessionId);
            return;
        }

        const previousSessionId = this.currentSessionId;
        const isNewSession = previousSessionId !== sessionId;
        this._logObserverDiagnostic('connect_terminal', sessionId, existingEntry || null, {
            previousSessionId: previousSessionId || null,
            isNewSession,
            hadExistingEntry: !!existingEntry,
            existingWsReadyState: existingEntry?.ws?.readyState ?? null,
        });
        // Don't disconnect previous session's WS — keep it alive for instant switching
        if (isNewSession) {
            // 软键盘 hold(长按 repeat)必须随 session 切换终止:泄漏的
            // repeat 按"当下"的 currentSessionId 发键,切回等确认的 TUI
            // 时第一个 \r 就会自动确认它(2026-09-02 session 切换幻影回车)。
            this.cancelKeyboardHolds?.();
            this._deactivateFilesInstance();
            // Unsent inputbox text belongs to the session it was typed in.
            this._saveInputboxDraft(previousSessionId);
            // So does its open/closed state — restoring it per session keeps
            // a session whose inputbox is closed from being resized just
            // because the previous session left it open.
            this._saveInputboxState(previousSessionId);
            // A collapsed reconnect popup belongs to the PREVIOUS session;
            // carrying it over would suppress this session's loading popup
            // and expand stale state over it. Same for its countdown line —
            // the shared overlay DOM would otherwise show the old session's
            // frozen "Retrying in Xs" under this session's loading popup
            // (the loading path writes DOM directly, bypassing
            // _showOverlayState's reset).
            this._reconnectOverlayCollapsed = null;
            this._hideReconnectCapsule?.();
            this._stopReconnectCountdownTicker?.();
        }

        // Auto-unfreeze when switching sessions
        if (isNewSession && this._frozen) {
            const prevEntry = previousSessionId && this.terminals?.[previousSessionId];
            if (prevEntry?.isAcp && this._frozenBuffer?.length > 0) {
                for (const chunk of this._frozenBuffer) {
                    prevEntry.acpView?.handleRawOutput?.(chunk);
                }
            }
            this._frozen = false;
            this._frozenBuffer = [];
            prevEntry?.acpView?._syncActionButton?.();
            this._updateFreezeUI();
            this._syncAllInputModes?.();
        }

        this.currentSessionId = sessionId;
        this._rememberNormalSession?.(sessionId);
        if (this._splitNormalView?.visible) {
            this._splitNormalView.activeSessionId = sessionId;
            this._splitSaveMobileWorkspace();
        }
        this._emitCdpEvent('session_selected', { id: sessionId });
        this._autoScrollToBottom = true;
        this._updateAutoScrollIndicator();
        this.renderSessionList();
        if (isNewSession) {
            this._restoreInputboxDraft(sessionId);
            this._restoreInputboxState(sessionId);
        }

        // Re-show the E2E failure overlay if this session was rejected while
        // in the background. Stashed fields on terminals[sid] drive the overlay.
        const rejectedEntry = this.terminals[sessionId];
        if (rejectedEntry && rejectedEntry.e2eStatus === 'rejected') {
            this._showE2eFailureOverlay(sessionId);
        }
        // The relay-blocked banner tracks the current session — refresh it
        // on every switch so it never shows stale state (optional call:
        // extracted-method test stubs carry no p2p banner state).
        this._updateP2pRelayBlockedBanner?.();
        this._updateAcpInstallStatusBar?.();
        // frozenBadge reflects the CURRENT entry's cached-page state too —
        // refresh on every switch (optional for the same stub reason).
        this._updateFreezeUI?.();

        // Show terminal container, hide placeholder
        const terminalEl = document.getElementById('terminal');
        const placeholder = document.getElementById('terminalPlaceholder');
        terminalEl.style.display = 'block';
        placeholder.style.display = 'none';

        // Hide all OTHER session terminals
        Object.entries(this.terminals).forEach(([sid, e]) => {
            if (sid !== sessionId) e.el.style.display = 'none';
        });

        // Get or create terminal for this session (created visible for correct xterm sizing)
        let entry;
        try {
            entry = this._getOrCreateTerminal(sessionId);
        } catch (error) {
            this._showTerminalStartFailure(sessionId, error);
            return;
        }
        if (entry?.isPage) {
            entry.el.style.display = 'flex';
            this.term = entry.term;
            this.fitAddon = entry.fitAddon;
            if (this._subTermPanelOpen) this._hideSubTermPanelForSessionSwitch?.();
            if (this._filesPanelOpen) this._closeFilesPanel?.();
            this._resetSessionLoading?.(sessionId);
            this.switchView?.('terminal');
            const session = this.sessions?.find(s => s && s.id === sessionId);
            this.setSessionLabel?.(session ? (session.name || session.url || sessionId) : sessionId);
            this.setConnected?.(true);
            this._updateInputboxVisibility?.();
            this._updateFreezeUI?.();
            this._updateSoftKeyboardVisibility?.();
            this._syncMobileLandscapeHeader?.();
            this._schedulePageBoundsSync?.();
            this.renderSessionList?.();
            return;
        }
        if (this._pageNativeOpen && this._pageNativeOpen.size > 0) {
            this._schedulePageBoundsSync?.();
        }
        this._updateInputboxVisibility();
        this._updateFreezeUI?.();
        this._syncMobileLandscapeHeader?.();
        if (attach && !this.sessions?.some(s => s.id === sessionId && s._cachedAt) && this._shouldShowSessionLoading(sessionId, entry)) {
            const step = entry.ws && entry.ws.readyState === WebSocket.OPEN
                ? this._terminalT('overlay_step_restore_terminal')
                : this._terminalT('overlay_step_open_terminal');
            this._beginSessionLoading(sessionId, step);
        } else {
            this._resetSessionLoading(sessionId);
        }
        const { term, fitAddon, el } = entry;
        el.style.display = 'block';
        this.term = term;
        this.fitAddon = fitAddon;
        this._updateSoftKeyboardVisibility?.();

        const files = this._getFilesInstance(sessionId);
        const targetView = files?.activeView || 'terminal';
        if (isNewSession && !files) {
            this.fileManagerPath = '/';
            this.fileManagerEditing = null;
            this._fileViewMode = 'view';
            this._fileRawContent = null;
            this._currentFileItems = {};
        }
        if (this._subTermPanelOpen) {
            if (this._subTermPanelSessions?.has(sessionId) && this._isAcpSession?.(sessionId)) {
                this.openSubTermPanel?.({ sessionId, focus: false });
            } else {
                this._hideSubTermPanelForSessionSwitch?.();
            }
        } else if (this._subTermPanelSessions?.has(sessionId) && this._isAcpSession?.(sessionId)) {
            this.openSubTermPanel?.({ sessionId, focus: false });
        }
        if (this._filesPanelOpen) {
            // The panel is per-session visible state (like the terminal
            // area): it only follows the switch when the TARGET session has
            // its flag (set by openFilesPanel). Otherwise it hides, keeping
            // the OLD session's flag so switching back re-shows it.
            if (this._filesPanelSessions?.has(sessionId)) {
                // Mount the new session's instance (the entry exists —
                // _getOrCreateTerminal ran above) BEFORE switchView('terminal')
                // so the mirror sync in activation writes the NEW instance,
                // and so switchView's terminal branch (which syncs again)
                // does not capture the old one. The panel mode never uses
                // activeView='files' — the terminal stays the main view
                // underneath.
                const panelFiles = this._activateFilesInstance(sessionId);
                this._updateFilesPanelTitle();
                if (panelFiles) {
                    // Seed the newly mounted instance only once file traffic
                    // can actually flow; while the transport is still
                    // connecting the data-plane-ready hook
                    // (_promoteObserverResumeReady) fires the seed instead —
                    // otherwise the request is dropped and the panel shows a
                    // stuck Loading state.
                    if (this.ws && this.ws.readyState === WebSocket.OPEN) {
                        this._seedFilesInstanceCwd(panelFiles);
                    } else {
                        panelFiles.needsRefresh = true;
                    }
                }
                this.switchView('terminal');
                el.style.display = 'block';
            } else {
                this._hideFilesPanelForSessionSwitch();
                this.switchView('terminal');
                el.style.display = 'block';
            }
        } else if (this._filesPanelSessions?.has(sessionId) && this._filesPanelAvailable()) {
            // Switching BACK to a session whose panel was hidden by an
            // intermediate switch: re-show it (openFilesPanel re-mounts this
            // session's instance; a false return — transport not ready —
            // just falls through to the plain terminal view). A session the
            // user explicitly closed has no flag and lands below.
            this.openFilesPanel();
            this.switchView('terminal');
            el.style.display = 'block';
        } else if (targetView === 'files') {
            this.switchView('files');
            el.style.display = 'none';
        } else {
            this.switchView('terminal');
            el.style.display = 'block';
        }

        // Force synchronous reflow then fit
        void el.offsetHeight;
        this._requestTerminalFit(sessionId, 'session-visible');

        this._syncMobileLandscapeHeader?.();

        // Update session label
        const session = this.sessions.find(s => s.id === sessionId);
        const label = session
            ? (typeof this._sessionDisplayName === 'function'
                ? this._sessionDisplayName(session)
                : (session.name || session.cmd || sessionId.substring(0, 8)))
            : sessionId.substring(0, 8);
        this.setSessionLabel(label);

        if (session?._cachedAt && !entry.ws) {
            this.setConnected(false);
            this._openSessionWS(sessionId);
            this.renderSessionList();
            return;
        }
        this._persistDeadSessionState(entry, session);
        if (this._showDeadSessionOverlay(sessionId, entry, session)) {
            // Order matters: the false-arm happens first, the dead overlay's
            // non-collapsible clear runs last — a dead session must never
            // keep a "Reconnecting" pulse.
            this.setConnected(false);
            this._clearConnDotReconnecting?.();
            // Last-page frozen view (feature train 2026-10): a dead session
            // on an ONLINE device can still load the device-side cached
            // final page over the normal attach pipeline (legacy snapshot —
            // V2 died with the PTY by design). Async and self-contained: on
            // any miss it re-shows the dead overlay with a reason.
            void this._tryFrozenLastPage(sessionId, entry, session);
            return;
        }

        // If this session already has an active WS, skip connection — just refit and focus
        if (entry.ws && entry.ws.readyState === WebSocket.OPEN) {
            this.setConnected(entry.wsConfirmed);
            if (entry.sessionLoading?.active) {
                this._syncSessionLoadingVisibility(sessionId, entry);
            } else if (entry.wsConfirmed) {
                this._hideOverlay();
            }
            // Deferred SIGWINCH: background session was loaded but couldn't
            // measure dimensions. Now that it's visible, flush the scheduler
            // synchronously to get accurate post-fit geometry. The scheduler
            // will send a real resize only if the measured geometry changed.
            if (entry.needsResizeOnShow) {
                entry.needsResizeOnShow = false;
                entry.scheduler?.flush({ forceResize: false, allowPtySteal: true });
            } else {
                this._requestTerminalFit(sessionId, 'session-reuse');
            }
            this._syncSessionLoadingVisibility(sessionId, entry);
            this._focusTerminalAfterConnect(term);
            this.renderSessionList();
            return;
        }

        if (!attach) {
            this.setConnected(false);
            this._showOverlay(this.t('split_normal_preview'), false);
            return;
        }
        // Human-initiated attach: this surface's geometry may be asserted onto
        // the shared PTY (last-human-action-wins). Set only right before
        // opening the WS — the early-return branches above (re-clicking the
        // current or an already-connected session) must NOT arm the flag,
        // otherwise a later automatic reconnect would consume a stale one and
        // steal the PTY. Consumed (and cleared) by the first attach refresh.
        entry.humanAttachPending = true;
        this._openSessionWS(sessionId);
    }

    _formatSessionLoadingTimestamp(date = new Date()) {
        const pad = (value, width = 2) => String(value).padStart(width, '0');
        return `${pad(date.getHours())}:${pad(date.getMinutes())}:${pad(date.getSeconds())}.${pad(date.getMilliseconds(), 3)}`;
    }

    _ensureSessionLoadingState(entry) {
        if (!entry.sessionLoading) {
            entry.sessionLoading = {
                active: true,
                lastMessage: null,
                lines: [],
            };
        }
        entry.sessionLoading.active = true;
        if (!Array.isArray(entry.sessionLoading.lines)) entry.sessionLoading.lines = [];
        if (typeof entry.sessionLoading.lastMessage !== 'string') entry.sessionLoading.lastMessage = null;
        return entry.sessionLoading;
    }

    _renderSessionLoadingLog(sessionId) {
        const overlay = this._splitView
            ? this._splitPane?.(sessionId)?.reconnectOverlay
            : this.currentSessionId === sessionId && document.getElementById('disconnectedOverlay');
        if (!overlay || (overlay.dataset.mode !== 'loading' && overlay.dataset.mode !== 'loading-timeout')) return;
        const log = overlay.querySelector('.overlay-log');
        if (!log) return;
        const lines = this.terminals?.[sessionId]?.sessionLoading?.lines || [];
        const esc = this.escHtml
            ? (text) => this.escHtml(text)
            : (text) => String(text)
                .replace(/&/g, '&amp;')
                .replace(/</g, '&lt;')
                .replace(/>/g, '&gt;')
                .replace(/"/g, '&quot;')
                .replace(/'/g, '&#39;');
        log.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(lines.map((line) => `<div class="overlay-log-line">${esc(line)}</div>`).join(''));
        if (typeof log.scrollTo === 'function') {
            log.scrollTo({ top: log.scrollHeight });
        } else {
            log.scrollTop = log.scrollHeight;
        }
    }

    _appendSessionLoadingStep(sessionId, message) {
        if (!message) return;
        const entry = this.terminals?.[sessionId];
        if (!entry) return;
        const state = this._ensureSessionLoadingState(entry);
        if (state.lastMessage === message) {
            this._renderSessionLoadingLog(sessionId);
            return;
        }
        state.lastMessage = message;
        state.lines.push(`${this._formatSessionLoadingTimestamp()}  ${message}`);
        if (state.lines.length > 8) {
            state.lines = state.lines.slice(-8);
        }
        this._renderSessionLoadingLog(sessionId);
    }

    _beginSessionLoading(sessionId, message = null, { suppressTimeout = false } = {}) {
        const entry = this.terminals?.[sessionId];
        if (!entry) return;
        if (!entry.sessionLoading || entry.sessionLoading.active !== true) {
            entry.sessionLoading = {
                active: true,
                lastMessage: null,
                lines: [],
                timedOut: false,
                timeoutTimer: null,
            };
        }
        entry.sessionLoading.timedOut = false;
        if (entry.sessionLoading.timeoutTimer) {
            clearTimeout(entry.sessionLoading.timeoutTimer);
            entry.sessionLoading.timeoutTimer = null;
        }
        if (!suppressTimeout) {
            // New connect budget: retire wait tokens of the previous attach
            // generation (issue #3 / archive#31 lifecycle discipline).
            this._resetUserWaitGeneration(entry);
            this._armSessionLoadingTimeout(sessionId);
        }
        if (message) this._appendSessionLoadingStep(sessionId, message);
        this._showSessionLoading(sessionId);
    }

    _isCurrentReconnectAttempt(entry, attemptId) {
        return !!entry && attemptId != null && entry.reconnectAttemptId === attemptId;
    }

    _shouldIgnoreReconnectOwnedEvent(entry, attemptId) {
        if (!entry || attemptId == null) return false;
        if (entry.reconnectAttemptActive !== true) return false;
        return !this._isCurrentReconnectAttempt(entry, attemptId);
    }

    _clearReconnectAttemptTimers(entry) {
        if (!entry) return;
        if (entry.reconnectAttemptTimeoutTimer) {
            clearTimeout(entry.reconnectAttemptTimeoutTimer);
        }
        if (entry.reconnectOverlayDelayTimer) {
            clearTimeout(entry.reconnectOverlayDelayTimer);
        }
        // The offline-overlay grace timer belongs to the same lifecycle: a
        // reconnect attempt that aborts/finishes must not leave a pending
        // offline popup armed behind it.
        if (entry.offlineOverlayDelayTimer) {
            clearTimeout(entry.offlineOverlayDelayTimer);
        }
        entry.reconnectAttemptTimeoutTimer = null;
        entry.reconnectOverlayDelayTimer = null;
        entry.offlineOverlayDelayTimer = null;
    }

    _armReconnectAttemptTimeout(sessionId, entry, attemptId, remainingMs = null) {
        if (!entry) return;
        if (entry.reconnectAttemptTimeoutTimer) {
            clearTimeout(entry.reconnectAttemptTimeoutTimer);
        }
        const defaultMs = (entry.deviceViewerTarget?.derp || entry.deviceViewerTarget?.network)
            ? Math.max(this._reconnectAttemptTimeoutMs, 32000)
            : this._reconnectAttemptTimeoutMs;
        const ms = remainingMs ?? defaultMs;
        // Deadline for _pauseUserWaitBudgets: user-wait suspension computes
        // the unspent remainder from it instead of restarting the budget.
        entry.reconnectAttemptDeadline = this._budgetNow() + ms;
        entry.reconnectAttemptTimeoutTimer = setTimeout(() => {
            entry.reconnectAttemptTimeoutTimer = null;
            if (!this._isCurrentReconnectAttempt(entry, attemptId)) return;
            if (entry.sessionLoading) entry.sessionLoading.timedOut = true;
            this._appendSessionLoadingStep(sessionId, this._terminalT('overlay_connect_timeout'));
            this._abortReconnectAttempt(sessionId, entry, attemptId);
        }, ms);
    }

    _showSessionLoadingForReconnectAttempt(sessionId, entry, attemptId) {
        if (!entry) return;
        if (entry.reconnectOverlayDelayTimer) {
            clearTimeout(entry.reconnectOverlayDelayTimer);
        }
        entry.reconnectOverlayDelayTimer = setTimeout(() => {
            entry.reconnectOverlayDelayTimer = null;
            const isCurrentAttempt = typeof this._isCurrentReconnectAttempt === 'function'
                ? this._isCurrentReconnectAttempt(entry, attemptId)
                : (entry?.reconnectAttemptActive === true && (attemptId == null || entry.reconnectAttemptId === attemptId));
            if (!isCurrentAttempt) return;
            entry.reconnectOverlayGraceElapsed = true;
            if (typeof this._showSessionLoading === 'function') {
                this._showSessionLoading(sessionId);
                return;
            }
            if (this.currentSessionId !== sessionId) return;
            const overlay = document.getElementById('disconnectedOverlay');
            if (!overlay) return;
            overlay.style.display = 'flex';
            overlay.dataset.mode = entry?.sessionLoading?.timedOut ? 'loading-timeout' : 'loading';
            this._setOverlayCopy(this._overlayCopyState(entry?.sessionLoading?.timedOut ? 'overlay_connect_timeout' : 'overlay_connecting'));
            this._renderSessionLoadingLog?.(sessionId);
        }, this._readTerminalAdvancedSettings
            ? this._readTerminalAdvancedSettings().reconnectOverlayGraceMs
            : this._reconnectOverlayGraceMs);
    }

    // Weak "reconnecting" hint on the nav-bar indicator: armed ~400ms after a
    // disconnect signal (sub-400ms hiccups stay invisible), cleared on any
    // recovery. Together with the 2000ms overlay grace this forms the tier
    // ladder: 400ms dot pulse → 2s popup → attempt≥2 strong prompt.
    _armConnDotReconnecting(delayMs = 400) {
        this._clearConnDotReconnecting();
        this._connDotReconnectTimer = setTimeout(() => {
            this._connDotReconnectTimer = null;
            const dot = document.getElementById('connDot');
            if (!dot) return;
            dot.classList.add('reconnecting');
            dot.title = this._terminalT('reconnecting');
        }, delayMs);
    }

    _clearConnDotReconnecting() {
        if (this._connDotReconnectTimer) {
            clearTimeout(this._connDotReconnectTimer);
            this._connDotReconnectTimer = null;
        }
        const dot = document.getElementById('connDot');
        if (!dot) return;
        dot.classList.remove('reconnecting');
        if (dot.title === this._terminalT('reconnecting')) {
            dot.title = this._terminalT(this.connected ? 'connected' : 'disconnected');
        }
    }

    _hideReconnectCapsule() {
        const capsule = document.getElementById('reconnectCapsule');
        if (capsule) capsule.style.display = 'none';
        const area = document.getElementById('terminalArea');
        if (area) area.classList.remove('reconnect-capsule-visible');
    }

    // Reconnect backoff countdown: _scheduleReconnect stamps the next retry
    // deadline on the entry. The overlay and capsule share a ticker, owned
    // by their split pane or by the single-session view.
    _stopReconnectCountdownTicker(sessionId = null) {
        const pane = sessionId && this._splitPane?.(sessionId);
        const owner = pane || this;
        if (owner._reconnectCountdownTicker) {
            clearInterval(owner._reconnectCountdownTicker);
            owner._reconnectCountdownTicker = null;
        }
        this._hideReconnectCountdown(pane);
    }

    _hideReconnectCountdown(pane = null) {
        const line = pane ? pane.reconnectOverlay?.querySelector('.overlay-countdown')
            : document.getElementById('overlayRetryCountdown');
        if (line) {
            line.style.display = 'none';
            line.textContent = '';
        }
        const capsule = pane ? pane.reconnectCapsule : document.getElementById('reconnectCapsule');
        const capsuleCountdown = capsule?.querySelector('.reconnect-capsule-countdown');
        if (capsuleCountdown) {
            capsuleCountdown.style.display = 'none';
            capsuleCountdown.textContent = '';
        }
    }

    _resolveAcpFilePath(sessionId, path) {
        const cwd = this.terminals?.[sessionId]?.acpView?.cwd
            || this.sessions?.find(s => s.id === sessionId)?.cwd;
        return cwd ? (window.__omtTerminalPathLinks?.resolveFilesPath?.(path, cwd) || path) : path;
    }

    _openAcpFileLink(sessionId, path, line = null, endLine = null) {
        if (!path) return;
        path = this._resolveAcpFilePath(sessionId, path);
        const pathLinks = window.__omtTerminalPathLinks;
        if (pathLinks && typeof pathLinks.navigateTerminalPath === 'function') {
            pathLinks.navigateTerminalPath(this, path, sessionId, { line, endLine });
            return;
        }
        if (typeof this.switchView === 'function') {
            this.switchView('files');
            const state = this._fileState?.();
            if (state) state._openedFromSession = true;
            if (typeof this.fileOpen === 'function') this.fileOpen(path, false, { line, endLine });
        }
    }

    _parseAcpSelectedFilePath(rawText) {
        let trimmed = String(rawText || '').trim().replace(/^["'`(<[]+|["'`>),.;\]]+$/g, '');
        if (!trimmed) return null;
        if (trimmed.startsWith('@') && trimmed.length >= 3) {
            const rest = trimmed.slice(1);
            if (/^(?:~\/|\/|\.\.?\/|[A-Za-z]:[\\/])/.test(rest) || (/[\\/]/.test(rest) && /\p{L}/u.test(rest))) {
                trimmed = rest;
            }
        }
        if (/^(?:file:\/\/|sandbox:)/i.test(trimmed)) {
            const parsed = window.__omtAcpView?.parseSafeFileUrl?.(trimmed);
            if (parsed) return { path: parsed.path, line: parsed.line, endLine: parsed.endLine };
            let withoutScheme = trimmed.replace(/^file:\/\//i, '');
            if (/^sandbox:/i.test(trimmed)) {
                withoutScheme = trimmed.slice('sandbox:'.length);
                if (withoutScheme.startsWith('///')) withoutScheme = withoutScheme.slice(2);
                else if (/^\/\/localhost\//i.test(withoutScheme)) withoutScheme = withoutScheme.slice('//localhost'.length);
                else if (withoutScheme.startsWith('//')) return null;
                if (!withoutScheme.startsWith('/')) return null;
            }
            const hashIdx = withoutScheme.indexOf('#');
            const rawPath = hashIdx >= 0 ? withoutScheme.slice(0, hashIdx) : withoutScheme;
            const hash = hashIdx >= 0 ? withoutScheme.slice(hashIdx + 1) : '';
            let path = rawPath;
            try { path = decodeURIComponent(rawPath); } catch (_) {}
            if (/^\/[A-Za-z]:/.test(path)) path = path.slice(1);
            let line = null;
            let endLine = null;
            const m = hash.match(/^L(\d+)(?:-L?(\d+))?$/i);
            if (m) {
                line = parseInt(m[1], 10);
                endLine = m[2] ? parseInt(m[2], 10) : null;
            }
            return path ? { path, line, endLine } : null;
        }
        // Strip optional `:line` or `:line-end` / `#Lline-Lend` suffix before path check
        let pathPart = trimmed;
        let line = null;
        let endLine = null;
        const hashM = pathPart.match(/#L(\d+)(?:-L?(\d+))?$/i);
        if (hashM) {
            line = parseInt(hashM[1], 10);
            endLine = hashM[2] ? parseInt(hashM[2], 10) : null;
            pathPart = pathPart.slice(0, hashM.index);
        } else {
            const colonM = pathPart.match(/:(\d+)(?::\d+)?(?:-(\d+))?$/);
            if (colonM) {
                line = parseInt(colonM[1], 10);
                endLine = colonM[2] ? parseInt(colonM[2], 10) : null;
                pathPart = pathPart.slice(0, colonM.index);
            }
        }
        const pathLinksModule = window.__omtTerminalPathLinks;
        const candidate = pathLinksModule?.pathLikeSelectionText
            ? pathLinksModule.pathLikeSelectionText(pathPart)
            : (/^(\/|~\/|\.\.?\/|[A-Za-z]:[\\/])[^\s]+$/.test(pathPart) ? pathPart : null);
        if (!candidate) return null;
        return { path: candidate, line, endLine };
    }

    _listAcpDirectoryFiles(sessionId, dirPath) {
        if (!sessionId || typeof this._fileSend !== 'function') {
            return Promise.resolve({ cwd: dirPath || '', entries: [], error: 'unavailable' });
        }
        const conn = this._fileSurfaceWs?.(sessionId);
        if (!conn || conn.readyState !== WebSocket.OPEN) {
            return Promise.resolve({ cwd: dirPath || '', entries: [], error: 'offline' });
        }
        return new Promise((resolve) => {
            const timer = setTimeout(() => {
                resolve({ cwd: dirPath || '', entries: [], error: 'timeout' });
            }, 3000);
            const sent = this._fileSend({
                type: 'file_list',
                session_id: sessionId,
                cwd: String(dirPath || ''),
            }, (reply) => {
                clearTimeout(timer);
                if (!reply || reply.status !== 'ok') {
                    resolve({
                        cwd: reply?.cwd || dirPath || '',
                        entries: [],
                        error: String(reply?.message || reply?.error || 'failed'),
                    });
                    return;
                }
                let entries = [];
                try {
                    const parsed = typeof reply.data === 'string'
                        ? JSON.parse(reply.data)
                        : reply.data;
                    if (Array.isArray(parsed)) entries = parsed;
                } catch (_) {
                    entries = [];
                }
                resolve({ cwd: reply.cwd || dirPath || '', entries });
            }, conn);
            if (sent === false) {
                clearTimeout(timer);
                resolve({ cwd: dirPath || '', entries: [], error: 'send_failed' });
            }
        });
    }

    _probeAcpFilePathExists(sessionId, resolvedPath) {
        if (!sessionId || !resolvedPath || typeof this._fileSend !== 'function') {
            return Promise.resolve(null);
        }
        const conn = this._fileSurfaceWs?.(sessionId);
        if (!conn || conn.readyState !== WebSocket.OPEN) {
            return Promise.resolve(null);
        }
        return new Promise((resolve) => {
            const timer = setTimeout(() => resolve(false), 1500);
            const sent = this._fileSend({
                type: 'file_probe',
                session_id: sessionId,
                cwd: resolvedPath,
            }, (reply) => {
                clearTimeout(timer);
                if (!reply) {
                    resolve(false);
                    return;
                }
                if (reply.status === 'ok') {
                    resolve(true);
                    return;
                }
                const errMsg = String(reply.message || reply.error || '');
                // omtc file_probe rejects directories with "not a regular file";
                // accept real directories while excluding /dev special files.
                const isExistingDir = /not a regular file/i.test(errMsg) && !/^\/dev(\/|$)/.test(resolvedPath);
                resolve(isExistingDir);
            }, conn);
            if (sent === false) {
                clearTimeout(timer);
                resolve(false);
            }
        });
    }

    _parentDirOfAcpPath(path) {
        const s = String(path || '').trim();
        if (!s || s === '/' || s === '~' || s === '~/' || /^[A-Za-z]:[\\/]?$/.test(s)) return null;
        if (s.endsWith('/') || s.endsWith('\\')) return null;
        const winSep = /^[A-Za-z]:\\/.test(s) || (s.includes('\\') && !s.includes('/'));
        const sep = winSep ? '\\' : '/';
        const idx = Math.max(s.lastIndexOf('/'), s.lastIndexOf('\\'));
        if (idx < 0) return null;
        if (idx === 0) return '/';
        const dir = s.slice(0, idx);
        if (dir === '~') return '~/';
        if (/^[A-Za-z]:$/.test(dir)) return dir + sep;
        return dir + sep;
    }

    _previewAcpPath(path) {
        const s = String(path || '').trim();
        if (!s) return '';
        const clean = s.length > 1 && (s.endsWith('/') || s.endsWith('\\')) ? s.slice(0, -1) : s;
        const suffix = s.length > 1 && (s.endsWith('/') || s.endsWith('\\')) ? s.slice(-1) : '';
        const parts = clean.split(/[\\/]/).filter(Boolean);
        const tail = parts.length >= 2
            ? `${parts[parts.length - 2]}/${parts[parts.length - 1]}${suffix}`
            : `${clean}${suffix}`;
        const chars = Array.from(tail);
        if (chars.length > 24) return '…' + chars.slice(-22).join('');
        return parts.length > 2 ? '…/' + tail : tail;
    }

    _showAcpFilePathChooser(sessionId, targets) {
        this._hideTerminalSelectionLinkChooser?.();
        const overlay = document.createElement('div');
        overlay.className = 'modal-overlay terminal-link-chooser-overlay';
        overlay.setAttribute('data-terminal-link-chooser', '1');
        overlay.dataset.session = sessionId || '';

        const dialog = document.createElement('div');
        dialog.className = 'modal-content terminal-link-chooser';
        dialog.setAttribute('role', 'dialog');
        dialog.setAttribute('aria-modal', 'true');
        dialog.setAttribute('aria-labelledby', 'terminalPathChooserTitle');

        const title = document.createElement('h3');
        title.id = 'terminalPathChooserTitle';
        title.textContent = this._terminalT('choose_path_title');
        const hint = document.createElement('p');
        hint.className = 'terminal-link-chooser-hint';
        hint.textContent = this._terminalT('choose_path_hint');
        const list = document.createElement('div');
        list.className = 'terminal-link-chooser-list';
        const actions = document.createElement('div');
        actions.className = 'modal-actions';
        const cancel = document.createElement('button');
        cancel.type = 'button';
        cancel.className = 'modal-btn';
        cancel.textContent = this._terminalT('cancel');
        actions.appendChild(cancel);
        dialog.append(title, hint, list, actions);
        overlay.appendChild(dialog);

        const close = () => this._hideTerminalSelectionLinkChooser?.();
        targets.forEach((target) => {
            const button = document.createElement('button');
            button.type = 'button';
            button.className = 'terminal-link-choice';
            button.textContent = target.path;
            button.title = target.path;
            button.onclick = () => {
                close();
                this._openAcpFileLink(sessionId, target.path, target.line, target.endLine);
            };
            list.appendChild(button);
        });
        cancel.onclick = close;
        overlay.onclick = (event) => { if (event.target === overlay) close(); };
        const keydown = (event) => {
            if (event.key === 'Escape') {
                event.preventDefault();
                close();
            }
        };
        document.addEventListener('keydown', keydown, true);
        overlay._cleanup = () => document.removeEventListener('keydown', keydown, true);
        document.body.appendChild(overlay);
    }

    _showAcpSelectionMenu(sessionId, rawText, x, y, opts = {}) {
        const {
            desktop = true,
            selectionRect = null,
            expandedText = '',
            overlappingUrls = [],
            fileCandidates: optsFileCandidates = [],
            linkHref = '',
            linkFilePath = '',
            linkFileLine = null,
            linkFileEndLine = null,
            fromPoint = false,
        } = opts || {};
        const text = String(rawText || '').trim();
        if (!text) return;
        const terminalRuntime = window.__omtTerminalRuntime;
        const extractUrls = (src) => (terminalRuntime?.extractTerminalHttpUrls
            ? terminalRuntime.extractTerminalHttpUrls(src)
            : (String(src || '').match(/https?:\/\/[^\s<>()[\]"']+/gi) || []));
        const rawUrls = [
            ...(Array.isArray(overlappingUrls) ? overlappingUrls : []),
            ...(linkHref ? [linkHref] : []),
            ...extractUrls(text),
        ];
        const urls = this._uniqueTerminalSelectionLinks
            ? this._uniqueTerminalSelectionLinks(rawUrls)
            : Array.from(new Set(rawUrls));

        const rawFileCandidates = [];
        if (linkFilePath) {
            rawFileCandidates.push({ path: linkFilePath, line: linkFileLine, endLine: linkFileEndLine, explicit: true });
        }
        if (Array.isArray(optsFileCandidates)) {
            for (const c of optsFileCandidates) {
                if (c?.path) rawFileCandidates.push(c);
            }
        }
        if (!rawFileCandidates.length) {
            const single = (expandedText ? this._parseAcpSelectedFilePath(expandedText) : null)
                || this._parseAcpSelectedFilePath(text);
            if (single) {
                rawFileCandidates.push(single);
            } else if (typeof window.__omtAcpView?.extractAcpPathsFromText === 'function') {
                for (const c of window.__omtAcpView.extractAcpPathsFromText(text)) {
                    rawFileCandidates.push(c);
                }
            }
        }
        const resolvedCandidates = [];
        const seenResolvedPaths = new Set();
        for (const c of rawFileCandidates) {
            const rawPath = String(c.path || '').trim();
            if (!rawPath) continue;
            const resolvedPath = this._resolveAcpFilePath(sessionId, rawPath);
            if (!resolvedPath || seenResolvedPaths.has(resolvedPath)) continue;
            seenResolvedPaths.add(resolvedPath);
            // Unambiguous paths are actions, not assertions of existence. Files
            // handles moved or missing targets when the user actually opens one.
            const isDirect = Boolean(c.explicit
                || /^(?:\.{1,2}\/|~\/|[A-Za-z]:[\\/])/.test(rawPath)
                || /\.[a-z][a-z0-9_-]{0,15}$/i.test(rawPath));
            resolvedCandidates.push({
                path: resolvedPath,
                rawPath,
                line: c.line ?? null,
                endLine: c.endLine ?? null,
                isDirect,
            });
        }
        const confirmedFiles = resolvedCandidates.filter(c => c.isDirect);
        const probeFiles = resolvedCandidates.filter(c => !c.isDirect);

        this._hideTerminalSelectionOverlay({ clear: false });
        const prevMenu = document.getElementById('terminalSelectionMenu');
        if (prevMenu) {
            if (prevMenu._cleanup) prevMenu._cleanup();
            prevMenu.remove();
        }
        this._hideManualUnwrapDialog?.();

        const menu = document.createElement('div');
        menu.id = 'terminalSelectionMenu';
        menu.className = 'term-sel-menu acp-sel-menu';
        menu.dataset.session = sessionId || '';
        menu.dataset.desktop = desktop ? '1' : '0';
        const preview = Array.from(text.replace(/\s+/g, ' ').trim());
        const previewText = preview.length > 8
            ? preview.slice(0, 4).join('') + ' … ' + preview.slice(-4).join('')
            : preview.join('');
        // ACP conversation selection menu intentionally omits TUI unwrap options.
        menu.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(
            '<button type="button" class="term-sel-close" id="terminalSelectionClose"'
            + ' aria-label="' + this.escHtml(this._terminalT('cancel')) + '">×</button>'
            + '<div class="term-sel-preview">' + this.escHtml(previewText) + '</div>'
            + '<div class="ctx-sep term-sel-sep"></div>'
            + '<div class="ctx-item" id="terminalSelectionCopy" role="button" tabindex="0">' + this._terminalTHtml('copy') + '</div>'
            + '<div class="ctx-item" id="terminalSelectionCancel" role="button" tabindex="0">' + this._terminalTHtml('cancel') + '</div>'
        );

        const closeMenu = () => {
            this._hideTerminalSelectionCopySubmenu();
            if (menu._cleanup) menu._cleanup();
            menu.remove();
        };

        const copyValue = (val) => {
            closeMenu();
            const bridge = window.__omtShellBridge;
            try {
                const pending = bridge?.writeClipboardText
                    ? bridge.writeClipboardText(window, this._shellInfo, { text: val })
                    : navigator.clipboard?.writeText?.(val);
                Promise.resolve(pending)
                    .then(() => this.showToast?.(this.t('copied')))
                    .catch(() => this.showToast?.(this._terminalT('open_link_failed')));
            } catch (_) {
                this.showToast?.(this._terminalT('open_link_failed'));
            }
        };

        if (!fromPoint && sessionId && this._isAcpSession?.(sessionId) && typeof this.sendTextToSubTerm === 'function') {
            const sendToTerm = document.createElement('div');
            sendToTerm.className = 'ctx-item';
            sendToTerm.id = 'terminalSelectionSendToTerm';
            sendToTerm.setAttribute('role', 'button');
            sendToTerm.tabIndex = 0;
            sendToTerm.textContent = this._terminalT('sub_term_send');
            const activateSendToTerm = () => {
                const anchorRect = sendToTerm.getBoundingClientRect?.();
                closeMenu();
                this.sendTextToSubTerm(sessionId, text, anchorRect);
            };
            sendToTerm.onclick = activateSendToTerm;
            sendToTerm.onkeydown = (e) => {
                if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); activateSendToTerm(); }
            };
            menu.querySelector('#terminalSelectionCopy').after(sendToTerm);
        }

        if (urls.length) {
            const url = urls.length === 1 ? urls[0] : null;
            let linkPreview;
            if (url) {
                const host = terminalRuntime?.terminalHttpUrlHost?.(url) || '';
                const suffix = Array.from(url.replace(/^https?:\/\/[^/?#]*/i, ''));
                linkPreview = host + (suffix.length > 12
                    ? '…' + suffix.slice(-12).join('') : suffix.join(''));
                const target = this._terminalSelectionLinkKey?.(url) ?? url;
                const isOnlyLink = fromPoint || (!/\s/.test(text) && (this._terminalSelectionLinkKey?.(text) ?? text) === target);
                menu.querySelector('#terminalSelectionCopy').hidden = isOnlyLink;
            }
            if (this._canOpenLinkInPageSession()) {
                const openInPage = document.createElement('div');
                openInPage.className = 'ctx-item';
                openInPage.id = 'terminalSelectionOpenLinkInPage';
                openInPage.setAttribute('role', 'button');
                openInPage.tabIndex = 0;
                if (url) {
                    openInPage.textContent = this._terminalT('open_link_page_preview', { preview: linkPreview });
                    openInPage.title = url;
                    openInPage.setAttribute('aria-label', this._terminalT('open_link_page_full', { url }));
                } else {
                    openInPage.textContent = this._terminalT('open_links_page_count', { count: urls.length });
                    openInPage.setAttribute('aria-label', this._terminalT('open_links_page_count', { count: urls.length }));
                }
                const activateOpenPage = () => {
                    closeMenu();
                    if (urls.length === 1) {
                        this._openTerminalSelectionUrlInPageSession(urls[0]);
                    } else {
                        this._showTerminalSelectionLinkChooser(sessionId, urls, { target: 'page' });
                    }
                };
                openInPage.onclick = activateOpenPage;
                openInPage.onkeydown = (e) => {
                    if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); activateOpenPage(); }
                };
                menu.querySelector('#terminalSelectionCancel').before(openInPage);
            }
            const openLink = document.createElement('div');
            openLink.className = 'ctx-item';
            openLink.id = 'terminalSelectionOpenLink';
            openLink.setAttribute('role', 'button');
            openLink.tabIndex = 0;
            if (url) {
                openLink.textContent = this._terminalT('open_link_preview', { preview: linkPreview });
                openLink.title = url;
                openLink.setAttribute('aria-label', this._terminalT('open_link_full', { url }));
            } else {
                openLink.textContent = this._terminalT('open_links_count', { count: urls.length });
                openLink.setAttribute('aria-label', this._terminalT('open_links_count', { count: urls.length }));
            }
            const activateOpen = () => {
                closeMenu();
                if (urls.length === 1) {
                    this._openTerminalSelectionUrl(urls[0]);
                } else {
                    this._showTerminalSelectionLinkChooser(sessionId, urls, { target: 'browser' });
                }
            };
            openLink.onclick = activateOpen;
            openLink.onkeydown = (e) => {
                if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); activateOpen(); }
            };

            const copyLink = document.createElement('div');
            copyLink.className = 'ctx-item';
            copyLink.id = 'terminalSelectionCopyLink';
            copyLink.setAttribute('role', 'button');
            copyLink.tabIndex = 0;
            if (url) {
                copyLink.textContent = this._terminalT('copy_link_preview', { preview: linkPreview });
                copyLink.title = url;
                copyLink.setAttribute('aria-label', this._terminalT('copy_link_full', { url }));
                const activateCopyLink = () => copyValue(url);
                copyLink.onclick = activateCopyLink;
                copyLink.onkeydown = (e) => {
                    if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); activateCopyLink(); }
                };
            } else {
                copyLink.textContent = this._terminalT('copy_links_count', { count: urls.length });
                copyLink.setAttribute('aria-label', this._terminalT('copy_links_count', { count: urls.length }));
                this._wireTerminalSelectionCopySubmenuTrigger(copyLink, urls, {
                    parentMenu: menu,
                    onCopy: copyValue,
                });
            }

            menu.querySelector('#terminalSelectionCancel').before(openLink);
            menu.querySelector('#terminalSelectionCancel').before(copyLink);
            if (this._canSendTextToPeer?.()) {
                const sendLink = document.createElement('div');
                sendLink.className = 'ctx-item';
                sendLink.id = 'terminalSelectionSendLinkToPeer';
                sendLink.setAttribute('role', 'button');
                sendLink.tabIndex = 0;
                const sendLinkVal = (value) => {
                    closeMenu();
                    this.showSendTextToPeerDialog?.(value);
                };
                if (url) {
                    sendLink.textContent = this._terminalT('send_link_to_device');
                    sendLink.title = url;
                    const activateSendLink = () => sendLinkVal(url);
                    sendLink.onclick = activateSendLink;
                    sendLink.onkeydown = (e) => {
                        if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); activateSendLink(); }
                    };
                } else {
                    sendLink.textContent = this._terminalT('send_links_to_device_count', { count: urls.length });
                    this._wireTerminalSelectionCopySubmenuTrigger(sendLink, urls, {
                        parentMenu: menu,
                        onCopy: sendLinkVal,
                        allLabelKey: 'send_all_links_to_device_count',
                    });
                }
                menu.querySelector('#terminalSelectionCancel').before(sendLink);
            }
        }
        if (this._canSendTextToPeer?.() && !fromPoint && !menu.querySelector('#terminalSelectionCopy')?.hidden) {
            const sendToPeer = document.createElement('div');
            sendToPeer.className = 'ctx-item';
            sendToPeer.id = 'terminalSelectionSendToPeer';
            sendToPeer.setAttribute('role', 'button');
            sendToPeer.tabIndex = 0;
            sendToPeer.textContent = this._terminalT('send_to_device');
            const activateSendToPeer = () => {
                closeMenu();
                this.showSendTextToPeerDialog?.(text);
            };
            sendToPeer.onclick = activateSendToPeer;
            sendToPeer.onkeydown = (e) => {
                if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); activateSendToPeer(); }
            };
            menu.querySelector('#terminalSelectionCopy').after(sendToPeer);
        }

        const resolveSelectionRect = () => {
            if (selectionRect && Number.isFinite(selectionRect.top) && Number.isFinite(selectionRect.bottom)) {
                return selectionRect;
            }
            try {
                const sel = window.getSelection?.();
                if (sel && sel.rangeCount > 0) {
                    const r = sel.getRangeAt(0).getBoundingClientRect?.();
                    if (r && (r.width > 0 || r.height > 0)) {
                        return { top: r.top, bottom: r.bottom, left: r.left, right: r.right };
                    }
                }
            } catch (_) {}
            return null;
        };
        const positionAcpSelectionMenu = () => {
            const menuW = menu.offsetWidth || 180;
            const menuH = menu.offsetHeight || 120;
            let left = x;
            let top = y;
            let visTop = 4;
            let visBottom = window.innerHeight;
            if (!desktop) {
                const rootEl = document.documentElement;
                let imeBottom = 0;
                if (rootEl?.dataset?.omtImeVisible === '1') {
                    const px = parseFloat(getComputedStyle(rootEl).getPropertyValue('--omt-ime-bottom'));
                    if (Number.isFinite(px) && px > 0) imeBottom = px;
                }
                const vv = window.visualViewport;
                if (vv && Number.isFinite(vv.height) && vv.height > 0) {
                    visTop = Math.max(4, (vv.offsetTop || 0) + 4);
                    visBottom = (vv.offsetTop || 0) + vv.height;
                } else {
                    visBottom = window.innerHeight - imeBottom;
                }
                if (imeBottom > 0) {
                    visBottom = Math.min(visBottom, window.innerHeight - imeBottom);
                }
                // Mobile WebView renders native tear-drop drag handles directly below
                // the selection rect (up to ~52px tall). Prefer placing the menu ABOVE
                // the selection so handles stay fully unobstructed; fall back below
                // the handle zone if there is not enough room above.
                const HANDLE_CLEARANCE = 56;
                const GAP = 12;
                const selRect = resolveSelectionRect();
                if (selRect) {
                    const aboveTop = selRect.top - menuH - GAP;
                    const belowTop = selRect.bottom + HANDLE_CLEARANCE;
                    if (aboveTop >= visTop + 4) {
                        top = aboveTop;
                    } else if (belowTop + menuH <= visBottom - 4) {
                        top = belowTop;
                    } else {
                        const roomAbove = selRect.top - visTop;
                        const roomBelow = visBottom - (selRect.bottom + HANDLE_CLEARANCE);
                        top = roomAbove >= roomBelow
                            ? Math.max(visTop + 4, aboveTop)
                            : Math.min(visBottom - menuH - 4, belowTop);
                    }
                    if (Number.isFinite(selRect.left)) {
                        left = selRect.left;
                    }
                } else {
                    const aboveTop = y - menuH - 20;
                    top = aboveTop >= visTop + 4 ? aboveTop : y + HANDLE_CLEARANCE;
                }
            }
            if (left + menuW > window.innerWidth - 4) left = window.innerWidth - menuW - 4;
            if (top + menuH > visBottom - 4) top = Math.max(visTop, visBottom - menuH - 4);
            menu.style.left = Math.max(4, left) + 'px';
            menu.style.top = Math.max(visTop, top) + 'px';
        };

        const makeMenuItem = (id, label, title, onActivate) => {
            const el = document.createElement('div');
            el.className = 'ctx-item';
            el.id = id;
            el.setAttribute('role', 'button');
            el.tabIndex = 0;
            el.textContent = label;
            if (title) el.title = title;
            el.onclick = onActivate;
            el.onkeydown = (e) => {
                if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); onActivate(); }
            };
            const icon = typeof this._lookupContextMenuIcon === 'function'
                ? this._lookupContextMenuIcon(id, ['terminalSelectionIcons', 'commonContextIcons'])
                : document.getElementById('terminalSelectionIcons')?.content?.querySelector(`[data-icon="${id}"]`)?.cloneNode(true);
            if (icon) el.prepend(icon);
            return el;
        };
        const renderFileItems = () => {
            if (!menu.isConnected) return;
            for (const id of ['#terminalSelectionViewFiles', '#terminalSelectionOpenDir', '#terminalSelectionCopyPath']) {
                menu.querySelector(id)?.remove();
            }
            if (!confirmedFiles.length) return;
            const cancelBtn = menu.querySelector('#terminalSelectionCancel');
            if (confirmedFiles.length === 1) {
                const target = confirmedFiles[0];
                const pathPreview = this._previewAcpPath(target.path);
                const viewInFiles = makeMenuItem(
                    'terminalSelectionViewFiles',
                    this._terminalT('view_in_files_preview', { preview: pathPreview }),
                    target.path,
                    () => {
                        closeMenu();
                        this._openAcpFileLink(sessionId, target.path, target.line, target.endLine);
                    },
                );
                cancelBtn?.before(viewInFiles);

                const parentDir = this._parentDirOfAcpPath(target.path);
                if (parentDir) {
                    const dirPreview = this._previewAcpPath(parentDir);
                    const openDir = makeMenuItem(
                        'terminalSelectionOpenDir',
                        this._terminalT('open_dir_preview', { preview: dirPreview }),
                        parentDir,
                        () => {
                            closeMenu();
                            this._openAcpFileLink(sessionId, parentDir, null, null);
                        },
                    );
                    cancelBtn?.before(openDir);
                }

                const copyPath = makeMenuItem(
                    'terminalSelectionCopyPath',
                    this._terminalT('copy_path_preview', { preview: pathPreview }),
                    target.path,
                    () => copyValue(target.path),
                );
                cancelBtn?.before(copyPath);

                if (!urls.length) {
                    const copyEl = menu.querySelector('#terminalSelectionCopy');
                    if (copyEl && (fromPoint || text === target.path || text === target.rawPath)) {
                        copyEl.hidden = true;
                    }
                }
            } else {
                const viewInFiles = makeMenuItem(
                    'terminalSelectionViewFiles',
                    this._terminalT('view_in_files_count', { count: confirmedFiles.length }),
                    confirmedFiles.map(f => f.path).join('\n'),
                    () => {
                        closeMenu();
                        this._showAcpFilePathChooser(sessionId, confirmedFiles);
                    },
                );
                const pathList = confirmedFiles.map(f => f.path);
                const copyPaths = makeMenuItem(
                    'terminalSelectionCopyPath',
                    this._terminalT('copy_paths_count', { count: confirmedFiles.length }),
                    pathList.join('\n'),
                    () => {},
                );
                this._wireTerminalSelectionCopySubmenuTrigger(copyPaths, pathList, {
                    parentMenu: menu,
                    onCopy: copyValue,
                });
                cancelBtn?.before(viewInFiles);
                cancelBtn?.before(copyPaths);
            }
            positionAcpSelectionMenu();
        };

        if (typeof this._hydrateContextMenuIcons === 'function') {
            this._hydrateContextMenuIcons(menu, ['terminalSelectionIcons', 'commonContextIcons']);
        } else {
            const selIcons = document.getElementById('terminalSelectionIcons')?.content;
            for (const item of menu.querySelectorAll('.ctx-item')) {
                const icon = selIcons?.querySelector(`[data-icon="${item.id}"]`);
                if (icon) item.prepend(icon.cloneNode(true));
            }
        }

        document.body.appendChild(menu);
        renderFileItems();
        positionAcpSelectionMenu();

        for (const cand of probeFiles) {
            void this._probeAcpFilePathExists(sessionId, cand.path).then((exists) => {
                if (exists === true && !confirmedFiles.some(f => f.path === cand.path)) {
                    confirmedFiles.push(cand);
                    renderFileItems();
                }
            });
        }

        const copyBtn = menu.querySelector('#terminalSelectionCopy');
        copyBtn.onclick = () => copyValue(text);
        copyBtn.onkeydown = (e) => {
            if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); copyValue(text); }
        };
        menu.querySelector('#terminalSelectionCancel').onclick = closeMenu;
        menu.querySelector('#terminalSelectionClose').onclick = (e) => {
            e.preventDefault();
            e.stopPropagation();
            closeMenu();
        };

        const outsideCloser = (e) => {
            const copySub = document.getElementById('terminalSelectionCopySubmenu');
            if (!menu.contains(e.target) && !(copySub && copySub.contains(e.target))) closeMenu();
        };
        const escCloser = (e) => {
            if (e.key === 'Escape') closeMenu();
        };
        const onResize = () => closeMenu();
        menu._cleanup = () => {
            document.removeEventListener('mousedown', outsideCloser, true);
            document.removeEventListener('touchstart', outsideCloser, true);
            document.removeEventListener('keydown', escCloser, true);
            window.removeEventListener('resize', onResize);
        };
        setTimeout(() => {
            if (!menu.isConnected) return;
            document.addEventListener('mousedown', outsideCloser, true);
            document.addEventListener('touchstart', outsideCloser, true);
            document.addEventListener('keydown', escCloser, true);
            window.addEventListener('resize', onResize);
        }, 0);
    }

    async _uploadAcpAttachment(sessionId, file, opts = {}) {
        const entry = this.terminals?.[sessionId];
        if (!entry || !entry.ws || entry.ws.readyState !== WebSocket.OPEN) return null;
        const dir = await this._requestPasteDir(sessionId, entry.ws);
        const safeName = String(file?.name || 'attachment')
            .replace(/[\\/\r\n\0]+/g, '_')
            .replace(/^\.+/, '_')
            .slice(0, 96) || 'attachment';
        const wireSid = this.sessions?.find(s => s.id === sessionId)?.wire_id
            || String(sessionId || '').split('~').pop()
            || sessionId;
        const safeSid = String(wireSid || '')
            .replace(/[^A-Za-z0-9_-]+/g, '_')
            .slice(0, 64) || 'session';
        const uploadName = `acp-${safeSid}-${Date.now()}-${safeName}`;
        const ok = await this._uploadPasteFile(entry, dir, uploadName, file, {
            createProgress: opts?.createProgress,
            onBusy: opts?.onBusy,
        });
        if (!ok || ok === 'connection_lost') return null;
        const pi = window.__omtPasteFile;
        const osKind = /^[A-Za-z]:\\/.test(dir) ? 'windows' : 'unix';
        if (pi && typeof pi.joinPastePath === 'function') {
            return pi.joinPastePath(dir, uploadName, osKind);
        }
        const sep = osKind === 'windows' ? '\\' : '/';
        return dir.endsWith(sep) ? `${dir}${uploadName}` : `${dir}${sep}${uploadName}`;
    }

    _syncPublicStunHint(host, sid) {
        if (!host) return;
        const old = host.querySelector('.public-stun-hint');
        const target = this.terminals?.[sid]?.deviceViewerTarget;
        const id = target?.deviceId || this.sessions?.find(s => s.id === sid)?.device_id;
        const state = sid && this._publicStunDrops?.get(id);
        const key = 'omt_hide_public_stun_hint_v1:' + id;
        if (!state || state.hidden || state.drops.length < 3 || Date.now() - state.drops.at(-1) > 90000
            || !(this._deviceViewerTarget?.(id) || target)?.publicStunOnly) {
            old?.remove();
            return;
        }
        try {
            if (localStorage.getItem(key) === '1') {
                old?.remove();
                return;
            }
        } catch (_) {}
        // Split panes clone the main overlay, but not its event listeners.
        if (old?.dataset.deviceId === id && old.querySelector('button')?.onclick) return;
        old?.remove();
        const hint = document.createElement('div');
        hint.className = 'public-stun-hint';
        hint.dataset.deviceId = id;
        const text = document.createElement('div');
        text.textContent = this._terminalT('public_stun_unstable');
        const link = document.createElement('a');
        link.href = 'https://ohmyterm.com/docs/omts.html#relay';
        link.target = '_blank';
        link.rel = 'noopener noreferrer';
        link.textContent = this._terminalT('public_stun_guide') + ' ↗';
        link.onclick = event => {
            if (this._openHelpExternalUrl?.(link.href)) event.preventDefault();
        };
        const dismiss = document.createElement('button');
        dismiss.type = 'button';
        dismiss.textContent = this._terminalT('public_stun_dismiss');
        dismiss.onclick = () => {
            state.hidden = true;
            try { localStorage.setItem(key, '1'); } catch (_) {}
            for (const item of document.querySelectorAll('.public-stun-hint')) {
                if (item.dataset.deviceId === id) item.remove();
            }
        };
        hint.append(text, link, dismiss);
        host.appendChild(hint);
    }

    _syncAcpReconnectBar(sessionId, state) {
        const entry = this.terminals?.[sessionId];
        if (!entry?.isAcp || !entry.acpView || typeof entry.acpView.setReconnectState !== 'function') {
            return false;
        }
        if (!state) {
            entry.acpView.setReconnectState(null);
            return true;
        }
        entry.acpView.setReconnectState({
            ...state,
            onRetry: () => {
                if (typeof this.reconnectNow === 'function') this.reconnectNow(sessionId);
            },
        });
        this._syncPublicStunHint?.(entry.acpView.reconnectBar, sessionId);
        if (!this._splitView && this.currentSessionId === sessionId) {
            const overlay = document.getElementById('disconnectedOverlay');
            if (overlay) {
                overlay.style.display = 'none';
                delete overlay.dataset.mode;
            }
        }
        return true;
    }

    _renderReconnectCountdown(sessionId, entry) {
        const pane = this._splitPane?.(sessionId);
        if (!pane && this.currentSessionId !== sessionId) return;
        const seconds = Math.max(0, Math.ceil((entry.reconnectRetryAt - Date.now()) / 1000));
        if (entry?.isAcp && entry.acpView) {
            const copy = this._overlayCopyState('overlay_reconnect_retrying');
            this._syncAcpReconnectBar(sessionId, {
                status: 'reconnecting',
                message: copy.title || this._terminalT('reconnecting'),
                countdownSec: seconds,
            });
            return;
        }
        const overlay = pane ? pane.reconnectOverlay : document.getElementById('disconnectedOverlay');
        const line = pane ? overlay?.querySelector('.overlay-countdown') : document.getElementById('overlayRetryCountdown');
        if (line) {
            // Only while a reconnect-family overlay is actually on screen.
            const visible = overlay && overlay.style.display !== 'none';
            line.style.display = visible ? 'block' : 'none';
            line.textContent = this._terminalT('retry_countdown', { s: seconds });
        }
        const capsule = pane ? pane.reconnectCapsule : document.getElementById('reconnectCapsule');
        const capsuleCountdown = capsule?.querySelector('.reconnect-capsule-countdown');
        if (capsuleCountdown) {
            const capsuleVisible = capsule && capsule.style.display !== 'none';
            capsuleCountdown.style.display = capsuleVisible ? 'inline' : 'none';
            capsuleCountdown.textContent = this._terminalT('retry_countdown_short', { s: seconds });
        }
    }

    _startReconnectCountdownTicker(sessionId, entry) {
        const owner = this._splitPane?.(sessionId) || this;
        this._stopReconnectCountdownTicker(sessionId);
        const alive = () =>
            this.terminals?.[sessionId] === entry && !entry.ended && !!entry.reconnectRetryAt;
        const tick = () => {
            if (!alive()) {
                this._stopReconnectCountdownTicker(sessionId);
                return;
            }
            this._renderReconnectCountdown(sessionId, entry);
        };
        tick();
        if (alive()) owner._reconnectCountdownTicker = setInterval(tick, 500);
    }

    // Collapse the reconnect popup to the top-right capsule. Deliberately
    // NOT routed through _hideOverlay: that is a recovery hook (it clears the
    // connDot pulse and would misreport "reconnected"). Collapsed, the
    // terminal area stays fully interactive for viewing/copying.
    collapseReconnectOverlay() {
        if (!this.currentSessionId) return;
        const overlay = document.getElementById('disconnectedOverlay');
        if (!overlay || overlay.style.display === 'none') return;
        const mode = overlay.dataset.mode || 'disconnected';
        if (!this._reconnectOverlayCollapsibleModes.has(mode)) return;
        // Already fully recovered when the user clicked (the confirm raced
        // the click)? Then there is nothing to collapse into — just take
        // the overlay down; minting a "Reconnecting" capsule here would be
        // a leftover from birth (2026-09-19 live-fire shape).
        if (this._reconnectCapsuleStale()) {
            this._hideOverlay();
            return;
        }
        this._reconnectOverlayCollapsed = mode;
        overlay.style.display = 'none';
        delete overlay.dataset.mode;
        const capsule = document.getElementById('reconnectCapsule');
        if (capsule) capsule.style.display = 'flex';
        const area = document.getElementById('terminalArea');
        if (area) area.classList.add('reconnect-capsule-visible');
        // The capsule announces an unfinished reconnect, but the recovery
        // may have ALREADY completed by the time the user collapsed: the
        // confirm path's setConnected(true) ran while the capsule did not
        // exist yet, so its clear hook had nothing to clear. Re-verify on
        // the next macrotask and tear down a capsule that outlived its
        // reconnect (2026-09-19 lab live-fire: post-deploy recovery
        // left "Reconnecting" up for minutes on a fully interactive relay
        // session).
        setTimeout(() => { this._clearStaleReconnectCapsule?.(); }, 0);
    }

    /** True when the current session is fully back (connected, relay-
     * confirmed, no reconnect attempt in flight, no pending recovery step)
     * — i.e. any "Reconnecting" capsule still showing is a leftover, not a
     * promise. The offline-grace timer and the session-loading gate are
     * part of "pending": a device-side disconnect keeps the browser WS
     * confirmed (client_disconnected only schedules the offline overlay),
     * and a confirmed WS can still be mid-E2E/snapshot recovery (codex r1
     * P2-2) — neither may be swept as "recovered". */
    _reconnectCapsuleStale() {
        const sid = this.currentSessionId;
        const entry = sid ? this.terminals?.[sid] : null;
        if (!entry || entry.ended) return false;
        if (this.connected !== true) return false;
        if (entry.wsConfirmed !== true) return false;
        if (entry.reconnectAttemptActive === true) return false;
        if (entry.offlineOverlayDelayTimer) return false;
        if (typeof this._shouldShowSessionLoading === 'function'
            && this._shouldShowSessionLoading(sid, entry)) return false;
        return true;
    }

    _clearStaleReconnectCapsule() {
        const capsule = document.getElementById('reconnectCapsule');
        if (!capsule || capsule.style.display === 'none') return;
        if (!this._reconnectCapsuleStale()) return;
        // Same recovery cleanup set as setConnected(true) — minus the state
        // machine itself. The collapsed-mode bookkeeping MUST go too: a
        // leftover _reconnectOverlayCollapsed would suppress BOTH the
        // overlay and the capsule on the next real disconnect (codex r1
        // P2-1).
        this._reconnectOverlayCollapsed = null;
        this._hideReconnectCapsule();
        this._stopReconnectCountdownTicker?.();
    }

    expandReconnectOverlay() {
        // Hiding the focused capsule would drop keyboard focus to <body>.
        const capsule = document.getElementById('reconnectCapsule');
        const hadFocus = !!capsule && document.activeElement === capsule;
        this._hideReconnectCapsule();
        if (!this._reconnectOverlayCollapsed || !this.currentSessionId) return;
        const mode = this._reconnectOverlayCollapsed;
        this._reconnectOverlayCollapsed = null;
        const overlay = document.getElementById('disconnectedOverlay');
        if (!overlay) return;
        overlay.dataset.mode = mode;
        overlay.style.display = 'flex';
        if (hadFocus) document.getElementById('overlayCollapseBtn')?.focus?.();
    }

    // Device-offline overlays (client_disconnected / status:offline) ride the
    // same reconnect grace as the reconnect-attempt overlay: a blip that
    // recovers within the window must not flash a popup at all. Real offline
    // still shows after the grace elapses — only the timing changes.
    _cancelPendingOfflineOverlay(entry) {
        if (!entry) return;
        if (entry.offlineOverlayDelayTimer) {
            clearTimeout(entry.offlineOverlayDelayTimer);
        }
        entry.offlineOverlayDelayTimer = null;
    }

    _scheduleOfflineOverlay(sessionId, entry, prefix, { mode = 'disconnected', vars = {} } = {}) {
        if (!entry) return;
        // Already pending → keep the first deadline (flapping stays anchored
        // to the first signal instead of sliding forward forever).
        if (entry.offlineOverlayDelayTimer) return;
        entry.offlineOverlayDelayTimer = setTimeout(() => {
            // Self-clear FIRST: a stale truthy field would suppress every
            // future offline popup for this session.
            entry.offlineOverlayDelayTimer = null;
            if (this.terminals?.[sessionId] !== entry) return;
            if (entry.ended) return;
            if (!this._splitView && this.currentSessionId !== sessionId) return;
            // Stale-verdict guard: the disconnect that armed this grace may
            // have healed while it ran (the direct channel carrying the
            // session). A popup based on a dead signal would misreport a
            // live session — re-check the data plane at fire time.
            if (this._p2pDataPlaneAlive?.(sessionId)) return;
            if (this._splitView) {
                this._splitShowStatusOverlay(sessionId, mode, this._overlayCopyState(prefix, vars));
            } else {
                this._showOverlayState(prefix, { mode, vars });
            }
        }, this._readTerminalAdvancedSettings
            ? this._readTerminalAdvancedSettings().reconnectOverlayGraceMs
            : this._reconnectOverlayGraceMs);
    }

    _startReconnectAttempt(sessionId, entry = null) {
        if (this._mobilePaused) return;
        const runtimeEntry = entry || this.terminals?.[sessionId];
        if (!runtimeEntry || runtimeEntry.ended) return;
        // New connect budget (new attempt id, timers re-armed below): retire
        // wait tokens of the previous attempt generation (#3 / archive#31).
        this._resetUserWaitGeneration(runtimeEntry);
        if (!runtimeEntry.sessionLoading || runtimeEntry.sessionLoading.active !== true) {
            runtimeEntry.sessionLoading = {
                active: true,
                lastMessage: null,
                lines: [],
                timedOut: false,
                timeoutTimer: null,
            };
        }
        const state = runtimeEntry.sessionLoading;
        state.active = true;
        if (!Array.isArray(state.lines)) state.lines = [];
        if (typeof state.lastMessage !== 'string') state.lastMessage = null;
        if (state.timeoutTimer) {
            clearTimeout(state.timeoutTimer);
            state.timeoutTimer = null;
        }
        state.timedOut = false;
        runtimeEntry.reconnectAttemptActive = true;
        runtimeEntry.reconnectAttemptId = (runtimeEntry.reconnectAttemptId || 0) + 1;
        runtimeEntry.reconnectOverlayGraceElapsed = false;
        runtimeEntry.suppressGenericLoadingTimeout = true;
        runtimeEntry.fitReplayRefreshPending = true;
        this._appendSessionLoadingStep?.(sessionId, this._terminalT('overlay_retry_connecting'));
        // The direct channel is carrying the session: this relay retry is a
        // best-effort background recovery, invisible and consequence-free.
        // No loading surface, and NO attempt timeout — a timed-out attempt
        // funnels into _abortReconnectAttempt whose _e2eCleanup would tear
        // down the live channel that is currently the only working transport.
        const p2pSilent = this._p2pDataPlaneAlive?.(sessionId) === true;
        if (p2pSilent) return;
        this._armReconnectAttemptTimeout?.(sessionId, runtimeEntry, runtimeEntry.reconnectAttemptId);
        if (typeof this._showSessionLoadingForReconnectAttempt === 'function') {
            this._showSessionLoadingForReconnectAttempt(sessionId, runtimeEntry, runtimeEntry.reconnectAttemptId);
        } else {
            this._beginSessionLoading?.(
                sessionId,
                this._terminalT('overlay_retry_connecting'),
                { suppressTimeout: true },
            );
        }
    }

    _finishReconnectAttempt(sessionId, entry = null) {
        const runtimeEntry = entry || this.terminals?.[sessionId];
        if (!runtimeEntry) return;
        this._clearReconnectAttemptTimers(runtimeEntry);
        runtimeEntry.reconnectAttemptActive = false;
        runtimeEntry.reconnectAttempt = 0;
        runtimeEntry.reconnectAttemptId = null;
        runtimeEntry.reconnectOverlayGraceElapsed = false;
        runtimeEntry.suppressGenericLoadingTimeout = false;
    }

    _failReconnectAttempt(sessionId, entry = null) {
        const runtimeEntry = entry || this.terminals?.[sessionId];
        if (!runtimeEntry) return;
        if (typeof this._abortReconnectAttempt === 'function') {
            this._abortReconnectAttempt(sessionId, runtimeEntry, runtimeEntry.reconnectAttemptId);
            return;
        }
        const attempt = runtimeEntry.reconnectAttempt || 0;
        runtimeEntry.reconnectAttemptActive = false;
        this._detachSession(sessionId);
        const detachedEntry = this.terminals?.[sessionId];
        if (!detachedEntry) return;
        detachedEntry.reconnectAttempt = attempt;
        this._scheduleReconnect(sessionId);
    }

    _abortReconnectAttempt(sessionId, entry = null, attemptId = null, { scheduleReconnect = true } = {}) {
        const runtimeEntry = entry || this.terminals?.[sessionId];
        if (!runtimeEntry) return false;
        if (attemptId != null && !this._isCurrentReconnectAttempt(runtimeEntry, attemptId)) return false;
        const attempt = runtimeEntry.reconnectAttempt || 0;
        // Capture before the reset below: a rejected E2E handshake is a
        // user-actionable terminal state (the rejection overlay owns
        // recovery). Retrying in the background can never succeed — the
        // device will reject again — so stop the loop instead of retrying
        // forever behind the overlay.
        const rejectedBeforeReset = runtimeEntry.e2eStatus === 'rejected';
        this._clearReconnectAttemptTimers(runtimeEntry);
        runtimeEntry.reconnectAttemptActive = false;
        runtimeEntry.reconnectAttemptId = null;
        runtimeEntry.reconnectOverlayGraceElapsed = false;
        runtimeEntry.suppressGenericLoadingTimeout = false;
        const ws = runtimeEntry.ws;
        if (ws) {
            // onopen too: a late open on an aborted socket would hand the
            // session to a ws nobody will ever close.
            ws.onopen = null;
            ws.onmessage = null;
            ws.onclose = null;
            ws.close();
            runtimeEntry.ws = null;
        }
        // Suppressed onclose again: end the session's transfers on this
        // dead transport now. This must run even when a passive disconnect
        // already nulled the ws — the pulls may still be riding the P2P
        // epoch this abort path is about to close (codex round-3 #9).
        // These EXPLICIT teardown paths close the P2P epoch as well
        // (e2eCleanup / p2p.close follow immediately), so the
        // P2P-alive exemption does not apply here — the pulls must
        // end regardless (codex round-2 #9).
        this._abortPendingTransferOnDisconnect?.(sessionId, 'Connection attempt aborted');
        clearTimeout(runtimeEntry.wsConfirmTimer);
        runtimeEntry.wsConfirmed = false;
        runtimeEntry.xtermWriteEpoch = (runtimeEntry.xtermWriteEpoch || 0) + 1;
        // gitea#8 round-4 Q03: physical write state survives the abort (see
        // _detachSession) — only business callbacks are epoch-voided.
        runtimeEntry.attachSnapshotRefreshInFlight = false;
        this._clearAttachSnapshotRefreshTimer?.(runtimeEntry);
        runtimeEntry.attachSnapshotRefreshSent = false;
        runtimeEntry.attachSnapshotRefreshCount = 0;
        runtimeEntry.attachSnapshotRefreshFollowupPending = false;
        this._clearAttachSnapshotResizeTarget?.(runtimeEntry);
        runtimeEntry.attachSnapshotResizeTarget = null;
        this._e2eCleanup(sessionId);
        runtimeEntry.e2eReady = false;
        runtimeEntry.e2eStatus = null;
        runtimeEntry.e2eInputBuffer = [];
        if (this.currentSessionId === sessionId) {
            this.setConnected(false);
        }
        this._resetSessionLoading(sessionId, { hideOverlay: true });
        this.renderSessionList();
        if (scheduleReconnect && rejectedBeforeReset) scheduleReconnect = false;
        if (scheduleReconnect) {
            runtimeEntry.reconnectAttempt = attempt;
            this._scheduleReconnect(sessionId);
        } else {
            runtimeEntry.reconnectAttempt = 0;
        }
        return true;
    }

    _maybeCompleteReconnectAttempt(sessionId, entry = null) {
        const runtimeEntry = entry || this.terminals?.[sessionId];
        if (!runtimeEntry?.reconnectAttemptActive) return false;
        if (typeof this._shouldShowSessionLoading === 'function' && this._shouldShowSessionLoading(sessionId, runtimeEntry)) {
            return false;
        }
        if (typeof this._finishReconnectAttempt === 'function') {
            this._finishReconnectAttempt(sessionId, runtimeEntry);
        } else {
            runtimeEntry.reconnectAttemptActive = false;
            runtimeEntry.reconnectAttempt = 0;
            runtimeEntry.reconnectAttemptId = null;
            runtimeEntry.reconnectOverlayGraceElapsed = false;
            runtimeEntry.suppressGenericLoadingTimeout = false;
        }
        if (typeof this._resetSessionLoading === 'function') {
            this._resetSessionLoading(sessionId, { hideOverlay: true });
        } else if (runtimeEntry.sessionLoading) {
            delete runtimeEntry.sessionLoading;
        }
        // Recovery endpoint: the reconnect finished and the loading overlay
        // is down, but a capsule minted by an earlier collapse is cleared
        // only by setConnected(true) — which may have fired BEFORE the
        // capsule existed (confirm raced the user's click). Sweep it here
        // so no recovery path can leave "Reconnecting" behind on a live
        // session.
        this._clearStaleReconnectCapsule?.();
        this._networkDiag?.(sessionId, 'overlay_hidden');
        return true;
    }

    _resetSessionLoading(sessionId, { hideOverlay = false } = {}) {
        const entry = this.terminals?.[sessionId];
        if (entry?.sessionLoading?.timeoutTimer) {
            clearTimeout(entry.sessionLoading.timeoutTimer);
        }
        if (entry) delete entry.sessionLoading;
        if (hideOverlay && entry?.isAcp) {
            this._syncAcpReconnectBar(sessionId, null);
        }
        if (!hideOverlay) return;
        if (this._splitView) {
            this._splitClearReconnect(sessionId);
            return;
        }
        if (this.currentSessionId !== sessionId) return;
        const overlay = document.getElementById('disconnectedOverlay');
        if (overlay && (
            overlay.dataset.mode === 'loading' ||
            overlay.dataset.mode === 'loading-timeout' ||
            overlay.dataset.mode === 'reconnect-prompt'
        )) {
            this._hideOverlay();
        }
    }

    // Monotonic-ish clock for budget math — setTimeout schedules on a
    // monotonic timeline, so deriving "remaining" from Date.now() would
    // break across system clock adjustments.
    _budgetNow() {
        return (typeof performance !== 'undefined' && performance.now)
            ? performance.now()
            : Date.now();
    }

    // Issue #3 / archive#31: user-wait intervals (TOFU queue/ceremony,
    // identity unlock input) must not spend the connect budget. The 15s
    // watchdogs used to tear down a handshake that was merely waiting for
    // the user — the first-connect TOFU reconnect loop. Suspension covers
    // BOTH budget timers (session-loading + reconnect-attempt) on one
    // counter; wsConfirm (1s), stall detection and the P2P silent-retry
    // exemption are untouched. Resuming spends only the unspent remainder —
    // a wait never grants a fresh budget. Returns a stop() that must be
    // called exactly once (idempotent); nested pauses resume on the LAST
    // stop.
    //
    // Lifecycle discipline (codex review F2/F3): a wait token belongs to the
    // attach/attempt generation it started in. Starting a NEW budget
    // (_beginSessionLoading arm / _startReconnectAttempt) bumps
    // __userWaitGen — stale tokens from the replaced connection die at their
    // stop() without touching the new budget, and the new generation's own
    // waits suspend the new timers from depth 0. This also defeats
    // reconnectAttemptId reuse: the generation, not the numeric id, is the
    // ownership anchor for the token itself (the saved-state identity checks
    // in _resumeBudgetTimers remain as a second guard).
    _pauseUserWaitBudgets(sessionId, kind = 'user') {
        void kind;
        const entry = this.terminals?.[sessionId];
        if (!entry) return () => {};
        const gen = entry.__userWaitGen || 0;
        entry.__userWaitDepth = (entry.__userWaitDepth || 0) + 1;
        if (entry.__userWaitDepth === 1) {
            entry.__userWaitSaved = this._suspendBudgetTimers(entry);
        }
        let stopped = false;
        return () => {
            if (stopped) return;
            stopped = true;
            if ((entry.__userWaitGen || 0) !== gen) return; // stale token of a replaced budget
            if (entry.__userWaitDepth === undefined) return;
            entry.__userWaitDepth -= 1;
            if (entry.__userWaitDepth <= 0) {
                entry.__userWaitDepth = 0;
                const saved = entry.__userWaitSaved;
                entry.__userWaitSaved = null;
                if (saved) this._resumeBudgetTimers(sessionId, entry, saved);
            }
        };
    }

    // Called wherever a NEW connect budget starts. Retires every outstanding
    // wait token of the previous generation and clears the suspension state —
    // the new budget runs its own timers, unsuspended.
    _resetUserWaitGeneration(entry) {
        entry.__userWaitGen = (entry.__userWaitGen || 0) + 1;
        entry.__userWaitDepth = 0;
        entry.__userWaitSaved = null;
    }

    _suspendBudgetTimers(entry) {
        const now = this._budgetNow();
        const saved = {
            loadingState: null, loadingRemaining: null,
            attemptId: null, attemptRemaining: null,
        };
        const state = entry.sessionLoading;
        if (state?.timeoutTimer) {
            clearTimeout(state.timeoutTimer);
            state.timeoutTimer = null;
            saved.loadingState = state;
            saved.loadingRemaining = Math.max(0, (state.timeoutDeadline ?? now) - now);
        }
        if (entry.reconnectAttemptTimeoutTimer) {
            clearTimeout(entry.reconnectAttemptTimeoutTimer);
            entry.reconnectAttemptTimeoutTimer = null;
            saved.attemptId = entry.reconnectAttemptId;
            saved.attemptRemaining = Math.max(0, (entry.reconnectAttemptDeadline ?? now) - now);
        }
        if (typeof entry._suspendDeviceCatalogTimeout === 'function') {
            entry._suspendDeviceCatalogTimeout();
            saved.deviceCatalogSuspended = true;
        }
        return saved;
    }

    _resumeBudgetTimers(sessionId, entry, saved) {
        // A saved-but-exhausted budget (deadline passed while its callback
        // was still queued — codex review F4) resumes with 0ms: the timeout
        // fires on the next tick instead of being silently dropped. Only a
        // timer that was NOT suspended-and-saved stays absent.
        if (saved.loadingState
            && entry.sessionLoading === saved.loadingState
            && !saved.loadingState.timedOut) {
            this._armSessionLoadingTimeout(sessionId, saved.loadingRemaining);
        }
        if (saved.attemptId != null
            && entry.reconnectAttemptId === saved.attemptId) {
            this._armReconnectAttemptTimeout(
                sessionId, entry, saved.attemptId, saved.attemptRemaining);
        }
        if (saved.deviceCatalogSuspended
            && typeof entry._resumeDeviceCatalogTimeout === 'function') {
            entry._resumeDeviceCatalogTimeout();
        }
    }

    _armSessionLoadingTimeout(sessionId, remainingMs = null) {
        const entry = this.terminals?.[sessionId];
        const state = entry?.sessionLoading;
        if (!state) return;
        if (entry?.suppressGenericLoadingTimeout) return;
        if (state.timeoutTimer) clearTimeout(state.timeoutTimer);
        const listed = this.sessions?.find(session => session.id === sessionId);
        const target = entry?.deviceViewerTarget
            || (listed ? this._deviceViewerTarget?.(listed.device_id) : null);
        const defaultMs = (target?.derp || target?.network)
            ? Math.max(this._sessionLoadingTimeoutMs, 32000)
            : this._sessionLoadingTimeoutMs;
        const ms = remainingMs ?? defaultMs;
        // Deadline for _pauseUserWaitBudgets: user-wait suspension computes
        // the unspent remainder from it instead of restarting the budget.
        state.timeoutDeadline = this._budgetNow() + ms;
        state.timeoutTimer = setTimeout(() => {
            state.timeoutTimer = null;
            if (!state.active || state.timedOut) return;
            if (entry?.suppressGenericLoadingTimeout) return;
            if (!this._shouldShowSessionLoading(sessionId, entry)) return;
            state.timedOut = true;
            this._appendSessionLoadingStep(sessionId, this._terminalT('overlay_connect_timeout'));
            this._syncSessionLoadingVisibility(sessionId, entry);
            if (entry?.reconnectAttemptActive || this.currentSessionId !== sessionId) {
                // Background sessions do not have a user present to click
                // Retry, so a timed-out attach must always fall into the
                // backoff scheduler instead of silently stalling forever.
                this._failReconnectAttempt(sessionId, entry);
                return;
            }
            if (this.currentSessionId === sessionId) {
                // Initial/manual attach still uses the pre-existing immediate
                // retry path. Backoff is only for reconnect attempts that had
                // already entered the reconnect state machine.
                this._hideOverlay();
                this._detachSession(sessionId);
                this._beginSessionLoading(sessionId, this._terminalT('overlay_retry_connecting'));
                this._attachSession(sessionId);
            }
        }, ms);
    }

    _showSessionLoading(sessionId) {
        const entry = this.terminals?.[sessionId];
        const mode = entry?.sessionLoading?.timedOut ? 'loading-timeout' : 'loading';
        const prefix = mode === 'loading-timeout' ? 'overlay_connect_timeout' : 'overlay_connecting';
        if (entry?.isAcp && entry.acpView) {
            const copy = this._overlayCopyState(prefix);
            this._syncAcpReconnectBar(sessionId, {
                status: mode === 'loading-timeout' ? 'reconnecting' : 'connecting',
                message: copy.title || this._terminalT('reconnecting'),
            });
            return;
        }
        if (this._splitView) {
            this._splitShowStatusOverlay(sessionId, mode, this._overlayCopyState(prefix));
            this._renderSessionLoadingLog(sessionId);
            return;
        }
        if (this.currentSessionId !== sessionId) return;
        // Collapsed reconnect: the user asked for quiet — the capsule carries
        // the hint while the terminal stays interactive.
        if (this._reconnectOverlayCollapsed) return;
        const overlay = document.getElementById('disconnectedOverlay');
        if (!overlay) return;
        if (typeof this._isFilesViewActive === 'function' && this._isFilesViewActive(sessionId)) {
            if (overlay.dataset.mode === 'loading' || overlay.dataset.mode === 'loading-timeout') {
                overlay.style.display = 'none';
                delete overlay.dataset.mode;
            }
            return;
        }
        overlay.style.display = 'flex';
        overlay.dataset.mode = mode;
        this._setOverlayCopy(this._overlayCopyState(prefix));
        this._renderSessionLoadingLog(sessionId);
    }

    _shouldShowSessionLoading(sessionId, entry) {
        if (!sessionId || !entry) return false;
        if (entry.e2eStatus === 'rejected' || entry.ended) return false;
        const wsConnecting = typeof WebSocket !== 'undefined' ? WebSocket.CONNECTING : 0;
        const wsOpen = typeof WebSocket !== 'undefined' ? WebSocket.OPEN : 1;
        if (!entry.ws) return true;
        if (entry.ws.readyState === wsConnecting) return true;
        if (entry.ws.readyState !== wsOpen) return true;
        if (entry.observer?.helloPending) return true;
        if (entry.observer?.resumeResult === 'replay' && entry.observer?.replayDone !== true) return true;
        if (entry.wsConfirmed !== true) return true;
        if (entry.e2eReady !== true || entry.e2eStatus === 'pending') return true;
        if (entry.isAcp) {
            return entry.acpView?.inSnapshot === true;
        }
        const replayPhase = entry.snapshotReplay?.phase;
        if (replayPhase && replayPhase !== 'live' && replayPhase !== 'disposed') return true;
        if (entry.attachSnapshotRefreshInFlight) return true;
        if (entry.attachSnapshotRefreshScheduled) return true;
        if (entry.attachSnapshotRefreshFollowupPending) return true;
        if (entry.attachSnapshotResizeTarget) return true;
        if (entry.needsResizeOnShow && !entry.reconnectAttemptActive) return true;
        return false;
    }

    _syncSessionLoadingVisibility(sessionId, entry = null) {
        const runtimeEntry = entry || this.terminals?.[sessionId];
        if (!runtimeEntry || !runtimeEntry.sessionLoading?.active) return false;
        if (runtimeEntry.e2eStatus === 'rejected' || runtimeEntry.ended) {
            if (runtimeEntry.reconnectAttemptActive) {
                this._finishReconnectAttempt(sessionId, runtimeEntry);
            }
            this._resetSessionLoading(sessionId);
            this._splitClearReconnect?.(sessionId);
            return false;
        }
        if (this._shouldShowSessionLoading(sessionId, runtimeEntry)) {
            if (runtimeEntry.reconnectAttemptActive && !runtimeEntry.reconnectOverlayGraceElapsed) {
                return true;
            }
            this._showSessionLoading(sessionId);
            return true;
        }
        if (this._maybeCompleteReconnectAttempt(sessionId, runtimeEntry)) {
            return false;
        }
        if (runtimeEntry.reconnectAttempt) {
            this._finishReconnectAttempt(sessionId, runtimeEntry);
        }
        this._attachDiag?.(sessionId, 'overlay_hidden', {});
        this._resetSessionLoading(sessionId, { hideOverlay: true });
        return false;
    }

    _sendObserverHello(sessionId, entry, ws, reconnectAttemptId = null) {
        const P = this._Proto;
        const observer = entry.observer || (entry.observer = {});
        observer.helloPending = true;
        observer.replayDone = false;
        observer.resumeResult = 'pending';
        this._logObserverDiagnostic('observer_hello_send', sessionId, entry, {
            helloMode: observer.channelId ? 'resume' : 'fresh',
            reconnectAttemptId,
            wsReadyState: ws?.readyState ?? null,
        });
        this._appendSessionLoadingStep(
            sessionId,
            observer.channelId
                ? this._terminalT('overlay_step_restore_observer')
                : this._terminalT('overlay_step_open_observer'),
        );
        const body = P.ObserverHelloBody.encode(P.ObserverHelloBody.create({
            channelId: observer.channelId || '',
            resumeToken: observer.resumeToken || new Uint8Array(0),
            lastAckedSeq: observer.lastAckedSeq || 0,
            sessionEpochHint: observer.sessionEpochHint || 0,
            keepActiveP2p: !!this._p2p,
            resumeActiveP2p: this._p2p?.isActive(sessionId) === true,
        })).finish();
        this._sendFrame(ws, {
            sid: sessionId,
            type: P.MsgType.TYPE_OBSERVER_HELLO,
        }, body);
        this._syncSessionLoadingVisibility(sessionId, entry);
    }

    _startSessionCrypto(sessionId, entry, ws, reconnectAttemptId = null) {
        this._appendSessionLoadingStep(sessionId, this._terminalT('overlay_step_e2e_auth'));
        (async () => {
            if (entry.ws !== ws) return;
            if (this._shouldIgnoreReconnectOwnedEvent(entry, reconnectAttemptId)) return;
            // r7 R7-1: the duplicate-start guard must cover the SIGNING
            // window too (a pending rekey does not exist yet). The marker
            // binds to the OPERATION (r8 R8-1: {ws}, not a boolean) so it
            // only blocks the SAME connection — a replacement ws takes over
            // freely, and the finally clears by object identity so a stale
            // flow can never remove a newer flow's marker.
            if (entry.cryptoStartInFlight && entry.cryptoStartInFlight.ws === ws) return;
            const cryptoStartOp = { ws };
            entry.cryptoStartInFlight = cryptoStartOp;
            try {
                // r6 R6-1: a duplicate fresh HELLO_ACK must not stack a
                // SECOND rekey onto a connection that already has one in
                // flight — the late attempt would outlive its session.
                if (entry.e2ePendingRekey && entry.e2ePendingRekey.ws === ws) return;
                const sessionBefore = this._e2e?.[sessionId];
                const reconnected = await this._e2eTryReconnect(sessionId, ws);
                if (!reconnected) {
                    if (entry.ws !== ws) return;
                    if (this._shouldIgnoreReconnectOwnedEvent(entry, reconnectAttemptId)) return;
                    // r6 R6-1: the session may have been REPLACED while the
                    // rekey path awaited — the replacement's own flow owns
                    // recovery; tearing it down here would destroy it.
                    if (this._e2e?.[sessionId] !== sessionBefore) return;
                    if (this._e2e?.[sessionId]) this._e2eCleanup(sessionId);
                    await this._e2eStartAuth(sessionId, ws);
                }
            } catch (e) {
                if (entry.ws !== ws) return;
                console.error('E2E: auth startup failed:', e);
                this._e2eReject(sessionId, 'E2E startup failed: ' + (e?.message || e));
            } finally {
                if (entry.cryptoStartInFlight === cryptoStartOp) {
                    entry.cryptoStartInFlight = null;
                }
            }
        })();
    }

    _promoteObserverResumeReady(sessionId, entry, p2pPreserved = false) {
        const observer = entry?.observer;
        if (!entry || !observer) return false;
        if (entry.e2eReady === true && entry.e2eStatus === 'ready') return false;
        if (observer.helloPending) return false;
        if (observer.resumeResult !== 'replay' && observer.resumeResult !== 'snapshot_required') return false;
        if (!this._e2e?.[sessionId]?.currentKey) return false;
        entry.e2eStatus = 'ready';
        entry.e2eReady = true;
        // 2026-09-21 relay loop: a resume can complete with an EMPTY
        // replay (0..0) — no relayed data frame ever arrives to clear an
        // offline latch set on the old node, and the grant's negotiate
        // event then aborted every healthy attempt (omts: connect →
        // resume → grant → disconnected, every 15s). The E2E rekey
        // completing on THIS ws is cryptographic proof the device just
        // answered through the relay — the latch's premise is dead.
        entry.deviceOffline = false;
        // The floating Files panel defers a session switch's list seed until
        // the data plane is ready (see connectTerminal) — this is the
        // observer-resume promote point.
        this._seedActiveFilesPanel?.(sessionId);
        if (this._pendingSessionBootstrapInput?.has(sessionId)) {
            this._scheduleSessionBootstrapInput?.(sessionId, 400);
        }
        delete entry.e2eRejectMsg;
        delete entry.e2eRejectMode;
        delete entry.e2eRejectCopyKey;
        delete entry.e2eRejectDetails;
        this._appendSessionLoadingStep(sessionId, this._terminalT('overlay_step_observer_restored'));
        this._e2eBindStallRecovery?.(sessionId, entry.ws, true);
        if (entry.attachSnapshotRecoveryNeeded === true
            || (entry.isAcp && entry.acpView && (!entry.acpView.hasSettledHistory?.() || entry.acpView.needsHistorySync?.()))) {
            entry.attachSnapshotRecoveryNeeded = false;
            this._scheduleAttachSnapshotRefresh(sessionId, entry, 'observer-replay-recovery');
        }
        this._syncSessionLoadingVisibility(sessionId, entry);
        this._maybeCompleteReconnectAttempt?.(sessionId, entry);
        // F5 (issue #15): a fallback that raced a dead WS kept its
        // unacked tail — the fresh WS can carry it now.
        this._p2p?.replayUnackedOnWs?.(sessionId);
        // #208 §4: E2E-ready is the grant re-query point — the decision
        // needs the device route, which settles after the auth handshake.
        if (!p2pPreserved) this._maybeQueryP2pGrant?.(sessionId);
        return true;
    }

    _relayPathHealth(entry) {
        // A base URL can be balanced across nodes. Keep samples socket-local
        // across sessions unless the relay route pins a particular node.
        const nodeId = entry.relayNodeId || entry.wsNodeId;
        if (!nodeId) return entry.relayPathHealth ??= new RelayPathHealth();
        const route = this._wsUrl('/ws/terminal', nodeId);
        this._relayHealthByRoute ??= new Map();
        const health = this._relayHealthByRoute.get(route) || new RelayPathHealth();
        this._relayHealthByRoute.set(route, health);
        return health;
    }

    _handleObserverHelloAck(sessionId, entry, ws, body, reconnectAttemptId = null) {
        entry.relayNodeId = Number(body.relayNodeId) || null;
        if (body.relayProbe && typeof RelayPathProbe === 'function' && !entry._relayPathProbe) {
            entry._relayPathProbe = new RelayPathProbe((nonce) => {
                if (entry.ws !== ws || ws.readyState !== WebSocket.OPEN
                    || ws.bufferedAmount > 0) return false;
                try {
                    ws.send(this._encodeFrame({
                        sid: sessionId,
                        type: this._Proto.MsgType.TYPE_RELAY_PROBE,
                        reqId: nonce,
                    }, new Uint8Array(0)));
                    return true;
                } catch (_) { return false; }
            }, (ok, rtt) => {
                if (entry.ws !== ws || entry.detaching || entry.ended) return;
                this._attachDiag?.(sessionId, 'relay_path_probe', { ok, rtt });
                if (ok) {
                    this._p2p?.replayUnackedOnWs?.(sessionId);
                    const phase = this._p2p?.state(sessionId)?.phase;
                    if (!entry.deviceOffline && (!phase || phase === 'relay' || phase === 'idle')) {
                        this._maybeQueryP2pGrant?.(sessionId);
                    }
                    this._noteNetworkInputAvailable?.(sessionId, entry);
                } else {
                    this._stallRecoverWs(sessionId, ws, 'probe_timeout');
                }
            }, undefined, (sample) => this._networkDiag?.(sessionId, 'relay_probe', {
                ...sample, bufferedBytes: ws.bufferedAmount,
            }), this._relayPathHealth(entry), () => this._p2pDataPlaneAlive?.(sessionId) ? 8_000 : 0,
            () => entry.ws === ws && ws.readyState === WebSocket.OPEN ? ws.bufferedAmount : 0);
        }
        const observer = entry.observer || (entry.observer = {});
        observer.channelId = body.channelId || '';
        observer.resumeToken = body.resumeToken ? new Uint8Array(body.resumeToken) : new Uint8Array(0);
        observer.connectionEpoch = Number(body.connectionEpoch || 0);
        observer.helloPending = false;
        const resultNum = Number(body.result || 0);
        const observerResumeResult = this._Proto.ObserverResumeResult || {};
        const freshResult = observerResumeResult.OBSERVER_RESUME_RESULT_FRESH
            ?? observerResumeResult.FRESH
            ?? 1;
        const replayResult = observerResumeResult.OBSERVER_RESUME_RESULT_REPLAY
            ?? observerResumeResult.REPLAY
            ?? 2;
        const snapshotRequiredResult = observerResumeResult.OBSERVER_RESUME_RESULT_SNAPSHOT_REQUIRED
            ?? observerResumeResult.SNAPSHOT_REQUIRED
            ?? 3;
        const rejectedResult = observerResumeResult.OBSERVER_RESUME_RESULT_REJECTED
            ?? observerResumeResult.REJECTED
            ?? 4;
        const resumeResultMap = {
            [freshResult]: 'fresh',
            [replayResult]: 'replay',
            [snapshotRequiredResult]: 'snapshot_required',
            [rejectedResult]: 'rejected',
        };
        observer.resumeResult = resumeResultMap[resultNum] || 'fresh';
        this._attachDiag?.(sessionId, 'hello_ack', { resumeResult: observer.resumeResult });
        if (observer.resumeResult === 'fresh' || observer.resumeResult === 'snapshot_required') {
            entry.scheduler?.invalidatePtyGeometry?.();
        }
        observer.replayDone = observer.resumeResult !== 'replay'
            || Number(body.replayToSeq || 0) <= Number(observer.lastAckedSeq || 0);

        if (body.relayProbe !== true) {
            this._networkDiag?.(sessionId, 'relay_probe', { result: 'unsupported' });
        }
        this._noteNetworkInputAvailable?.(sessionId, entry);
        const existingSession = this._e2e?.[sessionId];
        if (body.activeP2pPreserved === true && existingSession?.currentKey
            && this._p2p?.isActive(sessionId)) {
            existingSession.ownerWs = ws;
            entry.wsConfirmed = true;
            clearTimeout(entry.wsConfirmTimer);
            entry.e2eReady = false;
            this._promoteObserverResumeReady(sessionId, entry, true);
            return;
        }
        if (existingSession?.currentKey && observer.resumeResult !== 'fresh' && observer.resumeResult !== 'rejected') {
            existingSession.ownerWs = ws;
            entry.e2eStatus = 'pending';
            entry.e2eReady = false;
            this._appendSessionLoadingStep(
                sessionId,
                observer.resumeResult === 'snapshot_required'
                    ? this._terminalT('overlay_step_observer_resume_snapshot')
                    : this._terminalT('overlay_step_observer_restored'),
            );
            if (observer.resumeResult === 'snapshot_required') {
                this._scheduleAttachSnapshotRefresh(sessionId, entry, 'observer-resume-snapshot');
                this._armSnapshotRecoveryWatchdog(sessionId, entry);
            }
            this._syncSessionLoadingVisibility(sessionId, entry);
            return;
        }

        entry.e2eReady = false;
        entry.e2eStatus = 'pending';
        this._startSessionCrypto(sessionId, entry, ws, reconnectAttemptId);
    }

    // 快照恢复看门狗预算回满:只在「恢复真正完成」的路径调用(V2
    // Applied / 有效 PartialShown / legacy replay 完成——二轮 review P2:
    // promote 发生在 heartbeat 阶段、早于快照落屏,在那清零会把还没落屏
    // 的恢复当成已完成,提前补满预算)。resets 跨断线周期累计会让一次
    // 4 连击永久吃掉硬重置手段。
    _refillSnapshotRecoveryBudget(entry) {
        if (entry && entry.snapshotRecoveryResets) entry.snapshotRecoveryResets = 0;
    }

    // snapshot_required 恢复看门狗(2026-08-22 prod 事故):resume 要求全量
    // 快照恢复,但该链路可能死锁 —— 冻结期间其他消费者(omtc attach/另一
    // 观察者)触发 key 接管,页面旧 key 失效后 re-auth 的 AUTH_REPLY 又被
    // AUTH replay guard 在竞态中误杀,页面永远无法解密 → ack 永不前进 →
    // 无限 snapshot_required 循环(页面开着但会话永远恢复不了)。
    // 停滞超阈值即硬重置:清 E2E 会话(失效 key 一并清除,guard 对无 key
    // 会话放行 re-auth)与 observer 信道状态,重开 WS 走 fresh hello 全量
    // 恢复。上限 3 次;超限后转软重置(拆通道+交还常规重连循环,永不放弃)
    // —— 2026-11-09 安卓后台恢复死锁:旧实现超限即裸 return,ws/timer 双
    // 空后没有任何路径再调度恢复,sessionLoading 永久挂「重连中」(真机
    // 取证:resets=4 + ws=null + reconnectTimer=false + 零 TCP socket)。
    _armSnapshotRecoveryWatchdog(sessionId, entry) {
        if (entry.snapshotRecoveryTimer) clearTimeout(entry.snapshotRecoveryTimer);
        // 无 WS 不武装(r3 review P1):snapshot_required 来自一次 WS 上的
        // resume 应答,ws 为空说明没有可归属的连接——此时武装会在「attempt
        // 超时清空 ws→重连 timer 已排」的窗口里被旧回调误杀有效重连。
        if (!entry.ws) return;
        const ackAtArm = Number(entry.observer?.lastAckedSeq || 0);
        // 代次绑定(二轮 review P1):arm 时的 WS 即本看门狗的归属。fire
        // 时若 entry.ws 已被替换(含变回 null——新周期自己的机器正在
        // 负责),恢复责任属于那个连接,旧回调不得拆新连接/清有效 timer。
        const armedWs = entry.ws;
        entry.snapshotRecoveryTimer = setTimeout(() => {
            entry.snapshotRecoveryTimer = null;
            const live = this.terminals?.[sessionId];
            if (live !== entry || entry.e2eReady) return; // 已恢复或会话已换
            if (entry.ws !== armedWs) return; // 新连接/新周期已接管
            if (entry.observer?.resumeResult !== 'snapshot_required') return;
            if (Number(entry.observer?.lastAckedSeq || 0) > ackAtArm) return; // 恢复有进展
            entry.snapshotRecoveryResets = (entry.snapshotRecoveryResets || 0) + 1;
            this._logObserverDiagnostic?.('snapshot_recovery_reset', sessionId, entry, {
                ackedSeq: ackAtArm,
                resets: entry.snapshotRecoveryResets,
                soft: entry.snapshotRecoveryResets > 3,
                p2pPhase: this._p2p && this._p2p.state
                    ? (this._p2p.state(sessionId)?.phase ?? null) : null,
                dlActive: entry._p2pDownlink?.active ?? null,
            });
            // 重入保护(二轮 review P2):P2P close 会同步走
            // onStateChange→_p2pRecheckDisconnectedUi→abort/调度,把本
            // 切换段自己的动作重入掉(密钥被顺带清掉、双份调度)。与
            // _detachSession 同款 detaching 语义:切换期间两者静默。
            entry.detaching = true;
            try {
                if (entry.snapshotRecoveryResets > 3) {
                    // 软重置:硬重置三轮已证明不收敛,继续清 E2E/observer
                    // 只会制造重置风暴。拆掉可能僵尸的 P2P 通道(僵尸
                    // active 会让 _startReconnectAttempt 跳过 attempt 超时
                    // 武装,恢复失去限时责任方)与当前 WS,交还常规重连
                    // 循环(15s 节奏、前台后台永远重试)。保留 E2E 密钥。
                    if (this._p2p) this._p2p.close(sessionId);
                    this._clearReconnectAttemptTimers(entry);
                    if (entry.reconnectTimer) {
                        clearTimeout(entry.reconnectTimer);
                        entry.reconnectTimer = null;
                    }
                    clearTimeout(entry.wsConfirmTimer);
                    entry.wsConfirmTimer = null;
                    const staleWs = entry.ws;
                    entry._relayPathProbe?.stop();
                    entry._relayPathProbe = null;
                    entry.ws = null;
                    if (staleWs) {
                        try {
                            staleWs.onopen = null;
                            staleWs.onmessage = null;
                            staleWs.onclose = null;
                            staleWs.close();
                        } catch (e) { /* already closing */ }
                    }
                } else {
                    // 硬重置:清 E2E 会话(失效 key 一并清除,guard 对无 key
                    // 会话放行 re-auth)与 observer 信道状态,走 fresh hello
                    // 全量恢复。
                    this._e2eCleanup?.(sessionId);
                    entry.observer = {};
                    const staleWs = entry.ws;
                    entry._relayPathProbe?.stop();
                    entry._relayPathProbe = null;
                    entry.ws = null;
                    if (staleWs) {
                        try {
                            staleWs.onopen = null;
                            staleWs.onmessage = null;
                            staleWs.onclose = null;
                            staleWs.close();
                        } catch (e) { /* already closing */ }
                    }
                    entry.reconnectAttemptActive = false;
                    // Timer 所有权:裸 `= null` 会留下已排队的回调句柄悬挂
                    // (旧回调可在新连接建立后触发,干扰新一轮恢复)。
                    if (entry.reconnectTimer) {
                        clearTimeout(entry.reconnectTimer);
                        entry.reconnectTimer = null;
                    }
                    this._clearReconnectAttemptTimers(entry);
                    clearTimeout(entry.wsConfirmTimer);
                    entry.wsConfirmTimer = null;
                    // gitea#8 round-3 N04: this recovery swap suppresses
                    // onclose like moved — void the V2 generation explicitly.
                    entry.snapshotV2?.noteConnectionLost?.();
                    entry.snapshotV2?.markDirty?.('watchdog-recovery');
                    // 新连接必须带着限时责任方出发(二轮 review P1):裸
                    // _openSessionWS 不启动 attempt,一旦新 WS 卡在
                    // helloPending 且 suppressGenericLoadingTimeout 生效,
                    // 没有任何超时会接管。先开 attempt(15s 超时,abort 后
                    // 自动重排),再开 WS。
                    this._startReconnectAttempt(sessionId, entry);
                    this._openSessionWS(sessionId);
                    entry.detaching = false;
                    return;
                }
            } finally {
                entry.detaching = false;
            }
            // —— 软重置收尾(detaching 已解除,这里才允许调度)——
            this._scheduleReconnect(sessionId);
            if (this.currentSessionId === sessionId || this._splitPane?.(sessionId)) {
                this._showReconnectPrompt(sessionId);
            }
            // 兜底一次性评估(二轮 review P1):只接管「无任何恢复责任
            // 方」的终态(ws 空 + 无 timer + 无 attempt——真机死锁形态),
            // 不碰进行中的恢复;一次性,不自我续期。
            entry.snapshotRecoveryTimer = setTimeout(() => {
                entry.snapshotRecoveryTimer = null;
                if (this.terminals?.[sessionId] !== entry || entry.e2eReady) return;
                if (entry.ws || entry.reconnectTimer
                    || entry.reconnectAttemptActive === true) return;
                this._scheduleReconnect(sessionId);
            }, 60000);
        }, 15000);
    }

    _handleObserverReplayDone(sessionId, entry, body) {
        const observer = entry?.observer;
        if (!observer) return;
        if (observer.channelId && body.channelId && observer.channelId !== body.channelId) return;
        if (observer.connectionEpoch && Number(body.connectionEpoch || 0) !== Number(observer.connectionEpoch)) return;
        observer.replayDone = true;
        this._networkDiag?.(sessionId, 'replay_done');
        this._noteNetworkInputAvailable?.(sessionId, entry);
        // 回满预算仅当没有在途快照(r3 review P2):snapshot_pending 说明
        // 恢复还没完成,replayDone 只代表 replay 流本身结束。
        const replayPending = entry.snapshotReplay
            && entry.snapshotReplay.phase === 'snapshot_pending';
        if (!replayPending) this._refillSnapshotRecoveryBudget?.(entry);
        observer.lastAckedSeq = Math.max(
            Number(observer.lastAckedSeq || 0),
            Number(body.ackedSeq || 0),
        );
        this._syncSessionLoadingVisibility(sessionId, entry);
        this._maybeCompleteReconnectAttempt?.(sessionId, entry);
    }

    // ── #208 P2P data plane (viewer side) ────────────────────────────
    //
    // One decrypt/dispatch path, two producers (§5.2): WS binary frames
    // and P2P channel frames both end in _handleEncryptedFrame with a
    // `source` tag. Observer ring acks describe the WS stream ONLY; the
    // stall detector bumps on both.

    _handleEncryptedFrame(sessionId, entry, ws, reconnectAttemptId,
        header, hdrBytes, body, typeNum, source, channelAlive = null) {
        const P = this._Proto;
        const session = this._e2e?.[sessionId];
        const key = session?.currentKey;
        if (!key || !session.receive || header.sid !== sessionId) return;
        const ownsFrame = () => this.terminals?.[sessionId] === entry
            && this._e2e?.[sessionId] === session && session.currentKey === key
            && (source === 'p2p' ? channelAlive() : entry.ws === ws && session.ownerWs === ws
                && !this._shouldIgnoreReconnectOwnedEvent(entry, reconnectAttemptId));
        if (!ownsFrame()) return;

        // Batch 3b (§5.1): the contiguous gate + commit worker is reusable
        // so DRAINED staged frames (which became contiguous after a later
        // commit or an attested hole) re-enter the SAME queue chain and run
        // the identical decrypt/commit/dispatch path.
        const runFrame = async (f) => {
            const { header, hdrBytes, body, typeNum, ws, source, session, ownsFrame } = f;
            if (!ownsFrame()) return;
            const nonce = this._e2eBuildNonce(header.senderId, header.seq);
            if (body.length < 28 || !nonce.every((byte, index) => body[index] === byte)) return;
            try {
                // Batch 3b (§5.1): contiguous gate for omtc's downlink
                // stream (sender 0) once 3b was negotiated. Out-of-order
                // frames are STAGED (bounded) and the ack stays pinned
                // below the gap — that withheld ack is what makes omtc
                // replay its unacked log. A drained frame re-runs the gate
                // and now passes ('commit').
                const dl = entry._p2pDownlink;
                const gated = Boolean(dl && dl.active && Number(header.senderId) === 0);
                // Codex round 2: addressed control frames must not wait
                // behind a hole. A TYPE_P2P_SIGNAL reply is never delivered
                // to this viewer at all (omtc attests its seq instead), and
                // a HEARTBEAT may CARRY that attestation — staging the
                // content would deadlock the staging buffer on the very
                // record that un-stages it. So the CONTENT is decrypted and
                // dispatched in place. Codex round 6: the SEQ joins the
                // contiguous sequence as an ATTESTED HOLE, not a staged
                // marker — attestHoles folds it when the frontier reaches
                // it, which cannot rewind lastSeen, cannot double-dispatch
                // from the staging queue, and consumes no staging capacity.
                const bypassGate = gated
                    && (typeNum === P.MsgType.TYPE_P2P_SIGNAL
                        || typeNum === P.MsgType.TYPE_VIEWER_P2P_ACK
                        || typeNum === P.MsgType.TYPE_HEARTBEAT);
                if (gated && !bypassGate) {
                    const verdict = dl.gate(Number(header.seq));
                    if (verdict === 'dup') return;
                    if (verdict === 'stage') {
                        f.bytes = hdrBytes.length + body.length;
                        dl.stage(Number(header.seq), f);
                        return;
                    }
                } else if (bypassGate) {
                    const verdict = dl.gate(Number(header.seq));
                    if (verdict === 'dup') return;
                    if (verdict === 'stage' && dl.hasPendingSeq(Number(header.seq))) {
                        return; // duplicate carrier — already staged/attested
                    }
                }
                // Codex round 5/6: settle a bypassed carrier AFTER its
                // content is dispatched. The LIVE gate decides (its own
                // attestation may have folded the hole right in front of
                // it): contiguous → commit the anti-replay seq and advance;
                // still behind a hole → attest this seq so the frontier
                // folds onto it — no staging, no marker, no rewind.
                const settleCarrier = () => {
                    if (!bypassGate || !ownsFrame()) return;
                    if (dl.gate(Number(header.seq)) === 'commit') {
                        this._e2eCommitSeq(session, header.senderId, header.seq);
                        const drained = dl.advance(Number(header.seq));
                        for (const item of drained) {
                            entry._recvQueue = (entry._recvQueue || Promise.resolve())
                                .then(() => runFrame(item));
                        }
                    } else {
                        dl.attestHoles([Number(header.seq)]);
                    }
                };
                // Replay protection: check seq
                if (!this._e2eCheckSeq(session, header.senderId, header.seq)) {
                    console.warn('E2E: dropping replayed frame for', sessionId);
                    return;
                }
                const plain = await this._e2eDecrypt(session, hdrBytes, body);
                if (!ownsFrame()) return;
                // #208 §5.1 gap detection: the seq counter is dense, so a
                // jump past lastSeen+1 means frames were lost on the data
                // path (channel death window). Online recovery = one
                // TYPE_REFRESH (snapshot pull) — throttled so a burst of
                // gaps triggers exactly one. Review: relay-only sessions
                // never opted into the dense-seq contract, so the WS source
                // only checks gaps for sessions that entered a grant round
                // (state survives fallback as phase='relay').
                // Batch 3b: under the contiguous gate a gap is NOT loss —
                // the frame is staged and the withheld ack drives omtc's
                // replay; a REFRESH here would pull a snapshot that cannot
                // recover file frames anyway. Staging overflow (not the
                // gap itself) requests the refresh.
                if (!gated
                    && (source === 'p2p' || (this._p2p && this._p2p.state(sessionId)))) {
                    const lastSeen = session.receive.lastSeen.get(header.senderId);
                    if (lastSeen !== undefined && header.seq > lastSeen + 1) {
                        this._p2pRequestRefresh(sessionId, entry);
                    }
                }
                // Codex round 6: a bypassed carrier commits its anti-replay
                // seq in settleCarrier (after dispatch, at the live frontier)
                // — never here, so lastSeen never outruns the watermark and
                // a late business frame below the carrier's seq survives the
                // dedup.
                if (!bypassGate) {
                    this._e2eCommitSeq(session, header.senderId, header.seq);
                }
                // Batch 3b: the commit advances the contiguous frontier and
                // may free staged frames — chain them onto the SAME queue
                // (entry._recvQueue) so order is preserved end to end. For
                // bypassed control frames the advance happens AFTER the
                // dispatch below: an aux heartbeat must apply its attestation
                // first so the frontier can jump onto this seq.
                // F13 (issue #15): the LIVE gate decides at commit time,
                // exactly like settleCarrier above — the gate may have
                // ACTIVATED while this frame was decrypting (channel Open
                // raced the await). Committing on the stale snapshot would
                // leave this seq OUTSIDE the gate's frontier (lastSeen moved,
                // content delivered): the gate then waits on a hole at
                // exactly this seq while omtc's replay of it dies on the
                // anti-replay check — an unhealable hole. If the gate is
                // live and this seq is its exact next, advance() folds it
                // in; any other seq is refused by advance() itself and the
                // replay path owns it.
                const gateAtCommit = !bypassGate
                    && dl && dl.active && Number(header.senderId) === 0;
                if (gateAtCommit) {
                    dl.noteBytes((hdrBytes ? hdrBytes.length : 0) + (body ? body.length : 0));
                    const drained = dl.advance(Number(header.seq));
                    for (const item of drained) {
                        entry._recvQueue = (entry._recvQueue || Promise.resolve())
                            .then(() => runFrame(item));
                    }
                }

                // Liveness: a successfully decrypted E2E frame
                // (including heartbeat) proves the client is alive.
                // NEVER bump on plaintext server-control frames —
                // that would let a compromised omts silence the
                // stall detector (and thus the silent-recovery
                // ws-recycle) by forging disconnect events.
                this.stallDetector.bump(sessionId);
                // Multi-node (#197 §3.2): a real decrypted frame
                // means the data plane is genuinely established —
                // reset the moved-hop guard here (not on open),
                // and stand down the node re-query.
                entry.movedHops = 0;
                if (source === 'ws') entry._relayPathProbe?.noteInbound();
                if (source === 'ws' && entry.relayOfflineWait === ws) {
                    entry.relayOfflineWait = null;
                    entry.deviceOffline = false;
                    this._cancelPendingOfflineOverlay?.(entry);
                }
                if (source === 'ws' && (entry.nodeRequeryTimer || entry.nodeRequeryDelayTimer)) {
                    this._stopNodeRequery(entry);
                }
                // Relay-first settle clock: the first decrypted frame the
                // session received over the WS proves the relay lane is
                // live (snapshot, heartbeat or output all count). Hidden
                // periods do not count — the foreground resume restarts
                // the clock.
                if (source === 'ws' && entry && !entry._p2pRelayFrameAt
                    && !this._p2pBackgroundSuspended) {
                    entry._p2pRelayFrameAt = Date.now();
                }
                this._promoteObserverResumeReady(sessionId, entry);
                const diagnostics = window.__omtNetworkDiagnostics;
                if (diagnostics) {
                    const transport = source === 'ws' ? 'ws' : this._p2p?.transport?.(sessionId) || 'p2p';
                    const frameKind = typeNum === P.MsgType.TYPE_HEARTBEAT ? 'heartbeat'
                        : typeNum === P.MsgType.TYPE_OUTPUT ? 'output'
                            : typeNum === P.MsgType.TYPE_SNAPSHOT || typeNum === P.MsgType.TYPE_SNAPSHOT_V2
                                ? 'snapshot' : 'other';
                    diagnostics.recordOnce('first_frame', sessionId, { transport, frameKind });
                    if (frameKind === 'heartbeat') diagnostics.recordOnce('first_heartbeat', sessionId, { transport });
                    if (frameKind === 'output' && (
                        source !== 'ws' || entry.observer?.resumeResult !== 'replay' || entry.observer.replayDone
                    )) diagnostics.recordOnce('first_output', sessionId, { transport });
                }

                // Absorb TypeHeartbeat: it's already served its
                // purpose (the bump above). Do not forward to the
                // terminal — heartbeats have no user-visible body.
                // Batch 3b (§5.1): unless it carries the downlink
                // bookkeeping record — attested SIGNAL holes let the
                // contiguous frontier jump; the encrypted snapshot
                // boundary applies the kv=0 BEGIN's deferred cursor.
                // viewer=0 is a broadcast record — every 3b viewer of the
                // session applies it (the snapshot boundary); viewer>0
                // targets one viewer's watermark (attested holes).
                if (typeNum === P.MsgType.TYPE_HEARTBEAT) {
                    if (plain.length > 0) {
                        try {
                            const hb = P.HeartbeatBody.decode(plain);
                            const aux = hb.downlinkAux;
                            if (aux
                                && dl && dl.active
                                && (!Number(aux.viewer)
                                    || Number(aux.viewer) === Number(session.senderId))) {
                                if (aux.snapshotBegin) {
                                    // Codex round 6: duplicates of this
                                    // carrier are dropped by the gate +
                                    // hasPendingSeq checks above, so the
                                    // boundary applies exactly once per seq.
                                    this._p2pDownlinkSnapshotBoundary(
                                        sessionId, entry,
                                        dl.takePendingCursor() || '0,0',
                                        source);
                                }
                                const holes = Array.from(aux.skippedSeqs || []);
                                if (holes.length > 0) {
                                    const drained = dl.attestHoles(holes.map(Number));
                                    for (const item of drained) {
                                        entry._recvQueue = (entry._recvQueue || Promise.resolve())
                                            .then(() => runFrame(item));
                                    }
                                }
                            }
                        } catch (e) { /* body was not a HeartbeatBody */ }
                    }
                    // Bypassed heartbeat: settle its seq against the live
                    // frontier (its own attestation above may have folded
                    // the hole right in front of it — codex round 5).
                    settleCarrier();
                    return;
                }

                // STATUS countersign: use encrypted body values over header
                if (typeNum === P.MsgType.TYPE_STATUS && plain.length > 0) {
                    try {
                        const statusBody = P.StatusBody.decode(plain);
                        if (statusBody.status !== header.status || statusBody.exitCode !== header.exitCode) {
                            console.error('STATUS tampering detected! Using encrypted body values. header.status=' + header.status +
                                ' body.status=' + statusBody.status);
                            header.status = statusBody.status;
                            header.exitCode = statusBody.exitCode;
                        }
                    } catch (e) {
                        // StatusBody decode may fail if body is empty — not an error
                    }
                }

                if (typeNum === P.MsgType.TYPE_VIEWER_STATUS) {
                    const status = P.StatusBody.decode(plain);
                    header.type = P.MsgType.TYPE_STATUS;
                    header.status = status.status;
                    header.exitCode = status.exitCode;
                } else if (typeNum === P.MsgType.TYPE_VIEWER_SNAPSHOT_BEGIN) {
                    header.type = P.MsgType.TYPE_SNAPSHOT_BEGIN;
                } else if (typeNum === P.MsgType.TYPE_VIEWER_P2P_ACK) {
                    const ack = P.ViewerP2pAckBody.decode(plain);
                    this._p2p?.handleAck(sessionId, Number(ack.watermark || 0),
                        Array.from(ack.abandoned || [], Number), ack.reset === true);
                }
                if (typeNum !== P.MsgType.TYPE_VIEWER_P2P_ACK) {
                    const msg = this._decodeMessageBody(header, plain);
                    // Transport provenance: channel delivery cannot prove relay liveness.
                    if (source === 'p2p') msg._viaP2p = true;
                    this._processTerminalMessage(sessionId, msg, entry);
                }
                // Bypassed control frame (TYPE_P2P_SIGNAL): settle its seq
                // against the live frontier.
                settleCarrier();
                // §5.2: observer ring acks describe the WS stream only —
                // channel-delivered seqs never ack the ring.
                if (source === 'ws' && ownsFrame()) {
                    this._ackObserverFrameSeq(sessionId, entry, ws, header.seq);
                }
            } catch (e) {
                if (ownsFrame()) console.warn('E2E decrypt error:', e);
            }
        };
        const process = () => runFrame({ header, hdrBytes, body, typeNum, ws, source, session, ownsFrame });
        entry._recvQueue = (entry._recvQueue || Promise.resolve()).then(process);
    }

    // ── batch 3b (#210 §5.1): downlink flow-control helpers ──

    /** Per-entry contiguous-gate tracker (lazy — only 3b sessions get one
     * with content; the ctor is a no-op until activate()). */
    _p2pDownlinkTracker(sessionId, entry) {
        if (!entry) return null;
        if (!entry._p2pDownlink) {
            const Ctor = window.__omtP2pDownlink && window.__omtP2pDownlink.P2pDownlink;
            if (!Ctor) return null;
            entry._p2pDownlink = new Ctor(sessionId, {
                sendAck: (watermark) => this._sendDownlinkAck(sessionId, entry, watermark),
                onOverflow: () => this._p2pRequestRefresh(sessionId, entry),
            });
        }
        return entry._p2pDownlink;
    }

    /** omtc's SIGNAL answer accepted the 3b semantics — record the
     * negotiated base (omtc's current per-session downlink seq) and
     * create the tracker, but do NOT gate yet: the channel is not open,
     * and relay-mode frames carry holes the staging buffer cannot heal
     * (codex round 2). A LEGACY answer never calls this — so a session
     * whose omtc stayed legacy never gets a tracker and never gates. */
    _p2pDownlinkArm(sessionId, base) {
        const entry = this.terminals && this.terminals[sessionId];
        const dl = this._p2pDownlinkTracker(sessionId, entry);
        if (!dl) return;
        dl._armed3b = true;
        dl._negotiatedBase = Number(base || 0);
    }

    /** The channel is now the ACTIVE transport — gate on, seeded at the
     * negotiated base: everything below it reached the viewer via the
     * attach snapshot or the relay history (codex round 3 — a viewer
     * joining a session with a high seq counter must not inherit a
     * permanent unhealable hole). Codex round 4: the seed never sits below
     * what the anti-replay layer already consumed (frames the viewer took
     * via the relay between the SIGNAL answer and this Open — omtc's
     * `downlink_base` is its NEXT send seq, so answer→Open traffic would
     * otherwise leave an unhealable hole at exactly that seq), and a
     * re-assert of an already-active phase must not rewind a live
     * watermark. */
    _p2pDownlinkActivate(sessionId) {
        const entry = this.terminals && this.terminals[sessionId];
        const dl = entry && entry._p2pDownlink;
        if (!dl || !dl._armed3b) return; // legacy answer: never gate
        if (dl.active) return;           // idempotent phase re-assert
        // F13/impl-review R1: the activation must SERIALIZE behind the
        // receive queue. A frame that entered runFrame before Open holds
        // the legacy snapshot (no gate) and commits its seq + content
        // while the gate is still down — activating in place would seed
        // the frontier BELOW that seq and strand it as an unhealable hole
        // (the replay dies on the anti-replay check). Running the
        // activation at the queue tail reads lastSeen AFTER every
        // in-flight commit, so the seed covers them; the commit-time
        // gateAtCommit re-check folds the symmetric race the other way.
        // Verify round: the queued task is EPOCH-TAGGED — a fallback's
        // deactivate() bumps the epoch AND disarms, so a stale task can
        // never re-open a gate the fallback closed (relay frames would
        // then be staged behind a hole that will not heal).
        //
        // Round-2 review: Open and the phase flip both call this, so TWO
        // tasks used to queue back-to-back; the second bumped the epoch and
        // the first exited, letting the (later, higher) seed win. One
        // queued activation per attempt is enough — it reads lastSeen when
        // it RUNS, so it always seeds at the newest committed frontier.
        if (dl._activationQueued) return;
        dl._activationQueued = true;
        dl._activateEpoch = (dl._activateEpoch || 0) + 1;
        const myEpoch = dl._activateEpoch;
        entry._recvQueue = (entry._recvQueue || Promise.resolve()).then(() => {
            if (dl._activateEpoch === myEpoch) dl._activationQueued = false;
            if (dl.active || !dl._armed3b || dl._activateEpoch !== myEpoch) {
                return; // superseded: disarmed, or a newer activation owns it
            }
            dl.activate(Math.max(dl._negotiatedBase || 0,
                Number(this._e2e?.[sessionId]?.receive?.lastSeen.get(0)) || 0));
        });
    }

    /** The transport left the active phase (negotiating / fallback /
     * closed) — gate off; legacy receive semantics apply until the
     * channel is active again. Codex round 5: the capability state dies
     * with the negotiation — a subsequent LEGACY answer (no Arm) must not
     * inherit the previous epoch's _armed3b and gate anyway.
     * Verify round: the epoch bump also voids any QUEUED activation from
     * the dying negotiation (it must not re-open the gate after us). */
    _p2pDownlinkDeactivate(sessionId) {
        const entry = this.terminals && this.terminals[sessionId];
        const dl = entry && entry._p2pDownlink;
        if (!dl) return;
        dl._activateEpoch = (dl._activateEpoch || 0) + 1;
        dl._activationQueued = false;
        dl.deactivate();
        dl._armed3b = false;
        dl._negotiatedBase = 0;
    }

    /** TYPE_P2P_ACK: header-only Class B over the WS — the contiguous
     * watermark of omtc's downlink stream (sender 0). */
    _sendDownlinkAck(sessionId, entry, watermark) {
        const ws = entry && entry.ws;
        if (!ws || ws.readyState !== WebSocket.OPEN) return;
        const session = this._e2e?.[sessionId];
        if (!session || !session.senderId) return;
        const P = this._Proto;
        if (entry.deviceViewerTarget?.relay) {
            this._sendFrame(ws, { sid: sessionId, type: P.MsgType.TYPE_VIEWER_P2P_ACK },
                P.ViewerP2pAckBody.encode({ watermark: Number(watermark || 0) }).finish());
            return;
        }
        this._sendFrame(ws, {
            sid: sessionId,
            type: P.MsgType.TYPE_P2P_ACK,
            senderId: Number(session.senderId),
            seq: Number(watermark || 0),
        }, new Uint8Array(0));
    }

    /** The encrypted snapshot boundary (aux heartbeat) — runs the real
     * snapshot_begin semantics with the cursor the kv=0 BEGIN deferred.
     * _fromBoundary skips the 3b deferral branch: re-entering it would
     * just re-defer the cursor and the snapshot would never start
     * (codex round 2). */
    _p2pDownlinkSnapshotBoundary(sessionId, entry, cursor, source = 'p2p') {
        this._processTerminalMessage(sessionId, {
            type: 'snapshot_begin',
            session_id: sessionId,
            data: cursor,
            _fromBoundary: true,
            _viaP2p: source === 'p2p',
        }, entry);
    }

    /**
     * May this SNAPSHOT_BEGIN start a transaction now?
     *
     * The encrypted boundary (`_fromBoundary`) is already deduped by the
     * contiguous gate (each boundary carries a seq; two carriers sending
     * the same boundary produce exactly one commit), so every distinct
     * boundary IS a distinct snapshot — fan-out duplicates never reach
     * here twice, and dropping one would strand its body in the previous
     * transaction's buffer (or in live output).
     *
     * Unsequenced raw BEGINs (legacy / non-3b fan-out) cannot be told
     * apart by seq: the same logical snapshot arrives once per carrier.
     * While a transaction is in flight, only the carrier that started it
     * may restart it; a cross-carrier copy is the duplicate. A settled
     * replay accepts either carrier's next snapshot.
     */
    _snapshotBeginAllowed(entry, msg) {
        if (msg._fromBoundary) return true;
        const source = msg._viaP2p ? 'p2p' : 'ws';
        const phase = entry.snapshotReplay?.phase;
        if ((phase === 'snapshot_pending' || phase === 'snapshot_writing')
            && entry._snapshotBeginSource
            && entry._snapshotBeginSource !== source) {
            return false;
        }
        entry._snapshotBeginSource = source;
        return true;
    }

    /** Ciphertext frame from the P2P channel — parse and route like WS. */
    _handleP2pFrameBytes(sessionId, bytes, channelAlive) {
        const entry = this.terminals && this.terminals[sessionId];
        // acceptsFrames, not isActive: during a relay-first dwell omtc may
        // start fan-out at Open+dwell+margin while the viewer's own switch
        // timer is still pending (throttled tabs overshoot the margin);
        // dropping those frames would leave a seq gap the gate cannot heal.
        const session = this._e2e?.[sessionId];
        const key = session?.currentKey;
        if (!entry || !key || !channelAlive()) return;
        try {
            const buf = bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes);
            if (buf.length < 2) return;
            const hdrLen = (buf[0] << 8) | buf[1];
            if (2 + hdrLen > buf.length) return;
            const P = this._Proto;
            const header = P.Header.decode(buf.subarray(2, 2 + hdrLen));
            if (entry.wireSessionId) {
                if (header.sid !== entry.wireSessionId) return;
                header.sid = sessionId;
            }
            if (entry.deviceViewerTarget && !header.kv) return;
            const typeNum = header.type;
            if (header.kv > 0) {
                this._handleEncryptedFrame(sessionId, entry, entry.ws, null,
                    header, buf.subarray(2, 2 + hdrLen), buf.subarray(2 + hdrLen),
                    typeNum, 'p2p', channelAlive);
                return;
            }
            // Path-coupled kv=0 frames (omtc's SNAPSHOT_BEGIN keeps
            // BEGIN→chunks ordered on the data path, §5.1). Review: queue
            // it on the same _recvQueue as the kv>0 chunks — a synchronous
            // dispatch here let an already-queued chunk overtake its BEGIN.
            if (typeNum === P.MsgType.TYPE_SNAPSHOT_BEGIN) {
                const msg = this._decodeMessageBody(header, new Uint8Array(0));
                msg._viaP2p = true;
                entry._recvQueue = (entry._recvQueue || Promise.resolve()).then(() => {
                    if (this.terminals?.[sessionId] === entry && this._e2e?.[sessionId] === session
                        && session.currentKey === key && channelAlive()) {
                        this._processTerminalMessage(sessionId, msg, entry);
                    }
                }).catch(() => {});
            }
        } catch (e) {
            console.warn('p2p frame parse error:', e);
        }
    }

    /** Throttled online recovery for channel-path gaps (§5.1). */
    _p2pRequestRefresh(sessionId, entry) {
        if (entry.isAcp) {
            entry.acpView.scheduleHistorySync();
            return;
        }
        // gitea#8: a downlink gap is delivery loss — the V2 dirty
        // generation advances FIRST so a mid-delivery transaction is
        // voided. Round-2 R06: this accounting must live OUTSIDE the
        // request rate limit — a second gap inside the 2s window is still
        // a NEW loss even while a refresh request is throttled.
        entry.snapshotV2?.markDirty?.('p2p-gap');
        if (!entry._p2pRefreshTimer) {
            entry._p2pRefreshTimer = setTimeout(() => {
                entry._p2pRefreshTimer = null;
            }, 2000);
            console.log('p2p: seq gap detected — requesting snapshot refresh');
            const ws = entry.ws;
            if (ws && ws.readyState === WebSocket.OPEN) {
                const v2Outcome = this._snapshotV2TryRequest?.(sessionId, entry, 'p2p-gap');
                if (v2Outcome !== 'v2' && v2Outcome !== 'v2-parked') {
                    this._sendFrame(ws, {
                        sid: sessionId,
                        type: this._Proto.MsgType.TYPE_REFRESH,
                    }, new Uint8Array(0));
                }
            }
        }
    }

    /**
     * Decode the grant's relay-policy word (relay allowlist §5). Zero means
     * "no policy expressed" — a pre-allowlist server — and keeps the fallback
     * allowed; bit0 carries the permission when a policy is present.
     */
    _p2pRelayAllowedFromFlags(flags) {
        const word = Number(flags || 0);
        if (word === 0) return true;
        return (word & 1) !== 0;
    }

    /** TYPE_P2P_GRANT arrived (Class B header-only). */
    _handleP2pGrant(sessionId, header) {
        if (!this._p2p) return;
        if (!this._p2pAllowedForSession(sessionId)) return;
        // 移动端后台暂停:丢弃在飞 grant 的消费(后台协商只会留僵尸通道;
        // 前台恢复的 visibilitychange 会开新 grant 轮)。
        if (this._p2pBackgroundSuspended && this._p2pOnMobileShell?.()) return;
        const status = header.status || 'defer';
        const grant = {
            status,
            stunAddr: header.name || '',
            // Relay allowlist §5: policy_flags 0 = no policy expressed (a
            // pre-allowlist server) → the fallback stays allowed.
            relayAllowed: this._p2pRelayAllowedFromFlags(header.policyFlags || 0),
        };
        // Relay-first (2026-11-22): with the relay available, park the grant
        // until the attach snapshot has settled. Querying early is still
        // right (it tells relay-denied viewers immediately), but negotiating
        // against a half-attached session is what put ICE/STUN/path flips on
        // the critical path. relay-denied grants bypass the gate: direct is
        // the only input path.
        const entry = this.terminals && this.terminals[sessionId];
        if (status === 'grant' && grant.relayAllowed
            && entry && this.p2pRelayFirstForSession(sessionId)
            && !this._p2pAttachSettled(sessionId, entry)) {
            entry._p2pPendingGrant = { grant, ws: entry.ws, at: Date.now() };
            // Park the NEGOTIATION, never the policy: relayAllowed drives
            // the input gate live, so a flip denied → allowed must reopen
            // the relay for input while this grant waits for the attach.
            this._p2p.noteRelayPolicy?.(sessionId, grant.relayAllowed);
            this._attachDiag?.(sessionId, 'grant_parked', {
                relayAllowed: grant.relayAllowed === true,
            });
            this._armP2pGrantGate(sessionId, entry);
            return;
        }
        if (entry) {
            entry._p2pPendingGrant = null;
            // A parked grant consumed directly (policy flip / relay-first
            // off) must also stop the gate: a stale timer firing with an
            // empty pending used to start a fresh query round.
            if (entry._p2pGrantGateTimer) {
                clearTimeout(entry._p2pGrantGateTimer);
                entry._p2pGrantGateTimer = null;
            }
        }
        this._attachDiag?.(sessionId, 'grant', {
            status,
            relayAllowed: grant.relayAllowed === true,
        });
        this._p2p.onGrant(sessionId, grant);
        // defer = the device route wasn't known yet — re-query after the
        // next settle instead of hammering omts.
        if (status === 'defer' && this.terminals[sessionId]) {
            const entry = this.terminals[sessionId];
            if (!entry._p2pGrantRetryTimer) {
                entry._p2pGrantRetryTimer = setTimeout(() => {
                    entry._p2pGrantRetryTimer = null;
                    this._maybeQueryP2pGrant(sessionId);
                }, 10000);
            }
        }
    }

    /** Send the Class B grant re-query (post-E2E-ready, #208 §4). */
    _maybeQueryP2pGrant(sessionId) {
        if (!this._p2p) return;
        if (!this._p2pAllowedForSession(sessionId)) return;
        // 移动端后台暂停:不发起 grant 查询(前台恢复的 visibilitychange
        // 会主动补一轮)。
        if (this._p2pBackgroundSuspended && this._p2pOnMobileShell?.()) return;
        const entry = this.terminals && this.terminals[sessionId];
        const ws = entry && entry.ws;
        if (!ws || ws.readyState !== WebSocket.OPEN) return;
        if (!this._e2e?.[sessionId]?.currentKey) return; // E2E not ready
        // Relay-first settle clock: a fresh epoch waits for real relay
        // traffic again (a quiet PTY falls back to the 15 s cap).
        if (entry && !entry._p2pE2eReadyAt) entry._p2pE2eReadyAt = Date.now();
        // Review: issuing a query opens a NEW grant round — lift the
        // close() tombstone so the reply may re-create state (e.g. after a
        // WS reconnect settled; the tombstone only ever guards stale
        // in-flight grants of a dead epoch).
        this._p2p.reopen(sessionId);
        if (entry.deviceViewerTarget?.relay) {
            const target = entry.deviceViewerTarget;
            const device = this.devices?.find(item => item.id === target.deviceId);
            this._handleP2pGrant(sessionId, {
                status: 'grant', name: device?.relay_stun || target.stunAddr,
                policyFlags: device?.relay_policy_flags ?? target.policyFlags,
            });
            return;
        }
        this._sendFrame(ws, {
            sid: sessionId,
            type: this._Proto.MsgType.TYPE_P2P_GRANT,
        }, new Uint8Array(0));
    }

    // ------------------------------------------------------------------
    // P2P opt-out prefs (#208 §5). Viewer-side product policy: the master
    // toggle turns the data plane off entirely, the per-device set skips
    // P2P toward flaky targets. Both live in localStorage — no server
    // round-trip, and they apply to already-open sessions immediately.
    // ------------------------------------------------------------------

    getP2pDisabled() {
        try { return localStorage.getItem('omt_p2p_disabled') === '1'; } catch (e) { return false; }
    }

    setP2pDisabled(off) {
        try {
            if (off) localStorage.setItem('omt_p2p_disabled', '1');
            else localStorage.removeItem('omt_p2p_disabled');
        } catch (e) { /* private mode: keep this-run behavior only */ }
        this._applyP2pPrefChange();
    }

    getP2pDisabledDevices() {
        // Canonical store: LOCAL `omt_p2p_off_devices` (JSON deviceId array).
        // SECURITY (codex audit 2026-09-11): this is a per-viewer override on
        // a security-relevant channel choice — a value that roams through
        // user_prefs lets a compromised omts re-enable P2P behind the
        // user's back, or plant disables to push traffic back through the
        // relay. It therefore left the roaming device_ui document and never
        // syncs; a server copy is dead weight. One-time migration absorbs
        // the legacy sources (the old CSV under this key + the last roamed
        // device_ui.p2pOff from the local cache) so an upgrade cannot
        // silently re-enable P2P for a device the user disabled.
        try {
            if (localStorage.getItem('omt_p2p_roam_migrated') !== '1') {
                const absorbed = new Set();
                try {
                    const raw = localStorage.getItem('omt_p2p_off_devices') || '';
                    if (raw.startsWith('[')) {
                        for (const v of JSON.parse(raw) || []) {
                            if (typeof v === 'string' && v) absorbed.add(v);
                        }
                    } else {
                        for (const v of raw.split(',')) {
                            const t = v.trim();
                            if (t) absorbed.add(t);
                        }
                    }
                } catch (e) { /* private mode */ }
                try {
                    const ui = JSON.parse(localStorage.getItem('terminalDeviceUi') || 'null');
                    for (const v of (ui && Array.isArray(ui.p2pOff)) ? ui.p2pOff : []) {
                        if (typeof v === 'string' && v) absorbed.add(v);
                    }
                } catch (e) { /* tolerate absent cache */ }
                localStorage.setItem('omt_p2p_off_devices', JSON.stringify([...absorbed].sort()));
                localStorage.setItem('omt_p2p_roam_migrated', '1');
            }
            const parsed = JSON.parse(localStorage.getItem('omt_p2p_off_devices') || '[]');
            return new Set(Array.isArray(parsed)
                ? parsed.filter((v) => typeof v === 'string' && v)
                : []);
        } catch (e) { return new Set(); }
    }

    setP2pDeviceDisabled(deviceId, off) {
        if (!deviceId) return;
        const set = this.getP2pDisabledDevices();
        if (off) set.add(deviceId); else set.delete(deviceId);
        try {
            localStorage.setItem('omt_p2p_off_devices', JSON.stringify([...set].sort()));
        } catch (e) { /* private mode: keep this-run behavior only */ }
        this._applyP2pPrefChange();
    }

    // ------------------------------------------------------------------
    // Relay-first attach policy (2026-11-22). Mobile shells default ON: the
    // session becomes usable on the relay first, and P2P is negotiated only
    // after the attach snapshot has settled for a moment, so a marginal
    // direct path cannot interfere with opening the session. Global pref
    // omt_p2p_relay_first overrides the platform default; the per-device map
    // omt_p2p_relay_first_devices ({deviceId: 'on'|'off'}) overrides both.
    // ------------------------------------------------------------------

    getP2pRelayFirst() {
        try {
            const v = localStorage.getItem('omt_p2p_relay_first');
            if (v === '0') return false;
            if (v === '1') return true;
        } catch (e) { /* private mode: platform default */ }
        return !!this._p2pOnMobileShell?.();
    }

    setP2pRelayFirst(on) {
        try {
            // Store an explicit '0' rather than dropping the key: the mobile
            // default is ON, so removal would silently re-enable it.
            localStorage.setItem('omt_p2p_relay_first', on ? '1' : '0');
        } catch (e) { /* private mode: keep this-run behavior only */ }
        // Live sessions reconcile through the next grant round: stopping
        // relay-first must not tear a healthy channel down, starting it
        // simply gates future negotiations.
    }

    getP2pRelayFirstDevices() {
        try {
            const parsed = JSON.parse(localStorage.getItem('omt_p2p_relay_first_devices') || '{}');
            if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) return {};
            const out = {};
            for (const [k, v] of Object.entries(parsed)) {
                if (typeof k === 'string' && k && (v === 'on' || v === 'off')) out[k] = v;
            }
            return out;
        } catch (e) { return {}; }
    }

    setP2pRelayFirstDevice(deviceId, mode) {
        if (!deviceId) return;
        const map = this.getP2pRelayFirstDevices();
        if (mode === 'on' || mode === 'off') map[deviceId] = mode;
        else delete map[deviceId];
        try {
            localStorage.setItem('omt_p2p_relay_first_devices', JSON.stringify(map));
        } catch (e) { /* private mode: keep this-run behavior only */ }
    }

    p2pRelayFirstForDevice(deviceId) {
        const map = this.getP2pRelayFirstDevices();
        if (deviceId && map[deviceId] === 'on') return true;
        if (deviceId && map[deviceId] === 'off') return false;
        return this.getP2pRelayFirst();
    }

    p2pRelayFirstForSession(sessionId) {
        const session = this.sessions?.find?.(s => s.id === sessionId);
        return this.p2pRelayFirstForDevice(session && session.device_id);
    }

    /** Dwell offered to omtc before it flips the relay filter (ms). */
    _p2pSwitchDwellMs(sessionId) {
        try {
            const raw = localStorage.getItem('omt_p2p_switch_dwell_ms');
            if (raw !== null) {
                const n = Number(raw);
                if (Number.isFinite(n)) return Math.max(0, Math.min(5000, n));
            }
        } catch (e) { /* private mode */ }
        // The dwell protects the switch itself (relay keeps flowing until
        // the direct path has proven itself); it is not tied to relay-first.
        // p2p.js forces it to 0 only when the relay is denied — direct is
        // then the sole path and waiting would stall input.
        return 3000;
    }

    // ------------------------------------------------------------------
    // Attach / P2P timeline ring (2026-11-22). Last 256 key events with
    // performance.now() stamps, exported through the debug console as
    // `dump attachP2p` (window.__omtDiagSources) for field forensics on
    // the "freeze right after opening" class. Diagnostics must never
    // break the path, hence the try/catch and the bounded ring.
    // ------------------------------------------------------------------

    _networkDiag(sessionId, event, details) {
        try { window.__omtNetworkDiagnostics?.record(event, sessionId, details); } catch (_) { /* diagnostics only */ }
    }

    _attachDiag(sessionId, ev, extra) {
        this._networkDiag?.(sessionId, ev, ev === 'fallback'
            ? { ...extra, reason: globalThis.window?.__omtNetworkTools?.classifyNetworkFailure(extra?.reason) }
            : extra);
        try {
            if (!Array.isArray(this._attachDiagRing)) {
                this._attachDiagRing = [];
                if (typeof window !== 'undefined') {
                    window.__omtDiagSources = window.__omtDiagSources || {};
                    if (!window.__omtDiagSources.attachP2p) {
                        window.__omtDiagSources.attachP2p = () => this._dumpAttachDiag();
                    }
                }
            }
            const ring = this._attachDiagRing;
            ring.push({ t: Math.round(performance.now()), ev, sid: sessionId || '', ...(extra || {}) });
            if (ring.length > 256) ring.splice(0, ring.length - 256);
        } catch (e) { /* diagnostics only */ }
    }

    _dumpAttachDiag() {
        const sessionId = this.currentSessionId;
        const entry = sessionId && this.terminals ? this.terminals[sessionId] : null;
        const pending = entry && entry._p2pPendingGrant;
        return {
            now: Math.round(performance.now()),
            currentSessionId: sessionId || null,
            relayFirst: sessionId && typeof this.p2pRelayFirstForSession === 'function'
                ? this.p2pRelayFirstForSession(sessionId) : null,
            attach: entry ? {
                e2eReady: entry.e2eReady === true,
                helloPending: entry.observer?.helloPending === true,
                replayPhase: entry.snapshotReplay?.phase || null,
                v2OwnsLiveOutput: entry.snapshotV2?.ownsLiveOutput?.() === true,
                refreshInFlight: entry.attachSnapshotRefreshInFlight === true,
                refreshScheduled: entry.attachSnapshotRefreshScheduled === true,
                followupPending: entry.attachSnapshotRefreshFollowupPending === true,
                resizeTarget: !!entry.attachSnapshotResizeTarget,
                relayFrameAgoMs: entry._p2pRelayFrameAt ? Date.now() - entry._p2pRelayFrameAt : null,
                e2eReadyAgoMs: entry._p2pE2eReadyAt ? Date.now() - entry._p2pE2eReadyAt : null,
                pendingGrant: pending
                    ? { status: pending.grant?.status || null, ageMs: Date.now() - pending.at }
                    : null,
                p2pPhase: this._p2p?.state?.(sessionId)?.phase || null,
                p2pTransport: this._p2p?.transport?.(sessionId) || null,
            } : null,
            events: this._attachDiagRing || [],
        };
    }

    /** Relay-first attach gate: may a GRANT start negotiating yet? */
    _p2pAttachSettled(sessionId, entry) {
        if (!entry || entry.e2eReady !== true || entry.observer?.helloPending) return false;
        const now = Date.now();
        // Hard cap: a V2 transaction that keeps ownsLiveOutput() true (for
        // example degraded + parked) must not starve the gate forever. Past
        // 30 s the attach is no longer "in progress" in any useful sense.
        if (entry._p2pE2eReadyAt && now - entry._p2pE2eReadyAt >= 30000) return true;
        // An observer resume-replay is ITS attach: the loading view waits
        // for it (resumeResult === 'replay' && !replayDone), and negotiating
        // P2P in the middle would put path flips on top of a replay that is
        // still landing. The 30 s cap above still bounds a stuck resume.
        if (entry.observer?.resumeResult === 'replay' && entry.observer?.replayDone !== true) return false;
        if (entry.attachSnapshotRefreshInFlight || entry.attachSnapshotRefreshScheduled
            || entry.attachSnapshotRefreshFollowupPending || entry.attachSnapshotResizeTarget) return false;
        const replay = entry.snapshotReplay;
        if (replay && replay.phase !== 'live' && replay.phase !== 'disposed') return false;
        const v2 = entry.snapshotV2;
        if (v2 && typeof v2.ownsLiveOutput === 'function' && v2.ownsLiveOutput() === true) return false;
        // A quiet PTY may never produce a relay frame; the E2E-ready cap
        // keeps the gate from starving forever.
        if (entry._p2pE2eReadyAt && now - entry._p2pE2eReadyAt >= 15000) return true;
        return Boolean(entry._p2pRelayFrameAt
            && now - entry._p2pRelayFrameAt >= 2500);
    }

    _armP2pGrantGate(sessionId, entry) {
        if (!entry || entry._p2pGrantGateTimer) return;
        if (!entry._p2pPendingGrant) return;
        entry._p2pGrantGateTimer = setTimeout(() => {
            entry._p2pGrantGateTimer = null;
            if (!this.terminals || this.terminals[sessionId] !== entry) return;
            if (!entry._p2pPendingGrant) return;
            // Backgrounded: a parked grant is stale by the time we resume;
            // the visibilitychange path starts a fresh round.
            if (this._p2pBackgroundSuspended && this._p2pOnMobileShell?.()) return;
            if (!this._p2pAttachSettled(sessionId, entry)) {
                this._armP2pGrantGate(sessionId, entry);
                return;
            }
            this._releaseP2pGrantGate(sessionId, entry);
        }, 500);
    }

    _releaseP2pGrantGate(sessionId, entry) {
        const pending = entry && entry._p2pPendingGrant;
        if (entry) entry._p2pPendingGrant = null;
        if (!this._p2p) return;
        if (!pending) return; // already consumed by a direct path
        if (pending.ws === entry.ws && Date.now() - pending.at < 30000) {
            this._attachDiag?.(sessionId, 'grant_released', { ageMs: Date.now() - pending.at });
            this._p2p.onGrant(sessionId, pending.grant);
        } else {
            // The parked grant belonged to an older epoch (or aged out):
            // re-query on the current WS instead of negotiating stale.
            this._maybeQueryP2pGrant(sessionId);
        }
    }

    _resetP2pGrantGate(sessionId, entry) {
        if (!entry) return;
        if (entry._p2pGrantGateTimer) {
            clearTimeout(entry._p2pGrantGateTimer);
            entry._p2pGrantGateTimer = null;
        }
        entry._p2pPendingGrant = null;
        entry._p2pRelayFrameAt = 0;
        entry._p2pE2eReadyAt = 0;
    }

    /** May this session negotiate/keep a direct channel? */
    _p2pAllowedForSession(sessionId) {
        if (this.getP2pDisabled()) return false;
        const entry = this.terminals?.[sessionId];
        if ((entry?.workspaceProfileId || entry?.deviceViewerTarget) && !entry?.deviceViewerTarget?.relay) return false;
        const session = this.sessions?.find?.(s => s.id === sessionId);
        const deviceId = session && session.device_id;
        if (!deviceId) return true;
        if (this.getP2pDisabledDevices().has(deviceId)) return false;
        // #3 §0a-4: an effective proxy ≠none means the session's traffic
        // must ride the relay (the WS lane tunnels through the proxy) — the
        // UDP data plane has no proxy path and would silently bypass the
        // egress policy. Gate here so neither the grant query nor a pushed
        // grant can start negotiation for such a device.
        if (window.__omtProxyPolicy?.deviceProxyForcesRelay(deviceId)) return false;
        return true;
    }

    /** May a Tailscale DERP device negotiate native DERP->P2P upgrade? */
    _p2pAllowedForDerpDevice(deviceId) {
        if (this.getP2pDisabled()) return false;
        if (deviceId && this.getP2pDisabledDevices().has(deviceId)) return false;
        const pp = window.__omtProxyPolicy;
        if (deviceId && (pp?.derpDeviceProxyForcesRelay
            ? pp.derpDeviceProxyForcesRelay(deviceId)
            : pp?.deviceProxyForcesRelay?.(deviceId))) {
            return false;
        }
        return true;
    }

    /** Tear down and trigger standard reconnect when an ACP session's sync
     * watchdog gets repeated zero replies over a silent transport. */
    _recoverStalledAcpSession(sessionId) {
        const entry = this.terminals?.[sessionId];
        if (!entry || !entry.isAcp || entry.ended || entry.userDetached) return false;
        const now = Date.now();
        if (entry._lastAcpSyncStallRecoveryAt && now - entry._lastAcpSyncStallRecoveryAt < 15000) {
            return false;
        }
        entry._lastAcpSyncStallRecoveryAt = now;
        let recovered = false;
        if (this._p2p?.isActive?.(sessionId)) {
            this._p2p.close?.(sessionId);
            recovered = true;
        }
        const sess = (this.sessions || []).find(s => s && s.id === sessionId);
        const deviceId = entry.deviceViewerTarget?.deviceId || sess?.device_id || '';
        if (deviceId && this._recoverStalledDeviceMux?.(deviceId, 'acp_sync_stalled')) {
            return true;
        }
        const ws = entry.ws;
        if (ws && (ws.readyState === WebSocket.OPEN || ws.readyState === WebSocket.CONNECTING)) {
            try { ws.close(4003, 'acp sync stalled'); } catch (_) {}
            return true;
        }
        return recovered;
    }

    /** Reconnect any live Tailscale DERP device mux whose P2P policy changed
     * (e.g. user enabled "Force Relay / Disable P2P", re-enabled P2P, or proxy policy changed). */
    _reconcileDerpMuxP2pPolicy() {
        if (!this._deviceMuxMap) return;
        for (const mux of this._deviceMuxMap.values()) {
            if (!mux?.target?.derp) continue;
            const allowed = this._p2pAllowedForDerpDevice(mux.deviceId);
            if (typeof mux._p2pEnabled === 'boolean' && mux._p2pEnabled !== allowed) {
                mux.destroy(null, { code: 4000, reason: 'p2p_policy_changed', wasClean: false });
            }
        }
    }

    /** Reconcile live P2P state with the current prefs: tear down what the
     * prefs now forbid, and (re)arm the client when P2P is (re-)enabled. */
    _applyP2pPrefChange() {
        this._reconcileDerpMuxP2pPolicy?.();
        if (this.getP2pDisabled()) {
            if (this._p2p) {
                this._p2p.closeAll();
                this._p2p = null;
            }
            this._cancelP2pInitRetry();
            return;
        }
        if (this._p2p) {
            for (const sessionId of Object.keys(this.terminals || {})) {
                // Single source of truth for "may this session KEEP a direct
                // channel": the explicit per-device opt-out OR the proxy
                // relay gate (#3 §0a-4). A proxy tier change must tear down
                // the live UDP lane, not just block future negotiation
                // (P2 review P1-1).
                if (!this._p2pAllowedForSession(sessionId)) {
                    this._p2p.close(sessionId);
                }
            }
        }
        if (!this._p2p) {
            this._p2pInitRetries = 0;
            this._initP2p();
        }
        // (Re)query grants for live sessions so a re-enabled device
        // negotiates without waiting for the next reconnect.
        for (const sessionId of Object.keys(this.terminals || {})) {
            const entry = this.terminals[sessionId];
            if (entry && entry.e2eReady) this._maybeQueryP2pGrant(sessionId);
        }
    }

    /** Drop any pending late-init retry (F15): success, a working client,
     * or a preference shutdown all make the timer's next fire a no-op at
     * best and a live-client replacement at worst. */
    _cancelP2pInitRetry() {
        clearTimeout(this._p2pInitRetryTimer);
        this._p2pInitRetryTimer = null;
    }

    /**
     * Construct the P2P client when the shell advertises the capability
     * (layer 1 of 3; the omts grant and omtc protocol layers are evaluated
     * per session).
     */
    _initP2p() {
        if (this.getP2pDisabled()) {
            this._p2p = null;
            this._cancelP2pInitRetry();
            return;
        }
        // F15 (issue #15): an in-flight retry timer firing after the
        // preference path (or an earlier success) already built a working
        // client must not replace it — the old instance would keep its
        // native channels alive while losing all state ownership.
        if (this._p2p) return;
        const mod = window.__omtP2p;
        const invoke = typeof omtResolveTauriInvoke === 'function'
            ? omtResolveTauriInvoke(window) : null;
        if (!mod || !mod.P2pClient.available(window, invoke)) {
            this._p2p = null;
            // Linux WebKitGTK: the Tauri core bridge (and the shell's invoke
            // shim) can settle AFTER this one-shot init — the desktop build
            // defines __OMT_SHELL_INVOKE__ lazily, so retry briefly before
            // giving up for the page's lifetime (mirrors the __OMT_SHELL__
            // late-injection watcher in app.js init).
            if (!this._p2pInitRetries) this._p2pInitRetries = 0;
            if (++this._p2pInitRetries <= 30) {
                clearTimeout(this._p2pInitRetryTimer);
                this._p2pInitRetryTimer =
                    setTimeout(() => this._initP2p?.(), 1000);
            }
            return;
        }
        this._cancelP2pInitRetry();
        this._p2p = new mod.P2pClient({
            invoke,
            makeChannel: () => new window.__TAURI__.core.Channel(),
            sendSignal: (sessionId, attempt, attemptId, blobB64) => {
                const entry = this.terminals && this.terminals[sessionId];
                const ws = entry && entry.ws;
                if (!ws || ws.readyState !== WebSocket.OPEN) return;
                this._attachDiag?.(sessionId, 'signal', { attempt: attemptId });
                const P = this._Proto;
                const blob = mod.P2pClient._b64decode(blobB64);
                const body = P.P2pSignalBody.encode(
                    P.P2pSignalBody.create({ attempt, blob })).finish();
                this._sendFrame(ws, {
                    sid: sessionId,
                    type: P.MsgType.TYPE_P2P_SIGNAL,
                    reqId: attemptId,
                }, body);
            },
            sendViaWs: (sessionId, bytes) => {
                const entry = this.terminals && this.terminals[sessionId];
                const ws = entry && entry.ws;
                if (ws && ws.readyState === WebSocket.OPEN) {
                    ws.send(bytes);
                    return true; // F5: callers keep the frame on a refusal
                }
                return false;
            },
            onFrame: (sessionId, bytes, channelAlive) => this._handleP2pFrameBytes(sessionId, bytes, channelAlive),
            onRelayBlocked: () => this._updateP2pRelayBlockedBanner(),
            onStableResumed: (sessionId) => this._onP2pStableResumed(sessionId),
            onStateChange: (sessionId, phase, detail) => {
                this._updateP2pIndicator(sessionId, phase, detail);
                this._updateP2pRelayBlockedBanner();
                this._attachDiag?.(sessionId, 'p2p_state', {
                    phase,
                    detail: typeof detail === 'string' ? detail : undefined,
                });
                // Every ladder advance (first pin AND later probe failures)
                // must re-arm the probe timer, or recovery stalls after the
                // first failed probe (codex round-2 #1). The toast stays
                // first-pin-only.
                if (typeof detail === 'string'
                    && (detail.startsWith('unstable-pinned') || detail.startsWith('probe-'))) {
                    this._onP2pUnstablePinned(sessionId, detail);
                } else if (typeof detail === 'string'
                    && detail.startsWith('retry-scheduled')) {
                    // Issue #15 F1: silent single-failure retry (not pinned, no toast).
                    this._armP2pProbe(sessionId);
                }
                // Batch 3b codex round 2: the contiguous gate rides the
                // ACTIVE transport only. Between SIGNAL answer and channel
                // Open (and again after a fallback) the viewer is on the
                // relay, where addressed SIGNAL replies leave holes no
                // staging buffer can heal — legacy semantics with the
                // gap-REFRESH healer apply there.
                if (phase === 'active') {
                    this._p2pDownlinkActivate(sessionId);
                    this._p2pRecoverReconnectUi?.(sessionId);
                    this._noteNetworkInputAvailable?.(sessionId);
                } else if (phase !== 'negotiating') {
                    // A policy notice re-asserts the SAME phase ('negotiating'
                    // + probe-scheduled); tearing the 3b tracker down there
                    // wiped the answer's contiguous-gate arm mid-round. The
                    // gate belongs to the attempt, not to the policy word.
                    this._p2pDownlinkDeactivate(sessionId);
                    this._p2pRecheckDisconnectedUi?.(sessionId);
                }
            },
            // Batch 3b (#210 §5.1): offer our contiguous downlink watermark
            // in the SIGNAL blob; arm the gate when omtc accepts.
            downlinkOffer: (sessionId) => {
                const entry = this.terminals && this.terminals[sessionId];
                const dl = this._p2pDownlinkTracker(sessionId, entry);
                return dl ? dl.acked : null;
            },
            onDownlinkAccepted: (sessionId, base) => this._p2pDownlinkArm(sessionId, base),
            // Relay-first dwell (2026-11-22): how long omtc must keep the
            // relay flowing after Open before switching. 0 = immediate
            // (only when the relay is denied — p2p.js forces that).
            switchDwellMs: (sessionId) => this._p2pSwitchDwellMs(sessionId),
            // Receive-side ordering starts at Open, not at the switch: the
            // dwell accepts channel frames while the relay still carries
            // the same seq stream, and only the contiguous gate can keep
            // the two carriers from dropping each other's frames. The
            // activation is queued on _recvQueue, ahead of any frame that
            // arrives after this callback.
            onChannelOpen: (sessionId) => this._p2pDownlinkActivate?.(sessionId),
            // Early dwell frames are accepted only once that gate is live;
            // before it, the relay copy is authoritative and still flowing.
            earlyFramesReady: (sessionId) => {
                const entry = this.terminals && this.terminals[sessionId];
                return entry?._p2pDownlink?.active === true;
            },
            onDiag: (ev, extra) => {
                if (ev === 'p2p_probe') {
                    this._networkDiag?.(extra.sessionId, ev, extra);
                    if (extra.result === 'ok' && extra.handover) this._noteNetworkInputAvailable?.(extra.sessionId);
                } else this._attachDiag?.(extra?.sessionId, ev, extra);
            },
        });
        // F2 (issue #15): the bridge may settle AFTER some sessions already
        // reached E2E-ready — their one-shot grant query point fired into a
        // null _p2p. Sweep them now; _maybeQueryP2pGrant re-checks WS and
        // E2E liveness itself.
        for (const sessionId of Object.keys(this.terminals || {})) {
            const entry = this.terminals[sessionId];
            if (entry && entry.e2eReady) this._maybeQueryP2pGrant(sessionId);
        }
        // Teardown invariants (§5.6): window close tears every channel.
        // Guarded: _initP2p is re-enterable (preference flip), and a second
        // registration would double-fire closeAll for no benefit.
        if (!this._p2pPagehideBound) {
            this._p2pPagehideBound = true;
            window.addEventListener('pagehide', () => {
                if (this._p2p) this._p2p.closeAll();
            });
        }
        // 移动端后台主动降级(2026-11-09):后台=网络必变(Doze 冻结 UDP,
        // ICE consent 数秒内死亡),保活直连通道只剩僵尸风险——omtc 侧
        // active 断言未收敛期间 relay 拷贝仍被 omts 过滤,快照恢复拿不
        // 到数据。切后台即干净回 relay-only;前台恢复由常规重连 + 主动
        // grant 查询重新谈判直连。桌面(窗口切换、网络稳定)不受影响——
        // 平台用 __OMT_SHELL__.platform 实时判定(不用 isMobile:窄桌面
        // 窗口会误伤;不缓存快照:_shellInfo 晚于 _initP2p 注入时缓存
        // 会永久漏判,二轮 review P1),监听只注册一次(_initP2p 可能因
        // 偏好切换重入,重复注册会放大每次事件)。
        this._p2pOnMobileShell = () => {
            const p = this._shellInfo && this._shellInfo.platform;
            return p === 'android' || p === 'ios';
        };
        this._p2pBackgroundSuspended = document.hidden === true;
        if (!this._p2pVisListenerBound) {
            this._p2pVisListenerBound = true;
            document.addEventListener('visibilitychange', () => {
                if (!this._p2p) return;
                if (document.hidden) {
                    // 后台暂停位:移动端下 grant 查询/消费在后台不再发起
                    // (close 的 tombstone 只挡在飞 grant,新查询会复活协商;
                    // 后台协商成功也没意义,还留僵尸通道)。
                    this._p2pBackgroundSuspended = true;
                    if (this._p2pOnMobileShell()) {
                        for (const sid of Object.keys(this.terminals || {})) {
                            // 关闭一切在途状态(negotiating 也要关:后台协商
                            // 成功的通道同样是僵尸;迟到 native Open 会被
                            // close 置空的 attemptId 挡掉)。
                            const s = this._p2p.state(sid);
                            if (s && !s.closed) this._p2p.close(sid);
                            // 后台期间没有“稳定 relay”可言:回前台重新计
                            // 时,relay-first 闸门才会放行新一轮协商。
                            this._resetP2pGrantGate(sid, this.terminals[sid]);
                        }
                    }
                    return;
                }
                this._p2pBackgroundSuspended = false;
                if (this._p2pOnMobileShell()) {
                    // 前台恢复:健康 WS 的会话立即开新 grant 轮——后台
                    // close 置了 tombstone,reopen+查询是重新谈判直连的
                    // 唯一起点,等 probe/defer 定时器太慢。断线会话由常规
                    // 重连循环接管(hello/resume 后自身的查询链生效)。
                    for (const sid of Object.keys(this.terminals || {})) {
                        const entry = this.terminals[sid];
                        if (!entry) continue;
                        // The settle clock is per FOREGROUND period: frames
                        // that arrived while hidden (or a timestamp left
                        // over from before) must not release the gate
                        // instantly on resume.
                        entry._p2pRelayFrameAt = 0;
                        if (entry.e2eReady) entry._p2pE2eReadyAt = Date.now();
                        if (entry.e2eReady && entry.ws
                            && entry.ws.readyState === WebSocket.OPEN) {
                            this._maybeQueryP2pGrant(sid);
                        }
                    }
                }
            });
        }
    }

    _initNetworkHandover() {
        if (this._networkHandoverBound) return;
        this._networkHandoverBound = true;
        const conn = navigator.connection;
        let type = conn?.type;
        let burstTimer = null;
        let change = null;
        let materialChange = false;
        let pendingNetworkHint = false;
        let hiddenAt = document.hidden ? performance.now() : null;
        const signal = (source, detail = {}) => {
            const diagnostics = window.__omtNetworkDiagnostics;
            materialChange ||= detail?.kind === 'path_change' || source === 'browser_interface';
            pendingNetworkHint ||= source !== 'foreground';
            if (burstTimer !== null) return;
            const normalize = window.__omtNetworkTools?.normalizeNetworkKind;
            change = diagnostics?.startNetworkChange({
                source, hidden: document.hidden, nativeId: detail?.id, kind: detail?.kind,
                network: normalize?.(detail?.network || conn?.type),
                previousNetwork: normalize?.(detail?.previousNetwork),
            });
            if (document.hidden) return;
            // Coalesce interface, address and route events from the same switch.
            burstTimer = setTimeout(() => {
                burstTimer = null;
                if (document.hidden) return;
                const resetPath = materialChange;
                materialChange = false;
                pendingNetworkHint = false;
                this._onNetworkHandover(change, resetPath);
            }, 100);
        };
        window.addEventListener('omt:network-path-changed', (event) => signal('system', event.detail));
        window.addEventListener('online', () => signal('browser_online'));
        window.addEventListener('omt:network-type', ({ detail }) => {
            const diagnostics = window.__omtNetworkDiagnostics;
            const normalize = window.__omtNetworkTools?.normalizeNetworkKind;
            diagnostics?.record('network_type', null, {
                nativeId: detail?.id,
                network: normalize?.(detail?.network),
                previousNetwork: normalize?.(detail?.previousNetwork),
            }, diagnostics.currentChange());
        });
        conn?.addEventListener?.('change', () => {
            // Network Information also reports RTT and bandwidth fluctuations.
            if (!conn.type || type === conn.type) return;
            const previousNetwork = type;
            type = conn.type;
            signal('browser_interface', { previousNetwork });
        });
        document.addEventListener('visibilitychange', () => {
            this._networkDiag?.(null, 'visibility', { hidden: document.hidden });
            if (!document.hidden) {
                const elapsed = hiddenAt === null ? 0 : performance.now() - hiddenAt;
                hiddenAt = null;
                const platform = this._shellInfo?.platform;
                if (pendingNetworkHint || platform === 'android' || platform === 'ios' || elapsed >= 10_000) {
                    signal('foreground');
                }
                return;
            }
            hiddenAt = performance.now();
            for (const entry of Object.values(this.terminals || {})) {
                entry._relayPathProbe?.cancel();
            }
        });
    }

    _onNetworkHandover(change, materialChange = false) {
        if (materialChange) this._relayHealthByRoute?.clear();
        for (const [sid, entry] of Object.entries(this.terminals || {})) {
            if (!entry || entry.isPage || entry.ended || entry.detaching || entry.userDetached
                || entry.paywallDetached || entry.quotaBlocked) continue;
            if (change != null) window.__omtNetworkDiagnostics?.beginSessionChange(sid, change);
            if (materialChange) {
                entry.relayPathHealth = null;
                if (entry._relayPathProbe) entry._relayPathProbe.setHealth(this._relayPathHealth(entry));
            }
            if (entry.ws?.readyState === WebSocket.OPEN) {
                entry._relayPathProbe?.check();
            } else if (!entry.ws && entry.reconnectTimer && !entry.reconnectAttemptActive) {
                this._attachDiag?.(sid, 'relay_path_retry_on_network_change');
                this._attachSession(sid);
            }
        }
        this._onP2pNetworkChange(materialChange);
    }

    _onP2pNetworkChange(materialChange = false) {
        if (!this._p2p || typeof this._p2p.onNetworkChange !== 'function') return;
        if (this._p2pBackgroundSuspended && this._p2pOnMobileShell?.()) return;
        const requery = this._p2p.onNetworkChange(materialChange) || [];

        const candidates = new Set(requery);
        for (const sid of Object.keys(this.terminals || {})) {
            const st = this._p2p.state(sid);
            if (!st || st.phase === 'relay' || st.phase === 'idle') {
                candidates.add(sid);
            }
        }
        for (const sid of candidates) {
            const entry = this.terminals && this.terminals[sid];
            if (!entry || entry.ended || entry.deviceOffline || !entry.e2eReady) continue;
            if (!entry.ws || entry.ws.readyState !== WebSocket.OPEN
                || entry._relayPathProbe?.checking) continue;
            if (!this._p2pAllowedForSession(sid)) continue;
            this._maybeQueryP2pGrant(sid);
        }
    }

    /** connDot title text, derived from state (never from the event
     *  stream): active channel wins outright; otherwise a session pinned
     *  to relay by the instability policy keeps the retry suffix — one
     *  failure emits several relay transitions and the last one used to
     *  wipe the suffix an earlier one set, while a probe going active
     *  still carries the pin until the 90s stable proof clears it, so
     *  `isActive` must outrank `isUnstable` (codex rounds 3+4). */
    _connDotTitleText() {
        const base = this._terminalT(this.connected ? 'connected' : 'disconnected');
        const sid = this.currentSessionId;
        if (sid && this._p2p && this._p2p.isActive && this._p2p.isActive(sid)) {
            const tr = this._p2p.transport && this._p2p.transport(sid);
            return tr ? base + ' · P2P (' + tr.toUpperCase() + ')' : base + ' · P2P';
        }
        const pinned = sid && this._p2p && this._p2p.isUnstable
            && this._p2p.isUnstable(sid);
        return pinned ? base + ' · relay (p2p retry)' : base;
    }

    /** Weak dual-theme indicator: the nav connDot gains a p2p ring. */
    _updateP2pIndicator(sessionId, phase, detail) {
        // Sidebar badge ring + Devices-tab "(p2p)" follow every phase flip
        // (renderSessionList skips itself while a drag is in progress).
        this.renderSessionList();
        if (this.allDevices) this.renderDeviceList?.();
        if (this.currentSessionId !== sessionId) return;
        const dot = document.getElementById('connDot');
        if (!dot) return;
        if (phase === 'active') {
            dot.classList.add('p2p');
        } else {
            dot.classList.remove('p2p');
        }
        dot.title = this._connDotTitleText();
    }

    /**
     * Instability pin fired (two short-lived channels inside the window):
     * tell the user once per pin epoch and arm the background probe. The
     * probe timer lives here — terminal owns the WS/E2E/session liveness
     * the re-query needs (codex review #3), p2p.js only owns the deadline.
     */
    _onP2pUnstablePinned(sessionId, detail) {
        const entry = this.terminals && this.terminals[sessionId];
        if (!entry || entry.ended) return;
        const firstPin = detail.startsWith('unstable-pinned');
        // First pin only, current session only — and never for a
        // relay-blocked viewer (the banner already carries the full story;
        // a "switched to relay" toast would be a lie while input is
        // actually blocked) (codex round-2 #6).
        if (firstPin && sessionId === this.currentSessionId
            && !(this._p2p && this._p2p.wsRelayBlocked(sessionId))
            && entry._p2pUnstableToastAt !== true) {
            entry._p2pUnstableToastAt = true;
            clearTimeout(entry._p2pUnstableToastReset);
            entry._p2pUnstableToastReset =
                setTimeout(() => { entry._p2pUnstableToastAt = false; }, 10 * 60_000);
            this.showToast(this._terminalT('p2p_unstable_toast'));
        }
        this._armP2pProbe(sessionId);
    }

    _onP2pStableResumed(sessionId) {
        const entry = this.terminals && this.terminals[sessionId];
        if (entry) {
            entry._p2pUnstableToastAt = false;
            clearTimeout(entry._p2pUnstableToastReset);
            entry._p2pUnstableToastReset = null;
        }
        if (sessionId !== this.currentSessionId) return; // background: silent
        // The pin just lifted — the retry-suffixed title must not outlive
        // it (codex round-4: no state event fires on the stable proof, so
        // refresh it here).
        const dot = document.getElementById('connDot');
        if (dot) dot.title = this._connDotTitleText();
        this.showToast(this._terminalT('p2p_stable_resumed_toast'));
    }

    /** Schedule the one probe timer for this session (replaces any armed
     *  one — the newest deadline always wins). When it fires, conditions
     *  are re-checked; a not-ready epoch leaves the probe to the E2E-ready
     *  re-query (which also passes the pin gate once the deadline passed). */
    _armP2pProbe(sessionId) {
        if (!this._p2p) return;
        const dueAt = this._p2p.probeDueAt(sessionId) || 0;
        const delay = Math.max(0, dueAt - Date.now());
        clearTimeout(this._p2pProbeTimers?.[sessionId]);
        (this._p2pProbeTimers || (this._p2pProbeTimers = {}))[sessionId] =
            setTimeout(() => {
                if (this._p2pProbeTimers) delete this._p2pProbeTimers[sessionId];
                const entry = this.terminals && this.terminals[sessionId];
                if (!entry || entry.ended) return;
                if (!this._p2pAllowedForSession(sessionId)) return;
                const ws = entry.ws;
                if (!ws || ws.readyState !== WebSocket.OPEN) return; // E2E-ready re-query owns it
                if (!this._e2e?.[sessionId]?.currentKey) return;
                this._maybeQueryP2pGrant(sessionId);
            }, delay);
    }

    /** The direct channel is this session's live data plane. The relay WS
     * retry loop must not scream "reconnecting" while this holds — output
     * and input ride the channel, so a reconnect popup would falsely imply
     * a dead session (same reasoning as the relay-blocked banner). */
    _p2pDataPlaneAlive(sessionId) {
        return !!(this._p2p && typeof this._p2p.isActive === 'function' && this._p2p.isActive(sessionId));
    }

    /** The channel just became the active transport. If the relay WS retry
     * loop had painted disconnect UI while P2P kept the session usable
     * (relay close → suppressed setConnected(false) → prompt/capsule), roll
     * that back now: the session never stopped being interactive. The relay
     * retry itself keeps running silently — it still carries signaling,
     * status and the file-relay fallback. */
    _p2pRecoverReconnectUi(sessionId) {
        const entry = this.terminals && this.terminals[sessionId];
        if (!entry || entry.ended) return;
        entry.wsConfirmed = true;
        clearTimeout(entry.wsConfirmTimer);
        // Tear the retry lifecycle down WITH the recovery — for background
        // sessions too (the DOM work below is current-session-only, the
        // transport lifecycle is not): a retry that started before the
        // channel went active still has its attempt timeout armed, and
        // letting it fire funnels into _abortReconnectAttempt whose
        // _e2eCleanup would kill the now-live channel.
        this._finishReconnectAttempt?.(sessionId, entry);
        this._cancelPendingOfflineOverlay?.(entry);
        // The relay-side snapshot-refresh machinery dies with the recovery:
        // the downlink replay already restored the view, and a relay-blocked
        // session's refresh NEVER completes (the response rides the relay
        // data plane the policy denies). Left armed, its InFlight gate
        // swallowed every keystroke on a visibly live session (2026-09-20
        // lab2: prompt rendered, zero input reached the PTY).
        this._clearAttachSnapshotRefreshTimer?.(entry);
        entry.attachSnapshotRefreshInFlight = false;
        entry.attachSnapshotRefreshFollowupPending = false;
        this._clearAttachSnapshotResizeTarget?.(entry);
        entry.attachSnapshotResizeTarget = null;
        entry.attachSnapshotRecoveryNeeded = false;
        this._splitClearReconnect?.(sessionId);
        this._syncAcpReconnectBar?.(sessionId, null);
        if (this.currentSessionId !== sessionId) {
            this._resetSessionLoading?.(sessionId, { hideOverlay: true });
            return;
        }
        this.setConnected(true);
        this._resetSessionLoading?.(sessionId, { hideOverlay: true });
        // An already-visible reconnect-family overlay (e.g. the sticky
        // disconnected popup shown before the channel came up) must not keep
        // covering a live terminal; terminal-state overlays (ended, E2E
        // failure) are outside the collapsible set and survive.
        const overlay = document.getElementById('disconnectedOverlay');
        if (overlay && overlay.style.display !== 'none'
            && this._reconnectOverlayCollapsibleModes.has(overlay.dataset.mode || 'disconnected')) {
            this._hideOverlay();
        }
        this.renderSessionList();
        this._emitCdpEvent('ws_connected', { sessionId });
    }

    /** The channel left the active phase. If no usable relay transport is
     * left, restore the disconnect UI that was suppressed while P2P was
     * alive. "Usable" is stricter than a socket in OPEN state: the server's
     * offline verdict (entry.deviceOffline) and a relay-denied policy both
     * invalidate the relay as a data path even while its socket looks
     * healthy. A still-running _scheduleReconnect loop shows its own prompt
     * on the next failed attempt; when no loop is armed (the offline verdict
     * never arms one) an offline overlay is scheduled here instead so the
     * last transport dying is never silent. */
    _p2pRecheckDisconnectedUi(sessionId) {
        const entry = this.terminals && this.terminals[sessionId];
        if (!entry || entry.ended) return;
        // Mid-teardown (see _detachSession): the synchronous P2P-close
        // callback must not schedule reconnects for a parking session.
        if (entry.detaching) return;
        const ws = entry.ws;
        const relayBlocked = !!(this._p2p && typeof this._p2p.wsRelayBlocked === 'function'
            && this._p2p.wsRelayBlocked(sessionId));
        // "Carries" is the same bar _handleTerminalData applies to input: a
        // socket mid-recovery (observer hello pending / replay unfinished)
        // still swallows frames, so it must not count as a usable relay.
        // A COMPLETED replay (replayDone) is recovered, not pending — same
        // condition the input gate accepts.
        const observerReady = !entry.observer?.helloPending
            && !(entry.observer?.resumeResult === 'replay' && entry.observer?.replayDone !== true);
        const relayCarries = !entry.deviceOffline && !relayBlocked && observerReady
            && !!(ws && ws.readyState === WebSocket.OPEN && entry.wsConfirmed);
        if (relayCarries) return;
        // Policy-blocked relay on an otherwise healthy control connection is
        // NOT a transport failure (2026-09-20, codex review #10): the socket
        // is fine, the banner already explains the policy, and rebuilding
        // the WS here would churn E2E + close the p2p state for nothing —
        // the cooldown probe scheduler owns recovery in this regime. That
        // includes sessions NOT yet pinned: arm the probe ladder so the
        // very first failures still get a bounded retry (round-2 #3 — a
        // grant query costs nothing when the cooldown has not elapsed).
        // "Alive" here is a CONTROL-plane proof. wsConfirmed is a data-plane
        // proof (first relayed output / the 1s fallback timer), and a
        // relay-blocked session never produces relayed output: during the
        // first second of every reconnect attempt the exemption below used
        // to fail and the fallback tore the attempt down — precisely when
        // the grant's negotiate fired its first state event, cancelling
        // every probe. Blocked users then looped connect→grant→abort
        // forever (2026-09-20 lab2 flap: WS closed 4ms after the grant
        // reply, p2p_start never reached the shell). The completed E2E
        // handshake is the control-plane equivalent — the grant query
        // itself only runs after it.
        const controlConfirmed = entry.wsConfirmed === true || entry.e2eReady === true;
        const controlAlive = !entry.deviceOffline && observerReady && controlConfirmed
            && !!(ws && ws.readyState === WebSocket.OPEN);
        if (relayBlocked && controlAlive) {
            this._armP2pProbe(sessionId);
            return;
        }
        // Same control-plane proof, relay-ALLOWED side (2026-09-20 attach
        // flap): a P2P-capable device answers the grant query the moment
        // E2E completes — before the observer replay has finished — and the
        // negotiate's first state event landed here with observerReady
        // still false, so a perfectly healthy reconnect attempt was judged
        // wedged and aborted ~75ms in (omts: connect → replay resume →
        // grant → disconnected, every 15s). While the control plane is
        // confirmed and the socket is OPEN, an unfinished replay means
        // recovery is IN PROGRESS, not stuck — leave it alone (the loading
        // timeout and the snapshot watchdog already bound a genuinely
        // wedged attach). This is what keeps the flap from reappearing on
        // capable fleets even before the channel ever opens.
        if (!relayBlocked && controlConfirmed && !entry.deviceOffline
            && !!(ws && ws.readyState === WebSocket.OPEN)) {
            return;
        }
        // From here on the relay cannot carry the session and the channel is
        // gone. Whatever state the retry lifecycle was left in (a wedged
        // attempt mid-handshake, an attempt the channel recovery finished, a
        // timer that already fired), the outcome must be the same: a live
        // bounded recovery loop. The offline verdict on its own arms nothing.
        // A silent retry wedged mid-handshake still owns its attempt — abort
        // it so backoff restarts cleanly (the abort flips the UI itself).
        if (entry.reconnectAttemptActive) {
            this._abortReconnectAttempt?.(sessionId, entry, entry.reconnectAttemptId, { scheduleReconnect: true });
            return;
        }
        if (this.currentSessionId !== sessionId) {
            // Background session: no DOM to update, but recovery must be armed.
            if (!entry.reconnectTimer && !entry.ended) {
                entry.reconnectAttempt = Math.max(entry.reconnectAttempt || 0, 1);
                this._scheduleReconnect(sessionId);
            }
            return;
        }
        if (!entry.reconnectTimer && !entry.ended) {
            // Recovery was torn down (the channel recovery finished the
            // attempt); restart it at the prompt level — the session IS
            // disconnected now.
            entry.reconnectAttempt = Math.max(entry.reconnectAttempt || 0, 1);
            this._scheduleReconnect(sessionId);
        }
        if (this.connected) this.setConnected(false);
        if (!entry.reconnectRetryAt) {
            this._scheduleOfflineOverlay?.(sessionId, entry, 'overlay_device_offline', { mode: 'disconnected' });
        }
    }

    /**
     * Relay allowlist §5 + issue #215 item 2: the direct channel is down
     * and the server forbids the relayed fallback, so viewer input is
     * blocked. Persistent themed banner (same visual language as the
     * output-watchdog banner), NOT a toast: the state lasts until the user
     * changes the network or the admin grants relay, while output keeps
     * flowing — the reconnect overlay would falsely imply a dead session.
     * Tracks the CURRENT session only; on omtn-ios the usual root cause is
     * a denied Local Network permission, so the copy appends the Settings
     * path.
     */
    _updateP2pRelayBlockedBanner() {
        const banner = document.getElementById('p2pRelayBlockedBanner');
        if (!banner) return;
        const render = (sid, pane) => {
            const state = sid && this._p2p?.state(sid);
            const visible = Boolean(state && state.relayAllowed === false && state.phase !== 'active' && !state.closed);
            const target = pane ? this._splitRenderSessionBanner(pane, banner, visible) : banner;
            if (!pane) banner.style.display = visible ? '' : 'none';
            if (!visible) return;
            const textEl = pane ? target.querySelector('[data-i18n]') : document.getElementById('p2pRelayBlockedText');
            if (textEl) {
                const ios = this._shellInfo?.platform === 'ios';
                const unstable = this._p2p?.isUnstable?.(sid);
                const key = unstable ? 'p2p_unstable_relay_blocked'
                    : (ios ? 'p2p_relay_blocked_ios' : 'p2p_relay_blocked');
                textEl.textContent = this._terminalT(key);
            }
        };
        if (this._splitView) {
            banner.style.display = 'none';
            for (const pane of this._splitView.panes.values()) render(pane.sid, pane);
        } else {
            render(this.currentSessionId);
        }
    }

    _ackObserverFrameSeq(sessionId, entry, ws, seq) {
        const observer = entry?.observer;
        if (!observer || observer.helloPending) return;
        if (!observer.channelId || !observer.connectionEpoch) return;
        const nextSeq = Number(seq || 0);
        if (!Number.isFinite(nextSeq) || nextSeq <= Number(observer.lastAckedSeq || 0)) return;
        observer.lastAckedSeq = nextSeq;
        const P = this._Proto;
        const body = P.ObserverAckBody.encode(P.ObserverAckBody.create({
            channelId: observer.channelId,
            connectionEpoch: observer.connectionEpoch,
            ackedSeq: nextSeq,
        })).finish();
        this._sendFrame(ws, {
            sid: sessionId,
            type: P.MsgType.TYPE_OBSERVER_ACK,
        }, body);
    }

    _focusTerminalAfterConnect(term) {
        if (document.activeElement?.id === 'oiTextarea') return;
        if (this._splitView && document.activeElement?.closest('.split-inputbox, .files-panel, dialog, .omt-modal-overlay')) return;
        if (this.isMobile) this._syncInputMode(term.textarea);
        term.focus();
    }

    // Open (or re-open) the WebSocket for a session WITHOUT switching the
    // active view. Safe to call for background sessions — it never touches
    // currentSessionId, DOM visibility, document title, etc. Callers:
    //   - connectTerminal: after view has already been switched to this session
    //   - _attachSession: reconnect timer fires for any session (fg or bg)
    _openSessionWS(sessionId) {
        if (this._mobilePaused) return;
        const existingEntry = this.terminals?.[sessionId];
        if (existingEntry?.isPage || this._isPageSession?.(sessionId)) return;
        const preview = this.sessions?.find(s => s.id === sessionId && s._cachedAt);
        if (preview && existingEntry?.hasConnected) {
            // Live session reconnecting across a transient catalog blip: keep the
            // interactive composer intact and let the WebSocket reconnect directly
            // while refreshing the device catalog in the background.
            if (existingEntry.snapshotPreview) {
                existingEntry.snapshotPreview = false;
                existingEntry.el?.querySelector('.catalog-notice')?.remove();
                existingEntry.el?.classList.remove('catalog-preview');
                existingEntry.acpView?._autoResizeTextarea?.();
            }
            this._refreshPreviewDevice(preview.device_id);
        } else if (preview) {
            const entry = this._getOrCreateTerminal(sessionId);
            if (entry.ws && entry.ws.readyState <= WebSocket.OPEN) return;
            // Never stack a stale "Reconnecting (5s)" strip underneath the
            // read-only snapshot preview banner.
            this._hideReconnectPrompt?.(sessionId);
            entry.acpView?.setReconnectState?.(null);
            if (entry.snapshotPreview) {
                const existingNotice = entry.el?.querySelector('.catalog-notice');
                if (existingNotice) this._renderCatalogNoticeProgress?.(existingNotice, preview.device_id);
                this._refreshPreviewDevice(preview.device_id);
                return;
            }
            entry.snapshotPreview = true;
            this._resetSessionLoading(sessionId);
            const notice = document.createElement('div');
            notice.className = 'catalog-notice';
            notice.setAttribute('role', 'status');
            notice.dataset.deviceId = preview.device_id || '';
            const reason = document.createElement('strong');
            reason.textContent = this._cachedSessionReason(preview.device_id);
            const synced = document.createElement('div');
            synced.textContent = this._sessionT('catalog_snapshot', { time: new Date(preview._cachedAt).toLocaleString() });
            const state = this._cachedStateLabel?.(preview);
            if (state) synced.textContent += ' · ' + this._sessionT('catalog_last_state', { state: this._sessionT(state) });
            notice.append(reason, synced);
            this._renderCatalogNoticeProgress?.(notice, preview.device_id);
            entry.el.classList.add('catalog-preview');
            (entry.acpView?.root || entry.el).prepend(notice);
            if (entry.acpView) {
                entry.acpView._stopStartupTimer?.();
                void entry.acpView.ensureCacheHydrated().then(shown => {
                    if (!shown && !entry.acpView.lastSeq) notice.append(' ' + this._sessionT('catalog_no_history'));
                });
            } else {
                const history = document.createElement('div');
                history.textContent = this._sessionT('catalog_no_history');
                notice.append(history);
            }
            this._refreshPreviewDevice(preview.device_id);
            return;
        }
        const agentBg = this._agentBackgroundAttachSid === sessionId
            && !this._splitView?.connection?.restricted;
        if (this._splitView && !agentBg && !this._splitMayOpen(sessionId)) return;
        if (!this._splitView && this._splitMobileViews && sessionId !== this.currentSessionId
            && this._splitPane(sessionId) && this._shellBillingActive && this._billingTierUnderQuota()
            && this._liveTerminalStreams(sessionId) >= 1) return;
        const hadExisting = this.terminals[sessionId];
        const entry = this._getOrCreateTerminal(sessionId);
        if (hadExisting && !hadExisting.isAcp && entry?.isAcp && this.currentSessionId === sessionId && !this._splitView) {
            this.term = entry.term;
            this.fitAddon = entry.fitAddon;
            if (entry.el) entry.el.style.display = 'block';
            this._updateInputboxVisibility?.();
            this._updateFreezeUI?.();
            this._updateSoftKeyboardVisibility?.();
        }
        const { term, fitAddon, el } = entry;

        // Parking guards (gitea #10): a session parked by the paywall
        // auto-detach OR by a MANUAL user detach stays disconnected until
        // a human re-attaches via connectTerminal — every automatic
        // reconnect path funnels through here, so one guard covers them
        // all (scheduler timer, device-reconnected reattach, recovery
        // swap, frozen-view resume).
        if (entry.paywallDetached || entry.userDetached) return;

        // Idempotent: if a browser WS is already opening or open, there's
        // nothing to do. Opening a second WS here lets both sockets deliver
        // terminal output into the same xterm instance.
        if (entry.ws && (
            entry.ws.readyState === WebSocket.CONNECTING ||
            entry.ws.readyState === WebSocket.OPEN
        )) return;

        // Session has a pending reconnect timer — either the user actively
        // switched to it, or this call IS the scheduled reconnect firing.
        // Cancel the backoff and proceed.
        if (entry.reconnectTimer) {
            clearTimeout(entry.reconnectTimer);
            entry.reconnectTimer = null;
        }
        if (entry.reconnectAttempt > 0 && entry.reconnectAttemptActive !== true) {
            this._startReconnectAttempt(sessionId, entry);
        }
        // A new WS epoch: its attach timeline (and any parked relay-first
        // grant) belongs to the old one — start the settle clock over.
        this._resetP2pGrantGate?.(sessionId, entry);

        // v3: block connection without identity key — E2E encryption is mandatory
        if (!this.cryptoReady && !this._nativeIdentityBridge) {
            const stored = localStorage.getItem('omt_identity');
            if (!stored) {
                this._showIdentityMissingOverlay(sessionId);
                return;
            }
        }

        // Play free-tier concurrent terminal-stream quota (issue #229):
        // the LOCAL live-stream count mirrors what the native ws_proxy
        // enforces (this webview is the only source of terminal streams on
        // the device), so a pre-check here turns a would-be rejected connect
        // into the upgrade dialog (or the user's auto-detach preference)
        // instead of a quota close. Only billing-capable Play shells gate;
        // the native layer stays authoritative either way.
        // quotaBlocked = the user answered "Later" on the paywall modal —
        // this session GAVE UP its connect attempt; stay quiet while the
        // slot is taken (no modal re-fire loop) until an upgrade event or
        // a freed slot heals it.
        if (this._shellBillingActive
            && this._billingTierUnderQuota()
            && this._liveTerminalStreams(sessionId) >= 1) {
            // Already parked ("later", or the paywall modal is up with the
            // pre-mark set): stay quiet — no modal re-fire AND no WS the
            // native gate would only reject (codex review P2: the waiting
            // state must BLOCK the connect, not just mute the modal).
            if (entry.quotaBlocked) return;
            this._handlePaywallBeforeConnect(sessionId);
            return;
        }
        if (entry.quotaBlocked && this._shellBillingActive && this._liveTerminalStreams(sessionId) < 1) {
            // The slot freed up (or an upgrade landed): a parked "later"
            // session may connect silently again.
            entry.quotaBlocked = false;
        }

        // Connect WebSocket — routed through Tauri ws_proxy when Tauri APIs
        // are available (Android OEM WebView flavors need this), else native
        // WebSocket so pure browser behavior is unchanged.
        const listed = this.sessions?.find(session => session.id === sessionId);
        const profileId = listed?.profile_id ?? entry.workspaceProfileId;
        const profile = this._workspaceProfiles?.find(item => item.id === profileId);
        const resolvedTarget = listed ? this._deviceViewerTarget?.(listed.device_id) : null;
        const viewerTarget = resolvedTarget
            || (!listed ? entry.deviceViewerTarget : null);
        entry.deviceViewerTarget = viewerTarget;
        if (entry.sessionLoading?.active
            && !entry.sessionLoading.timedOut
            && (viewerTarget?.derp || viewerTarget?.network)) {
            const extendedMs = Math.max(this._sessionLoadingTimeoutMs, 32000);
            const targetDeadline = (entry.sessionLoading.startedAt || this._budgetNow()) + extendedMs;
            if (!entry.sessionLoading.timeoutDeadline || entry.sessionLoading.timeoutDeadline < targetDeadline - 1000) {
                const remaining = Math.max(0, targetDeadline - this._budgetNow());
                this._armSessionLoadingTimeout(sessionId, remaining);
            }
        }
        entry.workspaceProfileId = profile?.id ?? profileId;
        entry.wireSessionId = listed?.wire_id ?? entry.wireSessionId;
        entry.wireDeviceId = listed?.wire_device_id ?? entry.wireDeviceId;
        const path = '/ws/terminal/' + encodeURIComponent(entry.wireSessionId || sessionId);
        const wsUrl = viewerTarget
            ? ((entry.deviceRelayDirected && viewerTarget.nodeUrl) || viewerTarget.wsUrl)
            : profile ? this._workspaceSocketUrl(profile, path, entry.wsNodeId)
                : this._wsUrl(path, entry.wsNodeId || null);
        const wsProtos = viewerTarget ? viewerTarget.protocols : profile ? undefined : this._wsProtocols?.();
        const wsFactory = (typeof window !== 'undefined' && window.__omtNewWebSocket) || ((u, p) => new WebSocket(u, p));
        if (entry.sessionLoading?.active) {
            this._appendSessionLoadingStep(sessionId, this._terminalT('overlay_step_open_websocket'));
        }
        const reconnectAttemptId = entry.reconnectAttemptActive ? entry.reconnectAttemptId : null;
        // #3: this session's device may carry a per-device proxy override —
        // resolve it once per open; null = the shell's global config decides.
        const deviceProxy = (window.__omtProxyPolicy
            && typeof window.__omtProxyPolicy.resolveDeviceProxy === 'function')
            ? window.__omtProxyPolicy.resolveDeviceProxy(
                (this.sessions || []).find((s) => s && s.id === sessionId)?.device_id)
            : null;
        entry.ws = (viewerTarget && this._supportsDeviceMux?.() && typeof this._openDeviceMuxChannel === 'function')
            ? this._openDeviceMuxChannel(
                viewerTarget,
                entry.wireSessionId || sessionId,
                profile || viewerTarget?.fingerprint ? null : deviceProxy,
                !!entry.deviceRelayDirected || !!viewerTarget.nodeUrl,
            )
            : wsFactory(wsUrl, wsProtos, profile || viewerTarget?.fingerprint ? null : deviceProxy,
                profile?.id || viewerTarget?.socketProfileId, viewerTarget?.accountEndpointId, viewerTarget?.accountToken);
        entry.relayNodeId = null;
        window.__omtNetworkDiagnostics?.beginConnection(sessionId);
        entry._relayPathProbe?.stop();
        entry._relayPathProbe = null;
        const ws = entry.ws;
        ws.binaryType = 'arraybuffer';

        let opened = false;
        ws.onopen = () => {
            if (entry.ws !== ws) return;
            opened = true;
            if (this._shouldIgnoreReconnectOwnedEvent(entry, reconnectAttemptId)) return;
            this._attachDiag?.(sessionId, 'ws_open', { reconnectAttempt: entry.reconnectAttempt || 0 });
            if (entry.reconnectTimer) { clearTimeout(entry.reconnectTimer); entry.reconnectTimer = null; }
            // Don't set connected yet — wait for first message to confirm PTY is alive
            entry.wsConfirmed = false;
            // A previous quota rejection is healed by a successful open
            // (user upgraded, or another stream freed the slot).
            entry.quotaBlocked = false;
            entry._legacyQuotaAutoRecovered = false;
            if (this._terminalQuotaRejections) this._terminalQuotaRejections.delete(sessionId);
            // Force reflow + fit synchronously
            void el.offsetHeight;
            this._requestTerminalFit(sessionId, 'ws-open');
            entry.scheduler?.flush?.();
            if (this.currentSessionId === sessionId) this._focusTerminalAfterConnect(term);
            this._clearAttachSnapshotRefreshTimer?.(entry);
            entry.attachSnapshotRefreshInFlight = false;
            entry.attachSnapshotRefreshSent = false;
            entry.attachSnapshotRefreshCount = 0;
            entry.attachSnapshotRefreshFollowupPending = false;
            this._clearAttachSnapshotResizeTarget?.(entry);
            entry.attachSnapshotResizeTarget = null;
            this._e2eBindStallRecovery?.(sessionId, ws, false);
            // E2E: start auth — input blocked until auth completes. Snapshot
            // replay starts only after a real snapshot_begin arrives; the
            // E2E-ready refresh below is now the authoritative attach request.
            entry.e2eReady = false;
            entry.e2eStatus = 'pending';
            // Do not send refresh until E2E is ready. The attach-time E2E
            // refresh is the reliable recovery path for terminal programs that
            // redraw on attach or resize.
            this._syncSessionLoadingVisibility(sessionId, entry);
            // Timeout: if no message in 1s, confirm connection (server may have no data to send)
            entry.wsConfirmTimer = setTimeout(() => {
                if (entry.ws !== ws || this._shouldIgnoreReconnectOwnedEvent(entry, reconnectAttemptId)) return;
                if (entry.e2eStatus === 'rejected') return;
                // Keep this rejection guard ahead of the _hideOverlay() path below.
                if (entry.wsConfirmed) return;
                entry.wsConfirmed = true;
                if (this.currentSessionId === sessionId) {
                    this.setConnected(true);
                    if (!this._syncSessionLoadingVisibility(sessionId, entry)) this._hideOverlay();
                    this._focusTerminalAfterConnect(term);
                }
                this.renderSessionList();
                this._emitCdpEvent('ws_connected', { sessionId });
            }, 1000);

            // The observer hello is the E2E auth chain's trigger — a silent
            // background retry must run it too, or its socket can never
            // finish becoming a usable relay. The helloPending INPUT gate is
            // bypassed while the direct channel carries the session, so the
            // pending window costs nothing user-visible.
            if (viewerTarget) {
                this._e2eStartAuth(sessionId, ws).catch(error => {
                    if (entry.ws === ws) this._e2eReject(sessionId, String(error?.message || error));
                });
            } else {
                this._sendObserverHello(sessionId, entry, ws, reconnectAttemptId);
            }
        };

        ws.onmessage = (event) => {
            if (entry.ws !== ws) return;
            if (this._shouldIgnoreReconnectOwnedEvent(entry, reconnectAttemptId)) return;
            try {
                const buf = new Uint8Array(event.data);
                if (buf.length < 2) return;
                const hdrLen = (buf[0] << 8) | buf[1];
                if (2 + hdrLen > buf.length) return;
                const hdrBytes = buf.subarray(2, 2 + hdrLen);
                const body = buf.subarray(2 + hdrLen);
                const P = this._Proto;
                const header = P.Header.decode(hdrBytes);
                if (entry.wireSessionId) {
                    if (header.sid !== entry.wireSessionId) return;
                    header.sid = sessionId;
                }
                const typeNum = header.type;
                if (viewerTarget && header.sid !== sessionId) return;
                if (P.MsgType.TYPE_RELAY_PROBE !== undefined && typeNum === P.MsgType.TYPE_RELAY_PROBE) {
                    if (header.sid === sessionId && !header.kv && !header.senderId
                        && !Number(header.seq) && !body.length) {
                        entry._relayPathProbe?.receive(header.reqId);
                    }
                    return;
                }

                // AUTH replay guard: a current pending handshake owns its reply.
                // Only suppress unsolicited AUTH for an ESTABLISHED session —
                // e2eReady, not mere key presence. A present-but-stale key
                // (another consumer rotated the session key out from under us)
                // is a RECOVERING session: its re-auth replies must pass so the
                // rekey-timeout / snapshot-recovery paths can re-key. Precise
                // correlation still happens downstream in _e2eHandleAuthReply
                // (pending ownership + ecdh echo + Ed25519 signature), so
                // widening here does not weaken replay defense.
                const pendingAuth = this.__e2ePending?.[header.sid];
                const ownsPendingAuth = pendingAuth?.ws === ws
                    && entry.e2eAuthAttempt === pendingAuth?.attempt;
                if (typeNum === P.MsgType.TYPE_AUTH
                    && this._e2e[header.sid]?.currentKey
                    && entry.e2eReady === true
                    && !ownsPendingAuth) {
                    console.warn('AUTH replay detected for established session ' + header.sid + ' — ignoring');
                    return;
                }

                // Route E2E control messages
                if (typeNum === P.MsgType.TYPE_AUTH) {
                    const ab = P.AuthBody.decode(body);
                    this._e2eHandleAuthReply(sessionId, header, ab, ws);
                    return;
                }
                if (typeNum === P.MsgType.TYPE_SESSION_KEY) {
                    this._e2eHandleSessionKey(sessionId, header, body, ws);
                    return;
                }
                if (typeNum === P.MsgType.TYPE_REKEY) {
                    this._e2eHandleRekey(sessionId, header, body, ws);
                    return;
                }
                if (viewerTarget && !header.kv) return;
                if (typeNum === P.MsgType.TYPE_OBSERVER_HELLO_ACK) {
                    const observerHelloAck = P.ObserverHelloAckBody.decode(body);
                    this._handleObserverHelloAck(sessionId, entry, ws, observerHelloAck, reconnectAttemptId);
                    return;
                }
                if (typeNum === P.MsgType.TYPE_OBSERVER_REPLAY_DONE) {
                    const observerReplayDone = P.ObserverReplayDoneBody.decode(body);
                    this._handleObserverReplayDone(sessionId, entry, observerReplayDone);                    return;
                }
                if (typeNum === P.MsgType.TYPE_SIGNED_META_PUT) {
                    // omts broadcasts TypeSignedMetaPut frames to all browsers
                    // after a successful signed-meta put (ws_relay.rs:857-869).
                    // Decode the body, feed entries through SignedMetaCache with
                    // Ed25519 verify. Spec §6 B5 follow-up.
                    try {
                        const bodyDecoded = P.SignedMetaPutBody.decode(body);
                        const cache = this._signedMetaCache;
                        if (cache) {
                            const scopePrefix = entry.workspaceProfileId ? entry.workspaceProfileId + '~' : '';
                            const scopedEntries = (bodyDecoded.entries || []).map(item => (
                                scopePrefix && item && typeof item.scope_id === 'string'
                                    ? { ...item, scope_id: scopePrefix + item.scope_id, wire_scope_id: item.scope_id }
                                    : item
                            ));
                            (async () => {
                                await cache.ingest(scopedEntries, {
                                    verify: async (e) => {
                                        const pk = this._tofuPubkey && await this._tofuPubkey(e.signer_fp);
                                        if (!pk) return { ok: false, reason: 'no_tofu' };
                                        const sm = window.__omtSignedMeta;
                                        if (!sm || typeof sm.verifyEntry !== 'function') return { ok: false, reason: 'verify_unavailable' };
                                        try {
                                            const ok = await sm.verifyEntry(
                                                pk, e.scope, e.wire_scope_id || e.scope_id, e.field, e.value,
                                                BigInt(e.rev), BigInt(e.issued_at), e.sig,
                                            );
                                            return ok ? { ok: true } : { ok: false, reason: 'bad_sig' };
                                        } catch { return { ok: false, reason: 'bad_sig' }; }
                                    },
                                });
                            })();
                        }
                    } catch (err) {
                        console.warn('signed_meta_put: decode/ingest failed', err);
                    }
                    return;
                }

                // #208: Class B P2P control frames (kv=0, header-only).
                if (typeNum === P.MsgType.TYPE_P2P_GRANT) {
                    this._handleP2pGrant(sessionId, header);
                    return;
                }
                if (typeNum === P.MsgType.TYPE_P2P_ACK) {
                    // omtc's acked watermark of OUR stream (header.seq).
                    // Attribution: omtc addresses each ack to the viewer it
                    // belongs to — header.senderId is that viewer's E2E
                    // sender id (the id AUTH assigned US; omtc re-acks at
                    // 200ms so a legitimate ack lost this way self-heals).
                    // Comparing against our own id makes a cross-routed or
                    // forged ack (addressed to another viewer / session)
                    // fail closed without ever depending on echo frames:
                    // device kv frames carry sender 0, and the echo-stamped
                    // refresh frames were the ONLY carrier of a nonzero id
                    // — sessions without a resize/refresh never latched a
                    // value and dropped every ack forever (prod omtn-mac
                    // 5/s console flood, 2026-09-08).
                    // The sid must name THIS session too: sender ids are only
                    // unique per session, so a frame from a sibling session
                    // (relay bug or a cross-posted sid) would otherwise share
                    // our id and ack our pending queue (codex review 2026-09-08).
                    if (header.sid && header.sid !== sessionId) {
                        const now = Date.now();
                        if (!entry._p2pAckWarnAt || now - entry._p2pAckWarnAt > 5000) {
                            entry._p2pAckWarnAt = now;
                            console.warn('p2p: ack for foreign session — dropped', {
                                got_sid: String(header.sid).slice(0, 8),
                                want_sid: String(sessionId).slice(0, 8),
                                sender: header.senderId,
                                seq: header.seq,
                            });
                        }
                        return;
                    }
                    const expected = this._e2e?.[sessionId]?.senderId;
                    if (!expected || Number(header.senderId || 0) !== Number(expected)) {
                        // Rate-limit: a persistent mismatch means a broken
                        // round, but omtc's 200ms re-ack cadence would drown
                        // the debug console (observed live). One line per
                        // session per 5s is enough to diagnose.
                        const now = Date.now();
                        if (!entry._p2pAckWarnAt || now - entry._p2pAckWarnAt > 5000) {
                            entry._p2pAckWarnAt = now;
                            console.warn('p2p: ack attribution mismatch — dropped', {
                                sid: String(sessionId).slice(0, 8),
                                expected: expected || null,
                                got: header.senderId,
                                seq: header.seq,
                                note: 'ack addressed to another viewer of this session (multi-viewer broadcast); fail-closed, omtc re-acks every 200ms',
                            });
                        }
                        return;
                    }
                    if (this._p2p) this._p2p.handleAck(sessionId, Number(header.seq || 0),
                        Array.isArray(header.ackAbandoned) ? header.ackAbandoned : [],
                        header.ackReset === true);
                    return;
                }
                if (typeNum === P.MsgType.TYPE_P2P_STATE) {
                    // STATE is omtc→omts only; reaching the viewer means a
                    // misbehaving relay — drop loudly, never process.
                    console.warn('p2p_state arrived at the viewer — protocol violation, dropped');
                    return;
                }

                // Server-visible control messages: not encrypted, pass through.
                const isServerControl = typeNum === P.MsgType.TYPE_STATUS ||
                    typeNum === P.MsgType.TYPE_CLIENT_DISCONNECTED ||
                    typeNum === P.MsgType.TYPE_DEVICE_RECONNECTED ||
                    typeNum === P.MsgType.TYPE_SNAPSHOT_BEGIN ||
                    typeNum === P.MsgType.TYPE_HANDOFF ||
                    typeNum === P.MsgType.TYPE_TAKEOVER_COMPLETE ||
                    // Multi-node (#197 §4): header-only routing frame.
                    typeNum === P.MsgType.TYPE_MOVED ||
                    // omta-only compatibility with omtc versions that still
                    // answer the first-install bootstrap attestation on 33.
                    typeNum === 33;

                if (isServerControl) {
                    // #208 §5.1: while the channel is active, omtc sends
                    // SNAPSHOT_BEGIN on the viewer's data path (the channel)
                    // so BEGIN→chunks stay ordered within one path; the
                    // relayed WS copy would race it. Drop the WS copy only
                    // once the channel has actually delivered a frame: right
                    // after the viewer's dwell timer the omtc fan-out may
                    // not be registered yet (Open+D+margin), so for a window
                    // the relay copy is the ONLY one.
                    if (typeNum === P.MsgType.TYPE_SNAPSHOT_BEGIN
                        && this._p2p && this._p2p.isActive(sessionId)
                        && (typeof this._p2p.hasChannelFrames !== 'function'
                            || this._p2p.hasChannelFrames(sessionId))) {
                        return;
                    }
                    // Activity broadcasts are user-scoped and may arrive on
                    // any of this user's terminal WebSockets. Route by the
                    // frame sid, not by the WebSocket's attached session.
                    if (typeNum === P.MsgType.TYPE_STATUS
                        && (header.status === 'activity_active' || header.status === 'activity_idle')) {
                        this._applySessionActivityUpdate?.(
                            header.sid,
                            header.status === 'activity_active',
                        );
                        return;
                    }
                    if (typeNum === P.MsgType.TYPE_STATUS
                        && header.status === 'activity_acknowledged') {
                        this._applySessionActivityAcknowledged?.(header.sid);
                        return;
                    }
                    if (typeNum === P.MsgType.TYPE_STATUS
                        && header.status === 'pending_changed') {
                        this._applySessionPendingChanged?.(header.sid);
                        return;
                    }
                    // User-scoped pref invalidation (omts PUT /user/prefs):
                    // re-seed the synced prefs so a long-lived page converges
                    // on the server doc instead of rolling it back with its
                    // stale copy on the next pref write. No sid — it rides
                    // whichever terminal WS is open.
                    if (typeNum === P.MsgType.TYPE_STATUS
                        && header.status === 'prefs_changed') {
                        this._onServerPrefsChanged?.();
                        return;
                    }
                    const msg = this._decodeMessageBody(header, body);
                    if (typeNum === P.MsgType.TYPE_SNAPSHOT_BEGIN) {
                        const session = this._e2e?.[sessionId];
                        const key = session?.currentKey;
                        // Serialize with the receive queue: processed inline
                        // it could run while a queued gate activation is
                        // still pending, start the transaction UNGATED, and
                        // let the encrypted boundary (or the channel copy)
                        // start it a second time — resetting the buffer.
                        // The ownership re-check must happen when the task
                        // RUNS, not when it is queued: a close/reconnect in
                        // between must not let a dead socket's BEGIN flip
                        // wsConfirmed or clear the screen.
                        entry._recvQueue = (entry._recvQueue || Promise.resolve())
                            .then(() => {
                                if (entry.ws !== ws
                                    || this._shouldIgnoreReconnectOwnedEvent(entry, reconnectAttemptId)
                                    || this._e2e?.[sessionId] !== session || session?.currentKey !== key) {
                                    return;
                                }
                                this._processTerminalMessage(sessionId, msg, entry);
                            })
                            .catch(() => {});
                        return;
                    }
                    this._processTerminalMessage(sessionId, msg, entry);
                    return;
                }

                // ALL data frames MUST be encrypted
                const session = this._e2e?.[sessionId];
                if (header.kv > 0 && session?.currentKey) {
                    this._handleEncryptedFrame(sessionId, entry, ws, reconnectAttemptId,
                        header, hdrBytes, body, typeNum, 'ws');
                    return;
                }

                // No encryption key and not a server control message — reject
                console.warn('E2E: dropping unencrypted data frame type=' + typeNum + ' for session ' + sessionId);
            } catch (e) {
                console.error('ws message parse error:', e);
            }
        };

        ws.onclose = (event) => {
            if (entry.ws === ws && !opened && viewerTarget?.nodeUrl) {
                entry.deviceRelayDirected = !entry.deviceRelayDirected;
            }
            if (entry.ws === ws) this._networkDiag?.(sessionId, 'ws_close', {
                code: event?.code, clean: event?.wasClean,
            });
            ws._lastCloseEvent = {
                code: Number(event?.code || 0),
                reason: event?.reason || '',
                wasClean: event?.wasClean === true,
            };
            this._handleTerminalWsClosed(sessionId, entry, ws, reconnectAttemptId);
        };

        ws.onerror = () => {
            if (entry.ws !== ws) return;
            this._networkDiag?.(sessionId, 'ws_error');
            if (this._shouldIgnoreReconnectOwnedEvent(entry, reconnectAttemptId)) return;
            if (this.currentSessionId === sessionId && !this._p2pDataPlaneAlive?.(sessionId)) {
                this.setConnected(false);
            }
        };

    }

    _handleTerminalWsClosed(sessionId, entry, ws, reconnectAttemptId = null) {
        if (entry.ws !== ws) return false;
        if (entry.relayOfflineWait === ws) entry.relayOfflineWait = null;
        entry._relayPathProbe?.stop();
        entry._relayPathProbe = null;
        // The attach timeline this gate was watching is over; a new epoch
        // starts its own settle clock at open.
        this._resetP2pGrantGate?.(sessionId, entry);
        // #208 §5.6 teardown invariant: any WS close code tears the
        // channel (epoch boundary — a new WS is a new transport epoch).
        // Review: only for the LIVE socket — a late close event from an
        // already-replaced socket must not tear down the new epoch's
        // channel (that's why this sits AFTER the identity guard above).
        // An ACTIVE channel is the exception: the data plane rides the
        // direct connection, not this socket, so a relay blip must not
        // kill an interactive session (it keeps working — input and
        // output — while _scheduleReconnect restores the relay in the
        // background). Negotiating/idle channels still die with the WS:
        // their SIGNAL exchange needs it anyway.
        // Active and dwell-waiting channels are the exception: the data
        // plane rides the direct connection, so a relay blip must not kill
        // an interactive session (it keeps working while _scheduleReconnect
        // restores the relay). A dwell-waiting channel is exactly the case
        // where the relay just died — tearing it down would leave no
        // transport at all.
        const keepsChannel = this._p2p
            && (typeof this._p2p.keepsChannelOnWsClose === 'function'
                ? this._p2p.keepsChannelOnWsClose(sessionId)
                : this._p2p.isActive?.(sessionId));
        if (this._p2p && !keepsChannel) this._p2p.close(sessionId);
        if (this._shouldIgnoreReconnectOwnedEvent(entry, reconnectAttemptId)) return false;
        if (keepsChannel && entry.relayNodeId) {
            // The resume token belongs to the accepting node. A retry through
            // the base URL can land on a peer whose MOVED drops the direct path.
            entry.wsNodeId = entry.relayNodeId;
        }
        clearTimeout(entry.wsConfirmTimer);
        // Multi-node (#197 §3.3): a closed browser WS also arms the node
        // re-query — the reconnect backoff retries the old URL, but if the
        // device moved the re-query is what redirects us.
        this._startNodeRequery?.(sessionId, entry);
        const closeEvent = ws?._lastCloseEvent || null;
        const attachRecoveryIncomplete = entry.attachSnapshotRefreshInFlight === true
            || entry.attachSnapshotRefreshScheduled === true
            || entry.attachSnapshotRefreshFollowupPending === true
            || !!entry.attachSnapshotResizeTarget
            || entry.scheduler?.hasUnconfirmedPtyGeometry?.() === true;
        entry.attachSnapshotRecoveryNeeded = entry.attachSnapshotRecoveryNeeded === true
            || attachRecoveryIncomplete;
        entry.attachSnapshotRefreshInFlight = false;
        this._clearAttachSnapshotRefreshTimer?.(entry);
        entry.attachSnapshotRefreshFollowupPending = false;
        this._clearAttachSnapshotResizeTarget?.(entry);
        entry.attachSnapshotResizeTarget = null;
        this.stallDetector?.disarm?.(sessionId);
        this._e2eClearPendingAuth?.(sessionId, entry, ws);
        this._e2eDropIncompleteSessionForWs?.(sessionId, ws);
        this._e2eClearPendingRekey?.(entry);
        entry.e2ePendingRekey = null;
        entry.ws = null;
        entry.wsConfirmed = false;
        this._logObserverDiagnostic('terminal_ws_closed', sessionId, entry, {
            reconnectAttemptId,
            closeCode: closeEvent?.code ?? null,
            closeReason: closeEvent?.reason || '',
            wasClean: closeEvent?.wasClean === true,
        });
        if (this._splitView && this.currentSessionId === sessionId) this.cancelKeyboardHolds?.();
        if (this.currentSessionId === sessionId && !this._p2pDataPlaneAlive?.(sessionId)) {
            this.setConnected(false);
        }
        // If a chunked file transfer was in flight on this session, abort it
        // now so the user can retry immediately instead of waiting on the
        // 30s per-chunk watchdog — BACKGROUND sessions too (a collapsed
        // download must not sit on a dead connection). omtc-side state was
        // already cleaned up by TransferStore::drop_all on its end of the
        // disconnect; this is purely a browser UX cleanup. Session-scoped:
        // other sessions' pulls are untouched. With the P2P data plane
        // alive the pulls may still complete over it.
        if (!this._p2pDataPlaneAlive?.(sessionId)
            && typeof this._abortPendingTransferOnDisconnect === 'function') {
            this._abortPendingTransferOnDisconnect(sessionId, 'Connection lost — please retry once reconnected');
        }
        // With P2P alive the session stays visually connected (the direct
        // channel carries the data plane); _p2pRecheckDisconnectedUi
        // restores the disconnect UI if the channel later dies too.
        // Play free-tier quota rejection (issue #229): close(4400) from the
        // native ws_proxy shim. Terminal — never reconnect; the upgrade
        // dialog (or the user's auto-detach preference) takes over. A late
        // close from a replaced socket cannot land here (identity guard above).
        const closeCode = Number(closeEvent && closeEvent.code || 0);
        if (String(closeEvent?.reason || '').includes('terminal-session-in-use')) {
            entry.userDetached = true;
            entry.splitConflict = true;
            if (!this._splitView) this.showToast(this.t('split_session_in_use'));
            this.renderSessionList();
            return true;
        }
        if (closeCode === 4400 && (closeEvent && closeEvent.reason) === 'terminal-stream-quota') {
            this._handleQuotaRejectedClose(sessionId, entry);
            this.renderSessionList();
            this._emitCdpEvent('ws_disconnected', { sessionId, quota: true });
            return true;
        }
        if (!entry.ended) this._scheduleReconnect(sessionId);
        this.renderSessionList();
        this._emitCdpEvent('ws_disconnected', { sessionId });
        return true;
    }

    _handleQuotaRejectedClose(sessionId, entry) {
        // Older Play omtn shells (pre-5.5.0) may still send close(4400) after an
        // omta-only OTA. Recover cleanly without any billing/paywall popup by
        // releasing other live streams once and reconnecting this session.
        if (!entry._legacyQuotaAutoRecovered && this._liveTerminalStreams?.(sessionId) > 0) {
            entry._legacyQuotaAutoRecovered = true;
            entry.quotaBlocked = false;
            this._detachOtherLiveStreams?.(sessionId);
            this._openSessionWS?.(sessionId);
            return;
        }
        entry.quotaBlocked = true;
        entry.reconnectAttempt = 0;
        entry.reconnectRetryAt = null;
        // The agent path (tools.js ensureAttached) polls this marker to
        // turn the quota error into a structured tool error instead of an
        // attach timeout.
        this._terminalQuotaRejections = this._terminalQuotaRejections || new Map();
        this._terminalQuotaRejections.set(sessionId, Date.now());
        if (this._splitView) {
            this._splitQuotaRejected(sessionId);
            return;
        }
        if (this.currentSessionId === sessionId) {
            this._showOverlay(this._terminalT('quota_rejected_title'), true);
            this._setOverlayCopy(this._overlayCopyState('quota_rejected'));
        }
        this._maybeShowPaywallModal({ contextSessionId: sessionId });
    }

    // ---- Play free-tier concurrent-stream quota (issue #229) ----------------

    get _shellBillingActive() {
        // All in-app billing gates and paywall entry points are disabled.
        return false;
    }

    _todayStamp(d = new Date()) {
        return d.getFullYear() + '-' + String(d.getMonth() + 1).padStart(2, '0')
            + '-' + String(d.getDate()).padStart(2, '0');
    }

    // gitea #10: the free-tier stream quota only applies while the
    // CURRENT entitlement is free (or unknown — conservative). A paid
    // tier (purchase or restore just settled) lifts it; the native gate
    // reads the same cache and lets the stream through.
    _billingTierUnderQuota() {
        const t = this._billingEntitlement && this._billingEntitlement.tier;
        return !t || t === 'free';
    }

    // gitea #10 (web-unblock plan): a CONFIRMED paid tier — purchase
    // settled, restore returned, or the shell's change event, whichever
    // source _acceptBillingEntitlement took — lifts the free-plan parking.
    // Resume exactly what the quota parked: the "later" answers
    // (quotaBlocked) and the paywall's victim streams (paywallDetached).
    // A MANUAL detach is a human decision and stays parked; the
    // today-preference only mutes modal spam, it does not own parking.
    _resumeBillingBlockedSessions() {
        if (this._splitView) {
            this._splitRefreshEntitlement();
            return;
        }
        if (!this._shellBillingActive) return;
        const tier = this._billingEntitlement && this._billingEntitlement.tier;
        if (tier !== 'yearly' && tier !== 'lifetime') return;
        if (this._terminalQuotaRejections) this._terminalQuotaRejections.clear();
        // Re-arm the paywall throttle: the tier just landed, a fresh
        // modal here would be a lie (and a free-tier relapse re-arms the
        // marker on its next block anyway).
        this._paywallModalShownAt = 0;
        for (const [sid, entry] of Object.entries(this.terminals || {})) {
            if (!entry || entry.ended || entry.userDetached) continue;
            if (!entry.quotaBlocked && !entry.paywallDetached) continue;
            entry.quotaBlocked = false;
            entry.paywallDetached = false;
            // Idempotent by construction: _openSessionWS dedupes an
            // OPEN/CONNECTING socket and its parking guard reads the
            // flags just cleared. A quota overlay on the current session
            // disappears on the connect-confirm path (first packet or
            // the 1s confirm), never optimistically.
            this._openSessionWS(sid);
        }
    }

    _paywallAutoDetachActive() {
        // "今日不再弹出，且自动断开" — stored as the local calendar day, so it
        // expires by itself at midnight; tomorrow asks again.
        return localStorage.getItem('omt_paywall_autodetach_day') === this._todayStamp();
    }

    _markPaywallAutoDetachToday() {
        localStorage.setItem('omt_paywall_autodetach_day', this._todayStamp());
    }

    _liveTerminalStreams(excludeSessionId) {
        let count = 0;
        for (const [sid, entry] of Object.entries(this.terminals || {})) {
            if (sid === excludeSessionId || !entry || entry.ended) continue;
            const st = entry.ws && entry.ws.readyState;
            if (st === WebSocket.CONNECTING || st === WebSocket.OPEN) count += 1;
        }
        return count;
    }

    _detachOtherLiveStreams(keepSessionId) {
        for (const [sid, entry] of Object.entries(this.terminals || {})) {
            if (sid === keepSessionId || !entry || entry.ended) continue;
            const st = entry.ws && entry.ws.readyState;
            if (st === WebSocket.CONNECTING || st === WebSocket.OPEN) {
                // Park the victim: it stays detached (no automatic
                // reconnect, no quota fighting) until a human re-attaches
                // via connectTerminal.
                entry.paywallDetached = true;
                if (entry.reconnectAttemptActive) this._finishReconnectAttempt(sid, entry);
                this._detachSession(sid);
                this._resetSessionLoading(sid, { hideOverlay: this.currentSessionId === sid });
            }
        }
    }

    _handlePaywallBeforeConnect(sessionId) {
        const entry = this.terminals[sessionId];
        if (!entry) return;
        const retryOpen = () => {
            const e = this.terminals[sessionId];
            if (!e) return;
            e.quotaBlocked = false;
            this._openSessionWS(sessionId);
        };
        if (this._paywallAutoDetachActive()) {
            // The user's "today, don't ask" choice: silently free the slot.
            this._detachOtherLiveStreams(sessionId);
            retryOpen();
            return;
        }
        // Park the waiter NOW (gitea #10 web-unblock plan): while the
        // modal is up the session holds no slot, and if the user buys
        // straight from the modal the post-purchase resume needs this
        // marker to find and reconnect the session. "later" re-marks it
        // (with the rejection map + overlay); continue-free clears it via
        // retryOpen; a freed slot clears it in the pre-check.
        entry.quotaBlocked = true;
        // force: this fires on a USER click (session switch) — the modal
        // is the only feedback the connect has a blocked slot. Without it
        // the 15s throttle silently swallows the popup and the session
        // sits on "opening" until the loading-timeout chain re-triggers
        // it seconds later (gitea #10 field report). The modal itself is
        // a singleton overlay, so force cannot stack dialogs.
        this._maybeShowPaywallModal({ contextSessionId: sessionId, onContinueFree: retryOpen, force: true });
    }

    _maybeShowPaywallModal(opts = {}) {
        if (!this._shellBillingActive) return;
        // A paid tier never sees the upgrade funnel (field report: the
        // popup fired right after a successful restore/purchase).
        if (!this._billingTierUnderQuota()) return;
        const now = Date.now();
        if (!opts.force && now - (this._paywallModalShownAt || 0) < 15000) return;
        this._paywallModalShownAt = now;
        if (typeof this._showPlanUpgradeModal === 'function') {
            this._showPlanUpgradeModal(opts);
        }
    }

    // ── Snapshot V2 receiver wiring (gitea#8) ────────────────────────────
    //
    // Identity accessors for the receiver-side arbiter. The fingerprints
    // are warmed asynchronously at E2E handshake install (see e2e.js); a
    // null answer means "not ready / password-mode without a viewer key" —
    // the arbiter then keeps this session on the legacy path (X3).

    _snapshotV2ViewerId(sessionId) {
        const id = this._e2e?.[sessionId]?.viewerIdV2;
        return (id instanceof Uint8Array && id.length === 32) ? id : null;
    }

    _snapshotV2SourceId(sessionId) {
        const id = this._e2e?.[sessionId]?.sourceIdV2;
        return (id instanceof Uint8Array && id.length === 32) ? id : null;
    }

    _snapshotV2ConnGen(entry) {
        // 16 random bytes per CONNECTION: regenerated whenever the entry's
        // websocket object changes (wire-spec §2 — invalidated on every
        // reconnect/migration, bound to that connection's auth).
        if (!entry) return null;
        if (!entry.viewerConnGenV2 || entry.viewerConnGenV2Ws !== entry.ws) {
            const gen = new Uint8Array(16);
            (globalThis.crypto || {}).getRandomValues?.(gen);
            entry.viewerConnGenV2 = gen;
            entry.viewerConnGenV2Ws = entry.ws;
        }
        return entry.viewerConnGenV2;
    }

    /** V2-first recovery request. Returns true when the V2 request went
     *  out; false = caller falls back to the legacy refresh (pre-confirm
     *  identity, legacy holder, or a same-generation request in flight). */
    /** V2-first request arbitration. Returns the outcome string:
     *  'v2' sent, 'v2-parked' (budget exhausted — V2 owns it, settle the
     *  wait flags, send nothing), 'legacy'/false (caller falls back).
     *  Round-4 Q07: parked must reach the CALLER — a boolean collapsed
     *  it into "sent" and re-armed wait flags nobody would ever clear. */
    _snapshotV2TryRequest(sessionId, entry, reason, maxBytes) {
        if (!entry?.snapshotV2) return false;
        // Frozen view: dead sids are legacy-only by design (the V2 emitter
        // substrate died with the PTY) — never arm a V2 negotiation.
        if (entry.frozenView) return false;
        return entry.snapshotV2.request(reason, maxBytes);
    }

    /** gitea#8 M4: a V2 request failed while the capability was still
     *  UNCONFIRMED — the X3 window (an M2-era holder answers legacy all
     *  along, or the request got no answer at all). The attach refresh
     *  lifecycle armed by `_sendAttachSnapshotRefresh` must not sit on a
     *  dead negotiation until the 15s loading timeout tears down a
     *  healthy connection: fall back to ONE legacy refresh, whose answer
     *  settles the attach flags through the normal replay path. A
     *  CONFIRMED session never routes here (the backoff retry owns its
     *  recovery, and its isolation filter would drop a legacy answer). */
    // The holder refused the V2 format or connection generation. The
    // arbiter downgraded the session to legacy format for this
    // connection's remaining life. ONE legacy refresh recovers the
    // CURRENT loss right away (the attach-gated onV2Unanswered path only
    // serves attach lifecycles; a mid-session loss used to sit until the
    // next output arrived).
    _onSnapshotV2FormatDowngrade(sessionId, entry, why) {
        if (!entry || this.terminals[sessionId] !== entry) return;
        entry.el?.querySelector('.terminal-recovery-popup')?.remove();
        if (!entry.ws || entry.ws.readyState !== WebSocket.OPEN) return;
        this._recordTerminalOperation(entry, 'snapshot-v2', {
            phase: 'format-downgrade-legacy-refresh',
            extra: { reason: why },
        });
        // followup-review P1: this send can FAIL — sync-refused before
        // the queue, or dropped async by encrypt/transport. When attach
        // flags are armed, an unhandled failure left them set until the
        // 15s loading timeout. Same generation-guarded settle as the
        // unanswered fallback (shared helper below).
        const attempt = (entry.__v2FallbackAttempt = (entry.__v2FallbackAttempt || 0) + 1);
        const wsAtSend = entry.ws;
        const settleFailed = (detail) => {
            this._settleAttachRefreshFailure(sessionId, entry, wsAtSend, attempt,
                'format-downgrade-legacy-refresh-async-failed', { reason: why, detail });
        };
        // This refresh bypasses _sendAttachSnapshotRefresh: the geometry
        // the holder renders for is unknown here, so clear the recorded one
        // and let the replay settle re-request conservatively.
        entry.attachSnapshotRequestedGeometry = null;
        const sent = this._sendRefresh(sessionId, 256 * 1024, entry.ws, (ok, detail) => {
            if (!ok) settleFailed(detail);
        });
        if (sent === false) settleFailed('sync-refused');
    }

    /** Shared failure settle for the two legacy-fallback send entries
     *  (format-downgrade + attach unanswered). Generation-guarded: a LATE
     *  failure of an older fallback must never clear a NEWER attach
     *  cycle's flags. */
    _settleAttachRefreshFailure(sessionId, entry, wsAtSend, attempt, phase, extra) {
        if (this.terminals[sessionId] !== entry || entry.ws !== wsAtSend) return;
        if (entry.__v2FallbackAttempt !== attempt) return;
        if (!entry.attachSnapshotRefreshInFlight) return;
        this._recordTerminalOperation(entry, 'attach-snapshot-refresh', { phase, extra });
        entry.attachSnapshotRefreshInFlight = false;
        entry.attachSnapshotRefreshFollowupPending = false;
        entry.attachSnapshotRefreshScheduled = false;
        if (entry.attachSnapshotRefreshTimer) {
            clearTimeout(entry.attachSnapshotRefreshTimer);
            entry.attachSnapshotRefreshTimer = null;
        }
        this._syncSessionLoadingVisibility?.(sessionId, entry);
    }

    _onSnapshotV2Unanswered(sessionId, entry, why) {
        if (!entry || this.terminals[sessionId] !== entry) return;
        if (!entry.attachSnapshotRefreshInFlight) return;
        if (!entry.ws || entry.ws.readyState !== WebSocket.OPEN) return;
        // 2026-11-07 dual-entry unification: when the format downgrade
        // already fired (its own legacy refresh is on the wire and its
        // answer settles these very flags), do NOT send a second refresh
        // from here — the downgrade path owns the recovery send. The skip
        // MUST run before the attempt counter bump: the downgrade send's
        // settle holds attempt N; bumping it here would orphan that
        // cleanup (followup-review P1).
        if (entry.snapshotV2?.formatDowngraded) {
            this._recordTerminalOperation(entry, 'attach-snapshot-refresh', {
                phase: 'v2-unanswered-legacy-fallback',
                extra: { reason: why, skipped: 'format-downgraded' },
            });
            return;
        }
        // codex P2-1: the send queue is ASYNC — a synchronous `true` only
        // means enqueued. The settle runs for BOTH outcomes; the sync path
        // below keeps the immediate (refused-before-enqueue) case, the
        // onSettled callback covers encrypt/transport failures that used
        // to leave the flags armed until the 15s loading timeout.
        const attempt = (entry.__v2FallbackAttempt = (entry.__v2FallbackAttempt || 0) + 1);
        const wsAtSend = entry.ws;
        const settleFailed = (detail) => {
            this._settleAttachRefreshFailure(sessionId, entry, wsAtSend, attempt,
                'v2-unanswered-legacy-fallback-async-failed', { reason: why, detail });
        };
        // This refresh bypasses _sendAttachSnapshotRefresh: the geometry
        // the holder renders for is unknown here, so clear the recorded one
        // and let the replay settle re-request conservatively.
        entry.attachSnapshotRequestedGeometry = null;
        const sent = this._sendRefresh(sessionId, 256 * 1024, entry.ws, (ok, detail) => {
            if (!ok) settleFailed(detail);
        });
        this._recordTerminalOperation(entry, 'attach-snapshot-refresh', {
            phase: 'v2-unanswered-legacy-fallback',
            extra: { reason: why, sent: sent !== false },
        });
        if (sent === false) {
            // The fallback itself could not even enqueue (no session key,
            // ws gone): settle the wait HERE or it sits armed until the
            // 15s loading timeout tears down a healthy connection — the
            // very failure mode this fallback exists to prevent.
            settleFailed('sync-refused');
        }
    }

    /** Round-4 Q07/Q08: V2 parked — the caller's attach wait lifecycle
     *  ends NOW (nothing is in flight, nothing will answer), the recovery
     *  NEED stays, and the recovery popup offers a fresh request. */
    _settleSnapshotV2Parked(sessionId, entry) {
        entry.attachSnapshotRefreshInFlight = false;
        entry.attachSnapshotRefreshScheduled = false;
        entry.attachSnapshotRefreshFollowupPending = false;
        this._clearAttachSnapshotRefreshTimer?.(entry);
        if (entry.attachSnapshotRefreshTimer) {
            clearTimeout(entry.attachSnapshotRefreshTimer);
            entry.attachSnapshotRefreshTimer = null;
        }
        this._syncSessionLoadingVisibility?.(sessionId, entry);
        this._syncForeignSizeMismatchButton?.(sessionId, entry);
        this._showSnapshotV2RecoveryPopup(sessionId, entry);
    }

    /** A verified-complete V2 partial has physically drained: resume live.
     *  meta.parked (round-4 Q08) is the budget-exhaustion settle — nothing
     *  was displayed, so it must NOT claim "recovered": the recovery need
     *  stays armed and the popup explains that the screen may be stale. */
    _onSnapshotV2PartialShown(sessionId, entry, meta) {
        if (meta?.parked) {
            this._settleSnapshotV2Parked(sessionId, entry);
            return;
        }
        // Round-1 F06: settle the FULL attach-recovery lifecycle the legacy
        // settle() used to close — a surviving followup flag re-armed the
        // 15s loading timeout and tore HEALTHY connections in a loop.
        entry.attachSnapshotRecoveryNeeded = false;
        entry.attachSnapshotRefreshInFlight = false;
        entry.attachSnapshotRefreshFollowupPending = false;
        if (entry.attachSnapshotRefreshTimer) {
            clearTimeout(entry.attachSnapshotRefreshTimer);
            entry.attachSnapshotRefreshTimer = null;
        }
        entry.attachSnapshotRefreshScheduled = false;
        if (entry.snapshotRecoveryTimer) {
            clearTimeout(entry.snapshotRecoveryTimer);
            entry.snapshotRecoveryTimer = null;
        }
        entry.wsConfirmed = true;
        // Restore terminal typing after attach without interrupting the inputbox.
        if (this.currentSessionId === sessionId && entry.term) {
            try { this._focusTerminalAfterConnect(entry.term); } catch {}
        }
        // 有效 PartialShown = 恢复真正完成(预算回满点之一)。
        this._refillSnapshotRecoveryBudget?.(entry);
        // omta banner removal: the degraded banner is gone. It fired on
        // every attach because the holder-side full-eligibility axes are
        // STICKY (snapshot_v2_emitter.rs: screen_poisoned set by repeated
        // alt-screen toggles, continuation history flags, a rebuilt parser
        // poisons trusted_baseline for the session's remaining life — any
        // real TUI session trips one), told the user nothing actionable
        // ("old scrollback may be missing" — for a NEW session too), sat
        // over the TUI's top row forever (it only came down on a FULL
        // Applied those axes make unreachable), and ellipsized its own
        // text anyway. The reasons are diagnostic: they go to the terminal
        // operation record (debug console), not in front of the user.
        // NOTE the attribution history: the a4139c2 commit message blamed
        // the LOCAL decoder gate (the N12 marker) — that was wrong; the
        // marker chain was verified intact in shipped bundles. See omta#3.
        this._recordTerminalOperation(entry, 'snapshot-v2', {
            extra: {
                event: 'partial-shown',
                reasons: (meta?.partialReason || []).join(','),
            },
        });
        entry.el?.querySelector('.terminal-recovery-popup')?.remove();
        // The loading/connect overlay reflects the recovered screen.
        if (this.currentSessionId === sessionId) {
            this.setConnected(true);
            if (!this._syncSessionLoadingVisibility(sessionId, entry)) {
                this._hideOverlay();
            }
        }
    }

    // gitea#8 M5: a FULL delivery reached Applied — the same lifecycle
    // settle as PartialShown and clears the recovery notice,
    // plus the covered-generation bookkeeping living in the client.
    _onSnapshotV2Applied(sessionId, entry, meta) {
        // FULL 交付 Applied = 恢复真正完成(预算回满点之一)。
        this._attachDiag?.(sessionId, 'snapshot_applied', {
            path: 'v2',
            kind: meta?.kind,
            bytes: meta?.totalLen,
        });
        this._refillSnapshotRecoveryBudget?.(entry);
        entry.attachSnapshotRecoveryNeeded = false;
        entry.attachSnapshotRefreshInFlight = false;
        entry.attachSnapshotRefreshFollowupPending = false;
        if (entry.attachSnapshotRefreshTimer) {
            clearTimeout(entry.attachSnapshotRefreshTimer);
            entry.attachSnapshotRefreshTimer = null;
        }
        entry.attachSnapshotRefreshScheduled = false;
        if (entry.snapshotRecoveryTimer) {
            clearTimeout(entry.snapshotRecoveryTimer);
            entry.snapshotRecoveryTimer = null;
        }
        entry.wsConfirmed = true;
        entry.el?.querySelector('.terminal-recovery-popup')?.remove();
        if (this.currentSessionId === sessionId) {
            this.setConnected(true);
            if (!this._syncSessionLoadingVisibility(sessionId, entry)) {
                this._hideOverlay();
            }
        }
        this._recordTerminalOperation(entry, 'snapshot-v2', {
            extra: { event: 'applied', coveredGen: meta?.coveredGen },
        });
    }

    _showSnapshotV2RecoveryPopup(sessionId, entry) {
        const el = entry?.el;
        if (!el) return;
        let popup = el.querySelector('.terminal-recovery-popup');
        if (!popup) {
            popup = el.ownerDocument.createElement('div');
            popup.className = 'terminal-recovery-popup';
            popup.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`
                <section class="terminal-recovery-card" role="dialog">
                    <header>
                        <h2 data-i18n="snapshot_recovery_title"></h2>
                        <button type="button" class="terminal-recovery-close" data-i18n-aria-label="close">×</button>
                    </header>
                    <p class="terminal-recovery-body" data-i18n="snapshot_recovery_body"></p>
                    <p data-i18n="snapshot_recovery_advice"></p>
                    <button type="button" class="modal-btn primary terminal-recovery-refresh" data-i18n="snapshot_recovery_refresh"></button>
                    <p class="terminal-recovery-status" role="status"></p>
                    <details>
                        <summary data-i18n="snapshot_recovery_details"></summary>
                        <p><span data-i18n="snapshot_recovery_attempts"></span> <strong></strong></p>
                        <p class="terminal-recovery-failure"><span></span> <code></code></p>
                    </details>
                </section>`);
            const card = popup.firstElementChild;
            const title = popup.querySelector('h2');
            const body = popup.querySelector('.terminal-recovery-body');
            title.id = `terminal-recovery-title-${sessionId}`;
            body.id = `terminal-recovery-body-${sessionId}`;
            card.setAttribute('aria-labelledby', title.id);
            card.setAttribute('aria-describedby', body.id);
            const dismiss = () => { popup.hidden = true; };
            popup.querySelector('.terminal-recovery-close').addEventListener('click', dismiss);
            popup.addEventListener('keydown', (event) => {
                if (event.key !== 'Escape') return;
                event.preventDefault();
                event.stopPropagation();
                dismiss();
            });
            popup.querySelector('.terminal-recovery-refresh').addEventListener('click', () => {
                if (this.terminals[sessionId] !== entry) return;
                if (!this.refreshTerminalSnapshot(sessionId)) {
                    this._setSnapshotRecoveryStatus(entry, 'snapshot_recovery_refresh_unavailable');
                }
            });
            el.appendChild(popup);
        }
        const refreshing = popup.querySelector('.terminal-recovery-refresh').disabled;
        popup.querySelector('details strong').textContent = entry.snapshotV2?.attempts ?? '';
        const failure = String(entry.snapshotV2?.lastFailure || '').slice(0, 200);
        const reason = popup.querySelector('.terminal-recovery-failure');
        reason.hidden = !failure;
        if (failure) {
            let key = 'snapshot_recovery_reason_incomplete';
            if (failure === 'deadline' || failure === 'tx-deadline') key = 'snapshot_recovery_reason_timeout';
            if (failure.startsWith('send-')) key = 'snapshot_recovery_reason_send';
            if (failure.startsWith('abort:')) key = 'snapshot_recovery_reason_remote';
            reason.querySelector('span').setAttribute('data-i18n', key);
            reason.querySelector('code').textContent = failure;
        }
        this._i18n?.apply(popup);
        if (refreshing) this._setSnapshotRecoveryStatus(entry, 'snapshot_recovery_refresh_failed');
    }

    _setSnapshotRecoveryStatus(entry, key, refreshing = false) {
        const popup = entry.el?.querySelector('.terminal-recovery-popup');
        if (!popup) return;
        popup.querySelector('.terminal-recovery-refresh').disabled = refreshing;
        const status = popup.querySelector('[role="status"]');
        status.setAttribute('data-i18n', key);
        status.textContent = this._terminalT(key);
    }

    _sendAttachSnapshotRefresh(sessionId, entry, reason, refreshCount) {
        if (!entry || this.terminals[sessionId] !== entry) return false;
        const wsOpen = Boolean(entry.ws && entry.ws.readyState === WebSocket.OPEN);
        // ACP sessions cache immutable history events locally in IndexedDB and
        // request an epoch-validated incremental delta sync (`op: 'sync'`) on
        // attach/reconnect instead of re-downloading the full history every time.
        if (entry.isAcp && entry.acpView) {
            if (!wsOpen && !this._p2pDataPlaneAlive?.(sessionId)) return false;
            const dispatchAcpSync = () => entry.acpView.sendHistorySync(request => {
                const curWs = entry.ws;
                const open = Boolean(curWs && curWs.readyState === WebSocket.OPEN);
                if (this.terminals[sessionId] !== entry || (!open && !this._p2pDataPlaneAlive?.(sessionId))) {
                    return false;
                }
                return new Promise((resolve) => {
                    const queued = this._sendTerminalInputFrame(
                        sessionId,
                        JSON.stringify(request),
                        curWs,
                        (ok) => resolve(ok !== false),
                    );
                    this._recordTerminalOperation(entry, 'attach-snapshot-refresh', {
                        phase: request.after_seq ? 'acp-delta-sync' : 'acp-history-tail',
                        extra: { reason, refreshCount, afterSeq: request.after_seq },
                    });
                    if (queued === false) resolve(false);
                });
            }).then((sent) => {
                if (sent === false && this.terminals[sessionId] === entry) {
                    entry.acpView.scheduleHistorySync();
                }
                return sent;
            }, () => {
                if (this.terminals[sessionId] === entry) {
                    entry.acpView.scheduleHistorySync();
                }
                return false;
            });
            if (!entry.acpView.isCacheHydrated()) {
                // Local cache preview is purely an accelerator; never let slow IndexedDB block live op:'sync'.
                let hydrateTimer = null;
                Promise.race([
                    entry.acpView.ensureCacheHydrated().catch(() => false),
                    new Promise((resolve) => {
                        hydrateTimer = setTimeout(() => resolve(false), 150);
                    }),
                ]).then(() => {
                    if (hydrateTimer) clearTimeout(hydrateTimer);
                    return dispatchAcpSync();
                });
            } else {
                void dispatchAcpSync();
            }
            return true;
        }
        if (!wsOpen) return false;
        // Every NEW attach cycle expires any late async-failure callbacks
        // from the previous cycle's V2 fallback (the generation token the
        // settle guard compares against — a new cycle does not have to go
        // through the fallback itself to invalidate the old one).
        entry.__v2FallbackAttempt = (entry.__v2FallbackAttempt || 0) + 1;
        // Geometry this request is rendered for. The replay settle uses it to
        // decide whether the attach follow-up (a second full snapshot) is
        // actually needed — an unconditional round doubles attach cost for
        // every legacy holder while the surface has not moved. The legacy
        // resize lane passes the size it actually sent (the local viewport
        // may rotate during the 100 ms gap; recording the post-gap value
        // would label the snapshot with a geometry it never had).
        const hintedGeometry = entry._attachLegacyRequestedGeometry || null;
        entry._attachLegacyRequestedGeometry = null;
        entry.attachSnapshotRequestedGeometry = hintedGeometry
            ? { cols: hintedGeometry.cols, rows: hintedGeometry.rows }
            : { cols: entry.term?.cols, rows: entry.term?.rows };
        // gitea#8: the V2 arbiter takes the request when the identity is
        // ready and the holder has not proven legacy; the legacy refresh
        // below stays the fallback (X3 — pre-confirmation and M2-era
        // holders).
        // codex behavior-1: the attach FOLLOWUP is geometry-only — after a
        // legacy delivery settled the screen, re-merging it into the still
        // pending V2 probe made the loading gate wait the probe's full 4s
        // deadline for a screen that was already restored (20ms legacy
        // answer, 4.1s loading, measured). While V2 is UNCONFIRMED the
        // followup goes legacy directly; the first-attach probe keeps
        // running its own lifecycle unattached to these wait flags.
        const followupSkipV2 = reason === 'attach-followup'
            && entry.snapshotV2 && !entry.snapshotV2.v2Confirmed;
        const v2Outcome = followupSkipV2
            ? 'legacy'
            : this._snapshotV2TryRequest?.(sessionId, entry, reason);
        if (v2Outcome === 'v2') {
            this._recordTerminalOperation(entry, 'attach-snapshot-refresh', {
                phase: 'v2-sent',
                extra: { reason, refreshCount },
            });
            this._emitCdpEvent?.('attach_snapshot_refresh', { sessionId, reason, v2: true });
            this._attachDiag?.(sessionId, 'snapshot_request', { reason, refreshCount, v2: true });
            return true;
        }
        if (v2Outcome === 'v2-parked') {
            // Round-4 Q07: budget exhausted, V2 owns it — settle the wait
            // lifecycle instead of arming flags nothing will answer. No
            // legacy fallback (the isolation filter would drop it).
            this._recordTerminalOperation(entry, 'attach-snapshot-refresh', {
                phase: 'v2-parked',
                extra: { reason, refreshCount },
            });
            this._settleSnapshotV2Parked(sessionId, entry);
            return true;
        }
        const sent = this._sendRefresh(sessionId, 256 * 1024, entry.ws);
        this._recordTerminalOperation(entry, 'attach-snapshot-refresh', {
            phase: 'sent',
            extra: { reason, refreshCount, bytes: 256 * 1024, geometryConfirmed: true },
        });
        this._emitCdpEvent?.('attach_snapshot_refresh', { sessionId, reason });
        this._attachDiag?.(sessionId, 'snapshot_request', { reason, refreshCount, v2: false });
        return sent !== false;
    }

    _omtcSupportsPtyResizeConfirmation(sessionId) {
        const session = this.sessions?.find?.((candidate) => candidate.id === sessionId);
        const clientOs = String(session?.client_os || '').trim().toLowerCase();
        if (!clientOs || clientOs === 'windows') return false;
        const rawVersion = session?.client_version;
        const parts = String(rawVersion || '').split('.').map((part) => Number.parseInt(part, 10));
        if (parts.length !== 3 || parts.some((part) => !Number.isInteger(part) || part < 0)) {
            return false;
        }
        const [major, minor, patch] = parts;
        return major > 3
            || (major === 3 && minor > 39)
            || (major === 3 && minor === 39 && patch >= 36);
    }

    _sendLegacyAttachSnapshotRefresh(sessionId, entry, reason, refreshCount, cols, rows) {
        const ws = entry?.ws;
        if (!ws || ws.readyState !== WebSocket.OPEN) return false;
        // Resize can be refused if the pane became hidden after the fit.
        // The screen snapshot is still required and has no resize dependency.
        if (this._sendResize(sessionId, cols, rows, ws) === false) {
            return this._sendAttachSnapshotRefresh(sessionId, entry, reason, refreshCount);
        }
        entry.scheduler?.recordResizeRequested?.(cols, rows);
        this._recordTerminalOperation(entry, 'attach-snapshot-refresh', {
            phase: 'legacy-resize-sent',
            extra: { reason, refreshCount, cols, rows },
        });
        setTimeout(() => {
            if (this.terminals[sessionId] !== entry || entry.ws !== ws) return;
            // The snapshot request below reads the LOCAL viewport, which may
            // have rotated during this 100 ms gap. Hand it the geometry the
            // resize actually asserted so the follow-up comparison uses the
            // size the snapshot was really rendered at.
            entry._attachLegacyRequestedGeometry = { cols, rows };
            this._sendAttachSnapshotRefresh(sessionId, entry, reason, refreshCount);
        }, 100);
        return true;
    }

    _clearAttachSnapshotResizeTarget(entry) {
        const target = entry?.attachSnapshotResizeTarget;
        if (target?.retryTimer) clearTimeout(target.retryTimer);
        if (entry) entry.attachSnapshotResizeTarget = null;
    }

    _clearAttachSnapshotRefreshTimer(entry) {
        if (entry?.attachSnapshotRefreshTimer) {
            clearTimeout(entry.attachSnapshotRefreshTimer);
        }
        if (entry) {
            entry.attachSnapshotRefreshTimer = null;
            entry.attachSnapshotRefreshScheduled = false;
            entry.attachSnapshotRefreshWaitSince = null;
        }
    }

    _sendAttachSnapshotResizeTarget(sessionId, entry, target) {
        if (!target || this.terminals[sessionId] !== entry) return false;
        if (entry.attachSnapshotResizeTarget !== target || entry.ws !== target.ws) return false;
        if (!target.ws || target.ws.readyState !== WebSocket.OPEN) return false;
        if (target.retryTimer) clearTimeout(target.retryTimer);
        target.retryTimer = null;
        const currentCols = entry.term?.cols;
        const currentRows = entry.term?.rows;
        if (Number.isInteger(currentCols) && currentCols > 0
            && Number.isInteger(currentRows) && currentRows > 0) {
            target.cols = currentCols;
            target.rows = currentRows;
        }
        const sent = this._sendResize(sessionId, target.cols, target.rows, target.ws) !== false;
        if (sent) {
            entry.scheduler?.recordResizeRequested?.(target.cols, target.rows);
            this._recordTerminalOperation(entry, 'attach-snapshot-refresh', {
                phase: 'resize-target-sent',
                extra: {
                    reason: target.reason,
                    refreshCount: target.refreshCount,
                    cols: target.cols,
                    rows: target.rows,
                    attempts: target.attempts,
                },
            });
        }
        target.retryTimer = setTimeout(() => {
            // Count by tick, not by successful send: a persistently failing
            // _sendResize (e.g. mid-rekey with no session key) must still
            // reach the cap, or the retry loop is unbounded again (#93).
            target.attempts = Number(target.attempts || 0) + 1;
            if (Number(target.attempts || 0) >= this._attachResizeConfirmMaxAttempts) {
                // omtc never confirmed the target geometry (its PTY resize
                // may have failed — omtc suppresses the confirmation then).
                // Unlock the refresh instead of spinning until the 15s
                // reconnect-attempt timeout (#93): drop the target, clear
                // every in-flight gate (followupPending included — nothing
                // else would settle it once we stop waiting), and pull ONE
                // refresh-only snapshot (no geometry assert). Its appended
                // geometry confirmation re-anchors lastSeenPtySize, so the
                // recover-size button becomes the manual way out even on a
                // surface that never saw any resize broadcast (#174).
                this._recordTerminalOperation(entry, 'attach-snapshot-refresh', {
                    phase: 'resize-confirmation-gave-up',
                    extra: {
                        reason: target.reason,
                        refreshCount: target.refreshCount,
                        cols: target.cols,
                        rows: target.rows,
                        attempts: Number(target.attempts || 0),
                    },
                });
                this._clearAttachSnapshotResizeTarget(entry);
                entry.attachSnapshotRefreshInFlight = false;
                entry.attachSnapshotRefreshFollowupPending = false;
                this._sendAttachSnapshotRefresh(sessionId, entry, target.reason, target.refreshCount);
                this._syncSessionLoadingVisibility(sessionId, entry);
                this._syncForeignSizeMismatchButton(sessionId, entry);
                return;
            }
            this._sendAttachSnapshotResizeTarget(sessionId, entry, target);
        }, 1000);
        return sent;
    }

    // Show the floating "recover size" button when another observer resized the
    // shared PTY and the local term area no longer matches the last size we saw
    // on the wire. Hidden while a snapshot refresh is already in flight (the
    // recovery is underway) or before the session is live enough to recover.
    _syncForeignSizeMismatchButton(sessionId, entry) {
        if (!entry || this.terminals?.[sessionId] !== entry) return;
        const btn = entry.mismatchBtn;
        if (!btn) return;
        const wsOpen = typeof WebSocket !== 'undefined' ? WebSocket.OPEN : 1;
        const seen = entry.lastSeenPtySize;
        let show = false;
        if (seen && Number.isInteger(seen.cols) && seen.cols > 0
            && Number.isInteger(seen.rows) && seen.rows > 0
            && !entry.ended && entry.e2eReady === true
            && entry.ws && entry.ws.readyState === wsOpen
            && !entry.attachSnapshotResizeTarget
            && !entry.attachSnapshotRefreshInFlight
            && !entry.attachSnapshotRefreshScheduled) {
            const cols = entry.term?.cols;
            const rows = entry.term?.rows;
            if (Number.isInteger(cols) && cols > 0 && Number.isInteger(rows) && rows > 0
                && (cols !== seen.cols || rows !== seen.rows)) {
                show = true;
            }
        }
        btn.style.display = show ? 'flex' : 'none';
    }

    // Manual recovery: re-assert the local terminal size on the shared PTY and
    // refresh the snapshot so this observer's term area renders correctly again.
    // Reuses the attach-snapshot-refresh machinery (which already handles modern
    // omtc that confirm PTY resizes and legacy ones that don't). The per-attach
    // retry cap is reset so a deliberate click is never silently capped out.
    reassertTerminalSize() {
        const sessionId = this.currentSessionId;
        if (!sessionId) return;
        const entry = this.terminals?.[sessionId];
        if (!entry || !entry.term) return;
        const wsOpen = typeof WebSocket !== 'undefined' ? WebSocket.OPEN : 1;
        if (!entry.ws || entry.ws.readyState !== wsOpen) return;
        if (entry.attachSnapshotResizeTarget || entry.attachSnapshotRefreshScheduled) return;
        entry.attachSnapshotRefreshCount = 0;
        // The click IS the human action — re-arm the assert gate consumed by
        // the initial attach so this refresh may take the PTY geometry back.
        entry.humanAttachPending = true;
        this._scheduleAttachSnapshotRefresh(sessionId, entry, 'foreign-size-recover');
        this._syncForeignSizeMismatchButton(sessionId, entry);
    }

    _scheduleAttachSnapshotRefresh(sessionId, entry, reason) {
        if (!entry || entry.attachSnapshotRefreshScheduled || entry.attachSnapshotResizeTarget) return;
        const refreshCount = entry.attachSnapshotRefreshCount || 0;
        if (!entry.isAcp && refreshCount >= 2) return;
        entry.attachSnapshotRefreshScheduled = true;
        if (entry.sessionLoading?.active) {
            this._appendSessionLoadingStep(sessionId, this._terminalT('overlay_step_request_snapshot'));
        }
        this._recordTerminalOperation(entry, 'attach-snapshot-refresh', {
            phase: 'scheduled',
            extra: { reason, refreshCount },
        });
        const scheduledWs = entry.ws;
        const initialAcpView = reason === 'session-key' && entry.isAcp && entry.acpView?.hasSettledHistory?.() === false
            ? entry.acpView : null;
        const timer = setTimeout(() => {
            if (entry.attachSnapshotRefreshTimer !== timer) return;
            entry.attachSnapshotRefreshTimer = null;
            entry.attachSnapshotRefreshScheduled = false;
            if (!this.terminals[sessionId] || this.terminals[sessionId] !== entry) return;
            if (entry.ws !== scheduledWs) return;
            // ACP creation sends its own snapshot. Suppress this first pull only
            // after that view has applied a complete snapshot on this connection.
            if (initialAcpView && entry.acpView === initialAcpView && initialAcpView.hasSettledHistory()) return;
            const canSendResumeSnapshot = entry.observer?.resumeResult === 'snapshot_required'
                && !!this._e2e?.[sessionId]?.currentKey;
            if (!entry.e2eReady && !canSendResumeSnapshot) return;
            if (!entry.ws || entry.ws.readyState !== WebSocket.OPEN) return;
            if (entry.snapshotReplay && entry.snapshotReplay.phase !== 'live') {
                // Bounded wait (gitea#23): this branch re-schedules WITHOUT
                // consuming the refreshCount retry cap, so a replay that never
                // settles would loop here forever. Give it 5s, then drop the
                // refresh — the snapshot-recovery watchdog (15s hard reset,
                // armed on the snapshot_required path) owns recovery from
                // there; stopping the spin is strictly better than looping.
                const waitSince = entry.attachSnapshotRefreshWaitSince || Date.now();
                entry.attachSnapshotRefreshWaitSince = waitSince;
                if (Date.now() - waitSince > 5000) {
                    entry.attachSnapshotRefreshWaitSince = null;
                    this._recordTerminalOperation(entry, 'attach-snapshot-refresh', {
                        phase: 'wait-snapshot-live-timeout',
                        extra: { reason, refreshCount, replayPhase: entry.snapshotReplay.phase },
                    });
                    return;
                }
                this._recordTerminalOperation(entry, 'attach-snapshot-refresh', {
                    phase: 'wait-snapshot-live',
                    extra: { reason, refreshCount, replayPhase: entry.snapshotReplay.phase },
                });
                this._scheduleAttachSnapshotRefresh(sessionId, entry, reason);
                return;
            }
            entry.attachSnapshotRefreshWaitSince = null;
            entry.attachSnapshotRefreshSent = true;
            entry.attachSnapshotRefreshCount = refreshCount + 1;
            entry.attachSnapshotRefreshFollowupPending = refreshCount === 0;
            entry.attachSnapshotRefreshInFlight = true;
            entry.attachSnapshotRecoveryNeeded = false;
            this._recordTerminalOperation(entry, 'attach-snapshot-refresh', {
                phase: 'before-fit',
                extra: {
                    reason,
                    refreshCount,
                    visible: entry.scheduler?.isVisible?.() === true,
                    cols: entry.term?.cols,
                    rows: entry.term?.rows,
                    lastCols: entry.scheduler?.lastCols,
                    lastRows: entry.scheduler?.lastRows,
                },
            });
            entry.scheduler?.flush?.({ sendResize: false });
            this._recordTerminalOperation(entry, 'attach-snapshot-refresh', {
                phase: 'after-fit',
                extra: {
                    reason,
                    refreshCount,
                    visible: entry.scheduler?.isVisible?.() === true,
                    cols: entry.term?.cols,
                    rows: entry.term?.rows,
                    lastCols: entry.scheduler?.lastCols,
                    lastRows: entry.scheduler?.lastRows,
                    needsResizeOnShow: entry.needsResizeOnShow === true,
                },
            });
            const cols = entry.term?.cols;
            const rows = entry.term?.rows;
            // PTY geometry ownership: only a human-initiated attach may assert
            // this surface's geometry onto the shared PTY. Automatic reconnects
            // (e2e re-auth, rekey, observer resume, stall recovery) request the
            // snapshot WITHOUT any resize — the PTY keeps the geometry of the
            // last human action, and a mismatched surface shows the
            // recover-size button instead of stealing. reassertTerminalSize
            // (the button) and connectTerminal re-arm humanAttachPending.
            const mayAssertPty = !entry.isAcp
                && entry.humanAttachPending === true
                && Number.isInteger(cols) && cols > 0 && Number.isInteger(rows) && rows > 0
                && entry.scheduler?.isVisible?.() !== false
                && (!this._splitView || this._splitCanResize(sessionId, cols, rows));
            entry.humanAttachPending = false;
            // A hidden pane, including an offscreen macOS Space during
            // startup, still needs the holder's screen at its current size.
            if (!mayAssertPty) {
                this._recordTerminalOperation(entry, 'attach-snapshot-refresh', {
                    phase: 'refresh-only-no-assert',
                    extra: { reason, refreshCount, cols, rows },
                });
                this._sendAttachSnapshotRefresh(sessionId, entry, reason, refreshCount);
                return;
            }
            if (!this._omtcSupportsPtyResizeConfirmation(sessionId)) {
                this._sendLegacyAttachSnapshotRefresh(sessionId, entry, reason, refreshCount, cols, rows);
                return;
            }
            if (entry.scheduler?.matchesConfirmedPtyGeometry?.(cols, rows)) {
                this._sendAttachSnapshotRefresh(sessionId, entry, reason, refreshCount);
                return;
            }
            entry.attachSnapshotResizeTarget = {
                cols,
                rows,
                reason,
                refreshCount,
                ws: entry.ws,
                attempts: 0,
                retryTimer: null,
            };
            this._recordTerminalOperation(entry, 'attach-snapshot-refresh', {
                phase: 'await-resize-confirmation',
                extra: { reason, refreshCount, cols, rows },
            });
            this._sendAttachSnapshotResizeTarget(sessionId, entry, entry.attachSnapshotResizeTarget);
            this._syncSessionLoadingVisibility(sessionId, entry);
        }, 75);
        entry.attachSnapshotRefreshTimer = timer;
    }

    // Filter out terminal query AND response escape sequences.
    // xterm.js sends queries on open (DA, DSR, OSC, DECRQM) which get
    // echoed by the PTY. When the ring buffer snapshot is replayed,
    // xterm.js also generates RESPONSES (CPR, DECRPM, DA) that would
    // be sent back to the PTY and stored as visible garbage.
    _filterTerminalQueries(data, options = null) {
        const allowResponses = options?.allowResponses === true;
        // Queries (xterm.js → PTY):
        // \x1b[c, \x1b[0c        — DA1 query
        // \x1b[>c, \x1b[>0c      — DA2 query
        // \x1b[6n, \x1b[?6n      — DSR (cursor position query)
        // \x1b]10;?\x07           — OSC 10 foreground color query
        // \x1b]11;?\x07           — OSC 11 background color query
        // \x1b[?NNN$p             — DECRQM query
        //
        // Responses (xterm.js generates these from snapshot replay):
        // \x1b[row;colR           — CPR (Cursor Position Report)
        // \x1b[?mode;val$y        — DECRPM response
        // \x1b[?params;...c       — DA1 response
        // \x1b[>params;...c       — DA2 response
        const queryRe = /\x1b\[(?:0?c|>0?c)|\x1b\[\??\d*n|\x1b\[\??\d+\$p|\x1b\]\d+;[^\x07\x1b]*(?:\x07|\x1b\\)/g;
        const responseRe = /\x1b\[\??\d+;\d+\$y|\x1b\[(?:\d+;\d+|\?)R|\x1b\[[>?][\d;]*c/g;
        let filtered = data.replace(queryRe, '');
        if (!allowResponses) filtered = filtered.replace(responseRe, '');
        return filtered || null;
    }

    _queueSessionBootstrapInput(sessionId, cmd, deviceId = '') {
        if (!sessionId || !cmd) return;
        this._clearSessionBootstrapInput(sessionId);
        (this._pendingSessionBootstrapInput ||= new Map()).set(sessionId, {
            cmd: String(cmd),
            deviceId: String(deviceId || ''),
            createdAt: Date.now(),
            maxWaitMs: 30_000,
            timer: null,
            dueAt: 0,
        });
    }

    _clearSessionBootstrapInput(sessionId) {
        const pending = this._pendingSessionBootstrapInput?.get(sessionId);
        if (!pending) return;
        if (pending.timer) clearTimeout(pending.timer);
        this._pendingSessionBootstrapInput.delete(sessionId);
    }

    _scheduleSessionBootstrapInput(sessionId, delayMs = 250) {
        const pending = this._pendingSessionBootstrapInput?.get(sessionId);
        if (!pending) return;
        const dueAt = Date.now() + delayMs;
        if (pending.timer && pending.dueAt > 0 && pending.dueAt <= dueAt) return;
        if (pending.timer) clearTimeout(pending.timer);
        pending.dueAt = dueAt;
        pending.timer = setTimeout(() => {
            const job = this._pendingSessionBootstrapInput?.get(sessionId);
            if (!job) return;
            job.timer = null;
            job.dueAt = 0;
            const entry = this.terminals?.[sessionId];
            if (entry && (entry.disposed || entry.ended || entry.isAcp)) {
                this._pendingSessionBootstrapInput.delete(sessionId);
                return;
            }
            if (!entry || !entry.e2eReady) {
                if (Date.now() - job.createdAt < job.maxWaitMs) {
                    this._scheduleSessionBootstrapInput(sessionId, 600);
                } else {
                    this._pendingSessionBootstrapInput.delete(sessionId);
                }
                return;
            }
            const sent = this._sendInput?.(sessionId, `${job.cmd}\r`, entry.ws);
            if (sent === false) {
                if (Date.now() - job.createdAt < job.maxWaitMs) {
                    this._scheduleSessionBootstrapInput(sessionId, 600);
                } else {
                    this._pendingSessionBootstrapInput.delete(sessionId);
                }
                return;
            }
            this._pendingSessionBootstrapInput.delete(sessionId);
            if (job.deviceId) this._deviceAcpAgents?.delete(job.deviceId);
            const installJob = this._acpInstallJobs?.get(sessionId);
            if (installJob && installJob.status === 'connecting') {
                installJob.status = 'running';
                installJob.startedAt = Date.now();
                installJob.stageKey = 'running';
                this._ensureAcpInstallElapsedTimer();
                this._updateAcpInstallStatusBar();
            }
        }, delayMs);
    }

    _startAcpInstallJob({
        sessionId,
        deviceId,
        agentId,
        agentName,
        rawCmd,
        shellCmd = '',
        clientOs = '',
        usesNpm = false,
    }) {
        if (!sessionId) return;
        (this._acpInstallJobs ||= new Map()).set(sessionId, {
            sessionId,
            deviceId: String(deviceId || ''),
            agentId: String(agentId || ''),
            agentName: String(agentName || agentId || 'Agent'),
            rawCmd: String(rawCmd || ''),
            shellCmd: String(shellCmd || ''),
            clientOs: String(clientOs || ''),
            usesNpm: Boolean(usesNpm),
            status: 'connecting', // connecting | running | verifying | succeeded | failed
            stageKey: 'connecting',
            percent: null,
            exitCode: null,
            errorHintKey: '',
            verifiedReady: false,
            startedAt: Date.now(),
            durationMs: null,
            outputTail: '',
            dismissed: false,
            mirrorPickerOpen: false,
        });
        this._ensureAcpInstallElapsedTimer();
        this._updateAcpInstallStatusBar();
    }

    _clearAcpInstallJob(sessionId) {
        if (!this._acpInstallJobs?.delete(sessionId)) return;
        this._stopAcpInstallElapsedTimerIfIdle();
        this._updateAcpInstallStatusBar();
    }

    _ensureAcpInstallElapsedTimer() {
        if (this._acpInstallElapsedTimer) return;
        this._acpInstallElapsedTimer = setInterval(() => {
            if (!this._hasActiveAcpInstallJob()) {
                this._stopAcpInstallElapsedTimerIfIdle();
                return;
            }
            if (this._acpInstallJobs?.has(this.currentSessionId)) {
                this._updateAcpInstallStatusBar();
            }
        }, 1000);
    }

    _hasActiveAcpInstallJob() {
        if (!this._acpInstallJobs?.size) return false;
        for (const job of this._acpInstallJobs.values()) {
            if (job.status === 'connecting' || job.status === 'running' || job.status === 'verifying') {
                return true;
            }
        }
        return false;
    }

    _stopAcpInstallElapsedTimerIfIdle() {
        if (this._acpInstallElapsedTimer && !this._hasActiveAcpInstallJob()) {
            clearInterval(this._acpInstallElapsedTimer);
            this._acpInstallElapsedTimer = null;
        }
    }

    _formatInstallElapsed(ms) {
        const totalSec = Math.max(0, Math.floor((ms || 0) / 1000));
        const mins = Math.floor(totalSec / 60);
        const secs = totalSec % 60;
        if (mins > 0) return `${mins}m ${String(secs).padStart(2, '0')}s`;
        return `${secs}s`;
    }

    _stripInstallAnsi(chunk) {
        const text = typeof chunk === 'string'
            ? chunk
            : (chunk instanceof Uint8Array ? new TextDecoder('utf-8', { fatal: false }).decode(chunk) : String(chunk || ''));
        return text
            .replace(/\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)/g, '')
            .replace(/\x1b\[[0-?]*[ -/]*[@-~]/g, '')
            .replace(/\r/g, '\n');
    }

    _diagnoseAcpInstallFailure(tail) {
        const s = String(tail || '');
        if (/ETIMEDOUT|ECONNRESET|ECONNREFUSED|ENOTFOUND|EAI_AGAIN|socket hang up|Could not resolve|Failed to connect|curl: \((?:6|7|28|35|52|56)\)|fetch failed|network timeout/i.test(s)) {
            return 'acp_install_err_network';
        }
        if (/EACCES|EPERM|permission denied/i.test(s)) {
            return 'acp_install_err_permission';
        }
        if (/npm:.*not found|'npm' is not recognized|command not found.*npm|not recognized.*npm/i.test(s)) {
            return 'acp_install_err_no_npm';
        }
        if (/curl:.*not found|'curl' is not recognized|command not found.*curl/i.test(s)) {
            return 'acp_install_err_no_curl';
        }
        return 'acp_install_err_generic';
    }

    _feedAcpInstallOutput(sessionId, chunk) {
        const job = this._acpInstallJobs?.get(sessionId);
        if (!job || job.status === 'succeeded' || job.status === 'failed' || job.status === 'verifying' || job.status === 'cancelled') return;
        const plain = this._stripInstallAnsi(chunk);
        if (!plain) return;
        job.outputTail = (job.outputTail + plain).slice(-8192);

        if (job.status === 'running') {
            const exitMatch = plain.match(/OMT_AGENT_INSTALL_EXIT:(\d+)/)
                || job.outputTail.match(/OMT_AGENT_INSTALL_EXIT:(\d+)/);
            if (exitMatch) {
                const code = Number(exitMatch[1]);
                job.exitCode = Number.isFinite(code) ? code : 1;
                job.durationMs = Math.max(0, Date.now() - job.startedAt);
                if (job.exitCode === 0) {
                    job.status = 'verifying';
                    job.percent = 95;
                    job.dismissed = false;
                    this._updateAcpInstallStatusBar();
                    void this._verifyAcpInstallCompletion(job);
                } else {
                    job.status = 'failed';
                    job.percent = 100;
                    job.errorHintKey = this._diagnoseAcpInstallFailure(job.outputTail);
                    job.dismissed = false;
                    this._stopAcpInstallElapsedTimerIfIdle();
                    this._updateAcpInstallStatusBar();
                }
                return;
            }

            let changed = false;
            const pctMatches = [...plain.matchAll(/\b(\d{1,3}(?:\.\d)?)%/g)];
            if (pctMatches.length) {
                const pct = Math.min(95, Math.max(0, Math.round(parseFloat(pctMatches.at(-1)[1]))));
                if (Number.isFinite(pct) && pct !== job.percent) {
                    job.percent = pct;
                    job.stageKey = 'downloading_pct';
                    changed = true;
                }
            } else if (/added \d+ packages?|changed \d+ packages?|successfully installed|installed to/i.test(plain)) {
                if (job.stageKey !== 'finalizing') {
                    job.stageKey = 'finalizing';
                    job.percent = Math.max(job.percent || 0, 88);
                    changed = true;
                }
            } else if (/reify:|idealTree|extract:|unpacking|extracting/i.test(plain)) {
                if (job.stageKey !== 'extracting') {
                    job.stageKey = 'extracting';
                    changed = true;
                }
            } else if (/npm http fetch|GET https?:\/\/|downloading|fetching/i.test(plain)) {
                if (job.stageKey !== 'fetching') {
                    job.stageKey = 'fetching';
                    changed = true;
                }
            }
            if (changed && this.currentSessionId === sessionId) {
                this._updateAcpInstallStatusBar();
            }
        }
    }

    async _verifyAcpInstallCompletion(job) {
        if (!job) return;
        const devId = job.deviceId;
        if (devId) this._deviceAcpAgents?.delete(devId);
        let ready = false;
        try {
            const target = devId && typeof this._deviceViewerTarget === 'function'
                ? this._deviceViewerTarget(devId)
                : null;
            if (target && typeof this._requestDeviceCatalog === 'function') {
                await Promise.race([
                    this._requestDeviceCatalog(target, null),
                    new Promise((resolve) => setTimeout(resolve, 4000)),
                ]);
                const list = this._deviceAcpAgents?.get(devId) || [];
                ready = list.some((a) => a && a.id === job.agentId && a.available);
            }
        } catch (_) {}
        if (job.status !== 'verifying') return;
        job.verifiedReady = ready;
        job.status = 'succeeded';
        job.percent = 100;
        this._stopAcpInstallElapsedTimerIfIdle();
        this._updateAcpInstallStatusBar();
        if (this.currentSessionId !== job.sessionId) {
            this.showToast?.(this.t('acp_install_bg_done_toast', { name: job.agentName }), 'success');
        }
    }

    _updateAcpInstallStatusBar() {
        const bar = document.getElementById('acpInstallStatusBar');
        if (!bar) return;
        const job = this.currentSessionId ? this._acpInstallJobs?.get(this.currentSessionId) : null;
        if (!job || job.dismissed) {
            bar.hidden = true;
            return;
        }
        bar.hidden = false;
        const isDeterminate = typeof job.percent === 'number' && Number.isFinite(job.percent) && job.percent > 0;
        const isActive = job.status === 'connecting' || job.status === 'running' || job.status === 'verifying';
        bar.className = `acp-install-status-bar is-${job.status}` + (isActive && !isDeterminate ? ' is-indeterminate' : '');

        const iconEl = document.getElementById('acpInstallBarIcon');
        const titleEl = document.getElementById('acpInstallBarTitle');
        const elapsedEl = document.getElementById('acpInstallBarElapsed');
        const detailEl = document.getElementById('acpInstallBarDetail');
        const fillEl = document.getElementById('acpInstallBarFill');
        const createBtn = document.getElementById('acpInstallBarCreateBtn');
        const cancelBtn = document.getElementById('acpInstallBarCancelBtn');
        const retryMirrorBtn = document.getElementById('acpInstallBarRetryMirrorBtn');
        const retryBtn = document.getElementById('acpInstallBarRetryBtn');
        const editBtn = document.getElementById('acpInstallBarEditBtn');
        const recheckBtn = document.getElementById('acpInstallBarRecheckBtn');
        const mirrorPicker = document.getElementById('acpInstallMirrorPicker');

        if (iconEl) {
            iconEl.textContent = job.status === 'succeeded' ? '✓' : (job.status === 'failed' || job.status === 'cancelled') ? '✕' : '';
        }
        const tr = (k, vars) => (typeof this.t === 'function' ? this.t(k, vars) : k);
        if (titleEl) {
            if (job.status === 'connecting') titleEl.textContent = tr('acp_install_bar_connecting', { name: job.agentName });
            else if (job.status === 'running') titleEl.textContent = tr('acp_install_bar_running', { name: job.agentName });
            else if (job.status === 'verifying') titleEl.textContent = tr('acp_install_bar_verifying', { name: job.agentName });
            else if (job.status === 'succeeded') titleEl.textContent = tr('acp_install_bar_succeeded', { name: job.agentName });
            else if (job.status === 'cancelled') titleEl.textContent = tr('acp_install_bar_cancelled', { name: job.agentName });
            else titleEl.textContent = tr('acp_install_bar_failed', { name: job.agentName, code: job.exitCode ?? 1 });
        }
        if (elapsedEl) {
            const ms = job.durationMs != null ? job.durationMs : Math.max(0, Date.now() - job.startedAt);
            elapsedEl.textContent = tr('acp_install_elapsed', { time: this._formatInstallElapsed(ms) });
        }
        if (detailEl) {
            if (job.status === 'connecting') {
                detailEl.textContent = tr('acp_install_stage_connecting');
            } else if (job.status === 'running') {
                if (job.stageKey === 'downloading_pct' && job.percent != null) {
                    detailEl.textContent = tr('acp_install_stage_downloading_pct', { pct: job.percent });
                } else if (job.stageKey === 'fetching') {
                    detailEl.textContent = tr('acp_install_stage_fetching');
                } else if (job.stageKey === 'extracting') {
                    detailEl.textContent = tr('acp_install_stage_extracting');
                } else if (job.stageKey === 'finalizing') {
                    detailEl.textContent = tr('acp_install_stage_finalizing');
                } else {
                    detailEl.textContent = tr('acp_install_stage_running');
                }
            } else if (job.status === 'verifying') {
                detailEl.textContent = tr('acp_install_stage_finalizing');
            } else if (job.status === 'succeeded') {
                detailEl.textContent = job.verifiedReady
                    ? tr('acp_install_stage_succeeded_ready')
                    : tr('acp_install_stage_succeeded_hint');
            } else if (job.status === 'cancelled') {
                detailEl.textContent = tr('acp_install_stage_cancelled');
            } else {
                detailEl.textContent = tr(job.errorHintKey || 'acp_install_err_generic');
            }
        }
        if (fillEl) {
            fillEl.style.width = isActive && !isDeterminate ? '' : `${Math.min(100, Math.max(0, job.percent || 0))}%`;
        }
        const canRetry = job.status === 'failed' || job.status === 'cancelled';
        if (createBtn) {
            createBtn.hidden = job.status !== 'succeeded';
            createBtn.textContent = tr('acp_install_create_now', { name: job.agentName });
        }
        if (cancelBtn) cancelBtn.hidden = !isActive;
        if (retryMirrorBtn) retryMirrorBtn.hidden = !(canRetry && job.usesNpm);
        if (retryBtn) retryBtn.hidden = !canRetry;
        if (editBtn) editBtn.hidden = !canRetry;
        if (recheckBtn) recheckBtn.hidden = !(job.status === 'running' || (job.status === 'succeeded' && !job.verifiedReady));
        if (mirrorPicker) {
            const showPicker = Boolean(canRetry && job.usesNpm && job.mirrorPickerOpen);
            mirrorPicker.hidden = !showPicker;
            if (showPicker) this._renderAcpInstallMirrorCandidates();
        }
    }

    _acpInstallMirrorCandidates() {
        const tr = (k, fb) => (typeof this.t === 'function' ? this.t(k) : fb);
        return [
            { label: tr('acp_install_mirror_official', 'Official npm'), region: tr('acp_install_mirror_region_global', 'Global default'), url: 'https://registry.npmjs.org' },
            { label: tr('acp_install_mirror_npmmirror', 'npmmirror (Aliyun)'), region: tr('acp_install_mirror_region_cn', 'China mainland'), url: 'https://registry.npmmirror.com' },
            { label: tr('acp_install_mirror_tencent', 'Tencent Cloud'), region: tr('acp_install_mirror_region_cn', 'China mainland'), url: 'https://mirrors.cloud.tencent.com/npm/' },
            { label: tr('acp_install_mirror_huawei', 'Huawei Cloud'), region: tr('acp_install_mirror_region_cn', 'China mainland'), url: 'https://repo.huaweicloud.com/repository/npm/' },
        ];
    }

    _renderAcpInstallMirrorCandidates() {
        const listEl = document.getElementById('acpInstallMirrorCandidates');
        const inputEl = document.getElementById('acpInstallMirrorInput');
        if (!listEl) return;
        const norm = (u) => String(u || '').trim().replace(/\/+$/, '').toLowerCase();
        const currentUrl = norm(inputEl?.value || '');
        listEl.textContent = '';
        for (const item of this._acpInstallMirrorCandidates()) {
            const btn = document.createElement('button');
            btn.type = 'button';
            const active = currentUrl === norm(item.url);
            btn.className = 'acp-install-mirror-chip' + (active ? ' is-active' : '');
            btn.setAttribute('role', 'option');
            btn.setAttribute('aria-selected', String(active));
            btn.dataset.act = 'acp-install-pick-mirror';
            btn.dataset.argUrl = item.url;
            const nameSpan = document.createElement('span');
            nameSpan.textContent = item.label;
            btn.appendChild(nameSpan);
            if (item.region) {
                const regionSpan = document.createElement('span');
                regionSpan.className = 'omt-npm-mirror-region';
                regionSpan.textContent = item.region;
                btn.appendChild(regionSpan);
            }
            listEl.appendChild(btn);
        }
    }

    _toggleAcpInstallMirrorPicker() {
        const job = this.currentSessionId ? this._acpInstallJobs?.get(this.currentSessionId) : null;
        if (!job || !job.usesNpm) return;
        job.mirrorPickerOpen = !job.mirrorPickerOpen;
        if (job.mirrorPickerOpen) {
            const inputEl = document.getElementById('acpInstallMirrorInput');
            if (inputEl) {
                const match = job.rawCmd.match(/--registry(?:=|\s+)(\S+)/i);
                const active = match ? match[1] : '';
                const pref = this._readAcpInstallNpmRegistryPref?.() || 'https://registry.npmmirror.com';
                // Suggest an alternate mirror if the current one just failed
                inputEl.value = (active && active === pref)
                    ? (pref.includes('npmmirror') ? 'https://mirrors.cloud.tencent.com/npm/' : 'https://registry.npmmirror.com')
                    : pref;
            }
        }
        this._updateAcpInstallStatusBar();
        if (job.mirrorPickerOpen) {
            const inputEl = document.getElementById('acpInstallMirrorInput');
            if (inputEl && !inputEl.dataset.enterBound) {
                inputEl.dataset.enterBound = '1';
                inputEl.addEventListener('keydown', (ev) => {
                    if (ev.key === 'Enter' && !ev.isComposing) {
                        ev.preventDefault();
                        this._applyAcpInstallMirrorAndRetry();
                    }
                });
            }
            inputEl?.focus?.();
        }
    }

    _pickAcpInstallMirrorCandidate(url) {
        const inputEl = document.getElementById('acpInstallMirrorInput');
        if (inputEl && url) {
            inputEl.value = url;
            inputEl.focus?.();
        }
        this._renderAcpInstallMirrorCandidates();
    }

    _applyAcpInstallMirrorAndRetry() {
        const inputEl = document.getElementById('acpInstallMirrorInput');
        const registryUrl = (inputEl?.value || '').trim();
        if (!registryUrl) {
            inputEl?.focus?.();
            return;
        }
        this._writeAcpInstallNpmRegistryPref?.(registryUrl);
        this._retryAcpInstallJob({ registryUrl });
    }

    _cancelActiveAcpInstallJob() {
        const sid = this.currentSessionId;
        const job = sid ? this._acpInstallJobs?.get(sid) : null;
        if (!job) return;
        if (job.status !== 'connecting' && job.status !== 'running' && job.status !== 'verifying') return;
        const wasConnecting = job.status === 'connecting';
        this._clearSessionBootstrapInput?.(sid);
        job.status = 'cancelled';
        job.durationMs = Math.max(0, Date.now() - job.startedAt);
        job.percent = 100;
        job.mirrorPickerOpen = false;
        this._stopAcpInstallElapsedTimerIfIdle();
        if (!wasConnecting) {
            const entry = this.terminals?.[sid];
            if (entry && !entry.disposed && !entry.ended && entry.e2eReady) {
                this._sendInput?.(sid, '\x03', entry.ws);
            }
        }
        this._updateAcpInstallStatusBar();
    }

    async _createSessionFromCompletedInstall() {
        const job = this.currentSessionId ? this._acpInstallJobs?.get(this.currentSessionId) : null;
        if (!job) return;
        if (job.deviceId) this._deviceAcpAgents?.delete(job.deviceId);
        await this.openNewSessionDialog?.(job.deviceId, {
            sessionKind: 'acp',
            agentId: job.agentId,
        });
    }

    _retryAcpInstallJob({ registryUrl = null } = {}) {
        const sid = this.currentSessionId;
        const job = sid ? this._acpInstallJobs?.get(sid) : null;
        const entry = sid ? this.terminals?.[sid] : null;
        if (!job || !entry || entry.disposed || entry.ended) return;
        let nextCmd = job.rawCmd;
        if (registryUrl !== null && typeof this._applyNpmMirrorToCommand === 'function') {
            nextCmd = this._applyNpmMirrorToCommand(nextCmd, registryUrl);
            this._writeAcpInstallNpmMirrorPref?.(!/^https?:\/\/registry\.npmjs\.org\/?$/i.test(registryUrl));
        }
        const wrapped = typeof this._wrapInstallCommandWithSentinel === 'function'
            ? this._wrapInstallCommandWithSentinel(nextCmd, job.shellCmd, job.clientOs)
            : nextCmd;
        job.rawCmd = nextCmd;
        job.status = 'running';
        job.stageKey = 'running';
        job.percent = null;
        job.exitCode = null;
        job.errorHintKey = '';
        job.durationMs = null;
        job.startedAt = Date.now();
        job.outputTail = '';
        job.dismissed = false;
        job.mirrorPickerOpen = false;
        this._ensureAcpInstallElapsedTimer();
        this._updateAcpInstallStatusBar();
        this._sendInput?.(sid, `${wrapped}\r`, entry.ws);
    }

    async _editAcpInstallCommand() {
        const job = this.currentSessionId ? this._acpInstallJobs?.get(this.currentSessionId) : null;
        if (!job) return;
        await this.openNewSessionDialog?.(job.deviceId, {
            sessionKind: 'acp',
            agentId: job.agentId,
        });
    }

    async _recheckActiveAcpInstallJob() {
        const job = this.currentSessionId ? this._acpInstallJobs?.get(this.currentSessionId) : null;
        if (!job || !job.deviceId) return;
        this._deviceAcpAgents?.delete(job.deviceId);
        const target = typeof this._deviceViewerTarget === 'function'
            ? this._deviceViewerTarget(job.deviceId)
            : null;
        if (!target || typeof this._requestDeviceCatalog !== 'function') return;
        try {
            await this._requestDeviceCatalog(target, null);
        } catch (_) {}
        const list = this._deviceAcpAgents?.get(job.deviceId) || [];
        if (list.some((a) => a && a.id === job.agentId && a.available)) {
            job.verifiedReady = true;
            job.status = 'succeeded';
            job.percent = 100;
            if (job.durationMs == null) job.durationMs = Math.max(0, Date.now() - job.startedAt);
            this._stopAcpInstallElapsedTimerIfIdle();
        }
        this._updateAcpInstallStatusBar();
    }

    _dismissActiveAcpInstallBar() {
        const job = this.currentSessionId ? this._acpInstallJobs?.get(this.currentSessionId) : null;
        if (!job) return;
        job.dismissed = true;
        this._updateAcpInstallStatusBar();
    }

    _appendLiveOutput(entry, chunk) {
        if (!entry || !entry.term) return;
        if (this._pendingSessionBootstrapInput?.has(entry.sessionId)) {
            this._scheduleSessionBootstrapInput(entry.sessionId, 250);
        }
        if (this._acpInstallJobs?.has(entry.sessionId)) {
            this._feedAcpInstallOutput(entry.sessionId, chunk);
        }
        if (this._agentWatchedSessions?.has(entry.sessionId)) {
            this._agentNotifySessionEvent?.('pty_output', entry.sessionId, { chunk });
        }
        if (!entry.renderBuffer) entry.renderBuffer = [];
        entry.renderBuffer.push(chunk);
        this._enforceRenderBufferHardLimit(entry);
        if (entry.splitFrozen) return;
        // Watchdog paused: keep queueing (bounded by the hard limit above)
        // but never schedule a flush — resumeOutputWatchdog restarts it.
        if (entry.outputWatchdogPaused) return;
        if (this._outputWatchdogBannerVisible) this._updateOutputWatchdogBanner();
        if (!entry.renderFlushPending) {
            entry.renderFlushPending = true;
            const renderFlushMs = this._readTerminalAdvancedSettings().renderFlushMs;
            entry.renderFlushTimer = setTimeout(() => {
                entry.renderFlushTimer = null;
                this._flushRenderBuffer(entry.term, entry);
            }, renderFlushMs);
        }
    }

    _clearRenderFlushTimer(entry) {
        if (!entry || !entry.renderFlushTimer) return;
        clearTimeout(entry.renderFlushTimer);
        entry.renderFlushTimer = null;
    }

    _sanitizeTerminalOutputForWrite(data) {
        const output = typeof window !== 'undefined' && window.__omtTerminalOutput;
        if (!output || typeof output.sanitizeFullScreenRedrawPrefix !== 'function') return data;
        return output.sanitizeFullScreenRedrawPrefix(data);
    }

    _scheduleTerminalBottomReconcile(entry, writeEpoch = null, forceRefresh = false) {
        if (!entry || !entry.term || entry.disposed === true) return false;
        const expectedEpoch = writeEpoch ?? (entry.xtermWriteEpoch || 0);
        entry.bottomReconcileEpoch = expectedEpoch;
        entry.bottomReconcileForceRefresh = entry.bottomReconcileForceRefresh === true || forceRefresh === true;
        if (entry.bottomReconcileRaf != null) return true;
        const raf = typeof requestAnimationFrame === 'function'
            ? requestAnimationFrame
            : (cb) => setTimeout(cb, 0);
        entry.bottomReconcileRaf = raf(() => {
            entry.bottomReconcileRaf = null;
            const forceRefreshAfterRender = entry.bottomReconcileForceRefresh === true;
            entry.bottomReconcileForceRefresh = false;
            if (entry.disposed === true || (entry.xtermWriteEpoch || 0) !== entry.bottomReconcileEpoch) return;
            if (entry.snapshotReplay && entry.snapshotReplay.phase !== 'live') return;
            const scrollState = entry.scrollState;
            if (!scrollState || !scrollState.shouldFollow(entry.term)) return;
            const wasAtBottom = scrollState.isAtBottom?.(entry.term) === true;
            scrollState.scrollToBottom(entry.term);
            const shouldRefresh = forceRefreshAfterRender || !wasAtBottom;
            if (shouldRefresh) {
                const rows = entry.term.rows;
                if (Number.isFinite(rows) && rows > 0) {
                    try { entry.term.refresh(0, rows - 1); } catch (e) {}
                }
            }
            this._recordTerminalOperation(entry, 'bottom-reconcile', { phase: 'post-render' });
        });
        return true;
    }

    _writeTracked(entry, data, callback) {
        if (!entry || !entry.term) return;
        // Selection freeze: while a selection overlay menu is open the
        // terminal content must not move — output would scroll the selection
        // away and a copy would grab the wrong text. Same queue-and-drain
        // shape as the watchdog pause below.
        if (entry.selectionFrozen) {
            this._enqueuePausedOutput(entry, data);
            this._recordTerminalOperation(entry, 'xterm-write', { phase: 'selection-frozen-enqueued', input: data });
            if (callback) callback();
            return;
        }
        // Output watchdog (R10). Pause check first: while paused, nothing
        // reaches xterm; everything (control sequences included) queues in
        // order and drains after the user resumes.
        if (entry.outputWatchdogPaused) {
            this._enqueuePausedOutput(entry, data);
            this._recordTerminalOperation(entry, 'xterm-write', { phase: 'watchdog-enqueued', input: data });
            if (callback) callback();
            return;
        }
        let watchdogLen = data instanceof Uint8Array ? data.byteLength : (data ? data.length : 0);
        if (watchdogLen > 0) {
            // Backlog queued before the last resume flushes without feeding
            // the window, so catching up on a large queue cannot instantly
            // re-pause; only post-resume arrivals count toward the trigger.
            if (entry.outputWatchdogBacklogRemaining > 0) {
                const consumed = Math.min(entry.outputWatchdogBacklogRemaining, watchdogLen);
                entry.outputWatchdogBacklogRemaining -= consumed;
                watchdogLen -= consumed;
            }
            if (watchdogLen > 0 && this._outputWatchdogAccountWrite(entry, watchdogLen) > this._outputWatchdogLimitBytes) {
                entry.outputWatchdogPaused = true;
                this._enqueuePausedOutput(entry, data);
                this._recordTerminalOperation(entry, 'xterm-write', { phase: 'watchdog-paused', input: data });
                this._updateOutputWatchdogBanner();
                if (callback) callback();
                return;
            }
        }
        const output = typeof window !== 'undefined' && window.__omtTerminalOutput;
        this._recordTerminalOperation(entry, 'xterm-write', { phase: 'before', input: data });
        if (
            output &&
            typeof output.shouldDeferFullScreenRedrawWrite === 'function' &&
            output.shouldDeferFullScreenRedrawWrite(entry, data)
        ) {
            if (entry.snapshotReplay && entry.snapshotReplay.phase !== 'live') {
                entry.deferredFullScreenRedraw = null;
                entry.deferredFullScreenRedrawTail = null;
                entry.deferredRedrawBytes = 0;
                this._recordTerminalOperation(entry, 'xterm-write', { phase: 'discarded-snapshot-replay-redraw', input: data });
                if (callback) callback();
                return;
            }
            entry.deferredFullScreenRedraw = data;
            entry.deferredFullScreenRedrawTail = [];
            entry.deferredRedrawBytes = this._chunkByteLength(data);
            this._enforceRenderBufferHardLimit(entry);
            this._recordTerminalOperation(entry, 'xterm-write', { phase: 'deferred-scrollback', input: data });
            if (callback) callback();
            return;
        }
        // Once a full-screen redraw is deferred, preserve every later write behind
        // it. Writing incremental output now and the older redraw on return-to-bottom
        // reverses terminal order and can leave the newest rows missing.
        if (entry.deferredFullScreenRedraw) {
            if (!entry.deferredFullScreenRedrawTail) entry.deferredFullScreenRedrawTail = [];
            if (!Number.isFinite(entry.deferredRedrawBytes)) {
                entry.deferredRedrawBytes = this._chunkByteLength(entry.deferredFullScreenRedraw)
                    + entry.deferredFullScreenRedrawTail.reduce((sum, part) => sum + this._chunkByteLength(part), 0);
            }
            entry.deferredFullScreenRedrawTail.push(data);
            entry.deferredRedrawBytes += this._chunkByteLength(data);
            this._enforceRenderBufferHardLimit(entry);
            this._recordTerminalOperation(entry, 'xterm-write', { phase: 'deferred-scrollback-tail', input: data });
            if (callback) callback();
            return;
        }
        const followAfterWrite = entry.scrollState?.shouldFollow?.(entry.term) === true;
        const forceBottomRefresh = entry.forceBottomRefreshOnNextWrite === true;
        entry.forceBottomRefreshOnNextWrite = false;
        const writeEpoch = entry.xtermWriteEpoch || 0;
        entry.xtermWritePendingCount = (entry.xtermWritePendingCount || 0) + 1;
        entry.xtermWritePending = true;
        const done = () => {
            // gitea#8 round-4 Q03: the count is PHYSICAL, not per-
            // connection — it must return to zero when the bytes really
            // drained, or a detach that zeroed it early lets the next
            // writer's reset jump ahead of a still-parsing write. Only
            // the business follow-ups are epoch-guarded.
            entry.xtermWritePendingCount = Math.max(0, (entry.xtermWritePendingCount || 1) - 1);
            entry.xtermWritePending = entry.xtermWritePendingCount > 0;
            if (!entry.xtermWritePending && entry.onXtermWriteDrained) entry.onXtermWriteDrained();
            if ((entry.xtermWriteEpoch || 0) !== writeEpoch) return;
            this._recordTerminalOperation(entry, 'xterm-write', { phase: 'after-drain', input: data });
            if (followAfterWrite) {
                this._scheduleTerminalBottomReconcile(entry, writeEpoch, forceBottomRefresh);
            }
            if (callback) callback();
        };
        // Large updates (a deferred full-screen redraw merged with its tails)
        // otherwise occupy xterm for one long task; xterm keeps parser state
        // across write() calls, so serving them as ordered slices keeps the
        // bytes identical while giving the renderer a chance to breathe
        // between chunks. Every slice is submitted SYNCHRONOUSLY in one
        // stack: chaining them from the previous slice's callback would let
        // an unrelated live write slip between the slices and reorder the
        // stream (xterm's own queue applies its 12 ms budget between them).
        const slicer = typeof window !== 'undefined'
            && window.__omtTerminalOutput
            && window.__omtTerminalOutput.chunkWriteSlices;
        const slices = slicer ? slicer(data) : [data];
        for (let i = 0; i < slices.length; i++) {
            entry.term.write(slices[i], i === slices.length - 1 ? done : undefined);
        }
    }

    _flushDeferredFullScreenRedraw(entry) {
        if (!entry || !entry.deferredFullScreenRedraw) return false;
        if (entry.snapshotReplay && entry.snapshotReplay.phase !== 'live') {
            const data = entry.deferredFullScreenRedraw;
            entry.deferredFullScreenRedraw = null;
            entry.deferredFullScreenRedrawTail = null;
            entry.deferredRedrawBytes = 0;
            this._recordTerminalOperation(entry, 'xterm-write', { phase: 'discarded-snapshot-replay-redraw', input: data });
            return false;
        }
        const buffer = entry.term?.buffer?.active;
        if (
            !buffer ||
            !Number.isFinite(buffer.viewportY) ||
            !Number.isFinite(buffer.baseY) ||
            buffer.viewportY < buffer.baseY
        ) {
            return false;
        }
        let data = entry.deferredFullScreenRedraw;
        const tail = entry.deferredFullScreenRedrawTail || [];
        entry.deferredFullScreenRedraw = null;
        entry.deferredFullScreenRedrawTail = null;
        entry.deferredRedrawBytes = 0;
        if (tail.length > 0) {
            const parts = [data, ...tail].map((part) => (
                part instanceof Uint8Array ? part : new TextEncoder().encode(part)
            ));
            const merged = new Uint8Array(parts.reduce((sum, part) => sum + part.byteLength, 0));
            let offset = 0;
            for (const part of parts) {
                merged.set(part, offset);
                offset += part.byteLength;
            }
            data = merged;
        }
        this._recordTerminalOperation(entry, 'xterm-write', { phase: 'flush-deferred-redraw', input: data });
        entry.forceBottomRefreshOnNextWrite = true;
        this._writeTracked(entry, data);
        return true;
    }

    // Flush render buffer in bounded chunks to avoid blocking the main thread.
    // If there's more data than MAX_CHUNK_PER_FLUSH, schedule another flush.
    _flushRenderBuffer(term, entry) {
        if (entry?.splitFrozen) {
            entry.renderFlushPending = false;
            return;
        }
        const MAX_CHUNK_PER_FLUSH = 64 * 1024;
        if (entry && (entry.outputWatchdogPaused || entry.selectionFrozen)) {
            entry.renderFlushPending = false;
            return;
        }
        const buf = entry?.renderBuffer;
        if (!buf || buf.length === 0) {
            if (entry) entry.renderFlushPending = false;
            return;
        }
        // Array identity owns the cursor, so replacing/clearing a queue also
        // resets its cursor. Consumed slots release their byte references.
        const heads = this._renderBufferHeads ||= new WeakMap();
        let index = heads.get(buf) || 0;
        const parts = [];
        let totalLen = 0;
        while (index < buf.length && totalLen < MAX_CHUNK_PER_FLUSH) {
            const part = buf[index];
            if (!part) { index++; continue; }
            const bytes = typeof part === 'string' ? new TextEncoder().encode(part)
                : new Uint8Array(part.buffer, part.byteOffset, part.byteLength);
            const take = Math.min(bytes.byteLength, MAX_CHUNK_PER_FLUSH - totalLen);
            if (take) parts.push(bytes.subarray(0, take));
            totalLen += take;
            if (take === bytes.byteLength) {
                buf[index++] = null;
            } else {
                buf[index] = bytes.subarray(take);
            }
        }
        const hasTail = index < buf.length;
        let data = parts[0];
        if (parts.length > 1) {
            data = new Uint8Array(totalLen);
            let offset = 0;
            for (const part of parts) { data.set(part, offset); offset += part.byteLength; }
        }
        this._recordTerminalOperation(entry, 'render-buffer-flush', {
            phase: hasTail ? 'chunked-before' : 'before',
            extra: { chunks: parts.length, totalLen, maxChunk: MAX_CHUNK_PER_FLUSH },
        });
        // A watchdog pause can synchronously re-enqueue this head. Restore
        // the untouched tail AFTER it, preserving the terminal byte order.
        entry.renderBuffer = [];
        if (!hasTail) entry.renderFlushPending = false;
        if (data) this._writeTracked(entry, this._sanitizeTerminalOutputForWrite(data), hasTail ? () => {
            setTimeout(() => this._flushRenderBuffer(term, entry), 0);
        } : undefined);
        if (hasTail) {
            if (entry.renderBuffer.length) {
                entry.renderBuffer = entry.renderBuffer.concat(buf.slice(index));
            } else if (index >= 1024 && index * 2 >= buf.length) {
                // Compact metadata occasionally, rather than shifting the
                // entire remaining array on each 64KiB flush.
                entry.renderBuffer = buf.slice(index);
            } else {
                heads.set(buf, index);
                entry.renderBuffer = buf;
            }
        }
    }

    // ── Output watchdog helpers (R10) ────────────────────────────────────

    _chunkByteLength(chunk) {
        return typeof chunk === 'string' ? new TextEncoder().encode(chunk).byteLength : (chunk?.byteLength || 0);
    }

    _renderBufferBytes(entry) {
        const buf = entry && entry.renderBuffer;
        if (!buf) return 0;
        let total = 0;
        for (const c of buf) total += this._chunkByteLength(c);
        return total;
    }

    // Record `n` flushed bytes into the entry's rolling window and return
    // the window total (pruned to _outputWatchdogWindowMs).
    _outputWatchdogAccountWrite(entry, n) {
        const now = Date.now();
        if (!entry.outputWatchdogWindow) entry.outputWatchdogWindow = [];
        entry.outputWatchdogWindow.push({ t: now, n });
        const cutoff = now - this._outputWatchdogWindowMs;
        let total = 0;
        const kept = [];
        for (const sample of entry.outputWatchdogWindow) {
            if (sample.t < cutoff) continue;
            kept.push(sample);
            total += sample.n;
        }
        entry.outputWatchdogWindow = kept;
        return total;
    }

    _enqueuePausedOutput(entry, data) {
        if (!entry.renderBuffer) entry.renderBuffer = [];
        entry.renderBuffer.push(data);
        this._enforceRenderBufferHardLimit(entry);
    }

    // The render queue and scrollback redraw share one payload budget.
    // A redraw plus its incremental tail is one ordered sequence: after
    // losing any part, discard it together and recover from a snapshot.
    _enforceRenderBufferHardLimit(entry) {
        const buf = entry.renderBuffer || [];
        const hardLimit = this._outputWatchdogBufferHardLimitBytes;
        let deferred = 0;
        if (entry.deferredFullScreenRedraw) {
            if (!Number.isFinite(entry.deferredRedrawBytes)) {
                entry.deferredRedrawBytes = this._chunkByteLength(entry.deferredFullScreenRedraw)
                    + (entry.deferredFullScreenRedrawTail || []).reduce((sum, part) => sum + this._chunkByteLength(part), 0);
            }
            deferred = entry.deferredRedrawBytes;
        }
        let total = this._renderBufferBytes(entry) + deferred;
        if (total <= hardLimit) return;
        let dropped = deferred;
        if (deferred) {
            entry.deferredFullScreenRedraw = null;
            entry.deferredFullScreenRedrawTail = null;
            entry.deferredRedrawBytes = 0;
            total -= deferred;
        }
        let idx = 0;
        while (idx < buf.length && total > hardLimit) {
            const n = this._chunkByteLength(buf[idx++]);
            total -= n;
            dropped += n;
        }
        if (idx) entry.renderBuffer = buf.slice(idx);
        entry.snapshotV2?.markDirty?.('render-hard-limit-drop');
        entry.outputWatchdogDroppedBytes = (entry.outputWatchdogDroppedBytes || 0) + dropped;
        // The small loss marker is metadata, outside the payload budget.
        if (!entry.renderBuffer) entry.renderBuffer = [];
        entry.renderBuffer.unshift('\r\n[omt: dropped ' + this._formatWatchdogBytes(dropped) + ' of terminal output]\r\n');
        const sessionId = Object.keys(this.terminals || {}).find((id) => this.terminals[id] === entry);
        if (sessionId && entry.e2eReady && entry.ws?.readyState === WebSocket.OPEN) {
            const outcome = this._snapshotV2TryRequest(sessionId, entry, 'render-hard-limit-drop');
            if (outcome !== 'v2' && outcome !== 'v2-parked') {
                entry.attachSnapshotRefreshCount = 0;
                this._scheduleAttachSnapshotRefresh(sessionId, entry, 'render-hard-limit-drop');
            }
        }
        if (this._outputWatchdogBannerVisible) this._updateOutputWatchdogBanner();
    }

    _formatWatchdogBytes(n) {
        if (n >= 1048576) return (n / 1048576).toFixed(1) + ' MB';
        if (n >= 1024) return (n / 1024).toFixed(1) + ' KB';
        return n + ' B';
    }

    // Show/hide the banner from live state: visible iff some entry is
    // paused; the stats line reports queued + dropped bytes.
    _updateOutputWatchdogBanner() {
        const el = document.getElementById('outputWatchdogBanner');
        if (!el) return;
        if (this._splitView) {
            el.style.display = 'none';
            this._outputWatchdogBannerVisible = false;
            for (const pane of this._splitView.panes.values()) {
                const entry = this.terminals?.[pane.sid];
                const visible = !!entry?.outputWatchdogPaused;
                const banner = this._splitRenderSessionBanner(pane, el, visible);
                if (!visible) continue;
                this._outputWatchdogBannerVisible = true;
                banner.querySelector('.output-watchdog-stats').textContent = this._terminalT('output_watchdog_stats', {
                    queued: this._formatWatchdogBytes(this._renderBufferBytes(entry)),
                    dropped: this._formatWatchdogBytes(entry.outputWatchdogDroppedBytes || 0),
                });
            }
            return;
        }
        let paused = 0;
        let queued = 0;
        let dropped = 0;
        Object.values(this.terminals || {}).forEach((entry) => {
            if (!entry || !entry.outputWatchdogPaused) return;
            paused += 1;
            queued += this._renderBufferBytes(entry);
            dropped += entry.outputWatchdogDroppedBytes || 0;
        });
        const visible = paused > 0;
        this._outputWatchdogBannerVisible = visible;
        el.style.display = visible ? '' : 'none';
        const statsEl = document.getElementById('outputWatchdogStats');
        if (statsEl) {
            statsEl.textContent = visible
                ? this._terminalT('output_watchdog_stats', {
                    queued: this._formatWatchdogBytes(queued),
                    dropped: this._formatWatchdogBytes(dropped),
                })
                : '';
        }
    }

    // Continue resumes the pane, or all paused terminals in Normal View. Clears the window and grants
    // the queued backlog a free pass through the watchdog so catching up
    // cannot instantly re-pause; only output arriving after this point
    // feeds the next trigger.
    resumeOutputWatchdog(sid) {
        if (this.terminals) {
            Object.entries(this.terminals).forEach(([sessionId, entry]) => {
                if ((sid && sessionId !== sid) || !entry?.outputWatchdogPaused) return;
                entry.outputWatchdogPaused = false;
                entry.outputWatchdogWindow = [];
                entry.outputWatchdogBacklogRemaining = this._renderBufferBytes(entry);
                // gitea#8 round-4 Q05: the user pressed continue — wake a
                // freeze-exhausted snapshot candidate with a fresh budget.
                entry.snapshotReplay?.onUnfreeze?.();
                entry.snapshotV2?.onUnfreeze?.();
                // Round-5 obs-1: same for a confirmed V2 session.
                if (entry.snapshotV2?.v2Confirmed) {
                    this._snapshotV2TryRequest?.(sessionId, entry, 'manual-refresh');
                }
                if (entry.renderBuffer && entry.renderBuffer.length > 0 && !entry.renderFlushPending) {
                    entry.renderFlushPending = true;
                    const renderFlushMs = this._readTerminalAdvancedSettings().renderFlushMs;
                    entry.renderFlushTimer = setTimeout(() => {
                        entry.renderFlushTimer = null;
                        this._flushRenderBuffer(entry.term, entry);
                    }, renderFlushMs);
                }
            });
        }
        this._updateOutputWatchdogBanner();
    }

    _processTerminalMessage(sessionId, msg, entry) {
        const isCurrent = this.currentSessionId === sessionId;
        const term = entry.term;
        // #211: per-request create receipt (Class A) — routed to the agent
        // layer; never terminal content. Only E2E-decrypted frames decode to
        // this type (see _decodeMessageBody).
        if (msg.type === 'create_ack') {
            this._agentHandleCreateAck?.(sessionId, msg);
            return;
        }
        // First real message confirms the PTY connection is alive
        if (!entry.wsConfirmed && msg.type === 'output') {
            if (entry.e2eStatus === 'rejected') {
                if (isCurrent || this._splitPane?.(sessionId)) this._showE2eFailureOverlay(sessionId);
                return;
            }
            entry.wsConfirmed = true;
            clearTimeout(entry.wsConfirmTimer);
            if (isCurrent) {
                this.setConnected(true);
                if (!this._syncSessionLoadingVisibility(sessionId, entry)) {
                    this._hideOverlay();
                }
                this._focusTerminalAfterConnect(term);
            } else if (this._splitPane?.(sessionId) && !this._syncSessionLoadingVisibility(sessionId, entry)) {
                this._splitClearReconnect(sessionId);
            }
            this.renderSessionList();
            this._emitCdpEvent('ws_connected', { sessionId });
        }
        if (msg.type === 'snapshot_v2') {
            // gitea#8: a V2 transaction frame (BEGIN/CHUNK/END/ABORT).
            // Class A — only the E2E-decrypted path decodes this type
            // (proto.js); a forged plaintext copy arrives as 'unknown'.
            // Relay-delivered frames clear the offline latch exactly like
            // legacy snapshot_begin; delivery decisions belong to the
            // arbiter, never to this handler.
            if (!msg._viaP2p) entry.deviceOffline = false;
            entry.snapshotV2?.handleFrame?.(msg);
            return;
        }
        if (msg.type === 'output' && msg._rawBody && msg._rawBody.length > 0) {
            if (entry.isAcp) {
                if (!msg._viaP2p) entry.deviceOffline = false;
                entry.attachSnapshotRefreshInFlight = false;
                entry.attachSnapshotRefreshScheduled = false;
                entry.attachSnapshotRefreshFollowupPending = false;
                entry.attachSnapshotResizeTarget = null;
                const frozen = entry.splitFrozen ? (entry.acpFrozenBuffer ||= [])
                    : this._frozen && isCurrent ? this._frozenBuffer : null;
                entry.acpView?.handleRawOutput?.(msg._rawBody, frozen);
                if (isCurrent || this._splitPane?.(sessionId)) {
                    this._syncSessionLoadingVisibility(sessionId, entry);
                }
                return;
            }
            if (this._reconcileAcpTerminalEntry?.(sessionId)) {
                return;
            }
            // Relay-delivered bytes prove the device→server→browser path is
            // producing — clear a latched status:offline verdict
            // unconditionally (a 1s WS confirm or a channel recovery may have
            // closed the !wsConfirmed window before the proof arrived).
            // Channel-delivered bytes only prove the CHANNEL is alive; the
            // relay verdict stays latched until relay evidence arrives.
            if (!msg._viaP2p) entry.deviceOffline = false;
            // gitea#8 round-1 F09: after V2 confirmation, snapshot-marked
            // legacy OUTPUT (the payload frames of another observer's
            // legacy refresh, laid out for the requester's geometry) must
            // not append onto the V2-recovered terminal. Independent live
            // output carries no marker and flows normally.
            if (msg.status === 'snapshot' && entry.snapshotV2?.v2Confirmed) {
                this._recordTerminalOperation(entry, 'terminal-message-output', { phase: 'v2-confirmed-snapshot-drop' });
                return;
            }
            const chunk = msg._rawBody;
            if (entry.snapshotV2 && entry.snapshotV2.state === 'delivering'
                && entry.snapshotV2.bufferLive(chunk)) {
                // gitea#8: the transaction owns the terminal — bytes that
                // slip past the holder's output gate flush after the drain.
                this._recordTerminalOperation(entry, 'terminal-message-output', { phase: 'v2-buffer', input: chunk });
            } else if (entry.snapshotV2?.ownsLiveOutput?.()) {
                // gitea#8 round-3 N02: a CONFIRMED V2 session between
                // failures and its next valid delivery keeps the live
                // gate CLOSED — a failed transaction is not a license to
                // append pre-snapshot content onto an unrecovered screen
                // (X4/C4.1). Held bounded in the arbiter; the next BEGIN
                // supersedes the hold.
                this._recordTerminalOperation(entry, 'terminal-message-output', { phase: 'v2-hold', input: chunk });
                entry.snapshotV2.holdLive(chunk);
            } else if (entry.snapshotReplay && entry.snapshotReplay.phase === 'snapshot_pending'
                && !entry.snapshotReplay.snapshotIntakeClosed) {
                this._recordTerminalOperation(entry, 'terminal-message-output', { phase: 'snapshot-buffer', input: chunk });
                entry.snapshotReplay.handleOutput(chunk);
            } else if (entry.snapshotReplay && entry.snapshotReplay.phase !== 'live') {
                this._recordTerminalOperation(entry, 'terminal-message-output', { phase: 'live-buffer-during-snapshot', input: chunk });
                entry.snapshotReplay.handleLiveOutput(chunk);
            } else if (this._frozen && isCurrent) {
                this._recordTerminalOperation(entry, 'terminal-message-output', { phase: 'frozen-buffer', input: chunk });
                // Frozen: buffer output for later replay
                this._frozenBuffer.push(chunk);
            } else {
                this._recordTerminalOperation(entry, 'terminal-message-output', { phase: 'append-live', input: chunk });
                this._appendLiveOutput(entry, chunk);
            }
            if (isCurrent || this._splitPane?.(sessionId)) {
                this._syncSessionLoadingVisibility(sessionId, entry);
            }
        } else if (msg.type === 'snapshot_begin') {
            // Batch 3b: under the contiguous gate the kv=0 BEGIN cannot
            // drive snapshot semantics (it has no seq and may arrive
            // out of order across a replay). Remember its cursor; the
            // ENCRYPTED boundary (aux heartbeat) applies it. The boundary
            // re-enters with _fromBoundary and falls through to the real
            // snapshot start.
            if (!msg._fromBoundary
                && entry._p2pDownlink
                && entry._p2pDownlink.active) {
                entry._p2pDownlink.setPendingCursor(msg.data || '0,0');
                return;
            }
            this._recordTerminalOperation(entry, 'snapshot-begin-message', { phase: 'before' });
            // gitea#8 round-1 F09: once a valid BEGIN confirmed the V2
            // capability for this session, this viewer no longer renders
            // legacy snapshots AT ALL (X3's compatibility window is closed)
            // — a foreign observer's legacy fan-out would reset the
            // terminal we already recovered with V2. Transport-confirmed
            // and dropped, whether delivering or between transactions.
            if (entry.snapshotV2?.v2Confirmed) {
                this._recordTerminalOperation(entry, 'snapshot-begin-message', { phase: 'v2-confirmed-drop' });
                return;
            }
            // gitea#8 round-1 F08: a legacy snapshot overlapping our pending
            // V2 request is NOT evidence about our negotiation (no
            // reqId/connGen correlation on the fan-out path) — observed
            // only; the request deadline reaps genuinely unanswered asks.
            entry.snapshotV2?.noteLegacyAnswer?.();
            // Same staleness rule as output: a RELAY-delivered snapshot
            // beginning proves the relay path is alive, whatever the confirm
            // flags say right now.
            if (!msg._viaP2p) entry.deviceOffline = false;
            if (entry.e2eStatus === 'rejected') {
                if (isCurrent || this._splitPane?.(sessionId)) this._showE2eFailureOverlay(sessionId);
                return;
            }
            // snapshot_begin proves server is alive and routing works
            if (!entry.wsConfirmed) {
                entry.wsConfirmed = true;
                clearTimeout(entry.wsConfirmTimer);
                if (isCurrent) {
                    this.setConnected(true);
                    if (!this._syncSessionLoadingVisibility(sessionId, entry)) {
                        this._hideOverlay();
                    }
                    this._focusTerminalAfterConnect(term);
                }
                this.renderSessionList();
            }
            // Discard frozen buffer too — snapshot replaces everything
            if (isCurrent && this._frozenBuffer.length > 0) {
                console.log('snapshot_begin: discarding', this._frozenBuffer.length, 'frozen buffer chunks');
                this._frozenBuffer = [];
            }
            // Legacy holders sent screen-relative cursor metadata as "row,col"
            // and also appended a matching CUP to the snapshot bytes. Replay
            // only uses it to strip that legacy structural footer.
            let cursorRow = null;
            let cursorCol = null;
            // Attach-time snapshots can arrive before the shared E2E session
            // key. They should not schedule a post-replay fit/resize; the
            // E2E-ready attach refresh below is the authoritative recovery
            // path for redraws and geometry.
            let suppressResize = entry.e2eReady !== true;
            entry.attachSnapshotRecoveryNeeded = false;
            if (entry.attachSnapshotRefreshInFlight) {
                suppressResize = true;
                entry.attachSnapshotRefreshInFlight = false;
            } else if (entry.e2eReady === true) {
                // e2eReady + we did NOT request this snapshot → it is a
                // broadcast fan-out of ANOTHER observer's TYPE_REFRESH. The
                // snapshot is a view of device state laid out for the
                // originator's geometry; re-fitting here would re-assert OUR
                // geometry and override the originator's size, ping-ponging
                // the PTY between observers (e.g. a browser's recover-size
                // button immediately undone by the mobile shell re-fitting).
                suppressResize = true;
            }
            if (msg.data) {
                // Last-page frozen view: a cached snapshot carries
                // "cached:<unix>" instead of the legacy "row,col" cursor —
                // no CUP to strip, and the stamp feeds the banner line.
                // Loading-state only: a late begin (the geometry-retry
                // refresh racing the seal) must not rewrite a DONE view.
                if (msg.data.startsWith && msg.data.startsWith('cached:')
                    && entry.frozenView && entry.frozenView.state === 'loading') {
                    entry.frozenView.capturedAtUnix = parseInt(msg.data.slice(7), 10) || 0;
                } else {
                    const parts = msg.data.split(',');
                    if (parts.length === 2) {
                        cursorRow = parseInt(parts[0], 10);
                        cursorCol = parseInt(parts[1], 10);
                    }
                }
            }
            if (!this._snapshotBeginAllowed(entry, msg)) {
                this._recordTerminalOperation(entry, 'snapshot-begin-message', {
                    phase: 'cross-carrier-dup',
                });
                return;
            }
            this._appendSessionLoadingStep(sessionId, this._terminalT('overlay_step_replay_snapshot'));
            entry.snapshotReplay?.begin?.({ cursorRow, cursorCol, suppressResize });
            this._syncSessionLoadingVisibility(sessionId, entry);
        } else if (msg.type === 'resize' && msg.cols && msg.rows) {
            // Last-page frozen view: the snapshot-marked geometry confirm is
            // the LAST frame of a cached snapshot. Apply the cached geometry
            // LOCALLY (codex P1-5) — the page was laid out at the PTY's
            // final size, and replaying it into the default grid wraps
            // every row; never send a resize (the PTY is gone). Finalize
            // only after the replay has flushed at the corrected size, so
            // its clear+reset can't wipe the banner.
            if (entry.frozenView && msg.status === 'snapshot') {
                this._recordTerminalOperation?.(entry, 'frozen-last-page', {
                    phase: 'geometry-confirm',
                    extra: { cols: msg.cols, rows: msg.rows },
                });
                try { term.resize(msg.cols, msg.rows); } catch (_) {}
                this._frozenSettleAndFinalize(sessionId, entry);
                return;
            }
            // Round-2 R05 (round-1 F09 remainder): once V2 is confirmed,
            // a snapshot-marked trailing resize (omtc stamps status=
            // 'snapshot' on the confirmation that follows a LEGACY
            // snapshot) belongs to another observer's legacy transaction
            // — it must not touch our geometry bookkeeping or advance the
            // attach resize target. An UNMARKED resize (an independent
            // human one, CT-GEOM-01) still flows.
            // Codex round-2 P1: this isolation now also guards the mode
            // payload — a V2 viewer must never apply a FOREIGN legacy
            // snapshot's modes on top of its own recovered state (its
            // Applied path verifies tx.modes, which the legacy confirm is
            // not correlated with).
            if (msg.status === 'snapshot' && entry.snapshotV2?.v2Confirmed) {
                this._recordTerminalOperation?.(entry, 'v2-legacy-snapshot-resize-isolated', {
                    extra: { confirmed: { cols: msg.cols, rows: msg.rows } },
                });
                return;
            }
            // Issue #8 fix (2026-10): the snapshot trailing confirmation
            // carries the holder's terminal-mode end-state. The replayed
            // mode-prefix bytes normally restore it, but one lost link in
            // that byte chain silently left fullscreen TUIs in the normal
            // buffer — touch drag became page scroll while PgUp/PgDn kept
            // working. STASH the modes on the REPLAY OBJECT (per
            // transaction); the engine consumes them after its snapshot
            // write has PHYSICALLY drained (verifying earlier was undone
            // by the replay's own clear+reset — codex round-1 P1-2).
            // Codex round-3 P1: the stash ALSO closes snapshot intake —
            // on the wire this confirm is the boundary between snapshot
            // bytes and live output; frames after it must not join the
            // snapshot the modes will be verified against.
            if (msg.status === 'snapshot' && msg.snapshotModes && !entry.frozenView) {
                const replay = entry.snapshotReplay;
                if (replay && replay.phase !== 'live' && replay.phase !== 'disposed') {
                    replay.noteSnapshotConfirmation?.(msg.snapshotModes);
                } else {
                    // Late confirm (message pump lag): the replay already
                    // drained — verify right here, but ONLY a buffer
                    // divergence (a live terminal may hold a user
                    // selection that an unconditional mouse re-arm would
                    // clear; a mismatched mouse alone waits for the next
                    // snapshot's drain point).
                    this._snapshotModesVerifyRestore(entry, term, msg.snapshotModes, { live: true });
                }
            }
            const resizeSenderId = Number(msg._sender_id ?? 0);
            const resizeTarget = entry.attachSnapshotResizeTarget;
            this._recordTerminalOperation?.(entry, 'pty-resize-confirmation', {
                phase: resizeSenderId === 0 ? 'omtc-confirmation' : 'viewer-request',
                extra: {
                    confirmed: { cols: msg.cols, rows: msg.rows },
                    senderId: resizeSenderId,
                    term: {
                        cols: entry.term?.cols ?? null,
                        rows: entry.term?.rows ?? null,
                    },
                    target: resizeTarget ? {
                        cols: resizeTarget.cols,
                        rows: resizeTarget.rows,
                        reason: resizeTarget.reason,
                        refreshCount: resizeTarget.refreshCount,
                        attempts: Number(resizeTarget.attempts || 0),
                        sameWebSocket: resizeTarget.ws === entry.ws,
                    } : null,
                    confirmedPtyBefore: {
                        cols: entry.scheduler?.confirmedPtyCols ?? null,
                        rows: entry.scheduler?.confirmedPtyRows ?? null,
                    },
                },
            });
            entry.lastSeenPtySize = { cols: msg.cols, rows: msg.rows };
            this._syncForeignSizeMismatchButton?.(sessionId, entry);
            if (resizeSenderId === 0) {
                entry.scheduler?.confirmPtyGeometry?.(msg.cols, msg.rows);
                const target = entry.attachSnapshotResizeTarget;
                if (target && target.ws === entry.ws) {
                    const currentCols = entry.term?.cols;
                    const currentRows = entry.term?.rows;
                    let retargeted = false;
                    if (Number.isInteger(currentCols) && currentCols > 0
                        && Number.isInteger(currentRows) && currentRows > 0
                        && (target.cols !== currentCols || target.rows !== currentRows)) {
                        target.cols = currentCols;
                        target.rows = currentRows;
                        retargeted = true;
                    }
                    if (target.cols === msg.cols && target.rows === msg.rows) {
                        this._clearAttachSnapshotResizeTarget(entry);
                        this._sendAttachSnapshotRefresh(
                            sessionId,
                            entry,
                            target.reason,
                            target.refreshCount,
                        );
                    } else if (retargeted) {
                        this._sendAttachSnapshotResizeTarget(sessionId, entry, target);
                    }
                }
                this._syncSessionLoadingVisibility(sessionId, entry);
            } else {
                console.log('PTY resize requested by another viewer:', msg.cols, 'x', msg.rows);
            }
        } else if (msg.type === 'p2p_signal') {
            // #208: omtc's negotiation reply (encrypted data plane) —
            // hand the blob to the P2P client; never touches the terminal.
            if (this._p2p && msg._rawBody) {
                const blobB64 = window.__omtP2p.P2pClient._b64encode(msg._rawBody);
                this._attachDiag?.(sessionId, 'signal_reply', { attempt: msg._req_id || '' });
                // F14 (issue #15): route on the round's attempt id
                // (header.req_id), not just the per-state attempt counter.
                this._p2p.handleSignalReply(sessionId, msg.attempt || 0, blobB64, msg._req_id || '');
            }
        } else if (msg.type === 'p2p_ack' || msg.type === 'p2p_state' || msg.type === 'p2p_grant') {
            // Handled at the plaintext/control layer before decrypt
            // dispatch; reaching here means an encrypted echo — drop.
        } else if (msg.type === 'client_disconnected') {
            this.fetchSessions();
            // Multi-node (#197 §3.3): start the node re-query loop — the
            // device may come back on a DIFFERENT node; the open browser WS
            // cannot follow by itself.
            this._startNodeRequery?.(sessionId, entry);
            if (isCurrent || this._splitPane?.(sessionId)) {
                // Grace-gated: a device blip that recovers within the window
                // must not flash the popup (cancelled by device_reconnected).
                // The scheduler keeps an already-pending deadline (flapping
                // stays anchored to the first signal).
                this._scheduleOfflineOverlay?.(sessionId, entry, 'overlay_device_transport_lost', { mode: 'disconnected' });
                if (isCurrent && !entry.ended) this._armConnDotReconnecting?.();
            }
        } else if (msg.type === 'moved') {
            // Multi-node (#197 §3.2): this node does not own the session's
            // device — reconnect via the owner's /n<id>/ sub-path. Hop guard:
            // at most 3 redirects per established data-plane connection
            // (counter resets when a connection confirms real frames); more
            // means a routing loop — surface it instead of spinning.
            const nodeId = Number(msg.node_id || 0);
            if (!nodeId) return;
            entry.movedHops = (entry.movedHops || 0) + 1;
            if (entry.movedHops >= 3) {
                console.error('moved: redirect loop (>3 hops) for session ' + sessionId
                    + ' — check the omts --node-id / nginx node map config');
                this._stopNodeRequery?.(entry);
                this._showOverlay('Session routing loop detected (moved x' + entry.movedHops + '). Please check the server node configuration.', true, sessionId);
                return;
            }
            console.log('moved: session ' + sessionId + ' lives on node ' + nodeId + ' — reconnecting');
            this._stopNodeRequery?.(entry);
            entry.wsNodeId = nodeId;
            entry.knownNodeId = nodeId;
            // Tear this WS down WITHOUT the reconnect-backoff machinery —
            // moved handling owns the immediate directed reconnect.
            // gitea#8 round-3 N04: suppressing onclose also suppresses the
            // reconnect hook's V2 voiding — a payload callback from the
            // old connection must not settle on the new one.
            entry.snapshotV2?.noteConnectionLost?.();
            entry.snapshotV2?.markDirty?.('moved');
            const stale = entry.ws;
            entry._relayPathProbe?.stop();
            entry._relayPathProbe = null;
            entry.ws = null;
            if (stale) {
                stale.onmessage = null;
                stale.onclose = null;
                try { stale.close(); } catch (_) { /* already closed */ }
            }
            // The suppressed onclose means the ws-closed handler never runs:
            // end this session's pulls/uploads on the dead transport here
            // (codex round-1 P2 — otherwise they ride the 30s watchdog).
            // These EXPLICIT teardown paths close the P2P epoch as well
            // (e2eCleanup / p2p.close follow immediately), so the
            // P2P-alive exemption does not apply here — the pulls must
            // end regardless (codex round-2 #9).
            {
                this._abortPendingTransferOnDisconnect?.(sessionId, 'Session moved to a new connection');
            }
            // New WS = new transport epoch (§5.6): the onclose-suppressed
            // stale socket would otherwise leave the P2P channel up across
            // the node hop with the old epoch's ack watermark.
            if (this._p2p) this._p2p.close(sessionId);
            this._openSessionWS(sessionId);
        } else if (msg.type === 'device_reconnected') {
            // Multi-node (#197 §3.3): device is back — the re-query loop's
            // job is done (same node → this open WS recovers; other node →
            // the follow-up status frames drive the follow logic).
            this._stopNodeRequery?.(entry);
            // Device came back online. When the daemon process survived the
            // outage (same_process: the reconnecting omtc reports the same
            // pid, so the E2E session keys in its memory are intact) the
            // browser WS needs no teardown — only UI recovery plus one
            // snapshot refresh for the output missed while the device leg
            // was down. A wrong same_process claim self-heals: the new
            // daemon cannot decrypt the old keys, heartbeats stop, and the
            // 30s stall detector tears the WS down into the re-auth path.
            //
            // Either way, do NOT touch a session that already ended: we
            // would stomp the "Session has ended" overlay and leave a dead
            // terminal looking live. qwen review BUG 1.
            if (entry.ended) {
                console.log('device reconnected for session', sessionId, '(already ended, ignoring)');
                return;
            }
            if (entry.relayOfflineWait && this._resumeOfflineRelay(sessionId, entry, entry.ws)) return;
            console.log('device reconnected for session', sessionId, 'same_process=', msg.status === 'same_process');
            entry.deviceOffline = false;
            entry.reconnectAttempt = 0;
            if (entry.reconnectTimer) { clearTimeout(entry.reconnectTimer); entry.reconnectTimer = null; }
            // Clearing the schedule clears its countdown too — a stale
            // retryAt would render a frozen "Retrying in 0s" forever.
            entry.reconnectRetryAt = null;
            if (this._splitView) this._splitClearReconnect(sessionId);
            else this._stopReconnectCountdownTicker?.();
            // Device is back: any still-pending offline overlay must not fire
            // (the keep-path may skip _hideOverlay while sessionLoading is
            // active, so cancel directly rather than relying on it).
            this._cancelPendingOfflineOverlay?.(entry);
            const wsAtIssue = entry.ws;
            Promise.resolve(this.fetchSessions()).finally(() => {
                const stillCurrent = this.currentSessionId === sessionId;
                if (entry.ended) {
                    if (stillCurrent || this._splitPane?.(sessionId)) {
                        this._showDeadSessionOverlay(sessionId, entry);
                    }
                    return;
                }
                // gitea #10 (codex review B-P1-5 + round-3): the user may
                // have parked this session (manual detach / paywall) while
                // the fetch was in flight — or RE-ATTACHED it, clearing the
                // parking flags. Either way this continuation is stale:
                // parked → must not rebuild reconnect UI; re-attached (a
                // newer ws owns the session) → the fresh connection wins.
                if (entry.userDetached || entry.paywallDetached) return;
                if (entry.ws !== wsAtIssue && entry.ws
                    && entry.ws.readyState === WebSocket.OPEN) return;
                if (msg.status === 'same_process') {
                    // Daemon restarted-free blip: keep the browser WS as-is.
                    // The offline status flipped the indicator grey and no
                    // status=running will arrive on a kept WS, so restore
                    // connected state explicitly, then let the scheduled
                    // snapshot refresh pull the missed output (auto path —
                    // it must not assert PTY geometry).
                    if (stillCurrent) {
                        this.setConnected(true);
                        if (!this._syncSessionLoadingVisibility(sessionId, entry)) this._hideOverlay();
                    }
                    // The device returning makes a fresh round worthwhile
                    // even after recovery exhausted the old attach budget.
                    if (entry.snapshotV2?.parked && entry.snapshotV2.v2Confirmed
                        && entry.ws?.readyState === WebSocket.OPEN && this.terminals[sessionId] === entry
                        && this._snapshotV2TryRequest(sessionId, entry, 'device-reconnected') === 'v2') {
                        this._setSnapshotRecoveryStatus(entry, 'snapshot_recovery_refreshing', true);
                        return;
                    }
                    this._scheduleAttachSnapshotRefresh(sessionId, entry, 'device-reconnected');
                    return;
                }
                this._detachSession(sessionId);
                this._startReconnectAttempt(sessionId, entry);
                this._attachSession(sessionId);
                // Clear any sticky offline overlay; the upcoming status=running
                // (or new output) will confirm the session is live.
                if (stillCurrent && !this._syncSessionLoadingVisibility(sessionId, entry)) this._hideOverlay();
            });
        } else if (msg.type === 'status') {
            if (msg.status === 'offline') {
                // Session is alive in the DB but its owning device has no
                // active WS. Input is futile until reconnect → freeze the
                // terminal and show a sticky overlay. Do NOT mark the session
                // "ended" — it may come back.
                entry.wsConfirmed = true;
                clearTimeout(entry.wsConfirmTimer);
                // Latch the server verdict: while this is set, an OPEN relay
                // WS no longer means the device is reachable over relay —
                // _p2pRecheckDisconnectedUi consults it when the direct
                // channel dies. Cleared by status running / device_reconnected.
                entry.deviceOffline = true;
                this._waitForOfflineRelay?.(sessionId, entry);
                if ((isCurrent || this._splitPane?.(sessionId)) && !this._p2pDataPlaneAlive?.(sessionId)) {
                    if (isCurrent) this.setConnected(false);
                    // Grace-gated like client_disconnected: blips that
                    // recover fast must not flash the popup. The indicator
                    // still flips immediately — only the overlay waits.
                    this._scheduleOfflineOverlay?.(sessionId, entry, 'overlay_device_offline', { mode: 'disconnected' });
                }
                if (this._pasteActiveBySession?.has(sessionId) && !this._p2pDataPlaneAlive?.(sessionId)) {
                    this._abortPendingTransferOnDisconnect?.(sessionId, 'Device offline');
                }
                // With P2P alive the server's offline verdict only describes
                // the device→server WS (the direct channel bypasses the
                // server entirely), so the session stays visually connected;
                // _p2pRecheckDisconnectedUi restores the UI if the channel
                // later dies too.
                // Multi-node (#197 §3.3): offline → arm the node re-query.
                this._startNodeRequery?.(sessionId, entry);
                this.fetchSessions();
                this._emitCdpEvent('session_status_changed', { id: sessionId, status: 'offline' });
            } else if (msg.status === 'running') {
                entry.ended = false;
                delete entry.deadSessionKind;
                delete entry.terminalErrorReason;
                entry.deviceOffline = false;
                // Explicit reclaim confirmation from the server. Make sure
                // the offline overlay (if any) is cleared and the UI mirrors
                // the session list.
                this._cancelPendingOfflineOverlay?.(entry);
                if (this._splitPane?.(sessionId)) {
                    if (!this._syncSessionLoadingVisibility(sessionId, entry)) this._splitClearReconnect(sessionId);
                } else if (isCurrent && !this._syncSessionLoadingVisibility(sessionId, entry)) {
                    this._hideOverlay();
                }
                this.fetchSessions();
                this._emitCdpEvent('session_status_changed', { id: sessionId, status: 'running' });
            } else if (msg.status === 'lost') {
                // Reconciled zombie: the PTY vanished without a normal exit
                // (holder restart / device crash). Same dead-session flow as
                // 'exited', but with its own wording so the user can tell an
                // unexpected death from a normal `exit`.
                // Frozen view: the row's own lifecycle state is expected
                // noise around the cached-page load (codex P2-10) — cache
                // failure is decided by last_page_* errors or timeout, not
                // by the row being what we already knew it was.
                if (entry.frozenView) { entry.wsConfirmed = true; return; }
                entry.wsConfirmed = true;
                entry.ended = true;
                entry.deadSessionKind = 'lost';
                delete entry.terminalErrorReason;
                clearTimeout(entry.wsConfirmTimer);
                const lostText = this._terminalT('overlay_session_lost_body');
                term.write('\r\n\x1b[31m[' + lostText + ']\x1b[0m\r\n');
                if (isCurrent) this.setConnected(false);
                this._showDeadSessionOverlay(sessionId, entry);
                if (entry.reconnectTimer) { clearTimeout(entry.reconnectTimer); entry.reconnectTimer = null; }
                this.fetchSessions();
                this._emitCdpEvent('session_status_changed', { id: sessionId, status: 'lost' });
                if (this._agentWatchedSessions?.has(sessionId)) {
                    this._agentNotifySessionEvent?.('session_ended', sessionId, { status: 'lost' });
                }
            } else if (msg.status === 'exited') {
                // Frozen view: the row is KNOWN dead — the initial exited
                // status (and any duplicate) is expected noise around the
                // cached-page load, not a state change.
                if (entry.frozenView) { entry.wsConfirmed = true; return; }
                entry.wsConfirmed = true;
                entry.ended = true;
                entry.deadSessionKind = 'exited';
                delete entry.terminalErrorReason;
                clearTimeout(entry.wsConfirmTimer);
                const reason = msg.data || msg.status;
                term.write('\r\n\x1b[33m[Session ' + reason + (msg.exit_code ? ' (exit code: ' + msg.exit_code + ')' : '') + ']\x1b[0m\r\n');
                if (isCurrent) this.setConnected(false);
                this._showDeadSessionOverlay(sessionId, entry);
                // Stop auto-reconnect for dead sessions
                if (entry.reconnectTimer) { clearTimeout(entry.reconnectTimer); entry.reconnectTimer = null; }
                this.fetchSessions();
                this._emitCdpEvent('session_status_changed', { id: sessionId, status: 'exited' });
                if (this._agentWatchedSessions?.has(sessionId)) {
                    this._agentNotifySessionEvent?.('session_ended', sessionId, {
                        status: 'exited', exitCode: msg.exit_code, reason: msg.data,
                    });
                }
            } else if (msg.status === 'error') {
                // Frozen view: an error ROW legitimately carries its initial
                // error status (codex P2-10) — same lifecycle-noise rule as
                // exited/lost; only last_page_* errors abort the load.
                if (entry.frozenView) { entry.wsConfirmed = true; return; }
                entry.wsConfirmed = true;
                entry.ended = true;
                entry.deadSessionKind = 'error';
                clearTimeout(entry.wsConfirmTimer);
                if (entry.reconnectTimer) { clearTimeout(entry.reconnectTimer); entry.reconnectTimer = null; }
                const reason = msg.data || msg.status;
                entry.terminalErrorReason = reason;
                if (isCurrent) this.setConnected(false);
                this._showDeadSessionOverlay(sessionId, entry);
                this.fetchSessions();
                this._emitCdpEvent('session_status_changed', { id: sessionId, status: 'error' });
                if (this._agentWatchedSessions?.has(sessionId)) {
                    this._agentNotifySessionEvent?.('session_ended', sessionId, { status: 'error', reason });
                }
            }
        } else if (msg.type === 'error') {
            if (entry.isAcp) {
                entry.acpView?.showError?.(msg.data || msg.status || this.t('acp_error_generic'));
                return;
            }
            // Error frames carry the reason in status (omts's
            // session_not_found convention). The last-page family reports
            // cache misses for dead sids; the frozen-route refusal is
            // expected noise for a read-only view and needs no UI.
            if (entry.frozenView) {
                if (msg.status === 'session_closed_readonly') return;
                const key = {
                    last_page_absent: 'frozen_absent',
                    last_page_expired: 'frozen_expired',
                    last_page_disabled: 'frozen_disabled',
                    last_page_corrupt: 'frozen_corrupt',
                    last_page_unsupported: 'frozen_unsupported',
                }[msg.status];
                this._frozenAbort(sessionId, entry, key || 'frozen_absent');
                return;
            }
        } else if (msg.type === 'files_cwd') {
            // The floating Files panel can belong to an unfocused Split View pane.
            if (isCurrent || this._splitPane?.(sessionId)) this._handleFilesCwd(msg);
        } else if (this._handleChunkedTransferMessage && this._handleChunkedTransferMessage(msg)) {
            // Chunked-transfer replies route by transferId BEFORE the
            // isCurrent/paste filter below: a download COLLAPSED to the
            // session row keeps receiving its chunks while the user works in
            // another session (the callbacks carry their own ownership).
            return;
        } else {
            // Requests belong to their connection, not to keyboard focus.
            // A Split View pane must also receive outstanding replies after
            // the user switches the floating panel to another pane.
            if (isCurrent || (this._pasteActiveBySession && this._pasteActiveBySession.has(sessionId))
                || this._splitPane?.(sessionId)) {
                this._handleFileMessage(msg);
            }
        }
    }

    sendResize() {
        // Human gesture path (scroll-gesture end on mobile) — bypasses the
        // scheduler, so lastCols is NOT updated here. A later omtc confirm can
        // leave the scheduler permanently "stale" until a whitelisted flush
        // re-sends the same geometry once; that duplicate send is harmless.
        if (this.term) {
            return this._sendResize(this.currentSessionId, this.term.cols, this.term.rows) === true;
        }
        return false;
    }

    // Detach a specific session's WS (close connection, stop reconnect)
    _detachSession(sessionId) {
        const entry = this.terminals[sessionId];
        if (!entry) return;
        // Re-entrancy guard (gitea #10, codex lifecycle audit): the
        // teardown below closes the P2P channel via _e2eCleanup, and
        // P2pClient.close() SYNCHRONOUSLY fires the state callback into
        // _p2pRecheckDisconnectedUi — which re-armed a reconnect timer for
        // a session we are in the middle of parking (the "still
        // reconnecting after detach" field report). While the flag is up,
        // the reconnect scheduler and the p2p UI recheck must stay quiet.
        entry.detaching = true;
        try {
            this._detachSessionInner(sessionId, entry);
        } finally {
            entry.detaching = false;
        }
    }

    _detachSessionInner(sessionId, entry) {
        this._logObserverDiagnostic('detach_session', sessionId, entry, {
            hadWs: !!entry.ws,
        });
        // gitea#8 round-2 R06: an explicit detach nulls ws.onclose BEFORE
        // the socket dies, so the _scheduleReconnect voiding hook never
        // fires — void the V2 generation HERE (single choke point for
        // every detach caller) or a late payload callback settles a
        // transaction of a dead connection.
        entry.snapshotV2?.noteConnectionLost?.();
        entry.snapshotV2?.markDirty?.('detach');
        this._stopNodeRequery(entry);
        if (entry.reconnectTimer) { clearTimeout(entry.reconnectTimer); entry.reconnectTimer = null; }
        // gitea #10: finishing an in-flight reconnect attempt is owned by
        // the PARKING callers too (codex review B-P1-6): _finishReconnectAttempt
        // zeroes reconnectAttempt, and the exchange-style detach→attach
        // paths (node swap, recovery swap) need attempt > 0 at
        // _openSessionWS to re-arm their timeout budget — finishing here
        // silently stripped it (reproduced: reconnectCount=0 after a node
        // swap mid-attempt).
        // The retry schedule is gone — its countdown must not outlive it
        // (frozen "Retrying in 0s" on a detached session), and an
        // app-level capsule (collapsed while THIS session was current)
        // must drop with it.
        entry.reconnectRetryAt = null;
        if (this._splitPane?.(sessionId)) this._splitClearReconnect(sessionId);
        else if (!this._splitView && !this._splitMobileViews) this._stopReconnectCountdownTicker?.();
        clearTimeout(entry.wsConfirmTimer);
        this._cancelPendingOfflineOverlay?.(entry);
        entry.reconnectAttempt = 0;
        entry.xtermWriteEpoch = (entry.xtermWriteEpoch || 0) + 1;
        // gitea#8 round-4 Q03: do NOT zero the physical write state here —
        // the xterm instance survives the detach and its queue may still
        // hold undrained writes; the epoch bump voids business callbacks
        // while the count stays honest until real drain.
        entry.attachSnapshotRefreshInFlight = false;
        this._clearAttachSnapshotRefreshTimer?.(entry);
        entry.attachSnapshotRefreshSent = false;
        entry.attachSnapshotRefreshCount = 0;
        entry.attachSnapshotRefreshFollowupPending = false;
        this._clearAttachSnapshotResizeTarget?.(entry);
        entry.attachSnapshotResizeTarget = null;
        // The human detached — a still-pending attach assert must not fire
        // from a later automatic reconnect of this entry.
        entry.humanAttachPending = false;
        if (entry.ws) {
            // Null onmessage BEFORE close(): the ws transitions to CLOSING
            // but the browser may still deliver queued inbound frames to
            // onmessage before CLOSED. A late AUTH reply delivered here
            // would corrupt the next handshake's pending state and
            // surface as a false-positive MITM rejection (see 3.21.1).
            // onopen for symmetry: a late open on a detached socket must
            // not resurrect a ws nobody will close.
            entry.ws.onopen = null;
            entry.ws.onmessage = null;
            entry.ws.onclose = null;
            entry.ws.close();
            entry._relayPathProbe?.stop();
            entry._relayPathProbe = null;
            entry.ws = null;
        }
        // Explicit detach suppresses onclose: end this session's
        // pulls/uploads here instead of leaving them on the watchdog.
        // Runs even when a passive disconnect already nulled the ws — the
        // pulls may still be riding the P2P epoch this detach path is
        // about to close (codex round-3 #9). These EXPLICIT teardown
        // paths close the P2P epoch as well (e2eCleanup / p2p.close
        // follow immediately), so the P2P-alive exemption does not apply
        // here — the pulls must end regardless (codex round-2 #9).
        this._abortPendingTransferOnDisconnect?.(sessionId, 'Session detached');
        entry.wsConfirmed = false;
        this._e2eCleanup(sessionId);
        entry.e2eReady = false;
        entry.e2eStatus = null;
        entry.e2eInputBuffer = [];
        if (this.currentSessionId === sessionId) {
            this.setConnected(false);
        }
        // AFTER the setConnected(false) above (it arms the pulse): a detached
        // session never reconnects, so the dot must not pulse "Reconnecting".
        this._clearConnDotReconnecting?.();
        // Same reason the capsule (and its corner flag) must drop: nothing
        // reconnects to re-open what it collapses.
        this._hideReconnectCapsule?.();
        this.renderSessionList();
    }

    // Attach (or re-attach) a session — opens a WS without switching view.
    // Called by the reconnect scheduler for both foreground and background
    // sessions. Must NEVER call connectTerminal(), since that would change
    // currentSessionId and hide other terminals.
    _attachSession(sessionId) {
        const entry = this.terminals[sessionId];
        if (!entry) return;
        if (entry.isPage || this._isPageSession?.(sessionId)) return;
        if (entry.ended) return;
        if (entry.ws && entry.ws.readyState === WebSocket.OPEN) return;
        this._openSessionWS(sessionId);
    }

    // Detach all sessions' WS connections (user-initiated only —
    // disconnectTerminal): the sessions park like a manual per-session
    // detach, so no automatic path reconnects them behind the user's back.
    _disconnectWS() {
        this._logObserverDiagnostic('disconnect_all_ws', this.currentSessionId, this._entryForSession(), {
            sessionIds: Object.keys(this.terminals || {}),
        });
        for (const sid of Object.keys(this.terminals)) {
            const entry = this.terminals[sid];
            if (entry) {
                entry.userDetached = true;
                if (entry.reconnectAttemptActive) this._finishReconnectAttempt(sid, entry);
            }
            this._detachSession(sid);
            this._resetSessionLoading(sid, { hideOverlay: this.currentSessionId === sid });
        }
        this.setConnected(false);
    }

    disconnectTerminal() {
        this._saveInputboxState(this.currentSessionId);
        this._disconnectWS();
        this.currentSessionId = null;
        this.term = null;
        this.fitAddon = null;
        document.getElementById('offlineInput').style.display = 'none';
        this._updateInputboxVisibility();
    }

    disconnectPrimaryProfileTerminals() {
        const primary = sid => !this.terminals[sid]?.workspaceProfileId;
        for (const sid of Object.getOwnPropertyNames(this.terminals || {})) {
            if (primary(sid)) this.terminals[sid]?.deviceRequestReject?.(new Error(this.t('profile_sign_in_required')));
        }
        this._pruneClosedSessionTerminals([], primary);
        this._updateInputboxVisibility();
    }

    // User-facing detach: disconnect WS for a session from context menu.
    // Parks it — no automatic reconnect until the user re-attaches.
    detachSession() {
        this.hideContextMenu();
        const sessionId = this.contextSessionId;
        if (!sessionId) return;
        if (this._splitView && this._splitPane?.(sessionId)) {
            this._splitRemovePane(sessionId);
            return;
        }
        const entry = this.terminals[sessionId];
        if (entry) {
            entry.userDetached = true;
            if (entry.reconnectAttemptActive) this._finishReconnectAttempt(sessionId, entry);
        }
        this._detachSession(sessionId);
        this._resetSessionLoading(sessionId, { hideOverlay: this.currentSessionId === sessionId });
    }

    // ------------------------------------------------------------------
    // Multi-node node re-query (#197 §3.3)
    //
    // When a session's device goes offline (or its browser WS drops), arm a
    // client-driven poll of GET /api/v1/terminal/sessions/<sid>/node — any
    // node answers from the shared registry, so this IS the notification
    // (MySQL has no LISTEN/NOTIFY). 10s blind window first (most reconnects
    // finish faster), then every 3s, foreground only.
    //
    // Reopen condition (P1-4, deliberately narrow): the owning node CHANGED,
    // or the device is back online while our own WS is down. A same-node
    // blip with a healthy WS must NOT reopen — the open WS recovers via
    // device_reconnected (pinned by e2e_device_blip_no_churn).
    // ------------------------------------------------------------------
    _waitForOfflineRelay(sessionId, entry) {
        const ws = entry.ws;
        if (!ws || ws.readyState !== WebSocket.OPEN || entry.relayOfflineWait === ws
            || entry.e2eStatus === 'rejected' || this._p2pDataPlaneAlive?.(sessionId)) return;
        // Device availability can block attach without breaking the relay.
        // Leave established authenticated liveness checks armed.
        entry.relayOfflineWait = ws;
        this._finishReconnectAttempt(sessionId, entry);
        this._resetUserWaitGeneration(entry);
        this._resetSessionLoading(sessionId, { hideOverlay: true });
        this._networkDiag?.(sessionId, 'device_offline_wait');
    }

    _resumeOfflineRelay(sessionId, entry, ws) {
        if (!ws || entry.relayOfflineWait !== ws || entry.ws !== ws || ws.readyState !== WebSocket.OPEN
            || entry.ended || entry.userDetached || entry.paywallDetached || entry.quotaBlocked) return false;
        entry.relayOfflineWait = null;
        this._stopNodeRequery(entry);
        this._cancelPendingOfflineOverlay?.(entry);
        this._beginSessionLoading(sessionId, this._terminalT('overlay_retry_connecting'));
        if (!entry.observer?.helloPending) {
            entry.e2eReady = false;
            entry.e2eStatus = 'pending';
            this._e2eClearPendingRekey?.(entry);
            this._e2eClearPendingAuth?.(sessionId, entry, ws);
            this._startSessionCrypto(sessionId, entry, ws);
        }
        return true;
    }

    _startNodeRequery(sessionId, entry) {
        if (this._mobilePaused) return;
        if (entry?.deviceViewerTarget || entry?.workspaceProfileId) return;
        if (!entry || entry.ended) return;
        if (entry.nodeRequeryTimer || entry.nodeRequeryDelayTimer) return;
        entry.nodeRequeryDelayTimer = setTimeout(() => {
            entry.nodeRequeryDelayTimer = null;
            entry.nodeRequeryTimer = setInterval(() => {
                this._nodeRequeryTick(sessionId, entry);
            }, 3000);
            this._nodeRequeryTick(sessionId, entry);
        }, entry.relayOfflineWait ? 1_000 : 10_000);
    }

    _stopNodeRequery(entry) {
        if (!entry) return;
        entry.nodeRequeryRequest = null;
        if (entry.nodeRequeryDelayTimer) { clearTimeout(entry.nodeRequeryDelayTimer); entry.nodeRequeryDelayTimer = null; }
        if (entry.nodeRequeryTimer) { clearInterval(entry.nodeRequeryTimer); entry.nodeRequeryTimer = null; }
    }

    async _nodeRequeryTick(sessionId, entry) {
        if (!entry || entry.ended) { this._stopNodeRequery(entry); return; }
        // Foreground only: background tabs pause polling (documented
        // contract — visibilitychange resumes it on the next tick).
        if (typeof document !== 'undefined' && document.visibilityState === 'hidden') return;
        if (entry.nodeRequeryRequest) return;
        const request = { ws: entry.ws };
        entry.nodeRequeryRequest = request;
        let info = null;
        try {
            info = await this.api('GET', '/api/v1/terminal/sessions/' + sessionId + '/node');
        } catch (_) {
            if (entry.nodeRequeryRequest === request) entry.nodeRequeryRequest = null;
            return;
        }
        if (entry.nodeRequeryRequest !== request) return;
        entry.nodeRequeryRequest = null;
        if (this.terminals?.[sessionId] !== entry || request.ws !== entry.ws || entry.ended
            || entry.userDetached || entry.paywallDetached || entry.quotaBlocked) return;
        if (!info) { this._stopNodeRequery(entry); return; }
        const nodeId = Number(info.node_id) || null;
        const known = entry.relayNodeId || entry.wsNodeId || entry.knownNodeId || null;
        const nodeChanged = nodeId !== null && nodeId !== known;
        const wsAlive = !!(entry.ws && (entry.ws.readyState === WebSocket.OPEN
            || entry.ws.readyState === WebSocket.CONNECTING));
        const deviceBackWithWsDown = info.device_online === true && !wsAlive;
        if (!nodeChanged && !deviceBackWithWsDown) {
            entry.knownNodeId = nodeId;
            if (info.device_online === true && entry.relayOfflineWait) {
                this._resumeOfflineRelay(sessionId, entry, request.ws);
            }
            return;
        }
        console.log('node re-query: session ' + sessionId + ' owner ' + known + ' -> ' + nodeId
            + ' (device_online=' + info.device_online + ', ws_alive=' + wsAlive + ') — reopening at base');
        this._stopNodeRequery(entry);
        entry.knownNodeId = nodeId;
        // Reopen at the BASE URL and let `moved` do the pointing — the
        // re-query's node_id may already be stale by the time we connect.
        entry.wsNodeId = null;
        entry.movedHops = 0;
        entry.reconnectAttempt = 0;
        if (entry.reconnectTimer) { clearTimeout(entry.reconnectTimer); entry.reconnectTimer = null; }
        this._detachSession(sessionId);
        this._attachSession(sessionId);
    }

    _scheduleReconnect(sessionId) {
        const entry = this.terminals[sessionId];
        if (!entry) return;
        if (entry.isPage || this._isPageSession?.(sessionId)) return;
        if (entry.ended) return;
        // Mid-teardown: the detach in progress owns this session's fate —
        // re-arming here would resurrect a parked session (the P2P close
        // callback re-enters through exactly this path).
        if (entry.detaching) return;
        // 2026-09-17 16s-loop: a replay object orphaned by the torn WS stays
        // at a non-live phase forever, and the attach-snapshot refresh refuses
        // to fire while phase!=='live' — so no new snapshot can ever arrive to
        // re-begin it. Every teardown path funnels through here; dispose the
        // stale replay so the next cycle can request one.
        // 2026-09-19 PTY-7b (gitea#23): nulling alone traded that deadlock for
        // a silent no-op chain — nothing ever rebuilt the replay (the entry is
        // reused across reconnects), so snapshot_begin/output/settle all hit
        // optional chaining no-ops, followupPending never cleared, and the
        // loading overlay stuck. Rebuild IN PLACE with a fresh object (initial
        // phase 'live' — it only enters snapshot_pending when the next
        // snapshot_begin begins); never reuse the disposed one (its
        // write-drain hook is gone).
        entry.snapshotReplay?.dispose?.();
        const snapshotModule = (typeof window !== 'undefined' && window.__omtTerminalSnapshot) || null;
        entry.snapshotReplay = snapshotModule
            ? new snapshotModule.TerminalSnapshotReplay(entry)
            : null;
        // gitea#8: the torn connection voids everything bound to its
        // generation — pending requests AND a delivering transaction (its
        // connGen died with the ws) — and marks coverage dirty; the fresh
        // connection re-negotiates per wire-spec §3.2. Round-1 F10.
        entry.snapshotV2?.noteConnectionLost?.();
        entry.snapshotV2?.markDirty?.('ws-drop');
        if (this._mobilePaused) {
            this._finishReconnectAttempt?.(sessionId, entry);
            return;
        }
        const showReconnect = this.currentSessionId === sessionId || this._splitPane?.(sessionId);
        if (entry.reconnectTimer) clearTimeout(entry.reconnectTimer);
        entry.reconnectAttempt = (entry.reconnectAttempt || 0) + 1;
        // Always-on: foreground & background retry forever. Steady-state backoff
        // caps at 15s — the user explicitly prioritizes UX over server load.
        // First reconnect: fast (200ms), silent. After that: 1s, 2s, 4s... max 15s.
        const isFirst = entry.reconnectAttempt === 1;
        const delay = isFirst ? 200 : Math.min(1000 * Math.pow(2, entry.reconnectAttempt - 2), 15000);
        // P2P carries the data plane: the relay retry stays invisible. Each
        // call re-evaluates this — the prompt reappears normally once the
        // channel falls back and the session really is relay-only again.
        const p2pUiSilent = showReconnect && this._p2pDataPlaneAlive?.(sessionId);
        if (!isFirst && showReconnect && !p2pUiSilent) {
            // Second+ attempt: surface the actionable prompt with buttons.
            this._showReconnectPrompt(sessionId);
        }
        entry.reconnectRetryAt = Date.now() + delay;
        if (!isFirst && showReconnect && !p2pUiSilent) this._startReconnectCountdownTicker(sessionId, entry);
        entry.reconnectTimer = setTimeout(() => {
            entry.reconnectRetryAt = null;
            this._stopReconnectCountdownTicker?.(sessionId);
            // gitea #10 (codex review B-P1-5): a parked session's stray
            // timer must not resurrect the attempt/loading UI around the
            // blocked attach.
            if (entry.userDetached || entry.paywallDetached) return;
            this._startReconnectAttempt(sessionId, entry);
            this._attachSession(sessionId);
        }, delay);
    }

    // _showReconnectPrompt renders the overlay once the first silent retry
    // failed, i.e. reconnectAttempt >= 2.
    _showReconnectPrompt(sessionId) {
        const entry = this.terminals?.[sessionId];
        if (entry?.isAcp && entry.acpView) {
            const copy = this._overlayCopyState('overlay_reconnect_retrying');
            const seconds = entry.reconnectRetryAt
                ? Math.max(0, Math.ceil((entry.reconnectRetryAt - Date.now()) / 1000))
                : null;
            this._syncAcpReconnectBar(sessionId, {
                status: 'reconnecting',
                message: copy.title || this._terminalT('reconnecting'),
                countdownSec: seconds,
            });
            return;
        }
        if (this._splitView) {
            this._splitShowStatusOverlay(sessionId, 'reconnect-prompt', this._overlayCopyState('overlay_reconnect_retrying'));
            return;
        }
        if (this.currentSessionId !== sessionId) return;
        this._showOverlayState('overlay_reconnect_retrying', { mode: 'reconnect-prompt' });
    }

    // _showOverlay displays the overlay with a message.
    // If showClose=true, shows a "Close" button (for ended sessions).
    // Otherwise a plain disconnected overlay (auto-reconnect handles recovery).
    _showOverlay(message, showClose, sessionId = this.currentSessionId) {
        if (this._splitView) {
            this._resetSessionLoading(sessionId);
            this._cancelPendingOfflineOverlay(this.terminals?.[sessionId]);
            return this._splitShowStatusOverlay(sessionId, showClose ? 'notice' : 'disconnected', { title: message });
        }
        if (sessionId !== this.currentSessionId) return;
        if (sessionId) this._resetSessionLoading(sessionId);
        const overlay = document.getElementById('disconnectedOverlay');
        if (!overlay) return;
        // Set attributes first, then make visible — matches _showE2eFailureOverlay
        // and _showReconnectPrompt so no intermediate state ever flashes.
        if (showClose) {
            overlay.dataset.mode = 'ended';
        } else {
            overlay.dataset.mode = 'disconnected';
        }
        overlay.style.display = 'flex';
        this._setOverlayCopy({ title: message });
    }

    _setOverlayCopy(copy, overlay) {
        overlay ||= document.getElementById('disconnectedOverlay');
        if (!overlay) return;
        const title = overlay.querySelector('.overlay-title');
        const body = overlay.querySelector('.overlay-body');
        const advice = overlay.querySelector('.overlay-advice');
        if (title) title.textContent = copy.title || '';
        if (body) body.textContent = copy.body || '';
        if (advice) advice.textContent = copy.advice || '';
        const sid = this._reconnectOverlayCollapsibleModes?.has(overlay.dataset?.mode)
            ? overlay.dataset.paneSession || this.currentSessionId : null;
        this._syncPublicStunHint?.(overlay.querySelector('.overlay-panel'), sid);
    }

    _overlayCopyState(prefix, vars = {}) {
        return {
            title: this._terminalT(`${prefix}_title`, vars),
            body: this._terminalT(`${prefix}_body`, vars),
            advice: this._terminalT(`${prefix}_advice`, vars),
        };
    }

    _showTerminalStartFailure(sessionId, error) {
        console.error('[omt] could not open terminal:', error);
        const overlay = this._showOverlayState('overlay_terminal_start_failed', {
            mode: 'terminal-start-failed',
        }, sessionId);
        const details = overlay?.querySelector('.overlay-startup-details');
        if (details) {
            details.open = false;
            details.querySelector('code').textContent = String(error?.message || error);
        }
    }

    _overlayCopyWithDetail(prefix, copy, detail) {
        const text = typeof detail === 'string' ? detail.trim() : '';
        if (!text) return copy;
        const legacyFlat = this._terminalT(prefix);
        if (
            text === legacyFlat ||
            text === copy.title ||
            text === copy.body ||
            text === copy.advice
        ) {
            return copy;
        }
        return {
            ...copy,
            body: copy.body ? `${copy.body}\n\n${text}` : text,
        };
    }

    _showOverlayState(prefix, { mode = 'disconnected', vars = {} } = {}, sessionId = this.currentSessionId) {
        const targetEntry = this.terminals?.[sessionId];
        const nonBlockingModes = new Set(['reconnect-prompt', 'disconnected', 'loading', 'loading-timeout']);
        if (targetEntry?.isAcp && targetEntry.acpView && nonBlockingModes.has(mode)) {
            this._cancelPendingOfflineOverlay?.(targetEntry);
            const copy = this._overlayCopyState(prefix, vars);
            const seconds = targetEntry.reconnectRetryAt
                ? Math.max(0, Math.ceil((targetEntry.reconnectRetryAt - Date.now()) / 1000))
                : null;
            this._syncAcpReconnectBar(sessionId, {
                status: mode === 'loading' ? 'connecting' : 'reconnecting',
                message: copy.title || copy.body || this._terminalT('reconnecting'),
                countdownSec: seconds,
            });
            return;
        }
        if (this._splitView) {
            this._cancelPendingOfflineOverlay?.(this.terminals?.[sessionId]);
            if (!this._reconnectOverlayCollapsibleModes.has(mode)) this._resetSessionLoading(sessionId);
            return this._splitShowStatusOverlay(sessionId, mode, this._overlayCopyState(prefix, vars));
        }
        if (sessionId !== this.currentSessionId) return;
        // Whatever overlay is about to show outranks a still-pending offline
        // popup (dead-session race: the session can be marked dead from the
        // session list before the offline timer fires).
        const pendingEntry = this.currentSessionId ? this.terminals?.[this.currentSessionId] : null;
        this._cancelPendingOfflineOverlay?.(pendingEntry);
        const overlay = document.getElementById('disconnectedOverlay');
        if (!overlay) return;
        this._hideReconnectCountdown?.();
        // While the user collapsed a reconnect popup, newer reconnect-family
        // states stay collapsed (the capsule keeps hinting); only a terminal
        // state (ended / E2E failure / identity-missing) pops the capsule —
        // those require the user's attention.
        if (this._reconnectOverlayCollapsed && this._reconnectOverlayCollapsibleModes.has(mode)) {
            this._reconnectOverlayCollapsed = mode; // expand restores the newest state
            // Keep the hidden overlay's copy/mode current so expanding
            // reveals the newest state, not stale text.
            overlay.dataset.mode = mode;
            this._setOverlayCopy(this._overlayCopyState(prefix, vars));
            return;
        }
        this._reconnectOverlayCollapsed = null;
        this._hideReconnectCapsule?.();
        // Terminal states (ended / E2E failure / identity-missing) never
        // reconnect — a lingering pulse would misreport "retrying".
        this._clearConnDotReconnecting?.();
        if (this.currentSessionId) this._resetSessionLoading(this.currentSessionId);
        overlay.dataset.mode = mode;
        this._setOverlayCopy(this._overlayCopyState(prefix, vars));
        overlay.style.display = 'flex';
        return overlay;
    }

    /**
     * Last-page frozen view (feature train 2026-10). A dead session's final
     * page lives in the DEVICE-side cache; when the device is online the
     * page loads through the ordinary attach pipeline in LEGACY snapshot
     * mode (V2 emitter state dies with the PTY — dead sids answer legacy
     * by design; see the relay's cache fallback). The viewer runs the same
     * fresh observer-hello + E2E auth as a live attach, gets one cached
     * snapshot, and then the WS closes: nothing else may flow for a dead
     * sid (omts refuses non-refresh frames on the frozen route).
     */
    async _tryFrozenLastPage(sessionId, entry, session) {
        if (!entry || this.terminals[sessionId] !== entry) return false;
        // Already loading (double click)?
        if (entry.frozenView) {
            // Re-entry into a DONE view (codex P2-9): the cached page is
            // painted — show it, not the dead overlay the caller just
            // layered on top.
            if (entry.frozenView.state === 'done') {
                this.closeOverlay(sessionId);
                if (sessionId === this.currentSessionId) this.setConnected(false);
            }
            return true;
        }
        const split = this._splitViewForSession?.(sessionId);
        // Device online? The node endpoint carries device_online; an old
        // server without the frozen route family answers 404 → plain dead
        // overlay (old behavior), never a fallback DELETE-like degradation.
        let online = null;
        try {
            const node = await this.api('GET', `/api/v1/terminal/sessions/${encodeURIComponent(sessionId)}/node`);
            online = node && node.device_online === true;
        } catch (e) {
            online = null;
        }
        if (this.terminals[sessionId] !== entry || entry.userDetached
            || (split && this._splitViewForSession(sessionId) !== split)) return false;
        if (entry.frozenView) return true;
        if (online !== true) {
            if (online === false) this._frozenHintLine(sessionId, entry, 'frozen_device_offline');
            return false;
        }
        entry.frozenView = { state: 'loading', capturedAtUnix: 0 };
        // Legacy-only by design: never arm a V2 client for a dead sid.
        if (entry.snapshotV2?.dispose) { try { entry.snapshotV2.dispose(); } catch (_) {} }
        entry.snapshotV2 = null;
        entry.el?.querySelector('.terminal-recovery-popup')?.remove();
        // Fresh handshake (codex P2-8): the dead sid must NOT resume the
        // previous observer channel or reuse the old viewer crypto — an
        // empty observer forces a fresh hello, the cleanup makes the
        // e2e-start fall through to a full AUTH, and a lingering WS from
        // the live days would short-circuit _openSessionWS.
        entry.observer = {};
        if (this._e2e?.[sessionId]) this._e2eCleanup(sessionId);
        try { entry.ws?.close(); } catch (_) {}
        entry._relayPathProbe?.stop();
        entry._relayPathProbe = null;
        entry.ws = null;
        entry.e2eReady = false;
        // The loading overlay teardown keys on `ended` (the exit flow set
        // it); the frozen load is alive again until _frozenFinalize reseals.
        entry.ended = false;
        this._beginSessionLoading(sessionId, this._terminalT('frozen_loading'), { suppressTimeout: false });
        this._openSessionWS(sessionId);
        // Independent timeout (codex P2-9): the generic session-loading
        // timer is ended-aware and this entry must not rely on it — a hang
        // here (old holder, swallowed error) surfaces as a dead overlay.
        clearTimeout(entry.frozenLoadTimer);
        entry.frozenLoadTimer = setTimeout(() => {
            if (entry.frozenView && entry.frozenView.state === 'loading') {
                this._frozenAbort(sessionId, entry, 'frozen_timeout');
            }
        }, 15000);
        return true;
    }

    /** Frozen load failed (cache miss family / session died harder) — back
     *  to the dead overlay with the specific reason. */
    _frozenAbort(sessionId, entry, i18nKey) {
        if (!entry || !entry.frozenView) return;
        clearTimeout(entry.frozenLoadTimer);
        entry.frozenLoadTimer = null;
        entry.frozenView = null;
        try { if (entry.ws) entry.ws.close(); } catch (_) {}
        entry._relayPathProbe?.stop();
        entry._relayPathProbe = null;
        entry.ws = null;
        entry.ended = true;
        if (sessionId === this.currentSessionId) {
            this.setConnected(false);
            this._clearConnDotReconnecting?.();
        }
        this._showDeadSessionOverlay(sessionId, entry);
        this._frozenHintLine(sessionId, entry, i18nKey);
    }

    /** One muted line at the bottom of the (possibly empty) terminal —
     *  rides the same pattern as the "[Session exited]" line. */
    _frozenHintLine(sessionId, entry, i18nKey) {
        const term = entry?.term;
        if (!term) return;
        term.write('\r\n\x1b[90m' + (this._terminalT(i18nKey) || i18nKey) + '\x1b[0m\r\n');
    }

    /** Geometry confirm arrived — the cached page's own grid is applied.
     *  Wait for the replay's clear+reset+rewrite to drain (it fires on the
     *  quiet timer, normally right AFTER this confirm), then seal the view.
     *  Rare slow path: the replay already flushed before the confirm, so
     *  the page rendered at the old grid — one re-request re-replays at the
     *  corrected size (bounded: a second slowness just finalizes as-is). */
    /**
     * Issue #8 fix (2026-10): verify the post-replay terminal state against
     * the holder-reported snapshot modes and force-restore any divergence.
     * The mode-prefix bytes normally carry this state, but a single lost or
     * mis-ordered link in that byte chain left fullscreen TUIs in the
     * normal buffer with mouse tracking off — touch drag became page
     * scroll while PgUp/PgDn (keyboard path) kept working, until the
     * program happened to redraw. xterm exposes no readable mouse-mode
     * state, so the mouse families always converge reset-all-then-set
     * toward the reported target (idempotent, mirrors the V2 modeTail
     * semantics — a NONE/DEFAULT report clears a wrongly-armed local
     * state too). All writes are LOCAL: they feed xterm's parser only,
     * nothing is sent to the PTY. */
    _snapshotModesVerifyRestore(entry, term, modes, { live = false } = {}) {
        if (!entry || !term || !modes) return;
        // Codex round-2 P2: respect the freeze gates — a user selection
        // or a watchdog pause must not be disturbed by a mode write
        // (xterm clears the selection when (re-)enabling a mouse
        // protocol). The next snapshot's drain point re-verifies anyway.
        if (live && (entry.selectionFrozen === true || entry.outputWatchdogPaused === true)) {
            this._recordTerminalOperation?.(entry, 'snapshot-modes-restore', {
                extra: { skipped: 'frozen', live: true },
            });
            return;
        }
        const wantAlt = Number(modes.activeBuffer) === 2;
        let isAlt = false;
        try { isAlt = term.buffer?.active?.type === 'alternate'; } catch (_) { /* disposed */ }
        const mouseProtocol = Number(modes.mouseProtocol || 0);
        const mouseEncoding = Number(modes.mouseEncoding || 0);
        const altDiverged = wantAlt !== isAlt;
        // Live (late-confirm) runs only touch a terminal that may hold a
        // user selection: write only when the BUFFER diverges (the mouse
        // re-arm rides along in the same write then). A mouse-only
        // mismatch waits for the next snapshot's drain point, where the
        // replay just reset and there is no selection to lose.
        if (live && !altDiverged) {
            this._recordTerminalOperation?.(entry, 'snapshot-modes-restore', {
                extra: { skipped: 'live-no-buffer-divergence', live: true },
            });
            return;
        }
        const parts = [];
        if (altDiverged) parts.push(wantAlt ? '\x1b[?1049h' : '\x1b[?1049l');
        // Mouse families converge UNCONDITIONALLY toward the reported
        // target (reset-all-then-set; a report of NONE/DEFAULT must also
        // clear a wrongly-armed local state — codex round-1 P2). xterm
        // exposes no readable mouse mode, so there is no cheap skip.
        parts.push('\x1b[?9l', '\x1b[?1000l', '\x1b[?1002l', '\x1b[?1003l');
        if (mouseProtocol === 1) parts.push('\x1b[?9h');
        else if (mouseProtocol === 2) parts.push('\x1b[?1000h');
        else if (mouseProtocol === 3) parts.push('\x1b[?1002h');
        else if (mouseProtocol === 4) parts.push('\x1b[?1003h');
        parts.push('\x1b[?1006l', '\x1b[?1016l');
        if (mouseEncoding === 1) parts.push('\x1b[?1006h');
        else if (mouseEncoding === 2) parts.push('\x1b[?1016h');
        // Codex round-4 P1: the verify write joins the PHYSICAL write-count
        // barrier (xtermWritePendingCount — same protocol as _writeTracked
        // and the V2 writer). A bare term.write() let the NEXT transaction's
        // sync clear+reset run ahead of these still-parsing bytes: the
        // 1049h/mouse sequences then armed themselves on top of the new
        // snapshot's fresh state. Counted, a begin() that lands before these
        // bytes drained defers its flush instead.
        try {
            entry.xtermWritePendingCount = (entry.xtermWritePendingCount || 0) + 1;
            entry.xtermWritePending = true;
            term.write(parts.join(''), () => {
                entry.xtermWritePendingCount = Math.max(0, (entry.xtermWritePendingCount || 1) - 1);
                entry.xtermWritePending = entry.xtermWritePendingCount > 0;
                if (!entry.xtermWritePending && entry.onXtermWriteDrained) entry.onXtermWriteDrained();
            });
        } catch (_) {
            // A failed submission still returns its count unit.
            entry.xtermWritePendingCount = Math.max(0, (entry.xtermWritePendingCount || 1) - 1);
            entry.xtermWritePending = entry.xtermWritePendingCount > 0;
            return;
        }
        this._recordTerminalOperation?.(entry, 'snapshot-modes-restore', {
            extra: { wantAlt, isAlt, mouseProtocol, mouseEncoding, live },
        });
    }

    _frozenSettleAndFinalize(sessionId, entry) {
        if (!entry?.frozenView || entry.frozenView.state !== 'loading') return;
        const replay = entry.snapshotReplay;
        const settled = () => !replay || replay.phase === 'live' || replay.phase === 'disposed';
        if (!settled()) {
            let waited = 0;
            const timer = setInterval(() => {
                if (!entry.frozenView || entry.frozenView.state !== 'loading') {
                    clearInterval(timer);
                    return;
                }
                if (settled() || (waited += 100) >= 2500) {
                    clearInterval(timer);
                    this._frozenFinalize(sessionId, entry);
                }
            }, 100);
            return;
        }
        if (!entry.frozenView.retriedGeometry) {
            entry.frozenView.retriedGeometry = true;
            // Plain refresh only — a resize would be refused on the frozen
            // route (and the PTY is gone anyway); the re-replay happens at
            // the size we just applied locally.
            this._sendRefresh(sessionId, 256 * 1024, entry.ws);
            return;
        }
        this._frozenFinalize(sessionId, entry);
    }

    /** The cached snapshot fully arrived (trailing geometry confirm). Seal
     *  the frozen view: close the WS (nothing else may flow), mark the
     *  entry dead-readonly, and stamp the capture-time banner line. */
    _frozenFinalize(sessionId, entry) {
        if (!entry?.frozenView) return;
        clearTimeout(entry.frozenLoadTimer);
        entry.frozenLoadTimer = null;
        const capturedAt = entry.frozenView.capturedAtUnix || 0;
        entry.frozenView = { state: 'done', capturedAtUnix: capturedAt };
        try { if (entry.ws) entry.ws.close(); } catch (_) {}
        entry._relayPathProbe?.stop();
        entry._relayPathProbe = null;
        entry.ws = null;
        entry.ended = true;
        entry.deadSessionKind = entry.deadSessionKind || 'exited';
        // Session-scoped UI must only move for the VISIBLE session: a
        // background entry finalizing must not disconnect the dot or
        // dismiss the overlay of whatever the user is looking at
        // (followup-review P2).
        if (sessionId === this.currentSessionId) {
            this.setConnected(false);
            this._hideOverlay();
            this._clearConnDotReconnecting?.();
        }
        this._syncSessionLoadingVisibility?.(sessionId, entry);
        // Passive badge for the cached page (shares the frozenBadge DOM
        // with the user's output-freeze toggle — see _updateFreezeUI).
        if (this._splitView) this._renderSplitChrome();
        else this._updateFreezeUI?.();
        const term = entry.term;
        if (term) {
            // 2026-11-07 feedback: the banner used to be written INTO the
            // terminal (a grey line appended under the content) — on a
            // fullscreen TUI it overwrote the picture the user came to
            // see. The information moved to a one-shot popup: OK dismisses
            // it and leaves the frozen page fully visible/selectable; the
            // frozenBadge keeps a passive hint afterwards. In Split View
            // each pane owns the notification, even when it has no focus.
            const time = capturedAt
                ? new Date(capturedAt * 1000).toLocaleString()
                : this._terminalT('frozen_banner_no_time');
            if (this._splitPane?.(sessionId)) {
                this._showOverlayState('overlay_session_frozen', { mode: 'ended', vars: { time } }, sessionId);
            } else if (sessionId === this.currentSessionId) {
                this._showOverlayState('overlay_session_frozen', { mode: 'ended', vars: { time } });
            }
        }
    }

    _deadSessionOverlayState(sessionId = this.currentSessionId, entry = null, session = null) {
        const sid = sessionId || this.currentSessionId;
        const terminalEntry = entry || this.terminals?.[sid];
        const listedSession = session || this.sessions?.find(s => s.id === sid);
        const deadKind = listedSession?.status === 'error'
            ? 'error'
            : listedSession?.status === 'lost'
                ? 'lost'
                : (terminalEntry?.deadSessionKind || (terminalEntry?.ended ? 'exited' : null));
        if (!deadKind && listedSession?.status !== 'exited') return null;
        if (deadKind === 'error') {
            return {
                prefix: 'overlay_session_error',
                vars: {
                    reason: terminalEntry?.terminalErrorReason || listedSession?.status || 'error',
                },
            };
        }
        if (deadKind === 'lost') {
            return { prefix: 'overlay_session_lost', vars: {} };
        }
        return {
            prefix: 'overlay_session_ended',
            vars: {},
        };
    }

    _persistDeadSessionState(entry, session = null) {
        if (!entry || !session || entry.frozenView?.state === 'loading') return;
        if (session.status === 'error') {
            entry.ended = true;
            entry.deadSessionKind = 'error';
            entry.terminalErrorReason ||= session.reason || session.error || session.status;
            if (entry.reconnectTimer) { clearTimeout(entry.reconnectTimer); entry.reconnectTimer = null; }
            return;
        }
        if (session.status === 'exited' || session.status === 'lost') {
            entry.ended = true;
            entry.deadSessionKind = session.status;
            delete entry.terminalErrorReason;
            if (entry.reconnectTimer) { clearTimeout(entry.reconnectTimer); entry.reconnectTimer = null; }
        }
    }

    _showDeadSessionOverlay(sessionId = this.currentSessionId, entry = null, session = null) {
        // Exited ACP sessions replay retained conversation history over the normal E2E channel
        // and render their own exited banner inside AcpSessionView.
        const runtimeEntry = entry || this.terminals?.[sessionId];
        if (runtimeEntry?.isAcp) return false;
        const state = this._deadSessionOverlayState(sessionId, entry, session);
        if (!state) return false;
        if (this._splitView || sessionId === this.currentSessionId) {
            this._showOverlayState(state.prefix, { mode: 'ended', vars: state.vars }, sessionId);
        }
        return true;
    }

    _hideOverlay() {
        const entry = this.currentSessionId ? this.terminals?.[this.currentSessionId] : null;
        if (entry?.isAcp) {
            this._syncAcpReconnectBar(this.currentSessionId, null);
        }
        this._cancelPendingOfflineOverlay?.(entry);
        this._clearConnDotReconnecting?.();
        this._reconnectOverlayCollapsed = null;
        this._hideReconnectCapsule?.();
        this._stopReconnectCountdownTicker?.();
        const overlay = document.getElementById('disconnectedOverlay');
        if (!overlay) return;
        overlay.style.display = 'none';
        delete overlay.dataset.mode;
    }

    // Show the E2E-failure overlay using fields stashed on terminals[sid] by
    // _e2eReject or _showIdentityMissingOverlay. Re-called from connectTerminal
    // when the user focuses a session that was rejected while in the background.
    _showE2eFailureOverlay(sessionId) {
        const entry = this.terminals[sessionId];
        if (!entry) return;
        this._cancelPendingOfflineOverlay?.(entry);
        this._resetSessionLoading(sessionId);
        const mode = entry.e2eRejectMode || 'e2e-failed';
        const prefix = entry.e2eRejectCopyKey || 'overlay_e2e_failed';
        const suppressDetail = entry.e2eRejectDetails?.kind === 'authorized_keys_missing'
            && prefix === 'overlay_e2e_authorize_required';
        const copy = suppressDetail
            ? this._overlayCopyState(prefix)
            : this._overlayCopyWithDetail(
                prefix,
                this._overlayCopyState(prefix),
                entry.e2eRejectMsg,
            );
        if (this._splitView) return this._splitShowStatusOverlay(sessionId, mode, copy);
        if (sessionId !== this.currentSessionId) return;
        this._reconnectOverlayCollapsed = null;
        this._hideReconnectCapsule?.();
        this._clearConnDotReconnecting?.();
        this._stopReconnectCountdownTicker?.();
        const overlay = document.getElementById('disconnectedOverlay');
        if (!overlay) return;
        overlay.dataset.mode = mode;
        this._setOverlayCopy(copy);
        overlay.style.display = 'flex';
    }

    // Pre-WS identity-missing path. _e2eReject can't be used here because no
    // E2E state exists yet to clean up.
    _showIdentityMissingOverlay(sessionId) {
        const entry = this.terminals[sessionId];
        if (entry) {
            entry.e2eRejectMsg = null;
            entry.e2eRejectMode = 'identity-missing';
            entry.e2eRejectCopyKey = 'overlay_identity_missing';
        }
        if (this.currentSessionId === sessionId || this._splitPane?.(sessionId)) {
            this._showE2eFailureOverlay(sessionId);
        }
    }

    // Wired from #overlayRetryE2EBtn. Mirrors the manual Detach→Attach recovery.
    retryE2E(sid = this.currentSessionId) {
        if (!sid) return;
        if (this.terminals?.[sid]?.isPage || this._isPageSession?.(sid)) return;
        this.closeOverlay(sid);
        this._detachSession(sid);
        this._attachSession(sid);
    }

    retrySessionLoading(sid = this.currentSessionId) {
        if (!sid) return;
        const entry = this.terminals[sid];
        if (!entry) return;
        if (entry.isPage || this._isPageSession?.(sid)) return;
        const deviceId = entry.deviceViewerTarget?.deviceId
            || this.sessions?.find(s => s.id === sid)?.device_id;
        if (deviceId) this._clearDeviceTofuRejected?.(deviceId);
        if (this._splitView) this._splitClearReconnect(sid);
        else this._hideOverlay();
        this._detachSession(sid);
        this._beginSessionLoading(sid, this._terminalT('overlay_retry_connecting'));
        this._attachSession(sid);
    }

    // closeOverlay hides the overlay (called by the Close button on ended sessions).
    closeOverlay(sessionId = this.currentSessionId) {
        // Keep rejection details for a later attach attempt.
        if (this._splitView) this._splitHideStatusOverlay(sessionId);
        else if (this.currentSessionId === sessionId) this._hideOverlay();
    }

    // User-triggered immediate reconnect. Ignores backoff, hides the overlay,
    // and attaches now.
    // Wired from: header "Reconnect" button, overlay "Reconnect now" button.
    reconnectNow(sessionId = this.currentSessionId) {
        if (!sessionId) return;
        const entry = this.terminals[sessionId];
        if (!entry) return;
        if (entry.isPage || this._isPageSession?.(sessionId)) {
            if (this._splitView) this._splitHideStatusOverlay?.(sessionId);
            else if (this.currentSessionId === sessionId) this._hideOverlay?.();
            this._schedulePageBoundsSync?.();
            return;
        }
        if (entry.ended) {
            this._showDeadSessionOverlay(sessionId, entry);
            this._updateHeaderReconnectBtn();
            return;
        }
        // A human tapping Reconnect lifts parking (codex review round-4:
        // the button calls reconnectNow, not reconnect).
        entry.paywallDetached = false;
        entry.userDetached = false;
        if (entry.reconnectAttemptActive) {
            this._abortReconnectAttempt(sessionId, entry, entry.reconnectAttemptId, { scheduleReconnect: false });
        }
        entry.reconnectAttempt = 0;
        if (entry.reconnectTimer) { clearTimeout(entry.reconnectTimer); entry.reconnectTimer = null; }
        if (this._splitView) this._splitClearReconnect(sessionId);
        else this._hideOverlay();
        // Issue #10 #4: if the relay socket is still OPEN/CONNECTING (e.g.
        // _waitForOfflineRelay keeps it open while waiting for a device),
        // _attachSession would no-op without detaching it first.
        if (entry.ws && (entry.ws.readyState === WebSocket.OPEN || entry.ws.readyState === WebSocket.CONNECTING)) {
            this._detachSession(sessionId);
        }
        this._startReconnectAttempt(sessionId, entry);
        this._attachSession(sessionId);
        this._updateHeaderReconnectBtn();
    }

    // Toggle the header-bar Reconnect button visibility. It's shown whenever
    // the current session is disconnected.
    _updateHeaderReconnectBtn() {
        const btn = document.getElementById('headerReconnectBtn');
        if (!btn) return;
        const sid = this.currentSessionId;
        const entry = sid ? this.terminals[sid] : null;
        const reconnectable = !!(sid && entry && !entry.ended);
        const disconnected = reconnectable && !this.connected;
        btn.style.display = disconnected ? '' : 'none';
    }

    async reconnect() {
        if (!this.currentSessionId) return;
        const sessionId = this.currentSessionId;
        const entry = this.terminals[sessionId];
        if (entry) {
            entry.reconnectAttempt = 0;
            if (entry.reconnectTimer) { clearTimeout(entry.reconnectTimer); entry.reconnectTimer = null; }
            // A human tapping Reconnect lifts parking like connectTerminal
            // (codex review round-3: reconnectNow must not fire attempt UI
            // for a parked session).
            entry.paywallDetached = false;
            entry.userDetached = false;
        }
        await this.fetchSessions();
        const session = this.sessions.find(s => s.id === sessionId);
        this._persistDeadSessionState(entry, session);
        if (this._showDeadSessionOverlay(sessionId, entry, session)) {
            return;
        }
        this._detachSession(sessionId);
        this._hideOverlay();
        this.connectTerminal(sessionId);
    }

    setConnected(val) {
        this.connected = val;
        const dot = document.getElementById('connDot');
        dot.classList.toggle('connected', !!val);
        dot.classList.toggle('disconnected', !val);
        dot.title = this._connDotTitleText();
        if (val) {
            // Recovery: drop the reconnecting pulse, collapsed capsule, and
            // any live backoff countdown.
            this._clearConnDotReconnecting?.();
            this._reconnectOverlayCollapsed = null;
            this._hideReconnectCapsule?.();
            this._stopReconnectCountdownTicker?.();
            if (this.currentSessionId && this.terminals?.[this.currentSessionId]?.isAcp) {
                this._syncAcpReconnectBar?.(this.currentSessionId, null);
            }
        } else {
            // Central arm point: every disconnect (WS close, offline status,
            // error) gets the delayed pulse. The 400ms delay filters normal
            // attach/switch flows that flip false→true within the window.
            this._armConnDotReconnecting?.();
        }
        // Enable/disable Files tab & Companion Terminal tab
        const tabFiles = document.getElementById('viewTabFiles');
        if (tabFiles) {
            tabFiles.disabled = !val;
            tabFiles.title = val ? this._terminalT('browse_files') : this._terminalT('connect_session_first');
        }
        const tabSubTerm = document.getElementById('viewTabSubTerm');
        if (tabSubTerm) {
            tabSubTerm.disabled = !val;
            tabSubTerm.title = val ? this._terminalT('sub_term_toggle') : this._terminalT('connect_session_first');
        }
        if (val) {
            const entry = this.currentSessionId ? this.terminals[this.currentSessionId] : null;
            if (entry) entry.hasConnected = true;
            // Availability was latched: re-show this session's remembered
            // inputbox state (it may have been hidden while unavailable).
            this._restoreInputboxState(this.currentSessionId);
        }
        this._updateInputboxVisibility();
        this._updateHeaderReconnectBtn();
    }

    // --- Inputbox ---
    _debugExportTarget() {
        const id = this.currentSessionId;
        const entry = this.terminals?.[id];
        if (!id || !entry || entry.ended || entry.frozenView) return null;
        const session = this.sessions?.find((item) => item.id === id);
        const device = this.devices?.find((item) => item.device_id === session?.device_id);
        return {
            id,
            name: session?.name || (String(id || '').split('~').pop() || String(id || '')).slice(0, 8),
            device: session?.device_name || device?.device_name || device?.name || '',
        };
    }

    _debugPasteExport(sessionId, text) {
        const entry = this.terminals?.[sessionId];
        const paste = window.__omtNetworkTools?.debugTerminalPaste(text);
        if (!entry || entry.ended || entry.frozenView || !paste?.clean) return 'unavailable';
        if (sessionId === this.currentSessionId && paste.direct
            && entry.term?.modes?.bracketedPasteMode
            && this._e2e?.[sessionId]?.currentKey && this._terminalInputPath(sessionId, entry)) {
            // The export action is a paste, independent of Input Box Vibe
            // mode (which would append an Enter and submit the composer).
            const payload = '\x1b[200~' + paste.clean + '\x1b[201~';
            if (this._sendInput(sessionId, payload, entry.ws) === true) return 'terminal';
        }
        if (!this._inputboxAvailable(sessionId)) return 'unavailable';
        const active = sessionId === this.currentSessionId;
        const view = this._splitView;
        if (view) {
            const pane = view.panes.get(sessionId);
            if (!pane) return 'unavailable';
            const input = pane.inputbox?.querySelector('textarea');
            const draft = input?.value ?? this._inputboxDrafts[sessionId];
            const value = draft ? draft + '\n\n' + paste.clean : paste.clean;
            this._inputboxDrafts[sessionId] = value;
            if (input) {
                input.value = value;
                input.dispatchEvent(new Event('input'));
            }
            if (active && !pane.minimized && !pane.terminal.hidden) {
                if (!pane.inputbox) this._splitBuildInputbox(view, pane);
                pane.inputbox.hidden = false;
            }
            return 'draft';
        }
        if (active) this._saveInputboxDraft(sessionId);
        const draft = this._inputboxDrafts[sessionId];
        this._inputboxDrafts[sessionId] = draft ? draft + '\n\n' + paste.clean : paste.clean;
        this._inputboxOpenStates[sessionId] = true;
        if (active) {
            this._restoreInputboxState(sessionId);
            this._restoreInputboxDraft(sessionId);
        }
        return 'draft';
    }

    _inputboxAvailable(sessionId = this.currentSessionId) {
        if (!sessionId) return false;
        const entry = this.terminals[sessionId];
        if (entry?.isAcp || entry?.isPage) return false;
        return !!(entry && (entry.hasConnected || (this._splitView && (entry.e2eReady || entry.wsConfirmed))));
    }

    _updateInputboxVisibility() {
        const available = this._inputboxAvailable(this._navSessionId || this.currentSessionId);
        const navItem = document.getElementById('navInputboxItem');
        if (navItem) navItem.style.display = available ? '' : 'none';
        const box = document.getElementById('offlineInput');
        if (box && !available) box.style.display = 'none';
    }

    // The inputbox textarea is one shared DOM node; its CONTENT must not be.
    // Save the draft when leaving a session, restore (or clear) when entering.
    _saveInputboxDraft(sessionId) {
        if (!sessionId) return;
        const ta = document.getElementById('oiTextarea');
        if (!ta) return;
        this._inputboxDrafts[sessionId] = ta.value;
    }

    _restoreInputboxDraft(sessionId) {
        const ta = document.getElementById('oiTextarea');
        if (!ta) return;
        ta.value = (sessionId && this._inputboxDrafts[sessionId]) || '';
        this._resizeInputbox();
    }

    _saveInputboxState(sessionId) {
        if (!sessionId) return;
        const el = document.getElementById('offlineInput');
        if (!el) return;
        this._inputboxOpenStates[sessionId] = el.style.display === 'block';
    }

    _restoreInputboxState(sessionId) {
        const el = document.getElementById('offlineInput');
        if (!el) return;
        if (!this._inputboxAvailable()) {
            el.style.display = 'none';
            return;
        }
        // Per-session open/closed state (default: closed). Only an actual
        // change reflows the terminal — switching between sessions that
        // disagree is what previously caused surprise PTY resizes. No focus
        // here: switch/reconnect are passive transitions and stealing focus
        // would pop the soft keyboard on mobile.
        const open = this._inputboxOpenStates[sessionId] === true;
        el.style.display = open ? 'block' : 'none';
        if (open) this._resizeInputbox();
    }

    sendInputbox() {
        const ta = document.getElementById('oiTextarea');
        const text = ta ? ta.value : '';
        if (!text) return;
        if (!this._inputboxAvailable()) return;
        const sessionId = this.currentSessionId;
        const vibe = document.getElementById('oiVibeMode')?.checked;
        const { payload, bracketed } = this._inputboxPayload(this.terminals[sessionId], text, vibe);
        this._sendInput(sessionId, payload);
        if (bracketed) this._sendInput(sessionId, '\r');
        else if (vibe) this.sendSoftKey('Enter');
        ta.value = '';
        this._resizeInputbox();
    }

    _inputboxPayload(entry, text, vibe) {
        // Agent TUIs advertise bracketed paste so a multiline message reaches
        // the composer as one block. The caller submits it with a separate Enter.
        const bracketed = !!(vibe && entry?.term?.modes?.bracketedPasteMode);
        return { payload: bracketed ? '\x1b[200~' + text + '\x1b[201~' : text, bracketed };
    }

    // Auto-grow the inputbox textarea between 2 rows (~56px) and 5 rows
    // (~118px); past the cap it scrolls. Same pattern as the agent composer.
    _resizeInputbox() {
        const ta = document.getElementById('oiTextarea');
        if (!ta) return;
        ta.style.height = 'auto';
        const min = 56;
        const max = 118;
        const measured = Math.max(ta.scrollHeight || min, min);
        ta.style.height = Math.min(measured, max) + 'px';
        ta.style.overflowY = measured > max ? 'auto' : 'hidden';
    }

    // The desktop placeholder doubles as usage documentation: what the box
    // is for (long TUI text, offline/weak-network pre-typing), what Enter
    // vs the send chords do, and the CURRENT toggle shortcut. Refreshed
    // whenever the shortcut changes.
    _refreshInputboxPlaceholder() {
        const ta = document.getElementById('oiTextarea');
        if (!ta) return;
        const fallback = this._shortcutDefaults ? this._shortcutDefaults().toggle_inputbox : 'Ctrl+Alt+I';
        const binding = this._shortcutBindings ? (this._shortcutBindings().toggle_inputbox || fallback) : fallback;
        const key = this.isMobile ? 'inputbox_placeholder' : 'inputbox_placeholder_desktop';
        ta.placeholder = this.t(key, { shortcut: binding });
    }

    toggleInputbox(sessionId = this.currentSessionId) {
        if (this._splitView) {
            this.closeNavDropdown();
            this._splitToggleInputbox(sessionId);
            return;
        }
        if (!this._inputboxAvailable()) {
            this._updateInputboxVisibility();
            this.closeNavDropdown();
            return;
        }
        const el = document.getElementById('offlineInput');
        if (!el) return;
        const shown = el.style.display === 'block';
        el.style.display = shown ? 'none' : 'block';
        if (this.currentSessionId) {
            this._inputboxOpenStates[this.currentSessionId] = !shown;
        }
        if (!shown) {
            document.getElementById('oiTextarea')?.focus();
            this._resizeInputbox();
        }
        this.closeNavDropdown();  // close the dropdown that triggered this
    }

    // --- Stall recovery (per-session liveness) ---
    //
    // Fires 30s after the last successful E2E-decrypted frame (including
    // TypeHeartbeat). A stalled socket is almost always half-open — the
    // browser never received FIN/RST, so onclose would otherwise never fire
    // and _scheduleReconnect would never run. We force-close here to kick
    // the recovery path. No UI — the reconnect overlay surfaces only if
    // the first silent retry fails (see _scheduleReconnect).
    //
    // Security invariant (preserved from the prior banner design): the
    // StallDetector that triggers this is fed ONLY by client-decrypted E2E
    // frames, so a compromised omts cannot forge a bump to prevent recovery.
    // The close() we do here is browser-local and cannot be silenced by the
    // server either.
    _stallRecoverWs(sessionId, expectedWs = null, reason = 'watchdog') {
        const entry = this.terminals[sessionId];
        if (!entry || !entry.ws) return;
        if (expectedWs && entry.ws !== expectedWs) return;
        this._networkDiag?.(sessionId, 'ws_recover', { reason });
        const ws = entry.ws;
        try {
            // Null onmessage BEFORE close(): while the socket is CLOSING the
            // browser may still deliver queued inbound frames. A late AUTH
            // reply from the old handshake would corrupt __e2ePending for
            // the next handshake and surface as a false-positive
            // "possible MITM attack" rejection — the exact bug this fix
            // targets. See e2e_auth_race.test.js.
            entry.ws.onmessage = null;
            if (reason === 'probe_timeout' && this._p2p?.isActive(sessionId)) {
                entry.ws.close(4003, 'relay path recovery');
            } else {
                entry.ws.close();
            }
        } catch (_) {}
        setTimeout(() => {
            if (!this.terminals || this.terminals[sessionId] !== entry) return;
            if (entry.ws !== ws) return;
            // Fallback when readyState never reaches CLOSED (a transport
            // shim whose close() can't complete — e.g. a wedged native
            // proxy). Proceeding anyway trades an unreachable "wait for
            // onclose" for a bounded reconnect cycle; the handlers were
            // already nulled above so the stale socket can't corrupt the
            // next attempt.
            this._handleTerminalWsClosed(sessionId, entry, ws);
        }, 0);
    }
