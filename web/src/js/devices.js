    openTerminalForDevice(deviceId, anchor, sessionKind = 'acp') {
        const origin = this._splitView?.sessionSlot;
        this.switchTab('sessions');
        return this.openNewSessionDialog(deviceId, { anchor, origin, sessionKind });
    }

    openAgentResources(deviceId, agentId = 'codex', cwd = '', initial = 'skills') {
        const t = key => this._deviceT('ar_' + key);
        const el = (parent, tag, cls = '', label = '') => {
            const node = document.createElement(tag);
            node.className = cls;
            node.textContent = label;
            parent.appendChild(node);
            return node;
        };
        const button = (parent, label, fn, cls = '') => {
            const b = el(parent, 'button', 'modal-btn ' + cls, label);
            b.type = 'button';
            b.onclick = fn;
            return b;
        };
        const overlay = el(document.body, 'div', 'modal-overlay ar-overlay');
        const panel = el(overlay, 'div', 'modal-content ar-panel');
        panel.setAttribute('role', 'dialog');
        panel.setAttribute('aria-modal', 'true');
        panel.setAttribute('aria-label', t('title'));
        const header = el(panel, 'div', 'ar-line');
        el(header, 'strong', 'ar-grow', t('title'));
        let kind = initial, groups = [], editing = false, busy = false;
        const close = () => {
            if (editing) { if (!busy) render(); return; }
            unregister?.();
            untrap?.();
            overlay.remove();
        };
        button(header, '×', close).setAttribute('aria-label', t('close'));
        const unregister = this._registerPopupEscape?.(overlay, close);
        const untrap = this._trapModalFocus?.(overlay);
        if (!unregister) overlay.onkeydown = e => { if (e.key === 'Escape') close(); };
        const controls = el(panel, 'div', 'ar-controls');
        const row = el(controls, 'div', 'ar-line');
        const agent = el(row, 'select', 'ar-grow');
        agent.setAttribute('aria-label', 'Agent');
        for (const [id, label] of Object.entries({ codex: 'Codex', claude: 'Claude Code', antigravity: 'Antigravity', opencode: 'OpenCode', pi: 'Pi', qoder: 'Qoder' })) {
            el(agent, 'option', '', label).value = id;
        }
        agent.value = agentId;
        if (!agent.value) agent.value = 'codex';
        const scope = el(row, 'select');
        scope.setAttribute('aria-label', t('scope'));
        for (const id of ['all', 'global', 'project']) el(scope, 'option', '', t(id)).value = id;
        const project = el(controls, 'div', 'ar-line');
        const path = el(project, 'input', 'ar-grow');
        path.placeholder = t('path');
        path.setAttribute('aria-label', t('path'));
        path.value = cwd === '~' ? '' : cwd;
        button(project, t('refresh'), () => load());
        const tabs = el(controls, 'div', 'ar-line');
        const tabButtons = ['skills', 'mcp'].map(id => button(tabs, id === 'skills' ? 'Skills' : 'MCP', () => {
            kind = id;
            load();
        }, 'ar-grow'));
        const filter = el(tabs, 'input', 'ar-grow');
        filter.placeholder = t('filter');
        filter.setAttribute('aria-label', t('filter'));
        const notice = el(panel, 'div', 'ar-note');
        notice.setAttribute('role', 'status');
        const body = el(panel, 'div', 'ar-body');
        const footer = el(panel, 'div', 'ar-line ar-footer');
        let loadedPath = '';
        const request = async fields => {
            const target = this._deviceViewerTarget(deviceId);
            if (!target) throw new Error(t('offline'));
            const page = await this._requestDeviceCatalog(target, {
                op: 'agent_resources', request: { agent: agent.value, cwd: loadedPath, kind, ...fields },
            });
            if (!page?.agent_resources) throw new Error(t('upgrade'));
            if (page.agent_resources.error) throw new Error(page.agent_resources.error);
            return page.agent_resources;
        };
        const run = async fn => {
            if (busy) return;
            busy = true;
            notice.textContent = t('working');
            for (const box of [controls, body, footer]) box.inert = true;
            try { await fn(); }
            catch (e) { notice.textContent = e.message || String(e); }
            finally {
                busy = false;
                for (const box of [controls, body, footer]) box.inert = false;
            }
        };
        const reload = async msg => {
            groups = [];
            loadedPath = scope.value === 'global' ? '' : path.value.trim();
            render();
            notice.textContent = t('working');
            groups = (await request({ action: 'list' })).groups;
            render(msg);
        };
        const load = () => run(() => reload());
        agent.onchange = load;
        scope.onchange = () => { project.hidden = scope.value === 'global'; load(); };
        path.onkeydown = e => { if (e.key === 'Enter') load(); };
        path.oninput = () => { groups = []; render(t('refreshHint')); };
        filter.oninput = () => render();
        const edit = (group, title) => {
            editing = true;
            controls.hidden = true;
            notice.textContent = '';
            body.replaceChildren();
            footer.replaceChildren();
            el(body, 'strong', '', title);
            el(body, 'div', 'ar-muted', group.source);
            button(footer, t('back'), () => render());
        };
        const field = (label, value = '', tag = 'input') => {
            const wrap = el(body, 'label', 'ar-field', label);
            const input = el(wrap, tag);
            input.value = value;
            input.spellcheck = false;
            input.autocomplete = 'off';
            return input;
        };
        const template = remote => {
            if (agent.value === 'opencode') return remote ? {type:'remote', url:'https://example.org/mcp'} : {type:'local', command:['','']};
            if (remote) {
                if (agent.value === 'antigravity') return {serverUrl:'https://example.org/mcp'};
                if (['claude','qoder'].includes(agent.value)) return {type:'http', url:'https://example.org/mcp'};
                return {url:'https://example.org/mcp'};
            }
            return {command:'', args:[]};
        };
        const editor = (g, item, install = false) => run(async () => {
            const skill = kind === 'skills';
            const base = {source:g.source, name:item?.name, revision:item?.revision};
            const data = item ? await request({...base, action:'read'}) : {};
            edit(g, item?.name || t(install ? 'install' : 'create'));
            const name = item ? null : field(t('name'));
            let origin, subdir, text;
            if (install) {
                origin = field(t('origin'));
                subdir = field(t('subdir'));
                el(body, 'div', 'ar-muted', t('trusted'));
            } else if (skill) {
                text = field('SKILL.md', data.content ?? '---\nname: \ndescription: \n---\n', 'textarea');
                text.readOnly = !!item?.readonly;
            } else {
                if (!item) {
                    const examples = el(body, 'div', 'ar-line');
                    for (const remote of [false, true]) button(examples, remote ? 'HTTP' : 'stdio', () => {
                        text.value = JSON.stringify(template(remote), null, 2);
                    });
                }
                text = field(t('json'), JSON.stringify(data.config ?? template(false), null, 2), 'textarea');
                el(body, 'div', 'ar-muted', t('hidden'));
            }
            if (item?.readonly) return;
            button(footer, t(install ? 'install' : 'save'), () => run(async () => {
                const req = {...base, action: install ? 'install' : item ? 'save' : 'create', name: item?.name || name.value.trim()};
                if (install) Object.assign(req, {origin:origin.value.trim(), subdir:subdir.value.trim()});
                else if (skill) Object.assign(req, {content:text.value, revision:data.revision});
                else {
                    try { req.config = JSON.parse(text.value); } catch { throw new Error(t('invalid')); }
                }
                await request(req);
                filter.value = '';
                await reload(t('saved'));
            }), 'primary');
        });
        const act = (g, item, action) => {
            const test = action === 'test';
            const proceed = () => run(async () => {
                const result = await request({source:g.source, name:item.name, revision:item.revision, action});
                if (test) {
                    item.health = result.tools + ' ' + t('tools') + ' · ' + result.ms + ' ms';
                    render(item.name + ' · ' + item.health);
                } else await reload(result.backup ? t('backup') + ' ' + result.backup : t('saved'));
            });
            if (action !== 'delete' && !test) return proceed();
            const ask = (details) => {
                edit(g, item.name);
                el(body, 'p', '', t(test ? 'testWarning' : kind === 'skills' ? 'removeSkill' : 'removeMcp'));
                if (details) {
                    el(body, 'pre', 'ar-preview', JSON.stringify(details.config, null, 2));
                    el(body, 'p', 'ar-muted', t('configWarning'));
                }
                button(footer, t(action), proceed, test ? 'primary' : 'danger');
            };
            if (test) return run(async () => ask(await request({source:g.source, name:item.name, revision:item.revision, action:'read'})));
            ask();
        };
        const render = msg => {
            editing = false;
            controls.hidden = false;
            tabButtons.forEach((b,i) => {
                const active = i === (kind === 'skills' ? 0 : 1);
                b.classList.toggle('primary', active);
                b.setAttribute('aria-pressed', String(active));
            });
            notice.textContent = msg || t('hint');
            body.replaceChildren();
            footer.replaceChildren();
            button(footer, t('refresh'), () => load());
            button(footer, t('close'), close, 'primary');
            const visible = groups.filter(g => scope.value === 'all' || g.project === (scope.value === 'project'));
            if (!visible.length && scope.value === 'project') el(body, 'p', '', t('choose'));
            const counts = new Map();
            for (const group of groups) for (const item of group.items) {
                const key = item.title || item.name;
                counts.set(key, (counts.get(key) || 0) + 1);
            }
            for (const g of visible) {
                const section = el(body, 'section', 'ar-group');
                const head = el(section, 'div', 'ar-line');
                el(head, 'strong', 'ar-grow', t(g.project ? 'project' : 'global') + ' · ' + g.items.length);
                if (!g.issue) {
                    if (kind === 'skills') button(head, t('install'), () => editor(g, null, true));
                    button(head, '+ ' + t('create'), () => editor(g, null));
                }
                el(section, 'div', 'ar-muted', g.source);
                if (g.issue) { el(section, 'p', '', g.issue); continue; }
                const matches = g.items.filter(it => [it.name,it.title,it.description].join(' ').toLowerCase().includes(filter.value.trim().toLowerCase()));
                if (!matches.length) el(section, 'p', 'ar-muted', t('empty'));
                for (const it of matches) {
                    const card = el(section, 'div', 'ar-item');
                    const line = el(card, 'div', 'ar-line');
                    const title = it.title || it.name;
                    el(line, 'strong', 'ar-grow', title + (title === it.name ? '' : ' · ' + it.name));
                    if (counts.get(title) > 1) el(line, 'span', 'ar-muted', t('duplicate'));
                    el(line, 'span', it.enabled ? 'ar-active' : 'ar-muted', [it.transport,t(it.enabled ? 'enabled' : 'disabled')].filter(Boolean).join(' · '));
                    if (it.issue || it.description || it.health) el(card, 'div', 'ar-muted', it.issue || it.description || it.health);
                    const actions = el(card, 'div', 'ar-line');
                    if (it.issue) continue;
                    button(actions, t(it.readonly ? 'view' : 'edit'), () => editor(g,it));
                    if (it.readonly) continue;
                    if (kind === 'mcp' && it.enabled) button(actions, t('test'), () => act(g,it,'test'));
                    for (const action of [it.enabled ? 'disable' : 'enable','delete']) button(actions, t(action), () => act(g,it,action));
                }
            }
        };
        agent.focus();
        return load();
    }

    // --- Registered device management (Devices tab) ---
    _deviceT(key, vars = {}) {
        const mod = globalThis.__omtI18n;
        return mod ? mod.omtModuleT(this, key, vars) : key;
    }

    // ------------------------------------------------------------------
    // Device UI prefs (groups, order, collapse) in the server-synced
    // `device_ui` user pref — one client-owned JSON document, same contract
    // as session_order/group_order (omts never interprets it). localStorage
    // `terminalDeviceUi` is the cold-start cache; the pending-marker
    // protocol mirrors sessions.js _syncUserPref (optimistic marker
    // survives failed PUTs incl. 401; pending wins over the server copy
    // when seeding).
    //
    // DISPLAY-ONLY BY DESIGN: only fields a compromised omts may lie about
    // with cosmetic damage belong here. p2pOff used to ride along and was
    // moved out (terminal.js getP2pDisabledDevices) — a P2P force-off is a
    // channel-security decision, not cosmetics; it is local-only now and
    // this normalizer deliberately DROPS the field so a stale roamed copy
    // cannot re-enter the document through a save.
    // ------------------------------------------------------------------
    _normalizeDeviceUi(raw) {
        const uniq = (v) => {
            if (!Array.isArray(v)) return [];
            const seen = new Set();
            return v.filter((x) => typeof x === 'string' && !seen.has(x) && seen.add(x));
        };
        const groups = {};
        if (raw && typeof raw === 'object' && raw.deviceGroups && typeof raw.deviceGroups === 'object') {
            for (const [id, g] of Object.entries(raw.deviceGroups)) {
                if (typeof id === 'string' && typeof g === 'string') groups[id] = g;
            }
        }
        return {
            deviceOrder: uniq(raw && raw.deviceOrder),
            deviceGroups: groups,
            groupOrder: uniq(raw && raw.groupOrder),
            collapsed: uniq(raw && raw.collapsed),
        };
    }

    _deviceUiPrefs() {
        if (this._deviceUi) return this._deviceUi;
        let parsed = null;
        try { parsed = JSON.parse(localStorage.getItem('terminalDeviceUi') || 'null'); } catch { parsed = null; }
        this._deviceUi = this._normalizeDeviceUi(parsed);
        return this._deviceUi;
    }

    _updateDeviceUiPrefs(patch) {
        this._deviceUi = this._normalizeDeviceUi({ ...this._deviceUiPrefs(), ...patch });
        try { localStorage.setItem('terminalDeviceUi', JSON.stringify(this._deviceUi)); } catch { /* optional storage */ }
        if (this._usesLocalWorkspaceLayout?.()) return;
        // Refresh the pending marker with THIS edit — the debounced PUT reads
        // the marker, so a second edit inside the debounce window must land
        // there too or it never reaches the server.
        try { globalThis.localStorage?.setItem('omt_pref_sync_pending_device_ui', JSON.stringify(this._deviceUi)); } catch { /* optional storage */ }
        this._syncDeviceUiPref();
    }

    _syncDeviceUiPref(opts = {}) {
        if (this._usesLocalWorkspaceLayout?.()) return;
        const key = 'device_ui';
        const marker = `omt_pref_sync_pending_${key}`;
        let snapshot = null;
        if (opts.keepMarker) {
            // Retry path from sessions.js _syncPrefsFromServer: ship exactly
            // what the marker holds. Rewriting it from this tab's memoized
            // (possibly older) document would roll back a sibling tab's edit
            // that only ever reached the marker (codex #2).
            try { snapshot = globalThis.localStorage?.getItem(marker) || null; } catch { snapshot = null; }
        } else {
            try {
                // The freshest in-memory document wins (the marker was refreshed
                // by _updateDeviceUiPrefs). On a cold-start retry nothing has
                // read the pref yet — fall back to the localStorage cache, which
                // holds the same document the surviving marker does.
                snapshot = JSON.stringify(this._deviceUi || this._deviceUiPrefs());
            } catch { return; }
        }
        if (!snapshot) return;
        // user_prefs values are capped at 64KiB server-side (UTF-8 bytes, not
        // JS chars); a pathological device count would 413 every PUT — keep
        // the local state, skip sync.
        let byteLength = 0;
        try { byteLength = new TextEncoder().encode(snapshot).byteLength; } catch { byteLength = snapshot.length; }
        if (byteLength > 60000) {
            console.warn('device_ui pref exceeds sync budget; keeping local only');
            return;
        }
        try { globalThis.localStorage?.setItem(marker, snapshot); } catch { /* optional storage */ }
        this._prefSyncTimers = this._prefSyncTimers || {};
        clearTimeout(this._prefSyncTimers[key]);
        this._prefSyncTimers[key] = setTimeout(() => {
            if (this._usesLocalWorkspaceLayout?.()) return;
            let payload = null;
            try {
                const raw = globalThis.localStorage?.getItem(marker);
                payload = raw ? JSON.parse(raw) : null;
            } catch { /* fall through with null */ }
            if (!payload || typeof payload !== 'object') return;
            const sent = JSON.stringify(payload);
            // PUT departure bumps the seed generation (sessions.js
            // _syncPrefsFromServer): an in-flight re-seed GET must not apply
            // its pre-PUT snapshot over this write (codex #1).
            this._prefSyncSeq = (this._prefSyncSeq || 0) + 1;
            this.api('PUT', `/api/v1/user/prefs/${key}`, { value: sent })
                .then((resp) => {
                    // api() resolves undefined on 401 (login modal): the PUT
                    // did NOT persist, so the marker must survive retry.
                    if (resp === undefined) return;
                    let current = null;
                    try { current = globalThis.localStorage?.getItem(marker); } catch { /* optional storage */ }
                    if (current === sent) {
                        try { globalThis.localStorage?.removeItem(marker); } catch { /* optional storage */ }
                    }
                })
                .catch(() => {});
        }, 800);
    }

    // ------------------------------------------------------------------
    // Per-device clipboard-file paste. Lives in its OWN user-pref key
    // (`device_paste_file_off`, a plain deviceId array) rather than inside
    // the device_ui document: an older omta rewrite of device_ui goes
    // through ITS whitelist and would silently drop fields it does not
    // know, so anything embedded there can be wiped by any stale open tab
    // editing device groups. Same sync contract as session_order:
    // localStorage `terminalDevicePasteFileOff` is the cold-start cache,
    // `omt_pref_sync_pending_device_paste_file_off` the retry marker, and
    // _syncUserPref does the debounced PUT.
    // File paste is ON BY DEFAULT for capable devices (the confirm dialog
    // before every upload is the consent point), so the list stores the
    // DEVIATION: a device id IN the list = user turned it OFF. The legacy
    // image-paste opt-in list (`device_paste_image_on`) needed no migration
    // — its members were enabled, and enabled is the default here too.
    // ------------------------------------------------------------------
    _pasteFileOffDevices() {
        if (this._pasteFileOff) return this._pasteFileOff;
        let parsed = null;
        try { parsed = JSON.parse(localStorage.getItem('terminalDevicePasteFileOff') || 'null'); } catch { parsed = null; }
        const uniq = [];
        if (Array.isArray(parsed)) {
            const seen = new Set();
            for (const v of parsed) {
                if (typeof v === 'string' && !seen.has(v) && seen.add(v)) uniq.push(v);
            }
        }
        this._pasteFileOff = uniq;
        return this._pasteFileOff;
    }

    _updatePasteFileOffDevices(list) {
        this._pasteFileOff = list;
        try { localStorage.setItem('terminalDevicePasteFileOff', JSON.stringify(list)); } catch { /* optional storage */ }
        this._syncUserPref('device_paste_file_off', list);
    }

    // Enabled = device's omtc can host the drop dir (file_paste_dir op,
    // omtc 3.50.0+) AND the user has not turned the device off. Unknown
    // devices stay OFF (injection never happens by accident).
    _pasteFileEnabledForDevice(deviceId) {
        if (!deviceId) return false;
        const d = (this.allDevices || []).find((x) => x && x.id === deviceId);
        if (!d || !this._deviceSupportsPasteImage(d)) return false;
        return !this._pasteFileOffDevices().includes(deviceId);
    }

    async fetchAllDevices() {
        if (this._mobilePaused) return;
        try {
            const data = await this.api('GET', '/api/v1/devices');
            if (!Array.isArray(data?.devices)) return;
            this.allDevices = data.devices;
            this.devices = this.allDevices;
            if (this._untrustedCatalogDeviceIds?.size || this._catalogNeedsAuthorization?.size) {
                const liveIds = new Set(this.allDevices.map(d => d?.id).filter(Boolean));
                let pruned = false;
                for (const id of this._catalogNeedsAuthorization || []) {
                    if (!liveIds.has(id)) this._catalogNeedsAuthorization.delete(id);
                }
                for (const id of this._untrustedCatalogDeviceIds || []) {
                    if (!liveIds.has(id)) {
                        this._untrustedCatalogDeviceIds.delete(id);
                        pruned = true;
                    }
                }
                if (pruned) this.renderSessionList?.();
            }
            await this._seedDeviceSignedNames(this.allDevices.filter(row => !row._cachedAt));
            this.renderDeviceList();
        } catch (e) {
            console.error('fetchAllDevices:', e);
        }
    }

    _signedNameEntryFromDevice(d) {
        const meta = d && d.signed_name;
        if (!meta || meta.rev == null || !meta.sig_b64) return null;
        try {
            const sig = Uint8Array.from(atob(meta.sig_b64), c => c.charCodeAt(0));
            return {
                scope: 'device',
                scope_id: d.id,
                wire_scope_id: d.wire_id || d.id,
                field: 'name',
                value: new TextEncoder().encode(meta.value || ''),
                rev: meta.rev,
                issued_at: meta.issued_at || 0,
                signer_fp: meta.signer_fp || '',
                sig,
            };
        } catch (e) {
            console.warn('signed_name: failed to decode signature:', e);
            return null;
        }
    }

    async _verifySignedMetaEntry(e) {
        const pk = this._tofuPubkey && await this._tofuPubkey(e.signer_fp);
        if (!pk) return { ok: false, reason: 'no_tofu' };
        const sm = (typeof window !== 'undefined' && window.__omtSignedMeta) || null;
        if (!sm || typeof sm.verifyEntry !== 'function') return { ok: false, reason: 'verify_unavailable' };
        try {
            const ok = await sm.verifyEntry(
                pk, e.scope, e.wire_scope_id || e.scope_id, e.field, e.value,
                BigInt(e.rev), BigInt(e.issued_at), e.sig,
            );
            return ok ? { ok: true } : { ok: false, reason: 'bad_sig' };
        } catch { return { ok: false, reason: 'bad_sig' }; }
    }

    async _seedDeviceSignedNames(devices) {
        const cache = this._signedMetaCache;
        if (!cache || typeof cache.seedRecord !== 'function') return;
        for (const d of (devices || [])) {
            const meta = d.signed_name;
            if (!meta || meta.rev == null) continue;

            const entry = this._signedNameEntryFromDevice(d);
            if (entry && typeof cache.ingest === 'function') {
                try {
                    await cache.ingest([entry], {
                        verify: async (e) => await this._verifySignedMetaEntry(e),
                    });
                    continue;
                } catch (e) {
                    console.warn('signed_name: failed to verify listed metadata:', e);
                }
            }

            cache.seedRecord({
                scope: 'device',
                scope_id: d.id,
                field: 'name',
                value: meta.value || '',
                rev: meta.rev,
                signer_fp: meta.signer_fp || '',
                state: 'unverified',
                reason: entry ? 'verify_unavailable' : 'bad_sig',
            });
        }
        // record_missing guard (#178): a device name we have VERIFIED before
        // (persisted max_rev floor) arriving with NO record was silently
        // renamed server-side — flag it. Never signs; the badge clears only
        // via an explicit user action.
        if (typeof cache.hasVerifiedHistory === 'function') {
            for (const d of (devices || [])) {
                if (d.signed_name) continue;
                if (await cache.hasVerifiedHistory('device', d.id, 'name')) {
                    cache.seedRecord({
                        scope: 'device',
                        scope_id: d.id,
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

    async _refreshDeviceSignedNameRev(id) {
        try {
            const data = await this.api('GET', '/api/v1/devices');
            const devices = data.devices || [];
            await this._seedDeviceSignedNames(devices);
            return devices.find(d => d.id === id)?.signed_name?.rev ?? null;
        } catch (e) {
            console.warn('renameDevice: failed to refresh signed-name rev:', e);
            return null;
        }
    }

    async _buildDeviceRenameIntent(id, trimmed) {
        if (!this.isRenameIntentReady || !this.isRenameIntentReady()) return null;
        await this._refreshDeviceSignedNameRev(id);
        const cached = this._signedMetaCache && this._signedMetaCache.lookup('device', id, 'name');
        const priorRev = cached ? cached.rev : 0;
        const device = (this.allDevices || []).find(x => x.id === id)
            || (this.devices || []).find(x => x.id === id);
        return await this._buildSignedRenameIntent('device', device?.wire_id || id, trimmed, priorRev);
    }

    async _postDeviceRename(id, trimmed, intent_b64) {
        const body = intent_b64 ? { name: trimmed, intent_b64 } : { name: trimmed };
        return await this.api('POST',
            '/api/v1/user/devices/' + encodeURIComponent(id) + '/rename',
            body);
    }

    _isSignedMetaStaleRevError(e) {
        const raw = e && typeof e === 'object'
            ? [e.rawMessage, e.backendCode, e.message].filter(Boolean).join('\n')
            : String(e || '');
        return (e && e.backendCode === 'stale_revision')
            || /signed_meta rejected|stale_rev/i.test(raw);
    }

    // ------------------------------------------------------------------
    // Device list rendering: single-line rows grouped like the Sessions
    // list (group header + drop tail), with drag-to-reorder/regroup.
    // ------------------------------------------------------------------
    _deviceDisplayNameOf(d) {
        const rec = this._signedMetaCache && this._signedMetaCache.lookup('device', d.id, 'name');
        if (rec && rec.value) return rec.value;
        return d.raw_name || d.name || this._deviceT('devices_unnamed');
    }

    _deviceSignedState(d) {
        const rec = this._signedMetaCache && this._signedMetaCache.lookup('device', d.id, 'name');
        if (!rec) return { value: null, verified: true, reason: null };
        return {
            value: rec.value,
            verified: rec.state === 'verified',
            reason: rec.reason || null,
        };
    }

    _deviceUnverifiedNameTitle(reason) {
        if (reason === 'no_tofu') return this._deviceT('device_name_unverified_no_tofu');
        if (reason === 'bad_sig') return this._deviceT('device_name_unverified_bad_sig');
        if (reason === 'record_missing') return this._deviceT('device_name_unverified_missing');
        return this._deviceT('device_name_unverified');
    }

    // #208 P2P: devices with a live direct channel from THIS browser get the
    // p2p ring + "(p2p)" status. A session rides P2P per (viewer, session);
    // map those sessions back to their device ids.
    _deviceP2pLiveIds() {
        const ids = new Set((this.sessions || [])
            .filter(s => this._p2p && this._p2p.isActive(s.id))
            .map(s => s.device_id));
        if (this._deviceMuxMap) {
            for (const [devId, mux] of this._deviceMuxMap.entries()) {
                const p = mux?.ws?.transportPath;
                if (typeof p === 'string' && p.startsWith('p2p-')) ids.add(devId);
            }
        }
        return ids;
    }

    _directDeviceProfileId(d) {
        if (!d) return null;
        if (d.local_direct_device && d.profile_id) return d.profile_id;
        const profile = this._workspaceProfiles?.find(item => item.id === d.profile_id);
        if (profile?.direct_device) return profile.id;
        if (!d.profile_id && this._shellInfo?.profile?.direct && this._shellInfo.profile.id) {
            return this._shellInfo.profile.id;
        }
        return null;
    }

    _isDirectOnlyDevice(d) {
        if (!d) return false;
        if (d.direct_profile || d.local_direct_device) return true;
        if (!d.profile_id && this._shellInfo?.profile?.direct) return true;
        if (d.profile_id && Array.isArray(this._workspaceProfiles)) {
            const p = this._workspaceProfiles.find(item => item && item.id === d.profile_id);
            if (p?.direct_device) return true;
        }
        return false;
    }

    _primaryAccountGroupName() {
        if (this._shellInfo?.profile?.direct) return '';
        if (this._shellInfo?.profile?.name) return this._shellInfo.profile.name;
        if (this._shellInfo?.mobile_workspace_accounts && this._serverUrl) {
            const legacyName = localStorage.getItem('omt_legacy_profile_name');
            if (legacyName) return legacyName;
        }
        if (this._serverUrl) {
            try { return new URL(this._serverUrl).host; } catch { /* ignore */ }
        }
        return '';
    }

    _defaultDeviceGroup(d) {
        if (!d || this._isDirectOnlyDevice(d)) return '';
        if (d.profile_name) return d.profile_name;
        const workspaceMode = !!(this._shellInfo?.workspace_first
            || this._shellInfo?.multi_profile
            || (this._workspaceProfiles && this._workspaceProfiles.length > 0));
        if (!d.profile_id && workspaceMode) {
            return this._primaryAccountGroupName();
        }
        return '';
    }

    _deviceGroupOf(d, ui = this._deviceUiPrefs()) {
        if (!d) return '';
        return Object.hasOwn(ui.deviceGroups, d.id)
            ? ui.deviceGroups[d.id]
            : this._defaultDeviceGroup(d);
    }

    _deviceGroupOrderSort(a, b, savedGroupOrder) {
        const ia = savedGroupOrder.indexOf(a);
        const ib = savedGroupOrder.indexOf(b);
        if (ia !== -1 && ib !== -1) return ia - ib;
        if (ia !== -1) return -1;
        if (ib !== -1) return 1;
        if (a === '' && b === '') return 0;
        if (a === '') return 1;
        if (b === '') return -1;
        return a.localeCompare(b);
    }

    async addLocalDirectDevice() {
        if (!this._shellInfo?.local_direct_devices) return;
        await this._promptForDirectDevice(this.t('local_direct_add'), async (name, endpoint) => {
            await this._hostInvoke('local_direct_device_add', { name, endpoint });
            await this._loadWorkspaceProfiles();
        });
    }

    async addAccountDirectDevice(profile = null) {
        if (!this._shellInfo?.account_direct_devices || (!profile && (!this._serverUrl || !this._jwtToken))) return;
        await this._promptForDirectDevice(this.t('account_direct_add'), (name, endpoint) => {
            const data = { name, direct_endpoint: endpoint };
            return profile
                ? this._workspaceServerRequest(profile, 'POST', '/api/v1/devices/direct', data)
                : this._serverApi('POST', '/api/v1/devices/direct', data);
        });
    }

    async _promptForDirectDevice(title, save) {
        const name = await this.showPrompt(title, this.t('account_direct_name'));
        if (!name?.trim()) return;
        const address = await this.showPrompt(title, this.t('account_direct_address'));
        if (!address?.trim()) return;
        const fingerprint = await this.showPrompt(title, this.t('account_direct_fingerprint'));
        if (fingerprint == null) return;
        try {
            await save(name.trim(), { address: address.trim(), fingerprint: fingerprint.trim() });
            await this.fetchDevices(false);
            await this.fetchSessions();
            await this.fetchAllDevices();
        } catch (error) {
            this.showMessage(title, error.message, 'error');
        }
    }

    _locateSessionDevice(id) {
        this.hideContextMenu();
        if (!id) return;
        clearTimeout(this._locationTimer);
        this._locationTimer = null;
        this._locatedId = null;
        this._locatingDevice = id;
        this.switchTab('devices');
        if (this._splitView) {
            if (this._splitView.expandedPane) this._splitEndPaneExpansion(this._splitView);
            if (this._splitView.cellPick) this._splitCancelCellPick(this._splitView, false);
            this._splitSetSessionsOpen(this._splitView, true);
        } else if (this.sidebarCollapsed) this.toggleSidebar();
        this.renderDeviceList();
        if (!this._locationTimer) this._locationTimer = setTimeout(() => {
            this._locatingDevice = null;
            this._locationTimer = null;
        }, 10000);
    }

    renderDeviceList() {
        // Skip rebuilds while a pointer/touch drag is in progress — innerHTML
        // would detach the dragged node (same guard as renderSessionList).
        if (this._deviceDragging) return;
        const list = document.getElementById('deviceList');
        if (!list) return;

        const devices = this.allDevices || [];
        const searchInput = document.getElementById('deviceSearchInput');
        const clearSearchBtn = document.getElementById('deviceSearchClear');
        if (clearSearchBtn) clearSearchBtn.hidden = !(searchInput && searchInput.value.trim());
        if (searchInput && !searchInput._omtEscWired) {
            searchInput._omtEscWired = true;
            searchInput.addEventListener('keydown', (event) => {
                if (event.key === 'Escape' && searchInput.value) {
                    event.preventDefault();
                    event.stopPropagation();
                    searchInput.value = '';
                    this.renderDeviceList();
                }
            });
        }
        const authBanners = this._renderSidebarStatusBanners ? this._renderSidebarStatusBanners({ onlyAuth: true }) : '';
        if (devices.length === 0) {
            const hasAccounts = typeof this._addDeviceAccountOptions === 'function'
                ? this._addDeviceAccountOptions().length > 0
                : !!(this._serverUrl && this._jwtToken);
            const bodyKey = (!hasAccounts && typeof this._addDeviceSupportsWorkspaceModes === 'function' && this._addDeviceSupportsWorkspaceModes())
                ? 'devices_empty_guide_body_no_accounts'
                : 'devices_empty_guide_body';
            const existingGuide = list.querySelector('.device-empty-guide');
            const hadBanner = Boolean(list.querySelector('.sidebar-alert-banner'));
            if (!authBanners && !hadBanner && existingGuide && existingGuide.dataset.bodyKey === bodyKey) return;
            list.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(authBanners
                + '<div class="device-empty-guide" data-body-key="' + bodyKey + '">'
                + '<div class="device-empty-guide-title" data-i18n="devices_empty_guide_title">' + this.escHtml(this._deviceT('devices_empty_guide_title')) + '</div>'
                + '<div class="device-empty-guide-body" data-i18n="' + bodyKey + '">' + this.escHtml(this._deviceT(bodyKey)) + '</div>'
                + '<button type="button" class="header-btn action-btn device-empty-guide-cta" data-act="open-add-client">+ <span data-i18n="devices_empty_guide_cta">' + this.escHtml(this._deviceT('devices_empty_guide_cta')) + '</span></button>'
                + '</div>');
            return;
        }

        const query = (document.getElementById('deviceSearchInput')?.value || '').trim().toLowerCase();
        const p2pLiveIds = this._deviceP2pLiveIds();
        // Local per-viewer off-set (terminal.js getP2pDisabledDevices).
        const p2pOffSet = typeof this.getP2pDisabledDevices === 'function'
            ? this.getP2pDisabledDevices()
            : new Set();
        const ui = this._deviceUiPrefs();
        const savedGroupOrder = ui.groupOrder;

        // Group devices by their saved group, falling back to their account
        // group (direct-only devices default to ''). Prototypeless: a group
        // named "constructor" would otherwise hit the inherited property and
        // crash the push below.
        const groups = Object.create(null);
        for (const d of devices) {
            const g = this._deviceGroupOf(d, ui);
            if (!groups[g]) groups[g] = [];
            groups[g].push(d);
        }

        const groupNames = Object.keys(groups).sort((a, b) =>
            this._deviceGroupOrderSort(a, b, savedGroupOrder));

        // Order devices within a group: saved drag order first, then
        // creation order for never-dragged devices (omts lists newest
        // first — same fallback rule as the session list).
        const order = ui.deviceOrder;
        for (const g of groupNames) {
            groups[g].sort((a, b) => {
                const ia = order.indexOf(a.id);
                const ib = order.indexOf(b.id);
                if (ia === -1 && ib === -1) {
                    const ta = Date.parse(a.created_at || '') || 0;
                    const tb = Date.parse(b.created_at || '') || 0;
                    return (ta && tb) ? ta - tb : 0;
                }
                if (ia === -1) return 1;
                if (ib === -1) return -1;
                return ia - ib;
            });
        }

        let html = '';
        for (const g of groupNames) {
            const displayName = g || this._deviceT('default_group');
            // A search hit on the group name surfaces the whole group, and a
            // search temporarily expands collapsed groups (persisted collapse
            // state is untouched).
            const groupMatches = query && displayName.toLowerCase().includes(query);
            // Collapse keys are RAW group names ('' = default), never the
            // translated display label.
            const locating = groups[g].some(d => d.id === this._locatingDevice);
            const collapsed = !locating && !query && ui.collapsed.includes(g);
            const visibleDevices = query
                ? (groupMatches
                    ? groups[g]
                    : groups[g].filter(d => d.id === this._locatingDevice || this._deviceSearchableText(d).includes(query)))
                : groups[g];
            const onlineVisible = this._showOnlineOnlyDevices
                ? visibleDevices.filter(d => d.connected === true || d.id === this._locatingDevice)
                : visibleDevices;
            if ((query || this._showOnlineOnlyDevices) && onlineVisible.length === 0) continue;
            const chevron = collapsed ? '▸' : '▾';
            const addTip = g
                ? this._deviceT('devices_group_add_account', { name: displayName })
                : this._deviceT('devices_group_add_direct');
            html += `<div class="group-header" role="button" tabindex="0" aria-expanded="${!collapsed}" data-group="${this.escAttr(g)}"
                title="${this.escAttr(displayName)}"
                data-act="device-group-header" data-arg-name="${this.escAttr(displayName)}" data-arg-group="${this.escAttr(g)}">
                <span class="group-chevron">${chevron}</span>
                <span class="group-name">${this.escHtml(displayName)}</span>
                <button type="button" class="group-add-btn" data-act="device-group-add" data-arg-group="${this.escAttr(g)}" title="${this.escAttr(addTip)}" aria-label="${this.escAttr(addTip)}">+</button>
                <span class="group-count">${onlineVisible.length}</span>
            </div>`;
            if (collapsed) continue;
            html += onlineVisible.map(d => this._renderDeviceItem(d, g, p2pLiveIds.has(d.id), p2pOffSet.has(d.id))).join('');
            html += `<div class="device-drop-tail" data-group="${this.escAttr(g)}"></div>`;
        }

        // All-collapsed groups still rendered their headers above; the
        // empty-state applies only when NOTHING was emitted (no groups
        // survive the search / online-only filter). The online-only variant
        // names the active filter so "no rows" reads as a filter state,
        // not "no devices".
        const emptyKey = this._showOnlineOnlyDevices && !query ? 'devices_online_empty' : 'devices_no_matches';
        const emptyHtml = '<div class="device-filter-empty">'
            + '<div class="device-filter-empty-text">' + this.escHtml(this._deviceT(emptyKey)) + '</div>'
            + '<button type="button" class="device-filter-clear-btn" data-act="clear-device-filters">' + this.escHtml(this._deviceT('devices_clear_filters')) + '</button>'
            + '</div>';
        list.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(authBanners + (html ? html : emptyHtml));
        if (this._locatingDevice) {
            const id = this._locatingDevice;
            const item = Array.from(list.querySelectorAll('.device-item')).find(row => row.dataset.deviceId === id);
            if (item) {
                item.classList.add('device-located');
                if (!this._locationTimer || this._locatedId !== id) {
                    this._locatedId = id;
                    clearTimeout(this._locationTimer);
                    (window.requestAnimationFrame || setTimeout)(() => {
                        if (this._locatingDevice === id) list.querySelector('.device-located')?.scrollIntoView?.({ block: 'center' });
                    });
                    this._locationTimer = setTimeout(() => {
                        this._locatingDevice = null;
                        this._locationTimer = null;
                        list.querySelector('.device-located')?.classList.remove('device-located');
                    }, 3500);
                }
            }
        }
        this._setupDeviceDragDrop();
        if (!this._deviceTouchDragInstalled && document.getElementById('deviceList')) {
            this._setupDeviceTouchDragDrop();
        }
        this._setupDeviceTooltipPositioning();
        this._setupDeviceKeyboardAccess?.(list);
        this._syncOnlineOnlyButton();
        // Polling rebuilds the list under a reading pointer: re-pin the
        // detail tooltip on the new nodes (same device, same coordinates),
        // or a user about to select text from it watches it vanish mid-read.
        const pinnedId = this._pinnedDeviceTooltipId;
        if (pinnedId) {
            const dot = list.querySelector(`.device-item[data-device-id="${CSS.escape ? CSS.escape(pinnedId) : pinnedId}"] .device-status-dot`);
            if (dot) this._pinDeviceTooltip(dot, { refresh: false });
            else this._pinnedDeviceTooltipId = null;
        }
        this._syncOpenDeviceInfoModal?.();
    }

    _setupDeviceKeyboardAccess(list) {
        if (!list || this._deviceKeyboardAccessList === list) return;
        this._deviceKeyboardAccessList = list;
        list.addEventListener('keydown', (event) => {
            if (event.key !== 'Enter' && event.key !== ' ') return;
            const header = event.target.closest('.group-header');
            if (header && !this._deviceDragging && !event.target.closest('button')) {
                event.preventDefault();
                header.click();
                return;
            }
            const row = event.target.closest('.device-item');
            if (row && !this._deviceDragging && event.target.matches('.device-status-dot, .device-item')) {
                event.preventDefault();
                row.click();
            }
        });
    }

    // Online-only eye (field feedback 2026-09-23): the sessions-tab
    // attached-only dialect applied to the device `connected` flag. Filter
    // state is per-tab and deliberately NOT persisted — connectivity flips
    // constantly, a remembered filter would read as "my device vanished".
    toggleOnlineOnlyDevices() {
        this._showOnlineOnlyDevices = !this._showOnlineOnlyDevices;
        this.renderDeviceList();
    }

    _syncOnlineOnlyButton() {
        const btn = document.getElementById('onlineOnlyBtn');
        if (!btn) return;
        const on = this._showOnlineOnlyDevices === true;
        btn.classList.toggle('active', on);
        btn.setAttribute('aria-pressed', on ? 'true' : 'false');
        const label = this._deviceT(on ? 'show_online_devices_only' : 'show_all_devices');
        btn.setAttribute('title', label);
        btn.setAttribute('aria-label', label);
    }

    _deviceSearchableText(d) {
        const signed = this._deviceSignedState(d);
        const baseName = signed.value || d.raw_name || d.name || this._deviceT('devices_unnamed');
        const accountName = typeof this._defaultDeviceGroup === 'function' ? this._defaultDeviceGroup(d) : '';
        return [
            baseName, d.raw_name, d.name, d.profile_name, accountName, d.id, d.client_os, d.client_version,
            d.registered_ip, d.remote_addr, d.created_at, d.last_seen_at,
        ].filter(Boolean).join(' ').toLowerCase();
    }

    _deviceTooltipHtml(d, opts) {
        const { statusText, connectionState, p2pLive, p2pOff } = opts;
        const fmt = (v) => {
            if (!v) return this._deviceT('device_detail_unknown');
            const ms = Date.parse(v);
            return Number.isFinite(ms) ? new Date(ms).toLocaleString() : this._deviceT('device_detail_unknown');
        };
        const liveAddr = (d.remote_addr || '').trim();
        const ipLabel = liveAddr ? this._deviceT('device_detail_current_ip') : this._deviceT('device_detail_ip');
        const ipValue = liveAddr || d.registered_ip || '-';
        // P2P line is scoped to THIS app's viewer state, never "online means
        // direct": the per-device off-switch wins, then live session count.
        const derpMuxPath = this._deviceMuxMap?.get?.(d.id)?.ws?.transportPath || null;
        const derpP2pActive = !p2pOff && typeof derpMuxPath === 'string' && derpMuxPath.startsWith('p2p-');
        let p2pValue;
        if (p2pOff) {
            p2pValue = this._deviceT('device_status_p2p_disabled');
        } else if (derpP2pActive) {
            p2pValue = derpMuxPath;
        } else if (p2pLive) {
            const count = (this.sessions || [])
                .filter(s => this._p2p && this._p2p.isActive(s.id) && s.device_id === d.id)
                .length;
            p2pValue = this._deviceT('device_status_p2p_active', { count });
        } else {
            p2pValue = this._deviceT('device_status_p2p_none');
        }
        const accountName = typeof this._defaultDeviceGroup === 'function' ? this._defaultDeviceGroup(d) : '';
        const lines = [
            ...(accountName ? [[this._deviceT('device_detail_account'), accountName]] : []),
            [this._deviceT('device_detail_version'), d.client_version || '-'],
            [ipLabel, ipValue],
            [this._deviceT('device_detail_p2p'), p2pValue],
            [this._deviceT('device_detail_registered'), fmt(d.created_at)],
            [this._deviceT('device_detail_last_seen'), fmt(d.last_seen_at)],
            [this._deviceT('device_detail_status'), statusText],
            [this._deviceT('device_detail_connection'), connectionState],
        ];
        // The id line carries a one-tap copy button (field feedback
        // 2026-09-23); _tipCopyBtnHtml lives on the shared app instance
        // (sessions.js mixin).
        const idLine = `<span class="device-status-tooltip-line">${this.escHtml(this._deviceT('device_detail_id'))}: <span class="device-tip-id-value">${this.escHtml(d.id || '-')}</span>${d.id && this._tipCopyBtnHtml ? this._tipCopyBtnHtml(d.id) : ''}</span>`;
        return idLine + lines.map(([k, v]) =>
            `<span class="device-status-tooltip-line">${this.escHtml(k)}: ${this.escHtml(v)}</span>`
        ).join('');
    }

    _renderDeviceItem(d, group, p2pLive, p2pOff) {
        const isRevoked = d.status === 'revoked';
        // `pending` = pre-registered row (create flow) that has not completed
        // omtc enrollment yet — never treat unknown statuses as active.
        const isActive = d.status === 'active';
        const isPending = !isActive && !isRevoked;
        const statusText = isRevoked ? this._deviceT('devices_status_revoked')
            : isPending ? this._deviceT('devices_status_pending')
            : this._deviceT('devices_status_active');
        const connectionState = d.connected
            ? (p2pLive ? this._deviceT('devices_status_online_p2p') : this._deviceT('devices_status_online'))
            : this._deviceT('devices_status_offline');
        const signed = this._deviceSignedState(d);
        const baseName = signed.value || d.raw_name || d.name || this._deviceT('devices_unnamed');
        const accountName = typeof this._defaultDeviceGroup === 'function' ? this._defaultDeviceGroup(d) : '';
        const displayName = accountName && group !== accountName
            && !baseName.endsWith(' · ' + accountName)
            ? baseName + ' · ' + accountName
            : baseName;
        const unverifiedNameTitle = this._deviceUnverifiedNameTitle(signed.reason);
        const nameTitle = signed.verified ? '' : ` title="${this.escAttr(unverifiedNameTitle)}"`;
        // Keep the strike-through / warm-tint warning styling on the name
        // itself — the "?" badge next to it is not the whole signal.
        const nameClass = signed.verified ? 'device-item-name' : 'device-item-name device-name-unverified';
        const unverifiedHelp = signed.verified ? '' : `<span class="device-name-unverified-help" role="button" data-act="device-unverified-info" data-arg-id="${this.escAttr(d.id)}" data-arg-name="${this.escAttr(displayName)}" data-arg-reason="${this.escAttr(signed.reason || '')}" title="${this.escAttr(unverifiedNameTitle)}" aria-label="${this.escAttr(unverifiedNameTitle)}"><svg class="unverified-badge-icon" viewBox="0 0 24 24" aria-hidden="true" focusable="false"><circle cx="12" cy="12" r="10" fill="none" stroke="currentColor" stroke-width="2"/><path d="M9.4 9.1a2.7 2.7 0 1 1 3.8 2.5c-.85.38-1.2.85-1.2 1.7v.25" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"/><circle cx="12" cy="16.9" r="1.35" fill="currentColor"/></svg></span>`;
        // The dot is connection-scoped only (green online / gray offline);
        // authorization state rides the text tag next to the name.
        const dotClass = d.connected ? 'is-online' : 'is-offline';
        const p2pClass = p2pLive ? ' has-p2p' : '';
        const ariaLabel = `${connectionState}${p2pLive ? ' · P2P' : ''}`;
        const isUntrusted = isActive
            && Boolean(this._untrustedCatalogDeviceIds?.has(d.id))
            && Boolean(d.connected || d.direct_endpoint || d.direct_profile || d.local_direct_device);
        const needsAuthorization = isActive && this._catalogNeedsAuthorization?.has(d.id);
        const stateTag = (isRevoked || isPending)
            ? `<span class="device-state-tag device-state-${isRevoked ? 'revoked' : 'pending'}">${this.escHtml(statusText)}</span>`
            : (isUntrusted || needsAuthorization
                ? `<button type="button" class="device-state-tag device-state-untrusted" data-act="device-trust-now" data-arg-id="${this.escAttr(d.id)}">${this.escHtml(this._deviceT(needsAuthorization ? 'device_state_needs_authorization' : 'device_state_untrusted'))}</button>`
                : '');
        const tooltip = `<span class="device-status-tooltip" role="tooltip" aria-hidden="true" data-act="device-status-tooltip">${this._deviceTooltipHtml(d, {
            statusText,
            connectionState,
            p2pLive,
            p2pOff,
        })}</span>`;
        const icons = (typeof window !== 'undefined' && window.__omtOsIcons) || null;
        const osIcon = icons
            ? icons.omtOsIconSvg(icons.omtOsKind(d.client_os), this.escAttr(d.client_os || ''))
            : '';
        return `<div class="device-item" data-device-id="${this.escAttr(d.id)}" data-group="${this.escAttr(group)}"
            data-act="device-item" data-arg-id="${this.escAttr(d.id)}">
            <span class="device-status-dot ${dotClass}${p2pClass}" tabindex="0" role="img" data-act="device-status-dot" aria-label="${this.escAttr(ariaLabel)}">${tooltip}</span>
            ${osIcon}
            <div class="device-item-name-wrap">
                <div class="${nameClass}"${nameTitle}>${this.escHtml(displayName)}</div>
            </div>
            ${d._cachedAt ? '<span class="catalog-chip">' + this.escHtml(this._deviceT('catalog_cached')) + '</span>' : stateTag}${unverifiedHelp}
            <span class="drag-handle" data-act="device-drag-handle" title="${this.escAttr(this._deviceT('drag_to_reorder'))}">
                <svg width="14" height="14" viewBox="0 0 24 24" fill="currentColor"><circle cx="9" cy="6" r="1.5"/><circle cx="15" cy="6" r="1.5"/><circle cx="9" cy="12" r="1.5"/><circle cx="15" cy="12" r="1.5"/><circle cx="9" cy="18" r="1.5"/><circle cx="15" cy="18" r="1.5"/></svg>
            </span>
        </div>`;
    }

    // The detail tooltip is position:fixed — an absolute popover inside
    // #deviceList gets clipped by its overflow-y — so place it from JS:
    // right of the dot, flipped and clamped into the viewport.
    _positionDeviceTooltip(dot) {
        const tip = dot.querySelector('.device-status-tooltip');
        if (!tip) return;
        const r = dot.getBoundingClientRect();
        // Measure via offset* — resetting left/top to measure the rect would
        // yank the visible tip out from under the pointer for a frame, and
        // Chromium drops the :hover state the tip's keep-alive relies on.
        const trW = tip.offsetWidth;
        const trH = tip.offsetHeight;
        let x = r.right + 8;
        if (x + trW > window.innerWidth - 8) x = r.left - trW - 8;
        if (x < 8) x = Math.max(8, window.innerWidth - trW - 8);
        let y = r.top;
        if (y + trH > window.innerHeight - 8) y = window.innerHeight - trH - 8;
        if (y < 8) y = 8;
        tip.style.left = x + 'px';
        tip.style.top = y + 'px';
    }

    // Pin = tooltip stays visible via the show-tooltip class (hover alone
    // breaks the moment the pointer crosses the 8px dot→tooltip gap). Keep
    // aria-hidden in step so assistive tech sees what is on screen.
    // _pinnedDeviceTooltipId survives renderDeviceList rebuilds (polling).
    _pinDeviceTooltip(dot, { refresh = true } = {}) {
        dot.classList.add('show-tooltip');
        const item = dot.closest('.device-item');
        this._pinnedDeviceTooltipId = item ? item.getAttribute('data-device-id') : null;
        const tip = dot.querySelector('.device-status-tooltip');
        if (tip) tip.setAttribute('aria-hidden', 'false');
        this._positionDeviceTooltip(dot);
        if (refresh && this._pinnedDeviceTooltipId) {
            void this._refreshDeviceLiveInfo?.(this._pinnedDeviceTooltipId, { force: false, passive: true });
        }
    }

    _unpinDeviceTooltip(dot) {
        dot.classList.remove('show-tooltip');
        const tip = dot.querySelector('.device-status-tooltip');
        if (tip) tip.setAttribute('aria-hidden', 'true');
        if (this._pinnedDeviceTooltipId) {
            const item = dot.closest('.device-item');
            if (!item || item.getAttribute('data-device-id') === this._pinnedDeviceTooltipId) {
                this._pinnedDeviceTooltipId = null;
            }
        }
    }

    _setupDeviceTooltipPositioning() {
        const list = document.getElementById('deviceList');
        if (!list || this._deviceTooltipPosInstalled) return;
        this._deviceTooltipPosInstalled = true;
        // Enter/hover path — only the status DOT triggers (field report
        // 2026-09-25: the whole-row trigger intercepted plain mouse travel
        // and list scrolling). The tooltip stays a DOM child of the status
        // dot, so :hover propagates along the DOM (dot → tip) and the
        // pointer can travel dot → tip without leaving the keep-alive
        // subtree. A short enter delay keeps a fast sweep from flashing
        // tips.
        const enterRow = (item) => {
            const dot = item.querySelector('.device-status-dot');
            if (!dot) return;
            // Returning to the row whose leave-grace is pending: cancel it,
            // the tip simply stays up.
            if (this._deviceTooltipUnpinTimer && this._deviceTooltipUnpinDot === dot) {
                clearTimeout(this._deviceTooltipUnpinTimer);
                this._deviceTooltipUnpinTimer = null;
                this._deviceTooltipUnpinDot = null;
            }
            if (this._deviceTooltipPinTimer && this._deviceTooltipPinDot === dot) return;
            // Already open: re-arming the enter delay would give mouseout a
            // "pending pin" to cancel-and-return on — an intra-row move then
            // leave left the tip stuck open (codex #5).
            if (dot.classList.contains('show-tooltip')) return;
            // Crossing row → row: drop the previous row's pending pin.
            clearTimeout(this._deviceTooltipPinTimer);
            this._deviceTooltipPinTimer = setTimeout(() => {
                this._deviceTooltipPinTimer = null;
                this._deviceTooltipPinDot = null;
                // A leave inside the delay window cancels the pending pin
                // (see the mouseout handler); if it already fired, the tip
                // is pinned and the unpin timer owns teardown.
                if (this._deviceTooltipUnpinTimer && this._deviceTooltipUnpinDot === dot) return;
                if (!dot.isConnected) return;
                this._pinDeviceTooltip(dot);
            }, 150);
            this._deviceTooltipPinDot = dot;
        };
        const pointerOnRow = (e) => {
            // Field report 2026-09-25: the whole-row trigger intercepts plain
            // mouse travel and list scrolling — trigger area shrunk back to
            // the status dot only.
            const dot = e.target.closest && e.target.closest('.device-status-dot');
            if (dot) enterRow(dot.closest('.device-item'));
        };
        list.addEventListener('mouseover', pointerOnRow, { capture: true });
        // Keyboard a11y stays anchored on the focusable dot itself (the row
        // is not a focus stop).
        list.addEventListener('focusin', (e) => {
            const dot = e.target.closest && e.target.closest('.device-status-dot');
            if (dot) this._pinDeviceTooltip(dot);
        }, { capture: true });
        const scheduleUnpin = (dot) => {
            // Only a tip that is ALREADY shown has anything to unpin. The
            // unconditional pin here predates the dot-only trigger area
            // (2026-09-25) and flashed the popup on rows the pointer merely
            // swept across: enter through mid-row arms nothing, so the
            // leave must not conjure the tip up just to close it.
            if (!dot.classList.contains('show-tooltip')) return;
            clearTimeout(this._deviceTooltipUnpinTimer);
            this._deviceTooltipUnpinDot = dot;
            this._deviceTooltipUnpinTimer = setTimeout(() => {
                this._deviceTooltipUnpinTimer = null;
                this._deviceTooltipUnpinDot = null;
                // A poll rebuild inside the 120ms window replaced the captured
                // dot; unpining the detached one leaves the fresh re-pinned
                // tip open with its bookkeeping cleared (codex #6). Resolve
                // the CURRENT dot by the row's stable device id.
                const item = dot.closest && dot.closest('.device-item');
                const did = item && item.getAttribute && item.getAttribute('data-device-id');
                const live = (dot.isConnected || !did) ? dot
                    : list.querySelector(`.device-item[data-device-id="${CSS.escape ? CSS.escape(did) : did}"] .device-status-dot`);
                if (!live) return;
                const tip = live.querySelector('.device-status-tooltip');
                const onTip = tip && tip.matches && tip.matches(':hover');
                if (onTip || (live.matches && live.matches(':hover'))) return;
                this._unpinDeviceTooltip(live);
            }, 120);
        };
        list.addEventListener('mouseout', (e) => {
            const item = e.target.closest && e.target.closest('.device-item');
            if (!item) return;
            const dot = item.querySelector('.device-status-dot');
            if (!dot) return;
            const to = e.relatedTarget;
            // Anything still inside the row subtree (the tooltip IS one,
            // despite being position:fixed) keeps it up.
            if (to && to.nodeType === 1 && item.contains(to)) return;
            if (this._deviceTooltipPinTimer && this._deviceTooltipPinDot === dot) {
                clearTimeout(this._deviceTooltipPinTimer);
                this._deviceTooltipPinTimer = null;
                this._deviceTooltipPinDot = null;
                return; // left before the enter delay even fired
            }
            scheduleUnpin(dot);
        }, { capture: true });
        list.addEventListener('focusout', (e) => {
            const dot = e.target.closest && e.target.closest('.device-status-dot');
            if (!dot) return;
            const to = e.relatedTarget;
            if (to && to.nodeType === 1 && dot.contains(to)) return;
            scheduleUnpin(dot);
        }, { capture: true });
        const unpinAll = () => {
            clearTimeout(this._deviceTooltipUnpinTimer);
            this._deviceTooltipUnpinTimer = null;
            this._deviceTooltipUnpinDot = null;
            clearTimeout(this._deviceTooltipPinTimer);
            this._deviceTooltipPinTimer = null;
            this._deviceTooltipPinDot = null;
            document.querySelectorAll('.device-status-dot.show-tooltip')
                .forEach(dot => this._unpinDeviceTooltip(dot));
        };
        // A fixed tooltip would float stale over scrolling rows. Releasing
        // keyboard focus too: the :focus-visible rule would otherwise keep
        // the tooltip pinned at its pre-scroll coordinates.
        list.addEventListener('scroll', () => {
            unpinAll();
            const active = document.activeElement;
            if (active && active.classList && active.classList.contains('device-status-dot')) {
                active.blur();
            }
        }, { passive: true });
        // Same staleness after a viewport resize; nothing to re-anchor on.
        window.addEventListener('resize', unpinAll);
    }

    // Touch: tap the status dot to flip the detail tooltip (desktop hovers).
    _toggleDeviceTooltip(el) {
        const wasOpen = el.classList.contains('show-tooltip');
        clearTimeout(this._deviceTooltipUnpinTimer);
        this._deviceTooltipUnpinTimer = null;
        this._deviceTooltipUnpinDot = null;
        clearTimeout(this._deviceTooltipPinTimer);
        this._deviceTooltipPinTimer = null;
        this._deviceTooltipPinDot = null;
        document.querySelectorAll('.device-status-dot.show-tooltip').forEach(dot => {
            this._unpinDeviceTooltip(dot);
        });
        this._dismissDeviceTooltipOutside();
        if (!wasOpen) {
            this._pinDeviceTooltip(el);
            const handler = (e) => {
                if (el.contains(e.target)) return;
                this._unpinDeviceTooltip(el);
                this._dismissDeviceTooltipOutside();
            };
            // window-capture press dismissal — same rationale as the context
            // menus (see showContextMenu, sessions.js).
            window.addEventListener('pointerdown', handler, true);
            this._deviceTooltipOutsideHandler = handler;
        }
    }

    _dismissDeviceTooltipOutside() {
        if (this._deviceTooltipOutsideHandler) {
            window.removeEventListener('pointerdown', this._deviceTooltipOutsideHandler, true);
            this._deviceTooltipOutsideHandler = null;
        }
    }

    toggleDeviceGroup(groupName) {
        const ui = this._deviceUiPrefs();
        const collapsed = new Set(ui.collapsed);
        if (collapsed.has(groupName)) collapsed.delete(groupName);
        else collapsed.add(groupName);
        this._updateDeviceUiPrefs({ collapsed: [...collapsed] });
        this.renderDeviceList();
    }

    // --- Device drag-to-reorder / regroup (mirrors the session list's
    // pointer-event path; HTML5 DnD is banned — WKWebView drops it, #84) ---
    _setupDeviceDragDrop() {
        const list = document.getElementById('deviceList');
        if (!list || this._devicePointerDragInstalled) return;
        this._devicePointerDragInstalled = true;

        let dragEl = null;
        let dragDeviceId = null;
        let pointerId = null;

        const clearIndicators = () => {
            list.querySelectorAll('.drag-over, .drag-over-before, .drag-over-after')
                .forEach((el) => el.classList.remove('drag-over', 'drag-over-before', 'drag-over-after'));
            list.querySelectorAll('.drag-over-group').forEach((el) => el.classList.remove('drag-over-group'));
        };

        const classifyTarget = (x, y) => {
            const el = document.elementFromPoint(x, y);
            if (!el) return null;
            return el.closest('.device-item') || el.closest('.device-drop-tail') || el.closest('.group-header');
        };

        const endDrag = () => {
            if (!dragEl) return;
            this._deviceDragging = false;
            dragEl.classList.remove('dragging');
            dragEl.style.transform = '';
            clearIndicators();
            dragEl = null;
            dragDeviceId = null;
            pointerId = null;
            this.renderDeviceList();
        };

        list.addEventListener('pointerdown', (e) => {
            if (e.pointerType && e.pointerType !== 'mouse') return; // touch → _setupDeviceTouchDragDrop
            const handle = e.target.closest('.drag-handle');
            if (!handle) return;
            const item = handle.closest('.device-item');
            if (!item) return;
            dragEl = item;
            dragDeviceId = item.dataset.deviceId;
            pointerId = e.pointerId;
            this._deviceDragging = true;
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
            } else if (target.classList.contains('device-drop-tail')) {
                target.classList.add('drag-over');
            } else {
                const rect = target.getBoundingClientRect();
                const after = e.clientY >= rect.top + rect.height / 2;
                target.classList.add(after ? 'drag-over-after' : 'drag-over-before');
            }
            e.preventDefault();
        });

        const finishDrop = (e) => {
            if (!dragDeviceId || e.pointerId !== pointerId) return;
            const dragItem = Array.from(list.querySelectorAll('.device-item'))
                .find((el) => el.dataset.deviceId === dragDeviceId) || null;
            const target = classifyTarget(e.clientX, e.clientY);
            if (dragItem && target && target !== dragItem) {
                if (target.classList.contains('device-item')) {
                    const rect = target.getBoundingClientRect();
                    const after = e.clientY >= rect.top + rect.height / 2;
                    if (after) target.after(dragItem); else target.before(dragItem);
                    const tg = target.dataset.group, sg = dragItem.dataset.group;
                    if (tg !== undefined && sg !== undefined && tg !== sg) this._moveDeviceToGroup(dragDeviceId, tg);
                    this._saveDeviceOrderFromDom();
                } else if (target.classList.contains('group-header')) {
                    this._moveDeviceToGroup(dragDeviceId, target.dataset.group);
                } else if (target.classList.contains('device-drop-tail')) {
                    target.before(dragItem);
                    const tg = target.dataset.group, sg = dragItem.dataset.group;
                    if (tg !== undefined && sg !== undefined && tg !== sg) this._moveDeviceToGroup(dragDeviceId, tg);
                    this._saveDeviceOrderFromDom();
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

    // Touch-native drag (250ms arm on the handle, slop cancel, edge
    // auto-scroll) — same shape as the session list's touch path.
    _setupDeviceTouchDragDrop() {
        const list = document.getElementById('deviceList');
        if (!list) return;
        this._deviceTouchDragInstalled = true;

        let armedTimer = null;
        let dragEl = null;
        let dragDeviceId = null;
        let dragTouchId = null;
        let dragStartY = 0;
        let dragStartScrollTop = 0;
        let startY = 0;
        let autoScrollTimer = null;

        const clearHoverClasses = () => {
            list.querySelectorAll('.drag-over, .drag-over-before, .drag-over-after')
                .forEach(el => el.classList.remove('drag-over', 'drag-over-before', 'drag-over-after'));
            list.querySelectorAll('.drag-over-group').forEach(el => el.classList.remove('drag-over-group'));
        };

        const classifyTarget = (x, y) => {
            for (const el of document.elementsFromPoint(x, y)) {
                const target = el.closest('.device-item') || el.closest('.device-drop-tail') || el.closest('.group-header');
                if (target && target !== dragEl) return target;
            }
            return null;
        };

        const placementAt = (target, y) => {
            const rect = target.getBoundingClientRect();
            return y >= rect.top + rect.height / 2 ? 'after' : 'before';
        };

        const applyHover = (target, y) => {
            clearHoverClasses();
            if (!target || target === dragEl) return;
            if (target.classList.contains('group-header')) {
                target.classList.add('drag-over-group');
            } else if (target.classList.contains('device-item')) {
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
            // Release the render guard even when the gesture never armed
            // (dragEl stays null) — a poll rebuild during the 250ms arm
            // window must not leave the list frozen forever.
            this._deviceDragging = false;
            if (!dragEl) return;
            dragEl.classList.remove('dragging');
            dragEl.style.transform = '';
            clearHoverClasses();
            const finishedId = dragDeviceId;
            dragEl = null;
            dragDeviceId = null;
            if (finishedId) this.renderDeviceList();
        };

        list.addEventListener('touchstart', (e) => {
            if (e.touches.length !== 1) return;
            const handle = e.target.closest('.drag-handle');
            if (!handle) return;
            const item = handle.closest('.device-item');
            if (!item) return;
            const touch = e.touches[0];
            startY = touch.clientY;
            dragTouchId = touch.identifier;
            // Guard from the FIRST frame: a 5s-poll renderDeviceList inside
            // the arm window would detach `item` and orphan the gesture
            // (its touchend would never reach this list listener).
            this._deviceDragging = true;
            armedTimer = setTimeout(() => {
                armedTimer = null;
                dragEl = item;
                dragDeviceId = item.dataset.deviceId;
                dragEl.classList.add('dragging');
                dragStartY = touch.clientY;
                dragStartScrollTop = list.scrollTop;
                try { navigator.vibrate?.(15); } catch {}
            }, 250);
        }, { capture: true, passive: true });

        list.addEventListener('touchmove', (e) => {
            // Multi-touch: only the gesture's own finger moves the row —
            // a second finger landing/lifting must not steer or end it.
            const own = dragTouchId === null ? null
                : [...e.touches].find(t => t.identifier === dragTouchId);
            if (!own) return;
            if (armedTimer && Math.abs(own.clientY - startY) > 8) {
                clearTimeout(armedTimer);
                armedTimer = null;
                dragTouchId = null;
                this._deviceDragging = false; // slop-cancel releases the guard
                return;
            }
            if (!dragEl) return;
            const touch = own;
            const dy = (touch.clientY - dragStartY) + (list.scrollTop - dragStartScrollTop);
            dragEl.style.transform = `translateY(${dy}px)`;
            const target = classifyTarget(touch.clientX, touch.clientY);
            applyHover(target, touch.clientY);
            maybeAutoScroll(touch.clientY);
            e.preventDefault();
        }, { capture: true, passive: false });

        list.addEventListener('touchend', (e) => {
            // Only the gesture's own finger lifting ends the drag — a second
            // finger's touchend carries the wrong coordinates and used to
            // drop the row at whatever position it covered.
            const own = dragTouchId === null ? null
                : [...e.changedTouches].find(t => t.identifier === dragTouchId);
            if (!own) return;
            if (armedTimer) { clearTimeout(armedTimer); armedTimer = null; }
            dragTouchId = null;
            if (!dragDeviceId) { endDrag(); return; }
            const dragItem = Array.from(list.querySelectorAll('.device-item'))
                .find((el) => el.dataset.deviceId === dragDeviceId) || null;
            const touch = own;
            const target = classifyTarget(touch.clientX, touch.clientY);
            if (dragItem && target && target !== dragItem) {
                if (target.classList.contains('device-item')) {
                    if (placementAt(target, touch.clientY) === 'after') target.after(dragItem);
                    else target.before(dragItem);
                    const targetGroup = target.dataset.group;
                    const sourceGroup = dragItem.dataset.group;
                    if (targetGroup !== undefined && sourceGroup !== undefined && targetGroup !== sourceGroup) {
                        this._moveDeviceToGroup(dragDeviceId, targetGroup);
                    }
                    this._saveDeviceOrderFromDom();
                } else if (target.classList.contains('group-header')) {
                    this._moveDeviceToGroup(dragDeviceId, target.dataset.group);
                } else if (target.classList.contains('device-drop-tail')) {
                    target.before(dragItem);
                    const targetGroup = target.dataset.group;
                    const sourceGroup = dragItem.dataset.group;
                    if (targetGroup !== undefined && sourceGroup !== undefined && targetGroup !== sourceGroup) {
                        this._moveDeviceToGroup(dragDeviceId, targetGroup);
                    }
                    this._saveDeviceOrderFromDom();
                }
            }
            endDrag();
        }, { capture: true, passive: true });

        list.addEventListener('touchcancel', () => {
            if (armedTimer) { clearTimeout(armedTimer); armedTimer = null; }
            dragTouchId = null;
            endDrag();
        }, { capture: true, passive: true });
    }

    // Persist the post-drop DOM order (same contract as _saveSessionOrder).
    _saveDeviceOrderFromDom() {
        const seen = new Set();
        const ids = [...document.querySelectorAll('#deviceList .device-item')]
            .map(el => el.dataset.deviceId)
            .filter((id) => id && !seen.has(id) && seen.add(id));
        const ui = this._deviceUiPrefs();
        // Keep ids the DOM doesn't show right now (collapsed groups, search
        // filter) anchored at the end of the saved order.
        const hidden = ui.deviceOrder.filter((id) => !seen.has(id));
        this._updateDeviceUiPrefs({ deviceOrder: [...ids, ...hidden] });
    }

    async _moveDeviceToGroup(deviceId, groupName) {
        const ui = this._deviceUiPrefs();
        const dev = (this.allDevices || []).find(d => d.id === deviceId);
        const current = dev ? this._deviceGroupOf(dev, ui) : (ui.deviceGroups[deviceId] || '');
        if (current === groupName) return;
        const prevGroups = { ...ui.deviceGroups };
        this._updateDeviceUiPrefs({
            deviceGroups: { ...ui.deviceGroups, [deviceId]: groupName },
        });
        this.renderDeviceList();
        const movedRow = document.querySelector(`.device-item[data-device-id="${CSS.escape ? CSS.escape(deviceId) : deviceId}"]`);
        if (movedRow) {
            movedRow.classList.add('is-just-moved');
            setTimeout(() => movedRow.classList.remove('is-just-moved'), 900);
        }
        const targetLabel = groupName || this._deviceT('default_group');
        this.showToast?.(this._deviceT('device_moved_to_group_undo', { name: targetLabel }), 4500, {
            actionLabel: this._deviceT('undo_action'),
            onAction: () => {
                this._updateDeviceUiPrefs({ deviceGroups: prevGroups });
                this.renderDeviceList();
            },
        });
    }

    _deviceContextDevice() {
        return (this.allDevices || []).find(d => d.id === this._deviceContextId) || null;
    }

    // --- Device context menu (right-click / long-press) ---
    showDeviceContextMenu(deviceId, x, y, anchorEl) {
        // Never open on top of an in-flight drag (mirrors showContextMenu).
        if (this._deviceDragging) return;
        this.hideDeviceContextMenu();
        // The menu's device row keeps the hover/active background while the
        // menu is open — set AFTER the hides (their anchor clear must not
        // wipe the new one; see _setMenuAnchor in sessions.js).
        this._setMenuAnchor(anchorEl
            || document.querySelector(`.device-item[data-device-id="${CSS.escape ? CSS.escape(deviceId) : deviceId}"]`));
        // Only one custom menu at a time.
        this.hideContextMenu();
        // A pinned (touch) detail tooltip must not outlive the menu opening.
        clearTimeout(this._deviceTooltipUnpinTimer);
        this._deviceTooltipUnpinTimer = null;
        this._deviceTooltipUnpinDot = null;
        document.querySelectorAll('.device-status-dot.show-tooltip').forEach(dot => {
            this._unpinDeviceTooltip(dot);
        });
        this._dismissDeviceTooltipOutside();
        this._deviceContextId = deviceId;
        const d = (this.allDevices || []).find(x => x.id === deviceId);
        // Menu matrix per authorization status × connectivity. `pending`
        // (pre-enrollment) rows get settings/move/revoke/delete only — no
        // session, rename (needs an online omtc to sign) or authorize.
        const isActive = !!d && d.status === 'active';
        const revoked = !!d && d.status === 'revoked';
        const canSession = isActive && !!d && d.connected;
        const profile = this._workspaceProfiles?.find(profile => profile.id === d?.profile_id);
        const localProfile = profile ? profile.direct_device : this._shellInfo?.profile?.direct;
        const isDirectDevice = !!(localProfile || d?.direct_endpoint || d?.direct_profile);
        const canManageAccountDevice = !isDirectDevice;
        const canRenameDevice = canSession && (canManageAccountDevice || isDirectDevice);
        const item = (act, key, extra = '') =>
            `<div class="ctx-item${extra}" data-act="${act}">${this.escHtml(this._deviceT(key))}</div>`;
        let html = '';
        const canTrustDirect = isActive && Boolean(this._untrustedCatalogDeviceIds?.has(deviceId))
            && Boolean(canSession || isDirectDevice);
        if (isActive && this._catalogNeedsAuthorization?.has(deviceId)) {
            html += item('ctx-device-trust', 'e2e_authorize_modal_title');
        } else if (canTrustDirect) {
            html += item('ctx-device-trust', 'device_ctx_trust_now');
        }
        if (canSession) {
            html += item('ctx-device-new-session', 'device_ctx_new_terminal');
            html += `<button type="button" class="ctx-item ctx-submenu-trigger" data-act="ctx-device-new-agent-submenu" data-arg-device="${this.escAttr(deviceId)}" aria-haspopup="menu" aria-expanded="false">${this.escHtml(this._deviceT('device_ctx_new_agent'))}<span aria-hidden="true">›</span></button>`;
        }
        if (canRenameDevice) html += item('ctx-device-rename', 'device_action_rename');
        if (canSession && canManageAccountDevice && !d._cachedAt) html += item('ctx-device-authorize', 'device_action_authorize_pubkey');
        html += `<div class="ctx-item ctx-submenu-trigger" data-act="ctx-device-move-to-group" aria-haspopup="menu" aria-expanded="false">${this.escHtml(this._deviceT('session_context_move_to_group'))}<span aria-hidden="true">›</span></div>`;
        if (this._agentEnabled?.() && d) {
            html += item('ctx-device-grant-osan', 'osan_grant_menu_entry');
        }
        html += item('ctx-device-info', 'device_ctx_info');
        html += item('ctx-device-settings', 'device_ctx_settings');
        if (canManageAccountDevice) html += `<div class="ctx-item ctx-divider${revoked ? '' : ' danger'}" data-act="${revoked ? 'ctx-device-resume' : 'ctx-device-revoke'}">${this.escHtml(this._deviceT(revoked ? 'device_action_resume' : 'device_action_revoke'))}</div>`;
        const canDeleteDevice = !localProfile || !!this._directDeviceProfileId(d);
        if (canDeleteDevice) html += `<div class="ctx-item danger" data-act="ctx-device-delete">${this.escHtml(this._deviceT('delete'))}</div>`;

        const menu = document.getElementById('deviceContextMenu');
        // Reopening cancels a pending fade-out so a menu shown mid-fade
        // (right-click device B right after device A) doesn't self-close.
        clearTimeout(this._deviceCtxMenuFadeTimer);
        this._deviceCtxMenuFadeTimer = null;
        menu.classList.remove('ctx-menu-closing');
        menu.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(html);
        if (typeof this._hydrateContextMenuIcons === 'function') {
            this._hydrateContextMenuIcons(menu, ['deviceContextIcons', 'commonContextIcons']);
        } else {
            const devIcons = document.getElementById('deviceContextIcons')?.content;
            for (const row of menu.children) {
                const icon = devIcons?.querySelector(`[data-icon="${row.dataset.act}"]`);
                if (icon) row.prepend(icon.cloneNode(true));
            }
        }
        this._showSnapshotMenuState?.(menu, deviceId);
        this._bindContextMenuHoverSubmenus?.(menu, 'device');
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
            const moveMenu = document.getElementById('deviceMoveGroupMenu');
            const groupMenu = document.getElementById('deviceGroupContextMenu');
            const handler = (e) => {
                const t = e.target;
                const inside = (menu && menu.contains(t))
                            || (moveMenu && moveMenu.contains(t))
                            || (groupMenu && groupMenu.contains(t))
                            || document.getElementById('ctxAgentSubmenu')?.contains(t);
                if (!inside) {
                    this.hideDeviceContextMenu();
                    window.removeEventListener('pointerdown', handler, true);
                }
            };
            // window-capture pointerdown click-away — see showContextMenu
            // (sessions.js) for the three-swallower rationale.
            window.addEventListener('pointerdown', handler, true);
            this._deviceCtxClickAwayHandler = handler;
        }, 0);
    }

    hideDeviceContextMenu() {
        this._clearMenuAnchor();
        const menu = document.getElementById('deviceContextMenu');
        if (menu) {
            if (menu.style.display === 'block') {
                if (!menu.classList.contains('ctx-menu-closing')) {
                    menu.classList.add('ctx-menu-closing');
                    clearTimeout(this._deviceCtxMenuFadeTimer);
                    this._deviceCtxMenuFadeTimer = setTimeout(() => {
                        this._deviceCtxMenuFadeTimer = null;
                        menu.classList.remove('ctx-menu-closing');
                        menu.style.display = 'none';
                    }, 130);
                }
            } else if (!this._deviceCtxMenuFadeTimer) {
                menu.style.display = 'none';
            }
        }
        this._hideDeviceMoveGroupMenu();
        this._hideDeviceGroupContextMenu();
        this._hideCtxAgentSubmenu?.();
        if (this._deviceCtxClickAwayHandler) {
            window.removeEventListener('pointerdown', this._deviceCtxClickAwayHandler, true);
            this._deviceCtxClickAwayHandler = null;
        }
    }

    showDeviceMoveToGroupMenu({ forceOpen = false } = {}) {
        this._hideCtxAgentSubmenu?.();
        const ctxMenu = document.getElementById('deviceContextMenu');
        const rect = ctxMenu.getBoundingClientRect();
        const menu = document.getElementById('deviceMoveGroupMenu');
        if (forceOpen && menu && menu.style.display === 'block') return;
        const ui = this._deviceUiPrefs();
        const groupNames = new Set(Object.values(ui.deviceGroups));
        for (const d of (this.allDevices || [])) groupNames.add(this._deviceGroupOf(d, ui));
        groupNames.add('');
        const ordered = [...groupNames].sort((a, b) =>
            this._deviceGroupOrderSort(a, b, ui.groupOrder));

        let html = '';
        for (const g of ordered) {
            const display = g || this._deviceT('default_group');
            html += `<div class="ctx-item" data-act="device-move-to-group" data-arg-group="${this.escAttr(g)}">${this.escHtml(display)}</div>`;
        }
        html += `<div class="ctx-item ctx-divider" data-act="device-move-to-new-group">+ ${this.escHtml(this._deviceT('group_new_title'))}</div>`;
        menu.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(html);
        this._hydrateContextMenuIcons?.(menu, ['commonContextIcons']);
        const trigger = ctxMenu.querySelector('[data-act="ctx-device-move-to-group"]');
        trigger?.setAttribute('aria-expanded', 'true');
        const triggerRect = trigger?.getBoundingClientRect();
        this._positionSubmenu?.(menu, rect, triggerRect);
    }

    _hideDeviceMoveGroupMenu() {
        const menu = document.getElementById('deviceMoveGroupMenu');
        if (menu) menu.style.display = 'none';
        document.querySelector('#deviceContextMenu [data-act="ctx-device-move-to-group"]')?.setAttribute('aria-expanded', 'false');
    }

    async moveDeviceToGroupFromMenu(groupName) {
        this._hideDeviceMoveGroupMenu();
        this.hideDeviceContextMenu();
        const deviceId = this._deviceContextId;
        if (!deviceId) return;
        await this._moveDeviceToGroup(deviceId, groupName);
    }

    async moveDeviceToNewGroup() {
        this._hideDeviceMoveGroupMenu();
        this.hideDeviceContextMenu();
        const deviceId = this._deviceContextId;
        if (!deviceId) return;
        const name = await this.showPrompt(this._deviceT('group_new_title'), this._deviceT('group_new_prompt'));
        if (name === null || name.trim() === '') return;
        const trimmed = name.trim();
        if (!this._validateDeviceGroupName(trimmed)) return;
        await this._moveDeviceToGroup(deviceId, trimmed);
    }

    // Group names key ordering, collapse state and rename maps: keep them
    // bounded and free of newlines (1–64 chars after trim, case-sensitive).
    _validateDeviceGroupName(name) {
        if (!name || name.length > 64 || /\r|\n/.test(name)) {
            this.showMessage(this._deviceT('error_title'), this._deviceT('device_group_name_invalid'), 'error');
            return false;
        }
        const ui = this._deviceUiPrefs();
        const exists = Object.values(ui.deviceGroups).some(g => g === name)
            || ui.groupOrder.includes(name)
            || (this.allDevices || []).some(d => this._deviceGroupOf(d, ui) === name);
        if (exists) {
            this.showMessage(this._deviceT('error_title'), this._deviceT('device_group_name_exists', { name }), 'error');
            return false;
        }
        return true;
    }

    showDeviceGroupMenu(groupName, x, y) {
        this._hideDeviceGroupContextMenu();
        this.hideDeviceContextMenu();
        this._deviceContextGroupName = groupName;
        const menu = document.getElementById('deviceGroupContextMenu');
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
            const contextMenu = document.getElementById('deviceContextMenu');
            const moveMenu = document.getElementById('deviceMoveGroupMenu');
            const groupMoveMenu = document.getElementById('deviceGroupMoveMenu');
            const handler = (e) => {
                const t = e.target;
                const inside = (menu && menu.contains(t))
                            || (contextMenu && contextMenu.contains(t))
                            || (moveMenu && moveMenu.contains(t))
                            || (groupMoveMenu && groupMoveMenu.contains(t));
                if (!inside) {
                    this._hideDeviceGroupContextMenu();
                    window.removeEventListener('pointerdown', handler, true);
                }
            };
            // window-capture pointerdown click-away — see showContextMenu
            // (sessions.js) for the three-swallower rationale.
            window.addEventListener('pointerdown', handler, true);
            this._deviceGroupCtxHandler = handler;
        }, 0);
    }

    _hideDeviceGroupContextMenu() {
        const menu = document.getElementById('deviceGroupContextMenu');
        if (menu) menu.style.display = 'none';
        this._hideDeviceGroupMoveMenu();
        if (this._deviceGroupCtxHandler) {
            window.removeEventListener('pointerdown', this._deviceGroupCtxHandler, true);
            this._deviceGroupCtxHandler = null;
        }
    }

    _deviceGroupFullOrder() {
        const ui = this._deviceUiPrefs();
        const names = new Set(ui.groupOrder);
        for (const g of Object.values(ui.deviceGroups)) names.add(g);
        // Groups with implicit members count too: devices without an explicit
        // override live in their default group (account group, or '' for direct).
        for (const d of (this.allDevices || [])) {
            names.add(this._deviceGroupOf(d, ui));
        }
        return [...names].sort((a, b) => this._deviceGroupOrderSort(a, b, ui.groupOrder));
    }

    // "Move…" submenu (field feedback 2026-09-23): Top / Bottom / After
    // <group> replaces the old move-up/move-down pair — one hop to any
    // position instead of N adjacent swaps. Lists EVERY other group in the
    // current order so the target is picked directly.
    showDeviceGroupMoveMenu() {
        const ctxMenu = document.getElementById('deviceGroupContextMenu');
        const menu = document.getElementById('deviceGroupMoveMenu');
        if (!ctxMenu || !menu) return;
        const groupName = this._deviceContextGroupName;
        if (groupName === undefined) return;
        const rect = ctxMenu.getBoundingClientRect();
        const display = (g) => g || this._deviceT('default_group');
        let html = `<div class="ctx-item" data-act="device-group-move-pos" data-icon-key="move-pos-top" data-arg-pos="top">${this.escHtml(this._deviceT('group_move_top'))}</div>`
            + `<div class="ctx-item" data-act="device-group-move-pos" data-icon-key="move-pos-bottom" data-arg-pos="bottom">${this.escHtml(this._deviceT('group_move_bottom'))}</div>`;
        const others = this._deviceGroupFullOrder().filter(g => g !== groupName);
        if (others.length) html += '<div class="ctx-divider"></div>';
        for (const g of others) {
            const label = this._deviceT('group_move_after', { name: display(g) });
            html += `<div class="ctx-item" data-act="device-group-move-pos" data-icon-key="move-pos-after" data-arg-pos="${this.escAttr('after:' + g)}">${this.escHtml(label)}</div>`;
        }
        menu.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(html);
        this._hydrateContextMenuIcons?.(menu, ['commonContextIcons']);
        this._positionSubmenu?.(menu, rect);
    }

    _hideDeviceGroupMoveMenu() {
        const menu = document.getElementById('deviceGroupMoveMenu');
        if (menu) menu.style.display = 'none';
    }

    _moveDeviceGroupToPosition(pos) {
        this._hideDeviceGroupMoveMenu();
        this._hideDeviceGroupContextMenu();
        const groupName = this._deviceContextGroupName;
        if (groupName === undefined || !pos) return;
        const fullOrder = this._deviceGroupFullOrder();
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
        this._updateDeviceUiPrefs({ groupOrder: fullOrder });
        this.renderDeviceList();
    }

    async renameDeviceGroup() {
        this._hideDeviceGroupContextMenu();
        const oldGroup = this._deviceContextGroupName;
        if (oldGroup === undefined) return;
        const displayName = oldGroup || this._deviceT('default_group');
        const newName = await this.showPrompt(
            this._deviceT('group_rename_title'),
            this._deviceT('group_rename_prompt', { name: displayName }),
            { defaultValue: oldGroup });
        if (newName === null) return;
        const trimmed = newName.trim();
        if (!trimmed || trimmed === oldGroup) return;
        if (trimmed.length > 64 || /\r|\n/.test(trimmed)) {
            this.showMessage(this._deviceT('error_title'), this._deviceT('device_group_name_invalid'), 'error');
            return;
        }
        const ui = this._deviceUiPrefs();
        const duplicate = ui.groupOrder.some(g => g === trimmed)
            || Object.values(ui.deviceGroups).some(g => g === trimmed)
            || (this.allDevices || []).some(d => this._deviceGroupOf(d, ui) === trimmed);
        if (duplicate) {
            this.showMessage(this._deviceT('error_title'), this._deviceT('device_group_name_exists', { name: trimmed }), 'error');
            return;
        }
        // Walk the DEVICES, not the map: renaming a group with implicit
        // members (default '' or account groups) must pin them to the new name.
        const deviceGroups = { ...ui.deviceGroups };
        for (const d of (this.allDevices || [])) {
            if (this._deviceGroupOf(d, ui) === oldGroup) deviceGroups[d.id] = trimmed;
        }
        const groupOrder = ui.groupOrder.map(g => (g === oldGroup ? trimmed : g));
        // A never-reordered group (e.g. the default '') has no entry to remap
        // — make sure the new name lands in the saved order anyway.
        if (!groupOrder.includes(trimmed)) groupOrder.push(trimmed);
        const collapsed = ui.collapsed.map(g => (g === oldGroup ? trimmed : g));
        this._updateDeviceUiPrefs({ deviceGroups, groupOrder, collapsed });
        this.renderDeviceList();
    }

    async deleteDeviceGroup() {
        this._hideDeviceGroupContextMenu();
        const groupName = this._deviceContextGroupName;
        if (groupName === undefined) return;
        if (groupName === '') {
            this.showMessage(this._deviceT('error_title'), this._deviceT('group_delete_default_forbidden'), 'error');
            return;
        }
        const displayName = groupName || this._deviceT('default_group');
        const ui = this._deviceUiPrefs();
        const snapshot = {
            deviceGroups: { ...ui.deviceGroups },
            groupOrder: [...ui.groupOrder],
            collapsed: [...ui.collapsed],
        };
        const deviceGroups = { ...ui.deviceGroups };
        for (const [id, g] of Object.entries(deviceGroups)) {
            if (g === groupName) deviceGroups[id] = '';
        }
        for (const d of (this.allDevices || [])) {
            if (this._deviceGroupOf(d, ui) === groupName) deviceGroups[d.id] = '';
        }
        this._updateDeviceUiPrefs({
            deviceGroups,
            groupOrder: ui.groupOrder.filter(g => g !== groupName),
            collapsed: ui.collapsed.filter(g => g !== groupName),
        });
        this.renderDeviceList();
        this.showToast?.(this._deviceT('device_group_deleted_undo', { name: displayName }), 6000, {
            actionLabel: this._deviceT('undo_action'),
            onAction: () => {
                this._updateDeviceUiPrefs(snapshot);
                this.renderDeviceList();
            },
        });
    }

    _startDeviceLongPress(event, deviceId, anchorEl) {
        // The drag-handle arms a touch drag; don't open the menu there.
        if (event.target.closest('.drag-handle')) return;
        if (event.target.closest('.device-status-dot')) return; // tap = tooltip
        if (event.target.closest('.device-name-unverified-help')) return; // tap = badge dialog
        this._deviceLongPressTimer = setTimeout(() => {
            event.preventDefault();
            const touch = event.touches[0];
            // iOS synthesizes a click on finger-lift right after this; arm
            // the suppression so it can't dismiss the menu / tap the row
            // (see _installDataActDelegation).
            this._longPressClickPending = true;
            this.showDeviceContextMenu(deviceId, touch.clientX, touch.clientY, anchorEl);
        }, 500);
    }

    _cancelDeviceLongPress() {
        if (this._deviceLongPressTimer) {
            clearTimeout(this._deviceLongPressTimer);
            this._deviceLongPressTimer = null;
        }
    }

    // --- Device settings modal (desktop: section sidebar; mobile: top
    // dropdown) — borrows the personal-settings visual dialect ---
    _deviceDirectDetails(d) {
        if (!d) return null;
        const resolveFp = (fp) => {
            if (fp) return fp;
            const known = this._knownHostsLoad?.()?.[d.id];
            if (known?.fingerprint) return known.fingerprint;
            return this._deviceT('nc_direct_tofu_value');
        };
        if (d.direct_endpoint) {
            return {
                address: d.direct_endpoint.address,
                fingerprint: resolveFp(d.direct_endpoint.fingerprint),
                source: d.profile_name || this._shellInfo?.profile?.name || '',
            };
        }
        const profile = this._workspaceProfiles?.find(item => item.id === d.profile_id);
        if (profile?.direct_device) {
            return {
                address: profile.direct_device.address,
                fingerprint: resolveFp(profile.direct_device.fingerprint),
                source: profile.name,
            };
        }
        const ownDirect = !d.profile_id && this._shellInfo?.profile?.direct;
        if (ownDirect) {
            return {
                address: ownDirect.ws_url.replace(/^wss?:\/\//, '').replace(/\/ws\/device$/, ''),
                fingerprint: resolveFp(ownDirect.fingerprint),
                source: this._shellInfo.profile.name || '',
            };
        }
        return null;
    }

    _deviceSettingsSections(d = null) {
        const direct = this._deviceDirectDetails(d);
        const profile = this._workspaceProfiles?.find(p => p.id === d?.profile_id);
        const hasTailscaleDerp = !!(
            d?.direct_endpoint?.tailscale?.derp_servers?.length
            || profile?.direct_device?.tailscale?.derp_servers?.length
            || (!profile && this._shellInfo?.profile?.direct?.tailscale?.derp_servers?.length)
        );
        const isSecondary = !!d?.profile_id;
        const sections = [];
        if (direct) {
            sections.push({ id: 'direct', labelKey: 'device_settings_direct_section' });
            if (hasTailscaleDerp) {
                sections.push({ id: 'p2p', labelKey: 'device_settings_p2p_section' });
            }
        } else {
            sections.push({ id: 'p2p', labelKey: 'device_settings_p2p_section' });
        }
        sections.push(
            { id: 'agent', labelKey: 'new_session_kind_acp' },
            { id: 'paste', labelKey: 'device_settings_paste_section' },
            { id: 'session', labelKey: 'device_settings_session_section' },
            { id: 'colors', labelKey: 'settings_colors_tab' },
        );
        // #3 P2: per-device connection-proxy override. Contract 7 gates the
        // whole section (§0a-8) — below it the policy module refuses to
        // resolve and the shell would reject the commands anyway, so old
        // shells simply never see the entry.
        if (!direct && !isSecondary && this._deviceProxyUiAvailable()) {
            sections.push({ id: 'proxy', labelKey: 'device_settings_proxy_section' });
        }
        // B2-a (gitea#5): per-device connection key override. Behind the
        // release flag AND a supported registry — the entry simply does not
        // exist on old native / mobile / browser, no version inference.
        if (!direct && !isSecondary && this._deviceKeyBindingUiAvailable()) {
            sections.push({ id: 'keys', labelKey: 'device_settings_keys_section' });
        }
        return sections;
    }

    _deviceKeyBindingUiAvailable() {
        const flag = typeof window !== 'undefined'
            && window.__omtIdentityKeys
            && window.__omtIdentityKeys.DEVICE_KEY_BINDING_UI_ENABLED === true;
        return flag && this._identityRegistryCapability === 'supported';
    }

    _deviceKeyBindingFingerprint(pubkeySsh) {
        try {
            const fp = typeof window !== 'undefined'
                && window.__omtAuthorizePubkey
                && window.__omtAuthorizePubkey.sshFingerprint;
            return typeof fp === 'function' ? String(fp(pubkeySsh) || '') : '';
        } catch (_) {
            return '';
        }
    }

    // B2-b (gitea#5, 契约 b2b §6): mobile key-management entry points.
    // Double-gated — MOBILE_KEY_MGMT_UI_ENABLED (the bundle rollout valve,
    // flipped only after on-device acceptance) AND the registry capability.
    // The valve hides ENTRIES only; the security boundary (native registry
    // validation + forced confirms) is never behind it.
    _mobileKeyMgmtUiAvailable() {
        const flag = typeof window !== 'undefined'
            && window.__omtIdentityKeys
            && window.__omtIdentityKeys.MOBILE_KEY_MGMT_UI_ENABLED === true;
        return flag && this._identityRegistryCapability === 'supported';
    }

    // Capability probe for the mobile key-management commands (b2b §3): an
    // intentionally INVALID `protect` payload — native validates it FIRST,
    // before any key material is generated or any file is touched
    // (omtn-android identity.rs plan_key_generate → ProtectParams::resolve
    // rejects the two-arm form immediately). So the probe is side-effect
    // free: an old omtn answers "command not found / not allowed by ACL"
    // (no ": detail" part), a new one answers the structured
    // "invalid protect: …". Same shape rules as _identityRegistry's
    // missing-vs-failed split; result cached for the process lifetime
    // (billing/clipboard_write_text probe precedent).
    async _probeMobileKeyOps(invoke) {
        if (this._mobileKeyOpsCapability !== undefined) return this._mobileKeyOpsCapability;
        try {
            await invoke('identity_key_generate',
                { comment: null, protect: { passphrase: 'x', noneExplicit: true } });
            // Unreachable on a correct native (the payload must be refused);
            // treat as unsupported rather than guess.
            this._mobileKeyOpsCapability = false;
        } catch (e) {
            const msg = String((e && e.message) || e || '');
            // The ONLY "supported" signal is the structured refusal the
            // probe payload provokes: native's ProtectParams::resolve
            // rejects the two-arm form before any generation or file
            // write, always prefixed `invalid protect:`. Anything else —
            // missing command on an old omtn, or an unrelated error that
            // merely contains a colon (`io: ...`) — reads as unsupported:
            // hiding the entries is fail-closed, lighting them up on a
            // guess is not (SAR P3-7).
            // Exact-case prefix: native's refusal is lowercase; an unrelated error
            // that merely upper-cases the words (`INVALID PROTECT: command
            // unavailable`) must NOT light the entries up (codex P3).
            this._mobileKeyOpsCapability = /^invalid protect:/.test(msg);
        }
        return this._mobileKeyOpsCapability;
    }

    // Rename rides its own capability probe (issue #13 review P2):
    // `_probeMobileKeyOps` only proves identity_key_generate, which shells
    // as late as the 4.3.23 dev build already had — a rename button on such
    // a shell would only ever answer "command not found". This probe is
    // side-effect free: a keyId that cannot be registered (a single space —
    // real keyIds are pubkey-derived) is refused with the structured
    // `identity_key_not_found` in the PLAN phase, before any dialog or
    // write. Anything else (missing command on an old omtn, ACL refusal, an
    // unrelated error) reads as unsupported — fail-closed, same shape rules
    // as `_probeMobileKeyOps`.
    async _probeIdentityKeyRename(invoke) {
        if (this._keyRenameCapability !== undefined) return this._keyRenameCapability;
        try {
            await invoke('identity_key_set_comment', { keyId: ' ', comment: null });
            // Unreachable on a correct native (the keyId cannot exist) —
            // treat as unsupported rather than guess.
            this._keyRenameCapability = false;
        } catch (e) {
            const msg = String((e && e.message) || e || '');
            this._keyRenameCapability = /^identity_key_not_found/.test(msg);
        }
        return this._keyRenameCapability;
    }

    // B2-a: populate the per-device key section. Selection → confirm (the
    // NATIVE window, prepared forced by native) → refreshed registry view;
    // cancel keeps the current state. All identity errors surface verbatim
    // — none of them degrade the binding silently.
    async _renderDeviceKeysSection(bodyEl, deviceId) {
        const registry = await this._identityRegistry();
        if (!bodyEl.isConnected) return;
        if (!registry) {
            bodyEl.textContent = this._deviceT('device_settings_keys_unavailable');
            return;
        }
        const scope = await this._identityScopeOrNull();
        if (!bodyEl.isConnected) return;
        if (!scope) {
            bodyEl.textContent = this._deviceT('device_settings_keys_no_account');
            return;
        }
        const keys = Array.isArray(registry.keys) ? registry.keys : [];
        // The key lifecycle (generate/import/rename/remove) lives in
        // Settings → Key management (issue #13) — this page is ONLY the
        // per-device binding picker. An empty registry means nothing to
        // pick; the empty note points at Settings for recovery.
        if (!keys.length) {
            bodyEl.textContent = this._deviceT('device_settings_keys_empty');
            return;
        }
        const eff = (window.__omtIdentityKeys && window.__omtIdentityKeys.resolveEffectiveIdentity)
            ? window.__omtIdentityKeys.resolveEffectiveIdentity(registry, scope, String(deviceId))
            : null;
        const bound = registry.bindings && registry.bindings[scope]
            && registry.bindings[scope][String(deviceId)];
        const rows = keys.map((k) => {
            const fp = this._deviceKeyBindingFingerprint(k.pubkeySsh);
            const tags = [];
            if (k.source === 'auto') tags.push(this._deviceT('device_settings_keys_tag_auto'));
            if (k.encrypted) tags.push(this._deviceT('device_settings_keys_tag_encrypted'));
            else if (k.unlocked) tags.push(this._deviceT('device_settings_keys_tag_unlocked'));
            return `<label class="st-row-wide device-keys-row">
                    <div class="st-row-text">
                        <div class="st-row-title">${this.escHtml(k.comment || this._deviceT('device_settings_keys_unnamed'))}</div>
                        <div class="st-row-desc">${this.escHtml(fp)}${tags.length ? ' · ' + this.escHtml(tags.join(' · ')) : ''}</div>
                    </div>
                    <input type="radio" name="deviceKeysPick" value="${this.escAttr(k.keyId)}"
                        ${eff && eff.keyId === k.keyId ? 'checked' : ''}>
                </label>`;
        }).join('');
        const boundNote = bound
            ? `<div class="settings-section-desc">${this.escHtml(this._deviceT('device_settings_keys_bound'))}</div>`
            : `<div class="settings-section-desc">${this.escHtml(this._deviceT('device_settings_keys_following'))}</div>`;
        const pickerHtml = keys.length ? `
            <div style="margin:8px 0">${rows}</div>
            <div class="settings-actions">
                <button type="button" class="modal-btn primary" data-device-keys-set>${this.escHtml(this._deviceT('device_settings_keys_set'))}</button>
                ${bound ? `<button type="button" class="modal-btn" data-device-keys-clear>${this.escHtml(this._deviceT('device_settings_keys_clear'))}</button>` : ''}
            </div>` : '';
        bodyEl.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`${boundNote}
            ${pickerHtml}`);

        const status = (text) => {
            const section = bodyEl.closest('.ds-section');
            const el = section && section.querySelector('.device-settings-status');
            if (el) {
                el.textContent = text;
                el.classList.add('visible');
                clearTimeout(this._deviceKeysStatusTimer);
                this._deviceKeysStatusTimer = setTimeout(() => el.classList.remove('visible'), 2500);
            }
        };
        const invoke = this._shellInvoke();
        if (typeof invoke !== 'function') {
            bodyEl.textContent = this._deviceT('device_settings_keys_unavailable');
            return;
        }
        const setBtn = bodyEl.querySelector('[data-device-keys-set]');
        if (setBtn) {
            setBtn.addEventListener('click', async () => {
                const picked = bodyEl.querySelector('input[name="deviceKeysPick"]:checked');
                if (!picked) return;
                setBtn.disabled = true;
                try {
                    // The native side opens the forced identity-binding
                    // confirm window; we only paint the returned view.
                    await invoke('identity_device_binding_set', {
                        scope, deviceId: String(deviceId), keyId: picked.value,
                    });
                    status(this._deviceT('device_settings_keys_set_ok'));
                    void this._renderDeviceKeysSection(bodyEl, deviceId);
                } catch (e) {
                    status(String((e && e.message) || e));
                    setBtn.disabled = false;
                }
            });
        }
        const clearBtn = bodyEl.querySelector('[data-device-keys-clear]');
        if (clearBtn) {
            clearBtn.addEventListener('click', async () => {
                clearBtn.disabled = true;
                try {
                    await invoke('identity_device_binding_clear', {
                        scope, deviceId: String(deviceId),
                    });
                    status(this._deviceT('device_settings_keys_clear_ok'));
                    void this._renderDeviceKeysSection(bodyEl, deviceId);
                } catch (e) {
                    status(String((e && e.message) || e));
                    clearBtn.disabled = false;
                }
            });
        }
    }

    // ------------------------------------------------------------------
    // Per-device connection proxy (#3 三档 P2): which egress this device's
    // sessions use — follow the app-global tier, direct, system, or a
    // custom URL. All STATE lives in proxy_policy's local store
    // (omt_device_proxy_v1 — deliberately never user_prefs, design §1);
    // this section is only the picker plus the resolved readout. follow =
    // delete the entry (proxy_policy's contract).
    // ------------------------------------------------------------------
    _deviceProxyUiAvailable() {
        if (typeof window === 'undefined' || !window.__omtProxyPolicy) return false;
        const bridge = window.__omtShellBridge;
        const info = (bridge && typeof bridge.readShellInfo === 'function')
            ? bridge.readShellInfo(window) : null;
        return !!info && Number(info.contract_version || 0) >= 7;
    }

    _deviceProxySectionHtml(deviceId) {
        const policy = window.__omtProxyPolicy;
        if (!policy) return '';
        const override = policy.getDeviceProxyOverride(deviceId);
        const mode = override ? override.mode : 'follow';
        const url = override && override.mode === 'custom' ? override.url : '';
        const choice = (value, labelKey, descKey) => `
                <label class="settings-choice">
                    <input type="radio" name="deviceProxyMode" value="${value}"${mode === value ? ' checked' : ''}>
                    <strong>${this.escHtml(this._deviceT(labelKey))}</strong>
                    <div style="margin:4px 0 0 22px;font-size:11px;color:var(--omt-muted)">${this.escHtml(this._deviceT(descKey))}</div>
                </label>`;
        return `
            <div class="settings-choice-list" role="radiogroup" aria-label="${this.escAttr(this._deviceT('device_settings_proxy_section'))}">
                ${choice('follow', 'device_settings_proxy_follow', 'device_settings_proxy_follow_desc')}
                ${choice('none', 'device_settings_proxy_none', 'device_settings_proxy_none_desc')}
                ${choice('system', 'device_settings_proxy_system', 'device_settings_proxy_system_desc')}
                ${choice('custom', 'device_settings_proxy_custom', 'device_settings_proxy_custom_desc')}
            </div>
            <div class="modal-field" data-device-proxy-url-row style="display:none;margin-top:10px">
                <label for="deviceProxyUrl">${this.escHtml(this._deviceT('settings_proxy_url_label'))}</label>
                <input id="deviceProxyUrl" type="text" autocomplete="off" spellcheck="false"
                    placeholder="${this.escAttr(this._deviceT('settings_proxy_url_placeholder'))}" value="${this.escAttr(url)}">
                <div class="omta-update-hint">${this.escHtml(this._deviceT('settings_proxy_url_hint'))}</div>
            </div>
            <div class="st-row-desc" data-device-proxy-resolved style="margin-top:10px">${this.escHtml(this._deviceProxyResolvedText(deviceId))}</div>
            <div class="settings-proxy-warning" data-device-proxy-relay style="display:none;margin-top:8px">${this.escHtml(this._deviceT('device_settings_proxy_relay_note'))}</div>
            <div class="settings-actions" style="margin-top:10px">
                <button type="button" class="modal-btn primary ds-inline-save-legacy" data-ds-proxy-save>${this.tHtml ? this.tHtml('save') : 'Save'}</button>
            </div>`;
    }

    // One-line readout of resolveDeviceProxy: null = follow (the shell's
    // global tier decides), otherwise the resolved mode/URL.
    _deviceProxyResolvedText(deviceId) {
        const policy = window.__omtProxyPolicy;
        const resolved = policy ? policy.resolveDeviceProxy(deviceId) : null;
        let value;
        if (!resolved) value = this._deviceT('device_settings_proxy_resolved_global');
        else if (resolved.mode === 'custom') value = this._deviceT('device_settings_proxy_resolved_custom', { url: resolved.url });
        else if (resolved.mode === 'none') value = this._deviceT('device_settings_proxy_none');
        else value = this._deviceT('device_settings_proxy_system');
        return this._deviceT('device_settings_proxy_resolved_label', { value });
    }

    _wireDeviceProxySection(overlay, deviceId, showStatus, opts = {}) {
        const body = overlay.querySelector('[data-device-proxy-body]');
        if (!body) return;
        const markDirty = typeof opts.markDirty === 'function' ? opts.markDirty : () => {};
        const saveHandlers = opts.saveHandlers;
        const saveProxy = () => {
            const picked = body.querySelector('input[name="deviceProxyMode"]:checked');
            if (!picked) return true;
            let url = '';
            if (picked.value === 'custom') {
                url = (body.querySelector('#deviceProxyUrl')?.value || '').trim();
                // Same prefix precheck as proxy_policy's resolveDeviceProxy
                // and the settings panel — inline twin copy so this
                // fragment stays loadable standalone.
                if (!/^(http|socks5|socks5h):\/\/[^/\s]+/.test(url)) {
                    showStatus(body.closest('.ds-section'), this._deviceT('settings_proxy_url_invalid'));
                    return false;
                }
            }
            // follow deletes the entry; non-custom tiers carry no URL.
            window.__omtProxyPolicy.setDeviceProxyOverride(deviceId, picked.value, url);
            markDirty('proxy', false);
            showStatus(body.closest('.ds-section'), this._deviceT('device_settings_proxy_saved'));
            paint(); // resolved line + relay note follow the new state
            // #3 §0a-4 (P2 review P1-1): the tier change can flip the
            // relay-only gate for LIVE sessions — reconcile so an
            // engaged proxy tears existing UDP channels down now.
            this._applyP2pPrefChange?.();
            return true;
        };
        if (saveHandlers && typeof saveHandlers.set === 'function') {
            saveHandlers.set('proxy', saveProxy);
        }
        const paint = () => {
            body.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(this._deviceProxySectionHtml(deviceId));
            const syncUrlRow = () => {
                const picked = body.querySelector('input[name="deviceProxyMode"]:checked');
                const row = body.querySelector('[data-device-proxy-url-row]');
                if (row) row.style.display = picked && picked.value === 'custom' ? '' : 'none';
            };
            body.querySelectorAll('input[name="deviceProxyMode"]').forEach((r) => {
                r.addEventListener('change', () => {
                    syncUrlRow();
                    markDirty('proxy', true);
                });
            });
            body.querySelector('#deviceProxyUrl')?.addEventListener('input', () => markDirty('proxy', true));
            // §0a-4: an engaged proxy forces relay — the UDP data plane has
            // no proxy path and must not become the one leg that silently
            // bypasses the egress policy. follow/无 override defers to the
            // shell's global egress state.
            const relay = body.querySelector('[data-device-proxy-relay]');
            if (relay) {
                relay.style.display = window.__omtProxyPolicy.deviceProxyForcesRelay(deviceId) === true ? 'block' : 'none';
            }
            syncUrlRow();
            const saveBtn = body.querySelector('[data-ds-proxy-save]');
            saveBtn?.addEventListener('click', () => {
                saveProxy();
            });
        };
        paint();
    }

    /**
     * Can this device run the clipboard-image paste bridge at all? The
     * `file_paste_dir` op (drop dir creation) shipped in omtc 3.50.0.
     * Version-unknown devices are treated as unsupported rather than
     * guessing — the switch stays hidden and the reason is shown.
     */
    _deviceSupportsPasteImage(d) {
        const version = String((d && d.client_version) || '').trim();
        if (!version) return false;
        return this._compareVersions(version, '3.50.0') >= 0;
    }

    // ------------------------------------------------------------------
    // Per-device new-session defaults (cmd / args / cwd overrides).
    // Deliberately LOCAL-ONLY (localStorage `terminalDeviceSessionDefaults`,
    // keyed by deviceId): these values are executed on the device, so they
    // never travel through user_prefs — same trust rule as the per-OS
    // global doc (sessions.js _sessionDefaultsDoc) and the paste-image
    // authorization above. An empty field inherits the per-OS global
    // group; everything empty falls back to the platform default
    // (resolution in sessions.js _resolveNewSessionDefaults).
    // ------------------------------------------------------------------
    _deviceSessionOverrides() {
        let parsed = null;
        try { parsed = JSON.parse(localStorage.getItem('terminalDeviceSessionDefaults') || 'null'); } catch { parsed = null; }
        return (parsed && typeof parsed === 'object' && !Array.isArray(parsed)) ? parsed : {};
    }

    _deviceSessionOverride(deviceId) {
        if (!deviceId) return null;
        const raw = this._deviceSessionOverrides()[deviceId];
        if (!raw || typeof raw !== 'object') return null;
        const str = (v) => (typeof v === 'string' ? v.trim() : '');
        return { cmd: str(raw.cmd), args: str(raw.args), cwd: str(raw.cwd) };
    }

    _updateDeviceSessionOverride(deviceId, doc) {
        const map = this._deviceSessionOverrides();
        const norm = (v) => (typeof v === 'string' ? v.trim() : '');
        const cmd = norm(doc && doc.cmd);
        const args = norm(doc && doc.args);
        const cwd = norm(doc && doc.cwd);
        if (cmd || args || cwd) map[deviceId] = { cmd, args, cwd };
        else delete map[deviceId];
        try { localStorage.setItem('terminalDeviceSessionDefaults', JSON.stringify(map)); } catch { /* optional storage */ }
    }

    _buildDeviceInfoViewModel(d) {
        const isRevoked = d.status === 'revoked';
        const isActive = d.status === 'active';
        const isPending = !isActive && !isRevoked;
        const statusText = isRevoked ? this._deviceT('devices_status_revoked')
            : isPending ? this._deviceT('devices_status_pending')
            : this._deviceT('devices_status_active');
        const p2pOff = typeof this._p2pDisabledForDevice === 'function' ? this._p2pDisabledForDevice(d.id) : false;
        const derpMuxPath = this._deviceMuxMap?.get?.(d.id)?.ws?.transportPath || null;
        const derpP2pActive = !p2pOff && typeof derpMuxPath === 'string' && derpMuxPath.startsWith('p2p-');
        const p2pLive = !p2pOff && (derpP2pActive || (this.sessions || []).some(s => this._p2p && this._p2p.isActive(s.id) && s.device_id === d.id));
        const connectionState = d.connected
            ? (p2pLive ? this._deviceT('devices_status_online_p2p') : this._deviceT('devices_status_online'))
            : this._deviceT('devices_status_offline');
        const fmt = (v) => {
            if (!v) return this._deviceT('device_detail_unknown');
            const ms = Date.parse(v);
            return Number.isFinite(ms) ? new Date(ms).toLocaleString() : this._deviceT('device_detail_unknown');
        };
        const profile = (this._workspaceProfiles || []).find(p => p.id === d.profile_id);
        const directEndpoint = profile?.direct_device || d.direct_endpoint || null;
        const rawDirectAddr = directEndpoint?.address || '';
        const directAddr = (rawDirectAddr && rawDirectAddr !== '0.0.0.0:0' && rawDirectAddr !== '[::]:0') ? rawDirectAddr : '';
        const tsInfo = directEndpoint?.tailscale || null;
        const liveAddr = (d.remote_addr || '').trim();
        const ipLabel = liveAddr ? this._deviceT('device_detail_current_ip') : this._deviceT('device_detail_ip');
        const ipValue = liveAddr || (d.registered_ip && d.registered_ip !== '0.0.0.0:0' ? d.registered_ip : '');
        let p2pValue;
        if (p2pOff) {
            p2pValue = this._deviceT('device_status_p2p_disabled');
        } else if (derpP2pActive) {
            p2pValue = derpMuxPath;
        } else if (p2pLive) {
            const count = (this.sessions || []).filter(s => this._p2p && this._p2p.isActive(s.id) && s.device_id === d.id).length;
            p2pValue = this._deviceT('device_status_p2p_active', { count });
        } else {
            p2pValue = this._deviceT('device_status_p2p_none');
        }
        const accountName = typeof this._defaultDeviceGroup === 'function' ? this._defaultDeviceGroup(d) : '';
        const displayName = this._deviceDisplayNameOf(d);
        const rows = [];
        if (accountName) rows.push([this._deviceT('device_detail_account'), accountName]);
        if (directAddr) rows.push([this._deviceT('device_detail_direct_addr'), directAddr]);
        if (tsInfo && Array.isArray(tsInfo.derp_servers) && tsInfo.derp_servers.length > 0) {
            const derpSummary = tsInfo.derp_servers.map(s => s.url + (s.ip_derp ? ' [IP-DERP]' : '')).join(', ');
            rows.push([this._deviceT('device_detail_tailscale_derp'), derpSummary]);
            if (tsInfo.node_key) rows.push([this._deviceT('device_detail_tailscale_node_key'), tsInfo.node_key]);
        }
        if (ipValue && ipValue !== directAddr) rows.push([ipLabel, ipValue]);
        if (d.client_os) rows.push([this._deviceT('device_detail_os'), d.client_os]);
        rows.push([this._deviceT('device_detail_connection'), connectionState]);
        rows.push([this._deviceT('device_detail_status'), statusText]);
        rows.push([this._deviceT('device_detail_p2p'), p2pValue]);
        if (d.created_at) rows.push([this._deviceT('device_detail_registered'), fmt(d.created_at)]);
        if (d.last_seen_at) rows.push([this._deviceT('device_detail_last_seen'), fmt(d.last_seen_at)]);

        const idCopyHtml = d.id && this._tipCopyBtnHtml ? this._tipCopyBtnHtml(d.id) : '';
        const canUpgradeOmtc = Boolean(d.connected && d.status !== 'revoked' && !this._cachedSessionReason?.(d.id));
        const upgradeBtnTitle = canUpgradeOmtc
            ? this._deviceT('device_upgrade_omtc_title')
            : this._deviceT('device_upgrade_omtc_offline');
        const staticRowsHtml = `<div class="device-info-row"><dt>${this.escHtml(this._deviceT('device_detail_id'))}</dt><dd class="device-info-id-val"><span>${this.escHtml(d.id || '-')}</span>${idCopyHtml}</dd></div>`
            + rows.map(([k, v]) => `<div class="device-info-row"><dt>${this.escHtml(k)}</dt><dd>${this.escHtml(v)}</dd></div>`).join('');
        return {
            displayName,
            connectionState,
            connected: Boolean(d.connected),
            canUpgradeOmtc,
            upgradeBtnTitle,
            versionText: d.client_version || '-',
            staticRowsHtml,
        };
    }

    _syncOpenDeviceInfoModal(deviceId = null) {
        if (typeof document === 'undefined') return;
        const overlay = document.getElementById('deviceInfoModal');
        if (!overlay) return;
        const modalDeviceId = overlay.getAttribute('data-device-id');
        if (!modalDeviceId || (deviceId && modalDeviceId !== deviceId)) return;
        const d = (this.allDevices || []).find(x => x.id === modalDeviceId)
            || (this.devices || []).find(x => x.id === modalDeviceId);
        if (!d) return;
        const vm = this._buildDeviceInfoViewModel(d);
        const titleEl = overlay.querySelector('#deviceInfoTitle');
        if (titleEl) titleEl.textContent = vm.displayName;
        const badgeEl = overlay.querySelector('.device-info-badge');
        if (badgeEl) {
            badgeEl.textContent = vm.connectionState;
            badgeEl.className = `device-info-badge ${vm.connected ? 'is-online' : 'is-offline'}`;
        }
        const dl = overlay.querySelector('.device-info-dl');
        const versionRow = overlay.querySelector('[data-device-info-version-row]');
        if (dl && versionRow) {
            const temp = document.createElement('div');
            temp.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(vm.staticRowsHtml);
            while (dl.firstChild && dl.firstChild !== versionRow) {
                dl.removeChild(dl.firstChild);
            }
            const frag = document.createDocumentFragment();
            while (temp.firstChild) frag.appendChild(temp.firstChild);
            dl.insertBefore(frag, versionRow);
        }
        const verEl = overlay.querySelector('[data-device-info-version]');
        if (verEl && verEl.textContent !== vm.versionText) {
            verEl.textContent = vm.versionText;
        }
        const upgradeBtn = overlay.querySelector('[data-device-upgrade-omtc]');
        const restart = overlay.querySelector('[data-device-restart]');
        if (restart) restart.disabled = !vm.canUpgradeOmtc || upgradeBtn?.dataset.upgrading === '1';
        if (upgradeBtn && upgradeBtn.dataset.upgrading !== '1') {
            upgradeBtn.disabled = !vm.canUpgradeOmtc;
            upgradeBtn.title = vm.upgradeBtnTitle;
        }
    }

    _refreshDeviceLiveInfo(deviceId, { force = false, passive = true } = {}) {
        if (!deviceId) return Promise.resolve();
        const inflight = this._deviceInfoRefreshInflight ||= new Map();
        const existing = inflight.get(deviceId);
        if (existing) return existing;
        const refreshAt = this._deviceInfoRefreshAt ||= new Map();
        const now = Date.now();
        if (!force && (now - (refreshAt.get(deviceId) || 0)) < 5000) {
            return Promise.resolve();
        }
        refreshAt.set(deviceId, now);
        const task = (async () => {
            try {
                if (typeof this.fetchAllDevices === 'function') {
                    await this.fetchAllDevices();
                }
            } catch (_) {}
            this._syncOpenDeviceInfoModal?.(deviceId);
            const target = this._deviceViewerTarget?.(deviceId, this.allDevices)
                || this._deviceViewerTarget?.(deviceId, this.devices);
            if (target && typeof this._requestDeviceCatalog === 'function') {
                this._deviceCatalogCache?.delete(deviceId);
                const mux = this._deviceMuxMap?.get?.(deviceId);
                if (mux) mux.lastCatalogAt = 0;
                const prevPassive = this._deviceCatalogPassiveNext;
                this._deviceCatalogPassiveNext = passive;
                try {
                    await this._requestDeviceCatalog(target, null);
                } catch (_) {
                    // Offline or unreachable devices keep server-reported state.
                } finally {
                    this._deviceCatalogPassiveNext = prevPassive;
                }
            }
            this._syncOpenDeviceInfoModal?.(deviceId);
        })().finally(() => {
            if (inflight.get(deviceId) === task) inflight.delete(deviceId);
        });
        inflight.set(deviceId, task);
        return task;
    }

    showDeviceInfoModal(deviceId) {
        const d = (this.allDevices || []).find(x => x.id === deviceId)
            || (this.devices || []).find(x => x.id === deviceId);
        if (!d) return;
        document.getElementById('deviceInfoModal')?.remove();
        const vm = this._buildDeviceInfoViewModel(d);
        const devUpgradeHtml = this._renderDeviceUpgradeDevOptions(vm.canUpgradeOmtc);
        const versionRowHtml = `<div class="device-info-row" data-device-info-version-row><dt>${this.escHtml(this._deviceT('device_detail_version'))}</dt><dd class="device-info-version-val"><div class="device-info-version-line" data-device-version-line><span data-device-info-version>${this.escHtml(vm.versionText)}</span><span class="device-info-upgrade-actions" data-device-upgrade-actions><button type="button" class="modal-btn device-info-upgrade-btn" data-device-upgrade-omtc${vm.canUpgradeOmtc ? '' : ' disabled'} title="${this.escAttr(vm.upgradeBtnTitle)}">${this.escHtml(this._deviceT('device_upgrade_omtc'))}</button><button type="button" class="modal-btn device-info-upgrade-btn" data-device-restart hidden>${this.escHtml(this._deviceT('device_restart'))}</button></span></div>${devUpgradeHtml}<div class="device-info-upgrade-actions-slot" data-device-upgrade-actions-slot hidden></div><div data-device-holder-note class="device-info-upgrade-status" hidden></div><div class="device-info-upgrade-status" data-device-upgrade-status role="status" hidden></div></dd></div>`;
        const rowsHtml = vm.staticRowsHtml + versionRowHtml;

        const overlay = document.createElement('div');
        overlay.id = 'deviceInfoModal';
        overlay.setAttribute('data-device-id', d.id || '');
        overlay.className = 'modal-overlay';
        overlay.style.display = 'flex';
        overlay.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`
            <div class="modal-content device-info-modal" role="dialog" aria-modal="true" aria-labelledby="deviceInfoTitle">
                <div class="device-info-header">
                    <h3 id="deviceInfoTitle" class="device-info-title">${this.escHtml(vm.displayName)}</h3>
                    <span class="device-info-badge ${vm.connected ? 'is-online' : 'is-offline'}">${this.escHtml(vm.connectionState)}</span>
                </div>
                <dl class="device-info-dl">${rowsHtml}</dl>
                <div class="modal-actions device-info-actions">
                    <button type="button" class="modal-btn primary" data-device-info-close>${this.escHtml(this._deviceT('close'))}</button>
                </div>
            </div>`);
        this._dismissTransientMenusForDialog?.();
        document.body.appendChild(overlay);
        const pollState = { timer: null };
        const clearPoll = () => {
            if (pollState.timer) {
                clearTimeout(pollState.timer);
                pollState.timer = null;
            }
        };
        const close = () => {
            clearPoll();
            unreg();
            untrap();
            overlay.remove();
        };
        const unreg = (typeof this._registerPopupEscape === 'function')
            ? this._registerPopupEscape(overlay, close) : () => {};
        const untrap = (typeof this._trapModalFocus === 'function')
            ? this._trapModalFocus(overlay) : () => {};
        overlay.addEventListener('click', (e) => {
            if (e.target === overlay || e.target.closest('[data-device-info-close]')) {
                close();
                return;
            }
            if (e.target.closest('[data-device-upgrade-omtc]')) {
                void this._upgradeDeviceOmtcFromModal(d.id, overlay, pollState);
                return;
            }
            if (e.target.closest('[data-device-restart]')) {
                void this._upgradeDeviceOmtcFromModal(d.id, overlay, pollState, 'restart');
                return;
            }
            if (e.target.closest('[data-device-upgrade-copy]')) {
                void this._copyOmtcUpgradeCommand(overlay);
            }
        });
        const mirrorSel = overlay.querySelector('[data-device-upgrade-mirror]');
        const customInput = overlay.querySelector('[data-device-upgrade-mirror-custom]');
        if (mirrorSel && customInput) {
            mirrorSel.addEventListener('change', () => {
                const isCustom = mirrorSel.value === '__custom__';
                customInput.hidden = !isCustom;
                if (isCustom) customInput.focus?.();
            });
        }
        const devDetails = overlay.querySelector('[data-device-upgrade-dev]');
        const upgradeActionsEl = overlay.querySelector('[data-device-upgrade-actions]');
        const versionLineEl = overlay.querySelector('[data-device-version-line]');
        const actionsSlotEl = overlay.querySelector('[data-device-upgrade-actions-slot]');
        const syncUpgradeActionsPlacement = () => {
            if (!devDetails || !upgradeActionsEl || !versionLineEl || !actionsSlotEl) return;
            if (devDetails.open) {
                actionsSlotEl.appendChild(upgradeActionsEl);
                actionsSlotEl.hidden = false;
            } else {
                versionLineEl.appendChild(upgradeActionsEl);
                actionsSlotEl.hidden = true;
            }
        };
        if (devDetails) {
            devDetails.addEventListener('toggle', syncUpgradeActionsPlacement);
            syncUpgradeActionsPlacement();
        }
        window.__omtDropdowns?.mountOmtDropdownsIn?.(overlay);
        overlay.querySelector('[data-device-info-close]')?.focus?.({ preventScroll: true });
        void this._refreshDeviceLiveInfo(d.id, { force: true, passive: true }).then(() => {
            if (overlay.isConnected && !pollState.action) void this._upgradeDeviceOmtcFromModal(d.id, overlay, pollState, 'inspect');
        });
    }

    _omtcDevMirrorChoices() {
        const seen = new Set();
        const out = [];
        const push = (label, url) => {
            const clean = String(url || '').trim().replace(/\/+$/, '');
            if (!clean || seen.has(clean)) return;
            seen.add(clean);
            out.push({ label: label || clean, url: clean });
        };
        const all = typeof this._allMirrors === 'function' ? this._allMirrors() : [];
        for (const m of all) {
            if (!m || m.auto || !m.omtc) continue;
            const name = typeof this._mirrorDisplayName === 'function'
                ? this._mirrorDisplayName(m)
                : (m.label || m.id);
            push(name, m.omtc);
        }
        if (!out.length) {
            push('GitHub', 'https://github.com/oh-my-term/release-omtc/releases/latest/download');
            push('Gitee', 'https://gitee.com/oh-my-term/release-omtc/releases/download/latest');
            push('gh-proxy', 'https://gh-proxy.com/https://github.com/oh-my-term/release-omtc/releases/latest/download');
        }
        const savedSource = typeof this._readOmtcSource === 'function' ? this._readOmtcSource() : '';
        if (savedSource) push(savedSource, savedSource);
        return out;
    }

    _renderDeviceUpgradeDevOptions(canUpgrade) {
        const devMode = typeof this._developerMode === 'function'
            ? this._developerMode()
            : (() => { try { return localStorage.getItem('omt_developer_mode') === '1'; } catch (_) { return false; } })();
        if (!devMode) return '';
        const choices = this._omtcDevMirrorChoices();
        const optionsHtml = [
            `<option value="">${this.escHtml(this._deviceT('device_upgrade_mirror_default'))}</option>`,
            ...choices.map((c) => {
                const text = c.label && c.label !== c.url ? `${c.label} (${c.url})` : c.url;
                return `<option value="${this.escAttr(c.url)}">${this.escHtml(text)}</option>`;
            }),
            `<option value="__custom__">${this.escHtml(this._deviceT('device_upgrade_mirror_custom'))}</option>`,
        ].join('');
        const dis = canUpgrade ? '' : ' disabled';
        return `<details class="device-upgrade-dev" data-device-upgrade-dev>
            <summary class="device-upgrade-dev-summary">${this.escHtml(this._deviceT('device_upgrade_dev_options'))}</summary>
            <div class="device-upgrade-dev-body">
                <label class="device-upgrade-dev-field">
                    <span>${this.escHtml(this._deviceT('device_upgrade_mirror_label'))}</span>
                    <select class="omt-dd device-upgrade-dev-select" data-device-upgrade-mirror${dis}>${optionsHtml}</select>
                </label>
                <input type="url" class="device-upgrade-dev-input" data-device-upgrade-mirror-custom hidden${dis} autocomplete="off" autocapitalize="off" spellcheck="false" placeholder="${this.escAttr(this._deviceT('device_upgrade_mirror_placeholder'))}" aria-label="${this.escAttr(this._deviceT('device_upgrade_mirror_custom'))}">
                <label class="device-upgrade-dev-field">
                    <span>${this.escHtml(this._deviceT('device_upgrade_version_label'))}</span>
                    <input type="text" class="device-upgrade-dev-input" data-device-upgrade-version${dis} maxlength="80" autocomplete="off" autocapitalize="off" spellcheck="false" placeholder="${this.escAttr(this._deviceT('device_upgrade_version_placeholder'))}">
                </label>
            </div>
        </details>`;
    }

    _readDeviceUpgradeDevOptions(overlay) {
        const devEl = overlay?.querySelector?.('[data-device-upgrade-dev]');
        if (!devEl) return { ok: true, releaseHost: '', version: '' };
        const mirrorSel = devEl.querySelector('[data-device-upgrade-mirror]');
        const customInput = devEl.querySelector('[data-device-upgrade-mirror-custom]');
        const verInput = devEl.querySelector('[data-device-upgrade-version]');
        const selected = String(mirrorSel?.value || '').trim();
        let releaseHost = '';
        if (selected === '__custom__') {
            const raw = String(customInput?.value || '').trim();
            const normalized = typeof this._normalizeMirrorBase === 'function'
                ? this._normalizeMirrorBase(raw)
                : (() => {
                    try {
                        const u = new URL(raw.replace(/\/+$/, ''));
                        if (u.username || u.password || u.hash || u.search) return '';
                        const lo = /^(localhost|127\.0\.0\.1|\[::1\])$/.test(u.hostname);
                        if (u.protocol !== 'https:' && !(u.protocol === 'http:' && lo)) return '';
                        return (u.origin + (u.pathname === '/' ? '' : u.pathname)).replace(/\/+$/, '');
                    } catch (_) { return ''; }
                })();
            if (!normalized) {
                return { ok: false, error: this._deviceT('device_upgrade_mirror_invalid') };
            }
            releaseHost = normalized;
        } else if (selected) {
            releaseHost = selected.replace(/\/+$/, '');
        }
        const rawVer = String(verInput?.value || '').trim().replace(/^v/i, '');
        if (rawVer && !/^\d+\.\d+\.\d+(?:-[\w-]+(?:\.[\w-]+)*)?$/.test(rawVer)) {
            return { ok: false, error: this._deviceT('device_upgrade_version_invalid') };
        }
        return { ok: true, releaseHost, version: rawVer };
    }

    async _copyOmtcUpgradeCommand(overlay) {
        let cmd = 'omtc upgrade -y';
        const opts = this._readDeviceUpgradeDevOptions(overlay);
        if (opts.ok) {
            if (opts.releaseHost) cmd += ` --release-host ${opts.releaseHost}`;
            if (opts.version) cmd += ` --version ${opts.version}`;
        }
        try {
            if (window.__omtShellBridge && typeof window.__omtShellBridge.writeClipboardText === 'function') {
                await window.__omtShellBridge.writeClipboardText(window, this._shellInfo, { text: cmd });
            } else if (navigator.clipboard && navigator.clipboard.writeText) {
                await navigator.clipboard.writeText(cmd);
            } else {
                throw new Error('clipboard unavailable');
            }
            this.showToast?.(this._deviceT('copied'));
        } catch (_) {
            this.showToast?.(this._deviceT('copy_failed'));
        }
    }

    _supportsOmtcMaintenance(version) {
        const [major, minor, patch] = String(version).split('.').map(n => parseInt(n, 10));
        return major > 5 || (major === 5 && (minor > 9 || (minor === 9 && patch >= 3)));
    }

    async _upgradeDeviceOmtcFromModal(deviceId, overlay, pollState, action = 'upgrade') {
        const restart = overlay.querySelector('[data-device-restart]');
        const holderNote = overlay.querySelector('[data-device-holder-note]');
        const btn = overlay.querySelector('[data-device-upgrade-omtc]');
        const statusEl = overlay.querySelector('[data-device-upgrade-status]');
        const verEl = overlay.querySelector('[data-device-info-version]');
        if (!btn || btn.disabled || !statusEl) return;
        const device = (this.allDevices || []).find(x => x.id === deviceId)
            || (this.devices || []).find(x => x.id === deviceId);
        if (!device || !device.connected || device.status === 'revoked') return;

        const setStatus = (text, { error = false, showCopyCmd = false } = {}) => {
            if (!statusEl.isConnected) return;
            statusEl.hidden = !text;
            statusEl.classList.toggle('is-error', Boolean(error));
            statusEl.textContent = '';
            if (text) {
                const span = document.createElement('span');
                span.textContent = text;
                statusEl.appendChild(span);
            }
            if (showCopyCmd) {
                const copyBtn = document.createElement('button');
                copyBtn.type = 'button';
                copyBtn.className = 'modal-btn device-info-upgrade-copy-btn';
                copyBtn.setAttribute('data-device-upgrade-copy', '');
                copyBtn.textContent = this._deviceT('device_upgrade_omtc_copy_cmd');
                statusEl.appendChild(copyBtn);
            }
        };

        const beforeVersion = String(device.client_version || '').trim();
        const target = this._deviceViewerTarget?.(device.id, this.allDevices)
            || this._deviceViewerTarget?.(device.id, this.devices);
        if (action === 'inspect' && (!target || !beforeVersion || !this._supportsOmtcMaintenance(beforeVersion))) return;
        if (!target || typeof this._requestDeviceCatalog !== 'function') {
            if (action === 'inspect') return;
            setStatus(this._deviceT('device_upgrade_omtc_unsupported'), { error: false, showCopyCmd: true });
            return;
        }

        const tr = (key, vars) => this._deviceT(key, vars);
        const query = op => {
            const live = this._deviceViewerTarget?.(deviceId, this.allDevices)
                || this._deviceViewerTarget?.(deviceId, this.devices);
            if (!live) throw new Error(tr('device_upgrade_omtc_offline'));
            return this._requestDeviceCatalog(live, op);
        };
        const showRuntime = page => {
            const meta = page?.maintenance;
            if (page?.client_version && verEl) verEl.textContent = page.client_version;
            if (!meta?.instance) return;
            pollState.instance = meta.instance;
            pollState.holderPid = meta.holder_pid;
            restart.hidden = !meta.holder_pid;
            const older = meta.holder && meta.expected_holder && meta.holder !== meta.expected_holder;
            holderNote.hidden = !older;
            const note = meta.holder_activation === 'hibernate' ? 'device_holder_hibernate'
                : meta.holder_activation === 'idle' ? 'device_holder_idle'
                : meta.holder_activation === 'disconnected' ? 'device_holder_disconnected' : 'device_upgrade_holder';
            holderNote.textContent = older ? tr(note, { holder: meta.holder, expected: meta.expected_holder }) : '';
        };
        const restartFrom = pollState.instance;
        const holderBefore = pollState.holderPid;
        if (action === 'restart') {
            if (pollState.confirming || !restartFrom || restart.disabled || restart.hidden) return;
            pollState.confirming = true;
            restart.disabled = true;
            const ok = await this.showConfirm(tr('device_restart'),
                tr('device_restart_warning', { name: device.name || deviceId }),
                tr('device_restart_accept'), tr('cancel'));
            pollState.confirming = false;
            if (!overlay.isConnected) return;
            restart.disabled = btn.disabled;
            if (!ok || btn.disabled || pollState.instance !== restartFrom) return;
        }
        if (action === 'inspect') {
            let page;
            try { page = await query({ op: 'upgrade_omtc_status' }); } catch (_) { return; }
            if (!overlay.isConnected || pollState.action || !page?.maintenance) return;
            showRuntime(page);
            const { report, busy } = page.maintenance;
            if (!busy) {
                if (report?.installed && report.installed !== page.client_version && report.previous === page.client_version) {
                    setStatus(tr('device_upgrade_pending', { version: report.installed }));
                }
                return;
            }
            pollState.job = report?.job;
        }
        let upgradeDevOpts = { ok: true, releaseHost: '', version: '' };
        if (action === 'upgrade') {
            upgradeDevOpts = this._readDeviceUpgradeDevOptions(overlay);
            if (!upgradeDevOpts.ok) {
                setStatus(upgradeDevOpts.error, { error: true });
                return;
            }
        }
        pollState.action = action;
        btn.disabled = restart.disabled = true;
        btn.dataset.upgrading = '1';
        const reconnecting = action === 'restart';
        btn.textContent = tr(reconnecting ? 'device_upgrade_omtc' : 'device_upgrade_omtc_running');
        const finish = (text, options) => {
            setStatus(text, options);
            delete btn.dataset.upgrading;
            btn.textContent = tr('device_upgrade_omtc');
            btn.disabled = restart.disabled = false;
            this._syncOpenDeviceInfoModal(deviceId);
        };
        let before = beforeVersion;
        if (reconnecting) {
            setStatus(tr('device_restarting'));
            try {
                await query({ op: 'restart_omtc', instance: restartFrom, holder_pid: holderBefore, confirm_end_sessions: true });
            } catch (err) {
                // The old connection can close before its acknowledgement arrives.
                if (/^(restart_|upgrade_in_progress|failed to restart|cannot find executable)/.test(err.message)) {
                    return finish(tr('device_restart_unconfirmed'), { error: true });
                }
            }
        } else if (action === 'upgrade') {
            setStatus(tr('device_upgrade_omtc_requesting'));
            try {
                const req = { op: 'upgrade_omtc' };
                if (upgradeDevOpts.releaseHost) req.release_host = upgradeDevOpts.releaseHost;
                if (upgradeDevOpts.version) req.version = upgradeDevOpts.version;
                const page = await query(req);
                const result = page?.upgrade_result;
                before = result?.current_version || before;
                pollState.job = result?.job;
                if (result?.started === false && !result.job) return finish(tr('device_upgrade_omtc_in_progress'));
                setStatus(tr('device_upgrade_omtc_started'));
            } catch (err) {
                const msg = String(err?.message || err || '');
                if (/invalid catalog operation/i.test(msg)) return finish(tr('device_upgrade_omtc_unsupported'), { showCopyCmd: true });
                if (/session_catalog_unavailable/i.test(msg)) return finish(tr('device_upgrade_catalog_error'), { error: true, showCopyCmd: true });
                return finish(tr('device_upgrade_omtc_failed', { error: msg }), { error: true });
            }
        }
        const deadline = Date.now() + (reconnecting ? 60000 : 180000);
        const poll = async () => {
            if (!overlay.isConnected) return;
            try {
                const legacy = !pollState.job && !reconnecting;
                const page = await query(legacy ? null : { op: 'upgrade_omtc_status' });
                if (!overlay.isConnected) return;
                showRuntime(page);
                const version = page?.client_version;
                const meta = page?.maintenance;
                if (reconnecting) {
                    if (meta?.instance && meta.instance !== restartFrom && meta.holder_pid && meta.holder_pid !== holderBefore && version) {
                        return finish(tr('device_restart_done', { version }));
                    }
                } else if (legacy && version && before && version !== before) {
                    if (this._supportsOmtcMaintenance(version)) {
                        try { showRuntime(await query({ op: 'upgrade_omtc_status' })); } catch (_) {}
                    }
                    return finish(tr('device_upgrade_omtc_done', { version }));
                } else if (pollState.job && meta?.report?.job === pollState.job) {
                    const { state, installed, failed_stage: stage } = meta.report;
                    if (state === 'current' && !installed) return finish(tr('device_upgrade_current'));
                    if (installed && version === installed) return finish(tr('device_upgrade_omtc_done', { version }));
                    if (installed && !meta.busy) return finish(tr('device_upgrade_pending', { version: installed }));
                    if (state === 'failed') {
                        const key = stage === 'downloading' ? 'device_upgrade_download_failed'
                            : stage === 'installing' ? 'device_upgrade_install_failed' : 'device_upgrade_check_failed';
                        return finish(tr(key), { error: true });
                    }
                    if (state === 'downloading') setStatus(tr('device_upgrade_downloading'));
                    if (state === 'installing' || state === 'activating') setStatus(tr('device_upgrade_activating'));
                }
            } catch (_) { /* reconnect in progress */ }
            if (!overlay.isConnected) return;
            if (Date.now() >= deadline) return finish(reconnecting ? tr('device_restart_unconfirmed')
                : tr('device_upgrade_omtc_finished_unchanged', { version: verEl?.textContent || before }), { error: true });
            pollState.timer = setTimeout(poll, 3000);
        };
        if (overlay.isConnected) pollState.timer = setTimeout(poll, 1500);
    }

    _bindDirectEditor(section, d, details, markDirty) {
        const profileId = this._directDeviceProfileId(d);
        const profile = this._workspaceProfiles?.find(p => p.id === (d.profile_id || profileId));
        const own = !d.profile_id && this._shellInfo?.profile?.direct;
        let expected = d.direct_endpoint || profile?.direct_device || (own && {
            address: own.ws_url.includes('derp.omt.invalid/') ? '0.0.0.0:0' : details.address,
            fingerprint: own.fingerprint || '',
            tailscale: own.tailscale,
        });
        if (!expected || (!d.direct_endpoint && !profileId) || (d.profile_id && !profile)) return;
        const t = key => this._deviceT(key);
        const add = (parent, tag, text, cls) => {
            const el = document.createElement(tag);
            if (text) el.textContent = text;
            if (cls) el.className = cls;
            parent.append(el);
            return el;
        };
        const slot = section.querySelector('[data-direct-edit]');
        slot.replaceChildren();
        const form = add(slot, 'fieldset', '', 'ds-direct-editor');
        const input = (parent, key, value, tag = 'input') => {
            const label = add(parent, 'label', t(key), 'st-row-title');
            const el = add(label, tag, '', 'setup-text-input');
            el.value = value || '';
            el.spellcheck = false;
            return el;
        };
        const button = (parent, key, click) => {
            const el = add(parent, 'button', t(key), 'modal-btn');
            el.type = 'button';
            el.onclick = click;
            return el;
        };
        const addr = input(form, 'account_direct_address', this._directEndpointHasAddress(expected) ? expected.address : '');
        let ts = expected.tailscale;
        const node = input(form, 'add_device_ts_node_key_label', ts?.node_key);
        const rows = add(form, 'div', '', 'ds-direct-rows');
        const error = add(slot, 'div', '', 'ds-direct-error');
        error.setAttribute('role', 'alert');
        const changed = () => {
            error.textContent = '';
            markDirty('direct');
        };
        const addServer = (server = {}) => {
            const row = add(rows, 'div', '', 'ds-direct-server');
            const url = input(row, 'device_settings_direct_server', server.url);
            url.placeholder = 'txt://stun.ohmyterm.com';
            const port = input(row, 'device_settings_direct_port', server.stun_port?.toString());
            port.inputMode = 'numeric';
            port.placeholder = '3478';
            const syncPort = () => {
                port.disabled = /^txt:\/\//i.test(url.value.trim());
                port.placeholder = port.disabled ? 'DNS' : '3478';
            };
            url.oninput = syncPort;
            syncPort();
            button(row, 'remove', () => { row.remove(); changed(); });
        };
        const renderServers = () => {
            rows.replaceChildren();
            for (const server of ts?.derp_servers || []) addServer(server);
        };
        renderServers();
        button(form, 'device_settings_direct_add', () => addServer());
        const paste = add(form, 'details');
        add(paste, 'summary', t('device_settings_direct_paste'));
        const yaml = input(paste, 'device_settings_direct_config', '', 'textarea');
        yaml.rows = 4;
        button(paste, 'apply', () => {
            const parsed = this._parseDirectConfigPaste(yaml.value);
            const fp = expected.fingerprint || this._knownHostsLoad?.()?.[d.id]?.fingerprint;
            if (parsed.fpInvalid || (fp && parsed.fp && parsed.fp !== fp)) {
                error.textContent = t('device_settings_direct_mismatch');
                return;
            }
            if (!parsed.isYaml || !(parsed.addr || parsed.tailscale?.node_key)) {
                error.textContent = t('device_settings_direct_invalid');
                return;
            }
            if (parsed.addr && !parsed.addrs.includes(addr.value)) addr.value = parsed.addr;
            if (parsed.tailscale) {
                ts = parsed.tailscale;
                node.value = ts.node_key;
                renderServers();
            }
            yaml.value = '';
            paste.open = false;
            changed();
        });
        form.oninput = e => { if (e.target !== yaml) changed(); };
        return async () => {
            if (form.disabled) return false;
            try {
                const address = this._normalizeDirectAddress(addr.value).addr;
                const endpoint = { address: address || '0.0.0.0:0', fingerprint: expected.fingerprint };
                const node_key = node.value.trim();
                const derp_servers = Array.from(rows.children, row => {
                    const [host, port] = row.querySelectorAll('input');
                    const url = host.value.trim();
                    if (!url) throw Error(t('add_device_ts_derp_url_required'));
                    const server = { ...ts?.derp_servers.find(s => s.url === url), url };
                    if (!port.disabled) {
                        if (!port.value.trim()) delete server.stun_port;
                        else if (/^\d+$/.test(port.value.trim()) && Number(port.value) <= 65535) server.stun_port = Number(port.value);
                        else throw Error(t('device_settings_direct_bad_port'));
                    }
                    return server;
                });
                if (node_key || derp_servers.length) {
                    if (!node_key) throw Error(t('add_device_ts_node_key_required'));
                    if (!derp_servers.length) throw Error(t('add_device_ts_derp_url_required'));
                    endpoint.tailscale = { ...ts, node_key, derp_servers };
                    if (!endpoint.tailscale.tailscale_ip) delete endpoint.tailscale.tailscale_ip;
                } else if (!address) throw Error(t('add_device_direct_addr_required'));
                if (this._directEndpointWireId(endpoint) !== this._directEndpointWireId(expected)) {
                    throw Error(t('device_settings_direct_identity'));
                }
                form.disabled = true;
                if (d.direct_endpoint) {
                    const path = '/api/v1/devices/direct/' + encodeURIComponent(d.wire_id || d.id);
                    if (profile) await this._workspaceServerRequest(profile, 'PUT', path, { expected, endpoint });
                    else await this._serverApi('PUT', path, { expected, endpoint });
                    for (const device of [d, ...this.devices || [], ...this.allDevices || []]) {
                        if (device.id === d.id) device.direct_endpoint = endpoint;
                    }
                } else {
                    const prevSnapshotKey = this._sessionSnapshotKeys?.().get(profile ? profileId : '');
                    await this._hostInvoke('local_direct_device_update', { id: profileId, expected, endpoint });
                    if (profile) profile.direct_device = endpoint;
                    if (own) Object.assign(own, {
                        ws_url: this._directEndpointWsUrl(endpoint),
                        fingerprint: endpoint.fingerprint || '',
                        tailscale: endpoint.tailscale,
                    });
                    const nextSnapshotKey = this._sessionSnapshotKeys?.().get(profile ? profileId : '');
                    if (prevSnapshotKey && prevSnapshotKey !== nextSnapshotKey) {
                        try { localStorage.removeItem(prevSnapshotKey); } catch (_) {}
                    }
                }
                expected = endpoint;
                ts = endpoint.tailscale;
                error.textContent = '';
            } catch (err) {
                error.textContent = err.message || String(err);
                if (section.style.display === 'none') this.showToast?.(error.textContent);
                return false;
            } finally {
                form.disabled = false;
            }
            for (const cache of [this._deviceCatalogCache, this._deviceCatalogBackoff, this._deviceCatalogFailed]) cache?.delete(d.id);
            this._deviceMuxMap?.get(d.id)?.destroy(null, { code: 4000, reason: 'direct_endpoint_changed', wasClean: false });
            try {
                if (!d.direct_endpoint) {
                    if (own) await this._syncOwnShellProfile?.();
                    await this._loadWorkspaceProfiles?.();
                }
                await this.fetchDevices(false);
                await this.fetchAllDevices();
                await this.fetchSessions();
            } catch (err) {
                this.showToast?.(String(err));
            }
            return true;
        };
    }

    showDeviceSettingsModal(deviceId, modalOpts = {}) {
        this.hideDeviceContextMenu();
        const d = (this.allDevices || []).find(x => x.id === deviceId);
        if (!d) return;
        const displayName = this._deviceDisplayNameOf(d);
        const existing = document.querySelector('[data-device-settings-modal]');
        if (existing) existing.remove();

        const overlay = document.createElement('div');
        overlay.className = 'modal-overlay';
        overlay.dataset.deviceSettingsModal = '1';
        overlay.style.display = 'flex';
        const directDetails = this._deviceDirectDetails(d);
        const settingsProfile = this._workspaceProfiles?.find(p => p.id === d?.profile_id);
        const settingsLocalProfile = settingsProfile
            ? settingsProfile.direct_device
            : this._shellInfo?.profile?.direct;
        const canDeleteDevice = !settingsLocalProfile || !!this._directDeviceProfileId(d);
        const sections = this._deviceSettingsSections(d);
        const requestedTab = String(modalOpts?.initialTab || '').trim();
        const firstSectionId = (requestedTab && sections.some(s => s.id === requestedTab))
            ? requestedTab
            : (sections[0]?.id || 'p2p');
        const sectionLabel = this.escHtml(this._deviceT('device_settings_section_label'));
        const navHtml = sections.map(s =>
            `<button type="button" class="device-settings-nav-btn${s.id === firstSectionId ? ' active' : ''}" data-ds-tab="${s.id}">${this.escHtml(this._deviceT(s.labelKey))}</button>`
        ).join('');
        const mobileHtml = sections.map(s =>
            `<button type="button" role="option" class="${s.id === firstSectionId ? 'active' : ''}" aria-selected="${s.id === firstSectionId}" data-ds-tab="${s.id}">${this.escHtml(this._deviceT(s.labelKey))}</button>`
        ).join('');
        const directSectionHtml = directDetails ? `
                    <section class="ds-section" data-ds-section="direct">
                        <div class="settings-section-desc">
                            ${this.escHtml(this._deviceT('device_settings_direct_desc'))}
                        </div>
                        <div class="st-row-wide" data-direct-edit>
                            <div class="st-row-text">
                                <div class="st-row-title">${this.escHtml(this._deviceT('account_direct_address'))}</div>
                                <div class="st-row-desc" style="font-family:var(--omt-mono-font,monospace);word-break:break-all">${this.escHtml(directDetails.address)}</div>
                            </div>
                        </div>
                        <div class="st-row-wide">
                            <div class="st-row-text">
                                <div class="st-row-title">${this.escHtml(this._deviceT('device_settings_direct_fp'))}</div>
                                <div class="st-row-desc" style="font-family:var(--omt-mono-font,monospace);word-break:break-all">${this.escHtml(directDetails.fingerprint)}</div>
                            </div>
                        </div>
                        ${directDetails.source ? `
                        <div class="st-row-wide">
                            <div class="st-row-text">
                                <div class="st-row-title">${this.escHtml(this._deviceT('device_settings_direct_source'))}</div>
                                <div class="st-row-desc">${this.escHtml(directDetails.source)}</div>
                            </div>
                        </div>` : ''}
                        <div class="device-settings-status" role="status"></div>
                    </section>` : '';
        const p2pOff = typeof this.getP2pDisabledDevices === 'function'
            && this.getP2pDisabledDevices().has(deviceId);
        // Effective relay-first policy for this device (per-device override
        // falls back to the global pref / platform default).
        const relayFirstDev = typeof this.p2pRelayFirstForDevice === 'function'
            ? this.p2pRelayFirstForDevice(deviceId) : false;
        const relayFirstMap = typeof this.getP2pRelayFirstDevices === 'function'
            ? this.getP2pRelayFirstDevices() : {};
        const relayFirstOverridden = relayFirstMap[deviceId] === 'on' || relayFirstMap[deviceId] === 'off';
        const pasteSupported = this._deviceSupportsPasteImage(d);
        const pasteEnabled = pasteSupported && !this._pasteFileOffDevices().includes(deviceId);
        const sessionOver = this._deviceSessionOverride(deviceId) || { cmd: '', args: '', cwd: '' };
        const sessionField = (id, labelKey, hintKey, value, placeholder) => `
            <div class="modal-field">
                <label for="${id}">${this.escHtml(this._deviceT(labelKey))}</label>
                <input id="${id}" type="text" autocomplete="off" spellcheck="false"
                    value="${this.escAttr(value)}" placeholder="${this.escAttr(placeholder)}">
                <div style="font-size:11px;color:var(--omt-subtle);margin-top:4px">${this.escHtml(this._deviceT(hintKey))}</div>
            </div>`;
        const globalPermMode = this.getGlobalAcpPermissionMode();
        const globalPermLabel = this._acpPermissionModeLabel(globalPermMode);
        const devPermOverride = this.getDeviceAcpPermissionModeOverride(deviceId);
        const devAcpDefaultCwd = this.getDeviceAcpDefaultCwd(deviceId);
        const devAcpUseLast = this.getDeviceAcpUseLastSelection(deviceId);
        const deviceAgentsRaw = (this._deviceAcpAgents?.get?.(deviceId) || []).filter(a => a && a.id);
        const agentRows = deviceAgentsRaw.length
            ? deviceAgentsRaw.map(a => ({ id: a.id, name: a.name || a.id, available: a.available !== false }))
            : [
                { id: 'claude', name: 'Claude Code', available: true },
                { id: 'codex', name: 'Codex', available: true },
                { id: 'antigravity', name: 'Antigravity', available: true },
                { id: 'opencode', name: 'OpenCode', available: true },
                { id: 'pi', name: 'Pi', available: true },
                { id: 'qoder', name: 'Qoder', available: true },
            ];
        const deviceProviders = (this._deviceLlmProviders?.get?.(deviceId) || []).filter(p => p && p.id);
        const matchesAgent = (provider, agentId) => {
            const list = Array.isArray(provider?.agents) ? provider.agents : [];
            if (!list.length) return true;
            const norm = String(agentId || '').trim().toLowerCase();
            const isClaude = norm === 'claude' || norm === 'claude-code' || norm.startsWith('claude-');
            const isQoder = norm === 'qoder' || norm === 'qodercli' || norm === 'qcoder';
            return list.some(a => {
                const al = String(a || '').trim().toLowerCase();
                return al === norm
                    || (isClaude && (al === 'claude' || al === 'claude-code'))
                    || (isQoder && (al === 'qoder' || al === 'qodercli' || al === 'qcoder'));
            });
        };
        const builtinAgentModelPresets = {
            claude: [
                { id: 'claude-opus-4-6', name: 'Claude Opus 4.6' },
                { id: 'claude-sonnet-4-6', name: 'Claude Sonnet 4.6' },
                { id: 'claude-haiku-4-5', name: 'Claude Haiku 4.5' },
            ],
            codex: [
                { id: 'gpt-5.4', name: 'GPT-5.4' },
                { id: 'gpt-5.3-codex', name: 'GPT-5.3 Codex' },
                { id: 'gpt-5.2-codex', name: 'GPT-5.2 Codex' },
            ],
            antigravity: [
                { id: 'gemini-4-neon', name: 'Gemini 4 Neon' },
                { id: 'gemini-4-carbon', name: 'Gemini 4 Carbon' },
                { id: 'gemini-2.5-pro', name: 'Gemini 2.5 Pro' },
            ],
            opencode: [],
            pi: [],
            qoder: [],
        };
        const getModelsForAgentProvider = (agId, providerId) => {
            const normAgId = String(agId || '').trim().toLowerCase();
            const pid = String(providerId || '').trim();
            const list = [];
            const seen = new Set();
            const push = (id, name) => {
                const mid = String(id || '').trim();
                if (!mid || seen.has(mid)) return;
                seen.add(mid);
                list.push({ id: mid, name: String(name || mid).trim() || mid });
            };
            if (pid) {
                const latestProvs = (this._deviceLlmProviders?.get?.(deviceId) || []).filter(p => p && p.id);
                const prov = latestProvs.find(p => p.id === pid);
                if (prov) {
                    if (Array.isArray(prov.models)) {
                        for (const m of prov.models) push(m?.id, m?.display_name || m?.id);
                    }
                    if (prov.default_model) push(prov.default_model, prov.default_model);
                }
                return list;
            }
            const knownModels = this.getDeviceAcpKnownModels(deviceId, agId);
            const presetModels = builtinAgentModelPresets[normAgId]
                || (normAgId.startsWith('claude') ? builtinAgentModelPresets.claude : []);
            for (const m of [...knownModels, ...presetModels]) {
                if (typeof m === 'string') push(m, m);
                else push(m?.id, m?.name || m?.id);
            }
            return list;
        };
        const buildModelOptionsHtml = (agId, providerId, selectedModelId) => {
            const models = getModelsForAgentProvider(agId, providerId);
            const selId = String(selectedModelId || '').trim();
            if (selId && !models.some(m => m.id === selId)) {
                models.unshift({ id: selId, name: selId });
            }
            return `<option value=""${!selId ? ' selected' : ''}>${this.escHtml(this._deviceT('device_settings_acp_model_default_opt'))}</option>`
                + models.map(m => {
                    const label = m.name && m.name !== m.id ? `${m.name} (${m.id})` : m.id;
                    return `<option value="${this.escAttr(m.id)}"${selId === m.id ? ' selected' : ''}>${this.escHtml(label)}</option>`;
                }).join('')
                + `<option value="__custom__">${this.escHtml(this._deviceT('device_settings_acp_model_custom_opt'))}</option>`;
        };
        const acpPolicy = this._deviceAcpPolicies?.get?.(deviceId) || { idle_sleep_secs: 3600, memory_budget_pct: 20, max_auto_retries: 10 };
        const agentDefaultsRowsHtml = agentRows.map((ag) => {
            const saved = this.getDeviceAcpAgentDefaults(deviceId, ag.id);
            const matchingProvs = deviceProviders.filter(p => matchesAgent(p, ag.id));
            const hasSavedProv = Boolean(saved.provider_id && matchingProvs.some(p => p.id === saved.provider_id));
            const provOptsHtml = `<option value="">${this.escHtml(this._deviceT('acp_provider_default'))}</option>`
                + matchingProvs.map(p => {
                    const label = [p.name || p.id, p.default_model ? String(p.default_model).trim() : ''].filter(Boolean).join(' · ');
                    return `<option value="${this.escAttr(p.id)}"${saved.provider_id === p.id ? ' selected' : ''}>${this.escHtml(label)}</option>`;
                }).join('')
                + (saved.provider_id && !hasSavedProv
                    ? `<option value="${this.escAttr(saved.provider_id)}" selected>${this.escHtml(saved.provider_id)}</option>`
                    : '');
            const modelOptsHtml = buildModelOptionsHtml(ag.id, saved.provider_id, saved.model_id);
            const useProxy = acpPolicy.agent_proxy?.[ag.id] !== false;
            return `<details name="ds-agent" class="ds-acp-agent-default-row" data-ds-agent-id="${this.escAttr(ag.id)}">
                <summary class="ds-acp-agent-default-name"><span>${this.escHtml(ag.name)}${ag.available ? '' : ` <span class="ds-acp-agent-unavail">(${this.escHtml(this._deviceT('acp_agent_not_installed_short'))})</span>`}</span>
                    ${acpPolicy.agent_proxy ? `<small data-ds-proxy-state>${this.escHtml(this._deviceT(useProxy ? 'ds_proxy_auto' : 'ds_proxy_direct'))}</small>` : ''}
                </summary>
                <div class="ds-acp-agent-default-controls">
                    <select class="omt-dd ds-acp-agent-prov-sel" data-ds-agent-prov="${this.escAttr(ag.id)}" aria-label="${this.escAttr(ag.name + ' Provider')}">${provOptsHtml}</select>
                    <select class="omt-dd ds-acp-agent-model-sel" data-ds-agent-model-select="${this.escAttr(ag.id)}" aria-label="${this.escAttr(ag.name + ' Model')}">${modelOptsHtml}</select>
                </div>
                <input type="text" class="ds-acp-agent-model-input ds-acp-agent-model-custom" data-ds-agent-model="${this.escAttr(ag.id)}" autocomplete="off" spellcheck="false" value="${this.escAttr(saved.model_id)}" placeholder="${this.escAttr(this._deviceT('device_settings_acp_model_placeholder'))}" aria-label="${this.escAttr(ag.name + ' Custom Model')}" hidden>
                ${acpPolicy.agent_proxy ? `<label class="ds-proxy-switch">
                    <span>${this.escHtml(this._deviceT('ds_proxy'))}</span>
                    <span class="st-switch"><input type="checkbox" data-ds-agent-proxy${useProxy ? ' checked' : ''}><span></span></span>
                </label>` : ''}
            </details>`;
        }).join('');
        const recentCwdSet = new Set();
        const recentCwds = [];
        const addRecentCwd = (p) => {
            const clean = String(p || '').trim();
            if (!clean || recentCwdSet.has(clean)) return;
            recentCwdSet.add(clean);
            recentCwds.push(clean);
        };
        if (devAcpDefaultCwd) addRecentCwd(devAcpDefaultCwd);
        for (const dir of (this._loadDeviceRecentCwds?.(deviceId) || [])) addRecentCwd(dir);
        for (const s of (this.sessions || [])) {
            if (s?.device_id === deviceId && s?.cwd) addRecentCwd(s.cwd);
        }
        const CLI_AGENT_CHOICES = [
            { id: 'claude', label: 'Claude' },
            { id: 'codex', label: 'Codex' },
            { id: 'pi', label: 'Pi' },
            { id: 'opencode', label: 'OpenCode' },
            { id: 'agy', label: 'Antigravity' },
            { id: 'qoder', label: 'Qoder' },
        ];
        const mapAgentIdToCli = (raw) => {
            const k = String(raw || '').trim().toLowerCase();
            if (k === 'claude' || k === 'claude-code') return 'claude';
            if (k === 'codex') return 'codex';
            if (k === 'pi') return 'pi';
            if (k === 'opencode') return 'opencode';
            if (k === 'agy' || k === 'antigravity') return 'agy';
            if (k === 'qoder' || k === 'qodercli') return 'qoder';
            return 'claude';
        };
        const initialCliAgent = mapAgentIdToCli(modalOpts?.agentId);
        const initialCliProvider = (Array.isArray(deviceProviders) && deviceProviders[0]?.id)
            ? String(deviceProviders[0].id)
            : 'my-provider';
        const formatLlmCliCmd = (agent, provId) => {
            const ag = mapAgentIdToCli(agent);
            const pid = String(provId || '').trim() || 'my-provider';
            return `omtc agent ${ag} -p ${pid}`;
        };
        const llmCliExample = formatLlmCliCmd(initialCliAgent, initialCliProvider);
        const acpMemStats = this._deviceAcpMemoryStats?.get?.(deviceId) || null;
        const idlePresets = [60, 300, 600, 1800, 3600, 0];
        const idleIsCustom = !idlePresets.includes(acpPolicy.idle_sleep_secs);
        const memPresets = [0, 10, 20, 30, 40, 50, 60];
        const memIsCustom = !memPresets.includes(acpPolicy.memory_budget_pct);
        const retryVal = typeof acpPolicy.max_auto_retries === 'number' ? acpPolicy.max_auto_retries : 10;
        const retryPresets = [0, 3, 10, 30, -1];
        const retryIsCustom = !retryPresets.includes(retryVal);
        const fmtMemBytes = (b) => {
            const n = Number(b) || 0;
            if (n >= 1024 ** 3) return `${(n / (1024 ** 3)).toFixed(1)} GB`;
            if (n >= 1024 ** 2) return `${Math.round(n / (1024 ** 2))} MB`;
            return `${Math.round(n / 1024)} KB`;
        };
        const renderMemSummary = (stats) => {
            if (!stats || !stats.total_system_bytes) return '';
            return this._deviceT('device_settings_acp_mem_summary', {
                used: fmtMemBytes(stats.active_rss_bytes),
                budget: stats.budget_bytes > 0 ? fmtMemBytes(stats.budget_bytes) : this._deviceT('device_settings_acp_mem_off_short'),
                total: fmtMemBytes(stats.total_system_bytes),
                awake: stats.awake_sessions || 0,
                pinned: stats.keep_alive_sessions || 0,
            });
        };
        const supportsAcpPolicy = Boolean(this._deviceViewerTarget?.(deviceId));
        const canBrowseCwd = supportsAcpPolicy && typeof this._listDeviceDirectory === 'function';
        const cwdMenuItemsHtml = `<button type="button" class="ns-recent-cwd-chip${!devAcpDefaultCwd ? ' is-active' : ''}" role="option" data-ds-cwd-opt="" aria-selected="${!devAcpDefaultCwd ? 'true' : 'false'}">${this.escHtml(this._deviceT('device_settings_acp_cwd_default_opt'))}</button>`
            + recentCwds.map((dir) => `<button type="button" class="ns-recent-cwd-chip${devAcpDefaultCwd === dir ? ' is-active' : ''}" role="option" data-ds-cwd-opt="${this.escAttr(dir)}" title="${this.escAttr(dir)}" aria-selected="${devAcpDefaultCwd === dir ? 'true' : 'false'}">${this.escHtml(dir)}</button>`).join('');
        const agentPages = ['agents', 'general', 'providers'];
        if (supportsAcpPolicy) agentPages.push('runtime');
        const agentSectionHtml = `
            <div class="ds-agent-tabs">
                ${agentPages.map(page => `<button type="button" data-agent-page="${page}" aria-pressed="${page === 'agents'}">${this.escHtml(this._deviceT('ds_' + page))}</button>`).join('')}
            </div>
            <div data-agent-pane="agents">
            <div class="ar-line">
                <strong class="ar-grow">${this.escHtml(this._deviceT('ar_title'))}</strong>
                <button type="button" class="modal-btn" data-ar="skills">Skills</button>
                <button type="button" class="modal-btn" data-ar="mcp">MCP</button>
            </div>
                <p class="ds-acp-policy-hint">${this.escHtml(this._deviceT(acpPolicy.agent_proxy ? 'ds_proxy_hint' : 'ds_proxy_upgrade'))}</p>
                <div class="ds-acp-agent-defaults-list">${agentDefaultsRowsHtml}</div>
            </div>
            <div data-agent-pane="general" hidden>
            <div class="settings-section-desc">
                ${this.escHtml(this._deviceT('device_settings_acp_perm_desc'))}
                <div class="ds-acp-policy-hint">${this.escHtml(this._deviceT('device_settings_acp_synced_hint'))}</div>
            </div>
            <div class="modal-field">
                <label for="deviceSettingsAcpPerm">${this.escHtml(this._deviceT('device_settings_acp_perm_title'))}</label>
                <select id="deviceSettingsAcpPerm" class="omt-dd ns-acp-perm-select">
                    <option value="inherit"${devPermOverride === 'inherit' ? ' selected' : ''}>${this.escHtml(this._deviceT('acp_perm_mode_inherit', { mode: globalPermLabel }))}</option>
                    <option value="ask"${devPermOverride === 'ask' ? ' selected' : ''}>${this.escHtml(this._deviceT('acp_perm_mode_ask'))}</option>
                    <option value="auto_edit"${devPermOverride === 'auto_edit' ? ' selected' : ''}>${this.escHtml(this._deviceT('acp_perm_mode_auto_edit'))}</option>
                    <option value="yolo"${devPermOverride === 'yolo' ? ' selected' : ''}>${this.escHtml(this._deviceT('acp_perm_mode_yolo'))}</option>
                </select>
            </div>
            <div class="modal-field ds-acp-cwd-field">
                <label for="deviceSettingsAcpDefaultCwd">${this.escHtml(this._deviceT('device_settings_acp_default_cwd_label'))}</label>
                <div class="ds-acp-cwd-row">
                    <div class="ns-cwd-input-box has-recent">
                        <input id="deviceSettingsAcpDefaultCwd" type="text" autocomplete="off" spellcheck="false"
                            value="${this.escAttr(devAcpDefaultCwd)}"
                            placeholder="${this.escAttr(this._deviceT('device_settings_acp_default_cwd_placeholder'))}">
                        <button type="button" id="deviceSettingsAcpDefaultCwdMenuBtn" class="ns-cwd-recent-btn" aria-haspopup="listbox" aria-expanded="false" title="${this.escAttr(this._deviceT('device_settings_acp_cwd_recent_title'))}" aria-label="${this.escAttr(this._deviceT('device_settings_acp_cwd_recent_title'))}">▾</button>
                    </div>
                    ${canBrowseCwd ? `<button type="button" id="deviceSettingsAcpDefaultCwdBrowseBtn" class="modal-btn ds-acp-cwd-browse-btn">${this.escHtml(this._deviceT('browse') || 'Browse')}</button>` : ''}
                </div>
                <div id="deviceSettingsAcpDefaultCwdMenu" class="ns-recent-cwds-dropdown ds-acp-cwd-dropdown" role="listbox" hidden>${cwdMenuItemsHtml}</div>
                ${canBrowseCwd ? `<div id="deviceSettingsAcpCwdBrowser" class="ds-acp-cwd-browser" hidden>
                    <div class="ds-acp-cwd-browser-head">
                        <span id="deviceSettingsAcpCwdBrowserPath" class="ds-acp-cwd-browser-path"></span>
                        <div class="ds-acp-cwd-browser-actions">
                            <button type="button" id="deviceSettingsAcpCwdBrowserUp" class="modal-btn">..</button>
                            <button type="button" id="deviceSettingsAcpCwdBrowserPick" class="modal-btn primary">${this.escHtml(this._deviceT('cwd_browser_select_here') || 'Select')}</button>
                        </div>
                    </div>
                    <div id="deviceSettingsAcpCwdBrowserList" class="ds-acp-cwd-browser-list"></div>
                </div>` : ''}
                <div class="ds-acp-policy-hint">${this.escHtml(this._deviceT('device_settings_acp_default_cwd_hint'))}</div>
            </div>
            <div class="ds-acp-defaults-block">
                <div class="st-row-wide">
                    <div class="st-row-text">
                        <div class="st-row-title">${this.escHtml(this._deviceT('device_settings_acp_use_last_title'))}</div>
                        <div class="st-row-desc">${this.escHtml(this._deviceT('device_settings_acp_use_last_desc'))}</div>
                    </div>
                    <label class="st-switch">
                        <input type="checkbox" id="deviceSettingsAcpUseLast"${devAcpUseLast ? ' checked' : ''}>
                        <span></span>
                    </label>
                </div>
            </div>
            </div>
            <div data-agent-pane="providers" hidden>
                ${supportsAcpPolicy ? '<div class="ds-llm-providers-panel" data-ds-llm-providers-panel></div>' : ''}
                <div class="ds-acp-provider-guide" data-ds-cli-guide>
                    <div class="ds-acp-provider-guide-head">
                        <span>${this.escHtml(this._deviceT('device_settings_acp_provider_guide_title'))}</span>
                        <button type="button" class="modal-btn ds-acp-provider-copy-btn" data-ds-copy-llm-cmd>${this.escHtml(this._deviceT('device_upgrade_omtc_copy_cmd'))}</button>
                    </div>
                    <div class="ds-acp-policy-hint">${this.escHtml(this._deviceT('device_settings_acp_provider_guide_desc'))}</div>
                    <div class="ds-acp-provider-guide-controls">
                        <div class="ds-acp-provider-agent-pills" role="radiogroup" aria-label="${this.escAttr(this._deviceT('device_settings_acp_provider_guide_agent_aria'))}" data-ds-cli-agent-group>
                            ${CLI_AGENT_CHOICES.map((ch) => `<button type="button" class="ds-acp-provider-agent-pill${ch.id === initialCliAgent ? ' is-active' : ''}" data-ds-cli-agent="${this.escAttr(ch.id)}" aria-pressed="${ch.id === initialCliAgent ? 'true' : 'false'}">${this.escHtml(ch.label)}</button>`).join('')}
                        </div>
                        <div class="ds-acp-provider-guide-prov-wrap" data-ds-cli-prov-wrap${(Array.isArray(deviceProviders) && deviceProviders.length) ? '' : ' hidden'}>
                            <select class="omt-dd" data-ds-cli-provider aria-label="${this.escAttr(this._deviceT('device_settings_acp_provider_guide_prov_aria'))}">
                                ${(Array.isArray(deviceProviders) ? deviceProviders : []).map((p) => `<option value="${this.escAttr(p.id)}"${p.id === initialCliProvider ? ' selected' : ''}>${this.escHtml(p.name ? `${p.name} (${p.id})` : p.id)}</option>`).join('')}
                            </select>
                        </div>
                    </div>
                    <code class="ds-acp-provider-cmd" data-ds-cli-cmd>${this.escHtml(llmCliExample)}</code>
                </div>
            </div>
            <div data-agent-pane="runtime" hidden>
            ${supportsAcpPolicy ? `
            <div class="ds-acp-policy-block">
                <div class="modal-field">
                    <label for="deviceSettingsAcpIdleSleep">${this.escHtml(this._deviceT('device_settings_acp_idle_title'))}</label>
                    <select id="deviceSettingsAcpIdleSleep" class="omt-dd">
                        <option value="60"${acpPolicy.idle_sleep_secs === 60 ? ' selected' : ''}>${this.escHtml(this._deviceT('device_settings_acp_idle_1m'))}</option>
                        <option value="300"${acpPolicy.idle_sleep_secs === 300 ? ' selected' : ''}>${this.escHtml(this._deviceT('device_settings_acp_idle_5m'))}</option>
                        <option value="600"${acpPolicy.idle_sleep_secs === 600 ? ' selected' : ''}>${this.escHtml(this._deviceT('device_settings_acp_idle_10m'))}</option>
                        <option value="1800"${acpPolicy.idle_sleep_secs === 1800 ? ' selected' : ''}>${this.escHtml(this._deviceT('device_settings_acp_idle_30m'))}</option>
                        <option value="3600"${acpPolicy.idle_sleep_secs === 3600 ? ' selected' : ''}>${this.escHtml(this._deviceT('device_settings_acp_idle_1h'))}</option>
                        <option value="0"${acpPolicy.idle_sleep_secs === 0 ? ' selected' : ''}>${this.escHtml(this._deviceT('device_settings_acp_idle_unlimited'))}</option>
                        <option value="custom"${idleIsCustom ? ' selected' : ''}>${this.escHtml(this._deviceT('device_settings_acp_custom'))}</option>
                    </select>
                    <div id="deviceSettingsAcpIdleCustomRow" class="ds-acp-custom-row"${idleIsCustom ? '' : ' hidden'}>
                        <input id="deviceSettingsAcpIdleCustomMin" type="number" min="1" max="10080" value="${idleIsCustom ? Math.max(1, Math.round(acpPolicy.idle_sleep_secs / 60)) : 60}">
                        <span>${this.escHtml(this._deviceT('device_settings_acp_minutes_unit'))}</span>
                    </div>
                    <div class="ds-acp-policy-hint">${this.escHtml(this._deviceT('device_settings_acp_idle_desc'))}</div>
                </div>
                <div class="modal-field">
                    <label for="deviceSettingsAcpMemBudget">${this.escHtml(this._deviceT('device_settings_acp_mem_title'))}</label>
                    <select id="deviceSettingsAcpMemBudget" class="omt-dd">
                        <option value="0"${acpPolicy.memory_budget_pct === 0 ? ' selected' : ''}>${this.escHtml(this._deviceT('device_settings_acp_mem_off'))}</option>
                        <option value="10"${acpPolicy.memory_budget_pct === 10 ? ' selected' : ''}>10%</option>
                        <option value="20"${acpPolicy.memory_budget_pct === 20 ? ' selected' : ''}>${this.escHtml(this._deviceT('device_settings_acp_mem_20'))}</option>
                        <option value="30"${acpPolicy.memory_budget_pct === 30 ? ' selected' : ''}>30%</option>
                        <option value="40"${acpPolicy.memory_budget_pct === 40 ? ' selected' : ''}>40%</option>
                        <option value="50"${acpPolicy.memory_budget_pct === 50 ? ' selected' : ''}>50%</option>
                        <option value="60"${acpPolicy.memory_budget_pct === 60 ? ' selected' : ''}>60%</option>
                        <option value="custom"${memIsCustom ? ' selected' : ''}>${this.escHtml(this._deviceT('device_settings_acp_custom'))}</option>
                    </select>
                    <div id="deviceSettingsAcpMemCustomRow" class="ds-acp-custom-row"${memIsCustom ? '' : ' hidden'}>
                        <input id="deviceSettingsAcpMemCustomPct" type="number" min="5" max="80" value="${memIsCustom ? acpPolicy.memory_budget_pct : 20}">
                        <span>%</span>
                    </div>
                    <div class="ds-acp-policy-hint">${this.escHtml(this._deviceT('device_settings_acp_mem_desc'))}</div>
                    <div id="deviceSettingsAcpMemSummary" class="ds-acp-mem-summary"${acpMemStats && acpMemStats.total_system_bytes ? '' : ' hidden'}>${this.escHtml(renderMemSummary(acpMemStats))}</div>
                </div>
                <div class="modal-field">
                    <label for="deviceSettingsAcpMaxRetries">${this.escHtml(this._deviceT('device_settings_acp_retry_title'))}</label>
                    <select id="deviceSettingsAcpMaxRetries" class="omt-dd">
                        <option value="0"${retryVal === 0 ? ' selected' : ''}>${this.escHtml(this._deviceT('device_settings_acp_retry_off'))}</option>
                        <option value="3"${retryVal === 3 ? ' selected' : ''}>${this.escHtml(this._deviceT('device_settings_acp_retry_3'))}</option>
                        <option value="10"${retryVal === 10 ? ' selected' : ''}>${this.escHtml(this._deviceT('device_settings_acp_retry_10'))}</option>
                        <option value="30"${retryVal === 30 ? ' selected' : ''}>${this.escHtml(this._deviceT('device_settings_acp_retry_30'))}</option>
                        <option value="-1"${retryVal === -1 ? ' selected' : ''}>${this.escHtml(this._deviceT('device_settings_acp_retry_unlimited'))}</option>
                        <option value="custom"${retryIsCustom ? ' selected' : ''}>${this.escHtml(this._deviceT('device_settings_acp_custom'))}</option>
                    </select>
                    <div id="deviceSettingsAcpRetryCustomRow" class="ds-acp-custom-row"${retryIsCustom ? '' : ' hidden'}>
                        <input id="deviceSettingsAcpRetryCustomCount" type="number" min="1" max="1000" value="${retryIsCustom ? Math.max(1, retryVal) : 20}">
                        <span>${this.escHtml(this._deviceT('device_settings_acp_retry_times_unit'))}</span>
                    </div>
                    <div class="ds-acp-policy-hint">${this.escHtml(this._deviceT('device_settings_acp_retry_desc'))}</div>
                </div>
                <div class="settings-actions ds-inline-save-legacy">
                    <button type="button" class="modal-btn primary" data-ds-acp-policy-save>${this.tHtml ? this.tHtml('save') : 'Save'}</button>
                </div>
            </div>` : ''}</div>`;
        const sessionSectionHtml = `
            <div class="settings-section-desc">
                ${this.escHtml(this._deviceT('device_settings_session_desc'))}
            </div>
            ${sessionField('deviceSettingsSessionCmd', 'device_settings_session_cmd_label', 'device_settings_session_inherit_hint', sessionOver.cmd, 'bash')}
            ${sessionField('deviceSettingsSessionArgs', 'device_settings_session_args_label', 'device_settings_session_inherit_hint', sessionOver.args, '')}
            ${sessionField('deviceSettingsSessionCwd', 'device_settings_session_cwd_label', 'device_settings_session_inherit_hint', sessionOver.cwd, '/home/user')}
            <div class="settings-actions ds-inline-save-legacy">
                <button type="button" class="modal-btn primary" data-ds-session-save>${this.tHtml ? this.tHtml('save') : 'Save'}</button>
            </div>`;
        const pasteRowHtml = pasteSupported
            ? `<div class="st-row-wide">
                    <div class="st-row-text">
                        <div class="st-row-title">${this.escHtml(this._deviceT('device_settings_paste_title'))}</div>
                        <div class="st-row-desc">${this.escHtml(this._deviceT('device_settings_paste_desc'))}</div>
                    </div>
                    <label class="st-switch">
                        <input type="checkbox" id="deviceSettingsPasteOn" ${pasteEnabled ? 'checked' : ''}>
                        <span></span>
                    </label>
                </div>`
            : `<div class="st-row-wide">
                    <div class="st-row-text">
                        <div class="st-row-title">${this.escHtml(this._deviceT('device_settings_paste_title'))}</div>
                        <div class="st-row-desc">${this.escHtml(this._deviceT('device_settings_paste_desc_unsupported', {
                            version: String(d.client_version || '').trim() || this._deviceT('device_settings_paste_version_unknown'),
                        }))}</div>
                    </div>
                </div>`;
        overlay.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`<div class="modal-content device-settings-modal" role="dialog" aria-modal="true" aria-labelledby="deviceSettingsTitle">
            <h3 id="deviceSettingsTitle">${this.escHtml(this._deviceT('device_settings_title', { name: displayName }))}</h3>
            <div class="device-settings-layout">
                <div class="device-settings-nav" role="tablist" aria-label="${this.escAttr(this._deviceT('device_settings_section_label'))}">${navHtml}</div>
                <div class="device-settings-mobile-bar">
                    <button type="button" class="device-settings-mobile-trigger" aria-haspopup="listbox" aria-expanded="false" data-act="device-settings-mobile-menu">
                        <span class="dsmb-label" aria-hidden="true">${sectionLabel}</span>
                        <span class="dsmb-current">${this.escHtml(this._deviceT(sections[0]?.labelKey || 'device_settings_p2p_section'))}</span>
                        <span class="dsmb-chevron" aria-hidden="true">▾</span>
                    </button>
                </div>
                <div class="device-settings-mobile-menu" role="listbox" hidden>${mobileHtml}</div>
                <div class="device-settings-content">
                    ${directSectionHtml}
                    <section class="ds-section" data-ds-section="p2p"${directDetails ? ' style="display:none"' : ''}>
                        <div class="st-row-wide">
                            <div class="st-row-text">
                                <div class="st-row-title">${this.escHtml(this._deviceT('device_settings_p2p_disable_title'))}</div>
                                <div class="st-row-desc">${this.escHtml(this._deviceT('device_settings_p2p_disable_desc'))}</div>
                            </div>
                            <label class="st-switch">
                                <input type="checkbox" id="deviceSettingsP2pOff" ${p2pOff ? 'checked' : ''}>
                                <span></span>
                            </label>
                        </div>
                        ${directDetails ? '' : `<div class="st-row-wide">
                            <div class="st-row-text">
                                <div class="st-row-title">${this.escHtml(this._deviceT('device_settings_p2p_relay_first_title'))}</div>
                                <div class="st-row-desc">${this.escHtml(this._deviceT('device_settings_p2p_relay_first_desc'))}</div>
                            </div>
                            <label class="st-switch">
                                <input type="checkbox" id="deviceSettingsP2pRelayFirst" ${relayFirstDev ? 'checked' : ''}>
                                <span></span>
                            </label>
                        </div>
                        ${relayFirstOverridden ? `
                        <div class="st-row-wide">
                            <div class="st-row-text">
                                <div class="st-row-desc">${this.escHtml(this._deviceT('device_settings_p2p_relay_first_override'))}</div>
                            </div>
                            <button type="button" class="modal-btn" id="deviceSettingsP2pRelayFirstFollow">
                                ${this.escHtml(this._deviceT('device_settings_p2p_relay_first_follow'))}
                            </button>
                        </div>` : ''}`}
                        <div class="device-settings-status" role="status"></div>
                    </section>
                    <section class="ds-section" data-ds-section="agent" style="display:none">
                        ${agentSectionHtml}
                        <div class="device-settings-status" role="status"></div>
                    </section>
                    <section class="ds-section" data-ds-section="paste">
                        ${pasteRowHtml}
                        <div class="device-settings-status" role="status"></div>
                    </section>
                    <section class="ds-section" data-ds-section="session" style="display:none">
                        ${sessionSectionHtml}
                        <div class="device-settings-status" role="status"></div>
                    </section>
                    <section class="ds-section" data-ds-section="colors" style="display:none" data-device-color-editor></section>
                    ${this._deviceProxyUiAvailable() ? `
                    <section class="ds-section" data-ds-section="proxy" style="display:none">
                        <div class="settings-section-desc">
                            ${this.escHtml(this._deviceT('device_settings_proxy_desc'))}
                        </div>
                        <div data-device-proxy-body></div>
                        <div class="device-settings-status" role="status"></div>
                    </section>` : ''}
                    ${this._deviceKeyBindingUiAvailable() ? `
                    <section class="ds-section" data-ds-section="keys" style="display:none">
                        <div class="settings-section-desc">
                            ${this.escHtml(this._deviceT('device_settings_keys_desc'))}
                        </div>
                        <div data-device-keys-body>
                            <div class="settings-section-desc">${this.escHtml(this._deviceT('loading'))}</div>
                        </div>
                        <div class="device-settings-status" role="status"></div>
                    </section>` : ''}
                </div>
            </div>
            <div class="modal-actions ds-sticky-actions">
                ${canDeleteDevice ? `<button type="button" class="modal-btn danger ds-delete-btn" data-ds-delete>${this.escHtml(this._deviceT('device_delete_title'))}</button>` : ''}
                <span class="ds-unsaved-pill" data-ds-unsaved-pill hidden>${this.escHtml(this._deviceT('ds_unsaved_badge'))}</span>
                <span class="ds-save-feedback" data-ds-save-feedback hidden role="status" aria-live="polite"></span>
                <button type="button" class="modal-btn primary ds-sticky-save-btn" data-ds-save hidden>${this.tHtml ? this.tHtml('save') : 'Save'}</button>
                <button type="button" class="modal-btn" data-ds-close>${this.tHtml ? this.tHtml('close') : 'Close'}</button>
            </div>
            <div class="ds-unsaved-confirm" data-ds-unsaved-confirm hidden role="alertdialog" aria-modal="true">
                <div class="ds-unsaved-confirm-card">
                    <div class="ds-unsaved-confirm-title">${this.escHtml(this._deviceT('ds_unsaved_title'))}</div>
                    <div class="ds-unsaved-confirm-desc">${this.escHtml(this._deviceT('ds_unsaved_desc'))}</div>
                    <div class="ds-unsaved-confirm-actions">
                        <button type="button" class="modal-btn danger" data-ds-unsaved-discard>${this.escHtml(this._deviceT('ds_unsaved_discard'))}</button>
                        <button type="button" class="modal-btn" data-ds-unsaved-back>${this.escHtml(this._deviceT('ds_unsaved_back'))}</button>
                        <button type="button" class="modal-btn primary" data-ds-unsaved-save-exit>${this.escHtml(this._deviceT('ds_unsaved_save_exit'))}</button>
                    </div>
                </div>
            </div>
        </div>`);
        document.body.appendChild(overlay);

        let settled = false;
        overlay.querySelectorAll('[data-ar]').forEach(b => {
            b.onclick = () => this.openAgentResources(deviceId, agentRows.find(a => a.available)?.id,
                overlay.querySelector('#deviceSettingsAcpDefaultCwd')?.value || '', b.dataset.ar);
        });
        let currentTab = firstSectionId;
        const dirtySections = new Set();
        const stickySaveBtn = overlay.querySelector('[data-ds-save]');
        const saveFeedbackEl = overlay.querySelector('[data-ds-save-feedback]');
        const unsavedPill = overlay.querySelector('[data-ds-unsaved-pill]');
        const unsavedConfirm = overlay.querySelector('[data-ds-unsaved-confirm]');
        const saveHandlers = new Map();
        let saveFeedbackTimer = null;
        const showFooterSaveFeedback = (text) => {
            if (!saveFeedbackEl) return;
            saveFeedbackEl.textContent = text || this._deviceT('device_settings_saved_inline');
            saveFeedbackEl.hidden = false;
            clearTimeout(saveFeedbackTimer);
            saveFeedbackTimer = setTimeout(() => {
                saveFeedbackEl.hidden = true;
            }, 2600);
        };
        const syncFooterSaveState = () => {
            const hasDirty = dirtySections.size > 0;
            const tabSaveable = currentTab === 'session'
                || currentTab === 'agent'
                || (currentTab === 'connection' && this._deviceProxyUiAvailable());
            if (stickySaveBtn) {
                stickySaveBtn.hidden = !(tabSaveable || hasDirty);
                stickySaveBtn.classList.toggle('is-dirty', hasDirty);
            }
            if (unsavedPill) unsavedPill.hidden = !hasDirty;
        };
        const markDirty = (sectionKey, isDirty = true) => {
            if (isDirty) dirtySections.add(sectionKey);
            else dirtySections.delete(sectionKey);
            syncFooterSaveState();
        };
        if (directDetails) {
            const save = this._bindDirectEditor(overlay.querySelector('[data-ds-section="direct"]'), d, directDetails, markDirty);
            if (save) saveHandlers.set('direct', save);
        }
        const saveAllDirty = async () => {
            const targets = new Set(dirtySections);
            if (!targets.size) {
                if (currentTab === 'session' || currentTab === 'agent') targets.add(currentTab);
                else if (currentTab === 'connection' && this._deviceProxyUiAvailable()) targets.add('proxy');
            }
            let allOk = true;
            const ranHandlers = new Set();
            for (const key of targets) {
                const fn = saveHandlers.get(key);
                if (typeof fn === 'function') {
                    if (ranHandlers.has(fn)) {
                        dirtySections.delete(key);
                        continue;
                    }
                    ranHandlers.add(fn);
                    const ok = await fn();
                    if (ok === false) allOk = false;
                    else dirtySections.delete(key);
                } else {
                    dirtySections.delete(key);
                }
            }
            syncFooterSaveState();
            return allOk;
        };
        const closeImmediate = () => {
            if (settled) return;
            settled = true;
            overlay.remove();
            const cdp = window.__omt_cdp;
            if (cdp) {
                cdp.history.push({ type: 'device_settings', title: 'device settings', response: 'closed', timestamp: Date.now() });
                cdp._dismiss = null;
                cdp.pending = null;
                this._emitCdpEvent('modal_dismissed', { type: 'device_settings' });
            }
        };
        const close = () => {
            if (settled) return;
            if (dirtySections.size > 0 && unsavedConfirm) {
                unsavedConfirm.hidden = false;
                unsavedConfirm.querySelector('[data-ds-unsaved-save-exit]')?.focus?.();
                return;
            }
            closeImmediate();
        };
        overlay.querySelector('[data-ds-unsaved-back]')?.addEventListener('click', () => {
            if (unsavedConfirm) unsavedConfirm.hidden = true;
        });
        overlay.querySelector('[data-ds-unsaved-discard]')?.addEventListener('click', () => {
            dirtySections.clear();
            closeImmediate();
        });
        overlay.querySelector('[data-ds-unsaved-save-exit]')?.addEventListener('click', async () => {
            const ok = await saveAllDirty();
            if (ok) closeImmediate();
            else if (unsavedConfirm) unsavedConfirm.hidden = true;
        });
        stickySaveBtn?.addEventListener('click', async () => {
            const ok = await saveAllDirty();
            if (ok) showFooterSaveFeedback(this._deviceT('device_settings_saved_inline'));
        });

        const showSectionStatus = (sectionEl, text) => {
            const status = sectionEl?.querySelector?.('.device-settings-status');
            if (!status) return;
            status.textContent = text;
            status.classList.add('visible');
            clearTimeout(this._deviceSettingsStatusTimer);
            this._deviceSettingsStatusTimer = setTimeout(() => {
                status.classList.remove('visible');
            }, 2000);
        };
        const pages = overlay.querySelectorAll('[data-agent-page]');
        const activateAgentSubtab = (page) => {
            if (!page || !pages.length) return;
            const targetBtn = Array.from(pages).find(item => item.dataset.agentPage === page);
            if (!targetBtn) return;
            pages.forEach(item => item.setAttribute('aria-pressed', String(item === targetBtn)));
            overlay.querySelectorAll('[data-agent-pane]').forEach(pane => {
                pane.hidden = pane.dataset.agentPane !== page;
            });
        };
        pages.forEach(btn => btn.addEventListener('click', () => {
            activateAgentSubtab(btn.dataset.agentPage);
        }));

        let cliGuideAgent = initialCliAgent;
        let cliGuideProvider = initialCliProvider;
        let syncCliGuideProviders = null;
        const activate = (tab) => {
            currentTab = tab;
            overlay.querySelectorAll('[data-ds-tab]').forEach(btn => {
                const active = btn.getAttribute('data-ds-tab') === tab;
                btn.classList.toggle('active', active);
                if (btn.getAttribute('role') === 'option') {
                    btn.setAttribute('aria-selected', String(active));
                }
            });
            const menu = overlay.querySelector('.device-settings-mobile-menu');
            const trigger = overlay.querySelector('.device-settings-mobile-trigger');
            if (menu) menu.setAttribute('hidden', '');
            if (trigger) trigger.setAttribute('aria-expanded', 'false');
            const current = overlay.querySelector('.dsmb-current');
            const activeBtn = overlay.querySelector(`.device-settings-mobile-menu [data-ds-tab="${tab}"]`);
            if (current && activeBtn) current.textContent = activeBtn.textContent;
            overlay.querySelectorAll('.ds-section').forEach(section => {
                section.style.display = section.getAttribute('data-ds-section') === tab ? '' : 'none';
            });
            if (tab === 'colors') {
                const body = overlay.querySelector('[data-device-color-editor]');
                if (!body.firstChild) this._renderTerminalColorEditor(body, 'device', deviceId);
            }
            if (tab === 'agent') {
                if (modalOpts?.agentSubTab || modalOpts?.openAddProvider || modalOpts?.editProviderId) {
                    activateAgentSubtab(String(modalOpts?.agentSubTab || 'providers'));
                }
                const llmPanel = overlay.querySelector('[data-ds-llm-providers-panel]');
                if (llmPanel && !llmPanel._omtMounted) {
                    llmPanel._omtMounted = true;
                    this._mountDeviceLlmProviderManager(llmPanel, deviceId, showSectionStatus, overlay, {
                        getModelsForAgentProvider,
                        markDirty,
                        registerSaveHandler: (fn) => saveHandlers.set('llm_provider', fn),
                        deviceInfo: d,
                        openAddProvider: Boolean(modalOpts?.openAddProvider),
                        editProviderId: String(modalOpts?.editProviderId || '').trim(),
                        agentId: String(modalOpts?.agentId || '').trim(),
                        onProvidersChange: (latestProvs) => syncCliGuideProviders?.(latestProvs),
                    });
                }
            }
            syncFooterSaveState();
        };
        activate(firstSectionId);

        // B2-a: the keys section resolves its content on demand (registry +
        // scope are async; the modal shell renders synchronously).
        const keysBody = overlay.querySelector('[data-device-keys-body]');
        if (keysBody) {
            void this._renderDeviceKeysSection(keysBody, deviceId);
        }

        overlay.querySelectorAll('.device-settings-nav-btn').forEach(btn => {
            btn.addEventListener('click', () => activate(btn.getAttribute('data-ds-tab')));
        });
        // The mobile dropdown trigger toggles ONLY via the data-act delegate
        // (_toggleDeviceSettingsMobileMenu) — a second direct listener here
        // would double-toggle one tap (open and instantly re-close).
        overlay.querySelectorAll('.device-settings-mobile-menu [data-ds-tab]').forEach(btn => {
            btn.addEventListener('click', () => activate(btn.getAttribute('data-ds-tab')));
        });
        const p2pSwitch = overlay.querySelector('#deviceSettingsP2pOff');
        if (p2pSwitch) {
            p2pSwitch.addEventListener('change', () => {
                if (typeof this.setP2pDeviceDisabled === 'function') {
                    this.setP2pDeviceDisabled(deviceId, p2pSwitch.checked);
                }
                showSectionStatus(p2pSwitch.closest('.ds-section'), this._deviceT('device_settings_p2p_saved'));
            });
        }
        const relayFirstSwitch = overlay.querySelector('#deviceSettingsP2pRelayFirst');
        if (relayFirstSwitch) {
            relayFirstSwitch.addEventListener('change', () => {
                if (typeof this.setP2pRelayFirstDevice === 'function') {
                    // Persist an explicit per-device verdict; the checkbox shows
                    // the effective policy, so touching it is a deliberate
                    // override in either direction.
                    this.setP2pRelayFirstDevice(deviceId, relayFirstSwitch.checked ? 'on' : 'off');
                }
                showSectionStatus(relayFirstSwitch.closest('.ds-section'), this._deviceT('device_settings_p2p_saved'));
            });
        }
        const relayFirstFollow = overlay.querySelector('#deviceSettingsP2pRelayFirstFollow');
        if (relayFirstFollow) {
            const followSection = relayFirstFollow.closest('.ds-section');
            relayFirstFollow.addEventListener('click', () => {
                if (typeof this.setP2pRelayFirstDevice === 'function') {
                    this.setP2pRelayFirstDevice(deviceId, 'follow');
                }
                if (relayFirstSwitch && typeof this.getP2pRelayFirst === 'function') {
                    relayFirstSwitch.checked = this.getP2pRelayFirst();
                }
                relayFirstFollow.remove();
                showSectionStatus(followSection, this._deviceT('device_settings_p2p_saved'));
            });
        }
        const pasteSwitch = overlay.querySelector('#deviceSettingsPasteOn');
        if (pasteSwitch) {
            pasteSwitch.addEventListener('change', () => {
                // The per-paste confirm dialog is the consent point now, so
                // toggling needs no extra confirmation: ON is the default and
                // OFF simply reverts this device to native ^V passthrough.
                let list = this._pasteFileOffDevices().filter((x) => x !== deviceId);
                if (!pasteSwitch.checked) list.push(deviceId);
                this._updatePasteFileOffDevices(list);
                showSectionStatus(pasteSwitch.closest('.ds-section'), this._deviceT('device_settings_paste_saved'));
            });
        }
        const saveSessionSection = () => {
            this._updateDeviceSessionOverride(deviceId, {
                cmd: overlay.querySelector('#deviceSettingsSessionCmd')?.value || '',
                args: overlay.querySelector('#deviceSettingsSessionArgs')?.value || '',
                cwd: overlay.querySelector('#deviceSettingsSessionCwd')?.value || '',
            });
            markDirty('session', false);
            const sec = overlay.querySelector('.ds-section[data-ds-section="session"]');
            if (sec) showSectionStatus(sec, this._deviceT('device_settings_session_saved'));
            return true;
        };
        saveHandlers.set('session', saveSessionSection);
        ['#deviceSettingsSessionCmd', '#deviceSettingsSessionArgs', '#deviceSettingsSessionCwd'].forEach((sel) => {
            overlay.querySelector(sel)?.addEventListener('input', () => markDirty('session', true));
        });
        const sessionSave = overlay.querySelector('[data-ds-session-save]');
        if (sessionSave) {
            sessionSave.addEventListener('click', () => { saveSessionSection(); });
        }
        const acpPermSelect = overlay.querySelector('#deviceSettingsAcpPerm');
        if (acpPermSelect) {
            acpPermSelect.addEventListener('change', () => {
                this.setDeviceAcpPermissionModeOverride(deviceId, acpPermSelect.value);
                showSectionStatus(acpPermSelect.closest('.ds-section'), this._deviceT('device_settings_session_saved'));
            });
        }
        const acpDefaultCwdInput = overlay.querySelector('#deviceSettingsAcpDefaultCwd');
        const acpCwdMenuBtn = overlay.querySelector('#deviceSettingsAcpDefaultCwdMenuBtn');
        const acpCwdMenu = overlay.querySelector('#deviceSettingsAcpDefaultCwdMenu');
        const acpCwdBrowseBtn = overlay.querySelector('#deviceSettingsAcpDefaultCwdBrowseBtn');
        const acpCwdBrowser = overlay.querySelector('#deviceSettingsAcpCwdBrowser');
        const acpCwdBrowserPath = overlay.querySelector('#deviceSettingsAcpCwdBrowserPath');
        const acpCwdBrowserList = overlay.querySelector('#deviceSettingsAcpCwdBrowserList');
        const acpCwdBrowserUp = overlay.querySelector('#deviceSettingsAcpCwdBrowserUp');
        const acpCwdBrowserPick = overlay.querySelector('#deviceSettingsAcpCwdBrowserPick');
        const commitDefaultCwd = (val) => {
            const clean = String(val || '').trim();
            if (acpDefaultCwdInput) acpDefaultCwdInput.value = clean;
            this.setDeviceAcpDefaultCwd(deviceId, clean);
            if (acpCwdMenu) {
                acpCwdMenu.querySelectorAll('[data-ds-cwd-opt]').forEach((btn) => {
                    const active = (btn.getAttribute('data-ds-cwd-opt') || '') === clean;
                    btn.classList.toggle('is-active', active);
                    btn.setAttribute('aria-selected', String(active));
                });
            }
            if (acpDefaultCwdInput) {
                showSectionStatus(acpDefaultCwdInput.closest('.ds-section'), this._deviceT('device_settings_session_saved'));
            }
        };
        if (acpDefaultCwdInput) {
            acpDefaultCwdInput.addEventListener('input', () => markDirty('agent_cwd', true));
            acpDefaultCwdInput.addEventListener('change', () => {
                commitDefaultCwd(acpDefaultCwdInput.value);
                markDirty('agent_cwd', false);
            });
        }
        if (acpCwdMenuBtn && acpCwdMenu) {
            acpCwdMenuBtn.addEventListener('click', (ev) => {
                ev.preventDefault();
                ev.stopPropagation();
                const willOpen = acpCwdMenu.hidden;
                acpCwdMenu.hidden = !willOpen;
                acpCwdMenuBtn.setAttribute('aria-expanded', String(willOpen));
                if (willOpen && acpCwdBrowser) acpCwdBrowser.hidden = true;
            });
            acpCwdMenu.addEventListener('click', (ev) => {
                const btn = ev.target?.closest?.('[data-ds-cwd-opt]');
                if (!btn) return;
                ev.preventDefault();
                acpCwdMenu.hidden = true;
                acpCwdMenuBtn.setAttribute('aria-expanded', 'false');
                commitDefaultCwd(btn.getAttribute('data-ds-cwd-opt') || '');
            });
        }
        if (acpCwdBrowseBtn && acpCwdBrowser && acpCwdBrowserList) {
            let browserListing = null;
            const loadDsDir = async (targetPath) => {
                if (acpCwdBrowserPath) acpCwdBrowserPath.textContent = targetPath || '~';
                acpCwdBrowserList.textContent = this._deviceT('loading');
                if (acpCwdBrowserUp) acpCwdBrowserUp.disabled = true;
                if (acpCwdBrowserPick) acpCwdBrowserPick.disabled = true;
                try {
                    const listing = await this._listDeviceDirectory(deviceId, targetPath || '');
                    browserListing = listing;
                    if (acpCwdBrowserPath) {
                        acpCwdBrowserPath.textContent = listing?.cwd || targetPath || '~';
                        acpCwdBrowserPath.title = listing?.cwd || '';
                    }
                    if (acpCwdBrowserUp) acpCwdBrowserUp.disabled = !listing?.parent;
                    if (acpCwdBrowserPick) acpCwdBrowserPick.disabled = !listing?.cwd;
                    const frag = document.createDocumentFragment();
                    for (const entry of (listing?.entries || [])) {
                        if (!entry?.is_dir) continue;
                        const btn = document.createElement('button');
                        btn.type = 'button';
                        btn.className = 'ns-cwd-dir-item';
                        btn.textContent = entry.name;
                        btn.title = entry.path;
                        btn.addEventListener('click', () => { void loadDsDir(entry.path); });
                        frag.appendChild(btn);
                    }
                    if (!frag.childElementCount) {
                        const empty = document.createElement('div');
                        empty.className = 'ds-acp-policy-hint';
                        empty.textContent = this._deviceT('cwd_browser_no_subdirs') || 'No subdirectories';
                        frag.appendChild(empty);
                    }
                    acpCwdBrowserList.replaceChildren(frag);
                } catch (err) {
                    acpCwdBrowserList.textContent = String(err?.message || this._deviceT('cwd_browser_read_error') || 'Failed to read directory');
                }
            };
            acpCwdBrowseBtn.addEventListener('click', () => {
                const willOpen = acpCwdBrowser.hidden;
                acpCwdBrowser.hidden = !willOpen;
                if (willOpen) {
                    if (acpCwdMenu) acpCwdMenu.hidden = true;
                    if (acpCwdMenuBtn) acpCwdMenuBtn.setAttribute('aria-expanded', 'false');
                    void loadDsDir(acpDefaultCwdInput?.value?.trim() || '');
                }
            });
            acpCwdBrowserUp?.addEventListener('click', () => {
                if (browserListing?.parent) void loadDsDir(browserListing.parent);
            });
            acpCwdBrowserPick?.addEventListener('click', () => {
                if (browserListing?.cwd) {
                    acpCwdBrowser.hidden = true;
                    commitDefaultCwd(browserListing.cwd);
                }
            });
        }
        const acpUseLastSwitch = overlay.querySelector('#deviceSettingsAcpUseLast');
        if (acpUseLastSwitch) {
            acpUseLastSwitch.addEventListener('change', () => {
                this.setDeviceAcpUseLastSelection(deviceId, acpUseLastSwitch.checked);
                showSectionStatus(acpUseLastSwitch.closest('.ds-section'), this._deviceT('device_settings_session_saved'));
            });
        }
        overlay.querySelectorAll('.ds-acp-agent-default-row').forEach((row) => {
            const agId = row.getAttribute('data-ds-agent-id') || '';
            const proxy = row.querySelector('[data-ds-agent-proxy]');
            proxy?.addEventListener('change', async () => {
                const enabled = proxy.checked;
                proxy.disabled = true;
                try {
                    const result = await this.setDeviceAcpPolicy(deviceId, { agent_proxy: { [agId]: enabled } });
                    if (result?.acp_policy?.agent_proxy?.[agId] !== enabled) throw new Error();
                    row.querySelector('[data-ds-proxy-state]').textContent = this._deviceT(enabled ? 'ds_proxy_auto' : 'ds_proxy_direct');
                    showSectionStatus(row.closest('.ds-section'), this._deviceT('device_settings_session_saved'));
                } catch {
                    proxy.checked = !enabled;
                    showSectionStatus(row.closest('.ds-section'), this._deviceT('ds_proxy_error'));
                } finally {
                    proxy.disabled = false;
                }
            });
            const provSel = row.querySelector('[data-ds-agent-prov]');
            const modelSel = row.querySelector('[data-ds-agent-model-select]');
            const modelIn = row.querySelector('[data-ds-agent-model]');
            const commitRow = (modelVal) => {
                if (!agId) return;
                const cleanModel = String(modelVal || '').trim();
                if (modelIn) modelIn.value = cleanModel;
                this.setDeviceAcpAgentDefaults(deviceId, agId, {
                    provider_id: provSel?.value || '',
                    model_id: cleanModel,
                });
                showSectionStatus(row.closest('.ds-section'), this._deviceT('device_settings_session_saved'));
            };
            const rebuildModelOptions = (providerId, desiredModelId) => {
                if (!modelSel) return '';
                const models = getModelsForAgentProvider(agId, providerId);
                const cleanDesired = String(desiredModelId || '').trim();
                const validDesired = cleanDesired && models.some(m => m.id === cleanDesired) ? cleanDesired : '';
                modelSel.textContent = '';
                const defOpt = document.createElement('option');
                defOpt.value = '';
                defOpt.textContent = this._deviceT('device_settings_acp_model_default_opt');
                modelSel.appendChild(defOpt);
                for (const m of models) {
                    const opt = document.createElement('option');
                    opt.value = m.id;
                    opt.textContent = m.name && m.name !== m.id ? `${m.name} (${m.id})` : m.id;
                    modelSel.appendChild(opt);
                }
                const customOpt = document.createElement('option');
                customOpt.value = '__custom__';
                customOpt.textContent = this._deviceT('device_settings_acp_model_custom_opt');
                modelSel.appendChild(customOpt);
                modelSel.value = validDesired;
                if (modelIn) {
                    modelIn.value = validDesired;
                    modelIn.hidden = true;
                }
                window.__omtDropdowns?.mountOmtDropdownsIn?.(row);
                return validDesired;
            };
            provSel?.addEventListener('change', () => {
                const nextPid = provSel.value || '';
                const prevModel = modelSel && modelSel.value !== '__custom__'
                    ? modelSel.value
                    : (modelIn?.value || '');
                const nextModel = rebuildModelOptions(nextPid, prevModel);
                commitRow(nextModel);
            });
            modelSel?.addEventListener('change', () => {
                if (modelSel.value === '__custom__') {
                    if (modelIn) {
                        modelIn.hidden = false;
                        modelIn.focus();
                    }
                    markDirty('agent_model', true);
                    return;
                }
                if (modelIn) modelIn.hidden = true;
                commitRow(modelSel.value);
            });
            modelIn?.addEventListener('input', () => markDirty('agent_model', true));
            modelIn?.addEventListener('change', () => {
                const val = modelIn.value.trim();
                if (modelSel && val) {
                    let opt = [...modelSel.options].find(o => o.value === val);
                    if (!opt) {
                        opt = document.createElement('option');
                        opt.value = val;
                        opt.textContent = val;
                        const customOpt = [...modelSel.options].find(o => o.value === '__custom__');
                        modelSel.insertBefore(opt, customOpt || null);
                    }
                    modelSel.value = val;
                    modelIn.hidden = true;
                    window.__omtDropdowns?.mountOmtDropdownsIn?.(row);
                } else if (modelSel && !val) {
                    modelSel.value = '';
                    modelIn.hidden = true;
                    window.__omtDropdowns?.mountOmtDropdownsIn?.(row);
                }
                commitRow(val);
                markDirty('agent_model', false);
            });
        });
        const cliGuideCmdEl = overlay.querySelector('[data-ds-cli-cmd]');
        const cliGuideProvWrap = overlay.querySelector('[data-ds-cli-prov-wrap]');
        const cliGuideProvSel = overlay.querySelector('[data-ds-cli-provider]');
        const updateCliGuideCmd = () => {
            const cmd = formatLlmCliCmd(cliGuideAgent, cliGuideProvider);
            if (cliGuideCmdEl) cliGuideCmdEl.textContent = cmd;
            return cmd;
        };
        syncCliGuideProviders = (provs) => {
            const list = Array.isArray(provs) ? provs.filter((p) => p && p.id) : [];
            if (cliGuideProvSel && cliGuideProvWrap) {
                cliGuideProvSel.textContent = '';
                for (const p of list) {
                    const opt = document.createElement('option');
                    opt.value = String(p.id);
                    opt.textContent = p.name && p.name !== p.id ? `${p.name} (${p.id})` : String(p.id);
                    cliGuideProvSel.appendChild(opt);
                }
                cliGuideProvWrap.hidden = list.length === 0;
                if (list.length > 0) {
                    const kept = list.some((p) => String(p.id) === cliGuideProvider);
                    cliGuideProvider = kept ? cliGuideProvider : String(list[0].id);
                    cliGuideProvSel.value = cliGuideProvider;
                    window.__omtDropdowns?.mountOmtDropdownsIn?.(cliGuideProvWrap);
                } else {
                    cliGuideProvider = 'my-provider';
                }
            }
            updateCliGuideCmd();
        };
        overlay.querySelectorAll('[data-ds-cli-agent]').forEach((pill) => {
            pill.addEventListener('click', () => {
                cliGuideAgent = mapAgentIdToCli(pill.getAttribute('data-ds-cli-agent'));
                overlay.querySelectorAll('[data-ds-cli-agent]').forEach((other) => {
                    const active = other === pill;
                    other.classList.toggle('is-active', active);
                    other.setAttribute('aria-pressed', active ? 'true' : 'false');
                });
                updateCliGuideCmd();
            });
        });
        if (cliGuideProvSel) {
            cliGuideProvSel.addEventListener('change', () => {
                cliGuideProvider = String(cliGuideProvSel.value || '').trim() || 'my-provider';
                updateCliGuideCmd();
            });
        }
        const copyLlmBtn = overlay.querySelector('[data-ds-copy-llm-cmd]');
        if (copyLlmBtn) {
            copyLlmBtn.addEventListener('click', async () => {
                const cmd = updateCliGuideCmd();
                try {
                    if (window.__omtShellBridge && typeof window.__omtShellBridge.writeClipboardText === 'function') {
                        await window.__omtShellBridge.writeClipboardText(window, this._shellInfo, { text: cmd });
                    } else if (navigator.clipboard && navigator.clipboard.writeText) {
                        await navigator.clipboard.writeText(cmd);
                    }
                    this.showToast?.(this._deviceT('copied'));
                } catch (_) {
                    this.showToast?.(this._deviceT('copy_failed'));
                }
            });
        }
        const idleSel = overlay.querySelector('#deviceSettingsAcpIdleSleep');
        const idleCustomRow = overlay.querySelector('#deviceSettingsAcpIdleCustomRow');
        const idleCustomMin = overlay.querySelector('#deviceSettingsAcpIdleCustomMin');
        const memSel = overlay.querySelector('#deviceSettingsAcpMemBudget');
        const memCustomRow = overlay.querySelector('#deviceSettingsAcpMemCustomRow');
        const memCustomPct = overlay.querySelector('#deviceSettingsAcpMemCustomPct');
        const retrySel = overlay.querySelector('#deviceSettingsAcpMaxRetries');
        const retryCustomRow = overlay.querySelector('#deviceSettingsAcpRetryCustomRow');
        const retryCustomCount = overlay.querySelector('#deviceSettingsAcpRetryCustomCount');
        const memSummaryEl = overlay.querySelector('#deviceSettingsAcpMemSummary');
        const acpPolicySave = overlay.querySelector('[data-ds-acp-policy-save]');
        if (idleSel && idleCustomRow) {
            idleSel.addEventListener('change', () => {
                idleCustomRow.hidden = idleSel.value !== 'custom';
                markDirty('agent', true);
            });
        }
        idleCustomMin?.addEventListener('input', () => markDirty('agent', true));
        if (memSel && memCustomRow) {
            memSel.addEventListener('change', () => {
                memCustomRow.hidden = memSel.value !== 'custom';
                markDirty('agent', true);
            });
        }
        memCustomPct?.addEventListener('input', () => markDirty('agent', true));
        if (retrySel && retryCustomRow) {
            retrySel.addEventListener('change', () => {
                retryCustomRow.hidden = retrySel.value !== 'custom';
                markDirty('agent', true);
            });
        }
        retryCustomCount?.addEventListener('input', () => markDirty('agent', true));
        const saveAgentSection = async () => {
            if (acpDefaultCwdInput) {
                this.setDeviceAcpDefaultCwd(deviceId, acpDefaultCwdInput.value);
            }
            overlay.querySelectorAll('.ds-acp-agent-default-row').forEach((row) => {
                const agId = row.getAttribute('data-ds-agent-id') || '';
                const provSel = row.querySelector('[data-ds-agent-prov]');
                const modelIn = row.querySelector('[data-ds-agent-model]');
                if (agId && modelIn && !modelIn.hidden) {
                    this.setDeviceAcpAgentDefaults(deviceId, agId, {
                        provider_id: provSel?.value || '',
                        model_id: modelIn.value.trim(),
                    });
                }
            });
            if (!idleSel || !memSel) {
                markDirty('agent', false);
                return true;
            }
            const idleSecs = idleSel.value === 'custom'
                ? Math.max(60, Math.min(7 * 86400, Math.round(Number(idleCustomMin?.value || 60)) * 60))
                : Number(idleSel.value);
            const memPct = memSel.value === 'custom'
                ? Math.max(5, Math.min(80, Math.round(Number(memCustomPct?.value || 20))))
                : Number(memSel.value);
            const maxRetries = retrySel
                ? (retrySel.value === 'custom'
                    ? Math.max(1, Math.min(1000, Math.round(Number(retryCustomCount?.value || 10))))
                    : Number(retrySel.value))
                : undefined;
            if (acpPolicySave) acpPolicySave.disabled = true;
            if (stickySaveBtn) stickySaveBtn.disabled = true;
            try {
                const payload = {
                    idle_sleep_secs: idleSecs,
                    memory_budget_pct: memPct,
                };
                if (typeof maxRetries === 'number' && !Number.isNaN(maxRetries)) {
                    payload.max_auto_retries = maxRetries;
                }
                const res = await this.setDeviceAcpPolicy?.(deviceId, payload);
                if (memSummaryEl && res?.acp_memory_stats?.total_system_bytes) {
                    memSummaryEl.textContent = renderMemSummary(res.acp_memory_stats);
                    memSummaryEl.hidden = false;
                }
                markDirty('agent', false);
                markDirty('agent_cwd', false);
                markDirty('agent_model', false);
                const sec = overlay.querySelector('.ds-section[data-ds-section="agent"]');
                if (sec) showSectionStatus(sec, this._deviceT('device_settings_session_saved'));
                return true;
            } catch (err) {
                const msg = String(err?.message || err || '');
                const sec = overlay.querySelector('.ds-section[data-ds-section="agent"]');
                if (sec) {
                    showSectionStatus(
                        sec,
                        /invalid catalog operation/i.test(msg)
                            ? this._deviceT('device_settings_acp_policy_upgrade_hint')
                            : (msg || this._deviceT('device_settings_acp_policy_unsupported')),
                        true,
                    );
                }
                return false;
            } finally {
                if (acpPolicySave) acpPolicySave.disabled = false;
                if (stickySaveBtn) stickySaveBtn.disabled = false;
            }
        };
        saveHandlers.set('agent', saveAgentSection);
        saveHandlers.set('agent_cwd', saveAgentSection);
        saveHandlers.set('agent_model', saveAgentSection);
        if (acpPolicySave && idleSel && memSel) {
            acpPolicySave.addEventListener('click', () => { void saveAgentSection(); });
        }
        window.__omtDropdowns?.mountOmtDropdownsIn?.(overlay);
        // #3 P2: the connection-proxy section renders on demand inside its
        // body (the resolved readout and relay note re-paint after saves).
        if (this._deviceProxyUiAvailable()) {
            this._wireDeviceProxySection(overlay, deviceId, showSectionStatus, { markDirty, saveHandlers });
        }

        const deleteBtn = overlay.querySelector('[data-ds-delete]');
        if (deleteBtn) {
            deleteBtn.addEventListener('click', () => {
                close();
                void this.deleteDevice(deviceId, displayName);
            });
        }
        overlay.querySelector('[data-ds-close]').addEventListener('click', close);
        overlay.addEventListener('click', e => {
            if (e.target === overlay) {
                close();
                return;
            }
            overlay.querySelectorAll('[data-ds-llm-tpl-menu]:not([hidden])').forEach(menu => {
                if (!menu.closest('.ds-llm-tpl-section')?.contains(e.target)) {
                    menu.hidden = true;
                    menu.closest('.ds-llm-tpl-section')?.querySelector('[data-ds-llm-tpl-toggle]')?.setAttribute('aria-expanded', 'false');
                }
            });
            overlay.querySelectorAll('[data-ds-llm-think-menu]:not([hidden])').forEach(menu => {
                if (!menu.closest('.ds-llm-multi-dd')?.contains(e.target)) {
                    menu.hidden = true;
                    menu.closest('.ds-llm-multi-dd')?.querySelector('[data-ds-llm-think-toggle]')?.setAttribute('aria-expanded', 'false');
                }
            });
        });
        overlay.addEventListener('keydown', e => {
            if (e.key !== 'Escape') return;
            if (unsavedConfirm && !unsavedConfirm.hidden) {
                unsavedConfirm.hidden = true;
                return;
            }
            close();
        });

        const cdp = window.__omt_cdp;
        if (cdp) {
            cdp.pending = { type: 'device_settings', title: 'device settings', timestamp: Date.now() };
            cdp._dismiss = close;
            this._emitCdpEvent('modal_shown', { type: 'device_settings' });
        }
        setTimeout(() => {
            const first = overlay.querySelector('.device-settings-nav-btn') || overlay.querySelector('#deviceSettingsP2pOff');
            if (first) first.focus({ preventScroll: true });
        }, 0);
    }

    async authorizePubkeyForDevice(deviceId, displayName) {
        const parsed = await this._showAuthorizePubkeyModal(deviceId, displayName);
        if (!parsed) return;

        const helper = (typeof window !== 'undefined' && window.__omtAuthorizePubkey) || null;
        try {
            if (!helper || typeof helper.buildAuthorizePubkeyIntent !== 'function') {
                throw new Error(this._deviceT('authorize_pubkey_helper_unavailable'));
            }
            // B2-a: the AUTHORIZE signature must come from the device's
            // current effective (old) key, captured once and reused — this
            // is also the migration path that authorizes a newly registered
            // key BEFORE the device is re-bound to it (contract §5).
            const captured = await this._captureDeviceIdentity(deviceId, {
                key: 'unlock_identity_action_authorize',
            });
            let identityPubkeySsh;
            let identityKeyRef = null;
            if (captured) {
                identityPubkeySsh = captured.pubkeySsh;
                identityKeyRef = captured.keyRef;
            } else {
                identityPubkeySsh = await this._getIdentityPublicKeySSH({
                    key: 'unlock_identity_action_authorize',
                });
            }
            const identityPubkeyRaw = this._connectionPublicKey(identityPubkeySsh).raw;
            const device = this.allDevices?.find(d => d.id === deviceId) || this.devices?.find(d => d.id === deviceId);
            const intent_b64 = await helper.buildAuthorizePubkeyIntent({
                proto: this._Proto,
                deviceId: device?.wire_id || deviceId,
                targetPubkey: parsed.targetPubkey,
                identityPubkeyRaw,
                signWithIdentity: async msg => await this._signWithIdentity(msg, identityKeyRef),
            });
            // Contract §1.2 (r2 R2-4): the authorize signature must not
            // submit under a binding that moved while it was computed.
            if (captured && !(await this._identitySnapshotCurrent(captured))) {
                throw this._identityUnlockError('binding_changed',
                    this.t('identity_error_binding_changed'));
            }
            const response = await this.api('POST', '/api/v1/user/devices/' + encodeURIComponent(deviceId) + '/authorize-pubkey', { intent_b64 });
            if (!response) return;
            const fingerprint = (response && response.fingerprint) || parsed.fingerprint || '';
            const alreadyPresent = response.already_present === true
                || response.status === 'already_authorized'
                || response.status === 'already_present';
            const messageKey = alreadyPresent
                ? 'authorize_pubkey_already'
                : 'authorize_pubkey_success';
            let message = this._deviceT(messageKey, { device: displayName, fingerprint });
            if (response.warning) {
                message += '\n' + this._deviceT('authorize_pubkey_warning', { warning: response.warning });
            }
            await this.showMessage(
                this._deviceT('authorize_pubkey_title', { device: displayName }),
                message,
                'success',
            );
        } catch (e) {
            const message = String(e && e.message ? e.message : e);
            await this.showMessage(
                this._deviceT('error_title'),
                this._deviceT('authorize_pubkey_failed', { message }),
                'error',
            );
        }
    }

    _showAuthorizePubkeyModal(deviceId, displayName) {
        const helper = (typeof window !== 'undefined' && window.__omtAuthorizePubkey) || null;
        return new Promise(resolve => {
            const overlay = document.createElement('div');
            overlay.className = 'modal-overlay';
            overlay.dataset.authorizePubkeyModal = '1';
            overlay.style.display = 'flex';
            overlay.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`<div class="modal-content authorize-pubkey-modal" role="dialog" aria-modal="true" aria-labelledby="authorizePubkeyTitle">
                <h3 id="authorizePubkeyTitle">${this.escHtml(this._deviceT('authorize_pubkey_modal_title', { device: displayName }))}</h3>
                <div class="authorize-pubkey-device">${this.escHtml(deviceId)}</div>
                <p class="authorize-pubkey-explainer">${this.escHtml(this._deviceT('authorize_pubkey_modal_body'))}</p>
                <div class="setup-tabs authorize-pubkey-tabs" role="tablist">
                    <button type="button" class="setup-tab active" data-authorize-pubkey-tab="text" title="${this.escAttr(this._deviceT('authorize_pubkey_text_tab'))}" aria-label="${this.escAttr(this._deviceT('authorize_pubkey_text_tab'))}">${this.escHtml(this._deviceT('authorize_pubkey_text_tab'))}</button>
                    <button type="button" class="setup-tab" data-authorize-pubkey-tab="scan" title="${this.escAttr(this._deviceT('authorize_pubkey_scan_tab'))}" aria-label="${this.escAttr(this._deviceT('authorize_pubkey_scan_tab'))}">${this.escHtml(this._deviceT('authorize_pubkey_scan_tab'))}</button>
                    <button type="button" class="setup-tab" data-authorize-pubkey-tab="file" title="${this.escAttr(this._deviceT('authorize_pubkey_file_tab'))}" aria-label="${this.escAttr(this._deviceT('authorize_pubkey_file_tab'))}">${this.escHtml(this._deviceT('authorize_pubkey_file_tab'))}</button>
                </div>
                <div class="authorize-pubkey-pane active" data-authorize-pubkey-pane="text">
                    <textarea id="authorizePubkeyText" class="authorize-pubkey-text" spellcheck="false" placeholder="${this.escAttr(this._deviceT('authorize_pubkey_placeholder'))}"></textarea>
                </div>
                <div class="authorize-pubkey-pane" data-authorize-pubkey-pane="scan">
                    <label class="authorize-pubkey-picker">
                        <input id="authorizePubkeyImage" type="file" accept="image/*">
                        <span>${this.escHtml(this._deviceT('authorize_pubkey_select_image'))}</span>
                    </label>
                    <div class="authorize-pubkey-scan-hint">${this.escHtml(this._deviceT('authorize_pubkey_scan_hint'))}</div>
                </div>
                <div class="authorize-pubkey-pane" data-authorize-pubkey-pane="file">
                    <label class="authorize-pubkey-picker">
                        <input id="authorizePubkeyFile" type="file" accept=".pub,.txt,text/plain">
                        <span>${this.escHtml(this._deviceT('authorize_pubkey_select_file'))}</span>
                    </label>
                </div>
                <div id="authorizePubkeyPreview" class="authorize-pubkey-preview" style="display:none"></div>
                <div id="authorizePubkeyStatus" class="authorize-pubkey-status" aria-live="polite"></div>
                <div class="modal-actions">
                    <button type="button" class="modal-btn" id="authorizePubkeyCancel">${this.tHtml ? this.tHtml('cancel') : this.escHtml(this._deviceT('cancel'))}</button>
                    <button type="button" class="modal-btn primary" id="authorizePubkeyConfirm" disabled>${this.escHtml(this._deviceT('authorize_pubkey_confirm'))}</button>
                </div>
            </div>`);
            document.body.appendChild(overlay);

            const tabs = overlay.querySelectorAll('[data-authorize-pubkey-tab]');
            const panes = overlay.querySelectorAll('[data-authorize-pubkey-pane]');
            const textInput = overlay.querySelector('#authorizePubkeyText');
            const imageInput = overlay.querySelector('#authorizePubkeyImage');
            const fileInput = overlay.querySelector('#authorizePubkeyFile');
            const preview = overlay.querySelector('#authorizePubkeyPreview');
            const status = overlay.querySelector('#authorizePubkeyStatus');
            const confirmBtn = overlay.querySelector('#authorizePubkeyConfirm');
            const cancelBtn = overlay.querySelector('#authorizePubkeyCancel');
            let parsed = null;
            let settled = false;
            let inputVersion = 0;
            const bumpInputVersion = () => {
                inputVersion += 1;
                return inputVersion;
            };
            const isCurrentInputVersion = version => !settled && version === inputVersion;

            const clearParsed = () => {
                parsed = null;
                confirmBtn.disabled = true;
                preview.style.display = 'none';
                preview.textContent = '';
            };
            const setStatus = (message, kind = 'error') => {
                status.textContent = message || '';
                status.className = 'authorize-pubkey-status' + (message ? ' ' + kind : '');
            };
            const showParsed = (next) => {
                parsed = next;
                confirmBtn.disabled = false;
                preview.style.display = '';
                preview.textContent = this._deviceT('authorize_pubkey_fingerprint', { fingerprint: parsed.fingerprint });
                setStatus('');
            };
            const parsePayload = (payload) => {
                if (!helper || typeof helper.parseAuthorizePubkeyPayload !== 'function') {
                    throw new Error(this._deviceT('authorize_pubkey_helper_unavailable'));
                }
                showParsed(helper.parseAuthorizePubkeyPayload(payload));
            };
            const tryParseText = () => {
                bumpInputVersion();
                const value = (textInput.value || '').trim();
                clearParsed();
                if (!value) {
                    setStatus('');
                    return;
                }
                try {
                    parsePayload(value);
                } catch (e) {
                    setStatus(String(e && e.message ? e.message : e));
                }
            };
            const close = (value) => {
                if (settled) return;
                settled = true;
                overlay.remove();
                resolve(value);
            };

            tabs.forEach(tab => {
                tab.addEventListener('click', () => {
                    bumpInputVersion();
                    const name = tab.dataset.authorizePubkeyTab;
                    tabs.forEach(btn => btn.classList.toggle('active', btn === tab));
                    panes.forEach(pane => pane.classList.toggle('active', pane.dataset.authorizePubkeyPane === name));
                    clearParsed();
                    setStatus('');
                    if (name === 'text') tryParseText();
                });
            });

            textInput.addEventListener('input', tryParseText);
            imageInput.addEventListener('change', async () => {
                const version = bumpInputVersion();
                clearParsed();
                const file = imageInput.files && imageInput.files[0];
                if (!file) return;
                setStatus(this._deviceT('authorize_pubkey_reading_image'), 'loading');
                try {
                    const payload = await this._decodeAuthorizePubkeyImage(file, helper);
                    if (!isCurrentInputVersion(version)) return;
                    parsePayload(payload);
                } catch (e) {
                    if (!isCurrentInputVersion(version)) return;
                    setStatus(String(e && e.message ? e.message : e));
                }
            });
            fileInput.addEventListener('change', async () => {
                const version = bumpInputVersion();
                clearParsed();
                const file = fileInput.files && fileInput.files[0];
                if (!file) return;
                setStatus(this._deviceT('authorize_pubkey_reading_file'), 'loading');
                try {
                    const payload = await this._readAuthorizePubkeyTextFile(file);
                    if (!isCurrentInputVersion(version)) return;
                    parsePayload(payload);
                } catch (e) {
                    if (!isCurrentInputVersion(version)) return;
                    setStatus(String(e && e.message ? e.message : e));
                }
            });
            confirmBtn.addEventListener('click', () => {
                if (!parsed) {
                    setStatus(this._deviceT('authorize_pubkey_input_required'));
                    return;
                }
                close(parsed);
            });
            cancelBtn.addEventListener('click', () => close(null));
            overlay.addEventListener('click', e => {
                if (e.target === overlay) close(null);
            });
            overlay.addEventListener('keydown', e => {
                if (e.key === 'Escape') close(null);
            });

            if (!helper || typeof helper.parseAuthorizePubkeyPayload !== 'function') {
                setStatus(this._deviceT('authorize_pubkey_helper_unavailable'));
            }
            setTimeout(() => textInput.focus(), 0);
        });
    }

    _readAuthorizePubkeyTextFile(file) {
        return new Promise((resolve, reject) => {
            const reader = new FileReader();
            reader.onload = () => resolve(String(reader.result || ''));
            reader.onerror = () => reject(reader.error || new Error(this._deviceT('authorize_pubkey_reading_file')));
            reader.readAsText(file);
        });
    }

    async _decodeAuthorizePubkeyImage(file, helper) {
        if (typeof window !== 'undefined'
            && typeof window.BarcodeDetector === 'function'
            && typeof window.createImageBitmap === 'function') {
            let bitmap = null;
            try {
                bitmap = await window.createImageBitmap(file);
                const detector = new window.BarcodeDetector({ formats: ['qr_code'] });
                const codes = await detector.detect(bitmap);
                const qr = (codes || []).find(code => typeof code.rawValue === 'string' && code.rawValue.trim());
                if (qr) return qr.rawValue;
            } catch (e) {
                console.warn('authorizePubkeyForDevice: BarcodeDetector failed:', e);
            } finally {
                if (bitmap && typeof bitmap.close === 'function') bitmap.close();
            }
        }
        if (!helper || typeof helper.decodeQrFromImageData !== 'function') {
            throw new Error(this._deviceT('authorize_pubkey_no_qr'));
        }
        return helper.decodeQrFromImageData(await this._imageDataFromAuthorizePubkeyFile(file));
    }

    _imageDataFromAuthorizePubkeyFile(file) {
        return new Promise((resolve, reject) => {
            const url = URL.createObjectURL(file);
            const img = new Image();
            const cleanup = () => URL.revokeObjectURL(url);
            img.onload = () => {
                cleanup();
                try {
                    const canvas = document.createElement('canvas');
                    canvas.width = img.naturalWidth || img.width;
                    canvas.height = img.naturalHeight || img.height;
                    if (!canvas.width || !canvas.height) {
                        reject(new Error(this._deviceT('authorize_pubkey_no_qr')));
                        return;
                    }
                    const ctx = canvas.getContext('2d', { willReadFrequently: true });
                    if (!ctx) {
                        reject(new Error(this._deviceT('authorize_pubkey_no_qr')));
                        return;
                    }
                    ctx.drawImage(img, 0, 0, canvas.width, canvas.height);
                    resolve(ctx.getImageData(0, 0, canvas.width, canvas.height));
                } catch (e) {
                    reject(e);
                }
            };
            img.onerror = () => {
                cleanup();
                reject(new Error(this._deviceT('authorize_pubkey_no_qr')));
            };
            img.src = url;
        });
    }

    async renameDevice(id, currentName) {
        const name = await this.showPrompt(this._deviceT('device_rename_title'), this._deviceT('device_rename_prompt'), { defaultValue: currentName });
        if (name == null || name.trim() === '') return;
        return this._submitDeviceRename(id, name.trim());
    }

    // Shared submit path for the rename prompt AND the unverified-name dialog's
    // "confirm & re-sign" action (re-commits the CURRENT display name so omtc
    // signs it into signed_meta — #178 R13d follow-up).
    async _submitDeviceRename(id, trimmed) {
        const device = (this.allDevices || []).find(x => x.id === id)
            || (this.devices || []).find(x => x.id === id);
        const profile = this._workspaceProfiles?.find(p => p.id === device?.profile_id);
        const isDirect = !!(profile?.direct_device || device?.direct_endpoint || device?.direct_profile
            || device?.catalog_on_device || device?.relay_node_id != null
            || (typeof this._deviceViewerTarget === 'function' && !!this._deviceViewerTarget(id))
            || (!device?.profile_id && this._shellInfo?.profile?.direct));
        if (isDirect && typeof this._renameDeviceOnOmtc === 'function') {
            try {
                await this._renameDeviceOnOmtc(id, trimmed);
                await this.fetchAllDevices?.();
                void this.fetchSessions?.();
            } catch (e) {
                const msg = String(e && e.message ? e.message : e);
                this.showMessage(this._deviceT('error_title'),
                    this._errorCodeLine(e?.omtCode, this._deviceT('device_rename_failed', { message: msg })), 'error');
            }
            return;
        }
        // #66: build a signed RenameIntentBody so omtc can prove the rename
        // request originated from this user (not a compromised omts). Best-
        // effort: if the keypair / noble / proto are not ready, fall back
        // to legacy unsigned (omts grace window accepts with audit flag).
        let intent_b64 = null;
        try {
            intent_b64 = await this._buildDeviceRenameIntent(id, trimmed);
        } catch (e) {
            // omtn's native gate (issue #182) must never be bypassed by the
            // unsigned fallback: if the user's decision is pending or was
            // declined, surface it instead of silently sending unsigned.
            const gateMsg = String((e && e.message) || e);
            if (/confirmation (required|timed out|closed)|too many pending|identity intent signing/.test(gateMsg)
                || this._isIdentityFlowError?.(e)) {
                throw new Error(this._deviceT('identity_sign_confirm_pending'));
            }
            // #227: cancel/unavailable stops the rename with a visible
            // message — never an unsigned fallback.
            if (this._isIdentityUnlockError(e)) {
                this.showMessage(this.t('unlock_identity_title'), e.message, 'error');
                return;
            }
            console.warn('renameDevice: signed intent unavailable, falling back to unsigned:', e);
        }
        try {
            // Signed rename: omts relays a signed request to the online omtc,
            // which re-signs the (device, <id>, name) signed_meta entry.
            await this._postDeviceRename(id, trimmed, intent_b64);
            await this.fetchAllDevices();
            this._refreshSessionDeviceNames?.();
        } catch (e) {
            if (intent_b64 && this._isSignedMetaStaleRevError(e)) {
                try {
                    const retry_intent_b64 = await this._buildDeviceRenameIntent(id, trimmed);
                    await this._postDeviceRename(id, trimmed, retry_intent_b64);
                    await this.fetchAllDevices();
                    this._refreshSessionDeviceNames?.();
                    return;
                } catch (retryErr) {
                    e = retryErr;
                }
            }
            // `api` throws Error(bodyText || statusText); omts returns 409 with
            // a body mentioning "offline" when the omtc isn't connected.
            const msg = String(e && e.message ? e.message : e);
            if (/409|offline/i.test(msg)) {
                this.showMessage(this._deviceT('device_cannot_rename'),
                    this._errorCodeLine(e.omtCode, this._deviceT('error_device_offline')),
                    'error');
            } else {
                this.showMessage(this._deviceT('error_title'),
                    this._errorCodeLine(e.omtCode, this._deviceT('device_rename_failed', { message: msg })), 'error');
            }
        }
    }

    async revokeDevice(id, name) {
        if (!await this.showConfirm(this._deviceT('device_revoke_title'), this._deviceT('device_revoke_confirm', { name: name || id }))) return;
        try {
            await this.api('PUT', '/api/v1/user/devices/' + encodeURIComponent(id) + '/revoke');
            await this.fetchAllDevices();
        } catch (e) {
            this.showMessage(this._deviceT('error_title'),
                this._errorCodeLine(e.omtCode, this._deviceT('device_revoke_failed', { message: e.message })), 'error');
        }
    }

    async resumeDevice(id) {
        try {
            await this.api('PUT', '/api/v1/user/devices/' + encodeURIComponent(id) + '/resume');
            await this.fetchAllDevices();
        } catch (e) {
            this.showMessage(this._deviceT('error_title'),
                this._errorCodeLine(e.omtCode, this._deviceT('device_resume_failed', { message: e.message })), 'error');
        }
    }

    async deleteDevice(id, name) {
        const device = this.allDevices?.find(item => item.id === id);
        const directProfileId = this._directDeviceProfileId(device);
        if (!directProfileId) {
            if (device?.direct_endpoint) {
                const ok = await this.showConfirm(
                    this._deviceT('device_delete_title'),
                    this._deviceT('device_direct_delete_confirm', { name }),
                    { confirmLabel: this._deviceT('delete'), danger: true },
                );
                if (!ok) return;
            } else {
                // Destructive AND irreversible (sessions die with the row): the
                // confirm requires typing the device name, not just a click.
                const typed = await this.showTypeToConfirm(
                    this._deviceT('device_delete_title'),
                    this._deviceT('device_delete_type_prompt', { name }),
                    name,
                    { confirmLabel: this._deviceT('delete') },
                );
                if (!typed) return;
            }
        }
        try {
            if (directProfileId) {
                const snapshotKey = this._sessionSnapshotKeys?.().get(
                    this._shellInfo?.profile?.id === directProfileId ? '' : directProfileId,
                );
                await this._hostInvoke('local_direct_device_remove', { id: directProfileId });
                if (snapshotKey) {
                    try { localStorage.removeItem(snapshotKey); } catch (_) {}
                }
                if (this._shellInfo?.profile?.id === directProfileId) {
                    this._shellInfo = { ...this._shellInfo, profile: null };
                    this._workspacePrimaryUnavailable = true;
                }
                await this._loadWorkspaceProfiles();
                await this.fetchDevices(false);
                void this.fetchSessions();
            } else if (device?.direct_endpoint) {
                const profile = this._workspaceProfiles?.find(item => item.id === device.profile_id);
                const path = '/api/v1/devices/direct/' + encodeURIComponent(device.wire_id || id);
                if (profile) await this._workspaceServerRequest(profile, 'DELETE', path);
                else await this._serverApi('DELETE', path);
                await this.fetchDevices(false);
                void this.fetchSessions();
            } else {
                await this.api('DELETE', '/api/v1/user/devices/' + encodeURIComponent(id));
            }
            // Purge the deleted device from the synced UI prefs so ghost ids
            // don't accumulate in the group map or drag order, and from the
            // LOCAL p2p-off / paste-image lists (both local-only, see
            // getP2pDisabledDevices / _updatePasteFileOffDevices).
            const ui = this._deviceUiPrefs();
            const deviceGroups = { ...ui.deviceGroups };
            delete deviceGroups[id];
            this._updateDeviceUiPrefs({
                deviceGroups,
                deviceOrder: ui.deviceOrder.filter(x => x !== id),
            });
            this.setP2pDeviceDisabled(id, false);
            this._updatePasteFileOffDevices(this._pasteFileOffDevices().filter(x => x !== id));
            await this.fetchAllDevices();
        } catch (e) {
            if (/cancelled by user|declined/i.test(String(e?.message || e))) return;
            this.showMessage(this._deviceT('error_title'),
                this._errorCodeLine(e.omtCode, this._deviceT('device_delete_failed', { message: e.message })), 'error');
        }
    }

    // data-act handlers for devices.js-rendered rows and menus. Registered
    // from app.js _dataActTables(); nearest-match dispatch resolves child
    // actions (drag handle, status dot) before the row itself.
    _dataActDevices() {
        return {
            click: {
                // The detail tooltip is interactive (text selection for
                // copy): its own data-act no-ops so clicks inside it resolve
                // HERE — before the dot's toggle or the row's actions — and
                // a text-selection click can never flip or dismiss the tip.
                'device-status-tooltip': () => {},
                'tip-copy': (el) => {
                    if (this._copyTipTextValue) this._copyTipTextValue(el.getAttribute('data-arg-text'));
                },
                'device-status-dot': (el) => this._toggleDeviceTooltip(el),
                'device-group-header': (el) => this.toggleDeviceGroup(el.getAttribute('data-arg-group')),
                'device-unverified-info': (el) => {
                    const id = el.getAttribute('data-arg-id');
                    const name = el.getAttribute('data-arg-name') || '';
                    const reason = el.getAttribute('data-arg-reason') || '';
                    this.showUnverifiedNameDialog('device', reason, name).then(choice => {
                        if (choice === 'confirm' && name) this._submitDeviceRename(id, name);
                    });
                },
                'ctx-device-new-session': (el, event) => {
                    const rect = el.getBoundingClientRect();
                    const anchor = event.detail ? { x: event.clientX, y: event.clientY } : { x: rect.left, y: rect.top };
                    this.hideDeviceContextMenu();
                    if (this._deviceContextId) this.openTerminalForDevice(this._deviceContextId, anchor, 'terminal');
                },
                'ctx-device-trust': () => {
                    const id = this._deviceContextId;
                    this.hideDeviceContextMenu();
                    if (id) void this._trustAndLoadDeviceCatalog?.(id);
                },
                'ctx-device-new-agent-submenu': (el) => {
                    const devId = el.getAttribute('data-arg-device') || this._deviceContextId || '';
                    this._showCtxAgentSubmenu?.(devId, el, document.getElementById('deviceContextMenu'));
                },
                'device-trust-now': (el, ev) => {
                    ev.stopPropagation();
                    const id = el.getAttribute('data-arg-id');
                    if (id) void this._trustAndLoadDeviceCatalog?.(id);
                },
                'ctx-device-rename': () => {
                    this.hideDeviceContextMenu();
                    const d = this._deviceContextDevice();
                    if (d) this.renameDevice(d.id, this._deviceDisplayNameOf(d));
                },
                'ctx-device-authorize': () => {
                    this.hideDeviceContextMenu();
                    const d = this._deviceContextDevice();
                    if (d) this.authorizePubkeyForDevice(d.id, this._deviceDisplayNameOf(d));
                },
                'ctx-device-move-to-group': () => this.showDeviceMoveToGroupMenu(),
                'ctx-device-grant-osan': () => {
                    const d = this._deviceContextDevice();
                    this.hideDeviceContextMenu();
                    if (d) void this.openAgentGrantTargetDialog?.({ kind: 'device', id: d.id, name: this._deviceDisplayNameOf(d) });
                },
                'ctx-device-info': () => {
                    const id = this._deviceContextId;
                    this.hideDeviceContextMenu();
                    if (id) this.showDeviceInfoModal(id);
                },
                'ctx-device-settings': () => {
                    const id = this._deviceContextId;
                    this.hideDeviceContextMenu();
                    if (id) this.showDeviceSettingsModal(id);
                },
                'ctx-device-resume': () => {
                    this.hideDeviceContextMenu();
                    if (this._deviceContextId) this.resumeDevice(this._deviceContextId);
                },
                'ctx-device-revoke': () => {
                    this.hideDeviceContextMenu();
                    const d = this._deviceContextDevice();
                    if (d) this.revokeDevice(d.id, this._deviceDisplayNameOf(d));
                },
                'ctx-device-delete': () => {
                    this.hideDeviceContextMenu();
                    const d = this._deviceContextDevice();
                    if (d) this.deleteDevice(d.id, this._deviceDisplayNameOf(d));
                },
                'device-move-to-group': (el) => this.moveDeviceToGroupFromMenu(el.getAttribute('data-arg-group')),
                'device-move-to-new-group': () => this.moveDeviceToNewGroup(),
                'device-group-move': () => this.showDeviceGroupMoveMenu(),
                'device-group-move-pos': (el) => this._moveDeviceGroupToPosition(el.getAttribute('data-arg-pos')),
                'toggle-online-only-devices': () => this.toggleOnlineOnlyDevices(),
                'clear-device-search': () => {
                    const input = document.getElementById('deviceSearchInput');
                    if (input) { input.value = ''; input.focus(); }
                    this.renderDeviceList();
                },
                'clear-device-filters': () => {
                    const input = document.getElementById('deviceSearchInput');
                    if (input) input.value = '';
                    if (this._showOnlineOnlyDevices) this.toggleOnlineOnlyDevices();
                    else this.renderDeviceList();
                },
                'device-group-add': (el, ev) => {
                    ev.stopPropagation();
                    const g = el.getAttribute('data-arg-group') || '';
                    if (!g) {
                        void this.openAddClient?.({ target: 'direct' });
                    } else {
                        void this.openAddClient?.({ target: 'account', accountName: g });
                    }
                },
                'device-group-rename': () => this.renameDeviceGroup(),
                'device-group-delete': () => this.deleteDeviceGroup(),
                'device-settings-mobile-menu': (el) => this._toggleDeviceSettingsMobileMenu(el),
            },
            dblclick: {
                'device-status-tooltip': () => {},
                // Desktop affordance: double-click a device row = new session
                // (same shortcut as the new-session picker rows).
                'device-item': (el, event) => this.openTerminalForDevice(el.getAttribute('data-arg-id'),
                    { x: event.clientX, y: event.clientY }),
            },
            contextmenu: {
                // Right-click inside the tooltip is the browser's copy menu,
                // not the device context menu.
                'device-status-tooltip': () => {},
                'device-item': (el, ev) => {
                    ev.preventDefault();
                    this.showDeviceContextMenu(el.getAttribute('data-arg-id'), ev.clientX, ev.clientY, el);
                },
                'device-group-header': (el, ev) => {
                    ev.preventDefault();
                    this.showDeviceGroupMenu(el.getAttribute('data-arg-group'), ev.clientX, ev.clientY);
                },
                'device-drag-handle': (el, ev) => { ev.preventDefault(); ev.stopPropagation(); },
            },
            mousedown: {
                // Selecting tooltip text must not start anything else.
                'device-status-tooltip': (el, ev) => ev.stopPropagation(),
                'device-drag-handle': (el, ev) => ev.stopPropagation(),
            },
            touchstart: {
                'device-status-tooltip': (el, ev) => ev.stopPropagation(),
                'device-item': (el, ev) => this._startDeviceLongPress(ev, el.getAttribute('data-arg-id'), el),
                'device-drag-handle': (el, ev) => ev.stopPropagation(),
            },
            touchmove: {
                'device-item': () => this._cancelDeviceLongPress(),
            },
            touchend: {
                'device-item': () => this._cancelDeviceLongPress(),
            },
        };
    }

    _acpPermissionModeLabel(mode) {
        if (mode === 'yolo') return this._deviceT('acp_perm_mode_yolo');
        if (mode === 'auto_edit') return this._deviceT('acp_perm_mode_auto_edit');
        return this._deviceT('acp_perm_mode_ask');
    }

    getGlobalAcpPermissionMode() {
        try {
            const raw = String(localStorage.getItem('omt_acp_permission_mode_v1') || '').trim();
            if (raw === 'ask' || raw === 'auto_edit' || raw === 'yolo') return raw;
        } catch (_) {}
        return 'ask';
    }

    setGlobalAcpPermissionMode(mode) {
        const clean = (mode === 'auto_edit' || mode === 'yolo') ? mode : 'ask';
        try {
            localStorage.setItem('omt_acp_permission_mode_v1', clean);
        } catch (_) {}
    }

    _hydrateDeviceAcpSettingsFromPolicy(deviceId, policy) {
        if (!deviceId || !policy || typeof policy !== 'object') return;
        const perm = String(policy.permission_mode || 'inherit');
        this.setDeviceAcpPermissionModeOverride(deviceId, perm, { sync: false });
        this.setDeviceAcpDefaultCwd(deviceId, policy.default_cwd || '', { sync: false });
        const store = this._readDeviceAcpAgentDefaultsStore();
        const entry = store[deviceId] && typeof store[deviceId] === 'object' ? store[deviceId] : {};
        entry.use_last = Boolean(policy.use_last_selection);
        entry.agents = (policy.agent_defaults && typeof policy.agent_defaults === 'object')
            ? { ...policy.agent_defaults }
            : {};
        if (policy.last_selections && typeof policy.last_selections === 'object') {
            entry.last = { ...(entry.last || {}), ...policy.last_selections };
        }
        if (policy.known_models && typeof policy.known_models === 'object') {
            entry.known_models = { ...(entry.known_models || {}), ...policy.known_models };
        }
        store[deviceId] = entry;
        this._writeDeviceAcpAgentDefaultsStore(store);
    }

    _syncDeviceAcpSettingsPatch(deviceId, patch) {
        if (!deviceId || !patch || typeof patch !== 'object') return;
        const prev = this._deviceAcpPolicies?.get?.(deviceId);
        if (prev && typeof prev === 'object') {
            const next = { ...prev, _has_agent_settings: true };
            if (patch.permission_mode !== undefined) next.permission_mode = patch.permission_mode;
            if (patch.default_cwd !== undefined) next.default_cwd = patch.default_cwd;
            if (patch.use_last_selection !== undefined) next.use_last_selection = patch.use_last_selection;
            if (patch.agent_defaults !== undefined) next.agent_defaults = patch.agent_defaults;
            if (patch.last_selections !== undefined) {
                next.last_selections = { ...(next.last_selections || {}), ...patch.last_selections };
            }
            if (patch.known_models !== undefined) {
                next.known_models = { ...(next.known_models || {}), ...patch.known_models };
            }
            this._deviceAcpPolicies.set(deviceId, next);
        }
        if (typeof this.setDeviceAcpPolicy === 'function' && this._deviceViewerTarget?.(deviceId)) {
            Promise.resolve(this.setDeviceAcpPolicy(deviceId, patch)).catch(() => {});
        }
    }

    getDeviceAcpPermissionModeOverride(deviceId) {
        if (!deviceId) return 'inherit';
        const remote = this._deviceAcpPolicies?.get?.(deviceId);
        if (remote?._has_agent_settings) {
            const rv = remote.permission_mode;
            return (rv === 'ask' || rv === 'auto_edit' || rv === 'yolo') ? rv : 'inherit';
        }
        try {
            const map = JSON.parse(localStorage.getItem('omt_device_acp_perm_v1') || '{}');
            const val = map?.[deviceId];
            if (val === 'ask' || val === 'auto_edit' || val === 'yolo') return val;
        } catch (_) {}
        // Backward compatibility with v5.4.0 boolean YOLO default.
        try {
            const legacy = JSON.parse(localStorage.getItem('omt_device_acp_yolo') || '{}');
            if (legacy && legacy[deviceId]) return 'yolo';
        } catch (_) {}
        return 'inherit';
    }

    setDeviceAcpPermissionModeOverride(deviceId, mode, { sync = true } = {}) {
        if (!deviceId) return;
        const clean = (mode === 'ask' || mode === 'auto_edit' || mode === 'yolo') ? mode : 'inherit';
        try {
            const map = JSON.parse(localStorage.getItem('omt_device_acp_perm_v1') || '{}') || {};
            if (clean !== 'inherit') {
                map[deviceId] = clean;
            } else {
                delete map[deviceId];
            }
            localStorage.setItem('omt_device_acp_perm_v1', JSON.stringify(map));
            // Keep legacy key clear once migrated so removing an override truly inherits global.
            const legacy = JSON.parse(localStorage.getItem('omt_device_acp_yolo') || '{}') || {};
            if (legacy && deviceId in legacy) {
                delete legacy[deviceId];
                localStorage.setItem('omt_device_acp_yolo', JSON.stringify(legacy));
            }
        } catch (_) {}
        if (sync) {
            this._syncDeviceAcpSettingsPatch(deviceId, { permission_mode: clean });
        }
    }

    getDeviceAcpDefaultCwd(deviceId) {
        if (!deviceId) return '';
        const remote = this._deviceAcpPolicies?.get?.(deviceId);
        if (remote?._has_agent_settings) {
            return typeof remote.default_cwd === 'string' ? remote.default_cwd.trim() : '';
        }
        try {
            const map = JSON.parse(localStorage.getItem('omt_device_acp_default_cwd_v1') || '{}');
            const val = map?.[deviceId];
            return typeof val === 'string' ? val.trim() : '';
        } catch (_) {
            return '';
        }
    }

    setDeviceAcpDefaultCwd(deviceId, cwd, { sync = true } = {}) {
        if (!deviceId) return;
        const clean = String(cwd || '').trim();
        try {
            const map = JSON.parse(localStorage.getItem('omt_device_acp_default_cwd_v1') || '{}') || {};
            if (clean) {
                map[deviceId] = clean;
            } else {
                delete map[deviceId];
            }
            localStorage.setItem('omt_device_acp_default_cwd_v1', JSON.stringify(map));
        } catch (_) {}
        if (sync) {
            this._syncDeviceAcpSettingsPatch(deviceId, { default_cwd: clean });
        }
    }

    _readDeviceAcpAgentDefaultsStore() {
        try {
            const parsed = JSON.parse(localStorage.getItem('omt_device_acp_agent_defaults_v1') || '{}');
            return parsed && typeof parsed === 'object' ? parsed : {};
        } catch (_) {
            return {};
        }
    }

    _writeDeviceAcpAgentDefaultsStore(store) {
        try {
            localStorage.setItem('omt_device_acp_agent_defaults_v1', JSON.stringify(store));
        } catch (_) {}
    }

    getDeviceAcpUseLastSelection(deviceId) {
        if (!deviceId) return false;
        const remote = this._deviceAcpPolicies?.get?.(deviceId);
        if (remote?._has_agent_settings) {
            return Boolean(remote.use_last_selection);
        }
        const store = this._readDeviceAcpAgentDefaultsStore();
        return Boolean(store[deviceId]?.use_last);
    }

    setDeviceAcpUseLastSelection(deviceId, enabled, { sync = true } = {}) {
        if (!deviceId) return;
        const clean = Boolean(enabled);
        const store = this._readDeviceAcpAgentDefaultsStore();
        const entry = store[deviceId] && typeof store[deviceId] === 'object' ? store[deviceId] : {};
        entry.use_last = clean;
        store[deviceId] = entry;
        this._writeDeviceAcpAgentDefaultsStore(store);
        if (sync) {
            this._syncDeviceAcpSettingsPatch(deviceId, { use_last_selection: clean });
        }
    }

    getDeviceAcpAgentDefaults(deviceId, agentId) {
        if (!deviceId || !agentId) return { provider_id: '', model_id: '' };
        const remote = this._deviceAcpPolicies?.get?.(deviceId);
        if (remote?._has_agent_settings) {
            const item = remote.agent_defaults?.[agentId];
            return {
                provider_id: typeof item?.provider_id === 'string' ? item.provider_id.trim() : '',
                model_id: typeof item?.model_id === 'string' ? item.model_id.trim() : '',
            };
        }
        const store = this._readDeviceAcpAgentDefaultsStore();
        const item = store[deviceId]?.agents?.[agentId];
        return {
            provider_id: typeof item?.provider_id === 'string' ? item.provider_id.trim() : '',
            model_id: typeof item?.model_id === 'string' ? item.model_id.trim() : '',
        };
    }

    setDeviceAcpAgentDefaults(deviceId, agentId, { provider_id = '', model_id = '' } = {}, { sync = true } = {}) {
        if (!deviceId || !agentId) return;
        const store = this._readDeviceAcpAgentDefaultsStore();
        const entry = store[deviceId] && typeof store[deviceId] === 'object' ? store[deviceId] : {};
        const remoteAgents = this._deviceAcpPolicies?.get?.(deviceId)?.agent_defaults;
        const agents = (remoteAgents && typeof remoteAgents === 'object')
            ? { ...remoteAgents }
            : (entry.agents && typeof entry.agents === 'object' ? { ...entry.agents } : {});
        const pid = String(provider_id || '').trim();
        const mid = String(model_id || '').trim();
        if (pid || mid) {
            agents[agentId] = { provider_id: pid, model_id: mid };
        } else {
            delete agents[agentId];
        }
        entry.agents = agents;
        store[deviceId] = entry;
        this._writeDeviceAcpAgentDefaultsStore(store);
        if (sync) {
            this._syncDeviceAcpSettingsPatch(deviceId, { agent_defaults: agents });
        }
    }

    recordDeviceAcpLastSelection(deviceId, agentId, { provider_id, model_id } = {}, { sync = true } = {}) {
        if (!deviceId || !agentId) return;
        const store = this._readDeviceAcpAgentDefaultsStore();
        const entry = store[deviceId] && typeof store[deviceId] === 'object' ? store[deviceId] : {};
        const last = entry.last && typeof entry.last === 'object' ? entry.last : {};
        const remotePrev = this._deviceAcpPolicies?.get?.(deviceId)?.last_selections?.[agentId];
        const prev = (remotePrev && typeof remotePrev === 'object')
            ? remotePrev
            : (last[agentId] && typeof last[agentId] === 'object' ? last[agentId] : { provider_id: '', model_id: '' });
        const nextSel = {
            provider_id: provider_id !== undefined ? String(provider_id || '').trim() : (prev.provider_id || ''),
            model_id: model_id !== undefined ? String(model_id || '').trim() : (prev.model_id || ''),
        };
        const changed = nextSel.provider_id !== (prev.provider_id || '') || nextSel.model_id !== (prev.model_id || '');
        last[agentId] = nextSel;
        entry.last = last;
        store[deviceId] = entry;
        this._writeDeviceAcpAgentDefaultsStore(store);
        if (sync && changed && (nextSel.provider_id || nextSel.model_id)) {
            this._syncDeviceAcpSettingsPatch(deviceId, { last_selections: { [agentId]: nextSel } });
        }
    }

    recordDeviceAcpKnownModels(deviceId, agentId, availableModels, { sync = true } = {}) {
        if (!deviceId || !agentId || !Array.isArray(availableModels) || !availableModels.length) return;
        const cleaned = [];
        const seen = new Set();
        for (const m of availableModels) {
            const id = String(m?.modelId || m?.id || '').trim();
            // Never cache synthetic local-proxy model IDs (`omt-proxy/...` / `omt_proxy/...`)
            // into native default-agent known_models.
            if (!id || /^omt[-_]proxy\//i.test(id) || seen.has(id)) continue;
            seen.add(id);
            cleaned.push({ id, name: String(m?.name || id).trim() || id });
            if (cleaned.length >= 40) break;
        }
        if (!cleaned.length) return;
        const prevRemote = this._deviceAcpPolicies?.get?.(deviceId)?.known_models?.[agentId];
        const sameAsRemote = Array.isArray(prevRemote)
            && prevRemote.length === cleaned.length
            && prevRemote.every((p, idx) => p?.id === cleaned[idx].id && (p?.name || p?.id) === cleaned[idx].name);
        const store = this._readDeviceAcpAgentDefaultsStore();
        const entry = store[deviceId] && typeof store[deviceId] === 'object' ? store[deviceId] : {};
        const known = entry.known_models && typeof entry.known_models === 'object' ? entry.known_models : {};
        known[agentId] = cleaned;
        entry.known_models = known;
        store[deviceId] = entry;
        this._writeDeviceAcpAgentDefaultsStore(store);
        if (sync && !sameAsRemote) {
            this._syncDeviceAcpSettingsPatch(deviceId, { known_models: { [agentId]: cleaned } });
        }
    }

    getDeviceAcpKnownModels(deviceId, agentId) {
        if (!deviceId || !agentId) return [];
        const remote = this._deviceAcpPolicies?.get?.(deviceId);
        if (remote?._has_agent_settings && Array.isArray(remote.known_models?.[agentId]) && remote.known_models[agentId].length) {
            return remote.known_models[agentId];
        }
        const store = this._readDeviceAcpAgentDefaultsStore();
        const list = store[deviceId]?.known_models?.[agentId];
        return Array.isArray(list) ? list : [];
    }

    getEffectiveDeviceAcpAgentDefaults(deviceId, agentId) {
        if (!deviceId || !agentId) return { provider_id: '', model_id: '' };
        const explicit = this.getDeviceAcpAgentDefaults(deviceId, agentId);
        if (this.getDeviceAcpUseLastSelection(deviceId)) {
            const remote = this._deviceAcpPolicies?.get?.(deviceId);
            const store = this._readDeviceAcpAgentDefaultsStore();
            const last = (remote?._has_agent_settings ? remote.last_selections?.[agentId] : null)
                || store[deviceId]?.last?.[agentId];
            if (last && (last.provider_id || last.model_id)) {
                return {
                    provider_id: String(last.provider_id || '').trim(),
                    model_id: String(last.model_id || '').trim(),
                };
            }
        }
        return explicit;
    }

    getEffectiveDeviceAcpPermissionMode(deviceId) {
        const over = this.getDeviceAcpPermissionModeOverride(deviceId);
        return over === 'inherit' ? this.getGlobalAcpPermissionMode() : over;
    }

    _llmProviderTemplates() {
        const DEF_CTX = 262144;
        const DEF_OUT = 65536;
        const STD_THINK = ['off', 'low', 'medium', 'high'];
        return [
            { id: 'deepseek', label: 'DeepSeek', name: 'DeepSeek', url: 'https://api.deepseek.com/v1', protocol: 'openai', alias: 'deepseek 深度求索', models: [
                { id: 'deepseek-v4.1-flash', display_name: 'DeepSeek V4.1 Flash', supports_vision: true, thinking_levels: STD_THINK, default_thinking_level: 'medium', context_window: DEF_CTX, effective_context_window: 200000, max_output_tokens: DEF_OUT },
                { id: 'deepseek-v4-flash', display_name: 'DeepSeek V4 Flash', supports_vision: true, thinking_levels: STD_THINK, default_thinking_level: 'medium', context_window: DEF_CTX, effective_context_window: 200000, max_output_tokens: DEF_OUT },
                { id: 'deepseek-reasoner', display_name: 'DeepSeek Reasoner', supports_vision: false, thinking_levels: ['low', 'medium', 'high'], default_thinking_level: 'high', context_window: 128000, effective_context_window: 120000, max_output_tokens: DEF_OUT },
            ] },
            { id: 'anthropic', label: 'Anthropic Claude', name: 'Anthropic', url: 'https://api.anthropic.com', protocol: 'anthropic', alias: 'claude 克劳德', models: [
                { id: 'claude-opus-4-6', display_name: 'Claude Opus 4.6', supports_vision: true, thinking_levels: ['low', 'medium', 'high', 'max'], default_thinking_level: 'high', context_window: 1000000, effective_context_window: 400000, max_output_tokens: 64000 },
                { id: 'claude-sonnet-4-6', display_name: 'Claude Sonnet 4.6', supports_vision: true, thinking_levels: ['low', 'medium', 'high', 'max'], default_thinking_level: 'medium', context_window: 1000000, effective_context_window: 400000, max_output_tokens: 64000 },
                { id: 'claude-haiku-4-5', display_name: 'Claude Haiku 4.5', supports_vision: true, thinking_levels: STD_THINK, default_thinking_level: 'off', context_window: 200000, effective_context_window: 180000, max_output_tokens: 64000 },
            ] },
            { id: 'openai', label: 'OpenAI', name: 'OpenAI', url: 'https://api.openai.com/v1', protocol: 'openai', alias: 'openai gpt', models: [
                { id: 'gpt-6.1-sol', display_name: 'GPT-6.1 Sol', supports_vision: true, thinking_levels: ['low', 'medium', 'high'], default_thinking_level: 'medium', context_window: DEF_CTX, effective_context_window: 200000, max_output_tokens: DEF_OUT },
                { id: 'gpt-5.4', display_name: 'GPT-5.4', supports_vision: true, thinking_levels: ['low', 'medium', 'high'], default_thinking_level: 'medium', context_window: DEF_CTX, effective_context_window: 200000, max_output_tokens: DEF_OUT },
            ] },
            { id: 'gemini', label: 'Google Gemini', name: 'Google Gemini', url: 'https://generativelanguage.googleapis.com/v1beta/openai', protocol: 'openai', alias: 'gemini 谷歌', models: [
                { id: 'gemini-3.8-flash', display_name: 'Gemini 3.8 Flash', supports_vision: true, thinking_levels: STD_THINK, default_thinking_level: 'medium', context_window: 1048576, effective_context_window: 500000, max_output_tokens: DEF_OUT },
                { id: 'gemini-2.5-pro', display_name: 'Gemini 2.5 Pro', supports_vision: true, thinking_levels: STD_THINK, default_thinking_level: 'high', context_window: 1048576, effective_context_window: 500000, max_output_tokens: DEF_OUT },
            ] },
            { id: 'openrouter', label: 'OpenRouter', name: 'OpenRouter', url: 'https://openrouter.ai/api/v1', protocol: 'openai', alias: 'openrouter 聚合', models: [
                { id: 'anthropic/claude-sonnet-4-6', display_name: 'Claude Sonnet 4.6', supports_vision: true, thinking_levels: STD_THINK, default_thinking_level: 'medium', context_window: 1000000, effective_context_window: 400000, max_output_tokens: 64000 },
                { id: 'openai/gpt-6.1-sol', display_name: 'GPT-6.1 Sol', supports_vision: true, thinking_levels: ['low', 'medium', 'high'], default_thinking_level: 'medium', context_window: DEF_CTX, effective_context_window: 200000, max_output_tokens: DEF_OUT },
            ] },
            { id: 'opencode', label: 'OpenCode', name: 'OpenCode', url: 'https://opencode.ai/inference/anthropic', protocol: 'anthropic', alias: 'opencode zen inference 聚合', models: [
                { id: 'claude-sonnet-4-6', display_name: 'Claude Sonnet 4.6', supports_vision: true, thinking_levels: ['low', 'medium', 'high', 'max'], default_thinking_level: 'medium', context_window: 1000000, effective_context_window: 400000, max_output_tokens: 64000 },
                { id: 'claude-opus-4-6', display_name: 'Claude Opus 4.6', supports_vision: true, thinking_levels: ['low', 'medium', 'high', 'max'], default_thinking_level: 'high', context_window: 1000000, effective_context_window: 400000, max_output_tokens: 64000 },
                { id: 'deepseek-v4.1-flash', display_name: 'DeepSeek V4.1 Flash', supports_vision: true, thinking_levels: STD_THINK, default_thinking_level: 'medium', context_window: DEF_CTX, effective_context_window: 200000, max_output_tokens: DEF_OUT },
            ] },
            { id: 'opencode-go', label: 'OpenCode Go', name: 'OpenCode Go', url: 'https://opencode.ai/inference/go/anthropic', protocol: 'anthropic', alias: 'opencode go zen inference coding', models: [
                { id: 'deepseek-v4.1-flash', display_name: 'DeepSeek V4.1 Flash', supports_vision: true, thinking_levels: STD_THINK, default_thinking_level: 'medium', context_window: DEF_CTX, effective_context_window: 200000, max_output_tokens: DEF_OUT },
                { id: 'glm-5.3-flash', display_name: 'GLM-5.3 Flash', supports_vision: true, thinking_levels: STD_THINK, default_thinking_level: 'medium', context_window: DEF_CTX, effective_context_window: 200000, max_output_tokens: DEF_OUT },
                { id: 'kimi-k3', display_name: 'Kimi K3', supports_vision: true, thinking_levels: STD_THINK, default_thinking_level: 'medium', context_window: DEF_CTX, effective_context_window: 200000, max_output_tokens: DEF_OUT },
                { id: 'mimo-v2.6-pro', display_name: 'MiMo V2.6 Pro', supports_vision: true, thinking_levels: STD_THINK, default_thinking_level: 'medium', context_window: DEF_CTX, effective_context_window: 200000, max_output_tokens: DEF_OUT },
            ] },
            { id: 'zhipu', label: '智谱（bigmodel.cn）', name: '智谱', url: 'https://open.bigmodel.cn/api/anthropic', protocol: 'anthropic', alias: 'zhipu 智谱 glm bigmodel', models: [
                { id: 'glm-5.3-flashx', display_name: 'GLM-5.3 FlashX', supports_vision: true, thinking_levels: STD_THINK, default_thinking_level: 'medium', context_window: DEF_CTX, effective_context_window: 200000, max_output_tokens: DEF_OUT },
                { id: 'glm-5.3-flash', display_name: 'GLM-5.3 Flash', supports_vision: true, thinking_levels: STD_THINK, default_thinking_level: 'medium', context_window: DEF_CTX, effective_context_window: 200000, max_output_tokens: DEF_OUT },
            ] },
            { id: 'zhipu-coding', label: '智谱 Coding Plan', name: '智谱 Coding Plan', url: 'https://open.bigmodel.cn/api/coding/paas/v4', protocol: 'openai', alias: 'zhipu 智谱 coding glm', models: [
                { id: 'glm-5.3-flash', display_name: 'GLM-5.3 Flash', supports_vision: true, thinking_levels: STD_THINK, default_thinking_level: 'medium', context_window: DEF_CTX, effective_context_window: 200000, max_output_tokens: DEF_OUT },
                { id: 'glm-5.3-highspeed', display_name: 'GLM-5.3 Highspeed', supports_vision: true, thinking_levels: STD_THINK, default_thinking_level: 'medium', context_window: DEF_CTX, effective_context_window: 200000, max_output_tokens: DEF_OUT },
            ] },
            { id: 'zai', label: 'z.ai（Coding Plan）', name: 'z.ai Coding Plan', url: 'https://api.z.ai/api/coding/paas/v4', protocol: 'openai', alias: 'zai 智谱国际 glm', models: [
                { id: 'glm-5.3-flash', display_name: 'GLM-5.3 Flash', supports_vision: true, thinking_levels: STD_THINK, default_thinking_level: 'medium', context_window: DEF_CTX, effective_context_window: 200000, max_output_tokens: DEF_OUT },
            ] },
            { id: 'kimi', label: 'Kimi（Moonshot）', name: 'Kimi', url: 'https://api.moonshot.cn/v1', protocol: 'openai', alias: 'kimi moonshot 月之暗面', models: [
                { id: 'kimi-k3', display_name: 'Kimi K3', supports_vision: true, thinking_levels: STD_THINK, default_thinking_level: 'medium', context_window: DEF_CTX, effective_context_window: 200000, max_output_tokens: DEF_OUT },
            ] },
            { id: 'kimi-coding', label: 'Kimi Coding', name: 'Kimi Coding', url: 'https://api.kimi.com/coding/v1', protocol: 'openai', alias: 'kimi coding 月之暗面', models: [
                { id: 'kimi-for-coding', display_name: 'Kimi for Coding', supports_vision: true, thinking_levels: STD_THINK, default_thinking_level: 'medium', context_window: DEF_CTX, effective_context_window: 200000, max_output_tokens: DEF_OUT },
            ] },
            { id: 'minimax', label: 'MiniMax', name: 'MiniMax', url: 'https://api.minimax.cn/anthropic', protocol: 'anthropic', alias: 'minimax 海螺', models: [
                { id: 'MiniMax-M3', display_name: 'MiniMax M3', supports_vision: true, thinking_levels: STD_THINK, default_thinking_level: 'medium', context_window: DEF_CTX, effective_context_window: 200000, max_output_tokens: DEF_OUT },
            ] },
            { id: 'bailian', label: '阿里云百炼', name: '阿里云百炼', url: 'https://dashscope.aliyuncs.com/compatible-mode/v1', protocol: 'openai', alias: 'dashscope qwen 通义 阿里', models: [
                { id: 'qwen3.8-flash', display_name: 'Qwen3.8 Flash', supports_vision: true, thinking_levels: STD_THINK, default_thinking_level: 'medium', context_window: DEF_CTX, effective_context_window: 200000, max_output_tokens: DEF_OUT },
                { id: 'qwen3.7-plus', display_name: 'Qwen3.7 Plus', supports_vision: true, thinking_levels: STD_THINK, default_thinking_level: 'medium', context_window: DEF_CTX, effective_context_window: 200000, max_output_tokens: DEF_OUT },
            ] },
            { id: 'bailian-coding', label: '阿里云百炼（Coding）', name: '阿里云百炼 Coding', url: 'https://coding.dashscope.aliyuncs.com/v1', protocol: 'openai', alias: 'dashscope qwen coding 阿里', models: [
                { id: 'qwen3.7-plus', display_name: 'Qwen3.7 Plus', supports_vision: true, thinking_levels: STD_THINK, default_thinking_level: 'medium', context_window: DEF_CTX, effective_context_window: 200000, max_output_tokens: DEF_OUT },
            ] },
            { id: 'tencent', label: '腾讯云 TokenHub', name: '腾讯云 TokenHub', url: 'https://tokenhub.tencentmaas.com/v1', protocol: 'openai', alias: 'tencent 腾讯 混元 hunyuan', models: [
                { id: 'hy4-preview', display_name: 'Hunyuan 4 Preview', supports_vision: true, thinking_levels: STD_THINK, default_thinking_level: 'medium', context_window: DEF_CTX, effective_context_window: 200000, max_output_tokens: DEF_OUT },
            ] },
            { id: 'volcengine', label: '字节火山方舟', name: '火山方舟', url: 'https://ark.cn-beijing.volces.com/api/v3', protocol: 'openai', alias: 'volcengine 火山 豆包 doubao', models: [
                { id: 'doubao-seed-code-1-6', display_name: 'Doubao Seed Code 1.6', supports_vision: true, thinking_levels: STD_THINK, default_thinking_level: 'medium', context_window: DEF_CTX, effective_context_window: 200000, max_output_tokens: DEF_OUT },
            ] },
            { id: 'mimo', label: '小米 MiMo', name: '小米 MiMo', url: 'https://api.xiaomimimo.com/v1', protocol: 'openai', alias: 'xiaomi mimo 小米', models: [
                { id: 'mimo-v2.6-pro', display_name: 'MiMo V2.6 Pro', supports_vision: true, thinking_levels: STD_THINK, default_thinking_level: 'medium', context_window: DEF_CTX, effective_context_window: 200000, max_output_tokens: DEF_OUT },
            ] },
            { id: 'siliconflow', label: 'SiliconFlow 硅基流动', name: 'SiliconFlow', url: 'https://api.siliconflow.cn/v1', protocol: 'openai', alias: 'siliconflow 硅基 聚合', models: [
                { id: 'deepseek-ai/DeepSeek-V4-Pro', display_name: 'DeepSeek V4 Pro', supports_vision: false, thinking_levels: STD_THINK, default_thinking_level: 'medium', context_window: DEF_CTX, effective_context_window: 200000, max_output_tokens: DEF_OUT },
            ] },
            { id: 'xai', label: 'xAI Grok', name: 'xAI Grok', url: 'https://api.x.ai/v1', protocol: 'openai', alias: 'grok 马斯克', models: [
                { id: 'grok-4.7', display_name: 'Grok 4.7', supports_vision: true, thinking_levels: STD_THINK, default_thinking_level: 'medium', context_window: DEF_CTX, effective_context_window: 200000, max_output_tokens: DEF_OUT },
            ] },
        ];
    }

    _mountDeviceLlmProviderManager(container, deviceId, showSectionStatus, overlay, opts = {}) {
        const tr = (k, vars) => this._deviceT(k, vars);
        const getModelsForAgentProvider = typeof opts.getModelsForAgentProvider === 'function'
            ? opts.getModelsForAgentProvider : null;
        const markDirty = typeof opts.markDirty === 'function' ? opts.markDirty : () => {};
        const registerSaveHandler = typeof opts.registerSaveHandler === 'function'
            ? opts.registerSaveHandler : () => {};
        const deviceInfo = opts.deviceInfo || (this.devices || []).find(dev => dev && dev.id === deviceId) || null;
        const isOlderThan583 = (verStr) => {
            const m = String(verStr || '').trim().match(/^v?(\d+)\.(\d+)\.(\d+)/);
            if (!m) return false;
            const [maj, min, pat] = [Number(m[1]), Number(m[2]), Number(m[3])];
            if (maj !== 5) return maj < 5;
            if (min !== 8) return min < 8;
            return pat < 3;
        };
        const state = {
            providers: [],
            selectedIds: new Set(),
            loading: true,
            unsupported: false,
            error: '',
            errorKind: '', // '' | 'upgrade' | 'unavailable' | 'other'
            editing: null,
            migrating: false,
            testResults: new Map(),
            tokenUnit: 'K', // 'K' (x1024) | 'tok'
        };

        const refreshAgentDefaultDropdowns = () => {
            if (!overlay) return;
            const latestProvs = this._deviceLlmProviders?.get?.(deviceId) || [];
            overlay.querySelectorAll('.ds-acp-agent-default-row').forEach((row) => {
                const agId = row.getAttribute('data-ds-agent-id') || '';
                const provSel = row.querySelector('[data-ds-agent-prov]');
                const modelSel = row.querySelector('[data-ds-agent-model-select]');
                let activePid = provSel?.value || '';
                if (provSel) {
                    const prevVal = provSel.value;
                    provSel.textContent = '';
                    const defOpt = document.createElement('option');
                    defOpt.value = '';
                    defOpt.textContent = tr('acp_provider_default');
                    provSel.appendChild(defOpt);
                    for (const p of latestProvs) {
                        const opt = document.createElement('option');
                        opt.value = p.id;
                        opt.textContent = [p.name || p.id, p.default_model || ''].filter(Boolean).join(' · ');
                        provSel.appendChild(opt);
                    }
                    activePid = [...provSel.options].some(o => o.value === prevVal) ? prevVal : '';
                    provSel.value = activePid;
                }
                if (modelSel && getModelsForAgentProvider) {
                    const prevModel = modelSel.value;
                    const models = getModelsForAgentProvider(agId, activePid);
                    modelSel.textContent = '';
                    const defOpt = document.createElement('option');
                    defOpt.value = '';
                    defOpt.textContent = tr('device_settings_acp_model_default_opt');
                    modelSel.appendChild(defOpt);
                    for (const m of models) {
                        const opt = document.createElement('option');
                        opt.value = m.id;
                        opt.textContent = m.name && m.name !== m.id ? `${m.name} (${m.id})` : m.id;
                        modelSel.appendChild(opt);
                    }
                    const customOpt = document.createElement('option');
                    customOpt.value = '__custom__';
                    customOpt.textContent = tr('device_settings_acp_model_custom_opt');
                    modelSel.appendChild(customOpt);
                    if (prevModel && [...modelSel.options].some(o => o.value === prevModel)) {
                        modelSel.value = prevModel;
                    } else {
                        modelSel.value = '';
                    }
                }
                window.__omtDropdowns?.mountOmtDropdownsIn?.(row);
            });
            opts.onProvidersChange?.(latestProvs);
        };

        const makeEmptyModel = () => ({
            id: '',
            display_name: '',
            supports_vision: true,
            thinking_levels: ['off', 'low', 'medium', 'high'],
            default_thinking_level: 'medium',
            context_window: 262144,
            effective_context_window: 200000,
            max_output_tokens: 65536,
        });

        const slugifyId = (name) => String(name || '')
            .trim()
            .toLowerCase()
            .replace(/[^a-z0-9._-]+/g, '-')
            .replace(/^-+|-+$/g, '')
            .slice(0, 64) || 'provider';

        const render = () => {
            container.textContent = '';
            const head = document.createElement('div');
            head.className = 'ds-llm-mgr-head';
            const title = document.createElement('div');
            title.className = 'ds-llm-mgr-title';
            title.textContent = tr('ds_llm_mgr_title');
            const actions = document.createElement('div');
            actions.className = 'ds-llm-mgr-head-actions';

            const addBtn = document.createElement('button');
            addBtn.type = 'button';
            addBtn.className = 'modal-btn primary ds-llm-sm-btn';
            addBtn.dataset.dsLlmAdd = '1';
            addBtn.textContent = `+ ${tr('ds_llm_add')}`;
            addBtn.disabled = state.unsupported;
            const startNewProviderEditor = () => {
                const defaultProtocol = String(opts.agentId || '').trim().toLowerCase().startsWith('claude')
                    ? 'anthropic'
                    : 'openai';
                state.migrating = false;
                state.editing = {
                    isNew: true,
                    id: '',
                    name: '',
                    protocol: defaultProtocol,
                    base_url: '',
                    api_key: '',
                    api_key_masked: '',
                    has_api_key: false,
                    models: [makeEmptyModel()],
                    testResult: null,
                };
                render();
            };

            addBtn.addEventListener('click', startNewProviderEditor);

            const migrateBtn = document.createElement('button');
            migrateBtn.type = 'button';
            migrateBtn.className = 'modal-btn ds-llm-sm-btn';
            migrateBtn.dataset.dsLlmMigrate = '1';
            migrateBtn.textContent = tr('ds_llm_migrate');
            migrateBtn.disabled = state.unsupported || state.providers.length === 0;
            migrateBtn.addEventListener('click', () => {
                if (state.selectedIds.size === 0) {
                    state.providers.forEach(p => state.selectedIds.add(p.id));
                }
                state.editing = null;
                state.migrating = !state.migrating;
                render();
            });
            actions.append(migrateBtn, addBtn);
            head.append(title, actions);
            container.appendChild(head);

            if (state.loading) {
                const msg = document.createElement('div');
                msg.className = 'ds-acp-policy-hint';
                msg.textContent = tr('loading');
                container.appendChild(msg);
                return;
            }
            if (state.unsupported || state.errorKind === 'upgrade' || state.errorKind === 'unavailable') {
                const box = document.createElement('div');
                box.className = 'ds-llm-error-box';
                const msg = document.createElement('div');
                msg.className = 'ds-acp-policy-hint';
                const verStr = String(deviceInfo?.client_version || '').trim() || tr('device_settings_paste_version_unknown');
                msg.textContent = (state.unsupported || state.errorKind === 'upgrade')
                    ? tr('ds_llm_upgrade_hint', { version: verStr })
                    : tr('ds_llm_catalog_unavailable');
                box.appendChild(msg);
                const actRow = document.createElement('div');
                actRow.className = 'ds-llm-error-actions';
                if (typeof this._requestDeviceCatalog === 'function' && this._deviceViewerTarget?.(deviceId)) {
                    const upgBtn = document.createElement('button');
                    upgBtn.type = 'button';
                    upgBtn.className = 'modal-btn primary ds-llm-xs-btn';
                    upgBtn.dataset.dsLlmUpgradeOmtc = '1';
                    upgBtn.textContent = tr('device_upgrade_omtc');
                    upgBtn.addEventListener('click', async () => {
                        upgBtn.disabled = true;
                        upgBtn.textContent = tr('device_upgrade_omtc_running');
                        try {
                            const target = this._deviceViewerTarget?.(deviceId);
                            await this._requestDeviceCatalog(target, { op: 'upgrade_omtc' });
                            msg.textContent = tr('device_upgrade_omtc_started');
                        } catch (_) {
                            msg.textContent = tr('device_upgrade_omtc_unsupported');
                        } finally {
                            upgBtn.disabled = false;
                            upgBtn.textContent = tr('device_upgrade_omtc');
                        }
                    });
                    actRow.appendChild(upgBtn);
                }
                const retryBtn = document.createElement('button');
                retryBtn.type = 'button';
                retryBtn.className = 'modal-btn ds-llm-xs-btn';
                retryBtn.dataset.dsLlmRetry = '1';
                retryBtn.textContent = tr('ds_llm_retry');
                retryBtn.addEventListener('click', () => loadProviders());
                actRow.appendChild(retryBtn);
                box.appendChild(actRow);
                container.appendChild(box);
                return;
            }
            if (state.error) {
                const errEl = document.createElement('div');
                errEl.className = 'ds-llm-error';
                errEl.textContent = state.error;
                container.appendChild(errEl);
            }

            if (state.editing) {
                renderEditor();
                return;
            }
            if (state.migrating) {
                renderMigratePanel();
            }

            if (!state.providers.length) {
                if (state.error) return;
                const empty = document.createElement('div');
                empty.className = 'ds-acp-policy-hint';
                empty.textContent = tr('ds_llm_empty');
                container.appendChild(empty);
                return;
            }

            // Select-all bar
            const selBar = document.createElement('label');
            selBar.className = 'ds-llm-select-all';
            const selAllCb = document.createElement('input');
            selAllCb.type = 'checkbox';
            selAllCb.dataset.dsLlmSelectAll = '1';
            selAllCb.checked = state.providers.length > 0 && state.providers.every(p => state.selectedIds.has(p.id));
            selAllCb.addEventListener('change', () => {
                if (selAllCb.checked) state.providers.forEach(p => state.selectedIds.add(p.id));
                else state.selectedIds.clear();
                render();
            });
            const selAllSpan = document.createElement('span');
            selAllSpan.textContent = `${tr('ds_llm_select_all')} (${state.selectedIds.size}/${state.providers.length})`;
            selBar.append(selAllCb, selAllSpan);
            container.appendChild(selBar);

            const listEl = document.createElement('div');
            listEl.className = 'ds-llm-list';
            for (const p of state.providers) {
                const card = document.createElement('div');
                card.className = 'ds-llm-card';
                card.dataset.dsLlmCard = p.id;

                const top = document.createElement('div');
                top.className = 'ds-llm-card-top';
                const left = document.createElement('label');
                left.className = 'ds-llm-card-title';
                const cb = document.createElement('input');
                cb.type = 'checkbox';
                cb.checked = state.selectedIds.has(p.id);
                cb.addEventListener('change', () => {
                    if (cb.checked) state.selectedIds.add(p.id);
                    else state.selectedIds.delete(p.id);
                    render();
                });
                const nameSpan = document.createElement('span');
                nameSpan.className = 'ds-llm-card-name';
                nameSpan.textContent = p.name || p.id;
                const protoBadge = document.createElement('span');
                protoBadge.className = 'ds-llm-badge';
                protoBadge.textContent = p.protocol === 'anthropic' ? 'Anthropic' : 'OpenAI';
                left.append(cb, nameSpan, protoBadge);

                const btns = document.createElement('div');
                btns.className = 'ds-llm-card-btns';

                const testBtn = document.createElement('button');
                testBtn.type = 'button';
                testBtn.className = 'modal-btn ds-llm-xs-btn';
                testBtn.dataset.dsLlmTest = p.id;
                testBtn.textContent = tr('ds_llm_test');
                testBtn.addEventListener('click', async () => {
                    testBtn.disabled = true;
                    testBtn.textContent = tr('ds_llm_testing');
                    try {
                        const res = await this.testDeviceLlmProvider(deviceId, {
                            id: p.id,
                            protocol: p.protocol,
                            base_url: p.base_url,
                            model: p.models?.[0]?.id || p.default_model || '',
                        });
                        state.testResults.set(p.id, res);
                    } catch (err) {
                        state.testResults.set(p.id, { ok: false, message: String(err?.message || err) });
                    }
                    render();
                });

                const buildEditStateForProvider = (p) => {
                    const models = (Array.isArray(p.models) && p.models.length)
                        ? p.models.map(m => ({ ...m, thinking_levels: Array.isArray(m.thinking_levels) ? [...m.thinking_levels] : [] }))
                        : (p.default_model ? [{
                            id: p.default_model,
                            display_name: p.default_model,
                            supports_vision: true,
                            thinking_levels: [],
                            default_thinking_level: '',
                            context_window: p.max_context_window || 262144,
                            effective_context_window: p.max_context_window || null,
                            max_output_tokens: 65536,
                        }] : [makeEmptyModel()]);
                    return {
                        isNew: false,
                        id: p.id,
                        name: p.name || p.id,
                        protocol: p.protocol || 'openai',
                        base_url: p.base_url || '',
                        api_key: '',
                        api_key_masked: p.api_key_masked || '',
                        has_api_key: Boolean(p.has_api_key),
                        models,
                        testResult: null,
                    };
                };

                const editBtn = document.createElement('button');
                editBtn.type = 'button';
                editBtn.className = 'modal-btn ds-llm-xs-btn';
                editBtn.dataset.dsLlmEdit = p.id;
                editBtn.textContent = tr('ds_llm_edit');
                editBtn.addEventListener('click', () => {
                    state.migrating = false;
                    state.editing = buildEditStateForProvider(p);
                    render();
                });

                const delBtn = document.createElement('button');
                delBtn.type = 'button';
                delBtn.className = 'modal-btn danger ds-llm-xs-btn';
                delBtn.dataset.dsLlmDelete = p.id;
                delBtn.textContent = tr('ds_llm_delete');
                delBtn.addEventListener('click', () => {
                    const confirmText = tr('ds_llm_delete_confirm', { name: p.name || p.id });
                    const host = overlay.querySelector('.device-settings-modal') || overlay;
                    host.querySelector('[data-ds-llm-del-confirm]')?.remove();
                    const confirmEl = document.createElement('div');
                    confirmEl.className = 'ds-unsaved-confirm';
                    confirmEl.dataset.dsLlmDelConfirm = p.id;
                    confirmEl.setAttribute('role', 'alertdialog');
                    confirmEl.setAttribute('aria-modal', 'true');
                    const cardEl = document.createElement('div');
                    cardEl.className = 'ds-unsaved-confirm-card';
                    const titleEl = document.createElement('div');
                    titleEl.className = 'ds-unsaved-confirm-title';
                    titleEl.textContent = tr('ds_llm_delete_confirm_title');
                    const descEl = document.createElement('div');
                    descEl.className = 'ds-unsaved-confirm-desc';
                    descEl.textContent = confirmText;
                    const actEl = document.createElement('div');
                    actEl.className = 'ds-unsaved-confirm-actions';
                    const cancelConfirmBtn = document.createElement('button');
                    cancelConfirmBtn.type = 'button';
                    cancelConfirmBtn.className = 'modal-btn';
                    cancelConfirmBtn.dataset.dsLlmDelCancel = '1';
                    cancelConfirmBtn.textContent = tr('cancel');
                    cancelConfirmBtn.addEventListener('click', () => confirmEl.remove());
                    const okConfirmBtn = document.createElement('button');
                    okConfirmBtn.type = 'button';
                    okConfirmBtn.className = 'modal-btn danger';
                    okConfirmBtn.dataset.dsLlmDelOk = p.id;
                    okConfirmBtn.textContent = tr('ds_llm_delete');
                    okConfirmBtn.addEventListener('click', async () => {
                        okConfirmBtn.disabled = true;
                        confirmEl.remove();
                        try {
                            state.providers = await this.deleteDeviceLlmProvider(deviceId, p.id);
                            state.selectedIds.delete(p.id);
                            state.error = '';
                            refreshAgentDefaultDropdowns();
                            showSectionStatus?.(container.closest('.ds-section'), tr('device_settings_session_saved'));
                        } catch (err) {
                            state.error = String(err?.message || err);
                        }
                        render();
                    });
                    actEl.append(cancelConfirmBtn, okConfirmBtn);
                    cardEl.append(titleEl, descEl, actEl);
                    confirmEl.appendChild(cardEl);
                    confirmEl.addEventListener('click', (ev) => {
                        if (ev.target === confirmEl) confirmEl.remove();
                    });
                    host.appendChild(confirmEl);
                    cancelConfirmBtn.focus?.();
                });

                btns.append(testBtn, editBtn, delBtn);
                top.append(left, btns);
                card.appendChild(top);

                const sub = document.createElement('div');
                sub.className = 'ds-llm-card-sub';
                sub.textContent = `${p.id} · ${p.base_url || ''}${p.api_key_masked ? ` · ${p.api_key_masked}` : ''}`;
                card.appendChild(sub);

                const modelsList = (Array.isArray(p.models) && p.models.length)
                    ? p.models
                    : (p.default_model ? [{ id: p.default_model, context_window: p.max_context_window }] : []);
                if (modelsList.length) {
                    const chips = document.createElement('div');
                    chips.className = 'ds-llm-model-chips';
                    for (const m of modelsList) {
                        const chip = document.createElement('span');
                        chip.className = 'ds-llm-model-chip';
                        const tags = [];
                        if (m.context_window >= 1000000) tags.push('1M');
                        else if (m.context_window) tags.push(`${Math.round(m.context_window / 1000)}k`);
                        if (m.supports_vision) tags.push('Vision');
                        if (m.default_thinking_level) tags.push(`Think:${m.default_thinking_level}`);
                        chip.textContent = (m.display_name || m.id) + (tags.length ? ` (${tags.join(' · ')})` : '');
                        chips.appendChild(chip);
                    }
                    card.appendChild(chips);
                }

                const testRes = state.testResults.get(p.id);
                if (testRes) {
                    const badge = document.createElement('div');
                    badge.className = `ds-llm-test-res ${testRes.ok ? 'is-ok' : 'is-fail'}`;
                    badge.textContent = testRes.ok
                        ? tr('ds_llm_test_ok', { msg: testRes.message })
                        : tr('ds_llm_test_fail', { msg: testRes.message });
                    card.appendChild(badge);
                }

                listEl.appendChild(card);
            }
            container.appendChild(listEl);
        };

        const renderMigratePanel = () => {
            const box = document.createElement('div');
            box.className = 'ds-llm-migrate-box';
            const heading = document.createElement('div');
            heading.className = 'ds-llm-migrate-title';
            heading.textContent = tr('ds_llm_migrate_title', { n: state.selectedIds.size });
            box.appendChild(heading);

            const otherDevices = (this.devices || []).filter(dev => dev && dev.id && dev.id !== deviceId);
            if (!otherDevices.length) {
                const none = document.createElement('div');
                none.className = 'ds-acp-policy-hint';
                none.textContent = tr('ds_llm_migrate_no_targets');
                box.appendChild(none);
            } else {
                const devList = document.createElement('div');
                devList.className = 'ds-llm-migrate-devices';
                const checkedTargets = new Set();
                for (const dev of otherDevices) {
                    const row = document.createElement('label');
                    row.className = 'ds-llm-migrate-dev-item';
                    const cb = document.createElement('input');
                    cb.type = 'checkbox';
                    cb.value = dev.id;
                    cb.addEventListener('change', () => {
                        if (cb.checked) checkedTargets.add(dev.id);
                        else checkedTargets.delete(dev.id);
                    });
                    const span = document.createElement('span');
                    span.textContent = dev.name || dev.id;
                    row.append(cb, span);
                    devList.appendChild(row);
                }
                box.appendChild(devList);

                const owRow = document.createElement('label');
                owRow.className = 'ds-llm-migrate-ow';
                const owCb = document.createElement('input');
                owCb.type = 'checkbox';
                owCb.checked = true;
                const owSpan = document.createElement('span');
                owSpan.textContent = tr('ds_llm_migrate_overwrite');
                owRow.append(owCb, owSpan);
                box.appendChild(owRow);

                const statusEl = document.createElement('div');
                statusEl.className = 'ds-llm-test-res';
                statusEl.hidden = true;
                box.appendChild(statusEl);

                const actRow = document.createElement('div');
                actRow.className = 'ds-llm-form-actions';
                const cancelBtn = document.createElement('button');
                cancelBtn.type = 'button';
                cancelBtn.className = 'modal-btn ds-llm-sm-btn';
                cancelBtn.textContent = tr('cancel');
                cancelBtn.addEventListener('click', () => {
                    state.migrating = false;
                    render();
                });
                const runBtn = document.createElement('button');
                runBtn.type = 'button';
                runBtn.className = 'modal-btn primary ds-llm-sm-btn';
                runBtn.dataset.dsLlmMigrateRun = '1';
                runBtn.textContent = tr('ds_llm_migrate_run');
                runBtn.addEventListener('click', async () => {
                    const ids = [...state.selectedIds];
                    const targets = [...checkedTargets];
                    if (!ids.length) {
                        statusEl.hidden = false;
                        statusEl.className = 'ds-llm-test-res is-fail';
                        statusEl.textContent = tr('ds_llm_migrate_none_selected');
                        return;
                    }
                    if (!targets.length) return;
                    runBtn.disabled = true;
                    try {
                        const res = await this.migrateDeviceLlmProviders(deviceId, targets, ids, { overwrite: owCb.checked });
                        statusEl.hidden = false;
                        if (res.failures.length) {
                            statusEl.className = 'ds-llm-test-res is-fail';
                            statusEl.textContent = `${tr('ds_llm_migrate_done', { n: res.totalImported, devices: res.succeededDevices })} (${res.failures.map(f => f.error).join('; ')})`;
                        } else {
                            statusEl.className = 'ds-llm-test-res is-ok';
                            statusEl.textContent = tr('ds_llm_migrate_done', { n: res.totalImported, devices: res.succeededDevices });
                        }
                    } catch (err) {
                        statusEl.hidden = false;
                        statusEl.className = 'ds-llm-test-res is-fail';
                        statusEl.textContent = String(err?.message || err);
                    } finally {
                        runBtn.disabled = false;
                    }
                });
                actRow.append(cancelBtn, runBtn);
                box.appendChild(actRow);
            }
            container.appendChild(box);
        };

        const renderEditor = () => {
            const ed = state.editing;
            const form = document.createElement('div');
            form.className = 'ds-llm-editor';

            // Searchable Provider Template Combobox (unified omt-cb control, exact match)
            const templates = this._llmProviderTemplates();
            const tplWrap = document.createElement('div');
            tplWrap.className = 'ds-llm-tpl-section';
            const tplCombo = document.createElement('div');
            tplCombo.className = 'ds-llm-tpl-combo';
            const tplLbl = document.createElement('span');
            tplLbl.className = 'ds-llm-tpl-label';
            tplLbl.textContent = tr('ds_llm_preset_label');
            const applyTemplate = (tpl) => {
                if (!tpl) return;
                if (ed.isNew) ed.id = tpl.id;
                ed.name = tpl.name;
                ed.protocol = tpl.protocol;
                ed.base_url = tpl.url;
                ed.models = tpl.models.map(m => ({ ...m, thinking_levels: [...(m.thinking_levels || [])] }));
                ed.testResult = null;
                markDirty('llm_provider', true);
                render();
            };
            const tplCandidates = templates.map((tpl) => ({
                value: tpl.id,
                label: tpl.label,
                meta: [tpl.protocol === 'anthropic' ? 'Anthropic' : 'OpenAI', tpl.models?.[0]?.id || ''].filter(Boolean).join(' · '),
                keywords: `${tpl.name} ${tpl.id} ${tpl.alias || ''}`,
                tpl,
            }));
            if (window.__omtDropdowns && typeof window.__omtDropdowns.createCombobox === 'function') {
                const cb = window.__omtDropdowns.createCombobox({
                    mode: 'exact',
                    candidates: tplCandidates,
                    placeholder: tr('ds_llm_tpl_placeholder'),
                    ariaLabel: tr('ds_llm_preset_label'),
                    emptyText: tr('ds_llm_tpl_no_match'),
                    className: 'ds-llm-tpl-input-wrap',
                    inputClassName: 'ds-llm-tpl-search',
                    inputDataset: { dsLlmTplSearch: '1' },
                    toggleDataset: { dsLlmTplToggle: '1' },
                    menuDataset: { dsLlmTplMenu: '1' },
                    optionDatasetKey: 'dsLlmTplOption',
                    onSelect: (cand) => applyTemplate(cand?.tpl),
                });
                tplCombo.append(tplLbl, cb.el);
                tplWrap.appendChild(tplCombo);
            } else {
                const tplInputWrap = document.createElement('div');
                tplInputWrap.className = 'omt-cb ds-llm-tpl-input-wrap';
                const tplSearch = document.createElement('input');
                tplSearch.type = 'text';
                tplSearch.autocomplete = 'off';
                tplSearch.className = 'omt-cb-input ds-llm-tpl-search';
                tplSearch.dataset.dsLlmTplSearch = '1';
                tplSearch.placeholder = tr('ds_llm_tpl_placeholder');
                const tplToggle = document.createElement('button');
                tplToggle.type = 'button';
                tplToggle.className = 'omt-cb-toggle';
                tplToggle.dataset.dsLlmTplToggle = '1';
                tplToggle.setAttribute('aria-haspopup', 'listbox');
                tplToggle.setAttribute('aria-expanded', 'false');
                tplToggle.textContent = '▾';
                const tplMenu = document.createElement('div');
                tplMenu.className = 'omt-dd-menu omt-cb-menu';
                tplMenu.setAttribute('role', 'listbox');
                tplMenu.dataset.dsLlmTplMenu = '1';
                tplMenu.hidden = true;
                const setTplMenuOpen = (open) => {
                    tplMenu.hidden = !open;
                    tplToggle.setAttribute('aria-expanded', String(open));
                };
                const renderTplOptions = (q = '') => {
                    tplMenu.textContent = '';
                    const needle = q.trim().toLowerCase();
                    let count = 0;
                    for (const cand of tplCandidates) {
                        const hay = `${cand.label} ${cand.keywords} ${cand.meta}`.toLowerCase();
                        if (needle && !hay.includes(needle)) continue;
                        count += 1;
                        const opt = document.createElement('button');
                        opt.type = 'button';
                        opt.className = 'omt-dd-item omt-cb-item';
                        opt.setAttribute('role', 'option');
                        opt.dataset.dsLlmTplOption = cand.value;
                        const leftTxt = document.createElement('span');
                        leftTxt.className = 'omt-cb-item-label';
                        leftTxt.textContent = cand.label;
                        const rightTxt = document.createElement('span');
                        rightTxt.className = 'omt-cb-item-meta';
                        rightTxt.textContent = cand.meta;
                        opt.append(leftTxt, rightTxt);
                        opt.addEventListener('click', () => {
                            setTplMenuOpen(false);
                            applyTemplate(cand.tpl);
                        });
                        tplMenu.appendChild(opt);
                    }
                    if (count === 0) {
                        const empty = document.createElement('div');
                        empty.className = 'omt-cb-empty';
                        empty.textContent = tr('ds_llm_tpl_no_match');
                        tplMenu.appendChild(empty);
                    }
                };
                renderTplOptions();
                tplSearch.addEventListener('focus', () => { renderTplOptions(tplSearch.value); setTplMenuOpen(true); });
                tplSearch.addEventListener('input', () => { renderTplOptions(tplSearch.value); setTplMenuOpen(true); });
                tplToggle.addEventListener('click', (ev) => {
                    ev.preventDefault();
                    ev.stopPropagation();
                    if (tplMenu.hidden) { renderTplOptions(''); setTplMenuOpen(true); }
                    else setTplMenuOpen(false);
                });
                tplInputWrap.append(tplSearch, tplToggle, tplMenu);
                tplCombo.append(tplLbl, tplInputWrap);
                tplWrap.appendChild(tplCombo);
            }
            form.appendChild(tplWrap);

            // Core provider fields
            const grid = document.createElement('div');
            grid.className = 'ds-llm-form-grid';

            const makeField = (labelText, inputEl) => {
                const wrap = document.createElement('div');
                wrap.className = 'ds-llm-field';
                const lbl = document.createElement('label');
                lbl.textContent = labelText;
                wrap.append(lbl, inputEl);
                return wrap;
            };

            const nameIn = document.createElement('input');
            nameIn.type = 'text';
            nameIn.value = ed.name;
            nameIn.placeholder = 'DeepSeek';
            nameIn.dataset.dsLlmInput = 'name';
            nameIn.addEventListener('input', () => {
                ed.name = nameIn.value;
                if (ed.isNew && !idIn._userTouched) {
                    ed.id = slugifyId(ed.name);
                    idIn.value = ed.id;
                }
                markDirty('llm_provider', true);
            });

            const idIn = document.createElement('input');
            idIn.type = 'text';
            idIn.value = ed.id;
            idIn.placeholder = 'deepseek';
            idIn.readOnly = !ed.isNew;
            idIn.dataset.dsLlmInput = 'id';
            idIn.addEventListener('input', () => {
                idIn._userTouched = true;
                ed.id = idIn.value;
                markDirty('llm_provider', true);
            });

            const protoSel = document.createElement('select');
            protoSel.className = 'omt-dd';
            protoSel.dataset.dsLlmInput = 'protocol';
            for (const [val, key] of [
                ['openai', 'ds_llm_proto_openai'],
                ['openai-responses', 'ds_llm_proto_openai_responses'],
                ['anthropic', 'ds_llm_proto_anthropic'],
            ]) {
                const opt = document.createElement('option');
                opt.value = val;
                opt.textContent = tr(key);
                opt.selected = ed.protocol === val;
                protoSel.appendChild(opt);
            }
            protoSel.addEventListener('change', () => {
                ed.protocol = protoSel.value;
                markDirty('llm_provider', true);
            });

            const urlIn = document.createElement('input');
            urlIn.type = 'text';
            urlIn.value = ed.base_url;
            urlIn.placeholder = 'https://api.deepseek.com/v1';
            urlIn.dataset.dsLlmInput = 'base_url';
            urlIn.addEventListener('input', () => {
                ed.base_url = urlIn.value;
                markDirty('llm_provider', true);
            });

            const keyIn = document.createElement('input');
            keyIn.type = 'password';
            keyIn.autocomplete = 'off';
            keyIn.value = ed.api_key;
            keyIn.dataset.dsLlmInput = 'api_key';
            keyIn.placeholder = (!ed.isNew && ed.has_api_key)
                ? tr('ds_llm_field_key_keep', { masked: ed.api_key_masked || '••••' })
                : 'sk-...';
            keyIn.addEventListener('input', () => {
                ed.api_key = keyIn.value;
                markDirty('llm_provider', true);
            });

            grid.append(
                makeField(tr('ds_llm_field_name'), nameIn),
                makeField(tr('ds_llm_field_id'), idIn),
                makeField(tr('ds_llm_field_protocol'), protoSel),
                makeField(tr('ds_llm_field_url'), urlIn),
                makeField(tr('ds_llm_field_key'), keyIn),
            );
            form.appendChild(grid);

            // Token input helper with K (x1024) / tok unit toggle + tooltip
            const formatTokenVal = (rawTokens, unit) => {
                const n = Number(rawTokens);
                if (!Number.isFinite(n) || n <= 0) return '';
                if (unit === 'K') {
                    return n % 1024 === 0 ? String(n / 1024) : String(Number((n / 1024).toFixed(2)));
                }
                return String(Math.round(n));
            };
            const parseTokenVal = (inputVal, unit) => {
                const n = Number(inputVal);
                if (!Number.isFinite(n) || n <= 0) return null;
                return Math.round(unit === 'K' ? n * 1024 : n);
            };
            const makeTokenInput = ({ rawValue, placeholderK, placeholderTok, placeholderText, title, onChange }) => {
                const wrap = document.createElement('div');
                wrap.className = 'ds-llm-tok-wrap';
                const inp = document.createElement('input');
                inp.type = 'number';
                inp.step = state.tokenUnit === 'K' ? 'any' : '1';
                inp.min = '0';
                inp.value = formatTokenVal(rawValue, state.tokenUnit);
                inp.placeholder = placeholderText
                    ? String(placeholderText)
                    : (state.tokenUnit === 'K' ? String(placeholderK) : String(placeholderTok));
                if (title) inp.title = String(title);
                const unitBtn = document.createElement('button');
                unitBtn.type = 'button';
                unitBtn.className = 'ds-llm-tok-unit-btn';
                unitBtn.dataset.dsLlmTokUnit = state.tokenUnit;
                unitBtn.textContent = state.tokenUnit;
                unitBtn.title = tr('ds_llm_token_unit_tip', { unit: state.tokenUnit === 'K' ? 'K (×1024)' : 'tokens' });
                unitBtn.addEventListener('click', () => {
                    state.tokenUnit = state.tokenUnit === 'K' ? 'tok' : 'K';
                    render();
                });
                inp.addEventListener('input', () => {
                    onChange(parseTokenVal(inp.value, state.tokenUnit));
                    markDirty('llm_provider', true);
                });
                wrap.append(inp, unitBtn);
                return wrap;
            };

            const ALL_THINK_LEVELS = ['off', 'minimal', 'low', 'medium', 'high', 'xhigh', 'max'];

            // Models editor
            const modelsHead = document.createElement('div');
            modelsHead.className = 'ds-llm-models-head';
            const modelsTitle = document.createElement('span');
            modelsTitle.textContent = tr('ds_llm_models_title');
            const addModelBtn = document.createElement('button');
            addModelBtn.type = 'button';
            addModelBtn.className = 'modal-btn ds-llm-xs-btn';
            addModelBtn.dataset.dsLlmAddModel = '1';
            addModelBtn.textContent = tr('ds_llm_model_add');
            addModelBtn.addEventListener('click', () => {
                ed.models.push(makeEmptyModel());
                markDirty('llm_provider', true);
                render();
            });
            modelsHead.append(modelsTitle, addModelBtn);
            form.appendChild(modelsHead);

            const modelsWrap = document.createElement('div');
            modelsWrap.className = 'ds-llm-models-list';
            ed.models.forEach((m, idx) => {
                const mCard = document.createElement('div');
                mCard.className = 'ds-llm-model-card';

                const row1 = document.createElement('div');
                row1.className = 'ds-llm-model-row';
                const midIn = document.createElement('input');
                midIn.type = 'text';
                midIn.value = m.id || '';
                midIn.placeholder = tr('ds_llm_model_id');
                midIn.addEventListener('input', () => { m.id = midIn.value; markDirty('llm_provider', true); });

                const dispIn = document.createElement('input');
                dispIn.type = 'text';
                dispIn.value = m.display_name || '';
                dispIn.placeholder = tr('ds_llm_model_display');
                dispIn.addEventListener('input', () => { m.display_name = dispIn.value; markDirty('llm_provider', true); });

                const rmBtn = document.createElement('button');
                rmBtn.type = 'button';
                rmBtn.className = 'modal-btn danger ds-llm-xs-btn';
                rmBtn.textContent = '×';
                rmBtn.disabled = ed.models.length <= 1;
                rmBtn.addEventListener('click', () => {
                    ed.models.splice(idx, 1);
                    markDirty('llm_provider', true);
                    render();
                });
                row1.append(midIn, dispIn, rmBtn);

                const row2 = document.createElement('div');
                row2.className = 'ds-llm-model-grid';

                const badge1m = document.createElement('span');
                badge1m.className = 'ds-llm-1m-badge';
                badge1m.textContent = tr('ds_llm_model_1m_badge');
                badge1m.hidden = !(Number(m.context_window) >= 1000000);

                const ctxWrap = makeTokenInput({
                    rawValue: m.context_window,
                    placeholderK: 256,
                    placeholderTok: 262144,
                    onChange: (val) => {
                        m.context_window = val;
                        badge1m.hidden = !(val >= 1000000);
                    },
                });
                const effCtxWrap = makeTokenInput({
                    rawValue: m.effective_context_window,
                    placeholderText: tr('ds_llm_model_eff_ctx_placeholder'),
                    title: tr('ds_llm_model_eff_ctx_tip'),
                    onChange: (val) => { m.effective_context_window = val; },
                });
                const outWrap = makeTokenInput({
                    rawValue: m.max_output_tokens,
                    placeholderK: 64,
                    placeholderTok: 65536,
                    onChange: (val) => { m.max_output_tokens = val; },
                });

                // Multi-select dropdown for thinking levels + linked default thinking select
                const curLevels = Array.isArray(m.thinking_levels) ? [...m.thinking_levels] : [];
                const levelChoices = [...ALL_THINK_LEVELS];
                for (const lv of curLevels) {
                    if (lv && !levelChoices.includes(lv)) levelChoices.push(lv);
                }
                const defThinkSel = document.createElement('select');
                defThinkSel.className = 'omt-dd';
                defThinkSel.dataset.dsLlmThinkDefault = '1';
                const rebuildDefThinkOptions = () => {
                    const active = Array.isArray(m.thinking_levels) ? m.thinking_levels : [];
                    defThinkSel.textContent = '';
                    const noneOpt = document.createElement('option');
                    noneOpt.value = '';
                    noneOpt.textContent = tr('ds_llm_thinking_default_none');
                    defThinkSel.appendChild(noneOpt);
                    for (const lv of active) {
                        const opt = document.createElement('option');
                        opt.value = lv;
                        opt.textContent = lv;
                        defThinkSel.appendChild(opt);
                    }
                    if (m.default_thinking_level && active.includes(m.default_thinking_level)) {
                        defThinkSel.value = m.default_thinking_level;
                    } else {
                        m.default_thinking_level = null;
                        defThinkSel.value = '';
                    }
                    defThinkSel.disabled = active.length === 0;
                };
                defThinkSel.addEventListener('change', () => {
                    m.default_thinking_level = defThinkSel.value || null;
                    markDirty('llm_provider', true);
                });

                const thinkDd = document.createElement('div');
                thinkDd.className = 'ds-llm-multi-dd';
                const thinkBtn = document.createElement('button');
                thinkBtn.type = 'button';
                thinkBtn.className = 'ds-llm-multi-btn';
                thinkBtn.dataset.dsLlmThinkToggle = '1';
                thinkBtn.setAttribute('aria-haspopup', 'listbox');
                thinkBtn.setAttribute('aria-expanded', 'false');
                const thinkBtnText = document.createElement('span');
                thinkBtnText.className = 'ds-llm-multi-btn-text';
                const updateThinkSummary = () => {
                    const active = Array.isArray(m.thinking_levels) ? m.thinking_levels : [];
                    thinkBtnText.textContent = active.length ? active.join(', ') : tr('ds_llm_thinking_none');
                };
                updateThinkSummary();
                const thinkCaret = document.createElement('span');
                thinkCaret.textContent = '▾';
                thinkBtn.append(thinkBtnText, thinkCaret);

                const thinkMenu = document.createElement('div');
                thinkMenu.className = 'ds-llm-multi-menu';
                thinkMenu.dataset.dsLlmThinkMenu = '1';
                thinkMenu.hidden = true;
                for (const lv of levelChoices) {
                    const optLbl = document.createElement('label');
                    optLbl.className = 'ds-llm-multi-opt';
                    const cb = document.createElement('input');
                    cb.type = 'checkbox';
                    cb.value = lv;
                    cb.checked = curLevels.includes(lv);
                    cb.addEventListener('change', () => {
                        const set = new Set(Array.isArray(m.thinking_levels) ? m.thinking_levels : []);
                        if (cb.checked) set.add(lv);
                        else set.delete(lv);
                        m.thinking_levels = levelChoices.filter(x => set.has(x));
                        updateThinkSummary();
                        rebuildDefThinkOptions();
                        markDirty('llm_provider', true);
                    });
                    const txt = document.createElement('span');
                    txt.textContent = lv;
                    optLbl.append(cb, txt);
                    thinkMenu.appendChild(optLbl);
                }
                thinkBtn.addEventListener('click', (ev) => {
                    ev.preventDefault();
                    ev.stopPropagation();
                    const open = thinkMenu.hidden;
                    thinkMenu.hidden = !open;
                    thinkBtn.setAttribute('aria-expanded', String(open));
                });
                thinkDd.append(thinkBtn, thinkMenu);
                rebuildDefThinkOptions();

                const visLbl = document.createElement('label');
                visLbl.className = 'ds-llm-vision-chk';
                const visCb = document.createElement('input');
                visCb.type = 'checkbox';
                visCb.checked = Boolean(m.supports_vision);
                visCb.addEventListener('change', () => {
                    m.supports_vision = visCb.checked;
                    markDirty('llm_provider', true);
                });
                const visSpan = document.createElement('span');
                visSpan.textContent = tr('ds_llm_model_vision');
                visLbl.append(visCb, visSpan);

                row2.append(
                    makeField(tr('ds_llm_model_ctx'), ctxWrap),
                    makeField(tr('ds_llm_model_eff_ctx'), effCtxWrap),
                    makeField(tr('ds_llm_model_max_out'), outWrap),
                    makeField(tr('ds_llm_model_thinking_levels'), thinkDd),
                    makeField(tr('ds_llm_model_thinking_default'), defThinkSel),
                    visLbl,
                );
                mCard.append(row1, badge1m, row2);
                modelsWrap.appendChild(mCard);
            });
            form.appendChild(modelsWrap);

            if (ed.testResult) {
                const resEl = document.createElement('div');
                resEl.className = `ds-llm-test-res ${ed.testResult.ok ? 'is-ok' : 'is-fail'}`;
                resEl.textContent = ed.testResult.ok
                    ? tr('ds_llm_test_ok', { msg: ed.testResult.message })
                    : tr('ds_llm_test_fail', { msg: ed.testResult.message });
                form.appendChild(resEl);
            }

            const footer = document.createElement('div');
            footer.className = 'ds-llm-form-actions';

            const testBtn = document.createElement('button');
            testBtn.type = 'button';
            testBtn.className = 'modal-btn ds-llm-sm-btn';
            testBtn.dataset.dsLlmFormTest = '1';
            testBtn.textContent = tr('ds_llm_test');
            testBtn.addEventListener('click', async () => {
                testBtn.disabled = true;
                testBtn.textContent = tr('ds_llm_testing');
                try {
                    ed.testResult = await this.testDeviceLlmProvider(deviceId, {
                        id: ed.isNew ? '' : ed.id,
                        protocol: ed.protocol,
                        base_url: ed.base_url,
                        api_key: ed.api_key,
                        model: ed.models.find(m => m.id?.trim())?.id?.trim() || '',
                    });
                } catch (err) {
                    ed.testResult = { ok: false, message: String(err?.message || err) };
                }
                render();
            });

            const cancelBtn = document.createElement('button');
            cancelBtn.type = 'button';
            cancelBtn.className = 'modal-btn ds-llm-sm-btn';
            cancelBtn.dataset.dsLlmCancel = '1';
            cancelBtn.textContent = tr('cancel');
            cancelBtn.addEventListener('click', () => {
                state.editing = null;
                state.error = '';
                markDirty('llm_provider', false);
                render();
            });

            const saveProviderEdits = async () => {
                if (!state.editing) return true;
                const cleanModels = ed.models
                    .map(m => ({
                        id: String(m.id || '').trim(),
                        display_name: String(m.display_name || '').trim(),
                        supports_vision: Boolean(m.supports_vision),
                        thinking_levels: Array.isArray(m.thinking_levels) ? m.thinking_levels.filter(Boolean) : [],
                        default_thinking_level: String(m.default_thinking_level || '').trim() || null,
                        context_window: Number(m.context_window) > 0 ? Math.round(Number(m.context_window)) : null,
                        effective_context_window: Number(m.effective_context_window) > 0 ? Math.round(Number(m.effective_context_window)) : null,
                        max_output_tokens: Number(m.max_output_tokens) > 0 ? Math.round(Number(m.max_output_tokens)) : null,
                    }))
                    .filter(m => m.id);
                const payload = {
                    id: String(ed.id || '').trim() || slugifyId(ed.name),
                    name: String(ed.name || '').trim() || String(ed.id || '').trim(),
                    protocol: ed.protocol || 'openai',
                    base_url: String(ed.base_url || '').trim(),
                    api_key: String(ed.api_key || '').trim() || null,
                    default_model: cleanModels[0]?.id || null,
                    max_context_window: cleanModels[0]?.effective_context_window || cleanModels[0]?.context_window || null,
                    models: cleanModels,
                    agents: [],
                };
                saveBtn.disabled = true;
                try {
                    state.providers = await this.upsertDeviceLlmProvider(deviceId, payload);
                    state.editing = null;
                    state.error = '';
                    markDirty('llm_provider', false);
                    refreshAgentDefaultDropdowns();
                    showSectionStatus?.(container.closest('.ds-section'), tr('device_settings_session_saved'));
                    render();
                    return true;
                } catch (err) {
                    state.error = String(err?.message || err);
                    render();
                    return false;
                } finally {
                    saveBtn.disabled = false;
                }
            };
            registerSaveHandler(saveProviderEdits);

            const saveBtn = document.createElement('button');
            saveBtn.type = 'button';
            saveBtn.className = 'modal-btn primary ds-llm-sm-btn';
            saveBtn.dataset.dsLlmFormSave = '1';
            saveBtn.textContent = tr('save');
            saveBtn.addEventListener('click', () => { void saveProviderEdits(); });

            footer.append(testBtn, cancelBtn, saveBtn);
            form.appendChild(footer);
            container.appendChild(form);
            window.__omtDropdowns?.mountOmtDropdownsIn?.(form);
        };

        let autoOpenedAdd = false;
        let autoOpenedEdit = false;
        const loadProviders = () => {
            if (typeof this.listDeviceLlmProvidersDetail !== 'function') {
                state.loading = false;
                state.unsupported = true;
                state.errorKind = 'upgrade';
                render();
                return;
            }
            state.loading = true;
            state.error = '';
            state.errorKind = '';
            state.unsupported = false;
            render();
            this.listDeviceLlmProvidersDetail(deviceId).then((list) => {
                state.providers = list;
                state.loading = false;
                state.unsupported = false;
                state.error = '';
                state.errorKind = '';
                if (opts.editProviderId && !autoOpenedEdit && !state.editing) {
                    const target = list.find((p) => String(p?.id || '') === opts.editProviderId);
                    if (target) {
                        autoOpenedEdit = true;
                        const models = (Array.isArray(target.models) && target.models.length)
                            ? target.models.map(m => ({ ...m, thinking_levels: Array.isArray(m.thinking_levels) ? [...m.thinking_levels] : [] }))
                            : (target.default_model ? [{
                                id: target.default_model,
                                display_name: target.default_model,
                                supports_vision: true,
                                thinking_levels: [],
                                default_thinking_level: '',
                                context_window: target.max_context_window || 262144,
                                effective_context_window: target.max_context_window || null,
                                max_output_tokens: 65536,
                            }] : [makeEmptyModel()]);
                        state.migrating = false;
                        state.editing = {
                            isNew: false,
                            id: target.id,
                            name: target.name || target.id,
                            protocol: target.protocol || 'openai',
                            base_url: target.base_url || '',
                            api_key: '',
                            api_key_masked: target.api_key_masked || '',
                            has_api_key: Boolean(target.has_api_key),
                            models,
                            testResult: null,
                        };
                    }
                } else if (opts.openAddProvider && !autoOpenedAdd && !state.editing) {
                    autoOpenedAdd = true;
                    const defaultProtocol = String(opts.agentId || '').trim().toLowerCase().startsWith('claude')
                        ? 'anthropic'
                        : 'openai';
                    state.migrating = false;
                    state.editing = {
                        isNew: true,
                        id: '',
                        name: '',
                        protocol: defaultProtocol,
                        base_url: '',
                        api_key: '',
                        api_key_masked: '',
                        has_api_key: false,
                        models: [makeEmptyModel()],
                        testResult: null,
                    };
                }
                render();
                refreshAgentDefaultDropdowns();
                if ((autoOpenedAdd && state.editing?.isNew) || (autoOpenedEdit && state.editing && !state.editing.isNew)) {
                    container.querySelector('.ds-llm-editor, .ds-llm-form')?.scrollIntoView?.({ block: 'nearest' });
                }
            }).catch((err) => {
                const msg = String(err?.message || err || '');
                state.loading = false;
                const oldVer = isOlderThan583(deviceInfo?.client_version);
                if (/invalid catalog operation|unknown variant/i.test(msg) || (oldVer && /session_catalog_unavailable|unsupported/i.test(msg))) {
                    state.unsupported = true;
                    state.errorKind = 'upgrade';
                } else if (/session_catalog_unavailable|offline|timed?\s*out/i.test(msg)) {
                    state.errorKind = 'unavailable';
                    state.error = tr('ds_llm_catalog_unavailable');
                } else {
                    state.errorKind = 'other';
                    state.error = msg;
                }
                render();
            });
        };
        loadProviders();
    }

    _toggleDeviceSettingsMobileMenu(trigger) {
        const menu = trigger.parentElement.querySelector('.device-settings-mobile-menu')
            || trigger.closest('.device-settings-modal')?.querySelector('.device-settings-mobile-menu');
        if (!menu) return;
        const willOpen = menu.hasAttribute('hidden');
        if (willOpen) {
            menu.removeAttribute('hidden');
            trigger.setAttribute('aria-expanded', 'true');
        } else {
            menu.setAttribute('hidden', '');
            trigger.setAttribute('aria-expanded', 'false');
        }
    }

