#!/usr/bin/env python3
"""Drive session editing through Chromium and omts on a registered testing environment."""

import os
from contextlib import ExitStack
from uuid import uuid4

import urllib3
from playwright.sync_api import expect, sync_playwright

from e2e_browser_pty import new_authed_page
from e2e_script_helpers import (
    attach_with_device_trust,
    authorize_browser,
    browser_test_env,
    create_test_session,
    delete_test_session,
    node_aware_request,
    open_test_api_session,
    registered_linux_device,
    session_cookie,
    session_cookie_name,
)

urllib3.disable_warnings(urllib3.exceptions.InsecureRequestWarning)


class SessionRequests:
    def __init__(self, page, session_id):
        self.page = page
        self.pause = set()
        self.held = {}
        self.abort = set()
        page.route("**/api/v1/terminal/sessions", self.handle)
        page.route(f"**/api/v1/terminal/sessions/{session_id}", self.handle)

    def handle(self, route):
        request = route.request
        field = next(iter(request.post_data_json), "") if request.method == "PATCH" else request.method
        if field in self.abort:
            self.abort.remove(field)
            route.abort("connectionreset")
            return
        if field not in self.pause:
            route.continue_()
            return
        response = route.fetch(max_redirects=0)
        if response.status == 421:
            route.fulfill(response=response)
            return
        self.pause.remove(field)
        self.held[field] = (route, response)
        self.page.evaluate("field => { (window.sessionTestHeld ||= {})[field] = true; }", field)

    def wait(self, field, status):
        self.page.wait_for_function("field => window.sessionTestHeld?.[field]", arg=field)
        assert self.held[field][1].status == status

    def release(self, field):
        route, response = self.held.pop(field)
        self.page.evaluate("field => { delete window.sessionTestHeld[field]; }", field)
        route.fulfill(response=response)


def check_session_editing(page, http, base, session_id, target_id):
    row = page.locator(f'#sessionList .session-item[data-session-id="{session_id}"]')
    badge = row.locator(".status-badge")
    marker = row.locator(".session-pending-indicator")
    menu = page.locator("#contextMenu")
    undo = page.locator(".omt-toast-action")
    filter_button = page.locator("#pendingOnlyBtn")
    path = f"/api/v1/terminal/sessions/{session_id}"
    page.set_viewport_size({"width": 412, "height": 850})
    page.evaluate("() => { clearInterval(app.refreshTimer); }")
    if not page.locator("#sessionList").is_visible():
        page.locator(".normal-sidebar-toggle").click()
    page.evaluate("() => app.fetchSessions()")
    expect(row).to_be_visible()
    badge.scroll_into_view_if_needed()
    page.wait_for_timeout(100)
    starting_group = row.get_attribute("data-group")
    requests = SessionRequests(page, session_id)

    def ensure_badge_settled():
        expect(badge).to_be_visible()
        badge.evaluate("el => el.scrollIntoView({ block: 'nearest' })")
        page.evaluate("() => new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)))")

    def toggle_pending():
        ensure_badge_settled()
        badge.press("Shift+F10")
        pending = menu.locator('[data-act="ctx-toggle-pending"]')
        expect(pending).to_be_focused()
        pending.press("Enter")

    def move_to_new_group(name):
        ensure_badge_settled()
        badge.press("Shift+F10")
        pending = menu.locator('[data-act="ctx-toggle-pending"]')
        expect(pending).to_be_focused()
        pending.press("Tab")
        move = menu.locator('[data-act="ctx-move-to-group"]')
        for _ in range(menu.locator("button").count()):
            if move.evaluate("el => el === document.activeElement"):
                break
            page.keyboard.press("Tab")
        expect(move).to_be_focused()
        move.press("Enter")
        expect(page.locator("#moveGroupMenu button").first).to_be_focused()
        page.locator('#moveGroupMenu [data-act="move-to-new-group"]').press("Enter")
        edit = page.locator("#_promptInput")
        edit.fill(name)
        edit.press("Enter")

    def refresh():
        page.evaluate("() => app.fetchSessions()")

    def confirmed(field, value):
        page.wait_for_function("([id, field, value]) => app.sessions.find(s => s.id === id)?.[field] === value",
                               arg=[session_id, field, value])

    requests.pause.add("GET")
    page.evaluate("() => { window.staleSessionRefresh = app.fetchSessions(); }")
    requests.wait("GET", 200)
    scroll_before = page.locator("#sessionList").evaluate("(el) => el.scrollTop")
    toggle_pending()
    expect(marker).to_be_visible()
    expect(undo).to_have_count(0)
    assert scroll_before == page.locator("#sessionList").evaluate("(el) => el.scrollTop")
    confirmed("pending", True)
    requests.release("GET")
    page.evaluate("() => window.staleSessionRefresh")
    expect(marker).to_be_visible()

    filter_button.click()
    requests.pause.add("pending")
    toggle_pending()
    expect(row).to_have_count(0)
    expect(undo).to_have_count(0)
    requests.wait("pending", 200)
    filter_button.click()
    expect(filter_button).to_have_attribute("aria-pressed", "false")
    expect(row).to_be_visible()
    with page.expect_request(lambda request: request.method == "PATCH"
                             and request.post_data_json == {"pending": True}) as remark_request:
        toggle_pending()
        expect(marker).to_be_visible()
        assert http.get(base + path, timeout=10).json()["pending"] is False
        requests.release("pending")
    assert remark_request.value.url.endswith(path)
    confirmed("pending", True)
    expect(undo).to_have_count(0)

    requests.pause.add("pending")
    toggle_pending()
    expect(marker).to_have_count(0)
    requests.wait("pending", 200)
    group = f"session-edit-{uuid4().hex[:8]}"
    move_to_new_group(group)
    expect(row).to_have_attribute("data-group", group)
    expect(undo).to_be_focused()
    confirmed("group_name", group)
    requests.release("pending")
    confirmed("pending", False)
    expect(row).to_have_attribute("data-group", group)
    with page.expect_response(lambda response: response.ok and response.request.method == "PATCH"
                              and response.request.post_data_json == {"group_name": starting_group}) as reversed_move:
        undo.press("Enter")
        expect(row).to_have_attribute("data-group", starting_group)
    assert reversed_move.value.url.endswith(path)
    confirmed("group_name", starting_group)

    requests.pause.add("group_name")
    invalid_name = "x" * 257
    move_to_new_group(invalid_name)
    expect(row).to_have_attribute("data-group", invalid_name)
    requests.wait("group_name", 400)
    requests.release("group_name")
    expect(row).to_have_attribute("data-group", starting_group)
    expect(undo).to_have_count(0)

    requests.abort.add("group_name")
    move_to_new_group(group)
    expect(row).to_have_attribute("data-group", starting_group)
    expect(undo).to_have_count(0)

    move_to_new_group(group)
    confirmed("group_name", group)
    expect(undo).to_be_visible()
    peer_group = group + "-peer"
    response = node_aware_request(http, "PATCH", base, path, json={"group_name": peer_group}, timeout=10)
    response.raise_for_status()
    refresh()
    expect(row).to_have_attribute("data-group", peer_group)
    expect(undo).to_have_count(0)

    destination = group + "-drag"
    target_path = f"/api/v1/terminal/sessions/{target_id}"
    target = page.locator(f'#sessionList .session-item[data-session-id="{target_id}"]')
    response = node_aware_request(http, "PATCH", base, target_path, json={"group_name": destination}, timeout=10)
    response.raise_for_status()
    refresh()
    expect(target).to_have_attribute("data-group", destination)
    recent = page.locator("#recentSessionsBtn")
    if recent.get_attribute("aria-pressed") == "true":
        recent.click()
    drag_handle = row.locator(".drag-handle")
    page.evaluate("() => document.activeElement?.blur?.()")
    drag_handle.evaluate("el => el.scrollIntoView({ block: 'center' })")
    source_box = drag_handle.bounding_box()
    target_box = target.bounding_box()
    assert source_box and target_box
    before_order = page.evaluate("JSON.parse(localStorage.getItem('terminalSessionOrder') || '[]')")
    page.mouse.move(source_box["x"] + source_box["width"] / 2, source_box["y"] + source_box["height"] / 2)
    page.mouse.down()
    page.mouse.move(target_box["x"] + target_box["width"] / 2, target_box["y"] + target_box["height"] * .75)
    page.mouse.up()
    expect(row).to_have_attribute("data-group", destination)
    confirmed("group_name", destination)
    new_order = page.evaluate("JSON.parse(localStorage.getItem('terminalSessionOrder') || '[]')")
    assert before_order != new_order and new_order.index(target_id) < new_order.index(session_id)
    undo.click()
    confirmed("group_name", peer_group)
    assert page.evaluate("JSON.parse(localStorage.getItem('terminalSessionOrder') || '[]')") == before_order

    requests.pause.add("pending")
    toggle_pending()
    requests.wait("pending", 200)
    delete_test_session(http, base, session_id)
    refresh()
    expect(row).to_have_count(0)
    expect(undo).to_have_count(0)
    with page.expect_response(lambda response: response.request.method == "PATCH" and response.url.endswith(path)):
        requests.release("pending")
    refresh()
    expect(row).to_have_count(0)
    expect(undo).to_have_count(0)


def check_relogin_during_undo(page, http, base, token, session_id):
    row = page.locator(f'#sessionList .session-item[data-session-id="{session_id}"]')
    badge = row.locator(".status-badge")
    marker = row.locator(".session-pending-indicator")
    pending = page.locator('#contextMenu [data-act="ctx-toggle-pending"]')
    undo = page.locator(".omt-toast-action")
    path = f"/api/v1/terminal/sessions/{session_id}"
    requests = SessionRequests(page, session_id)
    requests.pause.add("pending")
    expect(row).to_be_visible()
    badge.evaluate("el => el.scrollIntoView({ block: 'nearest' })")
    page.evaluate("() => new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)))")
    badge.press("Shift+F10")
    pending.press("Enter")
    requests.wait("pending", 200)
    expect(marker).to_be_visible()
    expect(undo).to_have_count(0)
    badge.press("Shift+F10")
    pending.press("Enter")
    expect(marker).to_have_count(0)
    page.evaluate("""id => {
        window.previousSessionEdit = app._sessionMetadataEdits.get(id + ':pending').task;
        window.sessionTestLogout = app.doLogout();
    }""", session_id)
    page.locator("#_logoutChoiceKeep").click()
    page.evaluate("() => window.sessionTestLogout")
    expect(page.locator("#loginView")).to_be_visible()
    signin = page.context.request.get(f"{base}/auth/test", params={"token": token},
                                      max_redirects=0, timeout=10_000)
    if signin.status != 302:
        raise RuntimeError(f"browser test auth returned HTTP {signin.status}")
    # app.doLogout() bumps token_version, invalidating pre-logout JWTs held by
    # http and the outer E2E lease helper; refresh both before further API calls.
    api_signin = http.get(f"{base}/auth/test", params={"token": token}, allow_redirects=False, timeout=10)
    if api_signin.status_code != 302:
        raise RuntimeError(f"API test auth refresh returned HTTP {api_signin.status_code}")
    cookie_file = os.environ.get("OMT_E2E_LEASE_COOKIE_FILE")
    if cookie_file:
        _, fresh_jwt = session_cookie(http.cookies)
        tmp_cookie = f"{cookie_file}.tmp-{os.getpid()}"
        fd = os.open(tmp_cookie, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
        try:
            with os.fdopen(fd, "w", encoding="utf-8") as handle:
                handle.write(f"{session_cookie_name(base)}={fresh_jwt}\n")
            os.replace(tmp_cookie, cookie_file)
        finally:
            if os.path.exists(tmp_cookie):
                os.unlink(tmp_cookie)
    page.evaluate("() => app._verifyStartupAuth()")
    expect(page.locator("#terminalView")).to_be_visible()
    page.evaluate("() => app.fetchSessions()")
    if not page.locator("#sessionList").is_visible():
        page.locator(".normal-sidebar-toggle").click()
    expect(marker).to_be_visible()
    requests.release("pending")
    page.evaluate("() => window.previousSessionEdit")
    still_pending = http.get(base + path, timeout=10)
    still_pending.raise_for_status()
    assert still_pending.json()["pending"] is True
    expect(marker).to_be_visible()
    expect(undo).to_have_count(0)


def session_order_pref(http, base):
    response = http.get(f"{base}/api/v1/user/prefs", timeout=10)
    response.raise_for_status()
    return response.json()["prefs"].get("session_order")


def restore_session_order_pref(http, base, previous):
    if session_order_pref(http, base) == previous:
        return
    response = http.put(f"{base}/api/v1/user/prefs/session_order",
                        json={"value": previous if previous is not None else "[]"}, timeout=10)
    response.raise_for_status()


def main():
    env = browser_test_env()
    base = env["OMT_ENV_PUBLIC_URL"].rstrip("/")
    token = env.get("E2E_TEST_TOKEN") or env.get("SC_TEST_TOKEN")
    with ExitStack() as stack, sync_playwright() as playwright:
        http = stack.enter_context(open_test_api_session(base, token))
        target, home, device = registered_linux_device(env, http)
        stack.callback(restore_session_order_pref, http, base, session_order_pref(http, base))
        browser, _, page = new_authed_page(
            playwright, base, env["OMT_ENV_URL_PREFIX"], os.getenv("OMT_ADMIN_PASSWORD"), test_token=token,
        )
        try:
            authorize_browser(stack, page, target)

            def start_session(purpose, *, fresh=False):
                name = f"session-metadata-{purpose}-{uuid4().hex[:8]}"
                sid = create_test_session(stack, http, base, device, name)
                attach_with_device_trust(page, sid, device["device_id"], name, target, home, fresh=fresh)
                page.wait_for_function("sid => app.sessions.some(s => s.id === sid && s.status === 'running')",
                                       arg=sid, timeout=20_000)
                return sid

            session_id = start_session("undo", fresh=True)
            relogin_id = start_session("relogin")
            page.evaluate("() => app.disconnectTerminal()")
            check_session_editing(page, http, base, session_id, relogin_id)
            check_relogin_during_undo(page, http, base, token, relogin_id)
        finally:
            browser.close()
    print("PASS: session metadata changes, undo, overlap, rejection, deletion and relogin")


if __name__ == "__main__":
    main()
