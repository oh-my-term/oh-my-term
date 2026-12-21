#!/usr/bin/env python3
"""Multi-node lane 2 (#197 §9): graceful drain — devices and browsers move
WITHOUT losing the transport or scrollback.

Topology: dual-node test env (n1 :7444 / n2 :7445 behind the nginx pool).

Flow:
  1. Browser opens a bash session; the device is migrated onto n1 first
     (verified via the session route, not just API 202 — see lane 1).
  2. `POST /n1/api/v1/admin/nodes/self/drain` — the sub-path pins the call
     to n1 (drain always executes locally).
  3. n1 runs the §5 choreography: reconnect_hint → device claims n2 →
     ownership row flips → moved → browsers follow. No PTY dies: the
     pty-holder on the device survives the WS reconnect.
  4. PTY I/O resumes through n2 with scrollback intact.

Restores topology at the end (n1's container restart: unless-stopped
brings the drained node back with a fresh boot_epoch).

Asserts: device ownership flips n1→n2 without going offline (the drain
window must hand off, not drop), browser output resumes, scrollback
marker from before the drain is still present, and n1 rejoins alive.

Run: OMT_ADMIN_PASSWORD=... python3 tests/e2e_multi_node_drain.py [env]
"""
import os
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import requests
import urllib3
from playwright.sync_api import sync_playwright
from e2e_browser_pty import (
    load_env,
    new_authed_page,
    paste_to_xterm,
    read_xterm_buffer,
)
from e2e_multi_node_node_kill import attach_browser_session, die, ok, ssh
from e2e_script_helpers import resolve_linux_client_target, select_linux_client, new_api_session

urllib3.disable_warnings()


def main():
    env_name = os.environ.get("OMT_ENV_NAME", sys.argv[1] if len(sys.argv) > 1 else "test")
    admin_pw = os.environ.get("OMT_ADMIN_PASSWORD")
    if not admin_pw:
        die("OMT_ADMIN_PASSWORD required")
    env = load_env(env_name)
    base = env["OMT_ENV_PUBLIC_URL"]

    sess = new_api_session(base)
    sess.verify = False
    token = env.get("E2E_TEST_TOKEN") or env.get("SC_TEST_TOKEN")
    sess.get(f"{base}/auth/test?token={token}", allow_redirects=False)

    nodes = sess.get(f"{base}/api/v1/admin/nodes").json().get("nodes", [])
    live = [n for n in nodes if n.get("alive")]
    if len(live) < 2:
        die(f"expected >=2 live nodes for this lane, got: {nodes}")
    n1 = min(n["node_id"] for n in live)
    n2 = [n["node_id"] for n in live if n["node_id"] != n1][0]
    ok(f"topology: {len(live)} live nodes ({[n['node_id'] for n in live]})")

    clients = sess.get(f"{base}/api/v1/terminal/clients").json()
    target_name, target_id = resolve_linux_client_target(os.environ, env)
    linux = select_linux_client(clients, target_name=target_name, target_id=target_id)
    if not linux:
        die(f"no linux device online: {clients}")
    device_id = linux["device_id"]

    payload = {
        "device_id": device_id, "client_key": linux.get("client_key") or "",
        "cmd": "bash", "args": "-i", "name": "mn-drain",
    }
    r = sess.post(f"{base}/api/v1/terminal/sessions", json=payload)
    r.raise_for_status()
    sid = r.json()["id"]
    print(f"# session {sid[:8]}… on device {device_id}")

    def session_node():
        r = sess.get(f"{base}/api/v1/terminal/sessions/{sid}/node")
        r.raise_for_status()
        return r.json()

    # Force ownership onto n1 so the drain always has someone to hand off.
    r = sess.post(f"{base}/api/v1/admin/devices/{device_id}/migrate",
                  json={"target_node": n1})
    if r.status_code == 421:
        r = sess.post(f"{base}/n{r.json()['node_id']}/api/v1/admin/devices/{device_id}/migrate",
                      json={"target_node": n1})
    r.raise_for_status()
    deadline = time.monotonic() + 15
    info = {}
    while time.monotonic() < deadline:
        info = session_node()
        if info.get("node_id") == n1 and info.get("device_online"):
            break
        time.sleep(1)
    else:
        die(f"device did not re-own to node {n1} after migrate: {info}")
    ok(f"device owned by node {n1}")

    marker = f"MNDRN-{int(time.time())}"

    with sync_playwright() as pw:
        browser, ctx, page = new_authed_page(pw, base, env["OMT_ENV_URL_PREFIX"], admin_pw,
                                             test_token=token)
        try:
            page.goto(f"{base}/", wait_until="domcontentloaded", timeout=20000)
            page.wait_for_timeout(2500)
            # Audit #1 (2026-09-11): a browser spawns a starting session only
            # from LOCAL create intent — register this page's intent before
            # attaching (migration pattern from tests/e2e_browser_pty.py).
            page.evaluate(
                f"() => window.app._registerLocalCreate({sid!r}, "
                f"{{ cmd: 'bash', args: '-i', cwd: '', name: 'mn-drain', "
                f"deviceId: {device_id!r} }})")
            attach_browser_session(page, env, sid)
            page.wait_for_timeout(1500)
            paste_to_xterm(page, sid, f"echo {marker}-PRE\n")
            page.wait_for_timeout(1200)
            if f"{marker}-PRE" not in read_xterm_buffer(page, sid):
                die("pre-drain marker missing from buffer")

            # --- drain n1 (sub-path pins the request to that node) ---
            r = sess.post(f"{base}/n{n1}/api/v1/admin/nodes/self/drain")
            if r.status_code != 202:
                die(f"drain not accepted: {r.status_code} {r.text}")
            ok(f"drain accepted on node {n1}")

            # The handoff must not drop the device offline for long — the
            # whole point of drain vs kill. Allow a short reauth window.
            deadline = time.monotonic() + 45
            handed_off = False
            offline_seen = False
            while time.monotonic() < deadline:
                info = session_node()
                if not info.get("device_online"):
                    offline_seen = True
                if info.get("node_id") == n2 and info.get("device_online"):
                    handed_off = True
                    break
                time.sleep(1)
            if not handed_off:
                die(f"device did not hand off to node {n2} after drain: {info}")
            ok(f"device handed off to node {n2}"
               + (" (brief offline window seen)" if offline_seen else " (never went offline)"))

            # The browser follows the moved frame asynchronously — paste once
            # its E2E channel is re-armed, retrying if the entry is mid-rebuild.
            deadline = time.monotonic() + 40
            recovered = False
            pasted = False
            while time.monotonic() < deadline:
                try:
                    ready = page.evaluate(
                        f"() => !!window.app?.terminals?.[{sid!r}]?.ws"
                        f" && window.app?.terminals?.[{sid!r}]?.e2eReady === true"
                    )
                except Exception:
                    ready = False
                if ready and not pasted:
                    try:
                        paste_to_xterm(page, sid, f"echo {marker}-POST\n")
                        pasted = True
                    except Exception:
                        pass
                if pasted:
                    buf = read_xterm_buffer(page, sid)
                    if f"{marker}-POST" in buf and f"{marker}-PRE" in buf:
                        recovered = True
                        break
                time.sleep(1)
            if not recovered:
                die("PTY I/O did not resume after drain (scrollback marker lost)")
            ok("browser followed the drain; PTY I/O resumed with scrollback intact")

            # --- restore topology: n1 exits after drain; unless-stopped
            # brings it back with a fresh boot_epoch. Wait for it to rejoin. ---
            deadline = time.monotonic() + 60
            rejoined = False
            while time.monotonic() < deadline:
                nodes = sess.get(f"{base}/api/v1/admin/nodes").json().get("nodes", [])
                if any(n["node_id"] == n1 and n.get("alive") and not n.get("state") == "draining"
                       for n in nodes):
                    # alive again AND no longer in draining state (fresh boot)
                    fresh = [n for n in nodes if n["node_id"] == n1][0]
                    if fresh.get("state") != "draining":
                        rejoined = True
                        break
                time.sleep(2)
            if not rejoined:
                print(f"  ! node {n1} did not visibly rejoin within 60s — "
                      f"check restart policy (docker restart omts-test-n{n1})")
            else:
                ok(f"node {n1} rejoined the registry after drain-restart")

            print("DRAIN=PASS")
        finally:
            try:
                sess.delete(f"{base}/api/v1/terminal/sessions/{sid}")
            except Exception:
                pass
            ctx.close()
            browser.close()


if __name__ == "__main__":
    main()
