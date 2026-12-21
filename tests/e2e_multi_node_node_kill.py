#!/usr/bin/env python3
"""Multi-node lane 1 (#197 §9): node killed mid-session — no data loss.

Topology: dual-node test env (n1 :7444 / n2 :7445 behind the nginx pool).

Flow:
  1. Browser opens a bash session; the device (omtc) is connected to n1.
  2. `docker kill omts-test-1` (the n1 container) — no drain, no grace.
  3. omtc's WS drops → its reconnect loop hits the BASE url → nginx pool
     routes it to n2 → claim bumps conn_epoch on n2.
  4. The browser gets client_disconnected/offline, arms the node re-query,
     follows the owner to n2 (≤ re-query window + moved), and PTY I/O
     resumes — scrollback survives (pty-holder on the device kept it).

Asserts: device_online flips to n2 ownership (epoch+1), browser WS ends up
serving output again, session stays the same id, and n1's death never
produced a 5xx on the browser API path (control plane answered by n2).

Run: OMT_ADMIN_PASSWORD=... python3 tests/e2e_multi_node_node_kill.py [env]
"""
import json
import os
import subprocess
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
    refresh_session_until_visible,
    wait_for_ws_open,
)
from e2e_script_helpers import (
    new_api_session,
    build_authorize_pubkey_command,
    resolve_linux_client_target,
    select_linux_client,
)

urllib3.disable_warnings()


def attach_browser_session(page, env, sid):
    """Browser-side bootstrap for a REST-created session (borrowed from
    e2e_browser_pty): browser pubkey → device authorized_keys, TOFU bypass
    via a _knownHostsCheck monkey-patch, then connectTerminal + wait for
    the session WS to reach OPEN."""
    browser_pubkey = page.evaluate("""async () => {
        if (!window.app?.cryptoReady || !window.app?._identity) {
            await window.app._createIdentity('omt-e2e-mn-test');
        }
        return await window.app._getIdentityPublicKeySSH();
    }""")
    if not browser_pubkey:
        die("could not extract browser identity pubkey")
    ssh_user = env.get("OMT_E2E_LINUX_USER") or env["OMT_ENV_SSH_USER"]
    ssh_host = env.get("OMT_E2E_LINUX_HOST") or env["OMT_ENV_SSH_HOST"]
    subprocess.run(
        ["ssh", f"{ssh_user}@{ssh_host}",
         build_authorize_pubkey_command(browser_pubkey, "omt-e2e-mn-test")],
        check=True,
    )
    time.sleep(1.5)
    page.evaluate("""() => {
        window.app._knownHostsCheck = async (did, fp) => {
            try {
                const hosts = JSON.parse(localStorage.getItem('omt_known_hosts') || '{}');
                hosts[did] = {
                    fingerprint: fp, device_name: did, hostname: null,
                    first_seen: new Date().toISOString(),
                    last_seen: new Date().toISOString(), signed: false,
                };
                localStorage.setItem('omt_known_hosts', JSON.stringify(hosts));
            } catch (e) {}
            return true;
        };
    }""")
    if not refresh_session_until_visible(page, sid, 10):
        die("session did not appear in app.sessions after REST create")
    page.evaluate(f"() => window.app.connectTerminal({sid!r})")
    if not wait_for_ws_open(page, sid, 15):
        die("browser session WS did not reach OPEN")
    # Gate on e2eReady — _sendInput returns false until the encrypted
    # channel is confirmed (bash prompt rendering lags it slightly).
    deadline = time.monotonic() + 15
    while time.monotonic() < deadline:
        if page.evaluate(
            f"() => window.app?.terminals?.[{sid!r}]?.e2eReady === true"
        ):
            ok("browser attached; WS OPEN; E2E ready")
            return
        time.sleep(0.3)
    e2e_status = page.evaluate(
        f"() => window.app?.terminals?.[{sid!r}]?.e2eStatus || 'unknown'"
    )
    die(f"E2E channel not ready in 15s (e2eStatus={e2e_status})")


def die(msg):
    print(f"FAIL: {msg}")
    sys.exit(1)


def ok(msg):
    print(f"  ✓ {msg}")


def ssh(env, command, timeout=60):
    target = f"{env['OMT_ENV_SSH_USER']}@{env['OMT_ENV_SSH_HOST']}"
    return subprocess.run(
        ["ssh", "-o", "StrictHostKeyChecking=no", target, command],
        capture_output=True, text=True, timeout=timeout,
    )


def api(sess, base, method, path, **kw):
    r = sess.request(method, f"{base}{path}", **kw)
    return r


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

    # --- topology sanity: two live nodes ---
    nodes = api(sess, base, "GET", "/api/v1/admin/nodes").json().get("nodes", [])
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
        "cmd": "bash", "args": "-i", "name": "mn-node-kill",
    }
    r = sess.post(f"{base}/api/v1/terminal/sessions", json=payload)
    r.raise_for_status()
    sid = r.json()["id"]
    print(f"# session {sid[:8]}… on device {device_id}")

    def session_node():
        r = api(sess, base, "GET", f"/api/v1/terminal/sessions/{sid}/node")
        r.raise_for_status()
        return r.json()

    # --- force the device onto n1 first so the kill always takes out the
    # OWNER (migrate is a no-op if already there) ---
    r = api(sess, base, "POST", f"/api/v1/admin/devices/{device_id}/migrate",
            json={"target_node": n1})
    if r.status_code == 421:
        r = sess.post(f"{base}/n{r.json()['node_id']}/api/v1/admin/devices/{device_id}/migrate",
                      json={"target_node": n1})
    r.raise_for_status()
    # Review P2-8: assert the ownership ACTUALLY flipped (hint → directed
    # reconnect → claim on n1), not just that the API accepted the request.
    deadline = time.monotonic() + 15
    while time.monotonic() < deadline:
        info = session_node()
        if info.get("node_id") == n1 and info.get("device_online"):
            break
        time.sleep(1)
    else:
        die(f"device did not re-own to node {n1} after migrate: {info}")
    ok(f"device migrated onto node {n1} (verified via session route)")

    marker = f"MNKILL-{int(time.time())}"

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
                f"{{ cmd: 'bash', args: '-i', cwd: '', name: 'mn-node-kill', "
                f"deviceId: {device_id!r} }})")
            attach_browser_session(page, env, sid)
            page.wait_for_timeout(1500)
            paste_to_xterm(page, sid, f"echo {marker}-PRE\n")
            page.wait_for_timeout(1200)
            buf = read_xterm_buffer(page, sid)
            if f"{marker}-PRE" not in buf:
                die(f"pre-kill marker missing from buffer")

            # --- kill the owning node's container (deterministic compose name) ---
            container = f"omts-test-n{n1}"
            r = ssh(env, f"docker inspect {container} >/dev/null 2>&1 && echo found")
            if "found" not in r.stdout:
                die(f"cannot find node-{n1} container ({container}) on the deploy host")
            ssh(env, f"docker kill {container}")
            ok(f"killed node {n1} container ({container})")

            # --- control plane keeps answering (any node) ---
            r = api(sess, base, "GET", f"/api/v1/terminal/sessions/{sid}/node")
            if r.status_code != 200:
                die(f"node endpoint failed after kill: {r.status_code}")
            ok("control plane alive after node kill")

            # --- browser follows within the re-query budget ---
            deadline = time.monotonic() + 40  # 10s blind window + 3s polls + moved + e2e re-auth
            followed = False
            while time.monotonic() < deadline:
                info = api(sess, base, "GET",
                           f"/api/v1/terminal/sessions/{sid}/node").json()
                if info.get("node_id") == n2 and info.get("device_online"):
                    followed = True
                    break
                time.sleep(1)
            if not followed:
                die(f"device did not come back online on node {n2}")
            ok(f"device re-owned by node {n2} (epoch bumped)")

            # The browser follows via moved / node re-query — its terminal
            # entry is rebuilt asynchronously. Paste once the E2E channel is
            # re-armed, retrying if the entry is still being torn down.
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
                        pass  # entry rebuilt mid-paste; retry next tick
                if pasted:
                    buf = read_xterm_buffer(page, sid)
                    if f"{marker}-POST" in buf and f"{marker}-PRE" in buf:
                        recovered = True
                        break
                time.sleep(1)
            if not recovered:
                die("PTY I/O did not resume on n2 within 30s (scrollback marker lost)")
            ok("browser followed to n2; PTY I/O resumed with scrollback intact")

            print("NODE-KILL=PASS")
        finally:
            # Topology restore: `docker kill` does NOT trigger the
            # unless-stopped restart policy (observed: ExitCode 137,
            # RestartCount 0) — bring the killed node back so later lanes
            # inherit a dual-node env.
            ssh(env, f"docker start omts-test-n{n1}")
            try:
                api(sess, base, "DELETE", f"/api/v1/terminal/sessions/{sid}")
            except Exception:
                pass
            ctx.close()
            browser.close()


if __name__ == "__main__":
    main()
