#!/usr/bin/env python3
"""Check session creation, grouping, encrypted attach and confirmed deletion.

Device registration is a prerequisite. Run against the dedicated environment
with `python3 tests/e2e_session_lifecycle.py <family>/<env>`.
"""

from contextlib import ExitStack
from uuid import uuid4

from playwright.sync_api import sync_playwright

from e2e_browser_pty import new_authed_page, ok
from e2e_script_helpers import (
    attach_with_device_trust,
    authorize_browser,
    browser_test_env,
    bypass_proxy_for,
    create_test_session,
    node_aware_request,
    open_test_api_session,
    registered_linux_device,
    wait_for_running_session,
)


def check_grouping(http, base, path):
    for group in ("e2e-group-alpha", "e2e-group-beta"):
        response = node_aware_request(
            http, "PATCH", base, path, json={"group_name": group}, timeout=10,
        )
        if response.status_code != 200 or response.json().get("group_name") != group:
            raise RuntimeError(f"group update failed (HTTP {response.status_code})")
        ok(f"session moved to group_name={group!r}")

    response = node_aware_request(
        http, "PATCH", base, path, json={"name": "lifecycle-renamed"}, timeout=10,
    )
    if response.status_code != 410:
        raise RuntimeError(f"unsigned rename returned HTTP {response.status_code}, expected 410")
    ok("unsigned rename rejected with HTTP 410")


def list_sessions(http, base):
    response = http.get(f"{base}/api/v1/terminal/sessions", timeout=10)
    response.raise_for_status()
    return response.json()


def main():
    env = browser_test_env()
    base = env["OMT_ENV_PUBLIC_URL"].rstrip("/")
    token = env.get("E2E_TEST_TOKEN") or env.get("SC_TEST_TOKEN")
    bypass_proxy_for(base)
    print(f"# Session lifecycle against {base}")

    with sync_playwright() as playwright, ExitStack() as stack:
        http = stack.enter_context(open_test_api_session(base, token))
        ok("authenticated with a test session cookie")
        target, home, device = registered_linux_device(env, http)
        ok(f"registered Linux device is online: {device['device_id']}")

        browser, _, page = new_authed_page(
            playwright, base, env["OMT_ENV_URL_PREFIX"], None, test_token=token,
        )
        stack.callback(browser.close)
        authorize_browser(stack, page, target)

        name = f"lifecycle-e2e-{uuid4().hex[:12]}"
        with ExitStack() as terminal:
            session_id = create_test_session(terminal, http, base, device, name)
            ok(f"created session {session_id}")
            attach_with_device_trust(page, session_id, device["device_id"], name, target, home)
            wait_for_running_session(http, base, session_id)
            ok("encrypted browser attach started the PTY")

            if not any(s["id"] == session_id for s in list_sessions(http, base)):
                raise RuntimeError(f"session {session_id} missing from the list")
            ok("new session appears in the list")
            check_grouping(http, base, f"/api/v1/terminal/sessions/{session_id}")

        ok("omts confirmed deletion of the session")
        if any(s["id"] == session_id for s in list_sessions(http, base)):
            raise RuntimeError(f"session {session_id} still appears in the list after deletion")
        ok("deleted session is absent from the list")

    print("\ne2e_session_lifecycle: all checks passed")


if __name__ == "__main__":
    main()
