#!/usr/bin/env python3
"""Verify logout-all revokes both JWTs and the live user-scoped WebSockets.

Requires a dedicated testing environment with a registered Linux omtc.
"""

import asyncio
import os
import ssl
import time
from contextlib import AsyncExitStack, ExitStack
from urllib.parse import urlparse
from uuid import uuid4

import requests
import websockets
from playwright.sync_api import sync_playwright
from websockets.protocol import State

from e2e_browser_pty import die, new_authed_page, ok
from e2e_script_helpers import (
    attach_with_device_trust,
    authorize_browser,
    browser_test_env,
    bypass_proxy_for,
    delete_test_session,
    open_test_api_session,
    post_test_session,
    registered_linux_device,
    session_cookie,
    session_cookie_name,
    wait_for_running_session,
)


def websocket_url(base: str, path: str) -> str:
    parsed = urlparse(base)
    scheme = "wss" if parsed.scheme == "https" else "ws"
    return f"{scheme}://{parsed.netloc}{parsed.path.rstrip('/')}{path}"


def refresh_lease_cookie(base: str, jwt: str) -> None:
    """Keep the E2E lease usable after this test revokes the admin's old JWTs."""
    cookie_file = os.environ.get("OMT_E2E_LEASE_COOKIE_FILE")
    if not cookie_file:
        return
    temporary = f"{cookie_file}.tmp-{os.getpid()}"
    fd = os.open(temporary, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as handle:
            handle.write(f"{session_cookie_name(base)}={jwt}\n")
        os.replace(temporary, cookie_file)
    finally:
        if os.path.exists(temporary):
            os.unlink(temporary)
    ok("refreshed the E2E lease credential after JWT revocation")


async def wait_for_revoked(name, websocket):
    try:
        await asyncio.wait_for(websocket.wait_closed(), timeout=5)
    except asyncio.TimeoutError:
        raise RuntimeError(f"{name} WebSocket stayed open after logout-all") from None
    ok(f"{name} WebSocket closed (code={websocket.close_code})")


async def revoke_with_live_websockets(
    base: str,
    session_id: str,
    old_jwt: str,
    revoking_jwt: str,
    debug_code: str,
    page_token: str,
) -> requests.Response:
    ssl_context = None
    if urlparse(base).scheme == "https":
        ssl_context = ssl.create_default_context()
        ssl_context.check_hostname = False
        ssl_context.verify_mode = ssl.CERT_NONE
    connect_options = {"ssl": ssl_context, "open_timeout": 5, "close_timeout": 3}

    def post_logout_all() -> requests.Response:
        return requests.post(
            f"{base}/api/v1/user/logout-all",
            headers={"Authorization": f"Bearer {revoking_jwt}"},
            verify=False,
            timeout=10,
        )

    async with AsyncExitStack() as stack:
        terminal = await stack.enter_async_context(websockets.connect(
            websocket_url(base, f"/ws/terminal/{session_id}"),
            additional_headers=[("Cookie", f"{session_cookie_name(base)}={old_jwt}")],
            **connect_options,
        ))
        # Remote Debug credentials ride the subprotocol (issue #16 W2-03).
        page = await stack.enter_async_context(websockets.connect(
            websocket_url(base, "/ws/remote-debug/page"),
            subprotocols=["omt", f"omt-rd-page.{debug_code}.{page_token}"],
            **connect_options,
        ))
        await asyncio.sleep(0.1)
        operator = await stack.enter_async_context(websockets.connect(
            websocket_url(base, "/ws/remote-debug/operator"),
            subprotocols=["omt", f"omt-rd-operator.{debug_code}"],
            **connect_options,
        ))
        await asyncio.sleep(0.2)

        sockets = (
            ("terminal", terminal),
            ("Remote Debug page", page),
            ("Remote Debug operator", operator),
        )
        closed = [name for name, websocket in sockets if websocket.state is not State.OPEN]
        if closed:
            die(f"WebSocket closed before logout-all: {', '.join(closed)}")

        operator_probe = os.urandom(24)
        await operator.send(operator_probe)
        if await asyncio.wait_for(page.recv(), timeout=2) != operator_probe:
            die("Remote Debug operator-to-page probe mismatch before logout-all")
        page_probe = os.urandom(24)
        await page.send(page_probe)
        if await asyncio.wait_for(operator.recv(), timeout=2) != page_probe:
            die("Remote Debug page-to-operator probe mismatch before logout-all")
        if any(websocket.state is not State.OPEN for _, websocket in sockets):
            die("a WebSocket closed during the pre-revocation liveness probe")
        ok("all three WebSockets were live before logout-all; Remote Debug relayed both ways")

        response = await asyncio.to_thread(post_logout_all)
        if response.status_code != 200:
            die(f"logout-all returned HTTP {response.status_code}: {response.text[:200]}")
        ok("logout-all returned HTTP 200")

        await asyncio.gather(*(wait_for_revoked(name, websocket) for name, websocket in sockets))
        return response


def release_remote_debug(http, owner_base, debug):
    response = http.post(
        f"{owner_base}/api/v1/terminal/remote-debug/release",
        json={"code": debug["code"], "page_token": debug["page_token"]},
        allow_redirects=False,
        timeout=10,
    )
    if response.status_code != 204:
        raise RuntimeError(f"omts did not release the Remote Debug session (HTTP {response.status_code})")


def main():
    env = browser_test_env()
    base = env["OMT_ENV_PUBLIC_URL"].rstrip("/")
    token = env.get("E2E_TEST_TOKEN") or env.get("SC_TEST_TOKEN")
    bypass_proxy_for(base)
    print(f"# JWT revocation E2E against {base}")

    with ExitStack() as stack:
        first_session = stack.enter_context(open_test_api_session(base, token))
        _, first_jwt = session_cookie(first_session.cookies)
        time.sleep(1.1)
        with open_test_api_session(base, token) as second_session:
            _, second_jwt = session_cookie(second_session.cookies)
        if first_jwt == second_jwt:
            die("expected independently issued JWTs to differ")
        ok("obtained two JWTs for the same account")

        target, home, device = registered_linux_device(env, first_session)
        debug = None

        def cleanup_after_revocation(session_id):
            # Logout-all may have committed even if its response or a later check failed.
            with open_test_api_session(base, token) as cleanup_http, ExitStack() as cleanup:
                cleanup.callback(delete_test_session, cleanup_http, base, session_id)
                if debug is not None:
                    cleanup.callback(release_remote_debug, cleanup_http, owner_base, debug)
                refresh_lease_cookie(base, session_cookie(cleanup_http.cookies)[1])
            ok(f"omts confirmed deletion of terminal session {session_id}")

        name = f"jwt-revocation-{uuid4().hex[:12]}"
        session_id = post_test_session(first_session, base, device, name)
        stack.callback(cleanup_after_revocation, session_id)
        ok(f"created terminal session {session_id}")
        with sync_playwright() as playwright:
            browser, _, page = new_authed_page(
                playwright, base, env["OMT_ENV_URL_PREFIX"], None, test_token=token,
            )
            try:
                authorize_browser(stack, page, target)
                attach_with_device_trust(page, session_id, device["device_id"], name, target, home)
                wait_for_running_session(first_session, base, session_id)
            finally:
                browser.close()
        ok("encrypted browser attach started the PTY")

        route_response = first_session.get(
            f"{base}/api/v1/terminal/sessions/{session_id}/node", timeout=10,
        )
        if route_response.status_code != 200:
            die(
                "session node lookup returned HTTP "
                f"{route_response.status_code}: {route_response.text[:200]}"
            )
        route = route_response.json()
        node_id = int(route.get("node_id") or 0)
        if node_id <= 0 or route.get("device_online") is not True:
            die(f"session node lookup returned no live owner: {route}")
        multi_node = env.get("OMT_ENV_DEPLOY_TOPOLOGY") == "multi-node"
        owner_base = f"{base}/n{node_id}" if multi_node else base
        ok(f"pinned live WebSocket revocation journey to {'node ' + str(node_id) if multi_node else 'single-node'}")

        debug_response = first_session.post(
            f"{owner_base}/api/v1/terminal/remote-debug", timeout=10,
        )
        if debug_response.status_code != 201:
            die(f"Remote Debug create returned HTTP {debug_response.status_code}: {debug_response.text[:200]}")
        debug = debug_response.json()

        logout_response = asyncio.run(
            revoke_with_live_websockets(
                owner_base, session_id, first_jwt, second_jwt, debug["code"], debug["page_token"],
            )
        )

        set_cookie = logout_response.headers.get("set-cookie", "")
        if "jwt_token=" not in set_cookie or "Max-Age=0" not in set_cookie:
            die("logout-all did not clear the JWT cookie")
        ok("logout-all response clears the JWT cookie")

        for label, jwt in (("first", first_jwt), ("second", second_jwt)):
            response = requests.get(
                f"{base}/api/v1/user/profile",
                headers={"Authorization": f"Bearer {jwt}"},
                verify=False,
                timeout=10,
            )
            if response.status_code != 401:
                die(f"{label} old JWT returned HTTP {response.status_code}, expected 401")
            ok(f"{label} old JWT rejected with HTTP 401")

        with open_test_api_session(base, token) as fresh_session:
            refresh_lease_cookie(base, session_cookie(fresh_session.cookies)[1])
            profile = fresh_session.get(f"{base}/api/v1/user/profile", timeout=10)
            if profile.status_code != 200:
                die(f"fresh JWT returned HTTP {profile.status_code}: {profile.text[:200]}")
        ok("fresh JWT works after revocation")

    print("\ne2e_jwt_revocation: all checks passed")


if __name__ == "__main__":
    main()
