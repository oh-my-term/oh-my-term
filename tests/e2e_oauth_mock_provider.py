#!/usr/bin/env python3
"""Browser E2E for the trusted static OAuth callback.

Flow:
  1. Load the non-production test env and verify /auth/test works.
  2. Start a local mock provider on 127.0.0.1:
       github: /access_token -> JSON access token, /user -> JSON user info
       google: /token -> JSON access token, /userinfo -> JSON OIDC identity
  3. Create the OAuth provider in omts via the admin API, using config_json
     endpoint overrides that point at the mock server.
  4. Intercept the provider's real HTTPS authorize endpoint in Playwright and
     return a provider code to the trusted static callback.
  5. Link the mock identity to the E2E admin, log out, then sign in with it.

Usage:
  python3 tests/e2e_oauth_mock_provider.py [--provider github|google] [env-name]

Default provider: github. Default env-name: e2e
"""

import argparse
import json
import os
import subprocess
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from typing import NoReturn, Optional
from urllib.parse import parse_qs, urlencode, urlparse

import requests
import urllib3

from e2e_script_helpers import new_api_session, session_cookie

os.environ.setdefault("NO_PROXY", "localhost,127.0.0.1,.example.com")
os.environ.setdefault("no_proxy", os.environ["NO_PROXY"])
urllib3.disable_warnings(urllib3.exceptions.InsecureRequestWarning)

try:
    from playwright.sync_api import sync_playwright, TimeoutError as PwTimeout
except ImportError:
    print("SKIP: playwright not installed (pip install playwright && playwright install chromium)")
    sys.exit(0)


def die(msg: str) -> "NoReturn":
    print(f"  ✗ FAIL: {msg}", file=sys.stderr)
    sys.exit(1)


def ok(msg: str) -> None:
    print(f"  ✓ {msg}")


def load_env(env_name: str) -> dict:
    repo_root = subprocess.check_output(
        ["git", "rev-parse", "--show-toplevel"], text=True
    ).strip()
    loader = os.path.join(repo_root, "scripts/load-env.sh")
    lines = subprocess.check_output(["bash", loader, env_name], text=True).splitlines()
    env = {}
    for line in lines:
        if not line.startswith("export "):
            continue
        key, _, value = line[len("export "):].partition("=")
        value = value.strip()
        if value.startswith("'") and value.endswith("'"):
            value = value[1:-1]
        env[key] = value
    return env


class MockGitHubHandler(BaseHTTPRequestHandler):
    server_version = "MockGitHub/1.0"

    def log_message(self, fmt, *args):
        print(f"    [mock-github] {fmt % args}")

    def _send_json(self, payload, status=200):
        body = json.dumps(payload).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        parsed = urlparse(self.path)
        if parsed.path == "/user":
            authz = self.headers.get("Authorization", "")
            if authz != "Bearer mock-access-token":
                self.send_error(401, "invalid bearer token")
                return
            self._send_json({"id": 4242, "login": "octocat"})
            return

        self.send_error(404, "not found")

    def do_POST(self):
        parsed = urlparse(self.path)
        if parsed.path == "/access_token":
            self._send_json({"access_token": "mock-access-token"})
            return

        self.send_error(404, "not found")


class MockGoogleHandler(BaseHTTPRequestHandler):
    server_version = "MockGoogle/1.0"

    def log_message(self, fmt, *args):
        print(f"    [mock-google] {fmt % args}")

    def _send_json(self, payload, status=200):
        body = json.dumps(payload).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        parsed = urlparse(self.path)
        if parsed.path == "/userinfo":
            authz = self.headers.get("Authorization", "")
            if authz != "Bearer mock-access-token":
                self.send_error(401, "invalid bearer token")
                return
            self._send_json({
                "sub": "mock-google-sub-1",
                "email": "octocat@example.com",
                "email_verified": True,
                "name": "Octo Cat",
            })
            return

        self.send_error(404, "not found")

    def do_POST(self):
        parsed = urlparse(self.path)
        if parsed.path == "/token":
            self._send_json({"access_token": "mock-access-token", "token_type": "Bearer"})
            return

        self.send_error(404, "not found")


def start_mock_provider(provider: str):
    handler = MockGoogleHandler if provider == "google" else MockGitHubHandler
    server = ThreadingHTTPServer(("127.0.0.1", 0), handler)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    return server, thread


def start_remote_forward(env: dict, port: int) -> Optional[subprocess.Popen]:
    ssh_host = env.get("OMT_ENV_SSH_HOST", "").strip()
    if ssh_host in ("", "localhost", "127.0.0.1"):
        return None

    ssh_user = env.get("OMT_ENV_SSH_USER", "").strip()
    target = f"{ssh_user}@{ssh_host}" if ssh_user else ssh_host
    cmd = [
        "ssh",
        "-o",
        "ExitOnForwardFailure=yes",
        "-o",
        "ServerAliveInterval=30",
        # Bypass any ~/.ssh ControlMaster mux: a mux client hands the -R
        # listener to the master and exits 0 immediately, which both breaks
        # the liveness poll below and leaks the listener for ControlPersist.
        "-o",
        "ControlMaster=no",
        "-o",
        "ControlPath=none",
        "-N",
        "-R",
        f"127.0.0.1:{port}:127.0.0.1:{port}",
        target,
    ]
    proc = subprocess.Popen(
        cmd,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.PIPE,
        text=True,
    )
    time.sleep(0.5)
    if proc.poll() is not None:
        stderr = proc.stderr.read() if proc.stderr else ""
        die(f"ssh remote forward failed: {stderr.strip() or f'exit={proc.returncode}'}")
    ok(f"forwarded remote 127.0.0.1:{port} on {target} to local mock server")
    return proc


def resolve_test_token(env: dict) -> str:
    token = env.get("E2E_TEST_TOKEN") or env.get("SC_TEST_TOKEN")
    if token:
        return token

    ssh_host = env.get("OMT_ENV_SSH_HOST", "").strip()
    deploy_path = env.get("OMT_ENV_DEPLOY_PATH", "").strip()
    if not ssh_host or not deploy_path:
        return "e2e-test"

    ssh_user = env.get("OMT_ENV_SSH_USER", "").strip()
    target = f"{ssh_user}@{ssh_host}" if ssh_user else ssh_host
    cmd = (
        f"cd {deploy_path!r} && "
        "docker compose config | awk '/E2E_TEST_TOKEN:/ {print $2; exit}'"
    )
    try:
        token = subprocess.check_output(["ssh", target, cmd], text=True).strip()
    except subprocess.CalledProcessError as exc:
        die(f"failed to resolve E2E_TEST_TOKEN from {target}: {exc}")
    if not token:
        die(f"E2E_TEST_TOKEN missing in {target}:{deploy_path}")
    ok(f"resolved E2E_TEST_TOKEN from {target}")
    return token


def ensure_test_auth(sess: requests.Session, base: str, token: str):
    resp = sess.get(f"{base}/auth/test?token={token}", allow_redirects=False)
    if resp.status_code != 302:
        die(f"/auth/test returned {resp.status_code}: {resp.text[:200]}")
    if not session_cookie(sess.cookies)[1]:
        die("/auth/test did not set jwt_token")
    ok("test-auth returned 302 and set jwt_token")


def create_oauth_provider(sess: requests.Session, base: str, provider: str, provider_id: str, mock_base: str):
    redirect_uri = f"{base}/oauth-callback/{provider_id}"
    if provider == "google":
        # authorize_url is intentionally not overridable (the browser trust
        # gate pins it to accounts.google.com); Playwright intercepts the
        # real authorize endpoint below.
        config_json = json.dumps(
            {
                "token_url": f"{mock_base}/token",
                "userinfo_url": f"{mock_base}/userinfo",
            }
        )
        payload = {
            "id": provider_id,
            "display_name": "Google",
            "provider_type": "google",
            "app_id": "mock-google-client",
            "app_secret": "mock-google-secret",
            "redirect_uri": redirect_uri,
            "native_scope_confirmed": True,
            "config_json": config_json,
        }
    else:
        config_json = json.dumps(
            {
                "authorize_url": "https://github.com/login/oauth/authorize",
                "access_token_url": f"{mock_base}/access_token",
                "user_api_url": f"{mock_base}/user",
            }
        )
        payload = {
            "id": provider_id,
            "display_name": "GitHub",
            "provider_type": "github",
            "app_id": "mock-gh-client",
            "app_secret": "mock-gh-secret",
            "redirect_uri": redirect_uri,
            "config_json": config_json,
        }
    resp = sess.post(
        f"{base}/api/v1/admin/oauth-providers",
        json=payload,
    )
    if resp.status_code != 200:
        die(f"create oauth provider failed: HTTP {resp.status_code} body={resp.text[:300]}")
    ok(f"created oauth provider {provider_id}")


def delete_oauth_provider(sess: requests.Session, base: str, provider_id: str):
    resp = sess.delete(f"{base}/api/v1/admin/oauth-providers/{provider_id}")
    if resp.status_code not in (200, 204):
        print(
            f"    (warning) delete oauth provider {provider_id} returned "
            f"HTTP {resp.status_code}: {resp.text[:200]}",
            file=sys.stderr,
        )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--provider", choices=("github", "google"), default="github")
    parser.add_argument("env_name", nargs="?", default="e2e")
    args = parser.parse_args()
    provider = args.provider
    env = load_env(args.env_name)
    if env.get("OMT_ENV_ROLE") != "testing":
        die(f"REFUSE: e2e OAuth test on role={env.get('OMT_ENV_ROLE')}")

    base = env["OMT_ENV_PUBLIC_URL"]
    token = resolve_test_token(env)
    provider_id = f"{provider}-mock-e2e-{int(time.time())}"

    print(f"# Mock OAuth browser E2E against {base} (provider: {provider})")

    sess = new_api_session(base)
    sess.verify = False
    ensure_test_auth(sess, base, token)

    mock_server, mock_thread = start_mock_provider(provider)
    mock_port = mock_server.server_address[1]
    tunnel = start_remote_forward(env, mock_port)
    mock_base = f"http://127.0.0.1:{mock_port}"
    ok(f"mock {provider} listening on {mock_base}")

    try:
        create_oauth_provider(sess, base, provider, provider_id, mock_base)

        with sync_playwright() as pw:
            browser = pw.chromium.launch(
                headless=True,
                args=["--ignore-certificate-errors"],
            )
            ctx = browser.new_context(ignore_https_errors=True)
            ctx.add_init_script(
                "localStorage.setItem('omt_onboarding_confirmed', '1')"
            )
            page = ctx.new_page()
            exchange_debug = {}

            def track_exchange_response(response):
                if urlparse(response.url).path.endswith("/api/v1/auth/oauth/exchange"):
                    exchange_debug["status"] = response.status
                    exchange_debug["set_cookie"] = response.header_value("set-cookie")

            page.on("response", track_exchange_response)

            def mock_authorize(route):
                parsed = urlparse(route.request.url)
                query = parse_qs(parsed.query)
                redirect_uri = query.get("redirect_uri", [""])[0]
                state = query.get("state", [""])[0]
                if not redirect_uri or not state:
                    route.fulfill(status=400, body="missing redirect_uri/state")
                    return
                target = f"{redirect_uri}?{urlencode({'code': 'mock-code', 'state': state})}"
                ok(f"browser reached the trusted {provider} authorization endpoint")
                route.fulfill(status=302, headers={"Location": target}, body="")

            authorize_url = (
                "https://accounts.google.com/o/oauth2/v2/auth**"
                if provider == "google"
                else "https://github.com/login/oauth/authorize**"
            )
            page.route(authorize_url, mock_authorize)
            page.on(
                "console",
                lambda msg: print(f"    [browser] {msg.type}: {msg.text}")
                if msg.type == "error"
                else None,
            )

            page.goto(
                f"{base}/auth/test?token={token}",
                wait_until="domcontentloaded",
                timeout=10000,
            )
            page.wait_for_function(
                "() => !!window.__omtApp && !!window.app",
                timeout=8000,
            )
            page.evaluate(
                "([id, type]) => { void app._oauthLogin({id, provider_type: type, display_name: type === 'google' ? 'Google' : 'GitHub'}, 'link'); return true; }",
                [provider_id, provider],
            )
            page.wait_for_selector("#_cfmYes", state="visible", timeout=5000)
            page.click("#_cfmYes")
            links = []
            for _ in range(40):
                links = sess.get(f"{base}/api/v1/user/oauth-links").json()
                if any(link.get("provider_id") == provider_id for link in links):
                    break
                time.sleep(0.25)
            if not any(link.get("provider_id") == provider_id for link in links):
                callback_title = page.locator("#title").text_content() if page.locator("#title").count() else ""
                callback_message = page.locator("#message").text_content() if page.locator("#message").count() else ""
                die(
                    "mock OAuth identity was not linked: "
                    f"links={links} page={urlparse(page.url).path} "
                    f"title={callback_title!r} message={callback_message!r}"
                )
            ok("browser linked the mock identity through the trusted static callback")

            page.wait_for_function(
                "() => !!window.__omtApp && !!window.app",
                timeout=8000,
            )
            page.evaluate("() => app.doLogout()")
            selector = f'button[data-provider-id="{provider_id}"]'
            page.wait_for_selector(selector, state="visible", timeout=10000)
            page.click(selector)

            browser_jwt = None
            for _ in range(100):
                browser_jwt = next(
                    (
                        cookie
                        for cookie in ctx.cookies([f"{base}/"])
                        if cookie["name"] in ("__Host-jwt_token", "jwt_token")
                    ),
                    None,
                )
                if browser_jwt is not None:
                    break
                page.wait_for_timeout(100)
            if browser_jwt is None:
                die(
                    "browser OAuth login did not set jwt_token cookie: "
                    f"exchange_status={exchange_debug.get('status')} "
                    f"set_cookie={bool(exchange_debug.get('set_cookie'))}"
                )

            page.wait_for_url(f"{base}/", wait_until="domcontentloaded", timeout=10000)
            page.wait_for_function(
                "() => !!window.__omtApp && !!window.app",
                timeout=10000,
            )
            auth_status = page.evaluate(
                """async () => {
                    const resp = await app._fetch('/auth/status');
                    return {status: resp.status, body: await resp.json()};
                }"""
            )
            if auth_status["status"] != 200:
                die(
                    "browser OAuth login did not produce an authenticated session: "
                    f"{auth_status}"
                )

            if not browser_jwt.get("httpOnly"):
                die("browser OAuth jwt_token cookie is not HttpOnly")
            if browser_jwt.get("expires", -1) <= time.time():
                die("browser OAuth jwt_token cookie is not persistent")
            if page.evaluate(
                "() => app._jwtToken !== null || sessionStorage.getItem('omt_oauth_jwt_token') !== null"
            ):
                die("browser OAuth login leaked JWT into JavaScript storage")
            ok("browser signed in with a persistent HttpOnly cookie")

            page.close()
            reopened = ctx.new_page()
            reopened.goto(base, wait_until="domcontentloaded", timeout=10000)
            reopened.wait_for_function(
                "() => !!window.__omtApp && !!window.app",
                timeout=8000,
            )
            reopened_auth_status = reopened.evaluate(
                """async () => {
                    const resp = await app._fetch('/auth/status');
                    return {status: resp.status, body: await resp.json()};
                }"""
            )
            if reopened_auth_status["status"] != 200:
                die(
                    "browser OAuth login did not survive reopening the page: "
                    f"{reopened_auth_status}"
                )
            ok("browser OAuth login survived closing and reopening the page")

            browser.close()

    except PwTimeout as exc:
        die(f"browser timed out: {exc}")
    finally:
        delete_oauth_provider(sess, base, provider_id)
        if tunnel is not None:
            tunnel.terminate()
            try:
                tunnel.wait(timeout=2)
            except subprocess.TimeoutExpired:
                tunnel.kill()
        mock_server.shutdown()
        mock_server.server_close()
        mock_thread.join(timeout=2)

    print("mock OAuth E2E: PASS")


if __name__ == "__main__":
    main()
