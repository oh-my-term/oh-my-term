#!/usr/bin/env python3
"""Exercise a device-owned session catalog via the authenticated browser."""

from contextlib import ExitStack
from uuid import uuid4

from playwright.sync_api import sync_playwright

from e2e_browser_pty import new_authed_page, paste_to_xterm, wait_for_buffer_contains
from e2e_script_helpers import (
    attach_with_device_trust,
    authorize_browser,
    browser_test_env,
    bypass_proxy_for,
    confirm_device_trust,
    open_test_api_session,
    registered_linux_device,
)


def exercise_catalog(page, device_id, target, home):
    page.wait_for_function(
        "id => app.devices.some(d => d.id === id && d.catalog_on_device)", arg=device_id,
    )
    if not page.evaluate("() => Object.keys(app._knownHostsLoad()).length === 0"):
        raise RuntimeError("expected a fresh browser without trusted devices")

    path = "/api/v1/terminal/sessions"
    name = f"relay-{uuid4().hex[:10]}"
    # The first catalog request waits for the user to confirm the device key.
    page.evaluate("""args => {
        window.createdSession = app.api('POST', args.path, args.body);
    }""", {"path": path, "body": {"device_id": device_id, "name": name}})
    page.locator('[data-dialog="tofu-ceremony"]').wait_for(state="visible", timeout=15_000)
    confirm_device_trust(page, device_id, target, home, fresh=True)
    sid = page.evaluate("async () => (await window.createdSession).id")
    session_path = f"{path}/{sid}"
    try:
        attach_with_device_trust(page, sid, device_id, name, target, home)
        page.wait_for_function("sid => app.terminals[sid]?.wsConfirmed", arg=sid, timeout=15_000)
        paste_to_xterm(page, sid, "printf 'relay-%s\\n' verified\r")
        if not wait_for_buffer_contains(page, sid, "relay-verified"):
            raise RuntimeError("PTY output not received")
        for group in ("alpha", "beta"):
            result = page.evaluate("""([path, group]) =>
                app.api('PATCH', path, {group_name: group})""", [session_path, group])
            if result["group_name"] != group:
                raise RuntimeError("device did not apply the group update")
    finally:
        page.evaluate("path => app.api('DELETE', path)", session_path)
    sessions = page.evaluate("path => app.api('GET', path)", path)
    if any(item["id"] == sid for item in sessions):
        raise RuntimeError("deleted session remains in the device catalog")


def main():
    env = browser_test_env()
    base = env["OMT_ENV_PUBLIC_URL"].rstrip("/")
    token = env.get("E2E_TEST_TOKEN") or env["SC_TEST_TOKEN"]
    bypass_proxy_for(base)
    with sync_playwright() as playwright, ExitStack() as stack:
        http = stack.enter_context(open_test_api_session(base, token))
        target, home, device = registered_linux_device(env, http)
        browser, _, page = new_authed_page(
            playwright, base, env["OMT_ENV_URL_PREFIX"], None, test_token=token,
        )
        stack.callback(browser.close)
        authorize_browser(stack, page, target)
        exercise_catalog(page, device["device_id"], target, home)
    print("e2e_device_catalog: all checks passed")


if __name__ == "__main__":
    main()
