// omtn↔omtn local-network peer transfer UI.
//
// The native shell owns the local peer identity, the pairing store and the
// encrypted connection. This module only:
//   - starts the native local-only peer service,
//   - renders the nearby-device roster and transfer panes,
//   - forwards user actions through the narrow peer_* commands.
// Everything shown about a peer (name, OS, fingerprint) comes back from the
// native side after verification; there is no account or server dependency.

    _peerT(key, vars) {
    return this.t(key, vars);
    }

    _peerGroupFingerprint(hex) {
    const upper = String(hex || '').toUpperCase();
    if (upper.length !== 64) return upper;
    const groups = upper.match(/.{4}/g) || [];
    return groups.slice(0, 8).join(' ') + '\n' + groups.slice(8, 16).join(' ');
    }

    // Short fingerprint for dense list rows: first 8 bytes (16 hex), grouped
    // 4+4 for legibility. Never used for security decisions — the full
    // 32-byte fingerprint is what the verify modal and the native confirm
    // dialog compare.
    _peerShortFingerprint(hex) {
    const upper = String(hex || '').toUpperCase();
    if (upper.length < 16) return upper;
    return upper.slice(0, 8) + ' ' + upper.slice(8, 16);
    }

    _peerBytesFmt(n) {
    const num = Number(n) || 0;
    if (num < 1024) return num + ' B';
    const units = ['KiB', 'MiB', 'GiB', 'TiB'];
    let v = num; let i = -1;
    do { v /= 1024; i += 1; } while (v >= 1024 && i < units.length - 1);
    return (v >= 100 ? v.toFixed(0) : v.toFixed(1)) + ' ' + units[i];
    }

    // Resolve a human name for a transfer: native `name` first, then the
    // basename of `path`, then a short-ID fallback — never a bare 32-hex id.
    _peerTransferLabel(transfer) {
    if (transfer && transfer.name) return transfer.name;
    if (transfer && transfer.path) {
        const base = String(transfer.path).split(/[\\/]/).pop();
        if (base) return base;
    }
    const short = String((transfer && transfer.transfer_id) || '').slice(0, 6);
    const fallback = (transfer && transfer.direction === 'out')
        ? this._peerT('peers_file_out_fallback', { id: short })
        : this._peerT('peers_file_in_fallback', { id: short });
    return fallback;
    }

    async _peerCopyText(text, okKey) {
    const value = String(text == null ? '' : text);
    if (!value) return;
    try {
        const bridge = window.__omtShellBridge;
        if (bridge && typeof bridge.writeClipboardText === 'function') {
            await bridge.writeClipboardText(window, undefined, { text: value });
        } else if (this.writeClipboardText) {
            await this.writeClipboardText(value);
        } else if (window.navigator && window.navigator.clipboard && window.navigator.clipboard.writeText) {
            await window.navigator.clipboard.writeText(value);
        }
        this._showPeersToast(this._peerT(okKey || 'peers_copied_msg'));
    } catch (e) {
        this._setPeerError(e);
    }
    }

    _peerOnlineEnabled() {
    try { return localStorage.getItem('omt_peers_online_enabled') !== '0'; } catch (_) { return true; }
    }

    _peerNotifyBubbleEnabled() {
    try { return localStorage.getItem('omt_peers_notify_bubble') !== '0'; } catch (_) { return true; }
    }

    _peerNotifyBadgeEnabled() {
    try { return localStorage.getItem('omt_peers_notify_badge') !== '0'; } catch (_) { return true; }
    }

    peerSetNotifyBubble(enabled) {
    try { localStorage.setItem('omt_peers_notify_bubble', enabled ? '1' : '0'); } catch (_) {}
    if (!enabled) this._dismissPeerNotificationBubble();
    const box = this._peerSlot('notify-bubble-toggle');
    if (box) box.checked = Boolean(enabled);
    }

    peerSetNotifyBadge(enabled) {
    try { localStorage.setItem('omt_peers_notify_badge', enabled ? '1' : '0'); } catch (_) {}
    const box = this._peerSlot('notify-badge-toggle');
    if (box) box.checked = Boolean(enabled);
    this._syncPeerUnreadBadges();
    }

    _bindPeerRuntime() {
    if (this._peerBound) return;
    this._peerBound = true;
    window.addEventListener('resize', () => this._measurePeerTextClamps());
    this._peerConnections = this._peerConnections || Object.create(null);
    this._peerMessages = this._peerMessages || Object.create(null);
    this._peerPaired = Array.isArray(this._peerPaired) ? this._peerPaired : [];
    this._peerDrafts = this._peerDrafts || Object.create(null);
    this._peerUnread = this._peerUnread || {};
    this._peerMode = this._peerMode || 'loading';
    this._peerView = this._peerView || 'roster';
    this._peerActiveSessionId = this._peerActiveSessionId || null;
    this._peerWorkspaceMounted = Boolean(this._peerWorkspaceMounted);
    const onEvent = (event) => {
        try {
            this._onPeerEvent(event && event.payload ? event.payload : event);
        } catch (e) {
            console.error('peer event failed:', e);
        }
    };
    if (typeof window.__omtListenEvent === 'function') {
        this._peerUnlisten = window.__omtListenEvent('peer-event', onEvent) || null;
    } else if (window.__TAURI__ && window.__TAURI__.event && window.__TAURI__.event.listen) {
        window.__TAURI__.event.listen('peer-event', onEvent)
            .then((unlisten) => { this._peerUnlisten = unlisten; })
            .catch(() => {});
    }
    }

    _initPeersTab() {
    const tab = document.getElementById('tabPeers');
    const supported = !!(this._shellInfo && this._shellInfo.peer_transfer === true);
    if (tab) tab.style.display = supported ? '' : 'none';
    this._syncPeerUnreadBadges();
    // Auto-start the local Peer service at launch whenever the Online switch is
    // enabled and actively maintain connections with paired devices so direct
    // send works immediately without first opening the Peers tab.
    if (supported
        && this._shellInfo?.peer_local === true
        && typeof this._hostInvoke === 'function'
        && this._peerOnlineEnabled()) {
        this._bindPeerRuntime();
        this._peerAttempted = this._peerAttempted || new Set();
        this._ensurePeerKeepaliveTimer();
        if (!this._peerStarting && !this._peerInfo) {
            this._peerStarting = true;
            Promise.resolve()
                .then(() => this._startPeerService({ background: true }))
                .finally(() => { this._peerStarting = false; });
        }
    }
    }

    _ensurePeerKeepaliveTimer() {
    if (this._peerKeepaliveTimer || typeof setInterval !== 'function') return;
    this._peerKeepaliveTimer = setInterval(() => {
        if (!this._peerOnlineEnabled() || this._mobilePaused || this._peerMode !== 'workspace') return;
        if (!Array.isArray(this._peerPaired) || !this._peerPaired.length) return;
        this._peerAttempted = this._peerAttempted || new Set();
        let shouldPump = false;
        for (const peer of this._peerPaired) {
            if (!peer?.pubkey) continue;
            if (this._peerReadyConnection(peer.pubkey)
                || this._peerDials?.has(peer.pubkey)
                || this._peerAutoReconnect?.get(peer.pubkey)?.timer) continue;
            this._peerAttempted.delete(peer.pubkey);
            shouldPump = true;
        }
        if (shouldPump) this._pumpPeerReconnects(true);
    }, 45000);
    }

    _resumePeerKeepalive() {
    if (!this._shellInfo?.peer_transfer || !this._shellInfo?.peer_local
        || typeof this._hostInvoke !== 'function' || !this._peerOnlineEnabled() || this._mobilePaused) return;
    this._bindPeerRuntime();
    this._ensurePeerKeepaliveTimer();
    if (!this._peerInfo && !this._peerStarting) {
        this._peerAttempted = new Set();
        this._peerStarting = true;
        Promise.resolve()
            .then(() => this._startPeerService({ background: this._activeTab !== 'peers' }))
            .finally(() => { this._peerStarting = false; });
        return;
    }
    if (this._peerMode === 'workspace') {
        this._peerAttempted = new Set();
        void this._refreshPeerPaired().then(() => this._pumpPeerReconnects(true));
    }
    }

    openPeersTab() {
    this._bindPeerRuntime();
    if (typeof this._hostInvoke !== 'function') {
        this._setPeerMode('error', this._peerT('peers_unavailable'));
        return;
    }
    if (this._shellInfo?.peer_local !== true) {
        this._setPeerMode('error', this._peerT('peers_shell_upgrade_required'), 'peer_local_unsupported');
        return;
    }
    if (!this._peerOnlineEnabled()) {
        this._setPeerMode('offline');
        return;
    }
    if (this._peerStarting) {
        if (!this._peerWorkspaceMounted) this._setPeerMode('loading');
        return;
    }
    this._peerAttempted = new Set();
    if (this._peerMode === 'workspace' && this._peerInfo) {
        this._ensurePeersWorkspace();
        void this._refreshPeerPaired().then(() => this._pumpPeerReconnects());
        return;
    }
    this._peerStarting = true;
    Promise.resolve()
        .then(() => this._startPeerService())
        .catch((e) => {
            const code = String(e && e.message ? e.message : e);
            this._setPeerMode('error', this._peerHintForError(code), code);
        })
        .finally(() => {
            this._peerStarting = false;
        });
    }

    _startPeerService({ background = false } = {}) {
    // Always start the local-only source. Empty jwt/sourceId:"local" keeps
    // compatibility with older shells that still understand the account mode.
    return this._hostInvoke('peer_service_start', { jwt: '', sourceId: 'local' })
        .then((info) => {
            if (!this._peerOnlineEnabled()) {
                return this._hostInvoke('peer_service_stop').catch(() => {});
            }
            this._peerInfo = info || null;
            this._peerDiscovery = Object.create(null);
            for (const entry of (info && Array.isArray(info.discovered)) ? info.discovered : []) {
                if (entry && entry.instance) this._peerDiscovery[entry.instance] = entry;
            }
            for (const conn of (info && Array.isArray(info.connections)) ? info.connections : []) {
                if (!conn || !conn.id || conn.closed) continue;
                this._peerConnections[conn.id] = this._peerConnections[conn.id] || {
                    id: conn.id,
                    peer_id: conn.peer_id,
                    pubkey: conn.pubkey,
                    name: conn.name,
                    os: conn.os,
                    fingerprint: conn.fingerprint,
                    sas: conn.sas,
                    paired_now: conn.paired_now,
                    status: 'ready',
                };
                this._peerMessages[conn.id] = this._peerMessages[conn.id] || [];
                this._loadPeerHistory(conn.id);
            }
            if (background && this._activeTab !== 'peers') {
                this._peerMode = 'workspace';
                this._peerAttempted = this._peerAttempted || new Set();
                return this._refreshPeerPaired().then(() => this._pumpPeerReconnects());
            }
            this._setPeerMode('workspace');
            return this._refreshPeerPaired().then(() => this._pumpPeerReconnects());
        })
        .catch((e) => {
            const code = String(e && e.message ? e.message : e);
            if (!background || this._activeTab === 'peers') {
                this._setPeerMode('error', this._peerHintForError(code), code);
            }
        });
    }

    peerToggleOnline(enabled) {
    const next = Boolean(enabled);
    try { localStorage.setItem('omt_peers_online_enabled', next ? '1' : '0'); } catch (_) {}
    if (!next) {
        this._cancelAllPeerReconnects?.();
        this._dismissPeerNotificationBubble();
        this._peerInfo = null;
        this._peerDiscovery = Object.create(null);
        this._peerConnections = Object.create(null);
        this._peerDials?.clear?.();
        this._peerAttempted = null;
        this._peerActiveSessionId = null;
        this._peerView = 'roster';
        this._peerUnread = {};
        this._syncPeerUnreadBadges();
        this._setPeerMode('offline');
        if (typeof this._hostInvoke === 'function') {
            void this._hostInvoke('peer_service_stop').catch(() => {});
        }
        return;
    }
    this._bindPeerRuntime();
    this._setPeerMode('loading');
    this._peerAttempted = new Set();
    if (this._peerStarting) return;
    this._peerStarting = true;
    Promise.resolve()
        .then(() => this._startPeerService())
        .finally(() => { this._peerStarting = false; });
    }

    // ---- top-level mode switching (loading | error | workspace) ----
    // The whole #peersPanel is replaced ONLY here, on a mode transition. Every
    // in-workspace change goes through the slot patchers instead.
    _setPeerMode(mode, errorText, errorCode) {
    this._peerMode = mode;
    this._peerWorkspaceMounted = false;
    const host = document.getElementById('peersPanel');
    if (!host) return;
    const t = (key, vars) => this._peerT(key, vars);
    const esc = (value) => this.escHtml(String(value == null ? '' : value));
    if (mode === 'loading') {
        host.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))('<div class="peers-state-view"><div class="spinner" aria-hidden="true"></div>'
            + '<div class="peers-empty">' + esc(t('peers_starting')) + '</div></div>');
        return;
    }
    if (mode === 'offline') {
        host.dataset.peersMode = 'offline';
        host.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))('<div class="peers-state-view peers-offline-state">'
            + '<div class="peers-offline-title"><span class="peers-status-dot is-closed"></span>' + esc(t('peers_offline_title')) + '</div>'
            + '<div class="peers-empty">' + esc(t('peers_offline_desc')) + '</div>'
            + '<button type="button" class="header-btn action-btn" data-act="peer-go-online">' + esc(t('peers_go_online')) + '</button>'
            + '</div>');
        return;
    }
    if (mode === 'error') {
        const retry = errorCode === 'peer_local_unsupported'
            ? ''
            : '<button type="button" class="header-btn action-btn" data-act="peer-retry-start">' + esc(t('peers_retry')) + '</button>';
        host.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))('<div class="peers-state-view">'
            + '<div class="peers-error" data-peer-error="' + this.escAttr(errorCode || '') + '">' + esc(errorText || '') + '</div>'
            + retry + '</div>');
        return;
    }
    this._ensurePeersWorkspace();
    }

    // Mount the fixed workspace skeleton once per workspace entry, bind the
    // delegated keydown/input listeners, then fill every slot.
    _ensurePeersWorkspace() {
    const host = document.getElementById('peersPanel');
    if (!host) return;
    if (this._peerWorkspaceMounted && host.dataset.peersMode === 'workspace') {
        this._patchAllPeerSlots();
        return;
    }
    const t = (key) => this._peerT(key);
    const esc = (value) => this.escHtml(String(value == null ? '' : value));
    const html = '<div class="peers-workspace">'
        + '<div class="peers-banner-slot" data-peers-slot="banner" role="status" hidden></div>'
        + '<section class="peers-view-roster">'
        + '<header class="peers-topbar">'
        + '<button type="button" class="peers-local-pill" data-act="peer-toggle-local" aria-expanded="false" aria-label="' + esc(t('peers_local_info_toggle')) + '">'
        + '<span class="peers-status-dot is-online"></span>'
        + '<span class="peers-local-name" data-peers-slot="local-name">-</span>'
        + '<span class="peers-caret">▾</span></button>'
        + '<div class="peers-topbar-actions">'
        + '<button type="button" class="header-btn action-btn" data-act="peer-open-connect">+ ' + esc(t('peers_connect')) + '</button>'
        + '<label class="peers-online-toggle peers-online-state-toggle"><input type="checkbox" data-peers-slot="online-toggle" role="switch" checked>'
        + '<span data-peers-slot="online-label">' + esc(t('peers_online_on')) + '</span></label>'
        + '</div></header>'
        + '<div class="peers-controls-bar">'
        + '<label class="peers-online-toggle"><input type="checkbox" data-peers-slot="lan-toggle" role="switch">'
        + '<span data-peers-slot="lan-label">' + esc(t('peers_pairing_off')) + '</span></label>'
        + '</div>'
        + '<div class="peers-local-drawer" data-peers-slot="local-drawer" hidden></div>'
        + '<div class="peers-scroll peers-roster-body">'
        + '<section class="peers-section" data-peers-slot="active-list"></section>'
        + '<section class="peers-section" data-peers-slot="lan-list"></section>'
        + '<section class="peers-section" data-peers-slot="paired-list"></section>'
        + '</div></section>'
        + '<section class="peers-view-session" data-peers-slot="session" hidden></section>'
        + '</div>';
    host.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(html);
    host.dataset.peersMode = 'workspace';
    this._syncSidebarDrawerOrder?.();
    this._peerWorkspaceMounted = true;
    // One-time delegated listeners (no inline script, CSP-safe).
    if (!host.dataset.peersBound) {
        host.dataset.peersBound = 'true';
        host.addEventListener('keydown', (e) => this._onPeersKeydown(e));
        host.addEventListener('input', (e) => this._onPeersInput(e));
        host.addEventListener('change', (e) => {
            if (e.target.matches('[data-peers-slot="online-toggle"]')) this.peerToggleOnline(e.target.checked);
            else if (e.target.matches('[data-peers-slot="lan-toggle"]')) this.peerToggleDiscovery(e.target.checked);
            else if (e.target.matches('[data-peers-slot="notify-bubble-toggle"]')) this.peerSetNotifyBubble(e.target.checked);
            else if (e.target.matches('[data-peers-slot="notify-badge-toggle"]')) this.peerSetNotifyBadge(e.target.checked);
        });
    }
    this._patchAllPeerSlots();
    }

    _onPeersKeydown(e) {
    const composer = e.target;
    if (!composer?.classList?.contains('peers-composer-input') || e.key !== 'Enter'
        || e.shiftKey || e.altKey || e.isComposing || e.keyCode === 229) return;
    e.preventDefault();
    e.stopPropagation();
    if (!e.repeat) this.peerSendText(composer.dataset.peerId);
    }

    _onPeersInput(e) {
    if (e.target?.classList?.contains('peers-composer-input')) this._resizePeerComposer(e.target);
    }

    _resizePeerComposer(input) {
    input.style.height = 'auto';
    input.style.height = input.scrollHeight + 2 + 'px';
    const send = input.closest('.peers-composer-row')?.querySelector('.peers-send-btn');
    if (send) send.disabled = this._peerConnections[input.dataset.peerId]?.status !== 'ready' || !input.value.trim();
    }

    _peerSlot(name) {
    return document.querySelector('#peersPanel [data-peers-slot="' + name + '"]');
    }

    _patchAllPeerSlots() {
    this._patchPeerError();
    this._patchPeersTopbar();
    this._patchPeersLocalDrawer();
    this._patchPeersActiveList();
    this._patchPeersLanList();
    this._patchPeersPairedList();
    this._renderPeerSessionView();
    }

    _patchPeersTopbar() {
    const nameEl = this._peerSlot('local-name');
    if (nameEl && this._peerInfo) nameEl.textContent = this._peerInfo.device_name || '-';
    const onlineToggle = this._peerSlot('online-toggle');
    const onlineLabel = this._peerSlot('online-label');
    const online = this._peerOnlineEnabled();
    if (onlineToggle) onlineToggle.checked = online;
    if (onlineLabel) onlineLabel.textContent = this._peerT(online ? 'peers_online_on' : 'peers_online_off');
    const toggle = this._peerSlot('lan-toggle');
    const label = this._peerSlot('lan-label');
    if (toggle) toggle.checked = this._peerInfo?.discovery_enabled === true;
    if (label) label.textContent = this._peerT(toggle?.checked ? 'peers_pairing_on' : 'peers_pairing_off');
    }

    _patchPeersLocalDrawer() {
    const drawer = this._peerSlot('local-drawer');
    if (!drawer) return;
    if (!this._peerInfo) { drawer.hidden = true; return; }
    const info = this._peerInfo;
    const addrs = Array.isArray(info.listen_addrs) ? info.listen_addrs : [];
    const t = (key) => this._peerT(key);
    const esc = (value) => this.escHtml(String(value == null ? '' : value));
    let html = '<div class="peers-kv"><span class="peers-kv-k">' + esc(t('peers_device_name')) + '</span>'
        + '<span class="peers-kv-v">' + esc(info.device_name || '-') + '</span></div>';
    html += '<div class="peers-kv"><span class="peers-kv-k">' + esc(t('peers_address')) + '</span>'
        + '<span class="peers-addr-list">';
    if (addrs.length) {
        for (const addr of addrs) {
            html += '<span class="peers-addr-row"><span class="peers-mono">' + esc(addr) + '</span>'
                + '<button type="button" class="peers-mini-copy" data-act="peer-copy-addr" data-arg-addr="'
                + this.escAttr(addr) + '" title="' + esc(t('peers_copy')) + '">⧉</button></span>';
        }
    } else {
        html += '<span class="peers-mono">-</span>';
    }
    html += '</span></div>';
    html += '<div class="peers-fp-box"><div class="peers-fp-head">' + esc(t('peers_fp_local')) + '</div>'
        + '<div class="peers-kv"><span class="peers-fp-short">' + esc(this._peerShortFingerprint(info.fingerprint)) + '</span>'
        + '<button type="button" class="peers-mini-copy" data-act="peer-copy-fp" data-arg-fp="'
        + this.escAttr(info.fingerprint || '') + '" title="' + esc(t('peers_copy_fp')) + '">⧉</button></div>'
        + '<div class="peers-fp-hint">' + esc(t('peers_fp_short_note')) + '</div></div>';
    html += '<div class="peers-notif-prefs">'
        + '<div class="peers-fp-head">' + esc(t('peers_notify_title')) + '</div>'
        + '<label class="peers-notif-toggle"><input type="checkbox" data-peers-slot="notify-bubble-toggle"'
        + (this._peerNotifyBubbleEnabled() ? ' checked' : '') + '><span>' + esc(t('peers_notify_bubble_label')) + '</span></label>'
        + '<label class="peers-notif-toggle"><input type="checkbox" data-peers-slot="notify-badge-toggle"'
        + (this._peerNotifyBadgeEnabled() ? ' checked' : '') + '><span>' + esc(t('peers_notify_badge_label')) + '</span></label>'
        + '</div>';
    drawer.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(html);
    }

    _patchPeersActiveList() {
    const section = this._peerSlot('active-list');
    if (!section) return;
    const t = (key, vars) => this._peerT(key, vars);
    const esc = (value) => this.escHtml(String(value == null ? '' : value));
    const seen = new Set();
    const ids = Object.values(this._peerConnections).sort((a, b) => Number(b.status === 'ready') - Number(a.status === 'ready'))
        .filter(conn => {
            if (conn.status === 'closed' || (conn.pubkey && seen.has(conn.pubkey))) return false;
            if (conn.pubkey) seen.add(conn.pubkey);
            return true;
        }).map(conn => conn.id);
    let html = '<div class="peers-section-head">' + esc(t('peers_active'))
        + (ids.length ? '<span class="peers-count">' + ids.length + '</span>' : '') + '</div>';
    if (!ids.length) {
        html += '<div class="peers-empty">' + esc(t('peers_active_empty')) + '</div>';
    } else {
        html += '<ul class="peers-list">';
        for (const id of ids) {
            const conn = this._peerConnections[id];
            const ready = conn.status === 'ready';
            const connecting = conn.status === 'connecting';
            const dot = ready ? 'is-ready' : (connecting ? 'is-connecting' : 'is-closed');
            const lastMsg = (this._peerMessages[id] || []).slice(-1)[0];
            const sub = connecting ? t('peers_connecting')
                : (lastMsg?.text || t('peers_connected'));
            const unread = this._peerUnread && this._peerUnread[id];
            html += '<li><button type="button" class="peers-row peers-active-row" data-act="peer-open-session" data-arg-id="'
                + this.escAttr(id) + '">'
                + '<span class="peers-status-dot ' + dot + '"></span>'
                + '<span class="peers-row-main"><span class="peers-row-title">' + esc(conn.name || conn.addr || id) + '</span>'
                + '<span class="peers-row-sub">' + esc(sub) + '</span></span>'
                + '<span class="peers-row-meta">'
                + (unread ? '<span class="peers-unread-badge">' + unread + '</span>' : '')
                + '<span class="peers-chevron">›</span></span></button></li>';
        }
        html += '</ul>';
    }
    section.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(html);
    }

    _patchPeersLanList() {
    const section = this._peerSlot('lan-list');
    if (!section) return;
    const t = (key) => this._peerT(key);
    const esc = (value) => this.escHtml(String(value == null ? '' : value));
    const info = this._peerInfo;
    const enabled = info?.discovery_enabled === true;
    const discovered = Object.values(this._peerDiscovery || {});
    let html = '<div class="peers-section-head">' + esc(t('peers_local_title')) + '</div>';
    if (!enabled) {
        html += '<div class="peers-empty" data-peers-slot="discovery-hint">' + esc(t('peers_local_off_hint')) + '</div>';
    } else if (!discovered.length) {
        const key = this._shellInfo?.platform === 'macos' ? 'peers_local_searching_mac' : 'peers_local_searching';
        html += '<div class="peers-empty" data-peers-slot="discovery-hint">' + esc(t(key)) + '</div>';
    } else {
        html += '<ul class="peers-list">';
        const seenEndpoints = new Set();
        for (const entry of discovered) {
            const addrs = Array.isArray(entry.addrs) ? entry.addrs : [];
            if (!addrs.length) continue;
            const endpoints = addrs.map(ip => (ip.includes(':') ? '[' + ip + ']' : ip) + ':' + entry.port);
            if (endpoints.some(endpoint => seenEndpoints.has(endpoint))) continue;
            for (const endpoint of endpoints) seenEndpoints.add(endpoint);
            const addr = endpoints[0];
            const connected = Object.values(this._peerConnections).some(c => endpoints.includes(c.addr) && c.status === 'ready');
            const dialing = this._peerLanDials?.has(entry.instance);
            html += '<li><button type="button" class="peers-row peers-lan-row" data-act="peer-connect-lan" data-arg-instance="'
                + this.escAttr(entry.instance) + '"' + (dialing ? ' disabled' : '') + '>'
                + '<span class="peers-row-main"><span class="peers-row-title">' + esc(t('peers_local_device'))
                + (connected ? '<span class="peers-lan-tag">' + esc(t('peers_local_connected_tag')) + '</span>' : '') + '</span>'
                + '<span class="peers-row-sub peers-mono">' + esc(addr) + '</span></span>'
                + '<span class="peers-row-meta">' + esc(t(dialing ? 'peers_connecting' : 'peers_connect')) + '</span></button></li>';
        }
        html += '</ul>';
    }
    section.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(html);
    }

    _patchPeersPairedList() {
    const section = this._peerSlot('paired-list');
    if (!section) return;
    if (section.contains(this._peerPopup?.anchor || null)) this._peerClosePopup();
    const t = (key) => this._peerT(key);
    const esc = (value) => this.escHtml(String(value == null ? '' : value));
    const paired = this._peerPaired || [];
    const collapsed = !!this._peerPairedCollapsed;
    let html = '<button type="button" class="peers-section-head peers-section-toggle" data-act="peer-toggle-paired" aria-expanded="'
        + (collapsed ? 'false' : 'true') + '">'
        + esc(t('peers_paired_title')) + ' <span class="peers-count">' + paired.length + '</span>'
        + '<span class="peers-caret">' + (collapsed ? '▸' : '▾') + '</span></button>';
    if (!collapsed) {
        if (!paired.length) {
            html += '<div class="peers-empty">' + esc(t('peers_paired_empty')) + '</div>';
        } else {
            html += '<ul class="peers-list">';
            for (const peer of paired) {
                const addrs = Array.isArray(peer.last_addrs) ? peer.last_addrs : [];
                const shortFp = this._peerShortFingerprint(peer.fingerprint);
                const sub = shortFp + (addrs.length ? ' · ' + esc(addrs[0]) : ' · ' + esc(t('peers_inbound_only_hint')));
                const status = this._peerReadyConnection(peer.pubkey) ? 'ready'
                    : (this._peerDials?.has(peer.pubkey) ? 'connecting' : 'closed');
                html += '<li class="peers-row peers-paired-row">'
                    + '<button type="button" class="peers-row-main peers-paired-chat" data-act="peer-open-history" data-arg-pubkey="'
                    + this.escAttr(peer.pubkey || '') + '"><span class="peers-row-title">' + esc(peer.name || peer.peer_id) + '</span>'
                    + '<span class="peers-row-sub">' + sub + '</span>'
                    + '<span class="peers-row-sub">' + esc(t(this._peerConnectionStatusKey(status))) + '</span></button>'
                    + '<span class="peers-row-actions">'
                    + (status === 'closed' ? this._peerHelpButton(peer.pubkey) : '')
                    + (status === 'closed' ? '<button type="button" class="header-btn" data-act="peer-connect-paired" data-arg-pubkey="'
                    + this.escAttr(peer.pubkey || '') + '">' + esc(t('peers_connect')) + '</button>' : '')
                    + '<button type="button" class="peers-icon-btn" data-act="peer-paired-menu" data-arg-pubkey="'
                    + this.escAttr(peer.pubkey || '') + '" aria-haspopup="menu" aria-expanded="false" aria-label="' + esc(t('peers_more')) + '">⋯</button>'
                    + '</span></li>';
            }
            html += '</ul>';
        }
    }
    section.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(html);
    }

    _renderPeerSessionView() {
    const section = this._peerSlot('session');
    const roster = document.querySelector('#peersPanel .peers-view-roster');
    if (!section || !roster) return;
    if (section.contains(this._peerPopup?.anchor || null)) this._peerClosePopup();
    const id = this._peerActiveSessionId;
    const showSession = this._peerView === 'session' && !!id;
    section.hidden = !showSession;
    roster.hidden = showSession;
    if (!showSession) return;
    const conn = this._peerConnections[id];
    const t = (key, vars) => this._peerT(key, vars);
    const esc = (value) => this.escHtml(String(value == null ? '' : value));
    let html = '';
    // Header
    html += '<header class="peers-session-header">'
        + '<button type="button" class="peers-icon-btn peers-back-btn" data-act="peer-back-roster" aria-label="' + esc(t('peers_back')) + '">←</button>'
        + '<span class="peers-session-title-wrap"><span class="peers-session-name">' + esc(conn && conn.name || conn && conn.addr || id) + '</span>'
        + '<span class="peers-session-sub" data-peers-slot="session-sub"></span></span>'
        + '<button type="button" class="peers-icon-btn" data-act="peer-open-verify" data-arg-id="' + this.escAttr(id) + '" title="' + esc(t('peers_verify_title')) + '">🛡</button>'
        + '<button type="button" class="peers-icon-btn" data-act="peer-session-menu" data-arg-id="' + this.escAttr(id) + '" aria-haspopup="menu" aria-expanded="false" aria-label="' + esc(t('peers_more')) + '">⋯</button>'
        + '</header>';

    if (!conn || (conn.status === 'connecting' && !conn.pubkey)) {
        // Connecting stage: two-step pairing guidance, no fake composer.
        html += '<div class="peers-connecting-stage"><div class="spinner" aria-hidden="true"></div>'
            + '<div class="peers-connecting-title">' + esc(t('peers_connecting_title')) + '</div>'
            + (conn && conn.addr ? '<div class="peers-connecting-addr">' + esc(conn.addr) + '</div>' : '')
            + '<div class="peers-pair-steps"><ol>'
            + '<li>' + esc(t('peers_pair_step1')) + '</li>'
            + '<li>' + esc(t('peers_pair_step2')) + '</li></ol></div>'
            + (this._peerInfo && this._peerInfo.fingerprint
                ? '<button type="button" class="peers-link-btn" data-act="peer-open-verify" data-arg-id="' + this.escAttr(id) + '">'
                    + esc(t('peers_show_local_fp')) + '</button>'
                : '')
            + '</div>';
        section.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(html);
        return;
    }

    // First-pair banner
    if (conn.paired_now) {
        html += '<div class="peers-session-banner">'
            + esc(t('peers_first_pair_banner', { sas: conn.sas || '------' }))
            + '<span class="peers-banner-acts">'
            + '<button type="button" class="peers-link-btn" data-act="peer-open-verify" data-arg-id="' + this.escAttr(id) + '">' + esc(t('peers_verify_btn')) + '</button>'
            + '<button type="button" class="peers-link-btn" data-act="peer-dismiss-pair-banner">' + esc(t('peers_dismiss')) + '</button>'
            + '</span></div>';
    }

    // Transfer tray

    // Timeline
    html += '<div class="peers-timeline" data-peers-slot="timeline" role="log" aria-live="polite"></div>';

    // Closed bar / composer
    if (conn.status === 'closed') {
        html += '<div class="peers-closed-bar"><div class="peers-closed-reason">' + esc(t('peers_disconnected_title'))
            + '</div>'
            + '<div class="peers-closed-actions">'
            + (conn.pubkey ? '<button type="button" class="header-btn action-btn" data-act="peer-connect-paired" data-arg-pubkey="' + this.escAttr(conn.pubkey) + '">' + esc(t('peers_reconnect')) + '</button>' : '')
            + '<button type="button" class="header-btn" data-act="peer-close-session" data-arg-id="' + this.escAttr(id) + '">' + esc(t('peers_close_session')) + '</button>'
            + '</div></div>';
    }
    html += '<footer class="peers-composer"><div class="peers-composer-pending" data-peers-slot="composer-pending" hidden>'
            + esc(t('peers_file_picking')) + '</div>'
            + '<div class="peers-composer-row">'
            + '<textarea class="peers-composer-input" data-peer-id="' + this.escAttr(id) + '" rows="1" placeholder="' + esc(t('peers_text_placeholder')) + '"></textarea>'
            + '<button type="button" class="peers-icon-btn peers-attach-btn" data-act="peer-send-file" data-arg-id="' + this.escAttr(id) + '" title="' + esc(t('peers_send_file')) + '"' + (conn.status === 'ready' ? '' : ' disabled') + '>📎</button>'
            + '<button type="button" class="header-btn action-btn peers-send-btn" data-act="peer-send-text" data-arg-id="' + this.escAttr(id) + '" disabled>' + esc(t('peers_send')) + '</button>'
            + '</div></footer>';

    section.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(html);

    this._patchPeerConnectionStatus();
    this._patchPeerTimeline(id);

    // Restore draft + focus (focus only when the user just entered the view).
    const input = section.querySelector('.peers-composer-input');
    if (input) {
        input.value = this._peerDrafts[id] || '';
        this._resizePeerComposer(input);
        if (this._peerFocusSession === id) {
            this._peerFocusSession = null;
            input.focus();
        }
    }
    }

    _patchPeerConnectionStatus() {
    const id = this._peerActiveSessionId;
    const conn = this._peerConnections[id];
    const sub = this._peerSlot('session-sub');
    if (!conn || !sub) return;
    if (sub.contains(this._peerPopup?.anchor || null)) this._peerClosePopup();
    const state = this._peerDials?.has(conn.pubkey) && conn.status !== 'ready' ? 'connecting' : conn.status;
    sub.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(
        '<span class="peers-status-dot is-' + state + '"></span> ' + this.escHtml(this._peerT(this._peerConnectionStatusKey(state)))
        + (state === 'closed' ? this._peerHelpButton(conn.pubkey || id) : ''));
    }

    _patchPeerTimeline(id) {
    const timeline = document.querySelector('#peersPanel [data-peers-slot="timeline"]');
    if (!timeline) return;
    const t = (key) => this._peerT(key);
    const esc = (value) => this.escHtml(String(value == null ? '' : value));
    const messages = this._peerMessages[id] || [];
    if (!messages.length) {
        timeline.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))('<div class="peers-timeline-empty">' + esc(t('peers_timeline_empty')) + '</div>');
        return;
    }
    const nearBottom = timeline.scrollHeight - timeline.scrollTop - timeline.clientHeight < 40;
    const nodes = messages.map(message => this._renderPeerMessage(id, message));
    timeline.replaceChildren(...nodes);
    this._measurePeerTextClamps();
    if (nearBottom) timeline.scrollTop = timeline.scrollHeight;
    }

    _renderPeerFileMessage(transfer, receivedAt) {
    const node = document.createElement('div');
    node.className = 'peers-file-event';
    const title = this._peerTransferLabel(transfer);
    if (transfer.done === false) {
        const status = this._peerT(transfer.direction === 'out' ? 'peers_file_sending' : 'peers_file_receiving');
        const progress = document.createElement('progress');
        progress.setAttribute('aria-label', status);
        progress.max = transfer.total || 1;
        progress.value = transfer.received || 0;
        node.append(title + ' · ' + status, progress, this._peerFileMeta(transfer, null));
        return node;
    }
    const status = this._peerT(transfer.error ? 'peers_file_failed'
        : transfer.direction === 'out' ? 'peers_file_sent' : 'peers_file_saved');
    if (transfer.direction !== 'in' || !transfer.path || transfer.error) {
        node.textContent = title + ' · ' + status;
        return node;
    }
    node.classList.add('peers-saved-file');
    const summary = document.createElement('button');
    summary.type = 'button';
    summary.className = 'peers-saved-file-name';
    summary.textContent = title + ' · ' + status;
    node.addEventListener('click', event => {
        if (!event.target.closest('.peers-saved-file-actions button')) this._showPeerSavedPath(transfer, receivedAt);
    });
    node.append(summary, this._peerFileMeta(transfer, receivedAt), this._peerSavedFileActions(transfer));
    return node;
    }

    _peerFileMeta(transfer, receivedAt) {
    const meta = document.createElement('div');
    meta.className = 'peers-saved-file-meta';
    if (Number.isFinite(transfer.total)) meta.append(this._peerBytesFmt(transfer.total));
    const date = new Date(receivedAt);
    if (receivedAt > 0 && Number.isFinite(date.getTime())) {
        const time = document.createElement('time');
        time.dateTime = date.toISOString();
        time.textContent = date.toLocaleString(document.documentElement.lang || undefined, {
            dateStyle: 'short', timeStyle: 'medium',
        });
        if (meta.textContent) meta.append(' · ');
        meta.append(time);
    }
    return meta;
    }

    _peerSavedFileActions(transfer, dismiss) {
    const makeButton = (label, onClick) => {
        const button = document.createElement('button');
        button.type = 'button';
        button.className = 'header-btn';
        button.textContent = label;
        button.addEventListener('click', onClick);
        return button;
    };
    const actions = document.createElement('div');
    actions.className = 'peers-saved-file-actions';
    const open = makeButton(this._peerT('peers_file_open'), () => this.peerOpenSavedTransfer(transfer, false));
    const reveal = makeButton(this._peerT('peers_file_open_dir'), () => this.peerOpenSavedTransfer(transfer, true));
    open.disabled = reveal.disabled = !transfer.handle && !transfer.receipt;
    actions.append(open, reveal, makeButton(this._peerT('peers_insert_current_session'), async () => {
        if (!await this.insertFilePath(transfer.path, this.currentSessionId)) return;
        dismiss?.();
        if (this._splitView) this._splitSetSessionsOpen(this._splitView, false);
        else if (this.isNarrowViewport() && !this.sidebarCollapsed) this.toggleSidebar();
    }));
    return actions;
    }

    _showPeerSavedPath(transfer, receivedAt) {
    const dialog = document.createElement('dialog');
    dialog.className = 'modal-content peers-saved-path';
    const heading = document.createElement('h3');
    heading.textContent = this._peerT('peers_file_saved');
    const path = document.createElement('code');
    path.textContent = transfer.path;
    const actions = document.createElement('div');
    actions.className = 'modal-actions';
    const copy = document.createElement('button');
    copy.type = 'button';
    copy.className = 'modal-btn primary';
    copy.textContent = this._peerT('copy');
    copy.addEventListener('click', () => this._peerCopyText(transfer.path, 'peers_path_copied'));
    const close = document.createElement('button');
    close.type = 'button';
    close.className = 'modal-btn';
    close.textContent = this._peerT('close');
    close.addEventListener('click', () => dialog.close());
    actions.append(close, copy);
    dialog.append(heading, path, this._peerFileMeta(transfer, receivedAt),
        this._peerSavedFileActions(transfer, () => dialog.close()), actions);
    dialog.setAttribute('aria-label', heading.textContent);
    document.body.append(dialog);
    const unregister = this._registerPopupEscape?.(dialog, () => dialog.close());
    dialog.addEventListener('close', () => { unregister?.(); dialog.remove(); }, { once: true });
    dialog.showModal();
    }

    _peerHintForError(code) {
    if (/peer closed the connection|connection reset|broken pipe/i.test(code)) return this._peerT('peers_error_connection_closed');
    const map = {
        lan_unreachable: 'peers_error_unreachable',
        invalid_address: 'peers_error_invalid_address',
        invalid_peer_qr: 'peers_error_invalid_qr',
        peer_no_addresses: 'peers_error_no_addresses',
        peer_handshake_closed: 'peers_error_handshake',
        peer_handshake_timeout: 'peers_error_handshake_timeout',
    };
    if (Object.hasOwn(map, code)) return this._peerT(map[code]);
    return this._peerT('peers_error_generic', { message: code });
    }

    _peerConnectionStatusKey(state) {
    return state === 'ready' ? 'peers_connected' : state === 'connecting' ? 'peers_connecting' : 'peers_disconnected';
    }

    _peerHelpButton(key) {
    if (!key) return '';
    return '<button type="button" class="peers-icon-btn peers-status-help" data-act="peer-connection-help" data-arg-key="'
        + this.escAttr(key) + '" aria-expanded="false" aria-label="' + this.escAttr(this._peerT('peers_connection_help')) + '">?</button>';
    }

    peerShowConnectionHelp(anchor) {
    if (this._peerPopup?.anchor === anchor) return this._peerClosePopup();
    const recent = this._peerConnectionErrors?.get(anchor.dataset.argKey);
    const tip = document.createElement('div');
    tip.id = 'peerConnectionDetails';
    tip.className = 'omt-dd-menu peers-connection-help';
    tip.setAttribute('role', 'tooltip');
    const info = document.createElement('p');
    const hint = recent ? this._peerHintForError(recent) : this._peerT('peers_connection_tip');
    info.textContent = recent && hint === this._peerT('peers_error_generic', { message: recent })
        ? this._peerT('peers_connection_tip') : hint;
    tip.append(info);
    if (recent) {
        const details = document.createElement('code');
        details.textContent = recent;
        tip.append(details);
    }
    this._peerShowPopup(tip, anchor);
    }

    _setPeerError(error) {
    this._peerWorkspaceError = error ? this._peerHintForError(String(error?.message || error)) : '';
    this._patchPeerError();
    }

    _patchPeerError() {
    const banner = this._peerSlot('banner');
    if (!banner) return;
    banner.hidden = !this._peerWorkspaceError;
    if (banner.hidden) return;
    const text = document.createElement('span');
    text.textContent = this._peerWorkspaceError;
    const close = document.createElement('button');
    close.type = 'button';
    close.className = 'peers-icon-btn';
    close.dataset.act = 'peer-dismiss-error';
    close.setAttribute('aria-label', this._peerT('peers_dismiss'));
    close.textContent = '×';
    banner.replaceChildren(text, close);
    }

    _refreshPeerPaired() {
    if (typeof this._hostInvoke !== 'function') return Promise.resolve();
    return this._hostInvoke('peer_paired_list')
        .then((list) => {
            this._peerPaired = Array.isArray(list) ? list : [];
            if (this._peerMode === 'workspace') this._patchPeersPairedList();
        })
        .catch(() => {});
    }

    // ---- view switching ----
    peerOpenSession(id) {
    const conn = this._peerConnections[id];
    if (!conn) return;
    // Save the outgoing draft before switching away from the current session.
    if (this._peerActiveSessionId && this._peerActiveSessionId !== id) {
        this._savePeerDraft(this._peerActiveSessionId);
    }
    this._peerActiveSessionId = id;
    this._peerView = 'session';
    this._peerFocusSession = id;
    this._peerUnread = this._peerUnread || {};
    this._peerUnread[id] = 0;
    if (this._peerBubbleConnId === id) this._dismissPeerNotificationBubble();
    this._syncPeerUnreadBadges();
    this._renderPeerSessionView();
    this._loadPeerHistory(id);
    this._patchPeersActiveList();
    }

    _peerTotalUnread() {
    let total = 0;
    for (const count of Object.values(this._peerUnread || {})) {
        const n = Number(count) || 0;
        if (n > 0) total += n;
    }
    return total;
    }

    _syncPeerUnreadBadges() {
    const show = this._peerNotifyBadgeEnabled() && this._peerTotalUnread() > 0;
    const targets = [
        document.getElementById('tabPeers'),
        this._normalWorkspaceButtons?.peers,
        this._splitView?.workspaceButtons?.peers,
    ];
    for (const el of targets) {
        if (el) el.classList.toggle('has-peer-unread-badge', show);
    }
    }

    _isPeerSessionActivelyViewed(connectionId) {
    if (!connectionId || this._peerActiveSessionId !== connectionId || this._peerView !== 'session') return false;
    if (this._activeTab && this._activeTab !== 'peers') return false;
    const settingsView = document.getElementById('settingsView');
    if (settingsView && settingsView.style.display && settingsView.style.display !== 'none') return false;
    if (document.body?.classList?.contains('agent-mode')) return false;
    if (this._splitView?.sessionsWindow) {
        return !this._splitView.sessionsWindow.hidden;
    }
    if (typeof this.isNarrowViewport === 'function' && this.isNarrowViewport() && this.sidebarCollapsed) {
        return false;
    }
    return true;
    }

    _dismissPeerNotificationBubble() {
    if (this._peerBubbleTimer) {
        clearTimeout(this._peerBubbleTimer);
        this._peerBubbleTimer = null;
    }
    this._peerBubbleConnId = null;
    document.getElementById('omtPeerNotifBubble')?.remove();
    }

    async _notifyPeerBubbleMuted() {
    const title = this._peerT('peers_notify_muted_title');
    const body = this._peerT('peers_notify_muted_body');
    if (typeof this.showConfirm === 'function' && typeof this.openSettingsTab === 'function') {
        const goSettings = await this.showConfirm(
            title,
            body,
            this._peerT('peers_notify_open_settings'),
            this._peerT('peers_dismiss'),
        );
        if (goSettings) this.openSettingsTab('network');
        return;
    }
    if (typeof this.showMessage === 'function') {
        await this.showMessage(title, body, 'info');
        return;
    }
    this.showToast?.(body, 5000);
    }

    _openPeerSessionFromNotification(connectionId) {
    this._dismissPeerNotificationBubble();
    const settingsView = document.getElementById('settingsView');
    if (settingsView && settingsView.style.display && settingsView.style.display !== 'none') {
        this.toggleSettings?.(true);
    }
    if (document.body?.classList?.contains('agent-mode')) {
        this.switchAgentView?.(false);
    }
    if (typeof this.switchTab === 'function') {
        this.switchTab('peers');
    } else {
        this.openPeersTab?.();
    }
    if (this._splitView?.sessionsWindow?.hidden) {
        this._splitSetSessionsOpen?.(this._splitView, true);
    } else if (this.sidebarCollapsed && typeof this.toggleSidebar === 'function') {
        this.toggleSidebar();
    }
    if (connectionId && this._peerConnections?.[connectionId]) {
        this.peerOpenSession(connectionId);
    }
    }

    _showPeerNotificationBubble(connectionId, previewText) {
    if (!this._peerNotifyBubbleEnabled() || !document.body) return;
    this._dismissPeerNotificationBubble();
    const conn = this._peerConnections?.[connectionId];
    const sender = conn?.name || conn?.addr || this._peerT('peers_local_device');
    const preview = String(previewText || '').trim().replace(/\s+/g, ' ');
    const el = document.createElement('div');
    el.id = 'omtPeerNotifBubble';
    el.className = 'omt-peer-bubble';
    el.setAttribute('role', 'status');
    el.setAttribute('aria-live', 'polite');

    const head = document.createElement('div');
    head.className = 'omt-peer-bubble-head';
    const title = document.createElement('span');
    title.className = 'omt-peer-bubble-sender';
    title.textContent = sender;
    const closeBtn = document.createElement('button');
    closeBtn.type = 'button';
    closeBtn.className = 'omt-peer-bubble-close';
    closeBtn.setAttribute('aria-label', this._peerT('close'));
    closeBtn.textContent = '×';
    closeBtn.addEventListener('click', (ev) => {
        ev.stopPropagation();
        this._dismissPeerNotificationBubble();
    });
    head.append(title, closeBtn);

    const body = document.createElement('div');
    body.className = 'omt-peer-bubble-body';
    body.textContent = preview.length > 100 ? preview.slice(0, 97) + '…' : preview;

    const actions = document.createElement('div');
    actions.className = 'omt-peer-bubble-actions';
    const openBtn = document.createElement('button');
    openBtn.type = 'button';
    openBtn.className = 'omt-peer-bubble-open';
    openBtn.textContent = this._peerT('peers_open_session');
    openBtn.addEventListener('click', (ev) => {
        ev.stopPropagation();
        this._openPeerSessionFromNotification(connectionId);
    });
    const muteBtn = document.createElement('button');
    muteBtn.type = 'button';
    muteBtn.className = 'omt-peer-bubble-mute';
    muteBtn.textContent = this._peerT('peers_notify_mute_bubble');
    muteBtn.addEventListener('click', (ev) => {
        ev.stopPropagation();
        this.peerSetNotifyBubble(false);
        void this._notifyPeerBubbleMuted();
    });
    actions.append(openBtn, muteBtn);

    el.append(head, body, actions);
    el.addEventListener('click', () => this._openPeerSessionFromNotification(connectionId));

    const arm = () => {
        if (this._peerBubbleTimer) clearTimeout(this._peerBubbleTimer);
        this._peerBubbleTimer = setTimeout(() => this._dismissPeerNotificationBubble(), 8000);
    };
    el.addEventListener('mouseenter', () => {
        if (this._peerBubbleTimer) { clearTimeout(this._peerBubbleTimer); this._peerBubbleTimer = null; }
    });
    el.addEventListener('mouseleave', arm);
    this._peerBubbleConnId = connectionId;
    document.body.appendChild(el);
    arm();
    }

    peerOpenHistory(pubkey) {
    const record = this._peerPaired?.find(peer => peer.pubkey === pubkey);
    if (!record) return;
    const conn = this._peerReadyConnection(pubkey) || Object.values(this._peerConnections).find(item => item.pubkey === pubkey);
    const id = conn?.id || 'saved-' + pubkey;
    this._peerConnections[id] ??= { id, pubkey, name: record.name, fingerprint: record.fingerprint, status: 'closed' };
    this.peerOpenSession(id);
    }

    peerBackToRoster() {
    if (this._peerActiveSessionId) this._savePeerDraft(this._peerActiveSessionId);
    this._peerActiveSessionId = null;
    this._peerView = 'roster';
    this._renderPeerSessionView();
    }

    peerCloseEndedSession(id) {
    delete this._peerConnections[id];
    delete this._peerMessages[id];
    delete this._peerDrafts[id];
    this._peerActiveSessionId = null;
    this._peerView = 'roster';
    this._renderPeerSessionView();
    this._patchPeersActiveList();
    }

    _savePeerDraft(id) {
    const input = document.querySelector('#peersPanel [data-peer-id="' + id + '"]');
    if (input) this._peerDrafts[id] = input.value;
    }

    _peerHistoryScope(id) {
    const { profile_id, server_id, user_id } = this._peerInfo || {};
    const pubkey = this._peerConnections[id]?.pubkey;
    return profile_id && server_id && user_id && pubkey
        ? JSON.stringify([profile_id, server_id, user_id, pubkey]) : null;
    }

    async _peerHistoryRequest(mode, run) {
    if (!globalThis.indexedDB) throw new Error('IndexedDB unavailable');
    this._peerHistoryDb ??= new Promise((resolve, reject) => {
        const request = indexedDB.open('omt-peer-history', 1);
        request.onupgradeneeded = () => request.result.createObjectStore('messages', { keyPath: ['scope', 'id'] });
        request.onsuccess = () => resolve(request.result);
        request.onerror = () => reject(request.error);
    }).catch(error => {
        this._peerHistoryDb = null;
        throw error;
    });
    const db = await this._peerHistoryDb;
    return new Promise((resolve, reject) => {
        const transaction = db.transaction('messages', mode);
        const result = run(transaction.objectStore('messages'));
        transaction.oncomplete = () => resolve(result.result);
        transaction.onabort = () => reject(transaction.error || result.error);
    });
    }

    _peerHistoryRange(scope) {
    return IDBKeyRange.bound([scope], [scope, []]);
    }

    _persistPeerMessage(id, message, create = false) {
    const scope = this._peerHistoryScope(id);
    if (!this._peerMessages[id]?.includes(message)) return;
    if (!scope) {
        if (create) message.pendingHistory = true;
        return;
    }
    delete message.pendingHistory;
    const { text, time, addedAt, from, delivered, error, file } = message;
    const record = { scope, id: message.id, text, time, addedAt, from, delivered, error, file };
    void this._peerHistoryRequest('readwrite', store => {
        if (create) return store.put(record);
        const existing = store.get([scope, record.id]);
        existing.onsuccess = () => { if (existing.result) store.put(record); };
        return existing;
    }).catch(() => this._warnPeerHistory());
    }

    _warnPeerHistory() {
    if (this._peerHistoryWarned) return;
    this._peerHistoryWarned = true;
    this._showPeersToast(this._peerT('peers_history_unavailable'));
    }

    async _loadPeerHistory(id) {
    const scope = this._peerHistoryScope(id);
    if (!scope || !globalThis.indexedDB) return;
    const sequence = this._peerHistoryClearSequence;
    try {
        const records = await this._peerHistoryRequest('readonly', store => store.getAll(this._peerHistoryRange(scope)));
        if (scope !== this._peerHistoryScope(id) || sequence !== this._peerHistoryClearSequence) return;
        const messages = this._peerMessages[id] ||= [];
        const known = new Set(messages.map(msg => msg.id));
        for (const record of records) {
            if (known.has(record.id)) continue;
            if (record.from === 'me' && !record.delivered && !record.error) record.error = this._peerT('peers_text_unconfirmed');
            messages.push(record);
        }
        messages.sort((a, b) => a.addedAt - b.addedAt);
        if (this._peerActiveSessionId === id) this._patchPeerTimeline(id);
    } catch (_) {
        this._warnPeerHistory();
    }
    }

    // ---- retry / drawer / section toggles ----
    peerRetryStart() {
    this._peerStarting = false;
    this._setPeerMode('loading');
    this.openPeersTab();
    }

    peerToggleLocal() {
    const drawer = this._peerSlot('local-drawer');
    if (!drawer) return;
    const show = drawer.hidden;
    drawer.hidden = !show;
    const pill = document.querySelector('#peersPanel [data-act="peer-toggle-local"]');
    if (pill) pill.setAttribute('aria-expanded', show ? 'true' : 'false');
    }

    peerTogglePaired() {
    this._peerPairedCollapsed = !this._peerPairedCollapsed;
    this._patchPeersPairedList();
    }

    peerDismissPairBanner() {
    const id = this._peerActiveSessionId;
    const conn = id && this._peerConnections[id];
    if (conn) conn.paired_now = false;
    this._renderPeerSessionView();
    }

    peerCancelConnectModal() {
    const overlay = document.querySelector('[data-peer-connect-modal]');
    overlay?._peerCloseChoices?.();
    overlay?._peerUnregisterEscape?.();
    overlay?.remove();
    }

    peerCloseVerifyModal() {
    const overlay = document.querySelector('[data-peer-verify-modal]');
    overlay?._peerUnregisterEscape?.();
    overlay?.remove();
    }

    async peerOpenConnectModal() {
    const workspace = document.querySelector('#peersPanel .peers-workspace');
    if (!workspace || workspace.querySelector('[data-peer-connect-modal]')) return;
    this._setPeerError();
    const t = (key) => this.escHtml(this._peerT(key));
    const overlay = document.createElement('div');
    overlay.className = 'peers-connect-overlay';
    overlay.setAttribute('data-peer-connect-modal', '');
    overlay.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(
        '<section class="peers-connect-card" role="dialog" aria-labelledby="peerConnectTitle">'
        + '<header><h2 id="peerConnectTitle">' + t('peers_connect') + '</h2>'
        + '<button type="button" class="peers-icon-btn" data-act="peer-connect-modal-cancel" aria-label="' + t('close') + '">×</button></header>'
        + '<div class="peers-connect-qr" data-peer-connect-qr></div>'
        + '<button type="button" class="header-btn peers-scan-button" data-act="peer-scan-qr">' + t('peers_scan_qr') + '</button>'
        + '<form class="peers-connect-form" novalidate>'
        + '<label class="peers-connect-ip">IP<input name="ip" type="text" autocapitalize="off" autocomplete="off" spellcheck="false" placeholder="' + t('peers_ip_optional') + '" aria-controls="peerConnectChoices" aria-expanded="false"></label>'
        + '<label>' + t('peers_port') + '<input name="port" type="text" inputmode="numeric" autocomplete="off" placeholder="—" maxlength="5"></label>'
        + '<button type="submit" class="header-btn action-btn peers-connect-submit" title="' + t('peers_connect') + '" aria-label="' + t('peers_connect') + '">→</button>'
        + '</form><div class="peers-connect-error" role="status"></div></section>');
    workspace.appendChild(overlay);
    overlay._peerUnregisterEscape = this._registerPopupEscape?.(overlay, () => this.peerCancelConnectModal());
    const form = overlay.querySelector('form');
    const ip = form.elements.ip;
    const choices = document.createElement('div');
    choices.id = 'peerConnectChoices';
    choices.className = 'omt-dd-menu peers-ip-choices';
    const showChoices = (show) => {
        if (show && choices.childElementCount && overlay.isConnected) {
            if (this._peerRestoringPopupFocus) return;
            if (!choices.isConnected) this._peerShowPopup(choices, ip, { alignEnd: false, maxHeight: 176 });
        } else if (this._peerPopup?.element === choices) {
            this._peerClosePopup();
        }
    };
    overlay._peerCloseChoices = () => showChoices(false);
    ip.addEventListener('focus', () => showChoices(true));
    ip.addEventListener('click', () => showChoices(true));
    form.addEventListener('focusout', (event) => {
        if (!choices.contains(event.relatedTarget) && event.relatedTarget !== ip) showChoices(false);
    });
    choices.addEventListener('focusout', (event) => {
        if (!choices.contains(event.relatedTarget) && event.relatedTarget !== ip) showChoices(false);
    });
    choices.addEventListener('pointerdown', (event) => {
        if (event.target.closest('button')) event.preventDefault();
    });
    ip.addEventListener('keydown', (event) => {
        if (event.key !== 'ArrowDown' || !choices.childElementCount) return;
        event.preventDefault();
        showChoices(true);
        choices.firstElementChild.focus();
    });
    form.addEventListener('submit', (event) => {
        event.preventDefault();
        this.peerSubmitConnectModal();
    });
    overlay.querySelector('[data-act="peer-connect-modal-cancel"]').focus();

    let info = this._peerInfo;
    try {
        info = await this._hostInvoke('peer_local_info');
    } catch (error) {
        overlay.querySelector('.peers-connect-error').textContent = this._peerHintForError(String(error?.message || error));
    }
    if (!overlay.isConnected) return;
    const addrs = [...new Set(info?.listen_addrs || [])];
    const qrBox = overlay.querySelector('[data-peer-connect-qr]');
    if (addrs.length && /^[0-9a-f]{64}$/i.test(info.pubkey || '')) {
        try {
            const generator = globalThis.__omtQRCode?.default || globalThis.__omtQRCode;
            const qr = generator(0, 'M');
            qr.addData(JSON.stringify({ omt_peer: 1, addrs, pubkey: info.pubkey }));
            qr.make();
            const img = document.createElement('img');
            img.src = qr.createDataURL(4, 16);
            img.alt = this._peerT('peers_share_qr');
            const label = document.createElement('div');
            label.textContent = img.alt;
            qrBox.append(img, label);
        } catch (error) {
            qrBox.textContent = this._peerT('peers_qr_unavailable');
        }
    } else {
        qrBox.textContent = this._peerT(addrs.length ? 'peers_qr_unavailable' : 'peers_qr_no_addresses');
    }
    for (const endpoint of addrs) {
        const separator = endpoint.lastIndexOf(':');
        const address = endpoint.slice(0, separator).replace(/^\[|\]$/g, '');
        const option = document.createElement('button');
        option.type = 'button';
        option.textContent = endpoint;
        option.addEventListener('click', () => {
            ip.value = address;
            form.elements.port.focus();
            showChoices(false);
        });
        choices.append(option);
    }
    if (document.activeElement === ip) showChoices(true);
    }

    async peerSubmitConnectModal() {
    const overlay = document.querySelector('[data-peer-connect-modal]');
    if (!overlay) return;
    const form = overlay.querySelector('form');
    const ip = form.elements.ip.value.trim();
    const port = form.elements.port.value.trim();
    if (!/^\d{1,5}$/.test(port) || Number(port) < 1 || Number(port) > 65535) {
        overlay.querySelector('.peers-connect-error').textContent = this._peerT('peers_error_invalid_port');
        form.elements.port.focus();
        return;
    }
    const host = ip.includes(':') && !ip.startsWith('[') ? '[' + ip + ']' : ip;
    await this._submitPeerConnectForm(overlay, ip ? { addr: host + ':' + port } : { port: Number(port) });
    }

    async _submitPeerConnectForm(overlay, args) {
    const submit = overlay.querySelector('.peers-connect-submit');
    if (submit.disabled) return;
    submit.disabled = true;
    try {
        await this._hostInvoke('peer_connect', args);
        if (overlay.isConnected) this.peerCancelConnectModal();
    } catch (error) {
        overlay.querySelector('.peers-connect-error').textContent = this._peerHintForError(String(error?.message || error));
    } finally {
        submit.disabled = false;
    }
    }

    async peerScanQr() {
    const overlay = document.querySelector('[data-peer-connect-modal]');
    if (!overlay || this._peerScanning) return;
    const errorEl = overlay.querySelector('.peers-connect-error');
    errorEl.textContent = '';
    const invoke = this._hostInvoke;
    this._peerScanning = true;
    let camera;
    try {
        let content;
        if (this._shellInfo?.mobile_shell) {
            const { camera: permission } = await invoke('plugin:barcode-scanner|request_permissions');
            if (permission !== 'granted') throw new Error(this._peerT('peers_camera_permission'));
            if (!overlay.isConnected) return;
            camera = document.createElement('div');
            camera.className = 'peers-camera';
            camera.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(
                '<div class="peers-camera-frame"></div><button type="button" class="modal-btn" data-act="peer-cancel-scan">'
                + this.escHtml(this._peerT('cancel')) + '</button>');
            document.body.appendChild(camera);
            document.documentElement.classList.add('peers-camera-active');
            camera._peerUnregisterEscape = this._registerPopupEscape?.(camera, () => this.peerCancelScan());
            camera.querySelector('button').focus();
            ({ content } = await invoke('plugin:barcode-scanner|scan', { windowed: true, formats: ['QR_CODE'] }));
        } else {
            const input = document.createElement('input');
            input.type = 'file';
            input.accept = 'image/*';
            input.hidden = true;
            overlay.appendChild(input);
            try {
                const file = await new Promise(resolve => {
                    input.addEventListener('change', () => resolve(input.files?.[0]), { once: true });
                    input.addEventListener('cancel', () => resolve(null), { once: true });
                    input.click();
                });
                if (!file) return;
                content = await this._decodeAuthorizePubkeyImage(file, window.__omtAuthorizePubkey);
            } finally {
                input.remove();
            }
        }
        if (!overlay.isConnected) return;
        let payload;
        try { payload = JSON.parse(content); } catch (_) {}
        if (payload?.omt_peer !== 1 || !Array.isArray(payload.addrs) || !payload.addrs.length
            || payload.addrs.length > 64 || payload.addrs.some(addr => typeof addr !== 'string')
            || !/^[0-9a-f]{64}$/i.test(payload.pubkey || '')) {
            throw new Error('invalid_peer_qr');
        }
        await this._submitPeerConnectForm(overlay, {
            addrs: payload.addrs, peerPubkey: payload.pubkey,
        });
    } catch (error) {
        const message = String(error?.message || error);
        if (message.toLowerCase() !== 'cancelled') errorEl.textContent = this._peerHintForError(message);
    } finally {
        camera?._peerUnregisterEscape?.();
        camera?.remove();
        document.documentElement.classList.remove('peers-camera-active');
        this._peerScanning = false;
    }
    }

    peerCancelScan() {
    return this._hostInvoke('plugin:barcode-scanner|cancel').catch(error => this._setPeerError(error));
    }

    peerOpenVerifyModal(id) {
    const conn = this._peerConnections[id];
    const t = (key, vars) => this._peerT(key, vars);
    const esc = (value) => this.escHtml(String(value == null ? '' : value));
    const sas = (conn && conn.sas) || '------';
    const remoteFp = (conn && conn.fingerprint) || '';
    const localFp = (this._peerInfo && this._peerInfo.fingerprint) || '';
    const overlay = document.createElement('div');
    overlay.className = 'modal-overlay';
    overlay.setAttribute('data-peer-verify-modal', '');
    overlay.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(
        '<div class="modal-content">'
        + '<div class="modal-title">' + esc(t('peers_verify_title')) + '</div>'
        + '<div class="peers-sas-box"><span class="peers-sas">' + esc(sas.replace(/(\d{3})(?=\d)/g, '$1 ')) + '</span>'
        + '<div class="peers-sas-note">' + esc(t('peers_sas_note')) + '</div></div>'
        + '<div class="peers-fp-block"><div class="peers-fp-head">' + esc(t('peers_fp_remote')) + '</div>'
        + '<pre class="peers-fingerprint">' + esc(this._peerGroupFingerprint(remoteFp)) + '</pre>'
        + '<button type="button" class="peers-mini-copy" data-act="peer-copy-fp" data-arg-fp="' + this.escAttr(remoteFp) + '">' + esc(t('peers_copy_fp')) + '</button></div>'
        + '<div class="peers-fp-block"><div class="peers-fp-head">' + esc(t('peers_fp_local')) + '</div>'
        + '<pre class="peers-fingerprint">' + esc(this._peerGroupFingerprint(localFp)) + '</pre>'
        + '<button type="button" class="peers-mini-copy" data-act="peer-copy-fp" data-arg-fp="' + this.escAttr(localFp) + '">' + esc(t('peers_copy_fp')) + '</button></div>'
        + '<div class="modal-actions"><button type="button" class="modal-btn primary" data-act="peer-verify-modal-close">' + esc(this.t('close')) + '</button></div>'
        + '</div>');
    document.body.appendChild(overlay);
    overlay._peerUnregisterEscape = this._registerPopupEscape?.(overlay, () => this.peerCloseVerifyModal());
    }

    peerOpenPairedMenu(pubkey, anchor) {
    const peer = (this._peerPaired || []).find((p) => p.pubkey === pubkey);
    if (!peer) return;
    const t = (key) => this._peerT(key);
    this._openPeerMenu([
        { act: 'peer-open-history', arg: { pubkey }, label: t('peers_history') },
        { act: 'peer-copy-fp', arg: { fp: peer.fingerprint }, label: t('peers_copy_fp') },
        { sep: true },
        { act: 'peer-unpair', arg: { pubkey: pubkey }, label: t('peers_unpair'), danger: true },
    ], anchor);
    }

    peerOpenSessionMenu(id, anchor) {
    const conn = this._peerConnections[id];
    if (!conn) return;
    const t = (key) => this._peerT(key);
    const peer = this._peerPaired?.find(item => item.pubkey === conn.pubkey);
    this._openPeerMenu([
        { act: 'peer-open-verify', arg: { id: id }, label: t('peers_verify_title') },
        ...(peer ? [{
            act: 'peer-toggle-auto-receive', arg: { pubkey: peer.pubkey },
            label: t('peers_auto_receive'), checked: peer.auto_receive === true,
        }] : []),
        { act: 'peer-clear-messages', arg: { id: id }, label: t('peers_clear_messages') },
        { sep: true },
        ...(conn.status === 'ready' ? [{ act: 'peer-disconnect', arg: { id }, label: t('peers_disconnect'), danger: true }] : []),
    ], anchor);
    }

    _openPeerMenu(items, anchor) {
    if (this._peerPopup?.anchor === anchor) return this._peerClosePopup();
    const menu = document.createElement('div');
    menu.className = 'omt-dd-menu peers-action-menu';
    menu.setAttribute('role', 'menu');
    menu.setAttribute('aria-label', this._peerT('peers_more'));
    for (const item of items) {
        const row = document.createElement(item.sep ? 'div' : 'button');
        if (item.sep) row.setAttribute('role', 'separator');
        else {
            row.type = 'button';
            row.className = 'peers-menu-row';
            row.classList.toggle('danger', !!item.danger);
            row.setAttribute('role', item.checked === undefined ? 'menuitem' : 'menuitemcheckbox');
            if (item.checked !== undefined) row.setAttribute('aria-checked', String(item.checked));
            row.textContent = item.label;
            row.dataset.act = item.act;
            for (const [key, value] of Object.entries(item.arg || {})) row.setAttribute('data-arg-' + key, value);
            row.addEventListener('click', () => this._peerClosePopup(true));
        }
        menu.append(row);
    }
    this._peerShowPopup(menu, anchor);
    menu.querySelector('button')?.focus({ preventScroll: true });
    }

    _peerShowPopup(element, anchor, options = {}) {
    this._peerClosePopup();
    window.__omtDropdowns.closeAll();
    const listeners = new AbortController();
    this._peerPopup = { element, anchor, listeners };
    document.body.append(element);
    anchor.setAttribute('aria-expanded', 'true');
    if (element.getAttribute('role') === 'tooltip') anchor.setAttribute('aria-describedby', element.id);
    const place = () => {
        if (!anchor.isConnected || !anchor.getClientRects().length) return this._peerClosePopup();
        window.__omtDropdowns.placeMenu(element, anchor, { alignEnd: true, maxHeight: 280, ...options });
    };
    place();
    if (!this._peerPopup) return;
    this._peerPopup.unregister = this._registerPopupEscape?.(element, () => this._peerClosePopup(true));
    const opts = { signal: listeners.signal };
    document.addEventListener('pointerdown', (event) => {
        if (!element.contains(event.target) && !anchor.contains(event.target)) this._peerClosePopup();
    }, { ...opts, capture: true });
    document.addEventListener('scroll', (event) => {
        const target = event.target;
        if (element.contains(target)) return;
        if (target && target !== document && target !== window
            && typeof target.contains === 'function' && !target.contains(anchor)) {
            return;
        }
        place();
    }, { ...opts, capture: true });
    window.addEventListener('resize', place, opts);
    window.visualViewport?.addEventListener('resize', place, opts);
    window.visualViewport?.addEventListener('scroll', place, opts);
    element.addEventListener('keydown', (event) => {
        if (!['ArrowDown', 'ArrowUp', 'Home', 'End'].includes(event.key)) return;
        const rows = [...element.querySelectorAll('button:not(:disabled)')];
        if (!rows.length) return;
        event.preventDefault();
        const current = rows.indexOf(document.activeElement);
        const next = event.key === 'Home' ? 0 : event.key === 'End' ? rows.length - 1
            : (current + rows.length + (event.key === 'ArrowDown' ? 1 : -1)) % rows.length;
        rows[next]?.focus();
    }, opts);
    }

    _peerClosePopup(focus = false) {
    const popup = this._peerPopup;
    if (!popup) return;
    this._peerPopup = null;
    popup.listeners.abort();
    popup.unregister?.();
    popup.element.remove();
    popup.anchor.setAttribute('aria-expanded', 'false');
    if (popup.element.getAttribute('role') === 'tooltip') popup.anchor.removeAttribute('aria-describedby');
    if (focus) {
        this._peerRestoringPopupFocus = true;
        popup.anchor.focus({ preventScroll: true });
        this._peerRestoringPopupFocus = false;
    }
    }

    // ---- connection / send / file actions ----
    async peerConnectLan(instance) {
    const entry = this._peerDiscovery?.[instance];
    if (!entry?.addrs?.length) {
        this._setPeerError('peer_no_addresses');
        return;
    }
    const addrs = entry.addrs.map(ip => (ip.includes(':') ? '[' + ip + ']' : ip) + ':' + entry.port);
    const active = Object.values(this._peerConnections).find(conn => addrs.includes(conn.addr) && conn.status === 'ready');
    if (active) return this.peerOpenSession(active.id);
    this._peerLanDials ??= new Map();
    if (this._peerLanDials.has(instance)) return;
    const attempt = {};
    this._peerLanDials.set(instance, attempt);
    this._setPeerError();
    this._patchPeersLanList();
    try {
        const id = await this._peerInvoke('peer_connect', { addr: addrs[0], addrs });
        if (this._peerLanDials.get(instance) !== attempt) return;
        attempt.id = this._peerDialAliases?.get(id) || id;
        const error = this._peerDialErrors?.get(attempt.id);
        if (error || this._peerConnections[attempt.id]?.status === 'ready') this._finishPeerLanDial(attempt.id, error);
    } catch (error) {
        if (this._peerLanDials.get(instance) !== attempt) return;
        this._peerLanDials.delete(instance);
        this._setPeerError(error);
        this._patchPeersLanList();
    }
    }

    _finishPeerLanDial(id, error) {
    const dial = id && [...(this._peerLanDials || [])].find(([, attempt]) => attempt.id === id);
    if (!dial) return;
    this._peerLanDials.delete(dial[0]);
    if (error) this._setPeerError(error);
    this._patchPeersLanList();
    }

    peerConnectPaired(pubkey) {
    void this._dialPeer(pubkey);
    }

    _peerReadyConnection(pubkey) {
    return pubkey && Object.values(this._peerConnections).find(conn => conn.pubkey === pubkey && conn.status === 'ready');
    }

    _pumpPeerReconnects(retryMissing = false) {
    if (!this._peerOnlineEnabled() || this._mobilePaused || this._peerMode !== 'workspace' || !this._peerAttempted) return;
    if (retryMissing) {
        for (const peer of this._peerPaired) {
            if (this._peerConnectionErrors?.get(peer.pubkey) === 'peer_no_addresses') this._peerAttempted.delete(peer.pubkey);
        }
    }
    for (const { pubkey } of this._peerPaired) {
        if ((this._peerDials?.size || 0) >= 2) break;
        if (this._peerAttempted.has(pubkey) || this._peerReadyConnection(pubkey)) continue;
        this._peerAttempted.add(pubkey);
        void this._dialPeer(pubkey);
    }
    }

    _dialPeer(pubkey) {
    if (!pubkey || this._peerReadyConnection(pubkey)) return;
    this._peerDials ??= new Map();
    if (this._peerDials.has(pubkey)) return;
    const recovery = this._peerAutoReconnect?.get(pubkey);
    if (recovery) {
        clearTimeout(recovery.timer);
        recovery.timer = null;
    }
    this._peerAttempted?.add(pubkey);
    const attempt = {};
    this._peerDials.set(pubkey, attempt);
    this._patchPeersPairedList();
    this._patchPeerConnectionStatus();
    return this._peerInvoke('peer_connect_paired', { peer_pubkey: pubkey })
        .then(id => {
            if (this._peerDials.get(pubkey) !== attempt) return;
            attempt.id = this._peerDialAliases?.get(id) || id;
            const error = this._peerDialErrors?.get(attempt.id);
            if (error || this._peerReadyConnection(pubkey)) this._finishPeerDial(pubkey, error);
        })
        .catch(error => {
            if (this._peerDials.get(pubkey) === attempt) this._finishPeerDial(pubkey, String(error?.message || error));
        });
    }

    _finishPeerDial(pubkey, error) {
    if (!this._peerDials?.delete(pubkey)) return;
    this._peerConnectionErrors ??= new Map();
    if (error && !this._peerReadyConnection(pubkey)) this._peerConnectionErrors.set(pubkey, error);
    else this._peerConnectionErrors.delete(pubkey);
    if (this._peerShouldRetryConnection(error)) this._schedulePeerReconnect(pubkey);
    else this._cancelPeerReconnect(pubkey);
    this._patchPeersPairedList();
    this._patchPeerConnectionStatus();
    this._pumpPeerReconnects();
    }

    _peerShouldRetryConnection(error) {
    return /^(lan_unreachable|peer_no_addresses|peer_handshake_(closed|timeout)|too_many_pending_handshakes|idle timeout|certificate expired|io error:)|connection reset|broken pipe/i.test(error || '');
    }

    _schedulePeerReconnect(pubkey) {
    if (!pubkey || !this._peerOnlineEnabled() || this._mobilePaused || this._peerMode !== 'workspace' || !this._peerAttempted
        || this._peerReadyConnection(pubkey) || this._peerDials?.has(pubkey)) return;
    this._peerAutoReconnect ??= new Map();
    const recovery = this._peerAutoReconnect.get(pubkey) || { attempts: 0, timer: null };
    if (recovery.timer !== null) return;
    this._peerAutoReconnect.set(pubkey, recovery);
    const delay = Math.min(30000, 1000 * 2 ** Math.min(recovery.attempts, 5));
    recovery.timer = setTimeout(() => {
        recovery.timer = null;
        if (!this._peerOnlineEnabled() || this._mobilePaused || this._peerMode !== 'workspace' || this._peerReadyConnection(pubkey)) {
            this._cancelPeerReconnect(pubkey);
            return;
        }
        if ((this._peerDials?.size || 0) >= 2) {
            this._schedulePeerReconnect(pubkey);
            return;
        }
        recovery.attempts += 1;
        void this._dialPeer(pubkey);
    }, delay);
    }

    _cancelPeerReconnect(pubkey) {
    const recovery = this._peerAutoReconnect?.get(pubkey);
    if (!recovery) return;
    clearTimeout(recovery.timer);
    this._peerAutoReconnect.delete(pubkey);
    }

    _cancelAllPeerReconnects() {
    if (this._peerKeepaliveTimer) {
        clearInterval(this._peerKeepaliveTimer);
        this._peerKeepaliveTimer = null;
    }
    if (!this._peerAutoReconnect) return;
    for (const recovery of this._peerAutoReconnect.values()) {
        if (recovery?.timer != null) clearTimeout(recovery.timer);
    }
    this._peerAutoReconnect.clear();
    }

    _canSendTextToPeer() {
    return Boolean(this._shellInfo?.peer_transfer === true
        && this._shellInfo?.peer_local === true
        && typeof this._hostInvoke === 'function');
    }

    _notifyPeerQuickSendWaiters(pubkey, connId, error = null) {
    const waiters = this._peerQuickSendWaiters;
    if (!waiters || !waiters.size) return;
    for (const waiter of Array.from(waiters)) {
        if (pubkey && waiter.pubkey && waiter.pubkey !== pubkey) continue;
        waiters.delete(waiter);
        clearTimeout(waiter.timer);
        if (error) waiter.reject(new Error(error));
        else waiter.resolve(connId);
    }
    }

    _waitForPeerReady(pubkey, timeoutMs = 10000) {
    const existing = this._peerReadyConnection(pubkey);
    if (existing) return Promise.resolve(existing.id);
    return new Promise((resolve, reject) => {
        const waiters = this._peerQuickSendWaiters ||= new Set();
        const waiter = { pubkey, resolve, reject, timer: null };
        waiter.timer = setTimeout(() => {
            waiters.delete(waiter);
            reject(new Error('timeout'));
        }, timeoutMs);
        waiters.add(waiter);
    });
    }

    _dispatchQuickPeerText(connectionId, text, peerName) {
    const message = {
        id: 'out-' + crypto.randomUUID(),
        from: 'me',
        text,
        time: this._peerMsgTime(),
        addedAt: Date.now(),
    };
    const list = this._peerMessages[connectionId] ||= [];
    list.push(message);
    this._persistPeerMessage(connectionId, message, true);
    if (this._peerActiveSessionId === connectionId) {
        this._appendPeerMessageDom(connectionId, message);
    }
    void this._sendPeerMessage(connectionId, message, connectionId);
    this.showToast?.(this._peerT('peer_quick_send_sent', { name: peerName || connectionId }), 2600);
    }

    showSendTextToPeerDialog(rawText) {
    const text = String(rawText ?? '');
    if (!text.trim() || !this._canSendTextToPeer()) return;
    this._bindPeerRuntime();
    document.getElementById('peerQuickSendModal')?.remove();
    this._peerQuickSendEscUnreg?.();
    this._peerQuickSendEscUnreg = null;

    const overlay = document.createElement('div');
    overlay.id = 'peerQuickSendModal';
    overlay.className = 'modal-overlay peer-quick-send-overlay';
    overlay.style.display = 'flex';

    const dialog = document.createElement('div');
    dialog.className = 'modal-content peer-quick-send-dialog';
    dialog.setAttribute('role', 'dialog');
    dialog.setAttribute('aria-modal', 'true');
    dialog.setAttribute('aria-label', this._peerT('peer_quick_send_title'));

    const header = document.createElement('div');
    header.className = 'peer-quick-send-header';
    const title = document.createElement('h3');
    title.className = 'modal-title';
    title.textContent = this._peerT('peer_quick_send_title');
    const closeBtn = document.createElement('button');
    closeBtn.type = 'button';
    closeBtn.className = 'peer-quick-send-close';
    closeBtn.setAttribute('aria-label', this._peerT('cancel'));
    closeBtn.textContent = '×';
    header.append(title, closeBtn);

    const preview = document.createElement('div');
    preview.className = 'peer-quick-send-preview';
    preview.textContent = text;
    preview.title = text;

    const body = document.createElement('div');
    body.className = 'peer-quick-send-list';

    const errBox = document.createElement('div');
    errBox.className = 'modal-error peer-quick-send-error';
    errBox.hidden = true;

    dialog.append(header, preview, body, errBox);
    overlay.appendChild(dialog);
    document.body.appendChild(overlay);

    let sendingPubkey = null;
    const close = () => {
        if (this._peerQuickSendRefresh === renderList) this._peerQuickSendRefresh = null;
        this._peerQuickSendEscUnreg?.();
        this._peerQuickSendEscUnreg = null;
        overlay.remove();
    };
    closeBtn.addEventListener('click', close);
    overlay.addEventListener('click', (ev) => {
        if (ev.target === overlay) close();
    });
    this._peerQuickSendEscUnreg = this._registerPopupEscape?.(overlay, close) || null;

    const renderList = () => {
        if (!overlay.isConnected) return;
        body.textContent = '';
        if (!this._peerOnlineEnabled()) {
            const box = document.createElement('div');
            box.className = 'peer-quick-send-empty';
            const hint = document.createElement('div');
            hint.textContent = this._peerT('peer_quick_send_offline_hint');
            const btn = document.createElement('button');
            btn.type = 'button';
            btn.className = 'modal-btn primary';
            btn.textContent = this._peerT('peer_quick_send_go_online');
            btn.addEventListener('click', () => {
                this.peerToggleOnline(true);
                renderList();
            });
            box.append(hint, btn);
            body.appendChild(box);
            return;
        }
        const entries = [];
        const seenPubkeys = new Set();
        for (const conn of Object.values(this._peerConnections || {})) {
            if (!conn || conn.status !== 'ready') continue;
            if (conn.pubkey) seenPubkeys.add(conn.pubkey);
            entries.push({
                kind: 'ready',
                connectionId: conn.id,
                pubkey: conn.pubkey || '',
                name: conn.name || conn.addr || conn.id,
                os: conn.os || '',
            });
        }
        for (const peer of (this._peerPaired || [])) {
            if (!peer?.pubkey || seenPubkeys.has(peer.pubkey)) continue;
            seenPubkeys.add(peer.pubkey);
            entries.push({
                kind: this._peerDials?.has(peer.pubkey) ? 'connecting' : 'offline',
                connectionId: null,
                pubkey: peer.pubkey,
                name: peer.name || this._peerShortFingerprint(peer.pubkey),
                os: peer.os || '',
            });
        }
        if (!entries.length) {
            const box = document.createElement('div');
            box.className = 'peer-quick-send-empty';
            const hint = document.createElement('div');
            hint.textContent = this._peerT('peer_quick_send_empty');
            const btn = document.createElement('button');
            btn.type = 'button';
            btn.className = 'modal-btn primary';
            btn.textContent = this._peerT('peer_quick_send_open_peers');
            btn.addEventListener('click', () => {
                close();
                if (this.isNarrowViewport?.() && this.sidebarCollapsed) this.toggleSidebar?.();
                this.switchTab?.('peers');
            });
            box.append(hint, btn);
            body.appendChild(box);
            return;
        }
        for (const item of entries) {
            const row = document.createElement('button');
            row.type = 'button';
            row.className = 'peer-quick-send-item is-' + item.kind;
            row.dataset.peerPubkey = item.pubkey;
            if (item.connectionId) row.dataset.peerConnId = item.connectionId;
            const isSendingThis = sendingPubkey && sendingPubkey === item.pubkey;
            row.disabled = Boolean(sendingPubkey);
            const dot = document.createElement('span');
            dot.className = isSendingThis || item.kind === 'connecting'
                ? 'omt-inline-spinner peer-quick-send-spinner'
                : ('peers-status-dot ' + (item.kind === 'ready' ? 'is-ready' : 'is-closed'));
            dot.setAttribute('aria-hidden', 'true');
            const info = document.createElement('span');
            info.className = 'peer-quick-send-meta';
            const nameEl = document.createElement('span');
            nameEl.className = 'peer-quick-send-name';
            nameEl.textContent = item.name;
            const subEl = document.createElement('span');
            subEl.className = 'peer-quick-send-state';
            subEl.textContent = isSendingThis
                ? this._peerT('peer_quick_send_sending')
                : (item.kind === 'ready'
                    ? this._peerT('peer_quick_send_ready')
                    : (item.kind === 'connecting'
                        ? this._peerT('peer_quick_send_connecting')
                        : this._peerT('peer_quick_send_offline')));
            info.append(nameEl, subEl);
            row.append(dot, info);
            row.addEventListener('click', async () => {
                errBox.hidden = true;
                errBox.textContent = '';
                const liveConn = item.connectionId && this._peerConnections[item.connectionId]?.status === 'ready'
                    ? this._peerConnections[item.connectionId]
                    : this._peerReadyConnection(item.pubkey);
                if (liveConn) {
                    this._dispatchQuickPeerText(liveConn.id, text, item.name);
                    close();
                    return;
                }
                if (!item.pubkey) return;
                sendingPubkey = item.pubkey;
                renderList();
                try {
                    const waitReady = this._waitForPeerReady(item.pubkey, 10000);
                    void this._dialPeer(item.pubkey);
                    const connId = await waitReady;
                    if (!overlay.isConnected) return;
                    this._dispatchQuickPeerText(connId, text, item.name);
                    close();
                } catch (err) {
                    sendingPubkey = null;
                    if (!overlay.isConnected) return;
                    const msg = String(err?.message || err);
                    errBox.textContent = msg === 'timeout'
                        ? this._peerT('peer_quick_send_timeout', { name: item.name })
                        : this._peerHintForError(msg);
                    errBox.hidden = false;
                    renderList();
                }
            });
            body.appendChild(row);
        }
    };

    this._peerQuickSendRefresh = renderList;
    renderList();
    if (this._peerOnlineEnabled()) {
        if (!this._peerInfo && !this._peerStarting) {
            this._peerStarting = true;
            this._peerAttempted = this._peerAttempted || new Set();
            Promise.resolve()
                .then(() => this._startPeerService({ background: this._activeTab !== 'peers' }))
                .finally(() => {
                    this._peerStarting = false;
                    renderList();
                });
        } else {
            this._peerAttempted = new Set();
            void this._refreshPeerPaired().then(() => {
                this._pumpPeerReconnects(true);
                renderList();
            });
        }
    }
    }

    _adoptPeerConnection(previous, next) {
    if (!previous || previous === next) return;
    if (this._peerActiveSessionId === previous) {
        this._savePeerDraft(previous);
        this._peerActiveSessionId = next;
        if (document.activeElement?.classList.contains('peers-composer-input')) this._peerFocusSession = next;
    }
    this._peerDrafts[next] ??= this._peerDrafts[previous];
    const messages = this._peerMessages[previous] || [];
    const current = this._peerMessages[next] || [];
    const merged = [...new Map([...messages, ...current].map(msg => [msg.id, msg])).values()];
    this._peerMessages[previous] = this._peerMessages[next] = merged;
    for (const msg of merged) {
        if (msg.file?.connection_id === previous && msg.file.done === false) {
            msg.file.done = true;
            msg.file.error = this._peerT('peers_disconnected_title');
            this._persistPeerMessage(next, msg, true);
        }
        if (msg.attemptConnection !== previous || msg.delivered || msg.error) continue;
        msg.error = this._peerT('peers_text_unconfirmed');
        this._persistPeerMessage(next, msg);
    }
    const old = this._peerConnections[previous];
    if (old) old.status = 'closed';
    }

    peerSendText(id) {
    const input = document.querySelector('#peersPanel .peers-composer-input');
    if (this._peerConnections[id]?.status !== 'ready' || input?.dataset.peerId !== id || !input.value.trim()) return;
    const message = { id: 'out-' + crypto.randomUUID(), from: 'me',
        text: input.value, time: this._peerMsgTime(), addedAt: Date.now() };
    const list = this._peerMessages[id] ||= [];
    list.push(message);
    this._persistPeerMessage(id, message, true);
    input.value = '';
    this._resizePeerComposer(input);
    delete this._peerDrafts[id];
    input.focus();
    this._appendPeerMessageDom(id, message);
    this._sendPeerMessage(id, message, id);
    }

    async _sendPeerMessage(id, message, connectionId) {
    const attempt = {};
    message.attempt = attempt;
    message.error = '';
    message.wireId = null;
    message.attemptConnection = connectionId;
    this._persistPeerMessage(id, message);
    this._persistPeerMessage(id, message);
    if (this._peerActiveSessionId === id || this._peerMessages[this._peerActiveSessionId]?.includes(message)) {
        this._patchPeerTimeline(this._peerActiveSessionId);
    }
    try {
        const wireId = await this._hostInvoke('peer_send_text', { connection_id: connectionId, text: message.text });
        if (message.attempt !== attempt) return;
        message.wireId = wireId;
        if (this._peerEarlyAcks?.delete(connectionId + '/' + message.wireId)) {
            message.delivered = true;
            message.error = '';
        } else if (this._peerConnections[connectionId]?.status !== 'ready') {
            message.error = this._peerT('peers_text_unconfirmed');
        }
    } catch (error) {
        if (message.attempt !== attempt) return;
        message.error = this._peerHintForError(String(error?.message || error));
    }
    if (this._peerActiveSessionId === id) this._patchPeerTimeline(id);
    }

    async peerRetryText(id, msgId) {
    const conn = this._peerConnections[id];
    const message = this._peerMessages[id]?.find(msg => msg.id === msgId);
    if (!conn || !message?.error) return;
    const ready = Object.values(this._peerConnections).find(candidate =>
        candidate.status === 'ready' && (candidate.id === id || (conn.pubkey && candidate.pubkey === conn.pubkey)));
    if (ready) return this._sendPeerMessage(id, message, ready.id);
    const pubkey = conn.pubkey || this._peerPaired?.find(peer => peer.peer_id === conn.peer_id)?.pubkey;
    if (!pubkey) {
        message.error = this._peerHintForError('peer_no_addresses');
        if (this._peerActiveSessionId === id) this._patchPeerTimeline(id);
        return;
    }
    message.attempt = null;
    message.error = '';
    message.attemptConnection = null;
    message.wireId = null;
    if (this._peerActiveSessionId === id) this._patchPeerTimeline(id);
    try {
        const pendingId = await this._hostInvoke('peer_connect_paired', { peer_pubkey: pubkey });
        const connectionId = this._peerDialAliases?.get(pendingId) || pendingId;
        this._peerReconnects ??= new Map();
        this._peerReconnects.set(connectionId, { id, message, pubkey });
        const failure = this._peerDialErrors?.get(connectionId);
        if (failure || this._peerConnections[connectionId]?.status === 'ready') this._finishPeerReconnect(connectionId, failure);
    } catch (error) {
        message.error = this._peerHintForError(String(error?.message || error));
        this._persistPeerMessage(id, message);
        if (this._peerActiveSessionId === id) this._patchPeerTimeline(id);
    }
    }

    _finishPeerReconnect(connectionId, error) {
    const pending = this._peerReconnects?.get(connectionId);
    if (!pending) return;
    this._peerReconnects.delete(connectionId);
    const { id, message, pubkey } = pending;
    if (!this._peerMessages[id]?.includes(message)) return;
    const conn = this._peerConnections[connectionId];
    if (!error && (conn?.pubkey === pubkey || this._peerPaired?.some(peer =>
        peer.pubkey === pubkey && peer.peer_id === conn?.peer_id))) {
        this._sendPeerMessage(id, message, connectionId);
    } else {
        message.error = error ? this._peerHintForError(error) : this._peerT('peers_error_handshake');
        this._persistPeerMessage(id, message);
        if (this._peerActiveSessionId === id) this._patchPeerTimeline(id);
    }
    }

    peerSendFile(id) {
    if (this._peerConnections[id]?.status !== 'ready') return;
    const pending = document.querySelector('#peersPanel [data-peers-slot="composer-pending"]');
    if (pending) pending.hidden = false;
    this._hostInvoke('peer_send_file', { connection_id: id })
        .catch((e) => {
            // A user cancel of the native picker/confirm is not an error to
            // surface; a real failure (connection gone) is.
            const msg = String(e && e.message ? e.message : e);
            if (msg && !/cancel/i.test(msg)) {
                const message = { id: 'file-error-' + crypto.randomUUID(), addedAt: Date.now(),
                    file: { direction: 'out', name: this._peerT('peers_send_file'), error: msg } };
                (this._peerMessages[id] ||= []).push(message);
                this._persistPeerMessage(id, message, true);
                if (this._peerActiveSessionId === id) this._patchPeerTimeline(id);
            }
        })
        .finally(() => { if (pending) pending.hidden = true; });
    }

    peerDisconnect(id) {
    this._hostInvoke('peer_disconnect', { connection_id: id })
        .catch(error => this._setPeerError(error));
    }

    peerUnpair(pubkey) {
    this._hostInvoke('peer_unpair', { pubkey })
        .then(() => this._refreshPeerPaired())
        .catch(error => this._setPeerError(error));
    }

    peerToggleDiscovery(enabled) {
    const toggle = this._peerSlot('lan-toggle');
    if (toggle) toggle.disabled = true;
    this._setPeerError();
    this._hostInvoke('peer_discovery_set', { enabled })
        .then(info => this._onPeerEvent({ kind: 'state', local: info }))
        .catch(error => { this._patchPeersTopbar(); this._setPeerError(error); })
        .finally(() => { if (toggle) toggle.disabled = false; });
    }

    async peerToggleAutoReceive(pubkey) {
    const record = this._peerPaired?.find(peer => peer.pubkey === pubkey);
    if (!record) return;
    try {
        await this._peerInvoke('peer_file_receive_set', { peer_pubkey: pubkey, enabled: !record.auto_receive });
        await this._refreshPeerPaired();
    } catch (error) {
        this._setPeerError(error);
    }
    }

    peerCopyAddr(addr) {
    this._peerCopyText(addr, 'peers_copied_addr');
    }

    peerCopyFingerprint(fp) {
    this._peerCopyText(fp, 'peers_copied_fp');
    }

    peerCopyMessage(id, msgId) {
    const messages = this._peerMessages[id] || [];
    const msg = messages.find((m) => m.id === msgId);
    if (msg) this._peerCopyText(msg.text, 'peers_copied_msg');
    }

    async peerClearMessages(id) {
    if (!this._peerConnections[id]) return;
    const scope = this._peerHistoryScope(id);
    if (!await this.showConfirm(this._peerT('peers_clear_messages'), this._peerT('peers_history_clear_confirm'),
        this._peerT('peers_clear_messages'))) return;
    if (scope !== this._peerHistoryScope(id)) return;
    this._peerHistoryClearSequence = (this._peerHistoryClearSequence || 0) + 1;
    const removed = new Map();
    for (const connection of Object.keys(this._peerConnections)) {
        if (connection !== id && (!scope || scope !== this._peerHistoryScope(connection))) continue;
        removed.set(connection, this._peerMessages[connection] || []);
        this._peerMessages[connection] = [];
    }
    try {
        if (scope) await this._peerHistoryRequest('readwrite', store => store.delete(this._peerHistoryRange(scope)));
    } catch (_) {
        for (const [connection, previous] of removed) {
            if (this._peerConnections[connection]) this._peerMessages[connection] = [...previous, ...this._peerMessages[connection]];
        }
        this._warnPeerHistory();
    }
    if (this._peerActiveSessionId === id || (scope && scope === this._peerHistoryScope(this._peerActiveSessionId))) {
        this._patchPeerTimeline(this._peerActiveSessionId);
    }
    }

    async peerOpenSavedTransfer(transfer, reveal) {
    const handle = typeof transfer === 'string' ? transfer : transfer.handle;
    const receipt = typeof transfer === 'string' ? null : transfer.receipt;
    if (!handle && !receipt) return;
    try {
        if (receipt) await this._peerInvoke('peer_saved_file_open', { receipt, reveal });
        else await this._peerInvoke(reveal ? 'save_file_reveal' : 'save_file_open', { handle });
    } catch (error) {
        this._showPeersToast(this._peerT(String(error).includes('save_file_open_blocked')
            ? 'files_saved_open_blocked' : 'files_saved_action_failed'));
    }
    }

    // ---- events (slot-level patches) ----
    _onPeerEvent(payload) {
    if (!payload || !payload.kind) return;
    switch (payload.kind) {
        case 'state':
            if (payload.local) {
                this._peerInfo = payload.local;
                this._peerDiscovery = Object.create(null);
                for (const entry of Array.isArray(payload.local.discovered) ? payload.local.discovered : []) {
                    if (entry && entry.instance) this._peerDiscovery[entry.instance] = entry;
                }
            }
            this._patchPeersTopbar();
            this._patchPeersLocalDrawer();
            this._patchPeersLanList();
            this._refreshPeerPaired();
            break;
        case 'discovered':
            if (payload.instance) {
                if (!this._peerDiscovery) this._peerDiscovery = Object.create(null);
                this._peerDiscovery[payload.instance] = payload;
                this._patchPeersLanList();
                this._pumpPeerReconnects(true);
            }
            break;
        case 'discovered_removed':
            if (payload.instance && this._peerDiscovery) {
                delete this._peerDiscovery[payload.instance];
                this._patchPeersLanList();
            }
            break;
        case 'discovery_error':
            if (payload.error) this._setPeerError(payload.error);
            break;
        case 'pairing_updated':
            void this._refreshPeerPaired().then(() => {
                this._pumpPeerReconnects();
                this._peerQuickSendRefresh?.();
            });
            break;
        case 'connecting':
            this._peerConnections[payload.connection_id] = {
                id: payload.connection_id,
                addr: payload.addr,
                pubkey: payload.pubkey,
                name: this._peerPaired?.find(peer => peer.pubkey === payload.pubkey)?.name || payload.addr,
                status: 'connecting',
            };
            this._patchPeersActiveList();
            if (this._peerActiveSessionId === payload.connection_id) this._renderPeerSessionView();
            break;
        case 'connected': {
            if (payload.paired_now || !payload.addr) this.peerCancelConnectModal();
            this._peerConnections[payload.connection_id] = {
                id: payload.connection_id,
                peer_id: payload.peer_id,
                pubkey: payload.pubkey,
                addr: payload.addr || this._peerConnections[payload.connection_id]?.addr,
                name: payload.name,
                os: payload.os,
                fingerprint: payload.fingerprint,
                sas: payload.sas,
                paired_now: payload.paired_now,
                status: 'ready',
            };
            this._peerMessages[payload.connection_id] = this._peerMessages[payload.connection_id] || [];
            for (const msg of this._peerMessages[payload.connection_id]) {
                if (msg.pendingHistory) this._persistPeerMessage(payload.connection_id, msg, true);
            }
            const active = this._peerConnections[this._peerActiveSessionId];
            if (payload.replaces) this._adoptPeerConnection(payload.replaces, payload.connection_id);
            if (active?.pubkey && active.pubkey === payload.pubkey) this._adoptPeerConnection(active.id, payload.connection_id);
            this._patchPeersActiveList();
            if (this._peerActiveSessionId === payload.connection_id) this._renderPeerSessionView();
            this._loadPeerHistory(payload.connection_id);
            this._peerConnectionErrors?.delete(payload.pubkey);
            this._cancelPeerReconnect(payload.pubkey);
            this._finishPeerLanDial(payload.connection_id);
            this._patchPeersLanList();
            this._finishPeerDial(payload.pubkey);
            this._finishPeerReconnect(payload.connection_id);
            this._notifyPeerQuickSendWaiters(payload.pubkey, payload.connection_id);
            this._refreshPeerPaired();
            this._peerQuickSendRefresh?.();
            break;
        }
        case 'connection_reused': {
            const { connection_id: oldId, active_id: activeId } = payload;
            this._peerDialAliases ??= new Map();
            this._peerDialAliases.set(oldId, activeId);
            if (this._peerDialAliases.size > 32) this._peerDialAliases.delete(this._peerDialAliases.keys().next().value);
            const pubkey = this._peerConnections[activeId]?.pubkey || this._peerConnections[oldId]?.pubkey;
            this._adoptPeerConnection(oldId, activeId);
            this._finishPeerLanDial(oldId);
            this._finishPeerDial(pubkey);
            if (this._peerReconnects?.has(oldId)) {
                this._peerReconnects.set(activeId, this._peerReconnects.get(oldId));
                this._peerReconnects.delete(oldId);
                this._finishPeerReconnect(activeId);
            }
            if (this._peerActiveSessionId === activeId) this._renderPeerSessionView();
            this._patchPeersActiveList();
            break;
        }
        case 'closed': {
            const closedId = payload.connection_id;
            const conn = this._peerConnections[closedId];
            const wasReady = conn?.status === 'ready';
            const dial = closedId && [...(this._peerDials || [])].find(([, attempt]) => attempt.id === closedId);
            const error = String(payload.error || this._peerT('peers_disconnected_title'));
            const pubkey = conn?.pubkey || dial?.[0];
            const key = pubkey || closedId;
            this._peerConnectionErrors ??= new Map();
            const ready = this._peerReadyConnection(pubkey);
            if (key && payload.error && (!ready || ready.id === closedId)) {
                this._peerConnectionErrors.set(key, error);
            }
            if (closedId) {
                this._peerDialErrors ??= new Map();
                this._peerDialErrors.set(closedId, error);
                if (this._peerDialErrors.size > 32) this._peerDialErrors.delete(this._peerDialErrors.keys().next().value);
            }
            this._finishPeerReconnect(closedId, error);
            for (const [sessionId, messages] of Object.entries(this._peerMessages)) {
                let changed = false;
                for (const msg of messages) {
                    if (sessionId === closedId && msg.file?.done === false) {
                        msg.file.done = true;
                        msg.file.error = error;
                        this._persistPeerMessage(sessionId, msg, true);
                        changed = true;
                    }
                    if (msg.attemptConnection === closedId && !msg.delivered && !msg.error) {
                        msg.error = this._peerT('peers_text_unconfirmed');
                        this._persistPeerMessage(sessionId, msg);
                        changed = true;
                    }
                }
                if (changed && this._peerActiveSessionId === sessionId) this._patchPeerTimeline(sessionId);
            }
            if (conn) {
                conn.status = 'closed';
                conn.error = payload.error || '';
                if (this._peerActiveSessionId === closedId) {
                    this._savePeerDraft(closedId);
                    this._renderPeerSessionView();
                } else if (!(this._peerMessages[closedId] || []).some(msg => msg.error)
                    && !(this._peerUnread && this._peerUnread[closedId] > 0)) {
                    delete this._peerConnections[closedId];
                    delete this._peerMessages[closedId];
                }
                this._patchPeersActiveList();
            }
            if (dial) this._finishPeerDial(dial[0], error);
            this._finishPeerLanDial(closedId, error);
            if (pubkey && !this._peerReadyConnection(pubkey)) {
                this._notifyPeerQuickSendWaiters(pubkey, closedId, error);
            }
            if (wasReady && this._peerShouldRetryConnection(payload.error)) this._schedulePeerReconnect(pubkey);
            this._patchPeersLanList();
            this._patchPeerConnectionStatus();
            this._patchPeersPairedList();
            this._peerQuickSendRefresh?.();
            break;
        }
        case 'text': {
            if (payload.from === 'me') break; // Local sends already have a pending bubble.
            const list = this._peerMessages[payload.connection_id]
                || (this._peerMessages[payload.connection_id] = []);
            const msg = { id: payload.msg_id || payload.id || crypto.randomUUID(),
                from: 'peer', text: payload.text, time: this._peerMsgTime(), addedAt: Date.now() };
            list.push(msg);
            this._persistPeerMessage(payload.connection_id, msg, true);
            if (this._peerActiveSessionId === payload.connection_id) {
                this._appendPeerMessageDom(payload.connection_id, msg);
            }
            if (!this._isPeerSessionActivelyViewed(payload.connection_id)) {
                this._peerUnread = this._peerUnread || {};
                this._peerUnread[payload.connection_id] = (this._peerUnread[payload.connection_id] || 0) + 1;
                this._patchPeersActiveList();
                this._syncPeerUnreadBadges();
                this._showPeerNotificationBubble(payload.connection_id, payload.text);
            }
            break;
        }
        case 'text_delivered':
            if (payload.msg_id || payload.id) this._markPeerMessageDelivered(payload.connection_id, payload.msg_id || payload.id);
            break;
        case 'file_progress':
        case 'file_done':
            this._updatePeerFileMessage(payload);
            break;
        default:
            break;
    }
    }

    _updatePeerFileMessage(payload) {
    const id = payload.connection_id;
    const messages = this._peerMessages[id] ||= [];
    const key = 'file-' + payload.transfer_id;
    let message = messages.find(item => item.id === key);
    if (message?.file?.done && payload.kind === 'file_progress') return;
    const first = !message;
    if (first) {
        message = { id: key, file: {}, addedAt: Date.now() };
        messages.push(message);
    }
    const file = message.file;
    Object.assign(file, {
        transfer_id: payload.transfer_id,
        connection_id: id,
        name: payload.name ?? file.name,
        direction: payload.direction ?? file.direction,
        received: payload.received ?? file.received ?? 0,
        total: payload.total ?? file.total,
        done: payload.kind === 'file_done',
    });
    if (file.done) {
        Object.assign(file, { error: payload.error, path: payload.path, handle: payload.handle, receipt: payload.receipt });
        if (file.direction === 'in' && file.path) file.receivedAt ??= Date.now();
        this._persistPeerMessage(id, message, true);
    }
    const activeId = this._peerActiveSessionId;
    if (activeId && this._peerMessages[activeId] === messages) {
        if (first) this._appendPeerMessageDom(activeId, message);
        else {
            const timeline = this._peerSlot('timeline');
            const row = Array.from(timeline?.children || []).find(node => node.dataset.msgId === key);
            const nearBottom = timeline && timeline.scrollHeight - timeline.scrollTop - timeline.clientHeight < 40;
            if (row) row.replaceWith(this._renderPeerMessage(activeId, message));
            if (nearBottom) timeline.scrollTop = timeline.scrollHeight;
        }
    } else if (file.done) this._patchPeersActiveList();
    if (file.done && file.direction === 'in' && !file.error && !this._isPeerSessionActivelyViewed(id)) {
        this._peerUnread = this._peerUnread || {};
        this._peerUnread[id] = (this._peerUnread[id] || 0) + 1;
        this._patchPeersActiveList();
        this._syncPeerUnreadBadges();
        this._showPeerNotificationBubble(id, this._peerT('peers_notify_file_received', { name: this._peerTransferLabel(file) }));
    }
    }

    _peerMsgTime() {
    const d = new Date();
    return String(d.getHours()).padStart(2, '0') + ':' + String(d.getMinutes()).padStart(2, '0');
    }

    _renderPeerMessage(id, message) {
    if (message.file) {
        const node = this._renderPeerFileMessage(message.file, message.file.receivedAt ?? message.addedAt);
        node.dataset.msgId = message.id;
        return node;
    }
    const own = message.from === 'me';
    const node = document.createElement('div');
    node.className = 'peers-msg' + (own ? ' peers-msg-own' : '');
    node.dataset.msgId = message.id;
    const body = document.createElement('div');
    body.className = 'peers-msg-body';
    const text = String(message.text);
    let offset = 0;
    for (const match of text.matchAll(/https?:\/\/[^\s<>"'，。！？、]+/gi)) {
        let url = match[0].replace(/[.,;!?]+$/, '');
        while (url.endsWith(')') && url.split(')').length > url.split('(').length) url = url.slice(0, -1);
        const bridge = window.__omtShellBridge;
        if (!bridge?.validateExternalUrl(url)) continue;
        body.append(text.slice(offset, match.index));
        const link = document.createElement('a');
        link.href = url;
        link.textContent = url;
        link.rel = 'noopener noreferrer';
        link.target = '_blank';
        link.addEventListener('click', (event) => {
            event.preventDefault();
            bridge.openExternalUrl(window, this._shellInfo, { url });
        });
        body.append(link);
        offset = match.index + url.length;
    }
    body.append(text.slice(offset));
    const content = document.createElement('div');
    content.className = 'peers-msg-content';
    const toggle = document.createElement('button');
    toggle.type = 'button';
    toggle.className = 'header-btn peers-msg-disclosure';
    const syncDisclosure = () => {
        const expanded = !!message.expanded;
        content.classList.toggle('is-expanded', expanded);
        toggle.setAttribute('aria-expanded', String(expanded));
        toggle.textContent = this._peerT(expanded ? 'collapse' : 'peers_expand_message');
        toggle.hidden = !expanded;
        if (expanded) {
            for (const link of body.querySelectorAll('a[tabindex]')) link.removeAttribute('tabindex');
        }
    };
    toggle.addEventListener('click', () => {
        message.expanded = !message.expanded;
        syncDisclosure();
        this._measurePeerTextClamps();
        if (!message.expanded) {
            const timeline = this._peerSlot('timeline');
            if (timeline && content.getBoundingClientRect().top < timeline.getBoundingClientRect().top) {
                content.scrollIntoView({ block: 'start' });
            }
        }
    });
    content.append(body, toggle);
    syncDisclosure();
    const foot = document.createElement('div');
    foot.className = 'peers-msg-foot';
    foot.append(message.time || '');
    if (own && !message.error) {
        const tick = document.createElement('span');
        tick.className = 'peers-msg-tick' + (message.delivered ? ' is-delivered' : '');
        tick.textContent = message.delivered ? '✓✓' : '…';
        tick.title = this._peerT(message.delivered ? 'peers_text_delivered' : 'peers_text_pending');
        foot.append(tick);
    }
    const button = (action, label, icon) => {
        const btn = document.createElement('button');
        btn.type = 'button';
        btn.className = 'peers-msg-icon';
        btn.dataset.act = action;
        btn.dataset.argId = id;
        btn.dataset.argMsg = message.id;
        btn.title = this._peerT(label);
        btn.setAttribute('aria-label', btn.title);
        btn.textContent = icon;
        return btn;
    };
    foot.append(button('peer-copy-msg', 'peers_copy_msg', '⧉'));
    node.append(content, foot);
    if (message.error) {
        const error = document.createElement('div');
        error.className = 'peers-msg-error';
        error.append(message.error,
            button('peer-retry-text', 'peers_retry_text', '↻'));
        node.append(error);
    }
    return node;
    }

    _appendPeerMessageDom(id, msg) {
    const timeline = this._peerSlot('timeline');
    if (!timeline) return;
    timeline.querySelector('.peers-timeline-empty')?.remove();
    const nearBottom = timeline.scrollHeight - timeline.scrollTop - timeline.clientHeight < 40;
    timeline.appendChild(this._renderPeerMessage(id, msg));
    this._measurePeerTextClamps();
    if (nearBottom) timeline.scrollTop = timeline.scrollHeight;
    }

    _measurePeerTextClamps() {
    if (this._peerClampFrame) return;
    this._peerClampFrame = window.requestAnimationFrame?.(() => {
        this._peerClampFrame = null;
        const timeline = this._peerSlot('timeline');
        const collapsed = timeline?.querySelectorAll('.peers-msg-content:not(.is-expanded)') || [];
        for (const content of collapsed) {
            const body = content.firstElementChild;
            const clipped = body.scrollHeight > body.clientHeight + 1;
            content.lastElementChild.hidden = !clipped;
            const bottom = body.getBoundingClientRect().bottom;
            for (const link of body.querySelectorAll('a')) {
                if (clipped && link.getBoundingClientRect().top >= bottom) link.tabIndex = -1;
                else link.removeAttribute('tabindex');
            }
        }
    });
    }

    _markPeerMessageDelivered(id, msgId) {
    for (const [sessionId, messages] of Object.entries(this._peerMessages)) {
        const message = messages.find(msg => msg.attemptConnection === id && msg.wireId === msgId);
        if (!message) continue;
        message.delivered = true;
        message.error = '';
        this._persistPeerMessage(sessionId, message);
        if (this._peerMessages[this._peerActiveSessionId]?.includes(message)) this._patchPeerTimeline(this._peerActiveSessionId);
        return;
    }
    // The reader can deliver an ACK before peer_send_text returns its ID.
    this._peerEarlyAcks ??= new Set();
    this._peerEarlyAcks.add(id + '/' + msgId);
    if (this._peerEarlyAcks.size > 200) this._peerEarlyAcks.delete(this._peerEarlyAcks.values().next().value);
    }

    _showPeersToast(text) {
    if (typeof this.showToast === 'function') this.showToast(String(text), 2000);
    }

    _peerInvoke(command, args) {
    if (typeof this._hostInvoke !== 'function') return Promise.reject(new Error('unavailable'));
    return this._hostInvoke(command, args);
    }
