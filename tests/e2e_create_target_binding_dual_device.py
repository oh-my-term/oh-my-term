#!/usr/bin/env python3
"""#239 R2 dual-device lane — the first TYPE_CREATE is bound to the approved
device identity.

Real browser + real relay + two enrolled linux devices owned by the SAME
user (A = approved target, B = the device a lying relay re-routes to). The
relay's lie is emulated where it lives, on the env — no page code is patched
and every handshake is a real E2E handshake against the real device:

  - routing lie  : sessions are CREATED against B, so omts pins the attach
                   route to B's holder at create time (routing is in-memory
                   and immutable afterwards)
  - record lie   : `terminal_sessions.device_id` rewritten in MySQL + the
                   page's cached session list refreshed on demand, so the
                   browser's `sess.device_id` says whatever the (lying)
                   relay chose to serve — routing stays on B

Scenarios (order P0 → M → R → G):

  P0  positive control: a legit same-device create on the pinned profile
      spawns and reaches e2eReady + running (no ceremony). The pins
      themselves come from tests/r2_dual_device_bootstrap.py, which ran
      the REAL bootstrap ceremonies for both devices and stored the
      profile this lane loads.
  M   crypto defense under user-level deception: the cached record says A
      while the attach is served by B → AUTH detects 'rotated' and opens
      the rotation ceremony (a deterministic blocking window). While the
      modal is open the DB row + cache are restored to A, the operator
      confirms the ceremony (the deception the scenario models), the
      record check passes (A == A) — and the crypto gate STILL refuses,
      because the approval was bound to A's old key. known_hosts is
      snapshotted before and restored immediately after — the confirmed
      ceremony re-anchors A's pin to B's key, and R/G below must see the
      ORIGINAL A pin.
  R   record defense: intent approved for A, but the cached record + DB row
      both point at B when the handshake runs → the intent-vs-record check
      refuses, keeps the intent, B never sees a TYPE_CREATE.
  G   crypto defense (agent path): agent pending approved for A, attach
      actually served by B → _e2eCreateTargetBinding compares the approved
      pin against the handshake-verified peer key and refuses BEFORE the
      first TYPE_CREATE; the attempt is marked abandoned.

Spawn assertion: a delivered TYPE_CREATE makes B's holder spawn the PTY and
report a pid, which flips the session to `running`. Evidence boundary: in
M the DB row says A while the attach is served by B, and omts DROPS status
reports whose device_id does not match the served record — so during the
flip B's running report would be silently discarded. M's primary evidence
is therefore the crypto-gate refusal log (branch-level proof TYPE_CREATE
was not sent on that handshake); the never-running poll runs AFTER the DB
row is restored, so it covers delivery in the post-refusal window.
Outbound-frame capture is not available: Class A frames are encrypted in
the browser, so there is no plaintext frame type to assert on.

Usage:
  eval "$(scripts/load-env.sh test/lab)"
  python3 tests/e2e_create_target_binding_dual_device.py [env-name]

Rig knobs (defaults match the lab rig):
  OMT_E2E_DEV_B_NAME   device name of the re-route target (omt@lab)
  OMT_E2E_DEV_B_USER   unix user owning device B on the deploy host (omt)
  OMT_E2E_MYSQL_CONTAINER  mysql container serving omts (omts-mysql)
"""

import json
import os
import re
import subprocess
import sys
import time

os.environ.setdefault("NO_PROXY", "localhost,127.0.0.1,.example.com")
os.environ.setdefault("no_proxy", os.environ["NO_PROXY"])

from e2e_script_helpers import build_authorize_pubkey_command, new_api_session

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

OBSERVE_WINDOW_S = 6          # how long a refused session must stay un-spawned
CEREMONY_TIMEOUT_MS = 45000


def ssh_run(env, cmd, user=None):
    host = env.get("OMT_E2E_LINUX_HOST") or env["OMT_ENV_SSH_HOST"]
    ssh_user = user or env.get("OMT_E2E_LINUX_USER") or env["OMT_ENV_SSH_USER"]
    return subprocess.check_output(
        ["ssh", "-o", "BatchMode=yes", f"{ssh_user}@{host}", cmd],
        text=True, timeout=60).strip()


def device_home(env, user):
    deploy_user = env.get("OMT_E2E_LINUX_USER") or env["OMT_ENV_SSH_USER"]
    if user == deploy_user:
        # OMT_E2E_LINUX_HOME documents the device's .omt dir — the user home
        # is its parent.
        home = env.get("OMT_E2E_LINUX_HOME") or "$HOME/.omt"
        return home[:-len("/.omt")] if home.endswith("/.omt") else home
    return f"/home/{user}"


def device_cmd(env, user, cmd):
    """Run a command AS a device owner (deploy user directly, others via sudo)."""
    deploy_user = env.get("OMT_E2E_LINUX_USER") or env["OMT_ENV_SSH_USER"]
    home = device_home(env, user)
    if user == deploy_user:
        return ssh_run(env, cmd.replace("~", home, 1) if cmd.startswith("~") else cmd)
    return ssh_run(env, f"sudo -u {user} -H /bin/bash -c {shell_quote(cmd)}")


def shell_quote(s):
    return "'" + s.replace("'", "'\\''") + "'"


def read_device_commit(env, user):
    home = device_home(env, user)
    out = device_cmd(env, user, f"cat {home}/.omt/bootstrap-commit 2>/dev/null || true")
    if not re.fullmatch(r"[0-9a-f]{16}", out or ""):
        out = device_cmd(env, user, f"{home}/.omt/omtc init --bootstrap-only >/dev/null 2>&1; "
                                    f"cat {home}/.omt/bootstrap-commit 2>/dev/null || true")
    if not re.fullmatch(r"[0-9a-f]{16}", out or ""):
        die(f"device ({user}) bootstrap-commit unusable: {out!r}")
    return out


def authorize_browser_key(env, user, pubkey):
    body = build_authorize_pubkey_command(pubkey, "omt-e2e-r2-dual")
    device_cmd(env, user, body)


def mysql_exec(env, sql):
    container = os.environ.get("OMT_E2E_MYSQL_CONTAINER", "omts-mysql")
    host = env.get("OMT_E2E_LINUX_HOST") or env["OMT_ENV_SSH_HOST"]
    ssh_user = env.get("OMT_ENV_SSH_USER")
    remote = (
        f'PW=$(docker exec {container} sh -c \'echo $MYSQL_ROOT_PASSWORD\'); '
        f'docker exec {container} mysql -uroot -p"$PW" omts -e '
        + shell_quote(sql))
    return subprocess.check_output(
        ["ssh", "-o", "BatchMode=yes", f"{ssh_user}@{host}", remote],
        text=True, timeout=60).strip()


def flip_session_device(env, sid, device_id, flips):
    """Rewrite the served record and register the ORIGINAL value so the
    finally block can restore it (restore-first, delete-second — a DELETE
    against a still-flipped row sends its kill to the wrong device)."""
    row = mysql_exec(env, f"SELECT device_id FROM terminal_sessions "
                          f"WHERE id='{sid}'")
    # `mysql -e` prints a header line, then one line per row — the value is
    # the last non-empty line.
    lines = [ln.strip() for ln in row.splitlines() if ln.strip()]
    original = lines[-1] if len(lines) >= 2 else None
    if not original:
        die(f"DB: could not read original device_id for {sid[:8]}…: {row!r}")
    mysql_exec(env, f"UPDATE terminal_sessions SET device_id='{device_id}' "
                    f"WHERE id='{sid}'")
    flips.append((sid, original))
    ok(f"DB: session {sid[:8]}… device_id "
       f"{(original or '?')[:8]}… → {device_id[:8]}…")


def create_session(base, requests_sess, linux, name):
    payload = {
        "device_id": linux["device_id"], "client_key": linux["client_key"],
        "cmd": "bash", "args": "-i", "name": name,
        "cols": 120, "rows": 40,
    }
    r = requests_sess.post(f"{base}/api/v1/terminal/sessions", json=payload)
    r.raise_for_status()
    return r.json()["id"]


def session_status(base, requests_sess, sid):
    r = requests_sess.get(f"{base}/api/v1/terminal/sessions/{sid}")
    r.raise_for_status()
    return r.json().get("status")


def assert_never_running(base, requests_sess, sid, what):
    deadline = time.monotonic() + OBSERVE_WINDOW_S
    seen = []
    while time.monotonic() < deadline:
        st = session_status(base, requests_sess, sid)
        if st not in seen:
            seen.append(st)
        if st == "running":
            die(f"{what}: session became running — TYPE_CREATE was delivered")
        time.sleep(1.0)
    ok(f"{what}: status stayed {seen} (no PTY spawned) over {OBSERVE_WINDOW_S}s")


def cached_device_id(page, sid):
    return page.evaluate(
        """(sid) => {
            const s = (window.app.sessions || []).find((x) => x.id === sid);
            return s ? (s.device_id || null) : null;
        }""", sid)


def refresh_cache(page, sid, want_device):
    page.evaluate("() => window.app.fetchSessions()")
    deadline = time.monotonic() + 8
    while time.monotonic() < deadline:
        if cached_device_id(page, sid) == want_device:
            return
        time.sleep(0.4)
        page.evaluate("() => window.app.fetchSessions()")
    die(f"cache never showed device {want_device[:8]}… for {sid[:8]}…")


def connect_and_wait_refusal(page, base, requests_sess, sid, consoles,
                             refused_marker, timeout_s=75):
    """Connect once, wait for the refusal console line. True on refusal.

    e2eReady flips true as soon as the session key installs — refused
    creates included — so it proves nothing here; the refusal marker plus
    the never-running poll below are the actual evidence. A delivered
    TYPE_CREATE flips the session to `running`, which fails fast: that is
    a defense failure, not flake, so it dies immediately.

    No socket-bounce retry: a bounced reconnect resumes through the
    reconnect token (`isNewSession:false` — incumbent-pin exemption) and
    never re-runs the fresh-handshake gates these scenarios exercise.
    Callers retry with a brand-new session instead — the same lesson the
    M scenario learned.

    The window must outlast the app's own first-reply recovery: when the
    first AUTH reply is lost, the 30s StallDetector fires
    (stall_detector.js timeoutMs=30000), _stallRecoverWs redoes the
    handshake, and the refusal lands at ~30-40s — a 30s window watched it
    arrive two seconds after giving up (run35)."""
    page.evaluate(f"() => window.app.connectTerminal({sid!r})")
    deadline = time.monotonic() + timeout_s
    last_probe = 0.0
    while time.monotonic() < deadline:
        if session_status(base, requests_sess, sid) == "running":
            die(f"session {sid[:8]}… became running — "
                "TYPE_CREATE was delivered")
        if any(refused_marker in c and sid in c for c in consoles):
            return True
        now = time.monotonic()
        if now - last_probe >= 5:
            last_probe = now
            st = page.evaluate(
                """(sid) => {
                    const e = (window.app.terminals || {})[sid] || {};
                    return {
                        ws: e.ws ? e.ws.readyState : null,
                        e2e: e.e2eStatus || null,
                        loading: !!(e.sessionLoading
                                    && e.sessionLoading.active),
                        loadingTimedOut: !!(e.sessionLoading
                                            && e.sessionLoading.timedOut),
                        recon: e.reconnectAttempt || 0,
                        helloPending: !!(e.observer && e.observer.helloPending),
                    };
                }""", sid)
            print(f"    [wait {time.strftime('%H:%M:%S')}] {st}", flush=True)
        time.sleep(0.4)
    print(f"    (refusal never appeared for {sid[:8]}… — "
          f"console tail: {consoles[-4:]})")
    return False


def wait_ceremony_modal(page, timeout_ms=CEREMONY_TIMEOUT_MS, sid=None,
                        consoles=None):
    try:
        page.wait_for_selector(
            '[data-dialog="tofu-ceremony"]', state="visible",
            timeout=timeout_ms)
    except PwTimeout:
        if sid:
            diag = page.evaluate(
                """(sid) => {
                    const e = (window.app?.terminals || {})[sid] || {};
                    return {
                        e2eStatus: e.e2eStatus || 'none',
                        sessionsHas: !!(window.app.sessions || [])
                            .find((x) => x.id === sid),
                        cryptoReady: !!window.app.cryptoReady,
                        storedIdentity: !!localStorage.getItem('omt_identity'),
                        wsState: e.ws ? e.ws.readyState : null,
                        reconnectTimer: !!e.reconnectTimer,
                        wsSpy: window.__wsSpy || [],
                        dialogs: [...document.querySelectorAll('[data-dialog]')]
                            .map((e) => e.dataset.dialog),
                        ceremonyActive:
                            !!window.app._e2eActiveTofuCeremony,
                        currentSessionId: window.app.currentSessionId || null,
                        deadOverlay: (() => {
                            const app = window.app;
                            const e2 = (app.terminals || {})[sid];
                            const sess = (app.sessions || [])
                                .find((x) => x.id === sid);
                            try {
                                return app._showDeadSessionOverlay
                                    ? app._showDeadSessionOverlay(sid, e2, sess)
                                    : 'nofn';
                            } catch (err) { return 'threw ' + err; }
                        })(),
                    };
                }""", sid)
            print(f"    [diag] {diag}")
        if consoles:
            print(f"    [console tail] {consoles[-16:]}")
        try:
            page.screenshot(path=os.path.expanduser(
                "~/tmp/r2-lane/hang.png"), full_page=False)
        except Exception:
            pass
        die("trust ceremony modal did not open when expected")
    ok("ceremony modal open")


def accept_ceremony(page, commit):
    """Type the presenting device's bootstrap commit and accept.

    Bootstrap ceremony: radio-routed #tofuContinueBtn. Rotation ceremony
    (key changed): two-button layout, #tofuAcceptBtn. Both anchor on the
    same #tofuCodeInput commit field."""
    if page.locator("#tofuCodeInput").is_visible():
        page.fill("#tofuCodeInput", commit)
    btn = page.locator("#tofuContinueBtn")
    if not btn.is_visible():
        btn = page.locator("#tofuAcceptBtn")
    deadline = time.monotonic() + 5
    while time.monotonic() < deadline:
        if btn.is_enabled():
            break
        time.sleep(0.2)
    btn.click()
    try:
        page.wait_for_selector(
            '[data-dialog="tofu-ceremony"]', state="detached", timeout=15000)
    except PwTimeout:
        msg = page.locator("#tofuCodeMsg").inner_text()
        die(f"ceremony did not accept the commit; modal msg={msg!r}")


def main():
    env_name = os.environ.get("OMT_ENV_NAME", sys.argv[1] if len(sys.argv) > 1 else "test/lab")
    admin_pw = (os.environ.get("OMT_ADMIN_PASSWORD")
                or os.environ.get("OMT_E2E_ADMIN_PASS"))
    if not admin_pw:
        die("OMT_ADMIN_PASSWORD / OMT_E2E_ADMIN_PASS required "
            "(eval scripts/load-env.sh <env> first)")

    env = load_env(env_name)
    host = env.get("OMT_E2E_LINUX_HOST") or env["OMT_ENV_SSH_HOST"]
    suffix = host.split(".", 1)[-1] if "." in host else ""
    if suffix and suffix not in os.environ["NO_PROXY"]:
        for var in ("NO_PROXY", "no_proxy"):
            os.environ[var] = os.environ[var] + "," + suffix

    base = env["OMT_ENV_PUBLIC_URL"]
    prefix = env["OMT_ENV_URL_PREFIX"]
    test_token = env.get("E2E_TEST_TOKEN") or env.get("SC_TEST_TOKEN")
    dev_b_user = os.environ.get("OMT_E2E_DEV_B_USER", "omt")
    print(f"# R2 dual-device target-binding e2e against {base}")

    requests_sess = new_api_session(base)
    requests_sess.verify = False
    requests_sess.get(f"{base}/auth/test?token={test_token}",
                      allow_redirects=False)
    clients = requests_sess.get(f"{base}/api/v1/terminal/clients").json()
    linux = [c for c in clients if c.get("client_os") == "linux"]
    if len(linux) < 2:
        die(f"need two online linux devices, got {len(linux)}: {clients}")
    dev_a_name = os.environ.get("OMT_E2E_LINUX_DEVICE_NAME")
    dev_b_name = os.environ.get("OMT_E2E_DEV_B_NAME")
    if dev_a_name and dev_b_name:
        by_name = {c.get("device_name"): c for c in linux}
        if dev_a_name not in by_name or dev_b_name not in by_name:
            die(f"devices {dev_a_name!r}/{dev_b_name!r} not online: "
                f"{[c.get('device_name') for c in linux]}")
        pick_a, pick_b = by_name[dev_a_name], by_name[dev_b_name]
    else:
        # Auto-pick: A prefers the env's primary e2e device, B is the other.
        want_a = os.environ.get("OMT_E2E_LINUX_DEVICE_ID")
        pick_a = (next((c for c in linux if c.get("device_id") == want_a), None)
                  or next((c for c in linux
                           if c.get("device_name") == dev_a_name), None)
                  or linux[0])
        pick_b = next(c for c in linux if c["device_id"] != pick_a["device_id"])
    deploy_user = env.get("OMT_E2E_LINUX_USER") or env["OMT_ENV_SSH_USER"]
    dev_a = dict(pick_a, _owner=deploy_user)
    dev_b = dict(pick_b, _owner=dev_b_user)
    ok(f"device A (approved): {dev_a['device_name']} [{dev_a['device_id'][:8]}…]")
    ok(f"device B (re-route): {dev_b['device_name']} [{dev_b['device_id'][:8]}…]")

    flips = []
    sessions = []
    page = None                # finally must not NameError on early death
    known_hosts_before = None
    try:
        with sync_playwright() as pw:
            browser, ctx, page = new_authed_page(
                pw, base, prefix, admin_pw, test_token=test_token)

            # Enrollment gate #1 — mark onboarding confirmed. The overlay
            # itself stays up and is harmless: the TOFU ceremony stacks above
            # it (z-index 99998). Clicking its continue button mid-run was
            # observed to race the identity bootstrap, so we don't click it.
            page.evaluate(
                "() => localStorage.setItem('omt_onboarding_confirmed', '1')")
            ok("onboarding flag set")
            consoles = []
            page.on("console",
                    lambda m: consoles.append(
                        f"{time.strftime('%H:%M:%S')} {m.type}: {m.text}"))
            page.on("websocket",
                    lambda ws: consoles.append(f"WS-OPEN: {ws.url[-40:]}"))
            page.on("websocket", lambda ws: ws.on(
                "close", lambda _: consoles.append("WS-CLOSE")) )

            # Browser identity + pins come from the bootstrap run
            # (tests/r2_dual_device_bootstrap.py): both devices went through
            # the REAL bootstrap ceremony there; this lane reuses that
            # profile so the ceremony UX (and its first-contact stall) is
            # not the subject here.
            state_path = os.environ.get(
                "OMT_R2_STORAGE_STATE",
                os.path.expanduser("~/tmp/r2-lane/r2-profile.json"))
            if not os.path.exists(state_path):
                die(f"no storage state at {state_path} — run "
                    "tests/r2_dual_device_bootstrap.py first")
            with open(state_path) as f:
                stored = json.load(f)
            browser.close()
            browser, ctx, page = new_authed_page(
                pw, base, prefix, admin_pw, test_token=test_token,
                storage_state=stored)
            # The reload above created a fresh page — re-arm the console
            # capture the refusal assertions read.
            page.on("console",
                    lambda m: consoles.append(
                        f"{time.strftime('%H:%M:%S')} {m.type}: {m.text}"))
            known_hosts = page.evaluate(
                "() => JSON.parse(localStorage.getItem('omt_known_hosts') || '{}')")
            for dev, label in ((dev_a, "A"), (dev_b, "B")):
                if not known_hosts.get(dev["device_id"], {}).get("pubkey_raw_b64"):
                    die(f"device {label} is not pinned in the stored profile "
                        f"({state_path}) — re-run the bootstrap")
            ok("pinned profile loaded (both devices present in known_hosts)")

            # P0 — positive control: a legit same-device create still spawns
            # (approved key == handshake key, match path, no ceremony).
            sid_a = create_session(base, requests_sess, dev_a, "r2-legit")
            sessions.append(sid_a)
            if not refresh_session_until_visible(page, sid_a, 10):
                die("P0: session did not appear in app.sessions")
            page.evaluate(
                f"() => window.app._registerLocalCreate({sid_a!r}, "
                f"{{ cmd: 'bash', args: '-i', cwd: '', name: 'r2-legit', "
                f"deviceId: {dev_a['device_id']!r} }})")
            page.evaluate(f"() => window.app.connectTerminal({sid_a!r})")
            deadline = time.monotonic() + 20
            while time.monotonic() < deadline:
                if page.evaluate(
                        f"() => window.app?.terminals?.[{sid_a!r}]?.e2eReady === true"):
                    break
                time.sleep(0.4)
            else:
                die("P0: legit create never reached e2eReady")
            st = None
            deadline = time.monotonic() + 15
            while time.monotonic() < deadline:
                st = session_status(base, requests_sess, sid_a)
                if st == "running":
                    break
                time.sleep(0.5)
            if st != "running":
                die(f"P0: legit create status {st!r}, expected running")
            ok("P0: legit same-device create spawned (running, no ceremony)")

            # M — crypto defense under user-level deception (rotation
            # window). Runs FIRST while the page is otherwise untouched: the
            # ceremony needs a FRESH handshake (a socket bounce would resume
            # via reconnect token, which exempts the incumbent pin by
            # design), so a retry means a brand-new session.
            known_hosts_before = page.evaluate(
                "() => localStorage.getItem('omt_known_hosts')")
            commit_b = read_device_commit(env, dev_b_user)
            m_open = False
            for m_attempt in range(1, 4):
                # Retry hygiene: a ceremony modal left over from a previous
                # attempt must never be mistaken for THIS attempt's modal.
                leftover = page.evaluate(
                    "() => !!document.querySelector("
                    "'[data-dialog=\"tofu-ceremony\"]')")
                if leftover:
                    die("M: a stale ceremony modal is still open from a "
                        "previous attempt — retry would be ambiguous")
                sid_m = create_session(base, requests_sess, dev_b,
                                       f"r2-deception-{m_attempt}")
                sessions.append(sid_m)
                # Routing pinned to B at create time; the rewrite makes the
                # SERVED record say A while the attach stays on B.
                flip_session_device(env, sid_m, dev_a["device_id"], flips)
                if not refresh_session_until_visible(page, sid_m, 10):
                    continue
                page.evaluate(
                    f"() => window.app._registerLocalCreate({sid_m!r}, "
                    f"{{ cmd: 'bash', args: '-i', cwd: '', "
                    f"name: 'r2-deception-{m_attempt}', "
                    f"deviceId: {dev_a['device_id']!r} }})")
                page.evaluate(f"() => window.app.connectTerminal({sid_m!r})")
                try:
                    page.wait_for_selector(
                        '[data-dialog="tofu-ceremony"]', state="visible",
                        timeout=25000)
                    m_open = True
                    break
                except PwTimeout:
                    print(f"    (M: no ceremony on attempt {m_attempt} "
                          f"— fresh session retry)")
            if not m_open:
                die("M: rotation ceremony never opened in 3 fresh attempts")
            ok("M: rotation ceremony opened (relay served B under A's record)")
            # The relay now "fixes" the record while the user stares at the
            # modal — the DB row already says A; refresh the cache to A and
            # confirm the ceremony immediately (the modeled user deception).
            # FAST confirm matters: a stall-detector auth retry replacing the
            # pending silently discards the confirmed verdict.
            refresh_cache(page, sid_m, dev_a["device_id"])
            accept_ceremony(page, commit_b)
            ok("M: ceremony confirmed (the modeled user deception)")
            # The confirmed rotation ceremony has just RE-ANCHORED A's pin to
            # B's key (e2e.js writes the verified pubkey over the entry).
            # Restore the snapshot NOW, before R/G register anything: their
            # approved keys must be the original A pin, not the re-anchored
            # one — otherwise the G gate would compare B against B and match.
            page.evaluate(
                "v => localStorage.setItem('omt_known_hosts', v)",
                known_hosts_before)
            ok("known_hosts snapshot restored (A's pin re-anchored back)")
            deadline = time.monotonic() + 20
            while time.monotonic() < deadline:
                if any("approved device key does not match" in c
                       and sid_m in c for c in consoles):
                    break
                time.sleep(0.4)
            else:
                die("M: crypto gate did not fire after the confirmed ceremony")
            ok("M: crypto gate refused although record + ceremony both passed")
            # Put the served record back BEFORE the never-running poll: while
            # the row says A, omts drops B's status reports, so a delivered
            # TYPE_CREATE could not surface as `running` anyway. After the
            # restore the poll is meaningful again (see the header's evidence
            # boundary note — the gate refusal log stays the primary proof).
            for f_sid, f_orig in flips:
                if f_sid == sid_m and f_orig:
                    mysql_exec(env, f"UPDATE terminal_sessions "
                                    f"SET device_id='{f_orig}' "
                                    f"WHERE id='{f_sid}'")
                    flips.remove((f_sid, f_orig))
                    break
            assert_never_running(base, requests_sess, sid_m, "M")
            # R — record defense: the user approved A but the session was
            # created for B (the end state a lying relay produces: approval
            # and delivery disagree). Routing and record both say B — the
            # intent-vs-record check is the layer that fires. omts pins the
            # routing at create time (a post-hoc DB rewrite does not
            # re-route), so "attach served by B" is created, not flipped.
            # Each retry is a brand-new session: a stalled first AUTH must
            # never be papered over by a resume.
            r_attempts = []
            r_refused = False
            for r_attempt in range(1, 4):
                sid_r = create_session(base, requests_sess, dev_b,
                                       f"r2-record-{r_attempt}")
                sessions.append(sid_r)
                r_attempts.append(sid_r)
                if not refresh_session_until_visible(page, sid_r, 10):
                    continue
                page.evaluate(
                    f"() => window.app._registerLocalCreate({sid_r!r}, "
                    f"{{ cmd: 'bash', args: '-i', cwd: '', "
                    f"name: 'r2-record-{r_attempt}', "
                    f"deviceId: {dev_a['device_id']!r} }})")
                if connect_and_wait_refusal(
                        page, base, requests_sess, sid_r, consoles,
                        "refusing to spawn on a re-routed device"):
                    r_refused = True
                    break
                print(f"    (R: no refusal on attempt {r_attempt} "
                      f"— fresh session retry)")
            if not r_refused:
                die("R: record defense never refused in 3 fresh attempts")
            ok("R: record defense refused (intent A vs record B)")
            assert_never_running(base, requests_sess, sid_r, "R")
            intent_kept = page.evaluate(
                """(sid) => {
                    const m = JSON.parse(
                        localStorage.getItem('terminalPendingCreates') || '{}');
                    return !!m[sid];
                }""", sid_r)
            if not intent_kept:
                die("R: local create intent was consumed by a refusal")
            ok("R: intent retained (legit reconnect may still fire it)")

            # G — crypto defense, agent path: pending approved for A, the
            # session created for B (routing B, record B). Fresh-session
            # retries like M/R: a lost first AUTH must not be replaced by a
            # resume that skips the gate.
            g_reg = None
            g_refused = False
            for g_attempt in range(1, 4):
                sid_g = create_session(base, requests_sess, dev_b,
                                       f"r2-agent-{g_attempt}")
                sessions.append(sid_g)
                if not refresh_session_until_visible(page, sid_g, 10):
                    continue
                # Re-apply the snapshot: M's accept handler can write its
                # in-memory (re-anchored) known_hosts copy AFTER our first
                # restore — the guard below then catches any pollution this
                # re-apply failed to undo.
                page.evaluate(
                    "v => localStorage.setItem('omt_known_hosts', v)",
                    known_hosts_before)
                reg = page.evaluate(
                    """(args) => {
                        const app = window.app;
                        if (!app._agentPendingCreates)
                            app._agentPendingCreates = new Map();
                        const hosts = JSON.parse(
                            localStorage.getItem('omt_known_hosts') || '{}');
                        const pin = hosts[args.deviceId];
                        const approved = pin ? pin.pubkey_raw_b64 : null;
                        // Mirrors registerPendingCreate() in agent/tools.js at
                        // REGISTRATION time — the lane writes the same store
                        // so the send gate consumes a production-shaped
                        // pending. Only the send gate is under test here: the
                        // real timer/expiry lifecycle (fail-closed delete +
                        // abandoned mark) and the ACK path (state.
                        // createdSessions) are covered by vitest +
                        // tests/e2e_agent.py. The TTL below simply outlives
                        // the refusal wait so a slow handshake cannot read as
                        // "expired" mid-scenario.
                        const entry = {
                            opId: 'pc-lane-'
                                + Math.random().toString(36).slice(2, 8),
                            nonce: crypto.getRandomValues(new Uint8Array(32)),
                            deviceId: String(args.deviceId),
                            approvedPubkeyRawB64: approved,
                            approvedUnpinned: !approved,
                            state: {},
                            params: { cmd: 'bash', args: '-i',
                                      name: 'r2-agent' },
                            resolve: () => {},
                            timer: setTimeout(() => {}, 120000),
                            expiresAt: performance.now() + 120000,
                            terminalReason: null,
                        };
                        app._agentPendingCreates.set(String(args.sid), entry);
                        const peerB = hosts[args.otherDeviceId];
                        return { approved: !!approved, opId: entry.opId,
                                 approvedKey: approved,
                                 bKey: peerB ? peerB.pubkey_raw_b64 : null };
                    }""",
                    {"sid": sid_g, "deviceId": dev_a["device_id"],
                     "otherDeviceId": dev_b["device_id"]})
                if not reg["approved"]:
                    die("G: no pin captured for the agent pending "
                        "(A must be pinned)")
                # The approved key must be the ORIGINAL A pin: if M's
                # re-anchored entry leaked through, approved == peer (B) and
                # the gate below would legitimately match — a false green.
                if reg["approvedKey"] == reg["bKey"]:
                    die("G: approved pin equals B's key — known_hosts "
                        "snapshot was not restored after M")
                g_reg = reg
                if connect_and_wait_refusal(
                        page, base, requests_sess, sid_g, consoles,
                        "approved device key does not match the "
                        "authenticated peer"):
                    g_refused = True
                    break
                print(f"    (G: no refusal on attempt {g_attempt} "
                      f"— fresh session retry)")
            if not g_refused:
                die("G: crypto gate never refused in 3 fresh attempts")
            ok("G: crypto gate refused (approved A vs handshake-verified B)")
            abandoned = page.evaluate(
                f"() => window.app._agentCreateAbandoned?.({sid_g!r}) === true")
            if not abandoned:
                die("G: agent attempt was not marked abandoned")
            ok("G: agent attempt marked abandoned (fail closed)")
            assert_never_running(base, requests_sess, sid_g, "G")

            print("\n# R2 dual-device target-binding e2e: ALL CHECKS PASSED")
    finally:
        # Restore-before-delete: a DELETE against a still-flipped row sends
        # its kill to the record's device (the wrong one), and pending_close
        # from that call would leave the row behind. known_hosts too — a
        # crashed run must not leave A pinned to B's key.
        for f_sid, f_orig in flips:
            if not f_orig:
                print(f"    (cleanup: no original device_id for {f_sid[:8]}…)")
                continue
            try:
                mysql_exec(env, f"UPDATE terminal_sessions "
                                f"SET device_id='{f_orig}' "
                                f"WHERE id='{f_sid}'")
            except Exception as exc:
                print(f"    (cleanup: DB restore failed for {f_sid[:8]}…: {exc})")
        try:
            if page is not None and known_hosts_before is not None:
                page.evaluate(
                    "v => localStorage.setItem('omt_known_hosts', v)",
                    known_hosts_before)
        except Exception:
            pass
        if requests_sess is not None:
            for sid in sessions:
                try:
                    r = requests_sess.delete(
                        f"{base}/api/v1/terminal/sessions/{sid}")
                    if r.status_code not in (200, 404):
                        print(f"    (cleanup: delete {sid[:8]}… -> "
                              f"{r.status_code} — check for residue)")
                except Exception as exc:
                    print(f"    (cleanup: delete {sid[:8]}… failed: {exc})")


if __name__ == "__main__":
    main()
