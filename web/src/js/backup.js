    // --- Configuration backup / restore (#222) ---
    //
    // Registry of every localStorage key omta writes, split in two halves:
    // `_configBackupSections()` is the export whitelist — the personalization
    // a user would hate to reconfigure — and `_configBackupExcluded()` names
    // everything else with the reason it must not travel. This registry is the
    // single source of truth for the backup surface: `backup_registry.test.js`
    // scans the sources for `localStorage.setItem` and fails when a key is in
    // neither half, so a new setting cannot silently miss the backup and a
    // credential-shaped key cannot silently enter it.
    //
    // Exclusion is a security boundary, not a default (#178/#210): the device
    // identity private key and the session token are secrets, so they never
    // leave the browser, and process state / derived caches are pointless to
    // carry. The IMPORT path mirrors the whitelist — only exported keys are
    // written, so a hand-written backup file cannot smuggle `omt_identity` (or
    // anything else) past the filter. Trust anchors (device pins, agent
    // provider profiles) are the marked exceptions that need more than a
    // filter, see _configBackupGatedKeys().

    _configBackupKind() { return 'omt-config-backup'; }
    _configBackupVersion() { return 1; }

    // Values stored in localStorage are exported and restored verbatim (raw
    // strings): no parse/re-serialize round trip, so a format owned by another
    // fragment can never be damaged by the backup path.
    _configBackupSections() {
        return [
            {
                id: 'appearance',
                keys: ['theme', 'omt_color_theme_v1', 'omt_lang', 'vibeMode', 'sidebar-width', 'files_panel_size',
                    // Toolbar position (top/bottom), layout mode override, and session list recent-sort toggle.
                    'omt_toolbar_position', 'omt_layout_mode', 'omt_session_sort_recent',
                    // ui-refine B1.5/B1.6: ambient glow level + terminal backdrop.
                    'omt_ambient_level', 'omt_terminal_backdrop',
                    // colour-scheme toggle: brighten low-contrast foregrounds
                    'omt_terminal_contrast_boost'],
            },
            {
                id: 'terminal',
                keys: ['term_font_family', 'term_font_size', 'term_render_flush_ms',
                    'term_reconnect_overlay_grace_ms', 'omt_paste_safety_mode', 'omt_global_shortcut',
                    'files_hide_dotfiles', 'files_view_wrap', 'omt_terminal_color_presets_v1'],
                dynamicPrefix: 'term_color_scheme:',
            },
            {
                id: 'shortcuts',
                keys: ['omt_shortcuts', 'terminal_snippets'],
            },
            {
                id: 'softkb',
                keys: ['terminal_kb_layout', 'terminal_kb_switch_layout', 'terminal_kb_shuangpin', 'terminal_kb_layout_list',
                    'terminal_kb_flick', 'terminal_kb_haptic',
                    'terminal_kb_lp_delay', 'terminal_kb_scrub_gain', 'terminal_kb_slop_gain',
                    'terminal_kb_expand_native', 'omt_soft_kb_auto', 'omt_ime_pan_lift',
                    // Floating keyboard preference, key row height, and user-learned Pinyin lexicon.
                    'omt_normal_keyboard_floating', 'terminal_kb_key_rows_height',
                    'terminal_kb_user_phrases', 'terminal_kb_user_freq'],
            },
            {
                // omt_agent_plugins is NOT here — see _configBackupExcluded
                // (issue #16 W8-06): it records which plugin.js the user
                // agreed to run from which workspace, a per-source decision.
                id: 'agent',
                keys: ['omt_agent_enabled', 'omt_agent_active_profile', 'omt_acp_enter_mode',
                    'omt_acp_install_npmmirror', 'omt_acp_install_npm_registry',
                    'omt_agent_dock', 'omt_agent_placement', 'omt_agent_dock_width', 'omt_agent_max_steps', 'omt_agent_max_duration_min', 'omt_agent_max_run_tokens_k', 'omt_agent_inject_clock', 'omt_agent_max_parallel', 'omt_agent_memory_off', 'omt_agent_disabled_tools', 'omt_agent_ui_state', 'omt_agent_window_states_v1'],
            },
            {
                // Device-keyed documents (`terminalDeviceUi`, the paste-off
                // list, the TOFU pins) travel whole, entries keyed by omts
                // device id. A restore onto a browser that has never seen one
                // of those devices keeps the entry dormant — it matches again
                // the moment the device shows up in the list, and an entry for
                // a device that never returns is inert, so no merge or pruning
                // rule is needed here.
                //
                // `omt_known_hosts` (the TOFU anchor: device Ed25519 public
                // key + verification metadata, no secret material) is in scope
                // because dropping it would open a blind TOFU window after a
                // restore. It does NOT travel through the generic write loop:
                // `_configBackupGatedKeys()` routes it through the pin gate
                // below, so a file can never silently re-point a pin.
                id: 'devices',
                keys: ['terminalDeviceUi', 'terminalDevicePasteFileOff', 'terminalDeviceSessionDefaults',
                    'omt_p2p_off_devices', 'omt_p2p_disabled',
                    // Relay-first (2026-11): the global switch and the
                    // per-device overrides are viewer preferences with the
                    // same device-keyed shape (no secret material).
                    'omt_p2p_relay_first', 'omt_p2p_relay_first_devices', 'omt_known_hosts',
                    // #3 per-device proxy overrides — same device-keyed shape.
                    // LOCAL-ONLY vs user_prefs (a proxy address is this
                    // machine's network topology), but the backup FILE is an
                    // explicit user action on a user-authored artifact, so it
                    // rides the snapshot (#3 design §1).
                    'omt_device_proxy_v1',
                    // Per-device ACP default working directory & per-agent provider/model preferences.
                    'omt_device_acp_default_cwd_v1', 'omt_device_acp_agent_defaults_v1'],
            },
            {
                // Global new-session defaults (cmd/args/cwd per target OS).
                // LOCAL-ONLY by design — they are executed on devices, so they
                // must never live in / travel through user_prefs (a
                // compromised omts could plant a command). They DO travel in
                // the backup FILE: import is an explicit user action on a
                // user-authored artifact, the same trust level as
                // terminal_snippets (which can type arbitrary text into a
                // terminal).
                id: 'session',
                keys: ['terminalSessionDefaults'],
            },
            {
                id: 'sync',
                keys: ['terminalSessionOrder', 'terminalGroupOrder'],
            },
            {
                // One entry per (server, provider) pair, so the key set is
                // discovered at export time instead of listed here. These are
                // pin-like fingerprint records, but the IMPORT direction gets
                // NO plain overwrite: a hand-edited file could plant a record
                // that a later attacker descriptor would then compare equal
                // against (requiresOAuthTrustConfirmation compares the STORED
                // record — codex review round-1 disproved the old "the login
                // path re-runs it" claim). _configBackupRestoreOAuthTrust
                // applies first_seen semantics instead: missing → write,
                // identical → no-op, conflicting → KEEP LOCAL so the next
                // login naturally asks.
                id: 'oauth',
                keys: [],
                dynamicPrefix: 'omt_oauth_trust:',
            },
            {
                id: 'general',
                keys: ['omt_client_name', 'omt_omta_auto_check_enabled'],
            },
        ];
    }

    // Keyed by literal key; the reason tokens are asserted by the registry
    // test (and read by nothing else — the settings copy states the policy).
    _configBackupExcluded() {
        return {
            // Secrets: the browser's Ed25519 private key and the session token.
            // `omt_known_hosts` is NOT here — it is public-key material and is
            // exported through the pin gate above.
            omt_identity: 'credential',
            omt_jwt_token: 'credential',
            terminal_kb_clipboard: 'credential',
            omt_browser_identity_reset: 'process-state',
            omt_agent_order: 'local-override',
            omt_developer_mode: 'process-state',
            omt_claude_tui_wrap: 'process-state', // Clear the retired preference on sign-out.
            omt_files_session_state_v1: 'process-state',
            // Manual rollback knob for the P2P switch dwell (no UI; an
            // operator sets '0' to disable the dwell). Machine-local
            // behavior override, not a user preference to carry.
            omt_p2p_switch_dwell_ms: 'local-override',
            // Host topology: another machine's omts URL or omtc install
            // source is not a preference, and a wrong one strands the
            // browser (the omtc source feeds Add-Device commands — the
            // pinned key especially is per-deployment trust material).
            omt_server_url: 'environment',
            omt_legacy_profile_name: 'environment',
            omt_direct_device_names_v1: 'environment',
            omt_direct_device_names_v2: 'environment',
            omt_direct_device_meta_v1: 'environment',
            omt_omtc_source: 'environment',
            omt_omtc_pubkey: 'environment',
            // The unified pin (sources simplification 2026-09-26): same
            // family as omt_omtc_pubkey — per-deployment trust material.
            omt_mirror_pubkey: 'environment',
            // Channel preset (2026-09-20) → RETIRED by the mirror list
            // (2026-09-24): omt_default_mirror read-time fallback explains
            // it, tail.html removes it on sight — never exported.
            omt_channel_preset: 'retired-key-cleanup',
            // Mirror list (2026-09-24): same family as omt_omtc_source —
            // which mirror is reachable is a property of the network this
            // machine sits in, not a cross-device preference.
            omt_default_mirror: 'environment',
            omt_auto_mirror_resolved: 'environment',
            omt_omta_auto_check_last_day: 'environment',
            omt_peers_online_enabled: 'environment',
            omt_peers_notify_bubble: 'environment',
            omt_peers_notify_badge: 'environment',
            omt_custom_mirrors: 'environment',
            // +Device mirror memory → RETIRED (sources simplification
            // 2026-09-26): the picker now defaults to the Sources & Updates
            // mirror every time; tail.html removes the key on sight.
            omt_addclient_last_mirror: 'retired-key-cleanup',
            // Retired key (sources rewrite): the only live reference is
            // tail.html's idempotent cleanup removeItem — never exported.
            omt_install_source: 'retired-key-cleanup',
            omt_recent_terminal_devices: 'environment',
            // Agent provider profiles carry user-typed `extra_headers` (may be
            // an API key) and private `base_url`s; perms/yolo are a security
            // posture that must be re-decided on each device, not inherited.
            omt_agent_profiles: 'may-carry-header-secrets',
            omt_agent_perm_rules: 'security-policy',
            omt_agent_yolo: 'security-policy',
            // Standing instructions become part of Osan's system prompt. A
            // backup file must not be able to put words there: they are
            // typed again on each device.
            omt_agent_instructions: 'security-policy',
            // Notes are recalled into the prompt as well, and hold what the
            // user told Osan about their machines.
            omt_agent_memory: 'security-policy',
            // A schedule acts on its own; it is set up on each device.
            omt_agent_schedules: 'security-policy',
            omt_acp_permission_mode_v1: 'security-policy',
            omt_device_acp_perm_v1: 'security-policy',
            omt_device_acp_yolo: 'security-policy',
            omt_device_last_acp_agent_v1: 'environment',
            omt_recent_cwds: 'environment',
            omt_session_first_seen: 'usage-history',
            omt_agent_mcp_fingerprints: 'derived-trust',
            omt_agent_mcp_withdrawn: 'derived-trust',
            // Which workspace's plugin.js the user enabled (keyed by
            // workspace root id and directory, valued by content hash —
            // issue #16 W8-06). Trust in code that lives on disk: carried to
            // another browser it would switch on whatever plugin of that
            // name sits there.
            omt_agent_plugins: 'derived-trust',
            // Rebuildable caches, one-time migration flags, in-flight state.
            omt_agent_draft_text_v1: 'device-local-ephemeral',
            omt_agent_recovery_v1: 'device-local-ephemeral',
            omt_page_sessions_v1: 'device-local-page-sessions',
            omt_page_groups_v1: 'device-local-page-sessions',
            omt_page_main_window_v1: 'device-local-ephemeral',
            omt_page_handoff_req_v1: 'device-local-ephemeral',
            omt_page_handoff_ack_v1: 'device-local-ephemeral',
            omt_startup_colors_v1: 'derived-cache',
            omt_reload_diag: 'device-local-diagnostics',
            omt_diag_alive: 'device-local-diagnostics',
            omt_diag_hb: 'device-local-diagnostics',
            omt_diag_exit: 'device-local-diagnostics',
            // Hardware-keyboard event forensics switch (gitea #10): a
            // this-device debugging flag, never a cross-device preference.
            omt_kbtrace: 'device-local-diagnostics',
            // Transient write/read-back probe of the debug console's `storage`
            // command; removed in the same call, never a preference.
            __omt_storage_probe: 'process-state',
            // Pre-create probe (sessions.js _localCreateStorageWritable):
            // proves the local store accepts and keeps a fresh write before
            // the server row is created; removed immediately after.
            __omt_create_storage_probe: 'process-state',
            omt_paste_image_enabled: 'legacy-migration',
            // Retired browser-local cache, still deleted on sight.
            terminalSessionActivityUnread: 'legacy-migration',
            omt_paste_image_migrated_notice: 'process-state',
            // One-shot absorb of the legacy CSV + roamed device_ui.p2pOff
            // into the local omt_p2p_off_devices (terminal.js
            // getP2pDisabledDevices). Pure process flag — the absorbed DATA
            // travels as omt_p2p_off_devices.
            omt_p2p_roam_migrated: 'process-state',
            // "今日不再弹出，且自动断开" paywall preference (terminal.js
            // _paywallAutoDetachActive): a device-local calendar-day flag.
            // Roaming it would apply one device's "don't ask" choice to a
            // different device on a different day.
            omt_paywall_autodetach_day: 'process-state',
            // Local create-intent records (sessions.js _registerLocalCreate):
            // TTL'd (10 min) spawn authorizations for exact session ids.
            // Inert process state — a record can only ever spawn its own
            // session id, so carrying it to another browser is meaningless;
            // re-deciding a create on each device is the security posture.
            terminalPendingCreates: 'process-state',
            omt_pending_meta: 'process-state',
            omt_pending_upgrade: 'process-state',
            omt_onboarding_confirmed: 'process-state',
            // Usage history and screen-specific transient layout.
            omt_floating_keyboard: 'local-layout',
            omt_docked_keyboard_expanded: 'local-layout',
            sub_term_panel_size: 'local-layout',
            terminal_kb_recent: 'usage-history',
        };
    }

    // Dynamic key families (template/concatenated names).
    _configBackupExcludedPrefixes() {
        return [
            { prefix: 'omt_pref_sync_pending_', reason: 'process-state' },
            { prefix: 'groupCollapsed_', reason: 'transient-ui' },
            { prefix: 'omt_split_layout:', reason: 'local-layout' },
            { prefix: 'omt_hide_public_stun_hint_v1:', reason: 'local-device-preference' },
            { prefix: 'omt_normal_session:', reason: 'local-layout' },
            { prefix: 'omt.catalog.v1.', reason: 'derived-cache' },
            { prefix: 'omt.draft.v1.', reason: 'local-only unsent conversation text' },
            { prefix: 'omt_session_recent:', reason: 'usage-history' },
            { prefix: 'term_session_font:', reason: 'local-session-preference' },
            { prefix: 'omt_page_main_window_v1:', reason: 'device-local-ephemeral' },
            { prefix: 'omt_page_handoff_req_v1:', reason: 'device-local-ephemeral' },
            { prefix: 'omt_page_handoff_ack_v1:', reason: 'device-local-ephemeral' },
        ];
    }

    _clearOmtaLocalStorage() {
        let cleared = true;
        try {
            const storage = localStorage;
            const sections = this._configBackupSections();
            const keys = new Set(sections.flatMap(section => section.keys));
            for (const key of Object.keys(this._configBackupExcluded())) keys.add(key);
            // Legacy names shared by pages on the origin have no owner marker.
            for (const key of ['theme', 'vibeMode', 'sidebar-width']) keys.delete(key);
            keys.delete('omt_browser_identity_reset');
            const prefixes = [
                ...sections.map(section => section.dynamicPrefix).filter(Boolean),
                ...this._configBackupExcludedPrefixes().map(rule => rule.prefix),
            ];
            for (let i = 0; i < storage.length; i++) {
                const key = storage.key(i);
                if (key && prefixes.some(prefix => key.startsWith(prefix))) keys.add(key);
            }
            for (const key of keys) {
                try { storage.removeItem(key); } catch (_) { cleared = false; }
            }
        } catch (_) {
            cleared = false;
        }
        return cleared;
    }

    async _clearOmtaIndexedDB() {
        if (typeof indexedDB === 'undefined') return true;
        // Disable all live ACP view cache flush timers, wait for in-flight saves,
        // and close the IDB handle before deleting so buffered writes never resurrect
        // plaintext history after sign-out/wipe.
        try {
            if (typeof window.__omtAcpView?.AcpSessionView?.disableAllCacheWritesAndClose === 'function') {
                await window.__omtAcpView.AcpSessionView.disableAllCacheWritesAndClose();
            } else {
                await window.__omtAcpView?.AcpSessionView?.closeHistoryCache?.();
            }
        } catch (_) {}
        // Signed metadata's revision database is a rollback floor, independent
        // of the browser identity. Leave it in place across sign-out.
        const databases = ['omt_trusted_devices', 'omt-rename-intent', 'omt_agent', 'omt_acp_history_v1', 'omt_split_history_v1'];
        const results = await Promise.all(databases.map(name => new Promise(resolve => {
            try {
                const request = indexedDB.deleteDatabase(name);
                const timeout = setTimeout(() => resolve(false), 5000);
                const settle = (success) => {
                    clearTimeout(timeout);
                    resolve(success);
                };
                request.onsuccess = () => settle(true);
                request.onerror = () => settle(false);
            } catch (_) {
                resolve(false);
            }
        })));
        return results.every(Boolean);
    }

    // localStorage calls whose first argument is an expression the registry
    // test cannot resolve on its own (a computed member, a function
    // parameter). Each entry names the expression and every key it can stand
    // for — those keys must still be classified above; this list only tells the
    // scanner where to look.
    _configBackupIndirectKeys() {
        return [
            {
                expression: 'def.storageKey',
                // settings.js advanced-terminal tunables only.
                files: ['settings.js'],
                keys: ['term_render_flush_ms', 'term_reconnect_overlay_grace_ms'],
            },
            {
                expression: 'mirrorStorageKey',
                files: ['settings.js'],
                keys: ['omt_omtc_source', 'omt_mirror_pubkey', 'omt_omtc_pubkey', 'omt_default_mirror', 'omt_auto_mirror_resolved'],
            },
            {
                // soft_keyboard.js iterates its tunable table and reads each
                // key through the loop variable.
                expression: 'key',
                files: ['soft_keyboard.js'],
                keys: ['terminal_kb_haptic', 'terminal_kb_lp_delay', 'terminal_kb_scrub_gain',
                    'terminal_kb_slop_gain', 'terminal_kb_expand_native'],
            },
            {
                // sessions.js seeding + app.js OAuth trust writes take their
                // storage key as a variable.
                expression: 'storageKey',
                files: ['sessions.js', 'app.js'],
                keys: ['terminalSessionOrder', 'terminalGroupOrder', 'terminalDeviceUi',
                    'terminalDevicePasteFileOff'],
                dynamicPrefixes: ['omt_oauth_trust:', 'omt.catalog.v1.'],
            },
            ...['prevSnapshotKey', 'snapshotKey'].map(expression => ({
                expression,
                files: ['devices.js'],
                keys: [],
                dynamicPrefixes: ['omt.catalog.v1.'],
            })),
            { expression: 'this._draftKey', files: ['acp_view.js'], keys: [], dynamicPrefixes: ['omt.draft.v1.'] },
            { expression: 'normalized', files: ['acp_view.js'], keys: [], dynamicPrefixes: ['omt.draft.v1.'] },
            ...['oldDraftKey', 'newDraftKey'].map(expression => ({
                expression,
                files: ['sessions.js'],
                keys: [],
                dynamicPrefixes: ['omt.draft.v1.'],
            })),
            { expression: 'draftKey', files: ['dialog.js'], keys: [], dynamicPrefixes: ['omt.draft.v1.'] },
            ...['storageKey', 'view.storageKey'].map(expression => ({
                expression,
                files: ['split_view.js'],
                keys: [],
                dynamicPrefixes: ['omt_split_layout:'],
            })),
            {
                expression: 'normalSessionKey',
                files: ['app.js'],
                keys: [],
                dynamicPrefixes: ['omt_normal_session:'],
            },
            {
                expression: 'sessionFontKey',
                files: ['terminal.js'],
                keys: [],
                dynamicPrefixes: ['term_session_font:'],
            },
            {
                expression: 'colorKey',
                files: ['terminal.js'],
                keys: [],
                dynamicPrefixes: ['term_color_scheme:'],
            },
            {
                expression: 'keys.heartbeat',
                files: ['page_sessions.js'],
                keys: ['omt_page_main_window_v1'],
                dynamicPrefixes: ['omt_page_main_window_v1:'],
            },
            {
                expression: 'keys.request',
                files: ['page_sessions.js'],
                keys: ['omt_page_handoff_req_v1'],
                dynamicPrefixes: ['omt_page_handoff_req_v1:'],
            },
            {
                expression: 'keys.ack',
                files: ['page_sessions.js'],
                keys: ['omt_page_handoff_ack_v1'],
                dynamicPrefixes: ['omt_page_handoff_ack_v1:'],
            },
            {
                // debug_console.js `storage` sums the byte size of every key
                // that currently exists — a read-only diagnostic sweep, so the
                // variable stands for the whole store rather than a key family;
                // it writes nothing and logs only lengths, never values.
                expression: 'k',
                files: ['debug_console.js'],
                keys: [],
            },
        ];
    }

    // Exported keys whose restore must not be a plain overwrite: the caller
    // runs them through a dedicated gate instead of the generic write loop.
    // Exact keys: `omt_known_hosts` (device trust anchors, prompted gate).
    // Dynamic prefix: `omt_oauth_trust:*` (login trust anchors, keep-local
    // gate — see _configBackupRestoreOAuthTrust).
    _configBackupGatedKeys() {
        return ['omt_known_hosts'];
    }

    _configBackupGatedPrefixes() {
        return ['omt_oauth_trust:'];
    }

    _configBackupWhitelist() {
        const map = new Map();
        for (const section of this._configBackupSections()) {
            for (const key of section.keys) map.set(key, section.id);
        }
        return map;
    }

    _configBackupReadStorage() {
        try {
            return globalThis.localStorage || null;
        } catch (e) {
            return null;
        }
    }

    // Present at export time for a section whose keys are not enumerable in
    // code (one entry per server/provider pair).
    _configBackupDynamicKeys(storage, section) {
        if (!section.dynamicPrefix) return [];
        const out = [];
        try {
            for (let i = 0; i < storage.length; i += 1) {
                const key = storage.key(i);
                if (typeof key === 'string' && key.startsWith(section.dynamicPrefix)) out.push(key);
            }
        } catch (e) { /* storage unavailable — nothing to collect */ }
        return out.sort();
    }

    // Raw-string snapshot of every whitelisted key that is actually set.
    _configBackupCollect(storage) {
        const sections = {};
        for (const section of this._configBackupSections()) {
            const body = {};
            for (const key of section.keys.concat(this._configBackupDynamicKeys(storage, section))) {
                let value = null;
                try { value = storage.getItem(key); } catch (e) { continue; }
                if (value !== null) body[key] = value;
            }
            if (Object.keys(body).length) sections[section.id] = body;
        }
        return sections;
    }

    _configBackupCount(sections) {
        return Object.values(sections).reduce((sum, body) => sum + Object.keys(body).length, 0);
    }

    // gitea#19 P2 遗留：备份的 app_version 要记导出时实际激活的 omta 版本，
    // 不能直接信 build 期注入的 __OMT_WEB_ASSETS_VERSION__ —— 壳 OTA 激活
    // 新页面后它仍是旧值（同 notifyOmtaReady 的根因）。优先问 native 的
    // omta_update_get_status（current_version 是当前页面的唯一权威），
    // 注入全局仅作无该 command 老壳的 fallback（老壳不 OTA，不会 stale）。
    async _configBackupAppVersion() {
        const bridge = typeof window !== 'undefined' ? window.__omtShellBridge : null;
        const invoke = bridge?.invokeCommand?.(window);
        if (typeof invoke === 'function') {
            try {
                const status = await invoke('omta_update_get_status');
                const native = String((status && status.current_version) || '').trim();
                if (native) return native;
            } catch (e) { /* 老壳无该 command —— 落到注入全局 */ }
        }
        try {
            return String(globalThis.__OMT_WEB_ASSETS_VERSION__ || '');
        } catch (e) {
            return '';
        }
    }

    // Belt and braces on top of the whitelist: nothing excluded may ever
    // appear as a key of the payload about to be written to a file. Checked on
    // the key set (not on the serialized text) so a snippet whose *content*
    // mentions e.g. "omt_identity" cannot block a legitimate export.
    _configBackupAssertSafe(sections) {
        const excluded = this._configBackupExcluded();
        const prefixes = this._configBackupExcludedPrefixes();
        for (const body of Object.values(sections)) {
            for (const key of Object.keys(body)) {
                const byPrefix = prefixes.find(rule => key.startsWith(rule.prefix));
                if (Object.prototype.hasOwnProperty.call(excluded, key) || byPrefix) {
                    throw new Error('omt-backup:unsafe-key:' + key);
                }
            }
        }
    }

    // --- Export ---

    _configBackupFileName() {
        const now = new Date();
        const pad = (value) => String(value).padStart(2, '0');
        const stamp = `${now.getFullYear()}${pad(now.getMonth() + 1)}${pad(now.getDate())}`
            + `-${pad(now.getHours())}${pad(now.getMinutes())}`;
        return `omt-config-${stamp}.json`;
    }

    async _configBackupExport(triggerBtn) {
        return this._runExclusiveUiAction('settings:configBackupExport', {
            button: triggerBtn || '[data-settings-config-export]',
        }, async () => {
            const msg = this._configBackupMsg();
            try {
                const storage = this._configBackupReadStorage();
                if (!storage) {
                    msg('settings_backup_export_failed', { message: 'localStorage' }, true);
                    return;
                }
                const sections = this._configBackupCollect(storage);
                if (!this._configBackupCount(sections)) {
                    msg('settings_backup_export_empty', undefined, true);
                    return;
                }
                this._configBackupAssertSafe(sections);
                const password = await this.showPrompt(
                    this.t('settings_backup_export_password_title'),
                    this.t('settings_backup_export_password_hint'),
                    { type: 'password' });
                if (password === null) return;
                const envelope = {
                    kind: this._configBackupKind(),
                    version: this._configBackupVersion(),
                    created_at: new Date().toISOString(),
                    app_version: await this._configBackupAppVersion(),
                    encrypted: !!password,
                };
                if (password) {
                    const salt = crypto.getRandomValues(new Uint8Array(16));
                    const argon2 = this._argon2idDefaults();
                    const masterKey = await this._deriveMasterKey(password, salt,
                        { kdf: 'argon2id', ...argon2 });
                    // Domain label registered in docs/kdf-domains.md.
                    const key = await this._deriveSubKey(masterKey, 'omt-config-backup-v1');
                    const { iv, ciphertext } = await this._aesEncrypt(key, JSON.stringify({ sections }));
                    Object.assign(envelope, {
                        kdf: 'argon2id',
                        argon2,
                        salt: this._toBase64(salt),
                        iv,
                        ciphertext,
                    });
                } else {
                    envelope.sections = sections;
                }
                await this._configBackupSaveText(JSON.stringify(envelope, null, 2), this._configBackupFileName());
                msg('settings_backup_export_done', { count: this._configBackupCount(sections) });
            } catch (error) {
                if (String(error && error.message || '').startsWith('omt:')) {
                    msg('settings_backup_kdf_unavailable', undefined, true);
                    return;
                }
                msg('settings_backup_export_failed', { message: this._configBackupErrorText(error) }, true);
            }
        });
    }

    async _configBackupSaveText(text, filename) {
        const mime = 'application/json';
        // On native shells (desktop & Android), prefer the save bridge so the
        // export lands directly in the system Downloads directory instead of
        // silently failing in Android WebView's `<a download>` handler.
        const saveInvoke = (typeof this._fileSaveBridgeInvoke === 'function')
            ? this._fileSaveBridgeInvoke() : null;
        if (saveInvoke && typeof this._saveFileViaBridge === 'function') {
            try {
                const bytes = new TextEncoder().encode(text);
                const { handle, path } = await this._saveFileViaBridge(
                    saveInvoke, bytes, filename, { mime });
                if (typeof this._showFileSavedModal === 'function') {
                    this._showFileSavedModal(handle, path, filename, bytes.length);
                }
                return;
            } catch (_) { /* fall back to mobile share sheet or browser download below */ }
        }
        if (this._shellInfo?.mobile_shell) {
            const bridge = typeof window !== 'undefined' ? window.__omtShellBridge : null;
            const invoke = bridge?.invokeCommand?.(window);
            if (typeof invoke === 'function') {
                try {
                    await invoke('share_text', { text, title: filename, mime });
                    return;
                } catch (_) { /* fall back to browser download below */ }
            }
        }
        const blob = new Blob([text], { type: mime });
        const url = URL.createObjectURL(blob);
        const a = document.createElement('a');
        a.href = url;
        a.download = filename;
        document.body.appendChild(a);
        a.click();
        a.remove();
        setTimeout(() => URL.revokeObjectURL(url), 5000);
    }

    // --- Import ---

    _configBackupPick() {
        const input = document.getElementById('configBackupImportFile');
        if (input) input.click();
    }

    _configBackupReadFile(file) {
        return new Promise((resolve, reject) => {
            const reader = new FileReader();
            reader.onload = () => resolve(String(reader.result || ''));
            reader.onerror = () => reject(reader.error || new Error('read failed'));
            reader.readAsText(file);
        });
    }

    // Header pass: everything knowable without the password. `kind`/`version`
    // are rejected loudly so a future format is never half-understood.
    _configBackupParseHeader(text) {
        let raw = null;
        try {
            raw = JSON.parse(text);
        } catch (e) {
            throw new Error('omt-backup:json');
        }
        if (!raw || typeof raw !== 'object' || Array.isArray(raw)) throw new Error('omt-backup:json');
        if (raw.kind !== this._configBackupKind()) throw new Error('omt-backup:kind');
        const version = Number(raw.version);
        if (!Number.isInteger(version) || version < 1) throw new Error('omt-backup:version');
        if (version > this._configBackupVersion()) throw new Error('omt-backup:version');
        return {
            raw,
            version,
            encrypted: raw.encrypted === true,
            created_at: typeof raw.created_at === 'string' ? raw.created_at : '',
            app_version: typeof raw.app_version === 'string' ? raw.app_version : '',
        };
    }

    async _configBackupDecryptPayload(raw, password) {
        // Backup envelopes are always Argon2id — anything else (a typo, a
        // foreign file, a tampered kdf field) is rejected outright instead of
        // falling into _recordKdfParams's legacy-PBKDF2 branch, which exists
        // for old identity records and would just mislabel the failure.
        if (!raw || raw.kdf !== 'argon2id') throw new Error('omt-backup:kdf');
        // A tampered envelope must not be able to demand absurd wasm memory or
        // CPU: the KDF parameters are bounds-checked before use.
        const kdf = this._recordKdfParams(raw);
        if (!kdf) throw new Error('omt-backup:kdf');
        if (typeof raw.salt !== 'string' || !raw.salt
            || typeof raw.iv !== 'string' || typeof raw.ciphertext !== 'string') {
            throw new Error('omt-backup:encrypted');
        }
        const masterKey = await this._deriveMasterKey(password, this._fromBase64(raw.salt), kdf);
        const key = await this._deriveSubKey(masterKey, 'omt-config-backup-v1');
        let plaintext = null;
        try {
            plaintext = await this._aesDecrypt(key, raw.iv, raw.ciphertext);
        } catch (e) {
            // AES-GCM tag mismatch: wrong password or corrupted file.
            throw new Error('omt-backup:decrypt');
        }
        let payload = null;
        try {
            payload = JSON.parse(plaintext);
        } catch (e) {
            throw new Error('omt-backup:json');
        }
        if (!payload || typeof payload !== 'object' || Array.isArray(payload)) throw new Error('omt-backup:json');
        return payload;
    }

    // Keep only keys this build exports, inside the section that owns them.
    _configBackupFilterSections(raw) {
        const whitelist = this._configBackupWhitelist();
        const dynamic = this._configBackupSections()
            .filter(section => section.dynamicPrefix)
            .map(section => ({ prefix: section.dynamicPrefix, section: section.id }));
        const ownerOf = (key) => {
            const owner = whitelist.get(key);
            if (owner) return owner;
            const rule = dynamic.find(entry => key.startsWith(entry.prefix));
            return rule ? rule.section : null;
        };
        const sections = {};
        let skipped = 0;
        for (const [sectionId, body] of Object.entries(raw && typeof raw === 'object' ? raw : {})) {
            if (!body || typeof body !== 'object' || Array.isArray(body)) continue;
            const kept = {};
            for (const [key, value] of Object.entries(body)) {
                if (typeof value !== 'string' || ownerOf(key) !== sectionId) {
                    skipped += 1;
                    continue;
                }
                kept[key] = value;
            }
            if (Object.keys(kept).length) sections[sectionId] = kept;
        }
        return { sections, skipped };
    }

    async _configBackupImportFileChanged(ev) {
        const input = ev && ev.target;
        const file = input && input.files && input.files[0];
        if (input) input.value = ''; // allow re-picking the same file
        if (!file) return;
        const msg = this._configBackupMsg();
        this._configImportPending = null;
        try {
            const text = await this._configBackupReadFile(file);
            const header = this._configBackupParseHeader(text);
            let payload = null;
            if (header.encrypted) {
                const password = await this.showPrompt(
                    this.t('settings_backup_import_password_title'),
                    this.t('settings_backup_import_password_hint'),
                    { type: 'password' });
                if (password === null) {
                    this._configBackupRenderPreview();
                    return;
                }
                payload = await this._configBackupDecryptPayload(header.raw, password);
            } else {
                payload = header.raw;
            }
            const { sections, skipped } = this._configBackupFilterSections(payload.sections);
            if (!this._configBackupCount(sections)) throw new Error('omt-backup:empty');
            // Second gate: should the whitelist ever be mis-edited to include
            // a protected key, the import refuses the file instead of writing it.
            this._configBackupAssertSafe(sections);
            this._configImportPending = {
                filename: String(file.name || ''),
                created_at: header.created_at,
                app_version: header.app_version,
                encrypted: header.encrypted,
                sections,
                skipped,
            };
            this._configBackupRenderPreview();
            msg(header.encrypted ? 'settings_backup_import_decrypted' : 'settings_backup_import_ready');
        } catch (error) {
            this._configBackupRenderPreview();
            this._configBackupImportError(error);
        }
    }

    // Every failure mode gets its own sentence: "wrong password" and "not a
    // backup file" must never look alike.
    _configBackupImportError(error) {
        const msg = this._configBackupMsg();
        const detail = String(error && error.message || error || '');
        if (detail.startsWith('omt:')) {
            msg('settings_backup_kdf_unavailable', undefined, true);
            return;
        }
        const reason = detail.startsWith('omt-backup:') ? detail.slice('omt-backup:'.length) : '';
        const keyByReason = {
            json: 'settings_backup_import_err_json',
            kind: 'settings_backup_import_err_kind',
            version: 'settings_backup_import_err_version',
            kdf: 'settings_backup_import_err_kdf',
            encrypted: 'settings_backup_import_err_encrypted',
            decrypt: 'settings_backup_import_err_decrypt',
            empty: 'settings_backup_import_err_empty',
            'unsafe-key': 'settings_backup_import_err_unsafe',
        };
        const key = keyByReason[reason.split(':')[0]];
        if (key) msg(key, undefined, true);
        else msg('settings_backup_import_failed', { message: this._configBackupErrorText(error) }, true);
    }

    _configBackupErrorText(error) {
        const detail = String(error && error.message || error || '');
        return detail.startsWith('omt-backup:') ? detail.slice('omt-backup:'.length) : detail;
    }

    _configBackupFormatTime(iso) {
        const date = new Date(String(iso));
        if (!iso || Number.isNaN(date.getTime())) return '—';
        try { return date.toLocaleString(); } catch (e) { return String(iso); }
    }

    // Checkbox rows: one per section present in the file. Everything is
    // checked by default — a full restore is the common case.
    _configBackupRenderPreview() {
        const host = document.getElementById('configImportPreview');
        if (!host) return;
        const pending = this._configImportPending;
        if (!pending) {
            host.textContent = '';
            host.setAttribute('hidden', '');
            return;
        }
        const rows = this._configBackupSections()
            .filter(section => pending.sections[section.id])
            .map(section => {
                const count = Object.keys(pending.sections[section.id]).length;
                return `<label class="settings-backup-row">
                    <input type="checkbox" data-arg-section="${this.escAttr(section.id)}" checked>
                    <span class="settings-backup-row-name">${this.tHtml('settings_backup_section_' + section.id)}</span>
                    <span class="settings-backup-row-count">${this.escHtml(String(count))}</span>
                </label>`;
            }).join('');
        // created_at / app_version come from the file, so the whole line is
        // escaped at embed time — a hand-written backup must not be able to
        // inject markup into the settings page.
        const source = [
            this.t('settings_backup_import_source_time', { time: this._configBackupFormatTime(pending.created_at) }),
            this.t('settings_backup_import_source_version', { version: pending.app_version || '—' }),
            this.t(pending.encrypted ? 'settings_backup_import_source_encrypted' : 'settings_backup_import_source_plain'),
        ].join(' · ');
        const skipped = pending.skipped
            ? `<div class="settings-backup-note">${this.tHtml('settings_backup_import_skipped', { count: pending.skipped })}</div>`
            : '';
        host.removeAttribute('hidden');
        host.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`
            <h4 class="settings-block-title">${this.tHtml('settings_backup_import_preview_title')}</h4>
            <div class="settings-section-desc">${this.escHtml(pending.filename)} · ${this.escHtml(source)}</div>
            <div class="settings-backup-rows">${rows}</div>
            ${skipped}
            <div class="settings-actions">
                <button class="modal-btn primary" data-act="config-backup-apply">${this.tHtml('settings_backup_import_apply')}</button>
                <button class="modal-btn" data-act="config-backup-cancel">${this.tHtml('cancel')}</button>
            </div>
        `);
    }

    _configBackupCancelImport() {
        this._configImportPending = null;
        this._configBackupRenderPreview();
        this._configBackupMsg()('cancelled');
    }

    async _configBackupApply(triggerBtn) {
        return this._runExclusiveUiAction('settings:configBackupApply', {
            button: triggerBtn || '[data-act="config-backup-apply"]',
        }, async () => {
            const msg = this._configBackupMsg();
            const pending = this._configImportPending;
            if (!pending) {
                msg('settings_backup_import_err_expired', undefined, true);
                return;
            }
            const storage = this._configBackupReadStorage();
            if (!storage) {
                msg('settings_backup_import_failed', { message: 'localStorage' }, true);
                return;
            }
            // No preview DOM (programmatic call) means "everything"; an empty
            // selection is a user choice we must not widen back to everything.
            const boxes = [...document.querySelectorAll('#configImportPreview input[type="checkbox"]')];
            const selected = new Set(boxes.filter(box => box.checked)
                .map(box => box.getAttribute('data-arg-section')));
            if (boxes.length && !selected.size) {
                msg('settings_backup_import_nothing_selected', undefined, true);
                return;
            }
            const gated = new Set(this._configBackupGatedKeys());
            const gatedPrefixes = this._configBackupGatedPrefixes();
            let applied = 0;
            let failed = 0;
            for (const [sectionId, body] of Object.entries(pending.sections)) {
                if (boxes.length && !selected.has(sectionId)) continue;
                for (const [key, value] of Object.entries(body)) {
                    // Trust anchors never ride the generic write loop.
                    if (gated.has(key) || gatedPrefixes.some((p) => key.startsWith(p))) continue;
                    try {
                        storage.setItem(key, value);
                        applied += 1;
                    } catch (e) {
                        failed += 1;
                    }
                }
            }
            // Device pins: own gate (async — it can prompt).
            const pins = await this._configBackupRestoreKnownHosts(pending.sections, selected, boxes.length > 0);
            if (pins.invalid) failed += pins.invalid;
            applied += pins.added + pins.refreshed + pins.adopted;
            // OAuth login-trust records: keep-local gate (no prompt; see the
            // function comment for why the login path owns the confirmation).
            const oauth = this._configBackupRestoreOAuthTrust(pending.sections, selected, boxes.length > 0);
            applied += oauth.added;
            if (applied) this._configBackupResyncPrefs(pending.sections, selected);
            this._configImportPending = null;
            this.settingsTab('backup');
            msg(failed ? 'settings_backup_import_partial' : 'settings_backup_import_done',
                { count: applied, failed }, failed > 0);
            this._configBackupRenderPinSummary(pins, oauth);
        });
    }

    // --- Device pin gate (known_hosts) ---

    // The pins are public-key material (device Ed25519 identity keys), so a
    // backup carries them — but the IMPORT direction is a trust decision: a
    // hand-edited file could re-point a pin at an attacker key. The gate
    // mirrors the live AUTH path's state machine (`resolveKnownHostsDecision`,
    // trust.js) and its modal (`showTofuPrompt`, Reject is the default focus):
    //
    //   no local pin      → write the imported row verbatim (first_seen
    //                       equivalent: the source is the user's own backup,
    //                       so no ceremony is needed)
    //   same fingerprint  → keep the local row, refresh last_seen only
    //   different pin     → ask; accept adopts the imported row, reject (or
    //                       no confirm handler) keeps the local one
    //
    // Device ids pass the same charset rule the load path enforces (#128).
    // Every decision re-reads known_hosts fresh and saves right after it (the
    // live path re-reads at the write for the same reason): the confirm()
    // await yields, and deciding against a snapshot taken before it would let
    // a twin tab's or the live flow's concurrent write be silently clobbered
    // by the whole-map save (codex review round-1 reproduced the rollback).
    async _configBackupRestoreKnownHosts(sections, selected, hasSelection) {
        const none = { added: 0, refreshed: 0, adopted: 0, rejected: 0, invalid: 0 };
        const body = sections && sections.devices;
        if (!body || typeof body.omt_known_hosts !== 'string') return none;
        if (hasSelection && !selected.has('devices')) return none;
        let imported = null;
        try {
            imported = JSON.parse(body.omt_known_hosts);
        } catch (e) {
            return { ...none, invalid: 1 };
        }
        if (!imported || typeof imported !== 'object' || Array.isArray(imported)) {
            return { ...none, invalid: 1 };
        }
        const load = typeof this._knownHostsLoad === 'function'
            ? () => this._knownHostsLoad()
            : () => {
                try { return JSON.parse(globalThis.localStorage?.getItem('omt_known_hosts') || '{}'); }
                catch (e) { return {}; }
            };
        const save = typeof this._knownHostsSave === 'function'
            ? (hosts) => this._knownHostsSave(hosts)
            : (hosts) => globalThis.localStorage?.setItem('omt_known_hosts', JSON.stringify(hosts));
        const confirm = typeof this.showTofuPrompt === 'function'
            ? (oldEntry, newEntry) => this.showTofuPrompt(document, oldEntry, newEntry)
            : null;
        const nowIso = new Date().toISOString();
        const result = { ...none };
        for (const [deviceId, row] of Object.entries(imported)) {
            if (typeof this._isValidKnownHostsDeviceId === 'function'
                && !this._isValidKnownHostsDeviceId(deviceId)) {
                result.invalid += 1;
                continue;
            }
            if (!row || typeof row !== 'object' || Array.isArray(row)
                || typeof row.fingerprint !== 'string' || !row.fingerprint) {
                result.invalid += 1;
                continue;
            }
            // Fresh read per device — see the concurrency note above.
            const hosts = load() || {};
            const current = hosts[deviceId] || null;
            // Shared with the live path so "same pin?" can never drift.
            const decision = this.resolveKnownHostsDecision(current, row, nowIso);
            if (decision.action === 'first_seen') {
                hosts[deviceId] = row;
                save(hosts);
                result.added += 1;
                continue;
            }
            if (decision.action === 'match') {
                hosts[deviceId] = { ...current, last_seen: nowIso };
                save(hosts);
                result.refreshed += 1;
                continue;
            }
            const accepted = confirm ? await confirm(decision.oldEntry, decision.newEntry) : false;
            if (!accepted) {
                result.rejected += 1;
                continue;
            }
            // The modal yielded: the local state may have moved while we
            // waited, and the user accepted against the pre-await snapshot —
            // re-decide instead of reusing that consent.
            const fresh = load() || {};
            const redone = this.resolveKnownHostsDecision(fresh[deviceId] || null, row, nowIso);
            if (redone.action === 'match') {
                fresh[deviceId] = { ...fresh[deviceId], last_seen: nowIso };
                result.refreshed += 1;
            } else {
                // 'changed' (still conflicting) or 'first_seen' (the row
                // vanished): the user explicitly accepted this exact row for
                // this device, so adopt it either way.
                fresh[deviceId] = { ...row, last_seen: nowIso };
                result.adopted += 1;
            }
            save(fresh);
        }
        return result;
    }

    // --- OAuth login-trust gate (omt_oauth_trust:*) ---

    // The records are trust anchors like the device pins, so the same
    // first_seen semantics apply — minus the prompt: the login path already
    // owns the right confirmation moment (it compares the STORED record
    // against the descriptor parsed from the omts-served authorize URL,
    // `requiresOAuthTrustConfirmation`), so keeping the local row on conflict
    // makes the next login ask on its own. A plain overwrite here would
    // silence exactly that comparison (codex review round-1).
    //
    //   no local record → write (first_seen equivalent)
    //   identical       → nothing to do
    //   different       → KEEP LOCAL, count it, next login confirms
    _configBackupRestoreOAuthTrust(sections, selected, hasSelection) {
        const none = { added: 0, kept: 0 };
        if (hasSelection && !selected.has('oauth')) return none;
        const body = sections && sections.oauth;
        if (!body) return none;
        const storage = this._configBackupReadStorage();
        if (!storage) return none;
        const result = { ...none };
        for (const [key, value] of Object.entries(body)) {
            if (!key.startsWith('omt_oauth_trust:') || typeof value !== 'string') continue;
            let local = null;
            try { local = storage.getItem(key); } catch (e) { local = null; }
            if (local === value) continue;
            if (local !== null && local !== undefined) {
                result.kept += 1;
                continue;
            }
            try {
                storage.setItem(key, value);
                result.added += 1;
            } catch (e) { /* leave it to the retry on next import */ }
        }
        return result;
    }

    _configBackupRenderPinSummary(pins, oauth) {
        const el = typeof document !== 'undefined' ? document.getElementById('configBackupDetail') : null;
        if (!el || (!pins && !oauth)) return;
        const lines = [];
        const line = (key, count) => {
            if (!count) return;
            lines.push(this.t(key, { count }));
        };
        line('settings_backup_import_pins_added', pins && pins.added);
        line('settings_backup_import_pins_refreshed', pins && pins.refreshed);
        line('settings_backup_import_pins_adopted', pins && pins.adopted);
        line('settings_backup_import_pins_rejected', pins && pins.rejected);
        line('settings_backup_import_oauth_added', oauth && oauth.added);
        line('settings_backup_import_oauth_kept', oauth && oauth.kept);
        el.textContent = lines.join(' · ');
        el.style.display = lines.length ? 'block' : 'none';
    }

    // The four server-synced prefs are mirrored back to omts through the
    // regular pending-marker channel, so a restore on a fresh browser reaches
    // the account (and therefore the other devices) too.
    _configBackupResyncPrefs(sections, selected) {
        const wanted = (sectionId) => !selected.size || selected.has(sectionId);
        const arrayOf = (body, key) => {
            if (!body || typeof body[key] !== 'string') return null;
            try {
                const parsed = JSON.parse(body[key]);
                return Array.isArray(parsed) ? parsed : null;
            } catch (e) {
                return null;
            }
        };
        if (wanted('sync')) {
            const body = sections.sync;
            const sessionOrder = arrayOf(body, 'terminalSessionOrder');
            if (sessionOrder && typeof this._syncUserPref === 'function') {
                this._syncUserPref('session_order', sessionOrder);
            }
            const groupOrder = arrayOf(body, 'terminalGroupOrder');
            if (groupOrder && typeof this._syncUserPref === 'function') {
                this._syncUserPref('group_order', groupOrder);
            }
            // terminalSessionDefaults needs no resync — it is local-only by
            // design (see _configBackupSections); the generic write loop above
            // already restored it into localStorage.
        }
        if (wanted('appearance')) {
            const body = sections.appearance;
            if (body && typeof body.omt_toolbar_position === 'string') {
                this._syncToolbarPosition?.();
            }
        }
        if (wanted('softkb')) {
            const body = sections.softkb;
            if (body && typeof body.omt_normal_keyboard_floating === 'string') {
                this._normalKeyboardFloating = null;
            }
            if (this._kb && body) {
                if (typeof body.terminal_kb_user_phrases === 'string'
                    && typeof this._kb._readUserPinyinPhrases === 'function') {
                    this._kb._userPinyinPhrases = this._kb._readUserPinyinPhrases();
                }
                if (typeof body.terminal_kb_user_freq === 'string'
                    && typeof this._kb._readUserPinyinFreq === 'function') {
                    this._kb._userPinyinFreq = this._kb._readUserPinyinFreq();
                }
            }
        }
        if (wanted('devices')) {
            const body = sections.devices;
            const pasteFileOff = arrayOf(body, 'terminalDevicePasteFileOff');
            if (pasteFileOff) {
                this._pasteFileOff = null;
                if (typeof this._syncUserPref === 'function') {
                    this._syncUserPref('device_paste_file_off', pasteFileOff);
                }
            }
            // terminalDeviceSessionDefaults needs no resync — it is
            // local-only by design (executable per-device parameters, not a
            // preference; see _configBackupSections); the generic write loop
            // above already restored it into localStorage. (The old
            // terminalDevicePasteImageOn key died with the File Paste
            // rename, #232.)
            if (body && typeof body.terminalDeviceUi === 'string' && typeof this._syncDeviceUiPref === 'function') {
                // Drop the memoized document (and the paste-off memo) so the
                // next read sees what was just written.
                this._deviceUi = null;
                this._pasteFileOff = null;
                this._syncDeviceUiPref();
            }
        }
    }

    // --- Settings page ---

    _configBackupMsg() {
        return (key, params, isError) => {
            const el = typeof document !== 'undefined' ? document.getElementById('configBackupMsg') : null;
            if (!el) return;
            el.style.color = isError ? 'var(--omt-danger)' : 'var(--omt-accent)';
            el.textContent = this.t(key, params);
            el.setAttribute('role', 'status');
            el.style.display = 'block';
        };
    }

    _renderBackupSettings(el) {
        // A preview belongs to the render that produced it; re-entering the
        // page starts clean rather than offering to apply a stale parse.
        // 收割期不清：离屏渲染不得丢用户正在确认的导入预览（codex P2）。
        if (!this._settingsHarvestMode) this._configImportPending = null;
        el.innerHTML = (globalThis.__omtTrustedHtml || ((v) => v))(`
            <h3 class="settings-section-title">${this.tHtml('settings_backup_tab')}</h3>
            <div class="settings-section-desc">${this.tHtml('settings_backup_desc')}</div>
            <div class="settings-block">
                <h4 class="settings-block-title">${this.tHtml('settings_backup_export_title')}</h4>
                <p class="settings-backup-copy">${this.tHtml('settings_backup_export_desc')}</p>
                <div class="settings-actions">
                    <button class="modal-btn primary" data-settings-config-export data-act="config-backup-export">${this.tHtml('settings_backup_export_button')}</button>
                </div>
            </div>
            <div class="settings-block">
                <h4 class="settings-block-title">${this.tHtml('settings_backup_import_title')}</h4>
                <p class="settings-backup-copy">${this.tHtml('settings_backup_import_desc')}</p>
                <div class="settings-actions">
                    <button class="modal-btn" data-act="config-backup-import">${this.tHtml('settings_backup_import_button')}</button>
                    <button class="modal-btn" data-act="config-backup-reload">${this.tHtml('settings_backup_reload_button')}</button>
                    <input type="file" id="configBackupImportFile" accept="application/json,.json" class="settings-backup-file-input">
                </div>
            </div>
            <div class="settings-block" id="configImportPreview" hidden></div>
            <div class="settings-block">
                <h4 class="settings-block-title">${this.tHtml('settings_backup_excluded_title')}</h4>
                <p class="settings-backup-copy">${this.tHtml('settings_backup_excluded_desc')}</p>
            </div>
            <div id="configBackupMsg" class="settings-feedback"></div>
            <div id="configBackupDetail" class="settings-backup-detail" style="display:none"></div>
        `);
        const input = document.getElementById('configBackupImportFile');
        if (input) input.addEventListener('change', (ev) => this._configBackupImportFileChanged(ev));
    }
