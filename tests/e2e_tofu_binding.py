#!/usr/bin/env python3
"""#210 S1 env lane — real bootstrap TOFU ceremony, key-binding assertions.

e2e_browser_pty / e2e_agent bypass the ceremony (monkey-patched
_knownHostsCheck) because their subject is the PTY/agent path. This lane is
the opposite: the ceremony IS the subject, so nothing is patched.

  S1-1  fresh browser pairs a live device through the REAL bootstrap modal:
        the 16-hex commit is read over SSH from the device console
        (~/.omt/bootstrap-commit, generated on demand via
        `omtc init --bootstrap-only`) and typed into #tofuCodeInput
  S1-2  verify object == pinned object == handshake object (the #210 S1
        root requirement): known_hosts[device].pubkey_raw_b64 equals
        b64(_e2e[sid].pubkeyRaw), and the stored fingerprint equals the
        SHA-256 SSH fingerprint recomputed from that same raw key
  S1-3  the persisted verification tag is 'bootstrap' and the ceremony
        registry is empty afterwards
  S1-4  match path survives: a SECOND session on the same device connects
        with no modal, and the pin is untouched

Usage:
  OMT_ADMIN_PASSWORD=<pw> python3 tests/e2e_tofu_binding.py [env-name]

Prereq: live deploy with at least one registered linux device (see
tests/e2e_session_lifecycle.py).

DOM contract shared by every TOFU ceremony variant (omta js/e2e.js
_showTofuModal): container `[data-dialog="tofu-ceremony"]` with class
`omt-modal-overlay` — NOT `.modal-overlay`, so class-based overlay probes
and generic dialog guards silently miss it; always probe by data-dialog.
`#tofuContinueBtn` starts disabled and unlocks per path: bootstrap commit
→ 16-hex in `#tofuCodeInput` (this lane); skip → check `#tofuSkipAck`.
The password-auth path pops the same modal only AFTER the browser key auth
is rejected (Connect once never writes authorized_keys) — the reviewer-demo
lane scripts/dev/verify_reviewer_demo.py drives that variant end to end.
"""

import os
import re
import subprocess
import sys
import time

os.environ.setdefault("NO_PROXY", "localhost,127.0.0.1,.example.com")
os.environ.setdefault("no_proxy", os.environ["NO_PROXY"])

from e2e_script_helpers import (
    new_api_session,
    build_authorize_pubkey_command,
    resolve_linux_client_target,
    select_linux_client,
)

try:
    from playwright.sync_api import sync_playwright, TimeoutError as PwTimeout
except ImportError:
    print("SKIP: playwright not installed (pip install playwright && playwright install chromium)")
    sys.exit(0)

import requests
import urllib3
urllib3.disable_warnings(urllib3.exceptions.InsecureRequestWarning)

from e2e_browser_pty import (
    die,
    load_env,
    new_authed_page,
    ok,
    refresh_session_until_visible,
)


def allow_direct_internal_traffic(env):
    """The dev box routes egress through a proxy; internal hosts must go
    direct for both requests and the playwright-launched chromium. The
    domain comes from the loaded env — never hardcoded into the repo."""
    host = env.get("OMT_E2E_LINUX_HOST") or env.get("OMT_ENV_SSH_HOST") or ""
    suffix = host.split(".", 1)[-1] if "." in host else ""
    if not suffix:
        return
    for var in ("NO_PROXY", "no_proxy"):
        cur = os.environ.get(var, "")
        if suffix not in cur.split(","):
            os.environ[var] = (cur + "," if cur else "") + suffix


def ssh_client_run(env, cmd):
    """Run a command on the linux CLIENT box (deployment ssh user/host)."""
    user = env.get("OMT_E2E_LINUX_USER") or env["OMT_ENV_SSH_USER"]
    host = env.get("OMT_E2E_LINUX_HOST") or env["OMT_ENV_SSH_HOST"]
    return subprocess.check_output(
        ["ssh", f"{user}@{host}", cmd], text=True, timeout=60).strip()


def read_device_commit(env):
    """The device console's bootstrap commit — generated on demand."""
    existing = ssh_client_run(env, "cat $HOME/.omt/bootstrap-commit 2>/dev/null || true")
    if re.fullmatch(r"[0-9a-f]{16}", existing or ""):
        return existing
    print("    (bootstrap-commit missing/old — running omtc init --bootstrap-only)")
    ssh_client_run(env, "$HOME/.omt/omtc init --bootstrap-only")
    commit = ssh_client_run(env, "cat $HOME/.omt/bootstrap-commit 2>/dev/null || true")
    if not re.fullmatch(r"[0-9a-f]{16}", commit or ""):
        die(f"device bootstrap-commit unusable: {commit!r} "
            "(is the device omtc new enough to carry the proof field?)")
    return commit


def create_session(base, test_token, linux, name):
    sess = new_api_session(base)
    sess.verify = False
    sess.get(f"{base}/auth/test?token={test_token}", allow_redirects=False)
    payload = {
        "device_id": linux["device_id"], "client_key": linux["client_key"],
        "cmd": "bash", "args": "-i", "name": name,
        "cols": 120, "rows": 40,
    }
    r = sess.post(f"{base}/api/v1/terminal/sessions", json=payload)
    r.raise_for_status()
    return sess, r.json()["id"]


def main():
    env_name = os.environ.get("OMT_ENV_NAME", sys.argv[1] if len(sys.argv) > 1 else "test2")
    admin_pw = os.environ.get("OMT_ADMIN_PASSWORD") or (
        sys.argv[2] if len(sys.argv) > 2 else None)
    if not admin_pw:
        die("OMT_ADMIN_PASSWORD required")

    env = load_env(env_name)
    allow_direct_internal_traffic(env)
    base = env["OMT_ENV_PUBLIC_URL"]
    prefix = env["OMT_ENV_URL_PREFIX"]
    test_token = env.get("E2E_TEST_TOKEN") or env.get("SC_TEST_TOKEN")
    print(f"# TOFU binding e2e against {base}")

    sess = new_api_session(base)
    sess.verify = False
    sess.get(f"{base}/auth/test?token={test_token}", allow_redirects=False)
    clients = sess.get(f"{base}/api/v1/terminal/clients").json()
    target_name, target_id = resolve_linux_client_target(os.environ, env)
    linux = select_linux_client(clients, target_name=target_name, target_id=target_id)
    if not linux:
        die(f"no linux device online: {clients}")
    device_id = linux["device_id"]
    ok(f"linux client: {linux.get('device_name') or device_id}")

    commit = read_device_commit(env)
    ok(f"device bootstrap commit: {commit}")

    _, session_id = create_session(base, test_token, linux, "tofu-binding-1")

    try:
        with sync_playwright() as pw:
            browser, ctx, page = new_authed_page(pw, base, prefix, admin_pw,
                                                 test_token=test_token)

            # Enrollment gate: publish the browser identity pubkey into the
            # device's authorized_keys (NO TOFU bypass anywhere in this lane).
            browser_pubkey = page.evaluate("""async () => {
                if (!window.app?.cryptoReady || !window.app?._identity) {
                    await window.app._createIdentity('omt-e2e-tofu-binding');
                }
                return await window.app._getIdentityPublicKeySSH();
            }""")
            if not browser_pubkey:
                die("could not extract browser identity pubkey")
            subprocess.run(
                ["ssh",
                 f"{env.get('OMT_E2E_LINUX_USER') or env['OMT_ENV_SSH_USER']}"
                 f"@{env.get('OMT_E2E_LINUX_HOST') or env['OMT_ENV_SSH_HOST']}",
                 build_authorize_pubkey_command(browser_pubkey, "omt-e2e-tofu-binding")],
                check=True)
            time.sleep(1.5)
            ok("browser pubkey added to device authorized_keys")

            # S1-1: connect → REAL bootstrap modal → type the device commit.
            if not refresh_session_until_visible(page, session_id, 10):
                die("session did not appear in app.sessions after REST create")
            # Audit #1 (2026-09-11): a browser spawns a starting session only
            # from LOCAL create intent — register this page's intent before
            # connecting (migration pattern from tests/e2e_browser_pty.py).
            # Session 2 (match path) gets its own registration below.
            page.evaluate(
                f"() => window.app._registerLocalCreate({session_id!r}, "
                f"{{ cmd: 'bash', args: '-i', cwd: '', name: 'tofu-binding-1', "
                f"deviceId: {device_id!r} }})")
            page.evaluate(f"() => window.app.connectTerminal({session_id!r})")

            try:
                page.wait_for_selector(
                    '[data-dialog="tofu-ceremony"]', state="visible", timeout=20000)
            except PwTimeout:
                state = page.evaluate(
                    f"() => window.app?.terminals?.[{session_id!r}]?.e2eStatus || 'unknown'")
                die(f"bootstrap TOFU modal did not open (e2eStatus={state})")
            ok("bootstrap TOFU modal open (real ceremony, no bypass)")

            page.fill("#tofuCodeInput", commit)
            continue_btn = page.locator("#tofuContinueBtn")
            deadline = time.monotonic() + 5
            while time.monotonic() < deadline:
                if continue_btn.is_enabled():
                    break
                time.sleep(0.2)
            continue_btn.click()

            try:
                page.wait_for_selector(
                    '[data-dialog="tofu-ceremony"]', state="detached", timeout=15000)
            except PwTimeout:
                msg = page.locator("#tofuCodeMsg").inner_text()
                die(f"ceremony did not accept the device commit; modal msg={msg!r}")
            ok("device commit accepted — modal resolved true")

            deadline = time.monotonic() + 15
            while time.monotonic() < deadline:
                if page.evaluate(
                        f"() => window.app?.terminals?.[{session_id!r}]?.e2eReady === true"):
                    break
                time.sleep(0.3)
            else:
                die("e2eReady never reached true after ceremony accept")
            ok("handshake completed after the verified ceremony (E2E ready)")

            # S1-2 + S1-3: verify object == pinned object == handshake object.
            state = page.evaluate(
                """(sid) => {
                    const app = window.app;
                    const s = (app.sessions || []).find((x) => x.id === sid) || {};
                    const did = s.device_id;
                    const hosts = JSON.parse(localStorage.getItem('omt_known_hosts') || '{}');
                    const pin = hosts[did];
                    const e2e = app._e2e && app._e2e[sid];
                    const raw = e2e && e2e.pubkeyRaw;
                    return {
                        did,
                        pin: pin ? {
                            fingerprint: pin.fingerprint,
                            pubkey_raw_b64: pin.pubkey_raw_b64,
                            verification: pin.verification,
                        } : null,
                        handshakePubkeyB64:
                            raw ? btoa(String.fromCharCode(...raw)) : null,
                        rawForFp: raw ? Array.from(raw) : null,
                        ceremonyActive: !!app._e2eActiveTofuCeremony,
                    };
                }""", session_id)
            if not state.get("pin"):
                die(f"no known_hosts pin for device {state.get('did')}")
            if state["pin"]["verification"] != "bootstrap":
                die(f"verification tag is {state['pin']['verification']!r}, expected 'bootstrap'")
            ok("pin verification tag = bootstrap")

            if not state["handshakePubkeyB64"]:
                die("handshake pubkey missing from _e2e state")
            if state["handshakePubkeyB64"] != state["pin"]["pubkey_raw_b64"]:
                die("#210 S1: pinned key != handshake-verified key\n"
                    f"  pinned:    {state['pin']['pubkey_raw_b64']}\n"
                    f"  handshake: {state['handshakePubkeyB64']}")
            ok("pinned pubkey == handshake-verified pubkey")

            # SSH fingerprint = SHA-256 over the ssh WIRE blob, not the raw
            # 32 bytes — reuse the app's own derivation (the same one
            # _verifyAuthReplySignature uses to bind pubkey ↔ fingerprint).
            fp = page.evaluate(
                """async (raw) => {
                    return await window.app._ed25519SshFingerprint(new Uint8Array(raw));
                }""", state["rawForFp"])
            if fp != state["pin"]["fingerprint"]:
                die("#210 S1: stored fingerprint != SHA-256 of the pinned raw key\n"
                    f"  stored:    {state['pin']['fingerprint']}\n"
                    f"  recomputed:{fp}")
            ok("stored fingerprint == SHA-256 of the pinned raw key")
            if state["ceremonyActive"]:
                die("ceremony registry still holds an active ceremony after accept")
            ok("ceremony registry clean")

            # S1-4: match path — second session, same device, NO modal.
            _, session2 = create_session(base, test_token, linux, "tofu-binding-2")
            if not refresh_session_until_visible(page, session2, 10):
                die("second session did not appear in app.sessions")
            # Second session's first connect — register its create intent
            # (Audit #1) so the match path still spawns the PTY.
            page.evaluate(
                f"() => window.app._registerLocalCreate({session2!r}, "
                f"{{ cmd: 'bash', args: '-i', cwd: '', name: 'tofu-binding-2', "
                f"deviceId: {device_id!r} }})")
            page.evaluate(f"() => window.app.connectTerminal({session2!r})")
            time.sleep(4)
            modal_up = page.evaluate(
                "() => !!document.querySelector('[data-dialog=\"tofu-ceremony\"]')")
            if modal_up:
                die("match path popped a TOFU modal for an already-pinned device")
            deadline = time.monotonic() + 15
            while time.monotonic() < deadline:
                if page.evaluate(
                        f"() => window.app?.terminals?.[{session2!r}]?.e2eReady === true"):
                    break
                time.sleep(0.3)
            else:
                die("second session never reached e2eReady on the match path")
            pin2 = page.evaluate(
                """(did) => {
                    const hosts = JSON.parse(localStorage.getItem('omt_known_hosts') || '{}');
                    const p = hosts[did] || {};
                    return { fp: p.fingerprint, key: p.pubkey_raw_b64, v: p.verification };
                }""", state["did"])
            if (pin2["fp"], pin2["key"], pin2["v"]) != (
                    state["pin"]["fingerprint"], state["pin"]["pubkey_raw_b64"], "bootstrap"):
                die(f"match path mutated the pin: {pin2}")
            ok("match path: second session connected with no modal, pin untouched")

            print("\n# TOFU binding e2e: ALL CHECKS PASSED")
    finally:
        # Best-effort cleanup so repeated runs don't strand sessions.
        for sid in (locals().get("session_id"), locals().get("session2")):
            if sid:
                try:
                    sess.delete(f"{base}/api/v1/terminal/sessions/{sid}")
                except Exception:
                    pass


if __name__ == "__main__":
    main()
