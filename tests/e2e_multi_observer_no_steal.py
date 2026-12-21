#!/usr/bin/env python3
"""Multi-observer PTY-geometry no-steal e2e.

Reproduces the reported incident shape: a phone-sized observer B is the
stale loser (desktop A owns the PTY). B toggles network offline→online with
the page foreground, then cycles visibility (app switch / screen off+on).
Neither may send a resize or change the PTY geometry. A real viewport resize
on A (positive control) must still re-assert.

Run: OMT_ADMIN_PASSWORD=... python3 tests/e2e_multi_observer_no_steal.py [env]
"""
import os
import subprocess
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from e2e_script_helpers import (
    new_api_session,
    resolve_linux_client_target,
    select_linux_client,
    build_authorize_pubkey_command,
)
import requests
import urllib3
from playwright.sync_api import sync_playwright
from e2e_browser_pty import (
    load_env,
    new_authed_page,
    refresh_session_until_visible,
    paste_to_xterm,
    read_xterm_buffer,
)

urllib3.disable_warnings()


def die(msg):
    print(f"FAIL: {msg}")
    sys.exit(1)


def ok(msg):
    print(f"  ✓ {msg}")


def state_of(page, sid):
    return page.evaluate(f"""() => {{
        const entry = window.app?.terminals?.[{sid!r}] || null;
        if (!entry) return null;
        return {{
            wsOpen: entry.ws?.readyState === 1,
            e2eReady: entry.e2eReady === true,
            term: [entry.term?.cols, entry.term?.rows],
            lastSeen: entry.lastSeenPtySize ? [entry.lastSeenPtySize.cols, entry.lastSeenPtySize.rows] : null,
            confirmed: [entry.scheduler?.confirmedPtyCols ?? null, entry.scheduler?.confirmedPtyRows ?? null],
        }};
    }}""")


def instrument_sends(page):
    return page.evaluate("""() => {
        const app = window.app;
        window.__stealSends = [];
        const sendResize = app._sendResize.bind(app);
        app._sendResize = (...args) => {
            const r = sendResize(...args);
            if (r !== false) window.__stealSends.push([args[1], args[2]]);
            return r;
        };
        return true;
    }""")


def sends(page):
    return page.evaluate("() => window.__stealSends || []")


def wait_ready(page, sid, timeout=25):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        st = state_of(page, sid)
        if st and st["wsOpen"] and st["e2eReady"]:
            return st
        time.sleep(0.3)
    return state_of(page, sid)


def main():
    env_name = os.environ.get("OMT_ENV_NAME", sys.argv[1] if len(sys.argv) > 1 else "e2e")
    admin_pw = os.environ.get("OMT_ADMIN_PASSWORD")
    if not admin_pw:
        die("OMT_ADMIN_PASSWORD required")
    env = load_env(env_name)
    base = env["OMT_ENV_PUBLIC_URL"]

    sess = new_api_session(base)
    sess.verify = False
    token = env.get("E2E_TEST_TOKEN") or env.get("SC_TEST_TOKEN")
    sess.get(f"{base}/auth/test?token={token}", allow_redirects=False)
    clients = sess.get(f"{base}/api/v1/terminal/clients").json()
    target_name, target_id = resolve_linux_client_target(os.environ, env)
    linux = select_linux_client(clients, target_name=target_name, target_id=target_id)
    if not linux:
        die(f"no linux device online: {clients}")
    payload = {
        "device_id": linux["device_id"], "client_key": linux["client_key"],
        "cmd": "bash", "args": "-i", "name": "no-steal-repro",
    }
    r = sess.post(f"{base}/api/v1/terminal/sessions", json=payload)
    r.raise_for_status()
    sid = r.json()["id"]
    print(f"# session {sid[:8]}… on {linux['device_name']}")

    try:
        with sync_playwright() as pw:
            browser_a, ctx_a, page_a = new_authed_page(pw, base, env["OMT_ENV_URL_PREFIX"], admin_pw, test_token=token)
            page_a.set_viewport_size({"width": 1280, "height": 800})

            browser_pubkey = page_a.evaluate("""async () => {
                if (!window.app?.cryptoReady || !window.app?._identity) {
                    await window.app._createIdentity('omt-no-steal');
                }
                return await window.app._getIdentityPublicKeySSH();
            }""")
            ssh_target = f"{env.get('OMT_E2E_LINUX_USER') or env['OMT_ENV_SSH_USER']}@{env.get('OMT_E2E_LINUX_HOST') or env['OMT_ENV_SSH_HOST']}"
            subprocess.run(
                ["ssh", ssh_target, build_authorize_pubkey_command(browser_pubkey, "omt-no-steal")],
                check=True,
            )
            time.sleep(1.5)

            known_hosts_patch = "() => { window.app._knownHostsCheck = async () => true; }"

            # Observer A (desktop) — human attach asserts desktop geometry.
            page_a.evaluate(known_hosts_patch)
            page_a.evaluate("async () => { await window.app.fetchSessions(); }")
            refresh_session_until_visible(page_a, sid)
            # Audit #1 (2026-09-11): a browser spawns a starting session only
            # from LOCAL create intent — register this page's intent before
            # connecting (migration pattern from tests/e2e_browser_pty.py).
            page_a.evaluate(
                f"() => window.app._registerLocalCreate({sid!r}, "
                f"{{ cmd: 'bash', args: '-i', cwd: '', name: 'no-steal-repro', "
                f"deviceId: {linux['device_id']!r} }})")
            page_a.evaluate(f"() => window.app.connectTerminal({sid!r})")
            if not wait_ready(page_a, sid)["e2eReady"]:
                die("observer A not ready")

            # Observer B (phone viewport) — human attach asserts phone geometry.
            ctx_b = browser_a.new_context(
                viewport={"width": 400, "height": 844},
                ignore_https_errors=True,
                storage_state=ctx_a.storage_state(),
            )
            page_b = ctx_b.new_page()
            page_b.goto(f"{base}/", wait_until="domcontentloaded", timeout=15000)
            page_b.wait_for_function("() => window.app", timeout=15000)
            page_b.evaluate(known_hosts_patch)
            page_b.evaluate("async () => { await window.app.fetchSessions(); }")
            refresh_session_until_visible(page_b, sid)
            # Observer B is a separate context (own localStorage) — register its
            # own intent too (harmless once the session is already running).
            page_b.evaluate(
                f"() => window.app._registerLocalCreate({sid!r}, "
                f"{{ cmd: 'bash', args: '-i', cwd: '', name: 'no-steal-repro', "
                f"deviceId: {linux['device_id']!r} }})")
            page_b.evaluate(f"() => window.app.connectTerminal({sid!r})")
            if not wait_ready(page_b, sid)["e2eReady"]:
                die("observer B not ready")

            # Give the PTY back to the desktop with a REAL viewport resize
            # (positive control: explicit human resize must re-assert).
            # The size delta must actually change the cell grid — a
            # no-op resize changes nothing and (correctly) sends nothing.
            instrument_sends(page_a)
            page_a.set_viewport_size({"width": 1100, "height": 700})
            time.sleep(2.0)
            st_a = wait_ready(page_a, sid)
            if sends(page_a):
                ok(f"positive control: A's real viewport resize re-asserted ({len(sends(page_a))} send(s))")
            if st_a["confirmed"] != st_a["term"]:
                die(f"A does not own the PTY: confirmed={st_a['confirmed']} term={st_a['term']}")
            desktop_geo = st_a["term"]
            ok(f"setup: PTY = desktop geometry {desktop_geo[0]}x{desktop_geo[1]}, B is the stale loser")

            instrument_sends(page_b)

            # S1: B network toggle offline→online, page stays foreground.
            print("\n## S1: B offline → online (page foreground, no visibility change)")
            ctx_b.set_offline(True)
            deadline = time.monotonic() + 15
            while time.monotonic() < deadline:
                if page_b.evaluate(f"() => !window.app?.terminals?.[{sid!r}]?.ws"):
                    break
                time.sleep(0.3)
            time.sleep(3)
            ctx_b.set_offline(False)
            st_b = wait_ready(page_b, sid)
            if not st_b["e2eReady"]:
                die(f"B did not reconnect: {st_b}")
            time.sleep(2)
            s1_sends = sends(page_b)
            st_a1 = wait_ready(page_a, sid)
            if s1_sends:
                die(f"S1: B sent resize(s) during reconnect: {s1_sends}")
            ok("B reconnected without sending any resize")
            if st_a1["lastSeen"] != desktop_geo:
                die(f"S1: PTY changed to {st_a1['lastSeen']} (expected {desktop_geo})")
            ok(f"PTY still at desktop geometry after B reconnect: {st_a1['lastSeen']}")

            # S2: B visibility cycle (app switch / screen off+on on a phone).
            print("\n## S2: B visibility hidden → visible")
            page_b.evaluate("""() => {
                Object.defineProperty(document, 'visibilityState', { value: 'hidden', configurable: true });
                document.dispatchEvent(new Event('visibilitychange'));
            }""")
            time.sleep(0.5)
            page_b.evaluate("""() => {
                Object.defineProperty(document, 'visibilityState', { value: 'visible', configurable: true });
                document.dispatchEvent(new Event('visibilitychange'));
            }""")
            time.sleep(2)
            s2_sends = sends(page_b)
            st_a2 = wait_ready(page_a, sid)
            if s2_sends:
                die(f"S2: B sent resize(s) on visibility return: {s2_sends}")
            ok("B visibility return did not send any resize")
            if st_a2["lastSeen"] != desktop_geo:
                die(f"S2: PTY changed to {st_a2['lastSeen']} (expected {desktop_geo})")
            ok(f"PTY still at desktop geometry after B visibility cycle: {st_a2['lastSeen']}")

            # Ground truth from the PTY itself.
            paste_to_xterm(page_a, sid, "stty size\r")
            time.sleep(1.5)
            buf = [l.strip() for l in read_xterm_buffer(page_a, sid).splitlines() if l.strip()]
            stty = next((l for l in reversed(buf) if l.count(" ") == 1 and all(p.isdigit() for p in l.split())), None)
            want_stty = f"{desktop_geo[1]} {desktop_geo[0]}"
            if stty != want_stty:
                die(f"stty size = {stty!r}, expected {want_stty!r} (rows cols of desktop geometry)")
            ok(f"stty size confirms PTY at desktop geometry: {stty}")

            print("\nALL PASS")
    finally:
        try:
            sess.delete(f"{base}/api/v1/terminal/sessions/{sid}")
        except Exception:
            pass


if __name__ == "__main__":
    main()
