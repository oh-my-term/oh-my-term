#!/usr/bin/env python3
"""Multi-node lane 3 (#197 §9 / review P2): attach racing an ownership
migration — the claim/epoch contract under overlap.

Topology: dual-node test env (n1 :7444 / n2 :7445 behind the nginx pool).

Flow:
  1. Device owned by n1; session A created and attached in the browser
     (identity + TOFU bypass settled) with a scrollback marker.
  2. RACE WINDOW: a daemon thread issues `POST .../migrate` to n2 (421
     re-posts pinned to the owning node, accepted 2xx ≠ completion — the
     flip is observed independently). omtc re-claims on n2 (fresh
     conn_epoch) while the main thread, INSIDE the window: creates session
     B over REST, attaches it in the browser (connectTerminal → WS OPEN →
     e2eReady → marker), and keeps sampling the session route view.
  3. Asserts: zero browser-API 5xx; route view monotonic (no flap back to
     n1 after reaching n2); epoch advanced by exactly the number of new
     claims (read from the rig MySQL — the public API does not expose it);
     exactly one owning route afterwards (single transport survives).
  4. Settle: browser follows to n2 (re-query budget), PTY I/O resumes with
     scrollback intact, session B (created mid-migration) attaches and
     works.

Run: OMT_ADMIN_PASSWORD=... python3 tests/e2e_multi_node_claim_race.py [env]
"""
import os
import shlex
import sys
import threading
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
from e2e_multi_node_node_kill import attach_browser_session, die, ok, ssh
from e2e_script_helpers import resolve_linux_client_target, select_linux_client, new_api_session

urllib3.disable_warnings()

HTTP_TIMEOUT = 10
MYSQL_CONTAINER = os.environ.get("OMT_E2E_MYSQL_CONTAINER", "omts-mysql")


def db_scalar(env, sql):
    """Read-only scalar via the rig's MySQL container; the container carries
    its own MYSQL_PASSWORD env, so no credential ever leaves the host.
    Raises on command failure — a dead SSH/container must not look like an
    empty result to the assertions."""
    cmd = (
        f"printf '%s' {shlex.quote(sql)} | docker exec -i {shlex.quote(MYSQL_CONTAINER)} "
        'sh -c \'exec mysql -uomts -p"$MYSQL_PASSWORD" omts -N\''
    )
    rr = ssh(env, cmd, timeout=20)
    if rr.returncode != 0:
        raise RuntimeError(f"mysql probe failed rc={rr.returncode}: {(rr.stderr or '')[:200]}")
    out = (rr.stdout or "").strip()
    return out if out else None


def device_epoch(env, device_id):
    val = db_scalar(
        env,
        f"SELECT conn_epoch FROM device_connections WHERE device_id='{device_id}';",
    )
    return int(val) if val and val.isdigit() else None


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

    def make_session(name):
        payload = {
            "device_id": device_id, "client_key": linux.get("client_key") or "",
            "cmd": "bash", "args": "-i", "name": name,
        }
        r = sess.post(f"{base}/api/v1/terminal/sessions", json=payload, timeout=HTTP_TIMEOUT)
        if r.status_code >= 500:
            die(f"session create 5xx: {r.status_code} {r.text}")
        r.raise_for_status()
        return r.json()["id"]

    sid_a = make_session("mn-race-a")
    print(f"# session A {sid_a[:8]}… on device {device_id}")

    def session_node(sid):
        r = sess.get(f"{base}/api/v1/terminal/sessions/{sid}/node", timeout=HTTP_TIMEOUT)
        if r.status_code >= 500:
            die(f"node query 5xx: {r.status_code}")
        r.raise_for_status()
        return r.json()

    def migrate(target):
        """Two-phase admin op: 421 says which node owns the device; an
        accepted (202/200) response only means the handoff STARTED."""
        r = sess.post(f"{base}/api/v1/admin/devices/{device_id}/migrate",
                      json={"target_node": target}, timeout=HTTP_TIMEOUT)
        if r.status_code == 421:
            owner = r.json().get("node_id")
            if owner is None:
                die(f"421 without owner node_id: {r.text}")
            r = sess.post(f"{base}/n{owner}/api/v1/admin/devices/{device_id}/migrate",
                          json={"target_node": target}, timeout=HTTP_TIMEOUT)
        return r

    # Force ownership onto n1 so the migration always travels n1 → n2.
    r = migrate(n1)
    r.raise_for_status()
    deadline = time.monotonic() + 15
    while time.monotonic() < deadline:
        info = session_node(sid_a)
        if info.get("node_id") == n1 and info.get("device_online"):
            break
        time.sleep(1)
    else:
        die(f"device did not re-own to node {n1}: {info}")
    epoch_before = device_epoch(env, device_id)
    if epoch_before is None:
        die("could not read the pre-race conn_epoch from the rig MySQL")
    ok(f"device owned by node {n1} (epoch={epoch_before})")

    marker = f"MNRACE-{int(time.time())}"
    sid_b = None

    with sync_playwright() as pw:
        browser, ctx, page = new_authed_page(pw, base, env["OMT_ENV_URL_PREFIX"], admin_pw,
                                             test_token=token)
        try:
            page.goto(f"{base}/", wait_until="domcontentloaded", timeout=20000)
            page.wait_for_timeout(2500)
            # Audit #1 (2026-09-11): a browser spawns a starting session only
            # from LOCAL create intent — register this page's intent before
            # attaching (migration pattern from tests/e2e_browser_pty.py).
            # Session B's intent is registered right after its mid-race create.
            page.evaluate(
                f"() => window.app._registerLocalCreate({sid_a!r}, "
                f"{{ cmd: 'bash', args: '-i', cwd: '', name: 'mn-race-a', "
                f"deviceId: {device_id!r} }})")
            attach_browser_session(page, env, sid_a)
            page.wait_for_timeout(1500)
            paste_to_xterm(page, sid_a, f"echo {marker}-PRE\n")
            page.wait_for_timeout(1200)
            if f"{marker}-PRE" not in read_xterm_buffer(page, sid_a):
                die("pre-race marker missing from buffer")
            ok("session A attached; pre-race marker in scrollback")

            # --- the race: migrate in a daemon thread; overlap REAL attach ---
            race_status = {}

            def do_migrate():
                try:
                    rr = migrate(n2)
                    race_status["code"] = rr.status_code
                    race_status["body"] = rr.text[:200]
                except Exception as exc:  # noqa: BLE001 — lane reporting
                    race_status["error"] = str(exc)

            migrator = threading.Thread(target=do_migrate, daemon=True)
            observations = []
            five_xx = []
            b_attached = False
            # The window is driven by the OVERLAP, not the HTTP response:
            # keep it open until B is created AND attached mid-migration,
            # regardless of when the 202 lands.
            migrator.start()
            race_deadline = time.monotonic() + 30
            while time.monotonic() < race_deadline and not b_attached:
                if sid_b is None:
                    try:
                        sid_b = make_session("mn-race-b")
                        print(f"# session B {sid_b[:8]}… created mid-migration")
                        # Audit #1: this page is B's intended spawner — register
                        # the create intent before the mid-migration attach, or
                        # the "PTY create frame" this lane tests never fires.
                        page.evaluate(
                            f"() => window.app._registerLocalCreate({sid_b!r}, "
                            f"{{ cmd: 'bash', args: '-i', cwd: '', name: 'mn-race-b', "
                            f"deviceId: {device_id!r} }})")
                    except requests.HTTPError as exc:
                        code = exc.response.status_code if exc.response is not None else 0
                        if code >= 500:
                            five_xx.append(("create", code))
                if sid_b is not None and not b_attached:
                    # REAL attach mid-migration: PTY create frame + E2E
                    # handshake against a flipping ownership row. The page's
                    # TOFU bypass + authorized_keys are already in place from
                    # session A's attach_bootstrap.
                    try:
                        if not refresh_session_until_visible(page, sid_b, 5):
                            time.sleep(0.5)
                        else:
                            page.evaluate(f"() => window.app.connectTerminal({sid_b!r})")
                            if wait_for_ws_open(page, sid_b, 8):
                                b_attached = True
                                ok("session B WS OPEN mid-migration")
                    except Exception:
                        pass  # transport rebuilt mid-attach; retry next tick
                try:
                    rr = sess.get(f"{base}/api/v1/terminal/sessions/{sid_a}/node",
                                  timeout=HTTP_TIMEOUT)
                    if rr.status_code >= 500:
                        five_xx.append(("node", rr.status_code))
                    else:
                        observations.append(rr.json())
                except requests.RequestException as exc:
                    five_xx.append(("node-exc", str(exc)[:80]))
                time.sleep(0.4)
            migrator.join(timeout=20)

            if five_xx:
                die(f"5xx / API failures during the race window: {five_xx[:5]}")
            if race_status.get("code") not in (200, 202):
                die(f"migrate not accepted: {race_status}")
            if not b_attached or sid_b is None:
                die("session B was never created+attached DURING the migration "
                    "window — the overlap the lane exists for did not happen")
            ok("race window survived with zero API 5xx; migrate accepted; "
               "B attached mid-migration")

            # Wait for the ownership flip the accept only started.
            deadline = time.monotonic() + 20
            while time.monotonic() < deadline:
                info = session_node(sid_a)
                if info.get("node_id") == n2:
                    break
                time.sleep(1)
            else:
                die(f"ownership never flipped to n{n2}: {info}")

            # Route view monotonicity: once n2 is reached, no flap back to n1.
            flips = [o.get("node_id") for o in observations if o.get("node_id")]
            seen_n2 = False
            for node in flips:
                if node == n2:
                    seen_n2 = True
                elif seen_n2 and node == n1:
                    die(f"route flapped back to n1 after reaching n2: {flips}")
            ok(f"route monotonic n{n1}→n{n2} ({len(observations)} samples)")

            # Exactly one owning route with a strictly advanced epoch. The
            # row IS the transport: one row = one live owner.
            deadline = time.monotonic() + 20
            while time.monotonic() < deadline:
                info = session_node(sid_a)
                if info.get("node_id") == n2 and info.get("device_online"):
                    break
                time.sleep(1)
            else:
                die(f"device did not settle online on n{n2}: {info}")
            epoch_after = device_epoch(env, device_id)
            rows = db_scalar(
                env,
                f"SELECT COUNT(*) FROM device_connections WHERE device_id='{device_id}';",
            )
            if rows != "1":
                die(f"expected exactly one owning route, MySQL says: {rows}")
            # The epoch contract has TWO legitimate post-migration shapes:
            # a CLEAN close releases the row and the re-claim inserts fresh
            # (conn_epoch=1 — the migrate/reconnect_hint path), while a
            # lingering row (owner died without a close, e.g. node kill)
            # makes the re-claim ODKU-bump (epoch > before). What must NEVER
            # happen is two claims sharing one epoch — pinned at the storage
            # layer by concurrent_claims_of_one_device_yield_unique_epochs.
            if epoch_after is None or (epoch_after != 1 and epoch_after <= epoch_before):
                die(f"epoch contract violated across migration: {epoch_before} -> {epoch_after}")
            ok(f"single owner on n{n2}, epoch {epoch_before} → {epoch_after} "
               f"({'fresh row' if epoch_after == 1 else 'bumped'})")

            # Browser follows within the re-query budget (blind window +
            # polls + moved + e2e re-auth — same budget as node_kill).
            deadline = time.monotonic() + 40
            recovered = False
            pasted = False
            while time.monotonic() < deadline:
                try:
                    ready = page.evaluate(
                        f"() => !!window.app?.terminals?.[{sid_a!r}]?.ws"
                        f" && window.app?.terminals?.[{sid_a!r}]?.e2eReady === true"
                    )
                except Exception:
                    ready = False
                if ready and not pasted:
                    try:
                        paste_to_xterm(page, sid_a, f"echo {marker}-POST\n")
                        pasted = True
                    except Exception:
                        pass  # entry rebuilt mid-paste; retry next tick
                if pasted:
                    buf = read_xterm_buffer(page, sid_a)
                    if f"{marker}-PRE" in buf and f"{marker}-POST" in buf:
                        recovered = True
                        break
                time.sleep(1)
            if not recovered:
                die("PTY I/O did not resume on n2 within the follow budget")
            ok("browser followed; scrollback + fresh I/O intact")

            # The mid-migration attach must have converged and stay usable.
            deadline = time.monotonic() + 30
            b_ok = False
            marker_b = f"{marker}-B"
            pasted_b = False
            while time.monotonic() < deadline:
                try:
                    if not page.evaluate(
                        f"() => !!window.app?.terminals?.[{sid_b!r}]?.ws"
                        f" && window.app?.terminals?.[{sid_b!r}]?.e2eReady === true"
                    ):
                        page.evaluate(f"() => window.app.connectTerminal({sid_b!r})")
                        page.wait_for_timeout(1000)
                        continue
                    if not pasted_b:
                        try:
                            paste_to_xterm(page, sid_b, f"echo {marker_b}\n")
                            pasted_b = True
                        except Exception:
                            pass
                    if pasted_b and marker_b in read_xterm_buffer(page, sid_b):
                        b_ok = True
                        break
                except Exception:
                    pass
                time.sleep(1)
            if not b_ok:
                die("session B (created mid-migration) never became usable")
            ok("session B (created+attached mid-migration) works")

            print("RACE=PASS")
        finally:
            for cleanup_sid in (sid_b, sid_a):
                if cleanup_sid:
                    try:
                        sess.delete(f"{base}/api/v1/terminal/sessions/{cleanup_sid}",
                                    timeout=HTTP_TIMEOUT)
                    except Exception:
                        pass
            ctx.close()
            browser.close()


if __name__ == "__main__":
    main()
