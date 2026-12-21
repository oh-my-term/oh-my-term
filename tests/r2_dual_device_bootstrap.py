#!/usr/bin/env python3
"""One-shot pin bootstrap for the R2 dual-device lane.

Drives the REAL bootstrap TOFU ceremony for both devices (retrying the whole
per-device cycle on ceremony timeouts — the first-reply path has been
observed to stall on some runs), then saves the browser storage state
(identity + cookies + known_hosts pins) for tests/
e2e_create_target_binding_dual_device.py to consume.

Usage:
  eval "$(scripts/load-env.sh test/lab2)"
  python3 tests/r2_dual_device_bootstrap.py test/lab2 [out.json]
"""

import json
import os
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

from e2e_browser_pty import die, load_env, new_authed_page, ok
from e2e_create_target_binding_dual_device import (
    accept_ceremony,
    authorize_browser_key,
    create_session,
    read_device_commit,
)
from e2e_script_helpers import resolve_linux_client_target, select_linux_client, new_api_session

from playwright.sync_api import TimeoutError as PwTimeout
import requests
import urllib3
urllib3.disable_warnings(urllib3.exceptions.InsecureRequestWarning)

MAX_PIN_ATTEMPTS = 4


def pin_one(page, base, requests_sess, env, device, label, sessions):
    """Real bootstrap ceremony for `device`, with full-cycle retries.

    Every session created here is appended to `sessions` IMMEDIATELY (the
    caller's finally deletes them) — a mid-cycle death must not leak rows.
    If a previous attempt already accepted the ceremony (pin written), the
    next attempt's handshake MATCHES and no first-trust modal will ever
    appear — so the wait branches on the pin, not on attempt count."""
    commit = read_device_commit(env, device["_owner"])
    did = device["device_id"]
    for attempt in range(1, MAX_PIN_ATTEMPTS + 1):
        sid = create_session(base, requests_sess, device, f"r2boot-{label}-{attempt}")
        sessions.append(sid)
        if not resolve_and_register(page, sid, device, label, attempt):
            continue
        already_pinned = page.evaluate(
            """(did) => !!(JSON.parse(
                localStorage.getItem('omt_known_hosts') || '{}')[did]
                && JSON.parse(localStorage.getItem('omt_known_hosts'))[did]
                    .pubkey_raw_b64)""", did)
        if not already_pinned:
            try:
                page.wait_for_selector(
                    '[data-dialog="tofu-ceremony"]', state="visible",
                    timeout=45000)
            except PwTimeout:
                print(f"    (pin {label} attempt {attempt}: ceremony timeout — retrying)")
                cleanup(page, requests_sess, base, sid)
                continue
            accept_ceremony(page, commit)
        else:
            print(f"    (pin {label} attempt {attempt}: already pinned — "
                  f"expecting a match handshake, no ceremony)")
        deadline = time.monotonic() + 25
        while time.monotonic() < deadline:
            if page.evaluate(
                    f"() => window.app?.terminals?.[{sid!r}]?.e2eReady === true"):
                st = None
                deadline = time.monotonic() + 15
                while time.monotonic() < deadline:
                    st = requests_sess.get(
                        f"{base}/api/v1/terminal/sessions/{sid}").json().get("status")
                    if st == "running":
                        break
                    time.sleep(0.5)
                if st != "running":
                    die(f"pin {label}: e2eReady but status never reached running (last {st!r})")
                ok(f"device {label} pinned (attempt {attempt}), legit spawn running")
                return sid
            time.sleep(0.4)
        print(f"    (pin {label} attempt {attempt}: no e2eReady — retrying)")
        cleanup(page, requests_sess, base, sid)
    die(f"device {label}: ceremony never completed in {MAX_PIN_ATTEMPTS} attempts")


def resolve_and_register(page, sid, device, label, attempt):
    from e2e_browser_pty import refresh_session_until_visible
    if not refresh_session_until_visible(page, sid, 10):
        print(f"    (pin {label} attempt {attempt}: session not visible — retrying)")
        return False
    did = device["device_id"]
    page.evaluate(
        f"() => window.app._registerLocalCreate({sid!r}, "
        f"{{ cmd: 'bash', args: '-i', cwd: '', name: 'r2boot-{label}-{attempt}', "
        f"deviceId: {did!r} }})")
    page.evaluate(f"() => window.app.connectTerminal({sid!r})")
    return True


def cleanup(page, requests_sess, base, sid):
    try:
        page.evaluate(
            f"() => {{ try {{ window.app.disconnectTerminal({sid!r}); }} catch (e) {{}} }}")
    except Exception:
        pass
    try:
        requests_sess.delete(f"{base}/api/v1/terminal/sessions/{sid}")
    except Exception:
        pass


def main():
    env_name = os.environ.get("OMT_ENV_NAME",
                              sys.argv[1] if len(sys.argv) > 1 else "test/lab2")
    out_path = sys.argv[2] if len(sys.argv) > 2 else os.path.join(
        os.path.expanduser("~/tmp/r2-lane"), "r2-profile.json")
    admin_pw = (os.environ.get("OMT_ADMIN_PASSWORD")
                or os.environ.get("OMT_E2E_ADMIN_PASS"))
    if not admin_pw:
        die("OMT_ADMIN_PASSWORD / OMT_E2E_ADMIN_PASS required")

    env = load_env(env_name)
    host = env.get("OMT_E2E_LINUX_HOST") or env["OMT_ENV_SSH_HOST"]
    suffix = host.split(".", 1)[-1] if "." in host else ""
    if suffix and suffix not in os.environ["NO_PROXY"]:
        for var in ("NO_PROXY", "no_proxy"):
            os.environ[var] = os.environ[var] + "," + suffix
    base = env["OMT_ENV_PUBLIC_URL"]
    prefix = env["OMT_ENV_URL_PREFIX"]
    test_token = env.get("E2E_TEST_TOKEN") or env.get("SC_TEST_TOKEN")

    requests_sess = new_api_session(base)
    requests_sess.verify = False
    requests_sess.get(f"{base}/auth/test?token={test_token}",
                      allow_redirects=False)
    clients = requests_sess.get(f"{base}/api/v1/terminal/clients").json()
    target_name, _ = resolve_linux_client_target(os.environ, env)
    primary = select_linux_client(clients, target_name=target_name)
    linux = [c for c in clients if c.get("client_os") == "linux"
             and c["device_id"] != (primary or {}).get("device_id")]
    if not primary or not linux:
        die(f"need two linux devices: {clients}")
    dev_a = dict(primary, _owner=env.get("OMT_E2E_LINUX_USER")
                 or env["OMT_ENV_SSH_USER"])
    dev_b = dict(linux[0], _owner=os.environ.get("OMT_E2E_DEV_B_USER", "omt"))

    sessions = []
    try:
        from playwright.sync_api import sync_playwright
        with sync_playwright() as pw:
            browser, ctx, page = new_authed_page(
                pw, base, prefix, admin_pw, test_token=test_token)
            page.evaluate(
                "() => localStorage.setItem('omt_onboarding_confirmed', '1')")
            pk = page.evaluate("""async () => {
                if (!window.app?.cryptoReady || !window.app?._identity) {
                    await window.app._createIdentity('omt-e2e-r2-dual');
                }
                return await window.app._getIdentityPublicKeySSH();
            }""")
            if not pk:
                die("no browser identity pubkey")
            authorize_browser_key(env, dev_a["_owner"], pk)
            authorize_browser_key(env, dev_b["_owner"], pk)
            time.sleep(1.5)
            ok("browser pubkey authorized on both devices")

            pin_one(page, base, requests_sess, env, dev_a, "A", sessions)
            pin_one(page, base, requests_sess, env, dev_b, "B", sessions)

            pins = page.evaluate(
                """() => {
                    const hosts = JSON.parse(
                        localStorage.getItem('omt_known_hosts') || '{}');
                    return Object.fromEntries(Object.entries(hosts).map(
                        ([k, v]) => [k, v.verification]));
                }""")
            ok(f"known_hosts: {pins}")

            state = ctx.storage_state()
            os.makedirs(os.path.dirname(out_path), exist_ok=True)
            with open(out_path, "w") as f:
                json.dump(state, f)
            ok(f"storage state written: {out_path}")
    finally:
        # die() is sys.exit — without this finally, any failure after the
        # first POST leaks its session row onto the rig.
        for sid in sessions:
            try:
                r = requests_sess.delete(
                    f"{base}/api/v1/terminal/sessions/{sid}")
                if r.status_code not in (200, 404):
                    print(f"    (cleanup: delete {sid[:8]}… -> {r.status_code})")
            except Exception as exc:
                print(f"    (cleanup: delete {sid[:8]}… failed: {exc})")


if __name__ == "__main__":
    main()
