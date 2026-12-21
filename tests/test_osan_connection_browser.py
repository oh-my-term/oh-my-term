#!/usr/bin/env python3
"""用组装后的网页和两个真实 HTTP 服务验证 Osan 连接测试。"""

import os
import ssl
from collections import defaultdict
from contextlib import contextmanager
from dataclasses import dataclass, field
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from queue import Empty, Queue
from subprocess import DEVNULL, run
from tempfile import TemporaryDirectory
from threading import Event, Thread

from playwright.sync_api import expect, sync_playwright


@dataclass
class Reply:
    status: int
    location: str = ""
    seen: Event = field(default_factory=Event)
    release: Event = field(default_factory=Event)
    finished: Event = field(default_factory=Event)
    headers: dict = field(default_factory=dict)


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *_args):
        pass

    def send(self, status, body=b"", location=""):
        self.send_response(status)
        if self.path != "/cors/v1/models":
            self.send_header("Access-Control-Allow-Origin", "*")
            self.send_header("Access-Control-Allow-Headers", self.headers.get("Access-Control-Request-Headers", ""))
            self.send_header("Access-Control-Allow-Methods", "GET, OPTIONS")
        if location:
            self.send_header("Location", location)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Content-Type", "text/html" if self.path == "/terminal.html" else "application/json")
        self.end_headers()
        self.wfile.write(body)

    def do_OPTIONS(self):
        self.send(204)

    def do_GET(self):
        if self.path == "/terminal.html" and self.server.asset:
            self.send(200, self.server.asset)
            return
        if not self.path.endswith("/models"):
            self.send(404)
            return
        try:
            reply = self.server.replies[self.path].get_nowait()
        except Empty:
            self.server.unexpected.put(self.path)
            self.send(500)
            return
        reply.headers = dict(self.headers.items())
        reply.seen.set()
        try:
            assert reply.release.wait(10), self.path
            self.send(reply.status, b'{"data":[]}', reply.location)
        except (BrokenPipeError, ConnectionResetError):
            pass
        finally:
            reply.finished.set()


@contextmanager
def serve(asset=b"", tls=None):
    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        server.asset = asset
        server.replies = defaultdict(Queue)
        server.unexpected = Queue()
        protocol = "http"
        if tls:
            server.socket = tls.wrap_socket(server.socket, server_side=True)
            protocol = "https"
        server.url = f"{protocol}://127.0.0.1:{server.server_port}"
        worker = Thread(target=server.serve_forever)
        worker.start()
        try:
            yield server
        finally:
            server.shutdown()
            worker.join()


def plan(server, base, status, *, hold=False, location=""):
    reply = Reply(status, location)
    if not hold:
        reply.release.set()
    server.replies[f"/{base}/models"].put(reply)
    return reply


def abort_on(page, url, action):
    with page.expect_event("requestfailed", predicate=lambda request: request.url == url, timeout=4000) as aborted:
        action()
    assert "ERR_ABORTED" in aborted.value.failure, aborted.value.failure


def check_browser(page, app_url, a, b):
    page.set_default_timeout(5000)
    page.add_init_script("""localStorage.setItem('omt_lang', 'en');
        localStorage.setItem('omt_onboarding_confirmed', '1');""")
    page.goto(app_url + "/terminal.html")
    page.wait_for_function("window.__omtApp && getComputedStyle(document.getElementById('loginView')).display !== 'none'")
    page.evaluate("""([first, second]) => {
        const app = window.__omtApp;
        const store = window.__omtAgentStore;
        store.saveProfiles(localStorage, [
            store.normalizeProfile({ id: 'local-a', name: 'First provider', base_url: first, model: 'sample' }),
            store.normalizeProfile({ id: 'local-b', name: 'Second provider', base_url: second, model: 'sample' }),
        ]);
        app.showTerminal();
        app._hideStartupLoading();
        app.openSettingsTab('agent');
    }""", [a.url + "/api", b.url + "/api/v1"])

    base = page.locator("#agentProfileBaseUrl")
    name = page.locator("#agentProfileName")
    key = page.locator("#agentProfileApiKey")
    test = page.locator("#agentProfileTestBtn")
    status = page.locator("#agentSettingsStatus")
    settings = page.locator("#settingsView")
    save = page.get_by_role("button", name="Save profile", exact=True)
    first = page.locator('.osan-provider-card[data-profile-id="local-a"]')
    first.click()
    expect(base).to_have_value(a.url + "/api")

    old = plan(a, "api/v1", 401, hold=True)
    latest = plan(b, "api/v1", 200)
    test.click()
    assert old.seen.wait(4), "首个服务没有收到探测"
    abort_on(page, a.url + "/api/v1/models", lambda: base.fill(b.url + "/api/v1"))
    test.click()
    expect(status).to_contain_text("Endpoint reachable (HTTP 200")
    assert latest.seen.is_set()
    old.release.set()
    assert old.finished.wait(4)
    expect(status).to_contain_text("Endpoint reachable (HTTP 200")

    base.fill(a.url + "/api")
    expect(status).to_be_empty()
    old = plan(a, "api/v1", 200, hold=True)
    latest = plan(a, "api/v1", 401, hold=True)
    test.click()
    assert old.seen.wait(4)
    abort_on(page, a.url + "/api/v1/models", test.click)
    assert latest.seen.wait(4)
    old.release.set()
    assert old.finished.wait(4)
    expect(status).to_have_text("Testing endpoint reachability…")
    latest.release.set()
    expect(status).to_contain_text("Connection check failed: HTTP 401")

    old = plan(a, "api/v1", 401, hold=True)
    test.click()
    assert old.seen.wait(4)
    abort_on(page, a.url + "/api/v1/models", lambda: name.fill("Renamed provider"))
    old.release.set()
    expect(status).to_have_text("Unsaved changes")

    old = plan(a, "api/v1", 401, hold=True)
    test.click()
    assert old.seen.wait(4)
    abort_on(page, a.url + "/api/v1/models", save.click)
    old.release.set()
    assert old.finished.wait(4)
    expect(status).to_have_text("Saved.")
    first.click()

    old = plan(a, "api/v1", 401, hold=True)
    test.click()
    assert old.seen.wait(4)
    abort_on(page, a.url + "/api/v1/models", page.locator(".settings-nav-back").click)
    old.release.set()
    expect(settings).to_be_hidden()
    page.evaluate("window.__omtApp.openSettingsTab('agent')")
    first.click()
    expect(status).to_be_empty()

    old = plan(a, "api/v1", 401, hold=True)
    test.click()
    assert old.seen.wait(4)
    second = page.locator('.osan-provider-card[data-profile-id="local-b"]')
    abort_on(page, a.url + "/api/v1/models", page.locator(".osan-back:visible").click)
    second.click()
    old.release.set()
    expect(base).to_have_value(b.url + "/api/v1")
    expect(status).to_be_empty()

    page.locator("#agentProfileExtraHeaders").fill("X-Test: ordinary\nX-Conversation: {{session_id}}")
    key.fill("local-test-key")
    reply = plan(b, "api/v1", 200)
    test.click()
    expect(status).to_contain_text("Endpoint reachable (HTTP 200")
    headers = {name.lower(): value for name, value in reply.headers.items()}
    assert headers["authorization"] == "Bearer local-test-key", headers
    assert headers["x-test"] == "ordinary" and headers["x-conversation"] == "osan", headers
    assert headers.get("content-length", "0") == "0", headers

    for code in (404, 405):
        plan(b, "api/v1", code)
        test.click()
        expect(status).to_contain_text(f"Server responded HTTP {code}")

    base.fill(b.url + "/redirect")
    plan(b, "redirect/v1", 302, location=a.url + "/unexpected/models")
    test.click()
    expect(status).to_contain_text("Connection check failed")
    base.fill(b.url + "/cors")
    test.click()
    expect(status).to_contain_text("Connection check failed")
    assert a.unexpected.empty() and b.unexpected.empty()

    page.locator(".osan-back:visible").click()
    page.get_by_role("button", name="Discard changes", exact=True).click()
    page.locator(".osan-provider-card.is-new").click()
    page.locator(".osan-preset-section summary").click()
    base.fill(a.url + "/api/v1")
    expect(key).to_be_empty()
    old = plan(a, "api/v1", 401, hold=True)
    test.click()
    assert old.seen.wait(4)
    preset = page.locator(".osan-preset-chip").first
    abort_on(page, a.url + "/api/v1/models", preset.click)
    old.release.set()
    expect(status).to_have_text("Unsaved changes")
    assert all(name.lower() != "authorization" for name in old.headers)


def main():
    default_static = Path(__file__).resolve().parents[1] / "web" / "static"
    artifact = Path(os.getenv("OMT_WEB_STATIC_DIR", default_static)) / "terminal.html"
    tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    with TemporaryDirectory() as temp:
        key, cert = Path(temp) / "key.pem", Path(temp) / "cert.pem"
        run(["openssl", "req", "-x509", "-newkey", "rsa:2048", "-noenc", "-days", "1",
             "-subj", "/CN=127.0.0.1", "-addext", "subjectAltName=IP:127.0.0.1",
             "-keyout", key, "-out", cert], check=True, stdout=DEVNULL, stderr=DEVNULL)
        tls.load_cert_chain(cert, key)
    with serve(artifact.read_bytes()) as a, serve(tls=tls) as b, sync_playwright() as pw:
        browser = pw.chromium.launch(
            executable_path=os.getenv("CHROMIUM_BIN"),
            args=["--disable-background-networking", "--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1"],
        )
        page = browser.new_page(ignore_https_errors=True)
        check_browser(page, a.url, a, b)
        browser.close()
    print("通过 Osan 实际 HTTP 探测、取消、凭据和跨域检查")


if __name__ == "__main__":
    main()
