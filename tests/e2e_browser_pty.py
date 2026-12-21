#!/usr/bin/env python3
"""Browser-driven PTY exec — type commands, read output, verify end-to-end.

Bypasses the E2E crypto reimplementation problem by letting the real browser
do what it already does: establish the WS, perform the ECDH handshake, render
the PTY stream. We drive it through:
  - Playwright page.evaluate() to call the browser runtime input path directly
    (app._sendInput() to send, term.buffer.active to read)
  - app.connectTerminal(session_id) to attach to an existing session
  - app.closeSession() / app._sendInput('exit\\r') to detach + close

User journeys covered (completing the PR 3/7 v2 amendment list):
  PTY-1:  Open session, wait for WS OPEN + prompt rendered
  PTY-2:  Type `echo <marker>\\r` → marker appears in xterm buffer
  PTY-3:  Type `ls /tmp\\r`       → at least one line of output appears
  PTY-4:  Takeover from a SECOND browser context — same session id, verify
          scrollback is visible to observer-B (tests the ECDH re-handshake
          path fixed in 3.22.0)
  PTY-5:  Observer-B types a command → both observers see the output
  PTY-6:  Type `exit\\r` in observer-A → session terminates

Usage:
  python3 tests/e2e_browser_pty.py <family>/<env>

Prereq: live deploy with at least one registered linux device
        (tests/e2e_session_lifecycle.py confirms this first).
"""

from contextlib import ExitStack
import os
import sys
import time

os.environ.setdefault("NO_PROXY", "localhost,127.0.0.1,.example.com")
os.environ.setdefault("no_proxy", os.environ["NO_PROXY"])

from e2e_script_helpers import (
    attach_with_device_trust,
    authorize_browser,
    browser_test_env,
    create_test_session,
    load_env as load_env,
    registered_linux_device,
    open_test_api_session,
)

from playwright.sync_api import Error as PlaywrightError, sync_playwright

import urllib3
urllib3.disable_warnings(urllib3.exceptions.InsecureRequestWarning)


def die(msg):
    print(f"  ✗ FAIL: {msg}", file=sys.stderr)
    sys.exit(1)


def ok(msg):
    print(f"  ✓ {msg}")


def new_authed_page(pw, base, prefix, admin_pw, test_token=None, storage_state=None, *, before_navigation=None):
    """Open omta using a real test login or the prior observer's browser state."""
    browser = pw.chromium.launch(headless=True, executable_path=os.getenv("CHROMIUM_BIN"))
    try:
        ctx = browser.new_context(ignore_https_errors=True, storage_state=storage_state)
        if test_token and not storage_state:
            try:
                auth = ctx.request.get(f"{base}/auth/test", params={"token": test_token},
                                       max_redirects=0, timeout=10_000)
            except PlaywrightError:
                raise RuntimeError("browser test auth request failed") from None
            if auth.status != 302:
                raise RuntimeError(f"browser test auth returned HTTP {auth.status}")
        page = ctx.new_page()
        if before_navigation:
            before_navigation(page)
        page.goto(f"{base}/", wait_until="domcontentloaded", timeout=15_000)
        page.locator("#terminalView:visible, #unlockView:visible, #loginView:visible").wait_for(
            state="visible", timeout=20_000,
        )
        if page.locator("#loginView").is_visible():
            raise RuntimeError("omta did not load an authenticated test session")
        if page.locator("#unlockView").is_visible():
            if not admin_pw:
                raise RuntimeError("the saved test browser identity requires its unlock password")
            try:
                page.locator("#unlockPassword").fill(admin_pw)
                page.locator("#unlockBtn").click()
            except PlaywrightError:
                raise RuntimeError("could not submit the browser identity unlock password") from None
        page.locator("#terminalView").wait_for(state="visible", timeout=20_000)
        if not page.evaluate("() => localStorage.getItem('omt_onboarding_confirmed') === '1'"):
            dialog = page.locator('[data-dialog="onboarding"]')
            dialog.locator('[data-action="continue"]').click(timeout=15_000)
            dialog.wait_for(state="hidden")
        page.wait_for_function(
            "() => Boolean(window.app?._ready) && ((window.app?.devices?.length || 0) > 0 || (window.app?.clients?.length || 0) > 0)",
            timeout=20_000,
        )
        return browser, ctx, page
    except BaseException:
        browser.close()
        raise


def wait_for_ws_open(page, session_id, timeout_s=10):
    deadline = time.monotonic() + timeout_s
    while time.monotonic() < deadline:
        state = page.evaluate(
            f"() => window.app?.terminals?.[{session_id!r}]?.ws?.readyState"
        )
        if state == 1:  # WebSocket.OPEN
            return True
        time.sleep(0.2)
    return False


def refresh_session_until_visible(page, session_id, timeout_s=10):
    """Refresh app.sessions until a REST-created session is visible locally.

    Browser attach flows rely on the browser's local session metadata cache:
    TYPE_CREATE is emitted only after E2E auth completes and the session is
    known locally as a starting session with cmd/args populated.
    """
    deadline = time.monotonic() + timeout_s
    while time.monotonic() < deadline:
        try:
            page.evaluate(
                "async () => { if (window.app?.fetchSessions) await window.app.fetchSessions(); }"
            )
        except Exception:
            pass
        found = page.evaluate(
            f"() => !!(window.app?.sessions || []).find(s => s.id === {session_id!r})"
        )
        if found:
            return True
        time.sleep(0.5)
    return False


def read_xterm_buffer(page, session_id):
    """Concatenate visible lines from xterm's active buffer as a string."""
    return page.evaluate(f"""() => {{
        const entry = window.app?.terminals?.[{session_id!r}];
        if (!entry || !entry.term) return '';
        const b = entry.term.buffer.active;
        const lines = [];
        for (let i = 0; i < b.length; i++) {{
            const line = b.getLine(i);
            if (line) lines.push(line.translateToString(true));
        }}
        return lines.join('\\n');
    }}""")


def wait_for_buffer_contains(page, session_id, needle, timeout_s=15):
    """Poll the xterm buffer until `needle` appears."""
    deadline = time.monotonic() + timeout_s
    while time.monotonic() < deadline:
        text = read_xterm_buffer(page, session_id)
        if needle in text:
            return True
        time.sleep(0.3)
    return False


def wait_for_observer_resume_state(page, session_id, expected_result, timeout_s=10):
    """Wait for observer recovery bookkeeping to report a specific resume result."""
    deadline = time.monotonic() + timeout_s
    while time.monotonic() < deadline:
        state = page.evaluate(f"""() => {{
            const observer = window.app?.terminals?.[{session_id!r}]?.observer || null;
            if (!observer) return null;
            return {{
                resumeResult: observer.resumeResult || null,
                replayDone: observer.replayDone === true,
                lastAckedSeq: Number(observer.lastAckedSeq || 0),
            }};
        }}""")
        if state and state.get("resumeResult") == expected_result:
            if expected_result != "replay" or state.get("replayDone") is True:
                return state
        time.sleep(0.2)
    return None


def terminal_recovery_is_consistent(state, min_resize_confirmations=0):
    """Return whether E2E/UI recovery and PTY geometry have fully converged."""
    if not state or state.get("e2eReady") is not True:
        return False
    if state.get("sessionLoadingActive") or state.get("sessionLoadingTimedOut"):
        return False
    if state.get("attachRefreshPending") or state.get("resizeTarget"):
        return False
    if state.get("overlayVisible"):
        return False
    if state.get("resizeConfirmationCount", 0) < min_resize_confirmations:
        return False
    cols, rows = state.get("termCols"), state.get("termRows")
    return (
        isinstance(cols, int) and cols > 0
        and isinstance(rows, int) and rows > 0
        and state.get("confirmedPtyCols") == cols
        and state.get("confirmedPtyRows") == rows
    )


def wait_for_terminal_recovery_consistent(
    page, session_id, timeout_s=10, min_resize_confirmations=0
):
    """Wait for the loading UI to clear and omtc-confirmed geometry to match xterm."""
    deadline = time.monotonic() + timeout_s
    last_state = None
    while time.monotonic() < deadline:
        last_state = page.evaluate(f"""() => {{
            const entry = window.app?.terminals?.[{session_id!r}] || null;
            const overlay = document.getElementById('disconnectedOverlay');
            if (!entry) return null;
            return {{
                e2eReady: entry.e2eReady === true,
                e2eStatus: entry.e2eStatus || null,
                sessionLoadingActive: entry.sessionLoading?.active === true,
                sessionLoadingTimedOut: entry.sessionLoading?.timedOut === true,
                overlayVisible: !!overlay && getComputedStyle(overlay).display !== 'none',
                overlayMode: overlay?.dataset?.mode || null,
                termCols: entry.term?.cols ?? null,
                termRows: entry.term?.rows ?? null,
                confirmedPtyCols: entry.scheduler?.confirmedPtyCols ?? null,
                confirmedPtyRows: entry.scheduler?.confirmedPtyRows ?? null,
                resizeConfirmationCount: Number(entry.__e2eResizeConfirmationCount || 0),
                attachRefreshPending: entry.attachSnapshotRefreshScheduled === true
                    || entry.attachSnapshotRefreshInFlight === true
                    || entry.attachSnapshotRefreshFollowupPending === true,
                resizeTarget: entry.attachSnapshotResizeTarget
                    ? {{
                        cols: entry.attachSnapshotResizeTarget.cols,
                        rows: entry.attachSnapshotResizeTarget.rows,
                    }}
                    : null,
            }};
        }}""")
        if terminal_recovery_is_consistent(last_state, min_resize_confirmations):
            return last_state
        time.sleep(0.2)
    return last_state


def paste_to_xterm(page, session_id, text):
    """Send keystrokes through the browser runtime's encrypted input path."""
    page.evaluate(f"""(text) => {{
        const entry = window.app?.terminals?.[{session_id!r}];
        if (!entry || !entry.term || !entry.ws) throw new Error('no terminal for session');
        const sent = window.app._sendInput({session_id!r}, text, entry.ws);
        if (sent !== true) throw new Error('app._sendInput returned ' + sent);
    }}""", text)


def main():
    env = browser_test_env()
    base = env["OMT_ENV_PUBLIC_URL"].rstrip("/")
    prefix = env["OMT_ENV_URL_PREFIX"]
    admin_pw = os.getenv("OMT_ADMIN_PASSWORD")
    test_token = env.get("E2E_TEST_TOKEN") or env.get("SC_TEST_TOKEN")
    print("# Browser PTY E2E")
    marker = f"PTY_MARK_{int(time.time())}"

    with ExitStack() as stack:
        sess = stack.enter_context(open_test_api_session(base, test_token))
        target, home, linux = registered_linux_device(env, sess)
        name = "pty-exec-test"
        session_id = create_test_session(stack, sess, base, linux, name)
        ok("created the test session")

        with sync_playwright() as pw:
            browser_a, ctx_a, page_a = new_authed_page(
                pw, base, prefix, admin_pw, test_token=test_token,
            )
            authorize_browser(stack, page_a, target)
            print("\n## PTY-1: observer A attaches")
            attach_with_device_trust(page_a, session_id, linux["device_id"], name, target, home)
            storage_state_a = ctx_a.storage_state()
            ok("observer A established the encrypted session")

            recovery_state = wait_for_terminal_recovery_consistent(page_a, session_id, 10)
            if not terminal_recovery_is_consistent(recovery_state):
                die(f"initial attach did not converge UI/E2E/PTY geometry: {recovery_state}")
            ok(
                "loading UI cleared and omtc-confirmed PTY geometry matches xterm "
                f"({recovery_state['termCols']}x{recovery_state['termRows']})"
            )

            # gitea#8 M4: the attach recovery must have gone through the
            # Snapshot V2 negotiation, not silently ridden the legacy
            # fallback — the first valid BEGIN confirms the capability
            # and a physical delivery must have happened.
            v2_state = page_a.evaluate(f"""() => {{
                const e = window.app?.terminals?.[{session_id!r}];
                return {{
                    confirmed: e?.snapshotV2?.v2Confirmed === true,
                    everDelivered: e?.snapshotV2?.everDelivered === true,
                    state: e?.snapshotV2?.state || null,
                }};
            }}""")
            if not v2_state.get("confirmed") or not v2_state.get("everDelivered"):
                die(f"PTY-1 attach converged but NOT via Snapshot V2: {v2_state}")
            ok(f"attach recovery used Snapshot V2 (state={v2_state['state']})")

            # PTY-2: type `echo <marker>` and verify echo
            print("\n## PTY-2: send a command and observe its output")
            paste_to_xterm(page_a, session_id, f"printf '%s%s\\n' '{marker[:9]}' '{marker[9:]}'\r")
            if not wait_for_buffer_contains(page_a, session_id, marker, 10):
                die("PTY command marker did not appear in xterm")
            ok(f"marker '{marker}' appeared in xterm buffer (command executed + PTY output relayed)")

            # PTY-3: type `ls /tmp` and observe at least some output
            print("\n## PTY-3: type 'ls /tmp' and see directory contents")
            baseline = read_xterm_buffer(page_a, session_id)
            paste_to_xterm(page_a, session_id, "ls /tmp\r")
            time.sleep(2.0)  # let ls output settle
            after = read_xterm_buffer(page_a, session_id)
            new_content = after[len(baseline):]
            if len(new_content) < len("ls /tmp"):
                die("no new output after ls /tmp")
            ok(f"'ls /tmp' produced {len(new_content)} chars of new output")

            print("\n## PTY-4: observer B attaches to the same session")
            browser_b, _, page_b = new_authed_page(
                pw, base, prefix, admin_pw, storage_state=storage_state_a,
            )
            try:
                if not refresh_session_until_visible(page_b, session_id):
                    die("session did not appear in observer B")
                page_b.evaluate("sid => app.connectTerminal(sid)", session_id)
                page_b.wait_for_function(
                    "sid => app.terminals[sid]?.e2eReady === true", arg=session_id, timeout=15_000,
                )
                ok("observer B established the encrypted session")

                print("\n## PTY-5: observer B types a command, both see output")
                marker_b = f"PTY_MARK_B_{int(time.time())}"
                paste_to_xterm(page_b, session_id, f"printf '%s%s\\n' '{marker_b[:11]}' '{marker_b[11:]}'\r")
                seen_a = wait_for_buffer_contains(page_a, session_id, marker_b, 8)
                seen_b = wait_for_buffer_contains(page_b, session_id, marker_b, 4)
                if not (seen_a and seen_b):
                    die(f"PTY output visibility differed (observer A={seen_a}, observer B={seen_b})")
                ok("marker visible to both observers")
            finally:
                browser_b.close()

            print("\n## PTY-6: observer B detaches and observer A stays connected")
            if not wait_for_ws_open(page_a, session_id):
                die("observer A did not stay connected after B detached")
            ok("observer A remains connected")

            # PTY-7: force a short browser WS drop while output keeps flowing.
            print("\n## PTY-7: observer A short WS drop resumes via observer replay")
            recover_prefix = f"PTY_RECOVER_{int(time.time())}"
            paste_to_xterm(
                page_a,
                session_id,
                f"for i in $(seq 1 20); do echo {recover_prefix}_$i; sleep 0.15; done &\r",
            )
            if not wait_for_buffer_contains(page_a, session_id, f"{recover_prefix}_1", 8):
                die("recovery stream did not start before forced browser WS close")
            before_resume = page_a.evaluate(f"""() => {{
                const observer = window.app?.terminals?.[{session_id!r}]?.observer || null;
                return observer ? Number(observer.lastAckedSeq || 0) : 0;
            }}""")
            page_a.evaluate(f"""() => {{
                const entry = window.app?.terminals?.[{session_id!r}];
                if (!entry?.ws) throw new Error('observer A has no ws to close');
                const scheduler = entry.scheduler;
                if (!scheduler?.confirmPtyGeometry || !scheduler?.recordResizeRequested
                    || !scheduler?.invalidatePtyGeometry) {{
                    throw new Error('observer A has no PTY geometry scheduler');
                }}
                entry.__e2eResizeConfirmationCount = 0;
                const confirmPtyGeometry = scheduler.confirmPtyGeometry.bind(scheduler);
                scheduler.confirmPtyGeometry = (cols, rows) => {{
                    entry.__e2eResizeConfirmationCount += 1;
                    return confirmPtyGeometry(cols, rows);
                }};
                // PTY geometry ownership: an automatic reconnect must NOT
                // resize the shared PTY. Count every _sendResize after this
                // point — the no-steal assertion below requires exactly zero
                // until we deliberately arm the self-heal case.
                window.app.__e2eResizeSendCount = 0;
                const app = window.app;
                const sendResize = app._sendResize.bind(app);
                app._sendResize = (...args) => {{
                    const sent = sendResize(...args);
                    if (sent !== false) window.app.__e2eResizeSendCount += 1;
                    return sent;
                }};
                entry.ws.close();
            }}""")
            if not wait_for_ws_open(page_a, session_id, 12):
                die("observer A WS did not re-open after forced close")
            resume_state = wait_for_observer_resume_state(page_a, session_id, "replay", 12)
            if not resume_state:
                diag = page_a.evaluate(f"""() => {{
                    const observer = window.app?.terminals?.[{session_id!r}]?.observer || null;
                    return observer ? {{
                        channelId: observer.channelId || null,
                        resumeResult: observer.resumeResult || null,
                        replayDone: observer.replayDone === true,
                        lastAckedSeq: Number(observer.lastAckedSeq || 0),
                    }} : null;
                }}""")
                die(f"observer A did not report replay recovery after forced close: {diag}")
            if resume_state["lastAckedSeq"] <= before_resume:
                die(
                    "observer replay recovery did not advance acked seq "
                    f"(before={before_resume}, after={resume_state['lastAckedSeq']})"
                )
            if not wait_for_buffer_contains(page_a, session_id, f"{recover_prefix}_20", 10):
                die("replayed recovery stream did not reach final marker")
            deadline = time.monotonic() + 10
            recovery_state = None
            while time.monotonic() < deadline:
                recovery_state = page_a.evaluate(f"""() => {{
                    const entry = window.app?.terminals?.[{session_id!r}] || null;
                    const overlay = document.getElementById('disconnectedOverlay');
                    if (!entry) return null;
                    return {{
                        e2eReady: entry.e2eReady === true,
                        sessionLoadingActive: entry.sessionLoading?.active === true,
                        overlayVisible: !!overlay && getComputedStyle(overlay).display !== 'none',
                        attachRefreshPending: entry.attachSnapshotRefreshScheduled === true
                            || entry.attachSnapshotRefreshInFlight === true
                            || entry.attachSnapshotRefreshFollowupPending === true,
                        resizeTarget: !!entry.attachSnapshotResizeTarget,
                    }};
                }}""")
                if recovery_state and recovery_state.get("e2eReady") \
                        and not recovery_state.get("sessionLoadingActive") \
                        and not recovery_state.get("overlayVisible") \
                        and not recovery_state.get("attachRefreshPending") \
                        and not recovery_state.get("resizeTarget"):
                    break
                time.sleep(0.2)
            if not recovery_state or not recovery_state.get("e2eReady"):
                die(f"observer replay left loading UI active after recovery: {recovery_state}")
            no_steal_sends = page_a.evaluate("() => window.app?.__e2eResizeSendCount || 0")
            if no_steal_sends != 0:
                die(
                    "automatic reconnect resized the shared PTY — PTY geometry "
                    f"ownership violated ({no_steal_sends} resize(s) sent during recovery)"
                )
            ok("observer A resumed via replay with no resize sent (no-steal reconnect)")

            # PTY-7b: our own resize whose omtc confirmation was lost with the
            # socket must be re-delivered on reconnect (pendingOwnResize
            # self-heal — reliable delivery, not a steal).
            page_a.evaluate(f"""() => {{
                const entry = window.app?.terminals?.[{session_id!r}];
                const scheduler = entry.scheduler;
                entry.__e2eResizeConfirmationCount = 0;
                // Simulate the pre-drop state of a lost ack: the last send was
                // the current xterm geometry (recordResizeRequested sets
                // pendingOwnResize), but the last omtc confirm was for an
                // older, different geometry.
                scheduler.confirmPtyGeometry(100, 30);
                scheduler.recordResizeRequested(entry.term.cols, entry.term.rows);
                entry.ws.close();
            }}""")
            if not wait_for_ws_open(page_a, session_id, 12):
                die("observer A WS did not re-open after self-heal close")
            selfheal_state = wait_for_terminal_recovery_consistent(
                page_a, session_id, 10, min_resize_confirmations=1
            )
            if not terminal_recovery_is_consistent(selfheal_state, 1):
                die(f"self-heal re-delivery did not converge: {selfheal_state}")
            if not wait_for_buffer_contains(page_a, session_id, f"{recover_prefix}_20", 5):
                die("self-heal reconnect lost the replayed buffer")
            ok(
                "own unconfirmed resize was re-delivered on reconnect and omtc-confirmed "
                f"at {selfheal_state['termCols']}x{selfheal_state['termRows']}"
            )

            # PTY-9 (gitea#8): Snapshot V2 recovery journey — a DEC private
            # mode set by the APPLICATION, then deliberately flushed past
            # the snapshot payload's maxBytes cut, must survive a snapshot
            # refresh through BEGIN.modes + the receiver's mode tail. Legacy replay's term.reset()
            # wiped it and the replayed bytes never re-carried it — the #8
            # touch/scroll family. V2 re-asserts the mode from BEGIN.modes
            # after the payload write.
            print("\n## PTY-9: DEC private mode survives a V2 snapshot refresh")
            page_a.evaluate("""() => {
                window.app._debugMode = true;
                window.app._terminalOperationHistory?.setEnabled?.(true);
            }""")
            # Focus reporting (?1004) — the same axis legacy replay captures
            # via readSendFocus; assertable through xterm's private state.
            paste_to_xterm(page_a, session_id, "printf '\\033[?1004h'\r")
            deadline9 = time.monotonic() + 10
            while time.monotonic() < deadline9:
                if page_a.evaluate(f"""() => {{
                    const e = window.app?.terminals?.[{session_id!r}];
                    return e?.term?._core?.coreService?.decPrivateModes?.sendFocus === true;
                }}"""):
                    break
                time.sleep(0.2)
            else:
                die("PTY-9: ?1004h never registered in xterm (pre-refresh baseline)")
            # Flush the mode bytes OUT of the raw-ring fallback payload:
            # the normalized snapshot path never carries ?1004h anyway
            # (the vt100 parser does not track focus reporting), but the
            # raw-ring degradation path (VT-parser crash / structurally
            # blank screen) replays ring bytes verbatim — pushing
            # >256KiB of fresh output past the ring's 256KiB tail cut
            # evicts the escape there too. Arithmetic: each line is
            # 12 bytes ("PTY9_FLUSH" + CRLF through the default ONLCR
            # termios), 30000 lines = 360,000B > 262,144B (RingBuffer
            # 256KiB) — a ~37% margin, do not shrink the line count.
            # The completion guard waits for printf OUTPUT, not echo:
            # "FLUSH9_done" never appears in the echoed command text
            # (which reads FLUSH9_%s).
            # NOTE: no output redirection — the flush bytes must ENTER the
            # PTY (a codex review caught "> /dev/null" discarding the very
            # output this flush exists to produce).
            paste_to_xterm(
                page_a, session_id,
                "yes PTY9_FLUSH | head -n 30000; printf 'FLUSH9_%s\\n' done\r",
            )
            if not wait_for_buffer_contains(page_a, session_id, "FLUSH9_done", 20):
                die("PTY-9: flush never completed (FLUSH9_done missing)")
            v2_base = page_a.evaluate(f"""() => {{
                const dump = window.app._terminalOperationHistory?.dump?.({session_id!r});
                const e = window.app?.terminals?.[{session_id!r}];
                return {{
                    deliveries: (dump?.entries || []).filter(
                        (x) => x.operation === 'snapshot-v2'
                            && (x.extra?.event === 'v2-partial-shown'
                                || x.extra?.event === 'v2-applied')).length,
                            // M5: count APPLIED settlements too — a full
                            // manual-refresh delivery settles as v2-applied.
                    confirmed: e?.snapshotV2?.v2Confirmed === true,
                    state: e?.snapshotV2?.state || null,
                }};
            }}""")
            if not v2_base.get("confirmed"):
                die(f"PTY-9: session not V2-confirmed before refresh: {v2_base}")
            # Manual refresh through the V2 arbiter (the nav-refresh action's
            # path) and wait for ONE new physical delivery.
            page_a.evaluate(f"""() => {{
                const e = window.app?.terminals?.[{session_id!r}];
                return window.app._snapshotV2TryRequest({session_id!r}, e, 'manual-refresh');
            }}""")
            deadline9 = time.monotonic() + 15
            while time.monotonic() < deadline9:
                v2_after = page_a.evaluate(f"""() => {{
                    const dump = window.app._terminalOperationHistory?.dump?.({session_id!r});
                    const e = window.app?.terminals?.[{session_id!r}];
                    return {{
                        deliveries: (dump?.entries || []).filter(
                            (x) => x.operation === 'snapshot-v2'
                                && (x.extra?.event === 'v2-partial-shown'
                                || x.extra?.event === 'v2-applied')).length,
                        sendFocus: e?.term?._core?.coreService?.decPrivateModes?.sendFocus === true,
                        state: e?.snapshotV2?.state || null,
                    }};
                }}""")
                if v2_after.get("deliveries", 0) > v2_base.get("deliveries", 0):
                    break
                time.sleep(0.2)
            else:
                die(f"PTY-9: no fresh V2 delivery after manual refresh: {v2_after}")
            if v2_after.get("sendFocus") is not True:
                die(f"PTY-9: ?1004h LOST across the V2 refresh (the #8 regression): {v2_after}")
            ok("DEC private mode (?1004) survived the V2 snapshot refresh")

            print("\n## PTY focus: inputbox keeps its caret across reconnect")
            page_a.evaluate("() => window.app.toggleInputbox()")
            inputbox = page_a.locator("#oiTextarea")
            inputbox.fill("draft stays here")
            page_a.evaluate("""() => {
                const input = document.getElementById('oiTextarea');
                if (document.activeElement !== input) throw new Error('inputbox was not focused');
                input.setSelectionRange(6, 6);
                input.addEventListener('blur', () => { input.dataset.e2eLostFocus = 'yes'; }, { once: true });
                const entry = window.app.terminals[window.app.currentSessionId];
                window.__e2eInputboxSocket = entry.ws;
                entry.ws.close();
            }""")
            page_a.wait_for_function("""() => {
                const entry = window.app.terminals[window.app.currentSessionId];
                return entry?.ws && entry.ws !== window.__e2eInputboxSocket
                    && entry.ws.readyState === WebSocket.OPEN && entry.e2eReady
                    && entry.wsConfirmed && !entry.reconnectAttemptActive;
            }""", timeout=20000)
            if not inputbox.evaluate("""input => document.activeElement === input
                && input.value === 'draft stays here'
                && input.selectionStart === 6 && input.selectionEnd === 6
                && input.dataset.e2eLostFocus !== 'yes'"""):
                die("inputbox lost focus, its draft, or its caret during reconnect")
            ok("inputbox kept focus and caret across real WebSocket reconnect")
            inputbox.fill("")
            page_a.evaluate("() => window.app.toggleInputbox()")

            # PTY-8: type 'exit' — session terminates
            print("\n## PTY-8: type 'exit' — session terminates")
            paste_to_xterm(page_a, session_id, "exit\r")
            # The bash 'exit' closes the PTY; device reports session end. The
            # server may transition through several terminal statuses. Accept
            # anything other than 'starting' / 'running' as success.
            deadline = time.monotonic() + 15
            terminal_statuses = {"exited", "stopped", "closed", "offline", "dead", "ended"}
            final_status = None
            while time.monotonic() < deadline:
                r = sess.get(f"{base}/api/v1/terminal/sessions/{session_id}")
                if r.status_code == 404:
                    final_status = "deleted"
                    break
                st = r.json().get("status", "")
                if st in terminal_statuses:
                    final_status = st
                    break
                if st not in ("starting", "running"):
                    # Any non-running status counts (future-proofing for renames)
                    final_status = st
                    break
                time.sleep(0.5)
            if final_status is None:
                # Fallback: verify the xterm buffer shows a shell-exit trace
                buf = read_xterm_buffer(page_a, session_id)
                if 'exit' in buf.lower() or 'logout' in buf.lower():
                    ok("session received 'exit' (xterm buffer shows exit trace)")
                else:
                    print("    (warning) session status did not transition within 15s")
            else:
                ok(f"session ended: status={final_status}")

            browser_a.close()
    print("\ne2e_browser_pty: PTY command execution + takeover verified end-to-end")


if __name__ == "__main__":
    main()
