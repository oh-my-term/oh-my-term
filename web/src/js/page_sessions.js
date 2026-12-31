    // ---- Embedded Page Sessions (Gemini Carbon / ChatGPT / Generic Web) ----
    //
    // A Page Session is a local first-class session (`session_kind: 'page'`)
    // backed by an isolated native Tauri v2 child WebView (`omtn-desktop`).
    // Cookies persist per OMT profile in a dedicated WebView data store
    // separate from OMT's own tokens, while participating natively in the
    // Sidebar, Split View (drag/resize/expand/minimize), and Osan orchestration.

    _pageHandoffKeys() {
        const pid = this._shellInfo?.profile?.id || 'default';
        const suffix = pid === 'default' ? '' : `:${pid}`;
        return {
            heartbeat: `omt_page_main_window_v1${suffix}`,
            request: `omt_page_handoff_req_v1${suffix}`,
            ack: `omt_page_handoff_ack_v1${suffix}`,
            channel: `omt_page_handoff_ch_v1${suffix}`,
        };
    }

    _pageLocalHostName() {
        const s = this._shellInfo || {};
        return String(s.hostname || s.device_name || s.host || '').trim();
    }

    _pageLocalBadgeTooltip() {
        const label = this._pageT('page_local_label');
        const host = this._pageLocalHostName();
        return host ? `${label} · ${host}` : this._pageT('page_local_badge_tooltip');
    }

    _pageShortSessionId(sessionId) {
        const s = String(sessionId || '');
        if (s.length <= 14) return s;
        return s.slice(0, 13);
    }

    _pagePresetIcon(preset) {
        switch (String(preset || '').toLowerCase()) {
            case 'gemini': return '✦';
            case 'chatgpt': return '◎';
            case 'claude': return '◈';
            default: return '🌐';
        }
    }

    _copyPageText(text, toastKey) {
        const val = String(text || '').trim();
        if (!val) return false;
        const done = () => {
            if (toastKey) this.showToast?.(this._pageT(toastKey));
        };
        try {
            const bridgeCopy = window.__omtShellBridge?.copyText;
            if (typeof bridgeCopy === 'function') {
                Promise.resolve(bridgeCopy(val)).then(done, () => {});
                return true;
            }
        } catch (_) { /* fall through */ }
        if (typeof navigator !== 'undefined' && navigator.clipboard && typeof navigator.clipboard.writeText === 'function') {
            navigator.clipboard.writeText(val).then(done, () => {
                this._copyPageTextFallback(val, done);
            });
            return true;
        }
        return this._copyPageTextFallback(val, done);
    }

    _copyPageTextFallback(val, done) {
        try {
            if (typeof document !== 'undefined' && document.body) {
                const ta = document.createElement('textarea');
                ta.value = val;
                ta.style.position = 'fixed';
                ta.style.opacity = '0';
                document.body.appendChild(ta);
                ta.select();
                document.execCommand?.('copy');
                ta.remove();
            }
            done?.();
            return true;
        } catch (_) {
            return false;
        }
    }

    _writeMainWindowPageHeartbeat({ force = false } = {}) {
        if (this._isAgentOnlyWindow()) return;
        const keys = this._pageHandoffKeys();
        this._pageWindowId ||= ('win_' + Date.now().toString(36) + '_' + Math.random().toString(36).slice(2, 6));
        const focused = typeof document !== 'undefined' && typeof document.hasFocus === 'function'
            ? Boolean(document.hasFocus())
            : true;
        try {
            if (!force && !focused) {
                const prevRaw = localStorage.getItem(keys.heartbeat);
                const prev = prevRaw ? JSON.parse(prevRaw) : null;
                if (prev
                    && prev.window_id
                    && prev.window_id !== this._pageWindowId
                    && prev.focused === true
                    && typeof prev.ts === 'number'
                    && (Date.now() - prev.ts) < 10000) {
                    return;
                }
            }
            localStorage.setItem(keys.heartbeat, JSON.stringify({
                window_id: this._pageWindowId,
                ts: Date.now(),
                has_split: Boolean(this._splitView),
                focused,
            }));
        } catch (_) { /* ignore */ }
    }

    _readLiveMainWindowHeartbeat() {
        const keys = this._pageHandoffKeys();
        try {
            const raw = localStorage.getItem(keys.heartbeat);
            if (!raw) return null;
            const parsed = JSON.parse(raw);
            if (!parsed || typeof parsed.ts !== 'number') return null;
            if (parsed.window_id && parsed.window_id === this._pageWindowId) return null;
            if ((Date.now() - parsed.ts) >= 10000) return null;
            return parsed;
        } catch (_) {
            return null;
        }
    }

    _hasLiveMainWindowForPageHandoff() {
        return Boolean(this._readLiveMainWindowHeartbeat());
    }

    _broadcastPageOwnershipClaim(sessionId) {
        if (!sessionId || this._isAgentOnlyWindow()) return;
        this._pageWindowId ||= ('win_' + Date.now().toString(36) + '_' + Math.random().toString(36).slice(2, 6));
        try {
            this._pageHandoffChannel?.postMessage?.({
                kind: 'claim_page',
                page_id: sessionId,
                owner_window_id: this._pageWindowId,
            });
        } catch (_) { /* ignore */ }
    }

    _handleForeignPageOwnershipClaim(sessionId, ownerWindowId) {
        if (!sessionId || !ownerWindowId || ownerWindowId === this._pageWindowId) return;
        // Another window now owns the single native child WebView for this page_id.
        // Drop local native tracking (Rust already destroyed our stale child if visible)
        // and clear any stale backdrop so we never display a frozen ghost pane.
        this._pageNativeOpen?.delete(sessionId);
        this._pageLastBounds?.delete(sessionId);
        this._pageStandaloneOpen?.delete(sessionId);
        const entry = this.terminals?.[sessionId];
        if (entry?.pageView?.backdropImg) {
            entry.pageView.backdropImg.hidden = true;
            entry.pageView.backdropImg.removeAttribute('src');
        }
        if (this._splitViewForSession?.(sessionId)) {
            this._splitRemovePane?.(sessionId);
        }
    }

    _clearMainWindowPageHeartbeat() {
        if (this._isAgentOnlyWindow() || !this._pageWindowId) return;
        const keys = this._pageHandoffKeys();
        try {
            const raw = localStorage.getItem(keys.heartbeat);
            const parsed = raw ? JSON.parse(raw) : null;
            if (parsed && parsed.window_id === this._pageWindowId) {
                localStorage.removeItem(keys.heartbeat);
            }
        } catch (_) { /* ignore */ }
    }

    _writePageHandoffAck(ack) {
        const keys = this._pageHandoffKeys();
        try {
            localStorage.setItem(keys.ack, JSON.stringify(ack));
        } catch (_) { /* ignore */ }
        try {
            this._pageHandoffChannel?.postMessage?.({ kind: 'ack', ack });
        } catch (_) { /* ignore */ }
    }

    async _consumePendingPageHandoff() {
        // Only a window with Split View or a normal terminal surface consumes handoffs.
        if (this._isAgentOnlyWindow()) return false;
        if (!this._splitView && typeof this.connectTerminal !== 'function') return false;
        const keys = this._pageHandoffKeys();
        let req = null;
        try {
            const raw = localStorage.getItem(keys.request);
            req = raw ? JSON.parse(raw) : null;
        } catch (_) {
            return false;
        }
        if (!req || req.type !== 'open_in_main' || !req.id || !req.session_id) return false;
        // Ignore stale handoff requests older than 15 seconds.
        const ageMs = typeof req.requested_at === 'number' ? (Date.now() - req.requested_at) : 0;
        if (ageMs > 15000) return false;
        // Prefer the targeted (focused) main window so sibling windows on other
        // screens don't race to mount the same Page Session; non-target windows
        // only fall back after a 400ms grace period if the target didn't claim it.
        if (req.target_window_id && this._pageWindowId && req.target_window_id !== this._pageWindowId && ageMs < 400) {
            return false;
        }
        this._consumedPageHandoffIds ||= new Set();
        if (this._consumedPageHandoffIds.has(req.id)) return false;
        this._consumedPageHandoffIds.add(req.id);
        if (this._consumedPageHandoffIds.size > 64) {
            const oldest = this._consumedPageHandoffIds.values().next().value;
            this._consumedPageHandoffIds.delete(oldest);
        }
        // Clear the shared request key immediately upon claiming so no second
        // main window consumes the same handoff.
        try {
            const curRaw = localStorage.getItem(keys.request);
            const cur = curRaw ? JSON.parse(curRaw) : null;
            if (cur && cur.id === req.id) localStorage.removeItem(keys.request);
        } catch (_) { /* ignore */ }

        // Pull latest session record written by the requesting window before mounting.
        this._syncLocalPageSessionsFromStorage();
        this._mergeLocalPageSessions();
        try {
            const shown = await this.showPageSession(req.session_id, {
                openInSplit: req.open_in_split !== false,
                focus: req.focus !== false,
                fromHandoff: true,
            });
            const ok = Boolean(shown && shown.ok && shown.display_mode !== 'standalone_window');
            this._writePageHandoffAck({
                id: req.id,
                session_id: req.session_id,
                ok,
                display_mode: shown?.display_mode || 'split_pane',
                acked_at: Date.now(),
            });
            if (ok) {
                const rec = this._getPageSessionRec(req.session_id);
                this.showToast?.(this._pageT('page_handoff_received_toast', {
                    name: rec?.name || req.session_id,
                }));
            }
            return ok;
        } catch (err) {
            this._writePageHandoffAck({
                id: req.id,
                session_id: req.session_id,
                ok: false,
                error: String((err && err.message) || err),
                acked_at: Date.now(),
            });
            return false;
        }
    }

    async _requestMainWindowPageHandoff(sessionId, { openInSplit = true, focus = true, timeoutMs = 1200 } = {}) {
        const liveMain = this._readLiveMainWindowHeartbeat();
        if (!liveMain) {
            return { handedOff: false, reason: 'no_main_window' };
        }
        const keys = this._pageHandoffKeys();
        const reqId = 'hoff_' + Date.now().toString(36) + '_' + Math.random().toString(36).slice(2, 7);
        const req = {
            id: reqId,
            type: 'open_in_main',
            session_id: sessionId,
            target_window_id: liveMain.window_id || null,
            open_in_split: !!openInSplit,
            focus: !!focus,
            requested_at: Date.now(),
        };
        return await new Promise((resolve) => {
            let settled = false;
            let pollTimer = null;
            let timeoutTimer = null;
            const cleanup = () => {
                if (pollTimer) { clearInterval(pollTimer); pollTimer = null; }
                if (timeoutTimer) { clearTimeout(timeoutTimer); timeoutTimer = null; }
                if (typeof window !== 'undefined' && typeof window.removeEventListener === 'function') {
                    window.removeEventListener('storage', onStorage);
                }
                if (this._pageHandoffChannel && typeof this._pageHandoffChannel.removeEventListener === 'function') {
                    this._pageHandoffChannel.removeEventListener('message', onMsg);
                }
                try {
                    const curRaw = localStorage.getItem(keys.request);
                    const cur = curRaw ? JSON.parse(curRaw) : null;
                    if (cur && cur.id === reqId) localStorage.removeItem(keys.request);
                } catch (_) { /* ignore */ }
            };
            const finish = (result) => {
                if (settled) return;
                settled = true;
                cleanup();
                resolve(result);
            };
            const checkAck = (candidate) => {
                let ack = candidate || null;
                if (!ack) {
                    try {
                        const raw = localStorage.getItem(keys.ack);
                        ack = raw ? JSON.parse(raw) : null;
                    } catch (_) { ack = null; }
                }
                if (ack && ack.id === reqId) {
                    if (ack.ok) {
                        finish({ handedOff: true, display_mode: ack.display_mode || 'split_pane' });
                    } else {
                        finish({ handedOff: false, reason: ack.error || 'handoff_rejected' });
                    }
                }
            };
            const onStorage = (ev) => {
                if (ev.key === null || ev.key === keys.ack) checkAck();
            };
            const onMsg = (ev) => {
                if (ev?.data?.kind === 'ack') checkAck(ev.data.ack);
            };
            if (typeof window !== 'undefined' && typeof window.addEventListener === 'function') {
                window.addEventListener('storage', onStorage);
            }
            if (this._pageHandoffChannel && typeof this._pageHandoffChannel.addEventListener === 'function') {
                this._pageHandoffChannel.addEventListener('message', onMsg);
            }
            // Write request to dedicated single-writer key (never races with omt_page_sessions_v1).
            try {
                localStorage.setItem(keys.request, JSON.stringify(req));
            } catch (_) {
                finish({ handedOff: false, reason: 'storage_error' });
                return;
            }
            try {
                this._pageHandoffChannel?.postMessage?.({ kind: 'request', req });
            } catch (_) { /* ignore */ }
            pollTimer = setInterval(() => checkAck(), 60);
            timeoutTimer = setTimeout(() => finish({ handedOff: false, reason: 'timeout' }), timeoutMs);
            checkAck();
        });
    }

    _pageSessionPresets() {
        return [
            {
                id: 'gemini',
                name: 'Gemini (Carbon)',
                url: 'https://gemini.google.com/app',
                hint: 'Google Gemini / Carbon',
            },
            {
                id: 'chatgpt',
                name: 'ChatGPT',
                url: 'https://chatgpt.com/',
                hint: 'OpenAI ChatGPT Web',
            },
            {
                id: 'claude',
                name: 'Claude',
                url: 'https://claude.ai/',
                hint: 'Anthropic Claude Web',
            },
        ];
    }

    _detectPageSceneFromUrl(rawUrl) {
        const s = String(rawUrl || '').trim();
        if (!s) return 'custom';
        const normalized = (s.includes('://') || s === 'about:blank') ? s : `https://${s}`;
        let host = '';
        try { host = new URL(normalized).hostname.toLowerCase(); } catch (_) { return 'custom'; }
        if (host === 'gemini.google.com' || host.endsWith('.gemini.google.com')) return 'gemini';
        if (host === 'chatgpt.com' || host.endsWith('.chatgpt.com') || host === 'chat.openai.com') return 'chatgpt';
        if (host === 'claude.ai' || host.endsWith('.claude.ai')) return 'claude';
        return 'custom';
    }

    _pageSupportsYolo(recOrUrl) {
        if (typeof recOrUrl === 'string') {
            return this._detectPageSceneFromUrl(recOrUrl) !== 'custom';
        }
        if (!recOrUrl || typeof recOrUrl !== 'object') return false;
        // Always expose the toggle if YOLO is already active so the user can turn it off.
        if (recOrUrl.yolo === true) return true;
        // Custom approval rules explicitly configured on this page session opt into YOLO UI.
        const rules = recOrUrl.rules;
        if (rules && typeof rules === 'object' && Object.keys(rules).length > 0) return true;
        if (recOrUrl.url) {
            return this._detectPageSceneFromUrl(recOrUrl.url) !== 'custom';
        }
        return ['gemini', 'chatgpt', 'claude'].includes(String(recOrUrl.preset || ''));
    }

    _pageSessionsSupported() {
        return Boolean(
            this._shellInfo?.page_sessions === true
            && typeof window !== 'undefined'
            && window.__omtShellBridge?.invokeCommand,
        );
    }

    _pageInvoke(cmd, args = {}) {
        const invoke = window.__omtShellBridge?.invokeCommand?.(window);
        if (typeof invoke !== 'function') {
            return Promise.reject(new Error('Native desktop shell (omtn) is required for embedded Page Sessions'));
        }
        return invoke(cmd, args);
    }

    _isPageSession(sessionId) {
        if (!sessionId) return false;
        if (this._pageSessionsById?.get(sessionId)) return true;
        // Re-sync from localStorage in case another window (e.g. Osan window vs
        // Split View / main window) created this page session after startup.
        this._syncLocalPageSessionsFromStorage?.();
        if (this._pageSessionsById?.get(sessionId)) return true;
        const row = (this.sessions || []).find(s => s && s.id === sessionId);
        return row?.session_kind === 'page' || row?.is_local_page === true;
    }

    _getPageSessionRec(sessionId) {
        if (!sessionId) return null;
        let rec = this._pageSessionsById?.get(sessionId) || null;
        if (!rec) {
            this._syncLocalPageSessionsFromStorage?.();
            rec = this._pageSessionsById?.get(sessionId) || null;
        }
        return rec;
    }

    _normalizeStoredPageRecord(item, { fromStartup = false } = {}) {
        if (!item || typeof item.id !== 'string' || !item.id.startsWith('page_')) return null;
        const partition = String(item.partition || 'default');
        const isEphemeral = partition === 'ephemeral';
        const defaultState = fromStartup
            ? (isEphemeral ? 'expired_after_restart' : 'hibernated')
            : String(item.page_state || 'idle');
        const defaultStatus = fromStartup
            ? (isEphemeral ? 'expired' : 'hibernated')
            : String(item.status || 'running');
        return {
            id: item.id,
            name: String(item.name || 'Page Session'),
            url: String(item.url || 'https://gemini.google.com/app'),
            preset: String(item.preset || 'custom'),
            yolo: item.yolo === true,
            rules: (item.rules && typeof item.rules === 'object') ? item.rules : {},
            group_name: typeof item.group_name === 'string' ? item.group_name.trim() : '',
            tags: Array.isArray(item.tags) ? item.tags.map(String).slice(0, 12) : [],
            partition,
            viewport: (item.viewport && typeof item.viewport === 'object') ? item.viewport : { width: 1280, height: 800 },
            background: item.background === true,
            close_policy: String(item.close_policy || 'manual'),
            created_at: item.created_at || new Date().toISOString(),
            updated_at: item.updated_at || item.created_at || new Date().toISOString(),
            last_title: String(item.last_title || ''),
            status: defaultStatus,
            page_state: defaultState,
            recoverable: fromStartup ? true : Boolean(item.recoverable),
            model_label: String(item.model_label || ''),
            steps: '',
            auto_approved_count: 0,
            downloads_count: 0,
        };
    }

    _readStoredPageSessionsRaw() {
        try {
            const raw = localStorage.getItem('omt_page_sessions_v1');
            const parsed = raw ? JSON.parse(raw) : [];
            return Array.isArray(parsed) ? parsed : [];
        } catch (_) {
            return [];
        }
    }

    _serializePageRecord(p) {
        return {
            id: p.id,
            name: p.name,
            url: p.url,
            preset: p.preset,
            yolo: !!p.yolo,
            rules: p.rules || {},
            group_name: typeof p.group_name === 'string' ? p.group_name.trim() : '',
            tags: Array.isArray(p.tags) ? p.tags : [],
            partition: p.partition || 'default',
            viewport: p.viewport || { width: 1280, height: 800 },
            background: !!p.background,
            close_policy: p.close_policy || 'manual',
            created_at: p.created_at,
            updated_at: p.updated_at,
            last_title: p.last_title || '',
            model_label: p.model_label || '',
        };
    }

    _loadLocalPageSessions() {
        const map = new Map();
        for (const item of this._readStoredPageSessionsRaw()) {
            const rec = this._normalizeStoredPageRecord(item, { fromStartup: true });
            if (rec) map.set(rec.id, rec);
        }
        this._pageSessionsById = map;
        return map;
    }

    _syncLocalPageSessionsFromStorage() {
        if (!this._pageSessionsById) this._pageSessionsById = new Map();
        const stored = this._readStoredPageSessionsRaw();
        const seen = new Set();
        for (const item of stored) {
            if (!item || typeof item.id !== 'string' || !item.id.startsWith('page_')) continue;
            seen.add(item.id);
            const existing = this._pageSessionsById.get(item.id);
            if (!existing) {
                const rec = this._normalizeStoredPageRecord(item, { fromStartup: false });
                if (rec) this._pageSessionsById.set(rec.id, rec);
            } else {
                existing.name = String(item.name || existing.name);
                existing.url = String(item.url || existing.url);
                existing.yolo = item.yolo === true;
                existing.rules = (item.rules && typeof item.rules === 'object') ? item.rules : existing.rules;
                if (typeof item.group_name === 'string') existing.group_name = item.group_name.trim();
                existing.tags = Array.isArray(item.tags) ? item.tags.map(String).slice(0, 12) : existing.tags;
                existing.updated_at = item.updated_at || existing.updated_at;
            }
        }
        for (const id of Array.from(this._pageSessionsById.keys())) {
            if (!seen.has(id) && !this._pageNativeOpen?.has(id)) {
                this._pageSessionsById.delete(id);
            }
        }
        return this._pageSessionsById;
    }

    // Atomic per-record upsert/delete against localStorage so concurrent windows
    // (main, Split View, standalone Osan) NEVER overwrite each other's page sessions.
    _upsertLocalPageSession(rec) {
        if (!rec || !rec.id) return;
        if (!this._pageSessionsById) this._pageSessionsById = new Map();
        this._pageSessionsById.set(rec.id, rec);
        try {
            const stored = this._readStoredPageSessionsRaw();
            const serialized = this._serializePageRecord(rec);
            const idx = stored.findIndex(item => item && item.id === rec.id);
            if (idx >= 0) stored[idx] = serialized;
            else stored.push(serialized);
            localStorage.setItem('omt_page_sessions_v1', JSON.stringify(stored));
        } catch (_) { /* ignore quota errors */ }
    }

    _removeLocalPageSession(sessionId) {
        if (!sessionId) return;
        this._pageSessionsById?.delete(sessionId);
        try {
            const stored = this._readStoredPageSessionsRaw().filter(item => item && item.id !== sessionId);
            localStorage.setItem('omt_page_sessions_v1', JSON.stringify(stored));
        } catch (_) { /* ignore quota errors */ }
    }

    _saveLocalPageSessions() {
        try {
            // Merge into latest storage instead of blind overwrite so another
            // window's newly created page session is never clobbered.
            const merged = new Map();
            for (const item of this._readStoredPageSessionsRaw()) {
                if (item && typeof item.id === 'string' && item.id.startsWith('page_')) {
                    merged.set(item.id, item);
                }
            }
            for (const [id, rec] of (this._pageSessionsById || new Map()).entries()) {
                merged.set(id, this._serializePageRecord(rec));
            }
            localStorage.setItem('omt_page_sessions_v1', JSON.stringify(Array.from(merged.values())));
        } catch (_) { /* ignore quota errors */ }
    }

    _pageSessionRow(rec) {
        const isNativeOpen = !!(this._pageNativeOpen && this._pageNativeOpen.has(rec.id));
        const effectiveStatus = isNativeOpen ? 'running' : (rec.status || 'running');
        return {
            id: rec.id,
            name: rec.name,
            session_kind: 'page',
            is_local_page: true,
            status: effectiveStatus,
            recoverable: !isNativeOpen && (rec.recoverable === true || effectiveStatus === 'expired' || effectiveStatus === 'hibernated'),
            device_id: '',
            group_name: typeof rec.group_name === 'string' ? rec.group_name : '',
            tags: Array.isArray(rec.tags) ? rec.tags : [],
            partition: rec.partition || 'default',
            viewport: rec.viewport || { width: 1280, height: 800 },
            visible: !rec.background,
            close_policy: rec.close_policy || 'manual',
            url: rec.url,
            preset: rec.preset || 'custom',
            yolo: !!rec.yolo,
            rules: rec.rules || {},
            page_state: rec.page_state || 'idle',
            page_mode: rec.page_mode || '',
            model_label: rec.model_label || '',
            steps: rec.steps || '',
            outcome: rec.outcome || null,
            failure_code: rec.failure_code || null,
            failure_reason: rec.failure_reason || null,
            waiting_summary: rec.waiting_summary || null,
            last_title: rec.last_title || '',
            auto_approved_count: rec.auto_approved_count || 0,
            downloads_count: rec.downloads_count || 0,
            cmd: rec.url,
            created_at: rec.created_at,
            updated_at: rec.updated_at,
        };
    }

    _mergeLocalPageSessions() {
        if (!this._pageSessionsById) this._loadLocalPageSessions();
        else this._syncLocalPageSessionsFromStorage();
        const remote = (Array.isArray(this.sessions) ? this.sessions : []).filter(
            s => s && s.session_kind !== 'page' && !s.is_local_page,
        );
        const pages = Array.from(this._pageSessionsById.values()).map(r => this._pageSessionRow(r));
        this.sessions = remote.concat(pages);
        return this.sessions;
    }

    _initPageSessions() {
        if (this._pageSessionsInitialized) return;
        this._pageSessionsInitialized = true;
        this._pageNativeOpen = new Set();
        this._pageLastBounds = new Map();
        this._pageEventCallbacks = new Set();
        this._loadLocalPageSessions();
        this._mergeLocalPageSessions();
        const handoffKeys = this._pageHandoffKeys();

        if (!this._isAgentOnlyWindow()) {
            this._writeMainWindowPageHeartbeat();
            this._pageHeartbeatInterval = setInterval(() => this._writeMainWindowPageHeartbeat(), 3000);
        }

        if (typeof BroadcastChannel === 'function') {
            try {
                this._pageHandoffChannel = new BroadcastChannel(handoffKeys.channel);
                this._pageHandoffChannel.addEventListener('message', (ev) => {
                    const msg = ev?.data;
                    if (msg?.kind === 'request') {
                        void this._consumePendingPageHandoff();
                    } else if (msg?.kind === 'claim_page' && msg.page_id && msg.owner_window_id) {
                        this._handleForeignPageOwnershipClaim(msg.page_id, msg.owner_window_id);
                    } else if (msg?.kind === 'page_event' && msg.page_id && msg.event_kind) {
                        this._handleRelayedPageEvent(msg);
                    }
                });
            } catch (_) { /* ignore */ }
        }

        if (typeof window !== 'undefined' && typeof window.addEventListener === 'function') {
            window.addEventListener('storage', (ev) => {
                if (ev.key === handoffKeys.request) {
                    void this._consumePendingPageHandoff();
                    return;
                }
                if (ev.key !== null && ev.key !== 'omt_page_sessions_v1' && ev.key !== 'omt_page_groups_v1') return;
                this._syncLocalPageSessionsFromStorage();
                this._mergeLocalPageSessions();
                this.renderSessionList?.();
                this.renderPageList?.();
                for (const sid of (this._pageSessionsById?.keys() || [])) {
                    this._updatePageViewChrome(sid);
                }
                this._renderSplitChrome?.();
            });
            window.addEventListener('beforeunload', () => this._clearMainWindowPageHeartbeat());
            window.addEventListener('pagehide', () => this._clearMainWindowPageHeartbeat());
        }

        if (typeof window !== 'undefined') {
            const onPageEvent = (rawEv) => {
                const unwrapped = (rawEv && typeof rawEv === 'object' && !rawEv.page_id && rawEv.payload && typeof rawEv.payload === 'object')
                    ? rawEv.payload
                    : rawEv;
                this._handleNativePageEvent(unwrapped);
            };
            const useDirected = Boolean(window.__OMT_SHELL__ && window.__OMT_SHELL__.directed_events === true);
            if (typeof window.__omtListenEvent === 'function' && (useDirected || !(window.__TAURI__?.event?.listen))) {
                this._pageEventUnlisten = window.__omtListenEvent('omt-page-event', onPageEvent);
            } else if (window.__TAURI__?.event && typeof window.__TAURI__.event.listen === 'function') {
                window.__TAURI__.event.listen('omt-page-event', onPageEvent)
                    .then((unlisten) => { this._pageEventUnlisten = unlisten; })
                    .catch(() => {});
            }
        }

        if (typeof window !== 'undefined') {
            const onViewportChange = () => this._schedulePageBoundsSync();
            const onWindowFocus = () => {
                if (!this._isAgentOnlyWindow()) this._writeMainWindowPageHeartbeat({ force: true });
                this._schedulePageBoundsSync({ force: true });
            };
            const onVisibilityChange = () => {
                this._schedulePageBoundsSync({ force: !document.hidden });
            };
            window.addEventListener('resize', onViewportChange);
            window.addEventListener('focus', onWindowFocus);
            window.addEventListener('orientationchange', onViewportChange);
            window.addEventListener('omt:android-insets', onViewportChange);
            window.visualViewport?.addEventListener?.('resize', onViewportChange);
            window.visualViewport?.addEventListener?.('scroll', onViewportChange);
            document.addEventListener('visibilitychange', onVisibilityChange);
            if (typeof MutationObserver !== 'undefined' && document.body) {
                this._pageOcclusionObserver = new MutationObserver(() => {
                    if (this._pageNativeOpen && this._pageNativeOpen.size > 0) {
                        this._schedulePageBoundsSync();
                    }
                });
                this._pageOcclusionObserver.observe(document.body, {
                    childList: true,
                    subtree: true,
                    attributes: true,
                    attributeFilter: ['style', 'class', 'hidden', 'open'],
                });
            }
            this._pageReconcileInterval = setInterval(() => {
                if (!this._isAgentOnlyWindow()) {
                    void this._consumePendingPageHandoff();
                }
                const hasPageEntry = Object.values(this.terminals || {}).some((e) => e && e.isPage);
                if ((this._pageNativeOpen && this._pageNativeOpen.size > 0) || hasPageEntry) {
                    this._syncPageSessionsBounds();
                }
            }, 350);
        }
        if (!this._isAgentOnlyWindow()) {
            void this._consumePendingPageHandoff();
        }
    }

    _handleNativePageEvent(rawEvt) {
        if (!rawEvt || typeof rawEvt !== 'object') return;
        const evt = (!rawEvt.page_id && rawEvt.payload && typeof rawEvt.payload === 'object' && rawEvt.payload.page_id)
            ? rawEvt.payload
            : rawEvt;
        const pageId = String(evt.page_id || '').trim();
        const kind = String(evt.kind || '').trim();
        const payload = (evt.payload && typeof evt.payload === 'object') ? evt.payload : {};
        let rec = this._pageSessionsById?.get(pageId);
        if (!rec && pageId) {
            this._syncLocalPageSessionsFromStorage?.();
            rec = this._pageSessionsById?.get(pageId);
        }
        if (!rec) return;

        let changed = false;
        // `download_started` / `download_finished` carry the file download URL in
        // `payload.url`, not the page's navigation URL — never overwrite `rec.url`.
        const isDownloadEvent = kind === 'download_started' || kind === 'download_finished';
        if (!isDownloadEvent && typeof payload.url === 'string' && payload.url.trim()
            && payload.url !== 'about:blank' && payload.url !== rec.url) {
            rec.url = String(payload.url).trim();
            rec.preset = this._detectPageSceneFromUrl(rec.url);
            changed = true;
        }
        if (kind !== 'turn_done' && kind !== 'dom_idle') {
            this._cancelPageAutoCloseTimer?.(pageId);
        }
        if (typeof payload.title === 'string' && payload.title !== rec.last_title) {
            rec.last_title = payload.title;
            changed = true;
        }
        if (typeof payload.state === 'string' && payload.state !== rec.page_state) {
            rec.page_state = payload.state;
            changed = true;
        }
        if (typeof payload.page_mode === 'string' && payload.page_mode !== rec.page_mode) {
            rec.page_mode = payload.page_mode;
            changed = true;
        }
        if (typeof payload.model_label === 'string' && payload.model_label !== rec.model_label) {
            rec.model_label = payload.model_label;
            changed = true;
        }
        if (typeof payload.outcome === 'string' || payload.outcome === null) {
            rec.outcome = payload.outcome;
        }
        if (typeof payload.failure_code === 'string' || payload.failure_code === null) {
            rec.failure_code = payload.failure_code;
        }
        if (typeof payload.failure_reason === 'string' || payload.failure_reason === null) {
            rec.failure_reason = payload.failure_reason;
        }
        if (typeof payload.waiting_summary === 'string' || payload.waiting_summary === null) {
            rec.waiting_summary = payload.waiting_summary;
        }
        if (typeof payload.steps === 'string') {
            rec.steps = payload.steps;
        }
        if (typeof payload.auto_approved_count === 'number') {
            rec.auto_approved_count = payload.auto_approved_count;
            changed = true;
        }
        if (kind === 'approval_needed') {
            rec.page_state = payload.intervention_kind === 'awaiting_user_input'
                ? 'awaiting_user_input'
                : 'awaiting_approval';
            rec.pending_approval = payload;
            changed = true;
        } else if (kind === 'yolo_approved') {
            rec.pending_approval = null;
            rec.auto_approved_count = Number(payload.auto_approved_count) || ((rec.auto_approved_count || 0) + 1);
            rec.audit_log = Array.isArray(rec.audit_log) ? rec.audit_log : [];
            rec.audit_log.push({
                timestamp: payload.timestamp || new Date().toISOString(),
                page_id: pageId,
                url: payload.url || rec.url,
                selector: payload.selector || '',
                button_text: payload.button_text || '',
                matched_rule: payload.matched_rule || 'default_allowlist',
                summary: payload.summary || '',
            });
            if (rec.audit_log.length > 100) rec.audit_log.shift();
            try { console.info('[omt-page-yolo-audit]', JSON.stringify(rec.audit_log[rec.audit_log.length - 1])); } catch (_) {}
            changed = true;
            this.showToast?.(this._pageT('page_yolo_auto_approved_toast', {
                name: rec.name,
                button: payload.button_text || 'Allow',
                count: rec.auto_approved_count,
            }));
        } else if (kind === 'turn_done' || kind === 'dom_idle') {
            rec.page_state = typeof payload.state === 'string' && payload.state ? payload.state : 'idle';
            if (rec.page_state === 'idle') rec.pending_approval = null;
            if (payload.last_reply) rec.last_reply = String(payload.last_reply);
            changed = true;
            const shouldAutoClose = rec.page_state === 'idle' && (
                (rec.close_policy === 'auto_on_complete' && kind === 'turn_done')
                || (rec.close_policy === 'auto_on_idle' && (kind === 'turn_done' || kind === 'dom_idle'))
            );
            if (shouldAutoClose) {
                this._cancelPageAutoCloseTimer?.(pageId);
                this._pageAutoCloseTimers ||= new Map();
                const expectedUpdated = rec.updated_at;
                const timer = setTimeout(() => {
                    this._pageAutoCloseTimers?.delete(pageId);
                    const latest = this._pageSessionsById?.get(pageId);
                    if (!latest || latest.page_state !== 'idle') return;
                    if (expectedUpdated && latest.updated_at !== expectedUpdated && latest.page_state !== 'idle') return;
                    void this.deletePageSession(pageId);
                }, 1500);
                this._pageAutoCloseTimers.set(pageId, timer);
            }
        } else if (kind === 'download_started') {
            try { console.info('[omt-page-download]', JSON.stringify({ event: 'started', page_id: pageId, filename: payload.filename || '', url: payload.url || '' })); } catch (_) {}
        } else if (kind === 'download_finished') {
            rec.downloads_count = (rec.downloads_count || 0) + 1;
            try { console.info('[omt-page-download]', JSON.stringify({ event: 'finished', page_id: pageId, filename: payload.filename || '', size_bytes: payload.size_bytes || 0, success: payload.success !== false })); } catch (_) {}
            changed = true;
        } else if (kind === 'page_hidden') {
            rec.background = true;
            rec.display_mode = 'background';
            this._pageStandaloneOpen?.delete(pageId);
            changed = true;
        } else if (kind === 'page_error') {
            try { console.warn('[omt-page-error]', JSON.stringify({ page_id: pageId, ...payload })); } catch (_) {}
        } else if (kind === 'stalled') {
            if (typeof payload.quiet_ms === 'number') rec.last_quiet_ms = payload.quiet_ms;
        }
        if (kind === 'turn_done' || kind === 'dom_idle' || (typeof payload.state === 'string' && payload.state !== 'thinking')) {
            rec.last_quiet_ms = 0;
        }
        rec.last_event_at = Date.now();
        if (kind === 'navigation' || kind === 'navigated' || kind === 'page_loaded') {
            const curSize = this._readSessionFontSize?.(pageId);
            if (typeof curSize === 'number' && curSize !== 14) {
                void this._applyPageSessionFontSize?.(pageId, curSize);
            }
        }

        if (changed) {
            rec.updated_at = new Date().toISOString();
            this._upsertLocalPageSession(rec);
            this._syncPageRowInSessions(rec);
            this._updatePageViewChrome(pageId);
            this.renderSessionList?.();
            this.renderPageList?.();
            this._renderSplitChrome?.();
        }

        const eventId = String(
            evt.event_id || `pe_${Date.now().toString(36)}_${Math.random().toString(36).slice(2, 8)}`
        );
        if (!this._rememberRelayedPageEventId(eventId)) return;

        // Notify in-process waiters (e.g. page_session_prompt wait=true)
        for (const cb of Array.from(this._pageEventCallbacks || [])) {
            try { cb(pageId, kind, payload); } catch (_) {}
        }

        // Forward to Osan event watchers (watch_subscribe) in this window
        if (typeof this._agentNotifyPageEvent === 'function') {
            this._agentNotifyPageEvent(pageId, kind, payload);
        }

        // Relay native page events to sibling windows (e.g. standalone Osan window
        // watching a page docked in main window Split View) via BroadcastChannel.
        if (this._pageHandoffChannel) {
            try {
                this._pageHandoffChannel.postMessage({
                    kind: 'page_event',
                    event_id: eventId,
                    page_id: pageId,
                    event_kind: kind,
                    payload,
                });
            } catch (_) { /* ignore */ }
        }
    }

    _rememberRelayedPageEventId(eventId) {
        if (!eventId) return true;
        this._pageRelayedEventIds ||= new Set();
        if (this._pageRelayedEventIds.has(eventId)) return false;
        this._pageRelayedEventIds.add(eventId);
        if (this._pageRelayedEventIds.size > 200) {
            const first = this._pageRelayedEventIds.values().next().value;
            if (first !== undefined) this._pageRelayedEventIds.delete(first);
        }
        return true;
    }

    _handleRelayedPageEvent(msg) {
        if (!msg || typeof msg !== 'object') return;
        const eventId = String(msg.event_id || '').trim();
        if (eventId && !this._rememberRelayedPageEventId(eventId)) return;
        const pageId = String(msg.page_id || '').trim();
        const kind = String(msg.event_kind || '').trim();
        const payload = (msg.payload && typeof msg.payload === 'object') ? msg.payload : {};
        if (!pageId || !kind) return;

        // Keep local page record metadata aligned without re-saving or re-broadcasting.
        const rec = this._pageSessionsById?.get(pageId);
        if (rec) {
            if (kind !== 'download_started' && kind !== 'download_finished'
                && typeof payload.url === 'string' && payload.url.trim()
                && payload.url !== 'about:blank') {
                rec.url = String(payload.url).trim();
            }
            if (typeof payload.state === 'string' && payload.state) {
                rec.page_state = payload.state;
            }
            if (kind === 'turn_done' || kind === 'dom_idle') {
                rec.page_state = typeof payload.state === 'string' && payload.state ? payload.state : 'idle';
                if (payload.last_reply) rec.last_reply = String(payload.last_reply);
            }
            this._syncPageRowInSessions?.(rec);
            this._updatePageViewChrome?.(pageId);
        }

        for (const cb of Array.from(this._pageEventCallbacks || [])) {
            try { cb(pageId, kind, payload); } catch (_) {}
        }

        // Forward to Osan watchers in this sibling window — NEVER re-broadcast.
        if (typeof this._agentNotifyPageEvent === 'function') {
            this._agentNotifyPageEvent(pageId, kind, payload);
        }
    }

    _syncPageRowInSessions(rec) {
        const row = this._pageSessionRow(rec);
        if (!Array.isArray(this.sessions)) this.sessions = [];
        const idx = this.sessions.findIndex(s => s && s.id === rec.id);
        if (idx >= 0) this.sessions[idx] = row;
        else this.sessions.push(row);
        return row;
    }

    _pageT(key, vars = null) {
        if (typeof this.t === 'function') return this.t(key, vars);
        return key;
    }

    async createPageSession({
        url = 'https://gemini.google.com/app',
        name = '',
        preset = '',
        yolo = false,
        rules = {},
        group_name = '',
        group = '',
        tags = [],
        partition = 'default',
        viewport = null,
        visible = true,
        timeout_ms = 0,
        close_policy = 'manual',
        open = true,
        openInSplit = false,
    } = {}) {
        if (!this._pageSessionsById) this._initPageSessions();
        const rawUrl = String(url || 'https://gemini.google.com/app').trim();
        const normalizedUrl = (rawUrl.includes('://') || rawUrl === 'about:blank') ? rawUrl : `https://${rawUrl}`;
        let parsedHost = 'Page';
        try { parsedHost = new URL(normalizedUrl).hostname || 'Page'; } catch (_) {
            throw new Error(`Invalid URL: ${rawUrl}`);
        }
        const detectedPreset = preset || (
            parsedHost.includes('gemini.google.com') ? 'gemini'
                : (parsedHost.includes('chatgpt.com') || parsedHost.includes('openai.com')) ? 'chatgpt'
                    : parsedHost.includes('claude.ai') ? 'claude' : 'custom'
        );
        const defaultName = name.trim() || (
            detectedPreset === 'gemini' ? 'Gemini (Carbon)'
                : detectedPreset === 'chatgpt' ? 'ChatGPT'
                    : detectedPreset === 'claude' ? 'Claude' : parsedHost
        );
        const id = 'page_' + Date.now().toString(36) + '_' + Math.random().toString(36).slice(2, 7);
        const now = new Date().toISOString();
        const vp = (viewport && typeof viewport === 'object')
            ? {
                width: Math.max(320, Math.min(Number(viewport.width) || 1280, 3840)),
                height: Math.max(200, Math.min(Number(viewport.height) || 800, 2160)),
            }
            : { width: 1280, height: 800 };
        const isBackground = visible === false;
        const rec = {
            id,
            name: defaultName,
            url: normalizedUrl,
            preset: detectedPreset,
            yolo: !!yolo,
            rules: (rules && typeof rules === 'object') ? rules : {},
            group_name: String(group || group_name || '').trim(),
            tags: Array.isArray(tags) ? tags.map(t => String(t).trim()).filter(Boolean).slice(0, 12) : [],
            partition: String(partition || 'default').trim() || 'default',
            viewport: vp,
            background: isBackground,
            close_policy: ['manual', 'auto_on_complete', 'auto_on_idle'].includes(close_policy) ? close_policy : 'manual',
            created_at: now,
            updated_at: now,
            last_title: defaultName,
            page_state: 'idle',
            model_label: '',
            steps: '',
            auto_approved_count: 0,
            downloads_count: 0,
        };
        this._upsertLocalPageSession(rec);
        if (rec.group_name) this._ensurePageGroupExists(rec.group_name);
        const row = this._syncPageRowInSessions(rec);
        this.renderSessionList?.();
        this.renderPageList?.();

        if (Number(timeout_ms) > 0) {
            const ms = Math.max(5000, Math.min(Number(timeout_ms), 86400000));
            this._pageTimeoutTimers ||= new Map();
            const t = setTimeout(() => {
                this._pageTimeoutTimers?.delete(id);
                void this.deletePageSession(id);
            }, ms);
            this._pageTimeoutTimers.set(id, t);
        }

        if (isBackground) {
            rec.display_mode = 'background';
            if (this._pageSessionsSupported()) {
                const opened = await this._ensureNativePageOpen(id, {
                    x: 0, y: 0, width: vp.width, height: vp.height, visible: false, standalone: false, focus: false,
                });
                if (!opened && this._pageLastOpenError?.get(id)) {
                    row.native_open_error = this._pageLastOpenError.get(id);
                }
            }
        } else if (open) {
            const shown = await this.showPageSession(id, { openInSplit, focus: true });
            if (shown) {
                row.attached = !!shown.attached;
                row.display_mode = shown.display_mode;
                if (shown.native_open_error) row.native_open_error = shown.native_open_error;
            }
        }
        return row;
    }

    _isAgentOnlyWindow() {
        // `_shellInfo.agent_window` is the desktop capability flag ("shell can open a
        // standalone Osan window") and is `true` in EVERY desktop window (including main
        // and split terminal windows). A standalone Osan window is identified strictly by
        // `_agentDesktopWindow === true` (set by app.js for `?agent=1`) or the URL query.
        if (this._agentDesktopWindow === true) return true;
        try {
            if (typeof location !== 'undefined' && typeof location.search === 'string') {
                return /[?&]agent=1(&|$)/.test(location.search);
            }
        } catch (_) { /* ignore */ }
        return false;
    }

    _isPageSessionAttachedToUi(sessionId) {
        if (!sessionId) return false;
        if (this._pageStandaloneOpen?.has(sessionId)) return true;
        if (this._splitPane?.(sessionId)) {
            const pane = this._splitPane(sessionId);
            return !pane.minimized;
        }
        const entry = this.terminals?.[sessionId];
        return !!(entry && entry.isPage && this.currentSessionId === sessionId);
    }

    _computeCenteredStandaloneBounds(rec) {
        const vp = rec?.viewport || {};
        const availW = (typeof window !== 'undefined' && (window.innerWidth || window.screen?.availWidth)) || 1440;
        const availH = (typeof window !== 'undefined' && (window.innerHeight || window.screen?.availHeight)) || 900;
        const defaultW = Math.round(Math.min(1280, Math.max(820, availW * 0.72)));
        const defaultH = Math.round(Math.min(860, Math.max(580, availH * 0.78)));
        const width = Math.max(480, Math.min(Number(vp.width) || defaultW, Math.max(defaultW, availW - 48)));
        const height = Math.max(360, Math.min(Number(vp.height) || defaultH, Math.max(defaultH, availH - 48)));
        const x = Math.max(24, Math.round((availW - width) / 2));
        const y = Math.max(24, Math.round((availH - height) / 2));
        return { x, y, width, height };
    }

    _isMobilePageShell() {
        return !!(this._shellInfo && this._shellInfo.mobile_shell === true && !this._shellInfo.desktop_shell);
    }

    async _openPageStandaloneWindow(sessionId, { focus = true, reason = '' } = {}) {
        const rec = this._getPageSessionRec(sessionId);
        if (!rec) return { ok: false, attached: false, display_mode: 'background' };
        const centered = this._computeCenteredStandaloneBounds(rec);
        const bounds = {
            x: centered.x,
            y: centered.y,
            width: centered.width,
            height: centered.height,
            visible: true,
            standalone: true,
            focus: !!focus,
        };
        this._pageStandaloneOpen ||= new Set();
        let opened = true;
        if (this._pageSessionsSupported()) {
            if (!this._pageNativeOpen?.has(sessionId)) {
                opened = await this._ensureNativePageOpen(sessionId, bounds);
            } else {
                await this._pageInvoke('page_session_set_bounds', { pageId: sessionId, bounds });
                this._pageLastBounds?.set(sessionId, bounds);
            }
        }
        if (opened) {
            this._pageStandaloneOpen.add(sessionId);
            rec.background = false;
            rec.display_mode = 'standalone_window';
            rec.updated_at = new Date().toISOString();
            this._upsertLocalPageSession(rec);
            this._syncPageRowInSessions(rec);
            this.renderSessionList?.();
            if (reason === 'no_main_window' || reason === 'timeout' || reason === 'handoff_rejected') {
                this.showToast?.(this._pageT('page_handoff_fallback_standalone'));
            }
            return {
                ok: true,
                session_id: sessionId,
                visible: true,
                attached: true,
                display_mode: 'standalone_window',
                ...(reason ? { handoff_fallback: reason } : {}),
            };
        }
        return {
            ok: false,
            session_id: sessionId,
            visible: false,
            attached: false,
            display_mode: 'background',
            native_open_error: this._pageLastOpenError?.get(sessionId) || undefined,
        };
    }

    async showPageSession(sessionId, { openInSplit = true, focus = true, forceStandalone = false, fromHandoff = false } = {}) {
        const rec = this._getPageSessionRec(sessionId);
        if (!rec) throw new Error(`Unknown page session: ${sessionId}`);
        this._pageStandaloneOpen ||= new Set();
        rec.background = false;
        rec.updated_at = new Date().toISOString();
        this._upsertLocalPageSession(rec);
        this._syncPageRowInSessions(rec);
        this.renderSessionList?.();

        if (forceStandalone && !this._isMobilePageShell()) {
            const canOpenHostWindow = this._shellInfo?.desktop_shell === true
                && typeof window !== 'undefined'
                && typeof window.__omtShellBridge?.invokeCommand === 'function';
            if (this._splitViewForSession?.(sessionId)) {
                this._splitRemovePane?.(sessionId);
            }
            if (canOpenHostWindow) {
                try {
                    await this._closeNativePageSession(sessionId);
                    await window.__omtShellBridge.invokeCommand(window)('open_terminal_window', { sessionId });
                    rec.background = false;
                    rec.display_mode = 'standalone_window';
                    rec.updated_at = new Date().toISOString();
                    this._upsertLocalPageSession(rec);
                    this._syncPageRowInSessions(rec);
                    this.renderSessionList?.();
                    this._renderSplitChrome?.();
                    return {
                        ok: true,
                        session_id: sessionId,
                        visible: true,
                        attached: true,
                        display_mode: 'standalone_window',
                    };
                } catch (_) {
                    // Fall back to direct native standalone window if opening a dedicated host window fails.
                }
            }
            return await this._openPageStandaloneWindow(sessionId, { focus });
        }

        // If the user is in fullscreen Agent mode inside a window that has Split View
        // or terminal surface, dock Osan beside it on desktop or close fullscreen Osan
        // on mobile so the page pane is immediately visible.
        if (!this._isAgentOnlyWindow()
            && typeof document !== 'undefined'
            && document.body?.classList?.contains('agent-mode')) {
            if (!this._isMobilePageShell() && typeof this._agentSetPlacement === 'function') {
                this._agentSetPlacement('docked');
            } else if (typeof this.switchAgentView === 'function') {
                this.switchAgentView(false);
            } else if (typeof this.setView === 'function') {
                this.setView('terminal');
            }
        }

        this._pageStandaloneOpen.delete(sessionId);
        let mountedInUi = false;
        let displayMode = 'terminal_pane';
        // Always try Split View first whenever available (even in agent_window if
        // Split View is present in that window).
        if (this._splitView) {
            this._closePageCreateDialog?.();
            this._splitSetSessionsOpen?.(this._splitView, false);
            if (this._splitView.expandedPane && this._splitView.expandedPane.sid !== sessionId) {
                this._splitTogglePaneExpansion?.(this._splitView.expandedPane);
            }
            const existingPane = this._splitPane?.(sessionId);
            if (existingPane) {
                this._splitConnectSelection?.(sessionId);
            } else if (openInSplit) {
                const slot = this._splitEnsureSlotForPane?.(this._splitView) || this._splitFirstSlot?.(1, 1);
                if (slot) this._splitAddPane?.(sessionId, slot);
                else this._splitConnectSelection?.(sessionId);
            } else {
                const slot = this._splitEnsureSlotForPane?.(this._splitView);
                if (slot) this._splitAddPane?.(sessionId, slot);
                else this._splitConnectSelection?.(sessionId);
            }
            const pane = this._splitPane?.(sessionId);
            mountedInUi = !!(pane && !pane.minimized);
            displayMode = mountedInUi ? 'split_pane' : 'standalone_window';
        } else if (!this._isAgentOnlyWindow() && typeof this.connectTerminal === 'function') {
            this._closePageCreateDialog?.();
            this.connectTerminal(sessionId);
            mountedInUi = !!(this.terminals?.[sessionId]?.isPage && this.currentSessionId === sessionId);
            displayMode = mountedInUi ? 'terminal_pane' : 'standalone_window';
        }

        if (mountedInUi) {
            rec.display_mode = displayMode;
            this._broadcastPageOwnershipClaim(sessionId);
            if (this._pageSessionsSupported()) {
                await this._syncPageSessionsBounds({ focusSessionId: focus ? sessionId : null, force: true });
                // Schedule one post-layout sync so freshly mounted Split View cells settle
                // into their exact bounds instead of ejecting to a standalone window when
                // a transient overlay/animation hasn't finished tearing down yet.
                this._schedulePageBoundsSync();
                const entry = this.terminals?.[sessionId];
                const vp = entry?.pageView?.viewport;
                const vpRect = vp?.getBoundingClientRect?.();
                const hasRealViewport = !!(vp && vp.isConnected && vpRect && vpRect.width >= 16 && vpRect.height >= 16);
                if (!this._isMobilePageShell() && !this._pageNativeOpen?.has(sessionId) && !hasRealViewport) {
                    return await this._openPageStandaloneWindow(sessionId, { focus });
                }
            }
            this._upsertLocalPageSession(rec);
            this._syncPageRowInSessions(rec);
            this.renderSessionList?.();
            this._renderSplitChrome?.();
            return {
                ok: true,
                session_id: sessionId,
                visible: true,
                attached: true,
                display_mode: displayMode,
                ...(this._pageLastOpenError?.get(sessionId)
                    ? { native_open_error: this._pageLastOpenError.get(sessionId) }
                    : {}),
            };
        }

        // No local Split View / terminal surface (e.g. standalone Osan window):
        // hand off to the main window to dock into Split View first; only fall back
        // to a centered standalone window if no main window is open or it fails.
        if (!fromHandoff) {
            const handoff = await this._requestMainWindowPageHandoff(sessionId, { openInSplit, focus });
            if (handoff.handedOff) {
                // Close any hidden local WebView opened by this window so only main window owns it.
                if (this._pageNativeOpen?.has(sessionId)) {
                    await this._closeNativePageSession(sessionId);
                }
                rec.display_mode = handoff.display_mode || 'split_pane';
                rec.updated_at = new Date().toISOString();
                this._upsertLocalPageSession(rec);
                this._syncPageRowInSessions(rec);
                this.renderSessionList?.();
                this.showToast?.(this._pageT('page_handoff_sent_toast', { name: rec.name }));
                return {
                    ok: true,
                    session_id: sessionId,
                    visible: true,
                    attached: true,
                    display_mode: rec.display_mode,
                    handed_off: true,
                };
            }
            return await this._openPageStandaloneWindow(sessionId, { focus, reason: handoff.reason || '' });
        }

        // Main window itself could not mount in Split View: fall back to centered standalone window.
        return await this._openPageStandaloneWindow(sessionId, { focus });
    }

    async hidePageSession(sessionId) {
        const rec = this._getPageSessionRec(sessionId);
        if (!rec) throw new Error(`Unknown page session: ${sessionId}`);
        this._pageStandaloneOpen?.delete(sessionId);
        rec.background = true;
        rec.display_mode = 'background';
        rec.updated_at = new Date().toISOString();
        if (this._splitViewForSession?.(sessionId)) {
            this._splitRemovePane?.(sessionId);
        } else if (this.currentSessionId === sessionId) {
            const entry = this.terminals?.[sessionId];
            if (entry?.el) entry.el.style.display = 'none';
            this.currentSessionId = null;
        }
        const vp = rec.viewport || { width: 1280, height: 800 };
        if (this._pageSessionsSupported() && this._pageNativeOpen?.has(sessionId)) {
            const hiddenBounds = {
                x: 0, y: 0, width: vp.width || 1280, height: vp.height || 800,
                visible: false, standalone: false, focus: false,
            };
            this._pageLastBounds?.set(sessionId, hiddenBounds);
            try {
                await this._pageInvoke('page_session_set_bounds', { pageId: sessionId, bounds: hiddenBounds });
            } catch (_) { /* ignore */ }
        }
        this._upsertLocalPageSession(rec);
        this._syncPageRowInSessions(rec);
        this.renderSessionList?.();
        this._renderSplitChrome?.();
        return { ok: true, session_id: sessionId, visible: false, attached: false, display_mode: 'background' };
    }

    _cancelPageAutoCloseTimer(sessionId) {
        const t = this._pageAutoCloseTimers?.get(sessionId);
        if (t) {
            clearTimeout(t);
            this._pageAutoCloseTimers.delete(sessionId);
        }
    }

    async deletePageSession(sessionId) {
        if (!sessionId) return;
        this._cancelPageAutoCloseTimer(sessionId);
        const timer = this._pageTimeoutTimers?.get(sessionId);
        if (timer) { clearTimeout(timer); this._pageTimeoutTimers.delete(sessionId); }
        await this._closeNativePageSession(sessionId);
        this._removeLocalPageSession(sessionId);
        if (this._splitViewForSession?.(sessionId)) {
            this._splitRemovePane(sessionId);
        } else if (this.currentSessionId === sessionId) {
            this.currentSessionId = null;
            this.term = null;
            this.fitAddon = null;
            const termEl = document.getElementById('terminal');
            const placeholder = document.getElementById('terminalPlaceholder');
            if (termEl) termEl.style.display = 'none';
            if (placeholder) placeholder.style.display = 'flex';
            this.setSessionLabel?.('');
        }
        const entry = this.terminals?.[sessionId];
        if (entry) {
            try { entry.pageView?.destroy?.(); } catch (_) {}
            try { entry.el?.remove?.(); } catch (_) {}
            delete this.terminals[sessionId];
        }
        this.sessions = (this.sessions || []).filter(s => s && s.id !== sessionId);
        this.renderSessionList?.();
        this._renderSplitChrome?.();
        this._schedulePageBoundsSync();
    }

    async _closeNativePageSession(sessionId) {
        this._pageNativeOpen?.delete(sessionId);
        this._pageStandaloneOpen?.delete(sessionId);
        this._pageLastBounds?.delete(sessionId);
        this.terminals?.[sessionId]?.pageView?.viewport?.classList?.remove('is-native-open');
        if (!this._pageSessionsSupported()) return;
        try {
            await this._pageInvoke('page_session_close', { pageId: sessionId });
        } catch (_) { /* already closed */ }
    }

    async _ensureNativePageOpen(sessionId, bounds) {
        const rec = this._getPageSessionRec(sessionId);
        if (!rec || !this._pageSessionsSupported()) return false;
        if (this._pageNativeOpen?.has(sessionId)) return true;
        if (this._pageOpeningPromises?.has(sessionId)) {
            return this._pageOpeningPromises.get(sessionId);
        }
        this._pageOpeningPromises ||= new Map();
        this._pageLastOpenError ||= new Map();
        const vp = rec.viewport || { width: 1280, height: 800 };
        const safeBounds = bounds || { x: 0, y: 0, width: vp.width || 1280, height: vp.height || 800, visible: false };
        const p = this._pageInvoke('page_session_open', {
            pageId: sessionId,
            url: rec.url,
            bounds: safeBounds,
            yolo: !!rec.yolo,
            rules: rec.rules || {},
            partition: rec.partition || 'default',
        }).then(() => {
            this._pageLastOpenError.delete(sessionId);
            this._pageNativeOpen.add(sessionId);
            this._pageLastBounds.set(sessionId, safeBounds);
            this.terminals?.[sessionId]?.pageView?.viewport?.classList?.add('is-native-open');
            rec.status = 'running';
            rec.recoverable = false;
            if (rec.page_state === 'hibernated' || rec.page_state === 'expired_after_restart') {
                rec.page_state = 'idle';
            }
            this._syncPageRowInSessions(rec);
            this.renderSessionList?.();
            const curSize = this._readSessionFontSize?.(sessionId);
            if (typeof curSize === 'number' && curSize !== 14) {
                void this._applyPageSessionFontSize?.(sessionId, curSize);
            }
            return true;
        }).catch((err) => {
            const errMsg = String((err && err.message) || err);
            this._pageLastOpenError.set(sessionId, errMsg);
            this._setPageFallbackError(sessionId, errMsg);
            return false;
        }).finally(() => {
            this._pageOpeningPromises.delete(sessionId);
        });
        this._pageOpeningPromises.set(sessionId, p);
        return p;
    }

    _setPageFallbackError(sessionId, message) {
        const vp = this.terminals?.[sessionId]?.pageView?.viewport;
        if (!vp) return;
        const msg = vp.querySelector('.page-session-fallback-msg');
        if (msg) msg.textContent = message;
    }

    _renamePageSession(sessionId, newName) {
        const rec = this._getPageSessionRec(sessionId);
        const trimmed = String(newName || '').trim();
        if (!rec || !trimmed || trimmed === rec.name) return false;
        rec.name = trimmed;
        rec.updated_at = new Date().toISOString();
        this._upsertLocalPageSession(rec);
        this._syncPageRowInSessions(rec);
        this._updatePageViewChrome(sessionId);
        this.renderSessionList?.();
        this._renderSplitChrome?.();
        return true;
    }

    _createPageTerminalEntry(sessionId) {
        const rec = this._pageSessionsById?.get(sessionId) || this.sessions?.find(s => s && s.id === sessionId);
        const terminalRoot = this._splitPane?.(sessionId)?.terminal || document.getElementById('terminal');
        const el = document.createElement('div');
        el.className = 'terminal-instance omt-page-session-host';
        el.dataset.pageSessionId = sessionId;

        const bar = document.createElement('div');
        bar.className = 'page-session-bar';

        const mkBtn = (label, title, cls, onClick) => {
            const b = document.createElement('button');
            b.type = 'button';
            b.className = 'page-bar-btn ' + (cls || '');
            b.textContent = label;
            b.title = title;
            b.setAttribute('aria-label', title);
            b.addEventListener('click', (ev) => {
                ev.stopPropagation();
                onClick(ev);
            });
            return b;
        };

        const placeFloatingPopover = (popover, anchor) => {
            if (!popover || !anchor) return;
            if (typeof window !== 'undefined' && window.__omtDropdowns?.placeMenu) {
                try {
                    window.__omtDropdowns.placeMenu(popover, anchor, { placement: 'below', alignEnd: false });
                    return;
                } catch (_) { /* fall through to manual placement */ }
            }
            const rect = anchor.getBoundingClientRect?.();
            if (!rect) return;
            const winW = (typeof window !== 'undefined' && window.innerWidth) || 1280;
            const winH = (typeof window !== 'undefined' && window.innerHeight) || 800;
            const popW = Math.min(340, Math.max(240, popover.offsetWidth || 320));
            const popH = popover.offsetHeight || 180;
            const left = Math.max(8, Math.min(rect.left, winW - popW - 8));
            const top = Math.max(8, Math.min(rect.bottom + 6, winH - popH - 8));
            popover.style.left = `${Math.round(left)}px`;
            popover.style.top = `${Math.round(top)}px`;
        };

        let closeActivePopover = null;
        const bindFloatingPopover = (triggerBtn, popover) => {
            const close = () => {
                if (popover.hidden) return;
                popover.hidden = true;
                triggerBtn.setAttribute('aria-expanded', 'false');
                triggerBtn.classList.remove('is-open');
                if (popover._cleanup) {
                    try { popover._cleanup(); } catch (_) {}
                    popover._cleanup = null;
                }
                if (closeActivePopover === close) closeActivePopover = null;
                this._schedulePageBoundsSync();
            };
            const open = () => {
                if (closeActivePopover && closeActivePopover !== close) closeActivePopover();
                if (!popover.isConnected && document.body) document.body.appendChild(popover);
                popover.hidden = false;
                triggerBtn.setAttribute('aria-expanded', 'true');
                triggerBtn.classList.add('is-open');
                placeFloatingPopover(popover, triggerBtn);
                const ac = typeof AbortController !== 'undefined' ? new AbortController() : null;
                const sig = ac ? { signal: ac.signal } : undefined;
                const onOutside = (ev) => {
                    if (popover.contains(ev.target) || triggerBtn.contains(ev.target)) return;
                    close();
                };
                const onKey = (ev) => {
                    if (ev.key === 'Escape') close();
                };
                const onResize = () => close();
                document.addEventListener('pointerdown', onOutside, sig ? { capture: true, signal: ac.signal } : true);
                document.addEventListener('keydown', onKey, sig);
                window.addEventListener('resize', onResize, sig);
                const unregEsc = this._registerPopupEscape?.(popover, close);
                popover._cleanup = () => {
                    if (ac) ac.abort();
                    else {
                        document.removeEventListener('pointerdown', onOutside, true);
                        document.removeEventListener('keydown', onKey);
                        window.removeEventListener('resize', onResize);
                    }
                    try { unregEsc?.(); } catch (_) {}
                };
                closeActivePopover = close;
                this._schedulePageBoundsSync();
            };
            triggerBtn.addEventListener('click', (ev) => {
                ev.stopPropagation();
                if (popover.hidden) open();
                else close();
            });
            return close;
        };

        // ---- Single compact browser bar (Page Session icon + nav + URL + actions) ----
        const navRow = document.createElement('div');
        navRow.className = 'page-bar-row page-bar-row-nav';

        const infoBtn = document.createElement('button');
        infoBtn.type = 'button';
        infoBtn.className = 'page-bar-btn page-info-btn';
        infoBtn.title = this._pageT('page_info_toggle');
        infoBtn.setAttribute('aria-label', infoBtn.title);
        infoBtn.setAttribute('aria-expanded', 'false');
        infoBtn.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(
            '<svg viewBox="0 0 16 16" width="16" height="16" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">'
            + '<circle cx="8" cy="8" r="6"/>'
            + '<path d="M2.4 8h11.2M8 2a9.5 9.5 0 0 1 0 12M8 2a9.5 9.5 0 0 0 0 12"/>'
            + '</svg>',
        );

        const backBtn = mkBtn('‹', this._pageT('page_nav_back'), 'page-nav-btn page-nav-back', () => {
            void this._pageNavigateHistory(sessionId, 'back');
        });
        const fwdBtn = mkBtn('›', this._pageT('page_nav_forward'), 'page-nav-btn page-nav-forward', () => {
            void this._pageNavigateHistory(sessionId, 'forward');
        });
        const reloadBtn = mkBtn('↻', this._pageT('page_nav_reload'), 'page-nav-btn page-nav-reload', () => {
            void this._pageReload(sessionId);
        });

        const urlForm = document.createElement('form');
        urlForm.className = 'page-url-form';
        const urlInput = document.createElement('input');
        urlInput.type = 'url';
        urlInput.className = 'page-url-input';
        urlInput.value = rec?.url || 'https://gemini.google.com/app';
        urlInput.spellcheck = false;
        urlInput.autocomplete = 'off';
        urlInput.setAttribute('aria-label', 'URL');
        urlForm.addEventListener('submit', (ev) => {
            ev.preventDefault();
            void this._pageNavigate(sessionId, urlInput.value);
        });
        urlForm.appendChild(urlInput);

        // Compact YOLO toggle shown ONLY when the page matches a supported scene
        // (e.g. Gemini / ChatGPT / Claude, or explicit approval rules / active YOLO).
        const inlineYoloBtn = document.createElement('button');
        inlineYoloBtn.type = 'button';
        inlineYoloBtn.className = 'page-yolo-btn page-bar-inline-yolo acp-perm-badge acp-yolo-badge' + (rec?.yolo ? ' is-active is-yolo' : ' is-off');
        inlineYoloBtn.title = this._pageT('page_yolo_tooltip');
        inlineYoloBtn.hidden = !this._pageSupportsYolo(rec);
        inlineYoloBtn.addEventListener('click', (ev) => {
            ev.stopPropagation();
            const cur = this._getPageSessionRec(sessionId);
            void this._pageSetYolo(sessionId, !(cur?.yolo));
        });

        // Font size control shown on the bar ONLY outside Split View (Split View's
        // pane header provides `pane.fontToggle` + `pane.font`).
        const initialFontSize = this._readSessionFontSize?.(sessionId) ?? 14;
        const fontBtn = document.createElement('button');
        fontBtn.type = 'button';
        fontBtn.className = 'page-bar-btn page-bar-font-btn';
        fontBtn.textContent = `${initialFontSize}px`;
        fontBtn.title = this._pageT('split_session_font');
        fontBtn.setAttribute('aria-label', fontBtn.title);
        fontBtn.setAttribute('aria-expanded', 'false');

        const fontPopover = document.createElement('div');
        fontPopover.className = 'page-font-popover';
        fontPopover.setAttribute('role', 'dialog');
        fontPopover.hidden = true;
        const fontActions = document.createElement('div');
        fontActions.className = 'session-font-actions';
        const mkFontStep = (label, adjust, title) => {
            const b = document.createElement('button');
            b.type = 'button';
            b.dataset.adjust = String(adjust);
            b.textContent = label;
            b.title = title;
            b.setAttribute('aria-label', title);
            b.addEventListener('click', (ev) => {
                ev.stopPropagation();
                this._changeSessionFont?.(sessionId, adjust);
            });
            return b;
        };
        const fontDecBtn = mkFontStep('−', -1, this._pageT('font_size_decrease'));
        const fontResetBtn = mkFontStep(`${initialFontSize}px`, 0, this._pageT('split_session_font'));
        const fontIncBtn = mkFontStep('+', 1, this._pageT('font_size_increase'));
        fontActions.append(fontDecBtn, fontResetBtn, fontIncBtn);
        fontPopover.appendChild(fontActions);
        const closeFontPopover = bindFloatingPopover(fontBtn, fontPopover);

        const copyUrlBtn = mkBtn('⧉', this._pageT('page_copy_url'), 'page-copy-url-btn', () => {
            const cur = this._getPageSessionRec(sessionId);
            const target = cur?.url || urlInput.value;
            this._copyPageText(target, 'page_copy_url_toast');
        });

        const popoutBtn = mkBtn('❐', this._pageT('page_popout_window'), 'page-popout-btn', () => {
            void this.showPageSession(sessionId, { forceStandalone: true, focus: true });
        });
        popoutBtn.hidden = !this._pageSessionsSupported()
            || this._isMobilePageShell()
            || this._pageStandaloneHostSessionId === sessionId;

        const extBtn = mkBtn('↗', this._pageT('page_open_external'), 'page-ext-btn', () => {
            const cur = this._getPageSessionRec(sessionId);
            const target = cur?.url || urlInput.value;
            if (typeof this.openExternalUrl === 'function') this.openExternalUrl(target);
            else window.open(target, '_blank', 'noopener,noreferrer');
        });

        navRow.append(infoBtn, backBtn, fwdBtn, reloadBtn, urlForm, inlineYoloBtn, fontBtn, copyUrlBtn, popoutBtn, extBtn);

        // ---- Floating Info Popup (matches ACP .acp-agent-info-card, zero height stolen from page) ----
        const infoPopover = document.createElement('div');
        infoPopover.className = 'page-info-popover';
        infoPopover.setAttribute('role', 'dialog');
        infoPopover.dataset.pageSessionId = sessionId;
        infoPopover.hidden = true;

        const popoverTitle = document.createElement('div');
        popoverTitle.className = 'page-info-popover-title';
        const nameEl = document.createElement('span');
        nameEl.className = 'page-bar-name';
        nameEl.textContent = rec?.name || 'Page Session';
        nameEl.title = this._pageT('page_rename_hint');
        const nameInput = document.createElement('input');
        nameInput.type = 'text';
        nameInput.className = 'page-bar-name-input';
        nameInput.hidden = true;
        nameInput.setAttribute('aria-label', this._pageT('page_name_label'));
        const finishRename = (commit) => {
            if (nameInput.hidden) return;
            const next = nameInput.value.trim();
            nameInput.hidden = true;
            nameEl.hidden = false;
            if (commit && next) this._renamePageSession(sessionId, next);
        };
        nameEl.addEventListener('dblclick', (ev) => {
            ev.stopPropagation();
            const cur = this._getPageSessionRec(sessionId);
            nameInput.value = cur?.name || nameEl.textContent || '';
            nameEl.hidden = true;
            nameInput.hidden = false;
            nameInput.focus();
            nameInput.select();
        });
        nameInput.addEventListener('keydown', (ev) => {
            if (ev.key === 'Enter') { ev.preventDefault(); finishRename(true); }
            else if (ev.key === 'Escape') { ev.preventDefault(); finishRename(false); }
        });
        nameInput.addEventListener('blur', () => finishRename(true));

        const statePill = document.createElement('span');
        statePill.className = 'page-state-pill';
        popoverTitle.append(nameEl, nameInput, statePill);

        const popoverRows = document.createElement('div');
        popoverRows.className = 'page-info-popover-rows';

        const mkInfoRow = (labelText, valueNode) => {
            const row = document.createElement('div');
            row.className = 'page-info-kv';
            const k = document.createElement('span');
            k.className = 'page-info-k';
            k.textContent = labelText;
            row.append(k, valueNode);
            return row;
        };

        const idCopyBtn = document.createElement('button');
        idCopyBtn.type = 'button';
        idCopyBtn.className = 'page-bar-id-btn';
        idCopyBtn.textContent = `${this._pageShortSessionId(sessionId)} ⧉`;
        idCopyBtn.title = `${this._pageT('page_copy_id')}: ${sessionId}`;
        idCopyBtn.setAttribute('aria-label', `${this._pageT('page_copy_id')}: ${sessionId}`);
        idCopyBtn.addEventListener('click', (ev) => {
            ev.stopPropagation();
            this._copyPageText(sessionId, 'page_copy_id_toast');
        });
        const partitionBadge = document.createElement('span');
        partitionBadge.className = 'page-bar-partition';
        const localValue = document.createElement('span');
        localValue.className = 'page-info-v';
        localValue.textContent = this._pageLocalBadgeTooltip?.() || this._pageT('page_local_label');

        popoverRows.append(
            mkInfoRow('ID', idCopyBtn),
            mkInfoRow(this._pageT('page_partition_label'), partitionBadge),
            mkInfoRow(this._pageT('page_local_label'), localValue),
        );

        const localHintBanner = document.createElement('div');
        localHintBanner.className = 'page-local-hint-banner';
        localHintBanner.textContent = this._pageT('page_local_sync_hint');

        infoPopover.append(popoverTitle, popoverRows, localHintBanner);
        const closeInfoPopover = bindFloatingPopover(infoBtn, infoPopover);
        bar.append(navRow);

        const viewport = document.createElement('div');
        viewport.className = 'page-session-viewport';
        const backdropImg = document.createElement('img');
        backdropImg.className = 'page-session-backdrop';
        backdropImg.alt = '';
        backdropImg.decoding = 'sync';
        backdropImg.hidden = true;
        viewport.appendChild(backdropImg);
        const fallback = document.createElement('div');
        fallback.className = 'page-session-fallback';
        const msg = document.createElement('div');
        msg.className = 'page-session-fallback-msg';
        msg.textContent = this._pageSessionsSupported()
            ? this._pageT('page_loading_webview')
            : this._pageT('page_desktop_shell_required');
        fallback.appendChild(msg);
        if (!this._pageSessionsSupported()) {
            const openBtn = document.createElement('button');
            openBtn.type = 'button';
            openBtn.className = 'modal-btn primary';
            openBtn.textContent = this._pageT('page_open_external');
            openBtn.addEventListener('click', () => {
                const cur = this._getPageSessionRec(sessionId);
                const target = cur?.url || urlInput.value;
                if (typeof this.openExternalUrl === 'function') this.openExternalUrl(target);
                else window.open(target, '_blank', 'noopener,noreferrer');
            });
            fallback.appendChild(openBtn);
        }
        viewport.appendChild(fallback);

        el.append(bar, viewport);
        if (terminalRoot) terminalRoot.appendChild(el);

        let ro = null;
        if (typeof ResizeObserver !== 'undefined') {
            ro = new ResizeObserver(() => this._schedulePageBoundsSync());
            ro.observe(viewport);
        }

        const pageView = {
            sessionId,
            el,
            bar,
            infoBtn,
            infoPopover,
            fontBtn,
            fontPopover,
            fontResetBtn,
            nameEl,
            nameInput,
            idCopyBtn,
            partitionBadge,
            localHintBanner,
            urlInput,
            inlineYoloBtn,
            copyUrlBtn,
            popoutBtn,
            statePill,
            viewport,
            backdropImg,
            closePopovers: () => {
                closeInfoPopover();
                closeFontPopover();
            },
            destroy: () => {
                closeInfoPopover();
                closeFontPopover();
                try { infoPopover.remove(); } catch (_) {}
                try { fontPopover.remove(); } catch (_) {}
                if (ro) { try { ro.disconnect(); } catch (_) {} ro = null; }
            },
        };

        const entry = {
            sessionId,
            el,
            isPage: true,
            pageView,
            ws: null,
            wsConfirmed: true,
            e2eReady: true,
            hasConnected: true,
            ended: false,
            term: {
                cols: 80,
                rows: 24,
                options: {},
                buffer: { active: { viewportY: 0, baseY: 0, length: 0 } },
                unicode: {},
                focus: () => {},
                blur: () => {},
                write: () => {},
                clear: () => {},
                reset: () => {},
                resize: () => {},
                scrollToBottom: () => {},
                dispose: () => pageView.destroy(),
            },
            fitAddon: {
                fit: () => this._schedulePageBoundsSync(),
                proposeDimensions: () => ({ cols: 80, rows: 24 }),
            },
            scrollState: { autoFollow: true, dispose: () => {} },
            dispose: () => {
                pageView.destroy();
                el.remove();
            },
        };
        this.terminals[sessionId] = entry;
        if (rec && rec.background) {
            rec.background = false;
            rec.display_mode = this._splitPane?.(sessionId) ? 'split_pane' : 'terminal_pane';
            this._pageStandaloneOpen?.delete(sessionId);
            this._upsertLocalPageSession(rec);
            this._syncPageRowInSessions(rec);
            this.renderSessionList?.();
        }
        this._updatePageViewChrome(sessionId);
        this._schedulePageBoundsSync();
        return entry;
    }

    _updatePageViewChrome(sessionId) {
        const rec = this._pageSessionsById?.get(sessionId);
        const pv = this.terminals?.[sessionId]?.pageView;
        if (!rec || !pv) return;
        if (pv.nameEl && pv.nameInput?.hidden !== false) pv.nameEl.textContent = rec.name || 'Page Session';
        if (pv.partitionBadge) {
            const part = String(rec.partition || 'default');
            pv.partitionBadge.textContent = part === 'default'
                ? this._pageT('page_partition_default')
                : part === 'ephemeral'
                    ? this._pageT('page_partition_ephemeral')
                    : this._pageT('page_partition_custom', { name: part });
        }
        if (document.activeElement !== pv.urlInput && pv.urlInput.value !== rec.url) {
            pv.urlInput.value = rec.url;
        }
        const count = Number(rec.auto_approved_count) || 0;
        if (pv.inlineYoloBtn) {
            const btn = pv.inlineYoloBtn;
            const supportsYolo = this._pageSupportsYolo(rec);
            btn.hidden = !supportsYolo;
            btn.classList.toggle('is-active', !!rec.yolo);
            btn.classList.toggle('is-yolo', !!rec.yolo);
            btn.classList.toggle('is-off', !rec.yolo);
            btn.setAttribute('aria-pressed', String(!!rec.yolo));
            btn.textContent = '';
            if (supportsYolo) {
                const yoloLabel = document.createElement('span');
                yoloLabel.className = 'page-yolo-label';
                yoloLabel.textContent = rec.yolo
                    ? 'YOLO'
                    : (typeof this.t === 'function' ? this.t('acp_perm_short_ask') : 'Ask');
                btn.appendChild(yoloLabel);
                if (rec.yolo && count > 0) {
                    const badge = document.createElement('span');
                    badge.className = 'page-yolo-count';
                    badge.textContent = String(count);
                    btn.appendChild(badge);
                }
            }
        }
        if (pv.fontBtn) {
            const curSize = this._readSessionFontSize?.(sessionId) ?? 14;
            pv.fontBtn.textContent = `${curSize}px`;
            if (pv.fontResetBtn) pv.fontResetBtn.textContent = `${curSize}px`;
        }

        const st = rec.page_state || 'idle';
        pv.statePill.hidden = false;
        if (st === 'awaiting_approval') {
            pv.statePill.className = 'page-state-pill is-approval';
            pv.statePill.textContent = this._pageT('page_state_approval');
        } else if (st === 'awaiting_user_input') {
            pv.statePill.className = 'page-state-pill is-approval';
            pv.statePill.textContent = rec.waiting_summary || this._pageT('page_state_approval');
        } else if (st === 'failed') {
            pv.statePill.className = 'page-state-pill is-error';
            pv.statePill.textContent = rec.failure_reason || rec.failure_code || 'failed';
        } else if (st === 'thinking') {
            pv.statePill.className = 'page-state-pill is-thinking';
            pv.statePill.textContent = rec.steps || this._pageT('page_state_thinking');
        } else if (st === 'login_required') {
            pv.statePill.className = 'page-state-pill is-login';
            pv.statePill.textContent = this._pageT('page_state_login');
        } else {
            pv.statePill.className = 'page-state-pill is-idle';
            pv.statePill.textContent = this._pageT('page_state_idle');
        }
    }

    _isPageViewportOccluded(viewport) {
        if (!viewport || !viewport.isConnected || document.hidden) return true;
        if (this._splitView && (this._splitView.cancelPaneDrag || this._splitView.cancelDividerDrag)) {
            return true;
        }
        // Explicit frame-0 occlusion checks for mobile drawers, views, and modal
        // overlays so native child WebViews hide immediately before CSS transitions
        // finish painting over the viewport.
        const body = document.body;
        if (body) {
            if (body.classList?.contains('mobile-sidebar-open')) return true;
            if (body.classList?.contains('agent-mode')) return true;
        }
        const blockingIds = ['settingsView', 'helpView', 'loginView', 'filesView'];
        for (const id of blockingIds) {
            const el = document.getElementById(id);
            if (!el || el.hidden) continue;
            const d = el.style?.display || window.getComputedStyle?.(el)?.display;
            if (d && d !== 'none') return true;
        }
        if (typeof document.querySelectorAll === 'function') {
            const overlays = document.querySelectorAll(
                '.modal-overlay, .omt-confirm-overlay, .page-create-overlay, .acp-attach-preview-overlay'
            );
            for (const ov of overlays) {
                if (!ov || ov.hidden) continue;
                const d = ov.style?.display || window.getComputedStyle?.(ov)?.display;
                if (d && d !== 'none') return true;
            }
        }
        const style = window.getComputedStyle?.(viewport);
        if (style && (style.display === 'none' || style.visibility === 'hidden')) return true;
        const rect = viewport.getBoundingClientRect();
        if (rect.width < 16 || rect.height < 16) return true;
        if (rect.right <= 0 || rect.bottom <= 0 || rect.left >= window.innerWidth || rect.top >= window.innerHeight) {
            return true;
        }
        // Any visible floating window, dialog, popover, or menu whose bounding box
        // overlaps this viewport must temporarily hide the native child WebView
        // (after capturing a live snapshot backdrop) so the HTML UI is never sliced
        // or covered by the child NSWindow.
        const overlapsViewport = (el) => {
            if (!el || el.nodeType !== 1 || el.hidden) return false;
            if (el === viewport || el.contains(viewport) || viewport.contains(el)) return false;
            if (el.matches?.('script, style, template, link, #toast, #toastContainer, .toast, [role="status"], .split-pane-resize')) {
                return false;
            }
            const ps = window.getComputedStyle?.(el);
            const d = el.style?.display || ps?.display;
            if (d === 'none' || ps?.visibility === 'hidden' || ps?.pointerEvents === 'none') return false;
            const pr = el.getBoundingClientRect?.();
            if (!pr || pr.width < 2 || pr.height < 2) return false;
            return pr.right > rect.left && pr.left < rect.right && pr.bottom > rect.top && pr.top < rect.bottom;
        };
        if (document.body && document.body.children) {
            for (const child of document.body.children) {
                const cs = window.getComputedStyle?.(child);
                const pos = child.style?.position || cs?.position;
                if (pos !== 'fixed' && pos !== 'absolute') continue;
                if (overlapsViewport(child)) return true;
            }
        }
        if (typeof document.querySelectorAll === 'function') {
            const popups = document.querySelectorAll(
                '.page-create-window, .split-sessions-window, .split-inputbox-window, '
                + '.split-control-popup, .split-minimized-menu, .page-info-popover:not([hidden]), .page-font-popover:not([hidden]), '
                + '#contextMenu, #groupContextMenu, #moveGroupMenu, #groupMoveMenu, '
                + '#deviceContextMenu, #deviceGroupContextMenu, #deviceMoveGroupMenu, #deviceGroupMoveMenu, '
                + '#menuDropdown, #navDropdown, #sessionColorMenu, #ctxAgentSubmenu, '
                + '.ctx-submenu, .omt-dd-menu, .acp-mode-menu:not([hidden]), .acp-attach-menu:not([hidden]), .acp-model-ctx-popover:not([hidden]), '
                + '[role="dialog"]:not([hidden]), [role="alertdialog"]:not([hidden]), [role="menu"]:not([hidden])'
            );
            for (const pop of popups) {
                if (overlapsViewport(pop)) return true;
            }
        }
        if (typeof document.elementFromPoint !== 'function') return false;
        const padX = Math.min(18, rect.width * 0.2);
        const padY = Math.min(18, rect.height * 0.2);
        const pts = [
            [rect.left + rect.width / 2, rect.top + rect.height / 2],
            [rect.left + padX, rect.top + padY],
            [rect.right - padX, rect.top + padY],
            [rect.left + padX, rect.bottom - padY],
            [rect.right - padX, rect.bottom - padY],
        ];
        for (const [x, y] of pts) {
            if (x < 0 || y < 0 || x >= window.innerWidth || y >= window.innerHeight) continue;
            const top = document.elementFromPoint(x, y);
            if (!top) continue;
            // Ignore the pane's own corner resize grip so non-expanded Split View
            // panes never falsely consider their viewport occluded.
            if (top.closest?.('.split-pane-resize')) continue;
            if (top !== viewport && !viewport.contains(top)) {
                return true;
            }
        }
        return false;
    }

    _schedulePageBoundsSync({ force = false } = {}) {
        if (force) this._pageBoundsScheduledForce = true;
        if (this._pageBoundsRaf) return;
        const raf = typeof requestAnimationFrame === 'function'
            ? requestAnimationFrame
            : (fn) => setTimeout(fn, 16);
        this._pageBoundsRaf = raf(() => {
            this._pageBoundsRaf = 0;
            const doForce = Boolean(this._pageBoundsScheduledForce);
            this._pageBoundsScheduledForce = false;
            void this._syncPageSessionsBounds({ force: doForce });
        });
    }

    async _capturePageBackdrop(sessionId, entry) {
        const img = entry?.pageView?.backdropImg;
        if (!img || !this._pageSessionsSupported() || !this._pageNativeOpen?.has(sessionId)) return false;
        try {
            const capture = this._pageInvoke('page_session_capture_backdrop', { pageId: sessionId });
            const timeout = new Promise((resolve) => setTimeout(() => resolve(null), 350));
            const dataUrl = await Promise.race([capture, timeout]);
            if (typeof dataUrl === 'string' && dataUrl.startsWith('data:image/')) {
                img.src = dataUrl;
                img.hidden = false;
                if (typeof img.decode === 'function') {
                    await Promise.race([
                        img.decode().catch(() => {}),
                        new Promise((resolve) => setTimeout(resolve, 80)),
                    ]);
                }
                if (typeof requestAnimationFrame === 'function') {
                    await new Promise((resolve) => requestAnimationFrame(() => resolve()));
                }
                return true;
            }
        } catch (_) { /* older shell or unsupported platform */ }
        return false;
    }

    async _syncPageSessionsBounds({ focusSessionId = null, force = false } = {}) {
        if (!this._pageSessionsSupported()) return;
        // Single-flight serialization: prevent overlapping async IPC calls from
        // landing out of order on macOS (e.g. an older 450x309 set_bounds arriving
        // after a newer 450x504 set_bounds while `_pageLastBounds` already cached
        // 450x504, freezing the native child at stale bounds forever).
        if (this._pageBoundsSyncInFlight) {
            this._pageBoundsSyncPending = true;
            if (focusSessionId) this._pageBoundsSyncPendingFocus = focusSessionId;
            if (force) this._pageBoundsSyncPendingForce = true;
            return await this._pageBoundsSyncInFlight;
        }
        const runPass = async (initialFocus, initialForce) => {
            let nextFocus = initialFocus;
            let nextForce = initialForce;
            for (let pass = 0; pass < 8; pass++) {
                this._pageBoundsSyncPending = false;
                this._pageBoundsSyncPendingFocus = null;
                this._pageBoundsSyncPendingForce = false;
                await this._runPageBoundsSyncPass({ focusSessionId: nextFocus, force: nextForce });
                if (!this._pageBoundsSyncPending) break;
                nextFocus = this._pageBoundsSyncPendingFocus;
                nextForce = Boolean(this._pageBoundsSyncPendingForce);
            }
        };
        const p = runPass(focusSessionId, force).finally(() => {
            if (this._pageBoundsSyncInFlight === p) {
                this._pageBoundsSyncInFlight = null;
            }
        });
        this._pageBoundsSyncInFlight = p;
        return await p;
    }

    async _runPageBoundsSyncPass({ focusSessionId = null, force = false } = {}) {
        this._pageBoundsSyncSeq = (this._pageBoundsSyncSeq || 0) + 1;
        const pageIds = new Set([
            ...Array.from(this._pageNativeOpen || []),
            ...Object.keys(this.terminals || {}).filter(sid => this.terminals[sid]?.isPage),
        ]);
        for (const sid of pageIds) {
            if (this._pageStandaloneOpen?.has(sid)) continue;
            if (this._pageRebuildingPromises?.has(sid)) continue;
            const entry = this.terminals?.[sid];
            const vp = entry?.pageView?.viewport;
            let bounds = { x: 0, y: 0, width: 1, height: 1, visible: false, standalone: false, focus: false };
            if (vp && entry.el?.style?.display !== 'none' && !this._isPageViewportOccluded(vp)) {
                const rect = vp.getBoundingClientRect();
                bounds = {
                    x: Math.round(rect.left),
                    y: Math.round(rect.top),
                    width: Math.round(rect.width),
                    height: Math.round(rect.height),
                    visible: true,
                    standalone: false,
                    focus: focusSessionId === sid,
                };
            }
            if (!this._pageNativeOpen?.has(sid)) {
                if (bounds.visible) {
                    this._broadcastPageOwnershipClaim(sid);
                    await this._ensureNativePageOpen(sid, bounds);
                }
                continue;
            }
            const prev = this._pageLastBounds?.get(sid);
            if (!force
                && prev
                && prev.visible === bounds.visible
                && !bounds.focus
                && (!bounds.visible || (
                    Math.abs(prev.x - bounds.x) <= 1
                    && Math.abs(prev.y - bounds.y) <= 1
                    && Math.abs(prev.width - bounds.width) <= 1
                    && Math.abs(prev.height - bounds.height) <= 1
                ))) {
                // Even on a dedupe cache hit, never leave a stale frozen backdrop
                // visible over an unoccluded live viewport.
                if (bounds.visible && entry?.pageView?.backdropImg && !entry.pageView.backdropImg.hidden) {
                    entry.pageView.backdropImg.hidden = true;
                }
                continue;
            }
            // Transitioning from live visible -> hidden because of an overlapping popup/menu:
            // capture & paint a pixel-accurate backdrop snapshot FIRST so the webpage stays
            // visibly in place behind the popup instead of disappearing into a blank panel.
            if (prev?.visible && !bounds.visible && vp && entry?.el?.style?.display !== 'none') {
                await this._capturePageBackdrop(sid, entry);
                if (!this._isPageViewportOccluded(vp)) {
                    if (entry?.pageView?.backdropImg) entry.pageView.backdropImg.hidden = true;
                    this._pageBoundsSyncPending = true;
                    continue;
                }
            }
            try {
                await this._pageInvoke('page_session_set_bounds', { pageId: sid, bounds });
                // Only commit `_pageLastBounds` AFTER native `apply_bounds` succeeds
                // so a transient failure is always retried on the next sync tick.
                this._pageLastBounds.set(sid, bounds);
            } catch (err) {
                this._pageLastBounds.delete(sid);
                const msg = String((err && err.message) || err || '');
                if (/not open in this window|webview window not found/i.test(msg)) {
                    this._pageNativeOpen?.delete(sid);
                }
            }
            if (bounds.visible && entry?.pageView?.backdropImg) {
                entry.pageView.backdropImg.hidden = true;
            }
        }
    }

    async _pageNavigate(sessionId, url) {
        const rec = this._pageSessionsById?.get(sessionId);
        if (!rec) return;
        const raw = String(url || '').trim();
        if (!raw) return;
        const normalized = (raw.includes('://') || raw === 'about:blank') ? raw : `https://${raw}`;
        rec.url = normalized;
        rec.preset = this._detectPageSceneFromUrl(normalized);
        rec.updated_at = new Date().toISOString();
        this._saveLocalPageSessions();
        this._syncPageRowInSessions(rec);
        this._updatePageViewChrome(sessionId);
        if (this._pageSessionsSupported()) {
            await this._ensureNativePageOpen(sessionId);
            await this._pageInvoke('page_session_navigate', { pageId: sessionId, url: normalized });
        }
        return normalized;
    }

    _isPageActionTimeoutError(err) {
        const msg = String((err && err.message) || err || '');
        return /timed out/i.test(msg);
    }

    _hidePageBackdropIfUnoccluded(sessionId, entry) {
        const img = entry?.pageView?.backdropImg;
        if (!img) return;
        const vp = entry?.pageView?.viewport;
        if (!vp || !this._isPageViewportOccluded(vp)) {
            img.hidden = true;
        }
    }

    async _probePageBridge(sessionId, timeoutMs = 2000) {
        if (!this._pageSessionsSupported() || !this._pageNativeOpen?.has(sessionId)) return false;
        try {
            const res = await this._pageInvoke('page_session_action', {
                pageId: sessionId,
                action: 'eval',
                payload: { code: 'return { alive: true, ready_state: document.readyState };' },
                timeoutMs,
            });
            return !!(res && res.ok === true);
        } catch (_) {
            return false;
        }
    }

    async _pageRebuild(sessionId, { url = null, reason = '' } = {}) {
        if (!this._pageSessionsSupported()) return null;
        const rec = this._getPageSessionRec(sessionId);
        if (!rec) throw new Error(`Unknown page session: ${sessionId}`);
        if (!this._pageNativeOpen?.has(sessionId)) {
            const opened = await this._ensureNativePageOpen(sessionId);
            return opened ? { ok: true, rebuilt: false } : null;
        }
        this._pageRebuildingPromises ||= new Map();
        if (this._pageRebuildingPromises.has(sessionId)) {
            return this._pageRebuildingPromises.get(sessionId);
        }

        const run = (async () => {
            const entry = this.terminals?.[sessionId];
            const vp = entry?.pageView?.viewport;
            const shouldHoldBackdrop = !!(
                entry?.pageView?.backdropImg
                && !this._pageStandaloneOpen?.has(sessionId)
                && vp
                && entry.el?.style?.display !== 'none'
            );
            if (shouldHoldBackdrop) {
                await this._capturePageBackdrop(sessionId, entry);
            }
            try {
                const invokeArgs = { pageId: sessionId };
                if (url) invokeArgs.url = String(url);
                const summary = await this._pageInvoke('page_session_rebuild', invokeArgs);
                // Confirm the recreated bridge responds before dropping the backdrop.
                const deadline = Date.now() + 2500;
                while (Date.now() < deadline) {
                    if (await this._probePageBridge(sessionId, 800)) break;
                    await new Promise((r) => setTimeout(r, 120));
                }
                const curSize = this._readSessionFontSize?.(sessionId);
                if (typeof curSize === 'number' && curSize !== 14) {
                    void this._applyPageSessionFontSize?.(sessionId, curSize);
                }
                try {
                    console.info('[omt-page-rebuild]', JSON.stringify({
                        page_id: sessionId,
                        reason: reason || 'manual',
                        url: summary?.url || rec.url,
                    }));
                } catch (_) {}
                return { ok: true, rebuilt: true, summary };
            } finally {
                if (shouldHoldBackdrop) {
                    this._hidePageBackdropIfUnoccluded(sessionId, entry);
                }
            }
        })().finally(() => {
            if (this._pageRebuildingPromises?.get(sessionId) === run) {
                this._pageRebuildingPromises.delete(sessionId);
            }
            this._schedulePageBoundsSync?.();
        });

        this._pageRebuildingPromises.set(sessionId, run);
        return run;
    }

    async _pageReload(sessionId, { forceRebuild = false } = {}) {
        if (!this._pageSessionsSupported()) return;
        await this._ensureNativePageOpen(sessionId);
        if (forceRebuild) {
            return await this._pageRebuild(sessionId, { reason: 'reload_force' });
        }
        // Hold the last frame via backdrop because `page_session_reload` may
        // escalate to an in-place webview rebuild if the bridge is unresponsive.
        const entry = this.terminals?.[sessionId];
        const vp = entry?.pageView?.viewport;
        const shouldHoldBackdrop = !!(
            entry?.pageView?.backdropImg
            && !this._pageStandaloneOpen?.has(sessionId)
            && vp
            && entry.el?.style?.display !== 'none'
        );
        this._pageRebuildingPromises ||= new Map();
        const run = (async () => {
            if (shouldHoldBackdrop) {
                await this._capturePageBackdrop(sessionId, entry);
            }
            try {
                const res = await this._pageInvoke('page_session_reload', { pageId: sessionId });
                if (res && res.rebuilt) {
                    const curSize = this._readSessionFontSize?.(sessionId);
                    if (typeof curSize === 'number' && curSize !== 14) {
                        void this._applyPageSessionFontSize?.(sessionId, curSize);
                    }
                }
                return res;
            } finally {
                if (shouldHoldBackdrop) {
                    this._hidePageBackdropIfUnoccluded(sessionId, entry);
                }
            }
        })().finally(() => {
            if (this._pageRebuildingPromises?.get(sessionId) === run) {
                this._pageRebuildingPromises.delete(sessionId);
            }
            this._schedulePageBoundsSync?.();
        });
        this._pageRebuildingPromises.set(sessionId, run);
        return await run;
    }

    async _pageNavigateHistory(sessionId, direction) {
        if (!this._pageSessionsSupported()) return;
        await this._ensureNativePageOpen(sessionId);
        await this._pageInvoke('page_session_history', { pageId: sessionId, direction });
    }

    async _applyPageSessionFontSize(sessionId, size) {
        const clamped = Math.max(10, Math.min(24, Math.round(Number(size) || 14)));
        const pv = this.terminals?.[sessionId]?.pageView;
        if (pv?.fontBtn) pv.fontBtn.textContent = `${clamped}px`;
        if (pv?.fontResetBtn) pv.fontResetBtn.textContent = `${clamped}px`;
        const zoom = Math.max(0.7, Math.min(1.8, Number((clamped / 14).toFixed(3))));
        if (!this._pageSessionsSupported() || !this._pageNativeOpen?.has(sessionId)) return zoom;
        try {
            await this._pageInvoke('page_session_set_zoom', { pageId: sessionId, zoom });
        } catch (_) {
            // Older omtn builds without `page_session_set_zoom` (or mobile): fall back to CSS zoom.
            try {
                const zoomExpr = zoom === 1 ? "''" : JSON.stringify(String(zoom));
                await this._pageRunAction(sessionId, 'eval', {
                    code: `document.documentElement.style.zoom = ${zoomExpr}; return document.documentElement.style.zoom || '1';`,
                }, 4000);
            } catch (_) { /* ignore transient navigation */ }
        }
        return zoom;
    }

    async _pageSetYolo(sessionId, enabled) {
        const rec = this._getPageSessionRec(sessionId);
        if (!rec) throw new Error(`Unknown page session: ${sessionId}`);
        rec.yolo = !!enabled;
        rec.updated_at = new Date().toISOString();
        this._upsertLocalPageSession(rec);
        this._syncPageRowInSessions(rec);
        this._updatePageViewChrome(sessionId);
        this.renderSessionList?.();
        this._renderSplitChrome?.();
        if (this._pageSessionsSupported() && this._pageNativeOpen?.has(sessionId)) {
            await this._pageInvoke('page_session_set_yolo', { pageId: sessionId, enabled: rec.yolo });
        }
        return rec.yolo;
    }

    async _pageSetRules(sessionId, rules) {
        const rec = this._pageSessionsById?.get(sessionId);
        if (!rec) throw new Error(`Unknown page session: ${sessionId}`);
        rec.rules = (rules && typeof rules === 'object') ? rules : {};
        rec.updated_at = new Date().toISOString();
        this._saveLocalPageSessions();
        this._syncPageRowInSessions(rec);
        if (this._pageSessionsSupported() && this._pageNativeOpen?.has(sessionId)) {
            await this._pageInvoke('page_session_set_rules', { pageId: sessionId, rules: rec.rules });
        }
        return rec.rules;
    }

    async _pageRunAction(sessionId, action, payload = {}, timeoutMs = 15000, _opts = {}) {
        const rec = this._getPageSessionRec(sessionId);
        if (!rec) throw new Error(`Unknown page session: ${sessionId}`);
        if (!this._pageSessionsSupported()) {
            throw new Error('Embedded Page Session actions require the desktop native shell (omtn-desktop)');
        }
        if (!this._pageNativeOpen?.has(sessionId)) {
            const opened = await this._ensureNativePageOpen(sessionId);
            if (!opened) {
                const detail = this._pageLastOpenError?.get(sessionId);
                throw new Error(`Failed to open native page session "${sessionId}"${detail ? `: ${detail}` : ''}`);
            }
            // Allow newly opened webview a moment to boot its bridge.
            await new Promise(r => setTimeout(r, 400));
        }
        try {
            return await this._pageInvoke('page_session_action', {
                pageId: sessionId,
                action,
                payload: payload || {},
                timeoutMs,
            });
        } catch (err) {
            const canAutoRecover = !_opts._retried
                && this._isPageActionTimeoutError(err)
                && this._pageNativeOpen?.has(sessionId);
            if (!canAutoRecover) throw err;

            // Probe bridge liveness before rebuilding: a healthy bridge means the
            // action was legitimately slow (e.g. wait_for or mid-approval UI).
            const alive = await this._probePageBridge(sessionId, 2000);
            if (alive) throw err;

            try {
                await this._pageRebuild(sessionId, { reason: `action_timeout:${action}` });
            } catch (_) {
                throw err;
            }
            return await this._pageRunAction(sessionId, action, payload, timeoutMs, { _retried: true });
        }
    }

    async _pageInjectScript(sessionId, { code, name = '', world = 'isolated', persist = false, origin = '' } = {}) {
        const rec = this._getPageSessionRec(sessionId);
        if (!rec) throw new Error(`Unknown page session: ${sessionId}`);
        if (!this._pageSessionsSupported()) {
            throw new Error('Embedded Page Session script injection requires desktop native shell (omtn-desktop)');
        }
        if (!this._pageNativeOpen?.has(sessionId)) {
            const opened = await this._ensureNativePageOpen(sessionId);
            if (!opened) {
                const detail = this._pageLastOpenError?.get(sessionId);
                throw new Error(`Failed to open native page session "${sessionId}"${detail ? `: ${detail}` : ''}`);
            }
            await new Promise(r => setTimeout(r, 400));
        }
        const res = await this._pageInvoke('page_session_inject_script', {
            pageId: sessionId,
            code: String(code || ''),
            name: name || null,
            world: world || 'isolated',
            persist: !!persist,
            origin: origin || null,
        });
        try {
            console.info('[omt-page-script-audit]', JSON.stringify({
                action: 'inject',
                page_id: sessionId,
                injection: res && res.injection,
                ok: res && res.ok,
            }));
        } catch (_) {}
        return res;
    }

    async _pageEjectScript(sessionId, injectionId) {
        const rec = this._getPageSessionRec(sessionId);
        if (!rec) throw new Error(`Unknown page session: ${sessionId}`);
        if (!this._pageSessionsSupported()) {
            throw new Error('Embedded Page Session script ejection requires desktop native shell (omtn-desktop)');
        }
        const res = await this._pageInvoke('page_session_eject_script', {
            pageId: sessionId,
            injectionId: String(injectionId || ''),
        });
        try {
            console.info('[omt-page-script-audit]', JSON.stringify({
                action: 'eject',
                page_id: sessionId,
                ejected: res && res.ejected,
            }));
        } catch (_) {}
        return res;
    }

    async _pageListScripts(sessionId) {
        const rec = this._getPageSessionRec(sessionId);
        if (!rec) throw new Error(`Unknown page session: ${sessionId}`);
        if (!this._pageSessionsSupported()) {
            throw new Error('Embedded Page Session script listing requires desktop native shell (omtn-desktop)');
        }
        if (!this._pageNativeOpen?.has(sessionId)) {
            const opened = await this._ensureNativePageOpen(sessionId);
            if (!opened) {
                const detail = this._pageLastOpenError?.get(sessionId);
                throw new Error(`Failed to open native page session "${sessionId}"${detail ? `: ${detail}` : ''}`);
            }
            await new Promise(r => setTimeout(r, 400));
        }
        return this._pageInvoke('page_session_list_scripts', { pageId: sessionId });
    }

    async _pageListDownloads(sessionId) {
        const rec = this._getPageSessionRec(sessionId);
        if (!rec) throw new Error(`Unknown page session: ${sessionId}`);
        if (!this._pageSessionsSupported()) {
            throw new Error('Embedded Page Session downloads require desktop native shell (omtn-desktop)');
        }
        if (!this._pageNativeOpen?.has(sessionId)) return [];
        return this._pageInvoke('page_session_downloads', { pageId: sessionId });
    }

    async _pageReadDownload(sessionId, downloadId, maxBytes = 2 * 1024 * 1024) {
        const rec = this._getPageSessionRec(sessionId);
        if (!rec) throw new Error(`Unknown page session: ${sessionId}`);
        if (!this._pageSessionsSupported()) {
            throw new Error('Embedded Page Session downloads require desktop native shell (omtn-desktop)');
        }
        return this._pageInvoke('page_session_read_download', {
            pageId: sessionId,
            downloadId: String(downloadId || ''),
            maxBytes,
        });
    }

    async _pageUploadFile(sessionId, {
        rootId = null,
        relPath = null,
        downloadId = null,
        selector = '',
        filename = '',
        mimeType = '',
        timeoutMs = 15000,
    } = {}) {
        const rec = this._getPageSessionRec(sessionId);
        if (!rec) throw new Error(`Unknown page session: ${sessionId}`);
        if (!this._pageSessionsSupported()) {
            throw new Error('Embedded Page Session file upload requires desktop native shell (omtn-desktop)');
        }
        if (!this._pageNativeOpen?.has(sessionId)) {
            const opened = await this._ensureNativePageOpen(sessionId);
            if (!opened) {
                const detail = this._pageLastOpenError?.get(sessionId);
                throw new Error(`Failed to open native page session "${sessionId}"${detail ? `: ${detail}` : ''}`);
            }
            await new Promise(r => setTimeout(r, 400));
        }
        return this._pageInvoke('page_session_upload_file', {
            pageId: sessionId,
            rootId: rootId || null,
            relPath: relPath || null,
            downloadId: downloadId || null,
            selector: selector || null,
            filename: filename || null,
            mimeType: mimeType || null,
            timeoutMs,
        });
    }

    _waitForPageEvent(sessionId, wantedKinds, timeoutMs = 120000, signal = null) {
        const wanted = new Set(Array.isArray(wantedKinds) ? wantedKinds : [wantedKinds]);
        return new Promise((resolve, reject) => {
            const timer = setTimeout(() => {
                cleanup();
                resolve({ timed_out: true, kind: 'timeout' });
            }, Math.max(1000, Math.min(Number(timeoutMs) || 120000, 600000)));

            const onAbort = () => {
                cleanup();
                const err = new Error('Aborted');
                err.name = 'AbortError';
                reject(err);
            };
            const cb = (pid, kind, payload) => {
                if (pid !== sessionId || !wanted.has(kind)) return;
                cleanup();
                resolve({ timed_out: false, kind, payload });
            };
            const cleanup = () => {
                clearTimeout(timer);
                this._pageEventCallbacks?.delete(cb);
                if (signal) signal.removeEventListener('abort', onAbort);
            };
            this._pageEventCallbacks ||= new Set();
            this._pageEventCallbacks.add(cb);
            if (signal) {
                if (signal.aborted) { onAbort(); return; }
                signal.addEventListener('abort', onAbort, { once: true });
            }
        });
    }

    _closePageCreateDialog() {
        const active = this._pageCreateDialog;
        if (!active) return;
        this._pageCreateDialog = null;
        try { active.cleanup?.(); } catch (_) { /* ignore */ }
        try { active.root?.remove(); } catch (_) { /* ignore */ }
        this._schedulePageBoundsSync();
    }

    async openNewPageSessionDialog() {
        if (this._pageCreateDialog?.root?.isConnected) {
            this._pageCreateDialog.urlInput?.focus({ preventScroll: true });
            return;
        }
        const presets = this._pageSessionPresets();
        const view = this._splitView || null;
        const floating = Boolean(view);

        const header = document.createElement('header');
        header.className = 'page-create-header';
        const h3 = document.createElement('h3');
        h3.id = 'pageCreateTitle';
        h3.textContent = this._pageT('page_new_title');
        const closeBtn = document.createElement('button');
        closeBtn.type = 'button';
        closeBtn.className = 'split-inputbox-close page-create-close';
        closeBtn.textContent = '×';
        closeBtn.title = this._pageT('close');
        closeBtn.setAttribute('aria-label', closeBtn.title);
        header.append(h3, closeBtn);

        const body = document.createElement('div');
        body.className = 'page-create-body';

        const hint = document.createElement('p');
        hint.className = 'page-create-hint';
        hint.textContent = this._pageSessionsSupported()
            ? this._pageT('page_new_hint')
            : this._pageT('page_desktop_shell_required');
        body.appendChild(hint);

        const presetRow = document.createElement('div');
        presetRow.className = 'page-preset-row';
        let selectedPreset = 'gemini';

        const urlInput = document.createElement('input');
        urlInput.type = 'url';
        urlInput.value = presets[0].url;
        urlInput.placeholder = 'https://gemini.google.com/app';

        const nameInput = document.createElement('input');
        nameInput.type = 'text';
        nameInput.value = presets[0].name;
        nameInput.placeholder = this._pageT('page_name_placeholder');

        const presetBtns = [];
        for (const p of presets) {
            const b = document.createElement('button');
            b.type = 'button';
            b.className = 'page-preset-btn' + (p.id === selectedPreset ? ' is-active' : '');
            b.textContent = p.name;
            b.addEventListener('click', () => {
                selectedPreset = p.id;
                urlInput.value = p.url;
                nameInput.value = p.name;
                for (const other of presetBtns) other.classList.toggle('is-active', other === b);
            });
            presetBtns.push(b);
            presetRow.appendChild(b);
        }
        body.appendChild(presetRow);

        const urlLabel = document.createElement('label');
        urlLabel.className = 'modal-field page-field-label';
        urlLabel.textContent = 'URL';
        urlLabel.appendChild(urlInput);
        body.appendChild(urlLabel);

        const nameLabel = document.createElement('label');
        nameLabel.className = 'modal-field page-field-label';
        nameLabel.textContent = this._pageT('page_name_label');
        nameLabel.appendChild(nameInput);
        body.appendChild(nameLabel);

        const groupInput = document.createElement('input');
        groupInput.type = 'text';
        groupInput.placeholder = this._pageT('page_group_placeholder');
        const existingGroups = this._getPageGroupNames();
        if (existingGroups.length > 0) {
            const listId = 'omtPageGroupDatalist_' + Date.now().toString(36);
            const datalist = document.createElement('datalist');
            datalist.id = listId;
            for (const g of existingGroups) {
                const opt = document.createElement('option');
                opt.value = g;
                datalist.appendChild(opt);
            }
            groupInput.setAttribute('list', listId);
            body.appendChild(datalist);
        }
        const groupLabel = document.createElement('label');
        groupLabel.className = 'modal-field page-field-label';
        groupLabel.textContent = this._pageT('page_group_label');
        groupLabel.appendChild(groupInput);
        body.appendChild(groupLabel);

        const yoloRow = document.createElement('label');
        yoloRow.className = 'page-yolo-checkbox';
        const yoloInput = document.createElement('input');
        yoloInput.type = 'checkbox';
        yoloInput.checked = false;
        const yoloText = document.createElement('span');
        yoloText.textContent = this._pageT('page_yolo_enable_label');
        yoloRow.append(yoloInput, yoloText);
        body.appendChild(yoloRow);
        const syncCreateYoloVisibility = () => {
            const supported = this._pageSupportsYolo(urlInput.value);
            yoloRow.hidden = !supported;
            if (!supported) yoloInput.checked = false;
        };
        urlInput.addEventListener('input', syncCreateYoloVisibility);
        for (const b of presetBtns) {
            b.addEventListener('click', syncCreateYoloVisibility);
        }
        syncCreateYoloVisibility();

        const actions = document.createElement('div');
        actions.className = 'modal-actions';
        const cancelBtn = document.createElement('button');
        cancelBtn.type = 'button';
        cancelBtn.className = 'modal-btn';
        cancelBtn.textContent = this._pageT('cancel');
        const okBtn = document.createElement('button');
        okBtn.type = 'button';
        okBtn.className = 'modal-btn primary';
        okBtn.textContent = this._pageT('create');
        actions.append(cancelBtn, okBtn);
        body.appendChild(actions);

        const events = typeof AbortController === 'function' ? new AbortController() : null;
        const signalOpt = events ? { signal: events.signal } : undefined;
        let root;
        let container;

        if (floating) {
            const win = document.createElement('section');
            win.className = 'page-create-window';
            win.setAttribute('role', 'dialog');
            win.setAttribute('aria-labelledby', h3.id);
            win.append(header, body);
            root = win;
            container = win;
            document.body.appendChild(win);

            const viewport = window.visualViewport;
            const place = (x, y) => {
                const left = viewport?.offsetLeft || 0;
                const top = viewport?.offsetTop || 0;
                const width = viewport?.width || window.innerWidth || 1024;
                const height = viewport?.height || window.innerHeight || 768;
                win.style.maxWidth = Math.max(0, width - 24) + 'px';
                win.style.maxHeight = Math.max(0, height - 24) + 'px';
                const rect = win.getBoundingClientRect();
                const w = rect.width || Math.min(440, Math.max(280, width - 24));
                const h = rect.height || 340;
                const clamp = (pos, origin, avail, size) =>
                    Math.max(origin + 12, Math.min(pos, origin + avail - size - 12));
                win.style.left = clamp(x ?? left + (width - w) / 2, left, width, w) + 'px';
                win.style.top = clamp(y ?? top + (height - h) / 2, top, height, h) + 'px';
            };
            const reposition = () => place(view.pageCreatePosition?.x, view.pageCreatePosition?.y);
            reposition();
            if (typeof this._dragFloatingPanel === 'function') {
                this._dragFloatingPanel(header, win, ({ x, y }) => {
                    const bounds = win.parentElement?.getBoundingClientRect?.() || { left: 0, top: 0 };
                    view.pageCreatePosition = { x: x + bounds.left, y: y + bounds.top };
                    place(view.pageCreatePosition.x, view.pageCreatePosition.y);
                    this._schedulePageBoundsSync();
                }, () => {
                    const { left: x, top: y } = win.getBoundingClientRect();
                    view.pageCreatePosition = { x, y };
                    this._schedulePageBoundsSync();
                });
            }
            window.addEventListener('resize', reposition, signalOpt);
            viewport?.addEventListener('resize', reposition, signalOpt);
            viewport?.addEventListener('scroll', reposition, signalOpt);
        } else {
            const overlay = document.createElement('div');
            overlay.className = 'modal-overlay show page-create-modal';
            overlay.setAttribute('role', 'dialog');
            overlay.setAttribute('aria-modal', 'true');
            overlay.setAttribute('aria-labelledby', h3.id);

            const card = document.createElement('div');
            card.className = 'modal-content page-create-card';
            card.append(header, body);
            overlay.appendChild(card);
            root = overlay;
            container = card;
            document.body.appendChild(overlay);
            overlay.addEventListener('click', (ev) => {
                if (ev.target === overlay) this._closePageCreateDialog();
            });
        }

        this._pageCreateDialog = {
            root,
            urlInput,
            cleanup: () => events?.abort(),
        };
        this._schedulePageBoundsSync();

        const close = () => this._closePageCreateDialog();
        closeBtn.addEventListener('click', close);
        cancelBtn.addEventListener('click', close);
        container.addEventListener('keydown', (ev) => {
            if (ev.key === 'Escape' && !ev.isComposing) {
                ev.preventDefault();
                ev.stopPropagation();
                close();
            }
        });
        const submit = async () => {
            const url = urlInput.value.trim();
            if (!url) return;
            const normalizedUrl = (url.includes('://') || url === 'about:blank') ? url : `https://${url}`;
            try { new URL(normalizedUrl); } catch (_) {
                this.showToast?.(`Invalid URL: ${url}`);
                return;
            }
            const name = nameInput.value.trim();
            const groupName = groupInput.value.trim();
            const yolo = yoloInput.checked;
            const openInSplit = Boolean(this._splitView);
            okBtn.disabled = true;
            close();
            try {
                await this.createPageSession({
                    url,
                    name,
                    group_name: groupName,
                    preset: selectedPreset,
                    yolo,
                    open: true,
                    openInSplit,
                });
            } catch (e) {
                this.showToast?.(String((e && e.message) || e));
            }
        };
        okBtn.addEventListener('click', () => { void submit(); });
        const onInputEnter = (ev) => {
            if (ev.key === 'Enter' && !ev.isComposing) {
                ev.preventDefault();
                void submit();
            }
        };
        urlInput.addEventListener('keydown', onInputEnter);
        nameInput.addEventListener('keydown', onInputEnter);
        groupInput.addEventListener('keydown', onInputEnter);
        urlInput.focus();
    }

    // ---- Page Session Groups & Dedicated Sidebar Tab (#pagesPanel / #pageList) ----

    _readPageGroupState() {
        try {
            const raw = localStorage.getItem('omt_page_groups_v1');
            const parsed = raw ? JSON.parse(raw) : null;
            const groups = Array.isArray(parsed?.groups)
                ? parsed.groups.map(g => String(g || '').trim()).filter(Boolean)
                : [];
            const collapsed = Array.isArray(parsed?.collapsed)
                ? parsed.collapsed.map(g => String(g || ''))
                : [];
            return {
                groups: Array.from(new Set(groups)),
                collapsed: Array.from(new Set(collapsed)),
            };
        } catch (_) {
            return { groups: [], collapsed: [] };
        }
    }

    _writePageGroupState(state) {
        try {
            const clean = {
                groups: Array.from(new Set((state?.groups || []).map(g => String(g || '').trim()).filter(Boolean))),
                collapsed: Array.from(new Set((state?.collapsed || []).map(g => String(g || '')))),
            };
            localStorage.setItem('omt_page_groups_v1', JSON.stringify(clean));
        } catch (_) { /* ignore quota errors */ }
    }

    _ensurePageGroupExists(groupName) {
        const clean = String(groupName || '').trim();
        if (!clean) return;
        const state = this._readPageGroupState();
        if (!state.groups.includes(clean)) {
            state.groups.push(clean);
            this._writePageGroupState(state);
        }
    }

    _getPageGroupNames() {
        const state = this._readPageGroupState();
        const names = [...state.groups];
        const seen = new Set(names);
        for (const rec of (this._pageSessionsById?.values() || [])) {
            const g = String(rec?.group_name || '').trim();
            if (g && !seen.has(g)) {
                seen.add(g);
                names.push(g);
            }
        }
        return names;
    }

    _togglePageGroupCollapse(groupKey) {
        const key = String(groupKey ?? '');
        const state = this._readPageGroupState();
        const set = new Set(state.collapsed);
        if (set.has(key)) set.delete(key);
        else set.add(key);
        state.collapsed = Array.from(set);
        this._writePageGroupState(state);
        this.renderPageList();
    }

    async createPageGroup() {
        const name = typeof this.showPrompt === 'function'
            ? await this.showPrompt(this._pageT('page_new_group'), this._pageT('group_new_prompt'))
            : null;
        if (name === null) return null;
        const clean = String(name).trim();
        if (!clean) return null;
        this._ensurePageGroupExists(clean);
        this.renderPageList();
        return clean;
    }

    _movePageSessionToGroup(sessionId, groupName) {
        const rec = this._getPageSessionRec(sessionId);
        if (!rec) return false;
        const clean = String(groupName || '').trim();
        rec.group_name = clean;
        rec.updated_at = new Date().toISOString();
        if (clean) this._ensurePageGroupExists(clean);
        this._upsertLocalPageSession(rec);
        this._syncPageRowInSessions(rec);
        this.renderPageList();
        this.renderSessionList?.();
        return true;
    }

    _renamePageGroup(oldName, newName) {
        const from = String(oldName || '').trim();
        const to = String(newName || '').trim();
        if (!from || !to || from === to) return false;
        const state = this._readPageGroupState();
        const idx = state.groups.indexOf(from);
        if (idx >= 0) state.groups[idx] = to;
        else state.groups.push(to);
        state.collapsed = state.collapsed.map(c => (c === from ? to : c));
        this._writePageGroupState(state);
        for (const rec of (this._pageSessionsById?.values() || [])) {
            if (String(rec.group_name || '').trim() === from) {
                rec.group_name = to;
                rec.updated_at = new Date().toISOString();
                this._upsertLocalPageSession(rec);
                this._syncPageRowInSessions(rec);
            }
        }
        this.renderPageList();
        this.renderSessionList?.();
        return true;
    }

    _deletePageGroup(groupName) {
        const target = String(groupName || '').trim();
        if (!target) return false;
        const state = this._readPageGroupState();
        state.groups = state.groups.filter(g => g !== target);
        state.collapsed = state.collapsed.filter(c => c !== target);
        this._writePageGroupState(state);
        for (const rec of (this._pageSessionsById?.values() || [])) {
            if (String(rec.group_name || '').trim() === target) {
                rec.group_name = '';
                rec.updated_at = new Date().toISOString();
                this._upsertLocalPageSession(rec);
                this._syncPageRowInSessions(rec);
            }
        }
        this.renderPageList();
        this.renderSessionList?.();
        return true;
    }

    showPageGroupContextMenu(groupName, x, y, anchorEl) {
        const target = String(groupName || '').trim();
        if (!target) return;
        const menu = document.getElementById('groupContextMenu');
        if (!menu) return;
        this.hideContextMenu?.();
        this._hideGroupContextMenu?.();
        this._setMenuAnchor?.(anchorEl);
        const esc = (s) => (typeof this.escHtml === 'function' ? this.escHtml(s) : String(s ?? ''));
        menu.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`
            <div class="ctx-item" data-page-group-act="rename">${esc(this._pageT('session_context_rename_group'))}</div>
            <div class="ctx-item danger" data-page-group-act="delete">${esc(this._pageT('session_context_delete_group'))}</div>
        `);
        menu.style.display = 'block';
        menu.style.left = Math.round(x) + 'px';
        menu.style.top = Math.round(y) + 'px';
        const rect = menu.getBoundingClientRect();
        if (rect.right > window.innerWidth) menu.style.left = Math.max(8, window.innerWidth - rect.width - 8) + 'px';
        if (rect.bottom > window.innerHeight) menu.style.top = Math.max(8, window.innerHeight - rect.height - 8) + 'px';
        this._schedulePageBoundsSync?.();

        const cleanup = () => {
            menu.style.display = 'none';
            this._clearMenuAnchor?.();
            window.removeEventListener('pointerdown', onOutside, true);
            this._schedulePageBoundsSync?.();
        };
        const onOutside = (ev) => {
            if (menu.contains(ev.target)) return;
            cleanup();
        };
        setTimeout(() => window.addEventListener('pointerdown', onOutside, true), 0);

        menu.querySelector('[data-page-group-act="rename"]')?.addEventListener('click', async () => {
            cleanup();
            const next = typeof this.showPrompt === 'function'
                ? await this.showPrompt(this._pageT('session_context_rename_group'), this._pageT('page_group_rename_prompt'), target)
                : null;
            if (next && next.trim()) this._renamePageGroup(target, next.trim());
        });
        menu.querySelector('[data-page-group-act="delete"]')?.addEventListener('click', async () => {
            cleanup();
            const ok = typeof this.showConfirm === 'function'
                ? await this.showConfirm(
                    this._pageT('session_context_delete_group'),
                    this._pageT('page_group_delete_confirm', { name: target }),
                )
                : true;
            if (ok) this._deletePageGroup(target);
        });
    }

    showPageContextMenu(sessionId, x, y, anchorEl) {
        const rec = this._getPageSessionRec(sessionId);
        const menu = document.getElementById('contextMenu');
        if (!rec || !menu) return;
        this._cancelLongPress?.();
        this._pageCtxMenuClose?.();
        this.hideContextMenu?.();
        this._hideGroupContextMenu?.();
        this.contextSessionId = sessionId;
        this._setMenuAnchor?.(anchorEl);
        const esc = (s) => (typeof this.escHtml === 'function' ? this.escHtml(s) : String(s ?? ''));
        const escA = (s) => (typeof this.escAttr === 'function' ? this.escAttr(s) : String(s ?? ''));
        let html = '';
        html += `<div class="ctx-item" data-page-act="rename">${esc(this._pageT('session_context_rename'))}</div>`;
        if (this._canEnterSplitView?.()) {
            html += `<div class="ctx-item" data-page-act="open-split">${esc(this._pageT('session_context_open_in_split_view'))}</div>`;
        }
        if (this._shellInfo?.desktop_shell === true) {
            html += `<div class="ctx-item" data-page-act="open-standalone">${esc(this._pageT('page_popout_window'))}</div>`;
        }
        if (this._pageSupportsYolo(rec)) {
            html += `<div class="ctx-item" data-page-act="toggle-yolo">${esc(rec.yolo ? this._pageT('page_yolo_off') : this._pageT('page_yolo_on'))}</div>`;
        }
        html += `<button type="button" class="ctx-item ctx-submenu-trigger" data-page-act="move-group" aria-haspopup="menu" aria-expanded="false">${esc(this._pageT('session_context_move_to_group'))}<span aria-hidden="true">›</span></button>`;
        if (this._agentEnabled?.()) {
            html += `<div class="ctx-item" data-page-act="grant-osan">${esc(this._pageT('osan_grant_menu_entry'))}</div>`;
        }
        html += `<div class="ctx-item" data-page-act="copy-url">${esc(this._pageT('page_copy_url'))}</div>`;
        html += `<div class="ctx-item danger" data-page-act="delete">${esc(this._pageT('session_context_close'))}</div>`;

        menu.classList.remove('ctx-menu-closing');
        menu.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(html);
        menu.style.display = 'block';
        menu.style.left = Math.max(8, Math.round(x)) + 'px';
        menu.style.top = Math.max(8, Math.round(y)) + 'px';
        const rect = menu.getBoundingClientRect();
        if (rect.right > window.innerWidth) menu.style.left = Math.max(8, window.innerWidth - rect.width - 8) + 'px';
        if (rect.bottom > window.innerHeight) menu.style.top = Math.max(8, window.innerHeight - rect.height - 8) + 'px';
        this._schedulePageBoundsSync?.();

        const moveMenu = document.getElementById('moveGroupMenu');
        let outsideTimer = null;
        const closeAll = () => {
            if (outsideTimer) { clearTimeout(outsideTimer); outsideTimer = null; }
            if (this._pageCtxMenuClose === closeAll) this._pageCtxMenuClose = null;
            menu.style.display = 'none';
            if (moveMenu) moveMenu.style.display = 'none';
            this._clearMenuAnchor?.();
            window.removeEventListener('pointerdown', onOutside, true);
            this._schedulePageBoundsSync?.();
        };
        this._pageCtxMenuClose = closeAll;
        const onOutside = (ev) => {
            if (menu.contains(ev.target) || (moveMenu && moveMenu.contains(ev.target))) return;
            closeAll();
        };
        outsideTimer = setTimeout(() => {
            outsideTimer = null;
            if (this._pageCtxMenuClose === closeAll) {
                window.addEventListener('pointerdown', onOutside, true);
            }
        }, 0);

        menu.querySelector('[data-page-act="rename"]')?.addEventListener('click', async () => {
            closeAll();
            const next = typeof this.showPrompt === 'function'
                ? await this.showPrompt(this._pageT('session_context_rename'), this._pageT('page_name_label'), rec.name)
                : null;
            if (next && next.trim()) this._renamePageSession(sessionId, next.trim());
        });
        menu.querySelector('[data-page-act="open-split"]')?.addEventListener('click', () => {
            closeAll();
            void this.showPageSession(sessionId, { openInSplit: true, focus: true });
        });
        menu.querySelector('[data-page-act="open-standalone"]')?.addEventListener('click', () => {
            closeAll();
            void this.showPageSession(sessionId, { forceStandalone: true, focus: true });
        });
        menu.querySelector('[data-page-act="toggle-yolo"]')?.addEventListener('click', () => {
            closeAll();
            void this._pageSetYolo(sessionId, !rec.yolo);
        });
        menu.querySelector('[data-page-act="grant-osan"]')?.addEventListener('click', () => {
            closeAll();
            this._openOsanGrantPopup?.({ kind: 'session', id: sessionId, label: rec.name || sessionId });
        });
        menu.querySelector('[data-page-act="copy-url"]')?.addEventListener('click', () => {
            closeAll();
            this._copyPageText(rec.url, 'page_copy_url_toast');
        });
        menu.querySelector('[data-page-act="delete"]')?.addEventListener('click', () => {
            closeAll();
            void this.deletePageSession(sessionId);
        });
        const moveTrigger = menu.querySelector('[data-page-act="move-group"]');
        if (moveTrigger && moveMenu) {
            const openMoveSubmenu = () => {
                const groups = this._getPageGroupNames();
                const currentGroup = String(rec.group_name || '').trim();
                let sub = `<div class="ctx-item${currentGroup === '' ? ' active' : ''}" data-page-move-target="">${esc(this._pageT('default_group'))}</div>`;
                for (const g of groups) {
                    sub += `<div class="ctx-item${currentGroup === g ? ' active' : ''}" data-page-move-target="${escA(g)}">${esc(g)}</div>`;
                }
                sub += `<div class="ctx-item" data-page-move-new="1">+ ${esc(this._pageT('page_new_group'))}</div>`;
                moveMenu.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(sub);
                if (typeof this._positionSubmenu === 'function') {
                    this._positionSubmenu(moveMenu, menu.getBoundingClientRect(), moveTrigger.getBoundingClientRect());
                } else {
                    const mr = menu.getBoundingClientRect();
                    moveMenu.style.display = 'block';
                    moveMenu.style.left = Math.round(mr.right + 4) + 'px';
                    moveMenu.style.top = Math.round(mr.top) + 'px';
                }
                moveTrigger.setAttribute('aria-expanded', 'true');
                for (const opt of moveMenu.querySelectorAll('[data-page-move-target]')) {
                    opt.addEventListener('click', () => {
                        const targetGroup = opt.getAttribute('data-page-move-target') || '';
                        closeAll();
                        this._movePageSessionToGroup(sessionId, targetGroup);
                    });
                }
                moveMenu.querySelector('[data-page-move-new]')?.addEventListener('click', async () => {
                    closeAll();
                    const created = await this.createPageGroup();
                    if (created) this._movePageSessionToGroup(sessionId, created);
                });
            };
            moveTrigger.addEventListener('click', (ev) => { ev.stopPropagation(); openMoveSubmenu(); });
            moveTrigger.addEventListener('mouseenter', openMoveSubmenu);
        }
    }

    renderPageList() {
        const list = document.getElementById('pageList');
        if (!list) return;
        if (!this._pageSessionsById) this._loadLocalPageSessions();
        const searchInput = document.getElementById('pageSearchInput');
        const searchText = searchInput?.value || '';
        const clearBtn = document.getElementById('pageSearchClear');
        if (clearBtn) clearBtn.hidden = !searchText;
        const query = searchText.trim().toLowerCase();

        const rows = Array.from(this._pageSessionsById.values()).map(r => this._pageSessionRow(r));
        const groupState = this._readPageGroupState();
        const collapsedSet = new Set(groupState.collapsed);
        const namedGroups = this._getPageGroupNames();

        if (rows.length === 0 && namedGroups.length === 0) {
            const esc = (s) => (typeof this.escHtml === 'function' ? this.escHtml(s) : String(s ?? ''));
            list.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(
                `<div style="padding:12px;color:var(--omt-subtle);font-size:12px;text-align:center">${esc(this._pageT('page_list_empty'))}</div>`,
            );
            return;
        }

        const byGroup = new Map();
        for (const g of namedGroups) byGroup.set(g, []);
        const defaultRows = [];
        for (const row of rows) {
            const g = String(row.group_name || '').trim();
            if (g) {
                if (!byGroup.has(g)) byGroup.set(g, []);
                byGroup.get(g).push(row);
            } else {
                defaultRows.push(row);
            }
        }
        const orderedGroups = [];
        for (const [g, items] of byGroup.entries()) orderedGroups.push([g, items]);
        if (defaultRows.length > 0 || orderedGroups.length === 0) {
            orderedGroups.push(['', defaultRows]);
        }

        const esc = (s) => (typeof this.escHtml === 'function' ? this.escHtml(s) : String(s ?? ''));
        const escA = (s) => (typeof this.escAttr === 'function' ? this.escAttr(s) : String(s ?? ''));
        const scrollTop = list.scrollTop;
        let html = '';
        for (const [groupKey, allItems] of orderedGroups) {
            const displayName = groupKey || this._pageT('default_group');
            const groupMatches = query && displayName.toLowerCase().includes(query);
            const items = query && !groupMatches
                ? allItems.filter(r => `${r.name} ${r.url} ${r.id} ${r.group_name}`.toLowerCase().includes(query))
                : allItems;
            if (query && items.length === 0 && !groupMatches) continue;
            const collapsed = !query && collapsedSet.has(groupKey);
            const chevron = collapsed ? '\u25b8' : '\u25be';
            html += `<div class="group-header page-group-header" role="button" tabindex="0" aria-expanded="${!collapsed}" data-page-group="${escA(groupKey)}">`
                + `<span class="group-chevron">${chevron}</span>`
                + `<span class="group-name">${esc(displayName)}</span>`
                + `<span class="group-count">(${items.length})</span>`
                + `</div>`;
            if (!collapsed) {
                for (const row of items) {
                    if (typeof this._renderSessionItem === 'function') {
                        html += this._renderSessionItem(row);
                    } else {
                        const activeCls = this.currentSessionId === row.id ? ' active' : '';
                        html += `<div class="session-item is-page-session${activeCls}" data-session-id="${escA(row.id)}" data-arg-id="${escA(row.id)}" data-page-group="${escA(groupKey)}">`
                            + `<span class="session-name">${esc(row.name)}</span>`
                            + `</div>`;
                    }
                }
            }
        }
        if (!html) {
            html = `<div style="padding:12px;color:var(--omt-subtle);font-size:12px;text-align:center">${esc(this._pageT('page_list_empty'))}</div>`;
        }
        list.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(html);
        list.scrollTop = scrollTop;

        this._setupPageListDragDrop?.(list);

        for (const hdr of list.querySelectorAll('.page-group-header')) {
            const gk = hdr.getAttribute('data-page-group') ?? '';
            hdr.addEventListener('click', () => this._togglePageGroupCollapse(gk));
            hdr.addEventListener('keydown', (ev) => {
                if (ev.key === 'Enter' || ev.key === ' ') {
                    ev.preventDefault();
                    this._togglePageGroupCollapse(gk);
                }
            });
            if (gk) {
                hdr.addEventListener('contextmenu', (ev) => {
                    ev.preventDefault();
                    ev.stopPropagation();
                    this._cancelPageGroupLongPress?.();
                    this.showPageGroupContextMenu(gk, ev.clientX, ev.clientY, hdr);
                });
                hdr.addEventListener('touchstart', (ev) => {
                    if (!ev.touches?.[0]) return;
                    this._cancelPageGroupLongPress?.();
                    const touch = ev.touches[0];
                    const tx = touch.clientX, ty = touch.clientY;
                    this._pageGroupLongPressTimer = setTimeout(() => {
                        this._pageGroupLongPressTimer = null;
                        this._longPressClickPending = true;
                        this.showPageGroupContextMenu(gk, tx, ty, hdr);
                    }, 500);
                }, { passive: true });
                hdr.addEventListener('touchmove', () => this._cancelPageGroupLongPress?.(), { passive: true });
                hdr.addEventListener('touchend', () => this._cancelPageGroupLongPress?.(), { passive: true });
                hdr.addEventListener('touchcancel', () => this._cancelPageGroupLongPress?.(), { passive: true });
            }
        }

        for (const item of list.querySelectorAll('.session-item')) {
            const sid = item.dataset.sessionId || item.getAttribute('data-arg-id');
            if (!sid) continue;
            // Never set HTML5 draggable="true" on the row: Android Chromium
            // turns a touch long-press on a draggable element into a native
            // drag-and-drop preview ghost that fights the context menu.
            // Desktop drag-to-group uses mouse pointer events on .drag-handle.
            item.addEventListener('click', (ev) => {
                if (ev.target.closest?.('button, .drag-handle')) return;
                ev.stopPropagation();
                void this.showPageSession(sid, { openInSplit: !!this._splitView, focus: true });
            });
            item.addEventListener('contextmenu', (ev) => {
                if (ev.target.closest?.('.drag-handle')) {
                    ev.preventDefault();
                    ev.stopPropagation();
                    return;
                }
                ev.preventDefault();
                ev.stopPropagation();
                this._cancelLongPress?.();
                this.showPageContextMenu(sid, ev.clientX, ev.clientY, item);
            });
        }
    }

    _cancelPageGroupLongPress() {
        if (this._pageGroupLongPressTimer) {
            clearTimeout(this._pageGroupLongPressTimer);
            this._pageGroupLongPressTimer = null;
        }
    }

    _setupPageListDragDrop(list) {
        if (!list || list._omtPageDragInstalled) return;
        list._omtPageDragInstalled = true;
        let dragEl = null;
        let dragSid = null;
        let pointerId = null;

        const clearTargets = () => {
            list.querySelectorAll('.page-group-header.is-drop-target')
                .forEach(el => el.classList.remove('is-drop-target'));
        };
        const endDrag = () => {
            if (!dragEl) return;
            dragEl.classList.remove('dragging');
            clearTargets();
            dragEl = null;
            dragSid = null;
            pointerId = null;
        };

        list.addEventListener('pointerdown', (ev) => {
            if (ev.pointerType && ev.pointerType !== 'mouse') return;
            const handle = ev.target.closest?.('.drag-handle');
            if (!handle) return;
            const item = handle.closest?.('.session-item');
            const sid = item?.dataset?.sessionId || item?.getAttribute?.('data-arg-id');
            if (!item || !sid || !this._isPageSession?.(sid)) return;
            dragEl = item;
            dragSid = sid;
            pointerId = ev.pointerId;
            item.classList.add('dragging');
            try { list.setPointerCapture(pointerId); } catch (_) {}
            ev.preventDefault();
        });

        list.addEventListener('pointermove', (ev) => {
            if (!dragEl || ev.pointerId !== pointerId) return;
            const under = document.elementFromPoint(ev.clientX, ev.clientY);
            const hdr = under?.closest?.('.page-group-header');
            clearTargets();
            if (hdr && list.contains(hdr)) hdr.classList.add('is-drop-target');
            ev.preventDefault();
        });

        const finishDrop = (ev) => {
            if (!dragSid || ev.pointerId !== pointerId) return;
            const sid = dragSid;
            const under = document.elementFromPoint(ev.clientX, ev.clientY);
            const hdr = under?.closest?.('.page-group-header');
            try { list.releasePointerCapture(pointerId); } catch (_) {}
            endDrag();
            if (hdr && list.contains(hdr)) {
                const gk = hdr.getAttribute('data-page-group') ?? '';
                this._movePageSessionToGroup(sid, gk);
            }
        };
        list.addEventListener('pointerup', finishDrop);
        list.addEventListener('pointercancel', (ev) => {
            if (dragEl && ev.pointerId === pointerId) endDrag();
        });
    }
