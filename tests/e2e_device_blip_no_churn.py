#!/usr/bin/env python3
"""Device-leg TCP blip must not churn browser sessions (same_process keep-path).

S1 — sever the omtc↔omts TCP connection (ss -K on the exact 4-tuple): the
     daemon survives with the same pid and the same E2E session keys, so the
     browser must keep its WebSocket (no detach/attach, no E2E re-auth), the
     connection indicator must return to green, and output must resume.

S2 — `omtc takeover` starts a NEW transport daemon (new pid, keys gone) while
     the pty-holder preserves the session: the browser must fall back to the
     legacy teardown+reconnect+re-auth path and still recover output.

Run: OMT_ADMIN_PASSWORD=... python3 tests/e2e_device_blip_no_churn.py [env]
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


def ssh(env, command, timeout=30):
    target = f"{env['OMT_ENV_SSH_USER']}@{env['OMT_ENV_SSH_HOST']}"
    return subprocess.run(
        ["ssh", "-o", "StrictHostKeyChecking=no", target, command],
        capture_output=True, text=True, timeout=timeout,
    )


def client_ssh(env, command, timeout=30):
    target = f"{env.get('OMT_E2E_LINUX_USER') or env['OMT_ENV_SSH_USER']}@{env.get('OMT_E2E_LINUX_HOST') or env['OMT_ENV_SSH_HOST']}"
    return subprocess.run(
        ["ssh", "-o", "StrictHostKeyChecking=no", target, command],
        capture_output=True, text=True, timeout=timeout,
    )


def find_device_leg(env):
    """Return (local_port, local_ip) of the omtc→omts socket, or None.

    Runs on the omts host (same machine as the e2e omtc here). The omtc-side
    socket has dport :443 and is owned by the omtc process.
    """
    r = ssh(env, "sudo -n ss -tnp state established '( dport = :443 )'")
    if r.returncode != 0:
        die(f"ss -tnp failed: {r.stderr.strip()}")
    for line in r.stdout.splitlines():
        if "omtc" not in line:
            continue
        # Recv-Q Send-Q Local:port Peer:port Process(users:(("omtc",pid=…)))
        parts = line.split()
        if len(parts) < 5:
            continue
        local = parts[2]  # the omtc-side ephemeral endpoint (peer is :443)
        ip, port = local.rsplit(":", 1)
        return int(port), ip
    return None


def kill_device_leg(env, local_port, local_ip):
    # Destroy the omtc-side socket: instantaneous FIN/RST both ways. Nothing
    # else on the box matches this 4-tuple.
    filt = f"'( sport = :{local_port} and dport = :443 and src {local_ip} )'"
    r = ssh(env, f"sudo -n ss -K state established {filt}")
    return r.returncode == 0, (r.stdout + r.stderr).strip()


def state_of(page, sid):
    return page.evaluate(f"""() => {{
        const entry = window.app?.terminals?.[{sid!r}] || null;
        if (!entry) return null;
        return {{
            wsOpen: entry.ws?.readyState === 1,
            e2eReady: entry.e2eReady === true,
            wsMarked: entry.ws?.__blipProbe === 1,
            detachCount: window.__blipDetachCount || 0,
            sawSameProcess: (window.__blipMsgs || []).includes('same_process'),
            sawDeviceReconnected: (window.__blipMsgs || []).length > 0,
            connected: document.getElementById('connDot')?.classList.contains('connected'),
        }};
    }}""")


def wait_for(page, sid, cond, timeout, what):
    deadline = time.monotonic() + timeout
    last = None
    while time.monotonic() < deadline:
        last = state_of(page, sid)
        if last and cond(last):
            return last
        time.sleep(0.3)
    die(f"timeout waiting for {what}: {last}")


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
        "cmd": "bash", "args": "-i", "name": "device-blip-no-churn",
    }
    r = sess.post(f"{base}/api/v1/terminal/sessions", json=payload)
    r.raise_for_status()
    sid = r.json()["id"]
    print(f"# session {sid[:8]}… on {linux['device_name']}")

    ssh_target = f"{env.get('OMT_E2E_LINUX_USER') or env['OMT_ENV_SSH_USER']}@{env.get('OMT_E2E_LINUX_HOST') or env['OMT_ENV_SSH_HOST']}"
    client_home = env.get("OMT_E2E_LINUX_HOME") or "~/.omt"

    try:
        with sync_playwright() as pw:
            browser, ctx, page = new_authed_page(pw, base, env["OMT_ENV_URL_PREFIX"], admin_pw, test_token=token)
            page.set_viewport_size({"width": 1280, "height": 800})

            browser_pubkey = page.evaluate("""async () => {
                if (!window.app?.cryptoReady || !window.app?._identity) {
                    await window.app._createIdentity('omt-blip');
                }
                return await window.app._getIdentityPublicKeySSH();
            }""")
            subprocess.run(
                ["ssh", ssh_target, build_authorize_pubkey_command(browser_pubkey, "omt-blip")],
                check=True,
            )
            time.sleep(1.5)

            page.evaluate("() => { window.app._knownHostsCheck = async () => true; }")
            page.evaluate("async () => { await window.app.fetchSessions(); }")
            refresh_session_until_visible(page, sid)
            # Audit #1 (2026-09-11): a browser spawns a starting session only
            # from LOCAL create intent — register this page's intent before
            # connecting (migration pattern from tests/e2e_browser_pty.py).
            page.evaluate(
                f"() => window.app._registerLocalCreate({sid!r}, "
                f"{{ cmd: 'bash', args: '-i', cwd: '', name: 'device-blip-no-churn', "
                f"deviceId: {linux['device_id']!r} }})")
            page.evaluate(f"() => window.app.connectTerminal({sid!r})")
            st = wait_for(page, sid, lambda s: s["wsOpen"] and s["e2eReady"], 25, "initial attach")
            ok(f"attached: ws open, e2e ready")

            # Mark the live WS object, count teardowns, and capture the
            # device_reconnected verdicts the page actually receives. Also
            # hook overlay shows (zero-miss popup flash detection — polling
            # can miss a sub-100ms flash) and pin the overlay grace high so
            # the S1 blip is firmly inside the no-popup window.
            page.evaluate(f"""() => {{
                const entry = window.app.terminals[{sid!r}];
                entry.ws.__blipProbe = 1;
                window.__blipDetachCount = 0;
                window.__blipMsgs = [];
                window.__blipOverlayShows = [];
                window.__blipOverlaySamples = [];
                window.__blipCountdownSamples = [];
                try {{ localStorage.setItem('term_reconnect_overlay_grace_ms', '5000'); }} catch (_) {{}}
                const origDetach = app._detachSession.bind(app);
                app._detachSession = (...a) => {{ window.__blipDetachCount++; return origDetach(...a); }};
                const origShow = app._showOverlayState.bind(app);
                app._showOverlayState = (prefix, ...rest) => {{
                    window.__blipOverlayShows.push(String(prefix));
                    const result = origShow(prefix, ...rest);
                    // Sample AFTER the original ran, so mode/display reflect
                    // THIS state: the collapse button must be visible in
                    // every reconnect-family mode (it lives in the panel
                    // corner, outside the mode-hidden actions row).
                    // Computed style — zero-miss, no polling.
                    const btn = document.getElementById('overlayCollapseBtn');
                    const ov = document.getElementById('disconnectedOverlay');
                    window.__blipOverlaySamples.push({{
                        prefix: String(prefix),
                        mode: ov?.dataset.mode || null,
                        overlayVisible: !!ov && ov.style.display !== 'none',
                        collapseBtnVisible: !!btn && getComputedStyle(btn).display !== 'none',
                    }});
                    return result;
                }};
                // Backoff countdown samples: text must be numeric and carry
                // into the visible overlay while a retry is pending.
                const origCountdown = app._renderReconnectCountdown.bind(app);
                app._renderReconnectCountdown = (s2, e2) => {{
                    const result = origCountdown(s2, e2);
                    const line = document.getElementById('overlayRetryCountdown');
                    const ov2 = document.getElementById('disconnectedOverlay');
                    window.__blipCountdownSamples.push({{
                        seconds: e2?.reconnectRetryAt ? Math.ceil((e2.reconnectRetryAt - Date.now()) / 1000) : null,
                        lineText: line?.textContent || '',
                        lineVisible: !!line && line.style.display !== 'none',
                        overlayVisible: !!ov2 && ov2.style.display !== 'none',
                    }});
                    return result;
                }};
                const origPM = app._processTerminalMessage.bind(app);
                app._processTerminalMessage = (s, msg, e) => {{
                    if (msg && msg.type === 'device_reconnected') {{
                        window.__blipMsgs.push(String(msg.status || ''));
                    }}
                    return origPM(s, msg, e);
                }};
            }}""")

            marker1 = "blip-before-7731"
            paste_to_xterm(page, sid, f"echo {marker1}\r")
            time.sleep(1.2)
            if marker1 not in read_xterm_buffer(page, sid):
                die("pre-kill marker missing from buffer")
            ok("baseline output flows")

            # ── S1: TCP blip, same daemon process ─────────────────────────
            print("\n## S1: ss -K on the device leg (same pid must reconnect)")
            # Baseline count so the corroborating log check can require an
            # INCREASE (a bare window grep can match pre-existing history).
            r0 = ssh(env, "docker logs omts-e2e --since 10m 2>&1 | grep -c 'same_process=true' || true")
            count0 = int(r0.stdout.strip() or "0")
            leg = find_device_leg(env)
            if not leg:
                die("could not locate the omtc→omts socket (dport :443, owned by omtc)")
            killed, detail = kill_device_leg(env, leg[0], leg[1])
            if not killed:
                die(f"ss -K failed: {detail}")
            ok(f"device leg severed (omtc socket {leg[1]}:{leg[0]} → :443)")

            # Anchor on the page actually receiving the same_process verdict —
            # connDot/wsOpen alone are stale-safe (client_disconnected never
            # flips the dot grey), so they cannot anchor the wait.
            st = wait_for(page, sid, lambda s: s["sawSameProcess"], 30,
                          "page receiving device_reconnected(same_process)")
            if st["detachCount"] != 0:
                die(f"S1: browser tore the session down {st['detachCount']} time(s) — keep-path not taken")
            if not st["wsMarked"]:
                die("S1: WebSocket object was replaced — keep-path not taken")
            ok("browser kept the SAME WebSocket: zero teardowns")
            if not st["e2eReady"]:
                die("S1: e2e became unready on the kept WS")
            ok("E2E state intact (no re-auth)")
            st = wait_for(page, sid, lambda s: s["connected"] and s["wsOpen"], 15,
                          "connDot back to green on the kept WS")
            ok("connection indicator green again")

            # Corroborate on the wire: omts must have logged the same-pid
            # registration after the kill.
            saw_log = False
            deadline = time.monotonic() + 15
            while time.monotonic() < deadline:
                r = ssh(env, "docker logs omts-e2e --since 10m 2>&1 | grep -c 'same_process=true' || true")
                if int(r.stdout.strip() or "0") > count0:
                    saw_log = True
                    break
                time.sleep(1)
            if not saw_log:
                die("omts never logged same_process=true — pid comparison broken on the wire")
            ok("omts logged same_process=true for the reconnecting device")

            marker2 = "blip-after-8842"
            paste_to_xterm(page, sid, f"echo {marker2}\r")
            time.sleep(1.5)
            if marker2 not in read_xterm_buffer(page, sid):
                die("post-blip marker missing — output did not resume")
            ok("output resumed after the blip")

            # Zero-flash UX: the grace must have suppressed the offline
            # popup entirely (grace pinned to 5000ms above; blip recovers in
            # ~1-2s).
            flash = page.evaluate(f"""() => {{
                const entry = window.app.terminals[{sid!r}];
                return {{
                    shows: window.__blipOverlayShows || [],
                }};
            }}""")
            offline_shows = [p for p in flash["shows"] if p.startswith('overlay_device')]
            if offline_shows:
                die(f"S1: offline popup flashed during the blip: {offline_shows}")
            ok("no offline popup flash during the blip (grace-gated)")

            # Weak hint: the connDot must NOT be pulsing after recovery
            # (it may have pulsed during the ~1-2s blip window).
            dot_seen = page.evaluate(
                "() => document.getElementById('connDot').classList.contains('reconnecting')"
            )
            if dot_seen:
                die("S1: connDot still pulsing after recovery")
            ok("connDot pulse cleared after recovery")

            # Shield check: drive one replay through the real toolbar refresh
            # path (the reconnect refresh itself may be capped by the attach
            # quota, which would make a shield assertion vacuous).
            before = page.evaluate(f"() => window.app.terminals[{sid!r}]?.replayShieldCount || 0")
            page.evaluate("() => window.app.refreshTerminalSnapshot()")
            time.sleep(1.5)
            after = page.evaluate(f"""() => ({{
                count: window.app.terminals[{sid!r}]?.replayShieldCount || 0,
                active: !!window.app.terminals[{sid!r}]?.snapshotReplay?.shieldElement,
            }})""")
            if after["count"] <= before:
                die(f"S1: replay shield never mounted for the snapshot replay (count={after['count']})")
            if after["active"]:
                die("S1: replay shield still mounted after the replay settled")
            ok("replay shield mounted and lifted cleanly")

            # ── S2: omtc takeover — new pid, session preserved ────────────
            print("\n## S2: omtc takeover (new pid → legacy teardown path)")
            # DANGER_ACCEPT_INVALID_CERTS: the test env serves a self-signed
            # cert and omtc's TLS bypass is env/flag only (never persisted).
            r = client_ssh(env,
                f"cd {client_home} && DANGER_ACCEPT_INVALID_CERTS=1 nohup ./omtc takeover >/tmp/omtc-e2e-takeover.log 2>&1 </dev/null & echo started",
                timeout=15)
            if r.returncode != 0:
                die(f"takeover launch failed: {r.stderr.strip()}")

            st = wait_for(page, sid, lambda s: s["detachCount"] >= 1 and not s["wsMarked"] and s["connected"] and s["e2eReady"],
                          45, "legacy reconnect (new WS object, e2e re-authed)")
            ok(f"browser tore down and re-attached (detachCount={st['detachCount']})")
            msgs = page.evaluate("() => window.__blipMsgs || []")
            if "" not in msgs:
                die(f"S2: page never received a legacy (empty-status) device_reconnected: {msgs}")
            ok("page received the legacy (no same_process) verdict for the new pid")

            marker3 = "takeover-after-9953"
            paste_to_xterm(page, sid, f"echo {marker3}\r")
            time.sleep(1.5)
            if marker3 not in read_xterm_buffer(page, sid):
                die("post-takeover marker missing — session did not survive takeover")
            ok("session survived takeover; output flows on the new WS")

            # Reconnect popup round 3: every reconnect-family popup that
            # showed during the takeover window must have had the collapse
            # button visible (panel-corner button, not gated on the actions
            # row), and the backoff countdown must render numeric text only
            # while its popup is on screen.
            samples = page.evaluate("() => window.__blipOverlaySamples || []")
            reconnect_visible = [s for s in samples
                                 if s["mode"] in ("loading", "loading-timeout", "reconnect-prompt", "disconnected")
                                 and s["overlayVisible"]]
            for s in reconnect_visible:
                if not s["collapseBtnVisible"]:
                    die(f"S2: collapse button invisible in reconnect mode {s['mode']} ({s['prefix']})")
            if reconnect_visible:
                ok(f"collapse button visible in all {len(reconnect_visible)} on-screen reconnect-family popup states")
            else:
                ok("no on-screen reconnect popup sampled (reconnect completed inside the first silent retry)")
            countdown = page.evaluate("() => window.__blipCountdownSamples || []")
            if countdown:
                for c in countdown:
                    if c["lineVisible"] and not str(c["lineText"]).strip():
                        die(f"S2: countdown line visible with empty text: {c}")
                    if c["lineVisible"] and not any(ch.isdigit() for ch in str(c["lineText"])):
                        die(f"S2: countdown text not numeric: {c['lineText']!r}")
                ok(f"backoff countdown rendered {len(countdown)} tick sample(s) with numeric text")
            else:
                ok("countdown skipped: first 200ms retry reconnected before attempt 2 (by design)")
            # Nothing may outlive recovery: no countdown line, no capsule,
            # no corner flag on the terminal area.
            residue = page.evaluate("""() => ({
                line: (() => { const l = document.getElementById('overlayRetryCountdown');
                               return l ? {display: l.style.display, text: l.textContent} : null; })(),
                capsule: document.getElementById('reconnectCapsule')?.style.display || 'none',
                areaFlag: document.getElementById('terminalArea')
                    ?.classList.contains('reconnect-capsule-visible') || false,
            })""")
            if residue["line"] and (residue["line"]["display"] != "none" or residue["line"]["text"]):
                die(f"S2: countdown line residue after recovery: {residue['line']}")
            if residue["capsule"] != "none":
                die(f"S2: capsule residue after recovery: {residue['capsule']}")
            if residue["areaFlag"]:
                die("S2: terminalArea still flagged reconnect-capsule-visible after recovery")
            ok("no countdown/capsule/corner-flag residue after recovery")

            print("\nALL PASS")
    finally:
        try:
            sess.delete(f"{base}/api/v1/terminal/sessions/{sid}")
        except Exception:
            pass


if __name__ == "__main__":
    main()
