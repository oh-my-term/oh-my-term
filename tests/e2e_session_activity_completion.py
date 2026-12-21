#!/usr/bin/env python3
"""Cross-device completed-work acknowledgement E2E.

Creates a real PTY, waits for output activity to become idle, opens a second
browser after completion, then verifies that reading it there clears the
marker in the first browser and in the shared omts state.
"""
from contextlib import ExitStack
import os
import sys
import time

import urllib3
from playwright.sync_api import sync_playwright, TimeoutError as PlaywrightTimeout

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from e2e_browser_pty import (  # noqa: E402
    new_authed_page,
    paste_to_xterm,
    wait_for_buffer_contains,
)
from e2e_script_helpers import (  # noqa: E402
    attach_with_device_trust,
    authorize_browser,
    browser_test_env,
    create_test_session,
    registered_linux_device,
    open_test_api_session,
)

urllib3.disable_warnings()


def die(message):
    print(f"FAIL: {message}")
    raise SystemExit(1)


def ok(message):
    print(f"  ✓ {message}")


def wait_until(probe, timeout, interval=0.25):
    deadline = time.monotonic() + timeout
    last = None
    while time.monotonic() < deadline:
        last = probe()
        if last:
            return last
        time.sleep(interval)
    return last


def api_session(http, base, session_id):
    response = http.get(f"{base}/api/v1/terminal/sessions/{session_id}")
    response.raise_for_status()
    return response.json()


def toggle_pending_via_context_menu(page, session_id):
    """Toggle the pending flag through the session context menu; return the label.

    The menu's click-away includes a window-level scroll listener, and a
    right-click can produce a stray sessionList scroll right after mouseup,
    which closes the freshly opened menu. So retry: reopen and click promptly
    until the item actually receives the click.
    """
    item = page.locator('#contextMenu .ctx-item[data-act="ctx-toggle-pending"]')
    for _ in range(6):
        page.locator(f'.session-item[data-session-id="{session_id}"]').click(
            button="right"
        )
        try:
            item.wait_for(state="visible", timeout=1500)
            label = item.inner_text().strip()
            item.click(timeout=1500)
            return label
        except PlaywrightTimeout:
            continue
    die("context menu never accepted the pending toggle click")


def browser_state(page, session_id):
    return page.evaluate(
        """sid => {
            const session = window.app?.sessions?.find(item => item.id === sid);
            const row = document.querySelector(`.session-item[data-session-id="${sid}"]`);
            return {
                active: session?.activity_active === true,
                unread: session?.activity_completed_unread === true,
                completedMarker: !!row?.querySelector('.session-activity-indicator.is-complete'),
                pending: session?.pending === true,
                pendingMarker: !!row?.querySelector('.session-pending-indicator'),
            };
        }""",
        session_id,
    )


def main():
    env = browser_test_env()
    base = env["OMT_ENV_PUBLIC_URL"].rstrip("/")
    admin_password = os.getenv("OMT_ADMIN_PASSWORD")
    token = env.get("E2E_TEST_TOKEN") or env.get("SC_TEST_TOKEN")
    marker = f"ACTIVITY_COMPLETE_{int(time.time())}"

    with ExitStack() as stack:
        http = stack.enter_context(open_test_api_session(base, token))
        target, home, linux = registered_linux_device(env, http)
        name = "activity-completion-cross-device"
        session_id = create_test_session(stack, http, base, linux, name)

        with sync_playwright() as playwright:
            browser_a, context_a, page_a = new_authed_page(
                playwright, base, env["OMT_ENV_URL_PREFIX"], admin_password, test_token=token,
            )
            authorize_browser(stack, page_a, target)
            attach_with_device_trust(page_a, session_id, linux["device_id"], name, target, home)

            # Output inside the default five-second input echo window is ignored.
            paste_to_xterm(page_a, session_id, f"sleep 6; printf '%s%s\\n' '{marker[:18]}' '{marker[18:]}'\r")
            if not wait_for_buffer_contains(page_a, session_id, marker, 10):
                die("real PTY output marker was not observed")
            ok("real PTY output reached browser A")

            active = wait_until(
                lambda: state
                if (state := api_session(http, base, session_id)).get("activity_active")
                else None,
                10,
            )
            if not active:
                die("omts never persisted activity_active=true")
            ok("omts persisted the active transition")

            completed = wait_until(
                lambda: (
                    state
                    if not state.get("activity_active")
                    and state.get("activity_completed_unread") is True
                    else None
                )
                if (state := api_session(http, base, session_id))
                else None,
                30,
                0.5,
            )
            if not completed:
                die("active session did not become completed-unread after idle")
            ok("idle transition became completed-unread in shared omts state")

            browser_b, _context_b, page_b = new_authed_page(
                playwright,
                base,
                env["OMT_ENV_URL_PREFIX"],
                admin_password,
                storage_state=context_a.storage_state(),
            )
            # A different viewport forces a real PTY geometry change on B's
            # attach (SIGWINCH redraw), which is exactly the viewer-echo case.
            page_b.set_viewport_size({"width": 900, "height": 600})
            page_b.evaluate("async () => { await window.app.fetchSessions(); }")
            if not wait_until(
                lambda: (
                    state
                    if state["unread"] and state["completedMarker"]
                    else None
                )
                if (state := browser_state(page_b, session_id))
                else None,
                10,
            ):
                die("browser B opened after completion without the completed marker")
            ok("a later-opened browser B received the completed marker")

            page_b.evaluate(
                """sid => document.querySelector(
                    `.session-item[data-session-id="${sid}"]`
                ).click()""",
                session_id,
            )
            cleared = wait_until(
                lambda: (
                    state
                    if state.get("activity_completed_unread") is False
                    else None
                )
                if (state := api_session(http, base, session_id))
                else None,
                10,
            )
            if not cleared:
                die("browser B click did not persist the read acknowledgement")
            ok("browser B click persisted the read acknowledgement")

            # Viewer-echo suppression guard: B's human attach asserted PTY
            # geometry (resize → SIGWINCH redraw) on an idle session. That
            # viewer-caused output must never promote activity, or every
            # session a user merely opens would fabricate a fresh
            # completed-work marker once the idle sweep fires.
            time.sleep(3)
            if api_session(http, base, session_id).get("activity_active"):
                die("attach alone (resize redraw / snapshot) promoted activity")
            ok("viewer attach alone did not promote activity")

            # Pending-flag cross-device sync: mark from B's context menu, then
            # A must show the independent amber flag, and a later-opened
            # browser must see the durable flag too.
            label = toggle_pending_via_context_menu(page_b, session_id)
            if label != "Mark":
                die(f"context menu offered the wrong pending action: {label!r}")
            marked = wait_until(
                lambda: (
                    state
                    if state.get("pending")
                    else None
                )
                if (state := api_session(http, base, session_id))
                else None,
                10,
            )
            if not marked:
                die("pending PATCH did not persist")
            ok("pending flag persisted in shared omts state")

            if not wait_until(
                lambda: (
                    state
                    if state["pending"] and state["pendingMarker"]
                    else None
                )
                if (state := browser_state(page_a, session_id))
                else None,
                10,
            ):
                die("browser A did not show the pending flag")
            ok("browser A shows the pending flag for a session marked on B")

            if not wait_until(
                lambda: (
                    state
                    if not state["unread"] and not state["completedMarker"]
                    else None
                )
                if (state := browser_state(page_a, session_id))
                else None,
                10,
            ):
                die("browser A did not clear after browser B acknowledged")
            ok("browser A cleared through the user-scoped acknowledgement push")

            browser_c, _context_c, page_c = new_authed_page(
                playwright,
                base,
                env["OMT_ENV_URL_PREFIX"],
                admin_password,
                storage_state=context_a.storage_state(),
            )
            page_c.evaluate("async () => { await window.app.fetchSessions(); }")
            if not wait_until(
                lambda: (
                    state
                    if not state["unread"]
                    and not state["completedMarker"]
                    and state["pendingMarker"]
                    else None
                )
                if (state := browser_state(page_c, session_id))
                else None,
                10,
            ):
                die("browser C reopened without the durable pending flag (or with a stale completed marker)")
            ok("a later-opened browser C observed the shared read + pending state")

            # Unmarking from B clears the flag on the other open browser too.
            label = toggle_pending_via_context_menu(page_b, session_id)
            if label != "Unmark":
                die(f"context menu offered the wrong pending action on unmark: {label!r}")
            if not wait_until(
                lambda: (
                    state
                    if not state["pending"] and not state["pendingMarker"]
                    else None
                )
                if (state := browser_state(page_a, session_id))
                else None,
                10,
            ):
                die("unmarking on B did not clear the flag on A")
            ok("unmarking on B cleared the flag on A")

            browser_c.close()
            browser_b.close()
            browser_a.close()

    print("session_activity_completion: PASS")


if __name__ == "__main__":
    main()
