#!/usr/bin/env python3
"""Multi-node lane 4 (#197 §9 / review P2): device goes OFFLINE, the node it
owned through disappears, and the device rejoins on the OTHER node.

Topology: dual-node test env (n1 :7444 / n2 :7445 behind the nginx pool).

Flow:
  1. Device owned by n1; session attached in the browser, scrollback marker.
  2. SIGTERM to the transport ONLY (pid from ~/.omt/terminal.pid — NOT
     `omtc stop`, which also kills the pty-holder and would take the PTYs
     with it). The pty-holder must survive so the takeover re-attaches the
     same sessions. The browser's E2E channel goes down.
  3. Poll the rig MySQL until the ownership row is GONE — release is
     server-side (omts sees the WS close) and must not linger.
  4. `docker kill omts-test-n{n1}`; `omtc takeover` — the pool can only
     deliver the new claim to n2.
  5. Asserts: browser follows within the re-query budget timed from the
     n2-online moment; PTY I/O resumes; the pre-offline scrollback marker
     is intact; MySQL shows a FRESH row (conn_epoch=1) owned by n2.
  6. Restore in `finally` (runs even on failure): n1 container restarted
     and waited for re-registration. PASS is printed only after restore.

Run: OMT_ADMIN_PASSWORD=... python3 tests/e2e_multi_node_offline_rejoin.py [env]
"""
import os
import shlex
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
)
from e2e_multi_node_node_kill import attach_browser_session, die, ok, ssh
from e2e_script_helpers import resolve_linux_client_target, select_linux_client, new_api_session

urllib3.disable_warnings()

HTTP_TIMEOUT = 10
MYSQL_CONTAINER = os.environ.get("OMT_E2E_MYSQL_CONTAINER", "omts-mysql")


def db_scalar(env, sql):
    """Read-only scalar via the rig's MySQL container; the container carries
    its own MYSQL_PASSWORD env, so no credential ever leaves the host.
    Raises on command failure — a dead SSH/container must NOT masquerade as
    an empty result (the release check depends on distinguishing them)."""
    cmd = (
        f"printf '%s' {shlex.quote(sql)} | docker exec -i {shlex.quote(MYSQL_CONTAINER)} "
        'sh -c \'exec mysql -uomts -p"$MYSQL_PASSWORD" omts -N\''
    )
    rr = ssh(env, cmd, timeout=20)
    if rr.returncode != 0:
        raise RuntimeError(f"mysql probe failed rc={rr.returncode}: {(rr.stderr or '')[:200]}")
    out = (rr.stdout or "").strip()
    return out if out else None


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
    sess.get(f"{base}/auth/test?token={token}", allow_redirects=False, timeout=HTTP_TIMEOUT)

    nodes = sess.get(f"{base}/api/v1/admin/nodes", timeout=HTTP_TIMEOUT).json().get("nodes", [])
    live = [n for n in nodes if n.get("alive")]
    if len(live) < 2:
        die(f"expected >=2 live nodes for this lane, got: {nodes}")
    n1 = min(n["node_id"] for n in live)
    n2 = [n["node_id"] for n in live if n["node_id"] != n1][0]
    ok(f"topology: {len(live)} live nodes ({[n['node_id'] for n in live]})")

    clients = sess.get(f"{base}/api/v1/terminal/clients", timeout=HTTP_TIMEOUT).json()
    target_name, target_id = resolve_linux_client_target(os.environ, env)
    linux = select_linux_client(clients, target_name=target_name, target_id=target_id)
    if not linux:
        die(f"no linux device online: {clients}")
    device_id = linux["device_id"]

    payload = {
        "device_id": device_id, "client_key": linux.get("client_key") or "",
        "cmd": "bash", "args": "-i", "name": "mn-rejoin",
    }
    r = sess.post(f"{base}/api/v1/terminal/sessions", json=payload, timeout=HTTP_TIMEOUT)
    r.raise_for_status()
    sid = r.json()["id"]
    print(f"# session {sid[:8]}… on device {device_id}")

    def session_node():
        r = sess.get(f"{base}/api/v1/terminal/sessions/{sid}/node", timeout=HTTP_TIMEOUT)
        if r.status_code >= 500:
            die(f"node query 5xx: {r.status_code}")
        r.raise_for_status()
        return r.json()

    def migrate(target):
        r = sess.post(f"{base}/api/v1/admin/devices/{device_id}/migrate",
                      json={"target_node": target}, timeout=HTTP_TIMEOUT)
        if r.status_code == 421:
            owner = r.json().get("node_id")
            if owner is None:
                die(f"421 without owner node_id: {r.text}")
            r = sess.post(f"{base}/n{owner}/api/v1/admin/devices/{device_id}/migrate",
                          json={"target_node": target}, timeout=HTTP_TIMEOUT)
        return r

    # Force ownership onto n1 so step 4 removes "the node it owned through".
    migrate(n1).raise_for_status()
    deadline = time.monotonic() + 15
    while time.monotonic() < deadline:
        info = session_node()
        if info.get("node_id") == n1 and info.get("device_online"):
            break
        time.sleep(1)
    else:
        die(f"device did not re-own to node {n1}: {info}")
    ok(f"device owned by node {n1}")

    # The omtc device is a separate rig host from the omts deploy host.
    client_user = env.get("OMT_E2E_LINUX_USER") or env["OMT_ENV_SSH_USER"]
    client_host = env.get("OMT_E2E_LINUX_HOST") or env["OMT_ENV_SSH_HOST"]
    client_home = env.get("OMT_E2E_LINUX_HOME") or "~/.omt"

    def client_ssh(command, timeout=60):
        return subprocess.run(
            ["ssh", "-o", "StrictHostKeyChecking=no", f"{client_user}@{client_host}", command],
            capture_output=True, text=True, timeout=timeout,
        )

    marker = f"MNREJOIN-{int(time.time())}"
    container = f"omts-test-n{n1}"
    restored = False
    cron_suspended = False

    with sync_playwright() as pw:
        browser, ctx, page = new_authed_page(pw, base, env["OMT_ENV_URL_PREFIX"], admin_pw,
                                             test_token=token)
        passed = False
        try:
            page.goto(f"{base}/", wait_until="domcontentloaded", timeout=20000)
            page.wait_for_timeout(2500)
            # Audit #1 (2026-09-11): a browser spawns a starting session only
            # from LOCAL create intent — register this page's intent before
            # attaching (migration pattern from tests/e2e_browser_pty.py).
            page.evaluate(
                f"() => window.app._registerLocalCreate({sid!r}, "
                f"{{ cmd: 'bash', args: '-i', cwd: '', name: 'mn-rejoin', "
                f"deviceId: {device_id!r} }})")
            attach_browser_session(page, env, sid)
            page.wait_for_timeout(1500)
            paste_to_xterm(page, sid, f"echo {marker}-PRE\n")
            page.wait_for_timeout(1200)
            if f"{marker}-PRE" not in read_xterm_buffer(page, sid):
                die("pre-offline marker missing from buffer")
            ok("session attached; pre-offline marker in scrollback")

            # The autostart cron would re-pull the transport within seconds
            # and defeat the offline window — suspend the managed block
            # BEFORE stopping the transport, restore from the backup in
            # `finally`. The block spans the BEGIN/END markers; the active
            # entries themselves do NOT contain the marker string, so
            # filtering by it would leave the cron live. The backup path is
            # run-unique so concurrent lane runs cannot clobber each other.
            cron_bak = f"/tmp/omtc-cron-{os.getpid()}.bak"
            rb = client_ssh(f"crontab -l > {cron_bak}", timeout=15)
            if rb.returncode != 0 or "BEGIN omtc-autostart" not in client_ssh(
                f"cat {cron_bak}", timeout=15
            ).stdout:
                die(f"could not back up the autostart crontab: {(rb.stderr or '')[:200]}")
            rs = client_ssh(
                "crontab -l | sed '/# BEGIN omtc-autostart/,/# END omtc-autostart/d' | crontab -",
                timeout=15,
            )
            if rs.returncode != 0:
                die(f"could not suspend the autostart cron: {(rs.stderr or '')[:200]}")
            cron_suspended = True

            holder_pid_before = client_ssh(
                f"cd {client_home} && cat pty-holder.pid", timeout=15
            ).stdout.strip()

            rr = client_ssh(
                f"cd {client_home} && test -f terminal.pid "
                "&& kill $(cat terminal.pid) && echo signalled",
                timeout=20,
            )
            if "signalled" not in (rr.stdout or ""):
                die(f"could not SIGTERM the transport only: {(rr.stderr or '')[:200]}")
            # The pty-holder must survive — it owns the PTYs the takeover
            # will re-attach. The stop subcommand would have killed it too.
            deadline = time.monotonic() + 10
            holder_alive = False
            while time.monotonic() < deadline:
                hr = client_ssh(
                    f"cd {client_home} && test -f pty-holder.pid "
                    "&& kill -0 $(cat pty-holder.pid) 2>/dev/null && echo alive",
                    timeout=15,
                )
                if "alive" in (hr.stdout or ""):
                    holder_alive = True
                    break
                time.sleep(1)
            holder_pid_after = client_ssh(
                f"cd {client_home} && cat pty-holder.pid", timeout=15
            ).stdout.strip()
            if not holder_alive or holder_pid_after != holder_pid_before:
                die(f"pty-holder did not survive as the SAME process "
                    f"({holder_pid_before} -> {holder_pid_after})")
            ok("transport stopped (SIGTERM); pty-holder survived (same pid)")

            # §9: the browser must HOLD OFFLINE. omts broadcasts
            # client_disconnected when the transport leg drops; omta arms the
            # node re-query and, after the reconnect grace, shows the
            # device-offline overlay. The E2E channel state itself stays
            # stale-true (the browser↔omts WS is still open), so the overlay
            # — not e2eReady — is the observable.
            deadline = time.monotonic() + 40
            overlay_seen = False
            while time.monotonic() < deadline:
                try:
                    overlay_seen = page.evaluate(
                        """() => {
                            // Only the DEVICE-offline mode counts; loading /
                            // reconnect-prompt / ended overlays are other paths.
                            const o = document.getElementById('disconnectedOverlay');
                            return !!(o && o.style.display === 'flex'
                                      && o.dataset.mode === 'disconnected');
                        }"""
                    )
                except Exception:
                    overlay_seen = False
                if overlay_seen:
                    break
                time.sleep(1)
            if not overlay_seen:
                die("device-offline overlay never appeared after the transport died")
            ok("browser holds offline (device-offline overlay visible)")

            # Release is server-side: poll MySQL until the row is GONE.
            deadline = time.monotonic() + 20
            while time.monotonic() < deadline:
                if db_scalar(env,
                             f"SELECT conn_epoch FROM device_connections "
                             f"WHERE device_id='{device_id}';") is None:
                    break
                time.sleep(1)
            else:
                die("ownership row still present 20s after the transport died — "
                    "release did not happen on disconnect")
            ok("ownership row released on disconnect")

            # --- kill the node it owned through, rejoin lands on n2 ---
            rr = ssh(env, f"docker inspect {container} >/dev/null 2>&1 && echo found")
            if "found" not in (rr.stdout or ""):
                die(f"cannot find node-{n1} container ({container}) on the deploy host")
            ssh(env, f"docker kill {container}")
            ok(f"killed node {n1} container ({container})")

            rr = client_ssh(
                f"cd {client_home} && DANGER_ACCEPT_INVALID_CERTS=1 "
                f"nohup ./omtc takeover >/tmp/omtc-e2e-rejoin.log 2>&1 </dev/null & echo started",
                timeout=15,
            )
            if rr.returncode != 0:
                die(f"omtc takeover launch failed: {(rr.stderr or '')[:200]}")

            online_at = None
            epoch_after = None
            deadline = time.monotonic() + 45
            info = {}
            while time.monotonic() < deadline:
                try:
                    info = session_node()
                except Exception:
                    time.sleep(1)
                    continue
                if info.get("node_id") == n2 and info.get("device_online"):
                    online_at = time.monotonic()
                    epoch_after = db_scalar(
                        env,
                        f"SELECT conn_epoch FROM device_connections "
                        f"WHERE device_id='{device_id}';",
                    )
                    break
                time.sleep(1)
            if not online_at:
                die(f"device did not rejoin on n{n2}: {info}")
            if epoch_after != "1":
                die(f"expected a FRESH row (conn_epoch=1) after clean release, got {epoch_after}")
            ok(f"device rejoined on n{n2} with a fresh claim (epoch=1)")

            # Browser follow budget starts at the n2-online moment (§9: ≤
            # re-query window + moved + e2e re-auth — same 40s as node_kill).
            deadline = online_at + 40
            resumed = False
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
                    if f"{marker}-PRE" in buf and f"{marker}-POST" in buf:
                        resumed = True
                        break
                time.sleep(1)
            if not resumed:
                die("PTY I/O did not resume within the follow budget (marker lost)")
            ok("browser followed to n2 within budget; scrollback + fresh I/O intact")

            passed = True
        finally:
            # Restore runs on EVERY path and every step runs independently —
            # one failure must not skip the others or be papered over by a
            # later success. Session cleanup first (needs the browser/API).
            try:
                sess.delete(f"{base}/api/v1/terminal/sessions/{sid}", timeout=HTTP_TIMEOUT)
            except Exception:
                pass
            restore_errors = []
            if cron_suspended:
                try:
                    cr = client_ssh(f"crontab {cron_bak}", timeout=15)
                    if cr.returncode != 0:
                        restore_errors.append(
                            f"autostart cron restore failed rc={cr.returncode} — "
                            f"reinstall manually from {cron_bak}")
                except Exception as exc:
                    restore_errors.append(f"autostart cron restore raised: {exc}")
            try:
                rr = ssh(env, f"docker start {container}", timeout=60)
            except Exception as exc:
                rr = None
                restore_errors.append(f"docker start raised: {exc}")
            if rr is not None and rr.returncode == 0:
                deadline = time.monotonic() + 60
                while time.monotonic() < deadline:
                    nodes = sess.get(f"{base}/api/v1/admin/nodes",
                                     timeout=HTTP_TIMEOUT).json().get("nodes", [])
                    fresh = [n for n in nodes if n["node_id"] == n1]
                    if fresh and fresh[0].get("alive") and fresh[0].get("state") != "draining":
                        restored = True
                        break
                    time.sleep(2)
                if not restored:
                    restore_errors.append(f"node {n1} did not re-register within 60s — "
                                          f"check docker start {container} manually")
            else:
                restore_errors.append(f"docker start {container} failed: "
                                      f"{(getattr(rr, 'stderr', '') or '')[:200]}")
            ctx.close()
            browser.close()
            if rr.returncode == 0:
                deadline = time.monotonic() + 60
                while time.monotonic() < deadline:
                    nodes = sess.get(f"{base}/api/v1/admin/nodes",
                                     timeout=HTTP_TIMEOUT).json().get("nodes", [])
                    fresh = [n for n in nodes if n["node_id"] == n1]
                    if fresh and fresh[0].get("alive") and fresh[0].get("state") != "draining":
                        restored = True
                        break
                    time.sleep(2)
            ctx.close()
            browser.close()

    if restore_errors:
        for err in restore_errors:
            print(f"  ! {err}")
        sys.exit(1)
    ok(f"node {n1} rejoined the registry")
    if not passed:
        sys.exit(1)
    print("REJOIN=PASS")


if __name__ == "__main__":
    main()
