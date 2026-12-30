export function detectTauriHost(win = globalThis.window) {
    const loc = win && win.location ? win.location : {};
    return !!(win && (win.__TAURI_INTERNALS__ || win.__TAURI__))
        || typeof (win && win.__OMT_SHELL_INVOKE__) === 'function'
        || !!(win && win.__OMT_SHELL__ && typeof win.__OMT_SHELL__ === 'object')
        || loc.hostname === 'tauri.localhost'
        || loc.protocol === 'tauri:';
}

export function invokeCommand(win = globalThis.window) {
    if (win && typeof win.__OMT_SHELL_INVOKE__ === 'function') {
        return win.__OMT_SHELL_INVOKE__;
    }
    const invoke = win && win.__TAURI__ && win.__TAURI__.core && win.__TAURI__.core.invoke;
    return typeof invoke === 'function' ? invoke : null;
}

const SHELL_INFO_DENYLIST = new Set([
    '__proto__', 'constructor', 'prototype', 'toString', 'valueOf',
    'secret', 'secrets_raw', 'token', 'api_key', 'password',
]);

export function readShellInfo(win = globalThis.window) {
    const raw = win && win.__OMT_SHELL__;
    if (!raw || typeof raw !== 'object') return null;
    const out = {
        contract_version: Number(raw.contract_version || 0),
        omtn_version: typeof raw.omtn_version === 'string' ? raw.omtn_version : '',
        platform: typeof raw.platform === 'string' ? raw.platform : '',
        mobile_shell: raw.mobile_shell === true,
        desktop_shell: raw.desktop_shell === true,
        // Mobile Split View stays in the same WebView and can run on existing
        // mobile shells that predate the capability bit.
        split_view: raw.split_view === true || (raw.split_view === undefined
            && raw.mobile_shell === true && (raw.platform === 'ios' || raw.platform === 'android')),
        split_windows: raw.split_windows === true,
        split_window_restore: raw.split_window_restore === true,
        agent_window: raw.agent_window === true,
        local_assets: raw.local_assets === true,
        soft_keyboard_capable: raw.soft_keyboard_capable === true,
        ws_proxy_available: raw.ws_proxy_available === true,
        ws_device_mux: raw.ws_device_mux === true,
        shared_device_mux: raw.desktop_shell === true && raw.shared_device_mux === true,
        tailscale_derp: raw.tailscale_derp === true,
        account_direct_devices: raw.account_direct_devices === true,
        local_direct_devices: raw.local_direct_devices === true,
        native_shortcut_bridge: raw.native_shortcut_bridge === true,
        // OS-level global shortcut support (omtn-desktop only). Absent on
        // older omtn and all mobile shells — the shortcuts settings page
        // feature-detects it before offering the global hotkey row.
        global_shortcut: raw.global_shortcut === true,
        // installer_download_start streams progress via a core Channel
        // (the v2 event plugin is not installed). Absent on older omtn —
        // the download modal falls back to its legacy path.
        installer_channel: raw.installer_channel === true,
        ssh_install: raw.ssh_install === true,
        // Wizard v2 revision of the SSH install channel (platform-free
        // probe, wizard sessions with credential reuse, key-file picking).
        // Absent on older omtn reads 0 — the v2 wizard UI hides itself.
        ssh_install_version: Number(raw.ssh_install_version || 0),
        // Native APK download pipeline (omtn-android built with the
        // `apk-installer` feature): installer_download_save commits into
        // the system Downloads collection with no dialog. Absent on older
        // omtn and everywhere else — the download modal keeps handing
        // Android downloads to the system browser.
        installer_apk: raw.installer_apk === true,
        // installer_download_reveal — open the platform file manager on a
        // saved artifact (desktop only). Absent on older omtn — the
        // download-complete dialog hides its "open directory" action.
        installer_reveal: raw.installer_reveal === true,
        // open_oauth_session — the OAuth consent surface with automatic
        // return (iOS ASWebAuthenticationSession collapsing on the
        // omt-oauth scheme hop; Android ACTION_VIEW + manifest intent-
        // filter). Absent on older omtn and desktop — the sign-in flow
        // falls back to open_external_url (manual Done, as before).
        oauth_session: raw.oauth_session === true,
        // OAuth handoff (issue #16 W1-01 step 2): the shell reads the
        // `omt-oauth://callback` return link and hands {code, state} back to
        // the page — Android from the Activity intent (a window
        // CustomEvent, see onOAuthHandoff), iOS from the
        // ASWebAuthenticationSession completion (a Tauri event). The
        // callback page then never redeems the flow itself. Absent on
        // older shells and desktop: the sign-in flow keeps polling omts.
        oauth_handoff: raw.oauth_handoff === true,
        android_oauth_profile: raw.android_oauth_profile === true,
        // Google Play Billing + the concurrent terminal-stream quota (issue
        // #229) — true only on the omtn-android Play store variant. Absent
        // on older omtn and every other shell: the plan settings page and
        // the paywall modal feature-detect this bit, and the billing
        // commands are additionally probed with try/catch invoke (no
        // OMTN_CONTRACT bump — same pattern as clipboard_write_text).
        billing: raw.billing === true,
        // omtn_update_check_settings / _set / _now — the shell's own update
        // policy storage and signed-catalog probe (gitea#27). Absent on
        // older omtn: block 4 of the Sources & Updates page
        // hides itself and the startup policy below no-ops. Capability-bit
        // feature detection, no OMTN_CONTRACT bump (same pattern as the
        // billing / oauth_session bits).
        omtn_update_check: raw.omtn_update_check === true,
        omtn_store_update_check: raw.omtn_store_update_check === true,
        app_store_managed: raw.app_store_managed === true,
        // Issue #18: the shell hosts multiple isolated omts profiles. This
        // window only ever learns its OWN profile; the full list lives behind
        // open_profile_switcher. Older shells omit both fields — the Server
        // block in the gear menu stays hidden.
        multi_profile: raw.multi_profile === true,
        workspace_first: raw.workspace_first === true,
        mobile_workspace_accounts: raw.mobile_workspace_accounts === true,
        remote_debug_direct: raw.remote_debug_direct === true,
        local_omtc_setup: raw.local_omtc_setup === true,
        ephemeral_shell: raw.ephemeral_shell === true,
        page_sessions: raw.page_sessions === true,
        p2p: raw.p2p === true,
        directed_events: raw.directed_events === true,
        admin_profile_picker: raw.admin_profile_picker === true,
        proxy_restart_reporting: raw.proxy_restart_reporting === true,
        profile: raw.profile && typeof raw.profile === 'object' ? {
            id: typeof raw.profile.id === 'string' ? raw.profile.id : '',
            name: typeof raw.profile.name === 'string' ? raw.profile.name : '',
            color: typeof raw.profile.color === 'string' ? raw.profile.color : '',
            host: typeof raw.profile.host === 'string' ? raw.profile.host : '',
            direct: raw.profile.direct && typeof raw.profile.direct.ws_url === 'string' ? {
                ws_url: raw.profile.direct.ws_url,
                device_id: raw.profile.direct.device_id,
                fingerprint: raw.profile.direct.fingerprint,
                tailscale: raw.profile.direct.tailscale || null,
            } : null,
        } : null,
        // omta_update_channel_validate — the side-effect-free custom-mirror
        // verify probe (mobile shells ship it from the 4.2.35 train; desktop
        // has it from contract 6 and the add form gates on that instead).
        omta_channel_validate: raw.omta_channel_validate === true,
        mirror_unified_apply: raw.mirror_unified_apply === true,
        official_mirror_auto: raw.official_mirror_auto === true,
        // Files tab save bridge (save_file_begin/write/commit/abort/open/
        // reveal, oh-my-term#30).
        files_save: raw.files_save === true,
        files_save_as: raw.files_save_as === true,
        files_save_raw: raw.files_save_raw === true,
        // omtn↔omtn direct transfer (peer_*, gitea #19).
        peer_transfer: raw.peer_transfer === true,
        peer_local: raw.peer_local === true,
        // omt agent capability bits (agent_secret_*/agent_http_*/agent_fs_*/
        // agent_mcp_*/agent_local_bash). Kept in lockstep with Rust AgentCaps
        // AND forward-compatible via the safe boolean pass-through below.
        agent: raw.agent && typeof raw.agent === 'object' ? {
            secrets: raw.agent.secrets === true,
            http: raw.agent.http === true,
            http_cancel: raw.agent.http_cancel === true,
            fs: raw.agent.fs === true,
            mcp: raw.agent.mcp === true,
            bash: raw.agent.bash === true,
        } : null,
    };
    // Safe default pass-through + explicit denylist for forward-compatible
    // primitive capability flags injected by newer shells so newly added
    // Rust capability bits are never silently stripped to undefined.
    for (const key of Object.keys(raw)) {
        if (Object.prototype.hasOwnProperty.call(out, key) || SHELL_INFO_DENYLIST.has(key)) continue;
        if (!/^[a-z][a-z0-9_]{0,63}$/.test(key)) continue;
        const val = raw[key];
        if (typeof val === 'boolean') out[key] = val;
        else if (typeof val === 'number' && Number.isFinite(val)) out[key] = val;
    }
    if (out.agent && raw.agent && typeof raw.agent === 'object') {
        for (const key of Object.keys(raw.agent)) {
            if (Object.prototype.hasOwnProperty.call(out.agent, key) || SHELL_INFO_DENYLIST.has(key)) continue;
            if (!/^[a-z][a-z0-9_]{0,63}$/.test(key)) continue;
            if (typeof raw.agent[key] === 'boolean') out.agent[key] = raw.agent[key];
        }
    }
    return out;
}

const OMTA_POLICY_CONTRACT = 4;
const OMTA_AUTO_CHECK_KEY = 'omt_omta_auto_check_enabled';
const OMTA_AUTO_CHECK_LAST_DAY_KEY = 'omt_omta_auto_check_last_day';
const OMTA_AUTO_CHECK_SESSION_KEY = 'omt_omta_auto_check_ran';
const OMTN_STARTUP_SESSION_KEY = 'omt_omtn_startup_check_ran';
const DEFAULT_MIRROR_KEY = 'omt_default_mirror';
const AUTO_MIRROR_RESOLVED_KEY = 'omt_auto_mirror_resolved';

const OFFICIAL_OMTA_MIRRORS = [
    {
        id: 'builtin:github',
        url: 'https://github.com/oh-my-term/release-omta/releases/latest/download/omta-update.json',
    },
    {
        id: 'builtin:gitee',
        url: 'https://gitee.com/oh-my-term/release-omta/releases/download/latest/omta-update.json',
    },
    {
        id: 'builtin:ghproxy',
        url: 'https://gh-proxy.com/https://github.com/oh-my-term/release-omta/releases/latest/download/omta-update.json',
    },
];

function localCalendarDay(now = new Date()) {
    const y = now.getFullYear();
    const m = String(now.getMonth() + 1).padStart(2, '0');
    const d = String(now.getDate()).padStart(2, '0');
    return `${y}-${m}-${d}`;
}

async function resolveAutoMirrorForStartup(win, info, invoke) {
    if (info.official_mirror_auto !== true) return;
    let selected = '';
    try { selected = win.localStorage?.getItem(DEFAULT_MIRROR_KEY) || ''; } catch (_) {}
    if (selected && selected !== 'builtin:auto') return;

    const raceOne = (mirror) => new Promise((resolve, reject) => {
        let settled = false;
        const timer = setTimeout(() => {
            if (!settled) { settled = true; reject(new Error('probe timeout')); }
        }, 4500);
        Promise.resolve(invoke('omta_update_channel_validate', {
            manifestUrl: mirror.url,
            pubkeyB64: null,
            allowHttp: false,
        })).then(() => {
            clearTimeout(timer);
            if (!settled) { settled = true; resolve(mirror); }
        }, (err) => {
            clearTimeout(timer);
            if (!settled) { settled = true; reject(err); }
        });
    });

    let winner = null;
    try {
        winner = await Promise.any(OFFICIAL_OMTA_MIRRORS.map(raceOne));
    } catch (_) {
        return;
    }
    if (!winner) return;
    try { win.localStorage?.setItem(AUTO_MIRROR_RESOLVED_KEY, winner.id); } catch (_) {}
    try {
        const cfg = await invoke('omta_update_get_config');
        const currentUrl = String(cfg?.manifest_url || '').trim();
        const isOfficial = !currentUrl || OFFICIAL_OMTA_MIRRORS.some((m) => m.url === currentUrl);
        if (isOfficial && cfg?.allow_http !== true && currentUrl !== winner.url) {
            await invoke('omta_update_set_config', {
                config: {
                    update_enabled: true,
                    manifest_url: winner.url,
                    allow_http: false,
                    pinned_pubkey_b64: null,
                },
            });
        }
    } catch (_) {}
}

/**
 * Apply omta's startup update policy through omtn's side-effect-free probe
 * command. Enabled by default (opt-out via '0') and gated to once per local
 * calendar day so opening omtn triggers at most one background check per day.
 * When the update source is Auto on a shell with `official_mirror_auto`, races
 * the built-in official HTTPS mirrors silently before probing. The day marker
 * is written only after a successful check so an offline launch does not burn
 * today's automatic check.
 */
export async function runOmtaStartupUpdatePolicy(win = globalThis.window) {
    const info = readShellInfo(win);
    const invoke = invokeCommand(win);
    if (!info
        || info.contract_version < OMTA_POLICY_CONTRACT
        || info.local_assets !== true
        || info.app_store_managed
        || typeof invoke !== 'function') {
        return null;
    }
    try {
        if (win.localStorage?.getItem(OMTA_AUTO_CHECK_KEY) === '0') return null;
        if (win.sessionStorage?.getItem(OMTA_AUTO_CHECK_SESSION_KEY) === '1') return null;
        const today = localCalendarDay();
        if (win.localStorage?.getItem(OMTA_AUTO_CHECK_LAST_DAY_KEY) === today) return null;

        await resolveAutoMirrorForStartup(win, info, invoke);

        let status = null;
        try {
            status = await invoke('omta_update_probe');
        } catch (err) {
            const msg = String(err?.message || err || '');
            // Older omtn without omta_update_probe falls back to omta_update_check.
            if (/not found|unknown command|not allowed/i.test(msg)) {
                status = await invoke('omta_update_check');
            } else {
                throw err;
            }
        }
        const state = String(status?.state || '');
        if (!['available', 'update_ready', 'up_to_date', 'quarantined'].includes(state)) {
            return null;
        }
        win.sessionStorage?.setItem(OMTA_AUTO_CHECK_SESSION_KEY, '1');
        try { win.localStorage?.setItem(OMTA_AUTO_CHECK_LAST_DAY_KEY, today); } catch (_) {}
        return status;
    } catch (_) {
        return null;
    }
}

/**
 * gitea#27: the omtn shell's own startup update check. The enabled flag
 * lives on the shell (desktop.json / mobile secure storage) behind
 * omtn_update_check_settings — omta only orchestrates: when the shell allows
 * it, one check per session runs through omtn_update_check_now and the
 * status is returned for the caller to toast. Desktop is notify-only (store
 * policy: no self-update downloads); mobile has no native check yet, so the
 * invoke rejects there and this resolves null. Capability-bit gated
 * (omtn_update_check) — older shells never touch the bridge.
 */
export async function runOmtnStartupUpdateCheckPolicy(win = globalThis.window) {
    const info = readShellInfo(win);
    const invoke = invokeCommand(win);
    if (!info || info.omtn_update_check !== true || typeof invoke !== 'function') {
        return null;
    }
    const checkCommand = info.desktop_shell === true
        ? 'omtn_update_check_now'
        : (info.omtn_store_update_check === true ? 'omtn_store_update_check' : '');
    if (!checkCommand) return null;
    try {
        if (win.sessionStorage?.getItem(OMTN_STARTUP_SESSION_KEY) === '1') return null;
        const settings = await invoke('omtn_update_check_settings');
        if (!settings || settings.enabled !== true) return null;
        const status = await invoke(checkCommand);
        win.sessionStorage?.setItem(OMTN_STARTUP_SESSION_KEY, '1');
        return status && typeof status === 'object' ? status : null;
    } catch (_) {
        return null;
    }
}

export function isShellMode(info) {
    return !!info && Number(info.contract_version) >= 1;
}

export function isLegacyTauriBusinessMode(win = globalThis.window, info = readShellInfo(win)) {
    return detectTauriHost(win) && !isShellMode(info);
}

export function nativeIdentityBridgeAvailable(win = globalThis.window, info = readShellInfo(win)) {
    if (isLegacyTauriBusinessMode(win, info)) return true;
    return isShellMode(info)
        && (info.desktop_shell === true || info.mobile_shell === true)
        && typeof invokeCommand(win) === 'function';
}

export function softKeyboardCapable(win = globalThis.window, info = readShellInfo(win)) {
    if (isShellMode(info)) {
        return info.soft_keyboard_capable === true;
    }
    return !detectTauriHost(win);
}

const READY_BRIDGE_POLL_INTERVAL_MS = 50;
const READY_BRIDGE_POLL_DEADLINE_MS = 3000;

async function waitForInvokeBridge(win) {
    // cold-start 桥竞态时 invoke 可能尚未注入；短轮询等它就绪（对标
    // omta-loader 的 waitForNativeBridge，但时限更短——健康检查不宜久等）。
    const deadline = Date.now() + READY_BRIDGE_POLL_DEADLINE_MS;
    for (;;) {
        const invoke = invokeCommand(win);
        if (typeof invoke === 'function') return invoke;
        if (Date.now() >= deadline) return invoke; // 仍可能为 null
        await new Promise((resolve) => setTimeout(resolve, READY_BRIDGE_POLL_INTERVAL_MS));
    }
}

/**
 * Confirm that the signed omta reached the end of its application
 * initialization. omtn uses this acknowledgement to commit an activated
 * update and its staged release-key rotation.
 *
 * Older omtn builds do not expose `omta_ready`; keep this best-effort so a
 * newer bundled omta remains compatible with those builds. The native bridge
 * may not be injected yet on a cold start; wait briefly for it before giving up.
 */
export async function notifyOmtaReady(win = globalThis.window) {
    const info = readShellInfo(win);
    // info 不依赖桥，先判；不满足直接返回，避免无谓轮询。
    if (!info || info.local_assets !== true) {
        return false;
    }
    const invoke = await waitForInvokeBridge(win);
    if (typeof invoke !== 'function') {
        return false;
    }
    // 版本来源：gitea#19 — 优先向 native 要当前激活版本（omta_update_get_status
    // 的 current_version 是唯一权威：壳 OTA 激活新页面后，build 期注入的
    // __OMT_WEB_ASSETS_VERSION__ 仍是旧值，上报旧版本会让 mark_ready 版本
    // 不匹配、永不 commit，watchdog 每 30s 回滚+隔离 —— omtn-android 存量壳
    // 实测 2026-09-17）。注入全局仅作老壳（无 get_status command）的 fallback。
    let version = '';
    try {
        const status = await invoke('omta_update_get_status');
        version = String((status && status.current_version) || '').trim();
        if (win) {
            if (version) win.__OMT_OMTA_CURRENT_VERSION__ = version;
            if (status && typeof status.source === 'string' && status.source.trim()) {
                win.__OMT_WEB_ASSETS_SOURCE__ = status.source.trim();
            }
        }
    } catch (_) {
        // 老壳没有该 command —— 落到注入全局（老壳不 OTA，全局不会 stale）。
    }
    if (!version) {
        version = String(win && win.__OMT_WEB_ASSETS_VERSION__ || '').trim();
    }
    if (!version) {
        return false;
    }
    try {
        // Newer omtn returns whether the health check actually committed:
        // during a hot swap the state lock is held and mark_ready (try_lock)
        // would silently drop this ready — a perfectly good bundle would then
        // be rolled back and quarantined by the watchdog. `false` → re-send
        // with backoff. Old omtn returns undefined → treat as done (their
        // mark_ready had no lock contention window worth covering).
        for (let attempt = 0; attempt < 5; attempt++) {
            const committed = await invoke('omta_ready', { version });
            if (committed !== false) return true;
            await new Promise(resolve => setTimeout(resolve, 500 * (attempt + 1)));
        }
        return false;
    } catch (_) {
        return false;
    }
}

function desktopTitleBridge(win, info = readShellInfo(win)) {
    if (!isShellMode(info) || !info.desktop_shell) return null;
    return invokeCommand(win);
}

export function installWindowTitleSync(win = globalThis.window, info = readShellInfo(win)) {
    const invoke = desktopTitleBridge(win, info);
    const doc = win && win.document;
    if (!invoke || !doc || typeof doc.querySelector !== 'function') return null;
    const titleEl = doc.querySelector('title');
    if (!titleEl) return null;

    let lastTitle = null;
    const sync = () => {
        const title = String(doc.title || '').trim();
        if (!title || title === lastTitle) return;
        lastTitle = title;
        void invoke('shell_set_window_title', { title });
    };

    const observer = new win.MutationObserver(sync);
    observer.observe(titleEl, {
        childList: true,
        characterData: true,
        subtree: true,
    });
    sync();
    return () => observer.disconnect();
}

export async function openAdminWindow(win = globalThis.window, info = readShellInfo(win)) {
    if (isShellMode(info) && (info.desktop_shell === true || info.mobile_shell === true)) {
        const invoke = invokeCommand(win);
        if (typeof invoke === 'function') {
            // Desktop opens admin.html in a separate window; mobile (omtn-android)
            // navigates the main webview to local admin.html. Both load local
            // admin.html on the main window's origin, so no JWT forwarding is
            // needed. Forward a url for backward compat with shells <= 3.45.3,
            // whose open_admin_window command requires it (they load remote
            // admin).
            const base = String(win.localStorage.getItem('omt_server_url') || '').replace(/\/+$/, '');
            const url = (base || win.location.origin) + '/?page=admin';
            await invoke('open_admin_window', { url });
            return;
        }
    }
    if (typeof win?.open === 'function') {
        win.open('/?page=admin', '_blank', 'noopener');
    }
}

/**
 * Open an additional terminal window on omtn-win / omtn-mac. The native side
 * loads the local onboarding entry (skipped — already complete) and forwards
 * the query string, so an optional sessionId makes the new window connect
 * straight to that session (`terminal.html?session=<id>`).
 *
 * Desktop-shell only by design: omtn-android has no window concept and
 * Not gated on OMTN_CONTRACT — older
 * omtn-desktop builds simply lack the command, so the caller gets the
 * rejection and surfaces an upgrade hint (same pattern as clipboard_write_text).
 * Returns true when the native window was opened; false when this host cannot
 * do multi-window at all.
 */
export async function openTerminalWindow(win = globalThis.window, info = readShellInfo(win), { sessionId } = {}) {
    if (!isShellMode(info) || info.desktop_shell !== true) return false;
    const invoke = invokeCommand(win);
    if (typeof invoke !== 'function') return false;
    await invoke('open_terminal_window', { sessionId: sessionId || null });
    return true;
}

export async function openAgentWindow(win = globalThis.window, info = readShellInfo(win)) {
    if (!isShellMode(info) || info.desktop_shell !== true || info.agent_window !== true) return false;
    const invoke = invokeCommand(win);
    if (typeof invoke !== 'function') return false;
    await invoke('open_terminal_window', { sessionId: null, agent: true });
    return true;
}

export async function openSplitWindow(win = globalThis.window, info = readShellInfo(win), layoutId) {
    if (!info?.split_view || !info.desktop_shell) return false;
    const invoke = invokeCommand(win);
    if (!invoke) return false;
    await invoke('open_terminal_window', {
        sessionId: null, split: true,
        ...(info.split_windows && layoutId ? { splitLayout: layoutId } : {}),
    });
    return true;
}

/**
 * Ask the shell to open its native trusted profile switcher (issue #18).
 * The business page cannot enumerate, create or delete profiles — it only
 * asks for the control surface, so a compromised page can never see another
 * server's address or state. Desktop-shell only; callers gate on
 * `info.multi_profile === true`.
 */
export async function openProfileSwitcher(win = globalThis.window, info = readShellInfo(win), startWith) {
    if (!isShellMode(info) || info.desktop_shell !== true || info.multi_profile !== true) {
        return false;
    }
    const invoke = invokeCommand(win);
    if (typeof invoke !== 'function') return false;
    await invoke('open_profile_switcher', startWith ? { startWith } : undefined);
    return true;
}

/**
 * Keep only absolute http(s) URLs — the page-side mirror of omtn's
 * validate_external_url (crates/omtn-desktop/src/main.rs,
 * crates/omtn-android/src/external_url.rs). Shells re-check natively, but the
 * window.open fallback has no second layer, and terminal OSC 8 hyperlinks are
 * the one caller whose URI comes straight from the remote: the link text can
 * read "https://example.com" while the target is file:// or an app scheme.
 * Returns the URL to open, or '' when it must be dropped.
 */
export function validateExternalUrl(url) {
    const raw = String(url || '');
    if (!raw) return '';
    let parsed;
    try {
        parsed = new URL(raw);
    } catch (_) {
        return '';
    }
    return parsed.protocol === 'http:' || parsed.protocol === 'https:' ? raw : '';
}

export async function openExternalUrl(win = globalThis.window, info = readShellInfo(win), { url } = {}) {
    const targetUrl = validateExternalUrl(url);
    if (!targetUrl) return;
    // Desktop shells have always exposed open_external_url; mobile gained it
    // in OMTN_CONTRACT 5. We try the command and fall back to window.open only
    // when the contract does NOT guarantee it (older mobile) — feature-detected
    // at runtime rather than gated by OMTN_CONTRACT, because bumping the
    // contract would block older omtn from OTA-ing an omta whose other changes
    // don't need the new contract. On shells that DO guarantee the command, a
    // rejected invoke may still have fired the native intent (the promise can
    // reject after the Rust side ran); retrying via window.open would open the
    // download a second time.
    if (isShellMode(info) && (info.desktop_shell === true || info.mobile_shell === true)) {
        const invoke = invokeCommand(win);
        if (typeof invoke === 'function') {
            const commandGuaranteed = Number(info.contract_version || 0) >= 5;
            try {
                await invoke('open_external_url', { url: targetUrl });
                return;
            } catch (_) {
                if (commandGuaranteed) return;
                // Older omtn lacks the command; fall through to window.open.
            }
        }
    }
    if (typeof win?.open === 'function') {
        win.open(targetUrl, '_blank', 'noopener');
    }
}

// Undefined means an older shell (or a browser) owns the web fallback.
export async function readClipboardText(win = globalThis.window, info = readShellInfo(win)) {
    if (!isShellMode(info)) return undefined;
    const invoke = invokeCommand(win);
    if (typeof invoke !== 'function') return undefined;
    try {
        return await invoke('clipboard_read_text');
    } catch (error) {
        if (/unknown command|not found|not registered|unrecognized/i.test(String(error))) return undefined;
        return null;
    }
}

/**
 * Write text to the clipboard.
 *
 * Desktop shells go NATIVE-FIRST (omtn-mac): WKWebView does not reliably
 * settle navigator.clipboard.writeText promises — they can hang forever,
 * which silently strands the terminal selection-copy menu with no feedback.
 * On hosts where the command is missing (older omtn) the invoke rejects
 * immediately and we keep the web path, and on hosts compiled without a
 * native writer the command resolves false — both no-ops for the caller.
 * No OMTN_CONTRACT gate, same reasoning as openExternalUrl: a newer omta
 * must stay OTA-able onto older omtn builds.
 *
 * Android keeps web-first: its WebView rejects the web API promptly (no
 * hang), and the omtn-android `clipboard_write_text` command then catches
 * the copy — that ordering is shipped and verified there.
 */
export async function writeClipboardText(win = globalThis.window, info = readShellInfo(win), { text } = {}) {
    const value = String(text == null ? '' : text);
    if (isShellMode(info) && info.desktop_shell === true) {
        const invoke = invokeCommand(win);
        if (typeof invoke === 'function') {
            try {
                if (await invoke('clipboard_write_text', { text: value }) === true) return;
                // Ok(false): host has no native writer — use the web API.
            } catch (e) {
                // Only "command not found" means older omtn — keep the web
                // path for exactly that case. Real native failures (the size
                // bound, a pasteboard rejection, dispatch failure) must
                // propagate: falling into the web path is precisely what
                // hangs forever on WKWebView.
                const msg = String((e && e.message) || e);
                if (!/not found|unknown command/i.test(msg)) throw e;
            }
        }
    }
    const webClipboard = win && win.navigator && win.navigator.clipboard;
    if (webClipboard && typeof webClipboard.writeText === 'function') {
        try {
            await webClipboard.writeText(value);
            return;
        } catch (_) {
            // fall through to the native command below
        }
    }
    if (isShellMode(info) && info.mobile_shell === true) {
        const invoke = invokeCommand(win);
        if (typeof invoke === 'function') {
            await invoke('clipboard_write_text', { text: value });
            return;
        }
    }
    throw new Error('clipboard write unavailable');
}

/**
 * Copy a PNG image to the system clipboard.
 * On desktop native shells, tries `clipboard_write_image` first (macOS WKWebView
 * and WebKitGTK), falling back to Web Clipboard API (`ClipboardItem`) when the
 * host returns `false` or lacks the command.
 */
export async function writeClipboardImage(win = globalThis.window, info = readShellInfo(win), { pngBlob, pngB64 } = {}) {
    if (isShellMode(info) && info.desktop_shell === true && pngB64) {
        const invoke = invokeCommand(win);
        if (typeof invoke === 'function') {
            try {
                if (await invoke('clipboard_write_image', { pngB64 }) === true) return;
            } catch (e) {
                const msg = String((e && e.message) || e);
                if (!/not found|unknown command/i.test(msg)) throw e;
            }
        }
    }
    const webClipboard = win && win.navigator && win.navigator.clipboard;
    const ClipboardItemCtor = win && win.ClipboardItem;
    if (pngBlob && webClipboard && typeof webClipboard.write === 'function' && typeof ClipboardItemCtor === 'function') {
        await webClipboard.write([new ClipboardItemCtor({ 'image/png': pngBlob })]);
        return;
    }
    throw new Error('clipboard image write unavailable');
}

/**
 * Consume an Android OAuth response intercepted by the native WebView layer.
 * Only the short-lived provider code and state cross this local boundary;
 * the trusted bundled runtime exchanges them directly with omts.
 *
 * Reads and clears `location.hash` and returns the validated fields, or null
 * when no OAuth fragment is present. Desktop receives the equivalent payload
 * as a native event without reloading its main WebView.
 */
export function consumeOauthReturnHash(win = globalThis.window) {
    const loc = win && win.location;
    const hash = loc && typeof loc.hash === 'string' ? loc.hash : '';
    if (!hash || hash.charAt(0) !== '#') return null;
    const params = new URLSearchParams(hash.slice(1));
    const oauthCode = params.get('oauth_code');
    const oauthState = params.get('oauth_state');
    const oauthProvider = params.get('oauth_provider');
    const oauthPurpose = params.get('oauth_purpose');
    const oauthError = params.get('oauth_error');
    const message = params.get('message');
    const code = params.get('code');
    const linked = params.get('oauth_linked');
    const validCallback = oauthCode
        && /^[0-9a-fA-F]{64}$/.test(oauthState || '')
        && /^[A-Za-z0-9_-]{1,64}$/.test(oauthProvider || '')
        && /^(login|link)$/.test(oauthPurpose || '');
    const result = validCallback
        ? { code: oauthCode, state: oauthState, provider: oauthProvider, purpose: oauthPurpose }
        : oauthError
            ? { error: message || oauthError }
        : linked
            ? { linked }
        : message || code
            ? { error: message || code }
            : null;
    if (result) {
        // Strip the fragment so OAuth response material does not linger.
        try {
            const path = (loc.pathname || '') + (loc.search || '');
            win.history.replaceState(null, '', path || loc.href.split('#')[0]);
        } catch (_) {
            // replaceState may throw on cross-origin/file: origins; the
            // in-memory result is still returned so login can complete.
        }
    }
    return result;
}

// ---- OAuth handoff (issue #16 W1-01 step 2) -------------------------------
// The system-browser sign-in no longer lets the callback page redeem the
// flow (whoever's browser finished the consent could park a result for
// whoever ran init). The page asks omts for the shell exchange, the callback
// page hands `code` + `state` back through `omt-oauth://callback?...`, and
// the SHELL delivers them to the page that started the flow — which alone
// holds the poll token omts then demands. Android: MainActivity reads the
// Activity intent and dispatches a window CustomEvent (the same channel as
// `omt:android-insets`). iOS: the ASWebAuthenticationSession completion emits
// a Tauri event. Payload in both: { code, state }.

// Tauri event name (iOS shell → page).
export const OAUTH_HANDOFF_EVENT = 'omt-oauth-handoff';
// DOM event name (Android shell → page).
export const OAUTH_HANDOFF_DOM_EVENT = 'omt:android-oauth-handoff';

// Which delivery channel this host has, or null: the shell must advertise
// the capability bit AND the channel it uses must exist on this host.
function oauthHandoffChannel(win, info) {
    if (!info || info.oauth_handoff !== true) return null;
    if (info.platform === 'android') {
        return win && typeof win.addEventListener === 'function' ? 'dom' : null;
    }
    if (info.platform === 'ios') {
        const listen = win && win.__TAURI__ && win.__TAURI__.event && win.__TAURI__.event.listen;
        return typeof listen === 'function' ? 'tauri' : null;
    }
    return null;
}

/** Can this host hand a system-browser OAuth result back to the page? */
export function oauthHandoffCapable(win = globalThis.window, info = readShellInfo(win)) {
    return oauthHandoffChannel(win, info) !== null;
}

/**
 * Call `cb({ code, state })` whenever the shell hands an OAuth result back.
 * Returns the unsubscribe function, or `false` when this host has no
 * channel (see `oauthHandoffCapable`). Payloads of the wrong shape are
 * dropped here; WHICH flow a result belongs to is the caller's call (the
 * state must match the flow it started).
 */
export async function onOAuthHandoff(win = globalThis.window, info = readShellInfo(win), cb) {
    const channel = oauthHandoffChannel(win, info);
    if (!channel) return false;
    const deliver = (code, state) => {
        if (typeof code !== 'string' || !code || code.length > 4096) return;
        if (!/^[0-9a-fA-F]{64}$/.test(String(state || ''))) return;
        try { cb && cb({ code, state }); } catch (e) { console.error('omt-oauth-handoff:', e); }
    };
    if (channel === 'dom') {
        const handler = (ev) => {
            const detail = ev && ev.detail;
            if (!detail || typeof detail !== 'object') return;
            deliver(detail.code, detail.state);
        };
        win.addEventListener(OAUTH_HANDOFF_DOM_EVENT, handler);
        return () => win.removeEventListener(OAUTH_HANDOFF_DOM_EVENT, handler);
    }
    const listen = win.__TAURI__.event.listen.bind(win.__TAURI__.event);
    const un = await listen(OAUTH_HANDOFF_EVENT, (ev) => {
        const payload = ev && ev.payload;
        if (!payload || typeof payload !== 'object') return;
        deliver(payload.code, payload.state);
    });
    return typeof un === 'function' ? un : () => {};
}

// ---- Google Play Billing (issue #229, Play store variant only) -------------
// The entitlement document is produced by the native shell (schema 1:
// { tier: 'free'|'yearly'|'lifetime', products, expiry_estimate_ms,
// last_query_ms, billing_supported }). Every wrapper returns a null/false
// fallback on hosts without billing instead of throwing, so callers can
// treat "no billing" as "no gate".

export const BILLING_PRODUCT_YEARLY = 'omt_pro_yearly_v1';
export const BILLING_PRODUCT_LIFETIME = 'omt_pro_lifetime_v1';

export function billingCapable(_win = globalThis.window, _info = null) {
    // All in-app billing gates and entry points are disabled.
    return false;
}

function isBillingCommandMissingError(e) {
    // Older omtn / non-Play shells lack the command entirely; feature-detect
    // via the error text (clipboard_write_text convention) instead of an
    // OMTN_CONTRACT gate so newer omta stays OTA-able onto every omtn.
    const msg = String((e && e.message) || e);
    return /not found|unknown command/i.test(msg);
}

/** Refresh against Play and return the entitlement document (null = no billing here). */
export async function fetchBillingEntitlement(win = globalThis.window, info = readShellInfo(win)) {
    if (!billingCapable(win, info)) return null;
    const invoke = invokeCommand(win);
    if (typeof invoke !== 'function') return null;
    try {
        const ent = await invoke('billing_entitlement');
        return ent && typeof ent === 'object' ? ent : null;
    } catch (e) {
        if (isBillingCommandMissingError(e)) return null;
        throw e;
    }
}

/** Launch the Play purchase flow for a product; false when unavailable. */
export async function launchBillingPurchase(win = globalThis.window, info = readShellInfo(win), { productId } = {}) {
    if (!billingCapable(win, info)) return false;
    const invoke = invokeCommand(win);
    if (typeof invoke !== 'function') return false;
    try {
        await invoke('billing_purchase', { productId: String(productId || '') });
        return true;
    } catch (e) {
        if (isBillingCommandMissingError(e)) return false;
        throw e;
    }
}

/** Fetch the store's product catalog (titles + localized prices) for the
 * plan page — null when the shell does not offer the command (desktop
 * falls back to the static copy; Android gained the command in the
 * gitea #10 parity round). */
export async function fetchBillingProducts(win = globalThis.window, info = readShellInfo(win)) {
    if (!billingCapable(win, info)) return null;
    const invoke = invokeCommand(win);
    if (typeof invoke !== 'function') return null;
    try {
        const products = await invoke('billing_products');
        return Array.isArray(products) ? products : null;
    } catch (e) {
        if (isBillingCommandMissingError(e)) return null;
        throw e;
    }
}

/** Re-run the owned-purchase query (restore / out-of-app promo redemption). */
export async function restoreBillingPurchases(win = globalThis.window, info = readShellInfo(win)) {
    if (!billingCapable(win, info)) return null;
    const invoke = invokeCommand(win);
    if (typeof invoke !== 'function') return null;
    try {
        const ent = await invoke('billing_restore');
        return ent && typeof ent === 'object' ? ent : null;
    } catch (e) {
        if (isBillingCommandMissingError(e)) return null;
        throw e;
    }
}

/**
 * Subscribe to entitlement changes the shell emits after a purchase flow
 * settles or a restore refreshes. Returns an unsubscribe function, or
 * `false` when the host has no event API — a recognizable not-subscribed
 * result so the caller does not mark a no-op callback as installed
 * (gitea #10: a false "installed" permanently disabled retries).
 */
export async function onBillingChanged(win = globalThis.window, cb) {
    const t = win && win.__TAURI__;
    const listen = t && t.event && typeof t.event.listen === 'function'
        ? t.event.listen.bind(t.event)
        : null;
    if (typeof listen !== 'function') return false;
    const target = win && typeof win.__omtEventTarget === 'function'
        ? win.__omtEventTarget()
        : undefined;
    const un = await listen('omt-billing:changed', (ev) => {
        try { cb && cb(ev && ev.payload); } catch (e) { console.error('omt-billing:changed:', e); }
    }, target ? { target } : undefined);
    return typeof un === 'function' ? un : () => {};
}
