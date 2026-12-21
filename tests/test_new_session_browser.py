#!/usr/bin/env python3
"""在真实 Chromium 与测试环境中验证新建会话弹窗和终端启动。"""

from contextlib import ExitStack
from hashlib import sha256
import json
import os
from pathlib import PurePosixPath
from urllib.parse import urlsplit
from uuid import uuid4

import urllib3
from playwright.sync_api import expect, sync_playwright

from e2e_browser_pty import new_authed_page, paste_to_xterm, wait_for_buffer_contains
from e2e_script_helpers import (
    attach_with_device_trust,
    authorize_browser,
    browser_test_env,
    create_test_session,
    delete_test_session,
    open_test_api_session,
    registered_linux_device,
    run_on_test_device,
)

urllib3.disable_warnings()


def is_session_create(request):
    return request.method == "POST" and urlsplit(request.url).path.endswith("/api/v1/terminal/sessions")


def open_picker(page):
    shortcut = page.locator('#normalWorkspaceTabs button:has(svg[data-tab="sessions"])')
    if shortcut.is_visible() and shortcut.get_attribute("aria-expanded") == "false":
        shortcut.click()
    trigger = page.locator("#newSessionBtn")
    trigger.click()
    dialog = page.locator("#newSessionModal")
    expect(dialog).to_be_visible()
    expect(dialog.locator(".conn-item").first).to_be_visible()
    return dialog


def verify_focus_trap(page):
    for _ in range(2):
        dialog = open_picker(page)
        name = dialog.locator("#newName")
        cancel = dialog.locator('[data-act="new-session-cancel"]')
        expect(name).to_be_focused()
        page.keyboard.press("Shift+Tab")
        expect(cancel).to_be_focused()
        page.keyboard.press("Tab")
        expect(name).to_be_focused()
        page.locator("#newSessionBtn").focus()
        page.keyboard.press("Tab")
        expect(name).to_be_focused()
        page.keyboard.press("Escape")
        expect(dialog).to_be_hidden()


def open_touch_page(browser, state, base, width, height):
    context = browser.new_context(
        ignore_https_errors=True, storage_state=state, locale="en-US",
        viewport={"width": width, "height": height}, is_mobile=True, has_touch=True,
    )
    page = context.new_page()
    page.set_default_timeout(6000)
    try:
        page.goto(f"{base}/", wait_until="domcontentloaded")
        expect(page.locator("#terminalView")).to_be_visible(timeout=20_000)
        return context, page
    except BaseException:
        context.close()
        raise


def verify_narrow_picker(page):
    created = []
    page.on("request", lambda request: created.append(request.url) if is_session_create(request) else None)
    dialog = open_picker(page)
    search = dialog.locator("#newDeviceSearch")
    name = dialog.locator("#newName")
    expect(dialog).to_have_attribute("data-mobile-step", "device")
    expect(dialog.locator("[data-new-session-next]")).to_be_visible()
    dialog.locator(".conn-item").first.tap()
    layout = dialog.locator(".ns-layout")
    layout.evaluate("el => el.scrollTo(0, 280)")
    search.press("Enter")
    expect(dialog).to_have_attribute("data-mobile-step", "params")
    expect(name).to_be_focused()
    assert layout.evaluate("el => el.scrollTop") == 0
    name.press("Control+k")
    expect(dialog).to_have_attribute("data-mobile-step", "device")
    expect(search).to_be_visible()
    expect(search).to_be_focused()
    assert not created, "窄屏切换步骤时发出了新建会话请求"


def choose_device(dialog, device):
    # A different relay node can report the same device without its local client key.
    prefix = device["device_id"] + ":"
    row = dialog.locator(f".conn-item[data-val^={json.dumps(prefix)}]")
    if row.count() > 1:
        exact = prefix + device["client_key"]
        row = dialog.locator(f".conn-item[data-val={json.dumps(exact)}]")
    expect(row).to_have_count(1)
    value = row.get_attribute("data-val")
    row.click()
    expect(dialog.locator("#newDeviceId")).to_have_value(value)
    terminal = dialog.locator('[data-session-kind="terminal"]')
    terminal.click()
    expect(terminal).to_have_attribute("aria-selected", "true")
    expect(dialog.locator("#newSessionKind")).to_have_value("terminal")
    return row


def submit_with_enter(page, dialog, title, stack, http, base):
    name = dialog.locator("#newName")
    name.fill(title)
    with page.expect_response(lambda response: is_session_create(response.request)) as created:
        name.press("Enter")
    response = created.value
    assert response.ok, f"新建会话请求返回 HTTP {response.status}"
    session_id = response.json()["id"]
    stack.callback(delete_test_session, http, base, session_id)
    expect(dialog).to_be_hidden()
    return session_id, response.request.post_data_json


def verify_wide_touch(page, device, stack, http, base, unique):
    assert page.evaluate("matchMedia('(pointer: coarse) and (hover: none)').matches")
    dialog = open_picker(page)
    expect(dialog.locator("[data-new-session-next]")).to_be_hidden()
    row = choose_device(dialog, device)
    row.dblclick()
    expect(row).to_have_attribute("aria-expanded", "true")
    expect(dialog.locator("[data-new-session-create]")).to_be_enabled()
    sid, body = submit_with_enter(page, dialog, f"wide-new-{unique}", stack, http, base)
    assert body["device_id"] == device["device_id"]
    page.wait_for_function("sid => app.sessions.some(s => s.id === sid && s.status === 'running')",
                           arg=sid, timeout=20_000)


def verify_desktop_create(page, stack, http, base, device, target, home, unique):
    name = f"new-session-size-{unique}"
    original = create_test_session(stack, http, base, device, name)
    attach_with_device_trust(page, original, device["device_id"], name, target, home, fresh=True)
    page.wait_for_function("sid => app.currentSessionId === sid && app.term?.cols > 0 && app.term?.rows > 0", arg=original)
    dimensions = page.evaluate("() => ({cols: app.term.cols, rows: app.term.rows})")

    root = run_on_test_device(target, "mktemp", "-d", "/tmp/omt-new-session.XXXXXXXX").strip()
    stack.callback(run_on_test_device, target, "rmdir", "--", root)
    cwd = str(PurePosixPath(root, "working-directory-" + "x" * 180))
    run_on_test_device(target, "mkdir", "--", cwd)
    stack.callback(run_on_test_device, target, "rmdir", "--", cwd)

    dialog = open_picker(page)
    choose_device(dialog, device)
    dialog.locator("#newSessionAdvanced summary").click()
    field = dialog.locator("#newCwd")
    field.fill(cwd)
    expect(field).to_have_value(cwd)
    title = f"long-directory-{unique}"
    session_id, body = submit_with_enter(page, dialog, title, stack, http, base)
    assert body["name"] == title
    assert {"cols": body.get("cols"), "rows": body.get("rows")} == dimensions
    assert not {"cmd", "args", "cwd"}.intersection(body), "创建请求泄漏终端启动参数"
    recent = page.evaluate("() => JSON.parse(localStorage.getItem('omt_recent_terminal_devices'))")
    assert isinstance(recent[device["device_id"] + ":" + device["client_key"]], int)
    page.wait_for_function("sid => app.terminals[sid]?.e2eReady && app.terminals[sid]?.wsConfirmed", arg=session_id)
    paste_to_xterm(page, session_id, "printf '%s' \"$(pwd -P)\" | sha256sum\r")
    assert wait_for_buffer_contains(page, session_id, sha256(cwd.encode()).hexdigest(), 15), "终端未在所选长目录启动"


def main():
    env = browser_test_env()
    base = env["OMT_ENV_PUBLIC_URL"].rstrip("/")
    token = env.get("E2E_TEST_TOKEN") or env.get("SC_TEST_TOKEN")
    unique = uuid4().hex[:10]
    with sync_playwright() as playwright, ExitStack() as stack:
        http = stack.enter_context(open_test_api_session(base, token))
        target, home, device = registered_linux_device(env, http)
        browser, desktop, page = new_authed_page(
            playwright, base, env["OMT_ENV_URL_PREFIX"], os.getenv("OMT_ADMIN_PASSWORD"), test_token=token,
        )
        stack.callback(browser.close)
        page.set_default_timeout(6000)
        verify_focus_trap(page)
        print("✓ 桌面 Tab、Shift+Tab、弹窗外焦点和重新打开")

        state = desktop.storage_state()
        narrow, mobile = open_touch_page(browser, state, base, 390, 480)
        try:
            verify_narrow_picker(mobile)
        finally:
            narrow.close()
        print("✓ 窄屏触控、分步键盘操作和焦点切换")

        authorize_browser(stack, page, target)
        verify_desktop_create(page, stack, http, base, device, target, home, unique)
        print("✓ 新终端使用真实 xterm 尺寸，在长工作目录启动")

        wide, tablet = open_touch_page(browser, desktop.storage_state(), base, 900, 720)
        try:
            verify_wide_touch(tablet, device, stack, http, base, unique)
        finally:
            wide.close()
        print("✓ 宽触屏双击设备和用 Enter 新建")


if __name__ == "__main__":
    main()
