#!/usr/bin/env python3
"""Multi-observer E2E verification for the 3.22.0 shared-session-key fix.

Pre-fix symptom: after Observer B attaches to an already-authed session, the
device overwrote the session key with B's ECDH-derived key. Observer A's
post-join AES-GCM decrypts silently failed and A's terminal froze.

Post-fix expectation: device-side shared session_key + per-observer
transport-key wrap. Both observers see every marker.

Strategy: one browser context, two tabs (pages). Tabs share localStorage, so
both reuse the same Ed25519 identity — simplifies authorized_keys setup. Each
tab still performs its own per-WS X25519 ECDH, so the multi-observer code
path (second TYPE_AUTH on an already-authed session) still fires.

Run:
  source ~/.e2e-venv/bin/activate
  python3 /tmp/multi_observer_e2e.py
"""
import os
import subprocess
import sys
from urllib.parse import urlsplit
import time
import requests

# tests/ holds e2e_script_helpers (issue #16 B1-04 / B1-05).
sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
from e2e_script_helpers import new_api_session, session_cookie, session_cookie_name

os.environ["no_proxy"] = "localhost,127.0.0.1"
os.environ["NO_PROXY"] = "localhost,127.0.0.1"

from playwright.sync_api import sync_playwright

BASE = os.environ.get("OMT_BASE", "https://localhost:7443")
TOKEN = os.environ.get("OMT_TOKEN", "e2e-test")
E2E_USER = os.environ.get("E2E_USER", "omt")
# Sends the Origin a page served from BASE would (issue #16 B1-04). Its
# cookie jar carries the session after get_jwt(): no per-request cookies=
# on top, that would send the session cookie twice and omts refuses the
# request (issue #16 B1-05).
API = new_api_session(BASE)


def get_jwt():
    r = API.get(f"{BASE}/auth/test?token={TOKEN}", verify=False, allow_redirects=False)
    return session_cookie(r.cookies)[1]


def create_bash_session(jwt):
    """Returns (session_id, device_id) — device_id feeds the LOCAL create
    intent each browser must register before attaching (audit #1)."""
    r = API.get(
        f"{BASE}/api/v1/terminal/clients",
        verify=False,
    )
    clients = r.json()
    linux = next(c for c in clients if c["client_os"] == "linux")
    r = API.post(
        f"{BASE}/api/v1/terminal/sessions",
        verify=False,
        json={
            "device_id": linux["device_id"],
            "client_key": linux["client_key"],
            "cmd": "bash",
            "args": "-i",
        },
    )
    return r.json()["id"], linux["device_id"]


def authorize_pubkey(full_pubkey):
    """Append ssh-ed25519 pubkey to /home/omt/.ssh/authorized_keys if absent."""
    body = full_pubkey.split()[1]
    existing = subprocess.run(
        ["sudo", "-u", E2E_USER, "cat", f"/home/{E2E_USER}/.ssh/authorized_keys"],
        capture_output=True, text=True,
    ).stdout
    for line in existing.splitlines():
        parts = line.strip().split()
        if len(parts) >= 2 and parts[1] == body:
            print(f"  pubkey already authorized")
            return
    tmp = f"/tmp/mo_ak_{os.getpid()}"
    with open(tmp, "w") as f:
        f.write(existing.rstrip("\n") + "\n# omt-mo-e2e\n" + full_pubkey.strip() + "\n")
    subprocess.run(
        ["sudo", "install", "-o", E2E_USER, "-g", E2E_USER, "-m", "0600",
         tmp, f"/home/{E2E_USER}/.ssh/authorized_keys"], check=True,
    )
    os.remove(tmp)
    print(f"  authorized new pubkey")
    time.sleep(1.5)  # let mtime-watcher pick it up


def bootstrap_and_auth_identity(page, label):
    """Generate Ed25519 identity in-browser, dismiss onboarding, return SSH pubkey."""
    result = page.evaluate(
        """async () => {
            localStorage.setItem('omt_onboarding_confirmed', '1');
            // Monkey-patch TOFU check to auto-accept (no bootstrap ceremony).
            if (app && !app._knownHostsCheckPatched) {
                app._knownHostsCheck = async (did, fp) => {
                    try {
                        const hosts = JSON.parse(localStorage.getItem('omt_known_hosts') || '{}');
                        hosts[did] = { fingerprint: fp, device_name: did, hostname: null,
                                       first_seen: new Date().toISOString(),
                                       last_seen: new Date().toISOString(), signed: false };
                        localStorage.setItem('omt_known_hosts', JSON.stringify(hosts));
                    } catch(e) {}
                    return true;
                };
                app._knownHostsCheckPatched = true;
            }
            if (!localStorage.getItem('omt_identity') || !app._identity || !app._cryptoReady) {
                try { await app._createIdentity('mo-e2e@browser'); }
                catch (e) { return { err: 'createIdentity: ' + e.message }; }
            }
            return {
                ok: true,
                pubkey: app._identity && app._identity.publicKey,
                cryptoReady: !!app._cryptoReady,
            };
        }"""
    )
    print(f"  [{label}] identity: cryptoReady={result.get('cryptoReady')} pubkey={str(result.get('pubkey'))[:48]}...")
    assert result.get("ok"), f"bootstrap failed: {result}"
    return result["pubkey"]


def attach_to_session(page, label, session_id):
    """Attempt to connect to the session via app.connectTerminal."""
    page.evaluate(
        """async (sid) => {
            // dismiss onboarding if visible
            document.querySelectorAll('[data-dialog="onboarding"] [data-action="continue"]')
                .forEach(b => b.click());
            await new Promise(r => setTimeout(r, 200));
            return app.connectTerminal(sid);
        }""",
        session_id,
    )
    print(f"  [{label}] connectTerminal({session_id}) called")


def wait_encrypted(page, label, timeout_ms=25000):
    deadline = time.time() + timeout_ms / 1000.0
    last = None
    while time.time() < deadline:
        last = page.evaluate(
            """() => {
                const sid = app?.currentSessionId;
                const entry = sid ? app.terminals[sid] : null;
                return {
                    sid,
                    e2eStatus: entry?.e2eStatus,
                    e2eReady: !!entry?.e2eReady,
                    dot: document.querySelector('#connDot')?.className,
                };
            }"""
        )
        if last.get("e2eReady"):
            print(f"  [{label}] ENCRYPTED: {last}")
            return True
        time.sleep(0.3)
    print(f"  [{label}] TIMEOUT, last: {last}")
    return False


def xterm_text(page):
    return page.evaluate(
        """() => {
            const sid = app?.currentSessionId;
            const t = app?.terminals?.[sid]?.term;
            if (!t) return '';
            let out = '';
            const buf = t.buffer.active;
            for (let i = 0; i < buf.length; i++) {
                const line = buf.getLine(i);
                if (line) out += line.translateToString(true) + '\\n';
            }
            return out;
        }"""
    )


def send_input(page, text):
    page.evaluate(
        """(text) => {
            const sid = app.currentSessionId;
            const entry = app.terminals[sid];
            if (entry && entry._onXtermData) entry._onXtermData(text);
            else entry.term.input(text);
        }""",
        text,
    )


def wait_text(page, marker, timeout_ms=6000):
    deadline = time.time() + timeout_ms / 1000.0
    while time.time() < deadline:
        if marker in xterm_text(page):
            return True
        time.sleep(0.25)
    return False


def main():
    results = []
    jwt = get_jwt()
    assert jwt, "no JWT from /auth/test"
    session_id, device_id = create_bash_session(jwt)
    print(f"Session: {session_id}")

    with sync_playwright() as p:
        browser = p.chromium.launch(headless=True, args=["--disable-dev-shm-usage"])
        ctx = browser.new_context(ignore_https_errors=True)
        ctx.add_cookies([{
            "name": session_cookie_name(BASE), "value": jwt,
            "domain": urlsplit(BASE).hostname, "path": "/",
            "secure": urlsplit(BASE).scheme == "https",
        }])
        # Pre-seed onboarding flag at context level so new tabs skip modal.
        ctx.add_init_script(
            "localStorage.setItem('omt_onboarding_confirmed', '1');"
        )

        logs_a, logs_b = [], []
        page_a = ctx.new_page()
        page_a.set_viewport_size({"width": 1280, "height": 800})
        page_a.on("console", lambda m: logs_a.append(f"[A] {m.type}: {m.text[:300]}"))
        page_a.goto(f"{BASE}/terminal", wait_until="domcontentloaded")
        page_a.wait_for_timeout(3000)

        pubkey = bootstrap_and_auth_identity(page_a, "A")
        authorize_pubkey(pubkey)

        # Reload so the client's authorized_keys watcher picks up + app sees identity.
        page_a.reload(wait_until="domcontentloaded")
        page_a.wait_for_timeout(4000)
        # Wait until `app._cryptoReady` returns true to avoid hitting an
        # in-flight navigation / init.
        for _ in range(30):
            try:
                if page_a.evaluate("() => !!app && !!app._cryptoReady"):
                    break
            except Exception:
                pass
            time.sleep(0.3)
        # Re-patch TOFU after reload (it's runtime state, not persisted).
        page_a.evaluate(
            """() => {
                app._knownHostsCheck = async (did, fp) => {
                    try {
                        const hosts = JSON.parse(localStorage.getItem('omt_known_hosts') || '{}');
                        hosts[did] = { fingerprint: fp, device_name: did, hostname: null,
                                       first_seen: new Date().toISOString(),
                                       last_seen: new Date().toISOString(), signed: false };
                        localStorage.setItem('omt_known_hosts', JSON.stringify(hosts));
                    } catch(e) {}
                    return true;
                };
            }"""
        )
        # Audit #1 (2026-09-11): a browser spawns a starting session only from
        # LOCAL create intent — register A's intent before connecting
        # (migration pattern from tests/e2e_browser_pty.py). Tab B shares this
        # context's localStorage, so the same record covers B's attach.
        page_a.evaluate(
            f"""() => window.app._registerLocalCreate({session_id!r}, {{
                cmd: 'bash', args: '-i', cwd: '', name: '',
                deviceId: {device_id!r} }})""")
        attach_to_session(page_a, "A", session_id)
        ok_a = wait_encrypted(page_a, "A")
        results.append(("A encrypted on first attach", ok_a))

        if not ok_a:
            page_a.screenshot(path="/tmp/mo-A-fail.png", full_page=True)
            print("\n--- A console tail ---")
            for l in logs_a[-30:]:
                print(l)
            browser.close()
            return _report(results)

        page_a.wait_for_timeout(1500)
        marker1 = f"MARKER_ONE_{int(time.time())}"
        send_input(page_a, f"echo {marker1}\n")
        ok1 = wait_text(page_a, marker1)
        print(f"[A] marker1 seen: {ok1}")
        results.append(("A sees marker1 (pre-B-join)", ok1))

        # Open page B in SAME context — shares identity + auth cookie.
        page_b = ctx.new_page()
        page_b.set_viewport_size({"width": 1280, "height": 800})
        page_b.on("console", lambda m: logs_b.append(f"[B] {m.type}: {m.text[:300]}"))
        page_b.goto(f"{BASE}/terminal", wait_until="domcontentloaded")
        page_b.wait_for_timeout(3000)

        # Re-patch TOFU on B and confirm identity loaded from shared localStorage.
        page_b.evaluate(
            """() => {
                app._knownHostsCheck = async (did, fp) => {
                    try {
                        const hosts = JSON.parse(localStorage.getItem('omt_known_hosts') || '{}');
                        hosts[did] = { fingerprint: fp, device_name: did, hostname: null,
                                       first_seen: new Date().toISOString(),
                                       last_seen: new Date().toISOString(), signed: false };
                        localStorage.setItem('omt_known_hosts', JSON.stringify(hosts));
                    } catch(e) {}
                    return true;
                };
            }"""
        )
        b_state = page_b.evaluate(
            "() => ({cryptoReady: !!app._cryptoReady, hasIdentity: !!app._identity})"
        )
        print(f"  [B] shared-context identity: {b_state}")

        attach_to_session(page_b, "B", session_id)
        ok_b = wait_encrypted(page_b, "B")
        results.append(("B encrypted after attaching to already-authed session", ok_b))
        if not ok_b:
            page_b.screenshot(path="/tmp/mo-B-fail.png", full_page=True)

        # Regression check: marker typed in A AFTER B joined. Before the fix,
        # A's e2eReady would still be true but AES-GCM decrypts silently fail.
        page_a.wait_for_timeout(2500)
        marker2 = f"MARKER_TWO_{int(time.time())}"
        send_input(page_a, f"echo {marker2}\n")
        ok_a2 = wait_text(page_a, marker2)
        ok_b2 = wait_text(page_b, marker2)
        print(f"[A] marker2 seen: {ok_a2}")
        print(f"[B] marker2 seen: {ok_b2}")
        results.append(("A sees marker2 — NO STALL after B joined (the regression)", ok_a2))
        results.append(("B sees marker2 — stream delivers to late joiner", ok_b2))

        marker3 = f"MARKER_THREE_{int(time.time())}"
        send_input(page_b, f"echo {marker3}\n")
        ok_a3 = wait_text(page_a, marker3)
        ok_b3 = wait_text(page_b, marker3)
        print(f"[A] marker3 seen: {ok_a3}")
        print(f"[B] marker3 seen: {ok_b3}")
        results.append(("A sees marker3 typed in B", ok_a3))
        results.append(("B sees marker3 typed in B", ok_b3))

        page_a.screenshot(path="/tmp/mo-A.png", full_page=True)
        page_b.screenshot(path="/tmp/mo-B.png", full_page=True)

        if not all(x for _, x in results):
            print("\n--- A console tail (on failure) ---")
            for l in logs_a[-40:]:
                print(l)
            print("\n--- B console tail (on failure) ---")
            for l in logs_b[-40:]:
                print(l)

        browser.close()

    return _report(results)


def _report(results):
    print("\n" + "=" * 60)
    print("Multi-observer E2E results")
    print("=" * 60)
    failed = 0
    for name, ok in results:
        mark = "PASS" if ok else "FAIL"
        print(f"  [{mark}] {name}")
        if not ok:
            failed += 1
    print(f"\nTotal: {len(results)-failed}/{len(results)} PASS, {failed} FAIL")
    return 0 if failed == 0 else 1


if __name__ == "__main__":
    sys.exit(main())
