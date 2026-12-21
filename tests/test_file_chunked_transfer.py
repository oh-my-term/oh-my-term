#!/usr/bin/env python3
"""Upload and download 1 MiB and 5 MiB fixtures through omta, omts and omtc.

Run from the integrated view under the testing environment's E2E lease:
  python3 tests/test_file_chunked_transfer.py <family>/<env>
"""

from contextlib import ExitStack
import hashlib
import os
from pathlib import Path
import re
import secrets
import tempfile
import time

from playwright.sync_api import sync_playwright

from e2e_browser_pty import new_authed_page
from e2e_script_helpers import (
    attach_with_device_trust,
    authorize_browser,
    browser_test_env,
    create_test_session,
    registered_linux_device,
    run_on_test_device,
    open_test_api_session,
)


def sha256(path):
    with path.open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def transfer_fixture(page, target, remote_dir, fixture):
    expected = sha256(fixture)
    remote_path = f"{remote_dir}/{fixture.name}"
    row = page.locator(f'.file-item[data-path="{remote_path}"]')
    page.locator("#fileUploadInput").set_input_files(fixture)
    row.wait_for(state="visible", timeout=60_000)
    remote_digest = run_on_test_device(target, "sha256sum", "--", remote_path).split()[0]
    if remote_digest != expected:
        raise RuntimeError(f"uploaded {fixture.name} has the wrong SHA-256")

    row.click(button="right")
    with page.expect_download(timeout=60_000) as event:
        page.locator('#fileContextMenu [data-act="file-ctx-download"]').click()
    local_copy = fixture.with_name(f"downloaded-{fixture.name}")
    event.value.save_as(local_copy)
    if sha256(local_copy) != expected:
        raise RuntimeError(f"downloaded {fixture.name} has the wrong SHA-256")
    # Dismiss the sticky download-complete modal so the next fixture can interact with the file list.
    modal = page.locator(".modal-overlay[data-session-dialog-id]")
    if modal.count() > 0:
        page.keyboard.press("Escape")
        modal.wait_for(state="detached", timeout=10_000)
    print(f"{fixture.name}: upload and download SHA-256 match")


def main():
    env = browser_test_env()
    base = env["OMT_ENV_PUBLIC_URL"].rstrip("/")
    token = env.get("E2E_TEST_TOKEN") or env.get("SC_TEST_TOKEN")
    admin_password = os.getenv("OMT_ADMIN_PASSWORD")
    tmp_root = Path(os.getenv("OMT_E2E_TMP") or Path.home() / "tmp")
    tmp_root.mkdir(parents=True, exist_ok=True)

    with ExitStack() as stack:
        http = stack.enter_context(open_test_api_session(base, token))
        target, home, device = registered_linux_device(env, http)
        name = "file-chunked-test"
        sid = create_test_session(stack, http, base, device, name)
        remote_dir = run_on_test_device(target, "mktemp", "-d", "/tmp/omt-file-e2e.XXXXXXXX").strip()
        if not re.fullmatch(r"/tmp/omt-file-e2e\.[A-Za-z0-9]{8}", remote_dir):
            raise RuntimeError("mktemp returned an unexpected path for the remote file fixtures")
        stack.callback(run_on_test_device, target, "rm", "-rf", "--", remote_dir)
        local_dir = Path(stack.enter_context(tempfile.TemporaryDirectory(dir=tmp_root, prefix="omt-files-")))

        with sync_playwright() as playwright:
            browser, _, page = new_authed_page(
                playwright, base, env["OMT_ENV_URL_PREFIX"], admin_password, test_token=token,
            )
            authorize_browser(stack, page, target)
            page.evaluate("() => app.setP2pDisabled(true)")
            attach_with_device_trust(page, sid, device["device_id"], name, target, home)

            deadline = time.monotonic() + 20
            while time.monotonic() < deadline:
                response = http.get(f"{base}/api/v1/terminal/sessions/{sid}", timeout=10)
                response.raise_for_status()
                if response.json().get("status") == "running":
                    break
                time.sleep(0.25)
            else:
                raise RuntimeError("omts did not observe the session running")

            page.locator("#viewTabFiles").click()
            page.locator("#filesView").wait_for(state="visible")
            page.locator("#filePathEdit").click()
            path = page.locator("#filePathInput")
            path.fill(remote_dir)
            path.press("Enter")
            page.wait_for_function("dir => app._lastFileListPath === dir", arg=remote_dir)

            for mib in (1, 5):
                fixture = local_dir / f"{mib}mib.bin"
                fixture.write_bytes(secrets.token_bytes(mib * 1024 * 1024))
                transfer_fixture(page, target, remote_dir, fixture)
            browser.close()

    print("test_file_chunked_transfer: PASS")


if __name__ == "__main__":
    main()
