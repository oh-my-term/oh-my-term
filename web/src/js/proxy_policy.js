// Per-device proxy policy (#3 三档): PURE policy — which proxy a device's
// sessions use. The MECHANISM (tunneling) is omtn's; we resolve the device's
// effective proxy and pass it per-connection to ws_proxy_open.
//
// Storage (deliberately LOCAL, never user_prefs: a proxy address is a
// this-machine network-topology fact — syncing it across machines is
// meaningless at best): omt_device_proxy_v1 = { "<deviceId>": {mode, url} }
// mode ∈ follow | none | system | custom.
(function () {
    const KEY = 'omt_device_proxy_v1';
    const MODES = ['follow', 'none', 'system', 'custom'];

    // Does the SHELL's global config engage a proxy for the server origin
    // (system mode depends on env — only the shell knows)? Fed by
    // refreshGlobalProxy() from proxy_config_get's egress_active; false
    // until that resolves (the boot-time race window is one local invoke;
    // a failed invoke also lands false — the tunneled legs would error
    // loudly on a real proxy misconfig anyway).
    let globalEgressActive = false;
    // Tracks whether refreshGlobalProxy() actually got a clean answer from
    // proxy_config_get. Tailscale DERP P2P fails closed (stays relay-only)
    // until a contract>=7 shell explicitly confirms no global proxy is active.
    let globalEgressResolved = false;

    function shellInfo() {
        return (window.__omtShellBridge
            && typeof window.__omtShellBridge.readShellInfo === 'function')
            ? window.__omtShellBridge.readShellInfo(window)
            : null;
    }

    function contractAtLeast(min) {
        const info = shellInfo();
        return !!info && Number(info.contract_version || 0) >= min;
    }

    // Pull the shell's global egress state (#3 §0a-4: the P2P relay-only
    // gate must know whether a proxy engages even for devices without an
    // override — "which mode is set" is not the answer, "does a proxy
    // engage" is). Call at boot; the P2 settings page re-calls it after
    // every global save.
    async function refreshGlobalProxy() {
        if (!contractAtLeast(7)) return false;
        const invoke = (window.__omtShellBridge
            && typeof window.__omtShellBridge.invokeCommand === 'function')
            ? window.__omtShellBridge.invokeCommand(window)
            : null;
        if (typeof invoke !== 'function') return false;
        try {
            const cfg = await invoke('proxy_config_get');
            globalEgressActive = !!(cfg && cfg.egress_active);
            globalEgressResolved = true;
        } catch (_) {
            globalEgressActive = false;
            globalEgressResolved = false;
        }
        return globalEgressActive;
    }

    function readOverrides() {
        try {
            const raw = JSON.parse(localStorage.getItem(KEY) || '{}');
            const out = {};
            for (const [id, entry] of Object.entries(raw)) {
                if (entry && MODES.includes(entry.mode)) {
                    out[id] = { mode: entry.mode, url: String(entry.url || '') };
                }
            }
            return out;
        } catch (_) {
            return {};
        }
    }

    function getDeviceProxyOverride(deviceId) {
        if (!deviceId) return null;
        return readOverrides()[deviceId] || null;
    }

    function setDeviceProxyOverride(deviceId, mode, url) {
        if (!deviceId) return;
        const all = readOverrides();
        if (!mode || mode === 'follow') {
            delete all[deviceId];
        } else if (MODES.includes(mode)) {
            all[deviceId] = { mode, url: mode === 'custom' ? String(url || '') : '' };
        }
        localStorage.setItem(KEY, JSON.stringify(all));
    }

    // The proxy spec to pass to ws_proxy_open for this device's sessions.
    // null = pass nothing (the shell's global config decides — also the
    // only safe answer on shells without proxy support, contract < 7).
    function resolveDeviceProxy(deviceId) {
        if (!contractAtLeast(7)) return null;
        const override = getDeviceProxyOverride(deviceId);
        if (!override || override.mode === 'follow') return null;
        if (override.mode === 'custom') {
            const url = override.url.trim();
            // Light prefix precheck so a mistyped URL falls back to the
            // shell global instead of erroring every reconnect (full
            // validation stays on the omtn side). https:// is rejected
            // there in P1, so it counts as misconfig here too.
            // Precheck requires a non-empty authority — the shell's full
            // parse rejects an empty host and would otherwise turn every
            // reconnect into a per-device error loop (P2 review P2-1).
            if (!/^(http|socks5|socks5h):\/\/[^/\s]+/.test(url)) return null;
            return { mode: 'custom', url };
        }
        return { mode: override.mode, url: '' };
    }

    // True when the device's effective egress rides a proxy: an override in
    // system/custom does, none does NOT (explicit direct), and follow /
    // no-override defers to the SHELL's global state (§0a-4 — the UDP data
    // plane has no proxy path and must not become the one leg that silently
    // bypasses the egress policy).
    function deviceProxyForcesRelay(deviceId) {
        const resolved = resolveDeviceProxy(deviceId);
        if (resolved) return resolved.mode !== 'none';
        return globalEgressActive;
    }

    // Fail-closed variant for Tailscale DERP->P2P: while a contract>=7 shell
    // has not yet returned a valid proxy_config_get response (boot race or
    // invoke error), treat follow-global devices as relay-only so P2P
    // candidates are never leaked before egress policy is confirmed.
    function derpDeviceProxyForcesRelay(deviceId) {
        const resolved = resolveDeviceProxy(deviceId);
        if (resolved) return resolved.mode !== 'none';
        const hasNativeProxy = contractAtLeast(7)
            && typeof (window.__omtShellBridge?.invokeCommand?.(window)) === 'function';
        if (hasNativeProxy && !globalEgressResolved) return true;
        return globalEgressActive;
    }

    window.__omtProxyPolicy = {
        getDeviceProxyOverride,
        setDeviceProxyOverride,
        resolveDeviceProxy,
        deviceProxyForcesRelay,
        derpDeviceProxyForcesRelay,
        refreshGlobalProxy,
    };
})();
