#!/usr/bin/env python3
"""Verify that omtn-android stays on bundled Tauri assets while using e2e omts.

This test expects the debug APK for the target ABI to be installed and the device to be
reachable through the Android target configured for the testing environment.
Run it through the shared E2E lease wrapper.
"""

from __future__ import annotations

import asyncio
import json
import re
import xml.etree.ElementTree as ET
import subprocess
import sys
import time
import urllib.request
from pathlib import Path

from e2e_oauth_mock_provider import load_env

CDP_DIR = Path(__file__).resolve().parent / "e2e" / "cdp"
sys.path.insert(0, str(CDP_DIR))

from cdp_helper import connect  # noqa: E402

PACKAGE = "com.ohmyterm.mobile.dev"
ACTIVITY = f"{PACKAGE}/com.ohmyterm.mobile.MainActivity"
CDP_PORT = 9223


def adb(serial: str, *args: str) -> str:
    return subprocess.check_output(
        ["adb", "-s", serial, *args], text=True, timeout=30
    ).strip()


def ok(message: str) -> None:
    print(f"  ✓ {message}")


def wait_for_cdp(attempts: int = 60) -> None:
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    last_error: Exception | None = None
    for _ in range(attempts):
        try:
            with opener.open(f"http://127.0.0.1:{CDP_PORT}/json", timeout=2) as resp:
                targets = json.load(resp)
            if any(target.get("type") == "page" for target in targets):
                return
        except Exception as error:
            last_error = error
        time.sleep(0.5)
    raise AssertionError(f"Android WebView CDP did not become ready: {last_error}")


async def wait_for(cdp, expression: str, description: str, attempts: int = 40):
    for _ in range(attempts):
        try:
            value = await cdp.js(expression, timeout=5)
        except Exception:
            value = None
        if value:
            return value
        await asyncio.sleep(0.25)
    raise AssertionError(f"timed out waiting for {description}")


async def touch_element(cdp, selector: str) -> None:
    point = await cdp.js_json(
        """(async () => {
            const element = document.querySelector(%s);
            if (!element) return 'null';
            element.scrollIntoView({ block: 'center', inline: 'center', behavior: 'instant' });
            await new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)));
            const rect = element.getBoundingClientRect();
            const x = rect.left + rect.width / 2;
            const y = rect.top + rect.height / 2;
            const hit = element.contains(document.elementFromPoint(x, y));
            return JSON.stringify({ x, y, width: rect.width, height: rect.height, hit });
        })()"""
        % json.dumps(selector)
    )
    assert point and point["hit"] and point["width"] > 0 and point["height"] > 0, (
        f"element is not touchable: {selector}: {point}"
    )

    async def send(method: str, params: dict) -> None:
        cdp._msg_id += 1
        message_id = cdp._msg_id
        await cdp.ws.send(
            json.dumps({"id": message_id, "method": method, "params": params})
        )
        while True:
            response = json.loads(await asyncio.wait_for(cdp.ws.recv(), timeout=5))
            if response.get("id") == message_id:
                assert "error" not in response, response
                return

    await send(
        "Emulation.setTouchEmulationEnabled",
        {"enabled": True, "maxTouchPoints": 1},
    )
    touch = [
        {
            "x": point["x"],
            "y": point["y"],
            "radiusX": 2,
            "radiusY": 2,
            "force": 1,
            "id": 0,
        }
    ]
    await send(
        "Input.dispatchTouchEvent",
        {"type": "touchStart", "touchPoints": touch},
    )
    await send(
        "Input.dispatchTouchEvent",
        {"type": "touchEnd", "touchPoints": []},
    )


def signed_in(base: str) -> str:
    return """!!window.app && (window.__OMT_SHELL__?.mobile_workspace_accounts
        ? !app._mobileProfileDraft && app._workspaceProfiles?.some(p =>
            p.web_base_url?.replace(/\\/$/, '') === %s && !p.needs_sign_in)
        : app._serverUrl === %s && app._jwtToken?.length > 100)""" % (
        json.dumps(base), json.dumps(base)
    )


async def exercise_add_device_dialog(base: str) -> None:
    cdp = await connect(CDP_PORT)
    try:
        await wait_for(
            cdp,
            signed_in(base),
            "authenticated Android app",
        )
        if await cdp.js("window.__OMT_SHELL__.mobile_workspace_accounts"):
            assert await cdp.js("""(async () => {
                const profile = app._workspaceProfiles.find(p =>
                    p.web_base_url?.replace(/\\/$/, '') === %s && !p.needs_sign_in);
                const result = await app._workspaceServerRequest(profile, 'GET', '/api/v1/devices');
                return Array.isArray(result.devices);
            })()""" % json.dumps(base))
            ok("authenticated workspace device list fetched from the test server")
        assert await cdp.js("app._nativeIdentityBridge === true")
        if await cdp.js("!!document.querySelector('[data-dialog=\"onboarding\"]')"):
            await touch_element(
                cdp,
                '[data-dialog="onboarding"] [data-action="continue"]',
            )
            await wait_for(
                cdp,
                "!document.querySelector('[data-dialog=\"onboarding\"]')",
                "trust-boundary confirmation closed by touch",
            )
            ok("first-run trust boundary was confirmed by touch")
        await cdp.js(
            """(() => {
                const settings = document.getElementById('settingsView');
                if (settings && getComputedStyle(settings).display !== 'none') app.toggleSettings();
                const help = document.getElementById('helpView');
                if (help && getComputedStyle(help).display !== 'none') app.closeHelp();
                app.switchTab('devices');
                return true;
            })()"""
        )
        await touch_element(cdp, "button[data-act=\"open-add-client\"]")
        await wait_for(
            cdp,
            "getComputedStyle(document.getElementById('addClientModal')).display === 'flex'",
            "Add Device modal opened by touch",
        )
        await cdp.js("""Promise.all(document.getElementById('addClientModal')
            .getAnimations({ subtree: true })
            .filter(a => a.effect.getTiming().iterations !== Infinity)
            .map(a => a.finished)).then(() => true)""")
        await touch_element(cdp, '[data-setup-target="account"]')
        await wait_for(
            cdp,
            """(() => {
                const [algorithm, key] = document.getElementById('setupPubkey').textContent.trim().split(' ');
                const command = document.getElementById('setupLinuxCmd').textContent;
                return ['ssh-ed25519', 'ecdsa-sha2-nistp384'].includes(algorithm)
                    && !!key && command.includes(algorithm) && command.includes(key);
            })()""",
            "native-identity setup command",
        )
        state = await cdp.js_json(
            """JSON.stringify({
                nativeIdentity: app._nativeIdentityBridge,
                warning: getComputedStyle(document.getElementById('setupKeyWarning')).display,
                loading: getComputedStyle(document.getElementById('setupLoading')).display,
                command: getComputedStyle(document.getElementById('setupCmdBox')).display,
                success: getComputedStyle(document.getElementById('setupSuccessArea')).display,
            })"""
        )
        assert state["nativeIdentity"] is True, state
        assert state["warning"] == "none", state
        assert state["loading"] == "none", state
        assert state["command"] != "none", state
        assert state["success"] == "none", state
        ok("Add Device used the Android native identity with consistent UI state")

        await touch_element(cdp, "#setupCloseBtn")
        await wait_for(
            cdp,
            "getComputedStyle(document.getElementById('addClientModal')).display === 'none'",
            "Add Device modal closed by touch",
        )
        await asyncio.sleep(1)
        assert await cdp.js(
            "getComputedStyle(document.getElementById('addClientModal')).display === 'none'"
        )
        ok("Close stayed effective after the native identity/token async work")
    finally:
        await cdp.ws.close()


async def exercise_shell_update_ui() -> None:
    cdp = await connect(CDP_PORT)
    try:
        await wait_for(cdp, "!!window.app", "initialized Android app")
        shell = await cdp.js_json("JSON.stringify(window.__OMT_SHELL__)")
        assert shell["contract_version"] == 7
        config = Path(__file__).resolve().parents[1] / "crates/omtn-android/tauri.conf.json"
        assert shell["omtn_version"] == json.loads(config.read_text())["version"]
        assert shell["local_assets"] is True, shell

        await cdp.js("app.openVersionModal()")
        await wait_for(
            cdp,
            "!!document.querySelector('[data-version-modal]')",
            "version dialog",
        )
        version_state = await cdp.js_json(
            """JSON.stringify((() => {
                const modal = document.querySelector('[data-version-modal]');
                const rows = [...modal.querySelectorAll('.version-modal-row')];
                modal.querySelector('[data-version-help="omta"]')?.click();
                const versionNumbers = [...modal.querySelectorAll('.version-number')];
                const versionLefts = versionNumbers.map((node) => Math.round(node.getBoundingClientRect().left));
                const omtaValue = modal.querySelector('[data-version-value="omta"]');
                const updateStatus = omtaValue?.querySelector("[data-version-omta-status]");
                const helpCopy = modal.querySelector('[data-version-help-copy="omta"]');
                return {
                    helpButtons: modal.querySelectorAll('[data-version-help]').length,
                    expandedHelp: [...modal.querySelectorAll('[data-version-help-copy]')]
                        .filter((copy) => !copy.hidden).length,
                    alignedVersions: new Set(versionLefts).size === 1,
                    updateStatus: !!updateStatus?.textContent.trim(),
                    updateFollowsVersion: updateStatus?.previousElementSibling === omtaValue?.querySelector('.version-number'),
                    updateStatusInOmtaRow: !!omtaValue?.querySelector('[data-version-omta-status]'),
                    helpPosition: getComputedStyle(helpCopy).position,
                    helpTextAlign: getComputedStyle(helpCopy).textAlign,
                    omtnVersion: rows[2]?.querySelector('.version-number')?.textContent.trim(),
                };
            })())"""
        )
        assert version_state == {
            "helpButtons": 3,
            "expandedHelp": 1,
            "alignedVersions": True,
            "updateStatus": True,
            "updateFollowsVersion": True,
            "updateStatusInOmtaRow": True,
            "helpPosition": "fixed",
            "helpTextAlign": "left",
            "omtnVersion": shell["omtn_version"],
        }, version_state
        ok("version dialog exposes omts/omta/omtn help and the omta update status")
        await cdp.js("app._closeVersionModal()")

        bridge_state = await cdp.js_json(
            """(async () => {
                const invoke = window.__omtShellBridge.invokeCommand(window);
                const config = await invoke('omta_update_get_config');
                const status = await invoke('omta_update_get_status');
                return JSON.stringify({
                    configObject: !!config && typeof config === 'object',
                    hasEnabled: typeof config?.update_enabled === 'boolean',
                    statusObject: !!status && typeof status === 'object',
                });
            })()"""
        )
        assert all(bridge_state.values()), bridge_state
        ok("omta update configuration and status commands are available")

        opened_settings = await cdp.js(
            """(() => {
                if (getComputedStyle(document.getElementById('settingsView')).display === 'none') {
                    app.toggleSettings();
                    return true;
                }
                return false;
            })()"""
        )
        if opened_settings:
            await wait_for(
                cdp,
                "!!document.getElementById('settDisplayName')",
                "initial profile settings",
                attempts=120,
            )
        await cdp.js("app.settingsTab('install', true)")
        await wait_for(
            cdp,
            "app._settingsTab === 'install' && !!document.getElementById('settOmtaAutoCheck')",
            "omta update policy controls",
        )
        settings_state = await cdp.js_json(
            """JSON.stringify((() => {
                const bar = document.getElementById('settingsMobileBar').getBoundingClientRect();
                const entry = document.querySelector('#settingsMobileMenu [data-tab="install"]');
                return {
                    manualCheck: !!document.querySelector('[data-act=omta-update-check]'),
                    autoCheckToggle: !!document.getElementById('settOmtaAutoCheck'),
                    entryName: entry?.textContent.trim(),
                    expectedEntryName: app.t('omt_omts_source'),
                    barWidth: Math.round(bar.width),
                    viewportWidth: document.documentElement.clientWidth,
                };
            })())"""
        )
        assert settings_state["manualCheck"] is True, settings_state
        assert settings_state["autoCheckToggle"] is True, settings_state
        assert settings_state["entryName"] == settings_state["expectedEntryName"], settings_state
        assert abs(settings_state["barWidth"] - settings_state["viewportWidth"]) <= 1, settings_state
        ok("Sources & Updates has manual and automatic checks and a full-width mobile bar")
        await cdp.js("app.toggleSettings()")
    finally:
        await cdp.ws.close()


def confirm_test_profile(serial: str, base: str) -> None:
    expected = {
        f"Add an account profile for {base}/ on this device?",
        f"在此设备上添加 {base}/ 的账号配置？",
    }
    for _ in range(6):
        dump = adb(serial, "exec-out", "uiautomator", "dump", "/dev/tty")
        if "</hierarchy>" not in dump:
            continue
        tree = ET.fromstring(dump.split("</hierarchy>")[0] + "</hierarchy>")
        elements = {n.get("resource-id"): n for n in tree.iter("node") if n.get("package") == PACKAGE}
        message = elements.get("android:id/message")
        if message is None:
            continue
        if message.get("text") not in expected:
            raise AssertionError("Unexpected native account confirmation")
        button = elements["android:id/button1"]
        x1, y1, x2, y2 = map(int, re.findall(r"\d+", button.attrib["bounds"]))
        adb(serial, "shell", "input", "tap", str((x1 + x2) // 2), str((y1 + y2) // 2))
        return
    raise AssertionError("No native account confirmation for this test server")


async def run_cdp(serial: str, base: str, admin_user: str, admin_pass: str) -> None:
    cdp = await connect(CDP_PORT)
    try:
        await wait_for(cdp, "!!window.__OMT_SHELL__ && document.readyState === 'complete'", "native shell")
        shell = await cdp.js_json("JSON.stringify(window.__OMT_SHELL__)")
        if await cdp.js("location.pathname === '/terminal.html'"):
            await wait_for(cdp, "!!window.app && app._startupAuthReady", "workspace initialization")
        if shell.get("mobile_workspace_accounts") and await cdp.js(
            "location.pathname === '/terminal.html' && !!window.app && !app._serverUrl"
        ):
            if await cdp.js(signed_in(base)):
                print("  SKIP first login and OAuth callbacks on an existing workspace")
                ok("existing workspace account restored")
                return
            await cdp.js("void app._openProfileSetup('account')")
            await wait_for(cdp, "!!document.getElementById('server_url')", "account setup")
        url = await cdp.js("location.origin + location.pathname")
        assert shell["mobile_shell"] is True
        assert shell["local_assets"] is True
        if url == "http://tauri.localhost/onboarding.html":
            ok("onboarding is running from the local Tauri origin")
            await cdp.js(
                """(() => {
                    const input = document.getElementById('server_url');
                    input.value = %s;
                    input.dispatchEvent(new Event('input', { bubbles: true }));
                    document.getElementById('btn-omts').click();
                    return true;
                })()"""
                % json.dumps(base)
            )
            if shell.get("mobile_workspace_accounts"):
                confirm_test_profile(serial, base)
        else:
            assert url.startswith("http://tauri.localhost/"), url
            assert await cdp.js("!!window.app")
    finally:
        await cdp.ws.close()

    cdp = await connect(CDP_PORT)
    try:
        await wait_for(
            cdp,
            "location.origin === 'http://tauri.localhost' && !!window.app",
            "bundled terminal",
        )
        url = await cdp.js("location.href")
        assert url.startswith("http://tauri.localhost/"), url
        assert await cdp.js("app._serverUrl") == base
        assert await cdp.js("app._localAssets") is True
        ok("validated omts without navigating away from bundled terminal.html")

        if await cdp.js(
            "typeof app._jwtToken === 'string' && app._jwtToken.length > 100"
        ):
            ok("native JWT login is active while the WebView remains local")
        else:
            await wait_for(
                cdp,
                "!!document.getElementById('loginSubmitBtn')",
                "login form",
            )
            await cdp.ws.close()
            marker = f"android-callback-e2e-{int(time.time())}"
            for kind, host, nonce in (("shared", base, "c"), ("private", "https://tauri.localhost", "d")):
                await exercise_oauth_callback(base, f"{host}/oauth-callback/{marker}", marker, nonce * 64)
                ok(f"{kind} OAuth callback returned to the login form")
            cdp = await connect(CDP_PORT)
            assert await cdp.js("location.origin") == "http://tauri.localhost"
            assert await cdp.js("app._serverUrl") == base
            await cdp.js(
                """(async () => {
                    document.getElementById('loginUsername').value = %s;
                    document.getElementById('loginPassword').value = %s;
                    await app.handleLogin();
                    return true;
                })()"""
                % (json.dumps(admin_user), json.dumps(admin_pass))
            )
            try:
                await wait_for(
                    cdp,
                    signed_in(base),
                    "native JWT login",
                )
            except AssertionError:
                diagnostics = await cdp.js_json(
                    """JSON.stringify({
                        loginError: document.getElementById('loginError')?.textContent,
                        loginErrorDisplay: document.getElementById('loginError')?.style.display,
                        totpDisplay: document.getElementById('totpStep')?.style.display,
                        serverUrl: app._serverUrl,
                        localAssets: app._localAssets,
                        jwtLength: app._jwtToken?.length || 0,
                        loginButtonDisabled: document.getElementById('loginSubmitBtn')?.disabled,
                        loginViewDisplay: document.getElementById('loginView')?.style.display
                    })"""
                )
                print(f"    login diagnostics: {diagnostics}")
                raise
            assert await cdp.js("location.origin") == "http://tauri.localhost"
            ok("native JWT login succeeded while the WebView remained local")
    finally:
        await cdp.ws.close()


async def exercise_oauth_callback(base: str, callback_url: str, marker: str, state: str) -> None:
    provider_page = f"{base}/metainfo.json"
    cdp = await connect(CDP_PORT)
    try:
        await wait_for(cdp, "!!window.app && !!window.__TAURI__", "Android app")
        await cdp.js(
            """(() => {
                app._pendingOauthError = null;
                const error = document.getElementById('loginError');
                if (error) error.textContent = '';
                return true;
            })()"""
        )
        callback_with_code = f"{callback_url}?code={marker}-code&state={state}"
        assert await cdp.js("app._serverUrl") == base
        assert await cdp.js(
            """(async () => {
                await window.__TAURI__.core.invoke('prepare_oauth_callback', {
                    callbackUrl: %s,
                    providerId: %s,
                    stateNonce: %s,
                    purpose: 'login',
                });
                return true;
            })()"""
            % (
                json.dumps(callback_url),
                json.dumps(marker),
                json.dumps(state),
            )
        )
        await cdp.fire(f"location.assign({json.dumps(provider_page)})")
    finally:
        await cdp.ws.close()

    await asyncio.sleep(2)
    cdp = await connect(CDP_PORT)
    try:
        await wait_for(
            cdp,
            f"location.href.startsWith({json.dumps(provider_page)})",
            "simulated provider page",
        )
        await cdp.fire(f"location.assign({json.dumps(callback_with_code)})")
    finally:
        await cdp.ws.close()

    await asyncio.sleep(2)
    cdp = await connect(CDP_PORT)
    try:
        await wait_for(
            cdp,
            "location.origin === 'http://tauri.localhost' && !!window.app",
            "local OAuth return",
        )
        consumed = await wait_for(
            cdp,
            "!!app._pendingOauthError || !!document.getElementById('loginError')?.textContent",
            "locally consumed OAuth code",
        )
        assert consumed
        assert await cdp.js("app._serverUrl") == base
    finally:
        await cdp.ws.close()


def main() -> None:
    env_name = sys.argv[1] if len(sys.argv) > 1 else "e2e"
    env = load_env(env_name)
    if env.get("OMT_ENV_ROLE") != "testing":
        raise SystemExit(
            f"REFUSE: Android local-assets E2E on role={env.get('OMT_ENV_ROLE')}"
        )

    serial = env["OMT_E2E_ANDROID_ADB_SERIAL"]
    base = env["OMT_ENV_PUBLIC_URL"].rstrip("/")
    previous_stay_on = adb(
        serial, "shell", "settings", "get", "global", "stay_on_while_plugged_in"
    )
    adb(serial, "shell", "svc", "power", "stayon", "true")
    adb(serial, "shell", "input", "keyevent", "WAKEUP")
    adb(serial, "shell", "wm", "dismiss-keyguard")
    adb(serial, "shell", "am", "start", "-W", "-n", ACTIVITY)
    pid = ""
    for _ in range(20):
        result = subprocess.run(
            ["adb", "-s", serial, "shell", "pidof", PACKAGE],
            capture_output=True,
            text=True,
            timeout=10,
        )
        pid = result.stdout.strip()
        if pid:
            break
        time.sleep(0.25)
    if not pid:
        raise SystemExit("omtn-android is not running")
    adb(
        serial,
        "forward",
        f"tcp:{CDP_PORT}",
        f"localabstract:webview_devtools_remote_{pid}",
    )
    wait_for_cdp()

    print("# Android bundled-assets E2E")
    try:
        asyncio.run(
            run_cdp(
                serial, base,
                env["OMT_E2E_ADMIN_USER"],
                env["OMT_E2E_ADMIN_PASS"],
            )
        )
        asyncio.run(exercise_add_device_dialog(base))
        asyncio.run(exercise_shell_update_ui())
    finally:
        adb(
            serial,
            "shell",
            "settings",
            "put",
            "global",
            "stay_on_while_plugged_in",
            previous_stay_on,
        )
    print("Android bundled-assets E2E: PASS")


if __name__ == "__main__":
    main()
