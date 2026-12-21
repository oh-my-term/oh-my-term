#!/usr/bin/env python3
"""omt agent e2e — full agent loop against the test env.

Drives the real browser page (omta) through the agent panel with a
scriptable mock LLM provider served SAME-ORIGIN by the test-env nginx
(deploy/nginx/test.conf.template `agent-mock` location →
tests/agent_mock_provider.py on 127.0.0.1:8787). The mock's script makes the
model: create a session on the registered linux client, echo a marker into
it, wait for the marker, call goal_complete, then answer with plain text.
This exercises P1a (loop, openai adapter over SSE, session/terminal tools,
permission ask) and P1b (/goal, goal_complete) end to end — including the
real omts→omtc PTY path and the E2E/TOFU bootstrap the tools rely on.

The mock needs the session id created by step 0 for steps 1-3; it substitutes
the literal "$SESSION" sentinel from the tool results the harness echoes back
(stateless — see agent_mock_provider.py), so the lane uploads one fixed
script up front.

Usage:
  OMT_ADMIN_PASSWORD=<pw> python3 tests/e2e_agent.py [env-name]
"""

import json
import os
import secrets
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

# Reuse the proven browser rig from the PTY lane: login+unlock, buffer
# readers, marker polling. Importing is safe (main() only runs under __main__).
from e2e_browser_pty import (
    load_env,
    new_authed_page,
    read_xterm_buffer,
    wait_for_buffer_contains,
)

import requests
import urllib3
urllib3.disable_warnings(urllib3.exceptions.InsecureRequestWarning)

MOCK_DIR_HOST = "~/tmp/omt-agent-e2e"
AUTO_TITLE = "E2E auto title"


def die(msg):
    print(f"  ✗ FAIL: {msg}", file=sys.stderr)
    sys.exit(1)


def ok(msg):
    print(f"  ✓ {msg}")


def ssh_run(env, cmd, background=False):
    base = ["ssh", "-o", "StrictHostKeyChecking=accept-new",
            f"{env['OMT_ENV_SSH_USER']}@{env['OMT_ENV_SSH_HOST']}"]
    if background:
        return subprocess.check_output(
            base + [f"nohup {cmd} >/dev/null 2>&1 & echo started"],
            text=True, timeout=30).strip()
    return subprocess.check_output(base + [cmd], text=True, timeout=60).strip()


def start_mock(env, repo_root, script_obj, run_dir):
    """Upload the provider+script and start this lane's isolated mock."""
    host = f"{env['OMT_ENV_SSH_USER']}@{env['OMT_ENV_SSH_HOST']}"
    ssh_run(env, f"mkdir -p {run_dir}")
    subprocess.check_call(
        ["scp", "-q", f"{repo_root}/tests/agent_mock_provider.py", f"{host}:{run_dir}/"],
        timeout=60)
    script_local = os.path.expanduser("~/tmp/agent_mock_script.json")
    with open(script_local, "w", encoding="utf-8") as f:
        json.dump(script_obj, f)
    subprocess.check_call(
        ["scp", "-q", script_local, f"{host}:{run_dir}/agent_mock_script.json"],
        timeout=60)
    # Keep the PID in this run's directory. The lane must never kill another
    # E2E lane's mock process on the shared test host.
    ssh_run(env, f"nohup python3 {run_dir}/agent_mock_provider.py 8787 "
                 f"{run_dir}/agent_mock_script.json >/dev/null 2>&1 & "
                 f"echo $! > {run_dir}/provider.pid")
    deadline = time.monotonic() + 15
    while time.monotonic() < deadline:
        probe = ssh_run(
            env,
            "curl -s -o /dev/null -w %{http_code} "
            "-X POST http://127.0.0.1:8787/v1/chat/completions -d '{}' || true")
        if probe == "200":
            # A stale/foreign process may already own 8787. Verify the
            # response came from this lane's PID instead of accepting its
            # HTTP 200 and silently running against the wrong script.
            expected_pid = ssh_run(env, f"cat {run_dir}/provider.pid 2>/dev/null || true")
            status_raw = ssh_run(
                env, "curl -s http://127.0.0.1:8787/__status || true")
            try:
                status = json.loads(status_raw)
            except json.JSONDecodeError:
                status = {}
            if str(status.get("pid")) != expected_pid:
                stop_mock(env, run_dir)
                die("port 8787 is occupied by another process; refusing to stop it")
            return
        time.sleep(0.5)
    stop_mock(env, run_dir)
    die("mock provider did not come up on the test host (127.0.0.1:8787)")


def stop_mock(env, run_dir):
    """Stop only this lane's provider and remove its temporary directory."""
    if not run_dir:
        return
    try:
        ssh_run(env, f"if test -s {run_dir}/provider.pid; then "
                     f"kill \"$(cat {run_dir}/provider.pid)\" 2>/dev/null || true; fi; "
                     f"rm -rf {run_dir}")
    except Exception:
        pass


def main():
    env_name = os.environ.get("OMT_ENV_NAME", sys.argv[1] if len(sys.argv) > 1 else "test")
    admin_pw = os.environ.get("OMT_ADMIN_PASSWORD") \
        or os.environ.get("OMT_E2E_ADMIN_PASS") \
        or (sys.argv[2] if len(sys.argv) > 2 else None)
    if not admin_pw:
        die("OMT_ADMIN_PASSWORD required")

    env = load_env(env_name)
    if env.get("OMT_ENV_ROLE") != "testing":
        die(f"refusing stateful agent E2E on role={env.get('OMT_ENV_ROLE')!r}")
    base = env["OMT_ENV_PUBLIC_URL"]
    prefix = env["OMT_ENV_URL_PREFIX"]
    test_token = env.get("E2E_TEST_TOKEN") or env.get("SC_TEST_TOKEN")
    if not test_token:
        die(f"no E2E_TEST_TOKEN/SC_TEST_TOKEN in test env {env_name}")
    repo_root = subprocess.check_output(["git", "rev-parse", "--show-toplevel"], text=True).strip()
    marker = "AGENT_E2E_" + secrets.token_hex(6)
    run_dir = f"{MOCK_DIR_HOST}/{marker.lower()}"
    print(f"# omt agent e2e against {base} (marker {marker})")

    # 1. Resolve the linux client (REST, same as the other lanes).
    sess = new_api_session(base)
    sess.verify = False
    sess.get(f"{base}/auth/test?token={test_token}", allow_redirects=False)
    clients = sess.get(f"{base}/api/v1/terminal/clients").json()
    target_name, target_id = resolve_linux_client_target(os.environ, env)
    linux = select_linux_client(clients, target_name=target_name, target_id=target_id)
    if not linux:
        die(f"no linux device online: {clients}")
    device_id, client_key = linux["device_id"], linux["client_key"]
    ok(f"linux client: {linux.get('device_name') or device_id}")

    # 2. Mock provider on the test host, same-origin behind nginx.
    script = {
        "steps": [
            {"tool_calls": [{"name": "session_create", "args": {
                "device_id": device_id, "client_key": client_key,
                "cmd": "bash", "name": "agent-e2e"}}]},
            {"tool_calls": [
                {"name": "terminal_write", "args": {"session_id": "$SESSION", "text": f"echo {marker}"}},
                {"name": "terminal_key", "args": {"session_id": "$SESSION", "key": "enter"}},
            ]},
            {"tool_calls": [{"name": "terminal_wait", "args": {
                "session_id": "$SESSION", "pattern": marker, "timeout_ms": 20000}}]},
            # P3: sandboxed orchestration JS — sdk.call(session_list) goes
            # back through the permission chain inside the worker.
            {"tool_calls": [{"name": "js_run", "args": {
                "code": "const s = await sdk.call('session_list', {});"
                        " return { count: s.sessions.length };",
                "timeout_ms": 30000}}]},
            {"tool_calls": [{"name": "goal_complete", "args": {"summary": "echo roundtrip done"}}]},
            {"content": f"E2E-AGENT-DONE {marker}"},
        ]
    }
    start_mock(env, repo_root, script, run_dir)
    ok("mock provider up on the test host (same-origin via /agent-mock)")

    session_id = None
    try:
        with sync_playwright() as pw:
            browser, ctx, page = new_authed_page(pw, base, prefix, admin_pw, test_token=test_token)
            # The header view tabs (incl. #viewTabAgent) collapse out of the
            # layout at the default 1280x720 playwright viewport — widen
            # before clicking into the agent panel.
            page.set_viewport_size({"width": 1680, "height": 950})

            # TOFU bootstrap (same as e2e_browser_pty): publish the browser
            # identity pubkey into the device's authorized_keys and patch
            # _knownHostsCheck so the agent's session_create→attach path
            # (E2E handshake) doesn't stall on the interactive TOFU dialog.
            browser_pubkey = page.evaluate("""async () => {
                if (!window.app?.cryptoReady || !window.app?._identity) {
                    await window.app._createIdentity('omt-agent-e2e');
                }
                return await window.app._getIdentityPublicKeySSH();
            }""")
            if not browser_pubkey:
                die("could not extract browser identity pubkey")
            ssh_user = env.get("OMT_E2E_LINUX_USER") or env["OMT_ENV_SSH_USER"]
            ssh_host = env.get("OMT_E2E_LINUX_HOST") or env["OMT_ENV_SSH_HOST"]
            subprocess.run(
                ["ssh", f"{ssh_user}@{ssh_host}",
                 build_authorize_pubkey_command(browser_pubkey, "omt-agent-e2e")],
                check=True)
            time.sleep(1.5)
            page.evaluate("""() => {
                window.app._knownHostsCheck = async (did, fp, dn, hn, sme, pubkeyRawB64,
                                                     bootstrapFingerprint, opts) => {
                    try {
                        const hosts = JSON.parse(localStorage.getItem('omt_known_hosts') || '{}');
                        hosts[did] = {fingerprint: fp,
                                      pubkey_raw_b64: pubkeyRawB64 || null,
                                      first_seen: new Date().toISOString(),
                                      last_seen: new Date().toISOString(), signed: false};
                        localStorage.setItem('omt_known_hosts', JSON.stringify(hosts));
                    } catch (e) {}
                    // #239 R2: the TYPE_CREATE send gate accepts an unpinned
                    // approval only over a fresh trust ceremony (tofuFresh =
                    // decisionOut.action 'first_seen'/'changed'). This profile
                    // really is first-seen, so report the same action the real
                    // ceremony would after the user clicks trust.
                    if (opts && opts.decisionOut) opts.decisionOut.action = 'first_seen';
                    return true;
                };
            }""")
            ok("E2E/TOFU bootstrap in place (authorized_keys + knownHosts patch)")

            # 3. Preseed the agent provider profile — direct transport against
            #    the same-origin mock (CSP connect-src 'self' passes; no key
            #    needed). Profiles are read lazily on first panel open.
            profile = {
                "id": "p-mock", "name": "mock", "protocol": "openai",
                "base_url": base + "/agent-mock", "model": "mock-1",
            }
            # The agent is an experimental feature — the view tab stays
            # display:none until explicitly enabled. The app already booted,
            # so re-run its visibility update after flipping the flag.
            page.evaluate(
                "(p) => {"
                " localStorage.setItem('omt_agent_profiles', JSON.stringify([p]));"
                " localStorage.setItem('omt_onboarding_confirmed', '1');"
                " localStorage.setItem('omt_agent_enabled', '1');"
                " if (window.app && window.app._updateAgentEntryVisibility)"
                "   window.app._updateAgentEntryVisibility();"
                "}",
                profile,
            )

            # 4. Open the agent tab and start a /goal run. Dismiss the
            #    first-run onboarding overlay if this fresh context hit it.
            onboarding = page.locator('.modal-overlay[data-dialog="onboarding"]:visible')
            if onboarding.count() > 0:
                onboarding.locator('[data-action="continue"]').click()
                page.wait_for_selector('.modal-overlay[data-dialog="onboarding"]',
                                       state="detached", timeout=5000)
                ok("onboarding overlay dismissed")
            page.click("#viewTabAgent")
            page.wait_for_selector("#agentNewSessionBtn", state="visible", timeout=5000)
            page.wait_for_selector("#agentInput", state="visible", timeout=5000)
            ok("agent panel open")
            page.locator('.agent-session-sidebar-foot .agent-sidebar-foot-btn').first.click()
            page.wait_for_selector('#agentProfileName', state='visible')
            page.locator('#settingsView .settings-nav-back').click()
            page.wait_for_selector('#agentInput', state='visible')
            ok("Agent settings open and return to the chat")

            # New chats stay ephemeral until their first user message. Start
            # one explicitly so this lane verifies the draft path, then send
            # the first message through the real composer.
            page.click("#agentNewSessionBtn")
            page.wait_for_function(
                "() => !!window.app?._agentState?.draftMeta?.id"
                " && !window.app._agentState.sessions?.some((m) =>"
                " m.id === window.app._agentState.draftMeta.id)",
                timeout=10000,
            )
            draft_id = page.evaluate("() => window.app._agentState.draftMeta.id")
            draft_row = page.locator(
                f'#agentSessionList .agent-session-row[data-session-id="{draft_id}"]'
            )
            # The sidebar re-render is async — a synchronous count() races it
            # (2 of 3 runs died here). Wait for the row to attach before
            # declaring it missing.
            try:
                draft_row.wait_for(state="attached", timeout=5000)
            except Exception:
                die("new session draft is missing from the session list")
            ok("new session is an unsaved draft")

            page.fill("#agentInput", "/goal run the e2e echo flow")
            page.click("#agentSendBtn")

            # 5. Permission modals: session_create (allow for this chat),
            # then js_run (dangerous → only "Allow once" is offered).
            def click_permission(decision, what):
                # _agentAskPermission renders one primary "once" button first,
                # then session/always buttons for non-dangerous tools. Select
                # by class and position so locale changes do not break E2E.
                page.wait_for_selector(".agent-modal:visible", state="visible", timeout=15000)
                modal = page.locator(".agent-modal:visible").last
                buttons = modal.locator(".agent-modal-row > button.modal-btn")
                if decision == "session":
                    candidates = modal.locator(
                        ".agent-modal-row > button.modal-btn:not(.danger)"
                    )
                    if candidates.count() < 2:
                        die(f"session permission action missing for {what}; button_count={buttons.count()}")
                    candidates.nth(1).click()
                elif decision == "once":
                    primary = modal.locator(".agent-modal-row > button.modal-btn.primary")
                    if primary.count() != 1:
                        die(f"once permission action missing for {what}; button_count={buttons.count()}")
                    primary.click()
                else:
                    die(f"unknown permission decision {decision!r}")
                ok(f"permission granted: {what}")

            try:
                click_permission("session", "session_create")
            except PwTimeout:
                die("permission modal never appeared for session_create")

            # _agentSend persists the draft before the first provider/tool
            # request. The permission prompt therefore proves this transition;
            # assert the state explicitly as well.
            page.wait_for_function(
                "(id) => !window.app?._agentState?.draftMeta"
                " && window.app._agentState.sessions?.some((m) =>"
                " m.id === id && m.preview)",
                arg=draft_id,
                timeout=10000,
            )
            ok("first send persisted the new session draft")

            # 6. Harvest the created session id from the harness state.
            # createdSessions is a Map<sid, {deviceId, pubkeyB64}> (#210 S2);
            # the binding only materializes once the attach's E2E identity
            # verified against the device pin — this poll doubles as the
            # materialization gate.
            deadline = time.monotonic() + 30
            while time.monotonic() < deadline:
                session_id = page.evaluate(
                    "() => { const s = window.app?._agentState?.harness?.state?.createdSessions;"
                    " if (!s || !s.size) return null;"
                    " const first = s.keys().next();"
                    " return first.done ? null : first.value; }")
                if session_id:
                    break
                time.sleep(0.5)
            if not session_id:
                tail = page.locator("#agentTranscript").inner_text()[-800:]
                die(f"agent never created a (bound) session; transcript tail:\n{tail}")
            ok(f"agent created session {session_id[:8]}… (write-allowance binding materialized)")

            # 6a. #210 S2: the binding must be bound to the approved device's
            # pinned identity key — frozen at materialization time.
            binding = page.evaluate(
                """(dev) => {
                    const h = window.app?._agentState?.harness;
                    const s = h?.state?.createdSessions;
                    const b = s && s.size ? [...s.values()][0] : null;
                    const hosts = JSON.parse(localStorage.getItem('omt_known_hosts') || '{}');
                    const pin = hosts[dev];
                    return { binding: b || null, pinPubkey: pin ? pin.pubkey_raw_b64 : null };
                }""", device_id)
            if not binding or not binding.get("binding"):
                die("#210 S2: no write-allowance binding for the agent-created session")
            if binding["binding"].get("deviceId") != device_id:
                die("#210 S2: binding deviceId mismatch: "
                    f"{binding['binding'].get('deviceId')!r} != {device_id!r}")
            if binding["binding"].get("pubkeyB64") != binding.get("pinPubkey"):
                die("#210 S2: binding pubkey does not match the device pin")
            ok("#210 S2 binding frozen to the approved device pin")

            # 6b. js_run step asks once more (dangerous → "Allow once"),
            # then the sandbox result must appear in the transcript.
            try:
                click_permission("once", "js_run")
            except PwTimeout:
                die("permission modal never appeared for js_run")
            deadline = time.monotonic() + 30
            while time.monotonic() < deadline:
                # Tool result bodies live inside collapsed <details>; use
                # textContent so the assertion does not depend on their
                # current visual open/closed state.
                tool_results = page.locator("#agentTranscript .agent-tool-result").all_text_contents()
                if any('"count"' in result for result in tool_results):
                    break
                time.sleep(0.5)
            tool_results = page.locator("#agentTranscript .agent-tool-result").all_text_contents()
            if not any('"count"' in result for result in tool_results):
                die(f"js_run result missing from tool cards; tail:\n{page.locator('#agentTranscript').inner_text()[-600:]}")
            ok("js_run sandbox result reached the transcript")

            # 7. Goal completes; final text lands in the transcript.
            try:
                page.wait_for_function(
                    "() => window.app?._agentState?.harness?.goal?.status === 'done'"
                    " && document.getElementById('agentGoal')?.classList.contains('agent-goal-done')",
                    timeout=90000)
                ok("goal chip shows done")
            except PwTimeout:
                tail = page.locator("#agentTranscript").inner_text()[-800:]
                die(f"goal never completed; transcript tail:\n{tail}")

            # The content-only step 4 streams right after goal_complete — the
            # goal chip flips first, poll briefly for the final text.
            deadline = time.monotonic() + 30
            while time.monotonic() < deadline:
                if "E2E-AGENT-DONE" in page.locator("#agentTranscript").inner_text():
                    break
                time.sleep(0.5)
            final_text = page.locator("#agentTranscript").inner_text()
            if "E2E-AGENT-DONE" not in final_text:
                die("final assistant message missing E2E-AGENT-DONE marker")
            ok("final assistant message reached the transcript")

            # The first-turn title request is an independent no-tools request;
            # it must update the chat title without consuming the action script.
            deadline = time.monotonic() + 30
            while time.monotonic() < deadline:
                if AUTO_TITLE in page.locator("#agentChatTitle").inner_text():
                    break
                time.sleep(0.5)
            title = page.locator("#agentChatTitle").inner_text()
            if AUTO_TITLE not in title:
                die(f"auto title missing from #agentChatTitle: {title!r}")
            ok("automatic title updated the chat header")
            try:
                title_status = sess.get(f"{base}/agent-mock/__status", timeout=5)
                title_status.raise_for_status()
                stats = title_status.json()
            except Exception as e:
                die(f"could not inspect mock title request status: {e}")
            if stats.get("title_requests", 0) < 1 or stats.get("title_no_tools", 0) < 1:
                die(f"mock did not observe an independent no-tools title request: {stats}")
            if stats.get("title_with_tools", 0):
                die(f"title request unexpectedly carried tools: {stats}")
            ok("automatic title used a separate no-tools provider request")

            # The terminal_wait result must contain the matched marker in the
            # tool card itself; the PTY assertion below independently verifies
            # that the bytes really reached omts→omtc.
            tool_results = page.locator("#agentTranscript .agent-tool-result").all_text_contents()
            if not any(marker in result and '"matched":true' in result.replace(" ", "")
                       for result in tool_results):
                die(f"terminal_wait result missing matched marker; tool_results={tool_results}")
            if not any('"goal_complete":true' in result.replace(" ", "")
                       for result in tool_results):
                die(f"goal_complete tool result missing; tool_results={tool_results}")
            ok("final tool results include terminal_wait match and goal completion")

            # 8. The marker really landed in the PTY — the tools moved real
            #    bytes through omts→omtc (independent of the tool's own claim).
            if not wait_for_buffer_contains(page, session_id, marker, 20):
                buf_tail = read_xterm_buffer(page, session_id)[-400:]
                die(f"marker not in the agent-created session's PTY; buffer tail: {buf_tail!r}")
            ok(f"marker {marker} present in the agent-created session's PTY")

            # 9. Exercise the persisted chat-list controls through their real
            # buttons. The row is keyed by the agent chat id, while
            # `session_id` above is the terminal session created by a tool.
            def chat_row():
                return page.locator(
                    f'#agentSessionList .agent-session-row[data-session-id="{draft_id}"]'
                )

            chat_row().locator('.agent-session-actions > button.agent-session-action').nth(0).click()
            page.wait_for_function(
                "(id) => { const s = window.app?._agentState;"
                " const m = s?.sessions?.find((x) => x.id === id) || s?.sessionMeta;"
                " return !!(m && m.pinned); }",
                arg=draft_id,
                timeout=10000,
            )
            ok("chat list pin persisted")

            # (The old star/favorite action was replaced by the single pin per
            # product decision — agent_panel.js renders pin / rename / delete.)

            search = page.locator("#agentSessionSearch")
            search.fill(AUTO_TITLE)
            page.wait_for_function(
                "() => document.querySelectorAll('#agentSessionList .agent-session-row').length === 1",
                timeout=10000,
            )
            search.fill("__agent_e2e_no_matching_chat__")
            page.wait_for_function(
                "() => document.querySelectorAll('#agentSessionList .agent-session-row').length === 0",
                timeout=10000,
            )
            search.fill("")
            page.wait_for_function(
                "() => document.querySelectorAll('#agentSessionList .agent-session-row').length === 1",
                timeout=10000,
            )
            ok("chat list search filters and restores the session")

            manual_title = "E2E manual title"
            # Select by the literal glyph (pin / rename '⋯' / delete '×'):
            # positional indexes drifted when the favorite button was
            # removed and nth(2) started opening the DELETE confirm modal.
            chat_row().locator(
                '.agent-session-actions > button.agent-session-action',
                has_text='⋯',
            ).click()
            page.wait_for_selector(".agent-modal:visible", state="visible", timeout=10000)
            rename_modal = page.locator(".agent-modal:visible").last
            rename_input = rename_modal.locator("input.agent-text-input")
            rename_input.fill(manual_title)
            rename_modal.locator(".agent-modal-row > button.modal-btn.primary").click()
            page.wait_for_function(
                "(v) => { const s = window.app?._agentState;"
                " const m = s?.sessions?.find((x) => x.id === v.id) || s?.sessionMeta;"
                " return !!(m && m.title === v.title && m.title_source === 'manual'"
                " && document.getElementById('agentChatTitle')?.textContent === v.title); }",
                arg={"id": draft_id, "title": manual_title},
                timeout=10000,
            )
            # A title request can finish after the rename callback. Give that
            # independent request time to settle and ensure it cannot overwrite
            # an explicit manual title.
            time.sleep(1)
            if page.locator("#agentChatTitle").inner_text() != manual_title:
                die("automatic title overwrote the manual chat title")
            ok("manual chat title remains authoritative")

            # 10. Reload the browser and reopen the saved chat. This validates
            # IndexedDB event replay plus metadata flags/title restoration.
            page.reload(wait_until="domcontentloaded", timeout=15000)
            page.wait_for_function(
                "() => window.app && document.readyState !== 'loading'",
                timeout=20000,
            )
            try:
                page.wait_for_selector("#loginUsername", state="visible", timeout=2000)
                page.fill("#loginUsername", "admin")
                page.fill("#loginPassword", admin_pw)
                page.click("#loginSubmitBtn")
                page.wait_for_function(
                    "() => document.getElementById('loginView')?.style.display === 'none'",
                    timeout=10000,
                )
            except PwTimeout:
                pass
            unlock_visible = page.evaluate(
                "() => { const el = document.getElementById('unlockView');"
                " if (!el) return false; const st = getComputedStyle(el);"
                " return st.display !== 'none' && st.visibility !== 'hidden' && el.offsetWidth > 0; }"
            )
            if unlock_visible:
                page.fill("#unlockPassword", admin_pw)
                page.click("#unlockBtn")
                try:
                    page.wait_for_function(
                        "() => document.getElementById('terminalView')?.style.display === 'flex'",
                        timeout=8000,
                    )
                except PwTimeout:
                    page.evaluate("() => window.app.showTerminal()")
            page.click("#viewTabAgent")
            page.wait_for_selector("#agentChatMain", state="visible", timeout=10000)
            page.wait_for_function(
                "(id) => [...document.querySelectorAll('#agentSessionList .agent-session-row')]"
                ".some((row) => row.dataset.sessionId === id)",
                arg=draft_id,
                timeout=20000,
            )
            page.locator(
                f'#agentSessionList .agent-session-row[data-session-id="{draft_id}"] .agent-session-open'
            ).click()
            page.wait_for_function(
                "(v) => { const s = window.app?._agentState;"
                " const m = s?.sessions?.find((x) => x.id === v.id) || s?.sessionMeta;"
                " const h = s?.harness;"
                " return !!(s && s.sessionId === v.id && m && m.title === v.title"
                " && m.title_source === 'manual' && m.pinned"
                " && h?.goal?.status === 'done'"
                " && document.getElementById('agentChatTitle')?.textContent === v.title"
                " && document.getElementById('agentTranscript')?.innerText.includes(v.marker)); }",
                arg={"id": draft_id, "title": manual_title, "marker": marker},
                timeout=30000,
            )
            if page.locator("#agentTranscript .agent-tool-result").count() < 1:
                die("reloaded chat did not restore tool results")
            if chat_row().locator('.agent-session-actions > button.agent-session-action').nth(0).get_attribute("aria-pressed") != "true":
                die("reloaded chat lost pin state")
            ok("refresh restored title, flags, goal state, transcript and tool results")

            # 11. Capture the completed Agent UI at desktop/mobile sizes in
            # both themes. Theme switching goes through the real menu control;
            # the header is hidden while Agent mode owns the viewport.
            screenshot_dir = os.path.expanduser("~/tmp/agent-mode")
            os.makedirs(screenshot_dir, exist_ok=True)

            def leave_agent_view():
                if page.evaluate("() => document.body.classList.contains('agent-mode')"):
                    page.locator("#agentBackBtn").click()
                    page.wait_for_function(
                        "() => !document.body.classList.contains('agent-mode')",
                        timeout=10000,
                    )

            def enter_agent_view():
                if not page.evaluate("() => document.body.classList.contains('agent-mode')"):
                    page.locator("#viewTabAgent").click()
                page.wait_for_selector("#agentChatMain", state="visible", timeout=10000)

            def set_theme(pref):
                order = ("system", "dark", "light")
                leave_agent_view()
                current = page.evaluate("() => localStorage.getItem('theme') || 'system'")
                if current not in order:
                    current = "system"
                steps = (order.index(pref) - order.index(current)) % len(order)
                for _ in range(steps):
                    page.locator('[data-act="toggle-menu"]').click()
                    page.locator('#headerMenu [data-act="cycle-theme"]').click()
                    page.wait_for_function(
                        "(v) => localStorage.getItem('theme') === v",
                        arg=order[(order.index(current) + 1) % len(order)],
                        timeout=5000,
                    )
                    current = order[(order.index(current) + 1) % len(order)]
                page.wait_for_function(
                    "(v) => localStorage.getItem('theme') === v"
                    " && document.body.classList.contains('theme-light') === (v === 'light')",
                    arg=pref,
                    timeout=5000,
                )
                enter_agent_view()

            def wait_for_mobile_layout():
                # Resizing from desktop changes the sidebar transform and its
                # CSS transition can still be running when the viewport is
                # ready. Wait for the panel to be fully off-screen, then make
                # sure the chat and composer stayed inside the viewport.
                page.wait_for_function(
                    """() => {
                        const sidebar = document.getElementById('agentSessionSidebar');
                        const chat = document.getElementById('agentChatMain');
                        const composer = document.querySelector('#agentChatMain .agent-composer');
                        const input = document.getElementById('agentInput');
                        if (!sidebar || !chat || !composer || !input) return false;
                        const fullyHidden = sidebar.getBoundingClientRect().right <= 0;
                        const inside = (el) => {
                            const r = el.getBoundingClientRect();
                            return r.width > 0 && r.height > 0
                                && r.left >= 0 && r.right <= window.innerWidth
                                && r.top >= 0 && r.bottom <= window.innerHeight;
                        };
                        return fullyHidden && inside(chat) && inside(composer) && inside(input);
                    }""",
                    timeout=5000,
                )

            page.set_viewport_size({"width": 1440, "height": 900})
            set_theme("dark")
            page.screenshot(path=os.path.join(screenshot_dir, "agent-desktop-dark.png"))
            set_theme("light")
            page.screenshot(path=os.path.join(screenshot_dir, "agent-desktop-light.png"))
            page.set_viewport_size({"width": 390, "height": 844})
            leave_agent_view()
            # This page booted at desktop size; isMobile is set once at boot.
            # Match a phone startup before exercising the real drawer button.
            page.evaluate("() => { app.isMobile = true; if (!app.sidebarCollapsed) app.toggleSidebar(); }")
            page.locator('#header [data-act="toggle-sidebar"]').click()
            page.wait_for_selector('#sidebar', state='visible')
            enter_agent_view()
            page.wait_for_selector('#agentInput', state='visible')
            leave_agent_view()
            page.wait_for_selector('#sidebar', state='visible')
            if page.locator('#terminalArea').is_visible():
                die('returning from Agent did not restore the mobile session list')
            enter_agent_view()
            wait_for_mobile_layout()
            page.screenshot(path=os.path.join(screenshot_dir, "agent-mobile-light.png"))
            set_theme("dark")
            wait_for_mobile_layout()
            page.screenshot(path=os.path.join(screenshot_dir, "agent-mobile-dark.png"))
            page.set_viewport_size({"width": 1440, "height": 900})
            ok(f"desktop/mobile dark/light screenshots saved under {screenshot_dir}")

            browser.close()
    finally:
        # Cleanup: delete the PTY session via REST, stop the mock.
        if session_id:
            try:
                sess.delete(f"{base}/api/v1/terminal/sessions/{session_id}")
            except Exception as e:
                print(f"    (warning) session cleanup failed: {e}")
        stop_mock(env, run_dir)

    print("\ne2e agent: loop + tools + /goal verified end-to-end")


if __name__ == "__main__":
    main()
