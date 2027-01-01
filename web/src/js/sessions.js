    // --- Session management ---
    _sessionT(key, vars = {}) {
        const mod = globalThis.__omtI18n;
        return mod ? mod.omtModuleT(this, key, vars) : key;
    }

    _sessionTHtml(key, vars = {}) {
        const mod = globalThis.__omtI18n;
        return mod ? mod.omtModuleTHtml(this, key, vars) : key;
    }

    _directEndpointHasAddress(endpoint) {
        const addr = String(endpoint?.address || '').trim();
        if (!addr) return false;
        if (addr === '0.0.0.0:0' || addr === '[::]:0' || addr.endsWith(':0')) return false;
        return true;
    }

    _canonicalNodeKeyHex(raw) {
        const trimmed = String(raw || '').trim();
        const body = trimmed.replace(/^(?:nodekey:|tskey-pub:)/i, '');
        if (/^[0-9a-fA-F]{64}$/.test(body)) return body.toLowerCase();
        try {
            const bin = atob(body);
            if (bin.length === 32) {
                let hex = '';
                for (let i = 0; i < 32; i++) hex += bin.charCodeAt(i).toString(16).padStart(2, '0');
                return hex;
            }
        } catch (_) {}
        return body.toLowerCase();
    }

    _directEndpointWsUrl(endpoint) {
        if (this._directEndpointHasAddress(endpoint)) {
            return 'ws://' + endpoint.address + '/ws/device';
        }
        if (endpoint?.tailscale?.node_key) {
            return 'ws://derp.omt.invalid/' + this._canonicalNodeKeyHex(endpoint.tailscale.node_key) + '/ws/device';
        }
        return 'ws://' + (endpoint?.address || '') + '/ws/device';
    }

    _directEndpointWireId(endpoint) {
        if (endpoint?.fingerprint) {
            return endpoint.fingerprint.replace(/^SHA256:/, '').replaceAll('+', '-').replaceAll('/', '_');
        }
        if (!this._directEndpointHasAddress(endpoint) && endpoint?.tailscale?.node_key) {
            return 'direct_ts_' + this._canonicalNodeKeyHex(endpoint.tailscale.node_key).slice(0, 16);
        }
        return 'direct_' + String(endpoint?.address || '').replace(/[:.\[\]]/g, '_');
    }

    _deviceViewerTarget(deviceId, devices = this.devices) {
        const derpFlags = ({ tailscale }) => {
            const servers = tailscale?.derp_servers;
            if (!servers?.length) return { derp: false };
            const publicOnly = servers.every(server =>
                /^(?:txt:\/\/stun\.ohmyterm\.com|https:\/\/(?:public\.ohmyterm\.cn|public-us\.ohmyterm\.com)(?::443)?(?:\/derp)?)\/?$/i.test(
                    String(server?.url ?? server).trim()));
            return publicOnly ? { derp: true, publicStunOnly: true } : { derp: true };
        };
        let device = devices?.find(item => item.id === deviceId);
        if (!device && devices === this.devices) {
            device = this.allDevices?.find(item => item.id === deviceId);
        }
        const profile = this._workspaceProfiles?.find(item => item.id === device?.profile_id);
        const name = device?.configured_name || device?.raw_name || device?.name;
        if (device?.direct_endpoint && this._hasTauriHost) {
            const endpoint = device.direct_endpoint;
            return {
                deviceId,
                wireDeviceId: this._directEndpointWireId(endpoint),
                profileId: profile?.id, accountEndpointId: device.wire_id || device.id,
                accountToken: this._shellInfo?.mobile_shell && !profile ? this._jwtToken : undefined,
                wsUrl: this._directEndpointWsUrl(endpoint),
                ...derpFlags(endpoint),
                fingerprint: endpoint.fingerprint || '',
                fingerprintFromServer: true,
                name,
            };
        }
        if (profile?.direct_device) {
            return {
                deviceId, wireDeviceId: device.wire_id, profileId: profile.id,
                wsUrl: this._directEndpointWsUrl(profile.direct_device),
                ...derpFlags(profile.direct_device),
                fingerprint: profile.direct_device.fingerprint || '', name: profile.name,
            };
        }
        if (profile && device.relay_node_id != null) {
            const path = '/ws/device/' + encodeURIComponent(device.wire_id);
            return {
                deviceId, wireDeviceId: device.wire_id, profileId: profile.id, name,
                relay: true, stunAddr: device.relay_stun, policyFlags: device.relay_policy_flags,
                wsUrl: this._workspaceSocketUrl(profile, path),
                nodeUrl: device.relay_node_id > 0 ? this._workspaceSocketUrl(profile, path, device.relay_node_id) : null,
            };
        }
        const direct = this._shellInfo?.profile?.direct;
        if (direct && !profile) {
            return direct.device_id === deviceId ? {
                deviceId, wsUrl: direct.ws_url, fingerprint: direct.fingerprint,
                ...derpFlags(direct),
                name: this._shellInfo.profile.name,
                socketProfileId: window.__OMT_NORMAL_WINDOW__ === 'main' ? this._shellInfo.profile.id : null,
            } : null;
        }
        if (device?.relay_node_id == null) return null;
        const path = '/ws/device/' + encodeURIComponent(device.id);
        return {
            deviceId, name,
            relay: true, stunAddr: device.relay_stun, policyFlags: device.relay_policy_flags,
            wsUrl: this._wsUrl(path, null),
            nodeUrl: device.relay_node_id > 0 ? this._wsUrl(path, device.relay_node_id) : null,
            protocols: this._wsProtocols(),
        };
    }

    _loadSyncedDeviceNames() {
        if (this._deviceCatalogNames) return this._deviceCatalogNames;
        const map = new Map();
        try {
            const raw = globalThis.localStorage?.getItem('omt_direct_device_names_v2');
            if (raw) {
                const parsed = JSON.parse(raw);
                if (parsed && typeof parsed === 'object') {
                    for (const [k, v] of Object.entries(parsed)) {
                        if (typeof v === 'string' && v.trim()) map.set(k, v.trim());
                    }
                }
            }
        } catch (_) {}
        this._deviceCatalogNames = map;
        return map;
    }

    _syncedDeviceName(deviceId) {
        if (!deviceId) return '';
        return this._loadSyncedDeviceNames().get(deviceId) || '';
    }

    _syncCatalogDeviceName(deviceId, catalog, configuredName) {
        const name = typeof catalog?.device_name === 'string' ? catalog.device_name.trim() : '';
        if (catalog?.device_name_explicit === false) {
            if (name) (this._deviceCatalogHostnames ||= new Map()).set(deviceId, name);
            this._saveSyncedDeviceName(deviceId, '');
            return;
        }
        if (!name) return;
        const current = this._syncedDeviceName(deviceId);
        let hostname = this._deviceCatalogHostnames?.get(deviceId);
        if (!hostname) {
            const client = this.clients?.find(row => row.device_id === deviceId);
            const clientName = (client?.raw_device_name || client?.device_name)?.trim();
            if (clientName && clientName !== current && clientName !== configuredName) {
                hostname = clientName;
            } else {
                // The old cache stored the device's reported name, including hostname fallbacks.
                try {
                    const previous = JSON.parse(globalThis.localStorage?.getItem('omt_direct_device_names_v1') || '{}')?.[deviceId];
                    if (typeof previous === 'string' && previous.trim() !== current) hostname = previous.trim();
                } catch (_) {}
            }
            if (hostname) (this._deviceCatalogHostnames ||= new Map()).set(deviceId, hostname);
        }
        // Legacy omtc sends the hostname and user-chosen names in the same field.
        // Keep the local name for a known fallback. For an account device on a
        // fresh browser with no hostname baseline yet, preserve the saved account
        // name on the first unflagged push and treat that report as the baseline
        // hostname; accept explicit renames or subsequent distinct names.
        if (catalog.device_name_explicit === true) {
            this._saveSyncedDeviceName(deviceId, name);
            return;
        }
        if (catalog.device_name_explicit === undefined && name !== hostname && name !== configuredName) {
            const isSavedAccountDevice = Boolean(configuredName)
                && [this.devices, this.allDevices].some(
                    list => Array.isArray(list) && list.some(d => d?.id === deviceId && !d.direct_profile),
                );
            if (isSavedAccountDevice && !hostname && !current) {
                (this._deviceCatalogHostnames ||= new Map()).set(deviceId, name);
                return;
            }
            this._saveSyncedDeviceName(deviceId, name);
        }
    }

    _saveSyncedDeviceName(deviceId, name) {
        if (!deviceId) return;
        const map = this._loadSyncedDeviceNames();
        if ((map.get(deviceId) || '') === name) return;
        if (name) map.set(deviceId, name);
        else map.delete(deviceId);
        try {
            globalThis.localStorage?.setItem('omt_direct_device_names_v2', JSON.stringify(Object.fromEntries(map)));
        } catch (_) {}
        let label = name;
        for (const list of [this.devices, this.allDevices]) {
            const d = list?.find(item => item.id === deviceId);
            if (!d) continue;
            d.configured_name ??= d.raw_name || d.name;
            label ||= d.configured_name;
            d.raw_name = name || d.configured_name;
            d.name = !d.direct_profile && d.profile_name ? `${d.raw_name} · ${d.profile_name}` : d.raw_name;
        }
        for (const rows of [this.clients, this.sessions]) {
            for (const row of rows || []) {
                if (row.device_id !== deviceId) continue;
                row.raw_device_name = row.device_name = label;
            }
        }
        this.renderDeviceList?.();
        this._refreshSessionDeviceNames();
    }

    _refreshSessionDeviceNames() {
        this.renderSessionList?.();
        this._syncCurrentSessionDisplayName();
        if (document.getElementById('newSessionModal')?.style.display === 'flex') {
            this.renderNewSessionConnections?.();
        }
    }

    _loadSyncedDeviceMeta() {
        if (this._syncedDeviceMetaCache instanceof Map) return this._syncedDeviceMetaCache;
        const map = new Map();
        try {
            const raw = globalThis.localStorage?.getItem('omt_direct_device_meta_v1');
            const parsed = raw ? JSON.parse(raw) : null;
            if (parsed && typeof parsed === 'object') {
                for (const [k, v] of Object.entries(parsed)) {
                    if (k && v && typeof v === 'object') {
                        const os = typeof v.client_os === 'string' ? v.client_os.trim() : '';
                        const ver = typeof v.client_version === 'string' ? v.client_version.trim() : '';
                        if (os || ver) map.set(k, { client_os: os, client_version: ver });
                    }
                }
            }
        } catch (_) {}
        this._syncedDeviceMetaCache = map;
        return map;
    }

    _syncedDeviceMeta(deviceId) {
        if (!deviceId) return null;
        return this._loadSyncedDeviceMeta().get(deviceId) || null;
    }

    _compareNumericVersions(a, b) {
        const pa = String(a || '').trim().split('.').map((n) => Number(n));
        const pb = String(b || '').trim().split('.').map((n) => Number(n));
        if (!pa.length || !pb.length || pa.some((n) => !Number.isInteger(n) || n < 0) || pb.some((n) => !Number.isInteger(n) || n < 0)) {
            return 0;
        }
        const len = Math.max(pa.length, pb.length);
        for (let i = 0; i < len; i++) {
            const diff = (pa[i] || 0) - (pb[i] || 0);
            if (diff !== 0) return diff;
        }
        return 0;
    }

    _resolveSyncedDeviceMeta(deviceId, serverOs, serverVersion) {
        const live = this._liveDeviceMeta?.get(deviceId) || null;
        const cached = this._syncedDeviceMeta(deviceId);
        const srvOs = typeof serverOs === 'string' ? serverOs.trim() : '';
        const srvVer = typeof serverVersion === 'string' ? serverVersion.trim() : '';
        const client_os = live?.client_os || srvOs || cached?.client_os || undefined;
        let client_version;
        if (live?.client_version) {
            client_version = live.client_version;
        } else if (cached?.client_version && srvVer) {
            client_version = this._compareNumericVersions(cached.client_version, srvVer) > 0
                ? cached.client_version
                : srvVer;
        } else {
            client_version = srvVer || cached?.client_version || undefined;
        }
        return { client_os, client_version };
    }

    _saveSyncedDeviceMeta(deviceId, catalog) {
        if (!deviceId || !catalog || typeof catalog !== 'object') return;
        const os = typeof catalog.client_os === 'string' ? catalog.client_os.trim() : '';
        const ver = typeof catalog.client_version === 'string' ? catalog.client_version.trim() : '';
        if (!os && !ver) return;
        const map = this._loadSyncedDeviceMeta();
        const prev = map.get(deviceId) || { client_os: '', client_version: '' };
        const next = {
            client_os: os || prev.client_os || '',
            client_version: ver || prev.client_version || '',
        };
        (this._liveDeviceMeta ||= new Map()).set(deviceId, next);
        if (next.client_os !== prev.client_os || next.client_version !== prev.client_version) {
            map.set(deviceId, next);
            try {
                globalThis.localStorage?.setItem(
                    'omt_direct_device_meta_v1',
                    JSON.stringify(Object.fromEntries(map)),
                );
            } catch (_) {}
        }
        let changed = false;
        for (const list of [this.allDevices, this.devices]) {
            if (!Array.isArray(list)) continue;
            for (const d of list) {
                if (d?.id === deviceId) {
                    if (next.client_os && d.client_os !== next.client_os) {
                        d.client_os = next.client_os;
                        changed = true;
                    }
                    if (next.client_version && d.client_version !== next.client_version) {
                        d.client_version = next.client_version;
                        changed = true;
                    }
                }
            }
        }
        if (next.client_version && typeof document !== 'undefined') {
            const infoModal = document.getElementById('deviceInfoModal');
            if (infoModal && infoModal.getAttribute('data-device-id') === deviceId) {
                const verEl = infoModal.querySelector('[data-device-info-version]');
                if (verEl && verEl.textContent !== next.client_version) {
                    verEl.textContent = next.client_version;
                }
            }
        }
        if (Array.isArray(this.clients)) {
            for (const c of this.clients) {
                if (c?.device_id === deviceId && next.client_os && c.client_os !== next.client_os) {
                    c.client_os = next.client_os;
                }
            }
        }
        if (changed) {
            this.renderDeviceList?.();
        }
        this._syncOpenDeviceInfoModal?.(deviceId);
    }

    _hasLiveDeviceMux(deviceId) {
        if (!deviceId) return false;
        const mux = this._deviceMuxMap?.get?.(deviceId);
        return Boolean(mux && mux.state === 'open' && (mux.catalogAuthed || mux.hasTerminalChannels?.()));
    }

    _recoverStalledDeviceMux(deviceId, reason = 'sync_stalled') {
        if (!deviceId) return false;
        const mux = this._deviceMuxMap?.get?.(deviceId);
        if (!mux || mux.state === 'closed') return false;
        const error = new Error(this.t('direct_device_timeout'));
        error.omtBeforeOpen = !mux.opened;
        error.omtSilentPath = true;
        error.omtRecoveryReason = reason;
        (this._stalledDeviceSockets ||= new Set()).add(deviceId);
        mux.destroy(error);
        return true;
    }

    _markDeviceLive(deviceId) {
        if (!deviceId) return false;
        (this._deviceCatalogOnline ||= new Set()).add(deviceId);
        this._deviceCatalogFailed?.delete(deviceId);
        this._deviceCatalogBackoff?.delete(deviceId);
        let changed = this._catalogNeedsAuthorization?.delete(deviceId) || false;
        for (const list of [this.allDevices, this.devices]) {
            if (!Array.isArray(list)) continue;
            for (const d of list) {
                if (d?.id === deviceId && !d.connected) {
                    d.connected = true;
                    changed = true;
                }
            }
        }
        if (changed) {
            this.renderDeviceList?.();
            this._syncOpenDeviceInfoModal?.(deviceId);
        }
        return changed;
    }

    async _renameDeviceOnOmtc(deviceId, rawName) {
        const name = String(rawName || '').trim();
        if (!name) throw new Error(this.t('device_rename_prompt'));
        const target = this._deviceViewerTarget(deviceId, this.allDevices)
            || this._deviceViewerTarget(deviceId, this.devices);
        if (!target) throw new Error(this.t('direct_device_unavailable'));
        const catalog = await this._requestDeviceCatalog(target, { op: 'rename_device', name });
        const saved = String(catalog?.device_name || name).trim();
        this._saveSyncedDeviceName(target.deviceId, saved);
        return { device_name: saved };
    }

    _syncDeviceCache(freshDevices, profileId = null) {
        if (!Array.isArray(freshDevices)) return;
        const current = Array.isArray(this.devices) ? this.devices : [];
        if (profileId) {
            this.devices = current
                .filter(item => item?.profile_id !== profileId)
                .concat(freshDevices);
            this._refreshSnapshotNotices?.();
            return;
        }
        if (this._workspaceProfiles?.length) {
            this.devices = freshDevices.concat(current.filter(item => !!item?.profile_id));
            this._refreshSnapshotNotices?.();
            return;
        }
        this.devices = freshDevices;
        this._refreshSnapshotNotices?.();
    }

    _isDeviceCatalogMigratedError(error) {
        if (!error) return false;
        const fields = [error.rawMessage, error.backendCode, error.message];
        return fields.some(value => String(value || '').includes('device_catalog_migrated'));
    }

    _mapDeviceCatalogSessions(target, rawSessions, deviceName) {
        const resolvedName = this._syncedDeviceName?.(target.deviceId) || target.name
            || (typeof deviceName === 'string' ? deviceName.trim() : '');
        return (rawSessions || []).map(session => ({
            ...session,
            device_id: target.deviceId,
            device_name: resolvedName,
            created_at: new Date(session.created_ms).toISOString(),
            updated_at: new Date(session.updated_ms).toISOString(),
            profile_id: target.profileId,
            id: target.deviceId + '~' + session.id,
            wire_id: session.id,
            wire_device_id: target.wireDeviceId || target.deviceId,
        }));
    }

    _deviceMuxKey(target, url) {
        return String(url || target.nodeUrl || target.wsUrl || '') + '|' + String(target.accountToken || '');
    }

    _closeDeviceMux(deviceId, reason = '') {
        const map = this._deviceMuxMap;
        const mux = map?.get(deviceId);
        if (mux) mux.destroy(null, { code: 1000, reason, wasClean: true });
    }

    _closeAllDeviceMuxes(reason = '') {
        const map = this._deviceMuxMap;
        if (!map) return;
        for (const mux of Array.from(map.values())) {
            mux.destroy(null, { code: 1000, reason, wasClean: true });
        }
        map.clear();
    }

    _supportsDeviceMux() {
        // Desktop omtn and browser WebSockets natively carry multiple sids on
        // one physical WS. Mobile omtn shells <= 5.0.1 pinned each native
        // ws_proxy DeviceStream to one sid; only enable mux on mobile shells
        // that explicitly advertise `ws_device_mux: true`.
        if (this._shellInfo?.mobile_shell === true && this._shellInfo?.ws_device_mux !== true) {
            return false;
        }
        return true;
    }

    _expireAllDeviceMuxCatalogs() {
        const map = this._deviceMuxMap;
        if (map) {
            for (const mux of map.values()) {
                mux.lastCatalogAt = 0;
            }
        }
        this._deviceCatalogCache?.clear();
    }

    _getFreshMuxCatalog(target) {
        const mux = this._deviceMuxMap?.get(target.deviceId);
        if (mux && mux.state === 'open' && mux.catalogAuthed && mux.lastCatalogRaw) {
            if (typeof document !== 'undefined' && document.hidden) {
                return this._mapDeviceCatalogSessions(target, mux.lastCatalogRaw.sessions, mux.lastCatalogRaw.device_name);
            }
            const ttl = mux.pushActive ? 60000 : 20000;
            if (Date.now() - mux.lastCatalogAt < ttl) {
                return this._mapDeviceCatalogSessions(target, mux.lastCatalogRaw.sessions, mux.lastCatalogRaw.device_name);
            }
            return null;
        }
        // When an idle catalog-only DeviceMux closed cleanly with no open
        // terminals, serve the recently cached snapshot so the 5-second
        // background session poll does not immediately reopen a WS (and for
        // remote Tailscale DERP links, avoid a 66s DERP + P2P punch loop).
        const cached = this._deviceCatalogCache?.get(target.deviceId);
        const idleTtl = (cached?.idleClosed && target?.derp && !target?.lan) ? 180000 : 60000;
        if (cached && (Date.now() - cached.at < idleTtl)) {
            return this._mapDeviceCatalogSessions(target, cached.sessions, cached.device_name);
        }
        return null;
    }

    _markDeviceTofuRejected(deviceId, durationMs = 60000) {
        if (!deviceId) return;
        const map = this._deviceTofuRejectedUntil ||= new Map();
        map.set(deviceId, Date.now() + durationMs);
    }

    _clearDeviceTofuRejected(deviceId) {
        if (!deviceId) return;
        this._deviceTofuRejectedUntil?.delete(deviceId);
    }

    _isDeviceTofuRejected(deviceId) {
        const until = this._deviceTofuRejectedUntil?.get(deviceId);
        if (!until) return false;
        if (Date.now() < until) return true;
        this._deviceTofuRejectedUntil.delete(deviceId);
        return false;
    }

    _shortenIdleDeviceMuxes() {
        const map = this._deviceMuxMap;
        if (!map) return;
        for (const mux of map.values()) {
            mux.scheduleIdleClose?.();
        }
    }

    _applyDeviceAcpPolicyMeta(deviceId, catalog) {
        if (!deviceId || !catalog || typeof catalog !== 'object') return;
        if (catalog.acp_policy && typeof catalog.acp_policy === 'object') {
            const raw = catalog.acp_policy;
            const hasAgentSettings = 'permission_mode' in raw
                || 'default_cwd' in raw
                || 'use_last_selection' in raw
                || 'agent_proxy' in raw
                || 'agent_defaults' in raw
                || 'last_selections' in raw
                || 'known_models' in raw;
            const prev = this._deviceAcpPolicies?.get?.(deviceId) || {};
            const normalized = {
                idle_sleep_secs: Number(raw.idle_sleep_secs ?? prev.idle_sleep_secs ?? 3600),
                memory_budget_pct: Number(raw.memory_budget_pct ?? prev.memory_budget_pct ?? 20),
                max_auto_retries: Number(raw.max_auto_retries ?? prev.max_auto_retries ?? 10),
                agent_proxy: raw.agent_proxy && typeof raw.agent_proxy === 'object' ? raw.agent_proxy : undefined,
                _has_agent_settings: hasAgentSettings || Boolean(prev._has_agent_settings),
                permission_mode: hasAgentSettings
                    ? String(raw.permission_mode || 'inherit')
                    : (prev.permission_mode || 'inherit'),
                default_cwd: hasAgentSettings
                    ? String(raw.default_cwd || '').trim()
                    : (prev.default_cwd || ''),
                use_last_selection: hasAgentSettings
                    ? Boolean(raw.use_last_selection)
                    : Boolean(prev.use_last_selection),
                agent_defaults: hasAgentSettings
                    ? (raw.agent_defaults && typeof raw.agent_defaults === 'object' ? raw.agent_defaults : {})
                    : (prev.agent_defaults || {}),
                last_selections: hasAgentSettings
                    ? (raw.last_selections && typeof raw.last_selections === 'object' ? raw.last_selections : {})
                    : (prev.last_selections || {}),
                known_models: hasAgentSettings
                    ? (raw.known_models && typeof raw.known_models === 'object' ? raw.known_models : {})
                    : (prev.known_models || {}),
            };
            (this._deviceAcpPolicies ||= new Map()).set(deviceId, normalized);
            if (hasAgentSettings) {
                this._hydrateDeviceAcpSettingsFromPolicy?.(deviceId, normalized);
            }
        }
        if (catalog.acp_memory_stats && typeof catalog.acp_memory_stats === 'object') {
            (this._deviceAcpMemoryStats ||= new Map()).set(deviceId, catalog.acp_memory_stats);
        }
    }

    async setDeviceAcpPolicy(deviceId, patch = {}) {
        const target = this._deviceViewerTarget?.(deviceId);
        if (!target || typeof this._requestDeviceCatalog !== 'function') {
            throw new Error(this._sessionT('device_settings_acp_policy_unsupported'));
        }
        const payload = { op: 'set_acp_policy' };
        if (patch.idle_sleep_secs !== undefined) payload.idle_sleep_secs = Number(patch.idle_sleep_secs);
        if (patch.memory_budget_pct !== undefined) payload.memory_budget_pct = Number(patch.memory_budget_pct);
        if (patch.permission_mode !== undefined) payload.permission_mode = String(patch.permission_mode || 'inherit');
        if (patch.default_cwd !== undefined) payload.default_cwd = String(patch.default_cwd || '').trim();
        if (patch.use_last_selection !== undefined) payload.use_last_selection = Boolean(patch.use_last_selection);
        if (patch.agent_proxy !== undefined) payload.agent_proxy = patch.agent_proxy;
        if (patch.max_auto_retries !== undefined) payload.max_auto_retries = Number(patch.max_auto_retries);
        if (patch.agent_defaults !== undefined) payload.agent_defaults = patch.agent_defaults;
        if (patch.last_selections !== undefined) payload.last_selections = patch.last_selections;
        if (patch.known_models !== undefined) payload.known_models = patch.known_models;
        const catalog = await this._requestDeviceCatalog(target, payload);
        this._applyDeviceAcpPolicyMeta(deviceId, catalog);
        return catalog;
    }

    _syncDeviceLlmProviders(deviceId, providers) {
        // omtc omits the field when the last provider is deleted. Keep an
        // explicit empty list so new views cannot fall back to stale metadata.
        const list = Array.isArray(providers) ? providers : [];
        (this._deviceLlmProviders ||= new Map()).set(deviceId, list);
        for (const entry of Object.values(this.terminals || {})) {
            const view = entry?.acpView;
            if (view?.session?.device_id !== deviceId) continue;
            view.setAvailableProviders(list.filter(p => this._llmProviderMatchesAgent(p, view.agentId)));
        }
    }

    async listDeviceLlmProvidersDetail(deviceId) {
        const target = this._deviceViewerTarget?.(deviceId);
        if (!target || typeof this._requestDeviceCatalog !== 'function') {
            throw new Error(this._sessionT('device_settings_acp_policy_unsupported'));
        }
        const catalog = await this._requestDeviceCatalog(target, { op: 'list_llm_providers_detail' });
        this._syncDeviceLlmProviders(deviceId, catalog?.llm_providers);
        return Array.isArray(catalog?.llm_providers_detail) ? catalog.llm_providers_detail : [];
    }

    async upsertDeviceLlmProvider(deviceId, provider) {
        const target = this._deviceViewerTarget?.(deviceId);
        if (!target || typeof this._requestDeviceCatalog !== 'function') {
            throw new Error(this._sessionT('device_settings_acp_policy_unsupported'));
        }
        const catalog = await this._requestDeviceCatalog(target, {
            op: 'upsert_llm_provider',
            provider,
        });
        this._syncDeviceLlmProviders(deviceId, catalog?.llm_providers);
        return Array.isArray(catalog?.llm_providers_detail) ? catalog.llm_providers_detail : [];
    }

    async deleteDeviceLlmProvider(deviceId, id) {
        const target = this._deviceViewerTarget?.(deviceId);
        if (!target || typeof this._requestDeviceCatalog !== 'function') {
            throw new Error(this._sessionT('device_settings_acp_policy_unsupported'));
        }
        const catalog = await this._requestDeviceCatalog(target, {
            op: 'delete_llm_provider',
            id: String(id || '').trim(),
        });
        this._syncDeviceLlmProviders(deviceId, catalog?.llm_providers);
        return Array.isArray(catalog?.llm_providers_detail) ? catalog.llm_providers_detail : [];
    }

    async testDeviceLlmProvider(deviceId, { id = '', protocol = 'openai', base_url = '', api_key = '', model = '' } = {}) {
        const target = this._deviceViewerTarget?.(deviceId);
        if (!target || typeof this._requestDeviceCatalog !== 'function') {
            throw new Error(this._sessionT('device_settings_acp_policy_unsupported'));
        }
        const payload = {
            op: 'test_llm_provider',
            protocol: String(protocol || 'openai'),
            base_url: String(base_url || '').trim(),
        };
        if (id) payload.id = String(id).trim();
        if (api_key) payload.api_key = String(api_key).trim();
        if (model) payload.model = String(model).trim();
        const catalog = await this._requestDeviceCatalog(target, payload);
        return catalog?.llm_test_result || { ok: false, latency_ms: 0, message: 'No test response' };
    }

    async migrateDeviceLlmProviders(sourceDeviceId, targetDeviceIds, providerIds, { overwrite = true } = {}) {
        const srcTarget = this._deviceViewerTarget?.(sourceDeviceId);
        if (!srcTarget || typeof this._requestDeviceCatalog !== 'function') {
            throw new Error(this._sessionT('device_settings_acp_policy_unsupported'));
        }
        const exportedCatalog = await this._requestDeviceCatalog(srcTarget, {
            op: 'export_llm_providers',
            ids: Array.isArray(providerIds) ? providerIds : [],
        });
        const exported = Array.isArray(exportedCatalog?.llm_providers_export)
            ? exportedCatalog.llm_providers_export
            : [];
        if (!exported.length) {
            return { totalImported: 0, succeededDevices: 0, failures: [] };
        }
        let totalImported = 0;
        let succeededDevices = 0;
        const failures = [];
        for (const dstId of (targetDeviceIds || [])) {
            const dstTarget = this._deviceViewerTarget?.(dstId);
            if (!dstTarget) {
                failures.push({ deviceId: dstId, error: this._sessionT('device_settings_acp_policy_unsupported') });
                continue;
            }
            try {
                const res = await this._requestDeviceCatalog(dstTarget, {
                    op: 'import_llm_providers',
                    providers: exported,
                    overwrite: Boolean(overwrite),
                });
                this._syncDeviceLlmProviders(dstId, res?.llm_providers);
                totalImported += Number(res?.llm_import_count || 0);
                succeededDevices += 1;
            } catch (err) {
                failures.push({ deviceId: dstId, error: String(err?.message || err || 'failed') });
            }
        }
        return { totalImported, succeededDevices, failures };
    }

    async toggleAcpSessionKeepAlive(sessionId) {
        this.hideContextMenu();
        const sid = sessionId || this.contextSessionId;
        if (!sid) return false;
        const session = (this.sessions || []).find(s => s.id === sid);
        if (!session || session.session_kind !== 'acp') return false;
        const next = !session.keep_alive;
        session.keep_alive = next;
        const entry = this.terminals?.[sid];
        if (entry?.isAcp && entry.acpView && typeof entry.acpView.sendCommand === 'function') {
            entry.acpView.keepAlive = next;
            entry.acpView._renderHeader?.();
            void entry.acpView.sendCommand({ op: 'set_keep_alive', keep_alive: next });
        }
        this.showToast?.(this._sessionT(next ? 'acp_keep_alive_enabled_toast' : 'acp_keep_alive_disabled_toast'), 1800);
        const target = this._deviceViewerTarget?.(session.device_id);
        if (target && typeof this._requestDeviceCatalog === 'function') {
            try {
                await this._requestDeviceCatalog(target, {
                    op: 'patch',
                    id: session.wire_id || session.id,
                    keep_alive: next,
                });
            } catch (err) {
                console.warn('toggleAcpSessionKeepAlive catalog patch:', err);
            }
        }
        return next;
    }

    _applyDeviceCatalogPush(mux, catalog) {
        if (!catalog || !Array.isArray(catalog.sessions)) return;
        this._syncCatalogDeviceName(mux.deviceId, catalog, mux.target?.name);
        this._saveSyncedDeviceMeta?.(mux.deviceId, catalog);
        if ('device_color_scheme' in catalog) {
            (this._deviceCatalogColorSyncSupported ||= new Set()).add(mux.deviceId);
            this._applySyncedDeviceColorScheme?.(
                mux.deviceId,
                catalog.device_color_scheme,
                Boolean(catalog.device_color_scheme_explicit)
            );
        }
        if (Array.isArray(catalog.acp_agents) && catalog.acp_agents.length) {
            (this._deviceAcpAgents ||= new Map()).set(mux.deviceId, catalog.acp_agents);
        } else {
            this._deviceAcpAgents?.delete(mux.deviceId);
        }
        this._syncDeviceLlmProviders(mux.deviceId, catalog?.llm_providers);
        this._applyDeviceAcpPolicyMeta(mux.deviceId, catalog);
        // Keep an open New Session modal's Agent & Provider dropdowns fresh even when
        // the catalog push is paginated (`catalog.next` triggers a follow-up fetch).
        const nsModal = document.getElementById('newSessionModal');
        if (nsModal && nsModal.style.display !== 'none'
            && document.getElementById('newSessionKind')?.value === 'acp'
            && this._selectedNewSessionDeviceId?.() === mux.deviceId) {
            this._renderNewSessionAcpAgents?.({ skipProbe: true });
            this._renderNewSessionAcpProviders?.(mux.deviceId);
        }
        mux.pushActive = true;
        if (typeof catalog.next === 'string' && catalog.next) {
            mux.lastCatalogAt = 0;
            this._deviceCatalogCache?.delete(mux.deviceId);
            const inFlight = this._deviceCatalogRequests?.get(mux.deviceId);
            if (inFlight && !inFlight.mutating) {
                this._deviceCatalogRequests.delete(mux.deviceId);
            }
            void this.fetchSessions?.();
            return;
        }
        mux.lastCatalogAt = Date.now();
        mux.lastCatalogRaw = { sessions: catalog.sessions, device_name: catalog.device_name || '' };
        (this._deviceCatalogCache ||= new Map()).set(mux.deviceId, {
            target: mux.target,
            sessions: catalog.sessions,
            device_name: catalog.device_name || '',
            at: mux.lastCatalogAt,
        });
        const pushSeqMap = this._deviceCatalogPushSeq ||= new Map();
        pushSeqMap.set(mux.deviceId, (pushSeqMap.get(mux.deviceId) || 0) + 1);
        const mapped = this._mapDeviceCatalogSessions(mux.target, catalog.sessions, catalog.device_name);
        const prevDeviceSessions = (this.sessions || []).filter(session => session.device_id === mux.deviceId);
        const others = (this.sessions || []).filter(session => session.device_id !== mux.deviceId);
        this._refreshSessionMetadata?.(mapped);
        this.sessions = others.concat(mapped);
        this._saveSessionSnapshot?.();
        this._resumeSnapshotViews?.();
        this._pruneSessionMetadataEdits?.();
        for (const s of mapped) {
            const existingEntry = this.terminals?.[s.id];
            if (!existingEntry) continue;
            if (s.session_kind === 'acp' && !existingEntry.isAcp) {
                this._reconcileAcpTerminalEntry?.(s.id);
            }
            if (this.terminals?.[s.id]) this.applyTerminalTheme?.(s.id);
        }
        this._noteSessionFirstSeen?.(this.sessions, { prune: true });
        const prevDeviceSids = new Set(prevDeviceSessions.map(s => s.id));
        const liveDeviceSids = new Set(mapped.map(s => s.id));
        if (typeof this._pruneClosedSessionTerminals === 'function') {
            this._pruneClosedSessionTerminals(this.sessions, (sid) =>
                prevDeviceSids.has(sid) && !liveDeviceSids.has(sid));
        }
        this._markDeviceLive?.(mux.deviceId);
        this.renderSessionList?.();
        this._resumeWindowSession?.();
        if (this._pendingNormalSessionKey) this._restoreRememberedNormalSession(this._pendingNormalSessionKey);
    }

    _recordPublicStunDrop(target, path) {
        if (this._mobilePaused || globalThis.navigator?.onLine === false) return;
        if (path !== 'derp-relay' && !path?.startsWith('p2p-')) return;
        const now = Date.now();
        const history = this._publicStunDrops ||= new Map();
        const state = history.get(target.deviceId) || { drops: [] };
        state.drops = state.drops.filter(at => now - at <= 90000);
        state.drops.push(now);
        history.set(target.deviceId, state);
    }

    _getOrCreateDeviceMux(target, preferredUrl = null, deviceProxy = null) {
        if (this._mobilePaused) throw new Error('mobile transport suspended');
        const map = this._deviceMuxMap ||= new Map();
        const primaryUrl = preferredUrl || target.nodeUrl || target.wsUrl;
        const fallbackUrl = (preferredUrl && preferredUrl !== target.wsUrl)
            ? target.wsUrl
            : (target.nodeUrl && target.wsUrl && target.nodeUrl !== target.wsUrl ? target.wsUrl : null);
        const connKey = this._deviceMuxKey(target, primaryUrl);
        const existing = map.get(target.deviceId);
        if (existing && existing.state !== 'closed') {
            existing.target = target;
            // Reuse live connection even if nodeUrl changed while sessions are open;
            // if the device moved nodes, the server drops the old socket cleanly.
            if (existing.connKey === connKey || existing.hasTerminalChannels()) {
                return existing;
            }
            existing.destroy(null, { code: 1000, reason: 'target_changed', wasClean: true });
        }

        const app = this;
        const shared = this._shellInfo?.shared_device_mux === true
            && (!target.relay || (primaryUrl.startsWith('wss://') && !!(target.profileId || target.protocols?.length)));
        const controlSid = '@device/' + (shared ? crypto.randomUUID() : target.deviceId.replace('~', '-'));
        const wsFactory = (typeof window !== 'undefined' && window.__omtNewWebSocket)
            || ((u, p) => new WebSocket(u, p));

        const mux = {
            deviceId: target.deviceId,
            target,
            connKey,
            controlSid,
            activeUrl: primaryUrl,
            fallbackUrl,
            triedFallback: false,
            deviceProxy,
            ws: null,
            state: 'connecting',
            opened: false,
            channels: new Map(),
            catalogChannel: null,
            catalogAuthed: false,
            catalogAuthGen: 0,
            catalogRxSeq: -1,
            receivedFrames: 0,
            silentCatalogTimeouts: 0,
            catalogTimeouts: 0,
            catalogAuthPromise: null,
            catalogAuthResolve: null,
            catalogAuthReject: null,
            catalogPendingRpc: new Map(),
            catalogQueue: Promise.resolve(),
            pendingDetach: new Map(),
            deferredDetaches: new Set(),
            idleTimer: null,
            lastWsError: null,
            lastCatalogAt: 0,
            lastCatalogRaw: null,
            pushActive: false,
            activeTimeout: null,
            detectSilentSocket(received, error) {
                if (mux.receivedFrames !== received || mux.catalogPendingRpc.size || !mux.opened) return false;
                if (++mux.silentCatalogTimeouts < 2) return false;
                (app._stalledDeviceSockets ||= new Set()).add(mux.deviceId);
                error.omtSilentPath = true;
                mux.destroy(error);
                return true;
            },
            hasTerminalChannels() {
                for (const key of mux.channels.keys()) {
                    if (key !== controlSid) return true;
                }
                return false;
            },
            cancelIdleClose() {
                if (mux.idleTimer) {
                    clearTimeout(mux.idleTimer);
                    mux.idleTimer = null;
                }
            },
            scheduleIdleClose() {
                mux.cancelIdleClose();
                if (mux.state === 'closed' || mux.hasTerminalChannels()) return;
                // Never close an idle socket while catalog auth (e.g. a TOFU
                // ceremony or trust queue wait) is in progress.
                if (mux.catalogAuthPromise && !mux.catalogAuthed) return;
                const delayMs = (typeof document !== 'undefined' && document.hidden) ? 15000 : 60000;
                mux.idleTimer = setTimeout(() => {
                    mux.idleTimer = null;
                    if (mux.state !== 'closed' && !mux.hasTerminalChannels()
                        && mux.catalogPendingRpc.size === 0
                        && !(mux.catalogAuthPromise && !mux.catalogAuthed)) {
                        // Refresh cache timestamp at idle-close time: while the
                        // mux stayed open (with pushActive updates), lastCatalogRaw
                        // remained current until now; leaving `at` at initial fetch
                        // caused an immediate reconnect 5s later (66s churn loop).
                        if (mux.lastCatalogRaw) {
                            (app._deviceCatalogCache ||= new Map()).set(mux.deviceId, {
                                target: mux.target,
                                sessions: mux.lastCatalogRaw.sessions,
                                device_name: mux.lastCatalogRaw.device_name || '',
                                at: Date.now(),
                                idleClosed: true,
                            });
                        }
                        mux.destroy(null, { code: 1000, reason: 'idle_catalog', wasClean: true });
                    }
                }, delayMs);
            },
            resetCatalog(err) {
                mux.catalogAuthGen += 1;
                mux.catalogRxSeq = -1;
                mux.catalogAuthed = false;
                mux.catalogTimeouts = 0;
                const error = err || new Error(app.t('direct_device_unavailable'));
                if (mux.catalogAuthReject) {
                    const rej = mux.catalogAuthReject;
                    mux.catalogAuthResolve = null;
                    mux.catalogAuthReject = null;
                    mux.catalogAuthPromise = null;
                    rej(error);
                } else {
                    mux.catalogAuthPromise = null;
                }
                for (const [reqId, pending] of Array.from(mux.catalogPendingRpc.entries())) {
                    mux.catalogPendingRpc.delete(reqId);
                    clearTimeout(pending.timer);
                    clearTimeout(pending.userWaitTimer);
                    pending.reject(error);
                }
                const oldCh = mux.catalogChannel;
                mux.catalogChannel = null;
                if (oldCh && mux.channels.get(controlSid) === oldCh) {
                    mux.channels.delete(controlSid);
                    oldCh.readyState = 3;
                }
                if (app.terminals?.[controlSid]?.ws === oldCh) {
                    app._e2eCleanup?.(controlSid);
                    delete app.terminals[controlSid];
                }
            },
            sendDetachFor(wireSid) {
                if (!wireSid || wireSid === controlSid) return Promise.resolve();
                let detachWireDone = Promise.resolve();
                if (mux.state === 'open') {
                    if (mux.catalogAuthed && app._e2e?.[controlSid]?.currentKey && mux.catalogChannel?.readyState === 1) {
                        mux.deferredDetaches.delete(wireSid);
                        let resolveDetach;
                        const detachPromise = new Promise(resolve => { resolveDetach = resolve; });
                        mux.pendingDetach.set(wireSid, detachPromise);
                        const finish = () => {
                            if (mux.pendingDetach.get(wireSid) === detachPromise) {
                                mux.pendingDetach.delete(wireSid);
                            }
                            resolveDetach();
                        };
                        try {
                            const payload = new TextEncoder().encode(JSON.stringify({ op: 'detach', id: wireSid }));
                            const queued = app._sendFrame(mux.catalogChannel, {
                                sid: controlSid,
                                reqId: crypto.randomUUID(),
                                type: app._Proto.MsgType.TYPE_LIST_SESSIONS,
                            }, payload, finish);
                            if (!queued) finish();
                            else setTimeout(finish, 2000);
                        } catch (_) {
                            finish();
                        }
                        detachWireDone = detachPromise;
                    } else if (!mux.hasTerminalChannels()) {
                        // Catalog channel is not authed and no other terminals use
                        // this physical WS: close it so omtc cleans up all state.
                        mux.destroy(null, { code: 1000, reason: 'last_session_detached', wasClean: true });
                    } else {
                        mux.deferredDetaches.add(wireSid);
                    }
                }
                // Wait for the detach frame (if any) to enter the native send
                // queue before asking mobile ws_proxy to drop the session and
                // release its Play billing quota slot.
                return detachWireDone.then(() => mux.ws?.detachSession?.(wireSid));
            },
            destroy(err, closeEvent) {
                if (mux.state === 'closed') return;
                mux.state = 'closed';
                mux.cancelIdleClose();
                if (map.get(mux.deviceId) === mux) map.delete(mux.deviceId);
                const rawWs = mux.ws;
                mux.ws = null;
                if (target.publicStunOnly && mux.opened && !mux.sustainedRelay
                    && (err?.omtSilentPath || closeEvent?.code === 1006)) {
                    app._recordPublicStunDrop(target, rawWs?.transportPath);
                }
                if (rawWs) {
                    rawWs.onopen = rawWs.onmessage = rawWs.onerror = rawWs.onclose = null;
                    // Catalog deadlines expire well before the native socket's idle timer.
                    // Only report a silent path, never an idle close or slow agent operation.
                    try {
                        if (mux.target.derp && err?.omtSilentPath) rawWs.close(4003, 'relay path recovery');
                        else rawWs.close();
                    } catch (_) {}
                }
                if (app.terminals?.[controlSid]?.ws === mux.catalogChannel) {
                    app._e2eCleanup?.(controlSid);
                    delete app.terminals[controlSid];
                }
                const error = err || new Error(app.t('direct_device_unavailable'));
                if (error && error.omtBeforeOpen === undefined) {
                    error.omtBeforeOpen = !mux.opened && !mux.triedFallback;
                }
                mux.catalogAuthGen += 1;
                mux.catalogRxSeq = -1;
                if (mux.catalogAuthReject) {
                    const rej = mux.catalogAuthReject;
                    mux.catalogAuthResolve = null;
                    mux.catalogAuthReject = null;
                    mux.catalogAuthPromise = null;
                    rej(error);
                } else {
                    mux.catalogAuthPromise = null;
                }
                for (const [reqId, pending] of Array.from(mux.catalogPendingRpc.entries())) {
                    mux.catalogPendingRpc.delete(reqId);
                    clearTimeout(pending.timer);
                    clearTimeout(pending.userWaitTimer);
                    pending.reject(error);
                }
                clearTimeout(mux.refreshTimer);
                mux.pendingDetach.clear();
                mux.deferredDetaches.clear();
                const chans = Array.from(mux.channels.values());
                mux.channels.clear();
                mux.catalogChannel = null;
                mux.catalogAuthed = false;
                mux.catalogTimeouts = 0;
                for (const ch of chans) {
                    if (ch.readyState === 3) continue;
                    ch.readyState = 3;
                    ch.privateWs?.close();
                    if (err) ch._emit('error', err);
                    ch._emit('close', closeEvent || { code: 1006, reason: '', wasClean: false });
                }
            },
            openPhysical(url) {
                const p2pEnabled = mux.target.derp
                    ? (app._p2pAllowedForDerpDevice ? app._p2pAllowedForDerpDevice(mux.deviceId) : true)
                    : undefined;
                mux._p2pEnabled = p2pEnabled;
                const createSocket = pooled => wsFactory(
                    url,
                    mux.target.protocols,
                    mux.deviceProxy,
                    mux.target.profileId || mux.target.socketProfileId,
                    mux.target.accountEndpointId,
                    mux.target.accountToken,
                    shared ? { nativeDevice: true, sharedMux: pooled, p2pEnabled,
                        connectTimeoutMs: mux.target.derp ? 32000 : undefined }
                        : mux.target.derp ? { connectTimeoutMs: 32000, p2pEnabled } : null,
                );
                mux.privateSocket = () => createSocket(false);
                const bypassPool = app._stalledDeviceSockets?.delete(mux.deviceId);
                const rawWs = createSocket(!bypassPool);
                if (shared) rawWs.addEventListener?.('catalog', () => {
                    if (mux.ws !== rawWs || !mux.catalogAuthed) return;
                    clearTimeout(mux.refreshTimer);
                    mux.refreshTimer = setTimeout(async () => {
                        if (mux.ws !== rawWs || !mux.catalogAuthed) return;
                        const seq = app._deviceCatalogPushSeq?.get(mux.deviceId);
                        try {
                            const catalog = await app._exchangeDeviceCatalogMux(mux.target, url, null, null, { passive: true });
                            if (mux.ws === rawWs && seq === app._deviceCatalogPushSeq?.get(mux.deviceId)) {
                                app._applyDeviceCatalogPush(mux, catalog);
                            }
                        } catch (_) { mux.lastCatalogAt = 0; }
                    }, 80);
                });
                rawWs.binaryType = 'arraybuffer';
                if (mux.target.derp && typeof rawWs.addEventListener === 'function') {
                    rawWs.addEventListener('path', () => {
                        app.renderDeviceList?.();
                    });
                }
                mux.ws = rawWs;
                mux.activeUrl = url;
                rawWs.onopen = () => {
                    if (mux.ws !== rawWs || mux.state === 'closed') return;
                    mux.state = 'open';
                    mux.opened = true;
                    mux.openedAt = Date.now();
                    for (const ch of Array.from(mux.channels.values())) {
                        if (ch.readyState === 0) ch.open();
                    }
                    mux.scheduleIdleClose();
                };
                rawWs.onmessage = (event) => {
                    if (mux.ws !== rawWs || mux.state === 'closed') return;
                    try {
                        const frame = new Uint8Array(event.data);
                        if (frame.length < 2) return;
                        const hdrLen = (frame[0] << 8) | frame[1];
                        if (2 + hdrLen > frame.length) return;
                        const header = app._Proto.Header.decode(frame.subarray(2, 2 + hdrLen));
                        const ch = mux.channels.get(header.sid);
                        if (ch && ch.readyState === 1) {
                            mux.receivedFrames++;
                            // Punch-only nodes also report derp-relay during the 15s startup window.
                            if (target.publicStunOnly && !mux.sustainedRelay && rawWs.transportPath === 'derp-relay'
                                && Date.now() - mux.openedAt > 20000) {
                                mux.sustainedRelay = true;
                                app._publicStunDrops?.get(target.deviceId)?.drops.splice(0);
                            }
                            mux.silentCatalogTimeouts = 0;
                            if (header.sid !== controlSid) {
                                const cachedDev = (app.allDevices || []).find(d => d?.id === mux.deviceId)
                                    || (app.devices || []).find(d => d?.id === mux.deviceId);
                                if (!app._deviceCatalogOnline?.has(mux.deviceId) || (cachedDev && !cachedDev.connected)) {
                                    app._markDeviceLive?.(mux.deviceId);
                                }
                            }
                            ch._emit('message', event);
                        }
                    } catch (_) {}
                };
                const handleClose = (ev) => {
                    if (mux.ws !== rawWs || mux.state === 'closed') return;
                    const err = mux.lastWsError;
                    mux.lastWsError = null;
                    if (!mux.opened && !mux.triedFallback && mux.fallbackUrl && mux.fallbackUrl !== mux.activeUrl) {
                        mux.triedFallback = true;
                        rawWs.onopen = rawWs.onmessage = rawWs.onerror = rawWs.onclose = null;
                        try { rawWs.close(); } catch (_) {}
                        mux.openPhysical(mux.fallbackUrl);
                        return;
                    }
                    mux.destroy(err, ev);
                };
                // Defer teardown to onclose so structured close codes (e.g.
                // 4400 terminal-stream-quota emitted right after error by
                // TauriWebSocket._failConnect) are preserved instead of being
                // overwritten with 1006.
                rawWs.onerror = () => {
                    if (mux.ws !== rawWs || mux.state === 'closed') return;
                    mux.lastWsError = new Error(app.t('direct_device_unavailable'));
                };
                rawWs.onclose = (ev) => handleClose(ev);
                rawWs.addEventListener?.('quota', (ev) => {
                    if (mux.ws !== rawWs || mux.state === 'closed' || !ev?.sid) return;
                    const ch = mux.channels.get(ev.sid);
                    if (!ch || ch.readyState === 3) return;
                    ch.readyState = 3;
                    mux.channels.delete(ev.sid);
                    mux.scheduleIdleClose();
                    ch._emit('close', {
                        code: ev.code || 4400,
                        reason: ev.reason || 'terminal-stream-quota',
                        wasClean: false,
                    });
                });
            },
            attachChannel(wireSid, isControl = false) {
                if (!isControl) {
                    mux.deferredDetaches.delete(wireSid);
                    mux.cancelIdleClose();
                }
                const prev = mux.channels.get(wireSid);
                if (prev && prev.readyState !== 3) {
                    prev.readyState = 3;
                    prev.privateWs?.close();
                    mux.channels.delete(wireSid);
                    const prevClose = prev.onclose;
                    const prevListeners = prev._listeners.close.slice();
                    prev.onopen = prev.onmessage = prev.onerror = prev.onclose = null;
                    prev._listeners.open.length = 0;
                    prev._listeners.message.length = 0;
                    prev._listeners.error.length = 0;
                    prev._listeners.close.length = 0;
                    const ev = { code: 1000, reason: 'replaced', wasClean: true };
                    queueMicrotask(() => {
                        if (typeof prevClose === 'function') {
                            try { prevClose(ev); } catch (_) {}
                        }
                        for (const entry of prevListeners) {
                            try { entry.fn(ev); } catch (_) {}
                        }
                    });
                }
                const ch = {
                    readyState: 0,
                    binaryType: 'arraybuffer',
                    onopen: null,
                    onmessage: null,
                    onerror: null,
                    onclose: null,
                    _listeners: { open: [], message: [], error: [], close: [] },
                    addEventListener(type, fn, opts) {
                        if (typeof fn !== 'function') return;
                        const list = ch._listeners[type];
                        if (!list || list.some(entry => entry.fn === fn)) return;
                        list.push({ fn, once: !!(opts && opts.once) });
                    },
                    removeEventListener(type, fn) {
                        const list = ch._listeners[type];
                        if (!list) return;
                        const idx = list.findIndex(entry => entry.fn === fn);
                        if (idx !== -1) list.splice(idx, 1);
                    },
                    _emit(type, ev) {
                        const handler = ch['on' + type];
                        if (typeof handler === 'function') {
                            try { handler(ev); } catch (_) {}
                        }
                        const list = ch._listeners[type];
                        if (!list || !list.length) return;
                        const snapshot = list.slice();
                        for (const entry of snapshot) {
                            if (entry.once) {
                                const idx = list.indexOf(entry);
                                if (idx !== -1) list.splice(idx, 1);
                            }
                            try { entry.fn(ev); } catch (_) {}
                        }
                    },
                    async open() {
                        const current = () => ch.readyState === 0 && mux.state === 'open'
                            && mux.channels.get(wireSid) === ch;
                        const ready = () => {
                            if (!current()) return;
                            ch.readyState = 1;
                            ch._emit('open', {});
                        };
                        if (isControl || !mux.ws?.claimSession) return ready();
                        try {
                            ch.claimed = await mux.ws.claimSession(wireSid);
                            if (!current()) return;
                            if (ch.claimed) return ready();
                            // One physical viewer has only one E2E key per sid.
                            // A second view of that sid needs an independent link.
                            const ws = ch.privateWs = mux.privateSocket();
                            ws.binaryType = 'arraybuffer';
                            ws.onopen = ready;
                            ws.onmessage = ev => { if (ch.readyState === 1) ch._emit('message', ev); };
                            ws.onerror = ev => ch._emit('error', ev);
                            ws.onclose = ev => ch.close(ev.code, ev.reason);
                        } catch (err) {
                            if (current()) {
                                ch._emit('error', err);
                                ch.close(1006, 'device channel unavailable');
                            }
                        }
                    },
                    get bufferedAmount() {
                        return (ch.privateWs || mux.ws)?.bufferedAmount || 0;
                    },
                    send(data) {
                        if (ch.readyState !== 1 || mux.state !== 'open' || !mux.ws) {
                            throw new Error('DeviceMux channel is not open');
                        }
                        const pendingDetach = !isControl && mux.pendingDetach.get(wireSid);
                        const transmit = () => {
                            if (ch.readyState !== 1 || mux.state !== 'open' || !mux.ws) return;
                            if (ch.privateWs) ch.privateWs.send(data);
                            else if (isControl) mux.ws.send(data);
                            else mux.ws.send(data, wireSid);
                        };
                        if (pendingDetach) {
                            pendingDetach.then(() => {
                                try { transmit(); } catch (_) {}
                            });
                            return;
                        }
                        transmit();
                    },
                    close(code = 1000, reason = '') {
                        if (ch.readyState === 3) return;
                        ch.readyState = 3;
                        if (mux.channels.get(wireSid) === ch) {
                            mux.channels.delete(wireSid);
                        }
                        if (!isControl) {
                            ch.privateWs?.close();
                            const detachDone = mux.ws?.claimSession && !ch.claimed
                                ? null : mux.sendDetachFor(wireSid);
                            mux.scheduleIdleClose();
                            // Emit close only after native quota release (if any)
                            // settles, so split_view's close-listener handoff
                            // never races ahead of Play quota release.
                            Promise.resolve(detachDone).finally(() => {
                                ch._emit('close', { code, reason, wasClean: true });
                            });
                            return;
                        }
                        queueMicrotask(() => {
                            ch._emit('close', { code, reason, wasClean: true });
                        });
                    },
                };
                mux.channels.set(wireSid, ch);
                if (mux.state === 'open') {
                    queueMicrotask(() => {
                        if (ch.readyState === 0 && mux.state === 'open' && mux.channels.get(wireSid) === ch) {
                            ch.open();
                        }
                    });
                }
                return ch;
            },
        };
        map.set(target.deviceId, mux);
        mux.openPhysical(primaryUrl);
        return mux;
    }

    _openDeviceMuxChannel(target, wireSid, deviceProxy = null, preferDirected = true) {
        const preferredUrl = (preferDirected && target.nodeUrl) || target.wsUrl;
        const mux = this._getOrCreateDeviceMux(target, preferredUrl, deviceProxy);
        return mux.attachChannel(wireSid, false);
    }

    _ensureDeviceMuxCatalog(mux, notifyUserWait, { passive = false } = {}) {
        const sid = mux.controlSid;
        if (mux.catalogAuthed && mux.state === 'open' && this._e2e?.[sid]?.currentKey && mux.catalogChannel?.readyState === 1) {
            return Promise.resolve(mux.catalogChannel);
        }
        if (mux.catalogAuthPromise) return mux.catalogAuthPromise;

        const received = mux.receivedFrames;
        const authGen = (mux.catalogAuthGen += 1);
        mux.catalogRxSeq = -1;
        const failCatalog = (err) => {
            if (mux.hasTerminalChannels()) {
                mux.resetCatalog(err);
            } else {
                mux.destroy(err);
            }
        };
        const ch = mux.catalogChannel = mux.attachChannel(sid, true);
        const entry = {
            ws: ch,
            deviceViewerTarget: mux.target,
            workspaceProfileId: mux.target.profileId,
            passiveTofu: Boolean(passive),
            deviceRequestReject: (err) => failCatalog(err),
        };
        Object.defineProperty(this.terminals, sid, { value: entry, configurable: true });

        const authTimeout = { timer: null, deadline: 0, remaining: 0, userWaitTimer: null };
        let settled = false;
        const authMs = mux.target.derp ? 32000 : (mux.target.relay ? 12000 : 8000);
        const armAuthTimeout = (ms) => {
            if (settled) return;
            clearTimeout(authTimeout.timer);
            clearTimeout(authTimeout.userWaitTimer);
            authTimeout.deadline = Date.now() + ms;
            authTimeout.timer = setTimeout(() => {
                authTimeout.timer = null;
                const error = new Error(this.t('direct_device_timeout'));
                error.omtBeforeOpen = !mux.opened;
                if (mux.hasTerminalChannels() && mux.detectSilentSocket(received, error)) return;
                error.omtSilentPath = mux.opened && mux.receivedFrames === received;
                failCatalog(error);
            }, ms);
        };
        entry._suspendDeviceCatalogTimeout = () => {
            mux.cancelIdleClose();
            if (!authTimeout.timer) return;
            clearTimeout(authTimeout.timer);
            authTimeout.timer = null;
            authTimeout.remaining = Math.max(5000, authTimeout.deadline - Date.now());
            authTimeout.userWaitTimer = setTimeout(() => notifyUserWait?.(), 0);
        };
        entry._resumeDeviceCatalogTimeout = () => {
            if (settled || authTimeout.timer) return;
            armAuthTimeout(authTimeout.remaining || 5000);
        };

        mux.catalogAuthPromise = new Promise((resolve, reject) => {
            mux.catalogAuthResolve = (val) => {
                settled = true;
                clearTimeout(authTimeout.timer);
                clearTimeout(authTimeout.userWaitTimer);
                mux.catalogAuthResolve = null;
                mux.catalogAuthReject = null;
                resolve(val);
            };
            mux.catalogAuthReject = (err) => {
                settled = true;
                clearTimeout(authTimeout.timer);
                clearTimeout(authTimeout.userWaitTimer);
                mux.catalogAuthResolve = null;
                mux.catalogAuthReject = null;
                reject(err);
            };
            armAuthTimeout(authMs);
            ch.onopen = () => {
                if (mux.catalogAuthGen !== authGen || mux.state === 'closed') return;
                if (mux.target.derp) armAuthTimeout(8000);
                this._e2eStartAuth(sid, ch).catch(err => failCatalog(err));
            };
            ch.onmessage = (event) => {
                mux.catalogQueue = mux.catalogQueue.then(async () => {
                    if (mux.state === 'closed' || mux.catalogAuthGen !== authGen || this.terminals[sid] !== entry) return;
                    const P = this._Proto;
                    const frame = new Uint8Array(event.data);
                    const { header, body } = this._decodeFrame(frame);
                    if (header.sid !== sid) return;
                    if (header.type === P.MsgType.TYPE_AUTH) {
                        await this._e2eHandleAuthReply(sid, header, P.AuthBody.decode(body), ch);
                    } else if (header.type === P.MsgType.TYPE_SESSION_KEY) {
                        await this._e2eHandleSessionKey(sid, header, body, ch);
                        if (mux.state === 'closed' || mux.catalogAuthGen !== authGen || this._deviceMuxMap?.get(mux.deviceId) !== mux) return;
                        if (!mux.catalogAuthed && this._e2e?.[sid]?.currentKey) {
                            mux.catalogAuthed = true;
                            mux.catalogRxSeq = -1;
                            mux.catalogAuthResolve?.(ch);
                            // Flush any deferred detaches for sessions that detached
                            // before catalog auth finished and have not re-attached.
                            if (mux.deferredDetaches.size > 0) {
                                const deferred = Array.from(mux.deferredDetaches);
                                mux.deferredDetaches.clear();
                                for (const detachSid of deferred) {
                                    if (!mux.channels.has(detachSid)) {
                                        mux.sendDetachFor(detachSid);
                                    }
                                }
                            }
                        }
                    } else if (header.type === P.MsgType.TYPE_LIST_SESSIONS_REPLY
                        && header.kv && this._e2e?.[sid]?.currentKey) {
                        const hasSeq = header.seq !== undefined && header.seq !== null;
                        const seq = hasSeq ? Number(header.seq) : -1;
                        if (hasSeq && seq <= mux.catalogRxSeq) {
                            // Drop replayed catalog frame (including seq 0).
                            return;
                        }
                        const hdrBytes = frame.subarray(2, 2 + ((frame[0] << 8) | frame[1]));
                        const data = await this._e2eDecrypt(this._e2e[sid], hdrBytes, body);
                        // Re-verify ownership after async WebCrypto decrypt.
                        if (mux.state === 'closed' || mux.catalogAuthGen !== authGen
                            || this._deviceMuxMap?.get(mux.deviceId) !== mux || this.terminals[sid] !== entry) {
                            return;
                        }
                        if (hasSeq) mux.catalogRxSeq = seq;
                        mux.catalogTimeouts = 0;
                        const catalog = JSON.parse(new TextDecoder().decode(data));
                        if (header.reqId === '__push__') {
                            this._applyDeviceCatalogPush(mux, catalog);
                            return;
                        }
                        const pending = mux.catalogPendingRpc.get(header.reqId);
                        if (!pending) return;
                        const rejectPending = (err) => {
                            mux.catalogPendingRpc.delete(header.reqId);
                            clearTimeout(pending.timer);
                            clearTimeout(pending.userWaitTimer);
                            if (!mux.idleTimer && !mux.hasTerminalChannels()) {
                                mux.scheduleIdleClose();
                            }
                            pending.reject(err);
                        };
                        if (typeof catalog.error === 'string' && catalog.error) {
                            rejectPending(new Error(catalog.error));
                            return;
                        }
                        if (!Array.isArray(catalog.sessions)) {
                            rejectPending(new Error(this.t('direct_device_catalog_error')));
                            return;
                        }
                        if (pending.cursors.size === 0 && !pending.operation) {
                            if ('device_color_scheme' in catalog) {
                                (this._deviceCatalogColorSyncSupported ||= new Set()).add(mux.deviceId);
                                this._applySyncedDeviceColorScheme?.(
                                    mux.deviceId,
                                    catalog.device_color_scheme,
                                    Boolean(catalog.device_color_scheme_explicit)
                                );
                            }
                            if (Array.isArray(catalog.acp_agents) && catalog.acp_agents.length) {
                                (this._deviceAcpAgents ||= new Map()).set(mux.deviceId, catalog.acp_agents);
                            } else {
                                this._deviceAcpAgents?.delete(mux.deviceId);
                            }
                            this._syncDeviceLlmProviders(mux.deviceId, catalog?.llm_providers);
                            this._applyDeviceAcpPolicyMeta(mux.deviceId, catalog);
                        }
                        if (pending.operation?.op === 'agent_resources' || pending.operation?.op === 'list_dir' || pending.operation?.op === 'list_acp_sessions') {
                            mux.catalogPendingRpc.delete(header.reqId);
                            clearTimeout(pending.timer);
                            clearTimeout(pending.userWaitTimer);
                            if (!mux.idleTimer && !mux.hasTerminalChannels()) {
                                mux.scheduleIdleClose();
                            }
                            pending.resolve(catalog);
                            return;
                        }
                        pending.parts.push(...catalog.sessions);
                        if (typeof catalog.next === 'string' && catalog.next) {
                            if (pending.operation || pending.cursors.has(catalog.next)) {
                                rejectPending(new Error(this.t('direct_device_catalog_error')));
                                return;
                            }
                            pending.cursors.add(catalog.next);
                            const pageBytes = new TextEncoder().encode(JSON.stringify({ op: 'list', after: catalog.next }));
                            if (!this._sendFrame(ch, { sid, reqId: header.reqId, type: P.MsgType.TYPE_LIST_SESSIONS }, pageBytes)) {
                                rejectPending(new Error(this.t('direct_device_unavailable')));
                                return;
                            }
                        } else {
                            mux.catalogPendingRpc.delete(header.reqId);
                            clearTimeout(pending.timer);
                            clearTimeout(pending.userWaitTimer);
                            if (!pending.operation && pending.pushSeq === this._deviceCatalogPushSeq?.get(mux.deviceId)) {
                                mux.lastCatalogAt = Date.now();
                                mux.lastCatalogRaw = { sessions: pending.parts, device_name: catalog.device_name };
                                (this._deviceCatalogCache ||= new Map()).set(mux.deviceId, {
                                    target: mux.target,
                                    sessions: pending.parts,
                                    device_name: catalog.device_name,
                                    at: mux.lastCatalogAt,
                                });
                            } else if (pending.operation) {
                                mux.lastCatalogAt = 0;
                                mux.lastCatalogRaw = null;
                                this._deviceCatalogCache?.delete(mux.deviceId);
                            }
                            if (!mux.idleTimer && !mux.hasTerminalChannels()) {
                                mux.scheduleIdleClose();
                            }
                            pending.resolve({ ...catalog, sessions: pending.parts });
                        }
                    }
                }).catch(err => {
                    // Any decrypt/protocol failure on the catalog channel means its
                    // E2E state is out of sync; reset the control channel so the next
                    // poll re-authenticates instead of failing forever on a broken key.
                    failCatalog(err);
                });
            };
        });
        return mux.catalogAuthPromise;
    }

    async _exchangeDeviceCatalogMux(target, url, operation, notifyUserWait, { passive = false } = {}) {
        const mux = this._getOrCreateDeviceMux(target, url);
        const ch = await this._ensureDeviceMuxCatalog(mux, notifyUserWait, { passive: Boolean(passive && !operation) });
        const sid = mux.controlSid;
        const reqId = crypto.randomUUID();
        const timeoutMs = operation?.op === 'repair_acp_adapter' ? 135000 : operation?.op === 'agent_resources' ? 45000 : operation?.op === 'list_acp_sessions'
            ? 45000
            : (operation
                ? (target.relay ? 30000 : 18000)
                : (target.relay ? 8000 : 6000));
        return new Promise((resolve, reject) => {
            const pending = {
                resolve,
                reject,
                operation,
                pushSeq: this._deviceCatalogPushSeq?.get(mux.deviceId),
                parts: [],
                cursors: new Set(),
                timer: null,
                userWaitTimer: null,
            };
            const received = mux.receivedFrames;
            pending.timer = setTimeout(() => {
                mux.catalogPendingRpc.delete(reqId);
                const error = new Error(this.t('direct_device_timeout'));
                error.omtBeforeOpen = false;
                // A live tab alone does not prove that the return path still works.
                // Count only non-overlapping list reads with no incoming frames.
                if (mux.catalogPendingRpc.size === 0) {
                    if (!mux.hasTerminalChannels()) {
                        error.omtSilentPath = !operation && mux.receivedFrames === received;
                        mux.destroy(error);
                    } else if (!operation) {
                        const destroyed = mux.detectSilentSocket(received, error);
                        // Other channels may still receive frames while only the catalog
                        // control channel is wedged; reset catalog after 2 consecutive timeouts.
                        if (!destroyed && mux.receivedFrames !== received && ++mux.catalogTimeouts >= 2) {
                            mux.resetCatalog(error);
                        }
                    }
                }
                reject(error);
            }, timeoutMs);
            mux.catalogPendingRpc.set(reqId, pending);
            const data = operation ? new TextEncoder().encode(JSON.stringify(operation)) : undefined;
            if (!this._sendFrame(ch, { sid, reqId, type: this._Proto.MsgType.TYPE_LIST_SESSIONS }, data)) {
                mux.catalogPendingRpc.delete(reqId);
                clearTimeout(pending.timer);
                const error = new Error(this.t('direct_device_unavailable'));
                error.omtBeforeOpen = false;
                if (mux.catalogPendingRpc.size === 0) {
                    if (mux.hasTerminalChannels()) {
                        mux.resetCatalog(error);
                    } else {
                        mux.destroy(error);
                    }
                }
                reject(error);
            }
        });
    }

    _isDeviceTrustedInKnownHosts(target) {
        if (!target || !target.deviceId) return false;
        if (target.fingerprint && !target.fingerprintFromServer) return true;
        if (this._e2eSessionOnlyTrust?.has(target.deviceId)) return true;
        const hosts = typeof this._knownHostsLoad === 'function' ? this._knownHostsLoad() : null;
        return Boolean(hosts && hosts[target.deviceId]?.fingerprint);
    }

    _promptCatalogAuthorization(target, details, passive, onAuthorized = null) {
        const { deviceId, name } = target;
        if (details?.kind === 'authorized_keys_missing') {
            const pending = this._catalogNeedsAuthorization ||= new Set();
            if (passive && pending.has(deviceId)) return;
            pending.add(deviceId);
            this.renderDeviceList?.();
            // Concurrent refreshes must not replace another device's dialog.
            if (passive && document.querySelector('[data-e2e-authorize-pubkey-modal]')) return;
            if (name) details = { ...details, title: details.title + ' · ' + name };
        } else if (passive || details?.kind !== 'password_rejected') {
            return;
        }
        if (this._setupOnlineDeviceId === deviceId) this.closeSetupSuccess?.();
        const resumeAfterAuth = async () => {
            const ok = await this._trustAndLoadDeviceCatalog(deviceId);
            if (ok && typeof onAuthorized === 'function') {
                await onAuthorized();
            }
        };
        this._showE2eAuthorizePubkeyModal(details.sessionId, details, resumeAfterAuth);
    }

    async _trustAndLoadDeviceCatalog(deviceId, opts = {}) {
        const target = this._deviceViewerTarget?.(deviceId);
        if (!target) {
            this.openTerminalForDevice?.(deviceId);
            return false;
        }
        this._clearDeviceTofuRejected?.(deviceId);
        this._deviceCatalogBackoff?.delete?.(deviceId);
        const prevCtx = this._pendingTrustContext || null;
        const devLabel = target.name || deviceId;
        this._pendingTrustContext = {
            deviceId,
            actionLabel: opts?.actionLabel || this._sessionT('tofu_action_connect_device', { name: devLabel }),
            reason: opts?.reason || this._sessionT('tofu_ctx_why_default'),
            scopeSummary: opts?.scopeSummary || this._sessionT('tofu_ctx_scope_default'),
        };
        try {
            this._deviceCatalogPassiveNext = false;
            await this._requestDeviceCatalog(target, null);
            this._untrustedCatalogDeviceIds?.delete(deviceId);
            const modal = document.getElementById('newSessionModal');
            if (modal && modal.style.display !== 'none' && this._selectedNewSessionDeviceId() === deviceId) {
                this.renderNewSessionConnections();
            }
            this.renderDeviceList?.();
            void this.fetchSessions?.();
            return true;
        } catch (err) {
            const details = err?.e2eRejectDetails;
            if (details?.kind === 'authorized_keys_missing' || details?.kind === 'password_rejected') {
                const enriched = { ...details, actionContext: this._pendingTrustContext };
                this._promptCatalogAuthorization(target, enriched, false, opts?.onAuthorized || null);
                return false;
            }
            if (details?.kind === 'tofu_rejected') {
                this.renderDeviceList?.();
                this.renderSessionList?.();
                const toastMsg = details.cooldownSuppressed
                    ? this._sessionT('tofu_rejected_cooldown_toast')
                    : (details.reason ? this._sessionT('tofu_rejected_reason_toast', { reason: details.reason }) : this._sessionT('tofu_trust_cancelled'));
                this.showToast?.(toastMsg);
                return false;
            }
            this.showToast?.(err?.message || this._sessionT('direct_device_unavailable'));
            return false;
        } finally {
            if (this._pendingTrustContext?.deviceId === deviceId) {
                this._pendingTrustContext = prevCtx;
            }
        }
    }

    async _listDeviceDirectory(deviceId, path = '') {
        const target = this._deviceViewerTarget?.(deviceId);
        if (!target) {
            throw new Error(this._sessionT('cwd_browser_requires_catalog'));
        }
        if (this._newSessionTrustState?.(deviceId)) {
            const devLabel = target.name || deviceId;
            const trusted = await this._trustAndLoadDeviceCatalog(deviceId, {
                actionLabel: this._sessionT('tofu_action_browse_dir', { name: devLabel }),
            });
            if (!trusted) {
                throw new Error(this._sessionT('tofu_trust_cancelled'));
            }
        }
        // Run ListDir on an independent RPC path (never coalesced into
        // `_deviceCatalogRequests`) so concurrent `fetchSessions()` refreshes
        // never observe ListDir's empty `sessions: []` and prune live terminals.
        const primaryUrl = target.nodeUrl || target.wsUrl;
        const fallbackUrl = target.nodeUrl ? target.wsUrl : null;
        const op = { op: 'list_dir', path: String(path || '') };
        this._exchangePassiveNext = false;
        let task = this._exchangeDeviceCatalog(target, primaryUrl, op, null);
        if (fallbackUrl) {
            task = task.catch((error) => {
                if (!error?.omtBeforeOpen) throw error;
                this._exchangePassiveNext = false;
                return this._exchangeDeviceCatalog(target, fallbackUrl, op, null);
            });
        }
        const res = await task;
        if (!res?.dir_listing) {
            throw new Error(this._sessionT('cwd_browser_unsupported'));
        }
        return res.dir_listing;
    }

    async _createDeviceDirectory(deviceId, parent = '', name = '') {
        const target = this._deviceViewerTarget?.(deviceId);
        if (!target) {
            throw new Error(this._sessionT('cwd_browser_requires_catalog'));
        }
        const primaryUrl = target.nodeUrl || target.wsUrl;
        const fallbackUrl = target.nodeUrl ? target.wsUrl : null;
        const op = { op: 'create_dir', parent: String(parent || ''), name: String(name || '') };
        this._exchangePassiveNext = false;
        let task = this._exchangeDeviceCatalog(target, primaryUrl, op, null);
        if (fallbackUrl) {
            task = task.catch((error) => {
                if (!error?.omtBeforeOpen) throw error;
                this._exchangePassiveNext = false;
                return this._exchangeDeviceCatalog(target, fallbackUrl, op, null);
            });
        }
        const res = await task;
        if (!res?.dir_listing) {
            throw new Error(this._sessionT('cwd_browser_mkdir_unsupported'));
        }
        return res.dir_listing;
    }

    async _listDeviceAcpSessions(deviceId, agentId, { cwd = '', cursor = '', forceRefresh = false } = {}) {
        const target = this._deviceViewerTarget?.(deviceId);
        if (!target) {
            throw new Error(this._sessionT('acp_requires_device_catalog'));
        }
        const cleanAgent = String(agentId || '').trim();
        if (!cleanAgent) {
            throw new Error(this._sessionT('acp_agent_required'));
        }
        const primaryUrl = target.nodeUrl || target.wsUrl;
        const fallbackUrl = target.nodeUrl ? target.wsUrl : null;
        const op = { op: 'list_acp_sessions', agent_id: cleanAgent };
        if (cwd && String(cwd).trim()) op.cwd = String(cwd).trim();
        if (cursor && String(cursor).trim()) op.cursor = String(cursor).trim();
        if (forceRefresh) op.force_refresh = true;
        this._exchangePassiveNext = false;
        let task = this._exchangeDeviceCatalog(target, primaryUrl, op, null);
        if (fallbackUrl) {
            task = task.catch((error) => {
                if (!error?.omtBeforeOpen) throw error;
                this._exchangePassiveNext = false;
                return this._exchangeDeviceCatalog(target, fallbackUrl, op, null);
            });
        }
        const res = await task;
        if (!res?.acp_sessions) {
            throw new Error(this._sessionT('acp_resume_unsupported'));
        }
        return res.acp_sessions;
    }

    async getAcpSessionHandoffInfo(deviceId, sessionId) {
        const target = this._deviceViewerTarget?.(deviceId);
        const sid = String(sessionId || '').trim();
        if (!target || !sid) return null;
        const primaryUrl = target.nodeUrl || target.wsUrl;
        const fallbackUrl = target.nodeUrl ? target.wsUrl : null;
        const op = { op: 'acp_handoff_info', session_id: sid };
        this._exchangePassiveNext = false;
        let task = this._exchangeDeviceCatalog(target, primaryUrl, op, null);
        if (fallbackUrl) {
            task = task.catch((error) => {
                if (!error?.omtBeforeOpen) throw error;
                this._exchangePassiveNext = false;
                return this._exchangeDeviceCatalog(target, fallbackUrl, op, null);
            });
        }
        const res = await task;
        return res?.acp_handoff_info || null;
    }

    _requestDeviceCatalog(target, operation = null) {
        if (operation && ['reserve', 'delete', 'patch', 'rename_device', 'restart_omtc', 'upgrade_omtc'].includes(operation.op)) {
            const reason = this._cachedSessionReason?.(target.deviceId);
            if (reason) return Promise.reject(new Error(reason));
        }
        if (this._workspacePrimaryUnavailable && !target.profileId) {
            return Promise.reject(new Error(this.t('profile_sign_in_required')));
        }
        const passive = Boolean(this._deviceCatalogPassiveNext && !operation);
        this._deviceCatalogPassiveNext = false;
        const requests = this._deviceCatalogRequests ||= new Map();
        const inFlight = requests.get(target.deviceId);
        if (inFlight) {
            return operation || inFlight.mutating
                ? inFlight.catch(() => {}).then(() => {
                    this._deviceCatalogPassiveNext = passive;
                    return this._requestDeviceCatalog(target, operation);
                })
                : inFlight;
        }
        const pushSeq = this._deviceCatalogPushSeq?.get(target.deviceId);
        let notifyUserWait;
        const userWait = new Promise(resolve => { notifyUserWait = resolve; });
        const primaryUrl = target.nodeUrl || target.wsUrl;
        const fallbackUrl = target.nodeUrl ? target.wsUrl : null;
        const isMutating = Boolean(operation && operation.op !== 'list_dir' && operation.op !== 'list_acp_sessions' && operation.op !== 'acp_handoff_info');
        const runOnce = () => {
            this._exchangePassiveNext = passive;
            let attempt = this._exchangeDeviceCatalog(target, primaryUrl, operation, notifyUserWait);
            if (fallbackUrl) {
                attempt = attempt.catch(error => {
                    if (!error.omtBeforeOpen) throw error;
                    this._exchangePassiveNext = passive;
                    return this._exchangeDeviceCatalog(target, fallbackUrl, operation, notifyUserWait);
                });
            }
            return attempt;
        };
        const busyRetryDelays = isMutating
            ? (Array.isArray(this._deviceCatalogBusyRetryDelays) ? this._deviceCatalogBusyRetryDelays : [300, 800])
            : [];
        const runWithBusyRetry = (idx = 0) => runOnce().catch(error => {
            const isBusy = String(error?.message || '').trim().toLowerCase() === 'busy';
            if (isBusy && idx < busyRetryDelays.length) {
                const delay = Math.max(0, Number(busyRetryDelays[idx]) || 0);
                return new Promise(resolve => setTimeout(resolve, delay))
                    .then(() => runWithBusyRetry(idx + 1));
            }
            throw error;
        });
        const task = runWithBusyRetry(0);
        const online = this._deviceCatalogOnline ||= new Set();
        const failed = this._deviceCatalogFailed ||= new Set();
        const backoff = this._deviceCatalogBackoff ||= new Map();
        const request = task.then(catalog => {
            this._markDeviceLive?.(target.deviceId);
            const wasUntrusted = this._untrustedCatalogDeviceIds?.delete(target.deviceId);
            if (wasUntrusted) this.renderDeviceList?.();
            if (pushSeq === this._deviceCatalogPushSeq?.get(target.deviceId)) {
                this._syncCatalogDeviceName(target.deviceId, catalog, target.name);
            }
            this._saveSyncedDeviceMeta?.(target.deviceId, catalog);
            return catalog;
        }, error => {
            if (error?.e2eRejectDetails?.kind === 'tofu_deferred') {
                (this._untrustedCatalogDeviceIds ||= new Set()).add(target.deviceId);
                throw error;
            }
            if (operation?.op === 'upgrade_omtc_status' || this._hasLiveDeviceMux?.(target.deviceId)) {
                // Keep online state intact when an active terminal/ACP mux is
                // still open on this device (e.g. transient catalog timeout
                // during omtc takeover).
                throw error;
            }
            online.delete(target.deviceId);
            failed.add(target.deviceId);
            if (!operation) {
                if (error?.e2eRejectDetails?.kind === 'tofu_rejected') {
                    // User explicitly rejected trusting this device — pause
                    // background catalog polling for 60s so the modal does not
                    // immediately pop back up (preserved across app resume).
                    // Do not extend the timer when this rejection was itself
                    // suppressed by an already-active cooldown.
                    if (!error.e2eRejectDetails.cooldownSuppressed) {
                        this._markDeviceTofuRejected(target.deviceId, 60000);
                    }
                } else {
                    const prev = backoff.get(target.deviceId)?.failures || 0;
                    const failures = Math.min(prev + 1, 4);
                    const delays = [5000, 15000, 30000, 60000];
                    backoff.set(target.deviceId, { failures, nextAt: Date.now() + delays[failures - 1] });
                }
            }
            throw error;
        }).finally(() => {
            requests.delete(target.deviceId);
            this._refreshSnapshotNotices?.();
        });
        request.userWait = userWait;
        request.mutating = Boolean(operation && operation.op !== 'list_dir' && operation.op !== 'list_acp_sessions' && operation.op !== 'acp_handoff_info');
        requests.set(target.deviceId, request);
        this._refreshSnapshotNotices?.();
        return request;
    }

    _listDeviceSessions(target, path) {
        const retained = () => (this.sessions || []).filter(session => session.device_id === target.deviceId);
        const unavailable = () => this._retainedCatalogRows?.(retained()) || retained();
        // Mutation replies contain affected rows only. Keep this device's
        // list until its catalog is available again.
        if (this._deviceCatalogRequests?.get(target.deviceId)?.mutating) {
            return Promise.resolve(retained());
        }
        if (this._isDeviceTofuRejected?.(target.deviceId)) {
            return Promise.resolve(retained());
        }
        // On-demand TOFU: never open a storm of trust modals during background
        // catalog polling right after logging into a new client.
        if (typeof this._isDeviceTrustedInKnownHosts === 'function' && !this._isDeviceTrustedInKnownHosts(target)) {
            (this._untrustedCatalogDeviceIds ||= new Set()).add(target.deviceId);
            return Promise.resolve(retained());
        }
        this._untrustedCatalogDeviceIds?.delete(target.deviceId);
        const backoff = this._deviceCatalogBackoff?.get(target.deviceId);
        if (backoff && Date.now() < backoff.nextAt) {
            return Promise.resolve(unavailable());
        }
        // A retained in-memory catalog cannot confirm that a cached window
        // can be reattached after losing the network.
        const cached = this.sessions?.some(s => s.device_id === target.deviceId && s._cachedAt)
            ? null : this._getFreshMuxCatalog?.(target);
        if (cached) {
            return Promise.resolve(cached);
        }
        this._deviceSessionApiPassiveNext = true;
        const requestSeq = this._sessionsRequestSeq;
        const scope = this._sessionListScope?.();
        const push = this._deviceCatalogPushSeq?.get(target.deviceId);
        const listing = this._deviceSessionApi(target, 'GET', path).then(rows => {
            // Publish this device's live sessions incrementally as soon as it
            // responds so a slow/offline/DERP sibling never holds fast devices
            // in read-only cached state. Full fetchSessions() still owns
            // cross-device pruning and snapshot persistence.
            if (path === '/api/v1/terminal/sessions' && Array.isArray(rows)
                && requestSeq === this._sessionsRequestSeq && scope === this._sessionListScope?.()
                && push === this._deviceCatalogPushSeq?.get(target.deviceId)
                && (!this._workspacePrimaryUnavailable || target.profileId)) {
                const liveRows = rows.filter(row => row && !row._cachedAt && row.device_id === target.deviceId);
                let resumed = false;
                for (const row of liveRows) {
                    if (!this.terminals?.[row.id]?.snapshotPreview) continue;
                    const old = (this.sessions || []).find(s => s && s.id === row.id
                        && s.device_id === row.device_id && s._cachedAt
                        && (s.session_kind || 'terminal') === (row.session_kind || 'terminal'));
                    if (old) resumed = true;
                }
                if (rows.length === 0 || liveRows.length > 0) {
                    const current = Array.isArray(this.sessions) ? this.sessions : [];
                    const prevForDevice = current.filter(s => s && s.device_id === target.deviceId);
                    const hadCached = prevForDevice.some(s => s._cachedAt);
                    const changed = hadCached
                        || prevForDevice.length !== liveRows.length
                        || liveRows.some((r, idx) => prevForDevice[idx]?.id !== r.id
                            || prevForDevice[idx]?.status !== r.status
                            || prevForDevice[idx]?.agent_state !== r.agent_state);
                    if (changed || prevForDevice.length > 0 || liveRows.length > 0) {
                        const next = [];
                        let inserted = false;
                        for (const s of current) {
                            if (s && s.device_id === target.deviceId) {
                                if (!inserted) {
                                    next.push(...liveRows);
                                    inserted = true;
                                }
                                continue;
                            }
                            next.push(s);
                        }
                        if (!inserted && liveRows.length) next.push(...liveRows);
                        this.sessions = next;
                        this._mergeLocalPageSessions?.();
                    }
                    const devRow = (this.devices || []).find(d => d && d.id === target.deviceId);
                    if (devRow && devRow._cachedAt) {
                        delete devRow._cachedAt;
                        devRow.connected = true;
                    }
                    if (resumed) this._resumeSnapshotViews?.();
                    this._resumeWindowSession?.();
                    if (this._pendingNormalSessionKey) this._restoreRememberedNormalSession?.(this._pendingNormalSessionKey);
                    if (changed) this.renderSessionList?.();
                    else this._refreshSnapshotNotices?.();
                } else {
                    if (resumed) this._resumeSnapshotViews?.();
                    this._refreshSnapshotNotices?.();
                }
            }
            return rows;
        }).catch(error => {
            if (!target.relay && error?.e2eRejectDetails?.kind === 'authorized_keys_missing'
                && !this._hasLiveDeviceMux?.(target.deviceId)) {
                this._promptCatalogAuthorization(target, error.e2eRejectDetails, true);
                this._refreshSnapshotNotices?.();
                return retained();
            }
            this._refreshSnapshotNotices?.();
            return unavailable();
        });
        // Keep the authenticated request alive for the confirmation dialog.
        // This refresh can publish the other devices while the user decides.
        const userWait = this._deviceCatalogRequests?.get(target.deviceId)?.userWait;
        return userWait ? Promise.race([listing, userWait.then(retained)]) : listing;
    }

    _exchangeDeviceCatalog(target, url, operation, notifyUserWait) {
        const passive = Boolean(this._exchangePassiveNext && !operation);
        this._exchangePassiveNext = false;
        if (this._supportsDeviceMux?.() && typeof this._exchangeDeviceCatalogMux === 'function') {
            return this._exchangeDeviceCatalogMux(target, url, operation, notifyUserWait, { passive });
        }
        const runOnce = () => {
        const sid = '@device/' + target.deviceId.replace('~', '-');
        const reqId = crypto.randomUUID();
        const ws = window.__omtNewWebSocket(url, target.protocols, null,
            target.profileId || target.socketProfileId, target.accountEndpointId, target.accountToken,
            target.derp ? {
                connectTimeoutMs: 32000,
                p2pEnabled: this._p2pAllowedForDerpDevice ? this._p2pAllowedForDerpDevice(target.deviceId) : true,
            } : null);
        ws.binaryType = 'arraybuffer';
        const entry = {
            ws,
            deviceViewerTarget: target,
            workspaceProfileId: target.profileId,
            passiveTofu: passive,
        };
        // AUTH uses the same connection ownership checks as an open terminal.
        // The device catalog has no xterm or workspace pane.
        Object.defineProperty(this.terminals, sid, { value: entry, configurable: true });
        const timeout = { timer: null, deadline: 0, remaining: 0, userWaitTimer: null };
        let settled = false;
        return new Promise((resolve, reject) => {
            const settleResolve = (value) => { settled = true; resolve(value); };
            const settleReject = (err) => { settled = true; reject(err); };
            entry.deviceRequestReject = settleReject;
            const timeoutMs = operation?.op === 'repair_acp_adapter' ? 135000 : operation?.op === 'agent_resources' ? 45000 : operation?.op === 'list_acp_sessions'
                ? 45000
                : (operation
                    ? (target.relay ? 30000 : 18000)
                    : (target.relay ? 8000 : 6000));
            const armTimeout = (ms) => {
                if (settled) return;
                clearTimeout(timeout.timer);
                clearTimeout(timeout.userWaitTimer);
                timeout.deadline = Date.now() + ms;
                timeout.timer = setTimeout(() => {
                    timeout.timer = null;
                    const error = new Error(this.t('direct_device_timeout'));
                    error.omtBeforeOpen = !entry.opened;
                    settleReject(error);
                }, ms);
            };
            entry._suspendDeviceCatalogTimeout = () => {
                if (!timeout.timer) return;
                clearTimeout(timeout.timer);
                timeout.timer = null;
                timeout.remaining = Math.max(5000, timeout.deadline - Date.now());
                // A pinned device can enter and leave the trust queue in
                // the same turn without waiting for anyone. Publish a
                // partial refresh only if the pause survives that turn.
                timeout.userWaitTimer = setTimeout(() => notifyUserWait?.(), 0);
            };
            entry._resumeDeviceCatalogTimeout = () => {
                if (settled || timeout.timer) return;
                armTimeout(timeout.remaining || 5000);
            };
            // Tailscale DERP + P2P can spend up to 30s opening the socket, including
            // hole-punching before DERP fallback. Use the catalog budget after open.
            armTimeout(target.derp ? 32000 : timeoutMs);
            const unavailable = () => {
                const error = new Error(this.t('direct_device_unavailable'));
                error.omtBeforeOpen = !entry.opened;
                settleReject(error);
            };
            ws.onerror = ws.onclose = unavailable;
            ws.onopen = () => {
                entry.opened = true;
                if (target.derp) armTimeout(timeoutMs);
                this._e2eStartAuth(sid, ws).catch(settleReject);
            };
            const parts = [];
            const cursors = new Set();
            const requestPage = (payload) => {
                const data = payload ? new TextEncoder().encode(JSON.stringify(payload)) : undefined;
                if (!this._sendFrame(ws, { sid, reqId, type: this._Proto.MsgType.TYPE_LIST_SESSIONS }, data)) {
                    settleReject(new Error(this.t('direct_device_unavailable')));
                }
            };
            let queue = Promise.resolve();
            ws.onmessage = event => {
                queue = queue.then(async () => {
                    if (this.terminals[sid] !== entry) return;
                    const P = this._Proto;
                    const frame = new Uint8Array(event.data);
                    const { header, body } = this._decodeFrame(frame);
                    if (header.sid !== sid) return;
                    if (header.type === P.MsgType.TYPE_AUTH) {
                        await this._e2eHandleAuthReply(sid, header, P.AuthBody.decode(body), ws);
                    } else if (header.type === P.MsgType.TYPE_SESSION_KEY) {
                        await this._e2eHandleSessionKey(sid, header, body, ws);
                        if (!entry.requested && this._e2e?.[sid]?.currentKey) {
                            entry.requested = true;
                            requestPage(operation);
                        }
                    } else if (header.type === P.MsgType.TYPE_LIST_SESSIONS_REPLY
                        && header.reqId === reqId && header.kv && this._e2e?.[sid]?.currentKey) {
                        const hdrBytes = frame.subarray(2, 2 + ((frame[0] << 8) | frame[1]));
                        const data = await this._e2eDecrypt(this._e2e[sid], hdrBytes, body);
                        const catalog = JSON.parse(new TextDecoder().decode(data));
                        if (typeof catalog.error === 'string' && catalog.error) throw new Error(catalog.error);
                        if (!Array.isArray(catalog.sessions)) throw new Error(this.t('direct_device_catalog_error'));
                        if (cursors.size === 0 && !operation) {
                            if ('device_color_scheme' in catalog) {
                                (this._deviceCatalogColorSyncSupported ||= new Set()).add(target.deviceId);
                                this._applySyncedDeviceColorScheme?.(
                                    target.deviceId,
                                    catalog.device_color_scheme,
                                    Boolean(catalog.device_color_scheme_explicit)
                                );
                            }
                            if (Array.isArray(catalog.acp_agents) && catalog.acp_agents.length) {
                                (this._deviceAcpAgents ||= new Map()).set(target.deviceId, catalog.acp_agents);
                            } else {
                                this._deviceAcpAgents?.delete(target.deviceId);
                            }
                            this._syncDeviceLlmProviders(target.deviceId, catalog?.llm_providers);
                            this._applyDeviceAcpPolicyMeta(target.deviceId, catalog);
                        }
                        if (operation?.op === 'agent_resources' || operation?.op === 'list_dir' || operation?.op === 'list_acp_sessions') {
                            settleResolve(catalog);
                            return;
                        }
                        parts.push(...catalog.sessions);
                        if (typeof catalog.next === 'string' && catalog.next) {
                            if (operation || cursors.has(catalog.next)) {
                                throw new Error(this.t('direct_device_catalog_error'));
                            }
                            cursors.add(catalog.next);
                            requestPage({ op: 'list', after: catalog.next });
                        } else {
                            settleResolve({ ...catalog, sessions: parts });
                        }
                    }
                }).catch(settleReject);
            };
        }).finally(() => {
            settled = true;
            clearTimeout(timeout.timer);
            clearTimeout(timeout.userWaitTimer);
            timeout.timer = null;
            ws.onopen = ws.onmessage = ws.onerror = ws.onclose = null;
            if (this.terminals[sid] === entry) {
                this._e2eCleanup(sid);
                delete this.terminals[sid];
            }
            ws.close();
        });
        };
        // Without mux, serialize concurrent catalog exchanges per device so
        // independent RPCs (e.g. `list_dir` + `list`) never overwrite `this.terminals[sid]`.
        // Start immediately when idle so callers and tests observe synchronous socket creation.
        const chains = this._nonMuxCatalogChains ||= new Map();
        const prev = chains.get(target.deviceId);
        const run = prev ? prev.catch(() => {}).then(runOnce) : runOnce();
        const tail = run.then(() => {}, () => {}).finally(() => {
            if (chains.get(target.deviceId) === tail) chains.delete(target.deviceId);
        });
        chains.set(target.deviceId, tail);
        return run;
    }

    async _directDeviceApi(method, path, body) {
        const profile = this._shellInfo.profile;
        const syncedName = this._syncedDeviceName(profile.direct.device_id);
        const device = { id: profile.direct.device_id, name: syncedName || profile.name, configured_name: profile.name, status: 'active', connected: true, direct_profile: true };
        if (method === 'GET' && /^\/api\/v1\/devices(?:\?|$)/.test(path)) return { devices: [device] };
        if (method === 'GET' && path === '/api/v1/terminal/clients') {
            return [{ device_id: device.id, device_name: device.name, client_key: 'direct', connected: true }];
        }
        if (path === '/api/v1/user/prefs' || path.startsWith('/api/v1/user/prefs/')) return {};
        const target = this._deviceViewerTarget(device.id);
        if (method === 'GET' && path === '/api/v1/terminal/sessions') {
            this._syncDeviceCache?.([device]);
            return this._listDeviceSessions(target, path);
        }
        return this._deviceSessionApi(target, method, path, body);
    }

    async _deviceSessionApi(target, method, path, body) {
        const passive = Boolean(this._deviceSessionApiPassiveNext);
        this._deviceSessionApiPassiveNext = false;
        const sessionsPath = '/api/v1/terminal/sessions';
        const suffix = path.startsWith(sessionsPath + '/') ? path.slice(sessionsPath.length + 1) : '';
        const id = suffix ? decodeURIComponent(suffix.split('/')[0]) : '';
        let operation;
        if (method === 'POST' && path === sessionsPath) {
            if (body?.device_id !== target.deviceId) throw new Error(this.t('direct_device_unavailable'));
            operation = {
                op: 'reserve', id: crypto.randomUUID(), name: body.name || '', group_name: body.group_name || '',
            };
            if (body?.session_kind === 'acp') {
                operation.session_kind = 'acp';
                if (body.agent_id) operation.agent_id = String(body.agent_id);
                if (body.agent_name) operation.agent_name = String(body.agent_name);
                if (body.cwd) operation.cwd = String(body.cwd);
            }
        } else if (id && method === 'DELETE' && id === suffix) {
            operation = { op: 'delete', id: this._wireSessionId(id) };
        } else if (id && method === 'PATCH' && id === suffix
            && (typeof body?.group_name === 'string' || typeof body?.pending === 'boolean')) {
            operation = {
                op: 'patch', id: this._wireSessionId(id),
                group_name: body.group_name, pending: body.pending,
            };
        } else if (id && method === 'POST' && suffix === id + '/activity-read') {
            operation = { op: 'patch', id: this._wireSessionId(id), acknowledge_activity: true };
        } else if (id && method === 'POST' && suffix.endsWith('/rename') && typeof body?.name === 'string') {
            operation = { op: 'patch', id: this._wireSessionId(id), name: body.name };
        } else if (!(method === 'GET' && (path === sessionsPath || (id && id === suffix)))) {
            throw new Error(this.t('direct_device_action_unavailable'));
        }
        this._deviceCatalogPassiveNext = passive && !operation;
        const catalog = await this._requestDeviceCatalog(target, operation);
        const sessions = this._mapDeviceCatalogSessions(target, catalog.sessions, catalog.device_name);
        if (method === 'GET' && path === sessionsPath) return sessions;
        if (method === 'DELETE') return {};
        const session = sessions.find(item => item.wire_id === (operation?.id || this._wireSessionId(id)));
        if (operation?.op === 'reserve' && session) {
            // The create flow can attach even if a periodic refresh wins the
            // request sequence while its own refresh is waiting for a catalog.
            this._sessionsRequestSeq = (this._sessionsRequestSeq || 0) + 1;
            this.sessions = (this.sessions || []).filter(item => item.id !== session.id).concat(session);
        }
        return session;
    }

    _workspaceSocketUrl(profile, path, nodeId) {
        const base = new URL(profile.web_base_url);
        const protocol = base.protocol === 'https:' ? 'wss:' : 'ws:';
        return protocol + '//' + base.host + base.pathname.replace(/\/$/, '')
            + (nodeId ? '/n' + nodeId : '') + path;
    }

    async _workspaceServerRequest(profile, method, path, body) {
        const response = await this._hostInvoke('profile_workspace_request', {
            profileId: profile.id, method, path, body,
        });
        if (response?.status >= 200 && response.status < 300) return response.data;
        const error = new Error(this._localizeBackendError(response?.data?.error, response?.status).message);
        error.status = response?.status;
        if (error.status === 401 && this._shellInfo?.mobile_workspace_accounts) {
            profile.needs_sign_in = true;
            this._updateWorkspaceAccountMenu();
        }
        throw error;
    }

    // The sidebar and session catalog start together. Share only the raw
    // directory read, never the filtered rows or a completed response.
    async _readDeviceDirectory(profile = null) {
        const reads = this._directoryReads ||= new Map();
        const scope = this._sessionMetadataScope(profile?.id);
        const token = this._jwtToken;
        const generation = this._identityAccountCtxGen;
        const pending = reads.get(profile);
        if (pending && pending.scope === scope && pending.token === token
            && pending.generation === generation) return pending.request;
        const path = '/api/v1/devices';
        const request = profile ? this._workspaceServerRequest(profile, 'GET', path) : this._serverApi('GET', path);
        const entry = { scope, token, generation, request };
        reads.set(profile, entry);
        this._refreshSnapshotNotices?.();
        try {
            return await request;
        } finally {
            if (reads.get(profile) === entry) reads.delete(profile);
            this._refreshSnapshotNotices?.();
        }
    }

    async _workspaceDevices(profile) {
        const direct = profile.direct_device;
        const raw = direct ? [{
            id: this._directEndpointWireId(direct),
            name: profile.name, status: 'active', connected: true,
        }] : this._accountDevices(await this._readDeviceDirectory(profile), { applySyncedName: false }).devices;
        return raw.map(device => {
            const devId = profile.id + '~' + device.id;
            const syncedName = (direct || device.direct_endpoint || device.catalog_on_device || device.relay_node_id != null)
                ? this._syncedDeviceName(devId)
                : '';
            const resolvedName = syncedName || (direct ? profile.name : device.name);
            const resolvedMeta = this._resolveSyncedDeviceMeta
                ? this._resolveSyncedDeviceMeta(devId, device.client_os, device.client_version)
                : { client_os: device.client_os || undefined, client_version: device.client_version || undefined };
            return {
                ...device, id: devId, wire_id: device.id, profile_id: profile.id,
                profile_name: profile.name,
                configured_name: device.name,
                raw_name: resolvedName,
                name: direct ? resolvedName : resolvedName + ' · ' + profile.name,
                client_os: resolvedMeta.client_os,
                client_version: resolvedMeta.client_version,
                direct_profile: !!direct || undefined,
                local_direct_device: !!(profile.local_mobile && direct) || undefined,
                connected: this._hasLiveDeviceMux?.(devId)
                    || (device.direct_endpoint
                        ? !!this._deviceCatalogOnline?.has(devId)
                        : direct
                            ? !this._deviceCatalogFailed?.has(devId)
                            : device.connected),
            };
        });
    }

    _accountDevices(result, { applySyncedName = true } = {}) {
        const rawDevices = result?.devices || [];
        const devices = applySyncedName
            ? rawDevices.map(device => {
                if (!device?.catalog_on_device && device?.relay_node_id == null) return device;
                const syncedName = this._syncedDeviceName?.(device.id);
                const resolvedMeta = this._resolveSyncedDeviceMeta?.(device.id, device.client_os, device.client_version);
                const patch = {};
                if (syncedName) {
                    patch.configured_name = device.name;
                    patch.raw_name = syncedName;
                    patch.name = syncedName;
                }
                if (resolvedMeta?.client_os && resolvedMeta.client_os !== device.client_os) {
                    patch.client_os = resolvedMeta.client_os;
                }
                if (resolvedMeta?.client_version && resolvedMeta.client_version !== device.client_version) {
                    patch.client_version = resolvedMeta.client_version;
                }
                if (!device.connected && this._hasLiveDeviceMux?.(device.id)) {
                    patch.connected = true;
                }
                return Object.keys(patch).length ? { ...device, ...patch } : device;
            })
            : rawDevices;
        if (!this._shellInfo?.account_direct_devices) return { devices };
        return { devices: devices.concat((result?.direct_devices || []).map(device => {
            const syncedName = applySyncedName ? this._syncedDeviceName?.(device.id) : '';
            const resolvedMeta = applySyncedName && this._resolveSyncedDeviceMeta
                ? this._resolveSyncedDeviceMeta(device.id, device.client_os, device.client_version)
                : { client_os: device.client_os || undefined, client_version: device.client_version || undefined };
            return {
                ...device,
                configured_name: device.name,
                name: syncedName || device.name,
                client_os: resolvedMeta.client_os,
                client_version: resolvedMeta.client_version,
                status: 'active',
                connected: Boolean(this._deviceCatalogOnline?.has(device.id) || this._hasLiveDeviceMux?.(device.id)),
                registered_ip: this._directEndpointHasAddress(device.direct_endpoint)
                    ? device.direct_endpoint.address
                    : (device.direct_endpoint.tailscale?.derp_servers?.[0]?.url
                        ? 'DERP ' + device.direct_endpoint.tailscale.derp_servers[0].url
                        : device.direct_endpoint.address),
            };
        })) };
    }

    _workspaceSession(profile, session) {
        return {
            ...session, profile_id: profile.id, wire_id: session.id, wire_device_id: session.device_id,
            id: profile.id + '~' + session.id, device_id: profile.id + '~' + session.device_id,
            raw_device_name: session.device_name, profile_name: profile.name,
            device_name: [session.device_name, profile.name].filter(Boolean).join(' · '),
        };
    }

    async _workspaceList(profile, path) {
        const devices = await this._workspaceDevices(profile);
        this._syncDeviceCache?.(devices, profile.id);
        if (path.startsWith('/api/v1/devices')) {
            return devices.filter(device => !path.includes('connected=1') || device.connected);
        }
        const targets = devices.map(device => this._deviceViewerTarget(device.id, devices)).filter(Boolean);
        const targetIds = new Set(targets.map(target => target.deviceId));
        const sourceIds = new Set(devices.filter(device => device.catalog_on_device || targetIds.has(device.id))
            .map(device => device.wire_id));
        const useLegacy = !profile.direct_device
            && (sourceIds.size < devices.length || devices.length === 0);
        const [legacy, catalog] = await Promise.all([
            useLegacy ? this._workspaceServerRequest(profile, 'GET', path) : [],
            path === '/api/v1/terminal/clients' ? [] :
                Promise.all(targets.map(target => this._listDeviceSessions(target, path))),
        ]);
        if (path === '/api/v1/terminal/clients') {
            return (legacy || []).filter(item => !sourceIds.has(item.device_id)).map(item => ({
                ...item, device_id: profile.id + '~' + item.device_id,
                profile_id: profile.id, profile_name: profile.name, raw_device_name: item.device_name,
                device_name: [item.device_name, profile.name].filter(Boolean).join(' · '),
            })).concat(devices.filter(device => sourceIds.has(device.wire_id)
                && (device.connected || device.direct_endpoint || (device.status === 'active'
                    && device.direct_profile && this._newSessionTrustState(device.id)))).map(device => ({
                device_id: device.id, device_name: device.name, client_key: 'device',
                profile_id: profile.id, profile_name: profile.name, raw_device_name: device.raw_name,
                connected: !!device.connected, client_os: device.client_os,
            })));
        }
        const managed = (legacy || []).filter(item => !sourceIds.has(item.device_id))
            .map(item => this._workspaceSession(profile, item));
        const offline = new Set(devices.filter(device => device.catalog_on_device && !device.connected)
            .map(device => device.id));
        const prior = this.sessions.filter(session => offline.has(session.device_id) && !targetIds.has(session.device_id));
        return managed.concat(...catalog, this._retainedCatalogRows?.(prior) || prior);
    }

    async _workspaceApi(method, path, body, ownApi) {
        const profiles = this._workspaceProfiles || [];
        const base = '/api/v1/terminal/sessions';
        const devices = /^\/api\/v1\/devices(?:\?|$)/.test(path);
        if (method === 'GET' && (devices || path === base || path === '/api/v1/terminal/clients')) {
            const rest = profiles.filter(profile => !profile.needs_sign_in).map(profile => this._workspaceList(profile, path).catch(error => {
                if (error?.status === 401) return [];
                const retained = devices ? this.devices : path === base ? this.sessions : this.clients;
                const prior = (retained || []).filter(item => (item.profile_id || item.device_id?.split('~')[0]) === profile.id);
                return this._retainedCatalogRows?.(prior, true) || prior;
            }));
            // A failed refresh says nothing about closed sessions. Preserve only
            // primary rows so successful secondary snapshots can still prune.
            const retainedPrimary = () => {
                const rows = devices ? this.devices : path === base ? this.sessions : this.clients;
                const kept = (rows || []).filter(item =>
                    !item.profile_id && !item.is_local_page && item.session_kind !== 'page');
                const prior = this._retainedCatalogRows?.(kept, true) || kept;
                return devices ? { devices: prior } : prior;
            };
            const primary = this._workspacePrimaryUnavailable
                ? (this._workspacePrimaryOffline ? retainedPrimary() : null)
                : await ownApi().catch(error => {
                    if (!profiles.length) throw error;
                    return error?.status === 401 ? null : retainedPrimary();
                });
            const others = (await Promise.all(rest)).flat();
            return devices ? { devices: (primary?.devices || []).concat(others) } : (primary || []).concat(others);
        }
        const deviceMutation = path.match(/^\/api\/v1\/user\/devices\/([^/]+)(\/(?:revoke|resume|rename|authorize-pubkey))?$/);
        if (deviceMutation) {
            const devId = decodeURIComponent(deviceMutation[1]);
            const device = this.allDevices?.find(item => item.id === devId)
                || this.devices?.find(item => item.id === devId);
            const profile = profiles.find(item => item.id === device?.profile_id);
            if (deviceMutation[2] === '/rename' && (
                profile?.direct_device
                || device?.direct_endpoint
                || device?.direct_profile
                || device?.catalog_on_device
                || device?.relay_node_id != null
                || this._deviceViewerTarget?.(devId)
            )) {
                return this._renameDeviceOnOmtc(devId, body?.name);
            }
            if (profile && !profile.direct_device && !device.direct_endpoint) {
                const rawPath = '/api/v1/user/devices/' + encodeURIComponent(device.wire_id) + (deviceMutation[2] || '');
                return this._workspaceServerRequest(profile, method, rawPath, body);
            }
        }
        const rawIdSeg = path.startsWith(base + '/') ? path.slice(base.length + 1).split('/')[0] : '';
        const id = rawIdSeg ? decodeURIComponent(rawIdSeg) : '';
        const listed = id && this.sessions?.find(session => session.id === id);
        const deviceId = body?.device_id || listed?.device_id;
        const profileId = listed?.profile_id || deviceId?.split('~')[0];
        const profile = profiles.find(item => item.id === profileId);
        if (!profile) return ownApi();
        const target = this._deviceViewerTarget(deviceId);
        if (target) return this._deviceSessionApi(target, method, path, body);
        if (this.devices?.find(device => device.id === deviceId)?.catalog_on_device) {
            throw new Error(this.t('direct_device_unavailable'));
        }
        const rawPath = listed ? base + '/' + encodeURIComponent(listed.wire_id) + path.slice(base.length + 1 + rawIdSeg.length) : path;
        const rawBody = body?.device_id ? { ...body, device_id: deviceId.split('~')[1] } : body;
        const scope = this._sessionMetadataScope?.(profileId);
        try {
            const result = await this._workspaceServerRequest(profile, method, rawPath, rawBody);
            return result?.id && result.device_id ? this._workspaceSession(profile, result) : result;
        } catch (error) {
            if (!deviceId || !this._isDeviceCatalogMigratedError?.(error)
                || scope !== this._sessionMetadataScope?.(profileId)) throw error;
            const fresh = await this._workspaceDevices(profile);
            if (scope !== this._sessionMetadataScope?.(profileId)) throw error;
            this._syncDeviceCache?.(fresh, profile.id);
            const retryTarget = this._deviceViewerTarget(deviceId, fresh);
            if (retryTarget) return this._deviceSessionApi(retryTarget, method, path, body);
            throw new Error(this.t('direct_device_unavailable'));
        }
    }

    async _serverDeviceSessions(method, path, body) {
        const base = '/api/v1/terminal/sessions';
        if (method === 'GET' && (path === base || path === '/api/v1/terminal/clients')) {
            const { devices } = this._accountDevices(await this._readDeviceDirectory());
            this._syncDeviceCache?.(devices);
            const relayDevices = devices.filter(device =>
                device.catalog_on_device || device.relay_node_id != null || device.direct_endpoint);
            const legacyRequest = relayDevices.length && relayDevices.length === devices.length
                ? [] : this._serverApi(method, path);
            const [legacy, remote] = await Promise.all([legacyRequest, path !== base ? [] :
                Promise.all(relayDevices.map(device => {
                    const retained = () => (this.sessions || []).filter(session => session.device_id === device.id);
                    const target = this._deviceViewerTarget(device.id, devices);
                    return target ? this._listDeviceSessions(target, base) : (this._retainedCatalogRows?.(retained()) || retained());
                })),
            ]);
            if (!Array.isArray(legacy) || !relayDevices.length) return legacy;
            const relayIds = new Set(relayDevices.map(device => device.id));
            const merged = legacy.filter(item => !relayIds.has(item.device_id));
            if (path !== base) return merged.concat(relayDevices.map(device => ({
                device_id: device.id, device_name: device.name, client_key: 'device',
                connected: device.connected || !!device.direct_endpoint,
                client_os: device.client_os,
            })));
            return merged.concat(...remote);
        }
        const rawIdSeg = path.startsWith(base + '/') ? path.slice(base.length + 1).split('/')[0] : '';
        const id = rawIdSeg ? decodeURIComponent(rawIdSeg) : '';
        const deviceId = body?.device_id || this.sessions?.find(session => session.id === id)?.device_id;
        const target = deviceId && this._deviceViewerTarget(deviceId);
        if (!target && this.devices?.find(device => device.id === deviceId)?.catalog_on_device) {
            throw new Error(this.t('direct_device_unavailable'));
        }
        if (target) return this._deviceSessionApi(target, method, path, body);
        const scope = this._sessionMetadataScope?.();
        try {
            return await this._serverApi(method, path, body);
        } catch (error) {
            if (!deviceId || !this._isDeviceCatalogMigratedError?.(error)
                || scope !== this._sessionMetadataScope?.()) throw error;
            const { devices } = this._accountDevices(await this._serverApi('GET', '/api/v1/devices'));
            if (scope !== this._sessionMetadataScope?.()) throw error;
            this._syncDeviceCache?.(devices);
            const retryTarget = this._deviceViewerTarget(deviceId, devices);
            if (retryTarget) return this._deviceSessionApi(retryTarget, method, path, body);
            throw new Error(this.t('direct_device_unavailable'));
        }
    }

    _mergeFresherPushedSessions(sessions, startPushSeq) {
        if (!this._deviceCatalogPushSeq) return sessions;
        let merged = sessions;
        for (const [deviceId, latestSeq] of this._deviceCatalogPushSeq.entries()) {
            if (latestSeq > (startPushSeq.get(deviceId) || 0)) {
                const mux = this._deviceMuxMap?.get(deviceId);
                const cached = this._deviceCatalogCache?.get(deviceId);
                const raw = (mux?.lastCatalogRaw && Array.isArray(mux.lastCatalogRaw.sessions))
                    ? { target: mux.target, sessions: mux.lastCatalogRaw.sessions, device_name: mux.lastCatalogRaw.device_name }
                    : (cached && cached.target && Array.isArray(cached.sessions) ? cached : null);
                if (raw) {
                    const fresh = this._mapDeviceCatalogSessions(raw.target, raw.sessions, raw.device_name);
                    merged = merged.filter(s => s.device_id !== deviceId).concat(fresh);
                }
            }
        }
        return merged;
    }

    // Snapshot rows are display data only. Never restore routes, credentials,
    // trust decisions or live connection flags from storage.
    _snapshotFields(row, device) {
        const keys = device
            ? ['id', 'name', 'profile_id', 'profile_name', 'group_name', 'client_os', 'status']
            : ['id', 'device_id', 'device_name', 'profile_id', 'profile_name', 'name', 'group_name',
                'session_kind', 'agent_id', 'agent_name', 'agent_state', 'exit_code', 'keep_alive', 'activity_active', 'activity_completed_unread', 'status', 'pending', 'created_at', 'updated_at'];
        return Object.fromEntries(keys.filter(k => ['string', 'boolean', 'number'].includes(typeof row[k]))
            .map(k => [k, row[k]]));
    }

    _sha256HexFallback(bytes) {
        const k = [
            0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
            0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
            0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
            0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
            0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
            0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
            0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
            0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
        ];
        let h0 = 0x6a09e667, h1 = 0xbb67ae85, h2 = 0x3c6ef372, h3 = 0xa54ff53a;
        let h4 = 0x510e527f, h5 = 0x9b05688c, h6 = 0x1f83d9ab, h7 = 0x5be0cd19;
        const len = bytes.length;
        const bitLenHi = Math.floor((len * 8) / 0x100000000);
        const bitLenLo = (len * 8) >>> 0;
        const paddedLen = ((len + 9 + 63) & ~63);
        const buf = new Uint8Array(paddedLen);
        buf.set(bytes);
        buf[len] = 0x80;
        const dv = new DataView(buf.buffer);
        dv.setUint32(paddedLen - 8, bitLenHi, false);
        dv.setUint32(paddedLen - 4, bitLenLo, false);
        const w = new Uint32Array(64);
        const rotr = (x, n) => (x >>> n) | (x << (32 - n));
        for (let off = 0; off < paddedLen; off += 64) {
            for (let i = 0; i < 16; i++) w[i] = dv.getUint32(off + i * 4, false);
            for (let i = 16; i < 64; i++) {
                const s0 = rotr(w[i - 15], 7) ^ rotr(w[i - 15], 18) ^ (w[i - 15] >>> 3);
                const s1 = rotr(w[i - 2], 17) ^ rotr(w[i - 2], 19) ^ (w[i - 2] >>> 10);
                w[i] = (w[i - 16] + s0 + w[i - 7] + s1) >>> 0;
            }
            let a = h0, b = h1, c = h2, d = h3, e = h4, f = h5, g = h6, h = h7;
            for (let i = 0; i < 64; i++) {
                const S1 = rotr(e, 6) ^ rotr(e, 11) ^ rotr(e, 25);
                const ch = (e & f) ^ (~e & g);
                const t1 = (h + S1 + ch + k[i] + w[i]) >>> 0;
                const S0 = rotr(a, 2) ^ rotr(a, 13) ^ rotr(a, 22);
                const maj = (a & b) ^ (a & c) ^ (b & c);
                const t2 = (S0 + maj) >>> 0;
                h = g; g = f; f = e; e = (d + t1) >>> 0;
                d = c; c = b; b = a; a = (t1 + t2) >>> 0;
            }
            h0 = (h0 + a) >>> 0; h1 = (h1 + b) >>> 0; h2 = (h2 + c) >>> 0; h3 = (h3 + d) >>> 0;
            h4 = (h4 + e) >>> 0; h5 = (h5 + f) >>> 0; h6 = (h6 + g) >>> 0; h7 = (h7 + h) >>> 0;
        }
        return [h0, h1, h2, h3, h4, h5, h6, h7].map(v => v.toString(16).padStart(8, '0')).join('');
    }

    async _prepareSessionSnapshot() {
        const token = this._jwtToken;
        const server = this._serverUrl;
        const profile = this._shellInfo?.profile?.id;
        this._primarySnapshot = null;
        if (!token || !server || !this._hasTauriHost || this._mobileProfileDraft) return;
        const encoded = new TextEncoder().encode(JSON.stringify([server, profile, token]));
        let digestHex = '';
        try {
            if (typeof crypto !== 'undefined' && crypto?.subtle?.digest) {
                const hash = await crypto.subtle.digest('SHA-256', encoded);
                digestHex = Array.from(new Uint8Array(hash), b => b.toString(16).padStart(2, '0')).join('');
            }
        } catch (_) { /* Fall back to pure-JS SHA-256 below. */ }
        if (!digestHex) {
            try { digestHex = this._sha256HexFallback(encoded); } catch (_) { return; }
        }
        if (token !== this._jwtToken || server !== this._serverUrl || profile !== this._shellInfo?.profile?.id) return;
        this._primarySnapshot = { token, server, profile, key: 'omt.catalog.v1.' + digestHex };
        this._syncAcpDraftKeys?.();
    }

    _sessionSnapshotKeys() {
        const keys = new Map();
        const primary = this._primarySnapshot;
        if (primary && primary.server === this._serverUrl && primary.token === this._jwtToken
            && primary.profile === this._shellInfo?.profile?.id && !this._workspacePrimaryAuthExpired) {
            keys.set('', primary.key);
        } else if (this._shellInfo?.profile?.direct) {
            keys.set('', 'omt.catalog.v1.' + JSON.stringify([
                'direct',
                this._shellInfo.profile.id || '',
                this._shellInfo.profile.direct.fingerprint || '',
            ]));
        } else if (!this._hasTauriHost && this._userId != null && !this._workspacePrimaryUnavailable) {
            keys.set('', 'omt.catalog.v1.' + JSON.stringify([this._serverUrl || location.origin, this._userId]));
        }
        for (const p of this._workspaceProfiles || []) {
            if (p.needs_sign_in) continue;
            if (p.direct_device) {
                keys.set(p.id, 'omt.catalog.v1.' + JSON.stringify(['direct', p.id, p.direct_device.fingerprint || '']));
                continue;
            }
            // Mobile account IDs are unique per server/user. Desktop profile
            // partitions can be reused by another login.
            if (!this._shellInfo?.mobile_workspace_accounts && p.user_id == null) continue;
            keys.set(p.id, 'omt.catalog.v1.' + JSON.stringify([p.web_base_url, p.id, p.user_id]));
        }
        return keys;
    }

    _acpDraftKey(sessionId, session = this.sessions?.find(s => s.id === sessionId)) {
        if (!sessionId || !session) return null;
        const scope = this._sessionSnapshotKeys().get(session.profile_id || '');
        return scope ? 'omt.draft.v1.' + JSON.stringify([scope, sessionId]) : null;
    }

    _syncAcpDraftKeys() {
        for (const [sid, entry] of Object.entries(this.terminals || {})) {
            if (!entry?.acpView || typeof entry.acpView.setDraftKey !== 'function') continue;
            const sess = (this.sessions || []).find(s => s && s.id === sid) || entry.acpView.session;
            const nextKey = this._acpDraftKey(sid, sess);
            if (nextKey) entry.acpView.setDraftKey(nextKey);
        }
    }

    _migrateAcpDraftScope(oldScope, newScope) {
        if (!oldScope || !newScope || oldScope === newScope) return;
        const prefix = 'omt.draft.v1.' + JSON.stringify([oldScope, '']).slice(0, -2);
        const moves = [];
        try {
            for (let i = 0; i < localStorage.length; i++) {
                const oldDraftKey = localStorage.key(i);
                if (!oldDraftKey || !oldDraftKey.startsWith(prefix)) continue;
                let parsed;
                try { parsed = JSON.parse(oldDraftKey.slice('omt.draft.v1.'.length)); } catch (_) { continue; }
                if (!Array.isArray(parsed) || parsed.length !== 2 || parsed[0] !== oldScope || typeof parsed[1] !== 'string') continue;
                const val = localStorage.getItem(oldDraftKey);
                const newDraftKey = 'omt.draft.v1.' + JSON.stringify([newScope, parsed[1]]);
                moves.push([oldDraftKey, newDraftKey, val]);
            }
            for (const [oldDraftKey, newDraftKey, val] of moves) {
                if (val && !localStorage.getItem(newDraftKey)) {
                    localStorage.setItem(newDraftKey, val);
                }
                localStorage.removeItem(oldDraftKey);
            }
        } catch (_) { /* ignore storage errors */ }
        this._syncAcpDraftKeys();
    }

    _cacheAgentState(sessionId, state, exitCode) {
        if (state && this._agentWatchedSessions?.has(sessionId)) {
            this._agentNotifySessionEvent?.('acp_state', sessionId, { state, exitCode });
        }
        const row = this.sessions?.find(s => s.id === sessionId);
        if (!row || row._cachedAt || !state) return;
        const code = state === 'exited' && Number.isInteger(exitCode) ? exitCode : null;
        if (row.agent_state === state && (row.exit_code ?? null) === code) return;
        row.agent_state = state;
        row.exit_code = code;
        this._saveSessionSnapshot();
    }

    _forgetPrimarySnapshot() {
        const key = this._sessionSnapshotKeys().get('');
        this._primarySnapshot = null;
        this.sessions = (this.sessions || []).filter(row => row.profile_id || row.is_local_page);
        this.devices = (this.devices || []).filter(row => row.profile_id);
        this.allDevices = (this.allDevices || []).filter(row => row.profile_id);
        try { if (key) localStorage.removeItem(key); } catch (_) {}
    }

    _restoreSessionSnapshot() {
        const sessions = [], devices = [];
        for (const [profile, key] of this._sessionSnapshotKeys()) {
            try {
                const data = JSON.parse(localStorage.getItem(key));
                if (!Array.isArray(data?.devices) || !Array.isArray(data.sessions)) continue;
                if (!profile && this._primarySnapshot?.key === key) {
                    this._primarySnapshot.layoutUserId = data.layoutUserId;
                }
                const directProfile = profile
                    ? this._workspaceProfiles?.find(p => p.id === profile && p.direct_device)
                    : (this._shellInfo?.profile?.direct ? this._shellInfo.profile : null);
                const ids = new Set();
                for (const d of data.devices) {
                    if (!d?.id || typeof d.id !== 'string' || (d.profile_id || '') !== profile || !Number.isFinite(d.at)) continue;
                    ids.add(d.id);
                    if (directProfile) {
                        devices.push({
                            ...this._snapshotFields(d, true),
                            connected: false,
                            direct_profile: true,
                            ...(directProfile.local_mobile ? { local_direct_device: true } : {}),
                            ...(directProfile.direct_device ? { wire_id: this._directEndpointWireId(directProfile.direct_device) } : {}),
                        });
                    } else {
                        devices.push({ ...this._snapshotFields(d, true), connected: false, _cachedAt: d.at });
                    }
                }
                for (const s of data.sessions) {
                    if (!s?.id || typeof s.id !== 'string' || (s.profile_id || '') !== profile || !ids.has(s.device_id) || !Number.isFinite(s.at)) continue;
                    sessions.push({
                        ...this._snapshotFields(s, false),
                        _cachedAt: s.at,
                        ...(directProfile ? {} : { _cachedAccount: true }),
                    });
                }
            } catch (_) { /* Corrupt or unavailable local storage. */ }
        }
        if (!sessions.length && !devices.length) return false;
        this.sessions = sessions;
        this._mergeLocalPageSessions?.();
        this.allDevices = this.devices = devices;
        return true;
    }

    _saveSessionSnapshot() {
        const now = Date.now();
        for (const [profile, key] of this._sessionSnapshotKeys()) {
            const belongs = row => (row.profile_id || '') === profile;
            const devices = (this.devices || []).filter(belongs).map(d =>
                ({ ...this._snapshotFields(d, true), at: d._cachedAt || now }));
            // Never wipe a persisted snapshot while the owning account is still
            // offline/unverified and has not loaded any devices yet.
            if (!devices.length && ((!profile && this._workspacePrimaryOffline) || !this._lastCatalogSync)) {
                continue;
            }
            const ids = new Set(devices.map(d => d.id));
            let sessions = (this.sessions || []).filter(s => belongs(s) && !s.is_local_page && ids.has(s.device_id))
                .map(s => ({ ...this._snapshotFields(s, false), at: s._cachedAt || now }));
            try {
                const layoutUserId = profile ? undefined : this._userId ?? this._primarySnapshot?.layoutUserId;
                let text = JSON.stringify({ devices, sessions, layoutUserId });
                if (text.length > 512 * 1024 && sessions.length) {
                    const sorted = [...sessions].sort((a, b) =>
                        Date.parse(b.updated_at || b.created_at || '') - Date.parse(a.updated_at || a.created_at || ''));
                    while (sorted.length && text.length > 512 * 1024) {
                        sorted.length = Math.floor(sorted.length * 0.75);
                        text = JSON.stringify({ devices, sessions: sorted, layoutUserId });
                    }
                    sessions = sorted;
                }
                if (text.length <= 512 * 1024 && devices.length) localStorage.setItem(key, text);
                else localStorage.removeItem(key);
            } catch (_) { /* Quota failures must never interfere with live sync. */ }
        }
    }

    _newSessionOfflineReason() {
        if (!this.devices?.length) return this._workspacePrimaryOffline ? this._sessionT('catalog_account_offline') : '';
        // A single offline device must not disable the workspace picker.
        return this.devices.every(d => this._cachedSessionReason(d.id))
            ? this._cachedSessionReason(this.devices[0].id) : '';
    }

    _isKnownOfflineDevice(deviceId) {
        if (!deviceId) return false;
        const d = this.devices?.find(row => row.id === deviceId);
        if (!d || d._cachedAt) return false;
        const s = this.sessions?.find(row => row.device_id === deviceId && row._cachedAt);
        const primaryOffline = (this._workspacePrimaryOffline && !d.profile_id && !s?.profile_id)
            || Boolean(s?._cachedAccount && !d.connected && this._workspacePrimaryOffline);
        if (primaryOffline) return false;
        return d.connected === false && !d.direct_endpoint && !d.direct_profile;
    }

    _cachedSessionReason(deviceId) {
        const d = this.devices?.find(row => row.id === deviceId);
        const s = this.sessions?.find(row => row.device_id === deviceId && row._cachedAt);
        if (this._workspacePrimaryOffline && !d?.profile_id && !s?.profile_id) return this._sessionT('catalog_account_offline');
        if (d?._cachedAt || (s?._cachedAccount && !d?.connected && this._workspacePrimaryOffline)) return this._sessionT('catalog_account_offline');
        if (this._isKnownOfflineDevice(deviceId)) return this._sessionT('catalog_device_is_offline');
        if (s?._cachedAccount && !d?.connected) return this._sessionT('catalog_account_offline');
        if (s || this._deviceCatalogFailed?.has(deviceId) || (d?.connected === false && !d.direct_endpoint && !d.direct_profile)) return this._sessionT('catalog_device_offline');
        return '';
    }

    _showSnapshotMenuState(menu, deviceId) {
        const reason = this._cachedSessionReason(deviceId);
        if (!reason) return;
        const device = (this.allDevices || this.devices || []).find(row => row.id === deviceId);
        const isLocalDirect = !!this._directDeviceProfileId?.(device);
        const isAccountDirect = !isLocalDirect && !!device?.direct_endpoint;
        const accountOffline = reason === this._sessionT('catalog_account_offline');
        const canManageDirectOffline = isLocalDirect || (isAccountDirect && !accountOffline);
        for (const item of menu.querySelectorAll('[data-act]')) {
            if (['ctx-session-info', 'ctx-locate-device', 'ctx-device-info', 'ctx-session-colors', 'ctx-detach',
                'ctx-open-in-normal-view', 'ctx-open-in-split-view', 'ctx-device-trust',
                'ctx-session-grant-osan', 'ctx-device-grant-osan'].includes(item.dataset.act)) continue;
            if (canManageDirectOffline && (item.dataset.act === 'ctx-device-delete' || item.dataset.act === 'ctx-device-settings')) continue;
            item.removeAttribute('data-act');
            item.setAttribute('aria-disabled', 'true');
            item.removeAttribute('aria-haspopup');
            item.tabIndex = -1;
            item.title = reason;
            if (item.tagName === 'BUTTON') item.disabled = true;
        }
        const notice = document.createElement('div');
        notice.className = 'catalog-notice';
        notice.textContent = reason;
        menu.prepend(notice);
    }

    _refreshPreviewDevice(deviceId) {
        if (this._mobilePaused || this._deviceCatalogRequests?.has(deviceId)) return;
        const device = this.devices?.find(row => row.id === deviceId);
        if (!device || device._cachedAt || !device.connected) return;
        const target = this._deviceViewerTarget(deviceId);
        if (!target) return;
        // A visible preview gets an immediate read even during background polling backoff.
        this._deviceCatalogBackoff?.delete(deviceId);
        void this._listDeviceSessions(target, '/api/v1/terminal/sessions');
    }

    _cachedSyncProgress(deviceId) {
        const d = this.devices?.find(row => row.id === deviceId);
        const s = this.sessions?.find(row => row.device_id === deviceId && row._cachedAt);
        const labels = [
            this._sessionT('catalog_step_server'),
            this._sessionT('catalog_step_device'),
            this._sessionT('catalog_step_sync'),
        ];
        const build = (step, state, text, canRetry = false) => ({
            step,
            total: 3,
            state,
            text,
            canRetry,
            percent: step === 1 ? (state === 'active' ? 28 : 15) : step === 2 ? (state === 'active' ? 60 : 45) : (state === 'active' ? 88 : 72),
            steps: labels.map((label, idx) => {
                const num = idx + 1;
                let st = 'pending';
                if (num < step) st = 'done';
                else if (num === step) st = state === 'active' ? 'active' : (state === 'error' || state === 'auth_expired' ? 'warn' : 'waiting');
                return { num, label, status: st };
            }),
        });

        const primaryOffline = (this._workspacePrimaryOffline && !d?.profile_id && !s?.profile_id)
            || Boolean(d?._cachedAt && this._workspacePrimaryOffline)
            || Boolean(s?._cachedAccount && !d?.connected && this._workspacePrimaryOffline);
        if (primaryOffline) {
            if (this._workspacePrimaryAuthExpired) {
                return build(1, 'auth_expired', this._sessionT('catalog_step_auth_expired'), false);
            }
            if (this._primaryRecoveryInFlight) {
                return build(1, 'active', this._sessionT('catalog_step_auth_checking'), false);
            }
            return build(1, 'waiting', this._sessionT('catalog_step_auth_retry'), true);
        }
        if (!d || d._cachedAt) {
            return build(2, 'active', this._sessionT('catalog_step_device_loading'), false);
        }
        if (d.connected === false && !d.direct_endpoint && !d.direct_profile) {
            return {
                ...build(2, 'offline', this._sessionT('catalog_step_device_offline'), true),
                mode: 'offline',
                retryLabel: this._sessionT('catalog_sync_recheck'),
            };
        }
        if (this._untrustedCatalogDeviceIds?.has(deviceId)) {
            return build(3, 'error', this._sessionT('catalog_step_trust_pending'), true);
        }
        if (this._deviceCatalogRequests?.has(deviceId)) {
            return build(3, 'active', this._sessionT('catalog_step_catalog_syncing'), false);
        }
        if (this._deviceCatalogFailed?.has(deviceId)) {
            return build(3, 'error', this._sessionT('catalog_step_catalog_retry'), true);
        }
        return build(3, 'active', this._sessionT('catalog_step_attaching'), false);
    }

    _sidebarCachedSyncProgress(cached = null) {
        const rows = Array.isArray(cached)
            ? cached
            : [...(this.sessions || []), ...(this.devices || [])].filter(s => s?._cachedAt);
        const pendingDeviceIds = new Set();
        for (const row of rows) {
            const devId = row.device_id || row.id;
            if (devId) pendingDeviceIds.add(devId);
        }
        const firstDevId = pendingDeviceIds.values().next().value || '';
        if (!pendingDeviceIds.size) {
            return {
                deviceId: '',
                reason: this._sessionT('catalog_account_offline'),
                info: this._cachedSyncProgress(''),
            };
        }
        const allDeviceIds = new Set(pendingDeviceIds);
        for (const d of (this.devices || [])) {
            if (d?.id) allDeviceIds.add(d.id);
        }
        const knownOfflineIds = new Set();
        const activePendingIds = new Set();
        for (const devId of pendingDeviceIds) {
            if (this._isKnownOfflineDevice(devId)) knownOfflineIds.add(devId);
            else activePendingIds.add(devId);
        }
        const formatDeviceNames = (ids) => {
            const names = ids.map(devId => {
                const dev = this.devices?.find(row => row.id === devId);
                const sess = this.sessions?.find(row => row.device_id === devId);
                return dev?.name || dev?.device_name || sess?.device_name || devId;
            });
            const isZh = String(this._i18n?.getLanguage?.() || this.lang || '').toLowerCase().startsWith('zh');
            const sep = isZh ? '、' : ', ';
            const shown = names.slice(0, 2).join(sep);
            return names.length > 2
                ? this._sessionT('catalog_sidebar_offline_more', {
                    names: shown,
                    more: names.length - 2,
                    total: names.length,
                })
                : shown;
        };
        if (!activePendingIds.size && knownOfflineIds.size) {
            const offlineList = [...knownOfflineIds];
            const firstOfflineId = offlineList[0] || firstDevId;
            const onlineSynced = Math.max(0, allDeviceIds.size - knownOfflineIds.size);
            const namesText = formatDeviceNames(offlineList);
            const reason = onlineSynced > 0
                ? this._sessionT('catalog_sidebar_online_synced_offline', {
                    done: onlineSynced,
                    offline: knownOfflineIds.size,
                })
                : this._sessionT('catalog_sidebar_all_offline', {
                    offline: knownOfflineIds.size,
                });
            return {
                deviceId: firstOfflineId,
                reason,
                info: {
                    step: 2,
                    total: 3,
                    state: 'offline',
                    mode: 'offline',
                    percent: 100,
                    steps: [],
                    canRetry: true,
                    retryLabel: this._sessionT('catalog_sync_recheck'),
                    text: this._sessionT('catalog_sidebar_offline_detail', { names: namesText }),
                },
            };
        }
        const rank = (info) => {
            if (info.state === 'active') return info.step === 1 ? 50 : info.step === 2 ? 45 : 40;
            if (info.state === 'auth_expired') return 35;
            if (info.state === 'error') return 25;
            return 10;
        };
        const candidateIds = activePendingIds.size ? [...activePendingIds] : [...pendingDeviceIds];
        let bestDevId = candidateIds[0] || firstDevId;
        let bestInfo = this._cachedSyncProgress(bestDevId);
        let bestScore = rank(bestInfo);
        for (const devId of candidateIds) {
            const candidate = this._cachedSyncProgress(devId);
            const score = rank(candidate);
            if (score > bestScore || (score === bestScore && candidate.step < bestInfo.step)) {
                bestDevId = devId;
                bestInfo = candidate;
                bestScore = score;
            }
        }
        const syncableTotal = Math.max(activePendingIds.size, allDeviceIds.size - knownOfflineIds.size);
        const syncableDone = Math.max(0, syncableTotal - activePendingIds.size);
        const pendingCount = activePendingIds.size;
        // When most/some devices are ALREADY synced and only a few abnormal devices
        // failed (waiting for retry), show a calm compact summary naming them so
        // the user clearly knows the synced devices are live and ready to use.
        if (syncableDone > 0 && bestInfo.step === 3 && bestInfo.state === 'error') {
            const namesText = formatDeviceNames([...activePendingIds]);
            const reason = knownOfflineIds.size > 0
                ? this._sessionT('catalog_sidebar_partial_failed_offline', {
                    done: syncableDone,
                    total: syncableTotal,
                    failed: pendingCount,
                    offline: knownOfflineIds.size,
                })
                : this._sessionT('catalog_sidebar_partial_failed', {
                    done: syncableDone,
                    total: syncableTotal,
                    failed: pendingCount,
                });
            return {
                deviceId: bestDevId,
                reason,
                info: {
                    step: 3,
                    total: 3,
                    state: 'error',
                    mode: 'partial',
                    percent: Math.min(95, Math.round((syncableDone / Math.max(1, syncableTotal)) * 100)),
                    steps: [],
                    canRetry: true,
                    retryLabel: this._sessionT('catalog_sync_retry_now'),
                    text: this._sessionT('catalog_sidebar_partial_failed_detail', { names: namesText }),
                },
            };
        }
        let info = bestInfo;
        let reason = this._cachedSessionReason(bestDevId) || this._sessionT('catalog_account_offline');
        if (syncableDone > 0 && bestInfo.step === 3) {
            reason = knownOfflineIds.size > 0
                ? this._sessionT('catalog_sidebar_partial_syncing_offline', {
                    done: syncableDone,
                    total: syncableTotal,
                    pending: pendingCount,
                    offline: knownOfflineIds.size,
                })
                : this._sessionT('catalog_sidebar_partial_syncing', {
                    done: syncableDone,
                    total: syncableTotal,
                    pending: pendingCount,
                });
        }
        if (knownOfflineIds.size > 0 || syncableTotal > 1) {
            const suffix = knownOfflineIds.size > 0
                ? this._sessionT('catalog_sync_device_count_with_offline', {
                    done: syncableDone,
                    total: syncableTotal,
                    offline: knownOfflineIds.size,
                })
                : this._sessionT('catalog_sync_device_count', { done: syncableDone, total: syncableTotal });
            const ratio = syncableTotal > 0 ? syncableDone / syncableTotal : 0;
            const percent = bestInfo.step === 3
                ? Math.min(95, Math.max(bestInfo.percent, Math.round(62 + ratio * 33)))
                : bestInfo.percent;
            const baseText = (bestInfo.text || '').replace(/[。.]+\s*$/, '');
            info = {
                ...bestInfo,
                hideSnapshotTime: syncableDone > 0,
                percent,
                text: baseText ? `${baseText} · ${suffix}` : suffix,
            };
        }
        return {
            deviceId: bestDevId,
            reason,
            info,
        };
    }

    _catalogNoticeProgressHtml(info, deviceId = '') {
        if (!info) return '';
        const isCompact = info.mode === 'offline' || info.mode === 'partial';
        const stepsHtml = (info.steps || []).map(st => {
            const badge = st.status === 'done' ? '✓' : String(st.num);
            return `<span class="catalog-sync-step is-${this.escAttr(st.status)}">`
                + `<span class="catalog-sync-step-num">${this.escHtml(badge)}</span>`
                + `<span>${this.escHtml(st.label)}</span>`
                + `</span>`;
        }).join('');
        const fillCls = 'catalog-sync-fill'
            + (info.state === 'active' ? ' is-active' : '')
            + ((info.state === 'error' || info.state === 'auth_expired') ? ' is-warn' : '');
        const retryLabel = info.retryLabel || this._sessionT('catalog_sync_retry_now');
        return `<div class="catalog-sync-progress" data-sync-step="${this.escAttr(String(info.step))}" data-sync-state="${this.escAttr(info.state)}" data-sync-mode="${this.escAttr(info.mode || 'steps')}">`
            + `<div class="catalog-sync-steps"${isCompact ? ' hidden' : ''}>${stepsHtml}</div>`
            + `<div class="catalog-sync-track"${isCompact ? ' hidden' : ''}><div class="${fillCls}" style="width:${Math.max(0, Math.min(100, Number(info.percent) || 0))}%"></div></div>`
            + `<div class="catalog-sync-detail">`
            + `<span class="catalog-sync-indicator is-${this.escAttr(info.state)}" aria-hidden="true"></span>`
            + `<span class="catalog-sync-text">${this.escHtml(info.text)}</span>`
            + `<button type="button" class="catalog-sync-retry" data-act="retry-cached-sync" data-arg-device-id="${this.escAttr(deviceId || '')}"${info.canRetry ? '' : ' hidden'}>${this.escHtml(retryLabel)}</button>`
            + `</div>`
            + `</div>`;
    }

    _retryCachedSync(deviceId) {
        if (this._workspacePrimaryOffline) {
            void this._attemptPrimaryAccountRecovery?.();
            this._refreshSnapshotNotices?.();
            return;
        }
        if (deviceId) {
            this._deviceCatalogBackoff?.delete(deviceId);
        } else {
            this._deviceCatalogBackoff?.clear();
        }
        void this.fetchAllDevices?.();
        const d = deviceId ? this.devices?.find(row => row.id === deviceId) : null;
        if (d && !d._cachedAt && (d.connected || d.direct_endpoint || d.direct_profile)) {
            this._refreshPreviewDevice?.(deviceId);
        } else {
            void this.fetchSessions?.();
        }
        this._refreshSnapshotNotices?.();
    }

    _renderCatalogNoticeProgress(notice, deviceId, precomputedInfo = null, precomputedReason = null) {
        if (!notice) return;
        const label = notice.querySelector('strong');
        if (label) label.textContent = precomputedReason ?? this._cachedSessionReason(deviceId);
        const info = precomputedInfo || this._cachedSyncProgress(deviceId);
        let box = notice.querySelector('.catalog-sync-progress');
        if (!box) {
            box = document.createElement('div');
            box.className = 'catalog-sync-progress';
            const stepsRow = document.createElement('div');
            stepsRow.className = 'catalog-sync-steps';
            const track = document.createElement('div');
            track.className = 'catalog-sync-track';
            const fill = document.createElement('div');
            fill.className = 'catalog-sync-fill';
            track.appendChild(fill);
            const detailRow = document.createElement('div');
            detailRow.className = 'catalog-sync-detail';
            const indicator = document.createElement('span');
            indicator.className = 'catalog-sync-indicator';
            indicator.setAttribute('aria-hidden', 'true');
            const detailText = document.createElement('span');
            detailText.className = 'catalog-sync-text';
            const retryBtn = document.createElement('button');
            retryBtn.type = 'button';
            retryBtn.className = 'catalog-sync-retry';
            retryBtn.textContent = this._sessionT('catalog_sync_retry_now');
            retryBtn.addEventListener('click', (ev) => {
                ev.stopPropagation();
                this._retryCachedSync(notice.dataset.deviceId || deviceId);
            });
            detailRow.append(indicator, detailText, retryBtn);
            box.append(stepsRow, track, detailRow);
            notice.appendChild(box);
        }
        const isCompact = info.mode === 'offline' || info.mode === 'partial';
        const isSidebarCompact = notice.dataset.sidebarSync === '1' && isCompact;
        notice.classList.toggle('is-offline-summary', isSidebarCompact);
        const snapTime = notice.querySelector('.catalog-snapshot-time');
        if (snapTime) snapTime.hidden = isSidebarCompact || Boolean(info.hideSnapshotTime);
        notice.dataset.deviceId = deviceId || '';
        box.dataset.syncStep = String(info.step);
        box.dataset.syncState = info.state;
        box.dataset.syncMode = info.mode || 'steps';

        const stepsRow = box.querySelector('.catalog-sync-steps');
        if (stepsRow) {
            stepsRow.hidden = isCompact;
            stepsRow.textContent = '';
            for (const st of (info.steps || [])) {
                const chip = document.createElement('span');
                chip.className = `catalog-sync-step is-${st.status}`;
                const badge = document.createElement('span');
                badge.className = 'catalog-sync-step-num';
                badge.textContent = st.status === 'done' ? '✓' : String(st.num);
                const text = document.createElement('span');
                text.textContent = st.label;
                chip.append(badge, text);
                stepsRow.appendChild(chip);
            }
        }
        const track = box.querySelector('.catalog-sync-track');
        if (track) track.hidden = isCompact;
        const fill = box.querySelector('.catalog-sync-fill');
        if (fill) {
            fill.style.width = `${info.percent}%`;
            fill.classList.toggle('is-active', info.state === 'active');
            fill.classList.toggle('is-warn', info.state === 'error' || info.state === 'auth_expired');
        }
        const indicator = box.querySelector('.catalog-sync-indicator');
        if (indicator) {
            indicator.className = 'catalog-sync-indicator is-' + info.state;
        }
        const detailText = box.querySelector('.catalog-sync-text');
        if (detailText) detailText.textContent = info.text;
        const retryBtn = box.querySelector('.catalog-sync-retry');
        if (retryBtn) {
            retryBtn.hidden = !info.canRetry;
            retryBtn.textContent = info.retryLabel || this._sessionT('catalog_sync_retry_now');
            if (retryBtn.dataset.act === 'retry-cached-sync') {
                retryBtn.setAttribute('data-arg-device-id', deviceId || '');
            }
        }
    }

    _refreshSnapshotNotices() {
        for (const [sid, entry] of Object.entries(this.terminals || {})) {
            if (!entry?.snapshotPreview) continue;
            const session = (this.sessions || []).find(s => s.id === sid);
            const notice = entry.el?.querySelector('.catalog-notice');
            if (!notice) continue;
            const devId = session?.device_id || notice.dataset.deviceId;
            if (devId) this._renderCatalogNoticeProgress(notice, devId);
        }
        const sidebarNotice = typeof document !== 'undefined'
            ? document.querySelector('#sessionList .catalog-notice[data-sidebar-sync="1"]')
            : null;
        if (sidebarNotice) {
            const cached = [...(this.sessions || []), ...(this.devices || [])].filter(s => s?._cachedAt);
            if (cached.length || (this._workspacePrimaryOffline && !this._workspacePrimaryAuthExpired)) {
                const agg = this._sidebarCachedSyncProgress(cached);
                this._renderCatalogNoticeProgress(sidebarNotice, agg.deviceId, agg.info, agg.reason);
            }
        }
    }

    _resumeSnapshotViews() {
        for (const [sid, entry] of Object.entries(this.terminals || {})) {
            if (!entry.snapshotPreview) continue;
            const session = this.sessions.find(s => s.id === sid);
            if (!session) continue;
            if (session._cachedAt) {
                const notice = entry.el?.querySelector('.catalog-notice');
                if (notice) this._renderCatalogNoticeProgress(notice, session.device_id);
                continue;
            }
            entry.snapshotPreview = false;
            entry.el?.querySelector('.catalog-notice')?.remove();
            entry.el?.classList.remove('catalog-preview');
            if (entry.acpView) {
                const nextKey = this._acpDraftKey?.(sid, session);
                if (nextKey) entry.acpView.setDraftKey?.(nextKey);
                entry.acpView._autoResizeTextarea?.();
                if (typeof requestAnimationFrame === 'function') {
                    requestAnimationFrame(() => entry.acpView?._autoResizeTextarea?.());
                }
            }
            if (entry.userDetached || (sid !== this.currentSessionId && !this._splitPane?.(sid))) continue;
            this._persistDeadSessionState?.(entry, session);
            if (this._showDeadSessionOverlay?.(sid, entry, session)) continue;
            this._openSessionWS(sid);
        }
    }

    _retainedCatalogRows(rows, account = false) {
        if (!this._sessionSnapshotKeys) return rows;
        return rows.map(row => (row?.session_kind === 'page' || row?.is_local_page
            ? row
            : { ...row, _cachedAt: row._cachedAt || this._lastCatalogSync || Date.now(),
                _cachedAccount: account, connected: false }));
    }

    async fetchSessions() {
        if (this._mobilePaused) return;
        const requestSeq = this._sessionsRequestSeq = (this._sessionsRequestSeq || 0) + 1;
        const startPushSeq = new Map(this._deviceCatalogPushSeq || []);
        const scope = this._sessionListScope?.();
        const refresh = this._sessionMetadataRefresh = new Map();
        const current = () => requestSeq === this._sessionsRequestSeq && scope === this._sessionListScope?.();
        try {
            let sessions = await this.api('GET', '/api/v1/terminal/sessions');
            if (!current() || !Array.isArray(sessions)) return;
            if (typeof this._mergeFresherPushedSessions === 'function') {
                sessions = this._mergeFresherPushedSessions(sessions, startPushSeq);
            }
            // The completed-work marker used to be browser-local. Remove that
            // one-time cache now that omts is authoritative across devices.
            if (!this._legacySessionActivityUnreadRemoved) {
                try { globalThis.localStorage?.removeItem('terminalSessionActivityUnread'); } catch { /* optional storage */ }
                this._legacySessionActivityUnreadRemoved = true;
            }
            await this._seedSessionSignedNames(sessions.filter(row => !row._cachedAt));
            if (!current()) return;
            // Re-check pushSeq AFTER async signature verification so a push
            // arriving during _seedSessionSignedNames is never overwritten.
            if (typeof this._mergeFresherPushedSessions === 'function') {
                sessions = this._mergeFresherPushedSessions(sessions, startPushSeq);
            }
            const previousSessions = this.sessions;
            this._refreshSessionMetadata?.(sessions, refresh);
            this.sessions = sessions;
            this._mergeLocalPageSessions?.();
            this._lastCatalogSync = Date.now();
            this._saveSessionSnapshot?.();
            this._resumeSnapshotViews?.();
            this._pruneSessionMetadataEdits?.();
            this._noteSessionFirstSeen?.(this.sessions, { prune: true });
            this._pruneClosedSessionTerminals(this.sessions);
            const sessionsById = new Map((this.sessions || []).map((session) => [session.id, session]));
            if (typeof this._persistDeadSessionState === 'function') {
                for (const [sessionId, entry] of Object.entries(this.terminals || {})) {
                    const listed = sessionsById.get(sessionId) || null;
                    if (entry?.isPage || listed?.session_kind === 'page' || listed?.is_local_page) {
                        continue;
                    }
                    if (listed?.session_kind === 'acp' && entry && !entry.isAcp
                        && this._reconcileAcpTerminalEntry?.(sessionId)) {
                        continue;
                    }
                    if (listed?.device_id !== previousSessions?.find(item => item.id === sessionId)?.device_id) {
                        this.applyTerminalTheme?.(sessionId);
                    }
                    if (listed?._cachedAt) continue;
                    const wasEnded = entry?.ended;
                    this._persistDeadSessionState(entry, listed);
                    if (this._splitPane?.(sessionId) && !wasEnded && entry?.ended && !entry.frozenView) {
                        this._showDeadSessionOverlay(sessionId, entry, listed);
                    }
                }
            }
            if (this.currentSessionId) {
                const currentSession = sessionsById.get(this.currentSessionId) || null;
                const currentEntry = this.terminals?.[this.currentSessionId] || null;
                const overlay = document.getElementById('disconnectedOverlay');
                const collapsedReconnect = this._reconnectOverlayCollapsed != null;
                if (
                    currentEntry?.ended &&
                    overlay &&
                    (collapsedReconnect
                        || (overlay.style.display !== 'none'
                            && (overlay.dataset.mode === 'disconnected' || overlay.dataset.mode === 'reconnect-prompt'))) &&
                    typeof this._showDeadSessionOverlay === 'function'
                ) {
                    // _showDeadSessionOverlay routes through _showOverlayState,
                    // whose non-collapsible branch also drops the capsule and
                    // the connDot pulse — the "Reconnecting" hint must not
                    // outlive the session.
                    this._showDeadSessionOverlay(this.currentSessionId, currentEntry, currentSession);
                }
                if (typeof this._updateHeaderReconnectBtn === 'function') {
                    this._updateHeaderReconnectBtn();
                }
            }
            this.renderSessionList();
            void this._syncPrefsFromServer();
            if (typeof this._syncCurrentSessionDisplayName === 'function') {
                this._syncCurrentSessionDisplayName();
            }
            this._resumeWindowSession?.();
            if (this._pendingNormalSessionKey) this._restoreRememberedNormalSession(this._pendingNormalSessionKey);
            if (this._pendingSplitRestoreKey && !this._workspacePrimaryOffline) {
                const key = this._pendingSplitRestoreKey;
                this._pendingSplitRestoreKey = null;
                if (!this.currentSessionId && key === this._splitLayoutKey()) {
                    void this._splitRestoreOnLogin(Promise.resolve(true));
                }
            }
            if (!this._workspacePrimaryOffline && this._pendingOfflineRecovery) {
                this._tryReplayPendingOfflineRecovery?.();
            }
            return true;
        } catch (e) {
            if (current() && e?.status !== 401 && this.sessions?.length && this._retainedCatalogRows) {
                this.sessions = this._retainedCatalogRows(this.sessions, true);
                this.renderSessionList();
            }
            console.error('fetchSessions:', e);
        } finally {
            if (this._sessionMetadataRefresh === refresh) this._sessionMetadataRefresh = null;
        }
    }

    _pruneClosedSessionTerminals(sessions, shouldPrune = () => true) {
        const liveIds = new Set((sessions || []).map((session) => session.id));
        const listedById = new Map((this.sessions || []).filter((s) => s && s.id).map((s) => [s.id, s]));
        const isLocalPage = (sid) => {
            if (this.terminals?.[sid]?.isPage) return true;
            const listed = listedById.get(sid);
            if (listed?.session_kind === 'page' || listed?.is_local_page === true) return true;
            return Boolean(this._isPageSession?.(sid));
        };
        for (const view of this._splitMobileViews?.values() || [this._splitView]) {
            for (const sid of view?.panes.keys() || []) {
                if (!liveIds.has(sid) && !isLocalPage(sid) && shouldPrune(sid)) this._splitRemovePane(sid);
            }
        }
        for (const sessionId of Object.keys(this.terminals || {})) {
            if (liveIds.has(sessionId) || isLocalPage(sessionId) || !shouldPrune(sessionId)) continue;
            if (this.currentSessionId === sessionId) {
                const offlineInput = document.getElementById('offlineInput');
                const terminal = document.getElementById('terminal');
                const terminalPlaceholder = document.getElementById('terminalPlaceholder');
                const disconnectedOverlay = document.getElementById('disconnectedOverlay');
                this.currentSessionId = null;
                this.term = null;
                this.fitAddon = null;
                this.setConnected(false);
                // Nothing will reconnect after a prune — drop the reconnect
                // hints so no capsule/pulse floats over the placeholder.
                this._clearConnDotReconnecting?.();
                this._reconnectOverlayCollapsed = null;
                this._hideReconnectCapsule?.();
                if (offlineInput) offlineInput.style.display = 'none';
                if (terminal) terminal.style.display = 'none';
                if (terminalPlaceholder) terminalPlaceholder.style.display = 'flex';
                if (disconnectedOverlay) disconnectedOverlay.style.display = 'none';
                this.setSessionLabel('');
            }
            this._destroyTerminal(sessionId);
        }
    }

    // Signed-name state for a session, mirroring the device list's
    // signed-first pattern (devices.js signedNameState): the signed_name
    // record wins over the plain server-reported name, and a present-but-
    // unverified record is flagged (❔ in the list) instead of silently
    // trusted — omts controls both plain fields and unverified values (R13d).
    _sessionSignedNameState(session) {
        const rec = this._signedMetaCache && this._signedMetaCache.lookup('session', session.id, 'name');
        if (!rec) return { value: null, verified: true, reason: null };
        return {
            value: rec.value,
            verified: rec.state === 'verified',
            reason: rec.reason || null,
        };
    }

    // The stored session name WITHOUT the display-only " [device]" suffix —
    // commits (signed rename / badge confirm-and-re-sign) must use this, or
    // the suffix would be baked into signed_meta.
    _sessionBaseName(session) {
        if (!session) return '';
        const signed = this._sessionSignedNameState(session);
        const rawId = String(session.id || '');
        const shortId = (rawId.split('~').pop() || rawId).substring(0, 8);
        return (signed.value != null && signed.value !== '' ? signed.value : '')
            || session.name || session.cmd || shortId;
    }

    _sessionDeviceName(row) {
        if (row?.session_kind === 'page' || row?.is_local_page) {
            return this._sessionT('page_local_label');
        }
        const id = row?.device_id;
        if (id) {
            if (this._sessionDeviceIndex?.devices !== this.devices || this._sessionDeviceIndex?.all !== this.allDevices) {
                const byId = new Map();
                for (const d of this.allDevices || []) byId.set(d.id, d);
                for (const d of this.devices || []) byId.set(d.id, d);
                this._sessionDeviceIndex = { devices: this.devices, all: this.allDevices, byId };
            }
            const device = this._sessionDeviceIndex?.byId.get(id);
            const signed = this._signedMetaCache?.lookup('device', id, 'name');
            const known = (signed?.state === 'verified' && signed.value) || this._syncedDeviceName(id)
                || device?.raw_name || device?.name;
            if (known) return known.trim();
        }
        const raw = row?.raw_device_name?.trim();
        if (raw) return raw;
        const name = row?.device_name?.trim() || '';
        const suffix = row?.profile_name && ' · ' + row.profile_name.trim();
        return suffix && name.endsWith(suffix) ? name.slice(0, -suffix.length).trim() : name;
    }

    _sessionDisplayName(session) {
        const baseName = this._sessionBaseName(session);
        const deviceName = this._sessionDeviceName(session);
        return deviceName ? `${baseName} [${deviceName}]` : baseName;
    }

    _syncCurrentSessionDisplayName() {
        if (!this.currentSessionId) return;
        const session = (this.sessions || []).find((item) => item.id === this.currentSessionId);
        if (!session) return;
        const label = this._sessionDisplayName(session);
        this.setSessionLabel(label);
    }

    _applySessionActivityUpdate(sessionId, active) {
        const session = (this.sessions || []).find(item => item.id === sessionId);
        if (!session || typeof active !== 'boolean' || session.activity_active === active) return;
        const wasActive = session.activity_active === true;
        session.activity_active = active;
        if (wasActive && active === false) {
            session.activity_completed_unread = true;
        }
        this.renderSessionList();
        this._emitCdpEvent?.('session_activity_changed', { id: sessionId, active });
    }

    _applySessionActivityAcknowledged(sessionId) {
        const session = (this.sessions || []).find(item => item.id === sessionId);
        if (session?.activity_completed_unread === true) {
            session.activity_completed_unread = false;
            this.renderSessionList();
        }
        // The push is only an invalidation signal. Refetch from omts so a
        // delayed activity transition cannot be overwritten by stale state.
        void this.fetchSessions();
    }

    // The pending flag is an invalidation broadcast: another omta instance
    // toggled it. Refetch for the authoritative value rather than trusting
    // the push timing.
    _applySessionPendingChanged(sessionId) {
        void sessionId;
        void this.fetchSessions();
    }

    // ------------------------------------------------------------------
    // LOCAL create-intent registry (security boundary, codex audit
    // 2026-09-11 #1). Every human create entry point records the exact
    // user-confirmed parameters for the session id it just created, and
    // e2e.js's TYPE_CREATE consumes ONLY this record (or the agent's own
    // pending create, #211). A session without a local intent is never
    // spawned by an attaching browser — a compromised omts cannot
    // manufacture a spawn by rewriting the HTTP session record, because
    // the record's cmd/args/cwd are no longer read at spawn time.
    //
    // localStorage (not in-memory) so a refresh mid-create still spawns:
    // the page reloads, the E2E handshake completes, and the recorded
    // intent is the user's own decision for that exact session id. Entries
    // are pruned by TTL; a leftover entry is inert (it can only ever spawn
    // its own session id, which only the real session carries).
    // ------------------------------------------------------------------
    _localCreateMap() {
        const STORE_KEY = 'terminalPendingCreates';
        const TTL_MS = 10 * 60 * 1000;
        let parsed = null;
        try { parsed = JSON.parse(localStorage.getItem(STORE_KEY) || 'null'); } catch { parsed = null; }
        if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) return {};
        const now = Date.now();
        let dirty = false;
        for (const [sid, entry] of Object.entries(parsed)) {
            if (!entry || typeof entry !== 'object'
                || typeof entry.ts !== 'number'
                || now - entry.ts > TTL_MS) {
                delete parsed[sid];
                dirty = true;
            }
        }
        if (dirty) {
            try { localStorage.setItem(STORE_KEY, JSON.stringify(parsed)); } catch { /* optional storage */ }
        }
        return parsed;
    }

    // Pre-create storage probe (2026-11-25 macOS incident). WKWebView's
    // localStorage can fail at the storage backend while reads still work:
    // setItem enters the page-side map, the backend answers SQLITE_BUSY
    // ("database is locked"), and the error resync drops the key again.
    // A create intent written in that state is silently lost, no encrypted
    // TYPE_CREATE is ever sent, and the new session retries forever in
    // "starting". Probe with a throwaway key and read it back after the
    // backend round-trip, so the create flow can refuse BEFORE the server
    // row exists instead of leaving an unstartable session behind.
    async _localCreateStorageWritable() {
        const key = '__omt_create_storage_probe';
        const token = String(Date.now()) + ':' + Math.random().toString(36).slice(2);
        try {
            localStorage.setItem(key, token);
        } catch {
            return false;
        }
        // Long enough for WebKit's async storage round-trip to report a
        // backend failure and re-sync the page map; short enough not to be
        // noticeable before a create.
        await new Promise((resolve) => setTimeout(resolve, 250));
        let ok = false;
        try { ok = localStorage.getItem(key) === token; } catch { ok = false; }
        try { localStorage.removeItem(key); } catch { /* best effort */ }
        return ok;
    }

    _registerLocalCreate(sessionId, { cmd, args, cwd, name, deviceId }) {
        const sid = String(sessionId || '');
        if (!sid) return;
        const map = this._localCreateMap();
        // #239 R2: capture the approved device's TOFU-pinned identity key at
        // approval time; the TYPE_CREATE send gate compares it against the
        // peer key the E2E handshake actually verified (the relay-controlled
        // record's device_id alone is not a binding — #239 R2).
        let approvedPubkeyRawB64 = null;
        try {
            const hosts = JSON.parse(localStorage.getItem('omt_known_hosts') || '{}');
            const host = hosts && hosts[String(deviceId || '')];
            approvedPubkeyRawB64 = (host && host.pubkey_raw_b64) || null;
        } catch { /* malformed store — treated as unpinned */ }
        const approvedDirectFingerprint = this._deviceViewerTarget?.(deviceId)?.fingerprint;
        map[sid] = {
            cmd: String(cmd || ''), args: String(args || ''), cwd: String(cwd || ''),
            name: String(name || ''), deviceId: String(deviceId || ''),
            approvedPubkeyRawB64: approvedPubkeyRawB64 || null,
            ...(approvedDirectFingerprint ? { approvedDirectFingerprint } : {}),
            // #239 R2: no pin at approval time — the send gate then requires
            // a fresh TOFU ceremony and _freezeLocalCreatePubkey pins the
            // confirmed key into this record.
            approvedUnpinned: !approvedPubkeyRawB64,
            ts: Date.now(),
        };
        try {
            localStorage.setItem('terminalPendingCreates', JSON.stringify(map));
        } catch (err) {
            // The write is security-critical: without it the attach cannot
            // see this create and the session stays "starting". There is no
            // safe in-memory fallback here (a per-window copy could replay a
            // consumed intent from another window) — surface the failure so
            // the opaque "no local create intent" line can be traced.
            // Name only: the console stringifier prints Error.stack, which
            // carries the page URL; this log may be copied into a report.
            console.warn('create-intent: localStorage write failed', (err && err.name) || 'Error');
        }
    }

    _peekLocalCreate(sessionId) {
        const sid = String(sessionId || '');
        if (!sid) return null;
        const entry = this._localCreateMap()[sid] || null;
        if (!entry) return null;
        return {
            cmd: entry.cmd, args: entry.args, cwd: entry.cwd, name: entry.name,
            deviceId: entry.deviceId,
            approvedPubkeyRawB64: entry.approvedPubkeyRawB64 || null,
            approvedUnpinned: entry.approvedUnpinned === true,
            ...(typeof entry.approvedDirectFingerprint === 'string'
                ? { approvedDirectFingerprint: entry.approvedDirectFingerprint } : {}),
        };
    }

    // #239 R2 round 2: pin the ceremony-confirmed identity key into the
    // local create intent after the send gate accepted an unpinned target
    // over a fresh TOFU ceremony — a reconnect retry then compares keys.
    _freezeLocalCreatePubkey(sessionId, pubkeyB64) {
        const sid = String(sessionId || '');
        if (!sid || !pubkeyB64) return;
        const map = this._localCreateMap();
        if (!map[sid]) return;
        map[sid].approvedPubkeyRawB64 = String(pubkeyB64);
        map[sid].approvedUnpinned = false;
        try { localStorage.setItem('terminalPendingCreates', JSON.stringify(map)); } catch { /* optional storage */ }
    }

    _forgetLocalCreate(sessionId) {
        const sid = String(sessionId || '');
        if (!sid) return;
        const map = this._localCreateMap();
        if (!map[sid]) return;
        delete map[sid];
        try { localStorage.setItem('terminalPendingCreates', JSON.stringify(map)); } catch { /* optional storage */ }
    }

    // Quick-create from the session context menu: a fresh session on the
    // same machine with the default command. Mirrors createSession()'s
    // dimension handling but skips the dialog.
    async createSessionOnDeviceOf(sessionId, anchor, replacementSlot) {
        const split = this._splitView;
        const context = this._splitSessionMenuCell;
        const origin = replacementSlot || (context?.view === split && context?.sessionId === sessionId ? context.slot : null);
        this.hideContextMenu();
        const session = (this.sessions || []).find(item => item.id === sessionId);
        if (!session || !session.device_id) return;
        if (!this._quickCreateInFlight) this._quickCreateInFlight = new Set();
        if (this._quickCreateInFlight.has(session.device_id)) return;
        this._quickCreateInFlight.add(session.device_id);
        const deviceName = this._sessionDeviceName(session) || session.device_id;
        let dismissBusyToast = typeof this.showToast === 'function'
            ? this.showToast(this._sessionT('session_quick_creating', { name: deviceName }), 30000, { nonDismissible: true })
            : null;
        const clearBusyToast = () => {
            if (typeof dismissBusyToast === 'function') {
                dismissBusyToast();
                dismissBusyToast = null;
            }
        };
        let slot = null;
        try {
            slot = split ? await this._splitReserveCreateSlot(split, origin, anchor) : null;
            if (split && !slot) return;
            await this.fetchClients();
            const value = this._preferredNewSessionConnectionValue(session.device_id);
            if (!value) {
                clearBusyToast();
                // getDeviceName depends on this.devices being fetched; the error
                // path must survive without it.
                const name = (this.devices || []).find(d => d.id === session.device_id)?.name
                    || session.device_id;
                this.showMessage(this._sessionT('error_title'), this._sessionT('session_new_on_device_unavailable', { name }), 'error');
                return;
            }
            const colonIdx = value.indexOf(':');
            const deviceId = value.substring(0, colonIdx);
            const clientKey = value.substring(colonIdx + 1);
            const client = (this.clients || []).find(c => this._newSessionConnectionValue(c) === value);
            const defaults = this._resolveNewSessionDefaults(client || {}, deviceId);
            // SECURITY (#2): no cmd/args/cwd — and no arbitrary cmd-derived name —
            // in the HTTP create. The executable parameters travel only inside the
            // encrypted TYPE_CREATE this browser sends from its local create
            // intent (_registerLocalCreate); omts never sees them in plaintext.
            // Exception (#236): quick-create always spawns the resolved default
            // shell, so the bare shell name rides along as the display name.
            const body = { device_id: deviceId, client_key: clientKey };
            const defaultName = this._defaultSessionName(defaults.cmd, defaults);
            if (defaultName) body.name = defaultName;
            // Mirrors createSession()'s dimension handling: exact xterm.js size
            // when a terminal is attached (critical on Windows where conhost
            // fixes the buffer at creation), else estimate from #terminalArea.
            const term = replacementSlot ? this.terminals?.[sessionId]?.term : this.term;
            if (term) {
                body.cols = term.cols;
                body.rows = term.rows;
            } else {
                const el = document.getElementById('terminalArea');
                if (el && el.offsetWidth > 0 && el.offsetHeight > 0) {
                    body.cols = Math.max(80, Math.floor((el.offsetWidth - 8) / 8.4));
                    body.rows = Math.max(24, Math.floor((el.offsetHeight - 8) / 17));
                }
            }
            if (this._splitView !== split) return;
            // Fail before the server row exists: without a writable local
            // store the encrypted TYPE_CREATE can never be authorized, so
            // the session would sit in "starting" forever (#macos 2026-11-25).
            if (!await this._localCreateStorageWritable()) {
                const err = new Error(this._sessionT('session_create_storage_unavailable'));
                err.omtCode = 'OMT-S101';
                throw err;
            }
            // Use the group shown in the sidebar, including a move awaiting acknowledgement.
            const source = this._sessionWithMetadata(this.sessions?.find(item => item.id === sessionId) || session);
            const group = source.group_name || this._sessionDeviceName(client) || this._sessionDeviceName(source);
            const groupTooLong = Array.from(group).length > 256;
            if (group && !groupTooLong) body.group_name = group;
            const created = await this.api('POST', '/api/v1/terminal/sessions', body);
            // api() answers a 401 with showLogin() and `undefined` — stop
            // here instead of tripping over `created.id` (which would land in
            // the catch below and read as a failed session creation).
            if (!created) return;
            this._registerLocalCreate(created.id, {
                cmd: defaults.cmd, args: defaults.args, cwd: defaults.cwd,
                name: defaultName, deviceId,
            });
            this._rememberNewSessionDevice(value);
            await this.fetchSessions();
            clearBusyToast();
            if (split) await this._splitPlaceCreated(split, slot, { device_id: deviceId, ...created });
            else this.connectTerminal(created.id);
            if (groupTooLong) {
                this.showMessage(this._sessionT('session_info_title'),
                    this._sessionT('group_name_too_long_for_quick_create', { max: 256 }), 'info');
            }
        } catch (e) {
            clearBusyToast();
            const details = e?.e2eRejectDetails;
            if (details && (details.kind === 'authorized_keys_missing' || details.kind === 'password_rejected')) {
                this._showE2eAuthorizePubkeyModal(details.sessionId || null, details, () => {
                    void this.createSessionOnDeviceOf(sessionId, anchor, replacementSlot);
                });
                return;
            }
            console.error('createSessionOnDeviceOf:', e);
            // The C101 fallback covers this whole create flow (the request
            // dominates it; post-create bookkeeping failures are rare and
            // still show their own message).
            this.showMessage(this._sessionT('error_title'),
                this._errorCodeLine(e.omtCode || 'CONNECT_SESSION_CREATE_FAILED', String(e.message || e)), 'error');
        } finally {
            clearBusyToast();
            this._quickCreateInFlight?.delete(session.device_id);
            if (slot) this._splitReleaseCreateSlot(split, slot);
        }
    }

    _sessionMetadataScope(profileId) {
        if (profileId) {
            const profile = this._workspaceProfiles?.find(item => item.id === profileId);
            return profile && JSON.stringify([profile.id, profile.web_base_url, profile.user_id, profile.direct_device?.fingerprint]);
        }
        return JSON.stringify([
            this._primarySessionMetadataRevision, this._serverUrl, this._userId, this._shellInfo?.profile?.id,
        ]);
    }

    _sessionListScope() {
        return JSON.stringify([this._sessionMetadataScope(),
            ...(this._workspaceProfiles || []).map(profile => this._sessionMetadataScope(profile.id)).sort(),
        ]);
    }

    _invalidatePrimarySessionMetadata() {
        this._primarySessionMetadataRevision = (this._primarySessionMetadataRevision || 0) + 1;
        this._pruneSessionMetadataEdits();
    }

    _sessionMetadataRow(edit) {
        if (edit.scope !== this._sessionMetadataScope(edit.profileId)) return null;
        if (edit.profileId) {
            if (this._workspaceProfiles?.find(profile => profile.id === edit.profileId)?.needs_sign_in) return null;
        } else if (this._workspacePrimaryUnavailable) return null;
        return this.sessions?.find(row => row.id === edit.id && row.device_id === edit.deviceId
            && row.status !== 'pending_close') || null;
    }

    _sessionMetadataValue(row, field) {
        return field === 'pending' ? row.pending === true : row.group_name || '';
    }

    _sessionWithMetadata(row) {
        if (!row || !this._sessionMetadataEdits?.size) return row;
        const pending = this._sessionMetadataEdits.get(row.id + ':pending');
        const group = this._sessionMetadataEdits.get(row.id + ':group_name');
        if (!pending && !group) return row;
        return {
            ...row,
            pending: pending ? pending.intent.value : row.pending,
            group_name: group ? group.intent.value : row.group_name,
        };
    }

    _refreshSessionMetadata(rows, acknowledged) {
        const versions = this._sessionCatalogMetadataVersions;
        const direct = new Map((this.sessions || []).filter(row => Number.isFinite(row.updated_ms))
            .map(row => [row.id, row]));
        for (const row of rows) {
            const current = direct.get(row.id);
            if (!current || current.device_id !== row.device_id || row === current) continue;
            for (const field of ['pending', 'group_name']) {
                const version = versions?.get(current)?.[field] ?? current.updated_ms;
                if (row.updated_ms < version) {
                    row[field] = current[field];
                    this._noteSessionCatalogMetadataVersion(row, field, version);
                }
            }
        }
        if (!acknowledged?.size) return;
        const incoming = new Map(rows.map(row => [row.id, row]));
        for (const { edit, value, pushSeq } of acknowledged.values()) {
            const row = incoming.get(edit.id);
            if (row && row.device_id === edit.deviceId && this._sessionMetadataRow(edit)
                && pushSeq === this._deviceCatalogPushSeq?.get(edit.deviceId)) row[edit.field] = value;
        }
    }

    _noteSessionCatalogMetadataVersion(row, field, version) {
        const versions = this._sessionCatalogMetadataVersions ||= new WeakMap();
        const fields = versions.get(row) || {};
        fields[field] = version;
        versions.set(row, fields);
    }

    _pruneSessionMetadataEdits() {
        for (const [key, edit] of this._sessionMetadataEdits || []) {
            if (!this._sessionMetadataRow(edit)) this._sessionMetadataEdits.delete(key);
        }
        const undo = this._sessionMetadataUndo;
        if (!undo) return;
        const row = this._sessionMetadataRow(undo.edit);
        if (!row || this._sessionMetadataValue(this._sessionWithMetadata(row), undo.edit.field) !== undo.intent.value) {
            this._dismissSessionMetadataUndo();
        }
    }

    _dismissSessionMetadataUndo() {
        this._sessionMetadataUndo?.dismiss?.();
        this._sessionMetadataUndo = null;
    }

    _toggleSessionPending(sessionId, focusUndo = false) {
        const anchor = this._sessionMenuKeyboardAnchor;
        this.hideContextMenu();
        const row = this._sessionWithMetadata(this.sessions?.find(item => item.id === sessionId));
        if (row) return this._editSessionMetadata(row.id, 'pending', row.pending !== true, focusUndo, anchor);
    }

    _editSessionMetadata(id, field, value, focusUndo, anchor, restoreOrder) {
        this._pruneSessionMetadataEdits();
        const row = this.sessions?.find(item => item.id === id);
        if (!row) return;
        const previous = this._sessionMetadataValue(this._sessionWithMetadata(row), field);
        if (previous === value) return;
        const edits = this._sessionMetadataEdits ||= new Map();
        const key = id + ':' + field;
        const edit = edits.get(key) || {
            id, field, key, deviceId: row.device_id, profileId: row.profile_id,
            scope: this._sessionMetadataScope(row.profile_id),
        };
        if (!edit.scope || !this._sessionMetadataRow(edit)) return;
        const intent = { value, restoreOrder };
        this._dismissSessionMetadataUndo();
        const task = this._queueSessionMetadataEdit(edit, intent);
        if (field === 'pending') {
            return task;
        }
        const undo = this._sessionMetadataUndo = { edit, intent };
        const name = this._sessionDisplayName(row);
        const textKey = 'session_group_moved';
        undo.dismiss = this.showToast?.(this._sessionT(textKey, {
            name, group: value || this._sessionT('default_group'),
        }), 4000, {
            actionLabel: this._sessionT('undo_action'),
            focusAction: focusUndo,
            onDismiss: hadFocus => {
                if (this._sessionMetadataUndo === undo) this._sessionMetadataUndo = null;
                if (hadFocus) this._focusSessionActionOrigin(edit.id, anchor);
            },
            onAction: () => {
                const current = this._sessionMetadataRow(edit);
                if (!current || this._sessionMetadataValue(this._sessionWithMetadata(current), field) !== value) return;
                const undoTask = this._queueSessionMetadataEdit(edit, {
                    value: previous, undo: true, restoreOrder: restoreOrder?.(),
                });
                if (focusUndo) this._focusSessionActionOrigin(edit.id, anchor);
                return undoTask;
            },
        });
        return task;
    }

    _queueSessionMetadataEdit(edit, intent) {
        const running = this._sessionMetadataEdits.get(edit.key) === edit;
        edit.intent = intent;
        this._sessionMetadataEdits.set(edit.key, edit);
        this.renderSessionList();
        if (!running) edit.task = this._saveSessionMetadata(edit);
        return edit.task;
    }

    async _saveSessionMetadata(edit) {
        const { id, field, key } = edit;
        const edits = this._sessionMetadataEdits;
        const path = '/api/v1/terminal/sessions/' + encodeURIComponent(id);
        while (edits.get(key) === edit && this._sessionMetadataRow(edit)) {
            const intent = edit.intent;
            let error;
            let result;
            try {
                result = await this.api('PATCH', path, { [field]: intent.value });
                if (!result) throw new Error(this._sessionT('direct_device_action_unavailable'));
            } catch (cause) {
                error = cause;
            }
            const row = this._sessionMetadataRow(edit);
            if (edits.get(key) !== edit || !row) break;
            const version = this._sessionCatalogMetadataVersions?.get(row)?.[field] ?? row.updated_ms;
            if (!error && !(result.updated_ms < version)) {
                row[field] = Object.hasOwn(result, field) ? this._sessionMetadataValue(result, field) : intent.value;
                if (Number.isFinite(result.updated_ms)) this._noteSessionCatalogMetadataVersion(row, field, result.updated_ms);
                this._sessionMetadataRefresh?.set(key, {
                    edit, value: row[field], pushSeq: this._deviceCatalogPushSeq?.get(edit.deviceId),
                });
            }
            const missing = error?.status === 404 || error?.message === 'unknown session';
            if (edit.intent !== intent && !missing) continue;
            edits.delete(key);
            if (error) {
                if (this._sessionMetadataValue(row, field) !== intent.value) intent.restoreOrder?.();
                if (this._sessionMetadataUndo?.edit === edit) this._dismissSessionMetadataUndo();
                const messageKey = missing ? 'session_metadata_missing'
                    : intent.undo ? 'session_metadata_undo_failed'
                        : field === 'pending' ? 'session_pending_toggle_failed' : 'session_move_failed';
                this.showToast?.(this._sessionT(messageKey, { message: error.message }), 6500, {
                    aboveAction: !!this._sessionMetadataUndo,
                });
                void this.fetchSessions();
            } else if (intent.undo) {
                this.showToast?.(this._sessionT('session_metadata_undone'), 3200, {
                    aboveAction: !!this._sessionMetadataUndo,
                });
            }
            if (error || row[field] !== intent.value) {
                this._pruneSessionMetadataEdits();
                this.renderSessionList();
            }
            break;
        }
        if (edits.get(key) === edit) {
            edits.delete(key);
            this._pruneSessionMetadataEdits();
            this.renderSessionList();
        }
    }

    async _acknowledgeSessionActivity(sessionId) {
        if (!sessionId) return false;
        const session = (this.sessions || []).find(item => item.id === sessionId);
        if (session?._cachedAt || session?.activity_completed_unread !== true) return false;

        session.activity_completed_unread = false;
        this.renderSessionList();
        try {
            await this.api(
                'POST',
                `/api/v1/terminal/sessions/${encodeURIComponent(sessionId)}/activity-read`,
            );
            return true;
        } catch (e) {
            console.warn('acknowledge session activity:', e);
            await this.fetchSessions();
            return false;
        }
    }

    async _seedSessionSignedNames(sessions) {
        const cache = this._signedMetaCache;
        if (!cache || typeof cache.seedRecord !== 'function') return;
        for (const session of (sessions || [])) {
            const meta = session.signed_name;
            if (!meta || meta.rev == null) continue;

            // Verify HTTP-delivered records through the same path the WS
            // broadcast uses (the payload carries sig_b64). Seeding a plain
            // 'unverified' record here left a lingering ❔ badge after a
            // rename whenever the TypeSignedMetaPut broadcast raced the
            // fetchSessions refresh or was missed entirely.
            const entry = this._signedNameEntryFromSession(session);
            if (entry && typeof cache.ingest === 'function') {
                try {
                    await cache.ingest([entry], {
                        verify: async (e) => await this._verifySignedMetaEntry(e),
                    });
                    continue;
                } catch (e) {
                    console.warn('signed_name: failed to verify listed session metadata:', e);
                }
            }

            cache.seedRecord({
                scope: 'session',
                scope_id: session.id,
                field: 'name',
                value: meta.value || '',
                rev: meta.rev,
                signer_fp: meta.signer_fp || '',
                state: 'unverified',
                reason: entry ? 'verify_unavailable' : 'bad_sig',
            });
        }
        // record_missing guard (#178): a name whose signed record we have
        // VERIFIED before (persisted max_rev floor) but which now arrives with
        // NO record was silently renamed server-side — flag it. Names that
        // were never signed stay quiet (no baseline to compare against).
        // This path never signs anything; clearing the badge requires an
        // explicit user action (rename or the dialog's confirm-and-re-sign).
        if (typeof cache.hasVerifiedHistory === 'function') {
            const seen = new Set((sessions || []).filter(s => s.signed_name).map(s => s.id));
            for (const session of (sessions || [])) {
                if (seen.has(session.id)) continue;
                if (await cache.hasVerifiedHistory('session', session.id, 'name')) {
                    cache.seedRecord({
                        scope: 'session',
                        scope_id: session.id,
                        field: 'name',
                        value: '',
                        rev: 0,
                        signer_fp: '',
                        state: 'unverified',
                        reason: 'record_missing',
                    });
                }
            }
        }
    }

    _signedNameEntryFromSession(session) {
        const meta = session && session.signed_name;
        if (!meta || meta.rev == null || !meta.sig_b64) return null;
        try {
            const sig = Uint8Array.from(atob(meta.sig_b64), c => c.charCodeAt(0));
            return {
                scope: 'session',
                scope_id: session.id,
                wire_scope_id: session.wire_id || session.id,
                field: 'name',
                value: new TextEncoder().encode(meta.value || ''),
                rev: meta.rev,
                issued_at: meta.issued_at || 0,
                signer_fp: meta.signer_fp || '',
                sig,
            };
        } catch (e) {
            console.warn('signed_name: failed to decode session signature:', e);
            return null;
        }
    }

    async _refreshSessionSignedNameRev(id) {
        try {
            const sessions = await this.api('GET', '/api/v1/terminal/sessions');
            await this._seedSessionSignedNames(sessions || []);
            return (sessions || []).find(session => session.id === id)?.signed_name?.rev ?? null;
        } catch (e) {
            console.warn('renameSession: failed to refresh signed-name rev:', e);
            return null;
        }
    }

    async fetchDevices(connectedOnly) {
        // Returns true ONLY when the full list was fetched successfully — the
        // init hook must not read an empty this.devices (its initial value)
        // as "server has no devices" when the request itself failed.
        try {
            const url = connectedOnly ? '/api/v1/devices?connected=1' : '/api/v1/devices';
            const data = await this.api('GET', url);
            this.devices = data.devices || [];
            return true;
        } catch (e) {
            console.error('fetchDevices:', e);
            return false;
        }
    }

    _renderSidebarStatusBanners({ onlyAuth = false } = {}) {
        let banners = '';
        const cached = [...(this.sessions || []), ...(this.devices || [])].filter(s => s._cachedAt);
        if (cached.length) {
            const time = new Date(cached.reduce((oldest, row) => Math.min(oldest, row._cachedAt), Infinity)).toLocaleString();
            const agg = this._sidebarCachedSyncProgress(cached);
            const compactSummary = agg.info?.mode === 'offline' || agg.info?.mode === 'partial';
            const hideSnapTime = compactSummary || Boolean(agg.info?.hideSnapshotTime);
            banners += `<div class="catalog-notice${compactSummary ? ' is-offline-summary' : ''}" role="status" data-sidebar-sync="1" data-device-id="${this.escAttr(agg.deviceId)}">`
                + '<strong>' + this.escHtml(agg.reason) + '</strong>'
                + `<div class="catalog-snapshot-time"${hideSnapTime ? ' hidden' : ''}>` + this.escHtml(this._sessionT('catalog_snapshot', { time })) + '</div>'
                + this._catalogNoticeProgressHtml(agg.info, agg.deviceId)
                + '</div>';
        } else if (!onlyAuth && this._workspacePrimaryOffline && !this._workspacePrimaryAuthExpired) {
            const agg = this._sidebarCachedSyncProgress([]);
            banners += `<div class="catalog-notice" role="status" data-sidebar-sync="1" data-device-id="">`
                + '<strong>' + this.escHtml(agg.reason) + '</strong>'
                + this._catalogNoticeProgressHtml(agg.info, '')
                + '</div>';
        }
        const expiredAccounts = [];
        if (this._serverUrl && (this._workspacePrimaryAuthExpired
            || (this._workspacePrimaryUnavailable && !this._workspacePrimaryOffline))) {
            let legacyName = '';
            try { legacyName = localStorage.getItem('omt_legacy_profile_name') || ''; } catch (_) {}
            expiredAccounts.push({
                id: 'default',
                name: legacyName || this._serverUrl.replace(/^https?:\/\//i, '').replace(/\/+$/, ''),
            });
        }
        for (const p of (this._workspaceProfiles || [])) {
            if (p && p.needs_sign_in && p.web_base_url) {
                expiredAccounts.push({ id: p.id, name: p.name || p.web_base_url });
            }
        }
        for (const acct of expiredAccounts) {
            banners += `<div class="sidebar-alert-banner is-warn" role="status">`
                + `<span class="sidebar-alert-text">${this.escHtml(this._sessionT('account_session_expired_banner', { name: acct.name }))}</span>`
                + `<button type="button" class="sidebar-alert-btn" data-act="relogin-expired-account" data-arg-profile="${this.escAttr(acct.id)}">${this.escHtml(this._sessionT('profile_needs_sign_in'))}</button>`
                + `</div>`;
        }
        return banners;
    }

    renderSessionList() {
        this._splitRestorePendingPanes?.();
        this._renderSplitChrome?.();
        this.renderPageList?.();
        // Skip rebuilds while a pointer drag is in progress — innerHTML would
        // detach the dragged node, and finishDrop re-inserting that stale node
        // produces a duplicate session row. endDrag() re-renders on drop.
        if (this._sessionDragging) return;
        const list = document.getElementById('sessionList');
        const recent = this._recentSessionSortEnabled();
        document.getElementById('recentSessionsBtn')?.setAttribute('aria-pressed', String(recent));
        list.classList.toggle('session-list-recent', recent);
        const searchText = document.getElementById('sessionSearchInput')?.value || '';
        const clearSearch = document.getElementById('sessionSearchClear');
        if (clearSearch) clearSearch.hidden = !searchText;
        const query = searchText.trim().toLowerCase();
        list.classList.toggle('session-list-searching', !!query);
        if (query !== this._renderedSessionQuery) {
            if (query && list.closest('.sidebar-bottom-drawer')) list.scrollTop = 0;
            this._renderedSessionQuery = query;
        }
        const focused = document.activeElement;
        const rowId = focused && list.contains(focused) && focused.closest('.session-item')?.dataset.sessionId;
        const action = focused?.dataset.act;
        const scrollTop = list.scrollTop;
        const setContents = html => {
            list.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(html);
            list.scrollTop = scrollTop;
            if (rowId) {
                const row = list.querySelector(`.session-item[data-session-id="${CSS.escape(rowId)}"]`);
                const control = action && row?.querySelector(`[data-act="${CSS.escape(action)}"]`);
                this._focusSessionActionOrigin?.(rowId, control);
            }
        };
        const statusBanners = this._renderSidebarStatusBanners();
        const create = document.getElementById('newSessionBtn');
        if (create && this._newSessionOfflineReason) {
            const reason = this._newSessionOfflineReason();
            if (reason) {
                if (!create.disabled) create.dataset.offlineTitle = create.title;
                create.disabled = true;
                create.title = reason;
            } else if (create.dataset.offlineTitle != null) {
                create.disabled = false;
                create.title = create.dataset.offlineTitle;
                delete create.dataset.offlineTitle;
            }
        }
        if (!this.sessions || this.sessions.length === 0) {
            this._customOrder = [];
            setContents(statusBanners + '<div style="padding:12px;color:var(--omt-subtle);font-size:12px;text-align:center">' + this._sessionTHtml('sessions_empty') + '</div>');
            this._syncAttachedOnlyButton();
            this._syncSessionFilterButtons();
            this._syncSessionDeviceFilterButton();
            return;
        }
        const sessionsForRender = this._filteredSessionsForRender();
        if (sessionsForRender.length === 0) {
            const emptyKey = this._sessionDeviceFilterId
                ? 'sessions_device_filter_empty'
                : (this._showAttachedOnlySessions
                    ? 'sessions_attached_empty'
                    : (this._sessionListFilter === 'done' ? 'sessions_done_empty'
                        : this._sessionListFilter === 'pending' ? 'sessions_pending_empty' : 'sessions_empty'));
            setContents(statusBanners + '<div style="padding:12px;color:var(--omt-subtle);font-size:12px;text-align:center">' + this._sessionTHtml(emptyKey) + '</div>');
            this._syncAttachedOnlyButton();
            this._syncSessionFilterButtons();
            this._syncSessionDeviceFilterButton();
            return;
        }

        const { groups, groupNames } = this._groupSessionRows(sessionsForRender);
        let html = recent ? this._recentSessionRows(groupNames.flatMap(group => groups[group]), query)
            .map(session => this._renderSessionItem(session)).join('') : '';
        // Text search (field feedback 2026-09-23), the devices-tab dialect:
        // a hit on the group name surfaces the whole group; a search also
        // force-expands collapsed groups (persisted collapse untouched).
        for (const g of recent ? [] : groupNames) {
            const displayName = g || this._sessionT('default_group');
            const groupMatches = query && displayName.toLowerCase().includes(query);
            const collapsed = !query && this._isGroupCollapsed(displayName);
            const chevron = collapsed ? '\u25b8' : '\u25be';
            const all = groups[g];
            const sessions = query && !groupMatches
                ? all.filter(s => this._sessionSearchableText(s).includes(query))
                : all;
            if (query && sessions.length === 0) continue;
            html += `<div class="group-header" role="button" tabindex="0" aria-expanded="${!collapsed}" data-group="${this.escAttr(g)}"
                title="${this.escAttr(displayName)}"
                data-act="group-header" data-arg-name="${this.escAttr(displayName)}" data-arg-group="${this.escAttr(g)}">
                <span class="group-chevron">${chevron}</span>
                <span class="group-name">${this.escHtml(displayName)}</span>
                <span class="group-count">${sessions.length}</span>
            </div>`;
            if (!collapsed) {
                html += sessions.map(s => this._renderSessionItem(s)).join('');
                html += `<div class="session-drop-tail" data-group="${this.escAttr(g)}"></div>`;
            }
        }
        if (query && !html) {
            setContents(statusBanners + '<div style="padding:12px;color:var(--omt-subtle);font-size:12px;text-align:center">' + this._sessionTHtml('sessions_no_matches') + '</div>');
            // Keep the toolbar buttons honest on the no-matches path too —
            // the early return skipped them (codex #11).
            this._syncAttachedOnlyButton();
            this._syncSessionFilterButtons();
            this._syncSessionDeviceFilterButton();
            return;
        }
        setContents(statusBanners + html);
        this._syncAttachedOnlyButton();
        this._syncSessionFilterButtons();
        this._syncSessionDeviceFilterButton();
        this._setupDragDrop();
        this._setupSessionTipPositioning();
        this._setupSessionKeyboardMenu?.(list);
        if (!this._touchDragInstalled && document.getElementById('sessionList')) {
            this._setupTouchDragDrop();
        }
        // Poll rebuilds under a reading pointer: re-pin the row info popup
        // on the fresh node (the devices.js precedent).
        const pinnedTipId = this._pinnedSessionTooltipId;
        if (pinnedTipId) {
            const item = list.querySelector(`.session-item[data-session-id="${CSS.escape ? CSS.escape(pinnedTipId) : pinnedTipId}"]`);
            if (item) this._pinSessionItemTooltip(item);
            else this._pinnedSessionTooltipId = null;
        }
    }

    _focusSessionActionOrigin(sessionId, anchor) {
        const row = document.getElementById('sessionList')
            ?.querySelector(`.session-item[data-session-id="${CSS.escape(sessionId)}"] .status-badge`);
        const fallback = document.getElementById(this._sessionListFilter === 'pending' ? 'pendingOnlyBtn' : 'sessionSearchInput');
        const target = anchor?.isConnected && anchor.getClientRects().length ? anchor : row || fallback;
        target?.focus({ preventScroll: true });
    }

    _setupSessionKeyboardMenu(list) {
        if (this._sessionKeyboardMenuList === list) return;
        this._sessionKeyboardMenuList = list;
        list.addEventListener('keydown', event => {
            if (event.key === 'Enter' || event.key === ' ') {
                const header = event.target.closest('.group-header');
                if (header && !this._sessionDragging) {
                    event.preventDefault();
                    header.click();
                    return;
                }
                const row = event.target.closest('.session-item');
                if (row && !this._sessionDragging && event.target.matches('.status-badge, .session-item')) {
                    event.preventDefault();
                    row.click();
                    return;
                }
            }
            if (event.key !== 'ContextMenu' && !(event.shiftKey && event.key === 'F10')) return;
            const row = event.target.closest('.session-item');
            if (!row || this._sessionDragging) return;
            event.preventDefault();
            event.stopPropagation();
            const rect = row.getBoundingClientRect();
            this.showContextMenu(row.dataset.sessionId, rect.left, rect.bottom, row);
            this._sessionMenuKeyboardAnchor = event.target;
            const menu = document.getElementById('contextMenu');
            this._sessionMenuEscape = this._registerPopupEscape?.(menu, () => this.hideContextMenu());
            menu.querySelector('[data-act="ctx-toggle-pending"]')?.focus({ preventScroll: true });
        });
    }

    _clearSessionSearch(focus = false) {
        const input = document.getElementById('sessionSearchInput');
        if (!input?.value) return;
        input.value = '';
        this.renderSessionList();
        if (focus) input.focus({ preventScroll: true });
    }

    _groupSessionRows(rows) {
        // Group sessions by group_name. Null-prototype: a user-created group
        // named "constructor"/"__proto__" must not resolve to the inherited
        // property (push would throw and take the whole list down).
        const groups = Object.create(null);
        for (const s of rows) {
            const g = s.group_name || '';
            if (!groups[g]) groups[g] = [];
            groups[g].push(s);
        }

        // Sort group names: use saved order, then alphabetically, empty string ("Default") last
        const savedGroupOrder = this._loadGroupOrder();
        const groupNames = Object.keys(groups).sort((a, b) => {
            const ia = savedGroupOrder.indexOf(a);
            const ib = savedGroupOrder.indexOf(b);
            if (ia !== -1 && ib !== -1) return ia - ib;
            if (ia !== -1) return -1;
            if (ib !== -1) return 1;
            if (a === '' && b === '') return 0;
            if (a === '') return 1;
            if (b === '') return -1;
            return a.localeCompare(b);
        });

        // Apply custom sort order within each group
        const order = this._loadSessionOrder();
        for (const g of groupNames) {
            groups[g].sort((a, b) => {
                const ia = order.indexOf(a.id);
                const ib = order.indexOf(b.id);
                if (ia === -1 && ib === -1) {
                    // Sessions the user never dragged have no saved slot.
                    // Fall back to creation order instead of the raw array
                    // order (omts lists newest first), so a newly created
                    // session appends at the end of its group instead of
                    // jumping to the top and reshuffling the others.
                    const ta = Date.parse(a.created_at || '') || 0;
                    const tb = Date.parse(b.created_at || '') || 0;
                    return (ta && tb) ? ta - tb : 0;
                }
                if (ia === -1) return 1;
                if (ib === -1) return -1;
                return ia - ib;
            });
        }

        return { groups, groupNames };
    }

    _sessionSearchableText(s) {
        return [
            this._sessionDisplayName(s), s.name, s.cmd, s.cwd, s.id,
            s.device_name, s.device_id, s.group_name || '',
        ].map(v => String(v || '').toLowerCase()).join(' ');
    }

    _recentSessionSortEnabled() {
        try {
            const stored = localStorage.getItem('omt_session_sort_recent');
            if (stored !== null) return stored === '1';
        } catch (_) {}
        return this._recentSessionSort === true;
    }

    toggleRecentSessions() {
        this._recentSessionSort = !this._recentSessionSortEnabled();
        try { localStorage.setItem('omt_session_sort_recent', this._recentSessionSort ? '1' : '0'); } catch (_) {}
        this.renderSessionList();
    }

    _loadRecentSessionOrder(key) {
        try {
            const raw = key && localStorage.getItem(key);
            if (raw !== null) {
                const order = JSON.parse(raw);
                return Array.isArray(order) ? order : [];
            }
            // One-time migration from legacy per-account scoped keys in workspace_first
            // shells so adding or re-authenticating accounts never resets local recent order.
            if (key === 'omt_session_recent:workspace') {
                const merged = [];
                const seen = new Set();
                const legacyScope = this._splitLayoutKey?.();
                const legacyKey = legacyScope ? 'omt_session_recent:' + legacyScope : null;
                const legacyKeys = legacyKey ? [legacyKey] : [];
                const store = globalThis.localStorage;
                for (let i = 0; i < store.length; i++) {
                    const k = store.key(i);
                    if (k && k.startsWith('omt_session_recent:') && k !== key && !legacyKeys.includes(k)) {
                        legacyKeys.push(k);
                    }
                }
                for (const legacy of legacyKeys) {
                    try {
                        const arr = JSON.parse(store.getItem(legacy) || '[]');
                        if (!Array.isArray(arr)) continue;
                        for (const id of arr) {
                            if (typeof id === 'string' && id && !seen.has(id)) {
                                seen.add(id);
                                merged.push(id);
                            }
                        }
                    } catch (_) {}
                }
                if (merged.length > 0) {
                    localStorage.setItem(key, JSON.stringify(merged.slice(0, 200)));
                }
                return merged.slice(0, 200);
            }
            return [];
        } catch (_) {
            return [];
        }
    }

    _recentSessionKey() {
        if (this._shellInfo?.workspace_first) return 'omt_session_recent:workspace';
        const scope = this._splitLayoutKey?.();
        return scope ? 'omt_session_recent:' + scope : null;
    }

    _loadSessionFirstSeenOrder() {
        try {
            const arr = JSON.parse(localStorage.getItem('omt_session_first_seen') || '[]');
            return Array.isArray(arr) ? arr : [];
        } catch (_) {
            return [];
        }
    }

    _noteSessionFirstSeen(sessions, { prune = false } = {}) {
        const list = Array.isArray(sessions) ? sessions : [];
        if (list.length === 0 && !prune) return;
        try {
            const existing = this._loadSessionFirstSeenOrder();
            const seen = new Set(existing);
            let changed = false;
            for (const s of list) {
                if (s && typeof s.id === 'string' && s.id && !seen.has(s.id)) {
                    seen.add(s.id);
                    existing.push(s.id);
                    changed = true;
                }
            }
            let nextOrder = existing;
            if ((changed || prune) && nextOrder.length > 600) {
                const liveSource = prune ? list : (this.sessions || []).concat(list);
                const liveIds = new Set(liveSource.map(s => s?.id).filter(Boolean));
                // Evict only disappeared historical IDs first so active sessions never churn order.
                const kept = [];
                let excess = nextOrder.length - 600;
                for (const id of nextOrder) {
                    if (excess > 0 && !liveIds.has(id)) {
                        excess--;
                        continue;
                    }
                    kept.push(id);
                }
                if (kept.length !== nextOrder.length) {
                    nextOrder = kept;
                    changed = true;
                }
            }
            if (changed) {
                localStorage.setItem('omt_session_first_seen', JSON.stringify(nextOrder));
            }
        } catch (_) {}
    }

    _noteRecentSessionUse(id) {
        const key = this._recentSessionKey();
        if (!key || !id) return false;
        const order = this._loadRecentSessionOrder(key);
        if (order[0] === id) return false;
        try {
            localStorage.setItem(key, JSON.stringify([id, ...order.filter(previous => previous !== id)].slice(0, 200)));
            return true;
        } catch (_) {
            return false;
        }
    }

    _recentSessionRows(rows, query) {
        const order = this._loadRecentSessionOrder(this._recentSessionKey());
        const ranks = new Map(order.map((id, index) => [id, index]));
        const seenOrder = this._loadSessionFirstSeenOrder?.() || [];
        const seenRanks = new Map(seenOrder.map((id, index) => [id, index]));
        return rows.filter(session => !query
            || this._sessionSearchableText(session).includes(query)
            || (!session.group_name && this._sessionT('default_group').toLowerCase().includes(query)))
            .sort((a, b) => {
                const ra = ranks.get(a.id);
                const rb = ranks.get(b.id);
                if (ra !== undefined || rb !== undefined) {
                    return (ra ?? order.length) - (rb ?? order.length);
                }
                // Never-opened sessions (including those pulled in after adding a
                // new account) stay strictly ordered by local first-seen order so
                // newly added accounts never cut ahead of existing sessions.
                return (seenRanks.get(a.id) ?? seenOrder.length) - (seenRanks.get(b.id) ?? seenOrder.length);
            });
    }

    _isSessionAttached(sessionId) {
        const entry = this.terminals[sessionId];
        if (entry?.isPage) return !!(this._pageNativeOpen?.has(sessionId) || entry.el?.isConnected);
        return entry && entry.ws && entry.ws.readyState === WebSocket.OPEN;
    }

    // Filter chain: attached-only (independent) × mark filter (done/pending,
    // mutually exclusive single-select — clicking the active one clears it).
    _filteredSessionsForRender() {
        return this._filterSessionRows(this._showAttachedOnlySessions, this._sessionListFilter);
    }

    _filterSessionRows(attachedOnly, filter) {
        let rows = (this.sessions || []).filter(s => s && s.session_kind !== 'page' && !s.is_local_page);
        if (this._sessionMetadataEdits?.size) rows = rows.map(row => this._sessionWithMetadata(row));
        if (this._sessionDeviceFilterId) {
            rows = rows.filter(s => s.device_id === this._sessionDeviceFilterId);
        }
        if (attachedOnly) {
            rows = rows.filter(s => this._isSessionAttached(s.id));
        }
        if (filter === 'done') {
            // Same predicate as the "work completed" badge: a run stopped and
            // nobody has viewed it yet.
            rows = rows.filter(s => this._sessionActivityLabel(s) === 'session_activity_completed');
        } else if (filter === 'pending') {
            rows = rows.filter(s => s.pending === true);
        }
        return rows;
    }

    _sessionDeviceFilterOptions() {
        const byId = new Map();
        const sessionCounts = new Map();
        for (const s of (this.sessions || [])) {
            if (!s?.device_id) continue;
            sessionCounts.set(s.device_id, (sessionCounts.get(s.device_id) || 0) + 1);
        }
        const addDevice = (id, name, connected) => {
            if (!id) return;
            const prev = byId.get(id);
            const cleanName = String(name || '').trim();
            if (prev) {
                if (cleanName && (!prev.name || prev.name === id)) prev.name = cleanName;
                if (connected) prev.connected = true;
                return;
            }
            byId.set(id, {
                id,
                name: cleanName || id,
                connected: !!connected,
                count: sessionCounts.get(id) || 0,
            });
        };
        for (const list of [this.allDevices, this.devices]) {
            if (!Array.isArray(list)) continue;
            for (const d of list) {
                if (!d?.id) continue;
                const display = (typeof this._deviceDisplayNameOf === 'function')
                    ? this._deviceDisplayNameOf(d)
                    : (d.raw_name || d.name || d.id);
                addDevice(d.id, display, d.connected);
            }
        }
        for (const s of (this.sessions || [])) {
            if (!s?.device_id) continue;
            addDevice(s.device_id, this._sessionDeviceName(s) || s.device_id, true);
        }
        return [...byId.values()].sort((a, b) => {
            if (b.count !== a.count) return b.count - a.count;
            if (a.connected !== b.connected) return a.connected ? -1 : 1;
            return a.name.localeCompare(b.name);
        });
    }

    _syncSessionDeviceFilterButton() {
        const btn = document.getElementById('sessionDeviceFilterBtn');
        const labelEl = document.getElementById('sessionDeviceFilterLabel');
        if (!btn || !labelEl) return;
        const selectedId = String(this._sessionDeviceFilterId || '');
        if (!selectedId) {
            btn.classList.remove('active');
            labelEl.hidden = true;
            labelEl.textContent = '';
            const title = this._sessionT('session_filter_by_device');
            btn.setAttribute('title', title);
            btn.setAttribute('aria-label', title);
            return;
        }
        const match = this._sessionDeviceFilterOptions().find(d => d.id === selectedId);
        const name = (match && match.name) || this._sessionDeviceFilterLabel || selectedId;
        this._sessionDeviceFilterLabel = name;
        btn.classList.add('active');
        labelEl.textContent = name;
        labelEl.hidden = false;
        const title = `${this._sessionT('session_filter_by_device')}: ${name}`;
        btn.setAttribute('title', title);
        btn.setAttribute('aria-label', title);
    }

    setSessionDeviceFilter(deviceId) {
        const next = String(deviceId || '').trim();
        this._sessionDeviceFilterId = next;
        if (!next) {
            this._sessionDeviceFilterLabel = '';
        } else {
            const match = this._sessionDeviceFilterOptions().find(d => d.id === next);
            this._sessionDeviceFilterLabel = (match && match.name) || next;
        }
        this.closeSessionDeviceFilterMenu();
        this.renderSessionList();
    }

    toggleSessionDeviceFilterMenu() {
        const menu = document.getElementById('sessionDeviceFilterMenu');
        if (!menu) return;
        if (!menu.hidden) {
            this.closeSessionDeviceFilterMenu();
            return;
        }
        this._renderSessionDeviceFilterMenu();
        menu.hidden = false;
        document.getElementById('sessionDeviceFilterBtn')?.setAttribute('aria-expanded', 'true');
        this._sessionDeviceFilterEscUnreg?.();
        this._sessionDeviceFilterEscUnreg = (typeof this._registerPopupEscape === 'function')
            ? this._registerPopupEscape(menu, () => this.closeSessionDeviceFilterMenu())
            : null;
        if (this._sessionDeviceFilterOutsideHandler) {
            window.removeEventListener('pointerdown', this._sessionDeviceFilterOutsideHandler, true);
        }
        const btn = document.getElementById('sessionDeviceFilterBtn');
        const handler = (ev) => {
            if (menu.contains(ev.target) || (btn && btn.contains(ev.target))) return;
            this.closeSessionDeviceFilterMenu();
        };
        this._sessionDeviceFilterOutsideHandler = handler;
        setTimeout(() => window.addEventListener('pointerdown', handler, true), 0);
    }

    closeSessionDeviceFilterMenu() {
        const menu = document.getElementById('sessionDeviceFilterMenu');
        if (menu) menu.hidden = true;
        document.getElementById('sessionDeviceFilterBtn')?.setAttribute('aria-expanded', 'false');
        this._sessionDeviceFilterEscUnreg?.();
        this._sessionDeviceFilterEscUnreg = null;
        if (this._sessionDeviceFilterOutsideHandler) {
            window.removeEventListener('pointerdown', this._sessionDeviceFilterOutsideHandler, true);
            this._sessionDeviceFilterOutsideHandler = null;
        }
    }

    _renderSessionDeviceFilterMenu() {
        const menu = document.getElementById('sessionDeviceFilterMenu');
        if (!menu) return;
        const selectedId = String(this._sessionDeviceFilterId || '');
        const options = this._sessionDeviceFilterOptions();
        const clearLabel = selectedId
            ? this._sessionT('session_filter_clear_device')
            : this._sessionT('session_filter_all_devices');
        let html = `<button type="button" class="session-device-filter-opt clear-opt${selectedId ? ' active' : ' selected'}" role="option" aria-selected="${selectedId ? 'false' : 'true'}" data-act="select-session-device-filter" data-arg-device-id="">`
            + `<span class="session-device-filter-opt-name">${this.escHtml(clearLabel)}</span>`
            + `${selectedId ? '<span class="session-device-filter-opt-count">×</span>' : '<span class="session-device-filter-opt-count">✓</span>'}`
            + `</button>`;
        if (options.length === 0) {
            html += `<div style="padding:8px 10px;font-size:11.5px;color:var(--omt-subtle);text-align:center">${this._sessionTHtml('devices_empty')}</div>`;
        } else {
            for (const d of options) {
                const isSelected = selectedId === d.id;
                html += `<button type="button" class="session-device-filter-opt${isSelected ? ' selected' : ''}" role="option" aria-selected="${isSelected ? 'true' : 'false'}" data-act="select-session-device-filter" data-arg-device-id="${this.escAttr(d.id)}" title="${this.escAttr(d.name)}">`
                    + `<span class="session-device-filter-dot${d.connected ? ' online' : ''}" aria-hidden="true"></span>`
                    + `<span class="session-device-filter-opt-name">${this.escHtml(d.name)}</span>`
                    + `<span class="session-device-filter-opt-count">${d.count}</span>`
                    + `</button>`;
            }
        }
        menu.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(html);
    }

    toggleAttachedOnlySessions() {
        this._showAttachedOnlySessions = !this._showAttachedOnlySessions;
        this.renderSessionList();
    }

    toggleSessionListFilter(kind) {
        this._sessionListFilter = this._sessionListFilter === kind ? null : kind;
        this.renderSessionList();
    }

    _syncSessionFilterButtons() {
        const map = [
            ['doneOnlyBtn', 'done', 'show_completed_sessions_only', 'show_all_sessions'],
            ['pendingOnlyBtn', 'pending', 'show_pending_sessions_only', 'show_all_sessions'],
        ];
        for (const [id, kind, onKey, offKey] of map) {
            const btn = document.getElementById(id);
            if (!btn) continue;
            const active = this._sessionListFilter === kind;
            btn.classList.toggle('active', active);
            btn.setAttribute('aria-pressed', active ? 'true' : 'false');
            const title = active ? this._sessionT(offKey) : this._sessionT(onKey);
            btn.setAttribute('title', title);
            btn.setAttribute('aria-label', title);
        }
    }

    _syncAttachedOnlyButton() {
        const btn = document.getElementById('attachedOnlyBtn');
        if (!btn) return;
        const active = this._showAttachedOnlySessions === true;
        btn.classList.toggle('active', active);
        btn.setAttribute('aria-pressed', active ? 'true' : 'false');
        const title = active ? this._sessionT('show_all_sessions') : this._sessionT('show_attached_sessions_only');
        btn.setAttribute('title', title);
        btn.setAttribute('aria-label', title);
    }

    _cachedStatusClass(label) {
        const state = {
            acp_state_idle: 'running', session_status_running: 'running',
            acp_state_thinking: 'busy', acp_state_running_tool: 'busy', session_activity_active: 'busy',
            acp_state_starting: 'starting', acp_state_resuming: 'starting', session_status_starting: 'starting',
            acp_state_awaiting_permission: 'starting', session_status_offline: 'offline',
            acp_state_error: 'error', session_status_lost: 'lost', session_activity_completed: 'running',
            acp_state_sleeping: 'sleeping',
        }[label] || 'exited';
        return 'status-cached status-' + state;
    }

    _cachedStateLabel(session) {
        if (session.session_kind === 'acp' && ['idle', 'sleeping', 'error', 'exited'].includes(session.agent_state)) {
            return 'acp_state_' + session.agent_state;
        }
        return this._sessionActivityLabel(session) || (['running', 'starting', 'offline', 'lost', 'exited'].includes(session.status)
            ? 'session_status_' + session.status : '');
    }

    _sessionActivityLabel(session) {
        const done = session.activity_completed_unread === true ? 'session_activity_completed' : '';
        if (session.session_kind === 'page') {
            if (session.page_state === 'awaiting_approval' || session.page_state === 'login_required') {
                return 'acp_state_awaiting_permission';
            }
            if (session.page_state === 'thinking') return 'acp_state_thinking';
            return '';
        }
        if (session.session_kind === 'acp') {
            switch (session.agent_state) {
                case 'awaiting_permission':
                case 'starting':
                case 'resuming':
                case 'thinking':
                case 'running_tool':
                    return 'acp_state_' + session.agent_state;
                case 'idle':
                case 'sleeping':
                case 'error':
                case 'exited':
                    return done;
            }
        }
        if (session.activity_active === false) return done;
        return session.status === 'running' && session.activity_active === true ? 'session_activity_active' : '';
    }

    _sessionStatusBadges(session, p2pLine = '') {
        if (!session) return '';
        const badge = (type, state, label, icon = '') => {
            const title = this._sessionT(label);
            const hint = label.startsWith('acp_state_') ? title : this._sessionT(label + '_tooltip');
            const attrs = p2pLine ? 'tabindex="0"' : `title="${this.escAttr(hint)}"`;
            const tooltip = p2pLine ? `<span class="session-${type}-tooltip" role="tooltip" aria-hidden="true"><span class="session-tip-line">${this.escHtml(hint)}</span>${p2pLine}</span>` : '';
            return `<span class="session-${type}-indicator${state}" role="img" ${attrs} aria-label="${this.escAttr(title)}">${icon}${tooltip}</span>`;
        };
        // A working session takes precedence over an unread completion. The user mark is independent.
        const pending = session.pending === true
            ? badge('pending', '', 'session_pending', '<svg class="session-pending-icon" viewBox="0 0 16 16" aria-hidden="true" focusable="false"><path d="M4.6 2.4 V13.8" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round"/><path d="M4.6 3 L11.6 4.75 L4.6 6.5 Z" fill="currentColor"/></svg>') : '';
        const activity = this._sessionActivityLabel(session);
        if (activity === 'acp_state_awaiting_permission') {
            return pending + badge('activity', ' is-approval', activity,
                `<span class="approval-label">${this.escHtml(this._sessionT('acp_sidebar_approval'))}</span>`);
        }
        if (activity === 'session_activity_completed') {
            return pending + badge('activity', ' is-complete', activity, '<svg class="session-activity-complete-icon" viewBox="0 0 16 16" aria-hidden="true" focusable="false"><path d="M3.25 8.25 6.5 11.5 12.75 4.75" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"/></svg>');
        }
        return activity ? pending + badge('activity', ' is-active', activity) : pending;
    }

    _renderSessionItem(s) {
        const isActive = s.id === this.currentSessionId;
        const isAttached = this._isSessionAttached(s.id);
        const lastStatus = s._cachedAt && this._cachedStateLabel(s);
        const statusClass = s._cachedAt ? this._cachedStatusClass(lastStatus) : s.status === 'running' ? 'status-running' :
                            s.status === 'starting' ? 'status-starting' :
                            s.status === 'offline' ? 'status-offline' :
                            s.status === 'lost' ? 'status-lost' : 'status-exited';
        const attachedClass = isAttached ? ' status-attached' : '';
        const displayName = this._sessionDisplayName(s);
        const id = this.escAttr(s.id);
        const signed = this._sessionSignedNameState(s);
        const unverifiedTitle = signed.reason === 'no_tofu'
            ? this._sessionT('device_name_unverified_no_tofu')
            : signed.reason === 'bad_sig'
            ? this._sessionT('device_name_unverified_bad_sig')
            : signed.reason === 'record_missing'
            ? this._sessionT('device_name_unverified_missing')
            : this._sessionT('device_name_unverified');
        const unverifiedBadge = signed.verified
            ? ''
            : ` <span class="session-name-unverified" role="button" data-act="session-unverified-info" data-arg-id="${id}" data-arg-reason="${this.escAttr(signed.reason || '')}" title="${this.escAttr(unverifiedTitle)}" aria-label="${this.escAttr(unverifiedTitle)}"><svg class="unverified-badge-icon" viewBox="0 0 24 24" aria-hidden="true" focusable="false"><circle cx="12" cy="12" r="10" fill="none" stroke="currentColor" stroke-width="2"/><path d="M9.4 9.1a2.7 2.7 0 1 1 3.8 2.5c-.85.38-1.2.85-1.2 1.7v.25" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"/><circle cx="12" cy="16.9" r="1.35" fill="currentColor"/></svg></span>`;
        // #208 P2P: the status badge (the icon left of the session name)
        // gains an accent ring + hover tooltip while THIS browser's data
        // path for the session rides the direct channel. Per-(viewer,
        // session) — a sidebar row reflects exactly this browser's state.
        // Computed BEFORE the badges: every status tooltip carries the
        // session's P2P state as its second line.
        const p2pLive = this._p2p ? this._p2p.isActive(s.id) : false;
        const p2pLine = `<span class="session-tip-line">${this.escHtml(this._sessionT(p2pLive ? 'session_p2p_tooltip' : 'session_p2p_off_tooltip'))}</span>`;
        const statusKeys = {
            running: 'session_status_running',
            starting: 'session_status_starting',
            offline: 'session_status_offline',
            lost: 'session_status_lost',
            exited: 'session_status_exited',
        };
        const name = this.escHtml(displayName);
        const cachedLabel = lastStatus ? this._sessionT('catalog_last_state', { state: this._sessionT(lastStatus) }) : '';
        const statusText = s._cachedAt ? [this._cachedSessionReason(s.device_id), cachedLabel].filter(Boolean).join(' · ')
            : this._sessionT(statusKeys[s.status] || 'session_status_exited');
        const fmtDate = (v) => {
            if (!v) return '-';
            const ms = Date.parse(v);
            return Number.isFinite(ms) ? new Date(ms).toLocaleString() : '-';
        };
        const tipRow = (label, valueHtml) =>
            `<span class="session-tip-line">${this.escHtml(this._sessionT(label))}: ${valueHtml}</span>`;
        const idRow = `<span class="session-tip-line session-tip-id">${this.escHtml(this._sessionT('session_tip_id'))} <span class="session-tip-id-value">${this.escHtml(s.id)}</span>${this._tipCopyBtnHtml(s.id)}</span>`;
        const agentIdRow = s.acp_session_id
            ? `<span class="session-tip-line session-tip-id">${this.escHtml(this._sessionT('acp_info_session_id'))} <span class="session-tip-id-value">${this.escHtml(s.acp_session_id)}</span>${this._tipCopyBtnHtml(s.acp_session_id)}</span>`
            : '';
        const itemTip = `<span class="session-item-tooltip" role="tooltip" aria-hidden="true">${tipRow('session_info_name', name)}${idRow}${agentIdRow}${tipRow('session_info_status', this.escHtml(statusText))}${tipRow('session_info_p2p', this.escHtml(this._sessionT(p2pLive ? 'session_p2p_state_live' : 'session_p2p_state_off')))}${tipRow('session_info_device', this.escHtml(this._sessionDeviceName(s) || s.device_id || '—'))}${tipRow('session_info_group', this.escHtml(s.group_name || this._sessionT('default_group')))}${tipRow('session_tip_cmd', this.escHtml(s.cmd || '-'))}${tipRow('session_tip_cwd', this.escHtml(s.cwd || '-'))}${tipRow('session_tip_pid', this.escHtml(String(s.pid ?? '-')))}${tipRow('session_tip_created', this.escHtml(fmtDate(s.created_at)))}</span>`;
        const initialSource = displayName || s.cmd || '?';
        const initial = initialSource[0].toUpperCase();
        // The name line carries its own native tooltip: the full session
        // name (rows ellipsize), the command behind a custom name, and the
        // lost-state explanation. Kept off the row and the badges so it
        // cannot fight their fixed tooltips.
        const nameTitleParts = [];
        if (s.cmd && s.cmd !== displayName) nameTitleParts.push(s.cmd);
        if (s.status === 'lost') nameTitleParts.push(this._sessionT('session_lost_hint'));
        const nameTitle = nameTitleParts.length
            ? ` title="${this.escAttr(displayName + ' — ' + nameTitleParts.join(' — '))}"`
            : ` title="${this.escAttr(displayName)}"`;
        const isAcp = s.session_kind === 'acp';
        const isPage = s.session_kind === 'page';
        const acpIconHtml = isAcp
            ? (window.__omtAcpView?.renderAgentLogoHtml?.(s.agent_id, 13) || '✦')
            : '';
        const pageLocalTip = isPage
            ? (this._pageLocalBadgeTooltip?.() || this._sessionT('page_local_badge_tooltip'))
            : '';
        const acpBadge = isAcp
            ? `<span class="session-acp-chip" title="${this.escAttr(s.agent_name || s.agent_id || 'ACP')}">${acpIconHtml}<span class="session-acp-chip-name">${this.escHtml(s.agent_name || s.agent_id || 'ACP')}</span></span>`
            : (isPage
                ? `<span class="session-page-local-chip" title="${this.escAttr(pageLocalTip)}">${this.escHtml(this._sessionT('page_local_label'))}</span><span class="session-page-chip${s.yolo ? ' is-yolo' : ''}" title="${this.escAttr(s.url || 'Page Session')}">${this.escHtml((s.visible === false ? 'BG · ' : '') + (s.yolo ? (s.auto_approved_count > 0 ? `YOLO · ${s.auto_approved_count}` : 'YOLO') : (s.preset && s.preset !== 'custom' ? String(s.preset).toUpperCase() : 'PAGE')))}</span>`
                : '');
        return `<div class="session-item ${isActive ? 'active' : ''}${isAcp ? ' is-acp-session' : ''}${isPage ? ' is-page-session' : ''}" data-session-id="${id}" data-group="${this.escAttr(s.group_name || '')}"
            data-act="session-item" data-arg-id="${id}">
            <span class="status-badge ${statusClass}${attachedClass}${p2pLive ? ' p2p-live' : ''}" data-initial="${this.escAttr(isAcp ? '✦' : (isPage ? '🌐' : initial))}" tabindex="0" role="img" aria-keyshortcuts="Shift+F10" aria-label="${this.escAttr(statusText + ' ' + this._sessionT(p2pLive ? 'session_p2p_tooltip' : 'session_p2p_off_tooltip'))}"></span>
            ${itemTip}
            <div class="session-name"${nameTitle}>${name}${acpBadge}${unverifiedBadge}${!s._cachedAt && s.status === 'lost' ? ' <span class="session-lost-tag">' + this.escHtml(this._sessionT('session_lost_tag')) + '</span>' : ''}</div>
            ${this._sessionDownloadIndicatorHtml ? this._sessionDownloadIndicatorHtml(s.id) : ''}
            ${s._cachedAt ? '' : this._sessionStatusBadges(s, p2pLine)}
            <span class="drag-handle" data-act="drag-handle" title="${this.escAttr(this._sessionT('drag_to_reorder'))}">
                <svg width="14" height="14" viewBox="0 0 24 24" fill="currentColor"><circle cx="9" cy="6" r="1.5"/><circle cx="15" cy="6" r="1.5"/><circle cx="9" cy="12" r="1.5"/><circle cx="15" cy="12" r="1.5"/><circle cx="9" cy="18" r="1.5"/><circle cx="15" cy="18" r="1.5"/></svg>
            </span>
        </div>`;
    }

    _positionSessionTip(anchor, tip, pointer = null) {
        const margin = 8;
        const sidebar = anchor.closest('#sidebar');
        const edge = sidebar.getBoundingClientRect().right;
        const row = tip.classList.contains('session-item-tooltip');
        const rect = anchor.getBoundingClientRect();
        tip.style.maxWidth = Math.min(row ? 280 : 220, window.innerWidth - 2 * margin) + 'px';
        const w = tip.offsetWidth;
        const collapsed = sidebar.classList.contains('collapsed');
        // 折叠栏只够放图标，提示放在栏外紧贴图标；展开侧边栏时在触发位置（指针/徽标）旁展开，方便鼠标移入复制。
        const beside = collapsed && edge + w + 2 * margin <= window.innerWidth;
        const gap = row ? 2 : 6;
        const above = rect.top - margin - gap;
        const below = window.innerHeight - rect.bottom - margin - gap;
        if (row) tip.style.maxHeight = beside ? '' : Math.max(120, Math.max(above, below)) + 'px';
        const h = tip.getBoundingClientRect().height;
        const hasPtr = pointer && Number.isFinite(pointer.x) && Number.isFinite(pointer.y);
        let x;
        if (beside) {
            x = edge + 4;
        } else if (row) {
            const badgeRect = anchor.querySelector?.('.status-badge')?.getBoundingClientRect?.();
            x = hasPtr ? pointer.x + 6 : (badgeRect ? badgeRect.left : rect.left);
        } else {
            x = hasPtr ? pointer.x - w / 2 : rect.right - w;
        }
        let y = beside ? rect.top : rect.bottom + gap;
        if (!beside && h > below && above > below) y = rect.top - h - gap;
        tip.style.left = Math.max(margin, Math.min(x, window.innerWidth - margin - w)) + 'px';
        tip.style.top = Math.max(margin, Math.min(y, window.innerHeight - margin - h)) + 'px';
    }

    _pinSessionItemTooltip(item, pointer = null) {
        item.classList.add('show-item-tooltip');
        this._pinnedSessionTooltipId = item.dataset.sessionId;
        this._pinnedSessionTooltipPointer = pointer && Number.isFinite(pointer.x) && Number.isFinite(pointer.y)
            ? { x: pointer.x, y: pointer.y }
            : null;
        const tip = item.querySelector('.session-item-tooltip');
        tip.setAttribute('aria-hidden', 'false');
        this._positionSessionTip(item, tip, this._pinnedSessionTooltipPointer);
    }

    // Small copy button for tooltip id lines (session id / device id).
    // data-act tip-copy rides the shared delegation; the shell bridge goes
    // first (in-shell WebView may gate navigator.clipboard), see files.js
    // copyFilePath.
    _tipCopyBtnHtml(text) {
        const safe = String(text ?? '');
        return `<button class="tip-copy-btn" type="button" data-act="tip-copy" data-arg-text="${this.escAttr(safe)}" aria-label="${this.escAttr(this._sessionT('copy'))}" title="${this.escAttr(this._sessionT('copy'))}"><svg viewBox="0 0 24 24" width="12" height="12" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><rect x="9" y="9" width="11" height="11" rx="2"/><path d="M5 15V5a2 2 0 0 1 2-2h10"/></svg></button>`;
    }

    _showCopyTooltip(anchorEl, message = null) {
        if (!anchorEl) return;
        const text = message || this.t?.('copied_to_clipboard') || this._sessionT('copied');
        if (this._globalCopyTooltipTimer) {
            clearTimeout(this._globalCopyTooltipTimer);
            this._globalCopyTooltipTimer = null;
        }
        if (this._globalCopyTooltipEl) {
            this._globalCopyTooltipEl.remove();
            this._globalCopyTooltipEl = null;
        }
        const tip = document.createElement('div');
        tip.className = 'omt-copy-tooltip';
        tip.setAttribute('role', 'status');
        tip.setAttribute('aria-live', 'polite');
        tip.textContent = text;
        document.body.appendChild(tip);
        this._globalCopyTooltipEl = tip;
        try {
            const rect = anchorEl.getBoundingClientRect();
            const w = tip.offsetWidth || 120;
            const h = tip.offsetHeight || 26;
            const left = Math.max(8, Math.min(rect.left + rect.width / 2 - w / 2, (window.innerWidth || 360) - w - 8));
            const top = rect.top - h - 6 >= 8 ? rect.top - h - 6 : rect.bottom + 6;
            tip.style.left = `${Math.round(left)}px`;
            tip.style.top = `${Math.round(top)}px`;
        } catch (_) {}
        this._globalCopyTooltipTimer = setTimeout(() => {
            this._globalCopyTooltipTimer = null;
            if (this._globalCopyTooltipEl === tip) {
                tip.remove();
                this._globalCopyTooltipEl = null;
            }
        }, 1600);
    }

    _copyTextRaw(text) {
        const value = String(text ?? '');
        if (!value) return Promise.resolve(false);
        const bridge = (typeof window !== 'undefined' && window.__omtShellBridge && window.__omtShellBridge.writeClipboardText)
            ? window.__omtShellBridge.writeClipboardText(window, this._shellInfo, { text: value })
            : null;
        if (bridge && typeof bridge.then === 'function') {
            return bridge.then(() => true).catch(() => false);
        }
        if (navigator.clipboard && navigator.clipboard.writeText) {
            return navigator.clipboard.writeText(value).then(() => true).catch(() => false);
        }
        return Promise.resolve(false);
    }

    _copyTipTextValue(text, anchorEl = null) {
        const value = String(text ?? '');
        if (!value) return;
        const done = () => {
            if (anchorEl && typeof this._showCopyTooltip === 'function') this._showCopyTooltip(anchorEl);
            else this.showToast?.(this._sessionT('copied'), 1500);
        };
        const fail = () => this.showToast?.(this._sessionT('copy_failed'), 1500);
        const bridge = (typeof window !== 'undefined' && window.__omtShellBridge && window.__omtShellBridge.writeClipboardText)
            ? window.__omtShellBridge.writeClipboardText(window, this._shellInfo, { text: value })
            : null;
        if (bridge && typeof bridge.then === 'function') {
            bridge.then(done).catch(fail);
            return;
        }
        if (navigator.clipboard && navigator.clipboard.writeText) {
            navigator.clipboard.writeText(value).then(done).catch(fail);
        } else {
            fail();
        }
    }

    _setupSessionTipPositioning() {
        const list = document.getElementById('sessionList');
        if (!list || this._sessionTipPosInstalled) return;
        this._sessionTipPosInstalled = true;
        const BADGE_SEL = '.session-activity-indicator, .session-pending-indicator, .status-badge';
        let openTimer, closeTimer, badgeTip;
        // 列表更新会替换整行，延迟关闭时要找到新节点。
        const pinned = () => list.querySelector('.session-item.show-item-tooltip');
        const hide = () => {
            clearTimeout(openTimer);
            clearTimeout(closeTimer);
            badgeTip?.setAttribute('aria-hidden', 'true');
            badgeTip = null;
            if (this._pinnedSessionTooltipId) {
                const item = pinned();
                item?.classList.remove('show-item-tooltip');
                item?.querySelector('.session-item-tooltip').setAttribute('aria-hidden', 'true');
                this._pinnedSessionTooltipId = null;
            }
        };
        const closeSoon = () => {
            clearTimeout(closeTimer);
            closeTimer = setTimeout(() => {
                if (!pinned()?.matches(':hover, :focus-within')) hide();
            }, 220);
        };
        // 刷新会移除指针下的旧节点，旧行可能收不到 mouseout。
        document.addEventListener('mouseover', (e) => {
            if (this._pinnedSessionTooltipId && !e.target.closest('.show-item-tooltip')) closeSoon();
        });
        const enter = (e) => {
            const item = e.target.closest('.session-item');
            if (!item) return;
            const badge = e.target.closest(BADGE_SEL);
            if (item.classList.contains('show-item-tooltip')) {
                clearTimeout(closeTimer);
                if (!badge || badge.classList.contains('status-badge')) return;
            }
            if (!badge || badge.contains(e.relatedTarget)) return;
            hide();
            const ptr = Number.isFinite(e.clientX) && Number.isFinite(e.clientY) && (e.clientX || e.clientY)
                ? { x: e.clientX, y: e.clientY }
                : null;
            if (!badge.classList.contains('status-badge')) {
                badgeTip = badge.querySelector('[role="tooltip"]');
                badgeTip.setAttribute('aria-hidden', 'false');
                this._positionSessionTip(badge, badgeTip, ptr);
            } else if (e.type === 'focusin') {
                this._pinSessionItemTooltip(item, null);
            } else {
                openTimer = setTimeout(() => {
                    if (item.isConnected && badge.matches(':hover')) this._pinSessionItemTooltip(item, ptr);
                }, 150);
            }
        };
        const leave = (e) => {
            const item = e.target.closest('.session-item');
            if (!item) return;
            const badge = e.target.closest(BADGE_SEL);
            const to = e.relatedTarget;
            if (badge?.contains(to)) return;
            if (badge?.classList.contains('status-badge')) clearTimeout(openTimer);
            if (badge && badge.contains(badgeTip)) hide();
            if (!item.classList.contains('show-item-tooltip')) return;
            if (e.type === 'focusout') {
                if (item.contains(to) && to.closest('.status-badge, .session-item-tooltip')) return;
                hide();
            } else if (!item.contains(to)) {
                closeSoon();
            }
        };
        list.addEventListener('mouseover', enter);
        list.addEventListener('focusin', enter);
        list.addEventListener('mouseout', leave);
        list.addEventListener('focusout', leave);
        document.addEventListener('keydown', (e) => {
            if (e.key !== 'Escape' || (!badgeTip?.isConnected && !this._pinnedSessionTooltipId)) return;
            const item = pinned();
            if (item?.contains(document.activeElement)) item.querySelector('.status-badge').focus();
            hide();
            e.stopPropagation();
            e.preventDefault();
        }, true);
        const reanchor = () => {
            const item = this._pinnedSessionTooltipId && pinned();
            const anchor = item || badgeTip?.parentElement;
            if (!anchor?.isConnected || !anchor.matches(':focus-within, :hover')) return hide();
            const rect = anchor.getBoundingClientRect();
            const bounds = list.getBoundingClientRect();
            if (rect.bottom <= bounds.top || rect.top >= bounds.bottom) return hide();
            this._positionSessionTip(
                anchor,
                item ? item.querySelector('.session-item-tooltip') : badgeTip,
                item ? this._pinnedSessionTooltipPointer : null,
            );
        };
        list.addEventListener('scroll', reanchor, { passive: true });
        window.addEventListener('resize', reanchor);
        if (typeof ResizeObserver !== 'undefined') new ResizeObserver(reanchor).observe(list);

        // 提示内允许原生选字、复制，点击不能触发下面的会话。
        const tipHit = (e) => e.target.closest
            && e.target.closest('.session-p2p-tooltip, .session-activity-tooltip, .session-pending-tooltip, .session-item-tooltip');
        const swallowTipEvent = (e) => {
            if (!tipHit(e)) return;
            // The copy button inside a tip is the one tip interaction that
            // MUST act: the swallow keeps it from the row delegation, so it
            // is dispatched right here.
            if (e.type === 'click') {
                const copyBtn = e.target.closest && e.target.closest('.tip-copy-btn');
                if (copyBtn) this._copyTipTextValue(copyBtn.getAttribute('data-arg-text'), copyBtn);
            }
            e.stopPropagation();
        };
        ['click', 'contextmenu', 'mousedown', 'touchstart'].forEach((type) => {
            list.addEventListener(type, swallowTipEvent, { capture: true });
        });
    }

    _isGroupCollapsed(displayName) {
        try { return localStorage.getItem('groupCollapsed_' + displayName) === '1'; } catch { return false; }
    }

    toggleGroup(displayName) {
        const collapsed = this._isGroupCollapsed(displayName);
        try { localStorage.setItem('groupCollapsed_' + displayName, collapsed ? '0' : '1'); } catch {}
        this.renderSessionList();
    }

    _getGroupNames() {
        const names = new Set();
        if (this.sessions) {
            for (const s of this.sessions) {
                names.add(this._sessionWithMetadata(s).group_name || '');
            }
        }
        return [...names];
    }

    _loadGroupOrder() {
        try { return JSON.parse(localStorage.getItem('terminalGroupOrder') || '[]'); } catch { return []; }
    }

    _saveGroupOrder(order) {
        localStorage.setItem('terminalGroupOrder', JSON.stringify(order));
        this._syncUserPref('group_order', order);
    }

    _loadSessionOrder() {
        let arr;
        try { arr = JSON.parse(localStorage.getItem('terminalSessionOrder') || '[]'); } catch { return []; }
        if (!Array.isArray(arr)) return [];
        const seen = new Set();
        return arr.filter((id) => typeof id === 'string' && !seen.has(id) && seen.add(id));
    }

    _saveSessionOrder(undoable = false) {
        const seen = new Set();
        const ids = [...document.querySelectorAll('#sessionList .session-item')]
            .map(el => el.dataset.sessionId)
            .filter((id) => id && !seen.has(id) && seen.add(id));
        // Search/attached/filter views hide rows from the DOM — the visible
        // slice must not overwrite the whole order. Hidden sessions keep
        // their slots by appending (the devices.js deviceOrder dialect);
        // a dragged row lands among the visible ones as rendered.
        const previous = this._loadSessionOrder();
        const full = ids.concat(previous.filter(id => !seen.has(id)));
        const persist = order => {
            localStorage.setItem('terminalSessionOrder', JSON.stringify(order));
            this._syncUserPref('session_order', order);
        };
        persist(full);
        if (!undoable) return;
        return () => {
            if (localStorage.getItem('terminalSessionOrder') !== JSON.stringify(full)) return;
            persist(previous);
            return () => {
                if (localStorage.getItem('terminalSessionOrder') === JSON.stringify(previous)) persist(full);
            };
        };
    }

    // --- User preference sync (omts /api/v1/user/prefs) ---
    // omts broadcast "prefs_changed" (header-only, no sid): a pref PUT
    // landed somewhere — re-seed. One page holds N terminal sockets and each
    // delivers the same user-scoped broadcast, so throttle to one reseed per
    // few seconds (the periodic 60s backstop in app.js covers the rest).
    _onServerPrefsChanged() {
        const now = Date.now();
        if (this._prefsReseedAt && now - this._prefsReseedAt < 5000) {
            // The throttled-away hint may be the one that matters (another
            // client renamed a group a second after our re-seed read the
            // previous doc). Schedule ONE catch-up read when the window
            // closes instead of dropping it until the 60s backstop — by then
            // a local edit could have PUT the stale doc back (codex #3).
            if (!this._prefsReseedTrailing) {
                this._prefsReseedTrailing = setTimeout(() => {
                    this._prefsReseedTrailing = null;
                    this._prefsReseedAt = 0;
                    this._syncPrefsFromServer({ force: true });
                }, 5000 - (now - this._prefsReseedAt));
            }
            return;
        }
        this._prefsReseedAt = now;
        this._syncPrefsFromServer({ force: true });
    }

    // Session and group order used to be localStorage-only, so every device
    // kept its own arrangement. The server copy is authoritative once it
    // exists; localStorage stays as the offline fallback / cold-start cache.
    // Re-entrant by design since the prefs_changed hint (omts broadcasts it
    // after every pref PUT): a long-lived page must re-seed or its next pref
    // write rolls another client's change back with the stale doc.
    async _syncPrefsFromServer(opts = {}) {
        if (this._usesLocalWorkspaceLayout?.()) return;
        if (this._prefsSyncLoaded && !opts.force) return;
        this._prefsSyncLoaded = true;
        // Generation guard (codex #1): a GET that left before a local PUT
        // finished would otherwise seed the PRE-PUT server doc over the
        // freshly written one — the marker was already compare-and-deleted,
        // so nothing else would stop it. Every PUT departure (and every
        // newer GET) bumps the generation; only the newest one applies.
        const seq = (this._prefSyncSeq = (this._prefSyncSeq || 0) + 1);
        try {
            const resp = await this.api('GET', '/api/v1/user/prefs');
            if (seq !== this._prefSyncSeq || this._usesLocalWorkspaceLayout?.()) return;
            const prefs = (resp && resp.prefs) || {};
            const pendingFor = (key) => {
                try {
                    return JSON.parse(globalThis.localStorage?.getItem(`omt_pref_sync_pending_${key}`) || 'null');
                } catch { return null; }
            };
            const seed = (key, storageKey) => {
                // An unsynced local reorder (PUT failed last time) outranks
                // the server copy — seeding it would silently discard the
                // user's newer arrangement.
                if (Array.isArray(pendingFor(key))) return false;
                const raw = prefs[key];
                if (typeof raw !== 'string') return false;
                try {
                    const parsed = JSON.parse(raw);
                    if (!Array.isArray(parsed)) return false;
                    localStorage.setItem(storageKey, JSON.stringify(parsed));
                    return true;
                } catch { return false; }
            };
            // Object-valued prefs (device_ui): same pending-wins rule, JSON
            // object payload. devices.js owns normalization via
            // _normalizeDeviceUi on first read. p2pOff is stripped BEFORE the
            // cache write: the server document must never carry it into
            // localStorage, where the one-time P2P migration (terminal.js
            // getP2pDisabledDevices) would absorb it as if it were the
            // user's locally-synced history (codex audit round-3 #4).
            const seedObject = (key, storageKey) => {
                if (pendingFor(key)) return false;
                const raw = prefs[key];
                if (typeof raw !== 'string') return false;
                try {
                    const parsed = JSON.parse(raw);
                    if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) return false;
                    if (key === 'device_ui' && 'p2pOff' in parsed) delete parsed.p2pOff;
                    localStorage.setItem(storageKey, JSON.stringify(parsed));
                    return true;
                } catch { return false; }
            };
            const sessionSeeded = seed('session_order', 'terminalSessionOrder');
            const groupSeeded = seed('group_order', 'terminalGroupOrder');
            const deviceUiSeeded = seedObject('device_ui', 'terminalDeviceUi');
            const pasteFileSeeded = seed('device_paste_file_off', 'terminalDevicePasteFileOff');
            if (sessionSeeded || groupSeeded) this.renderSessionList();
            if (pasteFileSeeded) {
                // Drop the memoized set so the device settings modal reads
                // the SEEDED list, not the pre-seed snapshot.
                this._pasteFileOff = null;
            }
            if (deviceUiSeeded) {
                // Drop the memoized cache so the rerender below reads the
                // SEEDED document, not the pre-seed snapshot. Display fields
                // only — p2pOff no longer rides in device_ui (it is local,
                // see terminal.js getP2pDisabledDevices), so no P2P reconcile
                // is needed here.
                this._deviceUi = null;
                if (this.allDevices && typeof this.renderDeviceList === 'function') {
                    this.renderDeviceList();
                }
            }
            // SECURITY: server copies of device_paste_image_on and
            // session_defaults (left over from earlier iterations of those
            // features) are deliberately NOT seeded — the paste-image list is
            // a local authorization, and session defaults are executable
            // parameters. Neither may enter the client from the server. See
            // _updatePasteFileOffDevices and _normalizeSessionDefaults.
            // Retry markers left by failed PUTs now that we are online.
            for (const key of ['session_order', 'group_order', 'device_paste_file_off']) {
                const pending = pendingFor(key);
                if (Array.isArray(pending)) this._syncUserPref(key, pending);
            }
            if (pendingFor('device_ui') && typeof this._syncDeviceUiPref === 'function') {
                // keepMarker: this retry must ship the doc IN the marker.
                // A plain call would overwrite it with this tab's memoized
                // (older) device_ui — rolling back a sibling tab's edit that
                // only ever reached the marker (codex #2).
                this._syncDeviceUiPref({ keepMarker: true });
            }
        } catch { /* offline or pre-prefs omts: localStorage order stands */ }
    }

    _usesLocalWorkspaceLayout() {
        return this._shellInfo?.multi_profile || this._shellInfo?.local_direct_devices;
    }

    _syncUserPref(key, value) {
        if (this._usesLocalWorkspaceLayout?.()) return;
        try {
            globalThis.localStorage?.setItem(`omt_pref_sync_pending_${key}`, JSON.stringify(value));
        } catch { /* optional storage */ }
        this._prefSyncTimers = this._prefSyncTimers || {};
        clearTimeout(this._prefSyncTimers[key]);
        this._prefSyncTimers[key] = setTimeout(() => {
            if (this._usesLocalWorkspaceLayout?.()) return;
            let payload = null;
            try {
                const raw = globalThis.localStorage?.getItem(`omt_pref_sync_pending_${key}`);
                payload = raw ? JSON.parse(raw) : null;
            } catch { /* fall through with null */ }
            if (!Array.isArray(payload)) return;
            // The pending marker keeps the LAST reorder while a request is in
            // flight; on failure it stays behind so the next reorder (or the
            // next app start) retries instead of silently diverging.
            const sent = JSON.stringify(payload);
            // PUT departure bumps the seed generation: a re-seed GET that is
            // still in flight must not apply its (now stale) snapshot once
            // this PUT lands (codex #1).
            this._prefSyncSeq = (this._prefSyncSeq || 0) + 1;
            this.api('PUT', `/api/v1/user/prefs/${key}`, { value: sent })
                .then((resp) => {
                    // api() resolves undefined on 401 (it routes to the login
                    // modal instead of throwing): the PUT did NOT persist, so
                    // the marker must survive for the post-login retry.
                    if (resp === undefined) return;
                    // Compare-and-delete: a newer reorder may have replaced
                    // the marker while this PUT was in flight — keep that one.
                    let current = null;
                    try {
                        current = globalThis.localStorage?.getItem(`omt_pref_sync_pending_${key}`);
                    } catch { /* optional storage */ }
                    if (current === sent) {
                        try { globalThis.localStorage?.removeItem(`omt_pref_sync_pending_${key}`); } catch {}
                    }
                })
                .catch(() => {});
        }, 800);
    }

    // ------------------------------------------------------------------
    // Global new-session defaults (cmd / args / cwd), one group per target
    // OS, in localStorage `terminalSessionDefaults`:
    //   { linux: {cmd,args,cwd}, macos: {...}, windows: {...} }
    // SECURITY: deliberately LOCAL-ONLY — never a user_pref. These values
    // are EXECUTED on devices when a new session spawns; if they roamed
    // through the server, a compromised omts could plant a command and have
    // the browser spawn it as "the user's default" (server must not be able
    // to influence what executes on devices — same reasoning as the Class B
    // minimality red line). Layout prefs in user_prefs are safe to roam;
    // executable parameters are not.
    // Empty field = platform fallback (macOS zsh, Linux bash, Windows
    // cmd.exe); per-device overrides live in devices.js, also local-only.
    // ------------------------------------------------------------------
    _normalizeSessionDefaults(raw) {
        const str = (v) => (typeof v === 'string' ? v.trim() : '');
        const group = (g) => (g && typeof g === 'object' && !Array.isArray(g))
            ? { cmd: str(g.cmd), args: str(g.args), cwd: str(g.cwd) }
            : { cmd: '', args: '', cwd: '' };
        return {
            linux: group(raw && raw.linux),
            macos: group(raw && raw.macos),
            windows: group(raw && raw.windows),
        };
    }

    _sessionDefaultsDoc() {
        if (this._sessionDefaults) return this._sessionDefaults;
        let parsed = null;
        try { parsed = JSON.parse(localStorage.getItem('terminalSessionDefaults') || 'null'); } catch { parsed = null; }
        this._sessionDefaults = this._normalizeSessionDefaults(parsed);
        return this._sessionDefaults;
    }

    _saveSessionDefaults(doc) {
        this._sessionDefaults = this._normalizeSessionDefaults(doc);
        try { localStorage.setItem('terminalSessionDefaults', JSON.stringify(this._sessionDefaults)); } catch { /* optional storage */ }
    }

    // New-session defaults resolution, shared by the dialog pre-fill and the
    // quick-create: per-device local override (host-specific) → the global
    // group for the target OS (local-only, see above) → platform fallback
    // (macOS zsh, Linux bash, Windows cmd.exe). An empty field inherits from
    // the next level. omtOsKind returns 'mac' — the storage group is
    // 'macos' — and anything unrecognized rides the 'linux' group (an
    // unknown OS is almost certainly Unix-like, and bash is the common
    // denominator); normalize here so the real helper and the doc can't
    // drift.
    _resolveNewSessionDefaults(client, deviceId) {
        const osKind = this._newSessionOsKind(client || {});
        const groupKey = osKind === 'mac' ? 'macos' : (osKind === 'windows' ? 'windows' : 'linux');
        const fallbackCmds = { macos: 'zsh', windows: 'cmd.exe' };
        const fallbackCmd = fallbackCmds[groupKey] || 'bash';
        const user = typeof this._sessionDefaultsDoc === 'function'
            ? (this._sessionDefaultsDoc()[groupKey] || { cmd: '', args: '', cwd: '' })
            : { cmd: '', args: '', cwd: '' };
        const over = (deviceId && typeof this._deviceSessionOverride === 'function')
            ? this._deviceSessionOverride(deviceId)
            : null;
        const pick = (overVal, userVal) => (overVal || '').trim() || (userVal || '').trim();
        return {
            cmd: pick(over && over.cmd, user.cmd) || fallbackCmd,
            args: pick(over && over.args, user.args),
            cwd: pick(over && over.cwd, user.cwd),
        };
    }

    // Default display name for a new session (#236): the bare shell name when
    // the command is exactly the resolved default shell AND that basename is
    // a well-known shell. The whitelist is the leak boundary — a
    // user-configured default command (device override / per-OS pref) can be
    // anything (`/opt/private/customer-migration`), and its basename must
    // never ride the plaintext create to omts (codex review 2026-09-13).
    _defaultSessionName(cmd, defaults) {
        const WELL_KNOWN_SHELLS = new Set([
            'bash', 'zsh', 'sh', 'dash', 'ksh', 'csh', 'tcsh', 'fish',
            'pwsh', 'powershell', 'cmd',
        ]);
        const resolved = (defaults && defaults.cmd) || '';
        const value = String(cmd || '');
        if (!value || !resolved || value !== resolved || /\s/.test(value)) return '';
        const base = (value.split(/[\\/]/).pop() || '').replace(/\.exe$/i, '');
        return WELL_KNOWN_SHELLS.has(base) ? base : '';
    }

    // _clearSessionDragIndicators / _sessionDropPlacement were removed when
    // _setupDragDrop moved from HTML5 DnD to pointer events — the indicator
    // clear and half-half placement are now inlined in _setupDragDrop.

    _setupDragDrop() {
        // Pointer-event reorder for mouse input. We deliberately do NOT use
        // HTML5 drag-and-drop: its drop event does not fire reliably in desktop
        // webviews — mac WKWebView silently drops it, so the dragged session
        // snaps back with no reorder (issue #84). Pointer events fire
        // consistently across WKWebView and WebView2. Touch input has its own
        // path (_setupTouchDragDrop) because long-press arming differs; this
        // handler ignores non-mouse pointers.
        const list = document.getElementById('sessionList');
        if (!list || this._pointerDragInstalled) return;
        this._pointerDragInstalled = true;

        let dragEl = null;
        let dragSessionId = null;
        let pointerId = null;

        const clearIndicators = () => {
            list.querySelectorAll('.drag-over, .drag-over-before, .drag-over-after')
                .forEach((el) => el.classList.remove('drag-over', 'drag-over-before', 'drag-over-after'));
            list.querySelectorAll('.drag-over-group').forEach((el) => el.classList.remove('drag-over-group'));
        };

        const classifyTarget = (x, y) => {
            const el = document.elementFromPoint(x, y);
            if (!el) return null;
            return el.closest('.session-item') || el.closest('.session-drop-tail') || el.closest('.group-header');
        };

        const endDrag = () => {
            if (!dragEl) return;
            this._sessionDragging = false;
            dragEl.classList.remove('dragging');
            dragEl.style.transform = '';
            clearIndicators();
            dragEl = null;
            dragSessionId = null;
            pointerId = null;
            // Apply any updates that were skipped during the drag and reflect
            // the persisted order after the drop.
            this.renderSessionList();
        };

        list.addEventListener('pointerdown', (e) => {
            if (e.pointerType && e.pointerType !== 'mouse') return; // touch → _setupTouchDragDrop
            const handle = e.target.closest('.drag-handle');
            if (!handle) return;
            const item = handle.closest('.session-item');
            if (!item) return;
            dragEl = item;
            dragSessionId = item.dataset.sessionId;
            pointerId = e.pointerId;
            this._sessionDragging = true;
            item.classList.add('dragging');
            try { list.setPointerCapture(pointerId); } catch (_) {}
            e.preventDefault();
        });

        list.addEventListener('pointermove', (e) => {
            if (!dragEl || e.pointerId !== pointerId) return;
            const target = classifyTarget(e.clientX, e.clientY);
            clearIndicators();
            if (!target || target === dragEl) return;
            if (target.classList.contains('group-header')) {
                target.classList.add('drag-over-group');
            } else if (target.classList.contains('session-drop-tail')) {
                target.classList.add('drag-over');
            } else {
                const rect = target.getBoundingClientRect();
                const after = e.clientY >= rect.top + rect.height / 2;
                target.classList.add(after ? 'drag-over-after' : 'drag-over-before');
            }
            e.preventDefault();
        });

        const finishDrop = (e) => {
            if (!dragSessionId || e.pointerId !== pointerId) return;
            // Re-resolve the dragged item from its stable session id rather than
            // the captured dragEl node, which may have been detached if the list
            // was rebuilt between pointerdown and pointerup.
            const dragItem = Array.from(list.querySelectorAll('.session-item'))
                .find((el) => el.dataset.sessionId === dragSessionId) || null;
            const target = classifyTarget(e.clientX, e.clientY);
            if (dragItem && target && target !== dragItem) {
                if (target.classList.contains('session-item')) {
                    const rect = target.getBoundingClientRect();
                    const after = e.clientY >= rect.top + rect.height / 2;
                    if (after) target.after(dragItem); else target.before(dragItem);
                    const tg = target.dataset.group, sg = dragItem.dataset.group;
                    const movingGroup = tg !== undefined && sg !== undefined && tg !== sg;
                    const restoreOrder = this._saveSessionOrder(movingGroup);
                    if (movingGroup) this._moveSessionToGroup(dragSessionId, tg, false, null, restoreOrder);
                } else if (target.classList.contains('group-header')) {
                    this._moveSessionToGroup(dragSessionId, target.dataset.group);
                } else if (target.classList.contains('session-drop-tail')) {
                    target.before(dragItem);
                    const tg = target.dataset.group, sg = dragItem.dataset.group;
                    const movingGroup = tg !== undefined && sg !== undefined && tg !== sg;
                    const restoreOrder = this._saveSessionOrder(movingGroup);
                    if (movingGroup) this._moveSessionToGroup(dragSessionId, tg, false, null, restoreOrder);
                }
            }
            try { list.releasePointerCapture(pointerId); } catch (_) {}
            endDrag();
        };
        list.addEventListener('pointerup', finishDrop);
        list.addEventListener('pointercancel', (e) => {
            if (dragEl && e.pointerId === pointerId) endDrag();
        });
    }

    // Touch-native drag for session reordering. HTML5 drag-and-drop does
    // not fire on touch — setting draggable=true on .drag-handle is a
    // no-op for fingers. This path simulates the same drop behavior
    // (reuses _moveSessionToGroup / _saveSessionOrder) via touch events.
    // Spec §3 / item 4.
    _setupTouchDragDrop() {
        const list = document.getElementById('sessionList');
        if (!list) return;
        this._touchDragInstalled = true;

        let armedTimer = null;
        let dragEl = null;
        let dragSessionId = null;
        let dragStartY = 0;        // finger Y at the moment drag mode was armed
        let dragStartScrollTop = 0; // list.scrollTop at drag-arm so we can compensate for auto-scroll
        let startY = 0;            // finger Y at touchstart (for armedTimer cancel threshold)
        let autoScrollTimer = null;

        const clearHoverClasses = () => {
            list.querySelectorAll('.drag-over, .drag-over-before, .drag-over-after')
                .forEach(el => el.classList.remove('drag-over', 'drag-over-before', 'drag-over-after'));
            list.querySelectorAll('.drag-over-group').forEach(el => el.classList.remove('drag-over-group'));
        };

        const classifyTarget = (x, y) => {
            // The translated drag row stays under the finger and is therefore
            // the first hit-test result. Walk the full paint stack so the drop
            // resolves to the session/group underneath the visual drag proxy.
            for (const el of document.elementsFromPoint(x, y)) {
                const target = el.closest('.session-item') || el.closest('.session-drop-tail') || el.closest('.group-header');
                if (target && target !== dragEl) return target;
            }
            return null;
        };

        // Insert before/after the hovered item depending on which half of it
        // the finger is in — same half-split placement as the pointer (mouse)
        // path, so the on-screen gap indicator matches where the drop lands.
        const placementAt = (target, y) => {
            const rect = target.getBoundingClientRect();
            return y >= rect.top + rect.height / 2 ? 'after' : 'before';
        };

        const applyHover = (target, y) => {
            clearHoverClasses();
            if (!target || target === dragEl) return;
            if (target.classList.contains('group-header')) {
                target.classList.add('drag-over-group');
            } else if (target.classList.contains('session-item')) {
                target.classList.add(placementAt(target, y) === 'after' ? 'drag-over-after' : 'drag-over-before');
            } else {
                target.classList.add('drag-over');
            }
        };

        const maybeAutoScroll = (y) => {
            clearInterval(autoScrollTimer);
            const rect = list.getBoundingClientRect();
            const margin = 40;
            let dy = 0;
            if (y < rect.top + margin) dy = -8;
            else if (y > rect.bottom - margin) dy = 8;
            if (dy !== 0) {
                autoScrollTimer = setInterval(() => { list.scrollTop += dy; }, 16);
            }
        };

        const endDrag = () => {
            clearInterval(autoScrollTimer); autoScrollTimer = null;
            if (!dragEl) return;
            this._sessionDragging = false;
            dragEl.classList.remove('dragging');
            dragEl.style.transform = '';
            clearHoverClasses();
            const finishedId = dragSessionId;
            dragEl = null;
            dragSessionId = null;
            // Re-render to apply updates skipped during the drag and reflect
            // the persisted order after the drop.
            if (finishedId) this.renderSessionList();
        };

        // Capture-phase listeners: the .drag-handle's delegated data-act
        // guard (document bubble phase) keeps the session-item's
        // _startLongPress from firing when the user grabs the handle, but
        // this own-row drag machinery must fire even when a bubbling
        // stopPropagation lands later — so we register in the capture
        // phase, which fires outer→inner and is unaffected.
        list.addEventListener('touchstart', (e) => {
            if (e.touches.length !== 1) return;
            const handle = e.target.closest('.drag-handle');
            if (!handle) return;
            const item = handle.closest('.session-item');
            if (!item) return;
            const touch = e.touches[0];
            startY = touch.clientY;
            armedTimer = setTimeout(() => {
                armedTimer = null;
                dragEl = item;
                dragSessionId = item.dataset.sessionId;
                this._sessionDragging = true; // block renderSessionList rebuild mid-drag
                dragEl.classList.add('dragging');
                dragStartY = touch.clientY;
                dragStartScrollTop = list.scrollTop;
                try { navigator.vibrate?.(15); } catch {}
            }, 250);
        }, { capture: true, passive: true });

        list.addEventListener('touchmove', (e) => {
            if (armedTimer && Math.abs(e.touches[0].clientY - startY) > 8) {
                clearTimeout(armedTimer);
                armedTimer = null;
                return;
            }
            if (!dragEl) return;
            const touch = e.touches[0];
            // Translate the row by the finger's viewport-Y delta plus any
            // auto-scroll the list has done since drag started, so the row
            // tracks the finger even while #sessionList scrolls underneath.
            const dy = (touch.clientY - dragStartY) + (list.scrollTop - dragStartScrollTop);
            dragEl.style.transform = `translateY(${dy}px)`;
            const target = classifyTarget(touch.clientX, touch.clientY);
            applyHover(target, touch.clientY);
            maybeAutoScroll(touch.clientY);
            e.preventDefault();
        }, { capture: true, passive: false });

        list.addEventListener('touchend', (e) => {
            if (armedTimer) { clearTimeout(armedTimer); armedTimer = null; }
            if (!dragSessionId) { endDrag(); return; }
            // Re-resolve the dragged item from its stable session id; the list
            // is not rebuilt while _sessionDragging is set, but this guards the
            // pointerdown→pointerup window regardless (parity with pointer path).
            const dragItem = Array.from(list.querySelectorAll('.session-item'))
                .find((el) => el.dataset.sessionId === dragSessionId) || null;
            const touch = e.changedTouches[0];
            const target = classifyTarget(touch.clientX, touch.clientY);
            if (dragItem && target && target !== dragItem) {
                if (target.classList.contains('session-item')) {
                    // Half-split placement (finger vs target midpoint), not an
                    // index-direction heuristic: dragging down onto the top
                    // half of the item below the gap must insert BEFORE it,
                    // otherwise "drop between 4 and 5" lands after 5.
                    if (placementAt(target, touch.clientY) === 'after') target.after(dragItem);
                    else target.before(dragItem);
                    const targetGroup = target.dataset.group;
                    const sourceGroup = dragItem.dataset.group;
                    const movingGroup = targetGroup !== undefined && sourceGroup !== undefined && targetGroup !== sourceGroup;
                    const restoreOrder = this._saveSessionOrder(movingGroup);
                    if (movingGroup) this._moveSessionToGroup(dragSessionId, targetGroup, false, null, restoreOrder);
                } else if (target.classList.contains('group-header')) {
                    this._moveSessionToGroup(dragSessionId, target.dataset.group);
                } else if (target.classList.contains('session-drop-tail')) {
                    target.before(dragItem);
                    const targetGroup = target.dataset.group;
                    const sourceGroup = dragItem.dataset.group;
                    const movingGroup = targetGroup !== undefined && sourceGroup !== undefined && targetGroup !== sourceGroup;
                    const restoreOrder = this._saveSessionOrder(movingGroup);
                    if (movingGroup) this._moveSessionToGroup(dragSessionId, targetGroup, false, null, restoreOrder);
                }
            }
            endDrag();
        }, { capture: true, passive: true });

        list.addEventListener('touchcancel', () => {
            if (armedTimer) { clearTimeout(armedTimer); armedTimer = null; }
            endDrag();
        }, { capture: true, passive: true });
    }

    getDeviceName(deviceId) {
        const d = this.devices.find(d => d.id === deviceId);
        return d ? d.name : (deviceId ? deviceId.substring(0, 8) : '-');
    }

    // --- Context menu ---
    _positionToolbarSessionMenu(menu = document.getElementById('contextMenu')) {
        const anchor = this._menuAnchorEl;
        if (!this.isNarrowViewport?.() || this.contextSessionId !== this.currentSessionId
            || !anchor?.matches('.session-label-trigger') || !anchor.getClientRects().length
            || menu?.style.display !== 'block' || menu.classList.contains('ctx-menu-closing')) return false;
        menu.style.overflowY = 'auto';
        window.__omtDropdowns.placeMenu(menu, anchor);
        return true;
    }

    showContextMenu(sessionId, x, y, anchorEl) {
        if (this._isPageSession?.(sessionId) && typeof this.showPageContextMenu === 'function') {
            return this.showPageContextMenu(sessionId, x, y, anchorEl);
        }
        // A touch drag arms at 250ms, but Android fires contextmenu at ~500ms
        // and its touch slop (~20px) is wider than our arm-cancel threshold
        // (8px). A finger that drifts a few px mid-press translates the row, so
        // the contextmenu hit-test lands on the row body instead of the
        // drag-handle — bypassing the handle's oncontextmenu guard (#124) and
        // popping the menu on top of the drag. Never open it while a drag is
        // armed.
        if (this._sessionDragging) return;
        this._cancelLongPress();
        this._hideNormalSessionName?.();
        this._hideSessionColorMenu();
        this._sessionMenuEscape?.();
        this._sessionMenuEscape = null;
        this._sessionMenuKeyboardAnchor = null;
        this._splitView?.cancelPaneDrag?.();
        this.contextSessionId = sessionId;
        const source = anchorEl
            || document.querySelector(`.session-item[data-arg-id="${CSS.escape ? CSS.escape(sessionId) : sessionId}"]`);
        const split = this._splitView;
        this._splitSessionMenuCell = split?.sessionSlot && !split.sessionsWindow.hidden
            && split.sessionsWindow.contains(source)
            ? { view: split, sessionId, slot: { ...split.sessionSlot } } : null;
        // The menu's row keeps the hover/active background while the menu is
        // open — touch has no hover and a desktop right-click never applied
        // one, yet the user must see WHICH row the menu operates on.
        this._setMenuAnchor(source);
        const menu = document.getElementById('contextMenu');
        // Build menu dynamically based on session state
        const entry = this.terminals[sessionId];
        const isAttached = entry && entry.ws && entry.ws.readyState === WebSocket.OPEN;
        const listed = this.sessions.find(s => s.id === sessionId);
        const session = this._sessionWithMetadata?.(listed) || listed;
        let html = '';
        html += `<div class="ctx-item" data-act="ctx-rename-session">${this._sessionTHtml('session_context_rename')}</div>`;
        if (session) {
            const pendingLabel = session.pending === true
                ? this._sessionTHtml('session_context_unmark_pending')
                : this._sessionTHtml('session_context_mark_pending');
            html += `<button type="button" class="ctx-item" data-act="ctx-toggle-pending">${pendingLabel}</button>`;
            // Quick-create: split into Terminal vs Agent (ACP submenu)
            const devAttr = this.escAttr ? this.escAttr(session.device_id) : String(session.device_id || '');
            html += `<div class="ctx-item" data-act="ctx-new-session-same-device">${this._sessionTHtml('session_context_new_terminal_on_device')}</div>`;
            html += `<button type="button" class="ctx-item ctx-submenu-trigger" data-act="ctx-new-agent-submenu" data-arg-device="${devAttr}" aria-haspopup="menu" aria-expanded="false">${this._sessionTHtml('session_context_new_agent_on_device')}<span aria-hidden="true">›</span></button>`;
            if (session.session_kind === 'acp') {
                const sidAttr = this.escAttr ? this.escAttr(session.id) : String(session.id || '');
                html += `<button type="button" class="ctx-item ctx-submenu-trigger" data-act="ctx-handoff-agent" data-arg-device="${devAttr}" data-arg-session="${sidAttr}" aria-haspopup="menu" aria-expanded="false">${this._sessionTHtml('session_context_handoff_agent')}<span aria-hidden="true">›</span></button>`;
            }
        }
        if (this.canOpenTerminalWindow?.() || this._splitView) {
            html += `<div class="ctx-item" data-act="ctx-open-in-normal-view">${this._sessionTHtml('session_context_open_in_normal_view')}</div>`;
        }
        if (this._canEnterSplitView?.()) {
            html += `<div class="ctx-item" data-act="ctx-open-in-split-view">${this._sessionTHtml('session_context_open_in_split_view')}</div>`;
        }
        if (session && this._agentCanAskFromSession?.()) {
            html += `<div class="ctx-item" data-act="ctx-ask-osan">${this._sessionTHtml('session_context_ask_osan')}</div>`;
        }
        if (session && this._agentEnabled?.()) {
            html += `<div class="ctx-item" data-act="ctx-session-grant-osan">${this._sessionTHtml('osan_grant_menu_entry')}</div>`;
        }
        html += `<button type="button" class="ctx-item ctx-submenu-trigger" data-act="ctx-move-to-group" aria-haspopup="menu" aria-expanded="false">${this._sessionTHtml('session_context_move_to_group')}<span aria-hidden="true">›</span></button>`;
        if (session) {
            html += `<button type="button" class="ctx-item ctx-submenu-trigger" data-act="ctx-session-colors"
                aria-haspopup="menu" aria-expanded="false">${this._sessionTHtml('settings_colors_tab')}<span aria-hidden="true">›</span></button>`;
        }
        if (session && session.session_kind === 'acp' && !['exited', 'lost', 'error'].includes(session.status)) {
            const pinned = Boolean(session.keep_alive);
            const iconKey = pinned ? 'ctx-toggle-acp-keep-alive-pin' : 'ctx-toggle-acp-keep-alive-unpin';
            const labelKey = pinned ? 'acp_keep_alive_menu_label' : 'acp_keep_alive_unpin_menu_label';
            const titleKey = pinned ? 'acp_keep_alive_on_hint' : 'acp_keep_alive_off_hint';
            html += `<button type="button" class="ctx-item" data-act="ctx-toggle-acp-keep-alive" data-icon-key="${iconKey}" title="${this.escAttr(this._sessionT(titleKey))}" role="menuitemcheckbox" aria-checked="${pinned}">${this._sessionTHtml(labelKey)}${pinned ? '<span class="ctx-item-check" aria-hidden="true">✓</span>' : ''}</button>`;
        }
        if (isAttached) {
            html += `<div class="ctx-item" data-act="ctx-detach">${this._sessionTHtml('session_context_detach')}</div>`;
        }
        // #237: the read-only info card. Touch has no hover, so the context
        // menu is the mobile entry point for the same session details the
        // status badge shows on desktop.
        if (session?.device_id) {
            html += `<button type="button" class="ctx-item" data-act="ctx-locate-device" data-arg-device="${this.escAttr(session.device_id)}">${this._sessionTHtml('session_locate_device')}</button>`;
        }
        html += `<div class="ctx-item" data-act="ctx-session-info">${this._sessionTHtml('session_context_info')}</div>`;
        // One end-of-life action per row (2026-10-16 rework): live rows get
        // CLOSE — which IS delete semantics (end + remove the row + purge
        // the device-side last-page cache), matching the pre-split mental
        // model where closing a session makes it gone. Rows that died on
        // their own (exit / disconnect / crash) stay listed with their
        // loadable last page; those get DELETE as the cleanup action.
        if (session && !['exited', 'lost', 'error'].includes(session.status)) {
            html += `<div class="ctx-item danger" data-act="ctx-close-session">${this._sessionTHtml('session_context_close')}</div>`;
        } else {
            html += `<div class="ctx-item danger" data-act="ctx-delete-session">${this._sessionTHtml('session_context_delete')}</div>`;
        }
        // Reopening cancels a pending fade-out so a menu shown mid-fade stays.
        clearTimeout(this._ctxMenuFadeTimer);
        this._ctxMenuFadeTimer = null;
        menu.classList.remove('ctx-menu-closing');
        menu.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(html);
        if (typeof this._hydrateContextMenuIcons === 'function') {
            this._hydrateContextMenuIcons(menu, ['sessionContextIcons', 'commonContextIcons']);
        } else {
            const icons = document.getElementById('sessionContextIcons')?.content;
            for (const item of menu.children) {
                const iconKey = item.dataset.iconKey || item.dataset.act;
                const icon = icons?.querySelector(`[data-icon="${iconKey}"]`);
                if (icon) item.prepend(icon.cloneNode(true));
            }
        }
        this._showSnapshotMenuState?.(menu, session?.device_id);
        this._bindContextMenuHoverSubmenus(menu, 'session');
        menu.style.display = 'block';
        menu.style.maxHeight = '';
        menu.style.overflowY = '';
        if (!this._positionToolbarSessionMenu(menu)) {
            menu.style.left = x + 'px';
            menu.style.top = y + 'px';
            const rect = menu.getBoundingClientRect();
            if (rect.right > window.innerWidth) {
                menu.style.left = (window.innerWidth - rect.width - 8) + 'px';
            }
            if (rect.bottom > window.innerHeight) {
                menu.style.top = (window.innerHeight - rect.height - 8) + 'px';
            }
        }
        // Click-away listener
        setTimeout(() => {
            const moveMenu = document.getElementById('moveGroupMenu');
            const groupMenu = document.getElementById('groupContextMenu');
            const handler = (e) => {
                const t = e.target;
                const inside = (menu && menu.contains(t))
                            || (moveMenu && moveMenu.contains(t))
                            || (groupMenu && groupMenu.contains(t))
                            || document.getElementById('sessionColorMenu')?.contains(t)
                            || document.getElementById('ctxAgentSubmenu')?.contains(t);
                if (!inside) {
                    this.hideContextMenu();
                    window.removeEventListener('pointerdown', handler, true);
                }
            };
            // window-capture pointerdown (not document 'click'): three
            // swallowers make a click-away on document 'click' miss presses
            // in the term area (2026-11-11). (1) The terminal's release
            // guard (terminal.js) eats synthesized taps at document-capture
            // with stopImmediatePropagation. (2) terminal.js also has an
            // EARLIER window-capture mousedown interceptor (cmd/ctrl+click
            // links) that would outrank us on the same event type.
            // (3) A touch long-press that opens this menu ends with the
            // WebView's synthesized mousedown→click compat sequence — the
            // document 'click' guard in app.js eats the click, and that
            // release sequence never re-fires pointerdown (the real one
            // fired at touch start, before the menu existed), so pointerdown
            // neither self-closes the fresh menu nor gets swallowed. window
            // runs before document in the capture path. Same shape in
            // showGroupContextMenu / showDeviceContextMenu / sidebar.js.
            window.addEventListener('pointerdown', handler, true);
            this._ctxClickAwayHandler = handler;
        }, 0);
    }

    _renderNavSessionActions(container, sessionId, { includeColors = false } = {}) {
        if (!container || !sessionId) return 0;
        const entry = this.terminals?.[sessionId];
        const isAttached = Boolean(entry && entry.ws && entry.ws.readyState === WebSocket.OPEN);
        const listed = (this.sessions || []).find(s => s.id === sessionId);
        const session = this._sessionWithMetadata?.(listed) || listed;
        let html = '';
        html += `<button type="button" class="nav-dropdown-item ctx-item" data-act="ctx-rename-session">${this._sessionTHtml('session_context_rename')}</button>`;
        if (session) {
            const pendingLabel = session.pending === true
                ? this._sessionTHtml('session_context_unmark_pending')
                : this._sessionTHtml('session_context_mark_pending');
            html += `<button type="button" class="nav-dropdown-item ctx-item" data-act="ctx-toggle-pending">${pendingLabel}</button>`;
            const devAttr = this.escAttr ? this.escAttr(session.device_id) : String(session.device_id || '');
            html += `<button type="button" class="nav-dropdown-item ctx-item" data-act="ctx-new-session-same-device">${this._sessionTHtml('session_context_new_terminal_on_device')}</button>`;
            html += `<button type="button" class="nav-dropdown-item ctx-item ctx-submenu-trigger" data-act="ctx-new-agent-submenu" data-arg-device="${devAttr}" aria-haspopup="menu" aria-expanded="false">${this._sessionTHtml('session_context_new_agent_on_device')}<span aria-hidden="true">›</span></button>`;
            if (session.session_kind === 'acp') {
                const sidAttr = this.escAttr ? this.escAttr(session.id) : String(session.id || '');
                html += `<button type="button" class="nav-dropdown-item ctx-item ctx-submenu-trigger" data-act="ctx-handoff-agent" data-arg-device="${devAttr}" data-arg-session="${sidAttr}" aria-haspopup="menu" aria-expanded="false">${this._sessionTHtml('session_context_handoff_agent')}<span aria-hidden="true">›</span></button>`;
            }
        }
        if (this.canOpenTerminalWindow?.() || this._splitView) {
            html += `<button type="button" class="nav-dropdown-item ctx-item" data-act="ctx-open-in-normal-view">${this._sessionTHtml('session_context_open_in_normal_view')}</button>`;
        }
        if (this._canEnterSplitView?.()) {
            html += `<button type="button" class="nav-dropdown-item ctx-item" data-act="ctx-open-in-split-view">${this._sessionTHtml('session_context_open_in_split_view')}</button>`;
        }
        if (session && this._agentCanAskFromSession?.()) {
            html += `<button type="button" class="nav-dropdown-item ctx-item" data-act="ctx-ask-osan">${this._sessionTHtml('session_context_ask_osan')}</button>`;
        }
        if (session && this._agentEnabled?.()) {
            html += `<button type="button" class="nav-dropdown-item ctx-item" data-act="ctx-session-grant-osan">${this._sessionTHtml('osan_grant_menu_entry')}</button>`;
        }
        html += `<button type="button" class="nav-dropdown-item ctx-item ctx-submenu-trigger" data-act="ctx-move-to-group" aria-haspopup="menu" aria-expanded="false">${this._sessionTHtml('session_context_move_to_group')}<span aria-hidden="true">›</span></button>`;
        if (includeColors && session) {
            html += `<button type="button" class="nav-dropdown-item ctx-item ctx-submenu-trigger" data-act="ctx-session-colors" aria-haspopup="menu" aria-expanded="false">${this._sessionTHtml('settings_colors_tab')}<span aria-hidden="true">›</span></button>`;
        }
        if (session && session.session_kind === 'acp' && !['exited', 'lost', 'error'].includes(session.status)) {
            const pinned = Boolean(session.keep_alive);
            const iconKey = pinned ? 'ctx-toggle-acp-keep-alive-pin' : 'ctx-toggle-acp-keep-alive-unpin';
            const labelKey = pinned ? 'acp_keep_alive_menu_label' : 'acp_keep_alive_unpin_menu_label';
            const titleKey = pinned ? 'acp_keep_alive_on_hint' : 'acp_keep_alive_off_hint';
            html += `<button type="button" class="nav-dropdown-item ctx-item" data-act="ctx-toggle-acp-keep-alive" data-icon-key="${iconKey}" title="${this.escAttr(this._sessionT(titleKey))}" role="menuitemcheckbox" aria-checked="${pinned}">${this._sessionTHtml(labelKey)}${pinned ? '<span class="ctx-item-check" aria-hidden="true">✓</span>' : ''}</button>`;
        }
        if (isAttached) {
            html += `<button type="button" class="nav-dropdown-item ctx-item" data-act="ctx-detach">${this._sessionTHtml('session_context_detach')}</button>`;
        }
        if (session?.device_id) {
            html += `<button type="button" class="nav-dropdown-item ctx-item" data-act="ctx-locate-device" data-arg-device="${this.escAttr(session.device_id)}">${this._sessionTHtml('session_locate_device')}</button>`;
        }
        html += `<button type="button" class="nav-dropdown-item ctx-item" data-act="ctx-session-info">${this._sessionTHtml('session_context_info')}</button>`;
        if (session && !['exited', 'lost', 'error'].includes(session.status)) {
            html += `<button type="button" class="nav-dropdown-item ctx-item danger" data-act="ctx-close-session">${this._sessionTHtml('session_context_close')}</button>`;
        } else {
            html += `<button type="button" class="nav-dropdown-item ctx-item danger" data-act="ctx-delete-session">${this._sessionTHtml('session_context_delete')}</button>`;
        }
        container.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(html);
        if (typeof this._hydrateContextMenuIcons === 'function') {
            this._hydrateContextMenuIcons(container, ['sessionContextIcons', 'commonContextIcons']);
        } else {
            const icons = document.getElementById('sessionContextIcons')?.content;
            for (const item of container.children) {
                const iconKey = item.dataset.iconKey || item.dataset.act;
                const icon = icons?.querySelector(`[data-icon="${iconKey}"]`);
                if (icon) item.prepend(icon.cloneNode(true));
            }
        }
        this._showSnapshotMenuState?.(container, session?.device_id);
        this._bindContextMenuHoverSubmenus?.(container, 'session');
        return container.children.length;
    }

    hideContextMenu() {
        const anchor = this._sessionMenuKeyboardAnchor;
        const menuFocused = document.activeElement?.closest('#contextMenu, #moveGroupMenu');
        this._sessionMenuEscape?.();
        this._sessionMenuEscape = null;
        this._sessionMenuKeyboardAnchor = null;
        if (anchor && menuFocused) this._focusSessionActionOrigin(this.contextSessionId, anchor);
        this._clearMenuAnchor();
        this._hideSessionColorMenu();
        this._hideCtxAgentSubmenu?.();
        const menu = document.getElementById('contextMenu');
        // Quick fade-out instead of an abrupt display:none; the menu leaves
        // the layout once the transition ends. A repeat call while the fade
        // is running is a no-op (the pending timer does the hide), and
        // showSessionContextMenu cancels the timer when reopening mid-fade.
        if (menu) {
            if (menu.style.display === 'block') {
                if (!menu.classList.contains('ctx-menu-closing')) {
                    menu.classList.add('ctx-menu-closing');
                    clearTimeout(this._ctxMenuFadeTimer);
                    this._ctxMenuFadeTimer = setTimeout(() => {
                        this._ctxMenuFadeTimer = null;
                        menu.classList.remove('ctx-menu-closing');
                        menu.style.display = 'none';
                    }, 130);
                }
            } else if (!this._ctxMenuFadeTimer) {
                menu.style.display = 'none';
            }
        }
        this._hideMoveGroupMenu();
        if (this._ctxClickAwayHandler) {
            window.removeEventListener('pointerdown', this._ctxClickAwayHandler, true);
            this._ctxClickAwayHandler = null;
        }
    }

    // #237: read-only session info card — the context-menu entry point that
    // also works on touch (no hover). Mirrors what the status badge's hover
    // tip shows, plus the device and group the session lives in.
    showSessionInfo() {
        this.hideContextMenu();
        this.closeNavDropdown?.();
        const sessionId = this.contextSessionId;
        const session = this.sessions.find(s => s.id === sessionId);
        if (!session) return;
        const statusKeys = {
            running: 'session_status_running',
            starting: 'session_status_starting',
            offline: 'session_status_offline',
            lost: 'session_status_lost',
            exited: 'session_status_exited',
        };
        const p2pLive = this._p2p ? this._p2p.isActive(session.id) : false;
        const row = (label, value, valueClass, copyValue = null) =>
            `<div class="session-info-row"><span class="session-info-label">${this.escHtml(this._sessionT(label))}</span><span class="session-info-value${valueClass ? ' ' + valueClass : ''}">${this.escHtml(value)}${copyValue ? this._tipCopyBtnHtml(copyValue) : ''}</span></div>`;
        const modal = document.createElement('div');
        modal.className = 'modal-overlay';
        modal.style.display = 'flex';
        modal.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`<div class="modal-content session-info-modal" style="padding:24px;max-width:460px" role="dialog" aria-modal="true" aria-labelledby="sessionInfoTitle">
            <h3 class="session-info-title" id="sessionInfoTitle">${this.escHtml(this._sessionT('session_info_title'))}</h3>
            ${row('session_info_name', this._sessionDisplayName(session))}
            ${row('session_info_id', session.id, 'session-info-mono', session.id)}
            ${session.acp_session_id ? row('acp_info_session_id', session.acp_session_id, 'session-info-mono', session.acp_session_id) : ''}
            ${row('session_info_status', this._sessionT(statusKeys[session.status] || 'session_status_exited'))}
            ${row('session_info_p2p', this._sessionT(p2pLive ? 'session_p2p_state_live' : 'session_p2p_state_off'))}
            ${row('session_info_device', this._sessionDeviceName(session) || session.device_id || '—')}
            ${row('session_info_group', session.group_name || this._sessionT('default_group'))}
            ${row('session_tip_cwd', session.cwd || '—', 'session-info-mono')}
            ${row('session_tip_pid', String(session.pid ?? '—'), 'session-info-mono')}
            <div style="display:flex;gap:8px;justify-content:flex-end;margin-top:16px">
                <button class="modal-btn primary" id="sessionInfoCloseBtn">${this.escHtml(this._sessionT('session_info_close'))}</button>
            </div>
        </div>`);
        document.body.appendChild(modal);
        // Modal dialog semantics (codex review 2026-09-13): take focus on
        // open, close on Escape, clamp Tab to the single action, and give
        // focus back to whoever opened the dialog.
        const closeBtn = modal.querySelector('#sessionInfoCloseBtn');
        const prevFocus = document.activeElement;
        const close = () => {
            unregister?.();
            modal.remove();
            if (prevFocus && typeof prevFocus.focus === 'function') prevFocus.focus();
        };
        const unregister = this._registerPopupEscape?.(modal, close);
        closeBtn.onclick = close;
        modal.onclick = (e) => {
            const copyBtn = e.target?.closest?.('.tip-copy-btn');
            if (copyBtn) {
                e.stopPropagation();
                this._copyTipTextValue(copyBtn.getAttribute('data-arg-text'), copyBtn);
                return;
            }
            if (e.target === modal) close();
        };
        modal.addEventListener('keydown', (e) => {
            if (e.key === 'Escape') {
                e.stopPropagation();
                close();
            } else if (e.key === 'Tab') {
                // Single focusable element — keep Tab (and Shift+Tab) on it
                // instead of escaping into the background page.
                e.preventDefault();
                closeBtn.focus();
            }
        });
        closeBtn.focus();
    }

    async renameSession(anchor) {
        this.hideContextMenu();
        const sessionId = this.contextSessionId;
        if (!sessionId) return;
        const session = this.sessions.find(s => s.id === sessionId);
        const currentName = session ? (session.name || '') : '';
        const isAcp = session?.session_kind === 'acp';
        // For PTY sessions, the checkbox also feeds "/rename <new name>" to the
        // session's own TUI (opt-in so plain shells don't execute it).
        // For ACP sessions, omtc propagates the rename directly to the agent
        // using its protocol (RPC or supported slash command), so no checkbox is needed.
        const opts = {
            defaultValue: currentName,
            anchor,
        };
        if (!isAcp) {
            const attached = typeof this._isSessionAttached === 'function'
                ? !!this._isSessionAttached(sessionId) : true;
            const helpParts = [];
            if (!attached) helpParts.push(this._sessionTHtml('session_rename_send_command_unavailable'));
            helpParts.push(this._sessionTHtml('session_rename_send_command_help'));
            opts.checkbox = {
                labelHtml: this._sessionTHtml('session_rename_send_command'),
                helpHtml: helpParts.join('<br><br>'),
                checked: false,
                disabled: !attached,
            };
        }
        const newName = await this.showPrompt(this._sessionT('session_rename_title'), this._sessionT('session_rename_prompt'), opts);
        if (newName === null || newName.trim() === '') return;
        const trimmed = newName.trim();
        if (!isAcp && opts.checkbox?.checked) {
            const entry = this.terminals && this.terminals[sessionId];
            this._sendSessionCommand(sessionId, `/rename ${trimmed}`, entry);
        }
        const ok = await this._submitSessionRename(sessionId, trimmed);
        if (ok && isAcp) {
            const entry = this.terminals && this.terminals[sessionId];
            if (entry?.isAcp && entry.acpView && typeof entry.acpView.sendCommand === 'function') {
                void entry.acpView.sendCommand({ op: 'rename_session', name: trimmed });
            }
        }
        return ok;
    }

    // Hand a slash command to the session's own TUI. codex's paste-burst
    // heuristic (tui/src/bottom_pane/paste_burst.rs: PASTE_ENTER_SUPPRESS_WINDOW
    // = 120ms) classifies a fast character stream ending in CR as pasted text,
    // so the Enter becomes a literal newline and the command never runs; the
    // user has to press Enter again. A bracketed paste sidesteps the whole
    // heuristic (it arrives as one paste event, not as key events), and both
    // codex and Claude Code enable DECSET 2004, which xterm records on the
    // session's terminal. TUIs that do not enable it keep the raw path, with
    // the Enter delayed past the burst window (120ms + idle flush).
    _sendSessionCommand(sessionId, text, entry) {
        if (typeof this._handleTerminalData !== 'function') return;
        const bracketed = !!entry?.term?.modes?.bracketedPasteMode;
        if (bracketed) {
            this._handleTerminalData(sessionId, '\x1b[200~' + text + '\x1b[201~', entry);
            this._handleTerminalData(sessionId, '\r', entry);
            return;
        }
        this._handleTerminalData(sessionId, text, entry);
        setTimeout(() => {
            // The prompt can be dismissed while the device re-attaches; never
            // type a stray Enter into a replaced or ended session.
            const current = this.terminals && this.terminals[sessionId];
            if (current !== entry) return;
            this._handleTerminalData(sessionId, '\r', entry);
        }, 250);
    }

    // Shared submit path for the rename prompt AND the unverified-name dialog's
    // "confirm & re-sign" action (which re-commits the CURRENT display name so
    // omtc signs it into signed_meta — #178 R13d follow-up).
    async _submitSessionRename(sessionId, trimmed) {
        // #66: best-effort signed RenameIntentBody attached when the user
        // keypair is ready. Falls back to legacy unsigned otherwise.
        let intent_b64 = null;
        try {
            const session = this.sessions?.find(item => item.id === sessionId);
            if (!this._deviceViewerTarget(session?.device_id) && this.isRenameIntentReady && this.isRenameIntentReady()) {
                await this._refreshSessionSignedNameRev(sessionId);
                const cached = this._signedMetaCache && this._signedMetaCache.lookup('session', sessionId, 'name');
                const priorRev = cached ? cached.rev : 0;
                intent_b64 = await this._buildSignedRenameIntent('session', sessionId, trimmed, priorRev);
            }
        } catch (e) {
            // omtn's native gate (issue #182) must never be bypassed by the
            // unsigned fallback: if the user's decision is pending or was
            // declined, surface it instead of silently sending unsigned.
            const gateMsg = String((e && e.message) || e);
            if (/confirmation (required|timed out|closed)|too many pending|identity intent signing/.test(gateMsg)) {
                throw new Error(this._sessionT('identity_sign_confirm_pending'));
            }
            // #227 + B2-a (r1 F3): cancel/unavailable/binding-table errors
            // stop the rename with a visible message — never an unsigned
            // fallback. The injected shell rethrows native codes as PLAIN
            // errors, so the typed check alone is not enough here.
            if (this._isIdentityFlowError?.(e)) {
                this.showMessage(this.t('unlock_identity_title'), e.message, 'error');
                return;
            }
            console.warn('renameSession: signed intent unavailable, falling back to unsigned:', e);
        }
        // Signed rename: omts relays the request to the owning omtc, which
        // signs `(scope=session, scope_id=<id>, field=name)` and returns the
        // entry. Offline sessions are rejected (409) — the signer is gone.
        try {
            const body = intent_b64 ? { name: trimmed, intent_b64 } : { name: trimmed };
            await this.api('POST', '/api/v1/terminal/sessions/' + sessionId + '/rename', body);
            await this.fetchSessions();
            if (this.currentSessionId === sessionId) {
                const currentSession = this.sessions.find((item) => item.id === sessionId);
                const label = currentSession ? this._sessionDisplayName(currentSession) : trimmed;
                this.setSessionLabel(label);
            }
            return true;
        } catch (e) {
            const storedRev = this._sessionRenameStoredRevFromError(e);
            if (intent_b64 && storedRev != null
                    && this.isRenameIntentReady && this.isRenameIntentReady()) {
                try {
                    const retry_intent_b64 = await this._buildSignedRenameIntent('session', sessionId, trimmed, storedRev);
                    const retryBody = { name: trimmed, intent_b64: retry_intent_b64 };
                    await this.api('POST', '/api/v1/terminal/sessions/' + sessionId + '/rename', retryBody);
                    await this.fetchSessions();
                    if (this.currentSessionId === sessionId) {
                        const currentSession = this.sessions.find((item) => item.id === sessionId);
                        const label = currentSession ? this._sessionDisplayName(currentSession) : trimmed;
                        this.setSessionLabel(label);
                    }
                    return true;
                } catch (retryErr) {
                    e = retryErr;
                }
            }
            console.error('renameSession:', e);
            this.showMessage(this._sessionT('error_title'), this._sessionT('session_rename_failed', { message: e.message }), 'error');
            return false;
        }
    }

    _sessionRenameStoredRevFromError(e) {
        const msg = e && typeof e === 'object'
            ? [e.rawMessage, e.backendCode, e.message].filter(Boolean).join('\n')
            : String(e || '');
        const isStale = (e && e.backendCode === 'stale_revision')
            || /signed_meta rejected|stale_rev/i.test(msg);
        if (!isStale) return null;
        const m = msg.match(/stored_rev["']?\s*[:=]\s*(\d+)/i);
        if (!m) return null;
        const rev = Number(m[1]);
        return Number.isSafeInteger(rev) && rev >= 0 ? rev : null;
    }

    async closeSessionConfirm() {
        // CLOSE (2026-10-16 rework) carries delete semantics: end the
        // session, remove the row and purge the device-side last-page
        // cache — one step, the pre-split mental model. Rows that die on
        // their own (exit/disconnect/crash) are what keep a loadable last
        // page; deliberately closing is not.
        this.hideContextMenu();
        const sessionId = this.contextSessionId;
        if (!sessionId) return;
        const session = this.sessions.find(s => s.id === sessionId);
        if (!session || ['exited', 'lost', 'error'].includes(session.status)) {
            // Dead rows offer Delete in the menu instead; nothing to close.
            return;
        }
        if (!await this.showConfirm(this._sessionT('session_context_close'), this._sessionT('session_close_confirm'))) return;
        this.deleteSession(sessionId);
    }

    async deleteSessionConfirm() {
        // DELETE: cleanup for rows that died on their own — remove the row
        // and purge the device-side last-page cache. Live rows never reach
        // this handler from the menu (they get Close), but keep the live
        // branch defensive if any other entry point appears.
        this.hideContextMenu();
        const sessionId = this.contextSessionId;
        if (!sessionId) return;
        const session = this.sessions.find(s => s.id === sessionId);
        // Skip confirmation for already-dead rows — nothing left to end,
        // exactly the pre-split delete behavior for exited/lost sessions.
        if (!session || session.status === 'exited' || session.status === 'lost') {
            this.deleteSession(sessionId);
            return;
        }
        if (!await this.showConfirm(this._sessionT('session_context_delete'), this._sessionT('session_delete_confirm'))) return;
        this.deleteSession(sessionId);
    }

    _startLongPress(event, sessionId, anchorEl) {
        // The drag-handle arms a touch drag on long-press; don't open the
        // context menu there (only the rest of the session row should). The
        // handle's own data-act guard exists to block this, but webview
        // dispatch quirks made that unreliable historically — guard at the
        // source too.
        if (event.target.closest('.drag-handle')) return;
        this._longPressTimer = setTimeout(() => {
            event.preventDefault();
            const touch = event.touches[0];
            // iOS synthesizes a click on finger-lift right after this; arm
            // the suppression so it can't dismiss the menu / tap the row
            // (see _installDataActDelegation).
            this._longPressClickPending = true;
            this.showContextMenu(sessionId, touch.clientX, touch.clientY, anchorEl);
        }, 500);
    }

    _cancelLongPress() {
        if (this._longPressTimer) {
            clearTimeout(this._longPressTimer);
            this._longPressTimer = null;
        }
    }

    // Touch long-press on a group bar opens the SAME menu the desktop
    // right-click gets (move / rename / delete) — the mobile parallel to the
    // session-row long-press. A touch drag that is already armed (group
    // reorder) must not morph into a menu.
    _startGroupLongPress(event, groupEl) {
        if (event.target.closest('.drag-handle')) return;
        this._groupLongPressTimer = setTimeout(() => {
            event.preventDefault();
            const touch = event.touches[0];
            // Same iOS synthesized-click suppression as the row press —
            // otherwise the lift after the menu opens toggles the group
            // collapse underneath it.
            this._longPressClickPending = true;
            this.showGroupContextMenu(groupEl.getAttribute('data-arg-group'),
                touch.clientX, touch.clientY, groupEl);
        }, 500);
    }

    _cancelGroupLongPress() {
        if (this._groupLongPressTimer) {
            clearTimeout(this._groupLongPressTimer);
            this._groupLongPressTimer = null;
        }
    }

    // Menu anchor highlight: while a context menu is open, its source row
    // keeps the hover/active background (group bar, session row and device
    // row alike). Touch never shows hover and a desktop right-click applies
    // none — without the tie the user cannot tell which item the menu
    // operates on. Cleared by every menu hide path.
    _setMenuAnchor(el) {
        if (this._menuAnchorEl && this._menuAnchorEl !== el) {
            this._menuAnchorEl.classList.remove('ctx-anchor');
        }
        this._menuAnchorEl = el || null;
        if (this._menuAnchorEl) this._menuAnchorEl.classList.add('ctx-anchor');
    }

    _clearMenuAnchor() {
        if (this._menuAnchorEl) this._menuAnchorEl.classList.remove('ctx-anchor');
        this._menuAnchorEl = null;
    }

    // --- Group management ---
    _moveSessionToGroup(sessionId, groupName, focusUndo = false, anchor, restoreOrder) {
        if (this._isPageSession?.(sessionId) && typeof this._movePageSessionToGroup === 'function') {
            return this._movePageSessionToGroup(sessionId, groupName);
        }
        return this._editSessionMetadata(sessionId, 'group_name', groupName, focusUndo, anchor, restoreOrder);
    }

    _positionSubmenu(menu, parentRect, triggerRect = null) {
        if (!menu || !parentRect) return;
        const vv = window.visualViewport;
        const vx = vv?.offsetLeft || 0;
        const vy = vv?.offsetTop || 0;
        const vw = vv?.width || window.innerWidth;
        const vh = vv?.height || window.innerHeight;
        const pad = 8;
        menu.style.maxWidth = Math.max(140, Math.min(260, vw - pad * 2)) + 'px';
        menu.style.maxHeight = Math.max(120, vh - pad * 2) + 'px';
        menu.style.overflowY = 'auto';
        menu.style.display = 'block';
        const mRect = menu.getBoundingClientRect();
        const mW = mRect.width || 180;
        const mH = mRect.height || 120;
        let left = parentRect.right + 4;
        if (left + mW > vx + vw - pad) {
            left = parentRect.left - mW - 4;
        }
        // Narrow phone fallback: clamp cleanly inside viewport instead of
        // letting the submenu run off the left edge!
        if (left < vx + pad) {
            left = Math.max(vx + pad, Math.min(vx + vw - mW - pad, vx + Math.round((vw - mW) / 2)));
        }
        if (left + mW > vx + vw - pad) {
            left = Math.max(vx + pad, vx + vw - mW - pad);
        }
        let top = (triggerRect || parentRect).top;
        if (top + mH > vy + vh - pad) {
            top = vy + vh - mH - pad;
        }
        if (top < vy + pad) {
            top = vy + pad;
        }
        menu.style.left = Math.round(left) + 'px';
        menu.style.top = Math.round(top) + 'px';
    }

    _hideCtxAgentSubmenu() {
        document.getElementById('ctxAgentSubmenu')?.remove();
        document.querySelectorAll('[data-act="ctx-new-agent-submenu"][aria-expanded="true"], [data-act="ctx-handoff-agent"][aria-expanded="true"], [data-act="ctx-device-new-agent-submenu"][aria-expanded="true"]').forEach((el) => {
            el.setAttribute('aria-expanded', 'false');
        });
    }

    _applySyncedDeviceColorScheme(deviceId, rawScheme, explicit = false) {
        if (!deviceId) return;
        const map = (this._deviceSyncedColorSchemes ||= new Map());
        const expSet = (this._deviceSyncedColorSchemeExplicit ||= new Set());
        const prevJson = JSON.stringify(map.get(deviceId) || null);
        const nextVal = (rawScheme && typeof rawScheme === 'object') ? rawScheme : null;
        if (nextVal) {
            map.set(deviceId, nextVal);
            expSet.add(deviceId);
        } else if (explicit) {
            map.delete(deviceId);
            expSet.add(deviceId);
            // Authoritative omtc explicitly cleared the device color — also remove any
            // stale browser-local copy so it cannot resurrect on reload.
            try {
                const key = this._terminalColorPreferenceKey?.('device', deviceId);
                if (key) localStorage.removeItem(key);
            } catch (_) {}
        } else {
            // Never configured on omtc (e.g. first upgrade from 5.4.0): leave any
            // pre-existing browser-local device color preference untouched.
            map.delete(deviceId);
            expSet.delete(deviceId);
        }
        if (prevJson !== JSON.stringify(nextVal)) {
            for (const s of this.sessions || []) {
                if (s.device_id === deviceId && this.terminals?.[s.id]) {
                    this.applyTerminalTheme?.(s.id);
                }
            }
        }
    }

    async _syncCatalogColorScheme(scope, id, savedPayload) {
        const deviceId = scope === 'session'
            ? (this.sessions || []).find(s => s.id === id)?.device_id
            : id;
        const supportsSync = Boolean(deviceId && this._deviceCatalogColorSyncSupported?.has(deviceId));
        try {
            if (scope === 'session') {
                const session = (this.sessions || []).find(s => s.id === id);
                if (!session?.device_id) return;
                const target = this._deviceViewerTarget?.(session.device_id);
                if (!target || typeof this._requestDeviceCatalog !== 'function') return;
                await this._requestDeviceCatalog(target, {
                    op: 'patch',
                    id: session.wire_id || session.id,
                    color_scheme: savedPayload ?? null,
                });
            } else if (scope === 'device') {
                const target = this._deviceViewerTarget?.(id);
                if (!target || typeof this._requestDeviceCatalog !== 'function') return;
                await this._requestDeviceCatalog(target, {
                    op: 'set_device_color_scheme',
                    color_scheme: savedPayload ?? null,
                });
            }
        } catch (err) {
            // Only fall back to localStorage when an older omtc (< 5.4.1) explicitly
            // rejects the new catalog operation (`invalid catalog operation`). Offline,
            // timeout, auth, and disconnect errors must always fail loudly even before
            // the first catalog snapshot arrives.
            const msg = String(err?.message || '').toLowerCase();
            const isLegacyUnsupported = !supportsSync && msg.includes('invalid catalog operation');
            if (!isLegacyUnsupported) {
                throw err;
            }
        }
    }

    _bindContextMenuHoverSubmenus(menu, kind) {
        if (!menu || menu.dataset.hoverSubmenuBound === '1') return;
        menu.dataset.hoverSubmenuBound = '1';
        menu.addEventListener('pointerover', (e) => {
            if (e.pointerType && e.pointerType !== 'mouse') return;
            const item = e.target?.closest?.('.ctx-item');
            if (!item || item.parentElement !== menu) return;
            const act = item.dataset.act || '';
            if (kind === 'session') {
                const anchorMenu = menu.closest('#navDropdown, #contextMenu') || menu;
                if (act === 'ctx-new-agent-submenu') {
                    const devId = item.getAttribute('data-arg-device') || '';
                    this._showCtxAgentSubmenu(devId, item, anchorMenu, { forceOpen: true });
                } else if (act === 'ctx-handoff-agent') {
                    const devId = item.getAttribute('data-arg-device') || '';
                    const sid = item.getAttribute('data-arg-session') || this.contextSessionId || '';
                    this._showCtxAgentSubmenu(devId, item, anchorMenu, { forceOpen: true, handoffSessionId: sid });
                } else if (act === 'ctx-move-to-group') {
                    this.showMoveToGroupMenu({ forceOpen: true, anchorMenu, trigger: item });
                } else if (act === 'ctx-session-colors') {
                    this._showSessionColorMenu(item, { forceOpen: true });
                } else {
                    this._hideCtxAgentSubmenu?.();
                    this._hideMoveGroupMenu?.();
                    this._hideSessionColorMenu?.();
                }
            } else if (kind === 'device') {
                if (act === 'ctx-device-new-agent-submenu') {
                    const devId = item.getAttribute('data-arg-device') || this._deviceContextId || '';
                    this._showCtxAgentSubmenu?.(devId, item, menu, { forceOpen: true });
                } else if (act === 'ctx-device-move-to-group') {
                    this.showDeviceMoveToGroupMenu?.({ forceOpen: true });
                } else {
                    this._hideCtxAgentSubmenu?.();
                    this._hideDeviceMoveGroupMenu?.();
                }
            }
        });
    }

    _showCtxAgentSubmenu(deviceId, trigger, parentMenuEl, { forceOpen = false, handoffSessionId = '' } = {}) {
        const wasOpen = trigger?.getAttribute('aria-expanded') === 'true';
        if (wasOpen && forceOpen && document.getElementById('ctxAgentSubmenu')) return;
        this._hideCtxAgentSubmenu();
        if (wasOpen || !deviceId) return;
        this._hideMoveGroupMenu?.();
        this._hideDeviceMoveGroupMenu?.();
        this._hideSessionColorMenu?.();

        const supportsAcp = typeof this._deviceSupportsAcp === 'function'
            ? this._deviceSupportsAcp(deviceId)
            : !!this._deviceAcpAgents?.has(deviceId);
        const discovered = this._deviceAcpAgents?.get(deviceId) || null;
        const choices = (discovered && discovered.length) ? discovered : [
            { id: 'antigravity', name: 'Antigravity', available: true, source: 'native' },
            { id: 'claude', name: 'Claude Code', available: true, source: 'adapter' },
            { id: 'codex', name: 'Codex', available: true, source: 'adapter' },
            { id: 'pi', name: 'Pi', available: true, source: 'adapter' },
            { id: 'opencode', name: 'OpenCode', available: true, source: 'native' },
            { id: 'qoder', name: 'Qoder', available: true, source: 'native' },
        ];
        const normAgent = (id) => {
            const s = String(id || '').trim().toLowerCase();
            if (s === 'claude-code') return 'claude';
            if (s === 'agy') return 'antigravity';
            return s;
        };
        const handoffSession = handoffSessionId
            ? (this.sessions || []).find(s => s && s.id === handoffSessionId)
            : null;
        const sourceAgentNorm = handoffSession
            ? normAgent(this.terminals?.[handoffSessionId]?.acpView?.agentId || handoffSession.agent_id)
            : '';
        let agents = this._orderedAgents?.(choices) ?? choices;
        if (handoffSessionId && sourceAgentNorm) {
            // Put other agents first so the common cross-agent handoff target is at the top.
            const others = agents.filter(a => normAgent(a.id) !== sourceAgentNorm);
            const same = agents.filter(a => normAgent(a.id) === sourceAgentNorm);
            agents = others.concat(same);
        }

        const menu = document.createElement('div');
        menu.id = 'ctxAgentSubmenu';
        menu.className = 'ctx-submenu ctx-agent-submenu';
        menu.setAttribute('role', 'menu');
        if (handoffSessionId) menu.dataset.handoffSessionId = handoffSessionId;
        if (!supportsAcp && !this._deviceViewerTarget?.(deviceId)) {
            const empty = document.createElement('div');
            empty.className = 'ctx-item ctx-item-disabled';
            empty.dataset.iconKey = 'ctx-info';
            empty.textContent = this._sessionT('acp_requires_device_catalog');
            menu.appendChild(empty);
        } else {
            for (const agent of agents) {
                const item = document.createElement('button');
                item.type = 'button';
                item.className = 'ctx-item ctx-agent-submenu-item' + (!agent.available ? ' is-unavailable' : '');
                item.setAttribute('role', 'menuitem');
                item.dataset.agentId = agent.id;
                const logo = window.__omtAcpView?.makeAgentLogoSvg?.(document, agent.id, 14);
                if (logo) {
                    logo.classList.add('ctx-agent-submenu-icon');
                    item.appendChild(logo);
                }
                const label = document.createElement('span');
                label.className = 'ctx-agent-submenu-label';
                const baseName = agent.name || agent.id;
                const isCurrentHandoffAgent = Boolean(handoffSessionId && sourceAgentNorm && normAgent(agent.id) === sourceAgentNorm);
                const currentSuffix = isCurrentHandoffAgent ? ` (${this._sessionT('session_handoff_current_agent')})` : '';
                if (!agent.available) {
                    label.textContent = `${baseName} (${this._sessionT('acp_agent_missing')})`;
                } else if (agent.adapter_upgrade_recommended) {
                    label.appendChild(document.createTextNode(baseName + currentSuffix));
                    const upgradeBadge = document.createElement('span');
                    upgradeBadge.className = 'ctx-agent-submenu-upgrade';
                    upgradeBadge.textContent = ` (${this._sessionT('acp_agent_upgrade_short')})`;
                    upgradeBadge.title = agent.adapter_upgrade_hint || '';
                    upgradeBadge.addEventListener('click', (ev) => {
                        ev.preventDefault();
                        ev.stopPropagation();
                        this.hideContextMenu?.();
                        this.hideDeviceContextMenu?.();
                        this.closeNavDropdown?.();
                        void this._launchAcpAdapterInstallerFromSession?.({
                            deviceId,
                            agentId: agent.id,
                            agentName: baseName,
                            useMirror: false,
                        });
                    });
                    label.appendChild(upgradeBadge);
                } else {
                    label.textContent = baseName + currentSuffix;
                }
                item.appendChild(label);
                item.addEventListener('click', (ev) => {
                    const rect = item.getBoundingClientRect();
                    const anchor = { x: ev?.clientX || rect.left, y: ev?.clientY || rect.top };
                    this.hideContextMenu?.();
                    this.hideDeviceContextMenu?.();
                    this.closeNavDropdown?.();
                    if (handoffSessionId) {
                        void this.handoffAgentSession?.(handoffSessionId, anchor, { targetAgentId: agent.id });
                    } else {
                        void this.openNewSessionDialog?.(deviceId, {
                            sessionKind: 'acp',
                            agentId: agent.id,
                        });
                    }
                });
                menu.appendChild(item);
            }
        }
        this._hydrateContextMenuIcons?.(menu, ['commonContextIcons']);
        trigger?.setAttribute('aria-expanded', 'true');
        document.body.appendChild(menu);
        const parentRect = (parentMenuEl || trigger?.parentElement)?.getBoundingClientRect();
        const triggerRect = trigger?.getBoundingClientRect();
        this._positionSubmenu(menu, parentRect || triggerRect, triggerRect);
    }

    showMoveToGroupMenu({ forceOpen = false, keyboard = false, anchorMenu = null, trigger = null } = {}) {
        this._hideSessionColorMenu();
        this._hideCtxAgentSubmenu();
        const ctxMenu = anchorMenu || document.getElementById('contextMenu');
        const rect = ctxMenu.getBoundingClientRect();
        const menu = document.getElementById('moveGroupMenu');
        if (forceOpen && menu && menu.style.display === 'block') return;
        const groupNames = new Set(this._getGroupNames());
        groupNames.add('');

        const makeItem = (action, text) => {
            const item = document.createElement('button');
            item.type = 'button';
            item.className = 'ctx-item';
            item.setAttribute('role', 'menuitem');
            item.dataset.act = action;
            item.textContent = text;
            return item;
        };
        const groups = Array.from(groupNames, name => {
            const item = makeItem('move-to-group', name || this._sessionT('default_group'));
            item.dataset.argName = name;
            return item;
        });
        const add = makeItem('move-to-new-group', '+ ' + this._sessionT('session_context_new_group'));
        add.classList.add('ctx-divider');
        menu.setAttribute('role', 'menu');
        menu.replaceChildren(...groups, add);
        this._hydrateContextMenuIcons?.(menu, ['commonContextIcons']);
        const resolvedTrigger = trigger || ctxMenu.querySelector('[data-act="ctx-move-to-group"]');
        resolvedTrigger?.setAttribute('aria-expanded', 'true');
        const triggerRect = resolvedTrigger?.getBoundingClientRect();
        this._positionSubmenu(menu, rect, triggerRect);
        if (keyboard) {
            this._moveGroupEscape?.();
            this._moveGroupEscape = this._registerPopupEscape?.(menu, () => {
                this._hideMoveGroupMenu();
                resolvedTrigger?.focus({ preventScroll: true });
            });
            menu.onkeydown = event => {
                if (event.key !== 'ArrowDown' && event.key !== 'ArrowUp') return;
                event.preventDefault();
                const items = [...menu.querySelectorAll('button')];
                const step = event.key === 'ArrowDown' ? 1 : -1;
                items[(items.indexOf(document.activeElement) + step + items.length) % items.length]?.focus();
            };
            menu.querySelector('button')?.focus({ preventScroll: true });
        }
    }

    _hideMoveGroupMenu() {
        this._moveGroupEscape?.();
        this._moveGroupEscape = null;
        const menu = document.getElementById('moveGroupMenu');
        if (menu) menu.style.display = 'none';
        document.querySelectorAll('#contextMenu [data-act="ctx-move-to-group"], #navDropdown [data-act="ctx-move-to-group"]').forEach((el) => {
            el.setAttribute('aria-expanded', 'false');
        });
    }

    _showSessionColorMenu(trigger, { forceOpen = false } = {}) {
        const wasOpen = trigger.getAttribute('aria-expanded') === 'true';
        if (wasOpen && forceOpen && document.getElementById('sessionColorMenu')) return;
        this._hideSessionColorMenu();
        if (wasOpen) return;
        this._hideMoveGroupMenu();
        this._hideCtxAgentSubmenu();
        const sid = this.contextSessionId;
        if (!sid) return;
        const current = this._readTerminalColorPreference('session', sid);
        const presets = this._readTerminalColorPresets();
        const menu = document.createElement('div');
        menu.id = 'sessionColorMenu';
        menu.className = 'ctx-submenu session-color-menu';
        menu.setAttribute('role', 'menu');
        menu.setAttribute('aria-label', this._sessionT('settings_colors_tab'));
        const button = (name, action, checked, iconKey = 'color-preset') => {
            const item = document.createElement('button');
            item.type = 'button';
            item.className = 'ctx-item session-color-menu-item';
            item.dataset.iconKey = iconKey;
            item.textContent = name;
            item.setAttribute('role', checked === undefined ? 'menuitem' : 'menuitemradio');
            if (checked !== undefined) item.setAttribute('aria-checked', String(checked));
            item.addEventListener('click', action);
            menu.appendChild(item);
            return item;
        };
        const select = (name, value, checked, iconKey) => button(name, async () => {
            this.hideContextMenu();
            try {
                const syncTask = this._saveTerminalColorPreference('session', sid, value);
                if (syncTask && typeof syncTask.then === 'function') {
                    await syncTask;
                }
            } catch (_) {
                this.showToast(this._sessionT('terminal_colors_save_failed'));
            }
        }, checked, iconKey);
        const inherit = select(this._sessionT('terminal_colors_inherit_device'), null, !current, 'color-inherit');
        for (const mode of ['light', 'dark']) {
            select(this._sessionT('terminal_colors_' + mode), { mode, custom: {} },
                current?.mode === mode && !current.preset && !Object.keys(current.custom).length,
                mode === 'light' ? 'color-light' : 'color-dark');
        }
        for (const preset of presets) {
            select(preset.name, { preset: preset.id }, current?.preset === preset.id, 'color-preset');
        }
        const edit = button(this._sessionT('terminal_colors_configure'), () => {
            const anchor = this._menuAnchorEl;
            this.hideContextMenu();
            this.showSessionTerminalColors(sid, anchor);
        }, undefined, 'color-configure');
        edit.classList.add('ctx-divider');
        this._hydrateContextMenuIcons?.(menu, ['commonContextIcons']);

        trigger.setAttribute('aria-expanded', 'true');
        document.body.appendChild(menu);
        const context = trigger.parentElement.getBoundingClientRect();
        const anchor = trigger.getBoundingClientRect();
        const viewport = window.visualViewport;
        const left = viewport?.offsetLeft || 0;
        const top = viewport?.offsetTop || 0;
        const right = left + (viewport?.width || window.innerWidth);
        const height = viewport?.height || window.innerHeight;
        const width = menu.offsetWidth;
        const x = context.right + 4 + width <= right - 4 ? context.right + 4 : context.left - width - 4;
        if (x >= left + 4) {
            menu.style.maxHeight = Math.min(360, height - 8) + 'px';
            menu.style.left = x + 'px';
            menu.style.top = Math.max(top + 4, Math.min(anchor.top, top + height - menu.offsetHeight - 4)) + 'px';
        } else {
            window.__omtDropdowns.placeMenu(menu, trigger, { maxHeight: 360 });
        }
        const close = () => {
            unregister?.();
            menu.remove();
            trigger.setAttribute('aria-expanded', 'false');
        };
        const unregister = this._registerPopupEscape?.(menu, () => {
            this._hideSessionColorMenu();
            trigger.focus();
        });
        this._sessionColorMenuClose = close;
        menu.addEventListener('keydown', event => {
            if (event.key !== 'ArrowDown' && event.key !== 'ArrowUp') return;
            event.preventDefault();
            const items = [...menu.querySelectorAll('button')];
            const delta = event.key === 'ArrowDown' ? 1 : -1;
            items[(items.indexOf(document.activeElement) + delta + items.length) % items.length]?.focus();
        });
        (menu.querySelector('[aria-checked="true"]') || inherit).focus({ preventScroll: true });
    }

    _hideSessionColorMenu() {
        this._sessionColorMenuClose?.();
        this._sessionColorMenuClose = null;
    }

    async moveContextSessionToGroup(groupName, focusUndo = false) {
        const anchor = this._sessionMenuKeyboardAnchor;
        this.hideContextMenu();
        const sessionId = this.contextSessionId;
        if (sessionId) await this._moveSessionToGroup(sessionId, groupName, focusUndo, anchor);
    }

    async moveContextSessionToNewGroup(focusUndo = false) {
        const anchor = this._sessionMenuKeyboardAnchor;
        this.hideContextMenu();
        const sessionId = this.contextSessionId;
        const row = this.sessions?.find(item => item.id === sessionId);
        if (!row) return;
        const scope = this._sessionMetadataScope(row.profile_id);
        const name = await this.showPrompt(this._sessionT('group_new_title'), this._sessionT('group_new_prompt'));
        if (scope !== this._sessionMetadataScope(row.profile_id)) return;
        if (focusUndo) this._focusSessionActionOrigin(sessionId, anchor);
        if (name === null || name.trim() === '') return;
        await this._moveSessionToGroup(sessionId, name.trim(), focusUndo, anchor);
    }

    showGroupContextMenu(groupName, x, y, anchorEl) {
        // Never open on top of an in-flight touch drag (group reorder) —
        // same guard as showContextMenu: the drag arms at 250ms, this menu
        // can arrive at 500ms mid-drag.
        if (this._sessionDragging) return;
        this._hideGroupContextMenu();
        this.hideContextMenu();
        this._contextGroupName = groupName;
        this._setMenuAnchor(anchorEl
            || document.querySelector(`.group-header[data-arg-group="${CSS.escape ? CSS.escape(groupName) : groupName}"]`));
        const menu = document.getElementById('groupContextMenu');
        menu.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`
            <div class="ctx-item" data-act="group-move">${this._sessionTHtml('group_move_title')}</div>
            <div class="ctx-item" data-act="group-rename">${this._sessionTHtml('session_context_rename_group')}</div>
            <div class="ctx-item danger" data-act="group-delete">${this._sessionTHtml('session_context_delete_group')}</div>
        `);
        this._hydrateContextMenuIcons?.(menu, ['commonContextIcons']);
        menu.style.display = 'block';
        menu.style.left = x + 'px';
        menu.style.top = y + 'px';
        const rect = menu.getBoundingClientRect();
        if (rect.right > window.innerWidth) {
            menu.style.left = (window.innerWidth - rect.width - 8) + 'px';
        }
        if (rect.bottom > window.innerHeight) {
            menu.style.top = (window.innerHeight - rect.height - 8) + 'px';
        }
        setTimeout(() => {
            const contextMenu = document.getElementById('contextMenu');
            const moveMenu = document.getElementById('moveGroupMenu');
            const groupMoveMenu = document.getElementById('groupMoveMenu');
            const handler = (e) => {
                const t = e.target;
                const inside = (menu && menu.contains(t))
                            || (contextMenu && contextMenu.contains(t))
                            || (moveMenu && moveMenu.contains(t))
                            || (groupMoveMenu && groupMoveMenu.contains(t));
                if (!inside) {
                    // Route through the unified close: a plain display swap
                    // left the "Move…" submenu open behind the vanished
                    // parent menu (codex #9).
                    this._hideGroupContextMenu();
                    window.removeEventListener('pointerdown', handler, true);
                }
            };
            // window-capture pointerdown click-away — see showContextMenu.
            window.addEventListener('pointerdown', handler, true);
            this._groupCtxHandler = handler;
        }, 0);
    }

    _hideGroupContextMenu() {
        this._clearMenuAnchor();
        document.getElementById('groupContextMenu').style.display = 'none';
        this._hideGroupMoveMenu();
        if (this._groupCtxHandler) {
            window.removeEventListener('pointerdown', this._groupCtxHandler, true);
            this._groupCtxHandler = null;
        }
    }

    // Full group order: saved order + unsaved groups in their current
    // render position (the old adjacent-swap sort, hoisted for reuse).
    _sessionGroupFullOrder() {
        const order = this._loadGroupOrder();
        return this._getGroupNames().slice().sort((a, b) => {
            const ia = order.indexOf(a);
            const ib = order.indexOf(b);
            if (ia !== -1 && ib !== -1) return ia - ib;
            if (ia !== -1) return -1;
            if (ib !== -1) return 1;
            if (a === '' && b === '') return 0;
            if (a === '') return 1;
            if (b === '') return -1;
            return a.localeCompare(b);
        });
    }

    // "Move…" submenu (the devices.js dialect): Top / Bottom / After
    // <group> — one hop to any position, every other group listed.
    showGroupMoveMenu() {
        const ctxMenu = document.getElementById('groupContextMenu');
        const menu = document.getElementById('groupMoveMenu');
        if (!ctxMenu || !menu) return;
        const groupName = this._contextGroupName;
        if (groupName === undefined) return;
        const rect = ctxMenu.getBoundingClientRect();
        const display = (g) => g || this._sessionT('default_group');
        let html = `<div class="ctx-item" data-act="group-move-pos" data-icon-key="move-pos-top" data-arg-pos="top">${this._sessionTHtml('group_move_top')}</div>`
            + `<div class="ctx-item" data-act="group-move-pos" data-icon-key="move-pos-bottom" data-arg-pos="bottom">${this._sessionTHtml('group_move_bottom')}</div>`;
        const others = this._sessionGroupFullOrder().filter(g => g !== groupName);
        if (others.length) html += '<div class="ctx-divider"></div>';
        for (const g of others) {
            const label = this._sessionT('group_move_after', { name: display(g) });
            html += `<div class="ctx-item" data-act="group-move-pos" data-icon-key="move-pos-after" data-arg-pos="${this.escAttr('after:' + g)}">${this.escHtml(label)}</div>`;
        }
        menu.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(html);
        this._hydrateContextMenuIcons?.(menu, ['commonContextIcons']);
        this._positionSubmenu(menu, rect);
    }

    _hideGroupMoveMenu() {
        const menu = document.getElementById('groupMoveMenu');
        if (menu) menu.style.display = 'none';
    }

    _moveGroupToPosition(pos) {
        this._hideGroupMoveMenu();
        this._hideGroupContextMenu();
        const groupName = this._contextGroupName;
        if (groupName === undefined || !pos) return;
        const fullOrder = this._sessionGroupFullOrder();
        const idx = fullOrder.indexOf(groupName);
        if (idx === -1) return;
        fullOrder.splice(idx, 1);
        if (pos === 'top') fullOrder.unshift(groupName);
        else if (pos === 'bottom') fullOrder.push(groupName);
        else if (pos.startsWith('after:')) {
            const anchor = pos.slice(6);
            const ai = fullOrder.indexOf(anchor);
            fullOrder.splice(ai >= 0 ? ai + 1 : fullOrder.length, 0, groupName);
        } else return;
        this._saveGroupOrder(fullOrder);
        this.renderSessionList();
    }

    async renameGroup() {
        this._hideGroupContextMenu();
        const oldGroup = this._contextGroupName;
        if (oldGroup === undefined) return;
        const displayName = oldGroup || this._sessionT('default_group');
        const newName = await this.showPrompt(this._sessionT('group_rename_title'), this._sessionT('group_rename_prompt', { name: displayName }), { defaultValue: oldGroup });
        if (newName === null) return;
        const trimmed = newName.trim();
        // The server's bound on the group name (issue #16 W2-07), checked here
        // so a too-long name is refused before the first row is moved.
        if (Array.from(trimmed).length > 256) {
            this.showMessage(this._sessionT('error_title'), this._sessionT('group_name_too_long', { max: 256 }), 'error');
            return;
        }
        // Move all sessions in this group to the new group name
        const sessionsInGroup = this.sessions.filter(s => (s.group_name || '') === oldGroup);
        try {
            for (const s of sessionsInGroup) {
                await this.api('PATCH', '/api/v1/terminal/sessions/' + s.id, { group_name: trimmed });
            }
            await this.fetchSessions();
        } catch (e) {
            console.error('renameGroup:', e);
            this.showMessage(this._sessionT('error_title'), this._sessionT('group_rename_failed', { message: e.message }), 'error');
        }
    }

    async deleteGroup() {
        this._hideGroupContextMenu();
        const groupName = this._contextGroupName;
        if (groupName === undefined) return;
        const displayName = groupName || this._sessionT('default_group');
        if (groupName === '') {
            this.showMessage(this._sessionT('error_title'), this._sessionT('group_delete_default_forbidden'), 'error');
            return;
        }
        if (!await this.showConfirm(this._sessionT('group_delete_title'), this._sessionT('group_delete_confirm', { name: displayName }))) return;
        const sessionsInGroup = this.sessions.filter(s => (s.group_name || '') === groupName);
        try {
            for (const s of sessionsInGroup) {
                await this.api('PATCH', '/api/v1/terminal/sessions/' + s.id, { group_name: '' });
            }
            await this.fetchSessions();
        } catch (e) {
            console.error('deleteGroup:', e);
            this.showMessage(this._sessionT('error_title'), this._sessionT('group_delete_failed', { message: e.message }), 'error');
        }
    }

    // data-act handlers for sessions.js-rendered markup (group headers,
    // session rows, context menus). Registered from app.js
    // _dataActTables(); the drag-handle guard keeps the nearest-match rule
    // from falling through to the parent session-item actions.
    _dataActSessions() {
        return {
            click: {
                'retry-cached-sync': (el, ev) => {
                    ev.stopPropagation();
                    this._retryCachedSync(el.getAttribute('data-arg-device-id') || '');
                },
                'group-header': (el) => this.toggleGroup(el.getAttribute('data-arg-name')),
                'clear-session-search': () => this._clearSessionSearch(true),
                'toggle-session-device-filter': () => this.toggleSessionDeviceFilterMenu(),
                'select-session-device-filter': (el) => this.setSessionDeviceFilter(el.getAttribute('data-arg-device-id') || ''),
                'session-item': (el) => {
                    const sid = el.getAttribute('data-arg-id');
                    this._clearSessionSearch();
                    this.connectTerminal(sid);
                },
                // Collapsed download indicator: expand the task's detail —
                // NOT a session switch (the row's own click never fires; the
                // delegation walks up from the button to the nearest
                // [data-act]).
                'session-download-open': (el) => {
                    const task = this._downloadTasks && this._downloadTasks.get(el.getAttribute('data-arg-id'));
                    if (task) this._showDownloadTaskModal(task);
                },
                'session-unverified-info': (el) => {
                    const id = el.getAttribute('data-arg-id');
                    const reason = el.getAttribute('data-arg-reason') || '';
                    const session = this.sessions.find(s => s.id === id);
                    const name = session ? this._sessionBaseName(session) : '';
                    this.showUnverifiedNameDialog('session', reason, name).then(choice => {
                        if (choice === 'confirm' && name) this._submitSessionRename(id, name);
                    });
                },
                'ctx-rename-session': (el, event) => {
                    const rect = el.getBoundingClientRect();
                    this.closeNavDropdown?.();
                    return this.renameSession({
                        x: event?.detail ? event.clientX : rect.left,
                        y: event?.detail ? event.clientY : rect.bottom,
                    });
                },
                'ctx-toggle-pending': (_, event) => {
                    this.closeNavDropdown?.();
                    return this._toggleSessionPending(this.contextSessionId, event?.detail === 0);
                },
                'ctx-new-session-same-device': (el, event) => {
                    const rect = el.getBoundingClientRect();
                    const anchor = { x: event.clientX || rect.left, y: event.clientY || rect.top };
                    this.closeNavDropdown?.();
                    void this.createSessionOnDeviceOf(this.contextSessionId, anchor);
                },
                'ctx-new-agent-submenu': (el) => {
                    const devId = el.getAttribute('data-arg-device') || '';
                    this._showCtxAgentSubmenu(devId, el, el.closest('#navDropdown, #contextMenu') || document.getElementById('contextMenu'));
                },
                'ctx-handoff-agent': (el, event) => {
                    const sid = el.getAttribute('data-arg-session') || this.contextSessionId || '';
                    const devId = el.getAttribute('data-arg-device')
                        || (this.sessions || []).find(s => s && s.id === sid)?.device_id || '';
                    if (devId && sid) {
                        this._showCtxAgentSubmenu(
                            devId,
                            el,
                            el.closest('#navDropdown, #contextMenu') || document.getElementById('contextMenu'),
                            { handoffSessionId: sid },
                        );
                        return;
                    }
                    const rect = el.getBoundingClientRect();
                    const anchor = { x: event?.clientX || rect.left, y: event?.clientY || rect.top };
                    this.hideContextMenu();
                    this.closeNavDropdown?.();
                    if (sid) void this.handoffAgentSession?.(sid, anchor);
                },
                'ctx-open-in-normal-view': () => {
                    this.closeNavDropdown?.();
                    return this.openSessionInNormalView();
                },
                'ctx-open-in-split-view': () => {
                    this.hideContextMenu();
                    this.closeNavDropdown?.();
                    if (this.contextSessionId) return this._openSplitView(this.contextSessionId);
                },
                'ctx-ask-osan': () => {
                    const sid = this.contextSessionId;
                    this.hideContextMenu();
                    this.closeNavDropdown?.();
                    if (sid) return this.openAgentForSession?.(sid);
                },
                'ctx-session-grant-osan': () => {
                    const sid = this.contextSessionId;
                    this.hideContextMenu();
                    this.closeNavDropdown?.();
                    if (!sid) return;
                    const listed = (this.sessions || []).find(s => s && s.id === sid);
                    const sess = this._sessionWithMetadata?.(listed) || listed;
                    const name = sess && typeof this._sessionDisplayName === 'function'
                        ? this._sessionDisplayName(sess)
                        : (sess?.name || sid);
                    const devName = sess?.device_id
                        ? (typeof this._deviceDisplayName === 'function' ? this._deviceDisplayName(sess.device_id) : '')
                        : '';
                    return this.openAgentGrantTargetDialog?.({
                        kind: 'session',
                        id: sid,
                        name,
                        deviceId: sess?.device_id || '',
                        deviceName: devName,
                    });
                },
                'ctx-move-to-group': (el, event) => this.showMoveToGroupMenu({
                    keyboard: event?.detail === 0,
                    anchorMenu: el.closest('#navDropdown, #contextMenu') || document.getElementById('contextMenu'),
                    trigger: el,
                }),
                'ctx-detach': () => {
                    this.closeNavDropdown?.();
                    return this.detachSession();
                },
                'ctx-close-session': () => {
                    this.closeNavDropdown?.();
                    return this.closeSessionConfirm();
                },
                'ctx-delete-session': () => {
                    this.closeNavDropdown?.();
                    return this.deleteSessionConfirm();
                },
                'ctx-locate-device': el => {
                    this.closeNavDropdown?.();
                    return this._locateSessionDevice(el.dataset.argDevice);
                },
                'ctx-session-info': () => this.showSessionInfo(),
                'ctx-toggle-acp-keep-alive': () => {
                    this.closeNavDropdown?.();
                    void this.toggleAcpSessionKeepAlive(this.contextSessionId);
                },
                'ctx-session-colors': el => this._showSessionColorMenu(el),
                'move-to-group': (el, event) => {
                    this.closeNavDropdown?.();
                    return this.moveContextSessionToGroup(el.getAttribute('data-arg-name'), event?.detail === 0);
                },
                'move-to-new-group': (_, event) => {
                    this.closeNavDropdown?.();
                    return this.moveContextSessionToNewGroup(event?.detail === 0);
                },
                // group-move-up/down, group-rename, group-delete are shared
                // with body.html's static menu — registered in _dataActBody.
            },
            contextmenu: {
                'group-header': (el, ev) => {
                    ev.preventDefault();
                    this.showGroupContextMenu(el.getAttribute('data-arg-group'), ev.clientX, ev.clientY, el);
                },
                'session-item': (el, ev) => {
                    ev.preventDefault();
                    this.showContextMenu(el.getAttribute('data-arg-id'), ev.clientX, ev.clientY, el);
                },
                'drag-handle': (el, ev) => { ev.preventDefault(); ev.stopPropagation(); },
            },
            mousedown: {
                'drag-handle': (el, ev) => ev.stopPropagation(),
            },
            touchstart: {
                'session-item': (el, ev) => this._startLongPress(ev, el.getAttribute('data-arg-id'), el),
                'group-header': (el, ev) => this._startGroupLongPress(ev, el),
                'drag-handle': (el, ev) => ev.stopPropagation(),
            },
            touchmove: {
                'session-item': () => this._cancelLongPress(),
                'group-header': () => this._cancelGroupLongPress(),
            },
            touchend: {
                'session-item': () => this._cancelLongPress(),
                'group-header': () => this._cancelGroupLongPress(),
            },
        };
    }
